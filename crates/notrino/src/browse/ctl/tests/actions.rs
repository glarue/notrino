//! A note's actions in browse: while a note block is selected, × on its pills removes a tag, `+ tag` opens the tag
//! field to add one, and ⋯ (or a right-click on the block) opens its menu; a pill's right-click offers to take it off
//! the note. Each change is one write on the I/O worker, then the page loads again. A note deleted (its menu's Delete,
//! ⌘⌫) leaves the page at once and goes once its Undo is over. The window shows on Today (Nov 18, 2026) and the
//! loader's replies wait for `release`, as in the editing tests.
use std::time::{Duration, Instant};

use notrino_core::syncer::Syncer;

use super::add::{on, select_note};
use super::conflicts::{conflicts_rig, hold, on_conflicts, trip};
use super::editing::{body, edit_rig, edit_rig_with, enter, key, on_disk, settle, typed, WAIT};
use super::*;
use crate::note_actions::waiting;
use crate::sync::TestHooks;

/// Front matter with a fresh id, then `extra`.
pub(super) fn fm(extra: &str) -> String {
    format!("id: {}\n{extra}", ulid::Ulid::new())
}

/// `n.md`, today: "Try basil #sailing and #soup."; and `o.md`, today too, tagged `#soup`.
fn gc(root: &Path) {
    note_fm(root, "n.md", "2026-11-18T09:00", &fm(""), "Try basil #sailing and #soup.\n");
    note_fm(root, "o.md", "2026-11-18T08:00", &fm(""), "other #soup\n");
}

/// The context menu's items.
fn menu(r: &Rig) -> Vec<String> {
    r.win.get_context_menu().iter().map(|m| m.label.to_string()).collect()
}

/// The tag field's suggestions.
pub(super) fn suggestions(r: &Rig) -> Vec<String> {
    r.win.get_tag_field_items().iter().map(|t| t.label.to_string()).collect()
}

/// How many elements are named `label`.
fn count(r: &Rig, label: &str) -> usize {
    ElementHandle::find_by_accessible_label(&r.win, label).count()
}

/// A write lands, and the page it loaded again is laid out.
fn landed(r: &Rig) {
    settle(r);
    r.release();
    settle(r);
}

/// The tags of the note `rel`'s row.
pub(super) fn tags_of(r: &Rig, rel: &str) -> Vec<String> {
    r.b.model().rows()[row_of_note(r, rel)].tags.clone()
}

/// Right-clicks the window at the middle of `e`'s first line (8 px in, 8 px down).
fn right_click(r: &Rig, e: &ElementHandle) {
    let p = e.absolute_position();
    let at = LogicalPosition::new(p.x + 8.0, p.y + 8.0);
    let w = r.win.window();
    w.dispatch_event(WindowEvent::PointerMoved { position: at });
    w.dispatch_event(WindowEvent::PointerPressed { position: at, button: PointerEventButton::Right });
    w.dispatch_event(WindowEvent::PointerReleased { position: at, button: PointerEventButton::Right });
    settle(r);
}

/// Only the selected note block shows × on its pills, a `+ tag` pill and ⋯: after the pin button on a page that can pin
/// it, in its place on one that can't.
#[test]
fn a_selected_block_shows_remove_on_its_pills_an_add_pill_and_note_actions() {
    let (_d, _root, r) = edit_rig(gc);
    let labels = ["Remove tag sailing", "Remove tag soup", "Add tag", "Note actions"];
    for l in labels {
        assert_eq!(count(&r, l), 0, "{l}: nothing until a block is selected");
    }
    select_note(&r, "n.md");
    for l in labels {
        assert_eq!(count(&r, l), 1, "{l}");
    }
    let (pin, more) = (element(&r, "Pin to this page"), element(&r, "Note actions"));
    assert!(more.absolute_position().x > pin.absolute_position().x, "⋯ after the pin");
    for l in ["Remove tag soup", "Add tag", "Note actions"] {
        let e = element(&r, l);
        assert!(e.absolute_position().x + e.size().width <= r.win.window().size().width as f32, "{l} on screen");
    }
    select_note(&r, "o.md");
    assert_eq!(count(&r, "Remove tag sailing"), 0, "only the selected block's");
    assert_eq!((count(&r, "Remove tag soup"), count(&r, "Add tag"), count(&r, "Note actions")), (1, 1, 1));
    // A Search page can't pin: ⋯ takes the pin's place.
    on(&r, Page::Search("basil".into()));
    select_note(&r, "n.md");
    assert_eq!((count(&r, "Pin to this page"), count(&r, "Note actions")), (0, 1));
}

/// × on a pill takes the tag off the note: out of its front matter, or, written in its text, the `#` goes and the word
/// stays. The page loads again without its pill; nothing else in the file changes.
#[test]
fn removing_a_pill_drops_the_tag_from_the_file() {
    let (_d, root, r) = edit_rig(|root| {
        note_fm(root, "n.md", "2026-11-18T09:00", &fm("tags:\n  - sailing\n"), "Try basil and #soup.\n");
    });
    select_note(&r, "n.md");
    let (fm0, _) = on_disk(&root, "n.md");
    element(&r, "Remove tag sailing").invoke_accessible_default_action();
    landed(&r);
    let (fm1, text) = on_disk(&root, "n.md");
    assert!(!fm1.iter().any(|l| l.contains("sailing")), "{fm1:?}");
    assert_eq!(fm1.len(), fm0.len() - 1, "only the tag's line: {fm0:?} → {fm1:?}");
    assert_eq!(text, "Try basil and #soup.\n", "the text untouched");
    assert_eq!(tags_of(&r, "n.md"), ["soup"], "the page loaded again");
    element(&r, "Remove tag soup").invoke_accessible_default_action();
    landed(&r);
    assert_eq!(on_disk(&root, "n.md").1, "Try basil and soup.\n", "the word stays, its # goes");
    assert!(tags_of(&r, "n.md").is_empty());
    assert_eq!(status(&r), (String::new(), false));
}

/// `+ tag` opens the tag field with the keyboard, offering the tags the sidebar lists but the note's own; Add is off
/// until the name is a tag. Enter adds the name as typed (a leading `#` dropped) to the note's front matter, its text
/// untouched, and the page shows its pill. Esc closes the field and writes nothing.
#[test]
fn adding_a_tag_from_the_field_writes_front_matter_and_shows_its_pill() {
    let (_d, root, r) = edit_rig(|root| {
        note_fm(root, "n.md", "2026-11-18T09:00", &fm(""), "Try basil #sailing.\n");
        note_fm(root, "o.md", "2026-11-17T09:00", &fm(""), "#soup #sailing #hobbyx\n");
    });
    select_note(&r, "n.md");
    let before = std::fs::read(root.join("n.md")).unwrap();
    element(&r, "Add tag").invoke_accessible_default_action();
    settle(&r);
    assert!(r.win.get_tag_field_open() && r.win.get_tag_field_focused(), "open, with the keyboard");
    assert_eq!(r.win.get_tag_field_action(), "Add");
    assert!(!r.win.get_tag_field_ok(), "off while empty");
    let all = suggestions(&r);
    assert!(all.contains(&"#soup".to_string()) && all.contains(&"#hobbyx".to_string()), "{all:?}");
    assert!(!all.contains(&"#sailing".to_string()), "the note's own left out: {all:?}");
    typed(&r, "#hobby");
    assert_eq!(suggestions(&r), ["#hobbyx"]);
    assert!(r.win.get_tag_field_ok());
    typed(&r, " x");
    assert!(!r.win.get_tag_field_ok(), "no tag: {:?}", r.win.get_tag_field_text());
    key(&r, &[], K::Return);
    assert!(r.win.get_tag_field_open(), "Enter does nothing while Add is off");
    key(&r, &[], K::Escape);
    assert!(!r.win.get_tag_field_open(), "Esc closes it");
    assert_eq!(std::fs::read(root.join("n.md")).unwrap(), before, "nothing written");
    element(&r, "Add tag").invoke_accessible_default_action();
    settle(&r);
    assert_eq!(r.win.get_tag_field_text(), "", "a fresh field");
    typed(&r, "#hobby");
    key(&r, &[], K::Return);
    assert!(!r.win.get_tag_field_open(), "Enter adds and closes it");
    landed(&r);
    let (fm, text) = on_disk(&root, "n.md");
    assert!(fm.iter().any(|l| l.contains("hobby") && !l.contains("hobbyx")), "the name as typed: {fm:?}");
    assert_eq!(text, "Try basil #sailing.\n", "the text untouched");
    assert!(tags_of(&r, "n.md").contains(&"hobby".to_string()), "{:?}", tags_of(&r, "n.md"));
    assert_eq!(status(&r), (String::new(), false));
    // ↓ picks a suggestion: Enter adds it, as the sidebar writes it.
    element(&r, "Add tag").invoke_accessible_default_action();
    settle(&r);
    typed(&r, "s");
    assert_eq!(suggestions(&r), ["#soup"], "not sailing, the note's own");
    key(&r, &[], K::DownArrow);
    assert_eq!(r.win.get_tag_field_sel(), 0);
    key(&r, &[], K::Return);
    landed(&r);
    let tags = tags_of(&r, "n.md");
    assert!(tags.contains(&"soup".to_string()) && tags.contains(&"hobby".to_string()), "{tags:?}");
    assert_eq!(on_disk(&root, "n.md").1, "Try basil #sailing.\n");
}

