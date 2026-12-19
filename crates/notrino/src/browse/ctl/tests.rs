//! `BrowseCtl` tests: a window on the testing backend, and a loader that serves each request at once and holds its reply
//! (`Loader::inline`) until the test hands it to `on_reply` (`Rig::release`), as the event loop would.
use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{mpsc, Arc, Mutex};

use i_slint_backend_testing::{AccessibleRole, ElementHandle};
use notrino_core::index::Seek;
use slint::platform::{Key as K, PointerEventButton, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, Model};

use super::*;
use crate::appstate::AppState;
use crate::browse::model::{Item, RowKind};
use crate::browse::nav::{Anchor, Key, Page};
use crate::browse::sidebar::rail;
use crate::capture::fakes::FakeCapture;
use crate::io_worker::TestHop;
use crate::platform::Permission;
use crate::theme::ToSlint;
use crate::viewer::ViewPicture;
use crate::{BChip, BHeat, BLine, BRow, BRun};

pub(crate) struct Rig {
    pub(crate) st: Arc<AppState>,
    pub(crate) win: BrowseWindow,
    pub(crate) b: Rc<BrowseCtl>,
    /// The loader's replies, oldest first, until `release`.
    held: Rc<RefCell<VecDeque<Reply>>>,
    /// What the window asked the Shell for.
    pub(crate) inputs: Rc<RefCell<Vec<Input>>>,
    /// The pictures the loader was asked to open full size (`Request::Preview`).
    pub(crate) previews: Rc<RefCell<Vec<PathBuf>>>,
    /// The web addresses a block's text sent to the url hook, in order: the rig's hook logs them, so no test reaches
    /// `platform::open_url` (a test may set its own).
    pub(crate) urls: Rc<RefCell<Vec<String>>>,
    /// What the viewer was handed, in order (a note's pictures, and the index of the one chosen), once `with_viewer`
    /// set one.
    pub(crate) viewers: Rc<RefCell<Vec<Viewed>>>,
    /// The window's hop (`set_hop`): a delivery made here (a write landing in place on the inline worker) runs at once;
    /// one from another thread waits for `deliver`.
    pub(crate) hop: Arc<TestHop<Delivery>>,
}

/// One opening of the viewer: a note's pictures, and the index of the one chosen.
pub(crate) type Viewed = (Vec<ViewPicture>, usize);

/// A browse window and its ctl on `st`, connected, the rule files read (as the launch work reads them); nothing shown
/// or asked yet.
pub(crate) fn rig_on(st: Arc<AppState>) -> Rig {
    crate::app::key_tests::backend();
    crate::projects::reload(&st);
    let win = BrowseWindow::new().unwrap();
    let held = Rc::new(RefCell::new(VecDeque::new()));
    let previews = Rc::new(RefCell::new(Vec::new()));
    let (h, p) = (held.clone(), previews.clone());
    let loader = Loader::inline(st.clone(), move |path: &Path| p.borrow_mut().push(path.to_path_buf()), move |r| h.borrow_mut().push_back(r));
    let b = BrowseCtl::new(st.clone(), &win, loader);
    b.connect();
    let inputs = Rc::new(RefCell::new(Vec::new()));
    let i = inputs.clone();
    b.set_input_hook(move |x| i.borrow_mut().push(x));
    let urls = Rc::new(RefCell::new(Vec::new()));
    let u = urls.clone();
    b.set_url_hook(move |url| u.borrow_mut().push(url.to_owned()));
    let me = Rc::downgrade(&b);
    let hop = TestHop::new(move |d: Delivery| {
        if let Some(b) = me.upgrade() {
            d(&b);
        }
    });
    let h = hop.clone();
    b.set_hop(move |d| h.push(d));
    Rig { st, win, b, held, inputs, previews, urls, viewers: Rc::default(), hop }
}

/// `rig_on` the notes `prep` writes in a new folder, indexed, window titles allowed (P24: no test depends on the
/// machine's Screen Recording grant).
fn rig_with(prep: impl FnOnce(&Path)) -> (tempfile::TempDir, Rig) {
    rig_capturing(prep, Arc::new(FakeCapture::granted()))
}

/// `rig_with`, its Screen Recording grant `capturer`'s.
fn rig_capturing(prep: impl FnOnce(&Path), capturer: Arc<dyn crate::platform::ScreenCapture>) -> (tempfile::TempDir, Rig) {
    let d = tempfile::tempdir().unwrap();
    prep(d.path());
    let mut st = AppState::open(notrino_core::Settings { root: d.path().to_path_buf(), ..Default::default() }).unwrap();
    st.capturer = capturer;
    (d, rig_on(Arc::new(st)))
}

fn rig() -> (tempfile::TempDir, Rig) {
    rig_with(|_| {})
}

impl Rig {
    /// The rig with a viewer set (`BrowseCtl::set_viewer`): pictures open there, and it records in `viewers`.
    pub(crate) fn with_viewer(self) -> Self {
        let v = self.viewers.clone();
        self.b.set_viewer(move |pics, i| v.borrow_mut().push((pics, i)));
        self
    }

    /// The pages asked for and not yet answered, in order: each held reply echoes its request.
    pub(crate) fn asked(&self) -> Vec<(Page, Seek)> {
        self.held
            .borrow()
            .iter()
            .filter_map(|r| match r {
                Reply::Page { page, seek, .. } => Some((page.clone(), seek.clone())),
                _ => None,
            })
            .collect()
    }

    /// Lands what the I/O worker was sent, as the event loop would: waits until it ran (`IoWorker::settle`), runs the
    /// deliveries the hop queued meanwhile, here, then the stalled lines due (`service::poll_stalled`).
    pub(crate) fn deliver(&self) {
        self.st.io.settle();
        self.hop.run_queued();
        crate::service::poll_stalled();
    }

    /// Replaces the hop: a delivery made on another thread (a copy-thread landing, a worker's) goes to the channel
    /// returned, held for the test to run as the event loop would; one made here (a write landing in place on the
    /// inline worker) still runs at once through `hop`.
    pub(crate) fn held_hop(&self) -> mpsc::Receiver<Delivery> {
        let (tx, rx) = mpsc::channel::<Delivery>();
        let (tx, hop, here) = (Mutex::new(tx), self.hop.clone(), std::thread::current().id());
        self.b.set_hop(move |d| {
            if std::thread::current().id() == here {
                hop.push(d);
            } else {
                let _ = tx.lock().unwrap().send(d);
            }
        });
        rx
    }

    /// Hands the held replies to `on_reply`, oldest first, and those their requests bring (a page brings its sidebar).
    pub(crate) fn release(&self) {
        loop {
            // Not held while `on_reply` runs: what it asks for is answered into `held` at once.
            let next = self.held.borrow_mut().pop_front();
            let Some(r) = next else { break };
            self.b.on_reply(r);
        }
    }

    /// The first line of each block on the page.
    pub(crate) fn blocks(&self) -> Vec<String> {
        let model = self.b.model();
        model
            .rows()
            .iter()
            .filter(|r| r.kind == RowKind::Block)
            .map(|r| match r.items.first() {
                Some(Item::Line(l)) => l.text.clone(),
                other => format!("{other:?}"),
            })
            .collect()
    }
}

/// Writes the note `rel` in `root`, created at `at` (`2026-11-05T09:00`), tagged `tag`.
fn tagged(root: &Path, rel: &str, at: &str, tag: &str, body: &str) {
    std::fs::write(root.join(rel), format!("---\ncreated: {at}:00+01:00\ntags:\n  - {tag}\n---\n{body}")).unwrap();
}

fn status(r: &Rig) -> (String, bool) {
    (r.win.get_status().to_string(), r.win.get_status_error())
}

fn element(r: &Rig, label: &str) -> ElementHandle {
    ElementHandle::find_by_accessible_label(&r.win, label).next().unwrap_or_else(|| panic!("no element {label:?}"))
}

const STALLED: &str = "Notes folder isn't responding · showing what's already loaded";

#[test]
fn a_fresh_open_lands_on_today_with_no_back() {
    let (_d, r) = rig();
    r.b.opened();
    assert_eq!(r.asked(), [(Page::Today, Seek::Newest)]);
    r.release();
    assert!(!r.win.get_can_back() && !r.win.get_can_forward());
    assert_eq!(r.b.shown_page(), Some(Page::Today));
    r.b.open_page(Page::Tag("work".into()));
    r.release();
    assert!(r.win.get_can_back());
    r.b.closed();
    r.b.opened();
    assert!(!r.win.get_can_back(), "a fresh open starts a new history");
    assert_eq!((r.b.current(), r.asked()), (Page::Today, vec![(Page::Today, Seek::Newest)]));
}

#[test]
fn a_slow_page_shows_the_blocked_line_and_a_late_reply_clears_it() {
    let (_d, r) = heat_rig(|root| tagged(root, "w.md", "2026-11-05T09:00", "work", "the okapi note"));
    r.b.set_clock(Some(0));
    r.b.opened();
    r.release();
    r.b.open_page(Page::Tag("work".into()));
    r.b.tick(1499);
    assert_eq!(status(&r), (String::new(), false));
    r.b.tick(1500);
    assert_eq!(status(&r), (STALLED.to_string(), true));
    assert_eq!(r.b.shown_page(), Some(Page::Today), "the page stays on screen");
    r.release();
    assert_eq!(status(&r), (String::new(), false));
    assert_eq!(r.b.shown_page(), Some(Page::Tag("work".into())));
    assert_eq!(r.blocks(), ["the okapi note"]);
    r.b.tick(9000);
    assert_eq!(status(&r).0, "", "answered: no line");
}

#[test]
fn a_stale_reply_is_dropped() {
    let (_d, r) = rig();
    r.b.opened();
    r.release();
    r.b.open_page(Page::Tag("a".into()));
    r.b.open_page(Page::Tag("b".into()));
    let pages: Vec<Page> = r.asked().into_iter().map(|(p, _)| p).collect();
    assert_eq!(pages, [Page::Tag("a".into()), Page::Tag("b".into())]);
    let first = r.held.borrow_mut().pop_front().unwrap();
    let second = r.held.borrow_mut().pop_front().unwrap();
    r.b.on_reply(second);
    r.b.on_reply(first);
    assert_eq!(r.b.shown_page(), Some(Page::Tag("b".into())));
}

#[test]
fn a_rebuild_shows_progress_not_the_stalled_line() {
    let (_d, r) = heat_rig(|_| {});
    r.b.set_clock(Some(0));
    r.b.opened();
    r.st.index_progress.set(Some((40, 200)));
    let first_row = |r: &Rig| r.b.model().rows().first().map(|x| (x.kind, x.title.clone()));
    r.b.tick(1500);
    assert_eq!(status(&r).0, "", "the loader may be waiting for the index lock");
    assert_eq!(first_row(&r), Some((RowKind::Progress, "Indexing notes · 40 of 200".into())));
    r.st.index_progress.set(Some((80, 200)));
    r.b.tick(1750);
    assert_eq!(first_row(&r), Some((RowKind::Progress, "Indexing notes · 80 of 200".into())));
    assert_eq!(r.asked().len(), 1);
    r.st.index_progress.set(None);
    r.b.tick(2000);
    assert_eq!(r.asked().len(), 2, "one more page request");
    r.release();
    assert!(r.b.model().rows().iter().all(|x| x.kind != RowKind::Progress), "the row is gone when it answers");
    assert_eq!(status(&r).0, "");
    r.b.tick(2250);
    assert_eq!(r.asked().len(), 0, "once");
}

