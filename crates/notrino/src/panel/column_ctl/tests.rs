//! Column mode tests: the note-view rig (`note_ctl::tests`), with a picture written beside the note.
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};
use std::sync::Mutex;
use std::time::Duration;

use i_slint_backend_testing::{AccessibleRole, ElementHandle};
use notrino_core::drafts::DraftMode;
use notrino_core::pictures::parse_picture_line;
use slint::{ComponentHandle, Model};

use super::*;
use super::history::{fold_breaks, lf_offset};
use crate::panel::nav::NavKey;
use crate::panel::nav_ctl::Landing;
use crate::panel::note_ctl::tests::{rig, Rig};
use crate::panel::note_ctl::SaveOutcome;
use crate::service::{self, Resolve};

const BODY: &str = "a\n![s](n.assets/s.png)\nb";
const PIC: &str = "![s](n.assets/s.png)";

/// A rig whose one note is `body`, with a 40 x 20 PNG at `n.assets/s.png` beside it. Thumbnails wait in the `Pump`.
fn pic_rig(body: &str) -> (Rig, Pump) {
    let r = rig(&[body]);
    seed_picture(&r, "n.assets/s.png", &png(40, 20));
    let p = pump(&r);
    (r, p)
}

/// Writes `bytes` at `rel` from the folder of the (only) note.
fn seed_picture(r: &Rig, rel: &str, bytes: &[u8]) -> PathBuf {
    let p = note_path(r).parent().unwrap().join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(&p, bytes).unwrap();
    p
}

fn note_path(r: &Rig) -> PathBuf {
    r.d.path().join(r.target(0).rel_path)
}

fn png(w: u32, h: u32) -> Vec<u8> {
    let img = image::RgbaImage::from_fn(w, h, |x, y| image::Rgba([(x * 7) as u8, (y * 13) as u8, ((x ^ y) * 5) as u8, 255]));
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

/// A PNG whose header reads (its size is known) but whose pixels end two bytes into the image data.
fn broken_png(w: u32, h: u32) -> Vec<u8> {
    let mut b = png(w, h);
    let at = b.windows(4).position(|x| x == b"IDAT").unwrap();
    b.truncate(at + 4 + 2);
    b
}

/// Thumbnail deliveries, held until a test runs them: the rig has no event loop.
struct Pump(Receiver<Delivery>);

fn pump(r: &Rig) -> Pump {
    let (tx, rx) = channel();
    let tx = Mutex::new(tx);
    r.note.column().set_hop(move |d| {
        let _ = tx.lock().unwrap().send(d);
    });
    Pump(rx)
}

impl Pump {
    /// Runs the next delivery, as the event loop would. The timeout only guards against a hang.
    fn next(&self, r: &Rig) {
        let d = self.0.recv_timeout(Duration::from_secs(60)).expect("a thumbnail delivery");
        d(&r.note.column(), &r.ui);
        settle();
    }
}

/// Runs the `changed` handlers (and anything due now), as the event loop does between events.
fn settle() {
    i_slint_backend_testing::mock_elapsed_time(Duration::ZERO);
}

/// `(kind, text)` of each row the column shows.
fn rows(r: &Rig) -> Vec<(i32, String)> {
    r.ui.get_pieces().iter().map(|p| (p.kind, p.text.to_string())).collect()
}

fn run(t: &str) -> (i32, String) {
    (0, t.to_string())
}

fn picture(raw: &str) -> (i32, String) {
    (1, raw.to_string())
}

fn row(r: &Rig, i: usize) -> crate::PieceRow {
    r.ui.get_pieces().row_data(i).unwrap()
}

/// Opens the note and lets the column lay out and take the keyboard, editing (`edit`).
fn open(r: &Rig) {
    assert!(r.open(0, false));
    edit(r);
}

/// The note opened reads formatted: a click below its last line starts editing, the keyboard at its end, where it
/// opened. Then the column lays out (its rows exist) and takes the keyboard.
fn edit(r: &Rig) {
    if r.ui.get_note_reading() {
        r.ui.invoke_reading_line_clicked(-1);
    }
    let _ = r.ui.get_column_content_h();
    settle();
}

/// The keyboard to run `i`, caret at byte `at`.
fn focus_run(r: &Rig, i: usize, at: i32) {
    r.ui.invoke_focus_run(i as i32, at);
    let _ = r.ui.get_column_content_h();
    settle();
}

/// The body the note holds on disk.
fn body(r: &Rig) -> String {
    let t = r.target(0);
    service::open_note_by_id_logic(&r.st, &t.rel_path, Some(&t.id)).unwrap().body
}

#[test]
fn a_note_with_a_picture_opens_in_column_mode() {
    let (r, p) = pic_rig(BODY);
    let loaded = body(&r);
    open(&r);
    assert!(r.ui.get_column_mode());
    assert_eq!(rows(&r), [run("a"), picture(PIC), run("b")]);
    let pic = row(&r, 1);
    assert_eq!(pic.label, "s");
    assert_eq!((pic.w, pic.h), (40.0, 20.0), "its own size: the column is wider, the cap taller");
    assert!(!pic.loaded, "a placeholder of its size until the thumbnail arrives");
    assert_eq!(r.text(), loaded, "the editor holds the body, joined back");
    p.next(&r);
    let pic = row(&r, 1);
    assert!(pic.loaded);
    assert_eq!((pic.image.size().width, pic.image.size().height), (40, 20));
}

/// A picture still in the cloud is never read for its size: it shows as a picture block, 4:3 at the column's width,
/// and its thumbnail is asked for (the thumbnail worker's read downloads it). When the thumbnail arrives, the block
/// takes the picture's own size.
#[test]
fn a_picture_in_the_cloud_shows_a_placeholder_block() {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    let (r, p) = pic_rig(BODY);
    let cloud = std::sync::Arc::new(AtomicBool::new(true));
    let c = cloud.clone();
    r.st.store.set_stand_in_check(std::sync::Arc::new(move |abs: &std::path::Path| c.load(SeqCst) && abs.ends_with("s.png")));
    open(&r);
    assert!(r.ui.get_column_mode());
    assert_eq!(rows(&r), [run("a"), picture(PIC), run("b")], "a picture, not its line of text");
    let pic = row(&r, 1);
    assert!(!pic.loaded);
    let width = ColumnUi::column_width(&r.ui);
    let cap = CAP_SHARE * COLUMN_MAX;
    assert!(width > 40.0 && width * 0.75 > cap, "the column is laid out, wider than 4:3 of the cap: {width}");
    assert_eq!((pic.w, pic.h), (cap * 4.0 / 3.0, cap), "4:3, at most the cap tall");
    // With room for it, the placeholder is as wide as the column.
    r.note.column().set_column_max(2.0 * width);
    assert!(r.key(NavKey::Esc));
    open(&r);
    assert_eq!(rows(&r), [run("a"), picture(PIC), run("b")]);
    let pic = row(&r, 1);
    assert_eq!((pic.w, pic.h), (width, width * 3.0 / 4.0), "4:3 at the column's width");
    // The thumbnail worker read the file: it's here now. (The first opening's delivery, if it comes, is dropped.)
    cloud.store(false, SeqCst);
    for _ in 0..2 {
        if !row(&r, 1).loaded {
            p.next(&r);
        }
    }
    let pic = row(&r, 1);
    assert!(pic.loaded);
    assert_eq!((pic.w, pic.h), (40.0, 20.0), "its own size");
    assert_eq!((pic.natural_w, pic.natural_h), (40.0, 20.0));
}

/// A thumbnail from the cache is read without the picture's file, which stays in the cloud: the block takes the
/// thumbnail's size, the picture's shape, rather than staying 4:3 with the thumbnail stretched into it.
#[test]
fn a_cached_thumbnail_of_an_evicted_picture_keeps_its_aspect() {
    let (r, p) = pic_rig(BODY);
    r.st.store.set_stand_in_check(std::sync::Arc::new(|abs: &std::path::Path| abs.ends_with("s.png")));
    open(&r);
    let pic = row(&r, 1);
    assert!(!pic.loaded);
    assert!((pic.w / pic.h - 4.0 / 3.0).abs() < 1e-4, "4:3 till its thumbnail comes: {} x {}", pic.w, pic.h);
    p.next(&r);
    let pic = row(&r, 1);
    assert!(pic.loaded);
    assert_eq!((pic.image.size().width, pic.image.size().height), (40, 20));
    assert_eq!((pic.w, pic.h), (40.0, 20.0), "the thumbnail's size: the picture's shape");
}

#[test]
fn a_note_without_pictures_keeps_the_single_editor() {
    // A picture whose file is missing stays text: no pictures at all.
    let r = rig(&["a\n![s](n.assets/missing.png)\nb"]);
    assert!(r.open(0, false));
    assert!(!r.ui.get_column_mode());
    assert_eq!(r.ui.get_pieces().row_count(), 0);
    assert!(!r.note.column().active());
    r.typed("X");
    assert!(r.text().contains("missing.png") && r.text().ends_with('X'), "{:?}", r.text());
}

#[test]
fn append_mode_keeps_the_single_editor() {
    let (r, _p) = pic_rig(BODY);
    assert!(r.open(0, true));
    assert!(!r.ui.get_column_mode());
    r.typed("later");
    assert_eq!(r.text(), "later");
    assert!(r.key(NavKey::CmdE), "to the edit: the body has a picture");
    assert!(r.ui.get_column_mode());
    assert_eq!(rows(&r), [run("a"), picture(PIC), run("b")]);
    assert!(r.key(NavKey::CmdE), "back to the append");
    assert!(!r.ui.get_column_mode());
    assert_eq!(r.text(), "later");
}

#[test]
fn leaving_without_edits_writes_nothing() {
    let (r, p) = pic_rig(BODY);
    let path = note_path(&r);
    let (bytes, mtime) = (std::fs::read(&path).unwrap(), std::fs::metadata(&path).unwrap().modified().unwrap());
    open(&r);
    p.next(&r);
    assert!(r.ui.get_column_mode());
    assert!(r.key(NavKey::Esc));
    assert!(!r.ui.get_column_mode(), "leaving turns the column off");
    assert_eq!(r.ui.get_pieces().row_count(), 0);
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), mtime);
    assert!(r.drafts().is_empty());
    // A hide from an unchanged note writes no draft either.
    open(&r);
    r.nav.on_hide();
    assert!(r.drafts().is_empty());
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
}

#[test]
fn typing_in_a_run_saves_the_joined_body() {
    let (r, _p) = pic_rig(BODY);
    open(&r);
    focus_run(&r, 2, 1);
    r.typed("c");
    assert_eq!(rows(&r)[2], run("bc"));
    assert_eq!(r.nav.save_note(Resolve::None), Some(SaveOutcome::Hide));
    assert_eq!(body(&r), "a\n![s](n.assets/s.png)\nbc");
}

#[test]
fn the_editor_text_mirrors_the_column() {
    let (r, _p) = pic_rig(BODY);
    open(&r);
    focus_run(&r, 0, 0);
    r.typed("x");
    let c = r.note.column();
    assert_eq!(c.joined(), "xa\n![s](n.assets/s.png)\nb");
    assert_eq!(r.text(), c.joined());
    // The edit took the note view's path: its draft autosave holds the joined text.
    r.note.flush_autosave();
    let cur = std::fs::read_to_string(r.st.drafts_dir().join("draft.md")).unwrap();
    assert!(cur.contains("xa\n![s](n.assets/s.png)\nb"), "{cur:?}");
}

#[test]
fn a_leave_draft_in_column_mode_restores_with_its_pictures() {
    let (r, _p) = pic_rig(BODY);
    open(&r);
    focus_run(&r, 2, 1);
    r.typed("!");
    r.nav.on_hide();
    assert!(!r.ui.get_column_mode(), "the hide left the note");
    let d = r.drafts();
    assert_eq!(d.len(), 1);
    assert_eq!(d[0].mode, DraftMode::Edit);
    assert_eq!(d[0].text, "a\n![s](n.assets/s.png)\nb!", "every picture line is intact");
    assert!(matches!(r.nav.open_draft(&d[0].id), Some(Landing::Note(_))));
    assert!(r.ui.get_column_mode());
    assert_eq!(rows(&r), [run("a"), picture(PIC), run("b!")]);
    assert_eq!(r.text(), "a\n![s](n.assets/s.png)\nb!");
}

/// A column's save meets a change made elsewhere that it can't merge with: nothing is written, and the draft kept of
/// the column's text as the level let go of it stays, its picture line verbatim.
#[test]
fn a_conflict_in_column_mode_writes_nothing_and_keeps_the_text_as_a_draft() {
    let (r, _p) = pic_rig(BODY);
    open(&r);
    focus_run(&r, 2, 1);
    r.typed("c");
    let path = note_path(&r);
    let was = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, format!("{was}external\n")).unwrap();
    assert_eq!(r.nav.save_note(Resolve::None), Some(SaveOutcome::Hide));
    r.land();
    assert_eq!(r.texts(), [crate::toast::EDIT_CONFLICT_HIDDEN]);
    let on_disk = std::fs::read_to_string(&path).unwrap();
    assert!(on_disk.contains("external") && !on_disk.contains("bc"), "nothing was written: {on_disk:?}");
    let d = r.drafts();
    assert!(d.len() == 1 && d[0].text == "a\n![s](n.assets/s.png)\nbc", "{d:?}");
}

#[test]
fn a_picture_that_fails_to_load_becomes_its_text_line() {
    let r = rig(&[BODY]);
    let png = seed_picture(&r, "n.assets/s.png", &broken_png(40, 20));
    assert!(crate::thumbs::image_size(&png).is_some(), "its header reads, so it opens as a picture");
    let p = pump(&r);
    open(&r);
    assert_eq!(rows(&r), [run("a"), picture(PIC), run("b")]);
    p.next(&r);
    assert_eq!(rows(&r), [run(BODY)]);
    assert_eq!(r.text(), BODY, "the body is unchanged");
    assert!(r.key(NavKey::Esc));
    assert!(r.drafts().is_empty(), "nothing to keep");
}

#[test]
fn pictures_are_labeled_images() {
    let (r, _p) = pic_rig(BODY);
    open(&r);
    let found: Vec<ElementHandle> = ElementHandle::find_by_accessible_label(&r.ui, "s").collect();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].accessible_role(), Some(AccessibleRole::Image));
}

#[test]
fn typing_keeps_focus_and_caret_in_the_run() {
    let (r, _p) = pic_rig(BODY);
    open(&r);
    focus_run(&r, 2, 1);
    for ch in ["1", "2", "3", "4", "5"] {
        r.typed(ch);
        settle(); // what runs between two real key presses
    }
    assert_eq!(rows(&r)[2], run("b12345"));
    assert_eq!(r.note.column().focused(&r.ui), Some(2));
    assert_eq!(r.ui.get_run_caret(), 6);
    assert_eq!(r.text(), "a\n![s](n.assets/s.png)\nb12345");
}

// ---- beyond the brief's list: rulings P13, P15, P16 and the shared size rule (P14)

#[test]
fn a_trailing_picture_has_an_empty_run_after_it() {
    let (r, _p) = pic_rig("a\n\n![s](n.assets/s.png)");
    open(&r);
    assert_eq!(rows(&r), [run("a\n"), picture(PIC), run("")]);
    assert_eq!(r.text(), body(&r), "the empty run is the view's: the text is the body");
    assert_eq!(r.note.column().focused(&r.ui), Some(2), "the caret is at the end, as in the single editor");
    r.typed("z");
    assert_eq!(r.text(), format!("{}\nz", body(&r)));
    r.typed("\u{8}"); // Backspace: the run is empty again, and the body is as opened
    assert_eq!(r.text(), body(&r));
}

#[test]
fn a_late_thumbnail_for_the_note_before_is_dropped() {
    let (r, p) = pic_rig(BODY);
    open(&r);
    assert!(r.key(NavKey::Esc));
    open(&r);
    p.next(&r); // the first opening's
    assert!(!row(&r, 1).loaded, "a delivery for the note before changes nothing");
    p.next(&r);
    assert!(row(&r, 1).loaded);
}

#[test]
fn shown_size_takes_the_smallest_limit_and_keeps_the_aspect() {
    assert_eq!(shown_size((400.0, 200.0), None, 600.0, 315.0), (400.0, 200.0), "its own size");
    assert_eq!(shown_size((1200.0, 600.0), None, 600.0, 315.0), (600.0, 300.0), "the column");
    assert_eq!(shown_size((1200.0, 600.0), Some(300), 600.0, 315.0), (300.0, 150.0), "the stored width");
    assert_eq!(shown_size((400.0, 800.0), None, 600.0, 315.0), (157.5, 315.0), "the height cap");
    assert_eq!(shown_size((100.0, 50.0), Some(300), 600.0, 315.0), (100.0, 50.0), "never upscaled");
}

#[test]
fn a_label_is_the_plain_alt_or_else_the_file_stem() {
    let path = std::path::Path::new("/n/n.assets/Pasted image 1.png");
    let l = |line: &str| label(&parse_picture_line(line).unwrap(), path);
    assert_eq!(l("![screenshot 09:42](n.assets/s.png)"), "screenshot 09:42");
    assert_eq!(l(r"![a \[b\] `c`|300](n.assets/s.png)"), "a [b] c");
    assert_eq!(l("![](n.assets/s.png)"), "Pasted image 1");
    assert_eq!(l("![[Pasted image 1.png]]"), "Pasted image 1");
}

/// The top and bottom (window y) of what the column shows, and of run `text`'s editor.
fn spans(r: &Rig, text: &str) -> ((f32, f32), (f32, f32)) {
    let span = |e: &ElementHandle| (e.absolute_position().y, e.absolute_position().y + e.size().height);
    let col = ElementHandle::find_by_element_type_name(&r.ui, "NoteColumn").next().expect("the column");
    let run = ElementHandle::find_by_element_type_name(&r.ui, "EditorView")
        .filter_map(|v| v.query_descendants().match_accessible_role(AccessibleRole::TextInput).find_first())
        .find(|t| t.accessible_value().as_deref() == Some(text))
        .expect("the run");
    (span(&col), span(&run))
}

#[test]
fn the_column_scrolls_as_one_to_keep_the_caret_in_view() {
    let tall = format!("top\n![s](n.assets/s.png)\n{}end", "line\n".repeat(40));
    let last = format!("{}end", "line\n".repeat(40));
    let (r, _p) = pic_rig(&tall);
    open(&r);
    assert!(r.ui.get_column_content_h() > 600.0, "taller than the note view");
    let ((top, bottom), (_, run_bottom)) = spans(&r, &last);
    assert!((bottom - run_bottom).abs() < 12.0, "the caret at the end: the column's bottom shows ({run_bottom} in {top}..{bottom})");
    // To the first run, above the picture: the column scrolls back up.
    focus_run(&r, 0, 0);
    let ((top, _), (run_top, _)) = spans(&r, "top");
    assert!((run_top - top).abs() < 1.0, "the first run shows at the top ({run_top} vs {top})");
    // Typing a new line at the end of the long run follows the caret down again.
    focus_run(&r, 2, last.len() as i32);
    r.typed("\n");
    settle();
    let ((_, bottom), (_, run_bottom)) = spans(&r, &format!("{last}\n"));
    assert!((bottom - run_bottom).abs() < 12.0, "the new line shows ({run_bottom} vs {bottom})");
}

// ---- review round 1: focus across merges, the text-safety paths, no new I/O

#[test]
fn a_merge_while_search_holds_the_keyboard_leaves_it_there() {
    // Search can't open over a note (⌘F is ignored there), so the view is set as the router sets it for search: the
    // search input takes the keyboard. A picture then turns into text, and the keyboard must stay with search.
    let r = rig(&[BODY]);
    seed_picture(&r, "n.assets/s.png", &broken_png(40, 20));
    let p = pump(&r);
    open(&r);
    focus_run(&r, 2, 1);
    r.ui.set_view(2);
    settle();
    p.next(&r);
    assert_eq!(rows(&r), [run(BODY)]);
    r.typed("q");
    assert_eq!(r.ui.get_search_query(), "q", "the keys still go to search");
    assert_eq!(r.text(), BODY, "none went to the column");
    // Back from search, the keyboard returns to the merged run, at the same place in the text.
    r.ui.set_view(3);
    settle();
    r.typed("!");
    assert_eq!(r.text(), format!("{BODY}!"));
}

#[test]
fn a_thumbnail_after_typing_keeps_focus_and_caret_in_the_run() {
    let (r, p) = pic_rig(BODY);
    open(&r);
    focus_run(&r, 2, 1);
    r.typed("xy");
    settle();
    p.next(&r);
    assert!(row(&r, 1).loaded);
    r.typed("z");
    assert_eq!(rows(&r)[2], run("bxyz"));
    assert_eq!(r.note.column().focused(&r.ui), Some(2));
    assert_eq!(r.ui.get_run_caret(), 4);
}

#[test]
fn the_compose_text_comes_back_after_esc_and_after_a_hide() {
    let (r, _p) = pic_rig(BODY);
    r.ui.set_text("my compose text".into());
    open(&r);
    assert!(r.ui.get_column_mode());
    assert!(r.key(NavKey::Esc));
    assert!(!r.ui.get_column_mode());
    assert_eq!(r.text(), "my compose text");
    open(&r);
    focus_run(&r, 2, 1);
    r.typed("c");
    r.nav.on_hide();
    assert!(!r.ui.get_column_mode());
    assert_eq!(r.text(), "my compose text", "back in the editor for the hide's dismissal");
    assert_eq!(r.drafts()[0].text, "a\n![s](n.assets/s.png)\nbc", "the note's text is its draft");
}

/// The note open in a column with "c" typed after its last run, and changed on disk since so that they can't merge:
/// the notes folder's change shows the bar (`NavCtl::notes_changed`).
fn conflicted(r: &Rig) -> PathBuf {
    open(r);
    focus_run(r, 2, 1);
    r.typed("c");
    let path = note_path(r);
    let was = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, format!("{was}external\n")).unwrap();
    r.nav.notes_changed();
    assert!(r.ui.get_note_conflict());
    assert!(r.ui.get_column_mode());
    path
}

#[test]
fn overwrite_from_a_column_writes_its_text() {
    let (r, _p) = pic_rig(BODY);
    let path = conflicted(&r);
    assert_eq!(r.nav.save_note(Resolve::Overwrite), Some(SaveOutcome::Hide));
    assert_eq!(body(&r), "a\n![s](n.assets/s.png)\nbc");
    assert!(!std::fs::read_to_string(path).unwrap().contains("external"));
}

#[test]
fn keep_both_from_a_column_keeps_its_text_as_a_new_note() {
    let (r, _p) = pic_rig(BODY);
    let path = conflicted(&r);
    assert_eq!(r.nav.save_note(Resolve::KeepBoth), Some(SaveOutcome::Hide));
    let original = std::fs::read_to_string(&path).unwrap();
    assert!(original.contains("external") && !original.contains("bc"), "the original is untouched: {original:?}");
    let mut found = Vec::new();
    let mut dirs = vec![r.d.path().to_path_buf()];
    while let Some(d) = dirs.pop() {
        for e in std::fs::read_dir(d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                dirs.push(p);
            } else if p.extension().is_some_and(|x| x == "md") && p != path {
                found.push(std::fs::read_to_string(p).unwrap());
            }
        }
    }
    assert!(found.iter().any(|f| f.contains("a\n![s](n.assets/s.png)\nbc")), "the column's text, its picture line verbatim: {found:?}");
}

