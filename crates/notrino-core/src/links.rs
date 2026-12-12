//! Links as written. `extract` reads them from a note body; the index stores them raw and resolves
//! them only when a page is opened, so a rename or delete outside Nōtrino rewrites no stored row.

use std::ops::Range;
use std::path::{Path, PathBuf};

use pulldown_cmark::{Event, LinkType, Parser, Tag, TagEnd};
use unicode_normalization::UnicodeNormalization;

use crate::md;
use crate::pages::PageUri;
use crate::pictures::PICTURE_EXTENSIONS;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkKind {
    /// `[[…]]` or `![[…]]`.
    Wiki,
    /// `[text](path.md)`.
    Markdown,
    /// `[text](notrino://…)`.
    Page,
}

impl LinkKind {
    /// The name the index stores: `"wiki"`, `"md"` or `"page"`.
    pub fn as_str(self) -> &'static str {
        match self {
            LinkKind::Wiki => "wiki",
            LinkKind::Markdown => "md",
            LinkKind::Page => "page",
        }
    }

    /// The inverse of `as_str`.
    pub fn parse(s: &str) -> Option<LinkKind> {
        match s {
            "wiki" => Some(LinkKind::Wiki),
            "md" => Some(LinkKind::Markdown),
            "page" => Some(LinkKind::Page),
            _ => None,
        }
    }
}

/// One link in a note body, as written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawLink {
    pub kind: LinkKind,
    /// The target's path from the notes-folder root, in `/` form, found without looking at the disk: a
    /// Markdown destination joined to the source note's folder, or a wikilink target that has a `/`
    /// read from the root, or from the source note's folder when it starts with `./` or `../` (with
    /// `.md` added unless it ends in `.md` or a non-note type); `.`, `..` and empty components folded.
    /// `None` for a bare wikilink name and for a path that climbs out of the root. For a page link, its
    /// canonical `notrino://` address.
    pub target_path: Option<String>,
    /// `name_key` of the target's last component, `.md` removed (other extensions kept). `None` for a
    /// page link.
    pub target_name: Option<String>,
    /// What follows the first `#`: `Heading` or `^block` (only `%20` decoded).
    pub subpath: Option<String>,
    /// `![[…]]`, or `![](note.md)`.
    pub embed: bool,
    /// The link text as rendered: a Markdown link's text, a wikilink's pothole text, else its target as
    /// written.
    pub text: String,
}

/// Where a link leads (`Index::resolve_link`): found when a page is opened, never stored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Resolved {
    /// The note at this path, as the index lists it.
    Note(PathBuf),
    /// The notes that have the link's name, shortest path first (in chars, then bytes), when no path
    /// or folder picks one. Never guessed.
    Ambiguous(Vec<PathBuf>),
    Page(PageUri),
    /// No note has the path or the name, or the page address no longer parses. The link is kept.
    Unresolved,
}

/// The key notes are matched by name under (`notes.name_key`): NFC, then lowercase, so a name stored
/// decomposed on disk matches one typed composed, in any case.
pub fn name_key(stem: &str) -> String {
    stem.nfc().collect::<String>().to_lowercase()
}

/// A relative path in `/` form, the one form link targets are stored and compared in (`notes.rel_path`
/// holds OS paths). A `\` is a separator on every platform: Windows paths use it, and Obsidian allows
/// it in no file name.
pub fn slash_path(rel: &Path) -> String {
    rel.to_string_lossy().replace('\\', "/")
}

/// The inverse of `slash_path`: a `/`-form relative path as an OS path.
pub fn from_slash_path(rel: &str) -> PathBuf {
    rel.split('/').filter(|c| !c.is_empty()).collect()
}

