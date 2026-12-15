//! `BrowseCtl`'s page: its rows, links, selection, pictures and scrolling. Geometry is fed through `set_geometry` (each
//! row 100 px tall unless said); thumbnails come through the hop into a channel the test runs them from.
use super::actions::fm;
use super::add::select_note;
use super::editing::{edit_rig, settle};
use super::*;
#[cfg(target_os = "macos")]
use std::collections::HashMap;
use notrino_core::RowPictures;

/// The window's rows.
fn rows(r: &Rig) -> Vec<BRow> {
    r.win.get_rows().iter().collect()
}

fn row_at(r: &Rig, i: usize) -> BRow {
    r.win.get_rows().row_data(i).unwrap_or_else(|| panic!("no row {i}"))
}

fn kinds(r: &Rig) -> Vec<i32> {
    rows(r).iter().map(|x| x.kind).collect()
}

fn lines(b: &BRow) -> Vec<BLine> {
    b.lines.iter().collect()
}

fn chips(b: &BRow) -> Vec<BChip> {
    b.chips.iter().collect()
}

/// The window's row that shows the note `rel`.
fn row_of(r: &Rig, rel: &str) -> usize {
    let m = r.b.model();
    m.rows().iter().position(|x| x.rel_path.as_deref() == Some(Path::new(rel))).unwrap_or_else(|| panic!("no row for {rel}"))
}

/// Feeds every row its geometry, as the window's rows report it: row `i` is `h(i)` tall, under the rows above it.
fn lay_out(r: &Rig, h: impl Fn(usize) -> f32) {
    let n = r.win.get_rows().row_count();
    let mut y = 0.0;
    for i in 0..n {
        r.b.set_geometry(i, y, h(i));
        y += h(i);
    }
}

/// Every row 100 px tall.
fn lay(r: &Rig) {
    lay_out(r, |_| 100.0);
}

/// The user scrolls the stream to `y`.
fn scroll(r: &Rig, y: f32) {
    r.win.set_viewport_y(y);
    r.win.invoke_scrolled();
}

/// Thumbnail deliveries go into a channel the test runs them from (`arrive`): the rig has no event loop.
fn pump(r: &Rig) -> mpsc::Receiver<Delivery> {
    let (tx, rx) = mpsc::channel::<Delivery>();
    let tx = Mutex::new(tx);
    r.b.set_hop(move |d| {
        let _ = tx.lock().unwrap().send(d);
    });
    rx
}

/// Runs the next `n` thumbnail deliveries on the ctl, waiting for each (the timeout only guards against a hang).
fn arrive(r: &Rig, rx: &mpsc::Receiver<Delivery>, n: usize) {
    for _ in 0..n {
        let d = rx.recv_timeout(std::time::Duration::from_secs(60)).expect("a thumbnail delivery");
        d(&r.b);
    }
}

/// Writes a PNG of `w` × `h` at `rel` in `root`.
fn picture(root: &Path, rel: &str, w: u32, h: u32) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, crate::thumbs::test_png(w, h)).unwrap();
}

/// The path the loader found for the picture at line `j` of row `i`.
fn picture_path(r: &Rig, i: usize, j: usize) -> PathBuf {
    match &r.b.model().rows()[i].items[j] {
        Item::Picture(p) => p.path.clone(),
        other => panic!("not a picture: {other:?}"),
    }
}

/// The size `ctl` shows a picture of `px` at in the window now, with no stored width.
fn sized(r: &Rig, px: (f32, f32)) -> (f32, f32) {
    let scale = r.win.window().scale_factor();
    crate::panel::column_ctl::shown_size((px.0 / scale, px.1 / scale), None, r.win.get_column_w(), PICTURE_CAP)
}

/// The Day page of Nov `day`, opened from Today.
fn day_page(r: &Rig, day: u32) {
    r.b.opened();
    r.release();
    r.b.open_page(Page::Day(nov(day)));
    r.release();
}

/// `n` notes on Nov 5, ten minutes apart from 08:00, the newest first on its page: `n{i}.md` says "note {i}".
fn many(root: &Path, n: usize) {
    for i in 0..n {
        plain(root, &format!("n{i}.md"), &format!("2026-11-05T{:02}:{:02}", 8 + i / 6, (i % 6) * 10), &format!("note {i}"));
    }
}

fn work_notes(root: &Path) {
    tagged(root, "a.md", "2026-11-16T10:00", "Work", "late\n\nmore");
    tagged(root, "b.md", "2026-11-16T09:00", "Work", "early");
    tagged(root, "c.md", "2026-11-05T09:00", "Work", "old");
}

fn work(r: &Rig) {
    r.b.opened();
    r.release();
    r.b.open_page(Page::Tag("work".into()));
    r.release();
}

#[test]
fn a_tag_page_shows_its_header_and_blocks() {
    let (_d, r) = heat_rig(work_notes);
    work(&r);
    let header = (r.win.get_page_kind().to_string(), r.win.get_page_title().to_string(), r.win.get_page_meta().to_string());
    assert_eq!(header, ("Tag".into(), "#Work".into(), "3 notes · Nov 5 – Nov 16, 2026".into()));
    assert_eq!(r.win.get_page_linked(), "");
    assert_eq!(kinds(&r), [13, 12, 1, 2, 2, 1, 2]);
    let b = row_at(&r, row_of(&r, "a.md"));
    assert_eq!((b.title.as_str(), b.first_bold), ("10:00", true));
    assert_eq!(lines(&b).iter().map(|l| (l.kind, l.text.to_string())).collect::<Vec<_>>(), [(0, "late".into()), (0, "more".into())]);
    assert_eq!(b.tags.iter().map(|t| t.text.to_string()).collect::<Vec<_>>(), ["#Work"]);
    assert_eq!(rows(&r).iter().find(|x| x.kind == 1).map(|x| x.title.to_string()).as_deref(), Some("Mon, Nov 16"));
    assert_eq!(r.win.get_sel(), -1);
}

/// Each kind of line keeps its kind and depth; an append mark reads as its time.
#[test]
fn a_blocks_lines_keep_their_kinds() {
    let (_d, r) = heat_rig(|root| {
        plain(root, "n.md", "2026-11-05T09:00", "# Head\n\n### Third\n\n- one\n  - two\n\n> said\n\n```\ncode\n```\n\nplain");
    });
    day_page(&r, 5);
    let got: Vec<(i32, i32, String)> = lines(&row_at(&r, row_of(&r, "n.md"))).iter().map(|l| (l.kind, l.depth, l.text.to_string())).collect();
    let kinds: Vec<(i32, i32)> = got.iter().map(|x| (x.0, x.1)).collect();
    assert_eq!(kinds, [(1, 1), (1, 3), (2, 0), (2, 1), (3, 0), (4, 0), (0, 0)], "{got:?}");
    assert_eq!(got[4].2, "said");
    assert_eq!(crate::lines::append_label("2026-11-07 10:15"), "+ Nov 7 10:15");
}

#[test]
fn a_click_selects_and_arrows_move_the_selection_in_the_model() {
    let (_d, r) = heat_rig(work_notes);
    work(&r);
    let (a, b, c) = (row_of(&r, "a.md") as i32, row_of(&r, "b.md") as i32, row_of(&r, "c.md") as i32);
    r.win.invoke_row_clicked(a, 1);
    assert_eq!(r.win.get_sel(), a);
    assert_eq!(r.b.model().selected().map(|x| x.key.clone()), Some(row_at(&r, a as usize).key.to_string()));
    let key = |code: i32| r.win.invoke_key(code, false, false);
    assert!(key(1));
    assert_eq!(r.win.get_sel(), b);
    key(1);
    assert_eq!(r.win.get_sel(), c, "past the day's head");
    key(1);
    assert_eq!(r.win.get_sel(), c, "nothing below");
    key(0);
    assert_eq!(r.win.get_sel(), b);
    assert_eq!(r.b.model().sel_index(), Some(b as usize));
    // A double click edits (nothing until plan 4); its first click selected.
    r.win.invoke_row_clicked(c, 2);
    assert_eq!(r.win.get_sel(), c);
    assert_eq!(r.b.current(), Page::Tag("work".into()));
}

#[test]
fn the_selection_survives_a_rebuild_of_the_rows() {
    let (d, r) = heat_rig(work_notes);
    work(&r);
    let (c, n) = (row_of(&r, "c.md"), kinds(&r).len());
    r.win.invoke_row_clicked(c as i32, 1);
    let key = row_at(&r, c).key;
    tagged(d.path(), "n.md", "2026-11-17T09:00", "Work", "newest");
    crate::service::index_saved(&r.st, Path::new("n.md"));
    r.b.notes_changed();
    r.release();
    assert_eq!(kinds(&r).len(), n + 2, "a day head and a block on top");
    assert_eq!(row_of(&r, "c.md"), c + 2);
    assert_eq!(r.win.get_sel(), c as i32 + 2);
    assert_eq!(row_at(&r, c + 2).key, key);
}

/// Review Focus 2: a note that arrives above the place shown leaves that place where it was.
#[test]
fn an_outside_change_never_moves_the_page() {
    let (d, r) = heat_rig(|root| many(root, 12));
    day_page(&r, 5);
    lay(&r);
    scroll(&r, 250.0);
    let key = row_at(&r, 2).key.to_string();
    assert_eq!(r.b.anchor(), Anchor { key: Some(key.clone()), offset: 50.0 });
    plain(d.path(), "new.md", "2026-11-05T20:00", "newest");
    crate::service::index_saved(&r.st, Path::new("new.md"));
    r.b.notes_changed();
    r.release();
    assert_eq!(row_at(&r, 3).key, key, "a row on top");
    lay(&r);
    assert_eq!(r.win.get_viewport_y(), 350.0);
}

#[test]
fn back_restores_the_scroll_position_by_note_not_pixels() {
    let (d, r) = heat_rig(|root| many(root, 12));
    day_page(&r, 5);
    lay(&r);
    scroll(&r, 500.0);
    let key = row_at(&r, 5).key.to_string();
    r.b.open_page(Page::Tag("x".into()));
    r.release();
    plain(d.path(), "new.md", "2026-11-05T20:00", "newest");
    crate::service::index_saved(&r.st, Path::new("new.md"));
    r.win.invoke_back();
    assert_eq!(r.asked(), [(Page::Day(nov(5)), Seek::Newest)]);
    r.release();
    assert_eq!(row_at(&r, 6).key, key);
    lay(&r);
    assert_eq!(r.win.get_viewport_y(), 600.0, "row 5's note is at the top again, one row further down");
    assert_eq!(r.b.anchor(), Anchor { key: Some(key), offset: 0.0 });
}

/// ⌘↓ and ⌘↑ jump by day and scroll the least that shows the whole block, or its top when it is taller than the view.
#[test]
fn cmd_down_jumps_to_the_next_day_and_scrolls_to_it() {
    let (_d, r) = heat_rig(|root| {
        tagged(root, "a.md", "2026-11-16T10:00", "work", "a");
        tagged(root, "b.md", "2026-11-16T09:00", "work", "b");
        tagged(root, "c.md", "2026-11-12T10:00", "work", "c");
        tagged(root, "e.md", "2026-11-12T09:00", "work", "e");
        tagged(root, "f.md", "2026-11-05T09:00", "work", "f");
    });
    work(&r);
    assert_eq!(kinds(&r), [13, 12, 1, 2, 2, 1, 2, 2, 1, 2]);
    let (a, c, f) = (row_of(&r, "a.md"), row_of(&r, "c.md"), row_of(&r, "f.md"));
    lay_out(&r, |i| if i == f { 3000.0 } else { 300.0 });
    let vh = r.win.get_visible_height();
    assert!(vh > 300.0 && vh < 3000.0, "{vh}");
    r.win.invoke_row_clicked(a as i32, 1);
    let cmd = |code: i32| r.win.invoke_key(code, true, false);
    assert!(cmd(1));
    assert_eq!(r.win.get_sel(), c as i32);
    assert_eq!(r.win.get_viewport_y(), (c + 1) as f32 * 300.0 - vh, "the whole block shows, at the bottom");
    cmd(1);
    assert_eq!(r.win.get_sel(), f as i32);
    assert_eq!(r.win.get_viewport_y(), f as f32 * 300.0, "taller than the view: its top");
    cmd(1);
    assert_eq!(r.win.get_sel(), f as i32, "no day after it");
    cmd(0);
    assert_eq!(r.win.get_sel(), c as i32);
    assert_eq!(r.win.get_viewport_y(), c as f32 * 300.0, "above the view: its top");
}

#[test]
fn nearing_the_bottom_loads_older_notes_once() {
    let (_d, r) = heat_rig(|root| {
        for i in 0..152 {
            tagged(root, &format!("n{i}.md"), &format!("2026-11-05T{:02}:{:02}", i / 60, i % 60), "work", &format!("note {i}"));
        }
    });
    work(&r);
    assert_eq!(r.blocks().len(), CHUNK);
    assert!(r.b.model().has_older());
    lay(&r);
    let (vh, end) = (r.win.get_visible_height(), kinds(&r).len() as f32 * 100.0);
    scroll(&r, end - vh - 700.0);
    assert!(r.asked().is_empty());
    let oldest = r.b.model().oldest_cursor().unwrap();
    scroll(&r, end - vh - 500.0);
    assert_eq!(r.asked(), [(Page::Tag("work".into()), Seek::Before(oldest))]);
    scroll(&r, end - vh - 400.0);
    lay(&r);
    assert_eq!(r.asked().len(), 1, "once");
    r.release();
    assert_eq!(r.blocks().len(), 152);
    assert!(!r.b.model().has_older());
}

/// `n` notes tagged work on Nov 5, a minute apart from midnight, the newest first on its page: `n{i}.md` says
/// "note {i}".
fn work_many(root: &Path, n: usize) {
    for i in 0..n {
        tagged(root, &format!("n{i}.md"), &format!("2026-11-05T{:02}:{:02}", i / 60, i % 60), "work", &format!("note {i}"));
    }
}

/// Lays the rows out (100 px each) and scrolls to the stream's end.
fn to_end(r: &Rig) {
    lay(r);
    let end = r.win.get_rows().row_count() as f32 * 100.0;
    scroll(r, end - r.win.get_visible_height());
}

/// Back up through "Show newer" past `MAX_LOADED` (the oldest notes cut again), the older notes load again near the
/// end: from the cursor asked for once before.
#[test]
fn older_notes_load_again_once_newer_ones_cut_them() {
    use crate::browse::model::MAX_LOADED;
    let (_d, r) = heat_rig(|root| work_many(root, MAX_LOADED + 2));
    work(&r);
    for _ in 0..3 {
        to_end(&r);
        assert!(matches!(r.asked().as_slice(), [(_, Seek::Before(_))]), "{:?}", r.asked());
        r.release();
    }
    assert_eq!(r.b.model().loaded(), MAX_LOADED, "the newest two were cut");
    assert!(r.b.model().has_newer() && !r.b.model().has_older());
    r.win.invoke_row_clicked(kinds(&r).iter().position(|&k| k == 7).expect("Show newer") as i32, 1);
    r.release();
    assert!(r.b.model().has_older(), "the oldest two were cut");
    let oldest = r.b.model().oldest_cursor().unwrap();
    to_end(&r);
    assert_eq!(r.asked(), [(Page::Tag("work".into()), Seek::Before(oldest))]);
    r.release();
    assert!(!r.b.model().has_older());
}

/// A refresh at the top with two chunks loaded reloads one: the older notes load again near its end.
#[test]
fn older_notes_load_again_after_a_refresh_at_the_top() {
    let (_d, r) = heat_rig(|root| work_many(root, CHUNK + 2));
    work(&r);
    to_end(&r);
    r.release();
    assert_eq!(r.blocks().len(), CHUNK + 2);
    scroll(&r, 0.0);
    r.b.notes_changed();
    assert_eq!(r.asked(), [(Page::Tag("work".into()), Seek::Newest)]);
    r.release();
    assert_eq!(r.blocks().len(), CHUNK);
    let oldest = r.b.model().oldest_cursor().unwrap();
    to_end(&r);
    assert_eq!(r.asked(), [(Page::Tag("work".into()), Seek::Before(oldest))]);
}

/// A chunk of older notes that failed to load isn't asked for again at once (no loop while the rows report their
/// places), but the next scroll asks again.
#[test]
fn a_failed_chunk_of_older_notes_is_asked_again_on_the_next_scroll() {
    let (_d, r) = heat_rig(|root| work_many(root, CHUNK + 2));
    work(&r);
    to_end(&r);
    let (gen, page, seek) = match r.held.borrow_mut().pop_front() {
        Some(Reply::Page { gen, page, seek, .. }) => (gen, page, seek),
        other => panic!("{other:?}"),
    };
    let e = crate::error::AppError::new(crate::error::Op::BrowsePage, crate::error::Cause::Other);
    r.b.on_reply(Reply::Page { gen, page: page.clone(), seek: seek.clone(), data: Err(e) });
    lay(&r);
    assert!(r.asked().is_empty(), "not again at once");
    scroll(&r, r.win.get_viewport_y() - 50.0);
    assert_eq!(r.asked(), [(page, seek)]);
    r.release();
    assert_eq!(r.blocks().len(), CHUNK + 2);
}

