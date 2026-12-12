//! Recently Deleted as browse lists it: the notes waiting in `<hidden>/trash/` (`notrino_core::deleted`), newest first,
//! each with its name, the day it's from, its text while it's on this computer, and the days it has left by the
//! `deleted_days` setting. Read on the loader's thread. A note still in the cloud (`NoteStore::is_stand_in`) is never
//! read: it's named by its file's stem, and has no text. Restore puts a note back in the notes folder
//! (`restore_logic`); Delete Now (`delete_now_logic`), Empty (`empty_logic`) and the clear-out of what's past its days
//! (`clear_out`) send entry folders to the Trash, by renames through the sync engine's hooks: nothing is read.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Local, NaiveDate, Utc};
use notrino_core::dates::{path_date, FileMeta};
use notrino_core::deleted::{self, RestoreError, Restored, Waiting};
use notrino_core::note::parse_note_lenient;
use notrino_core::reconcile::{self, Scope};
use notrino_core::store::StoreError;

use crate::appstate::AppState;
use crate::error::{AppError, Cause, Op};
use crate::fetch::Why;
use crate::health::Area;
use crate::{service, trash_wait};

/// A note waiting in Recently Deleted, as the page lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeletedItem {
    pub waiting: Waiting,
    /// Its first line (`trash_wait::full_name`), or its file's stem while it's still in the cloud.
    pub name: String,
    /// The day it's from: the day its path names, else its file's modified date.
    pub from_day: Option<NaiveDate>,
    /// The whole file, when it's on this computer.
    pub text: Option<String>,
    /// The days it has left (`deleted::days_left`): 0 on its last day.
    pub days_left: u32,
}

impl DeletedItem {
    /// Where the note waits, as a path from the notes folder's root (`<hidden>/trash/<entry>/<rel>`): what the fetch
    /// worker is asked for while it's still in the cloud.
    pub fn from_root(&self, root: &Path) -> Option<PathBuf> {
        Some(self.waiting.entry.strip_prefix(root).ok()?.join(&self.waiting.rel))
    }
}

/// Every note waiting in Recently Deleted (`deleted::list`), newest first, with the days it has left at `now` by the
/// `deleted_days` setting. A folder that can't be listed fails the page; a note that can't be read is listed by its
/// file's stem, with no text (logged).
pub fn load(st: &AppState, now: DateTime<Utc>) -> Result<Vec<DeletedItem>, AppError> {
    load_with(st, now, &|p: &Path| fs::read(p))
}

/// `load`, each note's file read with `read`.
fn load_with(st: &AppState, now: DateTime<Utc>, read: &dyn Fn(&Path) -> io::Result<Vec<u8>>) -> Result<Vec<DeletedItem>, AppError> {
    let days = st.settings.get().deleted_days;
    let waiting = deleted::list(&st.hidden)
        .map_err(|e| AppError::from_io(Op::BrowsePage, e, Some(&deleted::trash_dir(&st.hidden))))?;
    Ok(waiting.into_iter().map(|w| item(st, w, now, days, read)).collect())
}

/// One waiting note as the page lists it. Its file is stat'ed; it's read (`read`) only when it isn't a stand-in.
fn item(st: &AppState, w: Waiting, now: DateTime<Utc>, days: u32, read: &dyn Fn(&Path) -> io::Result<Vec<u8>>) -> DeletedItem {
    let abs = w.entry.join(&w.rel);
    let modified = fs::metadata(&abs).and_then(|m| m.modified()).ok().map(DateTime::<Local>::from);
    let text = if st.store.is_stand_in(&abs) {
        None
    } else {
        read(&abs)
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .map_err(|e| log::warn!("{} in Recently Deleted couldn't be read: {e}", w.rel.display()))
            .ok()
    };
    let first = text.as_deref().map(|t| {
        let at = modified.unwrap_or_else(Local::now).fixed_offset();
        parse_note_lenient(&w.rel, t, FileMeta::from(at)).first_line
    });
    DeletedItem {
        name: trash_wait::full_name(first.as_deref(), &w.rel),
        from_day: path_day(&w.rel).or(modified.map(|t| t.date_naive())),
        text,
        days_left: deleted::days_left(w.deleted_at, now, days),
        waiting: w,
    }
}

