//! Tag colors: a hue per tag from its name, and the theme's eight readable colors for those hues.

use super::color::{Rgba, BLACK, WHITE};
use super::readable::{pill_pair, toward, walk, TEXT_MIN};
use super::tokens::{is_dark, Tokens};

/// The eight tag hues, in OKLCH degrees. Each stands at least 25° off error red (both polarities) and the match
/// highlight's amber.
pub const TAG_HUES: [f64; 8] = [53.0, 110.0, 145.0, 185.0, 225.0, 265.0, 300.0, 340.0];

/// The contrast tag text keeps on B, on the hover row and on the selected row: `tags-fg`'s floor.
const TAG_TEXT_MIN: f64 = 3.0;

/// The index into `TAG_HUES` for `tag`: FNV-1a (32-bit) of its family, modulo 8. The family is the tag with one
/// leading `#` removed, lowercased, up to its first `/`, so `#Work` and `work/notrino` share a hue. FNV gives the same
/// index on every platform and Rust version, which std's hasher does not.
pub fn tag_hue(tag: &str) -> usize {
    let tag = tag.strip_prefix('#').unwrap_or(tag);
    let family = tag.split_once('/').map_or(tag, |(f, _)| f).to_lowercase();
    let hash = family.bytes().fold(0x811c_9dc5_u32, |h, b| (h ^ u32::from(b)).wrapping_mul(0x0100_0193));
    (hash % 8) as usize
}

/// A tag as a Slint row shows it: its text as given, and its hue index for `Theme.tag-text`.
pub fn tag_ref(text: &str) -> crate::TagRef {
    crate::TagRef { text: text.into(), hue: tag_hue(text) as i32, hit: false }
}

/// The tags of a row as a Slint model.
pub fn tag_model<S: AsRef<str>>(tags: &[S]) -> slint::ModelRc<crate::TagRef> {
    slint::ModelRc::new(slint::VecModel::from(tags.iter().map(|t| tag_ref(t.as_ref())).collect::<Vec<_>>()))
}

/// A search row's pills (`panel::search::hit_pills`) as a Slint model: each tag, and whether it matched.
pub fn tag_model_hits(pills: &[(String, bool)]) -> slint::ModelRc<crate::TagRef> {
    slint::ModelRc::new(slint::VecModel::from(pills.iter().map(|(t, hit)| crate::TagRef { hit: *hit, ..tag_ref(t) }).collect::<Vec<_>>()))
}

/// A theme's colors for the eight tag hues, indexed as `TAG_HUES`: the text color, and a pill's text and background.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TagColors {
    pub text: [Rgba; 8],
    pub pill_fg: [Rgba; 8],
    pub pill_bg: [Rgba; 8],
}

