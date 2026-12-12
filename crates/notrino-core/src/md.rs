//! The one Markdown dialect Nōtrino parses: every `Parser` in core takes its options from here.

use std::ops::Range;

use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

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
}
