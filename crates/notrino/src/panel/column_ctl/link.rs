//! Edit Link: a picture's line as text in its run until the caret leaves it, then classified again.
use std::cell::OnceCell;
use std::path::{Path, PathBuf};

use notrino_core::md;
use notrino_core::pictures::{Piece, PictureLine};

use super::model::{tail_of, Shown};
use super::{ColumnCtl, ColumnUi};

/// A picture line being edited as text (Edit Link): the line of run `row` that starts at byte `start`. When the caret
/// leaves it, it is classified again: a picture once more, or text that is watched still, until it is a picture or its
/// start is edited away.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Link {
    pub(super) row: usize,
    pub(super) start: usize,
    /// The caret was on the line when last seen: leaving it now classifies it.
    pub(super) on: bool,
}

impl Link {
    /// Where the line starts after `old[a..b]` of its run became `new[a..c]` (`changed`). An edit after its start leaves
    /// it there. One at its start puts what it typed up to its last line break before the line (Return there moves the
    /// line down), and one there that took the line's own line break joined the next line on: that is no longer the
    /// line, which is no longer watched. One before it moves it, and one that took its start ends the watch.
    pub(super) fn edited(self, old: &str, (a, b, c): (usize, usize, usize), new: &str) -> Option<Link> {
        if a > self.start {
            return Some(self);
        }
        if a == self.start {
            if old[a..].find('\n').is_some_and(|k| b > a + k) {
                return None;
            }
            let ahead = new[a..c].rfind('\n').map_or(0, |k| k + 1);
            return Some(Link { start: self.start + ahead, ..self });
        }
        if b > self.start {
            return None;
        }
        let start = self.start - b + c;
        (start == 0 || new.as_bytes().get(start - 1) == Some(&b'\n')).then_some(Link { start, ..self })
    }

    /// The watch, after a change to the pieces from `old` to `new`: it stays while no row before its run was added or
    /// removed (each row before is the same run, or a picture of the same file, perhaps resized), and its run still
    /// has a line starting where the watched one did.
    pub(super) fn kept(self, old: &Shown, new: &Shown) -> Option<Link> {
        let same = |a: &Piece, b: &Piece| match (a, b) {
            (Piece::Text(x), Piece::Text(y)) => x == y,
            (Piece::Picture { path: p, .. }, Piece::Picture { path: q, .. }) => p == q,
            _ => false,
        };
        let rows_before = match (old.column.pieces.get(..self.row), new.column.pieces.get(..self.row)) {
            (Some(x), Some(y)) => x.iter().zip(y).all(|(a, b)| same(a, b)),
            _ => false,
        };
        let line = new.is_run(self.row) && line_start(new.run_text(self.row), self.start) == Some(self.start);
        (rows_before && line).then_some(self)
    }
}

/// Where the line holding byte `at` of `t` starts.
fn line_start(t: &str, at: usize) -> Option<usize> {
    t.get(..at).map(|b| b.rfind('\n').map_or(0, |k| k + 1))
}

impl ColumnCtl {
    /// Edit Link: picture `i` becomes its line of text in one run with the lines around it, the caret at the end of the
    /// line (the text is the same: no undo step). The line is watched: when the caret leaves it, it is classified again.
    /// Only one line is watched; one left as text before is text like any other from here on. False when the note can't
    /// be edited, or row `i` is no picture.
    pub fn edit_link(&self, ui: &dyn ColumnUi, i: usize) -> bool {
        if ui.read_only() || self.picture_id(i).is_none() {
            return false;
        }
        let i = self.leave_link(ui, i);
        if let Some(s) = self.shown.borrow_mut().as_mut() {
            s.link = None;
        }
        let Some(m) = self.unpicture(ui, i) else { return false };
        if let Some(s) = self.shown.borrow_mut().as_mut() {
            s.link = Some(Link { row: m.start, start: m.line.start, on: true });
        }
        self.put_keyboard(ui, m.start, m.line.end);
        true
    }

    /// Run `i` has the keyboard, its caret at byte `caret` of `text` (what the run shows now). Leaving the line whose
    /// link is edited classifies it again. A text that isn't the run's yet is an edit about to be reported: the check
    /// runs then (`on_run_edited`), against the new text.
    ///
    /// True when the run took the keyboard from the line ↑ opened before a leading picture, left empty: that line goes
    /// once the run is done reporting (`close_left_head`, on the next turn), as its view still reads its row number.
    pub fn caret_moved(&self, ui: &dyn ColumnUi, i: usize, caret: usize, text: &str) -> bool {
        self.ahead.set(None); // the keyboard is where the run says
        self.deselect();
        let current = self.shown.borrow().as_ref().is_some_and(|s| s.link.is_some() && s.is_run(i) && s.run_text(i) == text);
        if current {
            self.check_link(ui, i, caret);
        }
        i > 0 && self.shown.borrow().as_ref().is_some_and(Shown::head_open)
    }

