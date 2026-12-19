//! Derives the panel's 34 theme tokens from the five roles.

use super::color::{Rgba, BLACK, WHITE};
use super::palette::{Mode, Roles};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tokens {
    pub card: Rgba,
    pub fg: Rgba,
    pub dim: Rgba,
    pub placeholder: Rgba,
    pub blue: Rgba,
    pub error: Rgba,
    pub hover: Rgba,
    pub pressed: Rgba,
    pub accent: Rgba,
    pub selection: Rgba,
    pub hairline: Rgba,
    pub tip_bg: Rgba,
    pub tip_border: Rgba,
    pub card_border: Rgba,
    pub row_hover: Rgba,
    pub row_selected: Rgba,
    pub head_bg: Rgba,
    pub head_fg: Rgba,
    pub time_fg: Rgba,
    pub tags_fg: Rgba,
    pub cap_fg: Rgba,
    pub glow: Rgba,
    pub pill_bg: Rgba,
    pub pill_fg: Rgba,
    pub ink: Rgba,
    /// The vertex point: the mark's amber, fixed per polarity (not from the roles).
    pub spark: Rgba,
    pub hit_bg: Rgba,
    pub search_fade_sel: Rgba,
    pub search_fade_hover: Rgba,
    pub chip_edit_bg: Rgba,
    pub chip_edit_fg: Rgba,
    pub chip_append_bg: Rgba,
    pub chip_append_fg: Rgba,
    pub conflict_bg: Rgba,
}

/// True when white text reads better on `b` than black text does.
pub fn is_dark(b: Rgba) -> bool {
    WHITE.contrast(b) > BLACK.contrast(b)
}

/// The colors that do not come from the roles: error red and edit-chip green.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fixed {
    pub error: Rgba,
    pub green: Rgba,
}

impl Fixed {
    pub fn for_bg(b: Rgba) -> Fixed {
        let error = if is_dark(b) { "#f87171" } else { "#c62828" };
        Fixed { error: Rgba::hex(error).expect("error"), green: Rgba::hex("#3cbe6e").expect("green") }
    }
}

/// The text tokens that are T mixed toward B: (name, dark mix, light mix). `derive` takes its amounts from here.
pub const TEXT_MIXES: [(&str, f64, f64); 6] = [
    ("dim", 0.25, 0.25),
    ("placeholder", 0.50, 0.45),
    ("head-fg", 0.40, 0.35),
    ("time-fg", 0.40, 0.35),
    ("tags-fg", 0.50, 0.45),
    ("cap-fg", 0.50, 0.45),
];

/// The `TEXT_MIXES` amounts for a dark or light background, in its order.
pub fn text_mixes(dark: bool) -> [f64; 6] {
    TEXT_MIXES.map(|(_, d, l)| if dark { d } else { l })
}

/// Derives the tokens from the roles; polarity comes from the background's lightness.
pub fn derive(r: &Roles, f: Fixed) -> Tokens {
    derive_mixed(r, f, text_mixes(is_dark(r.bg)))
}

/// `derive`, with the `TEXT_MIXES` tokens mixed by `mixes` (in its order) instead of the defaults.
pub fn derive_mixed(r: &Roles, f: Fixed, mixes: [f64; 6]) -> Tokens {
    let dark = is_dark(r.bg);
    let (b, t, a, h, g) = (r.bg, r.text, r.accent, r.highlight, r.tag);
    let w = if dark { WHITE } else { BLACK };
    let pick = |d: f64, l: f64| if dark { d } else { l };
    let green = f.green;
    let row_hover = w.with_alpha(0.06);
    let row_selected = a.with_alpha(pick(0.24, 0.18));
    let [dim, placeholder, head_fg, time_fg, tags_fg, cap_fg] = mixes.map(|m| t.mix(b, m));
    Tokens {
        card: b,
        fg: t,
        dim,
        placeholder,
        blue: if dark { a.mix(WHITE, 0.40) } else { a.mix(BLACK, 0.15) },
        error: f.error,
        hover: w.with_alpha(0.10),
        pressed: w.with_alpha(0.15),
        accent: a.with_alpha(0.35),
        selection: a.with_alpha(pick(0.50, 0.30)),
        hairline: w.with_alpha(0.15),
        tip_bg: if dark { b.mix(WHITE, 0.05) } else { b.mix(BLACK, 0.03) },
        tip_border: w.with_alpha(0.12),
        card_border: w.with_alpha(0.12),
        row_hover,
        row_selected,
        head_bg: b.mix(BLACK, pick(0.17, 0.04)),
        head_fg,
        time_fg,
        tags_fg,
        cap_fg,
        glow: a.mix(w, 0.30).with_alpha(0.55),
        pill_bg: g.with_alpha(pick(0.22, 0.16)),
        pill_fg: g.mix(w, pick(0.35, 0.45)),
        ink: if dark { a.mix(WHITE, 0.72) } else { a.mix(BLACK, 0.35) },
        spark: Rgba::hex(if dark { "#e9a23b" } else { "#c26a12" }).expect("spark"),
        hit_bg: h.with_alpha(pick(0.28, 0.55)),
        search_fade_sel: row_selected.over(b),
        search_fade_hover: row_hover.over(b),
        chip_edit_bg: green.with_alpha(pick(0.25, 0.20)),
        chip_edit_fg: green.mix(w, 0.40),
        chip_append_bg: g.with_alpha(pick(0.22, 0.16)),
        chip_append_fg: g.mix(w, pick(0.35, 0.45)),
        conflict_bg: h.with_alpha(pick(0.18, 0.25)),
    }
}

