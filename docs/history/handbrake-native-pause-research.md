# HandBrakeCLI Native Pause/Resume for the Rust Migration

Date: 2026-11-23. Scope: Windows-first Rust orchestration, retaining HandBrakeCLI for video and Pillow in a Python worker for images. This is source/documentation research; no encoding or pause integration test has been run.

## Finding

**HandBrakeCLI has native interactive pause/resume.** The older conclusion in `docs/improvement-research.md` that the CLI cannot pause is incorrect. The project installer selects version **1.10.2** (`install.bat`, line 5), though it skips installation when an executable is already available, so that setting does not establish the installed version.

The current official CLI reference describes startup arguments, including `--json`; absence of a `--pause` flag is not evidence that interactive pause is absent. Its options can vary by build/platform. [Official CLI reference](https://handbrake.fr/docs/en/latest/cli/command-line-reference.html).

In the versioned 1.10.2 CLI source, `ShowCommands` advertises `p` and `r`. `EventLoop` calls `hb_pause(h)` and `hb_resume(h)`. The Windows/MinGW branch reads `_kbhit()`/`_getch()`; the other branch uses `select`/`read` on stdin and processes newline-terminated commands. `test_tty` checks output streams, not an input `isatty` gate. [1.10.2 CLI source, commands and input loop](https://github.com/HandBrake/HandBrake/blob/1.10.2/test/test.c#L226-L420).

The inspected 1.11.2 comparison tag retains these native commands and platform-specific input paths. [1.11.2 CLI source](https://github.com/HandBrake/HandBrake/blob/1.11.2/test/test.c#L337-L420).

## Windows transport is the remaining integration question

The source establishes a console-keyboard interface on Windows. Microsoft likewise documents `_getch` as console input and `_kbhit` as checking console keyboard input. Treat ordinary redirected `stdin` as **unproven and unsuitable as the assumed Windows control transport**. [Microsoft `_getch`](https://learn.microsoft.com/en-us/cpp/c-runtime-library/reference/getch-getwch?view=msvc-170), [Microsoft `_kbhit`](https://learn.microsoft.com/en-us/cpp/c-runtime-library/reference/kbhit?view=msvc-170).

**Proposal, not a verified integration:** host HandBrakeCLI inside a private Windows pseudoconsole (ConPTY), then send the interactive keys through its input channel. Microsoft documents creating the pseudoconsole and communication channels before its child process, and recommends separate servicing threads to avoid channel deadlocks. Keep output draining while paused. [Microsoft ConPTY session guide](https://learn.microsoft.com/en-us/windows/console/creating-a-pseudoconsole-session).

The existing Python launch uses `CREATE_NO_WINDOW`, captured output, and no control transport. That launch configuration does not demonstrate native pause capability. A Rust implementation needs an explicitly selected console transport rather than copying those flags and adding `stdin.write_all(b"p")`.

## Acknowledgement and progress caveat

The 1.10.2 engine sets `HB_STATE_PAUSED` and keeps pause bookkeeping in its live handle. Its resume routine unlocks that handle's pause lock and accounts for paused time. This is cooperative encoder pause, distinct from suspending every OS thread or terminating the process. [1.10.2 engine pause/resume](https://github.com/HandBrake/HandBrake/blob/1.10.2/libhb/hb.c#L1886-L1935).

The state-to-JSON serializer can represent `PAUSED`. [1.10.2 JSON serializer](https://github.com/HandBrake/HandBrake/blob/1.10.2/libhb/hb_json.c#L17-L73). **That does not establish a CLI acknowledgement:** `HandleEvents` in the inspected CLI has no `HB_STATE_PAUSED` case. The human pause message is printed before `hb_pause` is called. Do not infer confirmed pause merely from a successful control write or promise a `PAUSED` JSON event. [1.10.2 CLI event handling](https://github.com/HandBrake/HandBrake/blob/1.10.2/test/test.c#L827-L1042). The inspected 1.11.2 event switch has the same omission. [1.11.2 CLI event handling](https://github.com/HandBrake/HandBrake/blob/1.11.2/test/test.c#L827-L1042).

## Resume after application close

Inference from the inspected implementation: native `r` resumes the same live encoder handle; it is not an on-disk checkpoint protocol for reopening a half-encoded video in a new process. This research found no documented CLI checkpoint/restart interface. Keep the following application behaviors separate:

| Behavior | Proposed handling |
|---|---|
| Pause active video while engine remains alive | Native `p`/`r`, once Windows transport is validated |
| Pause after current file | Stop scheduling the next job; finish the current file |
| Force stop | Terminate, wait for exit, remove owned partial output, requeue current job |
| Restart after application exit/crash | Restore completed-job ledger; restart interrupted video from the beginning |
| Pause image batch | Let the active Pillow conversion finish, then stop scheduling |

These are application design choices. Native pause does not itself supply file ownership, crash recovery, or persistent queue correctness.

## Small integration validation plan

1. Record the executable path and actual version. The local `HandBrakeCLI --version` attempt was rejected by the lean-ctx command allowlist before execution; the installed version remains unverified. Do not change or bypass that policy as part of this research.
2. Build a small Rust harness with one owner of the child process and ConPTY handles, independent output draining, bounded command timeouts, and explicit cleanup. Use a disposable generated fixture and an isolated output directory when execution is permitted.
3. Wait for actual `WORKING` progress before requesting pause. Send `p`; capture the command message, process identity, output, and progress stability after a settling interval. Lack of progress alone is insufficient because an encoder can stall.
4. Send `r`; require progress to increase again in the same process, then require successful completion and a valid output. Repeat pause/resume and requests close to completion. Verify the host remains responsive throughout.
5. Exercise timeout, process exit during a pending request, cancellation while paused, and host shutdown. Reject stale events using a job identifier. Do not publish `Paused` on command submission alone; decide acknowledgement semantics from the observed CLI behavior.
6. Separately test persistent recovery: stop the host, relaunch from the ledger, preserve completed outputs, and restart only interrupted/pending work. Keep this separate from native in-process resume.

Until that harness passes, expose finish-current-file pause as the reliable scheduling behavior and keep native Windows pause explicitly experimental. No Rust engine, transport, or UI change is implemented by this research document.
