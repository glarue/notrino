//! The Conflicts page on the window: a region's buttons pick a side (Save turns on once every region is picked), Save
//! writes the note and puts its copy in the Trash, Undo brings an automatic merge's copy back as a choice, and a
//! duplicate's buttons act on it. The engine's Trash is the tests' own (`TestHooks`), and no sync worker runs: a test
//! runs the engine itself where the worker's run would follow.
use chrono::{DateTime, FixedOffset, Local, TimeZone};
use notrino_core::fsutil::hex_hash;
use notrino_core::history::Source;
use notrino_core::note::note_key;
use notrino_core::syncer::{CopyRef, Found, Kind, Syncer};

use super::editing::settle;
use super::*;
use crate::sync::TestHooks;

const ID: &str = "01JD5Q2Z3N4X6Y7W8V9T0S1R2Q";
const LOG: &str = "log.md";
const LOG_COPY: &str = "log.sync-conflict-20261123-104200-ABCDEFG.md";

/// When the held copy is written: 10:00 on Nov 18, 2026, an hour east of UTC.
fn at() -> DateTime<FixedOffset> {
    FixedOffset::east_opt(3600).unwrap().with_ymd_and_hms(2026, 11, 18, 10, 0, 0).unwrap()
}

/// The Conflicts rig: the notes `prep` writes in the vault, the engine's Trash `TestHooks`' folder, and the window
/// shown 1040 px wide on Today, its sidebar in.
pub(super) fn conflicts_rig(prep: impl FnOnce(&Path)) -> (tempfile::TempDir, PathBuf, Rig, Arc<TestHooks>) {
    let hooks = Arc::new(TestHooks::new());
    let h = hooks.clone();
    let (d, root, r) = vault_rig(prep, move |st| st.syncer = Arc::new(Syncer::new(st.store.clone(), st.history.clone(), h)));
    r.win.window().set_size(slint::LogicalSize::new(1040.0, 720.0));
    r.win.show().unwrap();
    r.b.opened();
    r.release();
    settle(&r);
    (d, root, r, hooks)
}

/// Opens the Conflicts page and lays it out.
pub(super) fn on_conflicts(r: &Rig) {
    r.b.open_page(Page::Conflicts);
    r.release();
    settle(r);
}

/// The note `n.md`: "Trip notes", then "day one"; its `updated` is the held copy's (`at`), so only its body differs.
pub(super) fn trip(root: &Path) {
    note_fm(root, "n.md", "2026-11-18T09:00", &format!("id: {ID}\nupdated: 2026-11-18T10:00:00+01:00\n"), "Trip notes\nday one\n");
}

/// `n.md` saved on this computer, and its held copy, which says "day two" where it says "day one": one region, the
/// note on the left (both sides were written here). Returns the held copy's path.
pub(super) fn hold(st: &AppState) -> PathBuf {
    let rel = Path::new("n.md");
    let x = std::fs::read_to_string(st.store.root().join(rel)).unwrap();
    st.history.wrote(note_key(rel, &x), rel, &x, None, false, 1_000).unwrap();
    let held = st.syncer.hold_body(rel, "Trip notes\nday two\n", at()).unwrap();
    st.syncer.run(at());
    held
}

/// `log.md` and another device's copy of it, each with a line added in its own place to the version both had: merged
/// at once, the copy in the Trash. Returns the note's own text and the copy's.
fn merged(st: &AppState) -> (String, String) {
    let log = |body: &str| format!("---\nid: {ID}\n---\n{body}");
    let (s, x, y) = (log("Daily log\ntwo\n"), log("Daily log\ntwo\nwalrus\n"), log("Daily log\nkestrel\ntwo\n"));
    let root = st.store.root();
    std::fs::write(root.join(LOG), &x).unwrap();
    crate::service::index_saved(st, Path::new(LOG));
    std::fs::write(root.join(LOG_COPY), &y).unwrap();
    let key = note_key(Path::new(LOG), &s);
    st.history.observed(key, Path::new(LOG), &s, Source::Seen, 1_000).unwrap();
    st.history.wrote(key, Path::new(LOG), &y, Some(&hex_hash(s.as_bytes())), false, 1_001).unwrap();
    let now = Local::now().fixed_offset();
    st.syncer.found(vec![Found { note: LOG.into(), copy: CopyRef::File(LOG_COPY.into()), kind: Kind::Definite }], now.timestamp_millis());
    st.syncer.run(now);
    assert_eq!(st.syncer.merged(now.timestamp_millis()).len(), 1, "merged");
    (x, y)
}

