//! Scrolling the page on `BrowseCtl`: rows report where they are (`set_geometry`); the place is kept by row
//! (`anchor`, `restore`) through every change; the pictures near the view are asked for and those far from it let go;
//! older notes are asked for near the stream's end; the heat map's outline follows the block on top, and the
//! six-month strip's the weeks on screen.

use std::collections::HashMap;
use std::sync::atomic::Ordering;

use chrono::{Datelike, Days, NaiveDate};
use notrino_core::index::Seek;
use notrino_core::RowPictures;
use slint::{Rgba8Pixel, SharedPixelBuffer};

use super::{BrowseCtl, Fit, Load, Thumb, ThumbKey, PICTURE_CAP, ROW_THUMB_H, ROW_THUMB_MIN, ROW_THUMB_W};
use crate::browse::model::{Item, Picture, Row, RowKind};
use crate::browse::nav::Anchor;
use crate::panel::column_ctl::shown_size;
use crate::pixels::SlintPixels;

/// Within this many px of the stream's end (and with older notes to come), the next older chunk is asked for.
const OLDER_MARGIN: f32 = 600.0;

impl BrowseCtl {
    /// Where the page is scrolled, by row: the first row whose bottom is below the top of the view, and how far into
    /// it the view starts. At the very top, the top (a note that arrives above shows). An anchor still waiting for its
    /// row is the place.
    pub(crate) fn anchor(&self) -> Anchor {
        let (vy, _) = self.view();
        let s = self.stream.borrow();
        if let (Some(a), false) = (&s.pending, s.placed) {
            return a.clone();
        }
        if vy <= 0.0 {
            return Anchor::default();
        }
        let at = s.geo.iter().zip(&s.built).find_map(|(g, b)| {
            let (y, h) = (*g)?;
            (y + h > vy).then(|| Anchor { key: Some(b.row.key.clone()), offset: vy - y })
        });
        at.unwrap_or_default()
    }

    /// Puts the page back at `a`: its row at the same offset once it is laid out (now, when it is), following it until
    /// the user scrolls. No row: the top.
    pub(crate) fn restore(&self, a: &Anchor) {
        let at = {
            let mut s = self.stream.borrow_mut();
            match &a.key {
                None => {
                    s.pending = None;
                    Some(0.0)
                }
                Some(key) => {
                    let i = s.built.iter().position(|b| b.row.key == *key);
                    let at = i.and_then(|i| s.geo[i]).map(|(y, _)| y + a.offset);
                    s.pending = Some(a.clone());
                    s.placed = at.is_some();
                    at
                }
            }
        };
        if let Some(y) = at {
            self.set_view(y);
        }
    }

    /// Row `index` is at `y` in the stream and `h` tall (as the window laid it out). The editor follows the row being
    /// edited; the anchor waiting for it is put back; its pictures are asked for when it is near the view; near the
    /// end, older notes are.
    pub(crate) fn set_geometry(&self, index: usize, y: f32, h: f32) {
        let (place, key) = {
            let mut s = self.stream.borrow_mut();
            if index >= s.geo.len() {
                return;
            }
            s.geo[index] = Some((y, h));
            let key = s.built[index].row.key.clone();
            let at = s.pending.as_ref().filter(|a| a.key.as_ref() == Some(&key)).map(|a| y + a.offset);
            if at.is_some() {
                s.placed = true;
            }
            (at, key)
        };
        if self.model.borrow().editing() == Some(key.as_str()) {
            if let Some(w) = self.win.upgrade() {
                w.set_edit_y(y);
            }
        }
        if let Some(at) = place {
            self.set_view(at);
        }
        let (vy, vh) = self.view();
        if near(y, h, vy, vh) {
            self.ask_row(index);
        }
        self.near_end();
        self.follow_strip();
    }

    /// The user scrolled: the place is theirs now, and a chunk of older notes that failed may be asked for again.
    pub(super) fn scrolled(&self) {
        {
            let mut s = self.stream.borrow_mut();
            s.pending = None;
            s.older_from = None;
        }
        self.view_moved();
    }

    /// Scrolls the stream to `y` (never above its top).
    pub(super) fn set_view(&self, y: f32) {
        if let Some(w) = self.win.upgrade() {
            w.set_viewport_y(y.max(0.0));
        }
        self.view_moved();
    }

    fn view_moved(&self) {
        self.ask_near();
        self.near_end();
        self.follow_view_day();
        self.follow_strip();
    }

    /// How far down the stream is scrolled, and how tall its view is.
    pub(super) fn view(&self) -> (f32, f32) {
        self.win.upgrade().map_or((0.0, 0.0), |w| (w.get_viewport_y(), w.get_visible_height()))
    }

