//! The loader's tests: notes written in a tempdir and indexed, pages loaded on the test's thread.
use super::*;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use chrono::NaiveDate;
use notrino_core::blocks::{Line, LineKind};
use notrino_core::fsutil::hex_hash;
use notrino_core::history::Source;
use notrino_core::index::{DayKind, PageStats, Seek};
use notrino_core::links::Resolved;
use notrino_core::note::note_key;
use notrino_core::projects::ProjectRule;
use notrino_core::syncer::{CopyRef, Found, Kind};
use notrino_core::Settings;

use crate::appstate::AppState;
use crate::browse::model::{Item, LoadedNote, PageData, Picture, CHUNK};
use crate::browse::nav::Page;
use crate::thumbs::test_png as png;

fn day(n: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 11, n).unwrap()
}

fn today() -> NaiveDate {
    day(18)
}

/// Writes the note `rel` in `root`: created at `at` (`2026-11-05T09:00`, an hour east of UTC), with `fm` added to
/// its front matter, and `body`.
fn note_fm(root: &Path, rel: &str, at: &str, fm: &str, body: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, format!("---\ncreated: {at}:00+01:00\n{fm}---\n{body}")).unwrap();
}

fn note(root: &Path, rel: &str, at: &str, body: &str) {
    note_fm(root, rel, at, "", body);
}

/// Writes `bytes` at `rel` in `root`.
fn file(root: &Path, rel: &str, bytes: &[u8]) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, bytes).unwrap();
}

/// The app on the notes in `root`, indexed, window titles allowed (P24: no test depends on the machine's Screen
/// Recording grant).
fn open(root: &Path) -> AppState {
    let mut st = AppState::open(Settings { root: root.to_path_buf(), ..Default::default() }).unwrap();
    st.capturer = Arc::new(crate::capture::fakes::FakeCapture::granted());
    st
}

fn load(st: &AppState, page: Page) -> PageData {
    load_page(st, &page, &Seek::Newest, today(), false).unwrap()
}

fn rels(notes: &[LoadedNote]) -> Vec<String> {
    notes.iter().map(|n| n.page.note.rel_path.to_string_lossy().into_owned()).collect()
}

fn line(t: &str) -> Item {
    Item::Line(Line::plain(LineKind::Paragraph, t))
}

/// `items` with each line's markup cleared, to compare with `line`.
fn texts(items: &[Item]) -> Vec<Item> {
    let mut items = items.to_vec();
    for i in &mut items {
        if let Item::Line(l) = i {
            l.markup.clear();
        }
    }
    items
}

fn pictures(n: &LoadedNote) -> Vec<&Picture> {
    n.items
        .iter()
        .filter_map(|i| match i {
            Item::Picture(p) => Some(p),
            Item::Line(_) => None,
        })
        .collect()
}

fn attachment_reads() -> usize {
    ATTACHMENT_READS.with(|r| r.get())
}

#[test]
fn today_loads_the_day_and_the_recent_days() {
    let d = tempfile::tempdir().unwrap();
    note(d.path(), "t1.md", "2026-11-18T09:00", "first today");
    note(d.path(), "t2.md", "2026-11-18T10:00", "second today");
    note(d.path(), "y.md", "2026-11-17T09:00", "yesterday");
    note(d.path(), "e.md", "2026-11-15T09:00", "earlier");
    let st = open(d.path());
    let data = load(&st, Page::Today);
    assert_eq!(rels(&data.notes), ["t2.md", "t1.md"]);
    assert_eq!(texts(&data.notes[0].items), [line("second today")]);
    let digest: Vec<(NaiveDate, u32)> = data.digest.iter().map(|g| (g.day, g.count)).collect();
    assert_eq!(digest, [(day(17), 1), (day(15), 1)]);
    assert_eq!((data.stats.count, data.total_notes, data.has_older, data.has_newer), (2, 4, false, false));
    assert!(data.added_later.is_empty() && data.linked_here.is_empty() && data.pinned.is_empty());
}

#[test]
fn a_day_page_lists_later_notes_that_link_to_it_under_added_later() {
    let d = tempfile::tempdir().unwrap();
    note(d.path(), "on.md", "2026-11-05T09:00", "on the fifth");
    note(d.path(), "later.md", "2026-11-09T09:00", "[d](notrino://day/2026-11-05)");
    note(d.path(), "before.md", "2026-11-03T09:00", "ahead of it [d](notrino://day/2026-11-05)");
    let st = open(d.path());
    let data = load(&st, Page::Day(day(5)));
    assert_eq!(rels(&data.notes), ["on.md"]);
    assert_eq!(rels(&data.added_later), ["later.md"]);
    let later = &data.added_later[0];
    assert_eq!((later.page.day, later.page.kind), (day(9), DayKind::Created), "under its own day");
    assert_eq!(texts(&later.items), [line("d")]);
    assert!(matches!(later.links.as_slice(), [(_, Resolved::Page(_))]), "{:?}", later.links);
    let linked: Vec<PathBuf> = data.linked_here.iter().map(|n| n.rel_path.clone()).collect();
    assert_eq!(linked, [PathBuf::from("before.md")], "a later note isn't listed twice");
}

#[test]
fn linked_here_excludes_notes_already_on_the_page() {
    let d = tempfile::tempdir().unwrap();
    note_fm(d.path(), "tagged.md", "2026-11-05T09:00", "tags:\n  - Work\n", "see [w](notrino://tag/work)");
    note(d.path(), "other.md", "2026-11-06T09:00", "also [w](notrino://tag/work)");
    let st = open(d.path());
    let data = load(&st, Page::Tag("work".into()));
    assert_eq!(rels(&data.notes), ["tagged.md"]);
    let linked: Vec<PathBuf> = data.linked_here.iter().map(|n| n.rel_path.clone()).collect();
    assert_eq!(linked, [PathBuf::from("other.md")]);
}

/// P43: a page with an address loads the notes pinned to it (`Index::pinned`), oldest first, each its whole note under
/// its own day; they are in no part of its stream, "Added later" or "Linked here", and the header's count is the
/// page's query's. A date jump loads them too; a chunk at either end only leaves them out.
#[test]
fn pinned_notes_load_oldest_first_and_leave_the_stream() {
    let d = tempfile::tempdir().unwrap();
    let pin = "notrino_pins: [notrino://tag/work]\n";
    note_fm(d.path(), "both.md", "2026-11-06T09:00", &format!("tags:\n  - work\n{pin}"), "about work");
    note_fm(d.path(), "pin.md", "2026-11-02T09:00", pin, "the page's own text, see [w](notrino://tag/work)");
    note_fm(d.path(), "t.md", "2026-11-05T09:00", "tags:\n  - work\n", "tagged");
    let day5 = "notrino_pins: [notrino://day/2026-11-05]\n";
    note_fm(d.path(), "on5.md", "2026-11-05T10:00", day5, "of the fifth");
    note_fm(d.path(), "after.md", "2026-11-07T09:00", day5, "[d](notrino://day/2026-11-05)");
    let st = open(d.path());
    let work = Page::Tag("work".into());
    let data = load(&st, work.clone());
    assert_eq!(rels(&data.pinned), ["pin.md", "both.md"], "oldest first");
    assert_eq!(rels(&data.notes), ["t.md"], "neither in the stream");
    assert!(data.linked_here.is_empty(), "nor under Linked here: {:?}", data.linked_here);
    assert_eq!(data.stats.count, 2, "the count is the page's query's");
    let both = &data.pinned[1];
    assert_eq!((both.page.day, both.page.kind, texts(&both.items)), (day(6), DayKind::Created, vec![line("about work")]));
    let jump = load_page(&st, &work, &Seek::From(day(5)), today(), false).unwrap();
    assert_eq!((rels(&jump.pinned), rels(&jump.notes)), (rels(&data.pinned), vec!["t.md".to_string()]), "a date jump");
    let t = data.notes[0].page.cursor();
    let newer = load_page(&st, &work, &Seek::After(t), today(), false).unwrap();
    assert!(newer.notes.is_empty() && newer.pinned.is_empty(), "a chunk leaves them out: {:?}", rels(&newer.notes));

    // A Day page: neither in its stream nor under "Added later".
    let data = load(&st, Page::Day(day(5)));
    assert_eq!(rels(&data.pinned), ["on5.md", "after.md"]);
    assert_eq!(rels(&data.notes), ["t.md"], "the day's other note");
    assert!(data.added_later.is_empty(), "{:?}", rels(&data.added_later));
}

