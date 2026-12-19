//! Whether a notes folder can be opened at launch or picked in Settings, and launch's fallback when the configured
//! folder can't be opened: the last folder that opened, then the default one (`~/Notrino`, the only one made when
//! missing).

use std::error::Error;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use chrono::Local;
use notrino_core::{cache, fsutil, hidden};

/// Why a notes folder can't be opened at launch. `Display` is the log form, with the OS error; [`short`](Self::short)
/// is the alert's, without it.
#[derive(Debug)]
pub enum Unopenable {
    Missing,
    NotAFolder,
    /// It, or its hidden folder, can't be made or written in.
    NotWritable(io::Error),
    /// Its index can't be opened, even in memory.
    Index(Box<dyn Error + Send + Sync>),
}

impl Unopenable {
    /// What follows "The notes folder <folder>" in the launch alert.
    pub fn short(&self) -> &'static str {
        match self {
            Unopenable::Missing => "is missing",
            Unopenable::NotAFolder => "isn't a folder",
            Unopenable::NotWritable(_) => "can't be written to",
            Unopenable::Index(_) => "has an index that can't be opened",
        }
    }
}

impl fmt::Display for Unopenable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Unopenable::NotWritable(e) => write!(f, "{}: {e}", self.short()),
            Unopenable::Index(e) => write!(f, "{}: {e}", self.short()),
            _ => f.write_str(self.short()),
        }
    }
}

/// The cause is in `Display` already, so there is no `source`.
impl Error for Unopenable {}

/// What opening `root` at launch needs before the store and the index (conditions 1–3 of "the notes folder can't be
/// opened"): it is there (`create` makes it when missing: the default folder only), it is a folder, and its hidden
/// folder can be made and written in (a probe file there, made and removed). The hidden folder is
/// `hidden::prepare`'s: `.notrino`, with an older version's `.jot` moved into it, or the `.jot` itself when the top
/// level is read-only (so a read-only top level with a writable `.jot` passes). `Ok` is the hidden folder.
pub fn check(root: &Path, create: bool) -> Result<PathBuf, Unopenable> {
    if create && !root.exists() {
        std::fs::create_dir_all(root).map_err(Unopenable::NotWritable)?;
    }
    match std::fs::metadata(root) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(Unopenable::Missing),
        Err(e) => return Err(Unopenable::NotWritable(e)),
        Ok(m) if !m.is_dir() => return Err(Unopenable::NotAFolder),
        Ok(_) => {}
    }
    let hidden = hidden::prepare(root, Local::now().fixed_offset()).map_err(Unopenable::NotWritable)?;
    match probe(&hidden, hidden::WRITE_PROBE) {
        Ok(()) => Ok(hidden),
        Err(e) => {
            // An unwritable `.notrino` beside a `.jot` that works: keep using the `.jot`.
            let old = root.join(hidden::LEGACY_DIR);
            if hidden.file_name().is_some_and(|n| n == hidden::DIR) && old.is_dir() && probe(&old, hidden::WRITE_PROBE).is_ok() {
                log::warn!("{} can't be written ({e}); using {}", hidden.display(), old.display());
                return Ok(old);
            }
            Err(Unopenable::NotWritable(e))
        }
    }
}

/// Writes the file `<name>-<pid>` in `dir` the way a save does (`atomic_write`: temp file, full sync, rename) and
/// removes it, so a folder that takes new files but rejects the sync fails here, not at the first save.
fn probe(dir: &Path, name: &str) -> std::io::Result<()> {
    let p = dir.join(format!("{name}-{}", std::process::id()));
    let r = fsutil::atomic_write(&p, b"probe");
    let _ = std::fs::remove_file(&p);
    r
}

/// `root` looks like the empty mountpoint of a notes volume that isn't mounted: it is a folder this Mac opened before
/// (`cache::seen` under `cache_home`) that now holds neither `.notrino` nor `.jot`, and no entry but other dot entries
/// (Finder's `.DS_Store`, a volume's `.Trashes`). An entry that can't be read counts as one that isn't a dot entry.
/// Launch only: a Settings pick ([`can_hold_notes`]) never asks.
pub fn looks_unmounted(root: &Path, cache_home: &Path) -> bool {
    let other_dot = |name: &std::ffi::OsStr| name.as_encoded_bytes().starts_with(b".") && name != hidden::DIR && name != hidden::LEGACY_DIR;
    std::fs::read_dir(root).is_ok_and(|mut entries| entries.all(|e| e.is_ok_and(|e| other_dot(&e.file_name()))))
        && cache::seen(cache_home, root)
}

