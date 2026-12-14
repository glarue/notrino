//! Recently Deleted in browse: once a delete lands (this window's or the panel's), the sidebar has a `Recently Deleted`
//! row with its count; its page lists each note waiting there, and the one selected shows its text, read-only. A note
//! still in the cloud is never read: selecting it asks the fetch worker for it, and its fetch loads the page again.
//! Restore puts a note back; Delete Now, and the ⋯ menu's Empty once its prompt is answered, send entries to the Trash.
//! The window shows on Today (Nov 18, 2026) and the loader's replies wait for `release`, as in the editing tests.
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::time::Duration;

use notrino_core::deleted;
use notrino_core::syncer::{SyncHooks, Syncer};

use super::actions::{cmd_backspace, trash_rig, trip_and_other};
use super::add::on;
use super::editing::{edit_rig_with, key, settle, WAIT};
use super::*;
use crate::browse::deleted::RECENTLY_DELETED;
use crate::fetch::{Fetched, Fetcher};
use crate::sync::TestHooks;
use crate::trash_wait::{self, TrashNews};

/// `trip.md`'s text, as its row shows it while selected: its body, without its front matter.
const TRIP_TEXT: &str = "Trip notes\n\n![](trip.assets/a.png)";

/// Deletes `trip.md` with ⌘⌫ and waits out its Undo: it commits, and the page (and the sidebar with it) loads again.
fn delete_trip(r: &Rig) {
    cmd_backspace(r, "trip.md");
    r.b.tick(1000 + 8_001);
    settle(r);
    r.release();
    settle(r);
}

/// The sidebar's Recently Deleted row: where it is, and its kind and count.
fn deleted_side_row(r: &Rig) -> Option<(usize, i32, String)> {
    let rows = side(r);
    let at = rows.iter().position(|x| x.1 == RECENTLY_DELETED)?;
    Some((at, rows[at].0, rows[at].2.clone()))
}

/// The page's Recently Deleted rows: where each is, and the row.
fn deleted_rows(r: &Rig) -> Vec<(usize, crate::browse::model::Row)> {
    let m = r.b.model();
    m.rows().iter().enumerate().filter(|(_, x)| x.kind == RowKind::Deleted).map(|(i, x)| (i, x.clone())).collect()
}

/// The window has an element labeled `label`.
fn has(r: &Rig, label: &str) -> bool {
    ElementHandle::find_by_accessible_label(&r.win, label).next().is_some()
}

/// A delete that commits puts the `Recently Deleted` row in the sidebar with its count; it opens the page, which lists
/// the note titled by its first line, with the days it has left. Selected, it shows the note's text as plain text: no
/// field to type in.
#[test]
fn the_page_lists_a_deleted_note_and_shows_its_text_when_selected() {
    let (_d, _root, r, _hooks) = trash_rig(trip_and_other);
    assert_eq!(deleted_side_row(&r), None, "nothing waits yet");
    delete_trip(&r);
    let (at, kind, count) = deleted_side_row(&r).expect("the row, once a delete landed");
    assert_eq!((kind, count.as_str()), (10, "1"));
    r.win.invoke_side_clicked(at as i32);
    r.release();
    settle(&r);
    assert_eq!(r.b.shown_page(), Some(Page::Deleted));
    assert_eq!(deleted_side_row(&r).map(|x| side(&r)[x.0].3), Some(true), "marked on its page");
    let rows = deleted_rows(&r);
    assert_eq!(rows.len(), 1);
    let (i, row) = &rows[0];
    assert_eq!(row.title, "Trip notes");
    assert!(row.meta.starts_with("From ") && row.meta.ends_with(" · 29 days left"), "{}", row.meta);
    assert!(!has(&r, TRIP_TEXT), "its text shows only while it's selected");
    r.win.invoke_row_clicked(*i as i32, 1);
    settle(&r);
    assert_eq!(r.b.model().selected().map(|x| x.alt.clone()), Some(TRIP_TEXT.into()));
    let text = ElementHandle::find_by_accessible_label(&r.win, TRIP_TEXT).next().expect("its text shows");
    assert_eq!(text.accessible_role(), Some(AccessibleRole::Text), "read-only: plain text");
    assert_eq!(r.b.model().header().title, RECENTLY_DELETED);
}

