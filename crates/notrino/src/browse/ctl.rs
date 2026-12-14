//! The browse window's controller, and the only module that touches `BrowseWindow`. It keeps the history and the page
//! model, asks the loader (`notrino-browse`) for pages and the sidebar and swaps in what comes back, and turns keys and
//! buttons into actions (`nav::on_key`) or into inputs for the Shell (hide, quit, the capture panel). It never reads the
//! notes folder or the index: every page and sidebar comes from the loader, every thumbnail from the shared cache.
//!
//! Here: the window's state, its requests and what their replies do, history, keys and the jump box (⌘K). The page's
//! rows and what they do (the find bar, the density, a preview's banner and a Project page's ⋯ menu among them) are in
//! `page.rs`; scrolling (anchors by row, pictures near the view, older notes near the end) in `scroll.rs`; the sidebar,
//! the heat map and the six-month strip in `side.rs`; editing a block where it sits (the note column, autosaved) in
//! `editing.rs`, the `#` popup and the link picker at its caret in `pick.rs`, writing a note from a page ("Write a
//! note here", "Write about this page"), pinning notes to it and a note's actions (its menu, its tags added and taken
//! off from its pills and the tag field) in `add.rs`, renaming a tag in every note in `rename.rs`, adding a tag to or
//! removing one from every note a page lists in `bulk.rs`, moving a note to the Trash with its Undo in `trash.rs`, the
//! Conflicts page's buttons in `conflicts.rs`, and Recently Deleted's in `deleted.rs`.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::NaiveDate;
use notrino_core::index::{PageCursor, Seek};
use notrino_core::RowPictures;
use slint::{ComponentHandle, ModelRc, VecModel};

use super::edit::{EditSession, Phase};
use super::loader::{Loader, Reply, Request, SLOW_MS};
use super::model::{Density, Move, PageModel, CHUNK, KEY_LINKED};
use super::nav::{self, Action, Anchor, Key, KeyCtx, NavHistory, Page};
use crate::appstate::AppState;
use crate::attach::{CopyJob, Copier, WaysIn};
use crate::error::{AppError, Cause, Notice, Op};
use crate::linkpick::{self, Pick, PickRow};
use crate::note_actions::RenameProgress;
use crate::panel::column_ctl::ColumnCtl;
use crate::service::{NoteSummaryDto, SearchHitDto};
use crate::shell::Input;
use crate::theme::tokens::Tokens;
use crate::trash_wait::TrashNews;
use crate::viewer::ViewPicture;
use crate::window::Chrome;
use crate::{BHeat, BRow, BrowseWindow, TagItem};

mod add;
mod bulk;
mod conflicts;
mod deleted;
mod editing;
mod page;
mod pick;
mod rename;
mod scroll;
mod side;
mod trash;
use page::Built;
use pick::PickState;
use side::Side;
use trash::{ButtonLine, PendingTrash};

/// A thumbnail delivery: runs on the main thread.
pub type Delivery = Box<dyn FnOnce(&BrowseCtl) + Send>;
/// Takes a delivery from a worker to the main thread: the event loop in the app, a channel in tests.
pub type Hop = Arc<dyn Fn(Delivery) + Send + Sync>;
/// Shows a file in the file manager (`platform::show_in_file_manager`).
type Reveal = Rc<dyn Fn(&Path)>;
/// Opens the viewer on a note's pictures, in body order, at the one chosen (its index among them).
type View = Rc<dyn Fn(Vec<ViewPicture>, usize)>;

/// How often a shown window looks at its page request and the index's rebuild (`tick`).
const TICK_MS: u64 = 250;

pub const PICTURE_CAP: f32 = 240.0; // px: the tallest a picture shows on a page (the panel's is 75% of its note view)
/// The most a dense row's thumbnail takes (Rows density, the Thumbnail style): 22 px tall, so a dense row is 32 px
/// (5 px above and below it) where it is 28 px without; and twice as wide.
pub const ROW_THUMB_H: f32 = 22.0;
pub const ROW_THUMB_W: f32 = 44.0;
/// The least a dense row's thumbnail keeps on its short side (a picture smaller than that keeps its own size): a
/// picture of an extreme shape is cropped to fill its box rather than drawn as a sliver.
pub const ROW_THUMB_MIN: f32 = 14.0;
/// The most the decoded thumbnails held at once may take (4 bytes a pixel); those near the view are kept past it.
pub const PICTURE_BYTES: usize = 96 * 1024 * 1024;

/// An appended block's editor: its column is the block's height, at least this and at most this share of the view.
pub const EDIT_MIN_H: f32 = 160.0;
pub const EDIT_MAX_SHARE: f32 = 0.6;
/// While a block is edited, the page keeps the caret's line this far inside the view's edges.
pub const CARET_MARGIN: f32 = 24.0;
/// The caret's line, as the column follows it (`NoteColumn`'s `follow`).
pub(crate) const CARET_LINE: f32 = 21.0;

crate::column_window!(BrowseWindow);

/// What a page reply does once it arrives.
#[derive(Clone, Debug, PartialEq)]
enum Load {
    /// A page of the history, put back at the entry's anchor (none: its top).
    Open(Anchor),
    /// The page on show again (its notes changed): the same place.
    Refresh,
    /// A date jump: the chunk replaced, its first row at the top.
    Jump,
    /// The next chunk of older notes, appended.
    Older,
    /// The chunk of newer notes, prepended.
    Newer,
}

/// Which thumbnail of a picture: a block's, sized for the page, or a dense row's, `ROW_THUMB_H` tall. Each is its own:
/// a row's small one never stands in for a block's, nor is a block's large one held for a row.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Fit {
    Page,
    Row,
}

/// A thumbnail in the window's map: its picture's path, and which of its thumbnails.
pub(crate) type ThumbKey = (PathBuf, Fit);

/// A picture's thumbnail: asked for, shown (with a serial, so a row knows it changed, and the bytes its pixels take),
/// or not readable.
enum Thumb {
    Asked,
    Shown { image: slint::Image, serial: u64, bytes: usize },
    Failed,
}

/// The jump box's list: its rows (pages, then notes), and the one picked (P32: none until ↓).
#[derive(Default)]
struct JumpList {
    rows: Vec<PickRow>,
    picked: Option<usize>,
}

/// The page as the window shows it.
struct Stream {
    /// The page request in flight: what its reply does, and the seek it asked for.
    load: Option<(Load, Seek)>,
    /// Where the chunk on show starts: what a refresh asks for again.
    seek: Seek,
    /// The oldest note a chunk of older notes failed to load from: not asked for from it again until the next page
    /// arrives or the user scrolls (the rows report their places all the time; a page on its way is never asked twice).
    older_from: Option<PageCursor>,
    /// The window's rows, and each one's place in the stream (y, height) as it reported it (`set_geometry`).
    built: Vec<Built>,
    geo: Vec<Option<(f32, f32)>>,
    /// Where the page goes back to once that row is laid out (`restore`); it follows the row until the user scrolls.
    pending: Option<Anchor>,
    /// The pending anchor's row reported since it was set.
    placed: bool,
    /// The note `open_note` asked for: selected, its top at the top, once its page arrives.
    want: Option<String>,
    /// The selected block's "Linked from" notes, by its key.
    linked: Option<(String, Vec<NoteSummaryDto>)>,
    /// The ambiguous chip whose candidates show: its row's key, and which chip.
    candidates: Option<(String, usize)>,
    /// The pictures' thumbnails, by path and fit.
    thumbs: HashMap<ThumbKey, Thumb>,
    serial: u64,
    /// The colors a block's inline tags wear: the theme's text color for each tag hue (`tag_colors`), as `#rrggbb`; all
    /// empty until `apply_theme` first runs.
    tag_ink: [String; 8],
}

impl Default for Stream {
    fn default() -> Self {
        Stream {
            load: None,
            seek: Seek::Newest,
            older_from: None,
            built: Vec::new(),
            geo: Vec::new(),
            pending: None,
            placed: false,
            want: None,
            linked: None,
            candidates: None,
            thumbs: HashMap::new(),
            serial: 0,
            tag_ink: Default::default(),
        }
    }
}

impl Stream {
    /// Starts the stream again (a fresh show, a close): all of it goes but the tag colors, which are the theme's.
    fn clear(&mut self) {
        let tag_ink = std::mem::take(&mut self.tag_ink);
        *self = Stream { tag_ink, ..Stream::default() };
    }
}

