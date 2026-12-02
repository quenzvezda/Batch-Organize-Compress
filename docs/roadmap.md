# Roadmap

Features that are decided or under discussion. When an item ships, it moves to
`CHANGELOG.md` and is removed from here.

Last reviewed 2026-12-02. Shipped in 0.2.3: keep the PC awake, more video formats and
WMV recording dates, reporting and archiving non-media files, the size summary, WebP,
keeping the source JPEG when re-encoding does not shrink it, and dropping a folder to set
Input or Output. Done since then and waiting for the next release (see the Unreleased
section of `CHANGELOG.md`): `.ts` files count as videos only by their content,
`Move to Archived originals` runs on a worker thread with progress and Stop, the same move
is offered in the queue once a batch is planned, files and folders dropped on the window
can be moved into Input, a folder of the queue can retry its own failures and open its
output, images whose transparency is used keep it as lossless WebP, HEIC images
decode in builds with the experimental `heic` feature, the Input inventory is a folder
tree, and an archive's contents can be listed in that tree without extracting it. None of
these is planned any more; what remains is below.

| # | Feature | Effort | Status |
| --- | --- | --- | --- |
| 1 | HEIC images | Medium (remaining) | Experimental (`heic` build feature) |
| 2 | Drop on a specific field instead of the whole window | Small–medium | Waiting for eframe on winit 0.31 |
| 3 | Lossy output for transparent images | Medium | Open |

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

## 2. Drop on a specific field — Waiting for eframe on winit 0.31

winit 0.30 (used by eframe 0.33) does not pass the cursor position to its Windows drop
handler, so 0.2.3 makes the whole window the drop target and asks what the drop is for.
Matching a drop to the field under the cursor needs that position.

Research (2026-12-02): winit 0.31, in beta at the time of writing, replaces the drop events
with `DragEntered`, `DragMoved`, `DragDropped` and `DragLeft`, which carry a `position`.
eframe 0.33 is still on winit 0.30.13. The plan is to wait for an eframe release on winit
0.31 and route the drop by that position, rather than reading `GetCursorPos` during the drag
and converting it to window points by hand. Until then the chooser stays; it is only worth
doing earlier if the chooser proves slow in daily use.

## 3. Lossy output for transparent images — Open

An image whose transparency is used is published as a lossless WebP, because `image-webp`,
the pure-Rust encoder already built in, writes lossless only (see
[image-conversion.md](image-conversion.md#transparency-and-the-webp-output)). For photo-like
transparent content that is large: in the Pillow parity fixtures a 250×167 picture with used
transparency became a 94 KB WebP, against 11.5 KB for the same picture as JPEG. A lossy
phase (lossy WebP with alpha) therefore remains open, but no option is free of cost:
`zenwebp`, a pure-Rust lossy WebP encoder, is AGPL-3.0, which this Apache-2.0 application
cannot ship; libwebp (BSD-3-Clause) is a C library, so building would need a C toolchain
again; AVIF through `ravif` is pure Rust but slower to encode (not measured here).
