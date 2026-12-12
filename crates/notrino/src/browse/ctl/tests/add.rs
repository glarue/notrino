//! Writing a note from a page: "Write a note here" opens the column in the add row's place, prefilled for the page; the
//! note is created once (dated today), and shows up on the page it was written from. The window shows, the clock is
//! fixed and the loader's replies wait for `release`, as in the editing tests. The notes are created at the local
//! clock's time (`chrono::Local::now`), which no test fixes: the page's own day (Nov 18) only names the pages.
use std::time::Duration;

use super::editing::{
    body, edit_rig, edit_rig_with, enter, key, note_files, on_disk, phase, settle, today_note, typed, BLOCKED, WAIT,
};
use super::*;
use crate::browse::edit::{Phase, Target, ADD_HERE, WRITE_ABOUT};
use notrino_core::links::slash_path;
use notrino_core::note::note_rel_path;
use notrino_core::projects::ProjectRule;

/// The add row on the page.
fn add_row(r: &Rig) -> usize {
    r.b.model().rows().iter().position(|x| x.kind == RowKind::AddRow).expect("an add row")
}

/// The notes in `root` that aren't in `before`, by their paths from `root`.
fn new_notes(root: &Path, before: &[PathBuf]) -> Vec<String> {
    let new = note_files(root).into_iter().filter(|p| !before.contains(p));
    new.map(|p| slash_path(p.strip_prefix(root).unwrap())).collect()
}

/// The folder a note created now goes in.
fn todays_folder() -> String {
    slash_path(note_rel_path(&chrono::Local::now().fixed_offset(), "note").parent().unwrap())
}

/// `rel`'s folder.
fn folder(rel: &str) -> &str {
    rel.rsplit_once('/').map_or("", |(dir, _)| dir)
}

/// Opens `page` and lays it out.
pub(super) fn on(r: &Rig, page: Page) {
    r.b.open_page(page);
    r.release();
    settle(r);
}

/// Clicks the add row.
fn click_add(r: &Rig) {
    r.win.invoke_row_clicked(add_row(r) as i32, 1);
    settle(r);
}

/// A Tag page's add row: one click opens the column in its place, with the tag as the page shows it two lines down and
/// the keyboard above it. "hello" and a newline make the note (one file, in today's folder, tagged), and its row tops
/// the stream with the editor on it; the add row is back above it.
#[test]
fn a_note_added_on_a_tag_page_is_dated_today_and_carries_the_tag() {
    let (_d, root, r) = edit_rig(|root| note_fm(root, "w.md", "2026-11-05T09:00", "", "older #Work"));
    on(&r, Page::Tag("work".into()));
    let add = add_row(&r);
    assert_eq!(r.b.model().rows()[add].title, ADD_HERE);
    let before = note_files(&root);
    click_add(&r);
    assert!(r.b.editing() && r.b.column().active() && r.win.get_column_mode());
    assert_eq!((r.b.model().editing_index(), r.win.get_edit_row()), (Some(add), add as i32), "in the add row's place");
    assert!(r.win.get_editor_shown());
    assert_eq!(r.b.column().joined(), "\n\n#Work", "the tag as the page shows it");
    assert_eq!(r.b.column().keyboard(&r.win), Some((0, 0, 0)), "the keyboard above it");
    assert!(matches!(r.b.session().as_ref().map(|s| s.target().clone()), Some(Target::New { .. })));
    typed(&r, "hello\n");
    assert!(new_notes(&root, &before).is_empty(), "nothing before the debounce");
    r.b.tick(1300);
    let new = new_notes(&root, &before);
    assert_eq!(new.len(), 1, "{new:?}");
    assert_eq!(folder(&new[0]), todays_folder(), "dated today");
    assert_eq!(body(&root, &new[0]), "hello\n\n\n#Work");
    r.release();
    settle(&r);
    let at = row_of_note(&r, &new[0]);
    assert_eq!(r.blocks()[0], "hello", "it tops the stream");
    assert_eq!(r.b.model().rows()[at].tags, ["Work"]);
    assert_eq!((r.b.model().editing_index(), r.win.get_edit_row()), (Some(at), at as i32), "the editor follows it");
    assert_eq!(r.b.model().rows()[add_row(&r)].title, ADD_HERE, "the add row is back");
    assert!(add_row(&r) < at);
    let id = r.b.model().rows()[at].key.clone();
    assert_eq!(r.b.session().as_ref().map(|s| s.key().to_string()), Some(id));
    assert_eq!(r.b.column().joined(), "hello\n\n\n#Work");
}

/// On a past day's page (Enter on the selected add row), the note opens with a link to that day, is dated today, and
/// shows under that day's "Added later".
#[test]
fn a_note_added_on_a_past_day_links_back_and_shows_under_added_later() {
    let (_d, root, r) = edit_rig(|root| note_fm(root, "a.md", "2026-11-05T09:00", "", "on the fifth"));
    on(&r, Page::Day(nov(5)));
    let before = note_files(&root);
    key(&r, &[], K::DownArrow);
    assert_eq!(r.b.model().selected().map(|x| x.kind), Some(RowKind::Ghost), "the Ghost first");
    key(&r, &[], K::DownArrow);
    assert_eq!(r.b.model().selected().map(|x| x.kind), Some(RowKind::AddRow));
    key(&r, &[], K::Return);
    assert_eq!(r.b.column().joined(), "\n\n[Nov 5, 2026](notrino://day/2026-11-05)");
    typed(&r, "later thought\n");
    r.b.tick(1300);
    let new = new_notes(&root, &before);
    assert_eq!(new.len(), 1, "{new:?}");
    assert_eq!(folder(&new[0]), todays_folder(), "dated today");
    assert_eq!(body(&root, &new[0]), "later thought\n\n\n[Nov 5, 2026](notrino://day/2026-11-05)");
    r.release();
    settle(&r);
    let at = row_of_note(&r, &new[0]);
    assert_eq!(r.b.model().rows()[at - 1].title, "Added later");
    assert!(!r.b.model().rows()[at].left);
    assert_eq!(r.b.model().editing_index(), Some(at), "the editor follows it");
    assert!(row_of_note(&r, "a.md") < at, "the day's own note stays in its stream");
}

