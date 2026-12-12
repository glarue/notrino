//! The registry as the `[SettingRow]` model the Settings window draws, and the palette cards.

use super::registry::{groups, visible, Kind, SettingDef};
use super::SettingsStore;
use crate::theme::color::{Rgba, BLACK};
use crate::theme::palette::{builtins, Mode, Palette, Role, Roles};
use crate::theme::readable::{effective, Effective, Picked};
use crate::theme::AUTO;
use crate::{PaletteCard, SettingChoice, SettingKind, SettingRow, Swatch};
use slint::{ModelRc, VecModel};
use std::path::Path;

/// The editor that draws `k`. Exhaustive: a new `Kind` does not compile until it has one.
pub fn kind_of(k: &Kind) -> SettingKind {
    match k {
        Kind::Bool => SettingKind::Toggle,
        Kind::Choice(_) => SettingKind::Choice,
        Kind::Range { stepper: false, .. } => SettingKind::Slider,
        Kind::Range { stepper: true, .. } => SettingKind::Stepper,
        Kind::Color(_) => SettingKind::Color,
        Kind::Palette => SettingKind::Palette,
        Kind::Action(_) => SettingKind::Action,
        Kind::Hotkey { .. } => SettingKind::Hotkey,
        Kind::Folder => SettingKind::Folder,
    }
}

/// `p` as a folder row shows it: `~` for `home` itself, `~/rest` under it, otherwise the path as it is.
pub fn tilde(p: &Path, home: Option<&Path>) -> String {
    match home.and_then(|h| p.strip_prefix(h).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => format!("~/{}", rest.display()),
        None => p.display().to_string(),
    }
}

/// One row per `registry::visible()` def, in order, as the store has it now (colors for the edit slot; `relaunch` when a
/// change waits for the next launch). `expanded` is the color row whose editor is open, `recording` the shortcut row
/// being recorded. `h` is left 0 (the Ledger sets it). Only the open color row gets swatches (14 `effective`s at most).
pub fn rows(store: &SettingsStore, expanded: Option<&str>, recording: Option<&str>) -> Vec<SettingRow> {
    rows_in(store, &store.effective(), expanded, recording)
}

/// `rows` over `eff`, the edit slot's effective colors, which the caller has worked out (and shares).
pub fn rows_in(store: &SettingsStore, eff: &Effective, expanded: Option<&str>, recording: Option<&str>) -> Vec<SettingRow> {
    store.begin_rows();
    let picked = store.picked();
    visible().map(|d| row(store, &picked, eff, d, expanded == Some(d.id), recording == Some(d.id))).collect()
}

/// The swatches of `role`'s color row in `slot`: Auto first for Text, then each built-in palette's `slot` value for
/// `role` (lowercase hex), repeats dropped, in `builtins()` order. Each is drawn as it would show: `p` with `role` set
/// to it, made readable (`effective`). Text's hexes are drawn with Auto off, so each shows as that hex would even
/// while Text is on Auto; only the Auto swatch shows Auto.
pub fn swatches(p: &Picked, slot: Mode, role: Role) -> Vec<Swatch> {
    let mut hexes: Vec<String> = if role == Role::Text { vec![AUTO.into()] } else { vec![] };
    for pal in builtins() {
        let hex = in_slot(pal, slot).get(role).to_hex();
        if !hexes.contains(&hex) {
            hexes.push(hex);
        }
    }
    hexes
        .into_iter()
        .map(|hex| {
            let mut q = *p;
            if hex == AUTO {
                q.auto_text = true;
            } else {
                q.roles.set(role, color(&hex));
                if role == Role::Text {
                    q.auto_text = false;
                }
            }
            Swatch { color: effective(&q).roles.get(role).to_slint(), hex: hex.into() }
        })
        .collect()
}

/// The built-in palettes, each with its five role colors for `slot` (bg, text, accent, highlight, tag).
pub fn palette_cards(slot: Mode) -> Vec<PaletteCard> {
    builtins()
        .iter()
        .map(|p| {
            let r = in_slot(p, slot);
            let five = [r.bg, r.text, r.accent, r.highlight, r.tag].map(Rgba::to_slint);
            PaletteCard { id: p.id.into(), name: p.name.into(), swatches: model(five.to_vec()) }
        })
        .collect()
}

