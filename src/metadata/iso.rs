//! ISO BMFF and QuickTime (mp4, mov, m4v, 3gp): read `creation_time` like FFmpeg's mov
//! demuxer, and patch the fixed-size time fields of `mvhd`, every `tkhd` and every `mdhd`
//! in place, which is what FFmpeg's MP4 muxer writes for `-metadata creation_time=…`.
use super::{Error, Found, time};
use std::{
    fs::{File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::Path,
};

/// Largest `moov` read into memory. HandBrake and phone videos have a few KB to a few MB.
const MAX_MOOV: u64 = 256 << 20;
/// Top-level box types that mark a file as ISO BMFF or QuickTime.
const TOP: [&[u8; 4]; 9] = [
    b"ftyp", b"moov", b"mdat", b"free", b"skip", b"wide", b"pnot", b"uuid", b"styp",
];

/// How damaged boxes are handled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// A source: tolerate what FFmpeg tolerates. A child larger than its parent is cut at
    /// the parent's end, a box smaller than its header ends the list, a short time box is
    /// skipped.
    Source,
    /// The encode about to be patched: every box must be well formed.
    Encode,
}

#[derive(Debug, Clone, Copy)]
struct Bx {
    kind: [u8; 4],
    body: u64,
    end: u64,
}

enum Header {
    /// No further box fits in the parent (or, for a source, the next one is invalid).
    End,
    Box(Bx),
    Bad(String),
}

/// The box header at `pos` within `[pos, limit)`. `h` holds the next 16 bytes, or what is
/// left of the parent.
fn header(h: &[u8], pos: u64, limit: u64, mode: Mode) -> Header {
    if limit.saturating_sub(pos) < 8 || h.len() < 8 {
        return Header::End;
    }
    let size32 = u64::from(u32::from_be_bytes(h[0..4].try_into().unwrap()));
    let kind: [u8; 4] = h[4..8].try_into().unwrap();
    let bad = |message: String| match mode {
        Mode::Source => Header::End,
        Mode::Encode => Header::Bad(message),
    };
    let (size, head) = match size32 {
        0 => (limit - pos, 8),
        1 if h.len() < 16 || limit - pos < 16 => {
            return bad(format!(
                "the 64-bit size of {} at {pos} is cut off",
                name(&kind)
            ));
        }
        1 => (u64::from_be_bytes(h[8..16].try_into().unwrap()), 16),
        size => (size, 8),
    };
    if size < head {
        return bad(format!(
            "box {} at {pos} has the invalid size {size}",
            name(&kind)
        ));
    }
    let end = match pos.checked_add(size) {
        Some(end) if end <= limit => end,
        _ if mode == Mode::Source => limit, // FFmpeg cuts it at the parent's end.
        _ => {
            return Header::Bad(format!(
                "box {} at {pos} has size {size} and runs past its parent (ends at {limit})",
                name(&kind)
            ));
        }
    };
    Header::Box(Bx {
        kind,
        body: pos + head,
        end,
    })
}

fn name(kind: &[u8; 4]) -> String {
    kind.iter()
        .map(|&c| {
            if c.is_ascii_graphic() || c == b' ' {
                c as char
            } else {
                '?'
            }
        })
        .collect()
}

/// The child boxes of `[from, to)` in `buf`.
fn children(buf: &[u8], from: u64, to: u64, mode: Mode) -> Result<Vec<Bx>, Error> {
    let mut out = Vec::new();
    let mut pos = from;
    loop {
        let window = &buf[pos as usize..(to as usize).min(pos as usize + 16)];
        match header(window, pos, to, mode) {
            Header::End => return Ok(out),
            Header::Bad(message) => return Err(Error::damaged(message)),
            Header::Box(b) => {
                pos = b.end;
                out.push(b);
            }
        }
    }
}

/// Whether a file starting with `head` is ISO BMFF or QuickTime.
pub fn sniff(head: &[u8]) -> bool {
    head.len() >= 8 && TOP.iter().any(|t| &head[4..8] == *t)
}