/// The note's menu, from ⋯ or a right-click on the block (which selects it first): "Add tag…", then "Remove #tag" for
/// each of its tags, then a separator and "Delete". Its items act on that note.
#[test]
fn the_note_menu_lists_add_and_a_remove_per_tag() {
    let (_d, root, r) = edit_rig(gc);
    let want = ["Add tag…", "Remove #sailing", "Remove #soup", "Delete"];
    select_note(&r, "n.md");
    element(&r, "Note actions").invoke_accessible_default_action();
    settle(&r);
    assert_eq!(menu(&r), want, "from ⋯");
    assert!(r.win.get_context_menu_open());
    let seps: Vec<bool> = r.win.get_context_menu().iter().map(|m| m.sep_before).collect();
    assert_eq!(seps, [false, false, false, true], "a separator before Delete");
    select_note(&r, "o.md");
    r.win.invoke_note_menu(row_of_note(&r, "n.md") as i32, 40.0, 40.0);
    settle(&r);
    assert_eq!(menu(&r), want, "from a right-click");
    assert_eq!(r.b.model().sel_index(), Some(row_of_note(&r, "n.md")), "the right-click selected it");
    key(&r, &[], K::Escape);
    assert!(!r.win.get_context_menu_open(), "Esc closes it");
    // A real right-click on the block's text.
    select_note(&r, "o.md");
    right_click(&r, &element(&r, "Try basil #sailing and #soup."));
    assert!(r.win.get_context_menu_open());
    assert_eq!((menu(&r), r.b.model().sel_index()), (want.map(String::from).to_vec(), Some(row_of_note(&r, "n.md"))));
    // "Remove #soup" removes it.
    r.win.invoke_context_menu_pick(2);
    landed(&r);
    assert_eq!(on_disk(&root, "n.md").1, "Try basil #sailing and soup.\n");
    assert_eq!(tags_of(&r, "n.md"), ["sailing"]);
    // "Add tag…" opens the tag field.
    r.win.invoke_note_menu(row_of_note(&r, "n.md") as i32, 40.0, 40.0);
    settle(&r);
    assert_eq!(menu(&r), ["Add tag…", "Remove #sailing", "Delete"]);
    r.win.invoke_context_menu_pick(0);
    settle(&r);
    assert!(r.win.get_tag_field_open() && r.win.get_tag_field_focused());
}

/// A pill's right-click (selecting its block first) offers "Remove from this note", which takes that tag off.
#[test]
fn a_pill_menu_offers_remove_from_this_note() {
    let (_d, root, r) = edit_rig(gc);
    let at = row_of_note(&r, "n.md");
    r.win.invoke_pill_menu(at as i32, 1, 30.0, 30.0);
    settle(&r);
    assert_eq!(menu(&r), ["Remove from this note", "Rename tag…"]);
    assert_eq!(r.b.model().sel_index(), Some(at), "selected first");
    r.win.invoke_context_menu_pick(0);
    assert!(!r.win.get_context_menu_open(), "picked, it closes");
    landed(&r);
    assert_eq!(on_disk(&root, "n.md").1, "Try basil #sailing and soup.\n");
    // A real right-click on the pill (the page's: the sidebar's tag row comes first).
    let pill = ElementHandle::find_by_accessible_label(&r.win, "#sailing")
        .filter(|e| e.accessible_role() == Some(AccessibleRole::Button))
        .last()
        .expect("the pill");
    right_click(&r, &pill);
    assert!(r.win.get_context_menu_open());
    assert_eq!(menu(&r), ["Remove from this note", "Rename tag…"]);
}

/// The page's pill labeled `label` (the sidebar's tag row comes first).
fn page_pill(r: &Rig, label: &str) -> ElementHandle {
    let pills = ElementHandle::find_by_accessible_label(&r.win, label).filter(|e| e.accessible_role() == Some(AccessibleRole::Button));
    pills.last().unwrap_or_else(|| panic!("no pill {label:?}"))
}

/// A pill acts on the tag it shows, though a tag before it in the note has none (shown inline): its click opens that
/// tag's page, and its right-click's "Remove from this note" takes that tag off, the inline one kept.
#[test]
fn a_shown_pill_acts_on_its_own_tag() {
    let (_d, root, r) = edit_rig(|root| note_fm(root, "n.md", "2026-11-18T09:00", &fm("tags: [work]\n"), "#art is life\n"));
    assert_eq!(tags_of(&r, "n.md"), ["art", "work"], "the one pill is the note's second tag");
    page_pill(&r, "#work").invoke_accessible_default_action();
    assert_eq!(r.b.current(), Page::Tag("work".into()));
    r.release();
    settle(&r);
    // On #work's page, the block isn't selected and its one pill is #work's.
    assert_eq!(r.b.model().sel_index(), None);
    right_click(&r, &page_pill(&r, "#work"));
    assert_eq!(menu(&r), ["Remove from this note", "Rename tag…"]);
    r.win.invoke_context_menu_pick(0);
    landed(&r);
    let (fm, text) = on_disk(&root, "n.md");
    assert!(!fm.iter().any(|l| l.contains("work")), "{fm:?}");
    assert_eq!(text, "#art is life\n", "the inline tag kept");
}

/// No menu on rows that aren't a note's: the Ghost, the add row, and the Conflicts page's.
#[test]
fn conflict_rows_and_the_ghost_have_no_note_menu() {
    let (_d, _root, r) = edit_rig(gc);
    let rows: Vec<(usize, RowKind)> = r.b.model().rows().iter().enumerate().map(|(i, x)| (i, x.kind)).collect();
    let others: Vec<usize> = rows.iter().filter(|(_, k)| matches!(k, RowKind::Ghost | RowKind::AddRow)).map(|x| x.0).collect();
    assert_eq!(others.len(), 2, "{rows:?}");
    for i in others {
        r.win.invoke_note_menu(i as i32, 40.0, 40.0);
        r.win.invoke_pill_menu(i as i32, 0, 40.0, 40.0);
        settle(&r);
        assert!(!r.win.get_context_menu_open() && menu(&r).is_empty(), "row {i}");
    }
    let (_d, _root, r, _hooks) = conflicts_rig(trip);
    hold(&r.st);
    on_conflicts(&r);
    let n = r.b.model().rows().len();
    assert!(r.b.model().rows().iter().any(|x| x.kind == RowKind::ConflictNote), "a copy to settle");
    for i in 0..n {
        r.win.invoke_note_menu(i as i32, 40.0, 40.0);
        r.win.invoke_pill_menu(i as i32, 0, 40.0, 40.0);
        r.win.invoke_add_tag(i as i32, 40.0, 40.0);
        settle(&r);
        assert!(!r.win.get_context_menu_open() && menu(&r).is_empty(), "row {i}");
        assert!(!r.win.get_tag_field_open(), "row {i}");
    }
}

/// A note still in the cloud is refused unread: the blocked line says so, nothing is written, the page isn't asked for
/// again.
#[test]
fn a_tag_edit_on_a_stand_in_shows_the_blocked_line_and_writes_nothing() {
    let (_d, root, r) = edit_rig(gc);
    let before = std::fs::read(root.join("n.md")).unwrap();
    r.st.store.set_stand_in_check(Arc::new(|abs: &Path| abs.ends_with("n.md")));
    select_note(&r, "n.md");
    element(&r, "Remove tag soup").invoke_accessible_default_action();
    settle(&r);
    let blocked = ("That note isn't available · tags not changed".to_string(), true);
    assert_eq!(status(&r), blocked);
    assert!(r.asked().is_empty(), "no reload: {:?}", r.asked());
    element(&r, "Add tag").invoke_accessible_default_action();
    settle(&r);
    typed(&r, "new");
    key(&r, &[], K::Return);
    assert_eq!(status(&r), blocked);
    assert_eq!(std::fs::read(root.join("n.md")).unwrap(), before, "nothing written");
}

