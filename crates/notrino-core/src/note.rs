use std::ops::Range;
use std::path::{Component, Path, PathBuf};

use chrono::{DateTime, Datelike, FixedOffset, NaiveDate, NaiveDateTime, SecondsFormat, Timelike};
use serde::{Deserialize, Serialize};
use ulid::Ulid;

use pulldown_cmark::{Event, LinkType, Parser, Tag as MdTag, TagEnd};

use crate::dates::{fallback_created, parse_lenient, FileMeta, Stamp};
use crate::frontmatter::{self, yaml_scalar, Document, FmError, FrontMatter};
use crate::pages::PageUri;
use crate::tags::{extract_tags, is_tag_char, merge_front_matter_tags, rename_tag, tag_spans, valid_tag_name, Tag};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NoteRef {
    pub id: Ulid,
    pub rel_path: PathBuf,
}

/// A screenshot attached to a note. Paths are relative to the note's folder.
#[derive(Clone, Debug, PartialEq)]
pub struct Attachment {
    pub file: PathBuf,
    pub ocr: Option<PathBuf>,
    pub captured: Option<DateTime<FixedOffset>>,
}

/// Which kinds of picture a note has: a screenshot (an image link whose alt text starts with `screenshot`, as
/// `screenshot_link` writes it) or a picture (any other image the body links into its `.assets` folder).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PictureKinds {
    pub shot: bool,
    pub picture: bool,
}

impl PictureKinds {
    /// The index's column: 1 for a screenshot, 2 for a picture.
    pub fn bits(self) -> i64 {
        i64::from(self.shot) | i64::from(self.picture) << 1
    }