fn read_up_to(file: &mut File, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match file.read(&mut buf[n..])? {
            0 => break,
            k => n += k,
        }
    }
    Ok(n)
}

/// The first top-level `moov` (FFmpeg skips later ones) and its file offset.
fn find_moov(file: &mut File, mode: Mode) -> Result<(u64, Vec<u8>), Error> {
    let len = file.metadata().map_err(Error::io)?.len();
    let mut pos = 0u64;
    let mut h = [0u8; 16];
    loop {
        file.seek(SeekFrom::Start(pos)).map_err(Error::io)?;
        let n = read_up_to(file, &mut h).map_err(Error::io)?;
        let b = match header(&h[..n], pos, len, mode) {
            Header::Box(b) => b,
            Header::End => {
                return Err(Error::damaged("there is no moov box (not a complete MP4)"));
            }
            Header::Bad(message) => {
                return Err(Error::damaged(format!(
                    "there is no moov box before a damaged top-level box: {message}"
                )));
            }
        };
        if &b.kind == b"moov" {
            let start = pos;
            let size = b.end - start;
            if size > MAX_MOOV {
                return Err(Error::unwritable(format!(
                    "the moov box has {size} bytes, more than the {MAX_MOOV} the app reads"
                )));
            }
            let mut buf = vec![0u8; size as usize];
            file.seek(SeekFrom::Start(start)).map_err(Error::io)?;
            file.read_exact(&mut buf).map_err(Error::io)?;
            return Ok((start, buf));
        }
        pos = b.end;
    }
}

/// A creation/modification pair of `mvhd`, `tkhd` or `mdhd`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimeField {
    pub kind: &'static str,
    pub version: u8,
    /// File offset of the creation time; the modification time follows it.
    pub offset: u64,
    pub creation: u64,
    pub modification: u64,
}
impl TimeField {
    fn bytes(&self, raw: u64) -> Vec<u8> {
        if self.version == 1 {
            [raw.to_be_bytes(), raw.to_be_bytes()].concat()
        } else {
            let raw = raw as u32;
            [raw.to_be_bytes(), raw.to_be_bytes()].concat()
        }
    }
}

fn time_field(buf: &[u8], b: &Bx, base: u64, kind: &'static str) -> Result<TimeField, String> {
    let body = &buf[b.body as usize..b.end as usize];
    let version = *body.first().ok_or(format!("{kind} is empty"))?;
    let (creation, modification) = match version {
        1 if body.len() >= 20 => (
            u64::from_be_bytes(body[4..12].try_into().unwrap()),
            u64::from_be_bytes(body[12..20].try_into().unwrap()),
        ),
        0 if body.len() >= 12 => (
            u64::from(u32::from_be_bytes(body[4..8].try_into().unwrap())),
            u64::from(u32::from_be_bytes(body[8..12].try_into().unwrap())),
        ),
        v => {
            return Err(format!(
                "{kind} version {v} with {} bytes is not supported",
                body.len()
            ));
        }
    };
    Ok(TimeField {
        kind,
        version,
        offset: base + b.body + 4,
        creation,
        modification,
    })
}

struct Track {
    handler: Option<[u8; 4]>,
    /// The stream's `creation_time`, as FFmpeg's metadata holds it after the `trak`.
    tag: Option<Found>,
}

/// Everything the reader and the patch need from `moov`.
pub struct Moov {
    pub fields: Vec<TimeField>,
    format: Option<Found>,
    tracks: Vec<Track>,
    /// An mdta key named `creation_time` (in `moov` or a track): FFmpeg prints it instead of
    /// the binary time, so a patched `mvhd` would not show.
    pub hidden: bool,
    /// A compressed `moov` (`cmov`, old QuickTime), which is not read.
    pub compressed: bool,
    pub offset: u64,
}