/// A page loaded during a rebuild that ended before any tick saw it: the next tick asks for the page again, once, and
/// its answer takes the Progress row down.
#[test]
fn a_page_loaded_during_a_rebuild_no_tick_saw_loses_its_progress_row() {
    let (_d, r) = heat_rig(|_| {});
    r.b.set_clock(Some(0));
    r.st.index_progress.set(Some((40, 200)));
    r.b.opened();
    r.st.index_progress.set(None);
    r.release();
    let progress = |r: &Rig| r.b.model().rows().iter().any(|x| x.kind == RowKind::Progress);
    assert!(progress(&r), "loaded while the index was rebuilt");
    r.b.tick(250);
    assert_eq!(r.asked(), [(Page::Today, Seek::Newest)]);
    r.b.tick(500);
    assert_eq!(r.asked().len(), 1, "once");
    r.release();
    assert!(!progress(&r));
    r.b.tick(750);
    assert!(r.asked().is_empty());
}

/// A reload in the background (the notes changed) while a page is late keeps the stalled line, timed from the request
/// the user made: no flicker. The reply takes it down.
#[test]
fn a_background_reload_keeps_the_stalled_line() {
    let (_d, r) = heat_rig(|_| {});
    r.b.set_clock(Some(0));
    r.b.opened();
    r.release();
    r.b.open_page(Page::Tag("work".into()));
    r.b.set_clock(Some(1000));
    r.b.notes_changed();
    r.b.tick(1500);
    assert_eq!(status(&r), (STALLED.to_string(), true), "timed from the user's request");
    r.b.set_clock(Some(1600));
    r.b.notes_changed();
    assert_eq!(status(&r), (STALLED.to_string(), true), "kept through the reload");
    r.b.tick(1750);
    assert_eq!(status(&r).0, STALLED);
    r.release();
    assert_eq!(status(&r), (String::new(), false));
    assert_eq!(r.b.shown_page(), Some(Page::Tag("work".into())));
}

/// A page that fails to load keeps the page on screen and says so in the status line, until the next page.
#[test]
fn a_page_error_shows_its_line_until_the_next_page() {
    let (_d, r) = rig();
    r.b.opened();
    r.release();
    r.b.open_page(Page::Tag("x".into()));
    let gen = match r.held.borrow_mut().pop_front() {
        Some(Reply::Page { gen, .. }) => gen,
        other => panic!("{other:?}"),
    };
    let e = crate::error::AppError::new(crate::error::Op::BrowsePage, crate::error::Cause::Other);
    r.b.on_reply(Reply::Page { gen, page: Page::Tag("x".into()), seek: Seek::Newest, data: Err(e) });
    assert_eq!(status(&r), ("This page couldn't be loaded · try again in a moment".to_string(), true));
    assert_eq!(r.b.shown_page(), Some(Page::Today));
    r.b.open_page(Page::Tag("y".into()));
    assert_eq!(status(&r).0, "", "the next action clears it");
}

/// Outside changes reload the page on show, as the same page (`PageModel::refresh`); a closed window asks nothing.
#[test]
fn notes_changed_reloads_the_shown_page_only_while_open() {
    let (d, r) = rig();
    r.b.opened();
    r.release();
    r.b.open_page(Page::Tag("work".into()));
    r.release();
    assert!(r.blocks().is_empty());
    tagged(d.path(), "w.md", "2026-11-05T09:00", "work", "new here");
    crate::service::index_saved(&r.st, Path::new("w.md"));
    r.b.notes_changed();
    assert_eq!(r.asked(), [(Page::Tag("work".into()), Seek::Newest)]);
    r.release();
    assert_eq!(r.blocks(), ["new here"]);
    r.b.closed();
    r.b.notes_changed();
    assert!(r.asked().is_empty());
}

/// A fresh open takes its density from the state file: rows when it says so (dense rows), else blocks.
#[test]
fn a_fresh_open_takes_its_density_from_the_state_file() {
    let d = tempfile::tempdir().unwrap();
    tagged(d.path(), "w.md", "2026-11-05T09:00", "work", "a note");
    let state = tempfile::tempdir().unwrap();
    let path = state.path().join("state-notrino.toml");
    let mut st = AppState::open(notrino_core::Settings { root: d.path().to_path_buf(), ..Default::default() }).unwrap();
    st.state_path = Some(path.clone());
    let r = rig_on(Arc::new(st));
    let kinds = |r: &Rig| {
        r.b.closed();
        r.b.opened();
        r.b.open_page(Page::Tag("work".into()));
        r.release();
        r.b.model().rows().iter().map(|x| x.kind).filter(|k| matches!(k, RowKind::Block | RowKind::Dense)).collect::<Vec<_>>()
    };
    assert_eq!(kinds(&r), [RowKind::Block], "no state yet: blocks");
    crate::statefile::update(&path, |s| s.browse = Some(crate::statefile::BrowseState { rows: true, ..Default::default() })).unwrap();
    assert_eq!(kinds(&r), [RowKind::Dense]);
}

/// Every key the window knows, by the code `BrowseWindow` sends for it.
#[test]
fn key_codes_map_to_the_browse_keys() {
    let table: [(i32, bool, bool, Option<Key>); 31] = [
        (0, false, false, Some(Key::Up)),
        (0, true, false, Some(Key::CmdUp)),
        (1, false, false, Some(Key::Down)),
        (1, true, false, Some(Key::CmdDown)),
        (2, false, false, Some(Key::Enter)),
        (3, false, false, Some(Key::Esc)),
        (4, false, false, Some(Key::Space)),
        (5, false, false, Some(Key::Left)),
        (6, false, false, Some(Key::Right)),
        (7, true, false, Some(Key::CmdK)),
        (8, true, false, Some(Key::CmdF)),
        (9, true, false, Some(Key::CmdG)),
        (9, true, true, Some(Key::CmdShiftG)),
        (10, true, false, Some(Key::CmdBracketLeft)),
        (11, true, false, Some(Key::CmdBracketRight)),
        (12, true, false, Some(Key::CmdW)),
        (13, true, false, Some(Key::CmdQ)),
        (14, true, false, Some(Key::CmdN)),
        (2, true, false, Some(Key::CmdEnter)),
        (15, true, false, Some(Key::CmdZ)),
        (15, true, true, Some(Key::CmdShiftZ)),
        (16, false, false, Some(Key::Tab)),
        (17, true, false, Some(Key::CtrlY)),
        (17, false, false, None),
        // Letters are typing without ⌘; a shifted arrow, ⇧Tab and ⌘Space mean nothing yet.
        (7, false, false, None),
        (12, false, true, None),
        (15, false, false, None),
        (0, false, true, None),
        (16, false, true, None),
        (4, true, false, None),
        (-1, true, false, None),
    ];
    for (code, cmd, shift, want) in table {
        assert_eq!(key_of(code, cmd, shift), want, "code {code}, cmd {cmd}, shift {shift}");
    }
}

/// What the window sends for each key: its code (as `key_of` reads it), ⌘ and ⇧.
#[test]
fn the_window_sends_each_key_by_its_code() {
    let (_d, r) = rig();
    let seen = Rc::new(RefCell::new(Vec::new()));
    let s = seen.clone();
    r.win.on_key(move |code, cmd, shift| {
        s.borrow_mut().push((code, cmd, shift));
        false
    });
    r.win.show().unwrap();
    r.win.invoke_focus_root();
    let press = |mods: &[K], key: slint::SharedString| crate::app::key_tests::chord(r.win.window(), mods, key);
    for (key, code) in [(K::UpArrow, 0), (K::DownArrow, 1), (K::Return, 2), (K::Escape, 3), (K::Space, 4), (K::LeftArrow, 5), (K::RightArrow, 6)] {
        press(&[], key.into());
        assert_eq!(seen.borrow_mut().pop(), Some((code, false, false)), "{key:?}");
    }
    for (text, code) in [("k", 7), ("f", 8), ("g", 9), ("[", 10), ("]", 11), ("w", 12), ("q", 13), ("n", 14)] {
        press(&[K::Control], text.into());
        assert_eq!(seen.borrow_mut().pop(), Some((code, true, false)), "⌘{text}");
    }
    press(&[K::Control, K::Shift], "G".into());
    assert_eq!(seen.borrow_mut().pop(), Some((9, true, true)), "⇧⌘G");
    press(&[K::Control], "z".into());
    assert_eq!(seen.borrow_mut().pop(), Some((15, true, false)), "⌘Z");
    press(&[K::Control, K::Shift], "Z".into());
    assert_eq!(seen.borrow_mut().pop(), Some((15, true, true)), "⇧⌘Z");
    press(&[K::Control], K::Return.into());
    assert_eq!(seen.borrow_mut().pop(), Some((2, true, false)), "⌘↩");
    press(&[], K::Tab.into());
    assert_eq!(seen.borrow_mut().pop(), Some((16, false, false)), "Tab");
    // Ctrl+Y redoes off macOS, as in the panel; on macOS ⌘Y is no key here.
    press(&[K::Control], "y".into());
    let ctrl_y = if cfg!(target_os = "macos") { None } else { Some((17, true, false)) };
    assert_eq!(seen.borrow_mut().pop(), ctrl_y, "Ctrl+Y");
    seen.borrow_mut().clear();
    press(&[K::Control], "a".into());
    assert!(seen.borrow().is_empty(), "a key it doesn't know isn't sent");
}

/// ⌘W hides the window, ⌘Q quits and ⌘N asks for the capture panel, through the Shell; Esc never hides it; ⌘[ and ⌘]
/// go back and forward. The close button hides it too.
#[test]
fn the_keys_reach_the_shell_and_esc_never_hides_the_window() {
    let (_d, r) = rig();
    r.win.show().unwrap();
    r.b.opened();
    r.release();
    r.win.invoke_focus_root();
    let press = |mods: &[K], key: &str| crate::app::key_tests::chord(r.win.window(), mods, key);
    crate::app::key_tests::chord(r.win.window(), &[], K::Escape);
    assert!(r.inputs.borrow().is_empty(), "Esc does nothing here");
    for k in ["w", "q", "n"] {
        press(&[K::Control], k);
    }
    assert_eq!(*r.inputs.borrow(), [Input::BrowseClosed, Input::Quit, Input::TrayNewNote]);
    r.win.window().dispatch_event(WindowEvent::CloseRequested);
    assert_eq!(r.inputs.borrow().last(), Some(&Input::BrowseClosed), "the title bar's close button");
    r.b.open_page(Page::Tag("t".into()));
    r.release();
    press(&[K::Control], "[");
    assert_eq!(r.b.current(), Page::Today);
    assert!(r.win.get_can_forward());
    press(&[K::Control], "]");
    assert_eq!(r.b.current(), Page::Tag("t".into()));
}

/// The toolbar: Back and Forward follow the history, New note asks for the capture panel, and the jump box and the
/// density toggle are there.
#[test]
fn the_toolbar_goes_back_and_forward_and_asks_for_a_new_note() {
    let (_d, r) = rig();
    r.win.show().unwrap();
    r.b.opened();
    r.b.open_page(Page::Tag("t".into()));
    r.release();
    element(&r, "Back").invoke_accessible_default_action();
    assert_eq!(r.b.current(), Page::Today);
    assert_eq!(r.asked(), [(Page::Today, Seek::Newest)]);
    r.release();
    assert!(!r.win.get_can_back() && r.win.get_can_forward());
    element(&r, "Forward").invoke_accessible_default_action();
    assert_eq!(r.b.current(), Page::Tag("t".into()));
    element(&r, "New note").invoke_accessible_default_action();
    assert_eq!(*r.inputs.borrow(), [Input::TrayNewNote]);
    for label in ["Search or jump to a page", "Blocks", "Rows"] {
        element(&r, label);
    }
}