#[test]
fn typing_in_a_crlf_note_keeps_it_crlf() {
    let (r, _p) = pic_rig("a\r\n![s](n.assets/s.png)\r\nb");
    let lone_lf = |t: &str| t.match_indices('\n').any(|(i, _)| !t[..i].ends_with('\r'));
    assert!(body(&r).contains("\r\n") && !lone_lf(&body(&r)), "the note is CRLF on disk");
    open(&r);
    assert_eq!(rows(&r), [run("a"), picture(PIC), run("b")], "runs hold \\n");
    focus_run(&r, 2, 1);
    r.typed("\n");
    r.typed("c");
    // A paste that holds CRLF.
    focus_run(&r, 0, 1);
    clipboard(&r, "\r\nz");
    paste(&r);
    assert_eq!(r.text(), "a\r\nz\r\n![s](n.assets/s.png)\r\nb\r\nc");
    assert_eq!(r.nav.save_note(Resolve::None), Some(SaveOutcome::Hide));
    // The store writes the front matter in LF whatever the body (the single editor's save does the same); the body
    // below it is all CRLF.
    let file = std::fs::read_to_string(note_path(&r)).unwrap();
    let (_, below) = file.split_once("\n---\n").unwrap();
    assert!(!lone_lf(below), "every line of the body ends in CRLF: {file:?}");
    assert_eq!(body(&r), "a\r\nz\r\n![s](n.assets/s.png)\r\nb\r\nc");
}

#[test]
fn obsidians_attachment_folder_is_read_only_for_a_bare_name() {
    // Newest first: a bare-name picture twice, a picture by path, no picture line.
    let r = rig(&["plain words", BODY, "a\n![[s.png]]\n![[s.png]]"]);
    seed_picture(&r, "n.assets/s.png", &png(40, 20));
    seed_picture(&r, "s.png", &png(40, 20));
    let reads = || r.note.column().attachment_reads.get();
    for (i, column, want) in [(2, false, 0), (1, true, 0), (0, true, 1)] {
        assert!(r.open(i, false));
        assert_eq!(r.ui.get_column_mode(), column, "note {i}");
        assert_eq!(reads(), want, "note {i}: read once per opening, and only for a bare name");
        assert!(r.key(NavKey::Esc));
    }
}

/// A picture as shown: its file, its `|W`, its label and its file's size in px.
type Shows = (PathBuf, Option<u32>, String, (u32, u32));

/// Each picture the panel shows for the note it has open.
fn panel_pictures(r: &Rig) -> Vec<Shows> {
    if !r.ui.get_column_mode() {
        return Vec::new();
    }
    let scale = r.ui.window().scale_factor();
    let column = r.note.column();
    let shown = column.shown.borrow();
    let pieces = shown.as_ref().map_or(&[][..], |s| s.column.pieces.as_slice());
    let px = |v: f32| (v * scale).round() as u32;
    pieces
        .iter()
        .enumerate()
        .filter_map(|(i, p)| match p {
            Piece::Picture { pic, path, .. } => {
                let row = row(r, i);
                Some((path.clone(), pic.width, row.label.to_string(), (px(row.natural_w), px(row.natural_h))))
            }
            Piece::Text(_) => None,
        })
        .collect()
}

/// The browse window's loader reads pictures by the panel's rule, call for call (`pictures::picture_of`): over one
/// corpus of bodies, its pictures are the picture rows the panel shows, in order.
#[test]
fn the_loader_and_the_panel_agree_on_what_is_a_picture() {
    use crate::browse::model::Item;
    let corpus = [
        "a\n![[s.png]]\nb",
        "a\n![s](n.assets/s.png)\nb",
        "![w|300](n.assets/s.png)\n![[s.png|120]]",
        "```\n![s](n.assets/s.png)\n```\nafter",
        "![r](https://example.com/s.png)\nx",
        "![m](n.assets/missing.png)\nx",
        "a\r\n![s](n.assets/s.png)\nb",
        "![t](n.assets/t.png)\n![s](n.assets/s.png)",
        "plain words",
    ];
    let r = rig(&corpus);
    seed_picture(&r, "n.assets/s.png", &png(40, 20));
    seed_picture(&r, "s.png", &png(30, 10));
    seed_picture(&r, "n.assets/t.png", b"not a picture");
    let mut seen = 0;
    for i in 0..corpus.len() {
        let rel = PathBuf::from(r.target(i).rel_path);
        assert!(r.open(i, false));
        let panel = panel_pictures(&r);
        let note = crate::browse::loader::load_note(&r.st, &rel).unwrap().expect("the note is indexed");
        let loader: Vec<Shows> = note
            .items
            .iter()
            .filter_map(|it| match it {
                Item::Picture(p) => Some((p.path.clone(), p.stored_w, p.label.clone(), p.px)),
                Item::Line(_) => None,
            })
            .collect();
        assert_eq!(loader, panel, "{:?}", corpus[corpus.len() - 1 - i]);
        seen += panel.len();
        assert!(r.key(NavKey::Esc));
    }
    assert_eq!(seen, 5, "the corpus has pictures to agree on");
}

// ---- one undo for the column (Task 5)

/// Two pictures, so the runs are rows 1 and 3.
const TWO: &str = "![s](n.assets/s.png)\na\n![s](n.assets/s.png)\nb";

/// Typing is timed by a clock that stands still until the test moves it (`at`): no test races the pause.
fn freeze(r: &Rig) -> std::time::Instant {
    let t = std::time::Instant::now();
    r.note.column().set_now(t);
    t
}

/// Lays the column out and runs what runs before the next key press (a run's pending focus lands).
fn lay_out(r: &Rig) {
    let _ = r.ui.get_column_content_h();
    settle();
}

/// What ⌘Z runs in column mode (`Ctl::undo_redo`), then what runs before the next key press.
fn undo(r: &Rig) -> bool {
    let done = r.note.column().undo(&r.ui);
    lay_out(r);
    done
}

/// What ⌘⇧Z runs in column mode, then what runs before the next key press.
fn redo(r: &Rig) -> bool {
    let done = r.note.column().redo(&r.ui);
    lay_out(r);
    done
}

/// A change to the pieces through `ColumnCtl::apply`, then what runs before the next key press.
fn apply(r: &Rig, change: impl FnOnce(&mut Column) -> Option<(usize, usize)>) -> bool {
    let done = r.note.column().apply(&r.ui, change);
    lay_out(r);
    done
}

/// The run that has the keyboard, and its caret.
fn caret(r: &Rig) -> (i32, i32) {
    (r.ui.get_focused_run(), r.ui.get_run_caret())
}

#[test]
fn undo_steps_back_through_typing_in_two_runs() {
    let (r, _p) = pic_rig(TWO);
    open(&r);
    let opened = r.text();
    focus_run(&r, 1, 1);
    r.typed("x");
    focus_run(&r, 3, 1);
    r.typed("y");
    assert_eq!(r.text(), "![s](n.assets/s.png)\nax\n![s](n.assets/s.png)\nby");
    assert!(undo(&r));
    assert_eq!(rows(&r), [picture(PIC), run("ax"), picture(PIC), run("b")], "⌘Z takes back the newest typing");
    assert_eq!(r.text(), "![s](n.assets/s.png)\nax\n![s](n.assets/s.png)\nb");
    assert!(undo(&r));
    assert_eq!(rows(&r), [picture(PIC), run("a"), picture(PIC), run("b")]);
    assert_eq!(r.text(), opened);
    assert!(!undo(&r), "nothing older to take back");
    assert!(redo(&r));
    assert_eq!(rows(&r), [picture(PIC), run("ax"), picture(PIC), run("b")], "⌘⇧Z brings the x back");
    assert_eq!(r.text(), "![s](n.assets/s.png)\nax\n![s](n.assets/s.png)\nb");
    // A new edit drops what was taken back.
    r.typed("!");
    assert!(!redo(&r));
    assert_eq!(r.text(), "![s](n.assets/s.png)\nax!\n![s](n.assets/s.png)\nb");
}

#[test]
fn typing_coalesces_until_a_pause() {
    let (r, _p) = pic_rig(BODY);
    open(&r);
    let t = freeze(&r);
    focus_run(&r, 2, 1);
    r.typed("abc");
    r.note.column().set_now(t + Duration::from_millis(1200));
    r.typed("d");
    assert_eq!(rows(&r)[2], run("babcd"));
    assert!(undo(&r));
    assert_eq!(rows(&r)[2], run("babc"), "one ⌘Z takes back what followed the pause");
    assert!(undo(&r));
    assert_eq!(rows(&r)[2], run("b"), "the typing before it is one step");
    assert!(!undo(&r));
}

#[test]
fn a_caret_jump_starts_a_new_step() {
    let (r, _p) = pic_rig(BODY);
    open(&r);
    freeze(&r);
    focus_run(&r, 2, 1);
    r.typed("xy");
    r.typed("\u{8}"); // Backspace at the caret: the same step
    focus_run(&r, 2, 0); // the caret moves within the run
    r.typed("z");
    assert_eq!(rows(&r)[2], run("zbx"));
    assert!(undo(&r));
    assert_eq!(rows(&r)[2], run("bx"));
    assert_eq!(caret(&r), (2, 0), "the caret is where the z was typed");
    assert!(undo(&r));
    assert_eq!(rows(&r)[2], run("b"));
    assert_eq!(caret(&r), (2, 1));
}

#[test]
fn a_visit_to_another_run_starts_a_new_step() {
    let (r, _p) = pic_rig(BODY);
    open(&r);
    freeze(&r);
    focus_run(&r, 2, 1);
    r.typed("x");
    focus_run(&r, 0, 0);
    focus_run(&r, 2, 2); // back, the caret where the typing left it
    r.typed("y");
    assert!(undo(&r));
    assert_eq!(rows(&r)[2], run("bx"));
    assert!(undo(&r));
    assert_eq!(rows(&r)[2], run("b"));
}

#[test]
fn undo_restores_focus_and_caret() {
    let (r, _p) = pic_rig(BODY);
    open(&r);
    freeze(&r);
    focus_run(&r, 0, 1);
    r.typed("xy");
    focus_run(&r, 2, 0);
    r.typed("z");
    assert_eq!(caret(&r), (2, 1));
    assert!(undo(&r));
    assert_eq!(rows(&r), [run("axy"), picture(PIC), run("b")]);
    assert_eq!(caret(&r), (2, 0), "back where the z was typed");
    assert_eq!(r.note.column().focused(&r.ui), Some(2));
    assert!(undo(&r));
    assert_eq!(rows(&r), [run("a"), picture(PIC), run("b")]);
    assert_eq!(caret(&r), (0, 1), "the keyboard follows the step to the run it was in");
    assert!(redo(&r));
    assert_eq!(rows(&r), [run("axy"), picture(PIC), run("b")]);
    assert_eq!(caret(&r), (0, 3), "after the typing brought back");
    // The keys go where the caret is.
    r.typed("!");
    assert_eq!(rows(&r), [run("axy!"), picture(PIC), run("b")]);
    assert_eq!(r.text(), "axy!\n![s](n.assets/s.png)\nb");
}

#[test]
fn undo_to_the_opened_body_leaves_nothing_to_save() {
    let (r, _p) = pic_rig(BODY);
    let path = note_path(&r);
    let (bytes, mtime) = (std::fs::read(&path).unwrap(), std::fs::metadata(&path).unwrap().modified().unwrap());
    let draft = r.st.drafts_dir().join("draft.md");
    open(&r);
    // An edit's Save button is on while the note can be written, edited or not (⌘↩ without edits saves as opened):
    // "nothing to save" is the state at opening.
    let opened_can_save = r.ui.get_can_save();
    focus_run(&r, 2, 1);
    r.typed("c");
    assert!(undo(&r));
    assert_eq!(r.text(), body(&r));
    assert_eq!(r.ui.get_can_save(), opened_can_save);
    // The undo took the note view's edit path: the typed text's autosave is no longer pending.
    r.note.flush_autosave();
    assert!(!std::fs::read_to_string(&draft).unwrap_or_default().contains("bc"), "no draft of the typed text");
    assert!(r.key(NavKey::Esc));
    assert!(!r.ui.get_column_mode());
    assert_eq!(std::fs::read(&path).unwrap(), bytes, "leaving writes nothing");
    assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), mtime);
    assert!(r.drafts().is_empty(), "and keeps no draft");
}

// ---- beyond the brief's list: ruling P20 and `apply`

#[test]
fn apply_is_one_step_when_the_text_changes() {
    let (r, p) = pic_rig(BODY);
    open(&r);
    p.next(&r);
    focus_run(&r, 2, 1);
    assert!(apply(&r, |col| {
        col.pieces.remove(1);
        Some((1, 1)) // the run that was row 2 is row 1 now
    }));
    assert_eq!(rows(&r), [run("a"), run("b")]);
    assert_eq!(r.text(), "a\nb");
    assert_eq!(caret(&r), (1, 1), "the keyboard where the change put it");
    assert!(r.ui.get_can_save());
    assert!(undo(&r));
    assert_eq!(rows(&r), [run("a"), picture(PIC), run("b")]);
    assert_eq!(r.text(), BODY);
    assert!(row(&r, 1).loaded, "the picture comes back with its thumbnail");
    assert_eq!(caret(&r), (2, 1), "and the keyboard where it was");
    assert!(redo(&r));
    assert_eq!(r.text(), "a\nb");
    assert_eq!(caret(&r), (1, 1), "a redo puts the keyboard where the change put it");
}

#[test]
fn apply_that_changes_only_the_pieces_is_no_step() {
    let (r, _p) = pic_rig(BODY);
    open(&r);
    // As Edit Link and a failed load do: the picture's line becomes text, and the body is the same.
    let line_end = "a\n![s](n.assets/s.png)".len();
    assert!(!apply(&r, |col| {
        col.pieces = vec![Piece::Text(BODY.to_string())];
        Some((0, line_end))
    }));
    assert_eq!(rows(&r), [run(BODY)]);
    assert_eq!(r.text(), BODY);
    assert_eq!(caret(&r), (0, line_end as i32), "the keyboard where the change put it");
    assert!(!undo(&r), "⌘Z never seems to do nothing");
}

#[test]
fn undo_keeps_a_picture_that_failed_to_load_as_text() {
    let r = rig(&[BODY]);
    seed_picture(&r, "n.assets/s.png", &broken_png(40, 20));
    let p = pump(&r);
    open(&r);
    focus_run(&r, 2, 1);
    r.typed("x");
    p.next(&r);
    let typed = format!("{BODY}x");
    assert_eq!(rows(&r), [run(&typed)]);
    assert!(undo(&r));
    assert_eq!(rows(&r), [run(BODY)], "the step's picture comes back as the text it turned into");
    assert_eq!(r.text(), BODY);
    assert!(redo(&r));
    assert_eq!(rows(&r), [run(&typed)]);
}

// ---- fix round 1: merges during a restore, `apply`'s keyboard place, typing after an undo

#[test]
fn undo_and_redo_across_a_merge_keep_the_keyboard_in_place() {
    let r = rig(&[BODY]);
    seed_picture(&r, "n.assets/s.png", &broken_png(40, 20));
    let p = pump(&r);
    open(&r);
    freeze(&r);
    focus_run(&r, 2, 1);
    r.typed("x"); // after the picture
    focus_run(&r, 0, 1);
    r.typed("y"); // before it
    p.next(&r); // the picture can't be read: one run now
    let bx = "a\n![s](n.assets/s.png)\nbx";
    assert_eq!(rows(&r), [run("ay\n![s](n.assets/s.png)\nbx")]);
    // Each step comes back with its picture turned into text again, the keyboard at its place in that text.
    assert!(undo(&r));
    assert_eq!((r.text().as_str(), caret(&r)), (bx, (0, 1)));
    assert!(undo(&r));
    assert_eq!((r.text().as_str(), caret(&r)), (BODY, (0, BODY.len() as i32)), "after the b, where the x went");
    assert!(redo(&r));
    assert_eq!((r.text().as_str(), caret(&r)), (bx, (0, bx.len() as i32)), "after the x");
    assert!(undo(&r));
    assert_eq!((r.text().as_str(), caret(&r)), (BODY, (0, BODY.len() as i32)));
    assert!(redo(&r));
    assert!(redo(&r));
    assert_eq!((r.text().as_str(), caret(&r)), ("ay\n![s](n.assets/s.png)\nbx", (0, 2)), "after the y");
}

#[test]
fn typing_after_an_undo_lands_at_the_restored_caret() {
    let (r, _p) = pic_rig(BODY);
    open(&r);
    freeze(&r);
    focus_run(&r, 2, 1);
    r.typed("xy");
    assert!(undo(&r)); // the rows stay: the run takes its old text in place
    r.typed("z");
    assert_eq!(rows(&r), [run("a"), picture(PIC), run("bz")]);
    assert_eq!(r.text(), "a\n![s](n.assets/s.png)\nbz");
    assert!(!redo(&r), "the typing dropped what was taken back");
}

#[test]
fn typing_after_undoing_a_change_to_the_pieces_lands_at_the_restored_caret() {
    let (r, _p) = pic_rig(BODY);
    open(&r);
    focus_run(&r, 2, 1);
    assert!(apply(&r, |col| {
        col.pieces.remove(1);
        Some((1, 1))
    }));
    assert!(undo(&r)); // the rows are built again, with the picture
    assert_eq!(caret(&r), (2, 1));
    r.typed("z");
    assert_eq!(rows(&r), [run("a"), picture(PIC), run("bz")]);
    assert_eq!(r.text(), "a\n![s](n.assets/s.png)\nbz");
}

#[test]
fn typing_after_an_undo_that_brings_a_picture_back_lands_at_the_restored_caret() {
    let (r, _p) = pic_rig(BODY);
    let png = note_path(&r).parent().unwrap().join("n.assets/s.png");
    open(&r);
    focus_run(&r, 2, 1);
    r.typed("x");
    let bytes = std::fs::read(&png).unwrap();
    std::fs::remove_file(&png).unwrap();
    r.note.column().recheck(&r.ui); // the picture is its line of text
    lay_out(&r);
    assert_eq!(rows(&r), [run("a\n![s](n.assets/s.png)\nbx")]);
    std::fs::write(&png, bytes).unwrap(); // and its file is back before the undo
    assert!(undo(&r)); // the rows are built again, with the picture
    assert_eq!(rows(&r), [run("a"), picture(PIC), run("b")]);
    assert_eq!(caret(&r), (2, 1));
    r.typed("z");
    assert_eq!(rows(&r), [run("a"), picture(PIC), run("bz")]);
    assert_eq!(r.text(), "a\n![s](n.assets/s.png)\nbz");
}

// ---- open full size and the picture menu (Task 6)

/// What opening a picture full size got, in order: the column's preview seam records here instead of
/// `platform::preview`, so no test ever opens a file.
fn previews(r: &Rig) -> std::rc::Rc<std::cell::RefCell<Vec<PathBuf>>> {
    let got = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let g = got.clone();
    r.note.column().set_preview(move |p| g.borrow_mut().push(p.to_path_buf()));
    got
}

/// A point on the `k`-th picture on show, in the window: the image sits 6 px in and 4 px down in its block.
fn picture_point(r: &Rig, k: usize) -> slint::LogicalPosition {
    let block = ElementHandle::find_by_element_type_name(&r.ui, "PictureBlock").nth(k).expect("the picture");
    let (p, s) = (block.absolute_position(), block.size());
    slint::LogicalPosition::new(p.x + 16.0, p.y + s.height / 2.0)
}

fn pointer(r: &Rig, e: slint::platform::WindowEvent) {
    r.ui.window().dispatch_event(e);
}

/// A press and a release of `button` at `at`, with no move between.
fn click(r: &Rig, at: slint::LogicalPosition, button: slint::platform::PointerEventButton) {
    use slint::platform::WindowEvent;
    pointer(r, WindowEvent::PointerMoved { position: at });
    pointer(r, WindowEvent::PointerPressed { position: at, button });
    pointer(r, WindowEvent::PointerReleased { position: at, button });
    lay_out(r);
}

/// ⌥ held while `f` runs.
fn with_alt(r: &Rig, f: impl FnOnce()) {
    use slint::platform::{Key, WindowEvent};
    pointer(r, WindowEvent::KeyPressed { text: Key::Alt.into() });
    f();
    pointer(r, WindowEvent::KeyReleased { text: Key::Alt.into() });
}

const MENU: [&str; 5] = ["Open Full Size", "Open in Preview", "Edit Link", "Reset Size", "Remove from Note"];

/// A right click on the `k`-th picture: its menu opens.
fn menu_on(r: &Rig, k: usize) {
    click(r, picture_point(r, k), slint::platform::PointerEventButton::Right);
    assert!(r.ui.get_menu_open(), "the right click opened the picture menu");
}

/// The picture menu's items on show, top to bottom.
fn menu_items(r: &Rig) -> Vec<&'static str> {
    let mut found: Vec<(f32, &str)> =
        MENU.iter().filter_map(|l| ElementHandle::find_by_accessible_label(&r.ui, l).next().map(|e| (e.absolute_position().y, *l))).collect();
    found.sort_by(|a, b| a.0.total_cmp(&b.0));
    found.into_iter().map(|(_, l)| l).collect()
}

/// Picks `item` from the `k`-th picture's menu (its accessible action, as VoiceOver does): the menu closes.
fn choose(r: &Rig, k: usize, item: &str) {
    menu_on(r, k);
    ElementHandle::find_by_accessible_label(&r.ui, item).next().expect("the menu item").invoke_accessible_default_action();
    lay_out(r);
    assert!(!r.ui.get_menu_open(), "the pick closed the menu");
}

/// The end of BODY's picture line, in the run it makes with the lines around it.
const LINE_END: usize = "a\n![s](n.assets/s.png)".len();

#[test]
fn clicking_a_picture_previews_its_file() {
    let (r, _p) = pic_rig(BODY);
    let png = note_path(&r).parent().unwrap().join("n.assets/s.png");
    let got = previews(&r);
    open(&r);
    click(&r, picture_point(&r, 0), slint::platform::PointerEventButton::Left);
    assert_eq!(*got.borrow(), std::slice::from_ref(&png), "the resolved file");
    assert_eq!(rows(&r), [run("a"), picture(PIC), run("b")], "nothing else changed");
    assert_eq!(r.text(), BODY);
    // The menu's Open Full Size does the same, clicked: the menu opens at the right click, and its items report places
    // in it.
    let at = picture_point(&r, 0);
    menu_on(&r, 0);
    let item = ElementHandle::find_by_accessible_label(&r.ui, "Open Full Size").next().expect("the item");
    let (p, s) = (item.absolute_position(), item.size());
    click(&r, slint::LogicalPosition::new(at.x + p.x + s.width / 2.0, at.y + p.y + s.height / 2.0), slint::platform::PointerEventButton::Left);
    assert!(!r.ui.get_menu_open(), "the click closed the menu");
    assert_eq!(*got.borrow(), [png.clone(), png]);
    assert_eq!(r.text(), BODY);
}

#[test]
fn the_menu_offers_reset_size_only_with_a_width() {
    let (r, _p) = pic_rig("![s|30](n.assets/s.png)\na\n![t](n.assets/s.png)\nb");
    open(&r);
    menu_on(&r, 0);
    assert_eq!(menu_items(&r), MENU, "a stored width: all five, in order");
    r.ui.invoke_close_menu();
    lay_out(&r);
    assert!(!r.ui.get_menu_open());
    menu_on(&r, 1);
    assert_eq!(menu_items(&r), ["Open Full Size", "Open in Preview", "Edit Link", "Remove from Note"], "no width: no Reset Size");
}

