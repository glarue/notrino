//! The `#` popup and the `[[` / `@@` link picker in the block being edited, on `BrowseCtl`: one popup at the column's
//! caret (`BlockEditor`), from the focused run's text and its collapsed caret. A link query wins over a `#word`. The
//! tags are those the sidebar last listed (no read); a link query's rows come from the loader (`Request::Pick`, one per
//! query text), which loads what it searches once per link query. The pure parts are `linkpick`'s and
//! `panel::search`'s, as in the panel; nothing here reads the index.

use std::path::PathBuf;

use notrino_core::links::from_slash_path;
use slint::Model;

use super::BrowseCtl;
use crate::browse::edit::Target;
use crate::browse::loader::Request;
use crate::browse::nav::Key;
use crate::linkpick::{self, PickRow};
use crate::panel::search::{match_tags, tag_query};
use crate::service::TagCountDto;
use crate::{BrowseWindow, TagItem};

/// What the popup's rows are.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Mode {
    #[default]
    Tag,
    Link,
}

/// The popup's rows and the link query they belong to, between keystrokes.
#[derive(Default)]
pub(super) struct PickState {
    mode: Mode,
    /// Tag mode: the tags shown.
    tags: Vec<TagCountDto>,
    /// Link mode: the rows shown (for the query as last typed, or one typed before it while newer rows are on their
    /// way).
    rows: Vec<PickRow>,
    /// The row selected was picked with ↑ or ↓: newer rows keep it selected.
    moved: bool,
    /// Link queries so far (`Request::Pick`'s `link`), and where the one being typed opened (its run, its opener).
    link: u64,
    link_at: Option<(usize, usize)>,
    /// The newest link request, and the query it asked for (`link_query`'s answer: opener, query): the link query as
    /// last typed, which an accepted row replaces. A reply to an older request is dropped.
    gen: u64,
    asked: Option<(usize, String)>,
}

impl BrowseCtl {
    /// A row of the popup clicked.
    pub(super) fn connect_pick(self: &std::rc::Rc<Self>, w: &BrowseWindow) {
        let me = std::rc::Rc::downgrade(self);
        w.on_pick_accept(move |i| {
            if let Some(b) = me.upgrade() {
                b.pick_accept(i);
            }
        });
    }

    /// The column's text changed (`typed`: typed in a run; else an undo, a redo, a change to its pieces, an accepted
    /// pick). Typing opens, follows or closes the popup; any other change refreshes or closes one that is open and opens
    /// none. For a link query (`link_query`, it wins) the loader is asked for the rows of each new query text; for a
    /// `#word` (`tag_query`) the tags the sidebar last listed that it starts (`match_tags`) show at once.
    pub(super) fn update_pick(&self, typed: bool) {
        let Some(w) = self.win.upgrade() else { return };
        if !typed && !w.get_pick_open() {
            return self.close_pick();
        }
        let place = self.column.focused_text(&w).zip(self.column.keyboard(&w));
        let Some(((run, text), (_, _, caret))) = place.filter(|(_, (_, anchor, caret))| anchor == caret) else {
            return self.close_pick();
        };
        if let Some((opener, query)) = linkpick::link_query(&text, caret) {
            return self.ask_links(&w, run, opener, query);
        }
        self.end_link();
        match tag_query(&text, caret) {
            Some((_, name)) => self.show_tags(&w, &name),
            None => w.set_pick_open(false),
        }
    }

    /// The link query at `opener` in run `run` reads `query`: a query opened elsewhere is a new link query, and a query
    /// text not asked for yet is asked of the loader. Rows that don't stand for this query (a `#word`'s, the last link
    /// query's) go while its first rows are on their way; its own stay while newer ones are.
    fn ask_links(&self, w: &BrowseWindow, run: usize, opener: usize, query: String) {
        let request = {
            let mut p = self.pick.borrow_mut();
            let new_link = p.link_at != Some((run, opener));
            if new_link {
                p.link += 1;
                p.link_at = Some((run, opener));
                (p.asked, p.moved) = (None, false);
            }
            if new_link || p.mode == Mode::Tag {
                w.set_pick_open(false);
            }
            if p.asked.as_ref().is_some_and(|(o, q)| *o == opener && *q == query) {
                return;
            }
            p.gen += 1;
            p.asked = Some((opener, query.clone()));
            Request::Pick { gen: p.gen, link: p.link, query, today: self.today() }
        };
        self.loader.request(request);
    }

    /// The link rows for request `gen`, or the popup closes when there are none. A row picked with ↑ or ↓ among those on
    /// show stays selected where it is among these (else the first is). One for a request older than the newest, or
    /// that came after the popup closed, is dropped.
    pub(super) fn pick_arrived(&self, gen: u64, rows: Vec<PickRow>) {
        let Some(w) = self.win.upgrade() else { return };
        let (items, sel) = {
            let mut p = self.pick.borrow_mut();
            if gen != p.gen {
                return;
            }
            let shown = p.moved && p.mode == Mode::Link && w.get_pick_open();
            let picked = shown.then(|| p.rows.get(usize::try_from(w.get_pick_sel()).ok()?)).flatten().map(|r| r.pick.clone());
            let sel = picked.and_then(|k| rows.iter().position(|r| r.pick == k));
            let items: Vec<TagItem> = rows.iter().map(|r| TagItem { label: r.label.as_str().into(), count: r.detail.as_str().into() }).collect();
            (p.mode, p.rows, p.moved) = (Mode::Link, rows, sel.is_some());
            (items, sel.unwrap_or(0))
        };
        self.show_pick(&w, items, true, sel);
    }

