//! The column's undo: its stacks of snapshots, typing as steps, and every change to the pieces (`apply`).
use std::borrow::Cow;
use std::collections::VecDeque;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::Instant;

use notrino_core::pictures::{Column, Piece};
use slint::{Model, VecModel};

use super::link::Link;
use super::model::{body_of, tail_of, Merge, Shown};
use super::pictures::{picture_row, text_row};
use super::{ColumnCtl, ColumnUi, CAP_SHARE, PAUSE};
use crate::thumbs::image_size;
use crate::PieceRow;

/// The most steps the undo stack keeps, the oldest dropped first: each holds the whole column.
const DEPTH: usize = 200;

/// The most text the undo and redo stacks hold between them, in bytes (`Snap::bytes`): the oldest steps are dropped
/// first, so a long note edited many times doesn't hold a copy of itself per step.
pub(super) const UNDO_BYTES: usize = 16 * 1024 * 1024;

/// A state of the column the undo stacks can go back to: its pieces, and the run that had the keyboard with its caret.
struct Snap {
    column: Column,
    tail: bool,
    head: bool,
    link: Option<Link>,
    focus: Option<(usize, usize)>,
}

impl Snap {
    /// The text its column holds: its pieces' text and raw picture lines, in bytes.
    pub(super) fn bytes(&self) -> usize {
        self.column
            .pieces
            .iter()
            .map(|p| match p {
                Piece::Text(t) => t.len(),
                Piece::Picture { raw, .. } => raw.len(),
            })
            .sum()
    }
}

/// A step on the undo (or redo) stack: the state taking it back (or again) returns to, and where the keyboard was in the
/// state it leaves, which is the one on show (`None`: wherever the keyboard is then).
struct Entry {
    snap: Snap,
    leave: Option<(usize, usize)>,
}

/// The typing the step on top of the undo stack still takes: its run, the caret after it, and when it was typed.
pub(super) struct Typing {
    pub(super) run: usize,
    pub(super) caret: usize,
    pub(super) at: Instant,
}

/// The column's undo and redo stacks, newest at the back.
#[derive(Default)]
pub(super) struct History {
    back: VecDeque<Entry>,
    forth: VecDeque<Entry>,
    /// The bytes of the snapshots in `back` and `forth` together.
    pub(super) bytes: usize,
    pub(super) typing: Option<Typing>,
}

impl History {
    /// A new step: what was taken back is gone. The oldest steps go while the stacks are over `UNDO_BYTES` or the undo
    /// stack is over `DEPTH`; the step pushed stays, however large.
    fn push(&mut self, e: Entry) {
        self.clear_forth();
        self.put(true, e);
        while self.back.len() > 1 && (self.back.len() > DEPTH || self.bytes > UNDO_BYTES) {
            if let Some(old) = self.back.pop_front() {
                self.bytes -= old.snap.bytes();
            }
        }
    }

    /// The bytes of the snapshots in both stacks, counted afresh (what `bytes` should say).
    #[cfg(test)]
    pub(super) fn recount(&self) -> usize {
        self.back.iter().chain(&self.forth).map(|e| e.snap.bytes()).sum()
    }

    /// The steps on the undo stack.
    #[cfg(test)]
    pub(super) fn kept(&self) -> usize {
        self.back.len()
    }

    /// What was taken back is gone.
    fn clear_forth(&mut self) {
        let gone: usize = self.forth.iter().map(|e| e.snap.bytes()).sum();
        self.bytes -= gone;
        self.forth.clear();
    }

    /// The newest step of the undo stack (`back`) or the redo stack.
    fn take(&mut self, back: bool) -> Option<Entry> {
        let e = if back { self.back.pop_back() } else { self.forth.pop_back() }?;
        self.bytes -= e.snap.bytes();
        Some(e)
    }

    /// `e` on top of the undo stack (`back`) or the redo stack.
    fn put(&mut self, back: bool, e: Entry) {
        self.bytes += e.snap.bytes();
        if back { self.back.push_back(e) } else { self.forth.push_back(e) }
    }

    /// The keyboard places kept for the column on show: the newest step's, and the newest taken back's.
    pub(super) fn places(&mut self) -> impl Iterator<Item = &mut Option<(usize, usize)>> {
        [self.back.back_mut(), self.forth.back_mut()].into_iter().flatten().map(|e| &mut e.leave)
    }

