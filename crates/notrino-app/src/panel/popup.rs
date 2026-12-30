//! The popup at the caret: the `#` tags, the search bar's `app:` / `project:` names, and the `[[` / `@@` link picker.
//! What it lists for a text and a caret, the row selected, and what picking one writes. Where it shows, its keys and its
//! look are the UI's.

use std::ops::Range;
use std::path::Path;

use chrono::NaiveDate;

use crate::appstate::AppState;
use crate::linkpick::{self, PickRow, Sources};
use crate::panel::search::{accept_name_in_query, accept_tag_in_query, match_names, match_tags, search_name_query, search_tag_query, tag_query, NameOp};
use crate::service::{self, TagCountDto};

/// Most rows it shows.
pub const ROWS: usize = 8;
// One popup, sized for one row limit in every mode.
const _: () = assert!(ROWS == linkpick::MAX_ROWS);

/// Which opener the one popup serves: a `#` tag, an `app:` / `project:` name in search (for that operator), or a `[[` /
/// `@@` link.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Tag,
    Name(NameOp),
    Link,
}

impl Mode {
    /// What its rows are, as the popup's accessible name says ("Tag suggestions"); a link picker names its own.
    pub fn names(self) -> &'static str {
        match self {
            Mode::Tag | Mode::Link => "Tag",
            Mode::Name(NameOp::App) => "App",
            Mode::Name(NameOp::Project) => "Project",
        }
    }
}

/// Which field the text is from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    /// The editor: compose's, an append's or a note's. `read_only`: a note that can't be edited, which opens no popup.
    Editor { read_only: bool },
    /// The search bar: tags, and `app:` / `project:` names.
    Search,
}

/// A row: a tag and its note count, an app and its note count, a project (no detail), or a link's pick and what it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub label: String,
    pub detail: String,
}

/// What `Popup::accept` asks of the UI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Accepted {
    /// `insert` goes in place of the bytes in `range`, as one undoable edit in the editor, the caret after it.
    Edit { range: Range<usize>, insert: String },
    /// The search bar's new query, and the caret's byte offset in it.
    Query { text: String, caret: usize },
    /// It closed, nothing goes in, and the key is still taken: a stale popup over the search bar (so Enter never opens
    /// the selected hit).
    Closed,
    /// Nothing goes in, the key is taken, and the popup stays: the hint row.
    Taken,
    /// It closed, and the key is the editor's: the caret left what the rows were for.
    NotOurs,
}

/// The popup, and what it holds between keystrokes. The tags and the names load once per opening; the link sources once
/// per link query.
#[derive(Default)]
pub struct Popup {
    open: bool,
    mode: Mode,
    /// The rows shown last and the one selected. They stay after a close: a popup that fades out still shows them, and
    /// takes a click on one.
    rows: Vec<Row>,
    selected: usize,
    hint: bool,
    /// Tag mode: the tags as loaded, and those shown.
    tags: Vec<TagCountDto>,
    shown: Vec<TagCountDto>,
    /// Name mode: the `(name, detail)` of each name its operator completes, as loaded.
    names: Vec<(String, String)>,
    /// Link mode: the opener of the query `sources` were loaded for, kept while that query lasts, open or closed
    /// (`forget_link_sources` ends it); `sources` is `None` when that load failed.
    loaded_for: Option<usize>,
    sources: Option<Sources>,
    /// Link mode: the picks of the rows, and the query they are for (`linkpick::link_query`'s answer).
    picks: Vec<PickRow>,
    link_at: Option<(usize, String)>,
    loads: usize,
    /// How many times the tags or the names were loaded.
    #[cfg(test)]
    lists: usize,
}

