//! Pure window lifecycle: when to show, raise and hide the panel, the Settings window, the browse window, the About
//! window and the picture viewer, switch the Dock icon and hand focus back. A hide the user asked for waits for
//! `Host::release` to keep the panel's text, and the browse window's close for `Host::release_browse` to save the
//! block being edited. No OS calls: `Host` is the seam (`app.rs` implements it over `PanelHost`, `Focus`, the
//! Settings, browse and About windows and `ViewerHost`).
use crate::window::{dock_policy, hide_on_resign, DockPolicy};
use notrino_core::WindowBehavior;

pub trait Host {
    /// Shows the panel at its placed spot (a fresh show: it was hidden).
    fn show(&mut self);
    /// Brings an already visible panel to the front and makes it key. Never repositions it: the user may
    /// have dragged it since the show.
    fn raise(&mut self);
    /// The user came back to the shown panel (it became key again): what changed outside meanwhile shows.
    fn returned(&mut self);
    fn hide(&mut self);
    /// Keeps what the panel holds before it hides: its text written where the hide can't lose it. False when some text
    /// could be written nowhere (its line is up): a hide the user asked for is then refused, and the panel stays up.
    fn release(&mut self) -> bool;
    /// The panel is the key window.
    fn is_key(&self) -> bool;
    fn set_dock(&mut self, p: DockPolicy);
    /// Remember the frontmost app so `restore_front` can hand focus back.
    fn record_front(&mut self);
    /// Hand focus back to the recorded app. True if it had to be handed back.
    fn restore_front(&mut self) -> bool;
    /// Shows the Settings window and makes the app active (it raises an open one). False when the window could not be
    /// shown.
    fn show_settings(&mut self) -> bool;
    fn hide_settings(&mut self);
    /// Shows the About window and makes the app active (it raises an open one). False when the window could not be
    /// shown.
    fn show_about(&mut self) -> bool;
    fn hide_about(&mut self);
    /// Shows the browse window and makes the app active (it raises an open one). False when the window could not be
    /// shown.
    fn show_browse(&mut self) -> bool;
    /// Saves the block being edited in the browse window before it closes. False when its text couldn't be saved (its
    /// line is up): a close is then refused, and the window stays up. True when the window isn't open.
    fn release_browse(&mut self) -> bool;
    /// Hides the browse window, keeping its frame.
    fn hide_browse(&mut self);
    /// The app is active (macOS: `NSApp.isActive`).
    fn app_active(&self) -> bool;
    /// Attach a screenshot to the panel's compose unless it has one.
    fn request_shot(&mut self);
    /// Shows the viewer and gives it the keyboard, without making the app active. False when there is nothing to show.
    fn show_viewer(&mut self) -> bool;
    /// Hides the viewer and drops what it holds.
    fn hide_viewer(&mut self);
    /// Gives the shown browse window the keyboard again, where it is.
    fn focus_browse(&mut self);
    /// Checks for a newer Nōtrino now, whatever the setting says (`UpdateCtl::check_now`).
    fn check_for_updates(&mut self);
    /// Hands the ready update to the updater, which applies it once Nōtrino quits and starts the new version; then Quit
    /// follows, through the queue (`UpdateCtl::restart`). A hand-off that fails quits nothing.
    fn restart_to_update(&mut self);
    /// Copies Nōtrino into Applications and starts it there; then Quit follows, through the queue
    /// (`UpdateCtl::move_to_applications`). A move that is cancelled or fails quits nothing.
    fn move_to_applications(&mut self);
}

/// The window a picture was opened from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Opener {
    /// The panel.
    Panel,
    /// The browse window.
    Browse,
}

/// Where the keyboard went when the viewer lost it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyWent {
    /// Out of the app (a click in another app, ⌘Tab).
    OtherApp,
    /// To another of Nōtrino's windows.
    Ours,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input {
    Hotkey,
    /// The "Open with screenshot" shortcut.
    ShotHotkey,
    TrayNewNote,
    Esc,
    Close,
    Saved { keep_open: bool },
    ResignActive,
    BecameKey,
    Quit,
    /// The tray's "Settings…", ⌘, in the panel or the ⋯ menu's row.
    OpenSettings,
    /// Esc, ⌘W or the close button in the Settings window.
    SettingsClosed,
    /// The tray's About Nōtrino: the About window.
    OpenAbout,
    /// Esc, ⌘W or the close button in the About window.
    AboutClosed,
    /// The tray's "Check for Updates…": the About window, where the status shows, and a check now.
    CheckForUpdates,
    /// The tray's "Restart to Update (x.y.z)", offered while an update is ready: the update handed off, then Quit.
    RestartToUpdate,
    /// The tray's "Move to Applications…", offered while updates pause on the disk image or translocated: the app copied
    /// into Applications and started there, then Quit.
    MoveToApplications,
    /// ⌘⇧B in the panel, its footer button or ⋯ row, the tray's "Browse notes", or a `notrino://` link.
    OpenBrowse,
    /// ⌘W or the close button in the browse window.
    BrowseClosed,
    /// A picture opened from `from`: the viewer shows it (the controller already holds the pictures).
    OpenViewer { from: Opener },
    /// Esc, Space or ⌘W in the viewer.
    ViewerClosed,
    /// The viewer stopped being the key window.
    ViewerResigned { to: KeyWent },
    /// The panel's picture dialog ("Attach Picture…") opened, a sheet on the panel.
    PickerOpened,
    /// That dialog closed.
    PickerClosed,
    /// Files were dropped on the panel while it had the keyboard, and it gives the app they came from back: the resign
    /// that causes is no click-away. Raised just before, and `FrontGivenBack` once the panel has the keyboard again.
    GivingFrontBack,
    /// That's done.
    FrontGivenBack,
}

pub struct Shell {
    pub visible: bool,
    /// The Settings window is showing.
    pub settings_open: bool,
    /// The browse window is showing.
    pub browse_open: bool,
    /// The About window is showing.
    pub about_open: bool,
    /// The viewer is showing: the window it was opened from.
    pub viewer_open: Option<Opener>,
    /// The panel's picture dialog is up, a sheet on the shown panel.
    pub picker_open: bool,
    /// The shown panel gives the app in front back after a drop (`Input::GivingFrontBack`).
    pub giving_front_back: bool,
    show_gen: u64,
    saving: bool,
    /// A click-away arrived during a save: hide once it ends.
    hide_after_save: bool,
    behavior: WindowBehavior,
}

impl Shell {
    pub fn new(b: WindowBehavior) -> Shell {
        Shell {
            visible: false,
            settings_open: false,
            browse_open: false,
            about_open: false,
            viewer_open: None,
            picker_open: false,
            giving_front_back: false,
            show_gen: 0,
            saving: false,
            hide_after_save: false,
            behavior: b,
        }
    }

    /// A window of ours other than the panel shows (Settings, the browse window or About): Nōtrino is frontmost, so the
    /// app it was opened over stays recorded, and a panel hide hands nothing back.
    fn other_window(&self) -> bool {
        self.settings_open || self.browse_open || self.about_open
    }

    /// The Dock policy for the windows showing now.
    fn dock(&self) -> DockPolicy {
        dock_policy(self.visible, self.settings_open, self.browse_open, self.about_open)
    }

