//! The router: owns the nav stack, turns `nav-key` codes into `nav::on_key` decisions, and switches views.
//! History keys reach `HistoryCtl::apply`; search and note keys go to their controllers (injected later).
//! Main-thread only.
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak as RcWeak};
use std::sync::Arc;

use slint::{ComponentHandle, Weak};

use crate::appstate::AppState;
use crate::panel::column_ctl::{self, ColumnHost};
use crate::panel::frame_ctl::FrameCtl;
use crate::panel::history_ctl::HistoryCtl;
use crate::panel::nav::{self, KeyCtx, NavAction, NavKey};
use crate::panel::note_ctl::{DraftWrite, NoteCtl, NoteLanded, SaveOutcome};
use crate::panel::reading::{BrowseLink, LinkTo};
use crate::panel::search_ctl::SearchCtl;
use crate::panel::stack::{Back, Level, Mode, Nav, NoteLevel, Popup};
use crate::error::{AppError, Cause, Notice, Op};
use crate::fetch::{Fetched, Why, DOWNLOADING};
use crate::io_worker::Arrived;
use crate::panel::note_ctl::TARGET_GONE;
use crate::service::{self, NoteRead, NoteRefDto, NoteSummaryDto, Resolve, Sent, ShotDto};
use crate::PanelWindow;
use notrino_core::drafts::DraftMode;
use notrino_core::links::{from_slash_path, RawLink, Resolved};
use notrino_core::store::PictureSource;

/// Where `open_draft` put a restored edit or append draft.
pub enum Landing {
    /// The note view is on top, the draft's text in the editor; an append draft's screenshot, if any, comes back
    /// (compose's chip is what an append attaches).
    Note(Option<ShotDto>),
    /// The target is gone: the draft's text is in the (compose) editor; its screenshot, if any, comes back.
    Compose(Option<ShotDto>),
    /// Nothing was restored (the drafts folder refused, the note couldn't be read, or it's still in the cloud): the
    /// draft stays in the list, and the line says why.
    Refused,
    /// `open_draft` asked for the note's read: nothing is restored yet, and there is nothing to say. Its landing goes
    /// where `set_on_restored` says, or nowhere when the restore was forgotten meanwhile (the draft stays in the list).
    Pending,
}

/// A restored edit draft presets its level.
struct Fill {
    base_hash: Option<String>,
    loaded: Option<String>,
    conflict: bool,
    editable: bool,
    /// The file's stat as `loaded` was read.
    stamp: Option<notrino_core::dates::Stamp>,
}

/// What a note level pushed shows (`push_note`).
enum Entry {
    /// Nothing: an append opened.
    Nothing,
    /// A restored draft's text.
    Draft(String),
    /// An edit's read, landed (`open_note`).
    Read(NoteRead),
}

/// A read sent from the router (`open_note`, `open_draft`) brings this back as it lands: it runs here, on the router.
pub type NavDelivery = Box<dyn FnOnce(&NavCtl) + Send>;

/// Takes a read sent from the router from the I/O worker to the router as it lands (`NavCtl::set_hop`).
pub type NavHop = Arc<dyn Fn(NavDelivery) + Send + Sync>;

/// An open whose read is out (`open_note`, `open_draft`), until it lands or is forgotten (`NavCtl::opening`).
struct Opening {
    /// Its number (`NavCtl::opens`).
    seq: u64,
    /// Where it was asked from: how many levels, and which is on top (`top_view`).
    from: (usize, i32),
    /// The row selected there as it was asked (`selected_row`).
    row: Option<String>,
    /// A restore's (`open_draft`): the editor text as it was asked. Compose stays on top while its read is out and takes
    /// typing; a landing would replace what was typed since the last autosave.
    text: Option<String>,
}

pub struct NavCtl {
    me: RcWeak<NavCtl>,
    st: Arc<AppState>,
    ui: Weak<PanelWindow>,
    history: Rc<HistoryCtl>,
    nav: RefCell<Nav>,
    search: RefCell<Option<Rc<SearchCtl>>>,
    note: RefCell<Option<Rc<NoteCtl>>>,
    /// The window frame: search opens once it has made room (injected; until then search opens at once).
    frame: RefCell<Option<Rc<FrameCtl>>>,
    /// Runs after a level change that lands in Compose or History (the host re-renders the compose save state).
    landed: RefCell<Rc<dyn Fn()>>,
    /// Runs after a column's text changed: typed in a run, an undo or redo, a change to its pieces (the host clears a
    /// blocked line, as a keystroke in the editor does).
    typed: RefCell<Rc<dyn Fn(bool)>>,
    /// Runs once a note opened on top, with its path from the root (slash-separated): the host drops a delete waiting
    /// for that note.
    opened: RefCell<Opened>,
    /// Runs after the view changed (a level, a popup, a hide) and after a note's mode switched, with no nav borrow held:
    /// the host shows compose's screenshot chip only where no note is edited.
    view_changed: RefCell<Rc<dyn Fn()>>,
    /// Takes a read sent from here (`open_note`, `open_draft`) back here as it lands (`set_hop`).
    hop: RefCell<NavHop>,
    /// The open whose read is out, until it lands: forgotten when the selected row changes, another open is asked, the
    /// level changes or the panel hides, and its read is then dropped as it lands. A row selected another way than the
    /// router's keys (a click, a search that ran again), or a restore's editor typed in, is seen as it lands
    /// (`take_opening`).
    opening: RefCell<Option<Opening>>,
    /// The number the last open was given.
    opens: Cell<u64>,
    /// Where a restore whose read landed later goes, with its landing (`set_on_restored`).
    restored: RefCell<Rc<dyn Fn(Landing)>>,
    /// While `open_draft` sends its read, `Some`: a read that lands as it is sent (a test rig's inline worker) leaves its
    /// landing here, for `open_draft` to return, as the restore did when it waited for the read.
    landed_here: RefCell<Option<Option<Landing>>>,
    /// Where a link in the note being read goes when Browse opens for it: a page, or the notes it matches
    /// (`set_on_browse_link`).
    browse_link: RefCell<Rc<dyn Fn(BrowseLink)>>,
    /// What a web address in the note being read opens with: the browser (`platform::open_url`).
    url_hook: RefCell<UrlHook>,
}

/// What `NavCtl::opened` runs: given the opened note's path from the root.
type Opened = Rc<dyn Fn(&str)>;

/// What `NavCtl::url_hook` runs: given the web address.
type UrlHook = Rc<dyn Fn(&str)>;

impl NavCtl {
    pub fn new(st: Arc<AppState>, ui: Weak<PanelWindow>, history: Rc<HistoryCtl>) -> Rc<Self> {
        Rc::new_cyclic(|me| NavCtl {
            me: me.clone(),
            st,
            ui,
            history,
            nav: RefCell::new(Nav::new()),
            search: RefCell::new(None),
            note: RefCell::new(None),
            frame: RefCell::new(None),
            landed: RefCell::new(Rc::new(|| {})),
            typed: RefCell::new(Rc::new(|_| {})),
            opened: RefCell::new(Rc::new(|_| {})),
            view_changed: RefCell::new(Rc::new(|| {})),
            hop: RefCell::new(default_hop(me)),
            opening: RefCell::new(None),
            opens: Cell::new(0),
            restored: RefCell::new(Rc::new(|_| log::info!("a restore landed with nowhere to go"))),
            landed_here: RefCell::new(None),
            browse_link: RefCell::new(Rc::new(|_| log::info!("a link for Browse with nowhere to go"))),
            url_hook: RefCell::new(default_url_hook()),
        })
    }

