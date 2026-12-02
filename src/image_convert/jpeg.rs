//! JPEG decoding. zune-jpeg 0.5.15 decodes almost every JPEG, and fast. The layouts that it
//! decodes into wrong colours without an error, or refuses although Pillow converts them, go
//! to jpeg-decoder 0.3 instead; what neither reads fails with a clear message. The EXIF
//! block comes from the segments read here, whichever decoder runs. Measurements:
//! docs/image-conversion.md#jpeg-decoders-and-layouts.
use super::{Decoded, Decoder, Pixels, check_size, widen};
use anyhow::{Context, Result, anyhow, bail};

/// What the segments of a JPEG before its first scan say.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Header {
    /// The low four bits of the SOF marker: 0 baseline, 1 extended and 2 progressive DCT,
    /// 3 lossless; 5–7 and 13–15 hierarchical, 9–15 arithmetic coding. `None` without a
    /// frame header.
    process: Option<u8>,
    precision: u8,
    width: u32,
    height: u32,
    /// Identifier, horizontal and vertical sampling factor of each frame component.
    components: Vec<[u8; 3]>,
    /// Component identifiers of the first scan.
    first_scan: Vec<u8>,
    jfif: bool,
    adobe_transform: Option<u8>,
    /// The block of the last `Exif\0\0` APP1 segment before the first scan, without that
    /// prefix (what zune-jpeg reported when it supplied the EXIF).
    exif: Option<Vec<u8>>,
}

/// The colour space libjpeg (and so Pillow) assumes for the stored components.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Colour {
    Luma,
    YCbCr,
    Rgb,
    Cmyk,
    Ycck,
}

impl Colour {
    /// zune-jpeg's name for it, as `Outcome::format` shows it.
    fn name(self) -> &'static str {
        match self {
            Colour::Luma => "Luma",
            Colour::YCbCr => "YCbCr",
            Colour::Rgb => "RGB",
            Colour::Cmyk => "CMYK",
            Colour::Ycck => "YCCK",
        }
    }
}

impl Header {
    pub(super) fn parse(data: &[u8]) -> Header {
        let mut header = Header::default();
        if !data.starts_with(&[0xFF, 0xD8]) {
            return header;
        }
        let mut at = 2;
        while at + 4 <= data.len() {
            if data[at] != 0xFF {
                break;
            }
            let marker = data[at + 1];
            if marker == 0xFF {
                at += 1; // Fill byte.
                continue;
            }
            if matches!(marker, 0x01 | 0xD0..=0xD7) {
                at += 2; // No length.
                continue;
            }
            let length = u16::from_be_bytes([data[at + 2], data[at + 3]]) as usize;
            let segment = &data[(at + 4).min(data.len())..(at + 2 + length).min(data.len())];
            match marker {
                // Every SOF marker except DHT (C4), JPG (C8) and DAC (CC).
                0xC0..=0xCF if !matches!(marker, 0xC4 | 0xC8 | 0xCC) && segment.len() >= 6 => {
                    header.process = Some(marker & 0x0F);
                    header.precision = segment[0];
                    header.height = u32::from(u16::from_be_bytes([segment[1], segment[2]]));
                    header.width = u32::from(u16::from_be_bytes([segment[3], segment[4]]));
                    header.components = segment[6..]
                        .as_chunks::<3>()
                        .0
                        .iter()
                        .take(usize::from(segment[5]))
                        .map(|c| [c[0], c[1] >> 4, c[1] & 0x0F])
                        .collect();
                }
                0xDA => {
                    if let Some((&count, rest)) = segment.split_first() {
                        header.first_scan = rest
                            .as_chunks::<2>()
                            .0
                            .iter()
                            .take(usize::from(count))
                            .map(|c| c[0])
                            .collect();
                    }
                    break;
                }
                0xE0 if segment.starts_with(b"JFIF\0") => header.jfif = true,
                0xE1 if segment.len() > 6 && segment.starts_with(b"Exif\0\0") => {
                    header.exif = Some(segment[6..].to_vec());
                }
                0xEE if segment.len() >= 12 && segment.starts_with(b"Adobe") => {
                    header.adobe_transform = Some(segment[11]);
                }
                _ => {}
            }
            at += 2 + length;
        }
        header
    }

