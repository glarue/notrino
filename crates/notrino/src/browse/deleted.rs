//! The Recently Deleted page's rows: one per note waiting there (`recently_deleted::DeletedItem`), newest first. Pure:
//! the loader reads the notes, and `ctl` draws the rows. A row's key names its note: its entry folder, then its path
//! there (`key_of`).

use chrono::{Datelike, Local, NaiveDate, NaiveDateTime};
use notrino_core::frontmatter;
use notrino_core::links::slash_path;

use super::model::{Row, RowKind};
use crate::recently_deleted::DeletedItem;

/// The page's name, and its sidebar row's.
pub const RECENTLY_DELETED: &str = "Recently Deleted";

/// The row key of `d`: its entry folder's name, then its slash path in it (`2026-11-30T094112Z-k3f9qa/n.md`). One path
/// deleted twice is two entries, so two keys.
pub fn key_of(d: &DeletedItem) -> String {
    let entry = d.waiting.entry.file_name().unwrap_or_default().to_string_lossy();
    format!("{entry}/{}", slash_path(&d.waiting.rel))
}

/// The note the row `key` is of.
pub fn item<'a>(items: &'a [DeletedItem], key: &str) -> Option<&'a DeletedItem> {
    items.iter().find(|d| key_of(d) == key)
}

/// The page's rows, in `items`' order (newest first): each note titled by its name, with its `meta_line` (the time it
/// was deleted, on this computer's clock), and in `alt` its text without its front matter, which the row shows under
/// it while it's selected: none while the note is still in the cloud.
pub fn deleted_rows(items: &[DeletedItem], today: NaiveDate) -> Vec<Row> {
    items
        .iter()
        .map(|d| {
            let mut r = Row::new(RowKind::Deleted, key_of(d), d.name.as_str());
            let deleted = d.waiting.deleted_at.with_timezone(&Local).naive_local();
            r.meta = meta_line(d.from_day, deleted, d.days_left, today);
            r.alt = d.text.as_deref().map(body).unwrap_or_default();
            r
        })
        .collect()
}

/// A note's text as its row shows it: without its front matter (all of it when that doesn't parse), and without the
/// blank lines around it.
fn body(text: &str) -> String {
    let body = frontmatter::parse(text).map_or_else(|_| text.to_owned(), |d| d.body);
    body.trim_start_matches(['\n', '\r']).trim_end().to_owned()
}

/// `From <day> · Deleted <when> · <left>`: `<day>` the day the note is from, `Nov 29` (`, 2025` added in another year
/// than `today`'s; with none, no `From`); `<when>` the local time it was deleted, `Today 9:41`, else its day, `Nov 29`;
/// `<left>` the days it has left, `29 days left`, `1 day left`, and on its last `Goes today`.
pub fn meta_line(from: Option<NaiveDate>, deleted: NaiveDateTime, left: u32, today: NaiveDate) -> String {
    let when = match deleted.date() == today {
        true => deleted.format("Today %-H:%M"),
        false => deleted.format("%b %-d"),
    };
    let left = match left {
        0 => "Goes today".to_owned(),
        1 => "1 day left".to_owned(),
        n => format!("{n} days left"),
    };
    let deleted = format!("Deleted {when} · {left}");
    match from {
        Some(d) if d.year() == today.year() => format!("From {} · {deleted}", d.format("%b %-d")),
        Some(d) => format!("From {} · {deleted}", d.format("%b %-d, %Y")),
        None => deleted,
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use chrono::{DateTime, Utc};
    use notrino_core::deleted::Waiting;

    use super::*;
    use crate::browse::model::RowKind;

    fn day(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    fn at(y: i32, m: u32, d: u32, h: u32, min: u32) -> NaiveDateTime {
        day(y, m, d).and_hms_opt(h, min, 0).unwrap()
    }

    /// `From <day> · Deleted <when> · <left>`: the day with its year only when it isn't this year; deleted today at its
    /// time, else on its day; the days left, one day singular, and the last day "Goes today". No day, no "From".
    #[test]
    fn meta_line_reads_as_the_spec_says() {
        let today = day(2026, 11, 30);
        let nov29 = Some(day(2026, 11, 29));
        assert_eq!(meta_line(nov29, at(2026, 11, 30, 9, 41), 29, today), "From Nov 29 · Deleted Today 9:41 · 29 days left");
        assert_eq!(meta_line(nov29, at(2026, 11, 30, 21, 5), 0, today), "From Nov 29 · Deleted Today 21:05 · Goes today");
        let last_year = Some(day(2025, 12, 31));
        assert_eq!(meta_line(last_year, at(2026, 11, 2, 9, 41), 1, today), "From Dec 31, 2025 · Deleted Nov 2 · 1 day left");
        assert_eq!(meta_line(None, at(2026, 11, 29, 23, 59), 2, today), "Deleted Nov 29 · 2 days left");
    }

    /// One row per note, keyed by its entry and its path there, titled by its name, its meta line under it, and its
    /// text without its front matter for while it's selected (none while it's still in the cloud).
    #[test]
    fn a_row_per_waiting_note() {
        let when: DateTime<Utc> = "2026-11-30T09:41:12Z".parse().unwrap();
        let item = |rel: &str, text: Option<&str>| DeletedItem {
            waiting: Waiting { entry: PathBuf::from("/n/.notrino/trash/2026-11-30T094112Z-k3f9qa"), deleted_at: when, rel: rel.into() },
            name: "Trip notes".into(),
            from_day: Some(day(2026, 11, 29)),
            text: text.map(str::to_owned),
            days_left: 29,
        };
        let here = item("2026/11/2026-11-29/0941-trip.md", Some("---\nid: x\n---\nTrip notes\n\nday one\n"));
        let cloud = item("n.md", None);
        let rows = deleted_rows(&[here, cloud], day(2026, 11, 30));
        let got: Vec<(RowKind, &str, &str, &str)> =
            rows.iter().map(|r| (r.kind, r.key.as_str(), r.title.as_str(), r.alt.as_str())).collect();
        assert_eq!(
            got,
            [
                (RowKind::Deleted, "2026-11-30T094112Z-k3f9qa/2026/11/2026-11-29/0941-trip.md", "Trip notes", "Trip notes\n\nday one"),
                (RowKind::Deleted, "2026-11-30T094112Z-k3f9qa/n.md", "Trip notes", ""),
            ]
        );
        assert!(rows[0].meta.starts_with("From Nov 29 · Deleted ") && rows[0].meta.ends_with(" · 29 days left"), "{}", rows[0].meta);
    }
}
