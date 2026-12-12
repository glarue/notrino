//! Projects: names detected in the window titles notes were captured from.
//!
//! A title is split generically on ` — `, ` – `, ` - ` and ` | `; each part is normalized and noise is
//! dropped. `proj_key` is the indexed form (`notes.proj_key`), searchable by `instr`.
//!
//! A confirmed project is one small rule file, `notrino/projects/<slug>.md`, in the notes folder; the
//! names dismissed are in `notrino/projects/dismissed.md`. The whole `notrino/` folder holds no notes
//! (`is_aux`).

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use crate::frontmatter::{self, Document, FrontMatter};
use crate::links::{from_slash_path, name_key};
use crate::note::slugify;
use crate::tags::rename_tag;

/// Bump when `normalize`, `segments` or `proj_key` change what they return: the index re-derives
/// every note's `proj_key` from its `window` column at the next open (`meta['proj_parser']`).
pub const PARSER_VERSION: u32 = 1;
/// Nōtrino's own bundle id: its window titles never make a project.
pub const OWN_BUNDLE: &str = "dev.notrino.app";
/// Wraps every segment in a `proj_key`; no segment holds it.
pub const SEP: char = '\u{1f}';
/// The longest segment, in chars; a longer one is noise.
pub const SEGMENT_MAX: usize = 60;
/// Nōtrino's folder in the notes folder: never notes (`is_aux`).
pub const DIR: &str = "notrino";
/// Where the rule files are, from the root, in `/` form.
pub const PROJECTS_DIR: &str = "notrino/projects";
/// The dismissed list's file stem; its sync conflict copies start with it too (`is_dismissed_stem`).
pub const DISMISSED_STEM: &str = "dismissed";
/// A name is suggested once at least this many notes' titles hold it…
pub const MIN_NOTES: u32 = 5;
/// …on at least this many days.
pub const MIN_DAYS: u32 = 2;
/// The share of a name's notes one tag must cover to be offered as the project's tag ("most of the
/// matched notes").
pub const TAG_SHARE: f64 = 0.6;
/// A name beside a name with more notes in at least this share of its notes is a file in that project,
/// never a project of its own.
pub const CO_SHARE: f64 = 0.8;

/// A confirmed project: its page lists the notes whose window title holds `matches` (a normalized name)
/// in one of the apps `bundles`, the notes tagged `tag` (or under it), and the notes linking to its page
/// (`notrino://project/<slug>`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectRule {
    pub slug: String,
    pub name: String,
    pub matches: String,
    pub bundles: Vec<String>,
    pub tag: Option<String>,
}

/// A name detected in window titles (`Index::project_candidates`): the apps its notes came from (bundle
/// ids, sorted), how many notes and days hold it, and the tag most of its notes carry, if one does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub name: String,
    pub bundles: Vec<String>,
    pub notes: u32,
    pub days: u32,
    pub tag: Option<String>,
}

const SEPARATORS: [&str; 4] = [" — ", " – ", " - ", " | "];
const BROWSERS: [&str; 6] = [
    "com.apple.Safari",
    "com.google.Chrome",
    "org.mozilla.firefox",
    "company.thebrowser.Browser",
    "com.microsoft.edgemac",
    "com.brave.Browser",
];
const NOISE: [&str; 15] = [
    "edited", "untitled", "new tab", "welcome", "settings", "preferences", "default", "zsh", "-zsh", "bash", "fish", "ssh", "vim",
    "nvim", "tmux",
];

/// One title part as a name, or `None` when it is noise.
pub fn normalize(segment: &str) -> Option<String> {
    let mut s = segment.trim();
    if s.contains('/') || s.starts_with('~') {
        s = s.split('/').rfind(|c| !c.trim().is_empty())?.trim();
    }
    let key = name_key(s);
    let n = key.chars().count();
    if !(2..=SEGMENT_MAX).contains(&n) || key.chars().any(char::is_control) {
        return None;
    }
    if key.chars().all(|c| c.is_numeric() || c.is_whitespace() || c.is_ascii_punctuation()) || is_terminal_size(&key) {
        return None;
    }
    let profile_n = key.strip_prefix("profile ").is_some_and(|r| !r.is_empty() && r.chars().all(|c| c.is_ascii_digit()));
    if profile_n || NOISE.contains(&key.as_str()) {
        return None;
    }
    Some(key)
}

fn is_terminal_size(s: &str) -> bool {
    let digits = |p: &str| {
        let p = p.trim();
        !p.is_empty() && p.chars().all(|c| c.is_ascii_digit())
    };
    s.split_once(['x', '×']).is_some_and(|(a, b)| digits(a) && digits(b))
}

/// The normalized parts of `title`, in title order, each once, without the app's own name.
pub fn segments(title: &str, app: &str) -> Vec<String> {
    let app = name_key(app.trim());
    let mut out: Vec<String> = Vec::new();
    let mut rest = title;
    loop {
        let cut = SEPARATORS.iter().filter_map(|sep| rest.find(sep).map(|i| (i, sep.len()))).min();
        let (part, next) = match cut {
            Some((i, len)) => (&rest[..i], Some(&rest[i + len..])),
            None => (rest, None),
        };
        if let Some(seg) = normalize(part).filter(|s| *s != app) {
            if !out.contains(&seg) {
                out.push(seg);
            }
        }
        match next {
            Some(r) => rest = r,
            None => return out,
        }
    }
}

