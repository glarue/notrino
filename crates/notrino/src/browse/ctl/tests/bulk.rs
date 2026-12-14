//! A tag added to, or removed from, every note a page lists, from the page's ⋯ menu: the tag field says what Return
//! will do from the loader's count, the change runs on the copy thread counting its notes on the status line, and the
//! result line says how many notes changed and how many couldn't be. The window shows on Today (Nov 18, 2026) and the
//! loader's replies wait for `release`, as in the editing tests.
use super::actions::{fm, field_reads, hops, io_queued, land, line, page_menu, suggestions, tags_of};
use super::add::{on, select_note};
use super::editing::{body, edit_rig, enter, key, on_disk, settle, typed, WAIT};
use super::*;
use crate::note_actions::waiting;

/// `a.md` (Nov 18) `#work` in its text; `b.md` (Nov 17) `#work/q3`; `c.md` (Nov 17) no tag; `d.md` (Nov 16) `Work` in
/// its front matter.
fn work(root: &Path) {
    note_fm(root, "a.md", "2026-11-18T09:00", &fm(""), "one #work\n");
    note_fm(root, "b.md", "2026-11-17T09:00", &fm(""), "two #work/q3\n");
    note_fm(root, "c.md", "2026-11-17T08:00", &fm(""), "three\n");
    note_fm(root, "d.md", "2026-11-16T09:00", &fm("tags:\n  - Work\n"), "four\n");
}

/// Picks the ⋯ menu's item `label`; the tag field's count lands.
fn pick(r: &Rig, label: &str) {
    let i = page_menu(r).iter().position(|l| l == label).unwrap_or_else(|| panic!("{label}: {:?}", page_menu(r)));
    r.win.invoke_page_menu_pick(i as i32, 300.0, 60.0);
    settle(r);
    r.release();
}

/// Which of the ⋯ menu's items have a separator above them.
fn seps(r: &Rig) -> Vec<bool> {
    r.win.get_page_menu().iter().map(|m| m.sep_before).collect()
}

#[test]
fn the_page_menu_offers_bulk_tagging_with_the_whole_count() {
    let (_d, _root, r) = edit_rig(work);
    assert!(page_menu(&r).is_empty(), "Today");
    on(&r, Page::Tag("work".into()));
    assert_eq!(page_menu(&r), ["Rename tag…", "Add tag to all 3…", "Remove tag from all 3…"]);
    assert_eq!(seps(&r), [false, true, false], "a separator under Rename tag…");
    on(&r, Page::Day(nov(17)));
    assert_eq!(page_menu(&r), ["Add tag to all 2…", "Remove tag from all 2…"]);
    assert_eq!(seps(&r), [false, false], "none with nothing above them");
    on(&r, Page::Untagged);
    assert_eq!(page_menu(&r), ["Add tag to all 1…"], "nothing to remove on Untagged");
    on(&r, Page::Search("zebra".into()));
    assert!(page_menu(&r).is_empty(), "no match: nothing to tag");
}

/// While another page is on its way, the ⋯ menu still shows the page it replaces: its bulk items open nothing.
#[test]
fn a_bulk_item_waits_for_the_page_on_its_way() {
    let (_d, _root, r) = edit_rig(work);
    on(&r, Page::Day(nov(17)));
    r.b.open_page(Page::Tag("work".into()));
    assert_eq!(page_menu(&r), ["Add tag to all 2…", "Remove tag from all 2…"], "the Day page's, until the Tag page comes");
    r.win.invoke_page_menu_pick(0, 300.0, 60.0);
    settle(&r);
    assert!(!r.win.get_tag_field_open());
    r.release();
    settle(&r);
    pick(&r, "Add tag to all 3…");
    assert!(r.win.get_tag_field_open());
}

