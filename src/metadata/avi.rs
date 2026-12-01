//! AVI: `creation_time` like FFmpeg's avi demuxer, at format level only: an `IDIT` chunk
//! (`avi_metadata_creation_time`) or tag 0x13 of a Nikon `ncdt/nctg` list. `ICRD` in the
//! INFO list becomes `date`, not `creation_time`. AVI streams have no `creation_time`.
use super::{Error, Found};
use std::{
    fs::File,
    io::{BufReader, ErrorKind, Read, Seek, SeekFrom},
    path::Path,
};

pub fn sniff(head: &[u8]) -> bool {
    head.len() >= 12 && &head[0..4] == b"RIFF" && &head[8..12] == b"AVI "
}

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

type Reader = BufReader<File>;

/// The format value. A file cut off in its header gives what was read up to there.
pub fn read(path: &Path) -> Result<Option<Found>, Error> {
    let file = File::open(path).map_err(Error::io)?;
    let len = file.metadata().map_err(Error::io)?.len();
    let mut f = BufReader::new(file);
    let mut found = None;
    match walk(&mut f, 12, len, &mut found) {
        Ok(_) => {}
        Err(e) if e.kind() == ErrorKind::UnexpectedEof => {}
        Err(e) => return Err(Error::io(e)),
    }
    Ok(found)
}

/// The chunks FFmpeg's header loop sees before `movi`: lists are entered (hdrl, strl,
/// odml), INFO holds other tags, ncdt is Nikon metadata. `true` once `movi` is reached.
fn walk(
    f: &mut Reader,
    mut pos: u64,
    end: u64,
    found: &mut Option<Found>,
) -> std::io::Result<bool> {
    while pos + 8 <= end {
        f.seek(SeekFrom::Start(pos))?;
        let mut h = [0u8; 12];
        f.read_exact(&mut h[..8])?;
        let size = u64::from(u32::from_le_bytes(h[4..8].try_into().unwrap()));
        let body = pos + 8;
        match &h[0..4] {
            b"LIST" => {
                f.read_exact(&mut h[8..12])?;
                let list_end = (body + size).min(end);
                match &h[8..12] {
                    b"movi" => return Ok(true),
                    b"INFO" => {}
                    b"ncdt" => nikon(f, body + 4, list_end, found)?,
                    _ => {
                        if walk(f, body + 4, list_end, found)? {
                            return Ok(true);
                        }
                    }
                }
            }
            b"IDIT" => {
                let mut date = vec![0u8; size.min(63) as usize];
                f.read_exact(&mut date)?;
                let text = date.split(|&b| b == 0).next().unwrap_or(&date).to_vec();
                if let Some(value) = idit(&text) {
                    let source = format!("IDIT {:?}", String::from_utf8_lossy(&text));
                    *found = Some(Found { value, source });
                }
            }
            _ => {}
        }
        pos = body + size + (size & 1);
    }
    Ok(false)
}

/// `avi_metadata_creation_time`: `sscanf("%*3s%*[ ]%3s%*[ ]%2d%*[ ]%8s%*[ ]%4d")` printed as
/// `"%.4d-%.2d-%.2d %s"`, else `YYYY/MM/DD…` with the two slashes replaced, verbatim.
fn idit(date: &[u8]) -> Option<String> {
    let mut s = Scan { b: date, i: 0 };
    let parsed = (|| {
        s.whitespace();
        s.word(3)?;
        s.spaces()?;
        s.whitespace();
        let month = s.word(3)?;
        s.spaces()?;
        let day = s.int(2)?;
        s.spaces()?;
        s.whitespace();
        let time = s.word(8)?;
        s.spaces()?;
        let year = s.int(4)?;
        Some((month, day, time, year))
    })();
    if let Some((month, day, time, year)) = parsed {
        let m = MONTHS.iter().position(|m| m.eq_ignore_ascii_case(&month))?;
        return Some(format!("{year:04}-{:02}-{day:02} {time}", m + 1));
    }
    if date.len() > 7 && date[4] == b'/' && date[7] == b'/' {
        let mut d = date.to_vec();
        d[4] = b'-';
        d[7] = b'-';
        return Some(String::from_utf8_lossy(&d).into_owned());
    }
    None
}