/// On a Project page whose rule has no tag, the note opens with a link to the page, and it shows on the page (its link
/// arm) at the top of the stream.
#[test]
fn a_note_added_on_a_project_without_a_tag_links_to_the_project_page() {
    let rule = ProjectRule {
        slug: "dotfiles".into(),
        name: "Dot files".into(),
        matches: "dotfiles".into(),
        bundles: vec!["com.apple.Terminal".into()],
        tag: None,
    };
    let (_d, root, r) = edit_rig(|root| {
        titled(root, "dotfiles", 2);
        let dir = root.join("notrino").join("projects");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("dotfiles.md"), notrino_core::projects::render_rule(&rule)).unwrap();
    });
    crate::projects::reload(&r.st);
    on(&r, Page::Project("dotfiles".into()));
    assert_eq!(r.blocks().len(), 2);
    let before = note_files(&root);
    click_add(&r);
    assert_eq!(r.b.column().joined(), "\n\n[Dot files](notrino://project/dotfiles)");
    typed(&r, "about the config\n");
    r.b.tick(1300);
    let new = new_notes(&root, &before);
    assert_eq!(new.len(), 1, "{new:?}");
    assert_eq!(body(&root, &new[0]), "about the config\n\n\n[Dot files](notrino://project/dotfiles)");
    r.release();
    settle(&r);
    assert_eq!(r.blocks()[0], "about the config", "on the page, at the top of its stream");
    let at = row_of_note(&r, &new[0]);
    assert!(!r.b.model().rows()[at].left);
    assert_eq!(r.b.model().editing_index(), Some(at));
}

/// The add row opened and left without typing (Esc, or typed and taken back to the prefill, or the window hidden)
/// writes nothing: no note, no draft.
#[test]
fn an_untouched_add_row_leaves_no_file() {
    let (_d, root, r) = edit_rig(|root| note_fm(root, "w.md", "2026-11-05T09:00", "", "older #work"));
    on(&r, Page::Tag("work".into()));
    let before = note_files(&root);
    click_add(&r);
    key(&r, &[], K::Escape);
    assert!(!r.b.editing() && !r.b.column().active() && !r.win.get_column_mode());
    click_add(&r);
    typed(&r, "x");
    key(&r, &[], K::Backspace);
    assert_eq!(r.b.column().joined(), "\n\n#work");
    r.b.tick(9000);
    key(&r, &[], K::Escape);
    assert!(!r.b.editing());
    click_add(&r);
    r.b.closed();
    assert!(!r.b.editing());
    assert_eq!(note_files(&root), before, "no note");
    assert!(r.st.drafts.list().unwrap().is_empty(), "no draft");
}

/// A creation the notes folder doesn't answer in time is never started twice: the stalled line stays, typing goes on,
/// and no tick starts another. Esc waits for it. When it lands there is one note, and the text typed meanwhile is saved
/// into it at once, as an edit of that note; then the edit leaves.
#[test]
fn a_stalled_create_makes_one_note_and_later_typing_edits_it() {
    let (_d, root, r) = edit_rig_with(
        |root| note_fm(root, "w.md", "2026-11-05T09:00", "", "older #work"),
        |st| st.timeouts.save = Duration::ZERO,
    );
    let (tx, rx) = mpsc::channel::<Delivery>();
    let tx = Mutex::new(tx);
    r.b.set_hop(move |d| {
        let _ = tx.lock().unwrap().send(d);
    });
    on(&r, Page::Tag("work".into()));
    let before = note_files(&root);
    click_add(&r);
    typed(&r, "one\n");
    let hold = r.st.io.hold();
    r.b.tick(1300);
    crate::service::poll_stalled();
    let stalled = ("Notes folder isn't responding · text kept here".to_string(), true);
    assert_eq!(status(&r), stalled);
    assert_eq!(phase(&r), Some(Phase::Saving));
    r.b.set_clock(Some(2000));
    typed(&r, " two");
    for t in [2300, 4500, 60_000] {
        r.b.tick(t);
        assert_eq!(phase(&r), Some(Phase::Saving), "no second creation at {t}");
        assert_eq!(status(&r), stalled, "at {t}");
    }
    key(&r, &[], K::Escape);
    assert!(r.b.editing(), "Esc waits while it may still land");
    drop(hold);
    let d = rx.recv_timeout(WAIT).expect("the creation lands");
    d(&r.b);
    let new = new_notes(&root, &before);
    assert_eq!(new.len(), 1, "one note: {new:?}");
    assert_eq!(status(&r), (String::new(), false));
    r.release();
    settle(&r);
    assert_eq!(r.b.model().editing_index(), Some(row_of_note(&r, &new[0])));
    // The text typed meanwhile is saved at once, an edit of that note; once it lands, Esc is done.
    let d = rx.recv_timeout(WAIT).expect("the edit lands");
    d(&r.b);
    assert_eq!(new_notes(&root, &before), new, "still one note");
    assert_eq!(body(&root, &new[0]), "one\n two\n\n#work");
    assert!(!r.b.editing());
}

