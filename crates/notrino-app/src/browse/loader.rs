//! The browse window's worker (thread `notrino-browse`): every index query, block parse, link resolution and picture
//! lookup for a page runs here, so the window's main thread never waits on the index or the notes folder. Each reply
//! carries its request's `gen`; the window drops one older than its newest request of that kind.

use std::cell::{OnceCell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};

use chrono::{Datelike, Days, Local, Months, NaiveDate, Utc};
use notrino_core::blocks::{appended_section, parse_blocks, Block, NoteBlocks};
use notrino_core::index::{AppCount, DayKind, Index, IndexError, PageNote, PageQuery, SearchContext, Seek};
use notrino_core::links::{self, RawLink, Resolved};
use notrino_core::note::{capture_day, NoteRef};
use notrino_core::projects::{files_of, Candidate, ProjectRule, ProjectSet, PROJECTS_DIR};
use notrino_core::store::NoteStore;
use notrino_core::syncer::{Choice, MergedItem};

use super::conflicts::CONFLICTS;
use super::deleted::RECENTLY_DELETED;
use super::model::{Item, LoadedNote, PageData, Picture, CHUNK, DIGEST_DAYS, DIGEST_LINES};
use super::nav::Page;
use crate::appstate::AppState;
use crate::error::{AppError, Cause, Op};
use crate::linkpick::{self, PickRow, Sources};
use crate::panel::picture_lines::{label, picture_of, PLACEHOLDER_PX};
use crate::platform::Permission;
use crate::service::{NoteSummaryDto, SearchHitDto, TagCountDto};

/// A page request unanswered after this long keeps the page on screen and shows one blocked line (`ctl`).
pub const SLOW_MS: u64 = 1500;

/// `tag_on`: a preview's banner checkbox is on (the candidate's tag arm is in the preview's query and its heat map).
#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    Page { gen: u64, page: Page, seek: Seek, today: NaiveDate, tag_on: bool },
    Sidebar { gen: u64, page: Page, month: NaiveDate, today: NaiveDate, tag_on: bool },
    /// One note again, as a page lists it under its own day.
    Note { gen: u64, rel: PathBuf },
    /// One note's row on `page` again, after a save (`load_row`).
    Row { gen: u64, rel: PathBuf, page: Page, today: NaiveDate, tag_on: bool },
    /// The notes that link to the selected block's ("Linked from").
    Backlinks { gen: u64, rel: PathBuf },
    /// The jump box's rows for `query`.
    Jump { gen: u64, query: String, today: NaiveDate },
    /// The link picker's rows for `query`, typed in the block being edited: `link` counts link queries, and the
    /// sources load once per link query (`serve`'s `picks`).
    Pick { gen: u64, link: u64, query: String, today: NaiveDate },
    /// What renaming the tag `old` (a key) to a name whose key is `new_key` would touch (`rename_counts`).
    RenameCount { gen: u64, old: String, new_key: String },
    /// What a bulk change on `page` would touch: its notes and their tags (`bulk_counts`).
    BulkCount { gen: u64, page: Page, today: NaiveDate },
    /// Opens a picture full size; no reply.
    Preview { path: PathBuf },
}

/// A page's data comes boxed: it is by far the largest reply.
#[derive(Debug)]
pub enum Reply {
    Page { gen: u64, page: Page, seek: Seek, data: Result<Box<PageData>, AppError> },
    Sidebar { gen: u64, data: Result<SidebarData, AppError> },
    /// `None`: the index doesn't list the note.
    Note { gen: u64, rel: PathBuf, note: Result<Option<LoadedNote>, AppError> },
    /// The note as `page` lists it (`None`: the index doesn't list it), and whether it still belongs on `page`.
    Row { gen: u64, rel: PathBuf, page: Page, note: Result<Option<LoadedNote>, AppError>, on_page: bool },
    /// Empty on an index error (logged).
    Backlinks { gen: u64, rel: PathBuf, notes: Vec<NoteSummaryDto> },
    /// Pages first (`linkpick::candidates`, no notes), then the notes the search finds that fit: `linkpick::MAX_ROWS`
    /// rows in all. Only the day rows on an index error (logged).
    Jump { gen: u64, rows: Vec<PickRow>, notes: Vec<SearchHitDto> },
    /// The link picker's rows (`linkpick::candidates`); none when its sources couldn't load (logged).
    Pick { gen: u64, rows: Vec<PickRow> },
    /// The notes a tag rename rewrites, and those that have the new tag already (`rename_counts`).
    RenameCount { gen: u64, counts: Result<(usize, usize), AppError> },
    /// The notes a bulk change on the page would touch, and their tags (`bulk_counts`).
    BulkCount { gen: u64, counts: Result<BulkCounts, AppError> },
}

