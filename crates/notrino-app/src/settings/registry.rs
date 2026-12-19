//! The single list of settings, in display order.

use crate::theme::palette::Role;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    General,
    Capture,
    Appearance,
    Motion,
    Advanced,
    /// The Ledger ends with its section (`ledger::layout`), a card with no rows: its one setting, `check_updates`, is
    /// the card's switch.
    About,
}

pub struct GroupMeta {
    pub group: Group,
    pub title: &'static str,
    pub description: &'static str,
    /// File stem of `ui/icons/settings-<icon>.svg`.
    pub icon: &'static str,
}

pub fn groups() -> &'static [GroupMeta] {
    const G: [GroupMeta; 6] = [
        GroupMeta {
            group: Group::General,
            title: "General",
            description: "Shortcuts, startup, the notes folder and how the panel opens.",
            icon: "general",
        },
        GroupMeta { group: Group::Capture, title: "Capture", description: "Screenshots and the text read from them.", icon: "capture" },
        GroupMeta {
            group: Group::Appearance,
            title: "Appearance",
            description: "Palette, light and dark, colors, opacity and pictures in rows.",
            icon: "appearance",
        },
        GroupMeta {
            group: Group::Motion,
            title: "Motion and lists",
            description: "Movement, scrolling and how tall the lists grow.",
            icon: "motion",
        },
        GroupMeta { group: Group::Advanced, title: "Advanced", description: "Drafts and the files behind these settings.", icon: "advanced" },
        GroupMeta { group: Group::About, title: "About", description: "Version, build and where Nōtrino keeps its files.", icon: "about" },
    ];
    &G
}

pub struct Choice {
    pub id: &'static str,
    pub label: &'static str,
}