    /// Scrolls the least that shows row `i` whole, or its top when it is taller than the view, and keeps it there.
    pub(super) fn reveal(&self, i: usize) {
        let (vy, vh) = self.view();
        let (geo, key) = {
            let s = self.stream.borrow();
            let Some(b) = s.built.get(i) else { return };
            (s.geo[i], b.row.key.clone())
        };
        let Some((y, h)) = geo else { return self.restore(&Anchor { key: Some(key), offset: 0.0 }) };
        let to = if h > vh || y < vy {
            y
        } else if y + h > vy + vh {
            y + h - vh
        } else {
            return;
        };
        self.restore(&Anchor { key: Some(key), offset: to - y });
    }

    /// The day of the block on top of the view (its first block before the rows are laid out): of the stream's blocks,
    /// past the pins (which have no day).
    pub(super) fn top_day(&self) -> Option<NaiveDate> {
        let (vy, _) = self.view();
        let s = self.stream.borrow();
        let top = s.geo.iter().position(|g| g.is_some_and(|(y, h)| y + h > vy)).unwrap_or(0);
        let blocks = s.built.iter().skip(top).filter(|b| matches!(b.row.kind, RowKind::Block | RowKind::Dense));
        blocks.filter(|b| !b.row.pinned).find_map(|b| b.row.day)
    }

    /// The weeks (Sunday to Saturday) from the oldest note on screen's to the newest one's, as the rows are laid out;
    /// none before they are.
    pub(super) fn weeks_on_screen(&self) -> Option<(NaiveDate, NaiveDate)> {
        let (vy, vh) = self.view();
        let s = self.stream.borrow();
        let mut days = s.geo.iter().zip(&s.built).filter_map(|(g, b)| {
            let (y, h) = (*g)?;
            let note = matches!(b.row.kind, RowKind::Block | RowKind::Dense);
            if note && y + h > vy && y < vy + vh {
                b.row.day
            } else {
                None
            }
        });
        let first = days.next()?;
        let (oldest, newest) = days.fold((first, first), |(a, b), d| (a.min(d), b.max(d)));
        let sunday = |d: NaiveDate| {
            d.checked_sub_days(Days::new(u64::from(d.weekday().num_days_from_sunday()))).unwrap_or(d)
        };
        let newest = sunday(newest);
        Some((sunday(oldest), newest.checked_add_days(Days::new(6)).unwrap_or(newest)))
    }

    /// The heat map outlines the day of the block on top as the page scrolls.
    fn follow_view_day(&self) {
        if self.day_in_view() != self.side.borrow().outlined() {
            self.put_heat();
        }
    }

    /// Asks for the thumbnails of the rows within one view of the view.
    pub(super) fn ask_near(&self) {
        let (vy, vh) = self.view();
        let rows: Vec<usize> = {
            let s = self.stream.borrow();
            s.geo.iter().enumerate().filter(|(_, g)| g.is_some_and(|(y, h)| near(y, h, vy, vh))).map(|(i, _)| i).collect()
        };
        for i in rows {
            self.ask_row(i);
        }
    }

    /// Asks for the thumbnails row `i` shows (`shown_pictures`) not asked for yet, at the width they show at (in
    /// physical px), for this opening of the page: a block's pictures at the page's size, a dense row's first one at a
    /// row's (in the Thumbnail style; in the Icon style it has none). A hidden line has none.
    fn ask_row(&self, i: usize) {
        let thumbs = self.row_thumbs();
        let asks: Vec<(ThumbKey, u32)> = {
            let mut s = self.stream.borrow_mut();
            let Some(b) = s.built.get(i) else { return };
            let (width, scale) = (b.look.width, b.look.scale);
            let mut asks: Vec<(ThumbKey, u32)> = Vec::new();
            for (p, fit) in shown_pictures(&b.row, thumbs) {
                let key = (p.path.clone(), fit);
                if !s.thumbs.contains_key(&key) && !asks.iter().any(|(k, _)| *k == key) {
                    let (w, _) = fit_size(p, fit, width, scale);
                    asks.push((key, (w * scale).ceil().max(1.0) as u32));
                }
            }
            for (key, _) in &asks {
                s.thumbs.insert(key.clone(), Thumb::Asked);
            }
            asks
        };
        let n = self.openings.load(Ordering::SeqCst);
        for ((path, fit), px_w) in asks {
            #[cfg(test)]
            self.asked.borrow_mut().push((path.clone(), px_w));
            let hop = self.hop();
            let key = (path.clone(), fit);
            let deliver = Box::new(move |px: Option<SlintPixels>| {
                let px = px.map(|p| p.0);
                hop(Box::new(move |b: &BrowseCtl| b.on_thumb(n, key, px)))
            });
            self.st.thumbs.request_while(path, px_w, (self.openings.clone(), n), deliver);
        }
    }