/// A picked folder: it is a folder whose top level can be written (notes are saved there), and its `.notrino`, when
/// there is one, is a folder that can be written too. With no `.notrino`, a `.jot` folder there (which launch moves
/// to `.notrino`, permissions and all) must be writable too. It only probes: no hidden folder is made and no `.jot`
/// moves (launch's [`check`] does that), and the probe files are removed.
pub fn can_hold_notes(root: &Path) -> bool {
    let is_dir = |p: &Path| std::fs::metadata(p).is_ok_and(|m| m.is_dir());
    let (hidden, legacy) = (root.join(hidden::DIR), root.join(hidden::LEGACY_DIR));
    let absent = std::fs::symlink_metadata(&hidden).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
    let writable = |p: &Path| probe(p, hidden::WRITE_PROBE).is_ok();
    is_dir(root)
        && probe(root, ".notrino-write-check").is_ok()
        && if absent { !is_dir(&legacy) || writable(&legacy) } else { is_dir(&hidden) && writable(&hidden) }
}

/// A notes folder Settings keeps: the default one (never probed: launch makes it), or one that can hold notes.
pub fn admit(root: &Path, default: &Path) -> bool {
    root == default || can_hold_notes(root)
}

/// The same folder: equal paths, or equal once both are resolved (`..`, symlinks).
pub fn same(a: &Path, b: &Path) -> bool {
    a == b || matches!((std::fs::canonicalize(a), std::fs::canonicalize(b)), (Ok(x), Ok(y)) if x == y)
}

/// The notes folder launch opened, and what opening it gave.
#[derive(Debug)]
pub struct Opened<T> {
    pub root: PathBuf,
    pub value: T,
    /// The configured folder, when `root` is a fallback.
    pub unavailable: Option<PathBuf>,
}

/// Opens the first of `configured`, `last_good` and `default` that `open` opens, trying each folder once. When none
/// does, the `Err` is the configured folder's.
pub fn open_first<T, E>(
    configured: &Path,
    last_good: Option<&Path>,
    default: &Path,
    mut open: impl FnMut(&Path) -> Result<T, E>,
) -> Result<Opened<T>, E> {
    let why = match open(configured) {
        Ok(value) => return Ok(Opened { root: configured.to_path_buf(), value, unavailable: None }),
        Err(e) => e,
    };
    let mut tried = vec![configured];
    for root in [last_good, Some(default)].into_iter().flatten() {
        if tried.contains(&root) {
            continue;
        }
        tried.push(root);
        if let Ok(value) = open(root) {
            return Ok(Opened { root: root.to_path_buf(), value, unavailable: Some(configured.to_path_buf()) });
        }
    }
    Err(why)
}

/// `p` as a folder row shows it: `~` for `home` itself, `~/rest` under it, otherwise the path as it is.
pub fn tilde(p: &Path, home: Option<&Path>) -> String {
    match home.and_then(|h| p.strip_prefix(h).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => format!("~/{}", rest.display()),
        None => p.display().to_string(),
    }
}

/// The folder row's note after a fallback: `wanted` (configured) isn't available, `used` is the folder in use.
pub fn note(wanted: &Path, used: &Path, home: Option<&Path>) -> String {
    format!("{} isn't available; using {} until it's back", tilde(wanted, home), tilde(used, home))
}

