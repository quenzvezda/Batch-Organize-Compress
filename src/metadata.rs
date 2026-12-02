//! Restores the source `creation_time` on encoded videos. HandBrakeCLI 1.8.1 has no metadata
//! passthrough and stamps the encode time at format and stream level, so the engine reads
//! the date from the untouched source before encoding and writes it into the staged MP4
//! afterwards, in place. Both happen in the app; no external tool runs.
//!
//! Reading follows what ffprobe printed for the engine's former call (format tag first,
//! then the first video stream), container by container: `iso` (mp4, mov, m4v, 3gp),
//! `mkv` (mkv, webm) and `avi`. Writing overwrites the creation and modification
//! fields of `mvhd`, every `tkhd` and every `mdhd`, which is what ffmpeg's MP4 muxer
//! wrote for `-metadata creation_time=…`. Research and the rules: docs/video-metadata.md.
mod asf;
mod avi;
mod iso;
mod mkv;
mod time;

use serde::{Deserialize, Serialize};
use std::{fmt, fs::File, io::Read, path::Path};

/// The video side of metadata restoration. One seam, so engine tests can make each call
/// succeed or fail deterministically without real videos.
pub trait Media: Send {
    /// The `creation_time` of `path` as ffprobe reports it.
    fn read(&mut self, path: &Path) -> Result<Reading, Error>;
    /// Write `value` into the MP4 at `path`, in place.
    fn restore(&mut self, path: &Path, value: &str) -> Result<Restored, Error>;
}

/// The reader and the patch of this module.
pub struct Builtin;
impl Media for Builtin {
    fn read(&mut self, path: &Path) -> Result<Reading, Error> {
        read(path)
    }
    fn restore(&mut self, path: &Path, value: &str) -> Result<Restored, Error> {
        restore(path, value)
    }
}

/// What kind of failure an [`Error`] is, which decides what the engine keeps and retries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Problem {
    /// The file could not be opened, read or written: shared by another program, removed,
    /// a disk error. Trying again may work.
    Io,
    /// The file is not a complete, well-formed container (cut off, no `moov`, broken
    /// boxes). An encode like this is converted again.
    Damaged,
    /// The value cannot be written into this encode: not a date ffmpeg accepts, before 1970,
    /// after 2040-02-06 in 32-bit time boxes, or hidden by a metadata key.
    Unwritable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub problem: Problem,
    message: String,
}
impl Error {
    /// An I/O error. A file that ends early is damaged rather than unreadable.
    pub fn io(error: std::io::Error) -> Self {
        if error.kind() == std::io::ErrorKind::UnexpectedEof {
            Self::damaged("the file ends in the middle of a box")
        } else {
            Self {
                problem: Problem::Io,
                message: error.to_string(),
            }
        }
    }
    pub fn damaged(message: impl Into<String>) -> Self {
        Self {
            problem: Problem::Damaged,
            message: message.into(),
        }
    }
    pub fn unwritable(message: impl Into<String>) -> Self {
        Self {
            problem: Problem::Unwritable,
            message: message.into(),
        }
    }
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for Error {}

/// Where a `creation_time` was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tag {
    Format,
    VideoStream,
}
impl Tag {
    pub fn name(self) -> &'static str {
        match self {
            Self::Format => "format",
            Self::VideoStream => "video_stream",
        }
    }
}

/// The container a file was recognized as, by its first bytes rather than its extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Container {
    /// ISO BMFF or QuickTime: mp4, mov, m4v, 3gp.
    Mp4,
    /// Matroska or WebM.
    Matroska,
    Avi,
    /// ASF: wmv, wma.
    Asf,
    /// MPEG transport stream (ts, m2ts), which keeps no `creation_time` ffprobe shows.
    MpegTs,
    /// None of the above: no date is looked for.
    Unknown,
}
impl Container {
    pub fn name(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::Matroska => "matroska",
            Self::Avi => "avi",
            Self::Asf => "asf",
            Self::MpegTs => "mpegts",
            Self::Unknown => "unknown",
        }
    }
}

/// One `creation_time` value as ffprobe prints it, and where it comes from (for the log).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub value: String,
    /// The box, element or chunk, e.g. `mvhd v0 creation=3706590600`.
    pub source: String,
}

