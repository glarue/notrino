//! `SettingsStore`: the one owner of the live `Settings` that both settings views go through. It validates each
//! change through the value codec, lets the running app admit it and then pushes it there through [`Apply`], and saves
//! on [`flush`] (the caller debounces). A refused change says why on its own row ([`warning`]). A setting the OS holds
//! (`SettingDef.os`: Launch at login) skips all that: the app reads and sets it in the OS, and it is never saved. A
//! setting the running app keeps from its launch (`SettingDef.relaunch`: the notes folder) is stored and saved like any
//! other, and says so until the next launch ([`pending_relaunch`]).
//!
//! [`pending_relaunch`]: SettingsStore::pending_relaunch
//!
//! [`warning`]: SettingsStore::warning
//!
//! [`flush`]: SettingsStore::flush

use super::registry::{def, Kind};
use super::{value, warn, SetError};
use crate::platform::login::NOT_AVAILABLE;
use crate::theme::palette::{by_id, Mode, Role, Roles, DEFAULT_ID};
use crate::theme::readable::{self, Effective, Picked};
use crate::theme::resolve_with;
use notrino_core::{RoleOverrides, Settings, ThemeMode};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// The session-only setting the store keeps itself: which mode's colors the color rows change.
const EDITING: &str = "appearance.editing";

/// The footer's line after a save failed (the error itself is logged).
pub const SAVE_FAILED: &str = "Settings couldn't be saved · Nōtrino retries on your next change";

/// Pushes a change into the running app.
pub trait Apply {
    /// Called after every successful change with the whole new settings; `id` is the setting that changed, or `"*"`
    /// after a reload or Reset all.
    fn apply(&self, id: &str, s: &Settings);

    /// Called before the store keeps a change to `id` (`s` is the whole new settings). It may apply the change to the
    /// OS (a shortcut registers here); `Err` refuses it, says why, and leaves the OS as it was.
    fn admit(&self, _id: &str, _s: &Settings) -> Result<(), String> {
        Ok(())
    }

    /// Whether the reason `admit` last refused a change to `id` still holds: its row shows that refusal only while it
    /// does (the icon switch's lasts only while Open Nōtrino is broken).
    fn refusal_stands(&self, _id: &str) -> bool {
        true
    }

    /// A line about `id`'s live state (why a shortcut in the file isn't the live one, or a login item waiting for the
    /// user's approval).
    fn note(&self, _id: &str) -> Option<String> {
        None
    }

    /// One redraw of the rows is starting: the OS may be asked once for all of it (and ask again at the next redraw).
    fn begin_rows(&self) {}

    /// The value of the `os` setting `id` as the OS has it now.
    fn os_get(&self, _id: &str) -> Option<String> {
        None
    }

    /// Sets the `os` setting `id` in the OS; `Err` says why it didn't take.
    fn os_set(&self, _id: &str, _raw: &str) -> Result<(), String> {
        Err(NOT_AVAILABLE.into())
    }
}

pub struct SettingsStore {
    s: RefCell<Settings>,
    /// The settings the app launched with (`new`'s, with the notes folder it runs on: `running_on`): what a `relaunch`
    /// setting still runs on.
    launched: Settings,
    path: PathBuf,
    apply: Box<dyn Apply>,
    system_dark: RefCell<Box<dyn Fn() -> bool>>,
    /// The mode whose colors the color rows read and write.
    slot: Cell<Mode>,
    dirty: Cell<bool>,
    /// A save has succeeded since the file was last found broken; until then, a broken file is kept as `.bad` first.
    wrote: Cell<bool>,
    /// The file's mtime at `new`, the last flush or the last reload.
    seen: Cell<Option<SystemTime>>,
    /// The file that did not load was kept aside as `.bad`. Stays for the session.
    kept: RefCell<Option<String>>,
    /// The file does not load, as `check_file` last found it, and is not kept aside yet.
    broken: RefCell<Option<String>>,
    /// The last save failed; a good save clears it.
    save_error: RefCell<Option<String>>,
    /// The latest refused change, `(id, why)`, shown on its row until that row changes or Settings reopens, and only
    /// while the app says its reason stands (`Apply::refusal_stands`).
    refused: RefCell<Option<(String, String)>>,
}

impl SettingsStore {
    pub fn new(s: Settings, path: PathBuf, apply: Box<dyn Apply>) -> Self {
        let seen = mtime(&path);
        let st = SettingsStore {
            launched: s.clone(),
            s: RefCell::new(s),
            path,
            apply,
            system_dark: RefCell::new(Box::new(crate::platform::system_dark)),
            slot: Cell::new(Mode::Dark),
            dirty: Cell::new(false),
            wrote: Cell::new(false),
            seen: Cell::new(seen),
            kept: RefCell::new(None),
            broken: RefCell::new(None),
            save_error: RefCell::new(None),
            refused: RefCell::new(None),
        };
        st.opened();
        st
    }

    /// The notes folder the app runs on, which after a fallback is not the stored one: the folder row's relaunch is
    /// pending against it (`pending_relaunch`).
    pub fn running_on(mut self, root: &Path) -> Self {
        self.launched.root = root.to_path_buf();
        self
    }

    /// Replaces the system-appearance probe (tests use a fixed one).
    pub fn set_system_dark(&self, f: impl Fn() -> bool + 'static) {
        *self.system_dark.borrow_mut() = Box::new(f);
    }

    pub fn settings(&self) -> Settings {
        self.s.borrow().clone()
    }

    pub fn slot(&self) -> Mode {
        self.slot.get()
    }

    /// One redraw of the rows is starting (see [`Apply::begin_rows`]).
    pub fn begin_rows(&self) {
        self.apply.begin_rows();
    }

    /// Settings is opening: the edit slot becomes the mode now showing.
    pub fn opened(&self) {
        let dark = (self.system_dark.borrow())();
        let mode = resolve_with(&self.s.borrow().appearance, dark, false).1;
        self.slot.set(mode);
    }

