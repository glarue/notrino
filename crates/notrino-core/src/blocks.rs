//! A note body as the browse page shows it: one `Line` per Markdown block, and the panel's pictures
//! (`Column::split`) at their place. A line's `text` drops its inline markup and its `markup` keeps it, in
//! the form Slint's `StyledText` reads. Any other image keeps its source text, so nothing is hidden.

use std::ops::Range;
use std::path::PathBuf;

use chrono::NaiveDate;
use pulldown_cmark::{Event, LinkType, Parser, Tag, TagEnd};

use crate::md;
use crate::note;
use crate::pictures::{Column, PictureLine, Piece};
use crate::tags::{tag_spans_in, TagSpan};

/// What a `Line` is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LineKind {
    Paragraph,
    /// Its level, 1 to 6.
    Heading(u8),
    /// `depth` is 0 for a top-level item, 1 for an item in one, and so on.
    ListItem { depth: u8 },
    /// A paragraph in a block quote.
    Quote,
    Code,
    /// An append marker; its text is `YYYY-MM-DD HH:MM`.
    AppendMark,
}

/// One block's text (`parse_blocks`): `text` is plain, and `markup` carries its inline styles.
#[derive(Clone, Debug, Eq)]
pub struct Line {
    pub kind: LineKind,
    pub text: String,
    /// The text as the markup Slint's `StyledText::from_markdown` reads, its styles, links and tags kept;
    /// empty for a line drawn plain.
    pub markup: String,
    /// Where its text came from in the body (`source_at`), in order and apart: a line from the body has one at
    /// least. Text the line makes, such as the `\n` joining an item's paragraphs, is in none.
    pub src: Vec<SrcSpan>,
}

/// The `text` bytes of a `Line`'s text came from the `src` bytes of the body given to `parse_blocks`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SrcSpan {
    pub text: Range<usize>,
    pub src: Range<usize>,
}

/// Lines are equal when they show the same: where their text came from aside.
impl PartialEq for Line {
    fn eq(&self, other: &Line) -> bool {
        (&self.kind, &self.text, &self.markup) == (&other.kind, &other.text, &other.markup)
    }
}

impl Line {
    /// A line drawn plain: its text and no markup, and no source.
    pub fn plain(kind: LineKind, text: impl Into<String>) -> Line {
        Line { kind, text: text.into(), markup: String::new(), src: Vec::new() }
    }

    /// Where in the body the text at `at` (a char boundary of `text`, up to its length) came from, always a char
    /// boundary of the body: inside a span written as it shows, the same character; inside one that isn't (an
    /// escape, an entity) or at a span's start, its start; in no span, the next one's start; at the text's end, or
    /// past every span, the last one's end. 0 when the line has none.
    pub fn source_at(&self, at: usize) -> usize {
        let end = || self.src.last().map_or(0, |s| s.src.end);
        if at >= self.text.len() {
            return end();
        }
        match self.src.iter().find(|s| at < s.text.end) {
            Some(s) if at > s.text.start && s.text.len() == s.src.len() => s.src.start + (at - s.text.start),
            Some(s) => s.src.start,
            None => end(),
        }
    }

    /// How many lines it shows as typed: one, and one more for each `\n` in its text.
    pub fn line_count(&self) -> usize {
        1 + self.text.bytes().filter(|&b| b == b'\n').count()
    }

    /// Its first `n` lines (one at least), its text and markup cut at the same `\n` (the markup closes every
    /// style before each `\n`: `render`), drawn plain should its markup not break there, and the spans of its
    /// source inside the cut; with no more, itself.
    pub fn first_lines(&self, n: usize) -> Line {
        let cut = |s: &str| s.match_indices('\n').nth(n.max(1) - 1).map(|(at, _)| s[..at].to_string());
        match cut(&self.text) {
            Some(text) => {
                let mut src = self.src.clone();
                clip(&mut src, text.len());
                Line { kind: self.kind.clone(), markup: cut(&self.markup).unwrap_or_default(), src, text }
            }
            None => self.clone(),
        }
    }
}

/// `spans` cut to a text `len` bytes long: those past it dropped, and one across it cut there, its source too when
/// it is written as it shows.
fn clip(spans: &mut Vec<SrcSpan>, len: usize) {
    spans.retain(|s| s.text.start < len);
    if let Some(s) = spans.last_mut().filter(|s| s.text.end > len) {
        if s.text.len() == s.src.len() {
            s.src.end -= s.text.end - len;
        }
        s.text.end = len;
    }
}

/// Where a link in a line's markup leads (`link_target`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkTarget {
    /// The page of the tag with this key.
    Tag(String),
    /// A note: a wikilink's target or a Markdown link's destination, as written (`links::link_row`).
    Note { wiki: bool, dest: String },
    /// A web address, its scheme lowercase.
    Web(String),
    Other,
}

/// The targets the markup gives a tag's link (its key follows), a wikilink (its target follows) and any
/// other link that isn't to a web address (its destination follows).
const TAG_LINK: &str = "notrino-tag:";
const WIKI_LINK: &str = "notrino-link:w:";
const MD_LINK: &str = "notrino-link:m:";
/// What a tag's link has before its key in the markup: the end of its text and `TAG_LINK`, escaped.
const TAG_TARGET: &str = r"](<notrino\-tag\:";

/// A line whose text holds this is drawn plain: a code span keeps its text as written, so in one it could
/// pass for one of the markup's links (`color_tags`).
const PLAIN_IF: &str = "](<notrino";

/// What a link in a line's markup leads to, from the target `StyledText` hands back when it is clicked.
pub fn link_target(link: &str) -> LinkTarget {
    if let Some(key) = link.strip_prefix(TAG_LINK) {
        LinkTarget::Tag(key.to_string())
    } else if let Some(dest) = link.strip_prefix(WIKI_LINK) {
        LinkTarget::Note { wiki: true, dest: dest.to_string() }
    } else if let Some(dest) = link.strip_prefix(MD_LINK) {
        LinkTarget::Note { wiki: false, dest: dest.to_string() }
    } else if let Some(scheme) = web_scheme(link) {
        // The scheme lowercase, as `platform::open_url` reads it.
        LinkTarget::Web(format!("{scheme}{}", &link[scheme.len()..]))
    } else {
        LinkTarget::Other
    }
}

/// `markup` with each tag's link in its color: `<font color="C">…</font>` around it, where `C` is
/// `color` of the tag's key. A tag whose key `color` gives no color stays as it is.
pub fn color_tags(markup: &str, color: &dyn Fn(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(markup.len());
    // How far the markup is copied to `out`.
    let mut copied = 0;
    for (link, key) in tag_links(markup) {
        if let Some(c) = color(&key) {
            out.push_str(&markup[copied..link.start]);
            out.push_str("<font color=\"");
            out.push_str(&c);
            out.push_str("\">");
            out.push_str(&markup[link.clone()]);
            out.push_str("</font>");
            copied = link.end;
        }
    }
    out.push_str(&markup[copied..]);
    out
}

/// The keys of the tags `markup` links, in order, repeats kept.
pub fn tag_keys(markup: &str) -> Vec<String> {
    tag_links(markup).into_iter().map(|(_, key)| key).collect()
}

/// `markup` (a line's, its tags colored or not: `color_tags`) with no link left, so nothing in it takes a click: each
/// link is its text, in its place; a tag's as it is (in the color `color_tags` gave it), any other's in `<font
/// color="link_color">` (none while `link_color` is empty). Escapes and code spans stay as written.
pub fn unlink(markup: &str, link_color: &str) -> String {
    let mut out = String::with_capacity(markup.len());
    // Where the open link's text starts in `out`.
    let mut open: Option<usize> = None;
    let mut rest = markup;
    while let Some(c) = rest.chars().next() {
        let took = match c {
            // An escape and the character it escapes.
            '\\' => 1 + rest[1..].chars().next().map_or(0, char::len_utf8),
            '`' => code_span_len(rest),
            '[' if open.is_none() => {
                open = Some(out.len());
                rest = &rest[1..];
                continue;
            }
            ']' if open.is_some() => match rest.strip_prefix("](<").and_then(link_end) {
                Some(end) => {
                    let at = open.take().unwrap_or_default();
                    if !rest.starts_with(TAG_TARGET) && !link_color.is_empty() {
                        out.insert_str(at, &format!("<font color=\"{link_color}\">"));
                        out.push_str("</font>");
                    }
                    rest = &rest["](<".len() + end + ">)".len()..];
                    continue;
                }
                None => 1,
            },
            c => c.len_utf8(),
        };
        out.push_str(&rest[..took]);
        rest = &rest[took..];
    }
    // A `[` no link closes (the markup has none) is text.
    if let Some(at) = open {
        out.insert(at, '[');
    }
    out
}

/// How far a link's target runs in `s` (what follows its `](<`): to the `>` of the `>)` that ends it, past the escapes
/// in it. `None` when nothing ends it.
fn link_end(s: &str) -> Option<usize> {
    let mut chars = s.char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            '\\' => {
                chars.next();
            }
            '>' if s[i + 1..].starts_with(')') => return Some(i),
            _ => {}
        }
    }
    None
}

/// The length of the code span `s` starts with (at its run of backticks): through the next run of as many; just the
/// run when none closes it (it is text).
fn code_span_len(s: &str) -> usize {
    let fence = s.len() - s.trim_start_matches('`').len();
    let mut at = fence;
    while let Some(i) = s[at..].find('`').map(|i| at + i) {
        let run = s[i..].len() - s[i..].trim_start_matches('`').len();
        if run == fence {
            return i + run;
        }
        at = i + run;
    }
    fence
}

