# HEIC images

Decision record for the HEIC item of the [roadmap](roadmap.md). HEIC is an HEIF container (ISO/IEC 23008-12) holding
HEVC-coded pictures: the default photo format of iPhones and of many Android phones and
cameras. Batch Mover can now convert it to JPEG like every other image, with a pure-Rust
decoder, in builds with the experimental `heic` Cargo feature. It is off by default, so
release builds and the installer are unchanged.

```powershell
cargo build --release --features heic
cargo test --locked --all-targets --features heic -- --test-threads=2
```

Research done on 2026-12-02 against crates.io, the crates' sources and their repositories.

## Decision

**Feasible, kept experimental.** [heifer](https://crates.io/crates/heifer) 0.10.2 decoded
every still HEIC/HEIF sample available here. The eight real photos (iPhone, Samsung, Sony,
Xiaomi, Apple Vision Pro) came within 47–51 dB PSNR of Windows' own HEIF decoder, with the
same dimensions and rotations. It is MIT OR Apache-2.0, has no C
code, no `unsafe` and no build script, needs the same Rust 1.88 as this repository, and adds
0.83 MiB to the executable. The `heic` feature stays off until the items under
[Before shipping](#before-shipping) are settled, mainly more real-device samples and the
colour-conversion cost.

## Options considered

| Option | Result |
| --- | --- |
| Bundle libheif + libde265 (C/C++) | Rejected. Both are LGPL-3.0: shipping them as DLLs is possible, but the build needs a C/C++ toolchain (CMake or vcpkg), which breaks the converter's "pure Rust, no C toolchain" criterion ([image-conversion.md](image-conversion.md#research-method)), and the installer would carry native libraries with LGPL notices and relinking obligations. Binary size of a Windows build was not measured. |
| Windows WIC | Rejected. No bundled code, and the `windows` crate could call it from Rust, but it decodes HEIC only with Microsoft's *HEIF Image Extensions* and *HEVC Video Extensions* from the Store; the HEVC one is a paid add-on on many PCs. Conversion would work on some PCs and fail on others. On this PC (HEIF 1.2.48.0, HEVC 2.5.33.0 installed) it served as the reference decoder below. |
| Leave HEIC as it is | Still the behaviour without the feature: `.heic` files are not media, so the Input inventory lists them and **Move to Archived originals** moves them. |
| Pure-Rust decoder | Chosen: heifer, see below. |

## Pure-Rust candidates

Licences were read from the licence files, not only from the metadata.

| Crate | Version | Licence (verified) | MSRV | Notes |
| --- | --- | --- | --- | --- |
| **heifer** | 0.10.2 | MIT OR Apache-2.0: `LICENSE-MIT` ("Copyright (c) 2026 heifer contributors") and `LICENSE-APACHE` (Apache 2.0 text) in the [repository](https://github.com/HarpeLm/Heifer). The published `.crate` files carry no licence file, only the `license` field. | 1.88 | Decoder and encoder. Decode-only build: `heifer-isobmff` + `heifer-hevc-dec` + `thiserror` (MIT OR Apache-2.0), no `-sys` crate, `build = false`, `unsafe_code = "forbid"` in all three manifests. Upstream claims identical output to ffmpeg on 62 HEVC conformance streams and continuous fuzzing (not re-checked here). |
| heic (Imazen) | 0.1.6 | AGPL-3.0-only OR a commercial licence (`LICENSE-AGPL3`, `LICENSE-COMMERCIAL` in the crate) | 1.89 | Rejected: AGPL obligations or a paid key for an Apache-2.0 desktop app. `forbid(unsafe_code)` in its own code. |
| zune-heic | 0.5.1 | MIT OR Apache-2.0 OR Zlib (all three files in the crate) | 1.89 | From zune-image, whose zune-jpeg the converter already uses; claims output bit-identical to libheif 1.17. Not chosen now because its MSRV is above 1.88, and it uses `unsafe` for SIMD and macOS VideoToolbox. The strongest alternative once the MSRV moves. |
| heic-rs | 0.1.5 | MIT OR Apache-2.0 (files in the crate) | 1.85 | Decoder only, optional rayon. Repository created 2026-09; not evaluated further. |
| heic-decoder | 0.1.1 | MIT OR Apache-2.0 (files in the crate) | 1.90 | rayon is not optional; 3 stars. Not evaluated further. |

**Maintenance of heifer.** The repository was created on 2026-10-07; one maintainer wrote
nearly all of its ~820 commits, and it published 50 GitHub releases in eight weeks (0.1.0 on
2026-10-08 to 0.10.2 on 2026-12-01). Breaking changes land in 0.x minor releases,
so the dependency is `0.10.2` (any 0.10.x) and every minor bump needs a review and the tests
below. The API used here is small: `read_info`, `read_info_reader`, `decode_srgb_rgba8`,
`read_metadata`, `Options`.

**Patents.** HEVC is covered by patents that are licensed through pools and individual
holders. Whether distributing an HEVC decoder in this app needs a licence depends on the
jurisdiction and on how it is distributed; heifer's README leaves this to its users. This is
a decision for the maintainer, not settled by this research.

## How the decoder is integrated

`src/image_convert/heic.rs`, compiled only with the feature, plus four `#[cfg(feature = "heic")]`
hooks: the module, a `Decoder::Heifer` variant (`decoder` `heifer` in `conversion_staged`),
`probe` and `decode`. `model::media_kind` accepts `.heic` and `.heif` only with the feature
(not `.hif`, Canon's and Sony's extension, which decodes the same way).

- **Identification by content**, as for the other formats: an `ftyp` box whose major brand is
  `heic`, `heix`, `heim`, `heis`, `mif1`, `mif2`, `msf1`, `hevc` or `hevx`, or a compatible
  `heic`/`heix` brand under another major brand. AVIF (`avif`/`avis`) stays unidentified,
  as before. A HEIC named `.jpg` converts.
- **Pixels**: the primary image with its `clap`, `irot` and `imir` properties applied, as the
  HEIF standard requires (heifer does this; `imir` 0 flips top and bottom, 1 left and right,
  as libheif reads them). Grids and overlays are assembled. 10- and 12-bit pictures are
  reduced to 8 bits by heifer. An alpha plane follows the same rules as a PNG's or WebP's
  alpha: used transparency gives a lossless WebP, an unused one is dropped
  ([image-conversion.md](image-conversion.md#transparency-and-the-webp-output)).
- **Colour**: converted to sRGB from the ICC profile (iPhones use Display P3) or the `nclx`
  box, because the JPEG carries no profile. A colour space heifer cannot convert (PQ or HLG
  HDR, a non-RGB ICC profile) is decoded as coded instead of failing. This differs from JPEG
  sources, whose ICC profile is dropped without conversion (Pillow's behaviour, kept on
  purpose).
- **Orientation**: the pipeline never rotates by the EXIF orientation, and it does not here
  either: the rotation comes from `irot`, which is part of the image. Because the decoded
  pixels are upright, the Orientation tag (0x0112 in IFD0) of the copied EXIF is set to 1;
  copying an iPhone's Orientation 6 would make viewers rotate the picture a second time.
  Nothing else in the EXIF block changes.
- **EXIF**: the `Exif` item of the primary image, without its offset header, becomes the APP1
  block like for other sources, with the same 65,533-byte limit.
- **Refused**: image sequences (`.heics`, animations, bursts stored as a track; also when a
  still primary image comes with them) fail with "This HEIF file holds an image sequence …".
  A Live Photo is a still HEIC plus a separate `.mov`: the HEIC converts, the `.mov` converts
  as a video. Files with several still images (collections) convert their primary image.
  Above 178,956,970 pixels the decompression-bomb error applies, as for every format.
- **Threads**: heifer decodes grid tiles on the worker's thread (`max_threads` 1). Images
  already convert in parallel, one thread each; heifer's own threads would oversubscribe the
  CPU and run at normal priority.
- **Memory estimate**: `probe` reads the container headers only (`read_info_reader`) and
  reports 8 bytes per pixel.

## Tests

With `--features heic`, `image_convert::heic::tests` builds its HEIC files with heifer's
encoder (a dev-dependency, so no binary fixture is committed):

- round trip of a 300×200 picture to JPEG and back: PSNR above 38 dB;
- the same picture with its top half transparent: a lossless WebP whose alpha keeps both
  halves and whose visible half is above 38 dB;
- a 1100×700 picture, which the encoder writes as a 3×2 grid of 512×512 tiles like an iPhone:
  PSNR above 38 dB, and resized to 500×318 like any image; `probe` gives the size;
- a Main 10 (10-bit) file named `.jpg`: identified by content, converted at 8 bits;
- EXIF with Orientation patched to 6 in the file: the JPEG gets the same block with
  Orientation 1;
- `irot` and `imir` added to a lossless file by editing its boxes: the corners land where the
  standard puts them, and `probe` reports the rotated size;
- a two-frame sequence and a file cut in half fail with clear messages and leave no output.

An ignored test converts a folder of real files and prints format, sizes, camera, EXIF and
ICC sizes and step times:

```powershell
$env:BATCH_MOVER_HEIC_SAMPLES = 'C:\path\to\copied\heic'
cargo test --release --features heic --lib -- --ignored heic_samples --nocapture --test-threads=1
```

## Samples and measurements

No iPhone photos of the maintainer were available. Public samples were downloaded into a
scratch folder and not committed: Nokia's HEIF samples and conformance files, libheif's
`example.heic`, and real camera files from the
[pillow-heif](https://github.com/bigcat88/pillow_heif) test set (commit `b16be11`). All
timings below come from a release build on the 6-core/12-thread development PC while other
builds ran, so they are indicative; peak memory is the peak working set of the whole test
process converting one file to 2000×2000.

| Sample | Source | Size | Converted | Decode (1 thread) | vs WIC |
| --- | --- | --- | --- | --- | --- |
| `pug.heic` | iPhone 13 Pro, 48-tile grid, Display P3 | 4032×3024 | 2000×1500 | 500–511 ms; peak 89 MiB | 50.5 dB |
| `arrow.heic` | iPhone 8 Plus, `irot`, EXIF Orientation 6 | 3024×4032 (rotated) | 1500×2000, upright | 444–483 ms; peak 89 MiB | 50.0 dB |
| `aux_YCbCr.heic` | Galaxy S25 Ultra, grid, gain map | 4000×1848 | 2000×924 | 324 ms | 47.2 dB |
| `spatial_photo.heic` | Apple Vision Pro | 2560×2560 | 2000×2000 | 305 ms | 48.6 dB |
| `cat.hif` | Sony ILCE-7SM3, 10-bit grid | 4240×2832 | 2000×1336 | 396 ms | 49.3 dB |
| `guitar_cw90.hif` | Sony ILCE-7M4, 10-bit, rotated | 4672×7008 | 1333×2000 | 951–1178 ms; peak 192 MiB | 50.6 dB |
| `xiaomi.heic` | Xiaomi M2012K11AG, no `colr` box | 2592×1944 | fails at the encode: "EXIF data is too long" (192,168 bytes) | 221 ms (heifer alone) | 48.2 dB (sRGB path) |
| `200MP.heic` | Galaxy S24 Ultra, `irot` | 12240×16320 | fails: decompression-bomb limit (199.8 MP) | 381 ms on 12 threads, 4.6 s with sRGB (heifer alone) | 49.8 dB |
| Nokia `autumn`, `grid`, `alpha` (overlay), `random_collection` | Nokia samples | 960×640 to 1440×960 | converted | 21–127 ms | |
| Conformance C008 (`iden` + `irot`), C042 (`imir`) | Nokia conformance | 720×1280, 1280×720 | converted | 27–29 ms | |
| Nokia `bird_burst`, `candle_animation` | sequences | | refused (sequence) | | |
| pillow-heif 10- and 12-bit 128×128, 64×64 files | synthetic | | converted | ≤ 2 ms | |

*vs WIC*: heifer's decode without colour conversion (`decode_rgba8`) against the Microsoft
HEIF Decoder (WIC, colour profile ignored), PSNR over R, G, B; maximum difference 6–21 levels
on any channel, mean absolute difference 0.5–0.7. Both gave the same dimensions, rotations
included. For the files without an ICC profile the converter's own path (`decode_srgb_rgba8`)
gave the same figures, except the Xiaomi photo: it has no `colr` box, and there only the sRGB
path matches WIC (48.2 dB); `decode_rgba8` was 31.8 dB off (about 5 levels darker on
average). The converter uses the sRGB path. For the iPhone photo the converter's output,
converted from Display P3, is 46.3 dB from WIC's unconverted pixels.

**Where the time goes** (12 MP iPhone photo, decode only, best of 3): the HEVC decode takes
242 ms on one thread (39 ms on all 12), and the Display P3 → sRGB conversion about 230 ms
more, which did not get faster with more threads (474 ms in total on one thread, 263 ms on
all). Files without an ICC profile (the Sony ones) pay nothing for it.
Resize and encode add about 65 ms. A 48-tile iPhone photo therefore costs about 0.57 s of CPU;
from the parallel JPEG results in [image-conversion.md](image-conversion.md#parallel-conversion)
a batch should reach roughly 10 such photos per second on this PC (extrapolated, not measured).

**Memory**: 89 MiB peak for a 12 MP grid (estimate 157 MiB), 192 MiB for 32.7 MP (estimate
396 MiB). The estimate is conservative for grids; a large picture that is not a grid also
holds its decoded YCbCr frame, which was not measured.

**Size and build time**: the release executable grows from 16,116,224 to 16,987,136 bytes
(+870,912 bytes, +5.4 %); without the feature it is byte-for-byte the same size as before.
heifer's three crates take 18 s of CPU in a release build (hevc-dec 7.5 s, heifer 7.2 s,
isobmff 3.5 s), compiled once; rebuilding the app crate after a change took 55 s with and
without the feature. The test builds also compile heifer with its encoder (about 7 s of CPU
in debug), with or without the feature.

## Before shipping

- **Real-device samples**: recent iPhones (24 and 48 MP, HDR with gain maps, portrait mode
  with depth), more Android phones, and photos straight from a phone rather than test sets.
- **Colour conversion cost**: half of a 12 MP decode is the P3 → sRGB conversion. Options:
  convert after the resize (needs an API heifer does not expose yet), or keep the coded
  pixels and write the ICC profile into the JPEG, which would also fix P3 JPEG sources.
- **10-bit and HDR**: 10- and 12-bit pictures decode at 8 bits. PQ and HLG files fall back to
  their coded colours (no tone mapping, so they look flat); Apple and ISO gain maps are
  ignored, which gives the SDR picture.
- **EXIF above 64 KB** (the Xiaomi sample) fails as Pillow would. Dropping or trimming the
  block (for example its thumbnail or maker note) would let such photos convert.
- **200 MP phones** exceed the decompression-bomb limit inherited from Pillow.
- **Sequences** fail at conversion; a scan could copy them unchanged like animated GIFs.
- **CI** runs without the feature; a job with `--features heic` would keep this path building.
- **heifer's pace**: review each 0.x bump; it is two months old. The difference between its
  two decode paths on a file without `colr` (the Xiaomi sample) could be reported upstream.
- **Patents**: see above.
