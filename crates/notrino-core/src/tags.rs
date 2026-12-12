use std::borrow::Borrow;
use std::ops::Range;

use pulldown_cmark::{Event, Parser, Tag as MdTag, TagEnd};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tag {
    pub display: String,
    pub key: String,
}

/// One inline tag where it is written: `range` covers the `#` and the tag in the source, `display` is
/// the tag as written (no `#`), `key` it lowercased.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagSpan {
    pub range: Range<usize>,
    pub display: String,
    pub key: String,
}

/// The note's inline tags, once each by key, the first spelling kept (`tag_spans`).
pub fn extract_tags(markdown: &str) -> Vec<Tag> {
    let mut out: Vec<Tag> = Vec::new();
    for s in tag_spans(markdown) {
        if !out.iter().any(|t| t.key == s.key) {
            out.push(Tag { display: s.display, key: s.key });
        }
    }
    out
}

/// Every inline tag in `markdown`, in order, repeats kept: text outside code, links, images and math,
/// after a space, an opening bracket or punctuation that may start a tag (`scan`). A `#` the source
/// escapes (`\#hobby`) is text, as is a tag the source writes with an escape or an entity in it
/// (`#a\_b`, `#a&#x41;`): only a tag written as `#` and its text has a place to edit.
pub fn tag_spans(markdown: &str) -> Vec<TagSpan> {
    tag_spans_in(markdown, Parser::new_ext(markdown, crate::md::options()).into_offset_iter())
}

/// `tag_spans` from `events`, `markdown`'s own parse with offsets, for a caller that has them already.
pub(crate) fn tag_spans_in<'a, E: Borrow<Event<'a>>>(
    markdown: &str,
    events: impl IntoIterator<Item = (E, Range<usize>)>,
) -> Vec<TagSpan> {
    let mut out: Vec<TagSpan> = Vec::new();
    let mut skip_depth = 0usize; // inside CodeBlock / Link / Image
    // pulldown-cmark splits text at punctuation, so coalesce adjacent Text events.
    let mut run = Run::default();
    for (ev, src) in events {
        match ev.borrow() {
            Event::Text(t) if skip_depth == 0 => run.push(markdown, t, src),
            Event::Start(MdTag::CodeBlock(_) | MdTag::Link { .. } | MdTag::Image { .. }) => {
                run.flush(markdown, &mut out);
                skip_depth += 1;
            }
            Event::End(TagEnd::CodeBlock | TagEnd::Link | TagEnd::Image) => {
                run.flush(markdown, &mut out);
                skip_depth = skip_depth.saturating_sub(1);
            }
            _ => run.flush(markdown, &mut out),
        }
    }
    run.flush(markdown, &mut out);
    out
}

/// Adjacent Text events as one text, and where each piece of it is in the source: its range in
/// `text`, and its start in the source when the source holds it verbatim (not an entity).
#[derive(Default)]
struct Run {
    text: String,
    pieces: Vec<(Range<usize>, Option<usize>)>,
}

impl Run {
    fn push(&mut self, markdown: &str, t: &str, src: Range<usize>) {
        let at = self.text.len();
        self.text.push_str(t);
        let verbatim = markdown.get(src.clone()) == Some(t);
        self.pieces.push((at..self.text.len(), verbatim.then_some(src.start)));
    }

    /// Scans the run for tags, keeps those written as `#` and their text (see `tag_spans`), and empties it.
    fn flush(&mut self, markdown: &str, out: &mut Vec<TagSpan>) {
        // The source offset of byte `at` of the text, when its piece is verbatim.
        let source = |at: usize| {
            let i = self.pieces.partition_point(|(t, _)| t.start <= at).checked_sub(1)?;
            let (t, start) = &self.pieces[i];
            Some((*start)? + (at - t.start))
        };
        // A run with no `#` has no tag to scan for.
        let tags = if self.text.contains('#') { scan(&self.text) } else { Vec::new() };
        for r in tags {
            let (Some(start), Some(last)) = (source(r.start), source(r.end - 1)) else { continue };
            let written = &self.text[r.clone()];
            if markdown.get(start..last + 1) == Some(written) && !markdown[..start].ends_with('\\') {
                let display = written[1..].to_string();
                out.push(TagSpan { range: start..last + 1, key: display.to_lowercase(), display });
            }
        }
        self.text.clear();
        self.pieces.clear();
    }
}