/// Each tag's link in `markup`, in order: where it is, from its `[` to its `)`, and the tag's key.
fn tag_links(markup: &str) -> Vec<(Range<usize>, String)> {
    let mut out = Vec::new();
    // How far searched.
    let mut searched = 0;
    while let Some(at) = markup[searched..].find(TAG_TARGET).map(|i| searched + i) {
        let key_at = at + TAG_TARGET.len();
        let Some(end) = markup[key_at..].find(">)").map(|i| key_at + i + 2) else { break };
        let from = std::mem::replace(&mut searched, end);
        // The link starts at its `[`: a tag's text holds none.
        let Some(start) = markup[from..at].rfind('[').map(|i| from + i) else { continue };
        out.push((start..end, markup[key_at..end - 2].chars().filter(|&c| c != '\\').collect()));
    }
    out
}

/// One block of a note body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Block {
    Line(Line),
    /// A picture line, as the panel finds it: `path` is its image file.
    Picture { pic: PictureLine, path: PathBuf },
}

/// A note body as blocks (`parse_blocks`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NoteBlocks {
    pub blocks: Vec<Block>,
    /// Its first two blocks are its first paragraph, split after its first line (its title).
    pub titled: bool,
}

/// `body` as blocks, top to bottom. Pictures are the panel's: `Column::split` with `classify` (so it
/// is asked about the same lines), each picture a `Block::Picture` at its place. A body it refuses (mixed
/// line endings) is one text run whose picture lines stay text, as in the panel.
///
/// A note's first line is its title: when its first block is a paragraph whose first `\n` is a line
/// break of its own (soft or hard; not one in an HTML block's, math's or footnote definition's source)
/// with text on both sides, it is two `Paragraph` lines, `titled`: its first line, bold whatever follows,
/// and the rest, each with its part of the markup.
///
/// Each text run is one `Line` per paragraph, heading, list item, block-quote paragraph and code block:
/// - its `text` drops inline markup to its text (a link or wikilink to its text, a code span to its
///   code); a line break, a single newline as much as a hard break, is a `\n`; an image keeps its source
///   text (`![alt](dest)`);
/// - its `markup` keeps bold, italic, strikethrough, code spans and links (`link_dest`), and makes each
///   inline tag (`tags::tag_spans`) a link to the tag's page; everything else is escaped, so it shows as
///   in `text` (`render`). A heading's markup is bold, and so is the first line's (a title aside) when it
///   is a paragraph or a list item and more blocks follow. Code, append markers, table rows, HTML blocks,
///   footnote definitions and a line whose text holds `PLAIN_IF` have none;
/// - a list item starts with its marker: `• `, `1. ` (the number as written), `☐ ` or `☑ `; a later
///   paragraph of the item joins its line after a `\n`;
/// - a code block is its text without the fences or the line breaks that end it;
/// - a table is a `Paragraph` per row, cells joined by ` | `, without the delimiter row;
/// - raw HTML, math and footnotes (definitions and references) keep their source text; a thematic break
///   is no line;
/// - an append marker (`note::append_markers`) is an `AppendMark`, and the run is parsed in pieces
///   between them, so a marker never joins the text around it.
///
/// Each line's `src` says where in `body` its text came from (`Line::source_at`): a text's source, a code span's
/// code, a line break's, and what shows as written (math, HTML, an image, a footnote); an escape's from its `\`; a
/// list item's marker from its own, a task's from its `[ ]`, a table's ` | ` from the row before the cell; an append
/// marker's, its line. A CRLF body's `\r\n` shows as a `\n`.
pub fn parse_blocks(body: &str, classify: &dyn Fn(&str) -> Option<(PictureLine, PathBuf)>) -> NoteBlocks {
    let mut out = Vec::new();
    let mut first = First::default();
    match Column::split(body, classify) {
        Some(column) => {
            let eol = column.eol();
            // Where the piece starts in `body`, whose lines the pieces are, in order.
            let mut at = 0;
            for piece in column.pieces {
                match piece {
                    Piece::Text(run) => {
                        let from = out.len();
                        parse_run(&run, &mut out, &mut first);
                        let place = RunPlace::new(&run, at, eol);
                        for b in &mut out[from..] {
                            if let Block::Line(line) = b {
                                line.src = place.in_body(std::mem::take(&mut line.src));
                            }
                        }
                        at += place.len;
                    }
                    Piece::Picture { raw, pic, path } => {
                        at += raw.len();
                        out.push(Block::Picture { pic, path });
                    }
                }
                at += eol.len();
            }
        }
        None => parse_run(body, &mut out, &mut first),
    }
    // The first line is bold when more blocks follow it.
    if let (true, Some(bold), Some(Block::Line(line))) = (out.len() > 1, first.bold, out.first_mut()) {
        line.markup = bold;
    }
    NoteBlocks { blocks: out, titled: first.titled }
}

/// Where a text run of `Column::split` is in the body: from `start`, `len` bytes. Its lines are the body's, but
/// each line break is a `\n`, which in a CRLF body is a `\r\n`.
struct RunPlace {
    start: usize,
    len: usize,
    /// Where the run's `\n`s are when each is a `\r\n` in the body; else none.
    crlf: Vec<usize>,
}

impl RunPlace {
    fn new(run: &str, start: usize, eol: &str) -> RunPlace {
        let crlf: Vec<usize> =
            if eol == "\r\n" { run.match_indices('\n').map(|(i, _)| i).collect() } else { Vec::new() };
        RunPlace { start, len: run.len() + crlf.len(), crlf }
    }

    /// Where the run's byte `i` is in the body.
    fn body_at(&self, i: usize) -> usize {
        self.start + i + self.crlf.partition_point(|&b| b < i)
    }

    /// `spans`, their sources in the run, with their sources in the body. A span written as it shows is cut at each
    /// `\r\n`, which shows as a `\n`, so each part still maps character for character.
    fn in_body(&self, spans: Vec<SrcSpan>) -> Vec<SrcSpan> {
        let mut out = Vec::with_capacity(spans.len());
        for s in spans {
            let breaks = &self.crlf
                [self.crlf.partition_point(|&b| b < s.src.start)..self.crlf.partition_point(|&b| b < s.src.end)];
            if s.text.len() != s.src.len() || breaks.is_empty() {
                out.push(SrcSpan { text: s.text, src: self.body_at(s.src.start)..self.body_at(s.src.end) });
                continue;
            }
            let (mut text, mut src) = (s.text.start, s.src.start);
            for &nl in breaks {
                if nl > src {
                    out.push(SrcSpan { text: text..text + (nl - src), src: self.body_at(src)..self.body_at(nl) });
                    text += nl - src;
                }
                out.push(SrcSpan { text: text..text + 1, src: self.body_at(nl)..self.body_at(nl + 1) });
                text += 1;
                src = nl + 1;
            }
            if src < s.src.end {
                out.push(SrcSpan { text: text..s.text.end, src: self.body_at(src)..self.body_at(s.src.end) });
            }
        }
        out
    }
}

/// What a parse learns of the first line it writes (`Lines::flush`).
#[derive(Default)]
struct First {
    /// Its markup in bold, which `parse_blocks` takes when more blocks follow.
    bold: Option<String>,
    /// It was a paragraph split after its title.
    titled: bool,
}

/// A first paragraph whose title ends at `at` (`Draft::title_at`) as two lines: its title, bold, and the rest, each
/// with its part of `pieces`' markup (`render` closes every style before a `\n` and opens it again after) and of
/// `src`'s spans, the rest's moved to its own text. Both are drawn plain when it has no markup.
fn split_title(text: &str, pieces: Option<&[Inline]>, src: &[SrcSpan], at: usize) -> [Line; 2] {
    let (title, rest) = pieces
        .and_then(|p| {
            let (bold, plain) = (render(p, true), render(p, false));
            Some((bold.split_once('\n')?.0.to_string(), plain.split_once('\n')?.1.to_string()))
        })
        .unwrap_or_default();
    let title_src = src.iter().filter(|s| s.text.end <= at).cloned().collect();
    let rest_src = src
        .iter()
        .filter(|s| s.text.start > at)
        .map(|s| SrcSpan { text: s.text.start - (at + 1)..s.text.end - (at + 1), src: s.src.clone() })
        .collect();
    [
        Line { kind: LineKind::Paragraph, text: text[..at].to_string(), markup: title, src: title_src },
        Line { kind: LineKind::Paragraph, text: text[at + 1..].to_string(), markup: rest, src: rest_src },
    ]
}

/// What `body` says under `day`'s append markers: the text from each of that day's markers to the next
/// marker (or the end), without blank lines around it, the sections joined by a blank line in the body's
/// own line ending. `None` when no marker names `day`.
pub fn appended_section(body: &str, day: NaiveDate) -> Option<String> {
    let marks = note::append_markers(body);
    if !marks.iter().any(|(_, d)| *d == day) {
        return None;
    }
    // A CRLF body's sections stay CRLF: `parse_blocks` refuses mixed line endings.
    let blank = if body.contains("\r\n") { "\r\n\r\n" } else { "\n\n" };
    let sections: Vec<&str> = marks
        .iter()
        .enumerate()
        .filter(|(_, (_, d))| *d == day)
        .map(|(i, (line, _))| {
            let end = marks.get(i + 1).map_or(body.len(), |(next, _)| next.start);
            without_blank_lines(&body[line.end..end])
        })
        .filter(|s| !s.is_empty())
        .collect();
    Some(sections.join(blank))
}