    /// The column on show changed without a step (a picture turned into text): the keyboard places kept for it follow.
    pub(super) fn follow(&mut self, m: &Merge) {
        self.typing = None;
        for l in self.places() {
            *l = l.map(|l| {
                let (f, at, _) = m.follow(l);
                (f, at)
            });
        }
    }
}

/// Where `old` and `new` differ: `old[a..b]` became `new[a..c]`, as `(a, b, c)`. `caret`, the caret in `new` after the
/// edit when known, anchors the change's end (`c`) when the text after it is unchanged, so that a letter typed next to
/// the same letter is placed where it was typed.
fn changed(old: &str, new: &str, caret: Option<usize>) -> (usize, usize, usize) {
    let anchored = caret.filter(|&k| new.is_char_boundary(k) && old.ends_with(&new[k..])).map(|k| new.len() - k);
    let (a, suffix) = match anchored {
        Some(s) => (common_prefix(&old[..old.len() - s], &new[..new.len() - s]), s),
        None => {
            let a = common_prefix(old, new);
            (a, common_suffix(&old[a..], &new[a..]))
        }
    };
    (a, old.len() - suffix, new.len() - suffix)
}

/// `s` with the line breaks a run holds, `\n`, whatever the note's own (`Column::join` writes those back): each `\r`
/// right before a `\n` goes, a CRLF's and any stray one before it (in an LF note it would end its line in CRLF, and the
/// note would mix line endings). A `\r` anywhere else is text, as `Column::split` keeps it.
pub(super) fn fold_breaks(s: &str) -> Cow<'_, str> {
    if !s.contains("\r\n") {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len());
    // The `\r`s seen since the last other character: a `\n` next drops them.
    let mut crs = 0;
    for c in s.chars() {
        match c {
            '\r' => crs += 1,
            '\n' => {
                crs = 0;
                out.push('\n');
            }
            c => {
                out.extend(std::iter::repeat_n('\r', crs));
                crs = 0;
                out.push(c);
            }
        }
    }
    out.extend(std::iter::repeat_n('\r', crs));
    Cow::Owned(out)
}

/// Where byte `at` of `text` is once its line breaks fold (`fold_breaks`): less each `\r` before it that goes.
pub(super) fn lf_offset(text: &str, at: usize) -> usize {
    if text.get(..at).is_none() {
        return at;
    }
    let b = text.as_bytes();
    let mut gone = 0;
    let mut k = 0;
    while k < at {
        if b[k] == b'\r' {
            let end = k + b[k..].iter().take_while(|&&c| c == b'\r').count();
            if b.get(end) == Some(&b'\n') {
                gone += end.min(at) - k;
            }
            k = end;
        } else {
            k += 1;
        }
    }
    at - gone
}

/// The length in bytes of the longest start `a` and `b` share (whole chars).
fn common_prefix(a: &str, b: &str) -> usize {
    a.char_indices().zip(b.chars()).find(|((_, x), y)| x != y).map_or(a.len().min(b.len()), |((i, _), _)| i)
}

/// The length in bytes of the longest end `a` and `b` share (whole chars).
fn common_suffix(a: &str, b: &str) -> usize {
    a.chars().rev().zip(b.chars().rev()).take_while(|(x, y)| x == y).map(|(x, _)| x.len_utf8()).sum()
}

