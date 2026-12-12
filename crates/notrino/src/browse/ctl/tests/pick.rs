//! The `#` popup and the `[[` / `@@` link picker in the block being edited: the tags the sidebar last listed, and the
//! link rows the loader answers (`Reply::Pick`), held until `release` as the other replies are.
use super::editing::{body, edit_rig, enter, key, settle, today_note, typed};
use super::*;

/// Today's note, edited: in its day's folder, so a link from it is relative to that folder.
const NOTE: &str = "2026/11/2026-11-18/0900-n.md";

/// The picker's rows: label and detail.
fn pick_items(r: &Rig) -> Vec<(String, String)> {
    r.win.get_pick_items().iter().map(|x| (x.label.to_string(), x.count.to_string())).collect()
}

fn row(label: &str, detail: &str) -> (String, String) {
    (label.into(), detail.into())
}

/// Today's note `NOTE` ("start") edited, the keyboard at its end; older notes "Meeting notes" (Nov 4) and "Mango"
/// (Nov 3), and one tagged #work.
fn pick_rig() -> (tempfile::TempDir, PathBuf, Rig) {
    pick_rig_with(|_| {})
}

/// `pick_rig`, with the notes `more` writes too.
fn pick_rig_with(more: impl FnOnce(&Path)) -> (tempfile::TempDir, PathBuf, Rig) {
    let (d, root, r) = edit_rig(|root| {
        today_note(root, NOTE, "09:00", "start");
        note_fm(root, "2026/11/2026-11-05/0900-w.md", "2026-11-05T09:00", "tags:\n  - work\n", "worth it");
        note_fm(root, "2026/11/2026-11-04/0900-meeting.md", "2026-11-04T09:00", "", "Meeting notes");
        note_fm(root, "2026/11/2026-11-03/0900-mango.md", "2026-11-03T09:00", "", "Mango");
        more(root);
    });
    enter(&r, NOTE);
    assert!(r.b.editing() && r.win.get_column_has_keyboard());
    (d, root, r)
}

/// The pick replies the loader holds.
fn picks_held(r: &Rig) -> usize {
    r.held.borrow().iter().filter(|x| matches!(x, Reply::Pick { .. })).count()
}

/// `#wo` offers the tags the sidebar last listed, and Enter writes `#work` in its place; `[[me` asks the loader for its
/// rows and Enter writes the note's Markdown link, relative to the edited note's folder. Each is one undo step, and an
/// undo opens no picker. ↑ and ↓ move through the rows, wrapping, and Tab accepts too.
#[test]
fn the_link_and_tag_pickers_work_in_the_block_editor() {
    let (_d, _root, r) = pick_rig();
    typed(&r, " #wo");
    assert!(r.win.get_pick_open() && !r.win.get_pick_wide());
    assert_eq!(pick_items(&r), [row("#work", "1")]);
    assert_eq!(r.win.get_pick_sel(), 0);
    assert_eq!(picks_held(&r), 0, "tags are no request");
    key(&r, &[], K::Return);
    assert!(!r.win.get_pick_open());
    assert_eq!(r.b.column().joined(), "start #work", "no newline");
    key(&r, &[K::Control], "z");
    assert_eq!(r.b.column().joined(), "start #wo", "one undo step");
    assert!(!r.win.get_pick_open(), "an undo opens no picker");

    typed(&r, " [[me");
    assert!(!r.win.get_pick_open(), "its rows are on their way");
    r.release();
    assert!(r.win.get_pick_open() && r.win.get_pick_wide());
    assert_eq!(pick_items(&r), [row("Meeting notes", "Nov 4")]);
    key(&r, &[], K::Return);
    assert!(!r.win.get_pick_open());
    assert_eq!(r.b.column().joined(), "start #wo [Meeting notes](../2026-11-04/0900-meeting.md)", "no newline");
    key(&r, &[K::Control], "z");
    assert_eq!(r.b.column().joined(), "start #wo [[me", "one undo step");
    assert!(!r.win.get_pick_open() && picks_held(&r) == 0, "an undo opens no picker, nor asks for rows");

    key(&r, &[], K::Backspace);
    r.release();
    assert_eq!(pick_items(&r), [row("Meeting notes", "Nov 4"), row("Mango", "Nov 3")]);
    key(&r, &[], K::DownArrow);
    assert_eq!(r.win.get_pick_sel(), 1);
    key(&r, &[], K::DownArrow);
    assert_eq!(r.win.get_pick_sel(), 0, "wraps");
    key(&r, &[], K::UpArrow);
    assert_eq!(r.win.get_pick_sel(), 1, "wraps");
    assert_eq!(r.b.column().joined(), "start #wo [[m", "the keys were the picker's");
    key(&r, &[], K::Tab);
    assert_eq!(r.b.column().joined(), "start #wo [Mango](../2026-11-03/0900-mango.md)");
    assert!(!r.win.get_pick_open());
    assert!(ElementHandle::find_by_accessible_label(&r.win, "Link suggestions").next().is_none(), "closed: not drawn");

    // A click on a row accepts it.
    typed(&r, " #w");
    let list = element(&r, "Tag suggestions");
    assert!(list.size().height > 0.0, "drawn at the caret");
    // The list's own row (the sidebar lists the tag too).
    let rows = list.query_descendants().match_accessible_role(AccessibleRole::ListItem).find_all();
    let labels: Vec<String> = rows.iter().filter_map(|x| x.accessible_label().map(|l| l.to_string())).collect();
    assert_eq!(labels, ["#work"]);
    rows[0].mock_single_click(PointerEventButton::Left);
    settle(&r);
    assert_eq!(r.b.column().joined(), "start #wo [Mango](../2026-11-03/0900-mango.md) #work");
    assert!(!r.win.get_pick_open());
}