impl Moov {
    pub fn load(path: &Path, mode: Mode) -> Result<Moov, Error> {
        let mut file = File::open(path).map_err(Error::io)?;
        let (offset, buf) = find_moov(&mut file, mode)?;
        let mut moov = Moov {
            fields: vec![],
            format: None,
            tracks: vec![],
            hidden: false,
            compressed: false,
            offset,
        };
        let Header::Box(top) = header(&buf, 0, buf.len() as u64, Mode::Source) else {
            return Err(Error::damaged("the moov box is damaged"));
        };
        for b in children(&buf, top.body, top.end, mode)? {
            match &b.kind {
                b"mvhd" => {
                    if let Some(field) = moov.time(&buf, &b, "mvhd", mode)? {
                        if let Some(value) = time::mov_time(field.creation) {
                            let source =
                                format!("mvhd v{} creation={}", field.version, field.creation);
                            moov.format = Some(Found { value, source });
                        }
                        moov.fields.push(field);
                    }
                }
                b"trak" => moov.trak(&buf, &b, mode)?,
                b"udta" => {
                    for c in children(&buf, b.body, b.end, mode)? {
                        if &c.kind == b"meta" {
                            moov.meta(&buf, &c, None, mode)?;
                        }
                    }
                }
                b"meta" => moov.meta(&buf, &b, None, mode)?,
                b"cmov" if mode == Mode::Encode => {
                    return Err(Error::unwritable("the encode has a compressed moov (cmov)"));
                }
                b"cmov" => moov.compressed = true,
                _ => {}
            }
        }
        Ok(moov)
    }

    /// A time box: an error for an encode, skipped in a source.
    fn time(
        &self,
        buf: &[u8],
        b: &Bx,
        kind: &'static str,
        mode: Mode,
    ) -> Result<Option<TimeField>, Error> {
        match (time_field(buf, b, self.offset, kind), mode) {
            (Ok(field), _) => Ok(Some(field)),
            (Err(_), Mode::Source) => Ok(None),
            (Err(message), Mode::Encode) => Err(Error::damaged(message)),
        }
    }

    fn trak(&mut self, buf: &[u8], t: &Bx, mode: Mode) -> Result<(), Error> {
        let index = self.tracks.len();
        self.tracks.push(Track {
            handler: None,
            tag: None,
        });
        for b in children(buf, t.body, t.end, mode)? {
            match &b.kind {
                // tkhd times are not shown by FFmpeg, but its muxer writes them too.
                b"tkhd" => {
                    if let Some(field) = self.time(buf, &b, "tkhd", mode)? {
                        self.fields.push(field);
                    }
                }
                b"mdia" => {
                    for c in children(buf, b.body, b.end, mode)? {
                        match &c.kind {
                            b"mdhd" => {
                                if let Some(field) = self.time(buf, &c, "mdhd", mode)? {
                                    if let Some(value) = time::mov_time(field.creation) {
                                        let source = format!(
                                            "trak[{index}]/mdhd v{} creation={}",
                                            field.version, field.creation
                                        );
                                        self.tracks[index].tag = Some(Found { value, source });
                                    }
                                    self.fields.push(field);
                                }
                            }
                            b"hdlr" => {
                                let body = &buf[c.body as usize..c.end as usize];
                                if body.len() >= 12 {
                                    self.tracks[index].handler =
                                        Some(body[8..12].try_into().unwrap());
                                }
                            }
                            _ => {}
                        }
                    }
                }
                b"udta" => {
                    for c in children(buf, b.body, b.end, mode)? {
                        if &c.kind == b"meta" {
                            self.meta(buf, &c, Some(index), mode)?;
                        }
                    }
                }
                b"meta" => self.meta(buf, &b, Some(index), mode)?,
                _ => {}
            }
        }
        Ok(())
    }