/// The day a note's path names: its day folder's (`YYYY/MM/YYYY-MM-DD/`, any `YYYY-MM-DD` in it: `dates::path_date`),
/// else a `YYYY/MM/DD/` folder it starts with.
fn path_day(rel: &Path) -> Option<NaiveDate> {
    path_date(rel).or_else(|| {
        let parts: Vec<&str> = rel.iter().map(|c| c.to_str()).collect::<Option<_>>()?;
        let [y, m, d, _, ..] = parts[..] else { return None };
        let digits = |s: &str, n: usize| s.len() == n && s.bytes().all(|b| b.is_ascii_digit());
        if !(digits(y, 4) && digits(m, 2) && digits(d, 2)) {
            return None;
        }
        NaiveDate::from_ymd_opt(y.parse().ok()?, m.parse().ok()?, d.parse().ok()?)
    })
}

/// How many notes wait in Recently Deleted (the sidebar's count): none when its folder can't be listed (logged).
/// Listings alone: no note is read.
pub fn count(st: &AppState) -> u32 {
    match deleted::list(&st.hidden) {
        Ok(waiting) => u32::try_from(waiting.len()).unwrap_or(u32::MAX),
        Err(e) => {
            log::warn!("Recently Deleted couldn't be counted: {e}");
            0
        }
    }
}

/// Restore: the waiting note `w` goes back in the notes folder (`deleted::restore`, renames only: a note still in the
/// cloud is never read), now. A note back at its path or under a free name is indexed: one that's here is read
/// (`service::index_saved`); a stand-in is listed from its name and dates, `downloading`, and the fetch worker asked
/// for it (`Why::Index`). A copy held beside the same note goes to the sync worker, which runs and lists it on the
/// Conflicts page. Errors are `Op::Restore`'s: an entry or note that's gone is `Gone`; a note still in the cloud whose
/// path is taken is `StoreError::InCloud` (`AppError::in_cloud`); a notes folder that's away fails before anything
/// moves.
pub fn restore_logic(st: &AppState, w: &Waiting) -> Result<Restored, AppError> {
    let root = st.store.root();
    let abs = w.entry.join(&w.rel);
    st.store.check_root().map_err(|e| AppError::from_io(Op::Restore, e, Some(root)))?;
    let in_cloud = |p: &Path| st.store.is_stand_in(p);
    let r = deleted::restore(root, w, Local::now().fixed_offset(), &in_cloud).map_err(|e| match e {
        RestoreError::Gone => AppError::new(Op::Restore, Cause::Gone).at(&abs),
        RestoreError::InCloud => AppError::from_store(Op::Restore, StoreError::InCloud, Some(&abs)),
        RestoreError::Io(e) => AppError::from_io(Op::Restore, e, Some(&abs)),
    })?;
    match &r {
        Restored::Back(rel) | Restored::Renamed(rel) => index_restored(st, rel),
        Restored::Held(held) => {
            if let Some(sync) = st.sync_jobs.get() {
                sync.found(crate::sync::found_in(st, std::slice::from_ref(held)));
            }
        }
    }
    Ok(r)
}

/// The note restored at `rel`, indexed: read when it's here (`service::index_saved`); a stand-in never is, and is
/// listed `downloading` (`reconcile`, `Scope::Paths`) while the fetch worker is asked for it.
fn index_restored(st: &AppState, rel: &Path) {
    if !st.store.is_stand_in(&st.store.root().join(rel)) {
        return service::index_saved(st, rel);
    }
    match reconcile::reconcile(st.index_lock(), &st.store, Scope::Paths(&[rel.to_path_buf()])) {
        Ok(report) => {
            if let Some(f) = st.fetch_jobs.get() {
                for p in report.fetch {
                    f.want(p, Why::Index);
                }
            }
        }
        Err(e) => {
            log::warn!("index: {} restored, not listed: {e}", rel.display());
            st.health.failed(Area::Index);
        }
    }
}