#[test]
fn bulk_add_says_what_it_will_do_and_tags_every_note_on_the_page() {
    let (_d, root, r) = edit_rig(work);
    let rx = hops(&r);
    let c = std::fs::read(root.join("c.md")).unwrap();
    on(&r, Page::Tag("work".into()));
    r.win.invoke_page_menu_pick(1, 300.0, 60.0);
    settle(&r);
    assert!(r.win.get_tag_field_open() && r.win.get_tag_field_focused());
    assert_eq!((r.win.get_tag_field_text().as_str(), r.win.get_tag_field_action().as_str(), line(&r).as_str()), ("", "Add", "Counting…"));
    assert!(!r.win.get_tag_field_ok());
    r.release();
    field_reads(&r, "#Work");
    assert_eq!(line(&r), "Adds #Work to 1 note · 2 have it already", "b has only #work/q3");
    field_reads(&r, "a b");
    assert_eq!((line(&r), r.win.get_tag_field_ok()), (String::new(), false));
    field_reads(&r, "new");
    assert_eq!((line(&r), r.win.get_tag_field_ok()), ("Adds #new to 3 notes".to_string(), true));
    key(&r, &[], K::Return);
    assert!(!r.win.get_tag_field_open());
    land(&r, &rx);
    for rel in ["a.md", "b.md", "d.md"] {
        assert!(on_disk(&root, rel).0.iter().any(|l| l.contains("new")), "{rel}");
    }
    assert_eq!(std::fs::read(root.join("c.md")).unwrap(), c, "not on the page");
    assert!(status(&r).0.starts_with("Added #new to 3 notes"), "{:?}", status(&r));
    r.release();
    settle(&r);
    assert!(tags_of(&r, "a.md").contains(&"new".to_string()), "the page loaded again");
}

#[test]
fn bulk_remove_offers_the_pages_tags_and_takes_only_the_exact_tag() {
    let (_d, root, r) = edit_rig(work);
    let rx = hops(&r);
    on(&r, Page::Tag("work".into()));
    pick(&r, "Remove tag from all 3…");
    assert_eq!((r.win.get_tag_field_text().as_str(), r.win.get_tag_field_action().as_str()), ("work", "Remove"));
    assert_eq!(line(&r), "Removes #work from 2 notes", "a and d; b has #work/q3");
    field_reads(&r, "");
    assert_eq!(suggestions(&r), ["#work", "#work/q3"], "only the page's tags");
    field_reads(&r, "soup");
    assert!(!r.win.get_tag_field_ok(), "no note here has it");
    field_reads(&r, "work");
    key(&r, &[], K::Return);
    land(&r, &rx);
    assert_eq!((body(&root, "a.md"), body(&root, "b.md")), ("one work\n".to_string(), "two #work/q3\n".to_string()));
    assert!(!on_disk(&root, "d.md").0.iter().any(|l| l.contains("Work")));
    assert!(status(&r).0.starts_with("Removed #work from 2 notes"), "{:?}", status(&r));
    // On another page the field opens empty.
    on(&r, Page::Day(nov(17)));
    pick(&r, "Remove tag from all 2…");
    assert_eq!((r.win.get_tag_field_text().as_str(), suggestions(&r)), ("", vec!["#work/q3".to_string()]));
}

