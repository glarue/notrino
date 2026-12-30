//! Markdown styled as it is typed: the text stays as it is, its marks dimmed. `Look::Plain` styles nothing; the hand
//! check decides which of the two stays.
use std::ops::Range;
use std::rc::Rc;

use gpui::{px, FontStyle, FontWeight, HighlightStyle, StrikethroughStyle};
use gpui_component::input::TextDecoration;
use notrino_app::spell::para::LineCache;
use notrino_app::theme::tags::{tag_colors, tag_hue, TagColors};
use notrino_app::theme::tokens::Tokens;
use notrino_core::md::{self, Style, StyleSpan};

use crate::theme::{color, ThemeGlobal};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Look {
    Styled,
    Plain,
}

/// `Plain` when `NOTRINO_MD_LOOK=plain`.
pub fn look_at_launch() -> Look {
    look_named(std::env::var("NOTRINO_MD_LOOK").ok().as_deref())
}

fn look_named(name: Option<&str>) -> Look {
    match name {
        Some("plain") => Look::Plain,
        _ => Look::Styled,
    }
}

/// Bytes of a line that are drawn one way. The stretches of a line are in order and don't overlap: the library joins
/// styles that do, but in no order, so two that set the same thing would take turns.
struct Stretch {
    range: Range<usize>,
    bold: bool,
    italic: bool,
    strike: bool,
    code: bool,
    /// None: the text's own.
    ink: Option<Ink>,
}

#[derive(Clone, Copy)]
enum Ink {
    Link,
    /// Its hue (`tag_hue`).
    Tag(usize),
    Marker,
}

/// Makes a text's styles, line by line. A line's are remembered by its text: an edit makes one line's.
pub struct Styler {
    lines: LineCache<Rc<[Stretch]>>,
    /// The tag colors, and the palette they were made for: they take a search each.
    tags: Option<(Tokens, TagColors)>,
}

impl Default for Styler {
    fn default() -> Self {
        Styler { lines: LineCache::new(512), tags: None }
    }
}

impl Styler {
    /// The field's decorations for `text`, in order and apart from each other. Lines in a code block have none, nor has a
    /// line with text of `hold` (what is being composed) in it.
    pub fn decorations(&mut self, text: &str, hold: Option<Range<usize>>, theme: &ThemeGlobal) -> Vec<TextDecoration> {
        let k = &theme.tokens;
        let tags = match &self.tags {
            Some((made_for, tags)) if made_for == k => *tags,
            _ => self.tags.insert((*k, tag_colors(k))).1,
        };
        let held = hold.map(|h| lines_of(text, &h));
        let blocks = md::code_blocks(text, false);
        self.lines.fit(text.split('\n').count());
        let mut out = Vec::new();
        let mut next = 0;
        for s in text.split('\n') {
            let line = next..next + s.len();
            next = line.end + 1;
            let touches = |r: &Range<usize>| r.start < line.end && line.start < r.end;
            // The blocks are in order and apart: only the first that ends past the line's start can hold it.
            let code = blocks.get(blocks.partition_point(|b| b.end <= line.start)).is_some_and(touches);
            if s.is_empty() || code || held.as_ref().is_some_and(touches) {
                continue;
            }
            for stretch in self.lines.get_or(s, stretches).iter() {
                let range = line.start + stretch.range.start..line.start + stretch.range.end;
                out.push(TextDecoration::new(range, drawn(stretch, k, &tags)));
            }
        }
        out
    }

    /// How many lines' styles were made.
    pub fn made(&self) -> usize {
        self.lines.made()
    }
}