    /// libjpeg's `default_decompress_parms`: JFIF means YCbCr, then the Adobe transform,
    /// then the component identifiers; four components are CMYK unless Adobe says
    /// otherwise.
    fn colour(&self) -> Option<Colour> {
        let ids: Vec<u8> = self.components.iter().map(|c| c[0]).collect();
        Some(match (ids.len(), self.adobe_transform) {
            (1, _) => Colour::Luma,
            (3, _) if self.jfif => Colour::YCbCr,
            (3, Some(0)) => Colour::Rgb,
            (3, Some(_)) => Colour::YCbCr,
            (3, None) if ids == *b"RGB" => Colour::Rgb,
            (3, None) => Colour::YCbCr,
            (4, None | Some(0)) => Colour::Cmyk,
            (4, Some(_)) => Colour::Ycck,
            _ => return None,
        })
    }
}

/// The decoder for this JPEG, or the error for one that neither decoder reads.
///
/// jpeg-decoder reads what zune-jpeg 0.5.15 gets wrong (measured against Pillow; see the
/// module documentation):
/// - a sequential JPEG whose first scan holds fewer components than the frame (components
///   in separate scans): with subsampled chroma zune decodes wrong colours without an
///   error, with the luma scan not first it fails;
/// - a component sampled more finely than the first one (e.g. 1x1,2x2,1x1, or CMYK with
///   K at 2x2): wrong colours when interleaved, an error when progressive;
/// - a sampling factor of 3, which zune refuses;
/// - lossless JPEG (SOF3), which zune refuses.
pub(super) fn choose(header: &Header) -> Result<Decoder> {
    let unsupported = |what: String| {
        anyhow!(
            "unsupported JPEG ({what}), which this converter cannot decode. Save the image \
             again with another program to convert it"
        )
    };
    let Some(process) = header.process else {
        return Ok(Decoder::Zune); // It reports what is missing.
    };
    if matches!(process, 5..=7 | 13..=15) {
        return Err(unsupported("hierarchical mode".into()));
    }
    if process >= 9 {
        return Err(unsupported("arithmetic coding".into()));
    }
    if header.precision != 8 {
        return Err(unsupported(format!("{}-bit samples", header.precision)));
    }
    let components = &header.components;
    let Some(&[_, h0, v0]) = components.first() else {
        return Ok(Decoder::Zune);
    };
    let finer = components.iter().any(|&[_, h, v]| h > h0 || v > v0);
    let three = components.iter().any(|&[_, h, v]| h == 3 || v == 3);
    let separate = matches!(process, 0 | 1)
        && !header.first_scan.is_empty()
        && header.first_scan.len() < components.len();
    Ok(if process == 3 || finer || three || separate {
        Decoder::JpegDecoder
    } else {
        Decoder::Zune
    })
}

/// Decode with the decoder `choose` picks, the EXIF block from `Header`. A failure gets
/// Pillow's message: data ending early is "truncated", anything else a broken data stream.
pub(super) fn decode(data: &[u8]) -> Result<Decoded> {
    let header = Header::parse(data);
    if header.process.is_some() {
        check_size(header.width, header.height)?;
    }
    let decoder = choose(&header)?;
    let decoded = match decoder {
        // Pillow (libjpeg) fails when the data runs out but only warns about stray bytes,
        // an unexpected marker or junk after the end. zune's strict mode rejects all of
        // these and its lenient mode accepts all of them (filling missing data with grey),
        // so: strict first, and lenient again unless the strict error was running out of
        // data.
        Decoder::Zune => match zune(data, true, &header) {
            Err(error) if !is_truncation(&error) => zune(data, false, &header),
            result => result,
        },
        // Like libjpeg it skips stray bytes and stops at the end marker, and fails when
        // the data ends early.
        _ => jpeg_decoder(data, &header),
    };
    let (pixels, format) = decoded.map_err(|error| {
        if is_truncation(&error) {
            anyhow!("image file is truncated ({error})")
        } else {
            anyhow!("broken data stream when reading image file ({error})")
        }
    })?;
    Ok(Decoded {
        pixels,
        exif: header.exif,
        format,
        decoder,
        alpha: false, // JPEG has no alpha channel.
    })
}