    /// The value of `id` as the UI shows it (colors for the edit slot; an `os` setting as the OS has it now). None for
    /// unknown and Action ids.
    pub fn get(&self, id: &str) -> Option<String> {
        if id == EDITING {
            return Some(mode_id(self.slot.get()).into());
        }
        if def(id)?.os {
            return self.apply.os_get(id);
        }
        value::read(&self.s.borrow(), self.slot.get(), id)
    }

    /// Sets `id` from the UI's string and applies it. The edit slot changes only the slot; an Action only applies; an
    /// `os` setting only goes to the OS (`os_set`), and a refusal there is recorded for its row like any other. A
    /// refused value changes nothing and applies nothing. A stored setting first picks up a hand edit (`catch_up`),
    /// then goes through the codec and the app's `admit` before it is kept (`land`).
    pub fn set(&self, id: &str, raw: &str) -> Result<(), SetError> {
        let d = def(id).ok_or(SetError::UnknownId)?;
        if id == EDITING {
            let m = [Mode::Dark, Mode::Light].into_iter().find(|m| mode_id(*m) == raw);
            self.slot.set(m.ok_or_else(|| SetError::BadValue(format!("{id}: {raw:?}")))?);
            return Ok(());
        }
        if let Kind::Action(_) = d.kind {
            self.apply.apply(id, &self.settings());
            return Ok(());
        }
        if d.os {
            return self.settle(id, self.apply.os_set(id, raw).map_err(SetError::Refused));
        }
        self.catch_up();
        let mut next = self.settings();
        let r = value::write(&mut next, self.slot.get(), id, raw);
        self.land(id, r.map(|()| next))
    }

    /// Puts `id` back to its default (a color: drops the active palette's override for the edit slot), after picking up
    /// a hand edit (`catch_up`). The app's `admit` can refuse it too (`land`). An `os` setting has no default here.
    pub fn revert(&self, id: &str) -> Result<(), SetError> {
        if def(id).is_some_and(|d| d.os) {
            return Err(SetError::UnknownId);
        }
        self.catch_up();
        let mut next = self.settings();
        let r = value::clear(&mut next, self.slot.get(), id);
        self.land(id, r.map(|()| next))
    }

    /// Drops the recorded refusal (Settings is opening, so it is not news any more).
    pub fn forget_refusal(&self) {
        self.refused.replace(None);
    }

    /// Drops every override of the active palette, both slots. Other palettes keep theirs. Picks up a hand edit first
    /// (`catch_up`).
    pub fn revert_palette(&self) {
        self.catch_up();
        let mut next = self.settings();
        let p = next.appearance.palette.clone();
        if next.appearance.overrides.remove(&p).is_some() {
            self.commit("appearance.palette", next);
        }
    }

    /// Reset all: every setting goes back to its default but the notes folder, after picking up a hand edit
    /// (`catch_up`). Launch at login is the OS's and is never touched (no `admit`, `os_get` or `os_set`). A change is
    /// kept as one `"*"` (one apply, which takes both shortcuts from the settings again, and one pending save; a broken
    /// file is still kept as `.bad` first). Either way the last refusal is forgotten and the edit slot follows the mode
    /// now showing. True when anything changed.
    pub fn reset_all(&self) -> bool {
        self.catch_up();
        let next = Settings { root: self.s.borrow().root.clone(), ..Settings::default() };
        let changed = next != *self.s.borrow();
        if changed {
            self.commit("*", next);
        }
        self.forget_refusal();
        self.opened();
        changed
    }

    /// A color: the active palette has an override for it in the edit slot. The palette row: the active palette has
    /// any override. An `os` setting: never. Anything else: its value differs from the default.
    pub fn overridden(&self, id: &str) -> bool {
        let Some(d) = def(id).filter(|d| !d.os) else { return false };
        let s = self.s.borrow();
        let slots = s.appearance.overrides.get(&s.appearance.palette);
        match d.kind {
            Kind::Color(role) => slots.is_some_and(|o| has(self.pick(&o.dark, &o.light), role)),
            Kind::Palette => slots.is_some_and(|o| !o.is_empty()),
            _ => {
                let slot = self.slot.get();
                value::read(&s, slot, id) != value::read(&Settings::default(), slot, id)
            }
        }
    }

    /// `id` is a setting the running app keeps from its launch (`SettingDef.relaunch`), and its value is no longer the
    /// one it runs on (a folder: not the same folder, `folder::same`): it takes effect after a relaunch.
    pub fn pending_relaunch(&self, id: &str) -> bool {
        let Some(d) = def(id).filter(|d| d.relaunch) else { return false };
        let slot = self.slot.get();
        match (value::read(&self.s.borrow(), slot, id), value::read(&self.launched, slot, id)) {
            (Some(now), Some(ran)) if matches!(d.kind, Kind::Folder) => !crate::folder::same(Path::new(&now), Path::new(&ran)),
            (now, ran) => now != ran,
        }
    }

    /// The line under `id`'s row (see [`warning_in`](Self::warning_in)), on the edit slot's effective colors now.
    pub fn warning(&self, id: &str) -> Option<String> {
        self.warning_in(id, &self.effective())
    }

    /// The line under `id`'s row, `eff` being the edit slot's effective colors (`effective`): for a color row, the
    /// first readability gate it still fails there, in words (only when adjusting could not make it pass); else the
    /// latest refusal when it was `id`'s and its reason stands; else the app's note on `id`.
    pub fn warning_in(&self, id: &str, eff: &Effective) -> Option<String> {
        let gate = match def(id)?.kind {
            Kind::Color(role) => warn::for_role(role, &eff.failures()),
            _ => None,
        };
        let refused = || {
            let held = self.refused.borrow();
            held.as_ref().filter(|(was, _)| was == id && self.apply.refusal_stands(id)).map(|(_, why)| why.clone())
        };
        gate.or_else(refused).or_else(|| self.apply.note(id))
    }