/// A search has no address: nothing is pinned to it, and a pinned note it finds is in its results.
#[test]
fn a_search_page_has_no_pins() {
    let d = tempfile::tempdir().unwrap();
    note_fm(d.path(), "p.md", "2026-11-06T09:00", "notrino_pins: [notrino://tag/work]\n", "an okapi pinned");
    let st = open(d.path());
    let data = load(&st, Page::Search("okapi".into()));
    assert!(data.pinned.is_empty());
    assert_eq!(rels(&data.notes), ["p.md"]);
}

/// A note pinned to the page, read again after a save, is its whole note under its own day, as the page's pins load it,
/// though the page's own query lists it otherwise (appended to on the Day page it is pinned to).
#[test]
fn a_pinned_notes_row_is_its_whole_note() {
    let d = tempfile::tempdir().unwrap();
    let body = "start\n\n*+ 2026-11-05 10:15*\nadded on the 5th";
    note_fm(d.path(), "p.md", "2026-11-03T09:00", "notrino_pins: [notrino://day/2026-11-05]\n", body);
    let st = open(d.path());
    let (row, on_page) = load_row(&st, Path::new("p.md"), &Page::Day(day(5)), today(), false).unwrap();
    let row = row.expect("listed");
    assert!(on_page);
    assert_eq!((row.page.day, row.page.kind), (day(3), DayKind::Created));
    assert_eq!(texts(&row.items).first(), Some(&line("start")), "the whole note: {:?}", row.items);
}

/// The header's names come with the page: a tag's or an app's display (else its key), and the Open Nōtrino shortcut
/// as shown.
#[test]
fn a_page_carries_its_display_name_and_the_shortcut() {
    let d = tempfile::tempdir().unwrap();
    note_fm(d.path(), "a.md", "2026-11-05T09:00", "tags:\n  - Work\n", "words");
    note_fm(d.path(), "b.md", "2026-11-05T10:00", "app_context: {app: Safari, bundle: com.apple.Safari}\n", "web");
    let st = open(d.path());
    assert_eq!(load(&st, Page::Tag("work".into())).title, "Work");
    assert_eq!(load(&st, Page::App("com.apple.Safari".into())).title, "Safari");
    assert_eq!(load(&st, Page::Tag("gone".into())).title, "gone", "no such tag: its key");
    assert_eq!(load(&st, Page::Search("okapi".into())).title, "okapi");
    let shortcut = crate::hotkey::display(&st.settings.get().hotkey);
    assert!(!shortcut.is_empty());
    assert_eq!(load(&st, Page::Today).shortcut, shortcut);
}

#[test]
fn a_search_page_keeps_rank_order() {
    let d = tempfile::tempdir().unwrap();
    note(d.path(), "newer.md", "2026-11-09T09:00", "an okapi in passing, among a good many other words here and there");
    note_fm(d.path(), "older.md", "2026-11-02T09:00", "tags:\n  - okapi\n", "okapi okapi");
    note(d.path(), "none.md", "2026-11-10T09:00", "nothing here");
    let st = open(d.path());
    let ranked: Vec<PathBuf> = st.with_index(|ix| ix.search("okapi", CHUNK)).unwrap().into_iter().map(|h| h.note.rel_path).collect();
    assert_eq!(ranked, [PathBuf::from("older.md"), PathBuf::from("newer.md")], "the older note ranks first");
    let data = load_page(&st, &Page::Search("okapi".into()), &Seek::Newest, today(), false).unwrap();
    assert_eq!(rels(&data.notes), ["older.md", "newer.md"]);
    assert_eq!((data.stats.count, data.stats.first, data.stats.last), (2, Some(day(2)), Some(day(9))));
    assert!(!data.has_older && !data.has_newer);
}

/// A Search page loads its best `CHUNK` matches, and counts every match: its header's count and range are the search's,
/// not those of the notes loaded.
#[test]
fn a_search_page_counts_every_match_not_only_those_loaded() {
    let d = tempfile::tempdir().unwrap();
    for i in 0..CHUNK + 2 {
        note(d.path(), &format!("n{i}.md"), &format!("2026-{:02}-{:02}T09:00", 1 + i / 28, 1 + i % 28), "an okapi");
    }
    note(d.path(), "x.md", "2026-11-10T09:00", "nothing here");
    let st = open(d.path());
    let data = load(&st, Page::Search("okapi".into()));
    assert_eq!(data.notes.len(), CHUNK);
    let date = |m: u32, d: u32| NaiveDate::from_ymd_opt(2026, m, d);
    assert_eq!((data.stats.count, data.stats.first, data.stats.last), (CHUNK as u32 + 2, date(1, 1), date(6, 12)));
    assert_eq!(load(&st, Page::Search("zebra".into())).stats, PageStats::default());
}

/// A chunk asks for `CHUNK + 1` notes: the one past it says more are that way. The other way, one note past the
/// chunk's end is asked for.
#[test]
fn a_page_asks_for_one_more_to_know_there_are_older_notes() {
    let d = tempfile::tempdir().unwrap();
    for i in 0..=CHUNK {
        note(d.path(), &format!("n{i:03}.md"), &format!("2026-11-01T{:02}:{:02}", 8 + i / 60, i % 60), &format!("note {i}"));
    }
    let st = open(d.path());
    let page = Page::Day(day(1));
    let data = load(&st, page.clone());
    assert_eq!((data.notes.len(), data.has_older, data.has_newer), (CHUNK, true, false));
    assert_eq!(rels(&data.notes)[0], format!("n{CHUNK:03}.md"), "newest first");
    let oldest = data.notes.last().unwrap().page.cursor();
    let rest = load_page(&st, &page, &Seek::Before(oldest), today(), false).unwrap();
    assert_eq!((rels(&rest.notes), rest.has_older, rest.has_newer), (vec!["n000.md".to_string()], false, true));
    let first = rest.notes[0].page.cursor();
    let newer = load_page(&st, &page, &Seek::After(first), today(), false).unwrap();
    assert_eq!((newer.notes.len(), newer.has_older, newer.has_newer), (CHUNK, true, false), "exactly a chunk newer");
    assert_eq!(rels(&newer.notes)[0], format!("n{CHUNK:03}.md"), "newest first");
    let jump = load_page(&st, &page, &Seek::From(day(1)), today(), false).unwrap();
    assert_eq!((jump.notes.len(), jump.has_older, jump.has_newer), (CHUNK, true, false));
}

/// Past a chunk of newer notes, the chunk is the nearest ones: the newest is left for the next load.
#[test]
fn a_chunk_of_newer_notes_is_the_nearest_ones() {
    let d = tempfile::tempdir().unwrap();
    for i in 0..CHUNK + 2 {
        note(d.path(), &format!("n{i:03}.md"), &format!("2026-11-01T{:02}:{:02}", 8 + i / 60, i % 60), &format!("note {i}"));
    }
    let st = open(d.path());
    let page = Page::Day(day(1));
    let all = st.with_index(|ix| ix.page(&PageQuery::Day(day(1)), &Seek::Newest, CHUNK + 2)).unwrap();
    let oldest = all.last().unwrap().cursor(); // n000
    let newer = load_page(&st, &page, &Seek::After(oldest), today(), false).unwrap();
    let got = rels(&newer.notes);
    assert_eq!((got.len(), got[0].as_str(), got[CHUNK - 1].as_str()), (CHUNK, "n150.md", "n001.md"), "newest first, n151 left out");
    assert_eq!((newer.has_older, newer.has_newer), (true, true));
}

