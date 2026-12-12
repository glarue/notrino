//! Column mode: an edit of a note whose body has pictures shows as a column (`NoteColumn`): an editor per run of text
//! and a block per picture, scrolled as one; `enter_whole` shows any body so (the browse window's edit of a note). The
//! body is the truth (`notrino_core::pictures::Column`): the column is split from it and joins back to it byte for byte,
//! and the joined text is mirrored into the window's editor text, so every reader of the note's text (save, drafts,
//! conflicts) works unchanged.
//!
//! Main-thread only. Thumbnails decode on the `ThumbCache` worker and come back through the hop, tagged with the
//! opening they were asked for: one for a note shown before is dropped, and one still queued when its opening ended is
//! never decoded.
//!
//! Undo: the column has one undo of its own, for typing in any run and for every change to its pieces (`apply`). Its
//! stacks hold snapshots: the column, and the run that had the keyboard with its caret. The runs' own TextInput undo
//! is never used (the card's key scope takes ⌘Z and ⌘⇧Z first).
//!
//! A picture opens full size on a click, Space or Enter: in the viewer, with the note's pictures (through a seam tests
//! record). Its menu opens it so too, or in Preview (`platform::preview`, through another seam), edits its link (the line
//! becomes text in its run until the caret leaves it), resets its size or removes its line; the image file is never
//! touched.
//!
//! The editing tools (a tag or a link accepted, bold and italic, a spelling guess) act on the run that has the keyboard
//! (`focused_text`, `replace_in_focused`), each as one undo step.
//!
//! The keyboard moves across runs and pictures (`on_key`): ↑ and ↓ at a run's edge, Backspace at its start and Delete
//! at its end select the picture next to it, which the column's own key scope then holds; the keys act on it from
//! there.
//!
//! A picture moves by a drag (`drag_to`, `drag_end`: its line goes as written to another line boundary,
//! `move_picture`) and resizes by its corner handle (`resize_picture`: only its line's width part changes), each one
//! undo step.
//!
//! New picture lines go in at a line boundary or after the caret (`insert_lines`: an attached picture, once copied), one
//! undo step; while files hover over the window, the drop line shows where they would land (`hover_files`).
//!
//! A note opened to read shows formatted over its column (`NoteCtl`'s reading): the body it holds, parsed whole, its
//! pictures the column's (`reading`), each drawn as the column draws it (`picture_lines`) and again whenever the
//! column's picture changes (`set_on_pictures`).
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use notrino_core::pictures::{Column, Piece, PictureLine};
use slint::{Model, ModelRc, VecModel};

use crate::appstate::AppState;
use crate::panel::reading::Reading;
use crate::viewer::ViewPicture;
use crate::{BLine, PanelWindow, PieceRow};

mod attach;
mod connect;
mod drag;
mod history;
mod keys;
mod link;
mod model;
mod pictures;

pub use attach::Landing;
pub use connect::{connect, ColumnHost, ColumnWindow};
pub use drag::snap_width;
pub use pictures::{label, picture_of, shown_size, PLACEHOLDER_PX};

use attach::Hover;
use drag::Drag;
use history::History;
use model::Shown;
use pictures::{default_preview, picture_row, text_row};

/// What `ColumnCtl` needs of the window that shows its column (the panel now; the browse window later).
pub trait ColumnUi {
    /// Column mode on or off: the column shows in place of the single editor, which is hidden and disabled.
    fn show_column(&self, on: bool);
    fn set_rows(&self, rows: ModelRc<PieceRow>);
    /// The text every reader of the note reads: the column, joined.
    fn mirror(&self, text: &str);
    /// The keyboard to run `i`, the caret at byte `at` (`None` keeps the run's caret).
    fn focus_run(&self, i: usize, at: Option<usize>);
    /// The run that has, or last had, the keyboard.
    fn focused_run(&self) -> Option<usize>;
    /// Its caret, a byte offset in its text.
    fn run_caret(&self) -> usize;
    /// The other end of its selection (the caret's offset when nothing is selected).
    fn run_anchor(&self) -> usize;
    /// The widest a picture may show, in logical px.
    fn column_width(&self) -> f32;
    /// Physical px per logical px.
    fn scale(&self) -> f32;
    /// The column back at its top, with no run focused yet (a new note).
    fn reset_view(&self);
    /// The keyboard is in the column (a run took it, and nothing else in the window took it since).
    fn has_keyboard(&self) -> bool;
    /// The rows moved: the run that last had the keyboard is row `i` now, caret at `at`. Nothing is focused.
    fn renumber(&self, i: usize, at: usize);
    /// The note can't be edited: a picture only opens full size.
    fn read_only(&self) -> bool;
    /// The column itself takes the keyboard (a picture is selected): its keys come to `ColumnCtl::on_key`, and what it
    /// takes in to `ColumnCtl::on_typed`.
    fn focus_column(&self);
    /// Where the caret shows at byte `at` of run `i`'s text, in the text (logical px).
    fn caret_point(&self, i: usize, at: usize) -> (f32, f32);
    /// Row `i`'s height in the column (logical px).
    fn row_height(&self, i: usize) -> f32;
    /// Where the line holding byte `at` of run `i`'s text starts, from the top of the run's row (logical px).
    fn line_top(&self, i: usize, at: usize) -> f32;
}