/// A creation that fails shows the blocked line and keeps the text; no tick tries it again (the notes folder back
/// meanwhile). The next keystroke takes the line down, and its debounce is the second attempt. Unix only: Windows won't
/// rename a folder with the index open in it.
#[cfg(unix)]
#[test]
fn a_failed_create_keeps_the_text_and_never_retries_by_itself() {
    let (d, root, r) = edit_rig(|root| note_fm(root, "w.md", "2026-11-05T09:00", "", "older #work"));
    on(&r, Page::Tag("work".into()));
    let before = note_files(&root);
    click_add(&r);
    typed(&r, "hello\n");
    let away = d.path().join("away");
    std::fs::rename(&root, &away).unwrap();
    r.b.tick(1300);
    std::fs::rename(&away, &root).unwrap();
    assert_eq!(status(&r), (BLOCKED.to_string(), true));
    assert!(matches!(phase(&r), Some(Phase::Blocked(_))));
    assert_eq!(r.b.column().joined(), "hello\n\n\n#work");
    for t in [1600, 5000, 60_000] {
        r.b.tick(t);
        assert!(new_notes(&root, &before).is_empty(), "no attempt at {t}");
    }
    assert_eq!(status(&r).0, BLOCKED);
    r.b.set_clock(Some(61_000));
    typed(&r, "x");
    assert_eq!(status(&r), (String::new(), false));
    r.b.tick(61_299);
    assert!(new_notes(&root, &before).is_empty());
    r.b.tick(61_300);
    let new = new_notes(&root, &before);
    assert_eq!(new.len(), 1, "{new:?}");
    assert_eq!(body(&root, &new[0]), "hello\nx\n\n#work");
}

/// A note written with its prefill taken out (the tag deleted) doesn't belong to the page: it is kept faint in the
/// editor's place, the editor on it, until the next page: just before the add row (`hold_left`), under the Ghost.
#[test]
fn a_note_written_off_the_page_is_held_faint_where_it_was_written() {
    let (_d, root, r) = edit_rig(|root| note_fm(root, "w.md", "2026-11-05T09:00", "", "older #work"));
    on(&r, Page::Tag("work".into()));
    assert_eq!(add_row(&r), 1, "the add row under the Ghost");
    let before = note_files(&root);
    click_add(&r);
    typed(&r, "hello\n");
    for _ in 0.."\n\n#work".len() {
        key(&r, &[], K::Delete);
    }
    assert_eq!(r.b.column().joined(), "hello\n");
    r.b.tick(1300);
    let new = new_notes(&root, &before);
    assert_eq!(new.len(), 1, "{new:?}");
    r.release();
    settle(&r);
    let (at, w) = (row_of_note(&r, &new[0]), row_of_note(&r, "w.md"));
    let m = r.b.model();
    let kinds: Vec<RowKind> = m.rows().iter().map(|x| x.kind).collect();
    assert_eq!(kinds, [RowKind::Ghost, RowKind::Block, RowKind::AddRow, RowKind::DayHead, RowKind::Block]);
    assert_eq!((at, m.rows()[at].left), (1, true), "in the editor's place, faint");
    assert!(!m.rows()[at].pinned && !m.rows()[at].pinnable, "not a pin");
    assert_eq!(m.rows()[3].title, "Thu, Nov 5");
    assert_eq!(w, 4);
    assert_eq!(m.editing_index(), Some(at), "the editor on it");
}

/// Picking the add row while another block has typing not saved yet saves that block first, then opens the add row;
/// when that block can't be saved (its conflict bar is up), nothing changes.
#[test]
fn picking_the_add_row_saves_the_block_being_edited_first() {
    let (_d, root, r) = edit_rig(|root| note_fm(root, "w.md", "2026-11-05T09:00", "", "older #work"));
    on(&r, Page::Tag("work".into()));
    enter(&r, "w.md");
    typed(&r, " more");
    click_add(&r);
    assert_eq!(body(&root, "w.md"), "older #work more", "saved before its debounce");
    assert_eq!(r.b.model().editing_index(), Some(add_row(&r)));
    assert!(matches!(r.b.session().as_ref().map(|s| s.target().clone()), Some(Target::New { .. })));
    r.release();
    key(&r, &[], K::Escape);
    // Can't be saved: the add row doesn't open.
    enter(&r, "w.md");
    typed(&r, " again");
    std::fs::write(root.join("w.md"), "---\ncreated: 2026-11-05T09:00:00+01:00\n---\nolder #work, theirs").unwrap();
    r.b.tick(1300);
    assert!(r.win.get_edit_conflict());
    let id = r.b.model().rows()[row_of_note(&r, "w.md")].key.clone();
    click_add(&r);
    assert_eq!(r.b.session().as_ref().map(|s| s.key().to_string()), Some(id));
    assert_eq!(r.b.model().editing_index(), Some(row_of_note(&r, "w.md")));
    assert!(r.win.get_edit_conflict());
    assert_eq!(r.b.column().joined(), "older #work more again");
}

/// A note asked for (`open_note`: a link, a jump pick) whose answer comes after a note began to be written in the add
/// row is dropped: the writing goes on, on the page.
#[test]
fn a_note_asked_for_before_the_add_row_opened_is_dropped() {
    let (_d, root, r) = edit_rig(|root| {
        note_fm(root, "w.md", "2026-11-05T09:00", "", "older #work");
        note_fm(root, "c.md", "2026-11-03T09:00", "", "elsewhere");
    });
    on(&r, Page::Tag("work".into()));
    let before = note_files(&root);
    r.b.open_note(Path::new("c.md"));
    click_add(&r);
    typed(&r, "x");
    r.release();
    assert_eq!(r.b.current(), Page::Tag("work".into()));
    assert!(r.b.editing() && r.b.column().active());
    assert_eq!(r.b.model().editing_index(), Some(add_row(&r)));
    assert_eq!(note_files(&root), before, "nothing created");
}