/// Every link in `body`, in document order. `src_rel` is the note's path from the notes-folder root.
/// Links inside code spans and code blocks are code, not links (the parser never reports them).
pub fn extract(src_rel: &Path, body: &str) -> Vec<RawLink> {
    let src = slash_path(src_rel);
    let folder = folder_of(&src);
    let mut out: Vec<RawLink> = Vec::new();
    // One entry per open link or image: the row its text fills, if it makes one, and what it shows
    // without text (`shown_without_text`). Text goes to every open row, so a link's text includes the
    // alt text of an image inside it.
    let mut open: Vec<Option<(usize, String)>> = Vec::new();
    for ev in Parser::new_ext(body, md::options()) {
        match &ev {
            Event::Start(Tag::Link { link_type, dest_url, .. }) => {
                let row = match link_type {
                    LinkType::WikiLink { .. } => wiki_link(&folder, dest_url, false),
                    LinkType::Email => None,
                    _ => markdown_link(&folder, dest_url),
                };
                open.push(row.map(|r| {
                    out.push(r);
                    (out.len() - 1, shown_without_text(link_type, dest_url))
                }));
            }
            // An embed is a link, whichever syntax wrote it (`![[note]]`, or `![](note.md)` with Obsidian's
            // wikilinks off); an image of anything but a note (a screenshot, mostly) is not.
            Event::Start(Tag::Image { link_type, dest_url, .. }) => {
                let row = match link_type {
                    LinkType::WikiLink { .. } => wiki_link(&folder, dest_url, true),
                    _ => markdown_link(&folder, dest_url)
                        .filter(|r| r.kind == LinkKind::Markdown)
                        .map(|r| RawLink { embed: true, ..r }),
                };
                open.push(row.map(|r| {
                    out.push(r);
                    (out.len() - 1, shown_without_text(link_type, dest_url))
                }));
            }
            Event::End(TagEnd::Link | TagEnd::Image) => {
                if let Some(Some((i, shows))) = open.pop() {
                    if out[i].text.is_empty() {
                        out[i].text = shows;
                    }
                }
            }
            _ => {
                if let Some(t) = rendered(&ev) {
                    for (i, _) in open.iter().flatten() {
                        out[*i].text.push_str(t);
                    }
                }
            }
        }
    }
    out
}

/// The row `extract` makes for a link written with `dest` (a wikilink's target, else a Markdown link's
/// destination) in the note at `src_rel`, its text empty. `None` for a web address, a file that is no
/// note, and a wikilink to a heading in the note itself.
pub fn link_row(src_rel: &Path, wiki: bool, dest: &str) -> Option<RawLink> {
    let src = slash_path(src_rel);
    let folder = folder_of(&src);
    if wiki {
        wiki_link(&folder, dest, false)
    } else {
        markdown_link(&folder, dest)
    }
}

impl RawLink {
    /// Both lead to the same place: the same kind, target and subpath, whatever their text and embed.
    pub fn same_target(&self, other: &RawLink) -> bool {
        self.kind == other.kind
            && self.target_path == other.target_path
            && self.target_name == other.target_name
            && self.subpath == other.subpath
    }
}

/// The folders of the note at `src` (a `slash_path`), root first: where its relative links start.
fn folder_of(src: &str) -> Vec<&str> {
    match src.rsplit_once('/') {
        Some((dir, _)) => dir.split('/').filter(|c| !c.is_empty()).collect(),
        None => Vec::new(),
    }
}