/// The styles of `line`, flat. Where one lies in another both apply, and the inner one's color wins.
fn stretches(line: &str) -> Rc<[Stretch]> {
    let spans = md::style_spans_line(line);
    let mut ends: Vec<usize> = spans.iter().flat_map(|s| [s.range.start, s.range.end]).collect();
    ends.sort_unstable();
    ends.dedup();
    // The spans over the place read, the wider first, as they come.
    let mut over: Vec<&StyleSpan> = Vec::new();
    let mut spans = spans.iter().peekable();
    let mut out = Vec::new();
    for w in ends.windows(2) {
        over.retain(|s| s.range.end > w[0]);
        while let Some(s) = spans.next_if(|s| s.range.start <= w[0]) {
            over.push(s);
        }
        if over.is_empty() {
            continue;
        }
        let has = |style| over.iter().any(|s| s.style == style);
        let ink = over.iter().rev().find_map(|s| match s.style {
            Style::Link => Some(Ink::Link),
            Style::Tag => Some(Ink::Tag(tag_hue(&line[s.range.clone()]))),
            Style::Marker => Some(Ink::Marker),
            _ => None,
        });
        let (bold, italic, strike, code) = (has(Style::Bold), has(Style::Italic), has(Style::Strike), has(Style::Code));
        out.push(Stretch { range: w[0]..w[1], bold, italic, strike, code, ink });
    }
    out.into()
}

fn drawn(s: &Stretch, k: &Tokens, tags: &TagColors) -> HighlightStyle {
    let ink = s.ink.map(|ink| match ink {
        Ink::Link => k.blue,
        Ink::Tag(hue) => tags.text[hue],
        Ink::Marker => k.dim,
    });
    HighlightStyle {
        color: ink.map(color),
        font_weight: s.bold.then_some(FontWeight::BOLD),
        font_style: s.italic.then_some(FontStyle::Italic),
        // As behind a code block in the browse window.
        background_color: s.code.then(|| color(k.row_hover)),
        strikethrough: s.strike.then_some(StrikethroughStyle { thickness: px(1.), color: None }),
        ..Default::default()
    }
}

/// The parts of `styles` that change the font, and with it how wide the text is.
pub fn fonts(styles: &[TextDecoration]) -> Vec<(Range<usize>, Option<FontWeight>, Option<FontStyle>)> {
    let font = styles.iter().filter(|d| d.style.font_weight.is_some() || d.style.font_style.is_some());
    font.map(|d| (d.range.clone(), d.style.font_weight, d.style.font_style)).collect()
}

