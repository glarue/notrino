//! The live theme: resolves `[appearance]` against the system mode and pushes the tokens into Slint's `Theme`.

use std::cell::{Cell, RefCell};

use slint::ComponentHandle;

use super::color::Rgba;
use super::palette::{Mode, Roles};
use super::readable::effective;
use super::tags::tag_colors;
use super::tokens::Tokens;
use crate::PanelWindow;

/// Sets all 34 color tokens of a Slint global that declares them (`Theme`, `PreviewTheme`) from `Tokens`, and its 3 tag
/// color arrays from `tag_colors`. `Tokens` is destructured whole, so a token added there and left out here does not
/// compile, and each one listed is set.
macro_rules! set_tokens {
    ($t:expr, $k:expr) => {
        set_tokens!(@ $t, $k;
            card set_card,
            fg set_fg,
            dim set_dim,
            placeholder set_placeholder,
            blue set_blue,
            error set_error,
            hover set_hover,
            pressed set_pressed,
            accent set_accent,
            selection set_selection,
            hairline set_hairline,
            tip_bg set_tip_bg,
            tip_border set_tip_border,
            card_border set_card_border,
            row_hover set_row_hover,
            row_selected set_row_selected,
            head_bg set_head_bg,
            head_fg set_head_fg,
            time_fg set_time_fg,
            tags_fg set_tags_fg,
            cap_fg set_cap_fg,
            glow set_glow,
            pill_bg set_pill_bg,
            pill_fg set_pill_fg,
            ink set_ink,
            spark set_spark,
            hit_bg set_hit_bg,
            search_fade_sel set_search_fade_sel,
            search_fade_hover set_search_fade_hover,
            chip_edit_bg set_chip_edit_bg,
            chip_edit_fg set_chip_edit_fg,
            chip_append_bg set_chip_append_bg,
            chip_append_fg set_chip_append_fg,
            conflict_bg set_conflict_bg,
        )
    };
    (@ $t:expr, $k:expr; $($field:ident $set:ident,)*) => {{
        let (t, k) = ($t, $k);
        let Tokens { $($field),* } = *k;
        $(t.$set($field.to_slint());)*
        let tags = tag_colors(k);
        t.set_tag_text(colors(tags.text));
        t.set_tag_pill_fg(colors(tags.pill_fg));
        t.set_tag_pill_bg(colors(tags.pill_bg));
    }};
}

/// Eight colors as a Slint `[color]`.
fn colors(c: [Rgba; 8]) -> slint::ModelRc<slint::Color> {
    slint::ModelRc::new(slint::VecModel::from(c.map(Rgba::to_slint).to_vec()))
}

/// Sets all 34 color tokens and the 3 tag color arrays of the Slint `Theme` global.
pub fn apply(t: &crate::Theme<'_>, k: &Tokens) {
    set_tokens!(t, k);
}

/// Sets all 34 color tokens and the 3 tag color arrays of the Settings window's `PreviewTheme` global (the preview's
/// own colors).
pub fn apply_preview(t: &crate::PreviewTheme<'_>, k: &Tokens) {
    set_tokens!(t, k);
}

/// A stored opacity percent as a fraction, held to the setting's 50..=100 (a hand-edited file may hold any u8).
pub fn opacity_of(percent: u8) -> f64 {
    f64::from(percent.clamp(50, 100)) / 100.0
}

/// Owns the user's appearance and what the panel shows now; refreshes on every show so a system flip while the
/// panel was hidden lands before it orders in.
pub struct ThemeCtl {
    appearance: RefCell<notrino_core::Appearance>,
    system_dark: RefCell<Box<dyn Fn() -> bool>>,
    /// True when the system asks for Reduce transparency: the panel then stays opaque.
    reduce_transparency: RefCell<Box<dyn Fn() -> bool>>,
    /// The effective opacity (0.5..=1.0) the last refresh applied; 1.0 until the first.
    opacity: Cell<f64>,
    /// The last effective roles, mode and tokens (None until the first refresh).
    applied: Cell<Option<(Roles, Mode, Tokens)>>,
    /// The effective tokens the last refresh resolved, before the panel's opacity (`opaque_tokens`).
    opaque: Cell<Option<Tokens>>,
    /// The appearance and system probe result the last refresh resolved (None until the first): an unchanged show
    /// returns early, so a bad palette or hex warns once, not on every show.
    resolved_from: RefCell<Option<(notrino_core::Appearance, bool, bool)>>,
}