    /// `mov_read_meta`: look for `hdlr` 4 bytes at a time (the box is a full box in MP4 and
    /// a plain one in QuickTime), then read `keys` and `ilst`. An mdta key named
    /// `creation_time` replaces the value from `mvhd`/`mdhd`, as in FFmpeg. Apple's
    /// `com.apple.quicktime.creationdate` is a different tag and is not used.
    fn meta(&mut self, buf: &[u8], b: &Bx, track: Option<usize>, mode: Mode) -> Result<(), Error> {
        let mut p = b.body;
        let start = loop {
            if p + 8 > b.end {
                return Ok(());
            }
            if &buf[p as usize + 4..p as usize + 8] == b"hdlr" {
                break p;
            }
            p += 4;
        };
        let mut keys: Vec<String> = vec![];
        for c in children(buf, start, b.end, mode)? {
            let body = &buf[c.body as usize..c.end as usize];
            match &c.kind {
                b"keys" if body.len() >= 8 => {
                    let count = u32::from_be_bytes(body[4..8].try_into().unwrap());
                    let mut q = 8usize;
                    keys.push(String::new()); // Key indexes start at 1.
                    for _ in 0..count {
                        if q + 8 > body.len() {
                            break;
                        }
                        let size = u32::from_be_bytes(body[q..q + 4].try_into().unwrap()) as usize;
                        if size < 8 || q + size > body.len() {
                            break;
                        }
                        keys.push(String::from_utf8_lossy(&body[q + 8..q + size]).into_owned());
                        q += size;
                    }
                }
                b"ilst" => {
                    for item in children(buf, c.body, c.end, mode)? {
                        let index = u32::from_be_bytes(item.kind) as usize;
                        let Some(key) = keys.get(index).filter(|_| index > 0) else {
                            continue;
                        };
                        if !key.eq_ignore_ascii_case("creation_time") {
                            continue;
                        }
                        let Some(value) = data_string(&buf[item.body as usize..item.end as usize])
                        else {
                            continue;
                        };
                        self.hidden = true;
                        let at = track.map_or(String::new(), |t| format!("trak[{t}]/"));
                        let source = format!("{at}meta/keys[{index}] {key:?} (string)");
                        let found = Some(Found { value, source });
                        match track {
                            None => self.format = found,
                            Some(t) => self.tracks[t].tag = found,
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// The format value and the first video track's value, as ffprobe shows them.
    pub fn reading(self) -> (Option<Found>, Option<Found>) {
        let stream = self
            .tracks
            .into_iter()
            .find(|t| t.handler == Some(*b"vide"))
            .and_then(|t| t.tag);
        (self.format, stream)
    }
}

/// The text of an `ilst` item's `data` atom of well-known type 1 (UTF-8), up to the first
/// NUL like FFmpeg's C string.
fn data_string(item: &[u8]) -> Option<String> {
    if item.len() < 16 || &item[4..8] != b"data" {
        return None;
    }
    let size = (u32::from_be_bytes(item[0..4].try_into().unwrap()) as usize).min(item.len());
    let kind = u32::from_be_bytes(item[8..12].try_into().unwrap());
    if kind != 1 || size < 16 {
        return None;
    }
    let raw = &item[16..size];
    let raw = raw.split(|&c| c == 0).next().unwrap_or(raw);
    Some(String::from_utf8_lossy(raw).into_owned())
}

/// The encode must be a complete ISO BMFF file: it starts with `ftyp`, its top-level boxes
/// cover the file exactly (a cut-off `mdat` or `moov` fails), and it has one `moov` and an
/// `mdat`.
fn check_top_level(path: &Path) -> Result<(), Error> {
    let mut file = File::open(path).map_err(Error::io)?;
    let len = file.metadata().map_err(Error::io)?.len();
    let (mut pos, mut moov, mut mdat, mut first) = (0u64, 0, 0, None);
    let mut h = [0u8; 16];
    while pos < len {
        file.seek(SeekFrom::Start(pos)).map_err(Error::io)?;
        let n = read_up_to(&mut file, &mut h).map_err(Error::io)?;
        let b = match header(&h[..n], pos, len, Mode::Encode) {
            Header::Box(b) => b,
            Header::End => {
                return Err(Error::damaged(format!(
                    "the file ends with {} bytes that are not a box",
                    len - pos
                )));
            }
            Header::Bad(message) => return Err(Error::damaged(message)),
        };
        first.get_or_insert(b.kind);
        moov += usize::from(&b.kind == b"moov");
        mdat += usize::from(&b.kind == b"mdat");
        pos = b.end;
    }
    if first != Some(*b"ftyp") {
        return Err(Error::damaged(
            "the file does not start with ftyp (not an MP4)",
        ));
    }
    if moov != 1 || mdat == 0 {
        return Err(Error::damaged(format!(
            "expected one moov and an mdat box, found {moov} moov and {mdat} mdat"
        )));
    }
    Ok(())
}

/// The outcome of a patch, for the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Patched {
    /// The value written, in seconds since 1904.
    pub raw: u64,
    /// Time boxes written: `mvhd`, and `tkhd` and `mdhd` of every track.
    pub boxes: usize,
    /// How many of them held a different value before.
    pub changed: usize,
    pub moov_offset: u64,
}

/// Set the creation and modification time of `mvhd`, every `tkhd` and every `mdhd` to
/// `value`, in place: only the existing 32- or 64-bit fields are overwritten, so the size
/// and every other byte stay as they are, and `moov` keeps its position. Every check runs
/// before the first byte is written, and writing the same value again changes nothing, so
/// an interrupted patch can simply run again.
pub fn patch(path: &Path, value: &str) -> Result<Patched, Error> {
    let unix = time::parse(value).map_err(Error::unwritable)?;
    if unix < 0 {
        // FFmpeg would write it, but reads values below the 1904 offset back as Unix time.
        return Err(Error::unwritable(format!(
            "the recording date {value} is before 1970 and would read back as a different date"
        )));
    }
    let raw = (unix + time::EPOCH_1904) as u64;
    check_top_level(path)?;
    let moov = Moov::load(path, Mode::Encode)?;
    if !moov.fields.iter().any(|f| f.kind == "mvhd") {
        return Err(Error::damaged("the moov box has no mvhd"));
    }
    if moov.hidden {
        return Err(Error::unwritable(
            "the encode has a creation_time metadata key that would hide the restored date",
        ));
    }
    if raw > u64::from(u32::MAX)
        && let Some(field) = moov.fields.iter().find(|f| f.version == 0)
    {
        return Err(Error::unwritable(format!(
            "the recording date {value} is after 2040-02-06 and does not fit the 32-bit {} box",
            field.kind
        )));
    }
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(Error::io)?;
    let len = file.metadata().map_err(Error::io)?.len();
    for field in &moov.fields {
        file.seek(SeekFrom::Start(field.offset))
            .map_err(Error::io)?;
        file.write_all(&field.bytes(raw)).map_err(Error::io)?;
    }
    file.sync_all().map_err(Error::io)?;
    let after = file.metadata().map_err(Error::io)?.len();
    drop(file);
    if after != len {
        return Err(Error::damaged(format!(
            "the file changed size from {len} to {after} bytes while it was patched"
        )));
    }
    // Read back what was written.
    let written = Moov::load(path, Mode::Encode)?;
    let expected = |f: &TimeField| {
        if f.version == 1 {
            raw
        } else {
            raw & 0xFFFF_FFFF
        }
    };
    if written.fields.len() != moov.fields.len()
        || written
            .fields
            .iter()
            .any(|f| f.creation != expected(f) || f.modification != expected(f))
    {
        return Err(Error::damaged(
            "the patched time boxes read back differently",
        ));
    }
    let changed = moov
        .fields
        .iter()
        .filter(|f| f.creation != expected(f) || f.modification != expected(f))
        .count();
    Ok(Patched {
        raw,
        boxes: moov.fields.len(),
        changed,
        moov_offset: moov.offset,
    })
}