pub(crate) fn is_tag_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '-' | '/')
}

/// Obsidian's rule: a tag needs at least one character that is not an ASCII digit (`#2026` is not a
/// tag; `#1a`, `#1_` and `#2026/q3` are).
pub(crate) fn has_non_digit(body: &str) -> bool {
    body.chars().any(|c| !c.is_ascii_digit())
}

/// Whether `name` (no `#`) is a tag a rename or an add may write: tag characters only, one that isn't a
/// digit (`has_non_digit`), no empty part before, between or after its `/`s, and no `-` at the end
/// (the reader drops it), so `#name` reads back as `name`, whole.
pub fn valid_tag_name(name: &str) -> bool {
    name.chars().all(is_tag_char) && has_non_digit(name) && name.split('/').all(|p| !p.is_empty()) && !name.ends_with('-')
}

/// `tag` with the tag `old` (a key) renamed `new`, when `tag` is `old` or under it (`tag_matches`): its
/// first parts, as many as `old` has, become `new`, and the rest keep their spelling (`HOBBY/SOUP` with
/// `hobby` renamed `art` is `art/SOUP`). Parts, not bytes: lowercasing can change a tag's length.
pub(crate) fn rename_tag(tag: &str, old: &str, new: &str) -> Option<String> {
    if !tag_matches(old, &tag.to_lowercase()) {
        return None;
    }
    let rest = tag.split('/').skip(old.split('/').count());
    Some(std::iter::once(new).chain(rest).collect::<Vec<_>>().join("/"))
}

/// The byte ranges in `text` of its tags, each the `#` and the tag (a trailing `/` or `-` left out).
fn scan(text: &str) -> Vec<Range<usize>> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let byte = |k: usize| chars.get(k).map_or(text.len(), |&(b, _)| b);
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].1 == '#' {
            let ok_prev = i == 0
                || chars[i - 1].1.is_whitespace()
                || matches!(chars[i - 1].1, '(' | '[' | '{' | ',' | ';' | ':' | '"' | '\'');
            if ok_prev {
                let mut j = i + 1;
                while j < chars.len() && is_tag_char(chars[j].1) {
                    j += 1;
                }
                let hash = chars[i].0;
                let body = text[hash + 1..byte(j)].trim_end_matches(['/', '-']);
                if has_non_digit(body) {
                    out.push(hash..hash + 1 + body.len());
                }
                i = j;
                continue;
            }
        }
        i += 1;
    }
    out
}

pub fn tag_matches(filter_key: &str, tag_key: &str) -> bool {
    tag_key == filter_key
        || tag_key
            .strip_prefix(filter_key)
            .is_some_and(|rest| rest.starts_with('/'))
}