/// A note still in the cloud is skipped and counted; a note that joins the page while it runs isn't touched; the ⋯
/// items are off meanwhile and the line counts.
#[test]
fn a_running_bulk_change_counts_skips_and_leaves_later_notes() {
    let (_d, root, r) = edit_rig(|root| {
        note_fm(root, "a.md", "2026-11-17T09:00", &fm(""), "one\n");
        note_fm(root, "b.md", "2026-11-17T08:00", &fm(""), "two\n");
    });
    let rx = hops(&r);
    on(&r, Page::Day(nov(17)));
    pick(&r, "Add tag to all 2…");
    field_reads(&r, "x");
    // `b.md` reads as still in the cloud; the copy thread says it reached its first note (the page's notes are
    // gathered by then), then waits there until `held` drops.
    let (held, gate) = mpsc::channel::<()>();
    let (reached, at_first) = mpsc::channel::<()>();
    let (gate, reached) = (Mutex::new(gate), Mutex::new(reached));
    r.st.store.set_stand_in_check(Arc::new(move |abs: &Path| {
        if std::thread::current().name() == Some("notrino-copy") {
            let _ = reached.lock().unwrap().send(());
            let _ = gate.lock().unwrap().recv_timeout(WAIT);
        }
        abs.ends_with("b.md")
    }));
    key(&r, &[], K::Return);
    assert!(r.win.get_page_menu().iter().all(|m| !m.enabled), "one bulk change at a time");
    at_first.recv_timeout(WAIT).expect("the change reached its first note");
    note_fm(&root, "late.md", "2026-11-17T10:00", &fm(""), "late\n");
    crate::service::index_saved(&r.st, Path::new("late.md"));
    let late = std::fs::read(root.join("late.md")).unwrap();
    r.b.tick(1100);
    assert_eq!(status(&r).0, "Tagging… 0 of 2");
    drop(held);
    land(&r, &rx);
    assert!(on_disk(&root, "a.md").0.iter().any(|l| l.contains('x')));
    assert_eq!((body(&root, "b.md"), std::fs::read(root.join("late.md")).unwrap()), ("two\n".to_string(), late));
    assert_eq!(status(&r), ("Added #x to 1 note · 1 couldn't be changed".to_string(), true));
    r.release();
    settle(&r);
    assert!(r.win.get_page_menu().iter().all(|m| m.enabled));
    r.b.tick(1000 + crate::browse::ctl::bulk::UNDO_BULK_MS);
    assert_eq!(status(&r), (String::new(), false), "the count doesn't come back as the Undo line goes");
}

/// Review Focus 3.
#[test]
fn a_bulk_change_finishes_the_edit_and_the_waiting_delete_first() {
    let (_d, root, r) = edit_rig(|root| {
        note_fm(root, "a.md", "2026-11-17T09:00", &fm(""), "one");
        note_fm(root, "b.md", "2026-11-17T08:00", &fm(""), "two\n");
    });
    let rx = hops(&r);
    on(&r, Page::Day(nov(17)));
    select_note(&r, "b.md");
    key(&r, &[K::Control], K::Backspace);
    assert_eq!(r.win.get_status_action(), "Undo", "the delete waits");
    enter(&r, "a.md");
    typed(&r, " more");
    pick(&r, "Add tag to all 2…");
    field_reads(&r, "x");
    key(&r, &[], K::Return);
    land(&r, &rx);
    assert!(!r.b.editing());
    assert_eq!(body(&root, "a.md"), "one more", "the edit saved, then tagged");
    assert!(on_disk(&root, "a.md").0.iter().any(|l| l.contains('x')));
    assert!(!root.join("b.md").exists(), "the delete committed first, as before a rename");
}

/// Task 5 review: the delete a bulk change commits first goes to the I/O worker, the change to the copy thread. While
/// the I/O worker is slow (held here), the change gathers and writes nothing until the delete ran: the note is trashed,
/// never tagged (written first, the delete would keep it), and not counted.
#[test]
fn a_bulk_change_waits_for_the_delete_it_commits() {
    let (_d, root, r) = edit_rig(|root| {
        note_fm(root, "a.md", "2026-11-17T09:00", &fm(""), "one\n");
        note_fm(root, "b.md", "2026-11-17T08:00", &fm(""), "two\n");
    });
    let rx = hops(&r);
    on(&r, Page::Day(nov(17)));
    select_note(&r, "b.md");
    key(&r, &[K::Control], K::Backspace);
    pick(&r, "Add tag to all 2…");
    field_reads(&r, "x");
    let (a, b) = (std::fs::read(root.join("a.md")).unwrap(), std::fs::read(root.join("b.md")).unwrap());
    let hold = r.st.io.hold();
    key(&r, &[], K::Return);
    io_queued(&r, 2);
    assert_eq!((std::fs::read(root.join("a.md")).unwrap(), std::fs::read(root.join("b.md")).unwrap()), (a, b), "nothing yet");
    drop(hold);
    land(&r, &rx);
    land(&r, &rx);
    assert_eq!(waiting(&r.st), ["b.md"], "the delete committed: not kept as changed");
    assert!(on_disk(&root, "a.md").0.iter().any(|l| l.contains('x')));
    assert_eq!(status(&r), ("Added #x to 1 note".to_string(), false), "the deleted note isn't counted");
}