impl ColumnCtl {
    /// Run `i` now holds `text` (typed there): the column takes it, its line breaks folded to `\n` (`fold_breaks`), the
    /// mirror follows, and the text joined comes back (`None` when `i` is no run, or the column is off). The run's row
    /// already holds the text, as the run is bound to it both ways: a report for a row that shows another text names the
    /// wrong row (a stale row number would put one run's text in another), and is refused and logged. The edit joins the
    /// typing on top of the undo stack, or is a step of its own.
    pub fn on_run_edited(&self, ui: &dyn ColumnUi, i: usize, text: &str) -> Option<String> {
        if !self.is_run(i) {
            return None;
        }
        let rows = self.rows.borrow().clone();
        if rows.row_data(i).is_none_or(|r| r.text != text) {
            log::warn!("an edit reported for row {i} isn't the text it shows ({} bytes): ignored", text.len());
            return None;
        }
        // The run typed in reports its caret before its text (`took` runs on the caret's move, then `edited`).
        let caret = (ui.focused_run() == Some(i)).then(|| ui.run_caret());
        let (joined, caret, t) = {
            let mut shown = self.shown.borrow_mut();
            let s = shown.as_mut()?;
            let t = fold_breaks(text).into_owned();
            // A caret in a text whose line breaks were rewritten moves with them.
            let caret = caret.map(|k| if t.len() == text.len() { k } else { lf_offset(text, k) });
            self.typed(s, i, &t, caret);
            if let Some(l) = s.link.filter(|l| l.row == i) {
                s.link = l.edited(s.run_text(i), changed(s.run_text(i), &t, caret), &t);
            }
            let n = s.column.pieces.len();
            // The run after a trailing picture is a piece while it holds text.
            if s.tail && i + 1 == s.rows() {
                match (i < n, t.is_empty()) {
                    (true, true) => {
                        s.column.pieces.pop();
                        s.ids.pop();
                    }
                    (true, false) => s.column.pieces[i] = Piece::Text(t.clone()),
                    (false, false) => {
                        s.column.pieces.push(Piece::Text(t.clone()));
                        s.ids.push(0);
                    }
                    (false, true) => {}
                }
            } else {
                s.column.pieces[i] = Piece::Text(t.clone());
            }
            // Typed in, the line opened before a leading picture is a line like any other: no place is kept to go back
            // to when it goes (an undo can bring it back, in a column whose rows may have moved since).
            if i == 0 && !t.is_empty() {
                s.head = false;
                self.head_from.set(None);
            }
            (s.body(), caret, t)
        };
        self.bump_generation();
        // The run shows what the column holds: a text whose line breaks folded goes into its row (its offsets are the
        // column's then, which every edit of the run measures by), the caret where it was in the text.
        if t != text {
            if let Some(mut r) = rows.row_data(i) {
                r.text = t.as_str().into();
                rows.set_row_data(i, r);
            }
            if let Some(at) = caret {
                self.put_keyboard(ui, i, at);
            }
        }
        ui.mirror(&joined);
        if let Some(at) = caret {
            self.check_link(ui, i, at);
        }
        Some(joined)
    }

    /// Run `i` of `s` is about to hold `t`, typed with the caret ending at `caret` (when known). The column as it is now
    /// becomes a step on the undo stack, unless this goes on with the typing on top of it: the same run, the caret where
    /// that typing left it, and less than `PAUSE` later.
    fn typed(&self, s: &Shown, i: usize, t: &str, caret: Option<usize>) {
        let old = s.run_text(i);
        if old == t {
            return;
        }
        let (a, b, c) = changed(old, t, caret);
        let after = caret.unwrap_or(c);
        let now = self.now();
        let mut h = self.history.borrow_mut();
        let goes_on = h.typing.as_ref().is_some_and(|y| y.run == i && now.saturating_duration_since(y.at) < PAUSE && (a == y.caret || b == y.caret));
        match h.back.back_mut() {
            Some(top) if goes_on => top.leave = Some((i, after)),
            // A new step: the caret goes back to where the edit's old text ended (where the typing began; after what a
            // Backspace took).
            _ => h.push(Entry { snap: Snap { column: s.column.clone(), tail: s.tail, head: s.head, link: s.link, focus: Some((i, b)) }, leave: Some((i, after)) }),
        }
        h.clear_forth();
        h.typing = Some(Typing { run: i, caret: after, at: now });
    }

    /// Run `i` took the keyboard from another: typing there is a step of its own, unless the column put the keyboard
    /// there to go on with the step on top (typing after a picture, `type_after`).
    pub fn run_focused(&self, i: usize) {
        let mut h = self.history.borrow_mut();
        if h.typing.as_ref().is_some_and(|y| y.run != i) {
            h.typing = None;
        }
    }

    /// The run that has, or last had, the keyboard, and its caret.
    pub(super) fn place(&self, ui: &dyn ColumnUi) -> Option<(usize, usize)> {
        self.keyboard(ui).map(|(f, _, at)| (f, at))
    }

    /// Where the keyboard is in the column: the run that has, or last had, it, its selection's anchor and its caret.
    /// Where the column just put it, until the run reports it there.
    pub fn keyboard(&self, ui: &dyn ColumnUi) -> Option<(usize, usize, usize)> {
        if let Some((f, at)) = self.ahead.get().filter(|&(f, _)| self.is_run(f)) {
            return Some((f, at, at));
        }
        self.focused(ui).map(|f| (f, ui.run_anchor(), ui.run_caret()))
    }

    /// ⌘Z: the newest step is taken back, and the keyboard goes to where it was then. False when there is none (or the
    /// column is off).
    pub fn undo(&self, ui: &dyn ColumnUi) -> bool {
        self.step(ui, true)
    }