    /// `id` is a color row whose color is shown adjusted for readability (see
    /// [`adjusted_in`](Self::adjusted_in)), on the edit slot's effective colors now.
    pub fn adjusted(&self, id: &str) -> bool {
        self.adjusted_in(id, &self.effective())
    }

    /// `id` is a color row whose role `eff` (the edit slot's effective colors) shows other than as picked
    /// (`Effective::adjusted`). Text on Auto is not: Auto was picked.
    pub fn adjusted_in(&self, id: &str, eff: &Effective) -> bool {
        def(id).is_some_and(|d| matches!(d.kind, Kind::Color(role) if eff.adjusted.contains(&role)))
    }

    /// The colors the edit slot shows: its pick (`picked`) made readable (`readable::effective`).
    pub fn effective(&self) -> Effective {
        readable::effective(&self.picked())
    }

    /// The active palette's own roles for the edit slot, no override applied (an unknown palette: Graphite's): what the
    /// Settings window falls back to when the effective colors still fail a gate.
    pub fn builtin(&self) -> Roles {
        let s = self.s.borrow();
        let pal = by_id(&s.appearance.palette).or_else(|| by_id(DEFAULT_ID)).expect("default palette exists");
        match self.slot.get() {
            Mode::Dark => pal.dark,
            Mode::Light => pal.light,
        }
    }

    /// The colors the edit slot resolves to, as picked (`effective` makes them readable).
    pub fn picked(&self) -> Picked {
        let mut a = self.s.borrow().appearance.clone();
        a.mode = match self.slot.get() {
            Mode::Dark => ThemeMode::Dark,
            Mode::Light => ThemeMode::Light,
        };
        resolve_with(&a, false, false).0
    }

    /// A change not yet saved.
    pub fn dirty(&self) -> bool {
        self.dirty.get()
    }

    /// Saves a pending change (nothing to do when clean). Before the first save, a file that does not load cleanly
    /// is copied to `<file>.bad`. A failure is logged and keeps the change pending, so the next flush retries; the
    /// footer says so in the policy's words (`SAVE_FAILED`).
    pub fn flush(&self) -> Result<(), String> {
        if !self.dirty.get() {
            return Ok(());
        }
        let saved = self.keep_if_broken().and_then(|()| self.settings().save(&self.path).map_err(|e| e.to_string()));
        match saved {
            Ok(()) => {
                self.dirty.set(false);
                self.wrote.set(true);
                self.seen.set(mtime(&self.path));
                *self.broken.borrow_mut() = None;
                *self.save_error.borrow_mut() = None;
                Ok(())
            }
            Err(e) => {
                log::warn!("settings not saved to {}: {e}", self.path.display());
                *self.save_error.borrow_mut() = Some(SAVE_FAILED.into());
                Err(e)
            }
        }
    }

    /// A line for the window's footer: a failed save, else a broken file not kept aside yet, else one kept aside
    /// (which outlives a failed save).
    pub fn notice(&self) -> Option<String> {
        let s = self.save_error.borrow().clone().or_else(|| self.broken.borrow().clone());
        s.or_else(|| self.kept.borrow().clone())
    }

    /// Settings is opening: a file that does not load cleanly says so in the footer now, not only once the first change
    /// keeps it as `.bad` (which it still does). A good, missing or unreadable file (which `save` refuses, and says so)
    /// clears it.
    pub fn check_file(&self) {
        let broken = std::fs::read(&self.path).is_ok_and(|b| String::from_utf8(b).map_or(true, |t| Settings::check(&t).is_err()));
        if broken {
            self.wrote.set(false);
        }
        let say = || format!("{} has errors; your next change keeps it as {}", file_name(&self.path), file_name(&self.bad_path()));
        *self.broken.borrow_mut() = broken.then(say);
    }

    /// Picks up hand edits: when the file changed since `new`, the last flush or the last load and no change is
    /// pending, loads it and applies everything (`"*"`). A file that does not load cleanly is left alone, with one
    /// stderr line, and the next save keeps it as `.bad` first.
    pub fn reload_if_changed(&self) -> bool {
        let m = mtime(&self.path);
        if m.is_none() || m == self.seen.get() || self.dirty.get() {
            return false;
        }
        self.seen.set(m);
        // One read, checked and parsed from the same text, so a write in between cannot slip past `check`.
        let loaded = std::fs::read_to_string(&self.path).map_err(|e| e.to_string()).and_then(|text| {
            Settings::check(&text)?;
            toml::from_str::<Settings>(&text).map(Settings::sanitized).map_err(|e| e.to_string())
        });
        let s = match loaded {
            Ok(s) => s,
            Err(e) => {
                log::warn!("{} not reloaded: {}", self.path.display(), e.split_whitespace().collect::<Vec<_>>().join(" "));
                self.wrote.set(false);
                return false;
            }
        };
        *self.s.borrow_mut() = s.clone();
        *self.broken.borrow_mut() = None;
        self.apply.apply("*", &s);
        true
    }

    /// Before a change: a hand edit made while Settings stayed open is merged first, so the change's save does not
    /// overwrite it; a broken one is left alone and marked, so that save keeps it as `.bad` first. (With a change
    /// already pending, the pending change wins, as on a reopen.)
    fn catch_up(&self) {
        if !self.dirty.get() {
            self.reload_if_changed();
        }
    }

    /// The end of a set or revert of `id`: a change the codec took goes to the app's `admit`, then is kept (`commit`)
    /// and clears `id`'s refusal. A refusal, the codec's or the app's, is recorded for `id`'s row (only the latest is
    /// kept) and nothing is kept, applied or marked dirty.
    fn land(&self, id: &str, next: Result<Settings, SetError>) -> Result<(), SetError> {
        let next = next.and_then(|n| self.apply.admit(id, &n).map(|()| n).map_err(SetError::Refused));
        self.settle(id, next.map(|n| self.commit(id, n)))
    }

