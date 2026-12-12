//! Toasts on the menu-bar icon: pure generation logic plus the platform setter.
//! As in the Tauri app, a toast is the tray title on macOS (no window) and the tooltip elsewhere.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;
use tray_icon::TrayIcon;

use crate::error::{Notice, DEGRADED_MS};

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
/// (`pin`). Main thread only (it uses `slint::Timer`).
pub struct Toaster {
    inner: Rc<Inner>,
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
}

impl Toaster {
    pub fn new(tray: Option<TrayIcon>, hold: Rc<dyn Fn(bool)>) -> Self {
        let inner = Inner {
            tray,
            hold,
            gens: RefCell::default(),
            held: Cell::new(false),
            toast: Cell::new(false),
            toast_holds: Cell::new(false),
            pinned: RefCell::new(None),
            text: RefCell::new(None),
        };
        Toaster { inner: Rc::new(inner) }
    }

    /// Shows `n` until it ends or a later toast replaces it. Anything but a success holds the icon on (a degraded
    /// notice must be seen with the icon switched off), as does any toast that comes while the icon is held; the hold
    /// ends when the latest toast ends, whatever its kind, unless a line is pinned. The pinned line shows again then.
    pub fn show(&self, n: &Notice) {
        let inner = &self.inner;
        inner.say(Some(n.text()));
        let gen = inner.gens.borrow_mut().show();
        inner.toast.set(true);
        if !matches!(n, Notice::Success(_)) || inner.held.get() {
            inner.toast_holds.set(true);
        }
        inner.sync_hold();
        let lasts = n.lasts().unwrap_or(Duration::from_millis(DEGRADED_MS));
        let inner = inner.clone();
        slint::Timer::single_shot(lasts, move || inner.expire(gen));
    }

    /// Pins `line` on the icon until it is unpinned (`None`): it shows whenever no toast does, and holds a switched-off
    /// icon on. A toast showing now keeps the icon's text until it ends.
    pub fn pin(&self, line: Option<&str>) {
        let inner = &self.inner;
        *inner.pinned.borrow_mut() = line.map(str::to_string);
        if !inner.toast.get() {
            inner.say(line);
        }
        inner.sync_hold();
    }

    /// What the icon says now (`None`: its own title).
    #[cfg(test)]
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

    #[test]
    fn latest_toast_wins() {
        let mut t = Toasts::default();
        let a = t.show();
        let b = t.show();
        assert!(t.expired(a));
        assert!(!t.expired(b));
    }
}