/// `s` without its leading blank lines and trailing white space. The first line keeps its indent, which
/// can make it code.
fn without_blank_lines(s: &str) -> &str {
    let s = s.trim_end();
    let mut start = 0;
    for line in s.split_inclusive('\n') {
        if !line.trim().is_empty() {
            break;
        }
        start += line.len();
    }
    &s[start..]
}

/// A text run's blocks, cut at its append markers: each marker an `AppendMark`, which came from its line,
/// and each piece between them parsed on its own. `first` as in `parse_markdown`; each line's `src` is in
/// the run.
fn parse_run(run: &str, out: &mut Vec<Block>, first: &mut First) {
    let mut from = 0;
    for (line, _) in note::append_markers(run) {
        parse_markdown(&run[from..line.start], from, out, first);
        // `append_markers` found the line, so it has a stamp.
        let stamp = note::append_stamp(&run[line.clone()]).unwrap_or_default();
        let mut mark = Line::plain(LineKind::AppendMark, stamp.to_string());
        mark.src = vec![SrcSpan { text: 0..mark.text.len(), src: line.clone() }];
        out.push(Block::Line(mark));
        from = line.end;
    }
    parse_markdown(&run[from..], from, out, first);
}

/// The lines of Markdown `src`, which holds no picture and no append marker and starts at `at` in its
/// text run, where each line's `src` is. `first` learns of the first line of `out`, when it writes it
/// (`Lines::flush`).
fn parse_markdown(src: &str, at: usize, out: &mut Vec<Block>, first: &mut First) {
    // One parse for the tags and the lines. A tag needs a `#` in the source.
    let events: Vec<(Event, Range<usize>)> = Parser::new_ext(src, md::options()).into_offset_iter().collect();
    let tags = if src.contains('#') { tag_spans_in(src, events.iter().map(|(e, r)| (e, r.clone()))) } else { Vec::new() };
    let mut w = Lines {
        out,
        first,
        line: None,
        fresh: false,
        lists: Vec::new(),
        quotes: 0,
        cells: 0,
        tags,
        next_tag: 0,
        tag_end: None,
        at,
        read: 0,
        row: 0,
    };
    let mut evs = events.into_iter();
    while let Some((ev, r)) = evs.next() {
        match ev {
            Event::Start(Tag::Paragraph) => w.paragraph(),
            Event::End(TagEnd::Paragraph) if !w.in_item() => w.flush(),
            Event::Start(Tag::Heading { level, .. }) => w.open(LineKind::Heading(level as u8)),
            Event::Start(Tag::BlockQuote(_)) => {
                w.flush();
                w.quotes += 1;
            }
            Event::End(TagEnd::BlockQuote(_)) => {
                w.flush();
                w.quotes = w.quotes.saturating_sub(1);
            }
            Event::Start(Tag::List(start)) => {
                w.flush();
                w.lists.push(start);
            }
            Event::End(TagEnd::List(_)) => {
                w.flush();
                w.lists.pop();
            }
            Event::Start(Tag::Item) => {
                let depth = u8::try_from(w.lists.len().saturating_sub(1)).unwrap_or(u8::MAX);
                let item = src[r.start..].trim_start();
                // The marker came from the item's: its number and `.` or `)`, or its bullet.
                let (marker, chars) = match w.lists.last_mut() {
                    Some(Some(n)) => {
                        let written = &item[..item.bytes().take_while(u8::is_ascii_digit).count()];
                        let number = if written.is_empty() { n.to_string() } else { written.to_string() };
                        *n += 1;
                        (format!("{number}. "), written.len() + 1)
                    }
                    _ => ("• ".to_string(), 1),
                };
                let from = src.len() - item.len();
                let len = item.char_indices().nth(chars).map_or(item.len(), |(i, _)| i);
                w.open(LineKind::ListItem { depth });
                w.push_from(&marker, from..from + len);
                w.fresh = true;
            }
            Event::TaskListMarker(done) => {
                if w.fresh {
                    w.restart(if done { "☑ " } else { "☐ " }, r);
                }
            }
            Event::Start(Tag::CodeBlock(_)) => w.open_plain(LineKind::Code),
            Event::Start(Tag::HtmlBlock) => w.open_plain(LineKind::Paragraph),
            Event::End(TagEnd::CodeBlock | TagEnd::HtmlBlock) => {
                if let Some(line) = w.line.as_mut() {
                    line.text.truncate(line.text.trim_end_matches(['\n', '\r']).len());
                    clip(&mut line.src, line.text.len());
                }
                w.flush();
            }
            Event::Start(Tag::TableHead | Tag::TableRow) => {
                w.open_plain(LineKind::Paragraph);
                w.cells = 0;
                w.row = r.start;
            }
            Event::Start(Tag::TableCell) => {
                if w.cells > 0 {
                    // From the end of what the row shows so far, or from its start, to the cell.
                    let from = w.read.max(w.row).min(r.start);
                    w.push_from(" | ", from..r.start);
                }
                w.cells += 1;
            }
            Event::Start(Tag::FootnoteDefinition(_)) => {
                w.open_plain(LineKind::Paragraph);
                let def = src[r.clone()].trim_end();
                w.push_from(def, r.start..r.start + def.len());
                skip_past(&mut evs, TagEnd::FootnoteDefinition);
                w.flush();
            }
            Event::Start(Tag::Image { .. }) => {
                w.inline(&src[r.clone()].replace(['\r', '\n'], " "), r);
                skip_past(&mut evs, TagEnd::Image);
            }
            Event::Text(t) => w.text(src, &t, r),
            Event::Code(t) => w.code(src, &t, r),
            Event::Html(t) => w.inline(&t, r),
            Event::InlineMath(_) | Event::DisplayMath(_) | Event::InlineHtml(_) | Event::FootnoteReference(_) => {
                w.inline(&src[r.clone()], r)
            }
            // A single newline is a line break, as Obsidian shows one by default.
            Event::SoftBreak | Event::HardBreak => w.line_break(r),
            Event::Start(Tag::Strong) => w.mark(Mark::Strong),
            Event::Start(Tag::Emphasis) => w.mark(Mark::Emphasis),
            Event::Start(Tag::Strikethrough) => w.mark(Mark::Strike),
            Event::Start(Tag::Link { link_type, dest_url, .. }) => w.mark(Mark::Link(link_dest(link_type, &dest_url))),
            Event::End(TagEnd::Strong | TagEnd::Emphasis | TagEnd::Strikethrough | TagEnd::Link) => w.piece(Inline::Close),
            Event::End(TagEnd::Heading(_) | TagEnd::TableHead | TagEnd::TableRow | TagEnd::Item)
            | Event::Start(Tag::Table(_))
            | Event::End(TagEnd::Table)
            | Event::Rule => w.flush(),
            // An item's paragraph ending, a cell ending: nothing to write.
            _ => {}
        }
    }
    w.flush();
}

/// Where the code `code` of a code span at `r` in `src` is: inside its fences and, when the parser stripped
/// one, the space or line break at each end.
fn code_source(src: &str, code: &str, r: Range<usize>) -> Range<usize> {
    let span = &src[r.clone()];
    let fence = span.bytes().take_while(|&b| b == b'`').count();
    let Some(inner) = span.get(fence..span.len().saturating_sub(fence)) else { return r };
    let pad = usize::from(
        inner.len() >= 2 && inner.len() > code.len() && inner.starts_with([' ', '\n']) && inner.ends_with([' ', '\n']),
    );
    r.start + fence + pad..r.end - fence - pad
}

/// Skips `evs` past the `end` that closes a tag just started, over any nested in it.
fn skip_past<'a>(evs: &mut impl Iterator<Item = (Event<'a>, Range<usize>)>, end: TagEnd) {
    let mut depth = 1;
    for (ev, _) in evs {
        match ev {
            Event::Start(tag) if tag.to_end() == end => depth += 1,
            Event::End(e) if e == end => {
                depth -= 1;
                if depth == 0 {
                    return;
                }
            }
            _ => {}
        }
    }
}

/// A link's target in the markup: a wikilink's is `WIKI_LINK` and its target, a link to a web address's
/// is the address, and any other link's is `MD_LINK` and its destination. `None` when the destination
/// holds a line break: the link writes its text only.
fn link_dest(link_type: LinkType, dest: &str) -> Option<String> {
    if dest.contains(['\n', '\r']) {
        return None;
    }
    Some(match link_type {
        LinkType::WikiLink { .. } => format!("{WIKI_LINK}{dest}"),
        _ if is_web(dest) => dest.to_string(),
        _ => format!("{MD_LINK}{dest}"),
    })
}

fn is_web(target: &str) -> bool {
    web_scheme(target).is_some()
}

/// The web scheme `target` starts with, lowercase: `http://` or `https://`, written in any case.
fn web_scheme(target: &str) -> Option<&'static str> {
    ["http://", "https://"].into_iter().find(|s| target.get(..s.len()).is_some_and(|t| t.eq_ignore_ascii_case(s)))
}

/// A piece of a line's markup, in order.
enum Inline {
    /// Text, which the markup escapes.
    Text(String),
    /// A code span's code.
    Code(String),
    /// A style or a link starts; `Close` ends the one that started last.
    Open(Mark),
    Close,
}

#[derive(PartialEq, Eq)]
enum Mark {
    Strong,
    Emphasis,
    Strike,
    /// A link to its target (`link_dest`); one with none writes its text only.
    Link(Option<String>),
}

impl Mark {
    fn open(&self, out: &mut String) {
        out.push_str(match self {
            Mark::Strong => "**",
            Mark::Emphasis => "*",
            Mark::Strike => "~~",
            Mark::Link(_) => "[",
        });
    }

