//! Editing a block where it sits: the note column in the block's place, autosaved and conflict-safe. The window shows
//! (its runs take the keyboard and the keys), the clock is fixed (`set_clock`, `tick`), and the loader's replies wait
//! for `release`, as in the other `BrowseCtl` tests.
use std::time::{Duration, Instant};

use super::*;
use crate::attach::ATTACHING;
use crate::browse::edit::{Phase, Target};
use crate::panel::column_ctl::Landing;
use notrino_core::links::slash_path;
use notrino_core::store::PictureSource;
use crate::service::READ_ONLY_BLOCK;

/// A picture beside the notes (`png`).
const PIC: &str = "![s](n.assets/s.png)";
/// A larger one, for resizing and moving.
const BIG: &str = "![s](n.assets/big.png)";

/// Only a guard against a hang.
pub(super) const WAIT: Duration = Duration::from_secs(60);

/// The notes `prep` writes in `vault/` (`vault_rig`: its writes, and opening a note, wait up to a minute), the window
/// shown on Today (Nov 18, 2026), the keyboard on the page, the clock at 1000 ms.
pub(super) fn edit_rig(prep: impl FnOnce(&Path)) -> (tempfile::TempDir, PathBuf, Rig) {
    edit_rig_with(prep, |_| {})
}

/// `edit_rig`, the app's state as `f` leaves it.
pub(super) fn edit_rig_with(prep: impl FnOnce(&Path), f: impl FnOnce(&mut AppState)) -> (tempfile::TempDir, PathBuf, Rig) {
    let (d, root, r) = vault_rig(prep, |st| {
        st.timeouts.draft = WAIT;
        f(st);
    });
    r.win.show().unwrap();
    r.b.set_clock(Some(1000));
    r.b.opened();
    r.release();
    r.win.invoke_focus_root();
    settle(&r);
    (d, root, r)
}

/// Writes the note `rel` in `root`, created on Nov 18, 2026 at `hm` (`09:00`), its body `body`.
pub(super) fn today_note(root: &Path, rel: &str, hm: &str, body: &str) {
    note_fm(root, rel, &format!("2026-11-18T{hm}"), "", body);
}

/// Writes a PNG of `w` × `h` at `rel` in `root`.
fn png(root: &Path, rel: &str, w: u32, h: u32) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, crate::thumbs::test_png(w, h)).unwrap();
}

/// Lays the window out and runs what runs between events: the rows report their places, a run takes the keyboard (and
/// what that starts for the next turn runs too).
pub(super) fn settle(r: &Rig) {
    for _ in 0..2 {
        let _ = ElementHandle::find_by_accessible_label(&r.win, "x").count();
        let _ = r.win.get_edit_height();
        i_slint_backend_testing::mock_elapsed_time(Duration::ZERO);
    }
}

/// Selects the note `rel` and edits it, as Enter does. Its read lands at once on a test rig's inline worker; on a
/// worker of its own (`worker_rig`), through the hop (`Rig::deliver`).
pub(super) fn enter(r: &Rig, rel: &str) {
    let key = r.b.model().rows()[row_of_note(r, rel)].key.clone();
    r.b.select(Some(&key));
    r.b.edit_selected();
    if !r.b.editing() {
        r.deliver();
    }
    settle(r);
}

/// The column's rows: kind (0 a run, 1 a picture) and text.
fn pieces(r: &Rig) -> Vec<(i32, String)> {
    r.win.get_pieces().iter().map(|p| (p.kind, p.text.to_string())).collect()
}

/// Types `text` where the keyboard is.
pub(super) fn typed(r: &Rig, text: &str) {
    type_in(r, text);
    settle(r);
}

/// Presses `key` with `mods`, then lets the window settle.
pub(super) fn key(r: &Rig, mods: &[K], k: impl Into<slint::SharedString>) {
    press(r, mods, k);
    settle(r);
}

/// The note `rel` on disk: its front matter's lines, and its body.
pub(super) fn on_disk(root: &Path, rel: &str) -> (Vec<String>, String) {
    let text = std::fs::read_to_string(root.join(rel)).unwrap();
    let mut at = 0;
    for (i, line) in text.split_inclusive('\n').enumerate() {
        at += line.len();
        if i > 0 && line.trim_end_matches(['\r', '\n']) == "---" {
            let fm = text[..at].lines().map(String::from).collect();
            return (fm, text[at..].to_string());
        }
    }
    (Vec::new(), text)
}

/// The body of the note `rel` on disk.
pub(super) fn body(root: &Path, rel: &str) -> String {
    on_disk(root, rel).1
}

/// `a` and `b` are the same length, but for float error.
fn near(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.01
}

/// The rows the loader was asked for (`Request::Row`) and hasn't answered: each one's path and whether it is on the
/// page; and how many pages it was asked for.
fn asked_rows(r: &Rig) -> (Vec<(PathBuf, bool)>, usize) {
    let held = r.held.borrow();
    let rows = held
        .iter()
        .filter_map(|x| match x {
            Reply::Row { rel, on_page, .. } => Some((rel.clone(), *on_page)),
            _ => None,
        })
        .collect();
    (rows, held.iter().filter(|x| matches!(x, Reply::Page { .. })).count())
}

/// The first line of row `i` on the page.
fn first_line(r: &Rig, i: usize) -> String {
    match r.b.model().rows()[i].items.first() {
        Some(Item::Line(l)) => l.text.clone(),
        other => format!("{other:?}"),
    }
}

/// The session's phase.
pub(super) fn phase(r: &Rig) -> Option<Phase> {
    r.b.session().as_ref().map(|s| s.phase().clone())
}

/// Enter (or the selected block's double click) opens it as a column of its runs and pictures, the whole note, the
/// keyboard at its end; its row is the editor's place.
#[test]
fn enter_opens_the_selected_block_as_a_column() {
    let text = format!("a\n{PIC}\nb");
    let (_d, _root, r) = edit_rig(|root| {
        today_note(root, "n.md", "09:00", &text);
        png(root, "n.assets/s.png", 40, 20);
    });
    let i = row_of_note(&r, "n.md");
    key(&r, &[], K::DownArrow);
    assert_eq!(r.b.model().selected().map(|x| x.kind), Some(RowKind::Ghost), "the Ghost first");
    key(&r, &[], K::DownArrow);
    assert_eq!(r.b.model().selected().map(|x| x.kind), Some(RowKind::AddRow), "then the add row");
    key(&r, &[], K::DownArrow);
    assert_eq!(r.b.model().sel_index(), Some(i));
    key(&r, &[], K::Return);
    assert!(r.b.editing() && r.b.column().active());
    assert!(r.win.get_column_mode());
    assert_eq!((r.win.get_edit_row(), r.b.model().editing_index()), (i as i32, Some(i)));
    assert_eq!(r.b.column().joined(), text);
    assert_eq!(pieces(&r).iter().map(|p| p.0).collect::<Vec<_>>(), [0, 1, 0]);
    assert_eq!(r.b.column().keyboard(&r.win), Some((2, 1, 1)), "at the end");
    assert!(r.win.get_column_has_keyboard());
    assert!(!r.win.get_read_only());
    assert_eq!(phase(&r), Some(Phase::Idle));
    // Enter again types in the run: the editor has the keys.
    key(&r, &[], K::Return);
    assert_eq!(r.b.column().joined(), format!("a\n{PIC}\nb\n"));
    assert_eq!(r.b.model().editing_index(), Some(i));
}

/// A note without pictures is one run, all of it: a block cut to thirty lines on the page edits with its forty.
#[test]
fn a_note_without_pictures_edits_as_one_run() {
    let text = (0..40).map(|n| format!("line {n}")).collect::<Vec<_>>().join("\n\n");
    let (_d, _root, r) = edit_rig(|root| today_note(root, "n.md", "09:00", &text));
    let i = row_of_note(&r, "n.md");
    assert_eq!((r.b.model().rows()[i].items.len(), r.b.model().rows()[i].hidden_lines), (30, 10));
    enter(&r, "n.md");
    assert_eq!(pieces(&r), [(0, text.clone())]);
    assert_eq!(r.b.column().joined(), text);
}

/// Each of the twelve column callbacks, invoked through the browse window, does what it does in the panel; what changes
/// the text reaches the session (typed or not), and a picture opens through the loader.
#[test]
fn the_browse_window_forwards_every_column_callback() {
    let text = format!("{BIG}\na\nb");
    let (_d, root, r) = edit_rig(|root| {
        today_note(root, "n.md", "09:00", &text);
        png(root, "n.assets/big.png", 200, 100);
    });
    enter(&r, "n.md");
    let c = r.b.column();
    c.set_now(Instant::now());
    assert_eq!(pieces(&r), [(1, BIG.into()), (0, "a\nb".into())]);
    // column-key: ↑ on a run's first line selects the picture above it.
    r.win.invoke_focus_run(1, 0);
    settle(&r);
    let up = crate::ColumnKey { text: K::UpArrow.into(), first_line: true, ..Default::default() };
    assert!(r.win.invoke_column_key(up.clone()));
    settle(&r);
    assert_eq!(c.selected(), Some(0));
    // run-caret-moved: ↑ on the leading picture opens a line before it; another run taking the keyboard closes it.
    assert!(r.win.invoke_column_key(crate::ColumnKey { text: K::UpArrow.into(), picking: true, ..Default::default() }));
    settle(&r);
    assert_eq!(pieces(&r), [(0, String::new()), (1, BIG.into()), (0, "a\nb".into())]);
    r.win.invoke_focus_run(2, 1);
    settle(&r);
    assert_eq!(pieces(&r), [(1, BIG.into()), (0, "a\nb".into())], "left empty, it went");
    // column-typed: with the picture selected, what is typed starts a line after it, and the session hears of it.
    r.win.invoke_focus_run(1, 0);
    settle(&r);
    assert!(r.win.invoke_column_key(up));
    settle(&r);
    assert!(!r.b.session().as_ref().unwrap().due(&c.joined(), 10_000), "nothing edited yet");
    r.win.invoke_column_typed("z".into());
    settle(&r);
    assert_eq!(c.joined(), format!("{BIG}\nz\na\nb"));
    assert!(r.b.session().as_ref().unwrap().due(&c.joined(), 1300), "the session heard of it");
    // run-edited: typing in a run.
    r.win.invoke_focus_run(1, 5);
    settle(&r);
    typed(&r, "x");
    let xed = format!("{BIG}\nz\na\nbx");
    assert_eq!(c.joined(), xed);
    // run-focused: another run took the keyboard, so typing on here is an undo step of its own.
    r.win.invoke_run_focused(0);
    typed(&r, "y");
    assert_eq!(c.joined(), format!("{xed}y"));
    assert!(c.undo(&r.win));
    settle(&r);
    assert_eq!(c.joined(), xed, "the y alone");
    // picture-clicked: it opens full size, through the loader.
    r.win.invoke_picture_clicked(0, false);
    assert_eq!(*r.previews.borrow(), [root.join("n.assets/big.png")]);
    // picture-resizing and picture-resized: shown at the width it snaps to, then written in its line.
    assert_eq!(r.win.invoke_picture_resizing(0, 143.0), 140.0);
    r.win.invoke_picture_resized(0, 143.0);
    settle(&r);
    assert_eq!(c.joined(), "![s|140](n.assets/big.png)\nz\na\nbx");
    // picture-menu and picture-action: the menu is for its picture, and its choice acts on it.
    r.win.invoke_picture_action(crate::PictureAction::ResetSize);
    assert_eq!(c.joined(), "![s|140](n.assets/big.png)\nz\na\nbx", "no menu was opened: nothing to act on");
    r.win.invoke_picture_menu(0, 4.0, 4.0);
    r.win.invoke_picture_action(crate::PictureAction::ResetSize);
    settle(&r);
    assert_eq!(c.joined(), xed);
    // picture-drag and picture-dropped: dragged past the end, it shows a drop line there, and goes there when let go.
    assert!(r.win.invoke_picture_drag(0, 10_000.0) > 0.0, "a drop line");
    assert_eq!(c.joined(), xed, "nothing moves before the drop");
    r.win.invoke_picture_dropped(true);
    settle(&r);
    assert_eq!(c.joined(), format!("z\na\nbx\n{BIG}"));
}

/// The column a block is edited in opens its pictures in the viewer, as the page does; its menu's Open in Preview still
/// opens the file through the loader.
#[test]
fn the_inline_editors_column_opens_the_viewer_and_its_menu_still_opens_preview() {
    let text = format!("{BIG}\na\nb");
    let (_d, root, r) = edit_rig(|root| {
        today_note(root, "n.md", "09:00", &text);
        png(root, "n.assets/big.png", 200, 100);
    });
    let r = r.with_viewer();
    enter(&r, "n.md");
    let big = root.join("n.assets/big.png");
    r.win.invoke_picture_clicked(0, false);
    assert_eq!(*r.viewers.borrow(), [(vec![ViewPicture { path: big.clone(), label: "s".into() }], 0)]);
    assert!(r.previews.borrow().is_empty());
    r.win.invoke_picture_menu(0, 4.0, 4.0);
    r.win.invoke_picture_action(crate::PictureAction::OpenInPreview);
    assert_eq!(*r.previews.borrow(), [big]);
    assert_eq!(r.viewers.borrow().len(), 1, "no viewer");
}

/// The page loading again (a note arriving above) rebuilds the rows around the block being edited: the column, its
/// text and its undo are untouched, and the editor moves with its row.
#[test]
fn a_row_rebuild_keeps_the_column_its_text_and_its_undo() {
    let (_d, root, r) = edit_rig(|root| today_note(root, "n.md", "09:00", "first"));
    enter(&r, "n.md");
    r.b.column().set_now(Instant::now());
    typed(&r, " words");
    assert_eq!(r.b.column().joined(), "first words");
    let at = r.win.get_edit_row();
    today_note(&root, "m.md", "10:00", "newer");
    crate::service::index_saved(&r.st, Path::new("m.md"));
    r.b.notes_changed();
    r.release();
    settle(&r);
    assert_eq!(r.blocks(), ["newer", "first"], "the row being edited is as it was");
    assert_eq!(r.win.get_edit_row(), at + 1);
    assert!(r.win.get_column_mode());
    assert_eq!(pieces(&r), [(0, "first words".into())]);
    assert_eq!(r.b.column().joined(), "first words");
    assert!(r.b.column().undo(&r.win));
    assert_eq!(r.b.column().joined(), "first");
}

/// Typing autosaves once the column is quiet for the debounce: the file holds the text, and only that note's row is
/// read again (no page); it shows the new text.
#[test]
fn typing_autosaves_after_the_debounce_and_refreshes_only_that_row() {
    let (_d, root, r) = edit_rig(|root| {
        today_note(root, "m.md", "10:00", "other");
        today_note(root, "n.md", "09:00", "first");
    });
    enter(&r, "n.md");
    typed(&r, "!");
    r.b.tick(1299);
    assert_eq!(body(&root, "n.md"), "first");
    assert_eq!(asked_rows(&r), (vec![], 0));
    r.b.tick(1300);
    assert_eq!(body(&root, "n.md"), "first!");
    assert_eq!(asked_rows(&r), (vec![(PathBuf::from("n.md"), true)], 0), "one row, no page");
    assert_eq!(phase(&r), Some(Phase::Idle));
    r.release();
    let i = row_of_note(&r, "n.md");
    assert_eq!(first_line(&r, i), "first!");
    assert_eq!(r.b.model().editing_index(), Some(i));
    assert_eq!(r.blocks(), ["other", "first!"]);
    assert_eq!(status(&r), (String::new(), false), "autosave is silent");
    r.b.tick(5000);
    assert_eq!(asked_rows(&r), (vec![], 0), "saved once");
}

/// A picture resized or moved is an edit like typing: it autosaves, and so does its undo.
#[test]
fn resizing_or_moving_a_picture_autosaves_like_typing() {
    let text = format!("{BIG}\ntext");
    let (_d, root, r) = edit_rig(|root| {
        today_note(root, "n.md", "09:00", &text);
        png(root, "n.assets/big.png", 200, 100);
    });
    enter(&r, "n.md");
    r.win.invoke_picture_resized(0, 143.0);
    settle(&r);
    r.b.tick(1300);
    assert_eq!(body(&root, "n.md"), "![s|140](n.assets/big.png)\ntext");
    r.b.set_clock(Some(5000));
    key(&r, &[K::Control], "z");
    assert_eq!(r.b.column().joined(), text);
    r.b.tick(5300);
    assert_eq!(body(&root, "n.md"), text);
    r.b.set_clock(Some(9000));
    assert!(r.win.invoke_picture_drag(0, 10_000.0) > 0.0);
    r.win.invoke_picture_dropped(true);
    settle(&r);
    r.b.tick(9300);
    assert_eq!(body(&root, "n.md"), format!("text\n{BIG}"));
}