/// Tab and ⇧Tab stay in the tag field: the keyboard never leaves it for the page while the field is open.
#[test]
fn tab_keeps_the_keyboard_in_the_tag_field() {
    let (_d, _root, r) = edit_rig(gc);
    select_note(&r, "n.md");
    element(&r, "Add tag").invoke_accessible_default_action();
    settle(&r);
    assert!(r.win.get_tag_field_focused());
    key(&r, &[], K::Tab);
    assert!(r.win.get_tag_field_open() && r.win.get_tag_field_focused(), "Tab");
    key(&r, &[], K::Backtab);
    assert!(r.win.get_tag_field_open() && r.win.get_tag_field_focused(), "⇧Tab");
    typed(&r, "x");
    assert_eq!(r.win.get_tag_field_text(), "x", "typing still goes to the field");
}

// ---- renaming a tag

/// The header's ⋯ menu's items.
pub(super) fn page_menu(r: &Rig) -> Vec<String> {
    r.win.get_page_menu().iter().map(|m| m.label.to_string()).collect()
}

/// The line under the tag field.
pub(super) fn line(r: &Rig) -> String {
    r.win.get_tag_field_line().to_string()
}

/// The Tag page of `key`, then "Rename tag…" from its ⋯ menu: the tag field opens for the rename, and the loader's
/// count lands.
fn rename_from_page(r: &Rig, key: &str) {
    on(r, Page::Tag(key.into()));
    r.win.invoke_page_menu_pick(0, 300.0, 60.0);
    settle(r);
    r.release();
}

/// The tag field's text set to `text`, as typing it does, and the loader's count for it landed.
pub(super) fn field_reads(r: &Rig, text: &str) {
    r.win.set_tag_field_text(text.into());
    r.win.invoke_tag_field_edited(text.into());
    r.release();
}

/// The window's deliveries from other threads (a rename landing, from the copy thread), held for the test to run
/// (`land`); a write landing in place still lands at once (`Rig::held_hop`).
pub(super) fn hops(r: &Rig) -> mpsc::Receiver<Delivery> {
    r.held_hop()
}

/// The rename sent lands: its delivery runs on the window, and the window settles.
pub(super) fn land(r: &Rig, rx: &mpsc::Receiver<Delivery>) {
    let d = rx.recv_timeout(WAIT).expect("the rename lands");
    d(&r.b);
    settle(r);
}