pub struct BrowseCtl {
    me: Weak<BrowseCtl>,
    st: Arc<AppState>,
    win: slint::Weak<BrowseWindow>,
    loader: Loader,
    history: RefCell<NavHistory>,
    model: RefCell<PageModel>,
    /// The page `model` holds; `None` until one arrives after a fresh show.
    shown: RefCell<Option<Page>>,
    /// The newest page request: a reply to an older one is dropped.
    page_gen: Cell<u64>,
    /// The newest note (`open_note`), backlinks and jump box requests: a reply to an older one is dropped.
    note_gen: Cell<u64>,
    back_gen: Cell<u64>,
    jump_gen: Cell<u64>,
    jump: RefCell<JumpList>,
    /// The find bar is open.
    find_open: Cell<bool>,
    /// When the newest page request went out (`now_ms`), while it is unanswered.
    waiting: Cell<Option<u64>>,
    /// The stalled line is up.
    stalled: Cell<bool>,
    /// The line up is kept (`set_kept_status`), and whose it is: a project write's (`Op::SaveProject`), a pin's
    /// (`Op::PinNote`), a tag's (`Op::TagNote`) or the editor's (`Op::SaveNote`). Only the user's next request, a retry
    /// or that write's own outcome takes it down. A page refreshed in the background leaves it, and no stalled line
    /// covers it.
    kept: Cell<Option<Op>>,
    /// The last tick saw the index being rebuilt, or a page arrived that was loaded during a rebuild.
    rebuilding: Cell<bool>,
    /// The day the window takes for today, as the last tick (or the fresh show) saw it.
    day: Cell<Option<NaiveDate>>,
    /// The page a link asked for while the window was hidden: the next fresh show goes to it (`open_link`).
    next: RefCell<Option<Page>>,
    /// The note a link from outside asked for while the window was hidden: the next fresh show opens it
    /// (`open_at_link`).
    next_note: RefCell<Option<PathBuf>>,
    /// The note a link from outside asked for, and that link (its target as the markup has it): once the note is found
    /// and selected, the link's chip lists the notes it matches (`open_at_link`, `list_wanted`).
    link_want: RefCell<Option<(PathBuf, String)>>,
    /// The note whose row the Conflicts page selects and brings to the top once it lists it (`open_conflicts`): kept
    /// until then, or until another page shows.
    conflict_want: RefCell<Option<PathBuf>>,
    /// Shown: from `opened` to `closed`.
    open: Cell<bool>,
    /// The colors the window wears (`apply_theme`).
    worn: Cell<Option<Tokens>>,
    side: RefCell<Side>,
    stream: RefCell<Stream>,
    /// The window's rows (`rows`), and the six-month strip's cells (`strip-cells`).
    rows: Rc<VecModel<BRow>>,
    strip_cells: Rc<VecModel<BHeat>>,
    /// Page openings (`open_page`, back, forward, `closed`; not a refresh): a thumbnail asked for an earlier one is
    /// never decoded, or is dropped.
    openings: Arc<AtomicU64>,
    /// The bytes of decoded thumbnails held at most, near ones aside (`PICTURE_BYTES`; tests set less).
    picture_bytes: Cell<usize>,
    /// How a dense row shows its note's pictures (Settings › Appearance › Pictures in rows).
    row_pictures: Cell<RowPictures>,
    hop: RefCell<Hop>,
    /// Where the window's inputs for the Shell go: `app::dispatch` in the app, a log in tests.
    input: RefCell<Rc<dyn Fn(Input)>>,
    /// Opens the Screen Recording setting (Projects' note): `platform::open_screen_recording_settings` in the app, a
    /// count in tests.
    permission_hook: RefCell<Rc<dyn Fn()>>,
    /// Shows a Project page's rule file ("Reveal rule file"): `platform::show_in_file_manager` in the app, a log in
    /// tests.
    reveal_hook: RefCell<Reveal>,
    /// Opens a web address a block's text links to: `platform::open_url` in the app, a log in tests.
    url_hook: RefCell<Rc<dyn Fn(&str)>>,
    /// A preview's banner checkbox is on: the candidate's tag arm is in the preview (P27). Sent with every request, and
    /// off whenever the history's current page changes (`show_current`).
    banner_tag_on: Cell<bool>,
    /// The note column a block is edited in (the panel's `ColumnCtl`, over the block's row: `BlockEditor`).
    column: Rc<ColumnCtl>,
    /// Opens a picture full size (a block's picture clicked, Space on a row): the viewer, once the app set it
    /// (`set_viewer`). With none, the loader opens its file (`Request::Preview`).
    viewer: RefCell<Option<View>>,
    /// The block being edited: what is on disk and where its saving stands. Its text and undo are the column's.
    session: RefCell<Option<EditSession>>,
    /// Runs the copies of the pictures attached to the block being edited, and the creation of a note with pictures,
    /// on the copy thread, and what each gives back here (`attach_pictures`): `attach::on_copy_thread` in the app, once
    /// it set it (`set_copier`).
    copier: RefCell<Copier<BrowseCtl>>,
    /// The edit's note is being created with pictures on the copy thread (`create_off_main`): however long it takes, it
    /// is no stall.
    creating: Cell<bool>,
    /// The copies of the edit's pictures still out on the copy thread (`attach_pictures`, and those a creation queued for
    /// the pictures that waited for it).
    copies_out: Cell<usize>,
    /// What asked to finish the edit while that creation or those copies ran, or while the column's save was out, done
    /// once they land (`attach_settled`, `edit_landed`). Typing drops one that waits for a save.
    after_create: Cell<Option<editing::AfterCreate>>,
    /// Where a notice goes while the window is hidden (pictures copied after their edit ended): the menu-bar icon in the
    /// app (`Ctl::notify_hidden`), a log until it is set.
    hidden_notice: RefCell<Rc<dyn Fn(Notice)>>,
    /// Where the news of this window's delete goes (`TrashNews`: begun, ended): the panel's `Ctl::other_trash` in the
    /// app, nowhere until it is set.
    trash_news: RefCell<Rc<dyn Fn(TrashNews)>>,
    /// What runs once a write of this window's landed having changed notes (`set_notes_written`): the panel's
    /// `Ctl::notes_changed` in the app, nothing until it is set.
    notes_written_hook: RefCell<Rc<dyn Fn()>>,
    /// Where pictures come in from for "Attach Picture…" and a paste: the system's dialog and pasteboard in the app.
    ways_in: RefCell<WaysIn>,
    /// Edits opened: a save applies only to the one it was for.
    edits: Cell<u64>,
    /// The block saves that finished and haven't landed yet (`run_job`), filled on the worker's thread: the hop lands
    /// them (`land_came_back`), and so does Quit once the worker is drained, with no event loop to run the hop.
    came_back: Arc<Mutex<Vec<editing::CameBack>>>,
    /// What the user asked while the block's save was out, done again once it lands with the text on disk
    /// (`commit_then`): one at a time, the newest (a newer Esc or ⌘↩ drops it, and it drops an older Esc). Typing, a
    /// save that fails or meets a conflict, and leaving drop it.
    replay: RefCell<Option<editing::Replay>>,
    /// A commit found the block's save out (`commit_quietly`, or one that waits for it): as it lands, the column's text
    /// is saved again when it differs from what landed.
    save_again: Cell<bool>,
    /// The draft an edit's text was kept as while it couldn't be saved: a later save takes it back.
    draft: RefCell<Option<editing::EditDraft>>,
    /// Bumped as the window closes: a row asked for before (`Request::Row`) is dropped.
    row_gen: Cell<u64>,
    /// The status line up is the editor's (a save's, a note that won't open): the next keystroke takes it down.
    editor_line: Cell<bool>,
    /// The status line's own text, and whether it is red (`set_status`): what the window shows unless a line with a
    /// button is up over it (`button_line`).
    line_text: RefCell<String>,
    line_red: Cell<bool>,
    /// When the notice on the status line goes (`Notice::lasts`), as `tick` sees the time; `u64::MAX` while a line with
    /// a button is up over it: its time starts once it shows (`end_button`), for `status_lasts`.
    status_until: Cell<Option<u64>>,
    status_lasts: Cell<Option<u64>>,
    /// The note still in the cloud Enter last asked the fetch worker for (`editing::download`), until it's done with
    /// it.
    fetching: RefCell<Option<PathBuf>>,
    /// The row of the note in Recently Deleted, still in the cloud, the fetch worker was last asked for while it is
    /// selected (`editing::want_deleted`): not asked for again until the selection leaves it or another page opens.
    deleted_want: RefCell<Option<String>>,
    /// Where entering put the keyboard (a run and a caret), until it first moves: the page doesn't scroll to it.
    entry: Cell<Option<(usize, usize)>>,
    /// The `#` popup or the link picker in the block being edited, and its rows (`pick-items`).
    pick: RefCell<PickState>,
    pick_items: Rc<VecModel<TagItem>>,
    /// The context menu last opened (a note's, a tag pill's, a sidebar tag row's), and the tag field while it is open.
    menu: RefCell<add::Menu>,
    field: RefCell<Option<add::TagField>>,
    /// The newest rename count asked of the loader (`count_rename`): a reply to an older one is dropped.
    rename_gen: Cell<u64>,
    /// The notes the rename running on the copy thread has done, out of how many, until it lands (`rename_tick`).
    renaming: RefCell<Option<Arc<RenameProgress>>>,
    /// The newest bulk count asked of the loader (`open_bulk`): a reply to an older one is dropped.
    bulk_gen: Cell<u64>,
    /// The bulk change running on the copy thread, until it lands (`bulk_tick`; the ⋯ menu's bulk items are off).
    bulk: RefCell<Option<bulk::Running>>,
    /// The Undo of the bulk change that landed last (or of the notes a failed Undo of it didn't undo), while its line
    /// is up (`undo_bulk`, `drop_bulk_undo`).
    bulk_undo: RefCell<Option<bulk::PendingUndo>>,
    /// The Recently Deleted rows taken by a Restore, by key, each with the entry folder it's from: its restore runs, or
    /// is done and the page still lists it (`restores_listed` lets it go). Restore on one does nothing: a double click
    /// restores once. Empty leaves their entries as they are.
    restoring: RefCell<HashMap<String, PathBuf>>,
    /// The column's text a Resolve… hold out was sent with, until it lands (`resolve_held`, `held`): Resolve… meanwhile
    /// does nothing.
    holding: RefCell<Option<String>>,
    /// Empty runs on the copy thread, from its prompt's yes until it lands (`emptied`): Restore, Delete Now and Empty
    /// do nothing meanwhile.
    emptying: Cell<bool>,
    /// The delete waiting for its Undo (`trash_note`), at most one.
    trash: RefCell<Option<PendingTrash>>,
    /// The line with a button (a delete's Undo, a bulk change's, a conflict's or a restore's Show: `set_line`), shown
    /// over the status line's own while it is up: another write's line goes under it, and shows once it ends
    /// (`end_button`).
    button_line: RefCell<Option<ButtonLine>>,
    /// Ticks while the window shows.
    timer: slint::Timer,
    epoch: Instant,
    /// The time a test fixed (`set_clock`); `None`: ms since `epoch`.
    clock: Cell<Option<u64>>,
    /// The day a test fixed (`set_today`); `None`: the local clock's.
    fixed_day: Cell<Option<NaiveDate>>,
    /// The thumbnails asked for, in order, each with the width asked for in physical px (tests).
    #[cfg(test)]
    asked: RefCell<Vec<(PathBuf, u32)>>,
}