/// Esc closes the picker first (a reply on its way then shows nothing), then finishes the edit (saved), and never
/// hides the window.
#[test]
fn esc_closes_the_picker_first_then_finishes_and_never_hides_the_window() {
    let (_d, root, r) = pick_rig();
    typed(&r, " [[me");
    r.release();
    assert!(r.win.get_pick_open());
    typed(&r, "e");
    assert_eq!(picks_held(&r), 1, "the rows for `mee` are on their way");
    key(&r, &[], K::Escape);
    assert!(!r.win.get_pick_open(), "Esc closes the picker first");
    assert!(r.b.editing() && r.win.get_column_has_keyboard(), "the edit goes on");
    r.release();
    assert!(!r.win.get_pick_open(), "the rows that came after are dropped");
    assert_eq!(r.b.column().joined(), "start [[mee");
    key(&r, &[], K::Escape);
    assert!(!r.b.editing() && !r.win.get_column_mode(), "then Esc finishes");
    assert_eq!(body(&root, NOTE), "start [[mee", "saved");
    key(&r, &[], K::Escape);
    assert!(r.inputs.borrow().is_empty(), "Esc never hides the window");
}

/// The keyboard moved to another run (no edit since) that holds the same text where the query was: Enter there only
/// closes the popup: no link written in a run the rows weren't asked for, and no newline while the popup shows.
#[test]
fn a_link_row_is_accepted_only_in_the_run_its_query_was_typed_in() {
    let (_d, _root, r) = edit_rig(|root| {
        today_note(root, "n.md", "09:00", "x [[mee\n![s](n.assets/s.png)\nx [[me");
        std::fs::create_dir_all(root.join("n.assets")).unwrap();
        std::fs::write(root.join("n.assets/s.png"), crate::thumbs::test_png(40, 20)).unwrap();
        note_fm(root, "m.md", "2026-11-04T09:00", "", "Meeting notes");
    });
    enter(&r, "n.md");
    typed(&r, "e");
    r.release();
    assert_eq!(pick_items(&r)[0], row("Meeting notes", "Nov 4"));
    r.win.invoke_focus_run(0, 7);
    settle(&r);
    assert_eq!(r.b.column().keyboard(&r.win), Some((0, 7, 7)));
    key(&r, &[], K::Return);
    assert!(!r.win.get_pick_open());
    assert_eq!(r.b.column().joined(), "x [[mee\n![s](n.assets/s.png)\nx [[mee", "no link, no newline");
    key(&r, &[], K::Return);
    assert_eq!(r.b.column().joined(), "x [[mee\n\n![s](n.assets/s.png)\nx [[mee", "the next Enter is the run's");
}