/// A note opened and left without an edit writes nothing, whatever its shape: pictures, CRLF, mixed line endings, no
/// final newline, front matter Obsidian wrote. No save starts (only its row is read again), and Esc never hides the
/// window.
#[test]
fn opening_and_leaving_without_typing_writes_nothing() {
    let notes = [
        ("pic.md", "09:00", format!("a\n{PIC}\nb\n")),
        ("crlf.md", "09:10", format!("a\r\n{PIC}\r\nb\r\n")),
        ("mixed.md", "09:20", "one\r\ntwo\nthree\r\n".to_string()),
        ("bare.md", "09:30", "no final newline".to_string()),
    ];
    let obsidian = "---\ncreated: 2026-11-18T09:40:00+01:00\naliases: [Okapi]\ncssclasses:\n  - wide\n---\n# Okapi\n\nbody\n";
    let (_d, root, r) = edit_rig(|root| {
        for (rel, hm, text) in &notes {
            today_note(root, rel, hm, text);
        }
        std::fs::write(root.join("obsidian.md"), obsidian).unwrap();
        png(root, "n.assets/s.png", 40, 20);
    });
    let rels = notes.iter().map(|(rel, ..)| *rel).chain(["obsidian.md"]);
    for rel in rels {
        let path = root.join(rel);
        let (bytes, mtime) = (std::fs::read(&path).unwrap(), std::fs::metadata(&path).unwrap().modified().unwrap());
        enter(&r, rel);
        assert!(r.b.editing(), "{rel}");
        key(&r, &[], K::Escape);
        assert!(!r.b.editing() && !r.b.column().active() && !r.win.get_column_mode(), "{rel}: Esc finished");
        assert_eq!(r.win.get_edit_row(), -1);
        assert_eq!(std::fs::read(&path).unwrap(), bytes, "{rel}");
        assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), mtime, "{rel}");
        r.b.tick(60_000);
        assert_eq!(asked_rows(&r), (vec![(PathBuf::from(rel), true)], 0), "{rel}: no save ran, its row read again");
        r.release();
        settle(&r);
    }
    assert!(r.inputs.borrow().is_empty(), "Esc never hides the window");
}

/// A note with CRLF line endings keeps every byte but the word typed; one with mixed line endings is one run, and its
/// save writes the body's first line ending throughout (the save path's rule, as from the panel), every other byte kept.
#[test]
fn an_edited_word_saves_back_with_every_other_byte() {
    let crlf = format!("a\r\n{PIC}\r\nb words\r\n");
    let mixed = "one\r\ntwo\nthree four\r\nfive";
    let (_d, root, r) = edit_rig(|root| {
        today_note(root, "crlf.md", "09:00", &crlf);
        today_note(root, "mixed.md", "09:10", mixed);
        png(root, "n.assets/s.png", 40, 20);
    });
    let created = |rel: &str| on_disk(&root, rel).0.into_iter().find(|l| l.starts_with("created:"));
    let before = (created("crlf.md"), created("mixed.md"));
    assert!(before.0.is_some() && before.1.is_some());
    enter(&r, "crlf.md");
    assert_eq!(r.b.column().keyboard(&r.win), Some((2, 7, 7)));
    typed(&r, "!");
    r.b.tick(1300);
    assert_eq!(body(&root, "crlf.md"), format!("a\r\n{PIC}\r\nb words!\r\n"));
    key(&r, &[], K::Escape);
    r.b.set_clock(Some(5000));
    enter(&r, "mixed.md");
    assert_eq!(pieces(&r), [(0, mixed.to_string())], "one run, as written");
    assert_eq!(r.b.column().keyboard(&r.win), Some((0, mixed.len(), mixed.len())));
    typed(&r, "s");
    r.b.tick(5300);
    assert_eq!(body(&root, "mixed.md"), "one\r\ntwo\r\nthree four\r\nfives");
    assert_eq!((created("crlf.md"), created("mixed.md")), before, "each keeps its date");
}

/// Entering and leaving a block keep its top where it was in the view, and so does its growing as it is typed in.
#[test]
fn entering_and_leaving_never_moves_the_block() {
    let (_d, _root, r) = edit_rig(|root| {
        for h in 0..14 {
            let text = (0..4).map(|l| format!("note {h} line {l}")).collect::<Vec<_>>().join("\n");
            today_note(root, &format!("n{h:02}.md"), &format!("{:02}:00", 8 + h % 12), &text);
        }
    });
    settle(&r);
    let i = row_of_note(&r, "n05.md");
    let y = r.b.geometry()[i].expect("laid out").0;
    r.win.set_viewport_y(y - 150.0);
    r.win.invoke_scrolled();
    settle(&r);
    let top = |r: &Rig| r.b.geometry()[i].expect("laid out").0 - r.win.get_viewport_y();
    assert!(near(top(&r), 150.0), "{}", top(&r));
    enter(&r, "n05.md");
    assert_eq!(r.win.get_edit_row(), i as i32);
    assert!(near(top(&r), 150.0), "entering: {}", top(&r));
    key(&r, &[], K::Return);
    key(&r, &[], K::Return);
    assert_eq!(r.b.column().joined().matches('\n').count(), 5);
    assert!(near(top(&r), 150.0), "growing: {}", top(&r));
    key(&r, &[], K::Escape);
    assert!(!r.b.editing());
    assert!(near(top(&r), 150.0), "leaving: {}", top(&r));
}

/// As the column grows, the page scrolls the least that keeps the caret `CARET_MARGIN` inside the view; the caret where
/// entering put it scrolls nothing.
#[test]
fn the_caret_stays_in_view_as_the_column_grows() {
    let (_d, _root, r) = edit_rig(|root| {
        for h in 0..14 {
            today_note(root, &format!("n{h:02}.md"), &format!("{:02}:00", 8 + h % 12), &format!("note {h}\n\nsecond\n\nthird"));
        }
    });
    let vh = r.win.get_visible_height();
    let i = row_of_note(&r, "n03.md");
    let y = r.b.geometry()[i].expect("laid out").0;
    assert!(y > vh, "far enough down: {y}");
    // The block's top 80 px above the foot of the view: its end, where entering puts the caret, is below it.
    r.win.set_viewport_y(y + 80.0 - vh);
    r.win.invoke_scrolled();
    settle(&r);
    let vy = r.win.get_viewport_y();
    enter(&r, "n03.md");
    assert_eq!(r.win.get_viewport_y(), vy, "the caret where entering put it scrolls nothing");
    for _ in 0..12 {
        key(&r, &[], K::Return);
    }
    // The run had the keyboard though the editor opened where the page was scrolled away from (the editor is where its
    // row is before the run asks for the keyboard: one out of view is refused it).
    assert_eq!(r.b.column().joined(), format!("note 3\n\nsecond\n\nthird{}", "\n".repeat(12)));
    assert!(r.win.get_viewport_y() > vy, "typing down the page scrolled it");
    // The rule, through the window's callback: the least scroll that keeps the caret's line inside the margins.
    let vy = r.win.get_viewport_y();
    r.win.invoke_edit_caret_moved(vy + vh - 10.0);
    assert!(near(r.win.get_viewport_y(), vy + vh - 10.0 + CARET_LINE + CARET_MARGIN - vh), "{}", r.win.get_viewport_y());
    let vy = r.win.get_viewport_y();
    r.win.invoke_edit_caret_moved(vy + 100.0);
    assert_eq!(r.win.get_viewport_y(), vy, "inside: nothing");
    r.win.invoke_edit_caret_moved(vy + 5.0);
    assert!(near(r.win.get_viewport_y(), vy + 5.0 - CARET_MARGIN), "{}", r.win.get_viewport_y());
}

/// A save that finds the note changed outside writes nothing and shows the conflict bar; autosave stops (typing on
/// saves nothing) until Overwrite, which writes the column's text.
#[test]
fn an_outside_change_to_the_edited_note_shows_the_conflict_bar_and_overwrite_wins() {
    let (_d, root, r) = edit_rig(|root| today_note(root, "n.md", "09:00", "first"));
    enter(&r, "n.md");
    typed(&r, " mine");
    let theirs = "---\ncreated: 2026-11-18T09:00:00+01:00\n---\nfirst, theirs";
    std::fs::write(root.join("n.md"), theirs).unwrap();
    r.b.tick(1300);
    assert!(r.win.get_edit_conflict());
    assert_eq!(phase(&r), Some(Phase::Conflict));
    settle(&r);
    element(&r, "Note changed since you opened it");
    assert_eq!(asked_rows(&r), (vec![], 0), "nothing written");
    r.b.set_clock(Some(2000));
    typed(&r, "!");
    r.b.tick(9000);
    assert_eq!(std::fs::read_to_string(root.join("n.md")).unwrap(), theirs, "autosave stopped");
    r.win.invoke_conflict_overwrite();
    assert!(!r.win.get_edit_conflict());
    assert_eq!(body(&root, "n.md"), "first mine!");
    assert_eq!(asked_rows(&r).0, [(PathBuf::from("n.md"), true)]);
    assert_eq!(phase(&r), Some(Phase::Idle));
}

/// Keep both saves the column's text as a new note beside the one changed outside, and says so; the editor follows the
/// new note's row.
#[test]
fn keep_both_saves_a_new_note_and_says_so() {
    let (_d, root, r) = edit_rig(|root| today_note(root, "n.md", "09:00", "okapi first"));
    r.b.open_page(Page::Search("okapi".into()));
    r.release();
    settle(&r);
    enter(&r, "n.md");
    typed(&r, " mine");
    std::fs::write(root.join("n.md"), "---\ncreated: 2026-11-18T09:00:00+01:00\n---\nokapi theirs").unwrap();
    crate::service::index_saved(&r.st, Path::new("n.md"));
    r.b.tick(1300);
    assert!(r.win.get_edit_conflict());
    r.win.invoke_conflict_keep_both();
    assert_eq!(status(&r), ("Saved as a new note".to_string(), false));
    assert!(!r.win.get_edit_conflict());
    assert_eq!(body(&root, "n.md"), "okapi theirs", "the other is as it was");
    let (rows, pages) = asked_rows(&r);
    assert_eq!((rows.len(), pages), (2, 0), "the new note's row and the old one's: {rows:?}");
    let copy = rows[0].0.clone();
    assert_ne!(copy, PathBuf::from("n.md"));
    assert_eq!(body(&root, &copy.to_string_lossy()), "okapi first mine");
    r.release();
    settle(&r);
    let at = row_of_note(&r, &copy.to_string_lossy());
    assert_eq!((r.b.model().editing_index(), r.win.get_edit_row()), (Some(at), at as i32), "the editor follows it");
    assert_eq!(first_line(&r, row_of_note(&r, "n.md")), "okapi theirs");
    assert_eq!(r.b.column().joined(), "okapi first mine");
    // The notice goes after its time.
    r.b.tick(2199);
    assert_eq!(status(&r).0, "Saved as a new note");
    r.b.tick(2200);
    assert_eq!(status(&r), (String::new(), false));
}

/// A save that fails shows the blocked line and keeps the text; the next keystroke takes the line down, and its save
/// is the retry. Unix only: Windows won't rename a folder with the index open in it.
#[cfg(unix)]
#[test]
fn a_failed_save_shows_the_blocked_line_until_the_next_keystroke_and_keeps_the_text() {
    let (d, root, r) = edit_rig(|root| today_note(root, "n.md", "09:00", "first"));
    enter(&r, "n.md");
    typed(&r, " more");
    let away = d.path().join("away");
    std::fs::rename(&root, &away).unwrap();
    r.b.tick(1300);
    std::fs::rename(&away, &root).unwrap();
    assert_eq!(status(&r), ("Notes folder isn't available · text kept here".to_string(), true));
    assert_eq!(r.b.column().joined(), "first more");
    assert!(matches!(phase(&r), Some(Phase::Blocked(_))));
    r.b.tick(3299);
    assert_eq!(body(&root, "n.md"), "first", "not before its backoff");
    // A page loaded in the background leaves the line.
    r.b.notes_changed();
    r.release();
    assert_eq!(status(&r).0, "Notes folder isn't available · text kept here");
    r.b.set_clock(Some(2000));
    typed(&r, "!");
    assert_eq!(status(&r), (String::new(), false));
    r.b.tick(2300);
    assert_eq!(body(&root, "n.md"), "first more!");
}

/// The dismissed drafts, by text.
fn drafts_here(r: &Rig) -> Vec<String> {
    r.st.drafts.list().unwrap().into_iter().map(|x| x.text).collect()
}

/// I1: a save that fails is tried again by itself, with no keystroke, 2 s after it failed, then 4 s after the next
/// failure; meanwhile its text is kept as a draft (the notes folder is away; the drafts are elsewhere), once. When a save
/// lands the draft goes, and the line with it. Unix only (the folder renamed away).
#[cfg(unix)]
#[test]
fn a_failed_save_retries_by_itself_and_keeps_a_draft_until_it_lands() {
    let (d, root, r) = edit_rig(|root| today_note(root, "n.md", "09:00", "first"));
    enter(&r, "n.md");
    typed(&r, " more");
    let away = d.path().join("away");
    std::fs::rename(&root, &away).unwrap();
    r.b.tick(1300);
    assert_eq!(status(&r), (BLOCKED.to_string(), true));
    assert_eq!(drafts_here(&r), ["first more"], "kept while it can't be saved");
    let kept = r.st.drafts.list().unwrap().remove(0);
    assert_eq!(kept.mode, notrino_core::drafts::DraftMode::Edit);
    r.b.tick(3300); // tried again, and failed again: the next try waits 4 s
    assert!(matches!(phase(&r), Some(Phase::Blocked(_))));
    assert_eq!(status(&r), (BLOCKED.to_string(), true));
    assert_eq!(drafts_here(&r), ["first more"], "kept once");
    std::fs::rename(&away, &root).unwrap();
    r.b.tick(7299);
    assert_eq!(body(&root, "n.md"), "first", "not before its backoff");
    r.b.tick(7300);
    assert_eq!(body(&root, "n.md"), "first more", "saved with no keystroke");
    assert_eq!(phase(&r), Some(Phase::Idle));
    assert_eq!(status(&r), (String::new(), false));
    assert!(drafts_here(&r).is_empty(), "the draft goes once the note holds the text");
}

/// Enter on a note still in the cloud never reads it: no editor opens, the fetch worker is asked for it, and the line
/// says it's downloading, then that it can't when its fetch fails. Enter asks again; once it's here, it opens.
#[test]
fn enter_on_a_note_still_in_the_cloud_asks_for_it() {
    use crate::fetch::{Fetched, Fetcher};
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    let (_d, _root, r) = edit_rig(|root| today_note(root, "n.md", "09:00", "in the cloud"));
    // The system evicted it: it stays indexed, its file a stand-in.
    let cloud = Arc::new(AtomicBool::new(true));
    let c = cloud.clone();
    r.st.store.set_stand_in_check(Arc::new(move |abs: &Path| c.load(SeqCst) && abs.ends_with("n.md")));
    let (tx, rx) = mpsc::channel();
    let f = Fetcher::start_with(&r.st, |_: &Path| Err(std::io::Error::other("offline")), WAIT, move |f| {
        let _ = tx.send(f);
    });
    assert!(r.st.fetch_jobs.set(f).is_ok());
    enter(&r, "n.md");
    assert!(!r.b.editing());
    assert_eq!(status(&r), ("Downloading…".into(), false));
    let fetched = rx.recv_timeout(WAIT).expect("the fetch worker was asked for it");
    assert_eq!(fetched, Fetched { rel: "n.md".into(), ok: false });
    r.b.fetched(&Fetched { rel: "other.md".into(), ok: false });
    assert_eq!(status(&r), ("Downloading…".into(), false), "another file's fetch");
    r.b.fetched(&fetched);
    assert_eq!(status(&r), ("Can't download this note right now".into(), true));
    cloud.store(false, SeqCst);
    enter(&r, "n.md");
    assert!(r.b.editing());
    assert!(r.b.column().joined().contains("in the cloud"), "{:?}", r.b.column().joined());
}

/// A save the notes folder doesn't answer in time says so (its limit, `timeouts.save`, is past at once here: the poll
/// shows it); the editor goes on, and the save applies when it lands (the text typed meanwhile is saved next).
#[test]
fn a_stalled_save_says_so_and_applies_when_it_lands() {
    let (_d, root, r) =
        edit_rig_with(|root| today_note(root, "n.md", "09:00", "first"), |st| st.timeouts.save = Duration::ZERO);
    let rx = r.held_hop();
    enter(&r, "n.md");
    typed(&r, " more");
    let hold = r.st.io.hold();
    r.b.tick(1300);
    crate::service::poll_stalled();
    let stalled = ("Notes folder isn't responding · text kept here".to_string(), true);
    assert_eq!(status(&r), stalled);
    assert_eq!(phase(&r), Some(Phase::Saving));
    r.b.set_clock(Some(2000));
    typed(&r, "!");
    r.b.tick(2300);
    assert_eq!(status(&r), stalled, "the line stays while the save is out");
    drop(hold);
    let d = rx.recv_timeout(WAIT).expect("the landed save");
    d(&r.b);
    assert_eq!(status(&r), (String::new(), false));
    assert_eq!(body(&root, "n.md"), "first more");
    assert_eq!(asked_rows(&r).0, [(PathBuf::from("n.md"), true)]);
    // The text typed meanwhile goes next (late again).
    let hold = r.st.io.hold();
    r.b.tick(2400);
    crate::service::poll_stalled();
    assert_eq!(status(&r), stalled);
    drop(hold);
    let d = rx.recv_timeout(WAIT).expect("the next save");
    d(&r.b);
    assert_eq!(body(&root, "n.md"), "first more!");
    assert_eq!(status(&r), (String::new(), false));
}