impl BrowseCtl {
    pub fn new(st: Arc<AppState>, win: &BrowseWindow, loader: Loader) -> Rc<Self> {
        let rows = Rc::new(VecModel::default());
        win.set_rows(ModelRc::from(rows.clone()));
        let strip_cells = Rc::new(VecModel::default());
        win.set_strip_cells(ModelRc::from(strip_cells.clone()));
        let pick_items = Rc::new(VecModel::default());
        win.set_pick_items(ModelRc::from(pick_items.clone()));
        let row_pictures = st.settings.get().row_pictures;
        win.set_row_thumbs(row_pictures == RowPictures::Thumbnail);
        let column = ColumnCtl::new(st.clone());
        column.set_column_max(editing::COLUMN_MAX);
        Rc::new_cyclic(|me| BrowseCtl {
            me: me.clone(),
            st,
            win: win.as_weak(),
            loader,
            history: RefCell::new(NavHistory::new()),
            model: RefCell::new(PageModel::new(Density::Blocks)),
            shown: RefCell::new(None),
            page_gen: Cell::new(0),
            note_gen: Cell::new(0),
            back_gen: Cell::new(0),
            jump_gen: Cell::new(0),
            jump: RefCell::new(JumpList::default()),
            find_open: Cell::new(false),
            waiting: Cell::new(None),
            stalled: Cell::new(false),
            kept: Cell::new(None),
            rebuilding: Cell::new(false),
            day: Cell::new(None),
            next: RefCell::new(None),
            next_note: RefCell::new(None),
            link_want: RefCell::new(None),
            conflict_want: RefCell::new(None),
            open: Cell::new(false),
            worn: Cell::new(None),
            side: RefCell::new(Side::default()),
            stream: RefCell::new(Stream::default()),
            rows,
            strip_cells,
            openings: Arc::new(AtomicU64::new(0)),
            picture_bytes: Cell::new(PICTURE_BYTES),
            row_pictures: Cell::new(row_pictures),
            hop: RefCell::new(Arc::new(|_| log::debug!("a browse delivery arrived with nowhere to go"))),
            input: RefCell::new(Rc::new(crate::app::dispatch)),
            permission_hook: RefCell::new(Rc::new(crate::platform::open_screen_recording_settings)),
            reveal_hook: RefCell::new(Rc::new(crate::platform::show_in_file_manager)),
            url_hook: RefCell::new(Rc::new(crate::platform::open_url)),
            banner_tag_on: Cell::new(false),
            column: editing::with_preview(column, me.clone()),
            viewer: RefCell::new(None),
            session: RefCell::new(None),
            copier: RefCell::new(Rc::new(|_| log::debug!("a picture copy with nowhere to run"))),
            creating: Cell::new(false),
            copies_out: Cell::new(0),
            after_create: Cell::new(None),
            hidden_notice: RefCell::new(Rc::new(|n: Notice| log::info!("while the browse window is hidden: {}", n.text()))),
            trash_news: RefCell::new(Rc::new(|_| {})),
            notes_written_hook: RefCell::new(Rc::new(|| {})),
            ways_in: RefCell::default(),
            edits: Cell::new(0),
            came_back: Arc::default(),
            replay: RefCell::new(None),
            save_again: Cell::new(false),
            draft: RefCell::new(None),
            row_gen: Cell::new(0),
            editor_line: Cell::new(false),
            line_text: RefCell::new(String::new()),
            line_red: Cell::new(false),
            status_until: Cell::new(None),
            status_lasts: Cell::new(None),
            fetching: RefCell::new(None),
            deleted_want: RefCell::new(None),
            entry: Cell::new(None),
            pick: RefCell::new(PickState::default()),
            pick_items,
            menu: RefCell::default(),
            field: RefCell::new(None),
            rename_gen: Cell::new(0),
            renaming: RefCell::new(None),
            bulk_gen: Cell::new(0),
            bulk: RefCell::new(None),
            bulk_undo: RefCell::new(None),
            restoring: RefCell::default(),
            holding: RefCell::new(None),
            emptying: Cell::new(false),
            trash: RefCell::new(None),
            button_line: RefCell::new(None),
            timer: slint::Timer::default(),
            epoch: Instant::now(),
            clock: Cell::new(None),
            fixed_day: Cell::new(None),
            #[cfg(test)]
            asked: RefCell::new(Vec::new()),
        })
    }

    /// The window's buttons, keys, rows and close button.
    pub fn connect(self: &Rc<Self>) {
        let Some(w) = self.win.upgrade() else { return };
        let me = Rc::downgrade(self);
        w.on_back(move || with(&me, BrowseCtl::back));
        let me = Rc::downgrade(self);
        w.on_forward(move || with(&me, BrowseCtl::forward));
        let me = Rc::downgrade(self);
        w.on_new_note(move || with(&me, |b| b.send(Input::TrayNewNote)));
        let me = Rc::downgrade(self);
        w.on_key(move |code, cmd, shift| me.upgrade().is_some_and(|b| b.key(code, cmd, shift)));
        let me = Rc::downgrade(self);
        w.on_side_clicked(move |i| with(&me, |b| b.side_clicked(i)));
        let me = Rc::downgrade(self);
        w.on_side_menu(move |i, x, y| with(&me, |b| b.side_menu(index(i), x, y)));
        let me = Rc::downgrade(self);
        w.on_month_step(move |d| with(&me, |b| b.month_step(d)));
        let me = Rc::downgrade(self);
        w.on_day_clicked(move |i| with(&me, |b| b.day_clicked(i)));
        let me = Rc::downgrade(self);
        w.on_day_hovered(move |i| with(&me, |b| b.day_hovered(i)));
        let me = Rc::downgrade(self);
        w.on_month_title_clicked(move || with(&me, BrowseCtl::month_title_clicked));
        let me = Rc::downgrade(self);
        w.on_rail_toggled(move || with(&me, |b| b.set_rail(!b.win.upgrade().is_some_and(|w| w.get_rail()))));
        let me = Rc::downgrade(self);
        w.on_rail_clicked(move |code| with(&me, |b| b.rail_clicked(code)));
        let me = Rc::downgrade(self);
        w.on_strip_clicked(move |i| with(&me, |b| b.strip_clicked(i)));
        let me = Rc::downgrade(self);
        w.on_jump_edited(move |q| with(&me, |b| b.jump_edited(&q)));
        let me = Rc::downgrade(self);
        w.on_jump_accept(move |i| with(&me, |b| b.jump_accept(index(i))));
        let me = Rc::downgrade(self);
        w.on_status_action_clicked(move || with(&me, BrowseCtl::line_action_clicked));
        self.connect_page(&w);
        self.connect_column(&w);
        self.connect_pick(&w);
        // The title bar's close button hides it, as ⌘W does.
        let me = Rc::downgrade(self);
        w.window().on_close_requested(move || {
            with(&me, |b| b.send(Input::BrowseClosed));
            slint::CloseRequestResponse::KeepWindowShown
        });
    }

