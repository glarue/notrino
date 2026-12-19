//! The pictures in the column: their sizes and rows, their thumbnails, opening one full size (or in Preview), and its
//! menu.
use std::cell::OnceCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::Ordering;

use notrino_core::pictures::{attachment_folder, parse_picture_line, resolve_picture, set_width, Piece, PictureLine};
use slint::{Model, Rgba8Pixel, SharedPixelBuffer};

use super::model::{tail_of, Merge};
use super::{ColumnCtl, ColumnUi, Preview, CAP_SHARE, MIN_STORED};
use crate::pixels::SlintPixels;
use crate::thumbs::image_size;
use crate::viewer::ViewPicture;
use crate::{PictureAction, PieceRow};

/// Where a picture opens in its default app (`platform::preview`): Open in Preview, and opening full size while no
/// viewer is set. A test build opens nothing unless a test sets a recorder.
pub(super) fn default_preview() -> Preview {
    #[cfg(not(test))]
    return Rc::new(|p: &Path| crate::platform::preview(p));
    #[cfg(test)]
    Rc::new(|p: &Path| log::debug!("a test would have opened {} full size", p.display()))
}

/// The size a picture shows at, in logical px: the smallest of the column width, its stored width (`|W`, from
/// `MIN_STORED` up), its own width (`natural`, in logical px: never upscaled) and the height cap times its aspect ratio,
/// which it keeps. Every size of a picture in the column comes from here.
pub fn shown_size(natural: (f32, f32), stored_w: Option<u32>, column_w: f32, cap_h: f32) -> (f32, f32) {
    let (nw, nh) = natural;
    if nw <= 0.0 || nh <= 0.0 {
        return (0.0, 0.0);
    }
    let aspect = nw / nh;
    let stored = stored_w.filter(|&s| s >= MIN_STORED).map_or(f32::INFINITY, |s| s as f32);
    let w = [column_w, nw, stored, cap_h * aspect].into_iter().fold(f32::INFINITY, f32::min).max(0.0);
    (w, w / aspect)
}

/// A picture's accessible label: its alt text without Markdown escapes and code-span backticks, or else the stem of
/// its file's name.
pub fn label(pic: &PictureLine, path: &Path) -> String {
    let mut alt = String::new();
    let mut chars = pic.alt.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek().is_some_and(char::is_ascii_punctuation) => alt.extend(chars.next()),
            '`' => {}
            c => alt.push(c),
        }
    }
    match alt.trim() {
        "" => path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default(),
        a => a.to_string(),
    }
}

/// Obsidian's attachment folder, read into `cell` once (`attachment_folder`), and only for a picture named without a
/// folder: a note without one reads nothing new.
fn attachments<'a>(root: &Path, cell: &'a OnceCell<Option<String>>, pic: &PictureLine) -> Option<&'a str> {
    // A target holding a separator is a path (percent-decoding never removes one): the folder isn't asked.
    if pic.target.contains(['/', '\\']) {
        return None;
    }
    cell.get_or_init(|| attachment_folder(root)).as_deref()
}

/// The size, in px, a picture still in the cloud shows at until its thumbnail arrives, as its own size is never read
/// (the read would wait for it to download): 4:3, and wider than any column, so it shows 4:3 at the column's width, at
/// most the usual height tall (`shown_size`).
pub const PLACEHOLDER_PX: (u32, u32) = (4000, 3000);

/// A line that is a picture (`picture_of`): its parts, its image file, and its size in px (`None`: still in the cloud).
pub type FoundPicture = (PictureLine, PathBuf, Option<(u32, u32)>);

/// The picture `line` is, for the note at `note_rel` in the notes folder `root`: it is one image embed whose file
/// resolves and whose header reads (a header that doesn't read never makes a picture), with the file's size in px. A
/// file still in the cloud (`in_cloud`) is never read: it is a picture whose size isn't known (`None`), shown at
/// `PLACEHOLDER_PX` until its thumbnail arrives. `attachments` holds Obsidian's attachment folder once read: one cell
/// per opening, or per page. The panel (openings and the watched line) and the browse window's loader read lines
/// through this, so they agree on what is a picture.
pub fn picture_of(
    root: &Path,
    note_rel: &Path,
    line: &str,
    attachments: &OnceCell<Option<String>>,
    in_cloud: &dyn Fn(&Path) -> bool,
) -> Option<FoundPicture> {
    let pic = parse_picture_line(line)?;
    let path = resolve_picture(root, note_rel, &pic, self::attachments(root, attachments, &pic))?;
    if in_cloud(&path) {
        return Some((pic, path, None));
    }
    let size = image_size(&path)?;
    Some((pic, path, Some(size)))
}

