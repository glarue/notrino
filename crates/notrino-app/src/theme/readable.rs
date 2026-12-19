//! Readable colors: the bounded searches that keep picked colors legible.
//! Every loop runs at most a fixed number of times, and nothing here panics on any `Rgba`.

use std::ops::RangeInclusive;

use super::color::{Rgba, BLACK, WHITE};
use super::gates::{check_tokens, Gate};
use super::palette::{Role, Roles};
use super::tokens::{derive_mixed, is_dark, text_mixes, Fixed, Tokens, TEXT_MIXES};

/// One search step, in OKLCH lightness.
pub const STEP: f64 = 0.01;
/// The most steps a search takes in one direction.
pub const MAX_STEPS: usize = 100;
/// The contrast auto text reaches with the background, where it can.
pub const AUTO_TEXT_MIN: f64 = 7.0;
/// Auto text's starting OKLCH lightness on a dark background.
const AUTO_TEXT_START_DARK: f64 = 0.94;
/// Auto text's starting OKLCH lightness on a light background.
const AUTO_TEXT_START_LIGHT: f64 = 0.25;
/// The most chroma auto text takes from the background.
const AUTO_TEXT_MAX_CHROMA: f64 = 0.010;

/// `(l, c, h)` as displayed: gamut-mapped with the hue kept, then snapped to 8 bits.
fn shown(l: f64, c: f64, h: f64, a: f64) -> Rgba {
    Rgba::oklch_in_gamut(l, c, h, a).snapped()
}

/// The first displayed color that passes `ok` on the lightness ladder `l0 + k·STEP` toward `end` (0 or 1), for the
/// step counts `ks`, keeping the chroma (as far as sRGB allows) and hue of `(l0, c, h)` and alpha `a`. Lightness is
/// clamped to `end`, and the ladder stops there.
fn climb(
    (l0, c, h): (f64, f64, f64),
    a: f64,
    end: f64,
    ks: RangeInclusive<usize>,
    ok: impl Fn(Rgba) -> bool,
) -> Option<Rgba> {
    let dir = if end > 0.5 { 1.0 } else { -1.0 };
    for k in ks {
        let l = (l0 + dir * k as f64 * STEP).clamp(0.0, 1.0);
        let x = shown(l, c, h, a);
        if ok(x) {
            return Some(x);
        }
        if l == end {
            break;
        }
    }
    None
}

/// Opaque text for background `b`, tinted with b's hue at chroma at most 0.010: the first lightness from 0.94 (on a
/// dark `b`) or 0.25 (on a light one), stepping toward white or black, that reaches `AUTO_TEXT_MIN` against `b`.
/// `WHITE` or `BLACK` where none does.
pub fn auto_text(b: Rgba) -> Rgba {
    let (_, cb, h) = b.to_oklch();
    let (start, end, pole) =
        if is_dark(b) { (AUTO_TEXT_START_DARK, 1.0, WHITE) } else { (AUTO_TEXT_START_LIGHT, 0.0, BLACK) };
    let c = cb.min(AUTO_TEXT_MAX_CHROMA);
    climb((start, c, h), 1.0, end, 0..=MAX_STEPS, |t| t.contrast(b) >= AUTO_TEXT_MIN).unwrap_or(pole)
}

/// The smallest lightness change that makes `c` pass `ok`, keeping c's chroma (as far as sRGB allows), hue and
/// alpha: `c` itself, else for k = 1..=MAX_STEPS, k steps away from b's lightness and then k steps toward it,
/// skipping lightness outside 0..=1. `None` if nothing passes. Calls `ok` at most `2 * MAX_STEPS + 1` times.
pub fn walk(c: Rgba, b: Rgba, ok: impl Fn(Rgba) -> bool) -> Option<Rgba> {
    if ok(c) {
        return Some(c);
    }
    let ((l0, c0, h0), lb) = (c.to_oklch(), b.to_oklch().0);
    let away = if l0 >= lb { 1.0 } else { -1.0 };
    (1..=MAX_STEPS)
        .flat_map(|k| [l0 + away * k as f64 * STEP, l0 - away * k as f64 * STEP])
        .filter(|l| (0.0..=1.0).contains(l))
        .map(|l| shown(l, c0, h0, c.a))
        .find(|x| ok(*x))
}