    /// Where a link in the note being read goes when Browse opens for it (the app: `Ctl::open_browse_link`).
    pub(crate) fn set_on_browse_link(&self, f: impl Fn(BrowseLink) + 'static) {
        *self.browse_link.borrow_mut() = Rc::new(f);
    }

    /// Replaces what opens a web address in the note being read (by default `platform::open_url`).
    #[cfg(test)]
    pub(crate) fn set_url_hook(&self, f: impl Fn(&str) + 'static) {
        *self.url_hook.borrow_mut() = Rc::new(f);
    }

    /// Where a read sent from here lands (the app: through the panel's event loop hop, `Ctl::nav_hop`).
    pub fn set_hop(&self, f: NavHop) {
        *self.hop.borrow_mut() = f;
    }

    /// Where a restore whose read landed after `open_draft` returned `Landing::Pending` goes, with its landing (the app:
    /// `Ctl::restore_landed_late`, which says and renders what a restore does).
    pub fn set_on_restored(&self, f: impl Fn(Landing) + 'static) {
        *self.restored.borrow_mut() = Rc::new(f);
    }

    /// Installs the router: `nav-key` (`HistoryCtl::connect` no longer takes it), the note view's Try Again, the drawer
    /// hooks and the note view's column (`column_ctl::connect`).
    pub fn connect(self: &Rc<Self>, ui: &PanelWindow) {
        let n = self.clone();
        ui.on_nav_key(move |code, alt| n.on_nav_key(code, alt));
        let w = Rc::downgrade(self);
        ui.on_note_try_again(move || {
            if let Some(n) = w.upgrade() {
                n.try_download();
            }
        });
        // A key that edits while the note reads formatted: editing starts at the note's end; a click: on the character
        // clicked.
        let w = Rc::downgrade(self);
        ui.on_reading_key(move || {
            if let Some(note) = w.upgrade().and_then(|n| n.note_ctl()) {
                note.edit_at_end();
            }
        });
        let w = Rc::downgrade(self);
        ui.on_reading_line_clicked(move |row| {
            if let Some(note) = w.upgrade().and_then(|n| n.note_ctl()) {
                note.edit_at_click(row);
            }
        });
        let w = Rc::downgrade(self);
        ui.on_reading_link_clicked(move |link| {
            if let Some(n) = w.upgrade() {
                n.reading_link(&link);
            }
        });
        // Weak: the history controller outlives neither the router nor the other way round.
        let w = Rc::downgrade(self);
        self.history.set_open_changed(move |open| {
            if let Some(n) = w.upgrade() {
                n.open_changed(open);
            }
        });
        let w = Rc::downgrade(self);
        self.history.set_open_note(move |target, title, created, append| w.upgrade().is_some_and(|n| n.open_note(target, title, created, append)));
        // The note view's column: the router has it once injected, knows whether a popup has the keys (the full line's
        // bubble has none), takes its text typed in a run down the note view's edit path, and makes room for a
        // picture's menu.
        let (w, p, e, m) = (Rc::downgrade(self), Rc::downgrade(self), Rc::downgrade(self), Rc::downgrade(self));
        column_ctl::connect(
            ui,
            ColumnHost {
                column: Rc::new(move || w.upgrade().and_then(|n| n.note_ctl()).map(|note| note.column())),
                popup_open: Rc::new(move || p.upgrade().is_some_and(|n| !matches!(n.nav.borrow().popup, Popup::None | Popup::Line))),
                changed: Rc::new(move |joined, typed| {
                    if let Some(n) = e.upgrade() {
                        n.column_changed(joined, typed);
                    }
                }),
                menu: Rc::new(move || {
                    if let Some(n) = m.upgrade() {
                        n.picture_menu();
                    }
                }),
            },
        );
    }

    /// A picture was right-clicked (the column knows which, and the window where): its menu opens once the window has
    /// room for it.
    fn picture_menu(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let w = ui.as_weak();
        let show = move || {
            if let Some(ui) = w.upgrade() {
                ui.invoke_show_picture_menu();
            }
        };
        match self.frame() {
            Some(f) => f.grow_for_menu(ui.get_picture_menu_h() as f64, show),
            None => show(),
        }
    }

    /// Late injection: until set, ⌘F is a consumed no-op. A click on a hit opens it like Enter.
    pub fn set_search(self: &Rc<Self>, s: Rc<SearchCtl>) {
        let w = Rc::downgrade(self);
        s.set_on_pick(move |append| {
            if let Some(n) = w.upgrade() {
                n.open_selected(append);
            }
        });
        *self.search.borrow_mut() = Some(s);
    }

    /// Late injection: search claims the window's room through it.
    pub fn set_frame(&self, f: Rc<FrameCtl>) {
        *self.frame.borrow_mut() = Some(f);
    }

    fn frame(&self) -> Option<Rc<FrameCtl>> {
        self.frame.borrow().clone()
    }

    /// A note opens or closes: the card's next height change glides (`FrameCtl::glide_next_base`), with the list's own
    /// motion under it.
    fn glide_base(&self) {
        if let Some(f) = self.frame() {
            f.glide_next_base();
        }
    }

    /// Where "a level change landed in Compose or History" goes (the host's `render`).
    pub fn set_on_landed(&self, f: impl Fn() + 'static) {
        *self.landed.borrow_mut() = Rc::new(f);
    }

    /// Where "a note opened on top" goes, with its path from the root (the host's `Ctl::note_opened`). Every way a
    /// note opens (Recent, search, a draft, Undo) passes through `push_note`, which tells it with no nav borrow held.
    pub fn set_on_opened(&self, f: impl Fn(&str) + 'static) {
        *self.opened.borrow_mut() = Rc::new(f);
    }

    /// Where "the view or a note's mode changed" goes (the host's `Ctl::render_shot_on`).
    pub fn set_on_view_changed(&self, f: impl Fn() + 'static) {
        *self.view_changed.borrow_mut() = Rc::new(f);
    }

    /// Tells the host the view or a note's mode changed. Call with no nav borrow held: the host reads the stack.
    fn view_changed(&self) {
        let f = self.view_changed.borrow().clone();
        f();
    }

    /// Tells the host a level change finished; only Compose and History show the compose save state.
    /// Call with no nav borrow held: the host reads the stack.
    fn landed(&self) {
        if !matches!(self.nav.borrow().top(), Level::Compose | Level::History) {
            return;
        }
        let f = self.landed.borrow().clone();
        f();
    }

    fn search_ctl(&self) -> Option<Rc<SearchCtl>> {
        self.search.borrow().clone()
    }

    fn has_search_level(&self) -> bool {
        self.nav.borrow().stack.iter().any(|l| matches!(l, Level::Search { .. }))
    }

    /// Search is going away (popped, or the panel hid): it cancels its debounce and resets, and its room goes after
    /// the fade.
    fn leave_search(&self) {
        if let Some(s) = self.search_ctl() {
            s.leave();
        }
        if let Some(f) = self.frame() {
            f.search_closed();
        }
    }

