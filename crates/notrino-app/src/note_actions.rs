//! The browse window's note actions, as they run on the I/O worker: a note's tags added or removed, a tag renamed in
//! every note, and a note deleted with its pictures (into Recently Deleted, or the Trash).

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::SystemTime;

use notrino_core::deleted::{self, Pictures};
use notrino_core::fsutil::is_note_file;
use notrino_core::note::{NoteRef, TagEdit};
use notrino_core::store::StoreError;

use crate::appstate::AppState;
use crate::error::{AppError, Cause, Op};
use crate::health::Area;
use crate::service::{self, NoteRefDto};

/// Adds a tag to `target` or removes one (`edit`), as `service::set_pin_logic` pins it: only its `tags` and the tag
/// words of its text change (`NoteStore::edit_tags`). True when the file changed (then it is indexed); an edit that
/// changes nothing writes nothing. A file the store refuses as another note's is asked about once more as the copy the
/// index lists it as (`service::copy_of`). A note still in the cloud is refused unread (`Cause::Unavailable`).
pub fn edit_tags_logic(st: &AppState, target: &NoteRefDto, edit: &TagEdit) -> Result<bool, AppError> {
    let at = st.store.root().join(&target.rel_path);
    let bad_id = || AppError::new(Op::TagNote, Cause::Other).at(&at).because(format!("bad id: {}", target.id));
    let t = service::to_note_ref(target).ok_or_else(bad_id)?;
    edit_one(st, &t, edit).map_err(|e| AppError::from_store(Op::TagNote, e, Some(&at)))
}

/// `NoteStore::edit_tags` on `t`, asked once more as the copy the index lists it as when the store refuses it as
/// another note's (`service::copy_of`); a note it changed is indexed (`service::index_saved`).
fn edit_one(st: &AppState, t: &NoteRef, edit: &TagEdit) -> Result<bool, StoreError> {
    let changed = match st.store.edit_tags(t, None, edit) {
        Err(StoreError::IdMismatch) => match service::copy_of(st, t) {
            Some(of) => st.store.edit_tags(t, Some(of), edit),
            None => Err(StoreError::IdMismatch),
        },
        r => r,
    }?;
    if changed {
        service::index_saved(st, &t.rel_path);
    }
    Ok(changed)
}

/// How far a run over notes is (`edit_tags_in`: a tag rename, a bulk change), read by the browse window while it runs:
/// `done` of the `total` notes it touches.
#[derive(Debug, Default)]
pub struct RenameProgress {
    pub done: AtomicUsize,
    pub total: AtomicUsize,
}

/// What a tag rename did to the notes: those it `changed`, and those it `skipped` as they couldn't be changed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Renamed {
    pub changed: usize,
    pub skipped: usize,
}

/// What a run over notes did: those it changed, how many couldn't be changed, and the edits it left to make, in order:
/// each one skipped (it couldn't be made) and, when the run stopped, the one it stopped at and every one after. A
/// note with nothing to change, or gone, is neither changed nor left.
#[derive(Clone, Debug, Default)]
pub struct TagRun {
    pub changed: Vec<NoteRef>,
    pub skipped: usize,
    pub left: Vec<(NoteRef, TagEdit)>,
}

/// A run over notes that ended in an error: what it did until then (`T::default()`, nothing, when it never started),
/// and the error.
#[derive(Debug)]
pub struct Stopped<T> {
    pub done: T,
    pub error: AppError,
}

impl<T> Stopped<T> {
    /// What it did, as `f` makes it; the same error.
    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> Stopped<U> {
        Stopped { done: f(self.done), error: self.error }
    }
}

impl<T: Default> From<AppError> for Stopped<T> {
    /// An error before the run started: it did nothing.
    fn from(error: AppError) -> Self {
        Stopped { done: T::default(), error }
    }
}

/// Each note's edit made, one write each (`edit_one`), in order, `progress` counting them (its total set first).
/// Skips and stops exactly as `rename_tag_logic` documents: stopped, it is `Stopped` with what it did until then and
/// the edits left (`TagRun::left`). Errors are `op`'s.
#[allow(clippy::result_large_err)] // one per run over notes, moved once, to its landing
pub fn edit_tags_in(st: &AppState, edits: &[(NoteRef, TagEdit)], op: Op, progress: &RenameProgress) -> Result<TagRun, Stopped<TagRun>> {
    progress.total.store(edits.len(), Ordering::Relaxed);
    let mut out = TagRun::default();
    for (i, (n, edit)) in edits.iter().enumerate() {
        match edit_one(st, n, edit) {
            Ok(true) => out.changed.push(n.clone()),
            Ok(false) | Err(StoreError::TargetMissing) => {}
            // One note that can't be read is skipped; a notes folder that went stops the run.
            Err(StoreError::Io(e)) => {
                if let Err(gone) = st.store.check_root() {
                    log::warn!("{}: stopped at {}: {e}", op.word(), n.rel_path.display());
                    out.left.extend_from_slice(&edits[i..]);
                    return Err(Stopped { done: out, error: AppError::from_io(op, gone, Some(st.store.root())) });
                }
                log::warn!("{}: skipped {}: {e}", op.word(), n.rel_path.display());
                out.skipped += 1;
                out.left.push((n.clone(), edit.clone()));
            }
            Err(
                e @ (StoreError::InCloud
                | StoreError::Conflict
                | StoreError::BadFrontMatter
                | StoreError::IdMismatch
                | StoreError::InvalidPath
                | StoreError::EmptyNote),
            ) => {
                log::warn!("{}: skipped {}: {e}", op.word(), n.rel_path.display());
                out.skipped += 1;
                out.left.push((n.clone(), edit.clone()));
            }
        }
        progress.done.fetch_add(1, Ordering::Relaxed);
    }
    Ok(out)
}

/// Renames the tag `old_key` (a key) and the tags under it to `new` (the name as typed) in every note that has one, and
/// in what points at its page: the pins and `notrino://tag/` links in notes, then the project rules' tags
/// (`projects::rename_tag_in_rules`). The notes are those the index lists for it (`Index::notes_for_tag_rename`), done
/// one by one, each one write as `edit_tags_logic` makes it, with `progress` counting them (`edit_tags_in`). A note
/// that can't be changed is skipped and counted: still in the cloud, overtaken twice while written (`Conflict`), front
/// matter it can't take, refused as another note's again, or a read or write of it failed while the notes folder is
/// still there (`NoteStore::check_root`). A note gone since is neither. A notes folder that went stops the rename
/// there; renaming again finishes it, as a note already renamed has nothing left to change. Errors are
/// `Op::RenameTag`'s.
pub fn rename_tag_logic(st: &AppState, old_key: &str, new: &str, progress: &RenameProgress) -> Result<Renamed, AppError> {
    let notes = st
        .with_index(|ix| ix.notes_for_tag_rename(old_key))
        .map_err(|e| AppError::new(Op::RenameTag, Cause::Other).because(e))?;
    let edit = TagEdit::Rename { old: old_key.to_string(), new: new.to_string() };
    let edits: Vec<(NoteRef, TagEdit)> = notes.into_iter().map(|n| (n, edit.clone())).collect();
    // Stopped partway: renaming again finishes it, as a note already renamed has nothing left to change.
    let run = edit_tags_in(st, &edits, Op::RenameTag, progress).map_err(|s| s.error)?;
    crate::projects::rename_tag_in_rules(st, old_key, new)?;
    Ok(Renamed { changed: run.changed.len(), skipped: run.skipped })
}