/// `c` stepped in lightness toward `pole` (to 1 for a light pole, 0 for a dark one) until it passes `ok`, keeping
/// c's chroma (as far as sRGB allows), hue and alpha: `c` itself, else the first passing step, else `pole` with c's
/// alpha. Calls `ok` at most `MAX_STEPS + 1` times.
pub fn toward(c: Rgba, pole: Rgba, ok: impl Fn(Rgba) -> bool) -> Rgba {
    if ok(c) {
        return c;
    }
    let end = if is_dark(pole) { 0.0 } else { 1.0 };
    climb(c.to_oklch(), c.a, end, 1..=MAX_STEPS, ok).unwrap_or(pole.with_alpha(c.a))
}

/// The most alpha the match tint (`hit-bg`) and the tag pill (`pill-bg`) are raised to.
pub const TINT_MAX_ALPHA: f64 = 0.60;
/// One step when raising a tint's alpha.
const ALPHA_STEP: f64 = 0.01;
/// The contrast text needs on what it sits on, as in `gates::check_tokens`.
pub(super) const TEXT_MIN: f64 = 4.5;
/// How far (OKLab) a match must stand off B and off a selected row, as in `gates::check_tokens`.
const MATCH_VIS_MIN: f64 = 0.09;
const MATCH_ON_ROW_MIN: f64 = 0.07;

/// The walked roles in walk order (after `error` and `green`), each with the gates it answers for: those whose
/// last-read color, in walk order, is that role. A later walk then never breaks an earlier one's gates.
const WALKS: [(Role, &[&str]); 3] = [
    (Role::Accent, &["link", "accent", "sel_text", "row_vis"]),
    (Role::Highlight, &["match", "match_vis", "sel_match", "match_on_row"]),
    (Role::Tag, &["tag", "sel_tag"]),
];

/// What the user picked. With `auto_text` set, `roles.text` is ignored.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Picked {
    pub roles: Roles,
    pub auto_text: bool,
}

impl Picked {
    /// `roles` as picked, Text included.
    pub fn of(roles: Roles) -> Picked {
        Picked { roles, auto_text: false }
    }
}

/// What is displayed for a `Picked`: the roles, the tokens, and the roles whose displayed color differs from the pick.
#[derive(Clone, Debug, PartialEq)]
pub struct Effective {
    pub roles: Roles,
    pub tokens: Tokens,
    pub adjusted: Vec<Role>,
}

impl Effective {
    /// The gates that still fail on the displayed colors.
    pub fn failures(&self) -> Vec<Gate> {
        check_tokens(&self.tokens, &self.roles).into_iter().filter(|g| !g.passes()).collect()
    }

    /// True when every gate passes on the displayed colors.
    pub fn passes(&self) -> bool {
        check_tokens(&self.tokens, &self.roles).iter().all(Gate::passes)
    }
}