    pub fn from_bits(bits: i64) -> Self {
        Self { shot: bits & 1 != 0, picture: bits & 2 != 0 }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct AppContext {
    pub app: String,
    pub bundle: Option<String>,
    pub window: Option<String>,
}

#[derive(Clone, Debug)]
pub struct ParsedNote {
    pub id: Ulid,
    pub rel_path: PathBuf,
    pub created: DateTime<FixedOffset>,
    pub updated: Option<DateTime<FixedOffset>>,
    pub tags: Vec<Tag>,
    pub body: String,
    pub first_line: String,
    /// The same line with its inline Markdown kept (`first_line_markdown`).
    pub first_line_md: String,
    /// Reconciled set: the body's image links into `<stem>.assets/`, enriched with front matter metadata.
    pub attachments: Vec<Attachment>,
    /// Which kinds of picture `attachments` holds (`picture_kinds`).
    pub picture_kinds: PictureKinds,
    pub app_context: Option<AppContext>,
    /// The file's stat, taken before its bytes were read (size 0 when parsed from a bare modified time).
    pub stamp: Stamp,
    /// The pages the note is pinned to: the `notrino_pins` entries that are page addresses, each in its
    /// canonical form, once, in order (`pins`, `PageUri`).
    pub pins: Vec<String>,
    /// Made from a stand-in's name and dates (`stand_in_note`): its text is still in the cloud, never read here.
    pub downloading: bool,
}

/// True when the line's only non-whitespace content is one or more Markdown image links.
pub fn is_image_only_line(line: &str) -> bool {
    let line = line.trim();
    if line.is_empty() {
        return false;
    }
    let mut depth = 0usize;
    let mut images = 0usize;
    for ev in Parser::new_ext(line, crate::md::options()) {
        match ev {
            Event::Start(MdTag::Image { .. }) => {
                depth += 1;
                images += 1;
            }
            Event::End(TagEnd::Image) => depth = depth.saturating_sub(1),
            _ if depth > 0 => {}
            Event::Start(MdTag::Paragraph) | Event::End(TagEnd::Paragraph) => {}
            Event::Text(t) if t.trim().is_empty() => {}
            _ => return false,
        }
    }
    images > 0
}

fn assets_dir_name(note_rel: &Path) -> String {
    let stem = note_rel.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    format!("{stem}.assets")
}

/// `<assets>/<name>` with a single safe file component, else None.
fn safe_asset_target(dest: &str, assets: &str) -> Option<PathBuf> {
    let p = Path::new(dest);
    let mut comps = p.components().filter(|c| !matches!(c, Component::CurDir));
    let (a, f) = (comps.next()?, comps.next()?);
    if comps.next().is_some() {
        return None;
    }
    match (a, f) {
        (Component::Normal(a), Component::Normal(f)) if a.to_string_lossy() == assets => {
            Some(PathBuf::from(assets).join(f))
        }
        _ => None,
    }
}

/// The OCR sidecar of the picture `file`: `<stem>.ocr.txt` beside it.
pub(crate) fn default_ocr(file: &Path) -> PathBuf {
    let stem = file.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    file.with_file_name(format!("{stem}.ocr.txt"))
}

/// Attachments in body order: image links and `![[…]]` embeds whose target is directly inside
/// `<stem>.assets/` (links in code are not images, so they are skipped), enriched from `fm_entries`.
/// An embed's file is its target without the subpath or pothole (`![[n.assets/x.png#page=2|300]]` is
/// `n.assets/x.png`). A Markdown link's file is its destination percent-decoded, as
/// `pictures::resolve_picture` reads it (`![](n.assets/a%20b.png)` is `n.assets/a b.png`).
pub fn reconcile_attachments(
    note_rel: &Path,
    body: &str,
    fm_entries: &[Attachment],
    png_mtime: impl Fn(&Path) -> Option<DateTime<FixedOffset>>,
) -> Vec<Attachment> {
    body_images(note_rel, body)
        .into_iter()
        .map(|(file, _)| {
            let entry = fm_entries.iter().find(|e| e.file == file);
            let ocr = entry.and_then(|e| e.ocr.clone()).or_else(|| Some(default_ocr(&file)));
            let captured = entry.and_then(|e| e.captured).or_else(|| png_mtime(&file));
            Attachment { file, ocr, captured }
        })
        .collect()
}

/// The note's images into its `.assets` folder, each file once at its first link, with that link's alt text (empty for
/// an embed): what `reconcile_attachments` and `picture_kinds` both walk.
fn body_images(note_rel: &Path, body: &str) -> Vec<(PathBuf, String)> {
    let assets = assets_dir_name(note_rel);
    let mut out: Vec<(PathBuf, String)> = Vec::new();
    let mut open: Option<usize> = None;
    for ev in Parser::new_ext(body, crate::md::options()) {
        match ev {
            Event::Start(MdTag::Image { link_type, dest_url, .. }) => {
                let dest = match link_type {
                    LinkType::WikiLink { .. } => dest_url.split(['#', '|']).next().unwrap_or_default().to_string(),
                    _ => crate::links::percent_decode(&dest_url),
                };
                open = None;
                let Some(file) = safe_asset_target(&dest, &assets) else { continue };
                if out.iter().any(|(f, _)| *f == file) {
                    continue;
                }
                out.push((file, String::new()));
                open = Some(out.len() - 1);
            }
            Event::Text(t) | Event::Code(t) => {
                if let Some(i) = open {
                    out[i].1.push_str(&t);
                }
            }
            Event::End(TagEnd::Image) => open = None,
            _ => {}
        }
    }
    out
}

/// The kinds among the images `body` links into `note_rel`'s `.assets` folder: a screenshot when the alt text starts
/// with `screenshot`, a picture otherwise.
pub(crate) fn picture_kinds(note_rel: &Path, body: &str) -> PictureKinds {
    let mut kinds = PictureKinds::default();
    for (_, alt) in body_images(note_rel, body) {
        if alt.starts_with("screenshot") {
            kinds.shot = true;
        } else {
            kinds.picture = true;
        }
    }
    kinds
}

fn yaml_string(v: &serde_yaml::Value) -> Option<String> {
    match v {
        serde_yaml::Value::String(s) => Some(s.clone()),
        serde_yaml::Value::Number(n) => Some(n.to_string()),
        serde_yaml::Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn fm_value(fm: &FrontMatter, key: &str) -> Option<serde_yaml::Value> {
    match serde_yaml::from_str::<serde_yaml::Value>(&fm.to_yaml()).ok()? {
        serde_yaml::Value::Mapping(m) => m.get(key).cloned(),
        _ => None,
    }
}

/// Raw front matter `attachments:` entries, as written. Non-map items and maps without a
/// `file` are skipped; unsafe paths are kept (safety is checked at use).
pub fn fm_attachments(fm: &FrontMatter) -> Vec<Attachment> {
    let Some(serde_yaml::Value::Sequence(items)) = fm_value(fm, "attachments") else { return Vec::new() };
    items
        .iter()
        .filter_map(|it| {
            let m = it.as_mapping()?;
            let get = |k: &str| m.get(k).and_then(yaml_string);
            Some(Attachment {
                file: PathBuf::from(get("file")?),
                ocr: get("ocr").map(PathBuf::from),
                captured: get("captured").and_then(|s| DateTime::parse_from_rfc3339(s.trim()).ok()),
            })
        })
        .collect()
}

pub fn fm_app_context(fm: &FrontMatter) -> Option<AppContext> {
    let v = fm_value(fm, "app_context")?;
    let m = v.as_mapping()?;
    let get = |k: &str| m.get(k).and_then(yaml_string);
    Some(AppContext { app: get("app")?, bundle: get("bundle"), window: get("window") })
}

/// The front-matter key that pins a note to pages: a flat list of `notrino://` addresses.
pub const PINS_KEY: &str = "notrino_pins";

/// The `notrino_pins` entries as written: a list's scalars (as `FrontMatter::get_list`), or a lone
/// string as one entry (a blank one as none); anything else is none. Entries aren't checked:
/// `ParsedNote.pins` keeps those that are page addresses.
pub fn pins(fm: &FrontMatter) -> Vec<String> {
    match fm_value(fm, PINS_KEY) {
        Some(serde_yaml::Value::String(s)) if s.trim().is_empty() => Vec::new(),
        Some(serde_yaml::Value::String(s)) => vec![s],
        _ => fm.get_list(PINS_KEY),
    }
}

/// The page addresses among `entries`, each in its canonical form, once, in order.
fn page_pins(entries: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for uri in entries.iter().filter_map(|e| PageUri::parse(e)).map(|p| p.to_uri()) {
        if !out.contains(&uri) {
            out.push(uri);
        }
    }
    out
}

/// The day an append marker names, when the whole trimmed `line` is one: `*+ YYYY-MM-DD HH:MM*`, as
/// `append_text_with` writes it. A line alone can't tell code: `append_markers` skips markers in code.
pub fn append_marker(line: &str) -> Option<NaiveDate> {
    marker(line).map(|(_, day)| day)
}

/// The stamp an append marker shows, `YYYY-MM-DD HH:MM`, when the whole trimmed `line` is one
/// (`append_marker`).
pub fn append_stamp(line: &str) -> Option<&str> {
    marker(line).map(|(stamp, _)| stamp)
}

/// An append marker's stamp and day: the marker grammar, in one place.
fn marker(line: &str) -> Option<(&str, NaiveDate)> {
    let stamp = line.trim().strip_prefix("*+ ")?.strip_suffix('*')?;
    let shaped = stamp.len() == 16
        && stamp.bytes().enumerate().all(|(i, b)| match i {
            4 | 7 => b == b'-',
            10 => b == b' ',
            13 => b == b':',
            _ => b.is_ascii_digit(),
        });
    let at = shaped.then(|| NaiveDateTime::parse_from_str(stamp, "%Y-%m-%d %H:%M").ok()).flatten()?;
    Some((stamp, at.date()))
}

/// Each append marker line in `body` (`append_marker`), with the line's byte range (its line break
/// excluded) and its day, in order. A marker inside a code block, fenced or indented, as the Markdown
/// parser reads it, is code and counts for nothing.
pub fn append_markers(body: &str) -> Vec<(Range<usize>, NaiveDate)> {
    let mut out = Vec::new();
    let mut start = 0;
    for line in body.split_inclusive('\n') {
        if let Some(day) = append_marker(line) {
            out.push((start..start + line.trim_end_matches(['\n', '\r']).len(), day));
        }
        start += line.len();
    }
    if out.is_empty() {
        return out; // Only a body with a marker pays for a parse.
    }
    let code = crate::md::code_blocks(body, false);
    out.retain(|(line, _)| {
        let l = &body[line.clone()];
        let text = line.start + (l.len() - l.trim_start().len());
        !crate::md::in_blocks(&code, text)
    });
    out
}

/// The days `body`'s append markers name (`append_markers`), each once, in order of first appearance.
pub fn append_days(body: &str) -> Vec<NaiveDate> {
    let mut out: Vec<NaiveDate> = Vec::new();
    for (_, day) in append_markers(body) {
        if !out.contains(&day) {
            out.push(day);
        }
    }
    out
}

/// `yaml_scalar`, but always single-line (a flow map cannot hold a block scalar).
fn flow_scalar(v: &str) -> String {
    if v.contains(['\n', '\r']) {
        let esc = v.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n").replace('\r', "\\r");
        format!("\"{esc}\"")
    } else {
        yaml_scalar(v)
    }
}

fn slash(p: &Path) -> String {
    p.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>().join("/")
}

pub(crate) fn attachments_block(list: &[Attachment]) -> String {
    let mut s = String::new();
    for a in list {
        let mut parts = vec![format!("file: {}", flow_scalar(&slash(&a.file)))];
        if let Some(o) = &a.ocr {
            parts.push(format!("ocr: {}", flow_scalar(&slash(o))));
        }
        if let Some(c) = &a.captured {
            parts.push(format!("captured: {}", flow_scalar(&ts(c))));
        }
        s.push_str(&format!("  - {{{}}}\n", parts.join(", ")));
    }
    s
}

/// `attachments:` text for `list`, or None to leave the key alone: an empty list adds nothing
/// where the key is absent and writes `[]` over an existing key.
fn attachments_value(fm: &FrontMatter, list: &[Attachment]) -> Option<String> {
    if !list.is_empty() {
        Some(attachments_block(list))
    } else if fm_value(fm, "attachments").is_some() {
        Some("[]".into())
    } else {
        None
    }
}

/// Unchecked `attachments:` rewrite, for front matter built from empty (`render_new_tagged`).
fn set_attachments(fm: &mut FrontMatter, list: &[Attachment]) {
    if let Some(v) = attachments_value(fm, list) {
        fm.set_block("attachments", &v);
    }
}

/// Checked `attachments:` rewrite, for a file's own front matter: refused unless the old value
/// is one the reader fully understands, so nothing the user wrote there is lost. A list that
/// comes out the same as the one written is left exactly as written (an empty key, a block map).
fn try_set_attachments(fm: &mut FrontMatter, list: &[Attachment]) -> Result<(), FmError> {
    if !attachments_understood(fm) {
        return Err(FmError::Refused);
    }
    if fm_attachments(fm) == list {
        return Ok(());
    }
    match attachments_value(fm, list) {
        Some(v) => fm.try_set_block("attachments", &v),
        None => Ok(()),
    }
}

/// Absent, empty, or a list of `{file, ocr?, captured?}` maps whose values `fm_attachments`
/// reads in full (no other keys, `captured` in RFC 3339).
pub(crate) fn attachments_understood(fm: &FrontMatter) -> bool {
    use serde_yaml::Value;
    match fm_value(fm, "attachments") {
        None | Some(Value::Null) => true,
        Some(Value::Sequence(items)) => items.iter().all(|it| {
            it.as_mapping().is_some_and(|m| {
                m.contains_key("file")
                    && m.iter().all(|(k, v)| match (k.as_str(), yaml_string(v)) {
                        (Some("file" | "ocr"), Some(_)) => true,
                        (Some("captured"), Some(c)) => DateTime::parse_from_rfc3339(c.trim()).is_ok(),
                        _ => false,
                    })
            })
        }),
        _ => false,
    }
}

/// `key` is absent, empty, a string, or a list of scalars: what `FrontMatter::get_tags` reads of `tags`, and
/// `pins` of `notrino_pins`, in full.
pub(crate) fn list_understood(fm: &FrontMatter, key: &str) -> bool {
    use serde_yaml::Value;
    match fm_value(fm, key) {
        None | Some(Value::Null) | Some(Value::String(_)) => true,
        Some(Value::Sequence(items)) => items.iter().all(|v| matches!(v, Value::String(_) | Value::Number(_) | Value::Bool(_))),
        _ => false,
    }
}

/// Absent, empty, or a date `parse_lenient` reads: only then is `updated` rewritten. Anything else
/// (a map, a Templater string) is the user's, and is left as written.
fn updated_understood(fm: &FrontMatter) -> bool {
    match fm_value(fm, "updated") {
        None | Some(serde_yaml::Value::Null) => true,
        Some(v) => yaml_string(&v).is_some_and(|s| parse_lenient(&s).is_some()),
    }
}

fn set_app_context(fm: &mut FrontMatter, c: &AppContext) {
    let mut parts = vec![format!("app: {}", flow_scalar(&c.app))];
    if let Some(b) = &c.bundle {
        parts.push(format!("bundle: {}", flow_scalar(b)));
    }
    if let Some(w) = &c.window {
        parts.push(format!("window: {}", flow_scalar(w)));
    }
    fm.set_block("app_context", &format!("{{{}}}", parts.join(", ")));
}

/// Body text for a new note or append block: text, then screenshot links (own lines) after a blank line.
pub fn compose_with_links(text: &str, links: &[String]) -> String {
    if links.is_empty() {
        return text.to_string();
    }
    let t = text.trim_end();
    if t.trim().is_empty() {
        links.join("\n")
    } else {
        format!("{t}\n\n{}", links.join("\n"))
    }
}

/// Markdown link written into the body for a saved screenshot (`file` relative to the note's folder).
pub fn screenshot_link(file: &Path, captured: &DateTime<FixedOffset>) -> String {
    let dest = slash(file);
    // CommonMark: destinations with spaces or parentheses/angle brackets need the `<…>` form.
    let dest = if dest.contains([' ', '(', ')', '<', '>']) { format!("<{dest}>") } else { dest };
    format!("![screenshot {}]({})", captured.format("%H:%M"), dest)
}

/// Markdown line written into the body for an attached picture, `![](file)` (`file` relative to the note's folder).
/// It reads back (`pictures::parse_picture_line`, then `resolve_picture`) as exactly `file`: a `%` that would read as
/// a percent escape is written `%25`, an `&` (which could read as an entity, `&amp;`) `%26`, and a path with a space,
/// `(`, `)`, `<` or `>` takes the `<…>` form, with `<` and `>` escaped inside it. A `\` reads back as a separator: the
/// store never names a copy with one (`NoteStore::copy_in`).
pub fn picture_link(file: &Path) -> String {
    let path = slash(file);
    let escape_follows = |i: usize| path.as_bytes().get(i + 1..i + 3).is_some_and(|h| h.iter().all(u8::is_ascii_hexdigit));
    let mut dest = String::with_capacity(path.len());
    for (i, c) in path.char_indices() {
        match c {
            '%' if escape_follows(i) => dest.push_str("%25"),
            '&' => dest.push_str("%26"),
            '<' | '>' => {
                dest.push('\\');
                dest.push(c);
            }
            c => dest.push(c),
        }
    }
    let dest = if path.contains([' ', '(', ')', '<', '>']) { format!("<{dest}>") } else { dest };
    format!("![]({dest})")
}

fn fold_char(c: char) -> Option<&'static str> {
    Some(match c {
        'À'..='Å' | 'Ā' | 'Ă' | 'Ą' => "a",
        'à'..='å' | 'ā' | 'ă' | 'ą' => "a",
        'Æ' | 'æ' => "ae",
        'Ç' | 'Ć' | 'Ĉ' | 'Ċ' | 'Č' | 'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => "c",
        'Ď' | 'Đ' | 'ď' | 'đ' | 'Ð' | 'ð' => "d",
        'È'..='Ë' | 'Ē' | 'Ĕ' | 'Ė' | 'Ę' | 'Ě' => "e",
        'è'..='ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => "e",
        'Ĝ' | 'Ğ' | 'Ġ' | 'Ģ' | 'ĝ' | 'ğ' | 'ġ' | 'ģ' => "g",
        'Ĥ' | 'Ħ' | 'ĥ' | 'ħ' => "h",
        'Ì'..='Ï' | 'Ĩ' | 'Ī' | 'Ĭ' | 'Į' | 'İ' => "i",
        'ì'..='ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' => "i",
        'Ĵ' | 'ĵ' => "j",
        'Ķ' | 'ķ' => "k",
        'Ĺ' | 'Ļ' | 'Ľ' | 'Ŀ' | 'Ł' | 'ĺ' | 'ļ' | 'ľ' | 'ŀ' | 'ł' => "l",
        'Ñ' | 'Ń' | 'Ņ' | 'Ň' | 'ñ' | 'ń' | 'ņ' | 'ň' => "n",
        'Ò'..='Ö' | 'Ø' | 'Ō' | 'Ŏ' | 'Ő' => "o",
        'ò'..='ö' | 'ø' | 'ō' | 'ŏ' | 'ő' => "o",
        'Œ' | 'œ' => "oe",
        'Ŕ' | 'Ŗ' | 'Ř' | 'ŕ' | 'ŗ' | 'ř' => "r",
        'Ś' | 'Ŝ' | 'Ş' | 'Š' | 'ś' | 'ŝ' | 'ş' | 'š' => "s",
        'ß' => "ss",
        'Ţ' | 'Ť' | 'Ŧ' | 'ţ' | 'ť' | 'ŧ' | 'Þ' | 'þ' => "t",
        'Ù'..='Ü' | 'Ũ' | 'Ū' | 'Ŭ' | 'Ů' | 'Ű' | 'Ų' => "u",
        'ù'..='ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => "u",
        'Ŵ' | 'ŵ' => "w",
        'Ý' | 'Ŷ' | 'Ÿ' | 'ý' | 'ÿ' | 'ŷ' => "y",
        'Ź' | 'Ż' | 'Ž' | 'ź' | 'ż' | 'ž' => "z",
        _ => return None,
    })
}

pub fn slugify(first_line: &str) -> String {
    let mut words: Vec<String> = Vec::new();
    let mut len = 0usize;
    for tok in first_line.split_whitespace() {
        if tok.starts_with('#') {
            continue;
        }
        let mut folded = String::new();
        for c in tok.chars() {
            if c.is_ascii() {
                folded.push(c.to_ascii_lowercase());
            } else if let Some(f) = fold_char(c) {
                folded.push_str(f);
            }
        }
        for w in folded.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty()) {
            if words.len() >= 6 {
                break;
            }
            let add = w.len() + usize::from(!words.is_empty());
            if len + add > 40 {
                if words.is_empty() {
                    words.push(w[..40].to_string());
                }
                return words.join("-");
            }
            len += add;
            words.push(w.to_string());
        }
    }
    if words.is_empty() {
        "note".into()
    } else {
        words.join("-")
    }
}

/// A note's day: its date in the offset it was written with, not the reader's zone.
pub fn capture_day(t: &DateTime<FixedOffset>) -> chrono::NaiveDate {
    t.date_naive()
}

pub fn note_rel_path(created: &DateTime<FixedOffset>, slug: &str) -> PathBuf {
    let d = capture_day(created);
    PathBuf::from(format!("{:04}", d.year()))
        .join(format!("{:02}", d.month()))
        .join(d.format("%Y-%m-%d").to_string())
        .join(format!("{:02}{:02}-{slug}.md", created.hour(), created.minute()))
}

fn ts(dt: &DateTime<FixedOffset>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::Secs, false)
}

fn tag_names(body: &str) -> Vec<String> {
    extract_tags(body).into_iter().map(|t| t.display).collect()
}

pub fn render_new(id: Ulid, created: &DateTime<FixedOffset>, body: &str) -> String {
    render_new_with(id, created, body, &[], None)
}

pub fn render_new_with(
    id: Ulid,
    created: &DateTime<FixedOffset>,
    body: &str,
    attachments: &[Attachment],
    ctx: Option<&AppContext>,
) -> String {
    render_new_tagged(id, created, body, attachments, ctx, &[])
}

/// Like `render_new_with`; `extra_fm_tags` are carried into the front matter after the body's
/// inline tags (case-insensitive duplicates dropped).
pub fn render_new_tagged(
    id: Ulid,
    created: &DateTime<FixedOffset>,
    body: &str,
    attachments: &[Attachment],
    ctx: Option<&AppContext>,
    extra_fm_tags: &[String],
) -> String {
    render_new_note(id, created, body, attachments, ctx, extra_fm_tags, &[])
}

/// A new note pinned to the pages `pins` (`notrino_pins`): `render_new_tagged` with no attachments and no
/// app context, plus the key when `pins` isn't empty.
pub fn render_new_pinned(
    id: Ulid,
    created: &DateTime<FixedOffset>,
    body: &str,
    extra_fm_tags: &[String],
    pins: &[String],
) -> String {
    render_new_note(id, created, body, &[], None, extra_fm_tags, pins)
}

/// Every new note's text: `render_new_tagged`'s, plus `notrino_pins` when `pins` isn't empty.
pub(crate) fn render_new_note(
    id: Ulid,
    created: &DateTime<FixedOffset>,
    body: &str,
    attachments: &[Attachment],
    ctx: Option<&AppContext>,
    extra_fm_tags: &[String],
    pins: &[String],
) -> String {
    let mut fm = FrontMatter::new_empty();
    fm.set_scalar("id", &id.to_string());
    fm.set_scalar("created", &ts(created));
    fm.set_flow_list("tags", &merge_front_matter_tags(extra_fm_tags, &[], &tag_names(body)));
    if !attachments.is_empty() {
        set_attachments(&mut fm, attachments);
    }
    if let Some(c) = ctx {
        set_app_context(&mut fm, c);
    }
    if !pins.is_empty() {
        fm.set_flow_list(PINS_KEY, pins);
    }
    frontmatter::render(&Document { fm: Some(fm), body: body.to_string() })
}

/// Appends a timestamped block. `rel` and `meta` (the file's stat, taken before this write) are
/// used only when the file has no `created` (or no id): what is added is the derived id and
/// `created` that `parse_note` already reports for it, so the note keeps its id and date.
pub fn append_text(
    existing: &str,
    at: &DateTime<FixedOffset>,
    text: &str,
    rel: &Path,
    meta: impl Into<FileMeta>,
) -> Result<String, FmError> {
    append_text_with(existing, at, text, rel, meta, &[], |_| None)
}

/// Like `append_text`, and also rewrites `attachments:` to match the new body's links, keeping
/// existing metadata and using `new` (just-saved shots) for entries that have none.
/// `app_context` is never touched.
pub fn append_text_with(
    existing: &str,
    at: &DateTime<FixedOffset>,
    text: &str,
    rel: &Path,
    meta: impl Into<FileMeta>,
    new: &[Attachment],
    png_mtime: impl Fn(&Path) -> Option<DateTime<FixedOffset>>,
) -> Result<String, FmError> {
    let doc = frontmatter::parse(existing)?;
    let mut body = doc.body.trim_end_matches(['\n', '\r']).to_string();
    body.push_str(&format!("\n\n*+ {}*\n{}", at.format("%Y-%m-%d %H:%M"), text));
    render_with_body(doc, body, at, rel, &meta.into(), new, png_mtime)
}

/// Replaces the whole body with `new_body` (converted to the file's line-ending style). Front
/// matter is kept byte-for-byte apart from `updated`, `tags`, `attachments` and a missing `created`,
/// which follow the same rules as `append_text_with`. `rel`/`meta` matter only for a file with no `created` (or
/// no front matter): they give it the `created` (and id) that `parse_note` already reports.
pub fn replace_body_text(
    existing: &str,
    new_body: &str,
    at: &DateTime<FixedOffset>,
    rel: &Path,
    meta: impl Into<FileMeta>,
) -> Result<String, FmError> {
    replace_body_text_with(existing, new_body, at, rel, meta, &[], |_| None)
}

/// Like `replace_body_text`, with just-saved shots `new` and a PNG mtime lookup (see `append_text_with`).
pub fn replace_body_text_with(
    existing: &str,
    new_body: &str,
    at: &DateTime<FixedOffset>,
    rel: &Path,
    meta: impl Into<FileMeta>,
    new: &[Attachment],
    png_mtime: impl Fn(&Path) -> Option<DateTime<FixedOffset>>,
) -> Result<String, FmError> {
    let doc = frontmatter::parse(existing)?;
    // Body's own line-ending style first, then the file's, then LF.
    let first_crlf = |t: &str| t.find('\n').map(|i| t[..i].ends_with('\r'));
    let crlf = first_crlf(&doc.body).or_else(|| first_crlf(existing)).unwrap_or(false);
    let lf = new_body.replace("\r\n", "\n");
    let body = if crlf { lf.replace('\n', "\r\n") } else { lf };
    render_with_body(doc, body, at, rel, &meta.into(), new, png_mtime)
}

/// Shared by append and replace: renders `doc` with `body`, pinning `created`, setting `updated`
/// (unless it holds a value the reader doesn't understand), merging tags (inline-tags rule,
/// relative to the old body) and reconciling `attachments` with body links.
/// `Refused` when `tags` or `attachments` holds a value the reader doesn't fully understand, or
/// when an edit would change anything else in the front matter.
fn render_with_body(
    doc: Document,
    mut body: String,
    at: &DateTime<FixedOffset>,
    rel: &Path,
    meta: &FileMeta,
    new: &[Attachment],
    png_mtime: impl Fn(&Path) -> Option<DateTime<FixedOffset>>,
) -> Result<String, FmError> {
    let mut old_body = doc.body;
    let mut fm = dated_front_matter(doc.fm, &mut [&mut old_body, &mut body], rel, meta)?;
    if !list_understood(&fm, "tags") {
        return Err(FmError::Refused);
    }
    if updated_understood(&fm) {
        fm.try_set_scalar("updated", &ts(at))?;
    }
    let old_tags = fm.get_tags();
    let merged = merge_front_matter_tags(&old_tags, &tag_names(&old_body), &tag_names(&body));
    // Tags that come out the same are left exactly as written (a block list, a plain string).
    let lower = |l: &[String]| l.iter().map(|t| t.to_lowercase()).collect::<std::collections::BTreeSet<_>>();
    if lower(&merged) != lower(&old_tags) {
        fm.try_set_flow_list("tags", &merged)?;
    }
    let mut entries = fm_attachments(&fm);
    entries.extend_from_slice(new);
    let list = reconcile_attachments(rel, &body, &entries, png_mtime);
    try_set_attachments(&mut fm, &list)?;
    Ok(frontmatter::render(&Document { fm: Some(fm), body }))
}

/// The front matter a write gives the note so that it keeps its id and date: the write resets the file's
/// birth time, which a note without `created` is dated from. A file with no front matter gains front matter
/// holding the id and `created` that `parse_note` reports for it (from `rel` and `meta`, the file's stat
/// before the write); a byte order mark at the start of the first of `bodies` moves in front of the new
/// fence, and is taken off each of them. Otherwise `fm` is kept, and an absent `created` is pinned the same
/// way. A `created` key with a value is the user's, readable or not, and is never written. An empty one
/// (Obsidian's blank Date property) holds nothing, so it is pinned like an absent one.
fn dated_front_matter(
    fm: Option<FrontMatter>,
    bodies: &mut [&mut String],
    rel: &Path,
    meta: &FileMeta,
) -> Result<FrontMatter, FmError> {
    let mut fm = match fm {
        Some(fm) => fm,
        None => {
            let mut fm = FrontMatter::new_empty();
            fm.set_scalar("id", &derived_id(rel).to_string());
            fm.set_scalar("created", &ts(&fallback_created(rel, meta)));
            if bodies.first().is_some_and(|b| b.starts_with('\u{feff}')) {
                for b in bodies.iter_mut() {
                    if let Some(rest) = b.strip_prefix('\u{feff}') {
                        **b = rest.to_string();
                    }
                }
                fm.add_bom();
            }
            fm
        }
    };
    if matches!(fm_value(&fm, "created"), None | Some(serde_yaml::Value::Null)) {
        fm.try_set_scalar("created", &ts(&fallback_created(rel, meta)))?;
    }
    Ok(fm)
}

/// `existing` with `page_uri` added to or removed from `notrino_pins`; `None` when nothing changes.
///
/// The current entries are `pins`' (a list, or a lone string as one entry), compared by their canonical
/// form (`PageUri::to_uri`); one that is no page address is kept as written and never matches (a number or
/// boolean entry is written back as a string: `1` becomes `'1'`). Adding
/// appends `page_uri`'s canonical form unless an entry matches; removing drops every entry that does. The
/// key is rewritten as a flow list (`try_set_flow_list`), `[]` once the last pin goes. Nothing else changes:
/// not `updated`, `tags` or `attachments`, nor a byte of the body or of any other key, except what keeps the
/// note's id and date through the write (`dated_front_matter`, with `rel` and `meta` as `append_text` takes
/// them).
///
/// `Invalid` when the front matter doesn't parse. `Refused` when `page_uri` is no page address, when
/// `notrino_pins` holds a value `pins` doesn't read in full (a rewrite would lose it), or when the rewrite
/// would change anything else in the front matter.
pub fn set_pin_text(
    existing: &str,
    page_uri: &str,
    on: bool,
    rel: &Path,
    meta: impl Into<FileMeta>,
) -> Result<Option<String>, FmError> {
    let page = PageUri::parse(page_uri).ok_or(FmError::Refused)?.to_uri();
    let doc = frontmatter::parse(existing)?;
    let entries = match &doc.fm {
        Some(fm) if !list_understood(fm, PINS_KEY) => return Err(FmError::Refused),
        Some(fm) => pins(fm),
        None => Vec::new(),
    };
    let is_page = |e: &String| PageUri::parse(e).is_some_and(|p| p.to_uri() == page);
    let pinned = entries.iter().any(is_page);
    let new_entries = match (on, pinned) {
        (true, false) => entries.into_iter().chain([page]).collect::<Vec<_>>(),
        (false, true) => entries.into_iter().filter(|e| !is_page(e)).collect(),
        _ => return Ok(None),
    };
    let mut body = doc.body;
    let mut fm = dated_front_matter(doc.fm, &mut [&mut body], rel, &meta.into())?;
    fm.try_set_flow_list(PINS_KEY, &new_entries)?;
    Ok(Some(frontmatter::render(&Document { fm: Some(fm), body })))
}

/// A change to one note's tags (`edit_tags_text`). `Add` holds the tag as it is to be written; `Remove` and
/// `Rename`'s `old` hold a key (lowercase); `Rename`'s `new` is the new name as typed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TagEdit {
    Add(String),
    Remove(String),
    Rename { old: String, new: String },
}

