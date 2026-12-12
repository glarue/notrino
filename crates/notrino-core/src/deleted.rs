//! The waiting folder for deleted notes: `<hidden>/trash/<when>-<id>/`, one folder per delete, holding the note at its
//! path from the notes folder and its moved pictures beside it. Moves are renames: nothing is read or copied, and
//! nothing is renamed over an existing file. A folder in `trash/` whose name doesn't parse is never touched.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use chrono::{DateTime, Duration, FixedOffset, NaiveDateTime, Utc};

use crate::fsutil;

/// The waiting folder's name inside the hidden folder.
pub const DIR: &str = "trash";

const WHEN: &str = "%Y-%m-%dT%H%M%SZ";
/// `2026-11-30T094112Z`.
const WHEN_LEN: usize = 18;
const ID_LEN: usize = 6;

pub fn trash_dir(hidden: &Path) -> PathBuf {
    hidden.join(DIR)
}

/// `<when>-<id>`, `when` to the second.
pub fn entry_name(at: DateTime<Utc>, id: &str) -> String {
    format!("{}-{id}", at.format(WHEN))
}

/// The time in an entry's name, or `None` for anything that isn't exactly `<when>-<6 [a-z0-9]>`.
pub fn parse_entry_name(name: &str) -> Option<DateTime<Utc>> {
    if name.len() != WHEN_LEN + 1 + ID_LEN || name.as_bytes()[WHEN_LEN] != b'-' {
        return None;
    }
    let id = name.get(WHEN_LEN + 1..)?;
    if !id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()) {
        return None;
    }
    let when = NaiveDateTime::parse_from_str(name.get(..WHEN_LEN)?, WHEN).ok()?;
    Some(when.and_utc())
}

/// Which of a note's pictures go with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pictures {
    None,
    /// The note's whole `<stem>.assets` folder.
    Folder,
    /// These pictures, as paths from the notes folder.
    Files(Vec<PathBuf>),
}

fn new_id() -> String {
    // The random part of a ULID: the last 16 of its 26 characters, in lowercase base32 (`[a-z0-9]`).
    ulid::Ulid::new().to_string().to_lowercase()[10..10 + ID_LEN].to_string()
}

/// Moves the note at `rel` (from `root`) into a new entry at `at`, and its pictures as `pictures` says. Returns the
/// entry folder. The note goes first: one that's gone is `NotFound` and no entry is left. A picture that won't move is
/// logged and left.
pub fn move_in(root: &Path, hidden: &Path, rel: &Path, pictures: &Pictures, at: DateTime<Utc>) -> io::Result<PathBuf> {
    let trash = trash_dir(hidden);
    fs::create_dir_all(&trash)?;
    let entry = loop {
        let e = trash.join(entry_name(at, &new_id()));
        match fs::create_dir(&e) {
            Ok(()) => break e,
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    };
    if let Err(e) = move_one(root, &entry, rel) {
        let _ = fs::remove_dir_all(&entry);
        return Err(e);
    }
    match pictures {
        Pictures::None => {}
        Pictures::Folder => {
            let stem = rel.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            let dir = rel.with_file_name(format!("{stem}.assets"));
            if fs::symlink_metadata(root.join(&dir)).is_ok() {
                // The entry is new: nothing is there to be written over.
                let to = entry.join(&dir);
                let r = to.parent().map_or(Ok(()), fs::create_dir_all).and_then(|()| fs::rename(root.join(&dir), &to));
                if let Err(e) = r {
                    log::warn!("{} not moved with its note: {e}", dir.display());
                }
            }
        }
        Pictures::Files(files) => {
            for p in files {
                if let Err(e) = move_one(root, &entry, p) {
                    log::warn!("{} not moved with its note: {e}", p.display());
                }
            }
        }
    }
    Ok(entry)
}

/// `rel` from `root` to the same path inside `entry`, never over a file there.
fn move_one(root: &Path, entry: &Path, rel: &Path) -> io::Result<()> {
    let to = entry.join(rel);
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent)?;
    }
    fsutil::rename_no_clobber(&root.join(rel), &to)
}

/// A note waiting in an entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Waiting {
    pub entry: PathBuf,
    pub deleted_at: DateTime<Utc>,
    /// The note's path from the notes folder: its path inside the entry.
    pub rel: PathBuf,
}

