//! The one Markdown dialect Nōtrino parses: every `Parser` in core takes its options from here.

use std::cmp::Reverse;
use std::ops::Range;

use pulldown_cmark::{Event, LinkType, Options, Parser, Tag, TagEnd};

use crate::tags::tag_spans_in;

/// Math, tables, task lists, strikethrough, footnotes, and Obsidian's `[[wikilinks]]` (which arrive as
/// link events, and `![[embeds]]` as image events).
pub fn options() -> Options {
    Options::ENABLE_MATH
        | Options::ENABLE_TABLES
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_WIKILINKS
}

/// The byte ranges of `body`'s code blocks, fenced or indented, and, with `html`, of its HTML blocks too:
/// what they hold isn't Markdown, so no line in them is a marker or a picture. They are in document order
/// and disjoint (such a block holds no other block), as `in_blocks` needs.
pub fn code_blocks(body: &str, html: bool) -> Vec<Range<usize>> {
    Parser::new_ext(body, options())
        .into_offset_iter()
        .filter_map(|(ev, r)| match ev {
            Event::Start(Tag::CodeBlock(_)) => Some(r),
            Event::Start(Tag::HtmlBlock) if html => Some(r),
            _ => None,
        })
        .collect()
}

/// Whether byte `at` lies in one of `blocks`, as `code_blocks` gives them: since they are in order and
/// disjoint, only the last one starting at or before `at` can hold it.
pub(crate) fn in_blocks(blocks: &[Range<usize>], at: usize) -> bool {
    let i = blocks.partition_point(|b| b.start <= at);
    i > 0 && blocks[i - 1].contains(&at)
}

/// Byte ranges of the code in `markdown`, in order: each inline code span (backticks included) and each code block,
/// fenced or indented (an unclosed fence runs to the end).
pub fn code_ranges(markdown: &str) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut block_start = None;
    for (ev, range) in Parser::new_ext(markdown, options()).into_offset_iter() {
        match ev {
            Event::Code(_) => out.push(range),
            Event::Start(Tag::CodeBlock(_)) => block_start = Some(range.start),
            Event::End(TagEnd::CodeBlock) => {
                if let Some(start) = block_start.take() {
                    out.push(start..range.end);
                }
            }
            _ => {}
        }
    }
    out
}

/// An inline style of a note's source, for an editor that shows it styled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    Bold,
    Italic,
    Strike,
    Code,
    Link,
    Tag,
    /// The characters that make a style and aren't its text.
    Marker,
}

/// Bytes of a line that have `style` (`style_spans_line`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StyleSpan {
    pub range: Range<usize>,
    pub style: Style,
}

/// The inline styles of one line, as this dialect's parser reads it: byte ranges into it, none empty, sorted by start,
/// the wider first (`***x***` is Italic `**x**` with Bold `x` in it).
///
/// `Marker` covers each `**`, `*`, `_`, `~~` and run of backticks, and what surrounds a link's text: `[` and `](…)`,
/// a wikilink's `[[` or `[[note|` and `]]`, `<` and `>`. Nothing is styled inside inline code, math or an image. A mark
/// not closed on the line styles nothing, and neither do a line's own marks (`#`, `>`, a list marker, `[ ]`).
///
/// One line can't show whether it stands in a code block: ask `code_blocks`. Its indent is therefore left out, which
/// alone would make a nested list item code.
pub fn style_spans_line(line: &str) -> Vec<StyleSpan> {
    let text = line.trim_start_matches([' ', '\t']);
    let events: Vec<(Event, Range<usize>)> = Parser::new_ext(text, options()).into_offset_iter().collect();
    let inside = |r: &Range<usize>, marks: usize| r.start + marks..r.end - marks;
    let mut out: Vec<StyleSpan> = Vec::new();
    let mut images = 0usize;
    for (i, (ev, r)) in events.iter().enumerate() {
        match ev {
            Event::Start(Tag::Image { .. }) => images += 1,
            Event::End(TagEnd::Image) => images -= 1,
            _ => {}
        }
        if images > 0 {
            continue;
        }
        // The style, and its text within `r`: what is around it is marks.
        let (style, inner) = match ev {
            Event::Start(Tag::Strong) => (Style::Bold, inside(r, 2)),
            Event::Start(Tag::Emphasis) => (Style::Italic, inside(r, 1)),
            Event::Start(Tag::Strikethrough) => (Style::Strike, inside(r, run(&text[r.clone()], '~'))),
            Event::Code(_) => (Style::Code, inside(r, run(&text[r.clone()], '`'))),
            Event::Start(Tag::Link { link_type, .. }) => (Style::Link, link_text(text, *link_type, r, &events[i + 1..])),
            _ => continue,
        };
        let (open, close) = (r.start..inner.start, inner.end..r.end);
        let spans = [(open, Style::Marker), (inner, style), (close, Style::Marker)];
        out.extend(spans.into_iter().filter(|(r, _)| !r.is_empty()).map(|(range, style)| StyleSpan { range, style }));
    }
    if text.contains('#') {
        let tags = tag_spans_in(text, events.iter().map(|(e, r)| (e, r.clone())));
        out.extend(tags.into_iter().map(|t| StyleSpan { range: t.range, style: Style::Tag }));
    }
    let indent = line.len() - text.len();
    for s in &mut out {
        s.range = s.range.start + indent..s.range.end + indent;
    }
    out.sort_by_key(|s| (s.range.start, Reverse(s.range.end)));
    out
}

