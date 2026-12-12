//! Pictures in a note: picture lines, the image files they name, and the column of text runs and
//! pictures a body splits into. The body is the truth: a column joins back to it byte for byte.

use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};

use pulldown_cmark::{Event, LinkType, Parser, Tag, TagEnd};

use crate::links::{self, SEPARATORS};
use crate::md;

/// The file types a picture can be, lowercase; a name matches in any case.
pub const PICTURE_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "heic", "heif", "avif", "tif", "tiff", "bmp", "dng", "cr2", "cr3", "nef", "nrw",
    "arw", "raf", "orf", "rw2", "pef", "srw",
];

/// Which syntax a picture line uses. A line keeps its own form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Form {
    /// `![alt](dest)`, `![alt|300](dest "title")`.
    Markdown,
    /// `![[target]]`, `![[target|300]]`.
    Wiki,
}

/// A picture line as read (`parse_picture_line`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PictureLine {
    /// A Markdown line's alt as written, without its size part; empty for a wikilink. It is raw: escapes
    /// (`\]`) and code-span backticks are kept, so a caller strips them before showing it as a label.
    pub alt: String,
    /// The destination as the Markdown parser reads it (escapes applied, `<…>` removed, not yet
    /// percent-decoded), or a wikilink's target (what precedes the `|`), trimmed.
    pub target: String,
    /// W of the size part: the last `|`-separated piece of the alt or the wikilink, when it is `W` or
    /// Obsidian's `WxH`. Any other last piece (a text pothole) is no width.
    pub width: Option<u32>,
    pub form: Form,
}

/// The picture `line` holds (its line break excluded): the line, trimmed of spaces, is exactly one image
/// embed, as the Markdown parser reads it, whose target has an image type (`IMAGE_EXTENSIONS`) and no URL
/// scheme. A line alone can't tell code: `Column::split` skips lines in code.
pub fn parse_picture_line(line: &str) -> Option<PictureLine> {
    parse(line.trim()).map(|p| p.pic)
}

/// `line` with its picture's width set to `width`, every other byte kept: a new W replaces W's digits,
/// or, with no size part, goes after the alt or the wikilink as `|W`. Obsidian draws `|WxH` at exactly
/// W×H, so an `xH` scales with the new width: `round(H·W'/W)`, at least 1 (and unchanged when W is 0).
/// `width: None` removes the size part, `xH` included.
///
/// `None` when `line` isn't a picture line, or when what it would write doesn't read back as the same
/// picture with the new width: stacked numeric potholes can't lose their width (`![a|200|300](x.png)`
/// without `|300` reads as width 200). Callers treat `None` as no change.
pub fn set_width(line: &str, width: Option<u32>) -> Option<String> {
    let lead = line.len() - line.trim_start().len();
    let p = parse(line.trim())?;
    let mut out = line.to_string();
    match (width, p.size) {
        (Some(w), Some(size)) => {
            let digits = lead + size.start + 1;
            let new = match size.h {
                Some(h) if size.w > 0 => {
                    let h = (u64::from(h) * u64::from(w) + u64::from(size.w) / 2) / u64::from(size.w);
                    format!("{w}x{}", h.max(1))
                }
                Some(h) => format!("{w}x{h}"),
                None => w.to_string(),
            };
            out.replace_range(digits..lead + p.label_end, &new);
        }
        (Some(w), None) => out.insert_str(lead + p.label_end, &format!("|{w}")),
        (None, Some(size)) => out.replace_range(lead + size.start..lead + p.label_end, ""),
        (None, None) => {}
    }
    // What it writes reads back as the same picture with the new width, or it writes nothing.
    (parse_picture_line(&out)? == PictureLine { width, ..p.pic }).then_some(out)
}

/// Obsidian's attachment folder: `attachmentFolderPath` in `<root>/.obsidian/app.json`, as written.
/// `None` when the file, the key or a string value is missing, or the file doesn't parse.
pub fn attachment_folder(root: &Path) -> Option<String> {
    let text = fs::read_to_string(root.join(".obsidian").join("app.json")).ok()?;
    // Core reads YAML already, and the JSON Obsidian writes is YAML.
    match serde_yaml::from_str::<serde_yaml::Value>(&text).ok()?.get("attachmentFolderPath")? {
        serde_yaml::Value::String(s) => Some(s.clone()),
        _ => None,
    }
}

