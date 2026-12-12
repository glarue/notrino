//! A note edited on a browse page: what to save and when. The live text and its undo are the column's
//! (`ColumnCtl`); the session keeps only what is on disk and where a save stands. Time is a `now_ms` argument. Also
//! which pages a note can be written from ("Write a note here", "Write about this page") and what it starts with there.

use chrono::NaiveDate;
use notrino_core::dates::Stamp;
use notrino_core::note::compose_with_links;
use notrino_core::pages::PageUri;
use notrino_core::projects::ProjectRule;
use notrino_core::store::PictureSource;

use crate::browse::nav::Page;
use crate::follow::{follow, DiskChange};
use crate::linkpick::{link_markdown, Pick};
use crate::service::{BlockSave, BlockSaved, NoteRefDto, Resolve, NO_HASH};

/// The add row's words, and the first run's button (its empty state): the one string for both.
pub const ADD_HERE: &str = "Write a note here";
/// The Ghost row's words: on a page with an address and no pinned note, a note pinned to it is written there.
pub const WRITE_ABOUT: &str = "Write about this page";

/// `page` has an add row: Today, a Day, a Tag and a Project page. An App page has none (a note written in Nōtrino has
/// no outside app), nor a search or a preview.
pub fn has_add_row(page: &Page) -> bool {
    matches!(page, Page::Today | Page::Day(_) | Page::Tag(_) | Page::Project(_))
}

/// What a note written on `page` starts with, so that it shows up there (spec §9; it is dated today): on a Tag page the
/// tag, as the page shows it (`tag_display`, else its key); on a Project page its rule's tag, else a link to the page;
/// on another day's page a link to that day (it lists the note under "Added later"). Nothing on Today, nor on a page
/// without an add row.
pub fn add_prefill(page: &Page, today: NaiveDate, rule: Option<&ProjectRule>, tag_display: Option<&str>) -> Option<String> {
    let link = |uri: PageUri, label: String| link_markdown(&Pick::Page { uri, label }, None);
    match page {
        Page::Tag(key) => Some(format!("#{}", tag_display.unwrap_or(key))),
        Page::Project(slug) => Some(match rule.and_then(|r| r.tag.as_deref()) {
            Some(tag) => format!("#{tag}"),
            None => link(PageUri::Project(slug.clone()), rule.map_or_else(|| slug.clone(), |r| r.name.clone())),
        }),
        Page::Day(d) if *d != today => Some(link(PageUri::Day(*d), d.format("%b %-d, %Y").to_string())),
        _ => None,
    }
}

/// A link to the page `uri` (`link_markdown`) named `title`, the page's title as it shows it; a Day page's by its
/// date, as `add_prefill` names it.
pub fn page_link(uri: &PageUri, title: &str) -> String {
    let label = match uri {
        PageUri::Day(d) => d.format("%b %-d, %Y").to_string(),
        _ => title.to_owned(),
    };
    link_markdown(&Pick::Page { uri: uri.clone(), label }, None)
}

/// `text` with `link` two lines below it, as a prefill sits (`EditSession::start_text`): a draft of a note written about
/// a page keeps no pin, so it links to the page instead.
pub fn with_link(text: &str, link: &str) -> String {
    let gap = if text.ends_with("\n\n") {
        ""
    } else if text.ends_with('\n') {
        "\n"
    } else {
        "\n\n"
    };
    format!("{text}{gap}{link}")
}

/// The debounce after the last keystroke (`panel::compose::AUTOSAVE_DELAY`).
pub const AUTOSAVE_MS: u64 = 300;
/// A new note with an unfinished first line is created after this much quiet.
pub const CREATE_IDLE_MS: u64 = 2000;
/// A blocked save of a note is tried again by itself this long after it failed, doubling with each failure in a row,
/// up to `RETRY_MAX_MS` (the reliability policy retries a body replace, and names no schedule).
pub const RETRY_MS: u64 = 2000;
pub const RETRY_MAX_MS: u64 = 30_000;
/// What ⌘] adds at a line's start.
pub const INDENT: &str = "    ";

/// What the session saves to.
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    /// A note on disk, and the hash its next save checks the file against (`NO_HASH` when the text on disk isn't
    /// known to be ours: the next save is a conflict).
    Note { note: NoteRefDto, base_hash: String },
    /// A note not created yet: its column opened with `EditSession::start_text(prefill)`; it is created with `pins`.
    New { prefill: String, pins: Vec<String> },
}

/// A save to run on the I/O worker.
#[derive(Clone, Debug, PartialEq)]
pub enum SaveJob {
    /// `body` over `target`, checked against `base_hash`. `opened` is the text last known on disk (the session's),
    /// which a change met on disk merges from (`service::save_block_merging`); `None`, not known: it can't.
    Edit { target: NoteRefDto, base_hash: String, opened: Option<String>, body: String, resolve: Resolve },
    /// A new note, with `pictures` copied in, their lines after `body` (`add_note_logic`).
    Create { body: String, pins: Vec<String>, pictures: Vec<PictureSource> },
}

/// Where saving stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    Idle,
    /// One save is in flight; no other starts until its result.
    Saving,
    /// The file changed outside: autosave stops until a resolve.
    Conflict,
    /// The last save failed: the line shown until the next keystroke or a retry (`RETRY_MS`; never a creation's).
    Blocked(String),
}

/// A note being edited on a page. Every `text` argument is the column's joined text (`ColumnCtl::joined`).
#[derive(Debug)]
pub struct EditSession {
    key: String,
    target: Target,
    phase: Phase,
    /// The text last known to be on disk; for a new note, the text the column opened with. `None` once the file is
    /// known to differ from any text the session has (a conflict, or an outside save right after ours).
    disk: Option<String>,
    /// The file's stamp when it was last read (`None`: not known). While the file keeps it, it hasn't changed, and
    /// isn't read again to follow it.
    stamp: Option<Stamp>,
    /// When the column's text last changed; `None` before the first change.
    edited_at: Option<u64>,
    /// Saves that failed in a row (none since one landed), and when the last one failed.
    failures: u32,
    failed_at: u64,
    /// The pictures a note not created yet is created with (`create_with`): in the creation out, or kept from one that
    /// failed for the next. They go once one lands.
    pictures: Vec<PictureSource>,
    /// Pictures attached while a note's creation was out (`create_with`): they wait for it (`take_waiting`).
    waiting: Vec<PictureSource>,
}