/// What the sidebar shows: the heat map's counts (the month on show, the last 90 days for its quantiles, the six-month
/// strip's days), the projects (each with its page's count) and the suggestions, the tags and apps, how many notes have no tag, how many choices
/// and duplicates wait on the Conflicts page, how many notes wait in Recently Deleted, and the index's health line.
/// `titles_denied`: Screen Recording isn't granted, so no window titles are captured (and nothing is suggested).
#[derive(Clone, Debug, Default)]
pub struct SidebarData {
    pub month: Vec<(NaiveDate, u32)>,
    pub ninety: Vec<(NaiveDate, u32)>,
    pub strip: Vec<(NaiveDate, u32)>,
    pub projects: Vec<(ProjectRule, u32)>,
    pub suggestions: Vec<Candidate>,
    pub titles_denied: bool,
    pub tags: Vec<TagCountDto>,
    pub apps: Vec<AppCount>,
    pub untagged: u32,
    pub conflicts: u32,
    pub deleted: u32,
    pub health: Option<String>,
}

/// What a bulk change on a page would touch: how many notes the page lists in full (`page_refs`), and the tags those
/// notes have, by exact key (`Index::tags_among`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BulkCounts {
    pub total: usize,
    pub tags: Vec<TagCountDto>,
}

/// What the Conflicts page lists, each with its note's title: the copies waiting for a choice, each `Choice` whole as
/// it was read (Save writes what the page showed); the duplicates, as (duplicate, note, title); and the automatic
/// merges of the last `MERGES_KEEP_DAYS` days, newest first.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ConflictsData {
    pub choices: Vec<(Choice, String)>,
    pub duplicates: Vec<(PathBuf, PathBuf, String)>,
    pub merged: Vec<(MergedItem, String)>,
}

/// Where the browse window's requests go: a thread of their own (`spawn`), or, in tests, the caller's (`inline`).
pub struct Loader {
    send: Box<dyn Fn(Request)>,
    /// Ends the thread once its queue is empty (`spawn`); nothing for `inline`.
    close: Box<dyn Fn()>,
}

/// The requests waiting for the thread, and whether the loader is gone.
#[derive(Default)]
struct Queue {
    requests: VecDeque<Request>,
    closed: bool,
}

/// Queues `r`. A page, jump box, link picker, rename count or bulk count request replaces one of its kind still waiting
/// (only the newest is shown: a stale one never runs); a preview goes ahead of everything waiting but earlier previews
/// (opening a picture never waits behind page loads).
fn enqueue(q: &mut VecDeque<Request>, r: Request) {
    match r {
        Request::Page { .. }
        | Request::Jump { .. }
        | Request::Pick { .. }
        | Request::RenameCount { .. }
        | Request::BulkCount { .. } => {
            q.retain(|x| std::mem::discriminant(x) != std::mem::discriminant(&r));
            q.push_back(r);
        }
        Request::Preview { .. } => {
            let at = q.iter().take_while(|x| matches!(x, Request::Preview { .. })).count();
            q.insert(at, r);
        }
        _ => q.push_back(r),
    }
}

impl Loader {
    /// The thread `notrino-browse`, serving requests in order (`enqueue`). `preview` opens a picture full size
    /// (`platform::preview` in the app); `deliver` gets each reply on that thread (the caller hops to its own). The
    /// thread holds the state weakly, and ends with it or when the loader is dropped.
    pub fn spawn(st: Arc<AppState>, preview: impl Fn(&Path) + Send + 'static, deliver: impl Fn(Reply) + Send + 'static) -> Loader {
        let shared = Arc::new((Mutex::new(Queue::default()), Condvar::new()));
        let weak = Arc::downgrade(&st);
        let queue = shared.clone();
        std::thread::Builder::new()
            .name("notrino-browse".into())
            .spawn(move || {
                let (lock, ready) = &*queue;
                let picks = RefCell::new(None);
                loop {
                    let r = {
                        let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            if let Some(r) = q.requests.pop_front() {
                                break r;
                            }
                            if q.closed {
                                return;
                            }
                            q = ready.wait(q).unwrap_or_else(|e| e.into_inner());
                        }
                    };
                    let Some(st) = weak.upgrade() else { return };
                    // Past `loaded`'s own guard (a reply, a preview, backlinks, the jump box), a panic costs that
                    // request, not the window's later ones.
                    if catch_unwind(AssertUnwindSafe(|| serve(&st, r, &picks, &preview, &deliver))).is_err() {
                        log::warn!("browse: a request panicked");
                    }
                }
            })
            .expect("start the browse window's thread");
        let closer = shared.clone();
        Loader {
            send: Box::new(move |r| {
                let (lock, ready) = &*shared;
                enqueue(&mut lock.lock().unwrap_or_else(|e| e.into_inner()).requests, r);
                ready.notify_one();
            }),
            close: Box::new(move || {
                let (lock, ready) = &*closer;
                lock.lock().unwrap_or_else(|e| e.into_inner()).closed = true;
                ready.notify_one();
            }),
        }
    }

    /// A loader that serves each request inside `request`, on the caller's thread: for tests only, as the app's main
    /// thread never loads a page.
    #[cfg(any(test, feature = "test-support"))]
    pub fn inline(st: Arc<AppState>, preview: impl Fn(&Path) + 'static, deliver: impl Fn(Reply) + 'static) -> Loader {
        let picks = RefCell::new(None);
        Loader { send: Box::new(move |r| serve(&st, r, &picks, &preview, &deliver)), close: Box::new(|| {}) }
    }

    pub fn request(&self, r: Request) {
        (self.send)(r)
    }
}