/// The image file `pic` names, for the note at `note_rel` (from the notes-folder root `root`):
/// - a path (a target holding a separator) from the note's folder, then from the root;
/// - a bare name (no separator: a wikilink's, or a Markdown one as Obsidian's "shortest path" writes it)
///   in the note's folder, then in the attachment folder (`attachments`, as `attachment_folder` gives
///   it: `.` or `./…` from the note's folder, anything else from the root), then at the root.
///
/// A Markdown target is percent-decoded first. `\` separates as `/` does, and a path that climbs above
/// the root finds nothing. The first existing regular file wins, as `root` joined with its relative path
/// (never canonicalized). There is no search by name anywhere else.
///
/// Containment is lexical, and symlinks are followed by design: a link in the notes folder to an image
/// elsewhere shows, as it does in Obsidian.
pub fn resolve_picture(root: &Path, note_rel: &Path, pic: &PictureLine, attachments: Option<&str>) -> Option<PathBuf> {
    let target = match pic.form {
        Form::Markdown => links::percent_decode(&pic.target),
        Form::Wiki => pic.target.trim().to_string(),
    };
    if target.is_empty() || links::has_scheme(&target) {
        return None;
    }
    let note = links::slash_path(note_rel);
    let folder: Vec<&str> = match note.rsplit_once('/') {
        Some((dir, _)) => dir.split('/').filter(|c| !c.is_empty()).collect(),
        None => Vec::new(),
    };
    let bare = !target.contains(SEPARATORS);
    let attachment_dir = attachments.filter(|_| bare).and_then(|a| {
        let relative = a == "." || a.starts_with("./") || a.starts_with(".\\");
        let base: &[&str] = if relative { &folder } else { &[] };
        links::join(base, a)
    });
    let in_attachments = attachment_dir.and_then(|dir| {
        let dir: Vec<&str> = dir.split('/').filter(|c| !c.is_empty()).collect();
        links::join(&dir, &target)
    });
    [links::join(&folder, &target), in_attachments, links::join(&[], &target)]
        .into_iter()
        .flatten()
        .filter(|rel| !rel.is_empty())
        .map(|rel| root.join(links::from_slash_path(&rel)))
        // A component Windows reads as a drive (`c:`) would leave the root.
        .filter(|p| p.starts_with(root))
        .find(|p| fs::metadata(p).is_ok_and(|m| m.is_file()))
}

/// One piece of a column.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Piece {
    /// One or more lines that aren't pictures, joined by `\n` (whatever the body's line ending), with no
    /// final line break; in a column made `whole`, the body as written.
    Text(String),
    /// A picture line: `raw` is the line as written, without its line break; `path` is its image file.
    Picture { raw: String, pic: PictureLine, path: PathBuf },
}

/// A body as text runs and pictures, top to bottom (`split`), which `join` turns back into the body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Column {
    pub pieces: Vec<Piece>,
    /// The body's line ending is `\r\n` (else `\n`).
    crlf: bool,
    /// The body ends with a line ending, which no piece holds.
    trailing_newline: bool,
}

impl Column {
    /// `body` as pieces: each picture line on its own, and the lines between pictures as one run (none
    /// between adjacent pictures or before a leading one). `classify` says which lines are pictures; it
    /// is asked only about lines that start (after spaces) with `![` and lie outside code blocks, fenced
    /// or indented (as in `note::append_markers`), and outside HTML blocks, as the Markdown parser reads
    /// them. A body without pictures is one run. `None` when `body` mixes `\n` and `\r\n` line endings
    /// (and, as a guard, when the column wouldn't join back to `body`).
    ///
    /// A leading byte order mark belongs to the first line, so a picture on that line stays text.
    pub fn split(body: &str, classify: &dyn Fn(&str) -> Option<(PictureLine, PathBuf)>) -> Option<Column> {
        let crlf = crlf(body)?;
        let eol = if crlf { "\r\n" } else { "\n" };
        let (content, trailing_newline) = match body.strip_suffix(eol) {
            Some(c) => (c, true),
            None => (body, false),
        };
        let mut skip: Option<Vec<Range<usize>>> = None; // Parsed only when a line could be a picture.
        let mut pieces = Vec::new();
        let mut run: Vec<&str> = Vec::new();
        let mut start = 0;
        for line in content.split(eol) {
            let first = start + (line.len() - line.trim_start().len()); // Its first non-space byte.
            start += line.len() + eol.len();
            let picture = if line.trim_start().starts_with("![") {
                let skip = skip.get_or_insert_with(|| md::code_blocks(body, true));
                if md::in_blocks(skip, first) {
                    None
                } else {
                    classify(line)
                }
            } else {
                None
            };
            match picture {
                Some((pic, path)) => {
                    if !run.is_empty() {
                        pieces.push(Piece::Text(run.join("\n")));
                        run.clear();
                    }
                    pieces.push(Piece::Picture { raw: line.to_string(), pic, path });
                }
                None => run.push(line),
            }
        }
        if !run.is_empty() {
            pieces.push(Piece::Text(run.join("\n")));
        }
        let column = Column { pieces, crlf, trailing_newline };
        // Never seen to fail; a body that wouldn't come back as it was keeps the single editor.
        (column.join() == body).then_some(column)
    }

    /// `body` as one text run, as written: no picture, and `join` gives `body` back byte for byte,
    /// whatever its line endings. For a body `split` can't take (mixed line endings): its picture lines
    /// stay text.
    pub fn whole(body: &str) -> Column {
        Column { pieces: vec![Piece::Text(body.to_string())], crlf: false, trailing_newline: false }
    }