fn is_truncation(error: &anyhow::Error) -> bool {
    let message = format!("{error:#}");
    [
        "Exhausted data",
        "ExhaustedData",
        "Premature end",
        "No more bytes",
    ]
    .iter()
    .any(|text| message.contains(text))
}

fn zune(data: &[u8], strict: bool, header: &Header) -> Result<(Pixels, String)> {
    use zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions};
    let decoder = |out| {
        let options = DecoderOptions::default()
            .set_strict_mode(strict)
            .set_max_width(usize::from(u16::MAX))
            .set_max_height(usize::from(u16::MAX))
            .jpeg_set_out_colorspace(out);
        let mut decoder = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(data), options);
        decoder
            .decode_headers()
            .map_err(|e| anyhow!("{e:?}"))
            .map(|_| decoder)
    };
    let mut zune = decoder(ColorSpace::RGBA)?;
    let (width, height) = zune.dimensions().context("No image dimensions")?;
    let (width, height) = (width as u32, height as u32);
    check_size(width, height)?;
    let input = zune.input_colorspace();
    // zune-jpeg 0.5.15 writes 3-byte pixels into a 4-byte stride when converting CMYK to
    // RGBA (`color_convert_cymk_to_rgb::<4>` uses `chunks_exact_mut(3)`), panics on YCCK
    // when the output colour space is changed after the headers, and has no RGB to RGBA
    // mapping. So these are decoded as RGB by a decoder set up for it, and widened here.
    // zune-jpeg is pinned for this reason.
    let rgb = matches!(
        input,
        Some(ColorSpace::CMYK | ColorSpace::YCCK | ColorSpace::RGB)
    );
    if rgb {
        zune = decoder(ColorSpace::RGB)?;
    }
    let mut pixels = zune.decode().map_err(|e| anyhow!("{e:?}"))?;
    if rgb {
        pixels = widen(&pixels);
    }
    anyhow::ensure!(
        pixels.len() == width as usize * height as usize * 4,
        "Unexpected decoded size"
    );
    // zune-jpeg reports an Adobe transform of 0 as CMYK until it decodes; with three
    // components it then decodes RGB.
    let name = match input {
        Some(ColorSpace::CMYK) if header.components.len() == 3 => "RGB".into(),
        input => input.map_or("?".into(), |c| format!("{c:?}")),
    };
    let format = format!("Jpeg/{name}");
    Ok((
        Pixels {
            width,
            height,
            data: pixels,
        },
        format,
    ))
}