/// Waits until `n` jobs wait on the I/O worker (held by the test), at most `WAIT`.
pub(super) fn io_queued(r: &Rig, n: usize) {
    let until = Instant::now() + WAIT;
    while r.st.io.queued() != n {
        assert!(Instant::now() < until, "{} jobs wait on the I/O worker, not {n}", r.st.io.queued());
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Holds a rename on the copy thread at its first note (as it asks whether the note is still in the cloud: none is)
/// until the gate drops; nothing else waits on it.
fn gate(st: &AppState) -> mpsc::Sender<()> {
    let (tx, rx) = mpsc::channel::<()>();
    let rx = Mutex::new(rx);
    st.store.set_stand_in_check(Arc::new(move |_: &Path| {
        if std::thread::current().name() == Some("notrino-copy") {
            let _ = rx.lock().unwrap().recv_timeout(WAIT);
        }
        false
    }));
    tx
}

/// `a.md` (today), `#hobby` in its text; `b.md`, `hobby/soup` in its front matter; `c.md`, `#hobbyx`, another tag.
fn hobby(root: &Path) {
    note_fm(root, "a.md", "2026-11-18T09:00", &fm(""), "one #hobby here\n");
    note_fm(root, "b.md", "2026-11-17T09:00", &fm("tags:\n  - hobby/soup\n"), "two\n");
    note_fm(root, "c.md", "2026-11-16T09:00", &fm(""), "#hobbyx stays\n");
}

/// A Tag page's ⋯ menu offers "Rename tag…" (Today's has none): the tag field opens with the tag as the index shows
/// it, selected, the button "Rename" (off while the name is unchanged), and the line "Counting…" until the loader
/// counts the notes the rename touches.
#[test]
fn a_tag_page_menu_offers_rename() {
    let (_d, _root, r) = edit_rig(hobby);
    assert!(page_menu(&r).is_empty(), "Today has no ⋯ menu");
    on(&r, Page::Tag("hobby".into()));
    assert_eq!(page_menu(&r), ["Rename tag…", "Add tag to all 2…", "Remove tag from all 2…"]);
    r.win.invoke_page_menu_pick(0, 300.0, 60.0);
    settle(&r);
    assert!(r.win.get_tag_field_open() && r.win.get_tag_field_focused(), "open, with the keyboard");
    assert_eq!((r.win.get_tag_field_text().as_str(), r.win.get_tag_field_action().as_str()), ("hobby", "Rename"));
    assert!(!r.win.get_tag_field_ok(), "off while unchanged");
    assert!(suggestions(&r).is_empty(), "a rename offers no tags: picking one would merge unwarned");
    assert_eq!(line(&r), "Counting…");
    r.release();
    assert_eq!(line(&r), "Renames #hobby in 2 notes", "the tag and the tags under it");
    typed(&r, "art");
    assert_eq!(r.win.get_tag_field_text(), "art", "typing replaces it");
    assert!(r.win.get_tag_field_ok());
}

/// Rename rewrites every note with the tag or one under it (its text, its front matter), and the new tag's page takes
/// the old one's place in the history (Back skips it), its notes on it and the sidebar listing the new tag; the line
/// says how many notes changed. Another tag that starts the same (`#hobbyx`) is left as it is.
#[test]
fn renaming_from_the_tag_page_rewrites_every_note_and_opens_the_new_page() {
    let (_d, root, r) = edit_rig(hobby);
    let rx = hops(&r);
    let c = std::fs::read(root.join("c.md")).unwrap();
    rename_from_page(&r, "hobby");
    typed(&r, "#garden-club");
    r.release();
    key(&r, &[], K::Return);
    assert!(!r.win.get_tag_field_open(), "Rename closes it");
    land(&r, &rx);
    assert_eq!(on_disk(&root, "a.md").1, "one #garden-club here\n");
    let b = on_disk(&root, "b.md").0;
    assert!(b.iter().any(|l| l.contains("garden-club/soup")) && !b.iter().any(|l| l.contains(" hobby")), "{b:?}");
    assert_eq!(std::fs::read(root.join("c.md")).unwrap(), c, "#hobbyx is another tag");
    assert_eq!(r.b.current(), Page::Tag("garden-club".into()));
    let done = ("Renamed in 2 notes".to_string(), false);
    assert_eq!(status(&r), done);
    r.release();
    settle(&r);
    assert_eq!(r.b.shown_page(), Some(Page::Tag("garden-club".into())));
    let (_, _) = (row_of_note(&r, "a.md"), row_of_note(&r, "b.md"));
    let side = side(&r);
    assert!(side.iter().any(|x| x.1 == "#garden-club" && x.3), "{side:?}");
    assert!(!side.iter().any(|x| x.1 == "#hobby"), "{side:?}");
    assert_eq!(status(&r), done, "kept through the page it opened");
    r.b.tick(1000 + crate::error::SUCCESS_MS);
    assert_eq!(status(&r), (String::new(), false), "then it goes");
    r.win.invoke_back();
    assert_eq!(r.b.current(), Page::Today, "Back skips the old tag's page: it was replaced");
}

/// Renaming to a tag that notes have already merges the two: the line says so before, with how many notes have it.
#[test]
fn the_rename_line_says_merge_when_the_name_exists() {
    let (_d, _root, r) = edit_rig(|root| {
        note_fm(root, "a.md", "2026-11-18T09:00", &fm(""), "one #hobby\n");
        note_fm(root, "b.md", "2026-11-17T09:00", &fm(""), "two #hobby\n");
        note_fm(root, "c.md", "2026-11-16T09:00", &fm(""), "three #soup\n");
    });
    rename_from_page(&r, "soup");
    assert_eq!(line(&r), "Renames #soup in 1 note");
    typed(&r, "hobby");
    r.release();
    assert_eq!(line(&r), "Merges #soup into #hobby, which 2 notes already have");
    assert!(r.win.get_tag_field_ok(), "a merge is allowed");
    typed(&r, "x");
    r.release();
    assert_eq!(line(&r), "Renames #soup in 1 note", "#hobbyx: no note has it");
    // One note has it.
    let (_d, _root, r) = edit_rig(|root| {
        note_fm(root, "a.md", "2026-11-18T09:00", &fm(""), "one #hobby\n");
        note_fm(root, "c.md", "2026-11-16T09:00", &fm(""), "three #soup\n");
    });
    rename_from_page(&r, "soup");
    typed(&r, "#HOBBY");
    r.release();
    assert_eq!(line(&r), "Merges #soup into #HOBBY, which 1 note already has", "as typed, its # dropped");
}

/// Rename is off while the name is no tag, is the tag as it is, or is under it; a change of case only is a rename.
/// Enter does nothing while it is off.
#[test]
fn rename_is_off_for_an_invalid_unchanged_or_nested_name() {
    let (_d, root, r) = edit_rig(|root| note_fm(root, "a.md", "2026-11-18T09:00", &fm(""), "one #hobby\n"));
    let before = std::fs::read(root.join("a.md")).unwrap();
    rename_from_page(&r, "hobby");
    for name in ["a b", "hobby", "#hobby", " hobby ", "hobby/x", "#hobby/x/y", "", "12"] {
        field_reads(&r, name);
        assert!(!r.win.get_tag_field_ok(), "{name:?}");
    }
    for name in ["HOBBY", "hobbyx", "art/hobby"] {
        field_reads(&r, name);
        assert!(r.win.get_tag_field_ok(), "{name:?}");
    }
    assert_eq!(line(&r), "Renames #hobby in 1 note", "#art/hobby: no note has it");
    field_reads(&r, "hobby/x");
    key(&r, &[], K::Return);
    assert!(r.win.get_tag_field_open(), "Enter does nothing while Rename is off");
    assert_eq!(std::fs::read(root.join("a.md")).unwrap(), before, "nothing written");
}

/// Review Focus 4: a rename while a note with the tag is being edited finishes the edit first: the file holds the text
/// typed and the new tag.
#[test]
fn renaming_while_editing_a_tagged_note_keeps_the_edit() {
    let (_d, root, r) = edit_rig(|root| note_fm(root, "a.md", "2026-11-18T09:00", &fm(""), "one #soup"));
    let rx = hops(&r);
    on(&r, Page::Tag("soup".into()));
    enter(&r, "a.md");
    typed(&r, " more");
    r.win.invoke_page_menu_pick(0, 300.0, 60.0);
    settle(&r);
    r.release();
    assert!(r.win.get_tag_field_focused() && r.b.editing(), "the edit stays open while the field is");
    typed(&r, "hobby");
    let held = gate(&r.st);
    key(&r, &[], K::Return);
    assert_eq!(body(&root, "a.md"), "one #soup more", "the edit saved first");
    assert!(!r.b.editing());
    drop(held);
    land(&r, &rx);
    assert_eq!(body(&root, "a.md"), "one #hobby more");
    assert_eq!(status(&r), ("Renamed in 1 note".to_string(), false));
}

/// A note still in the cloud is skipped, never read, and counted on the result line (red, for longer).
#[test]
fn a_skipped_stand_in_is_counted_in_the_result_line() {
    let (_d, root, r) = edit_rig(|root| {
        note_fm(root, "a.md", "2026-11-18T09:00", &fm(""), "#hobby one\n");
        note_fm(root, "b.md", "2026-11-17T09:00", &fm(""), "#hobby two\n");
    });
    let rx = hops(&r);
    let b = std::fs::read(root.join("b.md")).unwrap();
    rename_from_page(&r, "hobby");
    r.st.store.set_stand_in_check(Arc::new(|abs: &Path| abs.ends_with("b.md")));
    typed(&r, "art");
    r.release();
    key(&r, &[], K::Return);
    land(&r, &rx);
    assert_eq!(status(&r), ("Renamed in 1 note · 1 couldn't be changed".to_string(), true));
    assert_eq!(on_disk(&root, "a.md").1, "#art one\n");
    assert_eq!(std::fs::read(root.join("b.md")).unwrap(), b, "never written");
    r.release();
    r.b.tick(1000 + crate::error::SUCCESS_MS);
    assert_eq!(status(&r).0, "Renamed in 1 note · 1 couldn't be changed", "a degraded line lasts longer");
    r.b.tick(1000 + crate::error::DEGRADED_MS);
    assert_eq!(status(&r), (String::new(), false));
}

/// The result line is the rename's, not the editor's: entering a block, typing in it and its autosave landing leave
/// it (the only report of the notes skipped) until its time is up.
#[test]
fn editing_after_a_rename_leaves_its_result_line() {
    let (_d, root, r) = edit_rig(|root| {
        note_fm(root, "a.md", "2026-11-18T09:00", &fm(""), "#hobby one");
        note_fm(root, "b.md", "2026-11-17T09:00", &fm(""), "#hobby two");
    });
    let rx = hops(&r);
    rename_from_page(&r, "hobby");
    r.st.store.set_stand_in_check(Arc::new(|abs: &Path| abs.ends_with("b.md")));
    typed(&r, "art");
    r.release();
    key(&r, &[], K::Return);
    land(&r, &rx);
    r.release();
    settle(&r);
    let done = ("Renamed in 1 note · 1 couldn't be changed".to_string(), true);
    assert_eq!(status(&r), done);
    enter(&r, "a.md");
    assert_eq!(status(&r), done, "entering a block");
    typed(&r, " more");
    assert_eq!(status(&r), done, "typing in it");
    r.b.tick(1000 + crate::browse::edit::AUTOSAVE_MS);
    assert_eq!(body(&root, "a.md"), "#art one more", "autosaved");
    r.release();
    settle(&r);
    assert_eq!(status(&r), done, "its autosave landing");
    r.b.tick(1000 + crate::error::DEGRADED_MS);
    assert_eq!(status(&r), (String::new(), false), "gone once its time is up");
}

/// A rename whose run ends before the window goes on (the copy thread outran it) still lands through the hop.
#[test]
fn a_rename_that_ends_first_still_lands_through_the_hop() {
    let (_d, root, r) = edit_rig(|root| note_fm(root, "a.md", "2026-11-18T09:00", &fm(""), "#hobby one"));
    let rx = hops(&r);
    rename_from_page(&r, "hobby");
    r.st.copies.ends_first();
    typed(&r, "art");
    r.release();
    key(&r, &[], K::Return);
    assert!(r.b.renaming.borrow().is_some(), "it waits for the hop");
    land(&r, &rx);
    assert_eq!(body(&root, "a.md"), "#art one");
}

/// A rename runs on the copy thread and nothing waits for it: the next tick shows its progress on the line, kept
/// through a reload nobody asked for, until it lands, then its result and the new tag's page. Meanwhile other writes
/// go on: a note it hasn't reached yet is edited and saved at once, and the rename then renames the tag in that text.
#[test]
fn a_long_rename_shows_its_progress_until_it_lands() {
    let (_d, root, r) = edit_rig(|root| {
        note_fm(root, "a.md", "2026-11-18T09:00", &fm(""), "#hobby one");
        note_fm(root, "b.md", "2026-11-17T09:00", &fm(""), "#hobby two");
    });
    let rx = hops(&r);
    rename_from_page(&r, "hobby");
    typed(&r, "art");
    r.release();
    let held = gate(&r.st);
    key(&r, &[], K::Return);
    assert_eq!(status(&r), (String::new(), false), "nothing waited: the count comes with the next tick");
    r.b.tick(1300);
    let progress = ("Renaming… 0 of 2".to_string(), false);
    assert_eq!(status(&r), progress);
    r.b.notes_changed();
    r.release();
    assert_eq!(status(&r), progress, "kept through a reload nobody asked for");
    assert_eq!(r.b.current(), Page::Tag("hobby".into()));
    // Another write isn't held up.
    enter(&r, "b.md");
    typed(&r, " more");
    key(&r, &[], K::Escape);
    assert!(!r.b.editing());
    assert_eq!(body(&root, "b.md"), "#hobby two more", "saved at once, while the rename runs");
    r.release();
    r.b.tick(1400);
    assert_eq!(status(&r), progress, "still counting");
    drop(held);
    land(&r, &rx);
    assert_eq!(status(&r), ("Renamed in 2 notes".to_string(), false));
    assert_eq!(r.b.current(), Page::Tag("art".into()));
    assert_eq!((body(&root, "a.md"), body(&root, "b.md")), ("#art one".to_string(), "#art two more".to_string()));
    r.b.tick(1500);
    assert_eq!(status(&r).0, "Renamed in 2 notes", "the progress line is gone with the rename");
}

/// A rename still running as the window hides lands where notices go while it is hidden (the menu-bar icon); shown
/// again meanwhile, the window counts its notes on the line.
#[test]
fn a_rename_that_lands_while_hidden_tells_the_icon() {
    let (_d, _root, r) = edit_rig(|root| note_fm(root, "a.md", "2026-11-18T09:00", &fm(""), "#hobby one\n"));
    let rx = hops(&r);
    let told = Rc::new(RefCell::new(Vec::new()));
    let t = told.clone();
    r.b.set_hidden_notice(move |n| t.borrow_mut().push(n));
    rename_from_page(&r, "hobby");
    typed(&r, "art");
    r.release();
    let held = gate(&r.st);
    key(&r, &[], K::Return);
    r.b.closed();
    assert_eq!(status(&r), (String::new(), false));
    r.b.opened();
    r.release();
    r.b.tick(1100);
    assert_eq!(status(&r), ("Renaming… 0 of 1".to_string(), false), "shown again, it counts");
    r.b.closed();
    drop(held);
    let d = rx.recv_timeout(WAIT).expect("the rename lands");
    d(&r.b);
    assert_eq!(*told.borrow(), [crate::error::Notice::Success("Renamed in 1 note".into())]);
    r.b.opened();
    r.release();
    r.b.tick(1200);
    assert_eq!(status(&r), (String::new(), false), "no count once it landed");
}

/// A rename that wrote nothing tells the app nothing: here its job fails at its first note, before writing it (it
/// panics there, on the copy thread). Renamed, it tells the app once.
#[test]
fn a_rename_that_wrote_nothing_tells_the_app_nothing() {
    let (_d, root, r) = edit_rig(hobby);
    let rx = hops(&r);
    let told = Rc::new(std::cell::Cell::new(0));
    let t = told.clone();
    r.b.set_notes_written(move || t.set(t.get() + 1));
    r.st.store.set_stand_in_check(Arc::new(|_: &Path| {
        assert_ne!(std::thread::current().name(), Some("notrino-copy"), "the rename fails at its first note");
        false
    }));
    rename_from_page(&r, "hobby");
    field_reads(&r, "art");
    key(&r, &[], K::Return);
    land(&r, &rx);
    assert!(status(&r).1, "failed: its line {:?}", status(&r));
    assert_eq!(body(&root, "a.md"), "one #hobby here\n", "nothing written");
    assert_eq!(told.get(), 0, "nothing written, nothing told");
    r.st.store.set_stand_in_check(Arc::new(|_: &Path| false));
    r.release();
    rename_from_page(&r, "hobby");
    field_reads(&r, "art");
    key(&r, &[], K::Return);
    land(&r, &rx);
    assert_eq!(body(&root, "a.md"), "one #art here\n", "renamed");
    assert_eq!(told.get(), 1, "told once");
}

/// "Rename tag…" is on a pill's menu, after "Remove from this note", and on a sidebar tag row's right-click (no other
/// row's): each opens the tag field for that tag.
#[test]
fn the_pill_and_sidebar_menus_offer_rename() {
    let (_d, _root, r) = edit_rig(gc);
    r.win.invoke_pill_menu(row_of_note(&r, "n.md") as i32, 1, 30.0, 30.0);
    settle(&r);
    assert_eq!(menu(&r), ["Remove from this note", "Rename tag…"]);
    r.win.invoke_context_menu_pick(1);
    settle(&r);
    assert!(r.win.get_tag_field_open() && r.win.get_tag_field_focused());
    assert_eq!((r.win.get_tag_field_text().as_str(), r.win.get_tag_field_action().as_str()), ("soup", "Rename"));
    key(&r, &[], K::Escape);
    assert!(!r.win.get_tag_field_open());
    // The sidebar's tag row.
    let rows = side(&r);
    let soup = rows.iter().position(|x| x.1 == "#soup").expect("a #soup row");
    r.win.invoke_side_menu(soup as i32, 20.0, 200.0);
    settle(&r);
    assert!(r.win.get_context_menu_open());
    assert_eq!(menu(&r), ["Rename tag…"]);
    r.win.invoke_context_menu_pick(0);
    settle(&r);
    assert_eq!((r.win.get_tag_field_text().as_str(), r.win.get_tag_field_action().as_str()), ("soup", "Rename"));
    r.release();
    assert_eq!(line(&r), "Renames #soup in 2 notes");
    key(&r, &[], K::Escape);
    for (i, x) in rows.iter().enumerate().filter(|(_, x)| x.0 != 2) {
        r.win.invoke_side_menu(i as i32, 20.0, 200.0);
        settle(&r);
        assert!(!r.win.get_context_menu_open(), "row {i}: {x:?}");
    }
    // A real right-click on it (the sidebar's comes before the pills).
    right_click(&r, &element(&r, "#soup"));
    assert!(r.win.get_context_menu_open());
    assert_eq!(menu(&r), ["Rename tag…"]);
}

// ---- deleting a note

/// `trip.md` (today, 09:00): "Trip notes" and a picture in `trip.assets`; `o.md` (today, 08:00), another note.
pub(super) fn trip_and_other(root: &Path) {
    note_fm(root, "trip.md", "2026-11-18T09:00", &fm(""), "Trip notes\n\n![](trip.assets/a.png)\n");
    std::fs::create_dir_all(root.join("trip.assets")).unwrap();
    std::fs::write(root.join("trip.assets/a.png"), crate::thumbs::test_png(4, 4)).unwrap();
    note_fm(root, "o.md", "2026-11-18T08:00", &fm(""), "other note\n");
}

/// The editing rig on the notes `prep` writes, the engine's Trash `TestHooks`' folder.
pub(super) fn trash_rig(prep: impl FnOnce(&Path)) -> (tempfile::TempDir, PathBuf, Rig, Arc<TestHooks>) {
    let hooks = Arc::new(TestHooks::new());
    let h = hooks.clone();
    let syncer = move |st: &mut AppState| st.syncer = Arc::new(Syncer::new(st.store.clone(), st.history.clone(), h));
    let (d, root, r) = edit_rig_with(prep, syncer);
    (d, root, r, hooks)
}

/// The word on the status line's button (empty: none).
fn line_action(r: &Rig) -> String {
    r.win.get_status_action().to_string()
}

/// The page shows a row for the note `rel`.
fn shows(r: &Rig, rel: &str) -> bool {
    r.b.model().rows().iter().any(|x| x.rel_path.as_deref() == Some(Path::new(rel)))
}

/// Selects the note `rel` and presses ⌘⌫.
pub(super) fn cmd_backspace(r: &Rig, rel: &str) {
    select_note(r, rel);
    key(r, &[K::Control], K::Backspace);
}

/// No line, and no button.
fn no_line() -> ((String, bool), String) {
    ((String::new(), false), String::new())
}

/// The lines name the note by its block's first line, never its file's stem (`trip`).
const DELETED: &str = "Deleted \"Trip notes\"";
const KEPT: &str = "Kept \"Trip notes\": it changed";

/// ⌘⌫ on a selected block takes it off the page at once, and through a reload; the line says so, with Undo. Nothing on
/// disk changes before the delete commits.
#[test]
fn cmd_backspace_hides_the_block_and_shows_undo_without_touching_disk() {
    let (_d, root, r, _hooks) = trash_rig(trip_and_other);
    let before = std::fs::read(root.join("trip.md")).unwrap();
    cmd_backspace(&r, "trip.md");
    assert!(!shows(&r, "trip.md") && shows(&r, "o.md"));
    assert_eq!((status(&r), line_action(&r)), ((DELETED.to_string(), false), "Undo".to_string()));
    assert_eq!(std::fs::read(root.join("trip.md")).unwrap(), before, "the note as it was");
    assert!(root.join("trip.assets/a.png").exists(), "its picture too");
    assert!(waiting(&r.st).is_empty());
    r.b.notes_changed();
    r.release();
    settle(&r);
    assert!(!shows(&r, "trip.md"), "kept off the page through a reload");
    assert_eq!((status(&r).0, line_action(&r)), (DELETED.to_string(), "Undo".to_string()), "and the line");
    on(&r, Page::Search("Trip".into()));
    assert!(!shows(&r, "trip.md"), "off another page that lists it");
    assert_eq!((status(&r).0, line_action(&r)), (DELETED.to_string(), "Undo".to_string()), "the line lasts its time");
    r.b.tick(1000 + 7_999);
    assert!(waiting(&r.st).is_empty() && root.join("trip.md").exists(), "not before 8 s");
    assert_eq!(line_action(&r), "Undo");
    key(&r, &[K::Control], "z");
    assert!(shows(&r, "trip.md"), "that page lists it");
}

/// A delete that fails (here the notes folder can't be written to, so the note can't be moved) brings its block
/// back, with the blocked line; nothing goes.
#[cfg(unix)]
#[test]
fn a_failed_delete_brings_the_block_back() {
    use std::os::unix::fs::PermissionsExt;
    let (_d, root, r, _hooks) = trash_rig(trip_and_other);
    cmd_backspace(&r, "trip.md");
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o555)).unwrap();
    r.b.tick(1000 + 8_001);
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
    settle(&r);
    assert!(waiting(&r.st).is_empty() && root.join("trip.md").exists() && root.join("trip.assets/a.png").exists());
    assert!(shows(&r, "trip.md"), "back on the page");
    let blocked = ("Notes folder can't be written to · note not deleted".to_string(), true);
    assert_eq!((status(&r), line_action(&r)), (blocked.clone(), String::new()));
    r.release();
    settle(&r);
    assert!(shows(&r, "trip.md"));
    assert_eq!(status(&r), blocked, "kept through the reload");
}