/// The mode is ignored (polarity follows the background); kept so callers and golden tests stand.
pub fn tokens(r: &Roles, _mode: Mode) -> Tokens {
    derive(r, Fixed::for_bg(r.bg))
}

impl Tokens {
    /// The panel at opacity `v` (0.5..=1.0): the card (opaque B) and the day header and the two search fades, which sit
    /// over the card, are `v`. Nothing else changes; at 1.0 this is `self`, fully opaque.
    pub fn see_through(self, v: f64) -> Tokens {
        if v >= 1.0 {
            return self;
        }
        Tokens {
            card: self.card.with_alpha(self.card.a * v),
            head_bg: self.head_bg.with_alpha(v),
            search_fade_sel: self.search_fade_sel.with_alpha(v),
            search_fade_hover: self.search_fade_hover.with_alpha(v),
            ..self
        }
    }

    /// B's polarity: `card` is B (at the panel's opacity).
    pub fn dark(&self) -> bool {
        is_dark(self.card.with_alpha(1.0))
    }

    pub fn entries(&self) -> [(&'static str, Rgba); 34] {
        [
            ("card", self.card),
            ("fg", self.fg),
            ("dim", self.dim),
            ("placeholder", self.placeholder),
            ("blue", self.blue),
            ("error", self.error),
            ("hover", self.hover),
            ("pressed", self.pressed),
            ("accent", self.accent),
            ("selection", self.selection),
            ("hairline", self.hairline),
            ("tip-bg", self.tip_bg),
            ("tip-border", self.tip_border),
            ("card-border", self.card_border),
            ("row-hover", self.row_hover),
            ("row-selected", self.row_selected),
            ("head-bg", self.head_bg),
            ("head-fg", self.head_fg),
            ("time-fg", self.time_fg),
            ("tags-fg", self.tags_fg),
            ("cap-fg", self.cap_fg),
            ("glow", self.glow),
            ("pill-bg", self.pill_bg),
            ("pill-fg", self.pill_fg),
            ("ink", self.ink),
            ("spark", self.spark),
            ("hit-bg", self.hit_bg),
            ("search-fade-sel", self.search_fade_sel),
            ("search-fade-hover", self.search_fade_hover),
            ("chip-edit-bg", self.chip_edit_bg),
            ("chip-edit-fg", self.chip_edit_fg),
            ("chip-append-bg", self.chip_append_bg),
            ("chip-append-fg", self.chip_append_fg),
            ("conflict-bg", self.conflict_bg),
        ]
    }
}

#[cfg(test)]
pub(crate) fn near(got: Rgba, want_hex: &str) -> bool {
    let w = Rgba::hex(want_hex).expect("hex");
    let e = 1.0 / 255.0 + 1e-9;
    (got.r - w.r).abs() <= e && (got.g - w.g).abs() <= e && (got.b - w.b).abs() <= e && (got.a - w.a).abs() <= e
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::palette::{builtins, by_id};

    #[test]
    fn graphite_dark_tokens_are_pinned() {
        let t = tokens(&by_id("graphite").unwrap().dark, Mode::Dark);
        for (got, want) in [(t.card, "#1a1b1b"), (t.head_bg, "#161616"), (t.tip_bg, "#252626"), (t.dim, "#b6b7b8"),
            (t.time_fg, "#979899"), (t.placeholder, "#828384"), (t.row_selected, "#adb9c53d"), (t.selection, "#adb9c580"),
            (t.hit_bg, "#fcbf4947"), (t.pill_bg, "#cdc7dc38"), (t.pill_fg, "#dedbe8"), (t.blue, "#ced5dc"), (t.ink, "#e8ebef"),
            (t.glow, "#c6ced68c"), (t.conflict_bg, "#fcbf492e"), (t.chip_edit_fg, "#8ad8a8"), (t.search_fade_sel, "#3d4144"),
            (t.search_fade_hover, "#282929")] { assert!(near(got, want), "{} vs {want}", got.to_hex()); }
    }
    #[test]
    fn graphite_light_tokens_are_pinned() {
        let t = tokens(&by_id("graphite").unwrap().light, Mode::Light);
        for (got, want) in [(t.card, "#f2f3f5"), (t.head_bg, "#e8e9eb"), (t.tip_bg, "#ebecee"), (t.dim, "#555658"),
            (t.time_fg, "#6a6b6c"), (t.placeholder, "#7f8082"), (t.row_selected, "#38444f2e"), (t.selection, "#38444f4c"),
            (t.hit_bg, "#fcbf498c"), (t.pill_bg, "#665f7529"), (t.pill_fg, "#383440"), (t.blue, "#303a43"), (t.ink, "#242c33"),
            (t.glow, "#2730378c"), (t.conflict_bg, "#fcbf4940"), (t.chip_edit_fg, "#247242"), (t.search_fade_sel, "#d1d4d7"),
            (t.search_fade_hover, "#e3e4e6")] { assert!(near(got, want), "{} vs {want}", got.to_hex()); }
    }
    #[test]
    fn see_through_at_one_is_identity() {
        for p in builtins() { for (r, m) in [(&p.dark, Mode::Dark), (&p.light, Mode::Light)] {
            let t = tokens(r, m);
            assert_eq!(t.see_through(1.0), t, "{}", p.id);
        }}
    }
    #[test]
    fn see_through_sets_only_the_card_shades() {
        for p in builtins() { for (r, m) in [(&p.dark, Mode::Dark), (&p.light, Mode::Light)] {
            let t = tokens(r, m);
            let s = t.see_through(0.6);
            assert!((s.card.a - 0.6).abs() < 1e-9, "{}", p.id);
            assert_eq!((s.head_bg.a, s.search_fade_sel.a, s.search_fade_hover.a), (0.6, 0.6, 0.6));
            for (a, b) in [(s.card, t.card), (s.head_bg, t.head_bg), (s.search_fade_sel, t.search_fade_sel), (s.search_fade_hover, t.search_fade_hover)] {
                assert_eq!((a.r, a.g, a.b), (b.r, b.g, b.b), "{}", p.id);
            }
            for ((name, a), (_, b)) in s.entries().into_iter().zip(t.entries()) {
                if !["card", "head-bg", "search-fade-sel", "search-fade-hover"].contains(&name) {
                    assert_eq!(a, b, "{name}");
                }
            }
        }}
    }
    #[test]
    fn search_fades_equal_composited_rows_for_every_palette() {
        for p in builtins() { for (r, m) in [(&p.dark, Mode::Dark), (&p.light, Mode::Light)] {
            let t = tokens(r, m); let b = r.bg;
            assert!(near(t.search_fade_sel, &t.row_selected.over(b).to_hex()));
            assert!(near(t.search_fade_hover, &t.row_hover.over(b).to_hex()));
            assert_eq!((t.search_fade_sel.a, t.search_fade_hover.a), (1.0, 1.0), "{} fades must be opaque", p.id);
        }}
    }
    #[test]
    fn entries_cover_all_34_tokens_once() {
        let e = tokens(&builtins()[0].dark, Mode::Dark).entries();
        let mut n: Vec<_> = e.iter().map(|x| x.0).collect(); n.sort(); n.dedup(); assert_eq!(n.len(), 34);
    }
    #[test]
    fn spark_is_the_marks_amber_in_every_palette() {
        for p in builtins() {
            let (d, l) = (tokens(&p.dark, Mode::Dark), tokens(&p.light, Mode::Light));
            assert!(near(d.spark, "#e9a23b"), "{} dark: {}", p.id, d.spark.to_hex());
            assert!(near(l.spark, "#c26a12"), "{} light: {}", p.id, l.spark.to_hex());
            for t in [d, l] {
                assert_eq!(t.see_through(0.5).spark, t.spark, "{}: see_through leaves spark", p.id);
            }
        }
        let names = tokens(&builtins()[0].dark, Mode::Dark).entries().map(|e| e.0);
        let ink = names.iter().position(|&n| n == "ink").expect("ink");
        assert_eq!(names.get(ink + 1), Some(&"spark"), "spark sits beside ink");
    }
    #[test]
    fn polarity_follows_the_background_not_the_slot() {
        for p in builtins() {
            assert_eq!(tokens(&p.dark, Mode::Light), tokens(&p.dark, Mode::Dark), "{}", p.id);
            assert_eq!(tokens(&p.light, Mode::Dark), tokens(&p.light, Mode::Light), "{}", p.id);
        }
        let mut r = by_id("graphite").unwrap().light;
        r.bg = Rgba::hex("#1a1b1b").unwrap();
        let t = tokens(&r, Mode::Light);
        for (got, want) in [(t.hover, "#ffffff1a"), (t.head_bg, "#161616"), (t.error, "#f87171")] {
            assert!(near(got, want), "{} vs {want}", got.to_hex());
        }
        assert!(t.dark());
    }
    #[test]
    fn the_crossover_is_where_white_and_black_text_tie() {
        let gray = |v: u8| Rgba::hex(&format!("#{v:02x}{v:02x}{v:02x}")).unwrap();
        assert!(is_dark(gray(117)) && !is_dark(gray(118)) && is_dark(BLACK) && !is_dark(WHITE));
    }
    #[test]
    fn derive_takes_the_fixed_colors_given() {
        let f = Fixed { error: Rgba::hex("#ff0000").unwrap(), green: Rgba::hex("#00ff00").unwrap() };
        let t = derive(&by_id("graphite").unwrap().dark, f);
        for (got, want) in [(t.error, "#ff0000"), (t.chip_edit_bg, "#00ff0040"), (t.chip_edit_fg, "#66ff66")] {
            assert!(near(got, want), "{} vs {want}", got.to_hex());
        }
    }
}
