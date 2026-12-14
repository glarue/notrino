//! History view-model: merges notes and dismissed drafts into day-grouped rows (oldest first,
//! as drawn), with fixed-height windowing, paging and selection. Pure Rust, no Slint.

use std::collections::HashSet;
use std::ops::Range;

use notrino_core::note::{capture_day, first_line_markdown};
use chrono::{DateTime, Datelike, FixedOffset, NaiveDate, Timelike};
use notrino_core::drafts::DraftMode;

use crate::service::{CursorDto, DraftDto, NoteSummaryDto};

pub const ROW_H: f64 = 26.0;
pub const HEAD_H: f64 = 24.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowKind {
    Header,
    Note,
    Draft,
}

#[derive(Clone, Debug)]
pub struct Row {
    pub kind: RowKind,
    /// "n:<id>" | "d:<id>" | "h:<yyyy-mm-dd>"
    pub key: String,
    pub y: f64,
    pub h: f64,
    pub time: String,
    pub text: String,
    /// The first line's Markdown (`NoteSummaryDto::first_line_md`; a draft's from its text: `first_line_markdown`), with
    /// the row's suffix as `text` has it. The window draws it styled (`history_ctl::to_hrow`).
    pub md: String,
    pub tags: Vec<String>,
    /// A screenshot (`PictureKinds::shot`; a draft's `has_screenshot`).
    pub shot: bool,
    /// An attached picture (`PictureKinds::picture`; a draft's `has_pictures`).
    pub picture: bool,
    pub draft_mark: bool,
    pub label: String,
    pub count: u32,
    pub selected: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Move {
    /// New selection; carries the row's `y` (top) so the caller can scroll it into view.
    Selected(f64),
    /// Step newer from the newest row: close the list.
    Close,
    /// Selection is on the oldest loaded row and more exist: load a page, then move older again.
    PageWanted,
    None,
}

/// A merged note/draft item in newest-first order.
#[derive(Clone, Debug)]
enum Item {
    Note(usize),
    Draft(usize),
}

#[derive(Default)]
pub struct History {
    notes: Vec<NoteSummaryDto>,
    drafts: Vec<DraftDto>,
    has_more: bool,
    #[allow(dead_code)] // the controller guards paging with its own flag today; kept for the view-model contract
    loading: bool,
    selected: Option<String>,
    now: Option<DateTime<FixedOffset>>,
    rows: Vec<Row>,
    /// Row indices of selectable rows (non-header), newest first.
    items: Vec<usize>,
    content_h: f64,
    /// Rel paths of the notes with a copy waiting for a choice: their rows read `· conflict`.
    conflicted: HashSet<String>,
    /// Rel paths of the notes left out of the rows (their delete waits for its Undo). Kept when the list is freed.
    hidden: HashSet<String>,
}

const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

fn hhmm(t: &DateTime<FixedOffset>) -> String {
    format!("{:02}:{:02}", t.hour(), t.minute())
}

fn day_label(day: NaiveDate, today: NaiveDate) -> String {
    match (today - day).num_days() {
        0 => "Today".into(),
        1 => "Yesterday".into(),
        _ => format!("{} {} {}", WEEKDAYS[day.weekday().num_days_from_sunday() as usize], MONTHS[day.month0() as usize], day.day()),
    }
}

/// Parses an RFC3339 string, keeping its own offset (the zone the note was written in). Bad input falls back to `now`.
fn capture_time(s: &str, now: &DateTime<FixedOffset>) -> DateTime<FixedOffset> {
    DateTime::parse_from_rfc3339(s).unwrap_or(*now)
}

/// A search row's time: short month, day, capture-local `HH:MM` ("Nov 7 21:46"). `now` fixes the zone.
pub fn search_stamp(created: &str, now: &DateTime<FixedOffset>) -> String {
    let t = capture_time(created, now);
    format!("{} {} {}", MONTHS[t.month0() as usize], t.day(), hhmm(&t))
}

impl History {
    pub fn new() -> Self {
        Self::default()
    }

    /// The notes that wait for a choice (rel paths); their rows say so in place of `· copy`.
    pub fn set_conflicted(&mut self, notes: HashSet<String>) {
        if self.conflicted != notes {
            self.conflicted = notes;
            self.rebuild();
        }
    }

    /// The notes left out of `rows()` and the selectable items (rel paths). Paging is untouched: a page counts as
    /// fetched whole.
    pub fn set_hidden(&mut self, rels: HashSet<String>) {
        if self.hidden != rels {
            self.hidden = rels;
            self.rebuild();
        }
    }