impl ColumnCtl {
    /// `picture_of` in this column's notes folder, its stand-ins the store's (`NoteStore::is_stand_in`).
    pub(super) fn picture_of(&self, note_rel: &Path, attachments: &OnceCell<Option<String>>, line: &str) -> Option<FoundPicture> {
        #[cfg(test)]
        let unread = attachments.get().is_none();
        let found = picture_of(self.st.store.root(), note_rel, line, attachments, &|p| self.st.store.is_stand_in(p));
        #[cfg(test)]
        if unread && attachments.get().is_some() {
            self.attachment_reads.set(self.attachment_reads.get() + 1);
        }
        found
    }

    /// The size of the picture at `path`, read from its header; `None` while it is still in the cloud
    /// (`NoteStore::is_stand_in`, never read) or its header doesn't read.
    pub(super) fn size_of(&self, path: &Path) -> Option<(u32, u32)> {
        if self.st.store.is_stand_in(path) {
            return None;
        }
        image_size(path)
    }

    /// Picture row `i` (with id `id`), shown at `PLACEHOLDER_PX` while its file was in the cloud (`placeholders`),
    /// takes its own size now that its thumbnail (`thumb` px) is here: its file's, when the thumbnail worker's read
    /// downloaded it; else (a thumbnail from the cache, read without the file, still in the cloud) the thumbnail's own,
    /// whose shape is the picture's.
    fn size_placeholder(&self, ui: &dyn ColumnUi, i: usize, id: u64, row: &mut PieceRow, thumb: (u32, u32)) {
        if !self.placeholders.borrow().contains(&id) {
            return;
        }
        let Some((raw, pic, path)) = self.shown.borrow().as_ref().and_then(|s| match s.column.pieces.get(i) {
            Some(Piece::Picture { raw, pic, path }) => Some((raw.clone(), pic.clone(), path.clone())),
            _ => None,
        }) else {
            return;
        };
        let px = self.size_of(&path).unwrap_or(thumb);
        let sized = picture_row(ui, &raw, &pic, &path, Some(px), CAP_SHARE * self.column_max.get());
        (row.w, row.h, row.natural_w, row.natural_h) = (sized.w, sized.h, sized.natural_w, sized.natural_h);
        self.placeholders.borrow_mut().remove(&id);
    }

    pub(super) fn id_for(&self, p: &Piece) -> u64 {
        match p {
            Piece::Text(_) => 0,
            Piece::Picture { .. } => {
                self.next_id.set(self.next_id.get() + 1);
                self.next_id.get()
            }
        }
    }

    pub(super) fn request(&self, gen: u64, id: u64, path: PathBuf, px_w: u32) {
        let hop = self.hop.borrow().clone();
        let deliver = Box::new(move |px: Option<SlintPixels>| {
            let px = px.map(|p| p.0);
            hop(Box::new(move |c: &ColumnCtl, ui: &dyn ColumnUi| c.thumb_arrived(ui, gen, id, px)))
        });
        self.st.thumbs.request_while(path, px_w, (self.gen.clone(), gen), deliver);
    }

