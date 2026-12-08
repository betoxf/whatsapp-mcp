//! Times are stored as UTC text (`2026-12-08 09:00:00+00:00`), so they sort
//! and compare correctly as text; they are shown in this computer's zone.

use chrono::{
    DateTime, FixedOffset, Local, LocalResult, NaiveDate, NaiveDateTime, NaiveTime, Offset, TimeZone,
    Utc,
};
use serde::Serializer;

use crate::Error;

/// A time as the database stores it
pub fn db_time(t: DateTime<Utc>) -> String {
    t.format("%Y-%m-%d %H:%M:%S+00:00").to_string()
}

/// Now, as the database stores times
pub fn now_db() -> String {
    db_time(Utc::now())
}

/// An ISO-8601 time from a tool argument, written the way the database stores
/// times. A time with no zone is taken as this computer's local time
/// (Python's `_db_time`, with its error text).
pub fn to_db_time(value: &str, name: &str) -> Result<String, Error> {
    let invalid =
        || Error::Invalid(format!("Invalid date format for '{name}': {value}. Please use ISO-8601 format."));
    let (naive, offset) = parse_iso(value).ok_or_else(invalid)?;
    let utc = match offset {
        Some(off) => off.from_local_datetime(&naive).single().ok_or_else(invalid)?.with_timezone(&Utc),
        None => local_from_naive(&naive).with_timezone(&Utc),
    };
    Ok(db_time(utc))
}

/// A stored time in this computer's time zone; a stored time with no zone is
/// UTC, and one that is not a time gives None (Python's `_local_time`).
pub fn local_time(value: Option<&str>) -> Option<DateTime<Local>> {
    let value = value.filter(|v| !v.is_empty())?;
    let (naive, offset) = parse_iso(value)?;
    let off = offset.unwrap_or_else(|| Utc.fix());
    let at = off.from_local_datetime(&naive).single()?;
    Some(at.with_timezone(&Local))
}

/// A naive local time as Python's `astimezone()` reads it: an ambiguous time is
/// the first of the two, a time skipped by a clock change uses the offset before it.
fn local_from_naive(naive: &NaiveDateTime) -> DateTime<Local> {
    match Local.from_local_datetime(naive) {
        LocalResult::Single(t) => t,
        LocalResult::Ambiguous(a, _) => a,
        LocalResult::None => {
            let before = *naive - chrono::Duration::hours(3);
            let off = Local.offset_from_local_datetime(&before).earliest().map(|o| o.fix());
            let off = off.unwrap_or_else(|| Utc.fix());
            off.from_local_datetime(naive).unwrap().with_timezone(&Local)
        }
    }
}

/// What Python's `datetime.fromisoformat` accepts (3.11): a date, optionally
/// followed by any one separator character and a time, optionally with a zone.
pub(crate) fn parse_iso(s: &str) -> Option<(NaiveDateTime, Option<FixedOffset>)> {
    let (date, rest) = parse_date(s)?;
    let mut chars = rest.chars();
    let Some(_sep) = chars.next() else {
        return Some((date.and_time(NaiveTime::MIN), None));
    };
    let rest = chars.as_str();
    let (time_part, zone) = split_zone(rest);
    let time = parse_time(time_part)?;
    let offset = match zone {
        None => None,
        Some(z) => Some(parse_offset(z)?),
    };
    Some((date.and_time(time), offset))
}

fn digits(s: &str, n: usize) -> Option<u32> {
    let part = s.get(..n)?;
    if part.bytes().all(|b| b.is_ascii_digit()) {
        part.parse().ok()
    } else {
        None
    }
}

fn parse_date(s: &str) -> Option<(NaiveDate, &str)> {
    let year = digits(s, 4)? as i32;
    if s.as_bytes().get(4) == Some(&b'-') {
        let month = digits(s.get(5..)?, 2)?;
        if s.as_bytes().get(7) != Some(&b'-') {
            return None;
        }
        let day = digits(s.get(8..)?, 2)?;
        Some((NaiveDate::from_ymd_opt(year, month, day)?, &s[10..]))
    } else {
        let month = digits(s.get(4..)?, 2)?;
        let day = digits(s.get(6..)?, 2)?;
        Some((NaiveDate::from_ymd_opt(year, month, day)?, &s[8..]))
    }
}

