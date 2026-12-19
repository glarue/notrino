//! `SettingsCtl`: the Settings window's controller. Every edit goes through the store (and from there into the app),
//! the Ledger draws the rows, a change is saved `SAVE_DEBOUNCE_MS` after the last one (a color map's drag, after its
//! release) and at once on close, and the window wears the effective colors of the slot being edited (its preview
//! always does; the window falls back to the palette's own should a gate still fail). A shortcut row records the next
//! chord typed, through a winit filter on the window. The folder row picks a folder, shows it and relaunches through
//! hooks the app sets (each does nothing until then, so tests never reach a dialog, Finder or a relaunch). Reset all asks
//! first, in a sheet over the window; closing the window, Esc or any other edit is always the same as its no. The About
//! section shows what `set_about` was given; its buttons show a place in the file manager, copy the facts and open the
//! project's page through hooks the app sets too. Its updater shows what `set_update` was given: the button runs the
//! update action hook (the app's: `UpdateCtl::act`), the switch is the `check_updates` setting, and Release notes open
//! through the open-URL hook. An attached About window is the Settings window's twin: the same card, facts, colors and
//! handlers.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::time::Duration;

use slint::language::ColorScheme;
use slint::winit_030::winit::event::{ElementState, WindowEvent};
use slint::winit_030::winit::keyboard::{Key, NamedKey, PhysicalKey};
use slint::winit_030::{EventResult, WinitWindowAccessor};
use slint::{ComponentHandle, ModelRc, VecModel};

use super::about::{about_facts, AboutInfo, COPIED};
use super::ledger::LedgerCtl;
use super::rows::{palette_cards, rows_in};
use super::{def, Kind, SettingsStore};
use crate::hotkey::{mods_of, token, Chord, Mods, RecKey};
use crate::theme::palette::{Mode, Roles};
use crate::theme::readable::Effective;
use crate::theme::tokens::{derive, Fixed, Tokens};
use crate::theme::ToSlint;
use crate::window::Chrome;
use crate::{PaletteCard, SettingsWindow};

/// How long after the last change the settings are saved, ms.
pub const SAVE_DEBOUNCE_MS: u64 = 300;

/// Asks for a folder, starting at the first argument, and gives the pick (`None`: canceled) to the second, now or later.
type FolderPicker = Box<dyn Fn(PathBuf, Box<dyn FnOnce(Option<PathBuf>)>)>;

/// Shows a folder (or, for an About place, a file).
type RevealHook = Box<dyn Fn(&Path)>;

/// Takes a text: Copy Info's block, or the project page's URL.
type TextHook = Box<dyn Fn(&str)>;

/// Sends window `$ui`'s About card buttons (`about-show`, `about-copy`, `about-open-link`, `update-action-clicked`,
/// `about-release-notes`) to `show_place`, `copy_info`, `open_link`, `update_action` and `open_release_notes`, and its
/// switch (`update-auto-changed`) to the `check_updates` setting, on the `SettingsCtl` behind `$me` (a `Weak`): the
/// Settings window's, and the About window's.
macro_rules! connect_about_buttons {
    ($ui:expr, $me:expr) => {{
        let w = $me.clone();
        $ui.on_about_show(move |i| with(&w, |sc| sc.show_place(i.max(0) as usize)));
        let w = $me.clone();
        $ui.on_about_copy(move || with(&w, |sc| sc.copy_info()));
        let w = $me.clone();
        $ui.on_about_open_link(move || with(&w, |sc| sc.open_link()));
        let w = $me.clone();
        $ui.on_update_action_clicked(move || with(&w, |sc| sc.update_action()));
        let w = $me.clone();
        $ui.on_update_auto_changed(move |on| with(&w, |sc| sc.change(CHECK_UPDATES, if on { "true" } else { "false" })));
        let w = $me.clone();
        $ui.on_about_release_notes(move || with(&w, |sc| sc.open_release_notes()));
    }};
}

/// The setting the About card's switch is.
const CHECK_UPDATES: &str = "check_updates";

/// A question the window asks over itself (`ConfirmSheet`) before a change one click can't undo.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Sheet {
    /// Every setting back to its default but the notes folder and Launch at login (`SettingsStore::reset_all`).
    ResetAll,
}

/// The words of sheet `s`: its title, its detail, then its confirm and cancel buttons.
pub(crate) fn sheet_copy(s: &Sheet) -> [String; 4] {
    match s {
        Sheet::ResetAll => ["Reset all settings?", "The notes folder and Launch at login stay as they are.", "Reset", "Cancel"].map(String::from),
    }
}

/// Joins a `SettingsStore`, the window's `LedgerCtl` and the window's callbacks (and the About window's, once attached).
pub(crate) struct SettingsCtl {
    me: Weak<SettingsCtl>,
    store: Rc<SettingsStore>,
    ui: slint::Weak<SettingsWindow>,
    ledger: Rc<LedgerCtl>,
    /// The color row whose editor is open: one at a time.
    expanded: RefCell<Option<String>>,
    /// The palette cards: one model for the window's life, refilled when the edit slot changes.
    palettes: Rc<VecModel<PaletteCard>>,
    palettes_for: Cell<Option<Mode>>,
    /// What this window's `Theme` holds (None before the first refresh).
    tokens: Cell<Option<Tokens>>,
    /// What this window's `PreviewTheme` holds (None before the first refresh).
    preview: Cell<Option<Tokens>>,
    /// Saves once the changes pause.
    save_timer: slint::Timer,
    /// Reduce Motion as the panel has it: the index jumps land at once under it.
    reduce: RefCell<Box<dyn Fn() -> bool>>,
    /// The shortcut row taking the next chord typed: one at a time.
    recording: RefCell<Option<String>>,
    /// Runs as a recording starts (true) and ends (false); the app's suspends and resumes the global shortcuts.
    recording_hook: RefCell<Box<dyn Fn(bool)>>,
    /// The modifiers held, from winit (a key press carries none of its own).
    mods: Cell<Mods>,
    /// Runs at every recolor with the frame for the colors worn; the app's dresses the window's title bar and edges.
    chrome_hook: RefCell<Box<dyn Fn(Chrome)>>,
    /// The frame the hook last dressed; it runs again only for a different one.
    dressed: Cell<Option<Chrome>>,
    /// A folder row's Choose…: the app's opens the system's folder dialog on this window.
    folder_picker: RefCell<FolderPicker>,
    /// A folder row's Reveal: the app's shows the folder in the file manager.
    reveal_hook: RefCell<RevealHook>,
    /// Relaunch, once the settings are saved: the app's quits and starts again.
    relaunch_hook: RefCell<Box<dyn Fn()>>,
    /// The sheet over the window, waiting for its answer: one at a time.
    sheet: RefCell<Option<Sheet>>,
    /// What the About section shows (`set_about`).
    about: RefCell<Option<AboutInfo>>,
    /// A place's Show in Finder: the app's shows it in the file manager.
    locate_hook: RefCell<RevealHook>,
    /// Copy Info: the app's puts the text on the clipboard.
    copy_hook: RefCell<TextHook>,
    /// The project's page: the app's opens it in the default browser.
    open_url_hook: RefCell<TextHook>,
    /// Ends Copy Info's "Copied".
    copied_timer: slint::Timer,
    /// The About window, once attached (`attach_about_window`): Settings' twin.
    about_window: RefCell<Option<slint::Weak<crate::AboutWindow>>>,
    /// The About card's updater button: the app's runs what the status offers (`UpdateCtl::act`).
    update_action_hook: RefCell<Box<dyn Fn()>>,
}

impl SettingsCtl {
    pub(crate) fn new(store: Rc<SettingsStore>, ui: &SettingsWindow, ledger: Rc<LedgerCtl>) -> Rc<Self> {
        let palettes = Rc::new(VecModel::default());
        ui.set_palettes(ModelRc::from(palettes.clone()));
        ui.set_version(env!("CARGO_PKG_VERSION").into());
        Rc::new_cyclic(|me| SettingsCtl {
            me: me.clone(),
            store,
            ui: ui.as_weak(),
            ledger,
            expanded: RefCell::new(None),
            palettes,
            palettes_for: Cell::new(None),
            tokens: Cell::new(None),
            preview: Cell::new(None),
            save_timer: slint::Timer::default(),
            reduce: RefCell::new(Box::new(|| false)),
            recording: RefCell::new(None),
            recording_hook: RefCell::new(Box::new(|_| {})),
            mods: Cell::new(Mods::default()),
            chrome_hook: RefCell::new(Box::new(|_| {})),
            dressed: Cell::new(None),
            folder_picker: RefCell::new(Box::new(|_, done| done(None))),
            reveal_hook: RefCell::new(Box::new(|_| {})),
            relaunch_hook: RefCell::new(Box::new(|| {})),
            sheet: RefCell::new(None),
            about: RefCell::new(None),
            locate_hook: RefCell::new(Box::new(|_| {})),
            copy_hook: RefCell::new(Box::new(|_| {})),
            open_url_hook: RefCell::new(Box::new(|_| {})),
            copied_timer: slint::Timer::default(),
            about_window: RefCell::new(None),
            update_action_hook: RefCell::new(Box::new(|| {})),
        })
    }

    /// Takes the window's edits: `setting-changed`, `revert` and `revert-palette` go to the store, then refresh the
    /// window and restart the save timer (a refused value only refreshes, which puts the stored one back in the
    /// control and its reason under it); a color map's `setting-dragged` goes to `drag` (saved only after the release);
    /// `toggle-expand` opens one color editor at a time; `esc` closes it;
    /// `setting-action` goes to `action`. Each ends a recording first. Reset all's `setting-changed` only asks
    /// (`Sheet::ResetAll`), and `sheet-answered` goes to `answer`. The About card's buttons and switch go where
    /// `connect_about_buttons!` says. The window's winit events go to `winit_event` (a no-op off the winit backend, as
    /// in tests).
    pub(crate) fn connect(self: &Rc<Self>) {
        let Some(ui) = self.ui.upgrade() else { return };
        let w = self.me.clone();
        ui.on_setting_changed(move |id, v| {
            with(&w, |sc| match id.as_str() {
                "reset_all" => sc.ask(Sheet::ResetAll),
                _ => sc.edit(&id, |st| st.set(&id, &v).is_ok()),
            })
        });
        let w = self.me.clone();
        ui.on_setting_dragged(move |id, v, done| with(&w, |sc| sc.drag(&id, &v, done)));
        let w = self.me.clone();
        ui.on_revert(move |id| with(&w, |sc| sc.edit(&id, |st| st.revert(&id).is_ok())));
        let w = self.me.clone();
        ui.on_revert_palette(move || {
            with(&w, |sc| {
                sc.edit("appearance.palette", |st| {
                    st.revert_palette();
                    true
                })
            })
        });
        let w = self.me.clone();
        ui.on_toggle_expand(move |id| with(&w, |sc| sc.toggle_expand(&id)));
        let w = self.me.clone();
        ui.on_esc(move || w.upgrade().is_some_and(|sc| sc.esc()));
        let w = self.me.clone();
        ui.on_setting_action(move |id, verb| with(&w, |sc| sc.action(&id, &verb)));
        let w = self.me.clone();
        ui.on_sheet_answered(move |yes| with(&w, |sc| sc.answer(yes)));
        connect_about_buttons!(ui, self.me);
        let w = self.me.clone();
        ui.window().on_winit_window_event(move |_, e| w.upgrade().map_or(EventResult::Propagate, |sc| sc.winit_event(e)));
    }

    /// A row's verb (`setting-action`): `record` on a shortcut row starts recording it; on a folder row, `choose` asks
    /// the folder picker and `reveal` shows the stored folder; `relaunch` saves, then relaunches. Each of these ends a
    /// recording first, and `stop`, or any other verb, only ends one. An open sheet goes first, unanswered.
    pub(crate) fn action(&self, id: &str, verb: &str) {
        if self.drop_sheet() {
            self.refresh();
        }
        let kind = def(id).map(|d| &d.kind);
        match (verb, kind) {
            ("record", Some(Kind::Hotkey { .. })) => self.record(id),
            ("choose", Some(Kind::Folder)) => self.choose(id),
            ("reveal", Some(Kind::Folder)) => {
                self.stop_recording();
                (self.reveal_hook.borrow())(&self.folder(id));
            }
            ("relaunch", _) => self.relaunch(),
            _ => self.stop_recording(),
        }
    }

    /// What a folder row's Choose… opens (the app's: the system's folder dialog as a sheet on this window). It is given
    /// the stored folder to start at, and a callback for the pick (`None`: canceled), now or later.
    pub(crate) fn set_folder_picker(&self, f: impl Fn(PathBuf, Box<dyn FnOnce(Option<PathBuf>)>) + 'static) {
        *self.folder_picker.borrow_mut() = Box::new(f);
    }

    /// What a folder row's Reveal runs with the stored folder (the app's: the file manager).
    pub(crate) fn set_reveal_hook(&self, f: impl Fn(&Path) + 'static) {
        *self.reveal_hook.borrow_mut() = Box::new(f);
    }

    /// What Relaunch runs once the settings are saved (the app's: quit, then start again).
    pub(crate) fn set_relaunch_hook(&self, f: impl Fn() + 'static) {
        *self.relaunch_hook.borrow_mut() = Box::new(f);
    }

    /// The folder row `id`'s stored folder.
    fn folder(&self, id: &str) -> PathBuf {
        self.store.get(id).map(PathBuf::from).unwrap_or_default()
    }

    /// Choose… on folder row `id`: the picker starts at the stored folder; a pick goes to `picked`, and a cancel
    /// changes nothing.
    fn choose(&self, id: &str) {
        self.stop_recording();
        let (w, id2) = (self.me.clone(), id.to_string());
        let done = move |picked: Option<PathBuf>| {
            if let Some(p) = picked {
                with(&w, |sc| sc.picked(&id2, p));
            }
        };
        (self.folder_picker.borrow())(self.folder(id), Box::new(done));
    }

    /// Folder `p`, picked on row `id`, goes to the store like any edit (one the store refuses says why on the row and
    /// goes no further). Nothing is asked: the drafts are this computer's, whichever notes folder is in use.
    fn picked(&self, id: &str, p: PathBuf) {
        self.edit(id, |st| st.set(id, &p.to_string_lossy()).is_ok());
    }

    /// Relaunch: saves now, then runs the relaunch hook. A failed save runs nothing and shows in the footer, so a
    /// relaunch never loses the change it is for.
    fn relaunch(&self) {
        self.stop_recording();
        match self.flush() {
            Ok(()) => (self.relaunch_hook.borrow())(),
            Err(_) => {
                if let Some(ui) = self.ui.upgrade() {
                    self.show_notice(&ui);
                }
            }
        }
    }

    /// Shows `info` in the About section and the About window (`about_facts`, once for both): the build and system
    /// lines, each place (home as `~`, a long path cut in its middle, read in full) and the project's page when it is an
    /// `https://` one. The Ledger lays out again: the card is as tall as what it shows.
    pub(crate) fn set_about(&self, info: AboutInfo) {
        let Some(ui) = self.ui.upgrade() else { return };
        let facts = about_facts(&info);
        if let Some(a) = self.about_window() {
            a.set_about(facts.clone());
        }
        ui.set_about(facts);
        self.about.replace(Some(info));
        self.refresh();
    }

    /// Keeps `w`, the About window, as the Settings window's twin. It shows Settings' facts, version, "Copied" and
    /// updater now, and the facts of every `set_about`, the "Copied" of every Copy Info, the updater of every
    /// `set_update` and the setting of every refresh after. It wears the Settings window's colors (`wear`) now and at
    /// every recolor that changes them; its frame is the chrome hook's to dress. Its buttons and switch run Settings'
    /// own (`connect_about_buttons!`).
    pub(crate) fn attach_about_window(&self, w: &crate::AboutWindow) {
        self.about_window.replace(Some(w.as_weak()));
        if let Some(ui) = self.ui.upgrade() {
            w.set_about(ui.get_about());
            w.set_version(ui.get_version());
            w.set_about_flash(ui.get_about_flash());
            w.set_update_line(ui.get_update_line());
            w.set_update_action(ui.get_update_action());
            w.set_update_auto(ui.get_update_auto());
            w.set_show_release_notes(ui.get_show_release_notes());
        }
        let k = self.tokens.get().unwrap_or_else(|| window_tokens(&self.store.effective(), &self.store.builtin()));
        wear(&w.global(), &w.global(), |d| w.set_brand_dark(d), &k);
        connect_about_buttons!(w, self.me);
    }

    /// The About window, if one is attached and still alive.
    fn about_window(&self) -> Option<crate::AboutWindow> {
        self.about_window.borrow().as_ref().and_then(slint::Weak::upgrade)
    }

    /// What a place's Show in Finder runs with its path (the app's: the file manager).
    pub(crate) fn set_locate_hook(&self, f: impl Fn(&Path) + 'static) {
        *self.locate_hook.borrow_mut() = Box::new(f);
    }

    /// What Copy Info runs with its text (the app's: the clipboard).
    pub(crate) fn set_copy_hook(&self, f: impl Fn(&str) + 'static) {
        *self.copy_hook.borrow_mut() = Box::new(f);
    }

    /// What the project's page link runs with its URL (the app's: the default browser).
    pub(crate) fn set_open_url_hook(&self, f: impl Fn(&str) + 'static) {
        *self.open_url_hook.borrow_mut() = Box::new(f);
    }

    /// Place `i`'s Show in Finder.
    fn show_place(&self, i: usize) {
        let path = self.about.borrow().as_ref().and_then(|a| a.places.get(i)).map(|p| p.path.clone());
        if let Some(p) = path {
            (self.locate_hook.borrow())(&p);
        }
    }

    /// Copy Info (from either window): the facts' text (`AboutInfo::copy_text`) to the copy hook, then "Copied" in both
    /// windows for a success notice's time.
    fn copy_info(&self) {
        let Some(text) = self.about.borrow().as_ref().map(AboutInfo::copy_text) else { return };
        (self.copy_hook.borrow())(&text);
        self.flash(COPIED);
        let lasts = crate::error::Notice::Success(COPIED.into()).lasts().unwrap_or_default();
        let w = self.me.clone();
        self.copied_timer.start(slint::TimerMode::SingleShot, lasts, move || with(&w, |sc| sc.flash("")));
    }

    /// Shows `text` beside Copy Info in both windows' cards (empty: nothing).
    fn flash(&self, text: &str) {
        if let Some(ui) = self.ui.upgrade() {
            ui.set_about_flash(text.into());
        }
        if let Some(a) = self.about_window() {
            a.set_about_flash(text.into());
        }
    }

    /// The project's page: its URL to the open-URL hook (only an `https://` one shows, and only it is given).
    fn open_link(&self) {
        let url = self.about.borrow().as_ref().and_then(|a| a.link().map(str::to_string));
        if let Some(u) = url {
            (self.open_url_hook.borrow())(&u);
        }
    }

    /// Release notes: the running version's GitHub release, to the open-URL hook.
    fn open_release_notes(&self) {
        (self.open_url_hook.borrow())(&crate::update::release_notes_url(env!("CARGO_PKG_VERSION")));
    }

    /// Shows the updater's status `line` (empty: none) and the button that fits it (`action`, its label; empty: none)
    /// in the About section and the About window, with Release notes while `notes` (not in a development build).
    pub(crate) fn set_update(&self, line: &str, action: &str, notes: bool) {
        if let Some(ui) = self.ui.upgrade() {
            ui.set_update_line(line.into());
            ui.set_update_action(action.into());
            ui.set_show_release_notes(notes);
        }
        if let Some(a) = self.about_window() {
            a.set_update_line(line.into());
            a.set_update_action(action.into());
            a.set_show_release_notes(notes);
        }
    }

    /// What the updater's button runs (the app's: `UpdateCtl::act`).
    pub(crate) fn set_update_action_hook(&self, f: impl Fn() + 'static) {
        *self.update_action_hook.borrow_mut() = Box::new(f);
    }

    /// The updater's button (from either window).
    fn update_action(&self) {
        (self.update_action_hook.borrow())();
    }

    /// Where a recording's start and end are announced (the app suspends and resumes the global shortcuts).
    pub(crate) fn set_recording_hook(&self, f: impl Fn(bool) + 'static) {
        *self.recording_hook.borrow_mut() = Box::new(f);
    }

    /// What dresses the window's frame (the title bar and edges, which the window's `Theme` can't reach) at every recolor.
    pub(crate) fn set_chrome_hook(&self, f: impl Fn(Chrome) + 'static) {
        *self.chrome_hook.borrow_mut() = Box::new(f);
        self.dressed.set(None);
    }

    /// Dresses the frame again, whatever it wore last: another window's show makes Slint reset every window's appearance
    /// to the system's, which the unchanged-frame check in `color_window` can't see.
    pub(crate) fn redress(&self) {
        let c = self.current_chrome();
        self.dressed.set(Some(c));
        (self.chrome_hook.borrow())(c);
    }

    /// The frame for the colors the window wears now (what the last recolor gave the hook).
    pub(crate) fn current_chrome(&self) -> Chrome {
        chrome(&window_tokens(&self.store.effective(), &self.store.builtin()))
    }

    /// The shortcut row being recorded, if any.
    pub(crate) fn recording(&self) -> Option<String> {
        self.recording.borrow().clone()
    }

    /// Ends a recording, if one is going, and redraws.
    pub(crate) fn stop_recording(&self) {
        if self.end_recording() {
            self.refresh();
        }
    }

    /// A key pressed in the window, while recording: true (the key was the recorder's). Esc alone cancels; Backspace or
    /// Delete alone cancels and clears a shortcut that may be none; a modifier alone (or a key no shortcut can end in)
    /// waits; any other key ends the recording and goes to the store as the row's new chord, which may refuse it (the
    /// row then says why). False when nothing is being recorded.
    pub(crate) fn key(&self, k: RecKey) -> bool {
        let Some(id) = self.recording() else { return false };
        let bare = k.mods == Mods::default();
        match k.key {
            None => {}
            Some("Escape") if bare => self.stop_recording(),
            Some("Backspace" | "Delete") if bare => match def(&id).map(|d| &d.kind) {
                Some(Kind::Hotkey { clearable: true }) => self.edit(&id, |st| st.set(&id, "").is_ok()),
                _ => self.stop_recording(),
            },
            Some(key) => {
                let accel = Chord { mods: k.mods, key: key.into() }.canonical();
                self.edit(&id, |st| st.set(&id, &accel).is_ok());
            }
        }
        true
    }