    /// A thumbnail came back (on the main thread): picture `id` of opening `gen` shows it (at its own size, when it
    /// showed at a placeholder's: `size_placeholder`), or, when it couldn't be read (`None`), turns into its line of
    /// text. Either way the pictures drawn over the column follow (`pictures_changed`). One for another opening, or for a
    /// picture that is text by now, is dropped.
    pub fn thumb_arrived(&self, ui: &dyn ColumnUi, gen: u64, id: u64, px: Option<SharedPixelBuffer<Rgba8Pixel>>) {
        if gen != self.gen.load(Ordering::SeqCst) {
            return;
        }
        let Some((i, path)) = self.shown.borrow().as_ref().and_then(|s| {
            let i = s.ids.iter().position(|&x| x == id)?;
            match &s.column.pieces[i] {
                Piece::Picture { path, .. } => Some((i, path.clone())),
                Piece::Text(_) => None,
            }
        }) else {
            return;
        };
        match px {
            Some(px) => {
                let rows = self.rows.borrow().clone();
                if let Some(mut r) = rows.row_data(i) {
                    self.size_placeholder(ui, i, id, &mut r, (px.width(), px.height()));
                    r.image = slint::Image::from_rgba8(px);
                    r.loaded = true;
                    self.seen.borrow_mut().insert(r.text.to_string(), r.clone());
                    rows.set_row_data(i, r);
                    self.pictures_changed();
                }
            }
            None => {
                self.failed.borrow_mut().insert(path);
                self.unpicture(ui, i);
            }
        }
    }

    /// The user came back to the panel, or a picture is about to open full size: a picture whose file is gone turns into
    /// its line of text, so nothing shows that isn't there.
    pub fn recheck(&self, ui: &dyn ColumnUi) {
        loop {
            let gone = self.shown.borrow().as_ref().and_then(|s| s.column.pieces.iter().position(|p| matches!(p, Piece::Picture { path, .. } if !path.is_file())));
            match gone {
                Some(i) => {
                    self.unpicture(ui, i);
                }
                None => break,
            }
        }
    }

    /// Picture `i` becomes its line of text, joined with the runs around it: the text is unchanged. The run that last had
    /// the keyboard keeps its place in the text; it takes the keyboard back only when its row went (merged into this
    /// one) while the column held the keyboard.
    pub(super) fn unpicture(&self, ui: &dyn ColumnUi, i: usize) -> Option<Merge> {
        let focus = self.place(ui);
        let m = self.shown.borrow_mut().as_mut().and_then(|s| s.merge(i))?;
        self.bump_generation();
        self.ahead.set(self.ahead.get().map(|a| {
            let (f, at, _) = m.follow(a);
            (f, at)
        }));
        // Not a step (the text is the same), but the rows moved: typing goes on as a step of its own.
        self.history.borrow_mut().follow(&m);
        let rows = self.rows.borrow().clone();
        rows.set_row_data(m.start, text_row(&m.text));
        for _ in m.start + 1..m.end {
            rows.remove(m.start + 1);
        }
        ui.mirror(&self.joined());
        match focus.map(|f| (f, m.follow(f))) {
            Some((_, (f, at, true))) if ui.has_keyboard() => self.put_keyboard(ui, f, at),
            Some((was, (f, at, _))) if was != (f, at) => ui.renumber(f, at),
            _ => {}
        }
        self.rows_moved();
        Some(m)
    }

    /// Picture `i`'s id, while row `i` is a picture.
    pub(super) fn picture_id(&self, i: usize) -> Option<u64> {
        let shown = self.shown.borrow();
        let s = shown.as_ref()?;
        matches!(s.column.pieces.get(i), Some(Piece::Picture { .. })).then(|| s.ids[i])
    }

    /// The row of the picture with id `id`, while it is a picture on show.
    pub(super) fn row_of(&self, id: u64) -> Option<usize> {
        let shown = self.shown.borrow();
        let s = shown.as_ref()?;
        s.ids.iter().position(|&x| x == id).filter(|&i| matches!(s.column.pieces.get(i), Some(Piece::Picture { .. })))
    }

    /// Picture `i` was right-clicked: its menu is for it, whatever moves before a choice.
    pub fn menu_opened(&self, i: usize) {
        self.menu.set(self.picture_id(i));
    }

    /// A choice from the open picture menu: it acts on the picture right-clicked, at its row now; once that picture is
    /// gone (turned into its line of text meanwhile), on nothing.
    pub fn menu_action(&self, ui: &dyn ColumnUi, a: PictureAction) {
        if let Some(i) = self.menu.take().and_then(|id| self.row_of(id)) {
            self.picture_action(ui, i, a);
        }
    }

    /// A click on picture `i` (a release with no drag): with ⌥ held its link is edited, else it opens full size.
    pub fn picture_clicked(&self, ui: &dyn ColumnUi, i: usize, alt: bool) {
        if alt {
            self.edit_link(ui, i);
        } else {
            self.open_full_size(ui, i);
        }
    }