impl Drop for Loader {
    fn drop(&mut self) {
        (self.close)();
    }
}

/// The link query the link picker's sources were last loaded for (`Request::Pick`), and those sources (`None`: the load
/// failed, and isn't tried again for that query).
type Picks = RefCell<Option<(u64, Option<Sources>)>>;

/// Serves `r`, delivering its reply. `picks` is what the link picker searches, kept between requests by the caller.
fn serve(st: &AppState, r: Request, picks: &Picks, preview: &dyn Fn(&Path), deliver: &dyn Fn(Reply)) {
    match r {
        Request::Page { gen, page, seek, today, tag_on } => {
            let data = loaded(|| load_page(st, &page, &seek, today, tag_on)).map(Box::new);
            deliver(Reply::Page { gen, page, seek, data });
        }
        Request::Sidebar { gen, page, month, today, tag_on } => {
            deliver(Reply::Sidebar { gen, data: loaded(|| load_sidebar(st, &page, month, today, tag_on)) });
        }
        Request::Note { gen, rel } => {
            let note = loaded(|| load_note(st, &rel));
            deliver(Reply::Note { gen, rel, note });
        }
        Request::Row { gen, rel, page, today, tag_on } => {
            let (note, on_page) = match loaded(|| load_row(st, &rel, &page, today, tag_on)) {
                Ok((note, on_page)) => (Ok(note), on_page),
                Err(e) => (Err(e), false),
            };
            deliver(Reply::Row { gen, rel, page, note, on_page });
        }
        Request::Backlinks { gen, rel } => {
            let notes = st.with_reader(|ix| ix.backlinks(&rel)).unwrap_or_else(|e| {
                log::warn!("browse backlinks of {}: {e}", rel.display());
                Vec::new()
            });
            deliver(Reply::Backlinks { gen, rel, notes: notes.iter().map(Into::into).collect() });
        }
        Request::Jump { gen, query, today } => {
            let (rows, notes) = jump(st, &query, today);
            deliver(Reply::Jump { gen, rows, notes });
        }
        Request::Pick { gen, link, query, today } => {
            let rows = pick_rows(st, picks, link, &query, today);
            deliver(Reply::Pick { gen, rows });
        }
        Request::RenameCount { gen, old, new_key } => {
            deliver(Reply::RenameCount { gen, counts: loaded(|| rename_counts(st, &old, &new_key)) });
        }
        Request::BulkCount { gen, page, today } => {
            deliver(Reply::BulkCount { gen, counts: loaded(|| bulk_counts(st, &page, today)) });
        }
        Request::Preview { path } => preview(&path),
    }
}

/// What renaming the tag `old` (a key) to a name whose key is `new_key` touches: the notes it rewrites
/// (`Index::notes_for_tag_rename`), and the notes that have the new tag already, which it merges into (`notes_tagged`;
/// none when the key stays: a change of case only).
fn rename_counts(st: &AppState, old: &str, new_key: &str) -> Result<(usize, usize), AppError> {
    st.with_reader(|ix| {
        let notes = ix.notes_for_tag_rename(old)?.len();
        let merge = if new_key == old { 0 } else { ix.notes_tagged(new_key)?.len() };
        Ok((notes, merge))
    })
    .map_err(page_error)
}

/// The notes `page` lists in full (a search: every match; else its `page_query`; none for a page without one), newest
/// first, on the project set as last read (`projects::current`). Read under `with_reader`.
pub fn page_refs(st: &AppState, page: &Page, today: NaiveDate) -> Result<Vec<NoteRef>, AppError> {
    let set = crate::projects::current(st);
    st.with_reader(|ix| match page {
        Page::Search(q) => ix.search_refs(q, &SearchContext { today, projects: set.rules.clone() }),
        _ => page_query(page, today, &set, None, false).map_or(Ok(Vec::new()), |q| ix.page_refs(&q)),
    })
    .map_err(page_error)
}

