use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("parse error: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("serialize error: {0}")]
    Serialize(#[from] toml::ser::Error),
}

/// What the panel does after saving an edit/append to an earlier note.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AfterSave {
    #[default]
    Close,
    List,
}

/// Where the floating panel appears on show.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PanelPosition {
    /// Always the default centered spot.
    #[default]
    Center,
    /// Where the user last dragged it, per display.
    Remember,
}

/// How the floating panel behaves relative to other windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowBehavior {
    /// Stays until dismissed; does not float above other windows.
    Normal,
    /// Hides when it loses focus.
    HideOnClickAway,
    /// Floats above other windows.
    AlwaysOnTop,
}

/// A new install's behavior (and a settings file's that names none): `HideOnClickAway` on Windows (review pick 3),
/// `Normal` elsewhere. A file that names a behavior keeps it.
impl Default for WindowBehavior {
    fn default() -> Self {
        if cfg!(windows) {
            WindowBehavior::HideOnClickAway
        } else {
            WindowBehavior::Normal
        }
    }
}

/// Where the search results go when the room above the panel (near the menu bar) is too small.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ResultsPlacement {
    /// Below the search bar instead.
    Flip,
    /// Still above; the panel moves down to make room.
    Push,
}

/// Where the faint N sits on the panel.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MarkPlace {
    /// Top right, like a title-bar icon.
    #[default]
    Corner,
    /// The center of the footer row.
    Footer,
}

/// How the browse window's dense rows show a note's pictures.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RowPictures {
    /// A small thumbnail of the note's first picture.
    #[default]
    Thumbnail,
    /// A picture glyph, and the count when there is more than one.
    Glyph,
}

/// Where a long note's reading view first shows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NoteOpensAt {
    /// Scrolled to the end, where typing goes.
    #[default]
    End,
    /// Scrolled to the top.
    Top,
}

/// Whether motion is reduced: following the system setting, or forced on or off.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReduceMotion {
    #[default]
    System,
    On,
    Off,
}

/// Which color mode the panel uses.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    /// Follow the system appearance.
    #[default]
    System,
    Light,
    Dark,
}

/// Optional `#rrggbb` overrides for the five color roles in one mode, and `text` may also be `"auto"`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleOverrides {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bg: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub highlight: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
}

impl RoleOverrides {
    pub fn is_empty(&self) -> bool {
        *self == RoleOverrides::default()
    }

    /// Takes each role from `old` where this has none.
    fn fill_from(&mut self, old: RoleOverrides) {
        let RoleOverrides { bg, text, accent, highlight, tag } = old;
        self.bg = self.bg.take().or(bg);
        self.text = self.text.take().or(text);
        self.accent = self.accent.take().or(accent);
        self.highlight = self.highlight.take().or(highlight);
        self.tag = self.tag.take().or(tag);
    }
}

/// One palette's color overrides, for each mode.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlotOverrides {
    #[serde(default, skip_serializing_if = "RoleOverrides::is_empty")]
    pub dark: RoleOverrides,
    #[serde(default, skip_serializing_if = "RoleOverrides::is_empty")]
    pub light: RoleOverrides,
}

impl SlotOverrides {
    pub fn is_empty(&self) -> bool {
        self.dark.is_empty() && self.light.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "AppearanceFile")]
pub struct Appearance {
    #[serde(default = "default_palette")]
    pub palette: String,
    #[serde(default)]
    pub mode: ThemeMode,
    #[serde(default)]
    pub reduce_motion: ReduceMotion,
    /// The panel's opacity, percent (50-100).
    #[serde(default = "default_opacity")]
    pub opacity: u8,
    /// Color overrides keyed by palette id (`[appearance.overrides.<id>.dark]`), so each
    /// palette keeps its own.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub overrides: BTreeMap<String, SlotOverrides>,
}

fn default_palette() -> String {
    "graphite".into()
}

fn default_opacity() -> u8 {
    100
}

impl Default for Appearance {
    fn default() -> Self {
        Appearance {
            palette: default_palette(),
            mode: ThemeMode::System,
            reduce_motion: ReduceMotion::System,
            opacity: default_opacity(),
            overrides: BTreeMap::new(),
        }
    }
}

impl Appearance {
    /// The current palette's overrides (empty if it has none).
    pub fn active(&self) -> SlotOverrides {
        self.overrides.get(&self.palette).cloned().unwrap_or_default()
    }

    /// The current palette's overrides, created empty if missing.
    pub fn active_mut(&mut self) -> &mut SlotOverrides {
        self.overrides.entry(self.palette.clone()).or_default()
    }
}

/// `[appearance]` as a file may hold it: also the top-level `dark` / `light` tables written
/// before overrides belonged to a palette. Those fold into the file's palette, role by role,
/// where the new form has no value, and are never written back.
#[derive(Deserialize)]
struct AppearanceFile {
    #[serde(default = "default_palette")]
    palette: String,
    #[serde(default)]
    mode: ThemeMode,
    #[serde(default)]
    reduce_motion: ReduceMotion,
    #[serde(default = "default_opacity")]
    opacity: u8,
    #[serde(default)]
    overrides: BTreeMap<String, SlotOverrides>,
    #[serde(default)]
    dark: RoleOverrides,
    #[serde(default)]
    light: RoleOverrides,
}

impl From<AppearanceFile> for Appearance {
    fn from(f: AppearanceFile) -> Self {
        let mut a = Appearance { palette: f.palette, mode: f.mode, reduce_motion: f.reduce_motion, opacity: f.opacity, overrides: f.overrides };
        if !f.dark.is_empty() || !f.light.is_empty() {
            let slot = a.active_mut();
            slot.dark.fill_from(f.dark);
            slot.light.fill_from(f.light);
        }
        a
    }
}

fn one_line(e: &impl std::fmt::Display) -> String {
    e.to_string().split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A malformed `[appearance]` must not discard the user's other settings, nor its own valid
/// fields: each field that does not load is reported and left at its default.
/// (`Settings::check` reports what this hides.)
fn lenient_appearance<'de, D>(d: D) -> Result<Appearance, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let toml::Value::Table(mut t) = toml::Value::deserialize(d)? else {
        log::warn!("[appearance] is not a table; using defaults");
        return Ok(Appearance::default());
    };
    let keys: Vec<String> = t.keys().cloned().collect();
    for k in keys {
        let one: toml::Table = t.get(&k).map(|v| (k.clone(), v.clone())).into_iter().collect();
        if let Err(e) = toml::Value::Table(one).try_into::<AppearanceFile>() {
            log::warn!("[appearance] {k} ignored ({}); using its default", one_line(&e));
            t.remove(&k);
        }
    }
    Ok(toml::Value::Table(t).try_into::<Appearance>().unwrap_or_else(|e| {
        log::warn!("[appearance] ignored ({}); using defaults", one_line(&e));
        Appearance::default()
    }))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default = "default_root")]
    pub root: PathBuf,
    #[serde(default = "default_hotkey")]
    pub hotkey: String,
    #[serde(default = "default_drafts_keep")]
    pub drafts_keep: usize,
    #[serde(default = "default_drafts_days")]
    pub drafts_days: u32,
    /// The days a deleted note waits in Recently Deleted (`<hidden>/trash`, `deleted`) before it goes to the Trash
    /// (0–90); 0 sends it straight there. This Mac's own number: nothing about it is kept in the notes folder.
    #[serde(default = "default_deleted_days")]
    pub deleted_days: u32,
    #[serde(default)]
    pub screenshot_default: bool,
    #[serde(default = "default_ocr_enabled")]
    pub ocr_enabled: bool,
    /// Empty means unset.
    #[serde(default)]
    pub hotkey_screenshot: String,
    /// Capture a screenshot in the background each time the panel shows (only if permission is already granted).
    #[serde(default = "default_precapture")]
    pub precapture: bool,
    #[serde(default)]
    pub after_save_earlier: AfterSave,
    #[serde(default)]
    pub panel_position: PanelPosition,
    /// Files written before the American spelling still load (`window_behaviour`).
    #[serde(default, alias = "window_behaviour")]
    pub window_behavior: WindowBehavior,
    /// The tallest the history and search lists grow, in px (200–800).
    #[serde(default = "default_max_list_h")]
    pub max_list_h: u32,
    /// `None` uses motion.toml's value (as do `haptic` and `scrub_speed`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub results_placement: Option<ResultsPlacement>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub haptic: Option<bool>,
    /// The ⌥-scroll multiplier (2–16).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scrub_speed: Option<u32>,
    /// Show the menu-bar icon. Nōtrino shows it anyway while its main shortcut isn't working (or the notes folder fell
    /// back at launch), so the app stays reachable.
    #[serde(default = "default_menu_bar_icon")]
    pub menu_bar_icon: bool,
    /// Spelling squiggles in the panel's editor.
    #[serde(default = "default_spell_check")]
    pub spell_check: bool,
    /// Where the panel's faint N sits: `"corner"` (default) or `"footer"`. A hand edit only (no Settings row).
    #[serde(default)]
    pub mark_place: MarkPlace,
    /// How the browse window's Rows view shows a note's pictures: `"thumbnail"` (default) or `"glyph"`.
    #[serde(default)]
    pub row_pictures: RowPictures,
    /// Where a long note opened from the list first shows: `"end"` (default) or `"top"`.
    #[serde(default)]
    pub note_opens_at: NoteOpensAt,
    /// Check for a newer Nōtrino about a minute after launch and then every day. "Check for Updates…" works either way.
    #[serde(default = "default_check_updates")]
    pub check_updates: bool,
    // Tables after scalars.
    #[serde(default, deserialize_with = "lenient_appearance")]
    pub appearance: Appearance,
}

