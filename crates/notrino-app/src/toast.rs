//! Toasts on the menu-bar icon: pure generation logic plus the platform setter.
//! As in the Tauri app, a toast is the tray title on macOS (no window) and the tooltip elsewhere. Where the icon can
//! pulse (`Pulse`: macOS), a plain save (`Notice::Saved`) says nothing there: the icon pulses instead.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;
use tray_icon::TrayIcon;

use crate::error::{Notice, DEGRADED_MS};
use crate::uiloop::Ui;

/// Shown (a success) when a dismiss kept a draft.
pub const DRAFT_KEPT: &str = "Draft kept · ⌥⌘Z to restore";

/// Ends a panel save's line once the panel let go of its text (`AppError::restore_notice`): the text is a kept draft,
/// and ⌥⌘Z brings it back.
pub const RESTORE_HINT: &str = " · ⌥⌘Z to restore";

/// On the icon when a panel save the panel let go of hasn't landed `timeouts.save` after it was sent (the panel open
/// shows today's line instead).
pub const SAVE_STUCK_HIDDEN: &str = "Notes folder isn't responding · text kept · ⌥⌘Z to restore";

/// The panel's edit met a change made elsewhere that it can't merge with, after the panel let go of it: nothing was
/// written, and its draft stays.
pub const EDIT_CONFLICT_HIDDEN: &str = "Note changed elsewhere · not saved · ⌥⌘Z to restore";

/// Pinned on the icon while drafts wait in memory (`Ctl::sync_waiting`): the drafts folder refused them, so a quit or
/// relaunch would lose them. The panel's own red line, for text still in its editor, is another (`Op::KeepDraftNowhere`'s).
pub const DRAFTS_WAITING: &str = "Draft couldn't be saved anywhere · keep Nōtrino open until it's saved";

/// How long the icon's pulse for a plain save lasts.
pub const PULSE_MS: u64 = 800;

/// The icon's pulse for a plain save (`Notice::Saved`): macOS's `platform::TrayPulse`.
pub trait Pulse {
    /// Plays the pulse from its start, cutting short one playing now.
    fn play(&self);
    /// Ends a pulse playing now.
    fn stop(&self);
}

/// Generation counter: the latest toast wins, an older one's clear is a no-op.
#[derive(Default)]
pub struct Toasts {
    gen: u64,
}

impl Toasts {
    /// Starts a toast and returns its generation.
    pub fn show(&mut self) -> u64 {
        self.gen += 1;
        self.gen
    }

    /// True once a later toast replaced `gen`.
    pub fn expired(&self, gen: u64) -> bool {
        gen != self.gen
    }
}

/// Puts text on the tray icon (`None` restores it).
fn set_text(tray: &TrayIcon, msg: Option<&str>) {
    #[cfg(target_os = "macos")]
    let _ = tray.set_title(msg.map(|m| format!(" {m}")));
    #[cfg(not(target_os = "macos"))]
    let _ = tray.set_tooltip(Some(msg.unwrap_or(crate::DISPLAY_NAME)));
}

/// Shows notices on one tray icon, each for its policy time (`Notice::lasts`), over a line that may be pinned there
/// (`pin`); a plain save pulses the icon instead where it can (`Pulse`). Main thread only (it times toasts on the
/// `UiLoop`).
pub struct Toaster {
    inner: Rc<Inner>,
    /// Ends each toast when its time is up.
    ui: Ui,
}

struct Inner {
    tray: Option<TrayIcon>,
    /// Holds a switched-off icon on (`TraySwitch::hold`) while a toast that must be seen, or a pinned line, shows.
    hold: Rc<dyn Fn(bool)>,
    gens: RefCell<Toasts>,
    /// `hold(true)` was called and not released yet.
    held: Cell<bool>,
    /// A toast shows (over the pinned line, if any).
    toast: Cell<bool>,
    /// The toasts showing since the icon was last without one hold it on until the latest ends: one of them wasn't a
    /// success, or the icon was already held when it came.
    toast_holds: Cell<bool>,
    /// The line pinned on the icon, shown whenever no toast is.
    pinned: RefCell<Option<String>>,
    /// What the icon says now; `None` is its own title.
    text: RefCell<Option<String>>,
    /// Plays for a plain save, in place of its text. Without one (off macOS, no icon) a plain save says "Saved", as
    /// any success does.
    pulse: Option<Rc<dyn Pulse>>,
}