    /// The caret is at `caret` in run `i`: if it left the line whose link is edited, the line is classified again.
    pub(super) fn check_link(&self, ui: &dyn ColumnUi, i: usize, caret: usize) {
        let left = {
            let mut shown = self.shown.borrow_mut();
            let Some(s) = shown.as_mut() else { return };
            let Some(l) = s.link else { return };
            let here = l.row == i && line_start(s.run_text(i), caret) == Some(l.start);
            s.link = Some(Link { on: here, ..l });
            l.on && !here
        };
        if left {
            self.reclassify(ui, Some((i, caret)));
        }
    }

    /// Another picture's menu or ⌥-click is about to put the caret elsewhere: a line whose link is edited, with the caret
    /// on it, is left first, as a caret move would leave it. Returns where row `i` is then.
    pub(super) fn leave_link(&self, ui: &dyn ColumnUi, i: usize) -> usize {
        let row = {
            let mut shown = self.shown.borrow_mut();
            let Some(l) = shown.as_mut().and_then(|s| s.link.as_mut()).filter(|l| l.on) else { return i };
            l.on = false;
            l.row
        };
        let made = self.reclassify(ui, self.place(ui));
        if i > row {
            i + made - 1
        } else {
            i
        }
    }

    /// The line whose link is edited is classified again, the keyboard at `focus`: a picture line outside code whose
    /// file resolves and reads becomes a picture, its run split around it, and is watched no more; anything else stays
    /// text, watched still. The text is the same either way (no undo step). Returns how many pieces its run became.
    fn reclassify(&self, ui: &dyn ColumnUi, focus: Option<(usize, usize)>) -> usize {
        let found = {
            let shown = self.shown.borrow();
            let Some(s) = shown.as_ref() else { return 1 };
            let Some(l) = s.link else { return 1 };
            let t = s.run_text(l.row);
            let Some(rest) = t.get(l.start..) else { return 1 };
            let end = l.start + rest.find('\n').unwrap_or(rest.len());
            self.classify_line(s, l.row, l.start, &t[l.start..end]).map(|(pic, path)| (l, end, pic, path))
        };
        let Some((l, end, pic, path)) = found else { return 1 };
        if let Some(s) = self.shown.borrow_mut().as_mut() {
            s.link = None;
        }
        let mut made = 1;
        self.apply_shown(ui, |column, tail| {
            let Some(Piece::Text(t)) = column.pieces.get(l.row).cloned() else { return focus };
            let last = l.row + 1 == column.pieces.len();
            let mut pieces = Vec::new();
            if l.start > 0 {
                pieces.push(Piece::Text(t[..l.start - 1].to_string()));
            }
            let pic_row = l.row + pieces.len();
            pieces.push(Piece::Picture { raw: t[l.start..end].to_string(), pic, path });
            if end < t.len() {
                pieces.push(Piece::Text(t[end + 1..].to_string()));
            }
            made = pieces.len();
            column.pieces.splice(l.row..=l.row, pieces);
            *tail = tail_of(*tail, &column.pieces);
            focus.and_then(|(f, at)| match f {
                f if f < l.row => Some((f, at)),
                f if f > l.row => Some((f + made - 1, at)),
                _ if at < l.start => Some((f, at)),
                _ if at > end => Some((pic_row + 1, at - end - 1)),
                // On the line: after the picture when a run follows it (the view's own after a trailing one), else at
                // the end of the run before it.
                _ if end < t.len() || last => Some((pic_row + 1, 0)),
                _ => l.start.checked_sub(1).map(|e| (f, e)),
            })
        });
        made
    }

    /// What `line`, at byte `start` of run `row`, is as a picture (`classify_at`).
    fn classify_line(&self, s: &Shown, row: usize, start: usize, line: &str) -> Option<(PictureLine, PathBuf)> {
        let (lf, at) = s.lf_text(row);
        self.classify_at(&s.note_rel, &lf, at + start, line)
    }

    /// What `line`, at byte `at` of `lf` (a column's text with `\n` line breaks, `Shown::lf_text`), is as a picture in
    /// the note at `note_rel`, read as an opening reads lines (`picture_of`), outside code, and with no thumbnail that
    /// failed this opening.
    pub(super) fn classify_at(&self, note_rel: &Path, lf: &str, at: usize, line: &str) -> Option<(PictureLine, PathBuf)> {
        let (pic, path, _) = self.picture_of(note_rel, &OnceCell::new(), line)?;
        if self.failed.borrow().contains(&path) {
            return None;
        }
        let first = at + (line.len() - line.trim_start().len());
        if md::code_blocks(lf, true).iter().any(|r| r.contains(&first)) {
            return None;
        }
        Some((pic, path))
    }
}