    /// The window's winit events, ahead of Slint. The modifiers are tracked (and pass on). While recording, a key
    /// press goes to `key` and no key reaches the window (its Esc would close it, a field would type it), except the
    /// modifiers, whose presses and releases are what Slint keeps its own modifier state from. Focus loss ends a
    /// recording (⌘Space: Spotlight took the keys; a click into another app). Focus changes reach the window as
    /// `window-active` before Slint (de)activates it, so a color field the deactivation takes the focus from doesn't
    /// commit.
    pub(crate) fn winit_event(&self, e: &WindowEvent) -> EventResult {
        match e {
            WindowEvent::ModifiersChanged(m) => self.mods.set(mods_of(m.state())),
            WindowEvent::KeyboardInput { event, .. } if self.recording.borrow().is_some() => {
                if let (ElementState::Pressed, false, PhysicalKey::Code(c)) = (event.state, event.repeat, event.physical_key) {
                    self.key(RecKey { key: token(c), mods: self.mods.get() });
                }
                use NamedKey::{Alt, AltGraph, Control, Meta, Shift, Super};
                if !matches!(event.logical_key, Key::Named(Shift | Control | Alt | AltGraph | Super | Meta)) {
                    return EventResult::PreventDefault;
                }
            }
            WindowEvent::Ime(_) if self.recording.borrow().is_some() => return EventResult::PreventDefault,
            WindowEvent::Focused(on) => {
                if let Some(ui) = self.ui.upgrade() {
                    ui.set_window_active(*on);
                }
                if !on {
                    self.stop_recording();
                }
            }
            _ => {}
        }
        EventResult::Propagate
    }

    /// Starts recording shortcut row `id`, ending one on the other row first. The keyboard goes to the window's key
    /// handling: a color field keeping it would hold the input method on, and a dead key (⌥E) would compose there
    /// instead of reaching the recorder.
    fn record(&self, id: &str) {
        if self.recording.borrow().as_deref() == Some(id) {
            return;
        }
        self.end_recording();
        self.recording.replace(Some(id.into()));
        (self.recording_hook.borrow())(true);
        self.refresh();
        self.keyboard_to_window();
    }

    /// Ends a recording without redrawing (the caller redraws): true when one was going.
    fn end_recording(&self) -> bool {
        if self.recording.borrow_mut().take().is_none() {
            return false;
        }
        (self.recording_hook.borrow())(false);
        true
    }

    /// An edit of `id` from the window: an open sheet goes unanswered and a recording ends first (the shortcuts come back
    /// before anything changes), then `f` edits the store (false: refused), then `changed`.
    fn edit(&self, id: &str, f: impl FnOnce(&SettingsStore) -> bool) {
        self.drop_sheet();
        self.end_recording();
        let ok = f(&self.store);
        self.changed(id, ok);
    }

    /// The app's way to change a setting as a row would: stored, applied, the window redrawn if open, and saved after
    /// the usual delay.
    /// Takes the row's path, so it drops an open sheet unanswered and ends a recording, like any row change.
    pub(crate) fn change(&self, id: &str, raw: &str) {
        self.edit(id, |st| st.set(id, raw).is_ok());
    }

    /// A step of a color map's drag on `id` (`setting-dragged`): `value` is set and the window redrawn as for
    /// `setting-changed`, so the app and the window follow the drag, but only the release (`done`) starts the save
    /// timer. Until then a running one is stopped, so the file is written once, after the release.
    pub(crate) fn drag(&self, id: &str, value: &str, done: bool) {
        if done {
            self.edit(id, |st| st.set(id, value).is_ok());
            return;
        }
        self.drop_sheet();
        self.end_recording();
        self.save_timer.stop();
        let _ = self.store.set(id, value);
        self.refresh();
    }

    /// Where Reduce Motion comes from (the panel's); read at every refresh.
    pub(crate) fn set_reduce_source(&self, f: impl Fn() -> bool + 'static) {
        *self.reduce.borrow_mut() = Box::new(f);
    }

    pub(crate) fn store(&self) -> &SettingsStore {
        &self.store
    }

    /// The window is about to show (not on a raise): forgets the last refusal, picks up hand edits (a broken file says
    /// so in the footer), puts the edit slot on the mode now showing, closes a color editor and a sheet left open (a
    /// no) and refreshes. It counts as active again (it is shown active; a hide's focus loss must not outlast it).
    pub(crate) fn opened(&self) {
        if let Some(ui) = self.ui.upgrade() {
            ui.set_window_active(true);
        }
        self.drop_sheet();
        self.store.forget_refusal();
        self.store.reload_if_changed();
        self.store.check_file();
        self.store.opened();
        self.expanded.replace(None);
        self.ledger.to_top();
        self.refresh();
    }

    /// Puts the edit slot on the mode now showing, and recolors when it moved (both windows, and the frame through the
    /// chrome hook). A slot that stays put redraws nothing, so text half typed in an open color field survives.
    pub(crate) fn follow_showing_mode(&self) {
        let was = self.store.slot();
        self.store.opened();
        if self.store.slot() != was {
            self.refresh();
        }
    }

    /// The window hid (on quit too): an open sheet goes unanswered (a no), a recording ends and a pending change is saved
    /// now.
    pub(crate) fn closed(&self) {
        self.drop_sheet();
        self.end_recording();
        let _ = self.flush();
        self.refresh();
    }

    /// Saves a pending change now (close, quit) and cancels the timed save. A failure (the store logs it) stays pending
    /// and shows in the window's footer; the next change or close retries.
    pub(crate) fn flush(&self) -> Result<(), String> {
        self.save_timer.stop();
        self.store.flush()
    }

    /// Esc in the window: answers an open sheet no (true), or ends a recording (true; the recorder normally takes Esc
    /// first), or closes an open color editor (true; a change a drag in its map left waiting is saved after the
    /// debounce), or does nothing (false, and the window closes).
    pub(crate) fn esc(&self) -> bool {
        if self.sheet.borrow().is_some() {
            self.answer(false);
            return true;
        }
        if self.end_recording() {
            self.refresh();
            return true;
        }
        if self.expanded.borrow_mut().take().is_none() {
            return false;
        }
        self.refresh();
        self.save_if_dirty();
        self.keyboard_to_window();
        true
    }

    /// The window was shown (`raised` false) or raised while open: its key handling takes the keyboard. A raise leaves
    /// it where it is while a color editor is open, since one of its fields may be being typed in (closing the editor
    /// gives it back); with none open, nothing but the key handling can hold it.
    pub(crate) fn take_keyboard(&self, raised: bool) {
        if raised && self.expanded.borrow().is_some() {
            return;
        }
        self.keyboard_to_window();
    }

    /// A color editor closed: its fields go with it, and a focused one would take the keyboard along (Esc and ⌘W would
    /// then reach nothing), so the window's key handling takes it back.
    fn keyboard_to_window(&self) {
        if let Some(ui) = self.ui.upgrade() {
            ui.invoke_focus_root();
        }
    }

    /// Redraws the window from the store: the rows (in place, through the Ledger), the About card's switch (in the
    /// About window too), the palette cards, the footer's notice, the sheet (its words, all empty with none open) and
    /// the window's own colors (see `color_window`).
    pub(crate) fn refresh(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        self.ledger.set_reduce((self.reduce.borrow())());
        let (expanded, recording) = (self.expanded.borrow().clone(), self.recording());
        let eff = self.store.effective();
        self.ledger.show(rows_in(&self.store, &eff, expanded.as_deref(), recording.as_deref()));
        let auto = self.store.settings().check_updates;
        ui.set_update_auto(auto);
        if let Some(a) = self.about_window() {
            a.set_update_auto(auto);
        }
        let slot = self.store.slot();
        if self.palettes_for.replace(Some(slot)) != Some(slot) {
            self.palettes.set_vec(palette_cards(slot));
        }
        self.show_notice(&ui);
        let [title, detail, confirm, cancel] = self.sheet().as_ref().map(sheet_copy).unwrap_or_default();
        ui.set_sheet_title(title.into());
        ui.set_sheet_detail(detail.into());
        ui.set_sheet_confirm(confirm.into());
        ui.set_sheet_cancel(cancel.into());
        self.color_window(&ui, &eff);
    }

    /// The sheet open over the window, if any.
    pub(crate) fn sheet(&self) -> Option<Sheet> {
        self.sheet.borrow().clone()
    }

    /// Opens sheet `s` over the window (in place of any open one). A recording ends and a color editor closes first, and
    /// the window's key handling takes the keyboard (a color field may hold it), so Esc reaches it and answers no.
    fn ask(&self, s: Sheet) {
        self.end_recording();
        self.expanded.replace(None);
        self.sheet.replace(Some(s));
        self.refresh();
        self.keyboard_to_window();
    }

    /// The open sheet's answer (`sheet-answered`, or Esc's no); it closes either way. Yes on Reset all resets the store
    /// (`SettingsStore::reset_all`), then refreshes and saves like any edit. No changes nothing.
    pub(crate) fn answer(&self, confirmed: bool) {
        let Some(s) = self.sheet.borrow_mut().take() else { return };
        match (s, confirmed) {
            (Sheet::ResetAll, true) => {
                let changed = self.store.reset_all();
                self.changed("*", changed);
            }
            (_, false) => self.refresh(),
        }
    }

    /// Closes an open sheet unanswered (the same as no) without redrawing (the caller redraws): true when one was open.
    fn drop_sheet(&self) -> bool {
        self.sheet.borrow_mut().take().is_some()
    }

    /// The footer: a failed save, or a settings file kept aside (empty hides it).
    fn show_notice(&self, ui: &SettingsWindow) {
        ui.set_notice(self.store.notice().unwrap_or_default().into());
    }

    /// This window wears the effective colors of the slot being edited, not the mode showing: editing Light shows the
    /// window in Light's colors while the panel keeps its mode. The window and the About window wear `window_tokens`
    /// (the palette's own should a gate still fail; see `wear`) and `PreviewTheme` gets the effective tokens, each only
    /// when changed. The frame (through the chrome hook) follows the polarity of what `Theme` holds.
    fn color_window(&self, ui: &SettingsWindow, eff: &Effective) {
        let k = window_tokens(eff, &self.store.builtin());
        if self.tokens.replace(Some(k)) != Some(k) {
            wear(&ui.global(), &ui.global(), |d| ui.set_brand_dark(d), &k);
            if let Some(a) = self.about_window() {
                wear(&a.global(), &a.global(), |d| a.set_brand_dark(d), &k);
            }
        }
        // The preview's card shows the opacity being edited (Reduce transparency is the panel's concern, not the preview's).
        let v = crate::theme::opacity_of(self.store.settings().appearance.opacity);
        let shown = eff.tokens.see_through(v);
        if self.preview.replace(Some(shown)) != Some(shown) {
            crate::theme::apply_preview(&ui.global::<crate::PreviewTheme>(), &shown);
        }
        // Below 100 the preview's cards sit over stripes of the palette's accent, highlight and tag at full strength, so
        // the see-through shows (the window's own ground is a shade of the card, and the panel is hidden meanwhile). At
        // 100 nothing is behind them, as before.
        ui.set_preview_backdrop(v < 1.0);
        let r = &eff.roles;
        ui.set_backdrop_accent(r.accent.with_alpha(1.0).to_slint());
        ui.set_backdrop_highlight(r.highlight.with_alpha(1.0).to_slint());
        ui.set_backdrop_tag(r.tag.with_alpha(1.0).to_slint());
        let c = chrome(&k);
        if self.dressed.replace(Some(c)) != Some(c) {
            (self.chrome_hook.borrow())(c);
        }
    }

    /// After an edit of `id`: refresh, and when it left a change to save, (re)start the save timer. A new Theme moves
    /// the edit slot to the mode now showing ("Editing" can change it after).
    fn changed(&self, id: &str, ok: bool) {
        if ok && id == "appearance.mode" {
            self.store.opened();
        }
        self.refresh();
        if ok {
            self.save_if_dirty();
        }
    }

    /// (Re)starts the save timer when a change is waiting. A color editor closed in the middle of a drag calls it too,
    /// since the drag's release (which starts it) never comes.
    fn save_if_dirty(&self) {
        if self.store.dirty() {
            let w = self.me.clone();
            self.save_timer.start(slint::TimerMode::SingleShot, Duration::from_millis(SAVE_DEBOUNCE_MS), move || with(&w, |sc| sc.save()));
        }
    }

    /// The timed save. Only the footer can change (a failed save shows there), so only the footer is redrawn.
    fn save(&self) {
        let _ = self.flush();
        if let Some(ui) = self.ui.upgrade() {
            self.show_notice(&ui);
        }
    }

    /// Opens `id`'s color editor and closes any other (or closes `id`'s own), ending a recording and an open sheet
    /// (unanswered). An editor that closes takes its fields with it, so the keyboard goes back to the window (where it
    /// already is when none was open), and a change a drag in its map left waiting is saved after the debounce.
    fn toggle_expand(&self, id: &str) {
        self.drop_sheet();
        self.end_recording();
        {
            let mut e = self.expanded.borrow_mut();
            *e = if e.as_deref() == Some(id) { None } else { Some(id.to_string()) };
        }
        self.refresh();
        self.save_if_dirty();
        self.keyboard_to_window();
    }
}

/// The tokens the Settings window wears: the edit slot's effective ones (`eff`) when every gate passes on them, else
/// the active palette's own for that slot (`builtin`, from `SettingsStore::builtin`), so the window stays readable
/// whatever the colors being edited do. The preview shows `eff` either way.
pub(crate) fn window_tokens(eff: &Effective, builtin: &Roles) -> Tokens {
    if eff.passes() {
        eff.tokens
    } else {
        derive(builtin, Fixed::for_bg(builtin.bg))
    }
}

/// Dresses a window's inside in tokens `k`: its `Theme`, then, following their polarity, its std widgets' color scheme
/// (its `Palette`: the color fields, the scroll bar, AboutSlint's logo) and its brand images (`brand_dark`, the window's
/// `brand-dark` setter).
fn wear(theme: &crate::Theme<'_>, palette: &crate::Palette<'_>, brand_dark: impl FnOnce(bool), k: &Tokens) {
    crate::theme::apply(theme, k);
    palette.set_color_scheme(if k.dark() { ColorScheme::Dark } else { ColorScheme::Light });
    brand_dark(k.dark());
}

/// The Settings window's frame for the tokens `k` it wears: their polarity (`Tokens::dark`), over the window's own
/// background (`SettingsWindow.background` is `Theme.head-bg`), so the title bar reads as part of the window.
fn chrome(k: &Tokens) -> Chrome {
    Chrome { dark: k.dark(), background: k.head_bg }
}

