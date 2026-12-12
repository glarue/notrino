//! Round-trip-safe YAML front matter. The YAML text is kept verbatim; edits
//! replace only the targeted top-level key span.

use serde_yaml::{Mapping, Value};

const BOM: char = '\u{feff}';

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum FmError {
    #[error("invalid front matter YAML")]
    Invalid,
    #[error("front matter edit refused: it would corrupt the file")]
    Refused,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Document {
    pub fm: Option<FrontMatter>,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontMatter {
    raw: String,
    /// Opening fence line including its terminator (`---\n` / `---\r\n`), and the file's
    /// byte order mark, if it has one, so `render` writes it back first.
    open: String,
    /// Closing fence line including its terminator, if any (`---` at EOF has none).
    close: String,
}

fn strip_eol(line: &str) -> &str {
    line.strip_suffix('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .unwrap_or(line)
}

pub fn parse(text: &str) -> Result<Document, FmError> {
    let none = || Document { fm: None, body: text.to_string() };
    let mut lines = text.split_inclusive('\n');
    let open = match lines.next() {
        Some(l) if strip_eol(l.strip_prefix(BOM).unwrap_or(l)) == "---" => l,
        _ => return Ok(none()),
    };
    let mut pos = open.len();
    let raw_start = pos;
    for line in lines {
        if strip_eol(line) == "---" {
            let raw = &text[raw_start..pos];
            let fm = FrontMatter { raw: raw.to_string(), open: open.to_string(), close: line.to_string() };
            fm.validate()?;
            return Ok(Document { fm: Some(fm), body: text[pos + line.len()..].to_string() });
        }
        pos += line.len();
    }
    Ok(none())
}

pub fn render(doc: &Document) -> String {
    match &doc.fm {
        Some(fm) => format!("{}{}{}{}", fm.open, fm.raw, fm.close, doc.body),
        None => doc.body.clone(),
    }
}

/// Plain if it round-trips as the same string and has no flow/comment hazards.
pub(crate) fn yaml_scalar(v: &str) -> String {
    if v.contains(|c| matches!(c, ',' | '[' | ']' | '{' | '}')) {
        // Safe in both block and flow context: force double quotes.
        let esc = v
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\n', "\\n")
            .replace('\r', "\\r");
        return format!("\"{esc}\"");
    }
    let plain_ok = !v.is_empty()
        && !v.contains(|c| matches!(c, '\n' | '\r'))
        && matches!(serde_yaml::from_str::<Value>(v), Ok(Value::String(ref s)) if s == v);
    if plain_ok {
        v.to_string()
    } else {
        let s = serde_yaml::to_string(v).unwrap_or_else(|_| format!("{v:?}"));
        s.trim_end().to_string()
    }
}

impl FrontMatter {
    /// Empty front matter with `\n` line endings, for new notes.
    pub fn new_empty() -> Self {
        Self::from_raw("")
    }

    /// Build from YAML text (no fences); `\n` fences.
    pub fn from_raw(yaml: &str) -> Self {
        let mut raw = yaml.to_string();
        if !raw.is_empty() && !raw.ends_with('\n') {
            raw.push('\n');
        }
        FrontMatter { raw, open: "---\n".into(), close: "---\n".into() }
    }

    fn validate(&self) -> Result<(), FmError> {
        match serde_yaml::from_str::<Value>(&self.raw) {
            Ok(Value::Null) | Ok(Value::Mapping(_)) => Ok(()),
            _ => Err(FmError::Invalid),
        }
    }

    fn value(&self, key: &str) -> Option<Value> {
        match serde_yaml::from_str::<Value>(&self.raw).ok()? {
            Value::Mapping(m) => m.get(key).cloned(),
            _ => None,
        }
    }

    pub fn get_str(&self, key: &str) -> Option<String> {
        scalar_string(&self.value(key)?)
    }

    pub fn get_list(&self, key: &str) -> Vec<String> {
        match self.value(key) {
            Some(Value::Sequence(s)) => s.iter().filter_map(scalar_string).collect(),
            _ => Vec::new(),
        }
    }

    /// The `tags` value as a list: a sequence gives its scalars (as `get_list`); a string is
    /// split on commas, each part trimmed, empty parts dropped; anything else is empty.
    pub fn get_tags(&self) -> Vec<String> {
        match self.value("tags") {
            Some(Value::String(s)) => s.split(',').map(str::trim).filter(|p| !p.is_empty()).map(String::from).collect(),
            _ => self.get_list("tags"),
        }
    }

    pub fn to_yaml(&self) -> String {
        self.raw.clone()
    }

    fn eol(&self) -> &'static str {
        if self.open.ends_with("\r\n") { "\r\n" } else { "\n" }
    }

    /// Puts a byte order mark in front of the opening fence: a BOM file gaining front matter.
    pub(crate) fn add_bom(&mut self) {
        if !self.open.starts_with(BOM) {
            self.open.insert(0, BOM);
        }
    }

    /// Byte range of the top-level span for `key`. The span runs until a line that starts the
    /// next top-level key (`ends_span`); it ends after its last line that is neither blank nor a
    /// comment, so comments between items go with it and comments after it stay.
    fn span(&self, key: &str) -> Option<(usize, usize)> {
        let prefix = format!("{key}:");
        let mut pos = 0;
        let mut start = None;
        let mut end = 0;
        for line in self.raw.split_inclusive('\n') {
            let bare = strip_eol(line);
            match start {
                None => {
                    if bare.starts_with(&prefix) {
                        start = Some(pos);
                        end = pos + line.len();
                    }
                }
                Some(_) => {
                    if ends_span(bare) {
                        break;
                    }
                    let t = bare.trim();
                    if !t.is_empty() && !t.starts_with('#') {
                        end = pos + line.len();
                    }
                }
            }
            pos += line.len();
        }
        start.map(|s| (s, end))
    }

    /// The top-level keys, in file order: those that are strings, numbers or booleans, each as text.
    pub fn keys(&self) -> Vec<String> {
        match serde_yaml::from_str::<Value>(&self.raw) {
            Ok(Value::Mapping(m)) => m.keys().filter_map(scalar_string).collect(),
            _ => Vec::new(),
        }
    }

    /// `key`'s lines, verbatim: the span an edit of `key` replaces.
    pub fn key_text(&self, key: &str) -> Option<String> {
        self.span(key).map(|(s, e)| self.raw[s..e].to_string())
    }

    /// The opening and closing fence lines, as written: the opening one with the file's byte order mark, if any.
    pub(crate) fn fences(&self) -> (&str, &str) {
        (&self.open, &self.close)
    }

    fn replace_span(&mut self, key: &str, text: &str) {
        match self.span(key) {
            Some((s, e)) => self.raw.replace_range(s..e, text),
            None => {
                if !self.raw.is_empty() && !self.raw.ends_with('\n') {
                    self.raw.push_str(self.eol());
                }
                self.raw.push_str(text);
            }
        }
    }

    /// Replaces `key`'s span with `text`, then checks the result: it must parse as a mapping,
    /// `key` must read back as `text` alone reads, and every other key must be unchanged, with
    /// none added. Otherwise `raw` is restored and the edit is `Refused`.
    fn try_replace_span(&mut self, key: &str, text: &str) -> Result<(), FmError> {
        let before = match serde_yaml::from_str::<Value>(&self.raw) {
            Ok(Value::Mapping(m)) => m,
            Ok(Value::Null) => Mapping::new(),
            _ => return Err(FmError::Refused),
        };
        let want = match serde_yaml::from_str::<Value>(text) {
            Ok(Value::Mapping(m)) => m.get(key).cloned().ok_or(FmError::Refused)?,
            _ => return Err(FmError::Refused),
        };
        let old = self.raw.clone();
        self.replace_span(key, text);
        let is_key = |k: &Value| k.as_str() == Some(key);
        let ok = match serde_yaml::from_str::<Value>(&self.raw) {
            Ok(Value::Mapping(after)) => {
                after.get(key) == Some(&want)
                    && before.iter().all(|(k, v)| is_key(k) || after.get(k) == Some(v))
                    && after.keys().all(|k| is_key(k) || before.contains_key(k))
            }
            _ => false,
        };
        if ok {
            Ok(())
        } else {
            self.raw = old;
            Err(FmError::Refused)
        }
    }

    fn scalar_text(&self, key: &str, value: &str) -> String {
        format!("{key}: {}{}", yaml_scalar(value), self.eol())
    }

    fn flow_list_text(&self, key: &str, items: &[String]) -> String {
        let inner: Vec<String> = items.iter().map(|i| yaml_scalar(i)).collect();
        format!("{key}: [{}]{}", inner.join(", "), self.eol())
    }

    fn block_text(&self, key: &str, yaml_value_block: &str) -> String {
        let eol = self.eol();
        let lines: Vec<&str> = yaml_value_block.lines().collect();
        let is_seq = lines.first().is_some_and(|l| l.trim_start().starts_with("- "));
        if lines.len() <= 1 && !is_seq {
            format!("{key}: {}{eol}", lines.first().copied().unwrap_or("").trim_start())
        } else {
            let mut s = format!("{key}:{eol}");
            let skip = usize::from(lines[0].trim().is_empty());
            for l in &lines[skip..] {
                s.push_str(l);
                s.push_str(eol);
            }
            s
        }
    }

    /// Unchecked: for front matter built from empty. Edits to a file's front matter use
    /// `try_set_scalar`.
    pub fn set_scalar(&mut self, key: &str, value: &str) {
        let t = self.scalar_text(key, value);
        self.replace_span(key, &t);
    }

    /// Unchecked: for front matter built from empty. Edits to a file's front matter use
    /// `try_set_flow_list`.
    pub fn set_flow_list(&mut self, key: &str, items: &[String]) {
        let t = self.flow_list_text(key, items);
        self.replace_span(key, &t);
    }

    /// `yaml_value_block` is the text after `key:`. A multi-line block is
    /// written verbatim (caller supplies indentation, e.g. `"  - a\n  - b"`);
    /// a single non-sequence line becomes `key: <line>`. Line endings are normalized to the file's.
    ///
    /// Unchecked: for front matter built from empty. Edits to a file's front matter use
    /// `try_set_block`.
    pub fn set_block(&mut self, key: &str, yaml_value_block: &str) {
        let t = self.block_text(key, yaml_value_block);
        self.replace_span(key, &t);
    }

    /// Writes what `set_scalar` writes, then checks it (`try_replace_span`).
    pub fn try_set_scalar(&mut self, key: &str, value: &str) -> Result<(), FmError> {
        let t = self.scalar_text(key, value);
        self.try_replace_span(key, &t)
    }

    /// Writes what `set_flow_list` writes, then checks it (`try_replace_span`).
    pub fn try_set_flow_list(&mut self, key: &str, items: &[String]) -> Result<(), FmError> {
        let t = self.flow_list_text(key, items);
        self.try_replace_span(key, &t)
    }

    /// Writes what `set_block` writes, then checks it (`try_replace_span`).
    pub fn try_set_block(&mut self, key: &str, yaml_value_block: &str) -> Result<(), FmError> {
        let t = self.block_text(key, yaml_value_block);
        self.try_replace_span(key, &t)
    }
}

/// After a key's first line, a line starts the next top-level key only if it starts at column
/// 0 and isn't blank, a comment or a sequence item, and looks like a key: `? …`, or a `:`
/// followed by a space, a tab or the end of the line.
fn ends_span(bare: &str) -> bool {
    let Some(c) = bare.chars().next() else { return false };
    if c.is_whitespace() || c == '#' || bare == "-" || bare.starts_with("- ") {
        return false;
    }
    c == '?' || bare.match_indices(':').any(|(i, _)| matches!(bare[i + 1..].chars().next(), None | Some(' ' | '\t')))
}

fn scalar_string(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures;

    fn fm(text: &str) -> Document {
        parse(text).unwrap()
    }

    #[test]
    fn roundtrip_untouched() {
        let t = "---\r\n# c\r\nid: 1\r\naliases:\r\n  - x\r\ncustom: {x: 1}\r\ntags:\r\n- a\r\n- b\r\n---\r\nbody\r\nmore\r\n";
        assert_eq!(render(&fm(t)), t);
        let t2 = "---\n# c\naliases: [q]\ncustom: {x: 1}\n---\nbody\r\nx";
        assert_eq!(render(&fm(t2)), t2);
        let t3 = "---\na: 1\n---";
        assert_eq!(render(&fm(t3)), t3);
    }

    #[test]
    fn set_tags_replaces_only_that_line() {
        let mut d = fm("---\n# comment\ntags: [a]\ncustom: 1\n---\nbody\n");
        d.fm.as_mut().unwrap().set_flow_list("tags", &["a".into(), "b".into()]);
        assert_eq!(render(&d), "---\n# comment\ntags: [a, b]\ncustom: 1\n---\nbody\n");
    }

    #[test]
    fn set_new_key_appends() {
        let mut d = fm("---\nid: 1\ncustom: 2\n---\nbody\n");
        d.fm.as_mut().unwrap().set_scalar("updated", "2026-11-08T10:00:00Z");
        assert_eq!(render(&d), "---\nid: 1\ncustom: 2\nupdated: 2026-11-08T10:00:00Z\n---\nbody\n");
    }

    #[test]
    fn set_block_replaces_multiline() {
        let mut d = fm("---\nid: 1\nattachments:\n  - a.png\n  - b.png\n\nnext: 2\n---\n");
        d.fm.as_mut().unwrap().set_block("attachments", "  - c.png");
        assert_eq!(render(&d), "---\nid: 1\nattachments:\n  - c.png\n\nnext: 2\n---\n");
    }

    #[test]
    fn set_block_multiline_value() {
        let mut d = fm("---\nid: 1\nattachments:\n  - a.png\n  - b.png\n\nnext: 2\n---\n");
        d.fm.as_mut().unwrap().set_block("attachments", "\n  - c.png\n  - d.png");
        assert_eq!(render(&d), "---\nid: 1\nattachments:\n  - c.png\n  - d.png\n\nnext: 2\n---\n");
        assert_eq!(d.fm.unwrap().get_str("next").as_deref(), Some("2"));
    }

    #[test]
    fn set_preserves_crlf_and_quotes() {
        let mut d = fm("---\r\ntags: [a]\r\n---\r\nx");
        let f = d.fm.as_mut().unwrap();
        f.set_scalar("title", "a: b");
        f.set_flow_list("tags", &["x,y".into()]);
        assert_eq!(render(&d), "---\r\ntags: [\"x,y\"]\r\ntitle: 'a: b'\r\n---\r\nx");
        assert_eq!(d.fm.unwrap().get_list("tags"), vec!["x,y"]);
    }

    #[test]
    fn tags_read_from_a_string_a_list_or_nothing() {
        let t = |y: &str| FrontMatter::from_raw(y).get_tags();
        assert_eq!(t("tags: work"), ["work"]);
        assert_eq!(t("tags: work, reading ,, "), ["work", "reading"]);
        assert_eq!(t("tags: [a, b]"), ["a", "b"]);
        assert_eq!(t("tags:\n  - a\n  - b"), ["a", "b"]);
        assert!(t("tags:").is_empty() && t("other: 1").is_empty());
    }

    #[test]
    fn get_list_both_forms() {
        let d = fm("---\na: [x, y]\nb:\n  - p\n  - q\nc:\n- r\n---\n");
        let f = d.fm.unwrap();
        assert_eq!(f.get_list("a"), vec!["x", "y"]);
        assert_eq!(f.get_list("b"), vec!["p", "q"]);
        assert_eq!(f.get_list("c"), vec!["r"]);
        assert!(f.get_list("zz").is_empty());
    }

    #[test]
    fn no_front_matter() {
        let d = fm("hello\n");
        assert!(d.fm.is_none());
        assert_eq!(d.body, "hello\n");
        assert!(fm("---\nno close\n").fm.is_none());
    }

    #[test]
    fn invalid_yaml_is_error() {
        assert_eq!(parse("---\ntags: [a\n---\nx").unwrap_err(), FmError::Invalid);
    }

    #[test]
    fn a_comment_inside_a_list_stays_inside_its_span() {
        for eol in ["\n", "\r\n"] {
            let mut d = parse(&fixtures::COMMENTED_LIST.replace('\n', eol)).unwrap();
            d.fm.as_mut().unwrap().try_set_flow_list("tags", &["work".into(), "reading".into(), "x".into()]).unwrap();
            let out = render(&d);
            let f = parse(&out).unwrap().fm.unwrap();
            assert_eq!(
                (f.get_list("tags"), f.get_str("status")),
                (vec!["work".to_string(), "reading".into(), "x".into()], Some("draft".into()))
            );
            assert!(!out.contains("  - reading"), "{out:?}");
        }
    }

    #[test]
    fn comments_and_blank_lines_after_a_list_stay() {
        let mut d = parse("---\ntags:\n  - a\n\n# about status\nstatus: x\n---\n").unwrap();
        d.fm.as_mut().unwrap().try_set_flow_list("tags", &["b".into()]).unwrap();
        assert_eq!(render(&d), "---\ntags: [b]\n\n# about status\nstatus: x\n---\n");
    }

    #[test]
    fn a_flow_list_continued_at_column_0_is_one_span() {
        let mut d = parse("---\ntags: [a,\nb]\nn: 1\n---\n").unwrap();
        d.fm.as_mut().unwrap().try_set_flow_list("tags", &["c".into()]).unwrap();
        assert_eq!(render(&d), "---\ntags: [c]\nn: 1\n---\n");
    }

    #[test]
    fn an_edit_that_would_add_a_key_is_refused_and_changes_nothing() {
        let src = "---\ntags: \"a,\nb: c\"\nn: 1\n---\nx\n"; // valid: tags is the string "a, b: c"
        let mut d = parse(src).unwrap();
        assert_eq!(d.fm.as_mut().unwrap().try_set_flow_list("tags", &["z".into()]), Err(FmError::Refused));
        assert_eq!(render(&d), src);
    }

    #[test]
    fn keys_and_key_text_read_each_top_level_key() {
        let d = fm("---\n# c\nid: 1\ntags:\n  - a\n  # inside\n  - b\n\n# after\ncustom: {x: 1}\n---\nbody\n");
        let f = d.fm.unwrap();
        assert_eq!(f.keys(), ["id", "tags", "custom"]);
        assert_eq!(f.key_text("tags").as_deref(), Some("tags:\n  - a\n  # inside\n  - b\n"));
        assert_eq!(f.key_text("custom").as_deref(), Some("custom: {x: 1}\n"));
        assert_eq!(f.key_text("nope"), None);
        assert!(FrontMatter::new_empty().keys().is_empty());
    }

    #[test]
    fn new_empty_works() {
        let mut f = FrontMatter::new_empty();
        f.set_scalar("id", "01ABC");
        let d = Document { fm: Some(f), body: "hi".into() };
        assert_eq!(render(&d), "---\nid: 01ABC\n---\nhi");
    }
}
