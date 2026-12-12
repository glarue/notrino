//! The keyboard across runs and pictures: the column's keys, a picture selected, and what is typed at it.
use notrino_core::pictures::Piece;
use slint::platform::Key;
use slint::{Model, SharedString};

use super::history::{fold_breaks, Typing};
use super::link::Link;
use super::pictures::text_row;
use super::{ColumnCtl, ColumnUi};
use crate::ColumnKey;

impl ColumnCtl {
    /// A key at the column (`column-key`, with no ⌘ or Ctrl held): before the run that has the keyboard sees it, or the
    /// column's own while a picture is selected (`k.picking`: its catcher has the keyboard). True when the column took
    /// it. While a panel popup is open (`popup`: the `#` popup, the link picker or the ⋯ menu), a run keeps its keys and
    /// Esc is the popup's. A held key's repeat never selects, removes or opens a picture.
    ///
    /// - In a run: ↑ on its first line and ↓ on its last move into the row above or below it, selecting the picture
    ///   there or entering the run there under the caret (`nearest`). Backspace or ← at its very start selects the
    ///   picture before it, and Delete or → at its very end the one after it.
    /// - With a picture selected: ↑ and ↓ go on the same way, and ↑ on a leading picture starts an empty line before it
    ///   (`line_before`); ← and → go to the row before or after it (a run's end or start). Space or ↩ opens it full
    ///   size, ⌥↩ edits its link, Backspace or Delete removes it (one undo step), and Esc gives the keyboard back to the
    ///   run that had it. What is typed is the catcher's (`on_typed`). A note that can't be edited only moves and opens.
    pub fn on_key(&self, ui: &dyn ColumnUi, k: &ColumnKey, popup: bool) -> bool {
        if !self.active() {
            return false;
        }
        if k.picking {
            return match self.selected() {
                Some(i) => self.picture_key(ui, i, k, popup),
                None => self.stray_key(ui, k),
            };
        }
        if popup {
            return false;
        }
        let Some((f, anchor, caret)) = self.keyboard(ui) else { return false };
        let end = self.shown.borrow().as_ref().map_or(0, |s| s.run_text(f).len());
        let plain = !k.alt && !k.shift;
        let picture = |t: usize| self.picture_id(t).is_some();
        let (at_start, at_end) = ((anchor, caret) == (0, 0), (anchor, caret) == (end, end));
        let before = || f.checked_sub(1).filter(|&t| picture(t)).map(|t| (t, true));
        let after = || Some(f + 1).filter(|&t| picture(t)).map(|t| (t, false));
        self.goal.set(None);
        let to = if is(k, Key::UpArrow) && plain && k.first_line {
            self.goal.set(Some(k.x));
            f.checked_sub(1).map(|t| (t, true))
        } else if is(k, Key::DownArrow) && plain && k.last_line {
            self.goal.set(Some(k.x));
            Some((f + 1, false))
        } else if ((is(k, Key::Backspace) && !k.repeat) || (is(k, Key::LeftArrow) && plain)) && at_start {
            before()
        } else if ((is(k, Key::Delete) && !k.repeat) || (is(k, Key::RightArrow) && plain)) && at_end {
            after()
        } else {
            None
        };
        to.is_some_and(|(t, up)| self.enter_row(ui, t, up))
    }

    /// The keyboard moves to row `t` from the row under it (`up`) or over it: a picture there is selected; a run takes
    /// the keyboard under the caret's x kept from the run it left (`goal`, from ↑ and ↓), else at its end (from under
    /// it) or its start. False when there is no row `t`.
    fn enter_row(&self, ui: &dyn ColumnUi, t: usize, up: bool) -> bool {
        if self.picture_id(t).is_some() {
            self.select(ui, t);
            return true;
        }
        let Some(end) = self.shown.borrow().as_ref().filter(|s| s.is_run(t)).map(|s| s.run_text(t).len()) else { return false };
        let at = match self.goal.take() {
            Some(x) => self.nearest(ui, t, up, x),
            None if up => end,
            None => 0,
        };
        self.put_keyboard(ui, t, at);
        true
    }