    /// ⌘⇧Z: the newest step taken back is taken again, and the keyboard goes to where it was after it.
    pub fn redo(&self, ui: &dyn ColumnUi) -> bool {
        self.step(ui, false)
    }

    fn step(&self, ui: &dyn ColumnUi, back: bool) -> bool {
        let any = {
            let h = self.history.borrow();
            let from = if back { &h.back } else { &h.forth };
            !from.is_empty()
        };
        // The line ↑ opened before a leading picture, left empty, goes before a step is taken (the column kept for the
        // way back holds no empty line), and stays when there is none.
        if any {
            self.close_head(ui);
        }
        let here = self.place(ui);
        let snap = {
            let shown = self.shown.borrow();
            let Some(s) = shown.as_ref() else { return false };
            let mut h = self.history.borrow_mut();
            let h = &mut *h;
            h.typing = None;
            let Some(e) = h.take(back) else { return false };
            h.put(!back, Entry { snap: Snap { column: s.column.clone(), tail: s.tail, head: s.head, link: s.link, focus: e.leave.or(here) }, leave: e.snap.focus });
            e.snap
        };
        self.restore(ui, snap);
        self.changed();
        true
    }

    /// A change to the pieces (a picture moved, resized or removed, its link edited): `change` makes it and returns
    /// where the keyboard goes after it, a run's row and a byte offset in its text, in the column as changed. The column
    /// shows the result with the keyboard there, and a redo of the step puts it there again. The caller sets that place:
    /// a change can move every run, and one that builds the rows again (any change but to the runs' text) leaves no run
    /// with the keyboard unless it names one; `None` leaves the keyboard alone. It is one undo step when the text
    /// changed; a change to the pieces alone (the body is the same) is none, or ⌘Z would seem to do nothing. True when
    /// the text changed (the note view's edit path then ran).
    pub fn apply(&self, ui: &dyn ColumnUi, change: impl FnOnce(&mut Column) -> Option<(usize, usize)>) -> bool {
        self.apply_shown(ui, |column, tail| {
            let place = change(column);
            *tail = tail_of(*tail, &column.pieces);
            place
        })
    }

    /// `apply`, for a change that also says whether the column's last run is the view's run after a trailing picture
    /// (`tail`: as it was, on the way in).
    pub(super) fn apply_shown(&self, ui: &dyn ColumnUi, change: impl FnOnce(&mut Column, &mut bool) -> Option<(usize, usize)>) -> bool {
        let here = self.place(ui);
        let (before, next, place) = {
            let shown = self.shown.borrow();
            let Some(s) = shown.as_ref() else { return false };
            let mut column = s.column.clone();
            let mut tail = s.tail;
            let place = change(&mut column, &mut tail);
            let before = Snap { column: s.column.clone(), tail: s.tail, head: s.head, link: s.link, focus: here };
            let mut next = Shown { ids: vec![0; column.pieces.len()], column, tail, note_rel: s.note_rel.clone(), link: None, head: s.head };
            next.head = next.head_open();
            next.link = s.link.and_then(|l| l.kept(s, &next));
            (before, next, place)
        };
        let changed = next.body() != body_of(&before.column, before.head);
        {
            let mut h = self.history.borrow_mut();
            h.typing = None;
            if changed {
                h.push(Entry { snap: before, leave: place });
            } else {
                // The column on show isn't the one the stacks' keyboard places were kept for: the new place is.
                for l in h.places() {
                    *l = place;
                }
            }
        }
        self.present(ui, next);
        self.ahead.set(None);
        if let Some((f, at)) = place.filter(|&(f, _)| self.is_run(f)) {
            self.put_keyboard(ui, f, at);
        }
        if changed {
            self.changed();
        } else {
            self.rows_moved();
        }
        changed
    }

    /// The run that has, or last had, the keyboard (`keyboard`), and its text: what the editing tools (a tag or a link
    /// accepted, bold and italic) act on, at the run's own offsets. `None` while no run has had it, while a picture is
    /// selected (the keyboard is on it, in no run), or should the run show a text other than the column's (their offsets
    /// would differ; `on_run_edited` keeps them alike).
    pub fn focused_text(&self, ui: &dyn ColumnUi) -> Option<(usize, String)> {
        if self.selected().is_some() {
            return None;
        }
        let (i, ..) = self.keyboard(ui)?;
        let t = self.shown.borrow().as_ref()?.run_text(i).to_string();
        let shows = self.rows.borrow().row_data(i).is_some_and(|r| r.text == t.as_str());
        shows.then_some((i, t))
    }

