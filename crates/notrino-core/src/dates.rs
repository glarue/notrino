//! Note dates: what a file's stat says, and `created`/`updated` values read leniently.

use std::path::Path;
use std::time::SystemTime;

use chrono::{DateTime, FixedOffset, Local, LocalResult, NaiveDate, NaiveDateTime, NaiveTime, TimeDelta, TimeZone, Timelike};

/// What a note's stat says, taken before its bytes are read.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FileMeta {
    pub modified: DateTime<FixedOffset>,
    pub born: Option<DateTime<FixedOffset>>,
    pub ctime_ns: i64,
    pub size: u64,
}

/// The stat values that tell whether a file changed since it was read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    pub mtime_ns: i64,
    pub ctime_ns: i64,
    pub size: u64,
}

fn local(t: SystemTime) -> DateTime<FixedOffset> {
    DateTime::<Local>::from(t).fixed_offset()
}

#[cfg(unix)]
fn ctime_ns(meta: &std::fs::Metadata) -> i64 {
    use std::os::unix::fs::MetadataExt;
    meta.ctime().saturating_mul(1_000_000_000).saturating_add(meta.ctime_nsec())
}

#[cfg(not(unix))]
fn ctime_ns(_: &std::fs::Metadata) -> i64 {
    0
}

impl FileMeta {
    /// `modified` at full precision in the local zone; `born` where the file system keeps it.
    pub fn of(meta: &std::fs::Metadata) -> std::io::Result<FileMeta> {
        Ok(FileMeta {
            modified: local(meta.modified()?),
            born: meta.created().ok().map(local),
            ctime_ns: ctime_ns(meta),
            size: meta.len(),
        })
    }

    pub fn stamp(&self) -> Stamp {
        Stamp { mtime_ns: self.modified.timestamp_nanos_opt().unwrap_or(0), ctime_ns: self.ctime_ns, size: self.size }
    }
}

/// A bare modified time: no birth time, no size.
impl From<DateTime<FixedOffset>> for FileMeta {
    fn from(t: DateTime<FixedOffset>) -> Self {
        FileMeta { modified: t, born: None, ctime_ns: t.timestamp_nanos_opt().unwrap_or(0), size: 0 }
    }
}

/// `parse_lenient_in` the local zone.
pub fn parse_lenient(s: &str) -> Option<DateTime<FixedOffset>> {
    parse_lenient_in(s, &Local)
}

/// A date or date-time as people and apps write it: RFC 3339 (a space for the `T` too), or with no
/// offset (`2026-11-08T09:42`, `2026-11-08 09:42:13`, `2026-11-08`), read as a wall time in `tz`.
pub fn parse_lenient_in<Tz: TimeZone>(s: &str, tz: &Tz) -> Option<DateTime<FixedOffset>> {
    let s = s.trim();
    if let Ok(d) = DateTime::parse_from_rfc3339(s) {
        return Some(d);
    }
    let wall = ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%dT%H:%M", "%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%d %H:%M"]
        .iter()
        .find_map(|f| NaiveDateTime::parse_from_str(s, f).ok())
        .or_else(|| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok().map(|d| d.and_time(NaiveTime::MIN)))?;
    at_wall_time(tz, wall)
}

/// `t` on the clocks of `tz`: of a time that occurs twice, the earlier; a time skipped by a clock
/// change is read one hour later.
fn at_wall_time<Tz: TimeZone>(tz: &Tz, t: NaiveDateTime) -> Option<DateTime<FixedOffset>> {
    let resolve = |t: NaiveDateTime| match tz.from_local_datetime(&t) {
        LocalResult::Single(d) => Some(d.fixed_offset()),
        LocalResult::Ambiguous(a, b) => Some(a.fixed_offset().min(b.fixed_offset())),
        LocalResult::None => None,
    };
    resolve(t).or_else(|| resolve(t.checked_add_signed(TimeDelta::hours(1))?))
}