/// P39: the first run's "Write a note here" button is the add: the column opens in the empty state's place (there is no
/// add row), and leaving it untouched writes nothing. The toolbar's "New note" still asks for the capture panel.
#[test]
fn the_first_runs_button_writes_a_note_here() {
    let (_d, root, r) = edit_rig(|_| {});
    assert_eq!(r.b.model().rows().iter().map(|x| x.kind).collect::<Vec<_>>(), [RowKind::Empty]);
    assert_eq!(r.b.model().rows()[0].meta, ADD_HERE);
    element(&r, ADD_HERE).invoke_accessible_default_action();
    settle(&r);
    assert!(r.b.editing() && r.b.column().active());
    assert_eq!((r.b.model().editing_index(), r.win.get_edit_row()), (Some(0), 0));
    assert_eq!(r.b.column().joined(), "");
    assert!(r.win.get_column_has_keyboard());
    assert!(r.inputs.borrow().is_empty(), "not the capture panel");
    let (_, h) = r.b.geometry()[0].expect("laid out");
    assert_eq!(h, r.win.get_edit_height(), "the empty state's row is only the editor's spacer");
    key(&r, &[], K::Escape);
    assert!(!r.b.editing());
    assert!(note_files(&root).is_empty());
    r.win.invoke_new_note();
    assert_eq!(*r.inputs.borrow(), [Input::TrayNewNote]);
}

/// A note arriving on Today while the first run's note is being written (the capture panel, Obsidian, sync) leaves the
/// editor where it is, with its text, over the empty state's row.
#[test]
fn the_first_runs_editor_keeps_its_row_when_a_note_arrives() {
    let (_d, root, r) = edit_rig(|_| {});
    element(&r, ADD_HERE).invoke_accessible_default_action();
    settle(&r);
    typed(&r, "draft");
    today_note(&root, "panel.md", "09:00", "from the panel");
    crate::service::index_saved(&r.st, Path::new("panel.md"));
    r.b.notes_changed();
    r.release();
    settle(&r);
    assert_eq!(r.blocks(), ["from the panel"]);
    let at = r.b.model().editing_index().expect("the editor keeps its row");
    assert_eq!(r.b.model().rows()[at].kind, RowKind::Empty);
    assert_eq!(r.win.get_edit_row(), at as i32);
    assert!(r.win.get_editor_shown() && r.win.get_column_has_keyboard());
    assert_eq!(r.b.column().joined(), "draft");
    assert!(r.b.model().rows().iter().all(|x| x.kind != RowKind::AddRow), "no second add row beside it");
    assert!(r.b.model().rows().iter().all(|x| x.kind != RowKind::Ghost), "nor a Ghost");
    // Left, the row goes; the page has its Ghost and its add row.
    key(&r, &[], K::Escape);
    let kinds: Vec<RowKind> = r.b.model().rows().iter().map(|x| x.kind).collect();
    assert_eq!(kinds, [RowKind::Ghost, RowKind::AddRow, RowKind::Block]);
}

/// The add row sizes to its words, and it and the rows after it tile the stream: each starts where the one above it
/// ends, drawn where it reports itself. Writing in it, the editor sits over its spacer and the rows below follow it.
#[test]
fn the_add_row_and_the_rows_after_it_tile_without_overlap() {
    let prose = (0..60).map(|i| format!("word{i}")).collect::<Vec<_>>().join(" ");
    let (_d, _root, r) = edit_rig(|root| {
        note_fm(root, "a.md", "2026-11-05T09:00", "", &format!("{prose} #work"));
        note_fm(root, "b.md", "2026-11-05T10:00", "", "short #work");
    });
    r.win.window().set_size(slint::LogicalSize::new(1040.0, 720.0));
    on(&r, Page::Tag("work".into()));
    let tiles = |r: &Rig| {
        settle(r);
        let rows: Vec<ElementHandle> = ElementHandle::find_by_element_type_name(&r.win, "PageRow").collect();
        let geo: Vec<(f32, f32)> = r.b.geometry().into_iter().map(|g| g.expect("laid out")).collect();
        assert_eq!(rows.len(), geo.len());
        let top = rows[0].absolute_position().y - geo[0].0;
        for i in add_row(r)..geo.len() {
            assert!((rows[i].absolute_position().y - top - geo[i].0).abs() < 0.01, "row {i} drawn where it says: {geo:?}");
            assert!((rows[i].size().height - geo[i].1).abs() < 0.01, "row {i} as tall as it says");
            if let Some(next) = geo.get(i + 1) {
                assert!((geo[i].0 + geo[i].1 - next.0).abs() < 0.01, "row {} starts where {i} ends: {geo:?}", i + 1);
            }
        }
        (rows, geo)
    };
    let (rows, geo) = tiles(&r);
    let add = add_row(&r);
    let words = ElementHandle::find_by_accessible_label(&r.win, ADD_HERE)
        .find(|e| e.type_name().as_deref() == Some("LinkText"))
        .expect("the add row's words");
    let (p, s) = (words.absolute_position(), words.size());
    let (rp, rs) = (rows[add].absolute_position(), rows[add].size());
    assert!(s.height > 0.0 && p.y >= rp.y && p.y + s.height <= rp.y + rs.height, "its row holds its words: {p:?} {s:?} in {rp:?} {rs:?}");
    assert!(geo[add].1 < 60.0, "a line tall: {}", geo[add].1);
    // Writing in it.
    click_add(&r);
    let (rows, geo) = tiles(&r);
    let editor = ElementHandle::find_by_element_id(&r.win, "BrowsePage::editor").next().expect("the editor");
    assert_eq!(editor.absolute_position().y, rows[add].absolute_position().y, "the editor over its spacer");
    assert_eq!(editor.size().height, geo[add].1, "the spacer is the editor's height");
}

// ---- pinned notes and "Write about this page"

/// The Ghost row on the page.
fn ghost_row(r: &Rig) -> usize {
    r.b.model().rows().iter().position(|x| x.kind == RowKind::Ghost).expect("a Ghost row")
}

/// Selects the note `rel`, as a click does.
pub(super) fn select_note(r: &Rig, rel: &str) {
    let key = r.b.model().rows()[row_of_note(r, rel)].key.clone();
    r.b.select(Some(&key));
    settle(r);
}

