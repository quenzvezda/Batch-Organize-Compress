//! Matroska and WebM: `creation_time` like FFmpeg's matroska demuxer. Format level: the
//! Segment Info `DateUTC` (nanoseconds since 2001), replaced by a global SimpleTag named
//! `creation_time` in any case. Stream level: a SimpleTag that targets the track's UID.
use super::{Error, Found, time};
use std::{
    fs::File,
    io::{BufReader, ErrorKind, Read, Seek, SeekFrom},
    path::Path,
};

const EBML: u32 = 0x1A45_DFA3;
const SEGMENT: u32 = 0x1853_8067;
const SEEK_HEAD: u32 = 0x114D_9B74;
const SEEK: u32 = 0x4DBB;
const SEEK_ID: u32 = 0x53AB;
const SEEK_POSITION: u32 = 0x53AC;
const INFO: u32 = 0x1549_A966;
const DATE_UTC: u32 = 0x4461;
const TRACKS: u32 = 0x1654_AE6B;
const TRACK_ENTRY: u32 = 0xAE;
const TRACK_UID: u32 = 0x73C5;
const TRACK_TYPE: u32 = 0x83;
const TAGS: u32 = 0x1254_C367;
const TAG: u32 = 0x7373;
const TARGETS: u32 = 0x63C0;
const TAG_TRACK_UID: u32 = 0x63C5;
const TAG_EDITION_UID: u32 = 0x63C9;
const TAG_CHAPTER_UID: u32 = 0x63C4;
const TAG_ATTACHMENT_UID: u32 = 0x63C6;
const SIMPLE_TAG: u32 = 0x67C8;
const TAG_NAME: u32 = 0x45A3;
const TAG_STRING: u32 = 0x4487;
const TAG_LANGUAGE: u32 = 0x447A;
const TAG_DEFAULT: u32 = 0x4484;
const CLUSTER: u32 = 0x1F43_B675;
/// Matroska track type of a video track.
const VIDEO: u64 = 1;
/// Largest Info, Tracks, Tags or SeekHead element read into memory.
const MAX_ELEMENT: u64 = 16 << 20;
/// An unknown element size (all data bits of the size set).
const UNKNOWN: u64 = u64::MAX;

pub fn sniff(head: &[u8]) -> bool {
    head.len() >= 4 && u32::from_be_bytes(head[0..4].try_into().unwrap()) == EBML
}

/// An EBML variable-size integer: an element ID keeps its length marker, a size does not.
fn vint(f: &mut impl Read, keep_marker: bool) -> std::io::Result<Option<u64>> {
    let mut first = [0u8; 1];
    if f.read(&mut first)? == 0 {
        return Ok(None);
    }
    let len = first[0].leading_zeros() as usize + 1;
    if len > 8 {
        return Err(std::io::Error::new(
            ErrorKind::InvalidData,
            "invalid EBML number",
        ));
    }
    let data_bits = (1u64 << (8 - len)) - 1;
    let mut value = if keep_marker {
        u64::from(first[0])
    } else {
        u64::from(first[0]) & data_bits
    };
    let mut all_ones = value == data_bits;
    for _ in 1..len {
        let mut b = [0u8; 1];
        f.read_exact(&mut b)?;
        all_ones &= b[0] == 0xFF;
        value = (value << 8) | u64::from(b[0]);
    }
    if !keep_marker && all_ones {
        value = UNKNOWN;
    }
    Ok(Some(value))
}

struct Element {
    id: u32,
    data: u64,
    size: u64,
}

fn element(f: &mut (impl Read + Seek)) -> std::io::Result<Option<Element>> {
    let Some(id) = vint(f, true)? else {
        return Ok(None);
    };
    let Some(size) = vint(f, false)? else {
        return Ok(None);
    };
    let data = f.stream_position()?;
    Ok(Some(Element {
        id: id as u32,
        data,
        size,
    }))
}

