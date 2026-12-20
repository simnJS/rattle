# stack

Open Rattle's own libraries for building whole apps in Rattle: the front end, the back end and the cloud side. Each one is its own crate in its own folder, so a change to one never touches another, and the repository root stays tidy.

| Crate | What it is | Uses | Tracking |
|---|---|---|---|
| [`ui`](ui/README.md) | Element tree, HTML rendering, diff and patch, SVG, the document head set from components, class lists, inline styles and scoped style sheets ([#254](https://github.com/openrattleorg/rattle/issues/254)), CSS modules with per-module class names ([#324](https://github.com/openrattleorg/rattle/issues/324)), fonts and favicon in the head ([#325](https://github.com/openrattleorg/rattle/issues/325)), utility classes with no Node ([#326](https://github.com/openrattleorg/rattle/issues/326)) (the core of a UI library) | | [#56](https://github.com/openrattleorg/rattle/issues/56) |
| [`ui-state`](ui-state/README.md) | Signals and the app runtime: messages in, patches out; global signals; typed routes, nested layouts, links, history, scroll restore and redirects | `ui` | [#56](https://github.com/openrattleorg/rattle/issues/56) |
| [`ui-primitives`](ui-primitives/README.md) | Accessible dialog, popover, menu, tabs, accordion, slider, switch, tooltip, select and toast, with keyboard use and screen-reader roles, unstyled | `ui` | [#327](https://github.com/openrattleorg/rattle/issues/327) |
| [`http`](http/README.md) | HTTP/1.1 request parsing, responses and routing, with no I/O | | [#69](https://github.com/openrattleorg/rattle/issues/69) |
| [`http2`](http2/README.md) | HTTP/2 HPACK header compression (RFC 7541): header blocks encoded and decoded, pure with no I/O | | [#272](https://github.com/openrattleorg/rattle/issues/272) |
| [`ws`](ws/README.md) | WebSockets (RFC 6455): both sides of the handshake, a client's masked frames, frames in any split, UTF-8 and close checks, the closing handshake, a socket over any blocking stream | `http` | [#274](https://github.com/openrattleorg/rattle/issues/274) |
| [`json`](json/README.md) | JSON values, strict decode and encode | | [#69](https://github.com/openrattleorg/rattle/issues/69) |
| [`ui-web`](ui-web/README.md) | Browser renderer for WebAssembly apps, with a counter and a size check | `ui`, `ui-state`, `json` | [#259](https://github.com/openrattleorg/rattle/issues/259) |
| [`server`](server/README.md) | The socket: many requests per connection, through `http`, and handed over after a `101`; or every connection on one thread, as tasks of `runtime`, with handlers that wait, streamed bodies and a `101` that hands the socket to a task (Unix, [#270](https://github.com/openrattleorg/rattle/issues/270)) | `http`, `runtime` | [#69](https://github.com/openrattleorg/rattle/issues/69) |
| [`metrics`](metrics/README.md) | Counters, gauges and histograms in the Prometheus text format, alive and ready checks, and a wrapper that counts requests by route | `http`, `server` | [#288](https://github.com/openrattleorg/rattle/issues/288) |
| [`client`](client/README.md) | HTTP/1.1 client: plain `http://` only (no TLS yet), one request per connection, with limits and a deadline; WebSockets over `ws://` | `http`, `ws`, `server` (tests only) | [#280](https://github.com/openrattleorg/rattle/issues/280) |
| [`rpc`](rpc/README.md) | Server functions called like local ones over HTTP, in JSON, CBOR or MessagePack; client builds leave the server bodies out; streams of server-sent events that resume after a drop; forms with files, with or without a script; typed WebSockets; shared server state beside your own routes; uploads and downloads of any size, read as they arrive, with progress | `http`, `json`, `ws`, `server`, `client`, `session` | [#258](https://github.com/openrattleorg/rattle/issues/258) |
| [`ui-server`](ui-server/README.md) | Serves the pages of a `ui-state` app from the server: each page's own head entries, 404 with the not-found page for an unknown path, a route's own error page with its status; static site generation with incremental regeneration | `ui`, `ui-state`, `http`, `server`, `client` (tests only) | [#332](https://github.com/openrattleorg/rattle/issues/332) |
| [`ui-pwa`](ui-pwa/README.md) | Installable app: a manifest and an offline service worker from the list of the site's files, and updates offered, never forced | `json`, `crypto` | [#352](https://github.com/openrattleorg/rattle/issues/352) |
| [`assets`](assets/README.md) | Static files named by the hash of their content, style sheets rewritten to match, and an import map for modules, so a browser keeps each for good | `json`, `crypto` | [#323](https://github.com/openrattleorg/rattle/issues/323) |
| [`ui-live`](ui-live/README.md) | Server-driven pages: the app runs on the server and drives the browser over a WebSocket, reconnecting with its session | `ui`, `ui-state`, `ui-web`, `json`, `http`, `ws`, `server`, `client` (tests only) | [#343](https://github.com/openrattleorg/rattle/issues/343) |
| [`log`](log/README.md) | Structured JSON logs, a sink, one line for each request, and W3C traces | `http`, `json`, `server` | [#283](https://github.com/openrattleorg/rattle/issues/283) |
| [`files`](files/README.md) | Static files: `ETag`, conditional requests, `Range`, nothing outside the folder | `http`, `server`, `datetime` | [#275](https://github.com/openrattleorg/rattle/issues/275) |
| [`app`](app/README.md) | The `app` command: `new` writes a starter app, `serve` serves it on this machine and reloads it hot ([#263](https://github.com/openrattleorg/rattle/issues/263)), `bundle` writes it for a host with hashed assets | `http`, `server`, `files`, `assets` | [#264](https://github.com/openrattleorg/rattle/issues/264) |
| [`docs`](docs/README.md) | The `docs` command: API pages made from a crate's doc comments, one per public module, every word escaped | | [#246](https://github.com/openrattleorg/rattle/issues/246) |
| [`middleware`](middleware/README.md) | Layers around handlers (a function from handler to handler), CORS and gzip | `http`, `server`, `compress` | [#276](https://github.com/openrattleorg/rattle/issues/276) |
| [`notes`](notes/README.md) | Example app using all of the above: a page, a JSON API, a binary | all four | [#69](https://github.com/openrattleorg/rattle/issues/69) |
| [`cloud`](cloud/README.md) | A 300 KB container of `notes`, smoke-tested in CI on x86-64 and arm64 | `notes` | [#70](https://github.com/openrattleorg/rattle/issues/70) |
| [`deploy`](deploy/README.md) | Deploy files for Fly.io, Cloud Run and Kubernetes from one app description, non-root and read-only | | [#286](https://github.com/openrattleorg/rattle/issues/286) |
| [`serverless`](serverless/README.md) | Runs the same router as an AWS Lambda function behind a function URL or API Gateway | `http`, `json`, `server`, `client` | [#287](https://github.com/openrattleorg/rattle/issues/287) |
| [`crypto`](crypto/README.md) | SHA-2 (256/512), HMAC-SHA-256, HKDF, PBKDF2, ChaCha20-Poly1305, X25519, ECDSA P-256, random bytes from the OS and constant-time compare | | [#385](https://github.com/openrattleorg/rattle/pull/385) |
| [`compress`](compress/README.md) | DEFLATE and gzip (RFC 1951, 1952): an encoder, a decoder with a limit on the output, and CRC-32 | | [#276](https://github.com/openrattleorg/rattle/issues/276) |
| [`datetime`](datetime/README.md) | Calendar dates, time zones from zone files and POSIX rules, RFC 3339 and HTTP dates | | [#241](https://github.com/openrattleorg/rattle/issues/241) |
| [`jobs`](jobs/README.md) | Background jobs on worker threads with retries and doubling waits, and cron times in a time zone | `datetime` | [#284](https://github.com/openrattleorg/rattle/issues/284) |
| [`runtime`](runtime/README.md) | An async runtime: a single-thread executor, timers and non-blocking TCP sockets | | [#240](https://github.com/openrattleorg/rattle/issues/240) |
| [`session`](session/README.md) | Cookies (RFC 6265 and its successor) and signed sessions: strict base64url, `Set-Cookie` with safe defaults, HMAC-signed values with expiry and key rotation | `http`, `crypto`, `server` (tests only) | [#277](https://github.com/openrattleorg/rattle/issues/277) |
| [`postgres`](postgres/README.md) | PostgreSQL client: SCRAM-SHA-256 sign-in, parameters apart from the SQL, no TLS yet | `crypto` | [#282](https://github.com/openrattleorg/rattle/issues/282) |
| [`db`](db/README.md) | Embedded SQL database in one file: strict types, `?` parameters, atomic statements and transactions, a commit that survives a crash | | [#281](https://github.com/openrattleorg/rattle/issues/281) |
| [`auth`](auth/README.md) | Password hashes (PBKDF2-HMAC-SHA-256), the `Authorization: Bearer` field and its `401`, and HS256 JSON Web Tokens with key rotation | `http`, `json`, `crypto`, `session` | [#278](https://github.com/openrattleorg/rattle/issues/278) |
| [`tls`](tls/README.md) | TLS 1.3 (RFC 9846): records, handshake messages, a strict `ClientHello` reader, the server's messages and alerts, the key schedule and record protection for ChaCha20-Poly1305. No I/O; tested against RFC 8448, OpenSSL and recorded real hellos, not proved | `crypto` | [#271](https://github.com/openrattleorg/rattle/issues/271) |
| [`cargo-rattle`](cargo-rattle/README.md) | The package manager's command half: `pack`, `add`, `proof-status` (a Python script for now; tests in `tests/`) | | [#513](https://github.com/openrattleorg/rattle/pull/513) |

`cloud` is build files, not a Rust crate, so `test.sh` doesn't list it.

## Rules for a crate here

| Rule | Why |
|---|---|
| Rattle's Rust dialect (`.rs`), standard library only | rustc builds it today; renamed to `.rt`, Rattle proves it |
| A crate uses only the crates listed before it in `test.sh` | Dependencies go one way, with no cycles |
| Pure code apart from I/O, and I/O kept in its own crate | Pure code can be proved; I/O is stated as trusted |
| Each claim in a module's doc has a test in `tests.rs` | Tests now, contracts later |

## Build and test

```sh
stack/test.sh              # build the stack and run every crate's tests
stack/test.sh ui-state     # build the stack and run only ui-state tests
stack/controls.py          # negative controls: each planted bug must fail its named test
stack/rattle.sh PACKAGE    # build the stack with the Rattle compiler in PACKAGE and run its tests
stack\test.ps1 [CRATE...]  # test.sh on Windows, in PowerShell (see below)
python3 -B stack/app/test.py  # a browser test; stack/chrome.py drives headless Chrome for each
```

Pass crate folder names to select which test suites run. The script then
builds only those crates and the ones they use.

On Windows, `stack\test.ps1` does what `test.sh` does with rustc (MSVC target): it reads the crate list from `test.sh`, so there is one list, and takes the same crate names. `STACK_KEEP_GOING=1` goes on after a failure with the crates that do not use the one that failed, and lists all failures at the end. It runs `http/heads.py` only if `python` is on the path, and it has no `STACK_REUSE`, so `controls.py` (which needs `test.sh`) stays on Linux and macOS. The one test that needs Node.js (`rpc`, a form with a file) fails without it, as on Linux. What differs on Windows is handled in the test or the crate: a client's answer that the peer's reset discards (`client`), `SystemTime` that starts in 1601 and counts in 100 ns (`log`), a link that needs a privilege (`assets`), and random bytes (`crypto`).

`stack/rattle.sh PACKAGE` does the same with Rattle in place of rustc. The stack is plain Rust that Rattle takes as it is, so a crate that rustc builds and Rattle refuses, or a test that passes with one and fails with the other, is a fault in the stack, in Rattle's `std` or in the compiler. `PACKAGE` is a folder with `rattle` and its built `std/` (Linux x86-64). Every build is `--unproved`, so nothing it prints is a theorem. Each test runs in a process of its own, as `rattle_test` runs it, and `notes` is started and asked for `/health`.

What does not pass yet is listed at the top of the script, each entry with its reason, and the list has to stay true both ways: a failure that is not listed fails the script, and so does a listed crate or test that now passes. Whoever fixes one deletes its line.

When you add a guard, add a control for it in `stack/controls.py`. Plant the bug a real change could make, such as an off-by-one, a dropped check or a swapped order, and name the one test that must catch it. Where the tests of two modules watch the same behavior, name both: then each of them has to fail.

CI runs `stack/test.sh` and `stack/controls.py` whenever `stack/` changes (the `stack library tests` job). The controls are split over the job's runners: `stack/controls.py --shard 2/3` runs the second of three parts, and the parts together are every control. A control builds again only the crate it changes and the crates that use it, and takes the others from one clean build (see `test.sh`), so its changed file must be in the crate it names or in one that crate uses.
