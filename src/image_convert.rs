//! In-process image conversion, replacing the former Pillow worker
//! (`Image.open` → keep `info["exif"]` → `convert("RGB")` → `thumbnail(max)` →
//! `save(JPEG, quality, optimize=True, exif=…)`). Method, measurements against Pillow 10.3
//! and the deliberate differences are in `docs/image-conversion.md`. An image whose
//! transparency is used becomes a lossless WebP with its alpha instead (`OutputFormat`).
//!
//! [`convert`] is a plain function: no global state, owned inputs and a `Send` result, so it
//! can run on any worker thread. It checks `cancel` between its steps (read, decode, resize,
//! encode, write); a step itself is not interrupted.
#[cfg(feature = "heic")]
mod heic;
mod huffman;
mod jpeg;

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::Serialize;
use std::{
    fs::{self, File},
    io::Write,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::Instant,
};

/// Pillow refuses an image above twice `Image.MAX_IMAGE_PIXELS` as a decompression bomb;
/// the same limit applies here, checked from the header before any pixel is decoded.
pub const MAX_PIXELS: u64 = 2 * 89_478_485;

/// The error of a conversion that `cancel` stopped. No output file is left behind.
pub const STOPPED: &str = "The image conversion was stopped";

/// The error for a GIF with more than one frame. A JPEG would keep only its first frame, so
/// it is not converted; a scan plans a `.gif` like it as a copy (`is_animated_gif`). Only a
/// GIF under another extension, or one that changed after the scan, gets here.
pub const ANIMATED_GIF: &str = "This is an animated GIF: converting it to JPEG would keep only its first frame. Animated GIFs named .gif are copied unchanged; rename it to .gif and scan again";

/// The error for an animated WebP, as `ANIMATED_GIF` for GIFs: a scan plans a `.webp` like
/// it as a copy (`is_animated_webp`).
pub const ANIMATED_WEBP: &str = "This is an animated WebP: converting it to JPEG would keep only its first frame. Animated WebPs named .webp are copied unchanged; rename it to .webp and scan again";

/// The decoder that read the source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Decoder {
    /// zune-jpeg, for JPEG.
    Zune,
    /// jpeg-decoder, for the JPEG layouts zune-jpeg gets wrong (`jpeg::choose`).
    JpegDecoder,
    /// The `image` crate, for PNG, GIF, BMP and WebP.
    Image,
    /// heifer, for HEIC/HEIF (the experimental `heic` build feature, docs/heic.md).
    #[cfg(feature = "heic")]
    Heifer,
}

/// What the converter encodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum OutputFormat {
    /// JPEG, as the Pillow worker wrote: every image without used transparency.
    Jpeg,
    /// Lossless WebP with alpha, for an image whose transparency is used (`alpha_used`).
    Webp,
}

/// What one conversion produced, with the time of each step in milliseconds.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Outcome {
    /// Container and decoded pixel layout of the source, e.g. `Jpeg/YCbCr` or `Png/Rgba8`.
    pub format: String,
    pub decoder: Decoder,
    /// What was encoded. The engine logs it as `conversion_staged` `format`, beside `alpha`.
    #[serde(skip)]
    pub output_format: OutputFormat,
    /// True when the source's transparency is used, so the output is a WebP with alpha.
    #[serde(skip)]
    pub alpha: bool,
    /// The extension the written file needs, without the dot: `jpg` or `webp`, or for a
    /// kept source its own (`jpg`, `png` or `webp`). The planner names every image `.jpg`;
    /// the engine publishes the file under this extension.
    pub extension: &'static str,
    pub source_width: u32,
    pub source_height: u32,
    pub width: u32,
    pub height: u32,
    /// Size of the written file.
    pub bytes: u64,
    /// True when the source itself was written instead of the encode (`keepable`): it
    /// needed no resize and the encode was not smaller. `bytes` is then its size.
    pub kept_original: bool,
    /// Size of the encode, also when the original was kept instead.
    pub encoded_bytes: u64,
    /// Length of the EXIF block copied into the JPEG or WebP (0 without one).
    pub exif_bytes: usize,
    /// False when the Huffman optimization failed and the standard tables were kept (a
    /// valid, somewhat larger JPEG). Expected to be always true; true for a WebP, which
    /// has no such step.
    pub huffman_optimized: bool,
    pub read_ms: f64,
    pub decode_ms: f64,
    pub resize_ms: f64,
    pub encode_ms: f64,
    pub write_ms: f64,
}

/// Convert `input` into a new JPEG at `output` that fits in `max` (width, height), keeping
/// the aspect ratio and never enlarging; an image whose transparency is used becomes a
/// lossless WebP with its alpha instead, written to the same `output` (`Outcome::extension`
/// names the extension it needs). The source is read into memory and closed before
/// decoding, so it can be moved or deleted while the conversion still runs. `output` must
/// not exist; it is flushed to disk before this returns, and an error or a stop leaves none.
pub fn convert(
    input: &Path,
    output: &Path,
    quality: u8,
    max: (u32, u32),
    cancel: &AtomicBool,
) -> Result<Outcome> {
    ensure!(
        max.0 > 0 && max.1 > 0,
        "The maximum image size must be at least 1×1"
    );
    let stopped = || -> Result<()> {
        ensure!(!cancel.load(Ordering::Relaxed), STOPPED);
        Ok(())
    };
    stopped()?;
    let started = Instant::now();
    let data = fs::read(input).context("Cannot read the source file")?;
    let read_ms = elapsed(started);
    stopped()?;

    let started = Instant::now();
    let decoded = decode(&data, input)?;
    let alpha = decoded.alpha && alpha_used(&decoded.pixels.data);
    // A source that may be written as it is: kept until the encode can be compared with it.
    // The memory estimate already counts the file bytes for the whole conversion.
    let mut original = (keepable(&decoded.format, alpha)
        && thumbnail_size(decoded.pixels.width, decoded.pixels.height, max).is_none())
    .then_some(data);
    let decode_ms = elapsed(started);
    let (source_width, source_height) = (decoded.pixels.width, decoded.pixels.height);
    stopped()?;

    let started = Instant::now();
    let mut pixels = if alpha {
        thumbnail_premultiplied(decoded.pixels, max)?
    } else {
        thumbnail(decoded.pixels, max)?
    };
    let resize_ms = elapsed(started);
    stopped()?;

    let started = Instant::now();
    let exif = decoded.exif.filter(|exif| !exif.is_empty());
    let (encoded, huffman_optimized, output_format) = if alpha {
        let webp = encode_webp(&mut pixels, exif.as_deref())?;
        (webp, true, OutputFormat::Webp)
    } else {
        let (jpeg, optimized) = encode(&pixels, exif.as_deref(), quality)?;
        (jpeg, optimized, OutputFormat::Jpeg)
    };
    let encode_ms = elapsed(started);
    stopped()?;

    let encoded_bytes = encoded.len() as u64;
    original = original.filter(|original| encoded.len() >= original.len());
    let kept_original = original.is_some();
    let extension = match (kept_original, output_format) {
        (true, _) => source_extension(&decoded.format),
        (false, OutputFormat::Jpeg) => "jpg",
        (false, OutputFormat::Webp) => "webp",
    };
    let written = original.unwrap_or(encoded);
    let started = Instant::now();
    write(output, &written)?;
    Ok(Outcome {
        format: decoded.format,
        decoder: decoded.decoder,
        output_format,
        alpha,
        extension,
        source_width,
        source_height,
        width: pixels.width,
        height: pixels.height,
        bytes: written.len() as u64,
        kept_original,
        encoded_bytes,
        exif_bytes: exif.map_or(0, |exif| exif.len()),
        huffman_optimized,
        read_ms,
        decode_ms,
        resize_ms,
        encode_ms,
        write_ms: elapsed(started),
    })
}

/// Whether a source decoded as `format` may be published as it is when re-encoding it would
/// not make it smaller: a JPEG in YCbCr, RGB or greyscale, or, when its transparency is
/// used (`alpha`), a PNG or WebP, which keep alpha as the WebP output would. CMYK and YCCK
/// JPEGs are always converted, because many viewers show them wrongly and the output is
/// meant to be RGB. GIF and BMP are always converted: a BMP is uncompressed, and a kept GIF
/// would add a third output format for the sake of a rare case.
fn keepable(format: &str, alpha: bool) -> bool {
    if alpha {
        return format.starts_with("Png/") || format.starts_with("WebP/");
    }
    format.strip_prefix("Jpeg/").is_some_and(|colour| {
        !colour.eq_ignore_ascii_case("cmyk") && !colour.eq_ignore_ascii_case("ycck")
    })
}

/// The extension of a kept source (`keepable`), from its content, not its name.
fn source_extension(format: &str) -> &'static str {
    if format.starts_with("Png/") {
        "png"
    } else if format.starts_with("WebP/") {
        "webp"
    } else {
        "jpg"
    }
}

/// True when at least one pixel of an RGBA buffer is not opaque and at least one is not
/// fully transparent. An alpha channel that is opaque everywhere (common in PNG exports)
/// changes nothing, so such an image stays a JPEG as with Pillow. An image transparent
/// everywhere would show nothing at all: a 32-bit BMP whose fourth byte is padding left at
/// zero reads like that, so its colours are converted to JPEG as before.
fn alpha_used(rgba: &[u8]) -> bool {
    let (mut transparent, mut visible) = (false, false);
    for pixel in rgba.as_chunks::<4>().0 {
        transparent |= pixel[3] < 255;
        visible |= pixel[3] > 0;
        if transparent && visible {
            return true;
        }
    }
    false
}

fn elapsed(started: Instant) -> f64 {
    (started.elapsed().as_secs_f64() * 10_000.0).round() / 10.0
}

fn write(output: &Path, jpeg: &[u8]) -> Result<()> {
    let mut file = File::create_new(output).context("Cannot create the staging file")?;
    if let Err(error) = file.write_all(jpeg).and_then(|_| file.sync_all()) {
        drop(file);
        let _ = fs::remove_file(output);
        return Err(error).context("Cannot write the staging file");
    }
    Ok(())
}

/// What an image header says, read without decoding (`probe`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub width: u32,
    pub height: u32,
    /// Bytes per pixel of the decoder's own output before the RGBX conversion: 4 for a
    /// JPEG (zune-jpeg decodes to RGBA; jpeg-decoder, for the layouts it reads, stays
    /// within it with its component planes), 16 for a lossless JPEG (jpeg-decoder's 16-bit
    /// planes and copies: a 6000×4000 one peaked at 456 MiB), channels × bytes per channel
    /// for PNG, 4 for GIF and BMP.
    pub bytes_per_pixel: u32,
}

/// Read the dimensions from the header of a JPEG, PNG, GIF, BMP or WebP: a few hundred bytes, or
/// for a JPEG its segment headers up to the frame header (EXIF and other segments are
/// skipped with a seek, not read). Used to estimate a conversion's memory before it starts.
pub fn probe(path: &Path) -> Result<Header> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::io::BufReader::with_capacity(4096, File::open(path)?);
    let mut start = [0u8; 30];
    let n = file.read(&mut start)?;
    let start = &start[..n];
    #[cfg(feature = "heic")]
    if heic::is_heif(start) {
        return heic::probe(file);
    }
    let be32 = |b: &[u8]| u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
    let le32 = |b: &[u8]| u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
    if start.len() >= 26 && start.starts_with(b"\x89PNG\r\n\x1a\n") && &start[12..16] == b"IHDR" {
        let (depth, color) = (u32::from(start[24]), start[25]);
        let channels = match color {
            0 => 1,
            2 => 3,
            3 => 1,
            4 => 2,
            _ => 4,
        };
        return Ok(Header {
            width: be32(&start[16..]),
            height: be32(&start[20..]),
            bytes_per_pixel: (channels * depth.max(8) / 8).max(1),
        });
    }
    if start.len() >= 10 && (start.starts_with(b"GIF87a") || start.starts_with(b"GIF89a")) {
        return Ok(Header {
            width: u32::from(u16::from_le_bytes([start[6], start[7]])),
            height: u32::from(u16::from_le_bytes([start[8], start[9]])),
            bytes_per_pixel: 4,
        });
    }
    if start.len() >= 30 && start.starts_with(b"RIFF") && &start[8..12] == b"WEBP" {
        let le24 = |b: &[u8]| u32::from_le_bytes([b[0], b[1], b[2], 0]);
        let (width, height) = match &start[12..16] {
            // Extended: the canvas size minus one, 24 bits each.
            b"VP8X" => (le24(&start[24..]) + 1, le24(&start[27..]) + 1),
            // Lossy: after the 3-byte frame tag and the 9D 01 2A start code, 14 bits each.
            b"VP8 " => (
                u32::from(u16::from_le_bytes([start[26], start[27]]) & 0x3FFF),
                u32::from(u16::from_le_bytes([start[28], start[29]]) & 0x3FFF),
            ),
            // Lossless: after the 0x2F signature, 14 bits each of the size minus one.
            b"VP8L" => {
                let bits = le32(&start[21..]);
                ((bits & 0x3FFF) + 1, ((bits >> 14) & 0x3FFF) + 1)
            }
            _ => bail!("cannot identify image file '{}'", path.display()),
        };
        return Ok(Header {
            width,
            height,
            bytes_per_pixel: 4,
        });
    }
    if start.len() >= 26 && start.starts_with(b"BM") {
        return Ok(Header {
            width: le32(&start[18..]),
            height: (le32(&start[22..]) as i32).unsigned_abs(),
            bytes_per_pixel: 4,
        });
    }
    ensure!(
        start.starts_with(&[0xFF, 0xD8]),
        "cannot identify image file '{}'",
        path.display()
    );
    file.seek(SeekFrom::Start(2))?;
    loop {
        let mut marker = [0u8; 2];
        file.read_exact(&mut marker)?;
        if marker[0] != 0xFF {
            bail!("No JPEG frame header in '{}'", path.display());
        }
        match marker[1] {
            0xFF => {
                file.seek(SeekFrom::Current(-1))?; // A fill byte.
                continue;
            }
            0x01 | 0xD0..=0xD7 => continue,
            _ => {}
        }
        let mut length = [0u8; 2];
        file.read_exact(&mut length)?;
        let length = u16::from_be_bytes(length);
        ensure!(length >= 2, "Invalid JPEG segment in '{}'", path.display());
        // Every SOF marker except DHT (C4), JPG (C8) and DAC (CC).
        if matches!(marker[1], 0xC0..=0xCF) && !matches!(marker[1], 0xC4 | 0xC8 | 0xCC) {
            let mut frame = [0u8; 5];
            file.read_exact(&mut frame)?;
            return Ok(Header {
                width: u32::from(u16::from_be_bytes([frame[3], frame[4]])),
                height: u32::from(u16::from_be_bytes([frame[1], frame[2]])),
                bytes_per_pixel: if marker[1] == 0xC3 { 16 } else { 4 },
            });
        }
        ensure!(
            marker[1] != 0xDA,
            "No JPEG frame header in '{}'",
            path.display()
        );
        file.seek(SeekFrom::Current(i64::from(length) - 2))?;
    }
}

