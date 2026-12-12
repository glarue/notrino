//! New picture lines in the column (an attached picture, once copied), and the drop line while files hover over it.
use notrino_core::pictures::Piece;

use super::drag::row_tops;
use super::model::{boundary, lines, place_of, regroup, row_of_line, Shown};
use super::{ColumnCtl, ColumnUi};

/// Where new lines go in the column (`ColumnCtl::insert_lines`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Landing {
    /// A line boundary: a row, and a boundary in it, as `ColumnCtl::hover_end` gives it (`move_picture`'s `to`).
    Boundary((usize, usize)),
    /// After the caret's line in the run that has, or last had, the keyboard; after the picture selected; or at the end
    /// when no run has had it.
    AfterCaret,
}

/// Files hovering over the window, while their drop line shows (`ColumnCtl::hover_files`).
pub(super) struct Hover {
    /// The column's generation when its rows were measured: once it changes, they are measured again.
    generation: u64,
    /// Each row's top in the column, then the last row's bottom (logical px).
    tops: Vec<f32>,
    /// The boundary the drop line shows at.
    to: Option<(usize, usize)>,
}

/// Where the keyboard goes after new lines.
#[derive(Clone, Copy)]
enum After {
    /// A run's row, and a caret in its text.
    Run((usize, usize)),
    /// The picture at this row is selected: a picture follows it, and no run is there.
    Picture(usize),
}

impl ColumnCtl {
    /// `lines` go into the column at `at`, in order, each on a line of its own: one undo step. A line an opening would
    /// read as a picture (`classify_at`: its file resolves, outside code) is one, and its thumbnail is asked for; any
    /// other is text. The keyboard goes after the last line: at its end when it is text; else at the start of the run
    /// after it, or onto it (selected) when a picture follows it. False (nothing changed) when the note can't be edited,
    /// no column shows, `lines` is empty or there is no such boundary.
    pub fn insert_lines(&self, ui: &dyn ColumnUi, at: Landing, lines: &[String]) -> bool {
        if ui.read_only() || lines.is_empty() {
            return false;
        }
        let Some(b) = self.landing(ui, at) else { return false };
        // The empty line opened above a leading picture goes first (the body never held it), and its line with it.
        let b = if self.close_head(ui) { b.saturating_sub(1) } else { b };
        let Some((pieces, after)) = self.shown.borrow().as_ref().map(|s| self.put_in(s, b, lines)) else { return false };
        let changed = self.apply(ui, |column| {
            column.pieces = pieces;
            match after {
                Some(After::Run(place)) => Some(place),
                _ => None,
            }
        });
        if let Some(After::Picture(i)) = after {
            self.select(ui, i);
        }
        changed
    }

    /// `at` as a line boundary of the column on show: how many of its lines come before it (past its last line: the end).
    /// `None` with no column, or no such boundary.
    fn landing(&self, ui: &dyn ColumnUi, at: Landing) -> Option<usize> {
        let (selected, keyboard) = (self.selected(), self.keyboard(ui));
        let shown = self.shown.borrow();
        let s = shown.as_ref()?;
        let (pieces, rows) = (&s.column.pieces, s.rows());
        match at {
            Landing::Boundary(to) => boundary(pieces, rows, to),
            Landing::AfterCaret => match (selected, keyboard) {
                (Some(i), _) => Some(boundary(pieces, rows, (i, 0))? + 1),
                // The view's run after a trailing picture holds no line: the end, as with no run.
                (None, Some((f, _, caret))) if f < pieces.len() => {
                    let t = s.run_text(f).as_bytes();
                    let above = t[..caret.min(t.len())].iter().filter(|&&c| c == b'\n').count();
                    Some(boundary(pieces, rows, (f, 0))? + above + 1)
                }
                _ => Some(usize::MAX),
            },
        }
    }

