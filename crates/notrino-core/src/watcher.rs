use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};

use crate::cloud;
use crate::copies;
use crate::fsutil::{content_hash, is_note_file};
use crate::projects;
use crate::store::NoteStore;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    Upserted(PathBuf),
    Removed(PathBuf),
    /// A note's conflict copy or held copy (`copies::copy_name`) that came, changed or went: the sync engine's, never
    /// the index's.
    Copy(PathBuf),
    /// Events were lost or a directory vanished: the consumer should rebuild the index.
    Rescan,
}

#[derive(Debug, thiserror::Error)]
pub enum WatchError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("notify: {0}")]
    Notify(#[from] notify::Error),
}

/// Dropping the handle stops the watcher; the worker thread then exits.
pub struct WatchHandle {
    _watcher: RecommendedWatcher,
}

const DEBOUNCE: Duration = Duration::from_millis(200);
const MAX_BATCH: Duration = Duration::from_secs(2);

enum Msg {
    Paths(Vec<PathBuf>),
    Rescan,
}

#[cfg(any(test, feature = "test-seams"))]
thread_local! {
    /// How many files the watcher read on this thread (`read_bytes`): a test checks what isn't read.
    pub static READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The bytes of the file at `abs`, read to tell whether a change is the app's own write.
fn read_bytes(abs: &Path) -> std::io::Result<Vec<u8>> {
    #[cfg(any(test, feature = "test-seams"))]
    READS.with(|n| n.set(n.get() + 1));
    std::fs::read(abs)
}

/// For a path inside `<dir>/<stem>.assets/`, the owning `<dir>/<stem>.md`.
fn asset_owner(abs: &Path) -> Option<PathBuf> {
    let dir = abs.parent()?;
    let stem = dir.file_name()?.to_str()?.strip_suffix(".assets")?;
    if stem.is_empty() {
        return None;
    }
    Some(dir.with_file_name(format!("{stem}.md")))
}

/// Whether the file at `abs` is the store's own newest write of `rel`. A file whose length isn't that write's, and a
/// stand-in (`NoteStore::is_stand_in`), is not, and is never read to tell; otherwise its bytes are read and hashed.
fn is_own(store: &NoteStore, abs: &Path, rel: &Path) -> bool {
    let Some(len) = store.own_write_len(rel) else { return false };
    let Ok(md) = std::fs::metadata(abs) else { return false };
    if store.is_stand_in(abs) || md.len() != len {
        return false;
    }
    read_bytes(abs).is_ok_and(|b| store.is_own_write(rel, &content_hash(&b)))
}

/// Maps a change inside a `.assets` folder to an upsert of its note (if the note exists),
/// unless the file is one Nōtrino wrote itself. A stand-in (`NoteStore::is_stand_in`) is never read to tell.
/// Returns true when `abs` was an assets path (handled either way).
fn visit_asset(store: &NoteStore, abs: &Path, rel: &Path, seen: &mut BTreeSet<PathBuf>, out: &mut Vec<Change>) -> bool {
    let Some(md) = asset_owner(abs) else { return false };
    if abs.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.')) {
        return true;
    }
    // No note beside the folder: nothing to reload, and nothing worth a read.
    let md_rel = rel.parent().and_then(|d| md.file_name().map(|n| d.with_file_name(n)));
    let Some(md_rel) = md_rel.filter(|m| md.is_file() && is_note_file(m)) else { return true };
    // Our own PNG or OCR write: nothing to reload.
    if abs.is_file() && is_own(store, abs, rel) {
        return true;
    }
    if seen.insert(md_rel.clone()) {
        out.push(Change::Upserted(md_rel));
    }
    true
}

/// Whether `rel` is a note's conflict copy or held copy (`copies::copy_name`), outside hidden folders and Nōtrino's own.
fn is_copy(rel: &Path) -> bool {
    !is_hidden(rel) && !projects::is_aux(rel) && copies::copy_name(rel).is_some()
}

/// A note `Upserted` unless its bytes are the store's own newest write of it, or `Removed` when it's gone. A stand-in
/// (`NoteStore::is_stand_in`) is never read: it is `Upserted`. A copy (`is_copy`) is a `Copy`, come or gone, never read.
fn visit_file(
    store: &NoteStore,
    abs: &Path,
    rel: &Path,
    seen: &mut BTreeSet<PathBuf>,
    out: &mut Vec<Change>,
) {
    if visit_asset(store, abs, rel, seen, out) {
        return;
    }
    if is_copy(rel) {
        if seen.insert(rel.to_path_buf()) {
            out.push(Change::Copy(rel.to_path_buf()));
        }
        return;
    }
    if !is_note_file(rel) || !seen.insert(rel.to_path_buf()) {
        return;
    }
    // A stand-in's read would block until it downloads: reconcile tells what it is, without reading it.
    if store.is_stand_in(abs) {
        out.push(Change::Upserted(rel.to_path_buf()));
        return;
    }
    if abs.is_file() {
        if is_own(store, abs, rel) {
            return;
        }
        if abs.exists() {
            out.push(Change::Upserted(rel.to_path_buf()));
            return;
        }
    }
    if !abs.exists() {
        out.push(Change::Removed(rel.to_path_buf()));
    }
}