/// The body of `e`, cut at the end of the file like FFmpeg reads a cut-off element.
fn bytes(f: &mut (impl Read + Seek), e: &Element) -> std::io::Result<Vec<u8>> {
    if e.size > MAX_ELEMENT {
        return Err(std::io::Error::new(
            ErrorKind::InvalidData,
            "a header element is too large",
        ));
    }
    f.seek(SeekFrom::Start(e.data))?;
    let mut buf = Vec::with_capacity(e.size as usize);
    f.take(e.size).read_to_end(&mut buf)?;
    Ok(buf)
}

/// The child elements of a master element held in memory.
fn kids(buf: &[u8]) -> Vec<(u32, &[u8])> {
    let mut out = vec![];
    let mut cursor = std::io::Cursor::new(buf);
    while let Ok(Some(e)) = element(&mut cursor) {
        let end = e.data.saturating_add(e.size).min(buf.len() as u64);
        out.push((
            e.id,
            &buf[(e.data as usize).min(end as usize)..end as usize],
        ));
        cursor.set_position(end);
    }
    out
}

fn uint(b: &[u8]) -> u64 {
    b.iter().fold(0, |a, &x| (a << 8) | u64::from(x))
}

struct SimpleTag {
    name: String,
    value: String,
    default: bool,
    language: Option<String>,
}

#[derive(Default)]
struct State {
    date: Option<Found>,
    /// (UID, type) of each track.
    tracks: Vec<(u64, u64)>,
    /// (targeted track UID or 0 for a global tag, tag) in file order.
    tags: Vec<(u64, SimpleTag)>,
    /// Start of each level-1 element already read.
    seen: Vec<u64>,
}

/// The format and first video track values. A file cut off in its header gives what was
/// read up to there, as FFmpeg does.
pub fn read(path: &Path) -> Result<(Option<Found>, Option<Found>), Error> {
    let file = File::open(path).map_err(Error::io)?;
    let len = file.metadata().map_err(Error::io)?.len();
    let mut f = BufReader::new(file);
    let mut state = State::default();
    match header(&mut f, len, &mut state) {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::UnexpectedEof => {}
        Err(e) if e.kind() == ErrorKind::InvalidData => {
            return Err(Error::damaged(format!(
                "the Matroska header is damaged: {e}"
            )));
        }
        Err(e) => return Err(Error::io(e)),
    }
    // FFmpeg converts the tags after the whole header, so a tag wins over DateUTC.
    let mut format = state.date.take();
    let video = state
        .tracks
        .iter()
        .find(|(_, kind)| *kind == VIDEO)
        .map(|(uid, _)| *uid);
    let mut stream = None;
    for (uid, tag) in state.tags {
        if !tag.name.eq_ignore_ascii_case("creation_time") {
            continue;
        }
        let undetermined = tag
            .language
            .as_deref()
            .is_none_or(|l| l.is_empty() || l == "und");
        if !(tag.default || undetermined) {
            continue;
        }
        let source = format!("SimpleTag {:?} (target track uid {uid})", tag.name);
        let found = Some(Found {
            value: tag.value,
            source,
        });
        if uid == 0 {
            format = found;
        } else if Some(uid) == video {
            stream = found;
        }
    }
    Ok((format, stream))
}