#[test]
fn show_newer_appears_after_a_date_jump_and_loads_newer_notes() {
    let (_d, r) = heat_rig(|root| {
        tagged(root, "a.md", "2026-11-16T09:00", "work", "a");
        tagged(root, "b.md", "2026-11-12T09:00", "work", "b");
        tagged(root, "c.md", "2026-11-05T09:00", "work", "c");
        tagged(root, "e.md", "2026-11-03T09:00", "work", "e");
    });
    work(&r);
    lay(&r);
    scroll(&r, 120.0);
    r.win.invoke_day_clicked(cell(&r, 6));
    assert_eq!(r.asked(), [(Page::Tag("work".into()), Seek::From(nov(6)))]);
    r.release();
    assert_eq!(kinds(&r), [13, 7, 12, 1, 2, 1, 2]);
    let newer = kinds(&r).iter().position(|&k| k == 7).expect("Show newer");
    assert_eq!(row_at(&r, newer).title, "Show newer");
    assert_eq!(r.win.get_viewport_y(), 0.0, "the first row at the top");
    lay(&r);
    let at = on_screen(&r, "c.md");
    let newest = r.b.model().newest_cursor().unwrap();
    r.win.invoke_row_clicked(newer as i32, 1);
    assert_eq!(r.asked(), [(Page::Tag("work".into()), Seek::After(newest))]);
    r.release();
    assert_eq!(r.blocks(), ["a", "b", "c", "e"]);
    assert!(!kinds(&r).contains(&7));
    lay(&r);
    assert_eq!(on_screen(&r, "c.md"), at, "the newer notes come in above the place shown");
    // ⌘↑ past the first loaded day loads the newer ones; scrolled into "Show newer", the place holds too.
    r.win.invoke_day_clicked(cell(&r, 6));
    r.release();
    lay(&r);
    scroll(&r, newer as f32 * 100.0 + 50.0);
    r.win.invoke_row_clicked(row_of(&r, "c.md") as i32, 1);
    let at = on_screen(&r, "c.md");
    let newest = r.b.model().newest_cursor().unwrap();
    r.win.invoke_key(0, true, false);
    assert_eq!(r.asked(), [(Page::Tag("work".into()), Seek::After(newest))]);
    r.release();
    assert_eq!(r.blocks(), ["a", "b", "c", "e"]);
    assert_eq!(r.b.model().selected().and_then(|x| x.rel_path.clone()), Some(PathBuf::from("c.md")), "the selection stays");
    lay(&r);
    assert_eq!(on_screen(&r, "c.md"), at);
}

/// The notes change while "Show newer" is on its way: the newer notes are asked for again, and the click isn't lost.
#[test]
fn a_change_while_newer_notes_are_on_their_way_keeps_the_click() {
    let (_d, r) = heat_rig(|root| {
        tagged(root, "a.md", "2026-11-16T09:00", "work", "a");
        tagged(root, "b.md", "2026-11-12T09:00", "work", "b");
        tagged(root, "c.md", "2026-11-05T09:00", "work", "c");
        tagged(root, "e.md", "2026-11-03T09:00", "work", "e");
    });
    work(&r);
    lay(&r);
    r.win.invoke_day_clicked(cell(&r, 6));
    r.release();
    let newest = r.b.model().newest_cursor().unwrap();
    r.win.invoke_row_clicked(kinds(&r).iter().position(|&k| k == 7).expect("Show newer") as i32, 1);
    r.b.notes_changed();
    let work = Page::Tag("work".into());
    assert_eq!(r.asked(), [(work.clone(), Seek::After(newest.clone())), (work, Seek::After(newest))]);
    r.release();
    assert_eq!(r.blocks(), ["a", "b", "c", "e"]);
}

/// Where the row of the note `rel` is on screen: its top, from the top of the view.
fn on_screen(r: &Rig, rel: &str) -> f32 {
    let (y, _) = r.b.geometry()[row_of(r, rel)].expect("laid out");
    y - r.win.get_viewport_y()
}

#[test]
fn a_note_chip_opens_that_notes_day_page_scrolled_and_selected() {
    let (_d, r) = heat_rig(|root| {
        many(root, 20);
        plain(root, "a.md", "2026-11-12T09:00", "see [the note](n14.md)");
    });
    day_page(&r, 12);
    let a = row_of(&r, "a.md");
    assert_eq!(chips(&row_at(&r, a)), [BChip { label: "the note".into(), state: 0, candidates: Default::default() }]);
    r.win.invoke_chip_clicked(a as i32, 0);
    r.release();
    assert_eq!(r.b.current(), Page::Day(nov(5)));
    let i = row_of(&r, "n14.md");
    assert_eq!(r.win.get_sel(), i as i32);
    lay(&r);
    assert_eq!(r.win.get_viewport_y(), i as f32 * 100.0, "its top at the top");
    // A note the index doesn't have leaves the page as it is.
    r.b.open_note(Path::new("gone.md"));
    r.release();
    assert_eq!((r.b.current(), r.win.get_sel()), (Page::Day(nov(5)), i as i32));
}

#[test]
fn an_ambiguous_chip_lists_its_candidates_and_never_picks() {
    let (_d, r) = heat_rig(|root| {
        plain(root, "a/0942-screenshot.md", "2026-11-03T09:00", "one");
        plain(root, "b/0942-screenshot.md", "2026-11-04T09:00", "two");
        plain(root, "c.md", "2026-11-12T09:00", "see [[0942-screenshot]]");
    });
    day_page(&r, 12);
    let c = row_of(&r, "c.md");
    let chip = |r: &Rig| chips(&row_at(r, c)).remove(0);
    let listed = |r: &Rig| chip(r).candidates.iter().map(|c| c.to_string()).collect::<Vec<_>>();
    assert_eq!((chip(&r).label.as_str(), chip(&r).state), ("0942-screenshot · 2 matches", 2));
    assert!(listed(&r).is_empty());
    r.win.invoke_chip_clicked(c as i32, 0);
    assert_eq!(listed(&r), ["a/0942-screenshot.md", "b/0942-screenshot.md"]);
    assert!(r.held.borrow().is_empty(), "nothing opened");
    assert_eq!(r.b.current(), Page::Day(nov(12)));
    r.win.invoke_chip_clicked(c as i32, 0);
    assert!(listed(&r).is_empty(), "the next click folds the list");
    r.win.invoke_chip_clicked(c as i32, 0);
    r.win.invoke_candidate_clicked(c as i32, 0, 1);
    r.release();
    assert_eq!(r.b.current(), Page::Day(nov(4)));
    assert_eq!(r.b.model().selected().and_then(|x| x.rel_path.clone()), Some(PathBuf::from("b/0942-screenshot.md")));
}

/// A link several notes match, clicked outside the window (in a note the panel reads): its note opens on its day,
/// selected, the link's chip listing its candidates; at the next show while the window is shut (one step on from
/// Today), at once while it is open.
#[test]
fn a_link_from_outside_opens_its_note_listing_its_candidates() {
    let (_d, r) = heat_rig(|root| {
        plain(root, "a/0942-screenshot.md", "2026-11-03T09:00", "one");
        plain(root, "b/0942-screenshot.md", "2026-11-04T09:00", "two");
        plain(root, "c.md", "2026-11-12T09:00", "see [[0942-screenshot]]");
    });
    let link = || "notrino-link:w:0942-screenshot".to_string();
    let listed = |r: &Rig| chips(&row_at(r, row_of(r, "c.md"))).remove(0).candidates.iter().map(|c| c.to_string()).collect::<Vec<_>>();
    let selected = |r: &Rig| r.b.model().selected().and_then(|x| x.rel_path.clone());
    r.b.open_at_link(PathBuf::from("c.md"), link());
    assert!(r.asked().is_empty(), "nothing before the show");
    r.b.opened();
    r.release();
    assert_eq!(r.b.current(), Page::Day(nov(12)));
    assert!(r.win.get_can_back(), "one step on from Today");
    assert_eq!(selected(&r), Some(PathBuf::from("c.md")));
    assert_eq!(listed(&r), ["a/0942-screenshot.md", "b/0942-screenshot.md"]);
    r.b.open_page(Page::Day(nov(3)));
    r.release();
    r.b.open_at_link(PathBuf::from("c.md"), link());
    r.release();
    assert_eq!(r.b.current(), Page::Day(nov(12)));
    assert_eq!(selected(&r), Some(PathBuf::from("c.md")));
    assert_eq!(listed(&r), ["a/0942-screenshot.md", "b/0942-screenshot.md"]);
}

/// A link to a page from outside, after a link several notes match while the window was shut, takes the earlier one's
/// place: the window shows the page, and a later open of the first link's note (from inside the window) lists nothing.
#[test]
fn a_page_link_after_an_ambiguous_link_leaves_no_candidates_waiting() {
    let (_d, r) = heat_rig(|root| {
        plain(root, "a/0942-screenshot.md", "2026-11-03T09:00", "one");
        plain(root, "b/0942-screenshot.md", "2026-11-04T09:00", "two");
        plain(root, "c.md", "2026-11-12T09:00", "see [[0942-screenshot]]");
    });
    let listed = |r: &Rig| chips(&row_at(r, row_of(r, "c.md"))).remove(0).candidates.iter().map(|c| c.to_string()).collect::<Vec<_>>();
    r.b.open_at_link(PathBuf::from("c.md"), "notrino-link:w:0942-screenshot".into());
    r.b.open_link(Page::Day(nov(3)));
    r.b.opened();
    r.release();
    assert_eq!(r.b.current(), Page::Day(nov(3)), "the page link's page");
    r.b.open_note(Path::new("c.md"));
    r.release();
    assert_eq!(r.b.model().selected().and_then(|x| x.rel_path.clone()), Some(PathBuf::from("c.md")));
    assert!(listed(&r).is_empty(), "no candidates listed: {:?}", listed(&r));
}

#[test]
fn an_unresolved_chip_does_nothing() {
    let (_d, r) = heat_rig(|root| plain(root, "c.md", "2026-11-12T09:00", "see [[nowhere]]"));
    day_page(&r, 12);
    let c = row_of(&r, "c.md");
    assert_eq!(chips(&row_at(&r, c)), [BChip { label: "nowhere".into(), state: 3, candidates: Default::default() }]);
    r.win.invoke_chip_clicked(c as i32, 0);
    assert!(r.held.borrow().is_empty());
    assert_eq!(r.b.current(), Page::Day(nov(12)));
    assert_eq!(chips(&row_at(&r, c))[0].candidates.row_count(), 0);
}

#[test]
fn a_tag_pill_opens_the_tag_page() {
    let (_d, r) = heat_rig(|root| tagged(root, "c.md", "2026-11-12T09:00", "Work", "x"));
    day_page(&r, 12);
    let c = row_of(&r, "c.md");
    assert_eq!(row_at(&r, c).tags.iter().map(|t| t.text.to_string()).collect::<Vec<_>>(), ["#Work"]);
    r.win.invoke_row_clicked(c as i32, 1);
    r.win.invoke_tag_clicked(c as i32, 0);
    assert_eq!(r.asked(), [(Page::Tag("work".into()), Seek::Newest)]);
    assert_eq!(r.b.current(), Page::Tag("work".into()));
}

/// `s` as Slint reads markup.
fn md(s: &str) -> slint::StyledText {
    slint::StyledText::from_markdown(s).unwrap()
}

/// A block's lines carry their inline styles to the window: the first line of several bold, a paragraph's bold and code
/// kept. A code block stays plain.
#[test]
fn a_styled_line_reaches_the_block() {
    let (_d, r) = heat_rig(|root| {
        plain(root, "a.md", "2026-11-12T09:00", "title\n\nsome **bold** and `code`\n\n```\nfn x() {}\n```");
    });
    day_page(&r, 12);
    let l = lines(&row_at(&r, row_of(&r, "a.md")));
    assert_eq!((l[0].rich, &l[0].styled), (true, &md("**title**")));
    assert_eq!((l[1].rich, l[1].text.as_str(), &l[1].styled), (true, "some bold and code", &md("some **bold** and `code`")));
    assert!(!l[2].rich, "a code block is drawn plain");
    assert_eq!(l[2].text, "fn x() {}");
}

/// A note typed in lines keeps them: its first line a block of its own, bold (its title), the rest a line apart each;
/// a style across a break is styled on both sides of it; a single Return draws as a hard break does.
#[test]
fn a_notes_typed_lines_stay_lines_its_first_its_title() {
    let (_d, r) = heat_rig(|root| {
        plain(root, "a.md", "2026-11-12T09:00", "Title\nbody\nmore");
        plain(root, "b.md", "2026-11-12T10:00", "**a\nb**");
        plain(root, "c.md", "2026-11-12T11:00", "x\n\n*one\ntwo*");
        plain(root, "d.md", "2026-11-12T12:00", "x\n\n*one  \ntwo*");
    });
    day_page(&r, 12);
    let a = row_at(&r, row_of(&r, "a.md"));
    let got: Vec<(i32, String, bool)> = lines(&a).iter().map(|l| (l.kind, l.text.to_string(), l.rich)).collect();
    assert_eq!(got, [(0, "Title".into(), true), (0, "body\nmore".into(), true)]);
    assert!(a.first_bold);
    let l = lines(&a);
    assert_eq!((&l[0].styled, &l[1].styled), (&md("**Title**"), &md("body\nmore")));
    let b = lines(&row_at(&r, row_of(&r, "b.md")));
    assert_eq!((b[0].rich, &b[0].styled, b[1].rich, &b[1].styled), (true, &md("**a**"), true, &md("**b**")));
    let (c, d) = (lines(&row_at(&r, row_of(&r, "c.md"))), lines(&row_at(&r, row_of(&r, "d.md"))));
    assert_eq!((c[1].text.as_str(), c[1].rich, &c[1].styled), ("one\ntwo", true, &md("*one*\n*two*")));
    assert_eq!((&c[1].text, c[1].rich, &c[1].styled), (&d[1].text, d[1].rich, &d[1].styled), "as its hard-break twin");
}

/// A block shows its first thirty typed lines: a note typed `Title⏎` and 40 lines shows its title and 29 lines, "Show
/// 11 more lines", and all 40 once shown. A line cut inside a style stays styled, its markup balanced where it is cut.
#[test]
fn a_note_typed_in_lines_shows_thirty_of_them_styled() {
    let words = |n: usize| (0..n).map(|i| format!("w{i}")).collect::<Vec<_>>();
    let (_d, r) = heat_rig(|root| {
        plain(root, "a.md", "2026-11-12T09:00", &format!("Title\n{}", words(40).join("\n")));
        plain(root, "b.md", "2026-11-12T10:00", &format!("x\n\n**{}**", words(40).join("\n")));
    });
    day_page(&r, 12);
    let a = row_of(&r, "a.md");
    let shown = |i: usize| lines(&row_at(&r, i)).iter().map(|l| (l.text.to_string(), l.rich)).collect::<Vec<_>>();
    assert_eq!(shown(a), [("Title".into(), true), (words(29).join("\n"), true)]);
    assert_eq!(row_at(&r, a).more_lines, 11);
    r.win.invoke_more_lines_clicked(a as i32);
    assert_eq!((shown(a)[1].0.clone(), row_at(&r, a).more_lines), (words(40).join("\n"), 0));
    let b = lines(&row_at(&r, row_of(&r, "b.md")));
    let bold = words(29).iter().map(|w| format!("**{w}**")).collect::<Vec<_>>().join("\n");
    assert_eq!((b[1].text.to_string(), b[1].rich, &b[1].styled), (words(29).join("\n"), true, &md(&bold)));
    assert_eq!(row_at(&r, row_of(&r, "b.md")).more_lines, 11);
}

/// A paragraph of three typed lines is three lines tall in its block, as tall as its hard-break twin, and the line
/// under it starts below it.
#[test]
fn a_paragraph_of_typed_lines_is_as_tall_as_its_lines() {
    let (_d, r) = heat_rig(|root| {
        plain(root, "a.md", "2026-11-12T09:00", "x\n\none\ntwo\nthree\n\nend");
        plain(root, "b.md", "2026-11-12T10:00", "y\n\nuno  \ndos  \ntres");
    });
    r.win.window().set_size(slint::LogicalSize::new(1040.0, 720.0));
    r.win.show().unwrap();
    day_page(&r, 12);
    let text = |label: &str| {
        let is_text = |e: &ElementHandle| e.accessible_role() == Some(AccessibleRole::Text);
        let all = ElementHandle::find_by_accessible_label(&r.win, label).filter(is_text);
        all.map(|e| (e.absolute_position().y, e.size().height)).collect::<Vec<_>>()
    };
    let one = text("x")[0].1;
    let [(soft_y, soft_h)] = text("one\ntwo\nthree")[..] else { panic!("not one line: {:?}", text("one\ntwo\nthree")) };
    let [(_, hard_h)] = text("uno\ndos\ntres")[..] else { panic!("not one line: {:?}", text("uno\ndos\ntres")) };
    assert!(soft_h > 2.5 * one && soft_h < 3.5 * one, "three lines ({soft_h} vs one line's {one})");
    assert_eq!(soft_h, hard_h, "as its hard-break twin");
    let [(end_y, _)] = text("end")[..] else { panic!("no end line") };
    assert!(end_y >= soft_y + soft_h, "the next line starts below it");
}