#[test]
fn a_date_jump_knows_there_are_newer_notes() {
    let d = tempfile::tempdir().unwrap();
    for (i, n) in [3, 5, 7].into_iter().enumerate() {
        note_fm(d.path(), &format!("n{i}.md"), &format!("2026-11-{n:02}T09:00"), "tags:\n  - work\n", "words");
    }
    let st = open(d.path());
    let jump = load_page(&st, &Page::Tag("work".into()), &Seek::From(day(6)), today(), false).unwrap();
    assert_eq!((rels(&jump.notes), jump.has_older, jump.has_newer), (vec!["n1.md".to_string(), "n0.md".to_string()], false, true));
    let before = load_page(&st, &Page::Tag("work".into()), &Seek::From(day(2)), today(), false).unwrap();
    assert!(before.notes.is_empty() && before.has_newer, "nothing on or before the day: every note is newer");
}

#[test]
fn an_appended_note_shows_only_the_appended_section() {
    let d = tempfile::tempdir().unwrap();
    let body = "first part [[First]]\n\n*+ 2026-11-07 10:15*\nadded [[Other]]\n![s](n.assets/s.png)\n";
    note(d.path(), "n.md", "2026-11-05T09:00", body);
    file(d.path(), "n.assets/s.png", &png(40, 20));
    let st = open(d.path());
    let data = load(&st, Page::Day(day(7)));
    let [n] = data.notes.as_slice() else { panic!("{:?}", rels(&data.notes)) };
    assert_eq!(n.page.kind, DayKind::Appended);
    assert_eq!(n.items.len(), 2, "{:?}", n.items);
    assert_eq!(texts(&n.items)[0], line("added Other"));
    assert!(matches!(&n.items[1], Item::Picture(p) if p.px == (40, 20)), "{:?}", n.items[1]);
    let links: Vec<&str> = n.links.iter().map(|(l, _)| l.text.as_str()).collect();
    assert_eq!(links, ["Other"], "the section's links only");
    let whole = &load(&st, Page::Day(day(5))).notes[0];
    let links: Vec<&str> = whole.links.iter().map(|(l, _)| l.text.as_str()).collect();
    assert_eq!(links, ["First", "Other"], "on its own day, the whole note's");
}

#[test]
fn a_picture_line_arrives_as_a_picture_with_its_size_and_label() {
    let d = tempfile::tempdir().unwrap();
    note(d.path(), "n.md", "2026-11-05T09:00", "a\n![shot|300](n.assets/s.png)\nb");
    file(d.path(), "n.assets/s.png", &png(1600, 900));
    let st = open(d.path());
    let data = load(&st, Page::Day(day(5)));
    let path = st.store.root().join("n.assets").join("s.png");
    let pic = Item::Picture(Picture { path, px: (1600, 900), stored_w: Some(300), label: "shot".into(), in_cloud: false });
    assert_eq!(texts(&data.notes[0].items), [line("a"), pic, line("b")]);
}

/// A picture still in the cloud is never read for its size: it arrives as a picture of the placeholder's size, as the
/// panel's column shows it.
#[test]
fn a_picture_in_the_cloud_arrives_with_the_placeholder_size() {
    let d = tempfile::tempdir().unwrap();
    note(d.path(), "n.md", "2026-11-05T09:00", "a\n![shot](n.assets/s.png)\nb");
    file(d.path(), "n.assets/s.png", &png(1600, 900));
    let st = open(d.path());
    st.store.set_stand_in_check(Arc::new(|abs: &Path| abs.ends_with("s.png")));
    let data = load(&st, Page::Day(day(5)));
    let path = st.store.root().join("n.assets").join("s.png");
    let px = crate::panel::picture_lines::PLACEHOLDER_PX;
    let pic = Item::Picture(Picture { path, px, stored_w: None, label: "shot".into(), in_cloud: true });
    assert_eq!(texts(&data.notes[0].items), [line("a"), pic, line("b")]);
}

