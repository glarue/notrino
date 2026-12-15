use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use chrono::{DateTime, FixedOffset, Local, Timelike};
use ulid::Ulid;

use crate::dates::{FileMeta, Stamp};
use crate::frontmatter;
use crate::fsutil::{atomic_write, atomic_write_checked, content_hash, hex_hash, is_note_file, RootGuard};
use crate::history::{History, Source, Version};
use crate::picture_table::{PictureRow, PictureTable};
use crate::note::{
    append_text_with, replace_body_text_with, compose_with_links, default_ocr, derived_id, is_image_only_line, note_key,
    note_rel_path, parse_note, parse_note_with, picture_link, screenshot_link, slugify, AppContext, Attachment, NoteRef,
    ParsedNote,
};

const OWN_HASH_RING: usize = 256;

/// A write the app recorded: its `content_hash` and its byte length.
type OwnWrite = ([u8; 32], u64);

/// Whether the file at an absolute path is a stand-in, still in the cloud (`cloud::stand_in_at`, the store's default).
pub type StandInCheck = Arc<dyn Fn(&Path) -> bool + Send + Sync>;

/// How many times OCR may fail on a screenshot before it is no longer pending (`pending_ocr`): its failure marker
/// (`note_ocr_failure`) then holds this count.
pub const OCR_TRIES: u32 = 3;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("target note is missing")]
    TargetMissing,
    #[error("note id on disk does not match target")]
    IdMismatch,
    #[error("front matter is invalid")]
    BadFrontMatter,
    #[error("invalid note path")]
    InvalidPath,
    #[error("note is empty")]
    EmptyNote,
    #[error("note changed since it was opened")]
    Conflict,
    #[error("note is still in iCloud, not on this computer")]
    InCloud,
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// Something to save with a note, in its `.assets` folder: a screenshot, or a picture.
pub enum NewAttachment {
    /// PNG bytes plus when they were captured, written as the next free `screen-<n>-<hash6>.png` (`<hash6>` marks the content).
    Screenshot {
        /// Shared with the pending shot, so saving does not copy a multi-MB buffer.
        png: Arc<crate::pagebuf::PageBuf>,
        captured: DateTime<FixedOffset>,
    },
    /// A picture copied in under a free name (`PictureSource`).
    Picture(PictureSource),
}

/// Where an attached picture comes from.
#[derive(Clone, Debug, PartialEq)]
pub enum PictureSource {
    /// A file anywhere on disk, copied under its own name.
    File(PathBuf),
    /// Pasted data and its type's extension (`png`, `jpg`, `heic`, `webp`, `gif`): named `pasted-N.<ext>`.
    Pasted { bytes: Arc<Vec<u8>>, ext: String },
    /// A screenshot taken for the note: named `screen-N-<hash6>.png`, linked with the capture's time.
    Screenshot { png: Arc<crate::pagebuf::PageBuf>, captured: DateTime<FixedOffset> },
}

impl PictureSource {
    /// The name shown for it: the file's name, or `Pasted picture`.
    pub fn name(&self) -> String {
        match self {
            PictureSource::File(p) => p.file_name().unwrap_or(p.as_os_str()).to_string_lossy().into_owned(),
            PictureSource::Pasted { .. } => "Pasted picture".to_string(),
            PictureSource::Screenshot { .. } => "Screenshot".to_string(),
        }
    }
}

/// What `NoteStore::attach_pictures` did: the lines of the pictures it attached, in the order given, the copies it made
/// (by their full paths, in order: a picture the note already had links that file and adds none, so there may be fewer
/// than lines), and the name (`PictureSource::name`) and error kind of each it couldn't.
#[derive(Debug, Default, PartialEq)]
pub struct AttachOutcome {
    pub lines: Vec<String>,
    pub copies: Vec<PathBuf>,
    pub failed: Vec<(String, io::ErrorKind)>,
}

fn file_mtime(path: &Path) -> Option<DateTime<FixedOffset>> {
    let m = fs::metadata(path).ok()?.modified().ok()?;
    DateTime::<Local>::from(m).fixed_offset().with_nanosecond(0)
}

fn missing(e: io::Error) -> StoreError {
    if e.kind() == io::ErrorKind::NotFound {
        StoreError::TargetMissing
    } else {
        e.into()
    }
}

/// The note's stat, then its bytes. In this order a save landing in between leaves new bytes under
/// an old stamp, which the next look at the file corrects, never old bytes under a new stamp.
fn stat_then_read(abs: &Path) -> Result<(FileMeta, Vec<u8>), StoreError> {
    let meta = FileMeta::of(&fs::metadata(abs).map_err(missing)?)?;
    let bytes = fs::read(abs).map_err(missing)?;
    Ok((meta, bytes))
}

/// `stat_then_read` for a save into `target`: the text, refused (`BadFrontMatter`) unless it is UTF-8
/// whose front matter parses, or (`IdMismatch`) unless `check_id` lets the save land there. Also
/// returns the id on disk.
fn read_for_save(abs: &Path, target: &NoteRef, copy_of: Option<Ulid>) -> Result<(FileMeta, String, Option<Ulid>), StoreError> {
    let (meta, bytes) = stat_then_read(abs)?;
    // Text it can't read as UTF-8 is not its to rewrite: refused like bad front matter.
    let existing = String::from_utf8(bytes).map_err(|_| StoreError::BadFrontMatter)?;
    let doc = frontmatter::parse(&existing).map_err(|_| StoreError::BadFrontMatter)?;
    let disk_id = front_matter_id(&doc);
    check_id(target, disk_id, copy_of)?;
    Ok((meta, existing, disk_id))
}

/// Whether a save to `target` may land in a file whose front matter holds `disk` (its `id:`, if any):
/// a file with none, the target's own id, or, for a file the index lists as a copy of `copy_of`, that
/// id with `target.id` the path's own id. Anything else is another note.
fn check_id(target: &NoteRef, disk: Option<Ulid>, copy_of: Option<Ulid>) -> Result<(), StoreError> {
    match disk {
        None => Ok(()),
        Some(id) if id == target.id => Ok(()),
        Some(id) if copy_of == Some(id) && target.id == derived_id(&target.rel_path) => Ok(()),
        Some(_) => Err(StoreError::IdMismatch),
    }
}

fn front_matter_id(doc: &frontmatter::Document) -> Option<Ulid> {
    doc.fm.as_ref().and_then(|fm| fm.get_str("id")).and_then(|s| Ulid::from_string(s.trim()).ok())
}

/// Whether the note at `abs` still has the stat (`stamp`) it was read under. A file gone since is `TargetMissing`.
fn still_as_read(abs: &Path, stamp: Stamp) -> Result<bool, StoreError> {
    Ok(FileMeta::of(&fs::metadata(abs).map_err(missing)?)?.stamp() == stamp)
}

/// UTF-8 text, as `fs::read_to_string` would give it.
fn utf8(bytes: Vec<u8>) -> Result<String, StoreError> {
    String::from_utf8(bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e).into())
}

fn assets_name(note_rel: &Path) -> String {
    let stem = note_rel.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    format!("{stem}.assets")
}

/// The screenshots and pictures one save wrote. Unless `keep` is called, dropping it removes the
/// files this call wrote, then the `.assets` folder if this call made it and it is empty.
pub(crate) struct WrittenShots {
    pub entries: Vec<Attachment>,
    pub links: Vec<String>,
    written: Vec<PathBuf>,
    dir: PathBuf,
    made_dir: bool,
    kept: bool,
}

impl WrittenShots {
    pub(crate) fn keep(&mut self) {
        self.kept = true;
    }
}

impl Drop for WrittenShots {
    fn drop(&mut self) {
        if self.kept {
            return;
        }
        for p in &self.written {
            let _ = fs::remove_file(p);
        }
        if self.made_dir {
            let _ = fs::remove_dir(&self.dir);
        }
    }
}

pub struct NoteStore {
    root: PathBuf,
    /// Set by `open_guarded`: each write checks the root is still the folder opened, and folders are made through it.
    guard: Option<RootGuard>,
    locks: Mutex<HashMap<Ulid, Arc<Mutex<()>>>>,
    create_gate: Mutex<()>,
    /// Held while a file is named and put in a `.assets` folder, so two writes never take one name.
    assets_gate: Mutex<()>,
    own: Mutex<HashMap<PathBuf, VecDeque<OwnWrite>>>,
    /// This computer's version history (`with_history`), which every note write and every outside version read
    /// (`observe`) is recorded in. `None`: nothing is recorded.
    history: Option<Arc<History>>,
    /// Tells a stand-in (`is_stand_in`): `cloud::stand_in_at` unless set otherwise (`set_stand_in_check`).
    stand_in: RwLock<StandInCheck>,
    /// Where each picture the store makes is recorded (`set_picture_table`). `None`: nothing is recorded.
    pictures: RwLock<Option<Arc<dyn PictureTable>>>,
    /// The pictures `copy_in` linked in place of a copy, by their full paths (as `AttachOutcome::copies` has them),
    /// that no `take_back` has handled since: another attach's line may link them, so taking that attach back keeps
    /// them.
    reused: Mutex<HashSet<PathBuf>>,
    /// Runs between a save's read and its write, where an outside save can land.
    #[cfg(test)]
    between_read_and_write: Mutex<Option<Box<dyn FnMut() + Send>>>,
    /// Runs in a checked write just before its final check, where an outside save can still land.
    #[cfg(test)]
    just_before_rename: Mutex<Option<Box<dyn FnMut() + Send>>>,
    /// Runs while a picture's data is being copied in (`copy_in`), where a long copy spends its time.
    #[cfg(test)]
    while_copying: Mutex<Option<Box<dyn FnMut() + Send>>>,
    /// Clones a picture in place of `std::fs::copy` (`clone_file`), to fail one or see what is cloned.
    #[cfg(test)]
    clone_hook: Mutex<Option<CloneHook>>,
}

/// What a test makes a clone with (`NoteStore::clone_hook`): from, to.
#[cfg(test)]
type CloneHook = Box<dyn FnMut(&Path, &Path) -> io::Result<()> + Send>;

impl NoteStore {
    /// The store on the notes folder `root`. It makes nothing there: the hidden folder is `hidden::prepare`'s.
    pub fn open(root: &Path) -> Result<NoteStore, StoreError> {
        Ok(NoteStore {
            root: root.to_path_buf(),
            guard: None,
            locks: Mutex::new(HashMap::new()),
            create_gate: Mutex::new(()),
            assets_gate: Mutex::new(()),
            own: Mutex::new(HashMap::new()),
            history: None,
            stand_in: RwLock::new(Arc::new(crate::cloud::stand_in_at)),
            pictures: RwLock::new(None),
            reused: Mutex::new(HashSet::new()),
            #[cfg(test)]
            between_read_and_write: Mutex::new(None),
            #[cfg(test)]
            just_before_rename: Mutex::new(None),
            #[cfg(test)]
            while_copying: Mutex::new(None),
            #[cfg(test)]
            clone_hook: Mutex::new(None),
        })
    }

    /// `open` on a notes folder `root` that exists, which the store then holds to: each write first checks that `root`
    /// is still the folder opened (`RootGuard::check`), and folders are made only below it, never `root` itself. A root
    /// that is gone, or another folder now, refuses the write with `StoreError::Io(e)`, `fsutil::is_root_gone(&e)`.
    pub fn open_guarded(root: &Path) -> Result<NoteStore, StoreError> {
        Self::open_with_guard(RootGuard::new(root)?)
    }

    /// `open_guarded` on `guard`'s root, held by `guard`: a clone of it held elsewhere (the drafts') re-arms with it.
    pub fn open_with_guard(guard: RootGuard) -> Result<NoteStore, StoreError> {
        let root = guard.root().to_path_buf();
        Ok(NoteStore { guard: Some(guard), ..Self::open(&root)? })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// This store, recording each note write in `h` (`History::wrote`), and each outside version read (`observe`).
    pub fn with_history(self, h: Arc<History>) -> NoteStore {
        NoteStore { history: Some(h), ..self }
    }

    /// Records each picture the store makes in `table` from now on (`record_picture`).
    pub fn set_picture_table(&self, table: Arc<dyn PictureTable>) {
        *self.pictures.write().unwrap_or_else(|e| e.into_inner()) = Some(table);
    }

    /// Records the file `rel` (from the root), just made, in the picture table, if there is one. A file that can't be
    /// read leaves nothing recorded.
    fn record_picture(&self, rel: &Path, hash: [u8; 32]) {
        let Some(table) = self.pictures.read().unwrap_or_else(|e| e.into_inner()).clone() else { return };
        let Ok(meta) = fs::metadata(self.root.join(rel)) else { return };
        let Ok(file) = FileMeta::of(&meta) else { return };
        let Stamp { mtime_ns, size, .. } = file.stamp();
        table.record(&PictureRow { rel_path: rel.to_path_buf(), size, mtime_ns, hash });
    }

    /// Tells stand-ins with `f` from now on, in place of `cloud::stand_in_at`.
    pub fn set_stand_in_check(&self, f: StandInCheck) {
        *self.stand_in.write().unwrap_or_else(|e| e.into_inner()) = f;
    }

    /// Whether the file at `abs` is a stand-in, still in the cloud: reading it would block until it downloads. Read
    /// from metadata alone.
    pub fn is_stand_in(&self, abs: &Path) -> bool {
        self.gate();
        let check = self.stand_in.read().unwrap_or_else(|e| e.into_inner()).clone();
        check(abs)
    }

    /// The history this store records in (`with_history`).
    pub fn history(&self) -> Option<&Arc<History>> {
        self.history.as_ref()
    }

    /// Records `bytes` read from `rel` as `Arrived` when this note has no record of them; errors are logged.
    ///
    /// Bytes that are this store's newest write of `rel` (`is_own_write`) are its own, recorded by the write
    /// (`write_note`) just after the file lands, so a read in between never takes them for another device's.
    /// Bytes that aren't UTF-8 are no text a merge can use, and are left out.
    pub fn observe(&self, rel: &Path, key: Ulid, bytes: &[u8]) {
        let Some(h) = &self.history else { return };
        if self.is_own_write(rel, &content_hash(bytes)) {
            return;
        }
        let Ok(text) = std::str::from_utf8(bytes) else { return };
        if let Err(e) = h.observed(key, rel, text, Source::Arrived, Local::now().timestamp_millis()) {
            log::warn!("history: reading {}: {e}", rel.display());
        }
    }

    /// Whether the root is still the folder opened (`RootGuard::check`); always `Ok` on a store `open` made.
    pub fn check_root(&self) -> io::Result<()> {
        self.gate();
        self.guard.as_ref().map_or(Ok(()), RootGuard::check)
    }

    /// First in every call here that touches the notes folder: blocks while a stall test holds it
    /// (`fsutil::folder_gate`); otherwise nothing.
    fn gate(&self) {
        crate::fsutil::folder_gate(&self.root);
    }

    /// Makes `dir` and the folders it is in: through the guard on a guarded store, so never the root.
    fn make_dir(&self, dir: &Path) -> io::Result<()> {
        match &self.guard {
            Some(g) => g.create_dir(dir),
            None => fs::create_dir_all(dir),
        }
    }

    #[cfg(test)]
    fn test_hook(&self) {
        if let Some(hook) = self.between_read_and_write.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            hook();
        }
    }
    #[cfg(not(test))]
    fn test_hook(&self) {}