/// `~/Notrino`: ASCII, so it is easy to type in a terminal. A stored `root` is never rewritten to it.
fn default_root() -> PathBuf {
    crate::places::home_dir().unwrap_or_else(|| PathBuf::from(".")).join("Notrino")
}
fn default_hotkey() -> String {
    "CmdOrCtrl+Shift+Space".into()
}
fn default_drafts_keep() -> usize {
    10
}
fn default_drafts_days() -> u32 {
    7
}
fn default_deleted_days() -> u32 {
    30
}
fn default_ocr_enabled() -> bool {
    true
}
fn default_precapture() -> bool {
    true
}
fn default_max_list_h() -> u32 {
    420
}
fn default_menu_bar_icon() -> bool {
    true
}
fn default_spell_check() -> bool {
    true
}
fn default_check_updates() -> bool {
    true
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            root: default_root(),
            hotkey: default_hotkey(),
            drafts_keep: default_drafts_keep(),
            drafts_days: default_drafts_days(),
            deleted_days: default_deleted_days(),
            screenshot_default: false,
            ocr_enabled: default_ocr_enabled(),
            hotkey_screenshot: String::new(),
            precapture: default_precapture(),
            after_save_earlier: AfterSave::Close,
            panel_position: PanelPosition::Center,
            window_behavior: WindowBehavior::default(),
            max_list_h: default_max_list_h(),
            results_placement: None,
            haptic: None,
            scrub_speed: None,
            menu_bar_icon: default_menu_bar_icon(),
            spell_check: default_spell_check(),
            mark_place: MarkPlace::Corner,
            row_pictures: RowPictures::Thumbnail,
            note_opens_at: NoteOpensAt::End,
            check_updates: default_check_updates(),
            appearance: Appearance::default(),
        }
    }
}

/// Every field this build writes, each `Option` set, so `save` can tell a key it does not know
/// (kept) from one that was cleared (dropped). Full literals, so a new field must be added here.
/// The override map has `ours`'s palette entries, each with every role.
fn shape(ours: &Settings) -> Settings {
    let d = Settings::default();
    let all = || RoleOverrides { bg: Some(String::new()), text: Some(String::new()), accent: Some(String::new()), highlight: Some(String::new()), tag: Some(String::new()) };
    let slot = SlotOverrides { dark: all(), light: all() };
    let a = d.appearance;
    Settings {
        root: d.root,
        hotkey: d.hotkey,
        drafts_keep: d.drafts_keep,
        drafts_days: d.drafts_days,
        deleted_days: d.deleted_days,
        screenshot_default: d.screenshot_default,
        ocr_enabled: d.ocr_enabled,
        hotkey_screenshot: d.hotkey_screenshot,
        precapture: d.precapture,
        after_save_earlier: d.after_save_earlier,
        panel_position: d.panel_position,
        window_behavior: d.window_behavior,
        max_list_h: d.max_list_h,
        results_placement: Some(ResultsPlacement::Flip),
        haptic: Some(true),
        scrub_speed: Some(8),
        menu_bar_icon: d.menu_bar_icon,
        spell_check: d.spell_check,
        mark_place: d.mark_place,
        row_pictures: d.row_pictures,
        note_opens_at: d.note_opens_at,
        check_updates: d.check_updates,
        appearance: Appearance {
            palette: a.palette,
            mode: a.mode,
            reduce_motion: a.reduce_motion,
            opacity: a.opacity,
            overrides: ours.appearance.overrides.keys().map(|id| (id.clone(), slot.clone())).collect(),
        },
    }
}

/// Where a save to `path` lands: `path` itself, or for a symlink the file it points at (so the
/// atomic rename replaces that file, not the link). A link whose file is gone resolves one
/// level, so the save recreates that file.
fn through_link(path: &Path) -> PathBuf {
    if !std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        return path.to_path_buf();
    }
    std::fs::canonicalize(path).unwrap_or_else(|_| match std::fs::read_link(path) {
        Ok(to) => path.parent().map_or_else(|| to.clone(), |dir| dir.join(&to)),
        Err(_) => path.to_path_buf(),
    })
}

/// Keys `save` never copies from the file as unknown: old spellings this build rewrites, and
/// override entries gone from memory (so "Revert palette" stays reverted).
fn never_carried(path: &[&str]) -> bool {
    matches!(path, ["window_behaviour"] | ["appearance", "dark" | "light" | "overrides"] | ["appearance", "overrides", _])
}

/// Adds to `ours` each key of `existing` that `shape` lacks at the same level, recursing where
/// both are tables (creating the table in `ours` only if something is carried into it).
/// `at` is the path of the current level.
fn carry_unknown(ours: &mut toml::Table, existing: toml::Table, shape: &toml::Table, at: &[&str]) {
    for (k, v) in existing {
        let here = [at, &[k.as_str()]].concat();
        match (shape.get(&k), v) {
            (None, v) if !never_carried(&here) => {
                ours.entry(k.clone()).or_insert(v);
            }
            (Some(toml::Value::Table(sh)), toml::Value::Table(old)) => {
                let created = !ours.contains_key(&k);
                if let toml::Value::Table(o) = ours.entry(k.clone()).or_insert_with(|| toml::Table::new().into()) {
                    carry_unknown(o, old, sh, &here);
                    if created && o.is_empty() {
                        ours.remove(&k);
                    }
                }
            }
            _ => {}
        }
    }
}

impl Settings {
    /// The settings in `path` (defaults if it is missing), clamped to their ranges. Text that is
    /// not TOML is an error; a field that does not load is not (see `lenient`).
    pub fn load(path: &Path) -> Result<Settings, ConfigError> {
        match std::fs::read_to_string(path) {
            Ok(s) => Ok(Settings::lenient(&s)?.sanitized()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Settings::default()),
            Err(e) => Err(e.into()),
        }
    }

    /// Clamps the numbers to their ranges and drops empty override entries.
    pub fn sanitized(mut self) -> Settings {
        self.max_list_h = self.max_list_h.clamp(200, 800);
        self.drafts_keep = self.drafts_keep.clamp(1, 50);
        self.drafts_days = self.drafts_days.clamp(1, 90);
        self.deleted_days = self.deleted_days.min(90);
        self.scrub_speed = self.scrub_speed.map(|v| v.clamp(2, 16));
        self.appearance.overrides.retain(|_, o| !o.is_empty());
        self
    }

    /// `text` as settings, field by field: like `[appearance]`, a top-level field that does not
    /// load (a newer build's choice, a fraction where a whole number goes) is reported on stderr
    /// and left at its default, and the others load. Of `window_behavior` and the old
    /// `window_behaviour`, a bad one goes like any bad field; when both load, the American
    /// spelling wins. (`check` reports all of this.)
    fn lenient(text: &str) -> Result<Settings, ConfigError> {
        let mut t: toml::Table = text.parse()?;
        let keys: Vec<String> = t.keys().filter(|k| *k != "appearance").cloned().collect();
        for k in keys {
            let one: toml::Table = t.get(&k).map(|v| (k.clone(), v.clone())).into_iter().collect();
            if let Err(e) = toml::Value::Table(one).try_into::<Settings>() {
                log::warn!("settings {k} ignored ({}); using its default", one_line(&e));
                t.remove(&k);
            }
        }
        if t.contains_key("window_behavior") && t.remove("window_behaviour").is_some() {
            log::warn!("settings window_behaviour ignored (window_behavior is set)");
        }
        Ok(toml::Value::Table(t).try_into::<Settings>()?)
    }

    /// What the lenient loader hides: an error if `text` is not TOML, does not load as
    /// `Settings`, or has an `[appearance]` field that does not load. Unknown keys are fine.
    pub fn check(text: &str) -> Result<(), String> {
        let t: toml::Table = text.parse().map_err(|e: toml::de::Error| e.to_string())?;
        // Strict `[appearance]` first, so a bad one errors before the lenient loader prints.
        if let Some(a) = t.get("appearance") {
            a.clone().try_into::<Appearance>().map_err(|e| format!("[appearance]: {e}"))?;
        }
        toml::from_str::<Settings>(text).map(|_| ()).map_err(|e| e.to_string())
    }

    /// Writes atomically, merged into the file already at `path`: keys this build does not
    /// know (a newer build's, or hand-written) survive; cleared and old-form keys do not.
    /// A file that is not TOML is replaced; one that cannot be read (permissions, not UTF-8)
    /// is an error and is left untouched. A symlinked `path` (a dotfiles setup) writes the
    /// file it points at and stays a link.
    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        let path = &through_link(path);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let existing = match std::fs::read_to_string(path) {
            Ok(text) => text.parse::<toml::Table>().unwrap_or_default(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => toml::Table::new(),
            Err(e) => return Err(e.into()),
        };
        let ours_settings = self.clone().sanitized();
        let mut ours = toml::Table::try_from(&ours_settings)?;
        carry_unknown(&mut ours, existing, &toml::Table::try_from(&shape(&ours_settings))?, &[]);
        crate::fsutil::atomic_write(path, toml::to_string_pretty(&ours)?.as_bytes())?;
        Ok(())
    }

    /// `settings.toml` in the config home ([`home`]).
    pub fn default_path() -> PathBuf {
        home().join("settings.toml")
    }
}

/// The per-user config folder in `places::config_dir()` (`~/Library/Application Support/Notrino`
/// on macOS): settings, Nōtrino's state, panel positions and motion tuning.
pub const HOME: &str = "Notrino";
/// The config folder older builds (and the Tauri app) use. [`migrate_home`] copies it to [`HOME`]
/// once and never changes it, so it stays as their backup.
pub const LEGACY_HOME: &str = "jot";
/// Where [`migrate_home_in`] builds the copy before one rename makes it [`HOME`].
const MIGRATING: &str = ".Notrino.migrating";
/// A `.Notrino.migrating` last modified longer ago than this is a crash's leftover, not a copy in
/// progress: [`migrate_home_in`] removes it, lock or not. A younger one is left alone.
pub const MIGRATING_STALE: std::time::Duration = std::time::Duration::from_secs(60);

/// The folder [`home`] looks in. [`migrate_home`] copies nothing without a config dir.
fn config_base() -> PathBuf {
    crate::places::config_dir().unwrap_or_else(|| PathBuf::from("."))
}

