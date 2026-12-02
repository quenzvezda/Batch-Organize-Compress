# Image conversion in Rust

Images are converted inside the app by `src/image_convert.rs`. It replaced the
Pillow worker (`workers/pillow_worker.py`, removed), so the Rust app no longer needs
Python at runtime. This page records the research behind the choice, how the converter
matches Pillow and where it deliberately differs.

## What the Pillow worker did

One request per image (Pillow 10.3):

```python
with Image.open(input) as source:
    exif = source.info.get("exif")
    image = source.convert("RGB")
    image.thumbnail((width, height))
    image.save(output, format="JPEG", quality=quality, optimize=True, exif=exif)
```

`thumbnail` keeps the aspect ratio and never enlarges. Its default is bicubic with
`reducing_gap=2.0`: an integer `reduce()` first, then bicubic on the remaining factor.
`convert("RGB")` drops alpha without compositing it on a background. The JPEG is
baseline, 4:2:0 at every quality, with optimized Huffman tables, JFIF, and the source's
EXIF block as APP1. No ICC profile and no DPI are written, and pixels are never rotated
by the EXIF orientation.

## Research method

A standalone benchmark (outside the repository) converted 32 samples with Pillow and with
five Rust pipelines, single-threaded, 3 interleaved rounds × 5 timed runs per image, and
compared every output with Pillow's: size, SSIM and PSNR (both JPEGs decoded by Pillow,
so only the pipelines differ), dimensions and EXIF bytes. The samples were the 8 real
photos and graphics from `input/` plus generated cases: RGBA, LA, palette with and
without transparency, 8- and 16-bit grey, 16-bit RGB, BMP 24/32, animated and
transparent GIF, CMYK, progressive and greyscale JPEG, a phone JPEG with
Orientation = 6 and GPS, EXIF before and after the PNG image data, 6000×4000,
300×8000, 8000×300, exactly 2000 px, a 640 px image that must not be enlarged, a
truncated JPEG and a non-image.

Criteria: per-image size close to Pillow's (the recommendation came within ±3 %), visual
equality (SSIM, PSNR), identical dimensions and EXIF, the same files failing, not slower
than Pillow, and pure Rust, so building needs no C toolchain.

| Variant | Resize | JPEG encoder | Total size vs Pillow | Time (Pillow 4537 ms) |
| --- | --- | --- | --- | --- |
| **rec** (chosen) | Pillow `thumbnail` semantics on fast_image_resize | jpeg-encoder | +2.16 % | 3212 ms |
| fair | fast_image_resize Catmull-Rom, no reduce step | jpeg-encoder | +2.17 % | 3197 ms |
| imageops | `image::imageops` Catmull-Rom | jpeg-encoder | +2.11 % | 6163 ms |
| imgenc | as rec | `image`'s JpegEncoder | +19.06 % | 3715 ms |
| moz_nosimd | as rec | mozjpeg (C, built without SIMD) | +2.48 % | 3378 ms |

Every total includes the 16-bit grey PNG, which alone is +189 % (see below). Without it
every rec image was within ±3 % (most within ±0.4 %), with SSIM ≥ 0.992, identical
dimensions and identical EXIF on all, and the truncated JPEG and the non-image failing
in both. With 8 threads rec was 4.7× faster than with one thread on the samples, at a
peak working set of about 560 MB; one 6000×4000 image peaks at about 195 MB.

Why not the alternatives:

- **`image`'s JpegEncoder**: no 4:2:0 and no Huffman optimization, so files were 19 %
  larger.
- **mozjpeg**: a C library (needs a C toolchain, and NASM for its SIMD code; the
  benchmark built it without SIMD). Its sizes were per image slightly closer to
  libjpeg's, but in total no smaller, and it was slower.
- **fair / imageops**: same size, but they do not reproduce Pillow's reduce step, and
  imageops was twice as slow.

## The converter

`image_convert::convert(input, output, quality, (width, height), cancel) -> Outcome` is a
plain function without global state; its inputs are owned paths and numbers and its
result is `Send`, so it can run on any thread.

1. **Read** the whole source into memory and close it, so it can be moved or deleted
   while the conversion goes on.