fn read(root: &Path, rel: &str) -> String {
    std::fs::read_to_string(root.join(rel)).unwrap()
}

/// The page's rows of `kind`.
fn rows_of(r: &Rig, kind: RowKind) -> Vec<crate::browse::model::Row> {
    r.b.model().rows().iter().filter(|x| x.kind == kind).cloned().collect()
}

/// The element labeled `label` highest on the page.
fn topmost(r: &Rig, label: &str) -> ElementHandle {
    let all = ElementHandle::find_by_accessible_label(&r.win, label);
    all.min_by(|a, b| a.absolute_position().y.total_cmp(&b.absolute_position().y)).unwrap_or_else(|| panic!("no {label:?}"))
}

/// The text `text` on the page (a `Text`, not a row named by it).
fn text_element(r: &Rig, text: &str) -> ElementHandle {
    let mut all = ElementHandle::find_by_accessible_label(&r.win, text).filter(|e| e.accessible_role() == Some(AccessibleRole::Text));
    all.next().unwrap_or_else(|| panic!("no text {text:?}"))
}

#[test]
fn picking_every_region_enables_save_and_save_writes_the_note() {
    let (_d, root, r, hooks) = conflicts_rig(trip);
    let held = hold(&r.st);
    on_conflicts(&r);
    assert_eq!(rows_of(&r, RowKind::ConflictRegion).len(), 1, "one region");
    assert_eq!(element(&r, "Save").accessible_enabled(), Some(false), "nothing picked yet");
    element(&r, "Keep other").invoke_accessible_default_action();
    settle(&r);
    assert!(r.asked().is_empty(), "a pick only changes the page");
    assert_eq!(element(&r, "Keep other").accessible_checked(), Some(true), "the pick reads as selected");
    assert_eq!(element(&r, "Keep this").accessible_checked(), Some(false));
    assert_eq!(element(&r, "Save").accessible_enabled(), Some(true));
    element(&r, "Save").invoke_accessible_default_action();
    assert!(read(&root, "n.md").ends_with("---\nTrip notes\nday two\n"), "the other side's text: {}", read(&root, "n.md"));
    assert!(!root.join(&held).exists());
    assert_eq!(hooks.in_trash(), [held.file_name().unwrap().to_string_lossy().into_owned()], "the held copy");
    assert_eq!(r.asked(), [(Page::Conflicts, Seek::Newest)], "the page loads again");
    r.release();
    assert!(rows_of(&r, RowKind::ConflictNote).is_empty(), "nothing waits");
}

/// Save over a note that changed since the page loaded writes nothing: the page loads again, without the note's
/// picks.
#[test]
fn a_save_over_a_changed_note_reloads_the_page_without_its_picks() {
    let (_d, root, r, hooks) = conflicts_rig(trip);
    let held = hold(&r.st);
    on_conflicts(&r);
    element(&r, "Keep other").invoke_accessible_default_action();
    let outside = read(&root, "n.md").replace("day one", "day three");
    std::fs::write(root.join("n.md"), &outside).unwrap();
    element(&r, "Save").invoke_accessible_default_action();
    assert_eq!(read(&root, "n.md"), outside, "nothing written");
    assert!(root.join(&held).exists() && hooks.in_trash().is_empty());
    assert_eq!(r.asked(), [(Page::Conflicts, Seek::Newest)]);
    r.release();
    settle(&r);
    let picks: Vec<Option<i32>> = rows_of(&r, RowKind::ConflictRegion).iter().map(|x| x.pick).collect();
    assert_eq!(picks, [None], "the note's picks are gone");
    assert_eq!(element(&r, "Save").accessible_enabled(), Some(false));
}

/// A copy whose title differs from the note's asks about the whole front matter, then the body: the front matter's
/// region has no "Keep both", which would write two front matters into the note; the body's has.
#[test]
fn the_front_matters_region_offers_no_keep_both() {
    let note = |root: &Path| note_fm(root, "n.md", "2026-11-18T09:00", &format!("id: {ID}\ntitle: Trip\n"), "day one\n");
    let (_d, root, r, _hooks) = conflicts_rig(note);
    let held = "n (notrino conflict 2026-11-18 100000).md";
    std::fs::write(root.join(held), format!("---\nid: {ID}\ntitle: Journey\n---\nday two\n")).unwrap();
    r.st.syncer.found(vec![Found { note: "n.md".into(), copy: CopyRef::File(held.into()), kind: Kind::Held }], 0);
    r.st.syncer.run(at());
    on_conflicts(&r);
    assert_eq!(rows_of(&r, RowKind::ConflictRegion).len(), 2, "the front matter, then the body");
    let count = |label: &str| ElementHandle::find_by_accessible_label(&r.win, label).count();
    assert_eq!((count("Keep this"), count("Keep other"), count("Keep both")), (2, 2, 1));
}

