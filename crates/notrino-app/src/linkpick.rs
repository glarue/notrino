//! The model behind the `[[` / `@@` link picker: where a query sits in the text, what it offers, and the
//! link text a pick writes. Pure, except `load_sources` and `top_up`, which read the index.

use std::collections::HashSet;
use std::ops::Range;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Datelike, NaiveDate};
use notrino_core::index::AppCount;
use notrino_core::links::{from_slash_path, slash_path};
use notrino_core::pages::PageUri;

use crate::appstate::AppState;
use crate::error::AppError;
use crate::service::{self, NoteSummaryDto, TagCountDto};

/// The most rows the picker shows.
pub const MAX_ROWS: usize = 8;
/// The newest notes the picker loads; past them it searches the index (`top_up`).
pub const NOTE_POOL: u32 = service::MAX_LIMIT;
/// Chars of a first line used as a link's text.
pub const LABEL_MAX: usize = 60;

const DAY_FORMAT: &str = "%Y-%m-%d";

/// Where a link query is being typed: the byte offset of its `[[` or `@@` opener and the text after it,
/// when the text before the byte offset `caret` ends in one. `None` once the link is closed or
/// broken (`]`, `|`, a newline) or when the caret sits in a code span or fence.
pub fn link_query(text: &str, caret: usize) -> Option<(usize, String)> {
    let before = text.get(..caret)?;
    let line_start = before.rfind('\n').map_or(0, |i| i + 1);
    let line = &before[line_start..];
    // The last char that can't be in a query: a `[` that is the second of `[[` ends no region of its own.
    let barrier = line.rfind(['[', ']', '|']);
    let wiki = barrier.filter(|&b| line[b..].starts_with('[') && b > 0 && line[..b].ends_with('[')).map(|b| b - 1);
    let region_start = match barrier {
        Some(b) => b + 1,
        None => 0,
    };
    let at = line[region_start..]
        .rmatch_indices("@@")
        .map(|(i, _)| region_start + i)
        .find(|&i| line[..i].chars().next_back().is_none_or(char::is_whitespace));
    let (open, skip) = match (wiki, at) {
        (Some(w), Some(a)) if a > w => (a, 2),
        (Some(w), _) => (w, 2),
        (None, Some(a)) => (a, 2),
        (None, None) => return None,
    };
    let query = &line[open + skip..];
    let ticks = line[..open].matches('`').count();
    let fences = before[..line_start].lines().filter(|l| l.trim_start().starts_with("```")).count();
    if ticks % 2 == 1 || fences % 2 == 1 {
        return None;
    }
    Some((line_start + open, query.to_string()))
}

/// What a pick links to.
#[derive(Clone, Debug, PartialEq)]
pub enum Pick {
    Note { rel_path: PathBuf, first_line: String },
    Page { uri: PageUri, label: String },
}

#[derive(Clone, Debug, PartialEq)]
pub struct PickRow {
    pub pick: Pick,
    pub label: String,
    pub detail: String,
}

/// Everything the picker searches.
#[derive(Clone, Debug, Default)]
pub struct Sources {
    /// The newest notes, at most `NOTE_POOL`.
    pub notes: Vec<NoteSummaryDto>,
    /// `notes` came back full: older notes exist, which only `top_up` finds.
    pub pool_full: bool,
    /// The notes past the pool that match `older_for`, the query `top_up` last searched for.
    pub older: Vec<NoteSummaryDto>,
    pub older_for: String,
    pub tags: Vec<TagCountDto>,
    pub apps: Vec<AppCount>,
    /// `(slug, name)`.
    pub projects: Vec<(String, String)>,
}

/// Reads the sources from the index, once per query; the projects are the set already loaded (`projects::pick_list`).
pub fn load_sources(st: &AppState) -> Result<Sources, AppError> {
    let notes = service::recent_logic(st, None, NOTE_POOL)?;
    Ok(Sources {
        pool_full: notes.len() >= NOTE_POOL as usize,
        notes,
        tags: service::tags_logic(st)?,
        apps: service::apps_logic(st)?,
        projects: crate::projects::pick_list(st),
        ..Default::default()
    })
}

/// The most label matches `top_up` weighs.
const OLDER_HITS: u32 = 100;

/// Chars: a shorter query searches only the pool (`top_up`).
pub const TOP_UP_MIN: usize = 2;

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    /// How many times `top_up` asked the index for labels on this thread.
    static LABEL_SEARCHES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Finds the notes past the pool for `query` (`Sources::older`), when the pool came back full and the query has at