/// The rows for an older query that come after the newest query's are dropped: the picker shows the newest's.
#[test]
fn a_late_pick_reply_for_an_older_query_is_dropped() {
    let (_d, _root, r) = pick_rig();
    typed(&r, " [[m");
    typed(&r, "e");
    let mut replies: Vec<Reply> = r.held.borrow_mut().drain(..).collect();
    assert_eq!(replies.iter().filter(|x| matches!(x, Reply::Pick { .. })).count(), 3, "``, `m`, `me`");
    let newest = replies.pop().unwrap();
    r.b.on_reply(newest);
    assert_eq!(pick_items(&r), [row("Meeting notes", "Nov 4")]);
    for older in replies {
        r.b.on_reply(older);
    }
    assert_eq!(pick_items(&r), [row("Meeting notes", "Nov 4")], "still the rows for `me`");
    assert!(r.win.get_pick_open());
}

/// The picker's row labels.
fn labels(r: &Rig) -> Vec<String> {
    pick_items(r).into_iter().map(|(l, _)| l).collect()
}

/// "Mortgage", written Nov 2.
fn mortgage(root: &Path) {
    note_fm(root, "2026/11/2026-11-02/0900-mortgage.md", "2026-11-02T09:00", "", "Mortgage");
}

/// Enter while the newest query's rows are still on their way accepts the row on show, over the whole query typed
/// since: never a newline while the popup shows. The rows that come after are dropped.
#[test]
fn enter_before_the_newest_rows_arrive_accepts_the_row_on_show_over_the_whole_query() {
    let (_d, _root, r) = pick_rig();
    typed(&r, " [[me");
    r.release();
    assert_eq!(pick_items(&r), [row("Meeting notes", "Nov 4")]);
    typed(&r, "e");
    assert_eq!(picks_held(&r), 1, "the rows for `mee` are on their way");
    assert!(r.win.get_pick_open(), "`me`'s rows still show");
    key(&r, &[], K::Return);
    assert_eq!(r.b.column().joined(), "start [Meeting notes](../2026-11-04/0900-meeting.md)", "over `[[mee`, no newline");
    assert!(!r.win.get_pick_open());
    r.release();
    assert!(!r.win.get_pick_open(), "the rows that come after are dropped");
}

/// ↓ then Enter while the newest query's rows are on their way accepts the row picked among those on show.
#[test]
fn down_then_enter_before_the_newest_rows_arrive_accepts_the_row_picked() {
    let (_d, _root, r) = pick_rig_with(mortgage);
    typed(&r, " [[m");
    r.release();
    assert_eq!(labels(&r), ["Meeting notes", "Mango", "Mortgage"]);
    key(&r, &[], K::DownArrow);
    typed(&r, "a");
    assert_eq!(picks_held(&r), 1, "the rows for `ma` are on their way");
    key(&r, &[], K::Return);
    assert_eq!(r.b.column().joined(), "start [Mango](../2026-11-03/0900-mango.md)", "Mango, over `[[ma`");
}

/// When newer rows arrive, a row picked with ↑ or ↓ stays picked where it is among them; an untouched pick is the first
/// row.
#[test]
fn a_row_picked_stays_picked_when_newer_rows_arrive() {
    let (_d, _root, r) = pick_rig_with(mortgage);
    typed(&r, " [[m");
    r.release();
    assert_eq!(labels(&r), ["Meeting notes", "Mango", "Mortgage"]);
    key(&r, &[], K::DownArrow);
    typed(&r, "o");
    r.release();
    assert_eq!(labels(&r), ["Mortgage", "Meeting notes", "Mango"]);
    assert_eq!(r.win.get_pick_sel(), 2, "Mango, where it is now");
    key(&r, &[], K::Return);
    assert_eq!(r.b.column().joined(), "start [Mango](../2026-11-03/0900-mango.md)");
    key(&r, &[K::Control], "z");
    assert_eq!(r.b.column().joined(), "start [[mo");
    key(&r, &[], K::Backspace);
    r.release();
    assert_eq!((labels(&r)[0].as_str(), r.win.get_pick_sel()), ("Meeting notes", 0));
    typed(&r, "o");
    r.release();
    assert_eq!((labels(&r)[0].as_str(), r.win.get_pick_sel()), ("Mortgage", 0), "untouched: the first row");
}

/// A new link query (another opener) hides the rows of the last one until its own arrive.
#[test]
fn a_new_link_query_hides_the_last_ones_rows_until_its_own_arrive() {
    let (_d, _root, r) = pick_rig();
    typed(&r, " [[me");
    r.release();
    assert!(r.win.get_pick_open());
    typed(&r, " @@");
    assert!(!r.win.get_pick_open(), "`me`'s rows don't stand for the `@@` query");
    r.release();
    assert!(r.win.get_pick_open());
    assert_eq!(pick_items(&r)[0], row("Today", "day"));
}

