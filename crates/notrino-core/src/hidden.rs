//! The notes folder's hidden folder, `.notrino`: each computer's id file for the folder and the folder checks' probe
//! files (older versions kept the drafts there too; the app moves them to its data folder). Older versions used `.jot`;
//! `prepare` moves it over at launch.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use chrono::{DateTime, FixedOffset};

use crate::drafts;
use crate::fsutil::{clear_temp_leftovers, is_temp_leftover, LEFTOVER_MIN_AGE};

/// The hidden folder's name in the notes folder.
pub const DIR: &str = ".notrino";
/// The name older versions used.
pub const LEGACY_DIR: &str = ".jot";
/// The prefix of `folder::check`'s probe file (`.write-check-<pid>`).
pub const WRITE_PROBE: &str = ".write-check";
/// The file older versions kept in the hidden folder in use to name the notes folder. It is only read, once, as the
/// starting id of a computer's own file (`folder_id_name`, `fsutil::RootGuard::mark`).
pub const FOLDER_ID: &str = "folder-id";

/// The name of this computer's id file for the notes folder, in the hidden folder in use: `folder-id-<ULID>`.
pub fn folder_id_name(computer: ulid::Ulid) -> String {
    format!("{FOLDER_ID}-{computer}")
}

/// The index files older versions kept in the hidden folder; the index now lives in the cache.
const LEGACY_INDEX_FILES: [&str; 4] = ["index.sqlite", "index.sqlite-wal", "index.sqlite-shm", "index.sqlite-journal"];

/// Finder's view settings for a folder: never anyone's data.
const DS_STORE: &str = ".DS_Store";

/// The hidden folder to use in the notes folder `root`: `root/.notrino`, or `root/.jot` when `.notrino` can't be made
/// and `.jot` is there (a read-only top level). The `Err` is only for neither being usable.
///
/// A `.jot` folder (or a link to one) moves over. With nothing at `.notrino` it is renamed whole, and a link moves as a
/// link. Otherwise its drafts move into `.notrino` (`drafts::move_all`, which never doubles a draft on a rerun), and it
/// is removed once it holds nothing but what `dispose` clears. Anything else in it (another app's file, a draft a sync
/// client is still bringing in, a draft that couldn't be moved) keeps it, and the next launch tries again. Then, with
/// or without a `.jot`, the old index files go from `.notrino`, and temp files a crash left at least `LEFTOVER_MIN_AGE`
/// ago go from the folder used and its draft folders. What can't be moved or removed is said on stderr.
pub fn prepare(root: &Path, now: DateTime<FixedOffset>) -> io::Result<PathBuf> {
    let (new, old) = (root.join(DIR), root.join(LEGACY_DIR));
    if fs::metadata(&old).is_ok_and(|m| m.is_dir()) {
        let free = fs::symlink_metadata(&new).is_err_and(|e| e.kind() == io::ErrorKind::NotFound);
        if !(free && fs::rename(&old, &new).is_ok()) {
            if let Err(e) = fs::create_dir_all(&new) {
                log::warn!("{} kept in use: {e}", old.display());
                return Ok(old);
            }
            // A `.notrino` that is a link to the `.jot`: one folder, nothing to move (and removing an emptied `.jot`
            // would leave the link dangling).
            if !drafts::one_entry(&old, &new) {
                merge(&old, &new, now);
            }
        }
    } else {
        fs::create_dir_all(&new)?;
    }
    // Every launch, not only with a `.jot`: a crash right after the whole-folder rename leaves them with no `.jot`.
    for name in LEGACY_INDEX_FILES {
        let _ = fs::remove_file(new.join(name));
    }
    tidy(&new);
    Ok(new)
}