    fn close(&self, out: &mut String) {
        match self {
            Mark::Link(target) => {
                out.push_str("](<");
                escape(target.as_deref().unwrap_or_default(), out);
                out.push_str(">)");
            }
            style => style.open(out),
        }
    }
}

/// A line's markup from its `pieces`. A style already open isn't opened again, and at each `\n` every
/// mark open closes before it, innermost first, and opens again after it: Slint's markup misplaces one
/// that crosses a line break. `bold` writes no strong of its own and wraps each `\n`-separated part in
/// `**…**` instead (`emboldened`), as `StyledText` has no font weight.
fn render(pieces: &[Inline], bold: bool) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut part = String::new();
    // The marks open, outermost first, each with whether it is written.
    let mut open: Vec<(&Mark, bool)> = Vec::new();
    for p in pieces {
        match p {
            Inline::Text(t) => {
                for (i, s) in t.split('\n').enumerate() {
                    if i > 0 {
                        close_all(&open, &mut part);
                        parts.push(std::mem::take(&mut part));
                        for (m, _) in open.iter().filter(|(_, written)| *written) {
                            m.open(&mut part);
                        }
                    }
                    escape(s, &mut part);
                }
            }
            Inline::Code(code) => code_span(code, &mut part),
            Inline::Open(m) => {
                let written = match m {
                    Mark::Link(target) => target.is_some(),
                    Mark::Strong if bold => false,
                    style => !open.iter().any(|(o, _)| *o == style),
                };
                if written {
                    m.open(&mut part);
                }
                open.push((m, written));
            }
            Inline::Close => {
                if let Some((m, true)) = open.pop() {
                    m.close(&mut part);
                }
            }
        }
    }
    close_all(&open, &mut part);
    parts.push(part);
    if bold {
        parts.iter().map(|p| emboldened(p)).collect::<Vec<_>>().join("\n")
    } else {
        parts.join("\n")
    }
}

/// Closes the written marks of `open`, innermost first.
fn close_all(open: &[(&Mark, bool)], out: &mut String) {
    for (m, _) in open.iter().rev().filter(|(_, written)| *written) {
        m.close(out);
    }
}

/// `part` wrapped in `**…**`, its leading and trailing white space left outside; one that is all white
/// space as it is.
fn emboldened(part: &str) -> String {
    let body = part.trim();
    if body.is_empty() {
        return part.to_string();
    }
    let lead = &part[..part.len() - part.trim_start().len()];
    let trail = &part[part.trim_end().len()..];
    format!("{lead}**{body}**{trail}")
}

/// Appends `s` with a `\` before each ASCII punctuation character, so the markup reads it as written.
fn escape(s: &str, out: &mut String) {
    // By bytes: no byte of a character outside ASCII is ASCII.
    let mut from = 0;
    for (i, b) in s.bytes().enumerate() {
        if b.is_ascii_punctuation() {
            out.push_str(&s[from..i]);
            out.push('\\');
            from = i;
        }
    }
    out.push_str(&s[from..]);
}

/// Appends a code span of `code`, as written: fences of one more backtick than its longest run of them,
/// with a space inside each when it starts or ends with a backtick, or starts and ends with a space and
/// isn't all spaces (the markup strips one space from each end of such a span).
fn code_span(code: &str, out: &mut String) {
    let longest = code.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest + 1);
    let pad = code.starts_with('`')
        || code.ends_with('`')
        || (code.starts_with(' ') && code.ends_with(' ') && !code.trim_matches(' ').is_empty());
    let space = if pad { " " } else { "" };
    for s in [fence.as_str(), space, code, space, fence.as_str()] {
        out.push_str(s);
    }
}

/// The lines a parse makes, and where in the Markdown it is.
struct Lines<'o> {
    out: &'o mut Vec<Block>,
    /// What the first line written was (`flush`).
    first: &'o mut First,
    /// The line being written.
    line: Option<Draft>,
    /// The line is a list item holding only its marker.
    fresh: bool,
    /// Each open list, innermost last: the number its next item has, `None` for bullets.
    lists: Vec<Option<u64>>,
    /// How many block quotes are open.
    quotes: usize,
    /// The cells written in the table row being written.
    cells: usize,
    /// The Markdown's inline tags (`tag_spans`), and the first one a text still to come may hold.
    tags: Vec<TagSpan>,
    next_tag: usize,
    /// Where in the Markdown the tag whose link is being written ends.
    tag_end: Option<usize>,
    /// Where the Markdown starts in its text run, in which a line's `src` is.
    at: usize,
    /// How far into the Markdown the sources of the text written reach: a `\` past it, just before a text,
    /// escapes the text's first character.
    read: usize,
    /// Where in the Markdown the table row being written starts.
    row: usize,
}

/// A line being written.
struct Draft {
    kind: LineKind,
    text: String,
    /// Its markup's pieces; `None` for a line drawn plain.
    pieces: Option<Vec<Inline>>,
    /// Where in `text` its first line break (soft or hard) is.
    first_break: Option<usize>,
    /// Where its text came from (`Line::src`), in the text run.
    src: Vec<SrcSpan>,
}

impl Draft {
    /// Where its title ends: a paragraph's first `\n`, when that is its first line break (not a `\n` in an
    /// inline's source, such as math's) and there is text on both sides of it.
    fn title_at(&self) -> Option<usize> {
        let at = self.first_break.filter(|&at| self.kind == LineKind::Paragraph && self.text.find('\n') == Some(at))?;
        (!self.text[..at].trim().is_empty() && !self.text[at + 1..].trim().is_empty()).then_some(at)
    }
}