/// A stalled rig: saves late at once (`timeouts.save` zero), the results of those held on the I/O worker through a
/// channel the test takes them from (`Rig::held_hop`: what lands in place, a note's read among them, lands at once).
fn late_rig(prep: impl FnOnce(&Path)) -> (tempfile::TempDir, PathBuf, Rig, mpsc::Receiver<Delivery>) {
    let (d, root, r) = edit_rig_with(prep, |st| st.timeouts.save = Duration::ZERO);
    let rx = r.held_hop();
    (d, root, r, rx)
}

/// T7a, P34: a quit while a save is still out keeps the column's text as a draft (draft writes never wait on the I/O
/// worker, busy with the save) and ends the edit. When the save lands with just that text, the note holds it and the draft goes;
/// when more was typed after the save went out, the draft holds more than the note and stays.
#[test]
fn a_quit_while_a_save_is_out_keeps_a_draft_until_that_text_lands() {
    for typed_after in [false, true] {
        let (_d, root, r, rx) = late_rig(|root| today_note(root, "n.md", "09:00", "first"));
        enter(&r, "n.md");
        typed(&r, " more");
        let hold = r.st.io.hold();
        r.b.tick(1300);
        assert_eq!(phase(&r), Some(Phase::Saving));
        let text = if typed_after {
            typed(&r, "!");
            "first more!"
        } else {
            "first more"
        };
        assert!(r.b.flush_for_exit(), "{typed_after}");
        assert!(!r.b.editing() && !r.b.column().active(), "{typed_after}: the edit ends");
        assert_eq!(status(&r), (String::new(), false), "{typed_after}: its line with it");
        let kept = r.st.drafts.list().unwrap();
        assert_eq!(kept.iter().map(|x| (x.text.as_str(), x.mode)).collect::<Vec<_>>(), [(text, notrino_core::drafts::DraftMode::Edit)]);
        drop(hold);
        let late = rx.recv_timeout(WAIT).expect("the late save");
        late(&r.b);
        assert_eq!(body(&root, "n.md"), "first more", "{typed_after}");
        let want: &[&str] = if typed_after { &["first more!"] } else { &[] };
        assert_eq!(drafts_here(&r), want, "{typed_after}");
        assert_eq!(status(&r), (String::new(), false), "{typed_after}");
    }
}

/// M5: a save that lands late and fails after its edit ended (a quit kept its text as a draft) puts no line on the
/// window, which has no editor; the draft stays. Unix only (the folder renamed away).
#[cfg(unix)]
#[test]
fn a_late_failed_save_with_no_editor_shows_no_line_and_keeps_the_draft() {
    let (d, root, r, rx) = late_rig(|root| today_note(root, "n.md", "09:00", "first"));
    enter(&r, "n.md");
    typed(&r, " more");
    let hold = r.st.io.hold();
    r.b.tick(1300);
    assert!(r.b.flush_for_exit());
    assert!(!r.b.editing());
    let away = d.path().join("away");
    std::fs::rename(&root, &away).unwrap();
    drop(hold);
    let late = rx.recv_timeout(WAIT).expect("the late save");
    late(&r.b);
    std::fs::rename(&away, &root).unwrap();
    assert_eq!(status(&r), (String::new(), false), "no editor: no line");
    assert_eq!(drafts_here(&r), ["first more"], "the draft stays");
    assert_eq!(body(&root, "n.md"), "first");
}

/// M2: a block left without a save shows its note as it is now: an outside change made while it was edited (the row
/// kept the editor's text through the refresh) shows once the editor leaves, its row read again.
#[test]
fn a_block_left_without_a_save_shows_an_outside_change() {
    let (_d, root, r) = edit_rig(|root| today_note(root, "n.md", "09:00", "first"));
    enter(&r, "n.md");
    let fm = on_disk(&root, "n.md").0.join("\n");
    std::fs::write(root.join("n.md"), format!("{fm}\ntheirs")).unwrap();
    crate::service::index_saved(&r.st, Path::new("n.md")); // as the watcher would
    r.b.notes_changed();
    r.release();
    assert_eq!(first_line(&r, row_of_note(&r, "n.md")), "first", "while edited, the row is the editor's");
    key(&r, &[], K::Escape);
    assert!(!r.b.editing());
    assert_eq!(asked_rows(&r).0, [(PathBuf::from("n.md"), true)], "its row is read again");
    r.release();
    assert_eq!(first_line(&r, row_of_note(&r, "n.md")), "theirs");
    assert_eq!(body(&root, "n.md"), "theirs", "nothing written");
}

/// Esc works in layers: a picture selected in the column first gives its keyboard back, then the edit finishes. It
/// never hides the window.
#[test]
fn esc_deselects_a_picture_first_then_finishes_and_never_hides_the_window() {
    let (_d, _root, r) = edit_rig(|root| {
        today_note(root, "n.md", "09:00", &format!("a\n{PIC}\nb"));
        png(root, "n.assets/s.png", 40, 20);
    });
    enter(&r, "n.md");
    r.win.invoke_focus_run(2, 0);
    settle(&r);
    key(&r, &[], K::UpArrow);
    assert_eq!(r.b.column().selected(), Some(1), "↑ is the column's");
    key(&r, &[], K::Escape);
    assert_eq!(r.b.column().selected(), None);
    assert!(r.b.editing() && r.b.column().active());
    key(&r, &[], K::Escape);
    assert!(!r.b.editing() && !r.b.column().active() && !r.win.get_column_mode());
    key(&r, &[], K::Escape);
    assert!(r.inputs.borrow().is_empty(), "never the window");
}

/// ⌘Z and ⇧⌘Z are the column's undo; ⌘] indents the caret's line as one undo step. With no block edited, ⌘[ goes back.
#[test]
fn cmd_z_undoes_in_the_column_and_brackets_indent_as_one_step() {
    let (_d, _root, r) = edit_rig(|root| today_note(root, "n.md", "09:00", "alpha #t\nbeta"));
    r.b.open_page(Page::Tag("t".into()));
    r.release();
    settle(&r);
    enter(&r, "n.md");
    key(&r, &[K::Control], "]");
    assert_eq!(r.b.column().joined(), "alpha #t\n    beta");
    assert_eq!(r.b.column().keyboard(&r.win), Some((0, 17, 17)), "the caret kept its place in its line");
    assert_eq!(r.b.current(), Page::Tag("t".into()), "no navigation while editing");
    key(&r, &[K::Control], "z");
    assert_eq!(r.b.column().joined(), "alpha #t\nbeta", "one step");
    key(&r, &[K::Control, K::Shift], "Z");
    assert_eq!(r.b.column().joined(), "alpha #t\n    beta");
    key(&r, &[K::Control], "[");
    assert_eq!(r.b.column().joined(), "alpha #t\nbeta", "outdent");
    key(&r, &[K::Control], K::Return);
    assert!(!r.b.editing(), "⌘↩ finished");
    key(&r, &[K::Control], "[");
    assert_eq!(r.b.current(), Page::Today);
}

/// An edit that takes the note off its page (its tag gone) keeps its block there, faint, through reloads and the end
/// of the edit, until the next page.
#[test]
fn an_edit_that_removes_the_tag_keeps_the_block_dimmed_until_navigation() {
    let (_d, _root, r) = edit_rig(|root| {
        today_note(root, "a.md", "09:00", "alpha #work");
        today_note(root, "b.md", "10:00", "beta #work");
    });
    r.b.open_page(Page::Tag("work".into()));
    r.release();
    settle(&r);
    enter(&r, "a.md");
    for _ in 0.."#work".len() + 1 {
        key(&r, &[], K::Backspace);
    }
    assert_eq!(r.b.column().joined(), "alpha");
    r.b.tick(1300);
    assert_eq!(asked_rows(&r).0, [(PathBuf::from("a.md"), false)]);
    r.release();
    let left = |r: &Rig| {
        let i = row_of_note(r, "a.md");
        (r.b.model().rows()[i].left, r.win.get_rows().row_data(i).unwrap().left)
    };
    assert_eq!(left(&r), (true, true));
    r.b.notes_changed();
    r.release();
    assert_eq!(left(&r), (true, true), "a reload keeps it");
    key(&r, &[], K::Escape);
    assert_eq!(left(&r), (true, true), "so does the end of the edit");
    r.b.open_page(Page::Today);
    r.release();
    r.b.open_page(Page::Tag("work".into()));
    r.release();
    assert_eq!(r.blocks(), ["beta #work"]);
}

/// An appended block opens the whole note, at a fixed height between `EDIT_MIN_H` and its share of the view, the caret
/// at the end of that day's section; the page doesn't scroll.
#[test]
fn an_appended_block_opens_the_whole_note_with_the_caret_in_its_section() {
    let text = "start\n\n*+ 2026-11-05 10:15*\nadded on the 5th\n\n*+ 2026-11-07 09:00*\nlater";
    let (_d, _root, r) = edit_rig(|root| note_fm(root, "app.md", "2026-11-03T09:00", "", text));
    r.b.open_page(Page::Day(nov(5)));
    r.release();
    settle(&r);
    assert_eq!(r.blocks(), ["added on the 5th"]);
    let vy = r.win.get_viewport_y();
    enter(&r, "app.md");
    assert_eq!(r.b.column().joined(), text);
    let h = r.win.get_edit_fixed_height();
    assert!(h >= EDIT_MIN_H && h <= EDIT_MAX_SHARE * r.win.get_visible_height(), "{h}");
    let at = text.find("added on the 5th").unwrap() + "added on the 5th".len();
    assert_eq!(r.b.column().keyboard(&r.win), Some((0, at, at)));
    assert_eq!(r.win.get_viewport_y(), vy);
    // Entering any other block grows with its column.
    key(&r, &[], K::Escape);
    assert_eq!(r.win.get_edit_fixed_height(), 0.0);
}

/// A note whose front matter can't be read says why, and opens no editor.
#[test]
fn a_read_only_note_says_why_and_opens_no_editor() {
    let (_d, _root, r) = edit_rig(|root| std::fs::write(root.join("bad.md"), "---\nid: [unclosed\n---\nokapi body\n").unwrap());
    r.b.open_page(Page::Search("okapi".into()));
    r.release();
    settle(&r);
    enter(&r, "bad.md");
    assert_eq!(status(&r), (READ_ONLY_BLOCK.to_string(), true));
    assert!(!r.b.editing() && !r.b.column().active() && !r.win.get_column_mode());
    assert_eq!((r.win.get_edit_row(), r.b.model().editing_index()), (-1, None));
}

/// The column's thumbnails come through its own hop (the app's: the event loop, with the browse window). One asked
/// for by an opening left behind changes nothing.
#[test]
fn the_columns_thumbnail_arrives_through_the_windows_own_hop() {
    let (_d, _root, r) = edit_rig(|root| {
        today_note(root, "n.md", "09:00", &format!("a\n{PIC}\nb"));
        today_note(root, "m.md", "10:00", &format!("c\n{BIG}\nd"));
        png(root, "n.assets/s.png", 40, 20);
        png(root, "n.assets/big.png", 200, 100);
    });
    let (tx, rx) = mpsc::channel::<crate::panel::column_ctl::Delivery>();
    let tx = Mutex::new(tx);
    r.b.column().set_hop(move |d| {
        let _ = tx.lock().unwrap().send(d);
    });
    let loaded = |r: &Rig| r.win.get_pieces().row_data(1).is_some_and(|p| p.loaded);
    enter(&r, "n.md");
    let first = rx.recv_timeout(WAIT).expect("n's thumbnail");
    key(&r, &[], K::Escape);
    enter(&r, "m.md");
    first(&r.b.column(), &r.win);
    settle(&r);
    assert!(!loaded(&r), "n's thumbnail is not m's picture");
    let d = rx.recv_timeout(WAIT).expect("m's thumbnail");
    d(&r.b.column(), &r.win);
    settle(&r);
    assert!(loaded(&r));
}

/// While a block is edited, the jump box and the find bar take the keyboard from the column (the keys are theirs
/// then), and closing either gives it back to the column, where it was.
#[test]
fn the_jump_box_and_the_find_bar_give_the_keyboard_back_to_the_column() {
    let (_d, _root, r) = edit_rig(|root| today_note(root, "n.md", "09:00", "first"));
    enter(&r, "n.md");
    assert!(r.win.get_column_has_keyboard());
    key(&r, &[K::Control], "k");
    assert!(r.win.get_jump_open());
    assert!(!r.win.get_column_has_keyboard(), "the jump box has it");
    typed(&r, "zz");
    assert_eq!((r.win.get_jump_query().as_str(), r.b.column().joined().as_str()), ("zz", "first"));
    key(&r, &[], K::Escape);
    assert!(!r.win.get_jump_open());
    assert!(r.b.editing() && r.win.get_column_has_keyboard(), "back to the column");
    typed(&r, "!");
    assert_eq!(r.b.column().joined(), "first!");
    key(&r, &[K::Control], "f");
    assert!(!r.win.get_column_has_keyboard(), "the find bar has it");
    key(&r, &[], K::Escape);
    assert!(r.b.editing() && r.win.get_column_has_keyboard());
    typed(&r, "?");
    assert_eq!(r.b.column().joined(), "first!?");
}

/// The index being rebuilt holds the page's reloads back, never the autosave.
#[test]
fn the_autosave_runs_while_the_index_is_rebuilt() {
    let (_d, root, r) = edit_rig(|root| today_note(root, "n.md", "09:00", "first"));
    enter(&r, "n.md");
    typed(&r, "!");
    r.st.index_progress.set(Some((1, 10)));
    r.b.tick(1300);
    assert_eq!(body(&root, "n.md"), "first!");
    r.st.index_progress.set(None);
}

/// A note whose file went while it was edited (deleted in Finder, by sync) is saved as a new note, the text kept, and
/// the line says so for its time, as a degraded notice.
#[test]
fn a_note_deleted_while_edited_is_saved_as_a_new_note_and_says_so() {
    let (_d, root, r) = edit_rig(|root| today_note(root, "n.md", "09:00", "first"));
    enter(&r, "n.md");
    typed(&r, " kept");
    std::fs::remove_file(root.join("n.md")).unwrap();
    r.b.tick(1300);
    assert_eq!(status(&r), ("Note was deleted · saved as a new note".to_string(), true));
    let (rows, pages) = asked_rows(&r);
    assert_eq!((rows.len(), pages), (1, 0), "{rows:?}");
    assert_eq!(body(&root, &rows[0].0.to_string_lossy()), "first kept");
    assert_eq!(phase(&r), Some(Phase::Idle));
    r.b.tick(4999);
    assert_eq!(status(&r).0, "Note was deleted · saved as a new note");
    r.b.tick(5000);
    assert_eq!(status(&r), (String::new(), false));
}

// ---- fix round 1

/// The find bar open, the user clicks back into the text: the editor's keys are still the editor's (⌘↩ finishes, ⌘↑
/// doesn't move the page's selection).
#[test]
fn with_the_find_bar_open_the_editors_keys_stay_the_editors() {
    let (_d, _root, r) = edit_rig(|root| {
        today_note(root, "m.md", "10:00", "other");
        today_note(root, "n.md", "09:00", "first");
    });
    enter(&r, "n.md");
    key(&r, &[K::Control], "f");
    assert!(r.win.get_find_open() && !r.win.get_column_has_keyboard());
    r.b.focus_column(&r.win);
    settle(&r);
    assert!(r.win.get_find_open() && r.win.get_column_has_keyboard(), "back in the text, the bar still open");
    let sel = r.b.model().sel_index();
    key(&r, &[K::Control], K::UpArrow);
    assert_eq!(r.b.model().sel_index(), sel, "⌘↑ is the run's, not a jump of the page");
    key(&r, &[K::Control], K::Return);
    assert!(!r.b.editing(), "⌘↩ finished");
}

/// A save still out keeps the edit open: Esc waits for it instead of leaving (its stalled line up), even when the text
/// was taken back to what is on disk meanwhile. Once it lands, the text as it is now is saved at once, and once that
/// lands, the edit leaves.
#[test]
fn a_save_still_out_keeps_the_edit_open_until_it_lands() {
    let (_d, root, r) =
        edit_rig_with(|root| today_note(root, "n.md", "09:00", "first"), |st| st.timeouts.save = Duration::ZERO);
    let rx = r.held_hop();
    enter(&r, "n.md");
    r.b.column().set_now(Instant::now());
    typed(&r, " more");
    let hold = r.st.io.hold();
    r.b.tick(1300);
    let stalled = ("Notes folder isn't responding · text kept here".to_string(), true);
    assert_eq!(phase(&r), Some(Phase::Saving));
    r.b.set_clock(Some(2000));
    key(&r, &[K::Control], "z");
    assert_eq!(r.b.column().joined(), "first", "back to the text opened");
    key(&r, &[], K::Escape);
    assert!(r.b.editing() && r.b.column().active(), "not left while the save is out");
    crate::service::poll_stalled();
    assert_eq!(status(&r), stalled);
    drop(hold);
    let d = rx.recv_timeout(WAIT).expect("the landed save");
    let hold = r.st.io.hold();
    d(&r.b);
    assert_eq!(body(&root, "n.md"), "first more");
    assert!(r.b.editing(), "the text as it is now went out at once");
    assert_eq!(phase(&r), Some(Phase::Saving));
    drop(hold);
    let d = rx.recv_timeout(WAIT).expect("the next save");
    d(&r.b);
    assert_eq!(body(&root, "n.md"), "first");
    assert!(!r.b.editing(), "then Esc is done");
    assert_eq!(status(&r), (String::new(), false));
}

