# Changelog

## [0.2.2](https://github.com/quenzvezda/Batch-Organize-Compress/releases/tag/v0.2.2) — 2026-12-01

- Refreshed the desktop UI with a compact sidebar, quick runtime strip, flush workspace toolbar, dynamic window title progress/ETA, JetBrains-style two-pane Settings dialog, and live English/Indonesian localization.
- Updated Apache-2.0 license copyright and installer metadata; cleaned up static-analysis false positives in `settings` and `metadata` tests.

## [0.2.1](https://github.com/quenzvezda/Batch-Organize-Compress/releases/tag/v0.2.1) — 2026-12-01

- Batch Mover is a native Windows desktop application with image and video conversion, batch organization and renaming, and a recoverable queue.
- Input scanning, archive extraction, and batch processing now run as separate steps. Extraction keeps the extracted folders in Input and moves the original archive volumes to Archived originals.
- The Windows packaging script builds a per-user installer and portable ZIP with 7-Zip. First-run setup can download the pinned HandBrakeCLI.
- The repository uses Cargo's standard source and test layout. Compatibility tests compare Rust output against recorded fixtures from the former Python app.
