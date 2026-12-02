# GIF conversion

> **Status (2026-12-02):** Stage 1 is implemented. Stage 2's behaviour is decided (see
> [Decisions](#decisions-2026-12-02)), its quantizer and quality mapping wait for the
> benchmark. Once Stage 2 ships, animated GIFs are converted instead of copied; the copy
> remains as the fallback when the result would not be smaller.

## Behaviour before Stage 1

`.gif` is an image kind (`model::media_kind`), so the planner gives its output a `.jpg`
extension (`planner.rs`, `Kind::Image => relative.set_extension("jpg")`) and
`image_convert::convert` decodes it through the `image` crate, which yields **the first
frame only**, composed on its canvas. Alpha is dropped without compositing, as with every
other source (see [image-conversion.md](image-conversion.md)), so transparent pixels show
whatever palette colour sits under them.

For a still GIF this is acceptable and still applies. For an animated GIF the animation
was lost and nothing told the user: the job succeeded and the output was a still JPEG.

## Stage 1: stop flattening animated GIFs (implemented)

No animated GIF is turned into a still image, and the user is told which ones were not
converted.

- **At the scan**, with Convert on, every file named `.gif` (any case) is read by
  `image_convert::is_animated_gif`: the `gif` crate with `skip_frame_decoding(true)` reads
  the block headers and stops at the second frame. The image data is skipped, not decoded,
  so this costs one read of the file and no pixel memory. Other image names are not
  opened, so the scan reads nothing more for a batch of JPEGs.
- **One frame** (or a file that is not a GIF, or breaks before a second frame): an image
  job as before, converted to JPEG. Its errors are reported by the converter as before.
- **More than one frame**: planned as a **copy** (`Kind::Copy`). It is renamed, moved and
  numbered like any other file, but keeps its bytes and its `.gif` extension, so it no
  longer collides with a JPEG of the same name. In the queue it stays under Images with a
  COPY badge.
- The scan logs `animated_gifs_copied` (`count`, the first 50 `paths`, `truncated`) and
  shows a notice: *N animated GIFs will be copied unchanged: converting them to JPEG would
  keep only their first frame.* With Convert on, a copy job is always such a GIF. Files of
  an archive extracted again after the batch started are logged with their own record.
- **By content**: the converter identifies formats by content, so an animated GIF under
  another name (`.png`, `.jpg`) reaches it as an image job. It is refused with
  `image_convert::ANIMATED_GIF` instead of being flattened; the message says to rename it
  to `.gif` and scan again. A `.gif` that became animated after the scan fails the same way.
- Convert Off is unchanged: every file is copied and none is read.

Tests: `image_convert::tests::an_animated_gif_is_detected_and_not_flattened`,
`planner::tests::animated_gifs_are_copied_with_their_extension_while_still_ones_convert`,
`engine::tests::an_animated_gif_is_copied_unchanged_with_a_notice_and_a_log`.
The Pillow parity fixture `animated.gif` became the one-frame `palette.gif`, since Pillow
flattens what this converter now refuses.

Not in Stage 1: transparency of still GIFs and any GIF output. Since then, a still GIF
whose transparent index is used becomes a lossless WebP with its transparency, like a PNG
(see [image-conversion.md](image-conversion.md#transparency-and-the-webp-output)); one
without transparency still becomes a JPEG.

## Stage 2: GIF to GIF, resized and compressed (research)

### Use the `gif` crate or write our own?

**Use the `gif` crate for the format, write the pipeline ourselves.**

`gif` 0.14.2 (image-rs, `MIT OR Apache-2.0`) is already in `Cargo.lock` as a dependency of
`image`, together with `weezl` 0.1.12 (LZW, `MIT OR Apache-2.0`) and `color_quant` 1.1.0
(NeuQuant, `MIT`). All three licences allow use, modification and distribution in this
Apache-2.0 application; the obligation is to keep their copyright and licence notices.
`installer/THIRD-PARTY-NOTICES.txt` lists only the bundled tools today, not the Rust
crates compiled into the executable; that gap applies to every crate, not to `gif` alone.
Since Stage 1, `gif` is a direct dependency, but it adds no new crate to the build.

What it already does well, and what writing it again would only add risk to:

- Parsing the container: logical screen, global and local palettes, Graphic Control
  Extension (delay, disposal, transparent index), interlacing, NETSCAPE loop count, XMP and
  ICC blocks, a memory limit for decoding.
- LZW decoding and encoding (through `weezl`), the part where most hand-written GIF
  encoders get the code-size switches or clear codes wrong.
- Writing frames from **our own palette and indices**: `Frame::from_palette_pixels` (local
  palette) and `Frame::from_indexed_pixels` (global palette), with `left`, `top`, `width`,
  `height`, `delay`, `dispose` and `transparent` set per frame.

What it does not do, and what Stage 2 has to build:

| Piece | `gif` / `image` today | Needed |
| --- | --- | --- |
| Compositing frames (disposal Keep, Background, Previous) | `image::codecs::gif::GifDecoder` as `AnimationDecoder::into_frames()` gives full-canvas RGBA frames with their delays, one at a time | Reuse it, or composite ourselves from `gif::Decoder` if its per-frame canvas allocation is too slow |
| Resizing | none | Same `thumbnail` rule as JPEG (never enlarge), applied to every frame; alpha must be resized with the colour (premultiplied), unlike the JPEG path |
| Colour quantization | `Frame::from_rgba_speed`: exact palette when ≤ 256 colours, otherwise NeuQuant per frame | A quantizer chosen by benchmark (below), with a palette shared across frames where possible so colours do not flicker |
| Frame-difference optimization | none: `image`'s `GifEncoder` writes every frame full canvas with disposal Background | Crop each frame to the rectangle that changed, make unchanged pixels transparent, disposal Keep. This is where most of the size saving of tools like gifsicle comes from |
| Transparency | 1-bit; any alpha > 0 is opaque | Same 1-bit rule, with a threshold (e.g. alpha < 128 transparent) after resizing |
| Size guard | none | If the result is not smaller than the source, keep the source (copy) |

This is also why `image`'s own `GifEncoder` is not enough: re-encoding a resized animation
through it usually gives a file **larger** than the source, because every frame is stored
in full and re-quantized on its own.

Writing a GIF codec from scratch would mean re-implementing and re-testing what `gif` and
`weezl` already cover (malformed files, LZW edge cases, memory limits) for no feature we
need. The parts that decide output size and quality, quantization and frame optimization,
are not in the crate either way, so that is where our own code belongs.

### Quantizer candidates

To be measured, not decided:

- `color_quant` (NeuQuant, `MIT`): already built; per-frame palettes, quality varies with
  `speed`.
- A median-cut or k-means quantizer with a permissive licence (candidates such as
  `quantette` or `exoquant`; licence, maintenance and speed to be checked before use).
- Own median-cut over all frames: one global palette, no flicker, simple to test.

Excluded by licence: `imagequant`/libimagequant (GPL-3.0-or-later or commercial) and
`gifski` (AGPL-3.0). `gifsicle` (GPL-2.0) could only be called as a separate executable,
like HandBrakeCLI, which would add a tool to set up and bundle.

### Decisions (2026-12-02)

- **Every GIF goes through this converter.** HandBrake is assumed not to read GIF, so
  there is no MP4 route; an animated GIF's output is a GIF.
- **Pause and Force stop work as for every image job today** (see
  [rust-engine.md](rust-engine.md#batch-controls)): Pause lets the GIFs in progress
  finish; Force stop discards them, and Resume converts them again from the first frame.
  No resume inside a file. `cancel` is still checked between frames, only so that Force
  stop and app close take effect within a frame instead of after the whole animation.
- **Parallel**: GIF jobs are image jobs, so they run side by side under the existing
  *Parallel images* setting (Auto or Fixed) and the memory budget; no separate setting.
  This only stays safe if `memory_estimate` is right for GIFs (below).
- **Quality**: one slider for JPEG and GIF if a mapping from the JPEG quality value to the
  GIF settings (colours, dithering, lossy strength) gives sensible results across the
  benchmark samples; a separate GIF setting only if it does not. *Maximum size* means the
  same for both and is shared.

### Memory

Animated GIFs of tens of MB with 60 to several hundred frames are common. The file itself
is small next to its decoded frames: an 800×600 canvas is 1.9 MB per frame in RGBA, so
300 frames held at once would be about 576 MB, per job, before resizing.

So frames are never held all at once:

1. **Pass 1** decodes and resizes frame by frame and only feeds the colours into the
   palette builder (or a sample of them).
2. **Pass 2** decodes and resizes again, maps each frame onto the palette, compares it
   with the previous output frame, crops and writes it.

Peak memory is then about the source bytes, two canvases at source size, two at output
size and the quantizer's tables, **independent of the frame count**; the price is decoding
twice (CPU, not memory). `memory_estimate` gets a GIF rule on that basis, e.g.
`file bytes + canvas × 4 × 2 + output canvas × 4 × 2 + quantizer + 16 MiB`, checked
against measured peaks in the benchmark.

A frame-count guard is still needed as a decompression-bomb check: a small file can hold
thousands of tiny delta frames that each composite to a full canvas. Limit on
`canvas pixels × frames`, value to be set from the benchmark samples.

### Still open

- Whether **still** GIFs (one frame) keep converting to JPEG as today or become GIF
  output too. JPEG suits photo-like stills; flat graphics and transparency are better
  served by GIF (or PNG). Still GIFs with used transparency already become lossless WebP.
- Which quantizer, and the slider mapping: decided by the benchmark below.

### Benchmark plan

A standalone benchmark, as for the JPEG converter: real animated GIFs (screen recordings,
stickers with transparency, dithered photo clips, long loops) and generated ones (Previous
disposal, local palettes, interlaced, 1-frame, truncated). Compare against gifsicle
`-O3 --resize-fit` and the source: output size, per-frame PSNR/SSIM after compositing,
delays and loop count preserved, time and peak memory.
