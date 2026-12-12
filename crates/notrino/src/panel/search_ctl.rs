//! The search view: the query, its debounce, the hit rows and the selection. The best hit is the bottom row, next
//! to the search bar. The row model is created once and written in place. Main-thread only.
//!
//! The query runs on the next event-loop turn (a 0 ms one-shot timer plus a deadline, so keystrokes already queued
//! coalesce into one query, and a test can drive it with `set_clock` and `tick_at`). Leaving search cancels it. The
//! query runs on the UI thread (local FTS5, a few ms). A keystroke that leaves the hits as they were touches only
//! the scalar properties and the selection flags, never the rows. The draft-mark id set is cached: it is read in
//! `enter`, `rerun` and `refresh_drafts`, not on every publish. Timings print under `NOTRINO_DEBUG_WINDOW=1`.
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::{Rc, Weak as RcWeak};
use std::sync::Arc;
use std::time::Duration;

use notrino_core::index::parse_query;
use slint::{Model, ModelRc, VecModel, Weak};

use crate::appstate::AppState;
use crate::error::AppError;
use crate::health::Area;
use crate::motion::Ms;
use crate::panel::history::search_stamp;
use crate::panel::search::{add_tag_to_query, hit_pills, narrow_hits, snippet_parts, SEARCH_HINT};
use crate::service::{self, NoteRefDto, SearchHitDto};
use crate::theme::tags::tag_model_hits;
use crate::{PanelWindow, SPart, SRow};

/// Delay between a keystroke and its query: none beyond the next event-loop turn, which is enough for queued
/// keystrokes to coalesce (a behavior constant, not a feel value).
pub const DEBOUNCE_MS: Ms = 0.0;
/// At most this many hits.
pub const LIMIT: u32 = 20;
/// One hit row (matches `search.slint`).
const ROW_H: f32 = 26.0;

type Searcher = Rc<dyn Fn(&str) -> Result<Vec<SearchHitDto>, AppError>>;
type PickFn = Rc<dyn Fn(bool)>;
type EditedFn = Rc<dyn Fn(&str)>;

#[derive(Default)]
struct Inner {
    query: String,
    /// Best first.
    hits: Vec<SearchHitDto>,
    /// The query `hits` answer; `None` before any answer.
    hits_query: Option<String>,
    /// The failed search's policy wording (`AppError::message`; the error itself is logged).
    error: Option<String>,
    /// Index into `hits`.
    selected: Option<usize>,
    /// The debounce deadline.
    due: Option<Ms>,
    /// Ids of notes with a non-new draft (the row's draft mark); read from disk by `load_drafts`, not per publish.
    drafts: HashSet<String>,
}

pub struct SearchCtl {
    st: Arc<AppState>,
    ui: Weak<PanelWindow>,
    me: RcWeak<SearchCtl>,
    rows: Rc<VecModel<SRow>>,
    s: RefCell<Inner>,
    timer: slint::Timer,
    clock: Cell<Option<Ms>>,
    searcher: RefCell<Searcher>,
    pick: RefCell<Option<PickFn>>,
    /// Runs after the user's own edit of the query (the `#` popup); never for `set_query`.
    edited: RefCell<Option<EditedFn>>,
    /// The most the region shows before it scrolls: the max list height.
    max_h: Cell<f32>,
    /// Rel paths of the notes left out of the hits (their delete waits for its Undo); outlives `reset`.
    hidden: RefCell<HashSet<String>>,
}

impl SearchCtl {
    pub fn new(st: Arc<AppState>, ui: Weak<PanelWindow>) -> Rc<Self> {
        let st2 = st.clone();
        Rc::new_cyclic(|me| SearchCtl {
            st,
            ui,
            me: me.clone(),
            rows: Rc::new(VecModel::default()),
            s: RefCell::default(),
            timer: slint::Timer::default(),
            clock: Cell::new(None),
            searcher: RefCell::new(Rc::new(move |q| service::search_logic(&st2, q, LIMIT))),
            pick: RefCell::new(None),
            edited: RefCell::new(None),
            max_h: Cell::new(crate::motion::config::DEFAULT_MAX_LIST_H as f32),
            hidden: RefCell::default(),
        })
    }

