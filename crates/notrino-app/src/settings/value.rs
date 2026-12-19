//! The codec between `Settings` fields and the strings the UI passes.

use super::registry::{def, Kind};
use crate::hotkey::ctl::Slot;
use crate::hotkey::{self, Chord};
use crate::theme::color::Rgba;
use crate::theme::palette::{by_id, Mode, Role};
use notrino_core::{AfterSave, PanelPosition, NoteOpensAt, ReduceMotion, ResultsPlacement, RoleOverrides, RowPictures, Settings, ThemeMode, WindowBehavior};
use std::path::{Path, PathBuf};

#[derive(Debug, PartialEq)]
pub enum SetError {
    UnknownId,
    BadValue(String),
    /// A value that parses but cannot be used, and why: a sentence for its row.
    Refused(String),
}

fn bad_value(id: &str, raw: &str) -> SetError {
    SetError::BadValue(format!("{id}: {raw:?}"))
}

/// Why a folder row refused a path.
const MISSING_FOLDER: &str = "Choose a folder that exists";

/// A folder row's new value: `raw` as written (a picked path, so a name may end in a space), when it is an absolute
/// path to an existing directory.
fn new_folder(raw: &str) -> Result<PathBuf, SetError> {
    let p = Path::new(raw);
    if p.is_absolute() && p.is_dir() {
        Ok(p.to_path_buf())
    } else {
        Err(SetError::Refused(MISSING_FOLDER.into()))
    }
}

/// Hex (`#` plus 3 or 6 digits), `rgb:r,g,b` (0-255), `hsl:h,s,l` or `hsv:h,s,v` (0-360, 0-100, 0-100; decimals
/// allowed). Always opaque.
pub fn parse_color(raw: &str) -> Option<Rgba> {
    let raw = raw.trim();
    let parts = |rest: &str| -> Option<[f64; 3]> {
        let v: Vec<f64> = rest.split(',').map(|p| p.trim().parse::<f64>().ok().filter(|n| n.is_finite())).collect::<Option<_>>()?;
        <[f64; 3]>::try_from(v).ok()
    };
    // A hue (0-360) and two percentages.
    let hue_and_percents = |rest: &str| -> Option<[f64; 3]> {
        let [h, a, b] = parts(rest)?;
        ((0.0..=360.0).contains(&h) && (0.0..=100.0).contains(&a) && (0.0..=100.0).contains(&b)).then_some([h, a, b])
    };
    if let Some(h) = raw.strip_prefix('#') {
        return if matches!(h.len(), 3 | 6) { Rgba::hex(h) } else { None };
    }
    if let Some(rest) = raw.strip_prefix("rgb:") {
        let [r, g, b] = parts(rest)?;
        if [r, g, b].iter().any(|n| !(0.0..=255.0).contains(n) || n.fract() != 0.0) {
            return None;
        }
        return Some(Rgba { r: r / 255.0, g: g / 255.0, b: b / 255.0, a: 1.0 });
    }
    if let Some(rest) = raw.strip_prefix("hsl:") {
        let [h, s, l] = hue_and_percents(rest)?;
        return Some(Rgba::from_hsl(h, s, l));
    }
    if let Some(rest) = raw.strip_prefix("hsv:") {
        let [h, s, v] = hue_and_percents(rest)?;
        return Some(Rgba::from_hsv(h, s, v));
    }
    None
}

fn role_slot(o: &mut RoleOverrides, role: Role) -> &mut Option<String> {
    match role {
        Role::Bg => &mut o.bg,
        Role::Text => &mut o.text,
        Role::Accent => &mut o.accent,
        Role::Highlight => &mut o.highlight,
        Role::Tag => &mut o.tag,
    }
}

fn resolved(s: &Settings, slot: Mode, role: Role) -> String {
    let mut a = s.appearance.clone();
    a.mode = match slot {
        Mode::Dark => ThemeMode::Dark,
        Mode::Light => ThemeMode::Light,
    };
    let p = crate::theme::resolve_with(&a, false, false).0;
    if role == Role::Text && p.auto_text {
        return crate::theme::AUTO.into();
    }
    p.roles.get(role).to_hex()
}

/// A stored shortcut as the UI sees it: its canonical form, or as written when it does not parse (`""` stays `""`).
fn shortcut(raw: &str) -> String {
    Chord::parse(raw).map_or_else(|| raw.into(), |c| c.canonical())
}