/// A block's row is named by its first line on one line: a title split off, or a quote of typed lines with each break a
/// space.
#[test]
fn a_rows_label_is_its_first_line_on_one_line() {
    let (_d, r) = heat_rig(|root| {
        plain(root, "a.md", "2026-11-12T09:00", "Title\nbody");
        plain(root, "b.md", "2026-11-12T10:00", "> said\n> twice");
    });
    r.win.show().unwrap();
    day_page(&r, 12);
    assert_eq!(lines(&row_at(&r, row_of(&r, "b.md")))[0].text, "said\ntwice");
    for label in ["Title", "said twice"] {
        let mut all = ElementHandle::find_by_accessible_label(&r.win, label);
        assert!(all.any(|e| e.accessible_role() == Some(AccessibleRole::ListItem)), "no row named {label:?}");
    }
}

/// A line whose markup Slint reads as other text than the line's (its placeholder character; two emphases back to
/// back) is drawn plain.
#[test]
fn a_line_slint_misreads_falls_back_to_plain() {
    let (_d, r) = heat_rig(|root| {
        plain(root, "a.md", "2026-11-12T09:00", "odd \u{e541} **bold**");
        plain(root, "b.md", "2026-11-12T10:00", "_a_*b*");
        plain(root, "c.md", "2026-11-12T11:00", "fine **bold**");
    });
    day_page(&r, 12);
    let line = |rel: &str| lines(&row_at(&r, row_of(&r, rel))).remove(0);
    for (rel, text) in [("a.md", "odd \u{e541} bold"), ("b.md", "ab")] {
        let l = line(rel);
        assert_eq!((l.rich, &l.styled, l.text.as_str()), (false, &slint::StyledText::default(), text), "{rel}");
    }
    assert!(line("c.md").rich);
}

/// The bodies `notrino_core::blocks`' markup tests pin (all but two emphases back to back, which Slint misreads).
const MARKUP_BODIES: &[&str] = &[
    r"**bold** _it_ ~~gone~~ `code`",
    r"***both*** and **a `b` c**",
    r"*a _b_ c*",
    r"2 \* 3 < 4 & a_b [x] 50% \\ end",
    r"**bold",
    r"\# not a heading",
    r"1\. not a list",
    r"`` a`b ``",
    concat!(r"x", "\n\n", r"a <u>b</u> $x^2$ c[^1]", "\n\n", r"[^1]: note"),
    r"see ![x](a.png) here",
    r"[GC](../a.md)",
    r"[[Daily/Log|log]]",
    r"[site](https://example.com/a_b)",
    r"[mail](mailto:x@y.z)",
    r"see #Work/sub now `#code` [#in](x.md)",
    r"# Title *x* **y**",
    concat!(r"first *x*", "\n\n", r"second"),
    r"only",
    concat!(r"- a", "\n", r"- b"),
    concat!(r"> q", "\n\n", r"b"),
    concat!(r"x", "\n\n", r"**a", "  \n", r"b** c"),
    concat!(r"x", "\n\n", r"[a", "  \n", r"b](y.md)"),
    concat!(r"- a", "\n\n", r"  second", "\n", r"- b"),
    concat!("```\n", r"**x**", "\n```"),
    concat!(r"|a|**b**|", "\n", r"|-|-|", "\n", r"|1|2|", "\n\n", r"after"),
    concat!(r"a", "\n\n", r"*+ 2026-11-07 10:15*", "\n", r"b"),
    r"a `](<notrino` b",
    concat!(r"**a", "\n", r"b**"),
    concat!(r"x", "\n\n", r"**a", "\n", r"b** c"),
    "Title\nbody\nmore",
    concat!(r"**a", "\n", r"b** c"),
    concat!(r"Title *x", "\n", r"y* z", "\n\n", r"next"),
    "x\n\n`a\nb` c\nd",
];

/// Each line's markup reads back from Slint as the line's text, a title split off its paragraph too: nothing a note
/// means as text turns into styling, or goes.
#[test]
fn the_markup_reads_back_as_the_text() {
    use notrino_core::blocks::{parse_blocks, Block};
    let mut read = 0;
    for body in MARKUP_BODIES {
        for b in parse_blocks(body, &|_| None).blocks {
            let Block::Line(l) = b else { continue };
            if l.markup.is_empty() {
                continue;
            }
            let st = slint::StyledText::from_markdown(&l.markup).unwrap_or_else(|e| panic!("{body:?}: {e}"));
            assert_eq!(i_slint_core::styled_text::get_raw_text(&st), l.text, "{body:?}");
            read += 1;
        }
    }
    assert!(read >= 30, "only {read} lines read back");
}

/// Graphite's light and dark colors.
fn graphite() -> (Tokens, Tokens) {
    use crate::theme::palette::{by_id, Mode};
    use crate::theme::tokens::tokens;
    let g = by_id("graphite").unwrap();
    (tokens(&g.light, Mode::Light), tokens(&g.dark, Mode::Dark))
}

/// The frame for colors `k`.
fn chrome(k: &Tokens) -> crate::window::Chrome {
    crate::window::Chrome { dark: k.dark(), background: k.head_bg }
}

/// The text color of the tag `work`'s hue in `k`.
fn work_ink(k: &Tokens) -> String {
    crate::theme::tags::tag_colors(k).text[crate::theme::tags::tag_hue("work")].to_hex()
}

/// "about #work today", its tag in `ink`.
fn about_work(ink: &str) -> slint::StyledText {
    md(&format!(r##"about <font color="{ink}">[\#work](<notrino\-tag\:work>)</font> today"##))
}

/// An inline tag wears its tag's text color once the window has colors, and takes the new ones when they change: the
/// rows are set again in place, the page where it was.
#[test]
fn inline_tags_wear_their_tag_color() {
    let (_d, r) = heat_rig(|root| {
        many(root, 20);
        plain(root, "c.md", "2026-11-05T07:00", "about #work today");
    });
    day_page(&r, 5);
    let styled = |r: &Rig| lines(&row_at(r, row_of(r, "c.md"))).remove(0).styled;
    assert_eq!(styled(&r), md(r"about [\#work](<notrino\-tag\:work>) today"), "no colors before the window has them");
    let (light, dark) = graphite();
    r.b.apply_theme(&light, chrome(&light));
    assert_eq!(styled(&r), about_work(&work_ink(&light)));
    lay(&r);
    scroll(&r, 300.0);
    r.b.apply_theme(&dark, chrome(&dark));
    assert_ne!(work_ink(&dark), work_ink(&light));
    assert_eq!(styled(&r), about_work(&work_ink(&dark)));
    assert_eq!(r.win.get_viewport_y(), 300.0, "the rows were set in place, not replaced");
}

/// The tag colors are the window's, not the page's: they last through a close, and colors that change while the window
/// is closed show at its next open.
#[test]
fn inline_tags_keep_their_color_through_a_close() {
    let (_d, r) = heat_rig(|root| plain(root, "c.md", "2026-11-12T09:00", "about #work today"));
    let styled = |r: &Rig| lines(&row_at(r, row_of(r, "c.md"))).remove(0).styled;
    let (light, dark) = graphite();
    r.b.apply_theme(&light, chrome(&light));
    day_page(&r, 12);
    assert_eq!(styled(&r), about_work(&work_ink(&light)));
    r.b.closed();
    day_page(&r, 12);
    assert_eq!(styled(&r), about_work(&work_ink(&light)), "the same colors after a close");
    r.b.closed();
    r.b.apply_theme(&dark, chrome(&dark));
    day_page(&r, 12);
    assert_eq!(styled(&r), about_work(&work_ink(&dark)), "the colors that came while it was closed");
}

/// A link in a block's text does what its chip does: a note opens on its day, an ambiguous link lists its notes (and
/// folds them), an unresolved one does nothing. A link the row has no chip for does nothing, and opens no other chip's
/// note.
#[test]
fn a_link_in_the_text_does_what_its_chip_does() {
    let (_d, r) = heat_rig(|root| {
        many(root, 20);
        plain(root, "a.md", "2026-11-12T09:00", "see [the note](n14.md)");
    });
    day_page(&r, 12);
    let a = row_of(&r, "a.md");
    r.win.invoke_link_clicked(a as i32, "notrino-link:m:n13.md".into());
    assert!(r.held.borrow().is_empty(), "no chip of its own: not the row's other chip");
    r.win.invoke_link_clicked(a as i32, "notrino-link:m:n14.md".into());
    r.release();
    assert_eq!(r.b.current(), Page::Day(nov(5)));
    assert_eq!(r.win.get_sel(), row_of(&r, "n14.md") as i32);

    let (_d, r) = heat_rig(|root| {
        plain(root, "a/0942-screenshot.md", "2026-11-03T09:00", "one");
        plain(root, "b/0942-screenshot.md", "2026-11-04T09:00", "two");
        plain(root, "c.md", "2026-11-12T09:00", "see [[0942-screenshot]]");
    });
    day_page(&r, 12);
    let c = row_of(&r, "c.md");
    let listed = |r: &Rig| chips(&row_at(r, c))[0].candidates.iter().map(|c| c.to_string()).collect::<Vec<_>>();
    r.win.invoke_link_clicked(c as i32, "notrino-link:w:0942-screenshot".into());
    assert_eq!(listed(&r), ["a/0942-screenshot.md", "b/0942-screenshot.md"]);
    assert!(r.held.borrow().is_empty(), "nothing asked");
    r.win.invoke_link_clicked(c as i32, "notrino-link:w:0942-screenshot".into());
    assert!(listed(&r).is_empty(), "the next click folds the list");

    let (_d, r) = heat_rig(|root| {
        plain(root, "c.md", "2026-11-12T09:00", "see [[nowhere]]");
        plain(root, "d.md", "2026-11-12T10:00", "no links");
    });
    day_page(&r, 12);
    let (c, d) = (row_of(&r, "c.md"), row_of(&r, "d.md"));
    assert_eq!(chips(&row_at(&r, d)), []);
    for (i, link) in [(c, "notrino-link:w:nowhere"), (c, "notrino-link:m:notes.pdf"), (d, "notrino-link:w:0942-screenshot")] {
        r.win.invoke_link_clicked(i as i32, link.into());
        assert!(r.held.borrow().is_empty(), "{link}");
        assert_eq!(r.b.current(), Page::Day(nov(12)), "{link}");
    }
}

/// A tag in a block's text opens its Tag page, as its pill does.
#[test]
fn a_tag_in_the_text_opens_its_tag_page() {
    let (_d, r) = heat_rig(|root| tagged(root, "c.md", "2026-11-12T09:00", "Work", "x"));
    day_page(&r, 12);
    let c = row_of(&r, "c.md");
    r.win.invoke_link_clicked(c as i32, "notrino-tag:work".into());
    assert_eq!(r.asked(), [(Page::Tag("work".into()), Seek::Newest)]);
}

/// A web address in a block's text goes to the url hook (`platform::open_url` in the app); any other link with no chip
/// goes nowhere.
#[test]
fn a_web_link_goes_to_the_url_hook() {
    let (_d, r) = heat_rig(|root| plain(root, "a.md", "2026-11-12T09:00", "a"));
    let opened = Rc::new(RefCell::new(Vec::new()));
    let o = opened.clone();
    r.b.set_url_hook(move |url| o.borrow_mut().push(url.to_owned()));
    day_page(&r, 12);
    for link in ["https://example.com/a_b", "http://example.com", "HTTPS://example.com/B", "mailto:x@y.z", "notrino-link:m:mailto:x@y.z", "file:///etc/passwd"] {
        r.win.invoke_link_clicked(0, link.into());
    }
    assert_eq!(*opened.borrow(), ["https://example.com/a_b", "http://example.com", "https://example.com/B"]);
    assert!(r.held.borrow().is_empty(), "nothing asked");
}

/// A test's web address goes to the rig's log (`Rig::urls`), never to `platform::open_url`.
#[test]
fn the_rig_logs_a_web_link_and_opens_nothing() {
    let (_d, r) = heat_rig(|root| plain(root, "a.md", "2026-11-12T09:00", "a"));
    day_page(&r, 12);
    r.win.invoke_link_clicked(0, "https://example.com/a".into());
    assert_eq!(*r.urls.borrow(), ["https://example.com/a"]);
}

/// In the window: the styled line says its plain text; a click on its link opens it, and a click beside the link reaches
/// the row, which it selects.
#[test]
fn a_click_on_a_link_in_a_block_opens_it_and_one_beside_it_selects_the_row() {
    let (_d, r) = heat_rig(|root| {
        many(root, 20);
        plain(root, "a.md", "2026-11-12T09:00", "[the note](n14.md) is here");
    });
    r.win.show().unwrap();
    day_page(&r, 12);
    let a = row_of(&r, "a.md");
    let line = ElementHandle::find_by_accessible_label(&r.win, "the note is here")
        .find(|e| e.accessible_role() == Some(AccessibleRole::Text))
        .expect("the styled line, saying its plain text");
    let (p, s) = (line.absolute_position(), line.size());
    click_at(&r, LogicalPosition::new(p.x + s.width - 4.0, p.y + s.height / 2.0));
    assert_eq!(r.win.get_sel(), a as i32, "a click beside the link selects the row");
    assert_eq!(r.b.current(), Page::Day(nov(12)));
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_secs(1));
    click_at(&r, LogicalPosition::new(p.x + 4.0, p.y + s.height / 2.0));
    r.release();
    assert_eq!(r.b.current(), Page::Day(nov(5)));
}

/// In the window: a click on a link in an unselected block (an ambiguous wikilink, a tag) does what the link does, and
/// only that: the selection stays where it was and no edit starts.
#[test]
fn a_click_on_a_link_in_a_block_leaves_the_selection_and_edits_nothing() {
    let (_d, r) = heat_rig(|root| {
        plain(root, "a/0942-screenshot.md", "2026-11-03T09:00", "one");
        plain(root, "b/0942-screenshot.md", "2026-11-04T09:00", "two");
        plain(root, "c.md", "2026-11-12T09:00", "[[0942-screenshot]] is either");
        tagged(root, "w.md", "2026-11-12T10:00", "work", "#work is a tag");
    });
    r.win.show().unwrap();
    day_page(&r, 12);
    let c = row_of(&r, "c.md");
    let sel = r.win.get_sel();
    assert!(sel != c as i32 && sel != row_of(&r, "w.md") as i32, "neither is selected: {sel}");
    let start = |label: &str| {
        let line = ElementHandle::find_by_accessible_label(&r.win, label)
            .find(|e| e.accessible_role() == Some(AccessibleRole::Text))
            .unwrap_or_else(|| panic!("no styled line {label:?}"));
        let (p, s) = (line.absolute_position(), line.size());
        LogicalPosition::new(p.x + 4.0, p.y + s.height / 2.0)
    };
    let listed = || chips(&row_at(&r, c))[0].candidates.iter().map(|c| c.to_string()).collect::<Vec<_>>();
    click_at(&r, start("0942-screenshot is either"));
    settle(&r);
    assert_eq!(listed(), ["a/0942-screenshot.md", "b/0942-screenshot.md"], "the link listed its notes");
    assert_eq!(r.win.get_sel(), sel, "the selection stays");
    assert!(!r.b.editing() && r.b.session().is_none(), "no edit");
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_secs(1));
    click_at(&r, start("#work is a tag"));
    settle(&r);
    assert_eq!(r.asked(), [(Page::Tag("work".into()), Seek::Newest)], "the tag's page is asked for");
    assert_eq!(r.win.get_sel(), sel, "the selection stays");
    assert!(!r.b.editing() && r.b.session().is_none(), "no edit");
}

/// In the window: a double click on a link whose page comes before its second click leaves that click to the new page
/// as a single click (Slint counts the clicks again when the item under the pointer changes): it selects the block
/// under it and edits nothing.
#[test]
fn a_double_click_on_a_link_never_edits_a_block_of_the_page_it_opened() {
    let (_d, r) = heat_rig(|root| {
        many(root, 20);
        plain(root, "a.md", "2026-11-12T09:00", "one\n\ntwo\n\nthree\n\n[five](notrino://day/2026-11-05) here");
    });
    r.win.window().set_size(slint::LogicalSize::new(1040.0, 720.0));
    r.win.show().unwrap();
    day_page(&r, 12);
    let line = ElementHandle::find_by_accessible_label(&r.win, "five here")
        .find(|e| e.accessible_role() == Some(AccessibleRole::Text))
        .expect("the styled line");
    let (p, s) = (line.absolute_position(), line.size());
    let at = LogicalPosition::new(p.x + 4.0, p.y + s.height / 2.0);
    click_at(&r, at);
    r.release();
    settle(&r);
    assert_eq!(r.b.current(), Page::Day(nov(5)));
    // The second click, as quick and at the same place as a double click's: no move between.
    let w = r.win.window();
    w.dispatch_event(WindowEvent::PointerPressed { position: at, button: PointerEventButton::Left });
    w.dispatch_event(WindowEvent::PointerReleased { position: at, button: PointerEventButton::Left });
    r.deliver();
    settle(&r);
    let sel = r.win.get_sel();
    assert!(sel >= 0 && row_at(&r, sel as usize).kind == 2, "the click reached a block of the new page: {sel}");
    assert!(!r.b.editing() && r.b.session().is_none(), "and edits nothing");
}