/// The colors go on the window only when they changed; the frame is dressed every time (showing a window resets every
/// window's frame).
#[test]
fn the_theme_is_applied_again_only_when_it_changes() {
    use crate::theme::palette::{by_id, Mode};
    use crate::theme::tokens::tokens;
    let (_d, r) = rig();
    let g = by_id("graphite").unwrap();
    let chrome = |k: &crate::theme::tokens::Tokens| crate::window::Chrome { dark: k.dark(), background: k.head_bg };
    let light = tokens(&g.light, Mode::Light);
    r.b.apply_theme(&light, chrome(&light));
    let th = r.win.global::<crate::Theme>();
    let marked = slint::Color::from_rgb_u8(1, 2, 3);
    th.set_fg(marked);
    r.b.apply_theme(&light, chrome(&light));
    assert_eq!(th.get_fg(), marked, "the same colors: nothing applied again");
    let dark = tokens(&g.dark, Mode::Dark);
    r.b.apply_theme(&dark, chrome(&dark));
    assert_eq!(th.get_fg(), dark.fg.to_slint());
}

/// The window wears the colors it is given (the panel's, opaque, in the app).
#[test]
fn apply_theme_puts_the_colors_on_the_window() {
    use crate::theme::palette::{by_id, Mode};
    use crate::theme::tokens::tokens;
    let (_d, r) = rig();
    let k = tokens(&by_id("graphite").unwrap().light, Mode::Light);
    r.b.apply_theme(&k, crate::window::Chrome { dark: k.dark(), background: k.head_bg });
    let th = r.win.global::<crate::Theme>();
    assert_eq!((th.get_head_bg(), th.get_fg()), (k.head_bg.to_slint(), k.fg.to_slint()));
}

/// A delivery a worker hands to the hop runs on the ctl, where the hop takes it (the event loop in the app; here the
/// test, which blocks for it).
#[test]
fn a_delivery_through_the_hop_runs_on_the_ctl() {
    let (_d, r) = rig();
    r.b.opened();
    let (tx, rx) = mpsc::channel::<Delivery>();
    let tx = Mutex::new(tx);
    r.b.set_hop(move |d| {
        let _ = tx.lock().unwrap().send(d);
    });
    let hop = r.b.hop();
    std::thread::spawn(move || hop(Box::new(|b: &BrowseCtl| b.open_page(Page::Tag("x".into()))))).join().unwrap();
    let d = rx.recv().unwrap();
    d(&r.b);
    assert_eq!(r.b.current(), Page::Tag("x".into()));
}

// ---- the sidebar and the heat map

/// Nov `day`, 2026.
fn nov(day: u32) -> chrono::NaiveDate {
    chrono::NaiveDate::from_ymd_opt(2026, 11, day).unwrap()
}

/// The day the heat map's tests take for today: Wednesday, Nov 18, 2026.
const TODAY: u32 = 18;

/// `rig_with`, on a clock whose day is Nov 18, 2026.
fn heat_rig(prep: impl FnOnce(&Path)) -> (tempfile::TempDir, Rig) {
    let (d, r) = rig_with(prep);
    r.b.set_today(Some(nov(TODAY)));
    (d, r)
}

/// Writes the note `rel` in `root`, created at `at`, with `fm` in its front matter.
fn note_fm(root: &Path, rel: &str, at: &str, fm: &str, body: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, format!("---\ncreated: {at}:00+01:00\n{fm}---\n{body}")).unwrap();
}

/// Writes `n` notes captured from Terminal with `name` as the window's title, on Nov 5 and 6.
fn titled(root: &Path, name: &str, n: usize) {
    for i in 0..n {
        let fm = format!("app_context: {{app: Terminal, bundle: com.apple.Terminal, window: \"{name}\"}}\n");
        note_fm(root, &format!("{name}-{i}.md"), &format!("2026-11-0{}T09:00", 5 + i % 2), &fm, &format!("{name} {i}"));
    }
}

/// Writes the untagged note `rel` in `root`, created at `at`.
fn plain(root: &Path, rel: &str, at: &str, body: &str) {
    note_fm(root, rel, at, "", body);
}

/// The index of the month cell that shows day `n`.
fn cell(r: &Rig, n: u32) -> i32 {
    let cells = r.win.get_month_cells();
    let i = (0..cells.row_count()).find(|&i| cells.row_data(i).unwrap().day == n.to_string());
    i.unwrap_or_else(|| panic!("no cell for day {n}")) as i32
}

fn heat(r: &Rig, n: u32) -> BHeat {
    r.win.get_month_cells().row_data(cell(r, n) as usize).unwrap()
}

fn header(r: &Rig) -> String {
    r.win.get_month_label().to_string()
}

/// The sidebar's rows: kind, label (read whole: a suggestion's name and the rest), count and whether it is the page on
/// show.
fn side(r: &Rig) -> Vec<(i32, String, String, bool)> {
    r.win.get_side_rows().iter().map(|x| (x.kind, format!("{}{}", x.label, x.tail), x.count.to_string(), x.current)).collect()
}

/// The heat map counts the page's notes on a Tag page, and every note on Today (spec §6).
#[test]
fn the_heat_map_counts_the_page_on_a_tag_page_and_everything_on_today() {
    let (_d, r) = heat_rig(|root| {
        tagged(root, "a.md", "2026-11-05T09:00", "work", "one");
        tagged(root, "b.md", "2026-11-05T10:00", "work", "two");
        plain(root, "c.md", "2026-11-05T11:00", "three");
    });
    r.b.opened();
    r.release();
    r.win.invoke_day_hovered(cell(&r, 5));
    assert_eq!(header(&r), "Nov 5 · 3 notes");
    r.b.open_page(Page::Tag("work".into()));
    r.release();
    r.win.invoke_day_hovered(cell(&r, 5));
    assert_eq!(header(&r), "Nov 5 · 2 notes");
    assert!(heat(&r, 5).level > 0 && heat(&r, 6).level == 0);
}

#[test]
fn hovering_a_day_puts_its_count_in_the_month_header() {
    let (_d, r) = heat_rig(|root| {
        for (i, at) in ["09:00", "10:00", "11:00"].into_iter().enumerate() {
            plain(root, &format!("n{i}.md"), &format!("2026-11-05T{at}"), "x");
        }
    });
    r.b.opened();
    r.release();
    assert_eq!(header(&r), "November 2026");
    r.win.invoke_day_hovered(cell(&r, 5));
    assert_eq!(header(&r), "Nov 5 · 3 notes");
    r.win.invoke_day_hovered(cell(&r, 6));
    assert_eq!(header(&r), "Nov 6 · no notes");
    r.win.invoke_day_hovered(-1);
    assert_eq!(header(&r), "November 2026");
}

/// A day on a Tag page is a date jump within it (`Seek::From`), not a history entry; the outline follows the day of
/// the block on top.
#[test]
fn clicking_a_day_on_a_tag_page_jumps_within_it() {
    let (_d, r) = heat_rig(|root| {
        tagged(root, "a.md", "2026-11-12T09:00", "work", "late");
        tagged(root, "b.md", "2026-11-05T09:00", "work", "early");
    });
    r.b.opened();
    r.release();
    r.b.open_page(Page::Tag("work".into()));
    r.release();
    assert!(heat(&r, 12).in_view && !heat(&r, 5).in_view);
    r.win.invoke_day_clicked(cell(&r, 6));
    assert_eq!(r.asked(), [(Page::Tag("work".into()), Seek::From(nov(6)))]);
    r.release();
    assert_eq!(r.blocks(), ["early"]);
    assert!(heat(&r, 5).in_view && !heat(&r, 12).in_view, "the outline follows the block on top");
    assert_eq!(r.b.current(), Page::Tag("work".into()));
    assert!(!r.win.get_can_forward());
    r.win.invoke_back();
    assert_eq!(r.b.current(), Page::Today);
    assert!(!r.win.get_can_back(), "the jump was no history entry");
}

#[test]
fn clicking_a_day_on_today_opens_that_day_page() {
    let (_d, r) = heat_rig(|root| plain(root, "a.md", "2026-11-05T09:00", "x"));
    r.b.opened();
    r.release();
    r.win.invoke_day_clicked(cell(&r, 5));
    assert_eq!(r.asked(), [(Page::Day(nov(5)), Seek::Newest)]);
    r.release();
    assert_eq!(r.b.current(), Page::Day(nov(5)));
    assert!(r.win.get_can_back());
    // On a Day page too; today's own day is Today.
    r.win.invoke_day_clicked(cell(&r, TODAY));
    assert_eq!(r.b.current(), Page::Today);
    r.release();
    // A search page loads once, in rank order: a day opens its Day page (P9).
    r.b.open_page(Page::Search("x".into()));
    r.release();
    r.win.invoke_day_clicked(cell(&r, 5));
    assert_eq!(r.b.current(), Page::Day(nov(5)));
}

#[test]
fn a_future_day_ignores_clicks() {
    let (_d, r) = heat_rig(|root| plain(root, "a.md", "2026-11-25T09:00", "a date typed wrong"));
    r.b.opened();
    r.release();
    let i = cell(&r, 25);
    assert!(heat(&r, 25).inert && heat(&r, 25).level == 0);
    r.win.invoke_day_clicked(i);
    // Nov 2026 starts on a Sunday: the last cells are December's, outside the month.
    r.win.invoke_day_clicked(41);
    assert!(r.asked().is_empty());
    assert_eq!((r.b.current(), r.win.get_can_back()), (Page::Today, false));
    r.win.invoke_day_hovered(i);
    assert_eq!(header(&r), "November 2026", "nor hovers");
}

/// ‹ and › change the month the heat map shows (and its counts), never the history; a late answer for a month left
/// behind is dropped.
#[test]
fn stepping_the_month_is_not_a_history_entry() {
    let (_d, r) = heat_rig(|root| {
        tagged(root, "a.md", "2026-11-05T09:00", "work", "nov");
        tagged(root, "b.md", "2026-10-20T09:00", "work", "oct");
        tagged(root, "c.md", "2026-09-14T09:00", "work", "sep");
    });
    r.b.opened();
    r.release();
    r.b.open_page(Page::Tag("work".into()));
    r.release();
    r.win.invoke_month_step(-1);
    assert_eq!(header(&r), "October 2026");
    assert!(r.asked().is_empty(), "no page asked for");
    r.release();
    // Oct 1, 2026 is a Thursday.
    assert_eq!(r.win.get_month_cells().row_data(4).unwrap().day, "1");
    r.win.invoke_day_hovered(cell(&r, 20));
    assert_eq!(header(&r), "Oct 20 · 1 note");
    r.win.invoke_month_step(-1);
    r.win.invoke_month_step(1);
    let sep = r.held.borrow_mut().pop_front().unwrap();
    let oct = r.held.borrow_mut().pop_front().unwrap();
    r.b.on_reply(oct);
    r.b.on_reply(sep);
    r.win.invoke_day_hovered(cell(&r, 20));
    assert_eq!(header(&r), "Oct 20 · 1 note", "September's late answer is dropped");
    r.win.invoke_back();
    assert_eq!(r.b.current(), Page::Today);
    assert!(!r.win.get_can_back());
}

/// A page that arrives brings the heat map to its month; the month's title opens the Day page of the day in view, or
/// Today when there is none.
#[test]
fn a_new_page_brings_its_month_and_the_title_opens_the_day_in_view() {
    let (_d, r) = heat_rig(|root| tagged(root, "a.md", "2026-10-20T09:00", "work", "x"));
    r.b.opened();
    r.release();
    assert_eq!(header(&r), "November 2026");
    r.win.invoke_month_title_clicked();
    assert_eq!((r.b.current(), r.win.get_can_back()), (Page::Today, false), "nothing in view: today");
    r.release();
    r.b.open_page(Page::Tag("work".into()));
    r.release();
    assert_eq!(header(&r), "October 2026");
    assert!(heat(&r, 20).in_view);
    r.win.invoke_month_title_clicked();
    assert_eq!(r.b.current(), Page::Day(chrono::NaiveDate::from_ymd_opt(2026, 10, 20).unwrap()));
}