/// `p`'s roles for `slot`.
fn in_slot(p: &Palette, slot: Mode) -> &Roles {
    match slot {
        Mode::Dark => &p.dark,
        Mode::Light => &p.light,
    }
}

/// `d`'s row, `picked` and `eff` being the edit slot's pick and effective colors. A color row's well shows its color as
/// displayed (`eff`), while its hex and numbers show the stored pick (for Auto, the color Auto shows), so Return in an
/// untouched field emits nothing.
fn row(store: &SettingsStore, picked: &Picked, eff: &Effective, d: &SettingDef, expanded: bool, recording: bool) -> SettingRow {
    let value = store.get(d.id).unwrap_or_default();
    let mut r = SettingRow {
        id: d.id.into(),
        group: groups().iter().position(|g| g.group == d.group).unwrap_or_default() as i32,
        kind: kind_of(&d.kind),
        label: d.label.into(),
        help: d.help.into(),
        overridden: store.overridden(d.id),
        warn: store.warning_in(d.id, eff).unwrap_or_default().into(),
        adjusted: store.adjusted_in(d.id, eff),
        zone: d.zone as i32,
        expanded,
        recording,
        relaunch: store.pending_relaunch(d.id),
        ..Default::default()
    };
    match d.kind {
        Kind::Choice(cs) => {
            r.choices = model(cs.iter().map(|c| SettingChoice { id: c.id.into(), label: c.label.into() }).collect());
        }
        Kind::Range { min, max, step, unit, .. } => {
            r.num = value.parse::<f64>().unwrap_or(min) as f32;
            (r.min, r.max, r.step, r.unit) = (min as f32, max as f32, step as f32, unit.into());
        }
        Kind::Color(role) => {
            let shown = eff.roles.get(role);
            let c = if value == AUTO { shown } else { color(&value) };
            let (h, s, l) = c.to_hsl();
            r.color = shown.to_slint();
            r.rgb = model([c.r, c.g, c.b].map(|v| (v * 255.0).round() as i32).to_vec());
            r.hsl = model(vec![h.round() as i32 % 360, s.round() as i32, l.round() as i32]);
            if expanded {
                r.swatches = model(swatches(picked, store.slot(), role));
            }
        }
        Kind::Action(text) => r.action = text.into(),
        Kind::Hotkey { clearable } => {
            r.display = crate::hotkey::display(&value).into();
            r.can_clear = clearable;
        }
        Kind::Folder => r.display = tilde(Path::new(&value), dirs::home_dir().as_deref()).into(),
        Kind::Bool | Kind::Palette => {}
    }
    r.value = value.into();
    r
}

/// A resolved `#rrggbb` from the store (always valid; black otherwise).
fn color(hex: &str) -> Rgba {
    Rgba::hex(hex).unwrap_or(BLACK)
}