/// Every entry folder whose name parses, with its time, whatever it holds. A missing `trash/` is none.
pub fn entries(hidden: &Path) -> io::Result<Vec<(PathBuf, DateTime<Utc>)>> {
    let rd = match fs::read_dir(trash_dir(hidden)) {
        Ok(rd) => rd,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut out = Vec::new();
    for item in rd {
        let item = item?;
        let Some(at) = item.file_name().to_str().and_then(parse_entry_name) else { continue };
        if item.file_type().is_ok_and(|t| t.is_dir()) {
            out.push((item.path(), at));
        }
    }
    Ok(out)
}

/// Every note in every entry, newest entry first, and by path within one.
pub fn list(hidden: &Path) -> io::Result<Vec<Waiting>> {
    let mut es = entries(hidden)?;
    es.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let mut out = Vec::new();
    for (entry, deleted_at) in es {
        let mut rels = Vec::new();
        collect(&entry, Path::new(""), &mut rels);
        rels.sort();
        out.extend(rels.into_iter().map(|rel| Waiting { entry: entry.clone(), deleted_at, rel }));
    }
    Ok(out)
}

/// The notes in the entry folder `entry`, under `rel` in it, into `out`. A note's pictures folder (`<stem>.assets/`
/// beside its `<stem>.md`) is never looked in: a `.md` attached there isn't a note. A `.assets` folder with no
/// `<stem>.md` beside it is looked in as any other: a note can sit in one.
fn collect(entry: &Path, rel: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = fs::read_dir(entry.join(rel)) else { return };
    let items: Vec<(String, fs::FileType)> =
        rd.flatten().filter_map(|item| Some((item.file_name().to_str()?.to_owned(), item.file_type().ok()?))).collect();
    let files: HashSet<&str> = items.iter().filter(|(_, t)| t.is_file()).map(|(name, _)| name.as_str()).collect();
    let pictures = |name: &str| name.strip_suffix(".assets").is_some_and(|stem| files.contains(&*format!("{stem}.md")));
    for (name, t) in &items {
        let r = rel.join(name);
        if t.is_dir() && !pictures(name) {
            collect(entry, &r, out);
        } else if t.is_file() && fsutil::is_note_file(&r) {
            out.push(r);
        }
    }
}

/// Where a restore put the note, as a path from the notes folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Restored {
    /// At its own path again.
    Back(PathBuf),
    /// Beside the same note (its front-matter `id`), which is at its path again: a held copy
    /// (`copies::held_copy_name`), to wait for a choice.
    Held(PathBuf),
    /// At the first free `<stem>-N` beside another note at its path, its pictures in `<stem>-N.assets/`.
    Renamed(PathBuf),
}

/// Why a restore did nothing.
#[derive(Debug)]
pub enum RestoreError {
    /// The entry, or its note, is gone.
    Gone,
    /// The note is still in the cloud and its path is taken: which way it goes can't be known without reading it.
    InCloud,
    Io(io::Error),
}

impl From<io::Error> for RestoreError {
    fn from(e: io::Error) -> Self {
        RestoreError::Io(e)
    }
}

/// How many names a restore tries (`<stem>-N`, a held copy's seconds) before it gives up.
const TRIES: u32 = 10_000;

/// Puts the waiting note `w` back in the notes folder at `root`, by renames, never over a file (`Restored`). Its path
/// free, it goes back there, its folders made again as needed (never `root`). The path taken by the same note (its
/// front-matter `id`), it's held beside it (`held_copy_name` at `at`, a second later while taken). Taken by any other
/// (another `id`, none, or a stand-in, which is never read: `is_stand_in`), it takes the first `<stem>-N` (N = 2, 3, …)
/// where neither `<stem>-N.md` nor `<stem>-N.assets` is, and its links to its pictures follow (`relink_text`). Its
/// pictures go back into its `.assets` folder (`<stem>-N.assets` when renamed), beside any there, one by one: a picture
/// whose name is taken stays in the entry (logged). Then the entry folder goes if nothing is left in it. A note still
/// in the cloud is never read: with its path taken, it's `InCloud`, and nothing changes. An entry or note that's gone
/// is `Gone`, and nothing changes. Once the note has moved, a picture that won't is logged and left in the entry.
pub fn restore(root: &Path, w: &Waiting, at: DateTime<FixedOffset>, is_stand_in: &dyn Fn(&Path) -> bool) -> Result<Restored, RestoreError> {
    if !w.rel.components().all(|c| matches!(c, Component::Normal(_))) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a path in the notes folder").into());
    }
    let from = w.entry.join(&w.rel);
    let missing = |e: io::Error| match e.kind() {
        io::ErrorKind::NotFound if is_stand_in(&from) => RestoreError::InCloud,
        io::ErrorKind::NotFound => RestoreError::Gone,
        _ => RestoreError::Io(e),
    };
    fs::symlink_metadata(&from).map_err(missing)?;
    let taken = |rel: &Path| {
        let abs = root.join(rel);
        fs::symlink_metadata(&abs).is_ok() || is_stand_in(&abs)
    };
    let stem = w.rel.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let assets = |stem: &str| w.rel.with_file_name(format!("{stem}.assets"));
    // Back where it was, its path free; taken meanwhile, as if it had been.
    if !taken(&w.rel) {
        if let Some(dir) = w.rel.parent() {
            make_dirs(root, dir)?;
        }
        if put(&from, &root.join(&w.rel)).map_err(missing)? {
            return Ok(finish(root, w, &assets(&stem), Restored::Back(w.rel.clone())));
        }
    }
    if is_stand_in(&from) {
        return Err(RestoreError::InCloud);
    }
    let id_at = |abs: &Path| fs::read(abs).ok().and_then(|b| front_matter_id(&String::from_utf8_lossy(&b)));
    let mine = front_matter_id(&String::from_utf8_lossy(&fs::read(&from).map_err(missing)?));
    let occupant = root.join(&w.rel);
    let theirs = if is_stand_in(&occupant) { None } else { id_at(&occupant) };
    if mine.is_some() && mine == theirs {
        for s in 0..TRIES {
            let held = crate::copies::held_copy_name(&w.rel, at + Duration::seconds(i64::from(s)));
            if taken(&held) {
                continue;
            }
            if put(&from, &root.join(&held)).map_err(missing)? {
                return Ok(finish(root, w, &assets(&stem), Restored::Held(held)));
            }
        }
    } else {
        let ext = w.rel.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_else(|| "md".into());
        for n in 2..TRIES {
            let new_stem = format!("{stem}-{n}");
            let rel = w.rel.with_file_name(format!("{new_stem}.{ext}"));
            if taken(&rel) || taken(&assets(&new_stem)) {
                continue;
            }
            if put(&from, &root.join(&rel)).map_err(missing)? {
                relink(&root.join(&rel), &format!("{stem}.assets"), &format!("{new_stem}.assets"));
                return Ok(finish(root, w, &assets(&new_stem), Restored::Renamed(rel)));
            }
        }
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, "no free name to restore the note to").into())
}

