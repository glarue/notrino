//! Relaunch: the new Nōtrino starts in this one's place, and this one lets go of what the new one takes. The same
//! steps serve the Slint app and the other UI.
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::appstate::AppState;
use crate::hotkey::ctl::HotkeyCtl;
use crate::tray::TraySwitch;

/// What Settings runs as a shortcut recording starts (true) and ends (false): the global shortcuts step aside while one
/// is being recorded, so pressing a live one records it instead of opening the panel, and come back after. Open
/// Nōtrino's chord may not come back (another app took it meanwhile), so the menu-bar icon is synced then.
pub fn recording_hook(h: Rc<HotkeyCtl>, tray: Rc<TraySwitch>, st: Arc<AppState>) -> impl Fn(bool) {
    move |on| {
        if on {
            h.suspend();
        } else {
            h.resume();
            tray.sync(&st.settings.get(), &h, st.forces_icon());
        }
    }
}

/// Starts a new Nōtrino in this one's place: `prep` stores what is pending and lets go of what the new one takes (the
/// shortcuts, the icon), then `spawn` starts it. A spawn that fails is logged, and `undo` takes those back, so this
/// one goes on as before. `Some(true)` when the new one started (`started` is set then, and this one quits next),
/// `Some(false)` when it didn't. Once `started` is set, a second press does nothing: `None`.
pub fn relaunch_now(started: &AtomicBool, prep: impl FnOnce(), spawn: impl FnOnce() -> std::io::Result<()>, undo: impl FnOnce()) -> Option<bool> {
    if started.load(Ordering::SeqCst) {
        return None;
    }
    prep();
    match spawn() {
        Ok(()) => {
            started.store(true, Ordering::SeqCst);
            Some(true)
        }
        Err(e) => {
            log::error!("couldn't relaunch: {e}");
            undo();
            Some(false)
        }
    }
}

/// A relaunch's last step before the spawn: the new Nōtrino registers the same shortcuts and shows its own icon, so this
/// one lets go of both. The icon hides through the switch, so `take_back` can show it again.
pub fn let_go(h: &HotkeyCtl, tray: &TraySwitch) {
    h.suspend();
    tray.show(false);
}

/// A failed relaunch's undo: the shortcuts come back, then the icon as `TraySwitch::sync` says for `s` and `forced`.
pub fn take_back(h: &HotkeyCtl, tray: &TraySwitch, s: &notrino_core::Settings, forced: bool) {
    h.resume();
    tray.sync(s, h, forced);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// Relaunch spawns the new Nōtrino only after this one has flushed and let go of its shortcuts and icon. A spawn that
    /// works ends there (the quit follows); one that fails takes them back, so this Nōtrino goes on as before.
    #[test]
    fn relaunch_spawns_after_the_flush_and_undoes_on_failure() {
        let s = notrino_core::Settings { hotkey: "CmdOrCtrl+Shift+Space".into(), hotkey_screenshot: "Alt+KeyS".into(), menu_bar_icon: true, ..Default::default() };
        // Attached shortcuts and a shown icon, each logging what the OS hears.
        let rig = || {
            let (reg, keys) = crate::hotkey::ctl::fakes::FakeRegistrar::new(&[]);
            let h = HotkeyCtl::new();
            h.attach(Box::new(reg), &s);
            let (tray, shown) = (TraySwitch::new(), Rc::new(RefCell::new(vec![])));
            let l = shown.clone();
            tray.set_sink(move |on| l.borrow_mut().push(on));
            tray.sync(&s, &h, false);
            keys.borrow_mut().clear();
            shown.borrow_mut().clear();
            (h, tray, keys, shown)
        };
        let order = RefCell::new(vec![]);
        let started = AtomicBool::new(false);
        let go = |h: &HotkeyCtl, tray: &TraySwitch, spawned: std::io::Result<()>| {
            started.store(false, Ordering::SeqCst);
            relaunch_now(
                &started,
                || {
                    order.borrow_mut().push("prep");
                    let_go(h, tray);
                },
                || {
                    order.borrow_mut().push("spawn");
                    spawned
                },
                || {
                    order.borrow_mut().push("undo");
                    take_back(h, tray, &s, false);
                },
            )
        };

        let (h, tray, keys, shown) = rig();
        assert_eq!(go(&h, &tray, Ok(())), Some(true));
        assert!(started.load(Ordering::SeqCst), "the quit follows");
        assert_eq!(order.take(), ["prep", "spawn"]);
        assert_eq!(*keys.borrow(), ["-CmdOrCtrl+Shift+Space", "-Alt+KeyS"], "prep let the shortcuts go");
        assert_eq!(*shown.borrow(), [false], "and the icon");

        let (h, tray, keys, shown) = rig();
        assert_eq!(go(&h, &tray, Err(std::io::Error::other("no such file"))), Some(false));
        assert!(!started.load(Ordering::SeqCst), "a later press tries again");
        assert_eq!(order.take(), ["prep", "spawn", "undo"]);
        assert_eq!(*keys.borrow(), ["-CmdOrCtrl+Shift+Space", "-Alt+KeyS", "+CmdOrCtrl+Shift+Space", "+Alt+KeyS"], "the shortcuts come back");
        assert_eq!(*shown.borrow(), [false, true], "and the icon");
    }

    /// A second Relaunch press before the quit runs does nothing: the new Nōtrino was started already, and this one has
    /// let go of its shortcuts and icon.
    #[test]
    fn a_second_relaunch_press_before_the_quit_does_nothing() {
        let (started, order) = (AtomicBool::new(false), RefCell::new(vec![]));
        let press = || {
            relaunch_now(
                &started,
                || order.borrow_mut().push("prep"),
                || {
                    order.borrow_mut().push("spawn");
                    Ok(())
                },
                || order.borrow_mut().push("undo"),
            )
        };
        assert_eq!(press(), Some(true));
        assert_eq!(press(), None);
        assert_eq!(order.take(), ["prep", "spawn"], "started once");
    }
}
