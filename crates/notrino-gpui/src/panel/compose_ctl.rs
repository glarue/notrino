//! The compose controller: the new note's text as the Slint app's panel controller keeps it, with no GPUI in it.
//! Typing autosaves the text as the current draft 300 ms after the last key (`edited`, then the tick); before a hide it
//! is written where the hide can't lose it (`release`); the hide keeps it as a dismissed draft and says so on the
//! menu-bar icon (`hidden`); Quit writes what is still due (`flush_drafts`). ⌘↩ sends the text to the I/O worker and
//! lets the panel go at once (`save`); the save lands later, through the loop (`land_came_back`), and says how it went.
//! A draft reopened into the box can be discarded (`discard`): it waits for the line's Undo for `UNDO_DELETE_MS`, and
//! the wait over, a hide or Quit deletes it (`commit_waiting`).
//! 📷, ⇧⌘S and the screenshot shortcut capture a screenshot off this thread (`ShotRunner`); it lands on the chip, unless a
//! save claimed it meanwhile (`start_capture`). Each show takes the screen in the background and looks up the app that
//! had the keyboard (`shown`). Screenshots are the Mac's alone.
//! Notices go to the footer's line while the panel shows, and to the icon while it is hidden (`notify`). The view hands
//! it the editor's text (`Editor::text`, which never holds what is being composed), and loads the text it gives back
//! (`take_load`).
use std::cell::{Cell, Ref, RefCell};
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, FixedOffset, NaiveDate};
use notrino_app::appstate::AppState;
use notrino_app::attach::{self, Incoming};
use notrino_app::capture::{self, Asked};
use notrino_app::error::{self, AppError, Notice, Op};
use notrino_app::io_worker::Arrived;
use notrino_app::panel::compose::{Compose, PanelTrash, Pending};
use notrino_app::panel::discard::{self, Discarded};
use notrino_app::panel::route::{self, PickedFor, PicturesTo, Top};
use notrino_app::platform::{self, CaptureError, ScreenCapture};
use notrino_app::service::{self, Kept, Saved, Sent, ShotDto};
use notrino_app::uiloop::{TimerGuard, Ui};
use notrino_app::{toast, trash_wait};
use notrino_core::note::AppContext;
use notrino_core::store::PictureSource;

/// How often the tick runs while something is due (`Compose::needs_tick`): the autosave, a timed line's end, or a
/// discard's.
const TICK: Duration = Duration::from_millis(100);

/// Screenshots are the Mac's alone. Elsewhere the screenshot shortcut, auto-screenshot and a show's precapture start
/// none, so none fails to (the Windows screen answers each with "not supported").
const SHOTS: bool = cfg!(target_os = "macos");

/// The icon's pinned line, or none (`Hooks::pin`).
pub type Pin = Rc<dyn Fn(Option<&str>)>;

/// Where the controller reaches out of itself.
pub struct Hooks {
    /// The view draws again, and takes `take_load`. Called inside the view's own updates too.
    pub redraw: Rc<dyn Fn()>,
    /// A notice on the menu-bar icon (`Toaster::show`).
    pub to_icon: Rc<dyn Fn(&Notice)>,
    /// The icon's pinned line (`Toaster::pin`): drafts waiting in memory, until they are written.
    pub pin: Pin,
    /// The updater's line, once (`UpdateCtl::take_ready_hint`).
    pub ready_hint: Rc<dyn Fn() -> Option<String>>,
}

/// What a save asks of the shell (`set_save_hooks`): `gate(true)` as it begins and `gate(false)` once it went
/// (`Shell::begin_save`, and `Shell::end_save`, which hides for a click-away that came meanwhile); then `saved` when the
/// panel lets go of its text (`Input::Saved { keep_open: false }`, which hides it). Until they are set a save asks
/// nothing.
#[derive(Clone)]
pub struct SaveHooks {
    pub gate: Rc<dyn Fn(bool)>,
    pub saved: Rc<dyn Fn()>,
}

impl Default for SaveHooks {
    fn default() -> Self {
        SaveHooks { gate: Rc::new(|_| {}), saved: Rc::new(|| {}) }
    }
}

/// What a capture's result does (`ComposeCtl::shot_landed`). It may be carried to another thread, but it does its part
/// only on the controller's own: anywhere else it finds no controller, and does nothing.
pub type ShotLand = Box<dyn FnOnce(Result<ShotDto, CaptureError>) + Send>;

/// Runs one capture of the screenshot compose asked for, off the UI thread, and hands its result to the `ShotLand` on
/// the UI thread. `retake`: a new one, not the pending one. The `Asked` is shared with a save that may claim the capture
/// meanwhile (`Compose::claim_capture`), so the capture must go through it (`Shots::capture_asked`). The app's is
/// `screen_shots`; a test's takes a fake screen.
pub type ShotRunner = Rc<dyn Fn(Arc<Asked>, bool, ShotLand)>;

/// The app's `ShotRunner`: each capture on a thread of its own (it can take seconds), from the screen
/// (`service::capture_asked_logic`), its result back through the loop.
pub fn screen_shots(st: Arc<AppState>, ui: Ui) -> ShotRunner {
    Rc::new(move |asked: Arc<Asked>, retake, land: ShotLand| {
        let (st, ui) = (st.clone(), ui.clone());
        std::thread::spawn(move || {
            let r = service::capture_asked_logic(&st, &asked, retake, chrono::Local::now().fixed_offset());
            ui.post(Box::new(move || land(r)));
        });
    })
}

/// One of a show's jobs, for a thread other than the UI's.
pub type Job = Box<dyn FnOnce() + Send>;

/// Each show's work off the UI thread (`ComposeCtl::shown`), as the Slint app's `spawn_show_hooks` has it. The app's is
/// `show_hooks`; a test's has a fake screen and a fake lookup, and holds each job until it runs it.
pub struct ShowHooks {
    /// The screen a show's precapture takes.
    pub screen: Arc<dyn ScreenCapture>,
    /// The app with this pid, for the saved note's `app_context:`.
    pub app_context: Arc<dyn Fn(i32) -> Option<AppContext> + Send + Sync>,
    /// Runs a job off the UI thread.
    pub spawn: Rc<dyn Fn(Job)>,
}

/// The app's `ShowHooks`: the platform's screen (`st.capturer`) and lookup (`platform::app_context`), each job on a
/// thread of its own.
pub fn show_hooks(st: &AppState) -> ShowHooks {
    ShowHooks {
        screen: st.capturer.clone(),
        app_context: Arc::new(platform::app_context),
        spawn: Rc::new(|job| {
            std::thread::spawn(job);
        }),
    }
}

/// A save of the panel's that came back on the I/O worker's thread: its number, the text and pictures it saved, and how
/// it went. It waits for `land_came_back`.
type CameBack = (u64, String, Vec<PictureSource>, Result<Saved, AppError>);

thread_local! {
    /// The controllers on this thread (the app's one, on the UI thread), by number: where what comes back through the
    /// loop lands (`draft_report`, a save's result, `notes_hook`).
    static LIVE: RefCell<Vec<(u64, Weak<ComposeCtl>)>> = const { RefCell::new(Vec::new()) };
}

static IDS: AtomicU64 = AtomicU64::new(0);

/// Controller `id`, if it is on this thread and still there.
fn live(id: u64) -> Option<Rc<ComposeCtl>> {
    LIVE.with(|l| l.borrow().iter().find(|(n, _)| *n == id).and_then(|(_, c)| c.upgrade()))
}

pub struct ComposeCtl {
    st: Arc<AppState>,
    ui: Ui,
    hooks: Hooks,
    compose: RefCell<Compose>,
    top: Cell<Top>,
    /// The panel shows: a notice goes to its line, not to the icon.
    visible: Cell<bool>,
    /// The tick while it runs (`kick`); dropping it stops it.
    tick: RefCell<Option<TimerGuard>>,
    /// Text for the editor, until the view takes it (`take_load`).
    load: RefCell<Option<String>>,
    /// Whether drafts waited in memory at the last `sync_waiting`; `None` before the first.
    waiting_shown: Cell<Option<bool>>,
    save_hooks: RefCell<SaveHooks>,
    /// The saves that came back and haven't landed yet, oldest first.
    came_back: Arc<Mutex<Vec<CameBack>>>,
    /// The time a save is given, when a test fixes it (`set_now`).
    clock: Cell<Option<DateTime<FixedOffset>>>,
    /// The notes changed since the view last asked (`take_notes_changed`).
    notes_new: Cell<bool>,
    /// Runs the screenshots (`set_shot_runner`). Until the app gives its own, none is taken.
    shot_runner: RefCell<ShotRunner>,
    /// What each show starts off this thread (`set_show_hooks`). Until the app gives its own, nothing.
    show_hooks: RefCell<Option<ShowHooks>>,
    /// The shows so far.
    shows: Cell<u64>,
    /// The show up now, 0 while hidden: a show's job that starts after it ended does nothing.
    live_show: Arc<AtomicU64>,
    me: Weak<ComposeCtl>,
    id: u64,
}

impl ComposeCtl {
    /// Hidden, blank, with nothing due.
    pub fn new(st: Arc<AppState>, ui: Ui, hooks: Hooks) -> Rc<Self> {
        let id = IDS.fetch_add(1, Ordering::Relaxed);
        let none_taken = ui.clone();
        let ctl = Rc::new_cyclic(|me| ComposeCtl {
            st,
            ui,
            hooks,
            compose: RefCell::new(Compose::default()),
            top: Cell::new(Top::Compose),
            visible: Cell::new(false),
            tick: RefCell::new(None),
            load: RefCell::new(None),
            waiting_shown: Cell::new(None),
            save_hooks: RefCell::default(),
            came_back: Arc::default(),
            clock: Cell::new(None),
            notes_new: Cell::new(false),
            shot_runner: RefCell::new(Rc::new(move |_, _, land: ShotLand| {
                log::warn!("a screenshot was asked for before the app gave what takes them");
                none_taken.post(Box::new(move || land(Err(CaptureError::Unsupported))));
            })),
            show_hooks: RefCell::new(None),
            shows: Cell::new(0),
            live_show: Arc::default(),
            me: me.clone(),
            id,
        });
        LIVE.with(|l| {
            let mut l = l.borrow_mut();
            l.retain(|(_, c)| c.strong_count() > 0);
            l.push((id, Rc::downgrade(&ctl)));
        });
        ctl
    }

