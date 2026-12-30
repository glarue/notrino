//! The compose controller: the new note's text as the Slint app's panel controller keeps it, with no GPUI in it.
//! Typing autosaves the text as the current draft 300 ms after the last key (`edited`, then the tick); before a hide it
//! is written where the hide can't lose it (`release`); the hide keeps it as a dismissed draft and says so on the
//! menu-bar icon (`hidden`); Quit writes what is still due (`flush_drafts`). Notices go to the footer's line while the
//! panel shows, and to the icon while it is hidden (`notify`). The view hands it the editor's text (`Editor::text`,
//! which never holds what is being composed), and loads the text it gives back (`take_load`).
use std::cell::{Cell, Ref, RefCell};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use notrino_app::appstate::AppState;
use notrino_app::error::Notice;
use notrino_app::panel::compose::Compose;
use notrino_app::panel::route::Top;
use notrino_app::service::{self, Kept};
use notrino_app::toast;
use notrino_app::uiloop::{TimerGuard, Ui};

/// How often the tick runs while something is due (`Compose::needs_tick`): the autosave, or a timed line's end.
const TICK: Duration = Duration::from_millis(100);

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

thread_local! {
    /// The controllers on this thread (the app's one, on the UI thread), by number: where the draft writer's reports
    /// land (`draft_report`).
    static LIVE: RefCell<Vec<(u64, Weak<ComposeCtl>)>> = const { RefCell::new(Vec::new()) };
}

static IDS: AtomicU64 = AtomicU64::new(0);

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
    me: Weak<ComposeCtl>,
    id: u64,
}

impl ComposeCtl {
    /// Hidden, blank, with nothing due.
    pub fn new(st: Arc<AppState>, ui: Ui, hooks: Hooks) -> Rc<Self> {
        let id = IDS.fetch_add(1, Ordering::Relaxed);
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
    /// (a blocked one stays up until it clears): it waits, untaken, for a show with none.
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

    /// The window is gone, with `text` in its editor: from here on a timed notice goes to the icon. The text becomes a
    /// dismissed draft (`Compose::dismiss`), which the icon says (`DRAFT_KEPT`) unless a save of the panel's that is
    /// still out may still write it all (`Compose::kept_for_its_save`). A dismissal the drafts folder refused raises its
    /// draft line, seen with the text at the next show; `take_load` gives the text meanwhile, as the Slint app's hidden
    /// editor keeps it. The show's screenshot and context go.
    pub fn hidden(&self, text: &str) {
        self.visible.set(false);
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

    /// Text the editor is to hold now (a show's, or the text a refused dismissal kept), once.
    pub fn take_load(&self) -> Option<String> {
        self.load.borrow_mut().take()
    }

    /// Quit's: stores a due autosave of `text` now (`Compose::flush_autosave`), and gives the drafts waiting in memory
    /// another try (`service::retry_unsaved`); returns how many still wait.
    pub fn flush_drafts(&self, text: &str) -> usize {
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
                let me = LIVE.with(|l| l.borrow().iter().find(|(n, _)| *n == id).and_then(|(_, c)| c.upgrade()));
                if let Some(c) = me {
                    c.draft_written(kept);
                }
            }));
        }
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

    /// What is due: the autosave handed to the draft writer, a timed line's end. It stops once nothing is.
    fn on_tick(&self) {
        self.compose.borrow_mut().tick(&self.st, self.ui.now());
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
    use notrino_app::error::READY_HINT_MS;
    use notrino_app::panel::compose::{LineAction, AUTOSAVE_DELAY};
    use notrino_app::service::Unsaved;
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
    }

    /// A controller over a temporary notes folder (its draft writer inline: it writes on the caller's thread) and a
    /// manual loop, its hooks heard.
    pub(crate) fn rig() -> Rig {
        rig_with(|_| {})
    }

    pub(crate) fn rig_with(f: impl FnOnce(&mut AppState)) -> Rig {
        let d = tempfile::tempdir().unwrap();
        let mut st = AppState::open(Settings { root: d.path().to_path_buf(), ..Default::default() }).unwrap();
        f(&mut st);
        let (st, ml, heard) = (Arc::new(st), ManualLoop::new(), Rc::new(Heard::default()));
        let ctl = ComposeCtl::new(st.clone(), ml.ui(), hooks(&heard));
        Rig { st, ml, ctl, heard, _d: d }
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
        let st = Arc::new(AppState::open(Settings { root: d.path().to_path_buf(), ..Default::default() }).unwrap());
        let ml = ManualLoop::new();
        let (toaster, log) = toaster_on(&ml);
        let (heard, pin) = (Rc::new(Heard::default()), toaster.clone());
        let hooks = Hooks { pin: Rc::new(move |line| pin.pin(line)), ..hooks(&heard) };
        let ctl = ComposeCtl::new(st.clone(), ml.ui(), hooks);
        (Rig { st, ml, ctl, heard, _d: d }, toaster, log)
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
    /// A newer version ready says so once too, and its line ends once the update isn't ready. (The Slint app's test
    /// also has a delete's Undo over the line, and Restart itself: they come with the footer's buttons.)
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
        r.ctl.end_ready_hint();
        assert_eq!(shown(&r.ctl), (None, None), "the line ends with the update");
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
}