/// The note an iCloud stub (`.<name>.icloud`, `cloud::icloud_stub_of`) at `rel` stands for: `<name>` beside it, when
/// that is a note file. On macOS 13 a note still in the cloud is only its stub.
fn stub_note(rel: &Path) -> Option<PathBuf> {
    let name = cloud::icloud_stub_of(rel.file_name()?.to_str()?)?;
    let note = rel.with_file_name(name);
    is_note_file(&note).then_some(note)
}

/// Whether a component of `rel` is hidden (starts with `.`): the hidden folder, a temp file, a dotfile.
fn is_hidden(rel: &Path) -> bool {
    rel.components().any(|c| c.as_os_str().to_string_lossy().starts_with('.'))
}

fn walk_dir(
    store: &NoteStore,
    root: &Path,
    dir: &Path,
    seen: &mut BTreeSet<PathBuf>,
    out: &mut Vec<Change>,
) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let abs = entry.path();
        let Ok(rel) = abs.strip_prefix(root) else {
            continue;
        };
        if is_hidden(rel) {
            // An iCloud stub's note is visited in its place.
            if let Some(note) = stub_note(rel) {
                visit_file(store, &root.join(&note), &note, seen, out);
            }
            continue;
        }
        if abs.is_dir() {
            walk_dir(store, root, &abs, seen, out);
        } else {
            visit_file(store, &abs, rel, seen, out);
        }
    }
}

/// A rule file the app didn't just write itself goes in `aux`: one that can't be read too, and a stand-in
/// (`NoteStore::is_stand_in`), which is never read.
fn visit_rule(store: &NoteStore, abs: &Path, rel: &Path, aux: &mut BTreeSet<PathBuf>) {
    let own = !store.is_stand_in(abs) && std::fs::read(abs).is_ok_and(|b| store.is_own_write(rel, &content_hash(&b)));
    if !own {
        aux.insert(rel.to_path_buf());
    }
}

