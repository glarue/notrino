//! The two global shortcuts, kept registered with the OS: re-registrable at runtime, suspended while one is being
//! recorded, and routed back to their slot when pressed.
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{Arc, Mutex, PoisonError};

use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use notrino_core::Settings;

use super::Chord;
use crate::trace;

/// The OS side of a global shortcut (the global-hotkey manager in the app, `FakeRegistrar` in tests).
pub trait Registrar {
    fn register(&self, hk: HotKey) -> Result<(), String>;
    fn unregister(&self, hk: HotKey) -> Result<(), String>;
}

impl Registrar for GlobalHotKeyManager {
    fn register(&self, hk: HotKey) -> Result<(), String> {
        GlobalHotKeyManager::register(self, hk).map_err(|e| e.to_string())
    }
    fn unregister(&self, hk: HotKey) -> Result<(), String> {
        GlobalHotKeyManager::unregister(self, hk).map_err(|e| e.to_string())
    }
}

/// Which shortcut: "Open Nōtrino" (`hotkey`) or "Open with screenshot" (`hotkey_screenshot`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    Open,
    Shot,
}

impl Slot {
    const BOTH: [Slot; 2] = [Slot::Open, Slot::Shot];

    fn idx(self) -> usize {
        self as usize
    }

    pub fn other(self) -> Slot {
        match self {
            Slot::Open => Slot::Shot,
            Slot::Shot => Slot::Open,
        }
    }

    /// Why the other slot can't have `c`, a chord this slot already holds (Copy's duplicate lines).
    pub fn already(self, c: &Chord) -> String {
        match self {
            Slot::Open => format!("{} already opens {}", c.display(), crate::DISPLAY_NAME),
            Slot::Shot => format!("{} already opens with a screenshot", c.display()),
        }
    }
}

#[derive(Default)]
struct SlotState {
    /// The chord the slot holds; it is registered whenever the OS side is attached and not suspended.
    want: Option<Chord>,
    /// The chord registered now. When set, it equals `want`.
    live: Option<Chord>,
    /// Why the settings file's chord isn't the one the slot holds (from `sync`).
    error: Option<String>,
    /// Why the slot's own chord isn't registered: the OS refused it again (at `resume`, or a `sync` that kept it).
    /// Cleared once it is registered.
    lost: Option<String>,
}

/// Both shortcut rows' note when the OS side never started.
pub const UNAVAILABLE: &str = "Shortcut isn't available · another app may be using it";

/// The bench build's two shortcuts; both open the panel: the harness's, and the one for hand checks.
#[cfg(target_os = "macos")]
pub const BENCH_CHORDS: [&str; 2] = ["ctrl+alt+cmd+F19", "ctrl+alt+cmd+KeyJ"];
/// The bench build's two shortcuts; both open the panel: the harness's, and the one for hand checks.
#[cfg(not(target_os = "macos"))]
pub const BENCH_CHORDS: [&str; 2] = ["ctrl+alt+shift+F19", "ctrl+alt+shift+KeyJ"];
/// Why a shortcut can't be set in a bench build (`attach_bench`).
pub const BENCH_ONLY: &str = "Shortcuts are off in a bench build";

/// The two global shortcuts. Main thread; the event handler reads only `router`.
pub struct HotkeyCtl {
    reg: RefCell<Option<Box<dyn Registrar>>>,
    suspended: Cell<bool>,
    slots: RefCell<[SlotState; 2]>,
    /// The live chords' ids, each with the slot it opens, for `router` on the hotkey thread.
    ids: Arc<Mutex<Vec<(u32, Slot)>>>,
    /// Why the OS side never started (`set_unavailable`): every slot's note, ahead of its own.
    unavailable: RefCell<Option<String>>,
    /// The bench lock (`lock_bench`): the slots hold no chord, now or later, so only the bench chords are ever
    /// registered.
    bench: Cell<bool>,
    /// The bench chords registered now (`attach_bench`), each routed to `Slot::Open`.
    bench_live: RefCell<Vec<Chord>>,
}

