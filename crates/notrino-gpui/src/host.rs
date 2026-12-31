//! The shell host: the shared `Shell`'s decisions carried out on the panel (`PanelOps`, `PanelUi`), with quit and
//! relaunch. Windows the port doesn't have yet open nothing and say so in the log.
use std::rc::Rc;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use notrino_app::appstate::{mark_index_closed, AppState};
use notrino_app::hotkey::ctl::HotkeyCtl;
use notrino_app::placement::{self, place_card, Display, Placement, Rect};
use notrino_app::relaunch::{let_go, relaunch_now, take_back};
use notrino_app::shell::Host;
use notrino_app::tray::TraySwitch;
use notrino_app::update::ctl::UpdateCtl;
use notrino_app::window::DockPolicy;
use notrino_app::{platform, trace};

use crate::panel::ops::{PanelOps, PanelUi};

/// The card's height at every show (`panel::room` has what it is made of).
pub const PANEL_BASE_H: i32 = 240;

/// The displays and the cursor now (`platform::displays`, `platform::cursor`; a test gives its own).
pub type Screens = Box<dyn Fn() -> (Vec<Display>, Option<(f64, f64)>)>;

pub struct ShellHost<P: PanelOps, U: PanelUi> {
    st: Arc<AppState>,
    panel: Rc<P>,
    ui: U,
    update: Rc<UpdateCtl>,
    placement: Placement,
    screens: Screens,
    quit: Box<dyn Fn()>,
    quit_done: bool,
}

impl<P: PanelOps, U: PanelUi> ShellHost<P, U> {
    pub fn new(st: Arc<AppState>, panel: Rc<P>, ui: U, update: Rc<UpdateCtl>, screens: Screens, quit: Box<dyn Fn()>) -> Self {
        let placement = Placement::new(st.settings.get().panel_position, placement::default_path());
        ShellHost { st, panel, ui, update, placement, screens, quit, quit_done: false }
    }

    /// Once, the Queue's `after_quit`, in the Slint app's order (its `flush_before_exit`): waits for what the I/O
    /// worker was sent (`st.io.drain(st.timeouts.save)`); the panel's saves that came back land
    /// (`PanelUi::land_came_back`), and one carrying pictures still out is left to its draft (`PanelUi::attaching`,
    /// logged); waits for the draft writer (`st.draft_writer.flush(st.timeouts.draft)`); then the panel's due autosave
    /// is written after it, so that direct write is the newest, and the drafts waiting in memory get one more try
    /// (`PanelUi::flush_drafts`). Quit is never refused: what is still only in memory goes with the process, and the
    /// log says so (never the text). Then the index is marked closed (`appstate::mark_index_closed`) and `quit` runs.
    pub fn finish_quit(&mut self) {
        if self.quit_done {
            return;
        }
        self.quit_done = true;
        if !self.st.io.drain(self.st.timeouts.save) {
            log::warn!("quit with a write still out on the notes folder: what it saves stays in its draft");
        }
        self.ui.land_came_back();
        if self.ui.attaching() {
            log::warn!("quit while a save carrying pictures is still out: the draft its hide kept stays");
        }
        if !self.st.draft_writer.flush(self.st.timeouts.draft) {
            log::warn!("quit with a draft autosave still being written: the draft written before it stays");
        }
        let waiting = self.ui.flush_drafts();
        if waiting > 0 {
            log::error!("quit with {waiting} drafts that couldn't be written anywhere: they are lost");
        }
        if self.ui.text_kept_nowhere() {
            log::error!("quit with the panel's text that couldn't be written anywhere: it is lost");
        }
        mark_index_closed(&self.st);
        (self.quit)();
    }

    /// Settings' Relaunch, for phase 4 to call: `relaunch_now` with `let_go`/`take_back` over `hotkeys` and `tray`.
    /// `Some(true)`: the new one started and Quit follows.
    pub fn relaunch(&mut self, started: &AtomicBool, hotkeys: &HotkeyCtl, tray: &TraySwitch, spawn: impl FnOnce() -> std::io::Result<()>) -> Option<bool> {
        let st = &self.st;
        relaunch_now(started, || let_go(hotkeys, tray), spawn, || take_back(hotkeys, tray, &st.settings.get(), st.forces_icon()))
    }
}