/// What a bulk change did: how many notes it changed and skipped, and, for each note it changed, the edit that
/// takes it back.
#[derive(Clone, Debug, Default)]
pub struct BulkDone {
    pub changed: usize,
    pub skipped: usize,
    pub undo: Vec<(NoteRef, TagEdit)>,
}

/// `edit` (`TagEdit::Add` or `TagEdit::Remove`) made in each of `notes` as `Op::BulkTag`.
///
/// For a remove, how each note spells the tag (`Index::tag_spellings`) is read first, before any note is written. Each
/// changed note's Undo is its own: an add's removes the tag's key; a remove's adds the tag back to its front matter as
/// that note spelled it (the key when the index had no spelling). Skips and stops as `edit_tags_in`: stopped, it is
/// `Stopped` with the Undo of the notes it changed until then. A rename is refused before anything is written.
#[allow(clippy::result_large_err)] // one per run over notes, moved once, to its landing
pub fn bulk_tag_logic(st: &AppState, notes: &[NoteRef], edit: &TagEdit, progress: &RenameProgress) -> Result<BulkDone, Stopped<BulkDone>> {
    // A changed note's Undo, made from the note.
    let back: Box<dyn Fn(&NoteRef) -> TagEdit + '_> = match edit {
        TagEdit::Add(name) => {
            let key = name.to_lowercase();
            Box::new(move |_| TagEdit::Remove(key.clone()))
        }
        TagEdit::Remove(key) => {
            let spelled = st
                .with_index(|ix| ix.tag_spellings(notes, key))
                .map_err(|e| AppError::new(Op::BulkTag, Cause::Other).because(e))?;
            Box::new(move |n| TagEdit::Add(spelled.get(&n.id).cloned().unwrap_or_else(|| key.clone())))
        }
        TagEdit::Rename { .. } => {
            return Err(AppError::new(Op::BulkTag, Cause::Other).because("a bulk change adds or removes a tag").into());
        }
    };
    let edits: Vec<(NoteRef, TagEdit)> = notes.iter().map(|n| (n.clone(), edit.clone())).collect();
    let done = |run: TagRun| {
        let undo: Vec<(NoteRef, TagEdit)> = run.changed.iter().map(|n| (n.clone(), back(n))).collect();
        BulkDone { changed: undo.len(), skipped: run.skipped, undo }
    };
    edit_tags_in(st, &edits, Op::BulkTag, progress).map(done).map_err(|s| s.map(done))
}

/// A note file's size and modified time, as a delete saw them when it started (`stamp_of`): from its metadata, never its
/// bytes (reading a note still in the cloud would download it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    pub len: u64,
    pub modified: SystemTime,
}

/// The stamp of the file at `abs`, the link itself for a link (`symlink_metadata`); `None` when it can't be stat'ed.
pub fn stamp_of(abs: &Path) -> Option<Stamp> {
    fs::symlink_metadata(abs).ok().map(|m| stamp(&m))
}

fn stamp(m: &fs::Metadata) -> Stamp {
    Stamp { len: m.len(), modified: m.modified().unwrap_or(SystemTime::UNIX_EPOCH) }
}

/// What a delete's commit did (`trash_note_logic`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trashed {
    /// The note went into Recently Deleted (the Trash at 0 days), with the pictures no other note shows.
    Done,
    /// The note changed since the delete started: it stays, with its pictures.
    Kept,
    /// The note was gone already: nothing was done.
    Gone,
}

/// Commits a delete: the note at `rel` (from the root) and its `<stem>.assets/` pictures go, and the index forgets it
/// (`Index::remove`). Where they go is the `deleted_days` setting's, read now: above 0, into a new entry in Recently
/// Deleted (`deleted::move_in`, renames only: nothing is read or copied); at 0, to the Trash (`Syncer::trash_file`, the
/// Conflicts page's Trash, which deletes where there is none). `Gone` when the file is missing, `Kept` when its stamp
/// isn't `seen` (an edit from the panel, a rename, another device or Obsidian landed since the delete started); neither
/// touches anything. Both are looked at first and again just before the note goes (no note lock holds an edit off
/// meanwhile), and a move or a Trash that finds the note missing is `Gone` too.
///
/// The pictures in the folder that another note shows (`Index::picture_mentions` under the index lock, then
/// `PictureMentions::resolve` on disk after it; asked before anything goes) stay where they are: the folder goes whole
/// when none is kept, else each other file goes and the folder stays. A notes folder that is away, an index that can't
/// say which pictures to keep, or a move or a Trash that refuses the note, is an error, and nothing has changed: a
/// failed move never falls back to the Trash. While the index is filling or rebuilding every picture stays, as while a
/// note downloads. Once the note has gone its delete is done: a picture that won't go is logged and left. Errors are
/// `Op::TrashNote`'s.
pub fn trash_note_logic(st: &AppState, rel: &Path, seen: &Stamp) -> Result<Trashed, AppError> {
    let root = st.store.root();
    let abs = root.join(rel);
    if !(rel.components().all(|c| matches!(c, Component::Normal(_))) && is_note_file(rel)) {
        return Err(AppError::new(Op::TrashNote, Cause::Other).at(&abs).because("not a note's path"));
    }
    let failed = |e: io::Error| AppError::from_io(Op::TrashNote, e, Some(&abs));
    st.store.check_root().map_err(failed)?;
    if let Some(t) = not_as_seen(&abs, seen).map_err(failed)? {
        return Ok(t);
    }
    let stem = rel.file_stem().unwrap_or_default().to_string_lossy();
    let assets = rel.with_file_name(format!("{stem}.assets"));
    let pictures = files_in(root, &assets).map_err(|e| AppError::from_io(Op::TrashNote, e, Some(&root.join(&assets))))?;
    let kept = if pictures.is_empty() {
        HashSet::new()
    } else if st.index_progress.get().is_some() {
        // The launch fill or a rebuild is running: notes with no row yet are invisible to the index, so every picture
        // stays.
        pictures.iter().cloned().collect()
    } else {
        // The index is asked under its lock; the picture lines it gives are resolved on disk after it is let go.
        st.with_index(|ix| ix.picture_mentions(rel, &pictures))
            .map_err(|e| AppError::new(Op::TrashNote, Cause::Other).at(&abs).because(e))?
            .resolve(root)
    };
    #[cfg(any(test, feature = "test-support"))]
    if let Some(f) = BEFORE_TRASH.with(|h| h.borrow_mut().take()) {
        f();
    }
    // Looked at again just before it goes: nothing holds an edit off meanwhile (the panel's, a rename's, another
    // device's).
    if let Some(t) = not_as_seen(&abs, seen).map_err(failed)? {
        return Ok(t);
    }
    let going = pictures_going(root, &assets, &pictures, &kept);
    let to_trash = st.settings.get().deleted_days == 0;
    let r = if to_trash {
        st.syncer.trash_file(&abs)
    } else {
        deleted::move_in(root, &st.hidden, rel, &going, chrono::Utc::now()).map(|_entry| ())
    };
    match r {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Trashed::Gone),
        Err(e) => return Err(failed(e)),
    }
    if to_trash {
        trash_pictures(st, &assets, &going);
    }
    if let Err(e) = st.with_index(|ix| ix.remove(rel)) {
        log::warn!("index remove {}: {e}", rel.display());
        st.health.failed(Area::Index);
    }
    Ok(Trashed::Done)
}

