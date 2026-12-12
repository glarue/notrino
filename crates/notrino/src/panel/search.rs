//! Pure search helpers: snippet marker splitting, the hint line, `#tag` and `app:` / `project:` popup matching and
//! their query edits, and the tag pills' query edit.
use notrino_core::index::parse_query;

use crate::service::TagCountDto;

/// The dim line under the panel's empty search field: what a query can hold besides words.
pub const SEARCH_HINT: &str = "#tag  app:  project:  on:today  has:picture  is:untagged  -word  \"a phrase\"";

/// Splits an FTS snippet on `\u{2}` (hit start) and `\u{3}` (hit end). Empty parts are dropped. Every run of
/// whitespace or control chars (newlines, tabs, CRLF) becomes one space, collapsed across part boundaries too
/// (a row is one line), so a break between words never glues them together and never leaves a double space.
pub fn snippet_parts(s: &str) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut hit = false;
    let mut prev_space = true; // also drops a leading break
    for c in s.chars() {
        if c == '\u{2}' || c == '\u{3}' {
            if !cur.is_empty() {
                out.push((std::mem::take(&mut cur), hit));
            }
            hit = c == '\u{2}';
        } else if c.is_whitespace() || c.is_control() {
            if !prev_space {
                cur.push(' ');
                prev_space = true;
            }
        } else {
            cur.push(c);
            prev_space = false;
        }
    }
    if !cur.is_empty() {
        out.push((cur, hit));
    }
    out
}

/// One char, folded the way FTS5's `unicode61 remove_diacritics 2` matches: lowercase, common Latin diacritics
/// removed. Always one char out per char in, so folded and original offsets line up.
fn fold_char(c: char) -> char {
    let l = c.to_lowercase().next().unwrap_or(c);
    const MAP: [(&str, char); 14] = [
        ("àáâãäåāăą", 'a'),
        ("çćĉċč", 'c'),
        ("ďđ", 'd'),
        ("èéêëēĕėęě", 'e'),
        ("ĝğġģ", 'g'),
        ("ìíîïĩīĭįı", 'i'),
        ("ñńņňŉ", 'n'),
        ("òóôõöøōŏő", 'o'),
        ("ŕŗř", 'r'),
        ("śŝşš", 's'),
        ("ţťŧ", 't'),
        ("ùúûüũūŭůűų", 'u'),
        ("ýÿŷ", 'y'),
        ("źżž", 'z'),
    ];
    MAP.iter().find(|(set, _)| set.contains(l)).map_or(l, |&(_, base)| base)
}

fn fold(s: &str) -> Vec<char> {
    s.chars().map(fold_char).collect()
}

/// The index treats every query term as a prefix, so FTS5 marks the whole matched word. This narrows each hit
/// run to the leading chars matched by the longest word term (notrino-core's `parse_query`: its word terms and each
/// phrase's words, as `Query::fts` searches them, `*` dropped; operators, tags and exclusions are no terms), compared
/// folded (case and diacritics, as the `unicode61 remove_diacritics 2` tokenizer does). The rest of the run becomes
/// plain, merged with a neighboring plain part. A run no term starts is kept whole, and so is one that starts with
/// `#`: the index marked a whole tag (full-text search never marks a `#`).
pub fn narrow_hits(parts: Vec<(String, bool)>, query: &str) -> Vec<(String, bool)> {
    let q = parse_query(query);
    let terms: Vec<Vec<char>> = q
        .terms
        .iter()
        .map(String::as_str)
        .chain(q.phrases.iter().flat_map(|p| p.words.split_whitespace()))
        .map(|t| t.replace('*', ""))
        .filter(|t| !t.is_empty())
        .map(|t| fold(&t))
        .collect();
    let mut out: Vec<(String, bool)> = Vec::new();
    let mut push = |text: String, hit: bool| {
        if text.is_empty() {
            return;
        }
        match out.last_mut() {
            Some((t, h)) if *h == hit => t.push_str(&text),
            _ => out.push((text, hit)),
        }
    };
    for (text, hit) in parts {
        if !hit {
            push(text, false);
            continue;
        }
        if text.starts_with('#') {
            push(text, true);
            continue;
        }
        let folded = fold(&text);
        let n = terms.iter().filter(|t| folded.starts_with(t)).map(|t| t.len()).max().unwrap_or(folded.len());
        let split = text.char_indices().nth(n).map_or(text.len(), |(i, _)| i);
        push(text[..split].to_string(), true);
        push(text[split..].to_string(), false);
    }
    out
}