impl ThemeCtl {
    pub fn new(a: notrino_core::Appearance) -> Self {
        ThemeCtl {
            appearance: RefCell::new(a),
            system_dark: RefCell::new(Box::new(crate::platform::system_dark)),
            reduce_transparency: RefCell::new(Box::new(crate::platform::reduce_transparency)),
            opacity: Cell::new(1.0),
            applied: Cell::new(None),
            opaque: Cell::new(None),
            resolved_from: RefCell::new(None),
        }
    }

    /// Replaces the system-appearance probe (tests).
    pub fn set_system_dark(&self, f: impl Fn() -> bool + 'static) {
        *self.system_dark.borrow_mut() = Box::new(f);
    }

    /// The system asks for Reduce transparency now (the probe, asked again): the panel then stays opaque.
    pub fn reduce_transparency(&self) -> bool {
        (self.reduce_transparency.borrow())()
    }

    /// Replaces the Reduce-transparency probe (tests).
    pub fn set_reduce_transparency(&self, f: impl Fn() -> bool + 'static) {
        *self.reduce_transparency.borrow_mut() = Box::new(f);
    }

    /// The effective opacity the last refresh applied: the setting as a fraction, or 1.0 under Reduce transparency.
    pub fn opacity(&self) -> f64 {
        self.opacity.get()
    }

    /// The polarity of the tokens the last refresh applied (`Tokens::dark`: the card draws dark); false before the
    /// first refresh.
    pub fn dark(&self) -> bool {
        self.applied.get().is_some_and(|(_, _, k)| k.dark())
    }

    /// Resolves the appearance against the system mode; applies only when the tokens changed. True if it applied.
    /// Returns false at once when the appearance and the system mode are what the last refresh resolved.
    pub fn refresh(&self, ui: &PanelWindow) -> bool {
        let dark = (self.system_dark.borrow())();
        let reduce = (self.reduce_transparency.borrow())();
        let appearance = self.appearance.borrow();
        if self.resolved_from.borrow().as_ref().is_some_and(|(a, d, r)| *a == *appearance && *d == dark && *r == reduce) {
            return false;
        }
        *self.resolved_from.borrow_mut() = Some((appearance.clone(), dark, reduce));
        let (picked, mode) = super::resolve(&appearance, dark);
        let e = effective(&picked);
        let v = if reduce { 1.0 } else { opacity_of(appearance.opacity) };
        self.opacity.set(v);
        self.opaque.set(Some(e.tokens));
        let (roles, k) = (e.roles, e.tokens.see_through(v));
        let changed = self.applied.get().is_none_or(|(_, _, last)| last != k);
        if changed {
            apply(&ui.global::<crate::Theme>(), &k);
            ui.set_brand_dark(k.dark());
        }
        self.applied.set(Some((roles, mode, k)));
        changed
    }

    /// Stores a new appearance and applies it. True if it applied (`refresh`).
    pub fn set_appearance(&self, a: notrino_core::Appearance, ui: &PanelWindow) -> bool {
        *self.appearance.borrow_mut() = a;
        self.refresh(ui)
    }

    pub fn appearance(&self) -> notrino_core::Appearance {
        self.appearance.borrow().clone()
    }

    /// The effective tokens the panel wears, opaque (before its opacity): what the browse window wears too, as Settings
    /// does. Resolved now if nothing was applied yet.
    pub fn opaque_tokens(&self) -> Tokens {
        self.opaque.get().unwrap_or_else(|| {
            let (p, _) = super::resolve(&self.appearance.borrow(), (self.system_dark.borrow())());
            effective(&p).tokens
        })
    }

