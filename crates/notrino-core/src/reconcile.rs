//! Brings the index in line with the notes folder, file by file.
//!
//! `scan` lists the folder; one entry that can't be read is skipped and reported, never fatal.
//! `prepare` diffs each file's stamp against the index and parses what changed, outside the index
//! lock. `commit` applies the plan in batches of `BATCH`, one lock and one transaction each. A batch's
//! files are stat'ed and read again (a note changed since, its OCR sidecars) before its lock; under the
//! lock each is stat'ed once more and written only if its stamps are as read (`same_stamps`), so a save
//! or an OCR result that lands in between is never overwritten.
//! Every insert and removal goes through the index's holder rule, so the end state is the one a
//! full rebuild reaches.
//!
//! A stand-in (`NoteStore::is_stand_in`: a file still in the cloud, whose read would block until it downloads) is
//! never read here. A row that holds its note's text keeps it, as it is: the system evicted the note. Any other is
//! listed from the stand-in's name and dates (`note::stand_in_note`), `downloading`, and in the report's `fetch`. An
//! OCR sidecar that is a stand-in isn't read either: the row's OCR text stays (`place_read`).

use std::collections::{BTreeSet, HashSet, VecDeque};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use crate::cloud;
use crate::copies::copy_name;
use crate::dates::{FileMeta, Stamp};
use crate::fsutil::{folder_gate, is_note_file};
use crate::hidden;
use crate::index::{Index, IndexError};
use crate::note::{parse_note_lenient, stand_in_note, ParsedNote};
use crate::projects::is_aux;
use crate::store::{NoteStore, StoreError};

/// What to reconcile.
pub enum Scope<'a> {
    /// The whole folder: the files whose stamp differs from the index's are read again.
    All,
    /// These notes (relative paths), read again whatever their stamp (a change in a note's
    /// `.assets` folder leaves the note's stamp alone); those that are gone are removed.
    Paths(&'a [PathBuf]),
}

#[derive(Debug, Default)]
pub struct Report {
    pub upserted: usize,
    pub removed: usize,
    /// The paths that couldn't be read, and why. Their rows stay as they were.
    pub skipped: Vec<(PathBuf, String)>,
    /// Transactions committed.
    pub batches: usize,
    /// The copies a full scan found (`Scan::copies`); none for `Scope::Paths`.
    pub copies: Vec<PathBuf>,
    /// The stand-ins whose text was never indexed here (listed `downloading`), to fetch.
    pub fetch: Vec<PathBuf>,
    /// The paths left for the watcher or the next rescan: each changed between its read and the lock twice.
    pub left: Vec<PathBuf>,
}

/// Notes per lock and transaction in `commit`.
pub const BATCH: usize = 200;

/// The notes folder as `scan` found it. Paths are relative to the root.
pub struct Scan {
    /// The notes, sorted, with their stamps. An iCloud stub (`.<name>.icloud`) whose `<name>` isn't there is listed
    /// as `<name>`, with the stub's stamp.
    pub files: Vec<(PathBuf, Stamp)>,
    /// The entries that couldn't be read, and why.
    pub skipped: Vec<(PathBuf, String)>,
    /// The folders whose listing is incomplete: nothing under them counts as gone.
    pub skipped_dirs: Vec<PathBuf>,
    /// The files whose name says they are copies of notes (`copies::copy_name`), sorted; an iCloud stub's as a note's.
    pub copies: Vec<PathBuf>,
}

/// What `commit` applies: notes parsed outside the lock. Their OCR text and pending count are read in
/// `commit`, just before each batch's lock, and their stamps looked at again under it: the OCR job writes a
/// sidecar and reindexes without changing the note.
pub(crate) struct Plan {
    upserts: Vec<ParsedNote>,
    removes: Vec<PathBuf>,
    skipped: Vec<(PathBuf, String)>,
    /// The files `prepare` read: the total `reconcile_with`'s progress counts to.
    to_read: usize,
    /// The copies a full scan found.
    copies: Vec<PathBuf>,
    /// The stand-ins listed `downloading`, to fetch.
    fetch: Vec<PathBuf>,
}

/// What a stat, following a file link, says about a note path.
#[derive(PartialEq)]
enum Probe {
    File(Stamp),
    Gone,
    /// A folder, a FIFO, a socket or a device: no note.
    NotANote,
    /// It can't be stat'ed now (a permission, a link loop, a link whose target is missing).
    Unreadable(String),
    /// The file is there, but the folders list it under this other spelling (`probe_listed`).
    Respelled(PathBuf),
}

fn probe(abs: &Path) -> Probe {
    folder_gate(abs);
    match fs::metadata(abs) {
        Ok(m) if m.is_file() => match FileMeta::of(&m) {
            Ok(meta) => Probe::File(meta.stamp()),
            Err(e) => Probe::Unreadable(e.to_string()),
        },
        Ok(_) => Probe::NotANote,
        // A link whose target is missing (a volume not mounted) is unreadable, not gone.
        Err(e) if e.kind() == io::ErrorKind::NotFound => match fs::symlink_metadata(abs) {
            Err(l) if l.kind() == io::ErrorKind::NotFound => Probe::Gone,
            _ => Probe::Unreadable(e.to_string()),
        },
        Err(e) => Probe::Unreadable(e.to_string()),
    }
}

/// The spelling under which the folders under `root` list the file `rel` opens. On a case- and
/// normalization-insensitive volume another spelling still opens the file (`old.md` after a rename
/// to `Old.md`, `Daily/x.md` once the folder is `daily/`, `café` in NFC for an NFD name), but the
/// index follows the listing, as `scan` does. `realpath` answers in one call when the names agree;
/// otherwise (another spelling, or a file link) the listings settle it, matching an entry by name,
/// else by the inode the given name opens. From a folder that can't be listed down, the given
/// spelling stands. `None`: no entry is the file (it went away in between).
fn listed_as(root: &Path, rel: &Path) -> Option<PathBuf> {
    if fs::canonicalize(root.join(rel)).is_ok_and(|real| real.ends_with(rel)) {
        return Some(rel.to_path_buf());
    }
    let (mut dir, mut out) = (root.to_path_buf(), PathBuf::new());
    for (i, name) in rel.iter().enumerate() {
        let Ok(rd) = fs::read_dir(&dir) else {
            out.extend(rel.iter().skip(i));
            return Some(out);
        };
        let entries: Vec<fs::DirEntry> = rd.flatten().collect();
        let found = match entries.iter().find(|e| e.file_name() == name) {
            Some(e) => e.file_name(),
            None => same_entry(&dir.join(name), &entries)?,
        };
        dir.push(&found);
        out.push(&found);
    }
    Some(out)
}

/// The name of the entry in `entries` that `path` (a name not among them) opens: the one with its inode.
#[cfg(unix)]
fn same_entry(path: &Path, entries: &[fs::DirEntry]) -> Option<std::ffi::OsString> {
    use std::os::unix::fs::{DirEntryExt, MetadataExt};
    let ino = fs::symlink_metadata(path).ok()?.ino();
    entries.iter().find(|e| e.ino() == ino).map(|e| e.file_name())
}

/// The name of the entry in `entries` that `path` (a name not among them) opens: the one equal to it but for case.
#[cfg(not(unix))]
fn same_entry(path: &Path, entries: &[fs::DirEntry]) -> Option<std::ffi::OsString> {
    let name = path.file_name()?.to_string_lossy().to_lowercase();
    entries.iter().find(|e| e.file_name().to_string_lossy().to_lowercase() == name).map(|e| e.file_name())
}

/// `probe` for a path that didn't come from a listing (`Scope::Paths`, and `commit`'s second look):
/// a file the folders list under another spelling is `Respelled`, one they don't list at all is gone.
fn probe_listed(root: &Path, rel: &Path) -> Probe {
    match probe(&root.join(rel)) {
        Probe::File(stamp) => match listed_as(root, rel) {
            Some(l) if l == rel => Probe::File(stamp),
            Some(l) => Probe::Respelled(l),
            None => Probe::Gone,
        },
        p => p,
    }
}

/// Reads the note at `rel` for the index: `store.read`, or the lenient parse for front matter that
/// doesn't parse or bytes that aren't UTF-8. The stat comes before the bytes either way. A path
/// that isn't a regular file is an error (a FIFO's read would block); `NotFound` means it's gone.
/// The bytes read go to the history (`NoteStore::observe`), as a version this computer may not have
/// written.
pub fn read_note(store: &NoteStore, rel: &Path) -> io::Result<ParsedNote> {
    let abs = store.root().join(rel);
    folder_gate(&abs);
    if !fs::metadata(&abs)?.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a regular file"));
    }
    let (n, bytes) = match store.read_with_bytes(rel) {
        Ok(read) => read,
        Err(StoreError::BadFrontMatter) => read_lenient(&abs, rel)?,
        Err(StoreError::Io(e)) if e.kind() == io::ErrorKind::InvalidData => read_lenient(&abs, rel)?,
        Err(StoreError::TargetMissing) => return Err(io::ErrorKind::NotFound.into()),
        Err(StoreError::Io(e)) => return Err(e),
        Err(e) => return Err(io::Error::new(io::ErrorKind::InvalidInput, e.to_string())),
    };
    store.observe(rel, n.id, &bytes);
    Ok(n)
}

/// The listing of the stand-in at `rel` (`note::stand_in_note`), from its metadata, or from its iCloud stub's
/// (`cloud::icloud_stub`) when the file itself isn't there. Nothing is read; `NotFound` means it's gone.
pub fn stand_in_of(root: &Path, rel: &Path) -> io::Result<ParsedNote> {
    let abs = root.join(rel);
    let meta = match (fs::metadata(&abs), cloud::icloud_stub(&abs)) {
        (Err(e), Some(stub)) if e.kind() == io::ErrorKind::NotFound => fs::metadata(stub)?,
        (meta, _) => meta?,
    };
    Ok(stand_in_note(rel, FileMeta::of(&meta)?))
}

/// The stat, then the bytes (see `store::stat_then_read`), parsed leniently; with the bytes.
fn read_lenient(abs: &Path, rel: &Path) -> io::Result<(ParsedNote, Vec<u8>)> {
    let meta = FileMeta::of(&fs::metadata(abs)?)?;
    let bytes = fs::read(abs)?;
    let n = parse_note_lenient(rel, &String::from_utf8_lossy(&bytes), meta);
    Ok((n, bytes))
}