/// Moves the drafts in `old` into `new`, then removes `old` if nothing but what `dispose` clears is left in it.
fn merge(old: &Path, new: &Path, now: DateTime<FixedOffset>) {
    // What moved stays moved; the next launch moves the rest.
    if let Err(e) = drafts::move_all(old, new, now) {
        log::warn!("drafts not all moved from {} yet: {e}", old.display());
    }
    if let Err(e) = dispose(old) {
        if fs::symlink_metadata(old).is_ok() {
            log::warn!("{} kept: {}", old.display(), why_kept(old, &e));
        }
    }
}

/// Clears from the legacy folder `old` only what no one needs, then removes the folders that are left empty. In `old`:
/// the index files and the folder's id file (`FOLDER_ID`: the folder in use gets its own) at any age, `.DS_Store`, and
/// temp files and probe files (`WRITE_PROBE`'s and `move_all`'s) last modified at least `LEFTOVER_MIN_AGE` ago. In `old/drafts`: `.DS_Store`. In each `old/drafts/<id>/`: `.DS_Store` and
/// such old temp files. Then each draft folder, `old/drafts` and `old` go through `fs::remove_dir`, which leaves a folder
/// that still holds something, and a link. The result is `old`'s removal.
fn dispose(old: &Path) -> io::Result<()> {
    let write_probe = format!("{WRITE_PROBE}-");
    remove_files(old, |name, aged| {
        LEGACY_INDEX_FILES.contains(&name)
            || name == FOLDER_ID
            || name == DS_STORE
            || (aged && (is_temp_leftover(name) || name.starts_with(&write_probe) || name.starts_with(drafts::PROBE)))
    });
    let dismissed = old.join("drafts");
    remove_files(&dismissed, |name, _| name == DS_STORE);
    for folder in subfolders(&dismissed) {
        remove_files(&folder, |name, aged| name == DS_STORE || (aged && is_temp_leftover(name)));
        let _ = fs::remove_dir(&folder);
    }
    let _ = fs::remove_dir(&dismissed);
    fs::remove_dir(old)
}

/// Removes the regular files directly in `dir` (links are not followed) that `pick(name, aged)` picks, `aged` saying
/// the file was last modified at least `LEFTOVER_MIN_AGE` ago (a future time counts as young). Errors are skipped.
fn remove_files(dir: &Path, pick: impl Fn(&str, bool) -> bool) {
    let now = SystemTime::now();
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        if !e.file_type().is_ok_and(|k| k.is_file()) {
            continue;
        }
        let aged = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| now.duration_since(t).ok()).is_some_and(|age| age >= LEFTOVER_MIN_AGE);
        if pick(&e.file_name().to_string_lossy(), aged) {
            let _ = fs::remove_file(e.path());
        }
    }
}

/// The folders directly in `dir` (links are not followed); none when it can't be read.
fn subfolders(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = fs::read_dir(dir) else { return Vec::new() };
    rd.flatten().filter(|e| e.file_type().is_ok_and(|k| k.is_dir())).map(|e| e.path()).collect()
}

/// Why the legacy folder `old` stays, for stderr: it is a link, or up to three of the names in it, or, with no names to
/// give, `e`, the error its removal gave.
fn why_kept(old: &Path, e: &io::Error) -> String {
    if fs::symlink_metadata(old).is_ok_and(|m| m.is_symlink()) {
        return "it is a link".into();
    }
    let mut names: Vec<String> = fs::read_dir(old).map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect()).unwrap_or_default();
    if names.is_empty() {
        return format!("it can't be removed: {e}");
    }
    names.sort();
    let more = if names.len() > 3 { ", ..." } else { "" };
    names.truncate(3);
    format!("it still holds {}{more}", names.join(", "))
}

