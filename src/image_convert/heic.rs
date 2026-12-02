//! HEIC/HEIF decoding through heifer (pure Rust), behind the experimental `heic` build
//! feature. Research, limits and measurements are in `docs/heic.md`.
//!
//! The primary image is decoded with its `clap`, `irot` and `imir` transforms applied, as the
//! HEIF standard requires, converted to sRGB from its ICC profile or `nclx` colour (the JPEG
//! carries no profile), and reduced to 8 bits. Because the pixels are then upright, the copied
//! EXIF block gets Orientation 1, so no viewer rotates them a second time. An alpha plane goes
//! through the converter's alpha rules like every other source's: when its transparency is used
//! the output is a lossless WebP, otherwise it is dropped. Image sequences (`.heics`, animations, bursts stored as a track) are
//! refused with [`SEQUENCE`]; only the still primary image of a file is converted.
use super::{Decoded, Decoder, Header, MAX_PIXELS, Pixels, check_size};
use anyhow::{Result, anyhow, bail};
use std::io::{Read, Seek};

/// The error for a HEIF file that holds an image sequence: a JPEG would keep one frame.
pub const SEQUENCE: &str = "This HEIF file holds an image sequence (an animation or a burst): converting it to JPEG would keep only one picture, so it is not converted";

/// Grid tiles are decoded on the worker's own thread: images already convert side by side,
/// one thread each, so heifer's own tile threads would only oversubscribe the CPU (and run at
/// normal priority, not the worker's below-normal one). See docs/heic.md for the timings.
const THREADS: usize = 1;

/// Brands whose files are HEIF by the major brand alone: HEVC still images (`heic`, `heix`,
/// and their `heim`/`heis` variants), generic HEIF (`mif1`, `mif2`), and image sequences
/// (`msf1`, `hevc`, `hevx`), which `decode` then refuses with a clear message.
const MAJOR_BRANDS: [&[u8; 4]; 9] = [
    b"heic", b"heix", b"heim", b"heis", b"mif1", b"mif2", b"msf1", b"hevc", b"hevx",
];

/// True when `data` starts with an ISOBMFF `ftyp` box that names HEIF: by its major brand, or
/// by a compatible `heic`/`heix` brand under another major brand (but never an AVIF one, which
/// stays unidentified as before). Only the bytes present are read, so a short prefix works.
pub fn is_heif(data: &[u8]) -> bool {
    if data.len() < 12 || &data[4..8] != b"ftyp" {
        return false;
    }
    let major = &data[8..12];
    if MAJOR_BRANDS.iter().any(|brand| major == *brand) {
        return true;
    }
    if major == b"avif" || major == b"avis" {
        return false;
    }
    let size = u32::from_be_bytes([data[0], data[1], data[2], data[3]]) as usize;
    data.get(16..size.min(data.len()))
        .unwrap_or_default()
        .as_chunks::<4>()
        .0
        .iter()
        .any(|brand| brand == b"heic" || brand == b"heix")
}

fn options() -> heifer::Options {
    heifer::Options::new()
        .with_max_threads(THREADS)
        .with_max_pixels(MAX_PIXELS)
        // A colour space heifer cannot convert to sRGB (PQ/HLG HDR, a non-RGB ICC profile)
        // is decoded as coded instead of failing, like the other sources that ignore ICC.
        .with_fallback_to_coded_color(true)
}

/// Decode the primary image of a HEIF file into RGBX, with its EXIF block.
pub fn decode(data: &[u8]) -> Result<Decoded> {
    let info = heifer::read_info(data).map_err(error)?;
    if info.has_sequence || !info.has_primary_image {
        bail!(SEQUENCE);
    }
    check_size(info.width, info.height)?;
    let image = heifer::decode_srgb_rgba8(data, &options()).map_err(error)?;
    // The container is parsed once more for the metadata; no picture is decoded for it.
    let exif = heifer::read_metadata(data)
        .map_err(error)?
        .exif
        .map(upright);
    let container = match info.kind {
        heifer::FileKind::Heic => "Heic",
        _ => "Heif",
    };
    Ok(Decoded {
        pixels: Pixels {
            width: image.width,
            height: image.height,
            data: image.data,
        },
        exif,
        format: format!(
            "{container}/{} {}-bit",
            String::from_utf8_lossy(&info.item_type.0),
            info.bit_depth
        ),
        decoder: Decoder::Heifer,
        // heifer fills the fourth byte from the alpha plane, or with 255 without one.
        alpha: image.has_alpha,
    })
}