impl<P: PanelOps, U: PanelUi> Host for ShellHost<P, U> {
    fn show(&mut self) {
        let (displays, cursor) = (self.screens)();
        let (card, work) = place_card(&displays, cursor.unwrap_or((0.0, 0.0)), &self.placement.saved(), self.placement.mode, PANEL_BASE_H)
            .unwrap_or_else(|| {
                // No display is known: the card has no room to grow into.
                let card = Rect { x: 0, y: 0, w: placement::COMPACT_W as i32, h: PANEL_BASE_H };
                (card, card)
            });
        // Blank before the window comes up.
        self.ui.fresh_show(card, work);
        self.panel.show_at(card);
        self.panel.set_card_rect(0.0, card.h as f64, card.w as f64);
        trace::log("shown");
        self.ui.focus_field();
        self.ui.shown(self.panel.recorded_pid());
    }

    fn raise(&mut self) {
        self.panel.raise();
        self.ui.returned();
        self.ui.focus_field();
    }

    fn returned(&mut self) {
        self.ui.returned();
    }

    /// The window goes; the input method drops what it composes, while the field still holds it, so anything it commits
    /// in answer lands in place of it (GPUI's own order, at a press); then the panel's side: the field drops what is
    /// left of it and keeps its text.
    fn hide(&mut self) {
        self.panel.hide();
        self.panel.discard_composition();
        self.ui.hidden();
        trace::log("hidden");
    }

    fn release(&mut self) -> bool {
        self.ui.release()
    }

    fn is_key(&self) -> bool {
        self.panel.is_key()
    }

    fn set_dock(&mut self, p: DockPolicy) {
        self.panel.set_dock(p);
    }

    fn record_front(&mut self) {
        self.panel.record_front();
    }

    fn restore_front(&mut self) -> bool {
        self.panel.restore_front()
    }

    fn show_settings(&mut self) -> bool {
        log::info!("Settings isn't ported yet (phase 4)");
        false
    }

    fn hide_settings(&mut self) {}

    fn show_about(&mut self) -> bool {
        log::info!("About isn't ported yet (phase 4)");
        false
    }

    fn hide_about(&mut self) {}

    fn show_browse(&mut self) -> bool {
        log::info!("Browse isn't ported yet (phase 3)");
        false
    }

    fn release_browse(&mut self) -> bool {
        true
    }

    fn hide_browse(&mut self) {}

    fn app_active(&self) -> bool {
        platform::app_active()
    }

    fn request_shot(&mut self) {
        self.ui.request_shot();
    }

    fn show_viewer(&mut self) -> bool {
        log::info!("the viewer isn't ported yet (phase 4)");
        false
    }

    fn hide_viewer(&mut self) {}

    fn focus_browse(&mut self) {}

    fn check_for_updates(&mut self) {
        self.update.check_now();
    }

    fn restart_to_update(&mut self) {
        let _ = self.update.restart(); // a failure shows as Failed in About
    }

    fn move_to_applications(&mut self) {
        self.update.move_to_applications();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panel::compose_ctl::tests::{current_draft, drafts, note_files, rig as compose_rig, rig_with as compose_rig_with, waits, Held};
    use crate::panel::compose_ctl::ComposeCtl;
    use crate::panel::ops::FakePanel;
    use notrino_app::panel::compose::AUTOSAVE_DELAY;
    use notrino_app::service;
    use notrino_app::hotkey::ctl::fakes::FakeRegistrar;
    use notrino_app::shell::{Input, Opener, Shell};
    use notrino_app::uiloop::ManualLoop;
    use notrino_app::update::ctl::fakes::FakeBackend;
    use notrino_app::update::place::Placement as UpdatePlacement;
    use notrino_core::{PanelPosition, Settings, WindowBehavior};
    use std::cell::{Cell, RefCell};
    use std::sync::atomic::Ordering;
    use std::sync::Mutex;
    use std::time::Duration;

    struct Rig {
        host: ShellHost<FakePanel, Rc<FakePanel>>,
        panel: Rc<FakePanel>,
        fake: Arc<FakeBackend>,
        quits: Rc<Cell<u32>>,
        _dir: tempfile::TempDir,
    }

    fn rig(displays: Vec<Display>, cursor: Option<(f64, f64)>) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let st = Arc::new(AppState::open(Settings { root: dir.path().to_path_buf(), panel_position: PanelPosition::Center, ..Default::default() }).unwrap());
        let panel = FakePanel::new();
        let fake = FakeBackend::new(vec![Ok(None)]);
        let update = UpdateCtl::new(Some(fake.clone()), UpdatePlacement::Writable, dir.path().join(notrino_app::update::record::FILE), false, "0.1.1", ManualLoop::new().ui());
        let quits = Rc::new(Cell::new(0));
        let q = quits.clone();
        let host = ShellHost::new(st, panel.clone(), panel.clone(), update, Box::new(move || (displays.clone(), cursor)), Box::new(move || q.set(q.get() + 1)));
        Rig { host, panel, fake, quits, _dir: dir }
    }