impl HotkeyCtl {
    /// Nothing is registered until `attach`.
    pub fn new() -> Rc<Self> {
        Rc::new(HotkeyCtl {
            reg: RefCell::new(None),
            suspended: Cell::new(false),
            slots: RefCell::default(),
            ids: Arc::default(),
            unavailable: RefCell::new(None),
            bench: Cell::new(false),
            bench_live: RefCell::default(),
        })
    }

    /// The OS side never started (the hotkey manager failed; the caller logs why): both slots say so. `set` and `sync`
    /// still remember chords, which go live at a launch where it starts.
    pub fn set_unavailable(&self) {
        *self.unavailable.borrow_mut() = Some(UNAVAILABLE.into());
    }

    /// Hands over the OS side and registers the shortcuts `s` holds.
    pub fn attach(&self, reg: Box<dyn Registrar>, s: &Settings) {
        *self.reg.borrow_mut() = Some(reg);
        self.sync(s);
    }

    /// Registers `BENCH_CHORDS` and nothing else, now or later (`lock_bench`): after it `set` is `Err(BENCH_ONLY)` and
    /// `sync` registers and unregisters nothing and records no error (`error(slot)` stays `None`); `suspend` and
    /// `resume` release and register again the bench chords only. `router` maps both chords to `Slot::Open`. A chord
    /// the OS refuses is logged, and not routed.
    pub fn attach_bench(&self, reg: Box<dyn Registrar>) {
        self.lock_bench();
        if !self.suspended.get() {
            register_bench(reg.as_ref(), &mut self.bench_live.borrow_mut());
        }
        *self.reg.borrow_mut() = Some(reg);
        self.publish();
    }

    /// The bench lock, which `attach_bench` takes and a bench build whose OS side never started takes alone: from now
    /// on `set` is `Err(BENCH_ONLY)` and `sync` does nothing, so the slots hold no chord and Settings can't save one. A
    /// chord they held before goes (released, if it was live).
    pub fn lock_bench(&self) {
        self.bench.set(true);
        let reg = self.reg.borrow();
        for st in self.slots.borrow_mut().iter_mut() {
            if let (Some(reg), Some(c)) = (reg.as_deref(), st.live.as_ref()) {
                release(reg, c);
            }
            *st = SlotState::default();
        }
        drop(reg);
        self.publish();
    }

    /// Gives `slot` the chord `accel` (`""` removes it: the screenshot shortcut's only, as Open Nōtrino always needs
    /// one). Before `attach` or while suspended it only remembers it; otherwise the new chord is registered before the
    /// old one goes, and a refused one leaves the old one live. After the bench lock, always `Err(BENCH_ONLY)`.
    pub fn set(&self, slot: Slot, accel: &str) -> Result<(), String> {
        if self.bench.get() {
            return Err(BENCH_ONLY.into());
        }
        let want = match accel {
            "" if slot == Slot::Open => return Err(format!("Open {} needs a shortcut", crate::DISPLAY_NAME)),
            "" => None,
            _ => Some(Chord::parse(accel).ok_or_else(|| format!("Not a shortcut {} understands: {accel}", crate::DISPLAY_NAME))?),
        };
        if let Some(c) = want.as_ref().filter(|c| self.slots.borrow()[slot.other().idx()].want.as_ref() == Some(*c)) {
            return Err(slot.other().already(c));
        }
        let reg = self.reg.borrow();
        let mut slots = self.slots.borrow_mut();
        let st = &mut slots[slot.idx()];
        if let Some(reg) = reg.as_deref().filter(|_| !self.suspended.get() && st.live != want) {
            if let Some(c) = &want {
                reg.register(c.hotkey()).map_err(|e| refused(c, &e))?;
            }
            if let Some(old) = st.live.take() {
                release(reg, &old);
            }
            st.live = want.clone();
        }
        st.want = want;
        (st.error, st.lost) = (None, None);
        drop(slots);
        self.publish();
        Ok(())
    }