/// A shortcut row's new value: `""` on a `clearable` row, else the canonical form of a chord the recorder allows and
/// that `other` (the other shortcut, held by `held_by`) is not already.
fn new_shortcut(
    raw: &str,
    clearable: bool,
    other: &str,
    held_by: Slot,
    bad: impl Fn() -> SetError,
) -> Result<String, SetError> {
    if clearable && raw.is_empty() {
        return Ok(String::new());
    }
    let c = Chord::parse(raw).ok_or_else(bad)?;
    hotkey::check(&c).map_err(SetError::Refused)?;
    if Chord::parse(other).as_ref() == Some(&c) {
        return Err(SetError::Refused(held_by.already(&c)));
    }
    Ok(c.canonical())
}

fn pick<T: Copy>(raw: &str, table: &[(&str, T)]) -> Option<T> {
    table.iter().find(|(k, _)| *k == raw).map(|(_, v)| *v)
}
fn name<T: Copy + PartialEq>(v: T, table: &[(&'static str, T)]) -> String {
    table.iter().find(|(_, t)| *t == v).map(|(k, _)| *k).unwrap_or_default().into()
}

const POSITION: [(&str, PanelPosition); 2] = [("center", PanelPosition::Center), ("remember", PanelPosition::Remember)];
const BEHAVIOR: [(&str, WindowBehavior); 3] =
    [("normal", WindowBehavior::Normal), ("hide_on_click_away", WindowBehavior::HideOnClickAway), ("always_on_top", WindowBehavior::AlwaysOnTop)];
const AFTER: [(&str, AfterSave); 2] = [("close", AfterSave::Close), ("list", AfterSave::List)];
const MODE: [(&str, ThemeMode); 3] = [("system", ThemeMode::System), ("light", ThemeMode::Light), ("dark", ThemeMode::Dark)];
const REDUCE: [(&str, ReduceMotion); 3] = [("system", ReduceMotion::System), ("on", ReduceMotion::On), ("off", ReduceMotion::Off)];
const PLACEMENT: [(&str, ResultsPlacement); 2] = [("flip", ResultsPlacement::Flip), ("push", ResultsPlacement::Push)];
const NOTE_OPENS_AT: [(&str, NoteOpensAt); 2] = [("end", NoteOpensAt::End), ("top", NoteOpensAt::Top)];
const ROW_PICTURES: [(&str, RowPictures); 2] = [("thumbnail", RowPictures::Thumbnail), ("glyph", RowPictures::Glyph)];

/// The stored value of `id` as the UI sees it. None for unknown, session and Action ids.
pub fn read(s: &Settings, slot: Mode, id: &str) -> Option<String> {
    let d = def(id)?;
    if d.session {
        return None;
    }
    if let Kind::Color(role) = d.kind {
        return Some(resolved(s, slot, role));
    }
    let b = |v: bool| v.to_string();
    Some(match id {
        "hotkey" => shortcut(&s.hotkey),
        "hotkey_screenshot" => shortcut(&s.hotkey_screenshot),
        "root" => s.root.to_string_lossy().into_owned(),
        "panel_position" => name(s.panel_position, &POSITION),
        "window_behavior" => name(s.window_behavior, &BEHAVIOR),
        "after_save_earlier" => name(s.after_save_earlier, &AFTER),
        "menu_bar_icon" => b(s.menu_bar_icon),
        "screenshot_default" => b(s.screenshot_default),
        "precapture" => b(s.precapture),
        "ocr_enabled" => b(s.ocr_enabled),
        "spell_check" => b(s.spell_check),
        "check_updates" => b(s.check_updates),
        "appearance.palette" => s.appearance.palette.clone(),
        "appearance.mode" => name(s.appearance.mode, &MODE),
        "appearance.reduce_motion" => name(s.appearance.reduce_motion, &REDUCE),
        "results_placement" => name(s.results_placement.unwrap_or(ResultsPlacement::Flip), &PLACEMENT),
        // Held to the range the panel uses (`opacity_of`): a hand-edited 7 reads 50, as it shows.
        "appearance.opacity" => ((crate::theme::opacity_of(s.appearance.opacity) * 100.0).round() as u8).to_string(),
        "row_pictures" => name(s.row_pictures, &ROW_PICTURES),
        "note_opens_at" => name(s.note_opens_at, &NOTE_OPENS_AT),
        "max_list_h" => s.max_list_h.to_string(),
        "scrub_speed" => s.scrub_speed.unwrap_or(8).to_string(),
        "haptic" => b(s.haptic.unwrap_or(true)),
        "drafts_keep" => s.drafts_keep.to_string(),
        "drafts_days" => s.drafts_days.to_string(),
        "deleted_days" => s.deleted_days.to_string(),
        _ => return None,
    })
}

fn parse_range(id: &str, raw: &str, min: f64, max: f64, step: f64) -> Result<u32, SetError> {
    let n: f64 = match raw.trim().parse() {
        Ok(n) if f64::is_finite(n) => n,
        _ => return Err(bad_value(id, raw)),
    };
    let n = n.clamp(min, max);
    Ok((min + ((n - min) / step).round() * step).clamp(min, max) as u32)
}

/// Sets `id` from the UI's string. Ranges clamp and snap; anything unparseable is refused and nothing changes. A
/// shortcut is stored canonical; one the recorder does not allow, or the other shortcut's, is `Refused`. A folder is
/// stored as written; one that is not an absolute path to an existing directory is `Refused`.
pub fn write(s: &mut Settings, slot: Mode, id: &str, raw: &str) -> Result<(), SetError> {
    let d = def(id).filter(|d| !d.session).ok_or(SetError::UnknownId)?;
    let bad = || bad_value(id, raw);
    match d.kind {
        Kind::Action(_) => return Err(SetError::UnknownId),
        Kind::Color(role) => {
            let auto = raw.trim().eq_ignore_ascii_case(crate::theme::AUTO);
            if auto && role != Role::Text {
                return Err(bad());
            }
            let stored = if auto { crate::theme::AUTO.to_string() } else { parse_color(raw).ok_or_else(bad)?.to_hex() };
            let o = s.appearance.active_mut();
            let r = match slot {
                Mode::Dark => &mut o.dark,
                Mode::Light => &mut o.light,
            };
            *role_slot(r, role) = Some(stored);
        }
        Kind::Palette => {
            by_id(raw).ok_or_else(bad)?;
            s.appearance.palette = raw.into();
        }
        Kind::Bool => {
            let v = match raw {
                "true" => true,
                "false" => false,
                _ => return Err(bad()),
            };
            match id {
                "menu_bar_icon" => s.menu_bar_icon = v,
                "screenshot_default" => s.screenshot_default = v,
                "precapture" => s.precapture = v,
                "ocr_enabled" => s.ocr_enabled = v,
                "spell_check" => s.spell_check = v,
                "check_updates" => s.check_updates = v,
                "haptic" => s.haptic = Some(v),
                _ => return Err(SetError::UnknownId),
            }
        }
        Kind::Choice(_) => match id {
            "panel_position" => s.panel_position = pick(raw, &POSITION).ok_or_else(bad)?,
            "window_behavior" => s.window_behavior = pick(raw, &BEHAVIOR).ok_or_else(bad)?,
            "after_save_earlier" => s.after_save_earlier = pick(raw, &AFTER).ok_or_else(bad)?,
            "appearance.mode" => s.appearance.mode = pick(raw, &MODE).ok_or_else(bad)?,
            "appearance.reduce_motion" => s.appearance.reduce_motion = pick(raw, &REDUCE).ok_or_else(bad)?,
            "results_placement" => s.results_placement = Some(pick(raw, &PLACEMENT).ok_or_else(bad)?),
            "row_pictures" => s.row_pictures = pick(raw, &ROW_PICTURES).ok_or_else(bad)?,
            "note_opens_at" => s.note_opens_at = pick(raw, &NOTE_OPENS_AT).ok_or_else(bad)?,
            _ => return Err(SetError::UnknownId),
        },
        Kind::Hotkey { clearable } => match id {
            "hotkey" => s.hotkey = new_shortcut(raw, clearable, &s.hotkey_screenshot, Slot::Shot, bad)?,
            "hotkey_screenshot" => s.hotkey_screenshot = new_shortcut(raw, clearable, &s.hotkey, Slot::Open, bad)?,
            _ => return Err(SetError::UnknownId),
        },
        Kind::Folder => match id {
            "root" => s.root = new_folder(raw)?,
            _ => return Err(SetError::UnknownId),
        },
        Kind::Range { min, max, step, .. } => {
            let n = parse_range(id, raw, min, max, step)?;
            match id {
                "appearance.opacity" => s.appearance.opacity = n as u8,
                "max_list_h" => s.max_list_h = n,
                "scrub_speed" => s.scrub_speed = Some(n),
                "drafts_keep" => s.drafts_keep = n as usize,
                "drafts_days" => s.drafts_days = n,
                "deleted_days" => s.deleted_days = n,
                _ => return Err(SetError::UnknownId),
            }
        }
    }
    Ok(())
}

/// Puts `id` back to its default: a color drops the active palette's override for `slot` (and the palette's entry
/// once empty); the three motion overrides become unset; anything else takes `Settings::default()`'s value.
pub fn clear(s: &mut Settings, slot: Mode, id: &str) -> Result<(), SetError> {
    let d = def(id).filter(|d| !d.session).ok_or(SetError::UnknownId)?;
    if let Kind::Color(role) = d.kind {
        let key = s.appearance.palette.clone();
        if let Some(o) = s.appearance.overrides.get_mut(&key) {
            let r = match slot {
                Mode::Dark => &mut o.dark,
                Mode::Light => &mut o.light,
            };
            *role_slot(r, role) = None;
            if o.is_empty() {
                s.appearance.overrides.remove(&key);
            }
        }
        return Ok(());
    }
    let def = Settings::default();
    match id {
        "hotkey" => s.hotkey = def.hotkey,
        "hotkey_screenshot" => s.hotkey_screenshot = def.hotkey_screenshot,
        "root" => s.root = def.root,
        "results_placement" => s.results_placement = None,
        "haptic" => s.haptic = None,
        "scrub_speed" => s.scrub_speed = None,
        "panel_position" => s.panel_position = def.panel_position,
        "window_behavior" => s.window_behavior = def.window_behavior,
        "after_save_earlier" => s.after_save_earlier = def.after_save_earlier,
        "menu_bar_icon" => s.menu_bar_icon = def.menu_bar_icon,
        "screenshot_default" => s.screenshot_default = def.screenshot_default,
        "precapture" => s.precapture = def.precapture,
        "ocr_enabled" => s.ocr_enabled = def.ocr_enabled,
        "spell_check" => s.spell_check = def.spell_check,
        "check_updates" => s.check_updates = def.check_updates,
        "appearance.palette" => s.appearance.palette = def.appearance.palette,
        "appearance.mode" => s.appearance.mode = def.appearance.mode,
        "appearance.reduce_motion" => s.appearance.reduce_motion = def.appearance.reduce_motion,
        "appearance.opacity" => s.appearance.opacity = def.appearance.opacity,
        "row_pictures" => s.row_pictures = def.row_pictures,
        "note_opens_at" => s.note_opens_at = def.note_opens_at,
        "max_list_h" => s.max_list_h = def.max_list_h,
        "drafts_keep" => s.drafts_keep = def.drafts_keep,
        "drafts_days" => s.drafts_days = def.drafts_days,
        "deleted_days" => s.deleted_days = def.deleted_days,
        _ => return Err(SetError::UnknownId),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::registry::registry;
    use super::*;

    #[test]
    fn text_takes_auto_and_the_other_roles_refuse_it() {
        let mut s = Settings::default();
        write(&mut s, Mode::Dark, "color.text", " Auto").unwrap();
        assert_eq!(s.appearance.active().dark.text.as_deref(), Some("auto"));
        assert_eq!((read(&s, Mode::Dark, "color.text").unwrap(), read(&s, Mode::Light, "color.text").unwrap()), ("auto".into(), "auto".into()));
        assert!(matches!(write(&mut s, Mode::Dark, "color.accent", "auto"), Err(SetError::BadValue(_))));
        clear(&mut s, Mode::Dark, "color.text").unwrap();
        assert_eq!(read(&s, Mode::Dark, "color.text").unwrap(), "#eaebed");
    }

    #[test]
    fn long_notes_open_at_reads_end_and_takes_top() {
        let mut s = Settings::default();
        assert_eq!(read(&s, Mode::Dark, "note_opens_at").unwrap(), "end");
        write(&mut s, Mode::Dark, "note_opens_at", "top").unwrap();
        assert_eq!((s.note_opens_at, read(&s, Mode::Dark, "note_opens_at").unwrap().as_str()), (notrino_core::NoteOpensAt::Top, "top"));
        assert!(matches!(write(&mut s, Mode::Dark, "note_opens_at", "middle"), Err(SetError::BadValue(_))));
        assert_eq!(s.note_opens_at, notrino_core::NoteOpensAt::Top, "a bad value leaves it");
        clear(&mut s, Mode::Dark, "note_opens_at").unwrap();
        assert_eq!(s.note_opens_at, notrino_core::NoteOpensAt::End);
    }

    /// `check_updates` reads `true` by default, takes `false` (kept as `check_updates = false` in settings.toml), and
    /// its reset puts `true` back.
    #[test]
    fn check_updates_reads_true_takes_false_and_resets_to_true() {
        let mut s = Settings::default();
        assert_eq!(read(&s, Mode::Dark, "check_updates").unwrap(), "true");
        write(&mut s, Mode::Dark, "check_updates", "false").unwrap();
        assert_eq!((s.check_updates, read(&s, Mode::Dark, "check_updates").unwrap().as_str()), (false, "false"));
        let text = toml::to_string_pretty(&s).unwrap();
        assert!(text.contains("check_updates = false"), "{text}");
        assert_eq!(toml::from_str::<Settings>(&text).unwrap(), s);
        assert!(matches!(write(&mut s, Mode::Dark, "check_updates", "yes"), Err(SetError::BadValue(_))));
        clear(&mut s, Mode::Dark, "check_updates").unwrap();
        assert!(s.check_updates);
    }

    #[test]
    fn pictures_in_rows_reads_thumbnail_and_takes_glyph() {
        let mut s = Settings::default();
        assert_eq!(read(&s, Mode::Dark, "row_pictures").unwrap(), "thumbnail");
        write(&mut s, Mode::Dark, "row_pictures", "glyph").unwrap();
        assert_eq!((s.row_pictures, read(&s, Mode::Dark, "row_pictures").unwrap().as_str()), (notrino_core::RowPictures::Glyph, "glyph"));
        assert!(matches!(write(&mut s, Mode::Dark, "row_pictures", "tiles"), Err(SetError::BadValue(_))));
        assert_eq!(s.row_pictures, notrino_core::RowPictures::Glyph, "a bad value leaves it");
        clear(&mut s, Mode::Dark, "row_pictures").unwrap();
        assert_eq!(s.row_pictures, notrino_core::RowPictures::Thumbnail);
    }

    #[test]
    fn every_stored_def_reads_writes_and_clears() {
        for d in registry().iter().filter(|d| !d.session && !d.os && !matches!(d.kind, Kind::Action(_))) {
            let mut s = Settings::default();
            let was = read(&s, Mode::Dark, d.id).expect(d.id);
            let new = match d.kind {
                Kind::Bool => if was == "true" { "false" } else { "true" }.to_string(),
                Kind::Choice(c) => c.iter().find(|c| c.id != was).unwrap().id.into(),
                Kind::Range { max, .. } => max.to_string(),
                Kind::Color(_) => "#123456".into(),
                Kind::Palette => "clay".into(),
                Kind::Hotkey { .. } => "Alt+KeyJ".into(),
                Kind::Folder => std::env::temp_dir().to_string_lossy().into_owned(),
                Kind::Action(_) => unreachable!(),
            };
            write(&mut s, Mode::Dark, d.id, &new).expect(d.id);
            assert_eq!(read(&s, Mode::Dark, d.id).unwrap(), new, "{}", d.id);
            let back: Settings = toml::from_str(&toml::to_string_pretty(&s).unwrap()).unwrap();
            assert_eq!(back, s, "{}", d.id);
            clear(&mut s, Mode::Dark, d.id).unwrap();
            assert_eq!(read(&s, Mode::Dark, d.id).unwrap(), was, "{}", d.id);
        }
    }
    #[cfg(target_os = "macos")]
    #[test]
    fn hotkeys_store_one_canonical_form_and_refuse_what_cannot_work() {
        let (mut s, d) = (Settings::default(), Mode::Dark);
        write(&mut s, d, "hotkey", "shift+cmd+j").unwrap();
        assert_eq!((s.hotkey.as_str(), read(&s, d, "hotkey").unwrap().as_str()), ("CmdOrCtrl+Shift+KeyJ", "CmdOrCtrl+Shift+KeyJ"));
        assert!(matches!(write(&mut s, d, "hotkey", ""), Err(SetError::BadValue(_))), "Open Nōtrino always has one");
        assert!(matches!(write(&mut s, d, "hotkey", "Cmd+"), Err(SetError::BadValue(_))));
        assert_eq!(write(&mut s, d, "hotkey", "Cmd+Space"), Err(SetError::Refused("⌘Space is reserved for Spotlight".into())));
        assert_eq!(write(&mut s, d, "hotkey_screenshot", "CmdOrCtrl+Shift+KeyJ"), Err(SetError::Refused("⇧⌘J already opens Nōtrino".into())));
        write(&mut s, d, "hotkey_screenshot", "Alt+KeyS").unwrap();
        assert_eq!(write(&mut s, d, "hotkey", "Alt+S"), Err(SetError::Refused("⌥S already opens with a screenshot".into())));
        write(&mut s, d, "hotkey_screenshot", "").unwrap();
        assert_eq!(s.hotkey_screenshot, "");
        let mut h = Settings { hotkey: "Shift+CmdOrCtrl+Space".into(), ..Default::default() };
        assert_eq!(read(&h, d, "hotkey").unwrap(), "CmdOrCtrl+Shift+Space", "a hand-written order reads canonical");
        h.hotkey = "Hyper+K".into();
        assert_eq!(read(&h, d, "hotkey").unwrap(), "Hyper+K", "garbage reads as written");
    }
    #[test]
    fn the_notes_folder_must_be_an_existing_folder() {
        let d = tempfile::tempdir().unwrap();
        let odd = d.path().join(if cfg!(windows) { "Nōtes & Co" } else { "Nōtes & <Co>" });
        std::fs::create_dir(&odd).unwrap();
        std::fs::write(d.path().join("file"), "").unwrap();
        let (mut s, m) = (Settings::default(), Mode::Dark);
        write(&mut s, m, "root", odd.to_str().unwrap()).unwrap();
        assert_eq!((s.root.as_path(), read(&s, m, "root").unwrap()), (odd.as_path(), odd.to_string_lossy().into_owned()));
        for bad in ["", "relative/notes", d.path().join("missing").to_str().unwrap(), d.path().join("file").to_str().unwrap()] {
            assert_eq!(write(&mut s, m, "root", bad), Err(SetError::Refused("Choose a folder that exists".into())), "{bad}");
        }
        clear(&mut s, m, "root").unwrap();
        assert_eq!(s.root, Settings::default().root);
    }
    /// A folder is stored verbatim: a name ending in a space (legal on macOS, not on Windows) stays that folder.
    #[cfg(unix)]
    #[test]
    fn a_folder_name_ending_in_a_space_round_trips() {
        let d = tempfile::tempdir().unwrap();
        let x = d.path().join("x ");
        std::fs::create_dir(&x).unwrap();
        let (mut s, m) = (Settings::default(), Mode::Dark);
        write(&mut s, m, "root", x.to_str().unwrap()).unwrap();
        assert_eq!((s.root.as_path(), read(&s, m, "root").unwrap()), (x.as_path(), x.to_string_lossy().into_owned()));
        let back: Settings = toml::from_str(&toml::to_string_pretty(&s).unwrap()).unwrap();
        assert_eq!(back.root, x);
    }
    #[test]
    fn every_option_of_every_choice_round_trips() {
        for d in registry().iter().filter(|d| !d.session) {
            if let Kind::Choice(opts) = d.kind {
                for o in opts {
                    let mut s = Settings::default();
                    write(&mut s, Mode::Dark, d.id, o.id).unwrap_or_else(|e| panic!("{} {}: {e:?}", d.id, o.id));
                    assert_eq!(read(&s, Mode::Dark, d.id).unwrap(), o.id, "{}", d.id);
                }
            }
        }
    }
    #[test]
    fn bad_values_are_refused_and_ranges_clamp_and_snap() {
        let mut s = Settings::default();
        let d = Mode::Dark;
        assert_eq!(write(&mut s, d, "nope", "1"), Err(SetError::UnknownId));
        for (id, raw) in [
            ("color.accent", "zzz"),
            ("color.accent", "rgb:999,0,0"),
            ("max_list_h", "NaN"),
            ("max_list_h", "tall"),
            ("appearance.mode", "sepia"),
            ("appearance.palette", "neon"),
            ("precapture", "yes"),
        ] {
            assert!(matches!(write(&mut s, d, id, raw), Err(SetError::BadValue(_))), "{id} {raw}");
        }
        assert_eq!(s, Settings::default());
        write(&mut s, d, "max_list_h", "5000").unwrap();
        assert_eq!(s.max_list_h, 800);
        write(&mut s, d, "max_list_h", "337").unwrap();
        assert_eq!(s.max_list_h, 340);
    }
    #[test]
    fn a_hand_edited_opacity_reads_back_clamped() {
        let d = Mode::Dark;
        for (stored, shown) in [(7, "50"), (0, "50"), (50, "50"), (85, "85"), (100, "100"), (255, "100")] {
            let mut s = Settings::default();
            s.appearance.opacity = stored;
            assert_eq!(read(&s, d, "appearance.opacity").unwrap(), shown, "{stored}");
        }
    }

    #[test]
    fn opacity_is_clamped_and_stepped() {
        let (mut s, d) = (Settings::default(), Mode::Dark);
        assert_eq!(read(&s, d, "appearance.opacity").unwrap(), "100");
        write(&mut s, d, "appearance.opacity", "7").unwrap();
        assert_eq!(s.appearance.opacity, 50);
        write(&mut s, d, "appearance.opacity", "83").unwrap();
        assert_eq!(s.appearance.opacity, 85);
        write(&mut s, d, "appearance.opacity", "100").unwrap();
        assert_eq!(s.appearance.opacity, 100);
        write(&mut s, d, "appearance.opacity", "70").unwrap();
        for raw in ["x", "NaN"] {
            assert!(matches!(write(&mut s, d, "appearance.opacity", raw), Err(SetError::BadValue(_))), "{raw}");
            assert_eq!(s.appearance.opacity, 70, "{raw} leaves the value");
        }
        clear(&mut s, d, "appearance.opacity").unwrap();
        assert_eq!(s.appearance.opacity, 100);
    }
    #[test]
    fn colors_write_to_the_slot_and_each_palette_keeps_its_own() {
        let (mut s, d) = (Settings::default(), Mode::Dark);
        write(&mut s, d, "color.accent", "rgb:17,34,51").unwrap();
        let o = s.appearance.active();
        assert_eq!((o.dark.accent.as_deref(), o.light.accent), (Some("#112233"), None));
        write(&mut s, d, "appearance.palette", "clay").unwrap();
        assert_eq!(read(&s, d, "color.accent").unwrap(), "#ad9a8c", "Clay's own accent");
        assert!(s.appearance.active().is_empty());
        write(&mut s, d, "color.tag", "#ff00ff").unwrap();
        write(&mut s, d, "appearance.palette", "graphite").unwrap();
        assert_eq!((read(&s, d, "color.accent").unwrap(), read(&s, d, "color.tag").unwrap()), ("#112233".into(), "#cdc7dc".into()));
        clear(&mut s, d, "color.accent").unwrap();
        assert!(!s.appearance.overrides.contains_key("graphite"));
        assert_eq!(s.appearance.overrides["clay"].dark.tag.as_deref(), Some("#ff00ff"));
    }
    #[test]
    fn colors_parse_hex_rgb_and_hsl_and_refuse_the_rest() {
        assert_eq!(parse_color("#abc").unwrap().to_hex(), "#aabbcc");
        assert_eq!(parse_color("hsl:0,100,50").unwrap().to_hex(), "#ff0000");
        for bad in ["#12345678", "abc", "rgb:1,2", "rgb:256,0,0", "rgb:1.5,0,0", "hsl:361,0,0", "hsl:0,101,0", "hsl:NaN,0,0", ""] {
            assert!(parse_color(bad).is_none(), "{bad}");
        }
    }
    #[test]
    fn colors_parse_hsv() {
        assert_eq!(parse_color("hsv:0,100,100").unwrap().to_hex(), "#ff0000");
        assert_eq!(parse_color("hsv:120,50,80").unwrap().to_hex(), "#66cc66");
        assert!(parse_color("hsv:120.5,50.25,80").is_some());
        for bad in ["hsv:361,0,0", "hsv:0,101,0", "hsv:0,0,-1", "hsv:0,0"] {
            assert!(parse_color(bad).is_none(), "{bad}");
        }
    }
    #[test]
    fn session_and_action_ids_are_not_the_codecs() {
        let mut s = Settings::default();
        assert_eq!(read(&s, Mode::Dark, "appearance.editing"), None);
        assert_eq!(read(&s, Mode::Dark, "reveal_settings"), None);
        assert_eq!(write(&mut s, Mode::Dark, "appearance.editing", "light"), Err(SetError::UnknownId));
        assert_eq!(clear(&mut s, Mode::Dark, "reveal_settings"), Err(SetError::UnknownId));
    }
}
