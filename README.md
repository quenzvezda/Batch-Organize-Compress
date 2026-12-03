# Batch Mover

<img src="assets/logo/icon/png/batch-mover-256.png" alt="" width="72" align="right">

Batch Mover is a native Windows desktop app for organizing, renaming, and converting files in batches. Scan a folder, handle its archives, then run the batch from a single queue.

[![Windows CI](https://github.com/quenzvezda/Batch-Organize-Compress/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/quenzvezda/Batch-Organize-Compress/actions/workflows/ci.yml)
[![Latest release](https://img.shields.io/github/v/release/quenzvezda/Batch-Organize-Compress)](https://github.com/quenzvezda/Batch-Organize-Compress/releases/latest)

## Features

- **Organize and rename** — Flatten nested folders within each top-level folder and number files in natural sort order.
- **Convert or copy** — Resize images to JPEG (lossless WebP when their transparency is used), encode videos to MP4 with a HandBrake preset, or copy files in their original formats.
- **Extract archives** — Handle ZIP, 7z, RAR, TAR, compressed TAR, and multi-volume sets. Use the local password vault for encrypted archives.
- **Resume interrupted work** — Pause after active jobs finish, stop and requeue active work, restore a saved queue, or retry failures.
- **Review progress** — Browse jobs by folder, see video encoding progress, and optionally play a sound or schedule a shutdown when finished.

## Install on Windows

Download the Windows x64 installer or portable ZIP from a [GitHub release](https://github.com/quenzvezda/Batch-Organize-Compress/releases). Each release built by the release workflow carries both, with a `SHA256SUMS.txt`. An older release may list source archives only; for that version, use the [build instructions](#build-from-source).

The installer runs per user and bundles 7-Zip. To use the portable package, extract it and open `Batch Mover.exe`. On first launch, **Set up tools** checks 7-Zip for archives and can download HandBrakeCLI for video conversion. Image conversion and file copying run inside Batch Mover.

## Run a batch

1. Choose an **Input** folder and select **Scan input** to see its folders, media, and archive sets.
2. If archives are detected, choose **Archived originals** and select **Extract archives**. Successfully extracted folders stay in Input, and the corresponding original archive volumes move to Archived originals. Resolve failures with **Retry failed** before starting the batch.
3. Choose an **Output** folder, set **Convert**, **Re-organize**, and **Rename** as needed, then select **Start batch**. Enable **Start batch after extraction** if you want the app to start as soon as extraction succeeds.

Use a local output volume that supports hard links, such as NTFS. Settings, saved queues, the default password vault, and logs are stored in `%LOCALAPPDATA%\BatchMover`.

## Build from source

Install stable [Rust](https://www.rust-lang.org/tools/install) (1.88 or newer) with the Windows MSVC toolchain and the MSVC build tools with a Windows SDK. Then run these commands in PowerShell.

```powershell
git clone https://github.com/quenzvezda/Batch-Organize-Compress.git
cd Batch-Organize-Compress
cargo run --locked
```

Use `cargo build --release --locked` for `target\release\batch-mover.exe`, or `start-rust.bat --build` to create `Batch Mover.exe` in the checkout. See the [installer guide](docs/installer.md) to package the installer and portable ZIP.

## Documentation

- [Architecture and recovery](docs/rust-engine.md)
- [Installer and packaging](docs/installer.md)
- [Diagnostics and troubleshooting](docs/debugging.md)
- [Contributing](CONTRIBUTING.md)
- [Changelog](CHANGELOG.md)
- [Roadmap](docs/roadmap.md)

## License

Copyright © 2026 Rama Almer Felix ([quenzvezda@gmail.com](mailto:quenzvezda@gmail.com)).

Batch Mover is licensed under the [Apache License, Version 2.0](LICENSE). Third-party components retain their own licenses. See the [third-party notices](installer/THIRD-PARTY-NOTICES.txt) for 7-Zip and HandBrakeCLI.
