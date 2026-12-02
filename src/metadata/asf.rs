//! ASF (WMV, WMA): the Creation Date of the File Properties Object, at format level only.
//! The ASF specification (revision 01.20.03, section 3.2) defines it as a FILETIME: 100 ns
//! units since 1601-01-01 UTC, invalid when the Broadcast flag is set. This reader follows
//! the specification; unlike the other containers it has no ffprobe parity check
//! (docs/video-metadata.md).
use super::{Error, Found, time};
use std::{
    fs::File,
    io::{BufReader, ErrorKind, Read, Seek, SeekFrom},
    path::Path,
};

/// `75B22630-668E-11CF-A6D9-00AA0062CE6C`, the Header Object, in its on-disk byte order.
const HEADER: [u8; 16] = [
    0x30, 0x26, 0xB2, 0x75, 0x8E, 0x66, 0xCF, 0x11, 0xA6, 0xD9, 0x00, 0xAA, 0x00, 0x62, 0xCE, 0x6C,
];
/// `8CABDCA1-A947-11CF-8EE4-00C00C205365`, the File Properties Object.
const FILE_PROPERTIES: [u8; 16] = [
    0xA1, 0xDC, 0xAB, 0x8C, 0x47, 0xA9, 0xCF, 0x11, 0x8E, 0xE4, 0x00, 0xC0, 0x0C, 0x20, 0x53, 0x65,
];
/// Object GUID and size.
const OBJECT_HEADER: u64 = 24;
/// The Header Object's own fields before its first child: object header, a count and two
/// reserved bytes.
const HEADER_FIELDS: u64 = OBJECT_HEADER + 6;
/// The File Properties Object's fixed size.
const FILE_PROPERTIES_LEN: u64 = 104;
/// Seconds between 1601-01-01 and 1970-01-01.
const EPOCH_1601: i64 = 11_644_473_600;
/// Flags bit 0: the file is being broadcast and its dates are not valid.
const BROADCAST: u32 = 1;

pub fn sniff(head: &[u8]) -> bool {
    head.starts_with(&HEADER)
}

/// The format value. A file cut off in its header gives none.
pub fn read(path: &Path) -> Result<Option<Found>, Error> {
    let file = File::open(path).map_err(Error::io)?;
    let len = file.metadata().map_err(Error::io)?.len();
    match find(&mut BufReader::new(file), len) {
        Ok(found) => Ok(found),
        Err(e) if e.kind() == ErrorKind::UnexpectedEof => Ok(None),
        Err(e) => Err(Error::io(e)),
    }
}

fn find(f: &mut (impl Read + Seek), len: u64) -> std::io::Result<Option<Found>> {
    let mut head = [0u8; HEADER_FIELDS as usize];
    f.read_exact(&mut head)?;
    if head[..16] != HEADER {
        return Ok(None);
    }
    let end = u64_at(&head, 16).min(len);
    let mut pos = HEADER_FIELDS;
    while pos + OBJECT_HEADER <= end {
        f.seek(SeekFrom::Start(pos))?;
        let mut object = [0u8; FILE_PROPERTIES_LEN as usize];
        f.read_exact(&mut object[..OBJECT_HEADER as usize])?;
        let size = u64_at(&object, 16);
        if size < OBJECT_HEADER {
            return Ok(None); // A broken size would loop forever.
        }
        if object[..16] == FILE_PROPERTIES && size >= FILE_PROPERTIES_LEN {
            f.read_exact(&mut object[OBJECT_HEADER as usize..])?;
            return Ok(creation(&object));
        }
        pos = pos.saturating_add(size);
    }
    Ok(None)
}

/// The Creation Date of a whole File Properties Object: after the object header come the
/// File ID (16 bytes) and File Size (8), then the date; Flags sit at offset 88.
fn creation(object: &[u8]) -> Option<Found> {
    let raw = u64_at(object, 48);
    let flags = u32::from_le_bytes(object[88..92].try_into().unwrap());
    if raw == 0 || flags & BROADCAST != 0 {
        return None;
    }
    // FILETIME counts 100 ns; MP4 keeps whole seconds, so the fraction is dropped here.
    let seconds = i64::try_from(raw / 10_000_000).ok()? - EPOCH_1601;
    let value = time::ffmpeg_timestamp(seconds.checked_mul(1_000_000)?)?;
    Some(Found {
        value,
        source: format!("File Properties creation={raw}"),
    })
}

fn u64_at(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// 2024-05-06 07:08:09 UTC as a FILETIME.
    pub const FILETIME: u64 = (1_714_979_289 + EPOCH_1601 as u64) * 10_000_000;

    fn object(guid: &[u8; 16], body: &[u8]) -> Vec<u8> {
        let mut out = guid.to_vec();
        out.extend_from_slice(&((body.len() as u64) + OBJECT_HEADER).to_le_bytes());
        out.extend_from_slice(body);
        out
    }
    fn file_properties(created: u64, flags: u32) -> Vec<u8> {
        let mut body = vec![0x11u8; (FILE_PROPERTIES_LEN - OBJECT_HEADER) as usize];
        body[24..32].copy_from_slice(&created.to_le_bytes());
        body[64..68].copy_from_slice(&flags.to_le_bytes());
        object(&FILE_PROPERTIES, &body)
    }
    /// A Header Object holding `children`, followed by a little data.
    pub fn asf(children: &[Vec<u8>]) -> Vec<u8> {
        let mut body = (children.len() as u32).to_le_bytes().to_vec();
        body.extend_from_slice(&[1, 2]);
        for child in children {
            body.extend_from_slice(child);
        }
        let mut out = object(&HEADER, &body);
        out.extend_from_slice(&[0u8; 64]);
        out
    }
    /// A typical WMV header: another object first, then File Properties (seekable).
    pub fn wmv(created: u64) -> Vec<u8> {
        asf(&[object(&[7u8; 16], &[0u8; 40]), file_properties(created, 2)])
    }
    fn read_bytes(bytes: &[u8]) -> Option<Found> {
        let mut cursor = std::io::Cursor::new(bytes);
        find(&mut cursor, bytes.len() as u64).unwrap()
    }

    #[test]
    fn reads_the_creation_date_as_whole_seconds() {
        let bytes = wmv(FILETIME + 1_234_567);
        assert!(sniff(&bytes));
        let found = read_bytes(&bytes).unwrap();
        assert_eq!(found.value, "2024-05-06T07:08:09.000000Z");
        assert!(found.source.starts_with("File Properties creation="));
    }

    #[test]
    fn no_date_when_unset_broadcast_missing_or_broken() {
        assert_eq!(read_bytes(&asf(&[file_properties(0, 2)])), None);
        assert_eq!(read_bytes(&asf(&[file_properties(FILETIME, 3)])), None);
        assert_eq!(read_bytes(&asf(&[object(&[7u8; 16], &[0u8; 8])])), None);
        // A child whose size is below its own header ends the walk instead of looping.
        let mut broken = asf(&[file_properties(FILETIME, 2)]);
        broken[HEADER_FIELDS as usize + 16..HEADER_FIELDS as usize + 24]
            .copy_from_slice(&3u64.to_le_bytes());
        assert_eq!(read_bytes(&broken), None);
        // Cut off inside File Properties.
        let whole = asf(&[file_properties(FILETIME, 2)]);
        let mut cursor = std::io::Cursor::new(&whole[..60]);
        assert_eq!(
            find(&mut cursor, whole.len() as u64).unwrap_err().kind(),
            ErrorKind::UnexpectedEof
        );
        assert!(!sniff(b"RIFF....AVI "));
    }
}