/// Clears the temp files a crash left at least `LEFTOVER_MIN_AGE` ago from `hidden` and each of its draft folders.
fn tidy(hidden: &Path) {
    clear_temp_leftovers(hidden, LEFTOVER_MIN_AGE);
    for folder in subfolders(&hidden.join("drafts")) {
        clear_temp_leftovers(&folder, LEFTOVER_MIN_AGE);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::drafts::{DraftMode, Drafts};
    use std::fs;
    use std::time::{Duration, SystemTime};

    /// A fixed time plus `n` seconds.
    fn at(n: i64) -> DateTime<FixedOffset> {
        DateTime::parse_from_rfc3339("2026-11-08T10:00:00Z").unwrap() + chrono::Duration::seconds(n)
    }

    fn d(hidden: &Path) -> Drafts {
        Drafts::new(hidden, 10, 7)
    }

    /// The dismissed drafts' texts in `hidden`, trimmed and sorted.
    fn texts(hidden: &Path) -> Vec<String> {
        let mut t: Vec<String> = d(hidden).list().unwrap().into_iter().map(|x| x.text.trim().to_string()).collect();
        t.sort();
        t
    }

    /// The current draft's text in `hidden`, trimmed, if it has one.
    fn current(hidden: &Path) -> Option<String> {
        let raw = fs::read_to_string(hidden.join("draft.md")).ok()?;
        Some(crate::frontmatter::parse(&raw).unwrap().body.trim().to_string())
    }

    /// The names in folder `dir`, sorted.
    fn names(dir: &Path) -> Vec<String> {
        let mut n: Vec<String> = fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        n.sort();
        n
    }

    /// Every path under `dir` (links not followed), sorted, with each file's bytes.
    fn tree(dir: &Path) -> Vec<(std::path::PathBuf, Vec<u8>)> {
        let mut out = Vec::new();
        for e in fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            let m = fs::symlink_metadata(&p).unwrap();
            if m.is_dir() {
                out.push((p.clone(), Vec::new()));
                out.extend(tree(&p));
            } else {
                out.push((p.clone(), if m.is_file() { fs::read(&p).unwrap() } else { Vec::new() }));
            }
        }
        out.sort();
        out
    }

    /// Makes the file `p`, last modified `secs` ago.
    fn aged(p: &Path, secs: u64) {
        let f = fs::File::create(p).unwrap();
        f.set_modified(SystemTime::now() - Duration::from_secs(secs)).unwrap();
    }

    #[test]
    fn the_names() {
        assert_eq!((DIR, LEGACY_DIR, WRITE_PROBE, FOLDER_ID), (".notrino", ".jot", ".write-check", "folder-id"));
    }

    #[test]
    fn a_new_folder_gets_a_notrino_folder() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        assert_eq!(prepare(root, at(9)).unwrap(), root.join(DIR));
        assert!(root.join(DIR).is_dir());
        assert!(!root.join(LEGACY_DIR).exists());
        assert_eq!(prepare(root, at(9)).unwrap(), root.join(DIR), "again: the same");
    }

    #[test]
    fn a_jot_folder_alone_is_renamed_whole() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let (new, old) = (root.join(DIR), root.join(LEGACY_DIR));
        d(&old).save_current("typing", None, DraftMode::New, None).unwrap();
        d(&old).push("kept", None, DraftMode::New, None, Some(b"png"), &[], at(1)).unwrap();
        fs::write(old.join("index.sqlite"), "db").unwrap();
        fs::write(old.join("config.toml"), "unknown = 1").unwrap();
        assert_eq!(prepare(root, at(9)).unwrap(), new);
        assert!(!old.exists());
        assert_eq!(current(&new).as_deref(), Some("typing"));
        assert_eq!(texts(&new), ["kept"]);
        assert!(d(&new).list().unwrap()[0].has_screenshot);
        assert_eq!(fs::read_to_string(new.join("config.toml")).unwrap(), "unknown = 1");
        assert!(!new.join("index.sqlite").exists());
    }

    #[test]
    fn both_folders_merge_and_the_emptied_jot_goes() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let (new, old) = (root.join(DIR), root.join(LEGACY_DIR));
        d(&new).save_current("new", None, DraftMode::New, None).unwrap();
        d(&old).save_current("old", None, DraftMode::New, None).unwrap();
        d(&old).push("kept", None, DraftMode::New, None, None, &[], at(1)).unwrap();
        for f in ["index.sqlite", "index.sqlite-wal", ".DS_Store", FOLDER_ID] {
            fs::write(old.join(f), "x").unwrap();
        }
        for f in [".draft.md.1.1.jot-tmp", ".write-check-1"] {
            aged(&old.join(f), 7200);
        }
        assert_eq!(prepare(root, at(9)).unwrap(), new);
        assert!(!old.exists(), "{:?}", tree(&old));
        assert_eq!(current(&new).as_deref(), Some("new"));
        assert_eq!(texts(&new), ["kept", "old"]);
    }

    #[test]
    fn a_jot_that_still_holds_something_unknown_is_kept() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let (new, old) = (root.join(DIR), root.join(LEGACY_DIR));
        fs::create_dir(&new).unwrap();
        d(&old).push("kept", None, DraftMode::New, None, None, &[], at(1)).unwrap();
        fs::write(old.join("bench-trigger"), "{}").unwrap();
        // A sync client mid-download: the screenshot is there, its draft.md not yet.
        let partial = old.join("drafts").join(ulid::Ulid::new().to_string());
        fs::create_dir_all(&partial).unwrap();
        fs::write(partial.join("screen.png"), "png").unwrap();
        aged(&old.join(".x.jot-tmp"), 0);
        assert_eq!(prepare(root, at(9)).unwrap(), new);
        assert_eq!(texts(&new), ["kept"]);
        assert_eq!(names(&old), [".x.jot-tmp", "bench-trigger", "drafts"]);
        assert_eq!(names(&old.join("drafts")), [partial.file_name().unwrap().to_string_lossy()]);
        assert_eq!(names(&partial), ["screen.png"]);
        let before = tree(root);
        assert_eq!(prepare(root, at(9)).unwrap(), new);
        assert_eq!(tree(root), before, "a second prepare changes nothing");
        assert_eq!(texts(&new), ["kept"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_read_only_top_level_keeps_using_its_jot() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let (new, old) = (root.join(DIR), root.join(LEGACY_DIR));
        d(&old).save_current("typing", None, DraftMode::New, None).unwrap();
        fs::set_permissions(root, fs::Permissions::from_mode(0o555)).unwrap();
        // Running as root, the mode isn't enforced.
        let enforced = fs::create_dir(root.join("probe")).is_err();
        let used = prepare(root, at(9));
        fs::set_permissions(root, fs::Permissions::from_mode(0o755)).unwrap();
        if !enforced {
            return;
        }
        assert_eq!(used.unwrap(), old);
        assert_eq!(current(&old).as_deref(), Some("typing"));
        assert!(!new.exists());
        assert_eq!(prepare(root, at(9)).unwrap(), new);
        assert_eq!(current(&new).as_deref(), Some("typing"));
        assert!(!old.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_move_that_fails_part_way_loses_nothing_and_a_rerun_finishes() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let (new, old) = (root.join(DIR), root.join(LEGACY_DIR));
        fs::create_dir(&new).unwrap();
        d(&old).push("a", None, DraftMode::New, None, None, &[], at(1)).unwrap();
        d(&old).push("b", None, DraftMode::New, None, None, &[], at(2)).unwrap();
        let drafts = old.join("drafts");
        fs::set_permissions(&drafts, fs::Permissions::from_mode(0o555)).unwrap();
        // Running as root, the mode isn't enforced.
        let enforced = fs::create_dir(drafts.join("probe")).is_err();
        let used = prepare(root, at(9));
        let mut both = [texts(&new), texts(&old)].concat();
        both.sort();
        fs::set_permissions(&drafts, fs::Permissions::from_mode(0o755)).unwrap();
        if !enforced {
            return;
        }
        assert_eq!(used.unwrap(), new);
        assert_eq!(both, ["a", "b"], "each text in one of the two");
        assert!(old.exists(), "the drafts not moved keep it");
        assert_eq!(prepare(root, at(9)).unwrap(), new);
        assert!(!old.exists(), "{:?}", tree(&old));
        assert_eq!(texts(&new), ["a", "b"], "each once");
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_jot_moves_as_a_link() {
        let t = tempfile::tempdir().unwrap();
        let (root, elsewhere) = (t.path().join("notes"), t.path().join("elsewhere"));
        fs::create_dir(&root).unwrap();
        d(&elsewhere).push("far", None, DraftMode::New, None, None, &[], at(1)).unwrap();
        std::os::unix::fs::symlink(&elsewhere, root.join(LEGACY_DIR)).unwrap();
        let new = prepare(&root, at(9)).unwrap();
        assert_eq!(new, root.join(DIR));
        assert_eq!(fs::read_link(&new).unwrap(), elsewhere);
        assert!(fs::symlink_metadata(root.join(LEGACY_DIR)).is_err());
        assert_eq!(texts(&new), ["far"]);
    }

    /// A `.notrino` that is a link to the `.jot` beside it is one folder: nothing moves and nothing is removed, so the
    /// link never dangles.
    #[cfg(unix)]
    #[test]
    fn a_notrino_linked_to_the_jot_is_left_as_it_is() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let (new, old) = (root.join(DIR), root.join(LEGACY_DIR));
        fs::create_dir(&old).unwrap();
        std::os::unix::fs::symlink(LEGACY_DIR, &new).unwrap();
        assert_eq!(prepare(root, at(9)).unwrap(), new);
        assert!(old.is_dir() && new.is_dir());
        d(&new).push("kept", None, DraftMode::New, None, None, &[], at(1)).unwrap();
        assert_eq!(prepare(root, at(9)).unwrap(), new);
        assert_eq!(texts(&old), ["kept"]);
    }

    /// `.notrino` taken by a file: the `.jot` stays in use, untouched, and with no `.jot` neither can be used.
    #[test]
    fn a_notrino_that_is_no_folder_keeps_the_jot_in_use() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let (new, old) = (root.join(DIR), root.join(LEGACY_DIR));
        fs::write(&new, "a file").unwrap();
        assert!(prepare(root, at(9)).is_err(), "neither can be used");
        d(&old).save_current("typing", None, DraftMode::New, None).unwrap();
        assert_eq!(prepare(root, at(9)).unwrap(), old);
        assert_eq!(current(&old).as_deref(), Some("typing"));
        assert_eq!(fs::read_to_string(&new).unwrap(), "a file");
    }

    /// Index files a crash left in `.notrino` (after the whole-folder rename, before they were removed) go at the next
    /// launch, with no `.jot` left.
    #[test]
    fn old_index_files_in_the_notrino_go_with_no_jot_left() {
        let t = tempfile::tempdir().unwrap();
        let new = t.path().join(DIR);
        d(&new).push("kept", None, DraftMode::New, None, None, &[], at(1)).unwrap();
        for f in LEGACY_INDEX_FILES {
            fs::write(new.join(f), "db").unwrap();
        }
        assert_eq!(prepare(t.path(), at(9)).unwrap(), new);
        assert_eq!(names(&new), ["drafts"]);
        assert_eq!(texts(&new), ["kept"]);
    }

    /// Finder's `.DS_Store` in `.jot/drafts` (shown once in Finder) doesn't keep the emptied `.jot`.
    #[test]
    fn a_ds_store_in_the_jots_drafts_folder_does_not_keep_it() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let (new, old) = (root.join(DIR), root.join(LEGACY_DIR));
        fs::create_dir(&new).unwrap();
        d(&old).push("kept", None, DraftMode::New, None, None, &[], at(1)).unwrap();
        fs::write(old.join("drafts").join(DS_STORE), "finder").unwrap();
        assert_eq!(prepare(root, at(9)).unwrap(), new);
        assert!(fs::symlink_metadata(&old).is_err(), "{:?}", tree(&old));
        assert_eq!(texts(&new), ["kept"]);
    }

    /// An emptied `.jot` that still can't be removed says why with the error, not an empty list of names.
    #[test]
    fn why_kept_falls_back_to_the_error() {
        let t = tempfile::tempdir().unwrap();
        let old = t.path().join(LEGACY_DIR);
        fs::create_dir(&old).unwrap();
        let why = why_kept(&old, &io::Error::other("the volume is busy"));
        assert!(why.contains("the volume is busy") && !why.contains("holds"), "{why}");
        fs::write(old.join("bench-trigger"), "{}").unwrap();
        assert_eq!(why_kept(&old, &io::Error::other("not empty")), "it still holds bench-trigger");
    }

    /// A `.jot` that is a link to a folder elsewhere, beside a `.notrino` already there: its drafts arrive in
    /// `.notrino`, the link stays (`fs::remove_dir` never removes a link), and in its target only what `dispose` names
    /// goes (the index files, `.DS_Store`, the emptied draft folders); the rest, and the target itself, stay.
    #[cfg(unix)]
    #[test]
    fn a_linked_jot_beside_a_notrino_gives_its_drafts_and_keeps_the_rest() {
        let t = tempfile::tempdir().unwrap();
        let (root, elsewhere) = (t.path().join("notes"), t.path().join("elsewhere"));
        let (new, old) = (root.join(DIR), root.join(LEGACY_DIR));
        d(&new).save_current("new", None, DraftMode::New, None).unwrap();
        d(&elsewhere).push("far", None, DraftMode::New, None, None, &[], at(1)).unwrap();
        d(&elsewhere).save_current("typing", None, DraftMode::New, None).unwrap();
        for f in ["index.sqlite", DS_STORE] {
            fs::write(elsewhere.join(f), "x").unwrap();
        }
        fs::write(elsewhere.join("notes.txt"), "theirs").unwrap();
        aged(&elsewhere.join(".x.jot-tmp"), 0);
        std::os::unix::fs::symlink(&elsewhere, &old).unwrap();
        assert_eq!(prepare(&root, at(9)).unwrap(), new);
        assert_eq!(texts(&new), ["far", "typing"]);
        assert_eq!(current(&new).as_deref(), Some("new"));
        assert_eq!(fs::read_link(&old).unwrap(), elsewhere, "the link stays");
        assert_eq!(names(&elsewhere), [".x.jot-tmp", "notes.txt"]);
        assert_eq!(fs::read_to_string(elsewhere.join("notes.txt")).unwrap(), "theirs");
        let before = tree(t.path());
        assert_eq!(prepare(&root, at(9)).unwrap(), new);
        assert_eq!(tree(t.path()), before, "a second prepare changes nothing");
    }

    /// Old temp files in the folder in use and in its draft folders go; a young one stays.
    #[test]
    fn old_temp_files_in_the_folder_in_use_are_cleared() {
        let t = tempfile::tempdir().unwrap();
        let new = t.path().join(DIR);
        let a = d(&new).push("kept", None, DraftMode::New, None, None, &[], at(1)).unwrap().unwrap();
        let folder = new.join("drafts").join(a.id.to_string());
        aged(&new.join(".draft.md.1.1.notrino-tmp"), 7200);
        aged(&folder.join(".draft.md.1.2.jot-tmp"), 7200);
        aged(&new.join(".draft.md.1.3.notrino-tmp"), 0);
        assert_eq!(prepare(t.path(), at(9)).unwrap(), new);
        assert_eq!(names(&new), [".draft.md.1.3.notrino-tmp", "drafts"]);
        assert_eq!(names(&folder), ["draft.md"]);
    }
}