    /// The max list height: the region's cap, at once.
    pub fn set_max_h(&self, px: f32) {
        self.max_h.set(px);
        let Some(ui) = self.ui.upgrade() else { return };
        self.publish_props(&ui, &self.s.borrow());
    }

    pub fn connect(self: &Rc<Self>, ui: &PanelWindow) {
        ui.set_search_rows(ModelRc::from(self.rows.clone()));
        let c = self.clone();
        ui.on_search_edited(move |q| {
            c.on_query(q.to_string());
            let f = c.edited.borrow().clone();
            if let Some(f) = f {
                f(&q);
            }
        });
        let c = self.clone();
        ui.on_search_row_clicked(move |i| c.on_row_clicked(i));
        let c = self.clone();
        ui.on_search_tag_clicked(move |t, add| c.on_tag_clicked(&t, add));
    }

    /// The router's hook: a click picks the selected hit; `true` = append.
    pub fn set_on_pick(&self, f: impl Fn(bool) + 'static) {
        *self.pick.borrow_mut() = Some(Rc::new(f));
    }

    /// The router's hook for the user's typing in the search bar, after the query took it.
    pub fn set_on_edited(&self, f: impl Fn(&str) + 'static) {
        *self.edited.borrow_mut() = Some(Rc::new(f));
    }

    /// Replaces the query from code (an accepted `#` tag): the input shows `q` with the caret at byte `caret`, and
    /// the query runs as if typed. The edited hook does not run, so the popup stays as the caller left it.
    pub fn set_query(&self, q: &str, caret: usize) {
        if let Some(ui) = self.ui.upgrade() {
            ui.set_search_query(q.into());
            ui.invoke_set_search_caret(caret as i32);
        }
        self.on_query(q.to_string());
    }

    /// Swaps the search backend (a test injects failures).
    pub fn set_searcher(&self, f: impl Fn(&str) -> Result<Vec<SearchHitDto>, AppError> + 'static) {
        *self.searcher.borrow_mut() = Rc::new(f);
    }

    /// Fixes the clock (tests); `None` goes back to the process clock.
    pub fn set_clock(&self, t: Option<Ms>) {
        self.clock.set(t);
    }

    fn now(&self) -> Ms {
        self.clock.get().unwrap_or_else(crate::motion::now_ms)
    }

    /// Search opened: nothing from an earlier visit survives.
    pub fn enter(&self) {
        self.reset();
        self.load_drafts();
    }

    /// Reads the draft ids again (a draft was kept or taken while search is open) and fixes the marks on the rows.
    pub fn refresh_drafts(&self) {
        self.load_drafts();
        let Some(_) = self.ui.upgrade() else { return };
        let s = self.s.borrow();
        let n = s.hits.len();
        for i in 0..self.rows.row_count().min(n) {
            let want = s.drafts.contains(&s.hits[n - 1 - i].note.id);
            if let Some(mut r) = self.rows.row_data(i) {
                if r.draft_mark != want {
                    r.draft_mark = want;
                    self.rows.set_row_data(i, r);
                }
            }
        }
    }

    fn load_drafts(&self) {
        let t = std::time::Instant::now();
        let d: HashSet<String> = service::list_drafts_logic(&self.st)
            .map(|d| d.into_iter().filter(|d| d.mode != notrino_core::drafts::DraftMode::New).filter_map(|d| d.target.map(|t| t.id)).collect())
            .unwrap_or_default();
        crate::dlog!("search: drafts {} ids in {:?}", d.len(), t.elapsed());
        self.s.borrow_mut().drafts = d;
    }

    /// Search closed (Esc, ×, the panel hid): the debounce is cancelled and everything resets.
    pub fn leave(&self) {
        self.reset();
    }

    fn reset(&self) {
        self.timer.stop();
        *self.s.borrow_mut() = Inner::default();
        if let Some(ui) = self.ui.upgrade() {
            ui.set_search_query("".into());
        }
        self.publish();
    }