#[test]
fn undo_from_the_page_brings_the_copy_back_as_a_choice() {
    let (_d, root, r, _hooks) = conflicts_rig(|_| {});
    let (x, y) = merged(&r.st);
    on_conflicts(&r);
    assert_eq!(rows_of(&r, RowKind::MergedItem).len(), 1);
    let undo = element(&r, "Undo");
    assert_eq!((undo.accessible_enabled(), undo.accessible_description()), (Some(true), Some("".into())));
    undo.invoke_accessible_default_action();
    assert_eq!(read(&root, LOG), x, "the note is back to its own text");
    assert_eq!(r.asked(), [(Page::Conflicts, Seek::Newest)], "the page loads again");
    r.release();
    assert!(rows_of(&r, RowKind::MergedItem).is_empty(), "the merge is undone");
    // The sync worker's run, which the action poked.
    r.st.syncer.run(Local::now().fixed_offset());
    r.b.notes_changed();
    r.release();
    settle(&r);
    let notes: Vec<String> = rows_of(&r, RowKind::ConflictNote).iter().map(|x| x.title.clone()).collect();
    assert_eq!(notes, ["Daily log"], "the copy waits for a choice");
    let sides: Vec<(String, String)> = rows_of(&r, RowKind::ConflictRegion).iter().map(|x| (x.title.clone(), x.alt.clone())).collect();
    assert!(sides.iter().any(|(a, b)| a.contains("kestrel") || b.contains("kestrel")), "{sides:?} has the copy's line ({y})");
}

/// Undo is off once the note changed since the merge, and says so.
#[test]
fn undo_is_off_once_the_note_changed_since() {
    let (_d, root, r, _hooks) = conflicts_rig(|_| {});
    merged(&r.st);
    std::fs::write(root.join(LOG), format!("---\nid: {ID}\n---\nDaily log\nrewritten\n")).unwrap();
    on_conflicts(&r);
    let undo = element(&r, "Undo");
    assert_eq!((undo.accessible_enabled(), undo.accessible_description()), (Some(false), Some("The note changed since".into())));
    undo.invoke_accessible_default_action();
    assert!(r.asked().is_empty(), "nothing runs");
}

#[test]
fn duplicate_buttons_act() {
    let (_d, root, r, hooks) = conflicts_rig(|root| {
        for (n, id) in [("a", "01JD5Q2Z3N4X6Y7W8V9T0S1R2A"), ("b", "01JD5Q2Z3N4X6Y7W8V9T0S1R2B")] {
            for f in [format!("{n}.md"), format!("{n} copy.md")] {
                note_fm(root, &f, "2026-11-18T09:00", &format!("id: {id}\n"), &format!("note {n}\n"));
            }
        }
    });
    on_conflicts(&r);
    let first = |r: &Rig| rows_of(r, RowKind::Duplicate).first().map(|x| x.key["d:".len()..].to_owned()).unwrap();
    assert_eq!(rows_of(&r, RowKind::Duplicate).len(), 2);
    let dup = first(&r);
    let id = |rel: &str| read(&root, rel).lines().find_map(|l| l.strip_prefix("id: ").map(str::to_owned)).unwrap();
    let note = format!("{}.md", &dup[..1]);
    topmost(&r, "Keep as separate note").invoke_accessible_default_action();
    assert_ne!(id(&dup), id(&note), "the duplicate has a new id");
    assert_eq!(r.asked(), [(Page::Conflicts, Seek::Newest)], "the page loads again");
    // The sync worker's run indexes what the action wrote.
    crate::service::index_saved(&r.st, Path::new(&dup));
    r.b.notes_changed();
    r.release();
    settle(&r);
    assert_eq!(rows_of(&r, RowKind::Duplicate).len(), 1);
    let other = first(&r);
    assert_ne!(other, dup);
    element(&r, "Move to Trash").invoke_accessible_default_action();
    assert!(!root.join(&other).exists());
    assert_eq!(hooks.in_trash(), [other], "in the Trash");
}