    pub fn set_first_page(&mut self, notes: Vec<NoteSummaryDto>, drafts: Vec<DraftDto>, limit: usize, now: DateTime<FixedOffset>) {
        self.has_more = notes.len() >= limit;
        self.notes = notes;
        self.drafts = drafts;
        self.now = Some(now);
        self.rebuild();
    }

    /// Appends an older page. Returns the pixels added above the existing rows (to anchor the scroll).
    /// The selection key is kept; if the selection was on the oldest row, the caller moves older again.
    pub fn append_page(&mut self, notes: Vec<NoteSummaryDto>, limit: usize, now: DateTime<FixedOffset>) -> f64 {
        // Rows sort by (capture day, instant), so with mixed offsets an older page can land above, between or
        // below shown rows. The anchor is the oldest row shown: what moved it is what was added above it.
        let anchor = self.rows.iter().find(|r| r.kind != RowKind::Header).map(|r| (r.key.clone(), r.y));
        self.has_more = notes.len() >= limit;
        for n in notes {
            if !self.notes.iter().any(|m| m.id == n.id) {
                self.notes.push(n);
            }
        }
        self.now = Some(now);
        self.rebuild();
        match anchor {
            Some((key, y)) => self.rows.iter().find(|r| r.key == key).map_or(0.0, |r| r.y - y),
            None => self.content_h,
        }
    }

    pub fn set_loading(&mut self, v: bool) {
        self.loading = v;
    }

    pub fn loading(&self) -> bool {
        self.loading
    }

    /// Oldest loaded note.
    pub fn cursor(&self) -> Option<CursorDto> {
        self.notes.last().map(|n| CursorDto { created: n.created.clone(), id: n.id.clone() })
    }

    /// Gives up on older pages (a page load failed): the list ends at what is loaded.
    pub fn stop_paging(&mut self) {
        self.has_more = false;
    }

    pub fn has_more(&self) -> bool {
        self.has_more
    }

    /// Notes loaded (drafts aside).
    pub fn note_count(&self) -> usize {
        self.notes.len()
    }

    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    pub fn content_h(&self) -> f64 {
        self.content_h
    }

    /// The rows to hold in a pool of `slots` slots: `slots` consecutive rows (fewer when the list is shorter) that
    /// include every row visible in `[top, top + view_h)`, with the spare slots split before and after. Row `r` lives in
    /// slot `r % slots`, so sliding the window by one row rewrites one slot.
    pub fn pool_window(&self, top: f64, view_h: f64, slots: usize) -> Range<usize> {
        let n = self.rows.len();
        if n == 0 || slots == 0 {
            return 0..0;
        }
        let first = self.rows.partition_point(|r| r.y + r.h <= top).min(n - 1);
        let last = self.rows.partition_point(|r| r.y < top + view_h).max(first + 1); // exclusive
        let spare = slots.saturating_sub(last - first);
        let end = (first.saturating_sub(spare / 2) + slots).min(n).max(last.min(first + slots));
        end.saturating_sub(slots)..end
    }

    /// The day header at or above `top`: (label, count).
    pub fn sticky_label(&self, top: f64) -> Option<(String, u32)> {
        let top = top.max(0.0);
        self.rows
            .iter()
            .take_while(|r| r.y <= top || r.kind != RowKind::Header)
            .filter(|r| r.kind == RowKind::Header && r.y <= top)
            .last()
            .or_else(|| self.rows.iter().find(|r| r.kind == RowKind::Header))
            .map(|r| (r.label.clone(), r.count))
    }

    /// "Nov 5, 2026" from the oldest loaded note, once there is nothing older.
    pub fn start_label(&self) -> Option<String> {
        if self.has_more {
            return None;
        }
        let now = self.now?;
        let t = capture_time(&self.notes.last()?.created, &now);
        Some(format!("{} {}, {}", MONTHS[t.month0() as usize], t.day(), t.year()))
    }

    pub fn move_older(&mut self) -> Move {
        if self.items.is_empty() {
            return Move::None;
        }
        match self.sel_item() {
            None => self.select_item(0),
            Some(i) if i + 1 >= self.items.len() => {
                if self.has_more {
                    Move::PageWanted
                } else {
                    Move::None
                }
            }
            Some(i) => self.select_item(i + 1),
        }
    }

    pub fn move_newer(&mut self) -> Move {
        match self.sel_item() {
            None => Move::None,
            Some(0) => Move::Close,
            Some(i) => self.select_item(i - 1),
        }
    }

    pub fn select_key(&mut self, key: Option<String>) {
        self.selected = key.filter(|k| self.rows.iter().any(|r| r.kind != RowKind::Header && &r.key == k));
        self.mark_selected();
    }