    /// The input changed. Blank (no word and no named `#tag`, so a bare `#` too) clears at once; otherwise the query
    /// runs after the debounce, and the previous hits stay (unselected, so Enter can't open a stale one) until the new
    /// ones arrive.
    pub fn on_query(&self, q: String) {
        let blank = parse_query(&q).is_empty();
        let rows_change = blank && !self.s.borrow().hits.is_empty();
        {
            let mut s = self.s.borrow_mut();
            s.query = q;
            s.selected = None;
            s.error = None;
            if blank {
                s.due = None;
                s.hits.clear();
                s.hits_query = None;
            } else {
                s.due = Some(self.now() + DEBOUNCE_MS);
            }
        }
        if blank {
            self.timer.stop();
        } else {
            let me = self.me.clone();
            self.timer.start(slint::TimerMode::SingleShot, Duration::from_millis(DEBOUNCE_MS as u64), move || {
                if let Some(c) = me.upgrade() {
                    c.tick_at(c.now());
                }
            });
        }
        if rows_change {
            self.publish();
        } else {
            self.publish_selection(); // the hits stay: selection flags and the scalar properties only
        }
    }

    /// Runs the pending query if its deadline has passed.
    pub fn tick_at(&self, now: Ms) {
        let q = {
            let mut s = self.s.borrow_mut();
            match s.due {
                Some(d) if now >= d => {
                    s.due = None;
                    s.query.clone()
                }
                _ => return,
            }
        };
        let searcher = self.searcher.borrow().clone();
        let t = std::time::Instant::now();
        let r = searcher(&q);
        crate::dlog!("search: query {q:?} searcher {:?}", t.elapsed());
        {
            let mut s = self.s.borrow_mut();
            s.hits_query = Some(q);
            match r {
                Ok(mut h) => {
                    h.retain(|x| !self.hidden.borrow().contains(&x.note.rel_path));
                    s.selected = if h.is_empty() { None } else { Some(0) };
                    s.hits = h;
                    s.error = None;
                }
                Err(e) => {
                    log::warn!("{e}");
                    self.st.health.failed(Area::Index);
                    s.hits.clear();
                    s.selected = None;
                    s.error = Some(e.message());
                }
            }
        }
        let t = std::time::Instant::now();
        self.publish();
        crate::dlog!("search: publish {:?}", t.elapsed());
    }

    /// The notes left out of the hits (rel paths): what a query returns drops them, and one that's up runs again.
    pub fn set_hidden(&self, rels: HashSet<String>) {
        if *self.hidden.borrow() != rels {
            *self.hidden.borrow_mut() = rels;
            self.rerun();
        }
    }

    /// Runs the current query again now (a note saved from a hit changed what it matches). The selection stays on
    /// the same position when it still exists.
    pub fn rerun(&self) {
        let keep = {
            let mut s = self.s.borrow_mut();
            if parse_query(&s.query).is_empty() {
                return;
            }
            s.due = Some(0.0);
            s.selected
        };
        self.load_drafts();
        self.tick_at(self.now());
        let mut s = self.s.borrow_mut();
        s.selected = keep.filter(|&i| i < s.hits.len()).or(s.selected);
        drop(s);
        self.publish_selection();
    }

    /// ↑ (`older`) goes to the next worse hit, ↓ to the next better one. ↑ on the oldest stays (P4).
    pub fn move_sel(&self, older: bool) {
        {
            let mut s = self.s.borrow_mut();
            let n = s.hits.len();
            if n == 0 {
                return;
            }
            s.selected = match (s.selected, older) {
                (None, true) => Some(0),
                (None, false) => None,
                (Some(i), true) => Some((i + 1).min(n - 1)),
                (Some(i), false) => Some(i.saturating_sub(1)),
            };
        }
        self.publish_selection();
    }

    /// Index into the hits (0 = best); `None` when nothing is selected.
    pub fn selected_hit(&self) -> Option<usize> {
        self.s.borrow().selected
    }

    /// The selected hit's target, title and created time; `None` while the hits are stale or errored.
    pub fn selected_row(&self) -> Option<(NoteRefDto, String, Option<String>)> {
        let s = self.s.borrow();
        if s.hits_query.as_deref() != Some(s.query.as_str()) || s.error.is_some() {
            return None;
        }
        let n = &s.hits.get(s.selected?)?.note;
        Some((NoteRefDto { id: n.id.clone(), rel_path: n.rel_path.clone() }, n.first_line.clone(), Some(n.created.clone())))
    }

    pub fn has_selection(&self) -> bool {
        self.selected_row().is_some()
    }