/// A bulk change run from `page`'s ⋯ menu item `label` with `name`, landed.
fn ran(r: &Rig, rx: &mpsc::Receiver<Delivery>, page: Page, label: &str, name: &str) {
    on(r, page);
    pick(r, label);
    field_reads(r, name);
    key(r, &[], K::Return);
    land(r, rx);
}

/// The note's front matter holds `tag` as written (case matters; none of the tags used here can be part of an id).
fn has(root: &Path, rel: &str, tag: &str) -> bool {
    on_disk(root, rel).0.iter().any(|l| l.contains(tag))
}

/// Review Focus 5: `a` and `d` had the tag (in another case): the add changes only `b`, and its Undo only `b`.
#[test]
fn undo_of_a_bulk_add_touches_only_the_notes_it_changed() {
    let (_d, root, r) = edit_rig(work);
    let rx = hops(&r);
    let (a, d) = (std::fs::read(root.join("a.md")).unwrap(), std::fs::read(root.join("d.md")).unwrap());
    ran(&r, &rx, Page::Tag("work".into()), "Add tag to all 3…", "WORK");
    assert_eq!((status(&r), r.win.get_status_action().to_string()), (("Added #WORK to 1 note".to_string(), false), "Undo".to_string()));
    assert!(has(&root, "b.md", "WORK"));
    r.win.invoke_status_action_clicked();
    assert_eq!(r.win.get_status_action(), "", "the Undo is taken");
    land(&r, &rx);
    assert!(!has(&root, "b.md", "WORK"));
    assert_eq!(body(&root, "b.md"), "two #work/q3\n");
    assert_eq!((std::fs::read(root.join("a.md")).unwrap(), std::fs::read(root.join("d.md")).unwrap()), (a, d), "the tag they had stays");
    assert_eq!(status(&r), ("Undone in 1 note".to_string(), false));
    key(&r, &[K::Control], "z");
    assert!(!r.b.bulk_running(), "no Undo of an Undo");
}

#[test]
fn undo_of_a_bulk_remove_puts_the_tag_back_in_front_matter() {
    let (_d, root, r) = edit_rig(work);
    let rx = hops(&r);
    ran(&r, &rx, Page::Tag("work".into()), "Remove tag from all 3…", "work");
    assert_eq!(r.win.get_status_action(), "Undo");
    key(&r, &[K::Control], "z");
    land(&r, &rx);
    assert_eq!(body(&root, "a.md"), "one work\n", "not written back into the text");
    assert!(has(&root, "a.md", "work"), "in the front matter");
    assert!(has(&root, "d.md", "Work") && !has(&root, "d.md", "work"), "as that note spelled it: `Work`, not `work`");
    assert_eq!(body(&root, "b.md"), "two #work/q3\n");
    assert_eq!(status(&r), ("Undone in 2 notes".to_string(), false));
}

#[test]
fn the_bulk_undo_lasts_five_seconds_and_goes_with_the_window() {
    let (_d, root, r) = edit_rig(work);
    let rx = hops(&r);
    ran(&r, &rx, Page::Day(nov(17)), "Add tag to all 2…", "x");
    r.b.tick(1000 + 5000 - 1);
    assert_eq!(r.win.get_status_action(), "Undo");
    r.b.tick(1000 + 5000);
    assert_eq!(r.win.get_status_action(), "", "five seconds");
    key(&r, &[K::Control], "z");
    assert!(!r.b.bulk_running() && has(&root, "c.md", "x"), "lapsed: ⌘Z does nothing");
    ran(&r, &rx, Page::Day(nov(17)), "Add tag to all 2…", "y");
    r.b.closed();
    r.win.show().unwrap();
    r.b.opened();
    r.release();
    assert_eq!(r.win.get_status_action(), "");
    key(&r, &[K::Control], "z");
    assert!(!r.b.bulk_running() && has(&root, "c.md", "y"), "gone with the window");
}