/// The launch toast after a fallback.
pub fn toast(wanted: &Path, used: &Path, home: Option<&Path>) -> String {
    format!("{} isn't available · using {}", tilde(wanted, home), tilde(used, home))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    #[test]
    fn the_fallback_order_is_configured_then_last_good_then_default() {
        let (c, g, d) = (Path::new("/c"), Path::new("/g"), Path::new("/d"));
        let tried = RefCell::new(vec![]);
        let only = |ok: &'static [&'static str]| {
            tried.borrow_mut().clear();
            open_first(c, Some(g), d, |p| {
                tried.borrow_mut().push(p.to_path_buf());
                if ok.contains(&p.to_str().unwrap()) {
                    Ok(())
                } else {
                    Err(format!("{} is missing", p.display()))
                }
            })
        };
        let o = only(&["/c", "/g", "/d"]).unwrap();
        assert_eq!((o.root.as_path(), o.unavailable), (c, None));
        assert_eq!(tried.borrow().len(), 1);
        let o = only(&["/g", "/d"]).unwrap();
        assert_eq!((o.root.as_path(), o.unavailable.as_deref()), (g, Some(c)));
        let o = only(&["/d"]).unwrap();
        assert_eq!((o.root.as_path(), o.unavailable.as_deref()), (d, Some(c)));
        assert_eq!(only(&[]).unwrap_err(), "/c is missing");
        let n = Cell::new(0);
        assert!(open_first(d, Some(d), d, |_| {
            n.set(n.get() + 1);
            Err::<(), _>("no")
        })
        .is_err());
        assert_eq!(n.get(), 1, "a repeated folder is tried once");
    }

    #[test]
    fn a_folder_opens_only_if_it_is_there_and_its_hidden_folder_can_be_written() {
        let d = tempfile::tempdir().unwrap();
        let (gone, file, ok) = (d.path().join("gone"), d.path().join("file"), d.path().join("ok"));
        std::fs::write(&file, "").unwrap();
        std::fs::create_dir(&ok).unwrap();
        assert!(check(&gone, false).is_err() && !gone.exists());
        assert!(check(&file, true).is_err());
        assert_eq!(check(&ok, false).unwrap(), ok.join(hidden::DIR));
        assert_eq!(std::fs::read_dir(ok.join(hidden::DIR)).unwrap().count(), 0, "no probe left");
        assert_eq!(check(&gone, true).unwrap(), gone.join(hidden::DIR));
        assert!(gone.join(hidden::DIR).is_dir(), "the default folder is made");
        let blocked = d.path().join("blocked");
        std::fs::create_dir(&blocked).unwrap();
        std::fs::write(blocked.join(hidden::DIR), "").unwrap();
        assert!(check(&blocked, false).is_err());
        assert!(admit(&d.path().join("nope"), &d.path().join("nope")) && !d.path().join("nope").exists(), "the default is never probed");
        assert!(same(&ok, &ok.join("../ok")) && !same(&ok, &gone));
    }

    #[test]
    fn folder_problems_are_typed() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("file");
        std::fs::write(&file, "").unwrap();
        assert!(matches!(check(&d.path().join("gone"), false), Err(Unopenable::Missing)));
        assert!(matches!(check(&file, false), Err(Unopenable::NotAFolder)));
        assert!(matches!(check(&file, true), Err(Unopenable::NotAFolder)), "never made over a file");
        let blocked = d.path().join("blocked");
        std::fs::create_dir(&blocked).unwrap();
        std::fs::write(blocked.join(hidden::DIR), "").unwrap();
        assert!(matches!(check(&blocked, false), Err(Unopenable::NotWritable(_))), "its hidden folder can't be made");
        let os13 = || std::io::Error::from_raw_os_error(13);
        let all = [Unopenable::Missing, Unopenable::NotAFolder, Unopenable::NotWritable(os13()), Unopenable::Index("damaged".into())];
        assert_eq!(all.each_ref().map(Unopenable::short), ["is missing", "isn't a folder", "can't be written to", "has an index that can't be opened"]);
        assert_eq!(all[2].to_string(), format!("can't be written to: {}", os13()), "the log form has the OS error");
        assert_eq!(all[3].to_string(), "has an index that can't be opened: damaged");
    }

    #[cfg(unix)]
    #[test]
    fn a_pick_also_needs_a_writable_top_level() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let ro = d.path().join("ro");
        std::fs::create_dir_all(ro.join(hidden::DIR)).unwrap();
        std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o555)).unwrap();
        assert!(check(&ro, false).is_ok() && !can_hold_notes(&ro), "it opens, and a pick refuses it");
        std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(can_hold_notes(&ro));
        assert_eq!(std::fs::read_dir(&ro).unwrap().count(), 1, "only .notrino: no probe left");
    }

    /// A pick only probes: it makes no hidden folder and moves no `.jot`, whose drafts stay where they are until launch.
    #[test]
    fn a_pick_makes_and_moves_nothing() {
        let d = tempfile::tempdir().unwrap();
        let names = |p: &Path| -> Vec<String> {
            let mut v: Vec<String> = std::fs::read_dir(p).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
            v.sort();
            v
        };
        let old = d.path().join("old");
        std::fs::create_dir_all(old.join(hidden::LEGACY_DIR)).unwrap();
        std::fs::write(old.join(hidden::LEGACY_DIR).join("draft.md"), "typing").unwrap();
        assert!(can_hold_notes(&old));
        assert_eq!(names(&old), [hidden::LEGACY_DIR]);
        assert_eq!(names(&old.join(hidden::LEGACY_DIR)), ["draft.md"]);
        let empty = d.path().join("empty");
        std::fs::create_dir(&empty).unwrap();
        assert!(can_hold_notes(&empty));
        assert!(names(&empty).is_empty(), "nothing made");
        let blocked = d.path().join("blocked");
        std::fs::create_dir(&blocked).unwrap();
        std::fs::write(blocked.join(hidden::DIR), "").unwrap();
        assert!(!can_hold_notes(&blocked), "a .notrino that isn't a folder");
        assert!(!can_hold_notes(&old.join(hidden::LEGACY_DIR).join("draft.md")), "not a folder");
    }

    /// A `.jot` that launch would move to `.notrino` but that can't be written in is refused at the pick: launch's
    /// probe there would fail. The pick still leaves the folder as it was. Run as root, the mode is not enforced: no
    /// check.
    #[cfg(unix)]
    #[test]
    fn a_pick_refuses_a_read_only_jot_that_launch_would_move() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("old");
        let jot = root.join(hidden::LEGACY_DIR);
        std::fs::create_dir_all(&jot).unwrap();
        std::fs::write(jot.join("draft.md"), "typing").unwrap();
        std::fs::set_permissions(&jot, std::fs::Permissions::from_mode(0o555)).unwrap();
        let enforced = std::fs::write(jot.join("probe"), "").is_err();
        let ok = enforced.then(|| can_hold_notes(&root));
        let names = |p: &Path| std::fs::read_dir(p).unwrap().flatten().map(|e| e.file_name()).collect::<Vec<_>>();
        let (top, inside) = (names(&root), names(&jot));
        std::fs::set_permissions(&jot, std::fs::Permissions::from_mode(0o755)).unwrap();
        let Some(ok) = ok else { return };
        assert!(!ok, "launch couldn't open it");
        assert_eq!((top, inside), (vec![hidden::LEGACY_DIR.into()], vec!["draft.md".into()]), "nothing made or moved");
    }

    /// Only a folder this Mac used, now with nothing in it but other dot entries (Finder's `.DS_Store`, a volume's
    /// `.Trashes`), looks like the stub of a volume that isn't mounted.
    #[test]
    fn only_an_empty_folder_this_mac_used_looks_unmounted() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path().join("cache");
        let stub = d.path().join("stub");
        std::fs::create_dir(&stub).unwrap();
        assert!(!looks_unmounted(&stub, &home), "never opened here: a new folder");
        notrino_core::cache::index_path(&home, &stub).unwrap();
        assert!(looks_unmounted(&stub, &home));
        std::fs::write(stub.join(".DS_Store"), "").unwrap();
        std::fs::create_dir(stub.join(".Trashes")).unwrap();
        assert!(looks_unmounted(&stub, &home), "other dot entries don't count");
        for ours in [hidden::DIR, hidden::LEGACY_DIR] {
            std::fs::create_dir(stub.join(ours)).unwrap();
            assert!(!looks_unmounted(&stub, &home), "{ours} is there");
            std::fs::remove_dir(stub.join(ours)).unwrap();
        }
        std::fs::write(stub.join(hidden::DIR), "").unwrap();
        assert!(!looks_unmounted(&stub, &home), "a .notrino that isn't a folder is still ours");
        std::fs::remove_file(stub.join(hidden::DIR)).unwrap();
        std::fs::write(stub.join("a.md"), "okapi").unwrap();
        assert!(!looks_unmounted(&stub, &home), "a note");
        std::fs::remove_file(stub.join("a.md")).unwrap();
        std::fs::create_dir(stub.join("Work")).unwrap();
        assert!(!looks_unmounted(&stub, &home), "a subfolder");
        let (gone, file) = (d.path().join("gone"), d.path().join("file"));
        std::fs::write(&file, "").unwrap();
        notrino_core::cache::index_path(&home, &gone).unwrap();
        notrino_core::cache::index_path(&home, &file).unwrap();
        assert!(!looks_unmounted(&gone, &home) && !looks_unmounted(&file, &home), "neither is there as a folder");
    }

    #[test]
    fn the_fallback_lines_name_both_folders() {
        let h = Some(Path::new("/Users/g"));
        assert_eq!(note(Path::new("/Volumes/USB/Notes"), Path::new("/Users/g/Notrino"), h), "/Volumes/USB/Notes isn't available; using ~/Notrino until it's back");
        assert_eq!(toast(Path::new("/Users/g/X y"), Path::new("/Users/g/Notrino"), h), "~/X y isn't available · using ~/Notrino");
    }

    #[test]
    fn the_folder_probe_writes_and_leaves_nothing() {
        let d = tempfile::tempdir().unwrap();
        let hidden = check(d.path(), false).unwrap();
        assert_eq!(hidden, d.path().join(".notrino"));
        for dir in [d.path(), hidden.as_path()] {
            let names: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
            assert!(names.iter().all(|n| !n.contains("write-check") && !n.ends_with("notrino-tmp")), "{names:?}");
        }
        assert!(can_hold_notes(d.path()));
    }

    #[cfg(unix)]
    #[test]
    fn an_unwritable_notrino_falls_back_to_a_usable_jot() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let (new, old) = (d.path().join(".notrino"), d.path().join(".jot"));
        std::fs::create_dir(&new).unwrap();
        std::fs::create_dir(&old).unwrap();
        // Keeps the `.jot` from being removed as empty.
        std::fs::write(old.join("other-app.txt"), "x").unwrap();
        std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o555)).unwrap();
        let enforced = std::fs::File::create(new.join("x")).is_err();
        let got = check(d.path(), false);
        std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o755)).unwrap();
        if !enforced {
            return;
        }
        assert_eq!(got.unwrap(), old);
    }
}