    fn on_row_clicked(&self, i: i32) {
        let n = self.s.borrow().hits.len();
        let Some(hit) = (i >= 0 && (i as usize) < n).then(|| n - 1 - i as usize) else { return };
        self.s.borrow_mut().selected = Some(hit);
        self.publish_selection();
        let pick = self.pick.borrow().clone();
        if let Some(p) = pick {
            p(false);
        }
    }

    /// A tag pill: a click searches that tag alone, a ⌘-click (`add`) adds it to the query. The caret goes to the
    /// end and the input gets the keyboard back. (A tag in a note being read searches as a click does.)
    pub(crate) fn on_tag_clicked(&self, display: &str, add: bool) {
        let q = if add { add_tag_to_query(&self.s.borrow().query, display) } else { format!("#{display} ") };
        self.set_query(&q, q.len());
        if let Some(ui) = self.ui.upgrade() {
            ui.invoke_focus_panel();
        }
    }

    /// The line the region shows with no rows: the failed search's wording; the hint while the field searches nothing
    /// (blank, or only openers such as `#`, `-` and `"`: `parse_query` finds no term), so typing one never shrinks the
    /// region; "No matches" for a query answered with nothing; else none.
    fn empty_text(s: &Inner) -> String {
        if let Some(e) = &s.error {
            e.clone()
        } else if parse_query(&s.query).is_empty() {
            SEARCH_HINT.into()
        } else if s.hits.is_empty() && s.hits_query.as_deref() == Some(s.query.as_str()) {
            "No matches".into()
        } else {
            String::new()
        }
    }

    /// Rewrites the rows in place and the scalar properties (the hits changed).
    fn publish(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let s = self.s.borrow();
        let n = s.hits.len();
        let now = chrono::Local::now().fixed_offset();
        let conflicted = service::conflicted_rels(&self.st);
        while self.rows.row_count() > n {
            self.rows.remove(self.rows.row_count() - 1);
        }
        for i in 0..n {
            let hit_idx = n - 1 - i; // the best hit is the last (bottom) row
            let h = &s.hits[hit_idx];
            let mut parts: Vec<SPart> = narrow_hits(snippet_parts(&h.snippet), s.hits_query.as_deref().unwrap_or(&s.query)).into_iter().map(|(text, hit)| SPart { text: text.into(), hit }).collect();
            if conflicted.contains(&h.note.rel_path) {
                parts.push(SPart { text: " · conflict".into(), hit: false });
            } else if h.note.downloading {
                parts.push(SPart { text: format!(" · {}", crate::fetch::DOWNLOADING).into(), hit: false });
            } else if h.note.copy {
                parts.push(SPart { text: " · copy".into(), hit: false });
            }
            let row = SRow {
                time: search_stamp(&h.note.created, &now).into(),
                parts: ModelRc::new(VecModel::from(parts)),
                tags: tag_model_hits(&hit_pills(&h.note.tags, &h.tag_hits)),
                ocr: h.in_ocr,
                draft_mark: s.drafts.contains(&h.note.id),
                selected: s.selected == Some(hit_idx),
            };
            if i < self.rows.row_count() {
                self.rows.set_row_data(i, row);
            } else {
                self.rows.push(row);
            }
        }
        self.publish_props(&ui, &s);
    }

    /// The scalar properties: error flag, region height, selected row, empty text.
    fn publish_props(&self, ui: &PanelWindow, s: &Inner) {
        let n = s.hits.len();
        let text = Self::empty_text(s);
        let h = if n > 0 { (n as f32 * ROW_H).min(self.max_h.get()) } else if text.is_empty() { 0.0 } else { ROW_H };
        ui.set_search_error(s.error.is_some());
        ui.set_search_h(h);
        ui.set_search_sel(s.selected.map_or(-1, |i| (n - 1 - i) as i32));
        ui.set_search_empty_text(text.into());
    }

    /// Only the selection moved: touch the rows whose flag changed.
    fn publish_selection(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let s = self.s.borrow();
        let n = s.hits.len();
        let sel_row = s.selected.map(|i| n - 1 - i);
        for i in 0..self.rows.row_count() {
            if let Some(mut r) = self.rows.row_data(i) {
                let want = sel_row == Some(i);
                if r.selected != want {
                    r.selected = want;
                    self.rows.set_row_data(i, r);
                }
            }
        }
        self.publish_props(&ui, &s);
    }
}

#[cfg(test)]
mod tests;