    /// The page's rows and what is in them.
    fn connect_page(self: &Rc<Self>, w: &BrowseWindow) {
        let me = Rc::downgrade(self);
        w.on_row_clicked(move |i, n| with(&me, |b| b.row_clicked(i, n)));
        let me = Rc::downgrade(self);
        w.on_row_geometry(move |i, y, h| with(&me, |b| b.set_geometry(index(i), y, h)));
        let me = Rc::downgrade(self);
        w.on_scrolled(move || with(&me, BrowseCtl::scrolled));
        let me = Rc::downgrade(self);
        w.on_column_resized(move || with(&me, |b| b.change(|_| ())));
        let me = Rc::downgrade(self);
        w.on_chip_clicked(move |i, k| with(&me, |b| b.chip_clicked(index(i), index(k))));
        let me = Rc::downgrade(self);
        w.on_link_clicked(move |i, l| with(&me, |b| b.link_clicked(index(i), &l)));
        let me = Rc::downgrade(self);
        w.on_candidate_clicked(move |i, k, m| with(&me, |b| b.candidate_clicked(index(i), index(k), index(m))));
        let me = Rc::downgrade(self);
        w.on_tag_clicked(move |i, k| with(&me, |b| b.tag_clicked(index(i), index(k))));
        let me = Rc::downgrade(self);
        w.on_block_picture_clicked(move |i, j| with(&me, |b| b.picture_clicked(index(i), index(j))));
        let me = Rc::downgrade(self);
        w.on_more_lines_clicked(move |i| with(&me, |b| b.more_lines_clicked(index(i))));
        let me = Rc::downgrade(self);
        w.on_back_chip_clicked(move |i| with(&me, |b| b.back_chip_clicked(index(i))));
        let me = Rc::downgrade(self);
        w.on_linked_from_clicked(move |i, m| with(&me, |b| b.linked_from_clicked(index(i), index(m))));
        let me = Rc::downgrade(self);
        w.on_linked_jump(move || with(&me, |b| b.restore(&Anchor { key: Some(KEY_LINKED.into()), offset: 0.0 })));
        let me = Rc::downgrade(self);
        w.on_find_edited(move |q| with(&me, |b| b.find_edited(&q)));
        let me = Rc::downgrade(self);
        w.on_density_toggled(move || with(&me, BrowseCtl::density_toggled));
        let me = Rc::downgrade(self);
        w.on_banner_make(move || with(&me, BrowseCtl::banner_make));
        let me = Rc::downgrade(self);
        w.on_banner_dismiss(move || with(&me, BrowseCtl::banner_dismiss));
        let me = Rc::downgrade(self);
        w.on_banner_tag_toggled(move || with(&me, BrowseCtl::banner_tag_toggled));
        let me = Rc::downgrade(self);
        w.on_page_menu_pick(move |i, x, y| with(&me, |b| b.page_menu_pick(index(i), x, y)));
        let me = Rc::downgrade(self);
        w.on_add_here(move || with(&me, BrowseCtl::add_here));
        let me = Rc::downgrade(self);
        w.on_pin_toggled(move |i| with(&me, |b| b.toggle_pin(index(i))));
        let me = Rc::downgrade(self);
        w.on_note_menu(move |i, x, y| with(&me, |b| b.note_menu(index(i), x, y)));
        let me = Rc::downgrade(self);
        w.on_pill_menu(move |i, k, x, y| with(&me, |b| b.pill_menu(index(i), index(k), x, y)));
        let me = Rc::downgrade(self);
        w.on_pill_removed(move |i, k| with(&me, |b| b.pill_removed(index(i), index(k))));
        let me = Rc::downgrade(self);
        w.on_add_tag(move |i, x, y| with(&me, |b| b.add_tag(index(i), x, y)));
        let me = Rc::downgrade(self);
        w.on_context_menu_pick(move |i| with(&me, |b| b.context_menu_pick(index(i))));
        let me = Rc::downgrade(self);
        w.on_tag_field_edited(move |t| with(&me, |b| b.tag_field_edited(&t)));
        let me = Rc::downgrade(self);
        w.on_tag_field_accept(move || with(&me, BrowseCtl::tag_field_accept));
        let me = Rc::downgrade(self);
        w.on_tag_field_pick(move |i| with(&me, |b| b.tag_field_pick(index(i))));
        let me = Rc::downgrade(self);
        w.on_tag_field_dismissed(move || with(&me, BrowseCtl::close_tag_field));
        let me = Rc::downgrade(self);
        w.on_conflict_pick(move |key, pick| with(&me, |b| b.conflict_pick(&key, pick)));
        let me = Rc::downgrade(self);
        w.on_conflict_save(move |key| with(&me, |b| b.conflict_save(&key)));
        let me = Rc::downgrade(self);
        w.on_duplicate_action(move |key, action| with(&me, |b| b.duplicate_action(&key, action)));
        let me = Rc::downgrade(self);
        w.on_merged_undo(move |key| with(&me, |b| b.merged_undo(&key)));
        let me = Rc::downgrade(self);
        w.on_deleted_action(move |key, action| with(&me, |b| b.deleted_action(&key, action)));
        let me = Rc::downgrade(self);
        w.on_confirm_answered(move |yes| with(&me, |b| b.empty_answered(yes)));
    }

    /// Where thumbnail deliveries go from the worker thread (the app: the event loop; tests: a channel).
    pub fn set_hop(&self, f: impl Fn(Delivery) + Send + Sync + 'static) {
        *self.hop.borrow_mut() = Arc::new(f);
    }

    /// The hop as it is now, for a worker to hand its delivery to.
    pub fn hop(&self) -> Hop {
        self.hop.borrow().clone()
    }

    /// What runs a copy job on the copy thread and what it gives back here on the main thread (the app:
    /// `attach::on_copy_thread`, through the event loop; tests: held until they run it).
    pub fn set_copier(&self, f: impl Fn(CopyJob<BrowseCtl>) + 'static) {
        *self.copier.borrow_mut() = Rc::new(f);
    }

    /// Where a notice goes while the window is hidden (the app: the menu-bar icon, `Ctl::notify_hidden`).
    pub fn set_hidden_notice(&self, f: impl Fn(Notice) + 'static) {
        *self.hidden_notice.borrow_mut() = Rc::new(f);
    }

    /// Where the news of this window's delete goes (the app: the panel's `Ctl::other_trash`), as it begins and ends.
    pub fn set_trash_news(&self, f: impl Fn(TrashNews) + 'static) {
        *self.trash_news.borrow_mut() = Rc::new(f);
    }

    /// What runs, here on the main thread, once a write of this window's landed having changed notes in the notes
    /// folder, indexed, the window still open or not (`tell_notes_written`): a tag added or taken off, a pin, a block's
    /// save or a note made, a conflict settled, a project's rule, a rename, a bulk change or its Undo (one stopped
    /// partway too), a Restore. The app: the panel's `Ctl::notes_changed`, so its Recent and search show them (the
    /// watcher drops the app's own writes). A delete tells the panel through its own news (`set_trash_news`).
    pub fn set_notes_written(&self, f: impl Fn() + 'static) {
        *self.notes_written_hook.borrow_mut() = Rc::new(f);
    }

    /// A write of this window's landed having changed notes: the app hears of it (`set_notes_written`), once per
    /// landing. The hook runs with no borrow held.
    pub(super) fn tell_notes_written(&self) {
        let hook = self.notes_written_hook.borrow().clone();
        hook();
    }