/// A note in Recently Deleted that's still in the cloud is named by its file's stem and never read: selecting it asks
/// the fetch worker for it, by its path from the notes folder (`.notrino/trash/<entry>/<path>`), once while it stays
/// selected. Its fetch loads the page again, and the row shows its text; another file's doesn't.
#[test]
fn selecting_a_note_in_the_cloud_asks_for_it() {
    let (_d, _root, r, _hooks) = trash_rig(trip_and_other);
    delete_trip(&r);
    let cloud = Arc::new(AtomicBool::new(true));
    let c = cloud.clone();
    r.st.store.set_stand_in_check(Arc::new(move |abs: &Path| c.load(SeqCst) && abs.ends_with("trip.md")));
    let (tx, rx) = mpsc::channel();
    let f = Fetcher::start_with(&r.st, |_: &Path| Err(std::io::Error::other("offline")), WAIT, move |f| {
        let _ = tx.send(f);
    });
    assert!(r.st.fetch_jobs.set(f).is_ok());
    on(&r, Page::Deleted);
    let (i, row) = deleted_rows(&r).remove(0);
    assert_eq!((row.title.as_str(), row.alt.as_str()), ("trip", ""), "never read");
    r.win.invoke_row_clicked(i as i32, 1);
    settle(&r);
    let entry = deleted::entries(&r.st.hidden).unwrap().remove(0).0;
    let want = PathBuf::from(format!(".notrino/trash/{}/trip.md", entry.file_name().unwrap().to_string_lossy()));
    let fetched = rx.recv_timeout(WAIT).expect("the fetch worker was asked for it");
    assert_eq!(fetched, Fetched { rel: want.clone(), ok: false });
    r.b.notes_changed();
    r.release();
    settle(&r);
    r.st.fetch_jobs.get().unwrap().settle();
    assert!(rx.try_recv().is_err(), "not asked again while it stays selected");
    r.b.fetched(&Fetched { rel: "o.md".into(), ok: true });
    assert!(r.asked().is_empty(), "another file's fetch");
    cloud.store(false, SeqCst);
    r.b.fetched(&Fetched { rel: want, ok: true });
    assert_eq!(r.asked(), [(Page::Deleted, Seek::Newest)], "its fetch loads the page again");
    r.release();
    settle(&r);
    assert_eq!(r.b.model().selected().map(|x| (x.title.clone(), x.alt.clone())), Some(("Trip notes".into(), TRIP_TEXT.into())));
}

/// The panel's delete that lands (its news ends `gone`) brings browse's sidebar the Recently Deleted count.
#[test]
fn a_panel_delete_that_lands_updates_the_count() {
    let (_d, _root, r, _hooks) = trash_rig(trip_and_other);
    let id = r.b.model().rows()[row_of_note(&r, "trip.md")].key.clone();
    let rel = "trip.md".to_owned();
    r.b.other_trash(&TrashNews::Began { id: id.clone(), rel: rel.clone() });
    let w = trash_wait::begin(&r.st, Path::new("trip.md"), "Trip notes".into()).unwrap();
    assert!(trash_wait::gone(&trash_wait::commit_now(&r.st, &w)));
    assert_eq!(deleted_side_row(&r), None);
    r.b.other_trash(&TrashNews::Ended { id, rel, gone: true });
    r.release();
    settle(&r);
    assert_eq!(deleted_side_row(&r).map(|x| (x.1, x.2)), Some((10, "1".into())));
}

/// Clicks Restore on the page's only Recently Deleted row, as VoiceOver would.
fn click_restore(r: &Rig) {
    let mut all = ElementHandle::find_by_accessible_label(&r.win, "Restore");
    let button = all.next().expect("a Restore button");
    assert!(all.next().is_none(), "one row");
    button.invoke_accessible_default_action();
    settle(r);
}

/// The status line: its text, red or not, and its button's word.
fn line(r: &Rig) -> (String, bool, String) {
    (r.win.get_status().to_string(), r.win.get_status_error(), r.win.get_status_action().to_string())
}