crate::column_window!(PanelWindow);

/// A thumbnail delivery: runs on the main thread, with the column and its window.
pub type Delivery = Box<dyn FnOnce(&ColumnCtl, &dyn ColumnUi) + Send>;
/// Takes a delivery from the thumbnail worker to the main thread: the event loop in the app, a channel in tests.
type Hop = Arc<dyn Fn(Delivery) + Send + Sync>;
/// Takes the column's text, joined, after it changed other than by typing.
type OnChange = Rc<dyn Fn(&str)>;
/// Runs after the rows changed with the text the same.
type OnRows = Rc<dyn Fn()>;
/// Opens an image file in its default app.
type Preview = Rc<dyn Fn(&Path)>;
/// Opens the viewer on a note's pictures, in body order, at the one chosen (its index among them).
type View = Rc<dyn Fn(Vec<ViewPicture>, usize)>;
/// Each picture's image size (px), by its file, as its header reads; `None` for a file still in the cloud, never read.
type Sizes = HashMap<PathBuf, Option<(u32, u32)>>;

/// The note view's height limit with pictures, until the setting reaches the column (`max_list_h`'s default).
const COLUMN_MAX: f32 = 420.0;
/// A picture is at most this share of the note view's height limit tall.
const CAP_SHARE: f32 = 0.75;
/// Typing in a run is one undo step until a pause this long (or the caret jumps, or another run takes the keyboard).
const PAUSE: Duration = Duration::from_secs(1);

/// A stored width under this many px sizes nothing (`|0` would show the picture as nothing, hiding its line); the line
/// keeps it.
const MIN_STORED: u32 = 16;