/// Undo, the line's button or ⌘Z while nothing is edited, brings the block back and takes the line down; nothing is
/// ever deleted. The note's menu deletes it as ⌘⌫ does.
#[test]
fn undo_brings_the_block_back() {
    let (_d, root, r, _hooks) = trash_rig(trip_and_other);
    let before = std::fs::read(root.join("trip.md")).unwrap();
    r.win.invoke_note_menu(row_of_note(&r, "trip.md") as i32, 40.0, 40.0);
    settle(&r);
    assert_eq!(menu(&r).last().map(String::as_str), Some("Delete"));
    r.win.invoke_context_menu_pick(menu(&r).len() as i32 - 1);
    settle(&r);
    assert!(!shows(&r, "trip.md"), "from the menu");
    assert_eq!((status(&r).0, line_action(&r)), (DELETED.to_string(), "Undo".to_string()));
    element(&r, "Undo").invoke_accessible_default_action();
    settle(&r);
    assert!(shows(&r, "trip.md"), "the button");
    assert_eq!((status(&r), line_action(&r)), no_line());
    cmd_backspace(&r, "trip.md");
    assert!(!shows(&r, "trip.md"));
    key(&r, &[K::Control], "z");
    assert!(shows(&r, "trip.md"), "⌘Z");
    assert_eq!((status(&r), line_action(&r)), no_line());
    r.b.tick(1000 + 8_001);
    r.b.closed();
    assert!(waiting(&r.st).is_empty(), "nothing was left to commit");
    assert_eq!(std::fs::read(root.join("trip.md")).unwrap(), before);
}