/// Lists the notes under `root`: the non-hidden folders, without following folder links. A note
/// is a path `is_note_file` accepts that is a regular file, through a file link too; FIFOs and
/// sockets are left out. A copy (`copies::copy_name`) is listed apart, the same way. An iCloud stub
/// `.<name>.icloud` counts as `<name>` while that isn't there. An entry that can't be read goes in `skipped`, and a
/// folder whose listing is incomplete (it can't be opened, an entry can't be listed or typed) also in `skipped_dirs`.
/// Nothing is read. The `Err` is only for a root that can't be read.
pub fn scan(root: &Path) -> io::Result<Scan> {
    let mut s = Scan { files: Vec::new(), skipped: Vec::new(), skipped_dirs: Vec::new(), copies: Vec::new() };
    let mut dirs = Vec::new();
    list(root, Path::new(""), fs::read_dir(root)?, &mut s, &mut dirs);
    while let Some(dir) = dirs.pop() {
        match fs::read_dir(root.join(&dir)) {
            Ok(rd) => list(root, &dir, rd, &mut s, &mut dirs),
            Err(e) => {
                s.skipped.push((dir.clone(), e.to_string()));
                s.skipped_dirs.push(dir);
            }
        }
    }
    s.files.sort_by(|a, b| a.0.cmp(&b.0));
    s.skipped.sort();
    s.skipped_dirs.sort();
    s.copies.sort();
    Ok(s)
}

/// The entries of the folder `dir`: notes and copies into `s`, folders to visit into `dirs`.
fn list(root: &Path, dir: &Path, entries: fs::ReadDir, s: &mut Scan, dirs: &mut Vec<PathBuf>) {
    for e in entries {
        let e = match e {
            Ok(e) => e,
            Err(err) => {
                s.skipped.push((dir.to_path_buf(), err.to_string()));
                s.skipped_dirs.push(dir.to_path_buf());
                break;
            }
        };
        let rel = dir.join(e.file_name());
        let kind = match e.file_type() {
            Ok(k) => k,
            Err(err) => {
                // It may be a folder: nothing under it counts as gone.
                s.skipped.push((rel.clone(), err.to_string()));
                s.skipped_dirs.push(rel);
                continue;
            }
        };
        if kind.is_dir() {
            // Nōtrino's own folder (`notrino/` at the root) holds no notes.
            if !e.file_name().to_string_lossy().starts_with('.') && !is_aux(&rel) {
                dirs.push(rel);
            }
        } else {
            // An iCloud stub stands for the file it names while that is in the cloud.
            let name = e.file_name();
            let listed = match name.to_str().and_then(cloud::icloud_stub_of) {
                Some(of) => match fs::symlink_metadata(root.join(dir).join(of)) {
                    Err(e) if e.kind() == io::ErrorKind::NotFound => dir.join(of),
                    _ => continue,
                },
                None => rel.clone(),
            };
            if is_note_file(&listed) {
                match probe(&root.join(&rel)) {
                    Probe::File(stamp) => s.files.push((listed, stamp)),
                    Probe::Unreadable(why) => s.skipped.push((listed, why)),
                    Probe::Gone | Probe::NotANote | Probe::Respelled(_) => {}
                }
            } else if !listed.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.'))
                && copy_name(&listed).is_some()
                && matches!(probe(&root.join(&rel)), Probe::File(_))
            {
                s.copies.push(listed);
            }
        }
    }
}

/// `Ok` when `root` reads as the notes folder: it can be listed, and its hidden folder (`hidden::DIR`, or an older
/// version's `hidden::LEGACY_DIR`) is there. An unmounted volume would read as every note gone: its root can't be
/// listed, or it is the mountpoint left behind, which lists fine, empty.
fn check_root(root: &Path) -> io::Result<()> {
    fs::read_dir(root)?;
    if [hidden::DIR, hidden::LEGACY_DIR].iter().any(|h| fs::symlink_metadata(root.join(h)).is_ok()) {
        return Ok(());
    }
    Err(io::Error::new(io::ErrorKind::NotFound, format!("{} has no {} folder (an unmounted volume?)", root.display(), hidden::DIR)))
}

/// Poison-tolerant: a panic elsewhere must not stop the index from following the folder.
fn lock(index: &Mutex<Index>) -> MutexGuard<'_, Index> {
    index.lock().unwrap_or_else(|e| e.into_inner())
}

/// `prepare`, then `commit`.
pub fn reconcile(index: &Mutex<Index>, store: &NoteStore, scope: Scope) -> Result<Report, IndexError> {
    reconcile_with(index, store, scope, &|_, _| {})
}

/// `reconcile`, telling `progress(done, total)` how far it is, in files read of the `total` to read: `(0, total)` once
/// `prepare` knows them, then after every `BATCH` files read short of the total, and `(total, total)` only once the
/// last batch is committed. An `Err` ends it without that last call.
pub fn reconcile_with(index: &Mutex<Index>, store: &NoteStore, scope: Scope, progress: &dyn Fn(usize, usize)) -> Result<Report, IndexError> {
    let plan = prepare(index, store, scope, progress)?;
    let total = plan.to_read;
    let report = commit(index, store, plan)?;
    progress(total, total);
    Ok(report)
}

impl Plan {
    /// Plans the stand-in at `rel`, never read: its listing (`stand_in_of`) to upsert, and a fetch; a removal when
    /// it's gone, else a skip.
    fn stand_in(&mut self, root: &Path, rel: &Path) {
        match stand_in_of(root, rel) {
            Ok(n) => {
                self.upserts.push(n);
                self.fetch.push(rel.to_path_buf());
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => self.removes.push(rel.to_path_buf()),
            Err(e) => self.skipped.push((rel.to_path_buf(), e.to_string())),
        }
    }

    /// Reads `rel` into the plan: a note to upsert, a removal when it's gone, else a skip.
    fn read(&mut self, store: &NoteStore, rel: &Path) {
        match read_note(store, rel) {
            Ok(n) => self.upserts.push(n),
            Err(e) if e.kind() == io::ErrorKind::NotFound => self.removes.push(rel.to_path_buf()),
            Err(e) => self.skipped.push((rel.to_path_buf(), e.to_string())),
        }
    }

    /// Reads each of `rels` into the plan (`read`), telling `progress` as `reconcile_with` says.
    fn read_all(&mut self, store: &NoteStore, rels: &[&Path], progress: &dyn Fn(usize, usize)) {
        let total = rels.len();
        self.to_read = total;
        progress(0, total);
        for (i, rel) in rels.iter().enumerate() {
            self.read(store, rel);
            let done = i + 1;
            if done % BATCH == 0 && done < total {
                progress(done, total);
            }
        }
    }
}

/// What to change, read without the index lock (held only to read `Index::stamps`, `Index::downloading` and
/// `Index::holds_text`). For `All`, the notes whose stamp differs from the index's, or whose row is `downloading`, are
/// read, a note gone from disk is removed unless its path was skipped or lies under a folder in `skipped_dirs`, and the
/// copies found are kept for the report. For either scope a stand-in is never read: its row keeps the text it holds,
/// else it is listed from its name (`Plan::stand_in`; a `downloading` row whose stamp is the same is only fetched).
/// For either scope a root that isn't the notes folder (`check_root`: it can't be listed, or its hidden folder is
/// missing) is an `Err`, and nothing changes. A note that can't be read is skipped and keeps its row. `progress` hears
/// of the reads (`reconcile_with`).
pub(crate) fn prepare(index: &Mutex<Index>, store: &NoteStore, scope: Scope, progress: &dyn Fn(usize, usize)) -> Result<Plan, IndexError> {
    let root = store.root();
    // An unmounted volume reads as every path gone: a root that isn't the notes folder changes nothing.
    check_root(root)?;
    let mut plan = Plan { upserts: Vec::new(), removes: Vec::new(), skipped: Vec::new(), to_read: 0, copies: Vec::new(), fetch: Vec::new() };
    match scope {
        Scope::All => {
            let (known, waiting) = {
                let ix = lock(index);
                (ix.stamps()?, ix.downloading()?)
            };
            let scan = scan(root)?;
            let mut changed = Vec::new();
            for (rel, stamp) in &scan.files {
                let same = known.get(rel) == Some(stamp);
                // A `downloading` row is looked at whatever its stamp: its note may have arrived.
                if same && !waiting.contains(rel) {
                    continue;
                }
                if !store.is_stand_in(&root.join(rel)) {
                    changed.push(rel.as_path());
                    continue;
                }
                // Never read here. A row that holds the note's text (the system evicted it) stays as it is; a
                // `downloading` row with this stamp is only asked for again; any other is listed from the stand-in.
                let holds_text = known.contains_key(rel) && !waiting.contains(rel);
                if same {
                    plan.fetch.push(rel.clone());
                } else if !holds_text {
                    plan.stand_in(root, rel);
                }
            }
            plan.read_all(store, &changed, progress);
            let on_disk: HashSet<&Path> = scan.files.iter().map(|(p, _)| p.as_path()).collect();
            let unread: HashSet<&Path> = scan.skipped.iter().map(|(p, _)| p.as_path()).collect();
            let mut gone: Vec<PathBuf> = known
                .into_keys()
                .filter(|p| !on_disk.contains(p.as_path()) && !unread.contains(p.as_path()))
                .filter(|p| !scan.skipped_dirs.iter().any(|d| p.starts_with(d)))
                .collect();
            gone.sort();
            plan.removes.extend(gone);
            plan.skipped.extend(scan.skipped);
            plan.copies = scan.copies;
        }
        Scope::Paths(paths) => {
            let paths: BTreeSet<&PathBuf> = paths.iter().filter(|p| !p.is_absolute() && is_note_file(p)).collect();
            let mut read = BTreeSet::new();
            for rel in paths {
                match probe_listed(root, rel) {
                    Probe::File(_) => {
                        read.insert(rel.clone());
                    }
                    // The edit is the listed file's: it is read under that spelling, and a row under
                    // the given one (a rename by case alone) goes.
                    Probe::Respelled(listed) if is_note_file(&listed) => {
                        plan.removes.push(rel.clone());
                        read.insert(listed);
                    }
                    // An iCloud stub in its place: in the cloud, not gone.
                    Probe::Gone if store.is_stand_in(&root.join(rel)) => {
                        read.insert(rel.clone());
                    }
                    // Listed under a name that isn't a note's (`x.MD`), it's no note, as in `scan`.
                    Probe::Respelled(_) | Probe::Gone | Probe::NotANote => plan.removes.push(rel.clone()),
                    Probe::Unreadable(why) => plan.skipped.push((rel.clone(), why)),
                }
            }
            let (stand_ins, rels): (Vec<&Path>, Vec<&Path>) =
                read.iter().map(PathBuf::as_path).partition(|rel| store.is_stand_in(&root.join(rel)));
            if !stand_ins.is_empty() {
                let kept: Vec<bool> = {
                    let ix = lock(index);
                    stand_ins.iter().map(|rel| ix.holds_text(rel)).collect::<Result<_, _>>()?
                };
                for (rel, kept) in stand_ins.into_iter().zip(kept) {
                    if !kept {
                        plan.stand_in(root, rel);
                    }
                }
            }
            plan.read_all(store, &rels, progress);
        }
    }
    Ok(plan)
}

enum Item {
    Upsert(ParsedNote),
    Remove(PathBuf),
}

impl Item {
    fn rel(&self) -> &Path {
        match self {
            Item::Upsert(n) => &n.rel_path,
            Item::Remove(rel) => rel,
        }
    }
}

/// A note's OCR as read for the index, without its lock (`read_ocr`).
#[derive(Clone, Debug)]
pub struct OcrRead {
    /// The sidecars' text (`NoteStore::local_ocr_text`); `None` when a sidecar is a stand-in, never read.
    pub text: Option<String>,
    /// The screenshots still waiting for OCR (`NoteStore::pending_ocr`).
    pub pending: usize,
    /// Each sidecar's stamp and each failure marker's, in attachment order; `None`: no file.
    pub stamps: Vec<Option<Stamp>>,
}

/// The stamp of the file at `abs`, through file links; `None` when it can't be stat'ed.
fn stamp_at(abs: &Path) -> Option<Stamp> {
    folder_gate(abs);
    FileMeta::of(&fs::metadata(abs).ok()?).ok().map(|m| m.stamp())
}

/// The stamp of the note at `rel`, or of its iCloud stub when the file isn't there (as `stand_in_of` reads it).
fn note_stamp(root: &Path, rel: &Path) -> Option<Stamp> {
    let abs = root.join(rel);
    folder_gate(&abs);
    match fs::metadata(&abs) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => stamp_at(&cloud::icloud_stub(&abs)?),
        meta => FileMeta::of(&meta.ok()?).ok().map(|m| m.stamp()),
    }
}