pub struct ColumnCtl {
    st: Arc<AppState>,
    shown: RefCell<Option<Shown>>,
    /// The rows the window shows. A run's row takes its text as it is typed (the run is bound to it both ways), so it is
    /// never replaced while typed in.
    rows: RefCell<Rc<VecModel<PieceRow>>>,
    /// Bumped by every opening and leaving: a thumbnail asked for in another one is dropped. The worker reads it too: a
    /// job still queued once it moved on is never decoded.
    gen: Arc<AtomicU64>,
    next_id: Cell<u64>,
    hop: RefCell<Hop>,
    /// The note view's height limit with pictures (the cap is `CAP_SHARE` of it).
    column_max: Cell<f32>,
    /// The column's undo and redo, for this opening.
    history: RefCell<History>,
    /// The pictures whose thumbnail couldn't be read this opening: a step that brings one back shows its line as text.
    failed: RefCell<HashSet<PathBuf>>,
    /// Each picture line's row once its thumbnail arrived, this opening: a step that brings it back shows it at once.
    seen: RefCell<HashMap<String, PieceRow>>,
    /// The pictures (by id) shown at a placeholder's size, their files still in the cloud (`PLACEHOLDER_PX`): each
    /// takes its own size when its thumbnail arrives.
    placeholders: RefCell<HashSet<u64>>,
    /// Runs after an undo, a redo or a change to the pieces changed the text, with the text joined (the note view's edit
    /// path, as for typing).
    on_change: RefCell<OnChange>,
    /// Runs after the rows changed with the text the same (a picture turned into its line of text, or that line into a
    /// picture again): what is drawn in the runs follows (their squiggles).
    on_rows: RefCell<OnRows>,
    /// Runs after the rows changed with the text the same, as `on_rows`, and after a picture's thumbnail arrived: the
    /// pictures drawn over the column follow (`NoteCtl`'s reading).
    on_pictures: RefCell<OnRows>,
    /// The clock typing is timed by (a test sets one that stands still).
    now: Cell<Option<Instant>>,
    /// Opens a picture in its default app: `platform::preview` (Open in Preview, and opening full size while no viewer
    /// is set). Tests record instead: no test ever opens a file.
    preview: RefCell<Preview>,
    /// Opens a picture full size: the viewer, once the app set it (`set_viewer`).
    viewer: RefCell<Option<View>>,
    /// The picture whose menu is open, by id: a choice acts on it wherever its row is by then, and on nothing once it
    /// is gone.
    menu: Cell<Option<u64>>,
    /// Where the column last put the keyboard (a run and a caret), until the run reports it there (`caret_moved`): a
    /// focus request lands on the next event-loop turn, and what reads the keyboard meanwhile (the `#` popup after an
    /// undo) reads it here.
    ahead: Cell<Option<(usize, usize)>>,
    /// The picture the keyboard selected, by id: the column's key scope has the keyboard, and the run that had it keeps
    /// its place (`keyboard`) for when it goes back there.
    selected: Cell<Option<u64>>,
    /// The caret's x in its text when ↑ or ↓ left a run: a run they enter takes the keyboard under it.
    goal: Cell<Option<f32>>,
    /// Where the keyboard was before ↑ opened a line before a leading picture: where it goes back to when that line
    /// goes.
    head_from: Cell<Option<(usize, usize)>>,
    /// The picture being dragged to move it, if any.
    drag: RefCell<Option<Drag>>,
    /// Files hovering over the window, while their drop line shows (`hover_files`).
    hover: RefCell<Option<Hover>>,
    /// Bumped by every change to the column on show (its pieces, or a run's text) and by every opening and leaving:
    /// `generation`.
    edits: Cell<u64>,
    /// How many times an opening read Obsidian's attachment folder.
    #[cfg(test)]
    pub(crate) attachment_reads: Cell<usize>,
}

impl ColumnCtl {
    pub fn new(st: Arc<AppState>) -> Rc<Self> {
        Rc::new(ColumnCtl {
            st,
            shown: RefCell::default(),
            rows: RefCell::new(Rc::new(VecModel::default())),
            gen: Arc::new(AtomicU64::new(0)),
            next_id: Cell::new(0),
            hop: RefCell::new(Arc::new(|_| log::debug!("a thumbnail arrived with nowhere to go"))),
            column_max: Cell::new(COLUMN_MAX),
            history: RefCell::default(),
            failed: RefCell::default(),
            seen: RefCell::default(),
            placeholders: RefCell::default(),
            on_change: RefCell::new(Rc::new(|_| {})),
            on_rows: RefCell::new(Rc::new(|| {})),
            on_pictures: RefCell::new(Rc::new(|| {})),
            now: Cell::new(None),
            preview: RefCell::new(default_preview()),
            viewer: RefCell::new(None),
            menu: Cell::new(None),
            ahead: Cell::new(None),
            selected: Cell::new(None),
            goal: Cell::new(None),
            head_from: Cell::new(None),
            drag: RefCell::new(None),
            hover: RefCell::new(None),
            edits: Cell::new(0),
            #[cfg(test)]
            attachment_reads: Cell::new(0),
        })
    }

    /// Where "the text changed by an undo, a redo or a change to the pieces" goes (the note view's edit path).
    pub fn set_on_change(&self, f: impl Fn(&str) + 'static) {
        *self.on_change.borrow_mut() = Rc::new(f);
    }

    /// Where "the rows changed with the text the same" goes (the squiggles follow).
    pub fn set_on_rows(&self, f: impl Fn() + 'static) {
        *self.on_rows.borrow_mut() = Rc::new(f);
    }

    /// Where "a picture's row changed with the text the same" goes (its thumbnail arrived, or the rows moved): the
    /// reading view over the column follows.
    pub fn set_on_pictures(&self, f: impl Fn() + 'static) {
        *self.on_pictures.borrow_mut() = Rc::new(f);
    }

    fn rows_moved(&self) {
        let f = self.on_rows.borrow().clone();
        f();
        self.pictures_changed();
    }

    /// A picture's row changed with the text the same (`set_on_pictures`).
    fn pictures_changed(&self) {
        let f = self.on_pictures.borrow().clone();
        f();
    }