    /// The line ending `join` writes between pieces and for each `\n` in a run: `\r\n` in a CRLF body,
    /// else `\n`.
    pub fn eol(&self) -> &'static str {
        if self.crlf {
            "\r\n"
        } else {
            "\n"
        }
    }

    /// The body: the pieces' lines in order, each followed by the body's line ending but the last,
    /// which has one when the body did.
    pub fn join(&self) -> String {
        let eol = self.eol();
        let mut out = String::new();
        for (i, piece) in self.pieces.iter().enumerate() {
            if i > 0 {
                out.push_str(eol);
            }
            match piece {
                Piece::Text(t) if self.crlf => out.push_str(&t.replace('\n', eol)),
                Piece::Text(t) => out.push_str(t),
                Piece::Picture { raw, .. } => out.push_str(raw),
            }
        }
        if self.trailing_newline {
            out.push_str(eol);
        }
        out
    }

    /// True when a piece is a picture.
    pub fn has_pictures(&self) -> bool {
        self.pieces.iter().any(|p| matches!(p, Piece::Picture { .. }))
    }
}

/// Whether `body`'s line endings are `\r\n` (`Some(false)` for `\n`, or no line break); `None` when
/// it has both.
fn crlf(body: &str) -> Option<bool> {
    let (mut lf, mut crlf) = (false, false);
    for (i, _) in body.match_indices('\n') {
        if body[..i].ends_with('\r') {
            crlf = true;
        } else {
            lf = true;
        }
    }
    (!(lf && crlf)).then_some(crlf)
}

/// A picture line's parts, in the trimmed line.
struct Parsed {
    pic: PictureLine,
    /// Where `|W` would go: the end of the alt (its `]`), or of the wikilink (its `]]`).
    label_end: usize,
    /// The size part, which runs from its `|` to `label_end`.
    size: Option<Size>,
}

struct Size {
    /// Where its `|` is.
    start: usize,
    w: u32,
    h: Option<u32>,
}

/// `parse_picture_line` for a trimmed line, with where its parts are.
fn parse(t: &str) -> Option<Parsed> {
    let (form, dest) = one_image(t)?;
    let target = match form {
        Form::Markdown => dest,
        Form::Wiki => dest.trim().to_string(),
    };
    let decoded = match form {
        Form::Markdown => links::percent_decode(&target),
        Form::Wiki => target.clone(),
    };
    if links::has_scheme(&target) || !is_picture_name(&decoded) {
        return None;
    }
    let (label_start, label_end) = match form {
        Form::Markdown if t.starts_with("![") => (2, alt_end(t)?),
        Form::Wiki if t.starts_with("![[") && t.ends_with("]]") => (3, t.len() - 2),
        _ => return None,
    };
    let label = &t[label_start..label_end];
    let pipe = match form {
        Form::Markdown => last_unescaped_pipe(label),
        Form::Wiki => label.rfind('|'),
    }
    .map(|i| label_start + i);
    let size = pipe.and_then(|p| size_of(&t[p + 1..label_end]).map(|(w, h)| Size { start: p, w, h }));
    let alt = match form {
        Form::Markdown => t[label_start..size.as_ref().map_or(label_end, |s| s.start)].to_string(),
        Form::Wiki => String::new(),
    };
    let width = size.as_ref().map(|s| s.w);
    Some(Parsed { pic: PictureLine { alt, target, width, form }, label_end, size })
}

/// The form and destination of the one image that is all of `t`, as the Markdown parser reads it: an
/// inline Markdown image or a wikilink embed, alone in its paragraph.
fn one_image(t: &str) -> Option<(Form, String)> {
    let mut evs = Parser::new_ext(t, md::options()).into_offset_iter();
    if !matches!(evs.next(), Some((Event::Start(Tag::Paragraph), _))) {
        return None;
    }
    let found = match evs.next()? {
        (Event::Start(Tag::Image { link_type, dest_url, .. }), r) if r == (0..t.len()) => match link_type {
            LinkType::Inline => (Form::Markdown, dest_url.to_string()),
            LinkType::WikiLink { .. } => (Form::Wiki, dest_url.to_string()),
            _ => return None,
        },
        _ => return None,
    };
    let mut depth = 1; // Images nest in alt text.
    while depth > 0 {
        match evs.next()?.0 {
            Event::Start(Tag::Image { .. }) => depth += 1,
            Event::End(TagEnd::Image) => depth -= 1,
            _ => {}
        }
    }
    let closed = matches!(evs.next(), Some((Event::End(TagEnd::Paragraph), _)));
    (closed && evs.next().is_none()).then_some(found)
}

/// True when `name`'s last component (split on `/` and `\`) has a stem and a picture type
/// (`PICTURE_EXTENSIONS`, any case).
pub fn is_picture_name(name: &str) -> bool {
    let last = name.rsplit(SEPARATORS).next().unwrap_or(name);
    last.rsplit_once('.')
        .is_some_and(|(stem, ext)| !stem.is_empty() && PICTURE_EXTENSIONS.iter().any(|e| ext.eq_ignore_ascii_case(e)))
}