/// The config home in `base`: `base/Notrino`, unless that is not a folder and `base/jot` is still
/// the one in use (not copied yet, or the copy failed): a folder, or a link (even one whose target
/// is missing) while nothing is named `Notrino`. Then it is `base/jot`. It only reads.
pub fn home_in(base: &Path) -> PathBuf {
    let (home, legacy) = (base.join(HOME), base.join(LEGACY_HOME));
    let in_use = legacy.is_dir() || (!exists_as_entry(&home) && is_link(&legacy));
    if home.is_dir() || !in_use {
        home
    } else {
        legacy
    }
}

/// True when something (a link included, even a dangling one) is named `p`.
fn exists_as_entry(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok()
}

/// True when `p` is a symlink, whether or not its target resolves.
fn is_link(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink())
}

/// The config home: [`home_in`] the config dir.
pub fn home() -> PathBuf {
    home_in(&config_base())
}

/// [`home`], or `None` when the OS gives no config dir (where [`home`] would use the working
/// directory). Launch checks it before anything reads [`home`].
pub fn try_home() -> Option<PathBuf> {
    crate::places::config_dir().map(|base| home_in(&base))
}

/// Copies `base/jot` to `base/Notrino` once. `Ok(false)` when there is nothing to do: something
/// named `Notrino` is already there, or `jot` is neither a folder nor (on Unix) a link. On Unix a
/// linked `jot` makes `Notrino` a link with the same target, even when the target is missing (a
/// volume not mounted yet): a write then fails through the link, as it did through `jot`, rather
/// than making a real, empty `Notrino/` that would hide the settings for good. Otherwise the copy
/// is built in `base/.Notrino.migrating` (a leftover older than [`MIGRATING_STALE`] is removed first) and
/// renamed to `Notrino`, so `Notrino` appears whole or not at all. Files are fsynced, links are
/// made again with the same target (copied as files off Unix), subfolders are copied, each folder
/// keeps its permissions (on Unix), and temp leftovers (`fsutil::is_temp_leftover`) stay behind.
/// On an `Err` the half-made copy is removed and [`home_in`] stays `jot`. `jot` itself is never
/// changed.
///
/// Two launches at once take turns on a lock on `base`. One that can't have it within
/// [`LOCK_WAIT`] (something else keeps it) goes on without it. A `.Notrino.migrating` already there
/// and younger than [`MIGRATING_STALE`] is never removed, lock or not (it may be another launch's
/// copy in progress): the copy fails instead, and `jot` stays in use for this launch.
pub fn migrate_home_in(base: &Path) -> std::io::Result<bool> {
    migrate_home_in_at(base, std::time::SystemTime::now())
}

/// [`migrate_home_in`] with the clock given: a leftover is stale when nothing in it changed in
/// the [`MIGRATING_STALE`] before `now`.
fn migrate_home_in_at(base: &Path, now: std::time::SystemTime) -> std::io::Result<bool> {
    let (home, legacy) = (base.join(HOME), base.join(LEGACY_HOME));
    let linked = cfg!(unix) && is_link(&legacy);
    if exists_as_entry(&home) || !(linked || legacy.is_dir()) {
        return Ok(false);
    }
    // Two launches at once must not share `.Notrino.migrating`: the second waits (up to `LOCK_WAIT`), then sees
    // `Notrino`.
    let _held = lock_folder(base);
    if exists_as_entry(&home) {
        return Ok(false);
    }
    #[cfg(unix)]
    if linked {
        std::os::unix::fs::symlink(std::fs::read_link(&legacy)?, &home)?;
        crate::fsutil::sync_dir(base);
        return Ok(true);
    }
    let tmp = base.join(MIGRATING);
    if is_stale(&tmp, now) {
        // A crash's leftover, whether or not we hold the lock: nothing is still copying into it.
        if let Err(e) = remove_migrating(&tmp) {
            log::warn!("{MIGRATING} could not be removed ({e}); settings stay in jot for this launch");
            return Err(e);
        }
    }
    // One younger than `MIGRATING_STALE` may be another launch's copy in progress: it is left
    // alone, so this fails, and `jot` stays in use for this launch.
    std::fs::create_dir(&tmp)?;
    match copy_tree(&legacy, &tmp).and_then(|()| std::fs::rename(&tmp, &home)) {
        Ok(()) => {
            crate::fsutil::sync_dir(base);
            Ok(true)
        }
        Err(e) => {
            let _ = remove_migrating(&tmp);
            Err(e)
        }
    }
}

/// [`migrate_home_in`] the config dir. Launch runs it before anything reads the config home.
pub fn migrate_home() -> std::io::Result<bool> {
    migrate_home_from(crate::places::config_dir().as_deref())
}

/// [`migrate_home_in`] `base`, then says on stderr when `jot` stays in use for good
/// ([`pinned_to_jot`]). With no config dir (`None`) there is nothing to copy: `Ok(false)`.
fn migrate_home_from(base: Option<&Path>) -> std::io::Result<bool> {
    let Some(base) = base else { return Ok(false) };
    let r = migrate_home_in(base);
    if let Some(said) = pinned_to_jot(base) {
        log::warn!("{said}");
    }
    r
}

/// The stderr line for something named `Notrino` that is no folder (a file, a dangling link)
/// beside a `jot` still in use: no copy is ever made then, so `jot` is used until it is moved
/// away. `None` otherwise.
fn pinned_to_jot(base: &Path) -> Option<String> {
    let (home, legacy) = (base.join(HOME), base.join(LEGACY_HOME));
    (exists_as_entry(&home) && !home.is_dir() && home_in(base) == legacy).then(|| {
        format!("notrino: {} is not a folder, so settings stay in {} until it is moved away", home.display(), legacy.display())
    })
}

/// How long [`migrate_home_in`] waits for another holder of the config dir's lock before going on
/// without it.
const LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// An exclusive advisory lock on the folder `dir`, held until the file is dropped. Another holder
/// is waited for up to [`LOCK_WAIT`] (tried again every 50 ms), so a lock something else keeps
/// never hangs launch. `None` when it can't be had (the caller goes on without it), said on stderr.
fn lock_folder(dir: &Path) -> Option<std::fs::File> {
    #[cfg(unix)]
    {
        use std::fs::TryLockError;
        let why = match std::fs::File::open(dir) {
            Err(e) => e.to_string(),
            Ok(f) => {
                let until = std::time::Instant::now() + LOCK_WAIT;
                loop {
                    match f.try_lock() {
                        Ok(()) => return Some(f),
                        Err(TryLockError::WouldBlock) if std::time::Instant::now() < until => {
                            std::thread::sleep(std::time::Duration::from_millis(50))
                        }
                        Err(TryLockError::WouldBlock) => break format!("held elsewhere past {LOCK_WAIT:?}"),
                        Err(TryLockError::Error(e)) => break e.to_string(),
                    }
                }
            }
        };
        log::warn!("{} not locked ({why}); copying the settings without the lock", dir.display());
        None
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        None
    }
}

/// The most entries [`newest_change`] looks at before it gives up and calls the tree fresh.
const STALE_WALK_LIMIT: usize = 5000;

/// The newest mtime of `p` and everything under it (links not followed). `None` when something
/// can't be read or the tree has more than [`STALE_WALK_LIMIT`] entries.
fn newest_change(p: &Path, seen: &mut usize) -> Option<std::time::SystemTime> {
    *seen += 1;
    if *seen > STALE_WALK_LIMIT {
        return None;
    }
    let m = std::fs::symlink_metadata(p).ok()?;
    let mut newest = m.modified().ok()?;
    if m.is_dir() {
        for e in std::fs::read_dir(p).ok()? {
            newest = newest.max(newest_change(&e.ok()?.path(), seen)?);
        }
    }
    Some(newest)
}

/// True when `tmp` is there and nothing in it (a directory's own mtime shows only its direct
/// entries, so the whole tree is looked at) changed in the [`MIGRATING_STALE`] before `now`.
/// A tree that can't be read in full, or is too big, counts as fresh.
fn is_stale(tmp: &Path, now: std::time::SystemTime) -> bool {
    newest_change(tmp, &mut 0)
        .and_then(|t| now.duration_since(t).ok())
        .is_some_and(|age| age > MIGRATING_STALE)
}

/// Gives every folder under `dir` (and `dir`) owner `rwx`, links not followed, so a read-only
/// folder copied from `jot` can't block removing the tree. Best effort.
#[cfg(unix)]
fn make_removable(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let Ok(m) = std::fs::symlink_metadata(dir) else { return };
    if !m.is_dir() {
        return;
    }
    let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(m.permissions().mode() | 0o700));
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            make_removable(&e.path());
        }
    }
}

