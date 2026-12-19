//! Heat-map math: quantile thresholds, levels, the month grid and the
//! six-month strip. Pure functions; the sidebar and strip only draw.

use std::collections::HashMap;

use chrono::{Datelike, Duration, NaiveDate};

use crate::theme::tokens::Tokens;

/// Days of history the quantiles are taken over.
pub const QUANTILE_DAYS: i64 = 90;
/// Weeks in the six-month strip.
pub const STRIP_WEEKS: usize = 26;
/// The opacity of `Theme.blue` per shade level, as `browse-sidebar.slint`'s `HeatShade` draws a cell (level 0 is
/// `Theme.row-hover`).
pub const LEVEL_ALPHA: [f64; 5] = [0.0, 0.25, 0.45, 0.70, 1.0];


/// The ink of a shaded cell's number, per level: `true` for `Theme.card`, `false` for `Theme.fg`, whichever reads
/// better on `Theme.blue` at that level's opacity over the sidebar's ground (`head_bg`). Level 0 has no shade (its
/// number is `Theme.dim`): `false`.
pub fn card_ink(k: &Tokens) -> [bool; 5] {
    let mut ink = [false; 5];
    for (level, card) in ink.iter_mut().enumerate().skip(1) {
        let shade = k.blue.with_alpha(LEVEL_ALPHA[level]).over(k.head_bg);
        *card = k.card.contrast(shade) > k.fg.contrast(shade);
    }
    ink
}

/// Nearest-rank 25th, 50th and 75th percentiles of the non-zero day counts in
/// the last `QUANTILE_DAYS` days ending `today`. Future days never enter.
pub fn thresholds(counts: &[(NaiveDate, u32)], today: NaiveDate) -> [u32; 3] {
    let from = today - Duration::days(QUANTILE_DAYS - 1);
    let mut v: Vec<u32> = counts
        .iter()
        .filter(|(d, c)| *c > 0 && *d >= from && *d <= today)
        .map(|(_, c)| *c)
        .collect();
    if v.is_empty() {
        return [0, 0, 0];
    }
    v.sort_unstable();
    let n = v.len();
    let at = |pct: usize| v[(n * pct).div_ceil(100) - 1];
    [at(25), at(50), at(75)]
}