/// Where the `]` that closes a Markdown image's alt (which starts at 2) is, when a `(` follows it:
/// brackets nest, `\` escapes, and a code span hides what it holds.
fn alt_end(t: &str) -> Option<usize> {
    let b = t.as_bytes();
    let mut depth = 0usize;
    let mut i = 2;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 1,
            b'`' => {
                let run = backticks(&b[i..]);
                // A code span closes at the next run of as many backticks; without one, the run is text.
                let mut j = i + run;
                while j < b.len() && !(b[j] == b'`' && backticks(&b[j..]) == run) {
                    j += if b[j] == b'`' { backticks(&b[j..]) } else { 1 };
                }
                i = if j < b.len() { j + run } else { i + run };
                continue;
            }
            b'[' => depth += 1,
            b']' if depth == 0 => return (b.get(i + 1) == Some(&b'(')).then_some(i),
            b']' => depth -= 1,
            _ => {}
        }
        i += 1;
    }
    None
}

/// How many backticks `b` starts with.
fn backticks(b: &[u8]) -> usize {
    b.iter().take_while(|&&c| c == b'`').count()
}

/// The last `|` in `s` that no `\` escapes.
fn last_unescaped_pipe(s: &str) -> Option<usize> {
    let escaped = |i: usize| s[..i].bytes().rev().take_while(|&b| b == b'\\').count() % 2 == 1;
    s.match_indices('|').map(|(i, _)| i).rev().find(|&i| !escaped(i))
}

