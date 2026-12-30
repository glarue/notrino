//! What the editor's Tab and row keys do, worked out on its text.
use std::ops::Range;

/// A change to a text: `insert` in place of the bytes in `range`, then the caret at byte `caret` of the new text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edit {
    pub range: Range<usize>,
    pub insert: String,
    pub caret: usize,
}

/// Tab (`out` false) or ⇧Tab with the caret on a list item's line: the line and the lines after it that are indented
/// deeper move by two spaces, or by a tab when the item is indented with tabs. All go back only as far as the item can,
/// so what hangs under it still does; one that can't is an edit of nothing. A blank line stays blank and ends nothing.
/// `None` when the caret's line is no list item.
pub fn indent_item(text: &str, caret: usize, out: bool) -> Option<Edit> {
    let caret = text.floor_char_boundary(caret);
    let start = line_start(text, caret);
    let mut lines = text[start..].split('\n');
    let item = lines.next().filter(|l| is_item(l))?;
    let step = match (item.starts_with('\t'), out) {
        (true, _) => "\t",
        (false, false) => "  ",
        (false, true) => &item[..indent(item).len().min(2)],
    };
    if step.is_empty() {
        return Some(Edit { range: caret..caret, insert: String::new(), caret });
    }
    let shift = |line: &str| match line {
        l if l.trim().is_empty() => l.to_string(),
        l if out => l.strip_prefix(step).unwrap_or(l).to_string(),
        l => format!("{step}{l}"),
    };
    let depth = width(indent(item));
    let (mut insert, mut end) = (shift(item), start + item.len());
    // The lines read so far, and those not in the edit yet: blank ones are once a line under the item follows them.
    let (mut at, mut pending) = (end, String::new());
    for line in lines {
        let blank = line.trim().is_empty();
        if !blank && width(indent(line)) <= depth {
            break;
        }
        at += 1 + line.len();
        pending.push('\n');
        pending.push_str(&shift(line));
        if !blank {
            insert.push_str(&std::mem::take(&mut pending));
            end = at;
        }
    }
    let caret = if out { caret.saturating_sub(step.len()).max(start) } else { caret + step.len() };
    Some(Edit { range: start..end, insert, caret })
}

/// The visual row holding `caret`, on character boundaries: the stretch of its line around it whose offsets `row_of`
/// gives the caret's row. It ends where the next row starts, or at the line's end. `row_of` is asked about this row and
/// a character on each side of it only.
pub fn row_span(text: &str, caret: usize, row_of: &dyn Fn(usize) -> usize) -> Range<usize> {
    let caret = text.floor_char_boundary(caret);
    let first = line_start(text, caret);
    let last = text[caret..].find('\n').map_or(text.len(), |i| caret + i);
    let row = row_of(caret);
    let before = text[first..caret].char_indices().rev().map(|(i, _)| first + i);
    let mut after = text[caret..last].char_indices().skip(1).map(|(i, _)| caret + i);
    let start = before.take_while(|&at| row_of(at) == row).last().unwrap_or(caret);
    start..after.find(|&at| row_of(at) != row).unwrap_or(last)
}

fn line_start(text: &str, at: usize) -> usize {
    text[..at].rfind('\n').map_or(0, |i| i + 1)
}

/// The spaces and tabs `line` starts with.
fn indent(line: &str) -> &str {
    &line[..line.len() - line.trim_start_matches([' ', '\t']).len()]
}

/// How many columns `indent` takes: a tab reaches the next fourth, as in Markdown.
fn width(indent: &str) -> usize {
    indent.chars().fold(0, |w, c| if c == '\t' { w + 4 - w % 4 } else { w + 1 })
}