/// A row's tags as pills: those in `hits` first, then the rest, each group in `tags` order; `true` marks a matched one.
pub fn hit_pills(tags: &[String], hits: &[String]) -> Vec<(String, bool)> {
    let (matched, rest): (Vec<_>, Vec<_>) = tags.iter().partition(|t| hits.contains(t));
    matched.into_iter().map(|t| (t.clone(), true)).chain(rest.into_iter().map(|t| (t.clone(), false))).collect()
}

fn is_tag_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '/' | '-')
}

/// If the text before byte offset `caret` ends in `#name`, returns (byte offset of `#`, name).
pub fn tag_query(text: &str, caret: usize) -> Option<(usize, String)> {
    let before = text.get(..caret)?;
    let name_start = before.char_indices().rev().take_while(|(_, c)| is_tag_char(*c)).last()?.0;
    let hash = before[..name_start].strip_suffix('#')?;
    Some((hash.len(), before[name_start..].to_string()))
}

/// `tag_query` for the search bar: kept only when the `#` starts a whitespace-separated term (a `#` inside a word
/// is not a tag filter).
pub fn search_tag_query(text: &str, caret: usize) -> Option<(usize, String)> {
    tag_query(text, caret).filter(|&(hash, _)| text[..hash].chars().next_back().is_none_or(char::is_whitespace))
}

/// Replaces `q[hash..caret]` with `#display` and one space, unless whitespace already follows the caret. Returns the
/// new query and the caret's byte offset after that space, so the tag reads as complete (exact).
/// Precondition: `hash <= caret`, both char boundaries in `q`, as a `search_tag_query` hit guarantees.
pub fn accept_tag_in_query(q: &str, hash: usize, caret: usize, display: &str) -> (String, usize) {
    put_term(q, hash, caret, &format!("#{display}"))
}

/// Replaces `q[start..caret]` with `term` and one space, unless whitespace already follows the caret. Returns the new
/// query and the caret's byte offset after that space.
fn put_term(q: &str, start: usize, caret: usize, term: &str) -> (String, usize) {
    let rest = &q[caret..];
    let (space, rest) = match rest.chars().next() {
        Some(c) if c.is_whitespace() => rest.split_at(c.len_utf8()),
        _ => (" ", rest),
    };
    let head = format!("{}{term}{space}", &q[..start]);
    let caret = head.len();
    (head + rest, caret)
}

/// The operators that complete a name in the search bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NameOp {
    App,
    Project,
}

impl NameOp {
    /// Its name, as written before the colon.
    pub fn word(self) -> &'static str {
        match self {
            NameOp::App => "app",
            NameOp::Project => "project",
        }
    }

    /// The operator `term` starts with (`app:` / `project:`, in any case), and that prefix's length, its colon included.
    fn starting(term: &str) -> Option<(NameOp, usize)> {
        [NameOp::App, NameOp::Project].into_iter().find_map(|op| {
            let w = op.word();
            let named = term.get(..w.len()).is_some_and(|h| h.eq_ignore_ascii_case(w)) && term[w.len()..].starts_with(':');
            named.then_some((op, w.len() + 1))
        })
    }
}