/// The stamps of `n`'s OCR files: each screenshot's sidecar, then its failure marker (`NoteStore::ocr_marker`).
fn ocr_stamps(store: &NoteStore, n: &ParsedNote) -> Vec<Option<Stamp>> {
    let mut stamps = Vec::new();
    for a in &n.attachments {
        if let Some(side) = a.ocr.as_ref().and_then(|o| store.attachment_path(&n.rel_path, o)) {
            stamps.push(stamp_at(&side));
        }
        if let Some((_, marker)) = store.ocr_marker(&n.rel_path, a) {
            stamps.push(stamp_at(&marker));
        }
    }
    stamps
}

/// `n`'s OCR text and pending count, read for the index with no lock: file reads and stats only. The stamps come
/// first, so a sidecar written after them shows under the lock (`same_stamps`). An OCR sidecar that is a stand-in is
/// never read (`NoteStore::local_ocr_text`).
pub fn read_ocr(store: &NoteStore, n: &ParsedNote) -> OcrRead {
    let stamps = ocr_stamps(store, n);
    OcrRead { text: store.local_ocr_text(n), pending: store.pending_ocr(n).len(), stamps }
}

/// Whether what was read for `n` still holds: the note's file has `n.stamp` (an iCloud stub's, for a stand-in listed
/// from one), and every OCR sidecar and failure marker has its stamp in `read`. Stats only: the one re-check under the
/// index lock, before a write of what was read (`commit`, and the app's reindex after a save).
pub fn same_stamps(store: &NoteStore, n: &ParsedNote, read: &OcrRead) -> bool {
    note_stamp(store.root(), &n.rel_path) == Some(n.stamp) && ocr_stamps(store, n) == read.stamps
}

/// `n` with its OCR text and pending count, as `Index::apply` takes it: `ocr.text`, or, when a sidecar was a stand-in,
/// the OCR text the row at `n`'s path holds (`Index::indexed_ocr`), so search still finds it; with no row, there is
/// none.
pub fn place_read(ix: &Index, n: ParsedNote, ocr: OcrRead) -> Result<(ParsedNote, String, usize), IndexError> {
    let text = match ocr.text {
        Some(text) => text,
        None => ix.indexed_ocr(&n.rel_path)?.unwrap_or_default(),
    };
    Ok((n, text, ocr.pending))
}

/// `read_ocr`, then `place_read`: `n` with its OCR text and pending count, as `Index::apply` takes it.
pub fn with_ocr(ix: &Index, store: &NoteStore, n: ParsedNote) -> Result<(ParsedNote, String, usize), IndexError> {
    let ocr = read_ocr(store, &n);
    place_read(ix, n, ocr)
}

/// Puts `n` in `ups` (`place_read`), unless it is a stand-in's listing and the row at its path holds the note's text
/// (`Index::holds_text`): that row stays as it is.
fn place(ix: &Index, n: ParsedNote, ocr: OcrRead, ups: &mut Vec<(ParsedNote, String, usize)>) -> Result<(), IndexError> {
    if !(n.downloading && ix.holds_text(&n.rel_path)?) {
        ups.push(place_read(ix, n, ocr)?);
    }
    Ok(())
}

/// A write `commit` decided before the lock, from what it read then (`decide`).
enum Write {
    /// The note, read, to upsert (`place`).
    Place(ParsedNote, OcrRead),
    /// The row at the item's path goes, if there is one.
    Remove(Item),
}

impl Write {
    fn rel(&self) -> &Path {
        match self {
            Write::Place(n, _) => &n.rel_path,
            Write::Remove(item) => item.rel(),
        }
    }

    /// The item to look at again, at the back of the queue.
    fn into_item(self) -> Item {
        match self {
            Write::Place(n, _) => Item::Upsert(n),
            Write::Remove(item) => item,
        }
    }
}