    /// Dense rows show their first picture's thumbnail (the Thumbnail style).
    pub(super) fn row_thumbs(&self) -> bool {
        self.row_pictures.get() == RowPictures::Thumbnail
    }

    /// A thumbnail came back (on the main thread): the rows that show it (its picture at its fit) show it, or keep
    /// their placeholder (a dense row, its glyph) when it couldn't be read (`None`). A block's picture still in the
    /// cloud, shown 4:3 till now, takes the thumbnail's size, whose shape is the picture's
    /// (`PageModel::size_placeholder`). One for an earlier opening, or let go meanwhile, is dropped. Past the picture
    /// budget, those farthest from the view are let go.
    pub(crate) fn on_thumb(&self, n: u64, key: ThumbKey, px: Option<SharedPixelBuffer<Rgba8Pixel>>) {
        if n != self.openings.load(Ordering::SeqCst) {
            return;
        }
        let path = key.0.clone();
        let sized = px.as_ref().filter(|_| key.1 == Fit::Page).map(|b| (b.width(), b.height()));
        {
            let mut s = self.stream.borrow_mut();
            if !matches!(s.thumbs.get(&key), Some(Thumb::Asked)) {
                return;
            }
            let thumb = match px {
                Some(px) => {
                    s.serial += 1;
                    let bytes = px.width() as usize * px.height() as usize * 4;
                    Thumb::Shown { image: slint::Image::from_rgba8(px), serial: s.serial, bytes }
                }
                None => Thumb::Failed,
            };
            s.thumbs.insert(key, thumb);
        }
        self.let_go();
        match sized.filter(|_| self.model.borrow().in_cloud(&path)) {
            Some(px) => self.change(|m| m.size_placeholder(&path, px)),
            None => self.put_rows(),
        }
    }

    /// Past the picture budget (`PICTURE_BYTES` of decoded thumbnails), those farthest from the view go back to
    /// placeholders (to be asked for again when they come near), until the rest fit. One near the view is never let go:
    /// it would only be asked for again.
    fn let_go(&self) {
        let (vy, vh) = self.view();
        let budget = self.picture_bytes.get();
        let thumbs = self.row_thumbs();
        let mut s = self.stream.borrow_mut();
        let size = |t: &Thumb| if let Thumb::Shown { bytes, .. } = t { *bytes } else { 0 };
        let mut held: usize = s.thumbs.values().map(size).sum();
        if held <= budget {
            return;
        }
        // Each picture's distance from the view, by its nearest row: none for a row near it, the most for one not laid
        // out or no longer on the page.
        let mut far: HashMap<ThumbKey, f32> = HashMap::new();
        for (b, g) in s.built.iter().zip(&s.geo) {
            let d = match *g {
                Some((y, h)) if near(y, h, vy, vh) => 0.0,
                Some((y, h)) => (vy - (y + h)).max(y - (vy + vh)),
                None => f32::INFINITY,
            };
            for (p, fit) in shown_pictures(&b.row, thumbs) {
                let e = far.entry((p.path.clone(), fit)).or_insert(f32::INFINITY);
                *e = e.min(d);
            }
        }
        let mut gone: Vec<(f32, ThumbKey, usize)> = s
            .thumbs
            .iter()
            .filter(|(_, t)| size(t) > 0)
            .map(|(k, t)| (far.get(k).copied().unwrap_or(f32::INFINITY), k.clone(), size(t)))
            .filter(|(d, _, _)| *d > 0.0)
            .collect();
        gone.sort_by(|a, b| b.0.total_cmp(&a.0));
        for (_, p, bytes) in gone {
            if held <= budget {
                break;
            }
            s.thumbs.remove(&p);
            held -= bytes;
        }
    }

    /// The place to keep while newer notes come in above: the anchor, unless it is the top, "Show newer" (which goes
    /// with them) or the add row under it (they come in under it); then the first row under those, at the same pixel
    /// (its offset may be negative).
    pub(super) fn newer_anchor(&self) -> Anchor {
        let a = self.anchor();
        let (vy, _) = self.view();
        let s = self.stream.borrow();
        let Some(i) = s.built.iter().position(|b| b.row.kind == RowKind::ShowNewer) else { return a };
        let add = s.built.get(i + 1).filter(|b| b.row.kind == RowKind::AddRow);
        if a.key.as_ref().is_some_and(|k| *k != s.built[i].row.key && add.is_none_or(|b| *k != b.row.key)) {
            return a;
        }
        let i = i + usize::from(add.is_some());
        let under = s.built.get(i + 1).zip(s.geo.get(i + 1).copied().flatten());
        under.map_or(a, |(b, (y, _))| Anchor { key: Some(b.row.key.clone()), offset: vy - y })
    }