fn split_zone(s: &str) -> (&str, Option<&str>) {
    match s.find(['+', '-', 'Z']) {
        Some(i) => (&s[..i], Some(&s[i..])),
        None => (s, None),
    }
}

/// HH, HH:MM, HH:MM:SS, HH:MM:SS.ffffff, or the same without colons
fn parse_time(s: &str) -> Option<NaiveTime> {
    let (main, frac) = match s.find(['.', ',']) {
        Some(i) => (&s[..i], Some(&s[i + 1..])),
        None => (s, None),
    };
    let compact: String = main.chars().filter(|c| *c != ':').collect();
    let colons = main.len() - compact.len();
    if !(compact.len() == 2 || compact.len() == 4 || compact.len() == 6) {
        return None;
    }
    if colons > 0 && colons != compact.len() / 2 - 1 {
        return None;
    }
    let h = digits(&compact, 2)?;
    let m = if compact.len() >= 4 { digits(&compact[2..], 2)? } else { 0 };
    let sec = if compact.len() == 6 { digits(&compact[4..], 2)? } else { 0 };
    let micros = match frac {
        None => 0,
        Some(f) if compact.len() == 6 && !f.is_empty() && f.bytes().all(|b| b.is_ascii_digit()) => {
            let mut f6: String = f.chars().take(6).collect();
            while f6.len() < 6 {
                f6.push('0');
            }
            f6.parse().ok()?
        }
        Some(_) => return None,
    };
    NaiveTime::from_hms_micro_opt(h, m, sec, micros)
}

/// Z, ±HH, ±HH:MM, ±HHMM, ±HH:MM:SS
fn parse_offset(z: &str) -> Option<FixedOffset> {
    if z == "Z" {
        return Some(Utc.fix());
    }
    let sign = match z.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let t = parse_time(&z[1..])?;
    use chrono::Timelike;
    FixedOffset::east_opt(sign * t.num_seconds_from_midnight() as i32)
}

/// How Python's JSON (pydantic) writes a time: `2026-12-08T02:00:00-06:00`,
/// `Z` for UTC, microseconds only when there are some.
pub(crate) fn json_time(t: &DateTime<Local>) -> String {
    let mut out = t.format("%Y-%m-%dT%H:%M:%S").to_string();
    let micros = t.timestamp_subsec_micros();
    if micros != 0 {
        out += &format!(".{micros:06}");
    }
    let off = t.offset().fix().local_minus_utc();
    if off == 0 {
        out.push('Z');
    } else {
        let a = off.abs();
        let sign = if off < 0 { '-' } else { '+' };
        out += &format!("{sign}{:02}:{:02}", a / 3600, a % 3600 / 60);
        if a % 60 != 0 {
            out += &format!(":{:02}", a % 60);
        }
    }
    out
}

pub(crate) fn ser_time<S: Serializer>(t: &Option<DateTime<Local>>, s: S) -> Result<S::Ok, S::Error> {
    match t {
        Some(t) => s.serialize_str(&json_time(t)),
        None => s.serialize_none(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_what_python_parses() {
        for ok in [
            "2026-12-08",
            "2026-12-08T17:30:00+09:00",
            "2026-12-08 17:30",
            "2026-12-08T17:30:00Z",
            "2026-12-08T17:30:00.5-06:00",
            "20261208T173000",
            "2026-12-08 09:00:00+00:00",
        ] {
            assert!(parse_iso(ok).is_some(), "{ok}");
        }
        for bad in ["yesterday", "2026-13-01", "2026-12-08T25:00", "not a time", ""] {
            assert!(parse_iso(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn tool_times_become_utc_text() {
        assert_eq!(to_db_time("2026-12-08T17:30:00+09:00", "after").unwrap(), "2026-12-08 08:30:00+00:00");
        assert_eq!(to_db_time("2026-12-08T02:30:00-06:00", "before").unwrap(), "2026-12-08 08:30:00+00:00");
        let err = to_db_time("yesterday", "after").unwrap_err().to_string();
        assert_eq!(err, "Invalid date format for 'after': yesterday. Please use ISO-8601 format.");
    }

    #[test]
    fn stored_times_are_utc_when_they_have_no_zone() {
        let t = local_time(Some("2026-12-08 08:00:00")).unwrap();
        assert_eq!(t.timestamp(), 1796716800);
        assert!(local_time(Some("not a time")).is_none());
        assert!(local_time(Some("")).is_none());
    }
}