/// `existing` with `edit` made; `None` when nothing changes.
///
/// - `Add`: nothing when the note has the tag (inline or in `tags:`, by key); else it is appended to `tags:`
///   (created if absent). The body is untouched.
/// - `Remove`: the `tags:` entries of exactly that key go, and each inline tag of exactly that key loses its `#`
///   (`#sailing` reads `sailing`), so the sentence still reads. Sub-tags (`#sailing/sub`) stay.
/// - `Rename`: each tag that is `old` or under it (`tags::tag_matches`) has that part replaced by `new`, the rest
///   keeping its spelling: inline tags (`tags::tag_spans`), `tags:` entries, `notrino_pins` entries that are tag
///   pages, and `notrino://tag/…` addresses in the body outside code. `tags:` and the pins are deduped by key
///   after, the first kept, as a rename onto a tag the note has merges the two.
///
/// Only the keys that change are rewritten, as flow lists (`try_set_flow_list`); nothing else changes, not even
/// `updated`, except what keeps the note's id and date through the write (`dated_front_matter`, with `rel` and
/// `meta` as `append_text` takes them).
///
/// `Invalid` when the front matter doesn't parse. `Refused` when the tag to add or the new name isn't a valid
/// tag (`tags::valid_tag_name`), when `tags` (or, for a rename, `notrino_pins`) holds a value it doesn't read in
/// full, or when the rewrite would change anything else in the front matter.
pub fn edit_tags_text(
    existing: &str,
    edit: &TagEdit,
    rel: &Path,
    meta: impl Into<FileMeta>,
) -> Result<Option<String>, FmError> {
    let doc = frontmatter::parse(existing)?;
    if let TagEdit::Add(name) | TagEdit::Rename { new: name, .. } = edit {
        if !valid_tag_name(name) {
            return Err(FmError::Refused);
        }
    }
    let understood = |key: &str| doc.fm.as_ref().is_none_or(|fm| list_understood(fm, key));
    if !understood("tags") || (matches!(edit, TagEdit::Rename { .. }) && !understood(PINS_KEY)) {
        return Err(FmError::Refused);
    }
    let tags = doc.fm.as_ref().map(FrontMatter::get_tags).unwrap_or_default();
    let (mut new_tags, mut new_pins, mut edits) = (None, None, Vec::new());
    match edit {
        TagEdit::Add(name) => {
            let key = name.to_lowercase();
            if !tags.iter().any(|t| t.to_lowercase() == key) && !tag_spans(&doc.body).iter().any(|s| s.key == key) {
                new_tags = Some(tags.iter().cloned().chain([name.clone()]).collect());
            }
        }
        TagEdit::Remove(key) => {
            let kept: Vec<String> = tags.iter().filter(|t| t.to_lowercase() != *key).cloned().collect();
            new_tags = (kept.len() != tags.len()).then_some(kept);
            let hashes = tag_spans(&doc.body).into_iter().filter(|s| s.key == *key);
            edits.extend(hashes.map(|s| (s.range.start..s.range.start + 1, String::new())));
        }
        TagEdit::Rename { old, new } => {
            let renamed: Vec<String> = tags.iter().map(|t| rename_tag(t, old, new).unwrap_or_else(|| t.clone())).collect();
            new_tags = (renamed != tags).then(|| first_of_each(renamed, |t| Some(t.to_lowercase())));
            let entries = doc.fm.as_ref().map(pins).unwrap_or_default();
            let moved: Vec<String> = entries.iter().map(|e| moved_tag_page(e, old, new).unwrap_or_else(|| e.clone())).collect();
            new_pins = (moved != entries).then(|| first_of_each(moved, |e| PageUri::parse(e).map(|p| p.to_uri())));
            for s in tag_spans(&doc.body) {
                if let Some(d) = rename_tag(&s.display, old, new).filter(|d| *d != s.display) {
                    edits.push((s.range, format!("#{d}")));
                }
            }
            for r in tag_page_addresses(&doc.body) {
                if let Some(to) = moved_tag_page(&doc.body[r.clone()], old, new) {
                    edits.push((r, to));
                }
            }
        }
    }
    if edits.is_empty() && new_tags.is_none() && new_pins.is_none() {
        return Ok(None);
    }
    let mut body = with_edits(&doc.body, edits);
    let mut fm = dated_front_matter(doc.fm, &mut [&mut body], rel, &meta.into())?;
    if let Some(t) = new_tags {
        fm.try_set_flow_list("tags", &t)?;
    }
    if let Some(p) = new_pins {
        fm.try_set_flow_list(PINS_KEY, &p)?;
    }
    Ok(Some(frontmatter::render(&Document { fm: Some(fm), body })))
}