/// A long styled line wraps in its block to the height its plain text has there (a table row, drawn plain), and the
/// line under it starts below it.
#[test]
fn a_long_styled_line_wraps_as_its_plain_text_does() {
    let long = "word ".repeat(80);
    let long = long.trim();
    let (_d, r) = heat_rig(|root| plain(root, "a.md", "2026-11-12T09:00", &format!("x\n\n{long}\n\n| {long} |\n|-|")));
    r.win.window().set_size(slint::LogicalSize::new(1040.0, 720.0));
    r.win.show().unwrap();
    day_page(&r, 12);
    let l = lines(&row_at(&r, row_of(&r, "a.md")));
    assert_eq!(l.iter().map(|l| (l.text == long, l.rich)).collect::<Vec<_>>(), [(false, true), (true, true), (true, false)]);
    let text = |label: &str| {
        let mut all: Vec<ElementHandle> =
            ElementHandle::find_by_accessible_label(&r.win, label).filter(|e| e.accessible_role() == Some(AccessibleRole::Text)).collect();
        all.sort_by(|a, b| a.absolute_position().y.total_cmp(&b.absolute_position().y));
        all.into_iter().map(|e| (e.absolute_position().y, e.size().height)).collect::<Vec<_>>()
    };
    let one = text("x")[0].1;
    let [(styled_y, styled_h), (plain_y, plain_h)] = text(long)[..] else { panic!("not two lines: {:?}", text(long)) };
    assert!(styled_h > 2.0 * one, "it wraps ({styled_h} vs one line's {one})");
    assert_eq!(styled_h, plain_h, "as its plain text does");
    assert!(plain_y >= styled_y + styled_h, "the next line starts below it");
}

/// Rows density draws a note's first line plain (its title elides), whatever its styles.
#[test]
fn dense_rows_stay_plain() {
    let (_d, _s, r) = rows_rig(|root| plain(root, "a.md", "2026-11-12T09:00", "**bold** words\n\nmore"));
    day_page(&r, 12);
    let b = row_at(&r, row_of(&r, "a.md"));
    assert_eq!((b.kind, b.title.as_str(), b.lines.row_count()), (3, "bold words", 0));
}

#[test]
fn a_selected_block_lists_what_links_to_it() {
    let (_d, r) = heat_rig(|root| {
        plain(root, "t.md", "2026-11-05T09:00", "the target");
        plain(root, "l1.md", "2026-11-06T09:00", "first linker [t](t.md)");
        plain(root, "l2.md", "2026-11-07T09:00", "second linker [[t]]");
    });
    day_page(&r, 5);
    let t = row_of(&r, "t.md");
    let b = row_at(&r, t);
    assert_eq!((b.back, b.expanded_links, b.linked_from.row_count()), (2, false, 0));
    r.win.invoke_row_clicked(t as i32, 1);
    r.release();
    let b = row_at(&r, t);
    let mut from: Vec<String> = b.linked_from.iter().map(|x| x.to_string()).collect();
    from.sort();
    assert_eq!(from.len(), 2);
    assert!(from[0].starts_with("first linker") && from[1].starts_with("second linker"), "{from:?}");
    assert!(b.expanded_links);
    // The "← N" chip selects its block (spec §7); a click on another block folds the list.
    r.b.open_page(Page::Day(nov(6)));
    r.release();
    r.win.invoke_back();
    r.release();
    assert_eq!(r.win.get_sel(), -1);
    r.win.invoke_back_chip_clicked(t as i32);
    assert_eq!(r.win.get_sel(), t as i32);
    r.release();
    assert!(row_at(&r, t).expanded_links);
    // A note of the list opens on its day.
    let i = row_at(&r, t).linked_from.iter().position(|x| x.starts_with("second linker")).unwrap();
    r.win.invoke_linked_from_clicked(t as i32, i as i32);
    r.release();
    assert_eq!(r.b.current(), Page::Day(nov(7)));
    assert_eq!(r.b.model().selected().and_then(|x| x.rel_path.clone()), Some(PathBuf::from("l2.md")));
}

#[test]
fn a_picture_shows_at_its_place_sized_before_its_thumbnail_arrives() {
    let (_d, r) = heat_rig(|root| {
        picture(root, "n.assets/s.png", 1600, 900);
        plain(root, "n.md", "2026-11-05T09:00", "a\n\n![](n.assets/s.png)\n\nb");
    });
    let rx = pump(&r);
    day_page(&r, 5);
    let n = row_of(&r, "n.md");
    let ls = lines(&row_at(&r, n));
    assert_eq!(ls.iter().map(|l| l.kind).collect::<Vec<_>>(), [0, 6, 0]);
    assert_eq!(ls[1].text, "s", "its label");
    let (w, h) = sized(&r, (1600.0, 900.0));
    assert!(w > 0.0);
    assert_eq!((ls[1].w, ls[1].h, ls[1].loaded), (w, h, false));
    lay(&r);
    assert_eq!(r.b.thumbs_asked(), [picture_path(&r, n, 1)]);
    arrive(&r, &rx, 1);
    let ls = lines(&row_at(&r, n));
    assert_eq!((ls[1].w, ls[1].h, ls[1].loaded), (w, h, true), "the thumbnail never changes the size");
    assert!(ls[1].image.size().width > 0);
}

/// A picture still in the cloud shows 4:3 until its thumbnail arrives, then at the thumbnail's size, the picture's
/// shape (its file is never read for its size, and a cached thumbnail leaves it in the cloud). A reload, which lists it
/// 4:3 again, keeps that size.
#[test]
fn an_evicted_picture_on_a_page_takes_its_thumbnails_shape() {
    let (_d, r) = heat_rig(|root| {
        picture(root, "n.assets/s.png", 160, 90);
        plain(root, "n.md", "2026-11-05T09:00", "a\n\n![](n.assets/s.png)\n\nb");
    });
    r.st.store.set_stand_in_check(Arc::new(|abs: &Path| abs.ends_with("s.png")));
    let rx = pump(&r);
    day_page(&r, 5);
    let n = row_of(&r, "n.md");
    let ls = lines(&row_at(&r, n));
    assert_eq!(ls.iter().map(|l| l.kind).collect::<Vec<_>>(), [0, 6, 0], "a picture");
    assert_eq!(((ls[1].w, ls[1].h), ls[1].loaded), (sized(&r, (4000.0, 3000.0)), false), "4:3");
    lay(&r);
    arrive(&r, &rx, 1);
    let ls = lines(&row_at(&r, n));
    assert_eq!(((ls[1].w, ls[1].h), ls[1].loaded), (sized(&r, (160.0, 90.0)), true), "the thumbnail's size");
    r.b.notes_changed();
    r.release();
    let ls = lines(&row_at(&r, row_of(&r, "n.md")));
    assert_eq!((ls[1].w, ls[1].h), sized(&r, (160.0, 90.0)), "kept through a reload");
}

/// Review Focus 4: a picture whose pixels don't decode keeps its placeholder at its size, and the rest of the block.
#[test]
fn a_picture_that_fails_to_decode_keeps_its_placeholder() {
    let (d, r) = heat_rig(|root| {
        let mut b = crate::thumbs::test_png(1600, 900);
        let at = b.windows(4).position(|x| x == b"IDAT").unwrap();
        b.truncate(at + 4 + 2);
        std::fs::write(root.join("s.png"), b).unwrap();
        plain(root, "n.md", "2026-11-05T09:00", "a\n\n![](s.png)\n\nb");
    });
    let rx = pump(&r);
    day_page(&r, 5);
    let n = row_of(&r, "n.md");
    let before = lines(&row_at(&r, n));
    assert_eq!(before.iter().map(|l| l.kind).collect::<Vec<_>>(), [0, 6, 0], "its header reads: a picture");
    lay(&r);
    arrive(&r, &rx, 1);
    let after = lines(&row_at(&r, n));
    assert_eq!(after.iter().map(|l| (l.kind, l.text.to_string(), l.w, l.h, l.loaded)).collect::<Vec<_>>(),
        before.iter().map(|l| (l.kind, l.text.to_string(), l.w, l.h, false)).collect::<Vec<_>>());
    scroll(&r, 0.0);
    lay(&r);
    assert_eq!(r.b.thumbs_asked().len(), 1, "never asked again");
    // Until the notes change: the file may be whole by then.
    std::fs::write(d.path().join("s.png"), crate::thumbs::test_png(1600, 900)).unwrap();
    r.b.notes_changed();
    r.release();
    lay(&r);
    assert_eq!(r.b.thumbs_asked().len(), 2);
    arrive(&r, &rx, 1);
    assert!(lines(&row_at(&r, n))[1].loaded);
}

#[test]
fn only_pictures_near_the_viewport_are_asked_for_and_far_ones_are_let_go() {
    let (_d, r) = heat_rig(|root| {
        for i in 0..200 {
            picture(root, &format!("p{i}.png"), 48, 32);
            let at = format!("2026-11-05T{:02}:{:02}", i / 60, i % 60);
            tagged(root, &format!("n{i}.md"), &at, "work", &format!("![](p{i}.png)"));
        }
    });
    let rx = pump(&r);
    // Thirty of these thumbnails (48 × 32, 4 bytes a pixel) fill the budget; more than the rows near the view hold.
    let budget = 30 * 48 * 32 * 4;
    r.b.set_picture_bytes(budget);
    work(&r);
    let n = r.win.get_rows().row_count();
    assert_eq!(r.blocks().len(), CHUNK, "the first chunk");
    let blocks: Vec<usize> = (0..n).filter(|&i| r.b.model().rows()[i].kind == RowKind::Block).collect();
    lay(&r);
    let vh = r.win.get_visible_height();
    let near: Vec<PathBuf> = blocks.iter().filter(|&&i| (i as f32) * 100.0 < 2.0 * vh).map(|&i| picture_path(&r, i, 0)).collect();
    let mut asked = r.b.thumbs_asked();
    asked.sort();
    let mut want = near.clone();
    want.sort();
    assert_eq!(asked, want, "the rows within one view of it");
    arrive(&r, &rx, near.len());
    let loaded = |r: &Rig| rows(r).iter().flat_map(|x| lines(x)).filter(|l| l.loaded).count();
    assert_eq!(loaded(&r), near.len());
    // Down the page a view at a time, to its end.
    let end = n as f32 * 100.0 - vh;
    let mut y = 0.0;
    while y < end {
        y = (y + vh).min(end);
        let had = r.b.thumbs_asked().len();
        scroll(&r, y);
        let new = r.b.thumbs_asked().len() - had;
        arrive(&r, &rx, new);
        assert!(r.b.picture_bytes_held() <= budget, "{} held", r.b.picture_bytes_held());
    }
    assert!(r.b.thumbs_asked().len() > 30);
    assert!(!lines(&row_at(&r, blocks[0]))[0].loaded && !lines(&row_at(&r, blocks[1]))[0].loaded, "the first rows let go");
    assert!(lines(&row_at(&r, n - 1))[0].loaded);
    // Back at the top, they are asked for again.
    let first = picture_path(&r, blocks[0], 0);
    scroll(&r, 0.0);
    assert_eq!(r.b.thumbs_asked().iter().filter(|p| **p == first).count(), 2);
}

#[test]
fn a_thumbnail_for_a_page_left_behind_is_dropped() {
    let (_d, r) = heat_rig(|root| {
        picture(root, "s.png", 64, 48);
        plain(root, "n.md", "2026-11-05T09:00", "![](s.png)");
    });
    let rx = pump(&r);
    day_page(&r, 5);
    lay(&r);
    assert_eq!(r.b.thumbs_asked().len(), 1);
    r.b.open_page(Page::Tag("x".into()));
    arrive(&r, &rx, 1);
    assert_eq!(r.b.shown_page(), Some(Page::Day(nov(5))), "still on screen");
    assert!(!lines(&row_at(&r, row_of(&r, "n.md")))[0].loaded);
}

#[test]
fn a_click_on_a_picture_and_space_open_it_full_size() {
    let (_d, r) = heat_rig(|root| {
        picture(root, "s.png", 64, 48);
        picture(root, "t.png", 64, 48);
        plain(root, "p.md", "2026-11-05T10:00", "a\n\n![](s.png)\n\n![](t.png)");
        plain(root, "q.md", "2026-11-05T09:00", "no picture");
    });
    day_page(&r, 5);
    let (p, q) = (row_of(&r, "p.md"), row_of(&r, "q.md"));
    r.win.invoke_row_clicked(q as i32, 1);
    r.win.invoke_block_picture_clicked(p as i32, 2);
    assert_eq!(*r.previews.borrow(), [picture_path(&r, p, 2)]);
    assert_eq!(r.win.get_sel(), q as i32, "a picture acts on its own click");
    let space = || r.win.invoke_key(4, false, false);
    space();
    assert_eq!(r.previews.borrow().len(), 1, "a block without a picture: nothing");
    r.win.invoke_row_clicked(p as i32, 1);
    space();
    assert_eq!(r.previews.borrow().last(), Some(&picture_path(&r, p, 1)), "its first picture");
}

#[test]
fn a_block_click_and_space_open_the_viewer_with_the_notes_pictures() {
    let (_d, r) = heat_rig(|root| {
        picture(root, "s.png", 64, 48);
        picture(root, "t.png", 64, 48);
        plain(root, "p.md", "2026-11-05T10:00", "a\n\n![](s.png)\n\n![](t.png)");
        plain(root, "q.md", "2026-11-05T09:00", "no picture");
    });
    let r = r.with_viewer();
    day_page(&r, 5);
    let (p, q) = (row_of(&r, "p.md"), row_of(&r, "q.md"));
    let pics: Vec<ViewPicture> = [("s", 1), ("t", 2)].map(|(label, j)| ViewPicture { path: picture_path(&r, p, j), label: label.into() }).to_vec();
    r.win.invoke_block_picture_clicked(p as i32, 1);
    r.win.invoke_block_picture_clicked(p as i32, 2);
    assert_eq!(*r.viewers.borrow(), [(pics.clone(), 0), (pics.clone(), 1)], "the note's pictures, the one clicked chosen");
    let space = || r.win.invoke_key(4, false, false);
    r.win.invoke_row_clicked(p as i32, 1);
    space();
    assert_eq!(r.viewers.borrow()[2..], [(pics, 0)], "Space: its first picture");
    r.win.invoke_row_clicked(q as i32, 1);
    space();
    assert_eq!(r.viewers.borrow().len(), 3, "a row without pictures: nothing");
    assert!(r.previews.borrow().is_empty(), "nothing opened in Preview");
}

/// In the Icon style a dense row asks for no picture (it shows a glyph); the row expanded shows its pictures.
#[test]
fn rows_density_shows_pictures_only_in_the_expanded_row() {
    let (_d, _s, r) = rows_rig(|root| {
        for i in 0..3 {
            picture(root, &format!("p{i}.png"), 64, 48);
            plain(root, &format!("n{i}.md"), &format!("2026-11-05T0{i}:00"), &format!("words {i}\n\n![](p{i}.png)"));
        }
    });
    r.b.set_row_pictures(RowPictures::Glyph);
    let _rx = pump(&r);
    day_page(&r, 5);
    assert!(!r.win.get_row_thumbs());
    assert_eq!(kinds(&r), [13, 12, 3, 3, 3]);
    assert!(rows(&r).iter().all(|x| x.lines.row_count() == 0));
    assert_eq!(rows(&r).iter().map(|x| x.pictures).collect::<Vec<_>>(), [0, 0, 1, 1, 1]);
    lay(&r);
    assert!(r.b.thumbs_asked().is_empty(), "a dense row asks for nothing");
    let one = row_of(&r, "n1.md");
    r.win.invoke_row_clicked(one as i32, 1);
    assert_eq!(kinds(&r), [13, 12, 3, 2, 3]);
    assert_eq!(lines(&row_at(&r, one)).iter().map(|l| l.kind).collect::<Vec<_>>(), [0, 6]);
    lay(&r);
    assert_eq!(r.b.thumbs_asked(), [picture_path(&r, one, 1)]);
}

/// A browse window in Rows density (the state file says so) on the notes `prep` writes, on a clock whose day is Nov 18;
/// nothing shown or asked yet. The state file's folder is the second dir.
fn rows_rig(prep: impl FnOnce(&Path)) -> (tempfile::TempDir, tempfile::TempDir, Rig) {
    let d = tempfile::tempdir().unwrap();
    prep(d.path());
    let state = tempfile::tempdir().unwrap();
    let path = state.path().join("state-notrino.toml");
    crate::statefile::update(&path, |s| s.browse = Some(crate::statefile::BrowseState { rows: true, ..Default::default() })).unwrap();
    let mut st = AppState::open(notrino_core::Settings { root: d.path().to_path_buf(), ..Default::default() }).unwrap();
    st.state_path = Some(path);
    let r = rig_on(Arc::new(st));
    r.b.set_today(Some(nov(TODAY)));
    (d, state, r)
}