    /// Near the stream's end with older notes to come, the next chunk is asked for, while no page is on its way; after
    /// one failed, not from the same note until the next page arrives or the user scrolls (`older_from`).
    fn near_end(&self) {
        let (vy, vh) = self.view();
        let from = {
            let m = self.model.borrow();
            let s = self.stream.borrow();
            if s.load.is_some() || !m.has_older() {
                return;
            }
            let Some(end) = s.geo.last().copied().flatten().map(|(y, h)| y + h) else { return };
            let from = m.oldest_cursor().filter(|c| vy + vh >= end - OLDER_MARGIN && s.older_from.as_ref() != Some(c));
            let Some(from) = from else { return };
            from
        };
        if !self.on_show() {
            return;
        }
        let page = self.history.borrow().current().page.clone();
        self.request_page(page, Seek::Before(from), Load::Older, false);
    }
}

/// A row at `y`, `h` tall, is within one view (`vh`) of the view at `vy`.
fn near(y: f32, h: f32, vy: f32, vh: f32) -> bool {
    y < vy + 2.0 * vh && y + h > vy - vh
}

/// The pictures row `r` shows a thumbnail of, and at which fit: a block's, at the page's size; a dense row's first one,
/// at a row's, in the Thumbnail style (`row_thumbs`; none in the Icon style).
pub(super) fn shown_pictures(r: &Row, row_thumbs: bool) -> Vec<(&Picture, Fit)> {
    match r.kind {
        RowKind::Dense => r.picture.iter().filter(|_| row_thumbs).map(|p| (p, Fit::Row)).collect(),
        _ => r
            .items
            .iter()
            .filter_map(|it| match it {
                Item::Picture(p) => Some((p, Fit::Page)),
                Item::Line(_) => None,
            })
            .collect(),
    }
}

/// The size picture `p` is drawn at in its `fit` (what its thumbnail is asked for at): a block's (`picture_size`), or
/// a dense row's (`row_thumb_drawn`).
pub(super) fn fit_size(p: &Picture, fit: Fit, width: f32, scale: f32) -> (f32, f32) {
    match fit {
        Fit::Page => picture_size(p, width, scale),
        Fit::Row => row_thumb_drawn(p, scale),
    }
}

/// Picture `p`'s own size in points at `scale`.
fn natural(p: &Picture, scale: f32) -> (f32, f32) {
    let scale = scale.max(0.1);
    (p.px.0 as f32 / scale, p.px.1 as f32 / scale)
}

/// A dense row's thumbnail of `p` at `scale`: its box, within `ROW_THUMB_W` × `ROW_THUMB_H` with its aspect kept, but
/// at least `ROW_THUMB_MIN` on each side (a picture of an extreme shape is cropped to fill it). Never larger than the
/// picture itself.
pub(crate) fn row_thumb_size(p: &Picture, scale: f32) -> (f32, f32) {
    let (w, h) = natural(p, scale);
    if w <= 0.0 || h <= 0.0 {
        return (0.0, 0.0);
    }
    let (fw, fh) = if w <= ROW_THUMB_W && h <= ROW_THUMB_H {
        (w, h)
    } else if w * ROW_THUMB_H > h * ROW_THUMB_W {
        (ROW_THUMB_W, h * ROW_THUMB_W / w)
    } else {
        (w * ROW_THUMB_H / h, ROW_THUMB_H)
    };
    (fw.max(ROW_THUMB_MIN.min(w)), fh.max(ROW_THUMB_MIN.min(h)))
}

/// The size a dense row's thumbnail of `p` is drawn at to fill its box (`row_thumb_size`, which crops it): the box
/// itself, or wider or taller than it for a picture of an extreme shape. Never larger than the picture itself.
fn row_thumb_drawn(p: &Picture, scale: f32) -> (f32, f32) {
    let (w, h) = natural(p, scale);
    let (bw, bh) = row_thumb_size(p, scale);
    if w <= 0.0 || h <= 0.0 {
        (0.0, 0.0)
    } else if bw * h >= bh * w {
        (bw, h * bw / w)
    } else {
        (w * bh / h, bh)
    }
}

/// A picture's size on the page: `shown_size` for a block `width` wide at `scale` (its own width when the page isn't
/// laid out yet), at most `PICTURE_CAP` tall.
pub(super) fn picture_size(p: &Picture, width: f32, scale: f32) -> (f32, f32) {
    let scale = scale.max(0.1);
    let natural = (p.px.0 as f32 / scale, p.px.1 as f32 / scale);
    let width = if width > 0.0 { width } else { natural.0 };
    shown_size(natural, p.stored_w, width, PICTURE_CAP)
}