/// Estimated peak memory of converting an image of `file_bytes` with this header: the file
/// read into memory, the decoder's output, and as much again for the RGBX buffer and the
/// resize steps that exist alongside it, plus 16 MiB for the encoder and the thread. A
/// decoder output below four bytes per pixel counts as four: a palette PNG decodes to RGBA,
/// and the lossless WebP encoder copies the four-byte buffer (`encode_webp`). A 6000×4000
/// JPEG gives 218 MiB; its measured peak working set was about 195 MB.
pub fn memory_estimate(file_bytes: u64, header: &Header) -> u64 {
    let pixels = u64::from(header.width) * u64::from(header.height);
    file_bytes + pixels * (u64::from(header.bytes_per_pixel.max(4)) + 4) + (16 << 20)
}

/// 8-bit pixels with four bytes each: R, G, B and alpha (255 for a source without one).
/// Keeping four bytes lets an RGBA source go through without a copy and fast_image_resize
/// use its U8x4 kernels. The JPEG path never reads the fourth byte, and it never influences
/// R, G or B there (see `resize`); the WebP path keeps it as alpha.
struct Pixels {
    width: u32,
    height: u32,
    data: Vec<u8>,
}

struct Decoded {
    pixels: Pixels,
    /// The EXIF block without the `Exif\0\0` prefix, as found before the image data.
    exif: Option<Vec<u8>>,
    format: String,
    decoder: Decoder,
    /// True when the decoded layout has an alpha channel (whether used or not), so the
    /// fourth byte of `pixels` holds it.
    alpha: bool,
}

fn check_size(width: u32, height: u32) -> Result<()> {
    let pixels = width as u64 * height as u64;
    ensure!(
        pixels <= MAX_PIXELS,
        "Image size ({pixels} pixels) exceeds limit of {MAX_PIXELS} pixels, could be decompression bomb DOS attack."
    );
    Ok(())
}

fn decode(data: &[u8], path: &Path) -> Result<Decoded> {
    use image::ImageFormat;
    // Like Pillow, identify by content, not by extension: a JPEG named `.png` converts.
    let unidentified = || anyhow!("cannot identify image file '{}'", path.display());
    #[cfg(feature = "heic")]
    if heic::is_heif(data) {
        return heic::decode(data);
    }
    match image::guess_format(data).map_err(|_| unidentified())? {
        ImageFormat::Jpeg => jpeg::decode(data),
        ImageFormat::Gif if animated_gif(data) => bail!(ANIMATED_GIF),
        ImageFormat::WebP if animated_webp(data) => bail!(ANIMATED_WEBP),
        format @ (ImageFormat::Png | ImageFormat::Gif | ImageFormat::Bmp | ImageFormat::WebP) => {
            decode_other(data, format)
        }
        // Formats outside the accepted extensions (TIFF, AVIF, …) are not built in.
        _ => Err(unidentified()),
    }
}

/// True when the file at `path` is, by its content, a GIF with more than one frame. Only the
/// block headers are read and the image data is skipped, not decoded, so this costs one read
/// of the file and no pixel memory. A file that cannot be read, is not a GIF, or breaks
/// before a second frame is not animated; converting it reports any error as before.
pub fn is_animated_gif(path: &Path) -> bool {
    File::open(path).is_ok_and(animated_gif)
}

/// True when the file at `path` is, by its content, a WebP whose extended header (`VP8X`)
/// sets the animation flag. Only the first 21 bytes are read. Simple (`VP8 `/`VP8L`) WebPs
/// are always still; a file that cannot be read or is not a WebP is not animated.
pub fn is_animated_webp(path: &Path) -> bool {
    use std::io::Read;
    let mut head = [0u8; 21];
    File::open(path)
        .is_ok_and(|mut file| file.read_exact(&mut head).is_ok() && animated_webp(&head))
}

/// `is_animated_webp` on the first bytes: `RIFF`, size, `WEBP`, then a `VP8X` chunk whose
/// flags byte has bit 1 (Animation) set.
fn animated_webp(data: &[u8]) -> bool {
    data.len() > 20
        && data.starts_with(b"RIFF")
        && &data[8..12] == b"WEBP"
        && &data[12..16] == b"VP8X"
        && data[20] & 0x02 != 0
}

/// `is_animated_gif` on a reader: stops at the second frame.
fn animated_gif(data: impl std::io::Read) -> bool {
    let mut options = gif::DecodeOptions::new();
    options.skip_frame_decoding(true);
    let Ok(mut decoder) = options.read_info(data) else {
        return false;
    };
    let mut frames = 0;
    while let Ok(Some(_)) = decoder.read_next_frame() {
        frames += 1;
        if frames > 1 {
            return true;
        }
    }
    false
}

/// A 2×2 GIF with `frames` frames, alternating black and white, for tests of this crate.
#[cfg(test)]
pub(crate) fn test_gif(frames: u8) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut encoder = gif::Encoder::new(&mut bytes, 2, 2, &[0, 0, 0, 255, 255, 255]).unwrap();
    for frame in 0..frames {
        let pixels = vec![frame % 2; 4];
        let mut frame = gif::Frame::from_indexed_pixels(2, 2, pixels, None);
        frame.delay = 10;
        encoder.write_frame(&frame).unwrap();
    }
    drop(encoder);
    bytes
}

/// The IEND chunk that closes every PNG.
const PNG_END: [u8; 12] = [0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82];

fn decode_other(data: &[u8], format: image::ImageFormat) -> Result<Decoded> {
    use image::ImageDecoder;
    // Pillow converts a PNG whose IEND chunk is missing; the png crate wants it, so it is
    // added. Image data that is cut short still fails as truncated.
    let completed;
    let data = if format == image::ImageFormat::Png && !data.ends_with(&PNG_END) {
        completed = [data, &PNG_END[..]].concat();
        &completed[..]
    } else {
        data
    };
    let mut reader = image::ImageReader::with_format(std::io::Cursor::new(data), format);
    // The pixel limit below governs; this only has to admit a 16-bit RGBA image at it.
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_PIXELS * 8 + (64 << 20));
    reader.limits(limits);
    let mut decoder = reader.into_decoder().map_err(decode_error)?;
    let (width, height) = decoder.dimensions();
    check_size(width, height)?;
    // An EXIF block after the image data is not seen, as Pillow did not see it before
    // loading the pixels (the worker read `info["exif"]` right after opening).
    let exif = decoder.exif_metadata().map_err(decode_error)?;
    let color = decoder.color_type();
    // A GIF has one frame here (`decode` refuses animated ones), composed on its canvas.
    let image = image::DynamicImage::from_decoder(decoder).map_err(decode_error)?;
    Ok(Decoded {
        pixels: Pixels {
            width,
            height,
            data: to_rgbx(image),
        },
        exif,
        format: format!("{format:?}/{color:?}"),
        decoder: Decoder::Image,
        // A palette PNG with tRNS and every GIF decode as Rgba8, so they have one too.
        alpha: color.has_alpha(),
    })
}

/// Pillow's messages for the same failures, with the decoder's detail.
fn decode_error(error: image::ImageError) -> anyhow::Error {
    use image::ImageError;
    let truncated = match &error {
        ImageError::IoError(io) => io.kind() == std::io::ErrorKind::UnexpectedEof,
        other => {
            let message = other.to_string().to_lowercase();
            [
                "unexpected end",
                "unexpected eof",
                "end of file",
                "truncated",
                "no more data",
            ]
            .iter()
            .any(|text| message.contains(text))
        }
    };
    match error {
        _ if truncated => anyhow!("image file is truncated ({error})"),
        ImageError::Unsupported(error) => anyhow!("unsupported image file ({error})"),
        ImageError::Limits(error) => anyhow!("image is too large to decode ({error})"),
        error => anyhow!("broken data stream when reading image file ({error})"),
    }
}

/// Pillow's `convert("RGB")`, into four bytes per pixel, with the alpha (if any) as the
/// fourth byte and 255 otherwise. The JPEG path drops alpha by never reading that byte,
/// never compositing on a background, so an RGBA buffer is kept as it is. Grey is
/// replicated into R, G and B; a palette (with or without transparency) gives its colours.
/// Pillow reads 16-bit RGB(A) PNG by the high byte, as here (alpha too). 16-bit grey is the
/// deliberate exception: Pillow 10.3 opens it as `I;16` and `convert("RGB")` clips each
/// value to 255 (a nearly white picture); here it is scaled by its high byte too.
fn to_rgbx(image: image::DynamicImage) -> Vec<u8> {
    use image::DynamicImage::*;
    let high = |v: u16| (v >> 8) as u8;
    match image {
        ImageRgba8(buffer) => buffer.into_raw(),
        ImageRgb8(buffer) => widen(buffer.as_raw()),
        ImageLuma8(buffer) => buffer
            .as_raw()
            .iter()
            .flat_map(|&v| [v, v, v, 255])
            .collect(),
        ImageLumaA8(buffer) => buffer
            .as_raw()
            .as_chunks::<2>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[0], p[0], p[1]])
            .collect(),
        ImageRgb16(buffer) => buffer
            .as_raw()
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|p| [high(p[0]), high(p[1]), high(p[2]), 255])
            .collect(),
        ImageRgba16(buffer) => buffer
            .as_raw()
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|p| [high(p[0]), high(p[1]), high(p[2]), high(p[3])])
            .collect(),
        ImageLuma16(buffer) => buffer
            .as_raw()
            .iter()
            .flat_map(|&v| [high(v), high(v), high(v), 255])
            .collect(),
        ImageLumaA16(buffer) => buffer
            .as_raw()
            .as_chunks::<2>()
            .0
            .iter()
            .flat_map(|p| [high(p[0]), high(p[0]), high(p[0]), high(p[1])])
            .collect(),
        // Not produced by the enabled decoders; `image` drops alpha the same way.
        other => widen(other.into_rgb8().as_raw()),
    }
}

/// RGB to RGBX.
fn widen(rgb: &[u8]) -> Vec<u8> {
    rgb.as_chunks::<3>()
        .0
        .iter()
        .flat_map(|p| [p[0], p[1], p[2], 255])
        .collect()
}

/// Pillow 10.3 `thumbnail()` size: aspect ratio kept, with its rounding rule (of floor and
/// ceil, the one whose aspect ratio is closer, floor on a tie, at least 1). `None` when the
/// image already fits.
pub fn thumbnail_size(width: u32, height: u32, max: (u32, u32)) -> Option<(u32, u32)> {
    let (mut x, mut y) = max;
    if x >= width && y >= height {
        return None;
    }
    let aspect = width as f64 / height as f64;
    let pick = |value: f64, key: &dyn Fn(f64) -> f64| {
        let (floor, ceil) = (value.floor(), value.ceil());
        (if key(ceil) < key(floor) { ceil } else { floor }).max(1.0) as u32
    };
    if x as f64 / y as f64 >= aspect {
        x = pick(y as f64 * aspect, &|n| (aspect - n / y as f64).abs());
    } else {
        y = pick(x as f64 / aspect, &|n| {
            if n == 0.0 {
                0.0
            } else {
                (aspect - x as f64 / n).abs()
            }
        });
    }
    Some((x, y))
}

/// Pillow 10.3 `thumbnail(max)`: `resize(size, BICUBIC, reducing_gap=2.0)`, i.e. first
/// `reduce()` by the integer factor that keeps at least twice the target size, then bicubic
/// (a = -0.5, which is Catmull-Rom) from the reduced image's matching box to the target.
/// `draft()` has no effect there because the worker converted (loaded) the image first.
fn thumbnail(source: Pixels, max: (u32, u32)) -> Result<Pixels> {
    let Some((width, height)) = thumbnail_size(source.width, source.height, max) else {
        return Ok(source);
    };
    if (width, height) == (source.width, source.height) {
        return Ok(source);
    }
    let fx = ((source.width as f64 / width as f64 / 2.0) as u32).max(1);
    let fy = ((source.height as f64 / height as f64 / 2.0) as u32).max(1);
    if fx == 1 && fy == 1 {
        return resize(&source, width, height, None);
    }
    let reduced = reduce(&source, fx as usize, fy as usize);
    let crop = (
        source.width as f64 / fx as f64,
        source.height as f64 / fy as f64,
    );
    drop(source);
    resize(&reduced, width, height, Some(crop))
}

/// `thumbnail` for an image whose alpha is kept. Like Pillow, which resizes an RGBA image as
/// premultiplied `RGBa`, the colours are multiplied by alpha before `reduce` and the
/// convolution and divided by it after, so the colour hidden under transparent pixels does
/// not bleed into the visible edge. Same geometry as `thumbnail`. An image that needs no
/// resize is returned untouched, so its colours stay exact.
fn thumbnail_premultiplied(source: Pixels, max: (u32, u32)) -> Result<Pixels> {
    use fast_image_resize::{MulDiv, PixelType, images::Image};
    if thumbnail_size(source.width, source.height, max)
        .is_none_or(|size| size == (source.width, source.height))
    {
        return Ok(source);
    }
    let mul_div = MulDiv::new();
    let (width, height) = (source.width, source.height);
    let mut image = Image::from_vec_u8(width, height, source.data, PixelType::U8x4)?;
    mul_div.multiply_alpha_inplace(&mut image)?;
    let resized = thumbnail(
        Pixels {
            width,
            height,
            data: image.into_vec(),
        },
        max,
    )?;
    let (width, height) = (resized.width, resized.height);
    let mut image = Image::from_vec_u8(width, height, resized.data, PixelType::U8x4)?;
    mul_div.divide_alpha_inplace(&mut image)?;
    Ok(Pixels {
        width,
        height,
        data: image.into_vec(),
    })
}

