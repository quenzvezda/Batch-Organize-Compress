# Changelog

## Unreleased

- A `.ts` file is a video only when it starts like an MPEG transport stream (sync byte 0x47 at offsets 0 and 188). A TypeScript `.ts` file is listed with the other non-media files in the Input inventory and left out of a converting batch (`non_media_left_out`) instead of failing as a HandBrake job. `m2ts` and `mts` are still recognized by their extension.
- **Move to Archived originals** no longer freezes the window: the files move on a thread of the engine's while a card shows the file being moved, *3/120 files · 1.2 GB of 4.8 GB*, an overall bar and **Stop**. Stop finishes the file in progress and leaves the rest in Input (reported as kept, `Stopped`). Scanning, planning, starting and a second move wait until the move ends. `non_media_move_started` logs the start; `non_media_archived` now also logs `stopped`.
- **Move to Archived originals** is also offered once a batch is planned: the queue overview shows the files the plan left out (Ready, Finished or Stopped, nothing running) with the same button and confirmation. It moves exactly those files, the plan stays as it is, and the moved files leave the queue's list in the checkpoint. `non_media_move_started` logs `source` (`scan` or `queue`).
- A folder of the queue has its own actions beside its status: **↻ Retry failed** queues only that folder's failed files (and extracts its archive again) while the other failures stay as they are, and 🗁 opens the folder its files go to. Retrying one folder never plans the whole queue anew; `command_received` logs `retry_failed` with `scope` (`all` or `jobs`) and the number of jobs.
- Images with transparency keep it: a PNG, WebP, still GIF or 32-bit BMP with at least one partly or fully transparent pixel becomes a lossless WebP with its alpha (resized on premultiplied colours, EXIF kept) and is published as `.webp` under its planned name, e.g. `Album 3.webp` beside `Album 2.jpg`. An alpha channel that is opaque everywhere still gives a JPEG. A PNG or WebP that needs no resize is published as it is when the WebP would not be smaller. Lossless because `image-webp`, the pure-Rust encoder already built in, has no lossy mode; a lossy phase stays open in `docs/roadmap.md`. A `.webp` name that is already taken fails that image only. `conversion_staged` logs `format` (`jpeg`/`webp`) and `alpha`.
- Drop files or folders from Explorer on the window and choose **Move into Input** to move (not copy) them into Input under their own names, a folder with its structure. A confirmation first says how many files in how many folders and how much data will move, that there is no undo, and when Input is on another drive that each file is copied, checked and deleted; it lists the items that will be skipped (already in Input, inside or around Input, links, missing). A folder on Input's drive moves by one rename; across drives file by file, removing the emptied folders. The move shares the progress card and **Stop** of **Move to Archived originals**, is refused while a queue is open, logs `drop_move_started` and `drop_move_finished`, and scans Input again. One dropped folder still offers *Use as Input* and *Use as Output*.
- HEIC/HEIF photos can be converted to JPEG in builds with the `heic` Cargo feature (experimental, off by default; pure-Rust decoder, see `docs/heic.md`). A HEIC whose transparency is used becomes a lossless WebP like other images.

## [0.2.3](https://github.com/quenzvezda/Batch-Organize-Compress/releases/tag/v0.2.3) — 2026-12-02

- Drop a folder from Explorer on the window to use it as Input or Output (prototype: the whole window is the drop target, and dropped files are not moved yet).
- A JPEG that needs no resize is published as it is when converting it would not make it smaller, instead of losing quality to a second encode that is as large or larger. `conversion_staged` logs `kept_original` and `encoded_bytes`.
- WebP images convert to JPEG like PNG (transparency is dropped). Animated WebPs are copied unchanged with their `.webp`, like animated GIFs.
- A finished batch shows its size change in the status, e.g. *1240 files · 18.4 GB → 6.1 GB (67% smaller)*, and `batch_finished` logs the same sums. Each published file's size is kept in the checkpoint (`output_size`).
- A converting batch no longer drops other files silently. The Input inventory lists the files that are not images or videos by type and can move them to Archived originals (same folder path, nothing replaced); planning the batch logs `non_media_left_out` and says how many stay in Input.
- More video files convert: `m4v`, `3gp`, `webm`, `wmv`, `ts`, `m2ts`, `mts`, `mpg`, `mpeg` and `flv` join `mp4`, `mov`, `mkv` and `avi`. The recording date is restored for every container that keeps one, now including WMV (ASF File Properties creation date); MPEG-TS, MPEG-PS and FLV keep none, so their encodes carry no restored date.
- Windows no longer sleeps in the middle of a batch: **Keep the PC awake while a batch runs** (Settings → General, on by default) holds off the idle sleep timer while a batch runs, finalizes or pauses. The screen can still turn off.
- Animated GIFs are no longer flattened into a still JPEG: a scan copies them unchanged with their `.gif` extension and says so in a notice, and the converter refuses an animated GIF saved under another extension. Still GIFs convert to JPEG as before.

## [0.2.2](https://github.com/quenzvezda/Batch-Organize-Compress/releases/tag/v0.2.2) — 2026-12-01

- Refreshed the desktop UI with a compact sidebar, quick runtime strip, flush workspace toolbar, dynamic window title progress/ETA, JetBrains-style two-pane Settings dialog, and live English/Indonesian localization.
- Updated Apache-2.0 license copyright and installer metadata; cleaned up static-analysis false positives in `settings` and `metadata` tests.

## [0.2.1](https://github.com/quenzvezda/Batch-Organize-Compress/releases/tag/v0.2.1) — 2026-12-01

- Batch Mover is a native Windows desktop application with image and video conversion, batch organization and renaming, and a recoverable queue.
- Input scanning, archive extraction, and batch processing now run as separate steps. Extraction keeps the extracted folders in Input and moves the original archive volumes to Archived originals.
- The Windows packaging script builds a per-user installer and portable ZIP with 7-Zip. First-run setup can download the pinned HandBrakeCLI.
- The repository uses Cargo's standard source and test layout. Compatibility tests compare Rust output against recorded fixtures from the former Python app.