/// A model over `v`.
pub(crate) fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::settings::ledger::LedgerCtl;
    use crate::settings::{registry, Apply, Kind, SettingsStore};
    use i_slint_backend_testing::ElementHandle;
    use notrino_core::Settings;
    use slint::{ComponentHandle, Model};
    use std::cell::RefCell;
    use std::rc::Rc;
    use tempfile::TempDir;

    struct NoApply;
    impl Apply for NoApply {
        fn apply(&self, _id: &str, _s: &Settings) {}
    }

    pub(crate) use super::model;

    pub(crate) type Log = Rc<RefCell<Vec<String>>>;

    /// The first element whose accessible label is `label`.
    pub(crate) fn el(w: &crate::SettingsWindow, label: &str) -> Option<ElementHandle> {
        ElementHandle::find_by_accessible_label(w, label).next()
    }

    /// A store on a temp dir (system dark), a Settings window whose Ledger shows its rows (laid out by `LedgerCtl`, so
    /// they sit where the app puts them), the palette cards, and a log of the window's five callbacks as
    /// `"<callback> <id>=<value>"` (`setting-action`'s as `"action <id>=<verb>"`). The window is 860 × 2000 so every
    /// row is inside the list's clip (`ElementHandle` skips what a `Flickable` clips away).
    pub(crate) fn win() -> (TempDir, SettingsStore, crate::SettingsWindow, Log, Rc<LedgerCtl>) {
        i_slint_backend_testing::init_no_event_loop();
        let d = tempfile::tempdir().unwrap();
        let st = SettingsStore::new(Settings::default(), d.path().join("settings.toml"), Box::new(NoApply));
        st.set_system_dark(|| true);
        st.opened();
        let w = crate::SettingsWindow::new().unwrap();
        let lc = LedgerCtl::new(&w);
        lc.show(rows(&st, None, None));
        w.set_palettes(model(palette_cards(st.slot())));
        let log: Log = Default::default();
        let l = log.clone();
        w.on_setting_changed(move |id, v| l.borrow_mut().push(format!("changed {id}={v}")));
        let l = log.clone();
        w.on_revert(move |id| l.borrow_mut().push(format!("revert {id}=")));
        let l = log.clone();
        w.on_revert_palette(move || l.borrow_mut().push("revert-palette =".into()));
        let l = log.clone();
        w.on_toggle_expand(move |id| l.borrow_mut().push(format!("expand {id}=")));
        let l = log.clone();
        w.on_setting_action(move |id, verb| l.borrow_mut().push(format!("action {id}={verb}")));
        w.window().set_size(slint::LogicalSize::new(860.0, 2200.0));
        (d, st, w, log, lc)
    }

    #[test]
    fn every_kind_has_an_editor_branch() {
        let (_d, _st, w, _log, _lc) = win();
        for d in registry::visible() {
            let label = match d.kind {
                Kind::Choice(c) => format!("{}: {}", d.label, c[0].label),
                Kind::Color(_) => format!("{} color", d.label),
                Kind::Palette => "Palette: Graphite".into(),
                Kind::Action(a) => a.into(),
                Kind::Folder => format!("{}: Choose…", d.label),
                _ => d.label.into(),
            };
            assert!(el(&w, &label).is_some(), "{} has no control labeled {label:?}", d.id);
        }
    }

    #[test]
    fn folder_paths_show_home_as_a_tilde() {
        let h = Some(Path::new("/Users/g"));
        assert_eq!((tilde(Path::new("/Users/g/Notes"), h), tilde(Path::new("/Users/g"), h)), ("~/Notes".into(), "~".into()));
        assert_eq!((tilde(Path::new("/Users/gx/Notes"), h), tilde(Path::new("/Users/g/Notes"), None)), ("/Users/gx/Notes".into(), "/Users/g/Notes".into()));
    }

    #[test]
    fn each_control_reports_through_setting_changed() {
        let (_d, _st, w, log, _lc) = win();
        el(&w, "Open Nōtrino").unwrap().invoke_accessible_default_action();
        el(&w, "Capture as the panel opens").unwrap().invoke_accessible_default_action();
        el(&w, "Theme: Light").unwrap().invoke_accessible_default_action();
        el(&w, "Max list height").unwrap().invoke_accessible_increment_action();
        el(&w, "Keep dismissed drafts").unwrap().invoke_accessible_decrement_action();
        el(&w, "Palette: Clay").unwrap().invoke_accessible_default_action();
        el(&w, "Reveal").unwrap().invoke_accessible_default_action();
        el(&w, "Reset…").unwrap().invoke_accessible_default_action();
        el(&w, "Accent color").unwrap().invoke_accessible_default_action();
        assert_eq!(
            *log.borrow(),
            [
                "action hotkey=record",
                "changed precapture=false",
                "changed appearance.mode=light",
                "changed max_list_h=430",
                "changed drafts_keep=9",
                "changed appearance.palette=clay",
                "changed reveal_settings=",
                "changed reset_all=",
                "expand color.accent="
            ]
        );
    }

    #[test]
    fn an_overridden_color_row_offers_revert_and_swatches() {
        let (_d, st, w, log, lc) = win();
        st.opened();
        st.set("color.accent", "#39ff14").unwrap();
        lc.show(rows(&st, Some("color.accent"), None));
        let r = rows(&st, Some("color.accent"), None).into_iter().find(|r| r.id == "color.accent").unwrap();
        assert!(r.overridden && r.expanded && r.warn.is_empty() && !r.adjusted && r.swatches.row_count() == 3);
        assert_eq!(r.rgb.iter().collect::<Vec<i32>>(), [57, 255, 20]);
        el(&w, "Revert Accent").unwrap().invoke_accessible_default_action();
        el(&w, "Use #ad9a8c").unwrap().invoke_accessible_default_action();
        assert_eq!(*log.borrow(), ["revert color.accent=", "changed color.accent=#ad9a8c"]);
        assert!(el(&w, "Revert Background").is_none() && el(&w, "Accent hex").is_some());
    }

    #[test]
    fn the_palette_row_reverts_only_when_something_is_overridden() {
        let (_d, st, w, _log, lc) = win();
        st.opened();
        assert_eq!(el(&w, "Revert palette").unwrap().accessible_enabled(), Some(false));
        st.set("color.tag", "#ff00ff").unwrap();
        lc.show(rows(&st, None, None));
        assert_eq!(el(&w, "Revert palette").unwrap().accessible_enabled(), Some(true));
    }

    /// A row's label is spoken once, on its control: the label and help `Text`s are not accessibility nodes.
    #[test]
    fn a_row_label_names_only_its_control() {
        let (_d, _st, w, _log, _lc) = win();
        for label in ["Capture as the panel opens", "Max list height", "Keep dismissed drafts", "Palette", "Settings files"] {
            let n = ElementHandle::find_by_accessible_label(&w, label).count();
            assert!(n <= 1, "{label:?} is on {n} elements");
        }
        let help = "The tallest the history and search lists grow.";
        assert_eq!(ElementHandle::find_by_accessible_label(&w, help).count(), 0);
        assert_eq!(el(&w, "Max list height").unwrap().accessible_description().as_deref(), Some(help));
    }

    #[test]
    fn a_swatch_of_the_rows_own_color_emits_nothing() {
        let (_d, st, w, log, lc) = win();
        lc.show(rows(&st, Some("color.accent"), None));
        el(&w, "Use #adb9c5").unwrap().invoke_accessible_default_action();
        assert!(log.borrow().is_empty(), "{:?}", log.borrow());
    }

    #[test]
    fn swatches_offer_each_builtins_value_for_the_role() {
        use crate::theme::palette::Role;
        let p = Picked::of(builtins()[0].dark);
        let hexes = |slot, role| swatches(&p, slot, role).into_iter().map(|s| s.hex.to_string()).collect::<Vec<_>>();
        assert_eq!(hexes(Mode::Dark, Role::Bg), ["#1a1b1b", "#221d18", "#171b1e"]);
        assert_eq!(hexes(Mode::Dark, Role::Text), ["auto", "#eaebed", "#e5e1d9", "#dadfe1"]);
        assert_eq!(hexes(Mode::Dark, Role::Accent), ["#adb9c5", "#ad9a8c", "#8a9cd4"]);
        assert_eq!(hexes(Mode::Dark, Role::Highlight), ["#fcbf49"]);
        assert_eq!(hexes(Mode::Dark, Role::Tag), ["#cdc7dc", "#caaca7", "#d793b3"]);
        assert_eq!(hexes(Mode::Light, Role::Text), ["auto", "#212223", "#26211c", "#1f2224"]);
    }

    #[test]
    fn each_swatch_is_drawn_as_it_would_show() {
        use crate::theme::palette::Role;
        let mut p = Picked::of(builtins()[0].dark);
        p.roles.bg = Rgba::hex("#f2f3f5").unwrap();
        let rgba = |c: slint::Color| Rgba { r: f64::from(c.red()) / 255.0, g: f64::from(c.green()) / 255.0, b: f64::from(c.blue()) / 255.0, a: 1.0 };
        let text = swatches(&p, Mode::Dark, Role::Text);
        assert_eq!(text[1].color, crate::theme::readable::auto_text(p.roles.bg).to_slint(), "#eaebed on a light background shows as Auto");
        assert!(text.iter().all(|s| rgba(s.color).contrast(p.roles.bg) >= 4.5));
        assert!(swatches(&p, Mode::Dark, Role::Accent).iter().all(|s| rgba(s.color).contrast(p.roles.bg) >= 3.0));
    }

    #[test]
    fn the_text_row_offers_auto() {
        let (_d, st, w, log, lc) = win();
        lc.show(rows(&st, Some("color.text"), None));
        el(&w, "Use Auto").unwrap().invoke_accessible_default_action();
        assert_eq!(*log.borrow(), ["changed color.text=auto"]);
        st.set("color.text", "auto").unwrap();
        lc.show(rows(&st, Some("color.text"), None));
        assert_eq!(el(&w, "Text hex").unwrap().accessible_value().as_deref(), Some("auto"));
        el(&w, "Use Auto").unwrap().invoke_accessible_default_action();
        assert_eq!(log.borrow().len(), 1, "Auto again emits nothing");
    }

    /// Only the Auto swatch shows Auto: with Text on Auto, Text's hex swatches still draw as each hex would show.
    #[test]
    fn text_on_auto_leaves_the_hex_swatches_their_own_colors() {
        let (_d, st, _w, _log, _lc) = win();
        st.set("color.text", "auto").unwrap();
        let t = rows(&st, Some("color.text"), None).into_iter().find(|r| r.id == "color.text").unwrap();
        let s: Vec<Swatch> = t.swatches.iter().collect();
        let auto = st.effective().roles.text.to_slint();
        assert_eq!((s[0].hex.as_str(), s[0].color), ("auto", auto));
        assert_eq!((s[1].hex.as_str(), s[1].color), ("#eaebed", Rgba::hex("#eaebed").unwrap().to_slint()));
        assert_ne!(s[1].color, auto, "#eaebed is drawn as itself, not as Auto");
    }

    /// Each swatch costs one `effective`: a refresh draws at most 14 (one open row's), in either slot, and none with no row open.
    #[test]
    fn a_refresh_draws_at_most_fourteen_swatches() {
        let (_d, st, _w, _log, _lc) = win();
        for mode in ["dark", "light"] {
            st.set("appearance.editing", mode).unwrap();
            let n: usize = rows(&st, None, None).iter().map(|r| r.swatches.row_count()).sum();
            assert_eq!(n, 0, "{mode}: none open");
            let n: usize = rows(&st, Some("color.text"), None).iter().map(|r| r.swatches.row_count()).sum();
            assert!(n > 0 && n <= 14, "{mode}: {n}");
        }
    }

    /// Clicks the field labeled `label` and presses Return in it, leaving its text as it is.
    fn enter(w: &crate::SettingsWindow, label: &str) {
        use crate::app::key_tests::chord;
        use slint::platform::{Key, PointerEventButton};
        el(w, label).unwrap().mock_single_click(PointerEventButton::Left);
        chord(w.window(), &[], Key::Return);
    }

    /// Return in an untouched color field emits nothing: it would pin an override equal to the color, and HSL's rounded
    /// numbers would shift it. An edited field emits, and a pasted bare hex gets its `#`.
    #[test]
    fn return_in_an_untouched_color_field_emits_nothing() {
        let (_d, st, w, log, lc) = win();
        lc.show(rows(&st, Some("color.accent"), None));
        enter(&w, "Accent hex");
        enter(&w, "Accent red");
        el(&w, "Accent format: HSL").unwrap().invoke_accessible_default_action();
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(1));
        assert_eq!(el(&w, "Accent hue").unwrap().accessible_value().as_deref(), Some("210"), "#adb9c5 is hsl(210, 17, 73)");
        enter(&w, "Accent hue");
        enter(&w, "Accent lightness");
        assert!(log.borrow().is_empty(), "{:?}", log.borrow());
        // Typed in the focused field: leaving a field commits it, and an accept shows the stored color in the others.
        let hex = el(&w, "Accent hex").unwrap();
        hex.mock_single_click(slint::platform::PointerEventButton::Left);
        hex.set_accessible_value("39FF14");
        crate::app::key_tests::chord(w.window(), &[], slint::platform::Key::Return);
        assert_eq!(*log.borrow(), ["changed color.accent=#39FF14"]);
    }

    #[test]
    fn an_adjusted_row_shows_the_effective_well_and_the_stored_fields() {
        let (_d, st, w, _log, lc) = win();
        st.set("color.accent", "#112233").unwrap();
        let r = rows(&st, None, None).into_iter().find(|r| r.id == "color.accent").unwrap();
        assert!(r.adjusted && r.warn.is_empty() && r.value == "#112233");
        assert_eq!(r.color, st.effective().roles.accent.to_slint());
        assert_ne!(r.color, Rgba::hex("#112233").unwrap().to_slint());
        assert_eq!(r.rgb.iter().collect::<Vec<i32>>(), [17, 34, 51]);
        lc.show(rows(&st, None, None));
        assert!(el(&w, "Adjusted for readability").is_some() && el(&w, "⚠ Adjusted for readability").is_none());
        st.set("color.text", "auto").unwrap();
        let t = rows(&st, None, None).into_iter().find(|r| r.id == "color.text").unwrap();
        let auto = st.effective().roles.text;
        assert_eq!((t.value.as_str(), t.color), ("auto", auto.to_slint()));
        assert_eq!(t.rgb.iter().collect::<Vec<i32>>(), [auto.r, auto.g, auto.b].map(|v| (v * 255.0).round() as i32));
    }

    /// The well shows the adjusted color and the fields the pick, so Return in an untouched field still emits nothing.
    #[test]
    fn return_in_an_adjusted_rows_untouched_fields_emits_nothing() {
        let (_d, st, w, log, lc) = win();
        st.set("color.accent", "#112233").unwrap();
        lc.show(rows(&st, Some("color.accent"), None));
        enter(&w, "Accent hex");
        enter(&w, "Accent red");
        el(&w, "Accent format: HSL").unwrap().invoke_accessible_default_action();
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(1));
        enter(&w, "Accent hue");
        assert!(log.borrow().is_empty(), "{:?}", log.borrow());
    }

    /// Each field emits its encoding on Return: the hex field `#rrggbb` (`rgb:` typed there passes through), the
    /// numbers `rgb:r,g,b` (all three read together), and after "HSL", which relabels them, `hsl:h,s,l`. "RGB" puts the
    /// red, green and blue back.
    #[test]
    fn each_color_field_emits_its_encoding() {
        use crate::app::key_tests::chord;
        use slint::platform::{Key, PointerEventButton};
        let (_d, st, w, log, lc) = win();
        lc.show(rows(&st, Some("color.accent"), None));
        let enter = |label: &str, text: &str| {
            let f = el(&w, label).unwrap();
            f.mock_single_click(PointerEventButton::Left);
            f.set_accessible_value(text);
            chord(w.window(), &[], Key::Return);
        };
        let value = |label: &str| el(&w, label).map(|f| f.accessible_value().unwrap_or_default().to_string());
        enter("Accent hex", "#39ff14");
        enter("Accent hex", "rgb:1,2,3");
        // Return in one number field takes all three: green and red typed, Return in green.
        let green = el(&w, "Accent green").unwrap();
        green.mock_single_click(PointerEventButton::Left);
        el(&w, "Accent red").unwrap().set_accessible_value("57");
        green.set_accessible_value("255");
        chord(w.window(), &[], Key::Return);
        assert_eq!([value("Accent red"), value("Accent green"), value("Accent blue")], ["173", "185", "197"].map(|v| Some(v.into())), "#adb9c5 again");
        el(&w, "Accent format: HSL").unwrap().invoke_accessible_default_action();
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(1));
        assert_eq!(value("Accent red"), None, "relabeled");
        assert_eq!([value("Accent hue"), value("Accent saturation"), value("Accent lightness")], ["210", "17", "73"].map(|v| Some(v.into())));
        enter("Accent hue", "120");
        el(&w, "Accent format: RGB").unwrap().invoke_accessible_default_action();
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(1));
        assert_eq!((value("Accent red"), value("Accent hue")), (Some("173".into()), None));
        assert_eq!(
            *log.borrow(),
            ["changed color.accent=#39ff14", "changed color.accent=rgb:1,2,3", "changed color.accent=rgb:57,255,197", "changed color.accent=hsl:120,17,73"]
        );
    }

    #[test]
    fn the_notice_shows_in_the_footer_only_when_set() {
        let (_d, _st, w, _log, _lc) = win();
        let notice = "Couldn't save settings: read-only";
        assert!(el(&w, notice).is_none());
        w.set_notice(notice.into());
        assert!(el(&w, notice).is_some());
    }

    #[test]
    fn rows_follow_the_registry_and_carry_each_kinds_fields() {
        let d = tempfile::tempdir().unwrap();
        let st = SettingsStore::new(Settings::default(), d.path().join("settings.toml"), Box::new(NoApply));
        st.set_system_dark(|| true);
        st.opened();
        let rs = rows(&st, None, None);
        assert_eq!(rs.iter().map(|r| r.id.to_string()).collect::<Vec<_>>(), registry::visible().map(|d| d.id).collect::<Vec<_>>());
        let get = |id: &str| rs.iter().find(|r| r.id == id).unwrap().clone();
        let h = get("max_list_h");
        assert_eq!((h.kind, h.num, h.min, h.max, h.step, h.unit.as_str()), (crate::SettingKind::Slider, 420.0, 200.0, 800.0, 10.0, "px"));
        assert_eq!(get("drafts_days").kind, crate::SettingKind::Stepper);
        let m = get("appearance.mode");
        assert_eq!(m.choices.iter().map(|c| c.id.to_string()).collect::<Vec<_>>(), ["system", "light", "dark"]);
        assert_eq!((m.value.as_str(), m.group, m.zone), ("system", 2, crate::settings::Zone::Card as i32));
        let bg = get("color.bg");
        assert_eq!((bg.value.as_str(), bg.hsl.iter().collect::<Vec<i32>>()), ("#1a1b1b", vec![180, 2, 10]));
        assert_eq!(bg.swatches.row_count(), 0, "a collapsed row draws no swatches");
        let open = rows(&st, Some("color.bg"), None).into_iter().find(|r| r.id == "color.bg").unwrap();
        assert_eq!(open.swatches.iter().map(|s| s.hex.to_string()).collect::<Vec<_>>(), ["#1a1b1b", "#221d18", "#171b1e"]);
        assert_eq!((get("reveal_settings").action.as_str(), get("precapture").swatches.row_count()), ("Reveal", 0));
        let cards = palette_cards(crate::theme::palette::Mode::Light);
        assert_eq!(cards.iter().map(|c| c.name.to_string()).collect::<Vec<_>>(), ["Graphite", "Clay", "Slate"]);
        assert_eq!(cards[0].swatches.row_data(0), Some(crate::theme::color::Rgba::hex("#f2f3f5").unwrap().to_slint()));
    }

    /// "Keep deleted notes for" is a stepper of 0–90 days, the row right after the drafts' days, at 30; it sets, reads
    /// and resets like any stored setting.
    #[test]
    fn deleted_days_is_a_stepper_after_drafts_days() {
        let d = tempfile::tempdir().unwrap();
        let st = SettingsStore::new(Settings::default(), d.path().join("settings.toml"), Box::new(NoApply));
        st.set_system_dark(|| true);
        st.opened();
        let rs = rows(&st, None, None);
        let at = rs.iter().position(|r| r.id == "drafts_days").unwrap();
        let r = &rs[at + 1];
        assert_eq!((r.id.as_str(), r.kind), ("deleted_days", crate::SettingKind::Stepper));
        assert_eq!(r.label.as_str(), "Keep deleted notes for");
        assert_eq!(r.help.as_str(), "0 sends them straight to the Trash. Each Mac clears out by its own number.");
        assert_eq!((r.min, r.max, r.step, r.unit.as_str()), (0.0, 90.0, 1.0, "days"));
        assert_eq!((r.num, r.value.as_str()), (30.0, "30"));
        assert_eq!(r.zone, crate::settings::Zone::Footer as i32);
        st.set("deleted_days", "0").unwrap();
        assert_eq!((st.get("deleted_days").unwrap().as_str(), st.settings().deleted_days), ("0", 0));
        st.set("deleted_days", "120").unwrap();
        assert_eq!(st.get("deleted_days").unwrap(), "90", "clamped");
        st.revert("deleted_days").unwrap();
        assert_eq!((st.get("deleted_days").unwrap().as_str(), st.settings().deleted_days), ("30", 30));
    }
}