/// P29: the heat map is one tab stop (after the jump box's); with the focus on it the arrows move a cursor day (named in
/// the header, as a hovered day is) and Enter acts as a click on it. Leaving it is a hover leaving.
#[test]
fn the_heat_maps_cursor_moves_with_the_arrows_and_enter_clicks_it() {
    let (_d, r) = heat_rig(|root| plain(root, "a.md", "2026-11-10T09:00", "x"));
    r.win.show().unwrap();
    r.b.opened();
    r.release();
    r.win.invoke_focus_root();
    let press = |k: K| crate::app::key_tests::chord(r.win.window(), &[], k);
    press(K::Tab);
    assert!(r.win.get_jump_open() && !r.win.get_heat_focused(), "the toolbar's jump box first");
    press(K::Tab);
    assert!(r.win.get_heat_focused(), "one tab stop");
    assert!(heat(&r, TODAY).cursor, "the cursor starts on today");
    press(K::RightArrow);
    assert!(heat(&r, TODAY).cursor, "never into the future");
    press(K::UpArrow);
    assert!(heat(&r, 11).cursor && !heat(&r, TODAY).cursor);
    press(K::LeftArrow);
    assert!(heat(&r, 10).cursor);
    assert_eq!(header(&r), "Nov 10 · 1 note");
    assert!(r.asked().is_empty(), "the arrows don't move the page");
    press(K::Return);
    assert_eq!(r.b.current(), Page::Day(nov(10)));
    r.release();
    // Across the month's edge the month follows, still no history entry.
    press(K::UpArrow);
    press(K::UpArrow);
    assert_eq!(header(&r), "Oct 27 · no notes");
    assert!(heat(&r, 27).cursor);
    assert_eq!(r.b.current(), Page::Day(nov(10)));
    press(K::Tab);
    assert!(!r.win.get_heat_focused());
    assert_eq!(header(&r), "October 2026", "the focus leaving is a hover leaving");
}

/// The pointer over a cell names its day in the header; leaving names the month; a click acts on that day.
#[test]
fn the_pointer_names_the_day_under_it_and_clicks_it() {
    let (_d, r) = heat_rig(|root| plain(root, "a.md", "2026-11-05T09:00", "x"));
    r.win.show().unwrap();
    r.b.opened();
    r.release();
    let grid = ElementHandle::find_by_element_id(&r.win, "BrowseSidebar::grid").next().expect("the grid");
    let (p, s) = (grid.absolute_position(), grid.size());
    let pitch = s.width / 7.0;
    assert_eq!(s.height, pitch * 6.0, "six weeks of seven");
    let i = cell(&r, 5) as usize;
    let at = LogicalPosition::new(p.x + (i % 7) as f32 * pitch + pitch / 2.0, p.y + (i / 7) as f32 * pitch + pitch / 2.0);
    let w = r.win.window();
    w.dispatch_event(WindowEvent::PointerMoved { position: at });
    assert_eq!(header(&r), "Nov 5 · 1 note");
    w.dispatch_event(WindowEvent::PointerExited);
    assert_eq!(header(&r), "November 2026");
    w.dispatch_event(WindowEvent::PointerMoved { position: at });
    w.dispatch_event(WindowEvent::PointerPressed { position: at, button: PointerEventButton::Left });
    w.dispatch_event(WindowEvent::PointerReleased { position: at, button: PointerEventButton::Left });
    assert_eq!(r.b.current(), Page::Day(nov(5)));
}

/// The rows open their pages and mark the one on show; "Show all" lists every tag.
#[test]
fn the_sidebar_rows_open_their_pages_and_show_all_lists_every_tag() {
    let (_d, r) = heat_rig(|root| {
        for i in 0..10 {
            tagged(root, &format!("t{i}.md"), "2026-11-05T09:00", &format!("tag{i}"), "x");
        }
    });
    r.b.opened();
    r.release();
    let rows = side(&r);
    assert_eq!(rows.len(), 1 + 1 + 8 + 1);
    assert_eq!(rows[0], (0, "Today".into(), String::new(), true));
    assert_eq!(rows[2], (2, "#tag0".into(), "1".into(), false));
    r.win.invoke_side_clicked(2);
    assert_eq!(r.b.current(), Page::Tag("tag0".into()));
    r.release();
    assert!(side(&r)[2].3 && !side(&r)[0].3, "the page on show is marked");
    r.win.invoke_side_clicked(1);
    assert_eq!(r.b.current(), Page::Tag("tag0".into()), "a head does nothing");
    r.win.invoke_side_clicked(10);
    assert_eq!(side(&r).len(), 1 + 1 + 10, "every tag");
    r.win.invoke_side_clicked(0);
    assert_eq!(r.b.current(), Page::Today);
}

/// The rail (P28): Today, Calendar, Projects, Tags, Apps and the toggle. Today goes there and keeps the rail; the others
/// expand the sidebar, scrolled to their section.
#[test]
fn the_rails_buttons_go_to_today_or_expand_to_their_section() {
    let (_d, r) = heat_rig(|root| {
        for i in 0..10 {
            tagged(root, &format!("t{i}.md"), "2026-11-05T09:00", &format!("tag{i}"), "x");
            note_fm(root, &format!("a{i}.md"), "2026-11-06T09:00", &format!("app_context: {{app: App{i}, bundle: com.example.a{i}}}\n"), "y");
        }
    });
    r.win.window().set_size(slint::LogicalSize::new(1040.0, 480.0));
    r.win.show().unwrap();
    r.b.opened();
    r.release();
    r.win.invoke_rail_toggled();
    assert!(r.win.get_rail());
    let button = |label: &str| {
        ElementHandle::find_by_accessible_label(&r.win, label).find(|e| e.accessible_role() == Some(AccessibleRole::Button))
    };
    for label in ["Today", "Calendar", "Projects", "Tags", "Apps", "Expand sidebar"] {
        assert!(button(label).is_some(), "{label}");
    }
    assert!(button("Collapse sidebar").is_none(), "the full sidebar is hidden");
    let click = |label: &str| button(label).unwrap_or_else(|| panic!("{label}")).invoke_accessible_default_action();
    r.b.open_page(Page::Tag("tag0".into()));
    r.release();
    click("Today");
    assert_eq!(r.b.current(), Page::Today);
    assert!(r.win.get_rail(), "Today keeps the rail");
    r.release();
    click("Calendar");
    assert!(!r.win.get_rail());
    click("Collapse sidebar");
    assert!(r.win.get_rail());
    click("Apps");
    assert!(!r.win.get_rail());
    // A head's name sits at the foot of its row: the first row of the list holds it (one scrolled out is not there).
    let top = ElementHandle::find_by_element_id(&r.win, "BrowseSidebar::list").next().expect("the sections' list").absolute_position().y;
    let in_first_row = |label: &str| {
        let e = ElementHandle::find_by_accessible_label(&r.win, label).find(|e| e.accessible_role() == Some(AccessibleRole::Text));
        e.is_some_and(|e| (top..top + 28.0).contains(&e.absolute_position().y))
    };
    assert!(in_first_row("Apps") && !in_first_row("Tags"), "scrolled to Apps");
    click("Collapse sidebar");
    click("Tags");
    assert!(in_first_row("Tags") && !in_first_row("Apps"), "scrolled to Tags");
    click("Collapse sidebar");
    click("Expand sidebar");
    assert!(!r.win.get_rail());
}

/// P23: the rail's Projects button expands the sidebar scrolled to Projects, whichever row comes first in it; the note
/// that wraps over several lines (no Screen Recording) leaves the sections under it where the rail scrolls them.
#[test]
fn the_projects_rail_button_scrolls_to_its_section() {
    let cap = Arc::new(FakeCapture::granted());
    let (_d, r) = rig_capturing(
        |root| {
            for i in 0..10 {
                tagged(root, &format!("t{i}.md"), "2026-11-05T09:00", &format!("tag{i}"), "x");
                note_fm(root, &format!("a{i}.md"), "2026-11-06T09:00", &format!("app_context: {{app: App{i}, bundle: com.example.a{i}}}\n"), "y");
            }
            titled(root, "dotfiles", 5);
        },
        cap.clone(),
    );
    r.b.set_today(Some(nov(TODAY)));
    r.win.window().set_size(slint::LogicalSize::new(1040.0, 480.0));
    r.win.show().unwrap();
    r.b.opened();
    r.release();
    let button = |label: &str| {
        let b = ElementHandle::find_by_accessible_label(&r.win, label).find(|e| e.accessible_role() == Some(AccessibleRole::Button));
        b.unwrap_or_else(|| panic!("{label}"))
    };
    let top = ElementHandle::find_by_element_id(&r.win, "BrowseSidebar::list").next().expect("the sections' list").absolute_position().y;
    // A head's name, where it is drawn (at the foot of its row).
    let head_y = |label: &str| {
        let e = ElementHandle::find_by_accessible_label(&r.win, label).find(|e| e.accessible_role() == Some(AccessibleRole::Text));
        e.map(|e| e.absolute_position().y)
    };
    let in_first_row = |label: &str| head_y(label).is_some_and(|y| (top..top + 28.0).contains(&y));
    let go = |section: &str| {
        button("Collapse sidebar").invoke_accessible_default_action();
        button(section).invoke_accessible_default_action();
        assert!(!r.win.get_rail(), "{section} expands the sidebar");
    };
    assert_eq!(side(&r)[1..3].iter().map(|x| x.0).collect::<Vec<_>>(), [1, 7], "Projects, then the suggestion");
    go("Apps");
    assert!(in_first_row("Apps") && !in_first_row("Projects"));
    go("Projects");
    assert!(in_first_row("Projects") && !in_first_row("Apps"), "scrolled to Projects");
    go("Tags");
    let tags_at = head_y("Tags");
    assert!(in_first_row("Tags") && !in_first_row("Projects"));
    // Without Screen Recording the section is the note alone, taller than a row: Tags is scrolled to all the same.
    *cap.perm.lock().unwrap() = Permission::Denied;
    r.b.open_page(Page::Tag("tag0".into()));
    r.release();
    assert_eq!(side(&r)[1..3].iter().map(|x| x.0).collect::<Vec<_>>(), [1, 8], "Projects, then the note");
    let why = "Projects need window titles · allow Screen Recording in System Settings";
    assert!(button(why).size().height > 28.0, "the note wraps");
    go("Apps");
    go("Tags");
    assert_eq!(head_y("Tags"), tags_at, "scrolled past the note by its height");
    go("Projects");
    assert!(in_first_row("Projects") && !in_first_row("Tags"), "scrolled to Projects");
}

/// A suggestion opens its preview, a history entry (an empty page until it has a query); without Screen Recording the
/// section's note opens the setting, and nothing else.
#[test]
fn a_suggestion_row_opens_its_preview_and_the_permission_row_opens_settings() {
    let cap = Arc::new(FakeCapture::granted());
    let (_d, r) = rig_capturing(|root| titled(root, "dotfiles", 5), cap.clone());
    r.b.set_today(Some(nov(TODAY)));
    let opened = Rc::new(std::cell::Cell::new(0));
    let o = opened.clone();
    r.b.set_permission_hook(move || o.set(o.get() + 1));
    r.b.opened();
    r.release();
    let rows = side(&r);
    let suggestion = (7, "dotfiles · suggested · 5 notes".into(), String::new(), false);
    assert_eq!(rows[1..4], [(1, "Projects".into(), String::new(), false), suggestion, (1, "Tags".into(), String::new(), false)]);
    r.win.invoke_side_clicked(2);
    assert_eq!(r.b.current(), Page::Suggested("dotfiles".into()));
    assert_eq!(r.asked(), [(Page::Suggested("dotfiles".into()), Seek::Newest)]);
    r.release();
    assert!(r.win.get_can_back());
    assert!(side(&r)[2].3, "the suggestion is the page on show");
    assert_eq!(opened.get(), 0);

    *cap.perm.lock().unwrap() = Permission::Denied;
    r.win.invoke_back();
    r.release();
    let why = "Projects need window titles · allow Screen Recording in System Settings";
    let note = (8, why.into(), String::new(), false);
    assert_eq!(side(&r)[1..4], [(1, "Projects".into(), String::new(), false), note, (1, "Tags".into(), String::new(), false)]);
    r.win.invoke_side_clicked(2);
    assert_eq!(opened.get(), 1, "the setting opens");
    assert_eq!((r.b.current(), r.asked()), (Page::Today, vec![]), "no page");
    assert!(r.inputs.borrow().is_empty());
}