/// least `TOP_UP_MIN` chars: the notes older than the pool's oldest whose label (first line, else file name) holds the
/// query's chars in order (`service::labels_logic`, newest first), that `fuzzy_rank` matches and that the pool doesn't
/// hold, at most `MAX_ROWS`. One index query per new query text; the sources themselves load once per query (`load_sources`).
pub fn top_up(st: &AppState, src: &mut Sources, query: &str) -> Result<(), AppError> {
    let query = query.trim();
    if src.older_for == query {
        return Ok(());
    }
    src.older.clear();
    src.older_for = query.to_string();
    if !src.pool_full || query.chars().count() < TOP_UP_MIN {
        return Ok(());
    }
    #[cfg(any(test, feature = "test-support"))]
    LABEL_SEARCHES.with(|n| n.set(n.get() + 1));
    let pooled: HashSet<&str> = src.notes.iter().map(|n| n.rel_path.as_str()).collect();
    // The pool is the newest notes (`recent_logic`): its last is its oldest.
    let oldest = src.notes.last().map(|n| service::CursorDto { created: n.created.clone(), id: n.id.clone() });
    let found: Vec<NoteSummaryDto> = service::labels_logic(st, query, oldest.as_ref(), OLDER_HITS)?
        .into_iter()
        .filter(|n| !pooled.contains(n.rel_path.as_str()) && fuzzy_rank(&note_label(n), query).is_some())
        .take(MAX_ROWS)
        .collect();
    src.older = found;
    Ok(())
}

/// The bytes a pick replaces: the opener to the end of the query the rows were shown for (`shown_for`, `link_query`'s
/// answer then). `Some` while `text` still holds that opener and query there and `caret` is anywhere from just after
/// the opener to the query's end: Enter with the caret moved inside a query still on show accepts the row over all
/// of it.
pub fn accept_range(text: &str, caret: usize, shown_for: &(usize, String)) -> Option<Range<usize>> {
    let (opener, query) = shown_for;
    let start = opener + 2;
    let end = start + query.len();
    let held = matches!(text.get(*opener..start), Some("[[" | "@@")) && text.get(start..end) == Some(query.as_str());
    (held && (start..=end).contains(&caret)).then_some(*opener..end)
}

/// How well `needle` matches `hay`, case-insensitively; lower is better. `0` a prefix, `1` the start of a
/// word, `2` a substring, `3` its chars in order, `None` no match. An empty needle is `0`.
pub fn fuzzy_rank(hay: &str, needle: &str) -> Option<u8> {
    if needle.is_empty() {
        return Some(0);
    }
    let hay = hay.to_lowercase();
    let needle = needle.to_lowercase();
    if hay.starts_with(&needle) {
        return Some(0);
    }
    let mut prev_word = false;
    for (i, c) in hay.char_indices() {
        if !prev_word && c.is_alphanumeric() && hay[i..].starts_with(&needle) {
            return Some(1);
        }
        prev_word = c.is_alphanumeric();
    }
    if hay.contains(&needle) {
        return Some(2);
    }
    let mut chars = hay.chars();
    needle.chars().all(|n| chars.any(|h| h == n)).then_some(3)
}

fn page_row(uri: PageUri, label: String, shown: String, detail: &str) -> PickRow {
    PickRow { pick: Pick::Page { uri, label }, label: shown, detail: detail.into() }
}

fn day_row(d: NaiveDate, shown: &str) -> PickRow {
    page_row(PageUri::Day(d), d.format(DAY_FORMAT).to_string(), shown.into(), "day")
}