/// Keep both on a past day's page: the copy is dated today, so the page doesn't list it. It is kept in the editor's
/// place, as having left the page, and the editor goes on in it; leaving shows it there, faint, until the next page.
#[test]
fn a_copy_kept_off_the_page_takes_the_editors_place_faint() {
    let (_d, root, r) = edit_rig(|root| {
        note_fm(root, "n.md", "2026-11-05T09:00", "", "first");
        note_fm(root, "o.md", "2026-11-05T08:00", "", "older");
    });
    r.b.open_page(Page::Day(nov(5)));
    r.release();
    settle(&r);
    assert_eq!(r.blocks(), ["first", "older"]);
    enter(&r, "n.md");
    let at = r.win.get_edit_row();
    typed(&r, " mine");
    std::fs::write(root.join("n.md"), "---\ncreated: 2026-11-05T09:00:00+01:00\n---\nfirst, theirs").unwrap();
    crate::service::index_saved(&r.st, Path::new("n.md")); // as the watcher would
    r.b.tick(1300);
    r.win.invoke_conflict_keep_both();
    let (rows, _) = asked_rows(&r);
    assert_eq!(rows.iter().map(|x| x.1).collect::<Vec<_>>(), [false, true], "the copy isn't on the page; the original is");
    let copy = rows[0].0.to_string_lossy().into_owned();
    r.release();
    settle(&r);
    let i = row_of_note(&r, &copy);
    let key = r.b.model().rows()[i].key.clone();
    assert_eq!((r.b.model().editing(), r.win.get_edit_row()), (Some(key.as_str()), i as i32), "the editor is on the copy");
    assert_eq!(r.b.session().as_ref().map(|s| s.key().to_string()), Some(key.clone()));
    assert_eq!(r.win.get_edit_row(), at, "in the editor's place");
    assert!(r.b.model().rows()[i].left);
    assert_eq!(first_line(&r, row_of_note(&r, "n.md")), "first, theirs");
    // Enter on it again keeps editing the copy.
    r.b.edit_selected();
    assert_eq!(r.b.session().as_ref().map(|s| s.key().to_string()), Some(key.clone()));
    // Typing on saves into the copy; leaving shows it, faint.
    r.b.set_clock(Some(5000));
    typed(&r, "!");
    r.b.tick(5300);
    assert_eq!(body(&root, &copy), "first mine!");
    r.release();
    key_esc(&r);
    let i = row_of_note(&r, &copy);
    assert!(r.b.model().rows()[i].left && r.win.get_rows().row_data(i).unwrap().left);
    assert_eq!(first_line(&r, i), "first mine!");
    r.b.notes_changed();
    r.release();
    assert!(r.b.model().index_of(&key).is_some(), "a reload keeps it");
    r.b.open_page(Page::Today);
    r.release();
    r.b.open_page(Page::Day(nov(5)));
    r.release();
    assert_eq!(r.b.model().index_of(&key), None, "until the next page");
}

/// Esc presses the window's Esc key.
fn key_esc(r: &Rig) {
    key(r, &[], K::Escape);
}

/// Esc with the picture menu open, or while a picture is dragged, is the column's (the menu closes, the drag is cut
/// off): the edit goes on.
#[test]
fn esc_with_the_picture_menu_open_or_mid_drag_is_the_columns() {
    // Notes enough for the page to scroll: a drag in the editor must not pan it.
    let (_d, _root, r) = edit_rig(|root| {
        today_note(root, "n.md", "21:00", &format!("a\n{BIG}\nb\nc"));
        png(root, "n.assets/big.png", 200, 100);
        for h in 10..20 {
            today_note(root, &format!("m{h}.md"), &format!("{h}:00"), "more\n\nlines\n\nhere\n\nand\n\nthere");
        }
    });
    enter(&r, "n.md");
    r.win.invoke_picture_menu(1, 4.0, 4.0);
    settle(&r);
    assert!(r.win.get_column_menu_open());
    assert!(!r.b.close_layer(), "the menu's");
    key_esc(&r);
    assert!(!r.win.get_column_menu_open(), "the menu closed");
    assert!(r.b.editing() && r.b.column().active(), "the edit goes on");
    // A picture dragged by its grip (the editor's: the last on the window).
    let block = ElementHandle::find_by_element_type_name(&r.win, "PictureBlock").last().expect("the editor's picture");
    // Its frame sits 6 px in and 4 px down in its block; the grip near the frame's top-left.
    let at = block.absolute_position();
    let grip = LogicalPosition::new(at.x + 6.0 + 12.0, at.y + 4.0 + 12.0);
    let pointer = |e: WindowEvent| r.win.window().dispatch_event(e);
    r.win.invoke_focus_run(2, 0);
    settle(&r);
    pointer(WindowEvent::PointerMoved { position: grip });
    settle(&r);
    pointer(WindowEvent::PointerPressed { position: grip, button: PointerEventButton::Left });
    settle(&r);
    for s in 1..=4 {
        pointer(WindowEvent::PointerMoved { position: LogicalPosition::new(grip.x, grip.y + 15.0 * s as f32) });
        settle(&r);
    }
    assert!(r.win.get_column_dragging(), "the editor's drag, not the page's pan");
    assert_eq!(r.win.get_viewport_y(), 0.0);
    assert!(!r.b.close_layer(), "the drag's");
    key_esc(&r);
    assert!(!r.win.get_column_dragging(), "cut off");
    assert!(r.b.editing() && r.b.column().active(), "the edit goes on");
    pointer(WindowEvent::PointerReleased { position: grip, button: PointerEventButton::Left });
    settle(&r);
    assert_eq!(r.b.column().joined(), format!("a\n{BIG}\nb\nc"), "nothing moved");
    key_esc(&r);
    assert!(!r.b.editing());
}

/// The editor is drawn over its row's spacer, on a page shorter than the view too.
#[test]
fn the_editor_sits_over_its_rows_spacer_on_a_short_page() {
    let (_d, _root, r) = edit_rig(|root| {
        today_note(root, "a.md", "09:00", "This is today's thought. It's not a great one.");
        today_note(root, "b.md", "10:00", "Remember to get the #garden seeds");
    });
    r.win.window().set_size(slint::LogicalSize::new(1040.0, 720.0));
    settle(&r);
    enter(&r, "a.md");
    let i = row_of_note(&r, "a.md");
    assert_eq!(r.win.get_edit_row(), i as i32);
    let rows: Vec<ElementHandle> = ElementHandle::find_by_element_type_name(&r.win, "PageRow").collect();
    let spacer = &rows[i];
    let editor = ElementHandle::find_by_element_id(&r.win, "BrowsePage::editor").next().expect("the editor");
    assert_eq!(spacer.size().height, editor.size().height, "the spacer is the editor's height");
    assert_eq!(editor.absolute_position().y, spacer.absolute_position().y, "the editor over its spacer");
}

// ---- Leaving the block: an edit is never lost

/// The blocked line of a save the notes folder refused.
pub(super) const BLOCKED: &str = "Notes folder isn't available · text kept here";

/// Going back while a block is edited saves it first, before its debounce: the file has the text, the history moved,
/// and the column is off.
#[test]
fn going_back_while_editing_saves_first() {
    let (_d, root, r) = edit_rig(|root| today_note(root, "n.md", "09:00", "first #work"));
    r.b.open_page(Page::Tag("work".into()));
    r.release();
    settle(&r);
    enter(&r, "n.md");
    typed(&r, " more");
    assert_eq!(body(&root, "n.md"), "first #work", "before the debounce");
    r.win.invoke_back();
    assert_eq!(body(&root, "n.md"), "first #work more");
    assert_eq!(r.b.current(), Page::Today);
    assert!(!r.b.editing() && !r.b.column().active() && !r.win.get_column_mode(), "the column is off");
    assert_eq!((r.b.model().editing(), r.win.get_edit_row()), (None, -1));
    assert!(!r.win.get_editor_shown());
    r.release();
    assert_eq!(r.b.shown_page(), Some(Page::Today));
}

/// Selecting another block (a click, an arrow) finishes the one being edited first: saved, and the column is off. A
/// double click on the other one edits it.
#[test]
fn selecting_another_block_commits_the_one_being_edited() {
    let (_d, root, r) = edit_rig(|root| {
        today_note(root, "a.md", "09:00", "alpha");
        today_note(root, "b.md", "10:00", "beta");
    });
    enter(&r, "a.md");
    typed(&r, "!");
    let b = row_of_note(&r, "b.md");
    r.win.invoke_row_clicked(b as i32, 1);
    settle(&r);
    assert_eq!(body(&root, "a.md"), "alpha!");
    assert!(!r.b.editing() && !r.b.column().active() && !r.win.get_column_mode());
    assert_eq!(r.b.model().sel_index(), Some(b));
    r.win.invoke_row_clicked(b as i32, 2);
    settle(&r);
    assert_eq!(r.b.model().editing_index(), Some(b), "the double click edits it");
    typed(&r, "?");
    let a = row_of_note(&r, "a.md");
    assert!(r.b.move_sel(crate::browse::model::Move::Down));
    assert_eq!(body(&root, "b.md"), "beta?");
    assert!(!r.b.editing() && !r.b.column().active());
    assert_eq!(r.b.model().sel_index(), Some(a));
}

/// An edit the notes folder refuses keeps the block: every way off it (a page, back, a note, a link, another block, an
/// arrow, find, the density, a day on the heat map, the window's close, a pin) does nothing more than try the save,
/// which shows the blocked line. The page, the selection and the column stay as they were. Once the folder is back, the
/// next one saves and goes. Unix only: Windows won't rename a folder with the index open in it.
#[cfg(unix)]
#[test]
fn navigation_is_refused_while_the_edit_cannot_be_saved() {
    let (d, root, r) = edit_rig(|root| {
        today_note(root, "a.md", "09:00", "alpha #work");
        today_note(root, "b.md", "10:00", "beta #work");
    });
    r.b.open_page(Page::Tag("work".into()));
    r.release();
    settle(&r);
    enter(&r, "a.md");
    typed(&r, " more");
    let (a, other) = (row_of_note(&r, "a.md"), r.b.model().rows()[row_of_note(&r, "b.md")].key.clone());
    let away = d.path().join("away");
    std::fs::rename(&root, &away).unwrap();
    r.win.set_find_query("beta".into());
    let ways: &[(&str, &dyn Fn())] = &[
        ("open_page", &|| r.b.open_page(Page::Today)),
        ("back", &|| r.win.invoke_back()),
        ("open_note", &|| r.b.open_note(Path::new("b.md"))),
        ("open_link", &|| r.b.open_link(Page::Tag("home".into()))),
        ("Today on the rail", &|| r.win.invoke_rail_clicked(rail::TODAY)),
        ("select", &|| r.b.select(Some(&other))),
        ("move_sel", &|| assert!(r.b.move_sel(crate::browse::model::Move::Up), "refused, not nowhere to go")),
        ("find_step", &|| r.b.find_step(true)),
        ("density", &|| r.win.invoke_density_toggled()),
        ("heat map", &|| r.win.invoke_day_clicked(cell(&r, 5))),
        ("close", &|| assert!(!r.b.release_browse())),
        ("pin", &|| r.win.invoke_pin_toggled(row_of_note(&r, "b.md") as i32)),
    ];
    for (name, go) in ways {
        r.b.clear_status();
        go();
        r.release();
        assert_eq!((r.b.current(), r.b.shown_page()), (Page::Tag("work".into()), Some(Page::Tag("work".into()))), "{name}");
        assert!(r.b.editing() && r.b.column().active() && r.win.get_column_mode(), "{name}: still edited");
        assert_eq!((r.b.model().editing_index(), r.b.model().sel_index()), (Some(a), Some(a)), "{name}");
        assert_eq!(r.b.column().joined(), "alpha #work more", "{name}");
        assert!(!r.win.get_rows_density(), "{name}");
        assert_eq!(status(&r), (BLOCKED.to_string(), true), "{name}");
    }
    std::fs::rename(&away, &root).unwrap();
    r.b.open_page(Page::Today);
    assert_eq!(body(&root, "a.md"), "alpha #work more");
    assert_eq!(r.b.current(), Page::Today);
    assert!(!r.b.editing() && !r.b.column().active());
    assert!(r.b.release_browse(), "nothing left to save");
}

/// An emptied note is left as it is on disk: leaving it (Esc, or a page) writes nothing, and the edit ends. So is one
/// emptied while what is on disk isn't known (after a conflict, blank text is never dirty: `EditSession::dirty`): it
/// keeps the outside change, and the edit ends rather than waiting for a resolve.
#[test]
fn leaving_an_emptied_note_leaves_the_file_alone() {
    let (_d, root, r) = edit_rig(|root| {
        today_note(root, "a.md", "09:00", "alpha #work");
        today_note(root, "b.md", "10:00", "beta");
    });
    let file = |rel: &str| std::fs::read_to_string(root.join(rel)).unwrap();
    let before = file("a.md");
    let empty = |r: &Rig| {
        for _ in 0..r.b.column().joined().len() {
            key(r, &[], K::Backspace);
        }
        assert_eq!(r.b.column().joined(), "");
    };
    enter(&r, "a.md");
    empty(&r);
    r.b.tick(9000);
    key(&r, &[], K::Escape);
    assert!(!r.b.editing() && !r.b.column().active());
    assert_eq!(file("a.md"), before);
    enter(&r, "a.md");
    empty(&r);
    r.b.open_page(Page::Tag("work".into()));
    assert_eq!(r.b.current(), Page::Tag("work".into()), "the page goes on");
    assert!(!r.b.editing());
    assert_eq!(file("a.md"), before);
    r.release();
    r.b.open_page(Page::Today);
    r.release();
    settle(&r);
    // After a conflict.
    r.b.set_clock(Some(10_000));
    enter(&r, "b.md");
    typed(&r, " mine");
    let theirs = "---\ncreated: 2026-11-18T10:00:00+01:00\n---\nbeta, theirs";
    std::fs::write(root.join("b.md"), theirs).unwrap();
    r.b.tick(10_300);
    assert_eq!(phase(&r), Some(Phase::Conflict));
    empty(&r);
    key(&r, &[], K::Escape);
    assert!(!r.b.editing() && !r.b.column().active());
    assert!(!r.win.get_edit_conflict());
    assert_eq!(file("b.md"), theirs);
}

/// Review Focus 5: with the notes folder away, the window's close is refused (the blocked line shows, the edit stays),
/// and its failed save keeps the column's joined text, its picture lines as written, as a draft: an edit
/// of the note, at the hash it was opened at. A quit's flush keeps no second one; the edit ends, and the window's hide
/// keeps nothing more. Unix only: Windows won't rename a folder with the index open in it.
#[cfg(unix)]
#[test]
fn a_close_with_an_unsaved_edit_is_refused_and_a_quit_keeps_a_draft() {
    let text = format!("a\n{PIC}\nb");
    let (d, root, r) = edit_rig(|root| {
        today_note(root, "n.md", "09:00", &text);
        png(root, "n.assets/s.png", 40, 20);
    });
    enter(&r, "n.md");
    typed(&r, "!");
    let joined = format!("a\n{PIC}\nb!");
    assert_eq!(r.b.column().joined(), joined);
    let Some(Target::Note { note, base_hash }) = r.b.session().as_ref().map(|s| s.target().clone()) else { panic!("a note") };
    let away = d.path().join("away");
    std::fs::rename(&root, &away).unwrap();
    assert!(!r.b.release_browse());
    assert!(r.b.editing() && r.b.column().active() && r.win.get_column_mode());
    assert_eq!(status(&r), (BLOCKED.to_string(), true));
    assert_eq!(drafts_here(&r), [joined.clone()], "the failed save keeps the text as a draft");
    assert!(r.b.flush_for_exit());
    let drafts = r.st.drafts.list().unwrap();
    assert_eq!(drafts.len(), 1, "the quit keeps no second one");
    let kept = &drafts[0];
    assert_eq!((kept.text.as_str(), kept.mode), (joined.as_str(), notrino_core::drafts::DraftMode::Edit));
    let t = kept.target.as_ref().expect("the note");
    assert_eq!((t.id.to_string(), slash_path(&t.rel_path)), (note.id.clone(), note.rel_path.clone()));
    assert_eq!(kept.base_hash.as_deref(), Some(base_hash.as_str()));
    assert!(!r.b.editing() && !r.b.column().active() && !r.win.get_column_mode(), "the edit ends");
    r.b.closed();
    assert_eq!(r.st.drafts.list().unwrap().len(), 1, "kept once");
    std::fs::rename(&away, &root).unwrap();
    assert_eq!(body(&root, "n.md"), text, "the note as it was");
}

/// The window's hide (a quit hides it before the app goes) keeps an edit it can't save as a draft, and ends it: no
/// path closes the window with the text only in the column. Unix only (the folder renamed away).
#[cfg(unix)]
#[test]
fn the_windows_hide_keeps_an_edit_it_cant_save_as_a_draft() {
    let (d, root, r) = edit_rig(|root| today_note(root, "n.md", "09:00", "first"));
    enter(&r, "n.md");
    typed(&r, " more");
    let away = d.path().join("away");
    std::fs::rename(&root, &away).unwrap();
    r.b.closed();
    std::fs::rename(&away, &root).unwrap();
    assert!(!r.b.editing() && !r.b.column().active() && !r.win.get_column_mode());
    let drafts = r.st.drafts.list().unwrap();
    assert_eq!(drafts.iter().map(|x| x.text.as_str()).collect::<Vec<_>>(), ["first more"]);
    assert_eq!(body(&root, "n.md"), "first");
    // Shown again, nothing of it is left in the window.
    r.b.opened();
    r.release();
    assert!(!r.b.editing() && !r.win.get_editor_shown());
}