    /// Bumped on every fresh show (not on a raise); lets background work detect a stale show.
    pub fn show_gen(&self) -> u64 {
        self.show_gen
    }

    pub fn set_behavior(&mut self, b: WindowBehavior) {
        self.behavior = b;
    }

    pub fn begin_save(&mut self) {
        self.saving = true;
    }

    /// Ends a save; a click-away that arrived meanwhile hides now (with the usual single focus restore).
    pub fn end_save(&mut self, host: &mut impl Host) {
        self.saving = false;
        if std::mem::take(&mut self.hide_after_save) && self.visible {
            self.hide(host, false);
        }
    }

    pub fn handle(&mut self, i: Input, host: &mut impl Host) {
        match i {
            Input::Hotkey => {
                if !self.visible {
                    self.show(host);
                } else if host.is_key() {
                    self.hide(host, true);
                } else {
                    host.raise(); // covered by another window: raise, keep the recorded app
                }
            }
            // Shows or raises, never hides: a second press must not throw the panel away.
            Input::ShotHotkey => {
                if self.visible {
                    host.raise();
                } else {
                    self.show(host);
                }
                host.request_shot();
            }
            Input::TrayNewNote => {
                if self.visible {
                    host.raise();
                } else {
                    self.show(host);
                }
            }
            Input::Esc | Input::Close => {
                if self.visible {
                    self.hide(host, true);
                }
            }
            // Quit from the tray while another app is active must not pull focus back. Never refused: what `release`
            // couldn't keep goes with the app, and Quit's flush logs it.
            Input::Quit => {
                self.close_viewer(host);
                if self.visible {
                    let restore = host.is_key();
                    host.release();
                    self.order_out(host, restore);
                }
                if self.settings_open {
                    self.settings_open = false;
                    host.hide_settings();
                }
                if self.about_open {
                    self.about_open = false;
                    host.hide_about();
                }
                // Asked, but never refused: the window's hide keeps an edit it can't save as a draft.
                if self.browse_open {
                    self.browse_open = false;
                    host.release_browse();
                    host.hide_browse();
                }
            }
            // The save took the text: hides whatever `release` says of what is left.
            Input::Saved { keep_open } => {
                if !keep_open && self.visible {
                    host.release();
                    self.order_out(host, true);
                }
            }
            Input::ResignActive => {
                // The panel lost key to the viewer: not a click-away (the viewer's own resign tells one). Nor to its own
                // picture dialog, nor as it gives the app in front back after a drop.
                if self.viewer_open.is_some() || self.picker_open || self.giving_front_back {
                    return;
                }
                // The panel lost key to our own Settings, browse or About window: not a click-away.
                if self.other_window() && host.app_active() {
                    return;
                }
                self.click_away(host);
            }
            // The user came back: a click-away deferred behind a save no longer applies.
            Input::BecameKey => {
                self.hide_after_save = false;
                if self.visible {
                    host.returned();
                }
            }
            Input::OpenSettings => {
                let opening = !self.settings_open;
                // Opened over another app: remember it. Opened beside another window of ours: its record stands.
                if !self.visible && !self.other_window() {
                    host.record_front();
                }
                // A window that failed to open leaves nothing open: no Settings, no Dock icon for it.
                if !host.show_settings() && opening {
                    return;
                }
                self.settings_open = true;
                host.set_dock(self.dock());
            }
            Input::SettingsClosed => {
                if !self.settings_open {
                    return;
                }
                self.settings_open = false;
                host.hide_settings();
                host.set_dock(self.dock());
                // The last window closed hands focus back; beside another, the last of them will.
                if !self.visible && !self.other_window() {
                    host.restore_front();
                }
            }
            Input::OpenAbout => self.open_about(host),
            // The check runs even when the window can't show.
            Input::CheckForUpdates => {
                self.open_about(host);
                host.check_for_updates();
            }
            // Quit, which the hand-off raises, closes the windows.
            Input::RestartToUpdate => host.restart_to_update(),
            // As Restart: Quit, which a done move raises, closes the windows.
            Input::MoveToApplications => host.move_to_applications(),
            Input::AboutClosed => {
                if !self.about_open {
                    return;
                }
                self.about_open = false;
                host.hide_about();
                host.set_dock(self.dock());
                if !self.visible && !self.other_window() {
                    host.restore_front();
                }
            }
            // As Settings: shows or raises the browse window, never touching the panel.
            Input::OpenBrowse => {
                let opening = !self.browse_open;
                if !self.visible && !self.other_window() {
                    host.record_front();
                }
                if !host.show_browse() && opening {
                    return;
                }
                self.browse_open = true;
                host.set_dock(self.dock());
            }
            // Refused while the block being edited can't be saved: the window stays up, under the line that says why.
            Input::BrowseClosed => {
                if !self.browse_open || !host.release_browse() {
                    return;
                }
                self.browse_open = false;
                if self.viewer_open == Some(Opener::Browse) {
                    self.close_viewer(host);
                }
                host.hide_browse();
                host.set_dock(self.dock());
                if !self.visible && !self.other_window() {
                    host.restore_front();
                }
            }
            // Only from a window that shows. Nothing is recorded and the Dock is left alone: the viewer never makes the
            // app active, and the window it opened from stays.
            Input::OpenViewer { from } => {
                let shows = match from {
                    Opener::Panel => self.visible,
                    Opener::Browse => self.browse_open,
                };
                if shows && host.show_viewer() {
                    self.viewer_open = Some(from);
                }
            }
            // The keyboard goes back to the window it was opened from.
            Input::ViewerClosed => match self.close_viewer(host) {
                Some(Opener::Panel) if self.visible => host.raise(),
                Some(Opener::Browse) if self.browse_open => host.focus_browse(),
                _ => {}
            },
            // The keyboard went elsewhere: nothing is handed back. Gone to another app, it is a click-away for the
            // panel.
            Input::ViewerResigned { to } => {
                if self.close_viewer(host).is_some() && to == KeyWent::OtherApp {
                    self.click_away(host);
                }
            }
            // Only on a shown panel; its hide ends it too.
            Input::PickerOpened => self.picker_open = self.visible,
            Input::PickerClosed => self.picker_open = false,
            Input::GivingFrontBack => self.giving_front_back = self.visible,
            Input::FrontGivenBack => self.giving_front_back = false,
        }
    }

    /// As Settings: shows or raises the About window, never touching Settings or the panel.
    fn open_about(&mut self, host: &mut impl Host) {
        let opening = !self.about_open;
        if !self.visible && !self.other_window() {
            host.record_front();
        }
        if !host.show_about() && opening {
            return;
        }
        self.about_open = true;
        host.set_dock(self.dock());
    }

    /// The keyboard left the app: in Hide on click away the panel hides (once a save running ends), and focus stays
    /// with the app clicked.
    fn click_away(&mut self, host: &mut impl Host) {
        if self.visible && hide_on_resign(self.behavior) {
            if self.saving {
                self.hide_after_save = true;
            } else {
                self.hide(host, false);
            }
        }
    }

    /// Hides the viewer if it shows. Returns the window it was opened from.
    fn close_viewer(&mut self, host: &mut impl Host) -> Option<Opener> {
        let from = self.viewer_open.take()?;
        host.hide_viewer();
        Some(from)
    }