/// The path of the first picture of the note on row `i` (a dense row's `picture`).
fn row_picture(r: &Rig, i: usize) -> PathBuf {
    r.b.model().rows()[i].picture.as_ref().map(|p| p.path.clone()).unwrap_or_else(|| panic!("row {i} has no picture"))
}

/// A row's thumbnail of a 1600 × 900 picture: 22 px tall, its aspect kept.
const WIDE_THUMB: (f32, f32) = (22.0 * 1600.0 / 900.0, 22.0);

/// In the Thumbnail style (the default) a dense row whose note has pictures asks for its first one at the thumbnail's
/// size, and shows it once it arrives, at the size it had before; a row without one asks for nothing. Expanded, the
/// note's pictures are asked for again at the page's size: a row's small thumbnail never stands in for a block's.
#[test]
fn a_dense_row_shows_a_thumbnail_of_its_first_picture() {
    let (_d, _s, r) = rows_rig(|root| {
        picture(root, "a.png", 1600, 900);
        picture(root, "b.png", 64, 48);
        plain(root, "p.md", "2026-11-05T10:00", "two pictures\n\n![](a.png)\n\n![](b.png)");
        plain(root, "q.md", "2026-11-05T09:00", "no picture");
    });
    let rx = pump(&r);
    day_page(&r, 5);
    assert!(r.win.get_row_thumbs(), "the default style");
    let (p, q) = (row_of(&r, "p.md"), row_of(&r, "q.md"));
    let x = row_at(&r, p);
    assert_eq!((x.kind, x.pictures, x.thumb_loaded), (3, 2, false));
    assert!((x.thumb_w - WIDE_THUMB.0).abs() < 0.01 && x.thumb_h == WIDE_THUMB.1, "{} × {}", x.thumb_w, x.thumb_h);
    assert_eq!((row_at(&r, q).pictures, row_at(&r, q).thumb_loaded), (0, false));
    lay(&r);
    let scale = r.win.window().scale_factor();
    let a = row_picture(&r, p);
    assert_eq!(r.b.thumb_asks(), [(a.clone(), (WIDE_THUMB.0 * scale).ceil() as u32)], "its first picture, at its size");
    arrive(&r, &rx, 1);
    let y = row_at(&r, p);
    assert!(y.thumb_loaded && y.thumb.size().width > 0);
    assert_eq!((y.thumb_w, y.thumb_h), (x.thumb_w, x.thumb_h), "the thumbnail never changes the size");
    r.win.invoke_row_clicked(p as i32, 1);
    assert_eq!(row_at(&r, p).kind, 2);
    lay(&r);
    let asks = r.b.thumb_asks();
    assert_eq!(asks.len(), 3, "{asks:?}");
    assert_eq!(asks[1].0, a);
    assert!(asks[1].1 > asks[0].1, "at the page's size: {asks:?}");
    assert!(!lines(&row_at(&r, p))[1].loaded, "the row's thumbnail is not the block's");
}

/// Writes a PNG at `rel` in `root` whose header reads (1600 × 900) and whose pixels don't decode.
fn broken_picture(root: &Path, rel: &str) {
    let mut b = crate::thumbs::test_png(1600, 900);
    let at = b.windows(4).position(|x| x == b"IDAT").unwrap();
    b.truncate(at + 4 + 2);
    std::fs::write(root.join(rel), b).unwrap();
}

/// A row's thumbnail that can't be read leaves the row its glyph (`pictures` still says how many), and isn't asked for
/// again.
#[test]
fn a_row_thumbnail_that_fails_leaves_the_glyph() {
    let (_d, _s, r) = rows_rig(|root| {
        broken_picture(root, "s.png");
        plain(root, "n.md", "2026-11-05T09:00", "![](s.png)");
    });
    let rx = pump(&r);
    day_page(&r, 5);
    let n = row_of(&r, "n.md");
    lay(&r);
    arrive(&r, &rx, 1);
    let x = row_at(&r, n);
    assert_eq!((x.kind, x.pictures, x.thumb_loaded, x.title.as_str(), x.dim), (3, 1, false, "s", true));
    scroll(&r, 0.0);
    lay(&r);
    assert_eq!(r.b.thumbs_asked().len(), 1, "never asked again");
}

/// Switching the style puts the rows again where they are: to Thumbnail, the near rows' pictures are asked for at once;
/// to Icon, the rows' thumbnails are let go and nothing more is asked for.
#[test]
fn switching_the_style_redraws_the_rows_in_place() {
    let (_d, _s, r) = rows_rig(|root| {
        picture(root, "a.png", 1600, 900);
        plain(root, "p.md", "2026-11-05T10:00", "words\n\n![](a.png)");
    });
    r.b.set_row_pictures(RowPictures::Glyph);
    let rx = pump(&r);
    day_page(&r, 5);
    lay(&r);
    assert!(r.b.thumbs_asked().is_empty());
    let p = row_of(&r, "p.md");
    r.b.set_row_pictures(RowPictures::Thumbnail);
    assert!(r.win.get_row_thumbs());
    assert_eq!(r.b.thumbs_asked(), [row_picture(&r, p)], "asked at once, no scroll needed");
    arrive(&r, &rx, 1);
    assert!(row_at(&r, p).thumb_loaded);
    r.b.set_row_pictures(RowPictures::Glyph);
    assert!(!r.win.get_row_thumbs());
    let x = row_at(&r, p);
    assert_eq!((x.pictures, x.thumb_loaded), (1, false));
    assert_eq!(r.b.picture_bytes_held(), 0, "let go");
    scroll(&r, 0.0);
    assert_eq!(r.b.thumbs_asked().len(), 1);
}

/// Over the picture budget, a row's thumbnail near the view stays: a page of more rows near the view than the budget
/// holds keeps them all, and asks for none again.
#[test]
fn row_thumbnails_near_the_view_are_never_let_go() {
    let (_d, _s, r) = rows_rig(|root| {
        for i in 0..80 {
            picture(root, &format!("p{i}.png"), 48, 32);
            tagged(root, &format!("n{i}.md"), &format!("2026-11-05T{:02}:{:02}", i / 60, i % 60), "work", &format!("![](p{i}.png)"));
        }
    });
    let rx = pump(&r);
    r.b.set_picture_bytes(10 * 48 * 32 * 4);
    work(&r);
    lay_out(&r, |_| 10.0);
    assert_eq!(r.b.thumbs_asked().len(), 80);
    arrive(&r, &rx, 80);
    let loaded = |r: &Rig| rows(r).iter().filter(|x| x.thumb_loaded).count();
    assert_eq!(loaded(&r), 80, "all near the view");
    scroll(&r, 5.0);
    assert_eq!(r.b.thumbs_asked().len(), 80, "none asked for again");
    assert_eq!(loaded(&r), 80);
}

/// Row thumbnails count toward the picture budget: down the page, those far from the view are let go, and asked for
/// again when they come near.
#[test]
fn row_thumbnails_far_from_the_view_are_let_go() {
    let (_d, _s, r) = rows_rig(|root| {
        for i in 0..120 {
            picture(root, &format!("p{i}.png"), 48, 32);
            tagged(root, &format!("n{i}.md"), &format!("2026-11-05T{:02}:{:02}", i / 60, i % 60), "work", &format!("![](p{i}.png)"));
        }
    });
    let rx = pump(&r);
    let budget = 30 * 48 * 32 * 4;
    r.b.set_picture_bytes(budget);
    work(&r);
    lay(&r);
    let n = r.win.get_rows().row_count();
    let vh = r.win.get_visible_height();
    arrive(&r, &rx, r.b.thumbs_asked().len());
    let end = n as f32 * 100.0 - vh;
    let mut y = 0.0;
    while y < end {
        y = (y + vh).min(end);
        let had = r.b.thumbs_asked().len();
        scroll(&r, y);
        arrive(&r, &rx, r.b.thumbs_asked().len() - had);
        assert!(r.b.picture_bytes_held() <= budget, "{} held", r.b.picture_bytes_held());
    }
    let first = (0..n).find(|&i| row_at(&r, i).pictures > 0).unwrap();
    assert!(!row_at(&r, first).thumb_loaded, "let go");
    assert!(row_at(&r, n - 1).thumb_loaded);
    let had = r.b.thumbs_asked().len();
    scroll(&r, 0.0);
    assert!(r.b.thumbs_asked()[had..].contains(&row_picture(&r, first)), "asked for again");
}

/// A thumbnail of an extreme shape keeps `ROW_THUMB_MIN` on its short side (cropped to fill its box, within 44 × 22),
/// unless the picture itself is smaller: nothing is ever upscaled, and the decode asked for is as wide as the picture
/// is drawn (wider than its box when cropped). The sizes are the window's scale's in both styles.
#[test]
fn extreme_shapes_keep_a_minimum_and_never_upscale() {
    let (_d, _s, r) = rows_rig(|root| {
        picture(root, "tall.png", 300, 2400);
        picture(root, "wide.png", 2400, 100);
        picture(root, "tiny.png", 10, 4);
        plain(root, "t.md", "2026-11-05T10:00", "tall\n\n![](tall.png)");
        plain(root, "w.md", "2026-11-05T09:00", "wide\n\n![](wide.png)");
        plain(root, "y.md", "2026-11-05T08:00", "tiny\n\n![](tiny.png)");
    });
    r.b.set_row_pictures(RowPictures::Glyph);
    let _rx = pump(&r);
    day_page(&r, 5);
    let s = r.win.window().scale_factor();
    let size = |rel: &str| {
        let x = row_at(&r, row_of(&r, rel));
        (x.thumb_w, x.thumb_h)
    };
    let want = [("t.md", (ROW_THUMB_MIN, 22.0)), ("w.md", (44.0, ROW_THUMB_MIN)), ("y.md", (10.0 / s, 4.0 / s))];
    for (rel, wh) in want {
        assert_eq!(size(rel), wh, "{rel} in the Icon style");
    }
    r.b.set_row_pictures(RowPictures::Thumbnail);
    for (rel, wh) in want {
        assert_eq!(size(rel), wh, "{rel} in the Thumbnail style");
    }
    lay(&r);
    let mut asks = r.b.thumb_asks();
    asks.sort();
    let px = |w: f32| (w * s).ceil() as u32;
    let path = |rel: &str| row_picture(&r, row_of(&r, rel));
    // Drawn to fill the box: the tall one 14 wide, the wide one 14 tall (so 336 wide), the tiny one as it is.
    let mut want = vec![(path("t.md"), px(ROW_THUMB_MIN)), (path("w.md"), px(336.0)), (path("y.md"), px(10.0 / s))];
    want.sort();
    assert_eq!(asks, want);
}

/// `tiled` for a page taller than its view (the testing backend finds only the rows on screen, so `tiled` can't match
/// them to their places): every row starts where the one above ends, and each dense row on screen is drawn where it
/// says, as tall as it says. The rows' places, and the dense rows on screen by their first line.
#[cfg(target_os = "macos")]
fn tiled_in_view(r: &Rig) -> (Vec<(f32, f32)>, HashMap<String, ElementHandle>) {
    settle(r);
    let geo: Vec<(f32, f32)> = r.b.geometry().into_iter().map(|g| g.expect("laid out")).collect();
    for i in 1..geo.len() {
        assert!((geo[i - 1].0 + geo[i - 1].1 - geo[i].0).abs() < 0.01, "row {i} starts where {} ends: {geo:?}", i - 1);
    }
    let titles: Vec<(usize, String)> = (0..geo.len())
        .map(|i| (i, row_at(r, i)))
        .filter(|(_, x)| x.kind == 3)
        .map(|(i, x)| (i, x.title.to_string()))
        .collect();
    let mut shown = HashMap::new();
    let mut top: Option<f32> = None;
    for e in ElementHandle::find_by_element_type_name(&r.win, "PageRow") {
        let label = e.accessible_label().unwrap_or_default().to_string();
        let first = label.split(',').next().unwrap_or("").to_string();
        let Some(&(i, _)) = titles.iter().find(|(_, t)| *t == first) else { continue };
        let at = e.absolute_position().y - geo[i].0;
        let top = *top.get_or_insert(at);
        assert!((at - top).abs() < 0.01, "{first} drawn where it says: {at} vs {top}");
        assert!((e.size().height - geo[i].1).abs() < 0.01, "{first} as tall as it says: {geo:?}");
        shown.insert(first, e);
    }
    assert!(shown.len() > 5, "{} dense rows on screen", shown.len());
    (geo, shown)
}

/// Switching the style on a page the window laid out and the user scrolled down: the rows tile the stream in each
/// style, and the row on top of the view stays where it is on screen.
// macOS only: the 28 px rows are a 16 px line of macOS's system font between 6 px.
#[cfg(target_os = "macos")]
#[test]
fn switching_the_style_keeps_the_row_on_top_in_place() {
    let (_d, _s, r) = rows_rig(|root| {
        picture(root, "a.png", 1600, 900);
        for i in 0..40 {
            let body = if i % 3 == 0 { format!("note {i}\n\n![](a.png)") } else { format!("note {i}") };
            plain(root, &format!("n{i}.md"), &format!("2026-11-05T{:02}:{:02}", 8 + i / 6, (i % 6) * 10), &body);
        }
    });
    let _rx = pump(&r);
    r.win.window().set_size(slint::LogicalSize::new(1040.0, 720.0));
    r.win.show().unwrap();
    day_page(&r, 5);
    let (thumbs, _) = tiled_in_view(&r);
    scroll(&r, 300.0);
    let (_, shown) = tiled_in_view(&r);
    let a = r.b.anchor();
    let top = r.b.model().index_of(a.key.as_deref().expect("a row on top")).unwrap();
    let title = row_at(&r, top).title.to_string();
    let y = shown.get(&title).expect("the row on top is on screen").absolute_position().y;
    for (style, h) in [(RowPictures::Glyph, 28.0), (RowPictures::Thumbnail, 32.0)] {
        r.b.set_row_pictures(style);
        let (geo, shown) = tiled_in_view(&r);
        let dense: Vec<f32> = (0..geo.len()).filter(|&i| row_at(&r, i).kind == 3).map(|i| geo[i].1).collect();
        assert!(dense.len() == 40 && dense.iter().all(|&g| g == h), "{style:?}: {dense:?}");
        let now = shown.get(&title).expect("still on screen").absolute_position().y;
        assert!((now - y).abs() < 0.5, "{style:?}: the row on top at {now}, was {y}");
        assert!(r.win.get_viewport_y() > 0.0);
    }
    assert_eq!(r.b.geometry().into_iter().map(|g| g.unwrap()).collect::<Vec<_>>(), thumbs, "back as it was");
}

/// The rows as the window lays them out, shown at 1040 × 720: each row's element (its accessible label `label`), and
/// the elements with id `id` inside it.
#[cfg(target_os = "macos")]
fn in_row(r: &Rig, label: &str, id: &str) -> (ElementHandle, Vec<ElementHandle>) {
    let _ = ElementHandle::find_by_accessible_label(&r.win, "x").count();
    slint::platform::update_timers_and_animations();
    let row = ElementHandle::find_by_accessible_label(&r.win, label)
        .find(|e| e.accessible_role() == Some(AccessibleRole::ListItem))
        .unwrap_or_else(|| panic!("no row {label:?}"));
    let (p, s) = (row.absolute_position(), row.size());
    let inside = |e: &ElementHandle| {
        let (q, t) = (e.absolute_position(), e.size());
        let (cx, cy) = (q.x + t.width / 2.0, q.y + t.height / 2.0);
        cx > p.x && cx < p.x + s.width && cy > p.y && cy < p.y + s.height
    };
    let found = ElementHandle::find_by_element_id(&r.win, id).filter(inside).collect();
    (row, found)
}

/// Left, top, right and bottom.
#[cfg(target_os = "macos")]
fn edges(e: &ElementHandle) -> (f32, f32, f32, f32) {
    let (p, s) = (e.absolute_position(), e.size());
    (p.x, p.y, p.x + s.width, p.y + s.height)
}