/// A project made, or a name dismissed, while the block being edited on its preview can't be saved (its conflict bar is
/// up): the preview stays, and the edit with it; only the sidebar is asked for again. So does a rule arriving by sync.
#[test]
fn a_preview_stays_while_its_edit_cant_be_saved() {
    let (_d, root, r) = edit_rig(|root| titled(root, "dotfiles", 5));
    let preview = Page::Suggested("dotfiles".into());
    r.b.open_page(preview.clone());
    r.release();
    settle(&r);
    enter(&r, "dotfiles-0.md");
    typed(&r, " mine");
    std::fs::write(root.join("dotfiles-0.md"), "---\ncreated: 2026-11-05T09:00:00+01:00\n---\ntheirs").unwrap();
    r.b.tick(1300);
    assert!(r.win.get_edit_conflict());
    let only_the_sidebar = |r: &Rig| {
        let held = r.held.borrow();
        assert!(held.iter().all(|x| matches!(x, Reply::Sidebar { .. })) && !held.is_empty(), "{:?}", held.len());
    };
    r.win.invoke_banner_make();
    assert_eq!(rule_files(&root), ["dotfiles.md"], "the project is made");
    assert_eq!(r.b.current(), preview);
    assert!(r.b.editing() && r.win.get_edit_conflict());
    only_the_sidebar(&r);
    r.release();
    r.win.invoke_banner_dismiss();
    assert_eq!(r.b.current(), preview);
    assert!(r.b.editing() && r.win.get_edit_conflict());
    only_the_sidebar(&r);
    r.release();
    // A refresh finds the rule now: the swap waits too.
    r.b.notes_changed();
    let page = r.held.borrow_mut().pop_front().expect("the page");
    assert!(matches!(&page, Reply::Page { data: Ok(d), .. } if d.rule.is_some()), "a rule matches");
    r.b.on_reply(page);
    assert_eq!(r.b.current(), preview);
    assert!(r.b.editing() && r.win.get_edit_conflict());
    only_the_sidebar(&r);
}

/// M4: a page request the user makes while the edit can't be saved (the preview's banner checkbox: the page is asked
/// for again, the edit kept) leaves the blocked line up. Unix only (the folder renamed away).
#[cfg(unix)]
#[test]
fn a_users_page_request_keeps_the_blocked_line_while_the_edit_is_blocked() {
    let (d, root, r) = edit_rig(|root| titled(root, "dotfiles", 5));
    let preview = Page::Suggested("dotfiles".into());
    r.b.open_page(preview.clone());
    r.release();
    settle(&r);
    enter(&r, "dotfiles-0.md");
    typed(&r, " mine");
    let away = d.path().join("away");
    std::fs::rename(&root, &away).unwrap();
    r.b.tick(1300);
    std::fs::rename(&away, &root).unwrap();
    assert_eq!(status(&r), (BLOCKED.to_string(), true));
    r.win.invoke_banner_tag_toggled();
    assert_eq!(r.asked(), [(preview.clone(), Seek::Newest)], "the page is asked for again");
    assert_eq!(status(&r), (BLOCKED.to_string(), true), "the line stays");
    r.release();
    assert!(r.b.editing());
    assert_eq!(status(&r), (BLOCKED.to_string(), true));
}

/// The editor shows only over its row: on a page without the edited note's row (`edit-row` -1, as `put_rows` sets it
/// there) it doesn't, wherever its last `edit-y` was. Leaving the block by navigation takes it off.
#[test]
fn the_editor_shows_only_over_its_row() {
    let (_d, _root, r) = edit_rig(|root| today_note(root, "n.md", "09:00", "first #work"));
    assert!(!r.win.get_editor_shown());
    enter(&r, "n.md");
    assert!(r.win.get_editor_shown());
    r.win.set_edit_row(-1);
    assert!(r.win.get_column_mode() && !r.win.get_editor_shown(), "the column is on, but there is no row to sit over");
    r.b.put_rows();
    assert!(r.win.get_editor_shown());
    r.b.open_page(Page::Tag("work".into()));
    assert!(!r.win.get_column_mode() && !r.win.get_editor_shown());
    r.release();
    assert!(!r.win.get_editor_shown());
}

/// Enter on a block of the page being left (another one is on its way) edits nothing: that page's rows are about to
/// go, and an editor opened on one would be left without its row.
#[test]
fn enter_while_another_page_is_on_its_way_edits_nothing() {
    let (_d, _root, r) = edit_rig(|root| today_note(root, "n.md", "09:00", "first #work"));
    let key = r.b.model().rows()[row_of_note(&r, "n.md")].key.clone();
    r.b.select(Some(&key));
    r.b.open_page(Page::Tag("work".into()));
    r.b.edit_selected();
    assert!(!r.b.editing() && !r.b.column().active() && !r.win.get_column_mode());
    r.release();
    assert!(!r.b.editing() && !r.win.get_editor_shown());
}