#[test]
fn edit_link_shows_the_raw_line_and_reclassifies_on_leave() {
    let (r, _p) = pic_rig(BODY);
    open(&r);
    choose(&r, 0, "Edit Link");
    assert_eq!(rows(&r), [run(BODY)], "the picture is its line, in one run with the lines around it");
    assert_eq!(caret(&r), (0, LINE_END as i32), "the caret at the end of the line");
    assert_eq!(r.text(), BODY, "the text is unchanged");
    // To a file that doesn't exist: it stays text when the caret leaves the line.
    r.typed(&"\u{8}".repeat("s.png)".len()));
    r.typed("missing.png)");
    let missing = "a\n![s](n.assets/missing.png)\nb";
    assert_eq!(r.text(), missing);
    focus_run(&r, 0, 0);
    lay_out(&r);
    assert_eq!(rows(&r), [run(missing)], "stays text");
    // Back on the line, back to the real file: a picture again once the caret leaves.
    focus_run(&r, 0, "a\n![s](n.assets/missing.png)".len() as i32);
    r.typed(&"\u{8}".repeat("missing.png)".len()));
    r.typed("s.png)");
    assert_eq!(rows(&r), [run(BODY)], "text while the caret is on it");
    focus_run(&r, 0, BODY.len() as i32);
    lay_out(&r);
    assert_eq!(rows(&r), [run("a"), picture(PIC), run("b")]);
    assert_eq!(r.text(), BODY);
    assert_eq!(caret(&r), (2, 1), "the caret where it went: after the b");
    r.typed("!");
    assert_eq!(r.text(), format!("{BODY}!"));
}

#[test]
fn reset_size_writes_only_the_width_part() {
    let (r, _p) = pic_rig("a\n![s|300](n.assets/s.png)\nb");
    open(&r);
    assert!(row(&r, 1).has_width);
    choose(&r, 0, "Reset Size");
    assert_eq!(rows(&r), [run("a"), picture(PIC), run("b")]);
    assert!(!row(&r, 1).has_width);
    assert_eq!(r.text(), BODY);
    assert!(undo(&r), "one step");
    assert_eq!(r.text(), "a\n![s|300](n.assets/s.png)\nb");
    assert!(redo(&r));
    assert_eq!(r.nav.save_note(Resolve::None), Some(SaveOutcome::Hide));
    assert_eq!(body(&r), BODY);
}

#[test]
fn remove_from_note_removes_the_line_and_keeps_the_file() {
    let (r, _p) = pic_rig(BODY);
    let png = note_path(&r).parent().unwrap().join("n.assets/s.png");
    open(&r);
    choose(&r, 0, "Remove from Note");
    assert_eq!(rows(&r), [run("a\nb")]);
    assert_eq!(r.text(), "a\nb");
    assert!(png.is_file(), "the image file stays");
    assert_eq!(caret(&r), (0, 2), "the caret where the picture was");
    assert!(undo(&r), "⌘Z");
    assert_eq!(rows(&r), [run("a"), picture(PIC), run("b")], "the line is back, a picture");
    assert_eq!(r.text(), BODY);
    assert!(redo(&r));
    assert_eq!(r.nav.save_note(Resolve::None), Some(SaveOutcome::Hide));
    assert_eq!(body(&r), "a\nb");
    assert!(png.is_file());
}

#[test]
fn alt_click_is_edit_link() {
    let (r, _p) = pic_rig(BODY);
    let got = previews(&r);
    open(&r);
    with_alt(&r, || click(&r, picture_point(&r, 0), slint::platform::PointerEventButton::Left));
    assert_eq!(rows(&r), [run(BODY)]);
    assert_eq!(caret(&r), (0, LINE_END as i32));
    assert!(got.borrow().is_empty(), "nothing opens");
    assert_eq!(r.text(), BODY);
}

// ---- beyond the brief's list: rulings P16, P22, P23, and the edges of the menu's changes

#[test]
fn a_drag_on_a_picture_opens_nothing() {
    use slint::platform::{PointerEventButton, WindowEvent};
    let (r, _p) = pic_rig(BODY);
    let got = previews(&r);
    open(&r);
    let at = picture_point(&r, 0);
    let away = slint::LogicalPosition::new(at.x + 12.0, at.y);
    pointer(&r, WindowEvent::PointerMoved { position: at });
    pointer(&r, WindowEvent::PointerPressed { position: at, button: PointerEventButton::Left });
    pointer(&r, WindowEvent::PointerMoved { position: away });
    pointer(&r, WindowEvent::PointerMoved { position: at });
    pointer(&r, WindowEvent::PointerReleased { position: at, button: PointerEventButton::Left });
    lay_out(&r);
    assert!(got.borrow().is_empty(), "a release after a drag is no click");
    // A small wobble is still a click.
    let near = slint::LogicalPosition::new(at.x + 2.0, at.y + 1.0);
    pointer(&r, WindowEvent::PointerPressed { position: at, button: PointerEventButton::Left });
    pointer(&r, WindowEvent::PointerMoved { position: near });
    pointer(&r, WindowEvent::PointerReleased { position: near, button: PointerEventButton::Left });
    lay_out(&r);
    assert_eq!(got.borrow().len(), 1);
}

#[test]
fn a_picture_whose_file_is_gone_opens_nothing_and_turns_into_text() {
    let (r, _p) = pic_rig(BODY);
    let got = previews(&r);
    open(&r);
    std::fs::remove_file(note_path(&r).parent().unwrap().join("n.assets/s.png")).unwrap();
    click(&r, picture_point(&r, 0), slint::platform::PointerEventButton::Left);
    assert!(got.borrow().is_empty());
    assert_eq!(rows(&r), [run(BODY)], "its line shows, so nothing is hidden");
    assert_eq!(r.text(), BODY);
}

#[test]
fn a_picture_opens_full_size_as_its_accessible_action() {
    let (r, _p) = pic_rig(BODY);
    let got = previews(&r);
    open(&r);
    ElementHandle::find_by_accessible_label(&r.ui, "s").next().expect("the picture").invoke_accessible_default_action();
    assert_eq!(got.borrow().len(), 1);
}

#[test]
fn a_read_only_note_only_opens_its_pictures() {
    let (r, _p) = pic_rig("a\n![s|30](n.assets/s.png)\nb");
    let got = previews(&r);
    open(&r);
    r.ui.set_read_only(true);
    let opened = r.text();
    menu_on(&r, 0);
    let enabled: Vec<bool> = MENU.iter().map(|l| ElementHandle::find_by_accessible_label(&r.ui, l).next().unwrap().accessible_enabled() != Some(false)).collect();
    assert_eq!(enabled, [true, true, false, false, false], "only Open Full Size and Open in Preview");
    r.ui.invoke_close_menu();
    with_alt(&r, || click(&r, picture_point(&r, 0), slint::platform::PointerEventButton::Left));
    let c = r.note.column();
    assert!(!c.edit_link(&r.ui, 1) && !c.reset_size(&r.ui, 1) && !c.remove_picture(&r.ui, 1));
    assert_eq!(rows(&r), [run("a"), picture("![s|30](n.assets/s.png)"), run("b")]);
    assert_eq!(r.text(), opened);
    choose(&r, 0, "Open Full Size");
    assert_eq!(got.borrow().len(), 1);
}

// ---- the viewer: every way of opening a picture hands it the note's pictures; Open in Preview still opens Preview

/// A note of text, picture A, text, then pictures B and C (C labeled by its file's stem).
const ABC: &str = "a\n![A](n.assets/a.png)\nb\n![B](n.assets/b.png)\n![](n.assets/c.png)";

/// A rig whose one note is `ABC`, each of its pictures a 40 x 20 PNG beside it. Thumbnails wait in the `Pump`.
fn abc_rig() -> (Rig, Pump) {
    let r = rig(&[ABC]);
    for f in ["a", "b", "c"] {
        seed_picture(&r, &format!("n.assets/{f}.png"), &png(40, 20));
    }
    let p = pump(&r);
    (r, p)
}

/// `ABC`'s pictures as the viewer gets them, in body order: each file as the column resolves it, and its label.
fn abc_pictures(r: &Rig) -> Vec<ViewPicture> {
    let dir = note_path(r).parent().unwrap().join("n.assets");
    [("A", "a"), ("B", "b"), ("c", "c")].map(|(label, f)| ViewPicture { path: dir.join(format!("{f}.png")), label: label.into() }).to_vec()
}

/// One opening of the viewer: the column's pictures, and the index of the one chosen.
type Viewed = (Vec<ViewPicture>, usize);

/// What the viewer was handed, in order: the column's viewer seam records here.
fn viewers(r: &Rig) -> std::rc::Rc<std::cell::RefCell<Vec<Viewed>>> {
    let got = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let g = got.clone();
    r.note.column().set_viewer(move |pics, i| g.borrow_mut().push((pics, i)));
    got
}

#[test]
fn opening_full_size_hands_the_viewer_the_notes_pictures_and_the_one_chosen() {
    use slint::platform::{Key, PointerEventButton};
    let (r, _p) = abc_rig();
    let (got, previewed) = (viewers(&r), previews(&r));
    open(&r);
    let pics = abc_pictures(&r);
    click(&r, picture_point(&r, 1), PointerEventButton::Left);
    assert_eq!(*got.borrow(), [(pics.clone(), 1)], "a click on B: the note's pictures, B chosen");
    // Space, then Enter, on C selected.
    focus_run(&r, 2, 1);
    press(&r, &[], Key::DownArrow);
    press(&r, &[], Key::DownArrow);
    assert_eq!(r.note.column().selected(), Some(4), "C");
    press(&r, &[], Key::Space);
    press(&r, &[], Key::Return);
    assert_eq!(got.borrow()[1..], [(pics.clone(), 2), (pics.clone(), 2)]);
    assert_eq!(r.text(), ABC, "nothing typed");
    choose(&r, 0, "Open Full Size");
    assert_eq!(got.borrow()[3..], [(pics, 0)], "the menu's Open Full Size on A");
    assert!(previewed.borrow().is_empty(), "nothing opened in Preview");
}

#[test]
fn open_in_preview_still_calls_preview() {
    let (r, _p) = abc_rig();
    let (got, previewed) = (viewers(&r), previews(&r));
    open(&r);
    choose(&r, 1, "Open in Preview");
    assert_eq!(*previewed.borrow(), [abc_pictures(&r)[1].path.clone()], "B's file");
    assert!(got.borrow().is_empty(), "no viewer");
    assert_eq!(r.text(), ABC);
}

#[test]
fn the_menu_offers_open_in_preview_after_open_full_size() {
    let (r, _p) = pic_rig("![s|30](n.assets/s.png)\na\n![t](n.assets/s.png)\nb");
    open(&r);
    menu_on(&r, 0);
    assert_eq!(menu_items(&r)[..2], ["Open Full Size", "Open in Preview"]);
    assert_eq!(r.ui.get_picture_menu_h(), 10.0 + 5.0 * 22.0, "a stored width: five rows");
    r.ui.invoke_close_menu();
    lay_out(&r);
    menu_on(&r, 1);
    assert_eq!(menu_items(&r)[..2], ["Open Full Size", "Open in Preview"]);
    assert_eq!(r.ui.get_picture_menu_h(), 10.0 + 4.0 * 22.0, "no width: four");
    r.ui.invoke_close_menu();
    lay_out(&r);
    r.ui.set_read_only(true);
    menu_on(&r, 0);
    let enabled = |l: &str| ElementHandle::find_by_accessible_label(&r.ui, l).next().unwrap().accessible_enabled() != Some(false);
    assert!(enabled("Open Full Size") && enabled("Open in Preview"), "a note that can't be edited offers both");
}

#[test]
fn a_picture_whose_file_is_gone_opens_no_viewer() {
    let (r, _p) = pic_rig(BODY);
    let got = viewers(&r);
    open(&r);
    std::fs::remove_file(note_path(&r).parent().unwrap().join("n.assets/s.png")).unwrap();
    click(&r, picture_point(&r, 0), slint::platform::PointerEventButton::Left);
    assert!(got.borrow().is_empty());
    assert_eq!(rows(&r), [run(BODY)], "its line shows, so nothing is hidden");
    assert_eq!(r.text(), BODY);
}

#[test]
fn a_picture_whose_file_is_gone_is_left_out_of_the_viewers_pictures() {
    let (r, _p) = abc_rig();
    let got = viewers(&r);
    open(&r);
    let pics = abc_pictures(&r);
    std::fs::remove_file(&pics[1].path).unwrap();
    click(&r, picture_point(&r, 2), slint::platform::PointerEventButton::Left);
    assert_eq!(*got.borrow(), [(vec![pics[0].clone(), pics[2].clone()], 1)], "A and C, C chosen");
}

#[test]
fn typing_after_remove_lands_where_the_picture_was() {
    let (r, _p) = pic_rig(BODY);
    open(&r);
    focus_run(&r, 0, 0);
    choose(&r, 0, "Remove from Note");
    r.typed("x");
    assert_eq!(r.text(), "a\nxb");
}

#[test]
fn removing_a_trailing_picture_keeps_the_run_before_it_a_run() {
    // The view's run after a trailing picture goes when emptied; the run before the picture is text and never does.
    let (r, _p) = pic_rig("![s](n.assets/s.png)\nx\n![s](n.assets/s.png)");
    open(&r);
    choose(&r, 1, "Remove from Note");
    assert_eq!(rows(&r), [picture(PIC), run("x")]);
    assert_eq!(caret(&r), (1, 1));
    r.typed("\u{8}");
    assert_eq!(r.text(), "![s](n.assets/s.png)\n");
    r.typed("z");
    assert_eq!(r.text(), "![s](n.assets/s.png)\nz", "the run still takes the keys");
}

#[test]
fn removing_a_notes_only_picture_leaves_a_run_to_type_in() {
    let (r, _p) = pic_rig(PIC);
    open(&r);
    choose(&r, 0, "Remove from Note");
    assert_eq!(rows(&r), [run("")]);
    assert_eq!(r.text(), "");
    r.typed("z");
    assert_eq!(r.text(), "z");
}

#[test]
fn undo_while_a_link_is_edited_keeps_it_watched() {
    let (r, _p) = pic_rig(BODY);
    open(&r);
    freeze(&r);
    choose(&r, 0, "Edit Link");
    r.typed("x");
    assert_eq!(r.text(), "a\n![s](n.assets/s.png)x\nb");
    assert!(undo(&r));
    assert_eq!(rows(&r), [run(BODY)], "the line, as it was, still text");
    assert_eq!(caret(&r), (0, LINE_END as i32));
    focus_run(&r, 0, 0);
    lay_out(&r);
    assert_eq!(rows(&r), [run("a"), picture(PIC), run("b")], "left: a picture again");
    assert_eq!(r.text(), BODY);
    // ⌘Z goes back to the line being edited (the text is the same: Edit Link and its end are no steps of their own).
    assert!(!undo(&r), "nothing typed is left to take back");
}

#[test]
fn a_link_edited_into_code_stays_text() {
    let body = "a\n\n![s](n.assets/s.png)";
    let (r, _p) = pic_rig(body);
    open(&r);
    choose(&r, 0, "Edit Link");
    assert_eq!(rows(&r), [run(body)]);
    focus_run(&r, 0, "a\n\n".len() as i32);
    r.typed("    "); // indented after a blank line: a code block
    focus_run(&r, 0, 0);
    lay_out(&r);
    assert_eq!(rows(&r), [run("a\n\n    ![s](n.assets/s.png)")]);
}

#[test]
fn a_second_edit_link_leaves_the_first_line() {
    let (r, _p) = pic_rig(TWO);
    open(&r);
    choose(&r, 0, "Edit Link");
    assert_eq!(rows(&r), [run("![s](n.assets/s.png)\na"), picture(PIC), run("b")]);
    // ⌥-click the other picture: the first line is left, a picture again, and the second is edited.
    with_alt(&r, || click(&r, picture_point(&r, 0), slint::platform::PointerEventButton::Left));
    assert_eq!(rows(&r), [picture(PIC), run("a\n![s](n.assets/s.png)\nb")]);
    assert_eq!(caret(&r), (1, "a\n![s](n.assets/s.png)".len() as i32));
    assert_eq!(r.text(), TWO);
}

#[test]
fn edit_link_on_a_trailing_picture_brings_back_the_run_after_it() {
    let body = "a\n![s](n.assets/s.png)";
    let (r, _p) = pic_rig(body);
    open(&r);
    choose(&r, 0, "Edit Link");
    assert_eq!(rows(&r), [run(body)]);
    focus_run(&r, 0, 0);
    lay_out(&r);
    assert_eq!(rows(&r), [run("a"), picture(PIC), run("")]);
    assert_eq!(caret(&r), (0, 0));
    assert_eq!(r.text(), body);
}

// ---- review round 1: the watched line follows its edits, the menu acts on its picture

/// Points BODY's link line, edited as text and with the caret at its end, at a file that doesn't exist, then leaves it:
/// it stays text, watched.
fn break_link_and_leave(r: &Rig) {
    r.typed(&"\u{8}".repeat("s.png)".len()));
    r.typed("missing.png)");
    focus_run(r, 0, 0);
    lay_out(r);
}

#[test]
fn return_at_the_start_of_a_link_line_keeps_watching_it() {
    let (r, _p) = pic_rig(BODY);
    open(&r);
    choose(&r, 0, "Edit Link");
    break_link_and_leave(&r);
    // Return at the start of the line: it moves down one line, and is still the one watched.
    focus_run(&r, 0, 2);
    r.typed("\n");
    assert_eq!(r.text(), "a\n\n![s](n.assets/missing.png)\nb");
    // Fixing its path, then leaving it, makes it a picture again.
    focus_run(&r, 0, "a\n\n![s](n.assets/missing.png)".len() as i32);
    r.typed(&"\u{8}".repeat("missing.png)".len()));
    r.typed("s.png)");
    focus_run(&r, 0, 0);
    lay_out(&r);
    assert_eq!(rows(&r), [run("a\n"), picture(PIC), run("b")]);
    assert_eq!(r.text(), "a\n\n![s](n.assets/s.png)\nb");
}

#[test]
fn deleting_a_link_line_through_its_break_ends_the_watch() {
    // The line after it names a file that doesn't exist yet: text.
    let body = "a\n![s](n.assets/s.png)\n![t](n.assets/t.png)\nb";
    let (r, _p) = pic_rig(body);
    open(&r);
    choose(&r, 0, "Edit Link");
    assert_eq!(rows(&r), [run(body)]);
    // Forward Delete from the line's start through its line break: the next line takes its place.
    focus_run(&r, 0, 2);
    r.typed(&"\u{7f}".repeat(PIC.len() + 1));
    assert_eq!(r.text(), "a\n![t](n.assets/t.png)\nb");
    // Its file appears, and the caret leaves the line: it was never edited as a link, and stays as it is.
    seed_picture(&r, "n.assets/t.png", &png(40, 20));
    focus_run(&r, 0, 0);
    lay_out(&r);
    assert_eq!(rows(&r), [run("a\n![t](n.assets/t.png)\nb")]);
}

#[test]
fn the_menu_acts_on_its_picture_after_the_rows_move() {
    let body = "x\n![bad](n.assets/bad.png)\na\n![one](n.assets/s.png)\nb\n![two](n.assets/s.png)\nc";
    let r = rig(&[body]);
    seed_picture(&r, "n.assets/bad.png", &broken_png(40, 20));
    seed_picture(&r, "n.assets/s.png", &png(40, 20));
    let p = pump(&r);
    open(&r);
    menu_on(&r, 1); // "one", row 3
    // The first picture's thumbnail can't be read (deliveries come in the order asked): it merges with the runs around
    // it, and every row after it moves up two while the menu is open.
    p.next(&r);
    let (one, two) = ("![one](n.assets/s.png)", "![two](n.assets/s.png)");
    assert_eq!(rows(&r), [run("x\n![bad](n.assets/bad.png)\na"), picture(one), run("b"), picture(two), run("c")]);
    assert!(r.ui.get_menu_open());
    ElementHandle::find_by_accessible_label(&r.ui, "Remove from Note").next().unwrap().invoke_accessible_default_action();
    lay_out(&r);
    assert_eq!(rows(&r), [run("x\n![bad](n.assets/bad.png)\na\nb"), picture(two), run("c")], "the picture right-clicked went");
}

#[test]
fn the_menu_does_nothing_once_its_picture_is_gone() {
    let r = rig(&[BODY]);
    seed_picture(&r, "n.assets/s.png", &broken_png(40, 20));
    let p = pump(&r);
    open(&r);
    menu_on(&r, 0);
    p.next(&r); // it can't be read: its line is text now
    assert_eq!(rows(&r), [run(BODY)]);
    ElementHandle::find_by_accessible_label(&r.ui, "Remove from Note").next().unwrap().invoke_accessible_default_action();
    lay_out(&r);
    assert_eq!(rows(&r), [run(BODY)]);
    assert_eq!(r.text(), BODY);
}

#[test]
fn a_watched_line_stays_watched_when_only_rows_after_it_change() {
    let body = "a\n![s](n.assets/s.png)\nb\n![s](n.assets/s.png)\nc";
    let (r, _p) = pic_rig(body);
    open(&r);
    choose(&r, 0, "Edit Link");
    break_link_and_leave(&r);
    // The picture after its run goes: that run grows after the line, which keeps its place.
    choose(&r, 0, "Remove from Note");
    assert_eq!(rows(&r), [run("a\n![s](n.assets/missing.png)\nb\nc")]);
    focus_run(&r, 0, "a\n![s](n.assets/missing.png)".len() as i32);
    r.typed(&"\u{8}".repeat("missing.png)".len()));
    r.typed("s.png)");
    focus_run(&r, 0, 0);
    lay_out(&r);
    assert_eq!(rows(&r), [run("a"), picture(PIC), run("b\nc")], "still watched: a picture once left");
}

#[test]
fn a_watched_line_is_let_go_when_a_row_before_it_goes() {
    // The last run reads as the watched one will once its path is changed.
    let body = "x\n![s](n.assets/s.png)\ny\n![s](n.assets/s.png)\nq\n![m](n.assets/s.png)\n![s](n.assets/s.png)\nq\n![m](n.assets/gone.png)";
    let twin = "q\n![m](n.assets/gone.png)";
    let (r, _p) = pic_rig(body);
    open(&r);
    assert_eq!(rows(&r)[7], run(twin));
    choose(&r, 2, "Edit Link"); // ![m], row 5: it joins the run "q" (row 4)
    assert_eq!(rows(&r)[4], run("q\n![m](n.assets/s.png)"));
    r.typed(&"\u{8}".repeat("s.png)".len()));
    r.typed("gone.png)");
    focus_run(&r, 0, 0);
    lay_out(&r);
    assert_eq!(rows(&r)[4], run(twin), "stays text, watched");
    // The first picture goes: the runs around it become one, and every row after moves up two.
    choose(&r, 0, "Remove from Note");
    assert_eq!(rows(&r), [run("x\ny"), picture(PIC), run(twin), picture(PIC), run(twin)]);
    // gone.png appears. The last run has the watched run's old row, and was never edited as a link: it stays text.
    seed_picture(&r, "n.assets/gone.png", &png(40, 20));
    focus_run(&r, 4, twin.len() as i32);
    focus_run(&r, 0, 0);
    lay_out(&r);
    assert_eq!(rows(&r)[4], run(twin));
}

#[test]
fn typing_after_return_at_the_end_of_a_link_line_lands_on_the_new_line() {
    let (r, _p) = pic_rig(BODY);
    open(&r);
    choose(&r, 0, "Edit Link");
    r.typed("\n"); // the caret leaves the line: a picture again
    lay_out(&r);
    assert_eq!(rows(&r), [run("a"), picture(PIC), run("\nb")]);
    assert_eq!(caret(&r), (2, 0));
    r.typed("x");
    assert_eq!(r.text(), "a\n![s](n.assets/s.png)\nx\nb");
    assert_eq!(rows(&r), [run("a"), picture(PIC), run("x\nb")]);
    assert_eq!(caret(&r), (2, 1));
}