/// The body for the search index: each link and each image reduced to its text, a link to a web
/// address (`searchable_dest`) followed by that address, lines that hold only images and link reference
/// definitions (`[id]: dest "title"`) removed (with their line breaks), everything else as written. So
/// no note path or page address is searched, and a web address is.
///
/// A definition whose label an earlier one already took is ignored by the parser and stays: the parser
/// keeps the first definition of each label only.
pub fn strip_destinations(body: &str) -> String {
    // The outermost links and images, each with its text, and the outermost images, both in source order.
    let mut cuts: Vec<(Range<usize>, String)> = Vec::new();
    let mut images: Vec<Range<usize>> = Vec::new();
    // Per open link or image: its cut, if it is one, what it shows without text, and the destination it
    // keeps.
    let mut open: Vec<Option<(usize, String, Option<String>)>> = Vec::new();
    let events = Parser::new_ext(body, md::options()).into_offset_iter();
    let mut defs: Vec<Range<usize>> = events.reference_definitions().iter().map(|(_, d)| d.span.clone()).collect();
    defs.sort_by_key(|d| d.start);
    for (ev, range) in events {
        match &ev {
            Event::Start(Tag::Link { link_type, dest_url, .. }) => {
                let cut = open.is_empty().then(|| {
                    cuts.push((range, String::new()));
                    let keep = (!matches!(link_type, LinkType::WikiLink { .. }) && searchable_dest(dest_url))
                        .then(|| dest_url.to_string());
                    (cuts.len() - 1, shown_without_text(link_type, dest_url), keep)
                });
                open.push(cut);
            }
            Event::Start(Tag::Image { link_type, dest_url, .. }) => {
                let cut = open.is_empty().then(|| {
                    images.push(range.clone());
                    cuts.push((range, String::new()));
                    (cuts.len() - 1, shown_without_text(link_type, dest_url), None)
                });
                open.push(cut);
            }
            Event::End(TagEnd::Link | TagEnd::Image) => {
                if let Some(Some((i, shows, keep))) = open.pop() {
                    let text = &mut cuts[i].1;
                    if text.is_empty() {
                        *text = shows;
                    }
                    if let Some(dest) = keep.filter(|d| d != text) {
                        if !text.is_empty() {
                            text.push(' ');
                        }
                        text.push_str(&dest);
                    }
                }
            }
            _ => {
                if let (Some(Some((i, ..))), Some(t)) = (open.first(), rendered(&ev)) {
                    cuts[*i].1.push_str(t);
                }
            }
        }
    }

    let mut out = String::with_capacity(body.len());
    let mut pos = 0;
    let mut cuts = cuts.into_iter().peekable();
    let (mut next_image, mut next_def) = (0, 0);
    let mut line_start = 0;
    for line in body.split_inclusive('\n') {
        let line_range = line_start..line_start + line.len();
        line_start = line_range.end;
        if in_definition(&line_range, &defs, &mut next_def) || image_only(body, line_range.clone(), &images, &mut next_image) {
            copy_until(&mut out, body, &mut pos, line_range.start, &mut cuts);
            pos = pos.max(line_range.end);
        }
    }
    copy_until(&mut out, body, &mut pos, body.len(), &mut cuts);
    out
}

/// A destination search keeps: a web address, or any other with a URL scheme, but not a page address
/// (`notrino://`), which like a note path is where a link leads, not what it says.
fn searchable_dest(dest: &str) -> bool {
    has_scheme(dest) && !dest.split_once(':').is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case(PageUri::SCHEME))
}

/// True when `line` overlaps one of the (sorted) definition spans `defs`. `next` skips the spans before
/// `line`, for the next call.
fn in_definition(line: &Range<usize>, defs: &[Range<usize>], next: &mut usize) -> bool {
    while defs.get(*next).is_some_and(|d| d.end <= line.start) {
        *next += 1;
    }
    defs.get(*next).is_some_and(|d| d.start < line.end)
}

/// What a link shows when it has no text: a wikilink its target as written (`[[a|]]` shows `a`), any
/// other link nothing.
fn shown_without_text(link_type: &LinkType, dest: &str) -> String {
    match link_type {
        LinkType::WikiLink { .. } => dest.to_string(),
        _ => String::new(),
    }
}

/// The text an inline event renders as, inside a link.
fn rendered<'a>(ev: &'a Event) -> Option<&'a str> {
    match ev {
        Event::Text(t) | Event::Code(t) | Event::InlineMath(t) | Event::DisplayMath(t) => Some(t),
        Event::SoftBreak | Event::HardBreak => Some(" "),
        _ => None,
    }
}

/// A Markdown link's row: a page link, a note link (a destination with no scheme that ends in `.md`),
/// or none.
fn markdown_link(folder: &[&str], dest: &str) -> Option<RawLink> {
    if let Some(page) = PageUri::parse(dest) {
        return Some(RawLink {
            kind: LinkKind::Page,
            target_path: Some(page.to_uri()),
            target_name: None,
            subpath: None,
            embed: false,
            text: String::new(),
        });
    }
    if has_scheme(dest) {
        return None;
    }
    let (path, subpath) = split_subpath(dest);
    let path = percent_decode(path);
    if !path.ends_with(".md") {
        return None;
    }
    Some(RawLink {
        kind: LinkKind::Markdown,
        target_path: join(folder, &path),
        target_name: Some(name_of(&path)),
        subpath,
        embed: false,
        text: String::new(),
    })
}