/// How many `mark`s `text` starts with, a byte each.
fn run(text: &str, mark: char) -> usize {
    text.len() - text.trim_start_matches(mark).len()
}

/// The place in `text` of what the link at `whole` shows. `after` are the events after its start.
fn link_text(text: &str, kind: LinkType, whole: &Range<usize>, after: &[(Event, Range<usize>)]) -> Range<usize> {
    match kind {
        LinkType::Autolink | LinkType::Email => whole.start + 1..whole.end - 1,
        LinkType::WikiLink { has_pothole } => {
            let bar = if has_pothole { text[whole.clone()].find('|') } else { None };
            whole.start + bar.map_or(2, |i| i + 1)..whole.end - 2
        }
        // It ends at the first `]` past what is in it: its text, its target and its title may hold others.
        _ => {
            let start = whole.start + 1;
            let read = after.iter().take_while(|(_, r)| r != whole).map(|(_, r)| r.end).max().unwrap_or(start);
            start..text[read..whole.end].find(']').map_or(read, |i| read + i)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pulldown_cmark::{Event, LinkType, Parser, Tag};

    #[test]
    fn code_ranges_cover_spans_and_blocks() {
        let md = "a `b` c\n\n```\nd\n```\n\n    e\n";
        let r = code_ranges(md);
        assert_eq!(r.len(), 3);
        assert!(md[r[0].clone()].contains("`b`"));
        assert!(md[r[1].clone()].contains('d'));
        assert!(md[r[2].clone()].contains('e'));
        for c in &r {
            let s = &md[c.clone()];
            assert!(!s.contains('a') && !s.contains('c'), "{s:?}");
        }
    }

    #[test]
    fn an_unclosed_fence_runs_to_the_end() {
        let md = "x\n\n```\ny z";
        let r = code_ranges(md);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].end, md.len());
        assert!(md[r[0].clone()].contains("y z"));
    }

    #[test]
    fn wikilinks_parse_as_links_and_embeds_as_images() {
        let evs: Vec<Event> = Parser::new_ext("[[A|b]] ![[c.png]]", options()).collect();
        assert!(evs.iter().any(|e| matches!(e,
            Event::Start(Tag::Link { link_type: LinkType::WikiLink { has_pothole: true }, dest_url, .. })
                if &**dest_url == "A")));
        assert!(evs.iter().any(|e| matches!(e,
            Event::Start(Tag::Image { link_type: LinkType::WikiLink { .. }, dest_url, .. })
                if &**dest_url == "c.png")));
    }

    #[test]
    fn code_blocks_are_fences_and_indents_and_html_blocks_on_request() {
        let body = "a\n\n```\nf\n```\n\n    i\n\n<div>\nh\n</div>\n";
        let held = |html| code_blocks(body, html).iter().map(|r| body[r.clone()].trim().to_string()).collect::<Vec<_>>();
        assert_eq!(held(false), ["```\nf\n```", "i"]);
        assert_eq!(held(true), ["```\nf\n```", "i", "<div>\nh\n</div>"]);
    }

    #[test]
    fn in_blocks_agrees_with_a_scan_of_every_block() {
        let body = "a\n\n```\nf\n```\n\n    i\n\n<div>\nh\n</div>\n- x\n\n  ```\n  g\n  ```\n\n> ```\n> q\n> ```\n\n\
                    > - y\n>\n>       j\n\n<!-- c -->\n~~~\nunclosed";
        for html in [false, true] {
            let blocks = code_blocks(body, html);
            assert!(blocks.windows(2).all(|w| w[0].end <= w[1].start), "{blocks:?}");
            for at in 0..=body.len() {
                assert_eq!(in_blocks(&blocks, at), blocks.iter().any(|b| b.contains(&at)), "{at} {html}");
            }
        }
        assert!(!in_blocks(&[], 0));
    }

    /// `line`'s spans, each with its text.
    fn styled(line: &str) -> Vec<(Style, &str)> {
        style_spans_line(line).into_iter().map(|s| (s.style, &line[s.range])).collect()
    }

    #[test]
    fn bold_italic_strike_code_link_and_tag_are_found_with_their_marks() {
        use Style::*;
        assert_eq!(
            styled("a **b** *c* ~~d~~ `e` [f](g) #h"),
            [
                (Marker, "**"),
                (Bold, "b"),
                (Marker, "**"),
                (Marker, "*"),
                (Italic, "c"),
                (Marker, "*"),
                (Marker, "~~"),
                (Strike, "d"),
                (Marker, "~~"),
                (Marker, "`"),
                (Code, "e"),
                (Marker, "`"),
                (Marker, "["),
                (Link, "f"),
                (Marker, "](g)"),
                (Tag, "#h"),
            ]
        );
        assert_eq!(styled("`**x**`"), [(Marker, "`"), (Code, "**x**"), (Marker, "`")], "nothing is styled inside code");
        assert_eq!(styled("``a`b #c``"), [(Marker, "``"), (Code, "a`b #c"), (Marker, "``")]);
        assert_eq!(styled("__b__ _c_ ~d~").iter().filter(|s| s.0 != Marker).collect::<Vec<_>>(), [&(Bold, "b"), &(Italic, "c"), &(Strike, "d")]);
    }

    #[test]
    fn an_unclosed_mark_styles_nothing() {
        for line in ["a **b", "*", "[f](", "`e", "", "~~d", "_", "[[n", "a ~~~b~~~"] {
            assert_eq!(styled(line), [], "{line:?}");
        }
    }

    #[test]
    fn a_mark_that_is_text_to_the_parser_styles_nothing() {
        for line in ["snake_case_word", "2 * 3 * 4", r"\*a\* \`b\`", "$a_b_c$ $*d*$", "a#b #12", "![**a**](b.png)", "![[c.png]]"] {
            assert_eq!(styled(line), [], "{line:?}");
        }
    }

    #[test]
    fn a_lines_own_marks_style_nothing_and_its_text_is_styled() {
        use Style::*;
        for line in ["# h", "## ", "- a", "- [ ] a", "- [x] ", "- [ ] ", "12. a", "> q", "---", "***", "```rust", "~~~"] {
            assert_eq!(styled(line), [], "{line:?}");
        }
        let b = [(Marker, "**"), (Bold, "b"), (Marker, "**")];
        for line in ["# **b**", "- **b**", "- [ ] **b**", "12) **b**", "> - **b**", "      - **b**", "\t\t**b**"] {
            assert_eq!(styled(line), b, "{line:?}");
        }
    }

    #[test]
    fn styles_nest() {
        use Style::*;
        assert_eq!(
            styled("***x***"),
            [(Marker, "*"), (Italic, "**x**"), (Marker, "**"), (Bold, "x"), (Marker, "**"), (Marker, "*")]
        );
        assert_eq!(
            styled("[**a** #b](c)"),
            [(Marker, "["), (Link, "**a** #b"), (Marker, "**"), (Bold, "a"), (Marker, "**"), (Marker, "](c)")],
            "no tag in a link"
        );
    }

    #[test]
    fn a_links_marks_are_what_surrounds_its_text() {
        use Style::*;
        assert_eq!(styled("[[n]]"), [(Marker, "[["), (Link, "n"), (Marker, "]]")]);
        assert_eq!(styled("[[n#h|a b]]"), [(Marker, "[[n#h|"), (Link, "a b"), (Marker, "]]")]);
        assert_eq!(styled(r#"[\*a\]](<b](c> "t]")"#), [(Marker, "["), (Link, r"\*a\]"), (Marker, r#"](<b](c> "t]")"#)]);
        assert_eq!(styled("[![a](b)](c)"), [(Marker, "["), (Link, "![a](b)"), (Marker, "](c)")]);
        assert_eq!(styled("[](c)"), [(Marker, "["), (Marker, "](c)")]);
        assert_eq!(styled("<https://a.b>"), [(Marker, "<"), (Link, "https://a.b"), (Marker, ">")]);
    }

    /// Every line of up to four of these pieces: no panic, every span sorted and on character boundaries, and every
    /// marker nothing but marks, or a link's, which hold its target.
    #[test]
    fn no_line_breaks_the_spans() {
        const PIECES: [&str; 13] = ["*", "**", "_", "~", "`", "[", "]", "(", ")", "|", "\\", "é ", "#a"];
        fn walk(line: &mut String, left: usize) {
            let spans = style_spans_line(line);
            assert!(spans.windows(2).all(|w| w[0].range.start <= w[1].range.start), "{line:?} {spans:?}");
            for s in &spans {
                let text = line.get(s.range.clone()).unwrap_or_else(|| panic!("{line:?} {s:?}"));
                assert!(!text.is_empty(), "{line:?} {s:?}");
                if s.style == Style::Marker {
                    let marks = |of: &[char]| text.chars().all(|c| of.contains(&c));
                    let link = text.starts_with('[') || (text.starts_with(']') && text.ends_with([')', ']']));
                    assert!(marks(&['*']) || marks(&['_']) || marks(&['~']) || marks(&['`']) || link, "{line:?} {s:?}");
                }
            }
            if left > 0 {
                for p in PIECES {
                    let len = line.len();
                    line.push_str(p);
                    walk(line, left - 1);
                    line.truncate(len);
                }
            }
        }
        walk(&mut String::new(), 4);
    }
}