    /// For tests elsewhere in the crate: `f` runs between a save's read and its write, where an outside save can land.
    #[cfg(test)]
    pub(crate) fn set_between_read_and_write(&self, f: impl FnMut() + Send + 'static) {
        *self.between_read_and_write.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(f));
    }

    #[cfg(test)]
    fn before_rename_hook(&self) {
        if let Some(hook) = self.just_before_rename.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            hook();
        }
    }
    #[cfg(not(test))]
    fn before_rename_hook(&self) {}

    #[cfg(test)]
    fn copying_hook(&self) {
        if let Some(hook) = self.while_copying.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            hook();
        }
    }
    #[cfg(not(test))]
    fn copying_hook(&self) {}

    /// `std::fs::copy(from, to)`, which clones where the disk can; a test's `clone_hook` in its place when set.
    fn clone_file(&self, from: &Path, to: &Path) -> io::Result<()> {
        #[cfg(test)]
        if let Some(hook) = self.clone_hook.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            return hook(from, to);
        }
        fs::copy(from, to).map(drop)
    }

    /// Whether the note at `abs` still has the stat (`stamp`) it was read under, taken just before the
    /// write. The PNG writes and full fsyncs sit between a save's read and its write, and an outside
    /// save landing there moves the stamp. A file gone since is `TargetMissing`. `write_note` makes
    /// the same check once more, just before its rename.
    fn unchanged_since(&self, abs: &Path, stamp: Stamp) -> Result<bool, StoreError> {
        self.test_hook();
        still_as_read(abs, stamp)
    }

    fn lock_for(&self, id: Ulid) -> Arc<Mutex<()>> {
        let mut m = self.locks.lock().unwrap_or_else(|e| e.into_inner());
        m.entry(id).or_default().clone()
    }

    /// Records `hash` and the byte length `len` of the app's write of `rel`.
    pub(crate) fn record_own(&self, rel: &Path, hash: [u8; 32], len: u64) {
        let mut m = self.own.lock().unwrap_or_else(|e| e.into_inner());
        let ring = m.entry(rel.to_path_buf()).or_default();
        if ring.len() >= OWN_HASH_RING {
            ring.pop_front();
        }
        ring.push_back((hash, len));
    }

    /// Takes back the newest record of `hash` for `rel`: a write that failed after `record_own`.
    fn forget_own(&self, rel: &Path, hash: &[u8; 32]) {
        let mut m = self.own.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ring) = m.get_mut(rel) {
            if let Some(i) = ring.iter().rposition(|(h, _)| h == hash) {
                ring.remove(i);
            }
        }
    }

    /// Writes `bytes` to `abs` atomically, as the app's own write of `rel`: the hash is recorded first, so a fast
    /// watcher event sees it as ours, and taken back when the write fails. `check` runs just before the rename
    /// (`atomic_write_checked`); its `Err` refuses the write, which leaves the file as it was, and is returned as it is.
    /// Returns the bytes' `content_hash`.
    fn write_own(&self, rel: &Path, abs: &Path, bytes: &[u8], check: impl FnOnce() -> Result<(), StoreError>) -> Result<[u8; 32], StoreError> {
        let hash = content_hash(bytes);
        self.record_own(rel, hash, bytes.len() as u64);
        // The check's own error, carried past `atomic_write_checked`'s `io::Error`.
        let mut refused = None;
        let res = atomic_write_checked(abs, bytes, || {
            check().map_err(|e| {
                let carried = io::Error::other(e.to_string());
                refused = Some(e);
                carried
            })
        });
        if let Err(e) = res {
            self.forget_own(rel, &hash);
            return Err(refused.unwrap_or_else(|| e.into()));
        }
        Ok(hash)
    }

    /// Writes each screenshot (atomically) to the next free `screen-<n>-<hash6>.png` (`marked_name`) in `<folder>/<assets>/`, then copies in
    /// each picture in the order given (`copy_in`), and returns the matching attachment entries plus their body links,
    /// the screenshots' first. Each file's hash is recorded as an own write first. A picture that can't be copied fails
    /// the whole call. Caller holds the note's lock; the guard cleans up unless kept.
    pub(crate) fn write_shots(&self, note_rel: &Path, folder: &Path, shots: &[NewAttachment]) -> io::Result<WrittenShots> {
        let assets = assets_name(note_rel);
        let dir = folder.join(&assets);
        let mut w = WrittenShots {
            entries: Vec::new(),
            links: Vec::new(),
            written: Vec::new(),
            dir: dir.clone(),
            made_dir: false,
            kept: false,
        };
        if shots.is_empty() {
            w.kept = true;
            return Ok(w);
        }
        w.made_dir = !dir.exists();
        self.make_dir(&dir)?;
        let rel_dir = note_rel.parent().unwrap_or(Path::new("")).join(&assets);
        let gate = self.assets_gate.lock().unwrap_or_else(|e| e.into_inner());
        let mut taken = Vec::new();
        for e in fs::read_dir(&dir)? {
            taken.push(e?.file_name().to_string_lossy().into_owned());
        }
        // Their rows, recorded once the gate is released: the index can wait seconds on another process's hold on it.
        let mut rows = Vec::new();
        for shot in shots {
            let NewAttachment::Screenshot { png: bytes, captured } = shot else { continue };
            let hash = content_hash(bytes);
            // A number whose PNG, sidecar or OCR failure marker is there is taken: a new PNG never inherits either.
            let name = marked_name(&taken, "screen", &hash6(&hash), "png");
            taken.push(name.clone());
            let stem = name.strip_suffix(".png").unwrap_or(&name).to_string();
            let png = dir.join(&name);
            let rel = rel_dir.join(&name);
            self.record_own(&rel, hash, bytes.len() as u64);
            atomic_write(&png, bytes)?;
            rows.push((rel, hash));
            w.written.push(png);
            let file = PathBuf::from(format!("{assets}/{name}"));
            w.links.push(screenshot_link(&file, captured));
            w.entries.push(Attachment {
                file,
                ocr: Some(PathBuf::from(format!("{assets}/{stem}.ocr.txt"))),
                captured: Some(*captured),
            });
        }
        drop(gate);
        for (rel, hash) in rows {
            self.record_picture(&rel, hash);
        }
        for shot in shots {
            let NewAttachment::Picture(source) = shot else { continue };
            let Placed { name, made } = self.copy_in(source, &dir, &rel_dir, &w.written)?;
            if made {
                w.written.push(dir.join(&name));
            }
            let file = PathBuf::from(format!("{assets}/{name}"));
            w.links.push(picture_link(&file));
            w.entries.push(Attachment { ocr: Some(default_ocr(&file)), file, captured: None });
        }
        Ok(w)
    }

    /// Copies `source` into the `.assets` folder `dir` (`rel_dir` from the root) under a free name: a file's own name
    /// (`free_name`) or, for a pasted picture, `pasted-<n>-<hash6>.<ext>` (`marked_name`), a `\` in it as `_` (a picture's line would read it as a separator). Only the data is copied: it
    /// is read from a regular file opened read-only (never for writing) into a new temp file in `dir`
    /// (`fsutil::create_temp`), hashed as it goes, and flushed. So the copy is a plain file of the app's own, with a
    /// fresh modified time and none of the source's flags (a Finder lock), permissions or extended attributes.
    ///
    /// Before it is named, a picture in the folder with the same bytes (`same_picture_in`) is linked instead
    /// (`Placed::made` false) and the temp goes; it is counted as linked since it was made (`take_back` keeps it)
    /// unless it is one of `ours`, the files this attach or save made already. That look runs outside `assets_gate`: a
    /// picture named meanwhile is missed, which costs a second copy, never a lost one. Otherwise, when another note has
    /// a copy with the same bytes, a clone of it is named in place of the temp (`clone_from_another_note`): it takes no
    /// space where the disk can share it, and carries what that copy carries (its permissions and extended attributes,
    /// a Finder tag), not the source's.
    ///
    /// The name is taken under `assets_gate`, and the hash is recorded as the app's own write of it just before the
    /// rename; the picture table's row is recorded once the gate is released (`record_picture`). On an error nothing is
    /// left behind.
    fn copy_in(&self, source: &PictureSource, dir: &Path, rel_dir: &Path, ours: &[PathBuf]) -> io::Result<Placed> {
        let (wanted, numbered) = match source {
            PictureSource::File(p) => {
                let name = p.file_name().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no file name"))?;
                (PathBuf::from(name.to_string_lossy().replace('\\', "_")), false)
            }
            PictureSource::Pasted { ext, .. } => (PathBuf::from(format!("pasted.{ext}")), true),
            PictureSource::Screenshot { .. } => (PathBuf::from("screen.png"), true),
        };
        let mut from: Box<dyn io::Read + '_> = match source {
            PictureSource::File(p) => {
                // Checked before the open: a folder isn't copied, and a FIFO's open would block.
                if !fs::metadata(p)?.is_file() {
                    return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a regular file"));
                }
                Box::new(fs::File::open(p)?)
            }
            PictureSource::Pasted { bytes, .. } => Box::new(bytes.as_slice()),
            PictureSource::Screenshot { png, .. } => Box::new(&png[..]),
        };
        let (tmp, mut to) = crate::fsutil::create_temp(&dir.join(&wanted), None)?;
        self.copying_hook();
        let hashed = copy_hashing(&mut from, &mut to).and_then(|h| crate::fsutil::sync_file(&to).map(|()| h));
        drop(to);
        let (hash, len) = match hashed {
            Ok(h) => h,
            Err(e) => {
                let _ = fs::remove_file(&tmp);
                return Err(e);
            }
        };
        if let Some(name) = self.same_picture_in(dir, &tmp, &hash) {
            let _ = fs::remove_file(&tmp);
            let path = dir.join(&name);
            if !ours.contains(&path) {
                self.reused.lock().unwrap_or_else(|e| e.into_inner()).insert(path);
            }
            return Ok(Placed { name, made: false });
        }
        let tmp = match self.clone_from_another_note(dir, rel_dir, &wanted, &hash) {
            Some(clone) => {
                let _ = fs::remove_file(&tmp);
                clone
            }
            None => tmp,
        };
        let stem = wanted.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let ext = wanted.extension().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let named = {
            let _gate = self.assets_gate.lock().unwrap_or_else(|e| e.into_inner());
            (|| {
                let mut taken = Vec::new();
                for e in fs::read_dir(dir)? {
                    taken.push(e?.file_name().to_string_lossy().into_owned());
                }
                let pick = |taken: &[String]| {
                    if numbered { marked_name(taken, &stem, &hash6(&hash), &ext) } else { free_name(taken, &stem, &ext, false) }
                };
                let mut name = pick(&taken);
                // A name the folder holds in another form (Unicode normalization) is never replaced.
                while fs::symlink_metadata(dir.join(&name)).is_ok() {
                    taken.push(name);
                    name = pick(&taken);
                }
                self.record_own(&rel_dir.join(&name), hash, len);
                if let Err(e) = fs::rename(&tmp, dir.join(&name)) {
                    self.forget_own(&rel_dir.join(&name), &hash);
                    return Err(e);
                }
                Ok(name)
            })()
        };
        match named {
            Ok(name) => {
                crate::fsutil::sync_dir(dir);
                // After the gate: the index can wait seconds on another process's hold on its file.
                self.record_picture(&rel_dir.join(&name), hash);
                Ok(Placed { name, made: true })
            }
            Err(e) => {
                let _ = fs::remove_file(&tmp);
                Err(e)
            }
        }
    }

    /// A clone of another note's copy of the picture whose bytes hash to `hash`, at a new temp path beside `dir/wanted`,
    /// for `copy_in` to name in place of its own copy; `None` when there is no picture table, no copy to clone, or the
    /// clone fails. The table's rows with `hash` outside `dir` (`rel_dir` from the root) are tried in turn. A row whose
    /// file is gone, isn't a regular file, has another size or modified time than recorded, or no longer hashes the same
    /// is forgotten. A stand-in (reading it would download it; a file missing with its iCloud stub beside it is one) or
    /// a locked file (`fsutil::is_locked`: its clone would be too) is passed over, its row kept, and never read. The
    /// first that passes is cloned, and the search ends there, cloned or not.
    /// Only copies the app made are in the table, so a picture's original is never cloned.
    fn clone_from_another_note(&self, dir: &Path, rel_dir: &Path, wanted: &Path, hash: &[u8; 32]) -> Option<PathBuf> {
        let table = self.pictures.read().unwrap_or_else(|e| e.into_inner()).clone()?;
        for row in table.with_hash(hash) {
            if row.rel_path.parent() == Some(rel_dir) {
                continue;
            }
            let file = self.root.join(&row.rel_path);
            let as_recorded = |m: &fs::Metadata| {
                m.is_file() && m.len() == row.size && FileMeta::of(m).is_ok_and(|f| f.stamp().mtime_ns == row.mtime_ns)
            };
            let meta = match fs::symlink_metadata(&file) {
                Ok(m) if as_recorded(&m) => m,
                // A file in the cloud can be missing with a stub beside it (`.name.icloud`, macOS 13).
                Err(_) if self.is_stand_in(&file) => continue,
                _ => {
                    table.forget(&row.rel_path);
                    continue;
                }
            };
            if self.is_stand_in(&file) || crate::fsutil::is_locked(&meta) {
                continue;
            }
            match hash_file(&file) {
                Ok(h) if h == *hash => return self.clone_to_temp(&file, &dir.join(wanted)),
                Ok(_) => table.forget(&row.rel_path),
                Err(_) => {}
            }
        }
        None
    }

    /// Clones `file` (`clone_file`) to a new temp path beside `target` (a clone needs a path not there yet), given a
    /// fresh modified time, as a copy has, and flushed; `None` when that fails. Only a regular file is opened and
    /// returned: a path already taken isn't cloned to, and anything but a regular file at it after the clone (a link
    /// planted there) is never followed or named into the folder. On a failure, a regular file there, the clone's own,
    /// is removed, and anything else left alone.
    fn clone_to_temp(&self, file: &Path, target: &Path) -> Option<PathBuf> {
        let tmp = crate::fsutil::temp_path(target).ok()?;
        if !fs::symlink_metadata(&tmp).is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
            log::info!("pictures: {} is taken; copied instead", tmp.display());
            return None;
        }
        let cloned = self.clone_file(file, &tmp).and_then(|()| {
            if !fs::symlink_metadata(&tmp)?.is_file() {
                return Err(io::Error::other("the clone isn't a regular file"));
            }
            let f = fs::File::options().write(true).open(&tmp)?;
            let _ = f.set_modified(std::time::SystemTime::now());
            crate::fsutil::sync_file(&f)
        });
        match cloned {
            Ok(()) => Some(tmp),
            Err(e) => {
                if fs::symlink_metadata(&tmp).is_ok_and(|m| m.is_file()) {
                    let _ = fs::remove_file(&tmp);
                }
                log::info!("pictures: cloning {}: {e}; copied instead", file.display());
                None
            }
        }
    }

    /// The first name, in sorted order, of a picture in `dir` with the bytes of the temp file `tmp` (whose hash is
    /// `hash`), if any. A hidden file, a name that isn't a picture's, anything but a regular file and a stand-in
    /// (reading it would block) never match; a file of another length isn't read.
    fn same_picture_in(&self, dir: &Path, tmp: &Path, hash: &[u8; 32]) -> Option<String> {
        let len = fs::metadata(tmp).ok()?.len();
        let mut names: Vec<String> = fs::read_dir(dir).ok()?.filter_map(|e| Some(e.ok()?.file_name().to_string_lossy().into_owned())).collect();
        names.sort();
        names.into_iter().find(|name| {
            let path = dir.join(name);
            !name.starts_with('.')
                && crate::pictures::is_picture_name(name)
                && fs::symlink_metadata(&path).is_ok_and(|m| m.is_file() && m.len() == len)
                && !self.is_stand_in(&path)
                && hash_file(&path).is_ok_and(|h| h == *hash)
        })
    }

    /// `root/rel` for a note: a plain relative path to a note file (`is_note_file`), else `InvalidPath`.
    pub(crate) fn resolve(&self, rel: &Path) -> Result<PathBuf, StoreError> {
        let ok = !rel.is_absolute()
            && rel.components().all(|c| matches!(c, Component::Normal(_)))
            && is_note_file(rel);
        if ok {
            Ok(self.root.join(rel))
        } else {
            Err(StoreError::InvalidPath)
        }
    }

    /// `root/rel` for a note's copy (`copies::copy_name`): a plain relative path, outside hidden folders and Nōtrino's
    /// own.
    fn resolve_copy(&self, rel: &Path) -> Result<PathBuf, StoreError> {
        let plain = rel.components().all(|c| matches!(c, Component::Normal(n) if !n.to_string_lossy().starts_with('.')));
        if plain && !crate::projects::is_aux(rel) && crate::copies::copy_name(rel).is_some() {
            Ok(self.root.join(rel))
        } else {
            Err(StoreError::InvalidPath)
        }
    }

    /// Writes nothing unless `text` has front matter that parses: every note the app writes does. Otherwise
    /// `write_text`, recorded `Here`.
    fn write_note(&self, rel: &Path, text: &str, replaced: Option<Version<'_>>, read_as: Option<Stamp>, at_ms: i64) -> Result<(), StoreError> {
        self.resolve(rel)?;
        if !matches!(frontmatter::parse(text), Ok(frontmatter::Document { fm: Some(_), .. })) {
            return Err(StoreError::BadFrontMatter);
        }
        self.write_text(rel, text, replaced, read_as, false, at_ms)
    }

    /// Writes `text` as the note at `rel`, an own write (`write_own`).
    ///
    /// With `read_as`, the stamp the note was read under, the caller's check (`unchanged_since`) is made
    /// once more just before the rename, after the temp file's write and full flush, where an outside
    /// save can still land: a note whose stamp moved is a `Conflict`, one gone is `TargetMissing`, and
    /// either way nothing is written. Without it (a new note, a forced save) nothing is checked.
    ///
    /// A write that lands is recorded in the history at `at_ms` (`History::wrote_version`), `Merged` when `merged`
    /// and `Here` otherwise, over `replaced`, the version it replaced, whose hash is its parent: `None` for a new
    /// note. A history error is logged, and the write still stands.
    fn write_text(&self, rel: &Path, text: &str, replaced: Option<Version<'_>>, read_as: Option<Stamp>, merged: bool, at_ms: i64) -> Result<(), StoreError> {
        let abs = self.resolve(rel)?;
        let hash = self.write_own(rel, &abs, text.as_bytes(), || {
            let Some(stamp) = read_as else { return Ok(()) };
            self.before_rename_hook();
            if still_as_read(&abs, stamp)? {
                Ok(())
            } else {
                Err(StoreError::Conflict)
            }
        })?;
        if let Some(h) = &self.history {
            let key = note_key(rel, text);
            let hash = blake3::Hash::from(hash).to_hex();
            if let Err(e) = h.wrote_version(key, rel, replaced, Version { text, hash: &hash }, merged, at_ms) {
                log::warn!("history: writing {}: {e}", rel.display());
            }
        }
        Ok(())
    }

    pub fn create(
        &self,
        body: &str,
        shots: &[NewAttachment],
        ctx: Option<&AppContext>,
        now: DateTime<FixedOffset>,
    ) -> Result<NoteRef, StoreError> {
        self.gate();
        self.create_tagged(body, shots, ctx, &[], now)
    }

    /// `create` that also writes `extra_fm_tags` into the front matter `tags:` (not the body).
    pub fn create_tagged(
        &self,
        body: &str,
        shots: &[NewAttachment],
        ctx: Option<&AppContext>,
        extra_fm_tags: &[String],
        now: DateTime<FixedOffset>,
    ) -> Result<NoteRef, StoreError> {
        self.gate();
        self.create_inner(body, shots, ctx, extra_fm_tags, &[], now)
    }

    /// A new note pinned to the pages `pins` (`render_new_pinned`): `create_tagged` with no app context, its
    /// attachments `shots` (a browse page's pictures). An empty `body` with no attachments is `EmptyNote`.
    pub fn create_pinned(
        &self,
        body: &str,
        shots: &[NewAttachment],
        extra_fm_tags: &[String],
        pins: &[String],
        now: DateTime<FixedOffset>,
    ) -> Result<NoteRef, StoreError> {
        self.gate();
        self.create_inner(body, shots, None, extra_fm_tags, pins, now)
    }

    fn create_inner(
        &self,
        body: &str,
        shots: &[NewAttachment],
        ctx: Option<&AppContext>,
        extra_fm_tags: &[String],
        pins: &[String],
        now: DateTime<FixedOffset>,
    ) -> Result<NoteRef, StoreError> {
        if body.trim().is_empty() && shots.is_empty() {
            return Err(StoreError::EmptyNote);
        }
        let first = body
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && !is_image_only_line(l))
            .unwrap_or("");
        let slug = if first.is_empty() { "screenshot".to_string() } else { slugify(first) };
        let id = Ulid::new();
        let lock = self.lock_for(id);
        let _g = lock.lock().unwrap_or_else(|e| e.into_inner());
        // Serialize the collision check and the name's claim (the note's write, or its `.assets` folder) so concurrent
        // creates pick distinct names.
        let gate = self.create_gate.lock().unwrap_or_else(|e| e.into_inner());
        self.check_root()?;
        let mut n = 1u32;
        let rel = loop {
            let s = if n == 1 { slug.clone() } else { format!("{slug}-{n}") };
            let rel = note_rel_path(&now, &s);
            // An orphan `<stem>.assets/` directory also claims the name.
            if !self.root.join(&rel).exists() && !self.root.join(&rel).with_extension("assets").is_dir() {
                break rel;
            }
            n += 1;
        };
        let abs = self.root.join(&rel);
        let folder = abs.parent().map(Path::to_path_buf).unwrap_or_else(|| self.root.clone());
        self.make_dir(&folder)?;
        // With attachments, their `.assets` folder claims the name, and the gate goes before they are written: a
        // picture's copy can take long, and no other create waits for it. A write that fails takes the folder back.
        let assets_dir = folder.join(assets_name(&rel));
        let claimed = !shots.is_empty();
        if claimed {
            self.make_dir(&assets_dir)?;
            drop(gate);
        }
        // PNGs first: no note ever references a missing PNG.
        let mut shots_w = match self.write_shots(&rel, &folder, shots) {
            Ok(w) => w,
            Err(e) => {
                if claimed {
                    let _ = fs::remove_dir(&assets_dir);
                }
                return Err(e.into());
            }
        };
        shots_w.made_dir |= claimed;
        let (entries, links) = (std::mem::take(&mut shots_w.entries), std::mem::take(&mut shots_w.links));
        let text = compose_with_links(body, &links);
        let attachments = crate::note::reconcile_attachments(&rel, &text, &entries, |p| file_mtime(&folder.join(p)));
        let out = crate::note::render_new_note(id, &now, &text, &attachments, ctx, extra_fm_tags, pins);
        self.write_note(&rel, &out, None, None, now.timestamp_millis())?;
        shots_w.keep();
        Ok(NoteRef { id, rel_path: rel })
    }

    pub fn append(
        &self,
        target: &NoteRef,
        text: &str,
        shots: &[NewAttachment],
        now: DateTime<FixedOffset>,
    ) -> Result<NoteRef, StoreError> {
        self.gate();
        self.append_inner(target, None, text, shots, now)
    }

    /// `append` to a file the index lists as a copy of the note `copy_of` (`Index::copy_of`): its front
    /// matter claims `copy_of`, and `target.id` is its path's own id. Refused (`IdMismatch`) unless both
    /// still hold. Returns `target`'s id.
    pub fn append_to_copy(
        &self,
        target: &NoteRef,
        copy_of: Ulid,
        text: &str,
        shots: &[NewAttachment],
        now: DateTime<FixedOffset>,
    ) -> Result<NoteRef, StoreError> {
        self.gate();
        self.append_inner(target, Some(copy_of), text, shots, now)
    }

    fn append_inner(
        &self,
        target: &NoteRef,
        copy_of: Option<Ulid>,
        text: &str,
        shots: &[NewAttachment],
        now: DateTime<FixedOffset>,
    ) -> Result<NoteRef, StoreError> {
        let abs = self.resolve(&target.rel_path)?;
        let lock = self.lock_for(target.id);
        let _g = lock.lock().unwrap_or_else(|e| e.into_inner());
        self.check_root()?;
        let (mut meta, mut existing, mut disk_id) = read_for_save(&abs, target, copy_of)?;
        let folder = abs.parent().map(Path::to_path_buf).unwrap_or_else(|| self.root.clone());
        // Front matter is already validated above; PNGs go down before the note that links them.
        let mut shots_w = self.write_shots(&target.rel_path, &folder, shots)?;
        let text = compose_with_links(text, &shots_w.links);
        let mut redone = false;
        let out = loop {
            let out = append_text_with(&existing, &now, &text, &target.rel_path, meta, &shots_w.entries, |p| {
                file_mtime(&folder.join(p))
            })
            .map_err(|_| StoreError::BadFrontMatter)?;
            // An outside save that landed since the read is read again and appended to, never
            // overwritten. Once: a file still changing under it is a `Conflict`, and nothing is written.
            let old = hex_hash(existing.as_bytes());
            let replaced = Version { text: &existing, hash: &old };
            if self.write_unless_overtaken(&abs, &target.rel_path, &out, replaced, meta.stamp(), now.timestamp_millis())? {
                break out;
            }
            if redone {
                return Err(StoreError::Conflict);
            }
            redone = true;
            (meta, existing, disk_id) = read_for_save(&abs, target, copy_of)?;
        };
        shots_w.keep();
        // With an id on disk the check passed: it is the target's, or the file is the target's copy.
        let id = match disk_id {
            Some(_) => target.id,
            None => parse_note(&target.rel_path, &out, now).map_err(|_| StoreError::BadFrontMatter)?.id,
        };
        Ok(NoteRef { id, rel_path: target.rel_path.clone() })
    }

    /// Writes `out` over the note at `abs`, read as `replaced` under `stamp` (`write_note`), unless an outside save has
    /// landed since: checked here (`unchanged_since`) and again just before the rename (`write_note`). `Ok(false)` when
    /// one has, and nothing is written.
    fn write_unless_overtaken(&self, abs: &Path, rel: &Path, out: &str, replaced: Version<'_>, stamp: Stamp, at_ms: i64) -> Result<bool, StoreError> {
        if !self.unchanged_since(abs, stamp)? {
            return Ok(false);
        }
        match self.write_note(rel, out, Some(replaced), Some(stamp), at_ms) {
            Ok(()) => Ok(true),
            Err(StoreError::Conflict) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Replaces the whole note at `rel` with `text` when its bytes still hash to `expect` (else `Conflict`), under the
    /// note's lock, as an own write; history records it `Merged` with parent `expect`. An outside save landing after
    /// the check is a `Conflict` too (`write_text`), and nothing is written. The text needn't have front matter: a
    /// merge of notes written elsewhere keeps what they had.
    pub fn write_merged(&self, rel: &Path, expect: &str, text: &str) -> Result<(), StoreError> {
        self.gate();
        let abs = self.resolve(rel)?;
        let (meta, bytes) = stat_then_read(&abs)?;
        let old = hex_hash(&bytes);
        if !old.eq_ignore_ascii_case(expect) {
            return Err(StoreError::Conflict);
        }
        let existing = utf8(bytes)?;
        // The lock is the note's id's, which only its text tells: the stamp shows nothing changed since it was read.
        let lock = self.lock_for(note_key(rel, &existing));
        let _g = lock.lock().unwrap_or_else(|e| e.into_inner());
        self.check_root()?;
        if !self.unchanged_since(&abs, meta.stamp())? {
            return Err(StoreError::Conflict);
        }
        let replaced = Version { text: &existing, hash: &old };
        self.write_text(rel, text, Some(replaced), Some(meta.stamp()), true, Local::now().timestamp_millis())
    }

    /// Renames the conflict copy `copy` (`copies::copy_name`) to `note`, unless `note` exists or is in the cloud
    /// (`Conflict`): a note deleted on one device while edited on another comes back. A note that appears meanwhile is
    /// never written over (`rename_no_clobber`).
    pub fn rename_copy_back(&self, copy: &Path, note: &Path) -> Result<(), StoreError> {
        self.gate();
        let to = self.resolve(note)?;
        let from = self.resolve_copy(copy)?;
        // Held as a create holds it, so no create takes the name meanwhile.
        let _gate = self.create_gate.lock().unwrap_or_else(|e| e.into_inner());
        self.check_root()?;
        // Only its iCloud stub may be there: a link beside the stub would be a second note at the name.
        if self.is_stand_in(&to) {
            return Err(StoreError::Conflict);
        }
        self.rename_no_clobber(&from, &to)
    }

    /// Renames `from` to `to`, never over a file there: a name that's taken is a `Conflict`, and a `from` that's gone is
    /// `TargetMissing`. On macOS it's one rename that refuses a taken name (`fsutil::rename_no_clobber`). Elsewhere, and on a macOS
    /// volume that can't do that, `to` is made a hard link to `from`, which fails when the name is taken, then `from`
    /// goes; where hard links aren't supported either, the name is checked, then renamed.
    fn rename_no_clobber(&self, from: &Path, to: &Path) -> Result<(), StoreError> {
        self.test_hook();
        match crate::fsutil::rename_no_clobber(from, to) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(StoreError::Conflict),
            r => r.map_err(missing),
        }
    }

    /// A free name for a held copy of `note` (`copies::held_copy_name`): at `at`, or a second later while the name is
    /// taken, by a file or by one still in the cloud. The caller holds `create_gate`.
    fn free_held_name(&self, note: &Path, mut at: DateTime<FixedOffset>) -> PathBuf {
        loop {
            let rel = crate::copies::held_copy_name(note, at);
            let abs = self.root.join(&rel);
            if fs::symlink_metadata(&abs).is_err() && !self.is_stand_in(&abs) {
                return rel;
            }
            at += chrono::Duration::seconds(1);
        }
    }

    /// Writes `text` beside `note` as `copies::held_copy_name(note, at)` (a second later while taken), as an own write.
    /// Returns its path from the notes folder. A file that takes the name meanwhile is never written over: the write is
    /// refused (`Conflict`). The history records nothing: whose text it is, the caller knows.
    pub fn write_held_copy(&self, note: &Path, text: &str, at: DateTime<FixedOffset>) -> Result<PathBuf, StoreError> {
        self.gate();
        self.resolve(note)?;
        let _gate = self.create_gate.lock().unwrap_or_else(|e| e.into_inner());
        self.check_root()?;
        let rel = self.free_held_name(note, at);
        let abs = self.root.join(&rel);
        self.write_own(&rel, &abs, text.as_bytes(), || match fs::symlink_metadata(&abs) {
            Ok(_) => Err(StoreError::Conflict),
            Err(_) => Ok(()),
        })?;
        Ok(rel)
    }

    /// Renames the note at `rel` to a held copy of `note` (`copies::held_copy_name(note, at)`, a second later while
    /// taken), never over another file (`rename_no_clobber`): a duplicate that waits for a choice. Returns the held
    /// copy's path from the notes folder.
    pub fn rename_to_held(&self, rel: &Path, note: &Path, at: DateTime<FixedOffset>) -> Result<PathBuf, StoreError> {
        self.gate();
        let from = self.resolve(rel)?;
        self.resolve(note)?;
        let _gate = self.create_gate.lock().unwrap_or_else(|e| e.into_inner());
        self.check_root()?;
        let held = self.free_held_name(note, at);
        self.rename_no_clobber(&from, &self.root.join(&held))?;
        Ok(held)
    }

    /// Gives the note at `rel` a new front-matter `id` (`Ulid::new()`), as an own write recorded `Here`: a duplicate
    /// kept as a note of its own. Nothing else changes but what keeps the note's date through the write
    /// (`note::set_id_text`). As in `set_pin`, an outside save landing after the read is read again and given the id;
    /// once more is a `Conflict`, and nothing is written.
    pub fn give_new_id(&self, rel: &Path) -> Result<NoteRef, StoreError> {
        self.gate();
        let abs = self.resolve(rel)?;
        let id = Ulid::new();
        let mut redone = false;
        loop {
            let (meta, bytes) = stat_then_read(&abs)?;
            let existing = String::from_utf8(bytes).map_err(|_| StoreError::BadFrontMatter)?;
            // The lock is the note's id's as it is now, which only its text tells; the stamp shows nothing changed.
            let lock = self.lock_for(note_key(rel, &existing));
            let _g = lock.lock().unwrap_or_else(|e| e.into_inner());
            self.check_root()?;
            let out = crate::note::set_id_text(&existing, id, rel, meta).map_err(|_| StoreError::BadFrontMatter)?;
            let old = hex_hash(existing.as_bytes());
            let replaced = Version { text: &existing, hash: &old };
            if self.write_unless_overtaken(&abs, rel, &out, replaced, meta.stamp(), Local::now().timestamp_millis())? {
                return Ok(NoteRef { id, rel_path: rel.to_path_buf() });
            }
            if redone {
                return Err(StoreError::Conflict);
            }
            redone = true;
        }
    }

    /// Pins the note to the page `page_uri` (`on`) or unpins it (`note::set_pin_text`), as the user asked:
    /// only its `notrino_pins` changes, and whatever keeps its id and date. True when the file changed;
    /// a pin already there, or an unpin of one that isn't, writes nothing. `copy_of` is as for
    /// `append_to_copy`, else `None`.
    ///
    /// Made as a save is, under the note's lock: refused when the notes folder is gone (`Io`), when the file
    /// is gone (`TargetMissing`) or holds another note (`IdMismatch`), and when its front matter can't take
    /// the pin or `page_uri` is no page address (`BadFrontMatter`). An outside save landing after the read is read
    /// again and pinned, never overwritten; once more is a `Conflict`, and nothing is written.
    pub fn set_pin(&self, target: &NoteRef, copy_of: Option<Ulid>, page_uri: &str, on: bool) -> Result<bool, StoreError> {
        self.gate();
        let abs = self.resolve(&target.rel_path)?;
        let lock = self.lock_for(target.id);
        let _g = lock.lock().unwrap_or_else(|e| e.into_inner());
        self.check_root()?;
        let mut redone = false;
        loop {
            let (meta, existing, _) = read_for_save(&abs, target, copy_of)?;
            let out = crate::note::set_pin_text(&existing, page_uri, on, &target.rel_path, meta)
                .map_err(|_| StoreError::BadFrontMatter)?;
            let Some(out) = out else { return Ok(false) };
            let old = hex_hash(existing.as_bytes());
            let replaced = Version { text: &existing, hash: &old };
            if self.write_unless_overtaken(&abs, &target.rel_path, &out, replaced, meta.stamp(), Local::now().timestamp_millis())? {
                return Ok(true);
            }
            if redone {
                return Err(StoreError::Conflict);
            }
            redone = true;
        }
    }

    /// Adds, removes or renames a tag of the note (`note::edit_tags_text`), as the user asked: only its `tags` and
    /// the tag words of its body change, and whatever keeps its id and date. True when the file changed; an edit
    /// that changes nothing writes nothing. `copy_of` is as for `append_to_copy`, else `None`.
    ///
    /// Made as `set_pin` is, under the note's lock, with its refusals, and `InCloud` first, before any read, for a
    /// note that is only a stand-in (`is_stand_in`). An outside save landing after the read is read again and
    /// edited, never overwritten; once more is a `Conflict`, and nothing is written.
    pub fn edit_tags(&self, target: &NoteRef, copy_of: Option<Ulid>, edit: &crate::note::TagEdit) -> Result<bool, StoreError> {
        self.gate();
        let abs = self.resolve(&target.rel_path)?;
        if self.is_stand_in(&abs) {
            return Err(StoreError::InCloud);
        }
        let lock = self.lock_for(target.id);
        let _g = lock.lock().unwrap_or_else(|e| e.into_inner());
        self.check_root()?;
        let mut redone = false;
        loop {
            let (meta, existing, _) = read_for_save(&abs, target, copy_of)?;
            let out = crate::note::edit_tags_text(&existing, edit, &target.rel_path, meta)
                .map_err(|_| StoreError::BadFrontMatter)?;
            let Some(out) = out else { return Ok(false) };
            let old = hex_hash(existing.as_bytes());
            let replaced = Version { text: &existing, hash: &old };
            if self.write_unless_overtaken(&abs, &target.rel_path, &out, replaced, meta.stamp(), Local::now().timestamp_millis())? {
                return Ok(true);
            }
            if redone {
                return Err(StoreError::Conflict);
            }
            redone = true;
        }
    }

    /// Parsed note plus the blake3 hex of the file's bytes, for a later `replace_body`.
    pub fn read_for_edit(&self, rel: &Path) -> Result<(ParsedNote, String), StoreError> {
        self.gate();
        let abs = self.resolve(rel)?;
        let (meta, bytes) = stat_then_read(&abs)?;
        let hash = hex_hash(&bytes);
        let text = String::from_utf8(bytes).map_err(|_| StoreError::BadFrontMatter)?;
        let folder = abs.parent().map(Path::to_path_buf).unwrap_or_else(|| self.root.clone());
        let note = parse_note_with(rel, &text, meta, |p| file_mtime(&folder.join(p)))
            .map_err(|_| StoreError::BadFrontMatter)?;
        Ok((note, hash))
    }

    /// Replaces the note's body if the file still hashes to `base_hash`; otherwise `Conflict`
    /// and nothing is written (not even screenshots).
    pub fn replace_body(
        &self,
        target: &NoteRef,
        base_hash: &str,
        body: &str,
        shots: &[NewAttachment],
        now: DateTime<FixedOffset>,
    ) -> Result<NoteRef, StoreError> {
        self.gate();
        self.replace_body_inner(target, None, Some(base_hash), body, shots, now)
    }

    /// Like `replace_body`, but replaces whatever is on disk (the hash check happens nowhere,
    /// so a write landing after a reported conflict can't cause a second one).
    pub fn replace_body_force(
        &self,
        target: &NoteRef,
        body: &str,
        shots: &[NewAttachment],
        now: DateTime<FixedOffset>,
    ) -> Result<NoteRef, StoreError> {
        self.gate();
        self.replace_body_inner(target, None, None, body, shots, now)
    }

    /// `replace_body` (with `base_hash`) or `replace_body_force` (without) for a file the index lists as
    /// a copy of `copy_of`; the id rule is `append_to_copy`'s. Returns `target`'s id.
    pub fn replace_body_of_copy(
        &self,
        target: &NoteRef,
        copy_of: Ulid,
        base_hash: Option<&str>,
        body: &str,
        shots: &[NewAttachment],
        now: DateTime<FixedOffset>,
    ) -> Result<NoteRef, StoreError> {
        self.gate();
        self.replace_body_inner(target, Some(copy_of), base_hash, body, shots, now)
    }

    fn replace_body_inner(
        &self,
        target: &NoteRef,
        copy_of: Option<Ulid>,
        base_hash: Option<&str>,
        body: &str,
        shots: &[NewAttachment],
        now: DateTime<FixedOffset>,
    ) -> Result<NoteRef, StoreError> {
        if body.trim().is_empty() && shots.is_empty() {
            return Err(StoreError::EmptyNote);
        }
        let abs = self.resolve(&target.rel_path)?;
        let lock = self.lock_for(target.id);
        let _g = lock.lock().unwrap_or_else(|e| e.into_inner());
        self.check_root()?;
        let (meta, bytes) = stat_then_read(&abs)?;
        let old = hex_hash(&bytes);
        if base_hash.is_some_and(|h| !old.eq_ignore_ascii_case(h)) {
            return Err(StoreError::Conflict);
        }
        let existing = String::from_utf8(bytes).map_err(|_| StoreError::BadFrontMatter)?;
        let doc = frontmatter::parse(&existing).map_err(|_| StoreError::BadFrontMatter)?;
        let disk_id = front_matter_id(&doc);
        check_id(target, disk_id, copy_of)?;
        let folder = abs.parent().map(Path::to_path_buf).unwrap_or_else(|| self.root.clone());
        let mut shots_w = self.write_shots(&target.rel_path, &folder, shots)?;
        let text = compose_with_links(body, &shots_w.links);
        let out = replace_body_text_with(&existing, &text, &now, &target.rel_path, meta, &shots_w.entries, |p| {
            file_mtime(&folder.join(p))
        })
        .map_err(|_| StoreError::BadFrontMatter)?;
        // An outside save that landed since the hash check is the user's newer text: a `Conflict`, so
        // the conflict bar shows it, never overwritten. Checked here, and again just before the rename
        // (`write_note`). A forced save replaces whatever is there.
        let read_as = base_hash.map(|_| meta.stamp());
        if read_as.is_some() && !self.unchanged_since(&abs, meta.stamp())? {
            return Err(StoreError::Conflict);
        }
        let replaced = Version { text: &existing, hash: &old };
        self.write_note(&target.rel_path, &out, Some(replaced), read_as, now.timestamp_millis())?;
        shots_w.keep();
        let id = match disk_id {
            Some(_) => target.id,
            None => parse_note(&target.rel_path, &out, now).map_err(|_| StoreError::BadFrontMatter)?.id,
        };
        Ok(NoteRef { id, rel_path: target.rel_path.clone() })
    }

    pub fn read(&self, rel: &Path) -> Result<ParsedNote, StoreError> {
        self.gate();
        self.read_with_bytes(rel).map(|(n, _)| n)
    }

    /// `read`, with the bytes it parsed.
    pub(crate) fn read_with_bytes(&self, rel: &Path) -> Result<(ParsedNote, Vec<u8>), StoreError> {
        let abs = self.resolve(rel)?;
        let (meta, bytes) = stat_then_read(&abs)?;
        let text = utf8(bytes)?;
        let folder = abs.parent().map(Path::to_path_buf).unwrap_or_else(|| self.root.clone());
        let n = parse_note_with(rel, &text, meta, |p| file_mtime(&folder.join(p))).map_err(|_| StoreError::BadFrontMatter)?;
        Ok((n, text.into_bytes()))
    }

    /// Absolute path of an attachment file, only if `rel` is a plain relative path (no `..`,
    /// root or prefix) and so stays inside the note's folder.
    pub fn attachment_path(&self, note_rel: &Path, rel: &Path) -> Option<PathBuf> {
        let abs = self.resolve(note_rel).ok()?;
        let ok = !rel.as_os_str().is_empty() && rel.components().all(|c| matches!(c, Component::Normal(_)));
        if ok {
            Some(abs.parent()?.join(rel))
        } else {
            None
        }
    }

    /// Existing OCR sidecar text of the note's screenshots, joined with a blank line.
    /// Missing, unreadable or unsafe sidecar paths contribute nothing.
    pub fn ocr_text(&self, n: &ParsedNote) -> String {
        self.gate();
        self.sidecar_text(n, false).unwrap_or_default()
    }

    /// `ocr_text`, never reading a sidecar that is a stand-in (`is_stand_in`): `None` when one is.
    pub fn local_ocr_text(&self, n: &ParsedNote) -> Option<String> {
        self.gate();
        self.sidecar_text(n, true)
    }

    /// `ocr_text`; with `local`, `None` as soon as a sidecar is a stand-in, which is never read.
    fn sidecar_text(&self, n: &ParsedNote, local: bool) -> Option<String> {
        let mut parts = Vec::new();
        for a in &n.attachments {
            let Some(p) = a.ocr.as_ref().and_then(|o| self.attachment_path(&n.rel_path, o)) else { continue };
            if local && self.is_stand_in(&p) {
                return None;
            }
            if let Ok(t) = fs::read_to_string(&p) {
                let t = t.trim();
                if !t.is_empty() {
                    parts.push(t.to_string());
                }
            }
        }
        Some(parts.join("\n\n"))
    }

    /// Writes `a`'s OCR sidecar atomically (never the note) and records its hash as ours. Then its failure marker, if
    /// any, goes: the tries that failed before no longer count.
    pub fn write_ocr(&self, note_rel: &Path, a: &Attachment, text: &str) -> Result<(), StoreError> {
        self.gate();
        let ocr = a.ocr.as_ref().ok_or(StoreError::InvalidPath)?;
        let abs = self.attachment_path(note_rel, ocr).ok_or(StoreError::InvalidPath)?;
        self.check_root()?;
        let rel = note_rel.parent().unwrap_or(Path::new("")).join(ocr);
        self.write_own(&rel, &abs, text.as_bytes(), || Ok(()))?;
        if let Some((_, marker)) = self.ocr_marker(note_rel, a) {
            let _ = fs::remove_file(marker);
        }
        Ok(())
    }

    /// `a`'s OCR failure marker, `screen-<n>-<hash6>.ocr.failed` beside its PNG (the sidecar path with the extension `failed`; sidecars and failure markers follow the picture's stem):
    /// the path from the root, which keys its own-write record, and the absolute one. `None` without a safe sidecar
    /// path.
    pub(crate) fn ocr_marker(&self, note_rel: &Path, a: &Attachment) -> Option<(PathBuf, PathBuf)> {
        let ocr = a.ocr.as_ref()?;
        let marker = ocr.with_extension("failed");
        if marker == *ocr {
            return None; // a hand-written sidecar path ending in `.failed`: never its own marker
        }
        let abs = self.attachment_path(note_rel, &marker)?;
        Some((note_rel.parent().unwrap_or(Path::new("")).join(marker), abs))
    }

    /// How many times OCR failed on `a` (its failure marker's count): 0 when there is no marker or it can't be read.
    pub fn ocr_failures(&self, note_rel: &Path, a: &Attachment) -> u32 {
        self.gate();
        self.ocr_marker(note_rel, a)
            .and_then(|(_, abs)| fs::read_to_string(abs).ok())
            .and_then(|t| t.trim().parse().ok())
            .unwrap_or(0)
    }

    /// Counts one more failed OCR try on `a`: its failure marker is written (atomically, as an own write) with the new
    /// count, decimal and a newline, which is returned. At `OCR_TRIES` the screenshot is no longer pending.
    pub fn note_ocr_failure(&self, note_rel: &Path, a: &Attachment) -> Result<u32, StoreError> {
        self.gate();
        let (rel, abs) = self.ocr_marker(note_rel, a).ok_or(StoreError::InvalidPath)?;
        self.check_root()?;
        let n = self.ocr_failures(note_rel, a).saturating_add(1);
        self.write_own(&rel, &abs, format!("{n}\n").as_bytes(), || Ok(()))?;
        Ok(n)
    }

    /// Screenshots whose PNG exists and whose (safe) sidecar path has no file yet, unless OCR already failed on them
    /// `OCR_TRIES` times, or their failure marker is a stand-in (`is_stand_in`), whose count is never read.
    pub fn pending_ocr(&self, n: &ParsedNote) -> Vec<Attachment> {
        self.gate();
        n.attachments
            .iter()
            .filter(|a| {
                let is_png = a.file.extension().is_some_and(|e| e.eq_ignore_ascii_case("png"));
                let png = is_png && self.attachment_path(&n.rel_path, &a.file).is_some_and(|p| p.is_file());
                let sidecar = a.ocr.as_ref().and_then(|o| self.attachment_path(&n.rel_path, o));
                let marker_in_cloud = || self.ocr_marker(&n.rel_path, a).is_some_and(|(_, m)| self.is_stand_in(&m));
                png && sidecar.is_some_and(|p| !p.exists())
                    && !marker_in_cloud()
                    && self.ocr_failures(&n.rel_path, a) < OCR_TRIES
            })
            .cloned()
            .collect()
    }

    /// `rel` as an absolute path, only if it is a plain relative path (no `..`, root or prefix) below Nōtrino's own
    /// folder (`projects::is_aux`), never the folder itself.
    fn resolve_aux(&self, rel: &Path) -> Result<PathBuf, StoreError> {
        let plain = rel.components().all(|c| matches!(c, Component::Normal(_)));
        if plain && rel.components().count() > 1 && crate::projects::is_aux(rel) {
            Ok(self.root.join(rel))
        } else {
            Err(StoreError::InvalidPath)
        }
    }

    /// Writes `text` to `rel` in Nōtrino's own folder (`notrino/…`; anything else is `InvalidPath`): the root is
    /// checked, the folders are made through the guard (never the root), and the file is written atomically as the
    /// app's own write, so the watcher stays quiet.
    pub fn write_aux(&self, rel: &Path, text: &str) -> Result<(), StoreError> {
        self.gate();
        let abs = self.resolve_aux(rel)?;
        self.check_root()?;
        if let Some(dir) = abs.parent() {
            self.make_dir(dir)?;
        }
        self.write_own(rel, &abs, text.as_bytes(), || Ok(())).map(drop)
    }

    /// Removes `rel` from Nōtrino's own folder (as `write_aux` checks it). A file already gone is done, unless the
    /// notes folder went too. Either way the app's own-write records for `rel` go: the same bytes put back from outside
    /// (a sync bringing back a project confirmed on another Mac) are a change the watcher reports.
    pub fn remove_aux(&self, rel: &Path) -> Result<(), StoreError> {
        self.gate();
        let abs = self.resolve_aux(rel)?;
        self.check_root()?;
        match fs::remove_file(&abs) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => self.check_root()?,
            Err(e) => return Err(e.into()),
        }
        // A late event from the write before finds the file missing: it is reported as a removal all the same.
        self.own.lock().unwrap_or_else(|e| e.into_inner()).remove(rel);
        Ok(())
    }

    /// Whether `hash` is the newest write the app recorded for `rel`. Only the newest: bytes the app
    /// wrote earlier, put back from outside (an undo, a sync restoring an older copy), are a change
    /// to report. The older entries are there so a failed write can hand "newest" back.
    pub fn is_own_write(&self, rel: &Path, hash: &[u8; 32]) -> bool {
        let m = self.own.lock().unwrap_or_else(|e| e.into_inner());
        m.get(rel).and_then(|r| r.back()).is_some_and(|(h, _)| h == hash)
    }

    /// The byte length of the newest write the app recorded for `rel` (`record_own`): a file of another length isn't
    /// that write, so a watcher need not read it to tell.
    pub fn own_write_len(&self, rel: &Path) -> Option<u64> {
        let m = self.own.lock().unwrap_or_else(|e| e.into_inner());
        m.get(rel).and_then(|r| r.back()).map(|&(_, len)| len)
    }

    /// Copies `pictures` into the `.assets` folder of the note at `note_rel` (`copy_in`), for a note being edited: the
    /// note file is never touched, and the caller puts the lines in. Refused when the path is no note's (`InvalidPath`),
    /// when the notes folder is gone, or when the folder can't be made (`Io`). A picture that can't be copied goes in
    /// `failed`, and the rest still copy; a folder this call made stays only when something was copied into it.
    pub fn attach_pictures(&self, note_rel: &Path, pictures: &[PictureSource]) -> Result<AttachOutcome, StoreError> {
        self.gate();
        let abs = self.resolve(note_rel)?;
        self.check_root()?;
        let assets = assets_name(note_rel);
        let dir = abs.parent().unwrap_or(&self.root).join(&assets);
        let made_dir = !dir.exists();
        self.make_dir(&dir)?;
        let rel_dir = note_rel.parent().unwrap_or(Path::new("")).join(&assets);
        let mut out = AttachOutcome::default();
        for p in pictures {
            match self.copy_in(p, &dir, &rel_dir, &out.copies) {
                Ok(Placed { name, made }) => {
                    let file = PathBuf::from(format!("{assets}/{name}"));
                    out.lines.push(match p {
                        PictureSource::Screenshot { captured, .. } => screenshot_link(&file, captured),
                        _ => picture_link(&file),
                    });
                    if made {
                        out.copies.push(dir.join(name));
                    }
                }
                Err(e) => out.failed.push((p.name(), e.kind())),
            }
        }
        if made_dir && out.lines.is_empty() {
            let _ = fs::remove_dir(&dir);
        }
        Ok(out)
    }

    /// Takes back an attach whose lines never went in (`attach_pictures`): removes `copies`, the files it made
    /// (`AttachOutcome::copies`), and nothing else. A file another attach or a save linked since it was made
    /// (`copy_in`) is kept: its line would point at nothing, and a kept file costs disk, never a broken line. Each path
    /// handled is no longer counted as linked. One already gone is logged.
    pub fn take_back(&self, copies: &[PathBuf]) {
        self.gate();
        let mut reused = self.reused.lock().unwrap_or_else(|e| e.into_inner());
        for path in copies {
            if reused.remove(path) {
                log::info!("keeping the copy {}: a line linked it since it was made", path.display());
            } else if let Err(e) = fs::remove_file(path) {
                log::warn!("removing the copy {}: {e}", path.display());
            }
        }
    }
}