impl Lines<'_> {
    /// Ends the line being written; one with no text is no line. A heading's markup is bold. The first
    /// line, when it has a title (`Draft::title_at`), is two (`split_title`); otherwise, when it is a
    /// paragraph or a list item, its markup is rendered bold too, into `first`, which `parse_blocks` takes
    /// when more blocks follow.
    fn flush(&mut self) {
        if let Some(line) = self.line.take() {
            if !line.text.trim().is_empty() {
                let pieces = line.pieces.as_deref().filter(|_| !line.text.contains(PLAIN_IF));
                let first = self.out.is_empty();
                if let Some(at) = line.title_at().filter(|_| first) {
                    self.out.extend(split_title(&line.text, pieces, &line.src, at).map(Block::Line));
                    self.first.titled = true;
                } else {
                    let heading = matches!(line.kind, LineKind::Heading(_));
                    let markup = pieces.map_or_else(String::new, |p| render(p, heading));
                    if first && matches!(line.kind, LineKind::Paragraph | LineKind::ListItem { .. }) {
                        self.first.bold = pieces.map(|p| render(p, true));
                    }
                    self.out.push(Block::Line(Line { kind: line.kind, text: line.text, markup, src: line.src }));
                }
            }
        }
        self.fresh = false;
        self.tag_end = None;
    }

    /// Starts a line of `kind`, ending the one being written.
    fn open(&mut self, kind: LineKind) {
        self.flush();
        let pieces = Some(Vec::new());
        self.line = Some(Draft { kind, text: String::new(), pieces, first_break: None, src: Vec::new() });
    }

    /// Starts a line of `kind` drawn plain, ending the one being written.
    fn open_plain(&mut self, kind: LineKind) {
        self.flush();
        self.line = Some(Draft { kind, text: String::new(), pieces: None, first_break: None, src: Vec::new() });
    }

    fn in_item(&self) -> bool {
        matches!(self.line, Some(Draft { kind: LineKind::ListItem { .. }, .. }))
    }

    /// A paragraph starts: a list item's first one is the item's line, a later one joins it after a
    /// `\n`; any other starts a line.
    fn paragraph(&mut self) {
        if self.in_item() {
            if !self.fresh {
                self.push("\n");
            }
        } else {
            self.open(self.text_kind());
        }
    }

    /// A paragraph's kind where the parse is.
    fn text_kind(&self) -> LineKind {
        if self.quotes > 0 {
            LineKind::Quote
        } else {
            LineKind::Paragraph
        }
    }

    /// Starts a paragraph, if no line is being written.
    fn begin(&mut self) {
        if self.line.is_none() {
            self.open(self.text_kind());
        }
    }

    /// Adds `s`, which came from `r` in the Markdown, to the line being written, starting a paragraph if
    /// none is.
    fn inline(&mut self, s: &str, r: Range<usize>) {
        self.begin();
        self.push_from(s, r);
    }

    /// A line break, soft or hard, the parser found at `r`: a `\n` in the line being written, starting a
    /// paragraph if none is.
    fn line_break(&mut self, r: Range<usize>) {
        self.begin();
        if let Some(line) = self.line.as_mut() {
            line.first_break.get_or_insert(line.text.len());
        }
        self.push_from("\n", r);
    }

    /// How long the line being written is.
    fn written(&self) -> usize {
        self.line.as_ref().map_or(0, |l| l.text.len())
    }

    /// The `text` bytes of the line being written came from `src` in the Markdown.
    fn came_from(&mut self, text: Range<usize>, src: Range<usize>) {
        self.read = self.read.max(src.end);
        let at = self.at;
        if let Some(line) = self.line.as_mut().filter(|_| !text.is_empty()) {
            line.src.push(SrcSpan { text, src: src.start + at..src.end + at });
        }
    }

    /// Adds `s`, which came from `r` in the Markdown, to the line being written.
    fn push_from(&mut self, s: &str, r: Range<usize>) {
        let from = self.written();
        self.push(s);
        self.came_from(from..self.written(), r);
    }

    fn push(&mut self, s: &str) {
        if let Some(line) = self.line.as_mut() {
            line.text.push_str(s);
            if let Some(pieces) = line.pieces.as_mut() {
                match pieces.last_mut() {
                    Some(Inline::Text(t)) => t.push_str(s),
                    _ => pieces.push(Inline::Text(s.to_string())),
                }
            }
        }
        self.fresh = false;
    }

    /// Adds `p` to the markup of the line being written, if it has markup.
    fn piece(&mut self, p: Inline) {
        if let Some(pieces) = self.line.as_mut().and_then(|l| l.pieces.as_mut()) {
            pieces.push(p);
        }
    }

    /// Replaces the line's text so far (a list item's marker) with `s`, which came from `r` in the Markdown.
    fn restart(&mut self, s: &str, r: Range<usize>) {
        if let Some(line) = self.line.as_mut() {
            line.text = s.to_string();
            line.src.clear();
            if let Some(pieces) = line.pieces.as_mut() {
                *pieces = vec![Inline::Text(s.to_string())];
            }
        }
        self.came_from(0..s.len(), r);
    }

    /// A style or a link starts, starting a paragraph if none is.
    fn mark(&mut self, m: Mark) {
        self.begin();
        self.piece(Inline::Open(m));
    }

    /// A code span the parser found at `r` in `src`, starting a paragraph if none is. Its code came from
    /// inside its fences (`code_source`).
    fn code(&mut self, src: &str, code: &str, r: Range<usize>) {
        self.begin();
        let from = self.written();
        if let Some(line) = self.line.as_mut() {
            line.text.push_str(code);
        }
        self.piece(Inline::Code(code.to_string()));
        self.fresh = false;
        self.came_from(from..self.written(), code_source(src, code, r));
    }

    /// A text the parser found at `r` in `src`, starting a paragraph if none is (`tagged`). It came from
    /// `r`; when it escapes its first character, that came from the escape, its `\` too, which is in no
    /// event's source: the parser starts the text after it.
    fn text(&mut self, src: &str, t: &str, r: Range<usize>) {
        self.begin();
        let from = self.written();
        let escaped = r.start > self.read
            && src[..r.start].ends_with('\\')
            && t.chars().next().is_some_and(|c| c.is_ascii_punctuation() && src[r.start..].starts_with(c));
        self.tagged(src, t, r.clone());
        if escaped {
            self.came_from(from..from + 1, r.start - 1..r.start + 1);
            self.came_from(from + 1..self.written(), r.start + 1..r.end);
        } else {
            self.came_from(from..self.written(), r);
        }
    }

    /// Adds a text the parser found at `r` in `src` to the line being written. Where `src` holds it as
    /// written, each inline tag in it (`tags`) is a link to the tag's page; a tag the parser split over
    /// several texts carries on into the next.
    fn tagged(&mut self, src: &str, t: &str, r: Range<usize>) {
        let markup = matches!(self.line, Some(Draft { pieces: Some(_), .. }));
        if !markup || src.get(r.clone()) != Some(t) {
            self.push(t);
            return;
        }
        let mut at = r.start;
        while at < r.end {
            if let Some(end) = self.tag_end {
                let to = end.min(r.end);
                self.push(&src[at..to]);
                at = to;
                if to == end {
                    self.piece(Inline::Close);
                    self.tag_end = None;
                }
                continue;
            }
            // Past the tags in text never written (a footnote definition's).
            while self.tags.get(self.next_tag).is_some_and(|s| s.range.start < at) {
                self.next_tag += 1;
            }
            match self.tags.get(self.next_tag).filter(|s| s.range.start < r.end) {
                Some(tag) => {
                    let (start, end) = (tag.range.start, tag.range.end);
                    let target = format!("{TAG_LINK}{}", tag.key);
                    self.next_tag += 1;
                    self.push(&src[at..start]);
                    self.piece(Inline::Open(Mark::Link(Some(target))));
                    self.tag_end = Some(end);
                    at = start;
                }
                None => {
                    self.push(&src[at..r.end]);
                    at = r.end;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::pictures::{parse_picture_line, Form};

    fn none(_: &str) -> Option<(PictureLine, PathBuf)> {
        None
    }

    /// Every line `parse_picture_line` accepts, with a made-up path.
    fn all(line: &str) -> Option<(PictureLine, PathBuf)> {
        parse_picture_line(line).map(|p| {
            let path = PathBuf::from("pics").join(&p.target);
            (p, path)
        })
    }

    fn line(kind: LineKind, text: &str) -> Block {
        Block::Line(Line::plain(kind, text))
    }

    /// `parse_blocks` with every line's `markup` cleared, for the tests that pin kinds and text.
    fn texts(body: &str, classify: &dyn Fn(&str) -> Option<(PictureLine, PathBuf)>) -> Vec<Block> {
        let mut blocks = parse_blocks(body, classify).blocks;
        for b in &mut blocks {
            if let Block::Line(l) = b {
                l.markup.clear();
            }
        }
        blocks
    }

    /// Each line's `markup`.
    fn marks(body: &str) -> Vec<String> {
        parse_blocks(body, &none)
            .blocks
            .into_iter()
            .filter_map(|b| match b {
                Block::Line(l) => Some(l.markup),
                Block::Picture { .. } => None,
            })
            .collect()
    }

    fn para(text: &str) -> Block {
        line(LineKind::Paragraph, text)
    }

    fn item(depth: u8, text: &str) -> Block {
        line(LineKind::ListItem { depth }, text)
    }

    fn day(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    #[test]
    fn each_markdown_block_is_one_line() {
        let body = "# Title\n\npara one\nstill one\n\n- a\n  - b\n1. c\n- [ ] d\n- [x] e\n\n> quote\n\n```rust\nfn x() {}\n```\n";
        assert_eq!(
            texts(body, &none),
            [
                line(LineKind::Heading(1), "Title"),
                para("para one\nstill one"),
                item(0, "• a"),
                item(1, "• b"),
                item(0, "1. c"),
                item(0, "☐ d"),
                item(0, "☑ e"),
                line(LineKind::Quote, "quote"),
                line(LineKind::Code, "fn x() {}"),
            ]
        );
    }

    #[test]
    fn inline_markup_drops_to_its_text() {
        let body = "**bold** _it_ `code` [GC](../a.md) [[Daily/Log|log]] ~~x~~ #tag";
        assert_eq!(texts(body, &none), [para("bold it code GC log x #tag")]);
    }

    #[test]
    fn a_picture_line_is_a_block_at_its_place() {
        let body = "text\n\n![](n.assets/screen-1.png)\nmore\n![[diagram.png|300]]\n";
        let shot = PictureLine { alt: String::new(), target: "n.assets/screen-1.png".into(), width: None, form: Form::Markdown };
        let diagram = PictureLine { alt: String::new(), target: "diagram.png".into(), width: Some(300), form: Form::Wiki };
        assert_eq!(
            texts(body, &all),
            [
                para("text"),
                Block::Picture { pic: shot, path: PathBuf::from("pics").join("n.assets/screen-1.png") },
                para("more"),
                Block::Picture { pic: diagram, path: PathBuf::from("pics").join("diagram.png") },
            ]
        );
    }

    #[test]
    fn an_image_that_is_no_picture_keeps_its_source_text() {
        assert_eq!(texts("![](n.assets/gone.png)", &none), [para("![](n.assets/gone.png)")]);
        assert_eq!(texts("see ![x](a.png) here", &all), [para("see ![x](a.png) here")]);
    }

    #[test]
    fn a_picture_line_in_code_stays_code() {
        assert_eq!(texts("```\n![](a.png)\n```", &all), [line(LineKind::Code, "![](a.png)")]);
    }

    #[test]
    fn mixed_line_endings_show_no_pictures() {
        let blocks = parse_blocks("a\r\n![](a.png)\nb", &all).blocks;
        assert!(!blocks.is_empty());
        assert!(!blocks.iter().any(|b| matches!(b, Block::Picture { .. })), "{blocks:?}");
    }

    #[test]
    fn an_ordered_item_keeps_its_number_as_written() {
        assert_eq!(texts("3. x\n4. y", &none), [item(0, "3. x"), item(0, "4. y")]);
        assert_eq!(texts("1. a\n1. b", &none), [item(0, "1. a"), item(0, "1. b")]);
    }

    #[test]
    fn a_hard_break_is_a_line_break_in_the_line() {
        assert_eq!(texts("x\n\na  \nb\\\nc", &none), [para("x"), para("a\nb\nc")]);
    }

    #[test]
    fn a_single_newline_is_a_line_break() {
        // Past the first line, which is a title (`the_first_line_is_its_own_title_line`).
        assert_eq!(texts("x\n\na\nb\nc", &none), [para("x"), para("a\nb\nc")]);
        // In a list item and a quote too.
        assert_eq!(texts("- a\n  b\n\n> c\n> d", &none), [item(0, "• a\nb"), line(LineKind::Quote, "c\nd")]);
        // Not in a code span, whose newline is a space (CommonMark): its text and markup break alike.
        assert_eq!(texts("x\n\n`a\nb` c\nd", &none), [para("x"), para("a b c\nd")]);
        assert_eq!(marks("x\n\n`a\nb` c\nd"), [r"**x**", "`a b` c\nd"]);
    }

    #[test]
    fn a_style_across_a_single_newline_closes_and_reopens() {
        // As across a hard break.
        let body = concat!(r"x", "\n\n", r"**a", "\n", r"b** c");
        assert_eq!(marks(body), [r"**x**", concat!(r"**a**", "\n", r"**b** c")]);
        assert_eq!(marks(body), marks(&body.replace("**a\n", "**a  \n")));
    }

    #[test]
    fn crlf_breaks_as_lf() {
        assert_eq!(texts("x\r\n\r\na\r\nb", &none), [para("x"), para("a\nb")]);
        assert_eq!(marks("x\r\n\r\na\r\nb"), [r"**x**", "a\nb"]);
    }

    fn styled(kind: LineKind, text: &str, markup: &str) -> Block {
        Block::Line(Line { kind, text: text.into(), markup: markup.into(), src: Vec::new() })
    }

    fn titled(blocks: Vec<Block>) -> NoteBlocks {
        NoteBlocks { blocks, titled: true }
    }

    fn untitled(blocks: Vec<Block>) -> NoteBlocks {
        NoteBlocks { blocks, titled: false }
    }

    #[test]
    fn the_first_line_is_its_own_title_line() {
        assert_eq!(
            parse_blocks("Title\nbody\nmore", &none),
            titled(vec![
                styled(LineKind::Paragraph, "Title", r"**Title**"),
                styled(LineKind::Paragraph, "body\nmore", "body\nmore"),
            ])
        );
        // A style crossing the break: each half balanced, the title's bold its own.
        assert_eq!(
            parse_blocks(concat!(r"**a", "\n", r"b** c"), &none),
            titled(vec![styled(LineKind::Paragraph, "a", r"**a**"), styled(LineKind::Paragraph, "b c", r"**b** c")])
        );
        // With more blocks after it, only the title is bold.
        assert_eq!(
            parse_blocks(concat!(r"Title *x", "\n", r"y* z", "\n\n", r"next"), &none),
            titled(vec![
                styled(LineKind::Paragraph, "Title x", r"**Title *x***"),
                styled(LineKind::Paragraph, "y z", r"*y* z"),
                styled(LineKind::Paragraph, "next", r"next"),
            ])
        );
        // A hard break makes a title as a soft one does; math before the break is the title's.
        assert_eq!(parse_blocks("Title  \nbody", &none), parse_blocks("Title\nbody", &none));
        assert_eq!(texts("$$x$$\nbody", &none), [para("$$x$$"), para("body")]);
        // No title: no paragraph first, or one that doesn't break, or a picture first.
        for (body, blocks) in [
            ("one line\n\nnext", vec![para("one line"), para("next")]),
            ("- a\n  b", vec![item(0, "• a\nb")]),
            ("# H\nbody", vec![line(LineKind::Heading(1), "H"), para("body")]),
            ("> a\n> b", vec![line(LineKind::Quote, "a\nb")]),
            ("```\na\nb\n```", vec![line(LineKind::Code, "a\nb")]),
            ("only", vec![para("only")]),
        ] {
            assert_eq!(untitled(texts(body, &none)), untitled(blocks), "{body:?}");
            assert!(!parse_blocks(body, &none).titled, "{body:?}");
        }
        let pic_first = parse_blocks("![](a.png)\n\nTitle\nbody", &all);
        assert!(!pic_first.titled && matches!(&pic_first.blocks[1], Block::Line(l) if l.text == "Title\nbody"));
    }

    /// A line's typed lines count one each, and its first few cut text and markup alike: a style crossing the cut
    /// closes before it.
    #[test]
    fn a_lines_first_lines_cut_its_text_and_markup_alike() {
        let blocks = parse_blocks(concat!(r"x", "\n\n", r"**a", "\n", r"b", "\n", r"c** d"), &none).blocks;
        let Block::Line(l) = &blocks[1] else { panic!("{blocks:?}") };
        assert_eq!((l.line_count(), Line::plain(LineKind::Paragraph, "one").line_count()), (3, 1));
        let two = l.first_lines(2);
        assert_eq!((two.text.as_str(), two.markup.as_str()), ("a\nb", concat!(r"**a**", "\n", r"**b**")));
        assert_eq!(l.first_lines(0).text, "a", "one line at least");
        assert_eq!(&l.first_lines(3), l);
        // Markup that doesn't break where the text does is dropped: the line is drawn plain.
        let odd = Line { kind: LineKind::Paragraph, text: "a\nb".into(), markup: "a b".into(), src: Vec::new() };
        assert_eq!(odd.first_lines(1), Line::plain(LineKind::Paragraph, "a"));
    }

    /// Only a paragraph's own line break makes a title: an HTML block, display math or a footnote definition first in a
    /// note breaks in its source, and is neither split nor bold.
    #[test]
    fn a_first_html_block_math_or_footnote_has_no_title() {
        for (body, text, markup) in [
            ("<div>\na\n</div>", "<div>\na\n</div>", ""),
            ("$$\nx\n$$", "$$\nx\n$$", "\\$\\$\nx\n\\$\\$"),
            ("[^1]: a\n    b", "[^1]: a\n    b", ""),
        ] {
            let whole = untitled(vec![styled(LineKind::Paragraph, text, markup)]);
            assert_eq!(parse_blocks(body, &none), whole, "{body:?}");
        }
    }

    #[test]
    fn a_loose_items_later_paragraph_joins_its_line() {
        assert_eq!(texts("- a\n\n  second\n- [x] b\n\n  more", &none), [item(0, "• a\nsecond"), item(0, "☑ b\nmore")]);
    }

    #[test]
    fn a_nested_image_goes_with_the_image_around_it() {
        assert_eq!(texts("![a ![b](y.png) c](x.png) after", &all), [para("![a ![b](y.png) c](x.png) after")]);
    }

    #[test]
    fn a_table_is_a_line_per_row() {
        assert_eq!(texts("|a|b|\n|-|-|\n|1|2|", &none), [para("a | b"), para("1 | 2")]);
    }

    #[test]
    fn html_math_and_footnotes_keep_their_source_and_a_rule_is_no_line() {
        let body = "<div>\nh\n</div>\n\na <b>x</b> $y^2$\n\n$$z$$\n\n---\n\nnote[^1]\n\n[^1]: the note\n";
        assert_eq!(
            texts(body, &none),
            [para("<div>\nh\n</div>"), para("a <b>x</b> $y^2$"), para("$$z$$"), para("note[^1]"), para("[^1]: the note")]
        );
    }

    #[test]
    fn append_markers_are_their_own_lines() {
        assert_eq!(
            texts("a\n\n*+ 2026-11-07 10:15*\nb", &none),
            [para("a"), line(LineKind::AppendMark, "2026-11-07 10:15"), para("b")]
        );
    }

    #[test]
    fn the_appended_section_is_that_days_text_only() {
        let body = "a\n\n*+ 2026-11-07 10:15*\nb\n\n*+ 2026-11-08 09:00*\nc\n\n*+ 2026-11-07 18:00*\nd";
        assert_eq!(appended_section(body, day("2026-11-07")).as_deref(), Some("b\n\nd"));
        assert_eq!(appended_section(body, day("2026-11-09")), None);
        // A CRLF body's sections join with its own line ending, so its pictures still split.
        let crlf = body.replace('\n', "\r\n").replace("\r\nd", "\r\n![](d.png)");
        let section = appended_section(&crlf, day("2026-11-07")).unwrap();
        assert_eq!(section, "b\r\n\r\n![](d.png)");
        assert!(parse_blocks(&section, &all).blocks.iter().any(|b| matches!(b, Block::Picture { .. })));
    }

    #[test]
    fn an_empty_or_whitespace_body_has_no_lines() {
        for body in ["", "\n", "  \n\n\t\n", "\r\n\r\n"] {
            assert_eq!(texts(body, &all), [], "{body:?}");
        }
    }

    #[test]
    fn each_style_is_kept() {
        let body = r"**bold** _it_ ~~gone~~ `code`";
        assert_eq!(marks(body), [r"**bold** *it* ~~gone~~ `code`"]);
        assert_eq!(texts(body, &none), [para("bold it gone code")]);
    }

    #[test]
    fn styles_nest() {
        let body = r"***both*** and **a `b` c**";
        assert_eq!(marks(body), [body]);
        assert_eq!(texts(body, &none), [para("both and a b c")]);
        assert_eq!(marks(r"*a _b_ c*"), [r"*a b c*"]);
        assert_eq!(texts(r"*a _b_ c*", &none), [para("a b c")]);
    }

    #[test]
    fn literal_characters_stay_literal() {
        let body = r"2 \* 3 < 4 & a_b [x] 50% \\ end";
        assert_eq!(marks(body), [r"2 \* 3 \< 4 \& a\_b \[x\] 50\% \\ end"]);
        assert_eq!(texts(body, &none), [para(r"2 * 3 < 4 & a_b [x] 50% \ end")]);
    }

    #[test]
    fn an_unclosed_style_is_text() {
        assert_eq!(marks(r"**bold"), [r"\*\*bold"]);
        assert_eq!(texts(r"**bold", &none), [para("**bold")]);
    }

    #[test]
    fn a_line_start_marker_stays_text() {
        assert_eq!(marks(r"\# not a heading"), [r"\# not a heading"]);
        assert_eq!(texts(r"\# not a heading", &none), [para("# not a heading")]);
        assert_eq!(marks(r"1\. not a list"), [r"1\. not a list"]);
        assert_eq!(texts(r"1\. not a list", &none), [para("1. not a list")]);
    }

    #[test]
    fn a_code_span_keeps_its_backticks() {
        let body = r"`` a`b ``";
        assert_eq!(marks(body), [r"``a`b``"]);
        assert_eq!(texts(body, &none), [para("a`b")]);
    }

    #[test]
    fn html_math_and_footnotes_show_as_written() {
        let body = concat!(r"x", "\n\n", r"a <u>b</u> $x^2$ c[^1]", "\n\n", r"[^1]: note");
        assert_eq!(marks(body), [r"**x**", r"a \<u\>b\<\/u\> \$x\^2\$ c\[\^1\]", ""]);
        assert_eq!(texts(body, &none), [para("x"), para("a <u>b</u> $x^2$ c[^1]"), para("[^1]: note")]);
    }

    #[test]
    fn an_image_in_a_line_shows_as_written() {
        let body = r"see ![x](a.png) here";
        assert_eq!(marks(body), [r"see \!\[x\]\(a\.png\) here"]);
        assert_eq!(texts(body, &none), [para("see ![x](a.png) here")]);
    }

    #[test]
    fn links_carry_their_targets() {
        for (body, mark, text) in [
            (r"[GC](../a.md)", r"[GC](<notrino\-link\:m\:\.\.\/a\.md>)", "GC"),
            (r"[[Daily/Log|log]]", r"[log](<notrino\-link\:w\:Daily\/Log>)", "log"),
            (r"[site](https://example.com/a_b)", r"[site](<https\:\/\/example\.com\/a\_b>)", "site"),
            (r"[site](HTTPS://x.y)", r"[site](<HTTPS\:\/\/x\.y>)", "site"),
            (r"[mail](mailto:x@y.z)", r"[mail](<notrino\-link\:m\:mailto\:x\@y\.z>)", "mail"),
        ] {
            assert_eq!(marks(body), [mark], "{body}");
            assert_eq!(texts(body, &none), [para(text)], "{body}");
        }
    }

    #[test]
    fn an_inline_tag_is_a_link_to_its_page() {
        let body = r"see #Work/sub now `#code` [#in](x.md)";
        assert_eq!(
            marks(body),
            [r"see [\#Work\/sub](<notrino\-tag\:work\/sub>) now `#code` [\#in](<notrino\-link\:m\:x\.md>)"]
        );
        assert_eq!(texts(body, &none), [para("see #Work/sub now #code #in")]);
    }

    #[test]
    fn a_heading_is_bold() {
        let body = r"# Title *x* **y**";
        assert_eq!(marks(body), [r"**Title *x* y**"]);
        assert_eq!(texts(body, &none), [line(LineKind::Heading(1), "Title x y")]);
    }

    #[test]
    fn the_first_line_of_several_is_bold() {
        let body = concat!(r"first *x*", "\n\n", r"second");
        assert_eq!(marks(body), [r"**first *x***", r"second"]);
        assert_eq!(texts(body, &none), [para("first x"), para("second")]);
        assert_eq!(marks(r"only"), [r"only"]);
        assert_eq!(texts(r"only", &none), [para("only")]);
        let body = concat!(r"- a", "\n", r"- b");
        assert_eq!(marks(body), [r"**• a**", r"• b"]);
        assert_eq!(texts(body, &none), [item(0, "• a"), item(0, "• b")]);
        let body = concat!(r"> q", "\n\n", r"b");
        assert_eq!(marks(body), [r"q", r"b"]);
        assert_eq!(texts(body, &none), [line(LineKind::Quote, "q"), para("b")]);
    }

    #[test]
    fn styles_close_and_reopen_around_a_line_break() {
        let body = concat!(r"x", "\n\n", r"**a", "  \n", r"b** c");
        assert_eq!(marks(body), [r"**x**", concat!(r"**a**", "\n", r"**b** c")]);
        assert_eq!(texts(body, &none), [para("x"), para("a\nb c")]);
        let body = concat!(r"x", "\n\n", r"[a", "  \n", r"b](y.md)");
        assert_eq!(
            marks(body),
            [r"**x**", concat!(r"[a](<notrino\-link\:m\:y\.md>)", "\n", r"[b](<notrino\-link\:m\:y\.md>)")]
        );
        assert_eq!(texts(body, &none), [para("x"), para("a\nb")]);
        let body = concat!(r"- a", "\n\n", r"  second", "\n", r"- b");
        assert_eq!(marks(body), [concat!(r"**• a**", "\n", r"**second**"), r"• b"]);
        assert_eq!(texts(body, &none), [item(0, "• a\nsecond"), item(0, "• b")]);
    }

    #[test]
    fn some_lines_carry_no_markup() {
        let body = concat!("```\n", r"**x**", "\n```");
        assert_eq!(marks(body), [""]);
        assert_eq!(texts(body, &none), [line(LineKind::Code, "**x**")]);
        let body = concat!(r"|a|**b**|", "\n", r"|-|-|", "\n", r"|1|2|", "\n\n", r"after");
        assert_eq!(marks(body), ["", "", r"after"]);
        assert_eq!(texts(body, &none), [para("a | b"), para("1 | 2"), para("after")]);
        let body = concat!(r"a", "\n\n", r"*+ 2026-11-07 10:15*", "\n", r"b");
        assert_eq!(marks(body), [r"**a**", "", r"b"]);
        assert_eq!(texts(body, &none), [para("a"), line(LineKind::AppendMark, "2026-11-07 10:15"), para("b")]);
        let body = r"a `](<notrino` b";
        assert_eq!(marks(body), [""]);
        assert_eq!(texts(body, &none), [para("a ](<notrino b")]);
    }

    #[test]
    fn two_emphases_back_to_back_are_written_as_they_come() {
        // Slint reads this as one emphasis; the app falls back to the plain line when it can't take one.
        assert_eq!(marks(r"_a_*b*"), [r"*a**b*"]);
        assert_eq!(texts(r"_a_*b*", &none), [para("ab")]);
    }

    #[test]
    fn tag_links_take_their_color() {
        let m = r"see [\#Work\/sub](<notrino\-tag\:work\/sub>) now";
        let color = |k: &str| (k == "work/sub").then(|| "#aabbcc".to_string());
        assert_eq!(color_tags(m, &color), r##"see <font color="#aabbcc">[\#Work\/sub](<notrino\-tag\:work\/sub>)</font> now"##);
        assert_eq!(color_tags(m, &|_| None), m);
        assert_eq!(color_tags("no *tags* here", &color), "no *tags* here");
    }

    #[test]
    fn a_tag_links_target_is_the_markups() {
        let mut target = String::from("](<");
        escape(TAG_LINK, &mut target);
        assert_eq!(TAG_TARGET, target);
    }

    #[test]
    fn a_lines_tag_keys_read_back() {
        let m = marks("**see #Work/sub** and [GC](../a.md), #art, #ART and `#code`").remove(0);
        assert_eq!(tag_keys(&m), ["work/sub", "art", "art"]);
        assert!(tag_keys("no *tags* here").is_empty());
    }

    /// A row's links are colored text that takes no click: a link's text in the link color, a tag's in its own.
    #[test]
    fn unlink_keeps_link_text_in_its_color() {
        let l = nth_line("Read [Slint docs](https://slint.dev) about #art", &none, 0);
        let out = unlink(&color_tags(&l.markup, &|_| Some("#c6b1f0".into())), "#ced5dc");
        assert!(!out.contains("](<"), "{out}");
        assert_eq!(out.matches(r##"<font color="#ced5dc">"##).count(), 1, "{out}");
        assert_eq!(out.matches(r##"<font color="#c6b1f0">"##).count(), 1, "{out}");
        assert_eq!(out, r##"Read <font color="#ced5dc">Slint docs</font> about <font color="#c6b1f0">\#art</font>"##);
    }

    /// Styles in a link stay inside its color; a code span is as written, though it looks like a link; with no link
    /// color a link is its bare text.
    #[test]
    fn unlink_leaves_styles_and_code_as_they_are() {
        let m = marks("**[bold *site*](https://x.y)** and `[a](<b>)` and [[Log]]").remove(0);
        assert_eq!(unlink(&m, "#123456"), r##"**<font color="#123456">bold *site*</font>** and `[a](<b>)` and <font color="#123456">Log</font>"##);
        assert_eq!(unlink(&m, ""), r"**bold *site*** and `[a](<b>)` and Log");
        assert_eq!(unlink(r"no \[link\] here", "#123456"), r"no \[link\] here");
    }

    #[test]
    fn a_clicked_target_reads_back() {
        assert_eq!(link_target("notrino-tag:work/sub"), LinkTarget::Tag("work/sub".into()));
        assert_eq!(link_target("notrino-link:w:Daily/Log"), LinkTarget::Note { wiki: true, dest: "Daily/Log".into() });
        assert_eq!(link_target("notrino-link:m:../a.md"), LinkTarget::Note { wiki: false, dest: "../a.md".into() });
        assert_eq!(link_target("https://example.com/a_b"), LinkTarget::Web("https://example.com/a_b".into()));
        assert_eq!(link_target("http://x.y"), LinkTarget::Web("http://x.y".into()));
        // A scheme is read whatever its case, and given back lowercase.
        assert_eq!(link_target("HTTPS://x.y"), LinkTarget::Web("https://x.y".into()));
        assert_eq!(link_target("Http://x.y/A_b"), LinkTarget::Web("http://x.y/A_b".into()));
        for other in ["mailto:x@y.z", "ftp://x.y", "notrino-link:x:y", ""] {
            assert_eq!(link_target(other), LinkTarget::Other, "{other}");
        }
    }

    #[test]
    fn a_megabyte_body_parses_under_200ms() {
        // A long note as Obsidian holds one: ~5,000 paragraphs of tagged prose, with a heading, a list and a
        // picture every 50 and an append marker and a code block every 100.
        let prose = "Lorem ipsum dolor sit amet, **consectetur** adipiscing elit, sed do [[eiusmod]] tempor incididunt \
                     ut labore et dolore magna aliqua #tag. Ut enim ad minim veniam, quis nostrud exercitation.\n\n";
        let mut body = String::new();
        let mut n = 0;
        while body.len() < 1_000_000 {
            if n % 50 == 0 {
                body.push_str("## Section\n\n- item\n- [ ] task\n  - nested\n\n![](n.assets/screen-1.png)\n\n");
            }
            if n % 100 == 0 {
                body.push_str("*+ 2026-11-07 10:15*\n```\ncode\n```\n\n");
            }
            body.push_str(prose);
            n += 1;
        }
        let blocks = parse_blocks(&body, &all).blocks;
        assert!(blocks.iter().any(|b| matches!(b, Block::Picture { .. })));
        assert!(blocks.iter().any(|b| matches!(b, Block::Line(Line { kind: LineKind::AppendMark, .. }))));
        // Best of 3: other tests compete for the CPU.
        let el = (0..3)
            .map(|_| {
                let t = std::time::Instant::now();
                assert!(!parse_blocks(&body, &all).blocks.is_empty());
                t.elapsed()
            })
            .min()
            .unwrap();
        eprintln!("1MB parse_blocks (best of 3): {el:?}");
        let limit = crate::fixtures::time_limit(200);
        assert!(el < limit, "{el:?} (limit {limit:?})");
    }

    /// The `n`th line of `body`'s blocks, pictures found by `classify`.
    fn nth_line(body: &str, classify: &dyn Fn(&str) -> Option<(PictureLine, PathBuf)>, n: usize) -> Line {
        let blocks = parse_blocks(body, classify).blocks;
        let line = blocks
            .iter()
            .filter_map(|b| match b {
                Block::Line(l) => Some(l),
                Block::Picture { .. } => None,
            })
            .nth(n);
        line.cloned().unwrap_or_else(|| panic!("{body:?} has no line {n}: {blocks:?}"))
    }

    /// Where in `body` the last `needle` in its `line`th line came from.
    fn src_of(body: &str, line: usize, needle: &str) -> usize {
        let l = nth_line(body, &none, line);
        let at = l.text.rfind(needle).unwrap_or_else(|| panic!("{needle:?} isn't in {:?}", l.text));
        l.source_at(at)
    }

    #[test]
    fn source_maps_each_line_to_the_body() {
        let trip = "Cabin weekend\n**Pack** it\nbuy fuel";
        let list = "- oat milk\n- coffee";
        for (body, line, needle) in [
            ("plain words", 0, "words"),
            ("a **bold** b", 0, "bold"),
            // The last: `" b"` is in `" bold"` too.
            ("a **bold** b", 0, " b"),
            (trip, 0, "weekend"),
            (trip, 1, "it"),
            (trip, 1, "buy"),
            (list, 0, "milk"),
            (list, 1, "coffee"),
            ("## Food\n", 0, "Food"),
            ("the `dark roast` x", 0, "roast"),
            ("x\n\none\ntwo", 1, "two"),
            ("see [[Trip notes]] now", 0, "notes"),
            ("> Sam has the canoe", 0, "canoe"),
        ] {
            assert_eq!(src_of(body, line, needle), body.rfind(needle).unwrap(), "{body:?} {needle:?}");
        }
    }

    #[test]
    fn a_line_ends_where_its_text_ends() {
        let l = nth_line("a **bold**", &none, 0);
        assert_eq!((l.text.as_str(), l.source_at(6)), ("a bold", 8));
    }

    #[test]
    fn an_escape_maps_to_its_backslash() {
        let l = nth_line(r"a \*b", &none, 0);
        assert_eq!(l.text, "a *b");
        assert_eq!((l.source_at(2), l.source_at(3)), (2, 4));
    }

    #[test]
    fn a_run_after_a_picture_maps_into_the_whole_body() {
        let body = "one\n![](a.png)\ntwo three";
        assert!(matches!(parse_blocks(body, &all).blocks[1], Block::Picture { .. }));
        let l = nth_line(body, &all, 1);
        assert_eq!(l.source_at(l.text.find("three").unwrap()), body.find("three").unwrap());
    }

    #[test]
    fn a_line_after_an_append_marker_maps_into_the_whole_body() {
        let body = "a\n\n*+ 2026-11-07 10:15*\nbuy fuel";
        assert_eq!(note::append_markers(body).len(), 1);
        assert_eq!(src_of(body, 2, "fuel"), body.find("fuel").unwrap());
        // The marker's line maps to its line.
        let mark = nth_line(body, &none, 1);
        assert_eq!(mark.kind, LineKind::AppendMark);
        let line = body.find("*+").unwrap()..body.find("\nbuy").unwrap();
        assert_eq!((mark.source_at(0), mark.source_at(mark.text.len())), (line.start, line.end));
    }

    /// `body.is_char_boundary` of where each character of each of its lines, and each line's end, came from.
    fn assert_carets_are_char_boundaries(body: &str) {
        for b in parse_blocks(body, &none).blocks {
            let Block::Line(l) = b else { continue };
            for at in l.text.char_indices().map(|(i, _)| i).chain([l.text.len()]) {
                let src = l.source_at(at);
                assert!(body.is_char_boundary(src), "{body:?}: {:?} at {at} came from {src}", l.text);
            }
        }
    }

    #[test]
    fn every_caret_is_a_char_boundary() {
        let body = "café **naïve** 🙂 ok\n\n- 日本語 です";
        assert_carets_are_char_boundaries(body);
        assert_eq!(src_of(body, 0, "ok"), body.find("ok").unwrap());
    }

    /// A CRLF body's runs break their lines with `\n` (`Column::split`): each `\r\n` still maps to the body's own
    /// bytes, inside a line as across lines. So does a body of mixed line endings, which is parsed as it is.
    #[test]
    fn a_crlf_body_maps_to_its_own_bytes() {
        let lf = concat!(
            "Cabin weekend\n**Pack** it\nbuy fuel\n\n```\nfn x() {}\nfn y() {}\n```\n\n",
            "- 日本語 です\n![](a.png)\nnaïve 🙂 ok"
        );
        let crlf = lf.replace('\n', "\r\n");
        let mixed = lf.replacen('\n', "\r\n", 1);
        for body in [&crlf, &mixed] {
            assert_carets_are_char_boundaries(body);
            let blocks = parse_blocks(body, &all).blocks;
            for needle in ["buy", "fuel", "y()", "です", "ok"] {
                let (l, at) = blocks
                    .iter()
                    .find_map(|b| match b {
                        Block::Line(l) => l.text.find(needle).map(|at| (l, at)),
                        Block::Picture { .. } => None,
                    })
                    .unwrap_or_else(|| panic!("{body:?}: no line holds {needle:?}"));
                assert_eq!(l.source_at(at), body.find(needle).unwrap(), "{body:?} {needle:?}");
            }
        }
    }

    /// Text shown as written maps character for character: code, math, HTML, an image, a footnote, a table's cell.
    #[test]
    fn text_shown_as_written_maps_as_written() {
        let body = concat!(
            "x\n\n```\nfn x() {}\n```\n\na $y^2$ <b>z</b> ![i](a.png) w[^1] v\n\n|c|d|\n|-|-|\n\n",
            "<div>\nh ñ\n</div>\n\n$$z$$\n\n[^1]: the note\n"
        );
        assert_carets_are_char_boundaries(body);
        for (line, needle) in [
            (1, "x() {}"),
            (2, "^2"),
            (2, "b>z"),
            (2, "(a.png"),
            (2, "1] v"),
            (3, "d"),
            (4, "h ñ"),
            (4, "/div"),
            (5, "z$$"),
            (6, "note"),
        ] {
            assert_eq!(src_of(body, line, needle), body.find(needle).unwrap(), "{needle:?}");
        }
        // A code block's line ends at its code's end, not past its line break.
        let code = nth_line(body, &none, 1);
        assert_eq!(code.source_at(code.text.len()), body.find("}\n```").unwrap() + 1);
    }

    /// A line that shows only what the parse makes of a marker still maps to its place in the body, not to its top:
    /// an empty bullet, numbered or task item, an item whose text is all in its nested list, a row of empty cells.
    #[test]
    fn a_line_of_only_a_marker_maps_to_its_marker() {
        for (body, line, marker) in [
            ("x\n\n- \n", 1, "- "),
            ("x\n\n3.\n", 1, "3."),
            ("x\n\n- [ ] \n", 1, "[ ]"),
            ("-\n  - b", 0, "-\n"),
            ("|a|b|\n|-|-|\n| | |", 1, "| | |"),
        ] {
            let l = nth_line(body, &none, line);
            assert_eq!(l.source_at(0), body.find(marker).unwrap(), "{body:?}: {:?}", l.text);
            assert_carets_are_char_boundaries(body);
            for b in parse_blocks(body, &none).blocks {
                assert!(matches!(&b, Block::Line(l) if !l.src.is_empty()), "{body:?}: {b:?}");
            }
        }
    }

    #[test]
    fn a_lines_first_lines_keep_the_spans_inside_their_cut() {
        let body = "x\n\n**a\nb\nc** d";
        let two = nth_line(body, &none, 1).first_lines(2);
        assert_eq!(two.text, "a\nb");
        assert_eq!(two.source_at(two.text.len()), body.find("b\n").unwrap() + 1);
        assert!(two.src.iter().all(|s| s.text.end <= two.text.len()), "{:?}", two.src);
        let code = nth_line("```\nfn x() {}\nfn y() {}\n```", &none, 0).first_lines(1);
        assert_eq!((code.text.as_str(), code.source_at(code.text.len())), ("fn x() {}", 13));
    }
}