    pub fn selected(&self) -> Option<&Row> {
        self.rows.iter().find(|r| r.selected)
    }

    /// The selected row's note summary (a draft row has none).
    pub fn selected_note(&self) -> Option<&NoteSummaryDto> {
        let r = self.selected()?;
        let id = r.key.strip_prefix("n:")?;
        self.notes.iter().find(|n| n.id == id)
    }

    /// Draft to take into compose for the selected row: a draft row, or a note carrying a draft mark
    /// (not with alt, which targets the note itself). `None` when Enter should do nothing.
    pub fn draft_for_selected(&self, alt: bool) -> Option<String> {
        let r = self.selected()?;
        match r.kind {
            RowKind::Draft => r.key.strip_prefix("d:").map(str::to_string),
            RowKind::Note if r.draft_mark && !alt => {
                let id = r.key.strip_prefix("n:")?;
                self.drafts.iter().find(|d| d.target.as_ref().is_some_and(|t| t.id == id) && d.mode != DraftMode::New).map(|d| d.id.clone())
            }
            _ => None,
        }
    }

    /// Frees rows and data (the list was left).
    pub fn clear(&mut self) {
        *self = Self { hidden: std::mem::take(&mut self.hidden), ..Self::default() };
    }

    fn sel_item(&self) -> Option<usize> {
        self.items.iter().position(|&i| self.rows[i].selected)
    }

    fn select_item(&mut self, item: usize) -> Move {
        let ri = self.items[item];
        self.selected = Some(self.rows[ri].key.clone());
        self.mark_selected();
        Move::Selected(self.rows[ri].y)
    }

    fn mark_selected(&mut self) {
        for r in &mut self.rows {
            r.selected = self.selected.as_deref() == Some(r.key.as_str()) && r.kind != RowKind::Header;
        }
    }