    /// The tags the sidebar last listed that `name` starts, as `#` rows; the popup closes when none does.
    fn show_tags(&self, w: &BrowseWindow, name: &str) {
        let shown = match_tags(self.side.borrow().tags(), name, linkpick::MAX_ROWS);
        let items: Vec<TagItem> =
            shown.iter().map(|t| TagItem { label: format!("#{}", t.display).into(), count: t.count.to_string().into() }).collect();
        {
            let mut p = self.pick.borrow_mut();
            (p.mode, p.tags, p.moved) = (Mode::Tag, shown, false);
        }
        self.show_pick(w, items, false, 0);
    }

    /// The popup shows `items`, row `sel` selected, `wide` for links; with none, it closes.
    fn show_pick(&self, w: &BrowseWindow, items: Vec<TagItem>, wide: bool, sel: usize) {
        if items.is_empty() {
            return w.set_pick_open(false);
        }
        self.pick_items.set_vec(items);
        w.set_pick_wide(wide);
        w.set_pick_sel(i32::try_from(sel).unwrap_or(0));
        w.set_pick_open(true);
    }

    /// The link query ended (the caret left it, a link was accepted): the next `[[` or `@@` is a new one, and rows still
    /// on their way are dropped.
    fn end_link(&self) {
        let mut p = self.pick.borrow_mut();
        p.gen += 1;
        (p.link_at, p.asked, p.moved) = (None, None, false);
    }

    /// The popup closes (Esc, a change that isn't typing, the edit's end), and rows still on their way are dropped.
    pub(super) fn close_pick(&self) {
        self.end_link();
        if let Some(w) = self.win.upgrade() {
            w.set_pick_open(false);
        }
    }

    /// While the popup is open: ↑ and ↓ pick a row (wrapping); Enter and Tab accept the row picked (`pick_accept`).
    /// True when it took the key: while the popup shows, these never reach the run.
    pub(super) fn pick_key(&self, k: Key) -> bool {
        let Some(w) = self.win.upgrade() else { return false };
        if !w.get_pick_open() {
            return false;
        }
        let n = i32::try_from(self.pick_items.row_count()).unwrap_or(i32::MAX);
        match k {
            Key::Up | Key::Down => {
                if n > 0 {
                    let step = if k == Key::Up { n - 1 } else { 1 };
                    w.set_pick_sel((w.get_pick_sel().max(0) + step) % n);
                    self.pick.borrow_mut().moved = true;
                }
            }
            _ => self.pick_accept(w.get_pick_sel()),
        }
        true
    }

    /// Row `i` (the row on show) is accepted, and the popup closes (rows on their way are dropped): a tag replaces the
    /// `#word` before the caret with `#display`; a link row replaces the link query as last typed, opener and all
    /// (`accept_range` over the newest query asked for: the rows on show may be an earlier text's while its rows are on
    /// their way), with its Markdown link from the edited note's folder (a note not created yet: `note_dir(None)`).
    /// Either is one undo step (`replace_in_focused`), the caret after it. When the caret is no longer in that `#word`
    /// or query (in its run), the popup only closes.
    fn pick_accept(&self, i: i32) {
        let Some(w) = self.win.upgrade() else { return };
        let i = usize::try_from(i).unwrap_or(0);
        let (mode, tag, pick, query, link_run) = {
            let p = self.pick.borrow();
            (p.mode, p.tags.get(i).cloned(), p.rows.get(i).map(|r| r.pick.clone()), p.asked.clone(), p.link_at.map(|(r, _)| r))
        };
        let place = self.column.focused_text(&w).zip(self.column.keyboard(&w));
        self.close_pick();
        let Some(((run, text), (_, _, caret))) = place else { return };
        match mode {
            Mode::Tag => {
                let (Some(tag), Some((hash, _))) = (tag, tag_query(&text, caret)) else { return };
                self.column.replace_in_focused(&w, hash..caret, &text[hash..caret], &format!("#{}", tag.display));
            }
            Mode::Link => {
                let (Some(pick), Some(query), true) = (pick, query, link_run == Some(run)) else { return };
                let Some(range) = linkpick::accept_range(&text, caret, &query) else { return };
                let md = linkpick::link_markdown(&pick, linkpick::note_dir(self.edited_path().as_deref()).as_deref());
                self.column.replace_in_focused(&w, range.clone(), &text[range], &md);
            }
        }
    }

    /// The edited note's path, from the notes folder; `None` for a note not created yet.
    fn edited_path(&self) -> Option<PathBuf> {
        match self.session.borrow().as_ref()?.target() {
            Target::Note { note, .. } => Some(from_slash_path(&note.rel_path)),
            Target::New { .. } => None,
        }
    }
}