/// A suggestion's name elides in the sidebar's width; " · suggested · N notes" after it is drawn whole, as wide as on a
/// short name's row and inside its own. Read whole, the row is as the spec pins it.
// macOS only: the name widths are measured in macOS's system font.
#[cfg(target_os = "macos")]
#[test]
fn a_long_suggestion_name_elides_and_its_count_stays_whole() {
    let long = "a-project-name-much-too-long-for-the-sidebar";
    let (_d, r) = heat_rig(|root| {
        titled(root, long, 5);
        titled(root, "dotfiles", 5);
    });
    r.b.opened();
    r.release();
    let whole = [format!("{long} · suggested · 5 notes"), "dotfiles · suggested · 5 notes".to_string()];
    assert_eq!(side(&r)[2..4].iter().map(|x| x.1.clone()).collect::<Vec<_>>(), whole);
    // Each row's name and tail, by the row (its button, read whole) they are drawn in.
    let parts = |label: &str| {
        let row = element(&r, label);
        let (top, bottom) = (row.absolute_position().y, row.absolute_position().y + row.size().height);
        let inside = |id: &str| {
            ElementHandle::find_by_element_id(&r.win, id)
                .find(|e| (top..bottom).contains(&(e.absolute_position().y + e.size().height / 2.0)))
                .unwrap_or_else(|| panic!("no {id} in {label:?}"))
        };
        (row, inside("SideRowView::name"), inside("SideRowView::tail"))
    };
    let (row, name, tail) = parts(&whole[0]);
    let (_, short_name, short_tail) = parts(&whole[1]);
    assert_eq!(tail.size().width, short_tail.size().width, "the tail is whole");
    let right = |e: &ElementHandle| e.absolute_position().x + e.size().width;
    assert!(right(&name) <= tail.absolute_position().x + 0.5, "the name ends where the tail starts");
    assert!(right(&tail) <= right(&row) - 8.0 + 0.5, "inside the row's padding");
    assert!(name.size().width > 0.0 && name.size().width < right(&row) - row.absolute_position().x);
    assert!(short_name.size().width < name.size().width);
}

/// "+N more" under the suggestions lists them all.
#[test]
fn more_suggestions_list_them_all() {
    let (_d, r) = heat_rig(|root| {
        for name in ["dotfiles", "okapi", "zebra"] {
            titled(root, name, 5);
        }
    });
    r.b.opened();
    r.release();
    let kinds = |r: &Rig| side(r).into_iter().map(|x| x.0).collect::<Vec<_>>();
    assert_eq!(kinds(&r), [0, 1, 7, 7, 4, 1, 11, 1, 3]);
    assert_eq!(side(&r)[4].1, "+1 more");
    r.win.invoke_side_clicked(4);
    assert_eq!(kinds(&r), [0, 1, 7, 7, 7, 1, 11, 1, 3], "every suggestion, the tags and apps as they were");
    assert_eq!(r.b.current(), Page::Today);
}

// ---- the preview, "Make a project", and Project pages

/// A rig on the notes `prep` writes in `vault/` inside a new folder (so a test can move the folder away), window
/// titles allowed, on Nov 18, 2026; its writes wait up to a minute for the notes folder (no test races the 4 s
/// timeout) unless `f` says otherwise.
fn vault_rig(prep: impl FnOnce(&Path), f: impl FnOnce(&mut AppState)) -> (tempfile::TempDir, PathBuf, Rig) {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    prep(&root);
    let mut st = AppState::open(notrino_core::Settings { root: root.clone(), ..Default::default() }).unwrap();
    st.capturer = Arc::new(FakeCapture::granted());
    st.timeouts.save = std::time::Duration::from_secs(60);
    f(&mut st);
    let r = rig_on(Arc::new(st));
    r.b.set_today(Some(nov(TODAY)));
    (d, root, r)
}

/// `vault_rig` as it is, opened on Today and then on the preview of `name`.
fn preview_rig(prep: impl FnOnce(&Path), name: &str) -> (tempfile::TempDir, PathBuf, Rig) {
    let (d, root, r) = vault_rig(prep, |_| {});
    r.b.opened();
    r.release();
    r.b.open_page(Page::Suggested(name.into()));
    r.release();
    (d, root, r)
}

/// The page's first row, as the window draws it: its kind, title and meta.
fn first_row(r: &Rig) -> (i32, String, String) {
    let row = r.win.get_rows().row_data(0).expect("a row");
    (row.kind, row.title.to_string(), row.meta.to_string())
}

/// The rule files in `root`, by name.
fn rule_files(root: &Path) -> Vec<String> {
    let Ok(dir) = std::fs::read_dir(root.join("notrino").join("projects")) else { return Vec::new() };
    let mut v: Vec<String> = dir.map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    v.sort();
    v
}

/// The page's header as the window shows it: kind, title and meta.
fn page_head(r: &Rig) -> (String, String, String) {
    (r.win.get_page_kind().to_string(), r.win.get_page_title().to_string(), r.win.get_page_meta().to_string())
}

const BANNER: i32 = RowKind::Banner as i32;

/// "Make a project" writes the rule (nothing else) and the preview becomes the project's page in its place: back goes
/// where the preview was opened from; the sidebar lists the project, and the suggestion is gone.
#[test]
fn make_a_project_writes_the_rule_and_turns_the_preview_into_the_page() {
    let (_d, root, r) = preview_rig(|root| titled(root, "dotfiles", 5), "dotfiles");
    let banner = "Suggested from window titles · 5 notes would be on this page";
    assert_eq!(first_row(&r), (BANNER, banner.into(), String::new()), "no tag: no checkbox");
    assert_eq!(page_head(&r), ("Project".into(), "dotfiles".into(), "5 notes · Nov 5 – Nov 6, 2026 · Terminal".into()));
    assert_eq!(r.win.get_page_menu().row_count(), 0, "a preview has no ⋯ menu");
    element(&r, "Make a project").invoke_accessible_default_action();
    assert_eq!(rule_files(&root), ["dotfiles.md"]);
    assert_eq!(r.b.current(), Page::Project("dotfiles".into()));
    r.release();
    assert_eq!(r.b.shown_page(), Some(Page::Project("dotfiles".into())));
    assert!(r.b.model().rows().iter().all(|x| x.kind != RowKind::Banner));
    assert_eq!(r.blocks().len(), 5);
    assert_eq!(page_head(&r), ("Project".into(), "dotfiles".into(), "5 notes · Nov 5 – Nov 6, 2026 · Terminal".into()));
    let rows = side(&r);
    assert!(rows.contains(&(6, "dotfiles".into(), "5".into(), true)), "{rows:?}");
    assert!(rows.iter().all(|x| x.0 != 7), "no suggestion for it: {rows:?}");
    assert_eq!(status(&r), (String::new(), false));
    r.win.invoke_back();
    assert_eq!(r.b.current(), Page::Today);
    assert!(!r.win.get_can_back());
}

/// Review Focus 5: "Make a project" with the notes folder away is blocked: the line says so, nothing is written, and
/// the preview stays, its suggestion too; the next click tries again. Unix only: Windows won't rename a folder with
/// the index open in it.
#[cfg(unix)]
#[test]
fn a_failed_make_shows_the_blocked_line_and_keeps_the_preview() {
    let (d, root, r) = preview_rig(|root| titled(root, "dotfiles", 5), "dotfiles");
    let away = d.path().join("away");
    std::fs::rename(&root, &away).unwrap();
    r.win.invoke_banner_make();
    std::fs::rename(&away, &root).unwrap();
    assert_eq!(status(&r), ("Notes folder isn't available · project not saved".to_string(), true));
    assert_eq!((r.b.current(), r.b.shown_page()), (Page::Suggested("dotfiles".into()), Some(Page::Suggested("dotfiles".into()))));
    assert_eq!(first_row(&r).0, BANNER);
    assert!(!root.join("notrino").exists(), "nothing written");
    assert!(r.asked().is_empty());
    assert_eq!(side(&r)[2].1, "dotfiles · suggested · 5 notes");
    r.win.invoke_banner_make();
    assert_eq!(r.b.current(), Page::Project("dotfiles".into()), "the retry makes it");
    assert_eq!(rule_files(&root), ["dotfiles.md"]);
}

/// The blocked line stays until the user's next action or the write's own outcome: a refresh nobody asked for (a
/// watcher batch, past midnight, the end of a rebuild), even one slow to come, leaves it. A page asked for takes it
/// down. Unix only: Windows won't rename a folder with the index open in it.
#[cfg(unix)]
#[test]
fn the_blocked_line_outlasts_a_refresh_nobody_asked_for() {
    let (d, root, r) = preview_rig(|root| titled(root, "dotfiles", 5), "dotfiles");
    r.b.set_clock(Some(0));
    r.b.tick(0);
    let away = d.path().join("away");
    std::fs::rename(&root, &away).unwrap();
    r.win.invoke_banner_make();
    std::fs::rename(&away, &root).unwrap();
    let blocked = ("Notes folder isn't available · project not saved".to_string(), true);
    assert_eq!(status(&r), blocked);
    r.b.notes_changed();
    r.release();
    assert_eq!(status(&r), blocked, "a watcher batch");
    r.b.set_today(Some(nov(TODAY + 1)));
    r.b.tick(250);
    assert_eq!(r.asked().len(), 1);
    r.release();
    assert_eq!(status(&r), blocked, "past midnight");
    r.st.index_progress.set(Some((40, 200)));
    r.b.tick(500);
    r.st.index_progress.set(None);
    r.b.tick(750);
    assert_eq!(r.asked().len(), 1);
    r.b.tick(750 + SLOW_MS);
    assert_eq!(status(&r), blocked, "a refresh slow to come");
    r.release();
    assert_eq!(status(&r), blocked, "the end of a rebuild");
    assert_eq!(r.b.shown_page(), Some(Page::Suggested("dotfiles".into())));
    r.b.open_page(Page::Today);
    assert_eq!(status(&r), (String::new(), false), "the user's next action");
}

/// "Not a project" dismisses the name and leaves the preview: the page before it shows again, with nothing forward
/// of it; the sidebar no longer suggests the name, the other suggestions stay.
#[test]
fn not_a_project_dismisses_and_goes_back() {
    let (_d, root, r) = vault_rig(
        |root| {
            titled(root, "dotfiles", 5);
            titled(root, "okapi", 6);
        },
        |_| {},
    );
    r.b.opened();
    r.release();
    r.b.open_page(Page::Tag("work".into()));
    r.release();
    r.b.open_page(Page::Suggested("dotfiles".into()));
    r.release();
    element(&r, "Not a project").invoke_accessible_default_action();
    assert_eq!(rule_files(&root), ["dismissed.md"]);
    assert_eq!(crate::projects::current(&r.st).dismissed, ["dotfiles"]);
    assert_eq!(r.b.current(), Page::Tag("work".into()));
    assert!(r.win.get_can_back() && !r.win.get_can_forward(), "the preview is gone from the history");
    r.release();
    assert_eq!(r.b.shown_page(), Some(Page::Tag("work".into())));
    let suggested: Vec<String> = side(&r).into_iter().filter(|x| x.0 == 7).map(|x| x.1).collect();
    assert_eq!(suggested, ["okapi · suggested · 6 notes"]);
}