/// The colors displayed for `p`. Text is the pick where it reads (4.5:1) on B, else `auto_text`. Then `error`, `green`,
/// Accent, Highlight and Tag each `walk` until their gates pass on `finish`. A kept Text pick that still leaves a gate
/// failing is replaced by Auto, and the walks run once more. Total on any `Rgba`, and bounded.
pub fn effective(p: &Picked) -> Effective {
    let clean = |c: Rgba| c.sanitized().with_alpha(1.0);
    let r = p.roles;
    let (bg, text, accent, highlight, tag) = (clean(r.bg), clean(r.text), clean(r.accent), clean(r.highlight), clean(r.tag));
    let picks = Roles { bg, text, accent, highlight, tag };
    let auto = auto_text(picks.bg);
    let kept = !p.auto_text && picks.text.contrast(picks.bg) >= TEXT_MIN;
    let first = pass(&picks, if kept { picks.text } else { auto });
    let tokens = first.finish();
    // A kept pick equal to Auto would retry to the same result, so it stays kept (and not adjusted).
    let retry = kept && picks.text != auto && !check_tokens(&tokens, &first.roles).iter().all(Gate::passes);
    let (shown, tokens, text_adjusted) = if retry {
        let second = pass(&picks, auto);
        let tokens = second.finish();
        (second, tokens, true)
    } else {
        (first, tokens, !kept && !p.auto_text)
    };
    let adjusted = text_adjusted.then_some(Role::Text).into_iter().chain(shown.adjusted).collect();
    Effective { roles: shown.roles, tokens, adjusted }
}

/// One run of the walks: the roles shown, the fixed colors, the text mixes, and the walked roles that moved.
struct Pass {
    roles: Roles,
    fixed: Fixed,
    mixes: [f64; 6],
    adjusted: Vec<Role>,
}

impl Pass {
    fn finish(&self) -> Tokens {
        finish(&self.roles, self.fixed, self.mixes)
    }
}

/// The walks on `picks` with Text set to `text`, in order: `error`, `green`, Accent, Highlight, Tag. Each walk's
/// predicate is its gates on `finish` of everything chosen so far. Calls `finish` at most `5 * (2 * MAX_STEPS + 1)`
/// times.
fn pass(picks: &Roles, text: Rgba) -> Pass {
    let b = picks.bg;
    let mut roles = Roles { text, ..*picks };
    let mixes = floored_mixes(text, b);
    let mut fixed = Fixed::for_bg(b);
    let error = |c| gates_pass(&finish(&roles, Fixed { error: c, ..fixed }, mixes), &roles, &["error"]);
    if let Some(c) = walk(fixed.error, b, error) {
        fixed.error = c;
    }
    let green = |c| gates_pass(&finish(&roles, Fixed { green: c, ..fixed }, mixes), &roles, &["edit"]);
    if let Some(c) = walk(fixed.green, b, green) {
        fixed.green = c;
    }
    let mut adjusted = vec![];
    for (role, gates) in WALKS {
        let pick = roles.get(role);
        let ok = |c| {
            let mut r = roles;
            r.set(role, c);
            gates_pass(&finish(&r, fixed, mixes), &r, gates)
        };
        match walk(pick, b, ok) {
            Some(c) if c != pick => {
                roles.set(role, c);
                adjusted.push(role);
            }
            _ => {}
        }
    }
    Pass { roles, fixed, mixes, adjusted }
}

/// True when every gate named in `names` passes on tokens `t` for roles `r`.
fn gates_pass(t: &Tokens, r: &Roles, names: &[&str]) -> bool {
    check_tokens(t, r).iter().all(|g| g.passes() || !names.contains(&g.name))
}

/// The contrast with B a `TEXT_MIXES` token keeps.
fn text_floor(name: &str) -> f64 {
    match name {
        "placeholder" | "tags-fg" | "cap-fg" => 3.0,
        _ => 4.5, // dim, time-fg, head-fg
    }
}

/// Correction (a): each `TEXT_MIXES` amount for T on B, lowered by `STEP` (toward T) until the token keeps its floor
/// against B, down to 0, where the token is T (which reads at 4.5:1). Reads only T and B, so a pass computes it once.
fn floored_mixes(t: Rgba, b: Rgba) -> [f64; 6] {
    let mut mixes = text_mixes(is_dark(b));
    for (m, (name, ..)) in mixes.iter_mut().zip(TEXT_MIXES) {
        let (m0, floor) = (*m, text_floor(name));
        *m = (0..=MAX_STEPS)
            .map(|k| m0 - k as f64 * STEP)
            .take_while(|&x| x > STEP / 2.0)
            .find(|&x| t.mix(b, x).contrast(b) >= floor)
            .unwrap_or(0.0);
    }
    mixes
}