/// The `app:` / `project:` term the caret is in: its operator, the byte its term starts at, and what is typed after
/// the colon (an opening `"` left out). The text before the caret splits into terms as `parse_query` splits a query:
/// on whitespace outside quotes, a `"` opening a quote only at a term's start, right after a `-` there, or right after
/// `app:` / `project:` there, and running to the next `"`, which ends its term, or to the caret. Only the last term counts, and only when
/// it starts with `app:` or `project:` in any case and the caret is past the colon; a closed quote before the caret
/// ends it (`None`).
pub fn search_name_query(text: &str, caret: usize) -> Option<(NameOp, usize, String)> {
    let before = text.get(..caret)?;
    let mut start = before.len() - before.trim_start().len();
    loop {
        let rest = &before[start..];
        if rest.is_empty() {
            return None; // whitespace before the caret: no term there
        }
        let op = NameOp::starting(rest);
        let open = match op {
            Some((_, n)) if rest[n..].starts_with('"') => Some(n + 1),
            _ if rest.starts_with("-\"") => Some(2),
            _ => rest.starts_with('"').then_some(1),
        };
        let (end, closed) = match open {
            Some(open) => rest[open..].find('"').map_or((rest.len(), false), |i| (open + i + 1, true)),
            None => (rest.find(char::is_whitespace).unwrap_or(rest.len()), false),
        };
        if end == rest.len() {
            let (op, n) = op.filter(|_| !closed)?;
            let typed = &rest[n..];
            return Some((op, start, typed.strip_prefix('"').unwrap_or(typed).to_string()));
        }
        let next = &before[start + end..];
        start += end + next.len() - next.trim_start().len();
    }
}

/// `q[start..caret]` replaced by `app:Name` (`app:"Two Words"` when the name has whitespace) and one space, unless
/// whitespace already follows the caret. The new query and the caret's byte offset after that space. A `"` can't be
/// written in a name, so the name is cut at its first one (it still matches by contains).
/// Precondition: `start <= caret`, both char boundaries in `q`, as a `search_name_query` hit guarantees.
pub fn accept_name_in_query(q: &str, start: usize, caret: usize, op: NameOp, name: &str) -> (String, usize) {
    let name = name.split('"').next().unwrap_or_default();
    let value = if name.contains(char::is_whitespace) { format!("\"{name}\"") } else { name.to_string() };
    put_term(q, start, caret, &format!("{}:{value}", op.word()))
}

/// The `(name, detail)` rows whose name contains `typed`, case-insensitively, in the given order, at most `max`.
pub fn match_names(names: &[(String, String)], typed: &str, max: usize) -> Vec<(String, String)> {
    let t = typed.to_lowercase();
    names.iter().filter(|(n, _)| n.to_lowercase().contains(&t)).take(max).cloned().collect()
}

/// A ⌘-click on a tag pill: ` #display ` after the trimmed query (`#display ` when it is blank). A query that already
/// has the tag as a complete term comes back unchanged; one that ends in it as the partial term gets one space, so
/// the tag is complete (exact) and never doubled.
pub fn add_tag_to_query(q: &str, display: &str) -> String {
    let key = display.to_lowercase();
    if let Some(t) = parse_query(q).tags.into_iter().find(|t| t.key == key) {
        return if t.complete { q.to_string() } else { format!("{q} ") };
    }
    match q.trim() {
        "" => format!("#{display} "),
        head => format!("{head} #{display} "),
    }
}