/// Catmull-Rom convolution with fast_image_resize, from `crop` (width, height at the top
/// left corner, fractional like Pillow's box) or the whole image.
fn resize(source: &Pixels, width: u32, height: u32, crop: Option<(f64, f64)>) -> Result<Pixels> {
    use fast_image_resize::{
        FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer,
        images::{Image, ImageRef},
    };
    let from = ImageRef::new(source.width, source.height, &source.data, PixelType::U8x4)?;
    let mut to = Image::new(width, height, PixelType::U8x4);
    // `use_alpha(false)`: no premultiplication, every channel is filtered on its own, so the
    // unread fourth byte (an RGBA source's alpha) cannot change R, G or B.
    let mut options = ResizeOptions::new()
        .use_alpha(false)
        .resize_alg(ResizeAlg::Convolution(FilterType::CatmullRom));
    if let Some((w, h)) = crop {
        options = options.crop(0.0, 0.0, w, h);
    }
    Resizer::new().resize(&from, &mut to, &options)?;
    Ok(Pixels {
        width,
        height,
        data: to.into_vec(),
    })
}

/// Pillow's `reduce()` (Reduce.c): the average of each `fx`×`fy` block with its fixed-point
/// rounding, `((sum + n/2) * floor((2^32-1) / (256 n))) >> 24`; blocks at the right and
/// bottom edges average the pixels they hold. The result is ceil(w/fx) × ceil(h/fy).
fn reduce(source: &Pixels, fx: usize, fy: usize) -> Pixels {
    const C: usize = 4;
    let (w, h) = (source.width as usize, source.height as usize);
    let (ow, oh) = (w.div_ceil(fx), h.div_ceil(fy));
    let mut out = vec![0u8; ow * oh * C];
    // Column sums over the rows of one output row. u32 rather than Pillow's per-pixel sums
    // so any factor fits; the totals are the same.
    let mut columns = vec![0u32; w * C];
    let multiplier = |n: usize| (4_294_967_295.0f32 / (256 * n) as f32) as u64;
    let full = w / fx;
    for oy in 0..oh {
        let (y0, y1) = (oy * fy, (oy * fy + fy).min(h));
        columns.fill(0);
        for y in y0..y1 {
            for (sum, &v) in columns
                .iter_mut()
                .zip(&source.data[y * w * C..(y + 1) * w * C])
            {
                *sum += v as u32;
            }
        }
        let rows = y1 - y0;
        let row = &mut out[oy * ow * C..(oy + 1) * ow * C];
        let average = |pixel: &mut [u8], block: &[u32], n: usize| {
            let (m, amend) = (multiplier(n), (n / 2) as u64);
            let mut sums = [0u64; C];
            for p in block.as_chunks::<C>().0 {
                for (sum, &v) in sums.iter_mut().zip(p) {
                    *sum += v as u64;
                }
            }
            for (o, sum) in pixel.iter_mut().zip(sums) {
                *o = (((sum + amend) * m) >> 24) as u8;
            }
        };
        for (pixel, block) in row[..full * C]
            .as_chunks_mut::<C>()
            .0
            .iter_mut()
            .zip(columns.chunks_exact(C * fx))
        {
            average(pixel, block, rows * fx);
        }
        if full < ow {
            // The partial block at the right edge (Pillow's ImagingReduceCorners).
            average(
                &mut row[full * C..],
                &columns[full * fx * C..],
                rows * (w - full * fx),
            );
        }
    }
    Pixels {
        width: ow as u32,
        height: oh as u32,
        data: out,
    }
}

/// libjpeg as Pillow drives it: Annex K quantization tables scaled by `quality` (1–100),
/// 4:2:0 at every quality with averaged chroma (h2v2_downsample), baseline, JFIF, one
/// interleaved scan, optimized Huffman tables (`optimize=True`) and the EXIF block as
/// APP1. No ICC profile, as the worker passed none. Also returns whether the tables were
/// optimized.
///
/// jpeg-encoder's own table optimization writes each colour component in its own scan,
/// which zune-jpeg 0.5.15 (the decoder of the `image` crate, and of this module for most
/// JPEGs) decodes into wrong colours for 4:2:0. So jpeg-encoder writes its interleaved scan with the
/// standard tables and `huffman::optimize` recodes it losslessly with optimal ones, as
/// `jpegtran -optimize` would. See docs/image-conversion.md.
fn encode(pixels: &Pixels, exif: Option<&[u8]>, quality: u8) -> Result<(Vec<u8>, bool)> {
    use jpeg_encoder::{ChromaSubsamplingMethod, ColorType, Encoder, SamplingFactor};
    let (Ok(width), Ok(height)) = (u16::try_from(pixels.width), u16::try_from(pixels.height))
    else {
        bail!(
            "A JPEG holds at most 65535×65535 pixels; this image is {}×{}",
            pixels.width,
            pixels.height
        );
    };
    if let Some(exif) = exif {
        // Pillow: `len(b"Exif\0\0" + exif) > 65533` raises this ValueError.
        ensure!(exif.len() + 6 <= 65533, "EXIF data is too long");
    }
    let mut jpeg = Vec::with_capacity(pixels.data.len() / 8);
    let mut encoder = Encoder::new(&mut jpeg, quality);
    // jpeg-encoder would switch to 4:4:4 from quality 90; libjpeg's default does not.
    encoder.set_sampling_factor(SamplingFactor::F_2_2);
    encoder.set_chroma_subsampling_method(ChromaSubsamplingMethod::Average);
    encoder.set_optimized_huffman_tables(false);
    if let Some(exif) = exif {
        encoder.add_exif_metadata(exif)?;
    }
    // `Rgba` ignores the fourth byte, which drops an RGBA source's alpha.
    encoder.encode(&pixels.data, width, height, ColorType::Rgba)?;
    Ok(match huffman::optimize(&jpeg) {
        Ok(optimized) => (optimized, true),
        Err(_) => (jpeg, false),
    })
}

/// The largest width and height a WebP holds (14 bits each, stored minus one).
const WEBP_MAX_SIDE: u32 = 16384;