impl Toaster {
    pub fn new(tray: Option<TrayIcon>, hold: Rc<dyn Fn(bool)>, pulse: Option<Rc<dyn Pulse>>, ui: Ui) -> Self {
        let inner = Inner {
            tray,
            hold,
            gens: RefCell::default(),
            held: Cell::new(false),
            toast: Cell::new(false),
            toast_holds: Cell::new(false),
            pinned: RefCell::new(None),
            text: RefCell::new(None),
            pulse,
        };
        Toaster { inner: Rc::new(inner), ui }
    }

    /// Shows `n` until it ends or a later toast replaces it. Anything but a success holds the icon on (a degraded
    /// notice must be seen with the icon switched off), as does any toast that comes while the icon is held; the hold
    /// ends when the latest toast ends, whatever its kind, unless a line is pinned. The pinned line shows again then.
    ///
    /// With a pulse, a plain save (`Notice::Saved`) only plays the pulse (again, from its start, if it is playing): it
    /// sets no text and never holds the icon on, and it leaves a toast showing now to its own time and hold, as it
    /// leaves a pinned line. (Ending a warning that holds a switched-off icon on would take the icon away, the warning
    /// mid-read and the pulse with it.) Any other notice stops the pulse. Without one, a plain save is a success like
    /// any other.
    pub fn show(&self, n: &Notice) {
        let inner = &self.inner;
        if let (Notice::Saved, Some(pulse)) = (n, &inner.pulse) {
            pulse.play();
            return;
        }
        inner.stop_pulse();
        inner.say(Some(n.text()));
        let gen = inner.gens.borrow_mut().show();
        inner.toast.set(true);
        if !matches!(n, Notice::Success(_) | Notice::Saved) || inner.held.get() {
            inner.toast_holds.set(true);
        }
        inner.sync_hold();
        let lasts = n.lasts().unwrap_or(Duration::from_millis(DEGRADED_MS));
        let inner = inner.clone();
        self.ui.once(lasts, Box::new(move || inner.expire(gen)));
    }

    /// Pins `line` on the icon until it is unpinned (`None`): it shows whenever no toast does, and holds a switched-off
    /// icon on. A toast showing now keeps the icon's text until it ends. A line pinned stops the pulse.
    pub fn pin(&self, line: Option<&str>) {
        let inner = &self.inner;
        if line.is_some() {
            inner.stop_pulse();
        }
        *inner.pinned.borrow_mut() = line.map(str::to_string);
        if !inner.toast.get() {
            inner.say(line);
        }
        inner.sync_hold();
    }

    /// What the icon says now (`None`: its own title).
    #[cfg(any(test, feature = "test-support"))]
    pub fn text(&self) -> Option<String> {
        self.inner.text.borrow().clone()
    }
}

impl Inner {
    /// Toast `gen` ran its time: unless a later one replaced it, the icon goes back to the pinned line (or its own), and
    /// the toasts' hold ends.
    fn expire(&self, gen: u64) {
        if self.gens.borrow().expired(gen) {
            return;
        }
        self.toast.set(false);
        self.toast_holds.set(false);
        let pinned = self.pinned.borrow().clone();
        self.say(pinned.as_deref());
        self.sync_hold();
    }

    /// Ends a pulse playing now, if the icon has one.
    fn stop_pulse(&self) {
        if let Some(p) = &self.pulse {
            p.stop();
        }
    }

    /// Holds the icon on while the toasts or a pinned line need it; `hold` hears only a change.
    fn sync_hold(&self) {
        let on = self.toast_holds.get() || self.pinned.borrow().is_some();
        if self.held.replace(on) != on {
            (self.hold)(on);
        }
    }