    /// Late injection: until set, opening a note is a consumed no-op. A column's undo, redo and changes to its pieces
    /// take the note view's edit path, as typing in a run does.
    pub fn set_note(&self, n: Rc<NoteCtl>) {
        let w = self.me.clone();
        n.column().set_on_change(move |joined| {
            if let Some(nav) = w.upgrade() {
                nav.column_changed(joined, false);
            }
        });
        *self.note.borrow_mut() = Some(n);
    }

    fn note_ctl(&self) -> Option<Rc<NoteCtl>> {
        self.note.borrow().clone()
    }

    /// The editor changed while a note is on top (its draft autosave and the Save button follow).
    pub fn note_edited(&self, text: &str) {
        let Some(note) = self.note_ctl() else { return };
        if let Level::Note(n) = self.nav.borrow().top() {
            note.on_edit(n, text);
        }
    }

    /// Where "a column's text changed" goes, `true` when it was typed in a run (not an undo, a redo or a change to the
    /// pieces): the host follows as for an edit in the editor (squiggles, the `#` popup), clears a blocked line and
    /// renders.
    pub fn set_on_typed(&self, f: impl Fn(bool) + 'static) {
        *self.typed.borrow_mut() = Rc::new(f);
    }

    /// The column's text is now `joined` (the mirror holds it; `typed` in a run): the note view's edit path runs, and a
    /// blocked line clears, as for a keystroke in the editor.
    fn column_changed(&self, joined: &str, typed: bool) {
        self.note_edited(joined);
        let f = self.typed.borrow().clone();
        f(typed);
    }

    /// Leaves the note on top: the leave drafts are written (where they landed is delivered), the parked compose text
    /// is back in the editor. The caller pops the level. Never call under a nav borrow.
    fn leave_note(&self) {
        self.leave_top(true);
    }

    /// `leave_note`'s body, `keep_drafts` false to drop the note's typing instead (`NoteCtl::leave_discarding`). The
    /// level it left; `None` when no note is on top (or there is no note view).
    fn leave_top(&self, keep_drafts: bool) -> Option<NoteLevel> {
        let note = self.note_ctl()?;
        let lvl = match self.nav.borrow().top() {
            Level::Note(n) => n.clone(),
            _ => return None,
        };
        let parked = if keep_drafts { note.leave(&lvl, None, false) } else { note.leave_discarding(&lvl) };
        note.set_editor_text(&parked);
        if let Some(s) = self.search_ctl() {
            s.refresh_drafts(); // leaving may have kept an edit draft; search's cached marks follow
        }
        note.flush_notices(); // no nav borrow here: the notifier may read the stack
        Some(lvl)
    }

    /// Saves the editor into the note on top (⌘↩, ✓, Overwrite, Keep both); `None` when no note is on top. For
    /// `Hide` and `BackToList` the level is left (other-mode drafts kept, compose text back in the editor) and
    /// popped; `BackToList` then refreshes what is underneath. Nothing runs under a borrow: the save only computes
    /// under `nav`, the rest (history, search, notices) runs after.
    pub fn save_note(&self, resolve: Resolve) -> Option<SaveOutcome> {
        let note = self.note_ctl()?;
        let ui = self.ui.upgrade()?;
        let text = ui.get_text().to_string();
        let (out, lvl) = {
            let mut nav = self.nav.borrow_mut();
            let n = nav.note_mut()?;
            let out = note.save(n, &text, resolve);
            (out, (out != SaveOutcome::Stay).then(|| n.clone()))
        };
        if let Some(lvl) = lvl {
            let parked = note.leave(&lvl, Some(lvl.mode), out == SaveOutcome::Hide);
            if out == SaveOutcome::Hide {
                // The panel hides next and `dismiss` would keep whatever the editor holds, showing "Draft kept"
                // over the save's notice. Keep the parked compose text quietly (`afterSavePlan` keepDraft) and clear
                // the editor so `dismiss` finds nothing.
                self.keep_parked(&note, &parked);
                note.set_editor_text("");
            } else {
                note.set_editor_text(&parked);
            }
            {
                let mut nav = self.nav.borrow_mut();
                nav.popup = Popup::None;
                nav.stack.pop();
            }
            if out != SaveOutcome::Hide {
                self.glide_base();
            }
            if out == SaveOutcome::BackToList {
                self.refresh_after_save(note.saved_id().as_deref());
            }
            self.set_view();
            if out != SaveOutcome::Hide {
                self.landed();
            }
        }
        note.flush_notices(); // after the nav borrow: the notifier may read the stack
        Some(out)
    }

    /// Note save `seq` came back with `r`: the note view lands it (`NoteCtl::late_saved`), with the note on top, and
    /// returns what the caller says and does: its notice, and the pictures an append wrote (compose's, which the caller
    /// takes out of compose). Never call under a nav borrow.
    pub fn note_late_saved(&self, seq: u64, r: Result<crate::panel::note_ctl::Wrote, AppError>) -> NoteLanded {
        let Some(note) = self.note_ctl() else { return NoteLanded::default() };
        let landed = note.late_saved(seq, r, self.nav.borrow_mut().note_mut());
        note.flush_notices(); // after the nav borrow: the notifier may read the stack
        landed
    }

    /// Pictures attached in the panel while a note is on top (a drop, a paste, a pick): the note view takes them
    /// (`NoteCtl::attach_pictures`: an edit of a note that can be edited), aimed `at`. Nothing with no note on top.
    pub fn attach_pictures(&self, sources: Vec<PictureSource>, at: column_ctl::Landing) {
        let Some(note) = self.note_ctl() else { return };
        let on_top = match self.nav.borrow().top() {
            Level::Note(n) => Some(n.clone()),
            _ => None,
        };
        if let Some(n) = on_top {
            note.attach_pictures(&n, sources, at);
        }
    }

    /// Compose's pictures changed: an append on top follows (`NoteCtl::attached_changed`).
    pub fn attached_changed(&self) {
        let Some(note) = self.note_ctl() else { return };
        if let Level::Note(n) = self.nav.borrow().top() {
            note.attached_changed(n);
        }
    }

    /// Keeps the compose text that was parked under a note as a dismissed draft (blank writes nothing), and clears
    /// the current draft that `leave` re-issued from it so the text is not in the list twice. A keep that isn't on
    /// disk (it waits in memory) leaves that current draft: it is the text's copy on disk. Where they landed is queued
    /// on `note` (`NoteCtl::kept`).
    fn keep_parked(&self, note: &NoteCtl, parked: &str) {
        let kept = service::keep_draft_logic(&self.st, parked, None, Some(DraftMode::New), None, chrono::Local::now().fixed_offset());
        if !kept.safe() {
            return note.kept(&[(kept, parked, DraftWrite::Keep)]);
        }
        let cleared = service::draft_autosave_logic(&self.st, "", None, None, None);
        note.kept(&[(kept, parked, DraftWrite::Keep), (cleared, "", DraftWrite::Current)]);
    }