/// Review Focus 4.
#[test]
fn undo_after_leaving_the_page_undoes_only_the_changed_notes() {
    let (_d, root, r) = edit_rig(work);
    let rx = hops(&r);
    ran(&r, &rx, Page::Day(nov(17)), "Add tag to all 2…", "zq");
    note_fm(&root, "late.md", "2026-11-17T10:00", &fm("tags:\n  - zq\n"), "late\n");
    crate::service::index_saved(&r.st, Path::new("late.md"));
    on(&r, Page::Today);
    assert_eq!(r.win.get_status_action(), "Undo", "it outlives the page");
    key(&r, &[K::Control], "z");
    land(&r, &rx);
    assert!(!has(&root, "b.md", "zq") && !has(&root, "c.md", "zq"));
    assert!(has(&root, "late.md", "zq"), "a note the change never changed");
    assert_eq!(status(&r).0, "Undone in 2 notes");
}

#[test]
fn a_delete_takes_the_bulk_undos_place() {
    let (_d, root, r) = edit_rig(work);
    let rx = hops(&r);
    ran(&r, &rx, Page::Day(nov(17)), "Add tag to all 2…", "x");
    r.release();
    settle(&r);
    select_note(&r, "c.md");
    key(&r, &[K::Control], K::Backspace);
    assert!(status(&r).0.starts_with("Deleted"), "{:?}", status(&r));
    key(&r, &[K::Control], "z");
    assert!(root.join("c.md").exists() && has(&root, "b.md", "x"), "⌘Z undid the delete, not the tags");
    key(&r, &[K::Control], "z");
    assert!(!r.b.bulk_running() && has(&root, "b.md", "x"), "the change's Undo went with its line");
}

/// The Undo writes notes as the change did: the block being edited is finished first, its typing saved, and the Undo
/// runs once it is.
#[test]
fn the_bulk_undo_finishes_the_edit_first() {
    let (_d, root, r) = edit_rig(work);
    let rx = hops(&r);
    ran(&r, &rx, Page::Day(nov(17)), "Add tag to all 2…", "x");
    r.release();
    settle(&r);
    enter(&r, "c.md");
    typed(&r, " more");
    r.win.invoke_status_action_clicked();
    land(&r, &rx);
    assert!(!r.b.editing());
    assert_eq!(body(&root, "c.md"), "three more\n", "the edit saved");
    assert!(!has(&root, "b.md", "x") && !has(&root, "c.md", "x"), "then undone");
    assert_eq!(status(&r).0, "Undone in 2 notes");
}

/// A delete made while the change ran waits under the change's Undo line, which took its place. The Undo commits it
/// first, as the change does: written first, the note would read as changed since and the delete would keep it.
#[test]
fn the_bulk_undo_commits_a_waiting_delete_first() {
    let (_d, root, r) = edit_rig(work);
    let rx = hops(&r);
    on(&r, Page::Day(nov(17)));
    pick(&r, "Add tag to all 2…");
    field_reads(&r, "x");
    key(&r, &[], K::Return);
    let landing = rx.recv_timeout(WAIT).expect("the change ran");
    select_note(&r, "c.md");
    key(&r, &[K::Control], K::Backspace);
    assert!(status(&r).0.starts_with("Deleted"), "{:?}", status(&r));
    landing(&r.b);
    settle(&r);
    assert_eq!((status(&r).0, r.win.get_status_action().to_string()), ("Added #x to 2 notes".to_string(), "Undo".to_string()));
    r.win.invoke_status_action_clicked();
    land(&r, &rx);
    assert!(!root.join("c.md").exists(), "the delete committed, not kept as changed");
    assert_eq!(waiting(&r.st), ["c.md"]);
    assert!(!has(&root, "b.md", "x"));
    assert_eq!(status(&r).0, "Undone in 1 note", "the deleted note isn't counted");
}