/// The same note is at its path again (another device's, its text changed) when Restore puts it back: it's held beside
/// it, its pictures go back, and the line says it's restored, with Show. Once the sync worker has run, Show opens the
/// Conflicts page, which lists the note.
#[test]
fn restore_held_is_listed_on_conflicts() {
    let (_d, root, r, _hooks) = trash_rig(trip_and_other);
    let text = std::fs::read_to_string(root.join("trip.md")).unwrap();
    delete_trip(&r);
    std::fs::write(root.join("trip.md"), text.replace("Trip notes", "Trip notes, again")).unwrap();
    crate::service::index_saved(&r.st, Path::new("trip.md"));
    r.st.history.set_seeded(0);
    let sync = crate::sync::SyncWorker::start(&r.st, |_| {});
    assert!(r.st.sync_jobs.set(sync).is_ok());
    on(&r, Page::Deleted);
    click_restore(&r);
    assert_eq!(line(&r), ("Restored \"Trip notes\"".into(), false, "Show".into()));
    let held: Vec<String> = std::fs::read_dir(&root)
        .unwrap()
        .filter_map(|e| e.unwrap().file_name().into_string().ok())
        .filter(|n| n.starts_with("trip (notrino conflict "))
        .collect();
    assert_eq!(held.len(), 1, "held beside it");
    assert_eq!(std::fs::read_to_string(root.join(&held[0])).unwrap(), text);
    assert!(root.join("trip.assets/a.png").exists(), "its picture back");
    r.st.sync_jobs.get().unwrap().settle();
    r.win.invoke_status_action_clicked();
    r.release();
    settle(&r);
    assert_eq!(r.b.shown_page(), Some(Page::Conflicts));
    let m = r.b.model();
    let notes: Vec<_> = m.rows().iter().filter(|x| x.kind == RowKind::ConflictNote).map(|x| x.rel_path.clone()).collect();
    assert_eq!(notes, [Some(PathBuf::from("trip.md"))]);
}

/// An entry gone behind the page (another Mac cleared it out): Restore says so on a red line, which stays as the page
/// loads again without the row.
#[test]
fn restore_of_a_gone_entry_says_so() {
    let (_d, root, r, _hooks) = trash_rig(trip_and_other);
    delete_trip(&r);
    on(&r, Page::Deleted);
    assert_eq!(deleted_rows(&r).len(), 1);
    let entry = deleted::entries(&r.st.hidden).unwrap().remove(0).0;
    let away = entry.with_file_name(format!("{} 2", entry.file_name().unwrap().to_string_lossy()));
    std::fs::rename(&entry, &away).unwrap();
    click_restore(&r);
    let gone = ("That note is no longer in Recently Deleted".to_string(), true, String::new());
    assert_eq!(line(&r), gone);
    assert_eq!(r.asked(), [(Page::Deleted, Seek::Newest)], "the page loads again");
    r.release();
    settle(&r);
    assert!(deleted_rows(&r).is_empty(), "the row goes");
    assert_eq!(line(&r), gone, "kept through the reload");
    assert!(!root.join("trip.md").exists());
}

/// A note still in the cloud whose path is taken again: Restore can't tell where it goes without reading it, so it
/// waits. The line says to try again (not red), the fetch worker is asked for it, and nothing moves.
#[test]
fn restore_of_a_note_in_the_cloud_onto_a_taken_path_asks_for_it() {
    let (_d, root, r, _hooks) = trash_rig(trip_and_other);
    delete_trip(&r);
    std::fs::write(root.join("trip.md"), "another trip.md\n").unwrap();
    let entry = deleted::entries(&r.st.hidden).unwrap().remove(0).0;
    let waiting = entry.join("trip.md");
    let w = waiting.clone();
    r.st.store.set_stand_in_check(Arc::new(move |abs: &Path| abs == w));
    let (tx, rx) = mpsc::channel();
    let f = Fetcher::start_with(&r.st, |_: &Path| Err(std::io::Error::other("offline")), WAIT, move |f| {
        let _ = tx.send(f);
    });
    assert!(r.st.fetch_jobs.set(f).is_ok());
    on(&r, Page::Deleted);
    click_restore(&r);
    let downloading = super::super::deleted::STILL_DOWNLOADING;
    assert_eq!(line(&r), (downloading.to_string(), false, String::new()));
    let want = PathBuf::from(format!(".notrino/trash/{}/trip.md", entry.file_name().unwrap().to_string_lossy()));
    assert_eq!(rx.recv_timeout(WAIT).expect("the fetch worker was asked for it").rel, want);
    assert!(waiting.exists(), "nothing moved");
    assert_eq!(std::fs::read_to_string(root.join("trip.md")).unwrap(), "another trip.md\n");
}