#[test]
fn the_sidebar_row_opens_the_page() {
    let (_d, _root, r, _hooks) = conflicts_rig(trip);
    hold(&r.st);
    r.b.notes_changed();
    r.release();
    settle(&r);
    let row = ElementHandle::find_by_accessible_label(&r.win, "Conflicts").find(|e| e.accessible_role() == Some(AccessibleRole::Button));
    row.expect("the sidebar's Conflicts row").invoke_accessible_default_action();
    assert_eq!(r.b.current(), Page::Conflicts);
    r.release();
    assert_eq!(r.b.shown_page(), Some(Page::Conflicts));
}

/// On a page at least 640 px wide, a region's two sides sit side by side and a duplicate's buttons follow its text;
/// on a narrower one, the right side is under the left and the buttons under the text.
#[test]
fn a_narrow_page_stacks_a_regions_sides_and_a_duplicates_buttons() {
    let (_d, _root, r, _hooks) = conflicts_rig(|root| {
        trip(root);
        for f in ["a.md", "a copy.md"] {
            note_fm(root, f, "2026-11-18T09:00", "id: 01JD5Q2Z3N4X6Y7W8V9T0S1R2A\n", "note a\n");
        }
    });
    hold(&r.st);
    on_conflicts(&r);
    let dup = rows_of(&r, RowKind::Duplicate)[0].title.clone();
    let at = |text: &str| text_element(&r, text).absolute_position();
    let merge = || element(&r, "Merge").absolute_position();
    let (left, right) = (at("day one"), at("day two"));
    assert!(left.y == right.y && left.x < right.x, "side by side: {left:?} {right:?}");
    assert!(merge().x > at(&dup).x && merge().y <= at(&dup).y, "after the text: {:?} {:?}", merge(), at(&dup));
    r.win.window().set_size(slint::LogicalSize::new(720.0, 720.0));
    settle(&r);
    let (left, right) = (at("day one"), at("day two"));
    assert!(left.x == right.x && left.y < right.y, "stacked: {left:?} {right:?}");
    assert!(merge().x == at(&dup).x && merge().y > at(&dup).y, "under the text: {:?} {:?}", merge(), at(&dup));
}

/// The key of the row selected on the page.
fn selected_key(r: &Rig) -> Option<String> {
    r.b.model().selected().map(|x| x.key.clone())
}

/// Resolve… goes to the Conflicts page at its note (`open_conflicts`): at the window's next show while it is hidden,
/// and the note's row selected once the page lists it, which may be only once it loads again after the sync worker's
/// next run made the held copy a choice.
#[test]
fn open_conflicts_selects_the_notes_row_once_the_page_lists_it() {
    let (_d, _root, r, _hooks) = conflicts_rig(trip);
    hold(&r.st);
    r.b.closed();
    r.b.open_conflicts(Some(PathBuf::from("n.md")));
    r.b.opened();
    r.release();
    settle(&r);
    assert_eq!(r.b.current(), Page::Conflicts);
    let row = rows_of(&r, RowKind::ConflictNote).remove(0);
    assert_eq!(selected_key(&r), Some(row.key), "the note's row");

    // A copy held just now is listed after the next run: the row is found as the page loads again then.
    let (_d, root, r, _hooks) = conflicts_rig(trip);
    let rel = Path::new("n.md");
    let x = read(&root, "n.md");
    r.st.history.wrote(note_key(rel, &x), rel, &x, None, false, 1_000).unwrap();
    r.st.syncer.hold_body(rel, "Trip notes\nday two\n", at()).unwrap();
    r.b.open_conflicts(Some(PathBuf::from("n.md")));
    r.release();
    settle(&r);
    assert_eq!(r.b.shown_page(), Some(Page::Conflicts));
    assert!(rows_of(&r, RowKind::ConflictNote).is_empty(), "not a choice yet");
    r.st.syncer.run(at());
    r.b.notes_changed();
    r.release();
    settle(&r);
    let row = rows_of(&r, RowKind::ConflictNote).remove(0);
    assert_eq!(selected_key(&r), Some(row.key));
    // Found, it isn't asked for again: the page loading again leaves the selection as the user left it.
    r.b.select(None);
    r.b.notes_changed();
    r.release();
    assert_eq!(selected_key(&r), None, "asked for once");
}