/// Runs `f` on the ctl behind `w`, if it is still alive.
fn with(w: &Weak<SettingsCtl>, f: impl FnOnce(&SettingsCtl)) {
    if let Some(sc) = w.upgrade() {
        f(&sc);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::app::key_tests::{chord, typed, wired_with};
    use crate::app::{connect_system_appearance, on_system_appearance, recording_hook, reveal_target, AppApply, Ctl, TraySwitch};
    use crate::appstate::AppState;
    use crate::hotkey::ctl::fakes::FakeRegistrar;
    use crate::hotkey::ctl::HotkeyCtl;
    use crate::hotkey::{Mods, RecKey};
    use crate::platform::login::fakes::FakeLogin;
    use crate::platform::login::LoginState;
    use crate::settings::ledger::LedgerCtl;
    use crate::settings::rows::tests::el;
    use crate::settings::store::fixtures::write_later;
    use crate::settings::{SettingsStore, Zone};
    use crate::theme::color::Rgba;
    use crate::theme::tokens::tokens;
    use crate::update::ctl::fakes::FakeBackend;
    use crate::update::ctl::{status_line, UpdateCtl};
    use crate::update::place::Placement;
    use crate::update::Status;
    use crate::window::Chrome;
    use crate::{PanelWindow, SettingRow, SettingsWindow};
    use i_slint_backend_testing::{AccessibleRole, ElementHandle};
    use slint::platform::{Key, PointerEventButton, WindowEvent};
    use slint::{ComponentHandle, Model};
    use std::cell::{Cell, RefCell};
    use std::path::{Path, PathBuf};
    use std::rc::Rc;
    use std::sync::Arc;
    use std::time::Duration;
    use tempfile::TempDir;

    pub(crate) struct Rig {
        _d: TempDir,
        _sd: TempDir,
        panel: PanelWindow,
        pub(crate) ctl: Rc<Ctl>,
        pub(crate) win: SettingsWindow,
        store: Rc<SettingsStore>,
        pub(crate) sc: Rc<SettingsCtl>,
        path: PathBuf,
        /// The global shortcuts, attached to a `FakeRegistrar` that refuses ⌃⌥T ...
        hotkeys: Rc<HotkeyCtl>,
        /// ... and its log (`+<chord>` registered, `-<chord>` unregistered).
        keys: Rc<RefCell<Vec<String>>>,
        /// What the app's menu-bar icon switch showed (true) or hid (false), in order: its sink's log.
        tray: Rc<RefCell<Vec<bool>>>,
        /// What the app's login item (a `FakeLogin`) says to Launch at login (its tests are macOS's).
        #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
        login: Rc<RefCell<LoginState>>,
        /// How many times the login item was asked for its state.
        #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
        login_reads: Rc<Cell<usize>>,
        /// The notes folder the app launched with as `Settings.root` had it (`wired()`'s temp dir unless `prep` set one).
        launch_root: PathBuf,
    }

    /// `key_tests::wired_with(prep)`'s panel and `Ctl`, a Settings window (860 × 2000, so every row is inside the
    /// list's clip), a store on `at(<temp dir>)` whose `Apply` is the app's, and a connected `SettingsCtl` that has
    /// opened, with the panel's system-appearance hookup the app makes. Both system probes say dark, and the panel is
    /// resolved with them. The app's global shortcuts are attached to a `FakeRegistrar` (refusing ⌃⌥T) with the panel's
    /// settings, and a recording suspends them as the app's does. Like the app, the menu-bar icon switch is synced once
    /// the shortcuts are attached; its sink is the `tray` log. The app's login item is `login`'s `FakeLogin`. The app's
    /// state file is `<temp dir>/state-notrino.toml`, and the About card shows the app's facts (`app::about_info`).
    fn rig_at(at: impl FnOnce(&Path) -> PathBuf, login: (FakeLogin, Rc<RefCell<LoginState>>), prep: impl FnOnce(&mut AppState)) -> Rig {
        let sd = tempfile::tempdir().unwrap();
        let state = sd.path().join("state-notrino.toml");
        let (d, panel, ctl) = wired_with(move |st| {
            st.state_path = Some(state);
            prep(st)
        });
        let launch_root = ctl.st.settings.get().root;
        let path = at(sd.path());
        let (reg, keys) = FakeRegistrar::new(&["Ctrl+Alt+KeyT"]);
        let hotkeys = HotkeyCtl::new();
        let (switch, tray) = (TraySwitch::new(), Rc::new(RefCell::new(Vec::new())));
        let t = tray.clone();
        switch.set_sink(move |on| t.borrow_mut().push(on));
        hotkeys.attach(Box::new(reg), &ctl.st.settings.get());
        switch.sync(&ctl.st.settings.get(), &hotkeys, ctl.st.unavailable_root.is_some());
        let (item, login) = login;
        let login_reads = item.reads.clone();
        let apply = AppApply::new(ctl.clone(), &path, hotkeys.clone(), Box::new(item), switch.clone());
        let store = Rc::new(SettingsStore::new(ctl.st.settings.get(), path.clone(), Box::new(apply)).running_on(ctl.st.store.root()));
        store.set_system_dark(|| true);
        ctl.theme.set_system_dark(|| true);
        ctl.theme.refresh(&panel);
        let win = SettingsWindow::new().unwrap();
        let sc = SettingsCtl::new(store.clone(), &win, LedgerCtl::new(&win));
        sc.connect();
        sc.set_recording_hook(recording_hook(hotkeys.clone(), switch, ctl.st.clone()));
        sc.set_about(crate::app::about_info(&ctl.st));
        sc.opened();
        connect_system_appearance(&ctl, &panel, &sc);
        crate::app::connect_setting_hook(&ctl, &sc);
        win.window().set_size(slint::LogicalSize::new(860.0, 2200.0));
        Rig { _d: d, _sd: sd, panel, ctl, win, store, sc, path, hotkeys, keys, tray, login, login_reads, launch_root }
    }

    pub(crate) fn rig() -> Rig {
        rig_at(|d| d.join("settings.toml"), FakeLogin::new(), |_| {})
    }

    /// The app launched without its configured notes folder `wanted` (it fell back to `wired()`'s temp dir).
    fn rig_unavailable(wanted: &str) -> Rig {
        rig_at(|d| d.join("settings.toml"), FakeLogin::new(), |st| {
            st.unavailable_root = Some(wanted.into());
            st.settings.set(notrino_core::Settings { root: wanted.into(), ..st.settings.get() });
        })
    }

    /// The OS refuses every change to the login item, with `why`.
    #[cfg(target_os = "macos")]
    fn rig_with_login_failure(why: &str) -> Rig {
        let (mut item, state) = FakeLogin::new();
        item.fail = Some(why.into());
        rig_at(|d| d.join("settings.toml"), (item, state), |_| {})
    }

    /// The settings file sits under a plain file, so every save fails.
    fn rig_at_unwritable_path() -> Rig {
        rig_at(
            |d| {
                let blocker = d.join("f");
                std::fs::write(&blocker, "").unwrap();
                blocker.join("settings.toml")
            },
            FakeLogin::new(),
            |_| {},
        )
    }

    /// The row `id` as the window has it.
    fn row(w: &SettingsWindow, id: &str) -> SettingRow {
        w.get_rows().iter().find(|r| r.id == id).unwrap_or_else(|| panic!("no row {id}"))
    }

    #[test]
    fn a_switch_reaches_the_app_at_once_and_the_file_after_the_debounce() {
        let r = rig();
        el(&r.win, "Capture as the panel opens").unwrap().invoke_accessible_default_action();
        assert!(!r.ctl.st.settings.get().precapture);
        assert!(!r.path.exists());
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(SAVE_DEBOUNCE_MS + 20));
        assert!(std::fs::read_to_string(&r.path).unwrap().contains("precapture = false"));
    }

    #[test]
    fn closing_flushes_a_pending_change() {
        let r = rig();
        el(&r.win, "Theme: Light").unwrap().invoke_accessible_default_action();
        r.sc.closed();
        assert!(std::fs::read_to_string(&r.path).unwrap().contains("mode = \"light\""));
    }

    #[test]
    fn a_system_flip_recolors_both_windows() {
        let r = rig();
        let dark = Rc::new(Cell::new(true));
        let (d1, d2) = (dark.clone(), dark.clone());
        r.ctl.theme.set_system_dark(move || d1.get());
        r.store.set_system_dark(move || d2.get());
        dark.set(false);
        on_system_appearance(&r.ctl, &r.panel, &r.sc);
        let light = Rgba::hex("#f2f3f5").unwrap().to_slint();
        assert_eq!(r.panel.global::<crate::Theme>().get_card(), light);
        assert_eq!(r.win.global::<crate::Theme>().get_card(), light);
    }

    #[test]
    fn a_palette_pick_recolors_both_windows() {
        let r = rig();
        el(&r.win, "Palette: Slate").unwrap().invoke_accessible_default_action();
        let fg = Rgba::hex("#dadfe1").unwrap().to_slint();
        assert_eq!(r.panel.global::<crate::Theme>().get_fg(), fg);
        assert_eq!(r.win.global::<crate::Theme>().get_fg(), fg);
    }

    #[test]
    fn editing_light_recolors_only_the_settings_window() {
        let r = rig();
        el(&r.win, "Editing: Light").unwrap().invoke_accessible_default_action();
        assert_eq!(r.win.global::<crate::Theme>().get_card(), Rgba::hex("#f2f3f5").unwrap().to_slint());
        assert_eq!(r.panel.global::<crate::Theme>().get_card(), Rgba::hex("#1a1b1b").unwrap().to_slint());
    }

    /// The frame (title bar and edges) follows the polarity of the tokens worn: Dark Aqua or Aqua, over their window
    /// background.
    #[test]
    fn the_chrome_is_the_slot_shown_over_its_window_background() {
        let g = crate::theme::palette::by_id("graphite").unwrap();
        let dark = chrome(&tokens(&g.dark, Mode::Dark));
        assert!(dark.dark);
        assert_eq!(dark.background.to_hex(), "#161616");
        let light = chrome(&tokens(&g.light, Mode::Light));
        assert!(!light.dark);
        assert_eq!(light.background.to_hex(), "#e8e9eb");
    }

    #[test]
    fn window_tokens_fall_back_to_the_palettes_own_when_a_gate_still_fails() {
        use crate::theme::readable::{effective, Effective, Picked};
        let g = crate::theme::palette::by_id("graphite").unwrap();
        let mut bad = g.dark;
        bad.accent = Rgba::hex("#112233").unwrap();
        let failing = Effective { roles: bad, tokens: tokens(&bad, Mode::Dark), adjusted: vec![] };
        assert!(!failing.passes());
        assert_eq!(window_tokens(&failing, &g.dark), tokens(&g.dark, Mode::Dark));
        let fine = effective(&Picked::of(bad));
        assert_eq!(window_tokens(&fine, &g.dark), fine.tokens);
    }

    #[test]
    fn the_window_and_the_preview_wear_the_effective_colors() {
        use slint::language::ColorScheme;
        let r = rig();
        el(&r.win, "Editing: Light").unwrap().invoke_accessible_default_action();
        r.win.invoke_setting_changed("color.bg".into(), "#1a1b1b".into());
        let k = r.store.effective().tokens;
        let (th, pv) = (r.win.global::<crate::Theme>(), r.win.global::<crate::PreviewTheme>());
        assert_eq!((th.get_fg(), pv.get_fg(), pv.get_card()), (k.fg.to_slint(), k.fg.to_slint(), k.card.to_slint()));
        assert_eq!(th.get_hover(), Rgba::hex("#ffffff1a").unwrap().to_slint());
        assert_eq!(r.win.global::<crate::Palette>().get_color_scheme(), ColorScheme::Dark);
        assert!(r.sc.current_chrome().dark);
    }

    #[test]
    fn the_preview_card_wears_the_opacity_being_edited() {
        let r = rig();
        let k = r.store.effective().tokens;
        r.win.invoke_setting_changed("appearance.opacity".into(), "70".into());
        let pv = r.win.global::<crate::PreviewTheme>();
        assert_eq!(pv.get_card(), k.see_through(0.7).card.to_slint());
        assert_eq!(r.win.global::<crate::Theme>().get_card(), r.store.effective().tokens.card.to_slint(), "the window itself stays as it was");
    }

    /// Below 100 a striped sample in the palette's accent, highlight and tag (at full strength) sits behind the preview's
    /// cards, so the see-through shows on the window's own background; at 100 nothing is behind them, as before.
    #[test]
    fn the_preview_backdrop_shows_below_100_only() {
        use i_slint_backend_testing::ElementHandle;
        let r = rig();
        let shown = |r: &Rig| ElementHandle::find_by_element_id(&r.win, "ZonePreview::sample").next().is_some();
        assert!(!r.win.get_preview_backdrop() && !shown(&r), "at 100");
        r.win.invoke_setting_changed("appearance.opacity".into(), "70".into());
        assert!(r.win.get_preview_backdrop() && shown(&r), "at 70");
        let roles = r.store.effective().roles;
        let want = [roles.accent, roles.highlight, roles.tag].map(|c| c.with_alpha(1.0).to_slint());
        assert_eq!([r.win.get_backdrop_accent(), r.win.get_backdrop_highlight(), r.win.get_backdrop_tag()], want);
        r.win.invoke_setting_changed("appearance.opacity".into(), "50".into());
        assert!(r.win.get_preview_backdrop() && shown(&r), "at 50");
        r.win.invoke_setting_changed("appearance.opacity".into(), "100".into());
        assert!(!r.win.get_preview_backdrop() && !shown(&r), "back at 100");
    }

    /// With Reduce transparency on, the opacity row says why the panel stays opaque; off, it says nothing.
    #[test]
    fn the_opacity_row_says_when_reduce_transparency_holds_the_panel_opaque() {
        let r = rig();
        r.ctl.theme.set_reduce_transparency(|| false);
        assert_eq!(r.store.warning("appearance.opacity"), None);
        r.ctl.theme.set_reduce_transparency(|| true);
        assert_eq!(r.store.warning("appearance.opacity").as_deref(), Some("Reduce transparency is on in System Settings, so the panel stays opaque."));
        assert_eq!(r.store.warning("appearance.palette"), None, "only the opacity row");
    }

    /// Every recolor dresses the window's frame for its polarity (the tokens it wears), over the window's own background (`Theme.head-bg`):
    /// an open, a Theme change, an Editing change, a palette pick, a color edit and a system flip.
    #[test]
    fn every_recolor_dresses_the_frame_for_the_slot_shown() {
        let r = rig();
        let worn = Rc::new(RefCell::new(Vec::<Chrome>::new()));
        let w = worn.clone();
        r.sc.set_chrome_hook(move |c| w.borrow_mut().push(c));
        let check = |dark: bool, what: &str| {
            let c = *worn.borrow().last().unwrap_or_else(|| panic!("{what}: not dressed"));
            assert_eq!(c.dark, dark, "{what}");
            assert_eq!(c.background.to_slint(), r.win.global::<crate::Theme>().get_head_bg(), "{what}");
            c.background
        };
        r.sc.opened();
        let graphite = check(true, "an open");
        el(&r.win, "Theme: Light").unwrap().invoke_accessible_default_action();
        check(false, "Theme: Light");
        el(&r.win, "Editing: Dark").unwrap().invoke_accessible_default_action();
        assert_eq!(check(true, "Editing: Dark"), graphite);
        el(&r.win, "Palette: Slate").unwrap().invoke_accessible_default_action();
        let slate = check(true, "a palette pick");
        assert_ne!(slate, graphite);
        r.win.invoke_setting_changed("color.bg".into(), "#203040".into());
        assert_ne!(check(true, "a color edit"), slate);
        r.win.invoke_revert("appearance.mode".into()); // back to System, and the system is dark
        check(true, "Theme: System");
        let dark = Rc::new(Cell::new(true));
        let (d1, d2) = (dark.clone(), dark.clone());
        r.ctl.theme.set_system_dark(move || d1.get());
        r.store.set_system_dark(move || d2.get());
        dark.set(false);
        on_system_appearance(&r.ctl, &r.panel, &r.sc);
        check(false, "a system flip");
    }

    #[test]
    fn an_unchanged_frame_is_not_dressed_again() {
        let r = rig();
        let n = Rc::new(Cell::new(0));
        let n2 = n.clone();
        r.sc.set_chrome_hook(move |_| n2.set(n2.get() + 1));
        r.sc.opened();
        assert_eq!(n.get(), 1, "a new hook is dressed once");
        r.win.invoke_setting_changed("precapture".into(), "false".into());
        r.sc.refresh();
        r.sc.refresh();
        assert_eq!(n.get(), 1);
        el(&r.win, "Theme: Light").unwrap().invoke_accessible_default_action();
        assert_eq!(n.get(), 2);
    }

    #[test]
    fn a_redress_dresses_the_frame_even_when_it_is_unchanged() {
        let r = rig();
        let worn = Rc::new(RefCell::new(Vec::<Chrome>::new()));
        let w = worn.clone();
        r.sc.set_chrome_hook(move |c| w.borrow_mut().push(c));
        r.sc.opened();
        r.sc.refresh();
        assert_eq!(worn.borrow().len(), 1);
        r.sc.redress();
        assert_eq!(worn.borrow().len(), 2, "dressed again though nothing changed");
        assert_eq!(worn.borrow()[1], r.sc.current_chrome());
        r.sc.refresh();
        assert_eq!(worn.borrow().len(), 2, "and a refresh after it still does not");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_refresh_asks_the_os_for_the_login_item_once() {
        let r = rig();
        let before = r.login_reads.get();
        r.sc.refresh();
        assert_eq!(r.login_reads.get() - before, 1);
        el(&r.win, "Launch at login").unwrap().invoke_accessible_default_action();
        assert_eq!(row(&r.win, "launch_at_login").value, "true", "a change is read back, not remembered");
        *r.login.borrow_mut() = LoginState::Off;
        r.sc.refresh();
        assert_eq!(row(&r.win, "launch_at_login").value, "false");
    }

    /// The std widgets (the color fields, the list's scroll bar) follow the slot being edited, not the system. The
    /// panel's `Palette` is its own and still follows the system: it is what tells a system flip.
    #[test]
    fn the_std_widgets_follow_the_edit_slot() {
        use slint::language::ColorScheme;
        let r = rig();
        let system = r.panel.global::<crate::Palette>().get_color_scheme();
        assert_eq!(r.win.global::<crate::Palette>().get_color_scheme(), ColorScheme::Dark);
        el(&r.win, "Editing: Light").unwrap().invoke_accessible_default_action();
        assert_eq!(r.win.global::<crate::Palette>().get_color_scheme(), ColorScheme::Light);
        assert_eq!(r.panel.global::<crate::Palette>().get_color_scheme(), system);
    }

    #[test]
    fn a_bad_hex_is_refused_and_the_row_keeps_its_color() {
        let r = rig();
        r.win.invoke_setting_changed("color.accent".into(), "zzz".into());
        assert_eq!(row(&r.win, "color.accent").value, "#adb9c5");
        assert!(!r.store.dirty());
    }

    #[test]
    fn a_loud_accent_applies_as_picked() {
        let r = rig();
        r.win.invoke_setting_changed("color.accent".into(), "#39ff14".into());
        let a = row(&r.win, "color.accent");
        assert!(a.warn.is_empty() && !a.adjusted);
        assert_eq!(r.panel.global::<crate::Theme>().get_row_selected(), Rgba::hex("#39ff143d").unwrap().to_slint());
    }

    #[test]
    fn an_unreadable_color_is_adjusted_on_screen_and_kept_in_the_file() {
        let r = rig();
        r.win.invoke_setting_changed("color.accent".into(), "#112233".into());
        let a = row(&r.win, "color.accent");
        assert!(a.adjusted && a.warn.is_empty() && a.value == "#112233");
        assert_ne!(r.panel.global::<crate::Theme>().get_row_selected(), Rgba::hex("#1122333d").unwrap().to_slint());
        r.sc.closed();
        assert!(std::fs::read_to_string(&r.path).unwrap().contains("accent = \"#112233\""));
    }

    #[test]
    fn the_list_height_slider_moves_every_consumer() {
        let r = rig();
        r.win.invoke_setting_changed("max_list_h".into(), "300".into());
        assert_eq!(r.panel.get_search_want_max(), 334.0);
        assert_eq!((r.ctl.history.config().edge.view_px, r.ctl.history.config().edge.push_cap_px), (300.0, 300.0));
    }

    #[test]
    fn esc_closes_an_open_color_editor_first() {
        let r = rig();
        el(&r.win, "Accent color").unwrap().invoke_accessible_default_action();
        assert!(row(&r.win, "color.accent").expanded && r.win.get_pin_zone() == Zone::SelectedRow as i32);
        assert!(r.win.invoke_esc());
        assert!(!row(&r.win, "color.accent").expanded);
        assert!(!r.win.invoke_esc());
    }

    /// One color editor is open at a time.
    #[test]
    fn opening_a_color_editor_closes_the_other() {
        let r = rig();
        el(&r.win, "Accent color").unwrap().invoke_accessible_default_action();
        el(&r.win, "Draft pill color").unwrap().invoke_accessible_default_action();
        assert!(!row(&r.win, "color.accent").expanded && row(&r.win, "color.tag").expanded);
        el(&r.win, "Draft pill color").unwrap().invoke_accessible_default_action();
        assert!(!row(&r.win, "color.tag").expanded);
    }

    #[test]
    fn a_save_failure_shows_in_the_window_and_keeps_the_change() {
        let r = rig_at_unwritable_path();
        r.win.invoke_setting_changed("precapture".into(), "false".into());
        r.sc.closed();
        assert_eq!(r.win.get_notice(), crate::settings::store::SAVE_FAILED);
        assert!(!r.ctl.st.settings.get().precapture);
    }

    /// The debounced save that fails says so in the window too, and the next change retries.
    #[test]
    fn a_failed_debounced_save_shows_and_the_next_change_retries() {
        let r = rig_at_unwritable_path();
        r.win.invoke_setting_changed("precapture".into(), "false".into());
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(SAVE_DEBOUNCE_MS + 20));
        assert_eq!(r.win.get_notice(), crate::settings::store::SAVE_FAILED);
        std::fs::remove_file(r.path.parent().unwrap()).unwrap();
        r.win.invoke_setting_changed("ocr_enabled".into(), "false".into());
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(SAVE_DEBOUNCE_MS + 20));
        assert_eq!(r.win.get_notice(), "");
        let saved = std::fs::read_to_string(&r.path).unwrap();
        assert!(saved.contains("precapture = false") && saved.contains("ocr_enabled = false"), "{saved}");
    }

    #[test]
    fn the_spelling_switch_saves() {
        let r = rig();
        r.win.invoke_setting_changed("spell_check".into(), "false".into());
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(SAVE_DEBOUNCE_MS + 20));
        let saved = std::fs::read_to_string(&r.path).unwrap();
        assert!(saved.contains("spell_check = false"), "{saved}");
        assert!(!r.ctl.st.settings.get().spell_check);
        assert!(!r.ctl.spelling.enabled());
    }

    #[test]
    fn the_menu_toggle_reaches_spelling_and_the_row() {
        let r = rig();
        let bridge = r.panel.global::<crate::EditorBridge>();
        assert!(bridge.get_spell_check());
        bridge.invoke_toggle_spell_check();
        assert!(!bridge.get_spell_check());
        assert!(!r.ctl.spelling.enabled());
        assert_eq!(row(&r.win, "spell_check").value.as_str(), "false");
    }

    #[test]
    fn a_change_from_the_app_redraws_and_saves() {
        let r = rig();
        assert_eq!(row(&r.win, "spell_check").value.as_str(), "true");
        r.sc.change("spell_check", "false");
        assert_eq!(row(&r.win, "spell_check").value.as_str(), "false");
        assert!(!r.ctl.st.settings.get().spell_check);
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(SAVE_DEBOUNCE_MS + 20));
        let saved = std::fs::read_to_string(&r.path).unwrap();
        assert!(saved.contains("spell_check = false"), "{saved}");
    }

    #[test]
    fn reopening_resets_the_edit_slot_and_picks_up_hand_edits() {
        let r = rig();
        r.win.invoke_setting_changed("appearance.editing".into(), "light".into());
        r.sc.closed();
        write_later(&r.path, "drafts_keep = 5\n");
        r.sc.opened();
        assert_eq!(row(&r.win, "appearance.editing").value, "dark");
        assert_eq!(row(&r.win, "drafts_keep").value, "5");
        assert_eq!(r.ctl.st.settings.get().drafts_keep, 5);
    }

    /// A refresh updates the one rows model in place: an open color editor keeps its RGB/HSL choice through a change
    /// to its own row and to another (a new model would rebuild every editor).
    #[test]
    fn a_refresh_keeps_the_rows_model_and_each_editors_state() {
        let r = rig();
        let model = r.win.get_rows();
        el(&r.win, "Accent color").unwrap().invoke_accessible_default_action();
        el(&r.win, "Accent format: HSL").unwrap().invoke_accessible_default_action();
        r.win.invoke_setting_changed("color.accent".into(), "#39ff14".into());
        r.win.invoke_setting_changed("precapture".into(), "false".into());
        assert!(r.win.get_rows() == model, "the same model");
        assert!(el(&r.win, "Accent hue").is_some() && el(&r.win, "Accent red").is_none(), "still HSL");
    }

    /// Opens Accent's color editor, focuses its field `label` (the × shows) and clicks `dx` px from the field's left;
    /// returns the field.
    fn click_into_accent_field(r: &Rig, label: &str, dx: f32) -> i_slint_backend_testing::ElementHandle {
        el(&r.win, "Accent color").unwrap().invoke_accessible_default_action();
        let f = el(&r.win, label).unwrap();
        f.mock_single_click(PointerEventButton::Left);
        let position = slint::LogicalPosition::new(f.absolute_position().x + dx, f.absolute_position().y + f.size().height / 2.0);
        let button = PointerEventButton::Left;
        for e in [
            WindowEvent::PointerMoved { position },
            WindowEvent::PointerMoved { position },
            WindowEvent::PointerPressed { position, button },
            WindowEvent::PointerReleased { position, button },
        ] {
            r.win.window().dispatch_event(e);
        }
        f
    }

    /// A pointer click (move, press, release) at `x`, `y` in the window.
    fn click_xy(r: &Rig, x: f32, y: f32) {
        let position = slint::LogicalPosition::new(x, y);
        let button = PointerEventButton::Left;
        for e in [
            WindowEvent::PointerMoved { position },
            WindowEvent::PointerPressed { position, button },
            WindowEvent::PointerReleased { position, button },
        ] {
            r.win.window().dispatch_event(e);
        }
    }

    /// Opens Accent's editor in HSL format, types "120" (no Return) into its hue field, then clicks `away` (a point
    /// given the field's position).
    fn type_hue_then_click(r: &Rig, away: impl Fn(&Rig, &i_slint_backend_testing::ElementHandle) -> (f32, f32)) {
        el(&r.win, "Accent color").unwrap().invoke_accessible_default_action();
        el(&r.win, "Accent format: HSL").unwrap().invoke_accessible_default_action();
        let f = el(&r.win, "Accent hue").unwrap();
        f.mock_single_click(PointerEventButton::Left);
        f.set_accessible_value("120");
        let (x, y) = away(r, &f);
        click_xy(r, x, y);
    }

    /// What "120" typed into Accent's hue commits: hsl(120, s, l) of #adb9c5, its s and l as the fields show them.
    fn accent_at_hue_120() -> String {
        let (_, s, l) = Rgba::hex("#adb9c5").unwrap().to_hsl();
        Rgba::from_hsl(120.0, s.round(), l.round()).to_hex()
    }

    /// A click on an empty spot of the list, away from any control, ends the typing in a color field as Return would,
    /// and the keyboard is no longer the field's.
    #[test]
    fn a_click_in_the_list_takes_the_keyboard_from_a_field() {
        let r = rig();
        type_hue_then_click(&r, |_, f| (f.absolute_position().x - 300.0, f.absolute_position().y + 2.0));
        assert_eq!(row(&r.win, "color.accent").value, accent_at_hue_120(), "the typed hue was committed");
        let hue = el(&r.win, "Accent hue").unwrap();
        assert_eq!(hue.accessible_value().as_deref(), Some("120"));
        chord(r.win.window(), &[], "9");
        assert_eq!(hue.accessible_value().as_deref(), Some("120"), "the typed 9 did not reach the field");
    }

    /// The same for a click on a section header.
    #[test]
    fn a_click_on_a_section_header_takes_the_keyboard_too() {
        let r = rig();
        type_hue_then_click(&r, |r, _| {
            let h = el(&r.win, "Appearance section").expect("the section header");
            (h.absolute_position().x + h.size().width + 40.0, h.absolute_position().y + 2.0)
        });
        assert_eq!(row(&r.win, "color.accent").value, accent_at_hue_120(), "the typed hue was committed");
        let hue = el(&r.win, "Accent hue").unwrap();
        chord(r.win.window(), &[], "9");
        assert_eq!(hue.accessible_value().as_deref(), Some("120"));
    }

    /// Leaving a field nobody typed in changes nothing.
    #[test]
    fn leaving_an_untouched_field_changes_nothing() {
        let r = rig();
        el(&r.win, "Accent color").unwrap().invoke_accessible_default_action();
        let f = el(&r.win, "Accent hex").unwrap();
        f.mock_single_click(PointerEventButton::Left);
        click_xy(&r, f.absolute_position().x - 300.0, f.absolute_position().y + 2.0);
        assert!(!r.store.dirty(), "nothing changed");
        assert_eq!(row(&r.win, "color.accent").value, "#adb9c5");
        assert_eq!(el(&r.win, "Accent hex").unwrap().accessible_value().as_deref(), Some("#adb9c5"));
    }

    /// Fluent's `LineEdit` shows a 16 px clear (×) icon at its right end while focused. A click just past a three-digit
    /// number (to put the caret at its end) must not land on it and clear the field.
    #[test]
    fn a_click_just_past_a_number_keeps_it() {
        let r = rig();
        let f = click_into_accent_field(&r, "Accent red", 44.0);
        assert_eq!(f.accessible_value().as_deref(), Some("173"));
    }

    /// The same for the hex field and its seven characters.
    #[test]
    fn a_click_just_past_the_hex_keeps_it() {
        let r = rig();
        let f = click_into_accent_field(&r, "Accent hex", 72.0);
        assert_eq!(f.accessible_value().as_deref(), Some("#adb9c5"));
    }

    /// Picking a Theme moves the edit slot to the mode now showing (System: the system's), and the window wears it;
    /// "Editing" can still change it after.
    #[test]
    fn a_theme_pick_moves_the_edit_slot() {
        let r = rig();
        let card = |hex: &str| Rgba::hex(hex).unwrap().to_slint();
        el(&r.win, "Theme: Light").unwrap().invoke_accessible_default_action();
        assert_eq!(row(&r.win, "appearance.editing").value, "light");
        assert_eq!(r.win.global::<crate::Theme>().get_card(), card("#f2f3f5"));
        el(&r.win, "Editing: Dark").unwrap().invoke_accessible_default_action();
        assert_eq!(row(&r.win, "appearance.editing").value, "dark");
        el(&r.win, "Editing: Light").unwrap().invoke_accessible_default_action();
        r.win.invoke_revert("appearance.mode".into()); // back to System, and the system is dark
        assert_eq!(row(&r.win, "appearance.editing").value, "dark");
        assert_eq!(r.win.global::<crate::Theme>().get_card(), card("#1a1b1b"));
    }

    /// The app's hookup: the panel's own `Palette` changing (winit's `ThemeChanged` changes it in the app) recolors both
    /// windows.
    #[test]
    fn a_change_of_the_panels_color_scheme_recolors_both_windows() {
        let r = rig();
        let dark = Rc::new(Cell::new(true));
        let (d1, d2) = (dark.clone(), dark.clone());
        r.ctl.theme.set_system_dark(move || d1.get());
        r.store.set_system_dark(move || d2.get());
        dark.set(false);
        r.panel.global::<crate::Palette>().set_color_scheme(slint::language::ColorScheme::Light);
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1));
        let light = Rgba::hex("#f2f3f5").unwrap().to_slint();
        assert_eq!(r.panel.global::<crate::Theme>().get_card(), light);
        assert_eq!(r.win.global::<crate::Theme>().get_card(), light);
    }

    /// A flip that leaves the edit slot where it was redraws nothing in Settings: text half typed in an open color field
    /// stays.
    #[test]
    fn a_flip_that_keeps_the_edit_slot_keeps_half_typed_text() {
        let r = rig();
        let dark = Rc::new(Cell::new(true));
        let (d1, d2) = (dark.clone(), dark.clone());
        r.ctl.theme.set_system_dark(move || d1.get());
        r.store.set_system_dark(move || d2.get());
        el(&r.win, "Editing: Light").unwrap().invoke_accessible_default_action();
        el(&r.win, "Accent color").unwrap().invoke_accessible_default_action();
        let hex = el(&r.win, "Accent hex").unwrap();
        hex.set_accessible_value("#12345");
        dark.set(false);
        on_system_appearance(&r.ctl, &r.panel, &r.sc);
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1));
        assert_eq!(r.panel.global::<crate::Theme>().get_card(), Rgba::hex("#f2f3f5").unwrap().to_slint(), "the panel flipped");
        assert_eq!(hex.accessible_value().as_deref(), Some("#12345"));
    }

    /// Counts the window's close requests (Esc with nothing to close inside, ⌘W).
    fn close_requests(r: &Rig) -> Rc<Cell<u32>> {
        let n = Rc::new(Cell::new(0));
        let n2 = n.clone();
        r.win.on_close_requested(move || n2.set(n2.get() + 1));
        r.win.invoke_focus_root();
        n
    }

    /// Esc, then ⌘W: with the keyboard in the window, each is a close request.
    fn esc_then_cmd_w(r: &Rig) {
        chord(r.win.window(), &[], Key::Escape);
        chord(r.win.window(), &[Key::Control], "w");
    }

    /// The first Esc in a focused color field closes the editor (and the field with it); the keyboard goes back to the
    /// window, so the next Esc and ⌘W still close it.
    #[test]
    fn esc_from_a_focused_color_field_closes_the_editor_and_keeps_the_keyboard() {
        let r = rig();
        let n = close_requests(&r);
        el(&r.win, "Accent color").unwrap().invoke_accessible_default_action();
        el(&r.win, "Accent hex").unwrap().mock_single_click(PointerEventButton::Left);
        chord(r.win.window(), &[], Key::Escape);
        assert!(!row(&r.win, "color.accent").expanded && el(&r.win, "Accent hex").is_none(), "the editor closed");
        assert_eq!(n.get(), 0, "the first Esc only closed the editor");
        esc_then_cmd_w(&r);
        assert_eq!(n.get(), 2);
    }

    /// The same when a click on the color well closes the editor around a focused field.
    #[test]
    fn closing_the_editor_with_its_well_keeps_the_keyboard() {
        let r = rig();
        let n = close_requests(&r);
        el(&r.win, "Accent color").unwrap().invoke_accessible_default_action();
        el(&r.win, "Accent hex").unwrap().mock_single_click(PointerEventButton::Left);
        el(&r.win, "Accent color").unwrap().mock_single_click(PointerEventButton::Left);
        assert!(!row(&r.win, "color.accent").expanded, "the well closed the editor");
        esc_then_cmd_w(&r);
        assert_eq!(n.get(), 2);
    }

    /// Opening another color editor closes the one holding the focused field: Esc closes the new editor, then the
    /// window.
    #[test]
    fn opening_another_editor_from_a_focused_field_keeps_the_keyboard() {
        let r = rig();
        let n = close_requests(&r);
        el(&r.win, "Accent color").unwrap().invoke_accessible_default_action();
        el(&r.win, "Accent hex").unwrap().mock_single_click(PointerEventButton::Left);
        el(&r.win, "Draft pill color").unwrap().mock_single_click(PointerEventButton::Left);
        assert!(!row(&r.win, "color.accent").expanded && row(&r.win, "color.tag").expanded);
        chord(r.win.window(), &[], Key::Escape);
        assert!(!row(&r.win, "color.tag").expanded && n.get() == 0, "Esc closed the Draft pill editor");
        esc_then_cmd_w(&r);
        assert_eq!(n.get(), 2);
    }

    /// A refused value (red 999, or an out-of-range `hsl:` in the hex field) puts every field back on the stored color,
    /// half-typed neighbors included, and changes nothing.
    #[test]
    fn a_refused_color_puts_every_field_back() {
        let r = rig();
        el(&r.win, "Accent color").unwrap().invoke_accessible_default_action();
        let value = |label: &str| el(&r.win, label).unwrap().accessible_value().unwrap_or_default().to_string();
        let enter = |label: &str, text: &str| {
            let f = el(&r.win, label).unwrap();
            f.mock_single_click(PointerEventButton::Left);
            f.set_accessible_value(text);
            chord(r.win.window(), &[], Key::Return);
        };
        el(&r.win, "Accent green").unwrap().set_accessible_value("0");
        enter("Accent red", "999");
        assert_eq!([value("Accent hex"), value("Accent red"), value("Accent green")], ["#adb9c5", "173", "185"]);
        enter("Accent hex", "hsl:400,50,50");
        assert_eq!(value("Accent hex"), "#adb9c5");
        assert!(!r.store.dirty() && row(&r.win, "color.accent").value == "#adb9c5");
    }

    /// Opens `label`'s color editor; its map's square and strip.
    fn open_map(r: &Rig, label: &str) -> (ElementHandle, ElementHandle) {
        el(&r.win, &format!("{label} color")).unwrap().invoke_accessible_default_action();
        let part = |id: &str| ElementHandle::find_by_element_id(&r.win, id).next().unwrap_or_else(|| panic!("no {id}"));
        (part("ColorMap::square"), part("ColorMap::strip"))
    }

    /// The point `fx`, `fy` (each 0..=1) across `e`, in the window. An edge's point is a hair inside, where `e` still
    /// is.
    fn at(e: &ElementHandle, fx: f32, fy: f32) -> slint::LogicalPosition {
        const HAIR: f32 = 0.005;
        let (p, s) = (e.absolute_position(), e.size());
        let (x, y) = ((s.width * fx).clamp(HAIR, s.width - HAIR), (s.height * fy).clamp(HAIR, s.height - HAIR));
        slint::LogicalPosition::new(p.x + x, p.y + y)
    }

    /// The pointer moves to `position` and presses the left button there.
    fn press(r: &Rig, position: slint::LogicalPosition) {
        r.win.window().dispatch_event(WindowEvent::PointerMoved { position });
        r.win.window().dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left });
    }

    /// The pointer moves to `position` (with the button held, a drag step).
    fn drag_to(r: &Rig, position: slint::LogicalPosition) {
        r.win.window().dispatch_event(WindowEvent::PointerMoved { position });
    }

    /// The pointer moves to `position` and releases the left button there.
    fn release(r: &Rig, position: slint::LogicalPosition) {
        drag_to(r, position);
        r.win.window().dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
    }

    /// A click at `p`.
    fn click_point(r: &Rig, p: slint::LogicalPosition) {
        click_xy(r, p.x, p.y);
    }

    /// Accent's stored value.
    fn accent(r: &Rig) -> String {
        row(&r.win, "color.accent").value.into()
    }

    /// `hex`'s hue (0-360), saturation and brightness (0-100).
    fn hsv(hex: &str) -> (f64, f64, f64) {
        let c = Rgba::hex(hex).unwrap();
        let (max, min) = (c.r.max(c.g).max(c.b), c.r.min(c.g).min(c.b));
        let s = if max > 0.0 { (max - min) / max * 100.0 } else { 0.0 };
        (c.to_hsl().0, s, max * 100.0)
    }

    /// Advances the mocked clock past the save debounce.
    fn past_debounce() {
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(SAVE_DEBOUNCE_MS + 20));
    }

    /// The settings file holds `hex` and is written only once: removed, it does not come back.
    fn saved_once(r: &Rig, hex: &str) {
        assert!(std::fs::read_to_string(&r.path).unwrap().contains(hex), "saved {hex}");
        std::fs::remove_file(&r.path).unwrap();
        past_debounce();
        assert!(!r.path.exists(), "saved once");
    }

    /// The window's `setting-changed` and `setting-dragged`, logged in order (as `changed <value>` and
    /// `dragged <value> <done>`) on their way to the ctl.
    fn spy(r: &Rig) -> Rc<RefCell<Vec<String>>> {
        let log = Rc::new(RefCell::new(Vec::new()));
        let (l, w) = (log.clone(), Rc::downgrade(&r.sc));
        r.win.on_setting_changed(move |id, v| {
            l.borrow_mut().push(format!("changed {v}"));
            with(&w, |sc| sc.edit(&id, |st| st.set(&id, &v).is_ok()));
        });
        let (l, w) = (log.clone(), Rc::downgrade(&r.sc));
        r.win.on_setting_dragged(move |id, v, done| {
            l.borrow_mut().push(format!("dragged {v} {done}"));
            with(&w, |sc| sc.drag(&id, &v, done));
        });
        log
    }

    /// A click in the square sets saturation (across) and brightness (down) at the hue it shows: its top-right corner
    /// is that hue at full saturation and brightness.
    #[test]
    fn a_click_in_the_square_sets_saturation_and_brightness() {
        let r = rig();
        let (square, _) = open_map(&r, "Accent");
        // The hue as the map sends it, to two places (210, where green sits on the rounding edge, 127.5).
        let hue = (hsv("#adb9c5").0 * 100.0).round() / 100.0;
        click_point(&r, at(&square, 1.0, 0.0));
        assert_eq!(accent(&r), Rgba::from_hsv(hue, 100.0, 100.0).to_hex());
    }

    /// A click in the strip sets the hue (0° at its top, 360° at its bottom) and keeps saturation and brightness.
    #[test]
    fn a_click_in_the_strip_sets_the_hue() {
        let r = rig();
        let (_, strip) = open_map(&r, "Accent");
        let (_, s, v) = hsv("#adb9c5");
        click_point(&r, at(&strip, 0.5, 0.5));
        assert_eq!(accent(&r), Rgba::from_hsv(180.0, s, v).to_hex());
    }

    /// Each step of a drag reaches the window and the app at once; the file is written once, after the release.
    #[test]
    fn dragging_previews_live_and_saves_once_on_release() {
        let r = rig();
        let (square, _) = open_map(&r, "Accent");
        let app = || r.ctl.st.settings.get().appearance.active().dark.accent.clone();
        press(&r, at(&square, 0.5, 0.5));
        assert_eq!(accent(&r), Rgba::from_hsv(210.0, 50.0, 50.0).to_hex());
        drag_to(&r, at(&square, 0.8, 0.25));
        let now = Rgba::from_hsv(210.0, 80.0, 75.0).to_hex();
        assert_eq!(accent(&r), now);
        assert_eq!(app().as_deref(), Some(now.as_str()), "the app follows the drag");
        past_debounce();
        assert!(!r.path.exists(), "nothing is saved while the drag goes on");
        release(&r, at(&square, 0.8, 0.25));
        assert!(!r.path.exists(), "the release starts the debounce");
        past_debounce();
        saved_once(&r, &now);
    }

    /// Through gray (the square's left edge) the map keeps its hue: dragging back out, a click after a release there,
    /// and a click after a gray typed in a field are all at that hue, not red.
    #[test]
    fn dragging_through_gray_keeps_the_hue() {
        let r = rig();
        let (square, _) = open_map(&r, "Accent");
        let near_210 = |r: &Rig, what: &str| {
            let v = accent(r);
            assert!((hsv(&v).0 - 210.0).abs() < 1.0, "{what}: {v}");
        };
        press(&r, at(&square, 0.5, 0.5));
        drag_to(&r, at(&square, 0.0, 0.5));
        assert_eq!(hsv(&accent(&r)).1, 0.0, "gray: {}", accent(&r));
        drag_to(&r, at(&square, 1.0, 0.5));
        near_210(&r, "back out of gray");
        release(&r, at(&square, 0.0, 0.5));
        click_point(&r, at(&square, 1.0, 0.5));
        near_210(&r, "a click after a release in gray");
        r.win.invoke_setting_changed("color.accent".into(), "#808080".into());
        click_point(&r, at(&square, 1.0, 0.5));
        near_210(&r, "a click after a typed gray");
    }

    /// The press grabs the pointer: a move and the release outside the square still arrive, clamped to its edge (here
    /// its top-right corner), and the file is written once, after the release.
    #[test]
    fn a_drag_released_outside_the_square_ends_at_its_edge_and_saves_once() {
        let r = rig();
        let (square, _) = open_map(&r, "Accent");
        let (p, s) = (square.absolute_position(), square.size());
        let outside = slint::LogicalPosition::new(p.x + s.width + 40.0, p.y - 30.0);
        let corner = Rgba::from_hsv(210.0, 100.0, 100.0).to_hex();
        press(&r, at(&square, 0.5, 0.5));
        drag_to(&r, outside);
        assert_eq!(accent(&r), corner, "a move outside is clamped");
        release(&r, outside);
        assert_eq!(accent(&r), corner);
        assert!(!r.path.exists());
        past_debounce();
        saved_once(&r, &corner);
    }

    /// From Text's Auto the map starts at the color Auto shows (its hue), and a click stores a hex, not `auto`.
    #[test]
    fn dragging_from_auto_stores_a_color() {
        let r = rig();
        r.win.invoke_setting_changed("color.text".into(), "auto".into());
        let shown = row(&r.win, "color.text");
        assert_eq!(shown.value, "auto");
        let rgb: Vec<i32> = shown.rgb.iter().collect();
        let (h, s, _) = hsv(&format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2]));
        let (square, _) = open_map(&r, "Text");
        click_point(&r, at(&square, 0.5, 0.5));
        let v = row(&r.win, "color.text").value;
        assert_eq!(v, Rgba::from_hsv(if s > 0.0 { h } else { 0.0 }, 50.0, 50.0).to_hex());
    }

    /// The map never moves under a drag: neither the first change (Revert appears beside the well) nor a pick crossing
    /// the readability gate (its note comes) shifts the square.
    #[test]
    fn the_map_stays_put_while_a_drag_crosses_the_readability_gate() {
        let r = rig();
        let (square, _) = open_map(&r, "Text");
        let text = |r: &Rig| row(&r.win, "color.text");
        assert!(!text(&r).overridden && !text(&r).adjusted);
        let y = square.absolute_position().y;
        press(&r, at(&square, 0.1, 0.0));
        assert!(text(&r).overridden && !text(&r).adjusted, "a pale pick: Revert, no note: {}", text(&r).value);
        assert_eq!(square.absolute_position().y, y, "Revert moved the map");
        drag_to(&r, at(&square, 0.5, 0.95));
        assert!(text(&r).adjusted, "a dark pick is adjusted: {}", text(&r).value);
        assert_eq!(square.absolute_position().y, y, "the note moved the map");
        release(&r, at(&square, 0.5, 0.95));
    }

    /// A press in the map while a field is half typed: the field commits first (once), then the drag applies, and the
    /// keyboard goes back to the window.
    #[test]
    fn a_press_in_the_map_commits_a_typed_field_first() {
        let r = rig();
        let log = spy(&r);
        let (square, _) = open_map(&r, "Accent");
        let hex = el(&r.win, "Accent hex").unwrap();
        hex.mock_single_click(PointerEventButton::Left);
        hex.set_accessible_value("#112233");
        click_point(&r, at(&square, 0.5, 0.5));
        let x = "hsv:210,50,50";
        let steps = ["changed #112233".to_string(), format!("dragged {x} false"), format!("dragged {x} true")];
        assert_eq!(*log.borrow(), steps, "the commit, then the drag; nothing again");
        let pick = Rgba::from_hsv(210.0, 50.0, 50.0).to_hex();
        assert_eq!(accent(&r), pick);
        chord(r.win.window(), &[], "9");
        assert_eq!(hex.accessible_value().as_deref(), Some(pick.as_str()), "the field shows the pick and took no key");
        past_debounce();
        saved_once(&r, &pick);
    }

    /// The window's activation as the winit backend changes it: the window's filter sees the focus change first, then
    /// Slint (de)activates the window, which takes the focus from a field or gives it back; the change handlers run.
    fn set_active(r: &Rig, on: bool) {
        r.sc.winit_event(&slint::winit_030::winit::event::WindowEvent::Focused(on));
        r.win.window().dispatch_event(WindowEvent::WindowActiveChanged(on));
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1));
    }

    /// An app switch takes the focus from a field being typed in, but commits nothing and resets nothing (as on macOS):
    /// back in the window, the typed text is still there, and leaving the field then commits it, once.
    #[test]
    fn an_app_switch_neither_commits_nor_resets_a_typed_field() {
        let r = rig();
        let log = spy(&r);
        el(&r.win, "Accent color").unwrap().invoke_accessible_default_action();
        let hex = el(&r.win, "Accent hex").unwrap();
        hex.mock_single_click(PointerEventButton::Left);
        hex.set_accessible_value("#39f");
        set_active(&r, false);
        assert!(log.borrow().is_empty(), "nothing committed: {:?}", log.borrow());
        assert_eq!(hex.accessible_value().as_deref(), Some("#39f"), "the typed text stays");
        set_active(&r, true);
        assert_eq!(hex.accessible_value().as_deref(), Some("#39f"));
        click_xy(&r, hex.absolute_position().x - 300.0, hex.absolute_position().y + 2.0);
        assert_eq!(*log.borrow(), ["changed #39f"]);
        assert_eq!(accent(&r), "#3399ff");
    }

    /// The strip's bottom is hue 360, the same red as its top's 0: a release there keeps the bar at the bottom.
    #[test]
    fn a_release_at_the_strips_bottom_keeps_the_bar_there() {
        let r = rig();
        let (_, strip) = open_map(&r, "Accent");
        let bar = ElementHandle::find_by_element_id(&r.win, "ColorMap::bar").next().expect("the bar");
        press(&r, at(&strip, 0.5, 0.5));
        drag_to(&r, at(&strip, 0.5, 0.9));
        // The release lands below the strip, where the last move wasn't: clamped to its bottom.
        let (p, s) = (strip.absolute_position(), strip.size());
        let position = slint::LogicalPosition::new(p.x + s.width / 2.0, p.y + s.height + 20.0);
        r.win.window().dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1));
        let (_, sat, val) = hsv("#adb9c5");
        assert_eq!(accent(&r), Rgba::from_hsv(0.0, sat, val).to_hex(), "hue 360 is stored as red");
        let (center, bottom) = (bar.absolute_position().y + bar.size().height / 2.0, p.y + s.height);
        assert!((center - bottom).abs() < 1.0, "the bar is at {center}, the strip's bottom at {bottom}");
    }

    /// A release at a very dark pick keeps the hue the map holds, though its 8-bit color reads back another: the next
    /// bright pick is at the held hue.
    #[test]
    fn a_dark_release_keeps_the_held_hue() {
        let r = rig();
        let (square, strip) = open_map(&r, "Accent");
        click_point(&r, at(&strip, 0.5, 200.0 / 360.0));
        press(&r, at(&square, 1.0, 0.5));
        drag_to(&r, at(&square, 1.0, 0.95));
        // The release lands where the last move wasn't: 3% brightness, where hue 200 is stored as #000508 (hue 202.5).
        let position = at(&square, 1.0, 0.97);
        r.win.window().dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
        assert_eq!(accent(&r), Rgba::from_hsv(200.0, 100.0, 3.0).to_hex());
        click_point(&r, at(&square, 1.0, 0.0));
        assert_eq!(accent(&r), Rgba::from_hsv(200.0, 100.0, 100.0).to_hex());
    }

    /// Closing the editor in the middle of a drag (Esc, or its well) still saves what the drag set, once.
    #[test]
    fn closing_the_editor_mid_drag_still_saves_once() {
        let r = rig();
        let (square, _) = open_map(&r, "Accent");
        press(&r, at(&square, 0.5, 0.5));
        drag_to(&r, at(&square, 0.8, 0.25));
        let position = at(&square, 0.8, 0.25);
        assert!(r.win.invoke_esc() && !row(&r.win, "color.accent").expanded, "Esc closed the editor");
        r.win.window().dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
        past_debounce();
        saved_once(&r, &Rgba::from_hsv(210.0, 80.0, 75.0).to_hex());
        let (square, _) = open_map(&r, "Accent");
        press(&r, at(&square, 0.5, 0.5));
        r.win.invoke_toggle_expand("color.accent".into());
        assert!(!row(&r.win, "color.accent").expanded, "the well closed the editor");
        past_debounce();
        saved_once(&r, &Rgba::from_hsv(210.0, 50.0, 50.0).to_hex());
    }

    /// Raising the open window leaves the keyboard in a color field being typed in: Return then enters what was typed.
    /// A raise with no color editor open (nothing else can hold the keyboard) gives it to the window's key handling,
    /// here after a reopen closed the editor around the focused field.
    #[test]
    fn a_raise_keeps_the_keyboard_in_a_field_being_typed_in() {
        let r = rig();
        let n = close_requests(&r);
        el(&r.win, "Accent color").unwrap().invoke_accessible_default_action();
        let hex = el(&r.win, "Accent hex").unwrap();
        hex.mock_single_click(PointerEventButton::Left);
        hex.set_accessible_value("#39ff14");
        r.sc.take_keyboard(true);
        chord(r.win.window(), &[], Key::Return);
        assert_eq!(row(&r.win, "color.accent").value, "#39ff14", "Return reached the field");
        el(&r.win, "Accent hex").unwrap().mock_single_click(PointerEventButton::Left);
        r.sc.opened();
        r.sc.take_keyboard(true);
        esc_then_cmd_w(&r);
        assert_eq!(n.get(), 2);
    }

    /// A change to another row leaves an open color editor alone: text half typed in its fields stays. Only a change
    /// to its own row puts the stored color back.
    #[test]
    fn an_unrelated_change_keeps_half_typed_color_text() {
        let r = rig();
        el(&r.win, "Accent color").unwrap().invoke_accessible_default_action();
        let hex = el(&r.win, "Accent hex").unwrap();
        hex.set_accessible_value("#12345");
        el(&r.win, "Accent red").unwrap().set_accessible_value("9");
        r.win.invoke_setting_changed("precapture".into(), "false".into());
        r.win.invoke_setting_changed("max_list_h".into(), "300".into());
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1));
        assert_eq!(hex.accessible_value().as_deref(), Some("#12345"));
        assert_eq!(el(&r.win, "Accent red").unwrap().accessible_value().as_deref(), Some("9"));
        r.win.invoke_revert("color.accent".into()); // nothing to revert: the row is the same, the text stays too
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1));
        assert_eq!(hex.accessible_value().as_deref(), Some("#12345"));
        r.win.invoke_setting_changed("color.accent".into(), "#39ff14".into());
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1));
        assert_eq!(hex.accessible_value().as_deref(), Some("#39ff14"), "its own row changed");
    }

    /// A settings file that does not load says so as Settings opens, before any change. A hand fix clears it at the next
    /// open. The first save still keeps a broken file as `.bad`, and the footer then says where it went.
    #[test]
    fn a_broken_file_shows_in_the_footer_as_settings_opens() {
        let r = rig_at(
            |d| {
                let p = d.join("settings.toml");
                std::fs::write(&p, "drafts_keep = = 3\n").unwrap();
                p
            },
            FakeLogin::new(),
            |_| {},
        );
        let bad = r.path.with_extension("toml.bad");
        assert_eq!(r.win.get_notice(), "settings.toml has errors; your next change keeps it as settings.toml.bad");
        assert!(!bad.exists(), "nothing kept before a change");
        write_later(&r.path, "drafts_keep = 4\n");
        r.sc.opened();
        assert_eq!((r.win.get_notice().as_str(), row(&r.win, "drafts_keep").value.as_str()), ("", "4"), "fixed by hand");
        write_later(&r.path, "drafts_keep = = 5\n");
        r.sc.opened();
        assert!(r.win.get_notice().starts_with("settings.toml has errors"), "{}", r.win.get_notice());
        r.win.invoke_setting_changed("precapture".into(), "false".into());
        r.sc.closed();
        assert_eq!(std::fs::read_to_string(&bad).unwrap(), "drafts_keep = = 5\n");
        assert_eq!(r.win.get_notice(), "settings.toml had errors; the old file is kept as settings.toml.bad");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_new_shortcut_is_live_before_it_is_saved() {
        let r = rig();
        r.keys.borrow_mut().clear();
        r.win.invoke_setting_changed("hotkey".into(), "Ctrl+Alt+KeyJ".into());
        assert_eq!(*r.keys.borrow(), ["+Ctrl+Alt+KeyJ", "-CmdOrCtrl+Shift+Space"]);
        assert_eq!(r.ctl.st.settings.get().hotkey, "Ctrl+Alt+KeyJ");
        assert_eq!(row(&r.win, "hotkey").display, "⌃⌥J");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_shortcut_the_os_refuses_keeps_the_old_one() {
        let r = rig();
        r.win.invoke_setting_changed("hotkey".into(), "Ctrl+Alt+KeyT".into());
        let w = row(&r.win, "hotkey");
        assert_eq!(w.value, "CmdOrCtrl+Shift+Space");
        assert_eq!(w.warn, "Couldn't use ⌃⌥T · another app may be using it");
        assert!(!r.store.dirty());
    }

    /// The row shows what the OS says, read at every open and refresh, never a remembered value: a change made here, one
    /// made in System Settings, and a registration waiting for the user's approval there (on, with the line saying so).
    #[cfg(target_os = "macos")]
    #[test]
    fn the_login_row_shows_what_the_os_says() {
        let r = rig();
        assert_eq!(row(&r.win, "launch_at_login").value, "false");
        el(&r.win, "Launch at login").unwrap().invoke_accessible_default_action();
        assert_eq!(*r.login.borrow(), LoginState::On);
        assert_eq!(row(&r.win, "launch_at_login").value, "true");
        assert!(!r.store.dirty(), "the OS holds it, not the file");
        *r.login.borrow_mut() = LoginState::Off;
        r.sc.opened();
        assert_eq!(row(&r.win, "launch_at_login").value, "false", "turned off in System Settings");
        *r.login.borrow_mut() = LoginState::NeedsApproval;
        r.sc.refresh();
        let w = row(&r.win, "launch_at_login");
        assert_eq!((w.value.as_str(), w.warn.as_str()), ("true", "Allow Nōtrino in System Settings › General › Login Items"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_login_item_the_os_refuses_shows_why() {
        let r = rig_with_login_failure("Operation not permitted");
        el(&r.win, "Launch at login").unwrap().invoke_accessible_default_action();
        let w = row(&r.win, "launch_at_login");
        assert_eq!((w.value.as_str(), w.warn.as_str()), ("false", "Launch at login couldn't be changed · see the log"), "the OS's own words are only logged");
    }

    /// Turned off in System Settings › General › Login Items, the item's registration fails and macOS then waits for
    /// the user's approval: the row reads on, with the approval line rather than the error. A login item that can't
    /// work here says why.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_login_item_waiting_for_approval_asks_for_it() {
        let (mut item, state) = FakeLogin::new();
        (item.fail, item.fail_to) = (Some("Operation not permitted".into()), Some(LoginState::NeedsApproval));
        let r = rig_at(|d| d.join("settings.toml"), (item, state), |_| {});
        el(&r.win, "Launch at login").unwrap().invoke_accessible_default_action();
        let w = row(&r.win, "launch_at_login");
        assert_eq!((w.value.as_str(), w.warn.as_str()), ("true", "Allow Nōtrino in System Settings › General › Login Items"));
        *r.login.borrow_mut() = LoginState::Unavailable("Not available on this system".into());
        r.sc.refresh();
        let w = row(&r.win, "launch_at_login");
        assert_eq!((w.value.as_str(), w.warn.as_str()), ("false", "Not available on this system"));
    }

    #[test]
    fn the_screenshot_shortcut_clears_and_the_main_one_reverts() {
        let r = rig();
        assert!(el(&r.win, "Clear Open with screenshot").is_none() && el(&r.win, "Revert Open Nōtrino").is_none());
        r.win.invoke_setting_changed("hotkey_screenshot".into(), "Alt+KeyS".into());
        r.win.invoke_setting_changed("hotkey".into(), "Alt+KeyJ".into());
        el(&r.win, "Clear Open with screenshot").unwrap().invoke_accessible_default_action();
        assert_eq!(r.ctl.st.settings.get().hotkey_screenshot, "");
        el(&r.win, "Revert Open Nōtrino").unwrap().invoke_accessible_default_action();
        assert_eq!(r.ctl.st.settings.get().hotkey, "CmdOrCtrl+Shift+Space");
        assert!(el(&r.win, "Clear Open Nōtrino").is_none(), "the main shortcut is never cleared");
    }

    #[test]
    fn a_hand_edited_shortcut_goes_live_at_the_next_open() {
        let r = rig();
        write_later(&r.path, "hotkey = \"Alt+KeyJ\"\n");
        r.sc.opened();
        assert_eq!(r.keys.borrow().iter().rev().take(2).collect::<Vec<_>>(), ["-CmdOrCtrl+Shift+Space", "+Alt+KeyJ"]);
        write_later(&r.path, "hotkey = \"Cmd+Shift+\"\n");
        r.sc.opened();
        let w = row(&r.win, "hotkey");
        assert_eq!((w.value.as_str(), w.warn.as_str()), ("Cmd+Shift+", "Not a shortcut Nōtrino understands: Cmd+Shift+"));
    }

    /// Both shortcuts hand-set to the screenshot's chord while the app runs: the screenshot shortcut keeps it and still
    /// works, Open Nōtrino's row says why it can't have it, and its Revert fixes that.
    #[test]
    fn a_hand_edited_duplicate_says_so_on_one_row_and_revert_fixes_it() {
        let r = rig();
        r.win.invoke_setting_changed("hotkey_screenshot".into(), "Alt+KeyS".into());
        r.sc.closed();
        write_later(&r.path, "hotkey = \"Alt+KeyS\"\nhotkey_screenshot = \"Alt+KeyS\"\n");
        r.sc.opened();
        let (open, shot) = (row(&r.win, "hotkey"), row(&r.win, "hotkey_screenshot"));
        let why = format!("{} already opens with a screenshot", crate::hotkey::display("Alt+KeyS")); // ⌥S on macOS
        assert_eq!((open.value.as_str(), open.warn.as_str()), ("Alt+KeyS", why.as_str()));
        assert_eq!(shot.warn, "");
        let id = |a: &str| crate::hotkey::Chord::parse(a).unwrap().hotkey().id();
        assert_eq!(r.hotkeys.router()(id("Alt+KeyS")), Some(crate::hotkey::ctl::Slot::Shot), "the other shortcut still works");
        el(&r.win, "Revert Open Nōtrino").unwrap().invoke_accessible_default_action();
        assert_eq!((row(&r.win, "hotkey").warn.as_str(), r.ctl.st.settings.get().hotkey.as_str()), ("", "CmdOrCtrl+Shift+Space"));
        assert_eq!(r.hotkeys.router()(id("CmdOrCtrl+Shift+Space")), Some(crate::hotkey::ctl::Slot::Open));
    }

    /// The same hand-edited duplicate, then the screenshot shortcut cleared: Open Nōtrino takes the file's chord at
    /// once, and its row's note goes.
    #[test]
    fn clearing_the_screenshot_shortcut_frees_a_hand_edited_duplicate() {
        let r = rig();
        r.win.invoke_setting_changed("hotkey_screenshot".into(), "Alt+KeyS".into());
        r.sc.closed();
        write_later(&r.path, "hotkey = \"Alt+KeyS\"\nhotkey_screenshot = \"Alt+KeyS\"\n");
        r.sc.opened();
        assert_ne!(row(&r.win, "hotkey").warn, "", "the duplicate's note");
        el(&r.win, "Clear Open with screenshot").unwrap().invoke_accessible_default_action();
        let open = row(&r.win, "hotkey");
        assert_eq!((open.value.as_str(), open.warn.as_str()), ("Alt+KeyS", ""));
        let id = |a: &str| crate::hotkey::Chord::parse(a).unwrap().hotkey().id();
        assert_eq!(r.hotkeys.router()(id("Alt+KeyS")), Some(crate::hotkey::ctl::Slot::Open));
    }

    #[test]
    fn the_icon_switch_hides_and_shows_the_menu_bar_icon() {
        let r = rig();
        assert_eq!(r.tray.borrow().last(), Some(&true));
        r.tray.borrow_mut().clear();
        el(&r.win, "Show menu-bar icon").unwrap().invoke_accessible_default_action();
        assert_eq!(*r.tray.borrow(), [false]);
        assert!(!r.ctl.st.settings.get().menu_bar_icon);
        el(&r.win, "Show menu-bar icon").unwrap().invoke_accessible_default_action();
        assert_eq!(*r.tray.borrow(), [false, true]);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_icon_cannot_be_hidden_while_the_main_shortcut_is_broken() {
        let r = rig();
        write_later(&r.path, "hotkey = \"Cmd+Shift+\"\n");
        r.sc.opened();
        r.tray.borrow_mut().clear();
        el(&r.win, "Show menu-bar icon").unwrap().invoke_accessible_default_action();
        let w = row(&r.win, "menu_bar_icon");
        assert_eq!((w.value.as_str(), w.warn.as_str()), ("true", "The icon stays while the Open Nōtrino shortcut isn't working"));
        assert!(r.tray.borrow().is_empty() && !r.store.dirty());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_hidden_icon_comes_back_while_the_main_shortcut_is_broken() {
        let r = rig();
        el(&r.win, "Show menu-bar icon").unwrap().invoke_accessible_default_action();
        r.sc.closed();
        write_later(&r.path, "menu_bar_icon = false\nhotkey = \"Cmd+Shift+\"\n");
        r.sc.opened();
        assert_eq!(r.tray.borrow().last(), Some(&true));
        assert!(!r.ctl.st.settings.get().menu_bar_icon, "the switch stays off");
        r.win.invoke_revert("hotkey".into());
        assert_eq!(r.tray.borrow().last(), Some(&false), "the shortcut works again: hidden again");
    }

    /// A hand-written empty Open Nōtrino with the icon off: nothing else opens the panel, so the icon stays and the
    /// shortcut row says why.
    #[test]
    fn an_empty_main_shortcut_in_the_file_keeps_the_icon() {
        let r = rig();
        write_later(&r.path, "menu_bar_icon = false\nhotkey = \"\"\n");
        r.sc.opened();
        assert_eq!(r.tray.borrow().last(), Some(&true));
        assert_eq!(row(&r.win, "hotkey").warn, "Open Nōtrino needs a shortcut");
    }

    /// The switch's refusal lasts only while Open Nōtrino is broken: fixed on its own row, the line goes.
    #[test]
    fn the_icon_refusal_goes_once_the_main_shortcut_works() {
        let r = rig();
        write_later(&r.path, "hotkey = \"\"\n");
        r.sc.opened();
        el(&r.win, "Show menu-bar icon").unwrap().invoke_accessible_default_action();
        assert_eq!(row(&r.win, "menu_bar_icon").warn, "The icon stays while the Open Nōtrino shortcut isn't working");
        r.win.invoke_revert("hotkey".into());
        let w = row(&r.win, "menu_bar_icon");
        assert_eq!((w.value.as_str(), w.warn.as_str()), ("true", ""));
    }

    #[test]
    fn a_fallback_shows_a_hidden_icon_for_the_session() {
        let r = rig_unavailable("/Volumes/Gone/Notes");
        el(&r.win, "Show menu-bar icon").unwrap().invoke_accessible_default_action();
        assert_eq!(r.tray.borrow().last(), Some(&true), "on a fallback folder the icon stays");
        assert!(!r.ctl.st.settings.get().menu_bar_icon, "the switch is stored off");
    }

    /// Choose… asks the picker, starting at the stored folder; the pick is stored (the running app keeps its folder) and
    /// the row offers a relaunch, which saves first. The pick leaves the folder as it was: an older version's `.jot`
    /// moves at the relaunch, not before.
    #[test]
    fn choosing_a_folder_stores_it_and_offers_a_relaunch() {
        use notrino_core::hidden;
        let r = rig();
        let new = tempfile::tempdir().unwrap();
        let p = new.path().to_path_buf();
        std::fs::create_dir(p.join(hidden::LEGACY_DIR)).unwrap();
        std::fs::write(p.join(hidden::LEGACY_DIR).join("draft.md"), "typing").unwrap();
        let p2 = p.clone();
        let running = r.ctl.st.store.root().to_path_buf();
        let asked = Rc::new(RefCell::new(None));
        let a2 = asked.clone();
        let n = Rc::new(Cell::new(0));
        let n2 = n.clone();
        r.sc.set_folder_picker(move |start, done| {
            *a2.borrow_mut() = Some(start);
            done(Some(p2.clone()))
        });
        r.sc.set_relaunch_hook(move || n2.set(n2.get() + 1));
        el(&r.win, "Notes folder: Choose…").unwrap().invoke_accessible_default_action();
        assert_eq!(asked.borrow().as_deref(), Some(r.launch_root.as_path()), "the picker starts at the stored folder");
        let w = row(&r.win, "root");
        assert_eq!(w.value, p.to_string_lossy());
        assert!(w.relaunch);
        let names = |p: &Path| std::fs::read_dir(p).unwrap().flatten().map(|e| e.file_name()).collect::<Vec<_>>();
        assert_eq!(names(&p), [hidden::LEGACY_DIR], "no .notrino made, and no write check left");
        assert_eq!(names(&p.join(hidden::LEGACY_DIR)), ["draft.md"], "nothing moved, and no write check left");
        assert_eq!(r.ctl.st.store.root(), running.as_path(), "the running app keeps its folder");
        el(&r.win, "Notes folder: Relaunch").unwrap().invoke_accessible_default_action();
        assert_eq!(n.get(), 1);
        assert!(notrino_core::Settings::load(&r.path).unwrap().root == p, "saved before the relaunch");
    }

    #[test]
    fn a_canceled_pick_changes_nothing_and_reveal_shows_the_stored_folder() {
        let r = rig();
        let seen = Rc::new(RefCell::new(None));
        let s2 = seen.clone();
        r.sc.set_reveal_hook(move |p| *s2.borrow_mut() = Some(p.to_path_buf()));
        el(&r.win, "Notes folder: Choose…").unwrap().invoke_accessible_default_action(); // the default picker answers None
        assert!(!r.store.dirty() && !row(&r.win, "root").relaunch);
        el(&r.win, "Notes folder: Reveal").unwrap().invoke_accessible_default_action();
        assert_eq!(seen.borrow().as_deref(), Some(r.launch_root.as_path()));
    }

    #[test]
    fn a_relaunch_waits_for_a_good_save() {
        let r = rig_at_unwritable_path();
        let new = tempfile::tempdir().unwrap();
        let p = new.path().to_path_buf();
        let n = Rc::new(Cell::new(0));
        let n2 = n.clone();
        r.sc.set_relaunch_hook(move || n2.set(n2.get() + 1));
        r.sc.set_folder_picker(move |_, done| done(Some(p.clone())));
        r.sc.action("root", "choose");
        r.sc.action("root", "relaunch");
        assert_eq!(n.get(), 0);
        assert_eq!(r.win.get_notice(), crate::settings::store::SAVE_FAILED);
    }

    /// A folder the app couldn't launch with (it can't make or write its hidden folder there: a read-only folder) is
    /// refused at the pick, so a relaunch can't leave the app unable to start. Run as root, the mode is not enforced: no
    /// check.
    #[cfg(unix)]
    #[test]
    fn a_folder_the_app_cannot_write_to_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let r = rig();
        let ro = tempfile::tempdir().unwrap();
        let p = ro.path().to_path_buf();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o555)).unwrap();
        let enforced = std::fs::write(p.join("probe"), "").is_err();
        let p2 = p.clone();
        r.sc.set_folder_picker(move |_, done| done(Some(p2.clone())));
        r.sc.action("root", "choose");
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        if !enforced {
            return;
        }
        let w = row(&r.win, "root");
        assert_eq!((w.value.as_str(), w.warn.as_str()), (r.launch_root.to_str().unwrap(), "Choose a folder Nōtrino can write to"));
        assert!(!r.store.dirty() && !w.relaunch);
    }

    /// A picked folder gone before the pick lands is the codec's refusal: nothing is kept and no relaunch is offered.
    #[test]
    fn a_folder_gone_before_the_pick_lands_is_refused() {
        let r = rig();
        let gone = tempfile::tempdir().unwrap().path().to_path_buf(); // removed as its `TempDir` drops
        r.sc.set_folder_picker(move |_, done| done(Some(gone.clone())));
        r.sc.action("root", "choose");
        let w = row(&r.win, "root");
        assert_eq!((w.value.as_str(), w.warn.as_str()), (r.launch_root.to_str().unwrap(), "Choose a folder that exists"));
        assert!(!r.store.dirty() && !w.relaunch);
    }

    /// After a fallback, the folder row keeps the configured folder, says which one is in use until it's back, and
    /// offers a relaunch (one tries the configured folder again). A refused pick says why first; the note returns when
    /// Settings next opens.
    #[test]
    fn a_fallback_says_so_on_the_folder_row() {
        let r = rig_unavailable("/Volumes/Gone/Notes");
        let w = row(&r.win, "root");
        assert_eq!(w.value, "/Volumes/Gone/Notes");
        assert!(w.warn.starts_with("/Volumes/Gone/Notes isn't available; using ") && w.warn.ends_with(" until it's back"), "{}", w.warn);
        assert!(w.relaunch);
        assert_eq!(row(&rig().win, "root").warn, "");
        r.win.invoke_setting_changed("root".into(), "/nope".into());
        assert_eq!(row(&r.win, "root").warn, "Choose a folder that exists", "a refusal shows first");
        r.sc.opened();
        assert!(row(&r.win, "root").warn.ends_with(" until it's back"));
    }

    /// Background work that keeps failing says so under the Log row, from the next time Settings opens; once it works
    /// again, the line goes.
    #[test]
    fn the_log_row_says_when_background_work_keeps_failing() {
        use crate::health::{Area, STREAK};
        let r = rig();
        assert_eq!(row(&r.win, "reveal_log").warn, "");
        (0..STREAK).for_each(|_| r.ctl.st.health.failed(Area::Index));
        r.sc.opened();
        assert_eq!(row(&r.win, "reveal_log").warn, "Search isn't up to date · Nōtrino keeps retrying");
        r.ctl.st.health.ok(Area::Index);
        r.sc.opened();
        assert_eq!(row(&r.win, "reveal_log").warn, "");
    }

    /// A folder picked after a fallback waits for a relaunch, and the fallback note goes; picking the unavailable
    /// folder again (it is back) brings the note back, still with a relaunch to open it. Picking the folder in use
    /// leaves neither: the app already runs there.
    #[test]
    fn a_pick_after_a_fallback_replaces_the_note_until_the_folder_is_picked_again() {
        let (wanted, new) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let r = rig_unavailable(wanted.path().to_str().unwrap());
        let running = r.ctl.st.store.root().to_path_buf();
        let picks = RefCell::new(vec![running.clone(), wanted.path().to_path_buf(), new.path().to_path_buf()]);
        r.sc.set_folder_picker(move |_, done| done(picks.borrow_mut().pop()));
        r.sc.action("root", "choose");
        let w = row(&r.win, "root");
        assert_eq!((w.value.as_str(), w.warn.as_str(), w.relaunch), (new.path().to_str().unwrap(), "", true));
        r.sc.action("root", "choose");
        let w = row(&r.win, "root");
        assert!(w.warn.ends_with(" until it's back") && w.relaunch, "{}", w.warn);
        r.sc.action("root", "choose");
        let w = row(&r.win, "root");
        assert_eq!((w.value.as_str(), w.warn.as_str(), w.relaunch), (running.to_str().unwrap(), "", false));
    }

    /// Reveal, the app's way: while the folder row says the stored folder isn't available it shows the folder in use;
    /// a folder picked since is shown as stored.
    #[test]
    fn reveal_shows_the_folder_in_use_while_the_stored_one_is_unavailable() {
        let r = rig_unavailable("/Volumes/Gone/Notes");
        let (seen, st) = (Rc::new(RefCell::new(None)), r.ctl.st.clone());
        let s2 = seen.clone();
        r.sc.set_reveal_hook(move |p| *s2.borrow_mut() = Some(reveal_target(&st, p)));
        r.sc.action("root", "reveal");
        assert_eq!(seen.borrow().as_deref(), Some(r.ctl.st.store.root()));
        let new = tempfile::tempdir().unwrap();
        pick(&r, new.path());
        r.sc.action("root", "reveal");
        assert_eq!(seen.borrow().as_deref(), Some(new.path()));
    }

    /// A left press and release at the center of `e`, through the window: what a real click there reaches (the topmost
    /// item under it), not necessarily `e`.
    fn click_at(w: &SettingsWindow, e: &i_slint_backend_testing::ElementHandle) {
        let (at, size) = (e.absolute_position(), e.size());
        let position = slint::LogicalPosition::new(at.x + size.width / 2.0, at.y + size.height / 2.0);
        let button = PointerEventButton::Left;
        for ev in [WindowEvent::PointerPressed { position, button }, WindowEvent::PointerReleased { position, button }] {
            w.window().dispatch_event(ev);
        }
    }

    #[test]
    fn sheets_read_as_the_copy_table_says() {
        assert_eq!(
            sheet_copy(&Sheet::ResetAll),
            ["Reset all settings?", "The notes folder and Launch at login stay as they are.", "Reset", "Cancel"].map(String::from)
        );
    }

    #[test]
    fn reset_all_asks_first_and_cancel_esc_or_a_close_changes_nothing() {
        let r = rig();
        r.win.invoke_setting_changed("precapture".into(), "false".into());
        let off = |r: &Rig| !r.ctl.st.settings.get().precapture;
        el(&r.win, "Reset…").unwrap().invoke_accessible_default_action();
        assert_eq!(r.sc.sheet(), Some(Sheet::ResetAll));
        assert_eq!(r.win.get_sheet_title(), "Reset all settings?");
        assert!(off(&r), "asking resets nothing");
        click_at(&r.win, &el(&r.win, "Capture as the panel opens").unwrap());
        assert!(off(&r), "the scrim takes clicks");
        el(&r.win, "Cancel").unwrap().invoke_accessible_default_action();
        assert_eq!((r.sc.sheet(), r.win.get_sheet_title().as_str()), (None, ""));
        assert!(off(&r));
        r.win.invoke_setting_changed("reset_all".into(), "".into());
        assert!(r.win.invoke_esc(), "Esc cancels the sheet and the window stays");
        assert_eq!(r.sc.sheet(), None);
        r.win.invoke_setting_changed("reset_all".into(), "".into());
        r.sc.closed();
        assert_eq!(r.sc.sheet(), None);
        assert!(off(&r));
        r.win.invoke_setting_changed("reset_all".into(), "".into());
        r.sc.opened();
        assert_eq!(r.sc.sheet(), None);
        r.sc.action("hotkey", "record");
        r.win.invoke_setting_changed("reset_all".into(), "".into());
        assert_eq!(r.sc.recording(), None, "asking ends a recording");
    }

    /// With the Reset sheet open, any other edit or verb drops it unanswered (a no): an edit of another row, a row's
    /// verb and a color editor's toggle each take the sheet down and reset nothing.
    #[test]
    fn another_edit_or_verb_drops_the_sheet_and_resets_nothing() {
        let r = rig();
        r.win.invoke_setting_changed("precapture".into(), "false".into());
        let gone = |r: &Rig, what: &str| {
            assert_eq!((r.sc.sheet(), r.win.get_sheet_title().as_str()), (None, ""), "{what}");
            assert!(!r.ctl.st.settings.get().precapture, "{what}: nothing reset");
        };
        let ask = |r: &Rig| {
            el(&r.win, "Reset…").unwrap().invoke_accessible_default_action();
            assert_eq!(r.sc.sheet(), Some(Sheet::ResetAll));
        };
        ask(&r);
        r.win.invoke_setting_changed("drafts_keep".into(), "5".into());
        gone(&r, "an edit");
        assert_eq!(r.ctl.st.settings.get().drafts_keep, 5, "the edit itself lands");
        ask(&r);
        r.sc.action("root", "reveal");
        gone(&r, "a verb");
        ask(&r);
        r.win.invoke_toggle_expand("color.accent".into());
        gone(&r, "a color editor's toggle");
        assert!(row(&r.win, "color.accent").expanded, "the toggle itself lands");
    }

    /// Asking closes an open color editor (its fields would sit under the scrim holding the keyboard). The open editor
    /// pushes "Reset…" past the rig's clip, so this asks through `setting-changed`, the button's own path.
    #[test]
    fn asking_closes_an_open_color_editor() {
        let r = rig();
        el(&r.win, "Accent color").unwrap().invoke_accessible_default_action();
        assert!(row(&r.win, "color.accent").expanded);
        r.win.invoke_setting_changed("reset_all".into(), "".into());
        assert_eq!(r.sc.sheet(), Some(Sheet::ResetAll));
        assert!(!row(&r.win, "color.accent").expanded);
    }

    /// A picker answering `p`, then Choose… on the folder row.
    fn pick(r: &Rig, p: &Path) {
        let p = p.to_path_buf();
        r.sc.set_folder_picker(move |_, done| done(Some(p.clone())));
        r.sc.action("root", "choose");
    }

    /// Choosing another notes folder asks nothing about the drafts, even with drafts kept and text being typed: they
    /// are this computer's, whichever folder is in use.
    #[test]
    fn a_folder_pick_asks_nothing_about_the_drafts() {
        let r = rig();
        let new = tempfile::tempdir().unwrap();
        r.ctl.st.drafts.push("one", None, notrino_core::drafts::DraftMode::New, None, None, &[], chrono::Local::now().fixed_offset()).unwrap();
        typed(r.panel.window(), "two");
        pick(&r, new.path());
        assert_eq!((r.sc.sheet(), r.win.get_sheet_title().as_str()), (None, ""));
        assert!(row(&r.win, "root").relaunch);
        assert_eq!(r.ctl.st.drafts.count().unwrap(), 1, "nothing moved or written");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn confirming_reset_all_resets_both_shortcuts_and_spares_the_folder_and_the_login_item() {
        let r = rig();
        let new = tempfile::tempdir().unwrap();
        let p = new.path().to_path_buf();
        let p2 = p.clone();
        r.sc.set_folder_picker(move |_, done| done(Some(p2.clone())));
        r.sc.action("root", "choose");
        r.win.invoke_setting_changed("hotkey".into(), "Ctrl+Alt+KeyJ".into());
        r.win.invoke_setting_changed("hotkey_screenshot".into(), "Alt+KeyS".into());
        el(&r.win, "Launch at login").unwrap().invoke_accessible_default_action();
        el(&r.win, "Palette: Slate").unwrap().invoke_accessible_default_action();
        el(&r.win, "Editing: Light").unwrap().invoke_accessible_default_action();
        r.keys.borrow_mut().clear();
        // With the edits above, "Reset…" sits past the rig's clip: ask through `setting-changed`, the button's
        // own path.
        r.win.invoke_setting_changed("reset_all".into(), "".into());
        el(&r.win, "Reset").unwrap().invoke_accessible_default_action();
        let s = r.ctl.st.settings.get();
        assert_eq!(s, notrino_core::Settings { root: p, ..Default::default() });
        assert_eq!(*r.login.borrow(), LoginState::On);
        let k = r.keys.borrow();
        assert!(
            k.contains(&"+CmdOrCtrl+Shift+Space".to_string()) && k.contains(&"-Ctrl+Alt+KeyJ".to_string()) && k.contains(&"-Alt+KeyS".to_string()),
            "{k:?}"
        );
        assert_eq!(r.sc.sheet(), None);
        assert!(row(&r.win, "root").relaunch);
        assert_eq!(row(&r.win, "appearance.editing").value, "dark", "the edit slot follows the mode showing");
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(SAVE_DEBOUNCE_MS + 20));
        assert_eq!(notrino_core::Settings::load(&r.path).unwrap(), s, "one save");
    }

    /// A key press as the window's filter hands it to the recorder.
    fn rk(key: Option<&'static str>, mods: Mods) -> RecKey {
        RecKey { key, mods }
    }

    #[test]
    fn recording_takes_the_next_chord_and_brings_the_hotkeys_back() {
        let r = rig();
        r.keys.borrow_mut().clear();
        el(&r.win, "Open Nōtrino").unwrap().invoke_accessible_default_action();
        assert_eq!(r.sc.recording().as_deref(), Some("hotkey"));
        assert!(row(&r.win, "hotkey").recording);
        assert_eq!(el(&r.win, "Open Nōtrino").unwrap().accessible_value().as_deref(), Some("Type a shortcut…"));
        assert_eq!(*r.keys.borrow(), ["-CmdOrCtrl+Shift+Space"], "nothing global fires while recording");
        assert!(r.sc.key(rk(None, Mods { cmd: true, ..Default::default() })), "a modifier alone waits");
        assert!(r.sc.recording().is_some());
        assert!(r.sc.key(rk(Some("KeyJ"), Mods { alt: true, ..Default::default() })));
        assert_eq!(r.sc.recording(), None);
        assert_eq!(r.ctl.st.settings.get().hotkey, "Alt+KeyJ");
        assert_eq!(*r.keys.borrow(), ["-CmdOrCtrl+Shift+Space", "+CmdOrCtrl+Shift+Space", "+Alt+KeyJ", "-CmdOrCtrl+Shift+Space"]);
    }

    #[test]
    fn esc_cancels_and_delete_clears_only_the_screenshot_shortcut() {
        let r = rig();
        r.win.invoke_setting_changed("hotkey_screenshot".into(), "Alt+KeyS".into());
        let none = Mods::default();
        r.sc.action("hotkey", "record");
        r.sc.key(rk(Some("Escape"), none));
        assert_eq!(r.sc.recording(), None);
        r.sc.action("hotkey", "record");
        r.sc.key(rk(Some("Backspace"), none));
        assert_eq!((r.sc.recording(), r.ctl.st.settings.get().hotkey.as_str()), (None, "CmdOrCtrl+Shift+Space"), "the main shortcut is never cleared");
        r.sc.action("hotkey_screenshot", "record");
        r.sc.key(rk(Some("Delete"), none));
        assert_eq!(r.ctl.st.settings.get().hotkey_screenshot, "");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_reserved_chord_ends_recording_and_says_why() {
        let r = rig();
        r.sc.action("hotkey", "record");
        r.sc.key(rk(Some("Space"), Mods { cmd: true, ..Default::default() }));
        assert_eq!(r.sc.recording(), None);
        assert_eq!(row(&r.win, "hotkey").warn, "⌘Space is reserved for Spotlight");
        assert_eq!(r.ctl.st.settings.get().hotkey, "CmdOrCtrl+Shift+Space");
        assert_eq!(r.keys.borrow().last().unwrap(), "+CmdOrCtrl+Shift+Space");
    }

    #[test]
    fn closing_focus_loss_or_another_edit_ends_recording() {
        use slint::winit_030::winit::event::WindowEvent; // winit's, not Slint's
        let r = rig();
        let live = |r: &Rig| r.keys.borrow().last().cloned().unwrap();
        r.sc.action("hotkey", "record");
        r.sc.closed();
        assert_eq!((r.sc.recording(), live(&r)), (None, "+CmdOrCtrl+Shift+Space".into()));
        r.sc.action("hotkey", "record");
        r.sc.winit_event(&WindowEvent::Focused(false));
        assert_eq!(live(&r), "+CmdOrCtrl+Shift+Space"); // the focus-loss path
        r.sc.action("hotkey", "record");
        el(&r.win, "Capture as the panel opens").unwrap().invoke_accessible_default_action();
        assert_eq!(r.sc.recording(), None);
        r.sc.action("hotkey", "record");
        assert!(r.win.invoke_esc());
        assert_eq!(r.sc.recording(), None);
        r.sc.action("hotkey", "record");
        r.sc.action("hotkey_screenshot", "record");
        assert_eq!(r.sc.recording().as_deref(), Some("hotkey_screenshot"));
        let tail: Vec<String> = r.keys.borrow().iter().rev().take(3).rev().cloned().collect();
        assert_eq!(tail, ["-CmdOrCtrl+Shift+Space", "+CmdOrCtrl+Shift+Space", "-CmdOrCtrl+Shift+Space"], "the switch resumed, then suspended once");
        r.sc.stop_recording();
        assert_eq!(live(&r), "+CmdOrCtrl+Shift+Space");
    }

    /// A row being recorded offers neither Clear nor Revert, and its field's click stops the recording.
    #[test]
    fn recording_hides_clear_and_revert_and_a_click_stops_it() {
        let r = rig();
        r.win.invoke_setting_changed("hotkey_screenshot".into(), "Alt+KeyS".into());
        r.win.invoke_setting_changed("hotkey".into(), "Alt+KeyJ".into());
        let open = ("hotkey", "Open Nōtrino", "Revert Open Nōtrino");
        let shot = ("hotkey_screenshot", "Open with screenshot", "Clear Open with screenshot");
        for (id, label, button) in [open, shot] {
            el(&r.win, label).unwrap().invoke_accessible_default_action();
            assert_eq!(r.sc.recording().as_deref(), Some(id));
            assert!(el(&r.win, button).is_none(), "{button} hidden while recording");
            el(&r.win, label).unwrap().invoke_accessible_default_action();
            assert_eq!(r.sc.recording(), None);
            assert!(el(&r.win, button).is_some(), "{button} back");
        }
    }

    #[test]
    fn keys_pass_through_when_not_recording() {
        let r = rig();
        assert!(!r.sc.key(rk(Some("Escape"), Mods::default())));
    }

    /// The window's filter lets modifier and focus changes through to Slint, recording or not; only focus loss ends a
    /// recording.
    #[test]
    fn the_filter_passes_modifier_and_focus_changes_through() {
        use slint::winit_030::winit::{event::WindowEvent, keyboard::ModifiersState};
        use slint::winit_030::EventResult;
        let r = rig();
        r.sc.action("hotkey", "record");
        assert_eq!(r.sc.winit_event(&WindowEvent::ModifiersChanged(ModifiersState::ALT.into())), EventResult::Propagate);
        assert_eq!(r.sc.recording().as_deref(), Some("hotkey"));
        assert_eq!(r.sc.winit_event(&WindowEvent::Focused(false)), EventResult::Propagate);
        assert_eq!(r.sc.recording(), None);
    }

    /// Garbage typed into a color field is refused: the field shows the stored color again and nothing is saved.
    #[test]
    fn garbage_typed_into_the_hex_field_is_refused() {
        let r = rig();
        el(&r.win, "Accent color").unwrap().invoke_accessible_default_action();
        let hex = el(&r.win, "Accent hex").unwrap();
        hex.mock_single_click(PointerEventButton::Left);
        hex.set_accessible_value("zzz");
        chord(r.win.window(), &[], Key::Return);
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(SAVE_DEBOUNCE_MS + 20));
        assert_eq!(hex.accessible_value().as_deref(), Some("#adb9c5"));
        assert!(!r.store.dirty() && !r.path.exists());
    }

    /// The About card, by its element id (none while it is out of view).
    fn about_card(w: &SettingsWindow) -> Option<ElementHandle> {
        ElementHandle::find_by_element_id(w, "SettingsWindow::about-card").next()
    }

    /// "Version {version}": the crate's version as the window shows it.
    fn version_line() -> String {
        format!("Version {}", env!("CARGO_PKG_VERSION"))
    }

    /// The accessibility nodes labeled `label` in window `w` (a `none` role is not one, whatever its label).
    fn spoken(w: &impl ComponentHandle, label: &str) -> Vec<ElementHandle> {
        ElementHandle::find_by_accessible_label(w, label).filter(|e| e.accessible_role() != Some(AccessibleRole::None)).collect()
    }

    /// Inside the 150 px index column.
    fn in_sidebar(e: &ElementHandle) -> bool {
        e.absolute_position().x + e.size().width <= 150.0
    }

    fn top(e: &ElementHandle) -> f32 {
        e.absolute_position().y
    }

    fn bottom(e: &ElementHandle) -> f32 {
        e.absolute_position().y + e.size().height
    }

    /// The sidebar's foot: the subdued wordmark (an image labeled "Nōtrino", 84 px wide) over the version, 16 px above
    /// the sidebar's bottom. They are the window's only "Nōtrino" and version nodes (the About card's are decorative),
    /// so VoiceOver says them once. A window too short for both keeps the foot below the index (clipped, never drawn
    /// over it).
    #[test]
    fn the_sidebar_shows_the_wordmark_and_version() {
        let r = rig();
        r.sc.ledger.scroll_to(r.win.get_content_h()); // the About card in view too
        assert!(about_card(&r.win).is_some());
        let marks = spoken(&r.win, "Nōtrino");
        assert_eq!(marks.len(), 1, "one wordmark in the window");
        let versions = spoken(&r.win, &version_line());
        assert_eq!(versions.len(), 1, "one version line in the window");
        let (mark, version) = (&marks[0], &versions[0]);
        assert!(in_sidebar(mark) && in_sidebar(version), "both at the sidebar's foot");
        assert_eq!(mark.accessible_role(), Some(AccessibleRole::Image));
        assert!((mark.size().width - 84.0).abs() < 0.5, "84 px wide: {}", mark.size().width);
        let last = el(&r.win, "Jump to About").unwrap();
        assert!(top(mark) >= bottom(&last), "below the index");
        assert!(top(version) >= bottom(mark) - 0.5, "the version under the wordmark");
        let h = r.win.window().size().to_logical(1.0).height;
        assert!((bottom(version) - (h - 16.0)).abs() < 0.5, "16 px above the bottom: {} in {h}", bottom(version));
        // Six index items end 212 px down: the foot's top just fits under them, the rest is clipped.
        r.win.window().set_size(slint::LogicalSize::new(860.0, 240.0));
        let last = el(&r.win, "Jump to About").unwrap();
        let mark = spoken(&r.win, "Nōtrino").into_iter().next().expect("the foot, its top still in view");
        assert!(top(&mark) >= bottom(&last), "a short window keeps the foot below the index: {} < {}", top(&mark), bottom(&last));
    }

    /// The part of window `w`'s About card with element id `name` (`AboutCard::<name>`), if in view.
    fn part(w: &impl ComponentHandle, name: &str) -> Option<ElementHandle> {
        ElementHandle::find_by_element_id(w, &format!("AboutCard::{name}")).next()
    }

    /// `e` lies within `card` (half a pixel's leeway).
    fn within(e: &ElementHandle, card: &ElementHandle) -> bool {
        let (p, c) = (e.absolute_position(), card.absolute_position());
        p.x >= c.x - 0.5 && p.x + e.size().width <= c.x + card.size().width + 0.5 && top(e) >= top(card) - 0.5 && bottom(e) <= bottom(card) + 0.5
    }

    /// The accessibility nodes labeled `label` inside the About card.
    fn spoken_in_card(w: &SettingsWindow, label: &str) -> Vec<ElementHandle> {
        let card = about_card(w).expect("the About card in view");
        spoken(w, label).into_iter().filter(|e| within(e, &card)).collect()
    }

    /// The rig, its Ledger scrolled to the end: the About card in view.
    fn rig_at_about() -> Rig {
        let r = rig();
        r.sc.ledger.scroll_to(r.win.get_content_h());
        r
    }

    /// A fresh open (`opened`) puts the Ledger at its top with the first section marked, wherever the last close left it.
    #[test]
    fn a_fresh_open_starts_at_the_top() {
        use crate::settings::registry::groups;
        let r = rig();
        r.win.window().set_size(slint::LogicalSize::new(860.0, 600.0));
        let l = r.sc.ledger.layout();
        r.sc.ledger.scroll_to(r.win.get_content_h());
        r.win.set_index_pick(l.sections.len() as i32 - 1);
        assert!(r.win.get_ledger_scroll() > 0.0);
        r.sc.closed();
        r.sc.opened();
        assert_eq!((r.win.get_ledger_scroll(), r.win.get_index_pick()), (0.0, -1));
        let first = groups()[l.sections[0].group].title;
        assert_eq!(el(&r.win, &format!("Jump to {first}")).unwrap().accessible_checked(), Some(true));
    }

    /// After Advanced, About is a section of its own: an index item ("Jump to About"), a header like every section's
    /// (pinned, "About" with its icon and description), then a card like the groups' that fits its content, 16 px
    /// padding with `ABOUT_SLACK` to spare at most. The jump lands its header at the top, or the view at the bottom. The
    /// card's wordmark (168 px wide) and version are centered and decorative (the sidebar's foot says them, once). It
    /// has no rows: its one setting is the card's switch.
    #[test]
    fn about_is_its_own_section_after_advanced() {
        use crate::settings::ledger::{ABOUT_SLACK, HEADER_H, SECTION_GAP};
        use crate::settings::registry::{groups, visible, Group};
        let r = rig();
        r.win.window().set_size(slint::LogicalSize::new(860.0, 600.0));
        let l = r.sc.ledger.layout();
        let n = l.sections.len();
        assert_eq!((n, r.win.get_sections().row_count()), (groups().len(), groups().len()), "every group has a section");
        let (advanced, about) = (&l.sections[n - 2], &l.sections[n - 1]);
        assert_eq!((groups()[advanced.group].group, groups()[about.group].group), (Group::Advanced, Group::About));
        let g = &groups()[about.group];
        assert_eq!((g.title, g.description), ("About", "Version, build and where Nōtrino keeps its files."));
        assert_eq!(about.y, advanced.y + advanced.h + SECTION_GAP);
        assert_eq!((l.about_y, l.content_h), (about.y, about.y + about.h), "About ends the Ledger");
        assert_eq!(r.win.get_rows().row_count(), visible().count(), "no rows of its own");
        assert!(about_card(&r.win).is_none(), "out of view at the top");
        el(&r.win, "Jump to About").expect("its index item").invoke_accessible_default_action();
        let (scroll, view_h) = (r.win.get_ledger_scroll(), r.win.get_ledger_view_h());
        assert_eq!(scroll, about.y.min(l.content_h - view_h), "its header at the top, or the view at the bottom");
        assert_eq!(el(&r.win, "Jump to About").unwrap().accessible_checked(), Some(true), "marked in the index");
        let header = el(&r.win, "About section").expect("About's header");
        assert!(top(&header) >= about.y - scroll - 0.5 && bottom(&header) <= about.y + HEADER_H - scroll + 0.5);
        let card = about_card(&r.win).expect("the About card");
        assert!((top(&card) - (about.y + HEADER_H - scroll)).abs() < 0.5, "the card under its header");
        assert!((bottom(&card) - (l.content_h - scroll)).abs() < 0.5, "the card ends the Ledger");
        let (mark, version) = (part(&r.win, "about-mark").expect("the card's wordmark"), part(&r.win, "about-version").expect("the card's version"));
        for e in [&mark, &version] {
            assert_eq!(e.accessible_role(), Some(AccessibleRole::None), "{:?} is decorative", e.id());
        }
        assert!(mark.accessible_label().unwrap_or_default().is_empty(), "the card's wordmark has no label");
        let (names, versions) = (spoken(&r.win, "Nōtrino"), spoken(&r.win, &version_line()));
        assert_eq!((names.len(), versions.len()), (1, 1), "the name and the version are read once");
        assert!(in_sidebar(&names[0]) && in_sidebar(&versions[0]), "at the sidebar's foot");
        assert!((mark.size().width - 168.0).abs() < 0.5, "168 px wide: {}", mark.size().width);
        let mid = |e: &ElementHandle| e.absolute_position().x + e.size().width / 2.0;
        for e in [&mark, &version] {
            assert!((mid(e) - mid(&card)).abs() < 0.5, "{:?} is centered", e.id());
        }
        assert!(bottom(&mark) <= top(&version) + 0.5, "wordmark, version");
        let last = part(&r.win, "about-slint").expect("AboutSlint, the card's last part");
        let (above, below) = (top(&mark) - top(&card), bottom(&card) - bottom(&last));
        assert!((above - 16.0).abs() < 0.5, "16 px above the content: {above}");
        assert!(below >= 16.0 - 0.5 && below - 16.0 <= ABOUT_SLACK, "the content fits the card, ABOUT_SLACK to spare at most: {below} below");
        for p in card.query_descendants().find_all() {
            assert!(within(&p, &card), "{:?} {:?} spills out of the card", p.id(), p.accessible_label());
        }
    }

    /// The card reads the build ("Build <hash>[+] · <Mon D, YYYY>", from `build.rs`), the system, and where Nōtrino keeps
    /// things, each a label over its path: the notes folder, the index and picture cache (the folder of the index
    /// file), the drafts (the hidden folder in use) and the log file, home abbreviated to `~`. A long path keeps its
    /// two ends around a `…` and is read in full. Each line is read once; nothing spills out of the card.
    #[test]
    fn the_about_card_shows_build_system_and_locations() {
        use crate::settings::about::tests::is_build_line;
        use crate::settings::about::{abbreviate, elide_middle, system_line, Build, PATH_CHARS};
        let r = rig_at_about();
        let info = crate::app::about_info(&r.ctl.st);
        assert_eq!(info.build, Build::stamped());
        assert!(is_build_line(&info.build.line()), "{}", info.build.line());
        let os = crate::platform::os_info();
        assert_eq!(info.system, system_line(os.name, &os.version, os.arch));
        for line in [info.build.line(), info.system.clone()] {
            assert_eq!(spoken_in_card(&r.win, &line).len(), 1, "{line} is read");
        }
        let st = &r.ctl.st;
        let want = [
            ("Notes folder", st.store.root().to_path_buf()),
            ("Index and picture cache", st.index_path.as_deref().and_then(Path::parent).expect("an index file").to_path_buf()),
            ("Drafts", st.drafts_dir()),
            ("Log file", crate::logfile::current_file()),
        ];
        let places: Vec<_> = info.places.iter().map(|p| (p.label, p.path.clone())).collect();
        assert_eq!(places, want);
        let shown: Vec<crate::AboutPlace> = r.win.get_about().places.iter().collect();
        assert_eq!(shown.len(), 4);
        let home = notrino_core::places::home_dir();
        for ((label, path), s) in want.iter().zip(&shown) {
            let full = abbreviate(path, home.as_deref());
            assert_eq!((s.label.as_str(), s.full.as_str(), s.path.as_str()), (*label, full.as_str(), elide_middle(&full, PATH_CHARS).as_str()));
            let (l, p) = (spoken_in_card(&r.win, label), spoken_in_card(&r.win, &full));
            assert_eq!((l.len(), p.len()), (1, 1), "{label}: its label and its path are read, once");
            assert!(top(&l[0]) < top(&p[0]) && (l[0].absolute_position().x - p[0].absolute_position().x).abs() < 0.5, "{label}: over its path");
        }
        assert!(shown[3].full.starts_with('~'), "the log is under home: {}", shown[3].full);
        // The index's folder is deep in the notes folder here (a temp dir, long on macOS and Windows).
        if shown[1].full.chars().count() > PATH_CHARS {
            assert!(shown[1].path.contains('…') && shown[1].path.chars().count() == PATH_CHARS, "a long path keeps its ends: {}", shown[1].path);
        }
        let labels: Vec<f32> = want.iter().map(|(l, _)| spoken_in_card(&r.win, l)[0].absolute_position().x).collect();
        assert!(labels.windows(2).all(|w| (w[0] - w[1]).abs() < 0.5), "left-aligned: {labels:?}");
        // Each row's two lines fit its stride (36 px at least, measured in the platform's font) with 8 px to spare.
        for pair in want.windows(2) {
            let (label, next) = (&spoken_in_card(&r.win, pair[0].0)[0], &spoken_in_card(&r.win, pair[1].0)[0]);
            let path = &spoken_in_card(&r.win, &abbreviate(&pair[0].1, home.as_deref()))[0];
            let (stride, lines) = (top(next) - top(label), bottom(path) - top(label));
            assert!(stride >= 36.0 - 0.5 && lines + 8.0 <= stride + 0.5, "{}: {lines} px of lines in a {stride} px stride", pair[0].0);
        }
        let card = about_card(&r.win).unwrap();
        for p in card.query_descendants().find_all() {
            assert!(within(&p, &card), "{:?} {:?} spills out of the card", p.id(), p.accessible_label());
        }
    }

    /// Each place's "Show in Finder" ("Show in Explorer" on Windows) hands its path to the locate hook (the app's shows
    /// it in the file manager: a file selected, a folder opened).
    #[test]
    fn show_in_finder_reveals_each_location() {
        use crate::settings::about::SHOW_IN;
        let r = rig_at_about();
        assert_eq!(SHOW_IN, if cfg!(windows) { "Show in Explorer" } else { "Show in Finder" });
        let seen = Rc::new(RefCell::new(Vec::new()));
        let s2 = seen.clone();
        r.sc.set_locate_hook(move |p| s2.borrow_mut().push(p.to_path_buf()));
        let info = crate::app::about_info(&r.ctl.st);
        for p in &info.places {
            let b = spoken_in_card(&r.win, &format!("{}: {SHOW_IN}", p.label));
            assert_eq!(b.len(), 1, "{}'s button", p.label);
            assert_eq!(b[0].accessible_role(), Some(AccessibleRole::Button));
            b[0].invoke_accessible_default_action();
        }
        assert_eq!(*seen.borrow(), info.places.iter().map(|p| p.path.clone()).collect::<Vec<_>>());
    }

    /// Copy Info puts the block on the clipboard (through the copy hook): the version and build, the system, then each
    /// place's `label: full path`. "Copied" shows beside the button for a success notice's time (`Notice::lasts`).
    #[test]
    fn copy_info_copies_the_block() {
        use crate::error::{Notice, SUCCESS_MS};
        use crate::settings::about::COPIED;
        let r = rig_at_about();
        let copied = Rc::new(RefCell::new(Vec::new()));
        let c2 = copied.clone();
        r.sc.set_copy_hook(move |t| c2.borrow_mut().push(t.to_string()));
        let info = crate::app::about_info(&r.ctl.st);
        assert!(spoken_in_card(&r.win, COPIED).is_empty());
        let button = spoken_in_card(&r.win, "Copy Info");
        assert_eq!(button.len(), 1);
        button[0].invoke_accessible_default_action();
        assert_eq!(*copied.borrow(), [info.copy_text()]);
        let text = copied.borrow()[0].clone();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], format!("Nōtrino {} (build {}, {})", env!("CARGO_PKG_VERSION"), info.build.commit(), info.build.day()));
        assert_eq!(lines[1], info.system);
        let places: Vec<String> = info.places.iter().map(|p| format!("{}: {}", p.label, p.path.display())).collect();
        assert_eq!(lines[2..6], places[..]);
        assert!(places[0].ends_with(&r.ctl.st.store.root().display().to_string()), "full paths: {}", places[0]);
        assert_eq!(spoken_in_card(&r.win, COPIED).len(), 1, "Copied shows");
        assert_eq!(Notice::Success(COPIED.into()).lasts(), Some(Duration::from_millis(SUCCESS_MS)));
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(SUCCESS_MS - 100));
        assert_eq!(spoken_in_card(&r.win, COPIED).len(), 1, "for a success notice's time");
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(200));
        assert!(spoken_in_card(&r.win, COPIED).is_empty(), "then it goes");
    }

    /// Slint's "Made with Slint" (`AboutSlint`), as its license asks of an About screen, ends the card: centered, its
    /// logo at half its own size (128 by 48.5 px, plus padding) and unsquashed, over the version line in this platform's
    /// font at its own 10 px, with its 12 px padding under it, so nothing is cut.
    #[test]
    fn about_slint_is_in_the_about_card() {
        let r = rig_at_about();
        let card = about_card(&r.win).unwrap();
        let slint = part(&r.win, "about-slint").expect("AboutSlint");
        assert!(within(&slint, &card));
        let mid = |e: &ElementHandle| e.absolute_position().x + e.size().width / 2.0;
        assert!((mid(&slint) - mid(&card)).abs() < 0.5, "centered");
        let logo = spoken_in_card(&r.win, "#MadeWithSlint");
        assert_eq!(logo.len(), 1, "its logo");
        assert!(within(&logo[0], &slint));
        let (w, h) = (logo[0].size().width, logo[0].size().height);
        assert!((w - 128.0).abs() < 0.5 && (h - 48.5).abs() < 0.5, "half its own size: {:?}", logo[0].size());
        assert!((w / h - 256.0 / 97.0).abs() < 0.01, "unsquashed: {:?}", logo[0].size());
        assert!((slint.size().width - (128.0 + 24.0)).abs() < 0.5, "the logo's width plus padding: {:?}", slint.size());
        let line = spoken_in_card(&r.win, "Version 1.18.1\nhttps://slint.dev/");
        assert_eq!(line.len(), 1, "its version line");
        assert!(within(&line[0], &slint) && top(&line[0]) >= bottom(&logo[0]) - 0.5, "under the logo, inside the widget");
        let (pad_top, pad_bottom) = (top(&logo[0]) - top(&slint), bottom(&slint) - bottom(&line[0]));
        assert!((pad_top - 12.0).abs() < 0.5 && (pad_bottom - 12.0).abs() < 0.5, "sized to fit, in this font: {pad_top} above, {pad_bottom} below");
        let copy = spoken_in_card(&r.win, "Copy Info");
        assert!(top(&slint) >= bottom(&copy[0]) - 0.5, "after Copy Info, at the end");
    }

    /// The project's page (`CARGO_PKG_REPOSITORY`, unset until the repository is public) shows no row while it is
    /// empty, nor for anything but an `https://` URL.
    #[test]
    fn the_project_link_hides_while_unset() {
        use crate::settings::about::{AboutInfo, LINK_LABEL};
        let r = rig_at_about();
        let info = crate::app::about_info(&r.ctl.st);
        assert_eq!(info.repository, env!("CARGO_PKG_REPOSITORY"));
        for repo in ["", "http://github.com/example/notrino", "file:///etc"] {
            r.sc.set_about(AboutInfo { repository: repo.into(), ..info.clone() });
            r.sc.ledger.scroll_to(r.win.get_content_h());
            assert_eq!(r.win.get_about().link, "", "{repo:?}");
            assert!(spoken_in_card(&r.win, LINK_LABEL).is_empty(), "{repo:?}: no row");
        }
    }

    /// Once the repository is set, the card shows a "GitHub" row (its label from `LINK_LABEL`) with its URL (without
    /// `https://`) as a link, a button to assistive tech as a `TextButton` is; pressing it hands the full URL to the
    /// open-URL hook (the app's: the default browser), and Copy Info names it. The card grows by the row.
    #[test]
    fn the_project_link_opens_in_the_browser() {
        use crate::settings::about::{AboutInfo, LINK_LABEL};
        let r = rig();
        r.sc.set_about(AboutInfo { repository: String::new(), ..crate::app::about_info(&r.ctl.st) });
        let before = r.sc.ledger.layout().content_h;
        let url = "https://github.com/example/notrino";
        r.sc.set_about(AboutInfo { repository: url.into(), ..crate::app::about_info(&r.ctl.st) });
        assert!(r.sc.ledger.layout().content_h > before, "the card grows by the row");
        r.sc.ledger.scroll_to(r.win.get_content_h());
        let (opened, copied) = (Rc::new(RefCell::new(Vec::new())), Rc::new(RefCell::new(Vec::new())));
        let (o2, c2) = (opened.clone(), copied.clone());
        r.sc.set_open_url_hook(move |u| o2.borrow_mut().push(u.to_string()));
        r.sc.set_copy_hook(move |t| c2.borrow_mut().push(t.to_string()));
        assert_eq!(r.win.get_about().link_label, LINK_LABEL);
        assert_eq!(spoken_in_card(&r.win, LINK_LABEL).len(), 1, "its label");
        let link = spoken_in_card(&r.win, "github.com/example/notrino");
        assert_eq!(link.len(), 1, "its URL, read once (as the button's name, not again as text)");
        assert_eq!(link[0].accessible_role(), Some(AccessibleRole::Button), "pressed like a TextButton");
        link[0].invoke_accessible_default_action();
        assert_eq!(*opened.borrow(), [url]);
        spoken_in_card(&r.win, "Copy Info")[0].invoke_accessible_default_action();
        assert!(copied.borrow()[0].ends_with(&format!("\nGitHub: {url}\n")), "{}", copied.borrow()[0]);
        let card = about_card(&r.win).unwrap();
        for p in card.query_descendants().find_all() {
            assert!(within(&p, &card), "{:?} {:?} spills out of the card", p.id(), p.accessible_label());
        }
    }

    /// The repository this crate declares (`CARGO_PKG_REPOSITORY`) is an `https://` URL, so the card shows its link.
    #[test]
    fn the_declared_repository_shows_the_project_link() {
        use crate::settings::about::LINK_LABEL;
        let r = rig_at_about();
        let info = crate::app::about_info(&r.ctl.st);
        assert_eq!(info.link(), Some("https://github.com/glarue/notrino"));
        r.sc.set_about(info);
        r.sc.ledger.scroll_to(r.win.get_content_h());
        assert_eq!(spoken_in_card(&r.win, LINK_LABEL).len(), 1, "its row");
    }

    /// The brand images follow the polarity of the tokens the window wears (as the std widgets' color scheme does): the
    /// Editing slot's, and a background that flips it.
    #[test]
    fn the_wordmark_follows_the_window_polarity() {
        use slint::language::ColorScheme;
        let r = rig();
        let dark = |r: &Rig| {
            let d = r.win.get_brand_dark();
            assert_eq!(d, r.win.global::<crate::Palette>().get_color_scheme() == ColorScheme::Dark, "with the color scheme");
            d
        };
        assert!(dark(&r));
        el(&r.win, "Editing: Light").unwrap().invoke_accessible_default_action();
        assert!(!dark(&r));
        r.win.invoke_setting_changed("color.bg".into(), "#1a1b1b".into());
        assert!(dark(&r), "a dark background in the Light set");
        el(&r.win, "Editing: Dark").unwrap().invoke_accessible_default_action();
        assert!(dark(&r));
        r.win.invoke_setting_changed("color.bg".into(), "#ffffff".into());
        assert!(!dark(&r), "a white background in the Dark set");
    }

    /// The rig with an About window attached to its `SettingsCtl`.
    fn rig_with_about_window() -> (Rig, crate::AboutWindow) {
        let r = rig();
        let about = crate::AboutWindow::new().unwrap();
        r.sc.attach_about_window(&about);
        (r, about)
    }

    /// The rig with an About window and an `UpdateCtl` wired to both windows as the app wires it
    /// (`app::connect_updates`): over a `FakeBackend` answering `checks`, where Nōtrino can replace itself, with the
    /// setting as the store has it. Not started: nothing checks on its own.
    fn rig_with_updates(checks: Vec<Result<Option<String>, String>>) -> (Rig, crate::AboutWindow, Rc<UpdateCtl>, Arc<FakeBackend>) {
        let (r, about) = rig_with_about_window();
        let fake = FakeBackend::new(checks);
        let record = r._sd.path().join(crate::update::record::FILE);
        let u = UpdateCtl::new(Some(fake.clone()), Placement::Writable, record, r.ctl.st.settings.get().check_updates, env!("CARGO_PKG_VERSION"), crate::slint_loop::ui());
        crate::app::connect_updates(&u, &r.sc);
        (r, about, u, fake)
    }

    /// The About window's card shows the updater's status line and the button that fits it: in Idle, Check for Updates
    /// alone, which checks; while it checks, the line and no button; then when it checked, and the button again. The
    /// Settings window's card shows the same.
    #[test]
    fn the_about_window_shows_the_update_status_and_its_action() {
        let (r, about, u, fake) = rig_with_updates(vec![Ok(None)]);
        about.show().unwrap();
        assert_eq!((about.get_update_line().as_str(), about.get_update_action().as_str()), ("", "Check for Updates"));
        let card = ElementHandle::find_by_element_id(&about, "AboutWindow::card").next().expect("its card");
        let button = spoken(&about, "Check for Updates");
        assert_eq!(button.len(), 1, "its button");
        assert!(within(&button[0], &card));
        assert_eq!(button[0].accessible_role(), Some(AccessibleRole::Button));
        button[0].invoke_accessible_default_action();
        assert_eq!(u.status(), Status::Checking);
        assert_eq!(spoken(&about, "Checking for updates…").len(), 1, "the line");
        assert!(spoken(&about, "Check for Updates").is_empty(), "no button while it checks");
        u.settle();
        assert_eq!(fake.calls(), ["check"]);
        let line = status_line(&u.status());
        assert!(line.starts_with("Up to date · checked at "), "{line}");
        assert_eq!(spoken(&about, &line).len(), 1);
        assert_eq!(spoken(&about, "Check for Updates").len(), 1);
        assert_eq!((r.win.get_update_line(), r.win.get_update_action()), (about.get_update_line(), about.get_update_action()));
        for p in card.query_descendants().find_all() {
            assert!(within(&p, &card), "{:?} {:?} spills out of the card", p.id(), p.accessible_label());
        }
    }

    /// Paused on the disk image, the card offers Move to Applications; a move that fails says why in the card's line,
    /// in both windows, and still offers the move.
    #[test]
    fn the_about_card_says_why_a_move_failed() {
        use crate::update::mover::fakes::{FakeOps, ON_DMG};
        let (r, about) = rig_with_about_window();
        let record = r._sd.path().join(crate::update::record::FILE);
        let u = UpdateCtl::new(Some(FakeBackend::new(Vec::new())), Placement::DiskImage, record, false, env!("CARGO_PKG_VERSION"), crate::slint_loop::ui());
        let ops = Rc::new(FakeOps::new());
        ops.fail_on("copy");
        u.set_mover(ON_DMG.into(), ops.clone());
        crate::app::connect_updates(&u, &r.sc);
        about.show().unwrap();
        let card = || (about.get_update_line().to_string(), about.get_update_action().to_string());
        let paused = "Updates are paused: Nōtrino is running from the disk image.";
        assert_eq!(card(), (paused.to_owned(), "Move to Applications".to_owned()));
        let button = spoken(&about, "Move to Applications");
        assert_eq!(button.len(), 1, "its button");
        button[0].invoke_accessible_default_action();
        assert_eq!(card(), ("Couldn't move Nōtrino: copying it failed".to_owned(), "Move to Applications".to_owned()));
        assert_eq!(spoken(&about, "Couldn't move Nōtrino: copying it failed").len(), 1);
        assert_eq!((r.win.get_update_line(), r.win.get_update_action()), (about.get_update_line(), about.get_update_action()));
    }

    /// The card's switch is the `check_updates` setting, in either window: it shows the stored value, and toggling it
    /// stores the new one (saved after the usual delay) and tells the updater. Settings draws it once, in its About
    /// card, with no row of its own.
    #[test]
    fn the_cards_switch_is_the_check_updates_setting() {
        let (r, about, u, _) = rig_with_updates(vec![]);
        about.show().unwrap();
        let label = "Automatically check for updates";
        let switch = |w: &crate::AboutWindow| spoken(w, label);
        assert_eq!(switch(&about).len(), 1);
        assert_eq!(switch(&about)[0].accessible_role(), Some(AccessibleRole::Switch));
        assert_eq!(switch(&about)[0].accessible_checked(), Some(true));
        switch(&about)[0].invoke_accessible_default_action();
        assert!(!r.ctl.st.settings.get().check_updates);
        assert!(!u.auto(), "the updater hears of it");
        assert_eq!(switch(&about)[0].accessible_checked(), Some(false));
        assert!(!r.win.get_update_auto(), "Settings' card too");
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(SAVE_DEBOUNCE_MS + 20));
        assert!(std::fs::read_to_string(&r.path).unwrap().contains("check_updates = false"));
        assert!(r.win.get_rows().iter().all(|row| row.id != "check_updates"), "no row");
        r.sc.ledger.scroll_to(r.win.get_content_h());
        assert_eq!(spoken(&r.win, label).len(), 1, "drawn once");
        let in_settings = spoken_in_card(&r.win, label);
        assert_eq!(in_settings.len(), 1, "in Settings' About card");
        in_settings[0].invoke_accessible_default_action();
        assert!(r.ctl.st.settings.get().check_updates && u.auto());
        assert_eq!(switch(&about)[0].accessible_checked(), Some(true), "the About window's follows");
    }

    /// The updater sits between the head and the places, inside the card: its status line left of its button, then the
    /// switch, its label and Release notes in a row under them, none overlapping. A long line wraps to two lines and is
    /// read in full. The card keeps its height whatever the status shows.
    #[test]
    fn the_updater_fits_the_card_whatever_it_shows() {
        let (r, about) = rig_with_about_window();
        about.show().unwrap();
        let card = ElementHandle::find_by_element_id(&about, "AboutWindow::card").next().expect("its card");
        let h = card.size().height;
        let left = |e: &ElementHandle| e.absolute_position().x;
        let right = |e: &ElementHandle| e.absolute_position().x + e.size().width;
        let paused = "Updates are paused: Nōtrino is running from the disk image.";
        let failed = format!("Couldn't update: {}", "the feed answered with something long and unexpected ".repeat(4));
        let shown = [("", "Check for Updates"), (paused, "Move to Applications"), (failed.as_str(), "Check for Updates"), ("Checking for updates…", "")];
        for (line, action) in shown {
            r.sc.set_update(line, action, true);
            let card = ElementHandle::find_by_element_id(&about, "AboutWindow::card").next().unwrap();
            assert!((card.size().height - h).abs() < 0.5, "{line:?}: the card keeps its height");
            let version = part(&about, "about-version").unwrap();
            let switch = &spoken(&about, "Automatically check for updates")[0];
            let notes = &spoken(&about, "Release notes")[0];
            let place = &spoken(&about, "Notes folder")[0];
            let mut row = Vec::new();
            if !line.is_empty() {
                let l = spoken(&about, line);
                assert_eq!(l.len(), 1, "{line:?} is read in full");
                row.push(l[0].clone());
            }
            if !action.is_empty() {
                let b = spoken(&about, action);
                assert_eq!(b.len(), 1, "{action:?}");
                row.push(b[0].clone());
            }
            for e in row.iter().chain([switch, notes]) {
                assert!(within(e, &card), "{:?} inside the card", e.accessible_label());
                assert!(top(e) >= bottom(&version) - 0.5 && bottom(e) <= top(place) + 0.5, "{:?} between the head and the places", e.accessible_label());
            }
            if let [l, b] = &row[..] {
                assert!(right(l) <= left(b) + 0.5, "{line:?} left of its button");
            }
            for e in &row {
                assert!(bottom(e) <= top(switch) + 0.5 && bottom(e) <= top(notes) + 0.5, "{:?} over the switch's row", e.accessible_label());
            }
            assert!(right(switch) <= left(notes), "the switch, then Release notes");
        }
    }

    /// The Settings window's About card takes clicks (the list's own click area lies under it): its switch, its
    /// updater's button and Copy Info each do what they say.
    #[test]
    fn the_settings_about_card_takes_clicks() {
        let (r, _about, u, fake) = rig_with_updates(vec![Ok(None)]);
        r.sc.ledger.scroll_to(r.win.get_content_h());
        let copied = Rc::new(RefCell::new(Vec::new()));
        let c2 = copied.clone();
        r.sc.set_copy_hook(move |t| c2.borrow_mut().push(t.to_string()));
        spoken_in_card(&r.win, "Automatically check for updates")[0].mock_single_click(PointerEventButton::Left);
        assert!(!r.ctl.st.settings.get().check_updates, "the switch");
        spoken_in_card(&r.win, "Check for Updates")[0].mock_single_click(PointerEventButton::Left);
        assert_eq!(u.status(), Status::Checking, "the updater's button");
        u.settle();
        assert_eq!(fake.calls(), ["check"]);
        spoken_in_card(&r.win, "Copy Info")[0].mock_single_click(PointerEventButton::Left);
        assert_eq!(copied.borrow().len(), 1, "Copy Info");
    }

    /// Release notes, in either window's card, open the running version's GitHub release through the open-URL hook.
    #[test]
    fn release_notes_open_the_running_versions_release() {
        let (r, about) = rig_with_about_window();
        about.show().unwrap();
        let opened = Rc::new(RefCell::new(Vec::new()));
        let o2 = opened.clone();
        r.sc.set_open_url_hook(move |u| o2.borrow_mut().push(u.to_string()));
        let link = spoken(&about, "Release notes");
        assert_eq!(link.len(), 1);
        assert_eq!(link[0].accessible_role(), Some(AccessibleRole::Button));
        link[0].invoke_accessible_default_action();
        r.sc.ledger.scroll_to(r.win.get_content_h());
        spoken_in_card(&r.win, "Release notes")[0].invoke_accessible_default_action();
        let url = format!("https://github.com/glarue/notrino/releases/tag/v{}", env!("CARGO_PKG_VERSION"));
        assert_eq!(*opened.borrow(), [url.clone(), url]);
    }

    /// A development build (updates Off) has no release of its own: neither card shows Release notes. A build with
    /// an updater shows it in both.
    #[test]
    fn release_notes_only_with_an_updater() {
        let (r, about) = rig_with_about_window();
        let record = r._sd.path().join(crate::update::record::FILE);
        let u = UpdateCtl::new(None, Placement::Writable, record, true, env!("CARGO_PKG_VERSION"), crate::slint_loop::ui());
        crate::app::connect_updates(&u, &r.sc);
        about.show().unwrap();
        assert_eq!(u.status(), Status::Off);
        assert_eq!(about.get_update_line().as_str(), "Updates are off in development builds.");
        assert!(spoken(&about, "Release notes").is_empty(), "the About window's card");
        r.sc.ledger.scroll_to(r.win.get_content_h());
        assert!(spoken_in_card(&r.win, "Release notes").is_empty(), "Settings' card");
        let late = crate::AboutWindow::new().unwrap();
        r.sc.attach_about_window(&late);
        late.show().unwrap();
        assert!(spoken(&late, "Release notes").is_empty(), "an About window attached after");

        let (r, about, _u, _) = rig_with_updates(vec![]);
        about.show().unwrap();
        assert_eq!(spoken(&about, "Release notes").len(), 1);
        r.sc.ledger.scroll_to(r.win.get_content_h());
        assert_eq!(spoken_in_card(&r.win, "Release notes").len(), 1);
    }

    /// The About window shows Settings' facts (the one fill, `about_facts`, shared) and version, at once and after every
    /// `set_about`.
    #[test]
    fn the_about_window_shows_the_same_facts() {
        use crate::settings::about::AboutInfo;
        let (r, about) = rig_with_about_window();
        assert_eq!(about.get_about(), r.win.get_about());
        assert_eq!(about.get_version(), r.win.get_version());
        assert_eq!(about.get_version(), env!("CARGO_PKG_VERSION"));
        let system = "Plan 9 from Bell Labs 4 (mips)";
        assert_ne!(r.win.get_about().system, system);
        r.sc.set_about(AboutInfo { system: system.into(), ..crate::app::about_info(&r.ctl.st) });
        assert_eq!(r.win.get_about().system, system);
        assert_eq!(about.get_about(), r.win.get_about());
    }

    /// The About window's buttons run Settings' own: a place's Show in Finder locates it, Copy Info copies the block
    /// (its "Copied" shows in both windows, for a success notice's time) and the project's page opens.
    #[test]
    fn the_about_windows_buttons_run_the_same_hooks() {
        use crate::error::SUCCESS_MS;
        use crate::settings::about::AboutInfo;
        let (r, about) = rig_with_about_window();
        let url = "https://github.com/example/notrino";
        let info = AboutInfo { repository: url.into(), ..crate::app::about_info(&r.ctl.st) };
        r.sc.set_about(info.clone());
        let (located, copied, opened) = (Rc::new(RefCell::new(Vec::new())), Rc::new(RefCell::new(Vec::new())), Rc::new(RefCell::new(Vec::new())));
        let (l2, c2, o2) = (located.clone(), copied.clone(), opened.clone());
        r.sc.set_locate_hook(move |p| l2.borrow_mut().push(p.to_path_buf()));
        r.sc.set_copy_hook(move |t| c2.borrow_mut().push(t.to_string()));
        r.sc.set_open_url_hook(move |u| o2.borrow_mut().push(u.to_string()));
        about.invoke_about_show(0);
        assert_eq!(*located.borrow(), [info.places[0].path.clone()]);
        about.invoke_about_copy();
        assert_eq!(*copied.borrow(), [info.copy_text()]);
        assert_eq!((about.get_about_flash().as_str(), r.win.get_about_flash().as_str()), (COPIED, COPIED), "Copied shows in both");
        about.invoke_about_open_link();
        assert_eq!(*opened.borrow(), [url]);
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(SUCCESS_MS + 100));
        assert_eq!((about.get_about_flash().as_str(), r.win.get_about_flash().as_str()), ("", ""), "then it goes from both");
        r.win.invoke_about_copy();
        assert_eq!(about.get_about_flash(), COPIED, "Settings' Copy Info shows it in the About window too");
    }

    /// The About window wears the Settings window's colors (its `Theme`, the std widgets' color scheme and the wordmark's
    /// polarity): at once, and again at a system flip that recolors Settings.
    #[test]
    fn a_system_flip_recolors_the_about_window() {
        use slint::language::ColorScheme;
        let (r, about) = rig_with_about_window();
        let dark = Rc::new(Cell::new(true));
        let (d1, d2) = (dark.clone(), dark.clone());
        r.ctl.theme.set_system_dark(move || d1.get());
        r.store.set_system_dark(move || d2.get());
        dark.set(false);
        on_system_appearance(&r.ctl, &r.panel, &r.sc);
        let light = Rgba::hex("#f2f3f5").unwrap().to_slint();
        assert_eq!(r.win.global::<crate::Theme>().get_card(), light);
        assert_eq!(about.global::<crate::Theme>().get_card(), r.win.global::<crate::Theme>().get_card());
        assert_eq!(about.global::<crate::Theme>().get_head_bg(), r.win.global::<crate::Theme>().get_head_bg());
        assert!(!about.get_brand_dark());
        assert_eq!(about.global::<crate::Palette>().get_color_scheme(), ColorScheme::Light);
        // A window attached now wears them at once (the Theme's defaults are Graphite dark).
        let fresh = crate::AboutWindow::new().unwrap();
        r.sc.attach_about_window(&fresh);
        assert_eq!(fresh.global::<crate::Theme>().get_card(), light);
        assert!(!fresh.get_brand_dark());
        assert_eq!(fresh.global::<crate::Palette>().get_color_scheme(), ColorScheme::Light);
    }

    /// Settings closed while editing the other mode's colors leaves its edit slot there; the About window opening on
    /// its own (`follow_showing_mode`, which `AppHost::show_about` runs) takes it back to the mode now showing, and
    /// wears that mode's colors.
    #[test]
    fn about_opens_in_the_showing_modes_colors() {
        use slint::language::ColorScheme;
        let (r, about) = rig_with_about_window();
        let card = |hex: &str| Rgba::hex(hex).unwrap().to_slint();
        r.win.invoke_setting_changed("appearance.editing".into(), "light".into());
        assert_eq!(about.global::<crate::Theme>().get_card(), card("#f2f3f5"), "the Light colors being edited");
        r.sc.closed();
        assert_eq!(r.store.slot(), Mode::Light, "a close leaves the slot where it was");
        r.sc.follow_showing_mode();
        assert_eq!(r.store.slot(), Mode::Dark, "the system is dark");
        assert_eq!(about.global::<crate::Theme>().get_card(), card("#1a1b1b"));
        assert_eq!(about.global::<crate::Theme>().get_card(), r.win.global::<crate::Theme>().get_card());
        assert!(about.get_brand_dark());
        assert_eq!(about.global::<crate::Palette>().get_color_scheme(), ColorScheme::Dark);
    }

    /// In the About window the card's wordmark (an image labeled "Nōtrino") and its version line are read; the Settings
    /// window still reads each once (its sidebar's), its card's being decorative.
    #[test]
    fn the_about_window_speaks_its_wordmark_and_version() {
        let (r, about) = rig_with_about_window();
        about.show().unwrap();
        r.sc.ledger.scroll_to(r.win.get_content_h()); // Settings' card in view too
        assert!(about_card(&r.win).is_some());
        let card = ElementHandle::find_by_element_id(&about, "AboutWindow::card").next().expect("the About window's card");
        let (marks, versions) = (spoken(&about, "Nōtrino"), spoken(&about, &version_line()));
        assert_eq!((marks.len(), versions.len()), (1, 1), "the About window reads its wordmark and version");
        assert_eq!(marks[0].accessible_role(), Some(AccessibleRole::Image));
        assert_eq!(versions[0].accessible_role(), Some(AccessibleRole::Text));
        assert!(within(&marks[0], &card) && within(&versions[0], &card), "both in the card");
        let mark = part(&about, "about-mark").expect("the card's wordmark");
        assert!(within(&marks[0], &mark), "over the wordmark");
        let (names, versions) = (spoken(&r.win, "Nōtrino"), spoken(&r.win, &version_line()));
        assert_eq!((names.len(), versions.len()), (1, 1), "Settings still reads each once");
        assert!(in_sidebar(&names[0]) && in_sidebar(&versions[0]), "at its sidebar's foot");
    }

    /// The About window is 420 px wide and exactly as tall as its card's content, which fits inside it whatever it
    /// shows: here a place whose path is cut to `PATH_CHARS` wide characters.
    #[test]
    fn the_about_window_is_420_wide_and_as_tall_as_its_card() {
        use crate::settings::ledger::ABOUT_SLACK;
        use crate::settings::about::PATH_CHARS;
        let (r, about) = rig_with_about_window();
        let mut info = crate::app::about_info(&r.ctl.st);
        info.places[0].path = PathBuf::from(format!("/{}", "W".repeat(80)));
        r.sc.set_about(info);
        assert!(about.get_about().places.row_data(0).unwrap().path.chars().count() >= PATH_CHARS);
        about.show().unwrap();
        let card = ElementHandle::find_by_element_id(&about, "AboutWindow::card").next().expect("its card");
        let size = about.window().size().to_logical(about.window().scale_factor());
        let h = card.size().height;
        assert!((size.width - 420.0).abs() < 0.5 && (size.height - h).abs() < 0.5, "{size:?} for a {h} px card");
        assert!(card.absolute_position().x.abs() < 0.5 && top(&card).abs() < 0.5 && (card.size().width - 420.0).abs() < 0.5, "the card fills it");
        let last = part(&about, "about-slint").expect("AboutSlint, the card's last part");
        let below = h - bottom(&last);
        assert!(below >= 16.0 - 0.5 && below - 16.0 <= ABOUT_SLACK, "as tall as the content, ABOUT_SLACK to spare at most: {below} below");
        let n = card.query_descendants().find_all().len();
        assert!(n > 20, "the card's parts: {n}");
        for p in card.query_descendants().find_all() {
            assert!(within(&p, &card), "{:?} {:?} spills out of the window", p.id(), p.accessible_label());
        }
    }

    /// The shipped brand images are `docs/brand`'s with only the background `<rect>` gone (the marks also framed on
    /// their strokes, `viewBox="20 14 62 72"`, with no fixed size): dark ink in the light variants, light ink in the dark
    /// ones, and the mark's dot in its amber.
    #[test]
    fn brand_svgs_have_no_background() {
        fn without_rect(s: &str) -> String {
            let at = s.find("<rect").expect("the source has a background");
            let end = at + s[at..].find("/>").unwrap() + 2;
            format!("{}{}", &s[..at], &s[end..])
        }
        let framed = |s: &str| without_rect(s).replacen(r#"viewBox="0 0 100 100" width="1024" height="1024""#, r#"viewBox="20 14 62 72""#, 1);
        let (dark_ink, light_ink) = ("#1E2126", "#ECE8DF");
        let wordmarks = [
            (include_str!("../../ui/brand/wordmark-light.svg"), include_str!("../../../../docs/brand/notrino-wordmark.svg").to_string(), dark_ink),
            (include_str!("../../ui/brand/wordmark-dark.svg"), without_rect(include_str!("../../../../docs/brand/notrino-wordmark-dark.svg")), light_ink),
            (
                include_str!("../../ui/brand/wordmark-subdued-light.svg"),
                include_str!("../../../../docs/brand/notrino-wordmark-subdued.svg").to_string(),
                dark_ink,
            ),
            (
                include_str!("../../ui/brand/wordmark-subdued-dark.svg"),
                without_rect(include_str!("../../../../docs/brand/notrino-wordmark-subdued-dark.svg")),
                light_ink,
            ),
        ];
        let marks = [
            (include_str!("../../ui/brand/mark-light.svg"), framed(include_str!("../../../../docs/brand/notrino-mark-light.svg")), dark_ink, "#C26A12"),
            (include_str!("../../ui/brand/mark-dark.svg"), framed(include_str!("../../../../docs/brand/notrino-mark.svg")), light_ink, "#E9A23B"),
        ];
        for (i, (svg, want, ink)) in wordmarks.iter().enumerate() {
            assert!(!svg.contains("<rect"), "wordmark {i} has a background");
            assert_eq!(svg, want, "wordmark {i} is its source's geometry");
            assert!(svg.contains(ink), "wordmark {i} is drawn in {ink}");
        }
        for (i, (svg, want, ink, dot)) in marks.iter().enumerate() {
            assert!(!svg.contains("<rect"), "mark {i} has a background");
            let tag = &svg[svg.find("<svg").unwrap()..];
            let tag = &tag[..tag.find('>').unwrap()];
            assert!(tag.contains(r#"viewBox="20 14 62 72""#) && !tag.contains(" width=") && !tag.contains(" height="), "mark {i}'s frame: {tag}");
            assert_eq!(svg, want, "mark {i} is its source's geometry");
            assert!(svg.contains(ink) && svg.contains(dot), "mark {i} is drawn in {ink} with its {dot} dot");
        }
    }
}