/// The names of the entry folders waiting in Recently Deleted, sorted.
fn entry_names(r: &Rig) -> Vec<String> {
    let entries = deleted::entries(&r.st.hidden).unwrap();
    let name = |e: &Path| e.file_name().unwrap().to_string_lossy().into_owned();
    let mut names: Vec<String> = entries.iter().map(|(e, _)| name(e)).collect();
    names.sort();
    names
}

/// Delete Now on a row sends its entry to the Trash at once, with no prompt: its row goes as the page loads again, and
/// the sidebar's Recently Deleted row with it. No line.
#[test]
fn delete_now_sends_the_entry_to_the_trash() {
    let (_d, root, r, hooks) = trash_rig(trip_and_other);
    delete_trip(&r);
    on(&r, Page::Deleted);
    let entries = entry_names(&r);
    let mut all = ElementHandle::find_by_accessible_label(&r.win, "Delete Now");
    let button = all.next().expect("a Delete Now button");
    assert!(all.next().is_none(), "one row");
    button.invoke_accessible_default_action();
    settle(&r);
    assert!(!r.win.get_confirm_open(), "no prompt");
    assert_eq!(hooks.in_trash(), entries);
    assert_eq!(r.asked(), [(Page::Deleted, Seek::Newest)], "the page loads again");
    r.release();
    settle(&r);
    assert!(deleted_rows(&r).is_empty(), "the row goes");
    assert_eq!(deleted_side_row(&r), None, "nothing waits");
    assert_eq!(line(&r), (String::new(), false, String::new()));
    assert!(!root.join("trip.md").exists());
}

/// `trip.md` deleted with ⌘⌫, and `o.md` put in Recently Deleted too: the page on show lists both.
fn two_waiting(r: &Rig, root: &Path) {
    delete_trip(r);
    deleted::move_in(root, &r.st.hidden, Path::new("o.md"), &deleted::Pictures::None, chrono::Utc::now()).unwrap();
    on(r, Page::Deleted);
    assert_eq!(deleted_rows(r).len(), 2);
}

/// The ⋯ menu's item.
fn page_menu(r: &Rig) -> Vec<String> {
    r.win.get_page_menu().iter().map(|m| m.label.to_string()).collect()
}

/// The ⋯ menu's "Empty Recently Deleted…" asks first, counting the notes, with Cancel and a red "Move to Trash". Esc
/// answers no: the prompt goes, nothing moves, and the window stays.
#[test]
fn empty_asks_first_and_esc_keeps_everything() {
    let (_d, root, r, hooks) = trash_rig(trip_and_other);
    two_waiting(&r, &root);
    assert_eq!(page_menu(&r), ["Empty Recently Deleted…"]);
    r.win.invoke_page_menu_pick(0, 0.0, 0.0);
    settle(&r);
    assert!(r.win.get_confirm_open());
    assert_eq!(r.win.get_confirm_title().as_str(), "Move 2 notes to the Trash?");
    for label in ["Move 2 notes to the Trash?", "Cancel", "Move to Trash"] {
        assert!(has(&r, label), "{label}");
    }
    key(&r, &[K::Control], "k");
    assert!(!r.win.get_jump_open(), "the prompt has the keyboard");
    key(&r, &[], K::Escape);
    assert!(!r.win.get_confirm_open());
    assert!(!has(&r, "Move to Trash"), "the prompt goes");
    assert!(hooks.in_trash().is_empty());
    assert_eq!(entry_names(&r).len(), 2);
    assert_eq!(deleted_rows(&r).len(), 2);
    assert!(r.inputs.borrow().is_empty(), "Esc went no further");
}