    /// `replace_in_run`, in the run that has, or last had, the keyboard.
    pub fn replace_in_focused(&self, ui: &dyn ColumnUi, range: Range<usize>, old: &str, new: &str) -> bool {
        self.keyboard(ui).is_some_and(|(i, ..)| self.replace_in_run(ui, i, range, old, new))
    }

    /// Bytes `range` of run `i`'s text, which hold `old` (what the caller measured the range in), become `new` (a tag or
    /// a link accepted, a selection wrapped, a spelling guess picked), its line breaks folded to `\n` (`fold_breaks`),
    /// the keyboard in the run after it: one undo step. As in the single editor, nothing changes for a note that can't
    /// be edited, a range outside the text, a `new` that is empty or already there, or one holding a character the editor
    /// would not insert (`editor::has_uninsertable`); nor for a range that doesn't hold `old` (logged). True when the text
    /// changed.
    pub fn replace_in_run(&self, ui: &dyn ColumnUi, i: usize, range: Range<usize>, old: &str, new: &str) -> bool {
        let new = fold_breaks(new);
        !crate::editor::has_uninsertable(&new) && self.splice_run(ui, i, range, old, &new)
    }

    /// `replace_in_run`, taking any character a paste would put in a run (a tab, a lone `\r`): what the column's catcher
    /// took in goes in whole.
    pub(super) fn splice_run(&self, ui: &dyn ColumnUi, i: usize, range: Range<usize>, old: &str, new: &str) -> bool {
        let new = fold_breaks(new);
        let new = new.as_ref();
        if ui.read_only() || new.is_empty() || old == new {
            return false;
        }
        let there = self.shown.borrow().as_ref().filter(|s| s.is_run(i)).and_then(|s| s.run_text(i).get(range.clone()).map(str::to_string));
        match there {
            Some(t) if t == old => {}
            Some(t) => {
                log::warn!("a replacement in run {i} expected {old:?} at {range:?}, found {t:?}: nothing changed");
                return false;
            }
            None => return false,
        }
        self.apply(ui, |column| {
            match column.pieces.get_mut(i) {
                Some(Piece::Text(t)) => t.replace_range(range.clone(), new),
                // The view's run after a trailing picture (empty): a piece once it holds text, as when typed in.
                _ => column.pieces.push(Piece::Text(new.to_string())),
            }
            Some((i, range.start + new.len()))
        })
    }

    fn is_run(&self, i: usize) -> bool {
        self.shown.borrow().as_ref().is_some_and(|s| s.is_run(i))
    }

    /// The text changed other than by typing: the mirror holds it by now; the note view's edit path follows.
    fn changed(&self) {
        let joined = self.joined();
        let f = self.on_change.borrow().clone();
        f(&joined);
    }

    /// Shows `snap` (an undo or a redo), the keyboard in its run at its caret. A picture whose file is gone, or whose
    /// thumbnail couldn't be read, comes back as its line of text, as it turned into when it was on show.
    fn restore(&self, ui: &dyn ColumnUi, snap: Snap) {
        let Snap { column, tail, head, link, mut focus } = snap;
        let Some(note_rel) = self.shown.borrow().as_ref().map(|s| s.note_rel.clone()) else { return };
        let mut next = Shown { ids: vec![0; column.pieces.len()], column, tail, note_rel, link, head };
        {
            let failed = self.failed.borrow();
            let gone = |p: &Piece| matches!(p, Piece::Picture { path, .. } if failed.contains(path) || !path.is_file());
            while let Some(m) = next.column.pieces.iter().position(gone).and_then(|i| next.merge(i)) {
                focus = focus.map(|f| {
                    let (f, at, _) = m.follow(f);
                    (f, at)
                });
                // The places kept for the column about to show (the step taken and the one under it) follow too.
                self.history.borrow_mut().follow(&m);
            }
        }
        self.present(ui, next);
        self.ahead.set(None);
        if let Some((f, at)) = focus.filter(|&(f, _)| self.is_run(f)) {
            self.put_keyboard(ui, f, at);
        }
    }