impl Popup {
    /// The text or the caret changed (the caret collapsed; with a selection the UI closes the popup and forgets the
    /// link sources). Opens, refreshes or closes it for the text before `caret`; true when it is open, its first row
    /// selected. In the editor: the link picker for a `[[` or `@@` query (it wins over a `#word` at the same caret),
    /// else the tags for a `#word`. In search: the tags for a `#name` that starts a term, else the names for the
    /// `app:` / `project:` term the caret is in.
    pub fn update(&mut self, st: &AppState, field: Field, text: &str, caret: usize, today: NaiveDate) -> bool {
        self.open = match field {
            Field::Editor { read_only: true } => {
                self.forget_link_sources();
                false
            }
            Field::Editor { read_only: false } => {
                if let Some((opener, query)) = linkpick::link_query(text, caret) {
                    self.list_links(st, opener, query, today)
                } else {
                    self.forget_link_sources();
                    tag_query(text, caret).is_some_and(|(_, name)| self.list_tags(st, &name, true))
                }
            }
            Field::Search => {
                if let Some((_, name)) = search_tag_query(text, caret) {
                    self.list_tags(st, &name, false)
                } else if let Some((op, _, typed)) = search_name_query(text, caret) {
                    self.list_names(st, op, &typed)
                } else {
                    false
                }
            }
        };
        self.open
    }

    /// Lists the tags that start with `name`. With no tags at all it is the hint row, when `hint_row`. The tags load
    /// unless the popup is open on tags already. False when there is nothing to show, a load that failed among it.
    fn list_tags(&mut self, st: &AppState, name: &str, hint_row: bool) -> bool {
        if !(self.open && self.mode == Mode::Tag) {
            #[cfg(test)]
            {
                self.lists += 1;
            }
            let Ok(tags) = service::tags_logic(st) else { return false };
            self.tags = tags;
        }
        self.shown = match_tags(&self.tags, name, ROWS);
        let rows = self.shown.iter().map(|t| Row { label: format!("#{}", t.display), detail: t.count.to_string() }).collect();
        self.list(Mode::Tag, hint_row && self.tags.is_empty(), rows)
    }

    /// Lists the names `op` completes that contain `typed`: apps from the index, with their note counts, or projects from
    /// their rules. There is no hint row. The names load unless the popup is open on `op`'s already.
    fn list_names(&mut self, st: &AppState, op: NameOp, typed: &str) -> bool {
        if !(self.open && self.mode == Mode::Name(op)) {
            #[cfg(test)]
            {
                self.lists += 1;
            }
            self.names = match op {
                NameOp::App => {
                    let Ok(apps) = service::apps_logic(st) else { return false };
                    apps.into_iter().map(|a| (a.display, a.count.to_string())).collect()
                }
                NameOp::Project => crate::projects::pick_list(st).into_iter().map(|(_, name)| (name, String::new())).collect(),
            };
        }
        let rows = match_names(&self.names, typed, ROWS).into_iter().map(|(label, detail)| Row { label, detail }).collect();
        self.list(Mode::Name(op), false, rows)
    }

    /// Lists the candidates for `query`, typed after the `[[` or `@@` at byte `opener`. There is no hint row. What it
    /// searches loads once per query, not per keystroke: the first keystroke of the query at `opener` loads it, and the
    /// rest reuse it, the popup open or closed. A load that fails is logged once and lists nothing for the rest of that
    /// query. Past the newest notes it loads, each new query text is one indexed search (`linkpick::top_up`), its failure
    /// logged.
    fn list_links(&mut self, st: &AppState, opener: usize, query: String, today: NaiveDate) -> bool {
        if self.loaded_for != Some(opener) {
            self.sources = linkpick::load_sources(st).map_err(|e| log::warn!("link picker: {e}")).ok();
            self.loaded_for = Some(opener);
            self.loads += 1;
        }
        let Some(src) = self.sources.as_mut() else { return false };
        if let Err(e) = linkpick::top_up(st, src, &query) {
            log::warn!("link picker: {e}");
        }
        self.picks = linkpick::candidates(src, &query, today);
        self.link_at = Some((opener, query));
        let rows = self.picks.iter().map(|r| Row { label: r.label.clone(), detail: r.detail.clone() }).collect();
        self.list(Mode::Link, false, rows)
    }

    /// The rows are `rows` now, the first selected. True when there is something to show.
    fn list(&mut self, mode: Mode, hint: bool, rows: Vec<Row>) -> bool {
        (self.mode, self.hint, self.rows, self.selected) = (mode, hint, rows, 0);
        self.hint || !self.rows.is_empty()
    }

    /// Open, unless the UI closed it itself since and hasn't said so (`close`).
    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// The link picker, which is wider.
    pub fn wide(&self) -> bool {
        self.mode == Mode::Link
    }

    /// The rows, at most `ROWS`; none on the hint row.
    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    /// It shows the one hint row: the notes have no tags at all (the editor only).
    pub fn hint(&self) -> bool {
        self.hint
    }