/// Once its 8 seconds are over, the delete commits: the note and its pictures' folder go into Recently Deleted, and the
/// page loads again without it.
#[test]
fn the_delete_commits_after_eight_seconds() {
    let (_d, root, r, _hooks) = trash_rig(trip_and_other);
    cmd_backspace(&r, "trip.md");
    r.b.tick(1000 + 8_001);
    settle(&r);
    r.release();
    assert_eq!(waiting(&r.st), ["trip.assets/a.png", "trip.md"]);
    assert!(!root.join("trip.md").exists() && !root.join("trip.assets").exists());
    assert!(!shows(&r, "trip.md") && shows(&r, "o.md"), "the page loaded again without it");
    assert_eq!((status(&r), line_action(&r)), no_line(), "the line went with its time");
}

/// Hiding the window commits a pending delete at once.
#[test]
fn hiding_the_window_commits_at_once() {
    let (_d, _root, r, _hooks) = trash_rig(trip_and_other);
    cmd_backspace(&r, "trip.md");
    r.b.closed();
    assert_eq!(waiting(&r.st), ["trip.assets/a.png", "trip.md"]);
    assert_eq!((status(&r), line_action(&r)), no_line());
}

/// So does quitting (`flush_for_exit`), once.
#[test]
fn quitting_commits_at_once() {
    let (_d, _root, r, _hooks) = trash_rig(trip_and_other);
    cmd_backspace(&r, "trip.md");
    assert!(r.b.flush_for_exit());
    assert_eq!(waiting(&r.st), ["trip.assets/a.png", "trip.md"]);
    r.b.closed();
    assert_eq!(waiting(&r.st).len(), 2, "once");
}

/// A second delete commits the first at once; the line and Undo are the second's.
#[test]
fn a_second_delete_commits_the_first() {
    let (_d, root, r, _hooks) = trash_rig(trip_and_other);
    cmd_backspace(&r, "trip.md");
    cmd_backspace(&r, "o.md");
    assert_eq!(waiting(&r.st), ["trip.assets/a.png", "trip.md"], "the first");
    assert!(root.join("o.md").exists(), "the second waits for its Undo");
    let second = ("Deleted \"other note\"".to_string(), "Undo".to_string());
    assert_eq!((status(&r).0, line_action(&r)), second);
    r.release();
    settle(&r);
    assert!(!shows(&r, "trip.md") && !shows(&r, "o.md"));
    assert_eq!((status(&r).0, line_action(&r)), second, "kept through the reload");
    key(&r, &[K::Control], "z");
    assert!(shows(&r, "o.md") && !shows(&r, "trip.md"), "Undo is the second's");
}

/// A note that changed since its delete started (an edit from elsewhere) is kept: the line says so, and its block comes
/// back.
#[test]
fn a_note_changed_meanwhile_is_kept() {
    let (_d, root, r, _hooks) = trash_rig(trip_and_other);
    cmd_backspace(&r, "trip.md");
    let text = std::fs::read_to_string(root.join("trip.md")).unwrap();
    std::fs::write(root.join("trip.md"), format!("{text}edited on another Mac\n")).unwrap();
    r.b.tick(1000 + 8_001);
    settle(&r);
    assert!(waiting(&r.st).is_empty() && root.join("trip.assets/a.png").exists());
    assert_eq!((status(&r), line_action(&r)), ((KEPT.to_string(), true), String::new()));
    assert!(shows(&r, "trip.md"), "back on the page");
    r.release();
    settle(&r);
    assert!(shows(&r, "trip.md"));
    assert_eq!(status(&r).0, KEPT, "kept through the reload");
}

/// The line counts the notes that link to the note (its block's "← N"), singular for one.
#[test]
fn the_undo_line_counts_links() {
    let (_d, _root, r, _hooks) = trash_rig(|root| {
        trip_and_other(root);
        note_fm(root, "l1.md", "2026-11-17T09:00", &fm(""), "see [[trip]]\n");
        note_fm(root, "l2.md", "2026-11-16T09:00", &fm(""), "and [[trip]] too\n");
    });
    cmd_backspace(&r, "trip.md");
    assert_eq!(status(&r).0, format!("{DELETED} · 2 notes link to it"));
    let (_d, _root, r, _hooks) = trash_rig(|root| {
        trip_and_other(root);
        note_fm(root, "l1.md", "2026-11-17T09:00", &fm(""), "see [[trip]]\n");
    });
    cmd_backspace(&r, "trip.md");
    assert_eq!(status(&r).0, format!("{DELETED} · 1 note links to it"));
}

/// The note's menu (a right-click on its row) ends in "Delete" (never "Move to Trash"), and picking it deletes
/// the note with the Undo line `Deleted "<name>"`.
#[test]
fn browse_right_click_says_delete() {
    let (_d, _root, r, _hooks) = trash_rig(trip_and_other);
    r.win.invoke_note_menu(row_of_note(&r, "trip.md") as i32, 40.0, 40.0);
    settle(&r);
    assert!(r.win.get_context_menu_open());
    let items = menu(&r);
    assert_eq!(items.last().map(String::as_str), Some("Delete"));
    assert!(!items.iter().any(|i| i.contains("Trash")), "{items:?}");
    r.win.invoke_context_menu_pick(items.len() as i32 - 1);
    settle(&r);
    assert!(!shows(&r, "trip.md"));
    assert_eq!((status(&r), line_action(&r)), (("Deleted \"Trip notes\"".to_string(), false), "Undo".to_string()));
}

/// A note with a sync conflict still to settle isn't deleted: its menu's "Delete" is off (and picking it does
/// nothing), and ⌘⌫ says why, with Show, which opens the Conflicts page at the note.
#[test]
fn a_note_with_an_open_conflict_is_refused() {
    let (_d, root, r, _hooks) = trash_rig(trip_and_other);
    crate::sync::leave_a_choice(&r.st, Path::new("trip.md"), "notes");
    r.win.invoke_note_menu(row_of_note(&r, "trip.md") as i32, 40.0, 40.0);
    settle(&r);
    let items = r.win.get_context_menu();
    let last = items.row_data(items.row_count() - 1).unwrap();
    assert_eq!((last.label.as_str(), last.enabled, last.sep_before), ("Delete", false, true));
    r.win.invoke_context_menu_pick(items.row_count() as i32 - 1);
    settle(&r);
    assert!(shows(&r, "trip.md"));
    assert_eq!((status(&r), line_action(&r)), no_line(), "an item that's off does nothing");
    cmd_backspace(&r, "trip.md");
    assert!(shows(&r, "trip.md"), "not hidden");
    let refused = ("Settle its sync conflict first".to_string(), true);
    assert_eq!((status(&r), line_action(&r)), (refused, "Show".to_string()));
    element(&r, "Show").invoke_accessible_default_action();
    assert_eq!(r.b.current(), Page::Conflicts);
    r.b.closed();
    assert!(waiting(&r.st).is_empty() && root.join("trip.md").exists(), "nothing deleted");
}