    /// The note level is popped after a save with the list setting: what is on top shows the change.
    fn refresh_after_save(&self, saved: Option<&str>) {
        enum Under {
            Search,
            Lists,
            Other,
        }
        let under = match self.nav.borrow().top() {
            Level::Search { .. } => Under::Search,
            Level::Compose | Level::History => Under::Lists,
            Level::Note(_) => Under::Other,
        };
        match under {
            Under::Search => {
                if let Some(s) = self.search_ctl() {
                    s.rerun();
                }
            }
            // The drawer was covered by the note: it comes back uncovered, reloaded, with the saved note selected.
            Under::Lists => self.history.refresh_after_save(saved),
            Under::Other => {}
        }
    }

    /// The notes folder changed from outside (the watcher, the launch catch-up, a sync run): an edit on top with a hash
    /// and no conflict follows its file (`NoteCtl::check_disk`), a search anywhere in the stack runs its query again,
    /// and the history list reloads in place.
    pub fn notes_changed(&self) {
        if let Some(note) = self.note_ctl() {
            if let Some(n) = self.nav.borrow_mut().note_mut().filter(|n| n.mode == Mode::Edit && n.base_hash.is_some() && !n.conflict) {
                note.check_disk(n);
            }
            // A sync run may have left a copy of the open note waiting for a choice, its file untouched.
            if let (Some(ui), Some(n)) = (self.ui.upgrade(), self.nav.borrow_mut().note_mut()) {
                note.publish_two_devices(&ui, Some(n));
            }
            note.flush_notices(); // after the nav borrow: the notifier may read the stack
        }
        if self.has_search_level() {
            if let Some(s) = self.search_ctl() {
                s.rerun();
            }
        }
        self.history.notes_changed();
    }

    /// Resolve… on the conflict bar: the note on top sends its editor's text to be held as a copy (`NoteCtl::resolve`).
    /// The note and the hold sent, for the caller to land (`Ctl::resolve_landed`); `None` when nothing was sent (no
    /// conflict shows, or the send was refused: its line is raised).
    pub fn resolve_note(&self) -> Option<(NoteRefDto, Sent<PathBuf>)> {
        let note = self.note_ctl()?;
        let sent = self.nav.borrow_mut().note_mut().and_then(|n| Some((n.target.clone(), note.resolve(n)?)));
        note.flush_notices(); // after the nav borrow: the notifier may read the stack
        sent
    }

    /// Resolve…'s hold of the note `target`, sent with the editor's text `sent`, landed, held: the note on top, while
    /// it is still `target`, shows as its file is now, the bar gone (`NoteCtl::resolved`: an edit with its conflict
    /// still up and nothing typed since).
    pub fn resolve_landed(&self, target: &NoteRefDto, sent: &str) {
        let Some(note) = self.note_ctl() else { return };
        if let Some(n) = self.nav.borrow_mut().note_mut().filter(|n| n.target.id == target.id) {
            note.resolved(n, sent);
        }
        note.flush_notices(); // after the nav borrow: the notifier may read the stack
    }

    /// The fetch worker is done with a file (`fetch::Fetched`): the note on top, when it waits for that file, shows or
    /// says it couldn't download (`NoteCtl::fetched`).
    pub fn fetched(&self, f: &Fetched) {
        let Some(note) = self.note_ctl() else { return };
        if let Some(n) = self.nav.borrow_mut().note_mut() {
            note.fetched(n, f);
        }
        note.flush_notices(); // after the nav borrow: the notifier may read the stack
    }

    /// Try Again on a note that couldn't download: the note on top is asked for again (`NoteCtl::try_again`).
    pub fn try_download(&self) {
        let Some(note) = self.note_ctl() else { return };
        if let Some(n) = self.nav.borrow_mut().note_mut() {
            note.try_again(n);
        }
        note.flush_notices(); // after the nav borrow: the notifier may read the stack
    }

    /// 0 compose, 1 history, 2 search, 3 note.
    pub fn top_view(&self) -> i32 {
        match self.nav.borrow().top() {
            Level::Compose => 0,
            Level::History => 1,
            Level::Search { .. } => 2,
            Level::Note(_) => 3,
        }
    }

    /// The path from the notes root of the note on top (edited or appended to); `None` when no note is on top.
    pub fn note_path(&self) -> Option<String> {
        match self.nav.borrow().top() {
            Level::Note(n) => Some(n.target.rel_path.clone()),
            _ => None,
        }
    }

    /// The hash the note on top, an edit, was read at (what its next save is checked against); `None` otherwise.
    #[cfg(test)]
    pub fn note_base_hash(&self) -> Option<String> {
        match self.nav.borrow().top() {
            Level::Note(n) => n.base_hash.clone(),
            _ => None,
        }
    }

    pub fn levels(&self) -> usize {
        self.nav.borrow().stack.len()
    }

    /// Every level change (and popup change, and hide) passes through here: an open asked from another level than the
    /// one now on show is forgotten (`opening`).
    fn set_view(&self) {
        let here = self.here();
        if self.opening.borrow().as_ref().is_some_and(|o| o.from != here) {
            self.forget_opening();
        }
        let (tags, menu, confirm, line) = (self.tag_popup_open(), self.menu_open(), self.confirm_open(), self.line_open());
        if let Some(ui) = self.ui.upgrade() {
            ui.set_view(self.top_view());
            // Every popup change (Esc, a level change, hide) passes through here: the flags follow `Nav.popup`.
            ui.set_tag_popup_open(tags);
            ui.set_overflow_open(menu);
            ui.set_confirm_open(confirm);
            ui.set_line_open(line);
        }
        self.view_changed();
    }

    /// The ⋯ menu is open (`Nav.popup` is the source of truth).
    pub fn menu_open(&self) -> bool {
        self.nav.borrow().popup == Popup::Menu
    }

    /// The ⋯ button: opens the menu (closing the `#` popup if it is open) or closes it.
    pub fn toggle_menu(&self) {
        {
            let mut n = self.nav.borrow_mut();
            n.popup = if n.popup == Popup::Menu { Popup::None } else { Popup::Menu };
        }
        self.set_view();
    }

    /// The confirm prompt before a delete is open (`Nav.popup` is the source of truth).
    pub fn confirm_open(&self) -> bool {
        self.nav.borrow().popup == Popup::ConfirmTrash
    }

    /// Opens the confirm prompt before a delete, in place of any popup open (`Ctl::ask_trash` sets its words
    /// first). Esc, a click outside, a level change or a hide closes it as any popup.
    pub fn open_confirm(&self) {
        self.nav.borrow_mut().popup = Popup::ConfirmTrash;
        self.set_view();
    }

    /// The bubble over a cut footer line is open (`Nav.popup` is the source of truth).
    pub fn line_open(&self) -> bool {
        self.nav.borrow().popup == Popup::Line
    }

    /// A click on a cut footer line: opens the bubble with the line whole, in place of any popup open, or closes it.
    /// Esc, a click elsewhere, a level change or a hide closes it as any popup; so does the line ending or changing
    /// (`Ctl::render`).
    pub fn toggle_line(&self) {
        {
            let mut n = self.nav.borrow_mut();
            n.popup = if n.popup == Popup::Line { Popup::None } else { Popup::Line };
        }
        self.set_view();
    }

    /// A click outside an open popup, or an item picked: whichever popup is open closes.
    pub fn close_popup(&self) {
        self.nav.borrow_mut().popup = Popup::None;
        self.set_view();
    }

    /// The `#` popup is open (`Nav.popup` is the source of truth).
    pub fn tag_popup_open(&self) -> bool {
        self.nav.borrow().popup == Popup::Tags
    }