/// Review Focus 4: a rule for the name arrives by sync while its preview is open (the watcher's aux path reads the
/// rule files again and tells the window the notes changed): the preview turns into the project's page, in its place.
#[test]
fn a_rule_arriving_by_sync_turns_the_preview_into_the_project() {
    let (_d, root, r) = preview_rig(|root| titled(root, "dotfiles", 5), "dotfiles");
    assert_eq!(first_row(&r).0, BANNER);
    let rule = notrino_core::projects::ProjectRule {
        slug: "dotfiles-mac2".into(),
        name: "Dotfiles".into(),
        matches: "dotfiles".into(),
        bundles: vec!["com.apple.Terminal".into()],
        tag: None,
    };
    let dir = root.join("notrino").join("projects");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("dotfiles-mac2.md"), notrino_core::projects::render_rule(&rule)).unwrap();
    assert!(crate::projects::reload(&r.st), "the aux path");
    r.b.notes_changed();
    r.release();
    assert_eq!(r.b.current(), Page::Project("dotfiles-mac2".into()));
    assert_eq!(r.b.shown_page(), Some(Page::Project("dotfiles-mac2".into())));
    assert!(r.b.model().rows().iter().all(|x| x.kind != RowKind::Banner));
    assert_eq!(page_head(&r).1, "Dotfiles");
    assert_eq!(r.blocks().len(), 5);
    r.win.invoke_back();
    assert_eq!(r.b.current(), Page::Today, "in the preview's place");
}

/// A Project page's ⋯ menu: "Reveal rule file" shows the file that holds the rule; "Remove project" removes it (its
/// name is dismissed, so it isn't suggested again) and leaves the page; the notes are untouched. Other pages have
/// no menu.
#[test]
fn remove_project_deletes_the_rule_and_leaves_the_notes() {
    let rule = notrino_core::projects::ProjectRule {
        slug: "dotfiles".into(),
        name: "dotfiles".into(),
        matches: "dotfiles".into(),
        bundles: vec!["com.apple.Terminal".into()],
        tag: None,
    };
    let (_d, root, r) = vault_rig(
        |root| {
            titled(root, "dotfiles", 5);
            let dir = root.join("notrino").join("projects");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("dotfiles.md"), notrino_core::projects::render_rule(&rule)).unwrap();
        },
        |_| {},
    );
    crate::projects::reload(&r.st);
    let revealed = Rc::new(RefCell::new(Vec::new()));
    let rv = revealed.clone();
    r.b.set_reveal_hook(move |p: &Path| rv.borrow_mut().push(p.to_path_buf()));
    r.b.opened();
    r.release();
    assert_eq!(r.win.get_page_menu().row_count(), 0, "Today has no ⋯ menu");
    r.b.open_page(Page::Project("dotfiles".into()));
    r.release();
    let menu: Vec<String> = r.win.get_page_menu().iter().map(|m| m.label.to_string()).collect();
    assert_eq!(menu, ["Reveal rule file", "Remove project", "Add tag to all 5…", "Remove tag from all 5…"]);
    element(&r, "More actions");
    r.win.invoke_page_menu_pick(0, 0.0, 0.0);
    assert_eq!(*revealed.borrow(), [root.join("notrino").join("projects").join("dotfiles.md")]);
    let notes: Vec<PathBuf> = (0..5).map(|i| root.join(format!("dotfiles-{i}.md"))).collect();
    let before: Vec<Vec<u8>> = notes.iter().map(|p| std::fs::read(p).unwrap()).collect();
    r.win.invoke_page_menu_pick(1, 0.0, 0.0);
    assert_eq!(rule_files(&root), ["dismissed.md"]);
    assert_eq!(r.b.current(), Page::Today);
    assert!(!r.win.get_can_forward());
    r.release();
    assert!(side(&r).iter().all(|x| x.0 != 6 && x.0 != 7), "no project, no suggestion: {:?}", side(&r));
    assert_eq!(notes.iter().map(|p| std::fs::read(p).unwrap()).collect::<Vec<_>>(), before, "the notes are untouched");
    assert_eq!(r.win.get_page_menu().row_count(), 0);
}

/// P27: the banner's checkbox puts the candidate's tag arm on the preview (and its heat map) and off again: each
/// toggle asks for the page again, and a refresh keeps it. A page opened anew starts with it off.
#[test]
fn toggling_the_tag_checkbox_reloads_the_preview_with_tagged_notes() {
    let prep = |root: &Path| {
        for i in 0..5 {
            let fm = "app_context: {app: Terminal, bundle: com.apple.Terminal, window: \"dotfiles\"}\ntags:\n  - cfg\n";
            note_fm(root, &format!("t{i}.md"), &format!("2026-11-0{}T09:00", 5 + i % 2), fm, &format!("titled {i}"));
        }
        note_fm(root, "tagged.md", "2026-11-09T09:00", "tags:\n  - cfg\n", "tagged only");
    };
    let (_d, _root, r) = preview_rig(prep, "dotfiles");
    let label = "Also include notes tagged #cfg";
    let five = "Suggested from window titles · 5 notes would be on this page";
    let six = "Suggested from window titles · 6 notes would be on this page";
    assert_eq!(first_row(&r), (BANNER, five.into(), label.into()));
    assert!(!r.win.get_banner_tag_on());
    let nov9 = |r: &Rig| {
        r.win.invoke_day_hovered(cell(r, 9));
        header(r)
    };
    assert_eq!(nov9(&r), "Nov 9 · no notes");
    element(&r, label).invoke_accessible_default_action();
    assert!(r.win.get_banner_tag_on());
    assert_eq!(r.asked(), [(Page::Suggested("dotfiles".into()), Seek::Newest)]);
    r.release();
    assert_eq!((r.blocks().len(), first_row(&r).1), (6, six.to_string()));
    assert_eq!(nov9(&r), "Nov 9 · 1 note", "the heat map counts the tagged note");
    r.b.notes_changed();
    r.release();
    assert_eq!((r.blocks().len(), r.win.get_banner_tag_on()), (6, true), "a refresh keeps it");
    r.win.invoke_banner_tag_toggled();
    r.release();
    assert_eq!((r.blocks().len(), first_row(&r).1), (5, five.to_string()));

    r.win.invoke_banner_tag_toggled();
    r.release();
    r.b.open_page(Page::Tag("cfg".into()));
    r.release();
    r.win.invoke_back();
    assert!(!r.win.get_banner_tag_on(), "off on a page opened anew");
    r.release();
    assert_eq!(r.blocks().len(), 5);
}

/// P30: a "Make a project" the notes folder doesn't answer in time says so once its limit is past (here at once, at the
/// next poll); when it lands, the preview turns into the page, through the hop. One that lands after the user left the
/// preview leaves the page alone, and the sidebar shows the project.
#[test]
fn a_late_make_turns_into_the_page_when_it_lands() {
    let (_d, root, r) = vault_rig(
        |root| {
            titled(root, "dotfiles", 5);
            titled(root, "okapi", 6);
        },
        |st| st.timeouts.save = std::time::Duration::ZERO,
    );
    let (tx, rx) = mpsc::channel::<Delivery>();
    let tx = Mutex::new(tx);
    r.b.set_hop(move |d| {
        let _ = tx.lock().unwrap().send(d);
    });
    // Only a guard against a hang.
    let wait = std::time::Duration::from_secs(60);
    r.b.opened();
    r.release();
    r.b.open_page(Page::Suggested("dotfiles".into()));
    r.release();
    let hold = r.st.io.hold();
    r.win.invoke_banner_make();
    crate::service::poll_stalled();
    assert_eq!(status(&r), ("Notes folder isn't responding · project not saved".to_string(), true));
    assert_eq!(r.b.current(), Page::Suggested("dotfiles".into()));
    drop(hold);
    let d = rx.recv_timeout(wait).expect("the landed make");
    d(&r.b);
    assert_eq!(r.b.current(), Page::Project("dotfiles".into()));
    r.release();
    assert_eq!(r.b.shown_page(), Some(Page::Project("dotfiles".into())));
    assert_eq!(status(&r), (String::new(), false));
    assert_eq!(rule_files(&root), ["dotfiles.md"]);

    // Left before it lands: the page stays; the sidebar lists the project.
    r.b.open_page(Page::Suggested("okapi".into()));
    r.release();
    let hold = r.st.io.hold();
    r.win.invoke_banner_make();
    r.b.open_page(Page::Today);
    r.release();
    drop(hold);
    let d = rx.recv_timeout(wait).expect("the landed make");
    d(&r.b);
    assert_eq!(r.b.current(), Page::Today);
    r.release();
    assert_eq!(r.b.shown_page(), Some(Page::Today));
    assert!(side(&r).contains(&(6, "okapi".into(), "6".into(), false)), "{:?}", side(&r));
    assert_eq!(rule_files(&root), ["dotfiles.md", "okapi.md"]);
}

/// The rail or the full sidebar: the choice is kept in the state file, and a fresh open takes it from there.
#[test]
fn the_rail_choice_is_kept_in_the_state_file() {
    let d = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let path = state.path().join("state-notrino.toml");
    let mut st = AppState::open(notrino_core::Settings { root: d.path().to_path_buf(), ..Default::default() }).unwrap();
    st.state_path = Some(path.clone());
    let r = rig_on(Arc::new(st));
    let saved = || crate::statefile::load(&path).browse.unwrap_or_default().rail;
    r.b.opened();
    assert!(!r.win.get_rail());
    r.win.invoke_rail_toggled();
    assert!(r.win.get_rail() && saved());
    r.b.closed();
    r.win.set_rail(false);
    r.b.opened();
    assert!(r.win.get_rail(), "a fresh open takes it from the state file");
    // A section's button expands the sidebar, and that is kept too.
    r.win.invoke_rail_clicked(rail::TAGS);
    assert!(!r.win.get_rail() && !saved());
}

/// ‹ and › step the month by their buttons; › stops at this month (the months after it are all inert).
#[test]
fn the_month_steps_by_its_buttons_and_never_past_this_month() {
    let (_d, r) = heat_rig(|_| {});
    r.win.show().unwrap();
    r.b.opened();
    r.release();
    let next = || element(&r, "Next month");
    assert_eq!(next().accessible_enabled(), Some(false), "this month: nothing after it");
    next().invoke_accessible_default_action();
    r.win.invoke_month_step(1);
    assert_eq!(header(&r), "November 2026");
    assert!(r.held.borrow().is_empty(), "nothing asked for");
    element(&r, "Previous month").invoke_accessible_default_action();
    assert_eq!(header(&r), "October 2026");
    assert_eq!(next().accessible_enabled(), Some(true));
    next().invoke_accessible_default_action();
    assert_eq!(header(&r), "November 2026");
    assert_eq!(next().accessible_enabled(), Some(false));
}

/// An empty Day page still has its day in view: outlined, where the cursor starts, and what the title opens.
#[test]
fn an_empty_day_page_has_its_day_in_view() {
    let (_d, r) = heat_rig(|_| {});
    r.b.opened();
    r.release();
    r.b.open_page(Page::Day(nov(10)));
    r.release();
    assert!(heat(&r, 10).in_view && heat(&r, 10).cursor);
    r.win.invoke_month_title_clicked();
    assert_eq!(r.b.current(), Page::Day(nov(10)));
    r.win.invoke_back();
    assert_eq!(r.b.current(), Page::Today, "the title made no history entry");
}