    /// A fresh show: a new history on Today (and one step on, the page a link asked for: `open_link`), in the state
    /// file's density and sidebar (or rail), the heat map on this month, and the page asked for. The notes kept off
    /// every page stay off (`PageModel::fresh`): a delete outlives the window.
    pub fn opened(&self) {
        self.open.set(true);
        self.rebuilding.set(false);
        self.day.set(Some(self.today()));
        let saved = self.st.state_path.as_deref().map(crate::statefile::load).and_then(|s| s.browse).unwrap_or_default();
        let fresh = self.model.borrow().fresh(if saved.rows { Density::Rows } else { Density::Blocks });
        *self.model.borrow_mut() = fresh;
        if let Some(w) = self.win.upgrade() {
            w.set_rows_density(saved.rows);
        }
        *self.shown.borrow_mut() = None;
        *self.history.borrow_mut() = NavHistory::new();
        if let Some(page) = self.next.take() {
            self.history.borrow_mut().go(page, Anchor::default());
        }
        self.stream.borrow_mut().clear();
        self.put_rows();
        self.set_view(0.0);
        self.side_opened(saved.rail);
        let me = self.me.clone();
        self.timer.start(slint::TimerMode::Repeated, Duration::from_millis(TICK_MS), move || {
            with(&me, |b| b.tick(b.now_ms()));
        });
        self.show_current();
        if let Some(note) = self.next_note.take() {
            self.open_note(&note);
        }
    }

    /// The window hid: a delete waiting for its Undo commits, and the block being edited is finished, its text kept as
    /// a draft when it can't be saved (`flush_for_exit`: no path closes the window with text only in the column, nor
    /// leaves a delete for a window that's gone); a bulk change's Undo goes, a reply or a thumbnail still on its way is
    /// dropped, the context menu, the tag field and the Empty prompt close, the rows and the thumbnails they held go,
    /// and nothing ticks.
    pub fn closed(&self) {
        self.flush_for_exit();
        self.open.set(false);
        self.timer.stop();
        for gen in [
            &self.page_gen, &self.note_gen, &self.back_gen, &self.jump_gen, &self.row_gen, &self.rename_gen, &self.bulk_gen,
        ] {
            gen.set(gen.get() + 1);
        }
        self.put_jump(Vec::new());
        self.find_open.set(false);
        self.close_pick();
        self.close_menu();
        self.close_tag_field();
        self.close_confirm();
        if let Some(w) = self.win.upgrade() {
            w.set_jump_query("".into());
            w.set_find_open(false);
        }
        self.openings.fetch_add(1, Ordering::SeqCst);
        self.stream.borrow_mut().clear();
        self.rows.set_vec(Vec::new());
        self.side_closed();
        self.waiting.set(None);
        self.bulk_undo.take();
        self.button_line.take();
        self.clear_status();
    }

    /// Goes to `page` from outside the window (a `notrino://` link): at once while it shows (`open_page`: the block
    /// being edited is finished first, and when it can't be, the page stays); else its next fresh show (`opened`) goes
    /// to it, whenever the Shell gets to it (its show may be queued behind the input it is handling). It takes the place
    /// of a link several notes match that came before it (`open_at_link`): its note's chip lists nothing later.
    pub fn open_link(&self, page: Page) {
        self.link_want.take();
        if self.open.get() {
            self.open_page(page);
        } else {
            *self.next.borrow_mut() = Some(page);
            self.next_note.take();
        }
    }

    /// Goes to the note at `note` from outside the window (a link several notes match, in a note the panel reads), as a
    /// link goes (`open_link`: at once while it shows, else at its next fresh show, one step on from Today): its Day
    /// page, the note selected (`open_note`), and its chip for `link` (its target as the markup has it:
    /// `blocks::link_target`) listing the notes it matches (`list_wanted`). Never one of them picked.
    pub fn open_at_link(&self, note: PathBuf, link: String) {
        *self.link_want.borrow_mut() = Some((note.clone(), link));
        if self.open.get() {
            self.open_note(&note);
        } else {
            *self.next_note.borrow_mut() = Some(note);
            self.next.take();
        }
    }

    /// Goes to `page` (a history entry, the page left keeping its anchor), and asks for it. The page on show already
    /// stays as it is. The block being edited is finished first (`commit_then`); until it is, nothing changes.
    pub fn open_page(&self, page: Page) {
        if self.on_show() && self.history.borrow().current().page == page {
            return;
        }
        let again = page.clone();
        if !self.commit_then(move |b| b.open_page(again)) {
            return;
        }
        let leaving = self.leaving();
        self.history.borrow_mut().go(page, leaving);
        self.show_current();
    }

    /// The anchor the current entry keeps as it is left: where its page is, when it is on show; one still on its way
    /// keeps its own (the rows on screen are another page's).
    fn leaving(&self) -> Anchor {
        if self.on_show() {
            self.anchor()
        } else {
            self.history.borrow().current().anchor.clone()
        }
    }

    /// Opens the note at `rel` on its Day page (Today when it is today's), selected and its top at the top of the view.
    /// The loader looks it up (`Request::Note`); a note the index doesn't have leaves the page as it is. The block
    /// being edited is finished first (`commit_then`); until it is, nothing is asked.
    pub fn open_note(&self, rel: &Path) {
        let again = rel.to_path_buf();
        if !self.commit_then(move |b| b.open_note(&again)) {
            return;
        }
        let gen = self.note_gen.get() + 1;
        self.note_gen.set(gen);
        self.loader.request(Request::Note { gen, rel: rel.to_path_buf() });
    }

    /// The notes changed (outside, or a save from the panel, once indexed): the note being edited follows its file
    /// (`follow_disk`), and the page on show is asked for again from where it is, in the background (a request already
    /// waiting keeps its time and its stalled line). A page, a date jump or a chunk of newer notes ("Show newer") still
    /// on its way is asked for again as it was.
    pub fn notes_changed(&self) {
        if !self.open.get() {
            return;
        }
        self.follow_disk();
        let page = self.history.borrow().current().page.clone();
        let waiting = self.stream.borrow().load.clone();
        match waiting {
            Some((load @ (Load::Open(_) | Load::Jump | Load::Newer), seek)) => self.request_page(page, seek, load, false),
            _ => {
                let seek = self.refresh_seek();
                self.request_page(page, seek, Load::Refresh, false);
            }
        }
    }

    /// A reply from the loader, on the main thread. A reply older than the newest of its kind asked for is dropped. A
    /// page loaded during a rebuild is asked for again once it is done (`tick`); a chunk of older notes that failed isn't
    /// asked for again from the same note until the next page or scroll.
    pub fn on_reply(&self, r: Reply) {
        match r {
            Reply::Page { gen, page, seek, data } => {
                if gen != self.page_gen.get() {
                    return;
                }
                self.waiting.set(None);
                let load = self.stream.borrow_mut().load.take().map_or(Load::Refresh, |(l, _)| l);
                match data {
                    // P28: a rule now matches the preview's name (it arrived by sync): the project's page takes the
                    // preview's place, once the block being edited is finished (else only the sidebar is asked for
                    // again). Nothing is drawn from this reply.
                    Ok(data) if matches!(page, Page::Suggested(_)) && data.rule.is_some() => {
                        let slug = data.rule.map(|r| r.slug).unwrap_or_default();
                        if self.history.borrow().current().page == page {
                            if self.commit_quietly() {
                                self.history.borrow_mut().replace_current(Page::Project(slug));
                                self.show_current();
                            } else {
                                self.request_side();
                            }
                        }
                    }
                    Ok(data) => {
                        if self.kept.get().is_none() {
                            self.clear_status();
                        }
                        self.stream.borrow_mut().older_from = None;
                        if data.rebuilding.is_some() {
                            self.rebuilding.set(true);
                        }
                        self.page_arrived(page, seek, load, *data);
                    }
                    Err(e) => {
                        if let (Load::Older, Seek::Before(from)) = (&load, seek) {
                            self.stream.borrow_mut().older_from = Some(from);
                        }
                        self.set_status(&e.message(), true);
                    }
                }
            }
            Reply::Sidebar { gen, data } => self.on_sidebar(gen, data),
            Reply::Note { gen, note, .. } => {
                if gen == self.note_gen.get() {
                    match note {
                        Ok(note) => self.note_found(note),
                        Err(e) => self.set_status(&e.message(), true),
                    }
                }
            }
            Reply::Row { gen, page, note, on_page, .. } => self.row_arrived(gen, &page, note, on_page),
            Reply::Backlinks { gen, rel, notes } => self.backlinks_arrived(gen, &rel, notes),
            Reply::Jump { gen, rows, notes } => self.jump_arrived(gen, rows, notes),
            Reply::Pick { gen, rows } => self.pick_arrived(gen, rows),
            Reply::RenameCount { gen, counts } => self.rename_counted(gen, counts),
            Reply::BulkCount { gen, counts } => self.bulk_counted(gen, counts),
        }
    }