/// W and H when `s` is a size: `W` or `WxH`, each in ASCII digits.
fn size_of(s: &str) -> Option<(u32, Option<u32>)> {
    let number = |d: &str| d.bytes().all(|b| b.is_ascii_digit()).then(|| d.parse().ok()).flatten();
    match s.split_once('x') {
        Some((w, h)) => Some((number(w)?, Some(number(h)?))),
        None => Some((number(s)?, None)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    use chrono::DateTime;

    use crate::note;

    #[test]
    fn every_listed_type_is_a_picture_line_in_any_case() {
        for ext in PICTURE_EXTENSIONS {
            for e in [ext.to_string(), ext.to_uppercase()] {
                assert!(parse_picture_line(&format!("![](a.{e})")).is_some(), "{e}");
            }
        }
        assert_eq!(parse_picture_line("![](a.svg)"), None);
        assert_eq!(parse_picture_line("![](.heic)"), None);
        assert!(is_picture_name("x/IMG.CR3"));
        assert!(!is_picture_name("x.pdf"));
    }

    fn md(alt: &str, target: &str, width: Option<u32>) -> PictureLine {
        PictureLine { alt: alt.into(), target: target.into(), width, form: Form::Markdown }
    }

    fn wiki(target: &str, width: Option<u32>) -> PictureLine {
        PictureLine { alt: String::new(), target: target.into(), width, form: Form::Wiki }
    }

    /// Picture lines by grammar alone, with no disk.
    fn by_grammar(line: &str) -> Option<(PictureLine, PathBuf)> {
        parse_picture_line(line).map(|p| (p, PathBuf::from("found.png")))
    }

    fn write(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, b"not really a png").unwrap();
    }

    #[test]
    fn picture_lines_parse_in_both_forms() {
        assert_eq!(
            parse_picture_line("![screenshot 09:42](idea.assets/screen-1.png)"),
            Some(md("screenshot 09:42", "idea.assets/screen-1.png", None))
        );
        assert_eq!(parse_picture_line("  ![a|300](x.PNG \"t\")  "), Some(md("a", "x.PNG", Some(300))));
        assert_eq!(parse_picture_line("![[Pasted image 1.png|240]]"), Some(wiki("Pasted image 1.png", Some(240))));
        assert_eq!(parse_picture_line("![[Pasted image 1.png]]"), Some(wiki("Pasted image 1.png", None)));
        // What `note::screenshot_link` writes for a path with a space: the `<…>` form.
        let at = DateTime::parse_from_rfc3339("2026-11-18T09:42:00-08:00").unwrap();
        let line = note::screenshot_link(Path::new("my idea.assets/screen 1.png"), &at);
        assert_eq!(line, "![screenshot 09:42](<my idea.assets/screen 1.png>)");
        assert_eq!(parse_picture_line(&line), Some(md("screenshot 09:42", "my idea.assets/screen 1.png", None)));
        // Obsidian's `|WxH`: the width is W.
        assert_eq!(parse_picture_line("![[x.png|100x145]]"), Some(wiki("x.png", Some(100))));
        assert_eq!(parse_picture_line("![a|100x145](x.png)"), Some(md("a", "x.png", Some(100))));
        // A text pothole is no width, and stays in the alt.
        assert_eq!(parse_picture_line("![[x.png|a caption]]"), Some(wiki("x.png", None)));
        assert_eq!(parse_picture_line("![[x.png|a caption|300]]"), Some(wiki("x.png", Some(300))));
        assert_eq!(parse_picture_line("![a|b](x.png)"), Some(md("a|b", "x.png", None)));
        assert_eq!(parse_picture_line("![a|b|300](x.png)"), Some(md("a|b", "x.png", Some(300))));
        assert_eq!(parse_picture_line("![|300](x.png)"), Some(md("", "x.png", Some(300))));
        assert_eq!(parse_picture_line("![a](x.png 't')"), Some(md("a", "x.png", None)));
        assert_eq!(parse_picture_line("![a](<x y.png> \"t\")"), Some(md("a", "x y.png", None)));
        // The destination as the parser reads it (escapes), not yet percent-decoded.
        assert_eq!(parse_picture_line("![a](x\\(1\\).png)"), Some(md("a", "x(1).png", None)));
        assert_eq!(parse_picture_line("![a](my%20shot.png)"), Some(md("a", "my%20shot.png", None)));
        // A CRLF line's `\r` is space around the line.
        assert_eq!(parse_picture_line("![a](x.png)\r"), Some(md("a", "x.png", None)));
        for ext in ["png", "jpg", "JPEG", "gif", "WebP"] {
            assert!(parse_picture_line(&format!("![a](x.{ext})")).is_some(), "{ext}");
            assert!(parse_picture_line(&format!("![[x.{ext}]]")).is_some(), "{ext}");
        }
        for line in [
            "text ![a](x.png)",
            "![a](x.md)",
            "![a](https://e.com/x.png)",
            "![[x.png]] tail",
            "![a](x.pdf)",
            "![a](x.svg)",
            "![[x]]",
            "![a](x.png) ![b](y.png)",
            "![[https://e.com/x.png]]",
            "![a](C:\\x.png)",
            "![a](x y.png)",
            "![a]()",
            "[a](x.png)",
            "![a][x]",
            "- ![a](x.png)",
            "> ![a](x.png)",
            "# ![a](x.png)",
            "![a](x.png#frag)",
            "",
        ] {
            assert_eq!(parse_picture_line(line), None, "{line:?}");
        }
    }

    #[test]
    fn set_width_changes_only_the_width() {
        let set = |line: &str, w: Option<u32>| set_width(line, w);
        assert_eq!(set("![a](x.png)", Some(300)).as_deref(), Some("![a|300](x.png)"));
        assert_eq!(set("![a|300](x.png)", None).as_deref(), Some("![a](x.png)"));
        assert_eq!(set("![[x.png|240]]", Some(120)).as_deref(), Some("![[x.png|120]]"));
        assert_eq!(set("![[x.png]]", Some(120)).as_deref(), Some("![[x.png|120]]"));
        assert_eq!(set("![[x.png|240]]", None).as_deref(), Some("![[x.png]]"));
        // Space around the line and the title, byte for byte.
        assert_eq!(set("  ![a|300](x.png \"t\")  ", Some(120)).as_deref(), Some("  ![a|120](x.png \"t\")  "));
        assert_eq!(set("\t![[x.png]] \r", Some(80)).as_deref(), Some("\t![[x.png|80]] \r"));
        assert_eq!(set("  ![a|300](x.png \"t\")  ", None).as_deref(), Some("  ![a](x.png \"t\")  "));
        // `|WxH`: Obsidian draws exactly W×H, so a new width scales H with it, `round(H·W'/W)`, at least
        // 1 (H stays when W is 0); no width removes the size.
        assert_eq!(set("![[x.png|100x145]]", Some(120)).as_deref(), Some("![[x.png|120x174]]"));
        assert_eq!(set("![a|100x145](x.png)", Some(120)).as_deref(), Some("![a|120x174](x.png)"));
        assert_eq!(set("![[x.png|300x200]]", Some(100)).as_deref(), Some("![[x.png|100x67]]"));
        assert_eq!(set("![[x.png|1000x1]]", Some(100)).as_deref(), Some("![[x.png|100x1]]"));
        assert_eq!(set("![[x.png|100x145]]", Some(100)).as_deref(), Some("![[x.png|100x145]]"));
        assert_eq!(set("![[x.png|0x145]]", Some(100)).as_deref(), Some("![[x.png|100x145]]"));
        assert_eq!(set("![[x.png|100x145]]", None).as_deref(), Some("![[x.png]]"));
        // A text pothole is kept; the width goes after it.
        assert_eq!(set("![[x.png|a caption]]", Some(120)).as_deref(), Some("![[x.png|a caption|120]]"));
        assert_eq!(set("![[x.png|a caption|300]]", None).as_deref(), Some("![[x.png|a caption]]"));
        assert_eq!(set("![[x.png|a caption]]", None).as_deref(), Some("![[x.png|a caption]]"));
        assert_eq!(set("![a|b](x.png)", Some(120)).as_deref(), Some("![a|b|120](x.png)"));
        // Nothing to remove; the `<…>` form; an empty alt; brackets and code in the alt.
        assert_eq!(set("![a](x.png)", None).as_deref(), Some("![a](x.png)"));
        assert_eq!(set("![s](<a b.png>)", Some(300)).as_deref(), Some("![s|300](<a b.png>)"));
        assert_eq!(set("![](x.png)", Some(300)).as_deref(), Some("![|300](x.png)"));
        assert_eq!(set("![a \\] [b]](x.png)", Some(300)).as_deref(), Some("![a \\] [b]|300](x.png)"));
        assert_eq!(set("![`]`](x.png)", Some(300)).as_deref(), Some("![`]`|300](x.png)"));
        // What it writes reads back with the new width.
        assert_eq!(parse_picture_line(&set("![[x.png|a caption]]", Some(90)).unwrap()), Some(wiki("x.png", Some(90))));
        // Not a picture line.
        assert_eq!(set("text", Some(300)), None);
        assert_eq!(set("![a](x.md)", Some(300)), None);
        assert_eq!(set("x ![a](x.png)", None), None);
        // A `\|` in the alt is text, not a size; a `\\` before a `|` doesn't escape it.
        assert_eq!(parse_picture_line("![a\\|300](x.png)"), Some(md("a\\|300", "x.png", None)));
        assert_eq!(set("![a\\|300](x.png)", Some(120)).as_deref(), Some("![a\\|300|120](x.png)"));
        assert_eq!(set("![a\\|300](x.png)", None).as_deref(), Some("![a\\|300](x.png)"));
        assert_eq!(set("![a\\\\|300](x.png)", None).as_deref(), Some("![a\\\\](x.png)"));
        // Stacked numeric potholes: the width can't go, since `|200` would become it.
        assert_eq!(set("![a|200|300](x.png)", None), None);
        assert_eq!(set("![a|200|300](x.png)", Some(120)).as_deref(), Some("![a|200|120](x.png)"));
    }

    #[test]
    fn attachment_folder_reads_obsidians_setting() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        assert_eq!(attachment_folder(root), None);
        fs::create_dir_all(root.join(".obsidian")).unwrap();
        let app = root.join(".obsidian").join("app.json");
        fs::write(&app, "{\n  \"promptDelete\": false,\n  \"attachmentFolderPath\": \"files/pics\",\n  \"x\": {\"y\": [1, 2]}\n}").unwrap();
        assert_eq!(attachment_folder(root).as_deref(), Some("files/pics"));
        fs::write(&app, r#"{"attachmentFolderPath":"./"}"#).unwrap();
        assert_eq!(attachment_folder(root).as_deref(), Some("./"));
        for bad in [r#"{"attachmentFolderPath": 5}"#, r#"{"other": "x"}"#, "{ not json", "[]", ""] {
            fs::write(&app, bad).unwrap();
            assert_eq!(attachment_folder(root), None, "{bad:?}");
        }
    }

    #[test]
    fn bare_names_look_in_the_note_folder_the_attachment_folder_then_the_root() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("vault");
        fs::create_dir_all(root.join(".obsidian")).unwrap();
        fs::write(root.join(".obsidian").join("app.json"), r#"{"attachmentFolderPath":"files"}"#).unwrap();
        let att = attachment_folder(&root);
        assert_eq!(att.as_deref(), Some("files"));
        let note = Path::new("notes/n.md");
        let name = "Pasted image 1.png";
        let (in_note, in_files, in_root) =
            (root.join("notes").join(name), root.join("files").join(name), root.join(name));
        for p in [&in_note, &in_files, &in_root] {
            write(p);
        }
        let pic = wiki(name, None);
        let find = |pic: &PictureLine, att: Option<&str>| resolve_picture(&root, note, pic, att);
        // The first existing file wins; the path is `root` joined, never canonicalized.
        assert_eq!(find(&pic, att.as_deref()), Some(in_note.clone()));
        fs::remove_file(&in_note).unwrap();
        assert_eq!(find(&pic, att.as_deref()), Some(in_files.clone()));
        assert_eq!(find(&pic, None), Some(in_root.clone()));
        fs::remove_file(&in_files).unwrap();
        assert_eq!(find(&pic, att.as_deref()), Some(in_root.clone()));
        fs::remove_file(&in_root).unwrap();
        assert_eq!(find(&pic, att.as_deref()), None);

        // `./` and `./sub` are the note's folder and a folder in it.
        let in_sub = root.join("notes").join("sub").join("y.png");
        write(&in_sub);
        assert_eq!(find(&wiki("y.png", None), Some("./sub")), Some(in_sub.clone()));
        assert_eq!(find(&wiki("y.png", None), Some("files")), None);
        write(&root.join("notes").join("z.png"));
        assert_eq!(find(&wiki("z.png", None), Some("./")), Some(root.join("notes").join("z.png")));
        // A root folder with a leading `/`, or the root itself.
        write(&root.join("files").join("w.png"));
        assert_eq!(find(&wiki("w.png", None), Some("/files/")), Some(root.join("files").join("w.png")));
        write(&root.join("v.png"));
        assert_eq!(find(&wiki("v.png", None), Some("/")), Some(root.join("v.png")));

        // A Markdown destination with no separator is a bare name too (Obsidian's "shortest path"),
        // percent-decoded: the note's folder, then the attachment folder, then the root.
        let shortest = md("", "Pasted%20image%202.png", None);
        write(&root.join("files").join("Pasted image 2.png"));
        assert_eq!(find(&shortest, att.as_deref()), Some(root.join("files").join("Pasted image 2.png")));
        assert_eq!(find(&shortest, None), None);
        write(&root.join("notes").join("Pasted image 2.png"));
        assert_eq!(find(&shortest, att.as_deref()), Some(root.join("notes").join("Pasted image 2.png")));
        assert_eq!(find(&md("a", "v.png", None), att.as_deref()), Some(root.join("v.png")));
        // A Markdown path with a separator: the note's folder, then the root, never the attachment folder.
        assert_eq!(find(&md("a", "./w.png", None), att.as_deref()), None);
        assert_eq!(find(&md("a", "files/w.png", None), att.as_deref()), Some(root.join("files").join("w.png")));
        write(&root.join("notes").join("files").join("w.png"));
        assert_eq!(find(&md("a", "files/w.png", None), att.as_deref()), Some(root.join("notes").join("files").join("w.png")));
        // A wikilink with a separator is a path too; `\` separates; Markdown paths are percent-decoded.
        assert_eq!(find(&wiki("sub/y.png", None), att.as_deref()), Some(in_sub.clone()));
        assert_eq!(find(&wiki("sub\\y.png", None), att.as_deref()), Some(in_sub.clone()));
        write(&root.join("notes").join("my shot.png"));
        assert_eq!(find(&md("a", "my%20shot.png", None), None), Some(root.join("notes").join("my shot.png")));
        assert_eq!(find(&md("a", "./sub/y.png", None), None), Some(in_sub.clone()));
        assert_eq!(find(&md("a", "/v.png", None), None), Some(root.join("v.png")));
        assert_eq!(find(&md("a", "../v.png", None), None), Some(root.join("v.png")));
        // Never above the root, even when the file is there.
        write(&t.path().join("x.png"));
        for pic in [
            md("a", "../../x.png", None),
            md("a", "%2e%2e/%2e%2e/x.png", None),
            wiki("../../x.png", None),
            wiki("..\\..\\x.png", None),
            wiki("x.png", None),
        ] {
            assert_eq!(find(&pic, Some("../")), None, "{pic:?}");
        }
        // A web address is never a file.
        assert_eq!(find(&md("a", "https://e.com/v.png", None), None), None);
    }

    /// Existence only, by design: `resolve_picture` checks the file with `stat` and never opens it, so a
    /// file it can't read is caught at decode (where a picture that fails to load becomes its text line).
    #[test]
    fn a_missing_or_unreadable_image_stays_text() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        write(&root.join("here.png"));
        fs::create_dir_all(root.join("dir.png")).unwrap();
        let classify = |line: &str| {
            let pic = parse_picture_line(line)?;
            let path = resolve_picture(root, Path::new("n.md"), &pic, None)?;
            Some((pic, path))
        };
        let body = "![a](here.png)\n![b](gone.png)\n![c](dir.png)\n![[gone too.png]]\n";
        let col = Column::split(body, &classify).unwrap();
        assert_eq!(
            col.pieces,
            [
                Piece::Picture { raw: "![a](here.png)".into(), pic: md("a", "here.png", None), path: root.join("here.png") },
                Piece::Text("![b](gone.png)\n![c](dir.png)\n![[gone too.png]]".into()),
            ]
        );
        assert_eq!(col.join(), body);
    }

    #[test]
    fn split_join_round_trips_the_corpus() {
        let at = DateTime::parse_from_rfc3339("2026-11-18T09:42:00-08:00").unwrap();
        let notrino = note::compose_with_links(
            "Idea about sailing\nsecond line\n",
            &[
                note::screenshot_link(Path::new("idea.assets/screen-1.png"), &at),
                note::screenshot_link(Path::new("idea.assets/screen 2.png"), &at),
            ],
        );
        let corpus = [
            notrino.as_str(),
            // Obsidian-written, with a final newline.
            "# Title\n\nSome text\n![[Pasted image 20261118094200.png|240]]\n\nMore text\n",
            "a\r\n\r\n![a](x.png)\r\nb\r\n",
            "a\r\n![a](x.png)",
            "a\n![a](x.png)\nb",
            "![a](x.png)",
            "![a](x.png)\n",
            "![a](x.png)\r\n",
            "![a](a.png)\n![b](b.png)\n",
            "```\n![a](x.png)\n```\n![b](y.png)\n",
            "~~~md\n![a](x.png)\n~~~\n\n![b](y.png)",
            "text\n\n    ![a](x.png)\n\n![b](y.png)",
            "\n\n![a](x.png)\n\n\n",
            "  ![a|300](x.png \"t\")  \nend",
            "a\r\n\r\n",
        ];
        for body in &corpus[..corpus.len() - 1] {
            let col = Column::split(body, &by_grammar).unwrap();
            assert!(col.has_pictures(), "{body:?}");
            assert_eq!(col.join(), *body);
        }
        // Image syntax in fenced or indented code stays text.
        let pieces = |body: &str| Column::split(body, &by_grammar).unwrap().pieces;
        let pic = |raw: &str| Piece::Picture { raw: raw.into(), pic: parse_picture_line(raw).unwrap(), path: "found.png".into() };
        let text = |t: &str| Piece::Text(t.into());
        assert_eq!(pieces("```\n![a](x.png)\n```\n![b](y.png)\n"), [text("```\n![a](x.png)\n```"), pic("![b](y.png)")]);
        assert_eq!(pieces("text\n\n    ![a](x.png)\n\n![b](y.png)"), [text("text\n\n    ![a](x.png)\n"), pic("![b](y.png)")]);
        // Runs hold their lines joined by `\n`, CRLF or not; blank lines around pictures are runs.
        assert_eq!(pieces("a\r\n\r\n![a](x.png)\r\nb\r\n"), [text("a\n"), pic("![a](x.png)"), text("b")]);
        assert_eq!(pieces("\n\n![a](x.png)\n\n\n"), [text("\n"), pic("![a](x.png)"), text("\n")]);
        assert_eq!(
            pieces(&notrino),
            [
                text("Idea about sailing\nsecond line\n"),
                pic("![screenshot 09:42](idea.assets/screen-1.png)"),
                pic("![screenshot 09:42](<idea.assets/screen 2.png>)"),
            ]
        );
        // Mixed line endings never split.
        assert_eq!(Column::split("a\n![a](x.png)\r\nb", &by_grammar), None);
        assert_eq!(Column::split("![a](x.png)\r\nb\n", &by_grammar), None);
        // A body without pictures is a column all the same: one run, joined back as it was. (A leading byte
        // order mark keeps a first-line picture as text.)
        for body in ["", "\n", "plain text\n", "a\r\nb\r\n", "```\n![a](x.png)\n```", corpus[corpus.len() - 1], "a\rb\n", "\u{feff}![a](x.png)\n"] {
            let col = Column::split(body, &by_grammar).unwrap();
            assert!(!col.has_pictures(), "{body:?}");
            assert_eq!(col.pieces.len(), 1, "{body:?}");
            assert_eq!(col.join(), body);
        }
    }

    /// A body `split` can't take (mixed line endings) is one run all the same, as written: its picture lines stay text.
    #[test]
    fn a_whole_body_joins_back_byte_for_byte() {
        for body in ["", "a", "a\n", "a\r\nb\r\n", "a\nb\r\n![a](x.png)\r\n", "a\rb\n"] {
            let col = Column::whole(body);
            assert_eq!(col, Column { pieces: vec![Piece::Text(body.into())], crlf: false, trailing_newline: false }, "{body:?}");
            assert!(!col.has_pictures(), "{body:?}");
            assert_eq!(col.eol(), "\n", "{body:?}");
            assert_eq!(col.join(), body);
        }
        // `eol` is the line ending `join` writes between pieces.
        assert_eq!(Column::split("a\r\n![a](x.png)\r\nb", &by_grammar).unwrap().eol(), "\r\n");
        assert_eq!(Column::split("a\n![a](x.png)\nb", &by_grammar).unwrap().eol(), "\n");
    }

    #[test]
    fn adjacent_pictures_have_no_empty_run_between() {
        let col = Column::split("![a](a.png)\n![b](b.png)", &by_grammar).unwrap();
        assert!(matches!(col.pieces.as_slice(), [Piece::Picture { .. }, Piece::Picture { .. }]), "{:?}", col.pieces);
        // A leading picture has no run before it either.
        let col = Column::split("![a](a.png)\ntext", &by_grammar).unwrap();
        assert!(matches!(col.pieces.as_slice(), [Piece::Picture { .. }, Piece::Text(t)] if t == "text"), "{:?}", col.pieces);
    }

    #[test]
    fn code_and_html_blocks_are_never_classified() {
        let asked = std::cell::RefCell::new(Vec::new());
        let classify = |line: &str| {
            asked.borrow_mut().push(line.to_string());
            by_grammar(line)
        };
        let body = "```\n![a](x.png)\n```\n\n    ![b](y.png)\n\n<div>\n![h](h.png)\n</div>\n\n![c](z.png)\nplain";
        let col = Column::split(body, &classify).unwrap();
        assert_eq!(asked.into_inner(), ["![c](z.png)"]);
        assert_eq!(col.pieces.len(), 3);
        assert_eq!(col.join(), body);
    }

    /// Each `![` line is looked up among the code blocks, not checked against every one of them.
    #[test]
    fn a_dense_megabyte_body_splits_under_500ms() {
        let body = crate::fixtures::dense_megabyte();
        let chunks = body.len() / crate::fixtures::DENSE_CHUNK.len();
        let col = Column::split(&body, &by_grammar).unwrap();
        assert_eq!(col.pieces.iter().filter(|p| matches!(p, Piece::Picture { .. })).count(), chunks);
        // Best of 3: other tests compete for the CPU.
        let el = (0..3)
            .map(|_| {
                let t = std::time::Instant::now();
                assert!(Column::split(&body, &by_grammar).is_some());
                t.elapsed()
            })
            .min()
            .unwrap();
        eprintln!("dense 1MB Column::split (best of 3): {el:?}");
        let limit = crate::fixtures::time_limit(500);
        assert!(el < limit, "{el:?} (limit {limit:?})");
    }
}