    fn show(&mut self, host: &mut impl Host) {
        self.show_gen += 1;
        self.visible = true;
        self.hide_after_save = false;
        // With Settings, the browse window or About open Nōtrino is frontmost: the app recorded when it opened stands.
        if !self.other_window() {
            host.record_front();
        }
        host.show();
        host.set_dock(self.dock());
    }

    /// A hide the user asked for (Esc, Close, the hotkey, a click-away): only once `release` kept what the panel holds.
    /// Refused, the panel stays up with its text in the editor, under the line that says why.
    fn hide(&mut self, host: &mut impl Host, restore: bool) {
        if host.release() {
            self.order_out(host, restore);
        }
    }

    /// Hides the panel now, and a viewer opened from it first. `restore`: hand focus back to the show-time app. Only
    /// Nōtrino-initiated hides do; a click-away leaves focus with the app the user clicked. Never while another window
    /// of ours shows (Settings, the browse window, About): it keeps the focus, and closing the last of them hands focus
    /// back.
    fn order_out(&mut self, host: &mut impl Host, restore: bool) {
        self.visible = false;
        self.hide_after_save = false;
        self.picker_open = false;
        self.giving_front_back = false;
        if self.viewer_open == Some(Opener::Panel) {
            self.close_viewer(host);
        }
        host.hide();
        host.set_dock(self.dock());
        if restore && !self.other_window() {
            host.restore_front();
        }
    }
}

/// The test host (`FakeHost`), for this crate's tests and the GPUI crate's (through `test-support`).
#[cfg(any(test, feature = "test-support"))]
pub mod fakes {
    use super::Host;
    use crate::window::DockPolicy;

    /// A host that records what the Shell asks of it (`calls`) and answers as its fields say.
    pub struct FakeHost {
        pub calls: Vec<&'static str>,
        pub key: bool,
        /// Where the panel is: `show` puts it at the placed spot (0), the user drags it elsewhere.
        pub pos: i32,
        /// The app is active (`app_active`).
        pub active: bool,
        /// `show_settings`, `show_browse`, `show_about` and `show_viewer` fail (the window can't be shown).
        pub show_fails: bool,
        /// What `release` says: the panel's text is kept somewhere.
        pub release_ok: bool,
        /// What `release_browse` says: the browse window's edit is saved.
        pub release_browse_ok: bool,
        /// How many times `returned` ran (not in `calls`: it comes with every focus return).
        pub returned: usize,
    }

    impl Default for FakeHost {
        fn default() -> Self {
            FakeHost {
                calls: Vec::new(),
                key: false,
                pos: 0,
                active: false,
                show_fails: false,
                release_ok: true,
                release_browse_ok: true,
                returned: 0,
            }
        }
    }