/// `probe` for a HEIF file: the container headers and the small grid descriptors only, never
/// the coded pictures.
pub fn probe(reader: impl Read + Seek) -> Result<Header> {
    let info = heifer::read_info_reader(reader).map_err(|error| match error {
        heifer::ReadError::Heif(error) => self::error(error),
        other => anyhow!("broken data stream when reading image file ({other})"),
    })?;
    Ok(Header {
        width: info.width,
        height: info.height,
        // The RGBA canvas at 8 bits, plus room for the decoded YCbCr picture (16-bit samples)
        // of an image that is not a grid. Grids decode tile by tile into the canvas; a 12 MP
        // iPhone grid peaked at 89 MiB against an estimate of 157 MiB (docs/heic.md).
        bytes_per_pixel: 8,
    })
}

/// Pillow-style messages, as for the other formats, with heifer's detail.
fn error(error: heifer::Error) -> anyhow::Error {
    let detail = error.to_string();
    match error {
        heifer::Error::Unsupported(_) => anyhow!("unsupported image file (HEIF: {detail})"),
        _ if detail.contains("unexpected end") => {
            anyhow!("image file is truncated (HEIF: {detail})")
        }
        _ => anyhow!("broken data stream when reading image file (HEIF: {detail})"),
    }
}

/// A copy of a TIFF-structured EXIF block whose Orientation tag (0x0112 in IFD0), if present,
/// says 1 (upright): heifer has already applied the file's rotation and mirror. Everything else
/// is kept byte for byte; a block that cannot be walked is kept as it is.
fn upright(mut exif: Vec<u8>) -> Vec<u8> {
    if let Some(at) = orientation_at(&exif) {
        let one = if exif[0] == b'M' { [0, 1] } else { [1, 0] };
        exif[at..at + 2].copy_from_slice(&one);
    }
    exif
}