#[test]
fn typing_after_clicking_into_another_run_lands_there() {
    let body = "a\n![s](n.assets/s.png)\nb\n![s](n.assets/s.png)\nc";
    let (r, _p) = pic_rig(body);
    open(&r);
    choose(&r, 0, "Edit Link");
    assert_eq!(rows(&r), [run("a\n![s](n.assets/s.png)\nb"), picture(PIC), run("c")]);
    // A click past the end of the run "c": its caret goes after the c.
    let c = ElementHandle::find_by_element_type_name(&r.ui, "EditorView")
        .filter_map(|v| v.query_descendants().match_accessible_role(AccessibleRole::TextInput).find_first())
        .find(|t| t.accessible_value().as_deref() == Some("c"))
        .expect("the run");
    let (p, s) = (c.absolute_position(), c.size());
    click(&r, slint::LogicalPosition::new(p.x + s.width - 8.0, p.y + 8.0), slint::platform::PointerEventButton::Left);
    lay_out(&r);
    assert_eq!(rows(&r), [run("a"), picture(PIC), run("b"), picture(PIC), run("c")], "the line left: a picture again");
    assert_eq!(caret(&r), (4, 1));
    r.typed("!");
    assert_eq!(r.text(), format!("{body}!"));
    assert_eq!(caret(&r), (4, 2));
}

#[test]
fn removing_the_only_line_of_a_body_ending_in_a_line_break_leaves_one() {
    // Pinned: a column can't hold an empty body that ends in a line break, so one empty line stays.
    let (r, _p) = pic_rig("![s](n.assets/s.png)\n");
    open(&r);
    assert_eq!(r.text(), "![s](n.assets/s.png)\n", "the body keeps its line break");
    choose(&r, 0, "Remove from Note");
    assert_eq!(rows(&r), [run("")]);
    assert_eq!(r.text(), "\n");
}

// ---- the editing tools in a run (Task 7)

#[test]
fn a_replacement_in_the_focused_run_is_one_undo_step_with_the_caret_after_it() {
    let (r, _p) = pic_rig(BODY);
    open(&r);
    freeze(&r);
    focus_run(&r, 2, 1);
    assert_eq!(r.note.column().focused_text(&r.ui), Some((2, "b".to_string())));
    assert!(r.note.column().replace_in_focused(&r.ui, 0..1, "b", "**b**"));
    lay_out(&r);
    assert_eq!(rows(&r)[2], run("**b**"));
    assert_eq!(r.text(), "a\n![s](n.assets/s.png)\n**b**");
    assert_eq!(caret(&r), (2, 5));
    assert!(undo(&r));
    assert_eq!(r.text(), BODY, "one step");
    assert_eq!(caret(&r), (2, 1), "the keyboard where it was");
}

#[test]
fn a_replacement_in_the_empty_run_after_a_trailing_picture_makes_it_a_piece() {
    let (r, _p) = pic_rig("a\n![s](n.assets/s.png)");
    open(&r);
    freeze(&r);
    assert_eq!(r.note.column().focused_text(&r.ui), Some((2, String::new())));
    assert!(r.note.column().replace_in_focused(&r.ui, 0..0, "", "#tag"));
    lay_out(&r);
    assert_eq!(rows(&r), [run("a"), picture(PIC), run("#tag")]);
    assert_eq!(r.text(), "a\n![s](n.assets/s.png)\n#tag");
    assert!(undo(&r));
    assert_eq!(rows(&r), [run("a"), picture(PIC), run("")], "the view's empty run again");
    assert_eq!(r.text(), "a\n![s](n.assets/s.png)");
}

#[test]
fn a_replacement_the_single_editor_would_refuse_changes_nothing() {
    let (r, _p) = pic_rig(BODY);
    open(&r);
    focus_run(&r, 2, 1);
    let c = r.note.column();
    assert!(!c.replace_in_focused(&r.ui, 0..2, "b", "x"), "past the run's text");
    assert!(!c.replace_in_focused(&r.ui, 0..1, "b", "b"), "what is there already");
    assert!(!c.replace_in_focused(&r.ui, 0..1, "b", ""), "nothing");
    assert!(!c.replace_in_focused(&r.ui, 0..1, "b", "a\tb"), "a tab the editor would not take");
    assert!(!c.replace_in_run(&r.ui, 1, 0..0, "", "x"), "a picture's row");
    assert_eq!(r.text(), BODY);
    assert!(!undo(&r), "and no undo step");
}


#[test]
fn opening_a_note_after_another_puts_the_caret_at_the_end_of_its_last_run() {
    // Newest first: B, then A.
    let r = rig(&["a\n![s](n.assets/s.png)\nb", "long first\n![s](n.assets/s.png)\nlonger last run here"]);
    seed_picture(&r, "n.assets/s.png", &png(40, 20));
    let _p = pump(&r);
    assert!(r.open(1, false));
    lay_out(&r);
    assert_eq!(caret(&r), (2, 1), "A: at the end of its last run");
    assert!(r.key(NavKey::Esc));
    assert!(r.open(0, false));
    lay_out(&r);
    assert_eq!(caret(&r), (2, "longer last run here".len() as i32), "B: at the end of its own, not where A's was");
    r.typed("!");
    assert!(r.text().ends_with("here!"), "{:?}", r.text());
}

#[test]
fn a_short_column_sits_at_the_top_of_its_view() {
    let (r, _p) = pic_rig(BODY);
    open(&r);
    let column = ElementHandle::find_by_element_type_name(&r.ui, "NoteColumn").next().expect("the column");
    let first = ElementHandle::find_by_element_type_name(&r.ui, "EditorView").next().expect("run 0");
    assert!(r.ui.get_column_content_h() < column.size().height, "shorter than its view");
    assert_eq!(first.absolute_position().y, column.absolute_position().y, "its first run at the top, as the single editor's text");
}

#[test]
fn a_replacement_whose_text_moved_on_changes_nothing() {
    let (r, _p) = pic_rig(BODY);
    open(&r);
    focus_run(&r, 2, 1);
    assert!(!r.note.column().replace_in_run(&r.ui, 2, 0..1, "x", "y"), "the range holds `b`, not `x`");
    assert_eq!(r.text(), BODY);
    assert!(!undo(&r), "and no undo step");
}

#[test]
fn a_crlf_paste_in_a_run_leaves_the_run_and_the_column_alike() {
    let (r, _p) = pic_rig("a\r\n![s](n.assets/s.png)\r\nb");
    open(&r);
    focus_run(&r, 0, 1);
    // A paste holding CRLF.
    clipboard(&r, "x\r\ny");
    paste(&r);
    assert_eq!(rows(&r)[0], run("ax\ny"), "the run shows the column's text");
    assert_eq!(caret(&r), (0, 4), "the caret after what was pasted");
    assert_eq!(r.note.column().focused_text(&r.ui), Some((0, "ax\ny".to_string())));
    assert_eq!(r.text(), "ax\r\ny\r\n![s](n.assets/s.png)\r\nb");
}

// ---- the keyboard across runs and pictures (Task 8)

/// A key pressed and released (`mods` held around it), as the keyboard sends it, then what runs before the next key.
fn press(r: &Rig, mods: &[slint::platform::Key], key: impl Into<slint::SharedString>) {
    crate::app::key_tests::chord(r.ui.window(), mods, key);
    lay_out(r);
}

#[test]
fn down_from_a_runs_last_line_selects_the_picture_then_enters_the_next_run() {
    use slint::platform::Key;
    let (r, _p) = pic_rig(BODY);
    open(&r);
    let c = r.note.column();
    focus_run(&r, 0, 1);
    press(&r, &[], Key::DownArrow);
    assert_eq!(c.selected(), Some(1), "the picture under the run");
    assert!(row(&r, 1).selected, "its focus ring");
    assert_eq!(r.text(), BODY, "nothing typed");
    press(&r, &[], Key::DownArrow);
    assert_eq!(c.selected(), None);
    assert!(!row(&r, 1).selected);
    assert_eq!(caret(&r), (2, 1), "the next run, under the caret");
    r.typed("x");
    assert_eq!(r.text(), "a\n![s](n.assets/s.png)\nbx");
    // And back: Up from a run's first line selects the picture above it, then enters the run above, as near the
    // caret's place as its line goes.
    press(&r, &[], Key::UpArrow);
    assert_eq!(c.selected(), Some(1));
    press(&r, &[], Key::UpArrow);
    assert_eq!((c.selected(), caret(&r)), (None, (0, 1)));
    r.typed("y");
    assert_eq!(r.text(), "ay\n![s](n.assets/s.png)\nbx");
}

#[test]
fn up_and_down_walk_across_adjacent_pictures() {
    use slint::platform::Key;
    let two = "a\n![s](n.assets/s.png)\n![t](n.assets/s.png)\nb";
    let (r, _p) = pic_rig(two);
    open(&r);
    let c = r.note.column();
    assert_eq!(rows(&r), [run("a"), picture(PIC), picture("![t](n.assets/s.png)"), run("b")]);
    focus_run(&r, 0, 1);
    let mut seen = Vec::new();
    for _ in 0..3 {
        press(&r, &[], Key::DownArrow);
        seen.push((c.selected(), caret(&r).0));
    }
    assert_eq!(seen, [(Some(1), 0), (Some(2), 0), (None, 3)], "one picture, the next, then the run after them");
    assert_eq!(caret(&r), (3, 1), "under the caret");
    seen.clear();
    for _ in 0..3 {
        press(&r, &[], Key::UpArrow);
        seen.push((c.selected(), caret(&r).0));
    }
    assert_eq!(seen, [(Some(2), 3), (Some(1), 3), (None, 0)]);
    assert_eq!(caret(&r), (0, 1), "the run above, at its end");
    assert_eq!(r.text(), two);
}

#[test]
fn up_on_the_first_line_of_the_first_run_stays_in_the_run() {
    use slint::platform::Key;
    let (r, _p) = pic_rig(BODY);
    open(&r);
    focus_run(&r, 0, 1);
    press(&r, &[], Key::UpArrow);
    assert_eq!(r.note.column().selected(), None);
    assert_eq!(caret(&r).0, 0, "the keyboard stays in the run");
    r.typed("!");
    assert!(rows(&r)[0].1.contains('!'), "the keys still go to the run: {:?}", rows(&r));
}

#[test]
fn up_on_a_leading_picture_starts_an_empty_line_before_it() {
    use slint::platform::Key;
    let (r, _p) = pic_rig(TWO);
    open(&r);
    freeze(&r);
    let c = r.note.column();
    focus_run(&r, 1, 0);
    press(&r, &[], Key::UpArrow);
    assert_eq!(c.selected(), Some(0));
    press(&r, &[], Key::UpArrow);
    assert_eq!(rows(&r), [run(""), picture(PIC), run("a"), picture(PIC), run("b")], "a run before it");
    assert_eq!(r.text(), TWO, "the body holds no empty line yet");
    assert_eq!((c.selected(), caret(&r)), (None, (0, 0)));
    r.typed("x");
    assert_eq!(r.text(), format!("x\n{TWO}"), "typed in, it is a line");
    assert!(undo(&r));
    assert_eq!(r.text(), TWO, "⌘Z: the body as it was");
    assert_eq!((rows(&r)[0].clone(), caret(&r)), (run(""), (0, 0)), "the empty line again, the keyboard in it");
    assert!(!undo(&r), "opening the line was no step");
    press(&r, &[], Key::DownArrow);
    assert_eq!(rows(&r), [picture(PIC), run("a"), picture(PIC), run("b")], "left empty, it goes");
    assert!(redo(&r));
    assert_eq!(r.text(), format!("x\n{TWO}"));
}

#[test]
fn the_line_opened_above_a_leading_picture_goes_when_left_empty_and_records_no_edit() {
    use slint::platform::Key;
    let (r, _p) = pic_rig(TWO);
    let draft = r.st.drafts_dir().join("draft.md");
    open(&r);
    let (opened_can_save, opened_draft) = (r.ui.get_can_save(), std::fs::read(&draft).ok());
    let c = r.note.column();
    focus_run(&r, 1, 0);
    press(&r, &[], Key::UpArrow);
    press(&r, &[], Key::UpArrow);
    assert_eq!(rows(&r)[0], run(""));
    // ↓ back onto the picture.
    press(&r, &[], Key::DownArrow);
    assert_eq!(rows(&r), [picture(PIC), run("a"), picture(PIC), run("b")]);
    assert_eq!(c.selected(), Some(0), "the picture, at its row again");
    assert_eq!(r.text(), TWO, "byte for byte");
    assert!(!undo(&r), "no undo step");
    assert_eq!(r.ui.get_can_save(), opened_can_save);
    r.note.flush_autosave();
    assert_eq!(std::fs::read(&draft).ok(), opened_draft, "nothing reached autosave");
    // A click into another run.
    press(&r, &[], Key::UpArrow);
    assert_eq!(rows(&r)[0], run(""));
    focus_run(&r, 4, 1);
    lay_out(&r); // the next turn: the run that took the keyboard is done reporting
    assert_eq!(rows(&r), [picture(PIC), run("a"), picture(PIC), run("b")]);
    assert_eq!(caret(&r), (3, 1), "the keyboard where it went, a row up");
    assert_eq!(r.text(), TWO, "byte for byte");
    assert_eq!(r.ui.get_can_save(), opened_can_save);
    assert!(!undo(&r), "no undo step");
    assert_eq!(caret(&r), (3, 1), "and the keyboard stays");
    r.typed("!");
    assert_eq!(r.text(), format!("{TWO}!"));
    // Esc back from the picture.
    focus_run(&r, 1, 0);
    press(&r, &[], Key::UpArrow);
    press(&r, &[], Key::UpArrow);
    press(&r, &[], Key::DownArrow);
    press(&r, &[], Key::Escape);
    assert_eq!(rows(&r), [picture(PIC), run("a"), picture(PIC), run("b!")]);
    assert_eq!(caret(&r), (1, 0), "back in the run that had the keyboard before the line");
}

#[test]
fn leaving_the_note_from_the_line_opened_above_a_leading_picture_writes_nothing() {
    use slint::platform::Key;
    let (r, _p) = pic_rig(TWO);
    let path = note_path(&r);
    let (bytes, mtime) = (std::fs::read(&path).unwrap(), std::fs::metadata(&path).unwrap().modified().unwrap());
    let to_the_line = || {
        open(&r);
        focus_run(&r, 1, 0);
        press(&r, &[], Key::UpArrow);
        press(&r, &[], Key::UpArrow);
        assert_eq!(caret(&r), (0, 0));
    };
    to_the_line();
    press(&r, &[], Key::Escape);
    assert!(!r.ui.get_column_mode(), "Esc left the note");
    assert_eq!(std::fs::read(&path).unwrap(), bytes, "leaving writes nothing");
    assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), mtime);
    assert!(r.drafts().is_empty(), "and keeps no draft");
    // A hide, likewise.
    to_the_line();
    r.nav.on_hide();
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert!(r.drafts().is_empty());
}

#[test]
fn backspace_after_a_picture_selects_it_and_a_second_backspace_removes_it() {
    use slint::platform::Key;
    let (r, _p) = pic_rig(BODY);
    let png = note_path(&r).parent().unwrap().join("n.assets/s.png");
    open(&r);
    let c = r.note.column();
    focus_run(&r, 2, 0);
    press(&r, &[], Key::Backspace);
    assert_eq!(c.selected(), Some(1));
    assert_eq!(r.text(), BODY, "nothing deleted yet");
    press(&r, &[], Key::Backspace);
    assert_eq!(rows(&r), [run("a\nb")]);
    assert_eq!(r.text(), "a\nb");
    assert_eq!(c.selected(), None);
    assert_eq!(caret(&r), (0, 2), "the caret where the picture was");
    assert!(png.is_file(), "the image file stays");
    assert!(undo(&r), "⌘Z");
    assert_eq!(rows(&r), [run("a"), picture(PIC), run("b")]);
    assert!(!undo(&r), "one step: selecting the picture was none");
    // Backspace inside a run still deletes.
    focus_run(&r, 2, 1);
    press(&r, &[], Key::Backspace);
    assert_eq!(r.text(), "a\n![s](n.assets/s.png)\n");
    assert_eq!(c.selected(), None);
}

#[test]
fn delete_at_the_end_of_a_run_before_a_picture_selects_it_and_a_second_delete_removes_it() {
    use slint::platform::Key;
    let (r, _p) = pic_rig(BODY);
    open(&r);
    let c = r.note.column();
    focus_run(&r, 0, 1);
    press(&r, &[], Key::Delete);
    assert_eq!(c.selected(), Some(1));
    assert_eq!(r.text(), BODY, "nothing deleted yet");
    press(&r, &[], Key::Delete);
    assert_eq!(rows(&r), [run("a\nb")]);
    assert_eq!(r.text(), "a\nb");
    assert!(undo(&r));
    assert_eq!(r.text(), BODY);
    assert!(!undo(&r), "one step");
    // Delete inside a run still deletes.
    focus_run(&r, 0, 0);
    press(&r, &[], Key::Delete);
    assert_eq!(r.text(), "\n![s](n.assets/s.png)\nb");
}

#[test]
fn space_previews_the_selected_picture() {
    use slint::platform::Key;
    let (r, _p) = pic_rig(BODY);
    let png = note_path(&r).parent().unwrap().join("n.assets/s.png");
    let got = previews(&r);
    open(&r);
    let c = r.note.column();
    focus_run(&r, 0, 1);
    press(&r, &[], Key::DownArrow);
    press(&r, &[], Key::Space);
    assert_eq!(*got.borrow(), std::slice::from_ref(&png), "full size");
    assert_eq!(r.text(), BODY, "no space typed");
    assert_eq!(c.selected(), Some(1), "still selected");
    press(&r, &[], Key::Return);
    assert_eq!(*got.borrow(), [png.clone(), png], "Enter too");
    assert_eq!(r.text(), BODY, "no line break typed");
}

#[test]
fn alt_return_on_a_selected_picture_edits_its_link() {
    use slint::platform::Key;
    let (r, _p) = pic_rig(BODY);
    let got = previews(&r);
    open(&r);
    focus_run(&r, 0, 1);
    press(&r, &[], Key::DownArrow);
    press(&r, &[Key::Alt], Key::Return);
    assert_eq!(rows(&r), [run(BODY)], "its line, in one run with the lines around it");
    assert_eq!(caret(&r), (0, LINE_END as i32), "the caret at the end of the line");
    assert_eq!(r.note.column().selected(), None);
    assert!(got.borrow().is_empty(), "nothing opens");
    assert_eq!(r.text(), BODY);
    r.typed("!");
    assert_eq!(r.text(), "a\n![s](n.assets/s.png)!\nb", "the keys go to the line");
}

#[test]
fn typing_with_a_picture_selected_starts_a_line_after_it() {
    use slint::platform::Key;
    // Two adjacent pictures, a run, and a trailing picture (the view's empty run after it).
    let body = "a\n![s](n.assets/s.png)\n![t](n.assets/s.png)\nb\n![u](n.assets/s.png)";
    let (r, _p) = pic_rig(body);
    open(&r);
    freeze(&r);
    let c = r.note.column();
    let (s, t, u) = (PIC, "![t](n.assets/s.png)", "![u](n.assets/s.png)");
    assert_eq!(rows(&r), [run("a"), picture(s), picture(t), run("b"), picture(u), run("")]);
    // Between adjacent pictures: a new run appears between them.
    focus_run(&r, 0, 1);
    press(&r, &[], Key::DownArrow);
    assert_eq!(c.selected(), Some(1));
    r.typed("xy");
    assert_eq!(rows(&r), [run("a"), picture(s), run("xy"), picture(t), run("b"), picture(u), run("")]);
    assert_eq!(r.text(), format!("a\n{s}\nxy\n{t}\nb\n{u}"), "every typed character kept");
    assert_eq!(c.selected(), None);
    assert_eq!(caret(&r), (2, 2), "the keys go on in the new line");
    assert!(undo(&r));
    assert_eq!(r.text(), body, "one step: the new line and what was typed on it");
    assert!(redo(&r));
    // Before a run: a new line at its start.
    focus_run(&r, 2, 2);
    press(&r, &[], Key::DownArrow);
    assert_eq!(c.selected(), Some(3));
    r.typed("z");
    assert_eq!(rows(&r)[4], run("z\nb"));
    assert_eq!(caret(&r), (4, 1));
    // After a trailing picture: the view's run after it takes the line.
    focus_run(&r, 4, 3);
    press(&r, &[], Key::DownArrow);
    assert_eq!(c.selected(), Some(5));
    r.typed("w");
    assert_eq!(rows(&r)[5..], [picture(u), run("w")]);
    assert_eq!(r.text(), format!("a\n{s}\nxy\n{t}\nz\nb\n{u}\nw"));
}

#[test]
fn esc_deselects_before_the_panels_own_esc() {
    use slint::platform::Key;
    let (r, _p) = pic_rig(BODY);
    open(&r);
    let c = r.note.column();
    focus_run(&r, 0, 1);
    press(&r, &[], Key::DownArrow);
    assert_eq!(c.selected(), Some(1));
    // An open panel popup (the ⋯ menu) takes Esc first.
    r.nav.toggle_menu();
    press(&r, &[], Key::Escape);
    assert!(!r.nav.menu_open(), "Esc closed the menu");
    assert_eq!(c.selected(), Some(1), "and only the menu");
    press(&r, &[], Key::Escape);
    assert_eq!(c.selected(), None, "Esc deselects");
    assert!(!row(&r, 1).selected);
    assert!(r.ui.get_column_mode() && r.nav.top_view() == 3, "the note stays");
    assert_eq!(caret(&r), (0, 1), "the keyboard back where it was");
    r.typed("!");
    assert_eq!(r.text(), "a!\n![s](n.assets/s.png)\nb");
    press(&r, &[], Key::Escape);
    assert_ne!(r.nav.top_view(), 3, "then Esc leaves the note, as before");
    assert!(!r.ui.get_column_mode());
}

#[test]
fn a_read_only_note_lets_the_keyboard_select_and_open_a_picture_only() {
    use slint::platform::Key;
    let (r, _p) = pic_rig(BODY);
    let got = previews(&r);
    open(&r);
    r.ui.set_read_only(true);
    let c = r.note.column();
    focus_run(&r, 0, 1);
    press(&r, &[], Key::DownArrow);
    assert_eq!(c.selected(), Some(1));
    r.typed("x");
    press(&r, &[], Key::Backspace);
    press(&r, &[Key::Alt], Key::Return);
    assert_eq!(rows(&r), [run("a"), picture(PIC), run("b")]);
    assert_eq!(r.text(), BODY);
    assert_eq!(c.selected(), Some(1));
    press(&r, &[], Key::Space);
    assert_eq!(got.borrow().len(), 1);
}

#[test]
fn a_picture_the_keyboard_selects_scrolls_into_view() {
    use slint::platform::Key;
    let tall = format!("top\n![s](n.assets/s.png)\n{}end", "line\n".repeat(40));
    let (r, _p) = pic_rig(&tall);
    open(&r);
    // The caret on the long run's first line, at the view's top: the picture over it is scrolled out.
    focus_run(&r, 2, 0);
    let ((top, _), (run_top, _)) = spans(&r, &format!("{}end", "line\n".repeat(40)));
    assert!((run_top - top).abs() < 1.0, "the run's first line at the top ({run_top} vs {top})");
    press(&r, &[], Key::UpArrow);
    assert_eq!(r.note.column().selected(), Some(1));
    let block = ElementHandle::find_by_element_type_name(&r.ui, "PictureBlock").next().expect("the picture");
    assert!((block.absolute_position().y - top).abs() < 1.0, "it shows at the top: {} vs {top}", block.absolute_position().y);
}