/// `items` with each one whose key an earlier one has dropped; one with no key is kept.
fn first_of_each(items: Vec<String>, key: impl Fn(&str) -> Option<String>) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    items.into_iter().filter(|i| key(i).is_none_or(|k| seen.insert(k))).collect()
}

/// Where the page address `uri` goes when the tag `old` is renamed `new` (`tags::rename_tag`), in canonical form:
/// `None` unless it is a tag page (`PageUri::Tag`, read as `PageUri::parse` reads it: percent-decoded,
/// lowercased) of `old` or under it whose address changes.
fn moved_tag_page(uri: &str, old: &str, new: &str) -> Option<String> {
    let Some(PageUri::Tag(key)) = PageUri::parse(uri) else { return None };
    let moved = PageUri::Tag(rename_tag(&key, old, new)?.to_lowercase()).to_uri();
    (moved != PageUri::Tag(key).to_uri()).then_some(moved)
}

/// The byte ranges of the tag page addresses in `body` outside code blocks and inline code: `notrino://tag/` in
/// any case, not inside a longer scheme, and the key after it as far as tag characters and `%` escapes go (a
/// `?query`, a `#fragment` and whatever ends a link stay outside).
fn tag_page_addresses(body: &str) -> Vec<Range<usize>> {
    let prefix = format!("{}://tag/", PageUri::SCHEME);
    let code: Vec<Range<usize>> = Parser::new_ext(body, crate::md::options())
        .into_offset_iter()
        .filter_map(|(ev, r)| matches!(ev, Event::Start(MdTag::CodeBlock(_)) | Event::Code(_)).then_some(r))
        .collect();
    let in_scheme = |c: char| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.');
    let lower = body.to_ascii_lowercase();
    lower
        .match_indices(&prefix)
        .map(|(start, _)| start)
        .filter(|&start| !body[..start].ends_with(in_scheme) && !crate::md::in_blocks(&code, start))
        .map(|start| {
            let key = &body[start + prefix.len()..];
            start..start + prefix.len() + key.find(|c: char| !is_tag_char(c) && c != '%').unwrap_or(key.len())
        })
        .collect()
}

/// `text` with each `(range, replacement)` of `edits` made; one overlapping an earlier one is left out.
fn with_edits(text: &str, mut edits: Vec<(Range<usize>, String)>) -> String {
    edits.sort_by_key(|(r, _)| r.start);
    let (mut out, mut pos) = (String::with_capacity(text.len()), 0);
    for (r, with) in edits {
        if r.start >= pos {
            out.push_str(&text[pos..r.start]);
            out.push_str(&with);
            pos = r.end;
        }
    }
    out.push_str(&text[pos..]);
    out
}

/// `existing` with its front-matter `id` set to `id`: a duplicate kept as a note of its own. Nothing else changes, not
/// even `updated`, except what keeps the note's date through the write (`dated_front_matter`, with `rel` and `meta` as
/// `append_text` takes them). `Invalid` when the front matter doesn't parse; `Refused` when the rewrite would change
/// anything else in it.
pub fn set_id_text(existing: &str, id: Ulid, rel: &Path, meta: impl Into<FileMeta>) -> Result<String, FmError> {
    let doc = frontmatter::parse(existing)?;
    let mut body = doc.body;
    let mut fm = dated_front_matter(doc.fm, &mut [&mut body], rel, &meta.into())?;
    fm.try_set_scalar("id", &id.to_string())?;
    Ok(frontmatter::render(&Document { fm: Some(fm), body }))
}

/// The id of a file whose front matter has none, and the key a copy is listed under: the first 10
/// bytes of blake3 over the slash-joined path as the random part, timestamp 0 (which marks a
/// derived id). The path alone, so the id holds through edits.
pub fn derived_id(rel: &Path) -> Ulid {
    let joined = rel.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/");
    let h = blake3::hash(joined.as_bytes());
    let mut r = [0u8; 16];
    r[6..].copy_from_slice(&h.as_bytes()[..10]);
    Ulid::from_parts(0, u128::from_be_bytes(r))
}

/// The key a note's history is kept under (`history`): its front-matter `id`, else its path's own id
/// (`derived_id`), as `parse_note` and `parse_note_lenient` give it.
pub fn note_key(rel: &Path, text: &str) -> Ulid {
    frontmatter::parse(text)
        .ok()
        .and_then(|doc| doc.fm?.get_str("id"))
        .and_then(|s| Ulid::from_string(s.trim()).ok())
        .unwrap_or_else(|| derived_id(rel))
}

/// `[[a|b]]` becomes `b`, `[[a]]` and `[[a#h]]` become themselves; a `!` embed marker goes with it.
fn wikilink_text(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(open) = rest.find("[[") {
        let Some(len) = rest[open + 2..].find("]]") else { break };
        let inner = &rest[open + 2..open + 2 + len];
        if inner.is_empty() || inner.contains(['[', '\n']) {
            out.push_str(&rest[..open + 2]);
            rest = &rest[open + 2..];
            continue;
        }
        out.push_str(rest[..open].strip_suffix('!').unwrap_or(&rest[..open]));
        out.push_str(inner.split_once('|').map_or(inner, |(_, shown)| shown));
        rest = &rest[open + 2 + len + 2..];
    }
    out.push_str(rest);
    out
}

/// The line `first_line` and `first_line_markdown` both start from: the first one that isn't blank, a bare `---`
/// (thematic break / stray front-matter fence, never a useful title) or a picture alone.
fn first_line_pick(body: &str) -> &str {
    body.lines().map(str::trim).find(|l| !l.is_empty() && *l != "---" && !is_image_only_line(l)).unwrap_or("")
}

/// The most chars `first_line_markdown` keeps.
const FIRST_LINE_MD_CHARS: usize = 300;

/// A note's first line (the one `first_line` is made from) with its inline Markdown kept: only the block prefix is
/// dropped (an ATX heading's `#`s, `>`, a bullet, a task box, a list number), `FIRST_LINE_MD_CHARS` chars at most.
pub fn first_line_markdown(body: &str) -> String {
    let mut s = first_line_pick(body);
    loop {
        let t = s.trim_start();
        let hashes = t.chars().take_while(|&c| c == '#').count();
        let after = &t[hashes..];
        let next = if (1..=6).contains(&hashes) && (after.is_empty() || after.starts_with(' ')) {
            after
        } else if let Some(rest) = t.strip_prefix('>') {
            rest
        } else if let Some(rest) = ["- [ ] ", "- [x] ", "- [X] ", "- ", "* ", "+ "].iter().find_map(|p| t.strip_prefix(p)) {
            rest
        } else {
            let digits = t.chars().take_while(char::is_ascii_digit).count();
            match t[digits..].strip_prefix(". ") {
                Some(rest) if digits > 0 => rest,
                _ => break,
            }
        };
        s = next;
    }
    s.trim().chars().take(FIRST_LINE_MD_CHARS).collect()
}

fn clean_first_line(body: &str) -> String {
    let line = first_line_pick(body);
    let unlinked = wikilink_text(line);
    let mut s = unlinked.as_str();
    loop {
        let t = s.trim_start_matches(['#', '>', ' ']);
        let t = t
            .strip_prefix("- [ ]")
            .or_else(|| t.strip_prefix("- [x]"))
            .or_else(|| t.strip_prefix("- [X]"))
            .or_else(|| t.strip_prefix("- "))
            .or_else(|| t.strip_prefix("* "))
            .or_else(|| t.strip_prefix("+ "))
            .unwrap_or(t);
        let t = t.trim_start();
        if t == s {
            break;
        }
        s = t;
    }
    let digits = s.chars().take_while(|c| c.is_ascii_digit()).count();
    if digits > 0 && s[digits..].starts_with(". ") {
        s = s[digits + 2..].trim_start();
    }
    let cleaned: String = s.chars().filter(|c| !matches!(c, '*' | '_' | '`' | '~')).collect();
    cleaned.chars().take(120).collect()
}

/// The text the first line of a file whose front matter didn't parse is read from: skip the `---` fences (and the
/// YAML between them when there is a closing fence) so the list doesn't show `---`.
fn lenient_first_text(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let is_fence = |l: &str| l.trim() == "---";
    if lines.first().is_some_and(|l| is_fence(l)) {
        if let Some(close) = lines.iter().skip(1).position(|l| is_fence(l)) {
            let rest = lines[close + 2..].join("\n");
            if !clean_first_line(&rest).is_empty() {
                return rest;
            }
        }
    }
    text.to_string() // `first_line_pick` skips bare `---` lines itself
}

/// The `first_line_md` a fresh parse gives the note stored with `body` (`ParsedNote.body`), for an index filling it
/// from what it stored: a note whose front matter didn't parse keeps its whole file as its body, and its first line is
/// read past that front matter (`lenient_first_text`), as `parse_note_lenient` reads it; any other body is already
/// past its front matter, as `parse_note_with` reads it.
pub fn stored_first_line_markdown(body: &str) -> String {
    match frontmatter::parse(body) {
        Ok(_) => first_line_markdown(body),
        Err(_) => first_line_markdown(&lenient_first_text(body)),
    }
}