/// The file at `rel` in `root`: its bytes and its modified time.
fn snapshot(root: &Path, rel: &str) -> (Vec<u8>, std::time::SystemTime) {
    let p = root.join(rel);
    (std::fs::read(&p).unwrap(), std::fs::metadata(&p).unwrap().modified().unwrap())
}

/// Front matter tagging a note `work`, with a fresh id.
fn work_fm() -> String {
    format!("id: {}\ntags:\n  - work\n", ulid::Ulid::new())
}

/// "Write about this page" (the Ghost, first on a Day page without pins; ↓ and Enter) opens the column in its place
/// with no prefill, on a note to be pinned to the page. The note is dated today, carries the pin in its front matter, and
/// once made is the page's pinned block, the editor on it; the Ghost goes.
#[test]
fn writing_about_a_page_creates_a_note_dated_today_pinned_here() {
    let (_d, root, r) = edit_rig(|root| note_fm(root, "a.md", "2026-11-05T09:00", "", "on the fifth"));
    on(&r, Page::Day(nov(5)));
    let ghost = ghost_row(&r);
    assert_eq!((ghost, r.b.model().rows()[ghost].title.as_str()), (0, WRITE_ABOUT));
    let before = note_files(&root);
    key(&r, &[], K::DownArrow);
    assert_eq!(r.b.model().sel_index(), Some(ghost));
    key(&r, &[], K::Return);
    assert!(r.b.editing() && r.b.column().active() && r.win.get_column_mode());
    assert_eq!((r.b.model().editing_index(), r.win.get_edit_row()), (Some(ghost), ghost as i32), "in its place");
    assert!(r.win.get_editor_shown() && r.win.get_column_has_keyboard());
    assert_eq!(r.b.column().joined(), "", "no prefill");
    match r.b.session().as_ref().map(|s| s.target().clone()) {
        Some(Target::New { prefill, pins }) => {
            assert_eq!((prefill.as_str(), pins), ("", vec!["notrino://day/2026-11-05".to_string()]));
        }
        other => panic!("{other:?}"),
    }
    typed(&r, "about the fifth\n");
    r.b.tick(1300);
    let new = new_notes(&root, &before);
    assert_eq!(new.len(), 1, "{new:?}");
    assert_eq!(folder(&new[0]), todays_folder(), "dated today");
    let (fm, text) = on_disk(&root, &new[0]);
    assert!(fm.iter().any(|l| l == "notrino_pins: [notrino://day/2026-11-05]"), "{fm:?}");
    assert_eq!(text, "about the fifth\n");
    r.release();
    settle(&r);
    let at = row_of_note(&r, &new[0]);
    let m = r.b.model();
    assert_eq!((at, m.rows()[at].pinned), (0, true), "the page's pinned block");
    assert!(m.rows().iter().all(|x| x.kind != RowKind::Ghost), "the Ghost goes");
    assert_eq!((m.editing_index(), r.win.get_edit_row()), (Some(at), at as i32), "the editor follows it");
    assert_eq!(r.b.session().as_ref().map(|s| s.key().to_string()), Some(m.rows()[at].key.clone()));
    drop(m);
    assert!(row_of_note(&r, "a.md") > at, "the day's own note stays in its stream");
}

/// A note written about a page (the Ghost) that couldn't be created is kept, at a quit, as a draft that links to the
/// page (a draft keeps no pin): the note restored from it shows there, under "Linked here". A Day page's link is named
/// by its date, as the add row's prefill is; another page's by its title. Unix only (the folder renamed away).
#[cfg(unix)]
#[test]
fn a_failed_note_about_a_page_is_kept_as_a_draft_that_links_to_it() {
    let pages = [
        (Page::Day(nov(5)), "[Nov 5, 2026](notrino://day/2026-11-05)"),
        (Page::Tag("work".into()), "[#work](notrino://tag/work)"),
    ];
    for (page, link) in pages {
        let (d, root, r) = edit_rig(|root| note_fm(root, "a.md", "2026-11-05T09:00", "tags:\n  - work\n", "on the fifth"));
        on(&r, page.clone());
        r.win.invoke_row_clicked(ghost_row(&r) as i32, 1);
        settle(&r);
        typed(&r, "about it\n");
        let away = d.path().join("away");
        std::fs::rename(&root, &away).unwrap();
        r.b.tick(1300);
        std::fs::rename(&away, &root).unwrap();
        assert!(matches!(phase(&r), Some(Phase::Blocked(_))), "{page:?}");
        assert!(r.b.flush_for_exit());
        let drafts = r.st.drafts.list().unwrap();
        let kept: Vec<_> = drafts.iter().map(|x| (x.text.as_str(), x.mode, x.target.is_none())).collect();
        let text = format!("about it\n\n{link}");
        assert_eq!(kept, [(text.as_str(), notrino_core::drafts::DraftMode::New, true)], "{page:?}");
    }
}