2. **Decode**, identifying the format by content, as Pillow does (a JPEG named `.png`
   converts). JPEG through zune-jpeg directly, or through jpeg-decoder for the layouts
   zune-jpeg gets wrong (see [JPEG decoders and layouts](#jpeg-decoders-and-layouts)),
   PNG/GIF/BMP/WebP through `image` (WebP lossy and lossless by the pure-Rust
   `image-webp`, with its EXIF chunk). Above
   178,956,970 pixels (twice Pillow's `MAX_IMAGE_PIXELS`) the image is refused from its
   header, with Pillow's decompression-bomb message.
3. **Convert to RGB as Pillow does**: alpha dropped (an RGBA buffer is kept as it is; its
   fourth byte is never read), grey replicated, palette colours used even for transparent
   entries, 16-bit RGB(A) by its high byte, CMYK/YCCK converted by zune-jpeg (or by
   Pillow's `cmyk2rgb` after jpeg-decoder), a still GIF's one frame. An animated GIF is
   refused, since a JPEG would keep only its first frame; a scan copies `.gif` files like
   it unchanged (see [gif-conversion.md](gif-conversion.md)). An animated WebP (its `VP8X`
   header sets the Animation flag) is refused and copied by a scan the same way
   (`ANIMATED_WEBP`, `is_animated_webp`). Pixels stay four bytes wide
   (RGBX) to the end.
4. **Resize** with Pillow 10.3 `thumbnail` semantics: its size rounding, `reduce()` by the
   integer factor that keeps at least twice the target (Reduce.c's fixed-point rounding),
   then Catmull-Rom (Pillow's bicubic, a = −0.5) from the matching fractional box, with
   fast_image_resize and alpha handling off.
5. **Encode** with jpeg-encoder: libjpeg's quantization tables scaled by quality, 4:2:0
   with averaged chroma at every quality, baseline, one interleaved scan, the EXIF block
   as APP1 (Pillow's limit of 65533 bytes applies). The Huffman tables are then optimized
   losslessly (below).
6. **Keep the source when it is not worth it.** If the source is a JPEG in YCbCr, RGB or
   greyscale, needed no resize, and the encode is at least as large as the source, the
   source bytes are written instead (`Outcome::kept_original`). A second lossy generation
   that does not even save space only loses quality, which mostly happens to JPEGs that are
   already small or saved below the chosen quality. The source bytes are still in memory
   from step 1, so this costs no extra read or write: the encode is simply discarded. CMYK
   and YCCK JPEGs, PNG, GIF, BMP and WebP are always converted.
7. **Write** the staging file (`create_new`, so nothing is overwritten) and `sync_all` it.

`cancel` is checked between these steps; a step is not interrupted. A stop or an error
leaves no output file.

### Huffman optimization and the JPEG layout

The benchmark's rec variant let jpeg-encoder optimize its Huffman tables. In that mode
jpeg-encoder 0.7.1 writes each colour component in its own scan. That is valid JPEG, and
libjpeg-turbo (Pillow, browsers), Windows GDI+ and WIC decode it correctly, but
zune-jpeg 0.5.15, the JPEG decoder of the `image` crate and of this converter, decodes a
4:2:0 file in that layout into wrong colours without an error (its non-interleaved path
assumes no subsampling; 4:4:4 and 4:2:2 decode correctly). Converting such an output
again would have produced a damaged picture.

So jpeg-encoder writes one interleaved scan with the standard tables, as libjpeg does,
and `image_convert/huffman.rs` then recodes it with optimal tables: it decodes the scan
into its Huffman symbols, builds tables from their counts with libjpeg's
`jpeg_gen_optimal_table`, and writes the same symbols again, like
`jpegtran -optimize`. The coefficients do not change. If that step fails (never seen) the
standard-table JPEG is kept and the log records `huffman_optimized: false`.

Result on the 32 samples: every output decodes (with Pillow) to exactly the same pixels
as the benchmark's rec output, and the total size is +0.16 % against Pillow without the
16-bit grey PNG (rec was −0.33 %; the worst single image is +0.82 %). Standard tables
alone would have cost +1.4 % in total and up to +29 % on flat graphics.

A source JPEG in that layout (written for example by jpeg-encoder with its own
optimization, or by `jpegtran -scans`) is decoded by jpeg-decoder instead; see
[JPEG decoders and layouts](#jpeg-decoders-and-layouts).

### Errors

Messages follow Pillow's where there is one: `cannot identify image file '<path>'` (not
an image, empty, or a format other than JPEG, PNG, GIF, BMP or WebP), `image file is truncated
(<detail>)`, `broken data stream when reading image file (<detail>)`, the
decompression-bomb message, `EXIF data is too long`. An animated GIF fails with
`image_convert::ANIMATED_GIF` (no Pillow equivalent: Pillow converted its first frame). A JPEG that neither decoder reads
fails with `unsupported JPEG (arithmetic coding|hierarchical mode|<n>-bit samples), …`. As with Pillow, a JPEG with stray
bytes, an unexpected marker or junk after its end converts, while one whose data ends
early fails; a PNG without its IEND chunk converts (the chunk is added). A panic inside a
decoder fails that image only ("The image decoder failed unexpectedly: …").

### Deliberate differences from the Pillow worker

- **16-bit greyscale PNG**: Pillow 10.3 opens it as `I;16` and `convert("RGB")` clips
  every value to 255, so the output was almost white (mean 248 on the sample). Here it is
  scaled by its high byte (mean 90), which is the picture. This is the only sample whose
  size and SSIM differ (+189 %, SSIM 0.30).
- **Animated GIFs** are not converted (Pillow kept the first frame): see
  [gif-conversion.md](gif-conversion.md).
- Formats are limited to the accepted extensions' formats: a TIFF renamed to `.png`
  fails, which Pillow would have converted.
- **WebP** was not accepted by the Pillow worker's extension list. It converts like PNG:
  transparency is dropped and the colour under transparent pixels stays.
- Arithmetic-coded JPEGs fail ("unsupported JPEG (arithmetic coding)"); Pillow converts
  them. 12-bit JPEGs fail in both.
- With several EXIF APP1 segments the last one before the image data is kept; Pillow
  keeps the first.
- Pixel values differ from Pillow's within JPEG noise (different DCT and resampler
  implementations): PSNR 42–68 dB on the samples.

## JPEG decoders and layouts

zune-jpeg 0.5.15 decodes some valid JPEG layouts into wrong colours without an error, and
refuses or panics on others that Pillow converts. The converter used to refuse the main
case, components in separate scans with vertically subsampled chroma, with "unsupported
JPEG layout …", although Pillow converts it. `image_convert/jpeg.rs` now reads the
segments before the first scan itself and sends those layouts to
[jpeg-decoder](https://crates.io/crates/jpeg-decoder) 0.3.2 (pure Rust, without its `rayon`
feature). Every other JPEG stays on zune-jpeg.

### Which decoder

`jpeg::choose` picks jpeg-decoder for:

- a sequential JPEG (SOF0/SOF1) whose first scan holds fewer components than the frame,
  i.e. components in separate scans, in any sampling and scan order;
- a component sampled more finely than the first one (e.g. `1x1,2x2,1x1`, or CMYK with K
  at 2×2 as jpeg-encoder writes it), in any coding process;
- a sampling factor of 3;
- lossless JPEG (SOF3), 8-bit.

Arithmetic coding (SOF9–SOF15), hierarchical mode (SOF5–7, SOF13–15) and sample precisions
other than 8 bits fail before decoding with "unsupported JPEG (arithmetic coding|hierarchical
mode|12-bit samples), which this converter cannot decode. Save the image again with another
program to convert it". Neither Rust decoder reads them.

Independent of the decoder:

- **EXIF** comes from the APP1 segments read in `jpeg.rs`: the last `Exif\0\0` block
  before the first scan, without that prefix, as zune-jpeg reported it before.
- **Colour space** follows libjpeg's rules (JFIF means YCbCr, then the Adobe transform,
  then the component IDs; four components are CMYK unless Adobe says YCCK). jpeg-decoder is
  told that colour space explicitly. Its CMYK and YCCK output is inverted CMYK, which is
  what Pillow reads from libjpeg ("assume Adobe conventions"), and the converter applies
  Pillow's `cmyk2rgb`, `(255 − K) − ink × (255 − K) / 255`. Grey is replicated.
- **Errors**: data that ends early (cut in a scan, after the first scan, or only the end
  marker missing) is "image file is truncated (Premature end of the JPEG data)", as with
  Pillow; anything else is "broken data stream when reading image file (…)". jpeg-decoder
  skips stray bytes and stops at the end marker, like libjpeg. The decompression-bomb
  check now runs on the frame header before either decoder starts.
- **Memory**: `probe` and `memory_estimate` are unchanged for these layouts (4 bytes per
  pixel), and 16 for a lossless JPEG.

The zune-jpeg path also changed: it decoded CMYK and YCCK as RGB by switching the output
colour space after reading the headers, which panicked on every YCCK JPEG ("Slice to small
cannot write"), and it had no RGB → RGBA mapping, so RGB JPEGs (Adobe transform 0 or
component IDs `R`,`G`,`B`) failed. CMYK, YCCK and RGB now get a decoder set up for RGB
output from the start, widened to four bytes.

`conversion_staged` logs `decoder`: `zune`, `jpeg-decoder` or `image` (PNG, GIF, BMP, WebP).

### Verification

Fixtures at 643×419 (not a multiple of any MCU), photo-like with saturated blocks, quality
90, from three sources: libjpeg-turbo 3.1.4.1 `cjpeg -sample … -scans …` (also `-restart`,
`-progressive`, `-arithmetic`, `-precision 12`, `-lossless`, `-rgb`, `-grayscale`),
`jpegtran -scans … -copy all` recoding Pillow 10.3 JPEGs losslessly (one with EXIF
Orientation 6 and a camera tag, one CMYK, one 4:4:4), and jpeg-encoder 0.7.1 with
optimized tables (one scan per component; 4:2:0 with EXIF and restart markers, CMYK,
YCCK). Decoded pixels were compared with Pillow's `convert("RGB")` of the same file (djpeg
for 12-bit): PSNR and mean SSIM over R, G, B (11×11 Gaussian window, σ = 1.5).

| Layout | zune-jpeg 0.5.15 | jpeg-decoder 0.3.2 | Now |
| --- | --- | --- | --- |
| Separate scans, chroma subsampled vertically (4:2:0, 4:4:0, 4:1:0, 1×4, 2×4; with restart markers; a Pillow file with EXIF recoded by jpegtran; `2x1,1x2,1x1`) | wrong colours, 5.8–6.1 dB, SSIM 0.11–0.20 | 53.0–60.6 dB, SSIM ≥ 0.9979 | jpeg-decoder |
| Separate scans, partly interleaved (`Y;CbCr`, `YCb;Cr`), 4:2:0 or 4:2:2 | wrong colours, 5.8–11.2 dB | 54.0–56.1 dB | jpeg-decoder |
| Separate scans, 4:4:4, 4:2:2, 4:1:1, luma first | correct, 54.8–67.0 dB | 54.1–61.0 dB | jpeg-decoder |
| Separate scans, luma not first (`Cr;Cb;Y`, `Cb;Y;Cr`, …) | error "No DC table for component Y" | 54.1–61.0 dB | jpeg-decoder |
| Interleaved, a component finer than the first (`1x1,2x2,1x1`, `1x1,1x1,2x2`, `1x1,2x1,2x1`, `1x2,2x1,1x1`; CMYK with K at 2×2) | wrong colours, 8.4–9.6 dB | 53.1–61.6 dB | jpeg-decoder |
| Same in separate scans or progressive | panic or error | 53.1–57.2 dB | jpeg-decoder |
| Sampling factor 3 (`3x1`, `3x3`), baseline, separate or progressive | error "not a power of two" | 60.4–60.6 dB | jpeg-decoder |
| Lossless (SOF3), 8-bit | error | identical | jpeg-decoder |
| CMYK in separate scans (Pillow via jpegtran; jpeg-encoder) | correct (1×1) or panic (K 2×2) | 61.6–64.8 dB | jpeg-decoder |
| YCCK, interleaved | panic (see above) | 56.8–61.3 dB | zune-jpeg, fixed: 52.2–67.1 dB |
| RGB colour space, interleaved | error (no RGB → RGBA) | 64.8 dB | zune-jpeg, fixed: 71.1 dB |
| Interleaved 4:4:4, 4:2:2, 4:2:0, 4:4:0, 4:1:1, 4:1:0, `2x1,1x2,1x1`, `2x2,1x1,2x2`, grey, CMYK | correct, 51.4–71.4 dB | 53.0–64.8 dB | zune-jpeg |
| Progressive: libjpeg's script, separate DC scans, successive approximation, reordered AC scans, restart markers; 4:2:0, 4:4:0, 4:1:1, `2x1,1x2,1x1` | correct, 51.4–65.8 dB | 53.0–60.6 dB | zune-jpeg |
| Arithmetic coding (baseline, separate scans, progressive) | error | error | clear error; Pillow converts these |
| 12-bit (SOF1) | error | error | clear error; Pillow fails too |
| Hierarchical | not generated | not supported | clear error (from the marker alone) |

Over all 117 decodes, jpeg-decoder against Pillow: PSNR 53.0–64.8 dB, SSIM ≥ 0.9979, at
most 5 levels apart on any channel; lossless identical. Neither decoder is bit-exact with libjpeg;
for 4:2:0 jpeg-decoder is closer to Pillow (56.1 dB) than zune-jpeg (51.4 dB).

End to end, `parity_with_pillow` with these 117 files as `BATCH_MOVER_PARITY_SAMPLES` at
2000×2000: all convert in both or fail in both (12-bit), outputs at PSNR 44.1–60.0 dB
against Pillow's and +0.97 to +1.41 % in size.

Not covered: hierarchical JPEGs (no encoder here writes them), 12-bit lossless, and real
camera or Photoshop files in these layouts (all fixtures were generated). zune-jpeg's
colour-space guess can differ from libjpeg's for contradictory markers (JFIF together with
Adobe transform 0 or `R`,`G`,`B` IDs: zune-jpeg RGB, libjpeg YCbCr); not tested.

### Speed and memory

6000×4000, release build, one image (peak working set of the whole conversion to
2000×1333):

| Source | Decoder | Decode | Peak | Estimate |
| --- | --- | --- | --- | --- |
| 4:2:0 interleaved, 8.5 MB | zune-jpeg | 120 ms | 136 MiB | 207 MiB |
| 4:2:0 separate scans (jpeg-encoder, cjpeg) | jpeg-decoder | 145–165 ms | 172 MiB | 206 MiB |
| Progressive `1x1,2x2,1x1` | jpeg-decoder | 250 ms | 179 MiB | 202 MiB |
| Lossless, 41 MB | jpeg-decoder | 950 ms | 456 MiB | 513 MiB |

Without `rayon`, jpeg-decoder starts its own thread per component for images wider than
128 pixels; those threads run at normal priority, not at the worker's below-normal one.

## Crates

| Crate | Version | Use |
| --- | --- | --- |
| `image` | 0.25.10, default features off; `jpeg`, `png`, `gif`, `bmp`, `webp` | PNG/GIF/BMP/WebP decoding (WebP through `image-webp`, MIT OR Apache-2.0), format detection |
| `zune-jpeg` / `zune-core` | `=0.5.15` / `=0.5.3` | JPEG decoding, strict then lenient. Pinned: the converter works around its CMYK→RGBA bug (3-byte pixels in a 4-byte stride) by decoding CMYK as RGB |
| `fast_image_resize` | 6.2.0, `std` only | Catmull-Rom convolution |
| `jpeg-encoder` | 0.7.1 with `simd` | JPEG encoding |
| `jpeg-decoder` | 0.3.2, default features (`rayon`) off | JPEG decoding of the layouts zune-jpeg gets wrong |

All are pure Rust. They added about 4.7 MB to the release executable (7.13 MB →
11.84 MB); jpeg-decoder added 0.19 MB more (12,131,840 → 12,329,472 bytes). fast_image_resize's `only_u8x4` feature, which compiles only the four-byte
pixel type the converter uses, gave byte-identical outputs and an 8.79 MB executable,
but the crate describes that feature as one for experimenting with its code, so it is not
enabled.

## Engine integration and diagnostics

Each image job runs on its own worker thread at below-normal priority, and several run at
once up to the parallel limit (see
[rust-engine.md](rust-engine.md#parallel-image-and-copy-jobs)): Pause waits for the images
in flight, Force stop sets `cancel` on all of them, waits for their current steps to finish,
removes the partial staging files and requeues the jobs; app close does the same and a
restored queue converts those images again from the start. Before an image starts,
`probe` reads its dimensions from the header and `memory_estimate` gives the memory the
budget counts for it. Staging, publication, checkpoints
and Keep original modified time are unchanged. `job_started` has null `converter_pid`
and `executable`; `conversion_staged` has an `image` object with the format, source and
output sizes, bytes, `kept_original` and `encoded_bytes` (the encode's size, also when the
source was written instead), EXIF length, `decoder` (`zune`, `jpeg-decoder` or `image`),
`huffman_optimized` and `read_ms`, `decode_ms`,
`resize_ms`, `encode_ms`, `write_ms` (see [debugging.md](debugging.md)).

## Parallel conversion

`convert` keeps no global state, so images convert side by side, one thread each. Benchmark
on a 6-core/12-thread i5-12400F with 32 GB, release build, inputs in the OS cache, Resume to
Finished (finalization included); the photo-like inputs are generated (smooth colour fields,
texture and noise; JPEG quality 92, about 2.1 MB per 3000×2000 file):

| Batch | Before (`d0c149e`, sequential) | Fixed 1 | Fixed 8 | Auto |
| --- | --- | --- | --- | --- |
| 8 real photos of `input/` (copied) | 2.18 s | 1.29 s | 0.50 s | 0.49 s |
| 300 × 640×480 PNG | 151.3 s | 3.62 s | 1.02 s | 1.13 s |
| 2000 × 640×480 PNG | ≈ 90 min (estimated) | 19.8 s | 5.4 s | 5.0 s |
| 300 × 3000×2000 JPEG | 155.6 s | 24.5 s | 4.7 s | 4.3 s |
| 2000 × 3000×2000 JPEG | ≈ 90 min (estimated) | 162.8 s | 31.2 s | 27.1 s |

Share of the batch spent writing checkpoints:

| Batch | Before | After (Auto) |
| --- | --- | --- |
| 300 small PNG | 72 % (906 writes × 120 ms) | 2 % (5 writes, 24 ms) |
| 2000 small PNG | ≈ 97 % (850 ms per write) | 0.9 % (10 writes, 51 ms) |
| 300 large JPEG | 72 % (906 writes × 123 ms) | 0.4 % (9 writes, 17 ms) |
| 2000 large JPEG | ≈ 97 % | 0.5 % (32 writes, 151 ms) |

Most of the gain at Fixed 1 is the checkpoint: before, each file cost three full writes of
the pretty-printed session plus up to two 50 ms polls. The 2000-file runs before were stopped
after 150 s (84 and 85 files, 1.8 s per file) and extrapolated. Auto used up to 10–11
threads; with 6 physical cores, Auto over Fixed 1 is 5.7–6.0× on large JPEGs and 3.2–3.9× on
small PNGs, whose finalization (about 2 s for 2000 hard links) does not run in parallel.

## Re-checking parity with Pillow

With Python and Pillow installed:

```powershell
cargo test --lib -- --ignored parity_with_pillow --nocapture
# Also compare the images of a folder, at 2000×2000:
$env:BATCH_MOVER_PARITY_SAMPLES = 'C:\path\to\copied\samples'
cargo test --lib -- --ignored parity_with_pillow --nocapture
```

It converts generated fixtures of every source kind (at 250×250, so the reduce step
runs), including the JPEG layouts that jpeg-decoder reads and YCCK and RGB JPEGs, with both and asserts that both succeed or both fail, identical dimensions and
EXIF, sizes within ±10 % and a PSNR of at least 30 dB; 16-bit grey is compared by
dimensions and EXIF only. `BATCH_MOVER_PYTHON` selects another interpreter. On the last
run the fixtures were +1.2 to +2.3 % against Pillow at PSNR 36.6–49.0 dB (the separate-scan
fixtures 36.6–37.6 dB, the same content in one scan 37.2 dB), and the 8 samples of `input/`
−0.10 to +0.31 %. For the libjpeg-made layouts see
[Verification](#verification).