/// Lossless WebP with alpha, by `image`'s encoder (image-webp, the pure-Rust WebP encoder;
/// it writes lossless only, so `quality` does not apply). The colour of fully transparent
/// pixels is set to black first, as libwebp does unless asked to keep it (`-exact`): it
/// cannot be seen and would otherwise cost bytes. The EXIF block goes into an `EXIF` chunk
/// after the image data, with the VP8X header that announces it.
fn encode_webp(pixels: &mut Pixels, exif: Option<&[u8]>) -> Result<Vec<u8>> {
    use image::ImageEncoder;
    ensure!(
        pixels.width <= WEBP_MAX_SIDE && pixels.height <= WEBP_MAX_SIDE,
        "A WebP holds at most {WEBP_MAX_SIDE}×{WEBP_MAX_SIDE} pixels; this image keeps its transparency as a WebP and would be {}×{}. Lower the maximum image size",
        pixels.width,
        pixels.height
    );
    for pixel in pixels.data.as_chunks_mut::<4>().0 {
        if pixel[3] == 0 {
            *pixel = [0; 4];
        }
    }
    let mut webp = Vec::with_capacity(pixels.data.len() / 4);
    let mut encoder = image::codecs::webp::WebPEncoder::new_lossless(&mut webp);
    if let Some(exif) = exif {
        encoder.set_exif_metadata(exif.to_vec())?;
    }
    encoder
        .encode(
            &pixels.data,
            pixels.width,
            pixels.height,
            image::ExtendedColorType::Rgba8,
        )
        .context("Cannot encode the WebP")?;
    Ok(webp)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageEncoder, Rgb, RgbImage, Rgba, RgbaImage};
    use std::path::PathBuf;

    const MAX: (u32, u32) = (2000, 2000);

    fn run(input: &Path, max: (u32, u32)) -> Result<(Outcome, PathBuf)> {
        let output = input.with_file_name(format!(
            "{}.out.jpg",
            input.file_name().unwrap().to_string_lossy()
        ));
        convert(input, &output, 85, max, &AtomicBool::new(false)).map(|o| (o, output))
    }
    /// The decoded output JPEG.
    fn decoded(path: &Path) -> RgbImage {
        let bytes = fs::read(path).unwrap();
        assert_eq!(
            image::guess_format(&bytes).unwrap(),
            image::ImageFormat::Jpeg
        );
        image::load_from_memory(&bytes).unwrap().into_rgb8()
    }
    fn assert_near(actual: &Rgb<u8>, expected: [u8; 3]) {
        assert!(
            actual
                .0
                .iter()
                .zip(expected)
                .all(|(&a, e)| a.abs_diff(e) <= 4),
            "{actual:?} is not {expected:?}"
        );
    }
    /// The APP1 EXIF block of a JPEG, without `Exif\0\0`.
    fn jpeg_exif(path: &Path) -> Option<Vec<u8>> {
        let bytes = fs::read(path).unwrap();
        let mut decoder = zune_jpeg::JpegDecoder::new(zune_core::bytestream::ZCursor::new(&bytes));
        decoder.decode_headers().unwrap();
        decoder.exif().cloned()
    }
    /// Markers of a JPEG up to its first scan, with their payloads.
    fn segments(path: &Path) -> Vec<(u8, Vec<u8>)> {
        let bytes = fs::read(path).unwrap();
        let mut found = Vec::new();
        let mut at = 2;
        while at + 4 <= bytes.len() && bytes[at] == 0xFF {
            let marker = bytes[at + 1];
            let length = u16::from_be_bytes([bytes[at + 2], bytes[at + 3]]) as usize;
            found.push((marker, bytes[at + 4..at + 2 + length].to_vec()));
            if marker == 0xDA {
                break;
            }
            at += 2 + length;
        }
        found
    }
    /// A little-endian TIFF block with one IFD0 entry: Orientation = `orientation`.
    fn exif_orientation(orientation: u8) -> Vec<u8> {
        vec![
            b'I',
            b'I',
            0x2A,
            0,
            8,
            0,
            0,
            0,
            1,
            0,
            0x12,
            0x01,
            3,
            0,
            1,
            0,
            0,
            0,
            orientation,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
        ]
    }
    fn save_png(
        path: &Path,
        width: u32,
        height: u32,
        data: &[u8],
        color: image::ExtendedColorType,
    ) {
        image::codecs::png::PngEncoder::new(File::create(path).unwrap())
            .write_image(data, width, height, color)
            .unwrap();
    }
    /// A JPEG written by jpeg-encoder, which also writes CMYK, progressive and EXIF.
    fn save_jpeg(
        path: &Path,
        (width, height): (u16, u16),
        data: &[u8],
        color: jpeg_encoder::ColorType,
        setup: impl FnOnce(&mut jpeg_encoder::Encoder<&mut Vec<u8>>),
    ) {
        let mut bytes = Vec::new();
        let mut encoder = jpeg_encoder::Encoder::new(&mut bytes, 95);
        setup(&mut encoder);
        encoder.encode(data, width, height, color).unwrap();
        fs::write(path, bytes).unwrap();
    }
    /// Left half `left`, right half `right`.
    fn halves(width: u32, height: u32, left: [u8; 3], right: [u8; 3]) -> RgbImage {
        RgbImage::from_fn(width, height, |x, _| {
            Rgb(if x < width / 2 { left } else { right })
        })
    }

    #[test]
    fn thumbnail_size_matches_pillow() {
        // Source sizes of the benchmark samples and Pillow 10.3 `thumbnail((2000, 2000))`.
        for (source, expected) in [
            ((8256, 6192), (2000, 1500)),
            ((3072, 4096), (1500, 2000)),
            ((3000, 2000), (2000, 1333)),
            ((4000, 2667), (2000, 1334)),
            ((4032, 3024), (2000, 1500)),
            ((5472, 3648), (2000, 1333)),
            ((300, 8000), (75, 2000)),
            ((8000, 300), (2000, 75)),
            ((8000, 3), (2000, 1)),
            ((3, 8000), (1, 2000)),
        ] {
            assert_eq!(
                thumbnail_size(source.0, source.1, MAX),
                Some(expected),
                "{source:?}"
            );
        }
        assert_eq!(thumbnail_size(2000, 2000, MAX), None);
        assert_eq!(thumbnail_size(640, 427, MAX), None);
        assert_eq!(thumbnail_size(80, 40, (20, 20)), Some((20, 10)));
    }
    #[test]
    fn reduce_averages_blocks_with_pillows_rounding() {
        let row = |values: &[u8]| {
            values
                .iter()
                .flat_map(|&v| [v, v, v, 9])
                .collect::<Vec<_>>()
        };
        let source = Pixels {
            width: 5,
            height: 1,
            data: row(&[0, 1, 10, 13, 255]),
        };
        let reduced = reduce(&source, 2, 1);
        assert_eq!((reduced.width, reduced.height), (3, 1));
        // (0+1)/2 and (10+13)/2 round up; the edge block holds one pixel.
        assert_eq!(reduced.data, row(&[1, 12, 255]));
    }
    /// The decoded output WebP, with its alpha.
    fn decoded_webp(path: &Path) -> RgbaImage {
        let bytes = fs::read(path).unwrap();
        assert_eq!(
            image::guess_format(&bytes).unwrap(),
            image::ImageFormat::WebP
        );
        image::load_from_memory(&bytes).unwrap().into_rgba8()
    }
    /// An RGBA PNG written by the png crate with `compression`.
    fn save_png_rgba(
        path: &Path,
        (width, height): (u32, u32),
        rgba: &[u8],
        compression: png::Compression,
    ) {
        let mut encoder = png::Encoder::new(File::create(path).unwrap(), width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_compression(compression);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(rgba).unwrap();
        writer.finish().unwrap();
    }
    /// An RGBA PNG stored without compression, so a lossless WebP of it is always smaller
    /// and the source is never kept instead (`keepable`).
    fn save_png_stored(path: &Path, width: u32, height: u32, rgba: &[u8]) {
        save_png_rgba(path, (width, height), rgba, png::Compression::NoCompression);
    }
    /// xorshift32: reproducible noise for fixtures that must not compress.
    fn noise(mut seed: u32) -> impl FnMut() -> [u8; 4] {
        move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed.to_le_bytes()
        }
    }

    /// Rewritten on purpose for roadmap item 2: this test used to assert that alpha is
    /// dropped as Pillow's `convert("RGB")` drops it. An image whose transparency is used
    /// now keeps it as a lossless WebP; an alpha channel that is opaque everywhere, or
    /// transparent everywhere, still gives Pillow's JPEG.
    #[test]
    fn used_transparency_becomes_lossless_webp_and_unused_alpha_stays_jpeg() {
        let root = tempfile::tempdir().unwrap();
        // RGBA: opaque red, half-transparent blue and fully transparent green.
        let rgba = RgbaImage::from_fn(64, 32, |x, _| {
            Rgba(match x {
                0..20 => [255, 0, 0, 255],
                20..40 => [0, 0, 255, 128],
                _ => [0, 255, 0, 0],
            })
        });
        let path = root.path().join("rgba.png");
        save_png_stored(&path, 64, 32, rgba.as_raw());
        let (outcome, output) = run(&path, MAX).unwrap();
        assert_eq!(
            (outcome.format.as_str(), outcome.decoder),
            ("Png/Rgba8", Decoder::Image)
        );
        assert_eq!(
            (outcome.output_format, outcome.alpha, outcome.extension),
            (OutputFormat::Webp, true, "webp")
        );
        assert!(!outcome.kept_original);
        assert_eq!(outcome.bytes, fs::metadata(&output).unwrap().len());
        let image = decoded_webp(&output);
        assert_eq!(image.dimensions(), (64, 32));
        // Lossless: visible pixels are exact; the colour under full transparency is cleared.
        assert_eq!(image.get_pixel(4, 16), &Rgba([255, 0, 0, 255]));
        assert_eq!(image.get_pixel(30, 16), &Rgba([0, 0, 255, 128]));
        assert_eq!(image.get_pixel(60, 16), &Rgba([0, 0, 0, 0]));

        // The same colours with an alpha channel that is opaque everywhere: a JPEG, as
        // Pillow wrote it.
        let opaque: Vec<u8> = rgba
            .pixels()
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect();
        let path = root.path().join("opaque.png");
        save_png(&path, 64, 32, &opaque, image::ExtendedColorType::Rgba8);
        let (outcome, output) = run(&path, MAX).unwrap();
        assert_eq!(
            (outcome.output_format, outcome.alpha, outcome.extension),
            (OutputFormat::Jpeg, false, "jpg")
        );
        let image = decoded(&output);
        assert_near(image.get_pixel(4, 16), [255, 0, 0]);
        assert_near(image.get_pixel(60, 16), [0, 255, 0]);

        // LA transparent everywhere shows nothing, so it stays a JPEG: grey replicated,
        // alpha dropped.
        let la: Vec<u8> = (0..32 * 32).flat_map(|_| [100, 0]).collect();
        let path = root.path().join("la.png");
        save_png(&path, 32, 32, &la, image::ExtendedColorType::La8);
        let (outcome, output) = run(&path, MAX).unwrap();
        assert!(!outcome.alpha);
        assert_near(decoded(&output).get_pixel(16, 16), [100, 100, 100]);
        // LA with its alpha used: grey replicated, alpha kept.
        let la: Vec<u8> = (0..32 * 32u32)
            .flat_map(|i| [100, if i % 32 < 16 { 255 } else { 60 }])
            .collect();
        let path = root.path().join("la_used.png");
        save_png(&path, 32, 32, &la, image::ExtendedColorType::La8);
        let (outcome, output) = run(&path, (16, 16)).unwrap();
        assert_eq!((outcome.format.as_str(), outcome.alpha), ("Png/La8", true));
        let image = decoded_webp(&output);
        assert_eq!(image.get_pixel(2, 8), &Rgba([100, 100, 100, 255]));
        // The resize works on 8-bit premultiplied colours, so at alpha 60 the grey comes
        // back within a few levels: 100 × 60 / 255 ≈ 24, and 24 × 255 / 60 = 102.
        let pixel = image.get_pixel(14, 8);
        assert_eq!(pixel[3], 60);
        assert!(
            pixel.0[..3].iter().all(|&v| v.abs_diff(100) <= 3),
            "{pixel:?}"
        );
    }
    #[test]
    fn alpha_counts_as_used_only_when_partly_transparent() {
        assert!(!alpha_used(&[1, 2, 3, 255, 4, 5, 6, 255]));
        assert!(!alpha_used(&[1, 2, 3, 0, 4, 5, 6, 0]));
        assert!(alpha_used(&[1, 2, 3, 255, 4, 5, 6, 0]));
        assert!(alpha_used(&[1, 2, 3, 254]));
        assert!(!alpha_used(&[]));
    }
    #[test]
    fn palette_with_transparency_keeps_it_and_an_opaque_trns_gives_its_colours() {
        let root = tempfile::tempdir().unwrap();
        let save = |name: &str, trns: u8| {
            let path = root.path().join(name);
            let mut encoder = png::Encoder::new(File::create(&path).unwrap(), 32, 16);
            encoder.set_color(png::ColorType::Indexed);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.set_palette(vec![0, 0, 255, 250, 200, 0]);
            encoder.set_trns(vec![trns]); // The alpha of index 0 (blue).
            let mut writer = encoder.write_header().unwrap();
            let indices: Vec<u8> = (0..32 * 16).map(|i| u8::from(i % 32 >= 16)).collect();
            writer.write_image_data(&indices).unwrap();
            writer.finish().unwrap();
            path
        };
        // Index 0 fully transparent: a WebP, transparent on the left (resized, so the
        // encode is used whatever the PNG's size).
        let (outcome, output) = run(&save("transparent.png", 0), (16, 16)).unwrap();
        assert_eq!((outcome.alpha, outcome.extension), (true, "webp"));
        let image = decoded_webp(&output);
        assert_eq!(image.dimensions(), (16, 8));
        assert_eq!(image.get_pixel(1, 4)[3], 0);
        assert_eq!(image.get_pixel(15, 4), &Rgba([250, 200, 0, 255]));
        // A tRNS entry that is opaque: Pillow's palette colours in a JPEG.
        let (outcome, output) = run(&save("opaque.png", 255), MAX).unwrap();
        assert_eq!((outcome.alpha, outcome.extension), (false, "jpg"));
        let image = decoded(&output);
        assert_near(image.get_pixel(2, 8), [0, 0, 255]);
        assert_near(image.get_pixel(30, 8), [250, 200, 0]);
    }
    #[test]
    fn resizing_with_alpha_does_not_bleed_the_hidden_colour() {
        let root = tempfile::tempdir().unwrap();
        // Opaque red beside fully transparent green, reduced by 4 and then resampled.
        let rgba = RgbaImage::from_fn(256, 64, |x, _| {
            Rgba(if x < 125 {
                [255, 0, 0, 255]
            } else {
                [0, 255, 0, 0]
            })
        });
        let path = root.path().join("edge.png");
        save_png(
            &path,
            256,
            64,
            rgba.as_raw(),
            image::ExtendedColorType::Rgba8,
        );
        let (outcome, output) = run(&path, (32, 32)).unwrap();
        assert_eq!(
            (outcome.width, outcome.height, outcome.alpha),
            (32, 8, true)
        );
        let image = decoded_webp(&output);
        let edge: Vec<&Rgba<u8>> = image.pixels().filter(|p| p[3] > 0 && p[3] < 255).collect();
        assert!(!edge.is_empty(), "the edge is partly transparent");
        for pixel in image.pixels().filter(|p| p[3] > 0) {
            assert!(
                pixel[0] >= 250 && pixel[1] <= 2,
                "{pixel:?} took the hidden green"
            );
        }
        // Without premultiplying, as the JPEG path resizes, the edge would turn green.
        let plain = thumbnail(
            Pixels {
                width: 256,
                height: 64,
                data: rgba.into_raw(),
            },
            (32, 32),
        )
        .unwrap();
        assert!(
            plain
                .data
                .as_chunks::<4>()
                .0
                .iter()
                .any(|p| p[3] > 0 && p[1] > 60)
        );
    }
    #[test]
    fn webp_output_keeps_the_exif_block() {
        let root = tempfile::tempdir().unwrap();
        let exif = exif_orientation(6);
        let path = root.path().join("exif.png");
        let mut encoder = png::Encoder::new(File::create(&path).unwrap(), 16, 16);
        encoder.set_color(png::ColorType::Rgba);
        let mut writer = encoder.write_header().unwrap();
        writer
            .write_chunk(png::chunk::ChunkType(*b"eXIf"), &exif)
            .unwrap();
        let pixels: Vec<u8> = (0..16 * 16u32)
            .flat_map(|i| [200, 10, 10, if i % 16 < 8 { 255 } else { 0 }])
            .collect();
        writer.write_image_data(&pixels).unwrap();
        writer.finish().unwrap();
        let (outcome, output) = run(&path, (8, 8)).unwrap();
        assert_eq!(
            (outcome.extension, outcome.exif_bytes),
            ("webp", exif.len())
        );
        let bytes = fs::read(&output).unwrap();
        let mut decoder =
            image::codecs::webp::WebPDecoder::new(std::io::Cursor::new(&bytes)).unwrap();
        use image::ImageDecoder;
        assert_eq!(decoder.exif_metadata().unwrap(), Some(exif));
        // The VP8X header announces EXIF and alpha.
        assert_eq!(&bytes[12..16], b"VP8X");
        assert_eq!(bytes[20] & 0x18, 0x18);
        assert_eq!(
            decoded_webp(&output).get_pixel(1, 4),
            &Rgba([200, 10, 10, 255])
        );
    }
    #[test]
    fn a_gif_with_a_transparent_index_becomes_webp() {
        let root = tempfile::tempdir().unwrap();
        let mut bytes = Vec::new();
        let mut encoder = gif::Encoder::new(&mut bytes, 4, 2, &[0, 0, 0, 30, 90, 200]).unwrap();
        let pixels = vec![1, 1, 0, 0, 1, 1, 0, 0];
        encoder
            .write_frame(&gif::Frame::from_indexed_pixels(4, 2, pixels, Some(0)))
            .unwrap();
        drop(encoder);
        let path = root.path().join("sticker.gif");
        fs::write(&path, &bytes).unwrap();
        let (outcome, output) = run(&path, MAX).unwrap();
        assert_eq!(
            (outcome.format.as_str(), outcome.alpha, outcome.extension),
            ("Gif/Rgba8", true, "webp")
        );
        // A GIF is never kept, however small: its output is the WebP.
        assert!(!outcome.kept_original);
        let image = decoded_webp(&output);
        assert_eq!(image.get_pixel(0, 0), &Rgba([30, 90, 200, 255]));
        assert_eq!(image.get_pixel(3, 1)[3], 0);
    }
    #[test]
    fn a_png_or_webp_with_transparency_is_kept_when_the_webp_is_not_smaller() {
        let root = tempfile::tempdir().unwrap();
        // A random 64×16 tile stacked four times: deflate (zlib level 6) finds the repeats,
        // while image-webp's encoder (top predictor, Huffman and pixel runs, no back
        // references) does not, so the PNG is far smaller than the lossless WebP of it.
        let mut next = noise(0x2545_F491);
        let tile: Vec<u8> = (0..64 * 16).flat_map(|_| next()).collect();
        let tiled = tile.repeat(4);
        let path = root.path().join("tiled.png");
        save_png_rgba(&path, (64, 64), &tiled, png::Compression::Balanced);
        let (outcome, output) = run(&path, MAX).unwrap();
        assert!(outcome.alpha && outcome.kept_original, "{outcome:?}");
        assert_eq!(outcome.extension, "png");
        assert!(outcome.encoded_bytes > outcome.bytes);
        assert_eq!(fs::read(&output).unwrap(), fs::read(&path).unwrap());
        // A resize always uses the encode.
        let resized = root.path().join("resized.png");
        fs::copy(&path, &resized).unwrap();
        let (outcome, output) = run(&resized, (32, 32)).unwrap();
        assert!(!outcome.kept_original);
        assert_eq!(outcome.extension, "webp");
        assert_eq!(decoded_webp(&output).dimensions(), (32, 32));

        // A WebP that this encoder wrote: the encode is the same size, so the source stays.
        let mut next = noise(7);
        let rgba: Vec<u8> = (0..24 * 24)
            .flat_map(|_| match next() {
                [.., 0..64] => [0, 0, 0, 0],
                [r, g, b, a] => [r, g, b, a],
            })
            .collect();
        let mut webp = Vec::new();
        image::codecs::webp::WebPEncoder::new_lossless(&mut webp)
            .encode(&rgba, 24, 24, image::ExtendedColorType::Rgba8)
            .unwrap();
        let path = root.path().join("own.webp");
        fs::write(&path, &webp).unwrap();
        let (outcome, output) = run(&path, MAX).unwrap();
        assert!(outcome.kept_original, "{outcome:?}");
        assert_eq!(
            (outcome.extension, outcome.encoded_bytes),
            ("webp", webp.len() as u64)
        );
        assert_eq!(fs::read(&output).unwrap(), webp);

        // Only PNG and WebP sources are kept for their transparency.
        assert!(keepable("Png/Rgba8", true) && keepable("WebP/Rgba8", true));
        assert!(!keepable("Gif/Rgba8", true) && !keepable("Bmp/Rgba8", true));
        assert!(!keepable("Png/Rgba8", false));
        assert_eq!(source_extension("WebP/Rgba8"), "webp");
        assert_eq!(source_extension("Png/La8"), "png");
        assert_eq!(source_extension("Jpeg/YCbCr"), "jpg");
    }
    #[test]
    fn a_webp_wider_than_the_format_allows_fails_clearly() {
        let root = tempfile::tempdir().unwrap();
        let width = WEBP_MAX_SIDE + 1;
        let rgba: Vec<u8> = (0..width)
            .flat_map(|x| [9, 9, 9, if x % 2 == 0 { 255 } else { 0 }])
            .collect();
        let path = root.path().join("wide.png");
        save_png(&path, width, 1, &rgba, image::ExtendedColorType::Rgba8);
        let error = run(&path, (20_000, 20_000)).unwrap_err().to_string();
        assert!(
            error.starts_with("A WebP holds at most 16384×16384"),
            "{error}"
        );
        assert!(!root.path().join("wide.png.out.jpg").exists());
    }
    #[test]
    fn sixteen_bit_pngs_use_the_high_byte_and_grey_is_not_clipped() {
        let root = tempfile::tempdir().unwrap();
        let rgb: Vec<u8> = (0..16 * 16)
            .flat_map(|_| [0x0080u16, 0x40ff, 0xC000])
            .flat_map(u16::to_ne_bytes)
            .collect();
        let path = root.path().join("rgb16.png");
        save_png(&path, 16, 16, &rgb, image::ExtendedColorType::Rgb16);
        let (outcome, output) = run(&path, MAX).unwrap();
        assert_eq!(outcome.format, "Png/Rgb16");
        assert_near(decoded(&output).get_pixel(8, 8), [0x00, 0x40, 0xC0]);
        // Pillow 10.3 clips 16-bit grey to 255 (white); the high byte is kept here.
        let grey: Vec<u8> = (0..16 * 16).flat_map(|_| 0x5A00u16.to_ne_bytes()).collect();
        let path = root.path().join("gray16.png");
        save_png(&path, 16, 16, &grey, image::ExtendedColorType::L16);
        let (_, output) = run(&path, MAX).unwrap();
        assert_near(decoded(&output).get_pixel(8, 8), [0x5A, 0x5A, 0x5A]);
    }
    #[test]
    fn png_exif_before_the_image_data_is_kept() {
        let root = tempfile::tempdir().unwrap();
        let exif = exif_orientation(3);
        let path = root.path().join("exif.png");
        let mut encoder = png::Encoder::new(File::create(&path).unwrap(), 8, 8);
        encoder.set_color(png::ColorType::Rgb);
        let mut writer = encoder.write_header().unwrap();
        writer
            .write_chunk(png::chunk::ChunkType(*b"eXIf"), &exif)
            .unwrap();
        writer.write_image_data(&[7; 8 * 8 * 3]).unwrap();
        writer.finish().unwrap();
        let (outcome, output) = run(&path, MAX).unwrap();
        assert_eq!(outcome.exif_bytes, exif.len());
        assert_eq!(jpeg_exif(&output), Some(exif));
    }
    #[test]
    fn bmp_24_and_32_bit_convert() {
        let root = tempfile::tempdir().unwrap();
        let rgb = halves(40, 20, [10, 200, 30], [220, 20, 140]);
        let path = root.path().join("24.bmp");
        image::codecs::bmp::BmpEncoder::new(&mut File::create(&path).unwrap())
            .write_image(rgb.as_raw(), 40, 20, image::ExtendedColorType::Rgb8)
            .unwrap();
        let (outcome, output) = run(&path, MAX).unwrap();
        assert_eq!((outcome.format.as_str(), outcome.width), ("Bmp/Rgb8", 40));
        assert_near(decoded(&output).get_pixel(3, 10), [10, 200, 30]);
        // 32-bit with an alpha mask: `image` reads the alpha, so a used one is kept.
        let rgba: Vec<u8> = rgb.pixels().flat_map(|p| [p[0], p[1], p[2], 128]).collect();
        let path = root.path().join("32.bmp");
        image::codecs::bmp::BmpEncoder::new(&mut File::create(&path).unwrap())
            .write_image(&rgba, 40, 20, image::ExtendedColorType::Rgba8)
            .unwrap();
        let (outcome, output) = run(&path, MAX).unwrap();
        assert_eq!(
            (outcome.format.as_str(), outcome.extension),
            ("Bmp/Rgba8", "webp")
        );
        assert_eq!(
            decoded_webp(&output).get_pixel(36, 10),
            &Rgba([220, 20, 140, 128])
        );
        // An opaque alpha: a JPEG, as before.
        let rgba: Vec<u8> = rgb.pixels().flat_map(|p| [p[0], p[1], p[2], 255]).collect();
        let path = root.path().join("32_opaque.bmp");
        image::codecs::bmp::BmpEncoder::new(&mut File::create(&path).unwrap())
            .write_image(&rgba, 40, 20, image::ExtendedColorType::Rgba8)
            .unwrap();
        let (_, output) = run(&path, MAX).unwrap();
        assert_near(decoded(&output).get_pixel(36, 10), [220, 20, 140]);
    }
    #[test]
    fn probe_reads_the_dimensions_from_the_header_alone() {
        let root = tempfile::tempdir().unwrap();
        let header = |name: &str| probe(&root.path().join(name)).unwrap();
        let rgb = halves(40, 20, [10, 200, 30], [220, 20, 140]);
        // A JPEG with a large APP segment before its frame header, skipped with a seek.
        save_jpeg(
            &root.path().join("a.jpg"),
            (40, 20),
            rgb.as_raw(),
            jpeg_encoder::ColorType::Rgb,
            |e| e.add_app_segment(2, vec![7; 60_000]).unwrap(),
        );
        assert_eq!(
            header("a.jpg"),
            Header {
                width: 40,
                height: 20,
                bytes_per_pixel: 4
            }
        );
        // Lossless (SOF3), decoded by jpeg-decoder with far more memory.
        let mut lossless = fs::read(root.path().join("a.jpg")).unwrap();
        let sof = lossless.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap();
        lossless[sof + 1] = 0xC3;
        fs::write(root.path().join("lossless.jpg"), lossless).unwrap();
        assert_eq!(header("lossless.jpg").bytes_per_pixel, 16);
        let rgba16: Vec<u8> = vec![9; 8 * 6 * 8];
        save_png(
            &root.path().join("b.png"),
            8,
            6,
            &rgba16,
            image::ExtendedColorType::Rgba16,
        );
        assert_eq!(
            (header("b.png").width, header("b.png").bytes_per_pixel),
            (8, 8)
        );
        save_png(
            &root.path().join("c.png"),
            5,
            3,
            &[1; 15],
            image::ExtendedColorType::L8,
        );
        assert_eq!(
            header("c.png"),
            Header {
                width: 5,
                height: 3,
                bytes_per_pixel: 1
            }
        );
        image::codecs::bmp::BmpEncoder::new(&mut File::create(root.path().join("d.bmp")).unwrap())
            .write_image(rgb.as_raw(), 40, 20, image::ExtendedColorType::Rgb8)
            .unwrap();
        assert_eq!((header("d.bmp").width, header("d.bmp").height), (40, 20));
        let mut gif =
            image::codecs::gif::GifEncoder::new(File::create(root.path().join("e.gif")).unwrap());
        gif.encode_frames([image::Frame::new(RgbaImage::new(24, 16))])
            .unwrap();
        drop(gif);
        assert_eq!((header("e.gif").width, header("e.gif").height), (24, 16));
        fs::write(root.path().join("f.png"), b"not an image").unwrap();
        assert!(probe(&root.path().join("f.png")).is_err());
        // 6000×4000 from a 10 MB file: about 209 MiB.
        let estimate = memory_estimate(
            10_000_000,
            &Header {
                width: 6000,
                height: 4000,
                bytes_per_pixel: 4,
            },
        );
        assert_eq!(estimate >> 20, 208);
    }
    #[test]
    fn a_jpeg_is_kept_when_its_encode_is_not_smaller() {
        let root = tempfile::tempdir().unwrap();
        // Detailed content, as in a photo: a flat image compresses to almost nothing.
        let mut seed = 0x2545_F491_u32;
        let rgb = RgbImage::from_fn(64, 48, |_, _| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            let [r, g, b, _] = seed.to_le_bytes();
            Rgb([r, g, b])
        });
        // Quality 40: re-encoding it at 85 makes it larger, so the source is published.
        let small = root.path().join("small.jpg");
        save_jpeg_quality(&small, (64, 48), rgb.as_raw(), 40);
        let (outcome, output) = run(&small, MAX).unwrap();
        assert!(outcome.kept_original, "{outcome:?}");
        assert!(outcome.encoded_bytes >= outcome.bytes);
        assert_eq!(fs::read(&output).unwrap(), fs::read(&small).unwrap());
        // Quality 100: the encode at 85 is smaller and is used.
        let large = root.path().join("large.jpg");
        save_jpeg_quality(&large, (64, 48), rgb.as_raw(), 100);
        let (outcome, output) = run(&large, MAX).unwrap();
        assert!(!outcome.kept_original);
        assert_eq!(outcome.bytes, fs::metadata(&output).unwrap().len());
        assert!(outcome.bytes < fs::metadata(&large).unwrap().len());
        // A resize always uses the encode, however small the source.
        let resized = root.path().join("resized.jpg");
        fs::copy(&small, &resized).unwrap();
        let (outcome, _) = run(&resized, (32, 32)).unwrap();
        assert!(!outcome.kept_original);
        assert_eq!((outcome.width, outcome.height), (32, 24));
        // A PNG without used transparency is never kept, and neither is a CMYK JPEG.
        assert!(!keepable("Png/Rgb8", false));
        assert!(!keepable("Jpeg/CMYK", false) && !keepable("Jpeg/YCCK", false));
        assert!(keepable("Jpeg/YCbCr", false) && keepable("Jpeg/Luma", false));
    }

    fn save_jpeg_quality(path: &Path, size: (u32, u32), rgb: &[u8], quality: u8) {
        jpeg_encoder::Encoder::new_file(path, quality)
            .unwrap()
            .encode(
                rgb,
                size.0 as u16,
                size.1 as u16,
                jpeg_encoder::ColorType::Rgb,
            )
            .unwrap();
    }

    /// A WebP header alone: `RIFF`, `WEBP`, then `chunk` with `body`. Enough for `probe`
    /// and the animation check, not for decoding.
    fn webp_header(chunk: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = b"RIFF".to_vec();
        out.extend_from_slice(&((body.len() + 12) as u32).to_le_bytes());
        out.extend_from_slice(b"WEBP");
        out.extend_from_slice(chunk);
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(body);
        out
    }
    fn vp8x(flags: u8, width: u32, height: u32) -> Vec<u8> {
        let mut body = vec![flags, 0, 0, 0];
        body.extend_from_slice(&(width - 1).to_le_bytes()[..3]);
        body.extend_from_slice(&(height - 1).to_le_bytes()[..3]);
        webp_header(b"VP8X", &body)
    }

    #[test]
    fn a_webp_converts_to_jpeg_and_its_header_is_probed() {
        let root = tempfile::tempdir().unwrap();
        let webp = |name: &str, alpha: u8| {
            let rgba = RgbaImage::from_fn(40, 20, |x, _| {
                Rgba(if x < 20 {
                    [10, 200, 30, 255]
                } else {
                    [220, 20, 140, alpha]
                })
            });
            let mut bytes = Vec::new();
            image::codecs::webp::WebPEncoder::new_lossless(&mut bytes)
                .encode(rgba.as_raw(), 40, 20, image::ExtendedColorType::Rgba8)
                .unwrap();
            let path = root.path().join(name);
            fs::write(&path, &bytes).unwrap();
            path
        };
        let path = webp("photo.webp", 255);
        assert!(!is_animated_webp(&path));
        assert_eq!(
            probe(&path).unwrap(),
            Header {
                width: 40,
                height: 20,
                bytes_per_pixel: 4
            }
        );
        let (outcome, output) = run(&path, MAX).unwrap();
        assert_eq!((outcome.width, outcome.height), (40, 20));
        assert_eq!((outcome.alpha, outcome.extension), (false, "jpg"));
        let jpeg = decoded(&output);
        let near = |a: &Rgb<u8>, b: [u8; 3]| a.0.iter().zip(b).all(|(x, y)| x.abs_diff(y) < 12);
        assert!(near(jpeg.get_pixel(5, 10), [10, 200, 30]));
        assert!(near(jpeg.get_pixel(35, 10), [220, 20, 140]));
        // With its transparency used it stays a WebP and keeps it (resized, so the encode
        // is used rather than the source).
        let (outcome, output) = run(&webp("sticker.webp", 0), (20, 20)).unwrap();
        assert_eq!(
            (outcome.format.as_str(), outcome.alpha, outcome.extension),
            ("WebP/Rgba8", true, "webp")
        );
        let image = decoded_webp(&output);
        assert_eq!(image.dimensions(), (20, 10));
        assert_eq!(image.get_pixel(2, 5), &Rgba([10, 200, 30, 255]));
        assert_eq!(image.get_pixel(18, 5)[3], 0);

        // Extended (VP8X) and lossy (VP8) headers.
        let extended = root.path().join("extended.webp");
        fs::write(&extended, vp8x(0x10, 3000, 2000)).unwrap();
        assert_eq!(
            (
                probe(&extended).unwrap().width,
                probe(&extended).unwrap().height
            ),
            (3000, 2000)
        );
        let mut frame = vec![0x50, 0x2B, 0x01, 0x9D, 0x01, 0x2A];
        frame.extend_from_slice(&(640u16 | 0x4000).to_le_bytes()); // Upscale bits ignored.
        frame.extend_from_slice(&480u16.to_le_bytes());
        let lossy = root.path().join("lossy.webp");
        fs::write(&lossy, webp_header(b"VP8 ", &frame)).unwrap();
        assert_eq!(
            (probe(&lossy).unwrap().width, probe(&lossy).unwrap().height),
            (640, 480)
        );
    }

    #[test]
    fn an_animated_webp_is_detected_and_not_flattened() {
        let root = tempfile::tempdir().unwrap();
        let animated = root.path().join("moving.webp");
        fs::write(&animated, vp8x(0x02 | 0x10, 24, 16)).unwrap();
        assert!(is_animated_webp(&animated));
        assert_eq!(run(&animated, MAX).unwrap_err().to_string(), ANIMATED_WEBP);
        // By content: the same file named .png is refused too.
        let renamed = root.path().join("moving.png");
        fs::copy(&animated, &renamed).unwrap();
        assert_eq!(run(&renamed, MAX).unwrap_err().to_string(), ANIMATED_WEBP);
        let still = root.path().join("still.webp");
        fs::write(&still, vp8x(0x10, 24, 16)).unwrap();
        assert!(!is_animated_webp(&still));
        assert!(!is_animated_webp(&root.path().join("missing.webp")));
        fs::write(root.path().join("short.webp"), b"RIFF").unwrap();
        assert!(!is_animated_webp(&root.path().join("short.webp")));
    }

    #[test]
    fn an_animated_gif_is_detected_and_not_flattened() {
        let root = tempfile::tempdir().unwrap();
        let write = |name: &str, bytes: &[u8]| {
            let path = root.path().join(name);
            fs::write(&path, bytes).unwrap();
            path
        };
        let frame =
            |colour: [u8; 4]| image::Frame::new(RgbaImage::from_pixel(24, 16, Rgba(colour)));
        let mut animated = Vec::new();
        image::codecs::gif::GifEncoder::new(&mut animated)
            .encode_frames([frame([255, 0, 0, 255]), frame([0, 0, 255, 255])])
            .unwrap();
        let still = test_gif(1);
        let two = test_gif(2);

        let path = write("animated.gif", &animated);
        assert!(is_animated_gif(&path));
        let error = run(&path, MAX).unwrap_err().to_string();
        assert_eq!(error, ANIMATED_GIF);
        assert!(!root.path().join("animated.gif.out.jpg").exists());
        // By content: the same GIF named .png is refused too.
        assert!(is_animated_gif(&write("animated.png", &two)));
        assert_eq!(
            run(&root.path().join("animated.png"), MAX)
                .unwrap_err()
                .to_string(),
            ANIMATED_GIF
        );

        // One frame converts as before.
        let path = write("still.gif", &still);
        assert!(!is_animated_gif(&path));
        let (outcome, _) = run(&path, MAX).unwrap();
        assert_eq!((outcome.width, outcome.height), (2, 2));

        // Not a GIF, cut before the second frame, unreadable: not animated; converting
        // reports their errors as before.
        assert!(!is_animated_gif(&write("text.gif", b"not an image")));
        let cut = write("cut.gif", &two[..two.len() - 12]);
        assert!(!is_animated_gif(&cut));
        assert!(!is_animated_gif(&root.path().join("missing.gif")));
        let error = run(&root.path().join("text.gif"), MAX).unwrap_err();
        assert!(error.to_string().starts_with("cannot identify image file"));
        assert!(!matches!(run(&cut, MAX), Err(e) if e.to_string() == ANIMATED_GIF));
    }
    #[test]
    fn cmyk_progressive_and_grey_jpegs_convert() {
        let root = tempfile::tempdir().unwrap();
        // No ink is white, full black ink is black.
        let cmyk: Vec<u8> = (0..32 * 16)
            .flat_map(|i| {
                if i % 32 < 16 {
                    [0, 0, 0, 0]
                } else {
                    [0, 0, 0, 255]
                }
            })
            .collect();
        let path = root.path().join("cmyk.jpg");
        save_jpeg(
            &path,
            (32, 16),
            &cmyk,
            jpeg_encoder::ColorType::Cmyk,
            |_| {},
        );
        let (outcome, output) = run(&path, MAX).unwrap();
        assert_eq!(
            (outcome.format.as_str(), outcome.decoder),
            ("Jpeg/CMYK", Decoder::Zune)
        );
        let image = decoded(&output);
        assert_near(image.get_pixel(4, 8), [255, 255, 255]);
        assert_near(image.get_pixel(28, 8), [0, 0, 0]);

        let rgb = halves(64, 48, [200, 30, 30], [30, 30, 200]);
        let path = root.path().join("progressive.jpg");
        save_jpeg(
            &path,
            (64, 48),
            rgb.as_raw(),
            jpeg_encoder::ColorType::Rgb,
            |e| e.set_progressive(true),
        );
        assert!(segments(&path).iter().any(|(m, _)| *m == 0xC2));
        let (outcome, output) = run(&path, (32, 32)).unwrap();
        assert_eq!(outcome.decoder, Decoder::Zune);
        let image = decoded(&output);
        assert_eq!(image.dimensions(), (32, 24));
        assert_near(image.get_pixel(2, 12), [200, 30, 30]);
        // The output is baseline whatever the source was.
        assert!(segments(&output).iter().any(|(m, _)| *m == 0xC0));

        let path = root.path().join("grey.jpg");
        save_jpeg(
            &path,
            (16, 16),
            &[90; 256],
            jpeg_encoder::ColorType::Luma,
            |_| {},
        );
        let (outcome, output) = run(&path, MAX).unwrap();
        assert_eq!(outcome.decoder, Decoder::Zune);
        assert_near(decoded(&output).get_pixel(8, 8), [90, 90, 90]);
    }
    #[test]
    fn exif_orientation_is_copied_and_pixels_are_not_rotated() {
        let root = tempfile::tempdir().unwrap();
        let exif = exif_orientation(6);
        let rgb = halves(64, 32, [250, 250, 0], [0, 0, 120]);
        let path = root.path().join("phone.jpg");
        save_jpeg(
            &path,
            (64, 32),
            rgb.as_raw(),
            jpeg_encoder::ColorType::Rgb,
            |e| e.add_exif_metadata(&exif).unwrap(),
        );
        let (outcome, output) = run(&path, (32, 32)).unwrap();
        assert_eq!(outcome.decoder, Decoder::Zune);
        assert_eq!(jpeg_exif(&output), Some(exif.clone()));
        assert_eq!(outcome.exif_bytes, exif.len());
        let image = decoded(&output);
        assert_eq!(image.dimensions(), (32, 16)); // Landscape, as stored.
        assert_near(image.get_pixel(2, 8), [250, 250, 0]);
        assert_near(image.get_pixel(30, 8), [0, 0, 120]);
        // One APP1, right after JFIF, as Pillow writes them.
        let markers: Vec<u8> = segments(&output).iter().map(|(m, _)| *m).collect();
        assert_eq!(&markers[..2], [0xE0, 0xE1]);
        assert_eq!(markers.iter().filter(|m| **m == 0xE1).count(), 1);
    }
    #[test]
    fn sizes_follow_thumbnail_without_upscaling() {
        let root = tempfile::tempdir().unwrap();
        for (size, max, expected) in [
            ((10, 10), MAX, (10, 10)),            // Small images are never enlarged.
            ((200, 100), (200, 200), (200, 100)), // Exactly at the limit.
            ((200, 200), (200, 200), (200, 200)),
            ((201, 100), (200, 200), (200, 100)),
            ((800, 3), (200, 200), (200, 1)), // Extreme aspect ratios keep at least 1 px.
            ((3, 800), (200, 200), (1, 200)),
            ((300, 200), (100, 400), (100, 67)),
        ] {
            let path = root.path().join(format!("{}x{}.png", size.0, size.1));
            let image = RgbImage::from_fn(size.0, size.1, |x, y| Rgb([x as u8, y as u8, 99]));
            save_png(
                &path,
                size.0,
                size.1,
                image.as_raw(),
                image::ExtendedColorType::Rgb8,
            );
            let (outcome, output) = run(&path, max).unwrap();
            assert_eq!((outcome.width, outcome.height), expected, "{size:?}");
            assert_eq!((outcome.source_width, outcome.source_height), size);
            assert_eq!(decoded(&output).dimensions(), expected);
            assert_eq!(outcome.bytes, fs::metadata(&output).unwrap().len());
        }
    }
    #[test]
    fn libjpeg_layout_at_every_quality() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("source.png");
        let image = RgbImage::from_fn(48, 32, |x, y| Rgb([x as u8 * 5, y as u8 * 7, 50]));
        save_png(
            &path,
            48,
            32,
            image.as_raw(),
            image::ExtendedColorType::Rgb8,
        );
        let mut sizes = Vec::new();
        for quality in [1, 50, 95, 100] {
            let output = root.path().join(format!("q{quality}.jpg"));
            convert(&path, &output, quality, MAX, &AtomicBool::new(false)).unwrap();
            let segments = segments(&output);
            let frame = &segments.iter().find(|(m, _)| *m == 0xC0).unwrap().1;
            // Three components: Y sampled 2×2, Cb and Cr 1×1, so 4:2:0 at 95 and 100 too.
            assert_eq!(
                (frame[5], frame[7], frame[10], frame[13]),
                (3, 0x22, 0x11, 0x11)
            );
            sizes.push(fs::metadata(&output).unwrap().len());
        }
        assert!(sizes.windows(2).all(|w| w[0] < w[1]), "{sizes:?}");
    }
    /// jpeg-encoder's interleaved output with the standard tables, as `encode` starts.
    fn standard_tables(image: &RgbImage, quality: u8) -> Vec<u8> {
        let mut jpeg = Vec::new();
        let mut encoder = jpeg_encoder::Encoder::new(&mut jpeg, quality);
        encoder.set_sampling_factor(jpeg_encoder::SamplingFactor::F_2_2);
        encoder.set_chroma_subsampling_method(jpeg_encoder::ChromaSubsamplingMethod::Average);
        let (w, h) = (image.width() as u16, image.height() as u16);
        encoder
            .encode(image.as_raw(), w, h, jpeg_encoder::ColorType::Rgb)
            .unwrap();
        jpeg
    }
    #[test]
    fn huffman_optimization_is_lossless_and_smaller() {
        let flat = halves(64, 32, [255, 0, 0], [0, 255, 0]);
        let noise = RgbImage::from_fn(97, 61, |x, y| {
            let v = x.wrapping_mul(2_654_435_761) ^ y.wrapping_mul(40_503);
            Rgb([(v >> 3) as u8, (v >> 11) as u8, (v >> 19) as u8])
        });
        let gradient = RgbImage::from_fn(333, 17, |x, y| Rgb([x as u8, (y * 15) as u8, 128]));
        for (name, image) in [
            ("flat", flat),
            ("noise", noise),
            ("gradient", gradient),
            ("one pixel", RgbImage::from_pixel(1, 1, Rgb([9, 99, 199]))),
            (
                "odd",
                RgbImage::from_fn(17, 9, |x, y| Rgb([(x * y) as u8, 0, 255])),
            ),
            (
                "strip",
                RgbImage::from_fn(900, 2, |x, _| Rgb([x as u8, 50, 9])),
            ),
        ] {
            for quality in [10, 85, 100] {
                let standard = standard_tables(&image, quality);
                let optimized = huffman::optimize(&standard).unwrap();
                assert!(optimized.len() < standard.len(), "{name} q{quality}");
                let decode = |bytes: &[u8]| image::load_from_memory(bytes).unwrap().into_rgb8();
                assert_eq!(decode(&optimized), decode(&standard), "{name} q{quality}");
                // Recoding an optimized file again changes nothing.
                assert_eq!(huffman::optimize(&optimized).unwrap(), optimized, "{name}");
            }
        }
        // What it does not handle is an error, so `encode` keeps its input.
        let mut progressive = Vec::new();
        let mut encoder = jpeg_encoder::Encoder::new(&mut progressive, 85);
        encoder.set_progressive(true);
        encoder
            .encode(&[1; 48], 4, 4, jpeg_encoder::ColorType::Rgb)
            .unwrap();
        assert!(huffman::optimize(&progressive).is_err());
        assert!(huffman::optimize(b"not a jpeg").is_err());
    }
    #[test]
    fn output_is_one_interleaved_scan_that_the_jpeg_decoder_reads_back() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("source.png");
        let image = halves(64, 32, [255, 0, 0], [0, 255, 0]);
        save_png(
            &path,
            64,
            32,
            image.as_raw(),
            image::ExtendedColorType::Rgb8,
        );
        let (outcome, output) = run(&path, MAX).unwrap();
        assert!(outcome.huffman_optimized);
        let bytes = fs::read(&output).unwrap();
        // Byte stuffing keeps FF DA out of the entropy-coded data.
        let scans = bytes.windows(2).filter(|w| w == &[0xFF, 0xDA]).count();
        assert_eq!(scans, 1);
        assert_eq!(segments(&output).last().unwrap().1[0], 3); // All three components.
        // Converting the output again gives the same colours.
        let (_, again) = run(&output, MAX).unwrap();
        let image = decoded(&again);
        assert_near(image.get_pixel(4, 16), [255, 0, 0]);
        assert_near(image.get_pixel(60, 16), [0, 255, 0]);
    }
    /// A JPEG written by jpeg-encoder at quality 90; `separate` lets it optimize its tables,
    /// which writes each component in its own scan (jpeg-encoder 0.7.1).
    fn jpeg_bytes(
        image: &[u8],
        (width, height): (u16, u16),
        color: jpeg_encoder::ColorType,
        factor: jpeg_encoder::SamplingFactor,
        separate: bool,
        setup: impl FnOnce(&mut jpeg_encoder::Encoder<&mut Vec<u8>>),
    ) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut encoder = jpeg_encoder::Encoder::new(&mut bytes, 90);
        encoder.set_sampling_factor(factor);
        encoder.set_optimized_huffman_tables(separate);
        setup(&mut encoder);
        encoder.encode(image, width, height, color).unwrap();
        bytes
    }
    fn scans(bytes: &[u8]) -> usize {
        // Byte stuffing keeps FF DA out of the entropy-coded data.
        bytes.windows(2).filter(|w| w == &[0xFF, 0xDA]).count()
    }
    /// The source decoded as the converter decodes it, as RGB.
    fn source_pixels(bytes: &[u8]) -> (RgbImage, Decoder) {
        let decoded = jpeg::decode(bytes).unwrap();
        let rgb: Vec<u8> = decoded
            .pixels
            .data
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[1], p[2]])
            .collect();
        let image = RgbImage::from_raw(decoded.pixels.width, decoded.pixels.height, rgb);
        (image.unwrap(), decoded.decoder)
    }
    /// Smooth photo-like content with saturated blocks, whose edges show wrong chroma.
    fn blocks(width: u32, height: u32) -> RgbImage {
        let mut image = photo(width, height);
        for (x, y, pixel) in image.enumerate_pixels_mut() {
            if (x / 16 + y / 16) % 3 == 0 {
                *pixel = Rgb([[255, 0, 0], [0, 200, 0], [0, 0, 255]][(x / 16 % 3) as usize]);
            }
        }
        image
    }
    #[test]
    fn separate_scans_decode_through_jpeg_decoder_with_the_colours_of_one_scan() {
        use jpeg_encoder::{ColorType, SamplingFactor as F};
        let (w, h) = (101, 67); // Not a multiple of any MCU size.
        let image = blocks(w, h);
        let size = (w as u16, h as u16);
        // (jpeg-encoder writes 4:1:1 and 4:1:0 in separate scans even with its standard
        // tables.)
        for factor in [F::F_2_2, F::F_2_1, F::F_1_1, F::F_1_2] {
            let separate = jpeg_bytes(image.as_raw(), size, ColorType::Rgb, factor, true, |_| {});
            let interleaved =
                jpeg_bytes(image.as_raw(), size, ColorType::Rgb, factor, false, |_| {});
            assert_eq!(
                (scans(&separate), scans(&interleaved)),
                (3, 1),
                "{factor:?}"
            );
            // The same coefficients in either layout, so both decode to (nearly) the same
            // pixels; zune-jpeg alone decoded 4:2:0 in separate scans at about 6 dB.
            let (a, decoder) = source_pixels(&separate);
            let (b, zune) = source_pixels(&interleaved);
            assert_eq!((decoder, zune), (Decoder::JpegDecoder, Decoder::Zune));
            assert!(psnr(&a, &b) >= 45.0, "{factor:?}: {:.1} dB", psnr(&a, &b));
            assert_near(a.get_pixel(8, 8), [255, 0, 0]);
            assert_near(a.get_pixel(24, 40), [0, 200, 0]);
        }
        // A converted output is the same picture as the converted interleaved source.
        let root = tempfile::tempdir().unwrap();
        let (separate, interleaved) = (root.path().join("s.jpg"), root.path().join("i.jpg"));
        let bytes = jpeg_bytes(image.as_raw(), size, ColorType::Rgb, F::F_2_2, true, |_| {});
        fs::write(&separate, bytes).unwrap();
        let bytes = jpeg_bytes(
            image.as_raw(),
            size,
            ColorType::Rgb,
            F::F_2_2,
            false,
            |_| {},
        );
        fs::write(&interleaved, bytes).unwrap();
        let (outcome, a) = run(&separate, (50, 50)).unwrap();
        let (other, b) = run(&interleaved, (50, 50)).unwrap();
        assert_eq!(
            (outcome.format.as_str(), outcome.decoder, other.decoder),
            ("Jpeg/YCbCr", Decoder::JpegDecoder, Decoder::Zune)
        );
        // The diagnostic log names the decoder.
        let logged = |outcome: &Outcome| serde_json::to_value(outcome).unwrap()["decoder"].clone();
        assert_eq!(
            (logged(&outcome), logged(&other)),
            ("jpeg-decoder".into(), "zune".into())
        );
        assert_eq!((outcome.width, outcome.height), (50, 33));
        let quality = psnr(&decoded(&a), &decoded(&b));
        assert!(quality >= 40.0, "{quality:.1} dB");
    }
    #[test]
    fn separate_scans_keep_exif_and_orientation_and_fail_when_truncated() {
        use jpeg_encoder::{ColorType, SamplingFactor as F};
        let root = tempfile::tempdir().unwrap();
        let exif = exif_orientation(6);
        // Two colours above saturated 8-pixel blocks: jpeg-encoder 0.7.1 panics when it
        // optimizes the tables of flat content with restart markers.
        let palette = [
            [255, 0, 0],
            [0, 255, 0],
            [0, 0, 255],
            [255, 255, 255],
            [0; 3],
        ];
        let rgb = RgbImage::from_fn(64, 48, |x, y| match y {
            0..32 if x < 32 => Rgb([250, 250, 0]),
            0..32 => Rgb([0, 0, 120]),
            _ => Rgb(palette[(x / 8 + y / 8) as usize % 5]),
        });
        // Restart markers after every MCU.
        let bytes = jpeg_bytes(
            rgb.as_raw(),
            (64, 48),
            ColorType::Rgb,
            F::F_2_2,
            true,
            |e| {
                e.add_exif_metadata(&exif).unwrap();
                e.set_restart_interval(1);
            },
        );
        assert_eq!(scans(&bytes), 3);
        assert!(bytes.windows(2).any(|w| w == [0xFF, 0xD0]));
        let path = root.path().join("phone.jpg");
        fs::write(&path, &bytes).unwrap();
        let (outcome, output) = run(&path, (32, 32)).unwrap();
        assert_eq!(outcome.decoder, Decoder::JpegDecoder);
        assert_eq!(jpeg_exif(&output), Some(exif.clone()));
        assert_eq!(outcome.exif_bytes, exif.len());
        let image = decoded(&output);
        assert_eq!(image.dimensions(), (32, 24)); // Landscape, as stored.
        assert_near(image.get_pixel(2, 6), [250, 250, 0]);
        assert_near(image.get_pixel(30, 6), [0, 0, 120]);
        // Cut in the middle, right after the first scan, or only the end marker missing:
        // truncated, as with Pillow, and no output.
        let second_scan = bytes
            .windows(2)
            .enumerate()
            .filter(|(_, w)| w == &[0xFF, 0xDA])
            .nth(1)
            .unwrap()
            .0;
        for (name, cut) in [
            ("half", bytes.len() / 2),
            ("first scan", second_scan),
            ("no end", bytes.len() - 2),
        ] {
            let path = root.path().join(format!("{name}.jpg"));
            fs::write(&path, &bytes[..cut]).unwrap();
            let error = run(&path, (32, 32)).unwrap_err().to_string();
            assert!(
                error.starts_with("image file is truncated"),
                "{name}: {error}"
            );
            assert!(!path.with_file_name(format!("{name}.jpg.out.jpg")).exists());
        }
    }
    #[test]
    fn cmyk_ycck_and_rgb_jpegs_convert_in_every_layout() {
        use jpeg_encoder::{ColorType, SamplingFactor as F};
        // No ink is white, full black ink is black (Pillow's cmyk2rgb).
        let cmyk: Vec<u8> = (0..64 * 32)
            .flat_map(|i| {
                if i % 64 < 32 {
                    [0, 0, 0, 0]
                } else {
                    [0, 0, 0, 255]
                }
            })
            .collect();
        for (color, factor, separate, decoder, format) in [
            (ColorType::Cmyk, F::F_1_1, false, Decoder::Zune, "Jpeg/CMYK"),
            (
                ColorType::Cmyk,
                F::F_1_1,
                true,
                Decoder::JpegDecoder,
                "Jpeg/CMYK",
            ),
            // jpeg-encoder samples K, not C, at 2×2: zune-jpeg decoded wrong colours when
            // interleaved and panicked in separate scans.
            (
                ColorType::Cmyk,
                F::F_2_2,
                false,
                Decoder::JpegDecoder,
                "Jpeg/CMYK",
            ),
            (
                ColorType::Cmyk,
                F::F_2_2,
                true,
                Decoder::JpegDecoder,
                "Jpeg/CMYK",
            ),
            // zune-jpeg panicked on every YCCK JPEG before.
            (
                ColorType::CmykAsYcck,
                F::F_1_1,
                false,
                Decoder::Zune,
                "Jpeg/YCCK",
            ),
            (
                ColorType::CmykAsYcck,
                F::F_2_2,
                false,
                Decoder::Zune,
                "Jpeg/YCCK",
            ),
            (
                ColorType::CmykAsYcck,
                F::F_2_2,
                true,
                Decoder::JpegDecoder,
                "Jpeg/YCCK",
            ),
        ] {
            let bytes = jpeg_bytes(&cmyk, (64, 32), color, factor, separate, |_| {});
            let label = format!("{color:?} {factor:?} separate {separate}");
            let decoded = jpeg::decode(&bytes).unwrap();
            assert_eq!(
                (decoded.decoder, decoded.format.as_str()),
                (decoder, format),
                "{label}"
            );
            let (image, _) = source_pixels(&bytes);
            assert_near(image.get_pixel(4, 16), [255, 255, 255]);
            assert_near(image.get_pixel(60, 16), [0, 0, 0]);
        }
        // An RGB JPEG (no JFIF, Adobe transform 0): stored without a colour transform.
        // zune-jpeg had no RGB to RGBA mapping, so these failed before.
        let stored = halves(64, 32, [200, 30, 60], [20, 90, 240]);
        for separate in [false, true] {
            let mut bytes = jpeg_bytes(
                stored.as_raw(),
                (64, 32),
                ColorType::Ycbcr,
                F::F_1_1,
                separate,
                |e| {
                    e.add_app_segment(14, b"Adobe\0\x64\0\0\0\0\0".to_vec())
                        .unwrap();
                },
            );
            assert_eq!(&bytes[2..4], [0xFF, 0xE0]);
            bytes[3] = 0xEF; // JFIF would mean YCbCr; APP15 is ignored.
            let decoded = jpeg::decode(&bytes).unwrap();
            let expected = if separate {
                Decoder::JpegDecoder
            } else {
                Decoder::Zune
            };
            assert_eq!(
                (decoded.decoder, decoded.format.as_str()),
                (expected, "Jpeg/RGB")
            );
            let (image, _) = source_pixels(&bytes);
            assert_near(image.get_pixel(4, 16), [200, 30, 60]);
            assert_near(image.get_pixel(60, 16), [20, 90, 240]);
        }
    }
    #[test]
    fn arithmetic_coding_and_12_bit_jpegs_fail_with_a_clear_message() {
        let root = tempfile::tempdir().unwrap();
        let rgb = halves(32, 16, [10, 20, 30], [40, 50, 60]);
        let bytes = jpeg_bytes(
            rgb.as_raw(),
            (32, 16),
            jpeg_encoder::ColorType::Rgb,
            jpeg_encoder::SamplingFactor::F_2_2,
            false,
            |_| {},
        );
        let sof = bytes.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap();
        for (name, offset, value, expected) in [
            (
                "arithmetic",
                sof + 1,
                0xC9,
                "unsupported JPEG (arithmetic coding)",
            ),
            (
                "hierarchical",
                sof + 1,
                0xC5,
                "unsupported JPEG (hierarchical mode)",
            ),
            ("12-bit", sof + 4, 12, "unsupported JPEG (12-bit samples)"),
        ] {
            let mut patched = bytes.clone();
            patched[offset] = value;
            let path = root.path().join(format!("{name}.jpg"));
            fs::write(&path, patched).unwrap();
            let error = run(&path, MAX).unwrap_err().to_string();
            assert!(error.starts_with(expected), "{name}: {error}");
            assert!(error.ends_with("Save the image again with another program to convert it"));
        }
    }
    #[test]
    fn content_decides_the_format_and_damaged_files_fail_like_pillow() {
        let root = tempfile::tempdir().unwrap();
        let rgb = halves(256, 128, [10, 120, 230], [240, 100, 20]);
        let mut jpeg = Vec::new();
        jpeg_encoder::Encoder::new(&mut jpeg, 90)
            .encode(rgb.as_raw(), 256, 128, jpeg_encoder::ColorType::Rgb)
            .unwrap();
        let mut png = Vec::new();
        image::codecs::png::PngEncoder::new(&mut png)
            .write_image(rgb.as_raw(), 256, 128, image::ExtendedColorType::Rgb8)
            .unwrap();
        let mut bmp = Vec::new();
        image::codecs::bmp::BmpEncoder::new(&mut bmp)
            .write_image(rgb.as_raw(), 256, 128, image::ExtendedColorType::Rgb8)
            .unwrap();
        let mut gif = Vec::new();
        image::codecs::gif::GifEncoder::new(&mut gif)
            .encode(rgb.as_raw(), 256, 128, image::ExtendedColorType::Rgb8)
            .unwrap();
        let mut junk_after_end = jpeg.clone();
        junk_after_end.extend_from_slice(b"trailing junk");
        // A JPEG named .png, junk after the end of a JPEG and a PNG without its IEND chunk
        // convert, as with Pillow.
        let no_end = png[..png.len() - 12].to_vec();
        assert!(png.ends_with(&PNG_END));
        for (name, bytes) in [
            ("jpeg named.png", &jpeg),
            ("junk after end.jpg", &junk_after_end),
            ("no end.png", &no_end),
        ] {
            let path = root.path().join(name);
            fs::write(&path, bytes).unwrap();
            assert_eq!(run(&path, MAX).unwrap().0.width, 256, "{name}");
        }
        let failed = |name: &str, bytes: &[u8]| {
            let path = root.path().join(name);
            fs::write(&path, bytes).unwrap();
            let error = run(&path, MAX).unwrap_err().to_string();
            assert!(!path.with_file_name(format!("{name}.out.jpg")).exists());
            error
        };
        let error = failed("not an image.png", b"plain text, not an image");
        assert!(error.starts_with("cannot identify image file '"), "{error}");
        assert!(error.contains("not an image.png"), "{error}");
        let error = failed("empty.jpg", b"");
        assert!(error.starts_with("cannot identify image file"), "{error}");
        for (name, bytes) in [
            ("truncated.jpg", &jpeg[..jpeg.len() / 2]),
            ("truncated.png", &png[..png.len() / 2]),
            ("truncated.bmp", &bmp[..bmp.len() / 2]),
            ("truncated.gif", &gif[..gif.len() / 2]),
        ] {
            let error = failed(name, bytes);
            assert!(
                error.starts_with("image file is truncated"),
                "{name}: {error}"
            );
        }
    }
    #[test]
    fn a_decompression_bomb_is_refused_from_its_header() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("bomb.png");
        let mut encoder = png::Encoder::new(File::create(&path).unwrap(), 20_000, 20_000);
        encoder.set_color(png::ColorType::Grayscale);
        // The header and a few bytes of data: the size alone must refuse it.
        let mut writer = encoder.write_header().unwrap();
        writer
            .write_chunk(png::chunk::ChunkType(*b"IDAT"), &[0x78, 0x9C, 0x03, 0x00])
            .unwrap();
        drop(writer);
        let error = run(&path, MAX).unwrap_err().to_string();
        assert!(
            error.starts_with("Image size (400000000 pixels) exceeds limit of 178956970"),
            "{error}"
        );
    }
    #[test]
    fn a_stop_leaves_no_output_and_an_existing_output_is_never_replaced() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("source.png");
        save_png(&path, 4, 4, &[1; 48], image::ExtendedColorType::Rgb8);
        let output = root.path().join("out.jpg");
        let error = convert(&path, &output, 85, MAX, &AtomicBool::new(true)).unwrap_err();
        assert_eq!(error.to_string(), STOPPED);
        assert!(!output.exists());
        fs::write(&output, b"keep me").unwrap();
        assert!(convert(&path, &output, 85, MAX, &AtomicBool::new(false)).is_err());
        assert_eq!(fs::read(&output).unwrap(), b"keep me");
        let unused = root.path().join("unused.jpg");
        assert!(convert(&path, &unused, 85, (0, 10), &AtomicBool::new(false)).is_err());
        assert!(!unused.exists());
    }
    #[test]
    fn cjk_paths_convert_and_the_source_is_released() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("魔女");
        fs::create_dir(&folder).unwrap();
        let source = folder.join("魔女 1.png");
        save_png(
            &source,
            80,
            40,
            &[200; 80 * 40 * 3],
            image::ExtendedColorType::Rgb8,
        );
        let output = folder.join("魔女 1.jpg");
        let outcome = convert(&source, &output, 85, (20, 20), &AtomicBool::new(false)).unwrap();
        assert_eq!((outcome.width, outcome.height), (20, 10));
        assert_eq!(decoded(&output).dimensions(), (20, 10));
        // Nothing holds the source open: it can be deleted at once, the output too.
        fs::remove_file(&source).unwrap();
        fs::remove_file(&output).unwrap();
    }

    /// What the former Pillow worker did with one request, as a script.
    const PILLOW: &str = r#"