/// The pin button on the selected block pins it to the page: the page loads again with it first, as its pinned block,
/// and not again in the stream; it stays selected, its button now the unpin. Only its file is written, and of that only
/// the front matter, which gains the pin.
#[test]
fn pinning_a_block_moves_it_to_the_top_and_touches_only_that_file() {
    let (_d, root, r) = edit_rig(|root| {
        note_fm(root, "a.md", "2026-11-06T09:00", &work_fm(), "first");
        note_fm(root, "b.md", "2026-11-05T09:00", &work_fm(), "second\n\nmore");
        note_fm(root, "c.md", "2026-11-04T09:00", &work_fm(), "third");
    });
    on(&r, Page::Tag("work".into()));
    let others = [snapshot(&root, "a.md"), snapshot(&root, "c.md")];
    let (fm, text) = on_disk(&root, "b.md");
    let meta = r.win.get_page_meta();
    select_note(&r, "b.md");
    assert_eq!(ElementHandle::find_by_accessible_label(&r.win, "Pin to this page").count(), 1, "the selected block's");
    element(&r, "Pin to this page").invoke_accessible_default_action();
    settle(&r);
    assert_eq!(r.asked(), [(Page::Tag("work".into()), Seek::Newest)], "the page loads again");
    r.release();
    settle(&r);
    let at = row_of_note(&r, "b.md");
    {
        let m = r.b.model();
        assert_eq!((at, m.rows()[at].pinned), (0, true), "first, pinned");
        assert_eq!(m.rows().iter().filter(|x| x.rel_path.as_deref() == Some(Path::new("b.md"))).count(), 1, "once");
        assert!(m.rows().iter().all(|x| x.kind != RowKind::Ghost));
        assert_eq!(m.sel_index(), Some(at), "still selected");
    }
    assert_eq!(r.win.get_page_meta(), meta, "the page's count is its query's");
    assert_eq!(ElementHandle::find_by_accessible_label(&r.win, "Unpin from this page").count(), 1);
    assert_eq!([snapshot(&root, "a.md"), snapshot(&root, "c.md")], others, "no other file written");
    let (fm_now, text_now) = on_disk(&root, "b.md");
    assert_eq!(text_now, text, "the body as it was");
    let added: Vec<&str> = fm_now.iter().filter(|l| !fm.contains(l)).map(String::as_str).collect();
    assert_eq!((added, fm_now.len()), (vec!["notrino_pins: [notrino://tag/work]"], fm.len() + 1), "{fm_now:?}");
}

/// The unpin button on a pinned block takes the pin out: the page loads again with it back in its stream, and the Ghost
/// first.
#[test]
fn unpinning_returns_it_to_the_stream() {
    let (_d, root, r) = edit_rig(|root| {
        note_fm(root, "a.md", "2026-11-06T09:00", &work_fm(), "first");
        let pinned = format!("{}notrino_pins: [notrino://tag/work]\n", work_fm());
        note_fm(root, "b.md", "2026-11-05T09:00", &pinned, "second");
    });
    on(&r, Page::Tag("work".into()));
    assert_eq!(row_of_note(&r, "b.md"), 0);
    let text = body(&root, "b.md");
    select_note(&r, "b.md");
    element(&r, "Unpin from this page").invoke_accessible_default_action();
    settle(&r);
    r.release();
    settle(&r);
    let (a, b) = (row_of_note(&r, "a.md"), row_of_note(&r, "b.md"));
    let m = r.b.model();
    assert_eq!(m.rows()[0].kind, RowKind::Ghost, "no pin: the Ghost is back");
    assert!(!m.rows()[b].pinned && b > a, "in the stream, after the newer note");
    assert_eq!(m.sel_index(), Some(b), "still selected");
    let (fm, text_now) = on_disk(&root, "b.md");
    assert!(fm.iter().any(|l| l == "notrino_pins: []"), "{fm:?}");
    assert_eq!(text_now, text);
}

/// A pin the notes folder refuses says so, red, and changes nothing: no file, no reload. Unix only: Windows won't
/// rename a folder with the index open in it.
#[cfg(unix)]
#[test]
fn a_failed_pin_says_so_and_changes_nothing() {
    let (d, root, r) = edit_rig(|root| {
        note_fm(root, "a.md", "2026-11-06T09:00", &work_fm(), "first");
        note_fm(root, "b.md", "2026-11-05T09:00", &work_fm(), "second");
    });
    on(&r, Page::Tag("work".into()));
    select_note(&r, "b.md");
    let was = std::fs::read(root.join("b.md")).unwrap();
    let away = d.path().join("away");
    std::fs::rename(&root, &away).unwrap();
    element(&r, "Pin to this page").invoke_accessible_default_action();
    std::fs::rename(&away, &root).unwrap();
    settle(&r);
    assert_eq!(status(&r), ("Notes folder isn't available · note not pinned".to_string(), true));
    assert!(r.asked().is_empty(), "no reload");
    assert_eq!(std::fs::read(root.join("b.md")).unwrap(), was);
    assert!(!r.b.model().rows()[row_of_note(&r, "b.md")].pinned);
    assert_eq!(r.b.model().rows()[0].kind, RowKind::Ghost);
}

/// A pin the notes folder doesn't answer in time says so once its limit is past (here at once, at the next poll), kept
/// through a reload nobody asked for; when it lands, the page loads again with the note pinned, and the line goes.
#[test]
fn a_stalled_pin_says_so_and_reloads_when_it_lands() {
    let (_d, _root, r) = edit_rig_with(
        |root| {
            note_fm(root, "a.md", "2026-11-06T09:00", &work_fm(), "first");
            note_fm(root, "b.md", "2026-11-05T09:00", &work_fm(), "second");
        },
        |st| st.timeouts.save = Duration::ZERO,
    );
    let (tx, rx) = mpsc::channel::<Delivery>();
    let tx = Mutex::new(tx);
    r.b.set_hop(move |d| {
        let _ = tx.lock().unwrap().send(d);
    });
    on(&r, Page::Tag("work".into()));
    select_note(&r, "b.md");
    let hold = r.st.io.hold();
    element(&r, "Pin to this page").invoke_accessible_default_action();
    crate::service::poll_stalled();
    let stalled = ("Notes folder isn't responding · note not pinned".to_string(), true);
    assert_eq!(status(&r), stalled);
    assert!(r.asked().is_empty());
    r.b.notes_changed();
    r.release();
    assert_eq!(status(&r), stalled, "kept through a reload nobody asked for");
    drop(hold);
    let d = rx.recv_timeout(WAIT).expect("the pin lands");
    d(&r.b);
    assert_eq!(r.asked(), [(Page::Tag("work".into()), Seek::Newest)]);
    r.release();
    settle(&r);
    assert_eq!(row_of_note(&r, "b.md"), 0);
    assert!(r.b.model().rows()[0].pinned);
    assert_eq!(status(&r), (String::new(), false), "its line goes");
}