    /// The colors the panel's inline tags and links wear (`lines::Ink`): each tag hue's text color, as `Theme.tag-text`
    /// has it, and `blue`. From the opaque tokens: the panel's opacity moves neither.
    pub(crate) fn ink(&self) -> crate::lines::Ink {
        let k = self.opaque_tokens();
        crate::lines::Ink { tags: tag_colors(&k).text.map(Rgba::to_hex), link: k.blue.to_hex() }
    }

    /// The effective roles and mode the panel shows (resolved now if nothing was applied yet).
    pub fn current(&self) -> (Roles, Mode) {
        match self.applied.get() {
            Some((roles, mode, _)) => (roles, mode),
            None => {
                let (p, m) = super::resolve(&self.appearance.borrow(), (self.system_dark.borrow())());
                (effective(&p).roles, m)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::color::Rgba;
    use crate::theme::palette::by_id;
    use crate::theme::tags::{tag_colors, TagColors};
    use crate::theme::tokens::tokens;
    use slint::Model;

    /// The tag color arrays every theme global declares.
    const TAG_ARRAYS: [&str; 3] = ["tag-pill-bg", "tag-pill-fg", "tag-text"];

    /// The `[color]` properties a theme global's source declares, each required to be `in` so Rust can set it.
    fn declared_arrays(src: &str) -> std::collections::BTreeSet<&str> {
        src.lines()
            .filter_map(|l| l.split_once("property <[color]> "))
            .map(|(head, rest)| {
                let name = rest.split([':', ';']).next().unwrap().trim();
                assert_eq!(head.trim(), "in", "{name} must be `in property <[color]>`");
                name
            })
            .collect()
    }

    /// A global's three tag color arrays, as (text, pill fg, pill bg) rows.
    type TagRows = (Vec<slint::Color>, Vec<slint::Color>, Vec<slint::Color>);

    /// `TagColors` as the rows Slint holds.
    fn tag_rows(c: TagColors) -> TagRows {
        let rows = |a: [Rgba; 8]| a.map(Rgba::to_slint).to_vec();
        (rows(c.text), rows(c.pill_fg), rows(c.pill_bg))
    }

    /// The `Theme` global's three tag color arrays.
    fn theme_tag_rows(th: &crate::Theme<'_>) -> TagRows {
        (th.get_tag_text().iter().collect(), th.get_tag_pill_fg().iter().collect(), th.get_tag_pill_bg().iter().collect())
    }

    #[test]
    fn a_dark_background_in_the_light_slot_is_drawn_dark_and_readable() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = crate::app::key_tests::panel();
        let mut a = notrino_core::Appearance { mode: notrino_core::ThemeMode::Light, ..Default::default() };
        a.active_mut().light.bg = Some("#1a1b1b".into());
        let c = ThemeCtl::new(a);
        c.set_system_dark(|| false);
        assert!(c.refresh(&ui));
        let th = ui.global::<crate::Theme>();
        assert_eq!(th.get_hover(), Rgba::hex("#ffffff1a").unwrap().to_slint());
        let (r, _) = c.current();
        assert!(r.text.contrast(r.bg) >= 7.0);
        assert_eq!(th.get_fg(), r.text.to_slint());
    }

    #[test]
    fn text_auto_reaches_the_panel() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = crate::app::key_tests::panel();
        let mut a = notrino_core::Appearance { mode: notrino_core::ThemeMode::Dark, ..Default::default() };
        a.active_mut().dark.text = Some("auto".into());
        let c = ThemeCtl::new(a);
        c.set_system_dark(|| true);
        c.refresh(&ui);
        let want = crate::theme::readable::auto_text(Rgba::hex("#1a1b1b").unwrap());
        assert_eq!(ui.global::<crate::Theme>().get_fg(), want.to_slint());
    }

    /// Reads one `Theme` color token by its Slint name.
    fn read(th: &crate::Theme<'_>, name: &str) -> slint::Color {
        match name {
            "card" => th.get_card(),
            "fg" => th.get_fg(),
            "dim" => th.get_dim(),
            "placeholder" => th.get_placeholder(),
            "blue" => th.get_blue(),
            "error" => th.get_error(),
            "hover" => th.get_hover(),
            "pressed" => th.get_pressed(),
            "accent" => th.get_accent(),
            "selection" => th.get_selection(),
            "hairline" => th.get_hairline(),
            "tip-bg" => th.get_tip_bg(),
            "tip-border" => th.get_tip_border(),
            "card-border" => th.get_card_border(),
            "row-hover" => th.get_row_hover(),
            "row-selected" => th.get_row_selected(),
            "head-bg" => th.get_head_bg(),
            "head-fg" => th.get_head_fg(),
            "time-fg" => th.get_time_fg(),
            "tags-fg" => th.get_tags_fg(),
            "cap-fg" => th.get_cap_fg(),
            "glow" => th.get_glow(),
            "pill-bg" => th.get_pill_bg(),
            "pill-fg" => th.get_pill_fg(),
            "ink" => th.get_ink(),
            "spark" => th.get_spark(),
            "hit-bg" => th.get_hit_bg(),
            "search-fade-sel" => th.get_search_fade_sel(),
            "search-fade-hover" => th.get_search_fade_hover(),
            "chip-edit-bg" => th.get_chip_edit_bg(),
            "chip-edit-fg" => th.get_chip_edit_fg(),
            "chip-append-bg" => th.get_chip_append_bg(),
            "chip-append-fg" => th.get_chip_append_fg(),
            "conflict-bg" => th.get_conflict_bg(),
            _ => panic!("unknown Theme token {name}"),
        }
    }

    /// Every `ui/*.slint` file, as (file name, text), sorted by name: read from disk so a new file is linted too.
    fn ui_files() -> Vec<(String, String)> {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
        let mut files: Vec<(String, String)> = std::fs::read_dir(&dir)
            .expect("ui dir")
            .map(|e| e.expect("ui entry").path())
            .filter(|p| p.extension().is_some_and(|x| x == "slint"))
            .map(|p| (p.file_name().unwrap().to_string_lossy().into_owned(), std::fs::read_to_string(&p).expect("ui file")))
            .collect();
        files.sort();
        files
    }

    /// A hex color, `rgb(`/`rgba(`, a `Colors.` name, or a color word used as a value (after `:` or `?`, or as an
    /// argument or gradient stop after `(` or `,`). `transparent` and `Theme.` references never count.
    fn has_color_literal(code: &str) -> bool {
        let b = code.as_bytes();
        let hex = (0..b.len()).any(|i| b[i] == b'#' && b[i + 1..].iter().take_while(|c| c.is_ascii_hexdigit()).count() >= 3);
        if hex || code.contains("rgb(") || code.contains("rgba(") || code.contains("Colors.") {
            return true;
        }
        let ident = |c: u8| c.is_ascii_alphanumeric() || c == b'-' || c == b'_';
        let mut i = 0;
        while i < b.len() {
            if !ident(b[i]) {
                i += 1;
                continue;
            }
            let start = i;
            while i < b.len() && ident(b[i]) {
                i += 1;
            }
            let word = &code[start..i];
            if !["white", "black", "red", "green", "blue", "gray", "grey"].contains(&word) {
                continue;
            }
            // A value follows `:` (a binding or a ternary's else), `?` (a ternary's then), or `(` / `,` (an argument or a
            // gradient stop); `Theme.blue` follows `.`.
            if matches!(code[..start].trim_end().as_bytes().last(), Some(b':' | b'?' | b'(' | b',')) {
                return true;
            }
        }
        false
    }

    #[test]
    fn apply_sets_every_color_token_declared_in_theme_slint() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = crate::app::key_tests::panel();
        let k = tokens(&by_id("clay").unwrap().light, Mode::Light);
        // Every token must differ from its Graphite dark default, or a token `apply` skips would still pass.
        let defaults = tokens(&by_id("graphite").unwrap().dark, Mode::Dark).entries();
        for ((name, c), (_, d)) in k.entries().into_iter().zip(defaults) {
            assert_ne!(c.to_slint(), d.to_slint(), "{name}");
        }
        apply(&ui.global::<crate::Theme>(), &k);
        let th = ui.global::<crate::Theme>();
        for (name, want) in k.entries() {
            assert_eq!(read(&th, name), want.to_slint(), "{name}");
        }
        // theme.slint declares exactly these color tokens, each one `in` so Rust can set it
        let declared: std::collections::BTreeSet<&str> = include_str!("../../ui/theme.slint")
            .lines()
            .filter_map(|l| l.split_once("property <color> "))
            .map(|(head, rest)| {
                let name = rest.split(':').next().unwrap().trim();
                assert_eq!(head.trim(), "in", "theme.slint: {name} must be `in property <color>`");
                name
            })
            .collect();
        let set: std::collections::BTreeSet<&str> = k.entries().iter().map(|e| e.0).collect();
        assert_eq!(declared, set);
        // and these tag color arrays
        assert_eq!(declared_arrays(include_str!("../../ui/theme.slint")), TAG_ARRAYS.into());
    }