impl EditSession {
    /// The note `note`, whose row is `key`, opened with `body` at `base_hash`, read from its file at `stamp`.
    pub fn existing(key: String, note: NoteRefDto, base_hash: String, body: &str, stamp: Option<Stamp>) -> Self {
        let target = Target::Note { note, base_hash };
        let disk = Some(body.to_string());
        EditSession { key, target, phase: Phase::Idle, disk, stamp, edited_at: None, failures: 0, failed_at: 0, pictures: Vec::new(), waiting: Vec::new() }
    }

    /// A note to create from the row `key`; its column opens with `start_text(prefill)`.
    pub fn new_note(key: String, prefill: &str, pins: Vec<String>) -> Self {
        let target = Target::New { prefill: prefill.to_string(), pins };
        let disk = Some(Self::start_text(prefill));
        EditSession { key, target, phase: Phase::Idle, disk, stamp: None, edited_at: None, failures: 0, failed_at: 0, pictures: Vec::new(), waiting: Vec::new() }
    }

    /// What a new note's column opens with: the prefill two lines down, below an empty first line.
    pub fn start_text(prefill: &str) -> String {
        if prefill.is_empty() {
            String::new()
        } else {
            format!("\n\n{prefill}")
        }
    }

    /// The row being edited: the note's id once a save made a new note (`saved`).
    pub fn key(&self) -> &str {
        &self.key
    }

    pub fn target(&self) -> &Target {
        &self.target
    }

    pub fn phase(&self) -> &Phase {
        &self.phase
    }

    /// The file's stamp when the session last read it, if known.
    pub fn stamp(&self) -> Option<Stamp> {
        self.stamp
    }

    /// The column's text changed: the debounce starts again, and a blocked line clears (this keystroke's save is the
    /// retry; a failure of it waits the next backoff). A conflict stays until a resolve.
    pub fn on_edit(&mut self, now_ms: u64) {
        self.edited_at = Some(now_ms);
        if matches!(self.phase, Phase::Blocked(_)) {
            self.phase = Phase::Idle;
        }
    }

    /// `text` isn't what is on disk. A new note is dirty once it holds something besides the text it opened with.
    /// While what is on disk isn't known, any text that isn't blank is.
    pub fn dirty(&self, text: &str) -> bool {
        match (&self.target, &self.disk) {
            (_, None) => !blank(text),
            (Target::Note { .. }, Some(disk)) => text != disk,
            (Target::New { .. }, Some(disk)) => !blank(text) && text != disk,
        }
    }

    /// A save should start now: nothing is in flight or in the way, there is something to save, and the column has
    /// been quiet for the debounce since it was edited. A new note also waits for its first line to be finished, or
    /// for `CREATE_IDLE_MS` of quiet, so its file isn't named after half a word. A blocked note is tried again once it
    /// has been blocked for its backoff (`RETRY_MS`, doubling with each failure in a row, at most `RETRY_MAX_MS`); a
    /// blocked creation never is (it could make the note twice). Never for blank text (`begin_save` refuses it), and
    /// never before the first edit.
    pub fn due(&self, text: &str, now_ms: u64) -> bool {
        let Some(edited_at) = self.edited_at else { return false };
        if !self.dirty(text) || blank(text) {
            return false;
        }
        let quiet = now_ms.saturating_sub(edited_at);
        match (&self.phase, &self.target) {
            (Phase::Idle, Target::Note { .. }) => quiet >= AUTOSAVE_MS,
            (Phase::Idle, Target::New { prefill, .. }) => {
                quiet >= CREATE_IDLE_MS || (quiet >= AUTOSAVE_MS && first_line_done(text, prefill))
            }
            (Phase::Blocked(_), Target::Note { .. }) => now_ms.saturating_sub(self.failed_at) >= self.backoff(),
            _ => false,
        }
    }

    /// How long a blocked note waits before it is tried again: `RETRY_MS`, doubled for each failure in a row after the
    /// first, at most `RETRY_MAX_MS`.
    fn backoff(&self) -> u64 {
        let doublings = self.failures.saturating_sub(1).min(4);
        (RETRY_MS << doublings).min(RETRY_MAX_MS)
    }

    /// The save of `text` to run, and the session is `Saving`; `None` while a save is in flight, when there is nothing
    /// to save, or for blank text. In a conflict, only `Resolve::Overwrite` or `KeepBoth` starts one; outside one the
    /// job's resolve is always `Resolve::None`, so nothing is overwritten or copied unasked. A creation carries the
    /// pictures a failed one kept (`create_with`).
    pub fn begin_save(&mut self, text: &str, resolve: Resolve) -> Option<SaveJob> {
        let (stopped, resolve) = match self.phase {
            Phase::Saving => (true, resolve),
            Phase::Conflict => (resolve == Resolve::None, resolve),
            Phase::Idle | Phase::Blocked(_) => (false, Resolve::None),
        };
        if stopped || !self.dirty(text) || blank(text) {
            return None;
        }
        let job = match &self.target {
            Target::Note { note, base_hash } => SaveJob::Edit {
                target: note.clone(),
                base_hash: base_hash.clone(),
                opened: self.disk.clone(),
                body: text.to_string(),
                resolve,
            },
            Target::New { pins, .. } => SaveJob::Create { body: text.to_string(), pins: pins.clone(), pictures: self.pictures.clone() },
        };
        self.phase = Phase::Saving;
        Some(job)
    }

    /// The creation of a note not created yet with `pictures`, now, and the session is `Saving`: a picture attached
    /// before the pause that would create it. `text` is the column's, even blank or as it opened; the pictures' lines go
    /// after it, behind those a failed creation kept. `None` for a note on disk (its pictures are copied into it) and
    /// with no pictures. While a save is in flight it is `None` too (a creation is never started twice), and the
    /// pictures wait for it (`take_waiting`).
    pub fn create_with(&mut self, text: &str, pictures: Vec<PictureSource>) -> Option<SaveJob> {
        let Target::New { pins, .. } = &self.target else { return None };
        if pictures.is_empty() {
            return None;
        }
        if self.phase == Phase::Saving {
            self.waiting.extend(pictures);
            return None;
        }
        let pins = pins.clone();
        self.pictures.extend(pictures);
        let job = SaveJob::Create { body: text.to_string(), pins, pictures: self.pictures.clone() };
        self.phase = Phase::Saving;
        Some(job)
    }