/// In the Thumbnail style every dense row is 32 px tall (28 in the Icon style), and a row's thumbnail is 22 px tall,
/// centered in it, between its first line (which elides) and its meta (which never does), overlapping neither. Until it
/// arrives, and when it can't be read, the glyph shows in its place. Past one picture the count follows, in both
/// styles, and stays where it is when the thumbnail arrives. The row's accessible label says how many pictures it has.
// macOS only: the 28 px rows are a 16 px line of macOS's system font between 6 px.
#[cfg(target_os = "macos")]
#[test]
fn a_row_picture_sits_between_the_first_line_and_the_meta() {
    let long = "a first line far too long for one row of the page ".repeat(6);
    let body = format!("{}\n\n![](a.png)\n\n![](a.png)", long.trim());
    let (_d, _s, r) = rows_rig(|root| {
        picture(root, "a.png", 1600, 900);
        broken_picture(root, "bad.png");
        tagged(root, "p.md", "2026-11-05T10:00", "work", &body);
        tagged(root, "q.md", "2026-11-05T10:00", "work", "no picture"); // the same meta as p's
        tagged(root, "s.md", "2026-11-05T08:00", "work", "![](bad.png)");
    });
    let rx = pump(&r);
    r.win.window().set_size(slint::LogicalSize::new(1040.0, 720.0));
    r.win.show().unwrap();
    day_page(&r, 5);
    let title = long.trim().to_string();
    let (p_label, s_label) = (format!("{title}, 2 pictures"), "bad, 1 picture".to_string());
    // Before the thumbnails arrive: the glyph, in rows of 32 px.
    let (row, glyphs) = in_row(&r, &p_label, "RowPictureMark::glyph");
    assert_eq!((row.size().height, glyphs.len()), (32.0, 1));
    assert_eq!(in_row(&r, &s_label, "RowPictureMark::glyph").1.len(), 1);
    let (q, none) = in_row(&r, "no picture", "RowPictureMark::glyph");
    assert_eq!((q.size().height, none.len()), (32.0, 0), "a row without a picture is as tall, with no mark");
    let count = in_row(&r, &p_label, "RowPictureMark::count").1;
    assert_eq!(count.len(), 1, "past one picture, the count");
    let before = edges(&count[0]);
    assert!(in_row(&r, &s_label, "RowPictureMark::count").1.is_empty(), "one picture: no count");
    arrive(&r, &rx, 2);
    let (row, thumbs) = in_row(&r, &p_label, "RowPictureMark::thumb");
    assert_eq!(thumbs.len(), 1);
    let t = edges(&thumbs[0]);
    assert!((t.2 - t.0 - WIDE_THUMB.0).abs() < 0.01 && (t.3 - t.1 - WIDE_THUMB.1).abs() < 0.01, "{t:?}");
    let rt = edges(&row);
    assert!(((t.1 + t.3) / 2.0 - (rt.1 + rt.3) / 2.0).abs() < 0.5, "centered: {t:?} in {rt:?}");
    assert!(in_row(&r, &p_label, "RowPictureMark::glyph").1.is_empty(), "the thumbnail in the glyph's place");
    let first = in_row(&r, &p_label, "PageRow::dense-title").1;
    let meta = in_row(&r, &p_label, "PageRow::dense-meta").1;
    assert_eq!((first.len(), meta.len()), (1, 1));
    let (f, m) = (edges(&first[0]), edges(&meta[0]));
    let count = in_row(&r, &p_label, "RowPictureMark::count").1;
    assert_eq!(count.len(), 1, "the count stays beside the thumbnail");
    let c = edges(&count[0]);
    assert_eq!(c, before, "and where it was");
    assert!(f.2 <= t.0 && t.2 <= c.0 && c.2 <= m.0, "first line {f:?}, thumbnail {t:?}, count {c:?}, meta {m:?}");
    // The meta is as wide as the same meta on a row whose first line is short: never elided.
    let natural = edges(&in_row(&r, "no picture", "PageRow::dense-meta").1[0]);
    assert!(f.2 - f.0 > 100.0 && m.2 <= rt.2, "the first line elides: {f:?} {m:?} in {rt:?}");
    assert!(((m.2 - m.0) - (natural.2 - natural.0)).abs() < 0.01, "the meta stays whole: {m:?} vs {natural:?}");
    let (_, glyph) = in_row(&r, &s_label, "RowPictureMark::glyph");
    assert_eq!(glyph.len(), 1, "a thumbnail that can't be read: the glyph");
    assert!(in_row(&r, &s_label, "RowPictureMark::thumb").1.is_empty());
    // The Icon style: rows of 28 px, the glyph and the count past one.
    r.b.set_row_pictures(RowPictures::Glyph);
    let (row, glyphs) = in_row(&r, &p_label, "RowPictureMark::glyph");
    assert_eq!((row.size().height, glyphs.len()), (28.0, 1));
    assert!(in_row(&r, &p_label, "RowPictureMark::thumb").1.is_empty());
    let count = in_row(&r, &p_label, "RowPictureMark::count").1;
    assert_eq!(count.len(), 1);
    let (g, c, m) = (edges(&glyphs[0]), edges(&count[0]), edges(&in_row(&r, &p_label, "PageRow::dense-meta").1[0]));
    assert!((g.2 - g.0, g.3 - g.1) == (12.0, 12.0) && g.2 <= c.0 && c.2 <= m.0, "glyph {g:?}, count {c:?}, meta {m:?}");
    let rt = edges(&row);
    assert!(((g.1 + g.3) / 2.0 - (rt.1 + rt.3) / 2.0).abs() < 0.5, "centered: {g:?} in {rt:?}");
    assert!(in_row(&r, &s_label, "RowPictureMark::count").1.is_empty(), "one picture: no count");
    assert_eq!(in_row(&r, "no picture", "PageRow::dense-title").0.size().height, 28.0);
}

#[test]
fn a_narrower_window_sizes_pictures_again_and_keeps_the_place() {
    let (_d, r) = heat_rig(|root| {
        for i in 0..8 {
            picture(root, &format!("p{i}.png"), 3200, 400);
            plain(root, &format!("n{i}.md"), &format!("2026-11-05T0{i}:00"), &format!("![](p{i}.png)"));
        }
    });
    r.win.window().set_size(slint::LogicalSize::new(1040.0, 720.0));
    day_page(&r, 5);
    let wide = r.win.get_column_w();
    let (w, h) = sized(&r, (3200.0, 400.0));
    assert_eq!((lines(&row_at(&r, row_of(&r, "n0.md")))[0].w, lines(&row_at(&r, row_of(&r, "n0.md")))[0].h), (w, h));
    lay(&r);
    scroll(&r, 250.0);
    r.win.window().set_size(slint::LogicalSize::new(760.0, 720.0));
    assert!(r.win.get_column_w() < wide);
    r.win.invoke_column_resized();
    let (w2, h2) = sized(&r, (3200.0, 400.0));
    assert!(w2 < w);
    for b in rows(&r).into_iter().filter(|x| x.kind == 2) {
        assert_eq!((lines(&b)[0].w, lines(&b)[0].h), (w2, h2));
    }
    lay_out(&r, |_| 80.0);
    assert_eq!(r.win.get_viewport_y(), 210.0, "row 2, 50 px into it");
}

/// A note of 40 lines over six short ones, all on Nov 5.
fn long_note(root: &Path) {
    plain(root, "a.md", "2026-11-05T10:00", "top");
    let long: Vec<String> = (0..40).map(|i| format!("line {i}")).collect();
    plain(root, "b.md", "2026-11-05T09:00", &long.join("\n\n"));
    for i in 0..6 {
        plain(root, &format!("c{i}.md"), &format!("2026-11-05T0{i}:00"), "below");
    }
}

#[test]
fn show_more_lines_expands_without_moving_the_block_above() {
    let (_d, r) = heat_rig(long_note);
    day_page(&r, 5);
    let b = row_of(&r, "b.md");
    let top = b as f32 * 100.0;
    let long = row_at(&r, b);
    assert_eq!((long.lines.row_count(), long.more_lines), (30, 10));
    lay_out(&r, |i| if i == b { 300.0 } else { 100.0 });
    scroll(&r, top + 100.0);
    r.win.invoke_more_lines_clicked(b as i32);
    let long = row_at(&r, b);
    assert_eq!((long.lines.row_count(), long.more_lines), (40, 0));
    lay_out(&r, |i| if i == b { 400.0 } else { 100.0 });
    assert_eq!(r.win.get_viewport_y(), top + 100.0, "the block grew below the place shown");
    // Expanded above the place shown, the rows under it keep their place.
    let (_d, r) = heat_rig(long_note);
    day_page(&r, 5);
    lay_out(&r, |i| if i == b { 300.0 } else { 100.0 });
    scroll(&r, top + 350.0);
    let key = row_at(&r, b + 1).key.to_string();
    r.win.invoke_more_lines_clicked(b as i32);
    lay_out(&r, |i| if i == b { 400.0 } else { 100.0 });
    assert_eq!(r.win.get_viewport_y(), top + 450.0);
    assert_eq!(r.b.anchor(), Anchor { key: Some(key), offset: 50.0 });
}

#[test]
fn a_history_target_that_is_gone_shows_an_empty_page() {
    let (d, r) = heat_rig(|root| tagged(root, "o.md", "2026-11-05T09:00", "old", "once old"));
    r.b.opened();
    r.release();
    r.b.open_page(Page::Tag("old".into()));
    r.release();
    assert_eq!(r.blocks(), ["once old"]);
    r.b.open_page(Page::Today);
    r.release();
    plain(d.path(), "o.md", "2026-11-05T09:00", "once old");
    crate::service::index_saved(&r.st, Path::new("o.md"));
    r.win.invoke_back();
    r.release();
    assert_eq!(
        rows(&r).iter().map(|x| (x.kind, x.title.to_string())).collect::<Vec<_>>(),
        [(13, "Write about this page".to_string()), (9, "Nothing here".into()), (12, "Write a note here".into())]
    );
}

/// The header's "N linked here" scrolls to that section.
#[test]
fn the_headers_link_scrolls_to_linked_here() {
    let (_d, r) = heat_rig(|root| {
        for i in 0..12 {
            tagged(root, &format!("n{i}.md"), &format!("2026-11-05T{:02}:00", 8 + i), "work", "x");
        }
        plain(root, "l.md", "2026-11-12T09:00", "about [work](notrino://tag/work)");
    });
    work(&r);
    assert_eq!(r.win.get_page_linked(), "1 linked here");
    lay(&r);
    scroll(&r, 600.0);
    r.win.invoke_linked_jump();
    let i = rows(&r).iter().position(|x| x.kind == 4).unwrap();
    assert_eq!(r.win.get_viewport_y(), i as f32 * 100.0);
}

/// A save reloads the page where it is: after a date jump, from that date, not from the newest note.
#[test]
fn a_save_reloads_the_page_from_where_it_is() {
    let (_d, r) = heat_rig(|root| {
        tagged(root, "a.md", "2026-11-16T09:00", "work", "a");
        tagged(root, "c.md", "2026-11-05T09:00", "work", "c");
    });
    work(&r);
    r.b.notes_changed();
    assert_eq!(r.asked(), [(Page::Tag("work".into()), Seek::Newest)]);
    r.release();
    r.win.invoke_day_clicked(cell(&r, 6));
    r.release();
    r.b.notes_changed();
    assert_eq!(r.asked(), [(Page::Tag("work".into()), Seek::From(nov(6)))]);
    r.release();
    assert_eq!(r.blocks(), ["c"]);
    assert_eq!(kinds(&r)[..2], [13, 7], "the Ghost, then Show newer: still after the jump");
}

/// The heat map's outline follows the day of the block on top as the page scrolls.
#[test]
fn scrolling_moves_the_heat_maps_outline_to_the_day_on_top() {
    let (_d, r) = heat_rig(|root| {
        tagged(root, "a.md", "2026-11-12T09:00", "work", "a");
        for i in 0..8 {
            tagged(root, &format!("c{i}.md"), &format!("2026-11-05T0{i}:00"), "work", "c");
        }
    });
    work(&r);
    lay(&r);
    assert!(heat(&r, 12).in_view && !heat(&r, 5).in_view);
    let nov5 = rows(&r).iter().position(|x| x.kind == 1 && x.title == "Thu, Nov 5").expect("its day head");
    scroll(&r, nov5 as f32 * 100.0 + 50.0);
    assert!(heat(&r, 5).in_view && !heat(&r, 12).in_view);
    scroll(&r, 50.0);
    assert!(heat(&r, 12).in_view);
}

/// The window's own rows report where they are as they are laid out, and Rust's scroll moves the stream.
#[test]
fn the_rows_on_screen_report_their_places_and_the_stream_follows_the_scroll() {
    let (_d, r) = heat_rig(|root| many(root, 12));
    r.win.window().set_size(slint::LogicalSize::new(1040.0, 720.0));
    r.win.show().unwrap();
    day_page(&r, 5);
    // Laying out the rows (a walk of the tree does it here; drawing does it in the app), then their change handlers.
    let _ = ElementHandle::find_by_accessible_label(&r.win, "x").count();
    slint::platform::update_timers_and_animations();
    let geo = r.b.geometry();
    assert_eq!(geo.len(), r.win.get_rows().row_count());
    let geo: Vec<(f32, f32)> = geo.into_iter().map(|g| g.expect("every row reported")).collect();
    assert!(geo.iter().all(|&(_, h)| h > 0.0), "{geo:?}");
    assert!(geo.windows(2).all(|w| (w[0].0 + w[0].1 - w[1].0).abs() < 0.01), "each under the one above: {geo:?}");
    let text_y = |t: &str| ElementHandle::find_by_accessible_label(&r.win, t).next().unwrap_or_else(|| panic!("{t}")).absolute_position().y;
    let before = text_y("note 8");
    r.b.restore(&Anchor { key: Some(row_at(&r, 3).key.to_string()), offset: 0.0 });
    assert_eq!(r.win.get_viewport_y(), geo[3].0);
    slint::platform::update_timers_and_animations();
    // Within the stream's end: it scrolls no further than its last row at the foot of the view.
    let end = geo[geo.len() - 1].0 + geo[geo.len() - 1].1;
    let moved = geo[3].0.min(end + 24.0 - r.win.get_visible_height());
    assert!(moved > 0.0);
    assert!((before - text_y("note 8") - moved).abs() < 0.01, "{before} → {}, by {moved}", text_y("note 8"));
    // The user's scroll writes the place back, and is theirs: the anchor no longer holds it.
    let flick = ElementHandle::find_by_element_id(&r.win, "BrowsePage::flick").next().expect("the stream");
    let (p, sz) = (flick.absolute_position(), flick.size());
    let at = LogicalPosition::new(p.x + sz.width / 2.0, p.y + sz.height / 2.0);
    r.win.window().dispatch_event(WindowEvent::PointerScrolled { position: at, delta_x: 0.0, delta_y: 40.0 });
    slint::platform::update_timers_and_animations();
    assert!((r.win.get_viewport_y() - (moved - 40.0)).abs() < 0.01, "{}", r.win.get_viewport_y());
    assert_ne!(r.b.anchor().offset, 0.0, "{:?}", r.b.anchor());
}

/// Enter on a note that links here opens it on its day; on a day of the digest, that day's page.
#[test]
fn enter_opens_a_note_linking_here_and_a_digest_day() {
    let (_d, r) = heat_rig(|root| {
        tagged(root, "w.md", "2026-11-05T09:00", "work", "work");
        plain(root, "l.md", "2026-11-12T09:00", "about [work](notrino://tag/work)");
        plain(root, "y.md", "2026-11-16T09:00", "two days ago");
    });
    work(&r);
    assert_eq!(kinds(&r)[..3], [13, 4, 5]);
    r.win.invoke_row_clicked(2, 1);
    assert!(r.win.invoke_key(2, false, false));
    r.release();
    assert_eq!(r.b.current(), Page::Day(nov(12)));
    assert_eq!(r.b.model().selected().and_then(|x| x.rel_path.clone()), Some(PathBuf::from("l.md")));
    r.b.open_page(Page::Today);
    r.release();
    let digest = kinds(&r).iter().position(|&k| k == 6).expect("a digest day");
    r.win.invoke_row_clicked(digest as i32, 2);
    assert_eq!(r.b.current(), Page::Day(nov(16)), "a double click is Enter");
}

/// Over the picture budget, those near the view stay (only far ones are let go): a page of more pictures near the
/// view than the budget holds keeps them all, and asks for none again.
#[test]
fn pictures_near_the_view_are_never_let_go() {
    let (_d, r) = heat_rig(|root| {
        for i in 0..80 {
            picture(root, &format!("p{i}.png"), 48, 32);
            tagged(root, &format!("n{i}.md"), &format!("2026-11-05T{:02}:{:02}", i / 60, i % 60), "work", &format!("![](p{i}.png)"));
        }
    });
    let rx = pump(&r);
    r.b.set_picture_bytes(10 * 48 * 32 * 4);
    work(&r);
    lay_out(&r, |_| 10.0);
    assert!(r.win.get_visible_height() > 810.0 / 2.0);
    assert_eq!(r.b.thumbs_asked().len(), 80);
    arrive(&r, &rx, 80);
    let loaded = |r: &Rig| rows(r).iter().flat_map(|x| lines(x)).filter(|l| l.loaded).count();
    assert_eq!(loaded(&r), 80, "all near the view");
    scroll(&r, 5.0);
    assert_eq!(r.b.thumbs_asked().len(), 80, "none asked for again");
    assert_eq!(loaded(&r), 80);
}

/// The full picture budget, in bytes of decoded thumbnails.
#[test]
fn the_picture_budget_is_96_mib() {
    assert_eq!(PICTURE_BYTES, 96 * 1024 * 1024);
}

/// A failed note lookup says so in the status line; a note the index doesn't have leaves the page as it is (P14).
#[test]
fn a_note_that_fails_to_load_says_so_and_leaves_the_page() {
    let (_d, r) = heat_rig(|root| plain(root, "n.md", "2026-11-05T09:00", "x"));
    day_page(&r, 12);
    r.b.open_note(Path::new("n.md"));
    let gen = match r.held.borrow_mut().pop_front() {
        Some(Reply::Note { gen, .. }) => gen,
        other => panic!("{other:?}"),
    };
    let e = crate::error::AppError::new(crate::error::Op::BrowsePage, crate::error::Cause::Other);
    r.b.on_reply(Reply::Note { gen, rel: PathBuf::from("n.md"), note: Err(e) });
    assert_eq!(status(&r), ("This page couldn't be loaded · try again in a moment".to_string(), true));
    assert_eq!(r.b.current(), Page::Day(nov(12)));
    assert!(r.held.borrow().is_empty(), "nothing opened");
}