/// `""`, or each segment of the window title preceded by `SEP`, with one trailing `SEP`. A browser's
/// titles and Nōtrino's own name no project.
pub fn proj_key(window: Option<&str>, app: Option<&str>, bundle: Option<&str>) -> String {
    let Some(window) = window else { return String::new() };
    if bundle.is_some_and(|b| b == OWN_BUNDLE || BROWSERS.contains(&b)) {
        return String::new();
    }
    let segs = segments(window, app.unwrap_or(""));
    if segs.is_empty() {
        return String::new();
    }
    let mut key = String::new();
    for s in segs {
        key.push(SEP);
        key.push_str(&s);
    }
    key.push(SEP);
    key
}

/// Whether `rel`, a path from the root, is in Nōtrino's own folder: its first component is `DIR`, in
/// any ASCII case. Such a path is never a note (`fsutil::is_note_file`, `reconcile::scan`, the watcher).
pub fn is_aux(rel: &Path) -> bool {
    matches!(rel.components().next(), Some(Component::Normal(c)) if c.eq_ignore_ascii_case(DIR))
}

/// `rel`'s components when it is `PROJECTS_DIR/…` (any ASCII case), past those two.
fn under_projects(rel: &Path) -> Option<Vec<Component<'_>>> {
    let projects = Path::new(PROJECTS_DIR).file_name()?;
    let c: Vec<Component> = rel.components().collect();
    (is_aux(rel) && c.len() >= 2 && c[1].as_os_str().eq_ignore_ascii_case(projects)).then(|| c[2..].to_vec())
}

/// `notrino` or `notrino/projects`: a folder whose change can add or take away rule files.
pub(crate) fn is_rules_folder(rel: &Path) -> bool {
    (is_aux(rel) && rel.components().count() == 1) || under_projects(rel).is_some_and(|rest| rest.is_empty())
}

/// A name `load` reads, directly in `notrino/projects`: `*.md`, not hidden.
pub(crate) fn is_rule_file(rel: &Path) -> bool {
    match under_projects(rel).as_deref() {
        Some([Component::Normal(name)]) => is_rule_name(&name.to_string_lossy()),
        _ => false,
    }
}

fn is_rule_name(name: &str) -> bool {
    name.ends_with(".md") && !name.starts_with('.')
}

/// The file name (without `.md`) for a project named `name`, none of `taken`: `note::slugify`'s, or for
/// a name it gives nothing of (`日本語`, `#general`), `p-` and 8 hex digits of the name's hash. `dismissed`
/// is the dismissed list's, so that project gets `dismissed-project`; a taken slug gets `-2`, `-3`, …
/// It never holds `/`, `\` or `.`.
pub fn slug(name: &str, taken: &[String]) -> String {
    let mut base = slugify(name);
    if base == "note" && name_key(name.trim()) != "note" {
        base = format!("p-{}", &blake3::hash(name.as_bytes()).to_hex()[..8]);
    }
    if base == DISMISSED_STEM {
        base = format!("{DISMISSED_STEM}-project");
    }
    let mut s = base.clone();
    let mut n = 1;
    while taken.contains(&s) {
        n += 1;
        s = format!("{base}-{n}");
    }
    s
}

/// `notrino/projects/<slug>.md`, from the root.
pub fn rule_rel(slug: &str) -> PathBuf {
    from_slash_path(PROJECTS_DIR).join(format!("{slug}.md"))
}

/// `notrino/projects/dismissed.md`, from the root.
pub fn dismissed_rel() -> PathBuf {
    rule_rel(DISMISSED_STEM)
}

/// Whether a file stem in `notrino/projects` is the dismissed list or a sync conflict copy of it
/// (`dismissed.sync-conflict-…`, `dismissed 2`), in any ASCII case (`Dismissed`, renamed in Obsidian; a
/// case-insensitive volume opens it as `dismissed.md`). No slug holds `.`, a space or a capital, nor is
/// `dismissed`, so no rule file is one.
fn is_dismissed_stem(stem: &str) -> bool {
    let n = DISMISSED_STEM.len();
    stem.get(..n).is_some_and(|head| head.eq_ignore_ascii_case(DISMISSED_STEM))
        && (stem[n..].is_empty() || stem[n..].starts_with(['.', ' ']))
}

/// A slug `slug` could have made: one `rule_rel` puts directly in `notrino/projects`, not the dismissed list.
fn is_slug(s: &str) -> bool {
    !s.is_empty() && s != DISMISSED_STEM && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// The rule file: `rule` in flat `notrino_…` front matter (no `notrino_tag` without a tag), then one
/// line saying what it is.
pub fn render_rule(rule: &ProjectRule) -> String {
    let mut fm = FrontMatter::new_empty();
    fm.set_scalar("notrino_slug", &rule.slug);
    fm.set_scalar("notrino_project", &rule.name);
    fm.set_scalar("notrino_match", &rule.matches);
    fm.set_flow_list("notrino_bundles", &rule.bundles);
    if let Some(tag) = &rule.tag {
        fm.set_scalar("notrino_tag", tag);
    }
    let body = format!(
        "A Nōtrino project. Notes captured from the apps above with `{}` in the window title belong to it.\n",
        rule.matches
    );
    frontmatter::render(&Document { fm: Some(fm), body })
}

/// `parse_rule`, saying why a file is no rule.
fn read_rule(text: &str, file_stem: &str) -> Result<ProjectRule, &'static str> {
    let fm = match frontmatter::parse(text) {
        Ok(Document { fm: Some(fm), .. }) => fm,
        Ok(_) => return Err("no front matter"),
        Err(_) => return Err("front matter doesn't parse"),
    };
    let text_of = |key: &str| fm.get_str(key).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let matches = text_of("notrino_match").map(|m| name_key(&m)).ok_or("no notrino_match")?;
    let slug = text_of("notrino_slug").filter(|s| is_slug(s)).unwrap_or_else(|| file_stem.to_string());
    let name = text_of("notrino_project").unwrap_or_else(|| matches.clone());
    let bundles = match text_of("notrino_bundles") {
        Some(one) => vec![one],
        None => fm.get_list("notrino_bundles").into_iter().map(|b| b.trim().to_string()).filter(|b| !b.is_empty()).collect(),
    };
    Ok(ProjectRule { slug, name, matches, bundles, tag: text_of("notrino_tag") })
}