/// The tag colors for tokens `t`, against the opaque B (so the panel's opacity does not move them). Each hue's base is
/// OKLCH L 0.80, C 0.09 on a dark B and L 0.52, C 0.11 on a light one. Its text is the base toward the pole until it
/// reads (3.0:1) on B, the hover row and the selected row. Its pill is today's pill made from the base (the base at
/// `pill-bg`'s alpha, the text the base mixed toward the pole as `pill-fg` is) and corrected by `pill_pair`. Where
/// that pill still misses 4.5:1 on B, the hover row or the selected row, the base `walk`s in lightness until it
/// reads, as the Tag role does; on a background just lighter than the crossover, a tint darker than B can only lose
/// contrast with black, however high its alpha.
pub fn tag_colors(t: &Tokens) -> TagColors {
    let b = t.card.with_alpha(1.0);
    let dark = is_dark(b);
    let pole = if dark { WHITE } else { BLACK };
    let ((l, c), alpha, mix) = if dark { ((0.80, 0.09), 0.22, 0.35) } else { ((0.52, 0.11), 0.16, 0.45) };
    let (hover, row) = (t.row_hover.over(b), t.row_selected.over(b));
    let text_reads = |x: Rgba| [b, hover, row].iter().all(|u| x.contrast(*u) >= TAG_TEXT_MIN);
    // `pill_pair` corrects for one row, so it runs for the selected row, then the hover row. The second pass can undo
    // the first by raising alpha; `pill_reads` checks all three rows, so the walk skips any base where it does.
    let pill = |x: Rgba| {
        let (bg, fg) = pill_pair(x.with_alpha(alpha), x.mix(pole, mix), b, row, pole);
        pill_pair(bg, fg, b, hover, pole)
    };
    let pill_reads = |x: Rgba| {
        let (bg, fg) = pill(x);
        [b, hover, row].iter().all(|u| fg.contrast(bg.over(*u)) >= TEXT_MIN)
    };
    let each = TAG_HUES.map(|h| {
        let base = Rgba::oklch_in_gamut(l, c, h, 1.0).snapped();
        (toward(base, pole, text_reads), pill(walk(base, b, pill_reads).unwrap_or(base)))
    });
    TagColors { text: each.map(|(x, _)| x), pill_fg: each.map(|(_, (_, fg))| fg), pill_bg: each.map(|(_, (bg, _))| bg) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::gates::check_tokens;
    use crate::theme::palette::{builtins, by_id, Roles};
    use crate::theme::readable::{effective, Effective, Picked};

    /// Every built-in palette's effective tokens, dark and light, named for messages.
    fn builtin_tokens() -> Vec<(String, Tokens)> {
        builtins()
            .iter()
            .flat_map(|p| [(format!("{} dark", p.id), p.dark), (format!("{} light", p.id), p.light)])
            .map(|(name, r)| (name, effective(&Picked::of(r)).tokens))
            .collect()
    }

    /// The text gate for tag `i`: at least 3.0:1 on B, on the hover row and on the selected row.
    fn text_reads(t: &Tokens, c: &TagColors, i: usize) -> bool {
        let b = t.card.with_alpha(1.0);
        [b, t.row_hover.over(b), t.row_selected.over(b)].iter().all(|u| c.text[i].contrast(*u) >= 3.0)
    }

    /// The pill gate for tag `i`: the pill's text at least 4.5:1 on the pill over B, the hover row and the selected row.
    fn pill_reads(t: &Tokens, c: &TagColors, i: usize) -> bool {
        let b = t.card.with_alpha(1.0);
        [b, t.row_hover.over(b), t.row_selected.over(b)].iter().all(|u| c.pill_fg[i].contrast(c.pill_bg[i].over(*u)) >= 4.5)
    }

    #[test]
    fn same_tag_same_hue_any_case() {
        assert_eq!(tag_hue("work"), tag_hue("#Work"));
        assert_eq!(tag_hue("work"), tag_hue("WORK"));
    }

    #[test]
    fn tag_model_hits_carries_each_pills_hit() {
        use slint::Model;
        let m = tag_model_hits(&[("work".to_string(), true), ("Idea/x".to_string(), false)]);
        let got: Vec<(String, i32, bool)> = m.iter().map(|t| (t.text.to_string(), t.hue, t.hit)).collect();
        assert_eq!(got, [("work".to_string(), tag_hue("work") as i32, true), ("Idea/x".to_string(), tag_hue("idea") as i32, false)]);
    }

    #[test]
    fn a_nested_tag_takes_its_familys_hue() {
        assert_eq!(tag_hue("work/notrino"), tag_hue("work"));
        assert_eq!(tag_hue("#Idea/x"), tag_hue("idea"));
    }

    #[test]
    fn the_hue_is_fnv1a_of_the_family() {
        assert_eq!([tag_hue("work"), tag_hue("food"), tag_hue("idea"), tag_hue("")], [0, 1, 2, 5]);
    }

    #[test]
    fn hues_keep_clear_of_error_and_highlight() {
        for hex in ["#f87171", "#c62828", "#fcbf49"] {
            let avoid = Rgba::hex(hex).unwrap().to_oklch().2;
            for h in TAG_HUES {
                let d = (h - avoid).rem_euclid(360.0);
                assert!(d.min(360.0 - d) >= 25.0, "hue {h} is {:.1}° from {hex}", d.min(360.0 - d));
            }
        }
    }

    #[test]
    fn every_tag_color_reads_in_every_builtin() {
        for (name, t) in builtin_tokens() {
            let c = tag_colors(&t);
            for i in 0..8 {
                assert!(text_reads(&t, &c, i), "{name}: text {i} {}", c.text[i].to_hex());
                assert!(pill_reads(&t, &c, i), "{name}: pill {i} {} on {}", c.pill_fg[i].to_hex(), c.pill_bg[i].to_hex());
            }
            for i in 0..8 {
                for j in i + 1..8 {
                    let d = c.text[i].delta_e(c.text[j]);
                    assert!(d >= 0.04, "{name}: text {i} and {j} differ by {d:.3}");
                }
            }
        }
    }

    #[test]
    fn custom_backgrounds_read_wherever_todays_pill_does() {
        for hex in ["#fafafa", "#050505", "#777777", "#2848c8"] {
            let roles = Roles { bg: Rgba::hex(hex).unwrap(), ..by_id("graphite").unwrap().dark };
            let Effective { roles, tokens: t, .. } = effective(&Picked { roles, auto_text: true });
            let c = tag_colors(&t);
            let pill_ok = check_tokens(&t, &roles).iter().all(|g| g.passes() || !["tag", "sel_tag"].contains(&g.name));
            assert!(hex != "#777777" || pill_ok, "#777777 must keep today's pill readable, or the walk fallback goes unchecked");
            for i in 0..8 {
                assert!(text_reads(&t, &c, i), "{hex}: text {i} {}", c.text[i].to_hex());
                assert!(!pill_ok || pill_reads(&t, &c, i), "{hex}: pill {i} {} on {}", c.pill_fg[i].to_hex(), c.pill_bg[i].to_hex());
            }
        }
    }

    /// Settings' preview rows name a tag and give its hue by hand; each pair must be the hue `tag_hue` gives.
    #[test]
    fn the_settings_preview_hues_match_tag_hue() {
        let ui = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/ui/settings.slint"));
        let mut pairs = 0;
        let mut tag: Option<&str> = None;
        for line in ui.lines().map(str::trim) {
            if let Some(t) = line.strip_prefix("tag: \"").and_then(|r| r.split_once('"')) {
                tag = Some(t.0);
            } else if let (Some(t), Some(h)) = (tag, line.strip_prefix("hue: ").and_then(|r| r.strip_suffix(';'))) {
                assert_eq!(h.parse::<usize>().unwrap(), tag_hue(t), "preview row {t}");
                pairs += 1;
                tag = None;
            }
        }
        assert!(pairs >= 2, "found {pairs} tag/hue pairs");
    }

    #[test]
    fn opacity_does_not_move_tag_colors() {
        for (name, t) in builtin_tokens() {
            assert_eq!(tag_colors(&t.see_through(0.5)), tag_colors(&t), "{name}");
        }
    }
}