/// jpeg-decoder with libjpeg's colour space (`Header::colour`), converted to RGB as Pillow
/// does. jpeg-decoder returns CMYK and YCCK as inverted CMYK, which is what Pillow reads
/// from libjpeg ("assume Adobe conventions"); Pillow's `cmyk2rgb` then gives
/// `(255 - K) - ink × (255 - K) / 255` per channel.
fn jpeg_decoder(data: &[u8], header: &Header) -> Result<(Pixels, String)> {
    use jpeg_decoder::{ColorTransform, Error, PixelFormat};
    let error = |error: Error| match error {
        Error::Io(io) if io.kind() == std::io::ErrorKind::UnexpectedEof => {
            anyhow!("Premature end of the JPEG data")
        }
        error => anyhow!("{error}"),
    };
    let colour = header
        .colour()
        .context("Unsupported number of components")?;
    let mut decoder = jpeg_decoder::Decoder::new(data);
    decoder.read_info().map_err(error)?;
    let info = decoder.info().context("No image dimensions")?;
    let (width, height) = (u32::from(info.width), u32::from(info.height));
    check_size(width, height)?;
    decoder.set_color_transform(match colour {
        Colour::Luma => ColorTransform::Grayscale,
        Colour::YCbCr => ColorTransform::YCbCr,
        Colour::Rgb => ColorTransform::RGB,
        Colour::Cmyk => ColorTransform::CMYK,
        Colour::Ycck => ColorTransform::YCCK,
    });
    let decoded = decoder.decode().map_err(error)?;
    drop(decoder); // A progressive decoder still holds its coefficients.
    let pixels = match info.pixel_format {
        PixelFormat::RGB24 => widen(&decoded),
        PixelFormat::L8 => decoded.iter().flat_map(|&v| [v, v, v, 255]).collect(),
        PixelFormat::CMYK32 => {
            let ink = |value: u8, white: u32| {
                let product = u32::from(value) * white + 128;
                (white - (((product >> 8) + product) >> 8)) as u8
            };
            decoded
                .as_chunks::<4>()
                .0
                .iter()
                .flat_map(|p| {
                    let white = 255 - u32::from(p[3]);
                    [ink(p[0], white), ink(p[1], white), ink(p[2], white), 255]
                })
                .collect()
        }
        // Excluded by `choose`: only 8-bit samples are decoded.
        PixelFormat::L16 => bail!("Unexpected 16-bit samples"),
    };
    anyhow::ensure!(
        pixels.len() == width as usize * height as usize * 4,
        "Unexpected decoded size"
    );
    Ok((
        Pixels {
            width,
            height,
            data: pixels,
        },
        format!("Jpeg/{}", colour.name()),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(process: u8, components: &[[u8; 3]], first_scan: &[u8]) -> Header {
        Header {
            process: Some(process),
            precision: 8,
            width: 16,
            height: 16,
            components: components.to_vec(),
            first_scan: first_scan.to_vec(),
            ..Header::default()
        }
    }

    #[test]
    fn layouts_that_zune_gets_wrong_go_to_jpeg_decoder() {
        let (y22, y21, y11, c11) = ([1, 2, 2], [1, 2, 1], [1, 1, 1], [2, 1, 1]);
        let chroma = |id: u8| [id, 1, 1];
        for (process, components, first_scan, expected) in [
            // Interleaved baseline, progressive and extended: zune.
            (
                0,
                vec![y22, chroma(2), chroma(3)],
                vec![1, 2, 3],
                Decoder::Zune,
            ),
            (2, vec![y22, chroma(2), chroma(3)], vec![1], Decoder::Zune),
            (
                1,
                vec![y21, chroma(2), chroma(3)],
                vec![1, 2, 3],
                Decoder::Zune,
            ),
            (0, vec![y11], vec![1], Decoder::Zune),
            // YCCK as Photoshop writes it: K sampled like Y.
            (
                0,
                vec![y22, chroma(2), chroma(3), [4, 2, 2]],
                vec![1, 2, 3, 4],
                Decoder::Zune,
            ),
            // Components in separate scans, whatever the sampling or order.
            (
                0,
                vec![y22, chroma(2), chroma(3)],
                vec![1],
                Decoder::JpegDecoder,
            ),
            (
                0,
                vec![y21, chroma(2), chroma(3)],
                vec![1, 2],
                Decoder::JpegDecoder,
            ),
            (
                1,
                vec![y11, chroma(2), chroma(3)],
                vec![3],
                Decoder::JpegDecoder,
            ),
            // A component sampled more finely than the first, in any process.
            (
                0,
                vec![y11, [2, 2, 2], chroma(3)],
                vec![1, 2, 3],
                Decoder::JpegDecoder,
            ),
            (
                2,
                vec![y11, [2, 2, 1], [3, 2, 1]],
                vec![1],
                Decoder::JpegDecoder,
            ),
            (
                0,
                vec![c11, chroma(2), chroma(3), [4, 2, 2]],
                vec![1, 2, 3, 4],
                Decoder::JpegDecoder,
            ),
            // A sampling factor of 3, and lossless.
            (
                0,
                vec![[1, 3, 1], chroma(2), chroma(3)],
                vec![1, 2, 3],
                Decoder::JpegDecoder,
            ),
            (
                3,
                vec![y11, chroma(2), chroma(3)],
                vec![1, 2, 3],
                Decoder::JpegDecoder,
            ),
        ] {
            let header = header(process, &components, &first_scan);
            assert_eq!(choose(&header).unwrap(), expected, "{header:?}");
        }
        let error = |process: u8, precision: u8| {
            let mut header = header(process, &[y22, chroma(2), chroma(3)], &[1, 2, 3]);
            header.precision = precision;
            choose(&header).unwrap_err().to_string()
        };
        assert!(error(9, 8).starts_with("unsupported JPEG (arithmetic coding)"));
        assert!(error(10, 8).starts_with("unsupported JPEG (arithmetic coding)"));
        assert!(error(5, 8).starts_with("unsupported JPEG (hierarchical mode)"));
        assert!(error(1, 12).starts_with("unsupported JPEG (12-bit samples)"));
        assert!(error(3, 16).starts_with("unsupported JPEG (16-bit samples)"));
        // Without a frame header zune reports the problem.
        assert_eq!(choose(&Header::default()).unwrap(), Decoder::Zune);
    }

    #[test]
    fn the_colour_space_follows_libjpeg() {
        let with = |ids: &[u8], jfif: bool, adobe: Option<u8>| {
            Header {
                components: ids.iter().map(|&id| [id, 1, 1]).collect(),
                jfif,
                adobe_transform: adobe,
                ..Header::default()
            }
            .colour()
        };
        assert_eq!(with(&[1], false, None), Some(Colour::Luma));
        assert_eq!(with(&[1, 2, 3], false, None), Some(Colour::YCbCr));
        assert_eq!(with(b"RGB", false, None), Some(Colour::Rgb));
        assert_eq!(with(b"RGB", true, None), Some(Colour::YCbCr)); // JFIF implies YCbCr.
        assert_eq!(with(&[1, 2, 3], false, Some(0)), Some(Colour::Rgb));
        assert_eq!(with(&[7, 8, 9], false, Some(1)), Some(Colour::YCbCr));
        assert_eq!(with(&[1, 2, 3, 4], false, None), Some(Colour::Cmyk));
        assert_eq!(with(&[1, 2, 3, 4], false, Some(0)), Some(Colour::Cmyk));
        assert_eq!(with(&[1, 2, 3, 4], false, Some(2)), Some(Colour::Ycck));
        assert_eq!(with(&[1, 2], false, None), None);
    }

    #[test]
    fn the_header_gives_the_layout_and_the_last_exif_block() {
        let segment = |marker: u8, payload: &[u8]| {
            let mut bytes = vec![0xFF, marker];
            bytes.extend_from_slice(&(payload.len() as u16 + 2).to_be_bytes());
            bytes.extend_from_slice(payload);
            bytes
        };
        let mut jpeg = vec![0xFF, 0xD8];
        jpeg.extend(segment(0xE0, b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0"));
        jpeg.extend(segment(0xE1, b"Exif\0\0first"));
        jpeg.extend(segment(0xE1, b"http://ns.adobe.com/xap/1.0/\0<x/>"));
        jpeg.extend(segment(0xE1, b"Exif\0\0second"));
        jpeg.extend(segment(0xE1, b"Exif\0\0")); // Empty: ignored, as zune-jpeg does.
        jpeg.extend(segment(0xEE, b"Adobe\0\x64\0\0\0\0\x02"));
        jpeg.extend([0xFF, 0xFF]); // A fill byte before the next marker.
        jpeg.extend(segment(
            0xC1,
            &[8, 0, 20, 0, 30, 3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1],
        ));
        jpeg.extend(segment(0xDA, &[1, 2, 0x11, 0, 63, 0]));
        jpeg.extend(segment(0xE1, b"Exif\0\0after the first scan"));
        assert_eq!(
            Header::parse(&jpeg),
            Header {
                process: Some(1),
                precision: 8,
                width: 30,
                height: 20,
                components: vec![[1, 2, 2], [2, 1, 1], [3, 1, 1]],
                first_scan: vec![2],
                jfif: true,
                adobe_transform: Some(2),
                exif: Some(b"second".to_vec()),
            }
        );
        assert_eq!(Header::parse(b"not a jpeg"), Header::default());
        assert_eq!(Header::parse(&jpeg[..40]).process, None);
    }
}