    /// A page that loaded. The same page refreshes (keeping its selection, expansions and place), or takes a chunk at
    /// either end; a date jump puts its first row at the top; a new page goes to its entry's anchor and brings the heat
    /// map to its month. Then the sidebar beside it is asked for.
    fn page_arrived(&self, page: Page, seek: Seek, load: Load, data: super::model::PageData) {
        let today = self.today();
        let same = self.shown.borrow().as_ref() == Some(&page);
        match (load, same) {
            (Load::Older, true) => {
                self.change(|m| m.append_older(data.notes, data.has_older));
                self.follow_top();
                return;
            }
            (Load::Newer, true) => {
                let a = self.newer_anchor();
                self.model.borrow_mut().prepend_newer(data.notes, data.has_newer);
                self.put_rows();
                self.restore(&a);
                self.follow_top();
                return;
            }
            // A chunk for a page no longer on show.
            (Load::Older | Load::Newer, false) => return,
            (Load::Refresh | Load::Open(_), true) => {
                {
                    // A picture that didn't decode is asked for again: its file may be whole by now.
                    let mut s = self.stream.borrow_mut();
                    s.seek = seek;
                    s.thumbs.retain(|_, t| !matches!(t, Thumb::Failed));
                }
                self.change(|m| m.refresh(data, today));
                self.selected_since(None);
            }
            (Load::Jump, true) => {
                self.stream.borrow_mut().seek = seek;
                self.model.borrow_mut().refresh(data, today);
                self.put_rows();
                self.restore(&Anchor::default());
            }
            (load, false) => {
                {
                    let mut s = self.stream.borrow_mut();
                    (s.seek, s.linked, s.candidates) = (seek, None, None);
                    s.thumbs.retain(|_, t| !matches!(t, Thumb::Failed));
                }
                self.model.borrow_mut().set_page(page.clone(), data, today);
                *self.shown.borrow_mut() = Some(page);
                self.put_rows();
                self.set_view(0.0);
                self.restore(&match load {
                    Load::Open(a) => a,
                    _ => Anchor::default(),
                });
                self.follow_page();
            }
        }
        let want = self.stream.borrow_mut().want.take();
        if let Some(key) = want {
            self.select(Some(&key));
            self.restore(&Anchor { key: Some(key), offset: 0.0 });
            self.list_wanted();
        }
        self.find_conflict();
        self.restores_listed();
        self.put_heat();
        self.put_strip();
        self.request_side();
    }

    /// The window wears `k` (set only when it changed) and its frame `chrome` (dressed every time: showing any window
    /// gives every window's frame the system's appearance). New colors set the blocks again while it is open, for
    /// their inline tags' colors (a closed one's next page takes them).
    pub fn apply_theme(&self, k: &Tokens, chrome: Chrome) {
        let Some(w) = self.win.upgrade() else { return };
        if self.worn.replace(Some(*k)) != Some(*k) {
            crate::theme::apply(&w.global::<crate::Theme>(), k);
            self.put_ink(k);
            self.stream.borrow_mut().tag_ink = crate::theme::tags::tag_colors(k).text.map(|c| c.to_hex());
            if self.open.get() {
                self.change(|_| ());
            }
        }
        crate::platform::dress_frame(w.window(), Some(chrome));
    }

    /// While the index is rebuilt, the page's Progress row follows it and no stalled line is raised (the loader may be
    /// waiting for the index lock all that time); once it is done, the page is asked for again (also when no tick saw
    /// the rebuild, but a page loaded during it came: `on_reply`). Past midnight, Today is another day: the page is asked
    /// for again. Otherwise a page request unanswered for `SLOW_MS` raises the stalled line. First of all, the block being
    /// edited autosaves when it is due, and a notice whose time is up goes (`edit_tick`), rebuild or not; a delete
    /// whose Undo is over commits (`trash_tick`), and a bulk change's Undo whose time is over goes (`bulk_undo_tick`);
    /// then a rename or a bulk change still running counts its notes on the line (`rename_tick`, `bulk_tick`).
    pub fn tick(&self, now_ms: u64) {
        self.edit_tick(now_ms);
        self.trash_tick(now_ms);
        self.bulk_undo_tick(now_ms);
        self.rename_tick();
        self.bulk_tick();
        let today = self.today();
        let new_day = self.day.replace(Some(today)).is_some_and(|d| d != today);
        if let Some(p) = self.st.index_progress.get() {
            self.rebuilding.set(true);
            self.change(|m| m.set_rebuilding(Some(p)));
            if self.stalled.get() {
                self.clear_status();
            }
            return;
        }
        if self.rebuilding.replace(false) {
            // No request was timed during the rebuild: the reload's time starts now. It is on the new day, if any.
            self.waiting.set(None);
            self.notes_changed();
            return;
        }
        if new_day {
            self.notes_changed();
        }
        let late = self.waiting.get().is_some_and(|at| now_ms.saturating_sub(at) >= SLOW_MS);
        if late && !self.stalled.get() && self.kept.get().is_none() {
            self.set_status(&AppError::new(Op::BrowsePage, Cause::Stalled).message(), true);
            self.stalled.set(true);
        }
    }

    /// Fixes the clock `tick`'s requests are timed by (tests).
    pub fn set_clock(&self, t: Option<u64>) {
        self.clock.set(t);
    }

    fn now_ms(&self) -> u64 {
        self.clock.get().unwrap_or_else(|| u64::try_from(self.epoch.elapsed().as_millis()).unwrap_or(u64::MAX))
    }

    /// Fixes the day pages and the heat map take for today (tests).
    #[cfg(test)]
    pub(crate) fn set_today(&self, d: Option<NaiveDate>) {
        self.fixed_day.set(d);
    }

    fn today(&self) -> NaiveDate {
        self.fixed_day.get().unwrap_or_else(local_today)
    }

    /// Back and Forward: the page left keeps its anchor, and the one gone to is put back at its own. The block being
    /// edited is finished first (`commit_then`); until it is, nothing changes.
    fn back(&self) {
        if !self.history.borrow().can_back() || !self.commit_then(|b| b.back()) {
            return;
        }
        let leaving = self.leaving();
        if self.history.borrow_mut().back(leaving).is_some() {
            self.show_current();
        }
    }

    fn forward(&self) {
        if !self.history.borrow().can_forward() || !self.commit_then(|b| b.forward()) {
            return;
        }
        let leaving = self.leaving();
        if self.history.borrow_mut().forward(leaving).is_some() {
            self.show_current();
        }
    }

    /// The history's current page is asked for, to be put back at its anchor: a page opening (`openings`). A preview's
    /// banner checkbox starts off; the context menu, the tag field and the Empty prompt close.
    fn show_current(&self) {
        self.set_tag_on(false);
        self.close_menu();
        self.close_tag_field();
        self.close_confirm();
        let (page, anchor, back, forward) = {
            let h = self.history.borrow();
            (h.current().page.clone(), h.current().anchor.clone(), h.can_back(), h.can_forward())
        };
        if let Some(w) = self.win.upgrade() {
            w.set_can_back(back);
            w.set_can_forward(forward);
        }
        self.openings.fetch_add(1, Ordering::SeqCst);
        {
            // What was asked for the last opening is never delivered: it is asked again when it comes near.
            let mut s = self.stream.borrow_mut();
            s.thumbs.retain(|_, t| !matches!(t, Thumb::Asked));
            s.want = None;
        }
        if page != Page::Conflicts {
            *self.conflict_want.borrow_mut() = None;
        }
        *self.deleted_want.borrow_mut() = None;
        self.put_side();
        self.request_page(page, Seek::Newest, Load::Open(anchor), true);
    }

    /// Asks for `page` from `seek`, its reply to do `load`. A request the user made is the next action: the line of the
    /// last one goes (but the editor's, while its edit is blocked or its save still out: the text isn't saved yet), and
    /// its time starts now. A line with a button is the one seen then: a conflict's Show goes, and what went under it
    /// shows; a delete's or a bulk change's Undo lasts its time on every page, and what is under it waits. One made in
    /// the background leaves the line, and the time of a request already waiting. Older notes still on their way are
    /// asked for again later (`near_end`, once this one is in).
    fn request_page(&self, page: Page, seek: Seek, load: Load, user: bool) {
        let gen = self.page_gen.get() + 1;
        self.page_gen.set(gen);
        self.stream.borrow_mut().load = Some((load, seek.clone()));
        if user || self.waiting.get().is_none() {
            self.waiting.set(Some(self.now_ms()));
        }
        let unsaved = |s: &EditSession| matches!(s.phase(), Phase::Blocked(_) | Phase::Saving);
        let kept = self.editor_line.get() && self.session.borrow().as_ref().is_some_and(unsaved);
        if user {
            // What is under a line with a button was never seen: it stays, and shows once that line goes.
            let covered = self.button_holds();
            self.end_show();
            if !covered && !kept {
                self.clear_status();
            }
        }
        self.loader.request(Request::Page { gen, page, seek, today: self.today(), tag_on: self.banner_tag_on.get() });
    }