/// What a bulk change on `page` would touch (`BulkCounts`): its notes in full (`page_refs`), and the tags they have.
pub(crate) fn bulk_counts(st: &AppState, page: &Page, today: NaiveDate) -> Result<BulkCounts, AppError> {
    let notes = page_refs(st, page, today)?;
    let tags = st.with_reader(|ix| ix.tags_among(&notes)).map_err(page_error)?;
    Ok(BulkCounts { total: notes.len(), tags: tags.iter().map(Into::into).collect() })
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    /// How many times the link picker's sources were loaded on this thread.
    static SOURCE_LOADS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// The link picker's sources fail to load on this thread.
    static SOURCES_FAIL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// `linkpick::load_sources`; in tests counted, and failing when `SOURCES_FAIL` says so.
fn load_sources(st: &AppState) -> Result<Sources, AppError> {
    #[cfg(any(test, feature = "test-support"))]
    {
        SOURCE_LOADS.with(|n| n.set(n.get() + 1));
        if SOURCES_FAIL.with(std::cell::Cell::get) {
            return Err(AppError::new(Op::BrowsePage, Cause::Other).because("an injected failure (expected)"));
        }
    }
    linkpick::load_sources(st)
}

/// The link picker's rows for `query` (`linkpick::candidates`): from the sources loaded for link query `link`, loaded
/// now when they were loaded for another one (`linkpick::load_sources`), and past their pool the notes this query text
/// finds (`linkpick::top_up`). A load that fails is logged once and answers no rows for the rest of that link query; a
/// failed top-up is logged and answers from the pool.
fn pick_rows(st: &AppState, picks: &Picks, link: u64, query: &str, today: NaiveDate) -> Vec<PickRow> {
    let mut held = picks.borrow_mut();
    if held.as_ref().is_none_or(|(l, _)| *l != link) {
        let src = load_sources(st).map_err(|e| log::warn!("link picker: {e}")).ok();
        *held = Some((link, src));
    }
    let Some((_, Some(src))) = held.as_mut() else { return Vec::new() };
    if let Err(e) = linkpick::top_up(st, src, query) {
        log::warn!("link picker: {e}");
    }
    linkpick::candidates(src, query, today)
}

/// `load`, its error logged. One that panics is the page error too: its request still gets its reply, so the window
/// never waits for one that won't come (and never calls a broken load a stalled folder).
fn loaded<T>(load: impl FnOnce() -> Result<T, AppError>) -> Result<T, AppError> {
    let r = catch_unwind(AssertUnwindSafe(|| {
        #[cfg(any(test, feature = "test-support"))]
        if PANIC_NEXT.with(|p| p.replace(false)) {
            panic!("an injected panic in a page load (expected)");
        }
        load()
    }))
    .unwrap_or_else(|_| Err(AppError::new(Op::BrowsePage, Cause::Other).because("the load panicked")));
    if let Err(e) = &r {
        log::warn!("{e}");
    }
    r
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    /// The next page, sidebar or note load on this thread panics.
    static PANIC_NEXT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// An index failure, as the browse window words it.
fn page_error(e: IndexError) -> AppError {
    AppError::new(Op::BrowsePage, Cause::Other).because(e)
}

/// The page `page`, its stream from `seek` (a preview's with its tag arm when `tag_on`), as the window shows it, on the
/// project set as last read (`projects::current`); the Conflicts page, what it lists (`load_conflicts`); Recently
/// Deleted, the notes waiting there (`recently_deleted::load`: no index query). Its queries run under `with_reader`
/// (a write held on the index never holds them up; a damaged index is rebuilt once and they run again); its notes'
/// pictures are found and measured, and a Project page's rule file found, after the reader's lock is let go. A preview
/// of a name a rule now matches (P28: it arrived by sync) carries only that rule, and nothing is queried: the window
/// turns it into the project's page.
pub fn load_page(st: &AppState, page: &Page, seek: &Seek, today: NaiveDate, tag_on: bool) -> Result<PageData, AppError> {
    if *page == Page::Conflicts {
        return Ok(PageData { conflicts: load_conflicts(st)?, rebuilding: st.index_progress.get(), ..Default::default() });
    }
    if *page == Page::Deleted {
        let deleted = crate::recently_deleted::load(st, Utc::now())?;
        return Ok(PageData { deleted, rebuilding: st.index_progress.get(), ..Default::default() });
    }
    let set = crate::projects::current(st);
    if let Page::Suggested(name) = page {
        let key = links::name_key(name);
        if let Some(rule) = set.rules.iter().find(|r| r.matches == key) {
            return Ok(PageData { rule: Some(rule.clone()), ..Default::default() });
        }
    }
    let read = st.with_reader(|ix| read_page(ix, page, seek, today, &set, tag_on)).map_err(page_error)?;
    let root = st.store.root();
    let pictures = Pictures::new(&st.store);
    let load = |notes: Vec<Unread>| notes.into_iter().map(|n| pictures.load(n)).collect();
    Ok(PageData {
        notes: load(read.notes),
        added_later: load(read.added_later),
        pinned: load(read.pinned),
        rebuilding: st.index_progress.get(),
        shortcut: crate::hotkey::display(&st.settings.get().hotkey),
        rule_file: read.data.rule.as_ref().map(|r| rule_file(root, r)),
        ..read.data
    })
}

/// The file holding `rule` (the first of `projects::files_of`), else the folder of rule files: what "Reveal rule file"
/// shows. Found here, off the main thread.
fn rule_file(root: &Path, rule: &ProjectRule) -> PathBuf {
    let first = files_of(root, rule).unwrap_or_else(|e| {
        log::warn!("the rule file of project {} couldn't be found: {e}", rule.slug);
        Vec::new()
    });
    root.join(first.into_iter().next().unwrap_or_else(|| links::from_slash_path(PROJECTS_DIR)))
}

/// The note at `rel` as a page lists it (under its own day, its whole body), or `None` when the index doesn't list it.
pub fn load_note(st: &AppState, rel: &Path) -> Result<Option<LoadedNote>, AppError> {
    let read = st.with_reader(|ix| unread(ix, ix.page_notes(&[rel.to_path_buf()])?)).map_err(page_error)?;
    let pictures = Pictures::new(&st.store);
    Ok(read.into_iter().next().map(|n| pictures.load(n)))
}

/// The note at `rel` as `page` lists it now, and whether it still belongs there (a save may have taken it off): pinned
/// to the page's address, as the page's pins list it (its whole note under its own day); else as the page's own query
/// lists it (`Index::page_note`: its day and kind there, an appended note's section); else under its own day, still on
/// the page when the page is a day it was written after and links to ("Added later"), or on a Search page (its rank
/// isn't asked again). `None`: the index doesn't list it.
pub fn load_row(st: &AppState, rel: &Path, page: &Page, today: NaiveDate, tag_on: bool) -> Result<(Option<LoadedNote>, bool), AppError> {
    let set = crate::projects::current(st);
    let read = st
        .with_reader(|ix| {
            let Some(n) = ix.page_notes(&[rel.to_path_buf()])?.into_iter().next() else { return Ok(None) };
            let uri = page.uri(today);
            if uri.as_ref().is_some_and(|u| n.pins.contains(&u.to_uri())) {
                return Ok(Some((unread(ix, vec![n])?, true)));
            }
            let q = page_query(page, today, &set, candidate_of(ix, page)?.as_ref(), tag_on);
            if let Some(n) = q.map(|q| ix.page_note(&q, rel)).transpose()?.flatten() {
                return Ok(Some((unread(ix, vec![n])?, true)));
            }
            let later = match (page, &uri) {
                (Page::Day(d), Some(u)) => capture_day(&n.note.created) > *d && ix.linked_here(u)?.iter().any(|l| l.rel_path == rel),
                _ => false,
            };
            let on_page = later || matches!(page, Page::Search(_));
            Ok(Some((unread(ix, vec![n])?, on_page)))
        })
        .map_err(page_error)?;
    let Some((notes, on_page)) = read else { return Ok((None, false)) };
    let pictures = Pictures::new(&st.store);
    Ok((notes.into_iter().next().map(|n| pictures.load(n)), on_page))
}

/// The sidebar beside `page`, its heat map on the month of `month`: counts of the page's notes on a Tag, App or Project
/// page or a preview (its tag arm when `tag_on`; none for a project no rule has, or a preview of nothing), of every
/// note otherwise. The projects are those last read (`projects::current`), each counted as its page; the suggestions
/// are the candidates no rule or dismissed name covers (`Index::project_candidates`: a rule's match shadows, a dismissed
/// name doesn't), none before the rule files are first read (`projects::loaded`), and none without Screen Recording
/// (asked here, off the main thread). Conflicts counts the copies waiting for a choice and the duplicates; Recently
/// Deleted, the notes waiting there (`recently_deleted::count`, outside the reader's lock).
pub fn load_sidebar(st: &AppState, page: &Page, month: NaiveDate, today: NaiveDate, tag_on: bool) -> Result<SidebarData, AppError> {
    let loaded = crate::projects::loaded(st);
    let set = loaded.clone().unwrap_or_default();
    let confirmed: Vec<String> = set.rules.iter().map(|r| r.matches.clone()).collect();
    let titles_denied = st.capturer.permission() != Permission::Granted;
    let first = month.with_day(1).unwrap_or(month);
    let last = first.checked_add_months(Months::new(1)).and_then(|d| d.pred_opt()).unwrap_or(first);
    let back = |n: u64| today.checked_sub_days(Days::new(n)).unwrap_or(NaiveDate::MIN);
    let choices = st.syncer.choice_count();
    let data = st
        .with_reader(|ix| {
            let q = match page {
                Page::Tag(_) | Page::App(_) | Page::Project(_) | Page::Untagged | Page::Suggested(_) => {
                    page_query(page, today, &set, candidate_of(ix, page)?.as_ref(), tag_on)
                }
                Page::Today | Page::Day(_) | Page::Search(_) | Page::Conflicts | Page::Deleted => Some(PageQuery::All),
            };
            let heat = |from: NaiveDate, to: NaiveDate| q.as_ref().map_or(Ok(Vec::new()), |q| ix.heat(q, from, to));
            let count = |r: &ProjectRule| -> Result<_, IndexError> {
                Ok((r.clone(), ix.page_stats(&PageQuery::Project(r.clone()))?.count))
            };
            Ok(SidebarData {
                month: heat(first, last)?,
                ninety: heat(back(89), today)?,
                strip: heat(back(181), today)?,
                projects: set.rules.iter().map(count).collect::<Result<_, _>>()?,
                suggestions: if titles_denied || loaded.is_none() {
                    Vec::new()
                } else {
                    ix.project_candidates(&confirmed, &set.dismissed)?
                },
                titles_denied,
                tags: ix.tags()?.iter().map(Into::into).collect(),
                apps: ix.apps()?,
                untagged: ix.page_stats(&PageQuery::Untagged)?.count,
                conflicts: u32::try_from(choices + ix.duplicates()?.len()).unwrap_or(u32::MAX),
                deleted: 0,
                health: None,
            })
        })
        .map_err(page_error)?;
    Ok(SidebarData { deleted: crate::recently_deleted::count(st), health: st.health.line(), ..data })
}

/// What the Conflicts page lists: the engine's choices and its recent merges (whose Undo reads each note's file: here,
/// off the main thread), and the index's duplicates, each with its note's title (`titles`).
fn load_conflicts(st: &AppState) -> Result<ConflictsData, AppError> {
    let choices = st.syncer.choices();
    let merged = st.syncer.merged(Local::now().timestamp_millis());
    let (duplicates, titles) = st
        .with_reader(|ix| {
            let duplicates = ix.duplicates()?;
            let dup_notes = duplicates.iter().map(|(_, n)| n);
            let titles = titles(ix, choices.iter().map(|c| &c.note).chain(dup_notes).chain(merged.iter().map(|m| &m.note)))?;
            Ok((duplicates, titles))
        })
        .map_err(page_error)?;
    let title = |rel: &Path| match titles.get(rel) {
        Some(t) if !t.is_empty() => t.clone(),
        _ => rel.file_stem().unwrap_or_default().to_string_lossy().into_owned(),
    };
    Ok(ConflictsData {
        choices: choices.into_iter().map(|c| { let t = title(&c.note); (c, t) }).collect(),
        duplicates: duplicates.into_iter().map(|(dup, note)| { let t = title(&note); (dup, note, t) }).collect(),
        merged: merged.into_iter().map(|m| { let t = title(&m.note); (m, t) }).collect(),
    })
}

/// The first lines the index lists for `notes`, by path; a note it doesn't list has none (`load_conflicts` names it by
/// its file).
fn titles<'a>(ix: &Index, notes: impl Iterator<Item = &'a PathBuf>) -> Result<HashMap<PathBuf, String>, IndexError> {
    let mut rels: Vec<PathBuf> = notes.cloned().collect();
    rels.sort();
    rels.dedup();
    Ok(ix.page_notes(&rels)?.into_iter().map(|p| (p.note.rel_path, p.note.first_line)).collect())
}

/// The jump box's rows for `query`, `linkpick::MAX_ROWS` in all: the pages it names (days, tags, apps, projects;
/// `linkpick::candidates` without notes), then the notes the search finds that fit. On an index error, only the days
/// (logged).
fn jump(st: &AppState, query: &str, today: NaiveDate) -> (Vec<PickRow>, Vec<SearchHitDto>) {
    let ctx = SearchContext { today, projects: crate::projects::current(st).rules.clone() };
    let read = st.with_reader(|ix| Ok((ix.tags()?, ix.apps()?, ix.search_in(query, &ctx, linkpick::MAX_ROWS)?)));
    let (tags, apps, hits) = read.unwrap_or_else(|e| {
        log::warn!("browse jump: {e}");
        Default::default()
    });
    let src = Sources { tags: tags.iter().map(Into::into).collect(), apps, projects: crate::projects::pick_list(st), ..Default::default() };
    let pages = linkpick::candidates(&src, query, today);
    let fit = linkpick::MAX_ROWS.saturating_sub(pages.len());
    (pages, hits.iter().take(fit).map(Into::into).collect())
}

/// A page as the index gives it: all but its notes' items, which take file reads.
struct IndexPage {
    data: PageData,
    notes: Vec<Unread>,
    added_later: Vec<Unread>,
    pinned: Vec<Unread>,
}

/// A note before its file reads: its day's section when it is listed as appended to (`None`: its whole body), and the
/// links in what it shows.
struct Unread {
    page: PageNote,
    section: Option<String>,
    links: Vec<(RawLink, Resolved)>,
}

fn read_page(ix: &Index, page: &Page, seek: &Seek, today: NaiveDate, set: &ProjectSet, tag_on: bool) -> Result<IndexPage, IndexError> {
    let mut data = PageData { total_notes: ix.page_stats(&PageQuery::All)?.count, title: title(ix, page, today)?, ..Default::default() };
    // A Project page's rule, a preview's candidate: the header's name and apps (P32).
    data.rule = match page {
        Page::Project(slug) => set.by_slug(slug).cloned(),
        _ => None,
    };
    data.candidate = candidate_of(ix, page)?;
    let named = match (&data.rule, &data.candidate) {
        (Some(r), _) => Some((&r.name, &r.bundles)),
        (None, Some(c)) => Some((&c.name, &c.bundles)),
        (None, None) => None,
    };
    if let Some((name, bundles)) = named {
        (data.title, data.apps) = (name.clone(), app_names(ix, bundles)?);
    }
    let notes = match (page, page_query(page, today, set, data.candidate.as_ref(), tag_on)) {
        // Loaded once, in rank order: the best `CHUNK` matches; its count and range are every match's.
        (Page::Search(q), _) => {
            let ctx = SearchContext { today, projects: set.rules.clone() };
            let rels: Vec<PathBuf> = ix.search_in(q, &ctx, CHUNK)?.into_iter().map(|h| h.note.rel_path).collect();
            data.stats = ix.search_stats_in(q, &ctx)?;
            ix.page_notes(&rels)?
        }
        (_, Some(q)) => {
            data.stats = ix.page_stats(&q)?;
            let (notes, older, newer) = chunk(ix, &q, seek)?;
            (data.has_older, data.has_newer) = (older, newer);
            notes
        }
        // A project no rule has, a preview of nothing: an empty page.
        (_, None) => Vec::new(),
    };
    if *page == Page::Today {
        data.digest = ix.recent_days(today, DIGEST_DAYS, DIGEST_LINES)?;
    }
    // P43: the notes pinned to the page's address come first, oldest first, each its whole note under its own day; they
    // aren't listed again anywhere on the page. Only a load from the top or a date jump carries them: a chunk at either
    // end only leaves them out.
    let pinned_rels = match page.uri(today) {
        Some(uri) => ix.pinned(&uri)?,
        None => Vec::new(),
    };
    let pinned = match seek {
        Seek::Newest | Seek::From(_) => ix.page_notes(&pinned_rels)?,
        Seek::Before(_) | Seek::After(_) => Vec::new(),
    };
    let is_pinned = |rel: &Path| pinned_rels.iter().any(|p| p == rel);
    let notes: Vec<PageNote> = notes.into_iter().filter(|n| !is_pinned(&n.note.rel_path)).collect();
    // P9: a Project page's stream lists the notes linking to it (chunk by chunk): none again under "Linked here".
    let linking = match page.uri(today) {
        Some(uri) if !matches!(page, Page::Project(_)) => ix.linked_here(&uri)?,
        _ => Vec::new(),
    };
    // A Day page lists the notes written later that link to it under "Added later", each under its own day; a note is
    // never listed twice.
    let on_page = |rel: &Path| notes.iter().any(|n| n.note.rel_path == rel) || is_pinned(rel);
    let later: Vec<PathBuf> = match page {
        Page::Day(d) => linking.iter().filter(|n| capture_day(&n.created) > *d && !on_page(&n.rel_path)).map(|n| n.rel_path.clone()).collect(),
        _ => Vec::new(),
    };
    let later = ix.page_notes(&later)?;
    let shown: HashSet<&Path> = notes.iter().chain(&later).map(|n| n.note.rel_path.as_path()).collect();
    let listed = |rel: &Path| shown.contains(rel) || is_pinned(rel);
    data.linked_here = linking.into_iter().filter(|n| !listed(&n.rel_path)).collect();
    Ok(IndexPage { data, notes: unread(ix, notes)?, added_later: unread(ix, later)?, pinned: unread(ix, pinned)? })
}

/// The query `page` lists: a project's, its rule's in `set`; a preview's, the rule "Make a project" would write for its
/// candidate `c` (P25: without a slug, so nothing links to it), its tag arm when `tag_on`. A search has none, nor have
/// a project no rule in `set` has and a preview of no candidate.
fn page_query(page: &Page, today: NaiveDate, set: &ProjectSet, c: Option<&Candidate>, tag_on: bool) -> Option<PageQuery> {
    match page {
        Page::Today => Some(PageQuery::Day(today)),
        Page::Day(d) => Some(PageQuery::Day(*d)),
        Page::Tag(k) => Some(PageQuery::Tag(k.clone())),
        Page::App(k) => Some(PageQuery::App(k.clone())),
        Page::Untagged => Some(PageQuery::Untagged),
        Page::Project(slug) => set.by_slug(slug).cloned().map(PageQuery::Project),
        Page::Suggested(_) => {
            c.map(|c| PageQuery::Project(ProjectRule { slug: String::new(), ..crate::projects::rule_for(c, tag_on, set) }))
        }
        Page::Search(_) | Page::Conflicts | Page::Deleted => None,
    }
}

/// A preview's candidate (`Index::candidate`, whatever the thresholds); none on any other page.
fn candidate_of(ix: &Index, page: &Page) -> Result<Option<Candidate>, IndexError> {
    match page {
        Page::Suggested(name) => ix.candidate(name),
        _ => Ok(None),
    }
}

/// The apps `bundles` name, by display name (`Index::apps`; a bundle no note has, by its id), sorted, each once.
fn app_names(ix: &Index, bundles: &[String]) -> Result<Vec<String>, IndexError> {
    if bundles.is_empty() {
        return Ok(Vec::new());
    }
    let apps = ix.apps()?;
    let display = |b: &String| apps.iter().find(|a| a.key == *b).map_or_else(|| b.clone(), |a| a.display.clone());
    let mut names: Vec<String> = bundles.iter().map(display).collect();
    names.sort();
    names.dedup();
    Ok(names)
}

/// The page's chunk from `seek`, `CHUNK` notes at most, newest first, and whether notes older and newer than it exist.
/// The way it reads, one more is asked for; the other way, one past its end (`Newest` has none newer).
fn chunk(ix: &Index, q: &PageQuery, seek: &Seek) -> Result<(Vec<PageNote>, bool, bool), IndexError> {
    let mut notes = ix.page(q, seek, CHUNK + 1)?;
    let more = notes.len() > CHUNK;
    if more {
        match seek {
            // The nearest newer notes, still newest first: the one past the chunk is the first.
            Seek::After(_) => {
                notes.remove(0);
            }
            _ => notes.truncate(CHUNK),
        }
    }
    // With nothing loaded, every note on the page is past it.
    let past = |s: Option<Seek>| Ok::<_, IndexError>(!ix.page(q, &s.unwrap_or(Seek::Newest), 1)?.is_empty());
    Ok(match seek {
        Seek::Newest => (notes, more, false),
        Seek::After(_) => {
            let older = past(notes.last().map(|n| Seek::Before(n.cursor())))?;
            (notes, older, more)
        }
        Seek::Before(_) | Seek::From(_) => {
            let newer = past(notes.first().map(|n| Seek::After(n.cursor())))?;
            (notes, more, newer)
        }
    })
}

/// The page's name for its header: a tag's or an app's display, else the page's key (`read_page` names a project and
/// a preview).
fn title(ix: &Index, page: &Page, today: NaiveDate) -> Result<String, IndexError> {
    Ok(match page {
        Page::Tag(k) => ix.tags()?.into_iter().find(|t| t.key == *k).map_or_else(|| k.clone(), |t| t.display),
        Page::App(k) => ix.apps()?.into_iter().find(|a| a.key == *k).map_or_else(|| k.clone(), |a| a.display),
        Page::Project(k) | Page::Suggested(k) | Page::Search(k) => k.clone(),
        Page::Untagged => "Untagged".into(),
        Page::Conflicts => CONFLICTS.into(),
        Page::Deleted => RECENTLY_DELETED.into(),
        Page::Today => today.to_string(),
        Page::Day(d) => d.to_string(),
    })
}

/// Each of `notes` with its links: an appended note's are those of its day's section, which is all it shows; the
/// others' are the whole note's (`links_from`). An embed that resolves to no note (a picture, a missing file) is
/// drawn at its place or shows as its line: it gets no chip.
fn unread(ix: &Index, notes: Vec<PageNote>) -> Result<Vec<Unread>, IndexError> {
    notes
        .into_iter()
        .map(|page| {
            let rel = &page.note.rel_path;
            let section = match page.kind {
                DayKind::Appended => appended_section(&page.body, page.day),
                DayKind::Created => None,
            };
            let raw = match &section {
                Some(s) => links::extract(rel, s),
                None => ix.links_from(rel)?,
            };
            let mut links = Vec::with_capacity(raw.len());
            for link in raw {
                let to = ix.resolve_link(rel, &link)?;
                if !(link.embed && to == Resolved::Unresolved) {
                    links.push((link, to));
                }
            }
            Ok(Unread { page, section, links })
        })
        .collect()
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    /// How many times a page load on this thread read Obsidian's attachment folder.
    static ATTACHMENT_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The pictures of one load, in `store`'s notes folder: Obsidian's attachment folder is read at most once for it, and
/// only for a picture named without a folder (as the panel reads it once per opening).
struct Pictures<'a> {
    store: &'a NoteStore,
    attachments: OnceCell<Option<String>>,
}

impl<'a> Pictures<'a> {
    fn new(store: &'a NoteStore) -> Self {
        Pictures { store, attachments: OnceCell::new() }
    }

    /// `n` with its items: what it shows as blocks (`parse_blocks`, its title a line apart), each line the panel shows
    /// as a picture (`picture_of`, call for call: a file that resolves and whose header reads) a `Picture` of the size
    /// read, every other line text. A picture still in the cloud (`NoteStore::is_stand_in`) is never read: it is a
    /// `Picture` `in_cloud`, of `PLACEHOLDER_PX`, until its thumbnail arrives (`PageModel::size_placeholder`). These
    /// are the page's only file reads.
    fn load(&self, n: Unread) -> LoadedNote {
        let rel = n.page.note.rel_path.as_path();
        // Each picture's size as its one header read gave it: a second read could fail after the first passed.
        let sizes = RefCell::new(HashMap::new());
        let classify = |line: &str| {
            #[cfg(any(test, feature = "test-support"))]
            let unread = self.attachments.get().is_none();
            let found = picture_of(self.store.root(), rel, line, &self.attachments, &|p| self.store.is_stand_in(p));
            #[cfg(any(test, feature = "test-support"))]
            if unread && self.attachments.get().is_some() {
                ATTACHMENT_READS.with(|r| r.set(r.get() + 1));
            }
            let (pic, path, size) = found?;
            sizes.borrow_mut().insert(path.clone(), size);
            Some((pic, path))
        };
        let text = n.section.as_deref().unwrap_or(&n.page.body);
        let NoteBlocks { blocks, titled } = parse_blocks(text, &classify);
        let items = blocks
            .into_iter()
            .map(|b| match b {
                Block::Line(l) => Item::Line(l),
                Block::Picture { pic, path } => {
                    let px = sizes.borrow().get(&path).copied();
                    debug_assert!(px.is_some(), "a picture block comes from a line `classify` measured: {}", path.display());
                    let px = px.unwrap_or(Some((1, 1)));
                    let (in_cloud, px) = (px.is_none(), px.unwrap_or(PLACEHOLDER_PX));
                    Item::Picture(Picture { label: label(&pic, &path), stored_w: pic.width, px, path, in_cloud })
                }
            })
            .collect();
        LoadedNote { page: n.page, items, links: n.links, titled }
    }
}

#[cfg(test)]
mod tests;