    /// `next` replaces the column on show, and the mirror follows. Laid out alike (the same pictures in the same rows),
    /// the runs whose text differs take the new text in place; otherwise the rows are built again (a picture shown before
    /// keeps its thumbnail) and set into the window's rows one by one. The model itself is never swapped: a run's view
    /// that stays takes its new text at once, so a caret asked for in it lands in that text, not in the one it held.
    fn present(&self, ui: &dyn ColumnUi, mut next: Shown) {
        let rows = self.rows.borrow().clone();
        let mut asks = Vec::new();
        let rebuilt = {
            let mut shown = self.shown.borrow_mut();
            let Some(s) = shown.as_mut() else { return };
            let rebuilt = if s.layout() == next.layout() {
                next.ids = next.column.pieces.iter().enumerate().map(|(i, p)| if matches!(p, Piece::Picture { .. }) { s.ids[i] } else { 0 }).collect();
                None
            } else {
                Some(self.rows_for(ui, s, &rows, &mut next, &mut asks))
            };
            *s = next;
            rebuilt
        };
        self.bump_generation();
        match rebuilt {
            Some(out) => {
                let n = out.len();
                for (i, row) in out.into_iter().enumerate() {
                    match rows.row_data(i) {
                        Some(r) if r == row => {}
                        Some(_) => rows.set_row_data(i, row),
                        None => rows.push(row),
                    }
                }
                while rows.row_count() > n {
                    rows.remove(rows.row_count() - 1);
                }
            }
            None => {
                let texts: Vec<(usize, String)> = {
                    let shown = self.shown.borrow();
                    let Some(s) = shown.as_ref() else { return };
                    (0..s.rows()).filter(|&i| s.is_run(i)).map(|i| (i, s.run_text(i).to_string())).collect()
                };
                for (i, t) in texts {
                    if let Some(mut r) = rows.row_data(i).filter(|r| r.text != t) {
                        r.text = t.into();
                        rows.set_row_data(i, r);
                    }
                }
            }
        }
        // A row built again may be one that showed the ring elsewhere.
        self.mark_selected();
        ui.mirror(&self.joined());
        let gen = self.gen.load(Ordering::SeqCst);
        for (id, path, px_w) in asks {
            self.request(gen, id, path, px_w);
        }
    }

    /// The rows of `next`, and its pictures' ids, built again: a picture on show keeps its row and id (its thumbnail
    /// may still be on its way), one whose thumbnail arrived this opening takes that row, and any other is asked for
    /// (`asks`).
    fn rows_for(&self, ui: &dyn ColumnUi, cur: &Shown, rows: &VecModel<PieceRow>, next: &mut Shown, asks: &mut Vec<(u64, PathBuf, u32)>) -> Vec<PieceRow> {
        let mut pool: Vec<(String, PieceRow, u64, PathBuf)> = cur
            .column
            .pieces
            .iter()
            .enumerate()
            .filter_map(|(i, p)| match p {
                Piece::Picture { raw, path, .. } => rows.row_data(i).map(|r| (raw.clone(), r, cur.ids[i], path.clone())),
                Piece::Text(_) => None,
            })
            .collect();
        let seen = self.seen.borrow();
        let cap = CAP_SHARE * self.column_max.get();
        let mut out = Vec::new();
        next.ids.clear();
        for p in &next.column.pieces {
            let (row, id) = match p {
                Piece::Text(t) => (text_row(t), 0),
                Piece::Picture { raw, pic, path } => match pool.iter().position(|(r, ..)| r == raw) {
                    Some(k) => {
                        let (_, row, id, _) = pool.remove(k);
                        (row, id)
                    }
                    None => match seen.get(raw) {
                        Some(row) => (row.clone(), self.id_for(p)),
                        None => {
                            let id = self.id_for(p);
                            // Still in the cloud, it shows at a placeholder's size until its thumbnail arrives.
                            let size = if self.st.store.is_stand_in(path) {
                                self.placeholders.borrow_mut().insert(id);
                                None
                            } else {
                                Some(image_size(path).unwrap_or((1, 1)))
                            };
                            let mut row = picture_row(ui, raw, pic, path, size, cap);
                            // The same file on show by another line (resized): its thumbnail shows until this one's comes.
                            if let Some((_, shown, ..)) = pool.iter().find(|(_, r, _, q)| q == path && r.loaded) {
                                row.image = shown.image.clone();
                                row.loaded = true;
                            }
                            asks.push((id, path.clone(), (row.w * ui.scale()).ceil().max(1.0) as u32));
                            (row, id)
                        }
                    },
                },
            };
            out.push(row);
            next.ids.push(id);
        }
        if next.tail_row() {
            out.push(text_row(""));
        }
        out
    }
}