/// The `creation_time` of a file at format level and on its first video stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reading {
    pub container: Container,
    pub format: Option<Found>,
    pub stream: Option<Found>,
    /// Why no date was looked for although the file may have one: an unknown container or
    /// a compressed QuickTime `moov`.
    pub warning: Option<String>,
}
impl Reading {
    /// The value the engine keeps: the format tag first, then the first video stream's, as
    /// the engine took them from ffprobe. A blank value counts as none.
    pub fn creation_time(&self) -> Option<(&Found, Tag)> {
        fn usable(found: &Option<Found>) -> Option<&Found> {
            found.as_ref().filter(|f| !f.value.trim().is_empty())
        }
        usable(&self.format)
            .map(|found| (found, Tag::Format))
            .or_else(|| usable(&self.stream).map(|found| (found, Tag::VideoStream)))
    }
}

/// Bytes enough to recognize every supported container.
const SNIFF: usize = 200;

/// MPEG-TS packets are 188 bytes, each starting with the sync byte 0x47; M2TS (Blu-ray, AVCHD)
/// prefixes every packet with a 4-byte timestamp, so its first sync byte is at 4.
fn transport_stream(head: &[u8]) -> bool {
    let synced = |at: usize| head.len() > at + 188 && head[at] == 0x47 && head[at + 188] == 0x47;
    synced(0) || synced(4)
}

/// Whether the file at `path` starts like an MPEG transport stream (see `transport_stream`).
/// `.ts` is also the extension of TypeScript sources, so the scan and the planner ask this
/// before they take a `.ts` file for a video (`model::detected_media_kind`). Reads only the
/// first bytes; a file that cannot be read is not one.
pub fn is_mpeg_ts(path: &Path) -> bool {
    let mut head = Vec::with_capacity(SNIFF);
    File::open(path)
        .and_then(|file| file.take(SNIFF as u64).read_to_end(&mut head))
        .is_ok_and(|_| transport_stream(&head))
}

fn sniff(head: &[u8]) -> Container {
    if iso::sniff(head) {
        Container::Mp4
    } else if mkv::sniff(head) {
        Container::Matroska
    } else if avi::sniff(head) {
        Container::Avi
    } else if asf::sniff(head) {
        Container::Asf
    } else if transport_stream(head) {
        Container::MpegTs
    } else {
        Container::Unknown
    }
}

/// Read the `creation_time` of a source or an encode the way ffprobe reports it. A file
/// that is not a container with dates is no error: it reads as untagged.
pub fn read(path: &Path) -> Result<Reading, Error> {
    let mut head = Vec::with_capacity(SNIFF);
    File::open(path)
        .and_then(|file| file.take(SNIFF as u64).read_to_end(&mut head))
        .map_err(Error::io)?;
    let container = sniff(&head);
    let mut reading = Reading {
        container,
        format: None,
        stream: None,
        warning: None,
    };
    match container {
        Container::Mp4 => {
            let moov = iso::Moov::load(path, iso::Mode::Source)?;
            if moov.compressed {
                reading.warning = Some("the QuickTime moov box is compressed (cmov)".into());
            }
            (reading.format, reading.stream) = moov.reading();
        }
        Container::Matroska => (reading.format, reading.stream) = mkv::read(path)?,
        Container::Avi => reading.format = avi::read(path)?,
        Container::Asf => reading.format = asf::read(path)?,
        Container::MpegTs => {}
        Container::Unknown => {
            reading.warning = Some("the file is not a container the app reads dates from".into())
        }
    }
    Ok(reading)
}

/// The outcome of a restore, for the log.
pub type Restored = iso::Patched;

/// Write `value` (as [`read`] returned it for the source) into the MP4 at `path`, in place:
/// see `iso::patch`.
pub fn restore(path: &Path, value: &str) -> Result<Restored, Error> {
    iso::patch(path, value)
}