/// Review Focus 5: ⌘⌫ while a block is edited (its popup open or not), with the find bar open or in the jump box is
/// theirs: it deletes no note. With the page's keyboard back, it does.
#[test]
fn cmd_backspace_while_editing_or_with_find_or_pick_open_deletes_nothing() {
    let (_d, _root, r, _hooks) = trash_rig(trip_and_other);
    let untouched = |r: &Rig, what: &str| {
        assert!(shows(r, "trip.md"), "{what}");
        assert_eq!((status(r), line_action(r)), no_line(), "{what}");
    };
    enter(&r, "trip.md");
    key(&r, &[K::Control], K::Backspace);
    untouched(&r, "editing");
    assert!(r.b.editing());
    typed(&r, " [[ot");
    r.release();
    assert!(r.win.get_pick_open(), "the link picker");
    key(&r, &[K::Control], K::Backspace);
    untouched(&r, "the picker open");
    assert!(r.b.commit());
    r.release();
    // The heat map has the keyboard while a block is still edited: ⌘⌫ ends no edit to delete its note.
    enter(&r, "trip.md");
    key(&r, &[K::Control], "k");
    key(&r, &[], K::Tab);
    assert!(r.win.get_heat_focused() && r.b.editing());
    key(&r, &[K::Control], K::Backspace);
    untouched(&r, "the heat map, the block still edited");
    assert!(r.b.editing());
    assert!(r.b.commit());
    r.release();
    assert!(!r.b.editing());
    select_note(&r, "trip.md");
    key(&r, &[K::Control], "f");
    assert!(r.win.get_find_open());
    key(&r, &[K::Control], K::Backspace);
    untouched(&r, "the find bar");
    key(&r, &[], K::Escape);
    key(&r, &[K::Control], "k");
    assert!(r.win.get_jump_open());
    key(&r, &[K::Control], K::Backspace);
    untouched(&r, "the jump box");
    key(&r, &[], K::Escape);
    assert!(waiting(&r.st).is_empty());
    // The page has the keyboard again.
    key(&r, &[K::Control], K::Backspace);
    assert!(!shows(&r, "trip.md"));
}

/// Final review: a rename commits a delete still waiting for its Undo first, as a second delete does: the note goes
/// into Recently Deleted and the rename leaves it alone (rewritten, its stamp would change, and the delete would keep
/// it).
#[test]
fn a_rename_commits_a_pending_delete_first() {
    let (_d, root, r, _hooks) = trash_rig(|root| {
        note_fm(root, "a.md", "2026-11-18T09:00", &fm(""), "one #hobby\n");
        note_fm(root, "b.md", "2026-11-17T09:00", &fm(""), "two #hobby\n");
    });
    let rx = hops(&r);
    cmd_backspace(&r, "a.md");
    rename_from_page(&r, "hobby");
    typed(&r, "art");
    r.release();
    key(&r, &[], K::Return);
    assert_eq!(waiting(&r.st), ["a.md"], "the delete committed first");
    land(&r, &rx);
    assert_eq!(on_disk(&root, "b.md").1, "two #art\n");
    assert_eq!(status(&r), ("Renamed in 1 note".to_string(), false));
    r.b.tick(1000 + 8_001);
    assert_eq!(waiting(&r.st), ["a.md"], "once");
}

/// Task 5 review: the delete a rename commits first goes to the I/O worker, the rename to the copy thread. While the
/// I/O worker is slow (held here), the rename reads and writes nothing until the delete ran: the note is trashed, never
/// renamed (rewritten first, the delete would keep it).
#[test]
fn a_rename_waits_for_the_delete_it_commits() {
    let (_d, root, r, _hooks) = trash_rig(|root| {
        note_fm(root, "a.md", "2026-11-18T09:00", &fm(""), "one #hobby\n");
        note_fm(root, "b.md", "2026-11-17T09:00", &fm(""), "two #hobby\n");
    });
    let rx = hops(&r);
    cmd_backspace(&r, "a.md");
    rename_from_page(&r, "hobby");
    typed(&r, "art");
    r.release();
    let hold = r.st.io.hold();
    key(&r, &[], K::Return);
    io_queued(&r, 2);
    assert_eq!((on_disk(&root, "a.md").1, on_disk(&root, "b.md").1), ("one #hobby\n".into(), "two #hobby\n".into()), "nothing yet");
    drop(hold);
    land(&r, &rx);
    land(&r, &rx);
    assert_eq!(waiting(&r.st), ["a.md"], "the delete committed: not kept as changed");
    assert_eq!(on_disk(&root, "b.md").1, "two #art\n");
    assert_eq!(status(&r), ("Renamed in 1 note".to_string(), false), "the deleted note isn't counted");
}

/// Final review: a rename landing while a delete waits for its Undo leaves the Undo line and its button up; its result
/// shows once the Undo line goes (here, as the delete commits), for its time from then.
#[test]
fn a_rename_landing_under_an_undo_line_waits_for_it() {
    // No pictures: their thumbnails would come through the hop too.
    let (_d, _root, r, _hooks) = trash_rig(|root| {
        note_fm(root, "trip.md", "2026-11-18T09:00", &fm(""), "Trip notes\n");
        note_fm(root, "a.md", "2026-11-17T09:00", &fm(""), "one #hobby\n");
    });
    let rx = hops(&r);
    rename_from_page(&r, "hobby");
    typed(&r, "art");
    r.release();
    let held = gate(&r.st);
    key(&r, &[], K::Return);
    on(&r, Page::Today);
    cmd_backspace(&r, "trip.md");
    let undo = ((DELETED.to_string(), false), "Undo".to_string());
    assert_eq!((status(&r), line_action(&r)), undo);
    drop(held);
    land(&r, &rx);
    r.release();
    settle(&r);
    assert_eq!((status(&r), line_action(&r)), undo, "the rename's result waits under it");
    r.b.set_clock(Some(9_001));
    r.b.tick(9_001);
    settle(&r);
    let done = ("Renamed in 1 note".to_string(), false);
    assert_eq!((status(&r), line_action(&r)), (done.clone(), String::new()), "then shows");
    r.b.tick(9_001 + crate::error::SUCCESS_MS - 1);
    assert_eq!(status(&r), done, "for its time from then");
    r.b.tick(9_001 + crate::error::SUCCESS_MS);
    assert_eq!(status(&r), (String::new(), false));
}

/// Final review: an editor's save notice while a delete waits for its Undo leaves the Undo line and its button up; the
/// notice shows once the Undo line goes (here, Undo itself), for its time from then.
#[test]
fn an_editor_notice_under_an_undo_line_waits_for_it() {
    let (_d, root, r, _hooks) = trash_rig(trip_and_other);
    cmd_backspace(&r, "trip.md");
    enter(&r, "o.md");
    typed(&r, " kept");
    std::fs::remove_file(root.join("o.md")).unwrap();
    r.b.tick(1300);
    let undo = ((DELETED.to_string(), false), "Undo".to_string());
    assert_eq!((status(&r), line_action(&r)), undo, "the save's notice waits under it");
    r.b.set_clock(Some(2_000));
    element(&r, "Undo").invoke_accessible_default_action();
    settle(&r);
    assert!(shows(&r, "trip.md"));
    let deleted = ("Note was deleted · saved as a new note".to_string(), true);
    assert_eq!((status(&r), line_action(&r)), (deleted.clone(), String::new()), "then shows");
    r.b.tick(2_000 + crate::error::DEGRADED_MS - 1);
    assert_eq!(status(&r), deleted, "for its time from then");
    r.b.tick(2_000 + crate::error::DEGRADED_MS);
    assert_eq!(status(&r), (String::new(), false));
}

/// Final review: a second delete commits the first; when that one finds its note changed, its Kept line waits under the
/// second's Undo line, and shows once that goes.
#[test]
fn a_kept_line_waits_under_the_next_undo_line() {
    let (_d, root, r, _hooks) = trash_rig(trip_and_other);
    cmd_backspace(&r, "trip.md");
    let text = std::fs::read_to_string(root.join("trip.md")).unwrap();
    std::fs::write(root.join("trip.md"), format!("{text}edited on another Mac\n")).unwrap();
    cmd_backspace(&r, "o.md");
    assert!(waiting(&r.st).is_empty(), "the first was kept");
    assert_eq!(line_action(&r), "Undo", "the second's");
    key(&r, &[K::Control], "z");
    assert_eq!((status(&r), line_action(&r)), ((KEPT.to_string(), true), String::new()));
    assert!(shows(&r, "trip.md") && shows(&r, "o.md"));
}

