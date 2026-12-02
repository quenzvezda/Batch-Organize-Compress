# Roadmap

Features that are decided or under discussion. When an item ships, it moves to
`CHANGELOG.md` and is removed from here.

Last reviewed 2026-12-02. Shipped in 0.2.3: keep the PC awake, more video formats and
WMV recording dates, reporting and archiving non-media files, the size summary, WebP,
keeping the source JPEG when re-encoding does not shrink it, and dropping a folder to set
Input or Output. Since then (unreleased): `Move to Archived originals` runs on a worker
thread with progress and Stop and stays available in the queue once the batch is planned,
a folder of the queue can retry its own failures and open its output, images whose
transparency is used keep it as lossless WebP, and files and folders dropped on the window
can be moved into Input.

| # | Feature | Effort | Status |
| --- | --- | --- | --- |
| 1 | HEIC images | Medium (remaining) | Experimental (`heic` build feature) |
| 2 | Drop on a specific field instead of the whole window | Small–medium | Open |

## 1. HEIC images — Experimental

HEIC is an image format (an HEIF container holding HEVC-compressed images, the default
photo format of iPhones), not video. Researched in [heic.md](heic.md): the pure-Rust
decoder heifer (MIT OR Apache-2.0, no C, Rust 1.88) decodes real iPhone, Samsung, Sony and
Xiaomi photos within 47–51 dB of Windows' own decoder, grids, rotation and 10-bit included,
for +0.83 MiB of executable. libheif/libde265 (C, LGPL) and WIC (needs Store extensions)
were rejected.

It is built only with `cargo build --features heic` (off by default): `.heic` and `.heif`
then convert to JPEG like other images, upright, with EXIF Orientation 1, colours converted
to sRGB; sequences are refused. Without the feature nothing changes.

Before it is switched on: more real-device samples (recent iPhones, HDR, Android), the cost
of the Display P3 → sRGB conversion (half of a 12 MP decode), EXIF blocks above 64 KB, 200 MP
photos above the pixel limit, copying sequences unchanged, a CI job with the feature, and the
HEVC patent question (see [heic.md](heic.md#before-shipping)).

## 2. Drop on a specific field — Open

winit 0.30 (used by eframe 0.33) does not pass the cursor position to its Windows drop
handler, so 0.2.3 makes the whole window the drop target and asks what the folder is for.
Matching a drop to the field under the cursor would need either a newer winit that reports
the position, or reading `GetCursorPos` during the drag and converting it to window points.
Only worth it if the chooser proves slow in daily use.