/// A path in Nōtrino's own folder (`projects::is_aux`): never a `Change` or a rescan. A hidden one (an
/// atomic write's temp file) is nothing. A rule file there is reported (`visit_rule`); a rules folder
/// (`notrino`, `notrino/projects`) that is there, by its rule files (itself when they can't be listed);
/// a rules folder or rule file that is gone, as it is.
fn visit_aux(store: &NoteStore, root: &Path, abs: &Path, rel: &Path, aux: &mut BTreeSet<PathBuf>) {
    if is_hidden(rel) {
        return;
    }
    if abs.is_dir() {
        if projects::is_rules_folder(rel) {
            match projects::rule_files(root) {
                Ok(files) => files.iter().for_each(|r| visit_rule(store, &root.join(r), r, aux)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => {
                    aux.insert(rel.to_path_buf());
                }
            }
        }
    } else if abs.exists() {
        if projects::is_rule_file(rel) {
            visit_rule(store, abs, rel, aux);
        }
    } else if projects::is_rules_folder(rel) || projects::is_rule_file(rel) {
        aux.insert(rel.to_path_buf());
    }
}

/// The batch's changes to notes, and the paths in Nōtrino's own folder that change the project set
/// (`visit_aux`), each once, from the root.
fn classify(
    store: &NoteStore,
    root: &Path,
    paths: &BTreeSet<PathBuf>,
    mut rescan: bool,
) -> (Vec<Change>, Vec<PathBuf>) {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    let mut aux = BTreeSet::new();
    for abs in paths {
        let Ok(rel) = abs.strip_prefix(root) else {
            continue;
        };
        if rel.as_os_str().is_empty() {
            continue;
        } else if projects::is_aux(rel) {
            visit_aux(store, root, abs, rel, &mut aux);
        } else if abs.is_dir() {
            if !is_hidden(rel) {
                walk_dir(store, root, abs, &mut seen, &mut out);
            }
        } else if let Some(note) = stub_note(rel) {
            // An iCloud stub that came, changed or went: its note is visited in its place (in the cloud, arrived, or
            // gone).
            visit_file(store, &root.join(&note), &note, &mut seen, &mut out);
        } else if visit_asset(store, abs, rel, &mut seen, &mut out) {
        } else if abs.exists() || is_note_file(rel) || is_copy(rel) {
            visit_file(store, abs, rel, &mut seen, &mut out);
        } else if abs.extension().is_none_or(|e| e != "md") && !is_hidden(rel) {
            // Missing, non-.md path: probably a removed directory.
            rescan = true;
        }
    }
    if rescan {
        out.push(Change::Rescan);
    }
    (out, aux.into_iter().collect())
}

/// `watch_with` that hears nothing of Nōtrino's own folder.
pub fn watch(
    store: Arc<NoteStore>,
    on_change: impl Fn(Vec<Change>) + Send + 'static,
) -> Result<WatchHandle, WatchError> {
    watch_with(store, on_change, |_| {})
}

/// Watches the notes folder: `on_change` hears of the notes changed outside the app, a batch at a time.
/// Paths in Nōtrino's own folder (`notrino/`) are never a `Change`: the rule files changed outside the
/// app, and those removed, go to `on_aux` (from the root, each once per batch), before `on_change` hears
/// of the same batch. Neither is called with nothing.
pub fn watch_with(
    store: Arc<NoteStore>,
    on_change: impl Fn(Vec<Change>) + Send + 'static,
    on_aux: impl Fn(Vec<PathBuf>) + Send + 'static,
) -> Result<WatchHandle, WatchError> {
    let root = store.root().canonicalize()?;
    let (tx, rx) = channel::<Msg>();
    let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        let _ = match res {
            Ok(ev) if ev.need_rescan() => tx.send(Msg::Rescan),
            Ok(ev) if matches!(ev.kind, EventKind::Access(_)) => return,
            Ok(ev) => tx.send(Msg::Paths(ev.paths)),
            Err(_) => tx.send(Msg::Rescan),
        };
    })?;
    watcher.watch(&root, RecursiveMode::Recursive)?;
    let r = root;
    std::thread::spawn(move || {
        // Debounce: collect paths until DEBOUNCE of quiet (or MAX_BATCH), then
        // classify each path by current filesystem state. Event kinds are not
        // trusted (FSEvents coalesces flags, so create/remove kinds are unreliable).
        while let Ok(first) = rx.recv() {
            let mut paths = BTreeSet::new();
            let mut rescan = false;
            let mut absorb = |m: Msg| match m {
                Msg::Paths(p) => paths.extend(p),
                Msg::Rescan => rescan = true,
            };
            absorb(first);
            let start = Instant::now();
            let mut closed = false;
            while start.elapsed() < MAX_BATCH {
                match rx.recv_timeout(DEBOUNCE) {
                    Ok(m) => absorb(m),
                    Err(RecvTimeoutError::Timeout) => break,
                    Err(RecvTimeoutError::Disconnected) => {
                        closed = true;
                        break;
                    }
                }
            }
            if closed {
                return;
            }
            let (changes, aux) = classify(&store, &r, &paths, rescan);
            if !aux.is_empty() {
                on_aux(aux);
            }
            if !changes.is_empty() {
                on_change(changes);
            }
        }
    });
    Ok(WatchHandle { _watcher: watcher })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc::{channel, Receiver};
    use std::time::Duration;

    /// Each wait for the watcher's report lasts this long overall. A busy fseventsd delivers events
    /// tens of seconds late: up to 98 s was seen with this suite running alongside.
    const POS: Duration = Duration::from_secs(120);

    /// A watched folder, its stream live (`live`).
    fn setup() -> (
        tempfile::TempDir,
        Arc<NoteStore>,
        WatchHandle,
        Receiver<Vec<Change>>,
    ) {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().canonicalize().unwrap();
        let store = Arc::new(NoteStore::open(&root).unwrap());
        let (tx, rx) = channel();
        let h = watch(store.clone(), move |c| {
            let _ = tx.send(c);
        })
        .unwrap();
        live(store.root(), &rx);
        (d, store, h, rx)
    }

    /// `setup`'s folder, store, handle and channel, and the second callback's channel.
    type WithAux = (tempfile::TempDir, Arc<NoteStore>, WatchHandle, Receiver<Vec<Change>>, Receiver<Vec<PathBuf>>);

    /// `setup` through `watch_with`, with what the second callback hears on a channel of its own.
    fn setup_aux() -> WithAux {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().canonicalize().unwrap();
        let store = Arc::new(NoteStore::open(&root).unwrap());
        let (tx, rx) = channel();
        let (aux_tx, aux_rx) = channel();
        let h = watch_with(
            store.clone(),
            move |c| {
                let _ = tx.send(c);
            },
            move |p| {
                let _ = aux_tx.send(p);
            },
        )
        .unwrap();
        live(store.root(), &rx);
        (d, store, h, rx, aux_rx)
    }

    const PROBE: &str = "probe.md";

    /// Returns once the stream is live. FSEvents reports only what happens after fseventsd has taken
    /// the stream on, and a busy fseventsd can take seconds after `watch` returns: a write before
    /// then is never reported, however long the wait. So a probe note is written, again every
    /// 250 ms, until the watcher reports it. Probes still on the way come later (`scaffold`).
    fn live(root: &Path, rx: &Receiver<Vec<Change>>) {
        let deadline = Instant::now() + POS;
        for i in 0.. {
            fs::write(root.join(PROBE), format!("probe {i}")).unwrap();
            if rx.recv_timeout(Duration::from_millis(250)).is_ok() {
                break;
            }
            assert!(Instant::now() < deadline, "the stream wasn't live after {POS:?}");
        }
    }

    /// Writes a new marker note and returns every change reported up to and including it. FSEvents
    /// delivers nearly always in order, so what was done before the marker has been reported by
    /// then: a check after it sees the watcher's whole answer, where a fixed wait would end before
    /// a late delivery. (Once in a few hundred writes an earlier one comes after a later one, up to
    /// 1 s seen: a negative check then passes without having seen it, and fails nothing.)
    fn fence(root: &Path, rx: &Receiver<Vec<Change>>) -> Vec<Change> {
        static N: AtomicUsize = AtomicUsize::new(0);
        let name = PathBuf::from(format!("fence-{}.md", N.fetch_add(1, Ordering::Relaxed)));
        fs::write(root.join(&name), "fence").unwrap();
        wait_for(rx, has(Change::Upserted(name)))
    }

    /// A report of a note `live` or `fence` wrote: not what a test is about.
    fn scaffold(c: &Change) -> bool {
        matches!(c, Change::Upserted(p) if p == Path::new(PROBE) || p.to_string_lossy().starts_with("fence-"))
    }

    /// The reports in `all` other than `scaffold`'s.
    fn besides_scaffold(all: &[Change]) -> Vec<Change> {
        all.iter().filter(|c| !scaffold(c)).cloned().collect()
    }

    /// Collects batches until `done(all)` holds, or POS elapses (then panics with what arrived).
    fn wait_for<T: std::fmt::Debug>(rx: &Receiver<Vec<T>>, done: impl Fn(&[T]) -> bool) -> Vec<T> {
        let deadline = Instant::now() + POS;
        let mut all = Vec::new();
        while !done(&all) {
            let left = deadline.saturating_duration_since(Instant::now());
            match rx.recv_timeout(left) {
                Ok(c) => all.extend(c),
                Err(_) => panic!("timed out after {POS:?}; got {all:?}"),
            }
        }
        all
    }

    fn has(c: Change) -> impl Fn(&[Change]) -> bool {
        move |all| all.contains(&c)
    }

    #[test]
    fn external_create_reported() {
        let (_d, store, _h, rx) = setup();
        fs::create_dir_all(store.root().join("2026")).unwrap();
        fs::write(store.root().join("2026/a.md"), "hi").unwrap();
        wait_for(&rx, has(Change::Upserted(Path::new("2026/a.md").to_path_buf())));
    }

    #[test]
    fn external_delete_reported() {
        let (_d, store, _h, rx) = setup();
        let p = store.root().join("a.md");
        fs::write(&p, "hi").unwrap();
        wait_for(&rx, has(Change::Upserted("a.md".into())));
        fs::remove_file(&p).unwrap();
        wait_for(&rx, has(Change::Removed(Path::new("a.md").to_path_buf())));
    }

    #[test]
    fn classify_skips_an_own_png_but_not_an_outside_one_or_a_removal() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().canonicalize().unwrap();
        let store = NoteStore::open(&root).unwrap();
        let now = chrono::DateTime::parse_from_rfc3339("2026-11-08T10:00:00+00:00").unwrap();
        let png = crate::store::NewAttachment::Screenshot { png: Arc::new(b"PNG".to_vec().into()), captured: now };
        let r = store.create("shot", &[png], None, now).unwrap();
        let assets = root.join(r.rel_path.with_extension("assets"));
        let one = |p: PathBuf| classify(&store, &root, &BTreeSet::from([p]), false).0;
        assert!(one(assets.join(crate::store::sname(1, b"PNG"))).is_empty());
        fs::write(assets.join("screen-2.png"), "outside").unwrap();
        assert_eq!(one(assets.join("screen-2.png")), vec![Change::Upserted(r.rel_path.clone())]);
        fs::remove_file(assets.join("screen-2.png")).unwrap();
        assert_eq!(one(assets.join("screen-2.png")), vec![Change::Upserted(r.rel_path.clone())]);
    }

    #[test]
    fn changes_in_the_trash_folder_are_ignored() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().canonicalize().unwrap();
        let store = NoteStore::open(&root).unwrap();
        let entry = root.join(".notrino/trash/2026-11-30T094112Z-k3f9qa/2026/11/29");
        fs::create_dir_all(&entry).unwrap();
        let paths: BTreeSet<PathBuf> = ["n.md", "x 2.md", "x.sync-conflict-20261130-000000-ABCDEFG.md", "n.assets/a.png"]
            .iter()
            .map(|n| entry.join(n))
            .collect();
        for p in &paths {
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, "x").unwrap();
        }
        let (changes, aux) = classify(&store, &root, &paths, false);
        assert_eq!(changes, vec![]);
        assert_eq!(aux, Vec::<PathBuf>::new());
    }

    #[test]
    fn classify_reports_an_outside_revert_to_an_earlier_own_write() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().canonicalize().unwrap();
        let store = NoteStore::open(&root).unwrap();
        let now = chrono::DateTime::parse_from_rfc3339("2026-11-08T10:00:00+00:00").unwrap();
        let r = store.create("first", &[], None, now).unwrap();
        let abs = root.join(&r.rel_path);
        let first = fs::read(&abs).unwrap();
        store.append(&r, "second", &[], now).unwrap();
        let one = || classify(&store, &root, &BTreeSet::from([abs.clone()]), false).0;
        assert!(one().is_empty(), "the newest own write is ours");
        fs::write(&abs, &first).unwrap(); // e.g. Obsidian's undo, or a sync client restoring an older copy
        assert_eq!(one(), vec![Change::Upserted(r.rel_path.clone())]);
    }

    /// A read of a stand-in blocks until it downloads: the watcher never reads one, and leaves it to reconcile. The
    /// file can't be read here, so a read would find nothing to report.
    #[cfg(unix)]
    #[test]
    fn a_stand_in_is_never_read() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let root = d.path().canonicalize().unwrap();
        let store = NoteStore::open(&root).unwrap();
        store.set_stand_in_check(Arc::new(|abs: &Path| abs.ends_with("n.md")));
        let abs = root.join("n.md");
        fs::write(&abs, "in the cloud").unwrap();
        fs::set_permissions(&abs, fs::Permissions::from_mode(0o000)).unwrap();
        let got = classify(&store, &root, &BTreeSet::from([abs.clone()]), false).0;
        fs::set_permissions(&abs, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(got, vec![Change::Upserted("n.md".into())]);
        // An iCloud stub in its place (macOS 13): in the cloud, not removed.
        let store = NoteStore::open(&root).unwrap();
        fs::remove_file(&abs).unwrap();
        fs::write(root.join(".n.md.icloud"), "a plist").unwrap();
        assert_eq!(classify(&store, &root, &BTreeSet::from([abs]), false).0, vec![Change::Upserted("n.md".into())]);
    }

    /// On macOS 13 a note still in the cloud is only its stub, `.<name>.icloud`: the stub's events, and a folder's
    /// with one in it, report the note. When the stub goes, the note is what it says: arrived, or gone.
    #[test]
    fn an_icloud_stub_reports_its_note() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().canonicalize().unwrap();
        let store = NoteStore::open(&root).unwrap();
        let one = |p: PathBuf| classify(&store, &root, &BTreeSet::from([p]), false).0;
        fs::create_dir_all(root.join("Inbox")).unwrap();
        let stub = root.join("Inbox/.0942-hi.md.icloud");
        fs::write(&stub, "a plist").unwrap();
        let note = Path::new("Inbox").join("0942-hi.md");
        assert_eq!(one(stub.clone()), vec![Change::Upserted(note.clone())]);
        assert_eq!(one(root.join("Inbox")), vec![Change::Upserted(note.clone())], "a folder's event");
        assert_eq!(classify(&store, &root, &BTreeSet::from([stub.clone(), root.join(&note)]), false).0, vec![Change::Upserted(note.clone())], "once");
        // Not a note's stub: nothing.
        for other in [".x.txt.icloud", ".x.md"] {
            fs::write(root.join("Inbox").join(other), "x").unwrap();
            assert_eq!(one(root.join("Inbox").join(other)), vec![], "{other}");
        }
        // The stub goes: the note arrived, or it is gone.
        fs::remove_file(&stub).unwrap();
        fs::write(root.join(&note), "hello").unwrap();
        assert_eq!(one(stub.clone()), vec![Change::Upserted(note.clone())]);
        fs::remove_file(root.join(&note)).unwrap();
        assert_eq!(one(stub), vec![Change::Removed(note)]);
    }

    #[test]
    fn own_screenshot_and_ocr_writes_not_reported() {
        let (_d, store, _h, rx) = setup();
        let now = chrono::DateTime::parse_from_rfc3339("2026-11-08T10:00:00+00:00").unwrap();
        let png = crate::store::NewAttachment::Screenshot { png: Arc::new(b"PNG".to_vec().into()), captured: now };
        let r = store.create("shot", &[png], None, now).unwrap();
        let n = store.read(&r.rel_path).unwrap();
        store.write_ocr(&r.rel_path, &n.attachments[0], "words").unwrap();
        let all = fence(store.root(), &rx);
        assert!(!besides_scaffold(&all).iter().any(|x| matches!(x, Change::Upserted(_))), "{all:?}");
    }

    #[test]
    fn own_write_not_reported() {
        let (_d, store, _h, rx) = setup();
        let now = chrono::DateTime::parse_from_rfc3339("2026-11-08T10:00:00+00:00").unwrap();
        store.create("hello own", &[], None, now).unwrap();
        let all = fence(store.root(), &rx);
        assert!(!besides_scaffold(&all).iter().any(|x| matches!(x, Change::Upserted(_))), "{all:?}");
    }

    #[test]
    fn non_note_files_ignored() {
        let (_d, store, _h, rx) = setup();
        for hidden in [crate::hidden::DIR, crate::hidden::LEGACY_DIR] {
            fs::create_dir_all(store.root().join(hidden)).unwrap();
            fs::write(store.root().join(hidden).join("x.md"), "x").unwrap();
            // A copy's name in a hidden folder is no copy of a note.
            fs::write(store.root().join(hidden).join("x.sync-conflict-20261123-104200-ABCDEFG.md"), "x").unwrap();
        }
        // Nor is a name only like a Syncthing copy's.
        fs::write(store.root().join("a.sync-conflict-1.md"), "x").unwrap();
        let all = fence(store.root(), &rx);
        assert_eq!(besides_scaffold(&all), vec![], "{all:?}");
    }

    /// A conflict copy and a held copy are each a `Copy` when they come and when they go, from their own event or
    /// their folder's: never a note's `Upserted` or `Removed`.
    #[test]
    fn a_conflict_copy_is_reported_as_a_copy() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().canonicalize().unwrap();
        let store = NoteStore::open(&root).unwrap();
        let one = |p: PathBuf| classify(&store, &root, &BTreeSet::from([p]), false).0;
        fs::create_dir_all(root.join("Inbox")).unwrap();
        for name in ["n.sync-conflict-20261123-104200-ABCDEFG.md", "n (notrino conflict 2026-11-23 104205).md"] {
            let rel = Path::new("Inbox").join(name);
            fs::write(root.join(&rel), "x").unwrap();
            assert_eq!(one(root.join(&rel)), vec![Change::Copy(rel.clone())], "{name} came");
            assert_eq!(one(root.join("Inbox")), vec![Change::Copy(rel.clone())], "{name}, from its folder's event");
            fs::remove_file(root.join(&rel)).unwrap();
            assert_eq!(one(root.join(&rel)), vec![Change::Copy(rel)], "{name} went");
        }
    }

    #[test]
    fn rename_reports_remove_and_upsert() {
        let (_d, store, _h, rx) = setup();
        let a = store.root().join("a.md");
        fs::write(&a, "hi").unwrap();
        wait_for(&rx, has(Change::Upserted("a.md".into())));
        fence(store.root(), &rx);
        fs::rename(&a, store.root().join("b.md")).unwrap();
        wait_for(&rx, |all| {
            all.contains(&Change::Removed("a.md".into())) && all.contains(&Change::Upserted("b.md".into()))
        });
    }

    #[test]
    fn dir_moved_in_reports_upserts() {
        let (d, store, _h, rx) = setup();
        let outside = tempfile::tempdir().unwrap();
        let src = outside.path().join("2026");
        fs::create_dir_all(src.join("11")).unwrap();
        fs::write(src.join("11/n.md"), "hi").unwrap();
        fs::rename(&src, store.root().join("2026")).unwrap_or_else(|_| {
            // cross-device fallback: copy
            fs::create_dir_all(store.root().join("2026/11")).unwrap();
            fs::write(store.root().join("2026/11/n.md"), "hi").unwrap();
        });
        let _ = &d;
        wait_for(&rx, has(Change::Upserted("2026/11/n.md".into())));
    }

    #[test]
    fn dir_deleted_reports_rescan_or_removed() {
        let (_d, store, _h, rx) = setup();
        fs::create_dir_all(store.root().join("2026/11")).unwrap();
        fs::write(store.root().join("2026/11/n.md"), "hi").unwrap();
        wait_for(&rx, has(Change::Upserted("2026/11/n.md".into())));
        fence(store.root(), &rx);
        fs::remove_dir_all(store.root().join("2026")).unwrap();
        wait_for(&rx, |all| {
            all.contains(&Change::Rescan) || all.contains(&Change::Removed("2026/11/n.md".into()))
        });
    }

    #[test]
    fn assets_change_maps_to_note() {
        let (_d, store, _h, rx) = setup();
        let dir = store.root().join("2026");
        fs::create_dir_all(dir.join("x.assets")).unwrap();
        fs::write(dir.join("x.md"), "hi").unwrap();
        wait_for(&rx, has(Change::Upserted("2026/x.md".into())));
        fence(store.root(), &rx);
        fs::write(dir.join("x.assets/screen-1.ocr.txt"), "words").unwrap();
        wait_for(&rx, has(Change::Upserted("2026/x.md".into())));
    }

    #[test]
    fn assets_change_without_note_ignored() {
        let (_d, store, _h, rx) = setup();
        fs::create_dir_all(store.root().join("y.assets")).unwrap();
        fs::write(store.root().join("y.assets/screen-1.png"), "p").unwrap();
        let all = fence(store.root(), &rx);
        assert_eq!(besides_scaffold(&all), vec![], "{all:?}");
    }

    #[test]
    fn classify_sends_notrino_paths_to_the_second_list_only() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().canonicalize().unwrap();
        let store = NoteStore::open(&root).unwrap();
        let rel = |p: &str| crate::links::from_slash_path(p);
        let classify_all = |ps: &[&str], rescan| classify(&store, &root, &ps.iter().map(|p| root.join(rel(p))).collect(), rescan);
        let own = rel("notrino/projects/own.md");
        store.write_aux(&own, "ours").unwrap();
        fs::write(root.join(rel("notrino/projects/theirs.md")), "theirs").unwrap();
        fs::write(root.join(rel("notrino/projects/.theirs.md.1.2.notrino-tmp")), "temp").unwrap();
        fs::write(root.join(rel("notrino/other.md")), "x").unwrap();
        let theirs = vec![rel("notrino/projects/theirs.md")];
        assert_eq!(classify_all(&["notrino/projects/own.md"], false), (vec![], vec![]));
        assert_eq!(classify_all(&["notrino/projects/theirs.md"], false), (vec![], theirs.clone()));
        assert_eq!(classify_all(&["notrino/projects/.theirs.md.1.2.notrino-tmp", "notrino/other.md"], false), (vec![], vec![]));
        assert_eq!(
            classify_all(&["notrino", "notrino/projects", "notrino/projects/theirs.md"], false),
            (vec![], theirs.clone()),
            "a folder: its rule files; each path once"
        );
        let gone = ["notrino", "notrino/projects", "notrino/projects/gone.md", "notrino/gone", "notrino/projects/gone.txt"];
        fs::remove_dir_all(root.join("notrino")).unwrap();
        assert_eq!(
            classify_all(&gone, false),
            (vec![], vec![rel("notrino"), rel("notrino/projects"), rel("notrino/projects/gone.md")]),
            "removed: the folders and rule files, and no rescan"
        );
        assert_eq!(classify_all(&["notrino/gone"], true), (vec![Change::Rescan], vec![]), "a rescan still stands");
    }

    #[test]
    fn classify_reports_a_rule_file_put_back_after_the_app_removed_it() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().canonicalize().unwrap();
        let store = NoteStore::open(&root).unwrap();
        let rel = crate::projects::rule_rel("x");
        store.write_aux(&rel, "rule").unwrap();
        store.remove_aux(&rel).unwrap();
        // The same bytes again from outside: a sync bringing back the project confirmed on another Mac.
        fs::write(root.join(&rel), "rule").unwrap();
        assert_eq!(classify(&store, &root, &BTreeSet::from([root.join(&rel)]), false), (vec![], vec![rel]));
    }

    #[cfg(unix)]
    #[test]
    fn a_rules_folder_that_cant_be_listed_is_reported_itself() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let root = d.path().canonicalize().unwrap();
        let store = NoteStore::open(&root).unwrap();
        let dir = root.join("notrino").join("projects");
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o000)).unwrap();
        // Running as root, the mode isn't enforced and the folder lists.
        let enforced = fs::read_dir(&dir).is_err();
        let got = classify(&store, &root, &BTreeSet::from([dir.clone()]), false);
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        if enforced {
            assert_eq!(got, (vec![], vec![Path::new("notrino").join("projects")]));
        }
    }

    #[test]
    fn a_rule_file_changed_outside_reaches_the_second_callback_only() {
        let (_d, store, _h, rx, aux_rx) = setup_aux();
        let rel = crate::links::from_slash_path("notrino/projects/x.md");
        fs::create_dir_all(store.root().join(rel.parent().unwrap())).unwrap();
        fs::write(store.root().join(&rel), "---\nnotrino_match: x\n---\n").unwrap();
        wait_for(&aux_rx, |all| all.contains(&rel));
        let all = fence(store.root(), &rx);
        assert_eq!(besides_scaffold(&all), vec![], "{all:?}");
    }

    #[test]
    fn our_own_rule_write_reaches_neither() {
        let (_d, store, _h, rx, aux_rx) = setup_aux();
        let rule = crate::projects::ProjectRule {
            slug: "x".into(),
            name: "x".into(),
            matches: "x".into(),
            bundles: vec!["com.x.y".into()],
            tag: None,
        };
        store.write_aux(&crate::projects::rule_rel("x"), &crate::projects::render_rule(&rule)).unwrap();
        store.write_aux(&crate::projects::dismissed_rel(), &crate::projects::render_dismissed(&["y".into()])).unwrap();
        let all = fence(store.root(), &rx);
        assert_eq!(besides_scaffold(&all), vec![], "{all:?}");
        // The second callback runs before the first in a batch: by the fence it has heard everything before it.
        assert_eq!(aux_rx.try_iter().collect::<Vec<_>>(), Vec::<Vec<PathBuf>>::new());
    }

    /// Phase 2's count (§6): a file under `X.assets/` with no `X.md` beside the folder is never read to tell whose
    /// write it is.
    #[test]
    fn an_asset_without_its_note_is_not_read() {
        let d = tempfile::tempdir().unwrap();
        let store = NoteStore::open(d.path()).unwrap();
        let rel = Path::new("X.assets").join("a.png");
        fs::create_dir_all(d.path().join("X.assets")).unwrap();
        fs::write(d.path().join(&rel), b"PNG").unwrap();
        READS.with(|n| n.set(0));
        let (mut seen, mut out) = (BTreeSet::new(), Vec::new());
        assert!(visit_asset(&store, &d.path().join(&rel), &rel, &mut seen, &mut out), "an assets path");
        let reads = READS.with(|n| n.get());
        println!("count an_asset_without_its_note_is_not_read: {reads} (files read)");
        assert!(out.is_empty(), "no note to upsert: {out:?}");
        assert_eq!(reads, 0, "files read");
    }
    /// A store that recorded `len` bytes (`hash` of `bytes`) as its own write of `rel`.
    fn own_of(d: &Path, rel: &Path, bytes: &[u8], len: u64) -> NoteStore {
        let store = NoteStore::open(d).unwrap();
        store.record_own(rel, content_hash(bytes), len);
        store
    }

    #[test]
    fn an_asset_whose_size_differs_from_our_write_is_not_read() {
        let d = tempfile::tempdir().unwrap();
        let rel = Path::new("X.assets").join("a.png");
        fs::create_dir_all(d.path().join("X.assets")).unwrap();
        fs::write(d.path().join("X.md"), "---\nid: 1\n---\nx").unwrap();
        fs::write(d.path().join(&rel), b"PNG-bytes!!").unwrap();
        let store = own_of(d.path(), &rel, b"PNG-bytes!", 10);
        READS.with(|n| n.set(0));
        let (mut seen, mut out) = (BTreeSet::new(), Vec::new());
        assert!(visit_asset(&store, &d.path().join(&rel), &rel, &mut seen, &mut out));
        assert_eq!(out, vec![Change::Upserted(PathBuf::from("X.md"))]);
        assert_eq!(READS.with(|n| n.get()), 0, "files read");
    }

    #[test]
    fn an_asset_of_our_own_size_is_read_and_skipped() {
        let d = tempfile::tempdir().unwrap();
        let rel = Path::new("X.assets").join("a.png");
        fs::create_dir_all(d.path().join("X.assets")).unwrap();
        fs::write(d.path().join("X.md"), "---\nid: 1\n---\nx").unwrap();
        fs::write(d.path().join(&rel), b"PNG-bytes!").unwrap();
        let store = own_of(d.path(), &rel, b"PNG-bytes!", 10);
        READS.with(|n| n.set(0));
        let (mut seen, mut out) = (BTreeSet::new(), Vec::new());
        assert!(visit_asset(&store, &d.path().join(&rel), &rel, &mut seen, &mut out));
        assert_eq!(out, vec![], "our own write");
        assert_eq!(READS.with(|n| n.get()), 1, "files read");
    }

    #[test]
    fn a_note_whose_size_differs_from_our_write_is_upserted_unread() {
        let d = tempfile::tempdir().unwrap();
        let rel = PathBuf::from("n.md");
        fs::write(d.path().join(&rel), b"0123456789A").unwrap();
        let store = own_of(d.path(), &rel, b"0123456789", 10);
        READS.with(|n| n.set(0));
        let (mut seen, mut out) = (BTreeSet::new(), Vec::new());
        visit_file(&store, &d.path().join(&rel), &rel, &mut seen, &mut out);
        assert_eq!(out, vec![Change::Upserted(rel)]);
        assert_eq!(READS.with(|n| n.get()), 0, "files read");
    }
}