    /// A choice from picture `i`'s menu.
    fn picture_action(&self, ui: &dyn ColumnUi, i: usize, a: PictureAction) {
        match a {
            PictureAction::OpenFullSize => self.open_full_size(ui, i),
            PictureAction::OpenInPreview => self.open_in_preview(ui, i),
            PictureAction::EditLink => {
                self.edit_link(ui, i);
            }
            PictureAction::ResetSize => {
                self.reset_size(ui, i);
            }
            PictureAction::Remove => {
                self.remove_picture(ui, i);
            }
        }
    }

    /// Picture `i` opens full size, once the pictures' files are checked again: one whose file is gone turns into its
    /// line of text, and opens nothing. The viewer takes the column's pictures in body order, each labeled (`label`),
    /// and the chosen one's index among them; with no viewer set, its file opens in its default app (the `preview`
    /// seam).
    pub fn open_full_size(&self, ui: &dyn ColumnUi, i: usize) {
        let Some(k) = self.rechecked(ui, i) else { return };
        let view = self.viewer.borrow().clone();
        match view {
            Some(view) => {
                let (pics, at) = self.view_pictures(k);
                view(pics, at);
            }
            None => self.preview_row(k),
        }
    }

    /// Open in Preview: picture `i`'s file opens in its default app (the `preview` seam), once the pictures' files are
    /// checked again: one whose file is gone turns into its line of text, and opens nothing.
    pub fn open_in_preview(&self, ui: &dyn ColumnUi, i: usize) {
        if let Some(k) = self.rechecked(ui, i) {
            self.preview_row(k);
        }
    }

    /// Picture `i`'s row once the pictures' files are checked again (`recheck`): `None` when its file is gone, or row
    /// `i` is no picture.
    fn rechecked(&self, ui: &dyn ColumnUi, i: usize) -> Option<usize> {
        let id = self.picture_id(i)?;
        self.recheck(ui);
        self.row_of(id)
    }

    /// Picture `k`'s file opens in its default app (the `preview` seam).
    fn preview_row(&self, k: usize) {
        let path = match self.shown.borrow().as_ref().and_then(|s| s.column.pieces.get(k)) {
            Some(Piece::Picture { path, .. }) => path.clone(),
            _ => return,
        };
        let open = self.preview.borrow().clone();
        open(&path);
    }

    /// The column's pictures in body order, as the viewer steps through them (each file as resolved, and its `label`),
    /// and where picture `k` is among them.
    fn view_pictures(&self, k: usize) -> (Vec<ViewPicture>, usize) {
        let shown = self.shown.borrow();
        let mut at = 0;
        let mut pics = Vec::new();
        for (j, p) in shown.iter().flat_map(|s| s.column.pieces.iter().enumerate()) {
            if let Piece::Picture { pic, path, .. } = p {
                if j == k {
                    at = pics.len();
                }
                pics.push(ViewPicture { path: path.clone(), label: label(pic, path) });
            }
        }
        (pics, at)
    }

    /// Reset Size: picture `i`'s line loses its size part (`set_width(raw, None)`), every other byte kept. One undo step;
    /// the keyboard stays where it is. False when nothing changed.
    pub fn reset_size(&self, ui: &dyn ColumnUi, i: usize) -> bool {
        !ui.read_only() && self.set_picture_width(ui, i, None)
    }

    /// Picture `i`'s line takes width `width` (`set_width`: only its width part changes; `None` removes it). One undo
    /// step; the keyboard stays where it is (on the picture selected, if one is). False when nothing changed.
    pub(super) fn set_picture_width(&self, ui: &dyn ColumnUi, i: usize, width: Option<u32>) -> bool {
        let raw = match self.shown.borrow().as_ref().and_then(|s| s.column.pieces.get(i).cloned()) {
            Some(Piece::Picture { raw, .. }) => raw,
            _ => return false,
        };
        let Some((new, pic)) = set_width(&raw, width).and_then(|n| parse_picture_line(&n).map(|p| (n, p))) else { return false };
        if new == raw {
            return false;
        }
        let selected = self.selected();
        let here = if selected.is_some() { None } else { self.place(ui) };
        let changed = self.apply(ui, |column| {
            if let Some(Piece::Picture { raw, pic: p, .. }) = column.pieces.get_mut(i) {
                *raw = new;
                *p = pic;
            }
            here
        });
        // Its line changed, so its row was built again with a new id: selected, it stays selected (its ring, and what
        // is typed goes after it).
        if selected == Some(i) {
            self.selected.set(self.picture_id(i));
            self.mark_selected();
        }
        changed
    }