    /// Where a refresh loads the page from: where its chunk starts; deeper than one chunk, the day of the place shown
    /// (a chunk from the top would not reach it).
    fn refresh_seek(&self) -> Seek {
        let anchor = self.anchor();
        let m = self.model.borrow();
        let day = anchor.key.and_then(|k| m.index_of(&k)).and_then(|i| m.rows()[i].day);
        match day {
            Some(d) if m.loaded() > CHUNK => Seek::From(d),
            _ => self.stream.borrow().seek.clone(),
        }
    }

    /// After a chunk at either end: the stream starts from its newest note's day when newer ones are not loaded, else
    /// from the newest.
    fn follow_top(&self) {
        let m = self.model.borrow();
        let seek = match m.newest_cursor() {
            Some(c) if m.has_newer() => Seek::From(c.day),
            _ => Seek::Newest,
        };
        self.stream.borrow_mut().seek = seek;
    }

    /// A key the window sent (`BrowseWindow.key`): true when it did something. While the jump box has the keyboard, ↑
    /// and ↓ move its list's pick and Enter opens it; with the heat map focused, the arrows move its cursor and Enter
    /// acts as a click on the cursor's day (P29); otherwise, while the find bar is open, Enter steps to the next match,
    /// unless a block being edited has the keyboard. The other text-editing keys go to the box, the bar or the block's
    /// column (`nav::on_key`), or, while its popup is open, ↑ ↓ Enter and Tab to the popup (`pick_key`). While the tag
    /// field has the keyboard, its keys are its own (`tag_field_key`). ⌘Z is the Undo on show while no block is being
    /// edited (`trash_pending`): a bulk change's when its line is up (a delete waiting under it commits first:
    /// `undo_bulk`), else a delete's.
    fn key(&self, code: i32, cmd: bool, shift: bool) -> bool {
        let Some(k) = key_of(code, cmd, shift) else { return false };
        let Some(w) = self.win.upgrade() else { return false };
        if w.get_tag_field_focused() {
            return self.tag_field_key(k);
        }
        let ctx = KeyCtx {
            jump_open: w.get_jump_open(),
            find_open: self.find_open.get(),
            heat_focused: w.get_heat_focused(),
            editing: self.editing() && w.get_column_has_keyboard(),
            picking: w.get_pick_open(),
            trash_pending: (self.trash.borrow().is_some() || self.bulk_undo.borrow().is_some()) && !self.editing(),
        };
        match k {
            Key::Up | Key::Down if ctx.jump_open => self.jump_move(k == Key::Down),
            Key::Enter if ctx.jump_open => self.jump_enter(),
            Key::Enter if ctx.heat_focused => self.heat_enter(),
            Key::Enter if ctx.find_open && !ctx.editing => self.find_step(true),
            _ => return self.act(nav::on_key(k, ctx)),
        }
        true
    }

    fn act(&self, a: Action) -> bool {
        match a {
            Action::Back => self.back(),
            Action::Forward => self.forward(),
            Action::HideWindow => self.send(Input::BrowseClosed),
            Action::Quit => self.send(Input::Quit),
            Action::NewNote => self.send(Input::TrayNewNote),
            Action::HeatMove(dx, dy) => self.heat_move(dx, dy),
            Action::MoveSel(d) => {
                self.move_sel(if d < 0 { Move::Up } else { Move::Down });
            }
            // ⌘↑ past the first day loaded loads the newer notes.
            Action::JumpDay(d) => {
                if !self.move_sel(if d < 0 { Move::PrevDay } else { Move::NextDay }) && d < 0 {
                    self.load_newer();
                }
            }
            Action::Edit => return self.edit(),
            Action::Preview => {
                let key = self.model.borrow().selected().map(|r| r.key.clone());
                if !key.is_some_and(|k| self.open_picture(&k, 0)) {
                    return false;
                }
            }
            Action::OpenJump => {
                if let Some(w) = self.win.upgrade() {
                    w.invoke_focus_jump();
                }
            }
            // From the jump box, as Esc closes it first.
            Action::OpenFind => {
                if self.win.upgrade().is_some_and(|w| w.get_jump_open()) {
                    self.close_jump();
                }
                self.open_find();
            }
            Action::FindStep(forward) => self.find_step(forward),
            Action::CloseLayer => return self.close_layer(),
            Action::Commit => {
                self.commit_or_defer(editing::AfterCreate::Leave);
            }
            // The column's undo, never its runs' own: the key is taken whether there was a step or not.
            Action::Undo | Action::Redo => {
                if let Some(w) = self.win.upgrade() {
                    if a == Action::Undo {
                        self.column.undo(&w);
                    } else {
                        self.column.redo(&w);
                    }
                }
            }
            Action::Indent(outdent) => self.indent(outdent),
            Action::Pick(k) => return self.pick_key(k),
            Action::TrashNote => return self.trash_selected(),
            // The line on show's Undo: a delete waiting under the change's line isn't what it offers.
            Action::UndoTrash if self.bulk_line_up() => return self.undo_bulk(),
            Action::UndoTrash => return self.undo_trash() || self.undo_bulk(),
            Action::None => return false,
        }
        true
    }

    /// Esc: while a block is edited and its column has the keyboard, its popup closes first. Then the jump box's list
    /// closes (the box has the keyboard), then the find bar. While a block is edited and its column has the keyboard,
    /// the column's own layers come next (a picture selected, its menu, a picture dragged: the column's key scope takes
    /// Esc), then the edit finishes (`commit_or_defer`). Esc never hides the window.
    fn close_layer(&self) -> bool {
        let Some(w) = self.win.upgrade() else { return false };
        let in_column = self.editing() && w.get_column_has_keyboard();
        if in_column && w.get_pick_open() {
            self.close_pick();
        } else if w.get_jump_open() {
            self.close_jump();
        } else if self.find_open.get() {
            self.close_find();
        } else if in_column {
            if self.column.selected().is_some() || w.get_column_menu_open() || w.get_column_dragging() {
                return false;
            }
            self.commit_or_defer(editing::AfterCreate::Leave);
        } else {
            return false;
        }
        true
    }

    /// The jump box's text changed: the loader is asked for its rows (`Request::Jump`): the pages it names, then the
    /// notes the search finds. A blank one lists nothing.
    fn jump_edited(&self, query: &str) {
        let gen = self.jump_gen.get() + 1;
        self.jump_gen.set(gen);
        if query.trim().is_empty() {
            self.put_jump(Vec::new());
            return;
        }
        self.loader.request(Request::Jump { gen, query: query.to_owned(), today: self.today() });
    }

    /// The jump list for the newest query: its pages, then its notes (each its first line and its date), none picked
    /// (P32). One for an earlier query is dropped.
    fn jump_arrived(&self, gen: u64, mut rows: Vec<PickRow>, notes: Vec<SearchHitDto>) {
        if gen != self.jump_gen.get() {
            return;
        }
        let today = self.today();
        rows.extend(notes.iter().map(|h| linkpick::note_row(&h.note, today)));
        self.put_jump(rows);
    }

    /// The jump list `rows`, none picked, onto the window.
    fn put_jump(&self, rows: Vec<PickRow>) {
        let items: Vec<TagItem> =
            rows.iter().map(|r| TagItem { label: r.label.as_str().into(), count: r.detail.as_str().into() }).collect();
        *self.jump.borrow_mut() = JumpList { rows, picked: None };
        if let Some(w) = self.win.upgrade() {
            w.set_jump_items(ModelRc::new(VecModel::from(items)));
            w.set_jump_sel(-1);
        }
    }

    /// ↓ or ↑ in the jump box: ↓ picks the next row (the first when none is picked) and stays on the last; ↑ the one
    /// above, and none above the first.
    fn jump_move(&self, down: bool) {
        let picked = {
            let mut j = self.jump.borrow_mut();
            let last = j.rows.len().checked_sub(1);
            j.picked = match (down, j.picked) {
                (true, None) => last.map(|_| 0),
                (true, Some(i)) => last.map(|l| (i + 1).min(l)),
                (false, Some(i)) => i.checked_sub(1),
                (false, None) => None,
            };
            j.picked
        };
        if let Some(w) = self.win.upgrade() {
            w.set_jump_sel(picked.map_or(-1, |i| i32::try_from(i).unwrap_or(-1)));
        }
    }

    /// Enter in the jump box: the row picked opens; with none, the query opens as a Search page (a history entry),
    /// unless it is blank.
    fn jump_enter(&self) {
        let picked = self.jump.borrow().picked;
        if let Some(i) = picked {
            return self.jump_accept(i);
        }
        let query = self.win.upgrade().map(|w| w.get_jump_query().trim().to_owned()).unwrap_or_default();
        if !query.is_empty() {
            self.close_jump();
            self.open_page(Page::Search(query));
        }
    }