    fn one_display() -> Vec<Display> {
        let r = Rect { x: 0, y: 0, w: 1440, h: 900 };
        vec![Display { id: "d".into(), full: r, work: r, scale: 1.0 }]
    }

    #[test]
    fn a_fresh_show_empties_the_field_places_the_card_and_focuses_it() {
        let mut displays = one_display();
        displays[0].work = Rect { x: 0, y: 25, w: 1440, h: 850 };
        let (want, work) = place_card(&displays, (700.0, 400.0), &Default::default(), PanelPosition::Center, PANEL_BASE_H).unwrap();
        assert_eq!((want.w, want.h), (640, 240));
        assert_eq!(work, displays[0].work);
        let mut r = rig(displays, Some((700.0, 400.0)));
        Shell::new(WindowBehavior::Normal).handle(Input::Hotkey, &mut r.host);
        let card = format!("{},{},640,240", want.x, want.y);
        let (fresh, at) = (format!("fresh_show {card} in 0,25,1440,850"), format!("show_at {card}"));
        assert_eq!(r.panel.calls(), ["record_front", &fresh, &at, "set_card_rect 0,240,640", "focus_field", "shown None", "set_dock Regular"]);
    }

    /// Once the window is gone the input method drops what it composes, then the field.
    #[test]
    fn a_hide_asks_the_panel_to_let_go_and_tells_it_once_the_window_is_gone() {
        let mut r = rig(one_display(), Some((700.0, 400.0)));
        let mut shell = Shell::new(WindowBehavior::Normal);
        shell.handle(Input::Hotkey, &mut r.host);
        r.panel.calls.take();
        r.panel.lets_go.set(false);
        shell.handle(Input::Esc, &mut r.host);
        assert_eq!(r.panel.calls.take(), ["release"], "it couldn't: the panel stays");
        r.panel.lets_go.set(true);
        shell.handle(Input::Esc, &mut r.host);
        let calls = r.panel.calls();
        assert_eq!(calls[..4], ["release", "hide", "discard_composition", "hidden"], "{calls:?}");
    }

    #[test]
    fn without_a_display_the_panel_still_shows() {
        let mut r = rig(vec![], None);
        Shell::new(WindowBehavior::Normal).handle(Input::Hotkey, &mut r.host);
        assert!(r.panel.calls().contains(&"show_at 0,0,640,240".to_string()), "{:?}", r.panel.calls());
    }

    #[test]
    fn the_hotkey_on_a_covered_panel_raises_it_and_on_a_key_one_hides_it() {
        let mut r = rig(one_display(), Some((700.0, 400.0)));
        let mut shell = Shell::new(WindowBehavior::Normal);
        shell.handle(Input::Hotkey, &mut r.host);
        r.panel.calls.borrow_mut().clear();
        r.panel.key.set(false);
        shell.handle(Input::Hotkey, &mut r.host);
        assert_eq!(r.panel.calls().iter().filter(|c| *c == "raise").count(), 1);
        assert!(!r.panel.calls().contains(&"hide".to_string()));
        r.panel.calls.borrow_mut().clear();
        r.panel.key.set(true);
        shell.handle(Input::Hotkey, &mut r.host);
        let calls = r.panel.calls();
        let (h, rf) = (calls.iter().position(|c| c == "hide").unwrap(), calls.iter().position(|c| c == "restore_front").unwrap());
        assert!(h < rf, "{calls:?}");
    }

    #[test]
    fn windows_not_ported_yet_open_nothing() {
        let mut r = rig(one_display(), Some((700.0, 400.0)));
        let mut shell = Shell::new(WindowBehavior::Normal);
        for i in [Input::OpenSettings, Input::OpenAbout, Input::OpenBrowse, Input::OpenViewer { from: Opener::Panel }] {
            shell.handle(i, &mut r.host);
        }
        assert!(!shell.settings_open && !shell.about_open && !shell.browse_open);
        assert_eq!(shell.viewer_open, None);
        let calls = r.panel.calls();
        assert!(calls.iter().all(|c| c == "record_front"), "no window call: {calls:?}");
    }