    /// How a change of `id` ended, for its row: a success clears `id`'s refusal, and a refusal is recorded for it (only
    /// the latest is kept).
    fn settle(&self, id: &str, r: Result<(), SetError>) -> Result<(), SetError> {
        match &r {
            Ok(()) => {
                self.refused.borrow_mut().take_if(|(was, _)| *was == id);
            }
            Err(SetError::Refused(why)) => {
                self.refused.replace(Some((id.into(), why.clone())));
            }
            Err(_) => {}
        }
        r
    }

    fn commit(&self, id: &str, next: Settings) {
        *self.s.borrow_mut() = next.clone();
        self.dirty.set(true);
        self.apply.apply(id, &next);
    }

    fn pick<'a>(&self, dark: &'a RoleOverrides, light: &'a RoleOverrides) -> &'a RoleOverrides {
        match self.slot.get() {
            Mode::Dark => dark,
            Mode::Light => light,
        }
    }

    /// Before the first save: keeps a file that does not load cleanly as `<file>.bad`, so the save cannot destroy
    /// it. Text that is not TOML, or has an `[appearance]` the lenient loader replaced with defaults, is copied; bytes
    /// that are not UTF-8 (which `save` would refuse forever) are moved. A file that cannot be read at all
    /// (permissions) is left to `save`, which refuses to overwrite it.
    fn keep_if_broken(&self) -> Result<(), String> {
        if self.wrote.get() {
            return Ok(());
        }
        let Ok(bytes) = std::fs::read(&self.path) else { return Ok(()) };
        let bad = self.bad_path();
        let kept = match String::from_utf8(bytes) {
            Ok(text) if Settings::check(&text).is_ok() => return Ok(()),
            Ok(text) => std::fs::write(&bad, text),
            Err(_) => std::fs::rename(&self.path, &bad),
        };
        kept.map_err(|e| format!("couldn't keep the old file as {}: {e}", bad.display()))?;
        *self.kept.borrow_mut() = Some(format!("{} had errors; the old file is kept as {}", file_name(&self.path), file_name(&bad)));
        *self.broken.borrow_mut() = None;
        Ok(())
    }

    /// Where a broken file is kept: `<file>.bad`.
    fn bad_path(&self) -> PathBuf {
        let mut bad = self.path.clone().into_os_string();
        bad.push(".bad");
        PathBuf::from(bad)
    }
}

fn mode_id(m: Mode) -> &'static str {
    match m {
        Mode::Dark => "dark",
        Mode::Light => "light",
    }
}