/// Return answers yes: every entry goes to the Trash; once that lands, the page loads again empty, with no ⋯ menu,
/// and the sidebar's Recently Deleted row goes.
#[test]
fn empty_with_return_sends_every_entry() {
    let (_d, root, r, hooks) = trash_rig(trip_and_other);
    let rx = hopped(&r);
    two_waiting(&r, &root);
    let entries = entry_names(&r);
    r.win.invoke_page_menu_pick(0, 0.0, 0.0);
    settle(&r);
    key(&r, &[], K::Return);
    assert!(!r.win.get_confirm_open());
    let d = rx.recv_timeout(LAND).expect("Empty landed");
    d(&r.b);
    settle(&r);
    let mut trashed = hooks.in_trash();
    trashed.sort();
    assert_eq!(trashed, entries);
    r.release();
    settle(&r);
    assert!(deleted_rows(&r).is_empty(), "the page is empty");
    assert_eq!(deleted_side_row(&r), None, "no sidebar row");
    assert!(page_menu(&r).is_empty(), "nothing left to empty");
    assert_eq!(line(&r), (String::new(), false, String::new()));
}

/// One note waiting: the prompt says "note".
#[test]
fn empty_of_one_note_says_note() {
    let (_d, _root, r, _hooks) = trash_rig(trip_and_other);
    delete_trip(&r);
    on(&r, Page::Deleted);
    r.win.invoke_page_menu_pick(0, 0.0, 0.0);
    settle(&r);
    assert_eq!(r.win.get_confirm_title().as_str(), "Move 1 note to the Trash?");
    r.win.invoke_confirm_answered(false);
    settle(&r);
    assert!(!r.win.get_confirm_open());
}

/// A double click on Restore restores once: the second click, on a row whose restore is done while the page hasn't
/// loaded again yet, does nothing. No red "no longer in Recently Deleted" line waits under `Restored`.
#[test]
fn a_second_restore_on_the_same_row_does_nothing() {
    let (_d, root, r, _hooks) = trash_rig(trip_and_other);
    delete_trip(&r);
    on(&r, Page::Deleted);
    click_restore(&r);
    click_restore(&r);
    assert_eq!(line(&r), ("Restored \"Trip notes\"".into(), false, "Show".into()));
    assert!(root.join("trip.md").exists());
    r.release();
    settle(&r);
    assert!(deleted_rows(&r).is_empty(), "the row goes");
    r.b.end_show();
    assert_eq!(line(&r), (String::new(), false, String::new()), "nothing waited under it");
}

/// A Restore that didn't go (the note still in the cloud, its path taken: try again) can be tried again, and goes once
/// the note is here.
#[test]
fn a_restore_that_waited_can_be_tried_again() {
    let (_d, root, r, _hooks) = trash_rig(trip_and_other);
    delete_trip(&r);
    std::fs::write(root.join("trip.md"), "another trip.md\n").unwrap();
    let entry = deleted::entries(&r.st.hidden).unwrap().remove(0).0;
    let cloud = Arc::new(AtomicBool::new(true));
    let (c, waiting) = (cloud.clone(), entry.join("trip.md"));
    r.st.store.set_stand_in_check(Arc::new(move |abs: &Path| c.load(SeqCst) && abs == waiting));
    on(&r, Page::Deleted);
    click_restore(&r);
    assert_eq!(line(&r).0, super::super::deleted::STILL_DOWNLOADING);
    cloud.store(false, SeqCst);
    click_restore(&r);
    assert_eq!(line(&r).2, "Show", "restored");
    assert!(root.join("trip-2.md").exists());
}

/// The Trash as `TestHooks` keeps it (`bin`), but each move first waits while the gate is `shut`, and an entry folder
/// named in `refuse` won't go. The thread each move ran on is in `threads`.
struct Picky {
    bin: Arc<TestHooks>,
    refuse: Mutex<Vec<String>>,
    shut: Mutex<bool>,
    opened: std::sync::Condvar,
    threads: Mutex<Vec<String>>,
}