/// A new page's heat map never shows the last page's counts: until its own arrive, and when they fail, it is blank.
#[test]
fn a_new_pages_heat_map_never_shows_the_last_pages_counts() {
    let (_d, r) = heat_rig(|root| {
        plain(root, "a.md", "2026-11-05T09:00", "everyone's");
        tagged(root, "b.md", "2026-11-12T09:00", "work", "work's");
    });
    r.b.opened();
    r.release();
    assert!(heat(&r, 5).level > 0);
    r.b.open_page(Page::Tag("work".into()));
    let page = r.held.borrow_mut().pop_front().unwrap();
    r.b.on_reply(page);
    assert_eq!(heat(&r, 5).level, 0, "Today's count of the 5th is not the tag's");
    let gen = match r.held.borrow_mut().pop_front() {
        Some(Reply::Sidebar { gen, .. }) => gen,
        other => panic!("{other:?}"),
    };
    let e = crate::error::AppError::new(crate::error::Op::BrowsePage, crate::error::Cause::Other);
    r.b.on_reply(Reply::Sidebar { gen, data: Err(e) });
    assert_eq!(heat(&r, 5).level, 0, "nor after its own failed");
    r.win.invoke_day_hovered(cell(&r, 5));
    assert_eq!(header(&r), "Nov 5 · no notes");
}

/// The day numbers take the ink that reads on their shade, for the colors the window wears.
#[test]
fn the_theme_gives_the_day_numbers_their_ink() {
    use crate::theme::palette::by_id;
    use crate::theme::readable::{effective, Picked};
    let (_d, r) = rig();
    for roles in [by_id("graphite").unwrap().dark, by_id("graphite").unwrap().light] {
        let k = effective(&Picked::of(roles)).tokens;
        r.b.apply_theme(&k, crate::window::Chrome { dark: k.dark(), background: k.head_bg });
        assert_eq!(r.win.get_card_ink().iter().collect::<Vec<_>>(), crate::browse::heat::card_ink(&k));
    }
}

/// The ring marks today and the outline the day in view, each drawn just outside its cell (on the sidebar's ground, not
/// on the shade); the hover or cursor mark sits outside those.
#[test]
fn the_ring_and_the_outline_sit_outside_their_cells_and_the_cursor_mark_outside_them() {
    let (_d, r) = heat_rig(|root| {
        for i in 0..6 {
            plain(root, &format!("t{i}.md"), &format!("2026-11-18T0{i}:00"), "today");
        }
        plain(root, "d.md", "2026-11-10T09:00", "the 10th");
    });
    r.win.show().unwrap();
    r.b.opened();
    r.release();
    r.b.open_page(Page::Day(nov(10)));
    r.release();
    r.win.invoke_focus_root();
    // The jump box's tab stop, then the heat map's.
    crate::app::key_tests::chord(r.win.window(), &[], K::Tab);
    crate::app::key_tests::chord(r.win.window(), &[], K::Tab);
    assert!(heat(&r, 10).cursor && heat(&r, 10).in_view && heat(&r, TODAY).today);
    type Rect = (f32, f32, f32, f32);
    let rect = |e: &ElementHandle| -> Rect {
        let (p, s) = (e.absolute_position(), e.size());
        (p.x, p.y, p.x + s.width, p.y + s.height)
    };
    let one = |id: &str| -> Rect {
        let found: Vec<_> = ElementHandle::find_by_element_id(&r.win, &format!("BrowseSidebar::{id}")).collect();
        assert_eq!(found.len(), 1, "one {id}");
        rect(&found[0])
    };
    let outside = |o: Rect, i: Rect| o.0 < i.0 && o.1 < i.1 && o.2 > i.2 && o.3 > i.3;
    let cell_in = |o: Rect| -> Rect {
        let cells: Vec<Rect> = ElementHandle::find_by_element_id(&r.win, "BrowseSidebar::cell").map(|e| rect(&e)).collect();
        let c = cells.into_iter().find(|c| outside(o, *c));
        c.unwrap_or_else(|| panic!("a cell inside {o:?}"))
    };
    let (ring, outline, mark) = (one("ring"), one("outline"), one("mark"));
    let _ = cell_in(ring);
    let tenth = cell_in(outline);
    assert!(outside(mark, outline) && outside(mark, tenth), "the cursor's mark around the outline");
    assert!(mark.0 + 1.0 < outline.0, "apart from it");
}

/// A window left open past midnight takes the new day for Today: the next tick asks for the page again, on that day,
/// and the header says it.
#[test]
fn past_midnight_today_is_the_new_day() {
    let (_d, r) = heat_rig(|root| {
        plain(root, "a.md", "2026-11-18T09:00", "the eighteenth");
        plain(root, "b.md", "2026-11-19T00:10", "the nineteenth");
    });
    r.b.set_clock(Some(0));
    r.b.opened();
    r.release();
    assert_eq!(r.blocks(), ["the eighteenth"]);
    r.b.tick(250);
    assert!(r.asked().is_empty(), "the same day: nothing");
    r.b.set_today(Some(nov(19)));
    r.b.tick(500);
    assert_eq!(r.asked(), [(Page::Today, Seek::Newest)]);
    r.release();
    assert_eq!(r.blocks(), ["the nineteenth"]);
    assert_eq!(r.win.get_page_title(), "Thu, Nov 19");
    r.b.tick(750);
    assert!(r.asked().is_empty(), "once");
}

// ---- the jump box (⌘K) and the find bar (⌘F)

/// The window shown on the notes `prep` writes, Today on show and the keyboard on the page.
fn keyed(prep: impl FnOnce(&Path)) -> (tempfile::TempDir, Rig) {
    let (d, r) = heat_rig(prep);
    r.win.show().unwrap();
    r.b.opened();
    r.release();
    r.win.invoke_focus_root();
    (d, r)
}

/// The window's own rows laid out (a walk of the tree, then their change handlers): each one's place as it reported it.
fn laid_out(r: &Rig) -> Vec<(f32, f32)> {
    let _ = ElementHandle::find_by_accessible_label(&r.win, "x").count();
    slint::platform::update_timers_and_animations();
    r.b.geometry().into_iter().map(|g| g.expect("every row reported")).collect()
}

/// The row that shows the note `rel`.
fn row_of_note(r: &Rig, rel: &str) -> usize {
    let m = r.b.model();
    let at = m.rows().iter().position(|x| x.rel_path.as_deref() == Some(Path::new(rel)));
    at.unwrap_or_else(|| panic!("no row for {rel}"))
}

/// Presses `key` with `mods` on the window.
fn press(r: &Rig, mods: &[K], key: impl Into<slint::SharedString>) {
    crate::app::key_tests::chord(r.win.window(), mods, key);
}

fn type_in(r: &Rig, text: &str) {
    crate::app::key_tests::typed(r.win.window(), text);
}

/// The jump list's rows: label and detail.
fn jump_items(r: &Rig) -> Vec<(String, String)> {
    r.win.get_jump_items().iter().map(|x| (x.label.to_string(), x.count.to_string())).collect()
}

/// ⌘K gives the jump box the keyboard; typing lists the pages the query names, then the notes it finds. The list opens
/// with no row picked (P32): ↓ picks the first, ↑ above it picks none again, and Enter opens the row picked.
#[test]
fn cmd_k_lists_pages_then_notes_and_enter_opens_the_pick() {
    let (_d, r) = keyed(|root| {
        tagged(root, "w.md", "2026-11-05T09:00", "work", "worth it");
        plain(root, "o.md", "2026-11-06T09:00", "other things");
    });
    assert!(!r.win.get_jump_open());
    press(&r, &[K::Control], "k");
    assert!(r.win.get_jump_open(), "the jump box has the keyboard");
    assert!(jump_items(&r).is_empty(), "nothing listed before typing");
    type_in(&r, "wo");
    assert_eq!(r.win.get_jump_query(), "wo");
    r.release();
    assert_eq!(jump_items(&r), [("#work".to_string(), "tag".to_string()), ("worth it".into(), "Nov 5".into())]);
    element(&r, "Pages and notes");
    assert_eq!(r.win.get_jump_sel(), -1, "no row picked yet");
    press(&r, &[], K::DownArrow);
    press(&r, &[], K::DownArrow);
    assert_eq!(r.win.get_jump_sel(), 1);
    press(&r, &[], K::DownArrow);
    assert_eq!(r.win.get_jump_sel(), 1, "the last row stays picked");
    press(&r, &[], K::UpArrow);
    press(&r, &[], K::UpArrow);
    assert_eq!(r.win.get_jump_sel(), -1, "above the first: none");
    press(&r, &[], K::DownArrow);
    assert_eq!(r.win.get_jump_sel(), 0);
    assert_eq!(r.b.current(), Page::Today, "the arrows moved the list, not the page");
    press(&r, &[], K::Return);
    assert_eq!(r.b.current(), Page::Tag("work".into()));
    assert!(!r.win.get_jump_open(), "the keyboard is back on the page");
    assert_eq!((r.win.get_jump_query().to_string(), jump_items(&r)), (String::new(), vec![]));
    r.release();
    assert_eq!(r.b.shown_page(), Some(Page::Tag("work".into())));
    // A click on a row opens it too.
    press(&r, &[K::Control], "k");
    type_in(&r, "oth");
    r.release();
    assert_eq!(jump_items(&r), [("other things".to_string(), "Nov 6".to_string())]);
    r.win.invoke_jump_accept(0);
    r.release();
    assert_eq!(r.b.current(), Page::Day(nov(6)));
}

/// A note picked from the jump list opens on its Day page, selected and at the top.
#[test]
fn picking_a_note_opens_its_day_page_selected() {
    let (_d, r) = keyed(|root| {
        plain(root, "a.md", "2026-11-05T07:00", "the okapi sighting");
        for i in 0..8 {
            plain(root, &format!("n{i}.md"), &format!("2026-11-05T1{i}:00"), &format!("note {i}"));
        }
    });
    press(&r, &[K::Control], "k");
    type_in(&r, "okapi");
    r.release();
    assert_eq!(jump_items(&r), [("the okapi sighting".to_string(), "Nov 5".to_string())]);
    press(&r, &[], K::DownArrow);
    press(&r, &[], K::Return);
    r.release();
    assert_eq!(r.b.current(), Page::Day(nov(5)));
    let sel = r.b.model().selected().and_then(|x| x.rel_path.clone());
    assert_eq!(sel, Some(PathBuf::from("a.md")));
    let i = row_of_note(&r, "a.md");
    assert_eq!(r.win.get_sel(), i as i32);
    let geo = laid_out(&r);
    assert!(geo[i].0 > 0.0);
    assert_eq!(r.win.get_viewport_y(), geo[i].0, "its top at the top of the view");
    assert!(r.win.get_can_back());
}

/// Enter with no row picked opens the query as a Search page, a history entry; a blank query opens nothing.
#[test]
fn enter_on_a_bare_query_is_a_search_page_and_a_history_entry() {
    let (_d, r) = keyed(|root| {
        plain(root, "a.md", "2026-11-05T09:00", "an okapi");
        plain(root, "b.md", "2026-11-06T09:00", "two okapis");
    });
    press(&r, &[K::Control], "k");
    press(&r, &[], K::Return);
    assert_eq!(r.b.current(), Page::Today, "a blank query opens nothing");
    assert!(r.asked().is_empty());
    type_in(&r, "  okapi ");
    r.release();
    press(&r, &[], K::Return);
    assert_eq!(r.b.current(), Page::Search("okapi".into()));
    r.release();
    assert_eq!((r.win.get_page_kind().as_str(), r.win.get_page_title().as_str()), ("Search", "okapi"));
    assert_eq!(r.blocks().len(), 2);
    assert!(r.win.get_can_back());
    r.win.invoke_back();
    assert_eq!(r.b.current(), Page::Today);
    assert!(r.win.get_can_forward(), "the search is an entry to go forward to");
}