/// The lines of `text` that `range` touches, whole, without the last one's line break.
pub fn lines_of(text: &str, range: &Range<usize>) -> Range<usize> {
    let start = text[..range.start].rfind('\n').map_or(0, |i| i + 1);
    let end = text[range.end..].find('\n').map_or(text.len(), |i| range.end + i);
    start..end
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use gpui::{prelude::*, px, Context, Entity, FontStyle, FontWeight, HighlightStyle, TestAppContext, VisualTestContext, Window};
    use notrino_app::spell::none::NoSpell;
    use notrino_app::theme::tags::{tag_colors, tag_hue};
    use notrino_core::Appearance;

    use super::*;
    use crate::keys::{self, ToggleLook};
    use crate::panel::editor::Editor;
    use crate::panel::spelling::Speller;
    use crate::testrig::{commit_text, keys as press, mark_text, open, type_text};
    use crate::theme::color;

    struct Fixture(Entity<Editor>);

    impl Render for Fixture {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            gpui::div().size_full().child(self.0.clone())
        }
    }

    fn rig(cx: &mut TestAppContext) -> (Entity<Editor>, &mut VisualTestContext) {
        let (view, cx) = open(cx, |window, cx| {
            keys::bind_editor(cx);
            let speller = Speller::new(Box::new(NoSpell), false);
            Fixture(cx.new(|cx| Editor::new(Duration::from_secs(1), "".into(), speller, window, cx)))
        });
        let editor = view.read_with(cx, |v, _| v.0.clone());
        cx.update(|window, cx| {
            editor.update(cx, |e, cx| {
                e.set_height(px(300.), cx);
                e.focus(window, cx);
            })
        });
        cx.run_until_parked();
        (editor, cx)
    }

    fn load(editor: &Entity<Editor>, cx: &mut VisualTestContext, text: &str) {
        cx.update(|window, cx| editor.update(cx, |e, cx| e.load(text, window, cx)));
        cx.run_until_parked();
    }

    fn toggle(cx: &mut VisualTestContext) {
        cx.dispatch_action(ToggleLook);
        cx.run_until_parked();
    }

    /// The field's decorations, each with its text.
    fn drawn(editor: &Entity<Editor>, cx: &mut VisualTestContext) -> Vec<(String, HighlightStyle)> {
        let field = editor.read_with(cx, |e, _| e.field().clone());
        field.read_with(cx, |f, _| {
            let text = f.text().to_string();
            f.decorations().iter().map(|d| (text[d.range.clone()].to_string(), d.style)).collect()
        })
    }

    fn texts(editor: &Entity<Editor>, cx: &mut VisualTestContext) -> Vec<String> {
        drawn(editor, cx).into_iter().map(|(t, _)| t).collect()
    }

    fn bold() -> HighlightStyle {
        HighlightStyle { font_weight: Some(FontWeight::BOLD), ..Default::default() }
    }

    fn ink(c: notrino_app::theme::color::Rgba) -> HighlightStyle {
        HighlightStyle { color: Some(color(c)), ..Default::default() }
    }

    #[gpui::test]
    fn styled_marks_bold_code_and_tags_and_plain_marks_nothing(cx: &mut TestAppContext) {
        let (editor, cx) = rig(cx);
        load(&editor, cx, "a **b** `c` #t");
        let k = cx.update(|_, cx| cx.global::<ThemeGlobal>().tokens);
        let dim = ink(k.dim);
        let code = HighlightStyle { background_color: Some(color(k.row_hover)), ..Default::default() };
        let styled: Vec<(String, HighlightStyle)> = [
            ("**", dim),
            ("b", bold()),
            ("**", dim),
            ("`", dim),
            ("c", code),
            ("`", dim),
            ("#t", ink(tag_colors(&k).text[tag_hue("#t")])),
        ]
        .map(|(t, s)| (t.to_string(), s))
        .to_vec();
        assert_eq!(drawn(&editor, cx), styled);
        toggle(cx);
        assert_eq!(drawn(&editor, cx), []);
        type_text(cx, " **d**");
        assert_eq!(drawn(&editor, cx), [], "nor for an edit");
        for _ in 0..6 {
            press(cx, "backspace");
        }
        toggle(cx);
        assert_eq!(drawn(&editor, cx), styled, "back without an edit");
    }

    #[cfg(any(debug_assertions, feature = "bench"))]
    #[gpui::test]
    fn the_look_has_a_key_in_the_builds_checked_by_hand(cx: &mut TestAppContext) {
        let (editor, cx) = rig(cx);
        load(&editor, cx, "**b**");
        for styles in [0, 3] {
            press(cx, if cfg!(target_os = "macos") { "ctrl-alt-cmd-m" } else { "ctrl-alt-shift-m" });
            assert_eq!(drawn(&editor, cx).len(), styles);
        }
        assert_eq!(editor.read_with(cx, |e, cx| e.text(cx)), "**b**");
    }

    #[gpui::test]
    fn italic_strike_and_links_have_their_styles(cx: &mut TestAppContext) {
        let (editor, cx) = rig(cx);
        load(&editor, cx, "*i* ~~s~~ [l](x)");
        let k = cx.update(|_, cx| cx.global::<ThemeGlobal>().tokens);
        let found = drawn(&editor, cx);
        let style = |t: &str| found.iter().find(|(text, _)| text == t).unwrap_or_else(|| panic!("no {t}: {found:?}")).1;
        assert_eq!(style("i"), HighlightStyle { font_style: Some(FontStyle::Italic), ..Default::default() });
        assert!(style("s").strikethrough.is_some());
        assert_eq!(style("l"), ink(k.blue));
        assert_eq!(style("](x)"), ink(k.dim));
    }

    /// See `Stretch`.
    #[gpui::test]
    fn no_two_styles_overlap_and_the_inner_one_wins(cx: &mut TestAppContext) {
        let (editor, cx) = rig(cx);
        load(&editor, cx, "[**a** b](c) ***x***");
        let k = cx.update(|_, cx| cx.global::<ThemeGlobal>().tokens);
        let italic = HighlightStyle { font_style: Some(FontStyle::Italic), ..Default::default() };
        let want: Vec<(String, HighlightStyle)> = [
            ("[", ink(k.dim)),
            ("**", ink(k.dim)),
            ("a", ink(k.blue).highlight(bold())),
            ("**", ink(k.dim)),
            (" b", ink(k.blue)),
            ("](c)", ink(k.dim)),
            ("*", ink(k.dim)),
            ("**", italic.highlight(ink(k.dim))),
            ("x", italic.highlight(bold())),
            ("**", italic.highlight(ink(k.dim))),
            ("*", ink(k.dim)),
        ]
        .map(|(t, s)| (t.to_string(), s))
        .to_vec();
        assert_eq!(drawn(&editor, cx), want);
        let field = editor.read_with(cx, |e, _| e.field().clone());
        let ranges: Vec<_> = field.read_with(cx, |f, _| f.decorations().iter().map(|d| d.range.clone()).collect());
        assert!(ranges.windows(2).all(|w| w[0].end <= w[1].start), "{ranges:?}");
    }

    #[gpui::test]
    fn nothing_is_styled_in_a_code_block(cx: &mut TestAppContext) {
        let (editor, cx) = rig(cx);
        load(&editor, cx, "**a**\n```\n**b** #t\n```\n**c**\n\n    **d**");
        assert_eq!(texts(&editor, cx), ["**", "a", "**", "**", "c", "**"]);
        // The fence closed or opened elsewhere styles lines that weren't edited.
        load(&editor, cx, "**a**\n**b**");
        assert_eq!(texts(&editor, cx).len(), 6);
        cx.update(|window, cx| editor.update(cx, |e, cx| e.replace(0..0, "```\n", window, cx)));
        cx.run_until_parked();
        assert_eq!(texts(&editor, cx).len(), 0);
    }

    #[gpui::test]
    fn a_line_being_composed_keeps_its_old_look(cx: &mut TestAppContext) {
        let (editor, cx) = rig(cx);
        load(&editor, cx, "**é** and **b**\n**c**");
        let field = editor.read_with(cx, |e, _| e.field().clone());
        let bold_at = |cx: &mut VisualTestContext| {
            drawn(&editor, cx).into_iter().filter(|(_, s)| s.font_weight.is_some()).map(|(t, _)| t).collect::<Vec<_>>()
        };
        assert_eq!(bold_at(cx), ["é", "b", "c"]);
        // Between the first word and the second, with marks of its own.
        field.update(cx, |f, cx| f.set_selected_range(7..7, cx));
        mark_text(cx, &field, "*に*");
        mark_text(cx, &field, "*にほ*");
        assert_eq!(bold_at(cx), ["é", "b", "c"], "each still on its word");
        assert_eq!(texts(&editor, cx).len(), 9, "and nothing for what is composed");
        // Another palette meanwhile: the other line takes it.
        let dark = Appearance { mode: notrino_core::ThemeMode::Dark, ..Appearance::default() };
        let was = drawn(&editor, cx);
        cx.update(|_, cx| crate::theme::install(cx, &dark, true));
        cx.run_until_parked();
        let now = drawn(&editor, cx);
        assert_eq!(bold_at(cx), ["é", "b", "c"]);
        assert_eq!(now[..6], was[..6], "the composed line's have the old colors");
        assert_ne!(now[6], was[6], "the second line's marks have the new");
        commit_text(cx, &field, "*日本*");
        assert_eq!(texts(&editor, cx), ["**", "é", "**", "*", "日本", "*", "**", "b", "**", "**", "c", "**"]);
        let all_new = |cx: &mut VisualTestContext| {
            let dim = cx.update(|_, cx| ink(cx.global::<ThemeGlobal>().tokens.dim));
            drawn(&editor, cx).iter().filter(|(t, _)| t == "**").all(|(_, s)| *s == dim)
        };
        assert!(all_new(cx), "committed, all in the new palette");
        mark_text(cx, &field, "に");
        cx.update(|_, cx| crate::theme::install(cx, &Appearance { mode: notrino_core::ThemeMode::Light, ..dark }, false));
        cx.run_until_parked();
        assert!(!all_new(cx));
        press(cx, "escape");
        assert!(all_new(cx), "canceled, too");
    }

    /// The library stretches a style over what replaces the text it is in: here every one, over all of it.
    #[gpui::test]
    fn a_text_replaced_by_the_same_text_keeps_its_styles(cx: &mut TestAppContext) {
        let (editor, cx) = rig(cx);
        let text = "plain **b** plain";
        load(&editor, cx, text);
        let was = drawn(&editor, cx);
        assert_eq!(was.len(), 3);
        for stroke in ["a", "c", "v"] {
            press(cx, &format!("secondary-{stroke}"));
        }
        assert_eq!((editor.read_with(cx, |e, cx| e.text(cx)).as_str(), drawn(&editor, cx)), (text, was.clone()), "pasted");
        load(&editor, cx, text);
        assert_eq!(drawn(&editor, cx), was, "loaded");
        cx.update(|window, cx| editor.update(cx, |e, cx| e.replace(0..text.len(), text, window, cx)));
        cx.run_until_parked();
        assert_eq!(drawn(&editor, cx), was, "put in by the editor");
    }

    /// A composition takes the styles of what it replaces with it. When it is taken back the text is as it was, and so
    /// are they.
    #[gpui::test]
    fn a_composition_taken_back_leaves_the_styles_as_they_were(cx: &mut TestAppContext) {
        let (editor, cx) = rig(cx);
        load(&editor, cx, "a **b** c");
        let field = editor.read_with(cx, |e, _| e.field().clone());
        let was = drawn(&editor, cx);
        field.update(cx, |f, cx| f.set_selected_range(2..7, cx));
        mark_text(cx, &field, "に");
        assert_eq!(drawn(&editor, cx), []);
        press(cx, "secondary-z");
        assert_eq!(editor.read_with(cx, |e, cx| e.text(cx)), "a **b** c");
        assert_eq!(drawn(&editor, cx), was);
    }

    #[gpui::test]
    fn a_theme_change_recolors_the_styles_and_makes_no_line_again(cx: &mut TestAppContext) {
        let (editor, cx) = rig(cx);
        load(&editor, cx, "**a** #work\n`b`");
        let made = editor.read_with(cx, |e, _| e.styler().made());
        assert_eq!(made, 2);
        let dark = Appearance { mode: notrino_core::ThemeMode::Dark, ..Appearance::default() };
        cx.update(|_, cx| crate::theme::install(cx, &dark, true));
        cx.run_until_parked();
        let k = cx.update(|_, cx| cx.global::<ThemeGlobal>().tokens);
        let found = drawn(&editor, cx);
        assert_eq!(found[0].1, ink(k.dim));
        assert_eq!(found[3], ("#work".into(), ink(tag_colors(&k).text[tag_hue("work")])));
        assert_eq!(editor.read_with(cx, |e, _| e.styler().made()), made);
    }

    #[test]
    fn the_look_at_launch_is_styled_unless_told() {
        assert_eq!([look_named(None), look_named(Some("styled")), look_named(Some("")), look_named(Some("plain"))], [
            Look::Styled,
            Look::Styled,
            Look::Styled,
            Look::Plain
        ]);
    }

    #[test]
    fn the_lines_of_a_range_are_whole() {
        let t = "ab\ncd\nef";
        assert_eq!([lines_of(t, &(0..1)), lines_of(t, &(3..4)), lines_of(t, &(4..7)), lines_of(t, &(8..8))], [0..2, 3..5, 3..8, 6..8]);
    }
}