fn file_stem(rel: &str) -> String {
    Path::new(rel).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

fn note_label(n: &NoteSummaryDto) -> String {
    let line = n.first_line.trim();
    if line.is_empty() { file_stem(&n.rel_path) } else { line.to_string() }
}

fn note_detail(n: &NoteSummaryDto, today: NaiveDate) -> String {
    let Ok(t) = DateTime::parse_from_rfc3339(&n.created) else { return String::new() };
    let d = t.date_naive();
    let md = d.format("%b %-d").to_string();
    if d.year() == today.year() { md } else { format!("{md}, {}", d.year()) }
}

/// A note's row: its first line (else its file's name), and the day it was written.
pub fn note_row(n: &NoteSummaryDto, today: NaiveDate) -> PickRow {
    PickRow {
        pick: Pick::Note { rel_path: from_slash_path(&n.rel_path), first_line: n.first_line.clone() },
        label: note_label(n),
        detail: note_detail(n, today),
    }
}

/// The rows for `query`, at most `MAX_ROWS`: days, then tags, apps and projects, then notes (the pool's, and past it
/// those `top_up` found for this query).
pub fn candidates(src: &Sources, query: &str, today: NaiveDate) -> Vec<PickRow> {
    let query = query.trim();
    let mut rows: Vec<PickRow> = Vec::new();

    // Days.
    let typed = (query.len() == 10).then(|| NaiveDate::parse_from_str(query, DAY_FORMAT).ok()).flatten();
    if let Some(d) = typed {
        rows.push(day_row(d, query));
    } else {
        let days = [(today, "Today"), (today.pred_opt().unwrap_or(today), "Yesterday")];
        let mut ranked: Vec<(u8, usize)> = days.iter().enumerate().filter_map(|(i, (_, w))| fuzzy_rank(w, query).map(|r| (r, i))).collect();
        ranked.sort();
        rows.extend(ranked.into_iter().map(|(_, i)| day_row(days[i].0, days[i].1)));
    }

    // Pages: tags, apps and projects by rank, then in that order.
    if !query.is_empty() {
        let mut pages: Vec<(u8, u8, PickRow)> = Vec::new();
        for t in &src.tags {
            if let Some(r) = fuzzy_rank(&t.display, query) {
                let label = format!("#{}", t.display);
                pages.push((r, 0, page_row(PageUri::Tag(t.key.clone()), label.clone(), label, "tag")));
            }
        }
        for a in &src.apps {
            if let Some(r) = fuzzy_rank(&a.display, query) {
                pages.push((r, 1, page_row(PageUri::App(a.key.clone()), a.display.clone(), a.display.clone(), "app")));
            }
        }
        for (slug, name) in &src.projects {
            if let Some(r) = fuzzy_rank(name, query) {
                pages.push((r, 2, page_row(PageUri::Project(slug.clone()), name.clone(), name.clone(), "project")));
            }
        }
        pages.sort_by_key(|(r, k, _)| (*r, *k));
        rows.extend(pages.into_iter().map(|(_, _, row)| row));
    }

    // Notes: the pool, then those `top_up` found past it for this query.
    let older = if src.older_for == query { src.older.as_slice() } else { &[] };
    let mut notes: Vec<(u8, &NoteSummaryDto)> =
        src.notes.iter().chain(older).filter_map(|n| fuzzy_rank(&note_label(n), query).map(|r| (r, n))).collect();
    notes.sort_by_key(|(r, _)| *r);
    rows.extend(notes.into_iter().map(|(_, n)| note_row(n, today)));

    rows.truncate(MAX_ROWS);
    rows
}

/// The folder of the note a link is written in (`target`, the note being edited or appended to); `None` in
/// compose, where the note's folder is the day it is saved on (`link_markdown`).
pub fn note_dir(target: Option<&Path>) -> Option<PathBuf> {
    target.map(|t| t.parent().map(Path::to_path_buf).unwrap_or_default())
}

/// How many folders deep a note saved from compose sits: `YYYY/MM/YYYY-MM-DD/` (`note_rel_path`).
const DAY_DEPTH: usize = 3;

fn escape_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '\\' | '[' | ']') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// `rel` (a path from the notes root) as a destination from a note in `from_dir`, in `/` form. From compose
/// (`None`) it climbs to the root first (`../../../2026/11/…`): a draft is saved in the day folder of the day it is
/// saved, which may not be today's, and a link that climbs all `DAY_DEPTH` levels reads the same from every one.
fn note_dest(rel: &Path, from_dir: Option<&Path>) -> String {
    match from_dir {
        Some(dir) => relative_dest(rel, dir),
        None => format!("{}{}", "../".repeat(DAY_DEPTH), relative_dest(rel, Path::new(""))),
    }
}

/// `rel` (a path from the notes root) as a destination relative to `from_dir`, in `/` form.
fn relative_dest(rel: &Path, from_dir: &Path) -> String {
    let (rel, from) = (slash_path(rel), slash_path(from_dir));
    let rel: Vec<&str> = rel.split('/').filter(|c| !c.is_empty()).collect();
    let from: Vec<&str> = from.split('/').filter(|c| !c.is_empty()).collect();
    let common = rel.iter().zip(&from).take_while(|(a, b)| a == b).count().min(rel.len().saturating_sub(1));
    let mut parts: Vec<&str> = vec![".."; from.len() - common];
    parts.extend(&rel[common..]);
    parts.join("/")
}

fn encode_dest(dest: &str) -> String {
    let mut out = String::with_capacity(dest.len());
    for c in dest.chars() {
        match c {
            '%' => out.push_str("%25"),
            '#' => out.push_str("%23"),
            '<' => out.push_str("%3C"),
            '>' => out.push_str("%3E"),
            c => out.push(c),
        }
    }
    if out.contains([' ', '(', ')']) { format!("<{out}>") } else { out }
}

/// The Markdown link a pick writes, from a note in `from_dir`, or from compose (`None`: `note_dest`). The text is
/// the first line, cut to `LABEL_MAX` chars and never ending in whitespace, or the file stem.
pub fn link_markdown(pick: &Pick, from_dir: Option<&Path>) -> String {
    match pick {
        Pick::Note { rel_path, first_line } => {
            let line = first_line.trim();
            let text: String = if line.is_empty() {
                file_stem(&slash_path(rel_path))
            } else {
                line.chars().take(LABEL_MAX).collect::<String>().trim_end().to_string()
            };
            format!("[{}]({})", escape_text(&text), encode_dest(&note_dest(rel_path, from_dir)))
        }
        Pick::Page { uri, label } => format!("[{}]({})", escape_text(label), uri.to_uri()),
    }
}

/// A link as the picker writes it (`link_markdown`), found in a text (`links_in`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkAt {
    /// The whole `[label](target)`, in bytes of the text.
    pub range: Range<usize>,
    /// Its text, unescaped.
    pub label: String,
    /// Its destination as written, without the angle brackets around one with a space.
    pub target: String,
}