/// With the find bar left open and the keyboard back in the editor, ↑ ↓ Enter and Tab still go to the picker.
#[test]
fn the_picker_keeps_its_keys_with_the_find_bar_open() {
    let (_d, _root, r) = pick_rig();
    key(&r, &[K::Control], "f");
    assert!(r.win.get_find_open() && !r.win.get_column_has_keyboard());
    r.win.invoke_focus_run(0, 5);
    settle(&r);
    assert!(r.win.get_column_has_keyboard() && r.win.get_find_open());
    typed(&r, " [[m");
    r.release();
    assert_eq!(labels(&r), ["Meeting notes", "Mango"]);
    key(&r, &[], K::DownArrow);
    assert_eq!(r.win.get_pick_sel(), 1);
    key(&r, &[], K::Return);
    assert_eq!(r.b.column().joined(), "start [Mango](../2026-11-03/0900-mango.md)", "no newline");
    assert!(r.win.get_find_open(), "the find bar stays open");
}

/// A note not created yet (its session's target is new): a link from it climbs to the notes folder's root
/// (`note_dir(None)`), as one from the panel's compose does.
#[test]
fn a_link_in_a_note_not_created_yet_climbs_to_the_root() {
    let (_d, _root, r) = pick_rig();
    let k = r.b.session().as_ref().unwrap().key().to_string();
    *r.b.session.borrow_mut() = Some(EditSession::new_note(k, "", Vec::new()));
    typed(&r, " [[me");
    r.release();
    key(&r, &[], K::Return);
    assert_eq!(r.b.column().joined(), "start [Meeting notes](../../../2026/11/2026-11-04/0900-meeting.md)");
}

/// On a page shorter than the view (its rows start at the stream's top), the `#` popup shows under the caret's line,
/// and over it when the view's foot leaves no room below: the editor's place (`edit-y`) and the view's edges it
/// measures against (`viewport-y - edit-y`) are both the stream's.
#[test]
fn the_popup_shows_under_the_caret_on_a_short_page() {
    let (_d, _root, r) = edit_rig(|root| {
        today_note(root, "2026/11/2026-11-18/1000-m.md", "10:00", "a later note, above it");
        today_note(root, NOTE, "09:00", "start");
        note_fm(root, "2026/11/2026-11-05/0900-w.md", "2026-11-05T09:00", "tags:\n  - work\n", "worth it");
    });
    r.win.window().set_size(slint::LogicalSize::new(1040.0, 720.0));
    settle(&r);
    // The caret's top in the stream, as the page hears of it.
    let caret = Rc::new(std::cell::Cell::new(None));
    let c = caret.clone();
    r.win.on_edit_caret_moved(move |y| c.set(Some(y)));
    enter(&r, NOTE);
    typed(&r, " #wo");
    assert!(r.win.get_pick_open());
    assert_eq!(r.win.get_viewport_y(), 0.0, "a short page");
    let stream = ElementHandle::find_by_element_id(&r.win, "BrowsePage::flick").next().expect("the stream");
    let (top, height) = (stream.absolute_position().y, stream.size().height);
    let line = top + caret.get().expect("the caret's place");
    let popup = ElementHandle::find_by_accessible_label(&r.win, "Tag suggestions").next().expect("the popup");
    let (at, size) = (popup.absolute_position(), popup.size());
    assert_eq!(at.y, line + 18.0 + 4.0, "under the caret's line");
    assert!(at.y + size.height <= top + height, "inside the view: {at:?} {size:?}, the view's foot {}", top + height);
    // The window made shorter, the view's foot halfway down where the popup shows: it shows over the caret's line.
    let below = line + 18.0 + 4.0;
    let win_h = r.win.window().size().to_logical(r.win.window().scale_factor()).height;
    r.win.window().set_size(slint::LogicalSize::new(1040.0, win_h - (top + height - below - size.height / 2.0)));
    settle(&r);
    let stream = ElementHandle::find_by_element_id(&r.win, "BrowsePage::flick").next().expect("the stream");
    assert_eq!((stream.absolute_position().y, r.win.get_viewport_y()), (top, 0.0), "the page where it was");
    let popup = ElementHandle::find_by_accessible_label(&r.win, "Tag suggestions").next().expect("the popup");
    let (at, size) = (popup.absolute_position(), popup.size());
    assert_eq!(at.y + size.height, line - 4.0, "over the caret's line");
    assert!(at.y >= top, "inside the view");
}
