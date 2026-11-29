//! Timestamps as FFmpeg prints and parses them, so a value read here is the text ffprobe
//! printed and a value written means what `ffmpeg -metadata creation_time=…` made of it.
use chrono::{DateTime, Local, NaiveDate, TimeZone};

/// Seconds between 1904-01-01 (the QuickTime/ISO BMFF epoch) and 1970-01-01.
pub const EPOCH_1904: i64 = 2_082_844_800;
/// Microseconds between 1970-01-01 and 2001-01-01 (the Matroska `DateUTC` epoch).
pub const EPOCH_2001_US: i64 = 978_307_200_000_000;
/// 3000-12-31 23:59:59 UTC, the last second the Windows CRT `gmtime` of FFmpeg's mingw
/// builds converts.
const LAST_GMTIME: i64 = 32_535_215_999;

/// `avpriv_dict_set_timestamp`: `%Y-%m-%dT%H:%M:%S.%06dZ` from microseconds since 1970.
/// `None` where `gmtime` fails on Windows, so ffprobe prints no tag: before 1970 or after
/// 3000 (checked with fixtures, see docs/video-metadata.md).
pub fn ffmpeg_timestamp(us: i64) -> Option<String> {
    let secs = us / 1_000_000; // C division truncates toward zero, as Rust's does.
    let frac = us % 1_000_000;
    if !(0..=LAST_GMTIME).contains(&secs) {
        return None;
    }
    let time = DateTime::from_timestamp(secs, 0)?;
    Some(format!("{}.{frac:06}Z", time.format("%Y-%m-%dT%H:%M:%S")))
}

/// `mov_metadata_creation_time`: a raw `mvhd`/`mdhd` value as ffprobe prints it. Zero means
/// "not set"; values below the 1904 offset are taken as Unix time (written by buggy muxers).
pub fn mov_time(raw: u64) -> Option<String> {
    let mut time = raw as i64; // FFmpeg keeps it in an int64_t.
    if time == 0 {
        return None;
    }
    if time >= EPOCH_1904 {
        time -= EPOCH_1904;
    }
    // FFmpeg drops a value it cannot hold in microseconds ("not representable").
    ffmpeg_timestamp(time.checked_mul(1_000_000)?)
}