    pub fn compose(&self) -> Ref<'_, Compose> {
        self.compose.borrow()
    }

    /// What is on top in the panel: always the new note in this phase.
    pub fn top(&self) -> Top {
        self.top.get()
    }

    pub fn set_top(&self, t: Top) {
        self.top.set(t);
    }

    pub fn visible(&self) -> bool {
        self.visible.get()
    }

    /// A new show: blank, or the text a dismissal the drafts folder refused kept (`Compose::reset_for_show`), which
    /// `take_load` gives. An update ready since the last show says so, once, for its time; never over another line
    /// (a blocked one stays up until it clears): it waits, untaken, for a show with none. With auto-screenshot on
    /// (`screenshot_default`) and none attached, one is captured as 📷 would, on the Mac.
    pub fn fresh_show(&self) {
        self.visible.set(true);
        self.top.set(Top::Compose);
        self.compose.borrow_mut().reset_for_show(&self.st);
        let clear = self.compose.borrow().line().is_none();
        if let Some(line) = clear.then(|| (self.hooks.ready_hint)()).flatten() {
            self.compose.borrow_mut().notify(Notice::Ready(line), self.ui.now());
        }
        self.sync_waiting(); // a retained text written again may have retried them
        self.stop_tick();
        self.set_load();
        self.render();
        self.kick(); // the ready line's end
        if SHOTS && self.compose.borrow().auto_shot_wanted() {
            self.start_capture(false);
        }
    }

    /// The window is up, and `front` is the pid of the app that had the keyboard before it: the show's work off this
    /// thread starts, as the Slint app's `spawn_show_hooks` does. A precapture takes the screen as it is now
    /// (`capture::precapture`: with `precapture` on and Screen Recording allowed already), so 📷 attaches it at once;
    /// none when a screenshot came back with the draft, the one pending. The app is looked up for the note's
    /// `app_context:`. Each is dropped if the show ended first.
    pub fn shown(&self, front: Option<i32>) {
        let gen = self.shows.get() + 1;
        self.shows.set(gen);
        self.live_show.store(gen, Ordering::SeqCst);
        let shot_gen = self.st.show_ctx_begin(gen);
        let hooks = self.show_hooks.borrow();
        let Some(h) = hooks.as_ref() else { return };
        let attached = self.compose.borrow().shot.is_some();
        if SHOTS && !attached {
            let (st, screen, live) = (self.st.clone(), h.screen.clone(), self.live_show.clone());
            (h.spawn)(Box::new(move || {
                if live.load(Ordering::SeqCst) == gen {
                    capture::precapture(&st.shots, &*screen, st.settings.get().precapture, shot_gen, chrono::Local::now().fixed_offset());
                }
            }));
        }
        if let Some(pid) = front {
            let (st, lookup) = (self.st.clone(), h.app_context.clone());
            (h.spawn)(Box::new(move || {
                if let Some(ctx) = lookup(pid) {
                    st.show_ctx.set(gen, ctx); // dropped if the show ended or another began
                }
            }));
        }
    }

    /// What each show starts off this thread from here on.
    pub fn set_show_hooks(&self, h: ShowHooks) {
        *self.show_hooks.borrow_mut() = Some(h);
    }

    /// The editor's committed text changed to `text`: the autosave is due 300 ms from now (`Compose::on_edit`).
    pub fn edited(&self, text: &str) {
        self.compose.borrow_mut().on_edit(text, self.ui.now());
        self.render();
        self.kick();
    }

    /// Before a hide (`Host::release`): `text` is the current draft now, due or not (`Compose::release`). False when it
    /// could be written nowhere: its line is up, and the panel stays with the text in its editor. Drafts waiting in
    /// memory never keep the panel up: the icon warns of them (`sync_waiting`).
    pub fn release(&self, text: &str) -> bool {
        self.compose.borrow_mut().text = text.to_string();
        let kept = self.compose.borrow_mut().release(&self.st);
        self.sync_waiting();
        self.render();
        kept
    }

    /// The window is gone, with `text` in its editor: from here on a timed notice goes to the icon. A discard waiting for
    /// its Undo is deleted first (`commit_waiting`), before anything is kept as a draft, as the Slint app's `Ctl::hidden`
    /// has it. The text becomes a dismissed draft (`Compose::dismiss`), which the icon says (`DRAFT_KEPT`) unless a save
    /// of the panel's that is still out may still write it all (`Compose::kept_for_its_save`). A dismissal the drafts
    /// folder refused raises its draft line, seen with the text at the next show; `take_load` gives the text meanwhile,
    /// as the Slint app's hidden editor keeps it. The show's screenshot and context go.
    pub fn hidden(&self, text: &str) {
        self.visible.set(false);
        self.live_show.store(0, Ordering::SeqCst);
        self.commit_waiting();
        self.top.set(Top::Compose);
        self.compose.borrow_mut().text = text.to_string();
        let d = self.compose.borrow_mut().dismiss(&self.st);
        if matches!(d.kept, Kept::Folder) {
            if d.entry.is_some_and(|id| !self.compose.borrow().kept_for_its_save(id)) {
                self.notify_hidden(Notice::Success(toast::DRAFT_KEPT.into()));
            }
        } else {
            let line = self.compose.borrow().retained.as_ref().map(|r| r.line.clone());
            if let Some(line) = line {
                self.notify(line);
            }
        }
        self.stop_tick();
        self.sync_waiting();
        self.st.shots.clear();
        self.st.show_ctx.clear();
        self.set_load();
        self.render();
    }

    /// Raises `n` where the policy puts it. While the panel shows, everything goes into its footer line; while it is
    /// hidden, a success or degraded notice goes to the icon, and a blocked one still goes into the footer, to be seen
    /// at the next show. Each but a success is logged.
    pub fn notify(&self, n: Notice) {
        log_notice(&n);
        if !self.visible.get() && matches!(n, Notice::Success(_) | Notice::Saved | Notice::Degraded(_)) {
            return (self.hooks.to_icon)(&n);
        }
        self.compose.borrow_mut().notify(n, self.ui.now());
        self.render();
        self.kick();
    }

    /// The update isn't ready any more: the footer's line for it ends, if it is up.
    pub fn end_ready_hint(&self) {
        let ended = self.compose.borrow_mut().end_ready_hint();
        if ended {
            self.render();
        }
    }

    /// ⌥⌘Z, ↺, the ⋯ menu's row, and ⌘Z over a box that holds nothing, with `text` in the editor: the Slint app's
    /// `Ctl::restore_draft` with no id, the new note's part. Into a box that holds nothing while a discard waits for its
    /// Undo, it is that Undo (`undo_discard`): the draft just discarded comes back. Otherwise the newest draft of a new
    /// note comes back (call 2: never one with a note of its own, which stays listed), and a discard waiting keeps
    /// waiting (`restore_draft`). True when a draft came back: `take_load` gives its text.
    pub fn restore(self: &Rc<Self>, text: &str) -> bool {
        self.compose.borrow_mut().text = text.to_string();
        let blank = !self.compose.borrow().can_save();
        if let Some(back) = blank.then(|| self.undo_discard()).flatten() {
            self.render();
            return back;
        }
        let newest = service::list_drafts_logic(&self.st).ok().and_then(|v| v.into_iter().find(|d| d.target.is_none()));
        self.restore_draft(newest.map(|d| d.id))
    }

    /// The draft `id` (none: there is none of a new note's) into the box as the text in it now (`Compose::text`) allows.
    /// The text is written as the current draft first (`Compose::ready_to_restore`); refused there, nothing is restored
    /// and the line says why. Over text the refusal's line says to clear it (`Compose::restore_draft`). True when it
    /// came back: `take_load` gives its text.
    fn restore_draft(&self, id: Option<String>) -> bool {
        if id.is_some() {
            let ready = self.compose.borrow_mut().ready_to_restore(&self.st);
            self.sync_waiting(); // the write retried them
            if !ready {
                self.render();
                self.kick();
                return false;
            }
        }
        let blank = self.compose.borrow().text.trim().is_empty();
        let restored = match id.as_deref() {
            Some(id) => self.compose.borrow_mut().restore_draft(&self.st, Some(id)),
            // With none of its own, text in the box still gets the refusal's line, which comes before any list.
            None if !blank => self.compose.borrow_mut().restore_draft(&self.st, None),
            None => false,
        };
        if restored {
            *self.load.borrow_mut() = Some(self.compose.borrow().text.clone());
        }
        self.render();
        self.kick();
        restored
    }

    /// The drafts are listed again (`Compose::refresh_drafts`): before the ⋯ menu opens, so its Restore row is right.
    pub fn refresh_drafts(&self) {
        self.compose.borrow_mut().refresh_drafts(&self.st);
        self.render();
    }

    /// Discard applies now: the box holds a draft reopened from the list, with compose on top (`route::discard_shown`).
    pub fn discard_shown(&self) -> bool {
        route::discard_shown(self.top(), self.compose.borrow().discardable())
    }

    /// What the prompt asks with `text` in the editor: the draft named by its first line in full, "the draft" when it
    /// has no text (`trash_wait::discard_question`). None when discard doesn't apply (`discard_shown`).
    pub fn discard_question(&self, text: &str) -> Option<String> {
        self.compose.borrow_mut().text = text.to_string();
        self.discard_shown().then(|| trash_wait::discard_question(text))
    }

    /// The prompt's yes, with `text` in the editor: the Slint app's `Ctl::discard_draft`. Nothing unless it applies
    /// (`discard_shown`). The box is parked first and empties (`panel::discard::discard`; `take_load` gives ""); once it
    /// is, a discard still waiting is deleted, and this one waits for its Undo until `UNDO_DELETE_MS` from now, its line
    /// naming the draft (`Discarded "<name>"`, with Undo). A park the drafts folder refuses changes nothing: the box
    /// keeps the draft, the red line says so, and a discard waiting still waits, with its Undo.
    pub fn discard(self: &Rc<Self>, text: &str) {
        self.compose.borrow_mut().text = text.to_string();
        if !self.discard_shown() {
            return;
        }
        let done = discard::discard(&mut self.compose.borrow_mut(), &self.st);
        match done {
            Discarded::Parked { replaced, waiting } => {
                if let Some(t) = replaced {
                    self.commit(t);
                }
                let replaced = waiting.start(&mut self.compose.borrow_mut());
                if let Some(t) = replaced {
                    self.commit(t); // none: it was taken above
                }
                *self.load.borrow_mut() = Some(String::new());
            }
            Discarded::Nothing => {}
            Discarded::Refused(n) => self.notify(n),
        }
        self.render();
        self.kick();
    }

    /// The line's Undo, with `text` in the editor: the discard waiting is taken with its line, and its draft is listed
    /// again (`undo_discard`): back in the box if the box holds nothing, else a row of the list. Nothing when none waits.
    pub fn undo_line(self: &Rc<Self>, text: &str) {
        self.compose.borrow_mut().text = text.to_string();
        if self.undo_discard().is_some() {
            self.render();
        }
    }

    /// The discard waiting for its Undo, undone, as the Slint app's `Ctl::undo_discard`: it is taken with its line, and
    /// its entry is listed again, then restored into the box as a restore does (its pictures and screenshot with it)
    /// when the box holds nothing and no note is on top. Otherwise it stays a row in the list, and what was typed stays.
    /// Whether it went back into the box; `None`, and nothing done, when no discard waits.
    fn undo_discard(&self) -> Option<bool> {
        let id = discard::take(&mut self.compose.borrow_mut())?;
        discard::relist(&mut self.compose.borrow_mut(), &self.st, id);
        let empty = !matches!(self.top(), Top::Note { .. }) && !self.compose.borrow().can_save();
        Some(empty && self.restore_draft(Some(id.to_string())))
    }

    /// A hide or Quit: the discard waiting for its Undo is deleted now, its pictures and screenshot with it, here on
    /// this thread (`panel::discard::commit`: drafts are this computer's; nothing waits on the notes folder). Its line
    /// goes. Nothing when none waits.
    pub fn commit_waiting(&self) {
        let Some(id) = discard::take(&mut self.compose.borrow_mut()) else { return };
        discard::commit(&mut self.compose.borrow_mut(), &self.st, id);
        self.render();
    }

    /// Deletes what waited for its Undo, its line taken already: a discard's draft, as `commit_waiting` does.
    fn commit(&self, t: PanelTrash) {
        match t.what {
            Pending::Draft { id } => discard::commit(&mut self.compose.borrow_mut(), &self.st, id),
            // A note's delete is 2b's: nothing here starts one.
            Pending::Note { .. } => log::warn!("a note's delete waited in the panel, which has no note view to delete from"),
        }
    }

    /// What runs the screenshots from here on.
    pub fn set_shot_runner(&self, r: ShotRunner) {
        *self.shot_runner.borrow_mut() = r;
    }

    /// 📷, ⇧⌘S and the chip's ×: the Slint app's `Ctl::toggle_shot`, compose's part. With a screenshot attached it goes
    /// (`Compose::toggle_shot`, which then captures nothing), and the box may hold nothing now: a reopened draft is
    /// over. Else one is captured (`start_capture`).
    pub fn toggle_shot(self: &Rc<Self>) {
        if self.compose.borrow().shot.is_none() {
            return self.start_capture(false);
        }
        self.compose.borrow_mut().toggle_shot(&self.st, self.now());
        self.render();
    }

    /// The chip's ↻: another screenshot, in place of the one attached.
    pub fn retake(self: &Rc<Self>) {
        self.start_capture(true);
    }

    /// The screenshot shortcut: the Slint app's `Ctl::request_shot`, compose's part. One is captured unless one is
    /// attached already, on the Mac. True when a capture started.
    pub fn request_shot(self: &Rc<Self>) -> bool {
        if !SHOTS || self.compose.borrow().shot.is_some() {
            return false;
        }
        self.start_capture(false);
        true
    }

    /// The ⋯ menu's Auto-screenshot (the Mac's): on or off for this show; turned on with none attached, one is captured.
    pub fn toggle_auto_shot(self: &Rc<Self>) {
        let on = self.compose.borrow_mut().toggle_auto_shot();
        self.render();
        if SHOTS && on && self.compose.borrow().auto_shot_wanted() {
            self.start_capture(false);
        }
    }

    /// The Slint app's `Ctl::start_capture`: a screenshot for this show, off this thread (`ShotRunner`). It lands on the
    /// chip of the show it was asked in (`shot_landed`), unless a save claimed it meanwhile (`Compose::claim_capture`):
    /// then it is that save's, never the chip's nor pending.
    fn start_capture(&self, retake: bool) {
        let asked = self.compose.borrow_mut().capture_asked();
        let seq = self.compose.borrow().show_seq();
        let (id, mine) = (self.id, asked.clone());
        let land: ShotLand = Box::new(move |r| {
            if let Some(c) = live(id) {
                c.shot_landed(seq, &mine, r);
            }
        });
        let run = self.shot_runner.borrow().clone();
        run(asked, retake, land);
    }

    /// A capture asked for in show `seq` is back: on the chip, or its failure said (`Compose::apply_capture`: nothing for
    /// one from an earlier show, and Screen Recording turned off once a session). Nothing when a save claimed it: it has
    /// it, or says it went without.
    fn shot_landed(&self, seq: u64, asked: &Asked, r: Result<ShotDto, CaptureError>) {
        if asked.claimed() {
            return;
        }
        self.compose.borrow_mut().apply_capture(seq, r, self.ui.now());
        self.render();
        self.kick();
    }

    /// Where pictures picked now would go (`route::picked_for`): none while the panel is hidden, and where it takes no
    /// pictures. The note the editor shows is 2b's: none here.
    pub fn picked_for(&self) -> Option<PickedFor> {
        route::picked_for(self.visible.get(), self.top.get(), self.compose.borrow().show_seq(), 0)
    }

    /// The dialog opened for `asked` picked `files` (none: canceled): the Slint app's `Ctl::picked`. They go there
    /// (`take_pictures`) while it is where pictures go; once the panel hid or showed again, the pictures among them
    /// aren't attached, and the notice says so.
    pub fn picked(&self, asked: PickedFor, files: Vec<PathBuf>) {
        if self.picked_for() == Some(asked) {
            return self.take_pictures(Incoming::Files(files));
        }
        let names: Vec<String> = attach::sort_files(files).0.into_iter().map(|p| PictureSource::File(p).name()).collect();
        log::info!("{} pictures picked after the panel left where they were for", names.len());
        if let Some(n) = attach::closed_notice(&names) {
            self.notify(n);
        }
    }

    /// Pictures picked, pasted or dropped go where `route::pictures_go_to` says now: the Slint app's
    /// `Ctl::take_pictures`. Compose takes the pictures among files as chips and counts the rest (`Compose::add_files`),
    /// and pasted image data as a chip. A note's are 2b's. A dialog canceled brings none.
    pub fn take_pictures(&self, incoming: Incoming) {
        let Some(to) = route::pictures_go_to(self.top.get()) else { return };
        match (to, incoming) {
            (_, Incoming::Files(files)) if files.is_empty() => return,
            (PicturesTo::Compose, Incoming::Files(files)) => self.compose.borrow_mut().add_files(files, self.ui.now()),
            (PicturesTo::Compose, Incoming::Pasted(p)) => self.compose.borrow_mut().add_pictures(vec![p]),
            (PicturesTo::Note, _) => return log::warn!("pictures came for a note, which the panel has no view of yet"),
        }
        self.render();
        self.kick();
    }

    /// Files dropped on the panel go where pictures go (`take_pictures`) while it takes them (`route::takes_drops`):
    /// never while it hides (the hide kept the draft already).
    pub fn drop_files(&self, files: Vec<PathBuf>) {
        if route::takes_drops(self.visible.get(), self.top.get()) {
            self.take_pictures(Incoming::Files(files));
        }
    }

    /// A picture chip's ×: picture `i` goes (`Compose::remove_picture`).
    pub fn remove_picture(&self, i: usize) {
        self.compose.borrow_mut().remove_picture(i);
        self.render();
    }

    /// Text the editor is to hold now (a show's, or the text a refused dismissal kept), once.
    pub fn take_load(&self) -> Option<String> {
        self.load.borrow_mut().take()
    }

    /// There is text for the editor (`take_load`), left where it is.
    pub fn has_load(&self) -> bool {
        self.load.borrow().is_some()
    }

    /// Quit's: a discard waiting for its Undo is deleted (`commit_waiting`; Quit's hide of the panel did it already, as
    /// in the Slint app's `flush_before_exit`); a due autosave of `text` is stored now (`Compose::flush_autosave`), and the
    /// drafts waiting in memory get another try (`service::retry_unsaved`); returns how many still wait.
    pub fn flush_drafts(&self, text: &str) -> usize {
        self.commit_waiting();
        self.compose.borrow_mut().text = text.to_string();
        self.compose.borrow_mut().flush_autosave(&self.st);
        let waiting = service::retry_unsaved(&self.st);
        self.sync_waiting();
        waiting
    }

    /// Whether the panel's text is kept only here, written nowhere (`Compose::retained`): Quit loses it.
    pub fn text_kept_nowhere(&self) -> bool {
        self.compose.borrow().retained.is_some()
    }

    /// The draft writer's report (`DraftWriter::set_report`): where each autosave it wrote landed comes back through the
    /// loop (`UiLoop::post`) to `draft_written`, on this thread. One that finds the controller gone is dropped.
    pub fn draft_report(self: &Rc<Self>) -> impl Fn(Kept) + Send + Sync + 'static {
        let (ui, id) = (self.ui.clone(), self.id);
        move |kept: Kept| {
            ui.post(Box::new(move || {
                if let Some(c) = live(id) {
                    c.draft_written(kept);
                }
            }));
        }
    }

    pub fn set_save_hooks(&self, h: SaveHooks) {
        *self.save_hooks.borrow_mut() = h;
    }

    /// Whether ⌘↩ has anything to save: text, a screenshot or pictures.
    pub fn can_save(&self) -> bool {
        self.compose.borrow().can_save()
    }

    /// ⌘↩ with `text` in the editor: the Slint app's `Ctl::save`, the new note's part. The save goes to the I/O worker
    /// (`Compose::save`) and nothing waits for it: once the text is the current draft (`release`) the panel lets go
    /// (`SaveHooks::saved`), and the hide that follows keeps it as a draft the save takes back once it lands
    /// (`late_saved`). Not landed by `timeouts.save`, it says so meanwhile (`when_stuck`). Refused (an earlier write is
    /// out past its limit), the text stays with its line up, and nothing hides. When the drafts folder refuses the text
    /// the save goes all the same, but the panel stays, with the text and the draft line, until it lands. A save
    /// carrying pictures lets the panel go at once: the hide keeps them all. Outside any GPUI update: the hooks may hide
    /// the window.
    pub fn save(self: &Rc<Self>, text: &str) {
        self.compose.borrow_mut().text = text.to_string();
        if !self.compose.borrow().can_save() {
            return;
        }
        let hooks = self.save_hooks.borrow().clone();
        (hooks.gate)(true);
        let pictures = self.compose.borrow().pictures.clone();
        let run = self.compose.borrow_mut().save(&self.st, self.now());
        let hides = match run {
            Err(_) => false, // its line is up
            Ok((seq, sent)) => {
                let carried = !pictures.is_empty();
                if !carried {
                    self.when_stuck(sent.arrived(), move |c| c.compose.borrow().kept_of(seq).is_some());
                }
                self.come_back(seq, text.to_string(), pictures, sent);
                carried || self.release(text)
            }
        };
        self.render();
        self.kick();
        (hooks.gate)(false);
        if hides {
            (hooks.saved)();
        }
    }

    /// Save `seq`'s result, on the I/O worker's thread once it ran: it waits in `came_back`, and lands on this thread
    /// through the loop (`land_came_back`). One that finds the controller gone is dropped.
    fn come_back(&self, seq: u64, text: String, pictures: Vec<PictureSource>, sent: Sent) {
        let (back, ui, id) = (self.came_back.clone(), self.ui.clone(), self.id);
        sent.then(move |r| {
            back.lock().unwrap_or_else(|e| e.into_inner()).push((seq, text, pictures, r));
            ui.post(Box::new(move || {
                if let Some(c) = live(id) {
                    c.land_came_back();
                }
            }));
        });
    }

    /// Lands the saves that came back and haven't landed yet, in the order they came back (`late_saved`): as each comes
    /// back, and at Quit, so that one that wrote its note just before leaves no draft repeating it.
    pub fn land_came_back(&self) {
        let back = std::mem::take(&mut *self.came_back.lock().unwrap_or_else(|e| e.into_inner()));
        for (seq, text, pictures, r) in back {
            self.late_saved(seq, text, pictures, r);
        }
    }

    /// A save that is out, which `arrived` tells of, says so if it hasn't landed `timeouts.save` after it was sent
    /// (`service::when_stalled`): with the panel hidden and a kept draft holding what it saves (`kept` says so then), on
    /// the icon, with the way back (`toast::SAVE_STUCK_HIDDEN`); otherwise today's line, in the panel until it lands
    /// (`stuck_landed`), seen at the next show while the panel is hidden.
    fn when_stuck(&self, arrived: Arrived, kept: impl Fn(&ComposeCtl) -> bool + 'static) {
        let (me, root, limit) = (self.me.clone(), self.st.store.root().to_path_buf(), self.st.timeouts.save);
        service::when_stalled(arrived, limit, move || {
            let Some(c) = me.upgrade() else { return };
            if !c.visible.get() && kept(&c) {
                return c.notify_hidden(Notice::Blocked(toast::SAVE_STUCK_HIDDEN.into()));
            }
            if let Some(n) = service::stalled(Op::SaveNote, root, Some(limit)).notice() {
                c.notify(n);
            }
        });
    }

    /// A save landed: the line `when_stuck` raised goes, unless another write is still out past its limit (the notes
    /// folder still doesn't answer).
    fn stuck_landed(&self) {
        if self.st.io.stalled() {
            return;
        }
        if let Some(n) = service::stalled(Op::SaveNote, self.st.store.root(), Some(self.st.timeouts.save)).notice() {
            self.compose.borrow_mut().clear_line(&n);
        }
    }

    /// The notice of a save that landed, `let_go` when the panel let go of its text (a kept draft holds it): with the
    /// panel hidden that goes on the icon whatever its kind, a failure too (no footer waits for it, and ⌥⌘Z restores
    /// the text); else as `notify` puts it.
    fn landed_notice(&self, n: Notice, let_go: bool) {
        if let_go && !self.visible.get() {
            return self.notify_hidden(n);
        }
        self.notify(n);
    }

    /// Save `seq` landed, with the `text` and `pictures` it saved: the Slint app's `Ctl::late_saved`, the new note's part
    /// (2b brings a note's).
    ///
    /// Saved: its notice (and that of a picture left out) goes on the icon while the panel is hidden, in the panel while
    /// it shows; the note is indexed off this thread, and `notes_changed` follows. One whose text a hide took into a
    /// kept draft (`Compose::let_go`) leaves the editor be (a restore of that draft may be in it); the draft goes once
    /// the note has all it holds (`Compose::save_landed`), and one taken back says nothing. One the editor kept the text
    /// of (the panel stayed: the drafts folder refused it; or one carrying pictures) clears an editor that still holds
    /// that text, as a save would (`Compose::late_saved`), and a screenshot that leaves the editor so stops being
    /// pending too.
    ///
    /// Failed: the draft stays. Its line says so: with the way back (`AppError::restore_notice`) while a kept draft
    /// holds what it saved; else its own, as the open panel says it. The screenshot it took is in the draft its hide
    /// kept (`Compose::shot_kept`; one carrying pictures, too), or else, a claimed one, it goes back with its text
    /// (`Compose::shot_back`). Then one carrying pictures no longer holds other saves back (`Compose::attach_landed`); a
    /// draft kept for it that stays (newer text, or it failed) says so (`DRAFT_KEPT`).
    fn late_saved(&self, seq: u64, text: String, pictures: Vec<PictureSource>, r: Result<Saved, AppError>) {
        let landed = r.as_ref().ok().map(|s| (text.as_str(), &pictures[..], s.shot));
        let (let_go, kept, shot_kept) = {
            let c = self.compose.borrow();
            (c.let_go(seq), c.kept_of(seq), c.shot_kept(seq))
        };
        let failed = r.is_err();
        if pictures.is_empty() {
            self.stuck_landed();
        }
        match r {
            Ok(saved) => {
                let cleared = if let_go {
                    self.compose.borrow_mut().saved_away(&text, &pictures);
                    false
                } else {
                    let mut c = self.compose.borrow_mut();
                    let had_shot = c.shot.is_some();
                    let cleared = c.late_saved(&text, &pictures, &saved);
                    if had_shot && c.shot.is_none() {
                        // The one it wrote, or a copy a restore made pending again: 📷 must not bring it back.
                        self.st.shots.clear();
                    }
                    cleared
                };
                if cleared {
                    *self.load.borrow_mut() = Some(String::new());
                }
                service::index_and_tell(&self.st, saved.rel.clone(), false, self.notes_hook());
                self.landed_notice(service::save_toast(&saved.result), let_go);
                if let Some(n) = attach::failed_notice(&saved.pictures_failed) {
                    self.landed_notice(n, let_go);
                }
            }
            Err(mut e) => {
                log::warn!("{e}");
                let shot = e.take_shot();
                let n = if kept.is_some() { Some(e.restore_notice()) } else { e.notice() };
                if let Some(n) = n {
                    self.landed_notice(n, let_go);
                }
                // The screenshot it took as it went, the hide that followed kept (`Compose::dismiss`; one carrying
                // pictures, with its text): the one it hands back is a copy.
                if let Some(s) = shot.filter(|_| pictures.is_empty() && !shot_kept) {
                    let visible = self.visible.get();
                    if !self.compose.borrow_mut().shot_back(&self.st, s, visible, kept) {
                        log::warn!("a failed save's screenshot is lost: neither a kept draft nor the panel can take it");
                        if let Some(n) = error::capture_notice(&CaptureError::Failed("lost".into())) {
                            self.notify(n);
                        }
                    }
                }
            }
        }
        let attach_kept = self.compose.borrow_mut().attach_landed(&self.st, landed);
        let out_kept = self.compose.borrow_mut().save_landed(&self.st, seq, landed);
        if attach_kept || (out_kept && !failed) {
            self.landed_notice(Notice::Success(toast::DRAFT_KEPT.into()), let_go);
        }
        self.render();
        self.kick();
    }

    /// What runs once a save's note is in the index, or when the notes folder changed outside (the watcher, a wake): on
    /// this thread, through the loop, `notes_changed`. One that finds the controller gone is dropped.
    pub fn notes_hook(&self) -> service::Indexed {
        let (ui, id) = (self.ui.clone(), self.id);
        Arc::new(move || {
            ui.post(Box::new(move || {
                if let Some(c) = live(id) {
                    c.notes_changed();
                }
            }))
        })
    }

    /// The notes changed (a save was indexed, the watcher or a wake found changes), or a wake tried the drafts waiting in
    /// memory again: the drafts are listed again (`Compose::refresh_drafts`; 2b adds the notes list), and the icon
    /// follows the drafts waiting in memory (`sync_waiting`). The view hears of it at the redraw (`take_notes_changed`).
    pub fn notes_changed(&self) {
        self.notes_new.set(true);
        self.compose.borrow_mut().refresh_drafts(&self.st);
        self.sync_waiting();
        self.render();
    }

    /// Whether the notes changed since the last call: what the link picker searches is out of date.
    pub fn take_notes_changed(&self) -> bool {
        self.notes_new.take()
    }

    fn now(&self) -> DateTime<FixedOffset> {
        self.clock.get().unwrap_or_else(|| chrono::Local::now().fixed_offset())
    }

    /// The day the link picker's Today is.
    pub fn today(&self) -> NaiveDate {
        self.now().date_naive()
    }

    /// Fixes the time saves are given (tests only).
    #[cfg(test)]
    pub(crate) fn set_now(&self, t: DateTime<FixedOffset>) {
        self.clock.set(Some(t));
    }

    /// An autosave the draft writer wrote landed (`draft_report`): on disk, the draft line goes (`Compose::draft_ok`);
    /// refused, its line is raised as a draft write's on this thread raises it (`notify`), unless the text is blank now
    /// (a clear has no draft to keep: it is only logged, and clears no line). Then the icon follows the drafts waiting
    /// in memory, which the writer tried first (`sync_waiting`).
    fn draft_written(&self, kept: Kept) {
        let blank = self.compose.borrow().text.trim().is_empty();
        match kept {
            Kept::Folder => self.compose.borrow_mut().draft_ok(),
            Kept::Nowhere(e) if blank => log::warn!("clearing the current draft: {e}"),
            Kept::Nowhere(e) => {
                log::warn!("{e}");
                if let Some(n) = e.notice() {
                    self.notify(n);
                }
            }
        }
        self.sync_waiting();
        self.render();
    }

    /// Puts `n` on the icon whether or not the panel shows.
    fn notify_hidden(&self, n: Notice) {
        log_notice(&n);
        (self.hooks.to_icon)(&n);
    }

    /// Keeps the icon in step with the drafts waiting in memory (`AppState::unsaved`): while any wait, its line says they
    /// couldn't be saved anywhere and Nōtrino must stay open (`toast::DRAFTS_WAITING`), pinned; once they are written,
    /// the pin goes. Only a change reaches the icon. It writes nothing: called after anything that may retry or add
    /// waiting drafts.
    fn sync_waiting(&self) {
        let waiting = self.st.unsaved.lock().unwrap_or_else(|e| e.into_inner()).len();
        if self.waiting_shown.replace(Some(waiting > 0)) == Some(waiting > 0) {
            return;
        }
        let line = (waiting > 0).then_some(toast::DRAFTS_WAITING);
        match &line {
            Some(_) => log::warn!("{waiting} drafts wait in memory: the drafts folder refused them"),
            None => log::info!("the drafts that waited in memory are written"),
        }
        (self.hooks.pin)(line);
    }

    /// Starts the tick if something is due and it isn't running.
    fn kick(&self) {
        if self.tick.borrow().is_some() || !self.compose.borrow().needs_tick() {
            return;
        }
        let me = self.me.clone();
        let guard = self.ui.timer(
            true,
            TICK,
            Box::new(move || {
                if let Some(c) = me.upgrade() {
                    c.on_tick();
                }
            }),
        );
        *self.tick.borrow_mut() = Some(guard);
    }

    /// What is due: the autosave handed to the draft writer, a timed line's end, a discard whose Undo is over (deleted,
    /// its line with it). It stops once nothing is.
    fn on_tick(&self) {
        let now = self.ui.now();
        self.compose.borrow_mut().tick(&self.st, now);
        let due = self.compose.borrow_mut().due_trash(now);
        if let Some(t) = due {
            self.commit(t);
        }
        self.sync_waiting(); // an autosave written here (an inline writer) retried them
        self.render();
        if !self.compose.borrow().needs_tick() {
            self.stop_tick();
        }
    }

    fn stop_tick(&self) {
        let guard = self.tick.borrow_mut().take();
        drop(guard);
    }

    /// The text the editor is to hold after a show or a hide: none when blank.
    fn set_load(&self) {
        let text = self.compose.borrow().text.clone();
        *self.load.borrow_mut() = (!text.is_empty()).then_some(text);
    }

    fn render(&self) {
        (self.hooks.redraw)();
    }
}