/// Whether the restored encode, read back, carries `expected` at format level and on its
/// video stream. MP4 keeps whole seconds, so the values are compared as Unix seconds.
pub fn carries(reading: &Reading, expected: &str) -> Result<(), Error> {
    let want = time::parse(expected).map_err(Error::unwritable)?;
    let format = reading
        .format
        .as_ref()
        .ok_or_else(|| Error::unwritable("the restored video has no creation_time"))?;
    for found in [Some(format), reading.stream.as_ref()]
        .into_iter()
        .flatten()
    {
        if time::parse(&found.value) != Ok(want) {
            return Err(Error::unwritable(format!(
                "the restored video has creation_time {} instead of {expected} ({})",
                found.value, found.source
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    // ---- ISO BMFF fixtures, built byte by byte ----

    fn bx(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out
    }
    /// A box with a 64-bit size (`size == 1`).
    fn bx64(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = 1u32.to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(&((body.len() + 16) as u64).to_be_bytes());
        out.extend_from_slice(body);
        out
    }
    /// A full box with its creation and modification time, padded to the real box size.
    fn timed(
        kind: &[u8; 4],
        version: u8,
        creation: u64,
        modification: u64,
        rest: usize,
    ) -> Vec<u8> {
        let mut body = vec![version, 0, 0, 0];
        if version == 1 {
            body.extend_from_slice(&creation.to_be_bytes());
            body.extend_from_slice(&modification.to_be_bytes());
        } else {
            body.extend_from_slice(&(creation as u32).to_be_bytes());
            body.extend_from_slice(&(modification as u32).to_be_bytes());
        }
        body.resize(body.len() + rest, 0x11);
        bx(kind, &body)
    }
    fn mvhd(version: u8, time: u64) -> Vec<u8> {
        timed(b"mvhd", version, time, time, 88)
    }
    fn hdlr(handler: &[u8; 4]) -> Vec<u8> {
        let mut body = vec![0u8; 8];
        body.extend_from_slice(handler);
        body.extend_from_slice(&[0; 13]);
        bx(b"hdlr", &body)
    }
    /// A track whose `tkhd` and `mdhd` both hold `time`.
    fn trak(version: u8, time: u64, handler: &[u8; 4]) -> Vec<u8> {
        let mut mdia = timed(b"mdhd", version, time, time, 12);
        mdia.extend(hdlr(handler));
        let mut body = timed(b"tkhd", version, time, time, 72);
        body.extend(bx(b"mdia", &mdia));
        bx(b"trak", &body)
    }
    /// `moov/udta/meta` with one mdta key and its string value, as Apple writes them.
    fn mdta(key: &str, value: &str) -> Vec<u8> {
        let mut entries = 0u32.to_be_bytes().to_vec();
        entries.extend_from_slice(&1u32.to_be_bytes());
        entries.extend_from_slice(&((key.len() + 8) as u32).to_be_bytes());
        entries.extend_from_slice(b"mdta");
        entries.extend_from_slice(key.as_bytes());
        let mut data = 1u32.to_be_bytes().to_vec(); // Well-known type 1: UTF-8.
        data.extend_from_slice(&[0; 4]);
        data.extend_from_slice(value.as_bytes());
        let item = bx(&1u32.to_be_bytes(), &bx(b"data", &data));
        let mut meta = vec![0u8; 4];
        meta.extend(hdlr(b"mdta"));
        meta.extend(bx(b"keys", &entries));
        meta.extend(bx(b"ilst", &item));
        bx(b"udta", &bx(b"meta", &meta))
    }
    fn ftyp() -> Vec<u8> {
        bx(b"ftyp", b"mp42\0\0\0\0mp42iso2mp41")
    }
    struct Mp4 {
        version: u8,
        movie: u64,
        tracks: Vec<(u64, &'static [u8; 4])>,
        moov_first: bool,
        mdat64: bool,
        extra: Vec<u8>,
    }
    impl Default for Mp4 {
        fn default() -> Self {
            Self {
                version: 0,
                movie: RAW_2021,
                tracks: vec![(RAW_2021, b"vide"), (RAW_2021, b"soun")],
                moov_first: false,
                mdat64: false,
                extra: vec![],
            }
        }
    }
    impl Mp4 {
        fn bytes(&self) -> Vec<u8> {
            let mut moov = mvhd(self.version, self.movie);
            for (time, handler) in &self.tracks {
                moov.extend(trak(self.version, *time, handler));
            }
            moov.extend_from_slice(&self.extra);
            let moov = bx(b"moov", &moov);
            let media = vec![0xAB; 300];
            let mdat = if self.mdat64 {
                bx64(b"mdat", &media)
            } else {
                bx(b"mdat", &media)
            };
            let mut out = ftyp();
            if self.moov_first {
                out.extend(moov);
                out.extend(mdat);
            } else {
                out.extend(mdat);
                out.extend(moov);
            }
            out
        }
        fn write(&self, dir: &Path, name: &str) -> PathBuf {
            let path = dir.join(name);
            std::fs::write(&path, self.bytes()).unwrap();
            path
        }
    }
    /// 2021-06-15T08:30:00Z in seconds since 1904.
    const RAW_2021: u64 = 3_706_590_600;
    const TAKEN: &str = "2021-06-15T08:30:00.000000Z";
    const LATER: &str = "2024-05-01T10:00:00.000000Z";
    const RAW_LATER: u64 = 3_797_402_400;

    fn values(reading: &Reading) -> (Option<&str>, Option<&str>) {
        (
            reading.format.as_ref().map(|f| f.value.as_str()),
            reading.stream.as_ref().map(|f| f.value.as_str()),
        )
    }
    /// The creation/modification pairs of every time box, in file order.
    fn fields(path: &Path) -> Vec<(&'static str, u8, u64, u64)> {
        iso::Moov::load(path, iso::Mode::Encode)
            .unwrap()
            .fields
            .iter()
            .map(|f| (f.kind, f.version, f.creation, f.modification))
            .collect()
    }

    #[test]
    fn mp4_format_comes_from_mvhd_and_the_stream_from_the_video_mdhd() {
        let dir = tempfile::tempdir().unwrap();
        for version in [0, 1] {
            let path = Mp4 {
                version,
                ..Mp4::default()
            }
            .write(dir.path(), "both.mp4");
            let reading = read(&path).unwrap();
            assert_eq!(reading.container, Container::Mp4);
            assert_eq!(values(&reading), (Some(TAKEN), Some(TAKEN)), "v{version}");
            let (found, tag) = reading.creation_time().unwrap();
            assert_eq!((found.value.as_str(), tag), (TAKEN, Tag::Format));
            assert_eq!(found.source, format!("mvhd v{version} creation={RAW_2021}"));
            assert!(reading.warning.is_none());
        }
    }

    #[test]
    fn the_first_video_track_counts_even_after_an_audio_track() {
        let dir = tempfile::tempdir().unwrap();
        let path = Mp4 {
            movie: 0, // Not set: no format tag.
            tracks: vec![
                (RAW_LATER, b"soun"),
                (RAW_2021, b"vide"),
                (RAW_LATER, b"vide"),
            ],
            ..Mp4::default()
        }
        .write(dir.path(), "audio-first.mp4");
        let reading = read(&path).unwrap();
        assert_eq!(values(&reading), (None, Some(TAKEN)));
        let (found, tag) = reading.creation_time().unwrap();
        assert_eq!(tag, Tag::VideoStream);
        assert_eq!(found.source, format!("trak[1]/mdhd v0 creation={RAW_2021}"));
    }

    #[test]
    fn raw_times_follow_ffprobe() {
        let dir = tempfile::tempdir().unwrap();
        for (raw, expected) in [
            (0, None),
            (1, Some("1970-01-01T00:00:01.000000Z")),
            (1_623_745_800, Some(TAKEN)), // Below the 1904 offset: Unix time.
            (u64::from(u32::MAX), Some("2040-02-06T06:28:15.000000Z")),
        ] {
            let path = Mp4 {
                movie: raw,
                tracks: vec![(raw, b"vide")],
                ..Mp4::default()
            }
            .write(dir.path(), "raw.mp4");
            assert_eq!(values(&read(&path).unwrap()), (expected, expected), "{raw}");
        }
        // 64-bit values ffprobe drops: negative and after the year 3000.
        for raw in [u64::MAX, 4_607_452_800 * 10] {
            let path = Mp4 {
                version: 1,
                movie: raw,
                tracks: vec![(raw, b"vide")],
                ..Mp4::default()
            }
            .write(dir.path(), "raw.mp4");
            let reading = read(&path).unwrap();
            assert_eq!(reading.creation_time(), None, "{raw}");
        }
    }

    #[test]
    fn an_mdta_creation_time_key_overrides_mvhd_and_prevents_the_patch() {
        let dir = tempfile::tempdir().unwrap();
        let path = Mp4 {
            extra: mdta("creation_time", "2024-05-01T10:00:05Z"),
            ..Mp4::default()
        }
        .write(dir.path(), "mdta.mp4");
        let reading = read(&path).unwrap();
        // Printed as written, not reformatted.
        assert_eq!(
            values(&reading),
            (Some("2024-05-01T10:00:05Z"), Some(TAKEN))
        );
        let before = std::fs::read(&path).unwrap();
        let error = restore(&path, LATER).unwrap_err();
        assert_eq!(error.problem, Problem::Unwritable, "{error}");
        assert!(error.to_string().contains("hide"), "{error}");
        assert_eq!(std::fs::read(&path).unwrap(), before); // Nothing written.

        // Apple's creationdate key is another tag, kept out like before.
        let path = Mp4 {
            movie: 0,
            tracks: vec![(0, b"vide")],
            extra: mdta(
                "com.apple.quicktime.creationdate",
                "2024-05-01T17:00:00+0700",
            ),
            ..Mp4::default()
        }
        .write(dir.path(), "apple.mov");
        assert_eq!(read(&path).unwrap().creation_time(), None);
        assert!(restore(&path, LATER).is_ok());
    }

    #[test]
    fn patch_writes_every_time_box_in_place_wherever_moov_is() {
        let dir = tempfile::tempdir().unwrap();
        for (moov_first, mdat64, version) in [
            (false, false, 0),
            (true, false, 0),
            (false, true, 0),
            (true, true, 1),
        ] {
            let mp4 = Mp4 {
                version,
                moov_first,
                mdat64,
                ..Mp4::default()
            };
            let path = mp4.write(dir.path(), "encode.mp4");
            let before = std::fs::read(&path).unwrap();
            let moov_at = iso::Moov::load(&path, iso::Mode::Encode).unwrap().offset;
            let restored = restore(&path, LATER).unwrap();
            assert_eq!(restored.raw, RAW_LATER);
            assert_eq!((restored.boxes, restored.changed), (5, 5)); // mvhd + 2 × (tkhd, mdhd)
            assert_eq!(restored.moov_offset, moov_at);
            let after = std::fs::read(&path).unwrap();
            assert_eq!(after.len(), before.len());
            // Only the time fields changed: 8 bytes per box for v0, 16 for v1.
            let differing = before.iter().zip(&after).filter(|(a, b)| a != b).count();
            assert!(differing > 0 && differing <= 5 * 8 * usize::from(version + 1));
            let kinds: Vec<_> = fields(&path).into_iter().map(|f| f.0).collect();
            assert_eq!(kinds, ["mvhd", "tkhd", "mdhd", "tkhd", "mdhd"]);
            for (kind, v, creation, modification) in fields(&path) {
                assert_eq!(v, version, "{kind}");
                assert_eq!(creation, RAW_LATER, "{kind}");
                assert_eq!(modification, RAW_LATER, "{kind}");
            }
            assert_eq!(
                iso::Moov::load(&path, iso::Mode::Encode).unwrap().offset,
                moov_at
            );
            let reading = read(&path).unwrap();
            assert_eq!(values(&reading), (Some(LATER), Some(LATER)));
            carries(&reading, LATER).unwrap();
            // The same with an offset and a fraction: the same second.
            carries(&reading, "2024-05-01 17:00:00.75+07:00").unwrap();
            assert!(carries(&reading, TAKEN).is_err());
        }
    }

    #[test]
    fn patching_again_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = Mp4::default().write(dir.path(), "encode.mp4");
        restore(&path, LATER).unwrap();
        let once = std::fs::read(&path).unwrap();
        let again = restore(&path, LATER).unwrap();
        assert_eq!((again.boxes, again.changed), (5, 0));
        assert_eq!(std::fs::read(&path).unwrap(), once);
    }

    #[test]
    fn values_that_do_not_fit_are_refused_before_writing() {
        let dir = tempfile::tempdir().unwrap();
        let v0 = Mp4::default().write(dir.path(), "v0.mp4");
        let before = std::fs::read(&v0).unwrap();
        for value in [
            "2040-02-06T06:28:16Z", // One second past the 32-bit range.
            "2050-01-01T00:00:00Z",
            "1969-12-31T23:59:59Z",  // Would read back as Unix time.
            "2005-08-15 12:34:56\n", // AVI IDIT text with its newline.
            "Mon Mar 10 15:04:43 2003",
        ] {
            let error = restore(&v0, value).unwrap_err();
            assert_eq!(error.problem, Problem::Unwritable, "{value:?}: {error}");
        }
        assert_eq!(std::fs::read(&v0).unwrap(), before);
        // The last 32-bit second still fits; 64-bit boxes take 2050.
        restore(&v0, "2040-02-06T06:28:15Z").unwrap();
        let v1 = Mp4 {
            version: 1,
            ..Mp4::default()
        }
        .write(dir.path(), "v1.mp4");
        restore(&v1, "2050-01-01T00:00:00Z").unwrap();
        assert_eq!(
            values(&read(&v1).unwrap()),
            (
                Some("2050-01-01T00:00:00.000000Z"),
                Some("2050-01-01T00:00:00.000000Z")
            )
        );
    }

    #[test]
    fn damaged_encodes_are_refused_and_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let full = Mp4::default().bytes();
        let path = dir.path().join("cut.mp4");
        let damaged = |bytes: &[u8]| {
            std::fs::write(&path, bytes).unwrap();
            let error = restore(&path, LATER).unwrap_err();
            assert_eq!(std::fs::read(&path).unwrap(), bytes, "{error}");
            error
        };
        // Cut off inside moov (written last), and inside mdat with moov first.
        assert_eq!(damaged(&full[..full.len() - 10]).problem, Problem::Damaged);
        let moov_first = Mp4 {
            moov_first: true,
            ..Mp4::default()
        }
        .bytes();
        assert_eq!(
            damaged(&moov_first[..moov_first.len() - 10]).problem,
            Problem::Damaged
        );
        // Trailing bytes that are not a box, no ftyp, two moov boxes, no moov at all.
        let mut trailing = full.clone();
        trailing.extend_from_slice(&[0; 5]);
        assert_eq!(damaged(&trailing).problem, Problem::Damaged);
        assert_eq!(damaged(&full[ftyp().len()..]).problem, Problem::Damaged);
        let mut two = full.clone();
        two.extend(bx(b"moov", &mvhd(0, RAW_2021)));
        assert_eq!(damaged(&two).problem, Problem::Damaged);
        let mut none = ftyp();
        none.extend(bx(b"mdat", &[0; 16]));
        assert_eq!(damaged(&none).problem, Problem::Damaged);
        // A track box claiming more bytes than its moov holds.
        let mut oversized = Mp4::default().bytes();
        let trak = find(&oversized, b"trak");
        let size = u32::from_be_bytes(oversized[trak - 4..trak].try_into().unwrap());
        oversized[trak - 4..trak].copy_from_slice(&(size + 1000).to_be_bytes());
        assert_eq!(damaged(&oversized).problem, Problem::Damaged);
        // A source with that box is still read, cut at its parent like FFmpeg does.
        std::fs::write(&path, &oversized).unwrap();
        assert_eq!(values(&read(&path).unwrap()).0, Some(TAKEN));
        // So is a source cut off in its mdat, with moov first.
        std::fs::write(&path, &moov_first[..moov_first.len() - 10]).unwrap();
        assert_eq!(values(&read(&path).unwrap()), (Some(TAKEN), Some(TAKEN)));
        // A source without moov is unreadable, as it was for ffprobe.
        std::fs::write(&path, &none).unwrap();
        assert_eq!(read(&path).unwrap_err().problem, Problem::Damaged);
        // A missing file is an I/O problem, not damage.
        let missing = restore(&dir.path().join("missing.mp4"), LATER).unwrap_err();
        assert_eq!(missing.problem, Problem::Io);
    }

    fn find(haystack: &[u8], needle: &[u8]) -> usize {
        haystack
            .windows(needle.len())
            .position(|w| w == needle)
            .unwrap()
    }

    #[test]
    fn other_containers_are_untagged_and_unknown_ones_warn() {
        let dir = tempfile::tempdir().unwrap();
        let mut ts = vec![0u8; 188 * 3];
        for packet in ts.chunks_mut(188) {
            packet[0] = 0x47;
        }
        let path = dir.path().join("clip.ts");
        std::fs::write(&path, &ts).unwrap();
        let reading = read(&path).unwrap();
        assert_eq!(
            (reading.container, reading.creation_time()),
            (Container::MpegTs, None)
        );
        assert!(reading.warning.is_none());
        let path = dir.path().join("notes.mp4");
        std::fs::write(&path, b"not a video at all").unwrap();
        let reading = read(&path).unwrap();
        assert_eq!(
            (reading.container, reading.creation_time()),
            (Container::Unknown, None)
        );
        assert!(reading.warning.is_some());
        assert_eq!(
            read(&dir.path().join("missing.mp4")).unwrap_err().problem,
            Problem::Io
        );
        // Only an MP4 can be patched.
        assert_eq!(restore(&path, LATER).unwrap_err().problem, Problem::Damaged);
    }

    #[test]
    fn mpeg_ts_is_told_apart_from_typescript_by_its_sync_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, bytes: &[u8]| {
            let path = dir.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            path
        };
        let packets = |offset: usize| {
            let mut bytes = vec![0u8; offset + 188 * 2];
            bytes[offset] = 0x47;
            bytes[offset + 188] = 0x47;
            bytes
        };
        assert!(is_mpeg_ts(&write("clip.ts", &packets(0))));
        assert!(is_mpeg_ts(&write("clip.m2ts", &packets(4))));
        // TypeScript, even one that starts with the sync byte's character `G`.
        let source = "Good: string = 'typescript';\n".repeat(20);
        assert!(!is_mpeg_ts(&write("app.ts", source.as_bytes())));
        // A single packet's worth is too short to be sure, and a missing file is no stream.
        assert!(!is_mpeg_ts(&write("short.ts", &packets(0)[..188])));
        assert!(!is_mpeg_ts(&dir.path().join("missing.ts")));
    }

    // ---- Matroska fixtures ----

    fn el(id: u32, body: &[u8]) -> Vec<u8> {
        let mut out: Vec<u8> = id
            .to_be_bytes()
            .into_iter()
            .skip_while(|b| *b == 0)
            .collect();
        out.push(0x01); // An 8-byte size.
        out.extend_from_slice(&(body.len() as u64).to_be_bytes()[1..]);
        out.extend_from_slice(body);
        out
    }
    fn simple_tag(name: &str, value: &str) -> Vec<u8> {
        let mut body = el(0x45A3, name.as_bytes());
        body.extend(el(0x4487, value.as_bytes()));
        el(0x67C8, &body)
    }
    fn tag(target_track: Option<u64>, name: &str, value: &str) -> Vec<u8> {
        let targets = target_track.map_or(vec![], |uid| el(0x63C5, &uid.to_be_bytes()));
        let mut body = el(0x63C0, &targets);
        body.extend(simple_tag(name, value));
        el(0x7373, &body)
    }
    const VIDEO_UID: u64 = 0x3822_7A55_0001;
    /// An MKV with the given DateUTC and tags, before or after a cluster. Tags after the
    /// cluster are found through the SeekHead.
    fn mkv(date_ns: Option<i64>, tags: &[Vec<u8>], tags_after_cluster: bool) -> Vec<u8> {
        let mut info = el(0x2AD7B1, &1_000_000u32.to_be_bytes());
        if let Some(ns) = date_ns {
            info.extend(el(0x4461, &ns.to_be_bytes()));
        }
        let info = el(0x1549A966, &info);
        let mut audio = el(0x73C5, &7u64.to_be_bytes());
        audio.extend(el(0x83, &[2]));
        let mut video = el(0x73C5, &VIDEO_UID.to_be_bytes());
        video.extend(el(0x83, &[1]));
        let mut entries = el(0xAE, &audio);
        entries.extend(el(0xAE, &video));
        let tracks = el(0x1654AE6B, &entries);
        let tags = el(0x1254C367, &tags.concat());
        let cluster = el(0x1F43B675, &[0xCD; 64]);
        let seek = |position: u64| {
            let mut body = el(0x53AB, &[0x12, 0x54, 0xC3, 0x67]);
            body.extend(el(0x53AC, &position.to_be_bytes()));
            el(0x114D9B74, &el(0x4DBB, &body))
        };
        let head_len = seek(0).len();
        let mut segment = Vec::new();
        if tags_after_cluster {
            let at = (head_len + info.len() + tracks.len() + cluster.len()) as u64;
            for part in [seek(at), info, tracks, cluster, tags] {
                segment.extend(part);
            }
        } else {
            for part in [info, tracks, tags, cluster] {
                segment.extend(part);
            }
        }
        let mut out = el(0x1A45DFA3, &el(0x4282, b"matroska"));
        out.extend(el(0x18538067, &segment));
        out
    }
    /// 2021-06-15T08:30:00Z in nanoseconds since 2001.
    const NS_2021: i64 = 645_438_600_000_000_000;

    #[test]
    fn matroska_date_utc_and_creation_time_tags() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clip.mkv");
        let read_mkv = |bytes: Vec<u8>| {
            std::fs::write(&path, bytes).unwrap();
            let reading = read(&path).unwrap();
            assert_eq!(reading.container, Container::Matroska);
            reading
        };
        let r = read_mkv(mkv(Some(NS_2021), &[], false));
        assert_eq!(values(&r), (Some(TAKEN), None));
        assert_eq!(
            r.format.unwrap().source,
            format!("Info/DateUTC ns={NS_2021}")
        );
        // DateUTC 0 is a real date in Matroska.
        let r = read_mkv(mkv(Some(0), &[], false));
        assert_eq!(values(&r).0, Some("2001-01-01T00:00:00.000000Z"));
        assert_eq!(read_mkv(mkv(None, &[], false)).creation_time(), None);
        // A global tag wins over DateUTC, in any case, and is printed as written.
        let global = tag(None, "CREATION_TIME", "2018-01-02T03:04:05Z");
        for after in [false, true] {
            let r = read_mkv(mkv(Some(NS_2021), std::slice::from_ref(&global), after));
            assert_eq!(
                values(&r),
                (Some("2018-01-02T03:04:05Z"), None),
                "after: {after}"
            );
        }
        // A tag on the video track is its stream value; one on another track is ignored.
        let tags = [
            tag(Some(VIDEO_UID), "creation_time", "2017-05-06T07:08:09Z"),
            tag(Some(7), "creation_time", "2016-01-01T00:00:00Z"),
        ];
        let r = read_mkv(mkv(None, &tags, true));
        assert_eq!(values(&r), (None, Some("2017-05-06T07:08:09Z")));
        assert_eq!(r.creation_time().unwrap().1, Tag::VideoStream);
        // Other tag names are not creation_time.
        let r = read_mkv(mkv(None, &[tag(None, "DATE_RECORDED", "2015")], false));
        assert_eq!(r.creation_time(), None);
        // Cut off in the header: what was read so far.
        let full = mkv(Some(NS_2021), &[], false);
        let r = read_mkv(full[..full.len() - 70].to_vec());
        assert_eq!(values(&r).0, Some(TAKEN));
    }

    #[test]
    fn wmv_reads_its_asf_creation_date() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clip.wmv");
        std::fs::write(&path, asf::tests::wmv(asf::tests::FILETIME)).unwrap();
        let reading = read(&path).unwrap();
        assert_eq!(reading.container, Container::Asf);
        assert_eq!(reading.warning, None);
        let (found, tag) = reading.creation_time().unwrap();
        assert_eq!(
            (found.value.as_str(), tag),
            ("2024-05-06T07:08:09.000000Z", Tag::Format)
        );
        // The value is one `iso::patch` can write into the encode.
        assert!(time::parse(&found.value).is_ok());
    }

    // ---- AVI fixtures ----

    fn chunk(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = id.to_vec();
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(body);
        if body.len() % 2 == 1 {
            out.push(0);
        }
        out
    }
    fn list(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        chunk(b"LIST", &[kind.as_slice(), body].concat())
    }
    fn avi(extra: &[u8]) -> Vec<u8> {
        let hdrl = list(b"hdrl", &chunk(b"avih", &[0; 56]));
        let info = list(b"INFO", &chunk(b"ICRD", b"2001-01-01\0"));
        let movi = list(b"movi", &chunk(b"00dc", &[0; 32]));
        let body = [b"AVI ".as_slice(), &hdrl, &info, extra, &movi].concat();
        chunk(b"RIFF", &body)
    }

    #[test]
    fn avi_idit_and_nikon_dates() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clip.avi");
        let read_avi = |bytes: Vec<u8>| {
            std::fs::write(&path, bytes).unwrap();
            let reading = read(&path).unwrap();
            assert_eq!(reading.container, Container::Avi);
            assert_eq!(reading.stream, None);
            reading.format.map(|f| f.value)
        };
        assert_eq!(
            read_avi(avi(&chunk(b"IDIT", b"Mon Mar 10 15:04:43 2003\n\0"))).as_deref(),
            Some("2003-03-10 15:04:43")
        );
        let slash = read_avi(avi(&chunk(b"IDIT", b"2005/08/15 12:34:56\n\0"))).unwrap();
        assert_eq!(slash, "2005-08-15 12:34:56\n");
        // That value cannot be written later, as ffmpeg could not either.
        assert!(time::parse(&slash).is_err());
        let mut tags = 0x13u16.to_le_bytes().to_vec();
        tags.extend_from_slice(&20u16.to_le_bytes());
        tags.extend_from_slice(b"2008:07:04 10:20:30\0");
        let nikon = list(b"ncdt", &chunk(b"nctg", &tags));
        assert_eq!(
            read_avi(avi(&nikon)).as_deref(),
            Some("2008-07-04 10:20:30")
        );
        // ICRD is `date`, not creation_time.
        assert_eq!(read_avi(avi(&[])), None);
        // Cut off before movi: no error.
        let cut = avi(&[]);
        assert_eq!(read_avi(cut[..60].to_vec()), None);
    }

    #[test]
    fn carries_needs_the_format_value_and_compares_seconds() {
        let found = |value: &str| {
            Some(Found {
                value: value.into(),
                source: "test".into(),
            })
        };
        let reading = Reading {
            container: Container::Mp4,
            format: found("2021-06-15T08:30:00.000000Z"),
            stream: found("2021-06-15T08:30:00.000000Z"),
            warning: None,
        };
        carries(&reading, "2021-06-15T08:30:00.500000Z").unwrap();
        carries(&reading, "2021-06-15 15:30:00+0700").unwrap();
        assert!(carries(&reading, "2026-11-24T12:00:00Z").is_err());
        let stream_differs = Reading {
            stream: found("2020-01-01T00:00:00.000000Z"),
            ..reading.clone()
        };
        assert!(carries(&stream_differs, TAKEN).is_err());
        let no_format = Reading {
            format: None,
            ..reading
        };
        assert!(carries(&no_format, TAKEN).is_err());
    }
}
