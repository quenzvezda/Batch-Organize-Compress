# Contributing to Batch Mover

Batch Mover is a single Cargo package with an eframe/egui desktop executable and a library used by the app and integration tests. Windows x64 with the MSVC toolchain is the supported build and test target.

## Development setup

Follow the [build instructions](README.md#build-from-source). Install Python 3.12 for the test processes and Windows script smoke tests. The checks use its standard library.

```powershell
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --all-targets -- --test-threads=2
python -m unittest discover -s scripts/tests
```

The default checks use synthetic files under temporary directories. Two test threads keep unrelated work from competing with the queue latency checks, which allow 100 ms locally and 500 ms when `CI` is set (shared CI runners). See the [integration test guide](docs/rust-engine.md#checks) for opt-in tests that run HandBrakeCLI, FFmpeg, or 7-Zip. Use a disposable Input folder when testing extraction in the GUI.

## Repository layout

| Path | Contents |
| --- | --- |
| `src/main.rs`, `src/ui.rs`, `src/ui/` | Desktop entry point, egui interface, and tool setup |
| `src/lib.rs`, `src/engine.rs` | Library modules and the background engine that owns the job queue |
| `src/input.rs`, `src/planner.rs`, `src/archive.rs`, `src/worker.rs` | Input scanning, output planning, archive processing, and worker lifecycles |
| `tests/` | Rust integration tests and synthetic fixtures |
| `assets/`, `config/` | Icons, completion sound, HandBrake presets, and an empty vault template |
| `scripts/`, `installer/` | Windows tooling and Inno Setup packaging |
| `docs/` | Current technical guides and historical migration notes |

The UI sends commands and displays snapshots from the engine. Keep filesystem and process work in the engine or its workers. Preserve the queue's no-overwrite and restart behavior when changing planning, staging, or publication. See [architecture and recovery](docs/rust-engine.md#ownership-and-recovery).

## Release

A release is a version bump commit, a `vX.Y.Z` tag on it, and a push of that tag. The Release workflow then builds the installer and portable ZIP and publishes them on GitHub; see [Release on GitHub](docs/installer.md#release-on-github).

## Report a bug

Include the Batch Mover version, Windows version, steps to reproduce, and relevant log events from **Open logs**. Use [the diagnostics guide](docs/debugging.md) to filter a log. Remove private paths and filenames before sharing. Keep password vaults, checkpoints, and private sample files out of issues and commits.
