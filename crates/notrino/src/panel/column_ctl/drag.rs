//! Moving a picture by a drag, and resizing it by its corner handle.
use notrino_core::pictures::{Column, Piece};
use slint::Model;

use super::model::{boundary, move_line, moved_tail, moves};
use super::pictures::widest;
use super::{ColumnCtl, ColumnUi, CAP_SHARE};

/// A picture being dragged to move it (`ColumnCtl::drag_to`).
pub(super) struct Drag {
    id: u64,
    /// The column when the drag began: once rows came or went (a thumbnail that couldn't be read), a drop does nothing.
    column: Column,
    /// Each row's top in the column, then the last row's bottom (logical px).
    tops: Vec<f32>,
    /// Where it would go now, as `move_picture` takes it.
    to: Option<(usize, usize)>,
}

impl ColumnCtl {
    /// Moves picture `from`'s line to line boundary `to.1` of row `to.0` (a drop there): before the row's line `to.1`,
    /// or after its last line when `to.1` is past it (a picture is one line; the view's run after a trailing picture is
    /// the end). The line goes as written; a drop inside a run splits the run there. No blank line is added or removed,
    /// but one: when taking the line out would leave two blank lines in a row, the one after it goes too. One undo
    /// step. The keyboard stays where it was in the text, and a picture selected stays selected. False when nothing
    /// changed: the note can't be edited, row `from` is no picture, there is no such boundary, or it is the picture's
    /// own place.
    pub fn move_picture(&self, ui: &dyn ColumnUi, from: usize, to: (usize, usize)) -> bool {
        if ui.read_only() {
            return false;
        }
        let Some(id) = self.picture_id(from) else { return false };
        // The boundary as a line of the column (classifying a watched link again only regroups lines).
        let to = {
            let shown = self.shown.borrow();
            match shown.as_ref().filter(|s| moves(s, from, to)).and_then(|s| boundary(&s.column.pieces, s.rows(), to)) {
                Some(to) => to,
                None => return false,
            }
        };
        self.leave_link(ui, from);
        // The empty line opened above a leading picture goes first (the body never held it), and its line with it.
        let to = if self.close_head(ui) { to.saturating_sub(1) } else { to };
        let Some(from) = self.row_of(id) else { return false };
        let keep = self.selected().is_some();
        let here = self.place(ui);
        let moved = self.shown.borrow().as_ref().and_then(|s| {
            let (pieces, place) = move_line(&s.column.pieces, from, to, here)?;
            let tail = moved_tail(s.tail, &s.column.pieces, &pieces);
            Some((pieces, place, tail))
        });
        let Some((pieces, place, tail)) = moved else { return false };
        let changed = self.apply_shown(ui, |column, t| {
            column.pieces = pieces;
            *t = tail;
            if keep {
                None
            } else {
                place
            }
        });
        // The picture selected keeps the keyboard; the run that last had it is where its text went.
        if keep {
            if let Some((f, at)) = place {
                ui.renumber(f, at);
            }
        }
        changed
    }

    /// Picture `i` is dragged to move it, the pointer at `y` in the column's rows (logical px from the first row's
    /// top): it would go to the line boundary nearest the pointer, between two lines of a run or before or after a
    /// picture. Returns where that boundary shows (the drop line), or `None` at the picture's own place, where a drop
    /// changes nothing. The rows are measured when a drag begins.
    pub fn drag_to(&self, ui: &dyn ColumnUi, i: usize, y: f32) -> Option<f32> {
        if ui.read_only() {
            return None;
        }
        let id = self.picture_id(i)?;
        let (rows, current) = {
            let shown = self.shown.borrow();
            let s = shown.as_ref()?;
            (s.rows(), self.drag.borrow().as_ref().is_some_and(|d| d.id == id && d.column == s.column))
        };
        if !current {
            let tops = row_tops(ui, rows);
            let column = self.shown.borrow().as_ref()?.column.clone();
            *self.drag.borrow_mut() = Some(Drag { id, column, tops, to: None });
        }
        let tops = self.drag.borrow().as_ref()?.tops.clone();
        let (to, shows) = self.nearest_boundary(ui, &tops, y)?;
        let to = self.shown.borrow().as_ref().is_some_and(|s| moves(s, i, to)).then_some(to);
        if let Some(d) = self.drag.borrow_mut().as_mut() {
            d.to = to;
        }
        to.map(|_| shows)
    }