    /// The row selected (0 on the hint row, which can't be).
    pub fn selected(&self) -> usize {
        self.selected
    }

    /// ↑ or ↓: the selection moves a row, and wraps. True when the key is taken: whenever the popup is open, on the hint
    /// row too.
    pub fn step(&mut self, down: bool) -> bool {
        let n = self.rows.len();
        if self.open && n > 0 {
            self.selected = (self.selected + if down { 1 } else { n - 1 }) % n;
        }
        self.open
    }

    /// Row `i` picked (Enter or Tab on the selected one, or a click), with the field's text and caret as they are now.
    /// A tag replaces the `#typed` before the caret with `#display`, with no space after it; in search the query takes
    /// `#display ` (one space, so the tag searches exactly), or a name in its `app:` / `project:` term. A link replaces
    /// the whole query its rows were for (`linkpick::accept_range`) with Markdown relative to `note_dir`, the folder of
    /// the note being edited or appended to; `None` in compose, whose links climb to the root
    /// (`linkpick::link_markdown`), as the day folder the draft lands in is the day it is saved on. The popup closes,
    /// except on the hint row (`Accepted::Taken`).
    pub fn accept(&mut self, field: Field, text: &str, caret: usize, i: usize, note_dir: Option<&Path>) -> Accepted {
        if self.open && self.hint {
            return Accepted::Taken;
        }
        self.open = false;
        match field {
            Field::Search => self.accept_in_query(text, caret, i).map_or(Accepted::Closed, |(text, caret)| Accepted::Query { text, caret }),
            Field::Editor { .. } => {
                let edit = if self.mode == Mode::Link { self.accept_link(text, caret, i, note_dir) } else { self.accept_tag(text, caret, i) };
                edit.map_or(Accepted::NotOurs, |(range, insert)| Accepted::Edit { range, insert })
            }
        }
    }

    /// Row `i`'s tag in place of the `#word` the caret is at the end of; `None` without either.
    fn accept_tag(&self, text: &str, caret: usize, i: usize) -> Option<(Range<usize>, String)> {
        let tag = self.shown.get(i)?;
        let (hash, _) = tag_query(text, caret)?;
        Some((hash..caret, format!("#{}", tag.display)))
    }

    /// Row `i`'s link in place of the query the rows were for, which ends; `None` when `text` no longer holds that query
    /// or the caret is outside it.
    fn accept_link(&mut self, text: &str, caret: usize, i: usize, note_dir: Option<&Path>) -> Option<(Range<usize>, String)> {
        let pick = &self.picks.get(i)?.pick;
        let range = linkpick::accept_range(text, caret, self.link_at.as_ref()?)?;
        let link = linkpick::link_markdown(pick, note_dir);
        self.forget_link_sources();
        Some((range, link))
    }

    /// The search bar's query `q` with row `i` in the term the caret is in, and the new caret; `None` when it is in none
    /// the rows were for.
    fn accept_in_query(&self, q: &str, caret: usize, i: usize) -> Option<(String, usize)> {
        match self.mode {
            Mode::Tag => {
                let (hash, _) = search_tag_query(q, caret)?;
                Some(accept_tag_in_query(q, hash, caret, &self.shown.get(i)?.display))
            }
            Mode::Name(op) => {
                let (_, start, _) = search_name_query(q, caret).filter(|&(now, _, _)| now == op)?;
                Some(accept_name_in_query(q, start, caret, op, &self.rows.get(i)?.label))
            }
            Mode::Link => None,
        }
    }

    /// It closes, or the UI closed it (Esc, a click outside, another view). The link sources stay for the rest of their
    /// query.
    pub fn close(&mut self) {
        self.open = false;
    }

    /// Ends the link picker's query: the next `[[` or `@@` loads what it searches again. `update` and `accept` do it as
    /// the query is left or answered; the UI after a save, a hide and a change in the notes folder.
    pub fn forget_link_sources(&mut self) {
        (self.loaded_for, self.sources) = (None, None);
    }