    /// The offset in run `t` whose caret is nearest `x` (in the text) on the run's last line (`up`: entered from under
    /// it) or its first, as the column's twin lays the text out: the caret keeps its place across what ↑ or ↓ crossed.
    fn nearest(&self, ui: &dyn ColumnUi, t: usize, up: bool, x: f32) -> usize {
        let Some(text) = self.shown.borrow().as_ref().map(|s| s.run_text(t).to_string()) else { return 0 };
        // The paragraph the line is in: a line never wraps across a line break.
        let (lo, hi) = if up { (text.rfind('\n').map_or(0, |k| k + 1), text.len()) } else { (0, text.find('\n').unwrap_or(text.len())) };
        let offsets: Vec<usize> = text[lo..hi].char_indices().map(|(k, _)| lo + k).chain([hi]).collect();
        let at = |k: usize| ui.caret_point(t, k);
        // The line: the paragraph's offsets whose caret shares the y of its last one (or its first).
        let y = at(if up { hi } else { lo }).1;
        let line = if up {
            &offsets[offsets.partition_point(|&k| at(k).1 < y - 0.5)..]
        } else {
            &offsets[..offsets.partition_point(|&k| at(k).1 <= y + 0.5)]
        };
        // Along the line the caret's x grows: the nearer of the two around `x`.
        let p = line.partition_point(|&k| at(k).0 < x);
        let off = |j: usize| line.get(j).map(|&k| (k, (at(k).0 - x).abs()));
        match (p.checked_sub(1).and_then(off), off(p)) {
            (Some(a), Some(b)) => if a.1 <= b.1 { a.0 } else { b.0 },
            (Some((k, _)), None) | (None, Some((k, _))) => k,
            (None, None) => if up { hi } else { lo },
        }
    }

    /// A key while picture `i` is selected (`on_key`).
    fn picture_key(&self, ui: &dyn ColumnUi, i: usize, k: &ColumnKey, popup: bool) -> bool {
        let edits = !ui.read_only();
        let held = |key: Key| is(k, key) && k.repeat;
        if [Key::Escape, Key::Space, Key::Return, Key::Backspace, Key::Delete].into_iter().any(held) {
            // A held key acts once, on its press.
            return !(is(k, Key::Escape) && popup);
        }
        if is(k, Key::Escape) {
            if popup {
                return false;
            }
            self.give_back(ui);
        } else if is(k, Key::UpArrow) && i == 0 {
            // Nothing over a leading picture: an empty line there to type in.
            if edits {
                self.line_before(ui);
            }
        } else if is(k, Key::UpArrow) || is(k, Key::DownArrow) {
            let up = is(k, Key::UpArrow);
            self.enter_row(ui, if up { i - 1 } else { i + 1 }, up);
        } else if is(k, Key::LeftArrow) || is(k, Key::RightArrow) {
            self.goal.set(None);
            let up = is(k, Key::LeftArrow);
            if let Some(t) = if up { i.checked_sub(1) } else { Some(i + 1) } {
                self.enter_row(ui, t, up);
            }
        } else if is(k, Key::Space) || (is(k, Key::Return) && !k.alt) {
            self.open_full_size(ui, i);
            if self.selected().is_none() {
                self.give_back(ui); // its file was gone: it is text now
            }
        } else if is(k, Key::Return) {
            if edits {
                self.deselect();
                self.edit_link(ui, i);
            }
        } else if is(k, Key::Backspace) || is(k, Key::Delete) {
            if edits {
                self.deselect();
                self.remove_picture(ui, i);
            }
        } else {
            // Typed text is the catcher's (`on_typed`), as are an input method's and a paste.
            return false;
        }
        true
    }

    /// A key while the column's catcher has the keyboard with no picture selected (the one selected turned into its
    /// line of text meanwhile): the keyboard goes back to the run that had it, and that is all the key does. What is
    /// typed is the catcher's, and goes to that run (`on_typed`).
    fn stray_key(&self, ui: &dyn ColumnUi, k: &ColumnKey) -> bool {
        if typed(&k.text).is_some() {
            return false;
        }
        self.give_back(ui).is_some()
    }

    /// What the catcher took in while the column had the keyboard (typed, composed or pasted): with a picture selected
    /// it goes on a new line after it (`type_after`); else (the picture went meanwhile) at the caret of the run that had
    /// the keyboard, whole, as a paste in that run would put it (`splice_run`). Each is one undo step, its line breaks
    /// folded to `\n`.
    pub fn on_typed(&self, ui: &dyn ColumnUi, text: &str) {
        if let Some(i) = self.selected() {
            if !self.type_after(ui, i, text) {
                log::warn!("the text typed after picture {i} was refused: {} bytes", text.len());
            }
            return;
        }
        let Some((f, at)) = self.give_back(ui) else {
            log::warn!("text typed with no picture selected and no run to go to: {} bytes", text.len());
            return;
        };
        if !self.splice_run(ui, f, at..at, "", text) {
            log::warn!("the text typed for run {f} at {at} was refused: {} bytes", text.len());
        }
    }