pub enum Kind {
    Bool,
    Choice(&'static [Choice]),
    Range { min: f64, max: f64, step: f64, unit: &'static str, stepper: bool },
    Color(Role),
    Palette,
    Action(&'static str),
    /// A global shortcut, stored as its canonical accelerator; a `clearable` one may be `""` (none).
    Hotkey { clearable: bool },
    /// A folder, stored as an absolute path to an existing directory; picked in the system's dialog, never typed.
    Folder,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Chip {
    Shortcuts,
    Startup,
    Window,
    Motion,
    Drafts,
    Files,
}

/// The spot in the preview that a row points at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Spot {
    Card,
    Text,
    SearchBar,
    Results,
    Row,
    Match,
    Tag,
    ShotIcon,
    Chip(Chip),
}

#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Zone {
    None = 0,
    Window,
    Card,
    Text,
    Results,
    SelectedRow,
    Match,
    Tag,
    ShotChip,
    Footer,
}

impl Zone {
    pub fn name(self) -> &'static str {
        match self {
            Zone::None => "",
            Zone::Window => "the whole panel",
            Zone::Card => "the card",
            Zone::Text => "text",
            Zone::Results => "the list",
            Zone::SelectedRow => "the selected row",
            Zone::Match => "search matches",
            Zone::Tag => "the draft pill",
            Zone::ShotChip => "the screenshot chip",
            Zone::Footer => "the footer",
        }
    }
}

pub struct SettingDef {
    pub id: &'static str,
    pub group: Group,
    pub label: &'static str,
    pub help: &'static str,
    pub kind: Kind,
    pub spot: Spot,
    pub zone: Zone,
    /// Never saved (the store owns it).
    pub session: bool,
    /// The OS holds the value, never the file: the store reads and sets it through the app (`Apply::os_get`/`os_set`).
    pub os: bool,
    pub mac_only: bool,
    /// The running app keeps the value it launched with; a new one takes effect at the next launch
    /// (`SettingsStore::pending_relaunch`).
    pub relaunch: bool,
}

const fn c(id: &'static str, label: &'static str) -> Choice {
    Choice { id, label }
}

static POSITION: [Choice; 2] = [c("center", "Center"), c("remember", "Where I left it")];
static BEHAVIOR: [Choice; 3] = [c("normal", "Normal"), c("hide_on_click_away", "Hide on click-away"), c("always_on_top", "Always on top")];
static AFTER_SAVE: [Choice; 2] = [c("close", "Close"), c("list", "Back to list")];
static MODE: [Choice; 3] = [c("system", "System"), c("light", "Light"), c("dark", "Dark")];
static EDITING: [Choice; 2] = [c("dark", "Dark"), c("light", "Light")];
static REDUCE: [Choice; 3] = [c("system", "System"), c("on", "On"), c("off", "Off")];
static PLACEMENT: [Choice; 2] = [c("flip", "Flip"), c("push", "Push down")];
static NOTE_OPENS_AT: [Choice; 2] = [c("end", "End"), c("top", "Top")];
static ROW_PICTURES: [Choice; 2] = [c("thumbnail", "Thumbnail"), c("glyph", "Icon")];

#[cfg(target_os = "macos")]
const HOTKEY_HELP: &str = "Some shortcuts are reserved by the system (⌘Space, ⌘Tab).";
#[cfg(not(target_os = "macos"))]
const HOTKEY_HELP: &str = "Some shortcuts are reserved by the system (Alt+Tab, Win+L).";
#[cfg(target_os = "macos")]
const ICON_HELP: &str = "Settings stays reachable with ⌘, in the panel.";
#[cfg(not(target_os = "macos"))]
const ICON_HELP: &str = "Settings stays reachable with Ctrl+, in the panel.";

#[allow(clippy::too_many_arguments)]
const fn d(
    id: &'static str,
    group: Group,
    label: &'static str,
    help: &'static str,
    kind: Kind,
    spot: Spot,
    zone: Zone,
) -> SettingDef {
    SettingDef { id, group, label, help, kind, spot, zone, session: false, os: false, mac_only: false, relaunch: false }
}

pub fn registry() -> &'static [SettingDef] {
    use Group::*;
    static R: std::sync::OnceLock<Vec<SettingDef>> = std::sync::OnceLock::new();
    R.get_or_init(|| {
        let color = |id, label, help, role, spot, zone| d(id, Appearance, label, help, Kind::Color(role), spot, zone);
        let shortcut = |id, label, help, clearable, zone| {
            d(id, General, label, help, Kind::Hotkey { clearable }, Spot::Chip(Chip::Shortcuts), zone)
        };
        vec![
            shortcut("hotkey", "Open Nōtrino", HOTKEY_HELP, false, Zone::Window),
            shortcut("hotkey_screenshot", "Open with screenshot", "Opens the panel with a screenshot attached.", true, Zone::ShotChip),
            SettingDef {
                os: true,
                mac_only: true,
                ..d("launch_at_login", General, "Launch at login", "", Kind::Bool, Spot::Chip(Chip::Startup), Zone::None)
            },
            SettingDef {
                relaunch: true,
                ..d(
                    "root",
                    General,
                    "Notes folder",
                    "Changing the folder doesn't move your notes.",
                    Kind::Folder,
                    Spot::Chip(Chip::Files),
                    Zone::None,
                )
            },
            d("panel_position", General, "Panel opens", "", Kind::Choice(&POSITION), Spot::Chip(Chip::Window), Zone::Window),
            d("window_behavior", General, "Window behavior", "", Kind::Choice(&BEHAVIOR), Spot::Chip(Chip::Window), Zone::Window),
            d("after_save_earlier", General, "After saving an earlier note", "", Kind::Choice(&AFTER_SAVE), Spot::Chip(Chip::Window), Zone::Footer),
            d("menu_bar_icon", General, "Show menu-bar icon", ICON_HELP, Kind::Bool, Spot::Chip(Chip::Window), Zone::Window),
            d("spell_check", General, "Check spelling while typing", "Words inside code are never checked.", Kind::Bool, Spot::Text, Zone::Text),
            d(
                "note_opens_at",
                General,
                "Long notes open at",
                "Where a note opened from the list shows first. Typing still goes at the end.",
                Kind::Choice(&NOTE_OPENS_AT),
                Spot::Text,
                Zone::Text,
            ),
            d("screenshot_default", Capture, "Attach a screenshot to new notes", "", Kind::Bool, Spot::ShotIcon, Zone::ShotChip),
            d(
                "precapture",
                Capture,
                "Capture as the panel opens",
                "Takes the shot the moment the panel appears, so the chip is instant. Needs Screen Recording.",
                Kind::Bool,
                Spot::ShotIcon,
                Zone::ShotChip,
            ),
            d("ocr_enabled", Capture, "Recognize text in screenshots", "", Kind::Bool, Spot::ShotIcon, Zone::ShotChip),
            d("appearance.palette", Appearance, "Palette", "", Kind::Palette, Spot::Card, Zone::Card),
            d("appearance.mode", Appearance, "Theme", "", Kind::Choice(&MODE), Spot::Card, Zone::Card),
            SettingDef {
                session: true,
                ..d(
                    "appearance.editing",
                    Appearance,
                    "Editing",
                    "Which set of colors the rows below change. Light follows dark until you change it.",
                    Kind::Choice(&EDITING),
                    Spot::Card,
                    Zone::Card,
                )
            },
            color("color.bg", "Background", "", Role::Bg, Spot::Card, Zone::Card),
            color("color.text", "Text", "", Role::Text, Spot::Text, Zone::Text),
            color("color.accent", "Accent", "Selection and links.", Role::Accent, Spot::Row, Zone::SelectedRow),
            color("color.highlight", "Highlight", "Search matches.", Role::Highlight, Spot::Match, Zone::Match),
            color("color.tag", "Draft pill", "The draft label and the note bar.", Role::Tag, Spot::Tag, Zone::Tag),
            d(
                "appearance.opacity",
                Appearance,
                "Panel opacity",
                "Lower lets what's behind the panel show through.",
                Kind::Range { min: 50.0, max: 100.0, step: 5.0, unit: "%", stepper: false },
                Spot::Card,
                Zone::Card,
            ),
            // The browse window's: the preview (the panel) has no zone for it.
            d(
                "row_pictures",
                Appearance,
                "Pictures in rows",
                "In the browse window's Rows view.",
                Kind::Choice(&ROW_PICTURES),
                Spot::Results,
                Zone::None,
            ),
            d("appearance.reduce_motion", Motion, "Reduce motion", "", Kind::Choice(&REDUCE), Spot::Chip(Chip::Motion), Zone::Card),
            d(
                "results_placement",
                Motion,
                "Results near the menu bar",
                "Applies the next time you search.",
                Kind::Choice(&PLACEMENT),
                Spot::Results,
                Zone::Results,
            ),
            d(
                "max_list_h",
                Motion,
                "Max list height",
                "The tallest the history and search lists grow.",
                Kind::Range { min: 200.0, max: 800.0, step: 10.0, unit: "px", stepper: false },
                Spot::Results,
                Zone::Results,
            ),
            d(
                "scrub_speed",
                Motion,
                "⌥-scroll speed",
                "",
                Kind::Range { min: 2.0, max: 16.0, step: 1.0, unit: "×", stepper: false },
                Spot::Chip(Chip::Motion),
                Zone::Results,
            ),
            SettingDef {
                mac_only: true,
                ..d(
                    "haptic",
                    Motion,
                    "Haptic tick",
                    "A trackpad tick when a pull is ready to release.",
                    Kind::Bool,
                    Spot::Chip(Chip::Motion),
                    Zone::Results,
                )
            },
            d(
                "drafts_keep",
                Advanced,
                "Keep dismissed drafts",
                "",
                Kind::Range { min: 1.0, max: 50.0, step: 1.0, unit: "", stepper: true },
                Spot::Chip(Chip::Drafts),
                Zone::Footer,
            ),
            d(
                "drafts_days",
                Advanced,
                "Keep them for",
                "",
                Kind::Range { min: 1.0, max: 90.0, step: 1.0, unit: "days", stepper: true },
                Spot::Chip(Chip::Drafts),
                Zone::Footer,
            ),
            d(
                "deleted_days",
                Advanced,
                "Keep deleted notes for",
                "0 sends them straight to the Trash. Each Mac clears out by its own number.",
                Kind::Range { min: 0.0, max: 90.0, step: 1.0, unit: "days", stepper: true },
                Spot::Chip(Chip::Drafts),
                Zone::Footer,
            ),
            d("reveal_settings", Advanced, "Settings files", "", Kind::Action("Reveal"), Spot::Chip(Chip::Files), Zone::None),
            d("reveal_log", Advanced, "Log", "", Kind::Action("Reveal"), Spot::Chip(Chip::Files), Zone::None),
            d(
                "reset_all",
                Advanced,
                "Reset all settings",
                "Keeps the notes folder and Launch at login.",
                Kind::Action("Reset…"),
                Spot::Chip(Chip::Files),
                Zone::None,
            ),
            // The About card's switch: no row, and nothing in the preview.
            d("check_updates", About, "Automatically check for updates", "", Kind::Bool, Spot::Card, Zone::None),
        ]
    })
}