    /// Puts `msg` on the icon (`None`: its own title).
    fn say(&self, msg: Option<&str>) {
        *self.text.borrow_mut() = msg.map(str::to_string);
        if let Some(tray) = &self.tray {
            set_text(tray, msg);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::uiloop::ManualLoop;
    use std::sync::Arc;

    #[test]
    fn latest_toast_wins() {
        let mut t = Toasts::default();
        let a = t.show();
        let b = t.show();
        assert!(t.expired(a));
        assert!(!t.expired(b));
    }

    /// Records what the toaster asks of the pulse.
    struct Recording(Rc<RefCell<Vec<&'static str>>>);

    impl Pulse for Recording {
        fn play(&self) {
            self.0.borrow_mut().push("play");
        }

        fn stop(&self) {
            self.0.borrow_mut().push("stop");
        }
    }

    /// A toaster with no icon and a pulse (as on macOS), what its hold and its pulse heard, and the loop it times its
    /// toasts on.
    fn toaster() -> (Toaster, Rc<RefCell<Vec<bool>>>, Rc<RefCell<Vec<&'static str>>>, Arc<ManualLoop>) {
        let l = ManualLoop::new();
        let (holds, pulses) = (Rc::new(RefCell::new(vec![])), Rc::new(RefCell::new(vec![])));
        let h = holds.clone();
        let t = Toaster::new(None, Rc::new(move |on| h.borrow_mut().push(on)), Some(Rc::new(Recording(pulses.clone()))), l.ui());
        (t, holds, pulses, l)
    }

    /// Without a pulse (off macOS), a plain save says "Saved" for a success's time, as before, and doesn't hold the
    /// icon on.
    #[test]
    fn without_a_pulse_a_save_says_saved() {
        let l = ManualLoop::new();
        let holds = Rc::new(RefCell::new(vec![]));
        let h = holds.clone();
        let t = Toaster::new(None, Rc::new(move |on| h.borrow_mut().push(on)), None, l.ui());
        t.show(&Notice::Saved);
        assert_eq!(t.text().as_deref(), Some("Saved"));
        l.advance(Duration::from_millis(crate::error::SUCCESS_MS + 100));
        assert_eq!((t.text(), holds.borrow().clone()), (None, vec![]), "it ends, and never held the icon");
    }

    #[test]
    fn a_save_pulses_instead_of_saying_saved() {
        let (t, holds, pulses, _) = toaster();
        t.show(&Notice::Saved);
        assert_eq!(t.text(), None);
        assert_eq!(*pulses.borrow(), ["play"]);
        assert!(holds.borrow().is_empty(), "a pulse never holds the icon on");
    }

    /// A warning on a switched-off icon holds it on: a save mid-read must not end it (the icon would go, and with it the
    /// warning and the pulse).
    #[test]
    fn a_save_leaves_a_text_toast_to_its_own_time() {
        let (t, holds, pulses, l) = toaster();
        t.show(&Notice::Degraded("x".into()));
        assert_eq!((t.text().as_deref(), holds.borrow().clone()), (Some("x"), vec![true]));
        pulses.borrow_mut().clear();
        t.show(&Notice::Saved);
        assert_eq!(*pulses.borrow(), ["play"], "the pulse plays");
        assert_eq!((t.text().as_deref(), holds.borrow().clone()), (Some("x"), vec![true]), "the toast and its hold stay");
        l.advance(Duration::from_millis(DEGRADED_MS - 100));
        assert_eq!((t.text().as_deref(), holds.borrow().clone()), (Some("x"), vec![true]), "for the toast's whole time");
        l.advance(Duration::from_millis(200));
        assert_eq!((t.text(), holds.borrow().clone()), (None, vec![true, false]), "then they end on its timer");
        assert_eq!(*pulses.borrow(), ["play"]);
    }

    #[test]
    fn a_save_keeps_a_pinned_line() {
        let (t, _, pulses, _) = toaster();
        t.pin(Some("waiting"));
        pulses.borrow_mut().clear();
        t.show(&Notice::Saved);
        assert_eq!(t.text().as_deref(), Some("waiting"));
        assert_eq!(*pulses.borrow(), ["play"]);
    }

    #[test]
    fn a_text_toast_or_pin_stops_the_pulse() {
        let (t, _, pulses, l) = toaster();
        t.show(&Notice::Saved);
        t.show(&Notice::Degraded("x".into()));
        assert_eq!(*pulses.borrow(), ["play", "stop"]);
        l.advance(Duration::from_millis(DEGRADED_MS + 100)); // the toast ends
        t.show(&Notice::Saved);
        t.pin(Some("w"));
        assert_eq!(*pulses.borrow(), ["play", "stop", "play", "stop"]);
        assert_eq!(t.text().as_deref(), Some("w"), "a pin during a pulse shows at once");
    }

    #[test]
    fn a_second_save_restarts_the_pulse() {
        let (t, _, pulses, _) = toaster();
        t.show(&Notice::Saved);
        t.show(&Notice::Saved);
        assert_eq!(*pulses.borrow(), ["play", "play"]);
    }
}