fn trunc_secs(dt: DateTime<FixedOffset>) -> DateTime<FixedOffset> {
    dt.with_nanosecond(0).unwrap_or(dt)
}

pub fn parse_note(rel: &Path, text: &str, meta: impl Into<FileMeta>) -> Result<ParsedNote, FmError> {
    parse_note_with(rel, text, meta, |_| None)
}

/// `png_mtime` gives the mtime of a linked file (path relative to the note's folder), used as
/// `captured` for links with no front matter entry.
pub fn parse_note_with(
    rel: &Path,
    text: &str,
    meta: impl Into<FileMeta>,
    png_mtime: impl Fn(&Path) -> Option<DateTime<FixedOffset>>,
) -> Result<ParsedNote, FmError> {
    let meta = meta.into();
    let doc = frontmatter::parse(text)?;
    let parse_dt = |s: String| parse_lenient(&s);
    let (mut id, mut created, mut updated, mut fm_tags) = (None, None, None, Vec::new());
    let (mut entries, mut app_context, mut pinned) = (Vec::new(), None, Vec::new());
    if let Some(fm) = &doc.fm {
        entries = fm_attachments(fm);
        app_context = fm_app_context(fm);
        pinned = pins(fm);
        id = fm.get_str("id").and_then(|s| Ulid::from_string(s.trim()).ok());
        created = fm.get_str("created").and_then(parse_dt);
        updated = fm.get_str("updated").and_then(parse_dt);
        fm_tags = fm.get_tags();
    }
    let mut tags = extract_tags(&doc.body);
    for t in fm_tags {
        let key = t.to_lowercase();
        if !tags.iter().any(|x| x.key == key) {
            tags.push(Tag { display: t, key });
        }
    }
    let first_line = clean_first_line(&doc.body);
    let first_line_md = first_line_markdown(&doc.body);
    let attachments = reconcile_attachments(rel, &doc.body, &entries, png_mtime);
    let picture_kinds = picture_kinds(rel, &doc.body);
    Ok(ParsedNote {
        id: id.unwrap_or_else(|| derived_id(rel)),
        rel_path: rel.to_path_buf(),
        created: trunc_secs(created.unwrap_or_else(|| fallback_created(rel, &meta))),
        updated,
        tags,
        body: doc.body,
        first_line,
        first_line_md,
        attachments,
        picture_kinds,
        app_context,
        stamp: meta.stamp(),
        pins: page_pins(pinned),
        downloading: false,
    })
}

/// Like `parse_note`, but invalid front matter is treated as plain body text
/// (derived id, `fallback_created`) so hand-written files are still indexable.
pub fn parse_note_lenient(rel: &Path, text: &str, meta: impl Into<FileMeta>) -> ParsedNote {
    let meta = meta.into();
    match parse_note(rel, text, meta) {
        Ok(n) => n,
        Err(_) => {
            let first = lenient_first_text(text);
            let attachments = reconcile_attachments(rel, text, &[], |_| None);
            ParsedNote {
                id: derived_id(rel),
                rel_path: rel.to_path_buf(),
                created: fallback_created(rel, &meta),
                updated: None,
                tags: extract_tags(text),
                body: text.to_string(),
                first_line: clean_first_line(&first),
                first_line_md: first_line_markdown(&first),
                picture_kinds: picture_kinds(rel, text),
                attachments,
                app_context: None,
                stamp: meta.stamp(),
                pins: Vec::new(),
                downloading: false,
            }
        }
    }
}