/// Task 6 review: ⌘Z follows the line on show. Under the change's Undo line, which took the place of a delete made
/// while the change ran, ⌘Z takes the change back as the button does (the delete committed first), and the delete whose
/// line is gone stays.
#[test]
fn cmd_z_under_the_bulk_undo_line_undoes_the_change_not_the_delete_under_it() {
    let (_d, root, r) = edit_rig(work);
    let rx = hops(&r);
    on(&r, Page::Day(nov(17)));
    pick(&r, "Add tag to all 2…");
    field_reads(&r, "x");
    key(&r, &[], K::Return);
    let landing = rx.recv_timeout(WAIT).expect("the change ran");
    select_note(&r, "c.md");
    key(&r, &[K::Control], K::Backspace);
    landing(&r.b);
    settle(&r);
    assert_eq!((status(&r).0, r.win.get_status_action().to_string()), ("Added #x to 2 notes".to_string(), "Undo".to_string()));
    key(&r, &[K::Control], "z");
    assert!(r.b.bulk_running(), "the change's Undo runs");
    land(&r, &rx);
    assert!(!root.join("c.md").exists(), "the delete committed, not undone");
    assert_eq!(waiting(&r.st), ["c.md"]);
    assert!(!has(&root, "b.md", "x"));
    assert_eq!(status(&r).0, "Undone in 1 note");
}

/// A bulk change whose run ends before the window goes on (the copy thread outran it) still lands through the hop.
#[test]
fn a_bulk_change_that_ends_first_still_lands_through_the_hop() {
    let (_d, root, r) = edit_rig(three);
    let rx = hops(&r);
    r.st.copies.ends_first();
    on(&r, Page::Day(nov(17)));
    pick(&r, "Add tag to all 3…");
    field_reads(&r, "zq");
    key(&r, &[], K::Return);
    assert!(r.b.bulk.borrow().is_some(), "it waits for the hop");
    land(&r, &rx);
    r.release();
    settle(&r);
    assert_eq!(status(&r), ("Added #zq to 3 notes".to_string(), false));
    assert!(["a.md", "b.md", "c.md"].into_iter().all(|rel| has(&root, rel, "zq")));
}

/// `a.md` (9:00), `b.md` (8:00) and `c.md` (7:00) on Nov 17, none tagged.
fn three(root: &Path) {
    note_fm(root, "a.md", "2026-11-17T09:00", &fm(""), "one\n");
    note_fm(root, "b.md", "2026-11-17T08:00", &fm(""), "two\n");
    note_fm(root, "c.md", "2026-11-17T07:00", &fm(""), "three\n");
}

/// From now on, the notes folder `root` goes away (renamed to `away`) as a run on the copy thread reaches `b.md`, the
/// middle note whichever end it starts from (as the run asks whether the note is still in the cloud: none is).
fn gone_at_b(r: &Rig, root: &Path, away: &Path) {
    let (root, away) = (root.to_path_buf(), away.to_path_buf());
    r.st.store.set_stand_in_check(Arc::new(move |abs: &Path| {
        if std::thread::current().name() == Some("notrino-copy") && abs.ends_with("b.md") {
            std::fs::rename(&root, &away).unwrap();
        }
        false
    }));
}

/// The run sent lands, the notes folder put back at `root` from `away` first.
fn land_back(r: &Rig, rx: &mpsc::Receiver<Delivery>, root: &Path, away: &Path) {
    let landing = rx.recv_timeout(WAIT).expect("the run ran");
    std::fs::rename(away, root).unwrap();
    r.st.store.set_stand_in_check(Arc::new(|_: &Path| false));
    landing(&r.b);
    settle(r);
}