    /// Opens or closes the `#` popup in the stack and keeps the window flags in step. Opening replaces only the full
    /// line's bubble (typing a `#word` under it), never another popup. No Slint callback fires synchronously from here.
    pub fn set_tag_popup(&self, open: bool) {
        {
            let mut n = self.nav.borrow_mut();
            match (open, n.popup) {
                (true, Popup::None | Popup::Line) => n.popup = Popup::Tags,
                (false, Popup::Tags) => n.popup = Popup::None,
                _ => {}
            }
        }
        if let Some(ui) = self.ui.upgrade() {
            ui.set_tag_popup_open(self.tag_popup_open());
            ui.set_line_open(self.line_open());
        }
    }

    /// Before a hide: a note on top writes its text as its draft now (`NoteCtl::release`) and delivers where it landed.
    /// The note stays open (the hide leaves it, `on_hide`). True with no note on top, or when its text is kept.
    pub fn release(&self) -> bool {
        let Some(note) = self.note_ctl() else { return true };
        let lvl = match self.nav.borrow().top() {
            Level::Note(n) => n.clone(),
            _ => return true,
        };
        let kept = note.release(&lvl);
        note.flush_notices(); // no nav borrow here: the notifier may read the stack
        kept
    }

    /// The panel hid: an open note is left first (its drafts kept, the compose text back in the editor so the
    /// caller's `dismiss` keeps it), then everything pops to Compose.
    pub fn on_hide(&self) {
        self.forget_opening();
        if matches!(self.nav.borrow().top(), Level::Note(_)) {
            self.leave_note();
        }
        if self.has_search_level() {
            self.leave_search();
        } else if let Some(f) = self.frame() {
            f.search_closed(); // a search still waiting for its room never opens
        }
        self.nav.borrow_mut().reset();
        self.set_view();
    }

    /// The drawer committed open or closed (a gesture, a key or the button): keep the stack in step.
    fn open_changed(&self, open: bool) {
        {
            let mut n = self.nav.borrow_mut();
            if open {
                n.open_history();
            } else {
                n.close_history();
            }
        }
        self.set_view();
    }

    fn on_nav_key(&self, code: i32, alt: bool) -> bool {
        let key = match code {
            0 => NavKey::Up,
            1 => NavKey::Down,
            2 => NavKey::Enter,
            3 => NavKey::Esc,
            4 => NavKey::CmdF,
            5 => NavKey::CmdE,
            6 => NavKey::CmdN,
            _ => return false,
        };
        self.on_key(key, alt)
    }

    /// A key at the panel; true = consumed (the editor must not see it).
    pub fn on_key(&self, key: NavKey, alt: bool) -> bool {
        if !self.history.is_visible() {
            return false;
        }
        let Some(ui) = self.ui.upgrade() else { return false };
        let in_history = matches!(self.nav.borrow().top(), Level::History);
        let in_search = matches!(self.nav.borrow().top(), Level::Search { .. });
        let kc = KeyCtx {
            editor_empty: ui.get_text().trim().is_empty(),
            caret_first_line: ui.get_caret_first_line(),
            caret_last_line: ui.get_caret_last_line(),
            alt,
            has_selection: (in_history && self.history.has_selection()) || (in_search && self.search_ctl().is_some_and(|s| s.has_selection())),
        };
        let action = nav::on_key(&self.nav.borrow(), key, kc);
        self.act(action, alt)
    }

    fn act(&self, a: NavAction, alt: bool) -> bool {
        match a {
            NavAction::OpenHistory { .. } => {
                self.nav.borrow_mut().open_history(); // at once: an Esc mid-settle must close the drawer, not hide the panel
                self.set_view();
                self.history.apply(a, alt)
            }
            NavAction::CloseHistory => {
                self.nav.borrow_mut().close_history();
                self.set_view();
                self.history.apply(a, alt)
            }
            NavAction::MoveOlder | NavAction::MoveNewer => {
                self.forget_opening(); // the selected row changes
                self.history.apply(a, alt)
            }
            NavAction::Pick => self.history.apply(a, alt),
            NavAction::Hide | NavAction::Pass => false,
            NavAction::Ignore => true,
            NavAction::OpenSearch => {
                self.open_search(None);
                true
            }
            NavAction::CloseSearch | NavAction::Back | NavAction::ClosePopup => {
                self.back();
                true
            }
            NavAction::OpenNote { append } => {
                self.open_selected(append);
                true
            }
            NavAction::SearchOlder | NavAction::SearchNewer => {
                self.forget_opening(); // the selected row changes
                // Below the card the best hit is at the top (R4): ↑ and ↓ swap, so ↓ still goes to older hits.
                let below = self.ui.upgrade().is_some_and(|ui| ui.get_search_below());
                if let Some(s) = self.search_ctl() {
                    s.move_sel(matches!(a, NavAction::SearchOlder) != below);
                }
                true
            }
            NavAction::SwitchMode => {
                let changed = self.nav.borrow_mut().switch_mode();
                if changed {
                    self.nav.borrow_mut().popup = Popup::None; // the `#` popup belongs to the buffer that is leaving
                    self.set_view();
                }
                if let (true, Some(note)) = (changed, self.note_ctl()) {
                    if let Some(n) = self.nav.borrow_mut().note_mut() {
                        note.switch(n);
                    }
                    self.view_changed(); // the note's mode is on show now
                    note.flush_notices(); // after the nav borrow: the notifier may read the stack
                }
                true
            }
            NavAction::NewNote => {
                self.new_note();
                true
            }
            // ⌘↩ lives in compose.slint (`Ctl::save` gates it and runs the save, in a note through `save_note`);
            // `nav::on_key` already returned `Ignore` for a blocked note save.
            NavAction::Save => matches!(self.nav.borrow().top(), Level::Note(_)),
        }
    }

    /// ⌘F: the frame makes room for the results first, then search opens (`enter_search`); with `tag`, searching it, as
    /// its pill's click searches it (`SearchCtl::on_tag_clicked`).
    fn open_search(&self, tag: Option<String>) {
        if matches!(self.nav.borrow().top(), Level::Search { .. }) {
            // already there: ⌘F takes the input back (focus may have moved to the editor under it)
            if let Some(ui) = self.ui.upgrade() {
                ui.invoke_focus_panel();
            }
            return;
        }
        if self.search_ctl().is_none() || matches!(self.nav.borrow().top(), Level::Note(_)) {
            return; // ⌘F in a note never reaches here: `nav::on_key` ignores it
        }
        let me = self.me.clone();
        let enter = move || {
            if let Some(n) = me.upgrade() {
                if let (true, Some(tag), Some(s)) = (n.enter_search(), tag, n.search_ctl()) {
                    s.on_tag_clicked(&tag, false);
                }
            }
        };
        match self.frame() {
            Some(f) => f.open_search(enter),
            None => enter(),
        }
    }

    /// The window has room: search opens over the current level (unless something else got there first). True when it
    /// opened.
    fn enter_search(&self) -> bool {
        let Some(s) = self.search_ctl() else { return false };
        if matches!(self.nav.borrow().top(), Level::Search { .. } | Level::Note(_)) {
            if !self.has_search_level() {
                if let Some(f) = self.frame() {
                    f.search_closed(); // a note opened meanwhile: the room is not needed
                }
            }
            return false;
        }
        if matches!(self.nav.borrow().top(), Level::Compose | Level::History) {
            self.history.cover();
        }
        s.enter();
        self.nav.borrow_mut().open_search();
        self.set_view();
        true
    }