    impl Host for FakeHost {
        fn release(&mut self) -> bool {
            self.calls.push("release");
            self.release_ok
        }
        fn show(&mut self) {
            self.calls.push("show");
            self.key = true;
            self.pos = 0;
        }
        fn raise(&mut self) {
            self.calls.push("raise");
            self.key = true;
        }
        fn returned(&mut self) {
            self.returned += 1;
        }
        fn hide(&mut self) {
            self.calls.push("hide");
            self.key = false;
        }
        fn is_key(&self) -> bool {
            self.key
        }
        fn set_dock(&mut self, p: DockPolicy) {
            self.calls.push(match p {
                DockPolicy::Regular => "dock:Regular",
                DockPolicy::Accessory => "dock:Accessory",
            });
        }
        fn record_front(&mut self) {
            self.calls.push("record_front");
        }
        fn restore_front(&mut self) -> bool {
            self.calls.push("restore_front");
            true
        }
        fn show_settings(&mut self) -> bool {
            self.calls.push("show_settings");
            !self.show_fails
        }
        fn hide_settings(&mut self) {
            self.calls.push("hide_settings");
        }
        fn show_about(&mut self) -> bool {
            self.calls.push("show_about");
            !self.show_fails
        }
        fn hide_about(&mut self) {
            self.calls.push("hide_about");
        }
        fn show_browse(&mut self) -> bool {
            self.calls.push("show_browse");
            !self.show_fails
        }
        fn release_browse(&mut self) -> bool {
            self.calls.push("release_browse");
            self.release_browse_ok
        }
        fn hide_browse(&mut self) {
            self.calls.push("hide_browse");
        }
        fn app_active(&self) -> bool {
            self.active
        }
        fn request_shot(&mut self) {
            self.calls.push("request_shot");
        }
        fn show_viewer(&mut self) -> bool {
            self.calls.push("show_viewer");
            !self.show_fails
        }
        fn hide_viewer(&mut self) {
            self.calls.push("hide_viewer");
        }
        fn focus_browse(&mut self) {
            self.calls.push("focus_browse");
        }
        fn check_for_updates(&mut self) {
            self.calls.push("check_for_updates");
        }
        fn restart_to_update(&mut self) {
            self.calls.push("restart_to_update");
        }
        fn move_to_applications(&mut self) {
            self.calls.push("move_to_applications");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fakes::FakeHost;
    use super::*;

    fn count(h: &FakeHost, c: &str) -> usize {
        h.calls.iter().filter(|x| **x == c).count()
    }

    fn shown(b: WindowBehavior) -> (Shell, FakeHost) {
        let (mut s, mut h) = (Shell::new(b), FakeHost::default());
        s.handle(Input::Hotkey, &mut h);
        h.calls.clear();
        (s, h)
    }

    /// The panel shown and a picture opened from it: the viewer has the keyboard.
    fn viewing(b: WindowBehavior) -> (Shell, FakeHost) {
        let (mut s, mut h) = shown(b);
        s.handle(Input::OpenViewer { from: Opener::Panel }, &mut h);
        h.key = false;
        h.calls.clear();
        (s, h)
    }

    #[test]
    fn show_records_front_then_shows_and_docks() {
        let (mut s, mut h) = (Shell::new(WindowBehavior::Normal), FakeHost::default());
        s.handle(Input::Hotkey, &mut h);
        assert_eq!(h.calls, ["record_front", "show", "dock:Regular"]);
        assert!(s.visible);
        assert_eq!(s.show_gen(), 1);
    }

    #[test]
    fn tray_new_note_shows_then_raises() {
        let (mut s, mut h) = (Shell::new(WindowBehavior::Normal), FakeHost::default());
        s.handle(Input::TrayNewNote, &mut h);
        s.handle(Input::TrayNewNote, &mut h);
        assert_eq!(h.calls, ["record_front", "show", "dock:Regular", "raise"]);
        assert_eq!(s.show_gen(), 1);
    }

    #[test]
    fn every_hide_path_restores_focus_once() {
        for i in [Input::Esc, Input::Close, Input::Saved { keep_open: false }, Input::Hotkey, Input::Quit] {
            // (Quit while the panel is key; see quit_while_not_key_does_not_restore_focus.)
            let (mut s, mut h) = shown(WindowBehavior::Normal);
            s.handle(i, &mut h);
            assert_eq!(h.calls, ["release", "hide", "dock:Accessory", "restore_front"], "{i:?}");
            assert!(!s.visible);
            s.handle(i, &mut h); // already hidden (Hotkey would show; the rest are no-ops)
            if i != Input::Hotkey {
                assert_eq!(count(&h, "restore_front"), 1, "{i:?} again");
            }
        }
    }

    #[test]
    fn hotkey_on_covered_panel_raises_not_hides() {
        let (mut s, mut h) = shown(WindowBehavior::Normal);
        h.key = false;
        s.handle(Input::Hotkey, &mut h);
        assert_eq!(h.calls, ["raise"]);
        assert!(s.visible);
        assert_eq!(s.show_gen(), 1);
    }

    #[test]
    fn raise_does_not_move_a_dragged_panel() {
        for first in [Input::Hotkey, Input::TrayNewNote] {
            let (mut s, mut h) = shown(WindowBehavior::Normal);
            h.pos = 250; // the user dragged the panel
            h.key = false; // and another window now covers it
            s.handle(first, &mut h);
            assert_eq!(h.calls, ["raise"], "{first:?}: no show (it would re-apply the frame)");
            assert_eq!(h.pos, 250, "{first:?}: still where it was dragged");
            assert!(h.key);
        }
    }

    #[test]
    fn resign_hides_only_in_click_away_mode() {
        for (b, hides) in [(WindowBehavior::Normal, false), (WindowBehavior::AlwaysOnTop, false), (WindowBehavior::HideOnClickAway, true)] {
            let (mut s, mut h) = shown(b);
            s.handle(Input::ResignActive, &mut h);
            assert_eq!(s.visible, !hides, "{b:?}");
            assert_eq!(count(&h, "restore_front"), 0, "{b:?}: click-away never restores");
        }
    }

    #[test]
    fn click_away_hide_does_not_restore_focus() {
        let (mut s, mut h) = shown(WindowBehavior::HideOnClickAway);
        s.handle(Input::ResignActive, &mut h);
        assert_eq!(h.calls, ["release", "hide", "dock:Accessory"]);
        // ... including a click-away deferred behind a save
        let (mut s, mut h) = shown(WindowBehavior::HideOnClickAway);
        s.begin_save();
        s.handle(Input::ResignActive, &mut h);
        s.end_save(&mut h);
        assert_eq!(h.calls, ["release", "hide", "dock:Accessory"]);
    }

    #[test]
    fn quit_while_not_key_does_not_restore_focus() {
        let (mut s, mut h) = shown(WindowBehavior::Normal);
        h.key = false;
        s.handle(Input::Quit, &mut h);
        assert_eq!(h.calls, ["release", "hide", "dock:Accessory"]);
    }

    #[test]
    fn set_behavior_changes_resign_rule() {
        let (mut s, mut h) = shown(WindowBehavior::Normal);
        s.set_behavior(WindowBehavior::HideOnClickAway);
        s.handle(Input::ResignActive, &mut h);
        assert!(!s.visible);
    }

    #[test]
    fn click_away_during_save_hides_once() {
        let (mut s, mut h) = shown(WindowBehavior::HideOnClickAway);
        s.begin_save();
        s.handle(Input::ResignActive, &mut h);
        assert!(s.visible && h.calls.is_empty(), "deferred while saving");
        s.end_save(&mut h);
        assert_eq!((count(&h, "hide"), count(&h, "restore_front")), (1, 0));
        s.handle(Input::Saved { keep_open: false }, &mut h); // the save's own dismissal: already hidden
        s.end_save(&mut h);
        assert_eq!((count(&h, "hide"), count(&h, "restore_front")), (1, 0));
    }

    #[test]
    fn becoming_key_while_shown_tells_the_host_the_user_came_back() {
        let (mut s, mut h) = (Shell::new(WindowBehavior::Normal), FakeHost::default());
        s.handle(Input::BecameKey, &mut h);
        assert_eq!(h.returned, 0, "hidden: nothing to come back to");
        let (mut s, mut h) = shown(WindowBehavior::Normal);
        s.handle(Input::BecameKey, &mut h);
        assert_eq!(h.returned, 1);
        assert!(h.calls.is_empty(), "nothing else");
    }

    #[test]
    fn became_key_cancels_deferred_click_away() {
        let (mut s, mut h) = shown(WindowBehavior::HideOnClickAway);
        s.begin_save();
        s.handle(Input::ResignActive, &mut h);
        s.handle(Input::BecameKey, &mut h);
        s.end_save(&mut h);
        assert!(s.visible && h.calls.is_empty());
    }

    #[test]
    fn settings_from_the_tray_docks_and_closing_hands_focus_back() {
        let (mut s, mut h) = (Shell::new(WindowBehavior::Normal), FakeHost::default());
        s.handle(Input::OpenSettings, &mut h);
        assert_eq!(h.calls, ["record_front", "show_settings", "dock:Regular"]);
        assert!(s.settings_open);
        h.calls.clear();
        s.handle(Input::SettingsClosed, &mut h);
        assert_eq!(h.calls, ["hide_settings", "dock:Accessory", "restore_front"]);
        assert!(!s.settings_open);
        h.calls.clear();
        s.handle(Input::SettingsClosed, &mut h);
        assert!(h.calls.is_empty(), "closing twice is a no-op");
    }

    #[test]
    fn hiding_the_panel_beside_settings_keeps_the_dock_and_the_focus() {
        let (mut s, mut h) = shown(WindowBehavior::Normal);
        s.handle(Input::OpenSettings, &mut h);
        assert_eq!(count(&h, "record_front"), 0, "the panel's recorded app stands");
        h.calls.clear();
        s.handle(Input::Esc, &mut h);
        assert_eq!(h.calls, ["release", "hide", "dock:Regular"]);
        h.calls.clear();
        s.handle(Input::SettingsClosed, &mut h);
        assert_eq!(h.calls, ["hide_settings", "dock:Accessory", "restore_front"]);
    }

    #[test]
    fn closing_settings_beside_the_panel_leaves_the_panel_alone() {
        let (mut s, mut h) = shown(WindowBehavior::Normal);
        s.handle(Input::OpenSettings, &mut h);
        h.calls.clear();
        s.handle(Input::SettingsClosed, &mut h);
        assert_eq!(h.calls, ["hide_settings", "dock:Regular"]);
        assert!(s.visible);
    }

    #[test]
    fn a_click_into_settings_does_not_count_as_a_click_away() {
        let (mut s, mut h) = shown(WindowBehavior::HideOnClickAway);
        s.handle(Input::OpenSettings, &mut h);
        h.active = true;
        s.handle(Input::ResignActive, &mut h);
        assert!(s.visible);
        h.active = false;
        s.handle(Input::ResignActive, &mut h);
        assert!(!s.visible, "another app took over");
        assert_eq!(count(&h, "restore_front"), 0);
    }

    #[test]
    fn quit_hides_settings_too() {
        let (mut s, mut h) = (Shell::new(WindowBehavior::Normal), FakeHost::default());
        s.handle(Input::OpenSettings, &mut h);
        s.handle(Input::Quit, &mut h);
        assert_eq!(count(&h, "hide_settings"), 1);
    }

    /// Rule 6, and rule 1's raise: with Settings open Nōtrino is frontmost, so recording again would lose the app
    /// Settings opened over.
    #[test]
    fn a_show_beside_settings_keeps_the_recorded_app() {
        let (mut s, mut h) = (Shell::new(WindowBehavior::Normal), FakeHost::default());
        s.handle(Input::OpenSettings, &mut h);
        h.calls.clear();
        s.handle(Input::OpenSettings, &mut h);
        assert_eq!(h.calls, ["show_settings", "dock:Regular"], "a raise of open Settings");
        h.calls.clear();
        s.handle(Input::Hotkey, &mut h);
        assert_eq!(h.calls, ["show", "dock:Regular"], "a panel show");
        h.calls.clear();
        s.handle(Input::Hotkey, &mut h);
        assert_eq!(h.calls, ["release", "hide", "dock:Regular"], "a panel hide hands nothing back while Settings shows");
    }

    #[test]
    fn settings_that_fail_to_show_leave_nothing_open() {
        let (mut s, mut h) = (Shell::new(WindowBehavior::Normal), FakeHost { show_fails: true, ..Default::default() });
        s.handle(Input::OpenSettings, &mut h);
        assert!(!s.settings_open);
        assert_eq!(h.calls, ["record_front", "show_settings"], "no Dock icon for a window that isn't there");
        h.calls.clear();
        s.handle(Input::SettingsClosed, &mut h);
        assert!(h.calls.is_empty(), "nothing to close");
        // Beside the panel: the panel's Dock icon and its hand-back are untouched.
        let (mut s, mut h) = shown(WindowBehavior::Normal);
        h.show_fails = true;
        s.handle(Input::OpenSettings, &mut h);
        assert!(!s.settings_open);
        h.calls.clear();
        s.handle(Input::Esc, &mut h);
        assert_eq!(h.calls, ["release", "hide", "dock:Accessory", "restore_front"]);
    }

    #[test]
    fn the_screenshot_hotkey_shows_or_raises_and_asks_for_a_shot() {
        let (mut s, mut h) = (Shell::new(WindowBehavior::Normal), FakeHost::default());
        s.handle(Input::ShotHotkey, &mut h);
        assert_eq!(h.calls, ["record_front", "show", "dock:Regular", "request_shot"]);
        h.calls.clear();
        s.handle(Input::ShotHotkey, &mut h);
        assert_eq!(h.calls, ["raise", "request_shot"], "never a hide");
        assert!(s.visible);
    }

    /// A hide the user asked for waits for the panel's text to be kept somewhere: refused, the panel stays up (its line
    /// says why), and nothing else runs. The next one that is kept hides as usual.
    #[test]
    fn a_hide_that_cant_keep_the_text_leaves_the_panel_up() {
        use WindowBehavior::{HideOnClickAway, Normal};
        for (b, i) in [(Normal, Input::Esc), (Normal, Input::Close), (Normal, Input::Hotkey), (HideOnClickAway, Input::ResignActive)] {
            let (mut s, mut h) = shown(b);
            h.release_ok = false;
            s.handle(i, &mut h);
            assert!(s.visible, "{i:?}");
            assert_eq!(h.calls, ["release"], "{i:?}");
            h.release_ok = true;
            s.handle(i, &mut h);
            assert!(!s.visible, "{i:?}: kept now, so it hides");
        }
        // A click-away deferred behind a save asks once the save ends.
        let (mut s, mut h) = shown(HideOnClickAway);
        h.release_ok = false;
        s.begin_save();
        s.handle(Input::ResignActive, &mut h);
        s.end_save(&mut h);
        assert!(s.visible);
        assert_eq!(h.calls, ["release"]);
    }

    /// A save that closes the panel, and Quit, hide whatever `release` says (Quit is never refused).
    #[test]
    fn quit_and_saved_hide_even_when_the_text_isnt_kept() {
        for i in [Input::Quit, Input::Saved { keep_open: false }] {
            let (mut s, mut h) = shown(WindowBehavior::Normal);
            h.release_ok = false;
            s.handle(i, &mut h);
            assert!(!s.visible, "{i:?}");
            assert_eq!(h.calls, ["release", "hide", "dock:Accessory", "restore_front"], "{i:?}");
        }
    }

    #[test]
    fn saved_keep_open_stays_visible() {
        let (mut s, mut h) = shown(WindowBehavior::Normal);
        s.handle(Input::Saved { keep_open: true }, &mut h);
        assert!(s.visible && h.calls.is_empty());
    }

    /// ⌘⇧B, the footer button, the ⋯ row, the tray row and a page link: the browse window shows (over another app, which
    /// is remembered), then is raised; beside the panel it leaves the panel as it is. One that fails to show leaves
    /// nothing open.
    #[test]
    fn open_browse_shows_it_then_raises_it_and_leaves_the_panel_alone() {
        let (mut s, mut h) = (Shell::new(WindowBehavior::Normal), FakeHost::default());
        s.handle(Input::OpenBrowse, &mut h);
        assert_eq!(h.calls, ["record_front", "show_browse", "dock:Regular"]);
        assert!(s.browse_open);
        h.calls.clear();
        s.handle(Input::OpenBrowse, &mut h);
        assert_eq!(h.calls, ["show_browse", "dock:Regular"], "a raise");
        let (mut s, mut h) = shown(WindowBehavior::HideOnClickAway);
        s.handle(Input::OpenBrowse, &mut h);
        assert_eq!(h.calls, ["show_browse", "dock:Regular"], "the panel's recorded app stands");
        assert!(s.visible, "the panel stays");
        h.active = true;
        s.handle(Input::ResignActive, &mut h);
        assert!(s.visible, "a click into the browse window is no click-away");
        let (mut s, mut h) = (Shell::new(WindowBehavior::Normal), FakeHost { show_fails: true, ..Default::default() });
        s.handle(Input::OpenBrowse, &mut h);
        assert!(!s.browse_open);
        assert_eq!(h.calls, ["record_front", "show_browse"], "no Dock icon for a window that isn't there");
    }

    /// Closing the browse window hands focus back only when it was the last window; beside the panel or Settings the
    /// Dock icon stays. While it shows, the panel neither records the app in front (Nōtrino) nor hands focus back.
    #[test]
    fn closing_browse_drops_the_dock_icon_only_when_nothing_else_is_shown() {
        let (mut s, mut h) = (Shell::new(WindowBehavior::Normal), FakeHost::default());
        s.handle(Input::OpenBrowse, &mut h);
        h.calls.clear();
        s.handle(Input::BrowseClosed, &mut h);
        assert_eq!(h.calls, ["release_browse", "hide_browse", "dock:Accessory", "restore_front"]);
        assert!(!s.browse_open);
        h.calls.clear();
        s.handle(Input::BrowseClosed, &mut h);
        assert!(h.calls.is_empty(), "closing twice is a no-op");
        // Beside Settings.
        s.handle(Input::OpenSettings, &mut h);
        s.handle(Input::OpenBrowse, &mut h);
        assert_eq!(count(&h, "record_front"), 1, "Settings' recorded app stands");
        h.calls.clear();
        s.handle(Input::BrowseClosed, &mut h);
        assert_eq!(h.calls, ["release_browse", "hide_browse", "dock:Regular"]);
        h.calls.clear();
        s.handle(Input::SettingsClosed, &mut h);
        assert_eq!(h.calls, ["hide_settings", "dock:Accessory", "restore_front"]);
        // Beside the panel, both ways round.
        let (mut s, mut h) = (Shell::new(WindowBehavior::Normal), FakeHost::default());
        s.handle(Input::OpenBrowse, &mut h);
        h.calls.clear();
        s.handle(Input::TrayNewNote, &mut h);
        assert_eq!(h.calls, ["show", "dock:Regular"], "⌘N in the browse window: the panel shows, nothing recorded");
        h.calls.clear();
        s.handle(Input::Esc, &mut h);
        assert_eq!(h.calls, ["release", "hide", "dock:Regular"], "the browse window keeps the focus");
        s.handle(Input::TrayNewNote, &mut h);
        h.calls.clear();
        s.handle(Input::BrowseClosed, &mut h);
        assert_eq!(h.calls, ["release_browse", "hide_browse", "dock:Regular"]);
        assert!(s.visible, "the panel stays");
    }

    /// The browse window's close (⌘W, its close button) waits for `release_browse` to save the edit on show: refused,
    /// the window stays up and nothing else runs; once it lets go, it hides as usual. Quit asks it too, then hides it
    /// whatever it said (never refused: the window's hide keeps the edit as a draft).
    #[test]
    fn browse_stays_open_when_it_cannot_let_go_and_quit_goes_anyway() {
        let (mut s, mut h) = (Shell::new(WindowBehavior::Normal), FakeHost::default());
        s.handle(Input::OpenBrowse, &mut h);
        h.release_browse_ok = false;
        h.calls.clear();
        s.handle(Input::BrowseClosed, &mut h);
        assert!(s.browse_open);
        assert_eq!(h.calls, ["release_browse"]);
        h.release_browse_ok = true;
        h.calls.clear();
        s.handle(Input::BrowseClosed, &mut h);
        assert!(!s.browse_open);
        assert_eq!(h.calls, ["release_browse", "hide_browse", "dock:Accessory", "restore_front"]);
        s.handle(Input::OpenBrowse, &mut h);
        h.release_browse_ok = false;
        h.calls.clear();
        s.handle(Input::Quit, &mut h);
        assert!(!s.browse_open);
        assert_eq!(h.calls, ["release_browse", "hide_browse"]);
    }

    #[test]
    fn quit_with_browse_open_hides_it_first() {
        let (mut s, mut h) = shown(WindowBehavior::Normal);
        s.handle(Input::OpenBrowse, &mut h);
        h.calls.clear();
        s.handle(Input::Quit, &mut h);
        assert_eq!(count(&h, "hide_browse"), 1, "its frame is kept before the app goes");
        assert!(!s.browse_open && !s.visible);
        let (mut s, mut h) = (Shell::new(WindowBehavior::Normal), FakeHost::default());
        s.handle(Input::Quit, &mut h);
        assert_eq!(count(&h, "hide_browse"), 0, "nothing to hide");
    }

    /// The tray's About Nōtrino opens the About window over another app (which is remembered), with a Dock icon;
    /// closing it hands focus back, and closing it again does nothing.
    #[test]
    fn about_from_the_tray_opens_its_window_and_closing_hands_focus_back() {
        let (mut s, mut h) = (Shell::new(WindowBehavior::Normal), FakeHost::default());
        s.handle(Input::OpenAbout, &mut h);
        assert_eq!(h.calls, ["record_front", "show_about", "dock:Regular"]);
        assert!(s.about_open);
        h.calls.clear();
        s.handle(Input::AboutClosed, &mut h);
        assert_eq!(h.calls, ["hide_about", "dock:Accessory", "restore_front"]);
        assert!(!s.about_open);
        h.calls.clear();
        s.handle(Input::AboutClosed, &mut h);
        assert!(h.calls.is_empty(), "closing twice is a no-op");
    }

    /// Beside Settings, About opens without touching it (Settings' recorded app stands), and each closes on its own:
    /// the Dock icon stays, and focus goes back once the last of them closes.
    #[test]
    fn about_beside_settings_leaves_each_alone() {
        let (mut s, mut h) = (Shell::new(WindowBehavior::Normal), FakeHost::default());
        s.handle(Input::OpenSettings, &mut h);
        h.calls.clear();
        s.handle(Input::OpenAbout, &mut h);
        assert_eq!(h.calls, ["show_about", "dock:Regular"]);
        h.calls.clear();
        s.handle(Input::SettingsClosed, &mut h);
        assert_eq!(h.calls, ["hide_settings", "dock:Regular"]);
        h.calls.clear();
        s.handle(Input::AboutClosed, &mut h);
        assert_eq!(h.calls, ["hide_about", "dock:Accessory", "restore_front"]);
    }

    /// While About shows, Nōtrino is frontmost: Settings, the browse window and the panel open beside it without
    /// recording an app, a click into it is no click-away, and focus goes back only when the last window closes.
    #[test]
    fn windows_beside_about_leave_the_hand_back_to_the_last() {
        let (mut s, mut h) = (Shell::new(WindowBehavior::Normal), FakeHost::default());
        s.handle(Input::OpenAbout, &mut h);
        h.calls.clear();
        s.handle(Input::OpenSettings, &mut h);
        s.handle(Input::OpenBrowse, &mut h);
        s.handle(Input::Hotkey, &mut h);
        assert_eq!(count(&h, "record_front"), 0, "About's recorded app stands");
        h.calls.clear();
        s.handle(Input::Esc, &mut h);
        s.handle(Input::SettingsClosed, &mut h);
        s.handle(Input::BrowseClosed, &mut h);
        assert_eq!(count(&h, "restore_front"), 0, "About still shows");
        assert_eq!(count(&h, "dock:Accessory"), 0);
        h.calls.clear();
        s.handle(Input::AboutClosed, &mut h);
        assert_eq!(h.calls, ["hide_about", "dock:Accessory", "restore_front"]);
        let (mut s, mut h) = shown(WindowBehavior::HideOnClickAway);
        s.handle(Input::OpenAbout, &mut h);
        h.active = true;
        s.handle(Input::ResignActive, &mut h);
        assert!(s.visible, "a click into the About window is no click-away");
    }

    #[test]
    fn about_open_twice_raises() {
        let (mut s, mut h) = (Shell::new(WindowBehavior::Normal), FakeHost::default());
        s.handle(Input::OpenAbout, &mut h);
        h.calls.clear();
        s.handle(Input::OpenAbout, &mut h);
        assert_eq!(h.calls, ["show_about", "dock:Regular"]);
    }

    #[test]
    fn a_failed_about_changes_nothing() {
        let (mut s, mut h) = (Shell::new(WindowBehavior::Normal), FakeHost { show_fails: true, ..Default::default() });
        s.handle(Input::OpenAbout, &mut h);
        assert_eq!(h.calls, ["record_front", "show_about"], "no Dock icon for a window that isn't there");
        assert!(!s.about_open);
        h.calls.clear();
        s.handle(Input::AboutClosed, &mut h);
        assert!(h.calls.is_empty(), "nothing to close");
    }

    /// The tray's Check for Updates… opens the About window as About Nōtrino does (or raises it), then checks; a window
    /// that can't show still checks.
    #[test]
    fn check_for_updates_opens_about_and_checks() {
        let (mut s, mut h) = (Shell::new(WindowBehavior::Normal), FakeHost::default());
        s.handle(Input::CheckForUpdates, &mut h);
        assert_eq!(h.calls, ["record_front", "show_about", "dock:Regular", "check_for_updates"]);
        assert!(s.about_open);
        h.calls.clear();
        s.handle(Input::CheckForUpdates, &mut h);
        assert_eq!(h.calls, ["show_about", "dock:Regular", "check_for_updates"], "a raise");
        let (mut s, mut h) = (Shell::new(WindowBehavior::Normal), FakeHost { show_fails: true, ..Default::default() });
        s.handle(Input::CheckForUpdates, &mut h);
        assert_eq!(h.calls, ["record_front", "show_about", "check_for_updates"]);
        assert!(!s.about_open);
    }

    /// The tray's Restart to Update goes to the host (`UpdateCtl::restart`), which quits through Quit once the update is
    /// handed off; the windows are Quit's to close, so nothing else happens here.
    #[test]
    fn restart_to_update_goes_to_the_host() {
        let (mut s, mut h) = shown(WindowBehavior::Normal);
        s.handle(Input::RestartToUpdate, &mut h);
        assert_eq!(h.calls, ["restart_to_update"]);
        assert!(s.visible, "Quit hides the panel, after the hand-off");
    }

    /// The tray's Move to Applications… goes to the host (`UpdateCtl::move_to_applications`), which quits through Quit
    /// once the moved copy started; the windows are Quit's to close.
    #[test]
    fn move_to_applications_goes_to_the_host() {
        let (mut s, mut h) = shown(WindowBehavior::Normal);
        s.handle(Input::MoveToApplications, &mut h);
        assert_eq!(h.calls, ["move_to_applications"]);
        assert!(s.visible, "Quit hides the panel, after the move");
    }

    #[test]
    fn quit_hides_about_too() {
        let (mut s, mut h) = (Shell::new(WindowBehavior::Normal), FakeHost::default());
        s.handle(Input::OpenAbout, &mut h);
        s.handle(Input::Quit, &mut h);
        assert_eq!(count(&h, "hide_about"), 1);
        assert!(!s.about_open);
    }

    #[test]
    fn the_dock_policy_counts_about() {
        assert_eq!(dock_policy(false, false, false, true), DockPolicy::Regular);
        assert_eq!(dock_policy(false, false, false, false), DockPolicy::Accessory);
    }

    /// A picture opened from the panel: the viewer shows, and the panel's losing the keyboard to it is no click away.
    #[test]
    fn opening_the_viewer_leaves_the_panel_shown() {
        let (mut s, mut h) = shown(WindowBehavior::HideOnClickAway);
        s.handle(Input::OpenViewer { from: Opener::Panel }, &mut h);
        assert_eq!(h.calls, ["show_viewer"]);
        assert_eq!(s.viewer_open, Some(Opener::Panel));
        h.key = false;
        s.handle(Input::ResignActive, &mut h);
        assert_eq!(h.calls, ["show_viewer"], "nothing more");
        assert!(s.visible);
    }

    /// The panel's picture dialog takes the keyboard from it: no click away, in Hide on click away. Once it closes, the
    /// panel losing the keyboard is one again; a hide ends it, and a hidden panel opens none.
    #[test]
    fn opening_the_picker_leaves_the_panel_shown() {
        let (mut s, mut h) = shown(WindowBehavior::HideOnClickAway);
        s.handle(Input::PickerOpened, &mut h);
        assert!(s.picker_open);
        h.key = false;
        s.handle(Input::ResignActive, &mut h);
        assert!(h.calls.is_empty() && s.visible, "the panel stays: {:?}", h.calls);
        s.handle(Input::PickerClosed, &mut h);
        assert!(!s.picker_open);
        s.handle(Input::ResignActive, &mut h);
        assert_eq!(h.calls, ["release", "hide", "dock:Accessory"], "a click away again");
        // A hide while it is up ends it.
        let (mut s, mut h) = shown(WindowBehavior::HideOnClickAway);
        s.handle(Input::PickerOpened, &mut h);
        s.handle(Input::Esc, &mut h);
        assert!(!s.visible && !s.picker_open);
        s.handle(Input::PickerOpened, &mut h);
        assert!(!s.picker_open, "a hidden panel has no dialog");
    }

    /// After a drop while it has the keyboard, the panel gives the app the files came from back, which makes this app
    /// resign: no click away, in Hide on click away. Once that is done, the panel losing the keyboard is one again; a
    /// hide ends it, and a hidden panel gives nothing back.
    #[test]
    fn giving_the_front_app_back_after_a_drop_is_no_click_away() {
        let (mut s, mut h) = shown(WindowBehavior::HideOnClickAway);
        s.handle(Input::GivingFrontBack, &mut h);
        assert!(s.giving_front_back);
        h.key = false;
        s.handle(Input::ResignActive, &mut h);
        assert!(h.calls.is_empty() && s.visible, "the panel stays: {:?}", h.calls);
        s.handle(Input::FrontGivenBack, &mut h);
        assert!(!s.giving_front_back);
        s.handle(Input::ResignActive, &mut h);
        assert_eq!(h.calls, ["release", "hide", "dock:Accessory"], "a click away again");
        // A hide while it is up ends it.
        let (mut s, mut h) = shown(WindowBehavior::HideOnClickAway);
        s.handle(Input::GivingFrontBack, &mut h);
        s.handle(Input::Esc, &mut h);
        assert!(!s.visible && !s.giving_front_back);
        s.handle(Input::GivingFrontBack, &mut h);
        assert!(!s.giving_front_back, "a hidden panel gives nothing back");
    }

    /// The keyboard left the app from the viewer: it closes, and in Hide on click away the panel hides too, handing
    /// nothing back. In Normal the panel stays.
    #[test]
    fn a_click_in_another_app_closes_the_viewer_and_the_panel() {
        let (mut s, mut h) = viewing(WindowBehavior::HideOnClickAway);
        s.handle(Input::ViewerResigned { to: KeyWent::OtherApp }, &mut h);
        assert_eq!(h.calls, ["hide_viewer", "release", "hide", "dock:Accessory"]);
        assert!(!s.visible);
        assert_eq!(s.viewer_open, None);
        let (mut s, mut h) = viewing(WindowBehavior::Normal);
        s.handle(Input::ViewerResigned { to: KeyWent::OtherApp }, &mut h);
        assert_eq!(h.calls, ["hide_viewer"]);
        assert!(s.visible, "the panel stays");
        assert_eq!(s.viewer_open, None);
    }

    #[test]
    fn esc_in_the_viewer_gives_the_keyboard_back_to_the_panel() {
        let (mut s, mut h) = viewing(WindowBehavior::HideOnClickAway);
        s.handle(Input::ViewerClosed, &mut h);
        assert_eq!(h.calls, ["hide_viewer", "raise"]);
        assert!(s.visible);
        assert_eq!(s.viewer_open, None);
        h.calls.clear();
        s.handle(Input::ViewerClosed, &mut h);
        assert!(h.calls.is_empty(), "closing twice is a no-op");
    }

    #[test]
    fn a_click_in_one_of_our_windows_closes_only_the_viewer() {
        let (mut s, mut h) = viewing(WindowBehavior::HideOnClickAway);
        s.handle(Input::ViewerResigned { to: KeyWent::Ours }, &mut h);
        assert_eq!(h.calls, ["hide_viewer"], "the panel stays, and nothing is raised");
        assert!(s.visible);
        assert_eq!(s.viewer_open, None);
    }

    /// One loss of the keyboard can be reported twice (the viewer resigning key, the app resigning active): the second
    /// finds the viewer closed.
    #[test]
    fn a_resign_after_the_viewer_closed_does_nothing() {
        let (mut s, mut h) = viewing(WindowBehavior::HideOnClickAway);
        s.handle(Input::ViewerClosed, &mut h);
        h.calls.clear();
        s.handle(Input::ViewerResigned { to: KeyWent::OtherApp }, &mut h);
        assert!(h.calls.is_empty());
        assert!(s.visible);
    }

    #[test]
    fn a_click_away_that_cant_keep_the_text_closes_the_viewer_only() {
        let (mut s, mut h) = viewing(WindowBehavior::HideOnClickAway);
        h.release_ok = false;
        s.handle(Input::ViewerResigned { to: KeyWent::OtherApp }, &mut h);
        assert_eq!(h.calls, ["hide_viewer", "release"]);
        assert!(s.visible);
        assert_eq!(s.viewer_open, None);
    }

    #[test]
    fn a_click_away_during_a_save_waits_for_it() {
        let (mut s, mut h) = viewing(WindowBehavior::HideOnClickAway);
        s.begin_save();
        s.handle(Input::ViewerResigned { to: KeyWent::OtherApp }, &mut h);
        assert_eq!(h.calls, ["hide_viewer"]);
        assert!(s.visible, "deferred while saving");
        h.calls.clear();
        s.end_save(&mut h);
        assert_eq!(h.calls, ["release", "hide", "dock:Accessory"]);
        assert!(!s.visible);
    }

    #[test]
    fn the_viewer_from_browse_gives_the_keyboard_back_to_browse() {
        let (mut s, mut h) = (Shell::new(WindowBehavior::Normal), FakeHost::default());
        s.handle(Input::OpenBrowse, &mut h);
        s.handle(Input::OpenViewer { from: Opener::Browse }, &mut h);
        assert_eq!(s.viewer_open, Some(Opener::Browse));
        h.calls.clear();
        s.handle(Input::ViewerClosed, &mut h);
        assert_eq!(h.calls, ["hide_viewer", "focus_browse"]);
        assert!(s.browse_open);
    }

    /// The viewer hides with the window it was opened from (once that window lets go), and only with it.
    #[test]
    fn the_viewer_follows_the_window_it_came_from() {
        let (mut s, mut h) = viewing(WindowBehavior::Normal);
        s.handle(Input::Esc, &mut h);
        assert_eq!(h.calls, ["release", "hide_viewer", "hide", "dock:Accessory", "restore_front"]);
        assert_eq!(s.viewer_open, None);
        // Opened from Browse alone.
        let (mut s, mut h) = (Shell::new(WindowBehavior::Normal), FakeHost::default());
        s.handle(Input::OpenBrowse, &mut h);
        s.handle(Input::OpenViewer { from: Opener::Browse }, &mut h);
        h.calls.clear();
        s.handle(Input::BrowseClosed, &mut h);
        assert_eq!(h.calls, ["release_browse", "hide_viewer", "hide_browse", "dock:Accessory", "restore_front"]);
        assert_eq!(s.viewer_open, None);
        // A close Browse refuses leaves the viewer open.
        s.handle(Input::OpenBrowse, &mut h);
        s.handle(Input::OpenViewer { from: Opener::Browse }, &mut h);
        h.release_browse_ok = false;
        h.calls.clear();
        s.handle(Input::BrowseClosed, &mut h);
        assert_eq!(h.calls, ["release_browse"]);
        assert_eq!(s.viewer_open, Some(Opener::Browse));
        // The panel's hide leaves a viewer from Browse alone.
        let (mut s, mut h) = shown(WindowBehavior::Normal);
        s.handle(Input::OpenBrowse, &mut h);
        s.handle(Input::OpenViewer { from: Opener::Browse }, &mut h);
        h.calls.clear();
        s.handle(Input::Esc, &mut h);
        assert!(!s.visible);
        assert_eq!(count(&h, "hide_viewer"), 0);
        assert_eq!(s.viewer_open, Some(Opener::Browse));
    }

    #[test]
    fn the_hotkey_with_the_viewer_open_raises_the_panel() {
        let (mut s, mut h) = viewing(WindowBehavior::Normal);
        s.handle(Input::Hotkey, &mut h);
        assert_eq!(h.calls, ["raise"]);
    }

    #[test]
    fn a_viewer_without_its_window_never_opens() {
        let (mut s, mut h) = (Shell::new(WindowBehavior::Normal), FakeHost::default());
        s.handle(Input::OpenViewer { from: Opener::Panel }, &mut h);
        s.handle(Input::OpenViewer { from: Opener::Browse }, &mut h);
        assert!(h.calls.is_empty());
        assert_eq!(s.viewer_open, None);
        // The other window showing isn't enough: it must be the one it was opened from.
        let (mut s, mut h) = shown(WindowBehavior::Normal);
        s.handle(Input::OpenViewer { from: Opener::Browse }, &mut h);
        assert!(h.calls.is_empty());
        assert_eq!(s.viewer_open, None);
        let (mut s, mut h) = (Shell::new(WindowBehavior::Normal), FakeHost::default());
        s.handle(Input::OpenBrowse, &mut h);
        h.calls.clear();
        s.handle(Input::OpenViewer { from: Opener::Panel }, &mut h);
        assert!(h.calls.is_empty());
        assert_eq!(s.viewer_open, None);
        // One that fails to show leaves nothing open.
        let (mut s, mut h) = shown(WindowBehavior::Normal);
        h.show_fails = true;
        s.handle(Input::OpenViewer { from: Opener::Panel }, &mut h);
        assert_eq!(h.calls, ["show_viewer"]);
        assert_eq!(s.viewer_open, None);
    }

    #[test]
    fn opening_again_keeps_the_viewer_open() {
        let (mut s, mut h) = viewing(WindowBehavior::Normal);
        s.handle(Input::OpenViewer { from: Opener::Panel }, &mut h);
        assert_eq!(h.calls, ["show_viewer"]);
        assert_eq!(s.viewer_open, Some(Opener::Panel));
    }

    /// Quit hides the viewer first, whatever window opened it.
    #[test]
    fn quit_hides_the_viewer_too() {
        for from in [Opener::Panel, Opener::Browse] {
            let (mut s, mut h) = shown(WindowBehavior::Normal);
            s.handle(Input::OpenBrowse, &mut h);
            s.handle(Input::OpenViewer { from }, &mut h);
            h.calls.clear();
            s.handle(Input::Quit, &mut h);
            assert_eq!(count(&h, "hide_viewer"), 1, "{from:?}");
            assert_eq!(h.calls.first(), Some(&"hide_viewer"), "{from:?}");
            assert_eq!(s.viewer_open, None, "{from:?}");
        }
    }

    #[test]
    fn the_viewer_adds_no_dock_icon() {
        let (mut s, mut h) = shown(WindowBehavior::Normal);
        s.handle(Input::OpenViewer { from: Opener::Panel }, &mut h);
        s.handle(Input::ViewerClosed, &mut h);
        s.handle(Input::OpenViewer { from: Opener::Panel }, &mut h);
        s.handle(Input::ViewerResigned { to: KeyWent::Ours }, &mut h);
        assert!(!h.calls.iter().any(|c| c.starts_with("dock:")), "{:?}", h.calls);
    }
}