/// Path separators in link targets: `\` too, as in `slash_path`.
pub(crate) const SEPARATORS: [char; 2] = ['/', '\\'];

/// The file types a wikilink names with their extension besides the pictures (`PICTURE_EXTENSIONS`):
/// Obsidian's SVG, PDF, audio and video types and its canvas and bases files. Any other name, dotted or
/// not (`[[Daily/v1.2]]`), is a note and gets `.md`.
const OTHER_ATTACHMENT_EXTENSIONS: &[&str] = &[
    "svg", "pdf", "3gp", "flac", "m4a", "mp3", "ogg",
    "wav", "webm", "mkv", "mov", "mp4", "ogv", "canvas", "base",
];

/// A wikilink's row; `folder` is the source note's, `target` what precedes the `|`. `None` for
/// `[[#Heading]]`, a link within the note itself.
fn wiki_link(folder: &[&str], target: &str, embed: bool) -> Option<RawLink> {
    let (target, subpath) = split_subpath(target);
    let target = target.trim();
    let name = name_of(target);
    if name.is_empty() {
        return None;
    }
    // Obsidian reads a wikilink path from the notes-folder root (a leading `/` is the root too), except
    // in its relative-path mode, where `./` and `../` start at the source note's folder. A path that
    // climbs out of the root keeps only its name.
    let relative = ["./", "../", ".\\", "..\\"].iter().any(|p| target.starts_with(p));
    let target_path = target
        .contains(SEPARATORS)
        .then(|| join(if relative { folder } else { &[] }, target))
        .flatten()
        .filter(|p| !p.is_empty())
        .map(|p| if is_named_with_extension(&p) { p } else { format!("{p}.md") });
    Some(RawLink { kind: LinkKind::Wiki, target_path, target_name: Some(name), subpath, embed, text: String::new() })
}

/// True for a note's `.md` and the other file types (pictures and `OTHER_ATTACHMENT_EXTENSIONS`, any case).
fn is_named_with_extension(path: &str) -> bool {
    let last = path.rsplit(SEPARATORS).next().unwrap_or(path);
    match last.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => {
            ext == "md"
                || PICTURE_EXTENSIONS.iter().chain(OTHER_ATTACHMENT_EXTENSIONS).any(|a| ext.eq_ignore_ascii_case(a))
        }
        _ => false,
    }
}

/// `name_key` of the last component, `.md` removed; a trailing separator is ignored.
fn name_of(path: &str) -> String {
    let path = path.trim_end_matches(SEPARATORS);
    let last = path.rsplit(SEPARATORS).next().unwrap_or(path);
    name_key(last.strip_suffix(".md").unwrap_or(last))
}

/// Cuts at the first `#`; the subpath has only `%20` decoded, and an empty one is none.
fn split_subpath(s: &str) -> (&str, Option<String>) {
    match s.split_once('#') {
        Some((path, sub)) if !sub.is_empty() => (path, Some(sub.replace("%20", " "))),
        Some((path, _)) => (path, None),
        None => (s, None),
    }
}

/// RFC 3986: a letter, then letters, digits, `+`, `-` or `.`, then `:`.
pub(crate) fn has_scheme(dest: &str) -> bool {
    dest.split_once(':').is_some_and(|(scheme, _)| {
        scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    })
}

/// Lenient: a `%` that doesn't start a hex escape stays as written, and bytes that aren't UTF-8 leave
/// the whole destination undecoded.
pub(crate) fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes.get(i + 1..i + 3).filter(|h| bytes[i] == b'%' && h.iter().all(u8::is_ascii_hexdigit));
        match hex.and_then(|h| u8::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok()) {
            Some(b) => {
                out.push(b);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_string())
}