/// Removes `base/.Notrino.migrating` (only ever that folder) and what is in it, if it is there.
fn remove_migrating(tmp: &Path) -> std::io::Result<()> {
    debug_assert_eq!(tmp.file_name(), Some(std::ffi::OsStr::new(MIGRATING)));
    #[cfg(unix)]
    make_removable(tmp);
    match std::fs::symlink_metadata(tmp) {
        Ok(m) if m.is_dir() => std::fs::remove_dir_all(tmp),
        Ok(_) => std::fs::remove_file(tmp),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// Copies what is in the folder `from` into the new, empty folder `to`, for [`migrate_home_in`].
/// Each folder gets its source's permissions (on Unix) once its contents are in.
fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    for e in std::fs::read_dir(from)? {
        let e = e?;
        let name = e.file_name();
        if crate::fsutil::is_temp_leftover(&name.to_string_lossy()) {
            continue;
        }
        let (src, dst, kind) = (e.path(), to.join(&name), e.file_type()?);
        if kind.is_dir() {
            std::fs::create_dir(&dst)?;
            copy_tree(&src, &dst)?;
        } else if kind.is_symlink() {
            #[cfg(unix)]
            std::os::unix::fs::symlink(std::fs::read_link(&src)?, &dst)?;
            #[cfg(not(unix))]
            copy_file(&src, &dst)?;
        } else if kind.is_file() {
            copy_file(&src, &dst)?;
        }
        // Anything else (a socket, a pipe) is not config and stays behind.
    }
    #[cfg(unix)]
    std::fs::set_permissions(to, std::fs::metadata(from)?.permissions())?;
    crate::fsutil::sync_dir(to);
    Ok(())
}

/// Copies the file `from` to `to` (contents and permissions) and fsyncs it.
fn copy_file(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::copy(from, to)?;
    crate::fsutil::open_to_flush(to)?.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn text_auto_round_trips() {
        let mut s = Settings::default();
        s.appearance.active_mut().dark.text = Some("auto".into());
        let text = toml::to_string_pretty(&s).unwrap();
        assert!(text.contains("text = \"auto\""));
        assert_eq!(toml::from_str::<Settings>(&text).unwrap(), s);
    }

    fn defaults() -> Settings {
        Settings {
            root: crate::places::home_dir().unwrap().join("Notrino"),
            hotkey: "CmdOrCtrl+Shift+Space".into(),
            drafts_keep: 10,
            drafts_days: 7,
            deleted_days: 30,
            screenshot_default: false,
            ocr_enabled: true,
            hotkey_screenshot: String::new(),
            precapture: default_precapture(),
            after_save_earlier: AfterSave::Close,
            panel_position: PanelPosition::Center,
            window_behavior: if cfg!(windows) { WindowBehavior::HideOnClickAway } else { WindowBehavior::Normal },
            max_list_h: 420,
            results_placement: None,
            haptic: None,
            scrub_speed: None,
            menu_bar_icon: true,
            spell_check: true,
            mark_place: MarkPlace::Corner,
            row_pictures: RowPictures::Thumbnail,
            note_opens_at: NoteOpensAt::End,
            check_updates: true,
            appearance: Appearance::default(),
        }
    }

    #[test]
    fn the_default_notes_folder_is_notrino() {
        assert_eq!(Settings::default().root, crate::places::home_dir().unwrap().join("Notrino"));
    }

    #[test]
    fn load_missing_file_returns_defaults() {
        let d = tempdir().unwrap();
        assert_eq!(Settings::load(&d.path().join("nope.toml")).unwrap(), defaults());
    }

    #[test]
    fn roundtrip_save_load() {
        let d = tempdir().unwrap();
        let p = d.path().join("sub/settings.toml");
        let s = Settings { root: "/tmp/x".into(), hotkey: "Alt+K".into(), drafts_keep: 3, drafts_days: 2, deleted_days: 5, screenshot_default: true, ocr_enabled: false, hotkey_screenshot: "Alt+S".into(), precapture: false, after_save_earlier: AfterSave::List, panel_position: PanelPosition::Remember, window_behavior: WindowBehavior::AlwaysOnTop, max_list_h: 300, results_placement: Some(ResultsPlacement::Push), haptic: Some(false), scrub_speed: Some(4), menu_bar_icon: false, spell_check: false, mark_place: MarkPlace::Footer, row_pictures: RowPictures::Glyph, note_opens_at: NoteOpensAt::Top, check_updates: false, appearance: Appearance::default() };
        s.save(&p).unwrap();
        assert_eq!(Settings::load(&p).unwrap(), s);
    }

    #[test]
    fn partial_file_fills_defaults() {
        let d = tempdir().unwrap();
        let p = d.path().join("s.toml");
        std::fs::write(&p, "hotkey = \"Alt+Space\"\n").unwrap();
        let s = Settings::load(&p).unwrap();
        assert_eq!(s.hotkey, "Alt+Space");
        assert_eq!(Settings { hotkey: defaults().hotkey, ..s }, defaults());
    }

    #[test]
    fn old_file_gets_new_defaults() {
        let d = tempdir().unwrap();
        let p = d.path().join("s.toml");
        std::fs::write(&p, "root = \"/tmp/n\"\nhotkey = \"Alt+K\"\ndrafts_keep = 5\ndrafts_days = 3\n").unwrap();
        let s = Settings::load(&p).unwrap();
        assert!(!s.screenshot_default);
        assert!(s.ocr_enabled);
        assert_eq!(s.hotkey_screenshot, "");
        assert!(s.precapture);
        assert_eq!(s.drafts_keep, 5);
    }

    #[test]
    fn settings_after_save_default_close() {
        let d = tempdir().unwrap();
        let p = d.path().join("s.toml");
        std::fs::write(&p, "hotkey = \"Alt+Space\"\n").unwrap();
        assert_eq!(Settings::load(&p).unwrap().after_save_earlier, AfterSave::Close);
        std::fs::write(&p, "after_save_earlier = \"list\"\n").unwrap();
        assert_eq!(Settings::load(&p).unwrap().after_save_earlier, AfterSave::List);
    }

    #[test]
    fn panel_position_default_center_and_backcompat() {
        let d = tempdir().unwrap();
        let p = d.path().join("s.toml");
        // An existing file without the key still loads, as Center.
        std::fs::write(&p, "hotkey = \"Alt+Space\"\nafter_save_earlier = \"list\"\n").unwrap();
        assert_eq!(Settings::load(&p).unwrap().panel_position, PanelPosition::Center);
        std::fs::write(&p, "panel_position = \"remember\"\n").unwrap();
        assert_eq!(Settings::load(&p).unwrap().panel_position, PanelPosition::Remember);
        std::fs::write(&p, "panel_position = \"center\"\n").unwrap();
        assert_eq!(Settings::load(&p).unwrap().panel_position, PanelPosition::Center);
        assert_eq!(Settings::default().panel_position, PanelPosition::Center);
    }

    #[cfg(not(windows))]
    #[test]
    fn window_behavior_defaults_to_normal() {
        let d = tempdir().unwrap();
        let p = d.path().join("s.toml");
        std::fs::write(&p, "hotkey = \"Alt+Space\"\n").unwrap();
        assert_eq!(Settings::load(&p).unwrap().window_behavior, WindowBehavior::Normal);
    }

    #[cfg(windows)]
    #[test]
    fn window_behavior_defaults_to_hide_on_click_away_on_windows() {
        assert_eq!(Settings::default().window_behavior, WindowBehavior::HideOnClickAway);
        assert_eq!(WindowBehavior::default(), WindowBehavior::HideOnClickAway);
    }

    #[test]
    fn window_behavior_roundtrip() {
        let d = tempdir().unwrap();
        let p = d.path().join("s.toml");
        for (b, name) in [(WindowBehavior::Normal, "normal"), (WindowBehavior::HideOnClickAway, "hide_on_click_away"), (WindowBehavior::AlwaysOnTop, "always_on_top")] {
            let s = Settings { window_behavior: b, ..Settings::default() };
            s.save(&p).unwrap();
            assert!(std::fs::read_to_string(&p).unwrap().contains(&format!("window_behavior = \"{name}\"")));
            assert_eq!(Settings::load(&p).unwrap().window_behavior, b);
        }
    }

    #[test]
    fn the_old_window_behaviour_key_still_loads() {
        let s: Settings = toml::from_str("window_behaviour = \"always_on_top\"\n").unwrap();
        assert_eq!(s.window_behavior, WindowBehavior::AlwaysOnTop);
        let t = toml::to_string_pretty(&s).unwrap();
        assert!(t.contains("window_behavior = \"always_on_top\"") && !t.contains("behaviour"));
    }

    #[test]
    fn appearance_defaults_when_table_missing() {
        let s: Settings = toml::from_str("hotkey = \"Cmd+J\"\n").unwrap();
        assert_eq!(s.appearance.palette, "graphite");
        assert_eq!(s.appearance.mode, ThemeMode::System);
        assert!(s.appearance.overrides.is_empty());
    }

    #[test]
    fn appearance_round_trips_and_omits_empty_overrides() {
        let mut s = Settings::default();
        s.appearance.palette = "clay".into();
        s.appearance.mode = ThemeMode::Light;
        s.appearance.active_mut().dark.accent = Some("#c58799".into());
        let text = toml::to_string_pretty(&s).unwrap();
        assert!(text.contains("[appearance.overrides.clay.dark]") && text.contains("accent = \"#c58799\"") && !text.contains("tag ="));
        assert_eq!(toml::from_str::<Settings>(&text).unwrap(), s);
    }

    #[test]
    fn theme_mode_serializes_lowercase() {
        for (m, name) in [(ThemeMode::System, "system"), (ThemeMode::Light, "light"), (ThemeMode::Dark, "dark")] {
            let mut s = Settings::default();
            s.appearance.mode = m;
            assert!(toml::to_string_pretty(&s).unwrap().contains(&format!("mode = \"{name}\"")), "{name}");
        }
    }

    #[test]
    fn wrong_typed_appearance_falls_back_without_losing_other_settings() {
        let s: Settings = toml::from_str("hotkey = \"Cmd+J\"\n[appearance]\nmode = 3\n").unwrap();
        assert_eq!(s.appearance, Appearance::default());
        assert_eq!(s.hotkey, "Cmd+J");
    }

    #[test]
    fn opacity_defaults_to_100_and_round_trips() {
        let s: Settings = toml::from_str("hotkey = \"Cmd+J\"\n").unwrap();
        assert_eq!(s.appearance.opacity, 100);
        assert_eq!(Appearance::default().opacity, 100);
        let s: Settings = toml::from_str("[appearance]\nopacity = 70\n").unwrap();
        assert_eq!(s.appearance.opacity, 70);
        let text = toml::to_string_pretty(&s).unwrap();
        assert_eq!(toml::from_str::<Settings>(&text).unwrap().appearance.opacity, 70);
    }

    #[test]
    fn new_keys_default_and_round_trip() {
        let s: Settings = toml::from_str("hotkey = \"Cmd+J\"\n").unwrap();
        assert_eq!((s.max_list_h, s.results_placement, s.haptic, s.scrub_speed), (420, None, None, None));
        assert_eq!(s.appearance.reduce_motion, ReduceMotion::System);
        assert!(s.appearance.overrides.is_empty());
        let mut s = Settings::default();
        s.results_placement = Some(ResultsPlacement::Push);
        s.scrub_speed = Some(4);
        s.appearance.reduce_motion = ReduceMotion::On;
        s.appearance.active_mut().dark.accent = Some("#c58799".into());
        let text = toml::to_string_pretty(&s).unwrap();
        assert!(text.contains("results_placement = \"push\"") && text.contains("reduce_motion = \"on\"") && !text.contains("haptic"));
        assert!(text.contains("[appearance.overrides.graphite.dark]") && !text.contains("light") && !text.contains("tag ="), "{text}");
        assert_eq!(toml::from_str::<Settings>(&text).unwrap(), s);
    }

    #[test]
    fn old_top_level_overrides_fold_into_the_files_palette() {
        let s: Settings = toml::from_str("[appearance]\npalette = \"clay\"\n[appearance.dark]\naccent = \"#112233\"\ntag = \"#445566\"\n[appearance.overrides.clay.dark]\ntag = \"#778899\"\n").unwrap();
        let o = s.appearance.active();
        assert_eq!((o.dark.accent.as_deref(), o.dark.tag.as_deref()), (Some("#112233"), Some("#778899")), "the new form wins");
        assert!(!toml::to_string_pretty(&s).unwrap().contains("[appearance.dark]"));
    }

    #[test]
    fn load_clamps_out_of_range_numbers() {
        let d = tempdir().unwrap();
        let p = d.path().join("settings.toml");
        std::fs::write(&p, "max_list_h = 5000\ndrafts_keep = 0\ndrafts_days = 400\nscrub_speed = 99\n").unwrap();
        let s = Settings::load(&p).unwrap();
        assert_eq!((s.max_list_h, s.drafts_keep, s.drafts_days, s.scrub_speed), (800, 1, 90, Some(16)));
    }

    /// Deleted notes wait 30 days unless set; the file's number is held to 0–90, and 0 (straight to the Trash) stays 0.
    #[test]
    fn deleted_days_defaults_to_30_and_clamps_to_90() {
        assert_eq!(Settings::default().deleted_days, 30);
        let d = tempdir().unwrap();
        let p = d.path().join("settings.toml");
        assert_eq!(Settings::load(&p).unwrap().deleted_days, 30, "no file");
        std::fs::write(&p, "hotkey = \"Alt+K\"\n").unwrap();
        assert_eq!(Settings::load(&p).unwrap().deleted_days, 30, "not in the file");
        std::fs::write(&p, "deleted_days = 400\n").unwrap();
        assert_eq!(Settings::load(&p).unwrap().deleted_days, 90);
        std::fs::write(&p, "deleted_days = 0\n").unwrap();
        assert_eq!(Settings::load(&p).unwrap().deleted_days, 0);
        assert_eq!(Settings { deleted_days: 91, ..Settings::default() }.sanitized().deleted_days, 90);
    }

    #[test]
    fn save_keeps_unknown_keys_and_drops_cleared_and_old_ones() {
        let d = tempdir().unwrap();
        let p = d.path().join("settings.toml");
        std::fs::write(&p, "future_key = 1\nhaptic = false\nwindow_behaviour = \"always_on_top\"\n[appearance]\nfuture_font = 16\n[appearance.dark]\naccent = \"#112233\"\n[appearance.overrides.clay.dark]\ntag = \"#445566\"\n").unwrap();
        let mut s = Settings::load(&p).unwrap();
        assert_eq!(s.haptic, Some(false));
        s.haptic = None;
        s.appearance.active_mut().dark.accent = None;
        s.max_list_h = 300;
        s.save(&p).unwrap();
        let t = std::fs::read_to_string(&p).unwrap();
        assert!(t.contains("future_key = 1") && t.contains("future_font = 16") && t.contains("max_list_h = 300"), "{t}");
        assert!(t.contains("window_behavior = \"always_on_top\"") && t.contains("[appearance.overrides.clay.dark]"), "{t}");
        assert!(!t.contains("haptic") && !t.contains("accent") && !t.contains("behaviour") && !t.contains("overrides.graphite"), "{t}");
        assert_eq!(Settings::load(&p).unwrap(), s.sanitized());
    }

    #[test]
    fn save_leaves_no_temp_file_and_overwrites_an_unparsable_one() {
        let d = tempdir().unwrap();
        let p = d.path().join("settings.toml");
        std::fs::write(&p, "this is = = not toml").unwrap();
        Settings::default().save(&p).unwrap();
        assert_eq!(Settings::load(&p).unwrap(), Settings::default());
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 1);
    }

    #[test]
    fn save_keeps_unknown_keys_inside_a_kept_override_entry() {
        let d = tempdir().unwrap();
        let p = d.path().join("settings.toml");
        std::fs::write(&p, "[appearance]\npalette = \"clay\"\n[appearance.overrides.clay]\nfuture_slot = 1\n[appearance.overrides.clay.dark]\naccent = \"#112233\"\ntag = \"#445566\"\nfuture_role = \"#010203\"\n[appearance.overrides.clay.light]\nfuture_role = \"#040506\"\n").unwrap();
        let mut s = Settings::load(&p).unwrap();
        s.appearance.active_mut().dark.accent = None;
        s.save(&p).unwrap();
        let t = std::fs::read_to_string(&p).unwrap();
        let v: toml::Table = t.parse().unwrap();
        let clay = &v["appearance"]["overrides"]["clay"];
        assert_eq!(clay["future_slot"].as_integer(), Some(1), "{t}");
        assert_eq!(clay["dark"]["future_role"].as_str(), Some("#010203"), "{t}");
        assert_eq!(clay["light"]["future_role"].as_str(), Some("#040506"), "{t}");
        assert_eq!(clay["dark"]["tag"].as_str(), Some("#445566"), "{t}");
        assert!(clay["dark"].get("accent").is_none(), "a cleared role stays cleared: {t}");
        assert_eq!(Settings::load(&p).unwrap(), s.sanitized());
    }

    #[test]
    fn save_with_every_override_cleared_writes_none() {
        // "Revert palette" on the last customized palette: its entry, unknown keys included, goes.
        let d = tempdir().unwrap();
        let p = d.path().join("settings.toml");
        std::fs::write(&p, "[appearance]\npalette = \"clay\"\n[appearance.overrides.clay.dark]\ntag = \"#445566\"\nfuture_role = \"#010203\"\n").unwrap();
        let mut s = Settings::load(&p).unwrap();
        s.appearance.overrides.remove("clay");
        s.save(&p).unwrap();
        let t = std::fs::read_to_string(&p).unwrap();
        assert!(!t.contains("overrides") && !t.contains("future_role") && !t.contains("tag"), "{t}");
    }

    #[test]
    fn save_drops_the_legacy_light_table_once_folded() {
        let d = tempdir().unwrap();
        let p = d.path().join("settings.toml");
        std::fs::write(&p, "[appearance.light]\naccent = \"#abcdef\"\n").unwrap();
        let mut s = Settings::load(&p).unwrap();
        assert_eq!(s.appearance.active().light.accent.as_deref(), Some("#abcdef"));
        s.save(&p).unwrap();
        let t = std::fs::read_to_string(&p).unwrap();
        assert!(!t.contains("[appearance.light]") && t.contains("[appearance.overrides.graphite.light]"), "{t}");
        s.appearance.active_mut().light.accent = None;
        s.save(&p).unwrap();
        let t = std::fs::read_to_string(&p).unwrap();
        assert!(!t.contains("light") && !t.contains("accent"), "{t}");
    }

    #[test]
    fn save_refuses_to_overwrite_a_file_it_cannot_read() {
        let d = tempdir().unwrap();
        let p = d.path().join("settings.toml");
        let bytes = b"hotkey = \"\xff\xfe\"\n";
        std::fs::write(&p, bytes).unwrap();
        assert!(Settings::default().save(&p).is_err());
        assert_eq!(std::fs::read(&p).unwrap(), bytes);
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 1);
    }

    /// A `settings.toml` symlinked from a dotfiles folder: the save writes the file the link points at, and the link
    /// stays. A link whose file is gone (here a relative one) gets that file back.
    #[cfg(unix)]
    #[test]
    fn save_writes_through_a_symlink_and_keeps_it() {
        let d = tempdir().unwrap();
        let target = d.path().join("dotfiles").join("settings.toml");
        let link = d.path().join("Notrino").join("settings.toml");
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::fs::write(&target, "hotkey = \"Alt+K\"\n").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let is_link = |p: &Path| std::fs::symlink_metadata(p).unwrap().file_type().is_symlink();
        let count = |p: &Path| std::fs::read_dir(p.parent().unwrap()).unwrap().count();
        let mut s = Settings::load(&link).unwrap();
        s.drafts_keep = 3;
        s.save(&link).unwrap();
        assert!(is_link(&link), "the link stays");
        let t = Settings::load(&target).unwrap();
        assert_eq!((t.hotkey.as_str(), t.drafts_keep), ("Alt+K", 3));
        assert_eq!((count(&link), count(&target)), (1, 1), "no temp file left");
        std::fs::remove_file(&target).unwrap();
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(Path::new("..").join("dotfiles").join("settings.toml"), &link).unwrap();
        s.save(&link).unwrap();
        assert!(is_link(&link) && Settings::load(&target).unwrap().drafts_keep == 3);
    }

    /// One bad top-level value (a fraction or a negative where a whole number goes, a newer build's
    /// choice) falls back to its default with one stderr line; every other field loads, and `check`
    /// still reports it (so the store keeps the file as `.bad` before its first save).
    #[test]
    fn one_bad_top_level_field_keeps_the_rest() {
        let d = tempdir().unwrap();
        let p = d.path().join("settings.toml");
        for bad in ["max_list_h = 420.5", "max_list_h = -5", "drafts_keep = -1", "results_placement = \"shorten\"", "root = 3"] {
            let text = format!("hotkey = \"Alt+K\"\n{bad}\nprecapture = false\nfuture_key = 1\n[appearance]\npalette = \"clay\"\n");
            std::fs::write(&p, &text).unwrap();
            let s = Settings::load(&p).unwrap_or_else(|e| panic!("{bad}: {e}"));
            assert_eq!((s.hotkey.as_str(), s.precapture, s.appearance.palette.as_str()), ("Alt+K", false, "clay"), "{bad}");
            let d = defaults();
            assert_eq!((s.max_list_h, s.drafts_keep, s.results_placement, &s.root), (d.max_list_h, d.drafts_keep, None, &d.root), "{bad}");
            assert!(Settings::check(&text).is_err(), "{bad}");
        }
    }

    /// Both spellings of `window_behavior` (only a hand edit writes both): a bad one is dropped like
    /// any bad field; of two good ones, this build's American spelling wins. Either way `check`
    /// reports it.
    #[test]
    fn both_window_behavior_spellings_load_the_american_one() {
        let d = tempdir().unwrap();
        let p = d.path().join("settings.toml");
        for (text, want) in [
            ("window_behaviour = \"always_on_top\"\nwindow_behavior = \"hide_on_click_away\"\nhotkey = \"Alt+K\"\n", WindowBehavior::HideOnClickAway),
            ("window_behaviour = \"always_on_top\"\nwindow_behavior = \"sideways\"\nhotkey = \"Alt+K\"\n", WindowBehavior::AlwaysOnTop),
        ] {
            std::fs::write(&p, text).unwrap();
            let s = Settings::load(&p).unwrap_or_else(|e| panic!("{text}: {e}"));
            assert_eq!((s.window_behavior, s.hotkey.as_str()), (want, "Alt+K"), "{text}");
            assert!(Settings::check(text).is_err(), "{text}");
        }
    }

    #[test]
    fn check_catches_what_the_lenient_loader_hides() {
        assert!(Settings::check("hotkey = \"Cmd+J\"\n[appearance]\npalette = \"clay\"\n").is_ok());
        assert!(Settings::check("[appearance.dark]\naccent = \"#112233\"\n").is_ok(), "the old form is not an error");
        let bad = "hotkey = \"Cmd+J\"\n[appearance]\nmode = 3\n";
        assert!(toml::from_str::<Settings>(bad).is_ok() && Settings::check(bad).is_err());
        assert!(Settings::check("hotkey = = 3").is_err());
    }

    /// `mark_place` is "corner" unless the file says "footer"; any other value loads as the corner, and the rest of the file loads.
    #[test]
    fn the_mark_is_in_the_corner_unless_the_file_says_footer() {
        let d = tempdir().unwrap();
        let p = d.path().join("settings.toml");
        assert_eq!(Settings::default().mark_place, MarkPlace::Corner);
        std::fs::write(&p, "precapture = false\n").unwrap();
        assert_eq!(Settings::load(&p).unwrap().mark_place, MarkPlace::Corner);
        std::fs::write(&p, "mark_place = \"footer\"\n").unwrap();
        assert_eq!(Settings::load(&p).unwrap().mark_place, MarkPlace::Footer);
        std::fs::write(&p, "precapture = false\nmark_place = \"middle\"\n").unwrap();
        let s = Settings::load(&p).unwrap();
        assert_eq!((s.mark_place, s.precapture), (MarkPlace::Corner, false));
        let mut s = Settings::default();
        s.mark_place = MarkPlace::Footer;
        s.save(&p).unwrap();
        assert!(std::fs::read_to_string(&p).unwrap().contains("mark_place = \"footer\""));
    }

    /// `note_opens_at` is "end" unless the file says "top"; any other value loads as the end, and the rest of the file loads.
    #[test]
    fn note_opens_at_is_end_unless_the_file_says_top() {
        let d = tempdir().unwrap();
        let p = d.path().join("settings.toml");
        assert_eq!(Settings::default().note_opens_at, NoteOpensAt::End);
        std::fs::write(&p, "precapture = false\n").unwrap();
        assert_eq!(Settings::load(&p).unwrap().note_opens_at, NoteOpensAt::End);
        std::fs::write(&p, "note_opens_at = \"top\"\n").unwrap();
        assert_eq!(Settings::load(&p).unwrap().note_opens_at, NoteOpensAt::Top);
        std::fs::write(&p, "precapture = false\nnote_opens_at = \"middle\"\n").unwrap();
        let s = Settings::load(&p).unwrap();
        assert_eq!((s.note_opens_at, s.precapture), (NoteOpensAt::End, false));
        let s = Settings { note_opens_at: NoteOpensAt::Top, ..Settings::default() };
        s.save(&p).unwrap();
        assert!(std::fs::read_to_string(&p).unwrap().contains("note_opens_at = \"top\""));
        assert_eq!(Settings::load(&p).unwrap(), s);
    }

    /// `row_pictures` is "thumbnail" unless the file says "glyph"; any other value loads as the thumbnail (and `check`
    /// reports it), and the rest of the file loads.
    #[test]
    fn rows_show_thumbnails_unless_the_file_says_glyph() {
        let d = tempdir().unwrap();
        let p = d.path().join("settings.toml");
        assert_eq!(Settings::default().row_pictures, RowPictures::Thumbnail);
        std::fs::write(&p, "precapture = false\n").unwrap();
        assert_eq!(Settings::load(&p).unwrap().row_pictures, RowPictures::Thumbnail);
        std::fs::write(&p, "row_pictures = \"glyph\"\n").unwrap();
        assert_eq!(Settings::load(&p).unwrap().row_pictures, RowPictures::Glyph);
        assert!(Settings::check("row_pictures = \"glyph\"\n").is_ok());
        let unknown = "precapture = false\nrow_pictures = \"tiles\"\n";
        std::fs::write(&p, unknown).unwrap();
        let s = Settings::load(&p).unwrap();
        assert_eq!((s.row_pictures, s.precapture), (RowPictures::Thumbnail, false));
        assert!(Settings::check(unknown).is_err());
        let s = Settings { row_pictures: RowPictures::Glyph, ..Settings::default() };
        s.save(&p).unwrap();
        assert!(std::fs::read_to_string(&p).unwrap().contains("row_pictures = \"glyph\""));
        assert_eq!(Settings::load(&p).unwrap(), s);
    }

    #[test]
    fn spell_check_defaults_on() {
        assert!(Settings::default().spell_check);
        let d = tempdir().unwrap();
        let p = d.path().join("settings.toml");
        std::fs::write(&p, "precapture = false\n").unwrap();
        assert!(Settings::load(&p).unwrap().spell_check);
    }

    /// Update checks are on by default and in a file without the key; `check_updates = false` is kept.
    #[test]
    fn check_updates_defaults_on_and_round_trips() {
        assert!(Settings::default().check_updates);
        let d = tempdir().unwrap();
        let p = d.path().join("settings.toml");
        std::fs::write(&p, "precapture = false\n").unwrap();
        let mut s = Settings::load(&p).unwrap();
        assert!(s.check_updates);
        s.check_updates = false;
        s.save(&p).unwrap();
        assert!(std::fs::read_to_string(&p).unwrap().contains("check_updates = false"));
        assert_eq!(Settings::load(&p).unwrap(), s);
    }

    #[test]
    fn the_menu_bar_icon_is_on_unless_the_file_says_off() {
        let d = tempdir().unwrap();
        let p = d.path().join("settings.toml");
        std::fs::write(&p, "precapture = false\n").unwrap();
        let mut s = Settings::load(&p).unwrap();
        assert!(s.menu_bar_icon);
        s.menu_bar_icon = false;
        s.save(&p).unwrap();
        assert!(std::fs::read_to_string(&p).unwrap().contains("menu_bar_icon = false"));
        assert!(!Settings::load(&p).unwrap().menu_bar_icon);
    }

    /// An opacity that does not load (not a number, past a `u8`, a fraction) is reported and left at its default, 100;
    /// the palette and its overrides stay.
    #[test]
    fn a_bad_opacity_keeps_the_palette_and_overrides_and_gives_100() {
        for bad in ["\"x\"", "300", "-1", "70.5"] {
            let text = format!("[appearance]\npalette = \"clay\"\nopacity = {bad}\n[appearance.overrides.clay.dark]\naccent = \"#112233\"\n");
            let s: Settings = toml::from_str(&text).unwrap();
            assert_eq!(s.appearance.palette, "clay", "{bad}");
            assert_eq!(s.appearance.active().dark.accent.as_deref(), Some("#112233"), "{bad}");
            assert_eq!(s.appearance.opacity, 100, "{bad}");
            assert!(Settings::check(&text).is_err(), "{bad} is reported");
        }
    }

    #[test]
    fn one_bad_appearance_field_keeps_the_rest() {
        let text = "[appearance]\npalette = \"clay\"\nmode = \"Dark\"\n[appearance.overrides.clay.dark]\naccent = \"#112233\"\n";
        let s: Settings = toml::from_str(text).unwrap();
        assert_eq!((s.appearance.palette.as_str(), s.appearance.mode), ("clay", ThemeMode::System));
        assert_eq!(s.appearance.active().dark.accent.as_deref(), Some("#112233"));
        assert!(Settings::check(text).is_err());
    }

    /// The names in `dir`, sorted.
    fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    }

    #[test]
    fn the_config_home_is_notrino_unless_only_jot_exists() {
        let d = tempdir().unwrap();
        let b = d.path();
        assert_eq!(home_in(b), b.join("Notrino"), "neither");
        std::fs::create_dir(b.join("jot")).unwrap();
        assert_eq!(home_in(b), b.join("jot"), "only jot");
        std::fs::create_dir(b.join("Notrino")).unwrap();
        assert_eq!(home_in(b), b.join("Notrino"), "both");
        std::fs::remove_dir(b.join("jot")).unwrap();
        assert_eq!(home_in(b), b.join("Notrino"), "only Notrino");
        assert_eq!((HOME, LEGACY_HOME), ("Notrino", "jot"));
    }

    #[test]
    fn the_settings_file_is_in_the_config_home() {
        assert_eq!(Settings::default_path(), home().join("settings.toml"));
    }

    #[test]
    fn migrating_copies_jot_and_leaves_it() {
        let d = tempdir().unwrap();
        let b = d.path();
        let jot = b.join("jot");
        std::fs::create_dir(&jot).unwrap();
        let files = [("settings.toml", "a"), ("state-notrino.toml", "b"), ("positions.toml", "c"), ("motion.toml", "d")];
        for (n, t) in files {
            std::fs::write(jot.join(n), t).unwrap();
        }
        std::fs::write(jot.join(".settings.toml.1.1.jot-tmp"), "tmp").unwrap();
        assert!(migrate_home_in(b).unwrap());
        let n = b.join("Notrino");
        for (f, t) in files {
            assert_eq!(std::fs::read(n.join(f)).unwrap(), t.as_bytes(), "{f}");
        }
        assert_eq!(names(&n), ["motion.toml", "positions.toml", "settings.toml", "state-notrino.toml"], "no temp file");
        assert_eq!(names(&jot).len(), 5, "jot/ keeps its entries");
        assert_eq!(std::fs::read(jot.join("settings.toml")).unwrap(), b"a");
        assert!(!b.join(".Notrino.migrating").exists());
        assert!(!migrate_home_in(b).unwrap(), "the second call does nothing");
    }

    #[test]
    fn migrating_copies_subfolders() {
        let d = tempdir().unwrap();
        let b = d.path();
        std::fs::create_dir_all(b.join("jot").join("themes").join("deep")).unwrap();
        std::fs::write(b.join("jot").join("themes").join("deep").join("x.toml"), "x").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::write(b.join("jot").join("ro.toml"), "r").unwrap();
            std::fs::set_permissions(b.join("jot").join("ro.toml"), std::fs::Permissions::from_mode(0o444)).unwrap();
        }
        assert!(migrate_home_in(b).unwrap());
        assert_eq!(std::fs::read(b.join("Notrino").join("themes").join("deep").join("x.toml")).unwrap(), b"x");
        #[cfg(unix)]
        assert_eq!(std::fs::read(b.join("Notrino").join("ro.toml")).unwrap(), b"r", "a read-only file copies");
    }

    /// A second launch migrating at the same moment waits for the first (up to `LOCK_WAIT`), then finds `Notrino`.
    #[cfg(unix)]
    #[test]
    fn a_migration_already_running_is_waited_for() {
        let d = tempdir().unwrap();
        let b = d.path().to_path_buf();
        std::fs::create_dir(b.join("jot")).unwrap();
        std::fs::write(b.join("jot").join("settings.toml"), "old").unwrap();
        let other = lock_folder(&b).expect("a folder lock");
        let waiting = std::thread::spawn({
            let b = b.clone();
            move || migrate_home_in(&b)
        });
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(!waiting.is_finished() && !b.join("Notrino").exists(), "it waits for the lock");
        std::fs::create_dir(b.join("Notrino")).unwrap();
        std::fs::write(b.join("Notrino").join("settings.toml"), "theirs").unwrap();
        drop(other);
        assert!(!waiting.join().unwrap().unwrap());
        assert_eq!(std::fs::read(b.join("Notrino").join("settings.toml")).unwrap(), b"theirs");
    }

    #[test]
    fn no_jot_folder_means_nothing_to_migrate() {
        let d = tempdir().unwrap();
        let b = d.path();
        assert!(!migrate_home_in(b).unwrap(), "no jot");
        std::fs::write(b.join("jot"), "a file").unwrap();
        assert!(!migrate_home_in(b).unwrap(), "jot is a file");
        assert!(!b.join("Notrino").exists() && !b.join(".Notrino.migrating").exists());
        assert_eq!(home_in(b), b.join("Notrino"), "a file named jot is no config home");
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_settings_file_stays_a_link() {
        let d = tempdir().unwrap();
        let b = d.path();
        std::fs::create_dir(b.join("dotfiles")).unwrap();
        std::fs::write(b.join("dotfiles").join("settings.toml"), "hotkey = \"Alt+K\"\n").unwrap();
        std::fs::create_dir(b.join("jot")).unwrap();
        let to = Path::new("..").join("dotfiles").join("settings.toml");
        std::os::unix::fs::symlink(&to, b.join("jot").join("settings.toml")).unwrap();
        assert!(migrate_home_in(b).unwrap());
        assert_eq!(std::fs::read_link(b.join("Notrino").join("settings.toml")).unwrap(), to);
        assert_eq!(Settings::load(&b.join("Notrino").join("settings.toml")).unwrap().hotkey, "Alt+K");
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_jot_becomes_a_linked_notrino() {
        let d = tempdir().unwrap();
        let b = d.path();
        std::fs::create_dir_all(b.join("dotfiles").join("jot")).unwrap();
        std::fs::write(b.join("dotfiles").join("jot").join("settings.toml"), "a").unwrap();
        let to = Path::new("dotfiles").join("jot");
        std::os::unix::fs::symlink(&to, b.join("jot")).unwrap();
        assert!(migrate_home_in(b).unwrap());
        assert_eq!(std::fs::read_link(b.join("Notrino")).unwrap(), to);
        assert_eq!(std::fs::read_link(b.join("jot")).unwrap(), to, "jot stays");
        assert_eq!(home_in(b), b.join("Notrino"));
        assert!(!migrate_home_in(b).unwrap());
    }

    /// A dotfiles `jot` link whose volume isn't mounted yet: `Notrino` becomes the same link, so a
    /// write fails through it (as it did through `jot`) instead of making a real, empty `Notrino/`
    /// that would hide the settings for good. Once the volume mounts, they are the ones read.
    #[cfg(unix)]
    #[test]
    fn a_dangling_jot_link_becomes_a_dangling_notrino_link() {
        let d = tempdir().unwrap();
        let b = d.path();
        let to = b.join("Volumes").join("Dots").join("jot");
        std::os::unix::fs::symlink(&to, b.join("jot")).unwrap();
        assert_eq!(home_in(b), b.join("jot"), "before the move, jot is still the one in use");
        assert!(migrate_home_in(b).unwrap());
        let n = b.join("Notrino");
        assert_eq!(std::fs::read_link(&n).unwrap(), to);
        assert!(std::fs::symlink_metadata(&n).unwrap().file_type().is_symlink() && !n.is_dir(), "not a real folder");
        assert_eq!(home_in(b), n);
        assert!(std::fs::create_dir_all(home_in(b)).is_err(), "a write can't make a real Notrino/");
        assert!(!to.exists() && std::fs::symlink_metadata(&n).unwrap().file_type().is_symlink());
        assert!(!migrate_home_in(b).unwrap());
        std::fs::create_dir_all(&to).unwrap();
        std::fs::write(to.join("settings.toml"), "hotkey = \"Alt+K\"\n").unwrap();
        assert_eq!(Settings::load(&home_in(b).join("settings.toml")).unwrap().hotkey, "Alt+K", "mounted later");
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_copy_leaves_no_notrino_and_jot_stays_in_use() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempdir().unwrap();
        let b = d.path();
        let s = b.join("jot").join("settings.toml");
        std::fs::create_dir(b.join("jot")).unwrap();
        std::fs::write(&s, "a").unwrap();
        std::fs::set_permissions(&s, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read(&s).is_ok() {
            eprintln!("skipped: 0o000 is not enforced here (root?)");
            return;
        }
        assert!(migrate_home_in(b).is_err());
        assert!(!b.join("Notrino").exists());
        assert!(!b.join(".Notrino.migrating").exists());
        assert_eq!(home_in(b), b.join("jot"));
        std::fs::set_permissions(&s, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(std::fs::read(&s).unwrap(), b"a", "jot is unchanged");
    }

    #[test]
    fn a_crash_leftover_is_replaced() {
        let d = tempdir().unwrap();
        let b = d.path();
        std::fs::create_dir_all(b.join(".Notrino.migrating")).unwrap();
        std::fs::write(b.join(".Notrino.migrating").join("junk"), "j").unwrap();
        std::fs::create_dir(b.join("jot")).unwrap();
        std::fs::write(b.join("jot").join("settings.toml"), "a").unwrap();
        assert!(migrate_home_in_at(b, later()).unwrap());
        assert!(!b.join("Notrino").join("junk").exists());
        assert_eq!(std::fs::read(b.join("Notrino").join("settings.toml")).unwrap(), b"a");
        assert!(!b.join(".Notrino.migrating").exists());
    }

    /// Every entry under `dir` (links not followed), sorted: a folder as "/", a link as "-> target", a file as its text.
    fn tree(dir: &Path) -> Vec<(PathBuf, String)> {
        let mut out = Vec::new();
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let (p, k) = (e.path(), e.file_type().unwrap());
            if k.is_dir() {
                out.extend(tree(&p));
                out.push((p, "/".into()));
            } else if k.is_symlink() {
                out.push((p.clone(), format!("-> {}", std::fs::read_link(&p).unwrap().display())));
            } else {
                out.push((p.clone(), std::fs::read_to_string(&p).unwrap()));
            }
        }
        out.sort();
        out
    }

    /// Makes `b/jot/settings.toml` and holds `b`'s lock (another holder than a launch) until the file is dropped.
    #[cfg(unix)]
    fn jot_with_the_lock_held(b: &Path) -> std::fs::File {
        std::fs::create_dir(b.join("jot")).unwrap();
        std::fs::write(b.join("jot").join("settings.toml"), "a").unwrap();
        let held = std::fs::File::open(b).unwrap();
        held.lock().unwrap();
        held
    }

    /// `migrate_home_in(b)` on another thread, with how long it took; `None` past `limit` (it would hang launch).
    #[cfg(unix)]
    fn migrate_within(b: &Path, now: std::time::SystemTime, limit: std::time::Duration) -> Option<(Result<bool, String>, std::time::Duration)> {
        let (tx, rx) = std::sync::mpsc::channel();
        let (b, start) = (b.to_path_buf(), std::time::Instant::now());
        std::thread::spawn(move || tx.send((migrate_home_in_at(&b, now).map_err(|e| e.to_string()), start.elapsed())));
        rx.recv_timeout(limit).ok()
    }

    /// A lock something else keeps on the config dir never hangs launch: past `LOCK_WAIT` the copy goes on without it.
    #[cfg(unix)]
    #[test]
    fn a_lock_held_past_the_wait_is_gone_on_without() {
        let d = tempdir().unwrap();
        let b = d.path();
        let held = jot_with_the_lock_held(b);
        let (r, took) = migrate_within(b, std::time::SystemTime::now(), LOCK_WAIT + std::time::Duration::from_secs(5)).expect("no hang");
        drop(held);
        assert_eq!(r, Ok(true));
        assert!(took >= LOCK_WAIT, "it waited for the lock first: {took:?}");
        assert_eq!(std::fs::read(b.join("Notrino").join("settings.toml")).unwrap(), b"a");
    }

    /// Without the lock, a `.Notrino.migrating` already there may be another launch's copy in progress: it is left
    /// alone, this copy fails, and `jot` stays in use this launch. The next launch with the lock clears it.
    #[cfg(unix)]
    #[test]
    fn without_the_lock_another_copy_in_progress_is_left_alone() {
        let d = tempdir().unwrap();
        let b = d.path();
        let held = jot_with_the_lock_held(b);
        std::fs::create_dir(b.join(".Notrino.migrating")).unwrap();
        std::fs::write(b.join(".Notrino.migrating").join("settings.toml"), "theirs").unwrap();
        let (r, _) = migrate_within(b, std::time::SystemTime::now(), LOCK_WAIT + std::time::Duration::from_secs(5)).expect("no hang");
        drop(held);
        assert!(r.is_err(), "{r:?}");
        assert_eq!(std::fs::read(b.join(".Notrino.migrating").join("settings.toml")).unwrap(), b"theirs");
        assert!(!b.join("Notrino").exists());
        assert_eq!(home_in(b), b.join("jot"));
        assert!(migrate_home_in_at(b, later()).unwrap(), "once stale, the leftover goes");
        assert_eq!(std::fs::read(b.join("Notrino").join("settings.toml")).unwrap(), b"a");
    }

    /// A clock two minutes on: whatever exists now is stale by then.
    fn later() -> std::time::SystemTime {
        std::time::SystemTime::now() + std::time::Duration::from_secs(120)
    }

    fn jot_only(b: &Path) {
        std::fs::create_dir(b.join("jot")).unwrap();
        std::fs::write(b.join("jot").join("settings.toml"), "a").unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_leftover_holding_a_read_only_folder_is_removed() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempdir().unwrap();
        let b = d.path();
        jot_only(b);
        let ro = b.join(".Notrino.migrating").join("sub").join("ro");
        std::fs::create_dir_all(&ro).unwrap();
        std::fs::write(ro.join("f"), "x").unwrap();
        std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o555)).unwrap();
        assert!(migrate_home_in_at(b, later()).unwrap());
        assert_eq!(std::fs::read(b.join("Notrino").join("settings.toml")).unwrap(), b"a");
        assert!(!b.join(".Notrino.migrating").exists());
    }

    /// A directory's own mtime shows only its direct entries: a copy writing deeper is still fresh.
    #[test]
    fn a_leftover_with_only_a_recent_nested_file_is_left_alone() {
        let d = tempdir().unwrap();
        let b = d.path();
        jot_only(b);
        let deep = b.join(".Notrino.migrating").join("a").join("b");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join("f"), "t").unwrap();
        // Now is 90 s on: the top-level folders are older than MIGRATING_STALE only if the file is ignored.
        let now = std::time::SystemTime::now() + std::time::Duration::from_secs(90);
        let top = std::fs::metadata(b.join(".Notrino.migrating")).unwrap().modified().unwrap();
        assert!(now.duration_since(top).unwrap() > MIGRATING_STALE);
        let f = std::fs::File::options().write(true).open(deep.join("f")).unwrap();
        f.set_modified(now - std::time::Duration::from_secs(5)).unwrap();
        assert!(migrate_home_in_at(b, now).is_err());
        assert!(deep.join("f").exists());
        assert_eq!(home_in(b), b.join("jot"));
    }

    #[test]
    fn a_young_leftover_is_left_alone_and_the_launch_keeps_jot() {
        let d = tempdir().unwrap();
        let b = d.path();
        jot_only(b);
        std::fs::create_dir(b.join(".Notrino.migrating")).unwrap();
        std::fs::write(b.join(".Notrino.migrating").join("theirs"), "t").unwrap();
        assert!(migrate_home_in(b).is_err());
        assert!(b.join(".Notrino.migrating").join("theirs").exists());
        assert!(!b.join("Notrino").exists());
        assert_eq!(home_in(b), b.join("jot"));
    }

    #[cfg(unix)]
    #[test]
    fn a_stale_leftover_is_removed_without_the_lock() {
        let d = tempdir().unwrap();
        let b = d.path();
        let held = jot_with_the_lock_held(b);
        std::fs::create_dir(b.join(".Notrino.migrating")).unwrap();
        std::fs::write(b.join(".Notrino.migrating").join("junk"), "j").unwrap();
        let (r, _) = migrate_within(b, later(), LOCK_WAIT + std::time::Duration::from_secs(5)).expect("no hang");
        drop(held);
        assert_eq!(r, Ok(true));
        assert!(!b.join("Notrino").join("junk").exists());
        assert_eq!(std::fs::read(b.join("Notrino").join("settings.toml")).unwrap(), b"a");
        assert!(!b.join(".Notrino.migrating").exists());
    }

    /// A `jot/` kept private (0700) stays private as `Notrino/`, and each subfolder keeps its own permissions.
    #[cfg(unix)]
    #[test]
    fn migrating_keeps_each_folders_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempdir().unwrap();
        let b = d.path();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let set = |p: &Path, m: u32| std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
        std::fs::create_dir_all(b.join("jot").join("themes")).unwrap();
        std::fs::write(b.join("jot").join("themes").join("x.toml"), "x").unwrap();
        set(&b.join("jot").join("themes"), 0o750);
        set(&b.join("jot"), 0o700);
        assert!(migrate_home_in(b).unwrap());
        assert_eq!((mode(&b.join("Notrino")), mode(&b.join("Notrino").join("themes"))), (0o700, 0o750));
        assert_eq!(std::fs::read(b.join("Notrino").join("themes").join("x.toml")).unwrap(), b"x");
    }

    /// A plain file named `Notrino` beside a real `jot/`: `jot/` stays in use and nothing is copied or changed.
    #[test]
    fn a_notrino_file_beside_jot_keeps_jot_in_use() {
        let d = tempdir().unwrap();
        let b = d.path();
        std::fs::create_dir(b.join("jot")).unwrap();
        std::fs::write(b.join("jot").join("settings.toml"), "a").unwrap();
        std::fs::write(b.join("Notrino"), "a file").unwrap();
        let before = tree(b);
        assert_eq!(home_in(b), b.join("jot"));
        assert!(!migrate_home_in(b).unwrap());
        assert_eq!(tree(b), before);
    }

    /// A dangling `Notrino` link beside a real `jot/`: `jot/` stays in use and nothing is copied or changed.
    #[cfg(unix)]
    #[test]
    fn a_dangling_notrino_link_beside_jot_keeps_jot_in_use() {
        let d = tempdir().unwrap();
        let b = d.path();
        std::fs::create_dir(b.join("jot")).unwrap();
        std::fs::write(b.join("jot").join("settings.toml"), "a").unwrap();
        std::os::unix::fs::symlink(b.join("Volumes").join("Dots").join("Notrino"), b.join("Notrino")).unwrap();
        let before = tree(b);
        assert_eq!(home_in(b), b.join("jot"));
        assert!(!migrate_home_in(b).unwrap());
        assert_eq!(tree(b), before);
    }

    /// Only a `Notrino` that is no folder keeping a real `jot/` in use for good is said on stderr.
    #[test]
    fn a_notrino_that_pins_jot_is_reported() {
        let d = tempdir().unwrap();
        let b = d.path();
        assert_eq!(pinned_to_jot(b), None, "neither");
        std::fs::write(b.join("Notrino"), "a file").unwrap();
        assert_eq!(pinned_to_jot(b), None, "no jot: nothing pinned");
        std::fs::create_dir(b.join("jot")).unwrap();
        let said = pinned_to_jot(b).expect("a file pins jot");
        assert!(said.starts_with("notrino: ") && said.contains("Notrino") && said.contains("jot"), "{said}");
        std::fs::remove_file(b.join("Notrino")).unwrap();
        assert_eq!(pinned_to_jot(b), None, "only jot: not copied yet");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(b.join("gone"), b.join("Notrino")).unwrap();
            assert!(pinned_to_jot(b).is_some(), "a dangling link pins jot");
            std::fs::remove_file(b.join("Notrino")).unwrap();
        }
        std::fs::create_dir(b.join("Notrino")).unwrap();
        assert_eq!(pinned_to_jot(b), None, "both folders");
    }

    /// This machine has a config dir, so launch goes on; `try_home` is then `home`. (No config dir is a hand check.)
    #[test]
    fn try_home_is_the_config_home_when_there_is_a_config_dir() {
        assert_eq!(try_home(), Some(home()));
    }

    /// With no config dir there is nothing to copy (never a `./jot` in the working directory).
    #[test]
    fn no_config_dir_means_nothing_to_migrate() {
        assert!(!migrate_home_from(None).unwrap());
    }

    #[test]
    fn nothing_happens_when_notrino_exists() {
        let d = tempdir().unwrap();
        let b = d.path();
        for (dir, t) in [("jot", "old"), ("Notrino", "new")] {
            std::fs::create_dir(b.join(dir)).unwrap();
            std::fs::write(b.join(dir).join("settings.toml"), t).unwrap();
        }
        std::fs::write(b.join("jot").join("motion.toml"), "m").unwrap();
        assert!(!migrate_home_in(b).unwrap());
        assert_eq!(names(&b.join("Notrino")), ["settings.toml"]);
        assert_eq!(std::fs::read(b.join("Notrino").join("settings.toml")).unwrap(), b"new");
    }
}