    fn rebuild(&mut self) {
        self.rows.clear();
        self.items.clear();
        self.content_h = 0.0;
        let Some(now) = self.now else { return };
        let today = capture_day(&now);

        // Drafts whose target is loaded become marks on that note; the rest are rows.
        let mut marks: Vec<&DraftDto> = vec![];
        let mut merged: Vec<(DateTime<FixedOffset>, Item)> = vec![];
        let mut remap: Option<String> = None;
        for (i, n) in self.notes.iter().enumerate().filter(|(_, n)| !self.hidden.contains(&n.rel_path)) {
            merged.push((capture_time(&n.created, &now), Item::Note(i)));
        }
        for (i, d) in self.drafts.iter().enumerate() {
            let loaded = d.mode != DraftMode::New && d.target.as_ref().is_some_and(|t| self.notes.iter().any(|n| n.id == t.id));
            if loaded {
                // A selected draft row that becomes a mark keeps the selection on its note.
                if self.selected.as_deref() == Some(format!("d:{}", d.id).as_str()) {
                    remap = d.target.as_ref().map(|t| format!("n:{}", t.id));
                }
                marks.push(d);
            } else {
                merged.push((capture_time(&d.dismissed_at, &now), Item::Draft(i)));
            }
        }
        if remap.is_some() {
            self.selected = remap;
        }
        // Newest first by (capture day, instant), so a day's rows are contiguous and header keys unique.
        // Stable: notes stay ahead of drafts on ties.
        merged.sort_by(|a, b| (capture_day(&b.0), b.0).cmp(&(capture_day(&a.0), a.0)));

        // Group by capture day, newest first.
        let mut groups: Vec<(NaiveDate, Vec<&(DateTime<FixedOffset>, Item)>)> = vec![];
        for it in &merged {
            let day = capture_day(&it.0);
            match groups.last_mut() {
                Some((d, v)) if *d == day => v.push(it),
                _ => groups.push((day, vec![it])),
            }
        }

        // Visual order: oldest group first, header above its items, items oldest first.
        let mut y = 0.0;
        let mut newest_first: Vec<usize> = vec![];
        for (day, its) in groups.iter().rev() {
            self.rows.push(Row {
                kind: RowKind::Header,
                key: format!("h:{}", day.format("%Y-%m-%d")),
                y,
                h: HEAD_H,
                time: String::new(),
                text: String::new(),
                md: String::new(),
                tags: Vec::new(),
                shot: false,
                picture: false,
                draft_mark: false,
                label: day_label(*day, today),
                count: its.len() as u32,
                selected: false,
            });
            y += HEAD_H;
            for (t, item) in its.iter().rev().map(|x| (&x.0, &x.1)) {
                let row = match item {
                    Item::Note(i) => {
                        let n = &self.notes[*i];
                        let line = if n.first_line.is_empty() { "(empty)" } else { n.first_line.as_str() };
                        // An empty line's Markdown reads "(empty)" too.
                        let md = if n.first_line.is_empty() || n.first_line_md.is_empty() { line } else { n.first_line_md.as_str() };
                        let suffix = if self.conflicted.contains(&n.rel_path) {
                            " · conflict".to_string()
                        } else if n.downloading {
                            format!(" · {}", crate::fetch::DOWNLOADING)
                        } else if n.copy {
                            " · copy".to_string()
                        } else {
                            String::new()
                        };
                        Row {
                            kind: RowKind::Note,
                            key: format!("n:{}", n.id),
                            y,
                            h: ROW_H,
                            time: hhmm(t),
                            text: format!("{line}{suffix}"),
                            md: format!("{md}{suffix}"),
                            tags: n.tags.clone(),
                            shot: n.picture_kinds.shot,
                            picture: n.picture_kinds.picture,
                            draft_mark: marks.iter().any(|d| d.target.as_ref().is_some_and(|t| t.id == n.id)),
                            label: String::new(),
                            count: 0,
                            selected: false,
                        }
                    }
                    Item::Draft(i) => {
                        let d = &self.drafts[*i];
                        Row {
                            kind: RowKind::Draft,
                            key: format!("d:{}", d.id),
                            y,
                            h: ROW_H,
                            time: hhmm(t),
                            text: format!("unsaved draft: {}", d.text.split('\n').next().unwrap_or("")),
                            md: first_line_markdown(&d.text),
                            tags: Vec::new(),
                            shot: d.has_screenshot,
                            picture: d.has_pictures,
                            draft_mark: false,
                            label: String::new(),
                            count: 0,
                            selected: false,
                        }
                    }
                };
                newest_first.push(self.rows.len());
                self.rows.push(row);
                y += ROW_H;
            }
        }
        self.content_h = y;
        newest_first.reverse();
        self.items = newest_first;
        if self.selected.as_ref().is_some_and(|k| !self.rows.iter().any(|r| r.kind != RowKind::Header && &r.key == k)) {
            self.selected = None;
        }
        self.mark_selected();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::NoteRefDto;
    use chrono::Duration;

    fn at(s: &str) -> DateTime<FixedOffset> {
        DateTime::parse_from_rfc3339(s).unwrap()
    }

    fn note(id: &str, created: &str, line: &str) -> NoteSummaryDto {
        NoteSummaryDto { id: id.into(), rel_path: format!("{id}.md"), created: created.into(), first_line: line.into(), first_line_md: line.into(), tags: vec![], has_attachments: false, picture_kinds: Default::default(), copy: false, downloading: false }
    }

    fn draft(id: &str, at: &str, mode: DraftMode, target: Option<&str>) -> DraftDto {
        DraftDto {
            id: id.into(),
            text: "half a thought\nmore".into(),
            target: target.map(|t| NoteRefDto { id: t.into(), rel_path: format!("{t}.md") }),
            dismissed_at: at.into(),
            mode,
            base_hash: None,
            has_screenshot: false,
            has_pictures: false,
            screenshot: None,
            pictures: vec![],
            set_aside: None,
        }
    }

    fn now() -> DateTime<FixedOffset> {
        at("2026-11-08T00:30:00+00:00")
    }

    fn many(n: usize) -> Vec<NoteSummaryDto> {
        let base = at("2026-11-07T20:00:00+00:00");
        (0..n).map(|i| note(&format!("{i:04}"), &(base - Duration::seconds(i as i64 * 60)).to_rfc3339(), "x")).collect()
    }

    #[test]
    fn search_stamp_is_month_day_time() {
        assert_eq!(search_stamp("2026-11-07T21:46:05+00:00", &at("2026-11-13T10:00:00+00:00")), "Nov 7 21:46");
        assert_eq!(search_stamp("2026-11-07T21:46:05+00:00", &at("2026-11-13T10:00:00+02:00")), "Nov 7 21:46"); // capture offset, not the reader's
    }

    #[test]
    fn day_labels() {
        let today = now().date_naive();
        assert_eq!(day_label(today, today), "Today");
        assert_eq!(day_label(today.pred_opt().unwrap(), today), "Yesterday");
        assert_eq!(day_label(NaiveDate::from_ymd_opt(2026, 11, 5).unwrap(), today), "Thu Nov 5");
        assert_eq!(hhmm(&at("2026-11-08T09:05:00+00:00")), "09:05");
    }

    #[test]
    fn rows_visual_order_and_heights() {
        let mut h = History::new();
        h.set_first_page(
            vec![
                note("c", "2026-11-08T00:10:00+00:00", "newest"),
                note("b", "2026-11-08T00:05:00+00:00", "mid"),
                note("a", "2026-11-07T09:05:00+00:00", "oldest"),
            ],
            vec![],
            50,
            now(),
        );
        let r = h.rows();
        let kinds: Vec<_> = r.iter().map(|r| r.kind).collect();
        assert_eq!(kinds, [RowKind::Header, RowKind::Note, RowKind::Header, RowKind::Note, RowKind::Note]);
        let ys: Vec<f64> = r.iter().map(|r| r.y).collect();
        assert_eq!(ys, [0.0, 24.0, 50.0, 74.0, 100.0]);
        assert_eq!(h.content_h(), 126.0);
        assert_eq!(r[0].label, "Yesterday");
        assert_eq!(r[0].count, 1);
        assert_eq!(r[1].text, "oldest");
        assert_eq!(r[1].time, "09:05");
        assert_eq!(r[2].label, "Today");
        assert_eq!(r[2].count, 2);
        assert_eq!(r[3].key, "n:b");
        assert_eq!(r[4].key, "n:c");
        assert!(!h.has_more());
        assert_eq!(h.start_label().unwrap(), "Nov 7, 2026");
        assert_eq!(h.sticky_label(30.0).unwrap(), ("Yesterday".into(), 1));
        assert_eq!(h.sticky_label(80.0).unwrap(), ("Today".into(), 2));
    }

    #[test]
    fn a_copy_row_says_so() {
        let mut h = History::new();
        let empty = NoteSummaryDto { copy: true, ..note("b", "2026-11-08T00:05:00+00:00", "") };
        h.set_first_page(vec![NoteSummaryDto { copy: true, ..note("a", "2026-11-08T00:10:00+00:00", "same") }, empty], vec![], 50, now());
        let texts: Vec<_> = h.rows().iter().filter(|r| r.kind == RowKind::Note).map(|r| r.text.as_str()).collect();
        assert_eq!(texts, ["(empty) · copy", "same · copy"]);
    }

    /// A note still in the cloud shows its title (from its file's name) and that it's on its way.
    #[test]
    fn a_downloading_row_says_so() {
        let mut h = History::new();
        let cloud = NoteSummaryDto { downloading: true, ..note("a", "2026-11-08T00:10:00+00:00", "grocery list") };
        h.set_first_page(vec![cloud], vec![], 50, now());
        let texts: Vec<_> = h.rows().iter().filter(|r| r.kind == RowKind::Note).map(|r| r.text.as_str()).collect();
        assert_eq!(texts, ["grocery list · Downloading…"]);
    }

    #[test]
    fn a_hidden_note_has_no_row() {
        let mut h = History::new();
        let (a, b) = (note("a", "2026-11-08T00:10:00+00:00", "alpha"), note("b", "2026-11-08T00:05:00+00:00", "beta"));
        let a_rel = a.rel_path.clone();
        h.set_first_page(vec![a, b], vec![], 50, now());
        h.select_key(Some("n:a".into()));
        h.set_hidden([a_rel].into_iter().collect());
        let keys: Vec<_> = h.rows().iter().filter(|r| r.kind == RowKind::Note).map(|r| r.key.as_str()).collect();
        assert_eq!(keys, ["n:b"]);
        assert!(h.selected().is_none(), "the selection leaves with it");
        h.set_hidden(Default::default());
        assert_eq!(h.rows().iter().filter(|r| r.kind == RowKind::Note).count(), 2);
    }

    /// The set survives the list being freed, for the next load.
    #[test]
    fn hiding_outlives_a_cleared_list() {
        let mut h = History::new();
        let a = note("a", "2026-11-08T00:10:00+00:00", "alpha");
        h.set_hidden([a.rel_path.clone()].into_iter().collect());
        h.set_first_page(vec![a.clone()], vec![], 50, now());
        assert_eq!(h.rows().len(), 0);
        h.clear();
        h.set_first_page(vec![a], vec![], 50, now());
        assert_eq!(h.rows().len(), 0);
    }

    #[test]
    fn hiding_keeps_paging() {
        let mut h = History::new();
        let page = many(5);
        h.set_hidden([page[0].rel_path.clone()].into_iter().collect());
        h.set_first_page(page, vec![], 5, now());
        assert!(h.has_more());
        assert_eq!(h.rows().iter().filter(|r| r.kind == RowKind::Note).count(), 4);
    }

    #[test]
    fn a_conflicted_row_says_conflict_not_copy() {
        let mut h = History::new();
        let both = NoteSummaryDto { copy: true, ..note("a", "2026-11-08T00:10:00+00:00", "same") };
        let only = note("b", "2026-11-08T00:05:00+00:00", "other");
        let (a, b) = (both.rel_path.clone(), only.rel_path.clone());
        h.set_conflicted([a, b].into_iter().collect());
        h.set_first_page(vec![both, only], vec![], 50, now());
        let texts: Vec<_> = h.rows().iter().filter(|r| r.kind == RowKind::Note).map(|r| r.text.as_str()).collect();
        assert_eq!(texts, ["other · conflict", "same · conflict"]);
        h.set_conflicted(Default::default());
        let texts: Vec<_> = h.rows().iter().filter(|r| r.kind == RowKind::Note).map(|r| r.text.as_str()).collect();
        assert_eq!(texts, ["other", "same · copy"]);
    }

    /// A row's glyphs follow the note's kinds; a draft's follow its screenshot and its pictures.
    #[test]
    fn a_row_shows_each_kind_of_picture() {
        use notrino_core::note::PictureKinds;
        let mut h = History::new();
        let both = NoteSummaryDto { picture_kinds: PictureKinds { shot: true, picture: true }, ..note("a", "2026-11-08T00:10:00+00:00", "both") };
        let mut d = draft("d", "2026-11-08T00:20:00+00:00", DraftMode::New, None);
        d.has_pictures = true;
        h.set_first_page(vec![both], vec![d], 50, now());
        let kinds: Vec<_> = h.rows().iter().filter(|r| r.kind != RowKind::Header).map(|r| (r.shot, r.picture)).collect();
        assert_eq!(kinds, [(true, true), (false, true)], "the draft has a picture and no screenshot");
    }

    /// A row keeps its first line's Markdown beside its plain text: a note's from the index, a draft's from its text.
    #[test]
    fn a_row_keeps_its_first_lines_markdown() {
        let mut h = History::new();
        let bold = NoteSummaryDto { first_line_md: "**bold text** test".into(), ..note("a", "2026-11-08T00:10:00+00:00", "bold text test") };
        let mut d = draft("d", "2026-11-08T00:20:00+00:00", DraftMode::New, None);
        d.text = "*half* a thought\nmore".into();
        h.set_first_page(vec![bold], vec![d], 50, now());
        let rows: Vec<_> = h.rows().iter().filter(|r| r.kind != RowKind::Header).map(|r| (r.md.as_str(), r.text.as_str())).collect();
        assert_eq!(rows, [("**bold text** test", "bold text test"), ("*half* a thought", "unsaved draft: *half* a thought")]);
    }

    /// A conflicted, downloading or copy row says so after its Markdown, as after its text.
    #[test]
    fn a_conflicted_row_keeps_its_suffix_after_its_markdown() {
        let mut h = History::new();
        let md = |n: NoteSummaryDto| NoteSummaryDto { first_line_md: format!("**{}**", n.first_line), ..n };
        let conflicted = md(note("a", "2026-11-08T00:10:00+00:00", "torn"));
        let downloading = md(NoteSummaryDto { downloading: true, ..note("b", "2026-11-08T00:05:00+00:00", "far") });
        let copy = md(NoteSummaryDto { copy: true, ..note("c", "2026-11-08T00:01:00+00:00", "twin") });
        h.set_conflicted([conflicted.rel_path.clone()].into_iter().collect());
        h.set_first_page(vec![conflicted, downloading, copy], vec![], 50, now());
        let mds: Vec<_> = h.rows().iter().filter(|r| r.kind == RowKind::Note).map(|r| r.md.as_str()).collect();
        assert_eq!(mds, ["**twin** · copy", "**far** · Downloading…", "**torn** · conflict"]);
    }

    #[test]
    fn drafts_merge_and_mark() {
        let mut h = History::new();
        h.set_first_page(
            vec![note("a", "2026-11-08T00:10:00+00:00", "first")],
            vec![
                draft("d1", "2026-11-08T00:20:00+00:00", DraftMode::New, None),
                draft("d2", "2026-11-08T00:15:00+00:00", DraftMode::Edit, Some("a")),
                draft("d3", "2026-11-08T00:12:00+00:00", DraftMode::Append, Some("gone")),
            ],
            50,
            now(),
        );
        let keys: Vec<_> = h.rows().iter().map(|r| r.key.as_str()).collect();
        assert_eq!(keys, ["h:2026-11-08", "n:a", "d:d3", "d:d1"]);
        assert!(h.rows()[1].draft_mark);
        assert_eq!(h.rows()[3].text, "unsaved draft: half a thought");
        h.select_key(Some("n:a".into()));
        assert_eq!(h.draft_for_selected(false).as_deref(), Some("d2"));
        assert_eq!(h.draft_for_selected(true), None);
        h.select_key(Some("d:d1".into()));
        assert_eq!(h.draft_for_selected(false).as_deref(), Some("d1"));
        h.select_key(Some("h:2026-11-08".into()));
        assert!(h.selected().is_none());
    }

    #[test]
    fn empty_history_rows() {
        let mut h = History::new();
        h.set_first_page(vec![], vec![], 50, now());
        assert!(h.rows().is_empty());
        assert_eq!(h.content_h(), 0.0);
        assert_eq!(h.pool_window(0.0, 420.0, 48), 0..0);
        assert_eq!(h.move_older(), Move::None);
        assert!(h.start_label().is_none());
    }

    #[test]
    fn append_page_keeps_anchor_and_selection() {
        let mut h = History::new();
        let all = many(100);
        h.set_first_page(all[..50].to_vec(), vec![], 50, now());
        assert!(h.has_more());
        h.select_key(Some("n:0010".into()));
        let before = h.content_h();
        let added = h.append_page(all[50..].to_vec(), 50, now());
        assert_eq!(h.selected().unwrap().key, "n:0010");
        assert_eq!(added, h.content_h() - before);
        assert_eq!(added, 50.0 * ROW_H);
        assert_eq!(h.cursor().unwrap().id, "0099");
        assert_eq!(h.note_count(), 100);
        // Selected row moved down by exactly the added height.
        assert_eq!(h.selected().unwrap().y, 24.0 + (99.0 - 10.0) * ROW_H + added - 50.0 * ROW_H);
        // Duplicates are ignored.
        assert_eq!(h.append_page(all[50..].to_vec(), 50, now()), 0.0);
    }

    fn header_keys(h: &History) -> Vec<String> {
        h.rows().iter().filter(|r| r.kind == RowKind::Header).map(|r| r.key.clone()).collect()
    }

    #[test]
    fn a_note_near_midnight_stays_on_its_day_across_a_dst_change() {
        let mut h = History::new();
        h.set_first_page(vec![note("a", "2026-11-01T23:30:00-07:00", "late")], vec![], 50, at("2026-11-03T10:00:00-08:00"));
        let hd = h.rows().iter().find(|r| r.kind == RowKind::Header).unwrap();
        assert_eq!(hd.label, "Sun Nov 1");
        assert_eq!(h.rows().iter().find(|r| r.kind == RowKind::Note).unwrap().time, "23:30");
    }

    #[test]
    fn after_travel_days_keep_their_capture_dates() {
        let mut h = History::new();
        h.set_first_page(vec![note("a", "2026-11-09T08:00:00+09:00", "tokyo")], vec![], 50, at("2026-11-12T10:00:00-08:00"));
        assert_eq!(h.rows()[0].label, "Mon Nov 9");
        assert_eq!(h.rows()[1].time, "08:00");
    }

    #[test]
    fn interleaved_zones_never_repeat_a_day_header() {
        let mut h = History::new();
        let ns = vec![
            note("a", "2026-11-09T06:00:00+00:00", "a"),
            note("b", "2026-11-08T23:00:00-08:00", "b"), // same instant range, earlier capture day
            note("c", "2026-11-09T01:00:00-08:00", "c"),
        ];
        h.set_first_page(ns, vec![], 50, at("2026-11-10T10:00:00-08:00"));
        let keys = header_keys(&h);
        let mut u = keys.clone();
        u.sort();
        u.dedup();
        assert_eq!(keys.len(), u.len(), "{keys:?}");
        assert_eq!(keys.len(), 2);
    }

    #[test]
    fn a_page_landing_among_shown_rows_counts_only_pixels_above_the_oldest_shown() {
        let mut h = History::new();
        let now = at("2026-11-10T10:00:00-08:00");
        // Page 1 (newer instants): one note on Nov 9 (Nov 8 in UTC).
        h.set_first_page(vec![note("p1", "2026-11-09T08:00:00+09:00", "new")], vec![], 1, now);
        let top = h.rows().iter().find(|r| r.key == "n:p1").unwrap().y;
        // Page 2 is older: one lands on an earlier capture day, one earlier on p1's own day.
        let page2 = vec![note("above", "2026-11-08T23:00:00-08:00", "x"), note("below", "2026-11-09T07:00:00+09:00", "y")];
        let added = h.append_page(page2, 2, now);
        let after = h.rows().iter().find(|r| r.key == "n:p1").unwrap().y;
        assert_eq!(added, after - top);
        // Both sort above p1 (an older capture day; the same day, earlier).
        assert!(added > 0.0);
        assert!(added < h.content_h());
        // A page whose rows all sort below the oldest shown row adds nothing above it.
        let mut h = History::new();
        h.set_first_page(vec![note("p1", "2026-11-09T08:00:00+09:00", "new")], vec![], 1, now);
        let added = h.append_page(vec![note("late", "2026-11-09T23:00:00-08:00", "z")], 1, now);
        assert_eq!(added, 0.0);
    }

    #[test]
    fn up_at_last_row_requests_page() {
        let mut h = History::new();
        h.set_first_page(many(3), vec![], 3, now());
        assert_eq!(h.move_older(), Move::Selected(h.rows().last().unwrap().y)); // newest = bottom
        h.move_older();
        h.move_older();
        assert_eq!(h.selected().unwrap().key, "n:0002");
        assert_eq!(h.move_older(), Move::PageWanted);
        h.append_page(vec![], 3, now());
        assert!(!h.has_more());
        assert_eq!(h.move_older(), Move::None);
    }

    #[test]
    fn page_wanted_then_move_older_selects_first_new_row() {
        let mut h = History::new();
        let all = many(6);
        h.set_first_page(all[..3].to_vec(), vec![], 3, now());
        h.select_key(Some("n:0002".into()));
        assert_eq!(h.move_older(), Move::PageWanted);
        h.append_page(all[3..].to_vec(), 3, now());
        let y = h.rows().iter().find(|r| r.key == "n:0003").unwrap().y;
        assert_eq!(h.move_older(), Move::Selected(y));
        assert_eq!(h.selected().unwrap().key, "n:0003");
    }

    #[test]
    fn selected_draft_becoming_mark_keeps_selection_on_note() {
        let mut h = History::new();
        let all = many(4);
        let d = draft("d1", "2026-11-07T10:00:00+00:00", DraftMode::Edit, Some("0003"));
        h.set_first_page(all[..3].to_vec(), vec![d], 3, now());
        h.select_key(Some("d:d1".into()));
        assert_eq!(h.selected().unwrap().key, "d:d1");
        h.append_page(all[3..].to_vec(), 3, now());
        let s = h.selected().unwrap();
        assert_eq!(s.key, "n:0003");
        assert!(s.draft_mark);
    }

    #[test]
    fn move_newer_at_newest_closes() {
        let mut h = History::new();
        h.set_first_page(many(2), vec![], 50, now());
        assert_eq!(h.move_newer(), Move::None); // nothing selected
        h.move_older();
        assert_eq!(h.move_newer(), Move::Close);
        h.move_older();
        h.move_older();
        assert!(matches!(h.move_newer(), Move::Selected(_)));
        assert_eq!(h.selected().unwrap().key, "n:0000");
    }

    #[test]
    fn pool_window_is_a_slot_sized_run_covering_the_viewport() {
        let mut h = History::new();
        h.set_first_page(many(2000), vec![], 50, now());
        let n = h.rows().len();
        for top in [0.0, 5000.0, 12345.0, h.content_h() - 420.0] {
            let w = h.pool_window(top, 420.0, 48);
            assert_eq!(w.len(), 48, "a full pool on a long list");
            assert!(w.end <= n);
            let vis = h.rows().iter().position(|r| r.y + r.h > top).unwrap();
            let vis_end = h.rows().iter().rposition(|r| r.y < top + 420.0).unwrap();
            assert!(w.contains(&vis) && w.contains(&vis_end), "{w:?} must cover {vis}..={vis_end}");
            let slots: std::collections::HashSet<_> = w.clone().map(|r| r % 48).collect();
            assert_eq!(slots.len(), 48, "one row per slot");
        }
        // Sliding down one row at a time moves the window by at most one row.
        let a = h.pool_window(5000.0, 420.0, 48);
        let b = h.pool_window(5000.0 + 26.0, 420.0, 48);
        assert!(b.start >= a.start && b.start - a.start <= 1, "{a:?} -> {b:?}");
        // Small lists are held whole.
        let mut s = History::new();
        s.set_first_page(many(5), vec![], 50, now());
        assert_eq!(s.pool_window(0.0, 420.0, 48), 0..s.rows().len());
    }

    #[test]
    fn clear_frees() {
        let mut h = History::new();
        h.set_first_page(many(5), vec![], 50, now());
        h.clear();
        assert!(h.rows().is_empty() && h.cursor().is_none());
    }
}