impl Picky {
    /// The gate opens: the moves waiting go.
    fn open(&self) {
        *self.shut.lock().unwrap() = false;
        self.opened.notify_all();
    }
}

impl SyncHooks for Picky {
    fn trash(&self, abs: &Path) -> std::io::Result<()> {
        self.threads.lock().unwrap().push(std::thread::current().name().unwrap_or_default().to_owned());
        drop(self.opened.wait_while(self.shut.lock().unwrap(), |shut| *shut).unwrap());
        let name = abs.file_name().unwrap_or_default().to_string_lossy().into_owned();
        if self.refuse.lock().unwrap().contains(&name) {
            return Err(std::io::ErrorKind::PermissionDenied.into());
        }
        self.bin.trash(abs)
    }
}

/// Opens the gate as it drops: a test that fails leaves no move waiting.
struct Opens(Arc<Picky>);

impl Drop for Opens {
    fn drop(&mut self) {
        self.0.open();
    }
}

/// `trash_rig`, the Trash `Picky`'s (its gate open), a save's limit `save` (`timeouts.save`).
fn picky_rig(save: Duration) -> (tempfile::TempDir, PathBuf, Rig, Arc<Picky>) {
    let picky = Arc::new(Picky {
        bin: Arc::new(TestHooks::new()),
        refuse: Mutex::default(),
        shut: Mutex::new(false),
        opened: std::sync::Condvar::new(),
        threads: Mutex::default(),
    });
    let p = picky.clone();
    let (d, root, r) = edit_rig_with(trip_and_other, move |st| {
        st.syncer = Arc::new(Syncer::new(st.store.clone(), st.history.clone(), p));
        st.timeouts.save = save;
    });
    (d, root, r, picky)
}

/// The deliveries a write on another thread hands back (the hop), to run here as the event loop would; a write
/// landing in place still lands at once (`Rig::held_hop`).
fn hopped(r: &Rig) -> mpsc::Receiver<Delivery> {
    r.held_hop()
}

/// How long a test waits for a write on another thread to land: only a guard against a hang.
const LAND: Duration = Duration::from_secs(10);

/// Empty runs on the copy thread, and nothing waits for it: while its moves hang (the Trash isn't answering), the prompt
/// has closed, no line says the notes folder isn't responding, and a save still runs at once. Once they go, it lands:
/// the page and the sidebar load again, empty, with no line.
#[test]
fn empty_runs_on_the_copy_thread_and_nothing_waits_for_it() {
    let (_d, root, r, picky) = picky_rig(Duration::from_secs(2));
    let rx = hopped(&r);
    two_waiting(&r, &root);
    let entries = entry_names(&r);
    *picky.shut.lock().unwrap() = true;
    let _opens = Opens(picky.clone());
    r.win.invoke_page_menu_pick(0, 0.0, 0.0);
    settle(&r);
    key(&r, &[], K::Return);
    assert!(!r.win.get_confirm_open());
    assert_eq!(line(&r), (String::new(), false, String::new()), "no line while it runs");
    assert!(!r.st.io.stalled(), "the I/O worker isn't held up");
    let save = crate::service::send_save(&r.st, || Ok(())).expect("a save isn't refused");
    assert!(save.arrived().get() && save.wait().is_ok(), "a save runs at once");
    assert!(picky.bin.in_trash().is_empty(), "the moves wait at the gate");
    picky.open();
    let d = rx.recv_timeout(LAND).expect("Empty landed");
    d(&r.b);
    settle(&r);
    assert_eq!(*picky.threads.lock().unwrap(), ["notrino-copy", "notrino-copy"]);
    let mut trashed = picky.bin.in_trash();
    trashed.sort();
    assert_eq!(trashed, entries);
    assert_eq!(r.asked(), [(Page::Deleted, Seek::Newest)], "the page loads again");
    r.release();
    settle(&r);
    assert!(deleted_rows(&r).is_empty(), "the page is empty");
    assert_eq!(deleted_side_row(&r), None, "no sidebar row");
    assert_eq!(line(&r), (String::new(), false, String::new()));
}