/// A rule file's rule, read leniently: `notrino_match` is required; `notrino_slug` falls back to
/// `file_stem` (also when it isn't one `slug` could make), `notrino_project` to the match;
/// `notrino_bundles` is a list or one plain string; other keys are ignored. `None` for anything else.
pub fn parse_rule(text: &str, file_stem: &str) -> Option<ProjectRule> {
    read_rule(text, file_stem).ok()
}

/// `text`, a rule file, with its `notrino_tag` renamed as a tag rename renames a note's tags (`tags::rename_tag`:
/// the part that is `old_key` becomes `new`, the rest keeps its spelling), and everything else kept: its body and
/// its other keys, byte for byte. `None` when the rule's tag isn't `old_key` or under it, when it would stay the
/// same, or when the file can't take the change without losing something.
pub fn rename_tag_in_rule(text: &str, old_key: &str, new: &str) -> Option<String> {
    let mut doc = frontmatter::parse(text).ok()?;
    let fm = doc.fm.as_mut()?;
    let tag = fm.get_str("notrino_tag")?;
    let renamed = rename_tag(tag.trim(), old_key, new).filter(|r| r != tag.trim())?;
    fm.try_set_scalar("notrino_tag", &renamed).ok()?;
    Some(frontmatter::render(&doc))
}

/// `names` normalized (`name_key`), sorted, each once.
fn normalized(names: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut v: Vec<String> = names.into_iter().map(|n| name_key(n.trim())).filter(|n| !n.is_empty()).collect();
    v.sort();
    v.dedup();
    v
}

/// The dismissed list's file: `notrino_dismissed: [name, …]` (normalized, sorted, each once), then one
/// line saying what it is.
pub fn render_dismissed(names: &[String]) -> String {
    let mut fm = FrontMatter::new_empty();
    fm.set_flow_list("notrino_dismissed", &normalized(names.iter().cloned()));
    let body = "Suggestions dismissed in Nōtrino. Remove a name to see it suggested again.\n".to_string();
    frontmatter::render(&Document { fm: Some(fm), body })
}

/// `text`, a dismissed list that reads, with `notrino_dismissed` set to `names` (as `render_dismissed` writes them) and
/// everything else kept: its body and its other keys. A file with no front matter gains it; an empty one is
/// `render_dismissed`'s. `None` when that can't be done without losing anything.
fn with_dismissed(text: &str, names: &[String]) -> Option<String> {
    let mut doc = frontmatter::parse(text).ok()?;
    let names = normalized(names.iter().cloned());
    match &mut doc.fm {
        Some(fm) => fm.try_set_flow_list("notrino_dismissed", &names).ok()?,
        None if doc.body.trim().is_empty() => return Some(render_dismissed(&names)),
        None => {
            let mut fm = FrontMatter::new_empty();
            fm.set_flow_list("notrino_dismissed", &names);
            doc.fm = Some(fm);
        }
    }
    Some(frontmatter::render(&doc))
}

/// Where the whole dismissed list `names` is written, from the root, and its text: `dismissed.md`, kept but for the
/// list (`with_dismissed`). A list file `set` skipped (it doesn't read), or one that can't take the list without losing
/// something, is never written: the first `dismissed N.md` (N = 2, 3, …) that isn't there or can take it is, so one
/// fallback serves every later write. `load` reads them all as one list. Nothing is written here.
pub fn dismissed_write(root: &Path, set: &ProjectSet, names: &[String]) -> io::Result<(PathBuf, String)> {
    for n in 1.. {
        let rel = if n == 1 { dismissed_rel() } else { rule_rel(&format!("{DISMISSED_STEM} {n}")) };
        if set.skipped.iter().any(|(p, _)| *p == rel) {
            continue;
        }
        let bytes = match fs::read(root.join(&rel)) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((rel, render_dismissed(names))),
            Err(e) => return Err(e),
        };
        if let Some(text) = String::from_utf8(bytes).ok().and_then(|t| with_dismissed(&t, names)) {
            return Ok((rel, text));
        }
    }
    unreachable!("a free name is found: the folder holds finitely many files")
}

/// `parse_dismissed`, with an `Err` for a file whose front matter doesn't parse.
fn read_dismissed(text: &str) -> Result<Vec<String>, &'static str> {
    let fm = match frontmatter::parse(text) {
        Ok(Document { fm: Some(fm), .. }) => fm,
        Ok(_) => return Ok(Vec::new()),
        Err(_) => return Err("front matter doesn't parse"),
    };
    Ok(normalized(match fm.get_str("notrino_dismissed") {
        Some(one) => vec![one],
        None => fm.get_list("notrino_dismissed"),
    }))
}

/// The names in a dismissed list (`notrino_dismissed`, a list or one string), normalized, sorted, each
/// once. A file that doesn't parse gives none.
pub fn parse_dismissed(text: &str) -> Vec<String> {
    read_dismissed(text).unwrap_or_default()
}

/// The project rule files, read (`load`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProjectSet {
    /// One per slug, sorted by name, then slug.
    pub rules: Vec<ProjectRule>,
    /// Normalized, sorted, each once.
    pub dismissed: Vec<String>,
    /// The files that can't be read or are no rule (from the root), and why.
    pub skipped: Vec<(PathBuf, String)>,
    /// What each file that read gave, by its path from the root, in name order: what a later read keeps of a file
    /// while it's in the cloud (`load_over`).
    pub reads: Vec<(PathBuf, FileRead)>,
}