    /// The pieces of `s` with `new` put in at line boundary `b` (past its last line: at the end), each a line of its own,
    /// and where the keyboard goes after the last of them.
    fn put_in(&self, s: &Shown, b: usize, new: &[String]) -> (Vec<Piece>, Option<After>) {
        let mut lines = lines(&s.column.pieces);
        let b = b.min(lines.len());
        lines.splice(b..b, new.iter().map(|l| Piece::Text(l.clone())));
        // The column's text once they are in (`Shown::lf_text`): each new line is read where it is in it.
        let lf = lines.iter().map(line_text).collect::<Vec<_>>().join("\n");
        let mut at: usize = lines[..b].iter().map(|l| line_text(l).len() + 1).sum();
        for (k, line) in new.iter().enumerate() {
            if let Some((pic, path)) = self.classify_at(&s.note_rel, &lf, at, line) {
                lines[b + k] = Piece::Picture { raw: line.clone(), pic, path };
            }
            at += line.len() + 1;
        }
        let last = b + new.len() - 1;
        let picture = |l: &Piece| matches!(l, Piece::Picture { .. });
        let (last_picture, next) = (picture(&lines[last]), lines.get(last + 1).map(picture));
        let pieces = regroup(lines);
        let after = match (last_picture, next) {
            (false, _) => place_of(&pieces, last, usize::MAX).map(After::Run),
            // At the end: the view's run after the trailing picture.
            (true, None) => Some(After::Run((pieces.len(), 0))),
            (true, Some(false)) => place_of(&pieces, last + 1, 0).map(After::Run),
            (true, Some(true)) => row_of_line(&pieces, last).map(After::Picture),
        };
        (pieces, after)
    }

    /// Files hover over the window, the pointer at `y` in the column's rows (logical px from the first row's top): they
    /// would land at the line boundary nearest it, as a picture dragged there would (`drag_to`), with no picture moved:
    /// between two lines of a run, or before or after a picture. Returns where that boundary shows (the drop line), and
    /// keeps it for `hover_end`. `None` for a note that can't be edited, or with no column on show. The rows are measured
    /// on the first hover, and again once the column changed (`generation`).
    pub fn hover_files(&self, ui: &dyn ColumnUi, y: f32) -> Option<f32> {
        if ui.read_only() {
            *self.hover.borrow_mut() = None;
            return None;
        }
        let rows = self.shown.borrow().as_ref()?.rows();
        let generation = self.generation();
        if self.hover.borrow().as_ref().is_none_or(|h| h.generation != generation) {
            let tops = row_tops(ui, rows);
            *self.hover.borrow_mut() = Some(Hover { generation, tops, to: None });
        }
        let tops = self.hover.borrow().as_ref()?.tops.clone();
        let found = self.nearest_boundary(ui, &tops, y);
        if let Some(h) = self.hover.borrow_mut().as_mut() {
            h.to = found.map(|(to, _)| to);
        }
        found.map(|(_, shows)| shows)
    }

    /// The files' hover ends (they dropped, or left): the boundary their drop line showed last, as `Landing::Boundary`
    /// takes it. `None` when none showed, or once the column changed since.
    pub fn hover_end(&self) -> Option<(usize, usize)> {
        let h = self.hover.borrow_mut().take()?;
        h.to.filter(|_| h.generation == self.generation())
    }

    /// Changes with every change to the column on show (typing included), and with every opening and leaving: a caller
    /// that kept a boundary (`hover_end`) can tell whether it still holds.
    pub fn generation(&self) -> u64 {
        self.edits.get()
    }

    /// The column on show changed (or another opening began): its generation goes on.
    pub(super) fn bump_generation(&self) {
        self.edits.set(self.edits.get().wrapping_add(1));
    }
}

/// A line of the column as written: a line of text, or a picture's line.
fn line_text(l: &Piece) -> &str {
    match l {
        Piece::Text(t) => t,
        Piece::Picture { raw, .. } => raw,
    }
}
