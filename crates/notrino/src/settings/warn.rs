//! The contrast warning a color row shows: its role's failed readability gates, in words.

use crate::theme::gates::Gate;
use crate::theme::palette::Role;

/// The role that owns `gate` (the row that shows its warning), what the gate is about, and whether it measures how
/// visible a tint is (`Hard to see`) rather than a contrast ratio.
fn owner(gate: &str) -> Option<(Role, &'static str, bool)> {
    use Role::*;
    Some(match gate {
        "edit" => (Bg, "the edit chip", false),
        "error" => (Bg, "error text", false),
        "text" => (Text, "text", false),
        "time" => (Text, "timestamps", false),
        "dim" => (Text, "secondary text", false),
        "sel_text" => (Accent, "text on selected text", false),
        "sel_match" => (Highlight, "a match in the selected row", false),
        "link" => (Accent, "links", false),
        "accent" => (Accent, "the accent", false),
        "row_vis" => (Accent, "the selected row", true),
        "match_on_row" => (Highlight, "a match on the selected row", true),
        "match" => (Highlight, "text on a match", false),
        "match_vis" => (Highlight, "the match highlight", true),
        "tag" => (Tag, "the draft label", false),
        "sel_tag" => (Tag, "the draft label in the selected row", false),
        _ => return None,
    })
}

/// The warning for `role`'s row: its first failure in `failures` (in `gates::check` order, as `Effective::failures`
/// returns them), plus how many more of its own failed. None when none of them is `role`'s.
pub fn for_role(role: Role, failures: &[Gate]) -> Option<String> {
    let mut own = failures.iter().filter_map(|g| owner(g.name).filter(|o| o.0 == role).map(|(_, phrase, vis)| (g, phrase, vis)));
    let (g, phrase, vis) = own.next()?;
    let mut text = if vis {
        format!("Hard to see: {phrase}")
    } else {
        // Rounded down, so a failing ratio never reads as the minimum it misses.
        format!("Low contrast: {phrase} {:.1}:1 (needs {})", (g.value * 10.0).floor() / 10.0, g.min)
    };
    let more = own.count();
    if more > 0 {
        text += &format!(" (+{more} more)");
    }
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::gates::{check, Gate};
    use crate::theme::palette::{by_id, Mode, Role};

    fn g(name: &'static str, value: f64, min: f64) -> Gate {
        Gate { name, value, min }
    }

    #[test]
    fn every_gate_has_one_owner() {
        let gates = check(&by_id("graphite").unwrap().dark, Mode::Dark);
        assert_eq!(gates.len(), 15);
        for gate in &gates {
            let owners = [Role::Bg, Role::Text, Role::Accent, Role::Highlight, Role::Tag]
                .into_iter()
                .filter(|r| for_role(*r, std::slice::from_ref(gate)).is_some())
                .count();
            assert_eq!(owners, 1, "{}", gate.name);
        }
    }
    #[test]
    fn the_first_failure_speaks_for_its_owner_and_counts_the_rest() {
        let f = [g("text", 4.49, 4.5), g("match_vis", 0.01, 0.09), g("accent", 2.96, 3.0), g("row_vis", 0.011, 0.06)];
        assert_eq!(for_role(Role::Text, &f).unwrap(), "Low contrast: text 4.4:1 (needs 4.5)");
        assert_eq!(for_role(Role::Highlight, &f).unwrap(), "Hard to see: the match highlight");
        assert_eq!(for_role(Role::Accent, &f).unwrap(), "Low contrast: the accent 2.9:1 (needs 3) (+1 more)");
        assert_eq!(for_role(Role::Accent, &f[3..]).unwrap(), "Hard to see: the selected row");
        assert_eq!(for_role(Role::Tag, &f), None);
        assert_eq!(for_role(Role::Bg, &[]), None);
    }
}
