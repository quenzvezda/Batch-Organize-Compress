# Image conversion in Rust

Images are converted inside the app by `src-rust/image_convert.rs`. It replaced the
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
   converts). JPEG through zune-jpeg directly, PNG/GIF/BMP through `image`. Above
   178,956,970 pixels (twice Pillow's `MAX_IMAGE_PIXELS`) the image is refused from its
   header, with Pillow's decompression-bomb message.
3. **Convert to RGB as Pillow does**: alpha dropped (an RGBA buffer is kept as it is; its
   fourth byte is never read), grey replicated, palette colours used even for transparent
   entries, 16-bit RGB(A) by its high byte, CMYK/YCCK converted by zune-jpeg, a GIF's
   first frame. Pixels stay four bytes wide (RGBX) to the end.
4. **Resize** with Pillow 10.3 `thumbnail` semantics: its size rounding, `reduce()` by the
   integer factor that keeps at least twice the target (Reduce.c's fixed-point rounding),
   then Catmull-Rom (Pillow's bicubic, a = −0.5) from the matching fractional box, with
   fast_image_resize and alpha handling off.
5. **Encode** with jpeg-encoder: libjpeg's quantization tables scaled by quality, 4:2:0
   with averaged chroma at every quality, baseline, one interleaved scan, the EXIF block
   as APP1 (Pillow's limit of 65533 bytes applies). The Huffman tables are then optimized
   losslessly (below).
6. **Write** the staging file (`create_new`, so nothing is overwritten) and `sync_all` it.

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

A source JPEG in the problem layout (separate scans and vertically subsampled chroma,
written for example by jpeg-encoder with its own optimization) is refused with
"unsupported JPEG layout …" instead of being converted into wrong colours. Pillow
converts it; re-saving it with another program works around it.

### Errors

Messages follow Pillow's where there is one: `cannot identify image file '<path>'` (not
an image, empty, or a format other than JPEG, PNG, GIF or BMP), `image file is truncated
(<detail>)`, `broken data stream when reading image file (<detail>)`, the
decompression-bomb message, `EXIF data is too long`. As with Pillow, a JPEG with stray
bytes, an unexpected marker or junk after its end converts, while one whose data ends
early fails; a PNG without its IEND chunk converts (the chunk is added). A panic inside a
decoder fails that image only ("The image decoder failed unexpectedly: …").

### Deliberate differences from the Pillow worker

- **16-bit greyscale PNG**: Pillow 10.3 opens it as `I;16` and `convert("RGB")` clips
  every value to 255, so the output was almost white (mean 248 on the sample). Here it is
  scaled by its high byte (mean 90), which is the picture. This is the only sample whose
  size and SSIM differ (+189 %, SSIM 0.30).
- Formats are limited to the accepted extensions' formats: a TIFF or WebP renamed to
  `.png` fails, which Pillow would have converted.
- The separate-scan 4:2:0 JPEG layout above is refused.
- Pixel values differ from Pillow's within JPEG noise (different DCT and resampler
  implementations): PSNR 42–68 dB on the samples.

## Crates

| Crate | Version | Use |
| --- | --- | --- |
| `image` | 0.25.10, default features off; `jpeg`, `png`, `gif`, `bmp` | PNG/GIF/BMP decoding, format detection |
| `zune-jpeg` / `zune-core` | `=0.5.15` / `=0.5.3` | JPEG decoding, strict then lenient. Pinned: the converter works around its CMYK→RGBA bug (3-byte pixels in a 4-byte stride) by decoding CMYK as RGB |
| `fast_image_resize` | 6.2.0, `std` only | Catmull-Rom convolution |
| `jpeg-encoder` | 0.7.1 with `simd` | JPEG encoding |

All are pure Rust. They added about 4.7 MB to the release executable (7.13 MB →
11.84 MB). fast_image_resize's `only_u8x4` feature, which compiles only the four-byte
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
output sizes, bytes, EXIF length, `huffman_optimized` and `read_ms`, `decode_ms`,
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
runs) with both and asserts that both succeed or both fail, identical dimensions and
EXIF, sizes within ±10 % and a PSNR of at least 30 dB; 16-bit grey is compared by
dimensions and EXIF only. `BATCH_MOVER_PYTHON` selects another interpreter. On the last
run the fixtures were +1.2 to +2.3 % against Pillow and the 8 samples of `input/`
−0.10 to +0.31 %.