/// M11: a pin that lands takes its own line down (a failed pin's), never another write's: a project's blocked line,
/// put up since, stays.
#[test]
fn a_landed_pin_takes_down_only_its_own_line() {
    let (_d, _root, r) = edit_rig(|root| {
        note_fm(root, "a.md", "2026-11-06T09:00", &work_fm(), "first");
        note_fm(root, "b.md", "2026-11-05T09:00", &work_fm(), "second");
    });
    on(&r, Page::Tag("work".into()));
    let refused = |op: Op| {
        let e = AppError::new(op, crate::error::Cause::Unavailable);
        let line = (e.message(), true);
        r.b.settle(op, super::super::page::Changes::Notes, Err::<crate::service::Sent<()>, _>(e), |_, ()| {});
        assert_eq!(status(&r), line);
        line
    };
    let pin = |rel: &str| {
        select_note(&r, rel);
        r.win.invoke_pin_toggled(row_of_note(&r, rel) as i32);
        settle(&r);
        r.release();
        settle(&r);
        assert!(r.b.model().rows()[row_of_note(&r, rel)].pinned, "{rel} pinned");
    };
    refused(Op::PinNote);
    pin("b.md");
    assert_eq!(status(&r), (String::new(), false), "a failed pin's line goes when a pin lands");
    let project = refused(Op::SaveProject);
    pin("a.md");
    assert_eq!(status(&r), project, "a project's line stays");
}

/// Pinning while a block is being edited finishes the edit first: its typing is saved, then the pin goes. When the edit
/// can't be finished (its conflict bar is up), nothing is pinned and the edit stays.
#[test]
fn pinning_saves_the_block_being_edited_first() {
    let (_d, root, r) = edit_rig(|root| {
        note_fm(root, "a.md", "2026-11-06T09:00", &work_fm(), "alpha");
        note_fm(root, "b.md", "2026-11-05T09:00", &work_fm(), "beta");
        note_fm(root, "c.md", "2026-11-04T09:00", &work_fm(), "gamma");
    });
    on(&r, Page::Tag("work".into()));
    enter(&r, "a.md");
    typed(&r, " more");
    r.win.invoke_pin_toggled(row_of_note(&r, "b.md") as i32);
    settle(&r);
    assert_eq!(body(&root, "a.md"), "alpha more", "saved first");
    assert!(!r.b.editing() && !r.b.column().active());
    r.release();
    settle(&r);
    assert_eq!(row_of_note(&r, "b.md"), 0);
    assert!(r.b.model().rows()[0].pinned);
    // Can't be finished: nothing is pinned.
    enter(&r, "a.md");
    typed(&r, " again");
    let fm = on_disk(&root, "a.md").0.join("\n");
    std::fs::write(root.join("a.md"), format!("{fm}\nalpha more, theirs")).unwrap();
    r.b.tick(1300);
    assert!(r.win.get_edit_conflict());
    let was = std::fs::read(root.join("c.md")).unwrap();
    r.win.invoke_pin_toggled(row_of_note(&r, "c.md") as i32);
    settle(&r);
    assert!(r.asked().is_empty(), "no reload");
    assert_eq!(std::fs::read(root.join("c.md")).unwrap(), was, "not pinned");
    assert!(r.b.editing() && r.win.get_edit_conflict());
    assert_eq!(r.b.column().joined(), "alpha more again");
}

/// The page's rows and their places, laid out: from row `first` on, each is drawn where it reports itself, as tall as
/// it says, and starts where the one above ends.
fn tiled(r: &Rig, first: usize) -> (Vec<ElementHandle>, Vec<(f32, f32)>) {
    settle(r);
    let rows: Vec<ElementHandle> = ElementHandle::find_by_element_type_name(&r.win, "PageRow").collect();
    let geo: Vec<(f32, f32)> = r.b.geometry().into_iter().map(|g| g.expect("laid out")).collect();
    assert_eq!(rows.len(), geo.len());
    let top = rows[0].absolute_position().y - geo[0].0;
    for i in first..geo.len() {
        assert!((rows[i].absolute_position().y - top - geo[i].0).abs() < 0.01, "row {i} drawn where it says: {geo:?}");
        assert!((rows[i].size().height - geo[i].1).abs() < 0.01, "row {i} as tall as it says: {geo:?}");
        if let Some(next) = geo.get(i + 1) {
            assert!((geo[i].0 + geo[i].1 - next.0).abs() < 0.01, "row {} starts where {i} ends: {geo:?}", i + 1);
        }
    }
    (rows, geo)
}

/// `e` is inside row `row`.
fn inside(e: &ElementHandle, row: &ElementHandle) -> bool {
    let (p, s, rp, rs) = (e.absolute_position(), e.size(), row.absolute_position(), row.size());
    s.height > 0.0 && p.y >= rp.y && p.y + s.height <= rp.y + rs.height
}