/// What one rule file gave when it was read: a rule, with the file's mtime, or a dismissed list's names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileRead {
    Rule(SystemTime, ProjectRule),
    Dismissed(Vec<String>),
}

impl ProjectSet {
    /// The names never to suggest: the rules' `matches` and the dismissed names, sorted, each once.
    pub fn known(&self) -> Vec<String> {
        let mut v: Vec<String> = self.rules.iter().map(|r| r.matches.clone()).chain(self.dismissed.iter().cloned()).collect();
        v.sort();
        v.dedup();
        v
    }

    pub fn by_slug(&self, slug: &str) -> Option<&ProjectRule> {
        self.rules.iter().find(|r| r.slug == slug)
    }
}

/// The files `load` reads, from the root, sorted: regular files (through a file link too), named
/// `*.md` and not hidden, directly in `notrino/projects/`.
pub(crate) fn rule_files(root: &Path) -> io::Result<Vec<PathBuf>> {
    let dir = from_slash_path(PROJECTS_DIR);
    let mut out = Vec::new();
    for e in fs::read_dir(root.join(&dir))? {
        let e = e?;
        let name = e.file_name();
        if is_rule_name(&name.to_string_lossy()) && fs::metadata(e.path()).is_ok_and(|m| m.is_file()) {
            out.push(dir.join(name));
        }
    }
    out.sort();
    Ok(out)
}

/// `rule_files`, a missing folder holding none.
fn listed(root: &Path) -> io::Result<Vec<PathBuf>> {
    match rule_files(root) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        r => r,
    }
}

/// A file `rule_files` listed (`rel`, from `root`): its stem, mtime and text, or why it can't be read.
fn read_listed(root: &Path, rel: &Path) -> Result<(String, SystemTime, String), String> {
    let abs = root.join(rel);
    let stem = rel.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let read = fs::metadata(&abs).and_then(|m| Ok((m.modified().unwrap_or(SystemTime::UNIX_EPOCH), fs::read(&abs)?)));
    let (mtime, bytes) = read.map_err(|e| e.to_string())?;
    let text = String::from_utf8(bytes).map_err(|_| "not UTF-8 text".to_string())?;
    Ok((stem, mtime, text))
}

/// Reads the rule files under `root` (`rule_files`); a missing folder is an empty set. A file whose stem
/// is `dismissed` (or a conflict copy's, `is_dismissed_stem`) adds to `dismissed`; any other is a rule
/// (`parse_rule`), and of the files giving one slug (a sync conflict copy) the one modified last wins,
/// on the same mtime the name sorting first. A file that can't be read or parsed goes in `skipped`, and
/// so does one that loses its slug to a file with another name (duplicated in Obsidian, or two Macs
/// whose names slugify alike), saying which file is read. Nothing is written or removed. An `Err` is a
/// folder that can't be listed whole.
pub fn load(root: &Path) -> io::Result<ProjectSet> {
    load_over(root, None, &|_: &Path| false)
}

/// `load`, where a file still in the cloud (`stand_in`, asked of each file's absolute path) isn't read: what it gave
/// in `before`, the set last read, stays (`ProjectSet::reads`), and one that `before` didn't read is left out until
/// it's here. A file only its iCloud stub stands for, which the listing misses, keeps what it gave too.
pub fn load_over(root: &Path, before: Option<&ProjectSet>, stand_in: &dyn Fn(&Path) -> bool) -> io::Result<ProjectSet> {
    let mut set = ProjectSet::default();
    let listed = listed(root)?;
    let earlier = |rel: &Path| before.and_then(|b| b.reads.iter().find(|(p, _)| p == rel)).map(|(_, r)| r.clone());
    let mut reads: Vec<(PathBuf, FileRead)> = Vec::new();
    for rel in &listed {
        if stand_in(&root.join(rel)) {
            reads.extend(earlier(rel).map(|r| (rel.clone(), r)));
            continue;
        }
        let (stem, mtime, text) = match read_listed(root, rel) {
            Ok(read) => read,
            Err(why) => {
                set.skipped.push((rel.clone(), why));
                continue;
            }
        };
        let read = if is_dismissed_stem(&stem) {
            read_dismissed(&text).map(FileRead::Dismissed)
        } else {
            read_rule(&text, &stem).map(|rule| FileRead::Rule(mtime, rule))
        };
        match read {
            Ok(read) => reads.push((rel.clone(), read)),
            Err(why) => set.skipped.push((rel.clone(), why.into())),
        }
    }
    let stubs = before.into_iter().flat_map(|b| &b.reads);
    reads.extend(stubs.filter(|(rel, _)| !listed.contains(rel) && stand_in(&root.join(rel))).cloned());
    reads.sort_by(|a, b| a.0.cmp(&b.0));
    let mut by_slug: HashMap<String, Vec<(SystemTime, PathBuf, ProjectRule)>> = HashMap::new();
    for (rel, read) in &reads {
        match read {
            FileRead::Dismissed(names) => set.dismissed.extend(names.iter().cloned()),
            FileRead::Rule(mtime, rule) => {
                by_slug.entry(rule.slug.clone()).or_default().push((*mtime, rel.clone(), rule.clone()));
            }
        }
    }
    for (slug, mut files) in by_slug {
        // The files come in name order: on the same mtime the first stays.
        let newest = (0..files.len()).fold(0, |best, i| if files[i].0 > files[best].0 { i } else { best });
        let (_, read, rule) = files.swap_remove(newest);
        for (_, rel, other) in files {
            if other.matches != rule.matches {
                let why = format!("another file holds its slug, {slug}, for another name: {} is read", read.display());
                set.skipped.push((rel, why));
            }
        }
        set.rules.push(rule);
    }
    set.rules.sort_by(|a, b| (&a.name, &a.slug).cmp(&(&b.name, &b.slug)));
    set.skipped.sort();
    set.dismissed = normalized(std::mem::take(&mut set.dismissed));
    set.reads = reads;
    Ok(set)
}