/// Offset of the Orientation value in IFD0 of a TIFF block (type SHORT, count 1).
fn orientation_at(tiff: &[u8]) -> Option<usize> {
    let big = match tiff.get(..4)? {
        b"MM\0*" => true,
        b"II*\0" => false,
        _ => return None,
    };
    let u16_at = |at: usize| {
        let b: [u8; 2] = tiff.get(at..at + 2)?.try_into().ok()?;
        Some(if big {
            u16::from_be_bytes(b)
        } else {
            u16::from_le_bytes(b)
        })
    };
    let b: [u8; 4] = tiff.get(4..8)?.try_into().ok()?;
    let ifd = if big {
        u32::from_be_bytes(b)
    } else {
        u32::from_le_bytes(b)
    } as usize;
    let count = usize::from(u16_at(ifd)?);
    (0..count).find_map(|i| {
        let entry = ifd + 2 + i * 12;
        (u16_at(entry)? == 0x0112
            && u16_at(entry + 2)? == 3
            && tiff.get(entry + 8..entry + 10).is_some())
        .then_some(entry + 8)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heif_is_identified_by_its_ftyp_brands() {
        let ftyp = |major: &[u8; 4], compatible: &[&[u8; 4]]| {
            let size = 16 + 4 * compatible.len() as u32;
            let mut bytes = [&size.to_be_bytes()[..], b"ftyp", major, &[0; 4]].concat();
            compatible.iter().for_each(|b| bytes.extend_from_slice(*b));
            bytes
        };
        for major in [b"heic", b"heix", b"mif1", b"msf1", b"hevc"] {
            assert!(is_heif(&ftyp(major, &[])), "{major:?}");
        }
        assert!(is_heif(&ftyp(b"MiHE", &[b"MiHB", b"heic"])));
        assert!(!is_heif(&ftyp(b"avif", &[b"mif1", b"heic"])));
        assert!(!is_heif(&ftyp(b"isom", &[b"iso2", b"mp41"])), "an MP4");
        assert!(!is_heif(&ftyp(b"qt  ", &[])), "a MOV");
        assert!(!is_heif(b"\0\0\0\x18ftyp"), "too short");
        assert!(!is_heif(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"));
    }

    fn tiff(big: bool, orientation: u16) -> Vec<u8> {
        let u16b = |v: u16| {
            if big {
                v.to_be_bytes()
            } else {
                v.to_le_bytes()
            }
        };
        let u32b = |v: u32| {
            if big {
                v.to_be_bytes()
            } else {
                v.to_le_bytes()
            }
        };
        let mut t = if big {
            b"MM\0*".to_vec()
        } else {
            b"II*\0".to_vec()
        };
        t.extend(u32b(8));
        t.extend(u16b(2)); // Two entries: Make, then Orientation.
        t.extend([u16b(0x010F), u16b(2)].concat());
        t.extend(u32b(4));
        t.extend(b"Abc\0");
        t.extend([u16b(0x0112), u16b(3)].concat());
        t.extend(u32b(1));
        t.extend([u16b(orientation), [0, 0]].concat());
        t.extend(u32b(0));
        t
    }

    #[test]
    fn exif_orientation_becomes_upright_and_nothing_else_changes() {
        for big in [false, true] {
            let upright_block = upright(tiff(big, 6));
            assert_eq!(upright_block, tiff(big, 1));
            assert_eq!(orientation_at(&upright_block), Some(30));
        }
        let no_tiff = b"not a TIFF block".to_vec();
        assert_eq!(upright(no_tiff.clone()), no_tiff);
        let cut = tiff(false, 8)[..20].to_vec();
        assert_eq!(upright(cut.clone()), cut, "a cut block is kept as it is");
    }

    // End to end, with HEIC files written by heifer's own encoder (a dev-dependency).
    use crate::image_convert::{Outcome, OutputFormat, convert, probe};
    use image::{ImageDecoder, RgbImage};
    use std::{fs, path::Path, sync::atomic::AtomicBool};

    /// A smooth photo-like RGBA picture: every position has its own colour, so a misplaced
    /// grid tile, a rotation or a mirror shows up in the comparison.
    fn pattern(width: u32, height: u32) -> Vec<u8> {
        (0..height)
            .flat_map(|y| {
                (0..width).flat_map(move |x| {
                    [
                        (x * 255 / width) as u8,
                        (y * 255 / height) as u8,
                        ((x + y) * 255 / (width + height)) as u8,
                        255,
                    ]
                })
            })
            .collect()
    }

    fn rgb(width: u32, height: u32, rgbx: &[u8]) -> RgbImage {
        let rgb = rgbx
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[1], p[2]]);
        RgbImage::from_raw(width, height, rgb.collect()).unwrap()
    }

    fn psnr(a: &RgbImage, b: &RgbImage) -> f64 {
        assert_eq!(a.dimensions(), b.dimensions());
        let squares: f64 = a
            .as_raw()
            .iter()
            .zip(b.as_raw())
            .map(|(&x, &y)| (f64::from(x) - f64::from(y)).powi(2))
            .sum();
        let mse = squares / a.as_raw().len() as f64;
        10.0 * (255.0 * 255.0 / mse.max(1e-9)).log10()
    }

    fn encode(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
        let options = heifer::EncodeOptions::new().with_quality(90);
        heifer::encode_rgba8(width, height, rgba, &options).unwrap()
    }

    /// Writes `heic` as `name` in a new folder and converts it to JPEG at quality 90.
    fn run(
        heic: &[u8],
        name: &str,
        max: (u32, u32),
    ) -> (Result<Outcome>, tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join(name);
        fs::write(&input, heic).unwrap();
        let output = dir.path().join("out.jpg");
        let outcome = convert(&input, &output, 90, max, &AtomicBool::new(false));
        (outcome, dir, output)
    }

    fn jpeg(path: &Path) -> (RgbImage, Option<Vec<u8>>) {
        let bytes = fs::read(path).unwrap();
        let mut decoder =
            image::codecs::jpeg::JpegDecoder::new(std::io::Cursor::new(&bytes)).unwrap();
        let exif = decoder.exif_metadata().unwrap();
        let pixels = image::load_from_memory(&bytes).unwrap().into_rgb8();
        (pixels, exif)
    }

    #[test]
    fn a_heic_round_trips_to_jpeg() {
        let (width, height) = (300, 200);
        let rgba = pattern(width, height);
        let (outcome, _dir, output) =
            run(&encode(width, height, &rgba), "photo.heic", (2000, 2000));
        let outcome = outcome.unwrap();
        assert_eq!(outcome.decoder, Decoder::Heifer);
        assert_eq!(outcome.format, "Heic/hvc1 8-bit");
        assert_eq!(
            (outcome.output_format, outcome.alpha, outcome.extension),
            (OutputFormat::Jpeg, false, "jpg")
        );
        assert_eq!((outcome.width, outcome.height), (width, height));
        assert!(!outcome.kept_original);
        let (pixels, exif) = jpeg(&output);
        assert_eq!(exif, None);
        let quality = psnr(&pixels, &rgb(width, height, &rgba));
        assert!(quality > 38.0, "PSNR {quality:.1} dB");
    }

    #[test]
    fn a_heic_with_used_transparency_keeps_it_as_lossless_webp() {
        let (width, height) = (300, 200);
        let mut rgba = pattern(width, height);
        // The top half transparent: the alpha plane decodes into the shared RGBA buffer, so
        // the converter's alpha rules apply as for PNG and WebP.
        let half = (width * height / 2) as usize;
        rgba.as_chunks_mut::<4>().0[..half]
            .iter_mut()
            .for_each(|p| p[3] = 0);
        let (outcome, _dir, output) =
            run(&encode(width, height, &rgba), "photo.heic", (2000, 2000));
        let outcome = outcome.unwrap();
        assert_eq!(outcome.decoder, Decoder::Heifer);
        assert_eq!(
            (outcome.output_format, outcome.alpha, outcome.extension),
            (OutputFormat::Webp, true, "webp")
        );
        assert!(!outcome.kept_original);
        let webp = image::load_from_memory(&fs::read(&output).unwrap())
            .unwrap()
            .into_rgba8();
        assert_eq!(webp.dimensions(), (width, height));
        let alpha: Vec<u8> = webp.pixels().map(|p| p[3]).collect();
        // The alpha plane is HEVC-coded too, so allow a little loss away from the edge.
        let row = width as usize;
        assert!(alpha[..half - 4 * row].iter().all(|&a| a < 8));
        assert!(alpha[half + 4 * row..].iter().all(|&a| a > 247));
        let bottom = |data: &[u8]| rgb(width, height / 2, &data[half * 4..]);
        let quality = psnr(&bottom(webp.as_raw()), &bottom(&rgba));
        assert!(quality > 38.0, "PSNR {quality:.1} dB");
    }

    #[test]
    fn a_grid_heic_converts_and_resizes_like_other_images() {
        // Above 512 px heifer writes a grid of 512×512 tiles, as iPhones do (3×2 here).
        let (width, height) = (1100, 700);
        let rgba = pattern(width, height);
        let heic = encode(width, height, &rgba);
        let (outcome, dir, output) = run(&heic, "grid.heic", (2000, 2000));
        let outcome = outcome.unwrap();
        assert_eq!(outcome.format, "Heic/grid 8-bit");
        let quality = psnr(&jpeg(&output).0, &rgb(width, height, &rgba));
        assert!(quality > 38.0, "PSNR {quality:.1} dB");
        // The header gives the size without decoding, for the memory estimate.
        let header = probe(&dir.path().join("grid.heic")).unwrap();
        assert_eq!((header.width, header.height), (width, height));
        assert_eq!(header.bytes_per_pixel, 8);

        let (outcome, _dir, output) = run(&heic, "grid.heic", (500, 500));
        let outcome = outcome.unwrap();
        assert_eq!(
            (outcome.source_width, outcome.source_height),
            (width, height)
        );
        assert_eq!((outcome.width, outcome.height), (500, 318));
        assert_eq!(jpeg(&output).0.dimensions(), (500, 318));
    }

    #[test]
    fn content_decides_and_ten_bit_is_reduced_to_eight() {
        let (width, height) = (160, 120);
        let rgba = pattern(width, height);
        // Main 10: the samples scaled to 10 bits.
        let image = heifer::Image {
            width,
            height,
            bit_depth: 10,
            has_alpha: false,
            data: rgba
                .iter()
                .map(|&v| (u32::from(v) * 1023 / 255) as u16)
                .collect(),
        };
        let options = heifer::EncodeOptions::new().with_quality(90);
        let heic = heifer::encode(&image, &options).unwrap();
        // Named .jpg: the content decides, as for every other format.
        let (outcome, _dir, output) = run(&heic, "really-a-heic.jpg", (2000, 2000));
        let outcome = outcome.unwrap();
        assert_eq!(outcome.format, "Heic/hvc1 10-bit");
        let quality = psnr(&jpeg(&output).0, &rgb(width, height, &rgba));
        assert!(quality > 38.0, "PSNR {quality:.1} dB");
    }

    /// The `Orientation` value of the EXIF block inside a HEIF file, changed in place.
    fn set_orientation(file: &mut [u8], tiff: &[u8], orientation: u8) {
        let at = file
            .windows(tiff.len())
            .position(|w| w == tiff)
            .expect("the EXIF block is stored as it was given");
        let value = at + orientation_at(tiff).unwrap();
        file[value..value + 2].copy_from_slice(&[0, orientation]);
    }

    #[test]
    fn exif_is_copied_with_orientation_one_because_the_pixels_are_upright() {
        let (width, height) = (64, 48);
        let rgba = pattern(width, height);
        let image = heifer::Image {
            width,
            height,
            bit_depth: 8,
            has_alpha: false,
            data: rgba.iter().map(|&v| u16::from(v)).collect(),
        };
        let exif = tiff(true, 1);
        let metadata = heifer::Metadata::new().with_exif(exif.clone());
        let options = heifer::EncodeOptions::new().with_quality(90);
        let mut heic = heifer::encode_with_metadata(&image, &metadata, &options).unwrap();
        // heifer's encoder writes Orientation 1; an iPhone writes the rotation it stored in
        // `irot` (6 for a portrait photo) and the converter must not copy that.
        set_orientation(&mut heic, &exif, 6);
        let stored = heifer::read_metadata(&heic).unwrap().exif.unwrap();
        assert_eq!(stored, tiff(true, 6));

        let (outcome, _dir, output) = run(&heic, "exif.heic", (2000, 2000));
        let outcome = outcome.unwrap();
        assert_eq!(outcome.exif_bytes, exif.len());
        assert_eq!(jpeg(&output).1, Some(tiff(true, 1)));
    }

    /// `bytes` (a file of heifer's encoder: `ftyp`, `meta`, `mdat`) with `property` added to the
    /// primary item as an essential property: appended to `ipco`, associated in `ipma`, and the
    /// `iloc` offsets moved by the bytes that `meta` grows. Enough for `irot` and `imir`, which
    /// the encoder does not write.
    fn with_property(bytes: &[u8], property: &[u8]) -> Vec<u8> {
        let be32 = |b: &[u8], at: usize| u32::from_be_bytes(b[at..at + 4].try_into().unwrap());
        let be16 = |b: &[u8], at: usize| u16::from_be_bytes(b[at..at + 2].try_into().unwrap());
        // Child boxes of the box at `at` whose children start `skip` bytes after its start.
        let children = |b: &[u8], at: usize, skip: usize| {
            let (mut pos, end, mut found) = (at + skip, at + be32(b, at) as usize, Vec::new());
            while pos < end {
                found.push((pos, <[u8; 4]>::try_from(&b[pos + 4..pos + 8]).unwrap()));
                pos += be32(b, pos) as usize;
            }
            found
        };
        let find = |list: &[(usize, [u8; 4])], name: &[u8; 4]| {
            list.iter().find(|(_, n)| n == name).unwrap().0
        };
        let meta = be32(bytes, 0) as usize;
        assert_eq!(&bytes[meta + 4..meta + 8], b"meta");
        let in_meta = children(bytes, meta, 12);
        let (pitm, iloc, iprp) = (
            find(&in_meta, b"pitm"),
            find(&in_meta, b"iloc"),
            find(&in_meta, b"iprp"),
        );
        let primary = be16(bytes, pitm + 12);
        let in_iprp = children(bytes, iprp, 8);
        let (ipco, ipma) = (find(&in_iprp, b"ipco"), find(&in_iprp, b"ipma"));
        let index = children(bytes, ipco, 8).len() + 1;
        assert!(
            index < 128 && bytes[ipma + 11] & 1 == 0,
            "1-byte associations"
        );
        assert_eq!(bytes[ipma + 8], 0, "ipma version 0: 16-bit item IDs");
        let grow = property.len() + 1;

        let mut out = bytes.to_vec();
        // The association, after the primary item's others (ipma comes after ipco).
        let mut entry = ipma + 16;
        for _ in 0..be32(bytes, ipma + 12) {
            let count = usize::from(bytes[entry + 2]);
            if be16(bytes, entry) == primary {
                out[entry + 2] += 1;
                out.insert(entry + 3 + count, 0x80 | index as u8);
                break;
            }
            entry += 3 + count;
        }
        let ipco_end = ipco + be32(bytes, ipco) as usize;
        out.splice(ipco_end..ipco_end, property.iter().copied());
        for (at, added) in [
            (meta, grow),
            (iprp, grow),
            (ipco, property.len()),
            (ipma + property.len(), 1),
        ] {
            let size = be32(&out, at) + added as u32;
            out[at..at + 4].copy_from_slice(&size.to_be_bytes());
        }
        // iloc version 0, 4-byte offsets and lengths, no base offset, one extent per item.
        assert_eq!(
            (bytes[iloc + 8], bytes[iloc + 12], bytes[iloc + 13]),
            (0, 0x44, 0)
        );
        let mut item = iloc + 16;
        for _ in 0..be16(bytes, iloc + 14) {
            assert_eq!(be16(bytes, item + 4), 1, "one extent");
            let offset = be32(&out, item + 6) + grow as u32;
            out[item + 6..item + 10].copy_from_slice(&offset.to_be_bytes());
            item += 14;
        }
        out
    }

    #[test]
    fn rotation_and_mirror_properties_are_applied_like_the_standard_says() {
        // Four flat quadrants, losslessly coded: red, green / blue, white.
        let (width, height) = (64, 32);
        let colour = |x: u32, y: u32| match (x < width / 2, y < height / 2) {
            (true, true) => [255, 0, 0],
            (false, true) => [0, 255, 0],
            (true, false) => [0, 0, 255],
            (false, false) => [255, 255, 255],
        };
        let rgba: Vec<u8> = (0..height)
            .flat_map(|y| {
                (0..width).flat_map(move |x| {
                    let [r, g, b] = colour(x, y);
                    [r, g, b, 255]
                })
            })
            .collect();
        let options = heifer::EncodeOptions::new();
        let heic = heifer::encode_rgba8_with_format(
            width,
            height,
            &rgba,
            heifer::EncodeFormat::Lossless,
            &options,
        )
        .unwrap();
        let corners = |heic: &[u8]| {
            let decoded = decode(heic).unwrap();
            let (w, h) = (decoded.pixels.width, decoded.pixels.height);
            let at = |x: u32, y: u32| {
                let i = ((y * w + x) * 4) as usize;
                <[u8; 3]>::try_from(&decoded.pixels.data[i..i + 3]).unwrap()
            };
            (
                (w, h),
                [at(0, 0), at(w - 1, 0), at(0, h - 1), at(w - 1, h - 1)],
            )
        };
        let (red, green, blue, white) = ([255, 0, 0], [0, 255, 0], [0, 0, 255], [255; 3]);
        assert_eq!(corners(&heic), ((64, 32), [red, green, blue, white]));
        // irot 1: 90° anti-clockwise, so the right edge becomes the top.
        let rotated = with_property(&heic, b"\0\0\0\x09irot\x01");
        assert_eq!(corners(&rotated), ((32, 64), [green, white, red, blue]));
        // imir 0 flips top and bottom, 1 left and right, as libheif reads them
        // (`heif_transform_mirror_direction_vertical` = 0, "flip image vertically").
        let mirrored = with_property(&heic, b"\0\0\0\x09imir\x00");
        assert_eq!(corners(&mirrored), ((64, 32), [blue, white, red, green]));
        let mirrored = with_property(&heic, b"\0\0\0\x09imir\x01");
        assert_eq!(corners(&mirrored), ((64, 32), [green, red, white, blue]));
        // The probe reports the displayed size, after the rotation.
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("r.heic"), &rotated).unwrap();
        let header = probe(&dir.path().join("r.heic")).unwrap();
        assert_eq!((header.width, header.height), (32, 64));
    }

    #[test]
    fn sequences_and_damaged_files_fail_with_a_clear_message() {
        let frame = |rgba: [u16; 4]| heifer::Image::filled(64, 48, 8, rgba);
        let options = heifer::EncodeOptions::new();
        let frames = [frame([255, 0, 0, 255]), frame([0, 0, 255, 255])];
        let sequence = heifer::encode_sequence(&frames, &[0.5, 0.5], &options).unwrap();
        let (outcome, _dir, output) = run(&sequence, "burst.heic", (2000, 2000));
        assert_eq!(outcome.unwrap_err().to_string(), SEQUENCE);
        assert!(!output.exists());

        let heic = encode(300, 200, &pattern(300, 200));
        let (outcome, _dir, output) = run(&heic[..heic.len() / 2], "cut.heic", (2000, 2000));
        let message = outcome.unwrap_err().to_string();
        assert!(
            message.starts_with("image file is truncated (HEIF:")
                || message.starts_with("broken data stream when reading image file (HEIF:"),
            "{message}"
        );
        assert!(!output.exists());
    }

    /// Converts every file of the folder in `BATCH_MOVER_HEIC_SAMPLES` at 2000×2000 and prints
    /// what happened, for checking real photos (docs/heic.md). Best in a release build:
    /// `cargo test --release --features heic --lib -- --ignored heic_samples --nocapture`.
    #[test]
    #[ignore = "needs BATCH_MOVER_HEIC_SAMPLES"]
    fn heic_samples() {
        let folder = std::env::var_os("BATCH_MOVER_HEIC_SAMPLES").expect("a sample folder");
        let out = tempfile::tempdir().unwrap();
        let mut entries: Vec<_> = fs::read_dir(folder).unwrap().flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let name = entry.file_name().to_string_lossy().into_owned();
            let output = out.path().join(format!("{name}.jpg"));
            let header = probe(&entry.path()).map(|h| (h.width, h.height));
            let bytes = fs::read(entry.path()).unwrap();
            if let Ok(metadata) = heifer::read_metadata(&bytes) {
                let fields = metadata.exif_fields();
                println!(
                    "{name}: camera {:?} {:?}, orientation {:?}, EXIF {} B, ICC {} B",
                    fields.and_then(|e| e.make()),
                    fields.and_then(|e| e.model()),
                    fields.and_then(|e| e.orientation()),
                    metadata.exif.as_ref().map_or(0, Vec::len),
                    metadata.icc_profile.as_ref().map_or(0, Vec::len)
                );
            }
            match convert(
                &entry.path(),
                &output,
                85,
                (2000, 2000),
                &AtomicBool::new(false),
            ) {
                Ok(o) => println!(
                    "{name}: {} {}×{} -> {}×{} exif {} B, decode {} ms, resize {} ms, encode {} ms, probe {header:?}",
                    o.format,
                    o.source_width,
                    o.source_height,
                    o.width,
                    o.height,
                    o.exif_bytes,
                    o.decode_ms,
                    o.resize_ms,
                    o.encode_ms
                ),
                Err(error) => println!("{name}: FAILED {error:#}, probe {header:?}"),
            }
        }
    }
}