/// What `item` comes to, read now, with no lock: its stat (`probe_listed`, which `seen` keeps for the re-check), a
/// note read again whose stamp changed since `prepare`, and the OCR of a note to upsert (`read_ocr`). `None` when it
/// writes nothing: a skip (into `skipped`), or a removal whose file is back.
fn decide(store: &NoteStore, item: Item, skipped: &mut Vec<(PathBuf, String)>) -> Option<(Probe, Write)> {
    let root = store.root();
    let rel = item.rel().to_path_buf();
    let abs = root.join(&rel);
    let seen = probe_listed(root, &rel);
    let write = match (item, &seen) {
        (Item::Upsert(n), Probe::File(stamp)) if *stamp == n.stamp => {
            let ocr = read_ocr(store, &n);
            Write::Place(n, ocr)
        }
        // In the cloud now (a stand-in, or an iCloud stub in its place): never read here; what `prepare` made of it
        // stands.
        (Item::Upsert(n), Probe::File(_) | Probe::Gone) if store.is_stand_in(&abs) => {
            let ocr = read_ocr(store, &n);
            Write::Place(n, ocr)
        }
        // Saved since `prepare` read it: read it again.
        (Item::Upsert(n), Probe::File(_)) => match read_note(store, &rel) {
            Ok(fresh) => {
                let ocr = read_ocr(store, &fresh);
                Write::Place(fresh, ocr)
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Write::Remove(Item::Upsert(n)),
            Err(e) => {
                skipped.push((rel, e.to_string()));
                return None;
            }
        },
        // Back since `prepare`: the removal is dropped. A path that holds no note (`notrino/…`, which an older
        // version indexed) still goes.
        (Item::Remove(_), Probe::File(_)) if is_note_file(&rel) => return None,
        (Item::Remove(_), Probe::Gone) if store.is_stand_in(&abs) => return None,
        (item @ Item::Remove(_), Probe::File(_)) => Write::Remove(item),
        // Listed under another spelling now: renamed since `prepare` (its own event reads the new spelling), or the
        // stale spelling `prepare` meant to remove.
        (item, Probe::Gone | Probe::NotANote | Probe::Respelled(_)) => Write::Remove(item),
        (_, Probe::Unreadable(why)) => {
            skipped.push((rel, why.clone()));
            return None;
        }
    };
    Some((seen, write))
}

/// Applies `plan`, `BATCH` items per lock and transaction (`Index::apply`).
///
/// Each batch is read with no lock (`decide`): each file is stat'ed again (`probe_listed`); a note whose stamp changed
/// since `prepare` is read again, unless it is a stand-in now (`NoteStore::is_stand_in`, never read: what `prepare`
/// made of it stands); a removal whose file is back, or whose iCloud stub is there, is dropped; and each note's OCR is
/// read (`read_ocr`). Then the root is checked (`check_root`): a root that isn't the notes folder is an `Err`, and it
/// and the batches after it change nothing.
///
/// Under the lock there is only the re-check and the write. Each item is stat'ed again: when its `probe_listed` and its
/// stamps (`same_stamps`) are as read, what was decided is written (a stand-in's listing never replaces a row that
/// holds its note's text: `place`). Otherwise something landed in between (a save, an OCR result, a root unmounted):
/// the item goes to the back of the queue to be read again, once; the second time it goes in `Report::left`, unwritten.
pub(crate) fn commit(index: &Mutex<Index>, store: &NoteStore, plan: Plan) -> Result<Report, IndexError> {
    let root = store.root();
    let mut report = Report { skipped: plan.skipped, copies: plan.copies, fetch: plan.fetch, ..Default::default() };
    // Each item, with whether it was put back already.
    let mut queue: VecDeque<(Item, bool)> =
        plan.upserts.into_iter().map(Item::Upsert).chain(plan.removes.into_iter().map(Item::Remove)).map(|i| (i, false)).collect();
    while !queue.is_empty() {
        let batch: Vec<(Item, bool)> = queue.drain(..BATCH.min(queue.len())).collect();
        let mut ready = Vec::new();
        for (item, again) in batch {
            if let Some((seen, write)) = decide(store, item, &mut report.skipped) {
                ready.push((seen, write, again));
            }
        }
        // A root gone since `prepare` (an unmounted volume) reads as every note gone. Checked after the reads, so a
        // root that went during them is caught; one that goes after shows under the lock as changed stamps.
        check_root(root)?;
        #[cfg(test)]
        BEFORE_LOCK.with(|h| if let Some(f) = h.borrow_mut().as_mut() { f() });
        let mut ix = lock(index);
        let (mut ups, mut rms) = (Vec::new(), Vec::new());
        for (seen, write, again) in ready {
            let rel = write.rel().to_path_buf();
            let holds = probe_listed(root, &rel) == seen
                && match &write {
                    Write::Place(n, ocr) => same_stamps(store, n, ocr),
                    Write::Remove(_) => true,
                };
            match write {
                _ if !holds && again => report.left.push(rel),
                w if !holds => queue.push_back((w.into_item(), true)),
                Write::Place(n, ocr) => place(&ix, n, ocr, &mut ups)?,
                Write::Remove(_) => {
                    if ix.id_for_path(&rel)?.is_some() {
                        rms.push(rel);
                    }
                }
            }
        }
        if ups.is_empty() && rms.is_empty() {
            continue;
        }
        ix.apply(&ups, &rms)?;
        report.batches += 1;
        report.upserted += ups.len();
        report.removed += rms.len();
    }
    if !report.left.is_empty() {
        log::info!("{} notes changed while read, left for the next look: {:?}", report.left.len(), report.left);
    }
    Ok(report)
}

#[cfg(test)]
thread_local! {
    /// Run by `commit` on this thread after each batch's reads, before its lock: a test's save or OCR result lands there.
    static BEFORE_LOCK: std::cell::RefCell<Option<Box<dyn FnMut()>>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures;
    use crate::fsutil::hex_hash;
    use crate::history::{History, Source};
    use crate::note::{derived_id, note_key};
    use std::sync::Arc;
    use std::time::Duration;

    fn setup() -> (tempfile::TempDir, NoteStore, Mutex<Index>) {
        let d = tempfile::tempdir().unwrap();
        let s = NoteStore::open(d.path()).unwrap();
        let ix = Index::open(&d.path().join(crate::hidden::DIR).join("index.db")).unwrap();
        (d, s, Mutex::new(ix))
    }

    fn w(d: &tempfile::TempDir, rel: &str, text: &str) {
        let p = d.path().join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn one_unreadable_file_is_skipped_not_fatal() {
        use std::os::unix::fs::PermissionsExt;
        let (d, s, ix) = setup();
        for i in 0..3 {
            w(&d, &format!("n{i}.md"), fixtures::BLOCK_LISTS);
        }
        w(&d, "locked.md", "x");
        fs::set_permissions(d.path().join("locked.md"), fs::Permissions::from_mode(0o000)).unwrap();
        std::os::unix::fs::symlink("loop.md", d.path().join("loop.md")).unwrap();
        let fifo = std::ffi::CString::new(d.path().join("fifo.md").to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o644) }, 0);
        // Running as root, the mode isn't enforced and `locked.md` reads.
        let enforced = fs::read(d.path().join("locked.md")).is_err();
        let r = ix.lock().unwrap().rebuild_report(&s);
        fs::set_permissions(d.path().join("locked.md"), fs::Permissions::from_mode(0o644)).unwrap();
        let r = r.unwrap();
        assert_eq!(r.upserted, 3 + usize::from(!enforced), "{r:?}");
        assert!(r.skipped.iter().any(|(p, _)| p == Path::new("loop.md")), "{r:?}");
        if enforced {
            assert!(r.skipped.iter().any(|(p, _)| p == Path::new("locked.md")), "{r:?}");
        }
    }

    #[test]
    fn the_notrino_folder_holds_no_notes() {
        assert!(!is_note_file(Path::new("notrino/projects/x.md")));
        assert!(!is_note_file(Path::new("Notrino/a.md")));
        assert!(is_note_file(Path::new("notes/notrino/a.md")));
        let (d, _s, _ix) = setup();
        w(&d, "notrino/projects/note-app.md", "---\nnotrino_match: note_app\n---\n");
        w(&d, "notrino/projects/dismissed.md", "---\nnotrino_dismissed: [x]\n---\n");
        w(&d, "n.md", "a note");
        w(&d, "notes/notrino/a.md", "a note in a folder of that name");
        let files: Vec<PathBuf> = scan(d.path()).unwrap().files.into_iter().map(|(p, _)| p).collect();
        assert_eq!(files, [PathBuf::from("n.md"), Path::new("notes").join("notrino").join("a.md")]);
    }

    #[test]
    fn a_note_indexed_under_notrino_goes_at_the_next_catch_up() {
        let (d, s, ix) = setup();
        let rel = Path::new("notrino").join("old.md");
        w(&d, "notrino/old.md", "indexed by a version that read the folder");
        w(&d, "n.md", "a note");
        // An index written before `notrino/` held no notes.
        let (old, _) = read_lenient(&d.path().join(&rel), &rel).unwrap();
        ix.lock().unwrap().upsert(&old, "").unwrap();
        assert!(ix.lock().unwrap().stamps().unwrap().contains_key(&rel));
        let r = reconcile(&ix, &s, Scope::All).unwrap();
        assert_eq!((r.upserted, r.removed), (1, 1), "{r:?}");
        let known = ix.lock().unwrap().stamps().unwrap();
        assert_eq!(known.into_keys().collect::<Vec<_>>(), [PathBuf::from("n.md")]);
        assert!(d.path().join(&rel).is_file(), "the file stays");
    }

    #[test]
    fn catch_up_reads_only_what_changed() {
        let (d, s, ix) = setup();
        for i in 0..5 {
            w(&d, &format!("n{i}.md"), &format!("note {i}"));
        }
        reconcile(&ix, &s, Scope::All).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        w(&d, "n1.md", "changed okapi");
        w(&d, "Daily/2026-11-08.md", fixtures::BLOCK_MAP);
        fs::remove_file(d.path().join("n2.md")).unwrap();
        let r = reconcile(&ix, &s, Scope::All).unwrap();
        assert_eq!((r.upserted, r.removed), (2, 1), "{r:?}");
        assert_eq!(ix.lock().unwrap().search("okapi", 5).unwrap().len(), 1);
        assert_eq!(reconcile(&ix, &s, Scope::All).unwrap().upserted, 0, "nothing changed: nothing read");
    }

    #[cfg(unix)]
    #[test]
    fn a_content_change_with_a_restored_mtime_is_still_caught() {
        let (d, s, ix) = setup();
        w(&d, "n.md", "aaaa");
        reconcile(&ix, &s, Scope::All).unwrap();
        let p = d.path().join("n.md");
        let old = fs::metadata(&p).unwrap().modified().unwrap();
        std::thread::sleep(Duration::from_millis(20));
        fs::write(&p, "bbbb").unwrap();
        fs::File::options().write(true).open(&p).unwrap().set_modified(old).unwrap();
        assert_eq!(fs::metadata(&p).unwrap().modified().unwrap(), old, "same mtime, same size");
        assert_eq!(reconcile(&ix, &s, Scope::All).unwrap().upserted, 1);
    }

    #[cfg(unix)]
    #[test]
    fn notes_under_an_unreadable_folder_are_kept() {
        use std::os::unix::fs::PermissionsExt;
        let (d, s, ix) = setup();
        w(&d, "Work/a.md", "okapi at work");
        reconcile(&ix, &s, Scope::All).unwrap();
        let work = d.path().join("Work");
        fs::set_permissions(&work, fs::Permissions::from_mode(0o000)).unwrap();
        // Running as root, the mode isn't enforced and the folder reads.
        let enforced = fs::read_dir(&work).is_err();
        let r = reconcile(&ix, &s, Scope::All);
        fs::set_permissions(&work, fs::Permissions::from_mode(0o755)).unwrap();
        if !enforced {
            return;
        }
        let r = r.unwrap();
        assert_eq!(r.removed, 0, "{r:?}");
        assert!(r.skipped.iter().any(|(p, _)| p == Path::new("Work")), "{r:?}");
        assert_eq!(ix.lock().unwrap().search("okapi", 5).unwrap().len(), 1);
    }

    /// A note whose file can't be stat'ed (a link loop) or read keeps its row; a note gone beside it
    /// is still removed.
    #[cfg(unix)]
    #[test]
    fn an_unreadable_note_keeps_its_row() {
        use std::os::unix::fs::PermissionsExt;
        let (d, s, ix) = setup();
        w(&d, "a.md", "okapi");
        w(&d, "b.md", "zebra");
        w(&d, "c.md", "walrus");
        reconcile(&ix, &s, Scope::All).unwrap();
        fs::remove_file(d.path().join("a.md")).unwrap();
        std::os::unix::fs::symlink("a.md", d.path().join("a.md")).unwrap();
        fs::remove_file(d.path().join("b.md")).unwrap();
        // The mode change moves ctime, so the catch-up reads `c.md` again.
        fs::set_permissions(d.path().join("c.md"), fs::Permissions::from_mode(0o000)).unwrap();
        let enforced = fs::read(d.path().join("c.md")).is_err();
        let r = reconcile(&ix, &s, Scope::All);
        fs::set_permissions(d.path().join("c.md"), fs::Permissions::from_mode(0o644)).unwrap();
        let r = r.unwrap();
        assert_eq!(r.removed, 1, "{r:?}");
        assert!(r.skipped.iter().any(|(p, _)| p == Path::new("a.md")), "{r:?}");
        if enforced {
            assert!(r.skipped.iter().any(|(p, _)| p == Path::new("c.md")), "{r:?}");
        }
        let ix = ix.lock().unwrap();
        assert_eq!(ix.search("okapi", 5).unwrap().len(), 1);
        assert_eq!(ix.search("walrus", 5).unwrap().len(), 1);
        assert!(ix.search("zebra", 5).unwrap().is_empty());
    }

    #[test]
    fn a_missing_root_changes_nothing() {
        let (d, s, _) = setup();
        // An index the move doesn't take with it: Windows can't move a folder with a file open in it.
        let ix = Mutex::new(Index::open(Path::new(":memory:")).unwrap());
        w(&d, "n.md", "x");
        reconcile(&ix, &s, Scope::All).unwrap();
        let gone = d.path().with_file_name(format!("{}-gone", d.path().file_name().unwrap().to_string_lossy()));
        fs::rename(d.path(), &gone).unwrap();
        let r = reconcile(&ix, &s, Scope::All);
        fs::rename(&gone, d.path()).unwrap();
        assert!(r.is_err(), "{r:?}");
        assert_eq!(ix.lock().unwrap().recent(None, 5).unwrap().len(), 1);
    }

    /// An unmounted volume reads as every path gone: neither the watcher's paths nor a commit whose root
    /// vanished after `prepare` removes a row.
    #[test]
    fn a_vanished_root_removes_no_row() {
        let (d, s, _) = setup();
        let ix = Mutex::new(Index::open(Path::new(":memory:")).unwrap()); // an index the unmount doesn't take with it
        w(&d, "n.md", "okapi");
        w(&d, "m.md", "zebra");
        reconcile(&ix, &s, Scope::All).unwrap();
        let gone = d.path().with_file_name(format!("{}-gone", d.path().file_name().unwrap().to_string_lossy()));
        let rows = || ix.lock().unwrap().recent(None, 5).unwrap().len();
        // The watcher's paths, with the root gone.
        fs::rename(d.path(), &gone).unwrap();
        let paths = [PathBuf::from("n.md")];
        let r = reconcile(&ix, &s, Scope::Paths(&paths));
        fs::rename(&gone, d.path()).unwrap();
        assert!(r.is_err(), "{r:?}");
        assert_eq!(rows(), 2);
        // A plan made with the root there (one note changed, one gone), committed after it went.
        std::thread::sleep(Duration::from_millis(20));
        w(&d, "n.md", "okapi again");
        fs::remove_file(d.path().join("m.md")).unwrap();
        for scope in [Scope::All, Scope::Paths(&[PathBuf::from("n.md"), PathBuf::from("m.md")])] {
            let plan = prepare(&ix, &s, scope, &|_, _| {}).unwrap();
            fs::rename(d.path(), &gone).unwrap();
            let r = commit(&ix, &s, plan);
            fs::rename(&gone, d.path()).unwrap();
            assert!(r.is_err(), "{r:?}");
            assert_eq!(rows(), 2);
        }
    }

    /// An unmounted volume can leave its mountpoint behind, empty: it lists fine, but without the hidden folder it isn't
    /// the notes folder, and it removes no row, for either scope, at `prepare` or at `commit`. An older version's `.jot`
    /// counts as the hidden folder.
    #[test]
    fn a_root_without_its_hidden_folder_removes_no_row() {
        let (d, s, _) = setup();
        let ix = Mutex::new(Index::open(Path::new(":memory:")).unwrap()); // an index the unmount doesn't take with it
        w(&d, "n.md", "okapi");
        w(&d, "m.md", "zebra");
        reconcile(&ix, &s, Scope::All).unwrap();
        let rows = || ix.lock().unwrap().recent(None, 5).unwrap().len();
        let away = tempfile::tempdir().unwrap();
        let mv = |from: &Path, to: &Path| {
            for e in fs::read_dir(from).unwrap() {
                let e = e.unwrap();
                fs::rename(e.path(), to.join(e.file_name())).unwrap();
            }
        };
        let paths = [PathBuf::from("n.md"), PathBuf::from("m.md")];
        // Unmounted: the root lists, empty.
        mv(d.path(), away.path());
        for scope in [Scope::All, Scope::Paths(&paths)] {
            let r = reconcile(&ix, &s, scope);
            assert!(r.is_err(), "{r:?}");
            assert_eq!(rows(), 2);
        }
        mv(away.path(), d.path());
        // A plan made with the folder there (one note gone), committed after the unmount.
        fs::remove_file(d.path().join("m.md")).unwrap();
        for scope in [Scope::All, Scope::Paths(&paths)] {
            let plan = prepare(&ix, &s, scope, &|_, _| {}).unwrap();
            mv(d.path(), away.path());
            let r = commit(&ix, &s, plan);
            mv(away.path(), d.path());
            assert!(r.is_err(), "{r:?}");
            assert_eq!(rows(), 2);
        }
        fs::rename(d.path().join(crate::hidden::DIR), d.path().join(crate::hidden::LEGACY_DIR)).unwrap();
        assert_eq!(reconcile(&ix, &s, Scope::All).unwrap().removed, 1, "a .jot is the hidden folder too");
    }

    #[test]
    fn a_save_landing_mid_catch_up_is_not_overwritten() {
        let (d, s, ix) = setup();
        w(&d, "n.md", "first");
        reconcile(&ix, &s, Scope::All).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        w(&d, "n.md", "second");
        let plan = prepare(&ix, &s, Scope::All, &|_, _| {}).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        w(&d, "n.md", "third zebra"); // the app saves and indexes it
        let n = s.read(Path::new("n.md")).unwrap();
        ix.lock().unwrap().upsert_pending(&n, "", 0).unwrap();
        commit(&ix, &s, plan).unwrap();
        assert_eq!(ix.lock().unwrap().search("zebra", 5).unwrap().len(), 1);
    }

    #[test]
    fn a_paths_reconcile_rereads_a_note_whose_stamp_did_not_change() {
        let (d, s, ix) = setup();
        let at = chrono::DateTime::parse_from_rfc3339("2026-11-08T09:00:00-08:00").unwrap();
        let shot = crate::store::NewAttachment::Screenshot { png: std::sync::Arc::new(b"PNG".to_vec().into()), captured: at };
        let r = s.create("a screenshot", &[shot], None, at).unwrap();
        reconcile(&ix, &s, Scope::All).unwrap();
        assert!(ix.lock().unwrap().search("okapi", 5).unwrap().is_empty());
        // An OCR sidecar written outside: the note's own stamp doesn't change.
        let n = s.read(&r.rel_path).unwrap();
        let side = d.path().join(r.rel_path.parent().unwrap()).join(n.attachments[0].ocr.as_ref().unwrap());
        fs::write(side, "an okapi in the picture").unwrap();
        assert_eq!(reconcile(&ix, &s, Scope::All).unwrap().upserted, 0);
        let paths = [r.rel_path.clone()];
        assert_eq!(reconcile(&ix, &s, Scope::Paths(&paths)).unwrap().upserted, 1);
        assert_eq!(ix.lock().unwrap().search("okapi", 5).unwrap().len(), 1);
        // A given path that is gone is removed.
        fs::remove_file(d.path().join(&r.rel_path)).unwrap();
        assert_eq!(reconcile(&ix, &s, Scope::Paths(&paths)).unwrap().removed, 1);
        assert!(ix.lock().unwrap().recent(None, 5).unwrap().is_empty());
    }

    /// The OCR job writes a sidecar and reindexes the note between `prepare` and `commit`; the note's own
    /// stamp doesn't change, so the plan's OCR text must not be what `commit` writes.
    #[test]
    fn an_ocr_reindex_mid_catch_up_is_not_overwritten() {
        let (_d, s, ix) = setup();
        let at = chrono::DateTime::parse_from_rfc3339("2026-11-08T09:00:00-08:00").unwrap();
        let shot = crate::store::NewAttachment::Screenshot { png: std::sync::Arc::new(b"PNG".to_vec().into()), captured: at };
        let r = s.create("a screenshot", &[shot], None, at).unwrap();
        let paths = [r.rel_path.clone()];
        let plan = prepare(&ix, &s, Scope::Paths(&paths), &|_, _| {}).unwrap();
        // The OCR job: the sidecar, then a reindex under the lock.
        let n = s.read(&r.rel_path).unwrap();
        s.write_ocr(&r.rel_path, &n.attachments[0], "an okapi in the picture").unwrap();
        ix.lock().unwrap().upsert_pending(&n, &s.ocr_text(&n), s.pending_ocr(&n).len()).unwrap();
        commit(&ix, &s, plan).unwrap();
        let ix = ix.lock().unwrap();
        assert_eq!(ix.search("okapi", 5).unwrap().len(), 1);
        assert!(ix.ocr_pending().unwrap().is_empty());
    }

    /// Sets the hook `commit` runs after each batch's reads, before its lock (`BEFORE_LOCK`).
    fn before_lock(f: impl FnMut() + 'static) {
        BEFORE_LOCK.with(|h| *h.borrow_mut() = Some(Box::new(f)));
    }

    /// A save lands between a batch's reads and its lock: what the batch read is never written. The note goes to the
    /// back of the queue, is read again, and the index holds its newest text.
    #[test]
    fn a_change_between_the_read_and_the_lock_is_never_written_stale() {
        let (d, s, ix) = setup();
        w(&d, "n.md", "first okapi");
        reconcile(&ix, &s, Scope::All).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        w(&d, "n.md", "second walrus");
        let plan = prepare(&ix, &s, Scope::All, &|_, _| {}).unwrap();
        let (path, mut once) = (d.path().join("n.md"), true);
        before_lock(move || {
            if std::mem::take(&mut once) {
                fs::write(&path, "third zebra").unwrap(); // the app saves it
            }
        });
        let r = commit(&ix, &s, plan).unwrap();
        let found = |q: &str| ix.lock().unwrap().search(q, 5).unwrap().len();
        assert_eq!((found("zebra"), found("walrus")), (1, 0));
        assert!(r.left.is_empty(), "{r:?}");
    }

    /// A note that changes between every read and its lock goes to the back of the queue once, then is left for the
    /// watcher or the next rescan: the commit ends, and its row is as it was.
    #[test]
    fn a_note_that_keeps_changing_is_left_not_looped() {
        let (d, s, ix) = setup();
        w(&d, "n.md", "first okapi");
        reconcile(&ix, &s, Scope::All).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        w(&d, "n.md", "second walrus");
        let plan = prepare(&ix, &s, Scope::All, &|_, _| {}).unwrap();
        let (path, runs) = (d.path().join("n.md"), std::rc::Rc::new(std::cell::Cell::new(0)));
        let ran = runs.clone();
        before_lock(move || {
            ran.set(ran.get() + 1);
            fs::write(&path, "zebra ".repeat(ran.get())).unwrap(); // a new size each time
        });
        let r = commit(&ix, &s, plan).unwrap();
        assert_eq!((r.left.clone(), runs.get(), r.upserted), (vec![PathBuf::from("n.md")], 2, 0), "{r:?}");
        let found = |q: &str| ix.lock().unwrap().search(q, 5).unwrap().len();
        assert_eq!((found("okapi"), found("walrus"), found("zebra")), (1, 0, 0), "the row is as it was");
    }

    /// The OCR job writes a sidecar and reindexes the note between a batch's reads and its lock. The note's own stamp
    /// doesn't change: the sidecar's does, and the OCR text the batch read is never written over the job's.
    #[test]
    fn an_ocr_sidecar_written_between_the_read_and_the_lock_is_not_overwritten() {
        let (_d, s, ix) = setup();
        let (s, ix) = (Arc::new(s), Arc::new(ix));
        let at = chrono::DateTime::parse_from_rfc3339("2026-11-08T09:00:00-08:00").unwrap();
        let shot = crate::store::NewAttachment::Screenshot { png: std::sync::Arc::new(b"PNG".to_vec().into()), captured: at };
        let r = s.create("a screenshot", &[shot], None, at).unwrap();
        let paths = [r.rel_path.clone()];
        let plan = prepare(&ix, &s, Scope::Paths(&paths), &|_, _| {}).unwrap();
        let (job_s, job_ix, rel, mut once) = (s.clone(), ix.clone(), r.rel_path.clone(), true);
        before_lock(move || {
            if std::mem::take(&mut once) {
                // The OCR job: the sidecar, then a reindex under the lock.
                let n = job_s.read(&rel).unwrap();
                job_s.write_ocr(&rel, &n.attachments[0], "an okapi in the picture").unwrap();
                job_ix.lock().unwrap().upsert_pending(&n, &job_s.ocr_text(&n), job_s.pending_ocr(&n).len()).unwrap();
            }
        });
        let rep = commit(&ix, &s, plan).unwrap();
        assert!(rep.left.is_empty(), "{rep:?}");
        let ix = ix.lock().unwrap();
        assert_eq!(ix.search("okapi", 5).unwrap().len(), 1);
        assert!(ix.ocr_pending().unwrap().is_empty());
    }

    /// The notes folder goes away after a batch's reads, before its lock (an unmount): the note's stamp changed, so
    /// nothing is written or removed, and the next batch finds the root gone.
    #[test]
    fn a_root_gone_before_the_lock_removes_no_row() {
        let (d, s, _) = setup();
        let ix = Mutex::new(Index::open(Path::new(":memory:")).unwrap()); // an index the unmount doesn't take with it
        w(&d, "n.md", "okapi");
        w(&d, "m.md", "zebra");
        reconcile(&ix, &s, Scope::All).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        w(&d, "n.md", "okapi again, walrus");
        let plan = prepare(&ix, &s, Scope::All, &|_, _| {}).unwrap();
        let gone = d.path().with_file_name(format!("{}-gone", d.path().file_name().unwrap().to_string_lossy()));
        let (root, away, mut once) = (d.path().to_path_buf(), gone.clone(), true);
        before_lock(move || {
            if std::mem::take(&mut once) {
                fs::rename(&root, &away).unwrap();
            }
        });
        let r = commit(&ix, &s, plan);
        fs::rename(&gone, d.path()).unwrap();
        assert!(r.is_err(), "{r:?}");
        assert_eq!(ix.lock().unwrap().recent(None, 5).unwrap().len(), 2);
        assert!(ix.lock().unwrap().search("walrus", 5).unwrap().is_empty());
    }

    #[test]
    fn a_large_catch_up_commits_in_batches() {
        let (d, s, ix) = setup();
        for i in 0..450 {
            w(&d, &format!("n{i:03}.md"), "x");
        }
        let r = reconcile(&ix, &s, Scope::All).unwrap();
        assert_eq!((r.upserted, r.batches), (450, 3), "{r:?}");
    }

    /// A catch-up of the whole folder through `reconcile_with`, and each `progress` call it made, in order.
    fn with_progress(ix: &Mutex<Index>, s: &NoteStore) -> (Report, Vec<(usize, usize)>) {
        let calls = std::cell::RefCell::new(Vec::new());
        let r = reconcile_with(ix, s, Scope::All, &|done, total| calls.borrow_mut().push((done, total))).unwrap();
        (r, calls.into_inner())
    }

    #[test]
    fn progress_counts_the_files_read_and_ends_at_the_total() {
        let (d, s, ix) = setup();
        for i in 0..450 {
            w(&d, &format!("n{i:03}.md"), "x");
        }
        let (r, calls) = with_progress(&ix, &s);
        assert_eq!(calls, [(0, 450), (200, 450), (400, 450), (450, 450)]);
        assert_eq!(r.upserted, 450, "{r:?}");
    }

    #[test]
    fn progress_with_nothing_to_read_is_zero_of_zero() {
        let (d, s, ix) = setup();
        for i in 0..3 {
            w(&d, &format!("n{i}.md"), "x");
        }
        reconcile(&ix, &s, Scope::All).unwrap();
        let (r, calls) = with_progress(&ix, &s);
        assert_eq!(calls, [(0, 0), (0, 0)]);
        assert_eq!(r.upserted, 0, "{r:?}");
    }

    /// The read helper: the lenient parse for bad front matter and for bytes that aren't UTF-8, and
    /// an error, not a blocked read, for a FIFO.
    #[cfg(unix)]
    #[test]
    fn read_note_is_lenient_and_never_blocks() {
        let (d, s, _ix) = setup();
        w(&d, "bad.md", "---\n: [\n---\nbroken zebra");
        fs::write(d.path().join("bin.md"), b"caf\xe9 okapi").unwrap();
        assert!(read_note(&s, Path::new("bad.md")).unwrap().body.contains("zebra"));
        assert!(read_note(&s, Path::new("bin.md")).unwrap().body.contains("okapi"));
        let fifo = std::ffi::CString::new(d.path().join("fifo.md").to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o644) }, 0);
        assert_eq!(read_note(&s, Path::new("fifo.md")).unwrap_err().kind(), io::ErrorKind::InvalidInput);
        assert_eq!(read_note(&s, Path::new("nope.md")).unwrap_err().kind(), io::ErrorKind::NotFound);
    }

    /// On a case-insensitive volume a name changed by case alone still opens the file under its old
    /// name. The index follows the listing, as a rebuild does: the watcher's paths (it names both),
    /// a catch-up after a rename while closed, and a folder renamed by case each leave one row.
    #[test]
    fn a_rename_by_case_alone_leaves_one_row() {
        let (d, s, ix) = setup();
        w(&d, "Daily/old.md", "okapi");
        if !d.path().join("Daily/OLD.md").exists() {
            return; // a case-sensitive volume: the old name is simply gone
        }
        reconcile(&ix, &s, Scope::All).unwrap();
        let rows = || ix.lock().unwrap().recent(None, 5).unwrap().into_iter().map(|n| n.rel_path).collect::<Vec<_>>();
        let mv = |a: &str, b: &str| fs::rename(d.path().join(a), d.path().join(b)).unwrap();
        mv("Daily/old.md", "Daily/Old.md");
        // As the watcher reports them: OS paths (`\` on Windows), the form the index keeps.
        let paths = [Path::new("Daily").join("old.md"), Path::new("Daily").join("Old.md")];
        reconcile(&ix, &s, Scope::Paths(&paths)).unwrap();
        assert_eq!(rows(), [PathBuf::from("Daily/Old.md")], "the watcher's paths");
        mv("Daily/Old.md", "Daily/oLD.md");
        reconcile(&ix, &s, Scope::All).unwrap();
        assert_eq!(rows(), [PathBuf::from("Daily/oLD.md")], "a catch-up");
        mv("Daily", "daily");
        let paths = [Path::new("Daily").join("oLD.md"), Path::new("daily").join("oLD.md")];
        reconcile(&ix, &s, Scope::Paths(&paths)).unwrap();
        assert_eq!(rows(), [PathBuf::from("daily/oLD.md")], "a folder renamed by case");
        let mut b = Index::open(Path::new(":memory:")).unwrap();
        b.rebuild(&s).unwrap();
        assert_eq!(ix.lock().unwrap().dump().unwrap(), b.dump().unwrap());
    }

    /// A path reported under a spelling the folder doesn't list (another case, or NFC for an NFD
    /// name) opens the file on a case- and normalization-insensitive volume. Its edit is indexed
    /// under the listed spelling, never dropped as a removal.
    #[test]
    fn a_path_reported_under_another_spelling_indexes_the_listed_one() {
        let (d, s, ix) = setup();
        let rows = || ix.lock().unwrap().recent(None, 5).unwrap().into_iter().map(|n| n.rel_path).collect::<Vec<_>>();
        let found = |q: &str| ix.lock().unwrap().search(q, 5).unwrap().len();
        let mut checked = 0;
        // (listed, reported): case, a folder's case, then NFD on disk reported as NFC.
        for (listed, reported) in [("Daily/Old.md", "Daily/old.md"), ("Work/n.md", "work/n.md"), ("Inbox/cafe\u{301}.md", "Inbox/caf\u{e9}.md")] {
            w(&d, listed, "okapi");
            if !d.path().join(reported).exists() {
                fs::remove_file(d.path().join(listed)).unwrap();
                continue; // a volume that tells these spellings apart
            }
            reconcile(&ix, &s, Scope::All).unwrap();
            std::thread::sleep(Duration::from_millis(20));
            w(&d, reported, "zebra"); // the edit, through the other spelling
            let paths = [PathBuf::from(reported)];
            let r = reconcile(&ix, &s, Scope::Paths(&paths)).unwrap();
            assert_eq!((r.upserted, r.removed, found("zebra")), (1, 0, 1), "{listed}: {r:?}");
            assert_eq!(rows(), [PathBuf::from(listed)], "{listed}");
            fs::remove_file(d.path().join(listed)).unwrap();
            reconcile(&ix, &s, Scope::All).unwrap();
            checked += 1;
        }
        eprintln!("spellings checked: {checked} of 3");
        // Listed under a name that isn't a note's (`.MD`): nothing is indexed, as a rebuild indexes nothing.
        w(&d, "Inbox/x.MD", "walrus");
        if d.path().join("Inbox/x.md").exists() {
            let paths = [PathBuf::from("Inbox/x.md")];
            let r = reconcile(&ix, &s, Scope::Paths(&paths)).unwrap();
            assert_eq!((found("walrus"), r.skipped.len()), (0, 0), "{r:?}");
        }
    }

    /// A batched catch-up ends where a full rebuild does, copies included.
    #[test]
    fn a_catch_up_ends_as_a_rebuild_does() {
        let (d, s, ix) = setup();
        let id = ulid::Ulid::new();
        for f in ["n.md", "n 2.md", "Inbox/n copy.md"] {
            w(&d, f, &format!("---\nid: {id}\n---\nsame text\n"));
        }
        w(&d, "Inbox/idea.md", fixtures::COMMENTED_LIST);
        reconcile(&ix, &s, Scope::All).unwrap();
        fs::remove_file(d.path().join("n.md")).unwrap();
        w(&d, "Daily/2026-11-08.md", fixtures::BLOCK_LISTS);
        reconcile(&ix, &s, Scope::All).unwrap();
        let mut b = Index::open(Path::new(":memory:")).unwrap();
        b.rebuild(&s).unwrap();
        assert_eq!(ix.lock().unwrap().dump().unwrap(), b.dump().unwrap());
    }

    fn with_history() -> (tempfile::TempDir, NoteStore, Mutex<Index>, Arc<History>) {
        let (d, s, ix) = setup();
        let h = Arc::new(History::in_memory());
        (d, s.with_history(h.clone()), ix, h)
    }

    fn now() -> chrono::DateTime<chrono::FixedOffset> {
        chrono::DateTime::parse_from_rfc3339("2026-11-23T10:42:00-08:00").unwrap()
    }

    #[test]
    fn an_outside_change_is_recorded_as_arrived_with_its_text() {
        let (d, s, ix, h) = with_history();
        let r = s.create("mine", &[], None, now()).unwrap();
        let mine = fs::read_to_string(d.path().join(&r.rel_path)).unwrap();
        let theirs = mine.replace("mine", "theirs\r\nfrom another device");
        fs::write(d.path().join(&r.rel_path), &theirs).unwrap();
        let paths = [r.rel_path.clone()];
        reconcile(&ix, &s, Scope::Paths(&paths)).unwrap();
        let hash = hex_hash(theirs.as_bytes());
        assert_eq!(h.records(r.id), [(Source::Here, hex_hash(mine.as_bytes()), None), (Source::Arrived, hash.clone(), None)]);
        assert_eq!(h.text(&hash).as_deref(), Some(theirs.as_str()), "kept verbatim");
        // Read again, it is the same version.
        reconcile(&ix, &s, Scope::Paths(&paths)).unwrap();
        assert_eq!(h.records(r.id).len(), 2);
    }

    #[test]
    fn an_own_write_read_back_is_not_arrived() {
        let (_d, s, ix, h) = with_history();
        let r = s.create("mine", &[], None, now()).unwrap();
        s.append(&r, "more", &[], now()).unwrap();
        ix.lock().unwrap().rebuild_report(&s).unwrap();
        reconcile(&ix, &s, Scope::Paths(std::slice::from_ref(&r.rel_path))).unwrap();
        let records = h.records(r.id);
        assert_eq!(records.len(), 2, "{records:?}");
        assert!(records.iter().all(|(src, ..)| *src == Source::Here), "{records:?}");
    }

    /// A read that lands between a write and its record (here: a write the history never heard of) still knows the
    /// store's own bytes (`is_own_write`), and takes them for no other device's.
    #[test]
    fn the_stores_own_newest_write_is_never_arrived() {
        let (_d, s, ix) = setup();
        let r = s.create("mine", &[], None, now()).unwrap();
        let h = Arc::new(History::in_memory());
        let s = s.with_history(h.clone());
        reconcile(&ix, &s, Scope::Paths(std::slice::from_ref(&r.rel_path))).unwrap();
        assert!(h.records(r.id).is_empty());
    }

    /// The front matter's `id` keys a note's history, else its path's own id: on the strict read, on the lenient one
    /// (front matter that doesn't parse), and as `note_key` gives it. Bytes that aren't UTF-8 are no text to keep.
    #[test]
    fn a_note_without_an_id_is_keyed_by_its_path() {
        let (d, s, ix, h) = with_history();
        let id = ulid::Ulid::new();
        let texts = [
            ("plain.md", "just text\n".to_string()),
            ("bad.md", "---\n: [\n---\nbroken\n".to_string()),
            ("Inbox/odd id.md", "---\nid: not-a-ulid\n---\nodd\n".to_string()),
            ("with id.md", format!("---\nid: {id}\n---\nkeyed\n")),
        ];
        for (rel, text) in &texts {
            w(&d, rel, text);
        }
        fs::write(d.path().join("bin.md"), b"caf\xe9 okapi").unwrap();
        ix.lock().unwrap().rebuild_report(&s).unwrap();
        for (rel, text) in &texts {
            let key = if rel.starts_with("with") { id } else { derived_id(Path::new(rel)) };
            assert_eq!(note_key(Path::new(rel), text), key, "{rel}");
            assert_eq!(h.records(key), [(Source::Arrived, hex_hash(text.as_bytes()), None)], "{rel}");
        }
        assert!(h.records(derived_id(Path::new("bin.md"))).is_empty());
    }

    /// The store's stand-in check (`NoteStore::set_stand_in_check`) says yes to the notes (relative paths) in the set
    /// it returns, as well as to what `cloud::stand_in_at` says is one.
    fn in_cloud(s: &NoteStore) -> Arc<Mutex<HashSet<PathBuf>>> {
        let set = Arc::new(Mutex::new(HashSet::new()));
        let (root, held) = (s.root().to_path_buf(), set.clone());
        s.set_stand_in_check(Arc::new(move |abs: &Path| {
            abs.strip_prefix(&root).is_ok_and(|rel| held.lock().unwrap().contains(rel)) || cloud::stand_in_at(abs)
        }));
        set
    }

    /// The listing of the note at `rel`.
    fn row(ix: &Mutex<Index>, rel: &str) -> crate::index::NoteSummary {
        let rows = ix.lock().unwrap().recent(None, 100).unwrap();
        rows.into_iter().find(|n| n.rel_path == Path::new(rel)).unwrap_or_else(|| panic!("no row for {rel}"))
    }

    /// The system evicted a note indexed here: it is never read again while it is in the cloud, for either scope, and
    /// its row keeps the text it had, so search still finds it.
    #[test]
    fn an_evicted_indexed_note_keeps_its_text() {
        let (d, s, ix, h) = with_history();
        w(&d, "n.md", "okapi notes");
        reconcile(&ix, &s, Scope::All).unwrap();
        let cloud = in_cloud(&s);
        cloud.lock().unwrap().insert(PathBuf::from("n.md"));
        // The stamp changes: a read now would index other text.
        std::thread::sleep(Duration::from_millis(20));
        w(&d, "n.md", "zebra notes");
        let before = h.records(derived_id(Path::new("n.md")));
        for scope in [Scope::All, Scope::Paths(&[PathBuf::from("n.md")])] {
            let r = reconcile(&ix, &s, scope).unwrap();
            assert_eq!((r.upserted, r.removed, r.fetch.len()), (0, 0, 0), "{r:?}");
            assert_eq!(ix.lock().unwrap().search("okapi", 5).unwrap().len(), 1);
            assert!(ix.lock().unwrap().search("zebra", 5).unwrap().is_empty(), "never read");
            assert!(!row(&ix, "n.md").downloading);
        }
        assert_eq!(h.records(derived_id(Path::new("n.md"))), before, "nothing observed");
        // Back from the cloud, it is read as usual.
        cloud.lock().unwrap().clear();
        reconcile(&ix, &s, Scope::All).unwrap();
        assert_eq!(ix.lock().unwrap().search("zebra", 5).unwrap().len(), 1);
    }

    /// On macOS 13 iCloud evicts a note by putting `.<name>.icloud` in its place: the note isn't gone.
    #[test]
    fn a_note_evicted_to_a_stub_keeps_its_row() {
        let (d, s, ix) = setup();
        w(&d, "Inbox/n.md", "okapi notes");
        reconcile(&ix, &s, Scope::All).unwrap();
        fs::remove_file(d.path().join("Inbox/n.md")).unwrap();
        w(&d, "Inbox/.n.md.icloud", "a plist");
        for scope in [Scope::All, Scope::Paths(&[Path::new("Inbox").join("n.md")])] {
            let r = reconcile(&ix, &s, scope).unwrap();
            assert_eq!((r.upserted, r.removed, r.fetch.len()), (0, 0, 0), "{r:?}");
            assert_eq!(ix.lock().unwrap().search("okapi", 5).unwrap().len(), 1);
        }
    }

    /// A stand-in never indexed here is listed from its name, `downloading`, and asked for; each full scan asks again
    /// until it arrives, and then it is read, though its stamp is the same.
    #[test]
    fn a_stand_in_never_indexed_is_listed_as_downloading() {
        let (d, s, ix) = setup();
        let rel = Path::new("2026").join("0942-grocery-list.md");
        w(&d, "2026/0942-grocery-list.md", "okapi\n- eggs");
        let cloud = in_cloud(&s);
        cloud.lock().unwrap().insert(rel.clone());
        let r = reconcile(&ix, &s, Scope::All).unwrap();
        assert_eq!((r.upserted, &r.fetch), (1, &vec![rel.clone()]), "{r:?}");
        let n = row(&ix, "2026/0942-grocery-list.md");
        assert_eq!((n.first_line.as_str(), n.downloading, n.id), ("grocery list", true, derived_id(&rel)));
        assert!(ix.lock().unwrap().search("okapi", 5).unwrap().is_empty(), "never read");
        let r = reconcile(&ix, &s, Scope::All).unwrap();
        assert_eq!((r.upserted, &r.fetch), (0, &vec![rel.clone()]), "asked again; nothing to write: {r:?}");
        let r = reconcile(&ix, &s, Scope::Paths(std::slice::from_ref(&rel))).unwrap();
        assert_eq!(r.fetch, vec![rel.clone()], "{r:?}");
        // It arrived.
        cloud.lock().unwrap().clear();
        let r = reconcile(&ix, &s, Scope::All).unwrap();
        assert_eq!((r.upserted, r.fetch.len()), (1, 0), "{r:?}");
        let n = row(&ix, "2026/0942-grocery-list.md");
        assert_eq!((n.first_line.as_str(), n.downloading), ("okapi", false));
        assert_eq!(ix.lock().unwrap().search("okapi", 5).unwrap().len(), 1);
    }

    /// On macOS 13 a note never downloaded is only its stub, `.<name>.icloud`: it is listed as the note `<name>`.
    #[test]
    fn a_macos_13_stub_is_a_downloading_note() {
        let (d, s, ix) = setup();
        w(&d, "Inbox/.0942-hi.md.icloud", "a plist");
        let rel = Path::new("Inbox").join("0942-hi.md");
        let r = reconcile(&ix, &s, Scope::All).unwrap();
        assert_eq!((r.upserted, &r.fetch), (1, &vec![rel.clone()]), "{r:?}");
        let n = row(&ix, "Inbox/0942-hi.md");
        assert_eq!((n.first_line.as_str(), n.downloading), ("hi", true));
        // The note arrives in the stub's place.
        fs::remove_file(d.path().join("Inbox/.0942-hi.md.icloud")).unwrap();
        w(&d, "Inbox/0942-hi.md", "hello okapi");
        let r = reconcile(&ix, &s, Scope::Paths(std::slice::from_ref(&rel))).unwrap();
        assert_eq!((r.upserted, r.fetch.len()), (1, 0), "{r:?}");
        assert!(!row(&ix, "Inbox/0942-hi.md").downloading);
        assert_eq!(ix.lock().unwrap().search("okapi", 5).unwrap().len(), 1);
    }

    /// A rebuild has no rows to keep: its stand-ins, an evicted note's too, become `downloading` rows to fetch, as a
    /// catch-up from nothing makes them.
    #[test]
    fn a_rebuild_lists_stand_ins_as_downloading() {
        let (d, s, ix) = setup();
        w(&d, "n.md", "okapi");
        w(&d, "m.md", "zebra");
        w(&d, ".0942-hi.md.icloud", "a plist");
        in_cloud(&s).lock().unwrap().insert(PathBuf::from("n.md"));
        let r = ix.lock().unwrap().rebuild_report(&s).unwrap();
        assert_eq!((r.upserted, &r.fetch), (3, &vec![PathBuf::from("0942-hi.md"), PathBuf::from("n.md")]), "{r:?}");
        assert!(row(&ix, "n.md").downloading && row(&ix, "0942-hi.md").downloading && !row(&ix, "m.md").downloading);
        let fresh = Mutex::new(Index::open(Path::new(":memory:")).unwrap());
        reconcile(&fresh, &s, Scope::All).unwrap();
        assert_eq!(ix.lock().unwrap().dump().unwrap(), fresh.lock().unwrap().dump().unwrap());
    }

    /// A screenshot's OCR sidecar the system evicted is never read: a note read again keeps the OCR text its row holds,
    /// so search still finds it; a note not indexed here gets none. A read would index `zebra`, or fail.
    #[cfg(unix)]
    #[test]
    fn an_evicted_ocr_sidecar_is_never_read_and_keeps_its_search_text() {
        use std::os::unix::fs::PermissionsExt;
        let (d, s, ix) = setup();
        let at = chrono::DateTime::parse_from_rfc3339("2026-11-08T09:00:00-08:00").unwrap();
        let shot = crate::store::NewAttachment::Screenshot { png: std::sync::Arc::new(b"PNG".to_vec().into()), captured: at };
        let r = s.create("a screenshot", &[shot], None, at).unwrap();
        let n = s.read(&r.rel_path).unwrap();
        s.write_ocr(&r.rel_path, &n.attachments[0], "an okapi in the picture").unwrap();
        reconcile(&ix, &s, Scope::All).unwrap();
        let found = |ix: &Mutex<Index>, q: &str| ix.lock().unwrap().search(q, 5).unwrap().len();
        assert_eq!(found(&ix, "okapi"), 1);
        let side_rel = r.rel_path.parent().unwrap().join(n.attachments[0].ocr.as_ref().unwrap());
        let side = d.path().join(&side_rel);
        in_cloud(&s).lock().unwrap().insert(side_rel);
        fs::write(&side, "a zebra now").unwrap();
        // The note's stamp changes: it is read again, for either scope.
        std::thread::sleep(Duration::from_millis(20));
        s.append(&r, "walrus", &[], at).unwrap();
        fs::set_permissions(&side, fs::Permissions::from_mode(0o000)).unwrap();
        let all = reconcile(&ix, &s, Scope::All);
        let paths = reconcile(&ix, &s, Scope::Paths(std::slice::from_ref(&r.rel_path)));
        fs::set_permissions(&side, fs::Permissions::from_mode(0o644)).unwrap();
        for rep in [all, paths] {
            let rep = rep.unwrap();
            assert!(rep.skipped.is_empty(), "{rep:?}");
        }
        assert_eq!((found(&ix, "walrus"), found(&ix, "okapi"), found(&ix, "zebra")), (1, 1, 0));
        let fresh = Mutex::new(Index::open(Path::new(":memory:")).unwrap());
        reconcile(&fresh, &s, Scope::All).unwrap();
        assert_eq!((found(&fresh, "walrus"), found(&fresh, "okapi"), found(&fresh, "zebra")), (1, 0, 0));
    }

    /// A screenshot's OCR failure marker the system evicted is never read: it isn't pending, since its count is in the
    /// cloud. A read would count one failure, and leave it pending.
    #[test]
    fn an_evicted_failure_marker_is_never_read() {
        let (d, s, _ix) = setup();
        let at = chrono::DateTime::parse_from_rfc3339("2026-11-08T09:00:00-08:00").unwrap();
        let shot = crate::store::NewAttachment::Screenshot { png: std::sync::Arc::new(b"PNG".to_vec().into()), captured: at };
        let r = s.create("a screenshot", &[shot], None, at).unwrap();
        let n = s.read(&r.rel_path).unwrap();
        assert_eq!(s.note_ocr_failure(&r.rel_path, &n.attachments[0]).unwrap(), 1);
        assert_eq!(s.pending_ocr(&n).len(), 1);
        let marker = r.rel_path.parent().unwrap().join(n.attachments[0].ocr.as_ref().unwrap().with_extension("failed"));
        assert!(d.path().join(&marker).is_file());
        in_cloud(&s).lock().unwrap().insert(marker);
        assert!(s.pending_ocr(&n).is_empty());
    }

    /// The waiting folder for deleted notes (`.notrino/trash/<entry>/`) is a hidden folder: nothing in it is indexed or
    /// reported as a copy.
    #[test]
    fn the_trash_folder_is_never_indexed() {
        let (d, s, ix) = setup();
        let entry = ".notrino/trash/2026-11-30T094112Z-k3f9qa";
        w(&d, &format!("{entry}/2026/11/29/n.md"), "okapi");
        w(&d, &format!("{entry}/2026/11/29/x 2.md"), "okapi");
        w(&d, &format!("{entry}/2026/11/29/x.sync-conflict-20261130-000000-ABCDEFG.md"), "okapi");
        w(&d, &format!("{entry}/2026/11/29/n.assets/a.png"), "png");
        let r = ix.lock().unwrap().rebuild_report(&s).unwrap();
        assert_eq!((r.upserted, r.copies), (0, vec![]));
        assert_eq!(scan(d.path()).unwrap().copies, Vec::<PathBuf>::new());
        assert_eq!(scan(d.path()).unwrap().files.len(), 0);
    }

    /// A full scan, a catch-up's and a rebuild's, lists the copies by name: a sync program's and Nōtrino's held one.
    #[test]
    fn a_full_scan_lists_the_copies() {
        let (d, s, ix) = setup();
        w(&d, "n.md", "okapi");
        w(&d, "Inbox/n.sync-conflict-20261123-104200-ABCDEFG.md", "okapi too");
        w(&d, "n (notrino conflict 2026-11-23 104205).md", "held");
        w(&d, ".hidden (notrino conflict 2026-11-23 104205).md", "hidden");
        let want = vec![Path::new("Inbox").join("n.sync-conflict-20261123-104200-ABCDEFG.md"), PathBuf::from("n (notrino conflict 2026-11-23 104205).md")];
        assert_eq!(scan(d.path()).unwrap().copies, want);
        assert_eq!(reconcile(&ix, &s, Scope::All).unwrap().copies, want);
        assert_eq!(ix.lock().unwrap().rebuild_report(&s).unwrap().copies, want);
        assert!(reconcile(&ix, &s, Scope::Paths(&[PathBuf::from("n.md")])).unwrap().copies.is_empty(), "a full scan's only");
        assert_eq!(ix.lock().unwrap().recent(None, 5).unwrap().len(), 1, "a copy is no note");
    }

    /// Phase 2's §3 baseline: a commit that reads a note again (changed since `prepare`) does so with the index lock
    /// free. The notes folder is held between `prepare` and `commit`; once the commit is stuck in it, the lock is tried.
    #[test]
    fn stall_index_free_while_commit_rereads() {
        use crate::fsutil::hold_folder;
        use crate::seams::stuck_in_folder;
        let (d, s, ix) = setup();
        for i in 0..3 {
            w(&d, &format!("n{i}.md"), &format!("note {i}"));
        }
        reconcile(&ix, &s, Scope::All).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        w(&d, "n0.md", "note 0, changed");
        let plan = prepare(&ix, &s, Scope::All, &|_, _| {}).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        w(&d, "n0.md", "note 0, changed again");
        let hold = hold_folder(d.path());
        let (stuck, free) = std::thread::scope(|sc| {
            let (ixr, sr) = (&ix, &s);
            let run = sc.spawn(move || commit(ixr, sr, plan));
            let stuck = stuck_in_folder(d.path());
            let free = ix.try_lock().is_ok();
            drop(hold);
            let r = run.join().unwrap();
            assert!(r.is_ok(), "{r:?}");
            (stuck, free)
        });
        println!("stall index_free_while_commit_rereads: {}", if free { "free" } else { "held" });
        assert!(stuck, "the commit never reached the notes folder");
        assert!(free, "the index lock was held while the commit was stuck in the notes folder");
    }
}