fn has(o: &RoleOverrides, role: Role) -> bool {
    match role {
        Role::Bg => o.bg.is_some(),
        Role::Text => o.text.is_some(),
        Role::Accent => o.accent.is_some(),
        Role::Highlight => o.highlight.is_some(),
        Role::Tag => o.tag.is_some(),
    }
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

fn mtime(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// A settings file changed by hand: this file's tests use it, and so do the Slint app's settings window tests.
#[cfg(any(test, feature = "test-support"))]
pub mod fixtures {
    use std::path::Path;
    use std::time::{Duration, SystemTime};

    /// Writes `p` and sets its mtime 2 s ahead, so the change is seen whatever the file system's mtime granularity.
    pub fn write_later(p: &Path, text: &str) {
        std::fs::write(p, text).unwrap();
        let f = std::fs::OpenOptions::new().write(true).open(p).unwrap();
        f.set_modified(SystemTime::now() + Duration::from_secs(2)).unwrap();
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::fixtures::write_later;
    use super::*;
    use crate::theme::color::Rgba;
    use notrino_core::Settings;
    use std::cell::RefCell;
    use std::path::Path;
    use std::rc::Rc;
    use tempfile::tempdir;

    type Log = Rc<RefCell<Vec<String>>>;

    struct Rec(Log);
    impl Apply for Rec {
        fn apply(&self, id: &str, _s: &Settings) {
            self.0.borrow_mut().push(id.into());
        }
    }

    /// `Rec` whose app refuses `precapture` and `hotkey` ("busy") and has a note for `hotkey_screenshot`.
    struct Veto(Rec);
    impl Apply for Veto {
        fn apply(&self, id: &str, s: &Settings) {
            self.0.apply(id, s);
        }
        fn admit(&self, id: &str, _s: &Settings) -> Result<(), String> {
            match id {
                "precapture" | "hotkey" => Err("busy".into()),
                _ => Ok(()),
            }
        }
        fn note(&self, id: &str) -> Option<String> {
            (id == "hotkey_screenshot").then(|| "live note".into())
        }
    }

    /// A store on `dir` (system dark) whose `Apply` is `f`'s, given the log `Rec` writes.
    fn store_with(dir: &Path, f: impl FnOnce(Log) -> Box<dyn Apply>) -> (SettingsStore, Log) {
        let log: Log = Rc::new(RefCell::new(vec![]));
        let st = SettingsStore::new(Settings::default(), dir.join("settings.toml"), f(log.clone()));
        st.set_system_dark(|| true);
        (st, log)
    }

    fn store(dir: &Path) -> (SettingsStore, Log) {
        store_with(dir, |l| Box::new(Rec(l)))
    }

    fn veto_store(dir: &Path) -> (SettingsStore, Log) {
        store_with(dir, |l| Box::new(Veto(Rec(l))))
    }

    /// What the OS holds for `launch_at_login` in an `os_store`: on or off, and a refusal for the next `os_set`.
    #[derive(Default)]
    struct OsState {
        on: Cell<bool>,
        refuse: RefCell<Option<String>>,
        /// How many times `os_set` was called.
        sets: Cell<usize>,
    }

    /// `Rec` whose app reads `launch_at_login` from its `OsState` and sets it there, failing with `refuse` when set.
    struct OsFake(Rec, Rc<OsState>);
    impl Apply for OsFake {
        fn apply(&self, id: &str, s: &Settings) {
            self.0.apply(id, s);
        }
        fn os_get(&self, id: &str) -> Option<String> {
            (id == "launch_at_login").then(|| self.1.on.get().to_string())
        }
        fn os_set(&self, _id: &str, raw: &str) -> Result<(), String> {
            self.1.sets.set(self.1.sets.get() + 1);
            if let Some(why) = self.1.refuse.borrow().clone() {
                return Err(why);
            }
            self.1.on.set(raw == "true");
            Ok(())
        }
    }

    fn os_store(dir: &Path) -> (SettingsStore, Rc<OsState>, Log) {
        let os = Rc::new(OsState::default());
        let o = os.clone();
        let (st, log) = store_with(dir, move |l| Box::new(OsFake(Rec(l), o)));
        (st, os, log)
    }

    #[test]
    fn auto_text_is_an_override_that_reverts() {
        let d = tempdir().unwrap();
        let (st, _) = store(d.path());
        st.opened();
        st.set("color.text", "auto").unwrap();
        assert!(st.overridden("color.text") && st.picked().auto_text);
        st.revert("color.text").unwrap();
        assert_eq!(st.get("color.text").unwrap(), "#eaebed");
    }
    #[test]
    fn set_applies_then_flush_persists_and_reloads() {
        let d = tempdir().unwrap();
        let (st, log) = store(d.path());
        st.set("precapture", "false").unwrap();
        st.set("max_list_h", "300").unwrap();
        assert_eq!(*log.borrow(), ["precapture", "max_list_h"]);
        assert!(st.dirty());
        assert!(!d.path().join("settings.toml").exists(), "nothing written before flush");
        st.flush().unwrap();
        assert!(!st.dirty());
        let s = Settings::load(&d.path().join("settings.toml")).unwrap();
        assert_eq!((s.precapture, s.max_list_h), (false, 300));
    }
    #[test]
    fn a_refused_value_changes_and_applies_nothing() {
        let d = tempdir().unwrap();
        let (st, log) = store(d.path());
        assert!(st.set("color.accent", "zzz").is_err());
        assert!(st.set("nope", "1").is_err());
        assert!(log.borrow().is_empty() && !st.dirty());
    }
    #[test]
    fn a_vetoed_change_is_refused_and_says_why_on_its_row() {
        let d = tempdir().unwrap();
        let (st, log) = veto_store(d.path());
        assert_eq!(st.set("precapture", "false"), Err(SetError::Refused("busy".into())));
        assert!(!st.dirty() && log.borrow().is_empty());
        assert_eq!(st.get("precapture").unwrap(), "true");
        assert_eq!(st.warning("precapture").as_deref(), Some("busy"));
        st.set("ocr_enabled", "false").unwrap();
        assert_eq!(st.warning("precapture").as_deref(), Some("busy"), "only its own row's change clears it");
        assert_eq!(st.revert("hotkey"), Err(SetError::Refused("busy".into())), "revert goes through admit too");
        assert_eq!(st.warning("hotkey").as_deref(), Some("busy"));
        st.forget_refusal();
        assert_eq!(st.warning("hotkey"), None);
        assert_eq!(st.warning("hotkey_screenshot").as_deref(), Some("live note"));
    }
    #[test]
    fn an_os_setting_reads_and_writes_the_os_not_the_file() {
        let d = tempdir().unwrap();
        let (st, os, log) = os_store(d.path());
        assert_eq!(st.get("launch_at_login").unwrap(), "false");
        st.set("launch_at_login", "true").unwrap();
        assert_eq!(st.get("launch_at_login").unwrap(), "true");
        assert!(!st.dirty() && log.borrow().is_empty() && !st.overridden("launch_at_login"));
        assert_eq!(st.revert("launch_at_login"), Err(SetError::UnknownId));
        *os.refuse.borrow_mut() = Some("Operation not permitted".into());
        assert_eq!(st.set("launch_at_login", "false"), Err(SetError::Refused("Operation not permitted".into())));
        assert_eq!(st.warning("launch_at_login").as_deref(), Some("Operation not permitted"));
        assert_eq!(st.get("launch_at_login").unwrap(), "true", "the OS kept it");
        *os.refuse.borrow_mut() = None;
        st.set("launch_at_login", "false").unwrap();
        assert_eq!((st.get("launch_at_login").unwrap().as_str(), st.warning("launch_at_login")), ("false", None), "a good set clears it");
        st.set("precapture", "false").unwrap();
        st.flush().unwrap();
        assert!(!std::fs::read_to_string(d.path().join("settings.toml")).unwrap().contains("launch_at_login"));
    }
    #[cfg(target_os = "macos")]
    #[test]
    fn a_refused_chord_warns_until_a_good_one_lands() {
        let d = tempdir().unwrap();
        let (st, _) = store(d.path());
        assert!(st.set("hotkey", "Cmd+Space").is_err());
        assert_eq!(st.warning("hotkey").as_deref(), Some("⌘Space is reserved for Spotlight"));
        st.set("hotkey", "Ctrl+Alt+KeyJ").unwrap();
        assert_eq!(st.warning("hotkey"), None);
    }
    #[test]
    fn editing_slot_is_session_only_and_colors_follow_it() {
        let d = tempdir().unwrap();
        let (st, _) = store(d.path());
        st.opened();
        assert_eq!(st.get("appearance.editing").unwrap(), "dark");
        st.set("appearance.editing", "light").unwrap();
        assert!(!st.dirty());
        assert_eq!(st.get("color.bg").unwrap(), "#f2f3f5");
        st.set("color.bg", "#ffffff").unwrap();
        let o = st.settings().appearance.active();
        assert_eq!((o.light.bg.as_deref(), o.dark.bg), (Some("#ffffff"), None));
    }
    #[test]
    fn revert_and_revert_palette() {
        let d = tempdir().unwrap();
        let (st, _) = store(d.path());
        st.opened();
        st.set("color.accent", "#39ff14").unwrap();
        st.set("color.tag", "#ff00ff").unwrap();
        assert!(st.overridden("color.accent") && st.overridden("appearance.palette") && !st.overridden("color.bg"));
        st.revert("color.accent").unwrap();
        assert_eq!(st.get("color.accent").unwrap(), "#adb9c5");
        st.set("appearance.palette", "clay").unwrap();
        assert!(!st.overridden("appearance.palette"), "Clay is untouched");
        st.set("color.bg", "#000000").unwrap();
        st.revert_palette();
        assert_eq!(st.get("color.bg").unwrap(), "#221d18");
        st.set("appearance.palette", "graphite").unwrap();
        assert_eq!(st.get("color.tag").unwrap(), "#ff00ff", "Graphite's tweak survived both");
        st.revert_palette();
        assert!(!st.overridden("appearance.palette") && st.settings().appearance.overrides.is_empty());
        st.set("drafts_keep", "3").unwrap();
        st.revert("drafts_keep").unwrap();
        assert_eq!(st.get("drafts_keep").unwrap(), "10");
    }
    #[test]
    fn a_failing_pick_is_adjusted_not_warned_and_stays_in_config() {
        let d = tempdir().unwrap();
        let (st, _) = store(d.path());
        st.opened();
        st.set("color.accent", "#112233").unwrap(); // raw: link, accent and row_vis fail
        assert!(st.adjusted("color.accent") && st.warning("color.accent").is_none());
        assert_eq!(st.get("color.accent").unwrap(), "#112233");
        assert_eq!(st.settings().appearance.active().dark.accent.as_deref(), Some("#112233"));
        st.set("color.text", "#1a1b1b").unwrap();
        assert!(st.adjusted("color.text") && st.warning("color.text").is_none());
        assert_eq!(st.get("color.text").unwrap(), "#1a1b1b", "the failing pick stays in config");
        assert_eq!(st.effective().roles.text, crate::theme::readable::auto_text(Rgba::hex("#1a1b1b").unwrap()), "and Auto shows");
        st.set("color.accent", "#39ff14").unwrap(); // carried by the derived colors
        assert!(!st.adjusted("color.accent") && st.warning("color.accent").is_none());
        st.set("color.text", "auto").unwrap();
        assert!(!st.adjusted("color.text"), "Auto chosen is not an adjustment");
        assert!(!st.adjusted("precapture"));
    }
    /// The fallback the window wears: the active palette's own roles for the edit slot, whatever is overridden; an
    /// unknown palette's are Graphite's.
    #[test]
    fn builtin_is_the_active_palettes_own_roles_for_the_edit_slot() {
        let d = tempdir().unwrap();
        let (st, _) = store(d.path());
        st.set("appearance.palette", "clay").unwrap();
        st.set("appearance.editing", "light").unwrap();
        st.set("color.bg", "#1a1b1b").unwrap();
        assert_eq!(st.builtin(), by_id("clay").unwrap().light);
        st.set("appearance.editing", "dark").unwrap();
        assert_eq!(st.builtin(), by_id("clay").unwrap().dark);
        let mut s = Settings::default();
        s.appearance.palette = "neon".into();
        let unknown = SettingsStore::new(s, d.path().join("other.toml"), Box::new(Rec(Rc::default())));
        unknown.set_system_dark(|| true);
        unknown.opened();
        assert_eq!(unknown.builtin(), by_id("graphite").unwrap().dark);
    }
    #[test]
    fn a_broken_file_is_kept_as_bad_before_the_first_write() {
        let d = tempdir().unwrap();
        let p = d.path().join("settings.toml");
        std::fs::write(&p, "hotkey = = 3").unwrap();
        let (st, _) = store(d.path());
        st.set("precapture", "false").unwrap();
        st.flush().unwrap();
        assert_eq!(std::fs::read_to_string(d.path().join("settings.toml.bad")).unwrap(), "hotkey = = 3");
        assert!(st.notice().unwrap().contains("settings.toml.bad"));
        assert!(!Settings::load(&p).unwrap().precapture);
    }
    #[test]
    fn a_malformed_appearance_table_is_backed_up_too() {
        let d = tempdir().unwrap();
        let p = d.path().join("settings.toml");
        let text = "hotkey = \"Cmd+J\"\n[appearance]\nmode = 3\n[appearance.overrides.clay.dark]\naccent = \"#112233\"\n";
        std::fs::write(&p, text).unwrap();
        let st = SettingsStore::new(Settings::load(&p).unwrap(), p.clone(), Box::new(Rec(Default::default())));
        st.set("precapture", "false").unwrap();
        st.flush().unwrap();
        assert_eq!(std::fs::read_to_string(d.path().join("settings.toml.bad")).unwrap(), text);
        st.set("precapture", "true").unwrap();
        std::fs::remove_file(d.path().join("settings.toml.bad")).unwrap();
        std::fs::write(&p, text).unwrap();
        st.flush().unwrap();
        assert!(!d.path().join("settings.toml.bad").exists(), "only before the first write");
    }
    /// A newer build's value loads as its default and keeps the rest, and the first save keeps the file as `.bad`.
    #[test]
    fn a_newer_builds_value_keeps_the_rest_and_the_file_as_bad() {
        let d = tempdir().unwrap();
        let p = d.path().join("settings.toml");
        let text = "drafts_keep = 5\nresults_placement = \"shorten\"\n";
        std::fs::write(&p, text).unwrap();
        let st = SettingsStore::new(Settings::load(&p).unwrap(), p.clone(), Box::new(Rec(Default::default())));
        assert_eq!((st.get("drafts_keep").unwrap().as_str(), st.settings().results_placement), ("5", None));
        st.set("precapture", "false").unwrap();
        st.flush().unwrap();
        assert_eq!(std::fs::read_to_string(d.path().join("settings.toml.bad")).unwrap(), text);
        assert!(st.notice().unwrap().contains("settings.toml.bad"), "{:?}", st.notice());
        let s = Settings::load(&p).unwrap();
        assert_eq!((s.drafts_keep, s.precapture), (5, false));
    }

    #[test]
    fn a_broken_file_that_cannot_be_kept_aside_is_not_overwritten() {
        let d = tempdir().unwrap();
        let p = d.path().join("settings.toml");
        std::fs::write(&p, "hotkey = = 3").unwrap();
        std::fs::create_dir(d.path().join("settings.toml.bad")).unwrap();
        let (st, _) = store(d.path());
        st.set("precapture", "false").unwrap();
        assert!(st.flush().is_err() && st.dirty());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "hotkey = = 3");
        assert_eq!(st.notice().as_deref(), Some(SAVE_FAILED));
    }
    #[test]
    fn a_file_that_is_not_utf8_is_moved_aside_and_the_save_goes_through() {
        let d = tempdir().unwrap();
        let p = d.path().join("settings.toml");
        let bytes = b"hotkey = \"\xff\xfe\"\n";
        std::fs::write(&p, bytes).unwrap();
        let (st, _) = store(d.path());
        st.set("precapture", "false").unwrap();
        st.flush().unwrap();
        assert_eq!(std::fs::read(d.path().join("settings.toml.bad")).unwrap(), bytes);
        assert!(st.notice().unwrap().contains("settings.toml.bad"), "{:?}", st.notice());
        assert!(!Settings::load(&p).unwrap().precapture);
    }
    #[cfg(unix)]
    #[test]
    fn the_kept_notice_outlives_a_failed_save() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempdir().unwrap();
        std::fs::write(d.path().join("settings.toml"), "hotkey = = 3").unwrap();
        let (st, _) = store(d.path());
        st.set("precapture", "false").unwrap();
        st.flush().unwrap();
        let perm = |mode| std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(mode)).unwrap();
        perm(0o555);
        st.set("precapture", "true").unwrap();
        let failed = st.flush();
        perm(0o755);
        assert!(failed.is_err() && st.notice().as_deref() == Some(SAVE_FAILED), "{:?}", st.notice());
        st.flush().unwrap();
        assert!(st.notice().unwrap().contains("settings.toml.bad"), "{:?}", st.notice());
    }
    #[test]
    fn a_failed_save_keeps_the_value_and_retries() {
        let d = tempdir().unwrap();
        let blocker = d.path().join("f");
        std::fs::write(&blocker, "").unwrap();
        let log = Rc::new(RefCell::new(vec![]));
        let st = SettingsStore::new(Settings::default(), blocker.join("settings.toml"), Box::new(Rec(log.clone())));
        st.set("precapture", "false").unwrap();
        assert!(st.flush().is_err() && st.dirty());
        assert_eq!(st.notice().as_deref(), Some("Settings couldn't be saved · Nōtrino retries on your next change"));
        assert_eq!(st.get("precapture").unwrap(), "false");
        std::fs::remove_file(&blocker).unwrap();
        st.flush().unwrap();
        assert!(!st.dirty() && st.notice().is_none(), "the retry saved and cleared the notice");
    }
    #[test]
    fn hand_edits_are_picked_up_unless_a_change_is_pending() {
        let d = tempdir().unwrap();
        let p = d.path().join("settings.toml");
        let (st, log) = store(d.path());
        st.set("drafts_keep", "3").unwrap();
        st.flush().unwrap();
        write_later(&p, "drafts_keep = 5\nfuture_key = 1\n"); // sets an mtime 2 s ahead
        assert!(st.reload_if_changed());
        assert_eq!(st.get("drafts_keep").unwrap(), "5");
        assert_eq!(log.borrow().last().unwrap(), "*");
        st.set("drafts_keep", "6").unwrap();
        write_later(&p, "drafts_keep = 9\nfuture_key = 1\n");
        assert!(!st.reload_if_changed(), "a pending change wins");
        st.flush().unwrap();
        assert_eq!(Settings::load(&p).unwrap().drafts_keep, 6);
        let t = std::fs::read_to_string(&p).unwrap();
        assert!(t.contains("future_key = 1"), "an unknown key survives the save: {t}");
    }
    #[test]
    fn a_broken_hand_edit_is_left_alone_and_kept_as_bad_by_the_next_save() {
        let d = tempdir().unwrap();
        let p = d.path().join("settings.toml");
        let (st, log) = store(d.path());
        st.set("drafts_keep", "3").unwrap();
        st.flush().unwrap();
        write_later(&p, "drafts_keep = = 9\n");
        assert!(!st.reload_if_changed());
        assert!(!st.reload_if_changed(), "reported once");
        assert_eq!((st.get("drafts_keep").unwrap().as_str(), log.borrow().len()), ("3", 1));
        st.set("drafts_keep", "4").unwrap();
        st.flush().unwrap();
        assert_eq!(std::fs::read_to_string(d.path().join("settings.toml.bad")).unwrap(), "drafts_keep = = 9\n");
        assert_eq!(Settings::load(&p).unwrap().drafts_keep, 4);
    }
    /// A hand edit made while Settings stays open, with nothing pending, is merged before the next change (a set, a
    /// revert or Revert palette) instead of being overwritten by it.
    #[test]
    fn a_hand_edit_made_while_open_is_merged_before_the_next_change() {
        let d = tempdir().unwrap();
        let p = d.path().join("settings.toml");
        let (st, log) = store(d.path());
        st.set("drafts_keep", "3").unwrap();
        st.flush().unwrap();
        write_later(&p, "drafts_keep = 5\nprecapture = false\n");
        st.set("ocr_enabled", "false").unwrap();
        assert_eq!(log.borrow()[1..], ["*", "ocr_enabled"], "the edit applied first");
        st.flush().unwrap();
        let s = Settings::load(&p).unwrap();
        assert_eq!((s.drafts_keep, s.precapture, s.ocr_enabled), (5, false, false));
        write_later(&p, "drafts_keep = 7\nocr_enabled = false\n");
        st.revert("ocr_enabled").unwrap();
        st.flush().unwrap();
        let s = Settings::load(&p).unwrap();
        assert_eq!((s.drafts_keep, s.ocr_enabled), (7, true));
        write_later(&p, "drafts_keep = 8\n[appearance.overrides.graphite.dark]\naccent = \"#112233\"\n");
        st.revert_palette();
        st.flush().unwrap();
        let s = Settings::load(&p).unwrap();
        assert_eq!(s.drafts_keep, 8);
        assert!(s.appearance.overrides.is_empty(), "the hand-added override was reverted too");
    }

    /// A broken hand edit made while Settings stays open is kept as `.bad` by the next change's save, and the footer
    /// says so; the file then holds what the window had plus the change.
    #[test]
    fn a_broken_hand_edit_made_while_open_is_kept_as_bad_by_the_next_change() {
        let d = tempdir().unwrap();
        let p = d.path().join("settings.toml");
        let (st, _) = store(d.path());
        st.set("drafts_keep", "3").unwrap();
        st.flush().unwrap();
        write_later(&p, "drafts_keep = = 9\n");
        st.set("precapture", "false").unwrap();
        st.flush().unwrap();
        assert_eq!(std::fs::read_to_string(d.path().join("settings.toml.bad")).unwrap(), "drafts_keep = = 9\n");
        assert!(st.notice().unwrap().contains("settings.toml.bad"), "{:?}", st.notice());
        let s = Settings::load(&p).unwrap();
        assert_eq!((s.drafts_keep, s.precapture), (3, false));
    }

    #[test]
    fn a_changed_folder_waits_for_a_relaunch() {
        let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let d = tempdir().unwrap();
        let st = SettingsStore::new(Settings { root: a.path().into(), ..Default::default() }, d.path().join("settings.toml"), Box::new(Rec(Default::default())));
        assert!(!st.pending_relaunch("root"));
        st.set("root", b.path().to_str().unwrap()).unwrap();
        assert!(st.pending_relaunch("root"));
        st.set("root", a.path().to_str().unwrap()).unwrap();
        assert!(!st.pending_relaunch("root"), "back to the running folder");
        st.set("precapture", "false").unwrap();
        assert!(!st.pending_relaunch("precapture"));
    }

    /// After a fallback the app runs on another folder than the stored one: the stored folder waits for a relaunch (one
    /// tries it again), and the folder in use, under any path, does not.
    #[test]
    fn a_folder_is_pending_against_the_one_the_app_runs_on() {
        let (wanted, running, d) = (tempdir().unwrap(), tempdir().unwrap(), tempdir().unwrap());
        let s = Settings { root: wanted.path().into(), ..Default::default() };
        let st = SettingsStore::new(s, d.path().join("settings.toml"), Box::new(Rec(Default::default()))).running_on(running.path());
        assert!(st.pending_relaunch("root"), "the stored folder isn't the one in use");
        st.set("root", running.path().to_str().unwrap()).unwrap();
        assert!(!st.pending_relaunch("root"), "the folder in use");
        #[cfg(unix)]
        {
            let link = d.path().join("link");
            std::os::unix::fs::symlink(running.path(), &link).unwrap();
            st.set("root", link.to_str().unwrap()).unwrap();
            assert!(!st.pending_relaunch("root"), "the folder in use through a link");
        }
        st.set("root", wanted.path().to_str().unwrap()).unwrap();
        assert!(st.pending_relaunch("root"));
    }

    #[test]
    fn reset_all_restores_every_default_but_the_folder_in_one_apply() {
        let (a, d) = (tempdir().unwrap(), tempdir().unwrap());
        let (st, os, log) = os_store(d.path());
        os.on.set(true);
        for (id, v) in [
            ("root", a.path().to_str().unwrap()),
            ("hotkey", "Alt+KeyJ"),
            ("hotkey_screenshot", "Alt+KeyS"),
            ("precapture", "false"),
            ("appearance.mode", "light"),
            ("color.bg", "#203040"),
            ("haptic", "false"),
            ("check_updates", "false"),
        ] {
            st.set(id, v).unwrap();
        }
        assert!(st.set("hotkey", "KeyK").is_err());
        st.flush().unwrap();
        log.borrow_mut().clear();
        assert!(st.reset_all());
        assert_eq!(*log.borrow(), ["*"]);
        assert_eq!(st.settings(), Settings { root: a.path().into(), ..Settings::default() });
        assert_eq!((os.on.get(), os.sets.get(), st.warning("hotkey")), (true, 0, None), "launch at login is never touched; the old refusal is gone");
        assert!(st.dirty() && st.pending_relaunch("root"));
        st.flush().unwrap();
        let text = std::fs::read_to_string(d.path().join("settings.toml")).unwrap();
        assert!(!text.contains("haptic") && !text.contains("203040"), "{text}");
        log.borrow_mut().clear();
        assert!(!st.reset_all());
        assert!(log.borrow().is_empty() && !st.dirty(), "nothing to reset: no apply, no save");
    }

    #[test]
    fn reset_all_keeps_a_broken_file_as_bad_first() {
        let d = tempdir().unwrap();
        let (st, _) = store(d.path());
        let p = d.path().join("settings.toml");
        write_later(&p, "precapture = false\n= = broken\n");
        st.set("ocr_enabled", "false").unwrap();
        assert!(st.reset_all());
        st.flush().unwrap();
        assert_eq!(std::fs::read_to_string(d.path().join("settings.toml.bad")).unwrap(), "precapture = false\n= = broken\n");
        assert_eq!(Settings::load(&p).unwrap(), Settings::default());
    }

    #[test]
    fn an_action_only_applies_and_a_clean_flush_writes_nothing() {
        let d = tempdir().unwrap();
        let (st, log) = store(d.path());
        st.set("reveal_settings", "").unwrap();
        assert_eq!(*log.borrow(), ["reveal_settings"]);
        assert!(!st.dirty());
        st.flush().unwrap();
        assert!(!d.path().join("settings.toml").exists());
    }

    #[test]
    fn reveal_log_only_applies() {
        let d = tempdir().unwrap();
        let (st, log) = store(d.path());
        st.set("reveal_log", "").unwrap();
        assert_eq!(*log.borrow(), ["reveal_log"]);
        assert!(!st.dirty());
    }
}
