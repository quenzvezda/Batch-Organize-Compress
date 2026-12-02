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
| 1 | HEIC images | Large | Needs research |
| 2 | Drop on a specific field instead of the whole window | Small–medium | Open |

## 1. HEIC images — Needs research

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

## 2. Drop on a specific field — Open

winit 0.30 (used by eframe 0.33) does not pass the cursor position to its Windows drop
handler, so 0.2.3 makes the whole window the drop target and asks what the folder is for.
Matching a drop to the field under the cursor would need either a newer winit that reports
the position, or reading `GetCursorPos` during the drag and converting it to window points.
Only worth it if the chooser proves slow in daily use.