    /// Takes the shortcuts the settings file holds. A failure becomes that slot's `error`, or its `lost` when the file's
    /// chord is the one the slot already holds and the OS refused it again (then an older `error` goes: the file no
    /// longer asks for that). After `attach_bench`, nothing: no chord, no error.
    pub fn sync(&self, s: &Settings) {
        if self.bench.get() {
            return;
        }
        let accels = [s.hotkey.as_str(), s.hotkey_screenshot.as_str()];
        let wanted = accels.map(Chord::parse);
        // A chord moving to the other slot is freed first, so a swap lands instead of reading as a duplicate.
        if wanted[0] != wanted[1] {
            let (reg, mut slots) = (self.reg.borrow(), self.slots.borrow_mut());
            for slot in Slot::BOTH {
                let st = &mut slots[slot.idx()];
                if st.want.is_some() && st.want == wanted[slot.other().idx()] {
                    st.want = None;
                    if let (Some(reg), Some(c)) = (reg.as_deref(), st.live.take()) {
                        release(reg, &c);
                    }
                }
            }
            drop((reg, slots));
            self.publish();
        }
        for slot in Slot::BOTH {
            if let Err(m) = self.set(slot, accels[slot.idx()]) {
                log::warn!("shortcut {slot:?}: {m}");
                let st = &mut self.slots.borrow_mut()[slot.idx()];
                // The file's chord is the one the slot holds: the OS refused it again, which a `resume` can undo.
                if st.want.is_some() && st.want == wanted[slot.idx()] {
                    (st.error, st.lost) = (None, Some(m));
                } else {
                    st.error = Some(m);
                }
            }
        }
    }

    /// Unregisters both shortcuts (while one is being recorded, or for a relaunch), keeping what they hold. After
    /// `attach_bench`, the bench chords, the only ones registered.
    pub fn suspend(&self) {
        self.suspended.set(true);
        if let Some(reg) = self.reg.borrow().as_deref() {
            for st in self.slots.borrow_mut().iter_mut() {
                if let Some(c) = st.live.take() {
                    release(reg, &c);
                }
            }
            for c in self.bench_live.take() {
                release(reg, &c);
            }
        }
        self.publish();
    }

    /// Registers what the slots hold again. A failure is noted on that slot until its chord is registered (by a later
    /// `resume` or a good `set`); a note from `sync` stays. After `attach_bench` the slots hold nothing (`lock_bench`):
    /// the bench chords are registered again, and only they.
    pub fn resume(&self) {
        self.suspended.set(false);
        if let Some(reg) = self.reg.borrow().as_deref() {
            for st in self.slots.borrow_mut().iter_mut() {
                let Some(c) = st.want.as_ref().filter(|_| st.live.is_none()) else { continue };
                match reg.register(c.hotkey()) {
                    Ok(()) => (st.live, st.lost) = (Some(c.clone()), None),
                    Err(e) => st.lost = Some(refused(c, &e)),
                }
            }
            if self.bench.get() {
                register_bench(reg, &mut self.bench_live.borrow_mut());
            }
        }
        self.publish();
    }

    /// Why the slot's stored chord isn't live: the OS side never started (`set_unavailable`, for good), the file's chord
    /// isn't the one it holds (cleared by the slot's next good `set`), or the OS refused the one it holds (cleared once
    /// it is registered).
    pub fn error(&self, slot: Slot) -> Option<String> {
        if let Some(why) = self.unavailable.borrow().clone() {
            return Some(why);
        }
        let st = &self.slots.borrow()[slot.idx()];
        st.error.clone().or_else(|| st.lost.clone())
    }

    /// Maps a live chord's `HotKey` id to its slot; callable from the hotkey thread.
    pub fn router(&self) -> impl Fn(u32) -> Option<Slot> + Send + Sync + 'static {
        let ids = self.ids.clone();
        move |id| ids.lock().unwrap_or_else(PoisonError::into_inner).iter().find(|(i, _)| *i == id).map(|&(_, s)| s)
    }

    fn publish(&self) {
        let slots = self.slots.borrow();
        let live = Slot::BOTH.into_iter().filter_map(|s| slots[s.idx()].live.as_ref().map(|c| (c.hotkey().id(), s)));
        let bench = self.bench_live.borrow();
        let routes = live.chain(bench.iter().map(|c| (c.hotkey().id(), Slot::Open))).collect();
        *self.ids.lock().unwrap_or_else(PoisonError::into_inner) = routes;
    }
}