/// What a delete's commit finds at `abs` against the stamp `seen`: `Gone` when the file is missing, `Kept` when its
/// stamp isn't `seen`; `None` when it is as the delete saw it.
fn not_as_seen(abs: &Path, seen: &Stamp) -> io::Result<Option<Trashed>> {
    notrino_core::fsutil::folder_gate(abs);
    match fs::symlink_metadata(abs) {
        Ok(m) if stamp(&m) == *seen => Ok(None),
        Ok(_) => Ok(Some(Trashed::Kept)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Some(Trashed::Gone)),
        Err(e) => Err(e),
    }
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    /// Run once by a delete's commit on this thread once it knows which pictures to keep, before it looks at the note
    /// again (`trash_note_logic`): a test's edit or removal lands in that window.
    static BEFORE_TRASH: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
}

/// Every file in the folder `dir` (from `root`) and the folders in it, from the root, sorted; a link is a file, never
/// followed. None when `dir` is missing or isn't a folder.
fn files_in(root: &Path, dir: &Path) -> io::Result<Vec<PathBuf>> {
    match fs::symlink_metadata(root.join(dir)) {
        Ok(m) if m.is_dir() => {}
        Ok(_) => return Ok(Vec::new()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    }
    let mut out = Vec::new();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(d) = dirs.pop() {
        for e in fs::read_dir(root.join(&d))? {
            let e = e?;
            let rel = d.join(e.file_name());
            if e.file_type()?.is_dir() {
                dirs.push(rel);
            } else {
                out.push(rel);
            }
        }
    }
    out.sort();
    Ok(out)
}

/// Which of the note's pictures go with it: the folder `assets` (from `root`) whole when `kept` is empty and it is a
/// folder, else each of `pictures` that `kept` doesn't hold.
fn pictures_going(root: &Path, assets: &Path, pictures: &[PathBuf], kept: &HashSet<PathBuf>) -> Pictures {
    if !kept.is_empty() {
        Pictures::Files(pictures.iter().filter(|p| !kept.contains(*p)).cloned().collect())
    } else if fs::symlink_metadata(root.join(assets)).is_ok_and(|m| m.is_dir()) {
        Pictures::Folder
    } else {
        Pictures::None
    }
}

/// The pictures `going` (the folder `assets`, from the root, or files in it) to the Trash, once the note is there (at 0
/// days). One the Trash refuses is logged and left.
fn trash_pictures(st: &AppState, assets: &Path, going: &Pictures) {
    let root = st.store.root();
    let gone: Vec<PathBuf> = match going {
        Pictures::None => Vec::new(),
        Pictures::Folder => vec![root.join(assets)],
        Pictures::Files(files) => files.iter().map(|p| root.join(p)).collect(),
    };
    for abs in gone {
        if let Err(e) = st.syncer.trash_file(&abs) {
            log::warn!("left {} out of the Trash: {e}", abs.display());
        }
    }
}

/// Every file waiting in Recently Deleted (`deleted::entries` of `st.hidden`), as its slash path from its entry (the
/// note's from the root), all sorted: the tests' look at what commits moved there.
#[cfg(any(test, feature = "test-support"))]
pub fn waiting(st: &AppState) -> Vec<String> {
    fn walk(dir: &Path, rel: &str, out: &mut Vec<String>) {
        for e in fs::read_dir(dir).unwrap().map(Result::unwrap) {
            let name = e.file_name().to_string_lossy().into_owned();
            let r = if rel.is_empty() { name } else { format!("{rel}/{name}") };
            if e.file_type().unwrap().is_dir() {
                walk(&e.path(), &r, out);
            } else {
                out.push(r);
            }
        }
    }
    let mut out = Vec::new();
    for (entry, _) in deleted::entries(&st.hidden).unwrap() {
        walk(&entry, "", &mut out);
    }
    out.sort();
    out
}

/// Whether the note at `rel` has a sync conflict still to settle, as the Conflicts page shows one: a copy waiting for a
/// choice (`Syncer::has_choice`), or a duplicate it is either file of (`Index::duplicates`). Such a note isn't deleted:
/// syncing would read a copy whose note is gone as a deletion lost to an edit, and bring it back. An index that can't
/// list its duplicates is logged, and counts as none.
pub fn has_open_conflict(st: &AppState, rel: &Path) -> bool {
    if st.syncer.has_choice(rel) {
        return true;
    }
    match st.with_index(|ix| ix.duplicates()) {
        Ok(pairs) => pairs.iter().any(|(copy, note)| copy == rel || note == rel),
        Err(e) => {
            log::warn!("duplicates not listed: {e}");
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::Ordering;
    use std::sync::Arc;

    use notrino_core::note::TagEdit;
    use notrino_core::pages::PageUri;
    use notrino_core::projects::{parse_rule, render_rule, ProjectRule, PROJECTS_DIR};
    use notrino_core::links::from_slash_path;
    use notrino_core::syncer::Syncer;
    use notrino_core::Settings;

    use crate::appstate::AppState;
    use crate::error::Op;
    use crate::service::NoteRefDto;
    use crate::sync::TestHooks;

    /// The app on a temp folder holding `files` (path from the root, text), indexed as the app opens it; the engine's
    /// Trash is `TestHooks`' folder.
    fn state(files: &[(&str, &str)]) -> (tempfile::TempDir, AppState, Arc<TestHooks>) {
        let d = tempfile::tempdir().unwrap();
        for (rel, text) in files {
            put(d.path(), rel, text.as_bytes());
        }
        let mut st = AppState::open(Settings { root: d.path().to_path_buf(), ..Default::default() }).unwrap();
        let hooks = Arc::new(TestHooks::new());
        st.syncer = Arc::new(Syncer::new(st.store.clone(), st.history.clone(), hooks.clone()));
        (d, st, hooks)
    }

    /// Writes `bytes` at `rel` under `root`, making its folders.
    fn put(root: &Path, rel: &str, bytes: &[u8]) {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, bytes).unwrap();
    }

    fn read(d: &tempfile::TempDir, rel: &str) -> String {
        fs::read_to_string(d.path().join(rel)).unwrap()
    }

    /// The note at `rel` as the browse window names it: by the id the index lists it under.
    fn dto(st: &AppState, rel: &str) -> NoteRefDto {
        let id = st.with_index(|ix| ix.id_for_path(Path::new(rel))).unwrap().expect("indexed");
        NoteRefDto { id: id.to_string(), rel_path: rel.into() }
    }

    /// The paths of the notes the index lists with the tag `key` or one under it, sorted.
    fn tagged(st: &AppState, key: &str) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = st.with_index(|ix| ix.notes_tagged(key)).unwrap().into_iter().map(|n| n.rel_path).collect();
        v.sort();
        v
    }

    fn indexed(st: &AppState, rel: &str) -> bool {
        st.with_index(|ix| ix.id_for_path(Path::new(rel))).unwrap().is_some()
    }

    /// The notes at `rels`, in that order, each by the id the index lists it under.
    fn refs(st: &AppState, rels: &[&str]) -> Vec<NoteRef> {
        let id = |rel: &str| st.with_index(|ix| ix.id_for_path(Path::new(rel))).unwrap().expect("indexed");
        rels.iter().map(|rel| NoteRef { id: id(rel), rel_path: rel.into() }).collect()
    }

    /// A bulk change's Undo, each note by its path.
    fn undo_of(done: &BulkDone) -> Vec<(PathBuf, TagEdit)> {
        done.undo.iter().map(|(n, e)| (n.rel_path.clone(), e.clone())).collect()
    }

    /// A tag added to a note lands in its file, and the index lists the note under it at once; adding one it has
    /// writes nothing. A note that is gone is refused in the policy's words.
    #[test]
    fn edit_tags_logic_adds_and_reindexes() {
        let (d, st, _) = state(&[("a.md", "Trip notes\n")]);
        let t = dto(&st, "a.md");
        assert!(tagged(&st, "work").is_empty());
        assert!(edit_tags_logic(&st, &t, &TagEdit::Add("Work".into())).unwrap());
        let text = read(&d, "a.md");
        assert!(text.contains("tags: [Work]") && text.ends_with("Trip notes\n"), "{text}");
        assert_eq!(tagged(&st, "work"), [PathBuf::from("a.md")]);
        let before = fs::read(d.path().join("a.md")).unwrap();
        assert!(!edit_tags_logic(&st, &t, &TagEdit::Add("work".into())).unwrap(), "it has the tag: nothing written");
        assert_eq!(fs::read(d.path().join("a.md")).unwrap(), before);
        fs::remove_file(d.path().join("a.md")).unwrap();
        let e = edit_tags_logic(&st, &t, &TagEdit::Add("home".into())).unwrap_err();
        assert_eq!((e.op, e.message().as_str()), (Op::TagNote, "That note was moved or deleted · tags not changed"));
    }

    /// Every note the rename touches is written once, and counted: tagged inline, under the tag, in front matter only,
    /// and pinned to the tag's page without the tag. None still holds the old tag, and the index has the new one.
    #[test]
    fn rename_tag_logic_rewrites_every_note_and_counts() {
        let (d, st, _) = state(&[
            ("a.md", "Try #hobby here\n"),
            ("b.md", "Then #hobby/soup and more\n"),
            ("c.md", "---\ntags: [hobby]\n---\nfront matter only\n"),
            ("p.md", "---\nnotrino_pins: [notrino://tag/hobby]\n---\npinned, no tag\n"),
            ("other.md", "Nothing #hobbyx here\n"),
        ]);
        let other = fs::read(d.path().join("other.md")).unwrap();
        let progress = RenameProgress::default();
        let r = rename_tag_logic(&st, "hobby", "garden-club", &progress).unwrap();
        assert_eq!(r, Renamed { changed: 4, skipped: 0 });
        assert_eq!((progress.done.load(Ordering::SeqCst), progress.total.load(Ordering::SeqCst)), (4, 4));
        for rel in ["a.md", "b.md", "c.md", "p.md"] {
            let text = read(&d, rel);
            assert!(!text.contains("#hobby") && !text.contains("[hobby]") && !text.contains("tag/hobby"), "{rel}: {text}");
        }
        assert!(read(&d, "a.md").contains("#garden-club here"));
        assert!(read(&d, "b.md").contains("#garden-club/soup"));
        assert!(read(&d, "p.md").contains("notrino://tag/garden-club"));
        assert_eq!(fs::read(d.path().join("other.md")).unwrap(), other, "#hobbyx is another tag");
        assert!(tagged(&st, "hobby").is_empty());
        assert_eq!(tagged(&st, "garden-club"), ["a.md", "b.md", "c.md"].map(PathBuf::from));
        let pinned = st.with_index(|ix| ix.pinned(&PageUri::Tag("garden-club".into()))).unwrap();
        assert_eq!(pinned, [PathBuf::from("p.md")]);
    }

    /// A note still in the cloud is skipped, never read, and counted; once it's here, renaming again finishes it.
    #[test]
    fn rename_tag_logic_skips_and_counts_a_stand_in() {
        let (d, st, _) = state(&[("a.md", "#hobby one\n"), ("b.md", "#hobby two\n")]);
        st.store.set_stand_in_check(Arc::new(|abs: &Path| abs.ends_with("b.md")));
        let progress = RenameProgress::default();
        assert_eq!(rename_tag_logic(&st, "hobby", "art", &progress).unwrap(), Renamed { changed: 1, skipped: 1 });
        assert_eq!((progress.done.load(Ordering::SeqCst), progress.total.load(Ordering::SeqCst)), (2, 2));
        assert!(read(&d, "a.md").ends_with("\n#art one\n"), "{}", read(&d, "a.md"));
        assert_eq!(read(&d, "b.md"), "#hobby two\n", "never written");
        st.store.set_stand_in_check(Arc::new(|_: &Path| false));
        let again = RenameProgress::default();
        assert_eq!(rename_tag_logic(&st, "hobby", "art", &again).unwrap(), Renamed { changed: 1, skipped: 0 });
        assert!(read(&d, "b.md").ends_with("\n#art two\n"), "{}", read(&d, "b.md"));
    }

    /// Final review: a note that can't be read is skipped and counted, never the end of the rename: the notes after it
    /// are renamed, and so is a project's tag.
    #[cfg(unix)]
    #[test]
    fn rename_tag_logic_skips_an_unreadable_note() {
        use std::os::unix::fs::PermissionsExt;
        /// Gives the note its permissions back, also when the test fails (else the temp folder can't be removed).
        struct Readable(PathBuf);
        impl Drop for Readable {
            fn drop(&mut self) {
                let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o644));
            }
        }
        let (d, st, _) = state(&[("a.md", "#hobby one\n"), ("b.md", "#hobby two\n"), ("c.md", "#hobby three\n")]);
        let rule = ProjectRule {
            slug: "p".into(),
            name: "p".into(),
            matches: "p".into(),
            bundles: vec![],
            tag: Some("hobby".into()),
        };
        let p = from_slash_path(PROJECTS_DIR).join("p.md");
        put(d.path(), p.to_str().unwrap(), render_rule(&rule).as_bytes());
        crate::projects::reload(&st);
        let b = d.path().join("b.md");
        let _guard = Readable(b.clone());
        fs::set_permissions(&b, fs::Permissions::from_mode(0o000)).unwrap();
        let progress = RenameProgress::default();
        assert_eq!(rename_tag_logic(&st, "hobby", "art", &progress).unwrap(), Renamed { changed: 2, skipped: 1 });
        assert_eq!(progress.done.load(Ordering::SeqCst), 3);
        assert!(read(&d, "a.md").ends_with("#art one\n") && read(&d, "c.md").ends_with("#art three\n"));
        let renamed = parse_rule(&fs::read_to_string(d.path().join(&p)).unwrap(), "p").unwrap();
        assert_eq!(renamed.tag.as_deref(), Some("art"), "the rule moved too");
        fs::set_permissions(&b, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(read(&d, "b.md"), "#hobby two\n", "never written");
    }

    /// A project's tag moves with the rename, written as typed; another project's rule file is left byte for byte,
    /// and the set is read again.
    #[test]
    fn rename_tag_logic_moves_a_project_rule_tag() {
        let (d, st, _) = state(&[("a.md", "#hobby\n")]);
        let rule = |slug: &str, tag: &str| ProjectRule {
            slug: slug.into(),
            name: slug.into(),
            matches: slug.into(),
            bundles: vec![],
            tag: Some(tag.into()),
        };
        let dir = from_slash_path(PROJECTS_DIR);
        let (p, q) = (dir.join("p.md"), dir.join("q.md"));
        put(d.path(), p.to_str().unwrap(), render_rule(&rule("p", "hobby")).as_bytes());
        put(d.path(), q.to_str().unwrap(), render_rule(&rule("q", "other")).as_bytes());
        let q_before = fs::read(d.path().join(&q)).unwrap();
        crate::projects::reload(&st);
        let r = rename_tag_logic(&st, "hobby", "Garden-Club", &RenameProgress::default()).unwrap();
        assert_eq!(r, Renamed { changed: 1, skipped: 0 });
        let renamed = parse_rule(&fs::read_to_string(d.path().join(&p)).unwrap(), "p").unwrap();
        assert_eq!(renamed.tag.map(|t| t.to_lowercase()).as_deref(), Some("garden-club"));
        assert_eq!(fs::read(d.path().join(&q)).unwrap(), q_before);
        let tags: Vec<Option<String>> = crate::projects::current(&st).rules.iter().map(|r| r.tag.clone()).collect();
        assert_eq!(tags, [Some("Garden-Club".to_string()), Some("other".to_string())], "read again");
        assert_eq!(crate::projects::rename_tag_in_rules(&st, "hobby", "x").unwrap(), 0, "nothing left to rename");
    }

    #[test]
    fn edit_tags_in_makes_each_notes_own_edit() {
        let (d, st, _) = state(&[("a.md", "one\n"), ("b.md", "two\n")]);
        let n = refs(&st, &["a.md", "b.md"]);
        let edits = vec![(n[0].clone(), TagEdit::Add("Alpha".into())), (n[1].clone(), TagEdit::Add("beta".into()))];
        let p = RenameProgress::default();
        let run = edit_tags_in(&st, &edits, Op::BulkTag, &p).unwrap();
        assert_eq!((run.changed.len(), run.skipped), (2, 0));
        assert_eq!((p.done.load(Ordering::SeqCst), p.total.load(Ordering::SeqCst)), (2, 2));
        assert!(read(&d, "a.md").contains("Alpha") && !read(&d, "a.md").contains("beta"));
        assert!(read(&d, "b.md").contains("beta") && !read(&d, "b.md").contains("Alpha"));
    }

    /// Review Focus 5: `b` has the tag in another case, `c` is still in the cloud.
    #[test]
    fn a_bulk_add_lists_what_it_changed_and_its_undo_leaves_a_tag_a_note_had() {
        let (d, st, _) = state(&[("a.md", "one\n"), ("b.md", "two #Work\n"), ("c.md", "three\n"), ("other.md", "not listed\n")]);
        st.store.set_stand_in_check(Arc::new(|abs: &Path| abs.ends_with("c.md")));
        let p = RenameProgress::default();
        let done = bulk_tag_logic(&st, &refs(&st, &["a.md", "b.md", "c.md"]), &TagEdit::Add("work".into()), &p).unwrap();
        assert_eq!((done.changed, done.skipped), (1, 1), "b has it; c is in the cloud");
        assert_eq!((p.done.load(Ordering::SeqCst), p.total.load(Ordering::SeqCst)), (3, 3));
        assert_eq!((read(&d, "b.md"), read(&d, "c.md"), read(&d, "other.md")), ("two #Work\n".into(), "three\n".into(), "not listed\n".into()));
        assert_eq!(tagged(&st, "work"), ["a.md", "b.md"].map(PathBuf::from));
        assert_eq!(undo_of(&done), [(PathBuf::from("a.md"), TagEdit::Remove("work".into()))], "only the note it changed");
        let undo = edit_tags_in(&st, &done.undo, Op::BulkTag, &RenameProgress::default()).unwrap();
        assert_eq!((undo.changed.len(), undo.skipped), (1, 0));
        assert_eq!(tagged(&st, "work"), [PathBuf::from("b.md")]);
        assert_eq!(read(&d, "b.md"), "two #Work\n");
    }

    #[test]
    fn a_bulk_remove_takes_the_exact_tag_and_its_undo_writes_each_notes_spelling() {
        let (d, st, _) = state(&[("a.md", "x #Work\n"), ("b.md", "y #work/q3\n"), ("c.md", "---\ntags: [work]\n---\nz\n")]);
        let done = bulk_tag_logic(&st, &refs(&st, &["a.md", "b.md", "c.md"]), &TagEdit::Remove("work".into()), &RenameProgress::default()).unwrap();
        assert_eq!((done.changed, done.skipped), (2, 0));
        assert!(read(&d, "a.md").ends_with("x Work\n") && read(&d, "b.md") == "y #work/q3\n", "tags under it stay");
        assert_eq!(tagged(&st, "work"), [PathBuf::from("b.md")]);
        let (a, c) = (PathBuf::from("a.md"), PathBuf::from("c.md"));
        assert_eq!(undo_of(&done), [(a, TagEdit::Add("Work".into())), (c, TagEdit::Add("work".into()))], "as each note spelled it");
        edit_tags_in(&st, &done.undo, Op::BulkTag, &RenameProgress::default()).unwrap();
        let text = read(&d, "a.md");
        let front = text.split("---\n").nth(1).unwrap_or_default();
        assert!(front.contains("Work") && text.ends_with("x Work\n"), "`Work` back in its front matter, not in its text: {text}");
        assert_eq!(tagged(&st, "work"), ["a.md", "b.md", "c.md"].map(PathBuf::from));
    }

    /// The notes folder `root` renamed to `away` while it is held, put back as this drops (also when the test fails).
    #[cfg(unix)]
    struct Away {
        root: PathBuf,
        away: PathBuf,
    }

    #[cfg(unix)]
    impl Away {
        fn new(root: &Path) -> Away {
            let away = root.with_file_name(format!("{}-away", root.file_name().unwrap().to_string_lossy()));
            Away { root: root.to_path_buf(), away }
        }

        /// The folder goes away as a run asks whether `rel` is still in the cloud; `cloud` (by path) is.
        fn at(&self, st: &AppState, rel: &'static str, cloud: &'static [&'static str]) {
            let (root, away) = (self.root.clone(), self.away.clone());
            st.store.set_stand_in_check(Arc::new(move |abs: &Path| {
                if abs.ends_with(rel) {
                    fs::rename(&root, &away).unwrap();
                }
                cloud.iter().any(|c| abs.ends_with(c))
            }));
        }
    }

    #[cfg(unix)]
    impl Drop for Away {
        fn drop(&mut self) {
            if self.away.exists() {
                let _ = fs::rename(&self.away, &self.root);
            }
        }
    }

    /// Final review: a run the notes folder leaves partway gives back what it did and the edits left to make (the one
    /// it skipped, the one it stopped at, and every one after), with the folder's error.
    #[cfg(unix)]
    #[test]
    fn edit_tags_in_stopped_partway_gives_back_the_run_and_the_edits_left() {
        let (d, st, _) = state(&[("a.md", "one\n"), ("b.md", "two\n"), ("c.md", "three\n"), ("d.md", "four\n")]);
        let n = refs(&st, &["a.md", "b.md", "c.md", "d.md"]);
        let edits: Vec<(NoteRef, TagEdit)> = n.iter().map(|n| (n.clone(), TagEdit::Add("work".into()))).collect();
        let away = Away::new(d.path());
        away.at(&st, "c.md", &["b.md"]);
        let p = RenameProgress::default();
        let s = edit_tags_in(&st, &edits, Op::UndoBulkTag, &p).unwrap_err();
        drop(away);
        assert_eq!((s.error.op, s.error.cause), (Op::UndoBulkTag, Cause::Unavailable));
        let paths = |v: &[(NoteRef, TagEdit)]| v.iter().map(|(n, e)| (n.rel_path.clone(), e.clone())).collect::<Vec<_>>();
        assert_eq!(s.done.changed.iter().map(|n| n.rel_path.clone()).collect::<Vec<_>>(), [PathBuf::from("a.md")]);
        assert_eq!(s.done.skipped, 1);
        assert_eq!(paths(&s.done.left), paths(&edits[1..]), "b skipped; c, where it stopped; d");
        assert_eq!(p.done.load(Ordering::SeqCst), 2);
        assert!(read(&d, "a.md").contains("work") && !read(&d, "c.md").contains("work") && !read(&d, "d.md").contains("work"));
    }

    /// Final review: a bulk change the notes folder leaves partway keeps the Undo of the notes it changed.
    #[cfg(unix)]
    #[test]
    fn a_bulk_change_stopped_partway_keeps_the_undo_of_what_it_changed() {
        let (d, st, _) = state(&[("a.md", "one\n"), ("b.md", "two\n"), ("c.md", "three\n")]);
        let away = Away::new(d.path());
        away.at(&st, "b.md", &[]);
        let p = RenameProgress::default();
        let s = bulk_tag_logic(&st, &refs(&st, &["a.md", "b.md", "c.md"]), &TagEdit::Add("Work".into()), &p).unwrap_err();
        drop(away);
        assert_eq!((s.error.op, s.error.message().as_str()), (Op::BulkTag, "Notes folder isn't available · tag again when it's back"));
        assert_eq!((s.done.changed, s.done.skipped), (1, 0));
        assert_eq!(undo_of(&s.done), [(PathBuf::from("a.md"), TagEdit::Remove("work".into()))]);
        assert!(read(&d, "a.md").contains("Work") && !read(&d, "b.md").contains("Work") && !read(&d, "c.md").contains("Work"));
    }

    /// A rename the notes folder leaves partway is its error, as before: renaming again finishes it.
    #[cfg(unix)]
    #[test]
    fn rename_tag_logic_stopped_partway_is_its_error() {
        let (d, st, _) = state(&[("a.md", "#hobby one\n"), ("b.md", "#hobby two\n"), ("c.md", "#hobby three\n")]);
        let away = Away::new(d.path());
        away.at(&st, "b.md", &[]);
        let e = rename_tag_logic(&st, "hobby", "art", &RenameProgress::default()).unwrap_err();
        drop(away);
        st.store.set_stand_in_check(Arc::new(|_: &Path| false));
        assert_eq!(e.message(), "Notes folder isn't available · rename again when it's back");
        assert_eq!(rename_tag_logic(&st, "hobby", "art", &RenameProgress::default()).unwrap(), Renamed { changed: 2, skipped: 0 });
    }

    /// The note's pictures, from the root: `2026/11/a.md` with `x.png` and `y.png` in its `.assets` folder.
    const A: &str = "2026/11/a.md";
    const A_TEXT: &str = "Trip notes\n\n![](a.assets/x.png)\n\n![](a.assets/y.png)\n";
    const X: &str = "2026/11/a.assets/x.png";
    const Y: &str = "2026/11/a.assets/y.png";

    /// `A` with its pictures, `files` beside them.
    fn trip(files: &[(&str, &str)]) -> (tempfile::TempDir, AppState, Arc<TestHooks>) {
        let mut all = vec![(A, A_TEXT), (X, "png x"), (Y, "png y")];
        all.extend_from_slice(files);
        state(&all)
    }

    fn seen(d: &tempfile::TempDir, rel: &str) -> Stamp {
        stamp_of(&d.path().join(rel)).expect("a stamp")
    }

    /// `st` with `deleted_days` at `days`.
    fn keep_deleted_for(st: &AppState, days: u32) {
        st.set_settings(Settings { deleted_days: days, ..st.settings.get() });
    }

    /// The default 30 days: the note moves into one new entry in Recently Deleted, at its path from the root, with its
    /// `.assets` folder whole beside it. Nothing goes to the Trash, and the index forgets the note.
    #[test]
    fn the_commit_moves_the_note_into_recently_deleted() {
        let (d, st, hooks) = trip(&[("2026/11/b.md", "another note\n")]);
        assert_eq!(st.settings.get().deleted_days, 30);
        let seen = seen(&d, A);
        assert_eq!(trash_note_logic(&st, Path::new(A), &seen).unwrap(), Trashed::Done);
        assert_eq!(waiting(&st), [X, Y, A]);
        let entries = deleted::entries(&st.hidden).unwrap();
        assert_eq!(entries.len(), 1, "one entry: {entries:?}");
        assert_eq!(fs::read_to_string(entries[0].0.join(A)).unwrap(), A_TEXT);
        assert_eq!(fs::read_to_string(entries[0].0.join(X)).unwrap(), "png x");
        assert!(hooks.in_trash().is_empty(), "never Finder's Trash");
        assert!(!d.path().join(A).exists() && !d.path().join("2026/11/a.assets").exists());
        assert!(!indexed(&st, A), "the index row is gone");
        assert!(indexed(&st, "2026/11/b.md"));
    }

    /// A picture another note shows stays where it is, in the `.assets` folder; the rest move with the note.
    #[test]
    fn the_commit_keeps_pictures_another_note_shows() {
        let (d, st, hooks) = trip(&[("2026/11/b.md", "Mine too\n\n![](a.assets/x.png)\n")]);
        let seen = seen(&d, A);
        assert_eq!(trash_note_logic(&st, Path::new(A), &seen).unwrap(), Trashed::Done);
        assert_eq!(waiting(&st), [Y, A]);
        assert_eq!(fs::read_to_string(d.path().join(X)).unwrap(), "png x", "kept");
        assert!(!d.path().join(Y).exists());
        assert!(hooks.in_trash().is_empty());
        assert!(!indexed(&st, A));
    }

    /// At 0 days the note goes to the Trash as before, then its `.assets` folder whole; Recently Deleted has no entry.
    #[test]
    fn with_zero_days_the_commit_goes_to_the_trash() {
        let (d, st, hooks) = trip(&[("2026/11/b.md", "another note\n")]);
        keep_deleted_for(&st, 0);
        let seen = seen(&d, A);
        assert_eq!(trash_note_logic(&st, Path::new(A), &seen).unwrap(), Trashed::Done);
        assert_eq!(hooks.in_trash(), ["a.md", "a.assets"]);
        assert!(deleted::entries(&st.hidden).unwrap().is_empty(), "no entry");
        assert!(!d.path().join(A).exists() && !d.path().join("2026/11/a.assets").exists());
        assert!(!indexed(&st, A), "the index row is gone");
        assert!(indexed(&st, "2026/11/b.md"));
    }

    /// At 0 days a picture another note shows stays where it is, in the `.assets` folder; the rest go to the Trash, one
    /// by one.
    #[test]
    fn with_zero_days_a_picture_another_note_shows_stays() {
        let (d, st, hooks) = trip(&[("2026/11/b.md", "Mine too\n\n![](a.assets/x.png)\n")]);
        keep_deleted_for(&st, 0);
        let seen = seen(&d, A);
        assert_eq!(trash_note_logic(&st, Path::new(A), &seen).unwrap(), Trashed::Done);
        assert_eq!(hooks.in_trash(), ["a.md", "y.png"]);
        assert_eq!(fs::read_to_string(d.path().join(X)).unwrap(), "png x", "kept");
        assert!(!d.path().join(Y).exists());
        assert!(!indexed(&st, A));
    }

    /// The index is asked under its lock which pictures other notes mention; their picture lines are resolved on disk
    /// after the lock is let go (`PictureMentions::resolve`).
    #[test]
    fn the_delete_resolves_pictures_with_the_index_lock_free() {
        let (d, st, _) = trip(&[("2026/11/b.md", "Mine too\n\n![](a.assets/x.png)\n")]);
        let st = Arc::new(st);
        let free = std::rc::Rc::new(std::cell::Cell::new(None));
        let (in_hook, seen_free) = (st.clone(), free.clone());
        let hook = move || seen_free.set(Some(in_hook.index_lock().try_lock().is_ok()));
        notrino_core::index::WHILE_RESOLVING.with(|h| *h.borrow_mut() = Some(Box::new(hook)));
        let seen = seen(&d, A);
        assert_eq!(trash_note_logic(&st, Path::new(A), &seen).unwrap(), Trashed::Done);
        assert_eq!(free.get(), Some(true), "the resolve ran with the index lock free");
        assert_eq!(fs::read_to_string(d.path().join(X)).unwrap(), "png x", "kept");
        assert_eq!(waiting(&st), [Y, A]);
    }

    /// A move into Recently Deleted that fails (its folder can't be made: a file holds its name) leaves the note and
    /// its pictures where they are, with `Op::TrashNote`'s error; it never falls back to the Trash.
    #[test]
    fn a_failed_move_leaves_the_note_where_it_is() {
        let (d, st, hooks) = trip(&[]);
        fs::create_dir_all(&st.hidden).unwrap();
        fs::write(deleted::trash_dir(&st.hidden), "a file").unwrap();
        let seen = seen(&d, A);
        let e = trash_note_logic(&st, Path::new(A), &seen).unwrap_err();
        assert_eq!(e.op, Op::TrashNote);
        assert_eq!(read(&d, A), A_TEXT);
        assert!(d.path().join(X).exists() && d.path().join(Y).exists(), "its pictures stay");
        assert!(hooks.in_trash().is_empty(), "no fallback to the Trash");
        assert!(indexed(&st, A));
    }

    /// Obsidian's Trash, `<root>/.trash`, is never touched by a commit.
    #[test]
    fn obsidians_trash_is_left_alone() {
        let (d, st, _) = trip(&[(".trash/x.md", "Obsidian's\n")]);
        let seen = seen(&d, A);
        assert_eq!(trash_note_logic(&st, Path::new(A), &seen).unwrap(), Trashed::Done);
        let in_it: Vec<_> = fs::read_dir(d.path().join(".trash")).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(in_it, ["x.md"]);
        assert_eq!(read(&d, ".trash/x.md"), "Obsidian's\n");
        assert_eq!(waiting(&st), [X, Y, A]);
    }

    /// While another note is still downloading its text can't be looked in: the pictures all stay, the note goes.
    #[test]
    fn trash_note_logic_leaves_the_pictures_while_a_note_is_downloading() {
        let (d, st, _) = trip(&[]);
        let meta = notrino_core::dates::FileMeta::from(chrono::DateTime::parse_from_rfc3339("2026-11-08T12:00:00-08:00").unwrap());
        let stand_in = notrino_core::note::stand_in_note(Path::new("2026/11/b.md"), meta);
        st.with_index(|ix| ix.upsert_pending(&stand_in, "", 0)).unwrap();
        let seen = seen(&d, A);
        assert_eq!(trash_note_logic(&st, Path::new(A), &seen).unwrap(), Trashed::Done);
        assert_eq!(waiting(&st), [A]);
        assert!(d.path().join(X).exists() && d.path().join(Y).exists(), "pictures kept");
        assert!(!indexed(&st, A));
    }

    /// While the index is still filling or rebuilding, notes with no row yet can't be looked in: the pictures all stay.
    #[test]
    fn trash_note_logic_leaves_the_pictures_while_the_index_is_filling() {
        let (d, st, _) = trip(&[]);
        st.index_progress.set(Some((0, 0)));
        let seen = seen(&d, A);
        assert_eq!(trash_note_logic(&st, Path::new(A), &seen).unwrap(), Trashed::Done);
        assert_eq!(waiting(&st), [A]);
        assert!(d.path().join(X).exists() && d.path().join(Y).exists(), "pictures kept");
    }

    /// A note whose size or time changed since the delete started (an edit from elsewhere) is kept, with its pictures.
    #[test]
    fn trash_note_logic_keeps_a_changed_note() {
        let (d, st, _) = trip(&[]);
        let seen = seen(&d, A);
        fs::write(d.path().join(A), "Trip notes, edited on another Mac\n").unwrap();
        assert_eq!(trash_note_logic(&st, Path::new(A), &seen).unwrap(), Trashed::Kept);
        assert!(waiting(&st).is_empty());
        assert!(d.path().join(A).exists() && d.path().join(X).exists() && d.path().join(Y).exists());
        assert!(indexed(&st, A));
    }

    /// Final review: an edit that lands while the commit asks which pictures to keep (no note lock holds it off) is
    /// seen just before the move: the note is kept, with its pictures.
    #[test]
    fn trash_note_logic_keeps_a_note_changed_during_the_commit() {
        let (d, st, _) = trip(&[]);
        let seen = seen(&d, A);
        let abs = d.path().join(A);
        let edit = move || fs::write(&abs, "Trip notes, edited\n").unwrap();
        BEFORE_TRASH.with(|h| *h.borrow_mut() = Some(Box::new(edit)));
        assert_eq!(trash_note_logic(&st, Path::new(A), &seen).unwrap(), Trashed::Kept);
        assert!(waiting(&st).is_empty());
        assert_eq!(read(&d, A), "Trip notes, edited\n");
        assert!(d.path().join(X).exists() && d.path().join(Y).exists());
        assert!(indexed(&st, A));
    }

    /// A note removed while the commit asks which pictures to keep is gone: nothing moves, and no entry is made.
    #[test]
    fn trash_note_logic_on_a_note_removed_during_the_commit_is_gone() {
        let (d, st, _) = trip(&[]);
        let seen = seen(&d, A);
        let abs = d.path().join(A);
        BEFORE_TRASH.with(|h| *h.borrow_mut() = Some(Box::new(move || fs::remove_file(&abs).unwrap())));
        assert_eq!(trash_note_logic(&st, Path::new(A), &seen).unwrap(), Trashed::Gone);
        assert!(deleted::entries(&st.hidden).unwrap().is_empty(), "no entry");
        assert!(d.path().join(X).exists() && d.path().join(Y).exists());
    }

    /// At 0 days, a Trash that finds the note gone (another device removed it just before) is done too, its pictures
    /// left.
    #[test]
    fn trash_note_logic_on_a_note_the_trash_finds_gone_is_gone() {
        /// The note goes just as the Trash is asked for it.
        struct GoneFirst;
        impl notrino_core::syncer::SyncHooks for GoneFirst {
            fn trash(&self, abs: &Path) -> io::Result<()> {
                fs::remove_file(abs)?;
                Err(io::ErrorKind::NotFound.into())
            }
        }
        let (d, mut st, _) = trip(&[]);
        keep_deleted_for(&st, 0);
        st.syncer = Arc::new(Syncer::new(st.store.clone(), st.history.clone(), Arc::new(GoneFirst)));
        let seen = seen(&d, A);
        assert_eq!(trash_note_logic(&st, Path::new(A), &seen).unwrap(), Trashed::Gone);
        assert!(!d.path().join(A).exists());
        assert!(d.path().join(X).exists() && d.path().join(Y).exists(), "its pictures stay");
    }

    /// A note already gone is done: nothing moves, not even its pictures.
    #[test]
    fn trash_note_logic_on_a_missing_note_is_gone() {
        let (d, st, hooks) = trip(&[]);
        let seen = seen(&d, A);
        fs::remove_file(d.path().join(A)).unwrap();
        assert_eq!(stamp_of(&d.path().join(A)), None);
        assert_eq!(trash_note_logic(&st, Path::new(A), &seen).unwrap(), Trashed::Gone);
        assert!(waiting(&st).is_empty() && hooks.in_trash().is_empty());
        assert!(d.path().join(X).exists());
    }

    /// A note with a copy waiting for a choice, and both files of a same-id duplicate, have an open conflict; a note
    /// with neither has none.
    #[test]
    fn has_open_conflict_sees_a_copy_and_a_duplicate() {
        let id = ulid::Ulid::new();
        let same = format!("---\nid: {id}\n---\nsame\n");
        let (_d, st, _) = state(&[("n.md", "Trip notes\nday one\n"), ("d.md", &same), ("d copy.md", &same), ("plain.md", "plain\n")]);
        assert!(!has_open_conflict(&st, Path::new("n.md")));
        crate::sync::leave_a_choice(&st, Path::new("n.md"), "one");
        assert!(has_open_conflict(&st, Path::new("n.md")), "a copy waits for a choice");
        assert!(has_open_conflict(&st, Path::new("d.md")), "the duplicate's note");
        assert!(has_open_conflict(&st, Path::new("d copy.md")), "the duplicate");
        assert!(!has_open_conflict(&st, Path::new("plain.md")));
    }
}