    /// The save of `sent` finished with `r` (a creation comes wrapped as `BlockSave::Saved`). Returns the new note's id
    /// when the text now lives in another note (created, kept both, recreated); `key` names it from then on. Text typed
    /// since `sent` stays dirty, so the next `due` saves it. After a conflict, or a result whose base hash is `NO_HASH`
    /// (the read-back wasn't `sent`), what is on disk isn't known: the column stays dirty, so a resolve always has
    /// something to send, and the next save of a `NO_HASH` note reports the conflict. A save that merged with a change
    /// on disk (`Merged`) is taken as a save of `sent`; the caller then follows the note as written (`disk_changed`).
    pub fn saved(&mut self, sent: &str, r: &BlockSave) -> Option<String> {
        self.failures = 0;
        let s = match r {
            BlockSave::Conflict => {
                self.disk = None;
                self.phase = Phase::Conflict;
                return None;
            }
            BlockSave::Saved(s) | BlockSave::KeptBoth(s) | BlockSave::Recreated { saved: s, .. } | BlockSave::Merged { saved: s, .. } => s,
        };
        let moved_to = match (r, &mut self.target) {
            (BlockSave::Saved(_) | BlockSave::Merged { .. }, Target::Note { note, base_hash }) => {
                // The same note; a moved one was followed by its id.
                note.rel_path = s.note.rel_path.clone();
                *base_hash = s.base_hash.clone();
                None
            }
            _ => Some(self.become_note(s)),
        };
        self.disk = (s.base_hash != NO_HASH).then(|| sent.to_string());
        self.phase = Phase::Idle;
        // A creation landed with the pictures it carried.
        self.pictures.clear();
        moved_to
    }

    /// The note's file changed on disk, read as `disk_body` at `disk_hash` (its stamp then `stamp`), while `editor` is
    /// the column's text: the panel's rules (`follow::follow`), the text last known on disk being the body the column
    /// opened with. `Same`, `Reload` and `Merged` move the session to the file (`base_hash`, `disk`, `stamp`), so
    /// autosave saves a merged text, and a save that met the change (`Saving`) or a conflict is over: the caller shows
    /// the text they give. `Conflict`, as when a save finds the change: autosave stops until a resolve; so does a file
    /// that changed while what is on disk isn't known (`disk` is `None`). A note not created yet has no file: `Same`,
    /// and nothing changes.
    pub fn disk_changed(&mut self, editor: &str, disk_body: &str, disk_hash: &str, stamp: Option<Stamp>) -> DiskChange {
        if matches!(self.target, Target::New { .. }) {
            return DiskChange::Same;
        }
        let change = self.disk.as_deref().map_or(DiskChange::Conflict, |opened| follow(opened, editor, disk_body));
        if change == DiskChange::Conflict {
            self.disk = None;
            self.phase = Phase::Conflict;
        } else {
            self.reload(disk_body, disk_hash, stamp);
        }
        change
    }

    /// The note is the file on disk again, `disk_body` at `disk_hash`, read at `stamp` (Resolve… held the column's
    /// text elsewhere, or the file was followed: `disk_changed`): its next save is checked against that, and a save
    /// that met a change on disk (`Saving`) or a conflict is over.
    pub fn reload(&mut self, disk_body: &str, disk_hash: &str, stamp: Option<Stamp>) {
        let Target::Note { base_hash, .. } = &mut self.target else { return };
        *base_hash = disk_hash.to_string();
        self.disk = Some(disk_body.to_string());
        self.stamp = stamp;
        if matches!(self.phase, Phase::Saving | Phase::Conflict) {
            self.phase = Phase::Idle;
        }
    }

    /// The pictures that waited for the note's creation (`create_with`), in the order attached; none are left. Once it
    /// landed, the caller copies them into the note.
    pub fn take_waiting(&mut self) -> Vec<PictureSource> {
        std::mem::take(&mut self.waiting)
    }

    /// The pictures this edit will never attach, as it ends: those a creation kept from one that failed, and those
    /// waiting for one. Those in a creation still out aren't among them: it may yet land with them.
    pub fn take_unattached(&mut self) -> Vec<PictureSource> {
        let mut out = if self.phase == Phase::Saving { Vec::new() } else { std::mem::take(&mut self.pictures) };
        out.append(&mut self.waiting);
        out
    }

    /// The save failed with `message` at `now_ms`: blocked until the next keystroke, or for a note, until its backoff
    /// is over (`due`). A creation that may still land never comes here; it stays `Saving` until its late result. The
    /// pictures a failed creation carried, and those that waited for it, ride the next one.
    pub fn failed(&mut self, message: String, now_ms: u64) {
        self.phase = Phase::Blocked(message);
        self.failures = self.failures.saturating_add(1);
        self.failed_at = now_ms;
        self.pictures.append(&mut self.waiting);
    }

    fn become_note(&mut self, s: &BlockSaved) -> String {
        self.key = s.note.id.clone();
        self.target = Target::Note { note: s.note.clone(), base_hash: s.base_hash.clone() };
        self.key.clone()
    }
}

fn blank(text: &str) -> bool {
    text.trim().is_empty()
}

/// What the column shows once a note created from `sent` with pictures was written as `written` (their lines after it,
/// `compose_with_links`), the column holding `now` by then: what was written; with text typed since (the creation was
/// late), that text, the same lines after it. A `written` that doesn't start with `sent` leaves `now` alone, and is
/// logged: the pictures' lines are in the note, not in the column.
pub fn created_text(sent: &str, written: &str, now: &str) -> String {
    if now == sent {
        return written.to_string();
    }
    let Some(added) = written.strip_prefix(sent.trim_end()) else {
        log::warn!("a note created with pictures doesn't start with the text sent ({} bytes): its picture lines stay out of the column", sent.len());
        return now.to_string();
    };
    let lines: Vec<String> = added.lines().filter(|l| !l.is_empty()).map(str::to_string).collect();
    compose_with_links(now, &lines)
}