/// Registers each of `BENCH_CHORDS` that `live` doesn't hold, adding it there. One the OS refuses is logged.
fn register_bench(reg: &dyn Registrar, live: &mut Vec<Chord>) {
    for c in BENCH_CHORDS.into_iter().filter_map(Chord::parse) {
        if live.contains(&c) {
            continue;
        }
        match reg.register(c.hotkey()) {
            Ok(()) => live.push(c),
            Err(e) => log::warn!("couldn't register the bench shortcut {}: {e}", c.display()),
        }
    }
}

/// The row's note for chord `c`, which the OS refused (`why`, logged: never shown).
fn refused(c: &Chord, why: &str) -> String {
    log::warn!("couldn't register the shortcut {}: {why}", c.display());
    format!("Couldn't use {} · another app may be using it", c.display())
}

/// Unregisters `c`. A failure only logs: the router no longer routes it either way.
fn release(reg: &dyn Registrar, c: &Chord) {
    if let Err(e) = reg.unregister(c.hotkey()) {
        log::warn!("couldn't release the shortcut {}: {e}", c.display());
    }
}

/// The slot a key event routes to: `None` unless it is a press. global-hotkey also sends `Released`, which would hide
/// the panel the press just showed.
pub fn pressed_slot(route: &impl Fn(u32) -> Option<Slot>, id: u32, pressed: bool) -> Option<Slot> {
    if pressed {
        route(id)
    } else {
        None
    }
}

/// Routes a press of either global shortcut (any thread; once per run: global-hotkey keeps the first handler). Only
/// `Pressed` (`pressed_slot`). The trace logs the press (`hotkey`, or `shot-hotkey`) before `raise` gets its slot.
pub fn set_event_handler(route: impl Fn(u32) -> Option<Slot> + Send + Sync + 'static, raise: impl Fn(Slot) + Send + Sync + 'static) {
    GlobalHotKeyEvent::set_event_handler(Some(move |e: GlobalHotKeyEvent| match pressed_slot(&route, e.id, e.state == HotKeyState::Pressed) {
        Some(Slot::Open) => {
            trace::log("hotkey");
            raise(Slot::Open);
        }
        Some(Slot::Shot) => {
            trace::log("shot-hotkey");
            raise(Slot::Shot);
        }
        None => {}
    }));
}

#[cfg(any(test, feature = "test-support"))]
pub mod fakes {
    use super::*;

    /// Logs `+<canonical>` per registration and `-<canonical>` per unregistration; refuses the listed chords.
    pub struct FakeRegistrar {
        refuse: Rc<RefCell<Vec<String>>>,
        log: Rc<RefCell<Vec<String>>>,
    }

    impl FakeRegistrar {
        pub fn new(refuse: &[&str]) -> (FakeRegistrar, Rc<RefCell<Vec<String>>>) {
            Self::refusing(Rc::new(RefCell::new(refuse.iter().map(|s| s.to_string()).collect())))
        }

        /// Refuses what `refuse` lists at each call, so a test can take a chord away (another app grabbing it) or
        /// give it back.
        pub fn refusing(refuse: Rc<RefCell<Vec<String>>>) -> (FakeRegistrar, Rc<RefCell<Vec<String>>>) {
            let log = Rc::new(RefCell::new(Vec::new()));
            (FakeRegistrar { refuse, log: log.clone() }, log)
        }
    }