    /// How many times the link sources were loaded.
    pub fn loads(&self) -> usize {
        self.loads
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use chrono::{DateTime, FixedOffset};
    use notrino_core::note::{parse_note, ParsedNote};
    use notrino_core::projects::{ProjectRule, ProjectSet};
    use notrino_core::Settings;

    use super::*;

    const EDITOR: Field = Field::Editor { read_only: false };
    const GC: &str = "2026-11-05T09:42";

    fn today() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 11, 16).unwrap()
    }

    fn at(s: &str) -> DateTime<FixedOffset> {
        DateTime::parse_from_rfc3339(&format!("{s}:00-08:00")).unwrap()
    }

    /// The app on an empty notes folder.
    fn app() -> (tempfile::TempDir, AppState) {
        let d = tempfile::tempdir().unwrap();
        let st = AppState::open(Settings { root: d.path().to_path_buf(), ..Default::default() }).unwrap();
        (d, st)
    }

    /// Saves and indexes `text` as a note written at `when` (`2026-11-05T09:42`).
    fn note(st: &AppState, text: &str, when: &str) {
        let r = service::save_logic(st, text, None, false, &[], at(when)).unwrap();
        service::index_saved(st, &r.rel);
    }

    fn seed_tags(st: &AppState) {
        for (i, t) in ["a #work", "b #work", "c #home", "d #wine"].iter().enumerate() {
            note(st, t, &format!("2026-11-05T09:0{i}"));
        }
    }

    /// `app`, with three tags on four notes.
    fn tagged() -> (tempfile::TempDir, AppState) {
        let (d, st) = app();
        seed_tags(&st);
        (d, st)
    }

    /// `app`, with a note from Google Chrome and the project "Home office".
    fn named() -> (tempfile::TempDir, AppState) {
        let (d, st) = app();
        let rule = ProjectRule { slug: "home-office".into(), name: "Home office".into(), matches: "home office".into(), bundles: vec![], tag: None };
        *st.projects.write().unwrap() = Some(Arc::new(ProjectSet { rules: vec![rule], ..Default::default() }));
        std::fs::write(d.path().join("c.md"), "---\napp_context: {app: Google Chrome, bundle: com.google.Chrome, window: Inbox}\n---\nmail\n").unwrap();
        service::index_saved(&st, Path::new("c.md"));
        (d, st)
    }

    /// `text` in `field`, the caret at its end.
    fn typed(p: &mut Popup, st: &AppState, field: Field, text: &str) -> bool {
        p.update(st, field, text, text.len(), today())
    }

    fn labels(p: &Popup) -> Vec<&str> {
        p.rows().iter().map(|r| r.label.as_str()).collect()
    }

    fn details(p: &Popup) -> Vec<&str> {
        p.rows().iter().map(|r| r.detail.as_str()).collect()
    }

    /// `text` once the selected row is accepted into the editor at `caret`, for a note in `note_dir`; the popup closed.
    fn accepted(p: &mut Popup, text: &str, caret: usize, note_dir: Option<&Path>) -> String {
        let Accepted::Edit { range, insert } = p.accept(EDITOR, text, caret, p.selected(), note_dir) else { panic!("an edit of {text:?}") };
        assert!(!p.is_open());
        format!("{}{insert}{}", &text[..range.start], &text[range.end..])
    }

    /// The selected row accepted into the search bar's `q` at `caret`; the popup closed.
    fn queried(p: &mut Popup, q: &str, caret: usize) -> (String, usize) {
        let Accepted::Query { text, caret } = p.accept(Field::Search, q, caret, p.selected(), None) else { panic!("a query from {q:?}") };
        assert!(!p.is_open());
        (text, caret)
    }

    // ---- tags

    #[test]
    fn a_hash_and_a_letter_open_the_tag_rows_and_a_bare_hash_does_not() {
        let (_d, st) = tagged();
        let mut p = Popup::default();
        assert!(!typed(&mut p, &st, EDITOR, "#"));
        assert!(typed(&mut p, &st, EDITOR, "#wo") && p.is_open());
        assert_eq!((labels(&p), details(&p)), (vec!["#work"], vec!["2"]));
        assert_eq!((p.mode(), p.wide(), p.hint(), p.selected()), (Mode::Tag, false, false, 0));
        assert!(!typed(&mut p, &st, EDITOR, "#zzz") && !p.is_open(), "no tag matches: closed");
    }

    #[test]
    fn at_most_eight_rows_with_counts() {
        let (_d, st) = app();
        note(&st, "#t0 #t1 #t2 #t3 #t4 #t5 #t6 #t7 #t8 #t9", GC);
        note(&st, "#t0 again", GC);
        let mut p = Popup::default();
        assert!(typed(&mut p, &st, EDITOR, "#t"));
        assert_eq!(p.rows().len(), 8);
        assert_eq!((labels(&p)[0], &details(&p)[..2]), ("#t0", &["2", "1"][..]));
        assert_eq!(ROWS, 8);
    }

    #[test]
    fn no_tags_shows_the_hint_row_and_accept_does_nothing() {
        let (_d, st) = app();
        let mut p = Popup::default();
        assert!(typed(&mut p, &st, EDITOR, "#a"));
        assert!(p.hint() && p.rows().is_empty());
        assert!(p.step(true) && p.step(false), "↑ and ↓ are taken, and pick nothing");
        assert_eq!(p.selected(), 0);
        assert_eq!(p.accept(EDITOR, "#a", 2, 0, None), Accepted::Taken);
        assert!(p.is_open() && p.hint(), "and the hint stays");
        note(&st, "x #ab", GC);
        p.close();
        assert!(typed(&mut p, &st, EDITOR, "#a") && !p.hint());
        assert_eq!(labels(&p), ["#ab"]);
    }

    #[test]
    fn the_selection_wraps_both_ways() {
        let (_d, st) = tagged();
        let mut p = Popup::default();
        assert!(!p.step(true), "closed: the key is the editor's");
        typed(&mut p, &st, EDITOR, "#w");
        assert_eq!(labels(&p), ["#work", "#wine"]);
        let mut step = |down| {
            assert!(p.step(down));
            p.selected()
        };
        assert_eq!([step(true), step(false), step(false), step(true)], [1, 0, 1, 0]);
        step(true);
        assert_eq!(accepted(&mut p, "#w", 2, None), "#wine");
        typed(&mut p, &st, EDITOR, "#w");
        assert_eq!(p.selected(), 0, "the first row again");
    }

    #[test]
    fn accepting_replaces_the_typed_tag_with_no_space_added() {
        let (_d, st) = tagged();
        let mut p = Popup::default();
        for (text, caret, want) in [("#wo", 3, "#work"), ("see #ho", 7, "see #home"), ("#wo, lunch", 3, "#work, lunch"), ("👩‍👩‍👧 #wo", 22, "👩‍👩‍👧 #work")] {
            assert!(p.update(&st, EDITOR, text, caret, today()), "{text}");
            assert_eq!(accepted(&mut p, text, caret, None), want);
        }
        // The caret left the word with no edit: it closes, and the key is the editor's.
        assert!(typed(&mut p, &st, EDITOR, "see #ho"));
        assert_eq!(p.accept(EDITOR, "see #ho", 2, 0, None), Accepted::NotOurs);
        assert!(!p.is_open());
    }

    /// The tags and the names load as the popup opens, never on a key while it stays open: one loaded per opening, for a
    /// tag, an app or a project, and one more when it changes from one kind to another.
    #[test]
    fn tags_and_names_load_once_per_opening() {
        let (_d, st) = named();
        note(&st, "a #work", GC);
        let mut p = Popup::default();
        assert!(!typed(&mut p, &st, EDITOR, "no tag here"));
        assert_eq!(p.lists, 0, "nothing to look up");
        for text in ["#w", "#wo", "#wor", "#wo", "#w"] {
            assert!(typed(&mut p, &st, EDITOR, text));
        }
        assert_eq!(p.lists, 1);
        note(&st, "b #walk", GC);
        assert!(typed(&mut p, &st, EDITOR, "#w"));
        assert_eq!((labels(&p), p.lists), (vec!["#work"], 1), "as loaded when it opened");
        p.close();
        assert!(typed(&mut p, &st, EDITOR, "#w"));
        assert_eq!((p.rows().len(), p.lists), (2, 2), "opened again: loaded again");
        for text in ["app:", "app:c", "app:ch"] {
            assert!(typed(&mut p, &st, Field::Search, text));
        }
        assert_eq!(p.lists, 3);
        for text in ["project:", "project:h"] {
            assert!(typed(&mut p, &st, Field::Search, text));
        }
        assert_eq!(p.lists, 4, "the other operator");
        assert!(typed(&mut p, &st, Field::Search, "#w") && typed(&mut p, &st, Field::Search, "#wo"));
        assert_eq!((p.lists, p.loads()), (5, 0), "and back to tags; no link sources");
    }

    /// An index that can't be read opens nothing, closes a popup up over another kind of row, and is asked once per link
    /// query.
    #[test]
    fn a_load_that_fails_opens_nothing() {
        let (_d, st) = tagged();
        let mut p = Popup::default();
        assert!(typed(&mut p, &st, EDITOR, "#wo"));
        st.index_reset.store(true, std::sync::atomic::Ordering::SeqCst); // it was rebuilt once already: not again
        crate::appstate::damage_index(st.index_path.as_deref().unwrap());
        for text in ["#wo [[", "#wo [[w", "#wo [[wo"] {
            assert!(!typed(&mut p, &st, EDITOR, text) && !p.is_open(), "{text}");
        }
        assert_eq!(p.loads(), 1);
        assert!(!typed(&mut p, &st, EDITOR, "#wo"), "nor the tags");
        assert!(!typed(&mut p, &st, Field::Search, "app:"), "nor the apps");
    }

    // ---- links

    #[test]
    fn two_brackets_and_two_ats_open_the_link_rows() {
        let (_d, st) = app();
        note(&st, "older note", "2026-11-10T09:00");
        note(&st, "newer note #Work", "2026-11-12T09:00");
        let mut p = Popup::default();
        assert!(typed(&mut p, &st, EDITOR, "[["));
        assert_eq!(labels(&p), ["Today", "Yesterday", "newer note #Work", "older note"]);
        assert_eq!(details(&p), ["day", "day", "Nov 12", "Nov 10"]);
        assert_eq!((p.mode(), p.wide(), p.hint(), p.selected()), (Mode::Link, true, false, 0));
        assert!(!typed(&mut p, &st, EDITOR, "[[zzzz"), "nothing matches: closed, with no hint row");
        assert!(typed(&mut p, &st, EDITOR, "@@wo"));
        assert_eq!((labels(&p)[0], details(&p)[0]), ("#Work", "tag"));
        assert_eq!(accepted(&mut p, "@@wo", 4, None), "[#Work](notrino://tag/work)");
        // A `[[` after a `#word` turns the tags into links, and back once it is deleted.
        assert!(typed(&mut p, &st, EDITOR, "#wo") && !p.wide());
        assert!(typed(&mut p, &st, EDITOR, "#wo [[") && p.wide());
        assert!(typed(&mut p, &st, EDITOR, "#wo") && !p.wide());
        assert_eq!(labels(&p), ["#Work"]);
    }

    /// One load per query, the popup open or closed. Leaving the query, or being told to forget (a save, a hide, a change
    /// in the notes folder), ends it: the same opener loads again.
    #[test]
    fn link_sources_load_once_per_query() {
        let (_d, st) = app();
        note(&st, "GC windows", GC);
        let mut p = Popup::default();
        let whole = "[[zzzzabcd";
        for n in 2..=whole.len() {
            typed(&mut p, &st, EDITOR, &whole[..n]);
            if n == 9 {
                p.close(); // as the ⋯ menu opening over it does
            }
        }
        assert!(!p.is_open(), "nothing matches");
        assert_eq!(p.loads(), 1, "one query, one load");
        for n in 2..=4 {
            p.forget_link_sources();
            assert!(typed(&mut p, &st, EDITOR, "[["));
            assert_eq!(p.loads(), n, "forgotten: loaded again");
        }
        typed(&mut p, &st, EDITOR, "[[x");
        assert_eq!(p.loads(), 4);
        typed(&mut p, &st, EDITOR, "a [[");
        assert_eq!(p.loads(), 5, "another opener");
        typed(&mut p, &st, EDITOR, "a [");
        typed(&mut p, &st, EDITOR, "a [[");
        assert_eq!(p.loads(), 6, "the query was left");
        accepted(&mut p, "a [[", 4, None);
        typed(&mut p, &st, EDITOR, "a [[");
        assert_eq!((p.loads(), p.lists), (7, 0), "a pick ends it too");
    }

    /// The oldest of 1005 notes, past the newest `NOTE_POOL` the picker loads, is found by its first line, and the query
    /// still loads once.
    #[test]
    fn a_note_older_than_the_pool_is_found() {
        const FIRST: &str = "Zygomorphic orchid survey";
        let (_d, st) = app();
        let notes: Vec<(ParsedNote, String, usize)> = (0..linkpick::NOTE_POOL as usize + 5)
            .map(|i| {
                let first = if i == 0 { FIRST.to_string() } else { format!("filler note {i}") };
                let created = (at("2026-01-01T09:00") + chrono::Duration::minutes(i as i64)).to_rfc3339();
                let text = format!("---\ncreated: {created}\n---\n{first}\n");
                (parse_note(Path::new(&format!("2026/01/2026-01-01/n{i:04}.md")), &text, at(GC)).unwrap(), String::new(), 0)
            })
            .collect();
        st.with_index(|ix| ix.apply(&notes, &[])).unwrap();
        let pool = st.with_index(|ix| ix.recent(None, linkpick::NOTE_POOL as usize)).unwrap();
        assert!(pool.iter().all(|n| n.first_line != FIRST), "the oldest note is past the pool");
        let mut p = Popup::default();
        let text = "[[zygo orchid";
        for n in 2..=text.len() {
            let open = typed(&mut p, &st, EDITOR, &text[..n]);
            match n {
                2 => assert!(open && p.rows().len() == ROWS),
                3 => assert!(!open, "one char is looked for only in the pool"),
                _ => assert_eq!((open, labels(&p)), (true, vec![FIRST]), "{n}"),
            }
        }
        assert_eq!(p.loads(), 1, "one load for the query");
        assert_eq!(accepted(&mut p, text, text.len(), None), "[Zygomorphic orchid survey](../../../2026/01/2026-01-01/n0000.md)");
    }

    #[test]
    fn a_link_is_relative_to_the_note_dir_or_climbs_to_the_root() {
        let (_d, st) = app();
        note(&st, "GC windows", GC);
        note(&st, "lunch", "2026-11-06T12:00");
        let mut p = Popup::default();
        let text = "see [[gc";
        // The caret at the query's end, then moved inside it with no edit since: the whole query goes either way.
        for caret in [8, 7, 6] {
            assert!(typed(&mut p, &st, EDITOR, text));
            assert_eq!(labels(&p), ["GC windows"]);
            assert_eq!(accepted(&mut p, text, caret, None), "see [GC windows](../../../2026/11/2026-11-05/0942-gc-windows.md)", "caret {caret}");
        }
        assert!(typed(&mut p, &st, EDITOR, text));
        let dir = Path::new("2026/10/2026-10-30");
        assert_eq!(accepted(&mut p, text, 8, Some(dir)), "see [GC windows](../../11/2026-11-05/0942-gc-windows.md)");
    }

    #[test]
    fn a_stale_link_popup_only_closes_and_the_key_is_the_editors() {
        let (_d, st) = app();
        note(&st, "GC windows", GC);
        let mut p = Popup::default();
        let text = "see [[gc";
        assert!(typed(&mut p, &st, EDITOR, text));
        assert_eq!(p.accept(EDITOR, text, 2, 0, None), Accepted::NotOurs, "the caret left the query");
        assert!(!p.is_open());
        assert!(typed(&mut p, &st, EDITOR, text));
        assert_eq!(p.accept(EDITOR, "see [[xx", 8, 0, None), Accepted::NotOurs, "the text holds another");
        assert_eq!(p.loads(), 1, "the query goes on");
    }

    #[test]
    fn a_read_only_note_and_the_search_bar_never_open_the_link_picker() {
        let (_d, st) = tagged();
        note(&st, "GC windows", GC);
        let mut p = Popup::default();
        let read_only = Field::Editor { read_only: true };
        assert!(!typed(&mut p, &st, read_only, "body text\n[[gc"));
        assert!(!typed(&mut p, &st, read_only, "body text\n#wo"), "nor the tags");
        assert!(!typed(&mut p, &st, Field::Search, "[[gc @@gc"));
        assert_eq!((p.loads(), p.lists), (0, 0), "and nothing is loaded");
        // The same text in an editor that can be edited opens it: the checks above are not vacuous.
        assert!(typed(&mut p, &st, EDITOR, "body text\n[[gc"));
        assert!(!typed(&mut p, &st, read_only, "body text\n[[gc") && !p.is_open(), "one open closes");
    }

    // ---- the search bar

    #[test]
    fn in_search_a_tag_goes_into_the_query_with_one_space() {
        let (_d, st) = tagged();
        let mut p = Popup::default();
        assert!(typed(&mut p, &st, Field::Search, "#wo"));
        assert_eq!((labels(&p), p.mode()), (vec!["#work"], Mode::Tag));
        let (q, caret) = queried(&mut p, "#wo", 3);
        assert_eq!((q.as_str(), caret), ("#work ", 6));
        assert_eq!(service::search_logic(&st, &q, 10).unwrap().len(), 2, "a and b: exactly #work");
        // In the middle of a query, the space already there is the one.
        assert!(p.update(&st, Field::Search, "x #ho lunch", 5, today()));
        assert_eq!(queried(&mut p, "x #ho lunch", 5), ("x #home lunch".to_string(), 8), "before lunch");
    }

    #[test]
    fn in_search_a_tag_needs_a_term_start_and_known_tags() {
        let (_d, st) = app();
        let mut p = Popup::default();
        assert!(!typed(&mut p, &st, Field::Search, "#a") && !p.hint() && !p.is_open(), "no tags: no hint row in search");
        seed_tags(&st);
        assert!(!typed(&mut p, &st, Field::Search, "#a x#w"), "the # does not start a term");
        assert!(typed(&mut p, &st, Field::Search, "#a x#w #w"));
        assert_eq!(labels(&p), ["#work", "#wine"]);
    }

    #[test]
    fn in_search_the_popup_follows_the_caret() {
        let (_d, st) = tagged();
        let mut p = Popup::default();
        let mut at = |caret| p.update(&st, Field::Search, "x #wo", caret, today()).then(|| labels(&p).join(" "));
        assert_eq!(at(5).as_deref(), Some("#work"));
        assert_eq!(at(4).as_deref(), Some("#work #wine"), "`#w`");
        assert_eq!(at(1), None, "the caret left the term");
        assert_eq!(at(5).as_deref(), Some("#work"));
    }

    #[test]
    fn an_app_or_project_name_completes_its_term() {
        let (_d, st) = named();
        let mut p = Popup::default();
        assert!(typed(&mut p, &st, Field::Search, "app:chr"));
        assert_eq!((labels(&p), details(&p)), (vec!["Google Chrome"], vec!["1"]));
        let (q, caret) = queried(&mut p, "app:chr", 7);
        assert_eq!((q.as_str(), caret), ("app:\"Google Chrome\" ", 20));
        assert_eq!(service::search_logic(&st, &q, 10).unwrap().len(), 1);
        let q = format!("{q}project:");
        assert!(typed(&mut p, &st, Field::Search, &q));
        assert_eq!((labels(&p), details(&p)), (vec!["Home office"], vec![""]));
        let (q, caret) = queried(&mut p, &q, q.len());
        assert_eq!((q.as_str(), caret), ("app:\"Google Chrome\" project:\"Home office\" ", q.len()));
        assert!(!typed(&mut p, &st, Field::Search, &format!("{q}app:zzz")), "no app holds it: no popup");
        assert!(!p.hint(), "and no hint row");
    }

    #[test]
    fn the_popup_is_named_for_what_it_lists() {
        let (_d, st) = named();
        note(&st, "a #work", GC);
        let mut p = Popup::default();
        let mut named = |text: &str| typed(&mut p, &st, Field::Search, text).then(|| (p.mode(), p.mode().names()));
        assert_eq!(named("app:chr"), Some((Mode::Name(NameOp::App), "App")));
        assert_eq!(named("project:"), Some((Mode::Name(NameOp::Project), "Project")));
        assert_eq!(named("#wo"), Some((Mode::Tag, "Tag")));
    }

    #[test]
    fn a_stale_search_popup_closes_and_keeps_the_key() {
        let (_d, st) = named();
        note(&st, "a #work", GC);
        let mut p = Popup::default();
        assert!(typed(&mut p, &st, Field::Search, "#wo"));
        assert_eq!(p.accept(Field::Search, "#wo", 0, 0, None), Accepted::Closed, "the caret left the term");
        assert!(!p.is_open());
        assert!(typed(&mut p, &st, Field::Search, "app:chr"));
        assert_eq!(p.accept(Field::Search, "project:chr", 11, 0, None), Accepted::Closed, "another operator's term");
        assert!(!p.is_open());
    }
}