/// Where `copy_in` put a picture: its name in the `.assets` folder, and whether this call made that file (false: a
/// file there with the same bytes, which the line links instead).
struct Placed {
    name: String,
    made: bool,
}

/// The hash of the file at `path`, as `content_hash` gives it for its bytes.
fn hash_file(path: &Path) -> io::Result<[u8; 32]> {
    copy_hashing(&mut fs::File::open(path)?, &mut io::sink()).map(|(h, _)| h)
}

/// Copies all of `from` into `to` and returns its content hash (as `content_hash` gives it), computed as it goes.
fn copy_hashing(from: &mut impl io::Read, to: &mut impl io::Write) -> io::Result<([u8; 32], u64)> {
    let mut hasher = blake3::Hasher::new();
    let mut total = 0u64;
    let mut buf = vec![0; 256 * 1024];
    loop {
        match from.read(&mut buf) {
            Ok(0) => return Ok((*hasher.finalize().as_bytes(), total)),
            Ok(n) => {
                total += n as u64;
                hasher.update(&buf[..n]);
                to.write_all(&buf[..n])?;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
}

/// The name a file copied into a folder holding `taken` gets: `<wanted_stem>.<ext>` (`numbered`:
/// `<wanted_stem>-1.<ext>`), else with `-2`, `-3`… on the stem. A stem `S` is taken when a name in `taken`, ignoring
/// case, is `S` or starts with `S.`, so a copy never shares another file's OCR sidecar (`S.ocr.txt`).
fn free_name(taken: &[String], wanted_stem: &str, ext: &str, numbered: bool) -> String {
    let taken: Vec<String> = taken.iter().map(|t| t.to_lowercase()).collect();
    let is_taken = |stem: &str| {
        let stem = stem.to_lowercase();
        taken.iter().any(|t| t.strip_prefix(&stem).is_some_and(|rest| rest.is_empty() || rest.starts_with('.')))
    };
    let mut n = u32::from(numbered); // 0: the stem as it is
    loop {
        let stem = if n == 0 { wanted_stem.to_string() } else { format!("{wanted_stem}-{n}") };
        if !is_taken(&stem) {
            return if ext.is_empty() { stem } else { format!("{stem}.{ext}") };
        }
        n = n.max(1) + 1;
    }
}

/// The first 3 bytes of a content hash as 6 lowercase hex digits: the mark in a picture's name.
fn hash6(hash: &[u8; 32]) -> String {
    hash[..3].iter().map(|b| format!("{b:02x}")).collect()
}

/// `<stem>-<n>-<mark>.<ext>` for the smallest `n >= 1` such that no name in `taken` (ignoring case) starts with
/// `<stem>-<n>.` or `<stem>-<n>-`: a number is taken by the old form (`screen-3.png`, its sidecars) and the marked
/// one (`screen-3-ab12cd.png`) alike. Two devices that name a first picture before a sync differ by mark.
fn marked_name(taken: &[String], stem: &str, mark: &str, ext: &str) -> String {
    let taken: Vec<String> = taken.iter().map(|t| t.to_lowercase()).collect();
    let stem = stem.to_lowercase();
    let is_taken = |n: u32| {
        let (dot, dash) = (format!("{stem}-{n}."), format!("{stem}-{n}-"));
        taken.iter().any(|t| t.starts_with(&dot) || t.starts_with(&dash))
    };
    let n = (1..).find(|&n| !is_taken(n)).unwrap_or(1);
    format!("{stem}-{n}-{mark}.{ext}")
}

/// Test helpers: the names the store gives `bytes` as its `n`th screenshot or pasted picture.
#[cfg(test)]
pub(crate) fn sname(n: u32, bytes: &[u8]) -> String {
    format!("screen-{n}-{}.png", hash6(&content_hash(bytes)))
}
#[cfg(test)]
pub(crate) fn sstem(n: u32, bytes: &[u8]) -> String {
    format!("screen-{n}-{}", hash6(&content_hash(bytes)))
}
#[cfg(test)]
pub(crate) fn pname(n: u32, bytes: &[u8], ext: &str) -> String {
    format!("pasted-{n}-{}.{ext}", hash6(&content_hash(bytes)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dt(s: &str) -> DateTime<FixedOffset> {
        DateTime::parse_from_rfc3339(s).unwrap()
    }
    fn store() -> (tempfile::TempDir, NoteStore) {
        let d = tempfile::tempdir().unwrap();
        let s = NoteStore::open(d.path()).unwrap();
        (d, s)
    }
    const T: &str = "2026-11-08T09:42:13-08:00";

    #[test]
    fn is_send_sync() {
        fn f<T: Send + Sync>() {}
        f::<NoteStore>();
    }

    #[test]
    fn create_writes_file_at_expected_path_and_parses_back() {
        let (d, s) = store();
        for hidden in [crate::hidden::DIR, crate::hidden::LEGACY_DIR] {
            assert!(!d.path().join(hidden).exists(), "opening the store makes no {hidden}");
        }
        let r = s.create("Hello world #x", &[], None, dt(T)).unwrap();
        assert_eq!(r.rel_path, PathBuf::from("2026/11/2026-11-08/0942-hello-world.md"));
        assert!(d.path().join(&r.rel_path).is_file());
        let n = s.read(&r.rel_path).unwrap();
        assert_eq!(n.id, r.id);
        assert_eq!(n.body, "Hello world #x");
        assert_eq!(n.created, dt(T));
        assert_eq!(n.tags[0].display, "x");
    }

    #[test]
    fn create_collision_suffixes() {
        let (_d, s) = store();
        let a = s.create("Same", &[], None, dt(T)).unwrap();
        let b = s.create("Same", &[], None, dt(T)).unwrap();
        let c = s.create("Same", &[], None, dt(T)).unwrap();
        assert!(a.rel_path.ends_with("0942-same.md"));
        assert!(b.rel_path.ends_with("0942-same-2.md"));
        assert!(c.rel_path.ends_with("0942-same-3.md"));
    }

    #[test]
    fn create_rejects_empty() {
        let (_d, s) = store();
        assert!(matches!(s.create("  \n", &[], None, dt(T)), Err(StoreError::EmptyNote)));
    }

    #[test]
    fn append_adds_block_and_updates_tags() {
        let (_d, s) = store();
        let r = s.create("a #one", &[], None, dt(T)).unwrap();
        let r2 = s.append(&r, "b #two", &[], dt("2026-11-08T10:31:00-08:00")).unwrap();
        assert_eq!(r2.id, r.id);
        let n = s.read(&r.rel_path).unwrap();
        assert!(n.body.ends_with("\n\n*+ 2026-11-08 10:31*\nb #two"));
        let t: Vec<_> = n.tags.iter().map(|t| t.display.as_str()).collect();
        assert_eq!(t, ["one", "two"]);
        assert!(n.updated.is_some());
    }

    #[test]
    fn append_missing_file_is_target_missing() {
        let (_d, s) = store();
        let r = NoteRef { id: Ulid::new(), rel_path: PathBuf::from("2026/nope.md") };
        assert!(matches!(s.append(&r, "x", &[], dt(T)), Err(StoreError::TargetMissing)));
    }

    #[test]
    fn append_id_mismatch() {
        let (d, s) = store();
        let r = s.create("a", &[], None, dt(T)).unwrap();
        let other = crate::note::render_new(Ulid::new(), &dt(T), "other");
        fs::write(d.path().join(&r.rel_path), other).unwrap();
        assert!(matches!(s.append(&r, "x", &[], dt(T)), Err(StoreError::IdMismatch)));
    }

    #[test]
    fn append_bad_front_matter_refused_file_untouched() {
        let (d, s) = store();
        let r = s.create("a", &[], None, dt(T)).unwrap();
        let p = d.path().join(&r.rel_path);
        fs::write(&p, "---\n: [\n---\nx").unwrap();
        let before = fs::read(&p).unwrap();
        assert!(matches!(s.append(&r, "y", &[], dt(T)), Err(StoreError::BadFrontMatter)));
        assert_eq!(fs::read(&p).unwrap(), before);
    }

    #[test]
    fn append_to_note_without_front_matter_keeps_id_and_created() {
        let (d, s) = store();
        let rel = PathBuf::from("plain.md");
        fs::write(d.path().join(&rel), "plain text\n").unwrap();
        let n = s.read(&rel).unwrap();
        let r = s.append(&NoteRef { id: n.id, rel_path: rel.clone() }, "more", &[], dt(T)).unwrap();
        assert_eq!(r.id, n.id, "index id stays stable");
        let after = s.read(&rel).unwrap();
        assert_eq!(after.id, n.id);
        assert_eq!(after.created, n.created, "hand-written note keeps its date");
    }

    #[test]
    fn own_write_hash_recognized() {
        let (d, s) = store();
        let r = s.create("a", &[], None, dt(T)).unwrap();
        let h = content_hash(&fs::read(d.path().join(&r.rel_path)).unwrap());
        assert!(s.is_own_write(&r.rel_path, &h));
        s.append(&r, "b", &[], dt(T)).unwrap();
        // An outside revert to bytes the app once wrote is not ours: only the newest write is.
        assert!(!s.is_own_write(&r.rel_path, &h), "an earlier own write is not the newest");
        let h2 = content_hash(&fs::read(d.path().join(&r.rel_path)).unwrap());
        assert!(s.is_own_write(&r.rel_path, &h2));
        assert!(!s.is_own_write(&r.rel_path, &content_hash(b"external edit")));
    }

    #[test]
    fn a_failed_write_leaves_the_write_before_it_the_newest() {
        let (d, s) = store();
        let rel = PathBuf::from("blocked/n.md");
        let before = content_hash(b"before");
        s.record_own(&rel, before, 6);
        fs::write(d.path().join("blocked"), "file, not dir").unwrap();
        assert!(s.write_note(&rel, "---\nid: 1\n---\nhello", None, None, 0).is_err());
        assert!(s.is_own_write(&rel, &before));
    }

    #[test]
    fn unsafe_paths_rejected() {
        let (_d, s) = store();
        let hidden = |h: &str| Path::new(h).join("draft.md").to_string_lossy().into_owned();
        for p in ["../x.md".into(), "/etc/x.md".into(), "a/../../x.md".into(), hidden(crate::hidden::LEGACY_DIR), hidden(crate::hidden::DIR)] {
            let rel = PathBuf::from(&p);
            assert!(matches!(s.read(&rel), Err(StoreError::InvalidPath)), "read {p}");
            let r = NoteRef { id: Ulid::new(), rel_path: rel };
            assert!(matches!(s.append(&r, "x", &[], dt(T)), Err(StoreError::InvalidPath)), "append {p}");
        }
    }

    #[test]
    fn an_aux_write_stays_under_notrino_and_inside_the_root() {
        let (d, s) = store();
        let rel = Path::new("notrino").join("projects").join("a.md");
        s.write_aux(&rel, "rule").unwrap();
        assert_eq!(fs::read_to_string(d.path().join(&rel)).unwrap(), "rule");
        assert!(s.is_own_write(&rel, &content_hash(b"rule")), "the app's own write");
        for p in ["a.md", "../x.md", "/abs.md", "notrino/../a.md", "notrino", ""] {
            let bad = PathBuf::from(p);
            assert!(matches!(s.write_aux(&bad, "x"), Err(StoreError::InvalidPath)), "write {p:?}");
            assert!(matches!(s.remove_aux(&bad), Err(StoreError::InvalidPath)), "remove {p:?}");
        }
        assert!(!d.path().join("a.md").exists());
        s.remove_aux(&rel).unwrap();
        assert!(!d.path().join(&rel).exists());
        assert!(!s.is_own_write(&rel, &content_hash(b"rule")), "a removed file's bytes are no longer ours");
        s.remove_aux(&rel).unwrap();
        // Gone before the app removes it: the record goes all the same.
        s.write_aux(&rel, "again").unwrap();
        fs::remove_file(d.path().join(&rel)).unwrap();
        s.remove_aux(&rel).unwrap();
        assert!(!s.is_own_write(&rel, &content_hash(b"again")));
    }

    #[test]
    fn failed_write_does_not_leave_own_hash() {
        let (d, s) = store();
        let rel = PathBuf::from("blocked/n.md");
        fs::write(d.path().join("blocked"), "file, not dir").unwrap();
        let text = "---\nid: 1\n---\nhello";
        assert!(matches!(s.write_note(&rel, text, None, None, 0), Err(StoreError::Io(_))));
        assert!(!s.is_own_write(&rel, &content_hash(text.as_bytes())));
    }

    #[test]
    fn write_note_refuses_text_without_front_matter() {
        let (d, s) = store();
        for text in ["hello", "---\ntags: [a\n---\nx", "---\nno close\n"] {
            let rel = PathBuf::from("n.md");
            assert!(matches!(s.write_note(&rel, text, None, None, 0), Err(StoreError::BadFrontMatter)), "{text:?}");
            assert!(!d.path().join(&rel).exists());
            assert!(!s.is_own_write(&rel, &content_hash(text.as_bytes())));
        }
    }

    #[test]
    fn own_write_ring_is_bounded() {
        let (_d, s) = store();
        let rel = PathBuf::from("a.md");
        let first = content_hash(b"first");
        s.record_own(&rel, first, 5);
        for i in 0..OWN_HASH_RING {
            s.record_own(&rel, content_hash(format!("{i}").as_bytes()), 1);
        }
        assert!(!s.is_own_write(&rel, &first));
    }

    #[test]
    fn concurrent_appends_both_land() {
        let (_d, s) = store();
        let s = Arc::new(s);
        let r = s.create("start", &[], None, dt(T)).unwrap();
        let hs: Vec<_> = (0..8)
            .map(|i| {
                let (s, r) = (s.clone(), r.clone());
                std::thread::spawn(move || s.append(&r, &format!("block-{i}"), &[], dt(T)).unwrap())
            })
            .collect();
        for h in hs {
            h.join().unwrap();
        }
        let n = s.read(&r.rel_path).unwrap();
        for i in 0..8 {
            assert!(n.body.contains(&format!("block-{i}")), "missing {i}");
        }
    }

    #[test]
    fn one_megabyte_note_create_under_200ms() {
        let (_d, s) = store();
        let mut body = String::from("Big note\n");
        let mut i = 0u32;
        while body.len() < 1_000_000 {
            body.push_str(&format!("word{i} "));
            i += 1;
        }
        // Best of 3: a parallel test's F_FULLFSYNC can stall a single run.
        let el = (0..3)
            .map(|_| {
                let t = std::time::Instant::now();
                s.create(&body, &[], None, dt(T)).unwrap();
                t.elapsed()
            })
            .min()
            .unwrap();
        eprintln!("1MB create (best of 3): {el:?}");
        let limit = crate::fixtures::time_limit(200);
        assert!(el < limit, "{el:?} (limit {limit:?})");
    }

    fn with_history(h: History) -> (tempfile::TempDir, NoteStore, Arc<History>) {
        let (d, s) = store();
        let h = Arc::new(h);
        (d, s.with_history(h.clone()), h)
    }

    #[test]
    fn a_save_records_here_with_its_parent() {
        let (d, s, h) = with_history(History::in_memory());
        let on_disk = |r: &NoteRef| fs::read_to_string(d.path().join(&r.rel_path)).unwrap();
        let r = s.create("first", &[], None, dt(T)).unwrap();
        let v1 = on_disk(&r);
        let (_, h1) = s.read_for_edit(&r.rel_path).unwrap();
        assert_eq!(h1, hex_hash(v1.as_bytes()), "the hash is read_for_edit's base hash");
        assert_eq!(h.records(r.id), [(Source::Here, h1.clone(), None)]);
        assert_eq!(h.text(&h1).as_deref(), Some(v1.as_str()), "the first version's text is kept");

        s.replace_body(&r, &h1, "second", &[], dt(T)).unwrap();
        let h2 = hex_hash(on_disk(&r).as_bytes());
        assert_eq!(h.records(r.id), [(Source::Here, h1.clone(), None), (Source::Here, h2.clone(), Some(h1.clone()))]);
        assert_eq!(h.text(&h2), None, "a later version keeps only its hash");

        // Every other write names the version it replaced too.
        s.append(&r, "third", &[], dt(T)).unwrap();
        let h3 = hex_hash(on_disk(&r).as_bytes());
        s.replace_body_force(&r, "fourth", &[], dt(T)).unwrap();
        let h4 = hex_hash(on_disk(&r).as_bytes());
        assert!(s.set_pin(&r, None, "notrino://tag/work", true).unwrap());
        let h5 = hex_hash(on_disk(&r).as_bytes());
        let parents: Vec<_> = h.records(r.id).into_iter().skip(2).map(|(src, hash, parent)| (src, hash, parent.unwrap())).collect();
        assert_eq!(parents, [(Source::Here, h3.clone(), h2), (Source::Here, h4.clone(), h3), (Source::Here, h5.clone(), h4)]);
        assert!(h.is_ancestor(r.id, &h1, &h5));
        assert!(h.candidates(r.id, &[]).iter().all(|c| c.text == v1), "of these, only the first is a base candidate");
    }

    /// A save to a note the history has no record of (written from outside, before the first run's pass reached it)
    /// records the text it replaced as `Seen` first: the version this computer started from is a base candidate, and
    /// the save itself is a `Here` version, which isn't.
    #[test]
    fn a_first_save_of_an_unseen_note_records_the_old_text_as_seen() {
        let (d, s, h) = with_history(History::in_memory());
        let id = Ulid::new();
        let rel = PathBuf::from("Inbox/from outside.md");
        let old = format!("---\nid: {id}\n---\nwritten elsewhere\n");
        fs::create_dir_all(d.path().join("Inbox")).unwrap();
        fs::write(d.path().join(&rel), &old).unwrap();
        let r = NoteRef { id, rel_path: rel.clone() };
        let (_, base) = s.read_for_edit(&rel).unwrap();
        s.replace_body(&r, &base, "edited here", &[], dt(T)).unwrap();
        let new = fs::read_to_string(d.path().join(&rel)).unwrap();
        let (h_old, h_new) = (hex_hash(old.as_bytes()), hex_hash(new.as_bytes()));
        assert_eq!(h.records(id), [(Source::Seen, h_old.clone(), None), (Source::Here, h_new.clone(), Some(h_old.clone()))]);
        let candidates: Vec<String> = h.candidates(id, &[]).into_iter().map(|c| c.text).collect();
        assert_eq!(candidates, [old], "the old text is a candidate, the save isn't");
        assert_eq!(h.text(&h_new), None);
        // Once the note has records, a save records only itself.
        s.append(&r, "more", &[], dt(T)).unwrap();
        assert_eq!(h.records(id).len(), 3);
        assert_eq!(h.records(id)[2].2, Some(h_new));
    }

    /// A save over a version the history has no record of (changed from outside, and not read since) records that
    /// version as `Seen` first, on a note with history too: the version this computer started from is a base candidate.
    #[test]
    fn a_save_over_an_unrecorded_outside_change_records_it_as_seen() {
        let (d, s, h) = with_history(History::in_memory());
        let r = s.create("first", &[], None, dt(T)).unwrap();
        let p = d.path().join(&r.rel_path);
        let first = fs::read_to_string(&p).unwrap();
        let outside = first.replace("first", "changed elsewhere");
        fs::write(&p, &outside).unwrap();
        let (_, base) = s.read_for_edit(&r.rel_path).unwrap();
        s.replace_body(&r, &base, "saved here", &[], dt(T)).unwrap();
        let (h_first, h_out) = (hex_hash(first.as_bytes()), hex_hash(outside.as_bytes()));
        let h_new = hex_hash(fs::read_to_string(&p).unwrap().as_bytes());
        assert_eq!(
            h.records(r.id),
            [(Source::Here, h_first, None), (Source::Seen, h_out.clone(), None), (Source::Here, h_new, Some(h_out))]
        );
        let candidates: Vec<String> = h.candidates(r.id, &[]).into_iter().map(|c| c.text).collect();
        assert_eq!(candidates, [outside, first], "the outside text is a candidate, newest first");
    }

    /// A merge's write lands only over the bytes it merged, as an own write, recorded `Merged` over them.
    #[test]
    fn a_merged_write_lands_only_over_the_bytes_it_merged() {
        let (d, s, h) = with_history(History::in_memory());
        let id = Ulid::new();
        let rel = PathBuf::from("n.md");
        let (x, merged) = (format!("---\nid: {id}\n---\nx\n"), format!("---\nid: {id}\n---\nx\ny\n"));
        fs::write(d.path().join(&rel), &x).unwrap();
        assert!(matches!(s.write_merged(&rel, &hex_hash(b"other"), &merged), Err(StoreError::Conflict)));
        assert_eq!(fs::read_to_string(d.path().join(&rel)).unwrap(), x);
        let hx = hex_hash(x.as_bytes());
        s.write_merged(&rel, &hx, &merged).unwrap();
        assert_eq!(fs::read_to_string(d.path().join(&rel)).unwrap(), merged);
        assert!(s.is_own_write(&rel, &content_hash(merged.as_bytes())));
        let hm = hex_hash(merged.as_bytes());
        assert_eq!(h.records(id), [(Source::Seen, hx.clone(), None), (Source::Merged, hm, Some(hx))]);
        // Notes written elsewhere may have no front matter, and their merge none either.
        let plain = PathBuf::from("plain.md");
        fs::write(d.path().join(&plain), "a\n").unwrap();
        s.write_merged(&plain, &hex_hash(b"a\n"), "a\nb\n").unwrap();
        assert_eq!(fs::read_to_string(d.path().join(&plain)).unwrap(), "a\nb\n");
    }

    /// A conflict copy goes back to its note's name only when no note is there, not even one still in the cloud.
    #[test]
    fn a_copy_goes_back_to_its_name_only_when_nothing_is_there() {
        let (d, s) = store();
        let (copy, note) = (Path::new("n.sync-conflict-20261123-104200-ABCDEFG.md"), Path::new("n.md"));
        fs::write(d.path().join(copy), "copy").unwrap();
        fs::write(d.path().join(note), "note").unwrap();
        assert!(matches!(s.rename_copy_back(copy, note), Err(StoreError::Conflict)));
        fs::remove_file(d.path().join(note)).unwrap();
        s.set_stand_in_check(Arc::new(|abs: &Path| abs.ends_with("n.md")));
        assert!(matches!(s.rename_copy_back(copy, note), Err(StoreError::Conflict)), "an iCloud stub in its place");
        s.set_stand_in_check(Arc::new(|_: &Path| false));
        for (copy, note) in [("../n.sync-conflict-20261123-104200-ABCDEFG.md", "n.md"), ("m.md", "n.md"), (copy.to_str().unwrap(), ".n.md")] {
            assert!(matches!(s.rename_copy_back(Path::new(copy), Path::new(note)), Err(StoreError::InvalidPath)), "{copy} to {note}");
        }
        s.rename_copy_back(copy, note).unwrap();
        assert_eq!(fs::read_to_string(d.path().join(note)).unwrap(), "copy");
        assert!(!d.path().join(copy).exists());
    }

    /// A note that appears at the name just before the rename is never written over: the copy stays as it is.
    #[test]
    fn renaming_back_never_overwrites_a_note_that_appeared() {
        let (d, s) = store();
        let (copy, note) = (Path::new("n.sync-conflict-20261123-104200-ABCDEFG.md"), Path::new("n.md"));
        fs::write(d.path().join(copy), "copy").unwrap();
        let p = d.path().join(note);
        s.set_between_read_and_write(move || fs::write(&p, "appeared").unwrap());
        assert!(matches!(s.rename_copy_back(copy, note), Err(StoreError::Conflict)));
        assert_eq!(fs::read_to_string(d.path().join(note)).unwrap(), "appeared");
        assert_eq!(fs::read_to_string(d.path().join(copy)).unwrap(), "copy");
    }

    #[test]
    fn a_history_error_never_fails_a_save() {
        let (d, s, _h) = with_history(History::broken());
        let r = s.create("first", &[], None, dt(T)).unwrap();
        s.append(&r, "more", &[], dt(T)).unwrap();
        assert!(fs::read_to_string(d.path().join(&r.rel_path)).unwrap().ends_with("more"));
        s.observe(&r.rel_path, r.id, b"---\nid: x\n---\nread");
    }
}

#[cfg(test)]
mod attach_tests {
    use super::*;
    use crate::note::{AppContext, Attachment};

    const T: &str = "2026-11-08T09:42:13-08:00";
    const T2: &str = "2026-11-08T10:31:00-08:00";

    fn dt(s: &str) -> DateTime<FixedOffset> {
        DateTime::parse_from_rfc3339(s).unwrap()
    }
    fn store() -> (tempfile::TempDir, NoteStore) {
        let d = tempfile::tempdir().unwrap();
        let s = NoteStore::open(d.path()).unwrap();
        (d, s)
    }
    fn shot(b: &[u8], at: &str) -> NewAttachment {
        NewAttachment::Screenshot { png: std::sync::Arc::new(b.to_vec().into()), captured: dt(at) }
    }
    fn fm_of(d: &tempfile::TempDir, r: &NoteRef) -> frontmatter::FrontMatter {
        let text = fs::read_to_string(d.path().join(&r.rel_path)).unwrap();
        frontmatter::parse(&text).unwrap().fm.unwrap()
    }
    fn fm_attachments_yaml(d: &tempfile::TempDir, r: &NoteRef) -> serde_yaml::Value {
        let v: serde_yaml::Value = serde_yaml::from_str(&fm_of(d, r).to_yaml()).unwrap();
        v["attachments"].clone()
    }

    #[test]
    fn marked_name_skips_old_and_new_forms() {
        let taken: Vec<String> =
            ["screen-1.png", "screen-2-ab12cd.png", "Screen-3.OCR.txt", "screen-4.ocr.failed"].map(String::from).to_vec();
        assert_eq!(marked_name(&taken, "screen", "ffffff", "png"), "screen-5-ffffff.png");
        assert_eq!(marked_name(&[], "screen", "ffffff", "png"), "screen-1-ffffff.png");
        assert_eq!(hash6(&[0x0a, 0xbc, 0xde, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29]), "0abcde");
    }

    #[test]
    fn screenshots_are_named_with_their_hash() {
        let (d, s) = store();
        let r = s.create("hi", &[shot(b"PNG1", T)], None, dt(T)).unwrap();
        let h = hash6(&content_hash(b"PNG1"));
        let n = s.read(&r.rel_path).unwrap();
        assert_eq!(n.attachments[0].file, PathBuf::from(format!("0942-hi.assets/screen-1-{h}.png")));
        assert_eq!(n.attachments[0].ocr, Some(PathBuf::from(format!("0942-hi.assets/screen-1-{h}.ocr.txt"))));
        assert!(n.body.contains(&format!("](0942-hi.assets/screen-1-{h}.png)")), "{}", n.body);
        assert!(d.path().join(&r.rel_path).with_file_name(format!("0942-hi.assets/screen-1-{h}.png")).is_file());
    }

    /// Two copies of one notes folder, each with its own store, as two devices before a sync.
    fn two_devices() -> (tempfile::TempDir, NoteStore, tempfile::TempDir, NoteStore, NoteRef) {
        fn copy(from: &Path, to: &Path) {
            fs::create_dir_all(to).unwrap();
            for e in fs::read_dir(from).unwrap() {
                let e = e.unwrap();
                let (f, t) = (e.path(), to.join(e.file_name()));
                if f.is_dir() {
                    copy(&f, &t);
                } else {
                    fs::copy(&f, &t).unwrap();
                }
            }
        }
        let (da, a) = store();
        let r = a.create("hi", &[], None, dt(T)).unwrap();
        let db = tempfile::tempdir().unwrap();
        for e in fs::read_dir(da.path()).unwrap() {
            let e = e.unwrap();
            if e.path().is_dir() && e.file_name().to_string_lossy().starts_with('2') {
                copy(&e.path(), &db.path().join(e.file_name()));
            }
        }
        let b = NoteStore::open(db.path()).unwrap();
        (da, a, db, b, r)
    }

    #[test]
    fn two_devices_first_screenshots_both_survive() {
        let (da, a, db, b, r) = two_devices();
        a.append(&r, "x", &[shot(b"ONE", T2)], dt(T2)).unwrap();
        b.append(&r, "y", &[shot(b"TWO", T2)], dt(T2)).unwrap();
        let assets = |d: &tempfile::TempDir| d.path().join(&r.rel_path).with_extension("assets");
        let (fa, fb) = (sname(1, b"ONE"), sname(1, b"TWO"));
        assert_ne!(fa, fb);
        // The sync: one device's pictures arrive in the other's folder.
        fs::copy(assets(&da).join(&fa), assets(&db).join(&fa)).unwrap();
        assert_eq!(fs::read(assets(&db).join(&fa)).unwrap(), b"ONE");
        assert_eq!(fs::read(assets(&db).join(&fb)).unwrap(), b"TWO");
    }

    #[test]
    fn identical_screenshots_converge() {
        let (da, a, db, b, r) = two_devices();
        a.append(&r, "x", &[shot(b"SAME", T2)], dt(T2)).unwrap();
        b.append(&r, "y", &[shot(b"SAME", T2)], dt(T2)).unwrap();
        let names = |d: &tempfile::TempDir| {
            let mut v: Vec<String> = fs::read_dir(d.path().join(&r.rel_path).with_extension("assets"))
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            v.sort();
            v
        };
        assert_eq!(names(&da), names(&db));
        assert_eq!(names(&da), [sname(1, b"SAME")]);
    }

    #[test]
    fn two_identical_shots_in_one_save_get_two_numbers() {
        let (d, s) = store();
        let r = s.create("hi", &[shot(b"SAME", T), shot(b"SAME", T)], None, dt(T)).unwrap();
        let assets = d.path().join(&r.rel_path).with_extension("assets");
        assert!(assets.join(sname(1, b"SAME")).is_file() && assets.join(sname(2, b"SAME")).is_file());
        assert_eq!(s.read(&r.rel_path).unwrap().attachments.len(), 2);
    }

    #[test]
    fn a_pasted_picture_is_named_with_its_hash() {
        let (d, s) = store();
        let (r, assets) = hi(&d, &s);
        let src = tempfile::tempdir().unwrap();
        let pasted = PictureSource::Pasted { bytes: Arc::new(b"abc".to_vec()), ext: "png".into() };
        let out = s.attach_pictures(&r.rel_path, &[pasted, source(&src, "IMG_7.heic", b"H")]).unwrap();
        let h = hash6(&content_hash(b"abc"));
        assert_eq!(out.lines, [format!("![](0942-hi.assets/pasted-1-{h}.png)"), "![](0942-hi.assets/IMG_7.heic)".to_string()]);
        assert!(assets.join(format!("pasted-1-{h}.png")).is_file() && assets.join("IMG_7.heic").is_file());
    }

    #[test]
    fn an_unkept_shot_write_leaves_nothing_behind() {
        let (d, s) = store();
        {
            let w = s.write_shots(Path::new("n.md"), d.path(), &[shot(b"A", T), shot(b"B", T)]).unwrap();
            assert_eq!(w.entries.len(), 2);
            assert!(d.path().join("n.assets").join(sname(2, b"B")).is_file());
        }
        assert!(!d.path().join("n.assets").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_append_removes_the_shots_it_wrote() {
        use std::os::unix::fs::PermissionsExt;
        let (d, s) = store();
        let r = s.create("hi", &[shot(b"P1", T)], None, dt(T)).unwrap();
        let folder = d.path().join(r.rel_path.parent().unwrap());
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o555)).unwrap(); // `.assets` inside stays writable
        let res = s.append(&r, "more", &[shot(b"P2", T2)], dt(T2));
        let enforced = fs::write(folder.join("probe"), "").is_err();
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).unwrap();
        if !enforced {
            return;
        }
        assert!(res.is_err());
        let assets = folder.join("0942-hi.assets");
        assert!(assets.join(sname(1, b"P1")).is_file() && !assets.join(sname(2, b"P2")).exists());
    }

    #[test]
    fn shot_writes_are_own_writes() {
        let (_d, s) = store();
        let r = s.create("hi", &[shot(b"PNG", T)], None, dt(T)).unwrap();
        assert!(s.is_own_write(&r.rel_path.with_file_name(format!("0942-hi.assets/{}", sname(1, b"PNG"))), &content_hash(b"PNG")));
    }

    #[test]
    fn create_with_screenshot_writes_png_then_note() {
        let (d, s) = store();
        let r = s.create("hi", &[shot(b"PNG1", T)], None, dt(T)).unwrap();
        assert_eq!(r.rel_path, PathBuf::from("2026/11/2026-11-08/0942-hi.md"));
        let (f, st) = (sname(1, b"PNG1"), sstem(1, b"PNG1"));
        let png = d.path().join("2026/11/2026-11-08/0942-hi.assets").join(&f);
        assert_eq!(fs::read(&png).unwrap(), b"PNG1");
        let list = fm_attachments_yaml(&d, &r);
        let seq = list.as_sequence().unwrap();
        assert_eq!(seq.len(), 1);
        assert_eq!(seq[0]["file"], format!("0942-hi.assets/{f}").as_str());
        assert_eq!(seq[0]["ocr"], format!("0942-hi.assets/{st}.ocr.txt").as_str());
        assert_eq!(seq[0]["captured"], "2026-11-08T09:42:13-08:00");
        let n = s.read(&r.rel_path).unwrap();
        assert_eq!(
            n.attachments,
            vec![Attachment {
                file: format!("0942-hi.assets/{f}").into(),
                ocr: Some(format!("0942-hi.assets/{st}.ocr.txt").into()),
                captured: Some(dt(T)),
            }]
        );
        let text = fs::read_to_string(d.path().join(&r.rel_path)).unwrap();
        let n2 = crate::note::parse_note(&r.rel_path, &text, dt(T)).unwrap();
        assert_eq!(n2.attachments, n.attachments);
    }

    #[test]
    fn append_with_shot_to_note_with_space_in_name() {
        let (d, s) = store();
        let rel = PathBuf::from("2026/11/2026-11-09/Meeting notes.md");
        let id = Ulid::new();
        fs::create_dir_all(d.path().join(rel.parent().unwrap())).unwrap();
        fs::write(d.path().join(&rel), crate::note::render_new(id, &dt(T), "agenda")).unwrap();
        s.append(&NoteRef { id, rel_path: rel.clone() }, "more", &[shot(b"P", T)], dt(T)).unwrap();
        let text = fs::read_to_string(d.path().join(&rel)).unwrap();
        assert!(text.contains(&format!("](<Meeting notes.assets/{}>)", sname(1, b"P"))), "{text}");
        let n = s.read(&rel).unwrap();
        assert_eq!(n.attachments.len(), 1);
        assert_eq!(n.attachments[0].file, PathBuf::from(format!("Meeting notes.assets/{}", sname(1, b"P"))));
    }

    #[test]
    fn screenshot_only_note_uses_slug_screenshot() {
        let (_d, s) = store();
        let r = s.create("", &[shot(b"P", T)], None, dt(T)).unwrap();
        assert_eq!(r.rel_path, PathBuf::from("2026/11/2026-11-08/0942-screenshot.md"));
        let n = s.read(&r.rel_path).unwrap();
        assert_eq!(n.body, format!("![screenshot 09:42](0942-screenshot.assets/{})", sname(1, b"P")));
        assert_eq!(n.attachments.len(), 1);
    }

    #[test]
    fn screenshot_only_first_line_empty() {
        let (_d, s) = store();
        let r = s.create("", &[shot(b"P", T)], None, dt(T)).unwrap();
        assert_eq!(s.read(&r.rel_path).unwrap().first_line, "");
    }

    #[test]
    fn create_empty_without_shots_is_empty_note() {
        let (_d, s) = store();
        assert!(matches!(s.create(" \n", &[], None, dt(T)), Err(StoreError::EmptyNote)));
    }

    #[test]
    fn append_with_screenshot_grows_list_and_numbers_next() {
        let (d, s) = store();
        let r = s.create("hi", &[shot(b"A", T)], None, dt(T)).unwrap();
        s.append(&r, "more", &[shot(b"B", T2)], dt(T2)).unwrap();
        let n = s.read(&r.rel_path).unwrap();
        assert_eq!(n.attachments.len(), 2);
        assert_eq!(n.attachments[1].file, PathBuf::from(format!("0942-hi.assets/{}", sname(2, b"B"))));
        assert_eq!(n.attachments[1].captured, Some(dt(T2)));
        assert!(n.updated.is_some());
        assert!(
            n.body.ends_with(&format!("\n\n*+ 2026-11-08 10:31*\nmore\n\n![screenshot 10:31](0942-hi.assets/{})", sname(2, b"B"))),
            "{}",
            n.body
        );
        assert_eq!(fs::read(d.path().join("2026/11/2026-11-08/0942-hi.assets").join(sname(2, b"B"))).unwrap(), b"B");
        assert_eq!(fm_attachments_yaml(&d, &r).as_sequence().unwrap().len(), 2);

        // Empty text: stamp line then the link.
        s.append(&r, "", &[shot(b"C", T2)], dt(T2)).unwrap();
        let n = s.read(&r.rel_path).unwrap();
        assert!(
            n.body.ends_with(&format!("\n\n*+ 2026-11-08 10:31*\n![screenshot 10:31](0942-hi.assets/{})", sname(3, b"C"))),
            "{}",
            n.body
        );
        assert_eq!(n.attachments.len(), 3);
    }

    #[test]
    fn numbering_skips_existing_files() {
        let (d, s) = store();
        let r = s.create("hi", &[shot(b"1", T)], None, dt(T)).unwrap();
        let assets = d.path().join("2026/11/2026-11-08/0942-hi.assets");
        fs::write(assets.join("screen-3.png"), b"3").unwrap();
        s.append(&r, "x", &[shot(b"2", T2)], dt(T2)).unwrap();
        assert_eq!(fs::read(assets.join(sname(2, b"2"))).unwrap(), b"2");
        s.append(&r, "y", &[shot(b"4", T2)], dt(T2)).unwrap();
        assert_eq!(fs::read(assets.join(sname(4, b"4"))).unwrap(), b"4");
    }

    #[test]
    fn three_failed_tries_take_a_screenshot_off_the_pending_list() {
        let (d, s) = store();
        let r = s.create("hi", &[shot(b"P", T)], None, dt(T)).unwrap();
        let n = s.read(&r.rel_path).unwrap();
        let a = n.attachments[0].clone();
        assert_eq!((OCR_TRIES, s.ocr_failures(&r.rel_path, &a)), (3, 0));
        for tries in 1..OCR_TRIES {
            assert_eq!(s.note_ocr_failure(&r.rel_path, &a).unwrap(), tries);
            assert_eq!(s.pending_ocr(&n).len(), 1, "still pending after {tries} tries");
        }
        assert_eq!(s.note_ocr_failure(&r.rel_path, &a).unwrap(), OCR_TRIES);
        assert_eq!(s.ocr_failures(&r.rel_path, &a), 3);
        assert!(s.pending_ocr(&n).is_empty());
        let marker = d.path().join("2026/11/2026-11-08/0942-hi.assets").join(format!("{}.ocr.failed", sstem(1, b"P")));
        assert_eq!(fs::read_to_string(&marker).unwrap(), "3\n");
        assert!(s.is_own_write(&r.rel_path.with_file_name(format!("0942-hi.assets/{}.ocr.failed", sstem(1, b"P"))), &content_hash(b"3\n")));
        fs::write(&marker, "three").unwrap();
        assert_eq!(s.ocr_failures(&r.rel_path, &a), 0, "a marker it can't read counts no tries");
        assert_eq!(s.pending_ocr(&n).len(), 1);
    }

    #[test]
    fn a_sidecar_write_clears_the_failure_marker() {
        let (d, s) = store();
        let r = s.create("hi", &[shot(b"P", T)], None, dt(T)).unwrap();
        let a = s.read(&r.rel_path).unwrap().attachments[0].clone();
        s.note_ocr_failure(&r.rel_path, &a).unwrap();
        let marker = d.path().join("2026/11/2026-11-08/0942-hi.assets").join(format!("{}.ocr.failed", sstem(1, b"P")));
        assert!(marker.is_file());
        s.write_ocr(&r.rel_path, &a, "words").unwrap();
        assert!(!marker.exists());
        assert_eq!(s.ocr_failures(&r.rel_path, &a), 0);
        let bad = Attachment { file: "x.png".into(), ocr: Some("../x.txt".into()), captured: None };
        assert!(matches!(s.note_ocr_failure(&r.rel_path, &bad), Err(StoreError::InvalidPath)));
        assert!(matches!(s.note_ocr_failure(&r.rel_path, &Attachment { ocr: None, ..a }), Err(StoreError::InvalidPath)));
    }

    #[test]
    fn the_numbering_skips_a_failure_marker() {
        let (d, s) = store();
        let r = s.create("hi", &[shot(b"1", T)], None, dt(T)).unwrap();
        let assets = d.path().join("2026/11/2026-11-08/0942-hi.assets");
        // A screenshot that kept failing, its PNG since removed by hand: a new one never takes its tries.
        fs::write(assets.join("screen-2.ocr.failed"), "3\n").unwrap();
        s.append(&r, "x", &[shot(b"3", T2)], dt(T2)).unwrap();
        assert!(!assets.join(sname(2, b"3")).exists());
        assert_eq!(fs::read(assets.join(sname(3, b"3"))).unwrap(), b"3");
        assert_eq!(s.pending_ocr(&s.read(&r.rel_path).unwrap()).len(), 2);
    }

    #[test]
    fn collision_check_includes_assets_dir() {
        let (d, s) = store();
        fs::create_dir_all(d.path().join("2026/11/2026-11-08/0942-hi.assets")).unwrap();
        let r = s.create("hi", &[], None, dt(T)).unwrap();
        assert!(r.rel_path.ends_with("0942-hi-2.md"), "{:?}", r.rel_path);
    }

    #[test]
    fn app_context_roundtrip_yaml_special() {
        let windows = [
            "a: \"b\" #c",
            "[x]",
            "日本語 — ü",
            "-",
            "- leading",
            "",
            "x, y {z}",
            "line\nbreak",
            "'q'",
            "#h",
            "true",
            "123",
        ];
        for w in windows {
            let (d, s) = store();
            let ctx = AppContext { app: "a: \"b\" #c".into(), bundle: Some("com.x.y".into()), window: Some(w.into()) };
            let r = s.create("hi", &[], Some(&ctx), dt(T)).unwrap();
            let n = s.read(&r.rel_path).unwrap();
            assert_eq!(n.app_context.as_ref(), Some(&ctx), "window {w:?}");
            serde_yaml::from_str::<serde_yaml::Value>(&fm_of(&d, &r).to_yaml()).unwrap();
        }
        // No window / no bundle: keys omitted.
        let (d, s) = store();
        let ctx = AppContext { app: "PyCharm".into(), bundle: None, window: None };
        let r = s.create("hi", &[], Some(&ctx), dt(T)).unwrap();
        assert!(fm_of(&d, &r).to_yaml().contains("app_context: {app: PyCharm}\n"), "{}", fm_of(&d, &r).to_yaml());
        assert_eq!(s.read(&r.rel_path).unwrap().app_context, Some(ctx));
    }

    #[test]
    fn append_keeps_app_context() {
        let (_d, s) = store();
        let ctx = AppContext {
            app: "PyCharm".into(),
            bundle: Some("com.jetbrains.pycharm".into()),
            window: Some("features.py".into()),
        };
        let r = s.create("hi", &[], Some(&ctx), dt(T)).unwrap();
        s.append(&r, "more", &[shot(b"P", T2)], dt(T2)).unwrap();
        assert_eq!(s.read(&r.rel_path).unwrap().app_context, Some(ctx));
    }

    #[test]
    fn unknown_keys_survive_attach() {
        let (d, s) = store();
        let rel = PathBuf::from("n.md");
        let id = Ulid::new();
        fs::write(d.path().join(&rel), format!("---\nid: {id}\nfoo: 1  # keep\ntags: []\nzz: [a]\n---\nbody")).unwrap();
        s.append(&NoteRef { id, rel_path: rel.clone() }, "x", &[shot(b"P", T)], dt(T)).unwrap();
        let text = fs::read_to_string(d.path().join(&rel)).unwrap();
        assert!(text.contains("foo: 1  # keep\n"), "{text}");
        assert!(text.contains("zz: [a]\n"), "{text}");
        assert!(text.contains("attachments:\n"), "{text}");
    }

    #[test]
    fn screenshot_writes_body_link() {
        let (_d, s) = store();
        let r = s.create("hi", &[shot(b"P", T)], None, dt(T)).unwrap();
        let n = s.read(&r.rel_path).unwrap();
        assert_eq!(n.body, format!("hi\n\n![screenshot 09:42](0942-hi.assets/{})", sname(1, b"P")));
    }

    #[test]
    fn link_removed_drops_attachment_keeps_file() {
        let (d, s) = store();
        let r = s.create("hi", &[shot(b"1", T), shot(b"2", T)], None, dt(T)).unwrap();
        let p = d.path().join(&r.rel_path);
        let text = fs::read_to_string(&p).unwrap();
        let kept: Vec<&str> = text.lines().filter(|l| !l.contains(&format!("{})", sname(2, b"2")))).collect();
        fs::write(&p, kept.join("\n")).unwrap();
        let n = s.read(&r.rel_path).unwrap();
        assert_eq!(n.attachments.len(), 1);
        assert!(d.path().join("2026/11/2026-11-08/0942-hi.assets").join(sname(2, b"2")).is_file());
        s.append(&r, "again", &[], dt(T2)).unwrap();
        assert_eq!(fm_attachments_yaml(&d, &r).as_sequence().unwrap().len(), 1);
    }

    #[test]
    fn link_without_entry_counts_and_is_added() {
        let (d, s) = store();
        let r = s.create("hi", &[shot(b"1", T)], None, dt(T)).unwrap();
        let assets = d.path().join("2026/11/2026-11-08/0942-hi.assets");
        fs::write(assets.join("screen-9.png"), b"9").unwrap();
        let p = d.path().join(&r.rel_path);
        let mut text = fs::read_to_string(&p).unwrap();
        text.push_str("\n![x](0942-hi.assets/screen-9.png)");
        fs::write(&p, text).unwrap();
        let n = s.read(&r.rel_path).unwrap();
        assert_eq!(n.attachments.len(), 2);
        let a = &n.attachments[1];
        assert_eq!(a.file, PathBuf::from("0942-hi.assets/screen-9.png"));
        assert_eq!(a.ocr, Some("0942-hi.assets/screen-9.ocr.txt".into()));
        let mt = DateTime::<Local>::from(fs::metadata(assets.join("screen-9.png")).unwrap().modified().unwrap());
        assert_eq!(a.captured.unwrap().timestamp(), mt.timestamp());
        s.append(&r, "more", &[], dt(T2)).unwrap();
        assert_eq!(fm_attachments_yaml(&d, &r).as_sequence().unwrap().len(), 2);
    }

    /// `![[n.assets/x.png#page=2]]` is the attachment `n.assets/x.png`: a save writes that, never the subpath, and
    /// drops it once the embed is gone.
    #[test]
    fn a_wikilink_embed_is_an_attachment_both_ways_through_a_save() {
        let (d, s) = store();
        let rel = PathBuf::from("n.md");
        fs::write(d.path().join(&rel), "a\n\n![[n.assets/screen-1.png#page=2]]\n![[n.assets/screen-2.png|300]]\n").unwrap();
        let r = NoteRef { id: s.read(&rel).unwrap().id, rel_path: rel.clone() };
        let r = s.append(&r, "more", &[], dt(T2)).unwrap();
        let files = |d: &tempfile::TempDir, r: &NoteRef| -> Vec<String> {
            match fm_attachments_yaml(d, r) {
                serde_yaml::Value::Sequence(v) => v.iter().map(|e| e["file"].as_str().unwrap().to_string()).collect(),
                _ => Vec::new(),
            }
        };
        assert_eq!(files(&d, &r), ["n.assets/screen-1.png", "n.assets/screen-2.png"]);
        let (n, hash) = s.read_for_edit(&r.rel_path).unwrap();
        let body = n.body.replace("![[n.assets/screen-1.png#page=2]]", "gone");
        let r = s.replace_body(&r, &hash, &body, &[], dt(T2)).unwrap();
        assert_eq!(files(&d, &r), ["n.assets/screen-2.png"]);
    }

    /// A Markdown link is percent-decoded, as `pictures::resolve_picture` reads it, so `attachments:` names the file on
    /// disk: an attached `a%20b.png` (written `a%2520b.png`), and a hand-written `a%20b.png` link to `a b.png`.
    #[test]
    fn a_percent_escaped_link_is_listed_as_the_file_on_disk() {
        let (d, s) = store();
        let src = tempfile::tempdir().unwrap();
        let files = |r: &NoteRef| -> Vec<String> {
            let list = fm_attachments_yaml(&d, r);
            list.as_sequence().unwrap().iter().map(|e| e["file"].as_str().unwrap().to_string()).collect()
        };
        let r = s.create("hi", &[picture(&src, "a%20b.png", b"A")], None, dt(T)).unwrap();
        assert_eq!(files(&r), ["0942-hi.assets/a%20b.png"]);
        assert!(d.path().join(&r.rel_path).with_file_name("0942-hi.assets/a%20b.png").is_file());
        assert_eq!(s.read(&r.rel_path).unwrap().attachments[0].file, PathBuf::from("0942-hi.assets/a%20b.png"));

        let rel = PathBuf::from("n.md");
        fs::create_dir_all(d.path().join("n.assets")).unwrap();
        fs::write(d.path().join("n.assets/a b.png"), b"B").unwrap();
        fs::write(d.path().join(&rel), "a\n\n![](n.assets/a%20b.png)\n").unwrap();
        let n = s.read(&rel).unwrap();
        assert_eq!(n.attachments[0].file, PathBuf::from("n.assets/a b.png"));
        assert!(n.attachments[0].captured.is_some(), "its date is the file's");
        let r = s.append(&NoteRef { id: n.id, rel_path: rel.clone() }, "more", &[], dt(T2)).unwrap();
        assert_eq!(files(&r), ["n.assets/a b.png"]);
    }

    #[test]
    fn entry_without_link_ignored() {
        let (d, s) = store();
        let rel = PathBuf::from("n.md");
        fs::write(
            d.path().join(&rel),
            "---\nattachments:\n  - {file: n.assets/screen-1.png, ocr: n.assets/screen-1.ocr.txt}\n---\nno links here",
        )
        .unwrap();
        assert!(s.read(&rel).unwrap().attachments.is_empty());
    }

    #[test]
    fn foreign_image_links_not_attachments() {
        let (d, s) = store();
        let rel = PathBuf::from("n.md");
        fs::write(
            d.path().join(&rel),
            "![](https://x/y.png)\n![](../other.assets/screen-1.png)\n![](n.assets/../../x.png)\n![](/n.assets/a.png)\n\n```\n![](n.assets/screen-1.png)\n```\n",
        )
        .unwrap();
        assert!(s.read(&rel).unwrap().attachments.is_empty());
    }

    #[test]
    fn malformed_attachments_ignored() {
        let (d, s) = store();
        let rel = PathBuf::from("n.md");
        let text = "---\nattachments: [{file: ../../x.png}, \"str\", {nofile: 1}, {file: /etc/passwd}]\n---\nbody";
        fs::write(d.path().join(&rel), text).unwrap();
        let n = s.read(&rel).unwrap();
        assert!(n.attachments.is_empty());
        let fm = frontmatter::parse(text).unwrap().fm.unwrap();
        let raw = crate::note::fm_attachments(&fm);
        assert_eq!(raw.len(), 2, "{raw:?}");
        assert_eq!(raw[0].file, PathBuf::from("../../x.png"));
        for a in &raw {
            assert_eq!(s.attachment_path(&rel, &a.file), None);
        }
        let ok = s.attachment_path(&rel, Path::new("n.assets/screen-1.png")).unwrap();
        assert_eq!(ok, d.path().join("n.assets/screen-1.png"));
        // Items it can't read ("str", {nofile: 1}) are not its to overwrite: the append is refused.
        let r = s.append(&NoteRef { id: n.id, rel_path: rel.clone() }, "x", &[], dt(T));
        assert!(matches!(r, Err(StoreError::BadFrontMatter)), "{r:?}");
        assert_eq!(fs::read_to_string(d.path().join(&rel)).unwrap(), text);
    }

    #[test]
    fn failed_png_write_leaves_no_note() {
        let (d, s) = store();
        let dir = d.path().join("2026/11/2026-11-08");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("0942-hi.assets"), "file, not dir").unwrap();
        let r = s.create("hi", &[shot(b"P", T)], None, dt(T));
        assert!(matches!(r, Err(StoreError::Io(_))), "{r:?}");
        assert!(!dir.join("0942-hi.md").exists());
    }

    #[test]
    fn create_without_shots_makes_no_assets_dir() {
        let (d, s) = store();
        let r = s.create("one", &[], None, dt(T)).unwrap();
        assert!(!d.path().join(&r.rel_path).with_extension("assets").exists());
    }

    #[test]
    fn append_without_shots_makes_no_assets_dir() {
        let (d, s) = store();
        let r = s.create("one", &[], None, dt(T)).unwrap();
        s.append(&r, "more", &[], dt(T2)).unwrap();
        assert!(!d.path().join(&r.rel_path).with_extension("assets").exists());
    }

    /// The file `name` holding `bytes` in `dir` (a folder apart from the notes folder), as a source.
    fn source(dir: &tempfile::TempDir, name: &str, bytes: &[u8]) -> PictureSource {
        let p = dir.path().join(name);
        fs::write(&p, bytes).unwrap();
        PictureSource::File(p)
    }
    fn picture(dir: &tempfile::TempDir, name: &str, bytes: &[u8]) -> NewAttachment {
        NewAttachment::Picture(source(dir, name, bytes))
    }
    /// A screenshot of `bytes` taken at `captured`, as a source.
    fn screen_pic(bytes: &[u8], captured: DateTime<FixedOffset>) -> PictureSource {
        PictureSource::Screenshot { png: Arc::new(crate::pagebuf::PageBuf::from(bytes.to_vec())), captured }
    }
    /// The store's `0942-hi` note, and its `.assets` folder.
    fn hi(d: &tempfile::TempDir, s: &NoteStore) -> (NoteRef, PathBuf) {
        let r = s.create("hi", &[], None, dt(T)).unwrap();
        let assets = d.path().join(&r.rel_path).with_extension("assets");
        (r, assets)
    }
    fn names_in(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    }

    #[derive(Default)]
    struct Rows(Mutex<Vec<PictureRow>>);
    impl PictureTable for Rows {
        fn with_hash(&self, hash: &[u8; 32]) -> Vec<PictureRow> {
            self.0.lock().unwrap().iter().filter(|r| &r.hash == hash).cloned().collect()
        }
        fn record(&self, row: &PictureRow) {
            self.0.lock().unwrap().push(row.clone());
        }
        fn forget(&self, rel_path: &Path) {
            self.0.lock().unwrap().retain(|r| r.rel_path != rel_path);
        }
    }

    #[test]
    fn each_picture_the_store_makes_is_recorded() {
        let (d, s) = store();
        let rows = Arc::new(Rows::default());
        s.set_picture_table(rows.clone());
        let src = tempfile::tempdir().unwrap();
        let (r, assets) = hi(&d, &s);
        s.attach_pictures(&r.rel_path, &[source(&src, "IMG_1234.heic", b"HEIC")]).unwrap();
        let file = assets.join("IMG_1234.heic");
        let want = PictureRow {
            rel_path: r.rel_path.with_extension("assets").join("IMG_1234.heic"),
            size: 4,
            mtime_ns: FileMeta::of(&fs::metadata(&file).unwrap()).unwrap().stamp().mtime_ns,
            hash: content_hash(b"HEIC"),
        };
        assert_eq!(*rows.0.lock().unwrap(), [want]);
        s.attach_pictures(&r.rel_path, &[source(&src, "IMG_1234.heic", b"HEIC")]).unwrap();
        assert_eq!(rows.0.lock().unwrap().len(), 1, "the same picture again adds no row");
        s.append(&r, "more", &[shot(b"PNG", T2)], dt(T2)).unwrap();
        let rows = rows.0.lock().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!((rows[1].rel_path.clone(), rows[1].size, rows[1].hash), (r.rel_path.with_extension("assets").join(sname(1, b"PNG")), 3, content_hash(b"PNG")));
    }

    #[test]
    fn a_picture_file_is_copied_into_the_assets_folder() {
        let (d, s) = store();
        let src = tempfile::tempdir().unwrap();
        let pic = source(&src, "IMG_1234.heic", b"HEIC bytes");
        let original = src.path().join("IMG_1234.heic");
        let an_hour_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        fs::File::options().write(true).open(&original).unwrap().set_modified(an_hour_ago).unwrap();
        let modified = fs::metadata(&original).unwrap().modified().unwrap();
        // Read-only, so opening it for writing would fail the copy.
        let mut read_only = fs::metadata(&original).unwrap().permissions();
        read_only.set_readonly(true);
        fs::set_permissions(&original, read_only).unwrap();
        let (r, assets) = hi(&d, &s);
        let note = fs::read(d.path().join(&r.rel_path)).unwrap();
        let out = s.attach_pictures(&r.rel_path, &[pic]).unwrap();
        let (lines, copies) = (vec!["![](0942-hi.assets/IMG_1234.heic)".into()], vec![assets.join("IMG_1234.heic")]);
        assert_eq!(out, AttachOutcome { lines, copies, failed: vec![] });
        assert_eq!(fs::read(assets.join("IMG_1234.heic")).unwrap(), b"HEIC bytes");
        assert_eq!(fs::read(&original).unwrap(), b"HEIC bytes", "the source is untouched");
        assert_eq!(fs::metadata(&original).unwrap().modified().unwrap(), modified);
        assert!(s.is_own_write(&r.rel_path.with_file_name("0942-hi.assets/IMG_1234.heic"), &content_hash(b"HEIC bytes")));
        assert_eq!(fs::read(d.path().join(&r.rel_path)).unwrap(), note, "the note file is never touched");
        assert_eq!(names_in(&assets), ["IMG_1234.heic"], "no temp file is left");
    }

    #[test]
    fn a_taken_name_or_stem_gets_a_number() {
        let (d, s) = store();
        let src = tempfile::tempdir().unwrap();
        let (r, assets) = hi(&d, &s);
        fs::create_dir_all(&assets).unwrap();
        fs::write(assets.join("IMG_1234.ocr.txt"), "text").unwrap();
        let out = s.attach_pictures(&r.rel_path, &[source(&src, "IMG_1234.heic", b"H")]).unwrap();
        assert_eq!(out.lines, ["![](0942-hi.assets/IMG_1234-2.heic)"]);
        let out = s.attach_pictures(&r.rel_path, &[source(&src, "IMG_1234.jpg", b"J")]).unwrap();
        assert_eq!(out.lines, ["![](0942-hi.assets/IMG_1234-3.jpg)"]);
        assert_eq!(fs::read(assets.join("IMG_1234-3.jpg")).unwrap(), b"J");
        // Taken ignoring case, by a name with that stem or the bare stem.
        assert_eq!(free_name(&["img_1234.PNG".into()], "IMG_1234", "heic", false), "IMG_1234-2.heic");
        assert_eq!(free_name(&["IMG_1234".into()], "IMG_1234", "heic", false), "IMG_1234-2.heic");
        assert_eq!(free_name(&["IMG_1234-2.heic".into()], "IMG_1234", "HEIC", false), "IMG_1234.HEIC");
    }

    #[test]
    fn attach_pictures_names_a_screenshot_by_its_mark() {
        let (d, s) = store();
        let (r, assets) = hi(&d, &s);
        let t = dt(T);
        let out = s.attach_pictures(&r.rel_path, &[screen_pic(b"P", t)]).unwrap();
        assert_eq!(screen_pic(b"P", t).name(), "Screenshot");
        assert_eq!(out.lines, [format!("![screenshot {}](0942-hi.assets/{})", t.format("%H:%M"), sname(1, b"P"))]);
        assert_eq!(fs::read(assets.join(sname(1, b"P"))).unwrap(), b"P");
        assert_eq!(out.copies.len(), 1);
        assert!(s.is_own_write(&r.rel_path.with_file_name(format!("0942-hi.assets/{}", sname(1, b"P"))), &content_hash(b"P")));
    }

    #[test]
    fn a_second_screenshot_takes_the_next_number() {
        let (d, s) = store();
        let (r, _) = hi(&d, &s);
        s.attach_pictures(&r.rel_path, &[screen_pic(b"P", dt(T))]).unwrap();
        let out = s.attach_pictures(&r.rel_path, &[screen_pic(b"Q", dt(T))]).unwrap();
        assert!(out.lines[0].ends_with(&format!("0942-hi.assets/{})", sname(2, b"Q"))), "{:?}", out.lines);
    }

    #[test]
    fn a_screenshot_already_there_is_linked_not_copied() {
        let (d, s) = store();
        let (r, _) = hi(&d, &s);
        let first = s.attach_pictures(&r.rel_path, &[screen_pic(b"P", dt(T))]).unwrap();
        let second = s.attach_pictures(&r.rel_path, &[screen_pic(b"P", dt(T))]).unwrap();
        assert!(second.copies.is_empty());
        assert_eq!(second.lines, first.lines);
    }

    #[test]
    fn pasted_pictures_are_numbered_from_one() {
        let (d, s) = store();
        let (r, assets) = hi(&d, &s);
        let pasted = |b: &[u8]| PictureSource::Pasted { bytes: Arc::new(b.to_vec()), ext: "png".into() };
        assert_eq!(pasted(b"1").name(), "Pasted picture");
        let out = s.attach_pictures(&r.rel_path, &[pasted(b"one"), pasted(b"two")]).unwrap();
        let (p1, p2) = (pname(1, b"one", "png"), pname(2, b"two", "png"));
        assert_eq!(out.lines, [format!("![](0942-hi.assets/{p1})"), format!("![](0942-hi.assets/{p2})")]);
        assert_eq!(fs::read(assets.join(&p1)).unwrap(), b"one");
        assert_eq!(fs::read(assets.join(&p2)).unwrap(), b"two");
        assert!(s.is_own_write(&r.rel_path.with_file_name(format!("0942-hi.assets/{p2}")), &content_hash(b"two")));
    }

    #[test]
    fn the_same_picture_attached_again_links_the_file_the_note_has() {
        let (d, s) = store();
        let src = tempfile::tempdir().unwrap();
        let (r, assets) = hi(&d, &s);
        s.attach_pictures(&r.rel_path, &[source(&src, "IMG_1234.heic", b"HEIC")]).unwrap();
        let second = s.attach_pictures(&r.rel_path, &[source(&src, "IMG_1234.heic", b"HEIC")]).unwrap();
        let lines = vec!["![](0942-hi.assets/IMG_1234.heic)".to_string()];
        assert_eq!(second, AttachOutcome { lines, copies: vec![], failed: vec![] });
        assert_eq!(names_in(&assets), ["IMG_1234.heic"]);
    }

    #[test]
    fn two_identical_pictures_in_one_attach_make_one_file() {
        let (d, s) = store();
        let src = tempfile::tempdir().unwrap();
        let (r, assets) = hi(&d, &s);
        let both = [source(&src, "a.png", b"X"), source(&src, "b.png", b"X")];
        let out = s.attach_pictures(&r.rel_path, &both).unwrap();
        assert_eq!(out.lines, ["![](0942-hi.assets/a.png)", "![](0942-hi.assets/a.png)"]);
        assert_eq!(out.copies, [assets.join("a.png")]);
        assert_eq!(names_in(&assets), ["a.png"]);
    }

    #[test]
    fn pasted_bytes_the_note_has_link_that_file() {
        let (d, s) = store();
        let (r, assets) = hi(&d, &s);
        let pasted = || PictureSource::Pasted { bytes: Arc::new(b"one".to_vec()), ext: "png".into() };
        s.attach_pictures(&r.rel_path, &[pasted()]).unwrap();
        let second = s.attach_pictures(&r.rel_path, &[pasted()]).unwrap();
        assert_eq!(second.lines, [format!("![](0942-hi.assets/{})", pname(1, b"one", "png"))]);
        assert!(second.copies.is_empty());
        assert_eq!(names_in(&assets), [pname(1, b"one", "png")]);
    }

    #[test]
    fn a_picture_of_the_same_size_but_other_bytes_is_copied() {
        let (d, s) = store();
        let src = tempfile::tempdir().unwrap();
        let (r, assets) = hi(&d, &s);
        fs::create_dir_all(&assets).unwrap();
        fs::write(assets.join("a.png"), b"XX").unwrap();
        let out = s.attach_pictures(&r.rel_path, &[source(&src, "a.png", b"YY")]).unwrap();
        assert_eq!(out.lines, ["![](0942-hi.assets/a-2.png)"]);
        assert_eq!(out.copies, [assets.join("a-2.png")]);
    }

    #[test]
    fn hidden_files_sidecars_and_stand_ins_are_never_reused() {
        let (d, s) = store();
        let src = tempfile::tempdir().unwrap();
        let (r, assets) = hi(&d, &s);
        fs::create_dir_all(&assets).unwrap();
        for name in [".a.png.1.2.notrino-tmp", "a.ocr.txt", "c.png"] {
            fs::write(assets.join(name), b"X").unwrap();
        }
        s.set_stand_in_check(Arc::new(|p: &Path| p.ends_with("c.png")));
        let out = s.attach_pictures(&r.rel_path, &[source(&src, "b.png", b"X")]).unwrap();
        assert_eq!(out.lines, ["![](0942-hi.assets/b.png)"]);
        assert_eq!(out.copies, [assets.join("b.png")]);
    }

    #[test]
    fn a_save_carrying_a_picture_the_note_has_links_it_once() {
        let (d, s) = store();
        let src = tempfile::tempdir().unwrap();
        let r = s.create("hi", &[picture(&src, "a.png", b"X")], None, dt(T)).unwrap();
        let assets = d.path().join(&r.rel_path).with_extension("assets");
        s.append(&r, "more", &[picture(&src, "a.png", b"X")], dt(T)).unwrap();
        assert_eq!(names_in(&assets), ["a.png"]);
        let n = s.read(&r.rel_path).unwrap();
        assert_eq!(n.attachments.len(), 1);
        assert_eq!(n.attachments[0].file, PathBuf::from("0942-hi.assets/a.png"));
        let text = fs::read_to_string(d.path().join(&r.rel_path)).unwrap();
        assert_eq!(text.matches("0942-hi.assets/a.png").count(), 3, "two body lines, one list entry: {text}");
        let folder = d.path().join(r.rel_path.parent().unwrap());
        let w = s.write_shots(&r.rel_path, &folder, &[picture(&src, "a.png", b"X")]).unwrap();
        assert!(w.written.is_empty());
        drop(w);
        assert!(assets.join("a.png").is_file());
    }

    /// An attach taken back after a later attach, or a later save, linked the file it made keeps that file: the later
    /// line would point at nothing.
    #[test]
    fn taking_back_an_attach_keeps_a_file_linked_since() {
        let (d, s) = store();
        let src = tempfile::tempdir().unwrap();
        let (r, assets) = hi(&d, &s);
        let first = s.attach_pictures(&r.rel_path, &[source(&src, "a.png", b"A")]).unwrap();
        let second = s.attach_pictures(&r.rel_path, &[source(&src, "a.png", b"A")]).unwrap();
        assert_eq!((&first.copies[..], second.copies.len()), (&[assets.join("a.png")][..], 0));
        s.take_back(&first.copies);
        assert!(assets.join("a.png").is_file(), "an attach linked it");

        let first = s.attach_pictures(&r.rel_path, &[source(&src, "b.png", b"B")]).unwrap();
        s.append(&r, "more", &[picture(&src, "b.png", b"B")], dt(T2)).unwrap();
        s.take_back(&first.copies);
        assert!(assets.join("b.png").is_file(), "a save linked it");
    }

    /// Taking an attach back removes the files it made that nothing linked since: the same picture twice in that attach
    /// is its own link, and a file kept once is removed when it is made again and taken back.
    #[test]
    fn taking_back_an_attach_removes_a_file_nothing_linked() {
        let (d, s) = store();
        let src = tempfile::tempdir().unwrap();
        let (r, assets) = hi(&d, &s);
        let a = assets.join("a.png");
        let once = s.attach_pictures(&r.rel_path, &[source(&src, "a.png", b"A")]).unwrap();
        s.take_back(&once.copies);
        assert!(!a.exists(), "made and taken back");
        let twice = s.attach_pictures(&r.rel_path, &[source(&src, "a.png", b"A"), source(&src, "a.png", b"A")]).unwrap();
        assert_eq!(twice.copies, std::slice::from_ref(&a));
        s.take_back(&twice.copies);
        assert!(!a.exists(), "twice in one attach");

        let first = s.attach_pictures(&r.rel_path, &[source(&src, "a.png", b"A")]).unwrap();
        s.attach_pictures(&r.rel_path, &[source(&src, "a.png", b"A")]).unwrap();
        s.take_back(&first.copies);
        assert!(a.is_file());
        fs::remove_file(&a).unwrap();
        let again = s.attach_pictures(&r.rel_path, &[source(&src, "a.png", b"A")]).unwrap();
        assert_eq!(again.copies, std::slice::from_ref(&a));
        s.take_back(&again.copies);
        assert!(!a.exists(), "kept once, then made again");
    }

    /// A name reads back from its line as the file copied, whatever it holds: a percent escape, an entity, Markdown's
    /// own characters. A `\` (a separator to a link) is renamed `_` in the copy.
    #[test]
    fn odd_file_names_read_back_as_the_same_picture() {
        let (d, s) = store();
        let src = tempfile::tempdir().unwrap();
        let (r, assets) = hi(&d, &s);
        let odd = ["IMG 1 (2).heic", "a%20b.png", "x#y.png", "café.jpg", "🙂.png", "a<b>.png", "x&amp;y.png", "a&b.png", "c&#35;d.png"];
        let renamed = [("a\\b.png", "a_b.png")];
        // No Windows file name holds `<` or `>`, and `\` is a separator there: those sources can't be made.
        let makeable = |name: &str| !cfg!(windows) || !name.contains(['<', '>', '\\']);
        for (name, copy) in odd.iter().map(|n| (*n, *n)).chain(renamed).filter(|(n, _)| makeable(n)) {
            let out = s.attach_pictures(&r.rel_path, &[source(&src, name, name.as_bytes())]).unwrap();
            let [line] = &out.lines[..] else { panic!("{name}: {out:?}") };
            let pic = crate::pictures::parse_picture_line(line).unwrap_or_else(|| panic!("{name}: {line} isn't a picture line"));
            let found = crate::pictures::resolve_picture(d.path(), &r.rel_path, &pic, None);
            assert_eq!(found, Some(assets.join(copy)), "{name}: {line}");
            assert_eq!(fs::read(assets.join(copy)).unwrap(), name.as_bytes());
        }
    }

    #[test]
    fn attaching_a_file_already_in_the_assets_folder_links_it() {
        let (d, s) = store();
        let src = tempfile::tempdir().unwrap();
        let (r, assets) = hi(&d, &s);
        s.attach_pictures(&r.rel_path, &[source(&src, "IMG_1234.heic", b"H")]).unwrap();
        let inside = assets.join("IMG_1234.heic");
        let modified = fs::metadata(&inside).unwrap().modified().unwrap();
        let out = s.attach_pictures(&r.rel_path, &[PictureSource::File(inside.clone())]).unwrap();
        assert_eq!(out.lines, ["![](0942-hi.assets/IMG_1234.heic)"]);
        assert!(out.copies.is_empty());
        assert_eq!(fs::read(&inside).unwrap(), b"H");
        assert_eq!(fs::metadata(&inside).unwrap().modified().unwrap(), modified);
        assert_eq!(names_in(&assets), ["IMG_1234.heic"]);
    }

    #[test]
    fn the_same_name_with_other_bytes_twice_in_one_batch_gets_two_names() {
        let (d, s) = store();
        let src = tempfile::tempdir().unwrap();
        let (r, assets) = hi(&d, &s);
        let other = tempfile::tempdir().unwrap();
        let out = s.attach_pictures(&r.rel_path, &[source(&src, "IMG_1234.heic", b"H"), source(&other, "IMG_1234.heic", b"I")]).unwrap();
        assert_eq!(out.lines, ["![](0942-hi.assets/IMG_1234.heic)", "![](0942-hi.assets/IMG_1234-2.heic)"]);
        assert_eq!(names_in(&assets), ["IMG_1234-2.heic", "IMG_1234.heic"]);
    }

    #[test]
    fn a_copy_never_replaces_a_file_whose_name_differs_only_in_its_unicode_form() {
        let (d, s) = store();
        let src = tempfile::tempdir().unwrap();
        let (r, assets) = hi(&d, &s);
        fs::create_dir_all(&assets).unwrap();
        let decomposed = assets.join("cafe\u{301}.jpg");
        fs::write(&decomposed, b"first").unwrap();
        let out = s.attach_pictures(&r.rel_path, &[source(&src, "caf\u{e9}.jpg", b"second")]).unwrap();
        assert_eq!(out.lines.len(), 1, "{out:?}");
        assert_eq!(fs::read(&decomposed).unwrap(), b"first");
        let copies: Vec<_> = names_in(&assets).into_iter().filter(|n| fs::read(assets.join(n)).unwrap() == b"second").collect();
        assert_eq!(copies.len(), 1, "{:?}", names_in(&assets));
    }

    /// Unlocks everything below each folder (`chflags -R nouchg`) when dropped, so the temp folders can go.
    #[cfg(target_os = "macos")]
    struct Unlock(Vec<PathBuf>);
    #[cfg(target_os = "macos")]
    impl Drop for Unlock {
        fn drop(&mut self) {
            for dir in &self.0 {
                let _ = std::process::Command::new("chflags").arg("-R").arg("nouchg").arg(dir).status();
            }
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_locked_file_is_copied_as_a_plain_one() {
        use std::os::macos::fs::MetadataExt;
        use std::os::unix::fs::PermissionsExt;
        let (d, s) = store();
        let src = tempfile::tempdir().unwrap();
        let _unlock = Unlock(vec![src.path().to_path_buf(), d.path().to_path_buf()]);
        let pic = source(&src, "IMG_1234.heic", b"H");
        let original = src.path().join("IMG_1234.heic");
        assert!(std::process::Command::new("chflags").arg("uchg").arg(&original).status().unwrap().success());
        assert_ne!(fs::metadata(&original).unwrap().st_flags() & libc::UF_IMMUTABLE, 0, "the source is locked");
        let (r, assets) = hi(&d, &s);
        let out = s.attach_pictures(&r.rel_path, &[pic]).unwrap();
        let (lines, copies) = (vec!["![](0942-hi.assets/IMG_1234.heic)".into()], vec![assets.join("IMG_1234.heic")]);
        assert_eq!(out, AttachOutcome { lines, copies, failed: vec![] });
        let copy = fs::metadata(assets.join("IMG_1234.heic")).unwrap();
        assert_eq!(copy.st_flags() & libc::UF_IMMUTABLE, 0, "the copy isn't locked");
        assert_ne!(copy.permissions().mode() & 0o200, 0, "the owner can write the copy");
        assert_eq!(fs::read(assets.join("IMG_1234.heic")).unwrap(), b"H");
        assert_eq!(names_in(&assets), ["IMG_1234.heic"], "no temp file is left");
    }

    #[test]
    fn a_failed_copy_adds_nothing_for_that_file() {
        let (d, s) = store();
        let src = tempfile::tempdir().unwrap();
        let (r, assets) = hi(&d, &s);
        let missing = PictureSource::File(src.path().join("missing.heic"));
        let out = s.attach_pictures(&r.rel_path, &[missing, source(&src, "ok.jpg", b"J")]).unwrap();
        assert_eq!(
            out,
            AttachOutcome {
                lines: vec!["![](0942-hi.assets/ok.jpg)".into()],
                copies: vec![assets.join("ok.jpg")],
                failed: vec![("missing.heic".into(), io::ErrorKind::NotFound)],
            }
        );
        assert_eq!(names_in(&assets), ["ok.jpg"], "nothing for the missing file, and no temp file");
    }

    #[test]
    fn create_puts_pictures_after_the_screenshot() {
        let (d, s) = store();
        let src = tempfile::tempdir().unwrap();
        let shots = [shot(b"PNG", T), picture(&src, "a.heic", b"A"), picture(&src, "b.jpg", b"B")];
        let r = s.create("hi", &shots, None, dt(T)).unwrap();
        let n = s.read(&r.rel_path).unwrap();
        assert_eq!(
            n.body,
            format!("hi\n\n![screenshot 09:42](0942-hi.assets/{})\n![](0942-hi.assets/a.heic)\n![](0942-hi.assets/b.jpg)", sname(1, b"PNG"))
        );
        let list = fm_attachments_yaml(&d, &r);
        let files: Vec<_> = list.as_sequence().unwrap().iter().map(|a| a["file"].as_str().unwrap().to_string()).collect();
        assert_eq!(files, [format!("0942-hi.assets/{}", sname(1, b"PNG")).as_str(), "0942-hi.assets/a.heic", "0942-hi.assets/b.jpg"]);
        assert_eq!(n.attachments[1].ocr, Some(PathBuf::from("0942-hi.assets/a.ocr.txt")));
        let assets = d.path().join(&r.rel_path).with_extension("assets");
        assert_eq!(fs::read(assets.join("b.jpg")).unwrap(), b"B");
    }

    #[test]
    fn a_save_whose_picture_cant_be_copied_writes_nothing() {
        let (d, s) = store();
        let src = tempfile::tempdir().unwrap();
        let missing = NewAttachment::Picture(PictureSource::File(src.path().join("missing.heic")));
        let res = s.create("hi", &[shot(b"PNG", T), picture(&src, "ok.jpg", b"J"), missing], None, dt(T));
        assert!(matches!(res, Err(StoreError::Io(ref e)) if e.kind() == io::ErrorKind::NotFound), "{res:?}");
        let dir = d.path().join("2026/11/2026-11-08");
        assert!(!dir.join("0942-hi.md").exists());
        assert!(!dir.join("0942-hi.assets").exists());
    }

    /// A picture's data is copied with no lock held that another save takes: a note created meanwhile is made at once,
    /// under the next name (the copy's `.assets` folder claims the first), and the copy's note is made after.
    #[test]
    fn a_create_is_not_held_up_by_a_picture_being_copied() {
        let (_d, s) = store();
        let s = Arc::new(s);
        let src = tempfile::tempdir().unwrap();
        let (copying, copying_rx) = std::sync::mpsc::channel();
        let (go, go_rx) = std::sync::mpsc::channel::<()>();
        *s.while_copying.lock().unwrap() = Some(Box::new(move || {
            copying.send(()).unwrap();
            let _ = go_rx.recv();
        }));
        let p = picture(&src, "a.png", b"A");
        let first = {
            let s = s.clone();
            std::thread::spawn(move || s.create("hi", &[p], None, dt(T)))
        };
        copying_rx.recv_timeout(std::time::Duration::from_secs(60)).expect("the copy is under way");
        let (done, done_rx) = std::sync::mpsc::channel();
        {
            let s = s.clone();
            std::thread::spawn(move || done.send(s.create("hi", &[], None, dt(T))));
        }
        let second = done_rx.recv_timeout(std::time::Duration::from_secs(5));
        go.send(()).unwrap();
        let second = second.expect("made while the picture is copied").unwrap();
        assert_eq!(second.rel_path, PathBuf::from("2026/11/2026-11-08/0942-hi-2.md"), "0942-hi is claimed");
        let first = first.join().unwrap().unwrap();
        assert_eq!(first.rel_path, PathBuf::from("2026/11/2026-11-08/0942-hi.md"));
        assert_eq!(s.read(&first.rel_path).unwrap().body, "hi\n\n![](0942-hi.assets/a.png)");
    }

    #[test]
    fn a_note_with_only_a_picture_saves() {
        let (d, s) = store();
        let src = tempfile::tempdir().unwrap();
        let r = s.create("", &[picture(&src, "a.png", b"A")], None, dt(T)).unwrap();
        let stem = r.rel_path.file_stem().unwrap().to_string_lossy().into_owned();
        assert_eq!(s.read(&r.rel_path).unwrap().body, format!("![]({stem}.assets/a.png)"));
        assert_eq!(fs::read(d.path().join(&r.rel_path).with_extension("assets").join("a.png")).unwrap(), b"A");
    }

    /// A store whose picture table is an index's, with note A (`hi`) holding `IMG.heic` (`HEIC`) and a second note B
    /// that doesn't have it yet.
    struct TwoNotes {
        d: tempfile::TempDir,
        s: NoteStore,
        table: Arc<Mutex<crate::index::Index>>,
        src: tempfile::TempDir,
        /// A's copy of the picture.
        a_file: PathBuf,
        b: NoteRef,
        b_assets: PathBuf,
    }

    impl TwoNotes {
        fn new() -> TwoNotes {
            let (d, s) = store();
            let table = Arc::new(Mutex::new(crate::index::Index::open(Path::new(":memory:")).unwrap()));
            s.set_picture_table(table.clone());
            let src = tempfile::tempdir().unwrap();
            let (a, a_assets) = hi(&d, &s);
            s.attach_pictures(&a.rel_path, &[source(&src, "IMG.heic", b"HEIC")]).unwrap();
            let b = s.create("other", &[], None, dt(T)).unwrap();
            let b_assets = d.path().join(&b.rel_path).with_extension("assets");
            TwoNotes { d, s, table, src, a_file: a_assets.join("IMG.heic"), b, b_assets }
        }

        fn attach_to_b(&self) -> AttachOutcome {
            self.s.attach_pictures(&self.b.rel_path, &[source(&self.src, "IMG.heic", b"HEIC")]).unwrap()
        }

        fn b_file(&self) -> PathBuf {
            self.b_assets.join("IMG.heic")
        }

        /// The picture's rows, by path from the root.
        fn rows(&self) -> Vec<PictureRow> {
            let mut rows = self.table.lock().unwrap().pictures_with_hash(&content_hash(b"HEIC")).unwrap();
            rows.sort_by(|x, y| x.rel_path.cmp(&y.rel_path));
            rows
        }

        fn has_row(&self, abs: &Path) -> bool {
            let rel = abs.strip_prefix(self.d.path()).unwrap();
            self.rows().iter().any(|r| r.rel_path == rel)
        }

        fn is_own_write(&self, abs: &Path) -> bool {
            self.s.is_own_write(abs.strip_prefix(self.d.path()).unwrap(), &content_hash(b"HEIC"))
        }

        /// Gives A's file other bytes of the same length and puts its modified time back: only a read tells it from
        /// what its row records.
        fn change_a_keeping_its_stamp(&self) {
            let modified = fs::metadata(&self.a_file).unwrap().modified().unwrap();
            fs::write(&self.a_file, b"JUNK").unwrap();
            fs::File::options().write(true).open(&self.a_file).unwrap().set_modified(modified).unwrap();
            let row = self.rows().remove(0);
            let stamp = FileMeta::of(&fs::metadata(&self.a_file).unwrap()).unwrap().stamp();
            assert_eq!((stamp.size, stamp.mtime_ns), (row.size, row.mtime_ns), "A's file keeps its recorded size and time");
        }

        /// Records each clone asked for (from, to) and makes it with `fs::copy`.
        fn spy_on_clones(&self) -> Arc<Mutex<Vec<(PathBuf, PathBuf)>>> {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let seen = calls.clone();
            *self.s.clone_hook.lock().unwrap() = Some(Box::new(move |from: &Path, to: &Path| {
                seen.lock().unwrap().push((from.to_path_buf(), to.to_path_buf()));
                fs::copy(from, to).map(drop)
            }));
            calls
        }
    }

    #[test]
    fn another_notes_copy_is_cloned_into_this_note() {
        let t = TwoNotes::new();
        // A's copy is an hour old (its row says so too): the clone gets a fresh modified time, as a copy has.
        let an_hour_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        fs::File::options().write(true).open(&t.a_file).unwrap().set_modified(an_hour_ago).unwrap();
        let mut row = t.rows().remove(0);
        row.mtime_ns = FileMeta::of(&fs::metadata(&t.a_file).unwrap()).unwrap().stamp().mtime_ns;
        t.table.lock().unwrap().record_picture(&row).unwrap();
        let calls = t.spy_on_clones();
        let out = t.attach_to_b();
        let calls = calls.lock().unwrap().clone();
        let [(from, to)] = &calls[..] else { panic!("one clone: {calls:?}") };
        assert_eq!(from, &t.a_file);
        assert_eq!(to.parent(), Some(t.b_assets.as_path()), "a temp in B's folder: {to:?}");
        assert!(crate::fsutil::is_temp_leftover(&to.file_name().unwrap().to_string_lossy()), "{to:?}");
        assert_eq!(out.copies, [t.b_file()]);
        assert_eq!(fs::read(t.b_file()).unwrap(), b"HEIC");
        assert_eq!(names_in(&t.b_assets), ["IMG.heic"]);
        let modified = fs::metadata(t.b_file()).unwrap().modified().unwrap();
        assert!(modified > an_hour_ago + std::time::Duration::from_secs(1800), "the clone's modified time is now");
        assert!(t.has_row(&t.b_file()), "B's file is recorded: {:?}", t.rows());
        assert!(t.is_own_write(&t.b_file()), "the clone is named as the app's own write");
    }

    #[test]
    fn a_clone_is_its_own_file() {
        use std::io::Write;
        let t = TwoNotes::new();
        t.attach_to_b();
        let mut a = fs::File::options().write(true).open(&t.a_file).unwrap();
        a.write_all(b"XXXX").unwrap();
        drop(a);
        assert_eq!(fs::read(&t.a_file).unwrap(), b"XXXX");
        assert_eq!(fs::read(t.b_file()).unwrap(), b"HEIC", "A's file changed in place");
        fs::remove_file(&t.a_file).unwrap();
        assert_eq!(fs::read(t.b_file()).unwrap(), b"HEIC", "A's file removed");
    }

    #[test]
    fn a_stale_row_is_deleted_and_nothing_is_cloned() {
        let an_hour_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        for what in ["removed", "another size", "another modified time"] {
            let t = TwoNotes::new();
            assert!(t.has_row(&t.a_file), "{what}");
            match what {
                "removed" => fs::remove_file(&t.a_file).unwrap(),
                "another size" => fs::write(&t.a_file, b"HEIC!").unwrap(),
                _ => fs::File::options().write(true).open(&t.a_file).unwrap().set_modified(an_hour_ago).unwrap(),
            }
            let calls = t.spy_on_clones();
            let out = t.attach_to_b();
            assert!(calls.lock().unwrap().is_empty(), "{what}");
            assert_eq!(out.copies, [t.b_file()], "{what}");
            assert_eq!(fs::read(t.b_file()).unwrap(), b"HEIC", "{what}");
            assert!(!t.has_row(&t.a_file), "{what}: A's row is deleted");
        }
    }

    #[test]
    fn a_file_changed_but_keeping_size_and_time_is_caught_by_its_hash() {
        let t = TwoNotes::new();
        t.change_a_keeping_its_stamp();
        let calls = t.spy_on_clones();
        let out = t.attach_to_b();
        assert!(calls.lock().unwrap().is_empty());
        assert!(!t.has_row(&t.a_file), "A's row is deleted");
        assert_eq!(out.copies, [t.b_file()]);
        assert_eq!(fs::read(t.b_file()).unwrap(), b"HEIC");
    }

    /// A copy in the cloud or locked is passed over before it is read: A's file holds other bytes that only a read
    /// would find (and forget its row for).
    #[test]
    fn a_copy_in_the_cloud_or_locked_is_skipped_and_kept() {
        let t = TwoNotes::new();
        t.change_a_keeping_its_stamp();
        let a_file = t.a_file.clone();
        t.s.set_stand_in_check(Arc::new(move |p: &Path| p == a_file));
        let calls = t.spy_on_clones();
        let out = t.attach_to_b();
        assert!(calls.lock().unwrap().is_empty(), "in the cloud");
        assert!(t.has_row(&t.a_file), "in the cloud: A's row is kept, so A's file wasn't read");
        assert_eq!(fs::read(&out.copies[0]).unwrap(), b"HEIC");

        let t = TwoNotes::new();
        t.change_a_keeping_its_stamp();
        let mut read_only = fs::metadata(&t.a_file).unwrap().permissions();
        read_only.set_readonly(true);
        fs::set_permissions(&t.a_file, read_only).unwrap();
        let calls = t.spy_on_clones();
        let out = t.attach_to_b();
        assert!(calls.lock().unwrap().is_empty(), "read-only");
        assert!(t.has_row(&t.a_file), "read-only: A's row is kept, so A's file wasn't read");
        assert_eq!(fs::read(&out.copies[0]).unwrap(), b"HEIC");
    }

    /// A file in the cloud can be missing with a stub beside it (`.IMG.heic.icloud`, macOS 13): it is passed over, and
    /// its row kept.
    #[test]
    fn a_missing_copy_in_the_cloud_keeps_its_row() {
        let t = TwoNotes::new();
        fs::remove_file(&t.a_file).unwrap();
        let a_file = t.a_file.clone();
        t.s.set_stand_in_check(Arc::new(move |p: &Path| p == a_file));
        let calls = t.spy_on_clones();
        let out = t.attach_to_b();
        assert!(calls.lock().unwrap().is_empty());
        assert!(t.has_row(&t.a_file), "A's row is kept");
        assert_eq!(out.copies, [t.b_file()]);
        assert_eq!(fs::read(t.b_file()).unwrap(), b"HEIC");
    }

    #[test]
    fn a_clone_that_fails_leaves_a_plain_copy() {
        let t = TwoNotes::new();
        // A clone that fails partway, leaving part of a file at its temp path.
        *t.s.clone_hook.lock().unwrap() = Some(Box::new(|_: &Path, to: &Path| {
            fs::write(to, b"HE")?;
            Err(io::ErrorKind::Unsupported.into())
        }));
        let out = t.attach_to_b();
        assert_eq!(out.copies, [t.b_file()]);
        assert_eq!(fs::read(t.b_file()).unwrap(), b"HEIC");
        assert_eq!(names_in(&t.b_assets), ["IMG.heic"], "no temp file is left");
    }

    /// A clone that leaves anything but a regular file at its temp path (a link) is never named into the folder, and
    /// what the link points to is never opened: a plain copy goes in instead, and the link is left alone.
    #[cfg(unix)]
    #[test]
    fn a_clone_that_isnt_a_regular_file_leaves_a_plain_copy() {
        let t = TwoNotes::new();
        let elsewhere = t.src.path().join("elsewhere.heic");
        fs::write(&elsewhere, b"HEIC").unwrap();
        let an_hour_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        fs::File::options().write(true).open(&elsewhere).unwrap().set_modified(an_hour_ago).unwrap();
        let modified = fs::metadata(&elsewhere).unwrap().modified().unwrap();
        let points_to = elsewhere.clone();
        *t.s.clone_hook.lock().unwrap() = Some(Box::new(move |_: &Path, to: &Path| std::os::unix::fs::symlink(&points_to, to)));
        let out = t.attach_to_b();
        assert_eq!(out.copies, [t.b_file()]);
        assert!(fs::symlink_metadata(t.b_file()).unwrap().is_file(), "the link isn't named into the folder");
        assert_eq!(fs::read(t.b_file()).unwrap(), b"HEIC");
        assert_eq!(fs::metadata(&elsewhere).unwrap().modified().unwrap(), modified, "what the link points to isn't opened");
        let left: Vec<_> = names_in(&t.b_assets).into_iter().filter(|n| n != "IMG.heic").collect();
        let [link] = &left[..] else { panic!("the link stays where the clone made it: {left:?}") };
        assert!(fs::symlink_metadata(t.b_assets.join(link)).unwrap().is_symlink(), "{link}");
        assert_eq!(fs::read(&elsewhere).unwrap(), b"HEIC");
    }

    /// The table held by another thread (a rebuild): the attach goes on with a plain copy.
    #[test]
    fn an_attach_never_waits_for_a_busy_index() {
        let t = TwoNotes::new();
        let calls = t.spy_on_clones();
        let held = t.table.lock().unwrap();
        let out = std::thread::scope(|scope| {
            let (done, done_rx) = std::sync::mpsc::channel();
            let two = &t;
            let attach = scope.spawn(move || {
                let out = two.attach_to_b();
                let _ = done.send(());
                out
            });
            let waited = done_rx.recv_timeout(std::time::Duration::from_secs(10));
            drop(held);
            assert!(waited.is_ok(), "the attach waited for the index");
            attach.join().unwrap()
        });
        assert!(calls.lock().unwrap().is_empty());
        assert_eq!(out.copies, [t.b_file()]);
        assert_eq!(fs::read(t.b_file()).unwrap(), b"HEIC");
    }
}

#[cfg(test)]
mod replace_tests {
    use super::*;
    use crate::dates::FileMeta;
    use crate::fixtures;

    const T: &str = "2026-11-08T09:42:13-08:00";
    const T2: &str = "2026-11-08T10:31:00-08:00";

    fn dt(s: &str) -> DateTime<FixedOffset> {
        DateTime::parse_from_rfc3339(s).unwrap()
    }
    fn store() -> (tempfile::TempDir, NoteStore) {
        let d = tempfile::tempdir().unwrap();
        let s = NoteStore::open(d.path()).unwrap();
        (d, s)
    }
    fn shot(b: &[u8], at: &str) -> NewAttachment {
        NewAttachment::Screenshot { png: std::sync::Arc::new(b.to_vec().into()), captured: dt(at) }
    }
    fn put(d: &tempfile::TempDir, rel: &str, text: &str) -> NoteRef {
        let id = Ulid::new();
        let p = d.path().join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, text.replace("{id}", &id.to_string())).unwrap();
        NoteRef { id, rel_path: PathBuf::from(rel) }
    }
    fn disk(d: &tempfile::TempDir, r: &NoteRef) -> String {
        fs::read_to_string(d.path().join(&r.rel_path)).unwrap()
    }

    #[test]
    fn replace_body_keeps_front_matter_bytes() {
        let (d, s) = store();
        let src = "---\r\nid: {id}\r\ncreated: 2026-11-08T09:42:13-08:00\r\nfoo: 1  # keep\r\nzz: [a]\r\ntags: [a]\r\n---\r\nold #a\r\n";
        let r = put(&d, "n.md", src);
        let (_n, h) = s.read_for_edit(&r.rel_path).unwrap();
        s.replace_body(&r, &h, "new body", &[], dt(T2)).unwrap();
        let out = disk(&d, &r);
        let before = src.replace("{id}", &r.id.to_string());
        let keep = |t: &str| {
            t.split("\r\n---\r\n")
                .next()
                .unwrap()
                .split("\r\n")
                .filter(|l| !l.starts_with("updated:") && !l.starts_with("tags:") && !l.starts_with("attachments:"))
                .map(String::from)
                .collect::<Vec<_>>()
        };
        assert_eq!(keep(&out), keep(&before));
        assert!(out.contains("foo: 1  # keep\r\nzz: [a]\r\n"));
        assert_eq!(s.read(&r.rel_path).unwrap().updated, Some(dt(T2)));
    }

    #[test]
    fn replace_body_preserves_crlf_body() {
        let (d, s) = store();
        let r = put(&d, "n.md", "---\r\nid: {id}\r\n---\r\nold\r\nlines\r\n");
        let (_n, h) = s.read_for_edit(&r.rel_path).unwrap();
        s.replace_body(&r, &h, "a\nb\r\nc", &[], dt(T2)).unwrap();
        assert!(disk(&d, &r).ends_with("---\r\na\r\nb\r\nc"), "{:?}", disk(&d, &r));
    }

    #[test]
    fn replace_body_tags_rule() {
        let (d, s) = store();
        let r = put(&d, "n.md", "---\nid: {id}\ntags: [a, b, keepme]\n---\nold #a #b");
        let (_n, h) = s.read_for_edit(&r.rel_path).unwrap();
        s.replace_body(&r, &h, "new #a #c", &[], dt(T2)).unwrap();
        let fm = frontmatter::parse(&disk(&d, &r)).unwrap().fm.unwrap();
        assert_eq!(fm.get_list("tags"), vec!["a", "c", "keepme"]);
    }

    #[test]
    fn replace_body_drops_attachment_keeps_file() {
        let (d, s) = store();
        let r = s.create("hi", &[shot(b"PNG", T)], None, dt(T)).unwrap();
        let (n, h) = s.read_for_edit(&r.rel_path).unwrap();
        assert_eq!(n.attachments.len(), 1);
        s.replace_body(&r, &h, "hi, no shot now", &[], dt(T2)).unwrap();
        assert!(s.read(&r.rel_path).unwrap().attachments.is_empty());
        assert!(!disk(&d, &r).contains("screen-1"));
        assert!(d.path().join("2026/11/2026-11-08/0942-hi.assets").join(sname(1, b"PNG")).is_file());
    }

    #[test]
    fn a_note_with_a_commented_list_takes_two_appends() {
        let (d, s) = store();
        let r = put(&d, "Inbox/idea.md", fixtures::COMMENTED_LIST);
        s.append(&r, "one", &[], dt(T)).unwrap();
        s.append(&r, "two", &[], dt(T2)).unwrap();
        assert_eq!(s.read(&r.rel_path).unwrap().tags.len(), 2);
    }

    #[test]
    fn values_it_does_not_understand_survive_byte_for_byte() {
        let (d, s) = store();
        for src in ["---\nattachments: [paper.pdf]\n---\nx\n", "---\ntags: 2026\n---\nx\n"] {
            let r = put(&d, "Inbox/idea.md", src);
            let res = s.append(&r, "more", &[], dt(T));
            assert!(matches!(res, Err(StoreError::BadFrontMatter)), "{src:?}: {res:?}");
            let (_n, h) = s.read_for_edit(&r.rel_path).unwrap();
            let res = s.replace_body(&r, &h, "new", &[], dt(T2));
            assert!(matches!(res, Err(StoreError::BadFrontMatter)), "{src:?}: {res:?}");
            assert_eq!(disk(&d, &r), src);
        }
    }

    #[test]
    fn replace_body_conflict_writes_nothing() {
        let (d, s) = store();
        let r = s.create("one", &[], None, dt(T)).unwrap();
        let (_n, h) = s.read_for_edit(&r.rel_path).unwrap();
        let p = d.path().join(&r.rel_path);
        let mut text = fs::read_to_string(&p).unwrap();
        text.push_str("\nexternal edit");
        fs::write(&p, &text).unwrap();
        let res = s.replace_body(&r, &h, "mine", &[shot(b"P", T2)], dt(T2));
        assert!(matches!(res, Err(StoreError::Conflict)), "{res:?}");
        assert_eq!(fs::read_to_string(&p).unwrap(), text);
        assert!(!p.with_extension("assets").exists());
    }

    #[test]
    fn create_without_shots_makes_no_assets_dir() {
        let (d, s) = store();
        let r = s.create("one", &[], None, dt(T)).unwrap();
        assert!(!d.path().join(&r.rel_path).with_extension("assets").exists());
    }

    #[test]
    fn append_without_shots_makes_no_assets_dir() {
        let (d, s) = store();
        let r = s.create("one", &[], None, dt(T)).unwrap();
        s.append(&r, "more", &[], dt(T2)).unwrap();
        assert!(!d.path().join(&r.rel_path).with_extension("assets").exists());
    }

    #[test]
    fn replace_body_without_shots_makes_no_assets_dir() {
        let (d, s) = store();
        let r = s.create("one", &[], None, dt(T)).unwrap();
        let (_n, h) = s.read_for_edit(&r.rel_path).unwrap();
        s.replace_body(&r, &h, "two", &[], dt(T2)).unwrap();
        assert!(!d.path().join(&r.rel_path).with_extension("assets").exists());
    }

    #[test]
    fn replace_body_id_mismatch() {
        let (d, s) = store();
        let r = put(&d, "n.md", "---\nid: {id}\n---\none");
        let (_n, h) = s.read_for_edit(&r.rel_path).unwrap();
        let wrong = NoteRef { id: Ulid::new(), rel_path: r.rel_path.clone() };
        let before = disk(&d, &r);
        let res = s.replace_body(&wrong, &h, "mine", &[], dt(T2));
        assert!(matches!(res, Err(StoreError::IdMismatch)), "{res:?}");
        assert_eq!(disk(&d, &r), before);
    }

    #[test]
    fn a_save_to_a_copy_lands_in_the_copy() {
        let (d, s) = store();
        let id = Ulid::new();
        for f in ["n.md", "n 2.md"] {
            fs::write(d.path().join(f), format!("---\nid: {id}\n---\nsame\n")).unwrap();
        }
        let copy = NoteRef { id: crate::note::derived_id(Path::new("n 2.md")), rel_path: "n 2.md".into() };
        let read = |f: &str| fs::read_to_string(d.path().join(f)).unwrap();
        // Without the index's word that the file is a copy, the path's id against another id on disk is a mismatch.
        assert!(matches!(s.append(&copy, "more", &[], dt(T2)), Err(StoreError::IdMismatch)));
        assert!(matches!(s.append_to_copy(&copy, Ulid::new(), "more", &[], dt(T2)), Err(StoreError::IdMismatch)), "a copy of another id");
        let other = NoteRef { id: Ulid::new(), rel_path: "n 2.md".into() };
        assert!(matches!(s.append_to_copy(&other, id, "more", &[], dt(T2)), Err(StoreError::IdMismatch)), "not the path's id");
        assert!(!read("n 2.md").contains("more"));
        assert_eq!(s.append_to_copy(&copy, id, "more", &[], dt(T2)).unwrap().id, copy.id);
        assert!(read("n 2.md").contains("more"));
        assert!(!read("n.md").contains("more"));
        let (_n, h) = s.read_for_edit(&copy.rel_path).unwrap();
        assert!(matches!(s.replace_body(&copy, &h, "edited", &[], dt(T2)), Err(StoreError::IdMismatch)));
        assert!(matches!(s.replace_body_of_copy(&copy, id, Some("0"), "edited", &[], dt(T2)), Err(StoreError::Conflict)));
        assert_eq!(s.replace_body_of_copy(&copy, id, Some(&h), "edited", &[], dt(T2)).unwrap().id, copy.id);
        assert_eq!(s.replace_body_of_copy(&copy, id, None, "edited twice", &[], dt(T2)).unwrap().id, copy.id);
        assert!(read("n 2.md").ends_with("---\nedited twice"), "{}", read("n 2.md"));
        assert!(read("n 2.md").contains(&format!("id: {id}\n")), "the copy keeps the id it claims");
        assert_eq!(read("n.md"), format!("---\nid: {id}\n---\nsame\n"));
    }

    #[test]
    fn replace_body_eol_follows_body_not_front_matter() {
        let (d, s) = store();
        let r = put(&d, "a.md", "---\nid: {id}\ntags: []\n---\nold\r\nlines\r\n");
        let (_n, h) = s.read_for_edit(&r.rel_path).unwrap();
        s.replace_body(&r, &h, "x\ny", &[], dt(T2)).unwrap();
        let out = disk(&d, &r);
        assert!(out.ends_with("---\nx\r\ny"), "{out:?}");
        assert!(out.starts_with(&format!("---\nid: {}\n", r.id)));
        let r = put(&d, "b.md", "---\r\nid: {id}\r\n---\r\nold\nlines\n");
        let (_n, h) = s.read_for_edit(&r.rel_path).unwrap();
        s.replace_body(&r, &h, "x\r\ny", &[], dt(T2)).unwrap();
        assert!(disk(&d, &r).ends_with("---\r\nx\ny"), "{:?}", disk(&d, &r));
    }

    #[test]
    fn replace_body_missing_is_target_missing() {
        let (_d, s) = store();
        let r = NoteRef { id: Ulid::new(), rel_path: PathBuf::from("gone.md") };
        assert!(matches!(s.replace_body(&r, "x", "y", &[], dt(T)), Err(StoreError::TargetMissing)));
        assert!(matches!(s.read_for_edit(&r.rel_path), Err(StoreError::TargetMissing)));
    }

    #[test]
    fn replace_body_blank_without_shots_is_empty() {
        let (_d, s) = store();
        let r = s.create("one", &[], None, dt(T)).unwrap();
        let (_n, h) = s.read_for_edit(&r.rel_path).unwrap();
        assert!(matches!(s.replace_body(&r, &h, " \n ", &[], dt(T2)), Err(StoreError::EmptyNote)));
    }

    #[test]
    fn replace_body_with_shot_adds_link_and_attachment() {
        let (d, s) = store();
        let r = s.create("one", &[], None, dt(T)).unwrap();
        let (_n, h) = s.read_for_edit(&r.rel_path).unwrap();
        s.replace_body(&r, &h, "two\n", &[shot(b"P", T2)], dt(T2)).unwrap();
        let text = disk(&d, &r);
        assert!(text.ends_with(&format!("two\n\n![screenshot 10:31](0942-one.assets/{})", sname(1, b"P"))), "{text:?}");
        let n = s.read(&r.rel_path).unwrap();
        assert_eq!(n.attachments.len(), 1);
        assert_eq!(n.attachments[0].captured, Some(dt(T2)));
    }

    #[test]
    fn replace_body_without_front_matter_keeps_id() {
        let (d, s) = store();
        let rel = PathBuf::from("plain.md");
        fs::write(d.path().join(&rel), "plain\n").unwrap();
        let before = s.read(&rel).unwrap();
        let (_n, h) = s.read_for_edit(&rel).unwrap();
        let r = NoteRef { id: before.id, rel_path: rel.clone() };
        s.replace_body(&r, &h, "changed", &[], dt(T2)).unwrap();
        let after = s.read(&rel).unwrap();
        assert_eq!((after.id, after.created, after.body.as_str()), (before.id, before.created, "changed"));
    }

    #[test]
    fn replace_body_1mb_under_200ms() {
        let (_d, s) = store();
        let r = s.create("Big note\n", &[], None, dt(T)).unwrap();
        let mut body = String::from("Big note\n");
        let mut i = 0u32;
        while body.len() < 1_000_000 {
            body.push_str(&format!("word{i} "));
            i += 1;
        }
        let mut el = std::time::Duration::MAX;
        for _ in 0..3 {
            let (_n, h) = s.read_for_edit(&r.rel_path).unwrap();
            let t = std::time::Instant::now();
            s.replace_body(&r, &h, &body, &[], dt(T2)).unwrap();
            el = el.min(t.elapsed());
            body.push('x');
        }
        eprintln!("1MB replace_body (best of 3): {el:?}");
        let limit = crate::fixtures::time_limit(200);
        assert!(el < limit, "{el:?} (limit {limit:?})");
    }

    #[test]
    fn the_first_app_write_pins_created() {
        let (d, s) = store();
        let r = put(&d, "Inbox/idea.md", "---\ntags: [a]\n---\nx\n");
        let before = s.read(&r.rel_path).unwrap().created;
        s.append(&r, "y", &[], dt(T2)).unwrap();
        assert_eq!(s.read(&r.rel_path).unwrap().created, before);
        assert!(disk(&d, &r).contains("\ncreated: "));
    }

    #[test]
    fn a_copied_note_keeps_its_older_date_through_the_first_write() {
        // Copied or synced in: born just now, last edited a month ago. The month-old date is the one pinned.
        let (d, s) = store();
        let r = put(&d, "Inbox/idea.md", "---\ntags: [a]\n---\nx\n");
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(30 * 86400);
        fs::File::options().write(true).open(d.path().join(&r.rel_path)).unwrap().set_modified(old).unwrap();
        let before = s.read(&r.rel_path).unwrap().created;
        assert_eq!(before.timestamp(), DateTime::<Local>::from(old).timestamp());
        s.append(&r, "y", &[], dt(T2)).unwrap();
        assert_eq!(s.read(&r.rel_path).unwrap().created, before);
    }

    #[test]
    fn a_note_read_from_disk_carries_its_stamp() {
        let (d, s) = store();
        let r = put(&d, "Inbox/idea.md", fixtures::BLOCK_MAP);
        let meta = std::fs::metadata(d.path().join(&r.rel_path)).unwrap();
        assert_eq!(s.read(&r.rel_path).unwrap().stamp, FileMeta::of(&meta).unwrap().stamp());
    }

    #[test]
    fn a_note_whose_updated_it_does_not_understand_is_appended_to() {
        let (d, s) = store();
        let src = "---\ncreated: 2026-11-08T09:42\nupdated: {by: me}\n---\nx\n";
        let r = put(&d, "Inbox/idea.md", src);
        s.append(&r, "y", &[], dt(T2)).unwrap();
        let out = disk(&d, &r);
        assert!(out.starts_with(src.trim_end_matches("x\n")) && out.ends_with("x\n\n*+ 2026-11-08 10:31*\ny"), "{out}");
    }

    /// A hook that, the first `times` times it runs, saves the file at `p` from outside, as Obsidian would.
    fn outside_saves(p: &Path, times: usize) -> Option<Box<dyn FnMut() + Send>> {
        let (p, mut left) = (p.to_path_buf(), times);
        Some(Box::new(move || {
            if left > 0 {
                left -= 1;
                let mut t = fs::read_to_string(&p).unwrap();
                t.push_str(&format!("\nfrom obsidian {left}"));
                fs::write(&p, t).unwrap();
            }
        }))
    }

    /// The first `times` times a save reaches the point between its read and its write, the file at
    /// `p` is saved from outside.
    fn outside_save_between(s: &NoteStore, p: &Path, times: usize) {
        *s.between_read_and_write.lock().unwrap() = outside_saves(p, times);
    }

    /// The first `times` times a save reaches its final check (its temp file written and flushed, the
    /// rename next), the file at `p` is saved from outside.
    fn outside_save_before_rename(s: &NoteStore, p: &Path, times: usize) {
        *s.just_before_rename.lock().unwrap() = outside_saves(p, times);
    }

    fn no_temps(d: &tempfile::TempDir, r: &NoteRef) {
        let dir = d.path().join(&r.rel_path).parent().unwrap().to_path_buf();
        let temps: Vec<_> = fs::read_dir(dir).unwrap().flatten().filter(|e| crate::fsutil::is_temp_leftover(&e.file_name().to_string_lossy())).collect();
        assert!(temps.is_empty(), "{temps:?}");
    }

    #[test]
    fn an_outside_edit_just_before_the_rename_is_a_conflict() {
        let (d, s) = store();
        let r = s.create("one", &[], None, dt(T)).unwrap();
        let (_n, h) = s.read_for_edit(&r.rel_path).unwrap();
        let p = d.path().join(&r.rel_path);
        outside_save_before_rename(&s, &p, 1);
        let res = s.replace_body(&r, &h, "mine", &[shot(b"P", T2)], dt(T2));
        assert!(matches!(res, Err(StoreError::Conflict)), "{res:?}");
        let text = disk(&d, &r);
        assert!(text.ends_with("one\nfrom obsidian 0") && !text.contains("mine"), "{text}");
        assert!(!p.with_extension("assets").exists(), "the shot it wrote is removed");
        no_temps(&d, &r);
        assert!(!s.is_own_write(&r.rel_path, &content_hash(text.as_bytes())), "the outside text is not taken for ours");
    }

    #[test]
    fn an_outside_save_just_before_the_rename_is_appended_to() {
        let (d, s) = store();
        let r = s.create("start", &[], None, dt(T)).unwrap();
        let p = d.path().join(&r.rel_path);
        outside_save_before_rename(&s, &p, 1);
        s.append(&r, "mine", &[shot(b"P", T2)], dt(T2)).unwrap();
        let text = disk(&d, &r);
        assert!(text.contains("from obsidian 0\n\n*+ 2026-11-08 10:31*\nmine"), "{text}");
        let assets = p.with_extension("assets");
        assert!(assets.join(sname(1, b"P")).is_file() && !assets.join(sname(2, b"P")).exists(), "the shot is written once");
        assert!(s.is_own_write(&r.rel_path, &content_hash(text.as_bytes())));
        no_temps(&d, &r);
    }

    #[test]
    fn an_append_overtaken_before_each_rename_writes_nothing() {
        let (d, s) = store();
        let r = s.create("start", &[], None, dt(T)).unwrap();
        let p = d.path().join(&r.rel_path);
        outside_save_before_rename(&s, &p, 2);
        let res = s.append(&r, "mine", &[shot(b"P", T2)], dt(T2));
        assert!(matches!(res, Err(StoreError::Conflict)), "{res:?}");
        let text = disk(&d, &r);
        assert!(text.contains("from obsidian 1\nfrom obsidian 0") && !text.contains("mine"), "{text}");
        assert!(!p.with_extension("assets").exists());
        no_temps(&d, &r);
    }

    #[test]
    fn a_note_removed_just_before_the_rename_is_not_made_again() {
        let (d, s) = store();
        let r = s.create("one", &[], None, dt(T)).unwrap();
        let (_n, h) = s.read_for_edit(&r.rel_path).unwrap();
        let p = d.path().join(&r.rel_path);
        let gone = p.clone();
        *s.just_before_rename.lock().unwrap() = Some(Box::new(move || fs::remove_file(&gone).unwrap()));
        let res = s.replace_body(&r, &h, "mine", &[], dt(T2));
        assert!(matches!(res, Err(StoreError::TargetMissing)), "{res:?}");
        assert!(!p.exists());
        no_temps(&d, &r);
    }

    #[test]
    fn a_forced_save_and_a_new_note_skip_the_final_check() {
        let (d, s) = store();
        let r = s.create("one", &[], None, dt(T)).unwrap();
        let p = d.path().join(&r.rel_path);
        outside_save_before_rename(&s, &p, 1);
        s.create("two", &[], None, dt(T)).unwrap();
        s.replace_body_force(&r, "mine", &[], dt(T2)).unwrap();
        assert!(disk(&d, &r).ends_with("mine"));
        let hook = s.just_before_rename.lock().unwrap().take();
        assert!(hook.is_some());
        // Neither ran the hook: a later checked save still meets its outside save.
        *s.just_before_rename.lock().unwrap() = hook;
        let (_n, h) = s.read_for_edit(&r.rel_path).unwrap();
        assert!(matches!(s.replace_body(&r, &h, "again", &[], dt(T2)), Err(StoreError::Conflict)));
    }

    #[test]
    fn an_outside_save_during_an_append_is_kept_and_appended_to() {
        let (d, s) = store();
        let r = s.create("start", &[], None, dt(T)).unwrap();
        let p = d.path().join(&r.rel_path);
        outside_save_between(&s, &p, 1);
        s.append(&r, "mine", &[shot(b"P", T2)], dt(T2)).unwrap();
        let text = disk(&d, &r);
        assert!(text.contains("from obsidian 0\n\n*+ 2026-11-08 10:31*\nmine"), "{text}");
        let assets = p.with_extension("assets");
        assert!(assets.join(sname(1, b"P")).is_file() && !assets.join(sname(2, b"P")).exists(), "the shot is written once");
        assert_eq!(s.read(&r.rel_path).unwrap().attachments.len(), 1);
    }

    #[test]
    fn an_append_overtaken_twice_writes_nothing() {
        let (d, s) = store();
        let r = s.create("start", &[], None, dt(T)).unwrap();
        let p = d.path().join(&r.rel_path);
        outside_save_between(&s, &p, 2);
        let res = s.append(&r, "mine", &[shot(b"P", T2)], dt(T2));
        assert!(matches!(res, Err(StoreError::Conflict)), "{res:?}");
        let text = disk(&d, &r);
        assert!(text.contains("from obsidian 1\nfrom obsidian 0") && !text.contains("mine"), "{text}");
        assert!(!p.with_extension("assets").exists());
    }

    #[test]
    fn an_outside_save_during_an_edit_is_a_conflict_and_is_kept() {
        let (d, s) = store();
        let r = s.create("one", &[], None, dt(T)).unwrap();
        let (_n, h) = s.read_for_edit(&r.rel_path).unwrap();
        let p = d.path().join(&r.rel_path);
        outside_save_between(&s, &p, 1);
        let res = s.replace_body(&r, &h, "mine", &[shot(b"P", T2)], dt(T2));
        assert!(matches!(res, Err(StoreError::Conflict)), "{res:?}");
        let text = disk(&d, &r);
        assert!(text.ends_with("one\nfrom obsidian 0") && !text.contains("mine"), "{text}");
        assert!(!p.with_extension("assets").exists(), "the shot it wrote is removed");
    }

    fn stamp_of(d: &tempfile::TempDir, r: &NoteRef) -> Stamp {
        FileMeta::of(&fs::metadata(d.path().join(&r.rel_path)).unwrap()).unwrap().stamp()
    }

    #[test]
    fn set_pin_writes_once_and_reports_no_change_the_second_time() {
        let (d, s) = store();
        let src = "---\nid: {id}\ncreated: 2026-11-05T09:00:00-08:00\ntags:\n  - work\n---\nx #work\n";
        let r = put(&d, "Inbox/idea.md", src);
        assert!(s.set_pin(&r, None, "notrino://tag/Work", true).unwrap());
        let text = disk(&d, &r);
        assert_eq!(text, src.replace("{id}", &r.id.to_string()).replace("---\nx", "notrino_pins: [notrino://tag/work]\n---\nx"));
        assert!(s.is_own_write(&r.rel_path, &content_hash(text.as_bytes())), "the app's own write");
        let stamp = stamp_of(&d, &r);
        assert!(!s.set_pin(&r, None, "notrino://tag/work", true).unwrap());
        assert!(!s.set_pin(&r, None, "notrino://tag/other", false).unwrap());
        assert_eq!((stamp_of(&d, &r), disk(&d, &r)), (stamp, text), "nothing is written");
        assert!(s.set_pin(&r, None, "notrino://tag/work", false).unwrap());
        assert!(disk(&d, &r).contains("\nnotrino_pins: []\n---\n"));
        // What a save refuses, a pin refuses, and the file stays as it was.
        let before = disk(&d, &r);
        let wrong = NoteRef { id: Ulid::new(), rel_path: r.rel_path.clone() };
        assert!(matches!(s.set_pin(&wrong, None, "notrino://tag/a", true), Err(StoreError::IdMismatch)));
        assert!(matches!(s.set_pin(&r, None, "not a page", true), Err(StoreError::BadFrontMatter)));
        let gone = NoteRef { id: r.id, rel_path: "Inbox/gone.md".into() };
        assert!(matches!(s.set_pin(&gone, None, "notrino://tag/a", true), Err(StoreError::TargetMissing)));
        assert_eq!(disk(&d, &r), before);
        let bad = put(&d, "Inbox/bad.md", "---\ntags: [a\n---\nx\n");
        assert!(matches!(s.set_pin(&bad, None, "notrino://tag/a", true), Err(StoreError::BadFrontMatter)));
        assert_eq!(disk(&d, &bad), "---\ntags: [a\n---\nx\n");
    }

    #[test]
    fn set_pin_lands_in_a_copy_as_a_save_does() {
        let (d, s) = store();
        let id = Ulid::new();
        for f in ["n.md", "n 2.md"] {
            fs::write(d.path().join(f), format!("---\nid: {id}\ncreated: 2026-11-05T09:00:00-08:00\n---\nsame\n")).unwrap();
        }
        let copy = NoteRef { id: crate::note::derived_id(Path::new("n 2.md")), rel_path: "n 2.md".into() };
        assert!(matches!(s.set_pin(&copy, None, "notrino://tag/a", true), Err(StoreError::IdMismatch)));
        assert!(matches!(s.set_pin(&copy, Some(Ulid::new()), "notrino://tag/a", true), Err(StoreError::IdMismatch)));
        assert!(s.set_pin(&copy, Some(id), "notrino://tag/a", true).unwrap());
        let read = |f: &str| fs::read_to_string(d.path().join(f)).unwrap();
        assert!(read("n 2.md").contains(&format!("id: {id}\ncreated: 2026-11-05T09:00:00-08:00\nnotrino_pins: [notrino://tag/a]\n")));
        assert!(!read("n.md").contains("notrino_pins"));
    }

    #[test]
    fn set_pin_never_overwrites_an_outside_save() {
        let (d, s) = store();
        let r = s.create("start", &[], None, dt(T)).unwrap();
        let p = d.path().join(&r.rel_path);
        // Read again once: the pin lands on the new text.
        outside_save_between(&s, &p, 1);
        assert!(s.set_pin(&r, None, "notrino://tag/a", true).unwrap());
        let text = disk(&d, &r);
        assert!(text.contains("notrino_pins: [notrino://tag/a]\n---\nstart\nfrom obsidian 0"), "{text}");
        outside_save_before_rename(&s, &p, 1);
        assert!(s.set_pin(&r, None, "notrino://tag/b", true).unwrap());
        let text = disk(&d, &r);
        assert!(text.contains("notrino_pins: [notrino://tag/a, notrino://tag/b]\n---\nstart\nfrom obsidian 0\nfrom obsidian 0"), "{text}");
        assert!(s.is_own_write(&r.rel_path, &content_hash(text.as_bytes())));
        no_temps(&d, &r);
        // A file still changing under it is a conflict, and nothing of the pin is written.
        outside_save_between(&s, &p, 2);
        assert!(matches!(s.set_pin(&r, None, "notrino://tag/c", true), Err(StoreError::Conflict)));
        outside_save_before_rename(&s, &p, 2);
        assert!(matches!(s.set_pin(&r, None, "notrino://tag/c", true), Err(StoreError::Conflict)));
        let text = disk(&d, &r);
        assert!(text.ends_with("from obsidian 1\nfrom obsidian 0\nfrom obsidian 1\nfrom obsidian 0") && !text.contains("tag/c"), "{text}");
        no_temps(&d, &r);
    }

    #[test]
    fn edit_tags_writes_under_the_lock_and_redoes_an_overtaken_read() {
        use crate::note::TagEdit;
        let (d, s) = store();
        let r = s.create("start #a", &[], None, dt(T)).unwrap();
        let p = d.path().join(&r.rel_path);
        outside_save_between(&s, &p, 1);
        assert!(s.edit_tags(&r, None, &TagEdit::Add("b".into())).unwrap());
        let text = disk(&d, &r);
        assert!(text.contains("from obsidian 0") && text.contains('b'), "{text}");
        assert!(s.read(&r.rel_path).unwrap().tags.iter().any(|t| t.display == "b"), "{text}");
        assert!(s.is_own_write(&r.rel_path, &content_hash(text.as_bytes())));
        no_temps(&d, &r);
        outside_save_between(&s, &p, 2);
        assert!(matches!(s.edit_tags(&r, None, &TagEdit::Add("c".into())), Err(StoreError::Conflict)));
        assert!(!s.read(&r.rel_path).unwrap().tags.iter().any(|t| t.display == "c"));
    }

    #[test]
    fn edit_tags_with_no_change_writes_nothing() {
        use crate::note::TagEdit;
        let (d, s) = store();
        let src = "---\nid: {id}\ncreated: 2026-11-05T09:00:00-08:00\ntags:\n  - work\n---\nx #work\n";
        let r = put(&d, "Inbox/idea.md", src);
        let (stamp, text) = (stamp_of(&d, &r), disk(&d, &r));
        assert!(!s.edit_tags(&r, None, &TagEdit::Add("work".into())).unwrap());
        assert!(!s.edit_tags(&r, None, &TagEdit::Remove("other".into())).unwrap());
        assert_eq!((stamp_of(&d, &r), disk(&d, &r)), (stamp, text));
    }

    #[test]
    fn edit_tags_refuses_a_stand_in() {
        use crate::note::TagEdit;
        let (d, s) = store();
        let r = put(&d, "Inbox/idea.md", "---\nid: {id}\ncreated: 2026-11-05T09:00:00-08:00\n---\nx\n");
        let before = fs::read(d.path().join(&r.rel_path)).unwrap();
        s.set_stand_in_check(Arc::new(|abs: &Path| abs.ends_with("idea.md")));
        assert!(matches!(s.edit_tags(&r, None, &TagEdit::Add("a".into())), Err(StoreError::InCloud)));
        assert_eq!(fs::read(d.path().join(&r.rel_path)).unwrap(), before);
    }

    #[test]
    fn pinning_a_note_without_created_keeps_its_date() {
        // Copied or synced in: born just now, last edited a month ago (`a_copied_note_keeps_its_older_date_through_the_first_write`).
        let (d, s) = store();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(30 * 86400);
        for (rel, src) in [("Inbox/idea.md", "---\ntags: [a]\n---\nx\n"), ("Inbox/plain.md", fixtures::NO_FRONT_MATTER)] {
            let mut r = put(&d, rel, src);
            fs::File::options().write(true).open(d.path().join(&r.rel_path)).unwrap().set_modified(old).unwrap();
            let before = s.read(&r.rel_path).unwrap();
            assert_eq!(before.created.timestamp(), DateTime::<Local>::from(old).timestamp(), "{rel}");
            r.id = before.id;
            assert!(s.set_pin(&r, None, "notrino://tag/a", true).unwrap());
            let after = s.read(&r.rel_path).unwrap();
            assert_eq!((after.id, after.created, after.pins.as_slice()), (before.id, before.created, ["notrino://tag/a".to_string()].as_slice()), "{rel}");
            assert_eq!(after.body, before.body, "{rel}");
        }
    }

    #[test]
    fn create_pinned_makes_a_note_pinned_to_its_pages() {
        let (d, s) = store();
        let pins = ["notrino://tag/sailing".to_string(), "notrino://day/2026-11-05".into()];
        let r = s.create_pinned("About sailing #x", &[], &["Work".into()], &pins, dt(T2)).unwrap();
        assert_eq!(r.rel_path, PathBuf::from("2026/11/2026-11-08/1031-about-sailing.md"));
        let n = s.read(&r.rel_path).unwrap();
        assert_eq!((n.id, n.created, n.pins.as_slice(), n.app_context), (r.id, dt(T2), pins.as_slice(), None));
        assert_eq!(n.tags.iter().map(|t| t.display.as_str()).collect::<Vec<_>>(), ["x", "Work"]);
        assert!(s.is_own_write(&r.rel_path, &content_hash(disk(&d, &r).as_bytes())));
        // The same name again takes the next free one; no text is no note.
        let again = s.create_pinned("About sailing", &[], &[], &pins, dt(T2)).unwrap();
        assert!(again.rel_path.ends_with("1031-about-sailing-2.md"), "{:?}", again.rel_path);
        assert!(matches!(s.create_pinned(" \n", &[], &[], &pins, dt(T2)), Err(StoreError::EmptyNote)));
        // A picture alone makes one: its line is the body.
        let pasted = PictureSource::Pasted { bytes: Arc::new(b"png".to_vec()), ext: "png".into() };
        let p = s.create_pinned(" \n", &[NewAttachment::Picture(pasted)], &[], &pins, dt(T2)).unwrap();
        assert_eq!(p.rel_path, PathBuf::from("2026/11/2026-11-08/1031-screenshot.md"));
        let n = s.read(&p.rel_path).unwrap();
        assert_eq!((n.body.as_str(), n.pins.as_slice()), (format!("![](1031-screenshot.assets/{})", pname(1, b"png", "png")).as_str(), pins.as_slice()));
    }

    #[test]
    fn replace_body_is_own_write() {
        let (d, s) = store();
        let r = s.create("one", &[], None, dt(T)).unwrap();
        let (_n, h) = s.read_for_edit(&r.rel_path).unwrap();
        s.replace_body(&r, &h, "two", &[], dt(T2)).unwrap();
        let hash = content_hash(&fs::read(d.path().join(&r.rel_path)).unwrap());
        assert!(s.is_own_write(&r.rel_path, &hash));
    }
}

#[cfg(test)]
mod guard_tests {
    use super::*;
    use crate::fsutil::is_root_gone;

    const T: &str = "2026-11-08T09:42:13-08:00";

    fn dt(s: &str) -> DateTime<FixedOffset> {
        DateTime::parse_from_rfc3339(s).unwrap()
    }
    fn shot(b: &[u8]) -> NewAttachment {
        NewAttachment::Screenshot { png: std::sync::Arc::new(b.to_vec().into()), captured: dt(T) }
    }
    fn gone<V: std::fmt::Debug>(what: &str, r: Result<V, StoreError>) {
        match r {
            Err(StoreError::Io(e)) => assert!(is_root_gone(&e), "{what}: {e}"),
            other => panic!("{what}: {other:?}"),
        }
    }
    /// A guarded store on `<tempdir>/notes`, with one note that has a screenshot.
    fn guarded() -> (tempfile::TempDir, PathBuf, NoteStore, NoteRef) {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("notes");
        fs::create_dir(&root).unwrap();
        let s = NoteStore::open_guarded(&root).unwrap();
        let r = s.create("before #x", &[shot(b"P1")], None, dt(T)).unwrap();
        (d, root, s, r)
    }

    #[test]
    fn a_renamed_root_is_never_recreated() {
        let (d, root, s, r) = guarded();
        let a = s.read(&r.rel_path).unwrap().attachments[0].clone();
        s.write_ocr(&r.rel_path, &a, "text").unwrap();
        fs::rename(&root, d.path().join("moved")).unwrap();
        gone("create", s.create("after", &[], None, dt(T)));
        gone("create with a shot", s.create("after", &[shot(b"P2")], None, dt(T)));
        gone("append", s.append(&r, "more", &[], dt(T)));
        gone("append to a copy", s.append_to_copy(&r, Ulid::new(), "more", &[], dt(T)));
        gone("replace", s.replace_body_force(&r, "new", &[], dt(T)));
        gone("write_ocr", s.write_ocr(&r.rel_path, &a, "again"));
        gone("note_ocr_failure", s.note_ocr_failure(&r.rel_path, &a));
        assert!(is_root_gone(&s.check_root().unwrap_err()));
        assert!(!root.exists(), "the notes folder is never made again");
    }

    #[test]
    fn set_pin_on_a_folder_that_is_gone_is_refused() {
        let (d, root, s, r) = guarded();
        fs::rename(&root, d.path().join("moved")).unwrap();
        gone("set_pin", s.set_pin(&r, None, "notrino://tag/a", true));
        gone("create_pinned", s.create_pinned("page text", &[], &[], &["notrino://tag/a".into()], dt(T)));
        assert!(!root.exists(), "the notes folder is never made again");
        assert!(!fs::read_to_string(d.path().join("moved").join(&r.rel_path)).unwrap().contains("notrino_pins"));
    }

    #[test]
    fn an_aux_write_is_refused_when_the_folder_is_gone() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("notes");
        fs::create_dir(&root).unwrap();
        let s = NoteStore::open_guarded(&root).unwrap();
        let rel = Path::new("notrino").join("projects").join("a.md");
        fs::rename(&root, d.path().join("moved")).unwrap();
        gone("write_aux", s.write_aux(&rel, "rule"));
        gone("remove_aux", s.remove_aux(&rel));
        assert!(!root.exists(), "the notes folder is never made again");
        assert!(!d.path().join("moved").join("notrino").exists(), "nor a folder in the one moved away");
    }

    #[cfg(unix)]
    #[test]
    fn a_replaced_root_is_refused() {
        let (d, root, s, r) = guarded();
        fs::rename(&root, d.path().join("moved")).unwrap();
        fs::create_dir(&root).unwrap();
        gone("create", s.create("after", &[shot(b"P2")], None, dt(T)));
        gone("append", s.append(&r, "more", &[], dt(T)));
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0, "the new folder stays empty");
    }

    #[test]
    fn an_unguarded_store_checks_nothing() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("notes");
        let s = NoteStore::open(&root).unwrap();
        s.check_root().unwrap();
        s.create("made", &[], None, dt(T)).unwrap();
        assert!(root.is_dir(), "as before: the Tauri app's store makes what it needs");
    }
}