/// The notes in `root` (its `.md` files outside hidden folders), by path.
pub(super) fn note_files(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for e in std::fs::read_dir(&dir).unwrap() {
            let p = e.unwrap().path();
            if p.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.')) {
                continue;
            }
            if p.is_dir() {
                dirs.push(p);
            } else if p.extension().is_some_and(|x| x == "md") {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

/// A creation that failed is never tried again by itself: a quit's flush keeps its text as a draft at once (the
/// notes folder back by then, nothing is created), a new note's draft. Unix only (the folder renamed away).
#[cfg(unix)]
#[test]
fn a_quit_never_tries_a_failed_creation_again() {
    let (d, root, r) = edit_rig(|root| today_note(root, "n.md", "09:00", "first"));
    enter(&r, "n.md");
    // The block's session as a note not created yet (the add row's).
    let k = r.b.session().as_ref().unwrap().key().to_string();
    *r.b.session.borrow_mut() = Some(EditSession::new_note(k, "", Vec::new()));
    typed(&r, " more");
    let away = d.path().join("away");
    std::fs::rename(&root, &away).unwrap();
    assert!(!r.b.release_browse());
    assert!(matches!(phase(&r), Some(Phase::Blocked(_))), "{:?}", phase(&r));
    std::fs::rename(&away, &root).unwrap();
    let notes = note_files(&root);
    assert!(r.b.flush_for_exit());
    assert_eq!(note_files(&root), notes, "no note created by itself");
    let drafts = r.st.drafts.list().unwrap();
    assert_eq!(drafts.iter().map(|x| (x.text.as_str(), x.mode, x.target.is_none())).collect::<Vec<_>>(), [(
        "first more",
        notrino_core::drafts::DraftMode::New,
        true
    )]);
    assert!(!r.b.editing() && !r.b.column().active());
}

/// A note asked for (`open_note`: a link, a jump pick) whose answer comes after a block began to be edited is dropped:
/// the edit goes on, on the page, through that answer and a refresh after it. On this page or another.
#[test]
fn a_note_asked_for_before_an_edit_began_is_dropped() {
    for rel in ["b.md", "c.md"] {
        let (_d, root, r) = edit_rig(|root| {
            today_note(root, "a.md", "09:00", "alpha");
            today_note(root, "b.md", "10:00", "beta");
            note_fm(root, "c.md", "2026-11-05T09:00", "", "gamma");
        });
        r.b.open_note(Path::new(rel));
        enter(&r, "a.md");
        typed(&r, "!");
        let a = row_of_note(&r, "a.md");
        r.release();
        r.b.notes_changed();
        r.release();
        assert_eq!(r.b.current(), Page::Today, "{rel}");
        assert!(r.b.editing() && r.b.column().active(), "{rel}: still edited");
        assert_eq!((r.b.model().editing_index(), r.b.model().sel_index()), (Some(a), Some(a)), "{rel}");
        assert_eq!(body(&root, "a.md"), "alpha", "{rel}: not saved yet: the debounce hasn't run");
    }
}

/// A find step refused (the block being edited can't be saved: its conflict bar is up) still counts the find bar's
/// text as it is now.
#[test]
fn a_refused_find_step_still_counts_the_new_text() {
    let (_d, root, r) = edit_rig(|root| {
        today_note(root, "a.md", "09:00", "alpha");
        today_note(root, "b.md", "10:00", "beta");
    });
    enter(&r, "a.md");
    typed(&r, " mine");
    std::fs::write(root.join("a.md"), "---\ncreated: 2026-11-18T09:00:00+01:00\n---\nalpha, theirs").unwrap();
    r.b.tick(1300);
    assert!(r.win.get_edit_conflict());
    r.b.open_find();
    r.win.set_find_query("beta".into());
    r.win.invoke_find_edited("beta".into());
    assert!(r.b.editing(), "refused");
    assert_eq!(r.b.model().sel_index(), Some(row_of_note(&r, "a.md")));
    assert_eq!(r.win.get_find_count(), "1 match");
}

/// A note found (`note_found`) while the block being edited can't be saved (its conflict bar is up) does nothing: on
/// this page, no selection and no scroll to it; on another, no page, and nothing left for a later page to act on.
#[test]
fn a_note_found_while_the_edit_cant_be_saved_does_nothing() {
    let (_d, root, r) = edit_rig(|root| {
        today_note(root, "a.md", "09:00", "alpha");
        today_note(root, "b.md", "10:00", "beta");
    });
    enter(&r, "a.md");
    typed(&r, " mine");
    std::fs::write(root.join("a.md"), "---\ncreated: 2026-11-18T09:00:00+01:00\n---\nalpha, theirs").unwrap();
    r.b.tick(1300);
    assert!(r.win.get_edit_conflict());
    let (a, b) = (row_of_note(&r, "a.md"), r.b.model().rows()[row_of_note(&r, "b.md")].key.clone());
    let found = r.b.model().note(&b).cloned().expect("b's note");
    r.b.note_found(Some(found.clone()));
    let pending = r.b.stream.borrow().pending.as_ref().and_then(|x| x.key.clone());
    assert_ne!(pending, Some(b.clone()), "no scroll to it");
    let mut elsewhere = found;
    elsewhere.page.day = nov(5);
    r.b.note_found(Some(elsewhere));
    assert!(r.asked().is_empty() && r.b.stream.borrow().want.is_none(), "no page, nothing wanted");
    assert_eq!(r.b.current(), Page::Today);
    assert!(r.b.editing() && r.win.get_edit_conflict());
    assert_eq!((r.b.model().editing_index(), r.b.model().sel_index()), (Some(a), Some(a)));
}

// ---- pictures attached while a block is edited (`attach_pictures`)

/// A 40 x 20 PNG named `name` in `dir`, a folder outside the notes.
fn picture_in(dir: &Path, name: &str) -> PictureSource {
    let p = dir.join(name);
    // Its pixels hold its name: two pictures with the same bytes would be one file.
    std::fs::write(&p, crate::thumbs::test_png_marked(40, 20, name.as_bytes())).unwrap();
    PictureSource::File(p)
}

/// The notes in `root` that aren't in `before`, by their paths from `root`.
fn notes_since(root: &Path, before: &[PathBuf]) -> Vec<String> {
    let new = note_files(root).into_iter().filter(|p| !before.contains(p));
    new.map(|p| slash_path(p.strip_prefix(root).unwrap())).collect()
}

/// The line of the picture `name` copied into the `.assets` folder of the note `rel`.
fn copied_line(rel: &str, name: &str) -> String {
    let stem = Path::new(rel).file_stem().unwrap().to_string_lossy().into_owned();
    format!("![]({stem}.assets/{name})")
}

/// "Write a note here" on Today, the add row's column open with nothing in it.
fn add_on_today(r: &Rig) {
    r.b.add_here();
    settle(r);
    assert!(matches!(r.b.session().as_ref().map(|s| s.target().clone()), Some(Target::New { .. })));
}

/// A picture attached to a note not created yet creates it at once, the picture's line after the text typed so far.
/// The session is on that note from then on, and the column shows what was written, the picture in it.
#[test]
fn attaching_to_a_note_not_created_yet_creates_it_with_the_picture() {
    let (_d, root, r) = edit_rig(|root| today_note(root, "a.md", "09:00", "first"));
    let copies = crate::attach::Held::new(&r.st);
    r.b.set_copier(copies.copier());
    let src = tempfile::tempdir().unwrap();
    add_on_today(&r);
    typed(&r, "hi");
    let before = note_files(&root);
    // The window never waits for it: it goes to the copy thread, never to the I/O worker (held here: a save sent to it
    // would wait).
    let hold = r.st.io.hold();
    r.b.attach_pictures(vec![picture_in(src.path(), "p.png")], Landing::AfterCaret);
    assert_eq!(r.st.io.queued(), 0, "nothing sent to the I/O worker");
    assert_eq!(copies.len(), 1, "the creation is on the copy thread");
    assert!(notes_since(&root, &before).is_empty(), "not made yet");
    assert_eq!(phase(&r), Some(Phase::Saving));
    drop(hold);
    copies.land(&r.b);
    let new = notes_since(&root, &before);
    assert_eq!(new.len(), 1, "created at once: {new:?}");
    let line = copied_line(&new[0], "p.png");
    assert_eq!(body(&root, &new[0]), format!("hi\n\n{line}"));
    let target = r.b.session().as_ref().map(|s| s.target().clone());
    assert!(matches!(&target, Some(Target::Note { note, .. }) if note.rel_path == new[0]), "{target:?}");
    assert_eq!(phase(&r), Some(Phase::Idle));
    settle(&r);
    assert_eq!(r.b.column().joined(), format!("hi\n\n{line}"), "the column takes what was written");
    assert!(pieces(&r).contains(&(1, line)), "{:?}", pieces(&r));
    r.b.tick(60_000);
    assert_eq!(notes_since(&root, &before).len(), 1, "nothing left to save");
}

/// A new note with nothing typed and a picture is created: the picture's line alone.
#[test]
fn a_blank_new_note_with_a_picture_is_created() {
    let (_d, root, r) = edit_rig(|root| today_note(root, "a.md", "09:00", "first"));
    let copies = crate::attach::Held::new(&r.st);
    r.b.set_copier(copies.copier());
    let src = tempfile::tempdir().unwrap();
    add_on_today(&r);
    let before = note_files(&root);
    r.b.attach_pictures(vec![picture_in(src.path(), "p.png")], Landing::AfterCaret);
    copies.land(&r.b);
    let new = notes_since(&root, &before);
    assert_eq!(new.len(), 1, "{new:?}");
    let line = copied_line(&new[0], "p.png");
    assert_eq!(body(&root, &new[0]), line);
    assert!(matches!(r.b.session().as_ref().map(|s| s.target().clone()), Some(Target::Note { .. })));
    settle(&r);
    assert_eq!(r.b.column().joined(), line);
}

/// A picture attached to a note on disk is copied off the main thread, and its line goes in when the copy lands: after
/// the caret's line, as one undo step; one that couldn't be copied raises its notice. Without an edit, nothing.
#[test]
fn a_picture_attached_to_a_note_being_edited_lands_after_the_caret() {
    let (_d, root, r) = edit_rig(|root| today_note(root, "a.md", "09:00", "first\nsecond"));
    let copies = crate::attach::Held::new(&r.st);
    r.b.set_copier(copies.copier());
    let src = tempfile::tempdir().unwrap();
    r.b.attach_pictures(vec![picture_in(src.path(), "p.png")], Landing::AfterCaret);
    assert_eq!(copies.len(), 0, "no edit: nothing");
    enter(&r, "a.md");
    r.win.invoke_focus_run(0, 2);
    settle(&r);
    let gone = PictureSource::File(src.path().join("gone.png"));
    r.b.attach_pictures(vec![picture_in(src.path(), "p.png"), gone], Landing::AfterCaret);
    assert_eq!(r.b.column().joined(), "first\nsecond", "nothing until the copy lands");
    copies.land(&r.b);
    settle(&r);
    let line = copied_line("a.md", "p.png");
    assert_eq!(r.b.column().joined(), format!("first\n{line}\nsecond"));
    assert!(pieces(&r).contains(&(1, line)));
    assert_eq!(status(&r), ("Couldn't attach gone.png · it's gone".to_string(), true));
    assert!(root.join("a.assets/p.png").is_file());
    r.b.tick(1300);
    assert_eq!(body(&root, "a.md"), r.b.column().joined(), "saved as an edit");
}

/// A picture attached while the new note's creation is still out waits for it: once the note is made, it is copied in
/// as to any note being edited, its line after the creation's own.
#[test]
fn pictures_attached_while_a_creation_is_out_land_after_it() {
    let (_d, root, r) = edit_rig(|root| today_note(root, "a.md", "09:00", "first"));
    let copies = crate::attach::Held::new(&r.st);
    r.b.set_copier(copies.copier());
    let src = tempfile::tempdir().unwrap();
    add_on_today(&r);
    typed(&r, "hi");
    let before = note_files(&root);
    r.b.attach_pictures(vec![picture_in(src.path(), "p.png")], Landing::AfterCaret);
    assert_eq!(phase(&r), Some(Phase::Saving), "the creation is out");
    r.b.attach_pictures(vec![picture_in(src.path(), "q.png")], Landing::AfterCaret);
    assert_eq!(copies.len(), 1, "q waits for the note");
    copies.land(&r.b);
    settle(&r);
    let new = notes_since(&root, &before);
    assert_eq!(new.len(), 1, "one note: {new:?}");
    let (p, q) = (copied_line(&new[0], "p.png"), copied_line(&new[0], "q.png"));
    assert_eq!(body(&root, &new[0]), format!("hi\n\n{p}"), "made with p");
    assert_eq!(copies.len(), 1, "then q is copied in");
    copies.land(&r.b);
    settle(&r);
    assert_eq!(r.b.column().joined(), format!("hi\n\n{p}\n{q}"));
    r.b.tick(60_000);
    assert_eq!(body(&root, &new[0]), format!("hi\n\n{p}\n{q}"), "q's line after the creation's");
    assert_eq!(notes_since(&root, &before).len(), 1);
}

/// A creation that fails keeps its pictures: the next one carries them (here the debounce's, once the notes folder is
/// back). An edit that ends before one lands says they weren't attached. Unix only: Windows won't rename a folder with
/// the index open in it.
#[cfg(unix)]
#[test]
fn a_failed_creation_keeps_its_pictures_for_the_next() {
    let (d, root, r) = edit_rig(|root| today_note(root, "a.md", "09:00", "first"));
    let copies = crate::attach::Held::new(&r.st);
    r.b.set_copier(copies.copier());
    let src = tempfile::tempdir().unwrap();
    add_on_today(&r);
    typed(&r, "hi");
    let before = note_files(&root);
    r.b.attach_pictures(vec![picture_in(src.path(), "p.png")], Landing::AfterCaret);
    // Esc while it runs waits for it; it fails, and the edit stays, as after a failed save.
    key(&r, &[], K::Escape);
    assert_eq!(status(&r), (ATTACHING.to_string(), false));
    let away = d.path().join("away");
    std::fs::rename(&root, &away).unwrap();
    copies.land(&r.b);
    std::fs::rename(&away, &root).unwrap();
    assert_eq!(status(&r), (BLOCKED.to_string(), true), "the failed creation's line; p is kept, no notice for it");
    assert!(matches!(phase(&r), Some(Phase::Blocked(_))));
    assert!(r.b.editing(), "the edit stays");
    typed(&r, " there");
    r.b.tick(1000 + crate::browse::edit::CREATE_IDLE_MS);
    assert_eq!(copies.len(), 1, "the next creation carries p, on the copy thread");
    copies.land(&r.b);
    let new = notes_since(&root, &before);
    assert_eq!(new.len(), 1, "{new:?}");
    assert_eq!(body(&root, &new[0]), format!("hi there\n\n{}", copied_line(&new[0], "p.png")));
    key(&r, &[], K::Escape);
    // A blank note whose only picture is gone by its creation isn't made; leaving it says the picture wasn't attached.
    add_on_today(&r);
    r.b.attach_pictures(vec![PictureSource::File(src.path().join("gone.png"))], Landing::AfterCaret);
    copies.land(&r.b);
    assert_eq!(status(&r), ("Can't save an empty note".to_string(), true));
    key(&r, &[], K::Escape);
    assert!(!r.b.editing());
    assert_eq!(status(&r), ("Couldn't attach gone.png · it couldn't be copied".to_string(), true));
    assert_eq!(notes_since(&root, &before).len(), 1);
}

/// Leaving the edit of a note on disk (Esc) while a picture is being copied into it waits for the copy (ruling R19): the
/// line says pictures are being attached, and the edit leaves once it lands, its line saved in the note, nothing taken
/// back. The window's close likewise: asked again then.
#[test]
fn leaving_while_pictures_are_copied_into_a_note_waits_for_them() {
    let (_d, root, r) = edit_rig(|root| today_note(root, "a.md", "09:00", "first"));
    let copies = crate::attach::Held::new(&r.st);
    r.b.set_copier(copies.copier());
    let src = tempfile::tempdir().unwrap();
    for (close, name) in [(false, "p.png"), (true, "q.png")] {
        enter(&r, "a.md");
        r.b.attach_pictures(vec![picture_in(src.path(), name)], Landing::AfterCaret);
        if close {
            assert!(!r.b.release_browse(), "not before the picture is in");
        } else {
            key(&r, &[], K::Escape);
        }
        assert_eq!(status(&r), (ATTACHING.to_string(), false), "close {close}");
        assert!(r.b.editing());
        copies.land(&r.b);
        assert!(!r.b.editing(), "the copy is in: the edit leaves");
        assert!(body(&root, "a.md").contains(&copied_line("a.md", name)), "its line saved: {}", body(&root, "a.md"));
        assert_eq!(status(&r), (String::new(), false), "no notice that the note was closed");
        assert_eq!(copies.len(), 0, "nothing taken back");
        let closes: &[Input] = if close { &[Input::BrowseClosed] } else { &[] };
        assert_eq!(*r.inputs.borrow(), closes, "the close is asked again");
    }
}

/// A copy that lands after its edit ended (the window hid, or the app quits, with it out) attaches nothing: its file is
/// taken back, the original stays, the note is as it was, and the notice says why where the hidden window's notices go
/// (the menu-bar icon: ruling R19). The edit, unchanged, keeps no draft; so does a dialog answered once the window hid.
#[test]
fn a_copy_that_lands_after_its_edit_ended_is_taken_back() {
    let (_d, root, r) = edit_rig(|root| today_note(root, "a.md", "09:00", "first"));
    let copies = crate::attach::Held::new(&r.st);
    r.b.set_copier(copies.copier());
    let hidden = Rc::new(RefCell::new(Vec::new()));
    let h = hidden.clone();
    r.b.set_hidden_notice(move |n| h.borrow_mut().push(n.text().to_string()));
    let ways = fake_ways_in(&r);
    ways.hold.set(true);
    let src = tempfile::tempdir().unwrap();
    let PictureSource::File(q) = picture_in(src.path(), "q.png") else { unreachable!() };
    *ways.picks.borrow_mut() = vec![q];
    enter(&r, "a.md");
    key(&r, &[K::Control, K::Shift], "a");
    r.b.attach_pictures(vec![picture_in(src.path(), "p.png")], Landing::AfterCaret);
    r.b.closed();
    assert!(!r.b.editing());
    assert!(crate::service::list_drafts_logic(&r.st).unwrap().is_empty(), "nothing to keep: the edit was as on disk");
    copies.land(&r.b);
    assert!(root.join("a.assets/p.png").is_file(), "copied, then");
    assert_eq!(*hidden.borrow(), ["Didn't attach p.png · the note was closed"]);
    assert_eq!(copies.len(), 1, "taking it back runs on the copy thread too");
    copies.land(&r.b);
    assert!(!root.join("a.assets/p.png").exists(), "the copy is gone");
    assert!(src.path().join("p.png").is_file(), "the original stays");
    assert_eq!(body(&root, "a.md"), "first");
    ways.answer();
    assert_eq!(*hidden.borrow(), ["Didn't attach p.png · the note was closed", "Didn't attach q.png · the note was closed"]);
    assert_eq!(copies.len(), 0);
}

/// A copy that lands once the note being edited can't be edited any more attaches nothing: its file is taken back, and
/// the notice says the picture wasn't attached.
#[test]
fn a_copy_into_a_note_that_turned_read_only_is_taken_back() {
    let (_d, root, r) = edit_rig(|root| today_note(root, "a.md", "09:00", "first"));
    let copies = crate::attach::Held::new(&r.st);
    r.b.set_copier(copies.copier());
    let src = tempfile::tempdir().unwrap();
    enter(&r, "a.md");
    r.b.attach_pictures(vec![picture_in(src.path(), "p.png")], Landing::AfterCaret);
    r.win.set_read_only(true);
    copies.land(&r.b);
    assert_eq!(r.b.column().joined(), "first", "nothing went in");
    assert_eq!(status(&r), ("Didn't attach p.png · the note was closed".to_string(), true));
    assert_eq!(copies.len(), 1, "taking it back runs on the copy thread");
    copies.land(&r.b);
    assert!(!root.join("a.assets/p.png").exists(), "the copy is gone");
    assert!(src.path().join("p.png").is_file(), "the original stays");
}

/// Leaving the edit (Esc) while its note is being created with pictures waits for that creation and every copy it
/// queued (a picture attached meanwhile): the line says pictures are being attached (never that the folder isn't
/// responding), and the edit leaves once the last lands, its line in the note. The window's close likewise: asked again
/// then.
#[test]
fn leaving_while_pictures_are_attached_to_a_new_note_waits_for_all_of_them() {
    let (_d, root, r) = edit_rig(|root| today_note(root, "a.md", "09:00", "first"));
    let copies = crate::attach::Held::new(&r.st);
    r.b.set_copier(copies.copier());
    let src = tempfile::tempdir().unwrap();
    let attaching = (ATTACHING.to_string(), false);
    for close in [false, true] {
        add_on_today(&r);
        typed(&r, "hi");
        let before = note_files(&root);
        r.b.attach_pictures(vec![picture_in(src.path(), "p.png")], Landing::AfterCaret);
        r.b.attach_pictures(vec![picture_in(src.path(), "q.png")], Landing::AfterCaret);
        if close {
            assert!(!r.b.release_browse(), "not before the pictures are in");
        } else {
            key(&r, &[], K::Escape);
        }
        assert_eq!(status(&r), attaching, "close {close}");
        assert!(r.b.editing());
        copies.land(&r.b);
        assert!(r.b.editing(), "the note is made; q is still being copied");
        assert_eq!(status(&r), attaching);
        copies.land(&r.b);
        assert!(!r.b.editing(), "q is in: the edit leaves");
        let new = notes_since(&root, &before);
        assert_eq!(new.len(), 1, "{new:?}");
        let (p, q) = (copied_line(&new[0], "p.png"), copied_line(&new[0], "q.png"));
        assert_eq!(body(&root, &new[0]), format!("hi\n\n{p}\n{q}"), "q's line saved");
        assert_eq!(status(&r), (String::new(), false), "no notice that the note was closed");
        assert_eq!(copies.len(), 0, "nothing taken back");
        let closes: &[Input] = if close { &[Input::BrowseClosed] } else { &[] };
        assert_eq!(*r.inputs.borrow(), closes, "the close is asked again");
    }
}

/// Any other action that would finish the edit while its note is being created with pictures (another page, another
/// row) is refused, under the line that says so; the edit stays once it lands, and the line goes. A background one (the
/// note `open_note` asked for, arriving) is refused with no line, and no leave once it lands.
#[test]
fn other_actions_while_pictures_are_attached_to_a_new_note_are_refused() {
    let (_d, _root, r) = edit_rig(|root| today_note(root, "a.md", "09:00", "first"));
    let copies = crate::attach::Held::new(&r.st);
    r.b.set_copier(copies.copier());
    let src = tempfile::tempdir().unwrap();
    let selected = |r: &Rig| r.b.model().selected().map(|x| x.key.clone());
    add_on_today(&r);
    typed(&r, "hi");
    r.b.attach_pictures(vec![picture_in(src.path(), "p.png")], Landing::AfterCaret);
    r.b.open_page(Page::Tag("work".into()));
    assert_eq!(r.b.current(), Page::Today, "refused");
    assert_eq!(status(&r), (ATTACHING.to_string(), false));
    let a = r.b.model().rows()[row_of_note(&r, "a.md")].key.clone();
    r.b.select(Some(&a));
    assert_ne!(selected(&r), Some(a.clone()), "refused");
    copies.land(&r.b);
    assert!(r.b.editing(), "the edit stays: nothing asked to leave it once the note was made");
    assert_eq!(status(&r), (String::new(), false), "the line goes");
    assert!(matches!(r.b.session().as_ref().map(|s| s.target().clone()), Some(Target::Note { .. })));
    key(&r, &[], K::Escape);
    assert!(!r.b.editing());
    // In the background.
    let found = r.b.model().note(&a).cloned().expect("a's note");
    add_on_today(&r);
    typed(&r, "two");
    r.b.attach_pictures(vec![picture_in(src.path(), "q.png")], Landing::AfterCaret);
    r.b.note_found(Some(found));
    assert!(r.b.editing(), "refused");
    assert_eq!(status(&r), (String::new(), false), "quietly");
    copies.land(&r.b);
    assert!(r.b.editing(), "and no leave once it lands");
    assert_ne!(selected(&r), Some(a));
}

// ---- "Attach Picture…" and a paste while a block is edited (`attach_picture`, `paste_pictures`)

/// Stand-ins for the dialog and the pasteboard, set on the rig.
fn fake_ways_in(r: &Rig) -> Rc<crate::attach::FakeWaysIn> {
    let ways = Rc::new(crate::attach::FakeWaysIn::default());
    r.b.set_ways_in(ways.ways_in());
    ways
}

/// ⌘V in the block being edited: image data on the pasteboard is attached after the caret's line, and nothing is typed;
/// text pastes into the run as ever. Without an edit, the paste is the window's.
#[test]
fn a_paste_in_the_block_being_edited_attaches_its_picture_after_the_caret() {
    let (_d, root, r) = edit_rig(|root| today_note(root, "a.md", "09:00", "first\nsecond"));
    let copies = crate::attach::Held::new(&r.st);
    r.b.set_copier(copies.copier());
    let ways = fake_ways_in(&r);
    let png = crate::thumbs::test_png(40, 20);
    *ways.offer.borrow_mut() = crate::attach::PasteOffer { images: vec![("public.png".into(), png.clone())], ..Default::default() };
    assert!(!r.win.global::<crate::EditorBridge>().invoke_paste_pictures(), "no edit");
    enter(&r, "a.md");
    r.win.invoke_focus_run(0, 2);
    settle(&r);
    key(&r, &[K::Control], "v");
    assert_eq!((copies.len(), r.b.column().joined().as_str()), (1, "first\nsecond"), "nothing typed; the copy is out");
    copies.land(&r.b);
    settle(&r);
    let name = format!("pasted-1-{}.png", &blake3::hash(&png).to_hex()[..6]);
    let line = copied_line("a.md", &name);
    assert_eq!(r.b.column().joined(), format!("first\n{line}\nsecond"));
    assert_eq!(std::fs::read(root.join("a.assets").join(&name)).unwrap(), png);
    // "first" copied, then pasted with text on the pasteboard: the run's own paste.
    r.win.invoke_focus_run(0, 0);
    settle(&r);
    for _ in 0..5 {
        key(&r, &[K::Shift], K::RightArrow);
    }
    key(&r, &[K::Control], "c");
    *ways.offer.borrow_mut() = crate::attach::PasteOffer { has_text: true, ..Default::default() };
    r.win.invoke_focus_run(0, 5);
    settle(&r);
    key(&r, &[K::Control], "v");
    assert_eq!(r.b.column().joined(), format!("firstfirst\n{line}\nsecond"));
    assert_eq!(copies.len(), 0);
}

/// ⌘⇧A while a block is edited: the dialog, its pictures attached after the caret's line and the rest counted. Without
/// an edit, no dialog.
#[test]
fn attach_picture_picks_pictures_for_the_block_being_edited() {
    let (_d, _root, r) = edit_rig(|root| today_note(root, "a.md", "09:00", "first\nsecond"));
    let copies = crate::attach::Held::new(&r.st);
    r.b.set_copier(copies.copier());
    let ways = fake_ways_in(&r);
    let src = tempfile::tempdir().unwrap();
    let PictureSource::File(p) = picture_in(src.path(), "p.png") else { unreachable!() };
    let pdf = src.path().join("paper.pdf");
    std::fs::write(&pdf, b"%PDF").unwrap();
    *ways.picks.borrow_mut() = vec![pdf, p];
    key(&r, &[K::Control, K::Shift], "a");
    assert_eq!(ways.asked.get(), 0, "no edit: no dialog");
    enter(&r, "a.md");
    r.win.invoke_focus_run(0, 2);
    settle(&r);
    key(&r, &[K::Control, K::Shift], "a");
    assert_eq!(ways.asked.get(), 1);
    assert_eq!(status(&r), ("Didn't attach 1 file · it isn't a picture".to_string(), true));
    assert_eq!(copies.len(), 1);
    copies.land(&r.b);
    settle(&r);
    assert_eq!(r.b.column().joined(), format!("first\n{}\nsecond", copied_line("a.md", "p.png")));
}

// ---- Files dragged from Finder (`drop_files`)

/// Files dropped on the window from Finder while a block is edited: the pictures land at the boundary the drop line
/// showed last (here the column's top: the pointer is above it), and the rest are counted. With no edit, nothing.
#[test]
fn files_dropped_while_a_block_is_edited_land_where_the_drop_line_showed() {
    let (_d, _root, r) = edit_rig(|root| today_note(root, "a.md", "09:00", "first\nsecond"));
    let copies = crate::attach::Held::new(&r.st);
    r.b.set_copier(copies.copier());
    let src = tempfile::tempdir().unwrap();
    let PictureSource::File(p) = picture_in(src.path(), "p.png") else { unreachable!() };
    let pdf = src.path().join("paper.pdf");
    std::fs::write(&pdf, b"%PDF").unwrap();
    let before = status(&r);
    r.b.drop_files(vec![pdf.clone(), p.clone()], Landing::AfterCaret);
    assert_eq!((copies.len(), status(&r)), (0, before), "no edit: nothing");
    enter(&r, "a.md");
    r.win.invoke_focus_run(0, 2);
    settle(&r);
    r.win.set_files_y(1.0);
    settle(&r);
    let at = r.b.column().hover_end().expect("the drop line showed");
    r.win.set_files_y(-1.0);
    r.b.drop_files(vec![pdf, p], Landing::Boundary(at));
    assert_eq!(status(&r), ("Didn't attach 1 file · it isn't a picture".to_string(), true));
    assert_eq!(copies.len(), 1);
    copies.land(&r.b);
    settle(&r);
    assert_eq!(r.b.column().joined(), format!("{}\nfirst\nsecond", copied_line("a.md", "p.png")), "at the top, not after the caret's line");
}

// ---- the edited note follows its file (spec "Open notes")

/// An outside change to the note being edited reaches the column as the notes change: merged with what was typed since
/// it opened, the keyboard on the line it was on; autosave then saves the merged text.
#[test]
fn an_edited_block_merges_an_outside_change_and_autosaves_it() {
    let (_d, root, r) = edit_rig(|root| today_note(root, "n.md", "09:00", "first\nsecond\nthird"));
    enter(&r, "n.md");
    typed(&r, " mine");
    let fm = on_disk(&root, "n.md").0.join("\n");
    std::fs::write(root.join("n.md"), format!("{fm}\nfirst, theirs\nsecond\nthird")).unwrap();
    crate::service::index_saved(&r.st, Path::new("n.md")); // as the watcher would
    r.b.notes_changed();
    let merged = "first, theirs\nsecond\nthird mine";
    assert_eq!(r.b.column().joined(), merged);
    assert!(!r.win.get_edit_conflict());
    assert_eq!(phase(&r), Some(Phase::Idle));
    assert_eq!(r.b.column().keyboard(&r.win).map(|(_, _, at)| at), Some(merged.len()), "on the line it was on");
    assert_eq!(body(&root, "n.md"), "first, theirs\nsecond\nthird", "nothing saved yet");
    r.b.tick(1300);
    assert_eq!(body(&root, "n.md"), merged);
    assert!(!r.win.get_edit_conflict());
}

/// As the notes change, the note being edited is stat'ed only, on the I/O worker (`follow_block_logic`): while its file
/// keeps the stamp it was read at, it isn't read again, and the column stays as typed. Once the stamp moves, it's read
/// again.
#[test]
fn an_edited_block_is_read_again_only_when_its_file_changed() {
    let (_d, root, r) = edit_rig(|root| today_note(root, "n.md", "09:00", "first"));
    enter(&r, "n.md");
    typed(&r, " mine");
    let (note, stamp) = match r.b.session().as_ref().map(|s| (s.target().clone(), s.stamp())) {
        Some((Target::Note { note, .. }, stamp)) => (note, stamp),
        other => panic!("not a note's edit: {other:?}"),
    };
    assert!(crate::service::follow_block_logic(&r.st, &note, stamp).is_none(), "not read with nothing changed");
    r.b.notes_changed();
    assert_eq!(r.b.column().joined(), "first mine");
    let fm = on_disk(&root, "n.md").0.join("\n");
    std::fs::write(root.join("n.md"), format!("{fm}\nfirst, theirs")).unwrap();
    let read = crate::service::follow_block_logic(&r.st, &note, stamp).expect("read once its file changed");
    assert_eq!(read.body, "first, theirs");
}

/// A save that meets an outside change merges it first, and saves the merged text: no bar.
#[test]
fn a_block_save_that_meets_an_outside_change_merges_it_first() {
    let (_d, root, r) = edit_rig(|root| today_note(root, "n.md", "09:00", "first\nsecond\nthird"));
    enter(&r, "n.md");
    typed(&r, " mine");
    let fm = on_disk(&root, "n.md").0.join("\n");
    std::fs::write(root.join("n.md"), format!("{fm}\nfirst, theirs\nsecond\nthird")).unwrap();
    r.b.tick(1300);
    assert!(!r.win.get_edit_conflict());
    assert_eq!(body(&root, "n.md"), "first, theirs\nsecond\nthird mine");
    assert_eq!(r.b.column().joined(), "first, theirs\nsecond\nthird mine");
    assert_eq!(phase(&r), Some(Phase::Idle));
}

/// Resolve… on the editor's bar holds the column's text as a copy beside the note, shows the note as it is on disk
/// with the bar gone, and goes to the Conflicts page.
#[test]
fn resolve_on_the_editors_bar_holds_the_text_and_opens_conflicts() {
    let (_d, root, r) = edit_rig(|root| today_note(root, "n.md", "09:00", "first"));
    enter(&r, "n.md");
    typed(&r, " mine");
    let theirs = "---\ncreated: 2026-11-18T09:00:00+01:00\n---\nfirst, theirs";
    std::fs::write(root.join("n.md"), theirs).unwrap();
    r.b.tick(1300);
    assert!(r.win.get_edit_conflict());
    settle(&r);
    element(&r, "Resolve…");
    r.win.invoke_conflict_resolve();
    let held: Vec<PathBuf> = note_files(&root).into_iter().filter(|p| p.to_string_lossy().contains("(notrino conflict ")).collect();
    assert_eq!(held.len(), 1, "{held:?}");
    assert_eq!(body(&root, &held[0].to_string_lossy()), "first mine");
    assert_eq!(std::fs::read_to_string(root.join("n.md")).unwrap(), theirs, "the note isn't touched");
    assert!(!r.win.get_edit_conflict());
    assert!(r.asked().iter().any(|(p, _)| *p == Page::Conflicts), "{:?}", r.asked());
}

/// `n.md` ("first") edited with " mine" typed, its save met by a change made outside: the bar is up.
fn bar_up() -> (tempfile::TempDir, PathBuf, Rig) {
    let (d, root, r) = edit_rig(|root| today_note(root, "n.md", "09:00", "first"));
    enter(&r, "n.md");
    typed(&r, " mine");
    std::fs::write(root.join("n.md"), "---\ncreated: 2026-11-18T09:00:00+01:00\n---\nfirst, theirs").unwrap();
    r.b.tick(1300);
    assert!(r.win.get_edit_conflict());
    settle(&r);
    (d, root, r)
}

/// The held copies Resolve… wrote beside the notes, by path.
fn held_copies(root: &Path) -> Vec<PathBuf> {
    note_files(root).into_iter().filter(|p| p.to_string_lossy().contains("(notrino conflict ")).collect()
}

/// Text typed while a Resolve… hold is out is in no copy: as the hold lands the column keeps it and the bar stays;
/// the hold has the text as it was at the click.
#[test]
fn text_typed_while_a_resolve_is_out_stays_in_the_column() {
    let (_d, root, r) = bar_up();
    let hold = r.st.io.hold();
    r.win.invoke_conflict_resolve();
    typed(&r, " more");
    assert_eq!(r.b.column().joined(), "first mine more");
    drop(hold);
    r.deliver();
    settle(&r);
    assert_eq!(r.b.column().joined(), "first mine more", "what was typed stays");
    assert!(r.win.get_edit_conflict(), "the bar stays");
    let held = held_copies(&root);
    assert_eq!(held.len(), 1, "{held:?}");
    assert_eq!(body(&root, &held[0].to_string_lossy()), "first mine");
}

/// A second Resolve… while the first's hold is out sends nothing; once it lands there is one copy.
#[test]
fn a_second_resolve_while_one_is_out_sends_nothing() {
    let (_d, root, r) = bar_up();
    let hold = r.st.io.hold();
    r.win.invoke_conflict_resolve();
    assert_eq!(r.st.io.queued(), 1, "sent");
    r.win.invoke_conflict_resolve();
    assert_eq!(r.st.io.queued(), 1, "nothing more");
    drop(hold);
    r.deliver();
    settle(&r);
    assert_eq!(held_copies(&root).len(), 1);
    assert!(!r.win.get_edit_conflict(), "it landed: the bar goes");
}

/// Overwrite pressed while a Resolve… hold is out: the hold, landing first, finds the bar's conflict over (the
/// Overwrite's save is out) and leaves the column as it is, never taken back to the file as the hold read it. The
/// Overwrite lands with the column's text; then the Conflicts page the hold asked for opens.
#[test]
fn an_overwrite_while_a_resolve_is_out_keeps_the_column() {
    let (_d, root, r) = bar_up();
    let hops = r.held_hop();
    let hold = r.st.io.hold();
    r.win.invoke_conflict_resolve();
    r.win.invoke_conflict_overwrite();
    assert_eq!(phase(&r), Some(Phase::Saving));
    drop(hold);
    r.st.io.settle();
    let held = hops.recv_timeout(WAIT).expect("the hold's landing");
    held(&r.b);
    assert!(r.b.editing(), "the Overwrite is still out");
    assert_eq!(r.b.column().joined(), "first mine", "the column isn't the file as the hold read it");
    let saved = hops.recv_timeout(WAIT).expect("the Overwrite's landing");
    saved(&r.b);
    assert_eq!(body(&root, "n.md"), "first mine");
    assert!(!r.win.get_edit_conflict());
    assert_eq!(held_copies(&root).len(), 1);
    assert!(!r.b.editing(), "the Conflicts page took it");
    assert!(r.asked().iter().any(|(p, _)| *p == Page::Conflicts), "{:?}", r.asked());
}

// ---- A block's save is sent and nothing waits for it (spec §4): it lands through the hop, and what asked to leave the
// block meanwhile is done once it has.

/// `edit_rig_with`, its saves on a worker of their own (`IoWorker::new`): they land through the hop (`Rig::deliver`).
fn worker_rig_with(prep: impl FnOnce(&Path), f: impl FnOnce(&mut AppState)) -> (tempfile::TempDir, PathBuf, Rig) {
    edit_rig_with(prep, |st| {
        st.io = crate::io_worker::IoWorker::new();
        f(st);
    })
}

/// `worker_rig_with`, the app's state as it opens.
fn worker_rig(prep: impl FnOnce(&Path)) -> (tempfile::TempDir, PathBuf, Rig) {
    worker_rig_with(prep, |_| {})
}

/// `a.md` ("alpha") and `b.md` ("beta") today, on a worker of their own, `a.md` edited with "!" typed.
fn two_blocks() -> (tempfile::TempDir, PathBuf, Rig) {
    let (d, root, r) = worker_rig(|root| {
        today_note(root, "a.md", "09:00", "alpha");
        today_note(root, "b.md", "10:00", "beta");
    });
    enter(&r, "a.md");
    typed(&r, "!");
    (d, root, r)
}

/// The row key of the note `rel`.
fn key_of(r: &Rig, rel: &str) -> String {
    r.b.model().rows()[row_of_note(r, rel)].key.clone()
}

/// The key of the row selected.
fn selected_key(r: &Rig) -> Option<String> {
    r.b.model().selected().map(|x| x.key.clone())
}

/// A block's save is sent, and the window never waits for it: the tick returns at once, with no line (it isn't late),
/// the session `Saving`. It lands through the hop: the file holds the text, and its row is read again.
#[test]
fn a_block_save_never_waits_and_lands_through_the_hop() {
    let (_d, root, r) = worker_rig(|root| today_note(root, "n.md", "09:00", "first"));
    enter(&r, "n.md");
    typed(&r, " mine");
    let hold = r.st.io.hold();
    let t = Instant::now();
    r.b.edit_tick(1300);
    assert!(t.elapsed() < crate::stall::bound(), "waited {:?} (limit {:?})", t.elapsed(), crate::stall::bound());
    assert_eq!(phase(&r), Some(Phase::Saving));
    assert_eq!(status(&r), (String::new(), false));
    assert_eq!(body(&root, "n.md"), "first");
    drop(hold);
    r.deliver();
    assert_eq!(body(&root, "n.md"), "first mine");
    assert_eq!(phase(&r), Some(Phase::Idle));
    assert_eq!(asked_rows(&r).0, [(PathBuf::from("n.md"), true)]);
}

/// Esc on a block with text not saved yet sends its save, and the edit leaves once it lands.
#[test]
fn esc_on_a_dirty_block_leaves_once_its_save_lands() {
    let (_d, root, r) = worker_rig(|root| today_note(root, "n.md", "09:00", "first"));
    enter(&r, "n.md");
    typed(&r, " mine");
    let hold = r.st.io.hold();
    key_esc(&r);
    assert!(r.b.editing() && r.b.column().active(), "not before its save lands");
    assert_eq!(status(&r), (String::new(), false));
    drop(hold);
    r.deliver();
    settle(&r);
    assert!(!r.b.editing() && !r.b.column().active());
    assert_eq!(body(&root, "n.md"), "first mine");
}

/// A click on another block while the one edited has text not saved yet: its save is sent, and the click is done again
/// once it lands, the other block selected then and the edit over.
#[test]
fn a_click_away_is_replayed_once_the_save_lands() {
    let (_d, root, r) = two_blocks();
    let (a, b) = (key_of(&r, "a.md"), key_of(&r, "b.md"));
    let hold = r.st.io.hold();
    r.win.invoke_row_clicked(row_of_note(&r, "b.md") as i32, 1);
    settle(&r);
    assert_eq!(selected_key(&r), Some(a), "not before the save lands");
    assert!(r.b.editing());
    drop(hold);
    r.deliver();
    settle(&r);
    assert_eq!(body(&root, "a.md"), "alpha!");
    assert!(!r.b.editing() && !r.b.column().active());
    assert_eq!(selected_key(&r), Some(b), "the click, done again");
}

/// Text typed after the click and before its save lands cancels the click: the edit goes on, its block selected.
#[test]
fn typing_before_the_save_lands_cancels_the_replay() {
    let (_d, root, r) = two_blocks();
    let a = key_of(&r, "a.md");
    let hold = r.st.io.hold();
    r.win.invoke_row_clicked(row_of_note(&r, "b.md") as i32, 1);
    settle(&r);
    r.b.set_clock(Some(1100));
    typed(&r, "?");
    drop(hold);
    r.deliver();
    settle(&r);
    assert_eq!(body(&root, "a.md"), "alpha!");
    assert!(r.b.editing());
    assert_eq!(r.b.column().joined(), "alpha!?");
    assert_eq!(selected_key(&r), Some(a));
}

/// A save that fails drops what waited for it (a click, then Esc): the blocked line shows, and the edit and the
/// selection stay; once the retry lands, nothing is done again. Unix only (the folder renamed away).
#[cfg(unix)]
#[test]
fn a_failed_save_drops_the_replay_and_keeps_the_edit() {
    let (d, root, r) = two_blocks();
    let a = key_of(&r, "a.md");
    let hold = r.st.io.hold();
    r.win.invoke_row_clicked(row_of_note(&r, "b.md") as i32, 1);
    key_esc(&r);
    let away = d.path().join("away");
    std::fs::rename(&root, &away).unwrap();
    drop(hold);
    r.deliver();
    std::fs::rename(&away, &root).unwrap();
    settle(&r);
    assert_eq!(status(&r), (BLOCKED.to_string(), true));
    assert!(r.b.editing());
    assert_eq!(selected_key(&r), Some(a.clone()));
    assert_eq!(body(&root, "a.md"), "alpha");
    r.b.tick(3000); // the retry, 2 s after the failure
    r.deliver();
    settle(&r);
    assert_eq!(body(&root, "a.md"), "alpha!");
    assert!(r.b.editing(), "nothing done again");
    assert_eq!(selected_key(&r), Some(a));
}

/// A save that meets a change made elsewhere merges on the worker: the column shows what merged, no bar, and the file
/// has it; nothing is left to save.
#[test]
fn a_conflict_merged_on_the_worker_shows_what_merged() {
    let (_d, root, r) = worker_rig(|root| today_note(root, "n.md", "09:00", "first\nsecond\nthird"));
    enter(&r, "n.md");
    typed(&r, " mine");
    changed_outside(&root);
    r.b.edit_tick(1300);
    r.deliver();
    settle(&r);
    let merged = "first, theirs\nsecond\nthird mine";
    assert_eq!(r.b.column().joined(), merged);
    assert!(!r.win.get_edit_conflict());
    assert_eq!(body(&root, "n.md"), merged);
    assert_eq!(phase(&r), Some(Phase::Idle));
    assert!(!r.b.session().as_ref().unwrap().dirty(merged), "nothing left to save");
}

/// Review Focus 3: text typed while a save that merges is out is merged with what landed, never replaced by it. The
/// save writes the merge of what it sent; the column has that and what was typed since, saved next.
#[test]
fn text_typed_while_a_merge_ran_is_merged_with_it() {
    let (_d, root, r) = worker_rig(|root| today_note(root, "n.md", "09:00", "first\nsecond\nthird"));
    enter(&r, "n.md");
    typed(&r, " mine");
    let hold = r.st.io.hold();
    r.b.edit_tick(1300);
    assert_eq!(phase(&r), Some(Phase::Saving));
    r.b.set_clock(Some(1400));
    typed(&r, "X");
    changed_outside(&root);
    drop(hold);
    r.deliver();
    settle(&r);
    assert_eq!(r.b.column().joined(), "first, theirs\nsecond\nthird mineX", "nothing typed is gone");
    assert_eq!(body(&root, "n.md"), "first, theirs\nsecond\nthird mine", "the merge of what was sent");
    assert!(!r.win.get_edit_conflict());
    r.b.tick(1700);
    r.deliver();
    assert_eq!(body(&root, "n.md"), "first, theirs\nsecond\nthird mineX");
    assert_eq!(phase(&r), Some(Phase::Idle));
}

/// A save whose text can't merge with a change made elsewhere (the same line) writes nothing: the bar shows, and the
/// column keeps the text.
#[test]
fn a_conflict_that_cant_merge_shows_the_bar_and_writes_nothing() {
    let (_d, root, r) = worker_rig(|root| today_note(root, "n.md", "09:00", "first\nsecond\nthird"));
    enter(&r, "n.md");
    typed(&r, " mine");
    let fm = on_disk(&root, "n.md").0.join("\n");
    std::fs::write(root.join("n.md"), format!("{fm}\nfirst\nsecond\nthird, theirs")).unwrap();
    let before = std::fs::read_to_string(root.join("n.md")).unwrap();
    r.b.edit_tick(1300);
    r.deliver();
    settle(&r);
    assert!(r.win.get_edit_conflict());
    assert_eq!(phase(&r), Some(Phase::Conflict));
    assert_eq!(std::fs::read_to_string(root.join("n.md")).unwrap(), before);
    assert_eq!(r.b.column().joined(), "first\nsecond\nthird mine");
}

/// A save not landed `timeouts.save` after it was sent shows the stalled line (the poll), and it goes as the save
/// lands.
#[test]
fn the_stalled_line_shows_on_a_block_after_the_limit_and_clears() {
    let short = |st: &mut AppState| st.timeouts.save = Duration::from_millis(100);
    let (_d, root, r) = worker_rig_with(|root| today_note(root, "n.md", "09:00", "first"), short);
    enter(&r, "n.md");
    typed(&r, " mine");
    let hold = r.st.io.hold();
    let (before, limit) = (Instant::now(), r.st.timeouts.save);
    r.b.edit_tick(1300);
    crate::service::poll_stalled();
    // A busy machine can take longer than the limit to get here.
    if before.elapsed() < limit {
        assert_eq!(status(&r), (String::new(), false), "not past its limit yet");
    }
    std::thread::sleep((limit + Duration::from_millis(50)).saturating_sub(before.elapsed()));
    crate::service::poll_stalled();
    assert_eq!(status(&r), ("Notes folder isn't responding · text kept here".to_string(), true));
    drop(hold);
    r.deliver();
    assert_eq!(status(&r), (String::new(), false));
    assert_eq!(body(&root, "n.md"), "first mine");
}

/// A caller in the background (`commit_quietly`) while a save is out is refused; as that save lands, the column's text,
/// changed since, is saved again at once.
#[test]
fn a_quiet_commit_while_a_save_is_out_saves_again_when_it_lands() {
    let (_d, root, r) = worker_rig(|root| today_note(root, "n.md", "09:00", "first"));
    enter(&r, "n.md");
    typed(&r, " mine");
    let hold = r.st.io.hold();
    r.b.edit_tick(1300);
    r.b.set_clock(Some(1400));
    typed(&r, "!");
    assert!(!r.b.commit_quietly());
    drop(hold);
    r.deliver();
    assert_eq!(phase(&r), Some(Phase::Saving), "the second save went out");
    r.deliver();
    assert_eq!(body(&root, "n.md"), "first mine!");
    assert_eq!(phase(&r), Some(Phase::Idle));
    assert!(r.b.editing(), "a background caller isn't done again");
}

/// The window's close asked while a picture was being copied in, handed back as the copy lands with the column's
/// text changed (its line in it): the save is sent, and once it lands the close is asked again, once.
#[test]
fn attach_settled_hands_its_close_back_to_the_save() {
    let (_d, root, r) = worker_rig(|root| today_note(root, "a.md", "09:00", "first"));
    let copies = crate::attach::Held::new(&r.st);
    r.b.set_copier(copies.copier());
    let src = tempfile::tempdir().unwrap();
    enter(&r, "a.md");
    r.b.attach_pictures(vec![picture_in(src.path(), "p.png")], Landing::AfterCaret);
    assert!(!r.b.release_browse(), "not before the picture is in");
    let hold = r.st.io.hold();
    copies.land(&r.b);
    assert!(r.b.editing(), "its save is out");
    assert!(r.inputs.borrow().is_empty());
    drop(hold);
    r.deliver();
    assert!(!r.b.editing());
    assert_eq!(*r.inputs.borrow(), [Input::BrowseClosed]);
    assert!(body(&root, "a.md").contains(&copied_line("a.md", "p.png")), "{}", body(&root, "a.md"));
}

/// The window's hide (or a quit) while a block's save is out keeps its text as a draft and ends the edit; that save
/// landing with just that text takes the draft back: one note, no draft.
#[test]
fn a_late_save_of_an_edit_that_ended_drops_its_draft() {
    let (_d, root, r) = worker_rig(|root| today_note(root, "n.md", "09:00", "first"));
    enter(&r, "n.md");
    typed(&r, " more");
    let hold = r.st.io.hold();
    assert!(r.b.flush_for_exit());
    assert!(!r.b.editing());
    assert_eq!(drafts_here(&r), ["first more"]);
    drop(hold);
    r.deliver();
    assert!(drafts_here(&r).is_empty());
    assert_eq!(body(&root, "n.md"), "first more");
    assert_eq!(note_files(&root).len(), 1);
}

// ---- Phase 2's stall tests (spec §1): each is ignored until the task that fixes its stall; their numbers are in
// `docs/notes/responsiveness.md`.

/// `edit_rig_with`, its saves on a worker of their own (`IoWorker::new`), on `n.md` ("first", "second", "third") and two
/// other notes today.
fn stall_rig() -> (tempfile::TempDir, PathBuf, Rig) {
    let notes = |root: &Path| {
        today_note(root, "n.md", "09:00", "first\nsecond\nthird");
        today_note(root, "o.md", "08:00", "other");
        today_note(root, "p.md", "07:00", "another");
    };
    edit_rig_with(notes, |st| st.io = crate::io_worker::IoWorker::new())
}

/// `n.md` changed outside on its first line.
fn changed_outside(root: &Path) {
    let fm = on_disk(root, "n.md").0.join("\n");
    std::fs::write(root.join("n.md"), format!("{fm}\nfirst, theirs\nsecond\nthird")).unwrap();
}

#[test]
fn stall_folder_browse_save() {
    let (_d, _root, r) = stall_rig();
    enter(&r, "n.md");
    typed(&r, " mine");
    let st = &*r.st;
    crate::stall::on_window("folder_browse_save", || st.hold_notes_folder(), || r.b.edit_tick(1300));
}

#[test]
fn stall_folder_browse_save_conflict_merge() {
    let (_d, root, r) = stall_rig();
    enter(&r, "n.md");
    typed(&r, " mine");
    changed_outside(&root);
    let st = &*r.st;
    crate::stall::on_window("folder_browse_save_conflict_merge", || st.hold_notes_folder(), || r.b.edit_tick(1300));
}

#[test]
fn stall_folder_browse_open() {
    let (_d, _root, r) = stall_rig();
    let key = r.b.model().rows()[row_of_note(&r, "n.md")].key.clone();
    r.b.select(Some(&key));
    settle(&r);
    let st = &*r.st;
    crate::stall::on_window("folder_browse_open", || st.hold_notes_folder(), || r.b.edit_selected());
}

#[test]
fn stall_folder_browse_follow_disk() {
    let (_d, root, r) = stall_rig();
    enter(&r, "n.md");
    changed_outside(&root);
    let st = &*r.st;
    crate::stall::on_window("folder_browse_follow_disk", || st.hold_notes_folder(), || r.b.follow_disk());
}

// ---- A block's open, and the edit following its file, never wait (spec §4): the read goes to the I/O worker and
// lands through the hop.

/// Enter on a block with the I/O worker held: nothing waits, and no editor opens. Once the read lands, the block opens
/// with its note's text.
#[test]
fn a_block_open_never_waits_and_opens_when_its_read_lands() {
    let (_d, _root, r) = worker_rig(|root| today_note(root, "n.md", "09:00", "first"));
    r.b.select(Some(&key_of(&r, "n.md")));
    let hold = r.st.io.hold();
    r.b.edit_selected();
    assert!(!r.b.editing(), "no editor until the read lands");
    assert_eq!(status(&r), (String::new(), false));
    drop(hold);
    r.deliver();
    settle(&r);
    assert!(r.b.editing());
    assert_eq!(r.b.column().joined(), "first");
}

/// Another block selected before the read lands: it's dropped, and no editor opens.
#[test]
fn a_late_browse_open_is_dropped_when_the_block_changed() {
    let (_d, _root, r) = worker_rig(|root| {
        today_note(root, "a.md", "09:00", "alpha");
        today_note(root, "b.md", "10:00", "beta");
    });
    r.b.select(Some(&key_of(&r, "a.md")));
    let hold = r.st.io.hold();
    r.b.edit_selected();
    r.b.select(Some(&key_of(&r, "b.md")));
    drop(hold);
    r.deliver();
    settle(&r);
    assert!(!r.b.editing(), "no editor");
    assert_eq!(selected_key(&r), Some(key_of(&r, "b.md")));
    assert_eq!(status(&r), (String::new(), false));
}

/// "Write a note here" opened before the block's read lands: that edit stays, and the read is dropped.
#[test]
fn a_late_browse_open_is_dropped_when_another_edit_began() {
    let (_d, _root, r) = worker_rig(|root| today_note(root, "a.md", "09:00", "alpha"));
    r.b.select(Some(&key_of(&r, "a.md")));
    let hold = r.st.io.hold();
    r.b.edit_selected();
    add_on_today(&r);
    typed(&r, "new");
    drop(hold);
    r.deliver();
    settle(&r);
    assert!(matches!(r.b.session().as_ref().map(|s| s.target().clone()), Some(Target::New { .. })), "the add row's edit stays");
    assert_eq!(r.b.column().joined(), "new");
}

/// A read not landed by `timeouts.draft` (100 ms here) says the notes folder isn't responding. Once it lands, the block
/// opens, and the line goes.
#[test]
fn a_browse_open_past_1500_ms_says_the_folder_isnt_responding() {
    let short = |st: &mut AppState| st.timeouts.draft = Duration::from_millis(100);
    let (_d, _root, r) = worker_rig_with(|root| today_note(root, "n.md", "09:00", "first"), short);
    r.b.select(Some(&key_of(&r, "n.md")));
    let hold = r.st.io.hold();
    r.b.edit_selected();
    std::thread::sleep(Duration::from_millis(150));
    crate::service::poll_stalled();
    assert_eq!(status(&r), ("Notes folder isn't responding · try again in a moment".into(), true));
    assert!(!r.b.editing());
    drop(hold);
    r.deliver();
    settle(&r);
    assert!(r.b.editing(), "it opens as it lands");
    assert_eq!(status(&r), (String::new(), false), "the folder answered");
}

/// The edit follows its file changed outside: the read lands, and the column shows the outside text.
#[test]
fn follow_disk_applies_when_the_edit_is_as_it_was() {
    let (_d, root, r) = stall_rig();
    enter(&r, "n.md");
    changed_outside(&root);
    // Held: a read done before `follow_disk` gives it its `then` would land in place, here, at once.
    let hold = r.st.io.hold();
    r.b.follow_disk();
    assert_eq!(r.b.column().joined(), "first\nsecond\nthird", "nothing until the read lands");
    drop(hold);
    r.deliver();
    settle(&r);
    assert_eq!(r.b.column().joined(), "first, theirs\nsecond\nthird");
}

/// A follow's read out past the limit an open has (`timeouts.draft`, 50 ms here), but not past a save's: the worker isn't
/// stalled, so a save the user makes meanwhile isn't refused.
#[test]
fn a_follow_out_past_the_open_limit_never_stalls_the_worker() {
    let short = |st: &mut AppState| st.timeouts.draft = Duration::from_millis(50);
    let (_d, root, r) = worker_rig_with(|root| today_note(root, "n.md", "09:00", "first\nsecond\nthird"), short);
    enter(&r, "n.md");
    changed_outside(&root);
    let hold = r.st.io.hold();
    r.b.follow_disk();
    std::thread::sleep(Duration::from_millis(100));
    assert!(!r.st.io.stalled(), "a follow counts no sooner than a save");
    drop(hold);
    r.deliver();
    settle(&r);
    assert_eq!(r.b.column().joined(), "first, theirs\nsecond\nthird");
}

/// A follow's read that lands after a save gave the edit a new base (the save met the change outside and merged it on
/// the worker) is dropped: the column stays as the save left it.
#[test]
fn a_late_follow_disk_is_dropped_on_a_new_base() {
    let (_d, root, r) = stall_rig();
    enter(&r, "n.md");
    let hops = r.held_hop();
    changed_outside(&root);
    let hold = r.st.io.hold();
    r.b.follow_disk();
    typed(&r, " mine");
    r.b.edit_tick(1300);
    assert_eq!(phase(&r), Some(Phase::Saving));
    drop(hold);
    r.st.io.settle();
    let follow = hops.recv_timeout(WAIT).expect("the follow's read landed");
    let save = hops.recv_timeout(WAIT).expect("the save landed");
    save(&r.b);
    settle(&r);
    let saved = r.b.column().joined();
    assert_eq!(saved, "first, theirs\nsecond\nthird mine", "the save merged the change outside");
    assert_eq!(body(&root, "n.md"), saved);
    follow(&r.b);
    settle(&r);
    assert_eq!(r.b.column().joined(), saved, "the column is unchanged");
    assert_eq!(phase(&r), Some(Phase::Idle));
}

/// Typing after an Esc that waited for the save means the user went on: as the save lands (and the next, of the text
/// typed since), the edit stays open.
#[test]
fn typing_after_a_deferred_esc_keeps_the_edit_open() {
    let (_d, root, r) = worker_rig(|root| today_note(root, "n.md", "09:00", "first"));
    enter(&r, "n.md");
    typed(&r, " mine");
    let hold = r.st.io.hold();
    key_esc(&r);
    assert!(r.b.editing(), "Esc waits for the save");
    r.b.set_clock(Some(1100));
    typed(&r, "!");
    drop(hold);
    r.deliver();
    assert!(r.b.editing());
    r.b.tick(1400);
    r.deliver();
    assert_eq!(body(&root, "n.md"), "first mine!");
    assert!(r.b.editing() && r.b.column().active(), "the Esc went with the typing");
}

/// The column emptied while a save is out, then Esc: once that save lands, the edit leaves at once (an emptied note is
/// left as it is on disk), and nothing waits on: a later edit's save leaves nothing.
#[test]
fn a_deferred_esc_with_the_column_emptied_leaves_at_once() {
    let (_d, root, r) = worker_rig(|root| today_note(root, "n.md", "09:00", "first"));
    enter(&r, "n.md");
    typed(&r, " mine");
    let hold = r.st.io.hold();
    r.b.edit_tick(1300);
    assert_eq!(phase(&r), Some(Phase::Saving));
    for _ in 0..r.b.column().joined().len() {
        key(&r, &[], K::Backspace);
    }
    assert_eq!(r.b.column().joined(), "");
    key_esc(&r);
    assert!(r.b.editing(), "Esc waits for the save");
    drop(hold);
    r.deliver();
    assert!(!r.b.editing() && !r.b.column().active(), "blank: it leaves as the save lands");
    assert_eq!(body(&root, "n.md"), "first mine", "the emptied text isn't written");
    // Nothing is left waiting: another edit's save lands, and that edit stays.
    r.b.set_clock(Some(2000));
    enter(&r, "n.md");
    typed(&r, "?");
    r.b.tick(2300);
    r.deliver();
    assert_eq!(body(&root, "n.md"), "first mine?");
    assert!(r.b.editing());
    assert!(r.inputs.borrow().is_empty(), "no close asked");
}

/// Esc, then a click on another block, both before the save lands: the newer one wins, so the click is done.
#[test]
fn esc_then_a_click_on_another_block_lets_the_click_win() {
    let (_d, root, r) = two_blocks();
    let b = key_of(&r, "b.md");
    let hold = r.st.io.hold();
    key_esc(&r);
    r.win.invoke_row_clicked(row_of_note(&r, "b.md") as i32, 1);
    settle(&r);
    assert!(r.b.editing());
    drop(hold);
    r.deliver();
    settle(&r);
    assert_eq!(body(&root, "a.md"), "alpha!");
    assert!(!r.b.editing());
    assert_eq!(selected_key(&r), Some(b), "the click, done again");
}

/// A click on another block, then Esc, both before the save lands: the newer one wins, so the edit leaves and the
/// click isn't done.
#[test]
fn a_click_then_esc_lets_esc_win() {
    let (_d, root, r) = two_blocks();
    let a = key_of(&r, "a.md");
    let hold = r.st.io.hold();
    r.win.invoke_row_clicked(row_of_note(&r, "b.md") as i32, 1);
    settle(&r);
    key_esc(&r);
    assert!(r.b.editing());
    drop(hold);
    r.deliver();
    settle(&r);
    assert_eq!(body(&root, "a.md"), "alpha!");
    assert!(!r.b.editing());
    assert_eq!(selected_key(&r), Some(a), "the click isn't done");
}