/// The note at `from` renamed to `to`, never over a file: false when `to` was taken meanwhile.
fn put(from: &Path, to: &Path) -> io::Result<bool> {
    match fsutil::rename_no_clobber(from, to) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(e),
    }
}

/// After the note moved: its pictures from the entry into `assets` (from the root), then what's left of the entry
/// tidied away.
fn finish(root: &Path, w: &Waiting, assets: &Path, r: Restored) -> Restored {
    let stem = w.rel.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let from = w.entry.join(w.rel.with_file_name(format!("{stem}.assets")));
    if fs::symlink_metadata(&from).is_ok() {
        put_pictures(root, &from, assets);
    }
    tidy(&w.entry, &w.rel);
    r
}

/// Every file under `from` into `to` (from the root, made as needed), one by one, never over a file: one whose name
/// is taken stays (logged). `from` goes once it's empty.
fn put_pictures(root: &Path, from: &Path, to: &Path) {
    if let Err(e) = make_dirs(root, to) {
        log::warn!("{} not made, its pictures stay in Recently Deleted: {e}", to.display());
        return;
    }
    let items = match fs::read_dir(from) {
        Ok(rd) => rd,
        Err(e) => {
            log::warn!("{} not listed, its pictures stay in Recently Deleted: {e}", from.display());
            return;
        }
    };
    for item in items.flatten() {
        let (src, rel) = (item.path(), to.join(item.file_name()));
        if item.file_type().is_ok_and(|t| t.is_dir()) {
            put_pictures(root, &src, &rel);
        } else if let Err(e) = fsutil::rename_no_clobber(&src, &root.join(&rel)) {
            log::warn!("{} stays in Recently Deleted: {e}", rel.display());
        }
    }
    let _ = fs::remove_dir(from);
}