/// The status line, and its button's word.
fn line_up(r: &Rig) -> ((String, bool), String) {
    (status(r), r.win.get_status_action().to_string())
}

/// Adds `tag` to the note `rel`, as its `+ tag` does.
fn retag(r: &Rig, rel: &str, tag: &str) {
    let id = r.st.with_index(|ix| ix.id_for_path(Path::new(rel))).unwrap().expect("indexed");
    let note = crate::service::NoteRefDto { id: id.to_string(), rel_path: rel.into() };
    assert!(crate::note_actions::edit_tags_logic(&r.st, &note, &notrino_core::note::TagEdit::Add(tag.into())).unwrap());
}

/// Final review: an Undo the copy thread refuses at start (the notes folder isn't answering a write) comes back with
/// its line, red, for its full time from then; once the folder answers, Undo takes the change back.
#[test]
fn an_undo_refused_at_start_comes_back_and_works_again() {
    let (_d, root, r) = edit_rig(work);
    let rx = hops(&r);
    ran(&r, &rx, Page::Day(nov(17)), "Add tag to all 2…", "zq");
    r.release();
    settle(&r);
    // A write out past its limit: the I/O worker is stalled.
    let hold = r.st.io.hold();
    let _out = r.st.io.send(std::time::Duration::ZERO, || ()).unwrap();
    assert!(r.st.io.stalled());
    r.b.set_clock(Some(5000));
    r.win.invoke_status_action_clicked();
    assert!(!r.b.bulk_running(), "refused at start");
    let refused = (("Notes folder isn't responding · Undo again in a moment".to_string(), true), "Undo".to_string());
    assert_eq!(line_up(&r), refused);
    assert!(has(&root, "b.md", "zq") && has(&root, "c.md", "zq"), "nothing undone");
    r.b.tick(5000 + crate::browse::ctl::bulk::UNDO_BULK_MS - 1);
    assert_eq!(line_up(&r), refused, "a fresh time");
    drop(hold);
    r.st.io.settle();
    assert!(!r.st.io.stalled());
    r.win.invoke_status_action_clicked();
    land(&r, &rx);
    assert!(!has(&root, "b.md", "zq") && !has(&root, "c.md", "zq"));
    assert_eq!(line_up(&r), (("Undone in 2 notes".to_string(), false), String::new()));
}

/// Final review: an Undo the notes folder leaves partway comes back, red, for the notes it didn't undo, and only those:
/// the note it undid, tagged again by hand since, keeps its tag through the second Undo.
#[cfg(unix)]
#[test]
fn an_undo_stopped_partway_comes_back_for_the_rest_only() {
    let (d, root, r) = edit_rig(three);
    let rx = hops(&r);
    ran(&r, &rx, Page::Day(nov(17)), "Add tag to all 3…", "zq");
    r.release();
    settle(&r);
    assert_eq!(status(&r), ("Added #zq to 3 notes".to_string(), false));
    let away = d.path().join("away");
    gone_at_b(&r, &root, &away);
    r.win.invoke_status_action_clicked();
    land_back(&r, &rx, &root, &away);
    let back = (("Notes folder isn't available · Undo again when it's back".to_string(), true), "Undo".to_string());
    assert_eq!(line_up(&r), back);
    let undone: Vec<&str> = ["a.md", "b.md", "c.md"].into_iter().filter(|rel| !has(&root, rel, "zq")).collect();
    assert_eq!(undone.len(), 1, "it stopped at its second note: {undone:?}");
    retag(&r, undone[0], "zq");
    r.win.invoke_status_action_clicked();
    land(&r, &rx);
    assert_eq!(status(&r), ("Undone in 2 notes".to_string(), false));
    for rel in ["a.md", "b.md", "c.md"] {
        assert_eq!(has(&root, rel, "zq"), rel == undone[0], "{rel}");
    }
}