    #[test]
    fn check_for_updates_reaches_the_updater() {
        let mut r = rig(one_display(), None);
        Shell::new(WindowBehavior::Normal).handle(Input::CheckForUpdates, &mut r.host);
        r.host.update.settle();
        assert!(r.fake.calls().contains(&"check"), "{:?}", r.fake.calls());
    }

    /// A write is still out on the notes folder as Quit comes (the worker held for 50 ms more): it lands while the index
    /// is open, then the index is marked closed, then the app quits.
    #[test]
    fn quit_drains_the_io_worker_then_closes_the_index_then_quits_once() {
        let mut r = rig(one_display(), None);
        let st = r.host.st.clone();
        // Each step as it ran, with whether the index was marked closed by then.
        let steps = Arc::new(Mutex::new(Vec::new()));
        let step = |name: &'static str| {
            let (st, steps) = (st.clone(), steps.clone());
            move || {
                let closed = st.with_index(|ix| Ok(ix.is_marked_closed())).unwrap();
                steps.lock().unwrap().push((name, closed));
            }
        };
        let hold = st.io.hold();
        st.io.send(Duration::from_secs(60), step("job")).expect("the worker takes it");
        let (quits, quit) = (r.quits.clone(), step("quit"));
        r.host.quit = Box::new(move || {
            quits.set(quits.get() + 1);
            quit();
        });
        let answer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            drop(hold);
        });
        r.host.finish_quit();
        assert_eq!(*steps.lock().unwrap(), [("job", false), ("quit", true)]);
        r.host.finish_quit();
        assert_eq!(r.quits.get(), 1);
        answer.join().unwrap();
    }

    /// A shell host over `ui`, on `st`; its quits counted.
    fn host_over<U: PanelUi>(st: Arc<AppState>, ui: U) -> (ShellHost<FakePanel, U>, Rc<Cell<u32>>) {
        let dir = tempfile::tempdir().unwrap();
        let update = UpdateCtl::new(Some(FakeBackend::new(vec![Ok(None)])), UpdatePlacement::Writable, dir.path().join(notrino_app::update::record::FILE), false, "0.1.1", ManualLoop::new().ui());
        let quits = Rc::new(Cell::new(0));
        let q = quits.clone();
        let host = ShellHost::new(st, FakePanel::new(), ui, update, Box::new(|| (one_display(), None)), Box::new(move || q.set(q.get() + 1)));
        (host, quits)
    }

    /// The panel's GPUI side over a compose controller: what its editor holds, typed.
    struct Typed {
        ctl: Rc<ComposeCtl>,
        text: RefCell<String>,
    }

    impl Typed {
        fn new(ctl: &Rc<ComposeCtl>) -> Typed {
            Typed { ctl: ctl.clone(), text: RefCell::default() }
        }

        fn typed(&self, t: &str) {
            *self.text.borrow_mut() = t.into();
            self.ctl.edited(t);
        }
    }

    impl PanelUi for Typed {
        fn fresh_show(&self, _: Rect, _: Rect) {
            self.ctl.fresh_show();
            *self.text.borrow_mut() = self.ctl.take_load().unwrap_or_default();
        }
        fn focus_field(&self) {}
        fn returned(&self) {}
        fn hidden(&self) {
            let text = self.text.take();
            self.ctl.hidden(&text);
            *self.text.borrow_mut() = self.ctl.take_load().unwrap_or_default();
        }
        fn release(&self) -> bool {
            self.ctl.release(&self.text.borrow())
        }
        fn land_came_back(&self) {
            self.ctl.land_came_back();
        }
        fn attaching(&self) -> bool {
            self.ctl.compose().attaching()
        }
        fn flush_drafts(&self) -> usize {
            self.ctl.flush_drafts(&self.text.borrow())
        }
        fn text_kept_nowhere(&self) -> bool {
            self.ctl.text_kept_nowhere()
        }
        fn request_shot(&self) {
            self.ctl.request_shot();
        }
        fn shown(&self, front: Option<i32>) {
            self.ctl.shown(front);
        }
    }

    /// Each step a test logs, with whether the index was marked closed by then.
    type Steps = Arc<Mutex<Vec<(&'static str, bool)>>>;

    fn stepper(st: &Arc<AppState>, steps: &Steps) -> impl Fn(&'static str) + Clone + Send + Sync + 'static {
        let (st, steps) = (Arc::downgrade(st), steps.clone());
        move |name| {
            let closed = st.upgrade().is_some_and(|st| st.with_index(|ix| Ok(ix.is_marked_closed())).unwrap());
            steps.lock().unwrap().push((name, closed));
        }
    }

    /// The panel's GPUI side as the quit order test hears it: the landing lets the draft writer's held write go.
    struct Heard {
        step: Box<dyn Fn(&'static str)>,
        hold: RefCell<Option<notrino_core::drafts::DraftHold>>,
    }

    impl PanelUi for Heard {
        fn fresh_show(&self, _: Rect, _: Rect) {}
        fn focus_field(&self) {}
        fn returned(&self) {}
        fn hidden(&self) {}
        fn release(&self) -> bool {
            true
        }
        fn land_came_back(&self) {
            (self.step)("land_came_back");
            self.hold.take();
        }
        fn attaching(&self) -> bool {
            (self.step)("attaching");
            false
        }
        fn flush_drafts(&self) -> usize {
            (self.step)("flush_drafts");
            0
        }
        fn text_kept_nowhere(&self) -> bool {
            false
        }
        fn request_shot(&self) {}
        fn shown(&self, _: Option<i32>) {}
    }

    /// The Slint app's `flush_before_exit`, as far as this phase has it: the I/O worker drained (a write held 50 ms
    /// more), the saves that came back landed, the draft writer done (its write held until they land), the drafts
    /// written, then the index marked closed and the quit.
    #[test]
    fn quit_flushes_in_the_slint_apps_order() {
        let d = tempfile::tempdir().unwrap();
        let st = Arc::new(AppState::open(Settings { root: d.path().to_path_buf(), ..Default::default() }).unwrap());
        let steps = Steps::default();
        let step = stepper(&st, &steps);
        let s = step.clone();
        st.draft_writer.set_report(move |_| s("writer_flush"));
        st.draft_writer.start(&st);
        let hold = st.drafts.hold_writes();
        assert!(service::hand_draft_logic(&st, "typing", None, None, None).is_none(), "the writer has it");
        let io = st.io.hold();
        let s = step.clone();
        st.io.send(Duration::from_secs(60), move || s("drain")).expect("the worker takes it");
        let answer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            drop(io);
        });
        let (mut host, _) = host_over(st.clone(), Heard { step: Box::new(step.clone()), hold: RefCell::new(Some(hold)) });
        let s = step.clone();
        host.quit = Box::new(move || s("quit"));
        host.finish_quit();
        answer.join().unwrap();
        let mut got = Vec::new();
        for &(name, closed) in steps.lock().unwrap().iter() {
            if closed && !got.contains(&"index_closed") {
                got.push("index_closed");
            }
            got.push(name);
        }
        let order = ["drain", "land_came_back", "attaching", "writer_flush", "flush_drafts", "index_closed", "quit"];
        assert_eq!(got, order);
    }

    /// Quit waits for the draft writer: an autosave handed just before, its write held a while, is on disk once it
    /// returns.
    #[test]
    fn quit_flushes_the_draft_writer() {
        let r = compose_rig();
        r.st.draft_writer.start(&r.st);
        let (mut host, _) = host_over(r.st.clone(), Typed::new(&r.ctl));
        host.ui.typed("hello");
        // The hold goes a little after Quit begins (or after 1 s, should the tick itself wait on it).
        let hold = r.st.drafts.hold_writes();
        let (quit, quitting) = std::sync::mpsc::channel::<()>();
        let let_go = std::thread::spawn(move || {
            let _ = quitting.recv_timeout(Duration::from_secs(1));
            std::thread::sleep(Duration::from_millis(100));
            drop(hold);
        });
        r.ml.advance(AUTOSAVE_DELAY);
        assert_eq!(current_draft(&r.st), None, "held");
        quit.send(()).unwrap();
        host.finish_quit();
        assert_eq!(current_draft(&r.st).as_deref(), Some("hello"));
        let_go.join().unwrap();
    }

    /// A draft waits in memory as Quit begins, and the draft writer's retry writes it while Quit waits for the writer
    /// (the drafts folder answers again a little after Quit begins, as a newer autosave is handed and the writer's held
    /// write goes on). Quit counts what still waits only once the writer is done: nothing is logged as lost, and the
    /// draft is in the list.
    #[test]
    fn quit_counts_drafts_waiting_in_memory_only_after_the_draft_writer() {
        let r = compose_rig_with(|st| st.timeouts.draft = Duration::from_secs(10));
        r.st.draft_writer.start(&r.st);
        let (mut host, _) = host_over(r.st.clone(), Typed::new(&r.ctl));
        r.st.refuse_drafts();
        waits(&r.st, "waiting");
        let hold = r.st.drafts.hold_writes();
        assert!(service::hand_draft_logic(&r.st, "typing", None, None, None).is_none(), "the writer has it");
        let (st, (quit, quitting)) = (r.st.clone(), std::sync::mpsc::channel::<()>());
        let answer = std::thread::spawn(move || {
            let _ = quitting.recv_timeout(Duration::from_secs(1));
            std::thread::sleep(Duration::from_millis(300));
            st.allow_drafts();
            service::hand_draft_logic(&st, "typing more", None, None, None);
            drop(hold);
        });
        quit.send(()).unwrap();
        let ((), warned) = notrino_app::logfile::warnings_from(|| host.finish_quit());
        answer.join().unwrap();
        assert!(warned.iter().all(|w| !w.contains("lost")), "{warned:?}");
        assert!(r.st.unsaved.lock().unwrap().is_empty());
        assert!(drafts(&r.st).iter().any(|t| t == "waiting"), "written");
    }

    /// The screenshot shortcut shows the panel and asks compose for one; again, with one attached, it raises the panel
    /// and asks for none. Off the Mac it only shows the panel: screenshots are the Mac's alone.
    #[test]
    fn the_screenshot_shortcut_shows_the_panel_and_asks_compose_for_one() {
        let r = compose_rig();
        let shots = Held::on(&r.ctl, &r.st, notrino_app::capture::fakes::FakeCapture::granted());
        let (mut host, _) = host_over(r.st.clone(), Typed::new(&r.ctl));
        let mut shell = Shell::new(WindowBehavior::Normal);
        shell.handle(Input::ShotHotkey, &mut host);
        assert!(r.ctl.visible(), "shown");
        if !cfg!(target_os = "macos") {
            assert!(shots.asked.borrow().is_empty(), "none asked for");
            return;
        }
        assert_eq!(shots.asked.borrow().len(), 1);
        shots.land();
        assert!(r.ctl.compose().shot.is_some());
        shell.handle(Input::ShotHotkey, &mut host);
        assert_eq!(shots.asked.borrow().len(), 1, "one is attached");
        assert!(host.panel.calls().contains(&"raise".to_string()), "{:?}", host.panel.calls());
    }

    /// ⌘↩ in the panel the host drives: the save is sent, and the panel lets go as the Shell has it for `Input::Saved`
    /// (`release`, then the hide).
    fn save_and_hide(host: &mut ShellHost<FakePanel, Typed>, text: &str) {
        host.ui.fresh_show(Rect { x: 0, y: 0, w: 0, h: 0 }, Rect { x: 0, y: 0, w: 0, h: 0 });
        host.ui.typed(text);
        host.ui.ctl.save(text);
        host.release();
        host.hide();
    }

    /// Quit with a save in flight that lands within the wait (the notes folder answers 50 ms in): the note has it, and
    /// no draft repeats it.
    #[test]
    fn quit_waits_for_a_save_in_flight() {
        let r = compose_rig_with(|st| st.io = notrino_app::io_worker::IoWorker::new());
        let (mut host, _) = host_over(r.st.clone(), Typed::new(&r.ctl));
        let hold = r.st.io.hold();
        save_and_hide(&mut host, "a");
        assert_eq!(drafts(&r.st), ["a"], "kept until it lands");
        let answer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            drop(hold);
        });
        host.finish_quit();
        answer.join().unwrap();
        assert_eq!(note_files(r._d.path()).len(), 1);
        assert!(drafts(&r.st).is_empty());
    }

    /// Quit with a save still out past the wait (100 ms here): Quit goes, and the draft holds the text.
    #[test]
    fn quit_past_the_wait_leaves_the_draft() {
        let r = compose_rig_with(|st| {
            st.io = notrino_app::io_worker::IoWorker::new();
            st.timeouts.save = Duration::from_millis(100);
        });
        let (mut host, _) = host_over(r.st.clone(), Typed::new(&r.ctl));
        let hold = r.st.io.hold();
        save_and_hide(&mut host, "a");
        host.finish_quit();
        assert_eq!(drafts(&r.st), ["a"]);
        assert!(note_files(r._d.path()).is_empty());
        drop(hold);
        r.st.io.settle();
    }

    /// Quit's flush tries the drafts waiting in memory once more: the drafts folder takes them, so they are written.
    #[test]
    fn the_quit_flush_writes_drafts_waiting_in_memory() {
        let r = compose_rig();
        let (mut host, _) = host_over(r.st.clone(), Typed::new(&r.ctl));
        waits(&r.st, "waiting");
        host.finish_quit();
        assert!(r.st.unsaved.lock().unwrap().is_empty());
        assert_eq!(drafts(&r.st).len(), 1);
    }

    /// What is still only in memory at Quit goes with the process, and the log says so: the drafts waiting there, and the
    /// text the last hide's dismissal kept nowhere. Never the text itself.
    #[test]
    fn quit_says_what_it_loses_and_never_the_text() {
        let r = compose_rig();
        let (mut host, _) = host_over(r.st.clone(), Typed::new(&r.ctl));
        host.ui.fresh_show(Rect { x: 0, y: 0, w: 0, h: 0 }, Rect { x: 0, y: 0, w: 0, h: 0 });
        host.ui.typed("secret");
        r.st.refuse_drafts();
        waits(&r.st, "hidden too");
        host.ui.hidden();
        let ((), warned) = notrino_app::logfile::warnings_from(|| host.finish_quit());
        let lost: Vec<_> = warned.iter().filter(|w| w.contains("lost")).collect();
        assert_eq!(lost, [
            "quit with 1 drafts that couldn't be written anywhere: they are lost",
            "quit with the panel's text that couldn't be written anywhere: it is lost"
        ]);
        assert!(warned.iter().all(|w| !w.contains("secret") && !w.contains("hidden too")), "{warned:?}");
    }

    /// The menu bar's or the Dock's Quit, which bypasses the loop: `app::rest` has `platform::on_terminate` push Quit to
    /// the queue, which quits at once, and that Quit's flush stores the unsaved compose text.
    #[test]
    fn will_terminate_quits_at_once_and_the_quit_flushes_the_draft() {
        let r = compose_rig();
        let (host, quits) = host_over(r.st.clone(), Typed::new(&r.ctl));
        host.ui.typed("keep me");
        let queue = crate::dispatch::Queue::new(Shell::new(WindowBehavior::Normal), host, |h| h.finish_quit());
        queue.push(Input::Quit);
        assert_eq!(quits.get(), 1, "at once");
        let cur = current_draft(&r.st);
        assert!(cur.as_deref().is_some_and(|c| c.contains("keep me")), "{cur:?}");
    }

    #[test]
    fn a_failed_relaunch_takes_the_shortcuts_and_icon_back() {
        let mut r = rig(one_display(), None);
        let s = Settings { hotkey: "CmdOrCtrl+Shift+Space".into(), menu_bar_icon: true, ..Default::default() };
        let (reg, keys) = FakeRegistrar::new(&[]);
        let hotkeys = HotkeyCtl::new();
        hotkeys.attach(Box::new(reg), &s);
        let (tray, shown) = (TraySwitch::new(), Rc::new(RefCell::new(vec![])));
        let l = shown.clone();
        tray.set_sink(move |on| l.borrow_mut().push(on));
        tray.sync(&s, &hotkeys, false);
        r.host.st.set_settings(s.clone());
        keys.borrow_mut().clear();
        shown.borrow_mut().clear();
        let started = AtomicBool::new(false);

        let got = r.host.relaunch(&started, &hotkeys, &tray, || Err(std::io::Error::other("no")));
        assert_eq!(got, Some(false));
        assert_eq!(*keys.borrow(), ["-CmdOrCtrl+Shift+Space", "+CmdOrCtrl+Shift+Space"]);
        assert_eq!(*shown.borrow(), [false, true]);

        keys.borrow_mut().clear();
        shown.borrow_mut().clear();
        assert_eq!(r.host.relaunch(&started, &hotkeys, &tray, || Ok(())), Some(true));
        assert!(started.load(Ordering::SeqCst));
        assert_eq!(*keys.borrow(), ["-CmdOrCtrl+Shift+Space"]);
        assert_eq!(*shown.borrow(), [false]);
    }
}