/// A tag pill for the page on show (or its sidebar row) keeps the page as it is: no reload from the newest note.
#[test]
fn opening_the_page_on_show_keeps_it() {
    let (_d, r) = heat_rig(|root| {
        tagged(root, "a.md", "2026-11-16T09:00", "work", "a");
        tagged(root, "c.md", "2026-11-05T09:00", "work", "c");
    });
    work(&r);
    r.win.invoke_day_clicked(cell(&r, 6));
    r.release();
    assert_eq!(r.blocks(), ["c"]);
    let c = row_of(&r, "c.md");
    r.win.invoke_tag_clicked(c as i32, 0);
    assert!(r.held.borrow().is_empty(), "nothing asked for");
    assert_eq!(r.blocks(), ["c"], "still after the jump");
    assert!(!r.win.get_can_forward());
}

/// The page left keeps its place only when it was on show: a page still on its way never takes the place of the one
/// on screen.
#[test]
fn a_page_still_on_its_way_keeps_its_own_anchor() {
    let (_d, r) = heat_rig(|root| {
        for i in 0..12 {
            tagged(root, &format!("n{i}.md"), &format!("2026-11-18T{:02}:00", 8 + i), "work", &format!("note {i}"));
        }
    });
    r.b.opened();
    r.release();
    lay(&r);
    scroll(&r, 500.0);
    r.b.open_page(Page::Tag("work".into()));
    r.b.open_page(Page::Tag("x".into()));
    r.release();
    assert_eq!(r.b.shown_page(), Some(Page::Tag("x".into())));
    r.win.invoke_back();
    r.release();
    assert_eq!(r.b.shown_page(), Some(Page::Tag("work".into())));
    lay(&r);
    assert_eq!(r.win.get_viewport_y(), 0.0, "its top: it was never scrolled");
}

/// A note asked for before the window hid never opens after it shows again.
#[test]
fn a_note_asked_for_before_the_window_hid_is_dropped() {
    let (_d, r) = heat_rig(|root| plain(root, "n.md", "2026-11-05T09:00", "x"));
    r.b.opened();
    r.release();
    r.b.open_note(Path::new("n.md"));
    let note = r.held.borrow_mut().pop_front().unwrap();
    r.b.closed();
    r.b.opened();
    r.release();
    r.b.on_reply(note);
    assert_eq!(r.b.current(), Page::Today);
    assert!(r.held.borrow().is_empty());
}

/// Chips with no candidates listed take no room under them: a block's height doesn't grow with its number of chips.
#[test]
fn a_blocks_chips_take_one_rows_height_however_many() {
    let (_d, r) = heat_rig(|root| {
        plain(root, "a.md", "2026-11-05T10:00", "x\n\nsee [[n1]]");
        plain(root, "b.md", "2026-11-05T09:00", "x\n\nsee [[n1]] [[n2]] [[n3]]");
    });
    r.win.window().set_size(slint::LogicalSize::new(1040.0, 720.0));
    r.win.show().unwrap();
    day_page(&r, 5);
    let _ = ElementHandle::find_by_accessible_label(&r.win, "x").count();
    slint::platform::update_timers_and_animations();
    let geo = r.b.geometry();
    let (a, b) = (row_of(&r, "a.md"), row_of(&r, "b.md"));
    assert_eq!(chips(&row_at(&r, b)).len(), 3);
    assert_eq!(geo[a].map(|g| g.1), geo[b].map(|g| g.1));
}

/// "Show N more lines" groups its thousands (Review Focus 1).
#[test]
fn a_long_notes_count_groups_its_thousands() {
    let (_d, r) = heat_rig(|root| {
        let body = |n: usize| (0..n).map(|i| format!("l{i}")).collect::<Vec<_>>().join("\n\n");
        plain(root, "a.md", "2026-11-05T10:00", &body(5000));
        plain(root, "b.md", "2026-11-05T09:00", &body(1034));
    });
    // Tall enough for both blocks: rows scrolled out of the stream are not in the accessibility tree.
    r.win.window().set_size(slint::LogicalSize::new(1040.0, 3000.0));
    r.win.show().unwrap();
    day_page(&r, 5);
    assert_eq!((row_at(&r, row_of(&r, "a.md")).more_lines, row_at(&r, row_of(&r, "b.md")).more_lines), (4970, 1004));
    element(&r, "Show 4,970 more lines");
    element(&r, "Show 1,004 more lines");
}

/// Space opens a block's first picture even when it is hidden past its first lines.
#[test]
fn space_opens_a_picture_hidden_past_the_first_lines() {
    let (_d, r) = heat_rig(|root| {
        picture(root, "s.png", 64, 48);
        let mut body: Vec<String> = (0..31).map(|i| format!("l{i}")).collect();
        body.push("![](s.png)".into());
        plain(root, "p.md", "2026-11-05T09:00", &body.join("\n\n"));
    });
    day_page(&r, 5);
    let p = row_of(&r, "p.md");
    let b = row_at(&r, p);
    assert_eq!((b.lines.row_count(), b.more_lines), (30, 2));
    assert!(lines(&b).iter().all(|l| l.kind != 6), "the picture is hidden");
    r.win.invoke_row_clicked(p as i32, 1);
    r.win.invoke_key(4, false, false);
    let opened = r.previews.borrow().clone();
    assert_eq!(opened.len(), 1);
    assert_eq!(opened[0].file_name().and_then(|n| n.to_str()), Some("s.png"));
}

/// VoiceOver follows the page: each row is a list item named by its block's first line (or its own text), selectable,
/// and says when it is selected; its default action selects it.
#[test]
fn rows_are_list_items_that_say_their_first_line_and_selection() {
    let (_d, r) = heat_rig(|root| {
        plain(root, "a.md", "2026-11-05T10:00", "first note");
        plain(root, "b.md", "2026-11-05T09:00", "second note");
    });
    r.win.show().unwrap();
    day_page(&r, 5);
    let item = |t: &str| {
        let found = ElementHandle::find_by_accessible_label(&r.win, t).find(|e| e.accessible_role() == Some(AccessibleRole::ListItem));
        found.unwrap_or_else(|| panic!("no list item {t:?}"))
    };
    assert_eq!(item("first note").accessible_item_selectable(), Some(true));
    assert_eq!(item("first note").accessible_item_selected(), Some(false));
    r.win.invoke_row_clicked(row_of(&r, "a.md") as i32, 1);
    assert_eq!(item("first note").accessible_item_selected(), Some(true));
    item("second note").invoke_accessible_default_action();
    assert_eq!(r.win.get_sel(), row_of(&r, "b.md") as i32);
    assert_eq!(item("second note").accessible_item_selected(), Some(true));
}

/// Pills and chips wrap onto rows in Rust (a conservative width per character): every one stays on screen, clickable
/// and reachable, "← N" first; the block grows by whole rows, and a resize wraps them again.
#[test]
fn a_note_with_many_tags_and_links_shows_them_all_on_rows() {
    let (_d, r) = heat_rig(|root| {
        let tags: String = (0..20).map(|i| format!("  - tag{i:02}\n")).collect();
        let links: Vec<String> = (0..8).map(|i| format!("- [[link{i}]]")).collect();
        note_fm(root, "n.md", "2026-11-05T09:00", &format!("tags:\n{tags}"), &links.join("\n"));
        plain(root, "l.md", "2026-11-06T09:00", "see [[n]]");
    });
    r.win.window().set_size(slint::LogicalSize::new(760.0, 900.0));
    r.win.show().unwrap();
    day_page(&r, 5);
    let lay_now = |r: &Rig| {
        let _ = ElementHandle::find_by_accessible_label(&r.win, "x").count();
        slint::platform::update_timers_and_animations();
        r.b.geometry()[row_of(r, "n.md")].expect("laid out").1
    };
    let narrow = lay_now(&r);
    let b = row_at(&r, row_of(&r, "n.md"));
    assert_eq!((b.tags.row_count(), b.chips.row_count(), b.back), (20, 8, 1));
    let runs = |m: ModelRc<BRun>| m.iter().map(|x| (x.first, x.count, x.back)).collect::<Vec<_>>();
    let (tag_rows, chip_rows) = (runs(b.tag_rows.clone()), runs(b.chip_rows.clone()));
    assert!(tag_rows.len() >= 3, "{tag_rows:?}");
    assert_eq!(tag_rows.iter().map(|x| x.1).sum::<i32>(), 20, "every tag, once, in order: {tag_rows:?}");
    assert!(tag_rows.windows(2).all(|w| w[0].0 + w[0].1 == w[1].0));
    assert!(chip_rows.len() >= 2 && chip_rows[0].2 && chip_rows[1..].iter().all(|x| !x.2), "← N first: {chip_rows:?}");
    assert_eq!(chip_rows.iter().map(|x| x.1).sum::<i32>(), 8);
    let button = |label: &str| {
        let e = ElementHandle::find_by_accessible_label(&r.win, label).find(|e| e.accessible_role() == Some(AccessibleRole::Button));
        e.unwrap_or_else(|| panic!("no button {label:?}"))
    };
    let window_w = 760.0;
    for label in (0..20).map(|i| format!("#tag{i:02}")).chain((0..8).map(|i| format!("link{i}"))).chain(["← 1".to_string()]) {
        let e = button(&label);
        assert!(e.absolute_position().x + e.size().width <= window_w, "{label} on screen");
    }
    button("#tag19").invoke_accessible_default_action();
    assert_eq!(r.b.current(), Page::Tag("tag19".into()), "the last pill acts");
    r.b.open_page(Page::Day(nov(5)));
    r.release();
    // Wider: fewer rows, by whole rows.
    r.win.window().set_size(slint::LogicalSize::new(1040.0, 900.0));
    r.win.invoke_column_resized();
    let wide = lay_now(&r);
    let b = row_at(&r, row_of(&r, "n.md"));
    let fewer = (tag_rows.len() + chip_rows.len()) - (runs(b.tag_rows.clone()).len() + runs(b.chip_rows.clone()).len());
    assert!(fewer > 0, "wrapped again");
    assert_eq!(narrow - wide, fewer as f32 * (22.0 + 6.0));
}

/// A note the index doesn't have leaves the page as it is: no page asked for, the selection and the place kept, no line.
#[test]
fn a_note_the_index_doesnt_have_leaves_the_page() {
    let (_d, r) = heat_rig(|root| many(root, 12));
    day_page(&r, 5);
    lay(&r);
    scroll(&r, 300.0);
    r.win.invoke_row_clicked(4, 1);
    r.b.open_note(Path::new("gone.md"));
    r.release();
    assert_eq!((r.b.current(), r.win.get_sel(), r.win.get_viewport_y()), (Page::Day(nov(5)), 4, 300.0));
    assert_eq!(status(&r), (String::new(), false));
    assert!(r.asked().is_empty());
}

/// A backlinks reply still on its way when the window hid is dropped: it fills nothing.
#[test]
fn a_backlinks_reply_after_the_window_hid_is_dropped() {
    let (_d, r) = heat_rig(|root| {
        plain(root, "t.md", "2026-11-05T09:00", "the target");
        plain(root, "l.md", "2026-11-06T09:00", "linker [t](t.md)");
    });
    day_page(&r, 5);
    r.win.invoke_row_clicked(row_of(&r, "t.md") as i32, 1);
    let reply = r.held.borrow_mut().pop_front().unwrap();
    assert!(matches!(reply, Reply::Backlinks { .. }));
    r.b.closed();
    r.b.on_reply(reply);
    assert_eq!(r.win.get_rows().row_count(), 0, "the hidden window's rows stay empty");
}

// ---- densities and the six-month strip

/// The Blocks and Rows toggle: the note on top stays on top, and the choice is kept in the state file, where a fresh
/// open takes it from.
#[test]
fn the_density_toggle_keeps_the_place_and_is_remembered() {
    let d = tempfile::tempdir().unwrap();
    many(d.path(), 12);
    let state = tempfile::tempdir().unwrap();
    let path = state.path().join("state-notrino.toml");
    let mut st = AppState::open(notrino_core::Settings { root: d.path().to_path_buf(), ..Default::default() }).unwrap();
    st.state_path = Some(path.clone());
    let r = rig_on(Arc::new(st));
    r.b.set_today(Some(nov(TODAY)));
    r.win.window().set_size(slint::LogicalSize::new(1040.0, 720.0));
    r.win.show().unwrap();
    let saved = || crate::statefile::load(&path).browse.unwrap_or_default().rows;
    // The window's own rows lay out and report their places (a walk of the tree, then their change handlers).
    let laid_out = || {
        let _ = ElementHandle::find_by_accessible_label(&r.win, "x").count();
        slint::platform::update_timers_and_animations();
        r.b.geometry().into_iter().map(|g| g.expect("every row reported")).collect::<Vec<_>>()
    };
    day_page(&r, 5);
    assert!(!r.win.get_rows_density(), "blocks by default");
    let blocks = laid_out();
    scroll(&r, blocks[4].0 + 10.0);
    let top = r.b.model().rows()[4].key.clone();
    r.win.invoke_row_clicked(6, 1);
    let picked = r.b.model().rows()[6].key.clone();
    let selected = |r: &Rig| r.b.model().selected().map(|x| (x.key.clone(), x.kind));
    element(&r, "Rows").invoke_accessible_default_action();
    assert!(r.win.get_rows_density() && saved());
    assert_eq!(selected(&r), Some((picked.clone(), RowKind::Block)), "the selection stays, a block among the rows");
    assert_eq!(r.b.model().rows().iter().filter(|x| x.kind == RowKind::Block).count(), 1, "dense rows");
    let dense = laid_out();
    let i = r.b.model().index_of(&top).unwrap();
    assert!(dense[i].1 < blocks[i].1, "{dense:?}");
    assert_eq!(r.win.get_viewport_y(), dense[i].0, "the note on top stays on top, its top at the top");
    element(&r, "Rows").invoke_accessible_default_action();
    assert!(r.win.get_rows_density(), "the segment on already does nothing");
    r.b.closed();
    r.win.set_rows_density(false);
    r.b.opened();
    assert!(r.win.get_rows_density(), "a fresh open takes it from the state file");
    r.release();
    r.b.open_page(Page::Day(nov(5)));
    r.release();
    assert!(r.b.model().rows().iter().any(|x| x.kind == RowKind::Dense));
    r.win.invoke_row_clicked(6, 1);
    element(&r, "Blocks").invoke_accessible_default_action();
    assert!(!r.win.get_rows_density() && !saved());
    assert!(r.b.model().rows().iter().all(|x| x.kind != RowKind::Dense));
    assert_eq!(selected(&r), Some((picked, RowKind::Block)), "the selection stays");
}

/// Oct `day`, 2026.
fn oct(day: u32) -> chrono::NaiveDate {
    chrono::NaiveDate::from_ymd_opt(2026, 10, day).unwrap()
}

/// The strip's cells, oldest first: its 26 Sunday-first weeks end with this one (Nov 15–21).
fn strip(r: &Rig) -> Vec<BHeat> {
    r.win.get_strip_cells().iter().collect()
}

/// The strip's cell of day `d`.
fn strip_at(d: chrono::NaiveDate) -> usize {
    usize::try_from((d - (nov(15) - chrono::Duration::weeks(25))).num_days()).unwrap()
}

/// A Tag, App or Project page of more than `STRIP_MIN_NOTES` notes shows the six-month strip under its header: the
/// weeks on screen outlined, a click a date jump to that day (no history entry); a future day's cell does nothing.
#[test]
fn the_strip_shows_only_on_long_pages_and_jumps_by_date() {
    let (_d, r) = heat_rig(|root| {
        for i in 1..=31 {
            tagged(root, &format!("w{i}.md"), &format!("2026-10-{i:02}T09:00"), "work", &format!("work {i}"));
        }
        for i in 1..=30 {
            tagged(root, &format!("f{i}.md"), &format!("2026-10-{i:02}T10:00"), "few", &format!("few {i}"));
        }
    });
    r.b.opened();
    r.release();
    assert!(!r.win.get_strip_shown(), "not on Today");
    r.b.open_page(Page::Tag("few".into()));
    r.release();
    assert!(!r.win.get_strip_shown(), "30 notes: no strip");
    r.b.open_page(Page::Tag("work".into()));
    r.release();
    assert!(r.win.get_strip_shown(), "31 notes");
    let cells = strip(&r);
    assert_eq!(cells.len(), 26 * 7);
    assert_eq!(cells[strip_at(oct(20))].day, "20");
    assert!(cells[strip_at(oct(20))].level > 0 && cells[strip_at(nov(1))].level == 0, "the tag's notes, by day");
    assert!(cells[strip_at(nov(19))].inert && !cells[strip_at(nov(18))].inert);
    // The newest notes on screen: the week of Oct 25–31 is outlined, the one before it not.
    lay(&r);
    let s = strip(&r);
    assert!(s[strip_at(oct(25))].in_view && s[strip_at(oct(31))].in_view);
    assert!(!s[strip_at(oct(24))].in_view && !s[strip_at(nov(1))].in_view);
    // Further down, the weeks of the notes there.
    scroll(&r, 4000.0);
    let s = strip(&r);
    assert!(!s[strip_at(oct(31))].in_view);
    assert!((4..=17).any(|d| s[strip_at(oct(d))].in_view), "early October's weeks");
    // A click is a date jump within the page.
    r.win.invoke_strip_clicked(strip_at(oct(10)) as i32);
    assert_eq!(r.asked(), [(Page::Tag("work".into()), Seek::From(oct(10)))]);
    r.release();
    assert_eq!(r.blocks().first().map(String::as_str), Some("work 10"));
    assert!(!r.win.get_can_forward() && r.b.current() == Page::Tag("work".into()));
    r.win.invoke_strip_clicked(strip_at(nov(19)) as i32);
    r.win.invoke_strip_clicked(-1);
    assert!(r.asked().is_empty(), "a future day, or no cell, does nothing");
    r.win.invoke_back();
    assert_eq!(r.b.current(), Page::Tag("few".into()), "the jump made no history entry");
}