/// Esc closes the jump list (its query goes) and gives the keyboard back to the page; another Esc does nothing, and
/// never hides the window.
#[test]
fn esc_closes_the_jump_list_then_does_nothing_more() {
    let (_d, r) = keyed(|root| tagged(root, "w.md", "2026-11-05T09:00", "work", "worth it"));
    press(&r, &[K::Control], "k");
    type_in(&r, "wo");
    r.release();
    assert!(r.win.get_jump_open() && !jump_items(&r).is_empty());
    press(&r, &[], K::Escape);
    assert!(!r.win.get_jump_open());
    assert_eq!((r.win.get_jump_query().to_string(), jump_items(&r), r.win.get_jump_sel()), (String::new(), vec![], -1));
    press(&r, &[], K::Escape);
    assert!(r.inputs.borrow().is_empty(), "nothing asked of the Shell");
    assert!(r.win.window().is_visible(), "the window is still shown");
    assert_eq!(r.b.current(), Page::Today);
    // The page has the keyboard again: ↓ selects its first block.
    press(&r, &[], K::DownArrow);
    assert!(r.b.model().selected().is_some());
}

/// A late answer for an earlier query is dropped: the list is the newest query's.
#[test]
fn the_jump_list_is_the_newest_querys() {
    let (_d, r) = keyed(|root| {
        tagged(root, "w.md", "2026-11-05T09:00", "work", "worth it");
        plain(root, "o.md", "2026-11-06T09:00", "other things");
    });
    press(&r, &[K::Control], "k");
    type_in(&r, "w");
    let early = r.held.borrow_mut().pop_front().unwrap();
    type_in(&r, "o");
    r.release();
    let now = jump_items(&r);
    r.b.on_reply(early);
    assert_eq!(jump_items(&r), now);
}

/// ⌘F opens the find bar ("Find in page"); typing picks the first match and counts them; Enter and ⌘G step forward,
/// ⇧⌘G back, wrapping; Esc closes it (after the jump box, when that has the keyboard) and keeps the selection, and
/// another Esc does nothing.
#[test]
fn find_steps_through_matches_and_counts_them() {
    let (_d, r) = keyed(|root| {
        plain(root, "a.md", "2026-11-05T11:00", "an okapi at noon");
        plain(root, "b.md", "2026-11-05T10:00", "a zebra");
        plain(root, "c.md", "2026-11-05T09:00", "OKAPI tracks");
        tagged(root, "d.md", "2026-11-05T08:00", "okapis", "tagged only");
    });
    r.b.open_page(Page::Day(nov(5)));
    r.release();
    assert!(!r.win.get_find_open());
    press(&r, &[K::Control], "f");
    assert!(r.win.get_find_open());
    element(&r, "Find in page");
    assert_eq!(r.win.get_find_count(), "");
    let sel = |r: &Rig| {
        let m = r.b.model();
        m.selected().and_then(|x| x.rel_path.as_ref()).map(|p| p.to_string_lossy().into_owned())
    };
    type_in(&r, "okapi");
    assert_eq!(r.win.get_find_query(), "okapi");
    assert_eq!((r.win.get_find_count().to_string(), sel(&r)), ("1 of 3".into(), Some("a.md".into())));
    press(&r, &[], K::Return);
    assert_eq!((r.win.get_find_count().to_string(), sel(&r)), ("2 of 3".into(), Some("c.md".into())));
    press(&r, &[K::Control], "g");
    assert_eq!((r.win.get_find_count().to_string(), sel(&r)), ("3 of 3".into(), Some("d.md".into())));
    press(&r, &[K::Control], "g");
    assert_eq!(r.win.get_find_count(), "1 of 3", "wraps");
    press(&r, &[K::Control, K::Shift], "G");
    assert_eq!((r.win.get_find_count().to_string(), sel(&r)), ("3 of 3".into(), Some("d.md".into())));
    // A click on a row that doesn't match: the count alone, and ⌘G goes on from there.
    r.win.invoke_row_clicked(row_of_note(&r, "b.md") as i32, 1);
    assert_eq!((r.win.get_find_count().to_string(), sel(&r)), ("3 matches".into(), Some("b.md".into())));
    press(&r, &[K::Control], "g");
    assert_eq!((r.win.get_find_count().to_string(), sel(&r)), ("2 of 3".into(), Some("c.md".into())));
    press(&r, &[K::Control], "g");
    assert_eq!((r.win.get_find_count().to_string(), sel(&r)), ("3 of 3".into(), Some("d.md".into())));
    type_in(&r, "z");
    assert_eq!((r.win.get_find_count().to_string(), sel(&r)), ("No matches".into(), Some("d.md".into())));
    // Esc closes the layers in order: the jump box (it has the keyboard), then the find bar.
    press(&r, &[K::Control], "k");
    press(&r, &[], K::Escape);
    assert!(!r.win.get_jump_open() && r.win.get_find_open());
    press(&r, &[], K::Escape);
    assert!(!r.win.get_find_open());
    assert_eq!(sel(&r), Some("d.md".into()), "the selection stays");
    press(&r, &[], K::Escape);
    assert!(r.inputs.borrow().is_empty() && r.win.window().is_visible());
    assert_eq!(sel(&r), Some("d.md".into()));
}

/// Find searches the loaded notes only: a Rows page counts as a Blocks page does, and a page that changes keeps the
/// count true.
#[test]
fn find_counts_alike_in_both_densities_and_follows_the_page() {
    let (d, r) = keyed(|root| {
        plain(root, "a.md", "2026-11-05T11:00", "an okapi");
        plain(root, "b.md", "2026-11-05T10:00", "okapi two");
    });
    r.b.open_page(Page::Day(nov(5)));
    r.release();
    press(&r, &[K::Control], "f");
    type_in(&r, "okapi");
    assert_eq!(r.win.get_find_count(), "1 of 2");
    r.win.invoke_density_toggled();
    assert!(r.b.model().rows().iter().any(|x| x.kind == RowKind::Dense));
    assert_eq!(r.win.get_find_count(), "1 of 2");
    plain(d.path(), "c.md", "2026-11-05T09:00", "a third okapi");
    crate::service::index_saved(&r.st, Path::new("c.md"));
    r.b.notes_changed();
    r.release();
    assert_eq!(r.win.get_find_count(), "1 of 3", "the same match, of more");
    r.win.set_find_query("two".into());
    r.win.invoke_find_edited("two".into());
    assert_eq!(r.win.get_find_count(), "1 of 1");
    r.win.invoke_row_clicked(row_of_note(&r, "a.md") as i32, 1);
    assert_eq!(r.win.get_find_count(), "1 match");
}

/// Find reads a typed line break as a space, as it did when a single newline was one: in a line, and between a note's
/// title and the line it was split from; never between two paragraphs.
#[test]
fn find_reads_a_typed_line_break_as_a_space() {
    let (_d, r) = keyed(|root| {
        plain(root, "a.md", "2026-11-05T11:00", "Title\nbody\nmore");
        plain(root, "b.md", "2026-11-05T10:00", "two\n\nparagraphs");
    });
    r.b.open_page(Page::Day(nov(5)));
    r.release();
    press(&r, &[K::Control], "f");
    for (q, count) in [("body more", "1 of 1"), ("title body", "1 of 1"), ("two paragraphs", "No matches")] {
        r.win.set_find_query(q.into());
        r.win.invoke_find_edited(q.into());
        assert_eq!(r.win.get_find_count(), count, "{q}");
    }
}

/// The jump box and the find bar hand the keyboard to each other: Esc in the jump box gives it back to an open find
/// bar (whose typing goes on), and ⌘F in the jump box closes it as Esc does.
#[test]
fn the_jump_box_and_the_find_bar_hand_the_keyboard_over() {
    let (_d, r) = keyed(|root| plain(root, "a.md", "2026-11-18T09:00", "an okapi"));
    press(&r, &[K::Control], "f");
    type_in(&r, "oka");
    press(&r, &[K::Control], "k");
    assert!(r.win.get_jump_open() && r.win.get_find_open());
    press(&r, &[], K::Escape);
    assert!(!r.win.get_jump_open() && r.win.get_find_open());
    type_in(&r, "pi");
    assert_eq!((r.win.get_find_query().as_str(), r.win.get_find_count().as_str()), ("okapi", "1 of 1"));
    press(&r, &[K::Control], "k");
    type_in(&r, "an");
    r.release();
    assert!(!jump_items(&r).is_empty());
    press(&r, &[K::Control], "f");
    assert!(!r.win.get_jump_open() && r.win.get_find_open());
    assert_eq!((r.win.get_jump_query().as_str(), jump_items(&r)), ("", vec![]), "closed as Esc closes it");
    type_in(&r, "an");
    assert_eq!(r.win.get_find_query(), "an", "the find bar has the keyboard, its text selected");
}

/// With the find bar open, the heat map keeps its keys while it has the keyboard: the arrows move its cursor and Enter
/// opens the cursor's day (find doesn't step).
#[test]
fn the_heat_map_keeps_its_keys_while_the_find_bar_is_open() {
    let (_d, r) = keyed(|root| plain(root, "a.md", "2026-11-10T09:00", "an okapi"));
    press(&r, &[K::Control], "f");
    type_in(&r, "okapi");
    press(&r, &[], K::Backtab);
    assert!(r.win.get_heat_focused() && r.win.get_find_open());
    press(&r, &[], K::UpArrow);
    assert!(heat(&r, 11).cursor);
    press(&r, &[], K::LeftArrow);
    assert!(heat(&r, 10).cursor);
    press(&r, &[], K::Return);
    assert_eq!(r.b.current(), Page::Day(nov(10)));
}

// The page: its rows, links, selection, pictures and scrolling.
mod actions;
mod add;
mod bulk;
mod conflicts;
mod deleted;
mod editing;
mod page;
mod pick;

/// A tag row in the sidebar carries its tag's hue; any other row, -1.
#[test]
fn a_tag_row_in_the_sidebar_carries_its_hue() {
    let (_d, r) = heat_rig(|root| tagged(root, "a.md", "2026-11-05T09:00", "Work", "one"));
    r.b.opened();
    r.release();
    let rows: Vec<_> = r.win.get_side_rows().iter().collect();
    let tag = rows.iter().find(|x| x.kind == 2).expect("a tag row");
    assert_eq!(tag.hue, crate::theme::tags::tag_hue(&tag.label) as i32);
    assert_eq!(rows.iter().find(|x| x.kind == 0).map(|x| x.hue), Some(-1));
}

#[test]
fn the_untagged_row_opens_its_page_grouped_by_day() {
    let (_d, r) = heat_rig(|root| {
        tagged(root, "t.md", "2026-11-05T09:00", "work", "one");
        plain(root, "a.md", "2026-11-05T10:00", "two");
        plain(root, "b.md", "2026-11-06T10:00", "three");
    });
    r.b.opened();
    r.release();
    assert_eq!(side(&r)[2], (11, "Untagged".into(), "2".into(), false));
    r.win.invoke_side_clicked(2);
    assert_eq!(r.b.current(), Page::Untagged);
    r.release();
    assert!(side(&r)[2].3, "marked as the page on show");
    let (kind, title, meta) = page_head(&r);
    assert_eq!((kind.as_str(), title.as_str()), ("Tag", "Untagged"));
    assert!(meta.starts_with("2 notes"), "{meta}");
    let (_, _) = (row_of_note(&r, "a.md"), row_of_note(&r, "b.md"));
    assert!(r.b.model().rows().iter().all(|x| x.rel_path.as_deref() != Some(Path::new("t.md"))));
    let heads = r.b.model().rows().iter().filter(|x| x.kind == RowKind::DayHead).count();
    assert_eq!(heads, 2, "a head per day, as on a Tag page");
}