#[test]
fn typing_after_the_selected_picture_turned_into_text_lands_in_the_run_that_had_the_keyboard() {
    use slint::platform::Key;
    let (r, _p) = pic_rig(BODY);
    open(&r);
    let c = r.note.column();
    focus_run(&r, 0, 1);
    press(&r, &[], Key::DownArrow);
    assert_eq!(c.selected(), Some(1));
    // Its file goes while it is selected: it is its line of text again, and the column still has the keyboard.
    std::fs::remove_file(note_path(&r).parent().unwrap().join("n.assets/s.png")).unwrap();
    c.recheck(&r.ui);
    lay_out(&r);
    assert_eq!(rows(&r), [run(BODY)]);
    assert_eq!(c.selected(), None);
    r.typed("xy");
    assert_eq!(r.text(), "axy\n![s](n.assets/s.png)\nb", "nothing typed is lost");
    assert_eq!(caret(&r), (0, 3));
}

/// `key` held: pressed, repeated `n` times, released, then what runs before the next key.
fn hold(r: &Rig, key: slint::platform::Key, n: usize) {
    use slint::platform::WindowEvent;
    let w = r.ui.window();
    w.dispatch_event(WindowEvent::KeyPressed { text: key.into() });
    for _ in 0..n {
        w.dispatch_event(WindowEvent::KeyPressRepeated { text: key.into() });
    }
    w.dispatch_event(WindowEvent::KeyReleased { text: key.into() });
    lay_out(r);
}

/// An input method at work, as the platform sends it: the composition `preedit` shows, then `commit` (when given)
/// replaces it.
fn compose(r: &Rig, preedit: &str, commit: Option<&str>) {
    use i_slint_core::input::{InternalKeyEvent, KeyEventType};
    use slint::platform::WindowEvent;
    let w = r.ui.window();
    let update = InternalKeyEvent { event_type: KeyEventType::UpdateComposition, preedit_text: preedit.into(), ..Default::default() };
    w.dispatch_event(WindowEvent::internal(update));
    if let Some(t) = commit {
        let mut done = InternalKeyEvent { event_type: KeyEventType::CommitComposition, ..Default::default() };
        done.key_event.text = t.into();
        w.dispatch_event(WindowEvent::internal(done));
    }
    lay_out(r);
}

#[test]
fn a_composed_character_with_a_picture_selected_starts_a_line_after_it() {
    use slint::platform::Key;
    let (r, _p) = pic_rig(BODY);
    open(&r);
    let c = r.note.column();
    focus_run(&r, 0, 1);
    press(&r, &[], Key::DownArrow);
    // A dead key (⌥e), then the letter that completes it.
    compose(&r, "´", None);
    assert_eq!((c.selected(), r.text()), (Some(1), BODY.to_string()), "nothing yet while it composes");
    compose(&r, "´", Some("é"));
    assert_eq!(rows(&r), [run("a"), picture(PIC), run("é\nb")]);
    assert_eq!(r.text(), "a\n![s](n.assets/s.png)\né\nb");
    assert_eq!((c.selected(), caret(&r)), (None, (2, "é".len() as i32)));
    r.typed("!");
    assert_eq!(r.text(), "a\n![s](n.assets/s.png)\né!\nb", "the keys go on in the new line");
}

#[test]
fn a_paste_with_a_picture_selected_starts_a_line_after_it() {
    use slint::platform::Key;
    let body = "one\ntwo\n![s](n.assets/s.png)\nb";
    let (r, _p) = pic_rig(body);
    open(&r);
    let c = r.note.column();
    // Two lines on the clipboard, copied from the first run.
    r.ui.invoke_select_run(0, 0, 7);
    lay_out(&r);
    press(&r, &[Key::Control], "c");
    focus_run(&r, 0, 7);
    press(&r, &[], Key::DownArrow);
    assert_eq!(c.selected(), Some(1));
    press(&r, &[Key::Control], "v");
    assert_eq!(rows(&r), [run("one\ntwo"), picture(PIC), run("one\ntwo\nb")]);
    assert_eq!(r.text(), "one\ntwo\n![s](n.assets/s.png)\none\ntwo\nb");
    assert_eq!((c.selected(), caret(&r)), (None, (2, 7)));
    assert!(undo(&r));
    assert_eq!(r.text(), body, "one step");
}

#[test]
fn held_keys_never_select_remove_or_open_a_picture() {
    use slint::platform::Key;
    let (r, _p) = pic_rig(BODY);
    let got = previews(&r);
    open(&r);
    let c = r.note.column();
    // A held Backspace deletes up to the run's start, and stops there.
    focus_run(&r, 2, 1);
    hold(&r, Key::Backspace, 3);
    assert_eq!(r.text(), "a\n![s](n.assets/s.png)\n");
    assert_eq!((c.selected(), caret(&r)), (None, (2, 0)));
    // A held Delete deletes up to the end of the run before it, likewise.
    focus_run(&r, 0, 0);
    hold(&r, Key::Delete, 3);
    assert_eq!(r.text(), "\n![s](n.assets/s.png)\n");
    assert_eq!((c.selected(), caret(&r)), (None, (0, 0)));
    // A picture selected: held Space, Return, Backspace and Delete repeat nothing.
    press(&r, &[], Key::DownArrow);
    assert_eq!(c.selected(), Some(1));
    for k in [Key::Space, Key::Return, Key::Backspace, Key::Delete] {
        r.ui.window().dispatch_event(slint::platform::WindowEvent::KeyPressRepeated { text: k.into() });
        lay_out(&r);
    }
    assert!(got.borrow().is_empty(), "no preview");
    assert_eq!(rows(&r), [run(""), picture(PIC), run("")]);
    assert_eq!(c.selected(), Some(1));
}

#[test]
fn up_and_down_keep_the_carets_place_across_a_picture() {
    use slint::platform::Key;
    let body = "xxxx\nxxxxxx\n![s](n.assets/s.png)\nxxxxxx\n![t](n.assets/s.png)\nxx";
    let (r, _p) = pic_rig(body);
    open(&r);
    // Up into a run lands on its last line, under the caret.
    focus_run(&r, 2, 3);
    press(&r, &[], Key::UpArrow);
    press(&r, &[], Key::UpArrow);
    assert_eq!(caret(&r), (0, 5 + 3));
    // Down into a run lands on its first line.
    press(&r, &[], Key::DownArrow);
    press(&r, &[], Key::DownArrow);
    assert_eq!(caret(&r), (2, 3));
    // A shorter line: as near as it goes.
    focus_run(&r, 2, 5);
    press(&r, &[], Key::DownArrow);
    press(&r, &[], Key::DownArrow);
    assert_eq!(caret(&r), (4, 2));
    assert_eq!(r.text(), body);
}

#[test]
fn left_and_right_step_across_a_picture() {
    use slint::platform::Key;
    let (r, _p) = pic_rig(BODY);
    open(&r);
    let c = r.note.column();
    focus_run(&r, 0, 1);
    press(&r, &[], Key::RightArrow);
    assert_eq!(c.selected(), Some(1), "→ at the run's end, just before the picture");
    press(&r, &[], Key::RightArrow);
    assert_eq!((c.selected(), caret(&r)), (None, (2, 0)), "→ on it: the next run's start");
    press(&r, &[], Key::LeftArrow);
    assert_eq!(c.selected(), Some(1), "← at the run's start, just after it");
    press(&r, &[], Key::LeftArrow);
    assert_eq!((c.selected(), caret(&r)), (None, (0, 1)), "← on it: the run before's end");
    assert_eq!(r.text(), BODY);
}

#[test]
fn esc_with_the_keyboard_on_a_picture_turned_into_text_only_gives_the_keyboard_back() {
    use slint::platform::Key;
    let (r, _p) = pic_rig(BODY);
    open(&r);
    let c = r.note.column();
    focus_run(&r, 0, 1);
    press(&r, &[], Key::DownArrow);
    std::fs::remove_file(note_path(&r).parent().unwrap().join("n.assets/s.png")).unwrap();
    c.recheck(&r.ui);
    lay_out(&r);
    press(&r, &[], Key::Escape);
    assert!(r.ui.get_column_mode() && r.nav.top_view() == 3, "the note stays");
    assert_eq!(caret(&r), (0, 1), "the keyboard back where it was");
    r.typed("!");
    assert_eq!(r.text(), "a!\n![s](n.assets/s.png)\nb");
}

#[test]
fn a_selected_picture_is_selected_for_assistive_tech() {
    use slint::platform::Key;
    let (r, _p) = pic_rig(BODY);
    open(&r);
    let pic = || ElementHandle::find_by_accessible_label(&r.ui, "s").next().expect("the picture");
    assert_eq!(pic().accessible_item_selected(), Some(false));
    focus_run(&r, 0, 1);
    press(&r, &[], Key::DownArrow);
    assert_eq!(pic().accessible_item_selected(), Some(true));
    press(&r, &[], Key::Escape);
    assert_eq!(pic().accessible_item_selected(), Some(false));
}

// ---- moving and resizing pictures (Task 9)

/// Picture `from` moves to line boundary `to.1` of row `to.0` (what a drop there does), then what runs before the next
/// event.
fn move_to(r: &Rig, from: usize, to: (usize, usize)) -> bool {
    let done = r.note.column().move_picture(&r.ui, from, to);
    lay_out(r);
    done
}

/// Picture `i` resized to `w` (what letting its corner handle go there does), then what runs before the next event.
fn resize(r: &Rig, i: usize, w: f32) -> bool {
    let done = r.note.column().resize_picture(&r.ui, i, w);
    lay_out(r);
    done
}

/// A rig whose one note is `body`, with a PNG `w` x `h` px at `n.assets/big.png` beside it.
fn big_rig(body: &str, w: u32, h: u32) -> (Rig, Pump) {
    let r = rig(&[body]);
    seed_picture(&r, "n.assets/big.png", &png(w, h));
    let p = pump(&r);
    (r, p)
}

const BIG: &str = "![s](n.assets/big.png)";

#[test]
fn moving_a_picture_moves_its_line_verbatim() {
    let (r, _p) = pic_rig("a\n![s](n.assets/s.png)\nb\nc");
    open(&r);
    assert_eq!(rows(&r), [run("a"), picture(PIC), run("b\nc")]);
    assert!(move_to(&r, 1, (2, 1)), "below the b");
    assert_eq!(r.text(), "a\nb\n![s](n.assets/s.png)\nc");
    assert_eq!(rows(&r), [run("a\nb"), picture(PIC), run("c")]);
    assert_eq!(r.nav.save_note(Resolve::None), Some(SaveOutcome::Hide));
    assert_eq!(body(&r), "a\nb\n![s](n.assets/s.png)\nc");
}

#[test]
fn a_line_with_spaces_a_size_and_a_title_moves_as_written_to_the_top_and_the_end() {
    let odd = "  ![s|120x60](n.assets/s.png \"t\") ";
    let (r, _p) = pic_rig(&format!("a\n{odd}\nb"));
    open(&r);
    assert!(move_to(&r, 1, (0, 0)));
    assert_eq!(r.text(), format!("{odd}\na\nb"));
    assert_eq!(rows(&r), [picture(odd), run("a\nb")]);
    assert!(move_to(&r, 0, (1, 2)));
    assert_eq!(r.text(), format!("a\nb\n{odd}"));
    assert_eq!(rows(&r), [run("a\nb"), picture(odd), run("")], "the view's run after a trailing picture");
}

#[test]
fn dropping_inside_a_run_splits_it() {
    let (r, _p) = pic_rig("![s](n.assets/s.png)\na\nb\nc");
    open(&r);
    focus_run(&r, 1, 5); // after the c
    assert!(move_to(&r, 0, (1, 2)), "between the b and the c");
    assert_eq!(rows(&r), [run("a\nb"), picture(PIC), run("c")]);
    assert_eq!(r.text(), "a\nb\n![s](n.assets/s.png)\nc");
    assert_eq!(caret(&r), (2, 1), "the keyboard stays after the c");
    r.typed("!");
    assert_eq!(r.text(), "a\nb\n![s](n.assets/s.png)\nc!");
    // Dropped where it is (either side of its line), it stays: no change, no step.
    let now = r.text();
    assert!(!move_to(&r, 1, (0, 2)));
    assert!(!move_to(&r, 1, (2, 0)));
    assert_eq!(r.text(), now);
    assert!(undo(&r));
    assert_eq!(r.text(), "a\nb\n![s](n.assets/s.png)\nc", "the typing, then");
}

#[test]
fn a_picture_moves_before_a_leading_one_and_between_two_with_no_run_made() {
    let two = "![s](n.assets/s.png)\n![t](n.assets/s.png)\na\nb";
    let (r, _p) = pic_rig(two);
    open(&r);
    assert!(move_to(&r, 1, (0, 0)));
    assert_eq!(rows(&r), [picture("![t](n.assets/s.png)"), picture(PIC), run("a\nb")]);
    assert!(move_to(&r, 0, (2, 1)));
    assert_eq!(rows(&r), [picture(PIC), run("a"), picture("![t](n.assets/s.png)"), run("b")]);
    assert_eq!(r.text(), "![s](n.assets/s.png)\na\n![t](n.assets/s.png)\nb");
}

#[test]
fn a_move_never_leaves_two_blank_lines() {
    let (r, _p) = pic_rig("a\n\n![s](n.assets/s.png)\n\nb");
    open(&r);
    assert_eq!(rows(&r), [run("a\n"), picture(PIC), run("\nb")]);
    assert!(move_to(&r, 1, (2, 2)), "to the end");
    assert_eq!(r.text(), "a\n\nb\n![s](n.assets/s.png)", "one of the two blank lines left behind went");
    // Dropped next to a blank line, it adds none.
    assert!(move_to(&r, 1, (0, 1)));
    assert_eq!(r.text(), "a\n![s](n.assets/s.png)\n\nb");
    // One blank line left behind stays.
    assert!(move_to(&r, 1, (2, 1)));
    assert_eq!(r.text(), "a\n\n![s](n.assets/s.png)\nb");
    assert!(undo(&r));
    assert!(undo(&r));
    assert!(undo(&r));
    assert_eq!(r.text(), "a\n\n![s](n.assets/s.png)\n\nb", "each move one step back");
}

#[test]
fn resize_snaps_and_writes_only_the_width() {
    let line = "![s](n.assets/big.png \"t\")";
    let (r, _p) = big_rig(&format!("a\n{line}\nb"), 800, 400);
    open(&r);
    let scale = r.ui.window().scale_factor();
    // The widest it shows: the column, its own width, or the height cap times its aspect.
    let max = shown_size((800.0 / scale, 400.0 / scale), None, r.ui.get_column_w(), CAP_SHARE * COLUMN_MAX).0;
    assert!(max > 340.0, "the column is wide enough for the test: {max}");
    assert!(resize(&r, 1, 333.4));
    assert_eq!(r.text(), "a\n![s|330](n.assets/big.png \"t\")\nb");
    assert_eq!(rows(&r)[1], picture("![s|330](n.assets/big.png \"t\")"));
    assert_eq!((row(&r, 1).w, row(&r, 1).has_width), (330.0, true));
    assert!(resize(&r, 1, 50.0));
    assert_eq!(r.text(), "a\n![s|80](n.assets/big.png \"t\")\nb", "at least 80");
    assert!(resize(&r, 1, max + 50.0));
    assert_eq!(r.text(), format!("a\n{line}\nb"), "at the widest it shows, no width");
    assert_eq!((row(&r, 1).w, row(&r, 1).has_width), (max, false));
    assert!(!resize(&r, 1, max), "none already: nothing changes");
}

#[test]
fn a_resize_keeps_an_obsidian_size_in_proportion() {
    let (r, _p) = big_rig("![s|400x200](n.assets/big.png)\nb", 800, 400);
    open(&r);
    assert!(resize(&r, 0, 333.4));
    assert_eq!(r.text(), "![s|330x165](n.assets/big.png)\nb");
}

#[test]
fn move_and_resize_undo_in_one_step_each() {
    let opened = "a\n![s](n.assets/big.png)\nb\nc";
    let (r, _p) = big_rig(opened, 200, 100);
    open(&r);
    assert!(move_to(&r, 1, (2, 1)));
    assert!(resize(&r, 1, 150.0));
    let both = "a\nb\n![s|150](n.assets/big.png)\nc";
    assert_eq!(r.text(), both);
    assert!(undo(&r));
    assert_eq!(r.text(), "a\nb\n![s](n.assets/big.png)\nc", "⌘Z: the resize");
    assert!(undo(&r));
    assert_eq!(r.text(), opened, "⌘Z: the move");
    assert_eq!(rows(&r), [run("a"), picture(BIG), run("b\nc")]);
    assert!(!undo(&r));
    assert!(redo(&r));
    assert!(redo(&r));
    assert_eq!(r.text(), both);
}

#[test]
fn a_resized_picture_keeps_showing_its_thumbnail() {
    let (r, p) = big_rig("a\n![s](n.assets/big.png)\nb", 200, 100);
    open(&r);
    p.next(&r);
    assert!(row(&r, 1).loaded);
    assert!(resize(&r, 1, 120.0));
    assert!(row(&r, 1).loaded, "no placeholder while the new thumbnail is made");
    assert_eq!((row(&r, 1).w, row(&r, 1).h), (120.0, 60.0));
}

#[test]
fn a_move_with_a_picture_selected_keeps_it_and_the_keyboards_run() {
    use slint::platform::Key;
    let (r, _p) = pic_rig("a\n![s](n.assets/s.png)\nb\n![t](n.assets/s.png)\nc");
    open(&r);
    let c = r.note.column();
    focus_run(&r, 4, 1);
    press(&r, &[], Key::UpArrow);
    assert_eq!(c.selected(), Some(3));
    assert!(move_to(&r, 3, (0, 0)), "the selected picture, to the top");
    assert_eq!(rows(&r), [picture("![t](n.assets/s.png)"), run("a"), picture(PIC), run("b\nc")]);
    assert_eq!(c.selected(), Some(0), "still selected");
    press(&r, &[], Key::Escape);
    assert_eq!(caret(&r), (3, 3), "the keyboard back after the c, a row on");
}

#[test]
fn row_heights_add_up_to_the_column() {
    let (r, _p) = big_rig("a\nlonger line two\n![s](n.assets/big.png)\n\n![t](n.assets/big.png)\nb", 200, 100);
    open(&r);
    let n = r.ui.get_pieces().row_count();
    let sum: f32 = (0..n).map(|i| r.ui.row_height(i)).sum();
    assert!((sum - r.ui.get_column_content_h()).abs() < 0.5, "{sum} vs {}", r.ui.get_column_content_h());
}

// The gestures: real pointer events.

/// The `k`-th picture block's frame (where its image shows), in the window: its top-left and its size.
fn frame_of(r: &Rig, k: usize) -> (slint::LogicalPosition, slint::LogicalSize) {
    let f = ElementHandle::find_by_element_id(&r.ui, "PictureBlock::frame").nth(k).expect("the frame");
    (f.absolute_position(), f.size())
}

/// A left-button drag: the pointer comes to `from`, presses, is held still `hold` when given, moves to `to` in steps,
/// and lets go (`release`), then what runs before the next event.
fn drag(r: &Rig, from: slint::LogicalPosition, to: slint::LogicalPosition, hold: Option<Duration>, release: bool) {
    use slint::platform::{PointerEventButton, WindowEvent};
    pointer(r, WindowEvent::PointerMoved { position: from });
    settle();
    pointer(r, WindowEvent::PointerPressed { position: from, button: PointerEventButton::Left });
    settle();
    if let Some(d) = hold {
        i_slint_backend_testing::mock_elapsed_time(d);
    }
    for s in 1..=4 {
        let t = s as f32 / 4.0;
        let at = slint::LogicalPosition::new(from.x + (to.x - from.x) * t, from.y + (to.y - from.y) * t);
        pointer(r, WindowEvent::PointerMoved { position: at });
        settle();
    }
    if release {
        pointer(r, WindowEvent::PointerReleased { position: to, button: PointerEventButton::Left });
    }
    lay_out(r);
}

/// Where the line holding byte `at` of run `i` starts, in the window, for a run right under the `k`-th picture block.
fn line_under(r: &Rig, k: usize, i: usize, at: usize) -> f32 {
    let block = ElementHandle::find_by_element_type_name(&r.ui, "PictureBlock").nth(k).expect("the picture");
    block.absolute_position().y + block.size().height + r.ui.line_top(i, at)
}

const HOLD: Duration = Duration::from_millis(300);

#[test]
fn the_grip_moves_a_picture_and_the_drop_line_shows_where() {
    let (r, _p) = big_rig("a\n![s](n.assets/big.png)\nb\nc", 200, 100);
    let got = previews(&r);
    open(&r);
    let (at, _) = frame_of(&r, 0);
    let grip = slint::LogicalPosition::new(at.x + 12.0, at.y + 12.0);
    let below_b = line_under(&r, 0, 2, 2);
    let to = slint::LogicalPosition::new(grip.x + 30.0, below_b + 2.0);
    drag(&r, grip, to, None, false);
    let line = ElementHandle::find_by_element_id(&r.ui, "NoteColumn::drop-line").next().expect("the drop line");
    assert!((line.absolute_position().y + line.size().height / 2.0 - below_b).abs() < 1.5, "between the b and the c");
    assert_eq!(r.text(), "a\n![s](n.assets/big.png)\nb\nc", "nothing moves before the drop");
    use slint::platform::{PointerEventButton, WindowEvent};
    pointer(&r, WindowEvent::PointerReleased { position: to, button: PointerEventButton::Left });
    lay_out(&r);
    assert_eq!(r.text(), "a\nb\n![s](n.assets/big.png)\nc");
    assert!(ElementHandle::find_by_element_id(&r.ui, "NoteColumn::drop-line").next().is_none(), "the drop line went");
    assert!(got.borrow().is_empty(), "a drag opens nothing");
}

#[test]
fn a_held_press_moves_a_picture_and_a_quick_drag_does_not() {
    let opened = "a\n![s](n.assets/big.png)\nb\nc";
    let (r, _p) = big_rig(opened, 200, 100);
    let got = previews(&r);
    open(&r);
    let (at, size) = frame_of(&r, 0);
    let mid = slint::LogicalPosition::new(at.x + size.width / 2.0, at.y + size.height / 2.0);
    let to = slint::LogicalPosition::new(mid.x, line_under(&r, 0, 2, 2) + 2.0);
    drag(&r, mid, to, None, true);
    assert_eq!(r.text(), opened, "a quick drag moves nothing");
    drag(&r, mid, to, Some(HOLD), true);
    assert_eq!(r.text(), "a\nb\n![s](n.assets/big.png)\nc", "held first, it moves");
    assert!(got.borrow().is_empty(), "and opens nothing");
}

#[test]
fn a_click_on_a_picture_still_previews_it() {
    use slint::platform::PointerEventButton;
    let opened = "a\n![s](n.assets/big.png)\nb";
    let (r, _p) = big_rig(opened, 200, 100);
    let png = note_path(&r).parent().unwrap().join("n.assets/big.png");
    let got = previews(&r);
    open(&r);
    let (at, size) = frame_of(&r, 0);
    let mid = slint::LogicalPosition::new(at.x + size.width / 2.0, at.y + size.height / 2.0);
    click(&r, mid, PointerEventButton::Left);
    assert_eq!(*got.borrow(), std::slice::from_ref(&png));
    // Held, then let go where it was pressed: still a click.
    drag(&r, mid, mid, Some(HOLD), true);
    assert_eq!(got.borrow().len(), 2);
    // A click on the grip or the corner handle is none.
    click(&r, slint::LogicalPosition::new(at.x + 12.0, at.y + 12.0), PointerEventButton::Left);
    click(&r, slint::LogicalPosition::new(at.x + size.width - 6.0, at.y + size.height - 6.0), PointerEventButton::Left);
    assert_eq!(got.borrow().len(), 2);
    assert_eq!(r.text(), opened);
}