/// Every `[label](target)` the picker writes (a relative `.md` path or a page key), outside code, in order. Only the
/// picker's shape: its label escapes `\`, `[` and `]`, and its target has no title. Not an image (`![…](…)`), nor a
/// link with code in it.
pub fn links_in(text: &str) -> Vec<LinkAt> {
    let code = notrino_core::md::code_ranges(text);
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(i) = text[from..].find('[').map(|i| from + i) {
        let escaped = text[..i].bytes().rev().take_while(|&b| b == b'\\').count() % 2 == 1;
        let link = (!escaped && !text[..i].ends_with('!')).then(|| link_at(text, i)).flatten();
        match link.filter(|l| !code.iter().any(|c| c.start < l.range.end && l.range.start < c.end)) {
            Some(l) => {
                from = l.range.end;
                out.push(l);
            }
            None => from = i + 1,
        }
    }
    out
}

/// The picker's link that starts at byte `i`, a `[`.
fn link_at(text: &str, i: usize) -> Option<LinkAt> {
    let mut label = String::new();
    let mut chars = text[i + 1..].char_indices();
    let close = loop {
        match chars.next()? {
            (_, '\\') => match chars.next()? {
                (_, c @ ('\\' | '[' | ']')) => label.push(c),
                _ => return None,
            },
            (at, ']') => break i + 1 + at,
            (_, '[' | '\n') => return None,
            (_, c) => label.push(c),
        }
    };
    // After `](`, the target, in `<` `>` when it has a space or a parenthesis (`encode_dest`), then `)`.
    let rest = text[close + 1..].strip_prefix('(')?;
    let open = close + 2;
    let (target, end) = match rest.strip_prefix('<') {
        Some(inside) => {
            let len = inside.find(['>', '<', '\n'])?;
            inside[len..].starts_with(">)").then(|| (&inside[..len], open + len + 3))?
        }
        None => {
            let len = rest.find(|c: char| matches!(c, ')' | '(' | '<' | '>') || c.is_whitespace())?;
            rest[len..].starts_with(')').then(|| (&rest[..len], open + len + 1))?
        }
    };
    let note = target.ends_with(".md") && !target.starts_with('/') && !target.contains("://");
    if label.is_empty() || !(note || PageUri::parse(target).is_some()) {
        return None;
    }
    Some(LinkAt { range: i..end, label, target: target.to_string() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{DateTime, NaiveDate};
    use notrino_core::index::Index;
    use notrino_core::links::{self, Resolved};
    use notrino_core::note::parse_note;
    use std::path::{Path, PathBuf};

    fn day(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }
    fn note(i: usize, first_line: &str) -> NoteSummaryDto {
        NoteSummaryDto {
            id: format!("{i:026}"),
            rel_path: format!("2026/11/2026-11-05/09{i:02}-n{i}.md"),
            created: "2026-11-05T09:42:00-08:00".into(),
            first_line: first_line.into(),
            first_line_md: first_line.into(),
            tags: vec![],
            has_attachments: false,
            picture_kinds: Default::default(),
            copy: false,
            downloading: false,
        }
    }
    fn labels(rows: &[PickRow]) -> Vec<&str> {
        rows.iter().map(|r| r.label.as_str()).collect()
    }
    fn gc(rel: &str, first_line: &str) -> Pick {
        Pick::Note { rel_path: links::from_slash_path(rel), first_line: first_line.into() }
    }

    #[test]
    fn the_query_runs_from_the_opener_to_the_caret() {
        assert_eq!(link_query("see [[gc w", 10), Some((4, "gc w".into())));
        assert_eq!(link_query("@@yes", 5), Some((0, "yes".into())));
        assert_eq!(link_query("a @@yes", 7), Some((2, "yes".into())));
        assert_eq!(link_query("a@@b", 4), None);
        assert_eq!(link_query("[[a]] x", 7), None);
        assert_eq!(link_query("[[", 2), Some((0, String::new())));
        assert_eq!(link_query("[[ab cd", 3), Some((0, "a".into())));
    }

    #[test]
    fn the_picker_stays_closed_inside_a_closed_link_or_code() {
        assert_eq!(link_query("`[[a", 4), None);
        assert_eq!(link_query("```\n[[a", 7), None);
        assert_eq!(link_query("[[a|b", 5), None);
        assert_eq!(link_query("[[a\nb", 5), None);
        assert_eq!(link_query("```\ncode\n```\n[[a", 16), Some((13, "a".into())));
        assert_eq!(link_query("`x` [[a", 7), Some((4, "a".into())));
    }

    #[test]
    fn ranks_prefer_prefixes_then_words_then_substrings() {
        assert_eq!(fuzzy_rank("GC windows", "gc"), Some(0));
        assert_eq!(fuzzy_rank("big GC", "gc"), Some(1));
        assert_eq!(fuzzy_rank("logcat", "gc"), Some(2));
        assert_eq!(fuzzy_rank("grand canyon", "gc"), Some(3));
        assert_eq!(fuzzy_rank("abc", "x"), None);
        assert_eq!(fuzzy_rank("abc", ""), Some(0));
    }

    #[test]
    fn substrings_rank_two() {
        assert_eq!(fuzzy_rank("xxgcxx", "gc"), Some(2));
    }

    #[test]
    fn an_empty_query_offers_today_yesterday_and_the_newest_notes() {
        let src = Sources { notes: (0..10).map(|i| note(i, &format!("note {i}"))).collect(), ..Default::default() };
        let rows = candidates(&src, "", day("2026-11-17"));
        assert_eq!(labels(&rows), ["Today", "Yesterday", "note 0", "note 1", "note 2", "note 3", "note 4", "note 5"]);
        assert_eq!(rows[0].detail, "day");
        assert_eq!(rows[0].pick, Pick::Page { uri: PageUri::Day(day("2026-11-17")), label: "2026-11-17".into() });
        assert_eq!(rows[1].pick, Pick::Page { uri: PageUri::Day(day("2026-11-16")), label: "2026-11-16".into() });
        assert_eq!(rows[2].detail, "Nov 5");
    }

    #[test]
    fn days_then_pages_then_notes() {
        let src = Sources {
            notes: vec![note(0, "worth it"), note(1, "unrelated")],
            tags: vec![TagCountDto { display: "work".into(), key: "work".into(), count: 2 }],
            apps: vec![AppCount { display: "Word".into(), key: "com.word".into(), count: 1 }],
            ..Default::default()
        };
        let today = day("2026-11-17");
        let rows = candidates(&src, "wo", today);
        assert_eq!(labels(&rows), ["#work", "Word", "worth it"]);
        assert_eq!(rows[0].detail, "tag");
        assert_eq!(rows[1].detail, "app");
        assert_eq!(rows[2].detail, "Nov 5");
        let rows = candidates(&src, "2026-11-05", today);
        assert_eq!(rows[0].pick, Pick::Page { uri: PageUri::Day(day("2026-11-05")), label: "2026-11-05".into() });
        assert_eq!(rows[0].label, "2026-11-05");
    }

    #[test]
    fn tags_apps_and_projects_tie_in_that_order_and_the_year_shows_when_it_differs() {
        let mut old = note(0, "");
        old.created = "2025-03-02T09:00:00-08:00".into();
        let src = Sources {
            notes: vec![old],
            tags: vec![TagCountDto { display: "Plan".into(), key: "plan".into(), count: 1 }],
            apps: vec![AppCount { display: "Planner".into(), key: "p".into(), count: 1 }],
            projects: vec![("plan-b".into(), "Plan B".into())],
            ..Default::default()
        };
        let rows = candidates(&src, "plan", day("2026-11-17"));
        assert_eq!(labels(&rows), ["#Plan", "Planner", "Plan B"]);
        assert_eq!(rows[2].pick, Pick::Page { uri: PageUri::Project("plan-b".into()), label: "Plan B".into() });
        let rows = candidates(&src, "n0", day("2026-11-17"));
        assert_eq!(labels(&rows), ["0900-n0"]);
        assert_eq!(rows[0].detail, "Mar 2, 2025");
    }

    #[test]
    fn notes_found_past_the_pool_follow_it_and_only_for_their_query() {
        let mut src = Sources { notes: vec![note(0, "gc notes")], older: vec![note(1, "gc windows")], ..Default::default() };
        src.older_for = "gc".into();
        assert_eq!(labels(&candidates(&src, "gc", day("2026-11-17"))), ["gc notes", "gc windows"]);
        assert_eq!(labels(&candidates(&src, " gc ", day("2026-11-17"))), ["gc notes", "gc windows"]);
        assert_eq!(labels(&candidates(&src, "gc n", day("2026-11-17"))), ["gc notes"], "found for another query");
    }

    fn dir(s: &str) -> PathBuf {
        links::from_slash_path(s)
    }

    #[test]
    fn a_note_link_is_relative_to_the_folder_it_is_written_in() {
        let p = gc("2026/11/2026-11-05/0942-gc-windows.md", "GC windows");
        assert_eq!(link_markdown(&p, Some(&dir("2026/11/2026-11-16"))), "[GC windows](../2026-11-05/0942-gc-windows.md)");
        assert_eq!(link_markdown(&p, Some(&dir("2026/12/2026-12-01"))), "[GC windows](../../11/2026-11-05/0942-gc-windows.md)");
    }

    #[test]
    fn a_link_to_an_awkward_file_name_round_trips() {
        let target = "Daily/Cafe\u{301} (draft) #1.md";
        let p = gc(target, "a [b] c");
        let md = link_markdown(&p, Some(&dir("2026/11/2026-11-16")));
        assert_eq!(md, "[a \\[b\\] c](<../../../Daily/Cafe\u{301} (draft) %231.md>)");
        let src = Path::new("2026/11/2026-11-16/1000-x.md");
        let mut ix = Index::open(Path::new(":memory:")).unwrap();
        let at = DateTime::parse_from_rfc3339("2026-11-16T12:00:00-08:00").unwrap();
        let mut put = |rel: &Path, body: &str| {
            let text = format!("---\ncreated: 2026-11-16T09:00:00-08:00\n---\n{body}");
            ix.upsert_pending(&parse_note(rel, &text, at).unwrap(), "", 0).unwrap();
        };
        put(&links::from_slash_path(target), "a [b] c");
        put(src, &md);
        let found = links::extract(src, &md);
        assert_eq!(found.len(), 1);
        assert_eq!(ix.resolve_link(src, &found[0]).unwrap(), Resolved::Note(links::from_slash_path(target)));
    }

    #[test]
    fn a_page_link_uses_the_stable_key() {
        let p = Pick::Page { uri: PageUri::Tag("work".into()), label: "#Work".into() };
        assert_eq!(link_markdown(&p, Some(Path::new(""))), "[#Work](notrino://tag/work)");
    }

    #[test]
    fn a_page_label_is_escaped_like_note_link_text() {
        let uri = PageUri::App("app:foo [beta]".into());
        let p = Pick::Page { uri: uri.clone(), label: "Foo [beta]".into() };
        let md = link_markdown(&p, Some(Path::new("")));
        assert_eq!(md, format!("[Foo \\[beta\\]]({})", uri.to_uri()));
        let found = links::extract(Path::new("a.md"), &md);
        assert_eq!(found.len(), 1, "{md}");
        assert_eq!((found[0].text.as_str(), found[0].target_path.clone()), ("Foo [beta]", Some(uri.to_uri())));
    }

    #[test]
    fn a_blank_first_line_links_by_the_file_stem() {
        let p = gc("2026/11/2026-11-05/0942-screenshot.md", "  ");
        assert_eq!(link_markdown(&p, Some(&dir("2026/11/2026-11-16"))), "[0942-screenshot](../2026-11-05/0942-screenshot.md)");
    }

    #[test]
    fn a_cut_never_leaves_trailing_whitespace_in_the_link_text() {
        let line = format!("{} tail words", "x".repeat(LABEL_MAX - 1));
        let p = gc("a.md", &line);
        assert_eq!(link_markdown(&p, Some(Path::new(""))), format!("[{}](a.md)", "x".repeat(LABEL_MAX - 1)));
        let p = gc("a.md", &format!("{}\t\tz", "y".repeat(LABEL_MAX - 2)));
        assert_eq!(link_markdown(&p, Some(Path::new(""))), format!("[{}](a.md)", "y".repeat(LABEL_MAX - 2)));
    }

    #[test]
    fn long_text_is_cut_and_the_note_dir_is_the_target_folder() {
        let p = gc("a.md", &"x".repeat(100));
        assert_eq!(link_markdown(&p, Some(Path::new(""))), format!("[{}](a.md)", "x".repeat(LABEL_MAX)));
        assert_eq!(note_dir(None), None);
        assert_eq!(note_dir(Some(&dir("Daily/a.md"))), Some(dir("Daily")));
        assert_eq!(note_dir(Some(Path::new("a.md"))), Some(PathBuf::new()));
    }

    /// A link written in compose reads from the root, so it leads to the same note from whichever day folder the
    /// draft is saved in: after midnight, after the month or the year turns.
    #[test]
    fn a_compose_link_climbs_to_the_root_and_reads_the_same_from_any_day() {
        let target = "2026/11/2026-11-05/0942-gc-windows.md";
        let md = link_markdown(&gc(target, "GC windows"), None);
        assert_eq!(md, "[GC windows](../../../2026/11/2026-11-05/0942-gc-windows.md)");
        for saved in ["2026/11/2026-11-16/2359-a.md", "2026/11/2026-11-17/0001-a.md", "2026/12/2026-12-01/0900-a.md", "2027/01/2027-01-01/0000-a.md"] {
            let found = links::extract(Path::new(saved), &md);
            assert_eq!(found[0].target_path.as_deref(), Some(target), "{saved}");
        }
        let awkward = link_markdown(&gc("Daily/Cafe\u{301} (draft) #1.md", "x"), None);
        assert_eq!(awkward, "[x](<../../../Daily/Cafe\u{301} (draft) %231.md>)");
        // Notes sit `DAY_DEPTH` folders deep.
        let now = DateTime::parse_from_rfc3339("2026-11-16T09:42:00-08:00").unwrap();
        assert_eq!(notrino_core::note::note_rel_path(&now, "x").parent().unwrap().components().count(), DAY_DEPTH);
    }

    // ---- past the pool: `top_up` ----

    /// The app on the notes folder `root`, indexed.
    fn app_on(root: &Path) -> AppState {
        AppState::open(notrino_core::Settings { root: root.to_path_buf(), ..Default::default() }).unwrap()
    }

    /// Writes the note `rel` in `root`, created at `at` (`2026-01-01T09:00`), its body `body`.
    fn write(root: &Path, rel: &str, at: &str, body: &str) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, format!("---\ncreated: {at}:00-08:00\n---\n{body}")).unwrap();
    }

    /// Sources whose pool came back full: what `top_up` finds past it is all in the index.
    fn full_pool() -> Sources {
        Sources { notes: vec![note(0, "pool note")], pool_full: true, ..Default::default() }
    }

    /// The labels of the notes `top_up` found past a full pool for `query`.
    fn older(st: &AppState, query: &str) -> Vec<String> {
        let mut src = full_pool();
        top_up(st, &mut src, query).unwrap();
        src.older.iter().map(note_label).collect()
    }

    /// Past the pool the picker asks for labels, not words: a title match that 150 newer notes saying the word only in
    /// their bodies would push past the most hits weighed, a query only fuzzy matching finds, and a note with no first
    /// line is found by its file's name.
    #[test]
    fn the_top_up_finds_fuzzy_blank_line_and_crowded_title_matches() {
        let d = tempfile::tempdir().unwrap();
        let filler = "and a long account of the quarter that goes on and on about many other things".repeat(4);
        write(d.path(), "old/review.md", "2025-12-01T09:00", &format!("Budget review\n{filler}\n"));
        for i in 0..150 {
            write(d.path(), &format!("hits/h{i:03}.md"), &format!("2026-01-01T{:02}:{:02}", 9 + i / 60, i % 60), &format!("filler {i}\nbudget budget budget\n"));
        }
        write(d.path(), "old/meeting.md", "2025-12-02T09:00", "Meeting with Sam\n");
        write(d.path(), "old/0942-orchid-shot.md", "2025-12-03T09:00", "![s](s.png)\n");
        let st = app_on(d.path());
        assert_eq!(older(&st, "budget"), ["Budget review"], "a title match past 150 newer body hits");
        assert_eq!(older(&st, "mtg"), ["Meeting with Sam"], "chars in order");
        assert_eq!(older(&st, "orchid"), ["0942-orchid-shot"], "a blank first line, by the file's name");
    }

    /// Past the pool means older than its oldest note: 150 newer title matches the pool already holds don't use up the
    /// matches weighed, so an older one is found.
    #[test]
    fn the_top_up_looks_only_past_the_pools_oldest_note() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "old/review.md", "2025-12-01T09:00", "Budget review\n");
        for i in 0..150 {
            write(d.path(), &format!("hits/h{i:03}.md"), &format!("2026-01-01T{:02}:{:02}", 9 + i / 60, i % 60), &format!("Budget {i}\n"));
        }
        let st = app_on(d.path());
        let notes = service::recent_logic(&st, None, 150).unwrap();
        assert!(notes.iter().all(|n| n.first_line.starts_with("Budget ") && n.first_line != "Budget review"));
        let mut src = Sources { notes, pool_full: true, ..Default::default() };
        top_up(&st, &mut src, "budget").unwrap();
        assert_eq!(src.older.iter().map(note_label).collect::<Vec<_>>(), ["Budget review"]);
    }

    /// A query shorter than `TOP_UP_MIN` chars searches only the pool: past it, nothing is asked of the index.
    #[test]
    fn a_one_character_query_never_searches_past_the_pool() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "old/apple.md", "2025-12-01T09:00", "apple pie\n");
        let st = app_on(d.path());
        let searches = || LABEL_SEARCHES.with(|n| n.get());
        let before = searches();
        let mut src = full_pool();
        top_up(&st, &mut src, "a").unwrap();
        assert!(src.older.is_empty());
        assert_eq!(searches(), before, "no index query");
        top_up(&st, &mut full_pool(), " a ").unwrap();
        assert_eq!(searches(), before, "nor for one char among spaces");
        top_up(&st, &mut src, "ap").unwrap();
        assert_eq!(searches(), before + 1, "two chars search");
        assert_eq!(src.older.iter().map(note_label).collect::<Vec<_>>(), ["apple pie"]);
        top_up(&st, &mut src, "ap").unwrap();
        assert_eq!(searches(), before + 1, "once per query text");
    }

    /// A pick replaces the opener and the whole query the rows were shown for, with the caret anywhere from just after
    /// the opener to the query's end; nothing once the text no longer holds that query there.
    #[test]
    fn a_pick_replaces_the_whole_shown_query_from_a_caret_inside_it() {
        let shown = (4, "foo".to_string());
        assert_eq!(accept_range("see [[foo", 7, &shown), Some(4..9));
        assert_eq!(accept_range("see [[foo", 9, &shown), Some(4..9), "at the query's end");
        assert_eq!(accept_range("see [[foo", 6, &shown), Some(4..9), "just after the opener");
        assert_eq!(accept_range("see [[foo bar", 9, &shown), Some(4..9), "what follows the query stays");
        assert_eq!(accept_range("see @@foo", 8, &shown), Some(4..9), "an @@ opener");
        assert_eq!(accept_range("see [[foo", 5, &shown), None, "inside the opener");
        assert_eq!(accept_range("see [[foo bar", 11, &shown), None, "past the query");
        assert_eq!(accept_range("see [[fox", 7, &shown), None, "the text no longer holds the query");
        assert_eq!(accept_range("see [foo", 6, &shown), None, "nor its opener");
        assert_eq!(accept_range("see [[", 6, &shown), None, "a text cut short");
        assert_eq!(accept_range("[[", 2, &(0, String::new())), Some(0..2), "an empty query");
    }

    #[test]
    fn a_link_in_an_existing_note_keeps_its_relative_form() {
        let p = gc("2026/11/2026-11-05/0942-gc-windows.md", "GC windows");
        assert_eq!(link_markdown(&p, Some(&dir("2026/11/2026-11-05"))), "[GC windows](0942-gc-windows.md)");
        assert_eq!(link_markdown(&p, Some(&dir("2025/01/2025-01-02"))), "[GC windows](../../../2026/11/2026-11-05/0942-gc-windows.md)");
        assert_eq!(link_markdown(&p, Some(&dir("Daily"))), "[GC windows](../2026/11/2026-11-05/0942-gc-windows.md)");
    }

    #[test]
    fn links_in_finds_the_pickers_links_and_skips_code() {
        let picked = "[GC windows](../../../2026/11/2026-11-05/0942-gc-windows.md)";
        let page = "[#Work](notrino://tag/work)";
        let spaced = link_markdown(&gc("2026/11/2026-11-05/0943-my note.md", "a [b] (c)"), None);
        assert_eq!(spaced, r"[a \[b\] (c)](<../../../2026/11/2026-11-05/0943-my note.md>)");
        let text = format!(
            "see {picked} and {page}, `{picked}`\n```\n{page}\n```\n{spaced} [web](https://e.com) ![pic](p.md) [t](c.txt) \\{picked}"
        );
        let at = |link: &str| {
            let start = text.find(link).unwrap();
            start..start + link.len()
        };
        let found = links_in(&text);
        assert_eq!(
            found,
            [
                LinkAt { range: at(picked), label: "GC windows".into(), target: "../../../2026/11/2026-11-05/0942-gc-windows.md".into() },
                LinkAt { range: at(page), label: "#Work".into(), target: "notrino://tag/work".into() },
                LinkAt { range: at(&spaced), label: "a [b] (c)".into(), target: "../../../2026/11/2026-11-05/0943-my note.md".into() },
            ]
        );
        // What a pick writes is one link, all of it.
        for pick in [gc("2026/11/2026-11-05/0942-gc-windows.md", "GC windows"), Pick::Page { uri: PageUri::Day(day("2026-11-16")), label: "2026-11-16".into() }] {
            let md = link_markdown(&pick, None);
            let found = links_in(&md);
            assert!(matches!(&found[..], [l] if l.range == (0..md.len())), "{md}: {found:?}");
        }
        assert_eq!(links_in("[](a.md) [a](b.md"), []);
    }

    #[test]
    fn links_in_reads_every_target_the_picker_writes_and_no_indented_code() {
        let page = |uri: PageUri, label: &str| link_markdown(&Pick::Page { uri, label: label.into() }, None);
        let hash = link_markdown(&gc("2026/11/2026-11-05/0944-c#.md", "C sharp"), None);
        let percent = link_markdown(&gc("2026/11/2026-11-05/0945-100%.md", "All of it"), None);
        let app = page(PageUri::App("app:my app".into()), "My App");
        let project = page(PageUri::Project("garden".into()), "Garden");
        assert_eq!(hash, "[C sharp](../../../2026/11/2026-11-05/0944-c%23.md)");
        assert_eq!(percent, "[All of it](../../../2026/11/2026-11-05/0945-100%25.md)");
        assert_eq!((app.as_str(), project.as_str()), ("[My App](notrino://app/app%3Amy%20app)", "[Garden](notrino://project/garden)"));
        let text = format!("{hash} {percent}\n{app} {project}\n\n    [code](a.md)\n\nafter \\\\[x](b.md) \\[y](c.md)");
        let all = links_in(&text);
        let found: Vec<(&str, &str, &str)> = all.iter().map(|l| (&text[l.range.clone()], l.label.as_str(), l.target.as_str())).collect();
        assert_eq!(
            found,
            [
                (hash.as_str(), "C sharp", "../../../2026/11/2026-11-05/0944-c%23.md"),
                (percent.as_str(), "All of it", "../../../2026/11/2026-11-05/0945-100%25.md"),
                (app.as_str(), "My App", "notrino://app/app%3Amy%20app"),
                (project.as_str(), "Garden", "notrino://project/garden"),
                ("[x](b.md)", "x", "b.md"),
            ],
            "not the indented code, nor the escaped bracket; an escaped backslash leaves the link"
        );
    }
}