/// The note a stand-in (a file still in the cloud, `cloud`) is listed as until it arrives, from its path and dates
/// alone: its path's id (`derived_id`), no text, and for a first line its file's stem without the leading `HHMM-` of
/// `note_rel_path`, each `-` read as a space (`0942-grocery-list.md` → `grocery list`). A stem that starts with a date
/// (`2026-11-08.md`) keeps its year. It is `downloading`.
pub fn stand_in_note(rel: &Path, meta: FileMeta) -> ParsedNote {
    let stem = rel.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let b = stem.as_bytes();
    let dated = stem.get(..10).is_some_and(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").is_ok());
    let timed = b.len() >= 5 && b[..4].iter().all(u8::is_ascii_digit) && b[4] == b'-' && !dated;
    let first_line = stem[if timed { 5 } else { 0 }..].replace('-', " ");
    ParsedNote {
        id: derived_id(rel),
        rel_path: rel.to_path_buf(),
        created: fallback_created(rel, &meta),
        updated: None,
        tags: Vec::new(),
        body: String::new(),
        first_line_md: first_line.clone(),
        first_line,
        attachments: Vec::new(),
        picture_kinds: PictureKinds::default(),
        app_context: None,
        stamp: meta.stamp(),
        pins: Vec::new(),
        downloading: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures;

    #[test]
    fn first_line_markdown_keeps_inline_markdown() {
        let cases = [
            ("**bold text** test\nmore", "**bold text** test"),
            ("# Heading *it*\n", "Heading *it*"),
            ("#art is life bro\n", "#art is life bro"),
            ("---\n\n- [ ] buy `milk`\n", "buy `milk`"),
            ("> quote with snake_case\n", "quote with snake_case"),
            ("![](a.png)\nsecond [[Note|alias]]\n", "second [[Note|alias]]"),
            ("1. first ~~x~~", "first ~~x~~"),
        ];
        for (body, want) in cases {
            assert_eq!(first_line_markdown(body), want, "{body:?}");
        }
        assert_eq!(first_line_markdown(&"a".repeat(400)), "a".repeat(300));
        assert_eq!(first_line_markdown(&"é".repeat(400)), "é".repeat(300));
        assert_eq!(clean_first_line("#art is life bro\n"), "art is life bro");
    }
    use chrono::{Local, NaiveDate, NaiveTime};

    fn dt(s: &str) -> DateTime<FixedOffset> {
        DateTime::parse_from_rfc3339(s).unwrap()
    }

    #[test]
    fn a_stand_in_is_named_from_its_file() {
        let meta = FileMeta::from(dt("2026-11-08T09:42:00-08:00"));
        for (rel, line) in [
            ("2026/11/2026-11-08/0942-grocery-list.md", "grocery list"),
            ("Trip notes.md", "Trip notes"),
            ("2026-11-08.md", "2026 11 08"),
            ("094-x.md", "094 x"),
        ] {
            let n = stand_in_note(Path::new(rel), meta);
            assert_eq!(n.first_line, line, "{rel}");
            assert_eq!((n.id, n.rel_path.as_path(), n.body.as_str(), n.downloading), (derived_id(Path::new(rel)), Path::new(rel), "", true));
            assert_eq!(n.stamp, meta.stamp());
        }
        let n = stand_in_note(Path::new("2026/11/2026-11-08/0942-grocery-list.md"), meta);
        assert_eq!(capture_day(&n.created), NaiveDate::from_ymd_opt(2026, 11, 8).unwrap(), "the day in its path");
    }

    #[test]
    fn the_day_folder_is_the_capture_day() {
        let t = dt("2026-11-08T23:30:00-08:00"); // Nov 9 in UTC
        assert_eq!(capture_day(&t), NaiveDate::from_ymd_opt(2026, 11, 8).unwrap());
        assert!(note_rel_path(&t, "x").starts_with("2026/11/2026-11-08"));
        let u = dt("2026-11-09T08:00:00+09:00"); // Nov 8 in UTC
        assert_eq!(capture_day(&u), NaiveDate::from_ymd_opt(2026, 11, 9).unwrap());
        assert!(note_rel_path(&u, "x").starts_with("2026/11/2026-11-09"));
    }

    #[test]
    fn slugs() {
        assert_eq!(slugify("Try adding herb patch windows as features #sailing"), "try-adding-herb-patch-windows-as");
        assert_eq!(slugify("日本語のメモ"), "note");
        assert_eq!(slugify("#soup"), "note");
        assert_eq!(slugify("Café über"), "cafe-uber");
    }

    #[test]
    fn path() {
        let p = note_rel_path(&dt("2026-11-08T09:42:13-08:00"), "x");
        assert_eq!(p, PathBuf::from("2026/11/2026-11-08/0942-x.md"));
    }

    #[test]
    fn new_roundtrip() {
        let id = Ulid::new();
        let c = dt("2026-11-08T09:42:13-08:00");
        let s = render_new(id, &c, "x #sailing #soup");
        assert!(
            s.starts_with(&format!("---\nid: {id}\ncreated: 2026-11-08T09:42:13-08:00\ntags: [sailing, soup]\n---\n")),
            "{s}"
        );
        let n = parse_note(Path::new("a.md"), &s, c).unwrap();
        assert_eq!(n.id, id);
        assert_eq!(n.created, c);
        assert_eq!(n.body, "x #sailing #soup");
        let t: Vec<_> = n.tags.iter().map(|t| t.display.as_str()).collect();
        assert_eq!(t, ["sailing", "soup"]);
    }

    #[test]
    fn append() {
        let at = dt("2026-11-08T10:31:00-08:00");
        let src = "---\nid: 01J00000000000000000000000\ntags: [a, ext]\n---\nx #a";
        let m = dt("2026-11-01T08:00:00.250-08:00");
        let out = append_text(src, &at, "y #b", Path::new("a.md"), m).unwrap();
        let n = parse_note(Path::new("a.md"), &out, at).unwrap();
        assert!(n.body.ends_with("\n\n*+ 2026-11-08 10:31*\ny #b"));
        assert!(n.updated.is_some());
        let doc = frontmatter::parse(&out).unwrap();
        assert_eq!(doc.fm.unwrap().get_list("tags"), ["a", "b", "ext"]);

        // No front matter: keeps the id (from the path) and created (from the stat) that parse_note derived.
        let rel = Path::new("2026/hand.md");
        let before = parse_note(rel, "plain text\n", m).unwrap();
        let out = append_text("plain text\n", &at, "z", rel, m).unwrap();
        let fm = frontmatter::parse(&out).unwrap().fm.unwrap();
        assert_eq!(fm.get_str("id").unwrap(), before.id.to_string());
        assert_eq!(fm.get_str("created").unwrap(), "2026-11-01T08:00:00-08:00");
        let after = parse_note(rel, &out, at).unwrap();
        assert_eq!(after.id, before.id);
        assert_eq!(after.created, before.created);

        assert_eq!(append_text("---\n: [\n---\nx", &at, "z", rel, m), Err(FmError::Invalid));
    }

    fn at() -> DateTime<FixedOffset> {
        dt("2026-11-08T10:31:00-08:00")
    }
    fn m() -> DateTime<FixedOffset> {
        dt("2026-11-01T08:00:00-08:00")
    }
    fn yaml_map(text: &str) -> serde_yaml::Mapping {
        serde_yaml::from_str(&frontmatter::parse(text).unwrap().fm.unwrap().to_yaml()).unwrap()
    }

    #[test]
    fn every_obsidian_shape_survives_two_appends() {
        for (rel, src) in [
            ("Daily/2026-11-08.md", fixtures::BLOCK_LISTS),
            ("Inbox/idea.md", fixtures::BLOCK_MAP),
            ("Inbox/idea.md", fixtures::COMMENTED_LIST),
        ] {
            let once = append_text(src, &at(), "one", Path::new(rel), m()).unwrap();
            let twice = append_text(&once, &at(), "two", Path::new(rel), m()).unwrap();
            let (a, b) = (yaml_map(src), yaml_map(&twice));
            for (k, v) in &a {
                if !["tags", "updated"].contains(&k.as_str().unwrap()) {
                    assert_eq!(b.get(k), Some(v), "{rel}: {k:?}");
                }
            }
        }
    }

    #[test]
    fn a_bom_file_keeps_one_front_matter_block_and_its_bom() {
        let out = append_text(fixtures::BOM_NOTE, &at(), "more", Path::new("Inbox/idea.md"), m()).unwrap();
        assert!(out.starts_with("\u{feff}---\n") && out.matches("---").count() == 2, "{out:?}");
        let out = append_text("\u{feff}hello\n", &at(), "more", Path::new("Inbox/idea.md"), m()).unwrap();
        assert!(out.starts_with("\u{feff}---\nid: ") && out.matches('\u{feff}').count() == 1, "{out:?}");
    }

    #[test]
    fn string_tags_are_read_and_left_alone() {
        let rel = Path::new("Daily/2026-11-08.md");
        let keys: Vec<_> = parse_note(rel, fixtures::STRING_TAGS, m()).unwrap().tags.into_iter().map(|t| t.key).collect();
        assert_eq!(keys, ["work", "reading"]);
        assert!(append_text(fixtures::STRING_TAGS, &at(), "more", rel, m()).unwrap().contains("\ntags: work, reading\n"));
        assert!(append_text(fixtures::STRING_TAGS, &at(), "more #new", rel, m()).unwrap().contains("\ntags: [new, work, reading]\n"));
    }

    #[test]
    fn unchanged_tags_keep_their_block_list_and_an_absent_key_stays_absent() {
        let out = append_text(fixtures::BLOCK_LISTS, &at(), "more", Path::new("Daily/2026-11-08.md"), m()).unwrap();
        assert!(out.contains("tags:\n  - work\n  - reading\naliases:"), "{out}");
        let out = append_text("---\nid: 01J00000000000000000000000\n---\nx", &at(), "y", Path::new("a.md"), m()).unwrap();
        assert!(!out.contains("tags:"), "{out}");
    }

    #[test]
    fn unsafe_attachment_paths_are_dropped_on_append() {
        let src = "---\nid: 01J00000000000000000000000\nattachments:\n  - file: ../../x.png\n  - file: /etc/passwd\n---\nx\n";
        let out = append_text(src, &at(), "more", Path::new("a.md"), m()).unwrap();
        assert!(!out.contains("/etc/passwd"), "{out}");
    }

    #[test]
    fn attachments_that_come_out_the_same_are_left_as_written() {
        let rel = Path::new("Inbox/idea.md");
        let src = "---\nid: 01J00000000000000000000000\nattachments:\n---\nx\n";
        for out in [append_text(src, &at(), "y", rel, m()).unwrap(), replace_body_text(src, "y", &at(), rel, m()).unwrap()] {
            assert!(out.contains("\nattachments:\n") && !out.contains("[]"), "{out}");
        }
        // A block-map list it reads in full, matching the body's links, keeps its layout.
        let list = "attachments:\n  - file: idea.assets/screen-1.png\n    ocr: idea.assets/screen-1.ocr.txt\n    captured: 2026-11-08T09:42:00-08:00\n";
        let src = format!("---\n{list}---\n![s](idea.assets/screen-1.png)\n");
        let out = append_text(&src, &at(), "y", rel, m()).unwrap();
        assert!(out.contains(list), "{out}");
    }

    #[test]
    fn values_it_does_not_understand_are_refused() {
        let rel = Path::new("Inbox/idea.md");
        for src in ["---\nattachments: [paper.pdf]\n---\nx\n", "---\ntags: 2026\n---\nx\n"] {
            assert_eq!(append_text(src, &at(), "more", rel, m()), Err(FmError::Refused), "{src:?}");
            assert_eq!(replace_body_text(src, "new", &at(), rel, m()), Err(FmError::Refused), "{src:?}");
        }
    }

    #[test]
    fn a_rewrite_that_would_add_a_key_is_refused() {
        // `tags` is the string "a, b: c"; a new tag rewrites it, and a plain rewrite would leave `b: c"` as a key.
        let src = "---\ntags: \"a,\nb: c\"\n---\nx\n";
        assert_eq!(append_text(src, &at(), "more #z", Path::new("Inbox/idea.md"), m()), Err(FmError::Refused));
    }

    #[test]
    fn obsidian_created_without_an_offset_is_local_time() {
        assert_eq!(
            parse_note(Path::new("Inbox/idea.md"), fixtures::BLOCK_LISTS, m()).unwrap().created,
            crate::dates::parse_lenient("2026-11-08T09:42").unwrap()
        );
        assert_eq!(parse_note(Path::new("Inbox/idea.md"), fixtures::STRING_TAGS, m()).unwrap().created.with_timezone(&Local).time(), NaiveTime::MIN);
    }

    #[test]
    fn an_unreadable_created_falls_back_and_is_never_overwritten() {
        let (rel, src) = (Path::new("Daily/2026-11-08.md"), "---\ncreated: Sunday 8th November 2026\n---\nx\n");
        assert_eq!(parse_note(rel, src, m()).unwrap().created.with_timezone(&Local).date_naive(), NaiveDate::from_ymd_opt(2026, 11, 8).unwrap());
        let out = append_text(src, &at(), "y", rel, m()).unwrap();
        assert!(out.contains("\ncreated: Sunday 8th November 2026\n") && out.matches("created:").count() == 1, "{out}");
    }

    #[test]
    fn the_first_write_pins_created_from_the_times_before_it() {
        let rel = Path::new("Daily/2026-11-05.md");
        let src = "---\ntags: [a]\n---\nx\n";
        let before = parse_note(rel, src, m()).unwrap().created;
        for out in [append_text(src, &at(), "y", rel, m()).unwrap(), replace_body_text(src, "y", &at(), rel, m()).unwrap()] {
            assert_eq!(out.matches("created:").count(), 1, "{out}");
            assert_eq!(parse_note(rel, &out, at()).unwrap().created, before, "{out}");
        }
        // No front matter at all: the added front matter carries the same date.
        let out = append_text(fixtures::NO_FRONT_MATTER, &at(), "y", rel, m()).unwrap();
        assert_eq!(parse_note(rel, &out, at()).unwrap().created, parse_note(rel, fixtures::NO_FRONT_MATTER, m()).unwrap().created);
        // An empty `created:` (Obsidian's blank Date property) holds nothing: it is pinned in place.
        for src in ["---\ncreated:\n---\nx\n", "---\ncreated:\ntags: [a]\n---\nx\n"] {
            let out = append_text(src, &at(), "y", rel, m()).unwrap();
            assert!(out.starts_with("---\ncreated: 2026-11-0") && out.matches("created:").count() == 1, "{out}");
            assert_eq!(parse_note(rel, &out, at()).unwrap().created, parse_note(rel, src, m()).unwrap().created, "{out}");
        }
    }

    #[test]
    fn an_updated_value_it_does_not_understand_is_left_as_written() {
        let rel = Path::new("Inbox/idea.md");
        for v in ["updated: {by: me}\n", "updated:\n  by: me\n  on: 2026-11-08\n", "updated: Sunday 8th November 2026\n"] {
            let src = format!("---\ncreated: 2026-11-08T09:42\n{v}---\nx\n");
            let out = append_text(&src, &at(), "y", rel, m()).unwrap();
            assert!(out.contains(&format!("\n{v}---\n")) && out.matches("updated").count() == 1, "{out}");
            let out = replace_body_text(&src, "y", &at(), rel, m()).unwrap();
            assert!(out.contains(&format!("\n{v}---\n")) && out.matches("updated").count() == 1, "{out}");
        }
        // One it reads, or an empty one, moves forward.
        for src in ["---\nupdated: 2026-11-08 09:42\n---\nx\n", "---\nupdated:\n---\nx\n"] {
            let out = append_text(src, &at(), "y", rel, m()).unwrap();
            assert!(out.contains("\nupdated: 2026-11-08T10:31:00-08:00\n"), "{out}");
        }
        assert_eq!(parse_note(rel, "---\nupdated: 2026-11-08 09:42\n---\nx\n", m()).unwrap().updated, crate::dates::parse_lenient("2026-11-08T09:42"));
    }

    #[test]
    fn derived_id_stable() {
        let m = dt("2026-11-08T09:42:13-08:00");
        let a = parse_note(Path::new("a.md"), "hi", m).unwrap();
        let b = parse_note(Path::new("a.md"), "hi", m).unwrap();
        assert_eq!(a.id, b.id);
        assert_eq!(a.created, m);
        assert_eq!(a.first_line, "hi");
    }

    #[test]
    fn a_derived_id_is_the_path_alone() {
        let p = Path::new("Inbox/idea.md");
        let a = parse_note(p, fixtures::NO_FRONT_MATTER, dt("2026-11-08T09:42:13-08:00")).unwrap().id;
        assert_eq!(a, parse_note(p, "edited", dt("2026-11-12T08:00:00-08:00")).unwrap().id);
        assert_eq!(a, parse_note_lenient(p, "---\n: [\n---\nbroken", dt("2026-11-12T08:00:00-08:00")).id);
        assert_ne!(a, parse_note(Path::new("Inbox/other.md"), "x", dt("2026-11-08T09:42:13-08:00")).unwrap().id);
        assert_eq!((a.timestamp_ms(), a), (0, derived_id(&["Inbox", "idea.md"].iter().collect::<PathBuf>())));
        // The first write keeps it.
        let out = append_text(fixtures::NO_FRONT_MATTER, &dt("2026-11-12T08:00:00-08:00"), "more", p, dt("2026-11-12T08:00:00-08:00")).unwrap();
        assert!(out.starts_with(&format!("---\nid: {a}\n")), "{out}");
    }

    #[test]
    fn pins_are_read_from_a_flat_namespaced_list() {
        let p = |fm: &str| parse_note(Path::new("a.md"), &format!("---\n{fm}\n---\nx\n"), m()).unwrap().pins;
        assert_eq!(
            p("notrino_pins: [notrino://tag/Sailing, notrino://day/2026-11-05, nonsense, notrino://tag/sailing]"),
            ["notrino://tag/sailing", "notrino://day/2026-11-05"]
        );
        assert_eq!(p("notrino_pins: notrino://tag/a"), ["notrino://tag/a"]);
        assert_eq!(p("notrino_pins:\n  - notrino://app/com.apple.Terminal"), ["notrino://app/com.apple.Terminal"]);
        assert!(p("id: 01J00000000000000000000000").is_empty());
        assert!(p("notrino_pins: {a: b}").is_empty());
        // The reader gives the entries as written; only the parse keeps page addresses.
        let fm = frontmatter::parse("---\nnotrino_pins:\n  - notrino://tag/A\n  - obsidian://x\n---\n").unwrap().fm.unwrap();
        assert_eq!(pins(&fm), ["notrino://tag/A", "obsidian://x"]);
        for blank in ["\"\"", "''", "\"  \""] {
            let fm = frontmatter::parse(&format!("---\nnotrino_pins: {blank}\n---\n")).unwrap().fm.unwrap();
            assert!(pins(&fm).is_empty(), "a blank string is no entry: {blank}");
        }
        assert_eq!(PINS_KEY, "notrino_pins");
        assert!(parse_note_lenient(Path::new("a.md"), "---\n: [\nnotrino_pins: [notrino://tag/a]\n---\nx", m()).pins.is_empty());
    }

    /// `set_pin_text` on a note at `Inbox/idea.md` (no date in its path) last saved at `m()`.
    fn pin(text: &str, page_uri: &str, on: bool) -> Result<Option<String>, FmError> {
        set_pin_text(text, page_uri, on, Path::new("Inbox/idea.md"), m())
    }
    const DATED: &str = "created: 2026-11-05T09:00:00-08:00\n";

    #[test]
    fn pinning_adds_one_flat_entry_and_changes_nothing_else() {
        for src in [fixtures::BLOCK_LISTS, fixtures::BLOCK_MAP] {
            for eol in ["\n", "\r\n"] {
                let src = src.replace('\n', eol);
                let out = pin(&src, "notrino://tag/Sailing", true).unwrap().unwrap();
                let line = format!("notrino_pins: [notrino://tag/sailing]{eol}");
                assert!(out.contains(&format!("{eol}{line}---{eol}")), "{out:?}");
                assert_eq!(out.replacen(&line, "", 1), src, "every other byte stays");
                assert_eq!(parse_note(Path::new("Inbox/idea.md"), &out, m()).unwrap().pins, ["notrino://tag/sailing"]);
            }
        }
    }

    #[test]
    fn pinning_twice_and_unpinning_what_is_not_pinned_change_nothing() {
        let once = pin(fixtures::BLOCK_LISTS, "notrino://tag/a", true).unwrap().unwrap();
        assert_eq!(pin(&once, "notrino://tag/a", true), Ok(None));
        assert_eq!(pin(&once, "NOTRINO://TAG/A/", true), Ok(None), "the same page, written another way");
        assert_eq!(pin(&once, "notrino://tag/b", false), Ok(None));
        assert_eq!(pin(fixtures::BLOCK_LISTS, "notrino://tag/a", false), Ok(None));
        assert_eq!(pin(fixtures::NO_FRONT_MATTER, "notrino://tag/a", false), Ok(None));
        assert_eq!(pin(&format!("---\n{DATED}notrino_pins: notrino://tag/A\n---\nx\n"), "notrino://tag/a", true), Ok(None));
    }

    #[test]
    fn pins_keep_entries_nothing_else_understands() {
        let src = format!("---\n{DATED}notrino_pins:\n  - notrino://tag/a\n  - obsidian://something\n  - notrino://tag/A\nz: 1\n---\nx\n");
        assert_eq!(
            pin(&src, "notrino://tag/a", false).unwrap().unwrap(),
            format!("---\n{DATED}notrino_pins: [obsidian://something]\nz: 1\n---\nx\n")
        );
        let src = format!("---\n{DATED}notrino_pins: notrino://day/2026-11-05\n---\nx\n");
        assert_eq!(
            pin(&src, "notrino://tag/b", true).unwrap().unwrap(),
            format!("---\n{DATED}notrino_pins: [notrino://day/2026-11-05, notrino://tag/b]\n---\nx\n")
        );
        // Entries it doesn't touch keep their spelling, their order and their repeats.
        let src = format!("---\n{DATED}notrino_pins: [notrino://tag/Work, 'obsidian://x, y', notrino://tag/Work, \"notrino://tag/c\"]\n---\nx\n");
        assert_eq!(
            pin(&src, "notrino://tag/b", true).unwrap().unwrap(),
            format!("---\n{DATED}notrino_pins: [notrino://tag/Work, \"obsidian://x, y\", notrino://tag/Work, notrino://tag/c, notrino://tag/b]\n---\nx\n")
        );
        assert_eq!(
            pin(&src, "notrino://tag/c", false).unwrap().unwrap(),
            format!("---\n{DATED}notrino_pins: [notrino://tag/Work, \"obsidian://x, y\", notrino://tag/Work]\n---\nx\n")
        );
    }

    #[test]
    fn unpinning_the_last_pin_leaves_an_empty_list() {
        for v in ["[notrino://tag/a]", "notrino://tag/a", "\n  - notrino://tag/a"] {
            let src = format!("---\n{DATED}notrino_pins: {v}\nz: 1\n---\nx\n").replace(": \n", ":\n");
            let out = pin(&src, "notrino://tag/a", false).unwrap().unwrap();
            assert_eq!(out, format!("---\n{DATED}notrino_pins: []\nz: 1\n---\nx\n"), "{v:?}");
            assert!(parse_note(Path::new("Inbox/idea.md"), &out, m()).unwrap().pins.is_empty());
        }
    }

    #[test]
    fn a_file_without_front_matter_gains_its_id_its_date_and_the_pins() {
        let rel = Path::new("Inbox/idea.md");
        let before = parse_note(rel, fixtures::NO_FRONT_MATTER, m()).unwrap();
        let out = pin(fixtures::NO_FRONT_MATTER, "notrino://tag/a", true).unwrap().unwrap();
        assert_eq!(
            out,
            format!("---\nid: {}\ncreated: 2026-11-01T08:00:00-08:00\nnotrino_pins: [notrino://tag/a]\n---\n{}", before.id, fixtures::NO_FRONT_MATTER)
        );
        let after = parse_note(rel, &out, at()).unwrap();
        assert_eq!((after.id, after.created, after.body.as_str()), (before.id, before.created, fixtures::NO_FRONT_MATTER));
        // A byte order mark moves in front of the new fence.
        let out = pin("\u{feff}hello\n", "notrino://tag/a", true).unwrap().unwrap();
        assert!(out.starts_with("\u{feff}---\nid: ") && out.ends_with("]\n---\nhello\n") && out.matches('\u{feff}').count() == 1, "{out:?}");
        // Front matter without a date gains only the date and the pins; an empty `created:` is filled in place.
        for (src, want) in [
            ("---\ntags: [a]\nupdated: 2026-11-02\n---\nx\n", "---\ntags: [a]\nupdated: 2026-11-02\ncreated: 2026-11-01T08:00:00-08:00\nnotrino_pins: [notrino://tag/a]\n---\nx\n"),
            ("---\ncreated:\ntags: [a]\n---\nx\n", "---\ncreated: 2026-11-01T08:00:00-08:00\ntags: [a]\nnotrino_pins: [notrino://tag/a]\n---\nx\n"),
        ] {
            assert_eq!(pin(src, "notrino://tag/a", true).unwrap().unwrap(), want);
            assert_eq!(parse_note(rel, want, at()).unwrap().created, parse_note(rel, src, m()).unwrap().created);
        }
    }

    /// An empty `notrino_pins` (null, `~`, or a blank string) is rewritten where it is, and a byte order mark before
    /// the front matter stays first, once.
    #[test]
    fn an_empty_pin_list_is_replaced_in_place_and_a_bom_stays_first() {
        for v in ["", " null", " ~", " \"\"", " ''"] {
            let src = format!("---\n{DATED}notrino_pins:{v}\nz: 1\n---\nx\n");
            let out = pin(&src, "notrino://tag/a", true).unwrap().unwrap();
            assert_eq!(out, format!("---\n{DATED}notrino_pins: [notrino://tag/a]\nz: 1\n---\nx\n"), "{v:?}");
            assert_eq!(pin(&src, "notrino://tag/a", false), Ok(None), "{v:?}: nothing to unpin");
        }
        let src = format!("\u{feff}---\n{DATED}z: 1\n---\nx\n");
        let out = pin(&src, "notrino://tag/a", true).unwrap().unwrap();
        assert_eq!(out, format!("\u{feff}---\n{DATED}z: 1\nnotrino_pins: [notrino://tag/a]\n---\nx\n"));
        assert_eq!(parse_note(Path::new("Inbox/idea.md"), &out, m()).unwrap().pins, ["notrino://tag/a"]);
        let back = pin(&out, "notrino://tag/a", false).unwrap().unwrap();
        assert_eq!(back, format!("\u{feff}---\n{DATED}z: 1\nnotrino_pins: []\n---\nx\n"));
    }

    #[test]
    fn a_pin_that_would_corrupt_the_front_matter_is_refused() {
        assert_eq!(pin("---\ntags: [a\n---\nx", "notrino://tag/a", true), Err(FmError::Invalid));
        for bad in ["not a uri", "", "notrino://nope/x", "https://example.org/tag/a", "notrino://day/2026-02-30"] {
            for on in [true, false] {
                assert_eq!(pin(fixtures::BLOCK_LISTS, bad, on), Err(FmError::Refused), "{bad:?}");
            }
        }
        // A value it doesn't read in full: a rewrite would lose what it can't read.
        for v in ["{a: b}", "\n  - notrino://tag/a\n  - {x: y}", "\n  - notrino://tag/a\n  -", "[[notrino://tag/a]]", "!pin notrino://tag/a"] {
            let src = format!("---\n{DATED}notrino_pins: {v}\n---\nx\n").replace(": \n", ":\n");
            assert_eq!(pin(&src, "notrino://tag/b", true), Err(FmError::Refused), "{v:?}");
            assert_eq!(pin(&src, "notrino://tag/a", false), Err(FmError::Refused), "{v:?}");
        }
        // A rewrite that would leave a key behind (`try_set_flow_list`'s check).
        let src = format!("---\n{DATED}notrino_pins: \"notrino://tag/a,\nb: c\"\n---\nx\n");
        assert_eq!(pin(&src, "notrino://tag/z", true), Err(FmError::Refused));
    }

    /// `edit_tags_text` on the note `pin` writes: `Inbox/idea.md`, last saved at `m()`.
    fn retag(text: &str, edit: TagEdit) -> Result<Option<String>, FmError> {
        edit_tags_text(text, &edit, Path::new("Inbox/idea.md"), m())
    }
    fn rename(old: &str, new: &str) -> TagEdit {
        TagEdit::Rename { old: old.into(), new: new.into() }
    }

    #[test]
    fn rename_rewrites_tags_pins_and_page_links_and_nothing_else() {
        let body = "Try #HOBBY and #hobby/SOUP, not `#hobby` or [x](https://a.com/#hobby) or \\#hobby.\nSee [p](notrino://tag/hobby/soup).\n";
        let src = format!("---\n{DATED}tags: [hobby, hobby/soup, other]\nnotrino_pins: [notrino://tag/hobby]\n---\n{body}");
        let want_body = "Try #garden-club and #garden-club/SOUP, not `#hobby` or [x](https://a.com/#hobby) or \\#hobby.\n\
                         See [p](notrino://tag/garden-club/soup).\n";
        assert_eq!(
            retag(&src, rename("hobby", "garden-club")).unwrap().unwrap(),
            format!(
                "---\n{DATED}tags: [garden-club, garden-club/soup, other]\n\
                 notrino_pins: [notrino://tag/garden-club]\n---\n{want_body}"
            )
        );
        // Page addresses: in any case, under the tag, percent-encoded, in a definition or angle brackets; not in code
        // or another tag's page.
        let body = "[a]: NOTRINO://Tag/HOBBY\n<notrino://tag/hobby/caf%C3%A9?x> [b](notrino://tag/hobbyx) `notrino://tag/hobby`\n\n    notrino://tag/hobby\n";
        let src = format!("---\n{DATED}---\n{body}");
        assert_eq!(
            retag(&src, rename("hobby", "ART")).unwrap().unwrap(),
            format!("---\n{DATED}---\n[a]: notrino://tag/art\n<notrino://tag/art/caf%C3%A9?x> [b](notrino://tag/hobbyx) `notrino://tag/hobby`\n\n    notrino://tag/hobby\n")
        );
    }

    #[test]
    fn rename_onto_an_existing_tag_merges() {
        let src = format!("---\n{DATED}tags: [hobby, art]\nnotrino_pins: [notrino://tag/hobby, notrino://tag/art]\n---\n#hobby #art");
        assert_eq!(
            retag(&src, rename("hobby", "art")).unwrap().unwrap(),
            format!("---\n{DATED}tags: [art]\nnotrino_pins: [notrino://tag/art]\n---\n#art #art")
        );
    }

    #[test]
    fn rename_keeps_the_rest_of_a_non_ascii_tag() {
        let src = format!("---\n{DATED}---\n#Café/Été");
        assert_eq!(retag(&src, rename("café", "coffee")).unwrap().unwrap(), format!("---\n{DATED}---\n#coffee/Été"));
    }

    #[test]
    fn a_case_only_rename_rewrites_the_tags_and_a_rename_done_changes_nothing() {
        let src = format!("---\n{DATED}tags: [hobby]\nnotrino_pins: [notrino://tag/hobby]\n---\n#hobby [p](notrino://tag/hobby)\n");
        let out = retag(&src, rename("hobby", "HOBBY")).unwrap().unwrap();
        assert_eq!(out, format!("---\n{DATED}tags: [HOBBY]\nnotrino_pins: [notrino://tag/hobby]\n---\n#HOBBY [p](notrino://tag/hobby)\n"));
        assert_eq!(retag(&out, rename("hobby", "HOBBY")), Ok(None));
        assert_eq!(retag(&src, rename("other", "x")), Ok(None));
    }

    #[test]
    fn rename_and_remove_read_a_comma_string() {
        let src = format!("---\n{DATED}tags: hobby, soup\n---\nx\n");
        assert_eq!(retag(&src, rename("hobby", "art")).unwrap().unwrap(), format!("---\n{DATED}tags: [art, soup]\n---\nx\n"));
        assert_eq!(retag(&src, TagEdit::Remove("hobby".into())).unwrap().unwrap(), format!("---\n{DATED}tags: [soup]\n---\nx\n"));
    }

    #[test]
    fn remove_drops_the_hash_and_the_entry_only_for_that_key() {
        let src = format!("---\n{DATED}tags: [sailing, x]\nnotrino_pins: [notrino://tag/sailing]\n---\nTry #sailing and #sailing/sub; `#sailing`");
        assert_eq!(
            retag(&src, TagEdit::Remove("sailing".into())).unwrap().unwrap(),
            format!("---\n{DATED}tags: [x]\nnotrino_pins: [notrino://tag/sailing]\n---\nTry sailing and #sailing/sub; `#sailing`")
        );
        assert_eq!(retag(&src, TagEdit::Remove("nope".into())), Ok(None));
    }

    #[test]
    fn add_goes_into_front_matter_once() {
        let src = format!("---\n{DATED}---\nbody #x\n");
        assert_eq!(retag(&src, TagEdit::Add("Work".into())).unwrap().unwrap(), format!("---\n{DATED}tags: [Work]\n---\nbody #x\n"));
        assert_eq!(retag(&format!("---\n{DATED}---\n#Work"), TagEdit::Add("work".into())), Ok(None));
        assert_eq!(retag(&format!("---\n{DATED}tags: [WORK]\n---\nx"), TagEdit::Add("work".into())), Ok(None));
        // A file without front matter gains its id and date with the tag, as a pin does.
        let rel = Path::new("Inbox/idea.md");
        let before = parse_note(rel, fixtures::NO_FRONT_MATTER, m()).unwrap();
        assert_eq!(
            retag(fixtures::NO_FRONT_MATTER, TagEdit::Add("a".into())).unwrap().unwrap(),
            format!("---\nid: {}\ncreated: 2026-11-01T08:00:00-08:00\ntags: [a]\n---\n{}", before.id, fixtures::NO_FRONT_MATTER)
        );
    }

    #[test]
    fn a_tag_edit_it_cannot_make_whole_is_refused() {
        assert_eq!(retag("---\ntags: [a\n---\nx", TagEdit::Add("b".into())), Err(FmError::Invalid));
        for bad in ["a b", "2026", "#a", ""] {
            assert_eq!(retag(fixtures::BLOCK_LISTS, TagEdit::Add(bad.into())), Err(FmError::Refused), "{bad:?}");
            assert_eq!(retag(fixtures::BLOCK_LISTS, rename("work", bad)), Err(FmError::Refused), "{bad:?}");
        }
        let src = format!("---\n{DATED}tags: {{a: b}}\n---\n#a\n");
        for edit in [TagEdit::Add("b".into()), TagEdit::Remove("a".into()), rename("a", "b")] {
            assert_eq!(retag(&src, edit.clone()), Err(FmError::Refused), "{edit:?}");
        }
        let src = format!("---\n{DATED}notrino_pins: {{a: b}}\n---\n#a\n");
        assert_eq!(retag(&src, rename("a", "b")), Err(FmError::Refused));
    }

    #[test]
    fn a_new_pinned_note_carries_its_pins_and_no_app_context() {
        let (id, c) = (Ulid::new(), dt("2026-11-19T09:00:00-08:00"));
        let pins = ["notrino://tag/sailing".to_string(), "notrino://day/2026-11-05".into()];
        let s = render_new_pinned(id, &c, "page text #x", &["Work".into()], &pins);
        assert_eq!(
            s,
            format!("---\nid: {id}\ncreated: 2026-11-19T09:00:00-08:00\ntags: [x, Work]\nnotrino_pins: [notrino://tag/sailing, notrino://day/2026-11-05]\n---\npage text #x")
        );
        let n = parse_note(Path::new("a.md"), &s, c).unwrap();
        assert_eq!((n.id, n.pins.as_slice(), n.app_context), (id, pins.as_slice(), None));
        // No pins: no key, as `render_new_tagged` writes it.
        assert_eq!(render_new_pinned(id, &c, "b", &[], &[]), render_new_tagged(id, &c, "b", &[], None, &[]));
    }

    #[test]
    fn an_append_marker_is_a_whole_line_outside_code() {
        let d = |s: &str| NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap();
        assert_eq!(append_marker("*+ 2026-11-07 10:15*"), Some(d("2026-11-07")));
        assert_eq!(append_marker("  *+ 2026-11-07 10:15*\r\n"), Some(d("2026-11-07")));
        assert_eq!(append_stamp("  *+ 2026-11-07 10:15*\r\n"), Some("2026-11-07 10:15"));
        assert_eq!(append_stamp("*+ 2026-13-07 10:15*"), None);
        for line in ["x *+ 2026-11-07 10:15*", "*+ 2026-11-07*", "*+ 2026-13-07 10:15*", "*+ 2026-11-07 25:00*", "*+ 2026-1-07 10:155*", "*+ 2026-11-07 10:15* x", ""] {
            assert_eq!(append_marker(line), None, "{line:?}");
        }
        // What `append_text_with` writes is a marker.
        let out = append_text("---\nid: 01J00000000000000000000000\n---\nx", &at(), "y", Path::new("a.md"), m()).unwrap();
        assert_eq!(append_days(&parse_note(Path::new("a.md"), &out, at()).unwrap().body), [d("2026-11-08")]);
        // Each day once, in order; a marker in a code block (fenced or indented) is code.
        let body = "a\n\n*+ 2026-11-07 10:15*\nb\n\n```\n*+ 2026-11-09 10:00*\n```\n\n    *+ 2026-11-10 10:00*\n\n*+ 2026-11-05 23:50*\nc\n\n*+ 2026-11-07 11:00*\n";
        assert_eq!(append_days(body), [d("2026-11-07"), d("2026-11-05")]);
        let marks = append_markers(body);
        assert_eq!(marks.iter().map(|(r, _)| &body[r.clone()]).collect::<Vec<_>>(), ["*+ 2026-11-07 10:15*", "*+ 2026-11-05 23:50*", "*+ 2026-11-07 11:00*"]);
    }

    #[test]
    fn lenient_first_line_skips_fences() {
        let m = dt("2026-11-08T09:42:13-08:00");
        let p = Path::new("bad.md");
        assert_eq!(parse_note_lenient(p, "---\n: [\n---\nbroken zebra", m).first_line, "broken zebra");
        assert_eq!(parse_note_lenient(p, "---\n: [\n---\n\n", m).first_line, ": [");
        assert_eq!(parse_note_lenient(p, "---\n: [ unclosed", m).first_line, ": [ unclosed");
    }

    /// What a note stores as its body gives back the Markdown first line its parse gave, front matter parsed or not.
    #[test]
    fn a_stored_body_gives_the_markdown_first_line_its_parse_gave() {
        let m = dt("2026-11-08T09:42:13-08:00");
        let p = Path::new("n.md");
        for text in [
            "---\nid: [unclosed\n---\nReal **title**\n",
            "---\n: [\n---\n\n",
            "---\n: [ unclosed",
            "---\ncreated: 2026-11-08T09:00:00-08:00\n---\n# Head *it*\nmore",
            "no front matter, `code`",
            "---\n\n**after a rule**",
        ] {
            let n = parse_note_lenient(p, text, m);
            assert_eq!(stored_first_line_markdown(&n.body), n.first_line_md, "{text:?}");
        }
        assert_eq!(stored_first_line_markdown("---\nid: [unclosed\n---\nReal **title**\n"), "Real **title**");
    }

    /// Each marker is looked up among the code blocks, not checked against every one of them.
    #[test]
    fn a_dense_megabyte_body_finds_its_markers_under_500ms() {
        let body = crate::fixtures::dense_megabyte();
        let chunks = body.len() / crate::fixtures::DENSE_CHUNK.len();
        let marks = append_markers(&body);
        assert_eq!(marks.len(), chunks);
        assert!(marks.iter().all(|(r, _)| &body[r.clone()] == "*+ 2026-11-07 10:15*"));
        // Best of 3: other tests compete for the CPU.
        let el = (0..3)
            .map(|_| {
                let t = std::time::Instant::now();
                assert_eq!(append_markers(&body).len(), chunks);
                t.elapsed()
            })
            .min()
            .unwrap();
        eprintln!("dense 1MB append_markers (best of 3): {el:?}");
        let limit = crate::fixtures::time_limit(500);
        assert!(el < limit, "{el:?} (limit {limit:?})");
    }
}

#[cfg(test)]
mod attach_tests {
    use super::*;

    #[test]
    fn image_only_lines() {
        assert!(is_image_only_line("![a](b.png)"));
        assert!(is_image_only_line("  ![a](b.png)  ![c](d.png) "));
        assert!(!is_image_only_line("text ![a](b.png)"));
        assert!(!is_image_only_line("![a](b.png) text"));
        assert!(!is_image_only_line(""));
        assert!(!is_image_only_line("plain"));
    }

    #[test]
    fn a_wikilink_embed_alone_on_a_line_is_an_image_only_line() {
        assert!(is_image_only_line("![[shot.png]]"));
        assert!(!is_image_only_line("see ![[shot.png]]"));
        assert!(!is_image_only_line("[[note]]"));
    }

    #[test]
    fn the_first_line_shows_a_wikilink_as_its_text() {
        let fl = |b: &str| parse_note(Path::new("n.md"), b, DateTime::parse_from_rfc3339("2026-11-08T09:42:13-08:00").unwrap()).unwrap().first_line;
        assert_eq!(fl("[[GC windows|gc]] notes\n"), "gc notes");
        assert_eq!(fl("[[GC windows]]\n"), "GC windows");
        assert_eq!(fl("[[a#h]]\n"), "a#h");
        assert_eq!(fl("![[shot.png]]\nreal line\n"), "real line");
    }

    #[test]
    fn link_destination_with_special_chars_round_trips() {
        let f = Path::new("My (note).assets/screen-1.png");
        let l = screenshot_link(f, &chrono::DateTime::parse_from_rfc3339("2026-11-09T09:42:13-08:00").unwrap());
        assert_eq!(l, "![screenshot 09:42](<My (note).assets/screen-1.png>)");
        let r = reconcile_attachments(Path::new("My (note).md"), &l, &[], |_| None);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].file, f);
        assert_eq!(screenshot_link(Path::new("a.assets/screen-1.png"), &chrono::DateTime::parse_from_rfc3339("2026-11-09T09:42:13-08:00").unwrap()), "![screenshot 09:42](a.assets/screen-1.png)");
    }

    #[test]
    fn a_wikilink_embed_in_the_assets_folder_is_an_attachment_without_its_subpath() {
        let body = "![[n.assets/screen-1.png]]\n![[n.assets/screen-2.png#page=2]] ![[n.assets/screen-3.png|300]]\n![[n.assets/screen-4.png#x|y]] ![[n.assets/screen-1.png#again]]";
        let r = reconcile_attachments(Path::new("a/n.md"), body, &[], |_| None);
        let files: Vec<_> = r.iter().map(|a| a.file.to_string_lossy().into_owned()).collect();
        assert_eq!(files, ["n.assets/screen-1.png", "n.assets/screen-2.png", "n.assets/screen-3.png", "n.assets/screen-4.png"]);
        assert_eq!(r[1].ocr, Some("n.assets/screen-2.ocr.txt".into()));
    }

    #[test]
    fn other_embeds_and_wikilinks_are_not_attachments() {
        let body = "![[screen-1.png]] ![[other.assets/screen-1.png]] [[n.assets/screen-1.png]] ![[n.assets/sub/x.png]]\n\
                    ![[../n.assets/x.png]] ![[#page=2]] `![[n.assets/screen-1.png]]`\n";
        assert_eq!(reconcile_attachments(Path::new("a/n.md"), body, &[], |_| None), []);
    }

    #[test]
    fn reconcile_order_and_code_skip() {
        let body = "![a](n.assets/screen-2.png)\n\n`![b](n.assets/screen-5.png)`\n\n![c](n.assets/screen-1.png)\n![d](n.assets/screen-2.png)";
        let r = reconcile_attachments(Path::new("a/n.md"), body, &[], |_| None);
        let files: Vec<_> = r.iter().map(|a| a.file.to_string_lossy().into_owned()).collect();
        assert_eq!(files, ["n.assets/screen-2.png", "n.assets/screen-1.png"]);
        assert_eq!(r[0].ocr, Some("n.assets/screen-2.ocr.txt".into()));
    }
}