    /// The line boundary nearest `y` (`tops`: each row's top, then the last one's bottom), as a row and a boundary in
    /// it (`move_picture`'s `to`), and where it shows: a row's top and bottom, and in a run the top of each line after
    /// its first.
    pub(super) fn nearest_boundary(&self, ui: &dyn ColumnUi, tops: &[f32], y: f32) -> Option<((usize, usize), f32)> {
        let rows = tops.len().checked_sub(1).filter(|&n| n > 0)?;
        let r = tops[..rows].partition_point(|&t| t <= y).saturating_sub(1);
        let (top, bottom) = (tops[r], tops[r + 1]);
        let starts: Vec<usize> = match self.shown.borrow().as_ref()?.column.pieces.get(r) {
            Some(Piece::Text(t)) => t.match_indices('\n').map(|(k, _)| k + 1).collect(),
            Some(Piece::Picture { .. }) => Vec::new(),
            // The view's run after a trailing picture: the column's end.
            None => return Some(((r, 0), top)),
        };
        let n = starts.len() + 1;
        let at = |k: usize| match k {
            0 => top,
            k if k == n => bottom,
            k => top + ui.line_top(r, starts[k - 1]),
        };
        // The last boundary at or above the pointer, then the nearer of it and the next.
        let k = (0..=n).collect::<Vec<_>>().partition_point(|&k| at(k) <= y).saturating_sub(1);
        let next = (k + 1).min(n);
        let k = if y - at(k) <= at(next) - y { k } else { next };
        Some(((r, k), at(k)))
    }

    /// The drag that moves a picture ends: let go (`drop`), the picture moves where it would go (`drag_to`), unless the
    /// column changed since the drag began; else nothing changes. True when it moved.
    pub fn drag_end(&self, ui: &dyn ColumnUi, drop: bool) -> bool {
        let Some(d) = self.drag.borrow_mut().take() else { return false };
        let Some(to) = d.to.filter(|_| drop) else { return false };
        if !self.shown.borrow().as_ref().is_some_and(|s| s.column == d.column) {
            log::debug!("the column changed while a picture was dragged: it stays");
            return false;
        }
        self.row_of(d.id).is_some_and(|from| self.move_picture(ui, from, to))
    }

    /// Picture `i` resized to `width_px` (logical px: where its corner handle was let go): its line's width part becomes
    /// that width in 10 px steps, at least 80 (`snap_width`); at the widest the picture can show (`max_shown`) it has
    /// none, so Obsidian shows it as large as fits. Every other byte of the line is kept (`set_width`: an Obsidian
    /// `WxH` keeps its aspect). One undo step; the keyboard stays where it is. False when nothing changed.
    pub fn resize_picture(&self, ui: &dyn ColumnUi, i: usize, width_px: f32) -> bool {
        if ui.read_only() {
            return false;
        }
        let Some(max) = self.max_shown(ui, i) else { return false };
        self.set_picture_width(ui, i, snap_width(width_px, max))
    }

    /// The width picture `i` shows at while its corner handle is at `width_px`: what resizing it there gives.
    pub fn resize_preview(&self, ui: &dyn ColumnUi, i: usize, width_px: f32) -> f32 {
        match self.max_shown(ui, i) {
            Some(max) => snap_width(width_px, max).map_or(max, |w| w as f32),
            None => width_px,
        }
    }

    /// The widest picture `i` can show (logical px): the smallest of the column width, its own width and the height
    /// cap times its aspect ratio.
    pub(super) fn max_shown(&self, ui: &dyn ColumnUi, i: usize) -> Option<f32> {
        self.picture_id(i)?;
        let r = self.rows.borrow().row_data(i)?;
        Some(widest(ui, (r.natural_w, r.natural_h), CAP_SHARE * self.column_max.get()))
    }
}

/// Each of the first `rows` rows' top in the column, then the last one's bottom (logical px), as the column lays them
/// out now: what `nearest_boundary` takes.
pub(super) fn row_tops(ui: &dyn ColumnUi, rows: usize) -> Vec<f32> {
    let mut tops = vec![0.0];
    for r in 0..rows {
        tops.push(tops[r] + ui.row_height(r));
    }
    tops
}

/// The width a picture resized to `w` (logical px) stores: none at `max`, the widest it can show, or past it; else `w`
/// in 10 px steps, at least 80, and none when that step reaches `max`.
pub fn snap_width(w: f32, max: f32) -> Option<u32> {
    if w >= max {
        return None;
    }
    let w = ((w / 10.0).round() * 10.0).max(80.0);
    (w < max).then_some(w as u32)
}