/// `dest` joined to `folder` with `.`, `..` and empty components folded; a leading separator starts at
/// the root, and `\` separates as `/` does. `None` when it climbs out of the root.
pub(crate) fn join(folder: &[&str], dest: &str) -> Option<String> {
    let mut parts: Vec<&str> = if dest.starts_with(SEPARATORS) { Vec::new() } else { folder.to_vec() };
    for c in dest.split(SEPARATORS) {
        match c {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            c => parts.push(c),
        }
    }
    Some(parts.join("/"))
}

/// True when `line` holds one or more of the (outermost, sorted) `images` and nothing else but
/// whitespace. `next` skips the images before `line`, for the next call.
fn image_only(body: &str, line: Range<usize>, images: &[Range<usize>], next: &mut usize) -> bool {
    while images.get(*next).is_some_and(|im| im.end <= line.start) {
        *next += 1;
    }
    let mut pos = line.start;
    let mut any = false;
    for im in images[*next..].iter().take_while(|im| im.start < line.end) {
        if im.start > pos && !body[pos..im.start].trim().is_empty() {
            return false;
        }
        any = true;
        pos = pos.max(im.end.min(line.end));
    }
    any && body[pos..line.end].trim().is_empty()
}

/// Copies `body[pos..until]` to `out`, each cut that starts in it replaced by its text. A cut that
/// starts before `pos` lies in a removed line and is skipped.
fn copy_until(
    out: &mut String,
    body: &str,
    pos: &mut usize,
    until: usize,
    cuts: &mut std::iter::Peekable<std::vec::IntoIter<(Range<usize>, String)>>,
) {
    while let Some((range, _)) = cuts.peek() {
        if range.start >= until {
            break;
        }
        let (range, text) = cuts.next().unwrap();
        if range.start >= *pos {
            out.push_str(&body[*pos..range.start]);
            out.push_str(&text);
            *pos = range.end;
        }
    }
    if *pos < until {
        out.push_str(&body[*pos..until]);
        *pos = until;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    const SRC: &str = "2026/11/2026-11-16/1015-a.md";

    fn raw(kind: LinkKind, path: Option<&str>, name: Option<&str>, sub: Option<&str>, embed: bool, text: &str) -> RawLink {
        RawLink {
            kind,
            target_path: path.map(Into::into),
            target_name: name.map(Into::into),
            subpath: sub.map(Into::into),
            embed,
            text: text.into(),
        }
    }

    #[test]
    fn name_keys_are_nfc_and_lowercase() {
        assert_eq!(name_key("Cafe\u{301} Notes"), "caf\u{e9} notes");
        assert_eq!(name_key("CAF\u{c9} NOTES"), "caf\u{e9} notes");
    }

    #[test]
    fn the_three_link_forms_extract_raw() {
        let got = extract(
            Path::new(SRC),
            "[GC windows](../2026-11-05/0942-gc-windows.md#Plan) [[Daily/Log|log]] [[idea#^b1]] ![[shot.png]] [t](notrino://tag/Work)",
        );
        assert_eq!(
            got,
            vec![
                raw(
                    LinkKind::Markdown,
                    Some("2026/11/2026-11-05/0942-gc-windows.md"),
                    Some("0942-gc-windows"),
                    Some("Plan"),
                    false,
                    "GC windows"
                ),
                raw(LinkKind::Wiki, Some("Daily/Log.md"), Some("log"), None, false, "log"),
                raw(LinkKind::Wiki, None, Some("idea"), Some("^b1"), false, "idea#^b1"),
                raw(LinkKind::Wiki, None, Some("shot.png"), None, true, "shot.png"),
                raw(LinkKind::Page, Some("notrino://tag/work"), None, None, false, "t"),
            ]
        );
    }

    #[test]
    fn destinations_decode_and_never_leave_the_root() {
        let got = extract(Path::new(SRC), "[a](<../my%20note (1).md>)");
        assert_eq!(got.len(), 1);
        assert!(got[0].target_path.as_deref().unwrap().ends_with("my note (1).md"), "{got:?}");
        assert_eq!(got[0].target_path.as_deref(), Some("2026/11/my note (1).md"));

        let got = extract(Path::new(SRC), "[a](../../../../etc/x.md)");
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].target_path, None);
        assert_eq!(got[0].target_name.as_deref(), Some("x"));

        // The subpath is cut at the first literal `#`; `%23` is a `#` in the file name.
        let got = extract(Path::new(SRC), "[a](C%23%20notes.md#Big%20Heading)");
        assert_eq!(got[0].target_path.as_deref(), Some("2026/11/2026-11-16/C# notes.md"));
        assert_eq!(got[0].target_name.as_deref(), Some("c# notes"));
        assert_eq!(got[0].subpath.as_deref(), Some("Big Heading"));
    }

    #[test]
    fn web_links_and_markdown_images_are_not_note_links() {
        assert_eq!(extract(Path::new(SRC), "[a](https://x.y/z.md) ![](s.assets/screen-1.png)"), vec![]);
    }

    #[test]
    fn links_in_code_are_not_links() {
        assert_eq!(extract(Path::new(SRC), "`[[a]]`\n```\n[[b]] [c](d.md)\n```\n"), vec![]);
    }

    #[test]
    fn search_text_drops_link_destinations() {
        assert_eq!(
            strip_destinations(
                "see [GC](../2026-11-05/0942-gc.md) and [[Daily/Log|log]]\n![](a.assets/screen-1.png)\n"
            ),
            "see GC and log\n"
        );
    }

    #[test]
    fn awkward_links_read_the_way_obsidian_writes_them() {
        let got = extract(
            Path::new(SRC),
            "[[a|]] [[#Heading]] <me@x.md> [r](/Daily/Log.md) [[ Daily/v1.2 ]] [**b** `c`](b.md)",
        );
        assert_eq!(
            got,
            vec![
                raw(LinkKind::Wiki, None, Some("a"), None, false, "a"),
                raw(LinkKind::Markdown, Some("Daily/Log.md"), Some("log"), None, false, "r"),
                raw(LinkKind::Wiki, Some("Daily/v1.2.md"), Some("v1.2"), None, false, " Daily/v1.2 "),
                raw(LinkKind::Markdown, Some("2026/11/2026-11-16/b.md"), Some("b"), None, false, "b c"),
            ]
        );
    }

    #[test]
    fn a_markdown_note_embed_is_a_link_and_other_images_are_not() {
        let got = extract(
            Path::new(SRC),
            "![alt](../2026-11-05/b.md#Plan) ![](x.png) ![](notrino://tag/a) ![](https://x.y/z.md) ![](c.md)",
        );
        assert_eq!(
            got,
            vec![
                raw(LinkKind::Markdown, Some("2026/11/2026-11-05/b.md"), Some("b"), Some("Plan"), true, "alt"),
                raw(LinkKind::Markdown, Some("2026/11/2026-11-16/c.md"), Some("c"), None, true, ""),
            ]
        );
        // As `![[b]]` is an embed.
        assert!(extract(Path::new(SRC), "![[b]]")[0].embed);
    }

    #[test]
    fn a_dotted_wikilink_name_is_a_note_unless_it_names_an_attachment() {
        let paths: Vec<Option<String>> = extract(
            Path::new(SRC),
            "[[Daily/v1.2]] [[Daily/Log.md]] ![[Daily/shot.PNG]] [[Docs/paper.pdf]] [[Media/clip.mp4]] [[Daily/.hidden]] \
             [[Boards/x.canvas]] ![[Views/y.base]]",
        )
        .into_iter()
        .map(|r| r.target_path)
        .collect();
        assert_eq!(
            paths,
            [
                "Daily/v1.2.md",
                "Daily/Log.md",
                "Daily/shot.PNG",
                "Docs/paper.pdf",
                "Media/clip.mp4",
                "Daily/.hidden.md",
                "Boards/x.canvas",
                "Views/y.base"
            ]
            .map(|p| Some(p.to_string()))
        );
        // Canvas and bases files keep their extension in the name too.
        assert_eq!(extract(Path::new(SRC), "[[x.canvas]]")[0].target_name.as_deref(), Some("x.canvas"));
    }

    #[test]
    fn a_wikilink_to_a_new_picture_type_is_not_a_note() {
        let paths: Vec<Option<String>> = extract(Path::new(SRC), "[[Daily/IMG_1234.heic]] [[Daily/shot.CR3]] [[Daily/scan.tiff]]")
            .into_iter()
            .map(|r| r.target_path)
            .collect();
        assert_eq!(paths, ["Daily/IMG_1234.heic", "Daily/shot.CR3", "Daily/scan.tiff"].map(|p| Some(p.to_string())));
        for (link, name) in [("[[IMG_1234.heic]]", "img_1234.heic"), ("[[shot.CR3]]", "shot.cr3"), ("[[scan.tiff]]", "scan.tiff")] {
            assert_eq!(extract(Path::new(SRC), link)[0].target_name.as_deref(), Some(name), "{link}");
        }
    }

    #[test]
    fn wikilink_paths_take_the_one_normal_form() {
        let got: Vec<(Option<String>, Option<String>)> = extract(
            Path::new(SRC),
            "[[/Daily/Log]] [[Daily//Log]] [[Daily/./Log]] [[Daily\\Log]] [[a/../Daily/Log]] [[/../y]] [[a/../../y]]",
        )
        .into_iter()
        .map(|r| (r.target_path, r.target_name))
        .collect();
        let log = (Some("Daily/Log.md".to_string()), Some("log".to_string()));
        let y = (None, Some("y".to_string()));
        assert_eq!(got, vec![log.clone(), log.clone(), log.clone(), log.clone(), log, y.clone(), y]);
        // A Markdown destination splits on `\` too, as `slash_path` does.
        let got = extract(Path::new(SRC), "[a](..\\x.md) [b](\\Daily\\Log.md)");
        assert_eq!(got[0].target_path.as_deref(), Some("2026/11/x.md"));
        assert_eq!(got[0].target_name.as_deref(), Some("x"));
        assert_eq!(got[1].target_path.as_deref(), Some("Daily/Log.md"));
    }

    #[test]
    fn a_wikilink_starting_with_a_dot_reads_from_the_note_folder() {
        // Obsidian's relative-path mode: `./` and `../` start at the source note's folder, as a Markdown
        // path does; any other path starts at the root.
        let got: Vec<(Option<String>, Option<String>)> = extract(
            Path::new(SRC),
            "[[../2026-11-05/b]] [[./sub/./c]] [[.\\d]] [[../../../../y]] [[Daily/Log]] [[/Daily/Log]]",
        )
        .into_iter()
        .map(|r| (r.target_path, r.target_name))
        .collect();
        let row = |p: Option<&str>, n: &str| (p.map(Into::into), Some(n.to_string()));
        assert_eq!(
            got,
            vec![
                row(Some("2026/11/2026-11-05/b.md"), "b"),
                row(Some("2026/11/2026-11-16/sub/c.md"), "c"),
                row(Some("2026/11/2026-11-16/d.md"), "d"),
                row(None, "y"),
                row(Some("Daily/Log.md"), "log"),
                row(Some("Daily/Log.md"), "log"),
            ]
        );
    }

    #[test]
    fn an_empty_pothole_shows_its_target_everywhere() {
        assert_eq!(extract(Path::new(SRC), "[[a#h|]] b")[0].text, "a#h");
        assert_eq!(strip_destinations("[[a#h|]] b"), "a#h b");
        assert_eq!(strip_destinations("x ![[d.png|]] y"), "x d.png y");
        assert_eq!(strip_destinations("[](c.md) b"), " b");
    }

    #[test]
    fn search_text_keeps_everything_but_destinations_and_image_lines() {
        for (body, want) in [
            ("a ![[d.png]] b\n", "a d.png b\n"),
            ("![[d.png]]\nb", "b"),
            ("x\r\n  ![](a.png) ![](b.png)  \r\ny", "x\r\ny"),
            ("![](a.png) [l](b.md)\n", " l\n"),
            ("[a\nb](c.md) ok", "a b ok"),
            ("```\n![](x.png)\n[a](b.md)\n```\n", "```\n![](x.png)\n[a](b.md)\n```\n"),
            ("[t](notrino://tag/x) <https://x.y/z>", "t https://x.y/z"),
            ("", ""),
        ] {
            assert_eq!(strip_destinations(body), want, "{body:?}");
        }
    }

    #[test]
    fn search_text_keeps_a_web_address_after_its_text() {
        for (body, want) in [
            ("see [repo](https://github.com/acme/notrino) now", "see repo https://github.com/acme/notrino now"),
            ("[](mailto:a@b.c) [x](HTTP://y.z/x)", "mailto:a@b.c x HTTP://y.z/x"),
            ("<https://x.y/z> [https://x.y](https://x.y)", "https://x.y/z https://x.y"),
            ("[![logo](l.png)](https://x.y)", "logo https://x.y"),
        ] {
            assert_eq!(strip_destinations(body), want, "{body:?}");
        }
    }

    #[test]
    fn search_text_never_holds_a_note_path_or_a_page_address() {
        for (body, want) in [
            ("[GC](../2026-11-05/0942-gc.md#Plan) [[2026/11/2026-11-05/0942-gc|gc]]", "GC gc"),
            ("[t](notrino://tag/x) [d](NOTRINO://day/2026-11-05)", "t d"),
            ("[a](b.md) [c](<d e.md>)", "a c"),
        ] {
            assert_eq!(strip_destinations(body), want, "{body:?}");
        }
    }

    #[test]
    fn search_text_drops_link_reference_definitions() {
        for (body, want) in [
            (
                "[GC][gc] and [web][w]\n\n[gc]: ../2026-11-05/0942-gc.md \"Plan\"\n[w]: https://x.y\nend\n",
                "GC and web https://x.y\n\nend\n",
            ),
            ("[a]:\n  <../2026-11-05/b c.md>\n  'Title'\nafter", "after"),
            ("> [q]: ../2026-11-05/q.md\n> quoted [q]", "> quoted q"),
            ("x\r\n\r\n[a]: b.md\r\ny", "x\r\n\r\ny"),
        ] {
            assert_eq!(strip_destinations(body), want, "{body:?}");
        }
    }

    #[test]
    fn search_text_keeps_a_mid_line_image_as_its_alt_text() {
        for (body, want) in [
            ("a ![diagram](n.assets/screen-1.png) b", "a diagram b"),
            ("a ![](2026/11/x.png) b ![[c.png|alt]]", "a  b alt"),
            ("a ![web](https://x.y/z.png)", "a web"),
        ] {
            assert_eq!(strip_destinations(body), want, "{body:?}");
        }
    }

    #[test]
    fn relative_paths_take_slashes_on_every_platform() {
        assert_eq!(slash_path(Path::new("2026\\11\\a b.md")), "2026/11/a b.md");
        let os = Path::new("2026").join("11").join("a b.md");
        assert_eq!(slash_path(&os), "2026/11/a b.md");
        assert_eq!(from_slash_path("2026/11/a b.md"), os);
        // A `\`-separated source note still resolves its links from its own folder.
        let got = extract(Path::new("2026\\11\\2026-11-16\\1015-a.md"), "[b](../2026-11-05/b.md)");
        assert_eq!(got[0].target_path.as_deref(), Some("2026/11/2026-11-05/b.md"));
    }

    #[test]
    fn a_written_link_makes_the_row_extract_makes() {
        let src = Path::new("dir/n.md");
        let md = link_row(src, false, "../a.md").unwrap();
        let wiki = link_row(src, true, "Daily/Log").unwrap();
        assert!(md.same_target(&extract(src, "[t](../a.md)")[0]));
        assert!(wiki.same_target(&extract(src, "[[Daily/Log|log]]")[0]));
        assert!(!md.same_target(&wiki));
        assert_eq!(link_row(src, false, "https://x.y"), None);
        assert_eq!(link_row(src, false, "notes.pdf"), None);
        assert_eq!(link_row(src, true, "#Heading"), None);
    }

    #[test]
    fn link_kinds_have_stored_names() {
        for (k, s) in [(LinkKind::Wiki, "wiki"), (LinkKind::Markdown, "md"), (LinkKind::Page, "page")] {
            assert_eq!(k.as_str(), s);
            assert_eq!(LinkKind::parse(s), Some(k));
        }
        assert_eq!(LinkKind::parse("Wiki"), None);
    }
}