/// The last `YYYY-MM-DD` in the path (folders and file name) that is a real date, with no digit
/// right before or after it.
pub fn path_date(rel: &Path) -> Option<NaiveDate> {
    let s = rel.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/");
    let b = s.as_bytes();
    let digit = |i: usize| b.get(i).is_some_and(u8::is_ascii_digit);
    let shape = |i: usize| (0..10).all(|k| if k == 4 || k == 7 { b[i + k] == b'-' } else { digit(i + k) });
    (0..b.len().saturating_sub(9))
        .rev()
        .filter(|&i| shape(i) && !(i > 0 && digit(i - 1)) && !digit(i + 10))
        .find_map(|i| NaiveDate::parse_from_str(&s[i..i + 10], "%Y-%m-%d").ok())
}

/// The date of a note with no readable `created`, to the second. With a date in its path, the
/// birth time when it falls on that date, else 00:00 local on it. Without one, the earlier of
/// the birth and modified times: a synced or copied file is born when it lands here.
pub fn fallback_created(rel: &Path, meta: &FileMeta) -> DateTime<FixedOffset> {
    let t = match path_date(rel) {
        Some(d) => match meta.born {
            Some(b) if b.with_timezone(&Local).date_naive() == d => b,
            _ => at_wall_time(&Local, d.and_time(NaiveTime::MIN)).unwrap_or(meta.modified),
        },
        None => meta.born.map_or(meta.modified, |b| b.min(meta.modified)),
    };
    t.with_nanosecond(0).unwrap_or(t)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pst() -> FixedOffset {
        FixedOffset::west_opt(8 * 3600).unwrap()
    }

    #[test]
    fn created_values_obsidian_and_others_write() {
        for (s, want) in [
            ("2026-11-08T09:42:13-08:00", "2026-11-08T09:42:13-08:00"),
            ("2026-11-08 09:42:13-08:00", "2026-11-08T09:42:13-08:00"),
            ("2026-11-08T17:42:13Z", "2026-11-08T17:42:13+00:00"),
            ("2026-11-08T09:42", "2026-11-08T09:42:00-08:00"),
            ("2026-11-08 09:42", "2026-11-08T09:42:00-08:00"),
            ("2026-11-08T09:42:13", "2026-11-08T09:42:13-08:00"),
            (" 2026-11-08 ", "2026-11-08T00:00:00-08:00"),
        ] {
            assert_eq!(parse_lenient_in(s, &pst()).map(|d| d.to_rfc3339()).as_deref(), Some(want), "{s}");
        }
        for s in ["Sunday 8th November 2026", "", "11/08/2026", "2026-13-01"] {
            assert_eq!(parse_lenient_in(s, &pst()), None, "{s}");
        }
    }

    #[test]
    fn the_date_in_a_path_is_the_last_full_date() {
        let d = |y, m, dd| NaiveDate::from_ymd_opt(y, m, dd);
        assert_eq!(path_date(Path::new("2026/11/2026-11-08/0942-x.md")), d(2026, 11, 8));
        assert_eq!(path_date(Path::new("2025-01-01 kickoff/notes 2026-03-02.md")), d(2026, 3, 2));
        for p in ["Inbox/idea.md", "12026-11-08.md", "2026-11-089.md", "2026-02-30.md"] {
            assert_eq!(path_date(Path::new(p)), None, "{p}");
        }
    }

    #[test]
    fn without_created_the_path_date_then_the_birth_time_then_the_modified_time() {
        let born = DateTime::parse_from_rfc3339("2026-11-08T12:00:00Z").unwrap();
        let m = DateTime::parse_from_rfc3339("2026-11-12T12:00:00Z").unwrap();
        let meta = FileMeta { modified: m, born: Some(born), ctime_ns: 0, size: 0 };
        assert_eq!(fallback_created(Path::new("Daily/2026-11-08.md"), &meta), born);
        let c = fallback_created(Path::new("Daily/2026-11-05.md"), &meta).with_timezone(&Local);
        assert_eq!((c.date_naive(), c.time()), (NaiveDate::from_ymd_opt(2026, 11, 5).unwrap(), NaiveTime::MIN));
        assert_eq!(fallback_created(Path::new("Inbox/idea.md"), &meta), born);
        assert_eq!(fallback_created(Path::new("Inbox/idea.md"), &FileMeta { born: None, ..meta }), m);
    }

    #[test]
    fn a_copy_born_after_its_last_edit_takes_the_modified_time() {
        // Synced, copied or restored: the file is born when it lands here, after it was last edited.
        let m = DateTime::parse_from_rfc3339("2026-11-08T12:00:00.750Z").unwrap();
        let born = DateTime::parse_from_rfc3339("2026-11-12T12:00:00Z").unwrap();
        let meta = FileMeta { modified: m, born: Some(born), ctime_ns: 0, size: 0 };
        assert_eq!(fallback_created(Path::new("Inbox/idea.md"), &meta), DateTime::parse_from_rfc3339("2026-11-08T12:00:00Z").unwrap());
    }

    #[test]
    fn a_bare_modified_time_is_a_meta_with_no_birth_time() {
        let m = DateTime::parse_from_rfc3339("2026-11-08T09:42:13.5-08:00").unwrap();
        let meta = FileMeta::from(m);
        assert_eq!((meta.modified, meta.born, meta.size), (m, None, 0));
        assert_eq!(meta.stamp(), Stamp { mtime_ns: m.timestamp_nanos_opt().unwrap(), ctime_ns: m.timestamp_nanos_opt().unwrap(), size: 0 });
    }

    /// US Pacific in 2026: PDT (-07:00) from 2026-03-08 02:00 to 2026-11-01 02:00 local, else PST.
    #[derive(Clone, Copy, Debug)]
    struct Pacific2026;

    fn pdt() -> FixedOffset {
        FixedOffset::west_opt(7 * 3600).unwrap()
    }

    impl TimeZone for Pacific2026 {
        type Offset = FixedOffset;
        fn from_offset(_: &FixedOffset) -> Self {
            Pacific2026
        }
        fn offset_from_local_date(&self, d: &NaiveDate) -> LocalResult<FixedOffset> {
            self.offset_from_local_datetime(&d.and_time(NaiveTime::MIN))
        }
        fn offset_from_local_datetime(&self, t: &NaiveDateTime) -> LocalResult<FixedOffset> {
            let fits: Vec<FixedOffset> = [pdt(), pst()].into_iter().filter(|o| self.offset_from_utc_datetime(&(*t - *o)) == *o).collect();
            match fits[..] {
                [a] => LocalResult::Single(a),
                [a, b] => LocalResult::Ambiguous(a, b),
                _ => LocalResult::None,
            }
        }
        fn offset_from_utc_date(&self, d: &NaiveDate) -> FixedOffset {
            self.offset_from_utc_datetime(&d.and_time(NaiveTime::MIN))
        }
        fn offset_from_utc_datetime(&self, t: &NaiveDateTime) -> FixedOffset {
            let utc = |s: &str| DateTime::parse_from_rfc3339(s).unwrap().naive_utc();
            if (utc("2026-03-08T10:00:00Z")..utc("2026-11-01T09:00:00Z")).contains(t) {
                pdt()
            } else {
                pst()
            }
        }
    }

    #[test]
    fn a_local_time_that_occurs_twice_is_the_earlier_and_one_in_a_gap_is_an_hour_later() {
        let p = |s| parse_lenient_in(s, &Pacific2026).map(|d| d.to_rfc3339());
        assert_eq!(p("2026-11-01T01:30").as_deref(), Some("2026-11-01T01:30:00-07:00"));
        assert_eq!(p("2026-03-08T02:30").as_deref(), Some("2026-03-08T03:30:00-07:00"));
        assert_eq!(p("2026-07-04").as_deref(), Some("2026-07-04T00:00:00-07:00"));
    }
}