/// The folders of `dir` (from `root`) made, each in the one before: `root` itself never is (a volume that went away
/// isn't made again on the startup disk).
fn make_dirs(root: &Path, dir: &Path) -> io::Result<()> {
    let mut at = root.to_path_buf();
    for c in dir.components() {
        at.push(c);
        match fs::create_dir(&at) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && at.is_dir() => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// The folders the note at `rel` sat in, inside `entry`, and the entry itself, each removed once it's empty: nothing
/// that holds a file is.
fn tidy(entry: &Path, rel: &Path) {
    let mut dir = entry.join(rel);
    while dir.pop() && dir.starts_with(entry) {
        if fs::remove_dir(&dir).is_err() {
            return;
        }
    }
}

/// The front-matter `id` of `text`, if it has one.
fn front_matter_id(text: &str) -> Option<String> {
    let id = crate::frontmatter::parse(text).ok()?.fm?.get_str("id")?;
    Some(id.trim().to_owned()).filter(|s| !s.is_empty())
}

/// The note at `abs`, its links into `from` pointing into `to` (`relink_text`), written whole (logged when it can't
/// be: the note is where it is, its links as they were).
fn relink(abs: &Path, from: &str, to: &str) {
    let text = match fs::read(abs) {
        Ok(b) => match String::from_utf8(b) {
            Ok(t) => t,
            Err(_) => return log::warn!("{} isn't UTF-8 text: its links to {from} are left", abs.display()),
        },
        Err(e) => return log::warn!("{} not read again: its links to {from} are left: {e}", abs.display()),
    };
    if let Some(new) = relink_text(&text, from, to) {
        if let Err(e) = fsutil::atomic_write(abs, new.as_bytes()) {
            log::warn!("{} not written: its links to {from} are left: {e}", abs.display());
        }
    }
}

/// `text` with each picture's link destination (`![…](…)`, `![[…]]`) in its body that starts `<from>/` starting
/// `<to>/` instead, as written; `None` when there's none. Nothing else changes: not the front matter, a mention in text
/// or code, or a destination written in another form (percent-encoded, a reference).
pub fn relink_text(text: &str, from: &str, to: &str) -> Option<String> {
    use pulldown_cmark::{Event, LinkType, Parser, Tag};
    let prefix = format!("{from}/");
    let at = crate::frontmatter::parse(text).map_or(0, |d| text.len() - d.body.len());
    let body = &text[at..];
    let mut cuts = Vec::new();
    for (ev, range) in Parser::new_ext(body, crate::md::options()).into_offset_iter() {
        let Event::Start(Tag::Image { link_type, dest_url, .. }) = ev else { continue };
        let dest = match link_type {
            LinkType::WikiLink { .. } => dest_url.to_string(),
            _ => crate::links::percent_decode(&dest_url),
        };
        if !dest.starts_with(&prefix) {
            continue;
        }
        let src = &body[range.clone()];
        let starts_dest = |i: usize| {
            let before = src[..i].trim_end();
            let before = before.strip_suffix('<').map_or(before, str::trim_end);
            before.ends_with("](") || (i == 3 && src.starts_with("![["))
        };
        if let Some((i, _)) = src.match_indices(&prefix).find(|(i, _)| starts_dest(*i)) {
            cuts.push(at + range.start + i);
        }
    }
    // In order, each once (an image in another's alt text could be found twice).
    cuts.sort_unstable();
    cuts.dedup();
    if cuts.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(text.len() + cuts.len() * (to.len().saturating_sub(from.len())));
    let mut pos = 0;
    for c in cuts {
        out.push_str(&text[pos..c]);
        out.push_str(to);
        pos = c + from.len();
    }
    out.push_str(&text[pos..]);
    Some(out)
}

fn expires(deleted_at: DateTime<Utc>, days: u32) -> DateTime<Utc> {
    deleted_at + Duration::days(i64::from(days))
}

/// The days a note has left, counting today as the last: a fresh delete at 30 days has 29, and the final 24 hours
/// have 0 (the caller says "Goes today"). 0 once past.
pub fn days_left(deleted_at: DateTime<Utc>, now: DateTime<Utc>, days: u32) -> u32 {
    let end = expires(deleted_at, days);
    if now >= end {
        return 0;
    }
    // Whole days still ahead, rounded up, less the one that is the last day.
    ((end - now).num_seconds().max(0) as u64).div_ceil(86_400).saturating_sub(1) as u32
}

/// Whether the note's time is up: `deleted_at` plus `days` × 24 h is at or before `now`.
pub fn due(deleted_at: DateTime<Utc>, now: DateTime<Utc>, days: u32) -> bool {
    now >= expires(deleted_at, days)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{FixedOffset, TimeZone};
    use std::fs;

    fn t(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    fn w(root: &Path, rel: &str, text: &str) {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }

    fn setup() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().to_path_buf();
        let hidden = root.join(".notrino");
        fs::create_dir_all(&hidden).unwrap();
        (d, root, hidden)
    }

    #[test]
    fn entry_names_round_trip() {
        let at = Utc.with_ymd_and_hms(2026, 11, 30, 9, 41, 12).unwrap();
        assert_eq!(entry_name(at, "k3f9qa"), "2026-11-30T094112Z-k3f9qa");
        assert_eq!(parse_entry_name(&entry_name(at, "k3f9qa")), Some(at));
        for bad in ["2026-11-30T094112Z-k3f9qa 2", "x", ".DS_Store", "2026-11-30T094112Z-K3F9QA", "2026-11-30T094112Z-k3f9q", "2026-11-30T094112Z-k3f9qab", "2026-13-30T094112Z-k3f9qa", "2026-11-30T094112Z_k3f9qa", "2026-11-30T094112Z-k3f9é"] {
            assert_eq!(parse_entry_name(bad), None, "{bad}");
        }
    }

    #[test]
    fn move_in_lays_out_the_note_and_its_folder() {
        let (_d, root, hidden) = setup();
        w(&root, "2026/11/29/0941-trip.md", "trip");
        w(&root, "2026/11/29/0941-trip.assets/a.png", "png");
        let at = t("2026-11-30T09:41:12Z");
        let e = move_in(&root, &hidden, Path::new("2026/11/29/0941-trip.md"), &Pictures::Folder, at).unwrap();
        assert!(e.starts_with(trash_dir(&hidden)));
        assert_eq!(parse_entry_name(e.file_name().unwrap().to_str().unwrap()), Some(at));
        assert_eq!(fs::read_to_string(e.join("2026/11/29/0941-trip.md")).unwrap(), "trip");
        assert!(e.join("2026/11/29/0941-trip.assets/a.png").exists());
        assert!(!root.join("2026/11/29/0941-trip.md").exists());
        assert!(!root.join("2026/11/29/0941-trip.assets").exists());
    }

    #[test]
    fn move_in_moves_only_the_listed_pictures() {
        let (_d, root, hidden) = setup();
        w(&root, "n.md", "n");
        w(&root, "n.assets/a.png", "a");
        w(&root, "n.assets/b.png", "b");
        let e = move_in(&root, &hidden, Path::new("n.md"), &Pictures::Files(vec![PathBuf::from("n.assets/a.png")]), t("2026-11-30T09:41:12Z")).unwrap();
        assert!(e.join("n.md").exists());
        assert!(e.join("n.assets/a.png").exists());
        assert!(!root.join("n.assets/a.png").exists());
        assert!(root.join("n.assets/b.png").exists());
        assert!(!e.join("n.assets/b.png").exists());
    }

    #[test]
    fn move_in_a_missing_picture_is_left_and_the_note_still_moves() {
        let (_d, root, hidden) = setup();
        w(&root, "n.md", "n");
        let e = move_in(&root, &hidden, Path::new("n.md"), &Pictures::Files(vec![PathBuf::from("n.assets/gone.png")]), t("2026-11-30T09:41:12Z")).unwrap();
        assert!(e.join("n.md").exists());
    }

    #[test]
    fn move_in_a_missing_note_is_not_found_and_leaves_no_entry() {
        let (_d, root, hidden) = setup();
        let err = move_in(&root, &hidden, Path::new("2026/11/29/nope.md"), &Pictures::None, t("2026-11-30T09:41:12Z")).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert_eq!(entries(&hidden).unwrap(), vec![]);
        assert_eq!(fs::read_dir(trash_dir(&hidden)).map(|r| r.count()).unwrap_or(0), 0);
    }

    #[test]
    fn one_path_deleted_twice_is_two_entries() {
        let (_d, root, hidden) = setup();
        let at = t("2026-11-30T09:41:12Z");
        for text in ["one", "two"] {
            w(&root, "a/n.md", text);
            move_in(&root, &hidden, Path::new("a/n.md"), &Pictures::None, at).unwrap();
        }
        let l = list(&hidden).unwrap();
        assert_eq!(l.len(), 2);
        assert_ne!(l[0].entry, l[1].entry);
        assert!(l.iter().all(|x| x.rel == Path::new("a/n.md") && x.deleted_at == at));
    }

    #[test]
    fn list_is_newest_first_and_finds_two_notes_in_one_entry() {
        let (_d, root, hidden) = setup();
        let tr = trash_dir(&hidden);
        let old = tr.join("2026-11-01T000000Z-aaaaaa");
        let new = tr.join("2026-11-20T000000Z-bbbbbb");
        w(&old, "z.md", "z");
        w(&new, "b/two.md", "2");
        w(&new, "a/one.md", "1");
        w(&new, "a/one.assets/p.png", "png");
        let _ = &root;
        let l = list(&hidden).unwrap();
        let got: Vec<(PathBuf, PathBuf)> = l.iter().map(|x| (x.entry.clone(), x.rel.clone())).collect();
        assert_eq!(got, vec![(new.clone(), PathBuf::from("a/one.md")), (new, PathBuf::from("b/two.md")), (old, PathBuf::from("z.md"))]);
        assert_eq!(list(&root.join("nowhere")).unwrap().len(), 0);
    }

    /// A note's pictures folder (`<stem>.assets` beside its `<stem>.md`) is never looked in: a `.md` attached there, at
    /// any depth, isn't a waiting note.
    #[test]
    fn list_never_looks_in_a_pictures_folder() {
        let (_d, _root, hidden) = setup();
        let e = trash_dir(&hidden).join("2026-11-30T094112Z-k3f9qa");
        w(&e, "a/n.md", "n");
        w(&e, "a/n.assets/readme.md", "attached");
        w(&e, "a/n.assets/more/deep.md", "attached");
        w(&e, "a/n.assets/p.png", "png");
        let got: Vec<PathBuf> = list(&hidden).unwrap().into_iter().map(|x| x.rel).collect();
        assert_eq!(got, vec![PathBuf::from("a/n.md")]);
    }

    /// A `.assets` folder with no `<stem>.md` beside it, in the same folder of the entry, is looked in as any other: a
    /// note deleted from inside another note's pictures folder is listed. A `<stem>.md` elsewhere, or a folder of
    /// that name, isn't its note.
    #[test]
    fn list_finds_a_note_in_a_folder_named_assets() {
        let (_d, _root, hidden) = setup();
        let one = trash_dir(&hidden).join("2026-11-30T094112Z-aaaaaa");
        w(&one, "x/foo.assets/bar.md", "bar");
        let two = trash_dir(&hidden).join("2026-11-29T094112Z-bbbbbb");
        w(&two, "foo.md", "foo, not beside it");
        w(&two, "y/foo.assets/bar.md", "bar");
        w(&two, "y/baz.md/x.png", "a folder named baz.md");
        w(&two, "y/baz.assets/qux.md", "qux");
        let got: Vec<(PathBuf, PathBuf)> = list(&hidden).unwrap().into_iter().map(|x| (x.entry, x.rel)).collect();
        let want = [(&one, "x/foo.assets/bar.md"), (&two, "foo.md"), (&two, "y/baz.assets/qux.md"), (&two, "y/foo.assets/bar.md")];
        assert_eq!(got, want.map(|(e, r)| (e.clone(), PathBuf::from(r))));
    }

    #[test]
    fn odd_names_in_the_trash_folder_are_left_alone() {
        let (_d, _root, hidden) = setup();
        let tr = trash_dir(&hidden);
        w(&tr, ".DS_Store", "x");
        w(&tr, "x/n.md", "x");
        w(&tr, "2026-11-30T094112Z-k3f9qa 2/n.md", "copy");
        let good = tr.join("2026-11-30T094112Z-k3f9qa");
        w(&good, "n.md", "n");
        let l = list(&hidden).unwrap();
        assert_eq!(l.len(), 1);
        assert_eq!(l[0].entry, good);
        assert_eq!(entries(&hidden).unwrap(), vec![(good, t("2026-11-30T09:41:12Z"))]);
    }

    const TRIP: &str = "2026/11/29/0941-trip.md";
    const TRIP_ID: &str = "01JD5Q2Z3N4X6Y7W8V9T0S1R2Q";
    const OTHER_ID: &str = "01JD5Q2Z3N4X6Y7W8V9T0S1R2R";

    /// A note with front-matter `id`, its body `body`.
    fn note(id: &str, body: &str) -> String {
        format!("---\nid: {id}\ncreated: 2026-11-29T09:41:00+01:00\n---\n{body}")
    }

    /// When a restore runs: 10:00 on Nov 30, 2026, an hour east of UTC.
    fn now() -> DateTime<FixedOffset> {
        FixedOffset::east_opt(3600).unwrap().with_ymd_and_hms(2026, 11, 30, 10, 0, 0).unwrap()
    }

    fn never_in_cloud(_: &Path) -> bool {
        false
    }

    /// Deletes the note at `rel` (written with `text` first) and its whole `.assets` folder into a new entry.
    fn deleted(root: &Path, hidden: &Path, rel: &str, text: &str) -> Waiting {
        w(root, rel, text);
        let e = move_in(root, hidden, Path::new(rel), &Pictures::Folder, t("2026-11-30T09:41:12Z")).unwrap();
        list(hidden).unwrap().into_iter().find(|x| x.entry == e).unwrap()
    }

    /// The files under `dir`, as slash paths from it, sorted.
    fn files(dir: &Path) -> Vec<String> {
        let mut out = Vec::new();
        let mut todo = vec![dir.to_path_buf()];
        while let Some(d) = todo.pop() {
            for item in fs::read_dir(&d).into_iter().flatten().flatten() {
                if item.file_type().unwrap().is_dir() {
                    todo.push(item.path());
                } else {
                    out.push(item.path().strip_prefix(dir).unwrap().to_string_lossy().replace('\\', "/"));
                }
            }
        }
        out.sort();
        out
    }

    /// The path free: the note goes back to it, its pictures into its `.assets` folder, and the emptied entry goes.
    #[test]
    fn restore_puts_the_note_and_its_pictures_back() {
        let (_d, root, hidden) = setup();
        w(&root, "2026/11/29/0941-trip.assets/a.png", "png");
        w(&root, "2026/11/29/keep.md", "keeps the day folder");
        let text = note(TRIP_ID, "Trip notes\n![](0941-trip.assets/a.png)\n");
        let wt = deleted(&root, &hidden, TRIP, &text);
        assert!(!root.join("2026/11/29/0941-trip.assets").exists());
        let r = restore(&root, &wt, now(), &never_in_cloud).unwrap();
        assert_eq!(r, Restored::Back(PathBuf::from(TRIP)));
        assert_eq!(fs::read_to_string(root.join(TRIP)).unwrap(), text, "as it was: nothing rewritten");
        assert_eq!(fs::read_to_string(root.join("2026/11/29/0941-trip.assets/a.png")).unwrap(), "png");
        assert!(!wt.entry.exists(), "the entry folder, emptied, goes");
        assert!(trash_dir(&hidden).exists(), "the trash folder stays");
        assert_eq!(list(&hidden).unwrap(), vec![]);
    }

    /// A delete that kept a picture another note shows: the folder stayed with it. The moved one goes back beside it,
    /// and nothing is written over: a picture whose name is taken by then stays in the entry, which stays.
    #[test]
    fn restore_puts_pictures_back_beside_the_kept_ones() {
        let (_d, root, hidden) = setup();
        w(&root, "n.md", &note(TRIP_ID, "![](n.assets/a.png)\n![](n.assets/b.png)\n"));
        w(&root, "n.assets/a.png", "a kept");
        w(&root, "n.assets/b.png", "b");
        let files_going = Pictures::Files(vec![PathBuf::from("n.assets/b.png")]);
        let e = move_in(&root, &hidden, Path::new("n.md"), &files_going, t("2026-11-30T09:41:12Z")).unwrap();
        w(&e, "n.assets/a.png", "a in the entry");
        let wt = list(&hidden).unwrap().remove(0);
        let r = restore(&root, &wt, now(), &never_in_cloud).unwrap();
        assert_eq!(r, Restored::Back(PathBuf::from("n.md")));
        assert_eq!(fs::read_to_string(root.join("n.assets/a.png")).unwrap(), "a kept", "never written over");
        assert_eq!(fs::read_to_string(root.join("n.assets/b.png")).unwrap(), "b", "back beside it");
        assert_eq!(fs::read_to_string(e.join("n.assets/a.png")).unwrap(), "a in the entry", "its name taken: it stays");
        assert_eq!(files(&e), ["n.assets/a.png"]);
    }

    /// A note deleted from inside another note's pictures folder (`x/foo.assets/bar.md`, `x/foo.md` staying) goes back
    /// to its path, beside the pictures there, and the emptied entry goes.
    #[test]
    fn restore_puts_back_a_note_from_a_folder_named_assets() {
        let (_d, root, hidden) = setup();
        w(&root, "x/foo.md", "foo");
        w(&root, "x/foo.assets/p.png", "png");
        let wt = deleted(&root, &hidden, "x/foo.assets/bar.md", "bar\n");
        assert_eq!(wt.rel, Path::new("x/foo.assets/bar.md"));
        assert!(!root.join("x/foo.assets/bar.md").exists());
        let r = restore(&root, &wt, now(), &never_in_cloud).unwrap();
        assert_eq!(r, Restored::Back(PathBuf::from("x/foo.assets/bar.md")));
        assert_eq!(fs::read_to_string(root.join("x/foo.assets/bar.md")).unwrap(), "bar\n");
        assert_eq!(files(&root.join("x")), ["foo.assets/bar.md", "foo.assets/p.png", "foo.md"]);
        assert!(!wt.entry.exists(), "the entry folder, emptied, goes");
        assert_eq!(list(&hidden).unwrap(), vec![]);
    }

    /// The note's day folder went meanwhile (emptied by its delete): the restore makes it again.
    #[test]
    fn restore_makes_a_missing_day_folder() {
        let (_d, root, hidden) = setup();
        w(&root, "2026/11/29/0941-trip.assets/a.png", "png");
        let wt = deleted(&root, &hidden, TRIP, &note(TRIP_ID, "Trip notes\n"));
        fs::remove_dir_all(root.join("2026")).unwrap();
        assert_eq!(restore(&root, &wt, now(), &never_in_cloud).unwrap(), Restored::Back(PathBuf::from(TRIP)));
        assert!(root.join(TRIP).is_file());
        assert_eq!(fs::read_to_string(root.join("2026/11/29/0941-trip.assets/a.png")).unwrap(), "png");
    }

    /// The same note (its `id`) is at the path again: the restored one is held beside it, as a copy that waits for a
    /// choice, a second later while that name is taken. The note at the path is left as it was; the pictures go back.
    #[test]
    fn restore_onto_the_same_note_holds_a_copy() {
        let (_d, root, hidden) = setup();
        w(&root, "2026/11/29/0941-trip.assets/a.png", "png");
        let text = note(TRIP_ID, "Trip notes\nday one\n");
        let wt = deleted(&root, &hidden, TRIP, &text);
        let there = note(TRIP_ID, "Trip notes\nday two\n");
        w(&root, TRIP, &there);
        let first = crate::copies::held_copy_name(Path::new(TRIP), now());
        w(&root, first.to_str().unwrap(), "a held copy already");
        let r = restore(&root, &wt, now(), &never_in_cloud).unwrap();
        let held = crate::copies::held_copy_name(Path::new(TRIP), now() + Duration::seconds(1));
        assert_eq!(r, Restored::Held(held.clone()));
        assert!(held.to_str().unwrap().ends_with(" (notrino conflict 2026-11-30 100001).md"), "{}", held.display());
        assert_eq!(fs::read_to_string(root.join(&held)).unwrap(), text);
        assert_eq!(fs::read_to_string(root.join(TRIP)).unwrap(), there, "byte for byte");
        assert_eq!(fs::read_to_string(root.join(&first)).unwrap(), "a held copy already");
        assert_eq!(fs::read_to_string(root.join("2026/11/29/0941-trip.assets/a.png")).unwrap(), "png");
        assert!(!wt.entry.exists());
    }

    /// Another note (another `id`) is at the path: the restored one takes the first free `<stem>-N` (neither its note
    /// nor its folder there), its pictures go to that `-N.assets`, and its links to them follow; nothing else in its
    /// text changes.
    #[test]
    fn restore_onto_a_different_note_takes_a_free_name() {
        let (_d, root, hidden) = setup();
        w(&root, "2026/11/29/0941-trip.assets/a.png", "png");
        let body = "Trip notes\n![](0941-trip.assets/a.png)\n![[0941-trip.assets/a.png]]\n`0941-trip.assets/a.png` in code\n";
        let wt = deleted(&root, &hidden, TRIP, &note(TRIP_ID, body));
        let there = note(OTHER_ID, "Another trip\n");
        w(&root, TRIP, &there);
        w(&root, "2026/11/29/0941-trip-2.assets/x.png", "a folder of that name");
        let r = restore(&root, &wt, now(), &never_in_cloud).unwrap();
        assert_eq!(r, Restored::Renamed(PathBuf::from("2026/11/29/0941-trip-3.md")));
        let got = fs::read_to_string(root.join("2026/11/29/0941-trip-3.md")).unwrap();
        let want = "Trip notes\n![](0941-trip-3.assets/a.png)\n![[0941-trip-3.assets/a.png]]\n`0941-trip.assets/a.png` in code\n";
        assert_eq!(got, note(TRIP_ID, want));
        assert_eq!(fs::read_to_string(root.join("2026/11/29/0941-trip-3.assets/a.png")).unwrap(), "png");
        assert_eq!(fs::read_to_string(root.join(TRIP)).unwrap(), there);
        assert!(!root.join("2026/11/29/0941-trip.assets").exists());
        assert!(!wt.entry.exists());
    }

    /// The note at the path is still in the cloud: it's never read (it has the same `id`, but that isn't known), so
    /// the restored one takes a free name.
    #[test]
    fn restore_onto_a_stand_in_takes_a_free_name() {
        let (_d, root, hidden) = setup();
        let wt = deleted(&root, &hidden, TRIP, &note(TRIP_ID, "Trip notes\n"));
        w(&root, TRIP, &note(TRIP_ID, "Trip notes, in the cloud\n"));
        let occupant = root.join(TRIP);
        let in_cloud = |p: &Path| p == occupant;
        let r = restore(&root, &wt, now(), &in_cloud).unwrap();
        assert_eq!(r, Restored::Renamed(PathBuf::from("2026/11/29/0941-trip-2.md")), "had it been read: Held");
    }

    /// One path deleted twice (a note made again with its name, then deleted too): restoring one, then the other,
    /// keeps both.
    #[test]
    fn restoring_both_copies_of_one_path_keeps_both() {
        let (_d, root, hidden) = setup();
        let one = deleted(&root, &hidden, TRIP, &note(TRIP_ID, "one\n"));
        let two = deleted(&root, &hidden, TRIP, &note(OTHER_ID, "two\n"));
        assert_eq!(restore(&root, &one, now(), &never_in_cloud).unwrap(), Restored::Back(PathBuf::from(TRIP)));
        let r = restore(&root, &two, now(), &never_in_cloud).unwrap();
        assert_eq!(r, Restored::Renamed(PathBuf::from("2026/11/29/0941-trip-2.md")));
        assert_eq!(fs::read_to_string(root.join(TRIP)).unwrap(), note(TRIP_ID, "one\n"));
        assert_eq!(fs::read_to_string(root.join("2026/11/29/0941-trip-2.md")).unwrap(), note(OTHER_ID, "two\n"));
        assert_eq!(list(&hidden).unwrap(), vec![]);
    }

    /// An entry that's gone (another Mac cleared it out), or whose note is: `Gone`, and nothing changes.
    #[test]
    fn restore_of_a_gone_entry_changes_nothing() {
        let (_d, root, hidden) = setup();
        let wt = deleted(&root, &hidden, TRIP, &note(TRIP_ID, "Trip notes\n"));
        let mut gone = wt.clone();
        gone.rel = PathBuf::from("2026/11/29/nope.md");
        assert!(matches!(restore(&root, &gone, now(), &never_in_cloud), Err(RestoreError::Gone)));
        assert_eq!(files(&wt.entry), [TRIP]);
        fs::remove_dir_all(&wt.entry).unwrap();
        let before = files(&root);
        assert!(matches!(restore(&root, &wt, now(), &never_in_cloud), Err(RestoreError::Gone)));
        assert_eq!(files(&root), before);
        assert!(!root.join(TRIP).exists());
    }

    /// The waiting note is still in the cloud: with its path taken, which way to go can't be known without reading it,
    /// so it waits (`InCloud`) and nothing moves. With its path free, it goes back by a rename, unread. (Its file can't
    /// be read at all here.)
    #[cfg(unix)]
    #[test]
    fn restore_of_a_note_in_the_cloud_onto_a_taken_path_waits() {
        use std::os::unix::fs::PermissionsExt;
        let (_d, root, hidden) = setup();
        let wt = deleted(&root, &hidden, TRIP, &note(TRIP_ID, "Trip notes\n"));
        let waiting = wt.entry.join(&wt.rel);
        fs::set_permissions(&waiting, fs::Permissions::from_mode(0o000)).unwrap();
        let in_cloud = |p: &Path| p == waiting;
        w(&root, TRIP, &note(OTHER_ID, "there\n"));
        let before = files(&root);
        assert!(matches!(restore(&root, &wt, now(), &in_cloud), Err(RestoreError::InCloud)));
        assert_eq!(files(&root), before, "nothing moved");
        assert_eq!(files(&wt.entry), [TRIP]);
        fs::remove_file(root.join(TRIP)).unwrap();
        assert_eq!(restore(&root, &wt, now(), &in_cloud).unwrap(), Restored::Back(PathBuf::from(TRIP)));
        assert!(fs::symlink_metadata(root.join(TRIP)).unwrap().is_file());
        fs::set_permissions(root.join(TRIP), fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(fs::read_to_string(root.join(TRIP)).unwrap(), note(TRIP_ID, "Trip notes\n"));
    }

    /// Only link destinations change, and only those that start `<from>/`: not a mention in text or code, not front
    /// matter, not a link elsewhere. `<…>` destinations and embeds with a size change too.
    #[test]
    fn relinking_touches_only_link_destinations() {
        let text = "---\nattachments:\n  - file: n.assets/a.png\n---\nsee n.assets/a.png\n![n.assets/a.png](n.assets/a.png)\n\
                    ![](<n.assets/a b.png>)\n![[n.assets/c.png|300]]\n![](other.assets/a.png)\n```\n![](n.assets/a.png)\n```\n";
        let want = "---\nattachments:\n  - file: n.assets/a.png\n---\nsee n.assets/a.png\n![n.assets/a.png](n-2.assets/a.png)\n\
                    ![](<n-2.assets/a b.png>)\n![[n-2.assets/c.png|300]]\n![](other.assets/a.png)\n```\n![](n.assets/a.png)\n```\n";
        assert_eq!(relink_text(text, "n.assets", "n-2.assets").as_deref(), Some(want));
        assert_eq!(relink_text("no pictures\n", "n.assets", "n-2.assets"), None);
    }

    #[test]
    fn days_left_counts_whole_days() {
        let at = t("2026-11-01T00:00:00Z");
        let h = chrono::Duration::hours;
        assert_eq!(days_left(at, at, 30), 29);
        assert_eq!(days_left(at, at + h(23), 30), 29);
        assert_eq!(days_left(at, at + h(24), 30), 28);
        assert_eq!(days_left(at, at + h(24 * 29 + 23), 30), 0);
        assert_eq!(days_left(at, at + h(24 * 30), 30), 0);
        assert_eq!(days_left(at, at + h(24 * 40), 30), 0);
        assert_eq!(days_left(at, at, 1), 0);
        assert!(!due(at, at + h(24 * 29 + 23), 30));
        assert!(due(at, at + h(24 * 30), 30));
        assert!(due(at, at, 0));
    }
}