/// Delete Now: the entry folder `w` waits in goes to the Trash whole (`Syncer::trash_file`: a rename, nothing read),
/// with any other note in it (a sync tool's conflicted copy). An entry that's gone already is done. Errors are
/// `Op::EmptyDeleted`'s; a notes folder that's away fails before anything moves.
pub fn delete_now_logic(st: &AppState, w: &Waiting) -> Result<(), AppError> {
    st.store.check_root().map_err(|e| AppError::from_io(Op::EmptyDeleted, e, Some(st.store.root())))?;
    match st.syncer.trash_file(&w.entry) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(AppError::from_io(Op::EmptyDeleted, e, Some(&w.entry))),
        _ => Ok(()),
    }
}

/// What Empty did: how many entry folders went to the Trash, and how many wouldn't go.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Emptied {
    pub moved: usize,
    pub failed: usize,
}

/// Empty: every entry folder in Recently Deleted (`deleted::entries`, whatever it holds: one a restore left holding
/// only pictures too) goes to the Trash, whole, through `Syncer::trash_file`; nothing else in `trash/` does. Those in
/// `skip` (a Restore's: it may still be moving them) stay, untried and uncounted. One gone already is skipped. One
/// that won't go is logged and the rest still go. How many went, and how many wouldn't (`Emptied`); when none went
/// and one wouldn't, the first such failure is the result. Errors are `Op::EmptyDeleted`'s; a notes folder that's
/// away fails before anything moves. It may take long (many entries, a slow Trash): it runs on the copy thread, and
/// nothing waits for it.
pub fn empty_logic(st: &AppState, skip: &HashSet<PathBuf>) -> Result<Emptied, AppError> {
    empty_with(st, skip, &|p: &Path| st.syncer.trash_file(p))
}

/// `empty_logic`, each entry sent to the Trash by `trash`.
fn empty_with(st: &AppState, skip: &HashSet<PathBuf>, trash: &dyn Fn(&Path) -> io::Result<()>) -> Result<Emptied, AppError> {
    st.store.check_root().map_err(|e| AppError::from_io(Op::EmptyDeleted, e, Some(st.store.root())))?;
    let dir = deleted::trash_dir(&st.hidden);
    let entries = deleted::entries(&st.hidden).map_err(|e| AppError::from_io(Op::EmptyDeleted, e, Some(&dir)))?;
    let (mut done, mut first) = (Emptied::default(), None);
    for (entry, _) in entries.into_iter().filter(|(e, _)| !skip.contains(e)) {
        match trash(&entry) {
            Ok(()) => done.moved += 1,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => {
                let e = AppError::from_io(Op::EmptyDeleted, e, Some(&entry));
                log::warn!("{e}");
                done.failed += 1;
                first.get_or_insert(e);
            }
        }
    }
    match first {
        Some(e) if done.moved == 0 => Err(e),
        _ => Ok(done),
    }
}

/// The clear-out at `now`: each entry folder whose time is up (`deleted::due` by the `deleted_days` setting) goes to
/// the Trash, whole, through `Syncer::trash_file`. Only a folder whose name parses does (`deleted::entries`), only
/// while the notes folder is there (`NoteStore::check_root`), and only while the settings file could be read
/// (`AppState::settings_unreadable`: this launch's default days may be fewer than the setting's): else nothing does.
/// One gone already (another Mac cleared it out first) is skipped without a word; one that won't go is logged, and
/// tried again next time. How many went. It moves files: never on the main thread.
pub fn clear_out(st: &AppState, now: DateTime<Utc>) -> usize {
    clear_out_with(st, now, &|p: &Path| st.syncer.trash_file(p))
}