#[test]
fn a_bare_name_is_found_in_obsidians_attachment_folder_read_once() {
    let d = tempfile::tempdir().unwrap();
    file(d.path(), ".obsidian/app.json", br#"{"attachmentFolderPath": "attachments"}"#);
    file(d.path(), "attachments/p.png", &png(40, 20));
    file(d.path(), "n.assets/s.png", &png(40, 20));
    note(d.path(), "one.md", "2026-11-05T09:00", "![[p.png]]");
    note(d.path(), "two.md", "2026-11-05T10:00", "x\n![[p.png]]");
    note(d.path(), "three.md", "2026-11-06T09:00", "![s](n.assets/s.png)");
    let st = open(d.path());
    let at = st.store.root().join("attachments").join("p.png");
    let before = attachment_reads();
    let data = load(&st, Page::Day(day(5)));
    for n in &data.notes {
        let found: Vec<&Path> = pictures(n).iter().map(|p| p.path.as_path()).collect();
        assert_eq!(found, [at.as_path()], "{}", n.page.note.rel_path.display());
    }
    assert_eq!(attachment_reads() - before, 1, "once for the page");
    let data = load(&st, Page::Day(day(6)));
    assert_eq!(pictures(&data.notes[0]).len(), 1);
    assert_eq!(attachment_reads() - before, 1, "a page with no bare name never reads it");
}

#[test]
fn a_picture_whose_file_is_missing_or_unreadable_stays_text() {
    let d = tempfile::tempdir().unwrap();
    let lines = ["![m](n.assets/missing.png)", "![t](n.assets/t.png)", "![](../../etc/x.png)"];
    note(d.path(), "n.md", "2026-11-05T09:00", &lines.join("\n\n"));
    file(d.path(), "n.assets/t.png", b"not a picture");
    let st = open(d.path());
    let data = load(&st, Page::Day(day(5)));
    let want: Vec<Item> = lines.iter().map(|l| line(l)).collect();
    assert_eq!(texts(&data.notes[0].items), want);
}

#[test]
fn an_embed_that_is_no_note_gets_no_chip() {
    let d = tempfile::tempdir().unwrap();
    note(d.path(), "src.md", "2026-11-05T09:00", "![[s.png]]\n\n[[Other]]\n\n![[Gone]]\n\n![[Other]]");
    note(d.path(), "Other.md", "2026-11-04T09:00", "the other note");
    file(d.path(), "s.png", &png(40, 20));
    let st = open(d.path());
    let data = load(&st, Page::Day(day(5)));
    let links: Vec<(&str, bool, &Resolved)> = data.notes[0].links.iter().map(|(l, r)| (l.text.as_str(), l.embed, r)).collect();
    let other = Resolved::Note(PathBuf::from("Other.md"));
    assert_eq!(links, [("Other", false, &other), ("Other", true, &other)]);
}

/// Replies an inline loader delivered, and what it opened full size.
struct Rec {
    replies: Rc<RefCell<Vec<Reply>>>,
    opened: Rc<RefCell<Vec<PathBuf>>>,
}

fn inline(st: AppState) -> (Loader, Rec) {
    let rec = Rec { replies: Rc::default(), opened: Rc::default() };
    let (r, o) = (rec.replies.clone(), rec.opened.clone());
    let l = Loader::inline(Arc::new(st), move |p: &Path| o.borrow_mut().push(p.to_path_buf()), move |x| r.borrow_mut().push(x));
    (l, rec)
}

#[test]
fn a_preview_request_runs_the_hook_with_its_path() {
    let d = tempfile::tempdir().unwrap();
    let (l, rec) = inline(open(d.path()));
    l.request(Request::Preview { path: PathBuf::from("/x/s.png") });
    assert_eq!(*rec.opened.borrow(), [PathBuf::from("/x/s.png")]);
    assert!(rec.replies.borrow().is_empty(), "no reply");
}

#[test]
fn a_page_during_a_rebuild_carries_the_progress() {
    let d = tempfile::tempdir().unwrap();
    let st = open(d.path());
    assert_eq!(load(&st, Page::Today).rebuilding, None);
    st.index_progress.set(Some((40, 200)));
    assert_eq!(load(&st, Page::Today).rebuilding, Some((40, 200)));
}

#[test]
fn an_inline_loader_delivers_before_request_returns() {
    let d = tempfile::tempdir().unwrap();
    note(d.path(), "t.md", "2026-11-18T09:00", "today");
    let (l, rec) = inline(open(d.path()));
    l.request(Request::Page { gen: 7, page: Page::Today, seek: Seek::Newest, today: today(), tag_on: false });
    let replies = rec.replies.borrow();
    let [Reply::Page { gen: 7, page: Page::Today, seek: Seek::Newest, data: Ok(data) }] = replies.as_slice() else { panic!("{replies:?}") };
    assert_eq!(rels(&data.notes), ["t.md"]);
}

/// A page, sidebar or note load that panics still answers, with the page error (logged): the window never waits
/// for a reply that won't come, nor calls a broken load a stalled folder.
#[test]
fn a_load_that_panics_answers_with_the_page_error() {
    let d = tempfile::tempdir().unwrap();
    note(d.path(), "n.md", "2026-11-18T09:00", "today");
    let (l, rec) = inline(open(d.path()));
    let requests = [
        Request::Page { gen: 1, page: Page::Today, seek: Seek::Newest, today: today(), tag_on: false },
        Request::Sidebar { gen: 2, page: Page::Today, month: today(), today: today(), tag_on: false },
        Request::Note { gen: 3, rel: PathBuf::from("n.md") },
        Request::Row { gen: 4, rel: PathBuf::from("n.md"), page: Page::Today, today: today(), tag_on: false },
    ];
    for r in requests.iter().cloned() {
        PANIC_NEXT.with(|p| p.set(true));
        l.request(r);
    }
    let failed = |e: &AppError| (e.op, e.cause) == (Op::BrowsePage, Cause::Other);
    let replies = rec.replies.borrow();
    let [Reply::Page { gen: 1, data: Err(a), .. }, Reply::Sidebar { gen: 2, data: Err(b) }, Reply::Note { gen: 3, note: Err(c), .. }, Reply::Row { gen: 4, note: Err(e), on_page: false, .. }] =
        replies.as_slice()
    else {
        panic!("{replies:?}")
    };
    assert!(failed(a) && failed(b) && failed(c) && failed(e), "{a:?} {b:?} {c:?} {e:?}");
    drop(replies);
    l.request(requests[0].clone());
    assert!(matches!(rec.replies.borrow().last(), Some(Reply::Page { data: Ok(_), .. })), "the next load works");
}

/// One note again, as a page lists it under its own day (what opening a note from a link asks first); a path the
/// index doesn't list is `None`.
#[test]
fn a_note_request_answers_with_that_note_under_its_day() {
    let d = tempfile::tempdir().unwrap();
    note(d.path(), "n.md", "2026-11-05T09:00", "a\n![s](n.assets/s.png)\n\n*+ 2026-11-07 10:15*\nadded");
    file(d.path(), "n.assets/s.png", &png(40, 20));
    let (l, rec) = inline(open(d.path()));
    l.request(Request::Note { gen: 2, rel: PathBuf::from("n.md") });
    l.request(Request::Note { gen: 3, rel: PathBuf::from("gone.md") });
    let replies = rec.replies.borrow();
    let [Reply::Note { gen: 2, rel, note: Ok(Some(n)) }, Reply::Note { gen: 3, note: Ok(None), .. }] = replies.as_slice() else { panic!("{replies:?}") };
    assert_eq!(rel, Path::new("n.md"));
    assert_eq!((n.page.day, n.page.kind), (day(5), DayKind::Created));
    assert_eq!(pictures(n).len(), 1, "its pictures, read on the loader");
    assert_eq!(n.items.len(), 4, "the whole note: a, the picture, the mark, added: {:?}", n.items);
}

/// One note's row after a save, as the page on show lists it: its day and kind are the page's (an appended note shows
/// its section). A note the page's own query no longer lists comes under its own day, still on the page when it is
/// pinned there, when it links to a Day page it was written after, or on a Search page; else it left the page. A path
/// the index doesn't list is `None`. The reply names the page it was read for.
#[test]
fn a_row_reply_says_whether_it_is_still_on_the_page() {
    let d = tempfile::tempdir().unwrap();
    note(d.path(), "tagged.md", "2026-11-05T09:00", "tagged #work");
    note(d.path(), "plain.md", "2026-11-05T10:00", "plain");
    note_fm(d.path(), "pinned.md", "2026-11-04T09:00", "notrino_pins: [notrino://tag/work]\n", "pinned only");
    note(d.path(), "app.md", "2026-11-03T09:00", "start\n\n*+ 2026-11-05 10:15*\nadded on the 5th");
    note(d.path(), "later.md", "2026-11-07T09:00", "about [the 5th](notrino://day/2026-11-05)");
    note(d.path(), "early.md", "2026-11-02T09:00", "before [the 5th](notrino://day/2026-11-05)");
    let (l, rec) = inline(open(d.path()));
    let ask = |rel: &str, page: Page| l.request(Request::Row { gen: 4, rel: PathBuf::from(rel), page, today: today(), tag_on: false });
    let work = Page::Tag("work".into());
    ask("tagged.md", work.clone());
    ask("plain.md", work.clone());
    ask("pinned.md", work.clone());
    ask("app.md", Page::Day(day(5)));
    ask("later.md", Page::Day(day(5)));
    ask("early.md", Page::Day(day(5)));
    ask("plain.md", Page::Search("zebra".into()));
    ask("gone.md", work.clone());
    let replies = rec.replies.borrow();
    // Each reply's path, page, the day and kind of the note it carries, and whether it is on the page.
    type Row = (String, Page, Option<(NaiveDate, DayKind)>, bool);
    let rows: Vec<Row> = replies
        .iter()
        .map(|r| match r {
            Reply::Row { gen: 4, rel, page, note: Ok(n), on_page } => {
                (rel.to_string_lossy().into_owned(), page.clone(), n.as_ref().map(|n| (n.page.day, n.page.kind)), *on_page)
            }
            other => panic!("{other:?}"),
        })
        .collect();
    let row = |rel: &str, page: &Page, at: Option<(u32, DayKind)>, on: bool| (rel.to_string(), page.clone(), at.map(|(n, k)| (day(n), k)), on);
    let five = Page::Day(day(5));
    let created = DayKind::Created;
    assert_eq!(
        rows,
        [
            row("tagged.md", &work, Some((5, created)), true),
            row("plain.md", &work, Some((5, created)), false),
            row("pinned.md", &work, Some((4, created)), true),
            row("app.md", &five, Some((5, DayKind::Appended)), true),
            row("later.md", &five, Some((7, created)), true),
            row("early.md", &five, Some((2, created)), false),
            row("plain.md", &Page::Search("zebra".into()), Some((5, created)), true),
            row("gone.md", &work, None, false),
        ]
    );
    let Reply::Row { note: Ok(Some(app)), .. } = &replies[3] else { unreachable!() };
    assert_eq!(texts(&app.items), [line("added on the 5th")], "the day's section, as the page shows it");
}

#[test]
fn backlinks_and_jump_answer_through_the_loader() {
    let d = tempfile::tempdir().unwrap();
    note(d.path(), "target.md", "2026-11-05T09:00", "the okapi note");
    note(d.path(), "src.md", "2026-11-06T09:00", "about [[target]] okapi");
    note_fm(d.path(), "tagged.md", "2026-11-07T09:00", "tags:\n  - okapi\n", "tagged okapi");
    let (l, rec) = inline(open(d.path()));
    l.request(Request::Backlinks { gen: 3, rel: PathBuf::from("target.md") });
    l.request(Request::Jump { gen: 4, query: "ok".into(), today: today() });
    let replies = rec.replies.borrow();
    let [Reply::Backlinks { gen: 3, rel, notes }, Reply::Jump { gen: 4, rows, notes: hits }] = replies.as_slice() else { panic!("{replies:?}") };
    assert_eq!(rel, Path::new("target.md"));
    let from: Vec<&str> = notes.iter().map(|n| n.rel_path.as_str()).collect();
    assert_eq!(from, ["src.md"]);
    let labels: Vec<&str> = rows.iter().map(|r| r.label.as_str()).collect();
    assert_eq!(labels, ["#okapi"], "pages only: no notes among the rows");
    assert_eq!(hits.len(), 3, "the notes are search hits");
}

/// The jump box lists `MAX_ROWS` rows at most: its pages first, then as many of the notes the search finds as fit.
#[test]
fn a_jump_lists_its_pages_then_notes_up_to_the_most_rows() {
    let d = tempfile::tempdir().unwrap();
    note_fm(d.path(), "tagged.md", "2026-11-07T09:00", "tags:\n  - okapi\n", "tagged okapi");
    for i in 0..linkpick::MAX_ROWS + 2 {
        note(d.path(), &format!("n{i}.md"), &format!("2026-11-05T09:{i:02}"), "okapi");
    }
    let (l, rec) = inline(open(d.path()));
    l.request(Request::Jump { gen: 1, query: "okapi".into(), today: today() });
    let replies = rec.replies.borrow();
    let [Reply::Jump { gen: 1, rows, notes }] = replies.as_slice() else { panic!("{replies:?}") };
    let labels: Vec<&str> = rows.iter().map(|r| r.label.as_str()).collect();
    assert_eq!(labels, ["#okapi"]);
    assert_eq!(notes.len(), linkpick::MAX_ROWS - 1, "the notes that fit under the page");
}

/// The jump box offers the confirmed projects' pages, as the `[[` picker does.
#[test]
fn the_jump_box_offers_a_confirmed_project() {
    let d = tempfile::tempdir().unwrap();
    let rule = notrino_core::projects::ProjectRule {
        slug: "note-app".into(),
        name: "Note App".into(),
        matches: "note_app".into(),
        bundles: vec!["com.microsoft.VSCode".into()],
        tag: None,
    };
    file(d.path(), "notrino/projects/note-app.md", notrino_core::projects::render_rule(&rule).as_bytes());
    let st = open(d.path());
    crate::projects::reload(&st);
    let (l, rec) = inline(st);
    l.request(Request::Jump { gen: 1, query: "note".into(), today: today() });
    let replies = rec.replies.borrow();
    let [Reply::Jump { gen: 1, rows, .. }] = replies.as_slice() else { panic!("{replies:?}") };
    let pages: Vec<(&linkpick::Pick, &str)> = rows.iter().map(|r| (&r.pick, r.label.as_str())).collect();
    let project = linkpick::Pick::Page { uri: notrino_core::pages::PageUri::Project("note-app".into()), label: "Note App".into() };
    assert_eq!(pages, [(&project, "Note App")]);
}

/// A jump box request replaces one still waiting, as a page request does: only the newest query's rows show.
#[test]
fn a_waiting_jump_request_is_replaced_by_the_newer_one() {
    let mut q = VecDeque::new();
    let jump = |gen: u64| Request::Jump { gen, query: format!("q{gen}"), today: today() };
    let backlinks = Request::Backlinks { gen: 2, rel: PathBuf::from("a.md") };
    enqueue(&mut q, jump(1));
    enqueue(&mut q, backlinks.clone());
    enqueue(&mut q, jump(3));
    assert_eq!(Vec::from(q), [backlinks, jump(3)]);
}

/// A rename count answers the notes the rename rewrites (tagged with the tag or one under it, pinned to its page,
/// linking to it) and those that have the new tag already; none merged into when the key stays (a change of case). A
/// count request replaces one still waiting.
#[test]
fn a_rename_count_answers_the_notes_touched_and_those_merged_into() {
    let d = tempfile::tempdir().unwrap();
    note(d.path(), "a.md", "2026-11-05T09:00", "#hobby one");
    note(d.path(), "b.md", "2026-11-05T10:00", "#hobby/soup two");
    note_fm(d.path(), "p.md", "2026-11-05T11:00", "notrino_pins:\n  - notrino://tag/hobby\n", "pinned");
    note(d.path(), "l.md", "2026-11-05T12:00", "see [hobby](notrino://tag/hobby)");
    note(d.path(), "x.md", "2026-11-05T13:00", "#hobbyx #art");
    let (l, rec) = inline(open(d.path()));
    let count = |gen: u64, new_key: &str| Request::RenameCount { gen, old: "hobby".into(), new_key: new_key.into() };
    for (gen, new_key) in [(1, "art"), (2, "hobby"), (3, "nothing")] {
        l.request(count(gen, new_key));
    }
    let got: Vec<(u64, (usize, usize))> = rec
        .replies
        .borrow()
        .iter()
        .map(|r| match r {
            Reply::RenameCount { gen, counts } => (*gen, *counts.as_ref().unwrap()),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(got, [(1, (4, 1)), (2, (4, 0)), (3, (4, 0))]);
    let mut q = VecDeque::new();
    let backlinks = Request::Backlinks { gen: 2, rel: PathBuf::from("a.md") };
    enqueue(&mut q, count(1, "a"));
    enqueue(&mut q, backlinks.clone());
    enqueue(&mut q, count(3, "ab"));
    assert_eq!(Vec::from(q), [backlinks, count(3, "ab")], "the newest count replaces one waiting");
}

#[test]
fn bulk_counts_cover_the_whole_page_not_the_chunk() {
    let d = tempfile::tempdir().unwrap();
    for i in 0..CHUNK + 2 {
        note(d.path(), &format!("n{i}.md"), &format!("2026-{:02}-{:02}T09:00", 1 + i / 28, 1 + i % 28), "an okapi #zoo");
    }
    note(d.path(), "x.md", "2026-11-10T09:00", "one more okapi");
    let st = open(d.path());
    let c = bulk_counts(&st, &Page::Search("okapi".into()), today()).unwrap();
    assert_eq!(c.total, CHUNK + 3);
    assert_eq!(c.tags.iter().map(|t| (t.key.as_str(), t.count as usize)).collect::<Vec<_>>(), [("zoo", CHUNK + 2)]);
    assert_eq!(page_refs(&st, &Page::Tag("zoo".into()), today()).unwrap().len(), CHUNK + 2);
    assert_eq!(page_refs(&st, &Page::Untagged, today()).unwrap().len(), 1);
    assert!(page_refs(&st, &Page::Conflicts, today()).unwrap().is_empty());
}

/// A bulk count request replaces one still waiting.
#[test]
fn a_bulk_count_replaces_one_waiting() {
    let mut q = VecDeque::new();
    let count = |gen: u64| Request::BulkCount { gen, page: Page::Untagged, today: today() };
    let backlinks = Request::Backlinks { gen: 2, rel: PathBuf::from("a.md") };
    enqueue(&mut q, count(1));
    enqueue(&mut q, backlinks.clone());
    enqueue(&mut q, count(3));
    assert_eq!(Vec::from(q), [backlinks, count(3)]);
}

/// The link picker's sources load once per link query (`link`): each of its texts is topped up and answered from them
/// (`linkpick::candidates`); a new link query loads them again. A pick request replaces one still waiting.
#[test]
fn pick_sources_load_once_per_link_query() {
    let d = tempfile::tempdir().unwrap();
    note(d.path(), "m.md", "2026-11-05T09:00", "Meeting notes");
    note(d.path(), "g.md", "2026-11-06T09:00", "Mango");
    let (l, rec) = inline(open(d.path()));
    let loads = || SOURCE_LOADS.with(|n| n.get());
    let before = loads();
    let pick = |gen: u64, link: u64, query: &str| Request::Pick { gen, link, query: query.into(), today: today() };
    for (gen, q) in [(1, "m"), (2, "me"), (3, "mee")] {
        l.request(pick(gen, 1, q));
    }
    assert_eq!(loads(), before + 1, "three texts of one link query: one load");
    l.request(pick(4, 2, "m"));
    assert_eq!(loads(), before + 2, "a new link query loads again");
    let replies = rec.replies.borrow();
    let got: Vec<(u64, Vec<&str>)> = replies
        .iter()
        .map(|r| match r {
            Reply::Pick { gen, rows } => (*gen, rows.iter().map(|x| x.label.as_str()).collect()),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(got, [(1, vec!["Mango", "Meeting notes"]), (2, vec!["Meeting notes"]), (3, vec!["Meeting notes"]), (4, vec!["Mango", "Meeting notes"])]);
    let mut q = VecDeque::new();
    let backlinks = Request::Backlinks { gen: 2, rel: PathBuf::from("a.md") };
    enqueue(&mut q, pick(1, 1, "a"));
    enqueue(&mut q, backlinks.clone());
    enqueue(&mut q, pick(3, 1, "ab"));
    assert_eq!(Vec::from(q), [backlinks, pick(3, 1, "ab")], "the newest pick replaces one waiting");
}

/// A link query whose sources fail to load answers no rows, and is not tried (nor logged) again for its later texts;
/// the next link query tries again.
#[test]
fn a_failed_pick_load_is_tried_once_per_link_query() {
    let d = tempfile::tempdir().unwrap();
    note(d.path(), "m.md", "2026-11-05T09:00", "Meeting notes");
    let (l, rec) = inline(open(d.path()));
    let loads = || SOURCE_LOADS.with(|n| n.get());
    let before = loads();
    let pick = |gen: u64, link: u64, query: &str| Request::Pick { gen, link, query: query.into(), today: today() };
    SOURCES_FAIL.with(|f| f.set(true));
    l.request(pick(1, 1, "m"));
    l.request(pick(2, 1, "me"));
    assert_eq!(loads(), before + 1, "tried once for the link query");
    SOURCES_FAIL.with(|f| f.set(false));
    l.request(pick(3, 1, "mee"));
    assert_eq!(loads(), before + 1, "not again for its later texts");
    l.request(pick(4, 2, "me"));
    assert_eq!(loads(), before + 2, "a new link query tries again");
    let replies = rec.replies.borrow();
    let got: Vec<(u64, usize)> = replies
        .iter()
        .map(|r| match r {
            Reply::Pick { gen, rows } => (*gen, rows.len()),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(got, [(1, 0), (2, 0), (3, 0), (4, 1)]);
}

#[test]
fn a_sidebar_counts_by_the_pages_query() {
    let d = tempfile::tempdir().unwrap();
    let work = "tags:\n  - Work\n";
    note_fm(d.path(), "a.md", "2026-11-05T09:00", work, "a");
    note_fm(d.path(), "b.md", "2026-11-05T10:00", work, "b");
    note_fm(d.path(), "c.md", "2026-10-01T09:00", work, "c");
    note_fm(d.path(), "e.md", "2026-06-01T09:00", work, "e");
    note_fm(d.path(), "s.md", "2026-11-17T09:00", "app_context: {app: Safari, bundle: com.apple.Safari}\n", "web");
    let st = open(d.path());
    let tag = load_sidebar(&st, &Page::Tag("work".into()), day(1), today(), false).unwrap();
    assert_eq!(tag.month, [(day(5), 2)]);
    let oct = NaiveDate::from_ymd_opt(2026, 10, 1).unwrap();
    assert_eq!(tag.ninety, [(oct, 1), (day(5), 2)], "June is past ninety days");
    assert_eq!(tag.strip.len(), 3, "June is in the six months");
    let tags: Vec<(&str, u32)> = tag.tags.iter().map(|t| (t.display.as_str(), t.count)).collect();
    assert_eq!(tags, [("Work", 4)]);
    let apps: Vec<&str> = tag.apps.iter().map(|a| a.display.as_str()).collect();
    assert_eq!((apps, tag.health), (vec!["Safari"], None));
    let all = load_sidebar(&st, &Page::Today, day(1), today(), false).unwrap();
    assert_eq!(all.month, [(day(5), 2), (day(17), 1)], "every note");
    let project = load_sidebar(&st, &Page::Project("p".into()), day(1), today(), false).unwrap();
    assert!(project.month.is_empty() && project.ninety.is_empty() && project.strip.is_empty(), "no rule named p: no query");
}

/// Writes `n` notes captured from Terminal with `name` as the window's title, on Nov 5 and 6.
fn titled(root: &Path, name: &str, n: usize) {
    for i in 0..n {
        let fm = format!("app_context: {{app: Terminal, bundle: com.apple.Terminal, window: \"{name}\"}}\n");
        note_fm(root, &format!("{name}-{i}.md"), &format!("2026-11-0{}T09:00", 5 + i % 2), &fm, &format!("{name} {i}"));
    }
}

/// The sidebar's projects come with their pages' counts (`page_stats`: a rule's tag arm too); a confirmed name and a
/// dismissed one are never suggested, in any case, nor anything before the rule files are read. Without Screen
/// Recording nothing is suggested.
#[test]
fn the_sidebar_never_suggests_a_known_name() {
    use notrino_core::index::PageQuery;
    use notrino_core::projects::{render_dismissed, render_rule, ProjectRule};
    let d = tempfile::tempdir().unwrap();
    titled(d.path(), "note_app", 5);
    titled(d.path(), "Dotfiles", 6);
    titled(d.path(), "okapi", 7);
    // Always beside the dismissed name, which has more notes: a name of its own all the same.
    titled(d.path(), "work — Dotfiles", 5);
    note_fm(d.path(), "tagged.md", "2026-11-07T09:00", "tags:\n  - jot\n", "tagged");
    let rule = ProjectRule {
        slug: "note-app".into(),
        name: "Note App".into(),
        matches: "note_app".into(),
        bundles: vec!["com.apple.Terminal".into()],
        tag: Some("jot".into()),
    };
    file(d.path(), "notrino/projects/note-app.md", render_rule(&rule).as_bytes());
    file(d.path(), "notrino/projects/dismissed.md", render_dismissed(&["DOTFILES".into()]).as_bytes());
    let st = open(d.path());
    let before = load_sidebar(&st, &Page::Today, day(1), today(), false).unwrap();
    let names = |s: &SidebarData| s.suggestions.iter().map(|c| c.name.clone()).collect::<Vec<_>>();
    // Until the rule files are first read, any name may be known: nothing is suggested.
    assert!(before.suggestions.is_empty(), "{:?}", names(&before));
    assert!(before.projects.is_empty() && !before.titles_denied);
    crate::projects::reload(&st);
    let side = load_sidebar(&st, &Page::Today, day(1), today(), false).unwrap();
    assert_eq!(names(&side), ["okapi", "work"]);
    assert_eq!(side.suggestions[0].notes, 7);
    let count = st.index().page_stats(&PageQuery::Project(rule.clone())).unwrap().count;
    assert_eq!(side.projects, [(rule, count)]);
    assert_eq!(count, 6, "five by title and one by tag");

    use crate::capture::fakes::FakeCapture;
    let mut st = st;
    st.capturer = Arc::new(FakeCapture { perm: std::sync::Mutex::new(Permission::Denied), ..FakeCapture::granted() });
    let denied = load_sidebar(&st, &Page::Today, day(1), today(), false).unwrap();
    assert!(denied.titles_denied && denied.suggestions.is_empty());
    assert_eq!(denied.projects.len(), 1, "the projects stay");
}

/// `rule`'s file written in `root` as `notrino/projects/<file>.md`.
fn rule_file(root: &Path, file: &str, rule: &ProjectRule) {
    file_at(root, &format!("notrino/projects/{file}.md"), &notrino_core::projects::render_rule(rule));
}

fn file_at(root: &Path, rel: &str, text: &str) {
    file(root, rel, text.as_bytes());
}

fn note_app() -> ProjectRule {
    ProjectRule {
        slug: "note-app".into(),
        name: "Note App".into(),
        matches: "note_app".into(),
        bundles: vec!["com.apple.Terminal".into(), "com.microsoft.VSCode".into()],
        tag: Some("jot".into()),
    }
}

/// Sorted.
fn sorted(mut v: Vec<String>) -> Vec<String> {
    v.sort();
    v
}

/// A Project page lists, once each, the notes its rule matches: by window title in its apps, by its tag, and those
/// linking to the page (P9: none of them again under "Linked here"). Its header has the rule's name and its apps by
/// display name (a bundle no note has, by its id); its rule file comes along for "Reveal rule file".
#[test]
fn a_project_page_lists_title_matches_tagged_notes_and_linking_notes() {
    let d = tempfile::tempdir().unwrap();
    titled(d.path(), "note_app", 3);
    note_fm(d.path(), "safari.md", "2026-11-05T10:00", "app_context: {app: Safari, bundle: com.apple.Safari, window: \"note_app\"}\n", "other app");
    note_fm(d.path(), "tagged.md", "2026-11-07T09:00", "tags:\n  - Jot\n", "tagged");
    note(d.path(), "links.md", "2026-11-08T09:00", "see [p](notrino://project/note-app)");
    note_fm(d.path(), "both.md", "2026-11-09T09:00", "tags:\n  - jot\n", "tagged and [p](notrino://project/note-app)");
    note(d.path(), "other.md", "2026-11-09T10:00", "nothing to do with it");
    rule_file(d.path(), "note-app", &note_app());
    let st = open(d.path());
    crate::projects::reload(&st);
    let data = load(&st, Page::Project("note-app".into()));
    let want = ["both.md", "links.md", "note_app-0.md", "note_app-1.md", "note_app-2.md", "tagged.md"];
    assert_eq!(sorted(rels(&data.notes)), want);
    assert_eq!(data.stats.count, 6);
    assert!(data.linked_here.is_empty(), "the stream lists them: {:?}", data.linked_here);
    assert_eq!(data.rule, Some(note_app()));
    assert_eq!(data.candidate, None);
    assert_eq!(data.title, "Note App");
    assert_eq!(data.apps, ["Terminal", "com.microsoft.VSCode"], "by display name, else the bundle id");
    assert_eq!(data.rule_file, Some(d.path().join("notrino").join("projects").join("note-app.md")));
}

/// A preview lists what "Make a project" would (P25: the rule `rule_for` makes, with no slug, so nothing links to
/// it), its tag arm only while the banner's checkbox is on; it carries its candidate and the candidate's apps.
#[test]
fn a_preview_lists_what_the_rule_would_match_and_follows_the_tag_checkbox() {
    let d = tempfile::tempdir().unwrap();
    for i in 0..5 {
        let fm = "app_context: {app: Terminal, bundle: com.apple.Terminal, window: \"~/dotfiles — zsh\"}\ntags:\n  - cfg\n";
        note_fm(d.path(), &format!("t{i}.md"), &format!("2026-11-0{}T09:00", 5 + i % 2), fm, "titled");
    }
    note_fm(d.path(), "tagged.md", "2026-11-09T09:00", "tags:\n  - cfg\n", "tagged only");
    note(d.path(), "other.md", "2026-11-09T10:00", "unrelated");
    let st = open(d.path());
    let page = Page::Suggested("dotfiles".into());
    let off = load_page(&st, &page, &Seek::Newest, today(), false).unwrap();
    assert_eq!(sorted(rels(&off.notes)), ["t0.md", "t1.md", "t2.md", "t3.md", "t4.md"]);
    assert_eq!(off.stats.count, 5);
    let c = off.candidate.clone().expect("a candidate");
    assert_eq!((c.name.as_str(), c.tag.as_deref(), c.bundles.as_slice()), ("dotfiles", Some("cfg"), &["com.apple.Terminal".to_string()][..]));
    assert_eq!((off.title.as_str(), off.apps.as_slice(), off.rule.is_none()), ("dotfiles", &["Terminal".to_string()][..], true));
    assert!(off.linked_here.is_empty() && off.rule_file.is_none());
    let on = load_page(&st, &page, &Seek::Newest, today(), true).unwrap();
    assert_eq!(sorted(rels(&on.notes)), ["t0.md", "t1.md", "t2.md", "t3.md", "t4.md", "tagged.md"]);
    assert_eq!((on.stats.count, on.candidate), (6, Some(c)));
}

/// P28: a preview of a name that is now a project's (a rule arrived by sync, in any case) carries only that rule,
/// read from the project set without a query: the window turns it into the project's page.
#[test]
fn a_preview_of_a_name_now_a_project_carries_only_its_rule() {
    let d = tempfile::tempdir().unwrap();
    titled(d.path(), "note_app", 5);
    let st = open(d.path());
    assert!(load(&st, Page::Suggested("note_app".into())).candidate.is_some());
    rule_file(d.path(), "note-app", &note_app());
    crate::projects::reload(&st);
    let data = load(&st, Page::Suggested("Note_App".into()));
    assert_eq!(data.rule, Some(note_app()));
    assert!(data.notes.is_empty() && data.candidate.is_none() && data.stats.count == 0);
}

/// A project no rule names (removed, or not read yet) and a preview of a name no title holds are empty pages: no
/// query runs on them, so not every note is listed.
#[test]
fn an_unknown_project_is_an_empty_page() {
    let d = tempfile::tempdir().unwrap();
    titled(d.path(), "note_app", 5);
    note(d.path(), "other.md", "2026-11-09T10:00", "unrelated");
    let st = open(d.path());
    let data = load(&st, Page::Project("nope".into()));
    assert!(data.notes.is_empty() && data.linked_here.is_empty());
    assert_eq!((data.stats.count, data.title.as_str(), data.rule.is_none(), data.rule_file.is_none()), (0, "nope", true, true));
    assert!(data.apps.is_empty());
    let data = load(&st, Page::Suggested("okapi".into()));
    assert!(data.notes.is_empty() && data.candidate.is_none() && data.rule.is_none());
    assert_eq!((data.stats.count, data.title.as_str()), (0, "okapi"));
}

/// P26: on a Project page, and on a preview, the heat map and the strip count that page's notes (the preview's tag
/// arm as its checkbox is).
#[test]
fn a_project_page_shades_its_own_notes_in_the_heat_map() {
    let d = tempfile::tempdir().unwrap();
    titled(d.path(), "note_app", 5);
    note_fm(d.path(), "tagged.md", "2026-11-09T09:00", "tags:\n  - jot\n", "tagged");
    note(d.path(), "other.md", "2026-11-10T09:00", "unrelated");
    rule_file(d.path(), "note-app", &note_app());
    let st = open(d.path());
    crate::projects::reload(&st);
    let side = load_sidebar(&st, &Page::Project("note-app".into()), day(1), today(), false).unwrap();
    assert_eq!(side.month, [(day(5), 3), (day(6), 2), (day(9), 1)]);
    assert_eq!(side.strip, side.month);
    let all = load_sidebar(&st, &Page::Today, day(1), today(), false).unwrap();
    assert_eq!(all.month, [(day(5), 3), (day(6), 2), (day(9), 1), (day(10), 1)], "every note");

    let d = tempfile::tempdir().unwrap();
    for i in 0..5 {
        let fm = "app_context: {app: Terminal, bundle: com.apple.Terminal, window: \"dotfiles\"}\ntags:\n  - cfg\n";
        note_fm(d.path(), &format!("t{i}.md"), &format!("2026-11-0{}T09:00", 5 + i % 2), fm, "titled");
    }
    note_fm(d.path(), "tagged.md", "2026-11-09T09:00", "tags:\n  - cfg\n", "tagged only");
    let st = open(d.path());
    let preview = |tag_on| load_sidebar(&st, &Page::Suggested("dotfiles".into()), day(1), today(), tag_on).unwrap().month;
    assert_eq!(preview(false), [(day(5), 3), (day(6), 2)]);
    assert_eq!(preview(true), [(day(5), 3), (day(6), 2), (day(9), 1)]);
}

/// The spawned loader answers on its own thread, and ends once the app's state is gone: it holds it weakly.
#[test]
fn a_spawned_loader_answers_on_its_own_thread() {
    let d = tempfile::tempdir().unwrap();
    let st = Arc::new(open(d.path()));
    let (tx, rx) = std::sync::mpsc::channel();
    let l = Loader::spawn(st.clone(), |_| {}, move |r| {
        let _ = tx.send((std::thread::current().name().map(str::to_owned), matches!(r, Reply::Page { gen: 1, data: Ok(_), .. })));
    });
    let page = |gen| Request::Page { gen, page: Page::Today, seek: Seek::Newest, today: today(), tag_on: false };
    l.request(page(1));
    // The timeouts only guard against a hang.
    let wait = std::time::Duration::from_secs(60);
    assert_eq!(rx.recv_timeout(wait), Ok((Some("notrino-browse".to_string()), true)));
    drop(st);
    l.request(page(2));
    assert_eq!(rx.recv_timeout(wait), Err(std::sync::mpsc::RecvTimeoutError::Disconnected), "ended, with no reply");
}

/// While the thread is busy, a newer page request replaces one still queued (the stale one never runs), and a preview
/// goes ahead of the queued page loads; the other requests keep their order.
#[test]
fn queued_page_requests_coalesce_and_a_preview_goes_first() {
    use std::sync::{mpsc, Mutex};
    let d = tempfile::tempdir().unwrap();
    let st = Arc::new(open(d.path()));
    let wait = std::time::Duration::from_secs(60);
    let order = Arc::new(Mutex::new(Vec::<String>::new()));
    let (busy_tx, busy) = mpsc::channel::<()>();
    let (go, go_rx) = mpsc::channel::<()>();
    let (done_tx, done) = mpsc::channel::<()>();
    let go_rx = Mutex::new(go_rx);
    let (o1, o2) = (order.clone(), order.clone());
    let l = Loader::spawn(st.clone(), move |p: &Path| o1.lock().unwrap().push(format!("preview {}", p.display())), move |r| {
        let what = match &r {
            Reply::Page { gen, .. } => format!("page {gen}"),
            Reply::Sidebar { gen, .. } => format!("sidebar {gen}"),
            other => format!("{other:?}"),
        };
        o2.lock().unwrap().push(what.clone());
        if what == "page 1" {
            busy_tx.send(()).unwrap();
            go_rx.lock().unwrap().recv().unwrap();
        }
        if what == "page 4" {
            done_tx.send(()).unwrap();
        }
    });
    let page = |gen| Request::Page { gen, page: Page::Today, seek: Seek::Newest, today: today(), tag_on: false };
    l.request(page(1));
    busy.recv_timeout(wait).unwrap();
    l.request(page(2));
    l.request(Request::Sidebar { gen: 7, page: Page::Today, month: day(1), today: today(), tag_on: false });
    l.request(page(3));
    l.request(Request::Preview { path: PathBuf::from("p.png") });
    l.request(page(4));
    go.send(()).unwrap();
    done.recv_timeout(wait).unwrap();
    assert_eq!(*order.lock().unwrap(), ["page 1", "preview p.png", "sidebar 7", "page 4"]);
}

/// A held copy of `note.md` waits for a choice, and `note copy.md` is its duplicate (Finder's, with its id); `log.md`
/// was merged with its Syncthing copy just now. The page carries each with its note's title, the choice whole as the
/// engine has it; the sidebar counts the choice and the duplicate.
#[test]
fn the_conflicts_page_loads_choices_duplicates_and_merges() {
    let d = tempfile::tempdir().unwrap();
    let id = ulid::Ulid::new();
    for f in ["note.md", "note copy.md"] {
        note_fm(d.path(), f, "2026-11-05T09:00", &format!("id: {id}\n"), "Trip notes\nday one\n");
    }
    let log = |body: &str| format!("---\nid: 01JD5Q2Z3N4X6Y7W8V9T0S1R2Q\n---\n{body}");
    // Shared, then each side added a line in its own place: a clean merge.
    let (s, x, y) = (log("Daily log\ntwo\n"), log("Daily log\ntwo\nwalrus\n"), log("Daily log\nkestrel\ntwo\n"));
    file(d.path(), "log.md", x.as_bytes());
    let copy = "log.sync-conflict-20261123-104200-ABCDEFG.md";
    file(d.path(), copy, y.as_bytes());
    let st = open(d.path());
    let key = note_key(Path::new("log.md"), &s);
    st.history.observed(key, Path::new("log.md"), &s, Source::Seen, 1_000).unwrap();
    st.history.wrote(key, Path::new("log.md"), &y, Some(&hex_hash(s.as_bytes())), false, 1_001).unwrap();
    let now = chrono::Local::now().fixed_offset();
    let found = Found { note: "log.md".into(), copy: CopyRef::File(copy.into()), kind: Kind::Definite };
    st.syncer.found(vec![found], now.timestamp_millis());
    st.syncer.hold_body(Path::new("note.md"), "Trip notes\nday two\n", now).unwrap();
    st.syncer.run(now);

    let data = load(&st, Page::Conflicts);
    let c = &data.conflicts;
    let engine = st.syncer.choices();
    assert_eq!(c.choices, [(engine[0].clone(), "Trip notes".to_owned())]);
    assert_eq!(engine[0].note, Path::new("note.md"));
    assert_eq!(c.duplicates, [(PathBuf::from("note copy.md"), PathBuf::from("note.md"), "Trip notes".to_owned())]);
    let merged: Vec<(&Path, bool, &str)> = c.merged.iter().map(|(m, t)| (m.note.as_path(), m.undoable, t.as_str())).collect();
    assert_eq!(merged, [(Path::new("log.md"), true, "Daily log")]);
    assert!(data.notes.is_empty() && data.pinned.is_empty() && data.linked_here.is_empty());
    let side = load_sidebar(&st, &Page::Conflicts, today(), today(), false).unwrap();
    assert_eq!(side.conflicts, 2, "the choice and the duplicate");
}

/// A note's title is its first line; one the index doesn't list, or whose first line is empty, goes by its file's
/// name.
#[test]
fn a_conflict_without_a_listed_title_goes_by_its_file_name() {
    let d = tempfile::tempdir().unwrap();
    note(d.path(), "a/blank.md", "2026-11-05T09:00", "");
    let st = open(d.path());
    std::fs::write(d.path().join("a/unlisted.md"), "---\ncreated: 2026-11-05T09:00:00+01:00\n---\nnew\n").unwrap();
    let now = chrono::Local::now().fixed_offset();
    for n in ["a/blank.md", "a/unlisted.md"] {
        st.syncer.hold_body(Path::new(n), "other\n", now).unwrap();
    }
    st.syncer.run(now);
    let data = load(&st, Page::Conflicts);
    let titles: Vec<&str> = data.conflicts.choices.iter().map(|(_, t)| t.as_str()).collect();
    assert_eq!(titles, ["blank", "unlisted"]);
}

/// Phase 2's stall test (spec §1): a page's reply, with a write held on the index. Its numbers are in
/// `docs/notes/responsiveness.md`.
#[test]
fn stall_index_loader_page() {
    let d = tempfile::tempdir().unwrap();
    note(d.path(), "t1.md", "2026-11-18T09:00", "first today");
    note(d.path(), "t2.md", "2026-11-18T10:00", "second today");
    note(d.path(), "y.md", "2026-11-17T09:00", "yesterday");
    let st = open(d.path());
    let call = || load_page(&st, &Page::Today, &Seek::Newest, today(), false).map(|data| rels(&data.notes));
    let notes = crate::stall::off_thread("index_loader_page", || st.hold_index_write(), call);
    assert_eq!(notes.unwrap(), ["t2.md", "t1.md"]);
}
