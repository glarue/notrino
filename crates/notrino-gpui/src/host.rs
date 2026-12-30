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

    /// Once: waits for the I/O worker (`st.io.drain(st.timeouts.save)`, a warning when it is still out), marks the
    /// index closed (`appstate::mark_index_closed`), then calls `quit`. The Queue's `after_quit`.
    pub fn finish_quit(&mut self) {
        if self.quit_done {
            return;
        }
        self.quit_done = true;
        if !self.st.io.drain(self.st.timeouts.save) {
            log::warn!("quit with a write still out on the notes folder: what it saves stays in its draft");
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
    }

    fn raise(&mut self) {
        self.panel.raise();
        self.ui.returned();
        self.ui.focus_field();
    }

    fn returned(&mut self) {
        self.ui.returned();
    }

    fn hide(&mut self) {
        self.panel.hide();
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
        log::info!("the screenshot button isn't ported yet (phase 2)");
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
    use crate::panel::ops::FakePanel;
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
        assert_eq!(r.panel.calls(), ["record_front", &fresh, &at, "set_card_rect 0,240,640", "focus_field", "set_dock Regular"]);
    }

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
        assert_eq!(calls[..3], ["release", "hide", "hidden"], "{calls:?}");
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