/// The parts of `sscanf` that `idit` needs.
struct Scan<'a> {
    b: &'a [u8],
    i: usize,
}
impl Scan<'_> {
    fn whitespace(&mut self) {
        while self.b.get(self.i).is_some_and(|c| c.is_ascii_whitespace()) {
            self.i += 1;
        }
    }
    /// `%Ns`: up to N non-space characters, at least one.
    fn word(&mut self, n: usize) -> Option<String> {
        let start = self.i;
        while self.i - start < n && self.b.get(self.i).is_some_and(|c| !c.is_ascii_whitespace()) {
            self.i += 1;
        }
        (self.i > start).then(|| String::from_utf8_lossy(&self.b[start..self.i]).into_owned())
    }
    /// `%*[ ]`: one or more spaces.
    fn spaces(&mut self) -> Option<()> {
        let start = self.i;
        while self.b.get(self.i) == Some(&b' ') {
            self.i += 1;
        }
        (self.i > start).then_some(())
    }
    /// `%Nd`: optional whitespace and sign, then digits, N characters at most.
    fn int(&mut self, n: usize) -> Option<i64> {
        self.whitespace();
        let start = self.i;
        let mut negative = false;
        if matches!(self.b.get(self.i), Some(b'+' | b'-')) {
            negative = self.b[self.i] == b'-';
            self.i += 1;
        }
        let digits = self.i;
        while self.i - start < n && self.b.get(self.i).is_some_and(u8::is_ascii_digit) {
            self.i += 1;
        }
        if self.i == digits {
            return None;
        }
        let v: i64 = std::str::from_utf8(&self.b[digits..self.i])
            .ok()?
            .parse()
            .ok()?;
        Some(if negative { -v } else { v })
    }
}

/// `avi_read_nikon`: `nctg` entries (tag u16, size u16, little-endian); 0x13 is the date
/// `YYYY:MM:DD HH:MM:SS` with the first two colons turned into dashes.
fn nikon(f: &mut Reader, mut pos: u64, end: u64, found: &mut Option<Found>) -> std::io::Result<()> {
    while pos + 8 <= end {
        f.seek(SeekFrom::Start(pos))?;
        let mut h = [0u8; 8];
        f.read_exact(&mut h)?;
        let size = u64::from(u32::from_le_bytes(h[4..8].try_into().unwrap()));
        if &h[0..4] == b"nctg" {
            let tag_end = (pos + 8 + size).min(end);
            let mut p = pos + 8;
            while p + 4 <= tag_end {
                f.seek(SeekFrom::Start(p))?;
                let mut t = [0u8; 4];
                f.read_exact(&mut t)?;
                let tag = u16::from_le_bytes([t[0], t[1]]);
                let len = u64::from(u16::from_le_bytes([t[2], t[3]])).min(tag_end - p - 4);
                let mut buf = vec![0u8; len.min(63) as usize];
                f.read_exact(&mut buf)?;
                if tag == 0x13 {
                    let mut text = buf.split(|&b| b == 0).next().unwrap_or(&buf).to_vec();
                    if text.len() > 7 && text[4] == b':' && text[7] == b':' {
                        text[4] = b'-';
                        text[7] = b'-';
                    }
                    *found = Some(Found {
                        value: String::from_utf8_lossy(&text).into_owned(),
                        source: "ncdt/nctg tag 0x13".into(),
                    });
                }
                p += 4 + len;
            }
        }
        pos += 8 + size + (size & 1);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::idit;
    #[test]
    fn idit_formats() {
        assert_eq!(
            idit(b"Mon Mar 10 15:04:43 2003\n").as_deref(),
            Some("2003-03-10 15:04:43")
        );
        assert_eq!(
            idit(b"THU OCT 26 16:46:04 2006").as_deref(),
            Some("2006-10-26 16:46:04")
        );
        // Copied verbatim, trailing newline included, as FFmpeg does.
        assert_eq!(
            idit(b"2005/08/15 12:34:56\n").as_deref(),
            Some("2005-08-15 12:34:56\n")
        );
        assert_eq!(idit(b"Thursday"), None);
        assert_eq!(idit(b""), None);
    }
}