import sys
from PIL import Image
source, output, quality, width, height = sys.argv[1:6]
with Image.open(source) as image:
    exif = image.info.get("exif")
    image = image.convert("RGB")
    image.thumbnail((int(width), int(height)))
    args = {"format": "JPEG", "quality": int(quality), "optimize": True}
    if exif:
        args["exif"] = exif
    image.save(output, **args)
"#;

    /// Smooth gradients with texture and a little noise, so sizes behave like a photo's.
    fn photo(width: u32, height: u32) -> RgbImage {
        RgbImage::from_fn(width, height, |x, y| {
            let (fx, fy) = (x as f64, y as f64);
            let noise = ((x.wrapping_mul(73_856_093) ^ y.wrapping_mul(19_349_663)) % 21) as f64;
            let channel = |phase: f64| {
                let v = 128.0
                    + 60.0 * (fx / 37.0 + phase).sin() * (fy / 23.0).cos()
                    + 30.0 * ((fx + fy) / 11.0 + phase).sin()
                    + noise
                    - 10.0;
                v.clamp(0.0, 255.0) as u8
            };
            Rgb([channel(0.0), channel(1.3), channel(2.6)])
        })
    }

    /// Fixtures for every source kind the converter handles, at 1200×800 so the parity run
    /// at 250×250 exercises Pillow's reduce step.
    fn parity_fixtures(folder: &Path) -> Vec<PathBuf> {
        let (w, h) = (1200u32, 800u32);
        let rgb = photo(w, h);
        let mut files = Vec::new();
        let mut add = |name: &str| {
            files.push(folder.join(name));
            folder.join(name)
        };
        save_png(
            &add("rgb.png"),
            w,
            h,
            rgb.as_raw(),
            image::ExtendedColorType::Rgb8,
        );
        // Alpha channels that are opaque everywhere convert to JPEG as with Pillow. Used
        // transparency becomes a WebP (`rgba_transparent.png`), which is not compared.
        let rgba: Vec<u8> = rgb.pixels().flat_map(|p| [p[0], p[1], p[2], 255]).collect();
        save_png(
            &add("rgba.png"),
            w,
            h,
            &rgba,
            image::ExtendedColorType::Rgba8,
        );
        let transparent: Vec<u8> = rgb
            .enumerate_pixels()
            .flat_map(|(x, _, p)| [p[0], p[1], p[2], (x % 256) as u8])
            .collect();
        save_png(
            &add("rgba_transparent.png"),
            w,
            h,
            &transparent,
            image::ExtendedColorType::Rgba8,
        );
        let la: Vec<u8> = rgb.pixels().flat_map(|p| [p[1], 255]).collect();
        save_png(&add("la.png"), w, h, &la, image::ExtendedColorType::La8);
        let rgb16: Vec<u8> = rgb
            .as_raw()
            .iter()
            .flat_map(|&v| (v as u16 * 257).to_be_bytes())
            .collect();
        let path = add("rgb16.png");
        let mut encoder = png::Encoder::new(File::create(&path).unwrap(), w, h);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Sixteen);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&rgb16).unwrap();
        writer.finish().unwrap();
        let grey16: Vec<u8> = rgb
            .pixels()
            .flat_map(|p| (p[1] as u16 * 257).to_be_bytes())
            .collect();
        let path = add("gray16.png");
        let mut encoder = png::Encoder::new(File::create(&path).unwrap(), w, h);
        encoder.set_color(png::ColorType::Grayscale);
        encoder.set_depth(png::BitDepth::Sixteen);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&grey16).unwrap();
        writer.finish().unwrap();
        // A palette of 64 colours with a tRNS chunk whose entries are all opaque, and an
        // eXIf chunk.
        let path = add("palette_trns_exif.png");
        let mut encoder = png::Encoder::new(File::create(&path).unwrap(), w, h);
        encoder.set_color(png::ColorType::Indexed);
        encoder.set_palette(
            (0..64u8)
                .flat_map(|i| [i * 4, 255 - i * 4, (i as u16 * 37 % 255) as u8])
                .collect::<Vec<_>>(),
        );
        encoder.set_trns(vec![255u8; 64]);
        let mut writer = encoder.write_header().unwrap();
        writer
            .write_chunk(png::chunk::ChunkType(*b"eXIf"), &exif_orientation(8))
            .unwrap();
        let indices: Vec<u8> = rgb.pixels().map(|p| p[0] / 4).collect();
        writer.write_image_data(&indices).unwrap();
        writer.finish().unwrap();
        let size = (w as u16, h as u16);
        let path = add("orientation6.jpg");
        save_jpeg(
            &path,
            size,
            rgb.as_raw(),
            jpeg_encoder::ColorType::Rgb,
            |e| {
                e.add_exif_metadata(&exif_orientation(6)).unwrap();
                e.set_sampling_factor(jpeg_encoder::SamplingFactor::F_2_2);
            },
        );
        let path = add("progressive.jpg");
        save_jpeg(
            &path,
            size,
            rgb.as_raw(),
            jpeg_encoder::ColorType::Rgb,
            |e| e.set_progressive(true),
        );
        let grey: Vec<u8> = rgb.pixels().map(|p| p[2]).collect();
        let path = add("grey.jpg");
        save_jpeg(&path, size, &grey, jpeg_encoder::ColorType::Luma, |_| {});
        let cmyk: Vec<u8> = rgb
            .pixels()
            .flat_map(|p| [255 - p[0], 255 - p[1], 255 - p[2], p[0] / 4])
            .collect();
        let path = add("cmyk.jpg");
        save_jpeg(&path, size, &cmyk, jpeg_encoder::ColorType::Cmyk, |_| {});
        // Layouts that jpeg-decoder reads (`jpeg::choose`), and YCCK and RGB, which zune
        // reads since the fix of its output colour space. `separate` is one scan per
        // component (jpeg-encoder's own Huffman optimization).
        use jpeg_encoder::{ColorType, SamplingFactor as F};
        let image = blocks(w, h);
        for (name, data, color, factor, separate) in [
            (
                "interleaved_420.jpg",
                image.as_raw(),
                ColorType::Rgb,
                F::F_2_2,
                false,
            ),
            (
                "separate_420.jpg",
                image.as_raw(),
                ColorType::Rgb,
                F::F_2_2,
                true,
            ),
            (
                "separate_422.jpg",
                image.as_raw(),
                ColorType::Rgb,
                F::F_2_1,
                true,
            ),
            (
                "separate_444.jpg",
                image.as_raw(),
                ColorType::Rgb,
                F::F_1_1,
                true,
            ),
            (
                "separate_440.jpg",
                image.as_raw(),
                ColorType::Rgb,
                F::F_1_2,
                true,
            ),
            (
                "separate_cmyk_k22.jpg",
                &cmyk,
                ColorType::Cmyk,
                F::F_2_2,
                true,
            ),
            ("cmyk_k22.jpg", &cmyk, ColorType::Cmyk, F::F_2_2, false),
            (
                "separate_ycck.jpg",
                &cmyk,
                ColorType::CmykAsYcck,
                F::F_2_2,
                true,
            ),
            ("ycck.jpg", &cmyk, ColorType::CmykAsYcck, F::F_2_2, false),
        ] {
            let bytes = jpeg_bytes(data, size, color, factor, separate, |_| {});
            fs::write(add(name), bytes).unwrap();
        }
        let bytes = jpeg_bytes(image.as_raw(), size, ColorType::Rgb, F::F_2_2, true, |e| {
            e.add_exif_metadata(&exif_orientation(6)).unwrap();
            e.set_restart_interval(4);
        });
        fs::write(add("separate_420_orientation6_restart.jpg"), bytes).unwrap();
        for (name, separate) in [("rgb_adobe.jpg", false), ("separate_rgb_adobe.jpg", true)] {
            let mut bytes = jpeg_bytes(
                rgb.as_raw(),
                size,
                ColorType::Ycbcr,
                F::F_1_1,
                separate,
                |e| {
                    e.add_app_segment(14, b"Adobe\0\x64\0\0\0\0\0".to_vec())
                        .unwrap();
                },
            );
            bytes[3] = 0xEF; // No JFIF, so Adobe's transform 0 means RGB.
            fs::write(add(name), bytes).unwrap();
        }
        image::codecs::bmp::BmpEncoder::new(&mut File::create(add("rgb24.bmp")).unwrap())
            .write_image(rgb.as_raw(), w, h, image::ExtendedColorType::Rgb8)
            .unwrap();
        image::codecs::bmp::BmpEncoder::new(&mut File::create(add("rgb32.bmp")).unwrap())
            .write_image(&rgba, w, h, image::ExtendedColorType::Rgba8)
            .unwrap();
        let first = RgbaImage::from_fn(w, h, |x, y| {
            let p = rgb.get_pixel(x, y);
            Rgba([p[0] & 0xE0, p[1] & 0xE0, p[2] & 0xC0, 255])
        });
        // One frame: an animated GIF is refused on purpose (ANIMATED_GIF), unlike Pillow.
        let mut encoder =
            image::codecs::gif::GifEncoder::new(File::create(add("palette.gif")).unwrap());
        encoder.encode_frames([image::Frame::new(first)]).unwrap();
        drop(encoder);
        files
    }

    fn psnr(a: &RgbImage, b: &RgbImage) -> f64 {
        let squares: f64 = a
            .as_raw()
            .iter()
            .zip(b.as_raw())
            .map(|(&x, &y)| (x as f64 - y as f64).powi(2))
            .sum();
        let mse = squares / a.as_raw().len() as f64;
        if mse == 0.0 {
            f64::INFINITY
        } else {
            10.0 * (255.0 * 255.0 / mse).log10()
        }
    }

    /// Opt-in: converts generated fixtures of every kind (and the files of the folder in
    /// `BATCH_MOVER_PARITY_SAMPLES`, if set) with this converter and with the former Pillow
    /// worker's steps, then compares: both succeed or both fail, identical dimensions and
    /// EXIF, file sizes within ±10 % and a PSNR of at least 30 dB between the two outputs.
    /// 16-bit grey PNG is the documented difference (Pillow clips it to near white): only
    /// its dimensions and EXIF are compared. Needs `python` with Pillow; skips without.
    /// `cargo test --lib -- --ignored parity_with_pillow --nocapture`
    #[test]
    #[ignore]
    fn parity_with_pillow() {
        let python = std::env::var("BATCH_MOVER_PYTHON").unwrap_or_else(|_| "python".into());
        let available = std::process::Command::new(&python)
            .args(["-I", "-c", "import PIL"])
            .status()
            .is_ok_and(|s| s.success());
        if !available {
            eprintln!("parity_with_pillow skipped: {python} with Pillow is not available");
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let mut sources = parity_fixtures(root.path());
        let mut max = vec![(250, 250); sources.len()];
        if let Some(folder) = std::env::var_os("BATCH_MOVER_PARITY_SAMPLES") {
            let mut samples: Vec<PathBuf> = fs::read_dir(folder)
                .unwrap()
                .map(|e| e.unwrap().path())
                .filter(|p| crate::model::media_kind(p) == Some(crate::model::Kind::Image))
                .collect();
            samples.sort();
            max.extend(samples.iter().map(|_| (2000, 2000)));
            sources.extend(samples);
        }
        let (mut total_rust, mut total_pillow) = (0u64, 0u64);
        for (index, (source, max)) in sources.iter().zip(max).enumerate() {
            let name = source.file_name().unwrap().to_string_lossy().into_owned();
            let ours = root.path().join(format!("{index}.rust.jpg"));
            let theirs = root.path().join(format!("{index}.pillow.jpg"));
            let rust = convert(source, &ours, 85, max, &AtomicBool::new(false));
            let pillow = std::process::Command::new(&python)
                .args(["-I", "-c", PILLOW])
                .arg(source)
                .arg(&theirs)
                .args(["85", &max.0.to_string(), &max.1.to_string()])
                .output()
                .unwrap();
            match (&rust, pillow.status.success()) {
                (Err(error), false) => {
                    eprintln!("{name}: both fail ({error:#})");
                    continue;
                }
                (Ok(_), true) => {}
                _ => panic!(
                    "{name}: Rust {:?}, Pillow {}",
                    rust.as_ref().map(|_| "ok").map_err(|e| e.to_string()),
                    String::from_utf8_lossy(&pillow.stderr)
                ),
            }
            // Pillow's worker dropped the alpha; this converter keeps used transparency in a
            // lossless WebP, so there is no Pillow output to compare it with.
            if let Ok(outcome) = &rust
                && outcome.output_format == OutputFormat::Webp
            {
                eprintln!(
                    "{name}: transparency kept as WebP ({} B), not compared",
                    outcome.bytes
                );
                continue;
            }
            let (a, b) = (decoded(&ours), decoded(&theirs));
            assert_eq!(a.dimensions(), b.dimensions(), "{name}");
            assert_eq!(jpeg_exif(&ours), jpeg_exif(&theirs), "{name}");
            // The encoder is compared, also where the source JPEG was kept instead of it.
            let outcome = rust.as_ref().unwrap();
            if outcome.kept_original {
                eprintln!("{name}: source kept ({} B), encode compared", outcome.bytes);
            }
            let (x, y) = (outcome.encoded_bytes, fs::metadata(&theirs).unwrap().len());
            let ratio = x as f64 / y as f64 - 1.0;
            let quality = psnr(&a, &b);
            eprintln!(
                "{name}: {}x{} rust {x} B, pillow {y} B ({:+.2} %), PSNR {quality:.1} dB",
                a.width(),
                a.height(),
                ratio * 100.0
            );
            if name == "gray16.png" {
                continue;
            }
            total_rust += x;
            total_pillow += y;
            assert!(ratio.abs() <= 0.10, "{name}: size {:+.2} %", ratio * 100.0);
            assert!(quality >= 30.0, "{name}: PSNR {quality:.1} dB");
        }
        eprintln!(
            "total without gray16.png: rust {total_rust} B, pillow {total_pillow} B ({:+.2} %)",
            (total_rust as f64 / total_pillow as f64 - 1.0) * 100.0
        );
    }
}
