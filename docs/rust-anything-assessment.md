# rust-anything Assessment

Date: 2026-11-23. Project: Windows CustomTkinter application migrating orchestration to Rust while keeping HandBrakeCLI and Pillow.

## Recommendation

**Adopt the differential-testing approach selectively; do not use the whole-app migration workflow as the architecture for the pause/resume redesign.** A small experiment on deterministic helpers could be useful later. First specify and test the new engine's lifecycle rules directly.

No tool was installed, configured, built, or executed. A shallow source checkout was fetched to a temporary directory solely for inspection. Inspected commit: `1f53428b157e893a017f1432e579ffdcd352e3b7`, verified by `git ls-remote` and the fetched checkout's `HEAD`. Its `Cargo.toml` identifies version 3.3.0, edition 2024, minimum Rust 1.97. [Pinned manifest](https://github.com/erkamyaman/rust-anything/blob/1f53428b157e893a017f1432e579ffdcd352e3b7/Cargo.toml).

## What fits

The project generates scaffolding and bridges, records the original's behavior, and checks a manually or agent-written Rust implementation. It is not an automatic Python-to-Rust translator. [Upstream FAQ](https://github.com/erkamyaman/rust-anything/blob/1f53428b157e893a017f1432e579ffdcd352e3b7/docs/faq.md).

Its whole-app recordings cover command arguments, stdin, stdout/stderr, exit status, and files; additional effect recording can cover selected HTTP, SMTP, and database interactions. These are useful compatibility checks for a future headless batch command. They are not a native CustomTkinter click/event recorder. [Whole-app workflow](https://github.com/erkamyaman/rust-anything/blob/1f53428b157e893a017f1432e579ffdcd352e3b7/docs/whole-apps.md).

Good initial candidates in this repository are deterministic helpers such as `format_size`, `build_conversion_summary`, and `get_parent_folder_name`. Preserve their intentional outputs with Unicode paths, empty inputs, and boundary values. `prepare_output_path`, rename/move operations, conversion, and cleanup need disposable filesystem fixtures rather than being treated as pure functions.

## Coverage boundaries relevant to pause/resume

Upstream explicitly says a passing recording covers only recorded cases; timing and concurrency under load are not compared. Differences between original runs can become wildcards or unordered comparisons. Its prescribed migration preserves original structure first, then redesigns after equivalence. [How it works: limitations and shape](https://github.com/erkamyaman/rust-anything/blob/1f53428b157e893a017f1432e579ffdcd352e3b7/docs/how-it-works.md#what-it-cant-catch).

For this application, that leaves the central requirements unproven: pause acknowledgement, ordering of worker events, duplicate starts, cancellation racing completion, subprocess lifetime, cleanup after file handles close, and recovery after host failure. Matching final text or final files does not establish those properties. Intentional bug fixes can also differ from the recorded original; maintain an explicit distinction between compatibility cases and the new desired behavior.

Selected implementation confirms these boundaries:

- The Python driver's `run_case` constructs a class and invokes its recorded methods sequentially, collecting encoded return values or errors. It also compares normal function results/errors. It is not a scheduler exploring competing thread interleavings or an observer of every internal state change. [Python harness](https://github.com/erkamyaman/rust-anything/blob/1f53428b157e893a017f1432e579ffdcd352e3b7/src/harness_py.rs).
- Python analysis flags thread-related calls as concurrency risk and superclass use as inheritance risk; class extraction records an inheritance blocker. `App(ctk.CTk)` is therefore a poor first bridge candidate. Parsing a class does not establish that GUI inheritance or its live widget objects can cross the generated bridge. [Python analyzer](https://github.com/erkamyaman/rust-anything/blob/1f53428b157e893a017f1432e579ffdcd352e3b7/src/lang/python.rs).
- CLI recording launches child commands with piped streams in a per-case working directory. It can compare resulting filesystem observations, but is not itself a Windows console controller for interactive HandBrake pause. [App recorder](https://github.com/erkamyaman/rust-anything/blob/1f53428b157e893a017f1432e579ffdcd352e3b7/src/app.rs).

## Bridge direction and Windows

The generated Python path lets Python call a Rust extension through PyO3. Scalars and suitable collections cross directly; structured values use the generated encoding layer. This could keep the existing GUI as a temporary caller of Rust helpers. It does not automatically supply the planned Rust-owned engine calling a Python/Pillow worker. [Python code generator](https://github.com/erkamyaman/rust-anything/blob/1f53428b157e893a017f1432e579ffdcd352e3b7/src/codegen_py.rs).

Windows is supported rather than categorically excluded: installation documentation specifies native MSVC CI and real Python extension tests; the GNU target is not exercised by CI. The Python harness recognizes `.dll` and installs `_native.pyd`. [Windows setup](https://github.com/erkamyaman/rust-anything/blob/1f53428b157e893a017f1432e579ffdcd352e3b7/docs/install.md#windows), [Python build implementation](https://github.com/erkamyaman/rust-anything/blob/1f53428b157e893a017f1432e579ffdcd352e3b7/src/harness_py.rs).

A separate C recorder uses `os.fork()` for crash isolation. That code requires platform scrutiny if C recording is selected; it is not evidence that the Python recorder uses fork or that all Windows support is absent. [C harness](https://github.com/erkamyaman/rust-anything/blob/1f53428b157e893a017f1432e579ffdcd352e3b7/src/harness_c.rs). No local installation/build validation was attempted.

## Suggested use here

1. Write the intended engine contract: one owner of batch state; commands and job-identified events; explicit pause request versus acknowledgement; terminate/wait/cleanup/requeue ordering; durable completed-job ledger.
2. Test lifecycle sequences with controlled workers and subprocess fixtures, then validate native HandBrake pause using the Windows transport experiment in `handbrake-native-pause-research.md`.
3. Optionally trial rust-anything on one pure helper in this worktree. Use equivalence cases for behavior we want to preserve, and separate specification tests for improvements. Require Windows bridge tests before depending on the tool.
4. Keep HandBrakeCLI and Pillow intact. Choose Python-to-Rust bindings or a Rust-to-Python worker protocol according to the final ownership design rather than inheriting the migration tool's bridge direction.

The useful contribution is recorded compatibility evidence around selected logic. The new pause/resume state model and resource ownership still need deliberate design and their own tests.