/// Unix seconds of a `creation_time` value the way ffmpeg's `av_parse_time` reads it for
/// `-metadata creation_time=…`: `YYYY-MM-DD[T| ]HH:MM:SS[.fraction][Z|±HH[:MM]]`, the
/// fraction truncated, no zone meaning local time. Anything else, trailing text included,
/// is an error (ffmpeg then writes no date at all).
pub fn parse(value: &str) -> Result<i64, String> {
    let error = || format!("the recording date {value:?} is not a date and time ffmpeg accepts");
    let bytes = value.as_bytes();
    let number = |from: usize, len: usize| -> Option<u32> {
        let part = value.get(from..from + len)?;
        part.bytes()
            .all(|c| c.is_ascii_digit())
            .then(|| part.parse().ok())?
    };
    if bytes.len() < 19
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || !matches!(bytes[10], b'T' | b't' | b' ')
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return Err(error());
    }
    let field = |from, len| number(from, len).ok_or_else(error);
    let (year, month, day) = (field(0, 4)?, field(5, 2)?, field(8, 2)?);
    let (hour, minute, second) = (field(11, 2)?, field(14, 2)?, field(17, 2)?);
    let mut at = 19;
    if bytes.get(at) == Some(&b'.') {
        at += 1;
        while bytes.get(at).is_some_and(u8::is_ascii_digit) {
            at += 1;
        }
    }
    let naive = NaiveDate::from_ymd_opt(year as i32, month, day)
        .and_then(|date| date.and_hms_opt(hour, minute, second))
        .ok_or_else(error)?;
    let rest = &value[at..];
    match rest.as_bytes().first() {
        Some(b'Z' | b'z') if rest.len() == 1 => Ok(naive.and_utc().timestamp()),
        Some(sign @ (b'+' | b'-')) => {
            let digits: String = rest[1..].chars().filter(|c| *c != ':').collect();
            if !(digits.len() == 2 || digits.len() == 4)
                || !digits.bytes().all(|c| c.is_ascii_digit())
            {
                return Err(error());
            }
            let hours: i64 = digits[..2].parse().map_err(|_| error())?;
            let minutes: i64 = digits
                .get(2..)
                .filter(|m| !m.is_empty())
                .map_or(Ok(0), |m| m.parse().map_err(|_| error()))?;
            let offset = (hours * 3600 + minutes * 60) * if *sign == b'+' { 1 } else { -1 };
            Ok(naive.and_utc().timestamp() - offset)
        }
        None => Local
            .from_local_datetime(&naive)
            .earliest()
            .map(|time| time.timestamp())
            .ok_or_else(error),
        _ => Err(error()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mov_times_follow_ffmpeg() {
        assert_eq!(mov_time(0), None);
        assert_eq!(
            mov_time(3_706_590_600).as_deref(),
            Some("2021-06-15T08:30:00.000000Z")
        );
        // Below the 1904 offset: read as Unix time.
        assert_eq!(mov_time(1).as_deref(), Some("1970-01-01T00:00:01.000000Z"));
        assert_eq!(
            mov_time(1_623_745_800).as_deref(),
            Some("2021-06-15T08:30:00.000000Z")
        );
        assert_eq!(mov_time(u64::MAX), None); // -1 s: gmtime fails on Windows.
        assert_eq!(
            mov_time(u32::MAX as u64).as_deref(),
            Some("2040-02-06T06:28:15.000000Z")
        );
        assert_eq!(
            mov_time(4_607_452_800).as_deref(),
            Some("2050-01-01T00:00:00.000000Z")
        );
        // After 3000, and too large for microseconds: no tag.
        assert_eq!(mov_time((3500 - 1904) * 31_556_952_u64), None);
        assert_eq!(mov_time(i64::MAX as u64), None);
    }
    #[test]
    fn timestamps_keep_microseconds_and_refuse_what_gmtime_refuses() {
        assert_eq!(
            ffmpeg_timestamp(1_623_745_800_123_456).as_deref(),
            Some("2021-06-15T08:30:00.123456Z")
        );
        assert_eq!(
            ffmpeg_timestamp(EPOCH_2001_US).as_deref(),
            Some("2001-01-01T00:00:00.000000Z")
        );
        assert_eq!(ffmpeg_timestamp(-1_000_000), None);
        assert!(ffmpeg_timestamp(LAST_GMTIME * 1_000_000).is_some());
        assert_eq!(ffmpeg_timestamp((LAST_GMTIME + 1) * 1_000_000), None);
    }
    #[test]
    fn parse_matches_av_parse_time() {
        assert_eq!(parse("2021-06-15T08:30:00.000000Z"), Ok(1_623_745_800));
        assert_eq!(parse("2021-06-15T08:30:00.9Z"), Ok(1_623_745_800)); // Truncated.
        assert_eq!(parse("2021-06-15t08:30:00z"), Ok(1_623_745_800));
        assert_eq!(parse("2021-06-15 15:30:00+0700"), Ok(1_623_745_800));
        assert_eq!(parse("2021-06-15T15:30:00+07:00"), Ok(1_623_745_800));
        assert_eq!(parse("2021-06-15T15:30:00+07"), Ok(1_623_745_800));
        assert_eq!(parse("2021-06-15T01:30:00-07:00"), Ok(1_623_745_800));
        // No zone: local time, as ffmpeg's mktime.
        let local = Local
            .from_local_datetime(
                &NaiveDate::from_ymd_opt(2003, 3, 10)
                    .unwrap()
                    .and_hms_opt(15, 4, 43)
                    .unwrap(),
            )
            .earliest()
            .unwrap()
            .timestamp();
        assert_eq!(parse("2003-03-10 15:04:43"), Ok(local));
        for bad in [
            "2005-08-15 12:34:56\n", // AVI IDIT copied verbatim, trailing newline.
            "2005-08-15",
            "Mon Mar 10 15:04:43 2003",
            "2021-02-30T00:00:00Z",
            "2021-06-15T08:30:00+7",
            "2021-06-15T08:30:00Zjunk",
            "２０２１-06-15T08:30:00Z",
            "",
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
    }
}