    /// No picture is selected, and the keyboard goes back to the run that last had it, where it was. Returns that place.
    fn give_back(&self, ui: &dyn ColumnUi) -> Option<(usize, usize)> {
        self.deselect();
        let place = self.place(ui)?;
        self.put_keyboard(ui, place.0, place.1);
        Some(place)
    }

    /// The keyboard to the run and caret that hold byte `at` of the joined body (`joined`): an offset in a picture's line,
    /// or its line break, lands at the start of the run after it, and one at or past the end at the end of the last run.
    /// No picture stays selected. A run takes the keyboard on the next turn: none is asked to when the keyboard is in
    /// that run at that caret already, or it would put the caret back before a key typed meanwhile (the key that ended
    /// reading: `NoteCtl::put_caret`). False when the column is off.
    pub fn put_at(&self, ui: &dyn ColumnUi, at: usize) -> bool {
        let Some((f, caret)) = self.shown.borrow().as_ref().and_then(|s| s.place_at(at)) else { return false };
        if self.selected().is_none() && ui.has_keyboard() && self.keyboard(ui) == Some((f, caret, caret)) {
            return true;
        }
        self.put_keyboard(ui, f, caret);
        true
    }

    /// The byte of the joined body (`joined`) the keyboard's caret is at, as `put_at` takes it: `None` while the column
    /// is off or no run has the keyboard.
    pub fn caret_at(&self, ui: &dyn ColumnUi) -> Option<usize> {
        let (f, _, caret) = self.keyboard(ui)?;
        self.shown.borrow().as_ref().map(|s| s.body_at(f, caret))
    }

    /// The keyboard to run `f`, the caret at byte `at`: no picture is selected.
    pub(super) fn put_keyboard(&self, ui: &dyn ColumnUi, f: usize, at: usize) {
        self.deselect();
        ui.focus_run(f, Some(at));
        self.ahead.set(Some((f, at)));
    }

    /// Picture `i` is selected: it shows its ring, and the column's catcher takes the keyboard.
    pub(super) fn select(&self, ui: &dyn ColumnUi, i: usize) {
        self.selected.set(self.picture_id(i));
        self.close_head(ui); // left empty, the line opened before a leading picture goes (the picture goes by its id)
        self.history.borrow_mut().typing = None; // typing after this is a step of its own
        self.mark_selected();
        ui.focus_column();
    }

    /// No picture is selected.
    pub(super) fn deselect(&self) {
        if self.selected.take().is_some() {
            self.mark_selected();
        }
    }

    /// The rows show the ring on the picture selected, and on no other row.
    pub(super) fn mark_selected(&self) {
        let sel = self.selected();
        let rows = self.rows.borrow().clone();
        for k in 0..rows.row_count() {
            if let Some(mut r) = rows.row_data(k).filter(|r| r.selected != (sel == Some(k))) {
                r.selected = !r.selected;
                rows.set_row_data(k, r);
            }
        }
    }

    /// Typing with picture `i` selected: `text` goes on a new line after the picture's line, at the start of the run
    /// after it or, with a picture after it (or the view's empty run after a trailing one), in a run of its own. The
    /// keyboard goes on after it. One undo step, which the typing that goes on there joins. False when nothing changed.
    fn type_after(&self, ui: &dyn ColumnUi, i: usize, text: &str) -> bool {
        // A run holds `\n` line breaks, whatever the note's (as `on_run_edited` makes them).
        let text = fold_breaks(text).into_owned();
        if text.is_empty() || self.picture_id(i).is_none() {
            return false;
        }
        self.deselect();
        let n = text.len();
        let changed = self.apply(ui, |column| {
            match column.pieces.get_mut(i + 1) {
                Some(Piece::Text(t)) => t.insert_str(0, &format!("{text}\n")),
                _ => column.pieces.insert(i + 1, Piece::Text(text.clone())),
            }
            Some((i + 1, n))
        });
        if changed {
            self.go_on_typing(i + 1, n);
        }
        changed
    }