    /// Where a picture opens in its default app from now on: Open in Preview, and opening full size while no viewer is
    /// set (tests: a recorder).
    pub fn set_preview(&self, f: impl Fn(&Path) + 'static) {
        *self.preview.borrow_mut() = Rc::new(f);
    }

    /// Where a picture opens full size from now on (a click, Space or Enter, the menu's Open Full Size): `f` takes the
    /// note's pictures in body order and the index of the one chosen (tests: a recorder).
    pub fn set_viewer(&self, f: impl Fn(Vec<ViewPicture>, usize) + 'static) {
        *self.viewer.borrow_mut() = Some(Rc::new(f));
    }

    /// Typing is timed by `t` from now on, which stands still until set again.
    #[cfg(test)]
    pub(crate) fn set_now(&self, t: Instant) {
        self.now.set(Some(t));
    }

    fn now(&self) -> Instant {
        self.now.get().unwrap_or_else(Instant::now)
    }

    /// A new opening, or none: the undo, the failed pictures, the rows seen and the placeholders are this opening's.
    fn forget(&self) {
        self.ahead.set(None);
        self.selected.set(None);
        self.goal.set(None);
        self.head_from.set(None);
        *self.drag.borrow_mut() = None;
        *self.hover.borrow_mut() = None;
        *self.history.borrow_mut() = History::default();
        self.failed.borrow_mut().clear();
        self.seen.borrow_mut().clear();
        self.placeholders.borrow_mut().clear();
    }

    /// The note view's height limit with pictures (`max_list_h`): the cap of a picture shown from now on follows it.
    pub fn set_column_max(&self, px: f32) {
        self.column_max.set(px);
    }

    /// Where thumbnail deliveries go from the worker thread (the app: the event loop; tests: a channel).
    pub fn set_hop(&self, f: impl Fn(Delivery) + Send + Sync + 'static) {
        *self.hop.borrow_mut() = Arc::new(f);
    }

    /// Shows `body`, the note at `note_rel`, as a column, when it has a picture: a line that is one image embed whose
    /// file resolves and whose header reads. The caret goes to the end, as when the single editor takes a text. False
    /// (nothing changed) for a body without pictures, or one that mixes line endings: the single editor keeps those.
    pub fn enter(&self, ui: &dyn ColumnUi, body: &str, note_rel: &Path) -> bool {
        let Some((column, sizes)) = self.split(body, note_rel).filter(|(c, _)| c.has_pictures()) else { return false };
        self.open_column(ui, column, &sizes, note_rel);
        true
    }

    /// `enter` for any body: always shows a column. A body without pictures is one run; one that mixes line endings is
    /// one run as written (`Column::whole`), its picture lines text, and typing in it folds its line breaks to `\n`.
    pub fn enter_whole(&self, ui: &dyn ColumnUi, body: &str, note_rel: &Path) {
        let (column, sizes) = self.split(body, note_rel).unwrap_or_else(|| (Column::whole(body), HashMap::new()));
        self.open_column(ui, column, &sizes, note_rel);
    }

    /// `body`, the note at `note_rel`, split into a column (`Column::split`), with its pictures' image sizes.
    fn split(&self, body: &str, note_rel: &Path) -> Option<(Column, Sizes)> {
        let attachments = OnceCell::new();
        let sizes = RefCell::new(HashMap::new());
        let classify = |line: &str| {
            let (pic, path, size) = self.picture_of(note_rel, &attachments, line)?;
            sizes.borrow_mut().insert(path.clone(), size);
            Some((pic, path))
        };
        let column = Column::split(body, &classify)?;
        Some((column, sizes.into_inner()))
    }