pub fn def(id: &str) -> Option<&'static SettingDef> {
    registry().iter().find(|d| d.id == id)
}

/// The registry as the Settings window's rows: without those that do not exist on this platform, and without About's
/// (its card draws its switch).
pub fn visible() -> impl Iterator<Item = &'static SettingDef> {
    registry().iter().filter(|d| (!d.mac_only || cfg!(target_os = "macos")) && d.group != Group::About)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_unique_and_in_table_order() {
        let ids: Vec<_> = registry().iter().map(|d| d.id).collect();
        assert_eq!(ids.len(), 35);
        assert_eq!(
            (ids[0], ids[2], ids[3], ids[7], ids[8], ids[9], ids[31], ids[32], ids[33], ids[34]),
            (
                "hotkey",
                "launch_at_login",
                "root",
                "menu_bar_icon",
                "spell_check",
                "note_opens_at",
                "reveal_settings",
                "reveal_log",
                "reset_all",
                "check_updates"
            )
        );
        let mut u = ids.clone();
        u.sort();
        u.dedup();
        assert_eq!(u.len(), 35);
    }
    #[test]
    fn long_notes_open_at_follows_spelling() {
        let general: Vec<_> = registry().iter().filter(|d| d.group == Group::General).collect();
        let at = general.iter().position(|d| d.id == "note_opens_at").unwrap();
        assert_eq!(general[at - 1].id, "spell_check");
        let d = general[at];
        assert_eq!((d.label, d.help), ("Long notes open at", "Where a note opened from the list shows first. Typing still goes at the end."));
        let Kind::Choice(c) = d.kind else { panic!("a choice") };
        assert_eq!(c.iter().map(|c| (c.id, c.label)).collect::<Vec<_>>(), [("end", "End"), ("top", "Top")]);
        assert_eq!((d.spot, d.zone), (Spot::Text, Zone::Text));
    }
    #[test]
    fn opacity_follows_the_colors() {
        let rows: Vec<_> = registry().iter().filter(|d| d.group == Group::Appearance).collect();
        let at = rows.iter().position(|d| d.id == "appearance.opacity").unwrap();
        let (opacity, before) = (rows[at], rows[at - 1]);
        assert_eq!(before.id, "color.tag");
        assert_eq!((opacity.id, opacity.label), ("appearance.opacity", "Panel opacity"));
        assert!(matches!(opacity.kind, Kind::Range { min, max, step, unit: "%", stepper: false } if (min, max, step) == (50.0, 100.0, 5.0)));
        assert_eq!(opacity.zone, Zone::Card);
    }
    /// The browse window has no group of its own: its one setting ends Appearance, after the panel's opacity. The
    /// preview is the panel, which it doesn't change: no zone.
    #[test]
    fn pictures_in_rows_ends_appearance_as_thumbnail_or_icon() {
        let rows: Vec<_> = registry().iter().filter(|d| d.group == Group::Appearance).collect();
        let (last, before) = (rows[rows.len() - 1], rows[rows.len() - 2]);
        assert_eq!(before.id, "appearance.opacity");
        assert_eq!((last.id, last.label, last.help), ("row_pictures", "Pictures in rows", "In the browse window's Rows view."));
        let Kind::Choice(c) = last.kind else { panic!("a choice") };
        assert_eq!(c.iter().map(|c| (c.id, c.label)).collect::<Vec<_>>(), [("thumbnail", "Thumbnail"), ("glyph", "Icon")]);
        assert_eq!(last.zone, Zone::None);
        let g = groups().iter().find(|m| m.group == Group::Appearance).unwrap();
        assert!(g.description.contains("pictures in rows"), "the group says so: {}", g.description);
    }
    #[test]
    fn every_group_has_a_title_description_and_icon_file() {
        for g in [Group::General, Group::Capture, Group::Appearance, Group::Motion, Group::Advanced, Group::About] {
            let m = groups().iter().find(|m| m.group == g).unwrap();
            assert!(!m.title.is_empty() && m.description.ends_with('.'));
            let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("../notrino/ui/icons/settings-{}.svg", m.icon));
            assert!(p.exists(), "{}", p.display());
            assert!(registry().iter().any(|d| d.group == g), "{} has settings", m.title);
        }
        assert_eq!(groups().last().map(|m| m.group), Some(Group::About), "About comes last");
    }
    /// About's only setting is `check_updates`, on or off, stored and reset like any other. Its card draws the switch,
    /// so it is no row (`visible` leaves About out) and points at nothing in the preview.
    #[test]
    fn abouts_only_setting_is_check_updates() {
        let about: Vec<_> = registry().iter().filter(|d| d.group == Group::About).collect();
        assert_eq!(about.iter().map(|d| d.id).collect::<Vec<_>>(), ["check_updates"]);
        let d = about[0];
        assert!(matches!(d.kind, Kind::Bool));
        assert_eq!((d.label, d.help, d.zone), ("Automatically check for updates", "", Zone::None));
        assert!(!d.session && !d.os && !d.mac_only && !d.relaunch);
        assert!(visible().all(|d| d.group != Group::About), "the card draws it, not a row");
    }
    #[test]
    fn only_action_folder_os_and_browse_rows_have_no_zone_and_every_choice_has_two_or_three_options() {
        for d in registry() {
            // The browse window's rows: the preview is the panel's. About's switch is its card's.
            let elsewhere = d.id == "row_pictures" || d.group == Group::About;
            assert_eq!(d.zone == Zone::None, matches!(d.kind, Kind::Action(_) | Kind::Folder) || d.os || elsewhere, "{}", d.id);
            if let Kind::Choice(c) = d.kind {
                assert!((2..=3).contains(&c.len()), "{}", d.id);
            }
            if let Kind::Range { min, max, step, .. } = d.kind {
                assert!(min < max && step > 0.0, "{}", d.id);
            }
        }
    }
}