    /// A link in the note being read (`reading-link-clicked`: its target as the markup has it) does what Browse does
    /// with it (`NoteCtl::link_clicked`): a web address goes to the url hook (the browser); a link to one note opens
    /// that note in this one's place (`open_linked`); one to a page, or one several notes match, goes to the Browse
    /// hook (Browse lists them, never picking one); a tag leaves the note and searches it (`search_tag`). Past a link
    /// to a note or a tag, the note goes on reading; none starts an edit.
    fn reading_link(&self, link: &str) {
        let (Some(note), Some(rel)) = (self.note_ctl(), self.note_path()) else { return };
        let rel = from_slash_path(&rel);
        let resolved = |row: &RawLink| -> Option<Resolved> {
            self.st.with_reader(|ix| ix.resolve_link(&rel, row)).inspect_err(|e| log::warn!("a link in the note being read: {e}")).ok()
        };
        let Some(to) = note.link_clicked(&rel, link, resolved) else { return };
        match to {
            LinkTo::Web(url) => {
                let open = self.url_hook.borrow().clone();
                open(&url);
            }
            LinkTo::Note(to) => self.open_linked(&to),
            LinkTo::Browse(at) => {
                let go = self.browse_link.borrow().clone();
                go(at);
            }
            LinkTo::Tag(tag) => self.search_tag(tag),
        }
    }

    /// The note at `rel` (from the root), which a link in the note being read leads to, opens in that note's place, as
    /// an open from the list does (`open_note`: it reads formatted, and Back goes where the note was opened from). One
    /// the index doesn't list does nothing.
    fn open_linked(&self, rel: &Path) {
        let listed = match self.st.with_reader(|ix| ix.page_notes(&[rel.to_path_buf()])) {
            Ok(mut notes) => notes.pop(),
            Err(e) => {
                log::warn!("a linked note: {e}");
                None
            }
        };
        let Some(listed) = listed else { return log::info!("a linked note the index doesn't list: nothing opens") };
        let n = NoteSummaryDto::from(&listed.note);
        self.open_note(NoteRefDto { id: n.id, rel_path: n.rel_path }, n.first_line, Some(n.created), false);
    }

    /// A tag in the note being read: the note is left (`back`, its drafts kept), and the tag is searched, as its pill's
    /// click searches it (`SearchCtl::on_tag_clicked`): by the search the note was opened from, else by one that opens
    /// over the list or Compose, as ⌘F opens it. Esc then leaves search, as always.
    fn search_tag(&self, tag: String) {
        let Some(s) = self.search_ctl() else { return };
        self.nav.borrow_mut().popup = Popup::None; // `back` closes an open popup alone
        self.back();
        if matches!(self.nav.borrow().top(), Level::Search { .. }) {
            s.on_tag_clicked(&tag, false);
        } else {
            self.open_search(Some(tag));
        }
    }

    /// Enter (or a click) on the selected hit: the note opens over search. Nothing selected (or stale): nothing.
    fn open_selected(&self, append: bool) {
        let Some(s) = self.search_ctl() else { return };
        if let Some((target, title, created)) = s.selected_row() {
            self.open_note(target, title, created, append);
        }
    }

    /// Opens the note view over the current level. An append opens at once, reading nothing. An edit's read (its
    /// stand-in check too: `service::read_note_logic`) goes to the I/O worker (`service::send_read`), and nothing waits
    /// for it: the note opens as it lands (`read_landed`), while this open is still the one asked for (`opening`), and
    /// is dropped otherwise. Not landed by `timeouts.draft`, the list says the notes folder isn't responding; a read
    /// refused as it is sent (an earlier job is out past its limit) says so at once. True when the note is open on top,
    /// or its read is out; false when there is no note view, or the open was refused or failed (its line is raised).
    pub fn open_note(&self, target: NoteRefDto, title: String, created: Option<String>, append: bool) -> bool {
        self.forget_opening(); // another open is asked
        if append {
            return self.push_note(Mode::Append, target, title, created, None, Entry::Nothing);
        }
        let Some(note) = self.note_ctl() else { return false };
        // Asked before the send: a read that lands as it is sent (a test rig's inline worker) finds it.
        let seq = self.begin_opening(None);
        let (st, rel, id) = (self.st.clone(), target.rel_path.clone(), target.id.clone());
        let late = match service::send_read(&self.st, Op::OpenNote, self.st.timeouts.draft, move || service::read_note_logic(&st, &rel, &id)) {
            Ok(late) => late,
            Err(e) => {
                self.forget_opening();
                note.raise(&e);
                note.flush_notices();
                return false;
            }
        };
        self.when_stalled(seq, Op::OpenNote, late.arrived());
        let (hop, asked) = (self.hop.borrow().clone(), target.clone());
        late.then(move |r| hop(Box::new(move |n: &NavCtl| n.read_landed(seq, asked, title, created, r))));
        self.opening_is(seq) || matches!(self.nav.borrow().top(), Level::Note(n) if n.target.id == target.id)
    }

    /// The read of open `seq`, the note `target` (`open_note`), landed with `r`: while that open is still the one asked
    /// for, from where it was asked (`take_opening`), the note level is pushed with it (`push_note`,
    /// `NoteCtl::enter_read`), or, for a read that failed, its line is raised on the list, as an open that failed always
    /// raised it. Otherwise it's dropped. Never call under a nav borrow.
    fn read_landed(&self, seq: u64, target: NoteRefDto, title: String, created: Option<String>, r: Result<NoteRead, AppError>) {
        if !self.take_opening(seq) {
            return log::info!("a note's read landed after its open was left: dropped");
        }
        match r {
            Ok(read) => {
                self.push_note(Mode::Edit, target, title, created, None, Entry::Read(read));
            }
            Err(e) => {
                if let Some(note) = self.note_ctl() {
                    note.raise(&e);
                    note.flush_notices();
                }
            }
        }
    }

    /// Pushes a note level and hands the editor to the note view (it parks the compose text), which shows `entry`;
    /// `fill` presets the level (a restored edit draft). Opened, the host is told (`set_on_opened`). Should the note view
    /// not take it, the view steps back.
    fn push_note(&self, mode: Mode, target: NoteRefDto, title: String, created: Option<String>, fill: Option<Fill>, entry: Entry) -> bool {
        let Some(note) = self.note_ctl() else { return false };
        let Some(ui) = self.ui.upgrade() else { return false };
        if matches!(self.nav.borrow().top(), Level::Note(_)) {
            self.leave_note();
        }
        let rel = target.rel_path.clone();
        let parked = ui.get_text().to_string();
        self.glide_base();
        if matches!(self.nav.borrow().top(), Level::Compose | Level::History) {
            self.history.cover();
        }
        self.nav.borrow_mut().open_note(mode, target, title, created);
        let ok = {
            let mut nav = self.nav.borrow_mut();
            let n = nav.note_mut().expect("just pushed");
            if let Some(f) = fill {
                n.base_hash = f.base_hash;
                n.loaded = f.loaded;
                n.conflict = f.conflict;
                n.editable = f.editable;
                n.stamp = f.stamp;
            }
            match entry {
                Entry::Nothing => note.enter_with(n, parked, String::new()),
                Entry::Draft(text) => note.enter_with(n, parked, text),
                Entry::Read(read) => note.enter_read(n, parked, read),
            }
        };
        if !ok {
            self.nav.borrow_mut().back();
            if matches!(self.nav.borrow().top(), Level::Compose | Level::History) {
                self.history.uncover();
            }
        }
        self.set_view();
        if !ok {
            self.landed();
        }
        note.flush_notices(); // after the nav borrow: the notifier may read the stack
        if ok {
            let f = self.opened.borrow().clone();
            f(&rel);
        }
        ok
    }