    #[test]
    fn apply_sets_the_tag_arrays() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = crate::app::key_tests::panel();
        let th = ui.global::<crate::Theme>();
        let mut first = vec![];
        for r in [by_id("graphite").unwrap().dark, by_id("graphite").unwrap().light] {
            let k = effective(&crate::theme::readable::Picked::of(r)).tokens;
            apply(&th, &k);
            let got = theme_tag_rows(&th);
            assert_eq!(got.0.len(), 8);
            assert_eq!(got, tag_rows(tag_colors(&k)));
            first.push(got.0[0]);
        }
        assert_ne!(first[0], first[1], "a second apply replaces the arrays");
    }

    #[test]
    fn preview_theme_declares_every_color_token() {
        let declared: std::collections::BTreeSet<&str> = include_str!("../../ui/preview-theme.slint")
            .lines()
            .filter_map(|l| l.split_once("property <color> "))
            .map(|(head, rest)| {
                assert_eq!(head.trim(), "in");
                rest.split([':', ';']).next().unwrap().trim()
            })
            .collect();
        let want: std::collections::BTreeSet<&str> = tokens(&by_id("graphite").unwrap().dark, Mode::Dark).entries().iter().map(|e| e.0).collect();
        assert_eq!(declared, want);
        assert_eq!(declared_arrays(include_str!("../../ui/preview-theme.slint")), TAG_ARRAYS.into());
    }

    #[test]
    fn apply_preview_sets_the_preview_global_only() {
        i_slint_backend_testing::init_no_event_loop();
        let w = crate::SettingsWindow::new().unwrap();
        let k = tokens(&by_id("clay").unwrap().light, Mode::Light);
        apply_preview(&w.global::<crate::PreviewTheme>(), &k);
        let p = w.global::<crate::PreviewTheme>();
        assert_eq!([p.get_fg(), p.get_card(), p.get_hit_bg(), p.get_conflict_bg()], [k.fg, k.card, k.hit_bg, k.conflict_bg].map(Rgba::to_slint));
        assert_eq!(p.get_tag_text().iter().collect::<Vec<_>>(), tag_rows(tag_colors(&k)).0);
        assert_ne!(w.global::<crate::Theme>().get_fg(), k.fg.to_slint(), "Theme untouched");
    }

    #[test]
    fn theme_slint_defaults_are_graphite_dark() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = crate::app::key_tests::panel();
        let th = ui.global::<crate::Theme>();
        let k = tokens(&by_id("graphite").unwrap().dark, Mode::Dark);
        for (name, want) in k.entries() {
            assert_eq!(read(&th, name), want.to_slint(), "{name} should default to {}", want.to_hex());
        }
        assert_eq!(theme_tag_rows(&th), tag_rows(tag_colors(&k)), "the tag arrays default to Graphite dark's");
    }

    #[test]
    fn refresh_applies_once_and_again_when_the_system_flips() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = crate::app::key_tests::panel();
        let dark = std::rc::Rc::new(std::cell::Cell::new(true));
        let c = ThemeCtl::new(Default::default());
        let d = dark.clone();
        c.set_system_dark(move || d.get());
        assert!(c.refresh(&ui));
        assert!(!c.refresh(&ui), "nothing changed");
        dark.set(false);
        assert!(c.refresh(&ui));
        assert_eq!(ui.global::<crate::Theme>().get_card(), Rgba::hex("#f2f3f5").unwrap().to_slint());
    }

    #[test]
    fn refresh_with_nothing_changed_does_not_resolve_again() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = crate::app::key_tests::panel();
        let c = ThemeCtl::new(notrino_core::Appearance { palette: "neon".into(), ..Default::default() });
        c.set_system_dark(|| true);
        assert!(c.refresh(&ui));
        // Forget the last tokens and set one by hand: a refresh that resolved again would see a change and apply.
        c.applied.set(None);
        let th = ui.global::<crate::Theme>();
        th.set_fg(slint::Color::from_rgb_u8(1, 2, 3));
        assert!(!c.refresh(&ui), "same appearance, same system mode");
        assert_eq!(th.get_fg(), slint::Color::from_rgb_u8(1, 2, 3), "not resolved (no stderr line) or applied again");
    }

    #[test]
    fn opacity_of_holds_a_hand_edited_percent_to_the_range() {
        assert_eq!(opacity_of(7), 0.5);
        assert_eq!(opacity_of(0), 0.5);
        assert_eq!(opacity_of(70), 0.7);
        assert_eq!(opacity_of(255), 1.0);
    }

    #[test]
    fn opacity_reaches_the_card_token() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = crate::app::key_tests::panel();
        let c = ThemeCtl::new(notrino_core::Appearance { opacity: 70, ..Default::default() });
        c.set_system_dark(|| true);
        c.set_reduce_transparency(|| false);
        assert!(c.refresh(&ui));
        let a = ui.global::<crate::Theme>().get_card().alpha() as f32 / 255.0;
        assert!((a - 0.7).abs() < 0.005, "{a}");
        assert_eq!(c.opacity(), 0.7);
    }

    #[test]
    fn reduce_transparency_forces_opaque() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = crate::app::key_tests::panel();
        let reduce = std::rc::Rc::new(std::cell::Cell::new(true));
        let c = ThemeCtl::new(notrino_core::Appearance { opacity: 70, ..Default::default() });
        c.set_system_dark(|| true);
        let r = reduce.clone();
        c.set_reduce_transparency(move || r.get());
        c.refresh(&ui);
        let card = || ui.global::<crate::Theme>().get_card().alpha() as f32 / 255.0;
        assert_eq!(c.opacity(), 1.0);
        assert!((card() - 1.0).abs() < 0.005, "{}", card());
        reduce.set(false);
        assert!(c.refresh(&ui), "the probe's answer changed");
        assert_eq!(c.opacity(), 0.7);
        assert!((card() - 0.7).abs() < 0.005, "{}", card());
    }

    #[test]
    fn set_appearance_applies_the_new_palette() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = crate::app::key_tests::panel();
        let c = ThemeCtl::new(Default::default());
        c.set_system_dark(|| true);
        c.set_appearance(notrino_core::Appearance { palette: "slate".into(), ..Default::default() }, &ui);
        assert_eq!(ui.global::<crate::Theme>().get_fg(), Rgba::hex("#dadfe1").unwrap().to_slint());
        assert_eq!(c.appearance().palette, "slate");
        assert_eq!(c.current(), (by_id("slate").unwrap().dark, Mode::Dark));
    }

    #[test]
    fn color_literal_lint_catches_literals_and_skips_theme_refs() {
        for bad in ["background: #000000cc;", "color: #fff;", "c: rgb(1, 2, 3);", "c: rgba(0,0,0,0.5);", "color: white;",
            "c: x ? black : Theme.fg;", "c: x ? Theme.fg : grey;", "c: Colors.red;",
            "background: @linear-gradient(90deg, Theme.card 0%, white 100%);", "background: @radial-gradient(circle, black 0%, Theme.card 100%);",
            "c: f(red);"] {
            assert!(has_color_literal(bad), "{bad}");
        }
        for ok in ["color: Theme.blue;", "background: transparent;", "fg: Theme.blue; clicked => {}", "in property <color> blue: x;",
            "text: \"# tags\";", "x: root.gray-level;", "c: x ? Theme.fg : Theme.dim;",
            "background: @linear-gradient(90deg, Theme.card 0%, Theme.search-fade-sel 100%);", "x: max(a, root.green-w);"] {
            assert!(!has_color_literal(ok), "{ok}");
        }
    }

    #[test]
    fn ui_has_no_color_literals_outside_theme() {
        let files = ui_files();
        assert!(files.iter().any(|f| f.0 == "app.slint") && files.len() >= 10, "found {} ui files", files.len());
        for (file, text) in files.iter().filter(|f| f.0 != "theme.slint") {
            for (i, line) in text.lines().enumerate() {
                if line.contains("theme-lint: allow") {
                    continue;
                }
                let code = line.split("//").next().unwrap();
                assert!(!has_color_literal(code), "{file}:{}: {line}", i + 1);
            }
        }
    }

    /// The icons in `ui/icons`: near-white monochrome SVG masks that must be drawn through `colorize` (Btn's `glyph`)
    /// in a theme color, or they vanish on a light card. SVG, so Slint draws them sharp at any scale (no `@2x` twin).
    const GLYPH_ICONS: [&str; 19] = [
        "search",
        "history",
        "trash",
        "camera",
        "picture",
        "undo",
        "browse",
        "browse-today",
        "browse-calendar",
        "browse-projects",
        "browse-tags",
        "browse-apps",
        "pin",
        "settings-general",
        "settings-capture",
        "settings-appearance",
        "settings-motion",
        "settings-advanced",
        "settings-about",
    ];

    /// The text of the innermost `{ … }` block around byte `pos`.
    fn enclosing_block(text: &str, pos: usize) -> &str {
        let b = text.as_bytes();
        let (mut open, mut depth) = (pos, 0);
        while open > 0 {
            open -= 1;
            match b[open] {
                b'}' => depth += 1,
                b'{' if depth == 0 => break,
                b'{' => depth -= 1,
                _ => {}
            }
        }
        let (mut close, mut depth) = (pos, 0);
        while close < b.len() {
            match b[close] {
                b'{' => depth += 1,
                b'}' if depth == 0 => break,
                b'}' => depth -= 1,
                _ => {}
            }
            close += 1;
        }
        &text[open..close]
    }

    #[test]
    fn glyph_icons_are_colorized() {
        // Every icon is listed, so a new one needs a decision, and each is an SVG.
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let icons: std::collections::BTreeSet<String> = std::fs::read_dir(root.join("ui/icons"))
            .expect("icons dir")
            .map(|e| e.expect("icon").file_name().to_string_lossy().into_owned())
            .collect();
        let known: std::collections::BTreeSet<String> = GLYPH_ICONS.iter().map(|s| format!("{s}.svg")).collect();
        assert_eq!(icons, known);
        let files = ui_files();
        let compose = &files.iter().find(|f| f.0 == "compose.slint").expect("compose.slint").1;
        assert!(
            compose.lines().any(|l| l.contains("Image { source: icon;") && l.contains("colorize: root.glyph ? root.glyph-color")),
            "Btn draws a glyph in its glyph-color"
        );
        // Every icon the UI names exists, and is drawn through colorize.
        let prefix = "@image-url(\"icons/";
        for (file, text) in &files {
            for (pos, _) in text.match_indices(prefix) {
                let name = text[pos + prefix.len()..].split('"').next().expect("icon path");
                assert!(known.contains(name), "{file}: {name} isn't in ui/icons");
                let block = enclosing_block(text, pos);
                assert!(block.contains("glyph: true") || block.contains("colorize:"), "{file}: {name} drawn without colorize");
            }
        }
        // Every icon is used: named by the UI, or compiled in by the settings ledger (whose images settings.slint
        // colorizes).
        let ledger = std::fs::read_to_string(root.join("src/settings/ledger.rs")).expect("ledger.rs");
        for icon in GLYPH_ICONS {
            let named = files.iter().any(|(_, t)| t.contains(&format!("{prefix}{icon}.svg\")")));
            assert!(named || ledger.contains(&format!("ui/icons/{icon}.svg")), "{icon}.svg is unused");
        }
    }
}