    /// Remove from Note: picture `i`'s line goes from the note (its image file stays), and the runs around it become
    /// one. The keyboard goes to where the line was. One undo step. False when the note can't be edited, or row `i` is
    /// no picture.
    pub fn remove_picture(&self, ui: &dyn ColumnUi, i: usize) -> bool {
        if ui.read_only() || self.picture_id(i).is_none() {
            return false;
        }
        let i = self.leave_link(ui, i);
        // The empty line opened before a leading picture goes first: the runs around the line removed are the body's.
        let i = if self.close_head(ui) { i - 1 } else { i };
        let here = self.place(ui);
        self.apply_shown(ui, |column, tail| {
            let p = &mut column.pieces;
            let last = p.len() - 1;
            let text = |k: Option<usize>| match k.and_then(|k| p.get(k)) {
                Some(Piece::Text(t)) => Some(t.clone()),
                _ => None,
            };
            let (before, after) = (text(i.checked_sub(1)), text(Some(i + 1)));
            let merged = before.is_some() && after.is_some();
            let mut place = match (before, after) {
                (Some(b), Some(a)) => {
                    p.splice(i - 1..=i + 1, [Piece::Text(format!("{b}\n{a}"))]);
                    Some((i - 1, b.len() + 1))
                }
                (Some(b), None) => {
                    p.remove(i);
                    Some((i - 1, b.len()))
                }
                (None, Some(_)) => {
                    p.remove(i);
                    Some((i, 0))
                }
                // No run next to it: the keyboard stays in its run, which may move up a row.
                (None, None) => {
                    p.remove(i);
                    here.map(|(f, at)| (if f > i { f - 1 } else { f }, at))
                }
            };
            if p.is_empty() {
                // The note's only line: an empty run takes its place, to type in.
                p.push(Piece::Text(String::new()));
                place = Some((0, 0));
            }
            // A run that held text before the line never becomes the view's run after a trailing picture.
            *tail = if i == last || (i + 1 == last && merged) { matches!(p.last(), Some(Piece::Picture { .. })) } else { tail_of(*tail, p) };
            place
        })
    }
}

/// The widest a picture `natural` in size (logical px) can show, its height at most `cap`: `shown_size` with no stored
/// width, in the column (a column not laid out yet, never in the panel, leaves it its own width).
pub(super) fn widest(ui: &dyn ColumnUi, natural: (f32, f32), cap: f32) -> f32 {
    shown_size(natural, None, column_width(ui, natural.0), cap).0
}

/// The column's width, or `fallback` while it isn't laid out yet.
fn column_width(ui: &dyn ColumnUi, fallback: f32) -> f32 {
    Some(ui.column_width()).filter(|w| *w > 0.0).unwrap_or(fallback)
}

pub(super) fn text_row(t: &str) -> PieceRow {
    PieceRow { kind: 0, text: t.into(), ..Default::default() }
}

/// A picture's row, its file `natural_px` (physical px) in size, shown at most `cap` tall; `None` (its file is still in
/// the cloud) shows at `PLACEHOLDER_PX`.
pub(super) fn picture_row(ui: &dyn ColumnUi, raw: &str, pic: &PictureLine, path: &Path, natural_px: Option<(u32, u32)>, cap: f32) -> PieceRow {
    let natural_px = natural_px.unwrap_or(PLACEHOLDER_PX);
    let scale = ui.scale().max(0.1);
    let natural = (natural_px.0 as f32 / scale, natural_px.1 as f32 / scale);
    // A column not laid out yet (never in the panel) leaves the picture its own width rather than none.
    let (w, h) = shown_size(natural, pic.width, column_width(ui, natural.0), cap);
    PieceRow {
        kind: 1,
        text: raw.into(),
        label: label(pic, path).into(),
        w,
        h,
        natural_w: natural.0,
        natural_h: natural.1,
        has_width: pic.width.is_some(),
        ..Default::default()
    }
}