    /// Restores an edit or append draft (`restorePlan`): the note opens with the draft's text. `None` when the draft
    /// is a new-note draft (or unknown, or a note is already open): the caller restores it into Compose. The caller has
    /// written the compose text as the current draft first: the restore sets it aside as an entry, which the note view
    /// discards when it hands the text back (`NoteCtl::set_aside`).
    ///
    /// The note's read (its stand-in check too: `service::read_note_logic`) goes to the I/O worker, and nothing waits
    /// for it, as `open_note`'s: `Pending`. It lands as one open (`opening`): forgotten meanwhile, or the editor holding
    /// other text than as it was asked (typed in Compose meanwhile), it's dropped, and the draft stays in the list;
    /// otherwise the draft is restored with it (`restore_read`), and where it landed goes to `set_on_restored`. Not
    /// landed by `timeouts.draft`, the line says the notes folder isn't responding; refused as it is sent, it says so at
    /// once, and it's `Refused`. A read that lands as it is sent (a test rig's inline worker) restores at once: its
    /// landing is returned.
    pub fn open_draft(&self, id: &str) -> Option<Landing> {
        let note = self.note_ctl()?;
        if matches!(self.nav.borrow().top(), Level::Note(_)) {
            return None;
        }
        let listed = service::list_drafts_logic(&self.st).ok()?.into_iter().find(|d| d.id == id)?;
        let target = listed.target.clone().filter(|_| listed.mode != DraftMode::New)?;
        let ulid = ulid::Ulid::from_string(id).ok()?;
        self.forget_opening(); // another open is asked
        let seq = self.begin_opening(Some(self.editor_text()));
        let (st, rel, tid) = (self.st.clone(), target.rel_path.clone(), target.id.clone());
        let late = match service::send_read(&self.st, Op::RestoreDraft, self.st.timeouts.draft, move || service::read_note_logic(&st, &rel, &tid)) {
            Ok(late) => late,
            Err(e) => {
                self.forget_opening();
                note.raise(&e);
                note.flush_notices();
                return Some(Landing::Refused);
            }
        };
        self.when_stalled(seq, Op::RestoreDraft, late.arrived());
        let hop = self.hop.borrow().clone();
        *self.landed_here.borrow_mut() = Some(None);
        late.then(move |r| hop(Box::new(move |n: &NavCtl| n.draft_read_landed(seq, ulid, target, r))));
        Some(self.landed_here.take().flatten().unwrap_or(Landing::Pending))
    }

    /// The read of open `seq`, a restore of draft `id` for the note `target` (`open_draft`), landed with `r`: while that
    /// open is still the one asked for (`take_opening`), the draft is restored with it (`restore_read`), and where it
    /// landed goes back to `open_draft` when it is still sending, else to `set_on_restored`. Otherwise it's dropped: the
    /// draft stays in the list. Never call under a nav borrow.
    fn draft_read_landed(&self, seq: u64, id: ulid::Ulid, target: NoteRefDto, r: Result<NoteRead, AppError>) {
        if !self.take_opening(seq) {
            return log::info!("a draft's note read landed after its restore was left: dropped, the draft stays in the list");
        }
        let landing = self.restore_read(id, target, r);
        if let Some(here) = self.landed_here.borrow_mut().as_mut() {
            *here = Some(landing);
            return;
        }
        let f = self.restored.borrow().clone();
        f(landing);
    }

    /// Restores draft `id` for the note `target`, whose read gave `r` (`open_draft`). A note still in the cloud is
    /// never read: the fetch worker is asked for it (`Why::Open`), the line says it's downloading, and it's `Refused`,
    /// until the note is here. A note that couldn't be read (a deleted one restores into Compose; the notes folder may
    /// not have answered), or a draft the drafts folder refused to restore, is `Refused` too: the line says why, and the
    /// draft stays in the list.
    fn restore_read(&self, id: ulid::Ulid, target: NoteRefDto, r: Result<NoteRead, AppError>) -> Landing {
        let Some(note) = self.note_ctl() else { return Landing::Refused };
        let refused = |e: AppError| {
            note.raise(&e);
            note.flush_notices();
            Landing::Refused
        };
        let opened = match r {
            Ok(NoteRead::Read(o)) => Some(o),
            Ok(NoteRead::InCloud) => {
                if let Some(f) = self.st.fetch_jobs.get() {
                    f.want(notrino_core::links::from_slash_path(&target.rel_path), Why::Open);
                }
                note.notify(Notice::Degraded(DOWNLOADING.into()));
                note.flush_notices();
                return Landing::Refused;
            }
            Err(e) if e.cause == Cause::Gone => None,
            Err(e) if e.op == Op::RestoreDraft => return refused(e),
            Err(e) => return refused(AppError::new(Op::RestoreDraft, e.cause).because(e)),
        };
        let d = match service::take_draft_logic(&self.st, id, chrono::Local::now().fixed_offset()) {
            Ok(Some(d)) => d,
            Ok(None) => return Landing::Refused, // gone meanwhile: nothing to restore, nothing to say
            Err(e) => return refused(e),
        };
        // Only a new note's draft holds pictures (compose's chips): an edit's or an append's never does, so the restore,
        // which took the draft (and its folder) away, drops none.
        debug_assert!(d.pictures.is_empty(), "a draft for an edit or an append holds pictures");
        let set_aside = d.set_aside.as_deref().and_then(|s| ulid::Ulid::from_string(s).ok());
        let (ok, shot) = match (d.mode, opened) {
            (DraftMode::Append, o) => {
                let (title, created) = match &o {
                    Some(o) => (o.note.first_line.clone(), Some(o.note.created.clone())),
                    None => (d.text.lines().next().unwrap_or_default().to_string(), None),
                };
                (self.push_note(Mode::Append, target, title, created, None, Entry::Draft(d.text.clone())), d.screenshot)
            }
            (_, Some(o)) => {
                // No base hash, or a different one: the note may have changed, so never re-base silently.
                let conflict = d.base_hash.is_none() || d.base_hash.as_deref() != Some(o.base_hash.as_str());
                let loaded = (!conflict).then(|| o.body.clone());
                let stamp = loaded.as_ref().map(|_| o.stamp);
                let fill = Fill { base_hash: d.base_hash.clone().or(Some(o.base_hash.clone())), loaded, conflict, editable: o.editable, stamp };
                let tgt = NoteRefDto { id: target.id, rel_path: o.note.rel_path.clone() };
                (self.push_note(Mode::Edit, tgt, o.note.first_line.clone(), Some(o.note.created.clone()), Some(fill), Entry::Draft(d.text.clone())), None)
            }
            (_, None) => {
                // The note is gone: the draft's text goes to Compose. Busy compose text is in the list already: the
                // restore set it aside.
                note.set_editor_text(&d.text);
                note.notify(Notice::Degraded(TARGET_GONE.into()));
                note.flush_notices();
                return Landing::Compose(d.screenshot);
            }
        };
        if !ok {
            return Landing::Refused;
        }
        note.set_aside(set_aside);
        Landing::Note(shot)
    }