/// Every file in `notrino/projects` that holds `rule` (its slug, for its match), from the root, sorted: the one `load`
/// reads it from, and a sync conflict copy or a file renamed with the slug inside, which would bring it back. Not a
/// file with the slug for another name: that is another rule. A missing folder holds none.
pub fn files_of(root: &Path, rule: &ProjectRule) -> io::Result<Vec<PathBuf>> {
    let holds = |rel: &PathBuf| {
        read_listed(root, rel).is_ok_and(|(stem, _, text)| {
            !is_dismissed_stem(&stem) && read_rule(&text, &stem).is_ok_and(|r| r.slug == rule.slug && r.matches == rule.matches)
        })
    };
    Ok(listed(root)?.into_iter().filter(holds).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_title_splits_on_the_four_separators_only() {
        assert_eq!(segments("lib.rs — note_app", "Code"), ["lib.rs", "note_app"]);
        assert_eq!(segments("a-b_c | dd – ee - ff", "Code"), ["a-b_c", "dd", "ee", "ff"]);
    }

    #[test]
    fn a_path_segment_is_its_last_component() {
        assert_eq!(segments("~/code/note_app — zsh — 80×24", "Terminal"), ["note_app"]);
        assert_eq!(segments("/Users/g/code/Note_App/", "Terminal"), ["note_app"]);
    }

    #[test]
    fn the_app_name_and_noise_are_dropped() {
        assert_eq!(
            segments("main.rs — dotfiles — Visual Studio Code — Edited", "Visual Studio Code"),
            ["main.rs", "dotfiles"]
        );
        assert!(segments("a — Profile 3 — 80 x 24 — 2026-11-19", "Code").is_empty());
    }

    #[test]
    fn strange_titles_yield_no_segments() {
        let long = "x".repeat(10_000);
        for t in ["", " — ", "|||", "Code", long.as_str(), "\u{0}\u{1b}[0m", "42", "a"] {
            assert!(segments(t, "Code").is_empty(), "{t:?}");
        }
        assert_eq!(segments("a\u{1f}b — note_app", "Code"), ["note_app"]);
        assert_eq!(proj_key(None, Some("Code"), Some("com.microsoft.VSCode")), "");
        assert_eq!(proj_key(Some(&long), Some("Code"), None), "");
    }

    #[test]
    fn browsers_and_notrino_itself_have_no_key() {
        assert_eq!(proj_key(Some("Inbox — Gmail"), Some("Safari"), Some("com.apple.Safari")), "");
        assert_eq!(proj_key(Some("lib.rs — note_app"), Some("Nōtrino"), Some(OWN_BUNDLE)), "");
    }

    #[test]
    fn the_key_wraps_every_segment_in_separators() {
        assert_eq!(
            proj_key(Some("lib.rs — note_app"), Some("Code"), Some("com.microsoft.VSCode")),
            "\u{1f}lib.rs\u{1f}note_app\u{1f}"
        );
    }

    use std::fs;
    use std::time::{Duration, SystemTime};

    const RULE_TEXT: &str = "---
notrino_slug: note-app
notrino_project: note_app
notrino_match: note_app
notrino_bundles: [com.apple.Terminal, com.microsoft.VSCode]
notrino_tag: jot
---
A Nōtrino project. Notes captured from the apps above with `note_app` in the window title belong to it.
";

    fn rule(slug: &str, name: &str, bundles: &[&str]) -> ProjectRule {
        ProjectRule {
            slug: slug.into(),
            name: name.into(),
            matches: name.into(),
            bundles: bundles.iter().map(|b| b.to_string()).collect(),
            tag: None,
        }
    }

    /// Writes `bytes` to `notrino/projects/<name>` under `root`, its mtime set to `mtime` when given.
    fn put(root: &Path, name: &str, bytes: &[u8], mtime: Option<SystemTime>) -> PathBuf {
        let dir = root.join(PROJECTS_DIR);
        fs::create_dir_all(&dir).unwrap();
        let p = dir.join(name);
        fs::write(&p, bytes).unwrap();
        if let Some(t) = mtime {
            fs::File::options().write(true).open(&p).unwrap().set_modified(t).unwrap();
        }
        p
    }

    #[test]
    fn a_rule_file_round_trips() {
        let tagged = ProjectRule {
            tag: Some("jot".into()),
            ..rule("note-app", "note_app", &["com.apple.Terminal", "com.microsoft.VSCode"])
        };
        assert_eq!(render_rule(&tagged), RULE_TEXT);
        assert_eq!(parse_rule(&render_rule(&tagged), "x"), Some(tagged.clone()));
        let untagged = ProjectRule { tag: None, ..tagged };
        assert!(!render_rule(&untagged).contains("notrino_tag"), "{}", render_rule(&untagged));
        assert_eq!(parse_rule(&render_rule(&untagged), "x"), Some(untagged));
        // Values YAML would read as something else round-trip too.
        let awkward = ProjectRule {
            slug: "p-0a1b2c3d".into(),
            name: "true".into(),
            matches: "#general: a, [b]".into(),
            bundles: vec!["a,b".into(), "123".into()],
            tag: Some("x y".into()),
        };
        assert_eq!(parse_rule(&render_rule(&awkward), "x"), Some(awkward));
    }

    #[test]
    fn rule_tag_renames_and_keeps_the_rest() {
        let text = "---\nnotrino_name: X\nnotrino_matches: x\nnotrino_tag: hobby/soup\n---\nbody\n";
        let out = rename_tag_in_rule(text, "hobby", "ART").unwrap();
        assert_eq!(out, "---\nnotrino_name: X\nnotrino_matches: x\nnotrino_tag: ART/soup\n---\nbody\n");
        let fm = frontmatter::parse(&out).unwrap().fm.unwrap();
        assert_eq!(fm.get_str("notrino_tag").unwrap().to_lowercase(), "art/soup");
        assert_eq!(rename_tag_in_rule(&text.replace("hobby/soup", "other"), "hobby", "ART"), None);
        assert_eq!(rename_tag_in_rule(&text.replace("hobby/soup", "hobbyx"), "hobby", "ART"), None);
        // A rule as Nōtrino writes it reads back the same, but for its tag.
        let renamed = parse_rule(&rename_tag_in_rule(RULE_TEXT, "jot", "notrino").unwrap(), "x").unwrap();
        assert_eq!(renamed, ProjectRule { tag: Some("notrino".into()), ..parse_rule(RULE_TEXT, "x").unwrap() });
        assert_eq!(rename_tag_in_rule("no front matter", "jot", "x"), None);
    }

    #[test]
    fn a_rule_is_read_leniently() {
        let text = "---\nnotrino_match: Note_App\nnotrino_bundles: com.x.y\n---\n";
        let want = ProjectRule {
            slug: "my-stem".into(),
            name: "note_app".into(),
            matches: "note_app".into(),
            bundles: vec!["com.x.y".into()],
            tag: None,
        };
        assert_eq!(parse_rule(text, "my-stem"), Some(want.clone()));
        let unknown = "---\nnotrino_match: Note_App\nnotrino_bundles: com.x.y\nnotrino_later: 1\nother: [a]\n---\nbody\n";
        assert_eq!(parse_rule(unknown, "my-stem"), Some(want));
        for bad in ["", "no front matter", "---\nnotrino_project: x\n---\n", "---\nnotrino_match: ''\n---\n", "---\nnotrino_match: [a\n---\n"] {
            assert_eq!(parse_rule(bad, "s"), None, "{bad:?}");
        }
    }

    #[test]
    fn a_broken_rule_file_is_skipped_and_the_rest_load() {
        let d = tempfile::tempdir().unwrap();
        let files = [
            put(d.path(), "good.md", render_rule(&rule("good", "good", &["com.x.y"])).as_bytes(), None),
            put(d.path(), "invalid-yaml.md", b"---\nnotrino_match: [unclosed\n---\n", None),
            put(d.path(), "no-match.md", b"---\nnotrino_project: x\nnotrino_bundles: [com.x.y]\n---\n", None),
            put(d.path(), "empty.md", b"", None),
            put(d.path(), "binary.md", &[0xFF; 64], None),
        ];
        let before: Vec<(Vec<u8>, SystemTime)> =
            files.iter().map(|p| (fs::read(p).unwrap(), fs::metadata(p).unwrap().modified().unwrap())).collect();
        let set = load(d.path()).unwrap();
        assert_eq!(set.rules, [rule("good", "good", &["com.x.y"])]);
        assert_eq!(set.skipped.len(), 4, "{:?}", set.skipped);
        assert!(set.skipped.iter().all(|(p, why)| p.starts_with(DIR) && !why.is_empty()), "{:?}", set.skipped);
        let after: Vec<(Vec<u8>, SystemTime)> =
            files.iter().map(|p| (fs::read(p).unwrap(), fs::metadata(p).unwrap().modified().unwrap())).collect();
        assert_eq!(before, after, "loading writes nothing");
        assert_eq!(fs::read_dir(d.path().join(PROJECTS_DIR)).unwrap().count(), files.len(), "and removes nothing");
    }

    #[test]
    fn slugs_are_safe_distinct_and_never_the_dismissed_file() {
        let long = "a".repeat(200);
        let cases: [(&str, &[String]); 7] = [
            ("note app", &[]),
            ("note_app", &["note-app".into()]),
            ("日本語", &[]),
            ("#general", &[]),
            ("dismissed", &[]),
            ("../x", &[]),
            (&long, &[]),
        ];
        let got: Vec<String> = cases.iter().map(|(name, taken)| slug(name, taken)).collect();
        assert_eq!(got[0], "note-app");
        assert_eq!(got[1], "note-app-2");
        assert!(got[2].starts_with("p-") && got[2].len() == 10, "{}", got[2]);
        assert!(got[3].starts_with("p-") && got[3] != got[2], "{}", got[3]);
        assert_eq!(got[4], "dismissed-project");
        assert_eq!(got[5], "x");
        assert!(got[6].len() <= 40, "{}", got[6]);
        assert_eq!(slug("note", &[]), "note", "a name that is `note` keeps it");
        assert_eq!(slug("note app", &["note-app".into(), "note-app-2".into()]), "note-app-3");
        for s in &got {
            assert!(!s.contains(['/', '\\', '.']) && !s.is_empty(), "{s}");
            assert_eq!(rule_rel(s).parent(), Some(from_slash_path(PROJECTS_DIR).as_path()), "{s}");
        }
        // The project named `dismissed` is a rule, beside the dismissed list.
        let d = tempfile::tempdir().unwrap();
        put(d.path(), "dismissed-project.md", render_rule(&rule("dismissed-project", "dismissed", &["a.b"])).as_bytes(), None);
        put(d.path(), "dismissed.md", render_dismissed(&["foo".into()]).as_bytes(), None);
        let set = load(d.path()).unwrap();
        assert_eq!(set.rules, [rule("dismissed-project", "dismissed", &["a.b"])]);
        assert_eq!(set.dismissed, ["foo"]);
    }

    #[test]
    fn a_conflict_copy_is_the_same_project_and_the_newer_file_wins() {
        let t = SystemTime::UNIX_EPOCH + Duration::from_secs(1_790_000_000);
        let hour = Duration::from_secs(3600);
        let one = render_rule(&rule("note-app", "note_app", &["A"]));
        let two = render_rule(&rule("note-app", "note_app", &["A", "B"]));
        let copy = "note-app.sync-conflict-20261117-101500-ABC.md";

        let d = tempfile::tempdir().unwrap();
        put(d.path(), "note-app.md", one.as_bytes(), Some(t));
        put(d.path(), copy, two.as_bytes(), Some(t + hour));
        assert_eq!(load(d.path()).unwrap().rules, [rule("note-app", "note_app", &["A", "B"])]);

        let d = tempfile::tempdir().unwrap();
        put(d.path(), "note-app.md", one.as_bytes(), Some(t + hour));
        put(d.path(), copy, two.as_bytes(), Some(t));
        assert_eq!(load(d.path()).unwrap().rules, [rule("note-app", "note_app", &["A"])], "newer, not the copy");

        // The same mtime: the name that sorts first (`note-app 2.md` before `note-app.md`).
        let d = tempfile::tempdir().unwrap();
        put(d.path(), "note-app.md", one.as_bytes(), Some(t));
        put(d.path(), "note-app 2.md", two.as_bytes(), Some(t));
        assert_eq!(load(d.path()).unwrap().rules, [rule("note-app", "note_app", &["A", "B"])]);

        // A file with the slug for another name (duplicated in Obsidian, or two Macs whose names slugify alike): the
        // newer is read, and the other is skipped, saying why (the app logs it). A conflict copy of the same rule is not.
        let d = tempfile::tempdir().unwrap();
        put(d.path(), "note-app.md", one.as_bytes(), Some(t));
        put(d.path(), copy, two.as_bytes(), Some(t + hour));
        put(d.path(), "other.md", render_rule(&rule("note-app", "note app", &["C"])).as_bytes(), Some(t + hour + hour));
        let set = load(d.path()).unwrap();
        assert_eq!(set.rules, [rule("note-app", "note app", &["C"])]);
        let rel = |n: &str| from_slash_path(PROJECTS_DIR).join(n);
        let why = format!("another file holds its slug, note-app, for another name: {} is read", rel("other.md").display());
        assert_eq!(set.skipped, [(rel("note-app.md"), why.clone()), (rel(copy), why)]);
    }

    /// A rule file still in the cloud isn't read: what the last read found in it stays, the rules and the dismissed
    /// names alike, also when only its iCloud stub is there (the listing misses it). The files that are here are read
    /// as ever, and a file in the cloud that was never read is left out until it's here.
    #[test]
    fn a_rule_file_in_the_cloud_keeps_what_it_held() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        put(root, "note-app.md", render_rule(&rule("note-app", "note_app", &["A"])).as_bytes(), None);
        put(root, "dismissed.md", render_dismissed(&["x".into()]).as_bytes(), None);
        let before = load(root).unwrap();
        // Rewritten while away: a read would find the new text.
        put(root, "note-app.md", render_rule(&rule("note-app", "note_app", &["B"])).as_bytes(), None);
        put(root, "dismissed.md", render_dismissed(&["y".into()]).as_bytes(), None);
        put(root, "other.md", render_rule(&rule("other", "other", &["C"])).as_bytes(), None);
        put(root, "new.md", render_rule(&rule("new", "new", &["D"])).as_bytes(), None);
        let away = |abs: &Path| ["note-app.md", "dismissed.md", "new.md"].iter().any(|n| abs.ends_with(n));
        let set = load_over(root, Some(&before), &away).unwrap();
        assert_eq!(set.rules, [rule("note-app", "note_app", &["A"]), rule("other", "other", &["C"])]);
        assert_eq!((set.dismissed.as_slice(), set.skipped.as_slice()), (&["x".to_string()][..], &[][..]));
        // Only its stub is there: the listing misses it, and it keeps what it held all the same.
        fs::remove_file(root.join(PROJECTS_DIR).join("note-app.md")).unwrap();
        let again = load_over(root, Some(&set), &away).unwrap();
        assert_eq!(again.rules, set.rules);
        // Here again, it's read.
        let here = load_over(root, Some(&again), &|_: &Path| false).unwrap();
        let rules = [rule("new", "new", &["D"]), rule("other", "other", &["C"])];
        assert_eq!((here.rules.as_slice(), here.dismissed.as_slice()), (&rules[..], &["y".to_string()][..]));
    }

    #[test]
    fn dismissed_names_are_the_union_of_the_file_and_its_copies() {
        let text = "---\nnotrino_dismissed: [a, b]\n---\nSuggestions dismissed in Nōtrino. Remove a name to see it suggested again.\n";
        assert_eq!(render_dismissed(&["b".into(), "A".into(), "b".into()]), text);
        assert_eq!(parse_dismissed(text), ["a", "b"]);
        assert_eq!(parse_dismissed("---\nnotrino_dismissed: Solo\n---\n"), ["solo"]);
        assert!(parse_dismissed("---\nnotrino_dismissed: [a\n---\n").is_empty());
        assert!(parse_dismissed("").is_empty());
        assert_eq!(dismissed_rel(), from_slash_path(PROJECTS_DIR).join("dismissed.md"));

        let d = tempfile::tempdir().unwrap();
        put(d.path(), "dismissed.md", render_dismissed(&["a".into(), "b".into()]).as_bytes(), None);
        put(d.path(), "dismissed.sync-conflict-20261117-101500-ABC.md", render_dismissed(&["b".into(), "c".into()]).as_bytes(), None);
        put(d.path(), "dismissed 2.md", b"---\nnotrino_dismissed: D\n---\n", None);
        // The stem in any case: a list renamed in Obsidian is still the list.
        put(d.path(), "DISMISSED 3.md", b"---\nnotrino_dismissed: E\n---\n", None);
        put(d.path(), "note-app.md", render_rule(&rule("note-app", "note_app", &["A"])).as_bytes(), None);
        let set = load(d.path()).unwrap();
        assert_eq!(set.dismissed, ["a", "b", "c", "d", "e"]);
        assert_eq!((set.rules.len(), set.skipped.len()), (1, 0));
        assert_eq!(set.known(), ["a", "b", "c", "d", "e", "note_app"]);
        let d = tempfile::tempdir().unwrap();
        put(d.path(), "Dismissed.md", render_dismissed(&["x".into()]).as_bytes(), None);
        assert_eq!((load(d.path()).unwrap().dismissed, load(d.path()).unwrap().skipped), (vec!["x".to_string()], vec![]));
        assert_eq!(set.by_slug("note-app").map(|r| r.name.as_str()), Some("note_app"));
        assert_eq!(set.by_slug("dismissed"), None);
    }

    /// A rule's files are every file holding a rule with its slug and its match: its own, a conflict copy, one renamed
    /// with the slug inside. Not another rule's (one with its slug for another name too), the dismissed list or a file
    /// that doesn't read.
    #[test]
    fn files_of_lists_every_file_holding_the_slug() {
        let d = tempfile::tempdir().unwrap();
        let note_app = render_rule(&rule("note-app", "note_app", &["A"]));
        put(d.path(), "note-app.md", note_app.as_bytes(), None);
        put(d.path(), "note-app.sync-conflict-20261117-101500-ABC.md", note_app.as_bytes(), None);
        put(d.path(), "renamed.md", note_app.as_bytes(), None);
        put(d.path(), "other.md", render_rule(&rule("other", "other", &["A"])).as_bytes(), None);
        put(d.path(), "dismissed.md", render_dismissed(&["note_app".into()]).as_bytes(), None);
        put(d.path(), "broken.md", b"---\nnotrino_slug: note-app\n---\n", None);
        // The slug for another name: another rule's file.
        put(d.path(), "note-app 2.md", render_rule(&rule("note-app", "note app", &["A"])).as_bytes(), None);
        let rel = |n: &str| from_slash_path(PROJECTS_DIR).join(n);
        let of = |slug: &str, name: &str| files_of(d.path(), &rule(slug, name, &[])).unwrap();
        assert_eq!(of("note-app", "note_app"), [rel("note-app.md"), rel("note-app.sync-conflict-20261117-101500-ABC.md"), rel("renamed.md")]);
        assert_eq!(of("note-app", "note app"), [rel("note-app 2.md")]);
        assert_eq!(of("other", "other"), [rel("other.md")]);
        assert!(of("other", "note_app").is_empty());
        assert!(of("dismissed", "note_app").is_empty());
        assert!(of("gone", "gone").is_empty());
        assert!(files_of(&d.path().join("gone"), &rule("note-app", "note_app", &[])).unwrap().is_empty(), "no folder, no files");
    }

    /// The dismissed list's write goes to `dismissed.md`, keeping its body and other keys, or a new list where there is
    /// none. One that doesn't read is never the target: the first `dismissed N.md` not there or that reads is.
    #[test]
    fn the_dismissed_list_is_written_where_nothing_is_lost() {
        let names: Vec<String> = vec!["b".into(), "A".into()];
        let rel = |n: &str| from_slash_path(PROJECTS_DIR).join(n);

        let d = tempfile::tempdir().unwrap();
        let set = load(d.path()).unwrap();
        assert_eq!(dismissed_write(d.path(), &set, &names).unwrap(), (dismissed_rel(), render_dismissed(&names)), "none yet");

        put(d.path(), "dismissed.md", b"---\nnotrino_dismissed: x\ncssclasses: [wide]\n---\nkept\n", None);
        let set = load(d.path()).unwrap();
        let want = "---\nnotrino_dismissed: [a, b]\ncssclasses: [wide]\n---\nkept\n".to_string();
        assert_eq!(dismissed_write(d.path(), &set, &names).unwrap(), (dismissed_rel(), want));

        put(d.path(), "dismissed.md", b"Just text, no front matter.\n", None);
        let set = load(d.path()).unwrap();
        let want = "---\nnotrino_dismissed: [a, b]\n---\nJust text, no front matter.\n".to_string();
        assert_eq!(dismissed_write(d.path(), &set, &names).unwrap(), (dismissed_rel(), want));

        // Broken, and its first fallback taken by a file that doesn't read either: the next one.
        put(d.path(), "dismissed.md", b"---\nnotrino_dismissed: [a\n---\n", None);
        put(d.path(), "dismissed 2.md", &[0xFF; 8], None);
        let set = load(d.path()).unwrap();
        assert_eq!(dismissed_write(d.path(), &set, &names).unwrap(), (rel("dismissed 3.md"), render_dismissed(&names)));
        // One that reads is written again.
        put(d.path(), "dismissed 3.md", render_dismissed(&["a".into()]).as_bytes(), None);
        let set = load(d.path()).unwrap();
        assert_eq!(dismissed_write(d.path(), &set, &names).unwrap(), (rel("dismissed 3.md"), render_dismissed(&names)));
    }

    #[test]
    fn a_missing_projects_folder_is_an_empty_set() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(load(d.path()).unwrap(), ProjectSet::default());
        fs::create_dir(d.path().join(DIR)).unwrap();
        assert_eq!(load(d.path()).unwrap(), ProjectSet::default());
        assert_eq!(load(&d.path().join("gone")).unwrap(), ProjectSet::default());
    }
}