    /// ↑ on a leading picture: an empty line before it, the keyboard there. It is provisional: the body holds it once
    /// something is typed in it (an edit like any other from then on), and left empty it goes (`close_head`), so it is
    /// no undo step and no edit.
    fn line_before(&self, ui: &dyn ColumnUi) {
        self.deselect();
        let from = self.place(ui);
        {
            let mut shown = self.shown.borrow_mut();
            let Some(s) = shown.as_mut() else { return };
            s.column.pieces.insert(0, Piece::Text(String::new()));
            s.ids.insert(0, 0);
            s.head = true;
            s.link = s.link.map(|l| Link { row: l.row + 1, ..l });
        }
        self.bump_generation();
        self.shift_places(|(f, at)| Some((f + 1, at)));
        self.head_from.set(from);
        self.rows.borrow().clone().insert(0, text_row(""));
        self.put_keyboard(ui, 0, 0);
        self.rows_moved();
    }

    /// The line ↑ opened before a leading picture goes, when it is still empty (the caret left it, or something else
    /// is about to change the column): its row goes, and the keyboard places kept for the column move up a row, one in
    /// the line back to where the keyboard was before it opened. No step, no edit: the body never held it. True when
    /// it went.
    pub(super) fn close_head(&self, ui: &dyn ColumnUi) -> bool {
        {
            let mut shown = self.shown.borrow_mut();
            let Some(s) = shown.as_mut().filter(|s| s.head_open()) else { return false };
            s.column.pieces.remove(0);
            s.ids.remove(0);
            s.head = false;
            s.link = s.link.and_then(|l| l.row.checked_sub(1).map(|row| Link { row, ..l }));
        }
        self.bump_generation();
        // The line's own keyboard goes back to where it was before the line opened, while that is a place in a run still
        // (rows may have come or gone since: a picture that couldn't be read); when no such place is kept (the line came
        // back by an undo), to the start of the first run after the leading picture.
        let from = {
            let shown = self.shown.borrow();
            let s = shown.as_ref();
            let kept = self.head_from.take().filter(|&(f, at)| s.is_some_and(|s| s.is_run(f) && s.run_text(f).get(..at).is_some()));
            kept.or_else(|| {
                let s = s?;
                (1..s.rows()).find(|&k| s.is_run(k)).map(|k| (k, 0))
            })
        };
        self.shift_places(|(f, at)| if f == 0 { from } else { Some((f - 1, at)) });
        self.rows.borrow().clone().remove(0);
        // The run that last had the keyboard moves up a row; the line's own goes back to the run before it.
        match ui.focused_run() {
            Some(0) => {
                if let Some((f, at)) = from {
                    ui.renumber(f, at);
                }
            }
            Some(f) => ui.renumber(f - 1, ui.run_caret()),
            None => {}
        }
        self.rows_moved();
        true
    }

    /// The line ↑ opened before a leading picture, left empty, goes while another run has the keyboard (`caret_moved`).
    pub fn close_left_head(&self, ui: &dyn ColumnUi) {
        if ui.focused_run().is_some_and(|f| f > 0) {
            self.close_head(ui);
        }
    }

    /// The rows moved without a step: the keyboard places kept for the column on show (the undo stacks', and where the
    /// column last put the keyboard) follow `f`, and typing that goes on is a step of its own.
    fn shift_places(&self, f: impl Fn((usize, usize)) -> Option<(usize, usize)>) {
        {
            let mut h = self.history.borrow_mut();
            h.typing = None;
            for l in h.places() {
                *l = l.and_then(&f);
            }
        }
        self.ahead.set(self.ahead.get().and_then(&f));
    }

    /// The step on top of the undo stack takes the typing that goes on in run `run` from `caret`.
    fn go_on_typing(&self, run: usize, caret: usize) {
        self.history.borrow_mut().typing = Some(Typing { run, caret, at: self.now() });
    }
}

/// `k` is the key `key`.
fn is(k: &ColumnKey, key: Key) -> bool {
    k.text == SharedString::from(key)
}

/// What a key with text `t` types: none for a key that types nothing (a control character, or the private-use codes
/// Slint gives its special keys), as in the runs' TextInput.
fn typed(t: &str) -> Option<&str> {
    (!t.is_empty() && !t.chars().any(|c| c.is_control() || ('\u{f700}'..='\u{f7ff}').contains(&c))).then_some(t)
}