    /// Where the panel is: how many levels, and which is on top (`top_view`).
    fn here(&self) -> (usize, i32) {
        (self.levels(), self.top_view())
    }

    /// The row selected where the panel is: over search, the hit's note id; over the history list, its row's key; none
    /// elsewhere, or with nothing selected.
    fn selected_row(&self) -> Option<String> {
        match self.top_view() {
            1 => self.history.selected_key(),
            2 => self.search_ctl().and_then(|s| s.selected_row()).map(|(t, _, _)| t.id),
            _ => None,
        }
    }

    /// An open is asked, from here and the row selected here (a restore's with the editor `text` as it is): it's the one
    /// whose read lands (`opening`). Its number.
    fn begin_opening(&self, text: Option<String>) -> u64 {
        let seq = self.opens.get() + 1;
        self.opens.set(seq);
        *self.opening.borrow_mut() = Some(Opening { seq, from: self.here(), row: self.selected_row(), text });
        seq
    }

    /// What the editor holds: Compose's text, unless a note is on top.
    fn editor_text(&self) -> String {
        self.ui.upgrade().map(|ui| ui.get_text().to_string()).unwrap_or_default()
    }

    /// The open whose read is out is forgotten: its read is dropped as it lands.
    fn forget_opening(&self) {
        self.opening.borrow_mut().take();
    }

    /// Open `seq` is still the one asked for.
    fn opening_is(&self, seq: u64) -> bool {
        self.opening.borrow().as_ref().is_some_and(|o| o.seq == seq)
    }

    /// Open `seq` landed: true, and it's out no more, when it is still the one asked for, the panel still where it was
    /// asked from, the row selected there still the one selected as it was asked (a click, or a search run again as its
    /// query changed, may have moved it since), and for a restore, the editor still holding the text it held then.
    fn take_opening(&self, seq: u64) -> bool {
        let here = |o: &Opening| o.from == self.here() && o.row == self.selected_row() && o.text.as_ref().is_none_or(|t| *t == self.editor_text());
        let still = self.opening.borrow().as_ref().is_some_and(|o| o.seq == seq && here(o));
        if still {
            self.forget_opening();
        }
        still
    }

    /// Open `seq`'s read, sent as `arrived` tells: not landed by `timeouts.draft`, while it is still the one asked for,
    /// the list says the notes folder isn't responding (`op`'s stalled line).
    fn when_stalled(&self, seq: u64, op: Op, arrived: Arrived) {
        let (me, root, limit) = (self.me.clone(), self.st.store.root().to_path_buf(), self.st.timeouts.draft);
        service::when_stalled(arrived, limit, move || {
            let Some(n) = me.upgrade().filter(|n| n.opening_is(seq)) else { return };
            if let Some(note) = n.note_ctl() {
                note.raise(&service::stalled(op, root, Some(limit)));
                note.flush_notices();
            }
        });
    }

    /// One level up (Esc, the ← Back control, the Search button when search is on): popup first.
    fn back(&self) {
        let was_search = matches!(self.nav.borrow().top(), Level::Search { .. });
        if self.nav.borrow().popup == Popup::None {
            self.leave_note(); // a no-op unless the top is a note
        }
        let r = self.nav.borrow_mut().back();
        if was_search && matches!(r, Back::Popped(_)) {
            self.leave_search();
        }
        if matches!(r, Back::Popped(Level::Note(_))) {
            self.glide_base();
        }
        if matches!(r, Back::Popped(_)) && matches!(self.nav.borrow().top(), Level::Compose | Level::History) {
            self.history.uncover();
        }
        self.set_view();
        self.landed();
    }

    /// ⌘N: back to a bare Compose with the drawer shut; an open note is left first (drafts kept, compose text back).
    fn new_note(&self) {
        if self.leave_top(true).is_some() {
            self.glide_base();
        }
        self.to_bare_compose();
    }

    /// The note open in edit mode on top (the one Delete deletes); `None` for any other level, an append
    /// included.
    pub fn trashable(&self) -> Option<NoteLevel> {
        match self.nav.borrow().top() {
            Level::Note(n) if n.mode == Mode::Edit => Some(n.clone()),
            _ => None,
        }
    }

    /// Delete: the note open in edit mode on top is left without its drafts (its typing goes with it), then the
    /// panel lands on a bare Compose as ⌘N does. The level it left; `None`, and nothing changes, when no note is open in
    /// edit mode (or there is no note view). Never call under a nav borrow.
    pub fn leave_for_trash(&self) -> Option<NoteLevel> {
        self.trashable()?;
        let lvl = self.leave_top(false)?;
        self.glide_base();
        self.to_bare_compose();
        Some(lvl)
    }

    /// Tests: the note on top's `fetch` becomes `fetch` (its text still downloading, or failed to), as a note opened
    /// from the cloud has it.
    #[cfg(test)]
    pub(crate) fn set_note_fetch(&self, fetch: Option<crate::panel::stack::Fetch>) {
        let note = self.note_ctl();
        if let Some(n) = self.nav.borrow_mut().note_mut() {
            n.fetch = fetch;
            if let Some(note) = note {
                note.publish(Some(n));
            }
        }
    }

    /// With no note open any more: search is left, everything pops to Compose, the drawer shuts.
    fn to_bare_compose(&self) {
        if self.has_search_level() {
            self.leave_search();
        }
        self.nav.borrow_mut().reset();
        self.history.on_saved(); // closes and frees the list at once, covered or not
        self.set_view();
        self.landed();
    }
}

/// What opens a web address in the note being read: the browser.
#[cfg(not(test))]
fn default_url_hook() -> UrlHook {
    Rc::new(crate::platform::open_url)
}

/// In tests, no web address opens in the browser: a test that follows one sets its own hook (`NavCtl::set_url_hook`).
#[cfg(test)]
fn default_url_hook() -> UrlHook {
    Rc::new(|url| panic!("a test opened {url:?} with no url hook set"))
}

/// The router's hop until the app sets one (`NavCtl::set_hop`): a read that lands with nowhere to go is only logged.
#[cfg(not(test))]
fn default_hop(_: &RcWeak<NavCtl>) -> NavHop {
    Arc::new(|_| log::debug!("a note's read landed with nowhere to go"))
}

/// The router's hop in tests that make it without the app: a read that lands where it was sent (a test rig's inline
/// worker) lands at once, here; one from the I/O worker's thread waits in a queue no test runs.
#[cfg(test)]
fn default_hop(me: &RcWeak<NavCtl>) -> NavHop {
    let me = me.clone();
    let hop = crate::io_worker::TestHop::new(move |d: NavDelivery| {
        if let Some(n) = me.upgrade() {
            d(&n);
        }
    });
    Arc::new(move |d| hop.push(d))
}

#[cfg(test)]
mod tests;