    impl Registrar for FakeRegistrar {
        fn register(&self, hk: HotKey) -> Result<(), String> {
            let c = Chord::from_hotkey(&hk).canonical();
            if self.refuse.borrow().contains(&c) {
                return Err("taken".into());
            }
            self.log.borrow_mut().push(format!("+{c}"));
            Ok(())
        }
        fn unregister(&self, hk: HotKey) -> Result<(), String> {
            self.log.borrow_mut().push(format!("-{}", Chord::from_hotkey(&hk).canonical()));
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fakes::FakeRegistrar;
    use super::*;
    use crate::hotkey::Chord;
    use notrino_core::Settings;

    /// global-hotkey sends Released too: routing it would hide the panel the press just showed.
    #[test]
    fn a_release_routes_nothing() {
        let route = |id: u32| (id == 7).then_some(Slot::Open);
        assert_eq!(pressed_slot(&route, 7, true), Some(Slot::Open));
        assert_eq!(pressed_slot(&route, 7, false), None);
        assert_eq!(pressed_slot(&route, 8, true), None);
    }

    /// A `HotkeyCtl` attached, with the OS refusing ⌃⌥T, to a settings file holding these two shortcuts.
    fn rig(open: &str, shot: &str) -> (Rc<HotkeyCtl>, Rc<RefCell<Vec<String>>>) {
        let (reg, log) = FakeRegistrar::new(&["Ctrl+Alt+KeyT"]);
        let h = HotkeyCtl::new();
        h.attach(Box::new(reg), &Settings { hotkey: open.into(), hotkey_screenshot: shot.into(), ..Default::default() });
        (h, log)
    }

    #[test]
    fn attach_registers_both_and_routes_their_ids() {
        let (h, log) = rig("CmdOrCtrl+Shift+Space", "Alt+KeyS");
        assert_eq!(*log.borrow(), ["+CmdOrCtrl+Shift+Space", "+Alt+KeyS"]);
        let (route, id) = (h.router(), |s: &str| Chord::parse(s).unwrap().hotkey().id());
        assert_eq!((route(id("CmdOrCtrl+Shift+Space")), route(id("Alt+KeyS")), route(id("Alt+KeyJ"))), (Some(Slot::Open), Some(Slot::Shot), None));
    }

    #[test]
    fn a_new_chord_registers_before_the_old_one_goes() {
        let (h, log) = rig("CmdOrCtrl+Shift+Space", "");
        log.borrow_mut().clear();
        h.set(Slot::Open, "Alt+KeyJ").unwrap();
        assert_eq!(*log.borrow(), ["+Alt+KeyJ", "-CmdOrCtrl+Shift+Space"]);
        assert_eq!(h.router()(Chord::parse("CmdOrCtrl+Shift+Space").unwrap().hotkey().id()), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_refused_chord_leaves_the_old_one_live() {
        let (h, log) = rig("CmdOrCtrl+Shift+Space", "");
        log.borrow_mut().clear();
        let e = h.set(Slot::Open, "Ctrl+Alt+KeyT").unwrap_err();
        assert_eq!(e, "Couldn't use ⌃⌥T · another app may be using it", "the OS's own words are only logged");
        assert!(log.borrow().is_empty() && h.error(Slot::Open).is_none());
        assert_eq!(h.router()(Chord::parse("CmdOrCtrl+Shift+Space").unwrap().hotkey().id()), Some(Slot::Open));
    }

    #[test]
    fn clearing_and_suspending_unregister() {
        let (h, log) = rig("CmdOrCtrl+Shift+Space", "Alt+KeyS");
        log.borrow_mut().clear();
        h.suspend();
        assert_eq!(*log.borrow(), ["-CmdOrCtrl+Shift+Space", "-Alt+KeyS"]);
        h.resume();
        assert_eq!(log.borrow()[2..], ["+CmdOrCtrl+Shift+Space", "+Alt+KeyS"]);
        h.set(Slot::Shot, "").unwrap();
        assert_eq!(log.borrow().last().unwrap(), "-Alt+KeyS");
    }

    #[test]
    fn a_swap_in_the_file_lands() {
        let (h, log) = rig("CmdOrCtrl+Shift+Space", "Alt+KeyS");
        log.borrow_mut().clear();
        h.sync(&Settings { hotkey: "Alt+KeyS".into(), hotkey_screenshot: "CmdOrCtrl+Shift+Space".into(), ..Default::default() });
        assert!(h.error(Slot::Open).is_none() && h.error(Slot::Shot).is_none());
        assert_eq!(*log.borrow(), ["-CmdOrCtrl+Shift+Space", "-Alt+KeyS", "+Alt+KeyS", "+CmdOrCtrl+Shift+Space"]);
        let (route, id) = (h.router(), |s: &str| Chord::parse(s).unwrap().hotkey().id());
        assert_eq!((route(id("Alt+KeyS")), route(id("CmdOrCtrl+Shift+Space"))), (Some(Slot::Open), Some(Slot::Shot)));
    }

    /// The OS taking a slot's own chord while suspended (or refusing it again at a reload) says so on the slot until a
    /// later `resume` gets it back. A file chord the OS refused keeps its note through that `resume`: it is still not
    /// the live one.
    #[test]
    fn a_chord_lost_at_resume_is_noted_only_until_it_is_back() {
        let refuse = Rc::new(RefCell::new(vec!["Alt+KeyT".to_string()]));
        let (reg, log) = FakeRegistrar::refusing(refuse.clone());
        let h = HotkeyCtl::new();
        let s = Settings { hotkey: "CmdOrCtrl+Shift+Space".into(), hotkey_screenshot: "Alt+KeyT".into(), ..Default::default() };
        h.attach(Box::new(reg), &s);
        let couldnt = |e: Option<String>| e.is_some_and(|e| e.starts_with("Couldn't use "));
        let shot = h.error(Slot::Shot);
        assert!(couldnt(shot.clone()), "{shot:?}");
        refuse.borrow_mut().push("CmdOrCtrl+Shift+Space".into());
        h.suspend();
        h.resume();
        assert!(couldnt(h.error(Slot::Open)), "taken while suspended");
        h.sync(&s);
        assert!(couldnt(h.error(Slot::Open)), "still taken at a reload");
        refuse.borrow_mut().retain(|c| c != "CmdOrCtrl+Shift+Space");
        h.suspend();
        h.resume();
        assert_eq!((h.error(Slot::Open), log.borrow().last().map(String::as_str)), (None, Some("+CmdOrCtrl+Shift+Space")), "live again");
        assert_eq!(h.error(Slot::Shot), shot, "the file's chord is still not live");
    }

    /// A file chord the OS refused, then the slot's own chord lost at a resume, then the file put back to that chord
    /// while it is still taken: the slot says its chord is lost, not the old refusal, and nothing once it is back.
    #[test]
    fn a_file_put_back_to_a_lost_chord_drops_the_old_refusal() {
        let refuse = Rc::new(RefCell::new(vec!["Alt+KeyB".to_string()]));
        let (reg, _) = FakeRegistrar::refusing(refuse.clone());
        let h = HotkeyCtl::new();
        let file = |open: &str| Settings { hotkey: open.into(), ..Default::default() };
        let couldnt = |a: &str| Some(format!("Couldn't use {} · another app may be using it", crate::hotkey::display(a)));
        h.attach(Box::new(reg), &file("Alt+KeyA"));
        h.sync(&file("Alt+KeyB"));
        assert_eq!(h.error(Slot::Open), couldnt("Alt+KeyB"));
        refuse.borrow_mut().push("Alt+KeyA".into());
        h.suspend();
        h.resume();
        h.sync(&file("Alt+KeyA"));
        assert_eq!(h.error(Slot::Open), couldnt("Alt+KeyA"), "lost, not the old refusal");
        refuse.borrow_mut().clear();
        h.suspend();
        h.resume();
        assert_eq!(h.error(Slot::Open), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_bad_or_duplicate_chord_in_the_file_becomes_a_note() {
        let (h, log) = rig("Cmd+Shift+", "Ctrl+Alt+KeyT");
        assert_eq!(h.error(Slot::Open).as_deref(), Some("Not a shortcut Nōtrino understands: Cmd+Shift+"));
        assert!(h.error(Slot::Shot).unwrap().starts_with("Couldn't use ⌃⌥T"));
        let (h2, _) = rig("Alt+KeyJ", "Alt+KeyJ");
        assert_eq!(h2.error(Slot::Shot).as_deref(), Some("⌥J already opens Nōtrino"));
        h.sync(&Settings { hotkey: "Alt+KeyJ".into(), ..Default::default() });
        assert!(h.error(Slot::Open).is_none() && h.error(Slot::Shot).is_none());
        assert_eq!(log.borrow().last().unwrap(), "+Alt+KeyJ");
    }

    /// The settings file may leave the screenshot shortcut empty, never Open Nōtrino's: that is a note on its row.
    #[test]
    fn an_empty_main_shortcut_in_the_file_is_a_note() {
        let (h, log) = rig("", "");
        assert_eq!((h.error(Slot::Open).as_deref(), h.error(Slot::Shot)), (Some("Open Nōtrino needs a shortcut"), None));
        assert!(log.borrow().is_empty());
        let (h, log) = rig("Alt+KeyJ", "");
        h.sync(&Settings { hotkey: String::new(), ..Default::default() });
        assert_eq!(h.error(Slot::Open).as_deref(), Some("Open Nōtrino needs a shortcut"));
        assert_eq!(*log.borrow(), ["+Alt+KeyJ"], "the chord it had stays live, as with a chord that doesn't parse");
    }

    #[test]
    fn a_manager_that_never_started_says_so_on_both_rows() {
        let h = HotkeyCtl::new();
        h.set_unavailable();
        h.sync(&Settings::default());
        for s in [Slot::Open, Slot::Shot] {
            assert_eq!(h.error(s).as_deref(), Some("Shortcut isn't available · another app may be using it"));
        }
        h.set(Slot::Open, "Alt+KeyJ").unwrap();
        assert_eq!(h.error(Slot::Open).as_deref(), Some(UNAVAILABLE), "kept for the next launch, and still not live");
    }

    #[test]
    fn a_bench_attach_registers_only_the_test_chords() {
        let (reg, log) = fakes::FakeRegistrar::new(&[]);
        let h = HotkeyCtl::new();
        h.attach_bench(Box::new(reg));
        let want: Vec<String> = BENCH_CHORDS.iter().map(|c| format!("+{}", Chord::parse(c).unwrap().canonical())).collect();
        let gone: Vec<String> = BENCH_CHORDS.iter().map(|c| format!("-{}", Chord::parse(c).unwrap().canonical())).collect();
        assert_eq!(*log.borrow(), want);
        let real = Settings { hotkey: "CmdOrCtrl+Shift+Space".into(), hotkey_screenshot: "CmdOrCtrl+Shift+KeyJ".into(), ..Default::default() };
        assert_eq!(h.set(Slot::Open, "CmdOrCtrl+Shift+Space"), Err(BENCH_ONLY.into()));
        h.sync(&real);
        assert_eq!(*log.borrow(), want, "sync registers nothing");
        let route = h.router();
        let routed = || BENCH_CHORDS.map(|c| route(Chord::parse(c).unwrap().hotkey().id()));
        assert_eq!(routed(), [Some(Slot::Open); 2]);
        // A recording or a relaunch: the bench chords step aside, and only they come back.
        h.suspend();
        assert_eq!(log.borrow()[2..], gone, "suspend releases exactly the bench chords");
        assert_eq!(routed(), [None; 2]);
        assert_eq!(h.set(Slot::Open, "CmdOrCtrl+Shift+Space"), Err(BENCH_ONLY.into()), "suspended too");
        h.sync(&real);
        h.resume();
        assert_eq!(*log.borrow(), [want.clone(), gone, want].concat(), "nothing else is ever registered or released");
        assert_eq!(routed(), [Some(Slot::Open); 2]);
        assert_eq!((h.error(Slot::Open), h.error(Slot::Shot)), (None, None));
    }

    /// A bench build whose OS side never started: no chord is held, so Settings can't save one.
    #[test]
    fn the_bench_lock_holds_without_the_os_side() {
        let h = HotkeyCtl::new();
        h.set(Slot::Open, "Alt+KeyJ").unwrap();
        h.set_unavailable();
        h.lock_bench();
        assert_eq!(h.set(Slot::Open, "CmdOrCtrl+Shift+Space"), Err(BENCH_ONLY.into()));
        h.sync(&Settings { hotkey: "CmdOrCtrl+Shift+Space".into(), ..Default::default() });
        h.suspend();
        h.resume();
        assert!(h.slots.borrow().iter().all(|st| st.want.is_none() && st.live.is_none()), "the chord held before the lock is gone");
        assert_eq!(h.error(Slot::Open).as_deref(), Some(UNAVAILABLE));
    }
}