/// Empty where one entry won't go: the other still goes, and the line says how many moved and how many couldn't, kept
/// as the page loads again listing the one left.
#[test]
fn empty_that_moves_some_says_how_many_could_not() {
    let (_d, root, r, picky) = picky_rig(WAIT);
    let rx = hopped(&r);
    two_waiting(&r, &root);
    let entries = entry_names(&r);
    picky.refuse.lock().unwrap().push(entries[0].clone());
    r.win.invoke_page_menu_pick(0, 0.0, 0.0);
    settle(&r);
    key(&r, &[], K::Return);
    if let Ok(d) = rx.recv_timeout(LAND) {
        d(&r.b);
        settle(&r);
    }
    let partly = ("Moved 1 to the Trash · 1 couldn't be moved".to_string(), true, String::new());
    assert_eq!(line(&r), partly);
    assert_eq!(picky.bin.in_trash(), [entries[1].clone()]);
    r.release();
    settle(&r);
    assert_eq!(deleted_rows(&r).len(), 1, "the one left");
    assert_eq!(line(&r), partly, "kept through the reload");
}

/// Clicks Delete Now on the page's only Recently Deleted row, as VoiceOver would.
fn click_delete_now(r: &Rig) {
    let mut all = ElementHandle::find_by_accessible_label(&r.win, "Delete Now");
    let button = all.next().expect("a Delete Now button");
    assert!(all.next().is_none(), "one row");
    button.invoke_accessible_default_action();
    settle(r);
}

/// The ⋯ menu's "Empty Recently Deleted…" asks, and Return answers yes.
fn empty_yes(r: &Rig) {
    r.win.invoke_page_menu_pick(0, 0.0, 0.0);
    settle(r);
    assert!(r.win.get_confirm_open(), "it asks");
    key(r, &[], K::Return);
}

/// The ⋯ menu's "Empty Recently Deleted…" asks (Esc answers no), or doesn't.
fn empty_asks(r: &Rig) -> bool {
    r.win.invoke_page_menu_pick(0, 0.0, 0.0);
    settle(r);
    let asks = r.win.get_confirm_open();
    if asks {
        key(r, &[], K::Escape);
    }
    asks
}

/// While Empty runs (its move waits: the Trash isn't answering), Restore and Delete Now on a row do nothing, and the ⋯
/// menu's Empty doesn't ask again: nothing else acts on an entry Empty may be moving. Once it lands (here the entry
/// wouldn't go: its red line), they work again.
#[test]
fn restore_and_delete_now_do_nothing_while_empty_runs() {
    let (_d, root, r, picky) = picky_rig(Duration::from_secs(2));
    let rx = hopped(&r);
    delete_trip(&r);
    on(&r, Page::Deleted);
    let entries = entry_names(&r);
    picky.refuse.lock().unwrap().push(entries[0].clone());
    *picky.shut.lock().unwrap() = true;
    let _opens = Opens(picky.clone());
    empty_yes(&r);
    click_restore(&r);
    click_delete_now(&r);
    assert!(!root.join("trip.md").exists(), "not restored");
    assert_eq!(line(&r), (String::new(), false, String::new()), "no line");
    assert!(!empty_asks(&r), "Empty doesn't ask again");
    picky.open();
    let d = rx.recv_timeout(LAND).expect("Empty landed");
    d(&r.b);
    settle(&r);
    assert_eq!(*picky.threads.lock().unwrap(), ["notrino-copy"], "Empty's move alone: Delete Now never ran");
    assert_eq!(entry_names(&r), entries, "it wouldn't go");
    assert!(line(&r).1, "Empty's red line");
    r.release();
    settle(&r);
    assert!(empty_asks(&r), "Empty asks again");
    click_restore(&r);
    assert_eq!(line(&r).2, "Show", "restored");
    assert!(root.join("trip.md").exists());
}

