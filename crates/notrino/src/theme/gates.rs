//! Readability gates for a set of roles in one mode.

use super::palette::{Mode, Roles};
use super::tokens::{tokens, Tokens};

#[derive(Clone, Debug, PartialEq)]
pub struct Gate {
    pub name: &'static str,
    pub value: f64,
    pub min: f64,
}

impl Gate {
    pub fn passes(&self) -> bool {
        self.value >= self.min
    }
}

pub fn check(r: &Roles, mode: Mode) -> Vec<Gate> {
    check_tokens(&tokens(r, mode), r)
}

/// The gates on given tokens; B is `r.bg` and the accent gate reads `r.accent`.
pub fn check_tokens(t: &Tokens, r: &Roles) -> Vec<Gate> {
    let b = r.bg;
    let row = t.row_selected.over(b);
    let hit = t.hit_bg.over(b);
    let hit_row = t.hit_bg.over(row);
    let g = |name, value, min| Gate { name, value, min };
    vec![
        g("text", t.fg.contrast(b), 4.5),
        g("time", t.time_fg.contrast(b), 4.5),
        g("dim", t.dim.contrast(b), 4.5),
        g("match", t.fg.contrast(hit), 4.5),
        g("sel_text", t.fg.contrast(t.selection.over(b)), 4.5),
        g("tag", t.pill_fg.contrast(t.pill_bg.over(b)), 4.5),
        g("sel_match", t.fg.contrast(hit_row), 4.5),
        g("sel_tag", t.pill_fg.contrast(t.pill_bg.over(row)), 4.5),
        g("link", t.blue.contrast(b), 4.5),
        g("edit", t.chip_edit_fg.contrast(t.chip_edit_bg.over(b)), 4.5),
        g("error", t.error.contrast(b), 4.5),
        g("accent", r.accent.contrast(b), 3.0),
        g("match_vis", hit.delta_e(b), 0.09),
        g("row_vis", row.delta_e(b), 0.06),
        g("match_on_row", hit_row.delta_e(row), 0.07),
    ]
}

pub fn failures(r: &Roles, mode: Mode) -> Vec<Gate> {
    check(r, mode).into_iter().filter(|g| !g.passes()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::color::Rgba;
    use crate::theme::palette::{builtins, by_id, derive_light, Role};

    #[test]
    fn every_builtin_passes_every_gate_in_both_modes() {
        for p in builtins() { for (r, m) in [(&p.dark, Mode::Dark), (&p.light, Mode::Light)] {
            assert!(failures(r, m).is_empty(), "{} {m:?}: {:?}", p.id, failures(r, m));
            assert_eq!(check(r, m).len(), 15);
        }}
    }
    #[test]
    fn light_derived_from_dark_passes_for_every_builtin() {
        for p in builtins() {
            let mut r = p.dark;
            for role in [Role::Bg, Role::Text, Role::Accent, Role::Tag] { r.set(role, derive_light(role, p.dark.get(role))); }
            assert!(failures(&r, Mode::Light).is_empty(), "{}: {:?}", p.id, failures(&r, Mode::Light));
        }
    }
    #[test]
    fn a_failing_override_is_reported_not_blocked() {
        let mut r = by_id("graphite").unwrap().dark; r.accent = Rgba::hex("#39ff14").unwrap();
        let names: Vec<_> = failures(&r, Mode::Dark).into_iter().map(|g| g.name).collect();
        assert_eq!(names, ["sel_text", "sel_tag"]);
        let _ = tokens(&r, Mode::Dark); // still derives
    }
    #[test]
    fn check_tokens_is_check_on_derived_tokens() {
        let mut odd = by_id("graphite").unwrap().dark;
        odd.accent = Rgba::hex("#39ff14").unwrap();
        for (r, m) in builtins().iter().flat_map(|p| [(p.dark, Mode::Dark), (p.light, Mode::Light)]).chain([(odd, Mode::Dark)]) {
            assert_eq!(check_tokens(&tokens(&r, m), &r), check(&r, m));
        }
    }
    #[test]
    fn check_tokens_reads_the_tokens_it_is_given() {
        let r = by_id("graphite").unwrap().dark;
        let mut t = tokens(&r, Mode::Dark);
        t.blue = r.bg;
        let names: Vec<_> = check_tokens(&t, &r).into_iter().filter(|g| !g.passes()).map(|g| g.name).collect();
        assert_eq!(names, ["link"]);
    }
}