#[test]
fn the_corner_handle_resizes_with_live_feedback() {
    let (r, _p) = big_rig("a\n![s](n.assets/big.png)\nb", 200, 100);
    open(&r);
    let (at, size) = frame_of(&r, 0);
    assert_eq!((size.width, size.height), (200.0, 100.0));
    let corner = slint::LogicalPosition::new(at.x + size.width - 6.0, at.y + size.height - 6.0);
    let to = slint::LogicalPosition::new(corner.x - 58.0, corner.y);
    drag(&r, corner, to, None, false);
    assert_eq!(frame_of(&r, 0).1, slint::LogicalSize::new(140.0, 70.0), "shown at the width it snaps to, as it goes");
    assert_eq!(r.text(), "a\n![s](n.assets/big.png)\nb", "nothing written yet");
    use slint::platform::{PointerEventButton, WindowEvent};
    pointer(&r, WindowEvent::PointerReleased { position: to, button: PointerEventButton::Left });
    lay_out(&r);
    assert_eq!(r.text(), "a\n![s|140](n.assets/big.png)\nb");
    assert_eq!(frame_of(&r, 0).1, slint::LogicalSize::new(140.0, 70.0));
    assert!(undo(&r), "one step");
    assert_eq!(r.text(), "a\n![s](n.assets/big.png)\nb");
}

#[test]
fn a_read_only_note_has_no_move_or_resize() {
    let opened = "a\n![s](n.assets/big.png)\nb\nc";
    let (r, _p) = big_rig(opened, 200, 100);
    open(&r);
    r.ui.set_read_only(true);
    lay_out(&r);
    assert!(!move_to(&r, 1, (2, 1)));
    assert!(!resize(&r, 1, 120.0));
    let (at, size) = frame_of(&r, 0);
    let mid = slint::LogicalPosition::new(at.x + size.width / 2.0, at.y + size.height / 2.0);
    let to = slint::LogicalPosition::new(mid.x, line_under(&r, 0, 2, 2) + 2.0);
    drag(&r, mid, to, Some(HOLD), true);
    drag(&r, slint::LogicalPosition::new(at.x + 12.0, at.y + 12.0), to, None, true);
    assert_eq!(r.text(), opened);
}

// ---- Task 8's re-review: M1 and M2

#[test]
fn tab_never_puts_the_keyboard_in_the_hidden_catcher() {
    use slint::platform::Key;
    let (r, _p) = pic_rig(BODY);
    open(&r);
    focus_run(&r, 0, 1);
    press(&r, &[Key::Shift], Key::Tab);
    assert!(!r.ui.get_column_picking(), "Shift+Tab from the first run");
    for k in 0..4 {
        focus_run(&r, 2, 1);
        for _ in 0..=k {
            press(&r, &[], Key::Tab);
        }
        assert!(!r.ui.get_column_picking(), "Tab {} times from the last run", k + 1);
    }
    // A picture selected, the catcher has it; Tab away and back never lands there again.
    focus_run(&r, 0, 1);
    press(&r, &[], Key::DownArrow);
    assert!(r.ui.get_column_picking());
    press(&r, &[], Key::Tab);
    press(&r, &[Key::Shift], Key::Tab);
    assert!(!r.ui.get_column_picking());
}

#[test]
fn esc_from_a_leading_picture_after_the_empty_line_came_back_by_undo_lands_in_a_run() {
    use slint::platform::Key;
    let sized = "![s](n.assets/s.png)\na\n![s|30](n.assets/s.png)\nb";
    let (r, _p) = pic_rig(sized);
    open(&r);
    let c = r.note.column();
    focus_run(&r, 1, 0);
    press(&r, &[], Key::UpArrow);
    press(&r, &[], Key::UpArrow);
    assert_eq!(rows(&r)[0], run(""), "the empty line above the leading picture");
    // A change to the pieces while it is open (its step keeps it), then ↓ onto the picture: the line goes.
    assert!(c.reset_size(&r.ui, 3));
    lay_out(&r);
    press(&r, &[], Key::DownArrow);
    assert_eq!(rows(&r)[0], picture(PIC));
    assert!(undo(&r), "the empty line is back, with no place kept from before it");
    assert_eq!(r.text(), sized);
    assert_eq!((rows(&r)[0].clone(), caret(&r)), (run(""), (0, 0)));
    press(&r, &[], Key::DownArrow);
    assert_eq!(c.selected(), Some(0));
    assert_eq!(rows(&r), [picture(PIC), run("a"), picture("![s|30](n.assets/s.png)"), run("b")]);
    press(&r, &[], Key::Escape);
    assert_eq!(c.selected(), None);
    assert_eq!(caret(&r), (1, 0), "the run after the picture");
    r.typed("!");
    assert_eq!(r.text(), "![s](n.assets/s.png)\n!a\n![s|30](n.assets/s.png)\nb");
}

#[test]
fn a_selected_picture_keeps_the_keyboard_when_the_window_comes_back() {
    use slint::platform::{Key, WindowEvent};
    let (r, _p) = pic_rig(BODY);
    open(&r);
    let c = r.note.column();
    focus_run(&r, 0, 1);
    press(&r, &[], Key::DownArrow);
    assert!(r.ui.get_column_picking());
    r.ui.window().dispatch_event(WindowEvent::WindowActiveChanged(false));
    lay_out(&r);
    r.ui.window().dispatch_event(WindowEvent::WindowActiveChanged(true));
    lay_out(&r);
    assert!(r.ui.get_column_picking(), "the catcher has the keyboard again");
    assert_eq!(c.selected(), Some(1));
    r.typed("x");
    assert_eq!(r.text(), "a\n![s](n.assets/s.png)\nx\nb", "typing goes after the picture");
}

#[test]
fn esc_during_a_drag_cuts_it_off_and_keeps_the_note() {
    use slint::platform::{Key, PointerEventButton, WindowEvent};
    let opened = "a\n![s](n.assets/big.png)\nb\nc";
    let (r, _p) = big_rig(opened, 200, 100);
    open(&r);
    let (at, _) = frame_of(&r, 0);
    let grip = slint::LogicalPosition::new(at.x + 12.0, at.y + 12.0);
    let to = slint::LogicalPosition::new(grip.x, line_under(&r, 0, 2, 2) + 2.0);
    drag(&r, grip, to, None, false);
    assert!(ElementHandle::find_by_element_id(&r.ui, "NoteColumn::drop-line").next().is_some());
    press(&r, &[], Key::Escape);
    assert!(ElementHandle::find_by_element_id(&r.ui, "NoteColumn::drop-line").next().is_none(), "the drop line went");
    assert!(r.ui.get_column_mode() && r.nav.top_view() == 3, "the note stays");
    let near = slint::LogicalPosition::new(to.x, to.y + 1.0);
    pointer(&r, WindowEvent::PointerMoved { position: near });
    pointer(&r, WindowEvent::PointerReleased { position: near, button: PointerEventButton::Left });
    lay_out(&r);
    assert_eq!(r.text(), opened, "letting go moves nothing");
    // The next drag moves again.
    drag(&r, grip, to, None, true);
    assert_eq!(r.text(), "a\nb\n![s](n.assets/big.png)\nc");
}

// ---- Task 9, fix round 1

#[test]
fn the_widest_size_stores_no_width_whatever_its_last_digit() {
    let (r, _p) = big_rig("a\n![s|200](n.assets/big.png)\nb", 314, 100);
    open(&r);
    let c = r.note.column();
    assert_eq!(c.max_shown(&r.ui, 1), Some(314.0), "the widest it shows is its own width");
    assert_eq!(c.resize_preview(&r.ui, 1, 314.0), 314.0);
    assert!(resize(&r, 1, 314.0));
    assert_eq!(r.text(), "a\n![s](n.assets/big.png)\nb", "at the widest, no width (not |310)");
    assert!(resize(&r, 1, 313.0));
    assert_eq!(r.text(), "a\n![s|310](n.assets/big.png)\nb", "just under it, the nearest step");
    assert_eq!(snap_width(434.0, 434.0), None);
    assert_eq!(snap_width(433.0, 434.0), Some(430));
    assert_eq!(snap_width(435.0, 436.0), None, "a step that would reach the widest is none too");
}

#[test]
fn resizing_the_selected_picture_keeps_it_selected() {
    use slint::platform::Key;
    let (r, _p) = big_rig("a\n![s](n.assets/big.png)\nb", 200, 100);
    open(&r);
    let c = r.note.column();
    focus_run(&r, 0, 1);
    press(&r, &[], Key::DownArrow);
    assert_eq!(c.selected(), Some(1));
    assert!(resize(&r, 1, 120.0));
    assert_eq!(c.selected(), Some(1), "still selected");
    assert!(row(&r, 1).selected && r.ui.get_column_picking(), "its ring, and the catcher has the keyboard");
    r.typed("x");
    assert_eq!(r.text(), "a\n![s|120](n.assets/big.png)\nx\nb", "typing goes on a new line after it");
}

#[test]
fn reset_size_on_the_selected_picture_keeps_it_selected() {
    use slint::platform::Key;
    let (r, _p) = big_rig("a\n![s|120](n.assets/big.png)\nb", 200, 100);
    open(&r);
    let c = r.note.column();
    focus_run(&r, 0, 1);
    press(&r, &[], Key::DownArrow);
    assert_eq!(c.selected(), Some(1));
    assert!(c.reset_size(&r.ui, 1));
    lay_out(&r);
    assert_eq!(c.selected(), Some(1), "still selected");
    assert!(row(&r, 1).selected && r.ui.get_column_picking());
    r.typed("x");
    assert_eq!(r.text(), "a\n![s](n.assets/big.png)\nx\nb");
}

#[test]
fn the_live_readout_is_the_width_in_px_at_the_widest_too() {
    use slint::platform::{PointerEventButton, WindowEvent};
    let (r, _p) = big_rig("a\n![s|150](n.assets/big.png)\nb", 200, 100);
    open(&r);
    let readout = |t: &str| ElementHandle::find_by_accessible_label(&r.ui, t).next().is_some();
    let (at, size) = frame_of(&r, 0);
    let corner = slint::LogicalPosition::new(at.x + size.width - 6.0, at.y + size.height - 6.0);
    let narrower = slint::LogicalPosition::new(corner.x - 28.0, corner.y);
    drag(&r, corner, narrower, None, false);
    assert!(readout("120 px"), "the width it will store");
    let wider = slint::LogicalPosition::new(corner.x + 100.0, corner.y);
    pointer(&r, WindowEvent::PointerMoved { position: wider });
    lay_out(&r);
    assert_eq!(frame_of(&r, 0).1.width, 200.0, "no wider than it can show");
    assert!(readout("200 px"), "at the widest, its width too");
    assert!(!readout("Fit"));
    pointer(&r, WindowEvent::PointerReleased { position: wider, button: PointerEventButton::Left });
    lay_out(&r);
    assert_eq!(r.text(), "a\n![s](n.assets/big.png)\nb", "and no width is stored");
}

#[test]
fn a_flat_picture_resizes_by_its_handle() {
    let (r, _p) = big_rig("a\n![s](n.assets/big.png)\nb", 300, 20);
    open(&r);
    let (at, size) = frame_of(&r, 0);
    assert_eq!((size.width, size.height), (300.0, 20.0));
    let corner = slint::LogicalPosition::new(at.x + size.width - 6.0, at.y + size.height - 6.0);
    drag(&r, corner, slint::LogicalPosition::new(corner.x - 100.0, corner.y), None, true);
    assert_eq!(r.text(), "a\n![s|200](n.assets/big.png)\nb");
}

#[test]
fn a_picture_shrunk_to_80_px_resizes_by_its_handle() {
    let (r, _p) = big_rig("a\n![s|80](n.assets/big.png)\nb", 300, 100);
    open(&r);
    let (at, size) = frame_of(&r, 0);
    assert_eq!(size.width, 80.0);
    assert!(size.height < 36.0, "flat at that width: {}", size.height);
    let corner = slint::LogicalPosition::new(at.x + size.width - 6.0, at.y + size.height - 6.0);
    drag(&r, corner, slint::LogicalPosition::new(corner.x + 40.0, corner.y), None, true);
    assert_eq!(r.text(), "a\n![s|120](n.assets/big.png)\nb");
}

#[test]
fn a_column_built_again_mid_drag_leaves_no_drag_behind() {
    use slint::platform::{Key, PointerEventButton, WindowEvent};
    let opened = "a\n![s](n.assets/big.png)\nb\nc";
    let (r, _p) = big_rig(opened, 200, 100);
    open(&r);
    let c = r.note.column();
    let drop_line = || ElementHandle::find_by_element_id(&r.ui, "NoteColumn::drop-line").next().is_some();
    let grip = || {
        let (at, _) = frame_of(&r, 0);
        slint::LogicalPosition::new(at.x + 12.0, at.y + 12.0)
    };
    let to = slint::LogicalPosition::new(grip().x, line_under(&r, 0, 2, 2) + 2.0);
    let release = || {
        pointer(&r, WindowEvent::PointerReleased { position: to, button: PointerEventButton::Left });
        lay_out(&r);
    };
    // A reload while a picture is dragged: the column is built again, and its drop line goes.
    drag(&r, grip(), to, None, false);
    assert!(drop_line());
    assert!(c.set_body(&r.ui, opened));
    lay_out(&r);
    assert!(!drop_line(), "no drop line left behind");
    release();
    // Cut off by Esc, then built again before the release: the next drag still moves.
    drag(&r, grip(), to, None, false);
    press(&r, &[], Key::Escape);
    assert!(c.set_body(&r.ui, opened));
    lay_out(&r);
    release();
    assert_eq!(r.text(), opened);
    drag(&r, grip(), to, None, true);
    assert_eq!(r.text(), "a\nb\n![s](n.assets/big.png)\nc", "a new drag moves");
}

#[test]
fn a_move_in_a_crlf_note_keeps_it_crlf() {
    let (r, _p) = pic_rig("a\r\n![s](n.assets/s.png)\r\nb\r\nc\r\n");
    let lone_lf = |t: &str| t.match_indices('\n').any(|(i, _)| !t[..i].ends_with('\r'));
    open(&r);
    assert!(move_to(&r, 1, (2, 1)));
    assert_eq!(r.text(), "a\r\nb\r\n![s](n.assets/s.png)\r\nc\r\n");
    assert!(move_to(&r, 1, (0, 0)));
    assert_eq!(r.text(), "![s](n.assets/s.png)\r\na\r\nb\r\nc\r\n");
    assert!(!lone_lf(&r.text()));
    assert_eq!(r.nav.save_note(Resolve::None), Some(SaveOutcome::Hide));
    assert_eq!(body(&r), "![s](n.assets/s.png)\r\na\r\nb\r\nc\r\n");
}

#[test]
fn no_drop_line_where_a_drop_changes_nothing() {
    use slint::platform::Key;
    let (r, _p) = pic_rig(TWO);
    open(&r);
    let c = r.note.column();
    focus_run(&r, 1, 0);
    press(&r, &[], Key::UpArrow);
    press(&r, &[], Key::UpArrow);
    assert_eq!(rows(&r)[0], run(""), "the empty line above the leading picture");
    assert_eq!(c.drag_to(&r.ui, 1, 0.0), None, "above that line: the picture would stay first");
    assert!(!c.drag_end(&r.ui, true));
    assert!(!move_to(&r, 1, (0, 0)));
    assert_eq!(r.text(), TWO);
    assert!(c.drag_to(&r.ui, 1, 10_000.0).is_some(), "the end is a real move");
    assert!(!c.drag_end(&r.ui, false));
}

// ---- the final review's fix wave

/// The clipboard holds `t`, as a copy in another app leaves it.
fn clipboard(r: &Rig, t: &str) {
    use i_slint_core::platform::Clipboard;
    i_slint_core::window::WindowInner::from_pub(r.ui.window()).context().platform().set_clipboard_text(t, Clipboard::DefaultClipboard);
}

/// ⌘V, as the keyboard sends it, then what runs before the next key.
fn paste(r: &Rig) {
    press(r, &[slint::platform::Key::Control], "v");
}

#[test]
fn a_crlf_paste_into_an_lf_note_keeps_it_lf_and_a_column() {
    let (r, _p) = pic_rig(BODY);
    open(&r);
    focus_run(&r, 0, 1);
    clipboard(&r, "a\r\nb");
    paste(&r);
    assert_eq!(rows(&r)[0], run("aa\nb"), "the run shows the column's text");
    assert_eq!(caret(&r), (0, 4), "the caret after what was pasted");
    assert_eq!(r.text(), "aa\nb\n![s](n.assets/s.png)\nb");
    // A CR before a CRLF goes with it: no line of a run ends in one.
    clipboard(&r, "\r\r\nc");
    paste(&r);
    assert_eq!(rows(&r)[0], run("aa\nb\nc"));
    assert_eq!(caret(&r), (0, 6));
    assert_eq!(r.nav.save_note(Resolve::None), Some(SaveOutcome::Hide));
    assert_eq!(body(&r), "aa\nb\nc\n![s](n.assets/s.png)\nb", "pure LF");
    open(&r);
    assert!(r.ui.get_column_mode(), "it opens as a column again");
    assert_eq!(rows(&r), [run("aa\nb\nc"), picture(PIC), run("b")]);
}

#[test]
fn a_crlf_paste_after_a_selected_picture_in_an_lf_note_keeps_it_lf() {
    use slint::platform::Key;
    let (r, _p) = pic_rig(BODY);
    open(&r);
    focus_run(&r, 0, 1);
    press(&r, &[], Key::DownArrow);
    assert_eq!(r.note.column().selected(), Some(1));
    clipboard(&r, "x\r\ny");
    paste(&r);
    assert_eq!(rows(&r), [run("a"), picture(PIC), run("x\ny\nb")]);
    assert_eq!(r.text(), "a\n![s](n.assets/s.png)\nx\ny\nb");
}

#[test]
fn a_crlf_replacement_in_an_lf_note_goes_in_as_lf() {
    let (r, _p) = pic_rig(BODY);
    open(&r);
    focus_run(&r, 2, 1);
    assert!(r.note.column().replace_in_run(&r.ui, 2, 1..1, "", "\r\nc"));
    lay_out(&r);
    assert_eq!(rows(&r)[2], run("b\nc"));
    assert_eq!(r.text(), "a\n![s](n.assets/s.png)\nb\nc");
}

#[test]
fn line_breaks_fold_to_lf_and_a_lone_cr_stays() {
    assert_eq!(fold_breaks("a\r\nb"), "a\nb");
    assert_eq!(fold_breaks("a\r\r\nb\r\n"), "a\nb\n");
    assert_eq!(fold_breaks("a\rb\r"), "a\rb\r", "a CR on its own is text, as the column splits it");
    assert_eq!(fold_breaks("a\nb"), "a\nb");
    // A caret keeps its place in the text as the CRs before it go.
    let t = "a\r\r\nb\r\nc";
    assert_eq!([0, 1, 2, 3, 4, 5, 6, 7].map(|k| lf_offset(t, k)), [0, 1, 1, 1, 2, 3, 3, 4]);
}

#[test]
fn an_edit_reported_for_a_row_that_shows_another_text_is_refused() {
    let (r, _p) = pic_rig(BODY);
    open(&r);
    focus_run(&r, 2, 1);
    // A stale row number: run 2's text reported as run 0's, whose row shows "a".
    r.ui.invoke_run_edited(0, "b".into());
    lay_out(&r);
    assert_eq!(rows(&r), [run("a"), picture(PIC), run("b")], "no run took another's text");
    assert_eq!(r.text(), BODY);
    assert!(!undo(&r), "and no undo step");
    // A real edit still goes in.
    r.typed("!");
    assert_eq!(r.text(), format!("{BODY}!"));
}

#[test]
fn a_stored_width_under_16_px_is_ignored_and_kept() {
    assert_eq!(shown_size((400.0, 200.0), Some(0), 600.0, 315.0), (400.0, 200.0));
    assert_eq!(shown_size((400.0, 200.0), Some(15), 600.0, 315.0), (400.0, 200.0));
    assert_eq!(shown_size((400.0, 200.0), Some(16), 600.0, 315.0), (16.0, 8.0));
    let line = "![s|0](n.assets/s.png)";
    let (r, _p) = pic_rig(&format!("a\n{line}\nb"));
    let path = note_path(&r);
    let bytes = std::fs::read(&path).unwrap();
    open(&r);
    assert_eq!(rows(&r), [run("a"), picture(line), run("b")]);
    assert_eq!((row(&r, 1).w, row(&r, 1).h), (40.0, 20.0), "its own size: the picture shows");
    assert!(row(&r, 1).has_width, "Reset Size is still offered");
    assert!(r.key(NavKey::Esc));
    assert_eq!(std::fs::read(&path).unwrap(), bytes, "the file is unchanged");
}

/// Whether the drop line shows.
fn drop_line(r: &Rig) -> bool {
    ElementHandle::find_by_element_id(&r.ui, "NoteColumn::drop-line").next().is_some()
}

#[test]
fn a_picture_that_turns_into_text_mid_drag_leaves_no_drop_line() {
    use slint::platform::{PointerEventButton, WindowEvent};
    let opened = "a\n![s](n.assets/s.png)\nb\nc";
    let r = rig(&[opened]);
    seed_picture(&r, "n.assets/s.png", &broken_png(200, 100));
    let p = pump(&r);
    open(&r);
    let (at, _) = frame_of(&r, 0);
    let grip = slint::LogicalPosition::new(at.x + 12.0, at.y + 12.0);
    let to = slint::LogicalPosition::new(grip.x, line_under(&r, 0, 2, 2) + 2.0);
    drag(&r, grip, to, None, false);
    assert!(drop_line(&r), "dragged: the drop line shows");
    p.next(&r); // its thumbnail can't be read: it is its line of text, and its block goes
    assert_eq!(rows(&r), [run(opened)]);
    assert!(!drop_line(&r), "no drop line left behind");
    assert!(r.note.column().drag.borrow().is_none(), "nor a drag");
    pointer(&r, WindowEvent::PointerReleased { position: to, button: PointerEventButton::Left });
    lay_out(&r);
    assert_eq!(r.text(), opened, "letting go moves nothing");
}

#[test]
fn a_picture_that_turns_into_text_in_its_own_row_mid_drag_leaves_no_drop_line() {
    use slint::platform::{PointerEventButton, WindowEvent};
    // Two pictures in a row: the dragged one turns into a run in its own row, and no row comes or goes.
    let opened = "![s](n.assets/s.png)\n![t](n.assets/t.png)";
    let r = rig(&[opened]);
    seed_picture(&r, "n.assets/s.png", &broken_png(200, 100));
    seed_picture(&r, "n.assets/t.png", &png(200, 100));
    let p = pump(&r);
    open(&r);
    assert_eq!(rows(&r), [picture(PIC), picture("![t](n.assets/t.png)"), run("")]);
    let (at, _) = frame_of(&r, 0);
    let grip = slint::LogicalPosition::new(at.x + 12.0, at.y + 12.0);
    let (t_at, t_size) = frame_of(&r, 1);
    let to = slint::LogicalPosition::new(grip.x, t_at.y + t_size.height + 4.0 + 6.0);
    drag(&r, grip, to, None, false);
    assert!(drop_line(&r), "dragged: the drop line shows");
    p.next(&r); // s can't be read
    assert_eq!(rows(&r), [run(PIC), picture("![t](n.assets/t.png)"), run("")]);
    assert!(r.note.column().drag.borrow().is_none(), "no drag left behind (nor its drop line)");
    pointer(&r, WindowEvent::PointerReleased { position: to, button: PointerEventButton::Left });
    lay_out(&r);
    assert_eq!(r.text(), opened, "letting go moves nothing");
    // The next drag still moves: t, to the top.
    let (t_at, _) = frame_of(&r, 0);
    let top = ElementHandle::find_by_element_type_name(&r.ui, "EditorView").next().expect("run 0").absolute_position().y + 2.0;
    drag(&r, slint::LogicalPosition::new(t_at.x + 12.0, t_at.y + 12.0), slint::LogicalPosition::new(t_at.x + 12.0, top), None, true);
    assert_eq!(r.text(), "![t](n.assets/t.png)\n![s](n.assets/s.png)");
}