/// The level-1 elements before the first Cluster, then those the SeekHead points to (Tags
/// are often written after the clusters), like FFmpeg's `matroska_read_header`.
fn header(f: &mut BufReader<File>, len: u64, state: &mut State) -> std::io::Result<()> {
    let ebml = element(f)?.ok_or(ErrorKind::UnexpectedEof)?;
    f.seek(SeekFrom::Start(ebml.data.saturating_add(ebml.size)))?;
    let segment = element(f)?.ok_or(ErrorKind::UnexpectedEof)?;
    if segment.id != SEGMENT {
        return Err(std::io::Error::new(
            ErrorKind::InvalidData,
            "no Segment after the EBML header",
        ));
    }
    let end = if segment.size == UNKNOWN {
        len
    } else {
        segment.data.saturating_add(segment.size).min(len)
    };
    let mut seeks: Vec<u64> = vec![];
    let mut pos = segment.data;
    while pos < end {
        f.seek(SeekFrom::Start(pos))?;
        let Some(e) = element(f)? else { break };
        if e.id == CLUSTER || e.size == UNKNOWN {
            break;
        }
        match e.id {
            SEEK_HEAD => {
                for (id, body) in kids(&bytes(f, &e)?) {
                    if id != SEEK {
                        continue;
                    }
                    let k = kids(body);
                    let target = k
                        .iter()
                        .find(|(i, _)| *i == SEEK_ID)
                        .map(|(_, b)| uint(b) as u32);
                    let at = k
                        .iter()
                        .find(|(i, _)| *i == SEEK_POSITION)
                        .map(|(_, b)| uint(b));
                    if let (Some(target), Some(at)) = (target, at)
                        && matches!(target, INFO | TRACKS | TAGS)
                    {
                        seeks.push(segment.data.saturating_add(at));
                    }
                }
            }
            INFO | TRACKS | TAGS => level1(f, pos, &e, state)?,
            _ => {}
        }
        pos = e.data.saturating_add(e.size);
    }
    for at in seeks {
        if state.seen.contains(&at) || at >= len {
            continue;
        }
        f.seek(SeekFrom::Start(at))?;
        if let Some(e) = element(f)?
            && matches!(e.id, INFO | TRACKS | TAGS)
            && e.size != UNKNOWN
        {
            level1(f, at, &e, state)?;
        }
    }
    Ok(())
}

fn level1(
    f: &mut BufReader<File>,
    start: u64,
    e: &Element,
    state: &mut State,
) -> std::io::Result<()> {
    state.seen.push(start);
    let buf = bytes(f, e)?;
    match e.id {
        INFO => {
            for (id, b) in kids(&buf) {
                if id == DATE_UTC && b.len() == 8 {
                    let ns = i64::from_be_bytes(b.try_into().unwrap());
                    if let Some(value) = time::ffmpeg_timestamp(ns / 1000 + time::EPOCH_2001_US) {
                        let source = format!("Info/DateUTC ns={ns}");
                        state.date = Some(Found { value, source });
                    }
                }
            }
        }
        TRACKS => {
            for (id, b) in kids(&buf) {
                if id != TRACK_ENTRY {
                    continue;
                }
                let k = kids(b);
                let field = |want| {
                    k.iter()
                        .find(|(i, _)| *i == want)
                        .map_or(0, |(_, b)| uint(b))
                };
                state.tracks.push((field(TRACK_UID), field(TRACK_TYPE)));
            }
        }
        TAGS => {
            for (id, b) in kids(&buf) {
                if id != TAG {
                    continue;
                }
                let mut target = 0u64;
                let mut other_target = false;
                let mut simple = vec![];
                for (cid, cb) in kids(b) {
                    match cid {
                        TARGETS => {
                            for (tid, tb) in kids(cb) {
                                match tid {
                                    TAG_TRACK_UID => target = uint(tb),
                                    TAG_EDITION_UID | TAG_CHAPTER_UID | TAG_ATTACHMENT_UID
                                        if uint(tb) != 0 =>
                                    {
                                        other_target = true
                                    }
                                    _ => {}
                                }
                            }
                        }
                        SIMPLE_TAG => {
                            let k = kids(cb);
                            let text = |want: u32| {
                                k.iter().find(|(i, _)| *i == want).map(|(_, b)| {
                                    let b = b.split(|&c| c == 0).next().unwrap_or(b);
                                    String::from_utf8_lossy(b).into_owned()
                                })
                            };
                            if let (Some(name), Some(value)) = (text(TAG_NAME), text(TAG_STRING)) {
                                let default = k
                                    .iter()
                                    .find(|(i, _)| *i == TAG_DEFAULT)
                                    .is_none_or(|(_, b)| uint(b) != 0);
                                simple.push(SimpleTag {
                                    name,
                                    value,
                                    default,
                                    language: text(TAG_LANGUAGE),
                                });
                            }
                        }
                        _ => {}
                    }
                }
                // Chapter, edition and attachment tags are not stream or format metadata.
                if !other_target {
                    state.tags.extend(simple.into_iter().map(|t| (target, t)));
                }
            }
        }
        _ => {}
    }
    Ok(())
}