/// Each notice but a success, in the log.
fn log_notice(n: &Notice) {
    if !matches!(n, Notice::Success(_) | Notice::Saved) {
        log::warn!("notice: {}", n.text());
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use notrino_app::capture::fakes::FakeCapture;
    use notrino_app::error::READY_HINT_MS;
    use notrino_app::panel::compose::{LineAction, AUTOSAVE_DELAY};
    use notrino_app::platform::{Permission, ScreenCapture};
    use notrino_app::service::Unsaved;
    use notrino_app::trash_wait::UNDO_DELETE_MS;
    use notrino_app::uiloop::{ManualLoop, UiLoop};
    use notrino_core::drafts::DraftMode;
    use notrino_core::Settings;
    use std::path::{Path, PathBuf};

    /// The panel's red line for its own text that couldn't be kept.
    pub(crate) const DRAFT_BLOCKED: &str = "Draft couldn't be saved anywhere · text kept here";

    /// What the hooks were given.
    #[derive(Default)]
    pub(crate) struct Heard {
        pub(crate) icon: RefCell<Vec<Notice>>,
        pub(crate) pins: RefCell<Vec<Option<String>>>,
        /// What the updater's line will be at the next shows, oldest first: each is taken once.
        pub(crate) hints: RefCell<Vec<String>>,
        /// What the save hooks told the shell (`hear_saves`).
        pub(crate) shell: RefCell<Vec<&'static str>>,
    }

    impl Heard {
        /// The texts the icon showed, in order: "Saved" for a plain save's.
        pub(crate) fn said(&self) -> Vec<String> {
            self.icon.borrow().iter().map(|n| n.text().to_string()).collect()
        }
    }

    /// Hooks that tell `heard`, and a redraw that does nothing.
    pub(crate) fn hooks(heard: &Rc<Heard>) -> Hooks {
        let (i, p, h) = (heard.clone(), heard.clone(), heard.clone());
        Hooks {
            redraw: Rc::new(|| {}),
            to_icon: Rc::new(move |n| i.icon.borrow_mut().push(n.clone())),
            pin: Rc::new(move |l| p.pins.borrow_mut().push(l.map(str::to_owned))),
            ready_hint: Rc::new(move || {
                let mut h = h.hints.borrow_mut();
                (!h.is_empty()).then(|| h.remove(0))
            }),
        }
    }

    pub(crate) struct Rig {
        pub(crate) st: Arc<AppState>,
        pub(crate) ml: Arc<ManualLoop>,
        pub(crate) ctl: Rc<ComposeCtl>,
        pub(crate) heard: Rc<Heard>,
        pub(crate) _d: tempfile::TempDir,
        pub(crate) _screen: Untouched,
    }

    /// A rig's: fails the test at its end if the test reached the platform's screen (`untouched`).
    pub(crate) struct Untouched;

    impl Drop for Untouched {
        fn drop(&mut self) {
            if !std::thread::panicking() {
                untouched();
            }
        }
    }

    /// A controller over a temporary notes folder (its draft writer inline: it writes on the caller's thread) and a
    /// manual loop, its hooks heard.
    pub(crate) fn rig() -> Rig {
        rig_with(|_| {})
    }

    pub(crate) fn rig_with(f: impl FnOnce(&mut AppState)) -> Rig {
        let d = tempfile::tempdir().unwrap();
        let mut st = AppState::open(Settings { root: d.path().to_path_buf(), ..Default::default() }).unwrap();
        st.capturer = NoScreen::watched();
        f(&mut st);
        let (st, ml, heard) = (Arc::new(st), ManualLoop::new(), Rc::new(Heard::default()));
        let ctl = ComposeCtl::new(st.clone(), ml.ui(), hooks(&heard));
        hear_saves(&ctl, &heard);
        Rig { st, ml, ctl, heard, _d: d, _screen: Untouched }
    }

    /// The save hooks tell `heard`'s shell: "begin" and "end" for the gate, "saved" when the panel lets go.
    pub(crate) fn hear_saves(ctl: &ComposeCtl, heard: &Rc<Heard>) {
        let (g, s) = (heard.clone(), heard.clone());
        ctl.set_save_hooks(SaveHooks {
            gate: Rc::new(move |on| g.shell.borrow_mut().push(if on { "begin" } else { "end" })),
            saved: Rc::new(move || s.shell.borrow_mut().push("saved")),
        });
    }

    /// The save just made let the panel go (`Input::Saved`), and the hide follows as the shell has it: `release`, then
    /// `hidden`, with `text` still in the editor.
    pub(crate) fn hide_after_save(r: &Rig, text: &str) {
        assert_eq!(r.heard.shell.take(), ["begin", "end", "saved"], "the save hides the panel");
        r.ctl.release(text);
        r.ctl.hidden(text);
    }

    /// Lands what the panel sent, as the loop would: the I/O worker ran it, the stalled lines due ran
    /// (`service::poll_stalled`), then what came back landed (the loop's posts, then `land_came_back`).
    pub(crate) fn land(r: &Rig) {
        r.st.io.settle();
        service::poll_stalled();
        r.ml.run_posted();
        r.ctl.land_came_back();
    }

    /// The note files under `root`, outside the hidden folder.
    pub(crate) fn note_files(root: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let mut dirs = vec![root.to_path_buf()];
        while let Some(d) = dirs.pop() {
            for e in std::fs::read_dir(d).unwrap().flatten() {
                let p = e.path();
                if e.file_name().to_string_lossy().starts_with('.') {
                    continue;
                }
                if p.is_dir() {
                    dirs.push(p);
                } else if p.extension().is_some_and(|x| x == "md") {
                    out.push(p);
                }
            }
        }
        out
    }

    /// The bodies of the notes under `root`, each with its `created` front matter line.
    fn notes_created(root: &Path) -> Vec<(String, String)> {
        let read = |p: PathBuf| {
            let f = std::fs::read_to_string(p).unwrap();
            let created = f.lines().find(|l| l.starts_with("created:")).unwrap_or_default().to_string();
            (notrino_core::frontmatter::parse(&f).unwrap().body.trim().to_string(), created)
        };
        note_files(root).into_iter().map(read).collect()
    }

    fn now() -> DateTime<FixedOffset> {
        chrono::Local::now().fixed_offset()
    }

    /// The current draft's text, as the drafts folder holds it.
    pub(crate) fn current_draft(st: &AppState) -> Option<String> {
        let raw = std::fs::read_to_string(st.drafts_dir().join("draft.md")).ok()?;
        Some(notrino_core::frontmatter::parse(&raw).unwrap().body)
    }

    /// The dismissed drafts' texts, newest first.
    pub(crate) fn drafts(st: &AppState) -> Vec<String> {
        service::list_drafts_logic(st).unwrap().into_iter().map(|d| d.text.trim().to_owned()).collect()
    }

    /// The dismissed drafts' folder in the drafts folder is a file: no dismissed draft can be made, while the current
    /// draft can still be written. Returns it, to remove later.
    pub(crate) fn block_dismissed_drafts(st: &AppState) -> PathBuf {
        let b = st.drafts_dir().join("drafts");
        std::fs::create_dir_all(b.parent().unwrap()).unwrap();
        std::fs::write(&b, "in the way").unwrap();
        b
    }

    /// A draft waiting in memory: the drafts folder refused it.
    pub(crate) fn waits(st: &AppState, text: &str) {
        st.unsaved.lock().unwrap().push(Unsaved { text: text.into(), target: None, mode: DraftMode::New, base_hash: None });
    }

    fn line(ctl: &ComposeCtl) -> (Option<String>, bool) {
        let c = ctl.compose();
        (c.line().map(str::to_owned), c.line_is_error())
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    // --- the brief's

    #[test]
    fn typing_autosaves_300_ms_after_the_last_key() {
        let r = rig();
        r.ctl.fresh_show();
        r.ctl.edited("a");
        r.ml.advance(ms(200));
        r.ctl.edited("ab");
        r.ml.advance(ms(299));
        assert_eq!(current_draft(&r.st), None, "at 499 ms");
        r.ml.advance(ms(1));
        assert_eq!(current_draft(&r.st).as_deref(), Some("ab"), "at 500 ms");
    }

    #[test]
    fn a_hide_keeps_the_text_as_a_draft_and_says_so_on_the_icon() {
        let r = rig();
        r.ctl.fresh_show();
        r.ctl.edited("note");
        r.ctl.hidden("note");
        assert_eq!(drafts(&r.st), ["note"]);
        assert_eq!(*r.heard.icon.borrow(), [Notice::Success(toast::DRAFT_KEPT.into())]);
        r.ctl.fresh_show();
        r.ctl.hidden("");
        assert_eq!(drafts(&r.st), ["note"], "no draft");
        assert_eq!(r.heard.icon.borrow().len(), 1, "nothing said");
    }

    /// The drafts folder refuses the show's write of the text too here: with the dismissed drafts' folder alone
    /// blocked, that write lands and the line goes (the Slint app's twin below has it).
    #[test]
    fn a_dismissal_the_folder_refuses_keeps_its_text_for_the_next_show() {
        let r = rig();
        r.ctl.fresh_show();
        r.ctl.edited("keep this");
        block_dismissed_drafts(&r.st);
        r.ctl.hidden("keep this");
        assert_eq!(line(&r.ctl), (Some(DRAFT_BLOCKED.into()), true));
        assert!(r.heard.icon.borrow().is_empty(), "not on the icon");
        r.st.refuse_drafts();
        r.ctl.fresh_show();
        assert_eq!(r.ctl.take_load().as_deref(), Some("keep this"));
        assert_eq!(line(&r.ctl), (Some(DRAFT_BLOCKED.into()), true), "the line still up");
    }

    #[test]
    fn release_writes_the_text_before_the_panel_lets_go_and_says_when_it_cant() {
        let r = rig();
        r.ctl.fresh_show();
        r.ctl.edited("x");
        assert!(r.ctl.release("x"));
        assert_eq!(current_draft(&r.st).as_deref(), Some("x"));
        r.st.refuse_drafts();
        assert!(!r.ctl.release("x"));
        assert_eq!(line(&r.ctl), (Some(DRAFT_BLOCKED.into()), true));
    }

    #[test]
    fn quit_inside_the_autosave_delay_writes_the_draft() {
        let r = rig();
        r.ctl.edited("x");
        assert_eq!(r.ctl.flush_drafts("x"), 0);
        assert_eq!(current_draft(&r.st).as_deref(), Some("x"));
    }

    /// Both launches as `main` makes them (`AppState::init` is `launch` on the account's folders), on a temporary
    /// folder's.
    #[test]
    fn text_autosaved_before_a_crash_is_listed_at_the_next_launch() {
        let d = tempfile::tempdir().unwrap();
        let (root, state) = (d.path().join("Notes"), d.path().join("state.json"));
        let launch = |at: &Path| {
            let settings = Settings { root: root.clone(), ..Default::default() };
            AppState::launch(settings, &state, &root, &at.join("cache"), &at.join("data")).unwrap()
        };
        {
            let (st, ml) = (Arc::new(launch(d.path())), ManualLoop::new());
            let ctl = ComposeCtl::new(st.clone(), ml.ui(), hooks(&Rc::default()));
            ctl.fresh_show();
            ctl.edited("x");
            ml.advance(AUTOSAVE_DELAY);
            assert_eq!(current_draft(&st).as_deref(), Some("x"));
            // The crash: no hide, no flush.
        }
        let st = launch(d.path());
        let mut c = Compose::default();
        assert!(c.restore_last_draft(&st));
        assert_eq!(c.text, "x");
    }

    /// Review Minor 1: a wake, on a thread of its own as the app runs it (`watch::after_wake`), writes the drafts
    /// waiting in memory. The hook the app gives it for `retried` and for the changes it finds (`notes_hook`) reaches
    /// this controller through the loop, never from that thread: there `notes_changed` drops the pin (`sync_waiting`)
    /// and lists the drafts again. A hook that finds the controller gone does nothing.
    #[test]
    fn a_wake_that_writes_the_drafts_waiting_drops_their_pin_through_the_loop() {
        let r = rig();
        r.st.refuse_drafts();
        waits(&r.st, "waiting");
        r.ctl.fresh_show();
        assert_eq!((r.heard.pins.borrow().clone(), r.ctl.compose().can_restore()), (vec![Some(toast::DRAFTS_WAITING.into())], false));
        r.st.allow_drafts();
        let (st, retried, changed) = (r.st.clone(), r.ctl.notes_hook(), r.ctl.notes_hook());
        std::thread::spawn(move || notrino_app::watch::after_wake(&st, move || retried(), move || changed())).join().unwrap();
        assert!(r.st.unsaved.lock().unwrap().is_empty(), "written");
        assert_eq!(r.heard.pins.borrow().len(), 1, "nothing from the wake's thread");
        r.ml.run_posted();
        assert_eq!(*r.heard.pins.borrow(), [Some(toast::DRAFTS_WAITING.into()), None]);
        assert!(r.ctl.compose().can_restore(), "the drafts listed again");
        assert_eq!(drafts(&r.st), ["waiting"]);
        let Rig { st, ml, ctl, heard, _d, _screen } = r;
        let hook = ctl.notes_hook();
        drop(ctl);
        waits(&st, "again");
        hook();
        ml.run_posted();
        assert_eq!(heard.pins.borrow().len(), 2, "nothing pinned: the controller is gone");
    }

    #[test]
    fn drafts_waiting_in_memory_pin_their_line_until_written() {
        let r = rig();
        r.st.refuse_drafts();
        waits(&r.st, "waiting");
        r.ctl.fresh_show();
        assert_eq!(*r.heard.pins.borrow(), [Some(toast::DRAFTS_WAITING.into())]);
        r.st.allow_drafts();
        r.ctl.edited("y");
        r.ml.advance(AUTOSAVE_DELAY);
        assert_eq!(*r.heard.pins.borrow(), [Some(toast::DRAFTS_WAITING.into()), None]);
        assert!(r.st.unsaved.lock().unwrap().is_empty());
        assert_eq!(drafts(&r.st), ["waiting"]);
    }

    #[test]
    fn notices_go_to_the_footer_while_shown_and_to_the_icon_when_hidden() {
        let r = rig();
        r.ctl.fresh_show();
        r.ctl.notify(Notice::Success("in the panel".into()));
        assert_eq!(line(&r.ctl), (Some("in the panel".into()), false));
        assert!(r.heard.icon.borrow().is_empty());
        r.ctl.hidden("");
        r.ctl.notify(Notice::Success("on the icon".into()));
        r.ctl.notify(Notice::Blocked("for the next show".into()));
        assert_eq!(*r.heard.icon.borrow(), [Notice::Success("on the icon".into())]);
        r.ctl.fresh_show();
        assert_eq!(line(&r.ctl), (Some("for the next show".into()), true));
    }

    #[test]
    fn the_ready_hint_shows_once_and_waits_for_a_blocked_line() {
        let r = rig();
        r.heard.hints.borrow_mut().push("Nōtrino 0.1.1 is ready".into());
        let blocked = "Note couldn't be saved · text kept here";
        r.ctl.notify(Notice::Blocked(blocked.into()));
        r.ctl.fresh_show();
        assert_eq!(line(&r.ctl), (Some(blocked.into()), true));
        assert_eq!(r.heard.hints.borrow().len(), 1, "not taken");
        r.ctl.hidden("");
        r.ctl.fresh_show();
        assert_eq!(line(&r.ctl), (Some(blocked.into()), true), "still up");
        r.ctl.compose.borrow_mut().clear_blocked();
        r.ctl.hidden("");
        r.ctl.fresh_show();
        assert_eq!(line(&r.ctl), (Some("Nōtrino 0.1.1 is ready".into()), false));
        assert_eq!(r.ctl.compose().line_button(), Some(LineAction::Restart));
        r.ml.advance(ms(READY_HINT_MS - 1));
        assert_eq!(line(&r.ctl).0.as_deref(), Some("Nōtrino 0.1.1 is ready"));
        r.ml.advance(ms(1));
        assert_eq!(line(&r.ctl), (None, false), "its time is over");
        r.ctl.hidden("");
        r.ctl.fresh_show();
        assert_eq!(line(&r.ctl), (None, false), "once");
    }

    // --- the Slint app's, compose's part

    #[test]
    fn dismiss_with_text_toasts_draft_kept() {
        let r = rig();
        r.ctl.fresh_show();
        r.ctl.edited("keep this");
        r.ctl.hidden("keep this");
        assert_eq!(*r.heard.icon.borrow(), [Notice::Success(toast::DRAFT_KEPT.into())]);
        assert!(r.ctl.compose().line().is_none(), "not in the footer");
    }

    #[test]
    fn dismiss_with_no_text_does_not_toast() {
        let r = rig();
        r.ctl.hidden("");
        assert!(r.heard.icon.borrow().is_empty());
    }

    #[test]
    fn notices_go_to_the_panel_while_it_shows_and_to_the_icon_when_hidden() {
        let r = rig();
        r.ctl.fresh_show();
        r.ctl.notify(Notice::Success("in the panel".into()));
        assert_eq!(r.ctl.compose().line(), Some("in the panel"));
        assert!(r.heard.icon.borrow().is_empty());
        r.ctl.hidden("");
        r.ctl.notify(Notice::Degraded("on the icon".into()));
        r.ctl.notify(Notice::Blocked("for the next show".into()));
        assert_eq!(*r.heard.icon.borrow(), [Notice::Degraded("on the icon".into())]);
        r.ctl.fresh_show();
        assert_eq!(line(&r.ctl), (Some("for the next show".into()), true));
        r.ctl.notify_hidden(Notice::Success("Saved".into()));
        assert_eq!(*r.heard.icon.borrow(), [Notice::Degraded("on the icon".into()), Notice::Success("Saved".into())], "a save that hides the panel goes to the icon");
    }

    /// The dismissed drafts' folder is a file: no dismissed draft can be made. The dismissal is kept for the next show:
    /// no "Draft kept" on the icon, and its line waits in the footer. The next show brings the text back and writes it
    /// as the current draft, which the folder takes: the line goes.
    #[test]
    fn a_dismissal_the_folder_refuses_keeps_its_line_and_text_for_the_next_show() {
        let r = rig();
        r.ctl.fresh_show();
        r.ctl.edited("keep this");
        block_dismissed_drafts(&r.st);
        r.ctl.hidden("keep this");
        assert!(r.heard.icon.borrow().is_empty(), "not on the icon");
        assert_eq!(line(&r.ctl), (Some(DRAFT_BLOCKED.into()), true));
        r.ctl.fresh_show();
        assert_eq!(r.ctl.take_load().as_deref(), Some("keep this"), "the next show puts it back");
        assert_eq!(current_draft(&r.st).as_deref(), Some("keep this"));
        assert_eq!(line(&r.ctl), (None, false));
    }

    /// The drafts folder refuses drafts: a hide would leave the text nowhere, so `release` says no. The text stays in the
    /// editor (nothing to load), under its red line.
    #[test]
    fn release_reports_text_that_couldnt_be_kept_anywhere() {
        let r = rig();
        r.ctl.fresh_show();
        r.st.refuse_drafts();
        r.ctl.edited("x");
        assert!(!r.ctl.release("x"));
        assert_eq!(r.ctl.take_load(), None);
        assert_eq!(line(&r.ctl), (Some(DRAFT_BLOCKED.into()), true));
    }

    /// The autosave landed, then the drafts folder went: `release` writes the text again rather than trust that write,
    /// and refuses the hide.
    #[test]
    fn release_writes_again_when_the_folder_went_after_the_last_autosave() {
        let r = rig();
        r.ctl.fresh_show();
        r.ctl.edited("x");
        r.ctl.compose.borrow_mut().flush_autosave(&r.st);
        assert!(r.ctl.compose().line().is_none(), "the autosave landed");
        r.st.refuse_drafts();
        assert!(!r.ctl.release("x"));
        assert!(r.ctl.compose().line_is_error());
    }

    /// `release` only writes: the text is the current draft now (its autosave hadn't run yet), and the editor, the
    /// compose text and the drafts list are as they were. The dismissal is the hide's.
    #[test]
    fn release_writes_the_text_and_leaves_the_editor_as_it_is() {
        let r = rig();
        r.ctl.fresh_show();
        r.ctl.edited("keep me");
        assert!(r.ctl.release("keep me"));
        assert_eq!(current_draft(&r.st).as_deref(), Some("keep me"));
        assert_eq!((r.ctl.take_load(), r.ctl.compose().text.as_str()), (None, "keep me"));
        assert!(drafts(&r.st).is_empty(), "nothing dismissed yet");
        assert!(r.ctl.compose().line().is_none());
    }

    /// A toaster on `ml` over a switched-off icon switch, as the app wires it, and what the switch's sink heard.
    pub(crate) fn toaster_on(ml: &Arc<ManualLoop>) -> (Rc<toast::Toaster>, Rc<RefCell<Vec<bool>>>) {
        use notrino_app::tray::TraySwitch;
        let (tray, log) = (TraySwitch::new(), Rc::new(RefCell::new(vec![])));
        let l = log.clone();
        tray.set_sink(move |on| l.borrow_mut().push(on));
        tray.sync_unattached(&Settings { menu_bar_icon: false, ..Default::default() }, false);
        let t = tray.clone();
        (Rc::new(toast::Toaster::new(None, Rc::new(move |on| t.hold(on)), None, ml.ui())), log)
    }

    /// The warning for drafts waiting in memory, as the app wires it: pinned on a `Toaster` over a switched-off
    /// `TraySwitch`. Returns the rig, the toaster and what the switch's sink heard.
    fn waiting_icon() -> (Rig, Rc<toast::Toaster>, Rc<RefCell<Vec<bool>>>) {
        let d = tempfile::tempdir().unwrap();
        let mut st = AppState::open(Settings { root: d.path().to_path_buf(), ..Default::default() }).unwrap();
        st.capturer = NoScreen::watched();
        let (st, ml) = (Arc::new(st), ManualLoop::new());
        let (toaster, log) = toaster_on(&ml);
        let (heard, pin) = (Rc::new(Heard::default()), toaster.clone());
        let hooks = Hooks { pin: Rc::new(move |line| pin.pin(line)), ..hooks(&heard) };
        let ctl = ComposeCtl::new(st.clone(), ml.ui(), hooks);
        (Rig { st, ml, ctl, heard, _d: d, _screen: Untouched }, toaster, log)
    }

    /// Drafts waiting in memory (the drafts folder refused them) don't keep the panel up: the panel's own text is kept
    /// (here there is none), so `release` says yes, and the warning goes on the icon instead, held on though it is
    /// switched off. The next show has no red line over its empty editor. Once the folder works again, the next draft
    /// write takes the waiting draft and the icon lets go.
    #[test]
    fn drafts_waiting_in_memory_warn_on_the_icon_not_in_the_panel() {
        let (r, icon, log) = waiting_icon();
        let block = block_dismissed_drafts(&r.st);
        waits(&r.st, "waiting");
        assert!(r.ctl.release(""), "the panel's own text is kept");
        assert_eq!(*log.borrow(), [false, true], "held on");
        assert_eq!(icon.text().as_deref(), Some(toast::DRAFTS_WAITING));
        assert_eq!(r.ctl.compose().line(), None, "not in the panel");
        r.ctl.hidden("");
        r.ctl.fresh_show();
        assert_eq!(line(&r.ctl), (None, false));
        assert_eq!((log.borrow().clone(), icon.text().as_deref()), (vec![false, true], Some(toast::DRAFTS_WAITING)), "still waiting");
        std::fs::remove_file(block).unwrap();
        r.ctl.edited("y");
        assert!(r.ctl.release("y"));
        assert!(r.st.unsaved.lock().unwrap().is_empty());
        assert_eq!((log.borrow().clone(), icon.text()), (vec![false, true, false], None), "written: the hold ends");
        assert!(drafts(&r.st).iter().any(|t| t == "waiting"));
    }

    /// The draft writer (started here) writes the 300 ms autosave off this thread; where it landed comes back through
    /// the loop: a refusal raises the panel's draft line only once it lands.
    #[test]
    fn a_refused_autosave_reports_its_line_through_the_hop() {
        let r = rig();
        r.st.draft_writer.set_report(r.ctl.draft_report());
        r.st.draft_writer.start(&r.st);
        r.st.refuse_drafts();
        r.ctl.fresh_show();
        r.ctl.edited("hello");
        // Held, so that the report can't come back inside the tick's turn of the loop.
        let hold = r.st.drafts.hold_writes();
        r.ml.advance(AUTOSAVE_DELAY);
        drop(hold);
        assert!(r.st.draft_writer.flush(Duration::from_millis(1500)));
        assert_eq!(line(&r.ctl), (None, false), "not until it lands");
        r.ml.run_posted();
        assert_eq!(line(&r.ctl), (Some(DRAFT_BLOCKED.into()), true));
    }

    /// The first show after an update is ready shows its line, with Restart, for `READY_HINT_MS`; the next show doesn't.
    /// A newer version ready says so once too: a discard's line takes its place, with Undo, and Undo brings the draft
    /// back with no line, the hint seen. The next version says so at the next show, and its line ends once the update
    /// isn't ready. (The Slint app's test also has Restart itself, and the Undo pressed, which are the view's
    /// `the_ready_line_restarts_from_its_button`; and a note's delete in place of the discard, 2b's.)
    #[test]
    fn the_ready_hint_shows_once() {
        let r = rig();
        let hint = |v: &str| (Some(format!("Nōtrino {v} is ready")), Some(LineAction::Restart));
        let shown = |ctl: &ComposeCtl| (ctl.compose().line().map(str::to_owned), ctl.compose().line_button());
        r.heard.hints.borrow_mut().push("Nōtrino 0.1.1 is ready".into());
        r.ctl.fresh_show();
        assert_eq!(shown(&r.ctl), hint("0.1.1"));
        assert!(r.ctl.tick.borrow().is_some(), "its end is timed");
        r.ml.advance(ms(READY_HINT_MS - 1));
        assert_eq!(shown(&r.ctl), hint("0.1.1"));
        r.ml.advance(ms(1));
        assert_eq!(shown(&r.ctl), (None, None));
        r.ctl.hidden("");
        r.ctl.fresh_show();
        assert_eq!(shown(&r.ctl), (None, None), "once");

        r.ctl.hidden("");
        r.heard.hints.borrow_mut().push("Nōtrino 0.1.2 is ready".into());
        r.ctl.fresh_show();
        assert_eq!(shown(&r.ctl), hint("0.1.2"));
        reopened(&r, "my draft");
        discarded(&r, "my draft");
        assert_eq!(shown(&r.ctl), (Some(DISCARDED.to_string()), Some(LineAction::Undo)));
        r.ctl.undo_line("");
        assert_eq!(r.ctl.take_load().as_deref().map(str::trim), Some("my draft"), "Undo brought it back");
        assert_eq!(shown(&r.ctl), (None, None), "the hint was seen: it doesn't come back");

        r.ctl.hidden("my draft");
        r.heard.hints.borrow_mut().push("Nōtrino 0.1.3 is ready".into());
        r.ctl.fresh_show();
        assert_eq!(shown(&r.ctl), hint("0.1.3"));
        r.ctl.end_ready_hint();
        assert_eq!(shown(&r.ctl), (None, None), "the line ends with the update");
    }

    // --- restore (⌥⌘Z, ↺, the menu's row, ⌘Z over a box that holds nothing)

    /// The panel opened again while the save is out, and its kept draft restored: once the save lands, the editor still
    /// holds the text (saving it again makes the note twice; nothing is lost).
    #[test]
    fn a_draft_restored_meanwhile_is_not_deleted_when_its_save_lands() {
        let r = rig();
        r.ctl.fresh_show();
        r.ctl.edited("a");
        let hold = r.st.io.hold();
        r.ctl.save("a");
        hide_after_save(&r, "a");
        r.ctl.fresh_show();
        assert_eq!(r.ctl.take_load(), None, "blank");
        assert!(r.ctl.restore(""));
        assert_eq!(r.ctl.take_load().as_deref(), Some("a"));
        drop(hold);
        land(&r);
        assert_eq!(r.ctl.take_load(), None, "the editor keeps its text");
        assert_eq!(r.ctl.compose().text, "a");
        assert_eq!(note_files(r._d.path()).len(), 1);
    }

    /// A save is out (the notes folder held) and its hide keeps its text as the draft it takes back. The panel opened
    /// again, that draft is restored and a hide keeps it again: the new draft is the one the save takes back, so nothing
    /// says "Draft kept", and once the save lands no draft repeats the note.
    #[test]
    fn a_draft_restored_while_a_save_stalls_is_taken_back_once_it_lands() {
        let r = rig_with_short_timeouts();
        r.ctl.fresh_show();
        r.ctl.edited("a");
        let hold = r.st.io.hold();
        r.ctl.save("a");
        hide_after_save(&r, "a");
        r.ctl.fresh_show();
        assert!(r.ctl.restore(""));
        assert_eq!(r.ctl.take_load().as_deref(), Some("a"));
        assert!(r.ctl.release("a"));
        r.ctl.hidden("a");
        assert!(r.heard.said().is_empty(), "the save may still write it all");
        drop(hold);
        land(&r);
        assert!(drafts(&r.st).is_empty());
        assert_eq!((r.heard.said(), note_files(r._d.path()).len()), (vec!["Saved".to_string()], 1));
    }

    /// The notes folder stops answering (held here) as a draft is restored: the restore never waits on it (the drafts are
    /// in this computer's data folder), so the draft is in the editor and out of the list.
    #[test]
    fn a_restore_while_the_notes_folder_stalls_goes_on() {
        let r = rig_with(|st| st.timeouts.draft = ms(20));
        r.st.drafts.push("my draft", None, DraftMode::New, None, None, &[], now()).unwrap().expect("a draft");
        let hold = r.st.io.hold();
        assert!(r.ctl.restore(""));
        assert_eq!(r.ctl.take_load().as_deref().map(str::trim), Some("my draft"));
        assert_eq!(r.ctl.compose().line(), None);
        assert!(drafts(&r.st).is_empty());
        drop(hold);
    }

    /// Over text nothing is restored, and the line says why; the draft stays listed.
    #[test]
    fn a_restore_over_text_is_refused_with_its_line() {
        let r = rig();
        r.st.drafts.push("kept", None, DraftMode::New, None, None, &[], now()).unwrap().expect("a draft");
        r.ctl.fresh_show();
        r.ctl.edited("typed");
        assert!(!r.ctl.restore("typed"));
        assert_eq!(line(&r.ctl), (Some("Editor isn't empty · clear it to restore".into()), true));
        assert_eq!((drafts(&r.st), r.ctl.take_load()), (vec!["kept".to_string()], None));
    }

    /// The ready line never covers another: a blocked line up at a show keeps it waiting, not taken, for a later show
    /// with no line.
    #[test]
    fn the_ready_hint_waits_while_a_blocked_line_is_up() {
        let r = rig();
        r.heard.hints.borrow_mut().push("Nōtrino 0.1.1 is ready".into());
        let shown = |ctl: &ComposeCtl| (line(ctl), ctl.compose().line_button());
        let blocked = "Note couldn't be saved · text kept here";
        r.ctl.compose.borrow_mut().notify(Notice::Blocked(blocked.into()), r.ml.now());
        r.ctl.fresh_show();
        assert_eq!(shown(&r.ctl), ((Some(blocked.into()), true), None));
        r.ctl.hidden("");
        r.ctl.fresh_show();
        assert_eq!(shown(&r.ctl), ((Some(blocked.into()), true), None), "still up");
        r.ctl.compose.borrow_mut().clear_blocked();
        r.ctl.hidden("");
        r.ctl.fresh_show();
        assert_eq!(shown(&r.ctl), ((Some("Nōtrino 0.1.1 is ready".into()), false), Some(LineAction::Restart)));
    }

    // --- ⌘↩: the Slint app's, the new note's part (those that press ⌘↩ and read the editor are the view's)

    /// The notes folder stops answering (held here) during a save: nothing waits for it. The panel lets go at once,
    /// with no line (the save isn't past its limit), the worker isn't stalled, and the save lands later.
    #[test]
    fn a_save_that_stalls_lets_the_panel_go_and_lands_later() {
        let r = rig();
        r.ctl.fresh_show();
        r.ctl.edited("a");
        let hold = r.st.io.hold();
        r.ctl.save("a");
        hide_after_save(&r, "a");
        assert_eq!((r.ctl.compose().line(), r.st.io.stalled()), (None, false));
        assert!(r.heard.said().is_empty() && note_files(r._d.path()).is_empty(), "nothing saved yet");
        drop(hold);
        land(&r);
        assert_eq!(note_files(r._d.path()).len(), 1, "it lands later");
    }

    /// Ruling (fix round 1): a save clears only a current draft holding the text it saved. Text typed in the panel
    /// opened again while it ran, autosaved meanwhile, keeps its copy on disk even before the save lands.
    #[test]
    fn a_late_save_leaves_the_current_draft_of_text_typed_meanwhile() {
        let r = rig();
        r.ctl.fresh_show();
        r.ctl.edited("a");
        let hold = r.st.io.hold();
        r.ctl.save("a");
        hide_after_save(&r, "a");
        r.ctl.fresh_show();
        r.ctl.edited("b");
        r.ctl.compose.borrow_mut().flush_autosave(&r.st); // drafts never wait on the notes folder
        drop(hold);
        r.st.io.settle();
        assert_eq!(current_draft(&r.st).as_deref(), Some("b"));
    }

    /// Two saves sent while the notes folder doesn't answer land in the order sent: the note of "a" is the older.
    #[test]
    fn saves_land_in_send_order() {
        let r = rig();
        let t = chrono::DateTime::parse_from_rfc3339("2026-12-01T10:00:00+01:00").unwrap();
        let hold = r.st.io.hold();
        for (i, text) in ["a", "b"].into_iter().enumerate() {
            r.ctl.set_now(t + chrono::Duration::minutes(i as i64));
            r.ctl.fresh_show();
            r.ctl.edited(text);
            r.ctl.save(text);
            hide_after_save(&r, text);
        }
        drop(hold);
        land(&r);
        assert_eq!(r.heard.said(), ["Saved", "Saved"]);
        let mut notes = notes_created(r._d.path());
        notes.sort_by(|x, y| x.1.cmp(&y.1));
        assert_eq!(notes.iter().map(|n| n.0.as_str()).collect::<Vec<_>>(), ["a", "b"], "{notes:?}");
    }

    /// Lands the first save that came back, as the loop would, leaving the others.
    fn land_first(r: &Rig) {
        let (seq, text, pictures, saved) = r.ctl.came_back.lock().unwrap().remove(0);
        r.ctl.late_saved(seq, text, pictures, saved);
    }

    /// Review Focus 1: two saves in flight, each with its kept draft. Each landing takes back only its own.
    #[test]
    fn two_saves_in_flight_each_take_back_their_own_draft() {
        let r = rig();
        let hold = r.st.io.hold();
        for text in ["a", "b"] {
            r.ctl.fresh_show();
            r.ctl.edited(text);
            r.ctl.save(text);
            hide_after_save(&r, text);
        }
        assert_eq!(drafts(&r.st).len(), 2);
        drop(hold);
        r.st.io.settle();
        land_first(&r);
        assert_eq!(drafts(&r.st), ["b"], "the first took back its own");
        assert_eq!(r.heard.said(), ["Saved"]);
        land(&r);
        assert!(drafts(&r.st).is_empty());
        assert_eq!((r.heard.said(), note_files(r._d.path()).len()), (vec!["Saved".to_string(), "Saved".to_string()], 2));
    }

    /// The notes folder goes away (renamed, held until then) after the hide: the draft stays, and the icon says so with
    /// the way back.
    // Unix only: it moves the notes folder with the rig's index open in it, which Windows refuses (a file is open).
    #[cfg(unix)]
    #[test]
    fn a_failed_save_after_the_hide_leaves_the_draft_and_the_restore_toast() {
        let r = rig();
        r.ctl.fresh_show();
        r.ctl.edited("a");
        let hold = r.st.io.hold();
        r.ctl.save("a");
        hide_after_save(&r, "a");
        let away = r._d.path().with_extension("away");
        std::fs::rename(r._d.path(), &away).unwrap();
        drop(hold);
        land(&r);
        std::fs::rename(&away, r._d.path()).unwrap();
        assert_eq!(r.heard.said(), ["Notes folder isn't available · text kept · ⌥⌘Z to restore"]);
        assert_eq!(drafts(&r.st), ["a"]);
        assert!(note_files(r._d.path()).is_empty());
    }

    /// A save not landed `timeouts.save` (1 s here) after it was sent, with the panel hidden: the icon says so. The limit
    /// runs from the send, and the save, its release and its hide write drafts before the check that it isn't past it
    /// yet: that check holds only while less than the limit went by since before the send, so it never races them.
    #[test]
    fn the_stuck_toast_shows_after_the_limit_with_the_panel_hidden() {
        let limit = Duration::from_secs(1);
        let r = rig_with(|st| st.timeouts.save = limit);
        r.ctl.fresh_show();
        r.ctl.edited("a");
        let hold = r.st.io.hold();
        let before = std::time::Instant::now();
        r.ctl.save("a");
        hide_after_save(&r, "a");
        service::poll_stalled();
        if before.elapsed() < limit {
            assert!(r.heard.said().is_empty(), "not past its limit yet");
        }
        std::thread::sleep((limit + ms(50)).saturating_sub(before.elapsed()));
        service::poll_stalled();
        assert_eq!(r.heard.said(), ["Notes folder isn't responding · text kept · ⌥⌘Z to restore"]);
        drop(hold);
        land(&r);
        assert_eq!(r.heard.said().last().map(String::as_str), Some("Saved"));
    }

    /// The panel opened again before the limit (100 ms here): past it, today's line shows in the panel, and it goes as
    /// the save lands.
    #[test]
    fn the_stuck_line_shows_in_an_open_panel_and_clears_when_the_save_lands() {
        let r = rig_with(|st| st.timeouts.save = ms(100));
        r.ctl.fresh_show();
        r.ctl.edited("a");
        let hold = r.st.io.hold();
        r.ctl.save("a");
        hide_after_save(&r, "a");
        r.ctl.fresh_show();
        std::thread::sleep(ms(150));
        service::poll_stalled();
        assert_eq!(line(&r.ctl), (Some("Notes folder isn't responding · text kept here".into()), true));
        assert!(r.heard.said().is_empty());
        drop(hold);
        land(&r);
        assert_eq!(line(&r.ctl), (Some("Saved".into()), false));
    }

    /// The save runs after the hide that let the show's app context go: the note has the context all the same, the one
    /// the show had as the save went.
    #[test]
    fn a_save_that_runs_after_the_hide_keeps_the_shows_app_context() {
        let r = rig();
        r.ctl.fresh_show();
        r.st.show_ctx.begin(1);
        r.st.show_ctx.set(1, notrino_core::note::AppContext { app: "PyCharm".into(), bundle: None, window: None });
        r.ctl.edited("a");
        let hold = r.st.io.hold();
        r.ctl.save("a");
        hide_after_save(&r, "a");
        assert!(r.st.show_ctx.current().is_none(), "the hide let it go");
        drop(hold);
        land(&r);
        let files = note_files(r._d.path());
        assert_eq!(files.len(), 1);
        let file = std::fs::read_to_string(&files[0]).unwrap();
        assert!(file.contains("app_context:") && file.contains("PyCharm"), "{file}");
    }

    /// `rig_with`, with saves that give up on the notes folder after 20 ms: only held ones, which never answer sooner.
    fn rig_with_short_timeouts() -> Rig {
        rig_with(|st| st.timeouts.save = ms(20))
    }

    /// A save while one is still out past its limit is refused at once: the folder isn't answering. Only the first ever
    /// lands.
    #[test]
    fn a_save_while_one_is_past_its_limit_is_refused() {
        use notrino_app::error::Cause;
        let r = rig_with_short_timeouts();
        r.ctl.edited("a");
        let hold = r.st.io.hold();
        let (_, late) = r.ctl.compose.borrow_mut().save(&r.st, now()).expect("sent");
        std::thread::sleep(ms(30));
        r.ctl.edited("ab");
        let Err(e) = r.ctl.compose.borrow_mut().save(&r.st, now()) else { panic!("not refused") };
        assert_eq!((e.op, e.cause), (Op::SaveNote, Cause::Stalled), "{e}");
        assert_eq!(r.ctl.compose().line(), Some("Notes folder isn't responding · text kept here"));
        assert_eq!(r.ctl.compose().text, "ab");
        drop(hold);
        late.wait().unwrap();
        assert_eq!(note_files(r._d.path()).len(), 1);
    }

    /// Pre-flight R7: a save stalls, Esc keeps the text as a dismissed draft (draft writes never wait on the notes
    /// folder), then the save lands. The saved text never comes back as a draft: the hide's draft goes once the note has
    /// all it holds, "Draft kept" is never said beside "Saved", and the next show is blank, with no line.
    #[test]
    fn a_late_save_after_a_hide_does_not_bring_the_text_back() {
        let r = rig_with_short_timeouts();
        r.ctl.fresh_show();
        r.ctl.edited("a");
        let hold = r.st.io.hold();
        let (seq, late) = r.ctl.compose.borrow_mut().save(&r.st, now()).expect("sent");
        assert!(r.ctl.release("a"), "draft writes don't wait for a stalled folder");
        r.ctl.hidden("a");
        assert_eq!(drafts(&r.st), ["a"], "kept, in case the save fails");
        assert!(r.heard.said().is_empty(), "nothing said yet: the save may still write it");
        drop(hold);
        r.ctl.late_saved(seq, "a".into(), vec![], late.wait());
        assert!(drafts(&r.st).is_empty(), "the note has it all");
        r.ctl.fresh_show();
        assert_eq!(r.ctl.take_load(), None, "blank");
        assert_eq!(r.ctl.compose().line(), None);
        assert_eq!(r.heard.said(), ["Saved"]);
        assert_eq!(note_files(r._d.path()).len(), 1);
    }

    /// As above, with more typed before Esc: the hide's draft holds newer text than the save writes, so it isn't the
    /// save's to take back. "Draft kept" says so as it is kept, and it stays once the save lands.
    #[test]
    fn a_hide_with_newer_text_while_a_save_is_out_keeps_its_draft_and_says_so() {
        let r = rig_with_short_timeouts();
        r.ctl.fresh_show();
        r.ctl.edited("a");
        let hold = r.st.io.hold();
        let (seq, late) = r.ctl.compose.borrow_mut().save(&r.st, now()).expect("sent");
        r.ctl.edited("ab");
        assert!(r.ctl.release("ab"));
        r.ctl.hidden("ab");
        assert_eq!(r.heard.said(), [toast::DRAFT_KEPT]);
        drop(hold);
        r.ctl.late_saved(seq, "a".into(), vec![], late.wait());
        assert_eq!(drafts(&r.st), ["ab"], "newer than the note: it stays");
        assert_eq!(r.heard.said(), [toast::DRAFT_KEPT, "Saved"]);
        assert_eq!(note_files(r._d.path()).len(), 1);
        r.ctl.fresh_show();
        assert_eq!(r.ctl.take_load(), None, "blank");
    }

    /// Nothing to save (blank text): nothing is sent, nothing said, the shell hears nothing, and any line is an error's.
    #[test]
    fn compose_save_error_stays_in_the_footer() {
        let r = rig();
        r.ctl.compose.borrow_mut().on_edit("   ", r.ml.now());
        r.ctl.save("   ");
        assert!(r.heard.said().is_empty() && r.heard.shell.borrow().is_empty());
        assert!(r.ctl.compose().line().is_none() || r.ctl.compose().line_is_error());
    }

    /// The panel for a stall test: its saves on a worker of their own (`IoWorker::new`), three notes indexed, shown.
    fn stall_rig() -> Rig {
        let r = rig_with(|st| st.io = notrino_app::io_worker::IoWorker::new());
        for text in ["note one", "note two", "note three"] {
            let saved = service::save_logic(&r.st, text, None, false, &[], now() - chrono::Duration::seconds(5)).unwrap();
            service::index_saved(&r.st, &saved.rel);
        }
        r.ctl.fresh_show();
        r
    }

    /// ⌘↩ never waits for the notes folder (phase 2's stall tests, spec §1).
    #[test]
    fn stall_folder_panel_save_new() {
        let r = stall_rig();
        r.ctl.edited("a");
        let st = &*r.st;
        notrino_app::stall::on_window("folder_panel_save_new", || st.hold_notes_folder(), || r.ctl.save("a"));
    }

    // --- discarding a reopened draft (the Slint app's `app/draft_discard.rs`; those that press or read an element are
    // the view's)

    /// The prompt for the tests' draft, `my draft`, and the Undo line of its discard.
    pub(crate) const PROMPT: &str = "Discard \"my draft\"?";
    pub(crate) const DISCARDED: &str = "Discarded \"my draft\"";

    /// A pasted picture, as a draft keeps it.
    fn pasted() -> PictureSource {
        PictureSource::Pasted { bytes: Arc::new(b"pasted png".to_vec()), ext: "png".into() }
    }

    /// A real (tiny) PNG, for a draft's screenshot.
    fn screenshot_png() -> Vec<u8> {
        let f = notrino_core::image::Frame { width: 2, height: 2, rgba: vec![200u8; 16].into() };
        notrino_core::image::encode_png(&f).unwrap().to_vec()
    }

    /// Keeps a dismissed draft of a new note, `text` (with `shot` as its screenshot and `pictures`), dismissed `ago`
    /// seconds before now; its id.
    fn seed(st: &AppState, text: &str, shot: Option<&[u8]>, pictures: &[PictureSource], ago: i64) -> String {
        let at = now() - chrono::Duration::seconds(ago);
        let d = st.drafts.push(text, None, DraftMode::New, None, shot, pictures, at).unwrap();
        d.expect("a draft").id.to_string()
    }

    /// Keeps the draft `text` and reopens it into the blank box, as ⌥⌘Z does: it is the newest. The editor takes it.
    fn reopened(r: &Rig, text: &str) {
        seed(&r.st, text, None, &[], 0);
        assert!(r.ctl.restore(""));
        assert_eq!(r.ctl.take_load().as_deref().map(str::trim), Some(text));
        assert!(r.ctl.discard_shown(), "a reopened draft");
    }

    /// The draft `id` reopened into the blank box, as a click on its row does. The editor takes it.
    fn reopened_by_id(r: &Rig, id: String) {
        assert!(r.ctl.restore_draft(Some(id)));
        assert!(r.ctl.take_load().is_some());
    }

    /// The prompt's yes, with `text` in the editor: the box empties.
    fn discarded(r: &Rig, text: &str) {
        r.ctl.discard(text);
        assert_eq!(r.ctl.take_load().as_deref(), Some(""), "the box empties");
    }

    /// The loop's clock past the end of the discard waiting (8 s from its start, on the system's clock), ticked; 8 s
    /// on when none waits.
    fn past_the_wait(r: &Rig) {
        let until = r.ctl.compose().waiting_trash().map(|t| t.until);
        let left = until.map_or(ms(UNDO_DELETE_MS), |u| u.saturating_duration_since(r.ml.now()));
        r.ml.advance(left + TICK);
    }

    /// The entry the discard parked, if any.
    fn parked(st: &AppState) -> Option<String> {
        st.drafts.parked().map(|id| id.to_string())
    }

    /// The dismissed drafts on disk, a parked one among them.
    fn on_disk(st: &AppState) -> usize {
        st.drafts.list().unwrap().len()
    }

    /// Nothing waits for its Undo.
    fn none_waits(ctl: &ComposeCtl) -> bool {
        ctl.compose().waiting_trash().is_none()
    }

    /// The prompt asks only while discard applies, naming the draft by its first line.
    #[test]
    fn the_prompt_names_the_draft_and_asks_only_while_discard_applies() {
        let r = rig();
        r.ctl.fresh_show();
        assert_eq!(r.ctl.discard_question(""), None, "a blank box");
        r.ctl.edited("fresh");
        assert_eq!(r.ctl.discard_question("fresh"), None, "fresh typing");
        r.ctl.edited("");
        reopened(&r, "my draft\nmore");
        assert_eq!(r.ctl.discard_question("my draft\nmore").as_deref(), Some(PROMPT));
        r.ctl.discard("my draft\nmore");
        assert_eq!(r.ctl.compose().line(), Some(DISCARDED));
        assert_eq!(r.ctl.discard_question(""), None, "the box holds nothing now");
    }

    /// Restore draft with text in the box while a discard waits does as it always did (the editor isn't empty): the
    /// discard keeps waiting, out of the list.
    #[test]
    fn restore_with_text_in_the_box_leaves_the_discard_waiting() {
        let r = rig();
        r.ctl.fresh_show();
        reopened(&r, "my draft");
        discarded(&r, "my draft");
        r.ctl.edited("new");
        assert!(!r.ctl.restore("new"));
        assert_eq!((r.ctl.take_load(), r.ctl.compose().text.as_str()), (None, "new"), "the typing stays");
        assert_eq!(line(&r.ctl), (Some("Editor isn't empty · clear it to restore".into()), true));
        assert!(!none_waits(&r.ctl), "the discard keeps waiting");
        assert!(parked(&r.st).is_some());
        assert!(drafts(&r.st).is_empty(), "out of the list");
        past_the_wait(&r);
        assert_eq!(on_disk(&r.st), 0, "the wait over, gone");
    }

    /// Undo puts the draft back in the box with its screenshot and picture, Discard applying again; nothing is parked or
    /// deleted.
    #[test]
    fn undo_puts_it_back_with_its_pictures() {
        let r = rig();
        r.ctl.fresh_show();
        let png = screenshot_png();
        seed(&r.st, "my draft", Some(&png), &[pasted()], 0);
        assert!(r.ctl.restore(""));
        r.ctl.take_load();
        assert!(r.ctl.compose().shot.is_some() && r.ctl.compose().pictures.len() == 1, "the draft's screenshot and picture");
        discarded(&r, "my draft");
        assert!(r.ctl.compose().shot.is_none() && r.ctl.compose().pictures.is_empty(), "they leave the box with it");
        r.ctl.undo_line("");
        assert_eq!(r.ctl.take_load().as_deref().map(str::trim), Some("my draft"));
        assert!(r.ctl.compose().shot.is_some(), "the screenshot");
        assert_eq!(r.ctl.compose().pictures, [pasted()]);
        assert!(r.ctl.discard_shown(), "Discard applies again");
        assert_eq!((parked(&r.st), on_disk(&r.st)), (None, 0), "in the box, not the list");
        assert_eq!((line(&r.ctl), r.ctl.compose().line_button()), ((None, false), None));
        past_the_wait(&r);
        assert_eq!(r.ctl.compose().text.trim(), "my draft", "nothing commits");
        assert_eq!(on_disk(&r.st), 0);
    }

    /// Undo with something typed in the box since: the typing stays, and the draft is a row in the list again.
    #[test]
    fn undo_after_typing_returns_it_as_a_row() {
        let r = rig();
        r.ctl.fresh_show();
        reopened(&r, "my draft");
        discarded(&r, "my draft");
        r.ctl.edited("new");
        r.ctl.undo_line("new");
        assert_eq!((r.ctl.take_load(), r.ctl.compose().text.as_str()), (None, "new"));
        assert_eq!(drafts(&r.st), ["my draft"]);
        assert!(r.ctl.compose().can_restore_new_note(), "Restore draft has it");
        assert_eq!(parked(&r.st), None);
        assert!(!r.ctl.discard_shown(), "the typing is fresh");
        assert_eq!(r.ctl.compose().line_button(), None);
        past_the_wait(&r);
        assert_eq!(drafts(&r.st), ["my draft"], "nothing commits");
    }

    /// Restore draft (⌥⌘Z, ↺, the menu) while a discard waits is its Undo: the discarded draft comes back, not the
    /// newest in the list, and its line goes.
    #[test]
    fn restore_in_the_wait_is_undo() {
        let r = rig();
        r.ctl.fresh_show();
        seed(&r.st, "older", None, &[], 60);
        reopened(&r, "my draft");
        discarded(&r, "my draft");
        assert_eq!(drafts(&r.st), ["older"]);
        assert!(r.ctl.restore(""));
        assert_eq!(r.ctl.take_load().as_deref().map(str::trim), Some("my draft"));
        assert_eq!(drafts(&r.st), ["older"], "still listed");
        assert_eq!((line(&r.ctl), r.ctl.compose().line_button()), ((None, false), None), "no line");
        assert!(none_waits(&r.ctl));
        assert_eq!(parked(&r.st), None);
        assert!(r.ctl.discard_shown());
    }

    /// The panel hiding deletes the discarded draft at once, as quitting does.
    #[test]
    fn hiding_commits_and_quitting_commits() {
        let r = rig();
        r.ctl.fresh_show();
        reopened(&r, "my draft");
        discarded(&r, "my draft");
        r.ctl.hidden("");
        assert_eq!(on_disk(&r.st), 0, "at once");
        assert_eq!(parked(&r.st), None);
        assert!(drafts(&r.st).is_empty());
        r.ctl.fresh_show();
        assert_eq!((line(&r.ctl), r.ctl.compose().line_button()), ((None, false), None), "no Undo at the next show");
        reopened(&r, "another draft");
        discarded(&r, "another draft");
        assert_eq!(r.ctl.flush_drafts(""), 0, "Quit's");
        assert_eq!(on_disk(&r.st), 0);
        assert_eq!(parked(&r.st), None);
        assert_eq!(r.ctl.compose().line_action(), "");
    }

    /// A second discard deletes the first at once; the second waits, out of the list.
    #[test]
    fn a_second_discard_commits_the_first() {
        let r = rig();
        r.ctl.fresh_show();
        let first = seed(&r.st, "first draft", None, &[], 60);
        let second = seed(&r.st, "second draft", None, &[], 0);
        reopened_by_id(&r, first);
        discarded(&r, "first draft");
        reopened_by_id(&r, second);
        discarded(&r, "second draft");
        let disk = r.st.drafts.list().unwrap();
        let texts: Vec<&str> = disk.iter().map(|d| d.text.trim()).collect();
        assert_eq!(texts, ["second draft"], "the first is gone, the second waits");
        assert_eq!(parked(&r.st), Some(disk[0].id.to_string()), "the second's entry is the one parked");
        assert!(drafts(&r.st).is_empty(), "the second is out of the list while it waits");
        assert!(!r.ctl.compose().has_drafts, "none listed: ↺ shows for the Undo alone");
        assert_eq!(r.ctl.compose().line(), Some("Discarded \"second draft\""));
        r.ctl.undo_line("");
        assert_eq!(r.ctl.take_load().as_deref().map(str::trim), Some("second draft"), "Undo brings back the second");
        assert_eq!(on_disk(&r.st), 0);
    }

    /// The park never prunes, and its commit takes only the discarded draft: at the drafts limit, the other drafts stay,
    /// after the wait and after a hide that keeps new typing too (the commit lands before the hide keeps it). (The
    /// Slint app's test also has a note edited on top: 2b's.)
    #[test]
    fn discard_leaves_other_drafts_alone() {
        let keep = |st: &AppState, n: usize| st.set_settings(Settings { drafts_keep: n, ..st.settings.get() });
        let r = rig();
        r.ctl.fresh_show();
        seed(&r.st, "one", None, &[], 120);
        seed(&r.st, "two", None, &[], 60);
        reopened(&r, "my draft");
        keep(&r.st, 2);
        discarded(&r, "my draft");
        assert_eq!(drafts(&r.st), ["two", "one"], "the park pruned none");
        past_the_wait(&r);
        assert_eq!(drafts(&r.st), ["two", "one"], "the commit took only the discarded draft");
        // The hide: typed text and the two others fill the limit; the parked entry, gone first, never counts.
        let r = rig();
        r.ctl.fresh_show();
        seed(&r.st, "one", None, &[], 120);
        seed(&r.st, "two", None, &[], 60);
        reopened(&r, "my draft");
        keep(&r.st, 3);
        discarded(&r, "my draft");
        r.ctl.edited("something new");
        r.ctl.hidden("something new");
        assert_eq!(drafts(&r.st), ["something new", "two", "one"]);
        assert_eq!(on_disk(&r.st), 3);
    }

    /// The drafts folder refusing a second discard's park: the discard waiting before it still waits, out of the list,
    /// and its Undo still brings it back.
    #[test]
    fn a_refused_park_leaves_the_earlier_discard_waiting() {
        let r = rig();
        r.ctl.fresh_show();
        let first = seed(&r.st, "first draft", None, &[], 60);
        let second = seed(&r.st, "second draft", None, &[], 0);
        reopened_by_id(&r, first);
        discarded(&r, "first draft");
        let waiting = r.st.drafts.parked().expect("the first parked");
        reopened_by_id(&r, second);
        r.st.refuse_drafts();
        r.ctl.discard("second draft");
        assert_eq!((r.ctl.take_load(), r.ctl.compose().text.trim()), (None, "second draft"), "the box keeps it");
        assert!(line(&r.ctl).1, "the refusal's line");
        let still = matches!(r.ctl.compose().waiting_trash().map(|t| &t.what), Some(Pending::Draft { id }) if *id == waiting);
        assert!(still, "the first still waits");
        assert_eq!(r.st.drafts.parked(), Some(waiting));
        r.st.allow_drafts();
        assert_eq!(on_disk(&r.st), 1, "the first, on disk");
        assert!(drafts(&r.st).is_empty(), "and out of the list");
        r.ctl.undo_line("second draft");
        assert_eq!(drafts(&r.st), ["first draft"], "a row again: the box holds the second");
        assert_eq!((r.ctl.take_load(), r.ctl.compose().text.trim()), (None, "second draft"));
    }

    /// Typing just before a discard (its autosave still pending) leaves no current draft behind once the draft writer
    /// is done, and no draft at all once the wait is over.
    #[test]
    fn typing_just_before_a_discard_leaves_no_current_draft() {
        let r = rig();
        r.st.draft_writer.start(&r.st); // writes off this thread, as in the app
        r.ctl.fresh_show();
        reopened(&r, "my draft");
        r.ctl.edited("my draftx");
        assert!(r.ctl.compose().needs_tick(), "its autosave is pending");
        discarded(&r, "my draftx");
        assert!(r.st.draft_writer.flush(Duration::from_secs(5)));
        let current = current_draft(&r.st).unwrap_or_default();
        assert!(!current.contains("my draft"), "no current draft: {current:?}");
        past_the_wait(&r);
        assert!(r.st.draft_writer.flush(Duration::from_secs(5)));
        assert_eq!(r.st.drafts.count().unwrap(), 0);
    }

    /// The drafts folder refusing the park: the box keeps the draft, the line says so in red, and nothing waits.
    #[test]
    fn a_refused_park_keeps_the_draft() {
        let r = rig();
        r.ctl.fresh_show();
        reopened(&r, "my draft");
        r.st.refuse_drafts();
        r.ctl.discard("my draft");
        assert_eq!((r.ctl.take_load(), r.ctl.compose().text.as_str()), (None, "my draft"));
        assert_eq!(line(&r.ctl), (Some(DRAFT_BLOCKED.into()), true));
        assert_eq!(r.ctl.compose().line_button(), None);
        assert!(none_waits(&r.ctl));
        assert_eq!(parked(&r.st), None);
        assert!(r.ctl.discard_shown(), "still the draft, to discard once the folder takes it");
        r.st.allow_drafts();
    }

    // --- screenshots (the Slint app's, compose's part; a note's is 2b's)

    /// The screen no test may reach, in place of the platform's (`rig_with` and the view's rig set it). It counts what
    /// it is asked and answers as no screen would: a panic would fail nothing, since `Shots` makes a capturer's panic a
    /// failed capture. `untouched` fails the test once anything was asked.
    #[derive(Default)]
    pub(crate) struct NoScreen(std::sync::atomic::AtomicUsize);

    thread_local! {
        /// The `NoScreen`s made on this thread: a test's, since each test runs on a thread of its own.
        static NO_SCREENS: RefCell<Vec<Arc<NoScreen>>> = const { RefCell::new(Vec::new()) };
    }

    impl NoScreen {
        /// A new one, which `untouched` checks from here on.
        pub(crate) fn watched() -> Arc<NoScreen> {
            let s = Arc::new(NoScreen::default());
            NO_SCREENS.with(|l| l.borrow_mut().push(s.clone()));
            s
        }

        fn asked(&self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// Fails the test when anything was asked of one of its `NoScreen`s. The compose rig checks at its end; the view's,
    /// whose windows outlive the test, at each `settle`.
    pub(crate) fn untouched() {
        let asked: usize = NO_SCREENS.with(|l| l.borrow().iter().map(|s| s.0.load(Ordering::SeqCst)).sum());
        assert_eq!(asked, 0, "a test reached the platform's screen ({asked} calls): give the controller a `Held`");
    }

    impl ScreenCapture for NoScreen {
        fn permission(&self) -> Permission {
            self.asked();
            Permission::Denied
        }
        fn request_permission(&self) -> Permission {
            self.asked();
            Permission::Denied
        }
        fn capture(&self) -> Result<notrino_core::image::Frame, CaptureError> {
            self.asked();
            Err(CaptureError::Unsupported)
        }
    }

    /// A test that reaches the app state's screen fails, though `Shots` makes a capturer's panic a failed capture.
    #[test]
    #[should_panic(expected = "reached the platform's screen")]
    fn a_test_that_reaches_the_screen_fails() {
        let r = rig();
        let _ = r.st.shots.capture(&*r.st.capturer, false, now());
    }

    /// A fake screen whose captures each have a shade of their own, the first taken `first` after it is asked for: tells
    /// one screenshot from another.
    pub(crate) struct Shades {
        n: std::sync::atomic::AtomicUsize,
        first: Duration,
    }

    impl Shades {
        pub(crate) fn new(first: Duration) -> Shades {
            Shades { n: Default::default(), first }
        }
    }

    impl ScreenCapture for Shades {
        fn permission(&self) -> Permission {
            Permission::Granted
        }
        fn request_permission(&self) -> Permission {
            Permission::Granted
        }
        fn capture(&self) -> Result<notrino_core::image::Frame, CaptureError> {
            let i = self.n.fetch_add(1, Ordering::SeqCst);
            if i == 0 {
                std::thread::sleep(self.first);
            }
            Ok(notrino_core::image::Frame { width: 2, height: 2, rgba: vec![(10 + 40 * i) as u8; 16].into() })
        }
    }

    /// A fake screen Screen Recording isn't allowed on, nor will be when asked.
    fn denied() -> FakeCapture {
        FakeCapture { perm: Mutex::new(Permission::Denied), after_request: Permission::Denied, ..FakeCapture::granted() }
    }

    /// A fake screen whose captures Screen Recording, turned off since, refuses (`CaptureError::Revoked`).
    struct TurnedOff;

    impl ScreenCapture for TurnedOff {
        fn permission(&self) -> Permission {
            Permission::Granted
        }
        fn request_permission(&self) -> Permission {
            Permission::Granted
        }
        fn capture(&self) -> Result<notrino_core::image::Frame, CaptureError> {
            Err(CaptureError::Revoked)
        }
    }

    /// A capture asked for and not taken yet: its handle, whether it is a retake, and where its result goes.
    type Ask = (Arc<Asked>, bool, ShotLand);

    /// A capture under way on a thread of its own, and where its result goes.
    type Taking = (std::thread::JoinHandle<Result<ShotDto, CaptureError>>, ShotLand);

    /// The screenshots a controller asks for (`ShotRunner`), each held until the test takes it: here (`take`), or on a
    /// thread of its own (`start`), whose result lands here once the test waits for it (`join`), as the app's loop lands
    /// it. Each is taken from `screen`, a fake, never the real screen, as the app's runner takes one
    /// (`service::capture_asked_logic`, with `screen` for `st.capturer`).
    pub(crate) struct Held {
        st: Arc<AppState>,
        screen: Arc<dyn ScreenCapture>,
        waiting: RefCell<Vec<Ask>>,
        running: RefCell<Vec<Taking>>,
        /// Each capture asked for: whether it was a retake.
        pub(crate) asked: RefCell<Vec<bool>>,
    }

    impl Held {
        /// What takes `ctl`'s screenshots from here on, from `screen`.
        pub(crate) fn on(ctl: &ComposeCtl, st: &Arc<AppState>, screen: impl ScreenCapture + 'static) -> Rc<Held> {
            Held::over(ctl, st, Arc::new(screen))
        }

        /// `on`, with a screen the test keeps too.
        pub(crate) fn over(ctl: &ComposeCtl, st: &Arc<AppState>, screen: Arc<dyn ScreenCapture>) -> Rc<Held> {
            let held = Rc::new(Held { st: st.clone(), screen, waiting: RefCell::default(), running: RefCell::default(), asked: RefCell::default() });
            let h = held.clone();
            ctl.set_shot_runner(Rc::new(move |asked, retake, land| {
                h.asked.borrow_mut().push(retake);
                h.waiting.borrow_mut().push((asked, retake, land));
            }));
            held
        }

        /// Takes each screenshot waiting, here, and lands it.
        pub(crate) fn take(&self) {
            for (asked, retake, land) in self.waiting.take() {
                land(capture(&self.st, &*self.screen, &asked, retake));
            }
        }

        /// Starts taking each screenshot waiting, each on a thread of its own.
        pub(crate) fn start(&self) {
            for (asked, retake, land) in self.waiting.take() {
                let (st, screen) = (self.st.clone(), self.screen.clone());
                let t = std::thread::spawn(move || capture(&st, &*screen, &asked, retake));
                self.running.borrow_mut().push((t, land));
            }
        }

        /// Waits for those `start` started, and lands each, in the order they were asked for.
        pub(crate) fn join(&self) {
            for (t, land) in self.running.take() {
                land(t.join().unwrap());
            }
        }

        /// Those started and waiting, taken and landed.
        pub(crate) fn land(&self) {
            self.join();
            self.take();
        }
    }

    fn capture(st: &AppState, screen: &dyn ScreenCapture, asked: &Asked, retake: bool) -> Result<ShotDto, CaptureError> {
        st.shots.capture_asked(asked, screen, retake, now()).map(|s| ShotDto::from(&s))
    }

    /// The screenshots the notes under `root` hold, by the note's first line, in its order.
    fn screenshots_by_note(root: &Path) -> Vec<(String, Vec<u8>)> {
        let mut out = Vec::new();
        for p in note_files(root) {
            let body = notrino_core::frontmatter::parse(&std::fs::read_to_string(&p).unwrap()).unwrap().body;
            let Some(at) = body.find("](") else { continue };
            let end = body[at..].find(')').map_or(body.len(), |e| at + e);
            let png = std::fs::read(p.parent().unwrap().join(&body[at + 2..end])).unwrap();
            out.push((body.lines().next().unwrap_or_default().to_string(), png));
        }
        out.sort();
        out
    }

    /// The panel's dismissed drafts, newest first.
    fn kept(st: &AppState) -> Vec<service::DraftDto> {
        service::list_drafts_logic(st).unwrap()
    }

    /// A finished screenshot is taken as the save goes: the hide that follows clears the pending one, and the note has
    /// it all the same.
    #[test]
    fn a_save_with_a_screenshot_takes_it_before_the_hide() {
        let r = rig();
        let shots = Held::on(&r.ctl, &r.st, FakeCapture::granted());
        r.ctl.fresh_show();
        r.ctl.toggle_shot();
        shots.land();
        r.ctl.edited("a");
        let hold = r.st.io.hold();
        r.ctl.save("a");
        hide_after_save(&r, "a");
        assert!(r.st.shots.take(Duration::ZERO).is_none(), "taken by the save, none pending");
        drop(hold);
        land(&r);
        assert_eq!(r.heard.said(), ["Saved"], "not \"no screenshot\"");
        let f = notes_created(r._d.path());
        assert!(f.len() == 1 && f[0].0.contains("screen-"), "{f:?}");
    }

    /// 📷 pressed just before ⌘↩, the capture still being taken (slow here): the save claims it, the hide leaves it
    /// alone, and the note has it once the capture finished.
    #[test]
    fn a_capture_in_flight_at_save_is_claimed_not_dropped() {
        let r = rig();
        let shots = Held::on(&r.ctl, &r.st, FakeCapture { delay: ms(200), ..FakeCapture::granted() });
        r.ctl.fresh_show();
        r.ctl.edited("a");
        let hold = r.st.io.hold();
        r.ctl.toggle_shot();
        shots.start();
        std::thread::sleep(ms(50)); // the capture is under way
        r.ctl.save("a");
        hide_after_save(&r, "a");
        shots.join();
        drop(hold);
        land(&r);
        assert_eq!(r.heard.said(), ["Saved"], "not \"no screenshot\"");
        let f = notes_created(r._d.path());
        assert!(f.len() == 1 && f[0].0.contains("screen-"), "{f:?}");
    }

    /// I1: a claimed capture whose save fails after the hide comes back with the text: the kept draft has it, nothing is
    /// left pending for the next show, and ⌥⌘Z brings back both.
    // Unix only: it moves the notes folder with the rig's index open in it, which Windows refuses (a file is open).
    #[cfg(unix)]
    #[test]
    fn a_claimed_capture_whose_save_fails_after_the_hide_comes_back_with_its_draft() {
        let r = rig();
        let shots = Held::on(&r.ctl, &r.st, Shades::new(ms(200)));
        r.ctl.fresh_show();
        r.ctl.edited("a");
        let hold = r.st.io.hold();
        r.ctl.toggle_shot();
        shots.start();
        std::thread::sleep(ms(50)); // under way
        r.ctl.save("a");
        hide_after_save(&r, "a");
        shots.land();
        let away = r._d.path().with_extension("away");
        std::fs::rename(r._d.path(), &away).unwrap();
        drop(hold);
        land(&r);
        std::fs::rename(&away, r._d.path()).unwrap();
        assert_eq!(r.heard.said(), ["Notes folder isn't available · text kept · ⌥⌘Z to restore"]);
        let kept = kept(&r.st);
        assert!(kept.len() == 1 && kept[0].text.trim() == "a" && kept[0].has_screenshot, "{kept:?}");
        assert!(r.st.shots.take(Duration::ZERO).is_none(), "nothing pending for the next show");
        r.ctl.fresh_show();
        assert!(r.ctl.restore(""));
        assert_eq!(r.ctl.take_load().as_deref(), Some("a"));
        assert!(r.ctl.compose().shot.is_some(), "with its screenshot");
    }

    /// I3: a claimed screenshot is its save's, even while that save waits behind a held worker and the panel opens again,
    /// its precapture and 📷 taking screenshots of their own: each note has its own.
    #[test]
    fn a_claimed_screenshot_is_its_saves_while_the_next_show_takes_its_own() {
        let r = rig();
        let screen: Arc<dyn ScreenCapture> = Arc::new(Shades::new(ms(200)));
        let shots = Held::over(&r.ctl, &r.st, screen.clone());
        r.ctl.fresh_show();
        r.ctl.edited("a");
        let hold = r.st.io.hold();
        r.ctl.toggle_shot();
        shots.start();
        std::thread::sleep(ms(50)); // under way
        r.ctl.save("a");
        hide_after_save(&r, "a");
        shots.land();
        r.ctl.fresh_show();
        assert!(notrino_app::capture::precapture(&r.st.shots, &*screen, true, r.st.shots.gen(), now()), "the new show's precapture");
        r.ctl.toggle_shot();
        shots.land();
        assert!(r.ctl.compose().shot.is_some(), "the new show's chip");
        r.ctl.edited("b");
        r.ctl.save("b");
        hide_after_save(&r, "b");
        drop(hold);
        land(&r);
        assert_eq!(r.heard.said(), ["Saved", "Saved"], "neither went without");
        let by_note = screenshots_by_note(r._d.path());
        assert_eq!(by_note.iter().map(|(t, _)| t.as_str()).collect::<Vec<_>>(), ["a", "b"]);
        assert_ne!(by_note[0].1, by_note[1].1, "each has its own");
    }

    /// Review B3: a save that took the screenshot stalls (the notes folder stops answering mid-save: blocked here right
    /// after it took the screenshot), the hide follows, then the save fails. The hide kept the text as a dismissed draft
    /// with the screenshot the save took (so a quit or a crash meanwhile loses neither); the copy the failed save hands
    /// back is dropped, nothing says the screenshot is lost, the icon says how to get it back, and a restore brings back
    /// the text with the screenshot pending again.
    #[test]
    fn a_late_save_that_fails_after_a_hide_gives_its_screenshot_back() {
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let r = rig_with(|st| {
            // The save waits in its job for `go`: on the I/O worker's own thread.
            st.io = notrino_app::io_worker::IoWorker::new();
            st.timeouts.save = ms(20);
            *st.shot_taken_hook.lock().unwrap() = Some(Box::new(move || {
                let _ = wait.recv();
            }));
        });
        let shots = Held::on(&r.ctl, &r.st, FakeCapture::granted());
        r.ctl.fresh_show();
        r.ctl.toggle_shot();
        shots.land();
        r.ctl.edited("a");
        let (seq, late) = r.ctl.compose.borrow_mut().save(&r.st, now()).expect("sent");
        // Once it runs, the save fails: its year folder can't be made.
        std::fs::write(r._d.path().join(now().format("%Y").to_string()), "in the way").unwrap();
        assert!(r.ctl.release("a"));
        r.ctl.hidden("a");
        assert!(kept(&r.st)[0].has_screenshot, "the hide kept the save's too");
        go.send(()).unwrap();
        r.ctl.late_saved(seq, "a".into(), vec![], late.wait());
        assert!(note_files(r._d.path()).is_empty());
        let kept = kept(&r.st);
        assert!(kept.len() == 1 && kept[0].text.trim() == "a" && kept[0].has_screenshot, "its draft has it: {kept:?}");
        assert_eq!(r.heard.said(), ["Note couldn't be saved · text kept · ⌥⌘Z to restore"], "nothing says it is lost");
        r.ctl.fresh_show();
        assert_eq!(r.ctl.take_load(), None, "blank");
        assert!(r.ctl.restore(""));
        assert_eq!(r.ctl.take_load().as_deref().map(str::trim), Some("a"));
        assert!(r.ctl.compose().shot.is_some());
        assert!(r.st.shots.take(Duration::ZERO).is_some(), "pending again: a save attaches it");
    }

    /// Final review I2: a screenshot alone (no text), its save failing after the hide: the hide's draft kept the
    /// screenshot the save took, so the icon's way back is true, and ⌥⌘Z brings the screenshot back.
    // Unix only: it moves the notes folder with the rig's index open in it, which Windows refuses (a file is open).
    #[cfg(unix)]
    #[test]
    fn a_screenshot_alone_whose_save_fails_after_the_hide_comes_back_with_restore() {
        let r = rig();
        let shots = Held::on(&r.ctl, &r.st, FakeCapture::granted());
        r.ctl.fresh_show();
        r.ctl.toggle_shot();
        shots.land();
        let hold = r.st.io.hold();
        r.ctl.save("");
        hide_after_save(&r, "");
        let away = r._d.path().with_extension("away");
        std::fs::rename(r._d.path(), &away).unwrap();
        drop(hold);
        land(&r);
        std::fs::rename(&away, r._d.path()).unwrap();
        assert_eq!(r.heard.said(), ["Notes folder isn't available · text kept · ⌥⌘Z to restore"]);
        let kept = kept(&r.st);
        assert!(kept.len() == 1 && kept[0].has_screenshot, "{kept:?}");
        r.ctl.fresh_show();
        assert!(r.ctl.restore(""));
        assert!(r.ctl.compose().shot.is_some(), "the screenshot is back");
        assert!(r.st.shots.take(Duration::ZERO).is_some(), "pending again: a save attaches it");
    }

    /// Final review I2 (T6 M9): a save not landed by its limit (100 ms here) with the panel hidden, but no kept draft
    /// holds what it saves (a screenshot alone, which the drafts folder refused at the hide: the hide holds it for the
    /// next show). The icon promises no ⌥⌘Z: the panel's own line waits for the next show, which brings it back.
    #[test]
    fn the_stuck_line_promises_no_restore_without_a_kept_draft() {
        let r = rig_with(|st| st.timeouts.save = ms(100));
        let shots = Held::on(&r.ctl, &r.st, FakeCapture::granted());
        r.ctl.fresh_show();
        r.ctl.toggle_shot();
        shots.land();
        r.st.refuse_drafts();
        let hold = r.st.io.hold();
        r.ctl.save("");
        hide_after_save(&r, "");
        std::thread::sleep(ms(150));
        service::poll_stalled();
        assert!(r.heard.said().iter().all(|t| !t.contains("⌥⌘Z")), "{:?}", r.heard.said());
        assert_eq!(r.ctl.compose().line(), Some("Notes folder isn't responding · text kept here"));
        assert!(r.ctl.compose().retained.as_ref().is_some_and(|k| k.shot.is_some()), "the next show brings it back");
        drop(hold);
        land(&r);
        r.st.allow_drafts();
    }

    /// One screenshot at a time: a press, or the shortcut, while one is being taken asks again, as the Slint app's
    /// compose does, but takes no other (`Shots::capture_asked` waits for the one under way and gives it back): the chip
    /// shows that one. Once it landed, a press takes it off, and the next takes another. (The Slint app's test presses
    /// on a note being edited, whose screenshots are 2b's.)
    #[cfg(target_os = "macos")]
    #[test]
    fn a_second_press_while_one_runs_starts_nothing() {
        let r = rig();
        let screen = Arc::new(FakeCapture { delay: ms(100), ..FakeCapture::granted() });
        let shots = Held::over(&r.ctl, &r.st, screen.clone());
        r.ctl.fresh_show();
        r.ctl.toggle_shot();
        shots.start();
        std::thread::sleep(ms(30)); // under way
        r.ctl.toggle_shot();
        r.ctl.request_shot();
        assert_eq!(shots.asked.borrow().len(), 3, "each asks again");
        shots.start();
        shots.land();
        assert_eq!(screen.captures.load(Ordering::SeqCst), 1, "one screenshot taken");
        assert!(r.ctl.compose().shot.is_some(), "on the chip");
        r.ctl.toggle_shot();
        assert!(r.ctl.compose().shot.is_none(), "taken off");
        r.ctl.toggle_shot();
        shots.land();
        assert_eq!(screen.captures.load(Ordering::SeqCst), 2, "once it landed, another");
        assert!(r.ctl.compose().shot.is_some());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_screenshot_hotkey_captures_only_without_a_shot() {
        let r = rig();
        let shots = Held::on(&r.ctl, &r.st, FakeCapture::granted());
        assert!(r.ctl.request_shot());
        assert_eq!(*shots.asked.borrow(), [false]);
        r.ctl.compose.borrow_mut().shot = Some(ShotDto { thumb: String::new(), captured: String::new() });
        assert!(!r.ctl.request_shot());
        assert_eq!(shots.asked.borrow().len(), 1, "none started");
    }

    /// Auto-screenshot on (`screenshot_default`): a show captures one as 📷 would. Turned off and on again by the ⋯
    /// menu's row, it captures only while none is attached.
    #[cfg(target_os = "macos")]
    #[test]
    fn auto_screenshot_captures_at_the_show_and_when_turned_on_with_none_attached() {
        let r = rig_with(|st| st.settings.set(Settings { screenshot_default: true, ..st.settings.get() }));
        let shots = Held::on(&r.ctl, &r.st, FakeCapture::granted());
        r.ctl.fresh_show();
        assert_eq!(*shots.asked.borrow(), [false], "as 📷 would");
        shots.land();
        assert!(r.ctl.compose().shot.is_some());
        r.ctl.toggle_auto_shot();
        r.ctl.toggle_auto_shot();
        assert_eq!(shots.asked.borrow().len(), 1, "one is attached");
        r.ctl.toggle_shot();
        r.ctl.toggle_auto_shot();
        assert!(!r.ctl.compose().auto_shot);
        r.ctl.toggle_auto_shot();
        assert_eq!(shots.asked.borrow().len(), 2, "none attached: one is taken");
        r.ctl.hidden("");
        r.st.settings.set(Settings { screenshot_default: false, ..r.st.settings.get() });
        r.ctl.fresh_show();
        assert_eq!(shots.asked.borrow().len(), 2, "off: the show takes none");
    }

    /// A capture that fails says so in the panel's line, and the next press tries again. (The Slint app's test captures
    /// for a note being edited: 2b's.)
    #[test]
    fn a_failed_capture_says_so() {
        let r = rig();
        let shots = Held::on(&r.ctl, &r.st, denied());
        r.ctl.fresh_show();
        r.ctl.toggle_shot();
        shots.land();
        assert_eq!(line(&r.ctl).0.as_deref(), Some("Screen recording isn't allowed · allow it in System Settings"));
        assert!(r.ctl.compose().shot.is_none());
        r.ctl.toggle_shot();
        assert_eq!(shots.asked.borrow().len(), 2, "the next press tries again");
    }

    /// A failure from an earlier show says nothing: the panel hid and showed again before the capture failed.
    #[test]
    fn a_failed_capture_from_an_earlier_show_says_nothing() {
        let r = rig();
        let shots = Held::on(&r.ctl, &r.st, denied());
        r.ctl.fresh_show();
        r.ctl.toggle_shot();
        r.ctl.hidden("");
        r.ctl.fresh_show();
        shots.land();
        assert_eq!(line(&r.ctl), (None, false), "nothing in the new show");
        assert!(r.heard.said().is_empty(), "nor on the icon: {:?}", r.heard.said());
    }

    /// Screen Recording turned off: the capture says so once a session; later ones don't say it again.
    #[test]
    fn a_revoked_capture_is_said_once_per_session() {
        const OFF: &str = "Screen recording was turned off · turn it on in System Settings";
        let r = rig();
        let shots = Held::on(&r.ctl, &r.st, TurnedOff);
        r.ctl.fresh_show();
        r.ctl.toggle_shot();
        shots.land();
        assert_eq!(line(&r.ctl).0.as_deref(), Some(OFF));
        r.ctl.hidden("");
        r.ctl.fresh_show();
        assert_eq!(line(&r.ctl), (None, false), "the last show's line is over");
        r.ctl.toggle_shot();
        shots.land();
        assert_eq!(line(&r.ctl), (None, false), "said once a session");
        assert!(r.heard.said().is_empty(), "nor on the icon: {:?}", r.heard.said());
    }

    /// Before the app gives what takes them, a screenshot asked for takes none: it says they aren't supported here.
    #[test]
    fn without_a_runner_no_screenshot_is_taken() {
        let r = rig();
        r.ctl.fresh_show();
        r.ctl.toggle_shot();
        r.ml.run_posted();
        assert_eq!(line(&r.ctl).0.as_deref(), Some("Screenshots aren't supported here · notes save without them"));
        assert!(r.ctl.compose().shot.is_none());
    }

    // --- each show's work off the UI thread (the Slint app's `spawn_show_hooks`)

    /// A show's jobs (`ShowHooks`), each held until the test runs it, over a fake screen and a lookup that knows one app:
    /// pid 42, PyCharm.
    pub(crate) struct ShowJobs {
        jobs: Rc<RefCell<Vec<Job>>>,
        /// The pids looked up.
        pub(crate) looked_up: Arc<Mutex<Vec<i32>>>,
    }

    impl ShowJobs {
        /// What `ctl`'s shows start from here on, from `screen`.
        pub(crate) fn on(ctl: &ComposeCtl, screen: Arc<dyn ScreenCapture>) -> ShowJobs {
            let (jobs, looked_up) = (Rc::<RefCell<Vec<_>>>::default(), Arc::new(Mutex::new(Vec::new())));
            let (j, l) = (jobs.clone(), looked_up.clone());
            ctl.set_show_hooks(ShowHooks {
                screen,
                app_context: Arc::new(move |pid| {
                    l.lock().unwrap().push(pid);
                    (pid == 42).then(|| AppContext { app: "PyCharm".into(), bundle: Some("com.jetbrains.pycharm".into()), window: None })
                }),
                spawn: Rc::new(move |job| j.borrow_mut().push(job)),
            });
            ShowJobs { jobs, looked_up }
        }

        /// Runs each job started so far, on a thread of its own, as the app does. How many there were.
        pub(crate) fn run(&self) -> usize {
            let jobs = self.jobs.take();
            let n = jobs.len();
            for job in jobs {
                std::thread::spawn(job).join().unwrap();
            }
            n
        }
    }

    fn taken(screen: &Shades) -> usize {
        screen.n.load(Ordering::SeqCst)
    }

    /// Each show takes the screen as it is then, in the background (`precapture`, on by default): 📷 attaches that one at
    /// once, and takes no other. With `precapture` off, a show takes none, and 📷 takes its own.
    #[cfg(target_os = "macos")]
    #[test]
    fn each_show_takes_the_screen_so_the_camera_attaches_it_at_once() {
        let r = rig();
        let screen = Arc::new(Shades::new(Duration::ZERO));
        let (show, shots) = (ShowJobs::on(&r.ctl, screen.clone()), Held::over(&r.ctl, &r.st, screen.clone()));
        r.ctl.fresh_show();
        r.ctl.shown(None);
        assert_eq!((show.run(), taken(&screen)), (1, 1), "the show took it");
        r.ctl.toggle_shot();
        shots.take();
        assert!(r.ctl.compose().shot.is_some(), "on the chip");
        assert_eq!(taken(&screen), 1, "the show's: no other taken");
        r.ctl.hidden("");
        r.st.settings.set(Settings { precapture: false, ..r.st.settings.get() });
        r.ctl.fresh_show();
        r.ctl.shown(None);
        show.run();
        assert_eq!(taken(&screen), 1, "off: the show takes none");
        r.ctl.toggle_shot();
        shots.take();
        assert_eq!(taken(&screen), 2, "📷 takes its own");
    }

    /// A show whose draft brought its screenshot back takes none: that one is pending, and a precapture would replace it.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_show_whose_draft_brought_a_screenshot_back_takes_none() {
        let r = rig();
        let screen = Arc::new(Shades::new(Duration::ZERO));
        let (show, shots) = (ShowJobs::on(&r.ctl, screen.clone()), Held::over(&r.ctl, &r.st, screen.clone()));
        r.ctl.fresh_show();
        r.ctl.toggle_shot();
        shots.take();
        r.ctl.edited("keep this");
        block_dismissed_drafts(&r.st);
        r.ctl.hidden("keep this");
        let kept = r.ctl.compose().retained.as_ref().and_then(|k| k.shot.clone()).expect("held for the next show");
        r.ctl.fresh_show();
        assert!(r.ctl.compose().shot.is_some(), "the draft brought it back");
        r.ctl.shown(Some(42));
        assert_eq!(show.run(), 1, "the app's lookup alone");
        assert_eq!(taken(&screen), 1, "no other taken");
        assert_eq!(r.st.shots.take(Duration::ZERO).map(|s| s.thumb), Some(kept.thumb), "the one brought back is pending");
    }

    /// The app that had the keyboard before the show is looked up off this thread, and the note saved has it.
    #[test]
    fn the_app_with_the_keyboard_before_the_show_is_saved_with_the_note() {
        let r = rig_with(|st| st.settings.set(Settings { precapture: false, ..st.settings.get() }));
        let show = ShowJobs::on(&r.ctl, Arc::new(Shades::new(Duration::ZERO)));
        r.ctl.fresh_show();
        r.ctl.shown(Some(42));
        assert!(r.st.show_ctx.current().is_none(), "not on this thread");
        show.run();
        assert_eq!(*show.looked_up.lock().unwrap(), [42]);
        r.ctl.edited("a");
        r.ctl.save("a");
        hide_after_save(&r, "a");
        land(&r);
        let files = note_files(r._d.path());
        assert_eq!(files.len(), 1);
        let file = std::fs::read_to_string(&files[0]).unwrap();
        assert!(file.contains("app_context:") && file.contains("PyCharm"), "{file}");
    }

    /// A show's jobs that run after it ended do nothing: no screen taken, no app kept, whether the panel hid first or
    /// another show began. Without the app's hooks a show starts none.
    #[test]
    fn a_show_that_ended_takes_no_screen_and_keeps_no_app() {
        let r = rig();
        r.ctl.fresh_show();
        r.ctl.shown(Some(42));
        r.ctl.hidden("");
        let screen = Arc::new(Shades::new(Duration::ZERO));
        let show = ShowJobs::on(&r.ctl, screen.clone());
        assert_eq!(show.run(), 0, "none started without the app's hooks");
        r.ctl.fresh_show();
        r.ctl.shown(Some(42));
        r.ctl.hidden("");
        show.run();
        assert!(r.st.show_ctx.current().is_none() && r.st.shots.take(Duration::ZERO).is_none(), "hidden first");
        assert_eq!(taken(&screen), 0);
        r.ctl.fresh_show();
        r.ctl.shown(Some(42));
        r.ctl.hidden("");
        r.ctl.fresh_show();
        r.ctl.shown(None);
        show.run();
        assert!(r.st.show_ctx.current().is_none(), "another show began first: that app isn't this one's");
        assert_eq!(taken(&screen), usize::from(SHOTS), "only the live show's precapture took the screen");
    }

    // --- pictures: saves carrying them (the Slint app's, compose's part; those under a note are 2b's)

    /// A picture file `name` outside the notes folder, as a compose picture.
    fn source_picture(dir: &tempfile::TempDir, name: &str) -> PictureSource {
        std::fs::write(dir.path().join(name), format!("picture bytes of {name}")).unwrap();
        PictureSource::File(dir.path().join(name))
    }

    /// A picture from `src` and a screenshot (taken by `shots`) attached to compose, and `text` typed.
    fn compose_with_shot(r: &Rig, shots: &Held, src: &tempfile::TempDir, text: &str) {
        r.ctl.take_pictures(Incoming::Files(vec![dir_file(&source_picture(src, "a.heic"))]));
        assert_eq!(r.ctl.compose().pictures.len(), 1, "attached");
        r.ctl.toggle_shot();
        shots.land();
        r.ctl.edited(text);
    }

    /// The path of a picture file.
    fn dir_file(p: &PictureSource) -> PathBuf {
        let PictureSource::File(f) = p else { unreachable!("a file") };
        f.clone()
    }

    /// The next note's year folder can't be made: a save fails once it runs.
    fn block_saves(root: &Path) {
        std::fs::write(root.join(now().format("%Y").to_string()), "in the way").unwrap();
    }

    /// Waits until the copy thread has run all that was sent to it so far.
    fn copies_done(st: &AppState) {
        let (tx, rx) = std::sync::mpsc::channel();
        st.copies.send(move || {
            let _ = tx.send(());
        });
        rx.recv().unwrap();
    }

    /// What the copy thread was sent ran, and what came back landed (`land`).
    fn land_copied(r: &Rig) {
        copies_done(&r.st);
        land(r);
    }

    /// Quit's flush, in the shell host's order (`ShellHost::finish_quit`), with nothing in the editor.
    fn quit(r: &Rig) {
        assert!(r.st.io.drain(r.st.timeouts.save));
        r.ctl.land_came_back();
        assert!(r.st.draft_writer.flush(r.st.timeouts.draft));
        r.ctl.flush_drafts("");
    }

    /// `rig`, with screenshots taken from a fake screen.
    fn rig_with_shots() -> (Rig, Rc<Held>) {
        let r = rig();
        let shots = Held::on(&r.ctl, &r.st, FakeCapture::granted());
        (r, shots)
    }

    /// ⌘↩ with pictures attached hides the panel at once, as a save that is done does, though their copy runs on (held
    /// here, as a large file's would hold it): the hide takes the text and pictures into a draft kept in case the save
    /// fails, and nothing is said yet. Once it lands, that draft goes (the note has it all), the icon says "Saved" and
    /// that a picture was left out, and the next show is blank.
    #[test]
    fn a_save_carrying_pictures_hides_the_panel_at_once() {
        let r = rig();
        r.ctl.fresh_show();
        let src = tempfile::tempdir().unwrap();
        let gone = PictureSource::File(src.path().join("gone.png"));
        r.ctl.compose.borrow_mut().add_pictures(vec![source_picture(&src, "a.heic"), gone]);
        r.ctl.edited("a");
        let go = attach::hold_copy_thread(&r.st);
        r.ctl.save("a");
        hide_after_save(&r, "a");
        assert_eq!((r.ctl.compose().text.as_str(), r.ctl.compose().pictures.len()), ("", 0), "the hide took them");
        assert_eq!(drafts(&r.st), ["a"], "kept, in case the save fails");
        assert!(r.heard.said().is_empty(), "nothing said yet: the save may still write it all");
        drop(go);
        land_copied(&r);
        assert!(drafts(&r.st).is_empty(), "the note has it all");
        assert_eq!(r.heard.said(), ["Saved", "Couldn't attach gone.png · it's gone"]);
        assert_eq!(note_files(r._d.path()).len(), 1);
        r.ctl.fresh_show();
        assert_eq!((r.ctl.take_load(), r.ctl.compose().pictures.len(), line(&r.ctl)), (None, 0, (None, false)));
        assert!(!r.ctl.compose().has_drafts);
    }

    /// A picture and a screenshot, no text: ⌘↩ hides the panel at once all the same. Opened again while they copy, with
    /// a screenshot taken in that show, the landing leaves that screenshot and the blank editor be, and no draft is left.
    #[test]
    fn a_save_of_pictures_alone_hides_and_leaves_a_newer_shows_screenshot() {
        let (r, shots) = rig_with_shots();
        r.ctl.fresh_show();
        let src = tempfile::tempdir().unwrap();
        compose_with_shot(&r, &shots, &src, "");
        let go = attach::hold_copy_thread(&r.st);
        r.ctl.save("");
        hide_after_save(&r, "");
        assert_eq!(kept(&r.st).len(), 1);
        r.ctl.fresh_show();
        r.ctl.toggle_shot();
        shots.land();
        drop(go);
        land_copied(&r);
        assert_eq!((line(&r.ctl).0.as_deref(), note_files(r._d.path()).len()), (Some("Saved"), 1));
        assert!(kept(&r.st).is_empty());
        assert!(r.ctl.compose().shot.is_some(), "the newer show's screenshot stays");
        assert_eq!(r.ctl.take_load(), None, "the editor stays blank");
        assert!(r.st.shots.take(Duration::ZERO).is_some(), "pending: a save attaches it");
    }

    /// As above with text, and the save fails once it runs, after the hide: nothing is lost. The draft the hide kept has
    /// the text, the picture and the screenshot, and "Draft kept" says so on the icon. The save's line waits for the
    /// next show, where a restore brings it all back.
    #[test]
    fn a_save_carrying_pictures_that_fails_after_its_hide_keeps_it_all_as_a_draft() {
        let (r, shots) = rig_with_shots();
        r.ctl.fresh_show();
        let src = tempfile::tempdir().unwrap();
        compose_with_shot(&r, &shots, &src, "a");
        let go = attach::hold_copy_thread(&r.st);
        r.ctl.save("a");
        hide_after_save(&r, "a");
        block_saves(r._d.path());
        drop(go);
        land_copied(&r);
        assert_eq!(note_files(r._d.path()).len(), 0);
        let kept = kept(&r.st);
        assert!(kept.len() == 1 && kept[0].text.trim() == "a" && kept[0].has_screenshot, "its draft has it all: {kept:?}");
        assert_eq!(r.heard.said(), [toast::DRAFT_KEPT]);
        r.ctl.fresh_show();
        assert_eq!(r.ctl.take_load(), None, "blank");
        assert!(line(&r.ctl).1, "{:?}", line(&r.ctl));
        assert!(r.ctl.restore(""));
        assert_eq!(r.ctl.take_load().as_deref().map(str::trim), Some("a"));
        assert_eq!(r.ctl.compose().pictures.len(), 1, "the picture is back");
        assert!(r.ctl.compose().shot.is_some(), "and the screenshot");
    }

    /// As above, but the save fails at once, before the hide (the copy thread idle, the notes folder refusing): the
    /// screenshot it hands back is pending again in the show that is ending. The hide's draft keeps it all the same, and
    /// "Draft kept" says so once the save lands.
    #[test]
    fn a_save_carrying_pictures_that_fails_before_its_hide_keeps_its_screenshot() {
        let (r, shots) = rig_with_shots();
        r.ctl.fresh_show();
        let src = tempfile::tempdir().unwrap();
        compose_with_shot(&r, &shots, &src, "a");
        block_saves(r._d.path());
        r.ctl.save("a");
        copies_done(&r.st);
        hide_after_save(&r, "a");
        land(&r);
        let kept = kept(&r.st);
        assert!(kept.len() == 1 && kept[0].text.trim() == "a" && kept[0].has_screenshot, "its draft has it all: {kept:?}");
        assert_eq!(r.heard.said(), [toast::DRAFT_KEPT]);
    }

    /// ⌘↩ with pictures while the drafts folder refuses drafts: the hide keeps the text, picture and screenshot for the
    /// next show instead. Saved, nothing of them comes back; failed, the next show brings them all back.
    #[test]
    fn a_save_carrying_pictures_whose_draft_is_refused_brings_it_back_only_if_it_fails() {
        for fails in [false, true] {
            let (r, shots) = rig_with_shots();
            r.ctl.fresh_show();
            let src = tempfile::tempdir().unwrap();
            compose_with_shot(&r, &shots, &src, "a");
            r.st.refuse_drafts();
            if fails {
                block_saves(r._d.path());
            }
            let go = attach::hold_copy_thread(&r.st);
            r.ctl.save("a");
            hide_after_save(&r, "a");
            assert!(r.ctl.compose().retained.is_some(), "kept for the next show");
            drop(go);
            land_copied(&r);
            r.st.allow_drafts();
            r.ctl.fresh_show();
            let c = r.ctl.compose();
            let back = (c.text.trim(), c.pictures.len(), c.shot.is_some());
            assert_eq!(back, if fails { ("a", 1, true) } else { ("", 0, false) }, "fails {fails}");
            assert_eq!(note_files(r._d.path()).len(), usize::from(!fails));
        }
    }

    /// A save carrying pictures and the screenshot waits on the copy thread behind another copy (held here): the hide's
    /// draft keeps the screenshot too, in case the save fails, and the save writes it. Once it lands, the note has the
    /// screenshot (the line says "Saved", not "no screenshot"), and no draft is left. A screenshot taken in a show
    /// opened meanwhile is that show's: it stays.
    #[test]
    fn a_save_carrying_pictures_keeps_its_screenshot_through_the_hide() {
        let (r, shots) = rig_with_shots();
        r.ctl.fresh_show();
        let src = tempfile::tempdir().unwrap();
        compose_with_shot(&r, &shots, &src, "a");
        let go = attach::hold_copy_thread(&r.st);
        r.ctl.save("a");
        hide_after_save(&r, "a");
        assert!(kept(&r.st)[0].has_screenshot, "kept, in case the save fails");
        r.ctl.fresh_show();
        r.ctl.toggle_shot();
        shots.land();
        drop(go);
        land_copied(&r);
        assert_eq!(line(&r.ctl).0.as_deref(), Some("Saved"));
        assert!(kept(&r.st).is_empty());
        assert!(r.ctl.compose().shot.is_some(), "the newer show's screenshot stays");
        assert!(r.st.shots.take(Duration::ZERO).is_some(), "pending: a save attaches it");
        let f = notes_created(r._d.path());
        assert!(f.len() == 1 && f[0].0.contains("screen-"), "{f:?}");
    }

    /// Quit while a save carrying pictures and the screenshot is still copying (held here): the hide's draft keeps the
    /// text, picture and screenshot, so the quit loses none of them. Quit once that save wrote its note but before it
    /// landed: the quit lands it, so no draft repeats the note.
    #[test]
    fn a_quit_while_pictures_copy_loses_nothing_and_leaves_no_duplicate() {
        for wrote in [false, true] {
            let (r, shots) = rig_with_shots();
            r.ctl.fresh_show();
            let src = tempfile::tempdir().unwrap();
            compose_with_shot(&r, &shots, &src, "a");
            let go = attach::hold_copy_thread(&r.st);
            r.ctl.save("a");
            hide_after_save(&r, "a");
            if wrote {
                drop(go);
                copies_done(&r.st);
                quit(&r);
                assert!(kept(&r.st).is_empty(), "the note has it all");
                assert_eq!(note_files(r._d.path()).len(), 1);
            } else {
                quit(&r);
                let kept = kept(&r.st);
                assert!(kept.len() == 1 && kept[0].text.trim() == "a" && kept[0].has_screenshot, "{kept:?}");
                assert_eq!(note_files(r._d.path()).len(), 0);
                drop(go);
                copies_done(&r.st);
            }
        }
    }

    /// The panel opened again while a save carrying pictures is out: it is blank, its line says they are being attached,
    /// and the draft the hide kept can be restored. Restored, its text and pictures are in the editor and no longer the
    /// save's to take back; a save of them is refused while the first is out. Once that one lands, nothing offers them
    /// again: an editor still holding them is cleared, and a hide meanwhile kept them in a draft the landing takes back,
    /// which nothing said was kept.
    #[test]
    fn opening_the_panel_while_pictures_are_attached_offers_nothing_to_save_twice() {
        for hide in [false, true] {
            let r = rig();
            r.ctl.fresh_show();
            let src = tempfile::tempdir().unwrap();
            r.ctl.take_pictures(Incoming::Files(vec![dir_file(&source_picture(&src, "a.heic"))]));
            r.ctl.edited("a");
            let go = attach::hold_copy_thread(&r.st);
            r.ctl.save("a");
            hide_after_save(&r, "a");
            r.ctl.fresh_show();
            assert_eq!((r.ctl.take_load(), line(&r.ctl)), (None, (Some(attach::ATTACHING.into()), false)));
            assert!(r.ctl.restore(""));
            assert_eq!((r.ctl.take_load().as_deref(), r.ctl.compose().pictures.len()), (Some("a"), 1));
            r.ctl.save("a");
            assert_eq!(r.heard.shell.take(), ["begin", "end"], "refused: no hide");
            assert_eq!((r.ctl.compose().text.as_str(), r.ctl.compose().pictures.len()), ("a", 1));
            if hide {
                assert!(r.ctl.release("a"));
                r.ctl.hidden("a");
                assert_eq!(kept(&r.st).len(), 1);
                assert!(r.heard.said().is_empty(), "the save takes it back: nothing said yet");
            }
            drop(go);
            land_copied(&r);
            assert!(kept(&r.st).is_empty(), "hide {hide}: no draft holds it");
            assert_eq!(note_files(r._d.path()).len(), 1);
            r.ctl.fresh_show();
            let c = r.ctl.compose();
            assert_eq!((c.text.as_str(), c.pictures.len(), c.can_save()), ("", 0, false), "hide {hide}");
        }
    }

    /// As above with the screenshot: the restore brings it back pending with its text. Once the save lands, the editor
    /// clears and that copy goes too, so neither 📷 nor a save can bring the saved screenshot back into another note.
    #[test]
    fn a_restored_screenshot_goes_with_its_text_once_the_save_lands() {
        let (r, shots) = rig_with_shots();
        r.ctl.fresh_show();
        let src = tempfile::tempdir().unwrap();
        compose_with_shot(&r, &shots, &src, "a");
        let go = attach::hold_copy_thread(&r.st);
        r.ctl.save("a");
        hide_after_save(&r, "a");
        r.ctl.fresh_show();
        assert!(r.ctl.restore(""));
        assert_eq!(r.ctl.take_load().as_deref(), Some("a"));
        assert!(r.ctl.compose().shot.is_some());
        drop(go);
        land_copied(&r);
        assert_eq!(r.ctl.take_load().as_deref(), Some(""), "the editor clears");
        assert!(r.ctl.compose().shot.is_none());
        assert!(r.st.shots.take(Duration::ZERO).is_none(), "no copy left pending");
    }

    /// As above, hidden again after the restore, and the save fails: the draft that hide kept stays, with the text, the
    /// picture and the screenshot, and "Draft kept" is said once, when the save lands.
    #[test]
    fn a_draft_restored_and_hidden_again_while_its_save_fails_is_said_kept_once() {
        let (r, shots) = rig_with_shots();
        r.ctl.fresh_show();
        let src = tempfile::tempdir().unwrap();
        compose_with_shot(&r, &shots, &src, "a");
        let go = attach::hold_copy_thread(&r.st);
        r.ctl.save("a");
        hide_after_save(&r, "a");
        r.ctl.fresh_show();
        assert!(r.ctl.restore(""));
        assert_eq!(r.ctl.take_load().as_deref(), Some("a"));
        assert!(r.ctl.release("a"));
        r.ctl.hidden("a");
        assert!(r.heard.said().is_empty());
        block_saves(r._d.path());
        drop(go);
        land_copied(&r);
        let kept = kept(&r.st);
        assert!(kept.len() == 1 && kept[0].text.trim() == "a" && kept[0].has_screenshot, "{kept:?}");
        assert_eq!(r.heard.said(), [toast::DRAFT_KEPT]);
    }

    /// A compose save carrying pictures runs on the copy thread (held here, as a large file's copy would hold it) and
    /// nothing waits for it: the panel hides at once. Opened again meanwhile, its line says they are being attached,
    /// never that the notes folder isn't responding, and no other save starts. Once it lands, the note has the picture,
    /// one left out says so, the text typed since stays, and saves start again. (An append meanwhile is 2b's.)
    #[test]
    fn a_save_carrying_pictures_never_waits_for_their_copy() {
        let r = rig();
        r.ctl.fresh_show();
        let src = tempfile::tempdir().unwrap();
        let gone = PictureSource::File(src.path().join("gone.png"));
        r.ctl.compose.borrow_mut().add_pictures(vec![source_picture(&src, "a.heic"), gone]);
        r.ctl.edited("a");
        let go = attach::hold_copy_thread(&r.st);
        r.ctl.save("a");
        hide_after_save(&r, "a");
        assert!(!r.st.io.stalled(), "the notes folder answers");
        r.ctl.fresh_show();
        assert_eq!(line(&r.ctl), (Some(attach::ATTACHING.into()), false));
        r.ctl.edited("b");
        r.ctl.save("b");
        assert_eq!(r.heard.shell.take(), ["begin", "end"], "no hide");
        assert_eq!(note_files(r._d.path()).len(), 0, "no save started");
        assert_eq!(line(&r.ctl).0.as_deref(), Some(attach::ATTACHING));
        drop(go);
        land_copied(&r);
        assert_eq!(line(&r.ctl), (Some("Couldn't attach gone.png · it's gone".into()), false));
        assert_eq!(note_files(r._d.path()).len(), 1);
        assert_eq!((r.ctl.take_load(), r.ctl.compose().text.as_str()), (None, "b"), "the text typed since stays");
        r.ctl.take_pictures(Incoming::Files(vec![dir_file(&source_picture(&src, "b.heic"))]));
        r.ctl.save("b");
        assert_eq!(r.heard.shell.take(), ["begin", "end", "saved"], "saves start again");
        copies_done(&r.st);
    }

    /// A picture whose file went between its attach and the save: the note has the text, and the line names the picture
    /// left out (`attach::failed_notice`).
    #[test]
    fn a_picture_that_is_gone_when_the_save_runs_is_named_and_the_text_is_saved() {
        let r = rig();
        r.ctl.fresh_show();
        let src = tempfile::tempdir().unwrap();
        let shot = dir_file(&source_picture(&src, "shot.png"));
        r.ctl.take_pictures(Incoming::Files(vec![shot.clone()]));
        assert_eq!(r.ctl.compose().pictures, [PictureSource::File(shot.clone())]);
        std::fs::remove_file(&shot).unwrap();
        r.ctl.edited("the text");
        r.ctl.save("the text");
        hide_after_save(&r, "the text");
        r.ctl.fresh_show();
        land_copied(&r);
        let f = notes_created(r._d.path());
        assert!(f.len() == 1 && f[0].0 == "the text", "{f:?}");
        let gone = attach::failed_notice(&[("shot.png".into(), std::io::ErrorKind::NotFound)]).unwrap();
        assert_eq!(line(&r.ctl), (Some(gone.text().to_string()), false));
    }

    // --- pictures coming in (the Slint app's `Ctl::picked`, `take_pictures`, `drop_files`; a note's are 2b's)

    /// The dialog's pictures go to compose while it is where they went as it opened: a canceled one brings none, and the
    /// files that aren't pictures are counted. Answered once the panel hid or showed again, none is attached, and the
    /// notice names them.
    #[test]
    fn pictures_picked_go_where_they_were_asked_for() {
        let r = rig();
        assert_eq!(r.ctl.picked_for(), None, "hidden");
        r.ctl.fresh_show();
        let asked = r.ctl.picked_for().expect("compose takes pictures");
        assert_eq!(asked.to, PicturesTo::Compose);
        let src = tempfile::tempdir().unwrap();
        let [shot, pdf] = ["shot.png", "paper.pdf"].map(|n| dir_file(&source_picture(&src, n)));
        r.ctl.picked(asked, vec![]);
        assert!(r.ctl.compose().pictures.is_empty(), "canceled: none");
        r.ctl.picked(asked, vec![shot.clone(), pdf.clone()]);
        assert_eq!(r.ctl.compose().pictures, [PictureSource::File(shot.clone())]);
        assert_eq!(line(&r.ctl).0.as_deref(), Some("Didn't attach 1 file · it isn't a picture"));
        r.ctl.hidden("");
        r.ctl.picked(asked, vec![shot.clone(), pdf]);
        assert_eq!(r.heard.said().last().map(String::as_str), Some("Didn't attach shot.png · the note was closed"));
        r.ctl.fresh_show();
        assert_ne!(r.ctl.picked_for(), Some(asked), "another show");
        r.ctl.picked(asked, vec![shot]);
        assert!(r.ctl.compose().pictures.is_empty(), "nothing joined either show");
        assert_eq!(line(&r.ctl).0.as_deref(), Some("Didn't attach shot.png · the note was closed"));
    }

    /// Dropped files become compose's pictures while the panel shows; while it hides, nothing. A chip's × removes its
    /// picture by index; one already gone is nothing.
    #[test]
    fn drops_count_only_while_shown_and_a_chip_removes_its_picture() {
        let r = rig();
        let src = tempfile::tempdir().unwrap();
        let shot = dir_file(&source_picture(&src, "shot.png"));
        r.ctl.drop_files(vec![shot.clone()]);
        assert!(r.ctl.compose().pictures.is_empty(), "hidden");
        r.ctl.fresh_show();
        r.ctl.drop_files(vec![shot.clone()]);
        r.ctl.take_pictures(Incoming::Pasted(pasted()));
        assert_eq!(r.ctl.compose().pictures, [PictureSource::File(shot.clone()), pasted()]);
        assert!(r.ctl.can_save(), "pictures alone save");
        r.ctl.remove_picture(0);
        r.ctl.remove_picture(5);
        assert_eq!(r.ctl.compose().pictures, [pasted()]);
        r.ctl.remove_picture(0);
        assert!(!r.ctl.can_save());
    }
}