/// A new page's strip never shows the last page's counts: until its own arrive, and when they fail, it is blank.
#[test]
fn a_new_pages_strip_never_shows_the_last_pages_counts() {
    let (_d, r) = heat_rig(|root| {
        for i in 1..=31 {
            tagged(root, &format!("w{i}.md"), &format!("2026-10-{i:02}T09:00"), "work", "w");
            tagged(root, &format!("p{i}.md"), &format!("2026-08-{i:02}T09:00"), "play", "p");
        }
    });
    r.b.opened();
    r.release();
    r.b.open_page(Page::Tag("work".into()));
    r.release();
    assert!(strip(&r)[strip_at(oct(20))].level > 0);
    r.b.open_page(Page::Tag("play".into()));
    let page = r.held.borrow_mut().pop_front().unwrap();
    r.b.on_reply(page);
    assert!(r.win.get_strip_shown());
    assert!(strip(&r).iter().all(|c| c.level == 0), "work's counts are not play's");
    let gen = match r.held.borrow_mut().pop_front() {
        Some(Reply::Sidebar { gen, .. }) => gen,
        other => panic!("{other:?}"),
    };
    let e = crate::error::AppError::new(crate::error::Op::BrowsePage, crate::error::Cause::Other);
    r.b.on_reply(Reply::Sidebar { gen, data: Err(e) });
    assert!(strip(&r).iter().all(|c| c.level == 0), "nor after its own failed");
}

/// Presses the pointer at the middle of `e`.
fn click_on(r: &Rig, e: &ElementHandle) {
    let (p, s) = (e.absolute_position(), e.size());
    click_at(r, LogicalPosition::new(p.x + s.width / 2.0, p.y + s.height / 2.0));
}

/// Presses the pointer at `position`.
fn click_at(r: &Rig, position: LogicalPosition) {
    let w = r.win.window();
    w.dispatch_event(WindowEvent::PointerMoved { position });
    w.dispatch_event(WindowEvent::PointerMoved { position });
    w.dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left });
    w.dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
}

/// The find bar sits under the page's header: "N linked here" still shows and takes its click while it is open, and a
/// click on the bar goes no further (the block under it isn't selected).
#[test]
fn the_find_bar_leaves_the_headers_link_clickable_and_takes_its_own_clicks() {
    let (_d, r) = heat_rig(|root| {
        many(root, 12);
        plain(root, "l.md", "2026-11-01T09:00", "ahead of it [d](notrino://day/2026-11-05)");
    });
    r.win.window().set_size(slint::LogicalSize::new(1040.0, 720.0));
    r.win.show().unwrap();
    day_page(&r, 5);
    r.win.invoke_focus_root();
    crate::app::key_tests::chord(r.win.window(), &[K::Control], "f");
    assert!(r.win.get_find_open());
    // A block at the top of the view, under the bar.
    let block = rows(&r).iter().position(|x| x.kind == 2).unwrap();
    let _ = ElementHandle::find_by_accessible_label(&r.win, "x").count();
    slint::platform::update_timers_and_animations();
    r.b.restore(&Anchor { key: Some(row_at(&r, block).key.to_string()), offset: 0.0 });
    let _ = ElementHandle::find_by_accessible_label(&r.win, "x").count();
    slint::platform::update_timers_and_animations();
    let bar = ElementHandle::find_by_element_id(&r.win, "BrowsePage::findbar").next().expect("the find bar");
    let link = element(&r, "1 linked here");
    let (b, bs, l, ls) = (bar.absolute_position(), bar.size(), link.absolute_position(), link.size());
    let apart = b.y >= l.y + ls.height || l.y >= b.y + bs.height || b.x >= l.x + ls.width || l.x >= b.x + bs.width;
    assert!(apart, "the bar covers nothing of the link: {b:?} {bs:?}, {l:?} {ls:?}");
    let flick = ElementHandle::find_by_element_id(&r.win, "BrowsePage::flick").next().expect("the stream");
    let (top, (y, h)) = (flick.absolute_position().y, r.b.geometry()[block].expect("laid out"));
    let under = |at: f32| at - top + r.win.get_viewport_y();
    assert!(y <= under(b.y) && under(b.y + bs.height) <= y + h, "the block is under the bar");
    // Its right edge: past its text and its count.
    click_at(&r, LogicalPosition::new(b.x + bs.width - 3.0, b.y + bs.height / 2.0));
    assert_eq!(r.win.get_sel(), -1, "the bar took the click");
    click_on(&r, &link);
    let i = rows(&r).iter().position(|x| x.kind == 4).unwrap();
    let geo = r.b.geometry()[i].expect("laid out");
    assert_eq!(r.win.get_viewport_y(), geo.0, "the link scrolled to Linked here");
}

// ---- Long and wrapped text, short pages

/// Terminal output (one paragraph: its lines are soft breaks), with a long unbreakable run (`groups=…`) and a
/// private-use glyph.
const TERMINAL: &str = " ~/projects/demo \u{2571} main \u{e0b0} run-report --all\nfirst line\nsecond line\n42\ngroups=item1,item2,item3,item4,item5,item6,item7,item8,item9,item10,item11,item12,item13,item14,item15,item16,item17,item18,item19,item20,item21,item22,item23,item24,item25,item26,item27,item28,item29,item30,item31,item32,item33,item34,item35,item36,item37,item38,item39,item40,item41,item42,item43,item44,item45,item46,item47,item48,item49,item50,item51,item52,item53,item54,item55,item56,item57,item58,item59,item60 ok\n7";

/// Lays the window out and runs the rows' change handlers (they report their places). The testing backend draws no
/// frames, so nothing lays the window out by itself: looking elements up (by a label none has) walks the item tree,
/// which makes the stream's repeated rows and their layout. A timers' turn then runs the rows' `changed` handlers.
/// Twice, as what the first reports can move rows (Rust scrolls, or restores an anchor), and they report again.
fn laid(r: &Rig) {
    for _ in 0..2 {
        let _ = ElementHandle::find_by_accessible_label(&r.win, "x").count();
        slint::platform::update_timers_and_animations();
    }
}

/// The window's rows (`PageRow`s) in view, in order.
fn page_rows(r: &Rig) -> Vec<ElementHandle> {
    ElementHandle::find_by_element_type_name(&r.win, "PageRow").collect()
}

fn stream(r: &Rig) -> ElementHandle {
    ElementHandle::find_by_element_id(&r.win, "BrowsePage::flick").next().expect("the stream")
}

/// Each row is drawn where it reports itself in the stream (`row-geometry`): a page shorter than the view starts at
/// the stream's top, not centered in it.
#[test]
fn a_short_page_starts_at_the_top_of_the_stream() {
    let (_d, r) = heat_rig(|root| {
        plain(root, "a.md", "2026-11-05T09:00", "note one");
        plain(root, "b.md", "2026-11-05T10:00", "note two");
    });
    r.win.window().set_size(slint::LogicalSize::new(1040.0, 720.0));
    r.win.show().unwrap();
    day_page(&r, 5);
    laid(&r);
    let top = stream(&r).absolute_position().y - r.win.get_viewport_y();
    let rows = page_rows(&r);
    assert_eq!(rows.len(), r.b.model().rows().len());
    for (e, g) in rows.iter().zip(r.b.geometry()) {
        let (y, _) = g.expect("laid out");
        assert_eq!(e.absolute_position().y - top, y, "drawn where it reports itself");
    }
}

/// A block whose text holds a run too long for a line (terminal output) wraps it inside its column: the page doesn't
/// widen and shift, and its row is as tall as its text, so the next row doesn't overlap it.
#[test]
fn a_long_unbreakable_run_wraps_inside_its_block() {
    let (_d, r) = heat_rig(|root| {
        plain(root, "t.md", "2026-11-06T09:00", TERMINAL);
        plain(root, "u.md", "2026-11-06T10:00", "after the terminal");
    });
    r.win.window().set_size(slint::LogicalSize::new(1040.0, 720.0));
    r.win.show().unwrap();
    day_page(&r, 6);
    laid(&r);
    let f = stream(&r);
    let (left, right) = (f.absolute_position().x, f.absolute_position().x + f.size().width);
    let rows = page_rows(&r);
    for e in &rows {
        assert_eq!(e.absolute_position().x, left, "the rows start at the stream's left");
    }
    let text = ElementHandle::find_by_element_type_name(&r.win, "StyledText")
        .find(|e| e.accessible_label().is_some_and(|l| l.contains("groups=")))
        .expect("the terminal's text");
    let (p, s) = (text.absolute_position(), text.size());
    assert!(s.width <= r.win.get_column_w() as f32 && p.x + s.width <= right, "within its column: {p:?} {s:?}");
    let row = &rows[row_of(&r, "t.md")];
    assert!(p.y + s.height <= row.absolute_position().y + row.size().height, "its row holds it: {p:?} {s:?} in {:?} {:?}", row.absolute_position(), row.size());
}

/// A paragraph that wraps onto several lines gets a row as tall as its lines: the next block starts under it.
#[test]
fn a_wrapped_paragraphs_row_holds_all_its_lines() {
    let prose = (0..60).map(|i| format!("word{i}")).collect::<Vec<_>>().join(" ");
    let (_d, r) = heat_rig(|root| {
        plain(root, "p.md", "2026-11-06T09:00", &prose);
        plain(root, "u.md", "2026-11-06T10:00", "after the paragraph");
    });
    r.win.window().set_size(slint::LogicalSize::new(1040.0, 720.0));
    r.win.show().unwrap();
    day_page(&r, 6);
    laid(&r);
    let text = ElementHandle::find_by_element_type_name(&r.win, "StyledText")
        .find(|e| e.accessible_label().is_some_and(|l| l.starts_with("word0 ")))
        .expect("the paragraph");
    let (p, s) = (text.absolute_position(), text.size());
    assert!(s.height > 40.0, "it wraps: {s:?}");
    let row = &page_rows(&r)[row_of(&r, "p.md")];
    assert!(p.y + s.height <= row.absolute_position().y + row.size().height, "its row holds it: {p:?} {s:?} in {:?} {:?}", row.absolute_position(), row.size());
    let (_, h) = r.b.geometry()[row_of(&r, "p.md")].expect("laid out");
    assert_eq!(h, row.size().height, "the row reports the height it is drawn at");
}

/// The stream is as tall as its rows: scrolled to its end, the last note's text shows whole above the view's foot.
#[test]
fn the_stream_is_as_tall_as_its_rows() {
    let prose = |i: usize| format!("para{i} {}", (0..60).map(|w| format!("word{w}")).collect::<Vec<_>>().join(" "));
    let (_d, r) = heat_rig(|root| {
        for i in 0..12 {
            plain(root, &format!("p{i:02}.md"), &format!("2026-11-06T{:02}:00", 8 + i), &prose(i));
        }
    });
    r.win.window().set_size(slint::LogicalSize::new(1040.0, 720.0));
    r.win.show().unwrap();
    day_page(&r, 6);
    laid(&r);
    r.win.set_viewport_y(100_000.0);
    laid(&r);
    let f = stream(&r);
    let foot = f.absolute_position().y + f.size().height;
    let text = ElementHandle::find_by_element_type_name(&r.win, "StyledText")
        .find(|e| e.accessible_label().is_some_and(|l| l.starts_with("para0 ")))
        .expect("the oldest note, last on the page");
    let (p, s) = (text.absolute_position(), text.size());
    assert!(s.height > 40.0, "it wraps: {s:?}");
    assert!(p.y + s.height <= foot + 0.5, "its end shows: {} vs the view's foot {foot}", p.y + s.height);
}

#[test]
fn a_pill_carries_its_tags_hue() {
    let (_d, r) = heat_rig(work_notes);
    work(&r);
    let b = row_at(&r, row_of(&r, "a.md"));
    let tags = b.tags.iter().map(|t| (t.text.to_string(), t.hue)).collect::<Vec<_>>();
    assert_eq!(tags, [("#Work".to_string(), crate::theme::tags::tag_hue("work") as i32)]);
}

#[test]
fn one_tag_one_hue_across_views() {
    use crate::panel::history::{Row as HistRow, RowKind as HistKind};
    use crate::theme::tags::tag_model;
    let (_d, r) = heat_rig(work_notes);
    work(&r);
    let browse = row_at(&r, row_of(&r, "a.md")).tags.row_data(0).unwrap().hue;
    let hist = crate::panel::history_ctl::to_hrow(&HistRow {
        kind: HistKind::Note,
        key: "n:1".into(),
        y: 0.0,
        h: 0.0,
        time: String::new(),
        text: String::new(),
        md: String::new(),
        tags: vec!["Work".into()],
        shot: false,
        picture: false,
        draft_mark: false,
        label: String::new(),
        count: 0,
        selected: false,
    }, &Default::default())
    .tags
    .row_data(0)
    .unwrap()
    .hue;
    let search = tag_model(&["Work"]).row_data(0).unwrap().hue;
    assert_eq!((hist, search), (browse, browse));
}

/// The pills block `b` shows, as they read.
fn pills(b: &BRow) -> Vec<String> {
    b.tags.iter().map(|t| t.text.to_string()).collect()
}

/// The pills of the note `rel`'s block.
fn pills_of(r: &Rig, rel: &str) -> Vec<String> {
    pills(&row_at(r, row_of(r, rel)))
}

/// Today's note `n.md`, with `extra` in its front matter and `body` its text, the page loaded.
fn inline_rig(extra: &str, body: &str) -> (tempfile::TempDir, Rig) {
    let (d, _root, r) = edit_rig(|root| note_fm(root, "n.md", "2026-11-18T09:00", &fm(extra), body));
    (d, r)
}

/// A tag the block shows inline (in its color, opening its page) has no pill under it: only the note's other tags do,
/// on one line. Selected, the block has every pill again, in the note's order, each with its ×.
#[test]
fn a_tag_shown_inline_has_no_pill_until_its_block_is_selected() {
    let (_d, r) = inline_rig("tags: [work]\n", "#art is life bro\n");
    let b = row_at(&r, row_of(&r, "n.md"));
    assert_eq!(pills(&b), ["#work"]);
    assert_eq!(b.tag_rows.iter().map(|x| x.count).sum::<i32>(), 1, "one pill wrapped");
    select_note(&r, "n.md");
    assert_eq!(pills_of(&r, "n.md"), ["#art", "#work"]);
    for x in ["Remove tag art", "Remove tag work"] {
        assert_eq!(ElementHandle::find_by_accessible_label(&r.win, x).count(), 1, "{x}");
    }
}

#[test]
fn a_tag_only_in_front_matter_keeps_its_pill() {
    let (_d, r) = inline_rig("tags: [art]\n", "bold text\n");
    assert_eq!(pills_of(&r, "n.md"), ["#art"]);
}

/// A tag written only past the block's first lines shows nowhere until "Show N more lines" shows it: its pill stays
/// until then.
#[test]
fn a_tag_below_the_cut_keeps_its_pill_until_shown() {
    let body: String = (1..=40).map(|i| if i == 35 { "line 35 #deep\n\n".to_string() } else { format!("line {i}\n\n") }).collect();
    let (_d, r) = inline_rig("", &body);
    let b = row_of(&r, "n.md");
    assert_eq!((row_at(&r, b).lines.row_count(), row_at(&r, b).more_lines), (30, 10));
    assert_eq!(pills_of(&r, "n.md"), ["#deep"]);
    r.win.invoke_more_lines_clicked(b as i32);
    assert_eq!(row_at(&r, b).more_lines, 0);
    assert!(pills_of(&r, "n.md").is_empty());
}

#[test]
fn an_inline_tag_hides_its_pill_whatever_its_case() {
    let (_d, r) = inline_rig("tags: [art]\n", "#Art here\n");
    assert!(pills_of(&r, "n.md").is_empty());
}

/// A line drawn plain (here, one whose text could pass for the markup's links: `blocks::PLAIN_IF`) shows its tag as
/// plain text, so the tag keeps its pill.
#[test]
fn a_tag_drawn_plain_keeps_its_pill() {
    let (_d, r) = inline_rig("", "#art ](<notrino x\n");
    let b = row_at(&r, row_of(&r, "n.md"));
    assert!(!lines(&b)[0].rich, "drawn plain");
    assert_eq!(pills(&b), ["#art"]);
}