/// `clear_out`, each entry sent to the Trash by `trash`.
fn clear_out_with(st: &AppState, now: DateTime<Utc>, trash: &dyn Fn(&Path) -> io::Result<()>) -> usize {
    if st.settings_unreadable || st.store.check_root().is_err() {
        return 0;
    }
    let days = st.settings.get().deleted_days;
    let entries = match deleted::entries(&st.hidden) {
        Ok(entries) => entries,
        Err(e) => {
            log::warn!("Recently Deleted couldn't be cleared out: {e}");
            return 0;
        }
    };
    let mut went = 0;
    for (entry, _) in entries.into_iter().filter(|(_, at)| deleted::due(*at, now, days)) {
        match trash(&entry) {
            Ok(()) => went += 1,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => log::warn!("{} not cleared out of Recently Deleted: {e}", entry.display()),
        }
    }
    if went > 0 {
        log::info!("cleared out {went} from Recently Deleted");
    }
    went
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::sync::Arc;

    use chrono::Duration;
    use notrino_core::deleted::{self, Pictures};
    use notrino_core::syncer::Syncer;

    use super::*;
    use crate::sync::TestHooks;

    /// The app on a temp folder holding `notes` (path, text).
    fn state(notes: &[(&str, &str)]) -> (tempfile::TempDir, AppState) {
        let d = tempfile::tempdir().unwrap();
        for (rel, text) in notes {
            let p = d.path().join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, text).unwrap();
        }
        let st = AppState::open(notrino_core::Settings { root: d.path().to_path_buf(), ..Default::default() }).unwrap();
        (d, st)
    }

    /// Deletes the note at `rel` into a new entry at `at`.
    fn delete(st: &AppState, rel: &str, at: DateTime<Utc>) -> PathBuf {
        deleted::move_in(st.store.root(), &st.hidden, Path::new(rel), &Pictures::None, at).unwrap()
    }

    const TRIP: &str = "2026/11/2026-11-29/0941-trip-notes.md";

    /// Each waiting note, newest first: named by its first line, from the day its path names (else its file's modified
    /// date), with its whole text and the days it has left at 30 days: 29 two hours on, 28 a day on.
    #[test]
    fn load_lists_newest_first_with_days_left() {
        let trip = "---\ncreated: 2026-11-29T09:41:00+01:00\n---\n# Trip notes\nday one\n";
        let (_d, st) = state(&[(TRIP, trip), ("n.md", "Groceries\n")]);
        let now = Utc::now();
        let old = delete(&st, TRIP, now - Duration::days(1));
        let new = delete(&st, "n.md", now - Duration::hours(2));
        let items = load(&st, now).unwrap();
        let got: Vec<(&str, u32)> = items.iter().map(|i| (i.name.as_str(), i.days_left)).collect();
        assert_eq!(got, [("Groceries", 29), ("Trip notes", 28)]);
        assert_eq!((items[0].waiting.entry.as_path(), items[0].waiting.rel.as_path()), (new.as_path(), Path::new("n.md")));
        assert_eq!(items[1].waiting.entry, old);
        assert_eq!(items[1].from_day, NaiveDate::from_ymd_opt(2026, 11, 29));
        let modified = fs::metadata(new.join("n.md")).unwrap().modified().unwrap();
        assert_eq!(items[0].from_day, Some(DateTime::<chrono::Local>::from(modified).date_naive()));
        assert_eq!((items[0].text.as_deref(), items[1].text.as_deref()), (Some("Groceries\n"), Some(trip)));
        let at = items[1].from_root(st.store.root()).unwrap();
        assert_eq!(at, Path::new(".notrino/trash").join(old.file_name().unwrap()).join(TRIP));
        assert_eq!(count(&st), 2);
    }

    /// A note still in the cloud is listed by its file's stem, with no text: its file is never read. One that's here
    /// is.
    #[test]
    fn a_note_in_the_cloud_is_listed_by_its_stem_and_never_read() {
        let (_d, st) = state(&[(TRIP, "Trip notes\n"), ("n.md", "Groceries\n")]);
        let now = Utc::now();
        delete(&st, TRIP, now - Duration::hours(1));
        delete(&st, "n.md", now - Duration::hours(2));
        st.store.set_stand_in_check(Arc::new(|abs: &Path| abs.ends_with("0941-trip-notes.md")));
        let reads = RefCell::new(Vec::new());
        let read = |p: &Path| {
            reads.borrow_mut().push(p.to_path_buf());
            fs::read(p)
        };
        let items = load_with(&st, now, &read).unwrap();
        assert_eq!((items[0].name.as_str(), items[0].text.as_deref()), ("0941-trip-notes", None));
        assert_eq!(items[0].from_day, NaiveDate::from_ymd_opt(2026, 11, 29), "from its path alone");
        assert_eq!((items[1].name.as_str(), items[1].text.as_deref()), ("Groceries", Some("Groceries\n")));
        let reads = reads.into_inner();
        assert!(reads.iter().all(|p| !p.ends_with("0941-trip-notes.md")), "{reads:?}");
        assert_eq!(reads.len(), 1, "the note that's here");
    }

    /// The day a note's path names: the app's day folder, a `YYYY/MM/DD/` folder, or none.
    #[test]
    fn a_path_names_its_day() {
        let day = NaiveDate::from_ymd_opt(2026, 11, 29);
        assert_eq!(path_day(Path::new(TRIP)), day);
        assert_eq!(path_day(Path::new("2026/11/29/0941-trip.md")), day);
        for none in ["n.md", "2026/11/29.md", "2026/11/x/n.md", "2026/13/29/n.md", "26/11/29/n.md"] {
            assert_eq!(path_day(Path::new(none)), None, "{none}");
        }
    }

    /// A note restored that's still in the cloud, its path free: it goes back by a rename, never read, and the index
    /// lists it at once, downloading. One that's here is read and listed by its first line.
    #[cfg(unix)]
    #[test]
    fn a_restored_note_is_listed_and_one_in_the_cloud_is_never_read() {
        use std::os::unix::fs::PermissionsExt;
        let (_d, st) = state(&[(TRIP, "Trip notes\n"), ("n.md", "Groceries\n")]);
        let now = Utc::now();
        let forget = |rel: &str| st.with_index(|ix| ix.remove(Path::new(rel))).unwrap();
        for rel in [TRIP, "n.md"] {
            delete(&st, rel, now);
            forget(rel);
        }
        let listed = |rel: &str| st.with_index(|ix| ix.page_notes(&[PathBuf::from(rel)])).unwrap();
        assert!(listed(TRIP).is_empty() && listed("n.md").is_empty());
        let items = load(&st, now).unwrap();
        let waiting = |rel: &str| items.iter().find(|i| i.waiting.rel == Path::new(rel)).unwrap().waiting.clone();
        let (trip, groceries) = (waiting(TRIP), waiting("n.md"));
        let cloud = trip.entry.join(TRIP);
        fs::set_permissions(&cloud, fs::Permissions::from_mode(0o000)).unwrap();
        let root = st.store.root().to_path_buf();
        // The file, wherever it is: a dataless file stays one as it's renamed.
        let restored = root.join(TRIP);
        st.store.set_stand_in_check(Arc::new(move |abs: &Path| abs == cloud || (abs == restored && abs.exists())));
        assert_eq!(restore_logic(&st, &trip).unwrap(), Restored::Back(PathBuf::from(TRIP)));
        let got = listed(TRIP);
        assert_eq!(got.len(), 1);
        assert!(got[0].note.downloading, "from its name and dates: unread");
        assert_eq!(restore_logic(&st, &groceries).unwrap(), Restored::Back(PathBuf::from("n.md")));
        assert_eq!(listed("n.md").iter().map(|p| p.note.first_line.as_str()).collect::<Vec<_>>(), ["Groceries"]);
        assert_eq!(count(&st), 0);
    }

    /// No waiting folder yet: nothing waits.
    #[test]
    fn nothing_waits_without_a_trash_folder() {
        let (_d, st) = state(&[]);
        assert_eq!(load(&st, Utc::now()).unwrap(), []);
        assert_eq!(count(&st), 0);
    }

    /// `state`, the engine's Trash `TestHooks`' folder.
    fn state_with_trash(notes: &[(&str, &str)]) -> (tempfile::TempDir, AppState, Arc<TestHooks>) {
        let (d, mut st) = state(notes);
        let hooks = Arc::new(TestHooks::new());
        st.syncer = Arc::new(Syncer::new(st.store.clone(), st.history.clone(), hooks.clone()));
        (d, st, hooks)
    }

    /// The name of the folder at `p`.
    fn name(p: &Path) -> String {
        p.file_name().unwrap().to_string_lossy().into_owned()
    }

    /// What's in the Trash, sorted.
    fn trashed(hooks: &TestHooks) -> Vec<String> {
        let mut got = hooks.in_trash();
        got.sort();
        got
    }

    /// The names of the folders at `ps`, sorted.
    fn names(ps: &[&Path]) -> Vec<String> {
        let mut want: Vec<String> = ps.iter().map(|p| name(p)).collect();
        want.sort();
        want
    }

    fn set_days(st: &AppState, days: u32) {
        st.set_settings(notrino_core::Settings { deleted_days: days, ..st.settings.get() });
    }

    /// At 30 days: an entry deleted 30 days ago goes to the Trash, whole; one deleted 29 days and 23 hours ago is on
    /// its last day (`Goes today`) and stays.
    #[test]
    fn clear_out_takes_only_what_is_due() {
        let (_d, st, hooks) = state_with_trash(&[("a.md", "A\n"), ("b.md", "B\n")]);
        assert_eq!(st.settings.get().deleted_days, 30);
        let now = Utc::now();
        let due = delete(&st, "a.md", now - Duration::days(30));
        let last = delete(&st, "b.md", now - Duration::days(30) + Duration::hours(1));
        assert_eq!(clear_out(&st, now), 1);
        assert_eq!(hooks.in_trash(), [name(&due)]);
        assert!(!due.exists());
        let left = load(&st, now).unwrap();
        assert_eq!(left.iter().map(|i| (&i.waiting.entry, i.days_left)).collect::<Vec<_>>(), [(&last, 0)]);
    }

    /// At 0 days every entry is due, one deleted this second too.
    #[test]
    fn clear_out_with_zero_days_takes_all() {
        let (_d, st, hooks) = state_with_trash(&[("a.md", "A\n"), ("b.md", "B\n")]);
        set_days(&st, 0);
        let now = Utc::now();
        let a = delete(&st, "a.md", now - Duration::days(2));
        let b = delete(&st, "b.md", now);
        assert_eq!(clear_out(&st, now), 2);
        assert_eq!(trashed(&hooks), names(&[&a, &b]));
        assert_eq!(count(&st), 0);
    }

    /// An entry gone between the listing and its move to the Trash (another Mac cleared it out first) is skipped
    /// without a word: not counted, and the others still go.
    #[test]
    fn clear_out_of_a_gone_entry_is_silent() {
        let (_d, st, hooks) = state_with_trash(&[("a.md", "A\n"), ("b.md", "B\n")]);
        let now = Utc::now();
        let gone = delete(&st, "a.md", now - Duration::days(31));
        let due = delete(&st, "b.md", now - Duration::days(31));
        let elsewhere = tempfile::tempdir().unwrap();
        let trash = |p: &Path| {
            if p == gone {
                fs::rename(p, elsewhere.path().join("cleared"))?;
            }
            st.syncer.trash_file(p)
        };
        assert_eq!(clear_out_with(&st, now, &trash), 1);
        assert_eq!(hooks.in_trash(), [name(&due)]);
    }

    /// Only a folder in `trash/` whose name parses is cleared out, at 0 days too: a sync tool's copy of an entry
    /// (`<entry> 2`), a stray `.DS_Store` and Obsidian's `.trash` in the notes folder stay as they are.
    #[test]
    fn clear_out_leaves_odd_names_alone() {
        let (d, st, hooks) = state_with_trash(&[("a.md", "A\n"), (".trash/x.md", "Obsidian's\n")]);
        set_days(&st, 0);
        let now = Utc::now();
        let entry = delete(&st, "a.md", now - Duration::days(31));
        let copy = entry.with_file_name(format!("{} 2", name(&entry)));
        fs::create_dir_all(&copy).unwrap();
        fs::write(copy.join("a.md"), "A\n").unwrap();
        let ds = deleted::trash_dir(&st.hidden).join(".DS_Store");
        fs::write(&ds, "").unwrap();
        assert_eq!(clear_out(&st, now), 1);
        assert_eq!(hooks.in_trash(), [name(&entry)]);
        assert!(copy.join("a.md").exists(), "the copy");
        assert!(ds.exists(), ".DS_Store");
        assert_eq!(fs::read_to_string(d.path().join(".trash/x.md")).unwrap(), "Obsidian's\n");
    }

    /// While the notes folder is away (renamed, another folder in its place holding an entry past due), nothing is
    /// cleared out; once it's back, the entry goes.
    #[cfg(unix)]
    #[test]
    fn clear_out_does_nothing_while_the_folder_is_away() {
        let (d, st, hooks) = state_with_trash(&[("a.md", "A\n")]);
        let now = Utc::now();
        let entry = delete(&st, "a.md", now - Duration::days(31));
        let aside = tempfile::tempdir().unwrap();
        fs::rename(d.path(), aside.path().join("notes")).unwrap();
        fs::create_dir_all(&entry).unwrap();
        fs::write(entry.join("a.md"), "a stranger's\n").unwrap();
        assert_eq!(clear_out(&st, now), 0);
        assert!(hooks.in_trash().is_empty());
        assert!(entry.join("a.md").exists());
        fs::rename(d.path(), aside.path().join("stranger")).unwrap();
        fs::rename(aside.path().join("notes"), d.path()).unwrap();
        assert_eq!(clear_out(&st, now), 1, "back");
        assert_eq!(hooks.in_trash(), [name(&entry)]);
    }

    /// While the settings file can't be read, this launch runs on the default days (30): a longer setting (60, 90)
    /// isn't known, so nothing is cleared out, an entry 31 days old neither.
    #[test]
    fn clear_out_does_nothing_while_the_settings_are_unreadable() {
        let (_d, mut st, hooks) = state_with_trash(&[("a.md", "A\n")]);
        st.settings_unreadable = true;
        let now = Utc::now();
        let entry = delete(&st, "a.md", now - Duration::days(31));
        assert_eq!(clear_out(&st, now), 0);
        assert!(hooks.in_trash().is_empty());
        assert!(entry.join("a.md").exists());
    }

    /// Delete Now sends the note's whole entry to the Trash; an entry already gone is no error.
    #[test]
    fn delete_now_logic_sends_the_whole_entry() {
        let (_d, st, hooks) = state_with_trash(&[("a.md", "A\n")]);
        let now = Utc::now();
        let entry = delete(&st, "a.md", now);
        let w = load(&st, now).unwrap().remove(0).waiting;
        delete_now_logic(&st, &w).unwrap();
        assert_eq!(hooks.in_trash(), [name(&entry)]);
        delete_now_logic(&st, &w).unwrap();
        assert_eq!(hooks.in_trash().len(), 1);
    }

    /// Empty sends every entry to the Trash, whatever its time: one holding a note, and one left holding only pictures
    /// (it lists no note). Nothing else in `trash/` goes, and Obsidian's `.trash` in the notes folder stays.
    #[test]
    fn empty_logic_sends_every_entry_and_nothing_else() {
        let (d, st, hooks) = state_with_trash(&[("a.md", "A\n"), (".trash/x.md", "Obsidian's\n")]);
        let now = Utc::now();
        let note = delete(&st, "a.md", now);
        let pictures = deleted::trash_dir(&st.hidden).join(deleted::entry_name(now - Duration::days(3), "abc123"));
        fs::create_dir_all(pictures.join("a.assets")).unwrap();
        fs::write(pictures.join("a.assets/p.png"), "png").unwrap();
        let copy = note.with_file_name(format!("{} 2", name(&note)));
        fs::create_dir_all(&copy).unwrap();
        let ds = deleted::trash_dir(&st.hidden).join(".DS_Store");
        fs::write(&ds, "").unwrap();
        assert_eq!(count(&st), 1, "the pictures' entry lists no note");
        assert_eq!(empty_logic(&st, &HashSet::new()).unwrap(), Emptied { moved: 2, failed: 0 });
        assert_eq!(trashed(&hooks), names(&[&note, &pictures]));
        assert!(copy.exists() && ds.exists());
        assert_eq!(fs::read_to_string(d.path().join(".trash/x.md")).unwrap(), "Obsidian's\n");
    }

    /// An entry that won't go is counted, and the rest still go: one moved and one not is `Ok`, saying so. With none
    /// moved, the first failure is the result. One gone already is neither.
    #[test]
    fn empty_counts_what_went_and_what_would_not() {
        let (_d, st, hooks) = state_with_trash(&[("a.md", "A\n"), ("b.md", "B\n"), ("c.md", "C\n")]);
        let now = Utc::now();
        let stuck = delete(&st, "a.md", now - Duration::days(2));
        let goes = delete(&st, "b.md", now - Duration::days(1));
        let gone = delete(&st, "c.md", now);
        let elsewhere = tempfile::tempdir().unwrap();
        let trash = |p: &Path| {
            if p == stuck {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            if p == gone {
                fs::rename(p, elsewhere.path().join("cleared"))?;
            }
            st.syncer.trash_file(p)
        };
        assert_eq!(empty_with(&st, &HashSet::new(), &trash).unwrap(), Emptied { moved: 1, failed: 1 });
        assert_eq!(hooks.in_trash(), [name(&goes)]);
        let e = empty_with(&st, &HashSet::new(), &trash).unwrap_err();
        assert_eq!((e.op, e.cause), (Op::EmptyDeleted, Cause::ReadOnly));
        assert!(stuck.join("a.md").exists());
    }

    /// The entry folders Empty is told to skip (a Restore's) stay where they are and aren't tried: neither counted as
    /// moved nor, one that wouldn't go, as failed. The others go. All skipped, nothing moves and nothing failed.
    #[test]
    fn empty_leaves_the_entries_it_skips() {
        let (_d, st, hooks) = state_with_trash(&[("a.md", "A\n"), ("b.md", "B\n"), ("c.md", "C\n")]);
        let now = Utc::now();
        let goes = delete(&st, "a.md", now - Duration::days(2));
        let restoring = delete(&st, "b.md", now - Duration::days(1));
        let stuck = delete(&st, "c.md", now);
        let tried = RefCell::new(Vec::new());
        let trash = |p: &Path| {
            tried.borrow_mut().push(name(p));
            if p == restoring || p == stuck {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            st.syncer.trash_file(p)
        };
        let skip = HashSet::from([restoring.clone(), stuck.clone()]);
        assert_eq!(empty_with(&st, &skip, &trash).unwrap(), Emptied { moved: 1, failed: 0 });
        assert_eq!(hooks.in_trash(), [name(&goes)]);
        assert_eq!(tried.take(), [name(&goes)], "the skipped aren't tried");
        assert!(restoring.join("b.md").exists() && stuck.join("c.md").exists());
        assert_eq!(empty_logic(&st, &skip).unwrap(), Emptied { moved: 0, failed: 0 });
        assert!(restoring.join("b.md").exists() && stuck.join("c.md").exists());
        assert_eq!(hooks.in_trash(), [name(&goes)]);
    }
}