/// Empty that lands on a window closed meanwhile: its line goes where notices go then, and once the window shows
/// again, Empty and Restore work again.
#[test]
fn empty_that_lands_on_a_closed_window_lets_go() {
    let (_d, root, r, picky) = picky_rig(Duration::from_secs(2));
    let rx = hopped(&r);
    two_waiting(&r, &root);
    let entries = entry_names(&r);
    picky.refuse.lock().unwrap().push(entries[0].clone());
    *picky.shut.lock().unwrap() = true;
    let _opens = Opens(picky.clone());
    let told = Rc::new(RefCell::new(Vec::new()));
    let t = told.clone();
    r.b.set_hidden_notice(move |n| t.borrow_mut().push(n.text().to_owned()));
    empty_yes(&r);
    r.b.closed();
    picky.open();
    let d = rx.recv_timeout(LAND).expect("Empty landed");
    d(&r.b);
    assert_eq!(*told.borrow(), ["Moved 1 to the Trash · 1 couldn't be moved"]);
    r.b.opened();
    r.release();
    settle(&r);
    on(&r, Page::Deleted);
    assert_eq!(deleted_rows(&r).len(), 1, "the one left");
    assert!(empty_asks(&r), "Empty asks again");
    click_restore(&r);
    assert_eq!(line(&r).2, "Show", "restored");
}

/// Empty whose result never comes back (its job dropped unrun: the copy thread refused it) still lets go once that's
/// known, through the hop: no line, and Restore works again.
#[test]
fn empty_whose_result_never_comes_back_lets_go() {
    let (_d, root, r, _hooks) = trash_rig(trip_and_other);
    let rx = hopped(&r);
    delete_trip(&r);
    on(&r, Page::Deleted);
    let land = r.b.empty_runs();
    click_restore(&r);
    assert!(!root.join("trip.md").exists(), "nothing while it runs");
    // Dropped where the copy thread would drop it.
    std::thread::spawn(move || drop(land)).join().unwrap();
    let d = rx.recv_timeout(LAND).expect("let go through the hop");
    d(&r.b);
    settle(&r);
    assert_eq!(line(&r), (String::new(), false, String::new()), "no line: nothing landed");
    click_restore(&r);
    assert!(root.join("trip.md").exists());
}

/// Empty whose job ends before the window goes on (the copy thread outran it) still lands through the hop, from the
/// copy thread, as one that ends later does: not here, at once.
#[test]
fn empty_that_ends_first_still_lands_through_the_hop() {
    let (_d, _root, r, hooks) = trash_rig(trip_and_other);
    let rx = hopped(&r);
    delete_trip(&r);
    on(&r, Page::Deleted);
    r.st.copies.ends_first();
    empty_yes(&r);
    assert!(r.b.emptying.get(), "it waits for the hop");
    let d = rx.recv_timeout(LAND).expect("Empty landed through the hop");
    d(&r.b);
    settle(&r);
    assert!(!r.b.emptying.get());
    assert_eq!(hooks.in_trash().len(), 1, "moved to the Trash");
}

/// Empty asked for while a row's Restore is done and the page still lists it leaves that row's entry as it is (here
/// it holds a picture the restore couldn't put back, its name taken): only the other entry goes.
#[test]
fn empty_leaves_the_entry_of_a_row_being_restored() {
    let (_d, root, r, hooks) = trash_rig(trip_and_other);
    let rx = hopped(&r);
    delete_trip(&r);
    let trip = deleted::entries(&r.st.hidden).unwrap().remove(0).0;
    std::fs::create_dir_all(root.join("trip.assets")).unwrap();
    std::fs::write(root.join("trip.assets/a.png"), "another a.png").unwrap();
    on(&r, Page::Deleted);
    click_restore(&r);
    assert_eq!(line(&r).2, "Show", "restored");
    assert!(trip.join("trip.assets/a.png").exists(), "its name taken, it stays");
    let other = deleted::move_in(&root, &r.st.hidden, Path::new("o.md"), &deleted::Pictures::None, chrono::Utc::now());
    let other = other.unwrap();
    empty_yes(&r);
    let d = rx.recv_timeout(LAND).expect("Empty landed");
    d(&r.b);
    settle(&r);
    assert_eq!(hooks.in_trash(), [other.file_name().unwrap().to_string_lossy().into_owned()]);
    assert!(trip.join("trip.assets/a.png").exists(), "the restored row's entry stays");
}