/// A note with two leading pictures and a run, `t`'s thumbnail one that can't be read; `s`'s arrived.
fn two_leading(body: &str) -> (Rig, Pump) {
    let r = rig(&[body]);
    seed_picture(&r, "n.assets/s.png", &png(40, 20));
    seed_picture(&r, "n.assets/t.png", &broken_png(40, 20));
    let p = pump(&r);
    open(&r);
    p.next(&r);
    (r, p)
}

/// From run 2, ↑ three times: over both pictures, to the empty line above the leading one.
fn up_to_the_line_above(r: &Rig) {
    use slint::platform::Key;
    focus_run(r, 2, 0);
    for _ in 0..3 {
        press(r, &[], Key::UpArrow);
    }
    assert_eq!((rows(r)[0].clone(), caret(r)), (run(""), (0, 0)), "the line above the leading picture");
}

const T_RUN: &str = "![t](n.assets/t.png)\na";

#[test]
fn the_line_above_a_leading_picture_once_typed_in_keeps_no_place_to_go_back_to() {
    use slint::platform::Key;
    let body = "![s](n.assets/s.png)\n![t](n.assets/t.png)\na";
    let (r, p) = two_leading(body);
    let c = r.note.column();
    up_to_the_line_above(&r);
    r.typed("x");
    assert_eq!(r.text(), format!("x\n{body}"), "typed in, it is a line");
    assert_eq!(c.head_from.get(), None, "and keeps no place to go back to");
    p.next(&r); // t can't be read: its line joins the run after it
    assert_eq!(rows(&r), [run("x"), picture(PIC), run(T_RUN)]);
    assert!(undo(&r));
    assert_eq!(r.text(), body);
    assert_eq!((rows(&r), caret(&r)), (vec![run(""), picture(PIC), run(T_RUN)], (0, 0)), "the empty line again");
    press(&r, &[], Key::DownArrow);
    assert_eq!(rows(&r), [picture(PIC), run(T_RUN)], "left empty, it went");
    assert_eq!(c.selected(), Some(0));
    press(&r, &[], Key::Escape);
    assert_eq!(caret(&r), (1, 0), "the keyboard in the run after the picture, not nowhere");
    r.typed("!");
    assert_eq!(r.text(), format!("![s](n.assets/s.png)\n!{T_RUN}"));
}

#[test]
fn the_line_above_a_leading_picture_goes_back_to_a_run_after_the_rows_moved() {
    use slint::platform::Key;
    let body = "![s](n.assets/s.png)\n![t](n.assets/t.png)\na";
    let (r, p) = two_leading(body);
    let c = r.note.column();
    up_to_the_line_above(&r);
    p.next(&r); // t can't be read while the line is open: the run the keyboard came from is a row up
    assert_eq!(rows(&r), [run(""), picture(PIC), run(T_RUN)]);
    press(&r, &[], Key::DownArrow);
    assert_eq!(c.selected(), Some(0));
    press(&r, &[], Key::Escape);
    assert_eq!(caret(&r), (1, 0), "the keyboard in a run, not nowhere");
    r.typed("!");
    assert_eq!(r.text(), format!("![s](n.assets/s.png)\n!{T_RUN}"));
}

#[test]
fn a_paste_after_the_selected_picture_turned_into_text_is_never_dropped() {
    use slint::platform::Key;
    let (r, _p) = pic_rig(BODY);
    open(&r);
    let c = r.note.column();
    focus_run(&r, 0, 1);
    press(&r, &[], Key::DownArrow);
    assert_eq!(c.selected(), Some(1));
    std::fs::remove_file(note_path(&r).parent().unwrap().join("n.assets/s.png")).unwrap();
    c.recheck(&r.ui);
    lay_out(&r);
    assert_eq!((rows(&r), c.selected()), (vec![run(BODY)], None));
    assert!(r.ui.get_column_picking(), "the catcher still has the keyboard");
    clipboard(&r, "x\ty\r\nz");
    paste(&r);
    assert_eq!(r.text(), "ax\ty\nz\n![s](n.assets/s.png)\nb", "all of it: a tab as the editor takes one, the CRLF a line break");
    assert_eq!(caret(&r), (0, "ax\ty\nz".len() as i32));
    assert!(undo(&r));
    assert_eq!(r.text(), BODY, "one step");
}

// ---- one connect for a column's window callbacks

/// What `connect` told the window's host: each text the column changed to and whether it was typed, and how many
/// picture menus asked for room. `popup` is what the host answers when asked whether a popup has the keys.
#[derive(Default)]
struct Told {
    changed: RefCell<Vec<(String, bool)>>,
    menus: Cell<usize>,
    popup: Cell<bool>,
}

/// A host whose column on show is `column`, telling `told`.
fn host(column: Option<Rc<ColumnCtl>>, told: &Rc<Told>) -> ColumnHost {
    let (t1, t2, t3) = (told.clone(), told.clone(), told.clone());
    ColumnHost {
        column: Rc::new(move || column.clone()),
        popup_open: Rc::new(move || t1.popup.get()),
        changed: Rc::new(move |joined, typed| t2.changed.borrow_mut().push((joined.to_string(), typed))),
        menu: Rc::new(move || t3.menus.set(t3.menus.get() + 1)),
    }
}

#[test]
fn a_window_without_a_column_ignores_its_callbacks() {
    use slint::platform::Key;
    i_slint_backend_testing::init_no_event_loop();
    let ui = crate::app::key_tests::panel();
    let told = Rc::new(Told::default());
    connect(&ui, host(None, &told));
    ui.invoke_run_edited(0, "x".into());
    ui.invoke_run_focused(0);
    ui.invoke_run_caret_moved(1, 0, "x".into());
    assert!(!ui.invoke_column_key(crate::ColumnKey { text: Key::UpArrow.into(), first_line: true, ..Default::default() }));
    ui.invoke_column_typed("x".into());
    ui.invoke_picture_clicked(0, false);
    assert_eq!(ui.invoke_picture_drag(0, 10.0), -1.0, "no drop line");
    ui.invoke_picture_dropped(true);
    assert_eq!(ui.invoke_picture_resizing(0, 120.0), 120.0, "shown where the handle is");
    ui.invoke_picture_resized(0, 120.0);
    ui.invoke_picture_action(crate::PictureAction::Remove);
    ui.invoke_picture_menu(0, 4.0, 4.0);
    settle();
    assert!(told.changed.borrow().is_empty(), "no text changed");
    assert_eq!(told.menus.get(), 0, "no menu asked for room");
    assert_eq!(ui.get_text(), "");
    assert!(!ui.get_column_mode());
}

#[test]
fn connect_binds_every_column_callback() {
    use slint::platform::Key;
    let opened = format!("{BIG}\na\nb");
    let (r, _p) = big_rig(&opened, 200, 100);
    let png = note_path(&r).parent().unwrap().join("n.assets/big.png");
    let got = previews(&r);
    open(&r);
    freeze(&r);
    let c = r.note.column();
    let told = Rc::new(Told::default());
    connect(&r.ui, host(Some(c.clone()), &told)); // in place of the router's
    // column-key: ↑ on a run's first line selects the picture above it, unless a popup has the keys.
    focus_run(&r, 1, 0);
    let up = crate::ColumnKey { text: Key::UpArrow.into(), first_line: true, ..Default::default() };
    told.popup.set(true);
    assert!(!r.ui.invoke_column_key(up.clone()), "a popup keeps its keys");
    assert_eq!(c.selected(), None);
    told.popup.set(false);
    assert!(r.ui.invoke_column_key(up.clone()));
    lay_out(&r);
    assert_eq!(c.selected(), Some(0));
    // run-caret-moved: ↑ again opens a line above the leading picture; another run reporting its caret closes it, on
    // the next turn.
    press(&r, &[], Key::UpArrow);
    assert_eq!(rows(&r), [run(""), picture(BIG), run("a\nb")]);
    focus_run(&r, 2, 1);
    lay_out(&r); // the next turn
    assert_eq!(rows(&r), [picture(BIG), run("a\nb")], "left empty, it went");
    assert_eq!(caret(&r), (1, 1));
    // column-typed: with the picture selected, what is typed starts a line after it.
    assert!(r.ui.invoke_column_key(up));
    lay_out(&r);
    assert_eq!(c.selected(), Some(0));
    r.ui.invoke_column_typed("z".into());
    lay_out(&r);
    assert_eq!(rows(&r), [picture(BIG), run("z\na\nb")]);
    assert_eq!(r.text(), format!("{BIG}\nz\na\nb"));
    assert!(told.changed.borrow().is_empty(), "only typing in a run reaches the host's `changed`");
    // run-edited: typing in a run reaches the host, typed.
    focus_run(&r, 1, 5);
    r.typed("x");
    let typed = format!("{BIG}\nz\na\nbx");
    assert_eq!(*told.changed.borrow(), [(typed.clone(), true)]);
    assert_eq!(r.text(), typed);
    // run-focused: another run took the keyboard, so typing on here is an undo step of its own.
    r.ui.invoke_run_focused(0);
    r.typed("y");
    assert_eq!(told.changed.borrow().last(), Some(&(format!("{typed}y"), true)));
    assert!(undo(&r));
    assert_eq!(r.text(), typed, "the y alone");
    // picture-clicked: it opens full size.
    r.ui.invoke_picture_clicked(0, false);
    assert_eq!(*got.borrow(), std::slice::from_ref(&png));
    // picture-resizing and picture-resized: shown at the width it snaps to, then written in its line.
    assert_eq!(r.ui.invoke_picture_resizing(0, 143.0), 140.0);
    r.ui.invoke_picture_resized(0, 143.0);
    lay_out(&r);
    assert_eq!(r.text(), "![s|140](n.assets/big.png)\nz\na\nbx");
    // picture-menu and picture-action: the menu asks the host for room, and its choice acts on its picture.
    r.ui.invoke_picture_menu(0, 4.0, 4.0);
    assert_eq!(told.menus.get(), 1);
    r.ui.invoke_picture_action(crate::PictureAction::ResetSize);
    lay_out(&r);
    assert_eq!(r.text(), typed);
    // picture-drag and picture-dropped: dragged past the end, it shows a drop line there, and goes there when let go.
    assert!(r.ui.invoke_picture_drag(0, 10_000.0) > 0.0, "a drop line");
    assert_eq!(r.text(), typed, "nothing moves before the drop");
    r.ui.invoke_picture_dropped(true);
    lay_out(&r);
    assert_eq!(r.text(), format!("z\na\nbx\n{BIG}"));
    assert_eq!(rows(&r), [run("z\na\nbx"), picture(BIG), run("")]);
    assert_eq!(told.changed.borrow().len(), 2, "only the typing reached the host's `changed`");
}

// ---- the undo's byte budget

/// About `n` bytes of short lines (a long run lays out far faster than one line of that length).
fn lines(n: usize) -> String {
    vec!["a".repeat(79); n / 80].join("\n")
}

/// A step: one more letter at the end of the first run (the body changes, so it is one undo step).
fn grow(r: &Rig) {
    // Without `apply`'s lay out: a window laying out megabytes of text on every step is what these tests would time.
    assert!(r.note.column().apply(&r.ui, |c| {
        if let Some(Piece::Text(t)) = c.pieces.first_mut() {
            t.push('x');
        }
        None
    }));
}

/// The history's byte counter, checked against the snapshots in both stacks.
#[cfg(test)]
fn assert_bytes_add_up(r: &Rig) {
    let column = r.note.column();
    let h = column.history.borrow();
    assert_eq!(h.bytes, h.recount(), "the byte counter drifted from the stacks");
}

#[test]
fn undo_stays_within_its_byte_budget() {
    let big = lines(2 * 1024 * 1024);
    let (r, _p) = pic_rig(&format!("{big}\n{PIC}\nb"));
    assert!(r.open(0, false)); // no lay out (`open`'s, `undo`'s): a window laying out megabytes of text is what these would time
    let mut bodies = vec![r.text()];
    for _ in 0..50 {
        grow(&r);
        assert_bytes_add_up(&r);
        bodies.push(r.text());
    }
    assert!(r.note.column().history.borrow().bytes <= history::UNDO_BYTES);
    assert!(r.note.column().history.borrow().kept() < 50, "the oldest steps were evicted");
    bodies.pop();
    for _ in 0..7 {
        assert!(r.note.column().undo(&r.ui));
        assert_bytes_add_up(&r);
        assert_eq!(r.text(), bodies.pop().unwrap());
    }
    assert!(r.note.column().redo(&r.ui));
    assert_bytes_add_up(&r);
}

#[test]
fn a_step_over_the_budget_is_still_kept() {
    let big = lines(history::UNDO_BYTES + 1024);
    let (r, _p) = pic_rig(&format!("{big}\n{PIC}\nb"));
    assert!(r.open(0, false)); // no lay out (`open`'s, `undo`'s): a window laying out megabytes of text is what these would time
    let opened = r.text();
    grow(&r);
    assert_bytes_add_up(&r);
    assert!(r.note.column().undo(&r.ui));
    assert_bytes_add_up(&r);
    assert_eq!(r.text(), opened);
    assert!(r.note.column().redo(&r.ui));
    assert_bytes_add_up(&r);
}

#[test]
fn a_small_note_keeps_two_hundred_steps() {
    let (r, _p) = pic_rig(&format!("{}\n{PIC}\nb", lines(1024)));
    assert!(r.open(0, false)); // no lay out (`open`'s, `undo`'s): a window laying out megabytes of text is what these would time
    for _ in 0..210 {
        grow(&r);
    }
    for _ in 0..200 {
        assert!(r.note.column().undo(&r.ui));
    }
    assert!(!r.note.column().undo(&r.ui));
}

// ---- any note in the column (`enter_whole`, `put_at`)

/// The note's path from the root, as the column takes it.
fn rel(r: &Rig) -> PathBuf {
    PathBuf::from(r.target(0).rel_path)
}

/// `body` shown whole in the panel's column (`enter_whole`), editing (`edit`: as the note view's paths into a column
/// end reading first), then laid out.
fn whole(r: &Rig, body: &str) {
    edit(r);
    r.note.column().enter_whole(&r.ui, body, &rel(r));
    lay_out(r);
}

#[test]
fn a_note_without_pictures_enters_as_one_run() {
    let body = "plain\ntext\n";
    let r = rig(&[body]);
    assert!(r.open(0, false));
    let c = r.note.column();
    assert!(!c.active() && !r.ui.get_column_mode(), "the panel keeps its single editor");
    assert!(!c.enter(&r.ui, body, &rel(&r)), "`enter` still refuses a body without pictures");
    assert!(!c.active());
    whole(&r, body);
    assert!(c.active() && r.ui.get_column_mode());
    assert_eq!(rows(&r), [run("plain\ntext")]);
    assert_eq!(c.joined(), body);
    assert_eq!(r.text(), body, "the mirror holds the body");
    assert_eq!(c.keyboard(&r.ui), Some((0, 10, 10)), "the caret at the end");
}

#[test]
fn a_mixed_ending_note_enters_as_one_run_and_joins_back_until_typed_in() {
    let body = "a\n![a](x.png)\r\nb";
    let r = rig(&["note"]);
    let _p = pump(&r);
    seed_picture(&r, "x.png", &png(40, 20));
    assert!(r.open(0, false));
    let c = r.note.column();
    // With one line ending, its picture line is a picture.
    assert!(c.enter(&r.ui, "a\n![a](x.png)\nb", &rel(&r)));
    lay_out(&r);
    assert_eq!(rows(&r), [run("a"), picture("![a](x.png)"), run("b")]);
    assert!(!c.enter(&r.ui, body, &rel(&r)), "`enter` still refuses mixed line endings");
    whole(&r, body);
    assert!(c.active());
    assert_eq!(rows(&r), [run(body)], "one run: its picture line stays text");
    assert_eq!(c.joined(), body);
    assert_eq!(r.text(), body);
    focus_run(&r, 0, body.len() as i32);
    r.typed("c");
    assert!(!c.joined().contains("\r\n"), "{:?}", c.joined());
    assert_eq!(c.joined(), "a\n![a](x.png)\nbc", "typing folds the run's line breaks to `\\n`");
    assert_eq!(r.text(), c.joined());
}

#[test]
fn a_whole_column_undoes_typing_and_stays_a_column() {
    let body = "a\n![a](x.png)\r\nb";
    let r = rig(&["note"]);
    let _p = pump(&r);
    seed_picture(&r, "x.png", &png(40, 20));
    assert!(r.open(0, false));
    let c = r.note.column();
    whole(&r, body);
    freeze(&r);
    focus_run(&r, 0, 1);
    r.typed("x");
    assert_eq!(c.joined(), "ax\n![a](x.png)\nb");
    assert!(undo(&r));
    assert_eq!(c.joined(), body, "back as written, its line endings too");
    assert_eq!(rows(&r), [run(body)]);
    assert!(c.active(), "still a column");
    assert!(redo(&r));
    assert_eq!(c.joined(), "ax\n![a](x.png)\nb");
    // A picture step, and a column left with no picture stays a column.
    let pic = "a\n![a](x.png)\nb";
    whole(&r, pic);
    assert_eq!(rows(&r), [run("a"), picture("![a](x.png)"), run("b")]);
    assert!(c.remove_picture(&r.ui, 1));
    lay_out(&r);
    assert_eq!((rows(&r), c.joined()), (vec![run("a\nb")], "a\nb".to_string()));
    assert!(c.active() && r.ui.get_column_mode(), "still a column");
    assert!(undo(&r));
    assert_eq!(rows(&r), [run("a"), picture("![a](x.png)"), run("b")]);
    assert_eq!(c.joined(), pic);
    c.leave(&r.ui);
    assert!(!c.active() && !r.ui.get_column_mode());
}

#[test]
fn put_at_lands_in_the_run_that_holds_the_byte() {
    use slint::platform::Key;
    let r = rig(&["note"]);
    let _p = pump(&r);
    seed_picture(&r, "p.png", &png(40, 20));
    assert!(r.open(0, false));
    let c = r.note.column();
    let put = |at: usize| {
        assert!(c.put_at(&r.ui, at), "{at}");
        c.keyboard(&r.ui)
    };
    let body = "a\n![](p.png)\nbc\n";
    whole(&r, body);
    assert_eq!(rows(&r), [run("a"), picture("![](p.png)"), run("bc")]);
    assert_eq!(put(body.find('c').unwrap()), Some((2, 1, 1)));
    assert_eq!(put(0), Some((0, 0, 0)));
    assert_eq!(put(1), Some((0, 1, 1)), "the line break after a run: its end");
    // In a picture's line, or its line break: the start of the run after it.
    for at in [2, body.find("p.png").unwrap(), body.find("\nbc").unwrap()] {
        assert_eq!(put(at), Some((2, 0, 0)), "{at}");
    }
    // At or past the end: the end of the last run.
    for at in [body.len() - 1, body.len(), body.len() + 5] {
        assert_eq!(put(at), Some((2, 2, 2)), "{at}");
    }
    // No picture stays selected.
    focus_run(&r, 0, 1);
    press(&r, &[], Key::DownArrow);
    assert_eq!(c.selected(), Some(1));
    assert!(c.put_at(&r.ui, 0));
    lay_out(&r);
    assert_eq!(c.selected(), None);
    assert_eq!(caret(&r), (0, 0), "the run has the keyboard");
    // The line ↑ opened before a leading picture holds no byte of the body.
    let leading = "![](p.png)\nab";
    whole(&r, leading);
    focus_run(&r, 1, 0);
    press(&r, &[], Key::UpArrow);
    press(&r, &[], Key::UpArrow);
    assert_eq!(rows(&r), [run(""), picture("![](p.png)"), run("ab")]);
    assert_eq!(put(leading.find('b').unwrap()), Some((2, 1, 1)));

    // CRLF: a run's caret is a byte of its text, whose line breaks are `\n`.
    let crlf = "a\r\n![](p.png)\r\nbc\r\n";
    whole(&r, crlf);
    assert_eq!(rows(&r), [run("a"), picture("![](p.png)"), run("bc")]);
    assert_eq!(put(crlf.find('c').unwrap()), Some((2, 1, 1)));
    let lines = "a\r\nb\r\n![](p.png)\r\n";
    whole(&r, lines);
    assert_eq!(rows(&r), [run("a\nb"), picture("![](p.png)"), run("")]);
    assert_eq!(put(lines.find('b').unwrap()), Some((0, 2, 2)));
    assert_eq!(put(2), Some((0, 1, 1)), "inside a line break: before it");
    assert_eq!(put(lines.find("p.png").unwrap()), Some((2, 0, 0)), "a trailing picture: the view's run after it");
    // A whole column (mixed line endings) holds the body as written: a byte of the body is a byte of its run.
    let mixed = "a\r\nb\n![](p.png)";
    whole(&r, mixed);
    assert_eq!(rows(&r), [run(mixed)]);
    assert_eq!(put(mixed.find('b').unwrap()), Some((0, 3, 3)));
    c.leave(&r.ui);
    assert!(!c.put_at(&r.ui, 0), "the column is off");
}

/// `caret_at` reads back the byte of the body `put_at` put the keyboard at; a byte in a picture's line reads as the
/// start of the run after it, and the view's run after a trailing picture as the body's end.
#[test]
fn caret_at_is_the_byte_put_at_put_the_keyboard_at() {
    let r = rig(&["note"]);
    let _p = pump(&r);
    seed_picture(&r, "p.png", &png(40, 20));
    assert!(r.open(0, false));
    let c = r.note.column();
    let back = |at: usize| {
        assert!(c.put_at(&r.ui, at), "{at}");
        c.caret_at(&r.ui)
    };
    for body in ["a\n![](p.png)\nbc\n", "a\r\n![](p.png)\r\nbc\r\n"] {
        whole(&r, body);
        for at in [0, 1, body.find('b').unwrap(), body.find('c').unwrap()] {
            assert_eq!(back(at), Some(at), "{body:?} {at}");
        }
        assert_eq!(back(body.find("p.png").unwrap()), body.find('b'), "{body:?}: a picture's line");
    }
    let tail = "a\r\nb\r\n![](p.png)";
    whole(&r, tail);
    assert_eq!(back(tail.find('b').unwrap()), tail.find('b'));
    assert_eq!(back(tail.find("p.png").unwrap()), Some(tail.len()), "the view's run after a trailing picture");
    c.leave(&r.ui);
    assert_eq!(c.caret_at(&r.ui), None, "the column is off");
}

// ---- new picture lines, and files hovering (`insert_lines`, `hover_files`)

use super::Landing::{AfterCaret, Boundary};

/// The line of `n.assets/p.png`, the picture most tests put in.
const P: &str = "![](n.assets/p.png)";
/// The line of `n.assets/q.png`.
const Q: &str = "![](n.assets/q.png)";

/// A rig whose note is open, with 40 x 20 PNGs at `n.assets/p.png` and `n.assets/q.png` beside it, and `body` shown in
/// its column (`enter_whole`). Thumbnails wait in the `Pump`.
fn insert_rig(body: &str) -> (Rig, Pump) {
    let r = rig(&["note"]);
    let p = pump(&r);
    seed_picture(&r, "n.assets/p.png", &crate::thumbs::test_png(40, 20));
    seed_picture(&r, "n.assets/q.png", &crate::thumbs::test_png(40, 20));
    assert!(r.open(0, false));
    whole(&r, body);
    (r, p)
}