/// A newline the user typed follows a new note's first line that isn't blank. The start text's own newlines, below a
/// line typed above the prefill, don't count.
fn first_line_done(text: &str, prefill: &str) -> bool {
    let start = EditSession::start_text(prefill);
    let typed = text.strip_suffix(start.as_str()).unwrap_or(text);
    typed.split_inclusive('\n').find(|l| !blank(l)).is_some_and(|l| l.ends_with('\n'))
}

/// `run` with every line the selection touches indented or outdented, and where the caret is then. `None` when nothing
/// changes.
///
/// `sel` is the selection's anchor and caret, byte offsets in `run`. A selection that ends at a line's start doesn't
/// take that line. An outdent removes up to four leading spaces, or one tab. The caret stays before the same
/// character in its line (at the line's start when it was in the spaces removed); the selection collapses to it.
pub fn indent(run: &str, sel: (usize, usize), outdent: bool) -> Option<(String, usize)> {
    let (anchor, caret) = (sel.0.min(run.len()), sel.1.min(run.len()));
    let (lo, hi) = (anchor.min(caret), anchor.max(caret));
    let mut out = String::with_capacity(run.len() + INDENT.len());
    let mut new_caret = caret;
    let mut changed = false;
    let mut start = 0;
    for (i, line) in run.split('\n').enumerate() {
        if i > 0 {
            out.push('\n');
        }
        let end = start + line.len();
        let touched = start <= hi && lo <= end && !(lo < hi && hi == start);
        let at = out.len();
        let col = caret.checked_sub(start).filter(|_| caret <= end);
        if !touched {
            out.push_str(line);
            if let Some(col) = col {
                new_caret = at + col;
            }
        } else if outdent {
            let spaces = || line.bytes().take(INDENT.len()).take_while(|&b| b == b' ').count();
            let cut = if line.starts_with('\t') { 1 } else { spaces() };
            changed |= cut > 0;
            out.push_str(&line[cut..]);
            if let Some(col) = col {
                new_caret = at + col.saturating_sub(cut);
            }
        } else {
            changed = true;
            out.push_str(INDENT);
            out.push_str(line);
            if let Some(col) = col {
                new_caret = at + INDENT.len() + col;
            }
        }
        start = end + 1;
    }
    changed.then_some((out, new_caret))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn note(id: &str) -> NoteRefDto {
        NoteRefDto { id: id.into(), rel_path: format!("2026/11/19/{id}.md") }
    }
    fn written(id: &str, hash: &str) -> BlockSaved {
        let rel = PathBuf::from(format!("2026/11/19/{id}.md"));
        BlockSaved { note: note(id), rel, base_hash: hash.into(), written: None, pictures_failed: vec![] }
    }
    fn opened(body: &str) -> EditSession {
        EditSession::existing("n1".into(), note("n1"), "h0".into(), body, None)
    }
    /// The save of `body` over the note `id` at `base_hash`, merging from `opened` (the text last known on disk).
    fn edit_job(id: &str, base_hash: &str, opened: Option<&str>, body: &str, resolve: Resolve) -> Option<SaveJob> {
        let opened = opened.map(str::to_string);
        Some(SaveJob::Edit { target: note(id), base_hash: base_hash.into(), opened, body: body.into(), resolve })
    }

    #[test]
    fn an_edit_is_due_after_the_debounce_and_not_before() {
        let mut s = opened("a");
        assert!(!s.dirty("a"));
        assert!(!s.due("a", 10_000), "an untouched note is never due");
        s.on_edit(0);
        assert!(s.dirty("b"));
        assert!(!s.due("b", 299));
        assert!(s.due("b", 300));
        assert!(!s.due("a", 300), "typed back to the text on disk: nothing to save");
        s.on_edit(1000);
        assert!(!s.due("bc", 1299), "a keystroke restarts the debounce");
        assert!(s.due("bc", 1300));
    }

    #[test]
    fn a_new_note_waits_for_its_first_line_or_two_quiet_seconds() {
        let mut s = EditSession::new_note("add".into(), "", vec![]);
        s.on_edit(0);
        assert!(!s.due("hel", 300));
        assert!(!s.due("hel", 1999));
        assert!(s.due("hel", 2000));
        assert!(!s.due("hello\n", 299));
        assert!(s.due("hello\n", 300));
        assert!(s.due("\n  \nhello\nworld", 300), "the first line that isn't blank counts");

        // The start text's own newlines don't finish the line typed above them.
        let mut p = EditSession::new_note("add".into(), "#work", vec![]);
        p.on_edit(0);
        assert!(!p.due("hel\n\n#work", 300));
        assert!(p.due("hel\n\n#work", 2000));
        assert!(p.due("hello\n\n\n#work", 300));
    }

    #[test]
    fn an_untouched_prefill_is_not_dirty() {
        assert_eq!(EditSession::start_text("#work"), "\n\n#work");
        assert_eq!(EditSession::start_text(""), "");
        let mut s = EditSession::new_note("add".into(), "#work", vec!["notrino://tag/work".into()]);
        assert_eq!(s.key(), "add");
        assert_eq!(s.target(), &Target::New { prefill: "#work".into(), pins: vec!["notrino://tag/work".into()] });
        s.on_edit(0);
        assert!(!s.dirty("\n\n#work"));
        assert!(!s.due("\n\n#work", 5000));
        assert_eq!(s.begin_save("\n\n#work", Resolve::None), None);
        assert!(!s.dirty("  \n "));
        assert_eq!(s.begin_save("  \n ", Resolve::None), None, "blank text is never saved");
        assert_eq!(s.phase(), &Phase::Idle);

        let mut e = opened("a");
        e.on_edit(0);
        assert!(e.dirty(" \n"), "a note emptied in the column differs from its file");
        assert!(!e.due(" \n", 5000));
        assert_eq!(e.begin_save(" \n", Resolve::None), None);
    }

    #[test]
    fn one_save_is_in_flight_at_a_time() {
        let mut s = opened("a");
        s.on_edit(0);
        let job = s.begin_save("ab", Resolve::None);
        assert_eq!(job, edit_job("n1", "h0", Some("a"), "ab", Resolve::None));
        assert_eq!(s.phase(), &Phase::Saving);
        s.on_edit(400);
        assert!(!s.due("abc", 10_000));
        assert_eq!(s.begin_save("abc", Resolve::None), None);
        assert_eq!(s.begin_save("abc", Resolve::Overwrite), None);
        assert_eq!(s.saved("ab", &BlockSave::Saved(written("n1", "h1"))), None);
        assert_eq!(s.phase(), &Phase::Idle);
        assert!(s.begin_save("abc", Resolve::None).is_some());
    }

    #[test]
    fn text_typed_during_a_save_is_saved_next() {
        let mut s = opened("");
        s.on_edit(0);
        assert!(s.begin_save("a", Resolve::None).is_some());
        s.on_edit(100); // "ab" typed while "a" is being written
        assert_eq!(s.saved("a", &BlockSave::Saved(written("n1", "h1"))), None, "the same note: the key stays");
        assert_eq!(s.key(), "n1");
        assert_eq!(s.target(), &Target::Note { note: note("n1"), base_hash: "h1".into() });
        assert!(!s.dirty("a"));
        assert!(s.dirty("ab"));
        assert!(!s.due("ab", 399));
        assert!(s.due("ab", 400));
        assert_eq!(s.begin_save("ab", Resolve::None), edit_job("n1", "h1", Some("a"), "ab", Resolve::None));
    }

    #[test]
    fn a_note_followed_to_its_new_path_is_saved_there_next() {
        let mut s = opened("a");
        s.on_edit(0);
        s.begin_save("ab", Resolve::None);
        let moved = NoteRefDto { id: "n1".into(), rel_path: "Moved/n1.md".into() };
        let r = BlockSaved { rel: PathBuf::from("Moved/n1.md"), note: moved.clone(), ..written("n1", "h1") };
        assert_eq!(s.saved("ab", &BlockSave::Saved(r)), None);
        assert_eq!(s.key(), "n1");
        let next = SaveJob::Edit { target: moved, base_hash: "h1".into(), opened: Some("ab".into()), body: "abc".into(), resolve: Resolve::None };
        assert_eq!(s.begin_save("abc", Resolve::None), Some(next));
    }

    #[test]
    fn a_creation_in_flight_is_never_started_twice() {
        let pins = vec!["notrino://tag/work".to_string()];
        let mut s = EditSession::new_note("add".into(), "#work", pins.clone());
        s.on_edit(0);
        let sent = "hello\n\n\n#work";
        assert!(s.due(sent, 300));
        assert_eq!(s.begin_save(sent, Resolve::None), Some(SaveJob::Create { body: sent.into(), pins, pictures: vec![] }));
        // The notes folder stalls; the user keeps typing for a long while.
        for t in [400, 2_500, 60_000] {
            s.on_edit(t);
            assert!(!s.due("hello world\n\n\n#work", t + 10_000));
            assert_eq!(s.begin_save("hello world\n\n\n#work", Resolve::None), None);
            assert_eq!(s.begin_save("hello world\n\n\n#work", Resolve::KeepBoth), None);
            assert_eq!(s.create_with("hello world\n\n\n#work", vec![PictureSource::File("/p.png".into())]), None);
        }
        assert_eq!(s.phase(), &Phase::Saving);
        // It lands late.
        assert_eq!(s.saved(sent, &BlockSave::Saved(written("new1", "h1"))), Some("new1".to_string()));
        assert_eq!(s.key(), "new1");
        assert_eq!(s.target(), &Target::Note { note: note("new1"), base_hash: "h1".into() });
        assert_eq!(s.phase(), &Phase::Idle);
        assert!(s.due("hello world\n\n\n#work", 60_300));
        assert_eq!(
            s.begin_save("hello world\n\n\n#work", Resolve::None),
            edit_job("new1", "h1", Some(sent), "hello world\n\n\n#work", Resolve::None)
        );
    }

    #[test]
    fn a_conflict_stops_autosave_until_it_is_resolved() {
        let mut s = opened("a");
        s.on_edit(0);
        assert!(s.begin_save("ab", Resolve::None).is_some());
        assert_eq!(s.saved("ab", &BlockSave::Conflict), None);
        assert_eq!(s.phase(), &Phase::Conflict);
        s.on_edit(1000);
        assert_eq!(s.phase(), &Phase::Conflict, "typing doesn't resolve a conflict");
        assert!(!s.due("abc", 10_000));
        assert_eq!(s.begin_save("abc", Resolve::None), None);
        assert_eq!(s.begin_save("abc", Resolve::Overwrite), edit_job("n1", "h0", None, "abc", Resolve::Overwrite));
        assert_eq!(s.phase(), &Phase::Saving);
        s.saved("abc", &BlockSave::Saved(written("n1", "h2")));
        assert_eq!(s.phase(), &Phase::Idle);
        assert!(!s.dirty("abc"));
    }

    #[test]
    fn keeping_both_or_recreating_moves_the_session_to_the_new_note() {
        let mut s = opened("a");
        s.on_edit(0);
        s.begin_save("ab", Resolve::None);
        s.saved("ab", &BlockSave::Conflict);
        assert!(s.begin_save("ab", Resolve::KeepBoth).is_some());
        assert_eq!(s.saved("ab", &BlockSave::KeptBoth(written("copy1", "h1"))), Some("copy1".to_string()));
        assert_eq!(s.key(), "copy1");
        assert_eq!(s.target(), &Target::Note { note: note("copy1"), base_hash: "h1".into() });
        assert_eq!(s.phase(), &Phase::Idle);
        assert!(!s.dirty("ab"));

        let mut r = opened("a");
        r.on_edit(0);
        r.begin_save("ab", Resolve::None);
        let gone = BlockSave::Recreated { saved: written("re1", "h1"), target_missing: true };
        assert_eq!(r.saved("ab", &gone), Some("re1".to_string()));
        assert_eq!(r.key(), "re1");
        assert_eq!(r.target(), &Target::Note { note: note("re1"), base_hash: "h1".into() });
        assert!(r.dirty("abc"));
    }

    #[test]
    fn a_conflict_resolves_even_when_the_text_went_back_to_the_old_one() {
        for resolve in [Resolve::Overwrite, Resolve::KeepBoth] {
            let mut s = opened("a");
            s.on_edit(0);
            s.begin_save("ab", Resolve::None);
            s.saved("ab", &BlockSave::Conflict);
            s.on_edit(1000); // ⌘Z back to the text the session opened with
            assert!(s.dirty("a"), "the file differs from it now");
            assert!(!s.due("a", 10_000));
            assert_eq!(s.begin_save("a", resolve), edit_job("n1", "h0", None, "a", resolve));
        }
    }

    #[test]
    fn a_save_overtaken_by_an_outside_save_surfaces_as_a_conflict() {
        let results = [
            BlockSave::Saved(written("n1", NO_HASH)),
            BlockSave::KeptBoth(written("n1", NO_HASH)),
            BlockSave::Recreated { saved: written("n1", NO_HASH), target_missing: false },
        ];
        for r in results {
            let mut s = opened("a");
            s.on_edit(0);
            s.begin_save("ab", Resolve::None);
            s.saved("ab", &r);
            assert_eq!(s.phase(), &Phase::Idle);
            assert!(s.dirty("ab"), "what is on disk isn't known to be ours: {r:?}");
            assert!(!s.dirty(" \n"), "blank text is never saved");
            assert!(s.due("ab", 300));
            assert_eq!(s.begin_save("ab", Resolve::None), edit_job("n1", NO_HASH, None, "ab", Resolve::None));
            s.saved("ab", &BlockSave::Conflict);
            assert_eq!(s.phase(), &Phase::Conflict, "the bar shows");
        }
        // A creation read back as overtaken, too.
        let mut c = EditSession::new_note("add".into(), "", vec![]);
        c.on_edit(0);
        c.begin_save("hello\n", Resolve::None);
        assert_eq!(c.saved("hello\n", &BlockSave::Saved(written("new1", NO_HASH))), Some("new1".to_string()));
        assert!(c.dirty("hello\n"));
        assert_eq!(c.begin_save("hello\n", Resolve::None), edit_job("new1", NO_HASH, None, "hello\n", Resolve::None));
    }

    /// The file changed under an edit (spec "Open notes"): an untouched column takes it, edits merge with it, and either
    /// way the next save is checked against the file's hash; a save that met the change is over. Edits that don't merge
    /// are a conflict, as a save would find; so is any change while what is on disk isn't known.
    #[test]
    fn a_file_changed_on_disk_moves_the_session_to_it() {
        let mut s = opened("a\nb\nc");
        let at = Stamp { mtime_ns: 1, ctime_ns: 1, size: 7 };
        assert_eq!(s.disk_changed("a\nb\nc", "a\nb\nc\nd", "h1", Some(at)), DiskChange::Reload("a\nb\nc\nd".into()));
        assert_eq!(s.stamp(), Some(at), "the file's stamp as read");
        assert!(!s.dirty("a\nb\nc\nd"));
        s.on_edit(0);
        let merged = "x\nb\nc\nd\ne";
        assert_eq!(s.disk_changed("x\nb\nc\nd", "a\nb\nc\nd\ne", "h2", None), DiskChange::Merged(merged.into()));
        assert!(s.due(merged, 300), "autosave saves it");
        assert_eq!(s.begin_save(merged, Resolve::None), edit_job("n1", "h2", Some("a\nb\nc\nd\ne"), merged, Resolve::None));
        let again = "x\nb\nc\nd\ne\nf";
        assert_eq!(s.disk_changed(merged, "a\nb\nc\nd\ne\nf", "h3", None), DiskChange::Merged(again.into()), "a save met it");
        assert_eq!(s.phase(), &Phase::Idle, "that save is over");
        assert_eq!(s.disk_changed(again, "a\nb\nc\nd\ne\nf", "h4", None), DiskChange::Same, "the body as last read");
        assert_eq!(s.begin_save(again, Resolve::None), edit_job("n1", "h4", Some("a\nb\nc\nd\ne\nf"), again, Resolve::None), "its front matter changed");

        let mut c = opened("a");
        c.on_edit(0);
        assert_eq!(c.disk_changed("mine", "theirs", "h1", Some(at)), DiskChange::Conflict);
        assert_eq!((c.phase(), c.stamp()), (&Phase::Conflict, None), "a conflict doesn't move to the file");
        assert!(!c.due("mine", 10_000));
        assert_eq!(c.begin_save("mine", Resolve::Overwrite), edit_job("n1", "h0", None, "mine", Resolve::Overwrite));
        c.saved("mine", &BlockSave::Saved(written("n1", NO_HASH)));
        assert_eq!(c.disk_changed("mine", "mine, theirs", "h2", None), DiskChange::Conflict, "what is on disk isn't known");

        let mut n = EditSession::new_note("add".into(), "", vec![]);
        assert_eq!(n.disk_changed("x", "y", "h", None), DiskChange::Same, "no file yet");
        assert_eq!(n.phase(), &Phase::Idle);
    }

    /// Resolve…: the note is its file again, the conflict over.
    #[test]
    fn a_reload_ends_a_conflict() {
        let mut s = opened("a");
        s.on_edit(0);
        s.begin_save("ab", Resolve::None);
        s.saved("ab", &BlockSave::Conflict);
        s.reload("theirs", "h1", None);
        assert_eq!(s.phase(), &Phase::Idle);
        assert!(!s.dirty("theirs"));
        assert_eq!(s.target(), &Target::Note { note: note("n1"), base_hash: "h1".into() });
    }

    #[test]
    fn a_resolve_goes_out_only_in_a_conflict() {
        for resolve in [Resolve::Overwrite, Resolve::KeepBoth] {
            let mut s = opened("a");
            s.on_edit(0);
            assert_eq!(s.begin_save("ab", resolve), edit_job("n1", "h0", Some("a"), "ab", Resolve::None));
        }
    }

    #[test]
    fn an_unedited_session_is_never_due() {
        let s = opened("a");
        assert!(s.dirty("a\n"), "a column that joins differently is dirty");
        assert!(!s.due("a\n", 10_000), "but a tick never saves a note nobody edited");
        let n = EditSession::new_note("add".into(), "", vec![]);
        assert!(!n.due("hello\n", 10_000));
    }

    #[test]
    fn a_blocked_save_clears_at_the_next_keystroke_and_retries() {
        let mut s = opened("a");
        s.on_edit(0);
        assert!(s.begin_save("ab", Resolve::None).is_some());
        s.failed("Notes folder isn't available · text kept here".into(), 300);
        assert_eq!(s.phase(), &Phase::Blocked("Notes folder isn't available · text kept here".into()));
        assert!(!s.due("ab", 1000), "not before its backoff");
        s.on_edit(1000);
        assert_eq!(s.phase(), &Phase::Idle);
        assert!(!s.due("abc", 1299));
        assert!(s.due("abc", 1300), "the keystroke's debounce");
        assert_eq!(s.begin_save("abc", Resolve::None), edit_job("n1", "h0", Some("a"), "abc", Resolve::None));
    }

    /// I1: a blocked save of a note is tried again by itself once the session has been blocked for its backoff: 2 s
    /// after the first failure in a row, doubling, at most 30 s. A landed save starts the count again. A new note's
    /// creation is never tried again by itself.
    #[test]
    fn a_blocked_note_retries_after_a_quiet_backoff_and_a_creation_never_does() {
        assert_eq!((RETRY_MS, RETRY_MAX_MS), (2_000, 30_000));
        let mut s = opened("a");
        s.on_edit(0);
        let mut at = 300;
        for wait in [2_000, 4_000, 8_000, 16_000, 30_000, 30_000] {
            assert_eq!(s.begin_save("ab", Resolve::None), edit_job("n1", "h0", Some("a"), "ab", Resolve::None), "{wait}");
            s.failed("x".into(), at);
            assert!(!s.due("ab", at + wait - 1), "{wait}");
            assert!(s.due("ab", at + wait), "{wait}");
            assert!(!s.due(" \n", at + wait), "never blank text");
            at += wait;
        }
        assert!(s.begin_save("ab", Resolve::None).is_some());
        s.saved("ab", &BlockSave::Saved(written("n1", "h1")));
        assert!(!s.due("ab", at + 100_000), "saved: nothing to retry");
        s.on_edit(at);
        assert!(s.begin_save("abc", Resolve::None).is_some());
        s.failed("x".into(), at + 300);
        assert!(!s.due("abc", at + 2_299));
        assert!(s.due("abc", at + 2_300), "landed: the count starts again");

        let mut n = EditSession::new_note("add".into(), "", vec![]);
        n.on_edit(0);
        assert!(n.begin_save("hello\n", Resolve::None).is_some());
        n.failed("x".into(), 300);
        for t in [2_300, 60_000, 1_000_000] {
            assert!(!n.due("hello\n", t), "{t}");
        }
    }

    /// A picture attached to a note not created yet creates it now, even with nothing typed, the pictures going with
    /// the text. Never a note on disk (its pictures are copied in), never without pictures, and never while a creation
    /// is out.
    #[test]
    fn a_picture_creates_a_new_note_now() {
        let pic = PictureSource::File(PathBuf::from("/pictures/p.png"));
        let pins = vec!["notrino://tag/work".to_string()];
        let mut s = EditSession::new_note("add".into(), "#work", pins.clone());
        assert_eq!(s.create_with("\n\n#work", vec![]), None, "no pictures");
        assert_eq!(s.phase(), &Phase::Idle);
        let job = SaveJob::Create { body: "\n\n#work".into(), pins, pictures: vec![pic.clone()] };
        assert_eq!(s.create_with("\n\n#work", vec![pic.clone()]), Some(job), "the untouched prefill too");
        assert_eq!(s.phase(), &Phase::Saving);
        let q = PictureSource::File(PathBuf::from("/pictures/q.png"));
        assert_eq!(s.create_with("\n\n#work", vec![q.clone()]), None, "one creation at a time: q waits for it");
        assert_eq!(s.take_waiting(), std::slice::from_ref(&q));
        assert_eq!(s.take_waiting(), [], "taken");
        s.create_with("\n\n#work", vec![q.clone()]);
        assert_eq!(s.saved("\n\n#work\n\n![](p.png)", &BlockSave::Saved(written("new1", "h1"))), Some("new1".to_string()));
        assert!(!s.dirty("\n\n#work\n\n![](p.png)"), "what was written is on disk");
        assert_eq!(s.take_waiting(), [q], "still waiting once it lands, for the caller to copy in");
        assert_eq!(s.take_unattached(), [], "the creation's own went into the note");
        assert_eq!(s.create_with("x", vec![pic.clone()]), None, "a note on disk now");
        let mut blank = EditSession::new_note("add".into(), "", vec![]);
        let job = SaveJob::Create { body: String::new(), pins: vec![], pictures: vec![pic.clone()] };
        assert_eq!(blank.create_with("", vec![pic.clone()]), Some(job), "nothing typed");
        assert_eq!(opened("a").create_with("a", vec![pic]), None);
    }

    /// A failed creation keeps its pictures, and those that waited for it, for the next one: the next creation (the
    /// user's, or the debounce's) carries them, until one lands. An edit that ends before then never attached them; one
    /// that ends while a creation is out leaves that creation's to it.
    #[test]
    fn a_failed_creation_keeps_its_pictures_for_the_next() {
        let pic = |n: &str| PictureSource::File(PathBuf::from(format!("/pictures/{n}")));
        let mut s = EditSession::new_note("add".into(), "", vec![]);
        assert!(s.create_with("hi", vec![pic("p.png")]).is_some());
        assert_eq!(s.create_with("hi", vec![pic("q.png")]), None, "q waits");
        s.failed("Notes folder isn't available · text kept here".into(), 300);
        let both = vec![pic("p.png"), pic("q.png")];
        s.on_edit(1000);
        assert_eq!(s.begin_save("hi there", Resolve::None), Some(SaveJob::Create { body: "hi there".into(), pins: vec![], pictures: both.clone() }));
        assert_eq!(s.take_unattached(), [], "the creation out may yet land with them");
        s.failed("again".into(), 1300);
        let all = vec![pic("p.png"), pic("q.png"), pic("r.png")];
        assert_eq!(s.create_with("hi there", vec![pic("r.png")]), Some(SaveJob::Create { body: "hi there".into(), pins: vec![], pictures: all.clone() }));
        s.failed("again".into(), 1600);
        assert_eq!(s.take_unattached(), all, "the edit ends: never attached");
    }

    /// The column takes what a creation with pictures wrote; text typed while it was out stays, the pictures' lines
    /// after it as the creation put them.
    #[test]
    fn a_note_created_with_pictures_keeps_what_was_typed_meanwhile() {
        let w = "hi\n\n![](a.assets/p.png)\n![](a.assets/q.png)";
        assert_eq!(created_text("hi\n", w, "hi\n"), w, "nothing typed since: what was written");
        assert_eq!(created_text("hi\n", w, "hi there\n"), "hi there\n\n![](a.assets/p.png)\n![](a.assets/q.png)");
        assert_eq!(created_text("", "![](a.assets/p.png)", "x"), "x\n\n![](a.assets/p.png)");
        assert_eq!(created_text("", "![](a.assets/p.png)", ""), "![](a.assets/p.png)");
    }

    /// A note written as something that doesn't start with the text sent (it can't be read back as sent) leaves the
    /// column with the text typed since, without the pictures' lines: the log says so.
    #[test]
    fn a_written_note_that_doesnt_follow_the_text_sent_is_logged() {
        let (text, warned) = crate::logfile::warnings_from(|| created_text("hi\n", "other\n\n![](a.assets/p.png)", "hi there\n"));
        assert_eq!(text, "hi there\n");
        assert_eq!(warned.len(), 1, "{warned:?}");
    }

    fn day(n: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 11, n).unwrap()
    }

    #[test]
    fn the_add_row_is_on_today_day_tag_and_project_pages_only() {
        for p in [Page::Today, Page::Day(day(5)), Page::Tag("work".into()), Page::Project("jot".into())] {
            assert!(has_add_row(&p), "{p:?}");
        }
        for p in [Page::App("com.apple.Terminal".into()), Page::Search("okapi".into()), Page::Suggested("dotfiles".into())] {
            assert!(!has_add_row(&p), "{p:?}");
        }
        assert_eq!(ADD_HERE, "Write a note here");
    }

    #[test]
    fn the_prefill_puts_the_new_note_on_the_page_it_was_written_from() {
        let today = day(18);
        let rule = |tag: Option<&str>| ProjectRule {
            slug: "jot".into(),
            name: "Jot [app]".into(),
            matches: "jot".into(),
            bundles: vec![],
            tag: tag.map(String::from),
        };
        let jot = Page::Project("jot".into());
        assert_eq!(add_prefill(&Page::Today, today, None, None), None);
        assert_eq!(add_prefill(&Page::Tag("work".into()), today, None, Some("Work")).as_deref(), Some("#Work"));
        assert_eq!(add_prefill(&Page::Tag("work".into()), today, None, None).as_deref(), Some("#work"), "its key");
        assert_eq!(add_prefill(&jot, today, Some(&rule(Some("jot"))), None).as_deref(), Some("#jot"));
        let link = add_prefill(&jot, today, Some(&rule(None)), None);
        assert_eq!(link.as_deref(), Some(r"[Jot \[app\]](notrino://project/jot)"), "a link to the page, its name escaped");
        assert_eq!(add_prefill(&jot, today, None, None).as_deref(), Some("[jot](notrino://project/jot)"), "no rule: its slug");
        let fifth = add_prefill(&Page::Day(day(5)), today, None, None);
        assert_eq!(fifth.as_deref(), Some("[Nov 5, 2026](notrino://day/2026-11-05)"));
        let later = add_prefill(&Page::Day(day(20)), today, None, None);
        assert_eq!(later.as_deref(), Some("[Nov 20, 2026](notrino://day/2026-11-20)"), "a future day too");
        assert_eq!(add_prefill(&Page::Day(today), today, None, None), None, "today's own is Today");
        for p in [Page::App("com.apple.Terminal".into()), Page::Search("okapi".into()), Page::Suggested("jot".into())] {
            assert_eq!(add_prefill(&p, today, Some(&rule(Some("jot"))), Some("x")), None, "{p:?}: no add row");
        }
    }

    /// A draft of a note written about a page links to it two lines down, however the text ends.
    #[test]
    fn a_page_link_goes_two_lines_below_the_text() {
        let link = page_link(&PageUri::Day(day(5)), "Wed, Nov 5");
        assert_eq!(link, "[Nov 5, 2026](notrino://day/2026-11-05)", "a day by its date");
        assert_eq!(page_link(&PageUri::Tag("work".into()), "#Work"), "[#Work](notrino://tag/work)", "else its title");
        for text in ["a", "a\n", "a\n\n"] {
            assert_eq!(with_link(text, "L"), "a\n\nL", "{text:?}");
        }
    }

    #[test]
    fn indent_and_outdent_work_on_every_selected_line() {
        assert_eq!(indent("a\nb", (0, 3), false), Some(("    a\n    b".to_string(), 11)));
        assert_eq!(indent("    a\n    b", (0, 11), true), Some(("a\nb".to_string(), 3)));
        let tab = indent("\t\ta\nb", (1, 1), true);
        assert_eq!(tab, Some(("\ta\nb".to_string(), 0)), "a tab-indented line loses one tab");
        assert_eq!(indent("a", (0, 1), true), None);
        assert_eq!(indent("a\n  b", (0, 0), true), None, "only the lines the selection touches");
        assert_eq!(indent("  a", (0, 3), true), Some(("a".to_string(), 1)), "fewer than four spaces all go");
        assert_eq!(indent("      a", (7, 7), true), Some(("  a".to_string(), 3)), "at most four spaces go");
    }

    #[test]
    fn the_caret_keeps_its_place_in_its_line() {
        // A caret alone: its line only, the caret stays before the same character.
        assert_eq!(indent("ab\ncd\nef", (4, 4), false), Some(("ab\n    cd\nef".to_string(), 8)));
        assert_eq!(indent("ab\ncd", (3, 3), false), Some(("ab\n    cd".to_string(), 7)));
        // A caret inside the spaces an outdent removes goes to the line's start.
        assert_eq!(indent("x\n    cd", (4, 4), true), Some(("x\ncd".to_string(), 2)));
        // A selection collapses to its caret, wherever its anchor is.
        assert_eq!(indent("ab\ncd", (5, 1), false), Some(("    ab\n    cd".to_string(), 5)));
        // A selection that ends at a line's start doesn't take that line.
        assert_eq!(indent("ab\ncd\nef", (0, 6), false), Some(("    ab\n    cd\nef".to_string(), 14)));
        // The empty line after a final newline is a line.
        assert_eq!(indent("ab\n", (3, 3), false), Some(("ab\n    ".to_string(), 7)));
        // CRLF lines keep their endings.
        assert_eq!(indent("ab\r\ncd", (0, 6), false), Some(("    ab\r\n    cd".to_string(), 14)));
    }
}