/// The alphas above `a`, `ALPHA_STEP` apart, up to `TINT_MAX_ALPHA`: at most `MAX_STEPS` of them.
fn raised(a: f64) -> impl Iterator<Item = f64> {
    (1..=MAX_STEPS)
        .map(move |k| a + k as f64 * ALPHA_STEP)
        .take_while(|&x| x <= TINT_MAX_ALPHA + 1e-9)
        .map(|x| x.min(TINT_MAX_ALPHA))
}

/// Correction (e), for a pill of background `bg0` and text `fg0` on B `b` and on the selected row `row` (composited
/// on B): `fg0` toward `pole` until it reads (4.5:1) on the pill over both; where the pole fails, `bg0`'s alpha raised
/// to the first that the pole reads on, and `fg0` walked again from its start against it. Where no alpha up to
/// `TINT_MAX_ALPHA` works, `bg0` and the first walk's result. Returns `(bg, fg)`.
pub(super) fn pill_pair(bg0: Rgba, fg0: Rgba, b: Rgba, row: Rgba, pole: Rgba) -> (Rgba, Rgba) {
    let reads = |c: Rgba, under: Rgba| c.contrast(under) >= TEXT_MIN;
    let pill = |c: Rgba, bg: Rgba| reads(c, bg.over(b)) && reads(c, bg.over(row));
    let fg = toward(fg0, pole, |c| pill(c, bg0));
    if !pill(fg, bg0) {
        if let Some(a) = raised(bg0.a).find(|&a| pill(pole, bg0.with_alpha(a))) {
            return (bg0.with_alpha(a), toward(fg0, pole, |c| pill(c, bg0.with_alpha(a))));
        }
    }
    (bg0, fg)
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    /// How many times `finish` ran on this thread, for the bound test.
    static FINISHES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The tokens displayed for `r` and `f`: `derive`'s, with the text mixed by `mixes` (correction a), then corrections
/// b–f in order, each only where its gate fails, so a passing palette is untouched. The pole is white on a dark B and
/// black on a light one; the anti-pole is the other.
fn finish(r: &Roles, f: Fixed, mixes: [f64; 6]) -> Tokens {
    #[cfg(any(test, feature = "test-support"))]
    FINISHES.with(|n| n.set(n.get() + 1));
    let mut t = derive_mixed(r, f, mixes);
    let (b, fg) = (r.bg, t.fg);
    let (pole, anti) = if is_dark(b) { (WHITE, BLACK) } else { (BLACK, WHITE) };
    let reads = |c: Rgba, under: Rgba| c.contrast(under) >= TEXT_MIN;
    let row = t.row_selected.over(b);

    // b. link: `blue` toward the pole.
    t.blue = toward(t.blue, pole, |c| reads(c, b));
    // c. sel_text: `selection` toward the anti-pole, alpha kept.
    t.selection = toward(t.selection, anti, |c| reads(fg, c.over(b)));
    // d. match_vis and match_on_row: `hit-bg`'s alpha raised; unchanged if no alpha up to the cap works.
    let visible = |h: Rgba| h.over(b).delta_e(b) >= MATCH_VIS_MIN && h.over(row).delta_e(row) >= MATCH_ON_ROW_MIN;
    if !visible(t.hit_bg) {
        if let Some(a) = raised(t.hit_bg.a).find(|&a| visible(t.hit_bg.with_alpha(a))) {
            t.hit_bg.a = a;
        }
    }
    // e. tag and sel_tag: the pill corrected by `pill_pair`.
    (t.pill_bg, t.pill_fg) = pill_pair(t.pill_bg, t.pill_fg, b, row, pole);
    (t.chip_append_bg, t.chip_append_fg) = (t.pill_bg, t.pill_fg);
    // f. edit: `chip-edit-fg` toward the pole.
    let chip = t.chip_edit_bg.over(b);
    t.chip_edit_fg = toward(t.chip_edit_fg, pole, |c| reads(c, chip));
    t
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::palette::{builtins, by_id, Mode};
    use crate::theme::tokens::tokens;

    fn gray(v: u8) -> Rgba { Rgba::hex(&format!("#{v:02x}{v:02x}{v:02x}")).unwrap() }
    #[test] fn auto_text_is_tinted_and_reaches_seven_to_one() {
        for h in ["#1a1b1b", "#f2f3f5", "#221d18", "#203040", "#000000", "#ffffff"] {
            let b = Rgba::hex(h).unwrap(); let t = auto_text(b);
            assert!(t.contrast(b) >= AUTO_TEXT_MIN, "{h}: {}", t.to_hex());
            assert_eq!(t.luminance() > b.luminance(), is_dark(b), "{h}");
            assert!(t.to_oklch().1 <= 0.011, "{h}");
        }
        assert_eq!(auto_text(Rgba::hex("#1a1b1b").unwrap()).to_hex(), "#eaebeb");
    }
    #[test] fn auto_text_takes_the_pole_where_seven_to_one_is_impossible() {
        assert_eq!((auto_text(gray(117)), auto_text(gray(118))), (WHITE, BLACK));
        for v in 0..=255 { assert!(auto_text(gray(v)).contrast(gray(v)) >= 4.5, "{v}"); }
    }
    #[test] fn walk_takes_the_smallest_passing_step() {
        let c = Rgba::oklch_in_gamut(0.50, 0.10, 250.0, 1.0).snapped();
        let l0 = c.to_oklch().0;
        let l = |x: Rgba| x.to_oklch().0;
        let up = walk(c, BLACK, |x| l(x) >= l0 + 0.055).unwrap();
        assert!((l(up) - (l0 + 0.06)).abs() < 0.006, "{}", l(up));
        let down = walk(c, BLACK, |x| l(x) <= l0 - 0.055).unwrap();
        assert!((l(down) - (l0 - 0.06)).abs() < 0.006, "{}", l(down));
        let tie = walk(c, BLACK, |x| (l(x) - l0).abs() >= 0.055).unwrap();
        assert!(l(tie) > l0, "away from B on a tie");
        for x in [up, down, tie] { assert!((x.to_oklch().2 - 250.0).abs() < 2.0); }
        assert_eq!(walk(c, BLACK, |x| x == c), Some(c));
        let n = std::cell::Cell::new(0);
        assert_eq!(walk(c, BLACK, |_| { n.set(n.get() + 1); false }), None);
        assert!(n.get() <= 2 * MAX_STEPS + 1);
    }
    #[test] fn toward_ends_at_the_pole() {
        let c = Rgba::hex("#808080").unwrap().with_alpha(0.4);
        let n = std::cell::Cell::new(0);
        assert_eq!(toward(c, WHITE, |_| { n.set(n.get() + 1); false }), WHITE.with_alpha(0.4));
        assert!(n.get() <= MAX_STEPS + 1);
    }
    #[test] fn the_searches_are_total_and_bounded_on_odd_input() {
        let (nan, inf) = (f64::NAN, f64::INFINITY);
        let odd = [nan, inf, -inf, -1.0, 2.0, 0.5];
        let in_range = |x: Rgba| [x.r, x.g, x.b].iter().all(|v| (0.0..=1.0).contains(v));
        for &v in &odd {
            for c in [Rgba { r: v, g: 0.5, b: 0.5, a: 1.0 }, Rgba { r: v, g: v, b: v, a: v }] {
                assert!(in_range(auto_text(c)), "{c:?}");
                let n = std::cell::Cell::new(0);
                for b in [c, BLACK, WHITE] {
                    n.set(0);
                    assert_eq!(walk(c, b, |_| { n.set(n.get() + 1); false }), None, "{c:?}");
                    assert!(n.get() <= 2 * MAX_STEPS + 1);
                    n.set(0);
                    toward(c, b, |_| { n.set(n.get() + 1); false });
                    assert!(n.get() <= MAX_STEPS + 1);
                }
            }
            for &w in &odd { assert!(in_range(Rgba::oklch_in_gamut(v, w, v, 1.0)), "{v} {w}"); }
        }
    }

    fn pal(id: &str) -> &'static crate::theme::palette::Palette { by_id(id).unwrap() }
    fn with(mut r: Roles, role: Role, hex: &str) -> Roles { r.set(role, Rgba::hex(hex).unwrap()); r }
    fn hue(c: Rgba) -> f64 { c.to_oklch().2 }

    #[test] fn builtins_are_untouched_even_with_auto_text() {
        for p in builtins() { for (r, m) in [(p.dark, Mode::Dark), (p.light, Mode::Light)] {
            let e = effective(&Picked::of(r));
            assert_eq!((e.roles, e.tokens, e.adjusted.clone()), (r, tokens(&r, m), vec![]), "{} {m:?}", p.id);
            let a = effective(&Picked { roles: r, auto_text: true });
            assert!(a.adjusted.is_empty() && a.passes(), "{} {m:?} auto: {:?}", p.id, a.adjusted);
        }}
    }
    #[test] fn every_gate_passes_on_the_background_grid() {
        let mut bgs: Vec<Rgba> = (0..=255).map(gray).collect();
        for h in (0..360).step_by(30) { for l in [10.0, 30.0, 50.0, 70.0, 90.0] { bgs.push(Rgba::from_hsl(h as f64, 80.0, l)); } }
        for slot in [pal("graphite").dark, pal("graphite").light] { for b in &bgs {
            let r = Roles { bg: *b, ..slot };
            for p in [Picked { roles: r, auto_text: true }, Picked::of(Roles { text: *b, ..r }), Picked::of(r)] {
                let e = effective(&p);
                assert!(e.passes(), "bg {} auto {}: {:?}", b.to_hex(), p.auto_text, e.failures());
            }
        }}
    }
    #[test] fn walked_roles_keep_their_hue() {
        let g = pal("graphite").dark;
        for (r, role) in [(with(g, Role::Accent, "#2a3a8c"), Role::Accent), (with(g, Role::Highlight, "#3a2a10"), Role::Highlight),
                          (with(with(g, Role::Bg, "#606060"), Role::Tag, "#d793b3"), Role::Tag)] {
            let e = effective(&Picked::of(r));
            assert!(e.passes() && e.adjusted.contains(&role), "{role:?}: {:?}", e.adjusted);
            assert!((hue(e.roles.get(role)) - hue(r.get(role))).abs() <= 2.0, "{role:?}");
        }
    }
    #[test] fn derived_colors_carry_a_loud_accent_without_a_walk() {
        let r = with(pal("graphite").dark, Role::Accent, "#39ff14"); // raw: sel_text and sel_tag fail
        let e = effective(&Picked::of(r));
        assert!(e.passes() && e.adjusted.is_empty() && e.roles.accent == r.accent);
    }
    #[test] fn a_failing_text_pick_shows_auto() {
        let r = with(pal("graphite").dark, Role::Text, "#1a1b1b");
        let e = effective(&Picked::of(r));
        assert_eq!((e.roles.text, e.adjusted.clone()), (auto_text(r.bg), vec![Role::Text]));
    }
    #[test] fn a_text_pick_unreadable_on_a_match_falls_back_to_auto() {
        // #598687 passes 4.5 on #050527, but no visible match on a near-black background keeps it readable.
        let r = Roles { bg: Rgba::hex("#050527").unwrap(), text: Rgba::hex("#598687").unwrap(), accent: Rgba::hex("#6b3930").unwrap(),
                        highlight: Rgba::hex("#ac7a03").unwrap(), tag: Rgba::hex("#5c64d7").unwrap() };
        let e = effective(&Picked::of(r));
        assert!(e.passes() && e.adjusted.contains(&Role::Text), "{:?}", e.failures());
    }
    #[test] fn effective_is_total_and_bounded() {
        let odd = [Rgba { r: f64::NAN, g: 0.5, b: 0.5, a: 1.0 }, Rgba { r: f64::INFINITY, g: f64::NEG_INFINITY, b: 2.0, a: f64::NAN },
                   Rgba { r: -1.0, g: 0.3, b: 0.9, a: 0.0 }, gray(117), gray(118), BLACK, WHITE];
        for &x in &odd { for &y in &odd { for auto_text in [false, true] {
            let p = Picked { roles: Roles { bg: x, text: y, accent: y, highlight: x, tag: y }, auto_text };
            FINISHES.with(|n| n.set(0));
            let e = effective(&p);
            assert!(FINISHES.with(|n| n.get()) <= 2 * (5 * (2 * MAX_STEPS + 1) + 2));
            for (name, c) in e.tokens.entries() {
                assert!([c.r, c.g, c.b, c.a].iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)), "{name}");
            }
            assert!(e.passes(), "{:?}: {:?}", p, e.failures());
        }}}
    }
    #[test] fn mixed_text_keeps_its_floor_against_the_background() {
        let floors = [("dim", 4.5), ("time-fg", 4.5), ("head-fg", 4.5), ("placeholder", 3.0), ("tags-fg", 3.0), ("cap-fg", 3.0)];
        for slot in [pal("graphite").dark, pal("graphite").light] { for v in (0..=255).step_by(5) {
            let b = gray(v);
            for p in [Picked { roles: Roles { bg: b, ..slot }, auto_text: true }, Picked::of(Roles { bg: b, ..slot })] {
                let e = effective(&p);
                for (name, c) in e.tokens.entries() {
                    if let Some(&(_, min)) = floors.iter().find(|f| f.0 == name) {
                        assert!(c.contrast(b) >= min, "{name} on {}: {:.2}", b.to_hex(), c.contrast(b));
                    }
                }
            }
        }}
    }

    #[test] fn derived_colors_correct_themselves_before_a_role_walks() {
        let hex = |h: &str| Rgba::hex(h).unwrap();
        // link: #c27070 reads as an accent on Graphite light (3:1), but its derived link color misses 4.5.
        let r = with(pal("graphite").light, Role::Accent, "#c27070");
        let e = effective(&Picked::of(r));
        assert!(e.passes() && e.adjusted.is_empty() && e.tokens.blue != tokens(&r, Mode::Light).blue, "{:?}", e.adjusted);
        // tag: white can't read on the derived pill over this light selected row, but it can on a stronger pill.
        let r = Roles { bg: hex("#47759e"), text: hex("#47759e"), accent: hex("#cdeeb9"), highlight: hex("#040caa"), tag: hex("#403581") };
        let e = effective(&Picked { roles: r, auto_text: true });
        let a = e.tokens.pill_bg.a;
        assert!(e.passes() && e.adjusted.is_empty() && a > 0.22 && a <= TINT_MAX_ALPHA, "{:?} {a}", e.adjusted);
        assert_eq!((e.tokens.chip_append_bg, e.tokens.chip_append_fg), (e.tokens.pill_bg, e.tokens.pill_fg));
    }
    #[test] fn each_gate_belongs_to_one_walk_or_to_the_text() {
        let r = pal("graphite").dark;
        let mut all: Vec<_> = check_tokens(&tokens(&r, Mode::Dark), &r).into_iter().map(|g| g.name).collect();
        let mut owned: Vec<_> = WALKS.iter().flat_map(|w| w.1.iter().copied()).chain(["error", "edit", "text", "time", "dim"]).collect();
        all.sort(); owned.sort();
        assert_eq!(owned, all);
    }
}