/// Shade level 0..=4 for a day count.
pub fn level(count: u32, t: &[u32; 3]) -> u8 {
    if count == 0 {
        0
    } else if count <= t[0] {
        1
    } else if count <= t[1] {
        2
    } else if count <= t[2] {
        3
    } else {
        4
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cell {
    pub day: Option<NaiveDate>,
    pub count: u32,
    pub level: u8,
    pub today: bool,
    pub in_view: bool,
    pub inert: bool,
}

fn by_day(counts: &[(NaiveDate, u32)]) -> HashMap<NaiveDate, u32> {
    let mut m = HashMap::new();
    for (d, c) in counts {
        *m.entry(*d).or_insert(0) += c;
    }
    m
}

fn day_cell(day: NaiveDate, map: &HashMap<NaiveDate, u32>, t: &[u32; 3], today: NaiveDate) -> Cell {
    let inert = day > today;
    let count = map.get(&day).copied().unwrap_or(0);
    Cell {
        day: Some(day),
        count,
        level: if inert { 0 } else { level(count, t) },
        today: day == today,
        in_view: false,
        inert,
    }
}

fn sunday_on_or_before(d: NaiveDate) -> NaiveDate {
    d - Duration::days(d.weekday().num_days_from_sunday() as i64)
}

/// Six Sunday-first rows of seven for the month containing `month`.
pub fn month_grid(
    month: NaiveDate,
    counts: &[(NaiveDate, u32)],
    t: &[u32; 3],
    today: NaiveDate,
    in_view: Option<NaiveDate>,
) -> Vec<Cell> {
    let map = by_day(counts);
    let first = month.with_day(1).expect("day 1 exists in every month");
    let start = sunday_on_or_before(first);
    (0..42)
        .map(|i| {
            let day = start + Duration::days(i);
            if day.month() != first.month() || day.year() != first.year() {
                return Cell {
                    day: None,
                    count: 0,
                    level: 0,
                    today: false,
                    in_view: false,
                    inert: true,
                };
            }
            let mut c = day_cell(day, &map, t, today);
            c.in_view = in_view == Some(day);
            c
        })
        .collect()
}

/// "November 2026", or "Nov 5 · 3 notes" while a day is hovered.
pub fn month_label(month: NaiveDate, hovered: Option<(NaiveDate, u32)>) -> String {
    match hovered {
        None => month.format("%B %Y").to_string(),
        Some((d, n)) => {
            let notes = match n {
                0 => "no notes".to_string(),
                1 => "1 note".to_string(),
                n => format!("{n} notes"),
            };
            format!("{} {} \u{b7} {notes}", d.format("%b"), d.day())
        }
    }
}

/// `STRIP_WEEKS` Sunday-first weeks ending with the week of `today`,
/// column-major (seven cells per week). `on_screen` is an inclusive day range.
pub fn strip(
    counts: &[(NaiveDate, u32)],
    t: &[u32; 3],
    today: NaiveDate,
    on_screen: Option<(NaiveDate, NaiveDate)>,
) -> Vec<Cell> {
    let map = by_day(counts);
    let start = sunday_on_or_before(today) - Duration::weeks(STRIP_WEEKS as i64 - 1);
    (0..(STRIP_WEEKS * 7) as i64)
        .map(|i| {
            let day = start + Duration::days(i);
            let mut c = day_cell(day, &map, t, today);
            c.in_view = on_screen.is_some_and(|(a, b)| day >= a && day <= b);
            c
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    #[test]
    fn thresholds_are_quartiles_of_the_last_ninety_days() {
        let today = d(2026, 11, 18);
        let mut counts: Vec<_> = (1..=8u32)
            .map(|i| (today - Duration::days(i as i64), i))
            .collect();
        counts.push((today - Duration::days(100), 40));
        let t = thresholds(&counts, today);
        assert_eq!(t, [2, 4, 6]);
        let lv: Vec<u8> = (1..=8).map(|c| level(c, &t)).collect();
        assert_eq!(lv, [1, 1, 2, 2, 3, 3, 4, 4]);
    }

    #[test]
    fn no_recent_days_means_any_note_is_the_top_level() {
        let t = thresholds(&[], d(2026, 11, 18));
        assert_eq!(t, [0, 0, 0]);
        assert_eq!(level(1, &t), 4);
        assert_eq!(level(0, &t), 0);
    }

    #[test]
    fn future_days_are_inert_and_outside_the_quantiles() {
        let today = d(2026, 11, 18);
        let base = vec![(d(2026, 11, 10), 2), (d(2026, 11, 11), 4)];
        let t = thresholds(&base, today);
        let mut with = base.clone();
        with.push((d(2026, 11, 19), 50));
        assert_eq!(thresholds(&with, today), t);
        let grid = month_grid(today, &with, &t, today, None);
        let c = grid
            .iter()
            .find(|c| c.day == Some(d(2026, 11, 19)))
            .unwrap();
        assert!(c.inert);
        assert_eq!(c.level, 0);
    }

    #[test]
    fn the_month_grid_is_six_sunday_weeks() {
        let today = d(2026, 11, 18);
        let g = month_grid(d(2026, 11, 1), &[], &[0; 3], today, Some(d(2026, 11, 5)));
        assert_eq!(g.len(), 42);
        assert_eq!(g[0].day, Some(d(2026, 11, 1)));
        assert!(g[30..42].iter().all(|c| c.day.is_none() && c.inert));
        assert_eq!(g.iter().filter(|c| c.today).count(), 1);
        assert_eq!(g.iter().filter(|c| c.in_view).count(), 1);
    }

    #[test]
    fn the_header_shows_the_hovered_days_count() {
        let m = d(2026, 11, 1);
        assert_eq!(
            month_label(m, Some((d(2026, 11, 5), 3))),
            "Nov 5 \u{b7} 3 notes"
        );
        assert_eq!(
            month_label(m, Some((d(2026, 11, 6), 1))),
            "Nov 6 \u{b7} 1 note"
        );
        assert_eq!(
            month_label(m, Some((d(2026, 11, 7), 0))),
            "Nov 7 \u{b7} no notes"
        );
        assert_eq!(month_label(m, None), "November 2026");
    }

    #[test]
    fn the_strip_is_twenty_six_weeks_ending_this_week() {
        let today = d(2026, 11, 18); // a Wednesday
        let on = Some((d(2026, 11, 1), d(2026, 11, 14)));
        let s = strip(&[], &[0; 3], today, on);
        assert_eq!(s.len(), 182);
        let last = &s[175..];
        assert_eq!(last[0].day, Some(d(2026, 11, 15)));
        assert!(last[3].today);
        assert_eq!(s.iter().filter(|c| c.today).count(), 1);
        assert!(last[4..].iter().all(|c| c.inert));
        let marked: Vec<_> = s
            .iter()
            .filter(|c| c.in_view)
            .map(|c| c.day.unwrap())
            .collect();
        assert_eq!(marked.len(), 14);
        assert_eq!(marked[0], d(2026, 11, 1));
    }

    #[test]
    fn the_ninety_day_window_includes_day_89_and_excludes_day_90() {
        let today = d(2026, 11, 18);
        let counts = [
            (today - Duration::days(89), 5),
            (today - Duration::days(90), 100),
        ];
        assert_eq!(thresholds(&counts, today), [5, 5, 5]);
    }

    #[test]
    fn zero_counts_do_not_enter_the_quantiles() {
        let today = d(2026, 11, 18);
        let counts = [
            (d(2026, 11, 1), 0),
            (d(2026, 11, 2), 0),
            (d(2026, 11, 3), 0),
            (d(2026, 11, 4), 5),
        ];
        assert_eq!(thresholds(&counts, today), [5, 5, 5]);
    }

    #[test]
    fn a_count_on_a_threshold_takes_the_lower_level() {
        let t = [2, 4, 6];
        let lv: Vec<u8> = [2, 3, 4, 5, 6, 7].iter().map(|c| level(*c, &t)).collect();
        assert_eq!(lv, [1, 2, 2, 3, 3, 4]);
        assert_eq!(level(3, &[3, 3, 3]), 1);
        assert_eq!(level(4, &[3, 3, 3]), 4);
    }

    #[test]
    fn a_month_not_starting_on_sunday_lines_up_and_stops_at_its_end() {
        let t = [1, 2, 3];
        let today = d(2027, 1, 5);
        let counts = [
            (d(2026, 12, 1), 3),
            (d(2026, 12, 31), 2),
            (d(2027, 1, 1), 9),
        ];
        let g = month_grid(d(2026, 12, 15), &counts, &t, today, None);
        // Dec 1 2026 is a Tuesday: two blanks, then the 1st.
        assert!(g[..2].iter().all(|c| c.day.is_none()));
        assert_eq!(g[2].day, Some(d(2026, 12, 1)));
        assert_eq!((g[2].count, g[2].level, g[2].inert), (3, 3, false));
        assert_eq!(g[32].day, Some(d(2026, 12, 31)));
        assert_eq!((g[32].count, g[32].level), (2, 2));
        // January's days are not part of December's grid.
        assert!(g[33..].iter().all(|c| c.day.is_none() && c.inert));
        assert_eq!(g.iter().filter(|c| c.today).count(), 0);
    }

    /// The built-in palettes, light and dark, as the browse window wears them (the effective tokens).
    fn worn() -> Vec<(String, crate::theme::tokens::Tokens)> {
        use crate::theme::palette::builtins;
        use crate::theme::readable::{effective, Picked};
        builtins()
            .iter()
            .flat_map(|p| [(format!("{} dark", p.id), p.dark), (format!("{} light", p.id), p.light)])
            .map(|(name, roles)| (name, effective(&Picked::of(roles)).tokens))
            .collect()
    }

    /// A shaded cell's number is in whichever of `card` and `fg` reads better on that shade. On the built-in palettes
    /// that is 4.5:1 or more, except on level 2 in dark (4.38-4.43) and level 3 of Clay and Slate light (4.08, 4.35),
    /// where neither ink reaches 4.5: there it is still 4:1 or more.
    #[test]
    fn a_days_number_takes_the_ink_that_reads_on_its_shade() {
        let want = [
            ("graphite dark", "ffcc"),
            ("graphite light", "ffcc"),
            ("clay dark", "ffcc"),
            ("clay light", "fffc"),
            ("slate dark", "ffcc"),
            ("slate light", "fffc"),
        ];
        for ((name, k), (want_name, want_ink)) in worn().into_iter().zip(want) {
            assert_eq!(name, want_name);
            let ink = card_ink(&k);
            assert!(!ink[0], "{name}: an empty day's number is dim, on no shade");
            let got: String = ink[1..].iter().map(|&c| if c { 'c' } else { 'f' }).collect();
            assert_eq!(got, want_ink, "{name}: levels 1-4, c card, f fg");
            for level in 1..=4 {
                let shade = k.blue.with_alpha(LEVEL_ALPHA[level]).over(k.head_bg);
                let (card, fg) = (k.card.contrast(shade), k.fg.contrast(shade));
                let chosen = if ink[level] { card } else { fg };
                assert_eq!(chosen, card.max(fg), "{name} level {level}: the better ink");
                assert!(chosen >= 4.5 || (chosen >= 4.0 && card.max(fg) < 4.5), "{name} level {level}: {chosen:.2}:1");
            }
        }
    }

    /// The ring (today), the outline (the day in view) and the hover or cursor mark are drawn outside their cell, on
    /// the sidebar's ground: each reads there at 3:1 or more on every built-in palette.
    #[test]
    fn the_marks_read_on_the_sidebar() {
        for (name, k) in worn() {
            for (mark, c) in [("ring", k.fg), ("outline", k.dim), ("cursor", k.blue)] {
                let r = c.contrast(k.head_bg);
                assert!(r >= 3.0, "{name}: the {mark} at {r:.2}:1");
            }
        }
    }

    /// `browse-sidebar.slint` shades a cell with these opacities (`HeatShade`), and the month's cells and the strip's
    /// both take their shade from it.
    #[test]
    fn the_heat_map_and_the_strip_draw_the_levels_alphas() {
        let sidebar = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../notrino/ui/browse-sidebar.slint"));
        let page = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../notrino/ui/browse-page.slint"));
        let a = LEVEL_ALPHA.map(|x| format!("{x:.2}"));
        let shade = format!("Theme.blue.with-alpha(level == 1 ? {} : level == 2 ? {} : level == 3 ? {} : {})", a[1], a[2], a[3], a[4]);
        assert!(sidebar.contains(&shade), "{shade}");
        for ui in [sidebar, page] {
            assert_eq!(ui.matches("background: HeatShade.of(c.level);").count(), 1);
            assert!(!ui.contains("with-alpha(c.level"), "one shade, in `HeatShade`");
        }
    }

    #[test]
    fn the_strip_crosses_new_year_with_a_sunday_today() {
        let t = [1, 2, 3];
        let today = d(2027, 1, 3); // a Sunday
        let counts = [(d(2026, 12, 31), 4), (d(2027, 1, 1), 1), (d(2027, 1, 4), 7)];
        let s = strip(&counts, &t, today, None);
        assert_eq!(s.len(), 182);
        // The last column starts on today.
        assert_eq!(s[175].day, Some(today));
        assert!(s[175].today);
        assert!(s[176..].iter().all(|c| c.inert));
        // The week before: Sun Dec 27 .. Sat Jan 2.
        assert_eq!(s[168].day, Some(d(2026, 12, 27)));
        assert_eq!((s[172].count, s[172].level), (4, 4));
        assert_eq!(s[173].day, Some(d(2027, 1, 1)));
        assert_eq!((s[173].count, s[173].level), (1, 1));
        // A future day's count never shades.
        assert_eq!((s[176].count, s[176].level), (7, 0));
    }
}