/// `lines` put in at `at` (what a copy that landed does), then what runs before the next event.
fn insert(r: &Rig, at: super::Landing, lines: &[&str]) -> bool {
    let lines: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
    let done = r.note.column().insert_lines(&r.ui, at, &lines);
    lay_out(r);
    done
}

#[test]
fn lines_land_at_a_boundary_between_two_lines_of_a_run() {
    let (r, p) = insert_rig("a\nb\n");
    let c = r.note.column();
    assert!(insert(&r, Boundary((0, 1)), &[P]));
    assert_eq!(c.joined(), "a\n![](n.assets/p.png)\nb\n");
    assert_eq!(r.text(), c.joined(), "the mirror follows");
    assert_eq!(rows(&r), [run("a"), picture(P), run("b")]);
    assert_eq!(caret(&r), (2, 0), "the keyboard after the picture");
    assert!(!row(&r, 1).loaded);
    p.next(&r);
    assert!(row(&r, 1).loaded, "its thumbnail was asked for");
}

#[test]
fn lines_land_after_the_caret_line() {
    let (r, _p) = insert_rig("abc\nd");
    let c = r.note.column();
    focus_run(&r, 0, 1);
    assert!(insert(&r, AfterCaret, &[P]));
    assert_eq!(c.joined(), "abc\n![](n.assets/p.png)\nd");
    assert_eq!(rows(&r), [run("abc"), picture(P), run("d")]);
    assert_eq!(caret(&r), (2, 0));
    // At the end, the view's run after the trailing picture takes the keyboard.
    focus_run(&r, 2, 1);
    assert!(insert(&r, AfterCaret, &[Q]));
    assert_eq!(c.joined(), "abc\n![](n.assets/p.png)\nd\n![](n.assets/q.png)");
    assert_eq!(rows(&r), [run("abc"), picture(P), run("d"), picture(Q), run("")]);
    assert_eq!(caret(&r), (4, 0));
    // From that run, the end.
    assert!(insert(&r, AfterCaret, &[P]));
    assert_eq!(c.joined(), "abc\n![](n.assets/p.png)\nd\n![](n.assets/q.png)\n![](n.assets/p.png)");
    assert_eq!(caret(&r), (5, 0));
}

#[test]
fn lines_land_after_a_selected_picture() {
    use slint::platform::Key;
    let (r, _p) = insert_rig("a\n![](n.assets/q.png)\nb");
    let c = r.note.column();
    focus_run(&r, 0, 1);
    press(&r, &[], Key::DownArrow);
    assert_eq!(c.selected(), Some(1));
    assert!(insert(&r, AfterCaret, &[P]));
    assert_eq!(c.joined(), "a\n![](n.assets/q.png)\n![](n.assets/p.png)\nb");
    assert_eq!(rows(&r), [run("a"), picture(Q), picture(P), run("b")]);
    assert_eq!(c.selected(), None);
    assert_eq!(caret(&r), (3, 0), "the keyboard in the run after the new picture");
    // With a picture right after it, the new picture is selected: what is typed goes after it.
    press(&r, &[], Key::UpArrow);
    press(&r, &[], Key::UpArrow);
    assert_eq!(c.selected(), Some(1));
    assert!(insert(&r, AfterCaret, &[P]));
    assert_eq!(c.joined(), "a\n![](n.assets/q.png)\n![](n.assets/p.png)\n![](n.assets/p.png)\nb");
    assert_eq!(c.selected(), Some(2));
    assert!(r.ui.get_column_picking());
    r.typed("x");
    assert_eq!(c.joined(), "a\n![](n.assets/q.png)\n![](n.assets/p.png)\nx\n![](n.assets/p.png)\nb");
}

#[test]
fn two_lines_land_in_order() {
    let (r, _p) = insert_rig("a\nb");
    let c = r.note.column();
    assert!(insert(&r, Boundary((0, 1)), &[P, Q]));
    assert_eq!(c.joined(), "a\n![](n.assets/p.png)\n![](n.assets/q.png)\nb");
    assert_eq!(rows(&r), [run("a"), picture(P), picture(Q), run("b")]);
    assert_eq!(caret(&r), (3, 0));
    // Before and after a picture, and past a run's last line.
    assert!(insert(&r, Boundary((2, 0)), &[Q]));
    assert!(insert(&r, Boundary((0, 5)), &[Q]));
    assert_eq!(c.joined(), "a\n![](n.assets/q.png)\n![](n.assets/p.png)\n![](n.assets/q.png)\n![](n.assets/q.png)\nb");
    assert!(!insert(&r, Boundary((9, 0)), &[P]), "no such row");
}

#[test]
fn a_line_that_is_no_picture_lands_as_text() {
    let missing = "![](n.assets/missing.png)";
    let (r, _p) = insert_rig("a\nb");
    let c = r.note.column();
    assert!(insert(&r, Boundary((0, 1)), &[P, missing]));
    assert_eq!(c.joined(), "a\n![](n.assets/p.png)\n![](n.assets/missing.png)\nb");
    assert_eq!(rows(&r), [run("a"), picture(P), run("![](n.assets/missing.png)\nb")]);
    assert_eq!(caret(&r), (2, missing.len() as i32), "the keyboard at the end of the line");
    // In a code block, a picture's line is text, as an opening reads it.
    whole(&r, "```\ncode\n```");
    focus_run(&r, 0, 5);
    assert!(insert(&r, AfterCaret, &[P]));
    assert_eq!(c.joined(), "```\ncode\n![](n.assets/p.png)\n```");
    assert_eq!(rows(&r), [run("```\ncode\n![](n.assets/p.png)\n```")]);
}

#[test]
fn an_insert_is_one_undo_step() {
    let (r, _p) = insert_rig("abc\nd");
    let c = r.note.column();
    freeze(&r);
    focus_run(&r, 0, 3);
    r.typed("x");
    assert_eq!(c.joined(), "abcx\nd");
    assert!(insert(&r, AfterCaret, &[P, Q]));
    assert_eq!(c.joined(), "abcx\n![](n.assets/p.png)\n![](n.assets/q.png)\nd");
    assert!(undo(&r));
    assert_eq!(c.joined(), "abcx\nd", "both lines go at once; the typing stays");
    assert_eq!(rows(&r), [run("abcx\nd")]);
    assert_eq!(caret(&r), (0, 4), "the keyboard back where it was");
    assert!(redo(&r));
    assert_eq!(c.joined(), "abcx\n![](n.assets/p.png)\n![](n.assets/q.png)\nd");
    assert_eq!(caret(&r), (3, 0));
    assert!(undo(&r));
    assert!(undo(&r));
    assert_eq!(c.joined(), "abc\nd");
}

#[test]
fn a_read_only_note_refuses_an_insert() {
    let (r, _p) = insert_rig("a\nb");
    let c = r.note.column();
    let g = c.generation();
    r.ui.set_read_only(true);
    lay_out(&r);
    assert!(!insert(&r, AfterCaret, &[P]));
    assert!(!insert(&r, Boundary((0, 1)), &[P]));
    assert_eq!(c.joined(), "a\nb");
    assert_eq!(rows(&r), [run("a\nb")]);
    assert_eq!(c.generation(), g, "nothing changed");
    assert!(!undo(&r), "no step");
    assert_eq!(c.hover_files(&r.ui, 0.0), None, "no drop line");
    assert_eq!(c.hover_end(), None);
}

#[test]
fn no_lines_or_no_column_changes_nothing() {
    let (r, _p) = insert_rig("a\nb");
    let c = r.note.column();
    assert!(!insert(&r, AfterCaret, &[]));
    assert_eq!(c.joined(), "a\nb");
    c.leave(&r.ui);
    assert!(!insert(&r, AfterCaret, &[P]));
    assert!(!c.active());
    assert_eq!(c.hover_files(&r.ui, 0.0), None);
}

#[test]
fn hovering_files_shows_the_drop_line_at_the_nearest_boundary() {
    let (r, _p) = big_rig("a\n![s](n.assets/big.png)\nb\nc", 200, 100);
    open(&r);
    let c = r.note.column();
    // In the rows: between the b and the c, and by the picture, whose own place a drop of files changes.
    let (h0, h1) = (r.ui.row_height(0), r.ui.row_height(1));
    let below_b = h0 + h1 + r.ui.line_top(2, 2);
    assert_eq!(c.hover_files(&r.ui, below_b + 2.0), Some(below_b), "between the b and the c");
    assert_eq!(c.hover_files(&r.ui, h0 + 3.0), Some(h0), "before the picture");
    assert_eq!(c.hover_files(&r.ui, h0 + h1 - 3.0), Some(h0 + h1), "after it");
    assert_eq!(c.hover_files(&r.ui, -50.0), Some(0.0), "above the column: its top");
    assert!(c.hover_files(&r.ui, 10_000.0).is_some_and(|y| (y - r.ui.get_column_content_h()).abs() < 0.5), "below it: its end");
    assert!(c.drag.borrow().is_none(), "no picture is dragged");
    assert_eq!(c.hover_end(), Some((2, 2)));
    // In the window: the drop line shows there while files hover, and goes with them.
    let below_b = line_under(&r, 0, 2, 2);
    r.ui.set_files_y(below_b + 2.0);
    settle();
    let line = ElementHandle::find_by_element_id(&r.ui, "NoteColumn::drop-line").next().expect("the drop line");
    assert!((line.absolute_position().y + line.size().height / 2.0 - below_b).abs() < 1.5, "between the b and the c");
    assert_eq!(c.hover_end(), Some((2, 1)));
    r.ui.set_files_y(-1.0);
    settle();
    assert!(!drop_line(&r), "the drop line went");
    assert_eq!(r.text(), "a\n![s](n.assets/big.png)\nb\nc", "a hover changes nothing");
    // A note that can't be edited shows none.
    r.ui.set_read_only(true);
    r.ui.set_files_y(below_b + 2.0);
    settle();
    assert!(!drop_line(&r));
}

#[test]
fn hover_end_gives_the_last_boundary_and_ends_the_hover() {
    let (r, _p) = big_rig("a\n![s](n.assets/big.png)\nb\nc", 200, 100);
    open(&r);
    let c = r.note.column();
    let (h0, h1) = (r.ui.row_height(0), r.ui.row_height(1));
    assert_eq!(c.hover_end(), None, "no hover");
    c.hover_files(&r.ui, 0.0);
    c.hover_files(&r.ui, h0 + h1 - 3.0);
    assert_eq!(c.hover_end(), Some((1, 1)), "the last one shown: after the picture");
    assert_eq!(c.hover_end(), None, "the hover is over");
    // A boundary in a column that changed since it showed is none.
    c.hover_files(&r.ui, h0 + 3.0);
    focus_run(&r, 0, 1);
    r.typed("x");
    assert_eq!(c.hover_end(), None);
    // Hovering again measures the column as it is now.
    c.hover_files(&r.ui, h0 + 3.0);
    assert_eq!(c.hover_end(), Some((1, 0)));
}

#[test]
fn the_generation_changes_with_every_edit_to_the_column() {
    let (r, _p) = insert_rig("a\nb");
    let c = r.note.column();
    freeze(&r);
    let mut seen = vec![c.generation()];
    let mut changed = |what: &str| {
        let g = c.generation();
        assert!(!seen.contains(&g), "{what}");
        seen.push(g);
    };
    focus_run(&r, 0, 1);
    r.typed("x");
    changed("typing");
    assert!(insert(&r, AfterCaret, &[P]));
    changed("an insert");
    assert!(undo(&r));
    changed("an undo");
    assert!(redo(&r));
    changed("a redo");
    assert!(c.remove_picture(&r.ui, 1));
    changed("a picture removed");
    whole(&r, "a\nb");
    changed("a new opening");
    let g = c.generation();
    c.hover_files(&r.ui, 0.0);
    focus_run(&r, 0, 0);
    assert_eq!(c.generation(), g, "a hover or a caret's move changes nothing");
}

// ---- a note with pictures reads formatted around them (spec "Reading view")

/// A note with a picture between two runs, its first run styled.
const READ: &str = "one **two**\n![](n.assets/s.png)\nthree four";

/// The reading view's lines.
fn reading_lines(r: &Rig) -> Vec<crate::BLine> {
    r.ui.get_reading_lines().iter().collect()
}

/// Opens the note as from the list (it reads formatted, over its column) and lets the column lay out and take the
/// keyboard, under the view.
fn open_reading(r: &Rig) {
    assert!(r.open(0, false));
    lay_out(r);
    assert!(r.ui.get_column_mode(), "a column under the view");
    assert!(r.ui.get_note_reading(), "read formatted");
}

/// The middle of the reading view's `k`-th picture, 16 px into it.
fn reading_picture_point(r: &Rig, k: usize) -> slint::LogicalPosition {
    let view = ElementHandle::find_by_element_type_name(&r.ui, "ReadingView").next().expect("the reading view");
    let block = view.query_descendants().match_type_name("PictureBlock").find_all().into_iter().nth(k).expect("the picture");
    let (p, s) = (block.absolute_position(), block.size());
    slint::LogicalPosition::new(p.x + 16.0, p.y + s.height / 2.0)
}

/// Where the keyboard is in the body, once a click ended reading.
fn read_caret(r: &Rig) -> usize {
    assert!(!r.ui.get_note_reading(), "the click ended reading");
    lay_out(r);
    r.note.column().caret_at(&r.ui).expect("the keyboard in a run")
}

/// Opens the note, reading, and clicks its line `label` `dx` in from its left, a second after the last click (never a
/// double click's second): where the keyboard lands in the body.
fn click_line(r: &Rig, label: &str, dx: f32) -> usize {
    open_reading(r);
    let label = label.to_string();
    let e = ElementHandle::find_by_element_type_name(&r.ui, "ReadingView")
        .next()
        .expect("the reading view")
        .query_descendants()
        .match_predicate({
            let label = label.clone();
            move |e| e.accessible_label().is_some_and(|l| l == label.as_str())
        })
        .find_first()
        .unwrap_or_else(|| panic!("no line {label:?}"));
    let at = slint::LogicalPosition::new(e.absolute_position().x + dx, e.absolute_position().y + e.size().height / 2.0);
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1000));
    click(r, at, slint::platform::PointerEventButton::Left);
    read_caret(r)
}

#[test]
fn a_note_with_pictures_reads_formatted_around_them() {
    let (r, p) = pic_rig(READ);
    open_reading(&r);
    let lines = reading_lines(&r);
    assert_eq!(lines.iter().map(|l| l.kind).collect::<Vec<_>>(), [0, 6, 0], "a line, the picture, a line");
    assert_eq!((lines[0].text.as_str(), lines[2].text.as_str()), ("one two", "three four"));
    // Parsed once, whole: its first line is its title, bold, and the run after the picture is no title of its own.
    assert!(r.ui.get_reading_titled());
    assert_eq!(lines[0].styled, slint::StyledText::from_markdown("**one two**").unwrap());
    assert_eq!(lines[2].styled, slint::StyledText::from_markdown("three four").unwrap());
    // The picture as the column shows it: at its size, then its thumbnail once it arrives.
    let pic = row(&r, 1);
    assert_eq!((lines[1].w, lines[1].h, lines[1].loaded), (pic.w, pic.h, false));
    assert_eq!(lines[1].text, pic.label);
    p.next(&r);
    let (line, pic) = (reading_lines(&r).remove(1), row(&r, 1));
    assert!(pic.loaded && line.loaded, "the thumbnail shows in the reading view too");
    assert_eq!((line.image, line.w, line.h), (pic.image, pic.w, pic.h));
    assert!(r.ui.get_note_reading(), "still reading");
    assert_eq!(r.text(), READ, "the editor holds the note's text");
}

/// A click on the text after a picture puts the keyboard on the character clicked, in that run: the left edge of "four"
/// (found by halving: further right, further along) is its first byte.
#[test]
fn a_click_in_the_run_after_a_picture_puts_the_caret_there() {
    let (r, _p) = pic_rig(READ);
    let four = READ.find("four").unwrap();
    // Where a click `dx` into the line lands, the note opened afresh each time.
    let at = |dx: f32| {
        let at = click_line(&r, "three four", dx);
        assert!(r.key(NavKey::Esc));
        at
    };
    assert_eq!(at(1.0), READ.find("three").unwrap(), "its first character");
    let (mut lo, mut hi) = (1.0_f32, 200.0_f32);
    assert_eq!(at(hi), READ.len(), "past its text: its end");
    while hi - lo > 0.25 {
        let mid = (lo + hi) / 2.0;
        if at(mid) >= four {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    assert_eq!(click_line(&r, "three four", hi), four, "on \"four\"");
    assert_eq!(caret(&r), (2, 6), "in the run after the picture");
    assert_eq!(r.text(), READ, "nothing typed");
}

#[test]
fn a_click_on_a_picture_ends_reading_at_the_text_after_it() {
    let (r, _p) = pic_rig(READ);
    let got = previews(&r);
    open_reading(&r);
    click(&r, reading_picture_point(&r, 0), slint::platform::PointerEventButton::Left);
    assert_eq!(read_caret(&r), READ.find("three").unwrap());
    assert_eq!(caret(&r), (2, 0), "at the start of the run after it");
    assert!(got.borrow().is_empty(), "it opened nothing full size");
    assert_eq!(r.text(), READ);
}

/// `READ` ending with a line break.
fn read_lf() -> String {
    format!("{READ}\n")
}

/// `READ` in CRLF, ending with a line break.
fn read_crlf() -> String {
    format!("{}\r\n", READ.replace('\n', "\r\n"))
}

/// Where the last run ends in `body`: before its last line break.
fn run_end(body: &str) -> usize {
    body.trim_end_matches(['\r', '\n']).len()
}

/// `body` with `typed` at the end of its last run.
fn typed_at_end(body: &str, typed: &str) -> String {
    let end = run_end(body);
    format!("{}{typed}{}", &body[..end], &body[end..])
}

/// `body` opens reading; arrows end nothing and move no caret; a typed key ends reading and types at the end, and typing
/// goes on after it, in order.
fn types_at_the_end(body: &str) {
    use slint::platform::{Key, WindowEvent};
    let (r, _p) = pic_rig(body);
    open_reading(&r);
    let c = r.note.column();
    // An arrow doesn't end reading, and moves no caret under the view: none selects the picture or leaves the end.
    for k in [Key::UpArrow, Key::LeftArrow, Key::LeftArrow] {
        pointer(&r, WindowEvent::KeyPressed { text: k.into() });
        pointer(&r, WindowEvent::KeyReleased { text: k.into() });
        lay_out(&r);
        assert!(r.ui.get_note_reading(), "{k:?} leaves it reading");
        assert_eq!((c.selected(), c.caret_at(&r.ui)), (None, Some(run_end(body))), "{k:?}");
    }
    r.typed("x");
    assert!(!r.ui.get_note_reading(), "the key ended reading");
    lay_out(&r);
    assert_eq!(r.text(), typed_at_end(body, "x"), "the key typed at the end");
    assert_eq!(c.caret_at(&r.ui), Some(run_end(body) + 1), "after what it typed");
    r.typed("y");
    lay_out(&r);
    assert_eq!(r.text(), typed_at_end(body, "xy"), "typing goes on there");
}

#[test]
fn a_typed_key_in_a_note_with_pictures_types_at_the_end() {
    types_at_the_end(READ);
}

#[test]
fn a_typed_key_types_at_the_end_of_a_note_ending_in_a_line_break() {
    types_at_the_end(&read_lf());
}

#[test]
fn a_typed_key_types_at_the_end_of_a_crlf_note_ending_in_a_line_break() {
    types_at_the_end(&read_crlf());
}

/// Keys scroll a long formatted note with a picture as they scroll one in the single editor; none reaches the column under
/// it, whose keyboard stays at the end with nothing selected, so the key that ends reading types there.
#[test]
fn keys_scroll_a_reading_column_note() {
    let body = format!("top\n![](n.assets/s.png)\n{}", (0..40).map(|i| format!("row {i}")).collect::<Vec<_>>().join("\n\n"));
    let (r, _p) = pic_rig(&body);
    open_reading(&r);
    let c = r.note.column();
    crate::panel::note_ctl::tests::keys_scroll(&r, "row 39");
    lay_out(&r);
    assert_eq!((c.selected(), c.caret_at(&r.ui)), (None, Some(body.len())), "the keyboard where it was");
    crate::panel::note_ctl::tests::scroll_key(&r, slint::platform::Key::DownArrow, true);
    r.typed("x");
    assert!(!r.ui.get_note_reading(), "the key ended reading");
    lay_out(&r);
    assert_eq!(r.text(), format!("{body}x"), "typed at the end");
}

/// `body` opens reading; a click below its last line ends reading with the keyboard at the end, and typing goes on
/// there, in order.
fn a_click_below_types_at_the_end(body: &str) {
    let (r, _p) = pic_rig(body);
    open_reading(&r);
    let view = ElementHandle::find_by_element_type_name(&r.ui, "ReadingView").next().expect("the reading view");
    let last = view
        .query_descendants()
        .match_predicate(|e| e.accessible_label().is_some_and(|l| l == "three four"))
        .find_first()
        .expect("the last line");
    let below = last.absolute_position().y + last.size().height + 6.0;
    let bottom = view.absolute_position().y + view.size().height;
    assert!(below < bottom, "room below the last line: {below} < {bottom}");
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1000));
    click(&r, slint::LogicalPosition::new(last.absolute_position().x + 10.0, below), slint::platform::PointerEventButton::Left);
    assert_eq!(read_caret(&r), run_end(body), "at the end");
    r.typed("x");
    lay_out(&r);
    r.typed("y");
    lay_out(&r);
    assert_eq!(r.text(), typed_at_end(body, "xy"), "in order, at the end");
}

#[test]
fn a_click_below_the_last_line_of_a_note_ending_in_a_line_break_types_at_the_end() {
    a_click_below_types_at_the_end(&read_lf());
}

#[test]
fn a_click_below_the_last_line_of_a_crlf_note_types_at_the_end() {
    a_click_below_types_at_the_end(&read_crlf());
}

/// A picture whose thumbnail can't be read turns into its line of text while the note reads: the view reads the column
/// again, that line among its text.
#[test]
fn a_picture_that_fails_to_load_while_reading_reads_as_its_line() {
    let r = rig(&[READ]);
    seed_picture(&r, "n.assets/s.png", &broken_png(40, 20));
    let p = pump(&r);
    open_reading(&r);
    assert_eq!(reading_lines(&r).iter().map(|l| l.kind).collect::<Vec<_>>(), [0, 6, 0]);
    p.next(&r);
    assert_eq!(rows(&r), [run(READ)], "the column made it text");
    assert!(r.ui.get_note_reading(), "still reading");
    let lines = reading_lines(&r);
    assert!(lines.iter().all(|l| l.kind == 0), "no picture: {:?}", lines.iter().map(|l| l.text.to_string()).collect::<Vec<_>>());
    assert!(lines.iter().any(|l| l.text.contains("![](n.assets/s.png)")), "its line reads as text");
    assert_eq!(r.text(), READ);
}

/// What loads another text into the column ends reading, as in the single editor: a reload after an outside change.
#[test]
fn a_reload_while_a_column_reads_ends_it() {
    let (r, _p) = pic_rig(READ);
    open_reading(&r);
    let path = note_path(&r);
    let was = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, was.replace("three four", "three four five")).unwrap();
    r.nav.notes_changed();
    assert!(!r.ui.get_note_reading(), "the reload shows the column plain");
    assert!(r.ui.get_column_mode());
    assert!(r.text().ends_with("three four five"), "{:?}", r.text());
}

/// A note of pictures alone has nothing to format: it opens in its column, plain.
#[test]
fn a_note_of_pictures_alone_opens_plain() {
    let (r, _p) = pic_rig("![](n.assets/s.png)\n");
    assert!(r.open(0, false));
    assert!(r.ui.get_column_mode());
    assert!(!r.ui.get_note_reading());
}