    /// The jump list's row `i` opens, and the box closes: a page opens; a note opens on its Day page, selected.
    fn jump_accept(&self, i: usize) {
        let row = self.jump.borrow().rows.get(i).cloned();
        let Some(row) = row else { return };
        self.close_jump();
        match row.pick {
            Pick::Page { uri, .. } => self.open_page(Page::from_uri(uri, self.today())),
            Pick::Note { rel_path, .. } => self.open_note(&rel_path),
        }
    }

    /// The jump box empties, its list closes (an answer still on its way is dropped), and the keyboard goes back: to
    /// the find bar when it is open, else to the block being edited, else to the page.
    fn close_jump(&self) {
        self.jump_gen.set(self.jump_gen.get() + 1);
        self.put_jump(Vec::new());
        if let Some(w) = self.win.upgrade() {
            w.set_jump_query("".into());
            if self.find_open.get() {
                w.invoke_focus_find(false);
            } else if self.editing() {
                self.focus_column(&w);
            } else {
                w.invoke_focus_root();
            }
        }
    }

    /// Hands `i` to the Shell, with no borrow held: it may hide this window.
    fn send(&self, i: Input) {
        let f = self.input.borrow().clone();
        f(i);
    }

    /// `text` on the status line, red when `error`, with no button (a line with one: `trash::set_line`). While a line
    /// with a button is up, it goes under it, and shows once that ends (`show_line`).
    fn set_status(&self, text: &str, error: bool) {
        self.kept.set(None);
        self.editor_line.set(false);
        self.status_until.set(None);
        self.status_lasts.set(None);
        *self.line_text.borrow_mut() = text.to_owned();
        self.line_red.set(error);
        self.show_line();
    }

    /// The line of `by`'s write (P30: blocked, or stalled; the editor's too), kept until the user's next request, a
    /// retry or that write's own outcome (`kept`).
    fn set_kept_status(&self, text: &str, by: Op) {
        self.set_status(text, true);
        self.stalled.set(false);
        self.kept.set(Some(by));
    }

    fn clear_status(&self) {
        self.stalled.set(false);
        self.set_status("", false);
    }

    /// The notice `n` on the status line for its time (`Notice::lasts`, then `tick` takes it down): red unless it is a
    /// success. Under a line with a button, its time starts once it shows (`end_button`).
    fn timed_status(&self, n: &Notice) {
        self.set_status(n.text(), !matches!(n, Notice::Success(_) | Notice::Saved));
        let lasts = n.lasts().map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
        let covered = self.button_holds();
        self.status_lasts.set(lasts);
        self.status_until.set(lasts.map(|l| if covered { u64::MAX } else { self.now_ms().saturating_add(l) }));
    }

    /// The window shows (`opened` to `closed`).
    pub(crate) fn is_open(&self) -> bool {
        self.open.get()
    }

    /// The note column a block is edited in.
    pub fn column(&self) -> Rc<ColumnCtl> {
        self.column.clone()
    }

    /// Where a picture opens full size from now on (a block's picture clicked, Space on a row, and in the block being
    /// edited, the column's click, Space or Enter and Open Full Size): `f` takes the note's pictures in body order and
    /// the index of the one chosen. The column's Open in Preview still goes through the loader.
    pub fn set_viewer(&self, f: impl Fn(Vec<ViewPicture>, usize) + 'static) {
        let f: View = Rc::new(f);
        let g = f.clone();
        self.column.set_viewer(move |pics, i| g(pics, i));
        *self.viewer.borrow_mut() = Some(f);
    }

    /// A block is being edited.
    pub fn editing(&self) -> bool {
        self.session.borrow().is_some()
    }

    /// Replaces where the window's inputs for the Shell go.
    #[cfg(test)]
    pub(crate) fn set_input_hook(&self, f: impl Fn(Input) + 'static) {
        *self.input.borrow_mut() = Rc::new(f);
    }

    /// Replaces where pictures come in from (`WaysIn`).
    #[cfg(test)]
    pub(crate) fn set_ways_in(&self, w: WaysIn) {
        *self.ways_in.borrow_mut() = w;
    }

    /// Replaces what opens the Screen Recording setting.
    #[cfg(test)]
    pub(crate) fn set_permission_hook(&self, f: impl Fn() + 'static) {
        *self.permission_hook.borrow_mut() = Rc::new(f);
    }

    /// Replaces what shows a Project page's rule file.
    #[cfg(test)]
    pub(crate) fn set_reveal_hook(&self, f: impl Fn(&Path) + 'static) {
        *self.reveal_hook.borrow_mut() = Rc::new(f);
    }

    /// Replaces what opens a web address a block's text links to.
    #[cfg(test)]
    pub(crate) fn set_url_hook(&self, f: impl Fn(&str) + 'static) {
        *self.url_hook.borrow_mut() = Rc::new(f);
    }

    #[cfg(test)]
    pub(crate) fn model(&self) -> std::cell::Ref<'_, PageModel> {
        self.model.borrow()
    }

    /// The edit session, if a block is being edited.
    #[cfg(test)]
    pub(crate) fn session(&self) -> std::cell::Ref<'_, Option<EditSession>> {
        self.session.borrow()
    }

    /// The history's current page.
    #[cfg(test)]
    pub(crate) fn current(&self) -> Page {
        self.history.borrow().current().page.clone()
    }

    /// The page on show.
    #[cfg(test)]
    pub(crate) fn shown_page(&self) -> Option<Page> {
        self.shown.borrow().clone()
    }

    /// The thumbnails asked for, in order.
    #[cfg(test)]
    pub(crate) fn thumbs_asked(&self) -> Vec<PathBuf> {
        self.asked.borrow().iter().map(|(p, _)| p.clone()).collect()
    }

    /// The thumbnails asked for, in order, with the width each was asked for at (physical px).
    #[cfg(test)]
    pub(crate) fn thumb_asks(&self) -> Vec<(PathBuf, u32)> {
        self.asked.borrow().clone()
    }

    /// Sets the picture budget, in bytes.
    #[cfg(test)]
    pub(crate) fn set_picture_bytes(&self, n: usize) {
        self.picture_bytes.set(n);
    }

    /// The bytes of the decoded thumbnails held.
    #[cfg(test)]
    pub(crate) fn picture_bytes_held(&self) -> usize {
        self.stream.borrow().thumbs.values().map(|t| if let Thumb::Shown { bytes, .. } = t { *bytes } else { 0 }).sum()
    }

    /// Each row's place in the stream as it reported it.
    #[cfg(test)]
    pub(crate) fn geometry(&self) -> Vec<Option<(f32, f32)>> {
        self.stream.borrow().geo.clone()
    }
}

/// An index from the window (negative: none, past any row).
fn index(i: i32) -> usize {
    usize::try_from(i).unwrap_or(usize::MAX)
}

/// The browse key a code from `BrowseWindow` stands for, with ⌘ and ⇧ as they were.
pub(crate) fn key_of(code: i32, cmd: bool, shift: bool) -> Option<Key> {
    Some(match (code, cmd, shift) {
        (0, false, false) => Key::Up,
        (0, true, false) => Key::CmdUp,
        (1, false, false) => Key::Down,
        (1, true, false) => Key::CmdDown,
        (2, false, false) => Key::Enter,
        (3, _, _) => Key::Esc,
        (4, false, false) => Key::Space,
        (5, false, false) => Key::Left,
        (6, false, false) => Key::Right,
        (7, true, false) => Key::CmdK,
        (8, true, false) => Key::CmdF,
        (9, true, false) => Key::CmdG,
        (9, true, true) => Key::CmdShiftG,
        (10, true, false) => Key::CmdBracketLeft,
        (11, true, false) => Key::CmdBracketRight,
        (12, true, false) => Key::CmdW,
        (13, true, false) => Key::CmdQ,
        (14, true, false) => Key::CmdN,
        (2, true, false) => Key::CmdEnter,
        (15, true, false) => Key::CmdZ,
        (15, true, true) => Key::CmdShiftZ,
        (16, false, false) => Key::Tab,
        (17, true, false) => Key::CtrlY,
        (18, true, false) => Key::CmdBackspace,
        _ => return None,
    })
}

/// Today, by the local clock.
fn local_today() -> NaiveDate {
    chrono::Local::now().date_naive()
}

/// Runs `f` on the ctl behind `w`, if it is still alive.
fn with(w: &Weak<BrowseCtl>, f: impl FnOnce(&BrowseCtl)) {
    if let Some(b) = w.upgrade() {
        f(&b);
    }
}

#[cfg(test)]
pub(crate) mod tests;