    /// Shows `column`, the note at `note_rel`, a new opening: the keyboard at the end of its last run, and its pictures'
    /// thumbnails asked for (`sizes`: their images' sizes).
    fn open_column(&self, ui: &dyn ColumnUi, column: Column, sizes: &Sizes, note_rel: &Path) {
        self.forget(); // ⌘Z never crosses a text the user didn't type
        self.gen.fetch_add(1, Ordering::SeqCst);
        let ids: Vec<u64> = column.pieces.iter().map(|p| self.id_for(p)).collect();
        let tail = matches!(column.pieces.last(), Some(Piece::Picture { .. }));
        let cap = CAP_SHARE * self.column_max.get();
        let mut asks = Vec::new();
        let mut rows: Vec<PieceRow> = column
            .pieces
            .iter()
            .zip(&ids)
            .map(|(p, &id)| match p {
                Piece::Text(t) => text_row(t),
                Piece::Picture { raw, pic, path } => {
                    let size = sizes.get(path).copied().unwrap_or(Some((1, 1)));
                    if size.is_none() {
                        self.placeholders.borrow_mut().insert(id);
                    }
                    let row = picture_row(ui, raw, pic, path, size, cap);
                    asks.push((id, path.clone(), (row.w * ui.scale()).ceil().max(1.0) as u32));
                    row
                }
            })
            .collect();
        if tail {
            rows.push(text_row(""));
        }
        let end = rows.last().map_or(0, |r| r.text.len());
        let last = rows.len() - 1;
        let model = Rc::new(VecModel::from(rows));
        *self.rows.borrow_mut() = model.clone();
        ui.reset_view();
        ui.set_rows(ModelRc::from(model));
        ui.show_column(true);
        ui.mirror(&column.join());
        *self.shown.borrow_mut() = Some(Shown { column, ids, tail, note_rel: note_rel.to_path_buf(), link: None, head: false });
        self.bump_generation();
        self.put_keyboard(ui, last, end);
        let gen = self.gen.load(Ordering::SeqCst);
        for (id, path, px_w) in asks {
            self.request(gen, id, path, px_w);
        }
    }

    /// True while a column shows the note.
    pub fn active(&self) -> bool {
        self.shown.borrow().is_some()
    }

    /// Column mode off: the single editor shows again (its text is the caller's). A no-op when off.
    pub fn leave(&self, ui: &dyn ColumnUi) {
        if self.shown.borrow_mut().take().is_none() {
            return;
        }
        self.forget();
        self.bump_generation();
        self.gen.fetch_add(1, Ordering::SeqCst);
        let empty = Rc::new(VecModel::default());
        *self.rows.borrow_mut() = empty.clone();
        ui.set_rows(ModelRc::from(empty));
        ui.reset_view();
        ui.show_column(false);
    }

    /// A text the user didn't type replaces the column's (`NoteCtl::set_editor_text` while active): it shows as a
    /// column again if it has pictures. Otherwise the column leaves and this returns false: the single editor takes it.
    pub fn set_body(&self, ui: &dyn ColumnUi, body: &str) -> bool {
        let Some(rel) = self.shown.borrow().as_ref().map(|s| s.note_rel.clone()) else { return false };
        if self.enter(ui, body, &rel) {
            return true;
        }
        self.leave(ui);
        false
    }

    /// The column joined back into the body (empty when off).
    pub fn joined(&self) -> String {
        self.shown.borrow().as_ref().map(Shown::body).unwrap_or_default()
    }

    /// The picture the keyboard selected, by row, while it is a picture on show.
    pub fn selected(&self) -> Option<usize> {
        self.selected.get().and_then(|id| self.row_of(id))
    }

    /// The note on show, read formatted (`Reading::with_pictures`): the body the column holds, parsed once, whole, its
    /// pictures the lines the column shows as pictures, and no other. `None` while the column is off, or when the body
    /// has no text to read.
    pub(crate) fn reading(&self) -> Option<Reading> {
        let shown = self.shown.borrow();
        let s = shown.as_ref()?;
        let pictures: HashMap<&str, (&PictureLine, &PathBuf)> = s
            .column
            .pieces
            .iter()
            .filter_map(|p| match p {
                Piece::Picture { raw, pic, path } => Some((raw.as_str(), (pic, path))),
                Piece::Text(_) => None,
            })
            .collect();
        Reading::with_pictures(&s.body(), &|line| pictures.get(line).map(|&(pic, path)| (pic.clone(), path.clone())))
    }

    /// Each picture on show, in order, as the reading view draws it (Browse's picture line, `BLine` kind 6): its label,
    /// and its row's image at its row's size (a placeholder until its thumbnail arrives).
    pub fn picture_lines(&self) -> Vec<BLine> {
        let rows = self.rows.borrow().clone();
        rows.iter()
            .filter(|r| r.kind == 1)
            .map(|r| BLine { kind: 6, text: r.label, image: r.image, loaded: r.loaded, w: r.w, h: r.h, ..Default::default() })
            .collect()
    }

    /// The run that has, or last had, the keyboard.
    pub fn focused(&self, ui: &dyn ColumnUi) -> Option<usize> {
        let shown = self.shown.borrow();
        let s = shown.as_ref()?;
        ui.focused_run().filter(|&i| s.is_run(i))
    }
}

#[cfg(test)]
mod tests;