/// Final review: a change the notes folder leaves partway says why, red, with the Undo of the notes it changed, which
/// takes back those and no other. Left to lapse, the Undo goes and the line stays.
#[cfg(unix)]
#[test]
fn a_bulk_change_stopped_partway_offers_the_undo_of_what_it_changed() {
    let (d, root, r) = edit_rig(three);
    let rx = hops(&r);
    let away = d.path().join("away");
    let stop_partway = || {
        on(&r, Page::Day(nov(17)));
        pick(&r, "Add tag to all 3…");
        field_reads(&r, "zq");
        gone_at_b(&r, &root, &away);
        key(&r, &[], K::Return);
        land_back(&r, &rx, &root, &away);
        r.release();
        settle(&r);
    };
    stop_partway();
    let stopped = ("Notes folder isn't available · tag again when it's back".to_string(), true);
    assert_eq!(line_up(&r), (stopped.clone(), "Undo".to_string()));
    let changed: Vec<&str> = ["a.md", "b.md", "c.md"].into_iter().filter(|rel| has(&root, rel, "zq")).collect();
    assert_eq!(changed.len(), 1, "it stopped at its second note: {changed:?}");
    r.win.invoke_status_action_clicked();
    land(&r, &rx);
    assert!(["a.md", "b.md", "c.md"].iter().all(|rel| !has(&root, rel, "zq")));
    assert_eq!(status(&r), ("Undone in 1 note".to_string(), false));
    stop_partway();
    r.b.tick(1000 + crate::browse::ctl::bulk::UNDO_BULK_MS);
    assert_eq!(line_up(&r), (stopped, String::new()), "the Undo's time is over: the line stays");
}

/// Final review: Undo clicked while the edit's save is out (held here) waits for it, and its time stands still
/// meanwhile: past the Undo's time, the save lands and the Undo runs.
#[test]
fn an_undo_waiting_for_the_edits_save_outlives_its_time_and_still_undoes() {
    let (_d, root, r) = edit_rig(work);
    let rx = hops(&r);
    ran(&r, &rx, Page::Day(nov(17)), "Add tag to all 2…", "zq");
    r.release();
    settle(&r);
    enter(&r, "c.md");
    typed(&r, " more");
    let hold = r.st.io.hold();
    r.win.invoke_status_action_clicked();
    assert!(!r.b.bulk_running(), "it waits for the save");
    r.b.tick(1000 + 3 * crate::browse::ctl::bulk::UNDO_BULK_MS);
    assert_eq!(r.win.get_status_action(), "Undo", "its time stands still");
    drop(hold);
    land(&r, &rx);
    assert!(r.b.bulk_running(), "the save landed: the Undo runs");
    land(&r, &rx);
    assert_eq!(body(&root, "c.md"), "three more\n", "the edit saved");
    assert!(!has(&root, "b.md", "zq") && !has(&root, "c.md", "zq"), "then undone");
    assert_eq!(status(&r).0, "Undone in 2 notes");
}

/// An Undo that waited for the edit's save and was dropped (typing goes on) gets its full time again from then.
#[test]
fn an_undo_dropped_while_it_waited_lapses_a_full_time_later() {
    let (_d, root, r) = edit_rig(work);
    let rx = hops(&r);
    ran(&r, &rx, Page::Day(nov(17)), "Add tag to all 2…", "zq");
    r.release();
    settle(&r);
    enter(&r, "c.md");
    typed(&r, " more");
    let hold = r.st.io.hold();
    r.win.invoke_status_action_clicked();
    r.b.tick(20_000);
    typed(&r, "!");
    r.b.tick(20_000 + crate::browse::ctl::bulk::UNDO_BULK_MS);
    assert_eq!(r.win.get_status_action(), "Undo", "its time started again once it no longer waited");
    r.b.tick(20_000 + 2 * crate::browse::ctl::bulk::UNDO_BULK_MS);
    assert_eq!(r.win.get_status_action(), "", "then lapsed");
    drop(hold);
    land(&r, &rx);
    assert!(!r.b.bulk_running());
    assert!(has(&root, "b.md", "zq") && has(&root, "c.md", "zq"), "never undone");
}
