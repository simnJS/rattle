#!/bin/bash
# Copyright 2026 Open Rattle contributors
# SPDX-License-Identifier: Apache-2.0
#
# test.sh [CRATE...]: builds each crate of stack/ with rustc alone, in the
# order of CRATES below, and runs its tests. With no names, every crate.
# A crate with src/main.rs is also built as a program, $STACK_OUT/NAME.
# No Cargo and no crates.io: the code is Rattle's Rust dialect, and each
# crate may use only the crates listed before it.
#
# With names, only they and the crates they use are built (the full run
# checks the others).
#
# controls.py tests one planted change at a time, and uses three variables to
# rebuild only what the change can reach:
#   STACK_BUILD_ONLY=1   build every library and run no tests (the clean build)
#   STACK_REUSE=DIR      take a library from DIR, a clean build, unless its
#                        folder is STACK_DIRTY or it depends on a rebuilt one
#   STACK_DIRTY=FOLDER   the folder that holds the change
# A crate named on the command line must be rebuilt: when the change can't
# reach it, the run fails instead of testing the clean code.
set -euo pipefail
cd "$(dirname "$0")"

# folder:crate_name:dependencies (comma separated crate names), in build order
CRATES=(
  "ui:ui:"
  "ui-state:ui_state:ui"
  "ui-primitives:ui_primitives:ui"
  "http:http:"
  "http2:http2:"
  "ws:ws:http"
  "json:json:"
  "ui-web:ui_web:ui,ui_state,json"
  "crypto:crypto:"
  "tls:tls:crypto"
  "ui-pwa:ui_pwa:json,crypto"
  "assets:assets:json,crypto"
  "compress:compress:"
  "datetime:datetime:"
  "jobs:jobs:datetime"
  "runtime:runtime:"
  "server:server:http,runtime"
  "metrics:metrics:http,server"
  "client:client:http,ws,server"
  "middleware:middleware:http,server,compress"
  "log:log:http,json,server,datetime"
  "files:files:http,server,datetime"
  "app:app:http,json,crypto,assets,server,datetime,files"
  "docs:docs:"
  "notes:notes:ui,http,json,server"
  "session:session:http,crypto,server"
  "postgres:postgres:crypto"
  "db:db:"
  "auth:auth:http,json,crypto,session"
  "rpc:rpc:http,json,ws,server,client,session"
  "ui-server:ui_server:ui,ui_state,http,server,client"
  "ui-live:ui_live:ui,ui_state,ui_web,json,http,ws,server,client"
  "deploy:deploy:"
  "serverless:serverless:http,json,server,client"
)

# A typo must not report success without running any tests. Check the
# original argument boundaries before creating the build directory.
for crate in "$@"; do
  for spec in "${CRATES[@]}"; do
    if [[ ${spec%%:*} == "$crate" ]]; then
      continue 2
    fi
  done
  printf 'test.sh: unknown crate %q\n' "$crate" >&2
  exit 2
done

out=${STACK_OUT:-$(mktemp -d)}
mkdir -p "$out"
want=" $* "
# The crates to build, by name: the named ones and, walking back through the
# list, whatever each of them uses.
needed=" "
for ((i = ${#CRATES[@]} - 1; i >= 0; i--)); do
  IFS=: read -r folder name deps <<< "${CRATES[i]}"
  if [[ $want == *" $folder "* || $needed == *" $name "* ]]; then
    needed+="$name ${deps//,/ } "
  fi
done
rebuilt=" "
for spec in "${CRATES[@]}"; do
  IFS=: read -r folder name deps <<< "$spec"
  if [ $# -gt 0 ] && [[ $needed != *" $name "* ]]; then
    continue
  fi
  externs=()
  stale=
  # Without STACK_REUSE every library is built; with it, only those the change reaches.
  if [ -z "${STACK_REUSE:-}" ] || [ "$folder" = "${STACK_DIRTY:-}" ]; then
    stale=1
  fi
  for dep in ${deps//,/ }; do
    externs+=(--extern "$dep=$out/lib$dep.rlib")
    if [[ $rebuilt == *" $dep "* ]]; then
      stale=1
    fi
  done
  if [ -n "$stale" ]; then
    rebuilt+="$name "
  elif [[ $want == *" $folder "* ]]; then
    printf 'test.sh: STACK_DIRTY=%q does not reach %s, so its tests would run on the clean code\n' "${STACK_DIRTY:-}" "$folder" >&2
    exit 2
  fi
  # STACK_RUSTFLAGS adds flags, e.g. "-C opt-level=3" for a release build.
  flags=(--edition 2024 -D warnings -L "$out" ${externs[@]+"${externs[@]}"} ${STACK_RUSTFLAGS:-})
  if [ -n "$stale" ]; then
    rustc "${flags[@]}" --crate-type rlib --crate-name "$name" "$folder/src/lib.rs" -o "$out/lib$name.rlib"
  else
    ln -sf "$STACK_REUSE/lib$name.rlib" "$out/lib$name.rlib"
  fi
  if [ -n "${STACK_BUILD_ONLY:-}" ]; then
    :
  elif [ $# -eq 0 ] || [[ $want == *" $folder "* ]]; then
    rustc "${flags[@]}" --test --crate-name "$name" "$folder/src/lib.rs" -o "$out/$name-tests"
    echo "== $folder"
    "$out/$name-tests" -q
  fi
  # The grammar's proofs have to be about the request heads that the tests use (http/README.md).
  # controls.py tests a copy of this folder alone, which has no grammar beside it.
  if [ "$folder" = http ] && [ -d ../rattle/examples/http ]; then
    python3 -B http/heads.py
  fi
  # A crate with a src/main.rs is also a program: build it, linked to its library.
  if [ -n "$stale" ] && [ -f "$folder/src/main.rs" ]; then
    rustc "${flags[@]}" --extern "$name=$out/lib$name.rlib" --crate-type bin --crate-name "$name" "$folder/src/main.rs" -o "$out/$name"
  fi
done