/// The pinned blocks (one cut, with "Show N more lines"; selected, with its pin button and ⋯, which take no room, and
/// its `+ tag` pill on a line of its own, the note having no pills), the Ghost and the add row size to their content:
/// with the rows after them they tile the stream, from the first row on.
#[test]
fn the_pinned_rows_the_ghost_and_the_add_row_tile_without_overlap() {
    let prose = (0..60).map(|i| format!("word{i}")).collect::<Vec<_>>().join(" ");
    let long = (0..12).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n\n");
    let pin = "notrino_pins: [notrino://tag/work]\n";
    let (_d, _root, r) = edit_rig(|root| {
        note_fm(root, "p.md", "2026-11-02T09:00", pin, &format!("{prose}\n\n{long}"));
        note_fm(root, "q.md", "2026-11-03T09:00", pin, "a short pin");
        note_fm(root, "a.md", "2026-11-05T09:00", "tags:\n  - work\n", &prose);
        note_fm(root, "b.md", "2026-11-05T10:00", "tags:\n  - work\n", "short");
    });
    r.win.window().set_size(slint::LogicalSize::new(1040.0, 720.0));
    on(&r, Page::Tag("work".into()));
    let kinds: Vec<RowKind> = r.b.model().rows().iter().map(|x| x.kind).collect();
    use RowKind::{AddRow, Block, DayHead, Ghost};
    assert_eq!(kinds, [Block, Block, AddRow, DayHead, Block, Block]);
    assert!(r.b.model().rows()[0].hidden_lines > 0, "cut");
    let (_, before) = tiled(&r, 0);
    select_note(&r, "p.md");
    let (rows, geo) = tiled(&r, 0);
    let button = element(&r, "Unpin from this page");
    assert!(inside(&button, &rows[0]), "the pin button in its block");
    assert!(inside(&element(&r, "Note actions"), &rows[0]), "⋯ in its block");
    // A pill's line: 22 px, and the block's 4 px between lines.
    let grown = geo[0].1 - before[0].1;
    assert!((grown - 26.0).abs() < 0.01, "only `+ tag`'s line: {} then {}", before[0].1, geo[0].1);
    // A page without pins: the Ghost, then the add row.
    on(&r, Page::Day(nov(5)));
    let kinds: Vec<RowKind> = r.b.model().rows().iter().map(|x| x.kind).collect();
    assert_eq!(kinds, [Ghost, AddRow, Block, Block]);
    let (rows, geo) = tiled(&r, 0);
    let words = ElementHandle::find_by_accessible_label(&r.win, WRITE_ABOUT)
        .find(|e| e.type_name().as_deref() == Some("LinkText"))
        .expect("the Ghost's words");
    assert!(inside(&words, &rows[0]), "its row holds its words");
    assert!(geo[0].1 < 60.0, "a line tall: {}", geo[0].1);
}

/// V1: the rows of every kind tile the stream in Rows density, each starting where the one above ends: a Tag page
/// across two months (the Ghost, the add row, month and day heads, dense rows), Today with nothing on it (the Ghost,
/// "Nothing on Nov 18", the add row, "Recent days" and its days), and a preview (its banner, month and day heads).
#[test]
fn rows_of_every_kind_tile_the_stream_in_rows_density() {
    let terminal = "app_context: {app: Terminal, bundle: com.apple.Terminal, window: \"dotfiles\"}\n";
    let (_d, _root, r) = edit_rig(|root| {
        note_fm(root, "o.md", "2026-10-20T09:00", "tags:\n  - work\n", "in October");
        note_fm(root, "n.md", "2026-11-16T09:00", "tags:\n  - work\n", "in November\n\nand more");
        note_fm(root, "y.md", "2026-11-17T09:00", "", "yesterday");
        for i in 0..5 {
            let at = if i < 2 { format!("2026-10-1{i}T09:00") } else { format!("2026-11-0{i}T09:00") };
            note_fm(root, &format!("t{i}.md"), &at, terminal, &format!("dotfiles {i}"));
        }
    });
    r.win.window().set_size(slint::LogicalSize::new(1040.0, 720.0));
    r.win.invoke_density_toggled();
    assert!(r.win.get_rows_density());
    use RowKind::{AddRow, Banner, DayHead, Dense, Digest, Empty, Ghost, Month, Section};
    let pages = [
        (Page::Tag("work".into()), vec![Ghost, AddRow, Month, DayHead, Dense, Month, DayHead, Dense]),
        (Page::Today, vec![Ghost, Empty, AddRow, Section, Digest, Digest]),
        (Page::Suggested("dotfiles".into()), vec![Banner, Month, DayHead, Dense, DayHead, Dense, DayHead, Dense, Month]),
    ];
    for (page, want) in pages {
        on(&r, page.clone());
        let kinds: Vec<RowKind> = r.b.model().rows().iter().map(|x| x.kind).collect();
        assert_eq!(kinds[..want.len()], want[..], "{page:?}: {kinds:?}");
        tiled(&r, 0);
    }
}

/// The pins aren't one of the stream's days: the heat map outlines the day of the stream's first block under them.
#[test]
fn the_heat_map_outlines_the_streams_first_day_under_the_pins() {
    let (_d, _root, r) = edit_rig(|root| {
        note_fm(root, "p.md", "2026-11-02T09:00", "notrino_pins: [notrino://tag/work]\n", "pinned");
        note_fm(root, "a.md", "2026-11-12T09:00", "tags:\n  - work\n", "a");
    });
    on(&r, Page::Tag("work".into()));
    assert!(r.b.model().rows()[0].pinned);
    assert!(heat(&r, 12).in_view && !heat(&r, 2).in_view);
}

/// A pinned note edits like any block: the column shows the whole note, not its cut; saved, it stays the page's pinned
/// block, the editor on it, its pin kept.
#[test]
fn a_pinned_note_edits_whole_and_stays_pinned() {
    let text = (0..12).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n\n");
    let (_d, root, r) = edit_rig(|root| {
        note_fm(root, "p.md", "2026-11-02T09:00", "notrino_pins: [notrino://tag/work]\n", &text);
        note_fm(root, "a.md", "2026-11-12T09:00", "tags:\n  - work\n", "a");
    });
    on(&r, Page::Tag("work".into()));
    assert_eq!((r.b.model().rows()[0].items.len(), r.b.model().rows()[0].hidden_lines), (8, 4));
    enter(&r, "p.md");
    assert_eq!(r.b.column().joined(), text, "the whole note");
    typed(&r, " more");
    r.b.tick(1300);
    assert_eq!(body(&root, "p.md"), format!("{text} more"));
    assert!(on_disk(&root, "p.md").0.iter().any(|l| l == "notrino_pins: [notrino://tag/work]"), "its pin kept");
    r.release();
    settle(&r);
    let at = row_of_note(&r, "p.md");
    assert_eq!((at, r.b.model().rows()[at].pinned), (0, true));
    assert_eq!(r.b.model().editing_index(), Some(at));
}