/// Whether `line` is a list item: `-`, `*`, `+`, or a number and `.` or `)`, then a space.
fn is_item(line: &str) -> bool {
    let text = &line[indent(line).len()..];
    let digits = text.len() - text.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    let marks: &[char] = if digits > 0 { &['.', ')'] } else { &['-', '*', '+'] };
    text[digits..].strip_prefix(marks).is_some_and(|t| t.starts_with(char::is_whitespace))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `text` and the caret after Tab, or ⇧Tab (`out`).
    fn keyed(text: &str, caret: usize, out: bool) -> Option<(String, usize)> {
        let e = indent_item(text, caret, out)?;
        let mut t = text.to_string();
        t.replace_range(e.range, &e.insert);
        Some((t, e.caret))
    }

    fn to(text: &str, caret: usize) -> Option<(String, usize)> {
        Some((text.to_string(), caret))
    }

    #[test]
    fn tab_on_a_list_item_indents_it_and_what_hangs_under_it() {
        let (text, moved) = ("- a\n  - b\n  c\n- d", "  - a\n    - b\n    c\n- d");
        assert_eq!(keyed(text, 3, false), to(moved, 5));
        assert_eq!(keyed(moved, 5, true), to(text, 3), "and back");
        assert_eq!(keyed(text, 9, false), to("- a\n    - b\n  c\n- d", 11), "a line as deep as the item isn't under it");
        for item in ["1. x", "- [ ] y", "12) x", "* x", "+ x", "- "] {
            assert_eq!(keyed(item, item.len(), false), to(&format!("  {item}"), item.len() + 2), "{item:?}");
        }
        for text in ["text", "", "-", "-x", "1.x", ". x", "**b** c", "1 x", "- a\n\nb"] {
            assert_eq!(keyed(text, text.len(), false), None, "{text:?}");
        }
    }

    #[test]
    fn shift_tab_takes_at_most_two_spaces_back() {
        assert_eq!(keyed("   - a", 6, true), to(" - a", 4));
        assert_eq!(keyed(" - a", 4, true), to("- a", 3));
        assert_eq!(keyed("- a", 3, true), to("- a", 3));
        assert_eq!(keyed("   - a", 1, true), to(" - a", 0), "the caret stays on its line");
        assert_eq!(keyed("x\n  - a", 2, true), to("x\n- a", 2));
    }

    /// Lines that lost more than the item would no longer hang under it.
    #[test]
    fn what_hangs_under_an_item_goes_back_as_far_as_the_item_does() {
        assert_eq!(keyed(" - a\n   - b", 4, true), to("- a\n  - b", 3));
        assert_eq!(keyed("- a\n  - b", 3, true), to("- a\n  - b", 3));
    }

    #[test]
    fn a_blank_line_inside_an_item_stays_blank_and_ends_nothing() {
        assert_eq!(keyed("- a\n\n  b\n\n- c", 3, false), to("  - a\n\n    b\n\n- c", 5));
    }

    /// Obsidian indents with tabs.
    #[test]
    fn an_item_indented_with_tabs_moves_by_one() {
        let (text, moved) = ("- a\n\t- b\n\t\t- c\n\t- d", "- a\n\t\t- b\n\t\t\t- c\n\t- d");
        assert_eq!(keyed(text, 8, false), to(moved, 9));
        assert_eq!(keyed(moved, 9, true), to(text, 8));
    }

    #[test]
    fn the_row_is_the_run_of_offsets_with_the_carets_row_number() {
        let (text, row_of) = ("aaaa bbbb cccc\nd", |o: usize| o / 5);
        assert_eq!(row_span(text, 7, &row_of), 5..10);
        assert_eq!(row_span(text, 14, &row_of), 10..14, "never past the line's end");
        assert_eq!(row_span(text, 5, &row_of), 5..10);
        assert_eq!(row_span(text, 0, &row_of), 0..5);
        assert_eq!(row_span(text, 16, &row_of), 15..16, "the next line is its own");
        let text = "aéé ééé b";
        for caret in (0..=text.len()).filter(|&o| text.is_char_boundary(o)) {
            let row = row_span(text, caret, &row_of);
            assert!(row.start <= caret && caret <= row.end, "{caret} {row:?}");
            assert!(text.get(row.clone()).is_some(), "{caret} {row:?}");
        }
        assert_eq!(row_span(text, 6, &row_of), 5..10);
        assert_eq!(row_span("", 0, &row_of), 0..0);
        assert_eq!(row_span("a\n\nb", 2, &row_of), 2..2);
    }
}