pub fn merge_front_matter_tags(
    old_fm: &[String],
    old_inline: &[String],
    new_inline: &[String],
) -> Vec<String> {
    let has = |list: &[String], t: &str| list.iter().any(|x| x.to_lowercase() == t.to_lowercase());
    let mut out: Vec<String> = Vec::new();
    for t in new_inline {
        if !has(&out, t) {
            out.push(t.clone());
        }
    }
    for t in old_fm {
        if !has(old_inline, t) && !has(&out, t) {
            out.push(t.clone());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn disp(md: &str) -> Vec<String> {
        extract_tags(md).into_iter().map(|t| t.display).collect()
    }

    const EXTRACTION_CASES: &[(&str, &[&str])] = &[
        ("Try basil #sailing and #soup.", &["sailing", "soup"]),
        ("#12 is a number", &[]),
        ("# Heading\n## Sub", &[]),
        ("`#code` and\n```\n#block\n```", &[]),
        ("see https://x.com/#frag and <https://y.com/#a>", &[]),
        ("[label](#anchor)", &[]),
        ("(#paren) [#br] {#cu}", &["paren", "br", "cu"]),
        ("a#b", &[]),
        ("#soup, #a-b_c. #tag/", &["soup", "a-b_c", "tag"]),
        ("#Sailing then #sailing", &["Sailing"]),
        ("#project/notrino", &["project/notrino"]),
        ("#café", &["café"]),
        ("$#x$ and $$\n#y\n$$", &[]),
    ];

    #[test]
    fn extraction_cases() {
        for (input, expected) in EXTRACTION_CASES {
            assert_eq!(disp(input), *expected, "input: {input:?}");
        }
    }

    #[test]
    fn tag_spans_agree_with_extract_tags() {
        let inputs = EXTRACTION_CASES.iter().map(|(md, _)| *md).chain(["#Café/Été after 🎉 #b", "- #a\n  #b, *#c* | x\\\\#y"]);
        for md in inputs {
            let spans = tag_spans(md);
            for s in &spans {
                assert_eq!(md[s.range.clone()], format!("#{}", s.display), "{md:?}");
            }
            let mut keys: Vec<String> = Vec::new();
            for s in spans {
                if !keys.contains(&s.key) {
                    keys.push(s.key)
                }
            }
            assert_eq!(keys, extract_tags(md).into_iter().map(|t| t.key).collect::<Vec<_>>(), "{md:?}");
        }
        let all: Vec<String> = tag_spans("#a then #A and #a/b").into_iter().map(|s| s.display).collect();
        assert_eq!(all, ["a", "A", "a/b"], "every tag, in order, not deduped");
    }

    #[test]
    fn an_escape_or_an_entity_in_a_tag_makes_it_text() {
        let md = "\\#hobby #a\\_b &#35;c #d&#x41;e x \\#f #ok";
        let spans = tag_spans(md);
        assert_eq!(spans.iter().map(|s| &md[s.range.clone()]).collect::<Vec<_>>(), ["#ok"]);
        assert_eq!(disp(md), ["ok"]);
    }

    #[test]
    fn valid_tag_names() {
        for (name, ok) in [
            ("hobby", true),
            ("2026/q3", true),
            ("café", true),
            ("2026", false),
            ("a b", false),
            ("/a", false),
            ("a/", false),
            ("a-", false),
            ("a//b", false),
            ("", false),
            ("#a", false),
        ] {
            assert_eq!(valid_tag_name(name), ok, "{name:?}");
        }
    }

    #[test]
    fn a_rename_replaces_the_parts_old_has_and_keeps_the_rest() {
        assert_eq!(rename_tag("HOBBY", "hobby", "ART").as_deref(), Some("ART"));
        assert_eq!(rename_tag("hobby/SOUP/x", "hobby", "a/b").as_deref(), Some("a/b/SOUP/x"));
        assert_eq!(rename_tag("Café/Été", "café", "coffee").as_deref(), Some("coffee/Été"));
        assert_eq!(rename_tag("\u{130}x/Été", "i\u{307}x", "y").as_deref(), Some("y/Été"), "lowercasing changes the length");
        assert_eq!(rename_tag("hobbyx", "hobby", "art"), None);
        assert_eq!(rename_tag("other/hobby", "hobby", "art"), None);
    }

    #[test]
    fn a_tag_needs_one_character_that_is_not_a_digit() {
        let keys: Vec<String> = extract_tags("#1 #2026 #1a #1_ #a #2026/q3 #-").into_iter().map(|t| t.key).collect();
        assert_eq!(keys, ["1a", "1_", "a", "2026/q3"]);
    }

    #[test]
    fn tags_inside_wikilinks_are_not_tags() {
        let keys: Vec<String> = extract_tags("[[note#heading]] [[a|#b]] #real").into_iter().map(|t| t.key).collect();
        assert_eq!(keys, ["real"]);
    }

    #[test]
    fn key_is_lowercase() {
        let t = extract_tags("#Sailing");
        assert_eq!(t[0].key, "sailing");
    }

    #[test]
    fn matching() {
        assert!(tag_matches("project", "project/notrino"));
        assert!(!tag_matches("proj", "project"));
        assert!(tag_matches("project", "project"));
    }

    #[test]
    fn merge() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(
            merge_front_matter_tags(&s(&["a", "ext"]), &s(&["a"]), &s(&["b"])),
            s(&["b", "ext"])
        );
    }
}