/// Case-insensitive prefix match on `key`, backend order, at most `max`.
pub fn match_tags(tags: &[TagCountDto], typed: &str, max: usize) -> Vec<TagCountDto> {
    let t = typed.to_lowercase();
    tags.iter().filter(|x| x.key.to_lowercase().starts_with(&t)).take(max).cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hit_pills_put_matches_first() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(
            hit_pills(&s(&["a", "work", "x"]), &s(&["x", "work"])),
            [("work".to_string(), true), ("x".to_string(), true), ("a".to_string(), false)]
        );
        assert_eq!(hit_pills(&s(&["a"]), &[]), [("a".to_string(), false)]);
    }

    #[test]
    fn narrow_hits_keeps_a_tag_whole() {
        assert_eq!(narrow_hits(vec![("#workshop".into(), true), (" b".into(), false)], "#wo"), vec![("#workshop".to_string(), true), (" b".to_string(), false)]);
        assert_eq!(narrow_hits(vec![("working".into(), true)], "wo"), vec![("wo".to_string(), true), ("rking".to_string(), false)]);
    }

    fn tag(key: &str, count: u32) -> TagCountDto {
        TagCountDto { display: key.to_string(), key: key.to_string(), count }
    }

    #[test]
    fn snippet_parts_splits_hits() {
        assert_eq!(
            snippet_parts("a \u{2}b\u{3} c"),
            vec![("a ".to_string(), false), ("b".to_string(), true), (" c".to_string(), false)]
        );
    }

    #[test]
    fn snippet_parts_collapses_line_breaks_and_tabs() {
        assert_eq!(snippet_parts("a\nb"), vec![p("a b", false)]);
        assert_eq!(snippet_parts("a\r\nb\t\tc"), vec![p("a b c", false)]);
        assert_eq!(snippet_parts("a\u{0}\u{b}b"), vec![p("a b", false)]);
    }

    #[test]
    fn snippet_parts_collapse_across_part_boundaries_without_gluing() {
        // the break sits at the end of a plain part and the start of the hit: one space survives, words stay apart
        assert_eq!(snippet_parts("one\n\u{2}two\u{3}\nthree"), vec![p("one ", false), p("two", true), p(" three", false)]);
        assert_eq!(snippet_parts("one \u{2}\ntwo\u{3}"), vec![p("one ", false), p("two", true)]);
        // a part that is only a break keeps its one space
        assert_eq!(snippet_parts("a\u{2}b\u{3}\n\u{2}c\u{3}"), vec![p("a", false), p("b", true), p(" ", false), p("c", true)]);
    }

    #[test]
    fn snippet_parts_tolerates_dangling() {
        assert_eq!(snippet_parts("x\u{2}y"), vec![("x".to_string(), false), ("y".to_string(), true)]);
    }

    #[test]
    fn tag_query_needs_a_char() {
        assert_eq!(tag_query("hi #", 4), None);
        assert_eq!(tag_query("hi #wo", 6), Some((3, "wo".into())));
        assert_eq!(tag_query("a#b", 3), Some((1, "b".into())));
        assert_eq!(tag_query("#wo x", 5), None);
    }

    #[test]
    fn search_tag_query_needs_a_term_start() {
        assert_eq!(search_tag_query("#wo", 3), Some((0, "wo".into())));
        assert_eq!(search_tag_query("x #wo", 5), Some((2, "wo".into())));
        assert_eq!(search_tag_query("a#b", 3), None);
        assert_eq!(search_tag_query("#", 1), None);
    }

    #[test]
    fn accept_tag_in_query_adds_one_space() {
        assert_eq!(accept_tag_in_query("#wo", 0, 3, "work"), ("#work ".into(), 6));
        assert_eq!(accept_tag_in_query("x #wo lunch", 2, 5, "work"), ("x #work lunch".into(), 8));
        assert_eq!(accept_tag_in_query("#ca", 0, 3, "Café"), ("#Café ".into(), 7));
    }

    #[test]
    fn add_tag_to_query_appends_once() {
        assert_eq!(add_tag_to_query("", "work"), "#work ");
        assert_eq!(add_tag_to_query("lunch", "work"), "lunch #work ");
        assert_eq!(add_tag_to_query("lunch #home ", "work"), "lunch #home #work ");
        assert_eq!(add_tag_to_query("#work lunch", "Work"), "#work lunch");
        assert_eq!(add_tag_to_query("#wo", "work"), "#wo #work ");
        assert_eq!(add_tag_to_query("lunch #Work", "work"), "lunch #Work ");
    }

    #[test]
    fn match_tags_prefix_case_insensitive() {
        let tags = [tag("work", 2), tag("home", 1), tag("wine", 1)];
        let m = match_tags(&tags, "W", 8);
        assert_eq!(m.iter().map(|t| t.key.as_str()).collect::<Vec<_>>(), ["work", "wine"]);
        assert_eq!(match_tags(&tags, "w", 1).len(), 1);
    }

    fn p(t: &str, h: bool) -> (String, bool) {
        (t.to_string(), h)
    }

    #[test]
    fn narrow_prefix_only() {
        assert_eq!(narrow_hits(vec![p("fifth", true)], "fi"), vec![p("fi", true), p("fth", false)]);
    }

    #[test]
    fn narrow_multi_term_exact_then_prefix() {
        let parts = vec![p("the ", false), p("quick", true), p(" ", false), p("brown", true)];
        assert_eq!(
            narrow_hits(parts, "quick br"),
            vec![p("the ", false), p("quick", true), p(" ", false), p("br", true), p("own", false)]
        );
    }

    #[test]
    fn narrow_longest_term_wins() {
        assert_eq!(narrow_hits(vec![p("fifth", true)], "f fif"), vec![p("fif", true), p("th", false)]);
    }

    #[test]
    fn narrow_case_insensitive_and_merges_plain() {
        assert_eq!(
            narrow_hits(vec![p("Fifth", true), p(" end", false)], "FI"),
            vec![p("Fi", true), p("fth end", false)]
        );
    }

    #[test]
    fn narrow_folds_diacritics() {
        assert_eq!(narrow_hits(vec![p("Café", true)], "cafe"), vec![p("Café", true)]);
        assert_eq!(narrow_hits(vec![p("Café", true)], "caf"), vec![p("Caf", true), p("é", false)]);
        assert_eq!(narrow_hits(vec![p("éclair", true)], "ecl"), vec![p("écl", true), p("air", false)]);
    }

    #[test]
    fn narrow_multibyte_no_panic() {
        assert_eq!(narrow_hits(vec![p("日本語テキスト", true)], "日本"), vec![p("日本", true), p("語テキスト", false)]);
        assert_eq!(narrow_hits(vec![p("naïve😀x", true)], "NAI"), vec![p("naï", true), p("ve😀x", false)]);
    }

    #[test]
    fn narrow_no_match_keeps_run() {
        assert_eq!(narrow_hits(vec![p("fifth", true)], "zz"), vec![p("fifth", true)]);
        assert_eq!(narrow_hits(vec![p("fifth", true)], "  \"*\" "), vec![p("fifth", true)]);
    }

    #[test]
    fn narrow_strips_quotes_and_stars() {
        assert_eq!(narrow_hits(vec![p("fifth", true)], "\"fi\"*"), vec![p("fi", true), p("fth", false)]);
    }

    #[test]
    fn search_name_query_finds_the_operator_at_the_caret() {
        assert_eq!(search_name_query("app:ch", 6), Some((NameOp::App, 0, "ch".into())));
        assert_eq!(search_name_query("app:", 4), Some((NameOp::App, 0, String::new())));
        assert_eq!(search_name_query("x Project:\"home of", 18), Some((NameOp::Project, 2, "home of".into())));
        for (q, caret) in [("xapp:c", 6), ("app:c d", 7), ("app:\"a\" b", 9), ("on:to", 5), ("-app:c", 6), ("app:c", 2)] {
            assert_eq!(search_name_query(q, caret), None, "{q:?} at {caret}");
        }
        // An excluded phrase's quote, as `parse_query` reads one.
        assert_eq!(search_name_query("-\"a app:c", 9), None, "inside the phrase");
        assert_eq!(search_name_query("-\"a b\" app:c", 12), Some((NameOp::App, 7, "c".into())));
    }

    #[test]
    fn accept_name_quotes_a_name_with_a_space() {
        assert_eq!(accept_name_in_query("app:ch", 0, 6, NameOp::App, "Google Chrome"), ("app:\"Google Chrome\" ".into(), 20));
        assert_eq!(accept_name_in_query("x project:\"ho lunch", 2, 13, NameOp::Project, "Home"), ("x project:Home lunch".into(), 15));
    }

    #[test]
    fn match_names_filters_by_what_the_name_contains() {
        let n = |s: &str| (s.to_string(), String::new());
        assert_eq!(match_names(&[n("Google Chrome"), n("Code"), n("Terminal")], "CHR", 8), [n("Google Chrome")]);
        assert_eq!(match_names(&[n("a"), n("ab"), n("abc")], "", 2), [n("a"), n("ab")]);
    }

    #[test]
    fn narrow_hits_reads_only_word_terms() {
        let p = |t: &str, h| (t.to_string(), h);
        assert_eq!(narrow_hits(vec![p("chromedome", true)], "chro app:\"Google Chrome\" -chromed"), [p("chro", true), p("medome", false)]);
        assert_eq!(narrow_hits(vec![p("green", true)], "\"red gre"), [p("gre", true), p("en", false)]);
    }
}
