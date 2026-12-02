# Roadmap

Features that are decided or under discussion. When an item ships, it moves to
`CHANGELOG.md` and is removed from here.

Last reviewed 2026-12-02. Shipped in 0.2.3: keep the PC awake, more video formats and
WMV recording dates, reporting and archiving non-media files, the size summary, WebP,
keeping the source JPEG when re-encoding does not shrink it, and dropping a folder to set
Input or Output. Since then (unreleased): `Move to Archived originals` runs on a worker
thread with progress and Stop, and stays available in the queue once the batch is planned.

| # | Feature | Effort | Status |
| --- | --- | --- | --- |
| 1 | Drag files from Explorer to move them into Input | Large | Decided |
| 2 | Images with transparency keep it | Medium–large | Open |
| 3 | HEIC images | Large | Needs research |
| 4 | Per-group actions (retry a folder's failures, open its output) | Medium | Later (see `rust-engine.md`) |
| 5 | Drop on a specific field instead of the whole window | Small–medium | Open |

## 1. Drag files from Explorer to move them into Input — Decided

Dropping files or folders on the window moves (not copies) them into Input, so Input no
longer has to be arranged by hand in Explorer. Builds on the drop overlay of 0.2.3, which
today only accepts one folder as Input or Output.

Decided:

- Loose files go into Input itself, never into Output.
- Before moving, a confirmation states how many items and how much data will move, and
  warns that a move to another drive copies and then deletes, which takes a while for
  large videos. There is no undo; the confirmation is the safeguard.
- While moving, a progress bar shows the item being moved and the overall progress.
- Not allowed while a queue is open (running, paused or ready), so the queue's source
  never changes under it. The drop then only gives a notice.

To settle while implementing:

- Name collisions in Input: the recommendation is to skip the item and list it, never
  replace, as `Move to Archived originals` does.
- The move can reuse `mover::Mover`, which already runs `input::move_other` (rename on one
  volume, verified copy then delete across volumes) on a thread the engine owns, with
  progress events and Stop, for `Move to Archived originals`.
- The drop chooser then offers *Use as Input*, *Use as Output* and *Move into Input*.

## 2. Images with transparency keep it — Open

Today every image becomes JPEG, so PNG and WebP transparency is dropped (accepted for
0.2.3). The new milestone: an image with an alpha channel that is actually used keeps it,
with lossy compression like JPEG.

Questions:

- Output format: lossy WebP (with alpha) is the obvious candidate. A pure-Rust lossy WebP
  encoder does not exist yet; `image-webp` encodes lossless only, and libwebp is a C
  library (BSD-3-Clause, no licence problem, but a native build dependency). AVIF is an
  alternative (`ravif`, pure Rust, slower).
- Which images qualify: any alpha channel, or only one with at least one pixel below 255?
  The second avoids changing format for PNGs that carry an unused alpha channel.
- Names: the output extension then differs per file (`.jpg` / `.webp`), which Rename and the
  collision checks must handle, as they already do for animated GIFs.

## 3. HEIC images — Needs research

HEIC is an image format (an HEIF container holding HEVC-compressed images, the default
photo format of iPhones), not video. HandBrake does not read it and no mature pure-Rust
HEVC decoder exists. Options known so far:

- Bundle libheif + libde265: works offline everywhere, but adds native libraries under
  LGPL and HEVC patent questions to the installer.
- Windows WIC: no bundled code, but needs Microsoft's HEIF Image Extensions and HEVC Video
  Extensions (a paid Store add-on on many PCs), so it works on some PCs and not others.
- Leave HEIC to `Move to Archived originals` or a copy, as today.

Research to do: licences and binary size of libheif/libde265 builds for Windows x64, how
reliably WIC decodes HEIC with and without the extensions, and how iPhone HEIC features
(grids of tiles, depth maps, Live Photo pairs with a `.mov`) affect each option.

## 4. Per-group actions — Later

Retry the failed files of one folder and open its output folder, from the group view. Noted
as planned in [rust-engine.md](rust-engine.md#conversion-queue).

## 5. Drop on a specific field — Open

winit 0.30 (used by eframe 0.33) does not pass the cursor position to its Windows drop
handler, so 0.2.3 makes the whole window the drop target and asks what the folder is for.
Matching a drop to the field under the cursor would need either a newer winit that reports
the position, or reading `GetCursorPos` during the drag and converting it to window points.
Only worth it if the chooser proves slow in daily use.
