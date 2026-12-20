- Start date: 2026-12-20
- RFC PR: (fill in after opening)
- Tracking issue: [#237](https://github.com/openrattleorg/rattle/issues/237)

# Summary

Let a proved Rattle program start another program and wait for it, as Rust's `std::process::Command` does. Today no Rattle program can make the calls needed to do this, proved or not. The trusted base leaves them out on purpose, because the backend's theorem, which makes Linux x86-64 an A3 target (`ROADMAP.md:16`), is "about one process that runs one program". This RFC sets out what blocks the work and seven options: three ways to start a program, two extra rows that starting one needs, and two ways around the theorem. For each it says what happens to the theorem, and what changes in `rattle/logic/linux`, the runtime, the refinement proof and `generate-linux.sh`. It recommends a single "start a program" request in MIR's trace, carried out by a runtime routine whose child runs no MIR code, with two small rows beside it: `wait4` for one child, and `kill` with `SIGKILL` only. The owners have to decide on the theorem's scope before anyone writes code.

# Motivation

Issue #237 and the checklist row `lib-process-spawn` (`FUNCTIONALITY-CHECKLIST.yaml:354-360`, "openrattle: No") track the gap. `rattle/docs/REFERENCE.md:529` says the standard library "can't start a process". Build tools, test runners, shells, servers that run helpers and any program that shells out to `git` all need this. `std::process` has `abort`, `exit`, `id`, `ExitCode` and `Termination`, and nothing else (`rattle/library/std/src/process.rt:4-125`).

A first attempt at the work planned to add `fork`, `execve`, `wait4` and `kill` to `os::linux`, the way that module wraps other calls, and to build `Command` on them. It stopped before writing code, because the calls can't be declared:

- **The logic leaves them out.** `rattle/logic/linux/calls/src/Calls.antt:531-557` is the list `left_out`. It says "The theorem is about one process that runs one program" for `fork, vfork, execve, execveat` (lines 551-552), "A program starts no child" for `wait4, waitid` (553-554), and "These can send the process a signal" for `kill`, `tkill`, `tgkill`, `pidfd_send_signal` and others (555-557). `clone3` is out because "the runtime owns each thread's state" (545-548), and `clone` is the runtime's own (533-535). A program may make only the calls in `vetted` (`Calls.antt:28`), and `allowed` is that list (389-390). The tests in `rattle/logic/linux/host/tests/src/EveryCall.antt:11` and `EveryTest.antt:209` check that every call is either allowed or left out, and that `may_pass` lets none of the left-out ones through.
- **The runtime has no routine for them.** Every system call goes through a routine of the runtime. `rattle/compiler/backend/runtime/src/calls.rt:4` says "The system calls that a program may make. The proof checks these against the logic's `allowed`." `logic/linux/generate.sh` generates that list (`calls.rt:8`). The function that turns it into routines requires `map routine_for allowed` (`runtime/src/lib.rt:252-254`). A `#[system_call = "execve"]` in std compiles to a call of the runtime's routine for `execve` (`rattle/compiler/backend/codegen/baseline/src/intrinsic.rt:273-275`). No such routine exists, so the link fails with `Error::Undefined` (`rattle/compiler/backend/link/src/layout.rt:135-137`). A build with no theorem fails the same way: it collects the same names (`rattle/compiler/backend/codegen/src/system_calls.rt:89-97`) and gets its routines from the same list.
- **The proof refuses them.** `rattle/logic/linux/signatures/src/Signatures.antt:229` says "The link refuses a name that has no signature", and `rattle/logic/generated/src/Linking.antt:144` says "A call with no signature has no proof."
- **The other ways out are closed.** An `asm fn` can't reach a system call (`rattle/logic/assembly/README.md:65`). Foreign code makes its contract an axiom, which std may not take, and std uses no libc.
- **The refinement proof assumes the opposite.** `rattle/compiler/backend/refinement/linux/lemmas/Follows/Dispatch.antt:333-347` marks `execve` as a call that `changes_registers`, so the general lemma `is_dispatched` doesn't hold for it. The runtime makes `clone` only with the thread flags, and the proof checks this (`Follows/Signals/Clone.antt:521`, against `CLONE_FLAGS = 0x5_0f00` in `runtime/src/thread.rt:29`). `rattle/compiler/backend/refinement/DETAILS.md:65` assumes that no signal comes "from a timer, a terminal, a child, an inherited descriptor" and so on, unless Linux drops it at once.

So `std::process::Command` needs a change to the trusted base and a decision on what A3 (`ROADMAP.md:16`) covers. That is a design question for the core's owners, so it starts as an RFC (`rfcs/README.md`: "A change to the trusted base that changes what is trusted").

# Guide-level explanation

Under the recommended option, a contributor would write what they write in Rust:

```rattle
use std::process::{Command, Stdio};

#[unconfined]
fn main() {
    let output = Command::new("/bin/echo").arg("hello").stdout(Stdio::piped()).output().unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, b"hello\n");
}
```

The API is Rust's minimal set: `Command::new`, `arg`, `args`, `env`, `env_clear`, `current_dir`, `stdin`, `stdout`, `stderr` with `Stdio::inherit`, `null` and `piped`, then `spawn`, `status` and `output`, `Child::wait`, `kill` and `id`, and `ExitStatus::code`, `success` and `signal`.

What a verdict says about such a program:

| | Today | With this RFC |
|---|---|---|
| The program's own process | Everything A3 says | The same. Each start of a program is one request and one reply in its trace, as a `write` is. |
| The started program | Can't exist | Nothing. It is part of the world, like any other process on the machine. |
| A claim that a program starts nothing | True of every program | A `limited_to` that leaves out the new row says so, and the verdict checks it. |
| A claim about what it starts | Not expressible | An `io` clause can name the path, the arguments and the environment, which are the request's buffers. |

A contributor should read the guarantee this way. The proof covers the parent up to and including the moment it asks Linux to start the program, and covers the reply. It says nothing about what the child does. A child that attaches a debugger to its parent, or writes to its `/proc/PID/mem`, breaks an assumption of the threat model (`rattle/docs/THREAT_MODEL.md:35`), as any other process would. The program has now started that process itself.

# Reference-level explanation

## What the machine model already has

The model that the theorem stands on already knows several processes. `x86-model/x86-user/README.md:72-76` says: "A `Scope` says which children of `fork`, and which programs that `execve` starts, stay in the model. The others are part of the world ... `execve` then ends the process with status `replaced` ... under `Scope.alone`, `Correct` says nothing of the code that a child of `fork` runs ... A child of `vfork` is in the model at least until it gives the address space back." The Lean model has `fork`, `vfork`, `clone` and `clone3` (`lean/X86User/Linux/Syscalls.lean:84-91`, `Fork.lean`), `execve` (`Execve/`), waits (`Wait.lean:8`, "The world replies, as Linux could") and the list of children (`Children.lean:23-26`). Its claim covers the reply to a `clone` of a process and `forked` (`docs/CLAIM.md:156-157`), and it lists `/dev/null` among the files that it covers (`CLAIM.md:234`).

Rattle's refinement runs the model with `Scope-alone` everywhere (`Dispatch.antt:111`, `Follows/Calls.antt:110`). So the gap is in Rattle's logic, runtime and proof, not in the machine model.

## Option 1: one "start a program" request, carried out by the runtime (recommended)

**Design.** MIR gets one new request, named here `spawn_process`. It takes a path, the arguments, the environment, an optional directory and a short list of descriptor moves (`dup3` from, to). It answers the child's number or a negated error number. It follows `report`, which "isn't in Linux's table" but has a signature (`Signatures.antt:220-222`) and a routine of the runtime (`runtime/src/lib.rt:242-250`, `report.rt`). The runtime's routine does what musl's and glibc's `posix_spawn` do:

1. `clone` with `CLONE_VM | CLONE_VFORK` and a fixed exit signal. The calling thread sleeps until the child calls `execve` or exits. The program's other threads go on running.
2. In the child, runtime code only: put back the default action for `SIGPIPE`, since the runtime ignores it (`runtime/src/thread.rt:172-173`) and an ignored signal stays ignored across `execve`; clear the signal mask; make the `dup3` moves; `chdir`; `execve`. If one of these fails, store the error number in a word that the parent owns and call `exit_group(127)`. With `CLONE_VM` that word does the job of Rust's `CLOEXEC` pipe, as in glibc. The child runs no MIR code, so it needs no allocator, no lock and no thread local.
3. In the parent, read the word and return the number or the error.

**What the theorem then says.** The parent's trace gets one exchange for each start. `Status` (`refinement/behavior/src/Behavior.antt:34-38`) stays the same, since the first process never calls `execve`. The child is in the model from the `clone` to its `execve` (README.md:76), and then leaves it with status `replaced`. Nothing is claimed of the program that it runs.

**Changes.**

- `rattle/logic/semantics/denotation`: the request, as a `system_call` with a new name, or as a builtin beside the thread's `spawn` (`Operations.antt:73`). `SystemCall` reads one header and one list (`Platform.antt:55-60`). Arguments and environment are two lists of strings, so either the row packs them into one list with a count, or the record gets a second list.
- `rattle/logic/linux/signatures`: a signature in `all_shapes` beside `report`. Unlike `report`, the request has to count as a known call, so that a `limited_to` can ban it by name (`rattle/logic/generated/src/Prelude/CallNames.antt:32-34` leaves `report` out). `rattle/logic/linux/calls` doesn't change for the request itself, since it isn't a Linux call. It does change for `wait4` and `kill` (options 4 and 5).
- The runtime: a routine `_spawn_process` and its proofs, beside the thread's (`runtime/theory/lemmas/Spawn.antt`, 730 lines; `runtime/proofs/Answers/Thread/Spawn.antt`). The routine is wanted only when the program names the request, as `report` is.
- The refinement: a lemma like `provides_clone` for the new flags (`Signals/Clone.antt` today accepts only `thread_flags`). Also proofs that the child touches only its registers, the parent's arguments (read only) and the error word, that the sleeping caller's memory is as it was, and that the child's `execve` leaves the model under `Scope-alone`. The child's `execve` is the case that `Dispatch.antt:336` sets aside, so it needs its own lemma, as `exit_group` has one (`provides_exit_group`).
- `rattle/library/std/generate-linux.sh`: nothing. The wrapper in `os::linux` is written by hand above the generated part, as `getxattrat` is (`os/linux.rt:50-114`, before line 116 "generate-linux.sh wrote the rest of this file").
- `rattle/docs/THREAT_MODEL.md`, `refinement/README.md` and `DETAILS.md`: a started program counts as another process for every assumption about other processes, and the program now chooses to start it.

**Cost.** This is the largest option. Judging by the size of the thread-spawn proofs it follows (the runtime's `Spawn.antt` and `Threads.antt`, about 1,100 lines, and the refinement's `Clone.antt`, 580), it is one to three months for someone who knows the refinement proof. That is a guess, not a measurement.

## Option 2: `fork` and `execve` as ordinary rows

**Design.** This was the first attempt's plan. Move `fork` and `execve` from `left_out` to `vetted`, generate their wrappers, and write the child's steps (`dup3`, `chdir`, `execve`, then `write` to a `CLOEXEC` pipe and `exit_group`) in std as raw calls between `fork` and `execve`.

**What the theorem then says.** The child of `fork` runs MIR code, but under `Scope-alone` the theorem says nothing about it (README.md:76). Two traps follow. If the platform says that `fork`'s reply is never 0, which is true in the parent, then the child's branch is dead code to the proofs. The proofs then check nothing there, and the backend may drop it, so the child would run on as a second parent. If the reply may be 0, the proofs check the child's branch as if the parent ran it, and the parent may then call `execve`. `Status` then needs a `replaced` case and `SystemCall` an `exits`-like flag for `execve` (`Platform.antt:63`). Either way the guarantee is weaker than it looks. Code in a proved program, between `fork` and `execve`, runs with no theorem. After `fork` in a program with threads, the child holds copies of locks that other threads may hold, so std must not allocate there, and no proof checks that. U11 of the model's claim (`CLAIM.md:209`) also rules out copying pages for a child while another thread does a direct transfer.

**Changes.** `Calls.antt`: the two rows with their tests, out of `left_out`, then `generate.sh`. `execve` is not a row of the model's table but a request of its own (`x86-model/x86-user/lean/X86User/Linux/Interface.lean:40-41`; `refinement/model/process/src/Refusals.antt:83-88`), so `generate.sh` needs a new shape. The runtime: two generated routines. The refinement: a lemma that `fork` in the parent is an ordinary call, and one for `execve` in the first process (`Dispatch.antt:336`). The trusted statement: `Behavior.antt`'s `Status`, and the meaning of a `0` reply. std: `generate-linux.sh` writes the wrappers.

**Cost.** About one to two months, with a weaker guarantee than option 1 for the same API. Not recommended.

## Option 3: `execve` alone, as a final call

**Design.** Allow `execve` only as a call that ends the program, as `exit_group` does, with a new `Status` `replaced` that the model already has (README.md:76). It gives Rust's `CommandExt::exec`, not `spawn`.

**Changes.** The request in `Calls.antt`; a `provides_execve` in the refinement; `Status` and `Claim.antt` in the trusted statement; the wrapper. **Cost:** two to four weeks. It is useful alone and fits under option 1 or 2, but it doesn't close #237.

## Option 4: `wait4` for one child

**Design.** A row `wait4` whose test lets through only a number from 1 to 2^31 - 1, so no "any child" (-1) and no group (0 or below), options within `WNOHANG`, and no `rusage`. The last can be a row with a null address, as `recvfrom_no_address` is (`Calls.antt:22-23`, 176). It fills one 4-byte status. The model's table has rows for it (`x86-model/x86-user/lean/X86User/Linux/External/Rows.lean:552-553`), and its waits are world calls (`Wait.lean:8`). `kill` and `wait4` are already among the calls whose results "the kernel narrows ... once more, outside the table" (`Refusals.antt:70-74`). So their rows allow more replies than Linux gives, which is safe for a proof, and the vetting should say so.

**What the theorem then says.** Nothing new about the process: it reads a number into a buffer, and the reaped child was already in the world.

**Changes.** `Calls.antt`'s procedure (lines 4-8): the row, its test in `may_pass` and `Signatures.tests`, then `generate.sh`, which updates `calls.rt`, and `generate-linux.sh`, which updates `os/linux.rt`. **Cost:** a few days, plus review of the vetting, which no proof checks ("since no proof will", `Calls.antt:6-7`).

## Option 5: `kill` with `SIGKILL` only

**Design.** Rust's `Child::kill` sends only `SIGKILL`. A row named for that command fixes the signal to 9 with `command_place` and `commands` (`Calls.antt:397-527`), and its test lets through a number from 1 to 2^31 - 1, so no group and no "every process". No test on numbers can tell a child from the program itself. But a `SIGKILL` that hits the program itself ends it, and the theorem already covers a process killed by `SIGKILL` at any time (`refinement/README.md:7`, "unless the process is killed"; `THREAT_MODEL_DETAILS.md:238`). std's contract keeps the number to a child that it hasn't yet waited for, so the number can't have been reused.

**The catch.** `DETAILS.md:65` says that a system call "raises no other [signal]" than `SIGPIPE`. The model's row for `kill` raises the signal that it sends (`External/Rows.lean:559`), and the model treats a signal that a process sends itself as no world call (`CLAIM.md:121`). So the refinement needs a lemma: a call that kills its own process ends the run as a `SIGKILL` from outside does. A general `kill` or `pidfd_send_signal` stays out. `pidfd_open` is allowed (`Calls.antt:146`), so a program can hold a descriptor for itself.

**Cost.** One to two weeks, mostly that lemma.

## Option 6: calls for builds with no theorem only

**Design.** Give the runtime a second list of routines that only a build with no theorem may use, and make the verdict refuse any program that names one. std's `process` module would then be an unproved module, like those std lists already (`rattle/library/std/BUILD.bazel:12-18`). An `#[unconfined]` crate alone doesn't change this, since the routines are missing for every build.

**What the theorem then says.** Nothing changes for proved programs, which can't use `std::process` at all. A build with `proved = False` "guarantees nothing" (`THREAT_MODEL_DETAILS.md:38`).

**Changes.** The runtime's statement (`HasAllowedCalls` covers exactly `allowed`), the verdict's check in the driver, and std's `unproved` list. Nothing in `rattle/logic/linux` or the refinement. **Cost:** one to two weeks. It is a stopgap for tools, not an answer to #237.

## Option 7: foreign code, which works today

A crate outside std, with `cc_deps`, can call libc's `posix_spawn`, `waitpid` and `kill`. Each import is an axiom that a verdict prints (`rattle/compiler/backend/abi/ffi/README.md:116-126`). The program is verified only down to MIR (`THREAT_MODEL.md:45`), and the backend's theorem "doesn't cover programs with foreign code" (`refinement/README.md:9`). A verdict also refuses an import "whose contract is about IO" (`ffi/README.md:195`), so the import can promise nothing about what it starts. It needs no change to the core, and it is the honest answer for anyone who needs a process before an option above lands.

## Windows

`process.rt` has no Windows twin, and the Windows target is A2, with calls into an API model that doesn't exist yet (`rfcs/0000-windows-target.md`). Until that model states `CreateProcessW`, `Command::spawn` on `x86_64-windows` should return `ErrorKind::Unsupported`. That would go through a hand-written twin, `process.windows.rt`. `rattle/tests/unproved/std_windows.sh:10-11` checks that such a twin has its original's interface and differs only in the lines of a listed diff.

## Plan in reviewable steps (option 1)

1. This RFC, and the owners' answers to the questions below.
2. The statement: the request in MIR's semantics and its signature, and the threat model's new lines, in one PR with a `## Soundness` section.
3. The runtime routine and its proofs.
4. The refinement: the clone flags, the child in the model, its `execve`.
5. Options 4 and 5 through `Calls.antt`'s procedure, then `generate.sh` and `generate-linux.sh`.
6. `std::process` with contracts like its neighbours, and tests in `rattle/tests/library/process/`: `/bin/true`; `/bin/false` with code 1; `echo` with its output piped and read; a missing program, which gives an error and leaves no zombie; `env` and `current_dir`; `kill` then `wait`.
7. `REFERENCE.md:529` and the checklist row, naming the tests.

# Soundness and the trusted base

This RFC changes no code and no proof.

What the options make trusted:

| Trusted | Option | Why |
|---|---|---|
| The new request's statement in MIR's semantics, and `Status` if it changes | 1, 2, 3 | The theorem's statement is trusted (`THREAT_MODEL.md:23`) |
| The vetting of `wait4` and `kill` | 4, 5 | "No proof will" check that a call keeps the theorem's assumptions (`Calls.antt:6-7`) |
| The assumption that a started program is just another process | 1, 2 | The program now chooses to start it, and it can break `THREAT_MODEL.md:35` |
| The runtime's second list, and the verdict's refusal of it | 6 | Outside the theorem, but a proved program must never reach it |
| libc and the axioms | 7 | As for any foreign code today |

What stops being trusted: nothing.

Why a false proof can't pass: AnTT's kernel doesn't change. Options 1 to 5 widen what a program may do, not what a proof may skip. Each new call or request still has to be followed in the refinement proof (`Dispatch.antt:4`, "Every way into the kernel follows the middle machine"), or the backend's proof no longer checks. The tests in `logic/linux/host/tests` keep `allowed` and `left_out` apart. The weak points are the trusted statements in the table and the hand vetting of options 4 and 5, which each PR's `## Soundness` section has to argue.

What the theorem stops promising. For option 1, nothing about the parent. A program with a verdict no longer implies that it starts no other program. Only a `limited_to` that leaves the request out does. A verdict ignores a ban on the runtime's own mapping, spawning of threads or waiting (`THREAT_MODEL_DETAILS.md:25`), but the request is a named call like `write`, so a ban on it holds. For option 2, proved code runs in the child with no theorem, which readers will not expect.

`SIGCHLD`: with the default action and not blocked, Linux drops it at once, which `DETAILS.md:65` allows. std can't subscribe to it (`rattle/library/std/src/signal.rt:23-37`). But a blocked `SIGCHLD` stays pending, and that breaks the assumption. A child with exit signal 0 sends none, but then the model doesn't count it among the known children (`Children.lean:24`), and waits need `__WALL`. This is question 4 below.

# Drawbacks

- A3 would mean "the program's own process" instead of "the only program". That is a real narrowing of what a verdict tells a reader, even if the parent's guarantees stay whole.
- A `CLONE_VM` child runs on the parent's memory while the parent's other threads run. Option 1's proofs are about the most delicate code the runtime would have.
- Each option adds trusted text (the table above), and a mistake there is one that no proof catches.
- Maintenance: the routine follows Linux's `clone` and `execve`, which the model reads from 6.18 only (`CLAIM.md:327`).

# Alternatives

- **Do nothing.** `std::process` keeps only `abort`, `exit` and `id`. Programs that need a process use option 7 and lose the backend's theorem.
- **Option 2 instead of 1.** It is less work in the runtime, but it leaves proved code running with no theorem and adds `replaced` to `Status`.
- **A `pidfd` design.** `clone` with `CLONE_PIDFD`, `waitid(P_PIDFD)` and `pidfd_send_signal` avoid reused numbers. But no test on numbers can tell a child's descriptor from one that `pidfd_open` made for the program itself, so `pidfd_send_signal` needs the same argument as option 5 and more.
- **Keep children in the model's scope.** The model allows it (README.md:76), but then the theorem would have to cover programs that Rattle didn't compile.

# Prior art

| Project | Takeaway |
|---|---|
| Rust's `std` on Unix | `Command` forks and reports a failed `exec` through a `CLOEXEC` pipe, or uses `posix_spawn` when it can. The API above is its minimal subset. |
| musl's `posix_spawn` | The same `clone(CLONE_VM \| CLONE_VFORK)` as option 1, on a small stack, with a `CLOEXEC` pipe for the error. |
| glibc's `posix_spawn` | `CLONE_VM \| CLONE_VFORK` on its own stack, with the error passed back in shared memory, as option 1 proposes. |
| Go's `syscall.forkExec` on Linux | A raw vfork-style `clone`, and a pipe for the child's error number. Like option 1, the child runs only code written for it. |
| This repo's x86 model | Already has `fork`, `vfork`, `execve`, waits and scopes (`x86-model/x86-user/README.md:72-76`). Rattle's side is what is missing. |

CompCert's theorem treats each call into libc, `posix_spawn` included, as an event of the trace, which is how option 1 sees the request. It trusts libc for what the call does, and option 1 proves that of its routine instead. Each of the libraries above keeps the child's code to a few system calls, and that is the property option 1 would prove.

# Unresolved questions

1. **Scope of A3.** May a verdict cover a program that starts others, with the started program outside the theorem as under `Scope.alone`? If not, the answer is option 6 or 7, and #237 closes as "not in proved code".
2. **The shape.** One request carried out by the runtime (option 1), or Linux's own rows (option 2)?
3. **Its name.** `spawn` is taken by threads (`Operations.antt:73`). Is `spawn_process` plain enough under `NAMING.md`?
4. **`SIGCHLD`.** Keep it, and prove that nothing blocks it while a child may end? Or use exit signal 0 and `__WALL`, which the model doesn't count as a known child (`Children.lean:24`)?
5. **`kill`.** Is a `SIGKILL` that the program's own call sends to itself covered as one from outside? Who writes that lemma against `DETAILS.md:65`?
6. **Inherited descriptors.** std opens files and sockets with `CLOEXEC` (`fs/file.rt:36`, `net/socket.rt:31-37`), but `os::linux::open` doesn't require it. Is a raw descriptor that a child inherits just a world effect, or should `spawn_process` close every descriptor above 2 that its moves don't name?
7. **The child's start.** Reset `SIGPIPE` and the mask as Rust does, or let the contract say that the child inherits them?
8. **Windows.** Is `Unsupported` until the Windows API model lands acceptable?

# Revisions

- 2026-12-20: first draft, after a first attempt at #237 found the block.