/// Final review: a conflict's Show line holds over another write's line too, until the user moves on: entering a block
/// takes it down (the edit's own lines must show), and what went under it shows, for its time from then.
#[test]
fn a_show_line_holds_until_the_user_moves_on() {
    // No pictures: their thumbnails would come through the hop too.
    let (_d, _root, r, _hooks) = trash_rig(|root| {
        note_fm(root, "trip.md", "2026-11-18T09:00", &fm(""), "Trip notes\n");
        note_fm(root, "o.md", "2026-11-18T08:00", &fm(""), "other note\n");
        note_fm(root, "a.md", "2026-11-17T09:00", &fm(""), "one #hobby\n");
    });
    crate::sync::leave_a_choice(&r.st, Path::new("trip.md"), "notes");
    let rx = hops(&r);
    rename_from_page(&r, "hobby");
    typed(&r, "art");
    r.release();
    let held = gate(&r.st);
    key(&r, &[], K::Return);
    on(&r, Page::Today);
    cmd_backspace(&r, "trip.md");
    let show = (("Settle its sync conflict first".to_string(), true), "Show".to_string());
    assert_eq!((status(&r), line_action(&r)), show);
    drop(held);
    land(&r, &rx);
    r.release();
    settle(&r);
    assert_eq!((status(&r), line_action(&r)), show, "the rename's result waits under it");
    r.b.set_clock(Some(5_000));
    enter(&r, "o.md");
    let done = ("Renamed in 1 note".to_string(), false);
    assert_eq!((status(&r), line_action(&r)), (done.clone(), String::new()), "an edit takes it down");
    r.b.tick(5_000 + crate::error::SUCCESS_MS - 1);
    assert_eq!(status(&r), done, "for its time from then");
}

/// `a.md`, `b.md` and `c.md`, tagged `work`, on three days.
fn work_notes(root: &Path) {
    let work = || fm("tags:\n  - work\n");
    note_fm(root, "a.md", "2026-11-06T09:00", &work(), "first");
    note_fm(root, "b.md", "2026-11-05T09:00", &work(), "second");
    note_fm(root, "c.md", "2026-11-04T09:00", &work(), "third");
}

/// `work_notes` on the Tag page `work`, with the app's real I/O worker (its own thread: nothing lands in place), whose
/// writes not landed 100 ms after they were sent show their stalled line (`timeouts.save`).
fn pin_rig() -> (tempfile::TempDir, PathBuf, Rig) {
    pin_rig_saving(Duration::from_millis(100))
}

/// `pin_rig`, a write's limit `save`.
fn pin_rig_saving(save: Duration) -> (tempfile::TempDir, PathBuf, Rig) {
    let (d, root, r) = edit_rig_with(work_notes, |st| {
        st.io = crate::io_worker::IoWorker::new();
        st.timeouts.save = save;
    });
    on(&r, Page::Tag("work".into()));
    (d, root, r)
}

/// Pins the note `rel`, as its row's pin button does.
fn pin(r: &Rig, rel: &str) {
    select_note(r, rel);
    r.win.invoke_pin_toggled(row_of_note(r, rel) as i32);
}

/// The note `rel`'s row is pinned.
fn pinned(r: &Rig, rel: &str) -> bool {
    r.b.model().rows()[row_of_note(r, rel)].pinned
}

/// §4: a pin is sent and nothing waits for it: with the I/O worker held, the click returns at once, no line shows and
/// nothing changed yet. Let go, it lands through the hop: the page loads again with the note pinned.
#[test]
fn a_pin_never_waits_and_lands_through_the_hop() {
    // A pin that waited would wait out the limit: twice the bound, however busy the machine.
    let bound = crate::stall::time_limit(500);
    let (_d, root, r) = pin_rig_saving(bound * 2);
    let hold = r.st.io.hold();
    let start = Instant::now();
    pin(&r, "b.md");
    assert!(start.elapsed() < bound, "waited {} ms", start.elapsed().as_millis());
    assert_eq!(r.st.io.queued(), 1, "sent");
    assert_eq!(status(&r), (String::new(), false), "no line");
    assert!(!pinned(&r, "b.md"));
    drop(hold);
    r.deliver();
    landed(&r);
    assert!(pinned(&r, "b.md"));
    assert!(on_disk(&root, "b.md").0.iter().any(|l| l.contains("notrino_pins")), "written");
    assert_eq!(status(&r), (String::new(), false));
}

/// Final review (T4): a pin that fails (its note gone meanwhile) and lands after the window closed has no window to show
/// its line in: it's dropped, and the log says so.
#[test]
fn a_failed_write_that_lands_after_the_window_closed_is_logged() {
    let (_d, root, r) = pin_rig();
    let hold = r.st.io.hold();
    pin(&r, "b.md");
    std::fs::remove_file(root.join("b.md")).unwrap();
    r.b.closed();
    drop(hold);
    let ((), warned) = crate::logfile::warnings_from(|| r.deliver());
    assert!(warned.iter().any(|w| w.contains("landed after Browse closed")), "{warned:?}");
}

/// A write that lands tells the app once (in the app, the panel's lists follow: the watcher drops the app's own
/// writes), the window open or closed since; one that failed tells it nothing.
#[test]
fn a_write_that_lands_tells_the_app_once_and_a_failed_one_never() {
    let (_d, root, r) = pin_rig();
    let told = Rc::new(std::cell::Cell::new(0));
    let t = told.clone();
    r.b.set_notes_written(move || t.set(t.get() + 1));
    pin(&r, "a.md");
    r.deliver();
    landed(&r);
    assert!(pinned(&r, "a.md"));
    assert_eq!(told.get(), 1, "a pin");
    let hold = r.st.io.hold();
    pin(&r, "b.md");
    std::fs::remove_file(root.join("b.md")).unwrap();
    drop(hold);
    r.deliver();
    landed(&r);
    assert!(status(&r).1, "failed: its line");
    assert_eq!(told.get(), 1, "a failed write tells nothing");
    let hold = r.st.io.hold();
    pin(&r, "c.md");
    r.b.closed();
    drop(hold);
    r.deliver();
    assert!(on_disk(&root, "c.md").0.iter().any(|l| l.contains("notrino_pins")), "written");
    assert_eq!(told.get(), 2, "a write landing after the window closed");
}

/// §4: a pin not landed by `timeouts.save` from its send shows its stalled line (raised by the poll, in real time); the
/// line goes when the pin lands, and the note is pinned.
#[test]
fn the_stalled_line_shows_after_the_limit_and_clears_when_the_write_lands() {
    let (_d, _root, r) = pin_rig();
    let hold = r.st.io.hold();
    let (before, limit) = (Instant::now(), r.st.timeouts.save);
    pin(&r, "b.md");
    // Sent inside `pin`, so by now: its line is due by `sent_by` plus the limit, however long `pin` took.
    let sent_by = Instant::now();
    crate::service::poll_stalled();
    // A busy machine can take longer than the limit to get here.
    if before.elapsed() < limit {
        assert_eq!(status(&r), (String::new(), false), "not past its limit yet");
    }
    std::thread::sleep((limit + Duration::from_millis(50)).saturating_sub(sent_by.elapsed()));
    crate::service::poll_stalled();
    assert_eq!(status(&r), ("Notes folder isn't responding · note not pinned".to_string(), true));
    drop(hold);
    r.deliver();
    landed(&r);
    assert_eq!(status(&r), (String::new(), false), "it landed");
    assert!(pinned(&r, "b.md"));
}

/// §4: while a write is out past its limit, the next is refused at once with its line, and never sent. The first's line
/// isn't up yet (no poll ran), so the refusal's own line shows.
#[test]
fn a_write_asked_while_stalled_is_refused_with_its_line() {
    let (_d, _root, r) = pin_rig();
    let hold = r.st.io.hold();
    pin(&r, "a.md");
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(status(&r), (String::new(), false), "no poll ran: no line yet");
    let queued = r.st.io.queued();
    pin(&r, "b.md");
    assert_eq!(status(&r), ("Notes folder isn't responding · note not pinned".to_string(), true), "at once");
    assert_eq!(r.st.io.queued(), queued, "never sent");
    drop(hold);
    r.deliver();
    landed(&r);
    assert!(pinned(&r, "a.md"));
    assert!(!pinned(&r, "b.md"));
}

/// Phase 2's stall test (spec §1): the pin action on a block, with the notes folder held. Its numbers are in
/// `docs/notes/responsiveness.md`.
#[test]
fn stall_folder_browse_pin() {
    let (_d, _root, r) = edit_rig_with(work_notes, |st| st.io = crate::io_worker::IoWorker::new());
    on(&r, Page::Tag("work".into()));
    select_note(&r, "b.md");
    let at = row_of_note(&r, "b.md") as i32;
    let st = &*r.st;
    crate::stall::on_window("folder_browse_pin", || st.hold_notes_folder(), || r.win.invoke_pin_toggled(at));
}
