use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, FixedOffset, NaiveDate, SecondsFormat, Utc};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior};
use ulid::Ulid;

use crate::copies;
use crate::dates::Stamp;
use crate::links::{self, LinkKind, RawLink, Resolved};
use crate::note::{append_days, capture_day, derived_id, NoteRef, ParsedNote, PictureKinds};
use crate::pages::{self, PageUri};
use crate::picture_table::PictureRow;
use crate::projects::{self, Candidate, ProjectRule};
use crate::reconcile::{self, Report};
use crate::store::NoteStore;

const SCHEMA_VERSION: i64 = 10;
/// The prepared statements the index keeps (rusqlite keeps 16 by default; the browse window's loader alone runs more
/// distinct ones, and one let go is parsed and planned again on its next run).
const STATEMENTS: usize = 64;

/// How one note's rows are named in a table.
#[derive(Clone, Copy, Debug)]
enum NoteRows {
    /// By the note's `rowid`, in this column. `rekey` never changes a rowid.
    Rowid(&'static str),
    /// By the id the note is listed under, in this column (`rekey` moves them).
    Id(&'static str),
    /// No note's: dropped on a version bump, left alone by the rebuild's clear and the per-note delete.
    DropOnly,
}

struct Table {
    name: &'static str,
    rows: NoteRows,
}

/// Every table of the index, and how one note's rows are named in it. The version-bump drop (`open`),
/// the rebuild's clear (`rebuild_report`) and the per-note delete (`take`) each go through this list,
/// and nothing else drops or clears a table. The FTS shadow tables (`notes_fts_*`) go with `notes_fts`.
const TABLES: &[Table] = &[
    Table { name: "notes_fts", rows: NoteRows::Rowid("rowid") },
    Table { name: "note_tags", rows: NoteRows::Id("id") },
    Table { name: "links", rows: NoteRows::Rowid("src") },
    Table { name: "note_days", rows: NoteRows::Rowid("note") },
    Table { name: "pins", rows: NoteRows::Rowid("note") },
    Table { name: "notes", rows: NoteRows::Rowid("rowid") },
    Table { name: "meta", rows: NoteRows::DropOnly },
    Table { name: "pictures", rows: NoteRows::DropOnly },
];

/// The schema, made where missing. Any change to what `insert` or `settle` stores bumps `SCHEMA_VERSION`, with a step
/// in `UPGRADES` when an older index's own rows are enough to bring it up to date; `proj_key` is re-derived through
/// `meta['proj_parser']` instead.
///
/// `notes.rel_path` holds OS paths (`\` between folders on Windows) and `links.target_path` the `/` form
/// (`links::slash_path`). Every comparison of the two is written `replace(rel_path, '\', '/')`, the
/// helper in SQL, which `notes_slash_path` indexes.
///
/// `notes.conflict_copy` is 1 on a conflict copy, which no list shows (`mark_conflict_copies`). `notes.downloading` is 1
/// on a note listed from its stand-in (`note::stand_in_note`), whose text was never read here. SQLite keeps 0 and 1 in a
/// row's header alone, so a test of it never reads the `body` stored before it. Each comes last in its turn, where
/// `UPGRADES` adds it to an older index, so an upgraded index and a new one have the same columns. `notes.first_line_md`
/// is `first_line` with its inline Markdown kept (`note::first_line_markdown`). `notes.picture_kinds` is `PictureKinds::bits`:
/// which kinds of picture the note has.
///
/// `pictures` holds a row for each picture the store wrote into an `.assets` folder. A row is checked against the
/// file before use, so a rebuild leaves them.
const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS notes(
        id TEXT PRIMARY KEY, rel_path TEXT UNIQUE NOT NULL, created TEXT NOT NULL,
        created_sort TEXT NOT NULL, updated TEXT, first_line TEXT NOT NULL,
        has_attachments INT NOT NULL DEFAULT 0, ocr_pending INT NOT NULL DEFAULT 0,
        copy_of TEXT, mtime_ns INTEGER NOT NULL DEFAULT 0, ctime_ns INTEGER NOT NULL DEFAULT 0,
        size INTEGER NOT NULL DEFAULT 0,
        app TEXT, bundle TEXT, window TEXT,
        proj_key TEXT NOT NULL DEFAULT '', name_key TEXT NOT NULL DEFAULT '',
        day TEXT NOT NULL DEFAULT '', body TEXT NOT NULL DEFAULT '',
        conflict_copy INT NOT NULL DEFAULT 0, downloading INT NOT NULL DEFAULT 0,
        first_line_md TEXT NOT NULL DEFAULT '', picture_kinds INT NOT NULL DEFAULT 0);
    CREATE INDEX IF NOT EXISTS notes_created ON notes(created_sort DESC, id DESC);
    CREATE INDEX IF NOT EXISTS notes_copy_of ON notes(copy_of) WHERE copy_of IS NOT NULL;
    CREATE INDEX IF NOT EXISTS notes_day ON notes(day);
    CREATE INDEX IF NOT EXISTS notes_name_key ON notes(name_key);
    CREATE INDEX IF NOT EXISTS notes_slash_path ON notes(replace(rel_path, '\\', '/'));
    CREATE INDEX IF NOT EXISTS notes_bundle ON notes(bundle);
    CREATE TABLE IF NOT EXISTS note_tags(
        id TEXT NOT NULL, key TEXT NOT NULL, display TEXT NOT NULL, PRIMARY KEY(id, key));
    CREATE INDEX IF NOT EXISTS note_tags_key ON note_tags(key);
    CREATE TABLE IF NOT EXISTS links(
        src INTEGER NOT NULL, kind TEXT NOT NULL, target_path TEXT, target_name TEXT,
        subpath TEXT, embed INTEGER NOT NULL DEFAULT 0, text TEXT NOT NULL DEFAULT '');
    CREATE INDEX IF NOT EXISTS links_src ON links(src);
    CREATE INDEX IF NOT EXISTS links_target_path ON links(target_path);
    CREATE INDEX IF NOT EXISTS links_target_name ON links(target_name);
    CREATE TABLE IF NOT EXISTS note_days(
        note INTEGER NOT NULL, day TEXT NOT NULL, kind TEXT NOT NULL, PRIMARY KEY(note, day));
    CREATE INDEX IF NOT EXISTS note_days_day ON note_days(day);
    CREATE TABLE IF NOT EXISTS pins(note INTEGER NOT NULL, page_uri TEXT NOT NULL, PRIMARY KEY(note, page_uri));
    CREATE INDEX IF NOT EXISTS pins_page ON pins(page_uri);
    CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS pictures(
        rel_path TEXT PRIMARY KEY, size INTEGER NOT NULL, mtime_ns INTEGER NOT NULL, hash BLOB NOT NULL);
    CREATE INDEX IF NOT EXISTS pictures_hash ON pictures(hash);
    CREATE VIRTUAL TABLE IF NOT EXISTS notes_fts USING fts5(
        body, tags, ocr, tokenize='unicode61 remove_diacritics 2');";

/// The steps `open` brings an older index up to date by, in place, each from its version to the next, in order: an
/// index at 5 takes every step from 5 on. Each works from the index's own rows and reads no note file, so a note
/// still in the cloud keeps its indexed text. An index at a version no step starts from is dropped and rebuilt.
const UPGRADES: &[(i64, Upgrade)] = &[(5, add_conflict_copy), (6, add_downloading), (7, add_pictures), (8, add_first_line_md), (9, add_picture_kinds)];

/// A step of `UPGRADES`, run in `open`'s transaction.
type Upgrade = fn(&Transaction) -> Result<()>;

/// 5 → 6: `notes.conflict_copy`, marked by `settle` over every claim.
fn add_conflict_copy(tx: &Transaction) -> Result<()> {
    tx.execute_batch("ALTER TABLE notes ADD COLUMN conflict_copy INT NOT NULL DEFAULT 0")?;
    let claims: Vec<String> = {
        let mut st = tx.prepare("SELECT DISTINCT coalesce(copy_of, id) FROM notes")?;
        let rows = st.query_map([], |r| r.get(0))?;
        rows.collect::<std::result::Result<_, _>>()?
    };
    settle(tx, &claims)
}

/// 6 → 7: `notes.downloading`, 0 on every row: each was read from its file.
fn add_downloading(tx: &Transaction) -> Result<()> {
    tx.execute_batch("ALTER TABLE notes ADD COLUMN downloading INT NOT NULL DEFAULT 0")?;
    Ok(())
}

/// 7 → 8: `pictures`, empty. `SCHEMA` makes the table; the step is here so `open` doesn't drop the index.
fn add_pictures(_tx: &Transaction) -> Result<()> {
    Ok(())
}

/// 8 → 9: `notes.first_line_md`, made from each row's stored `body` (no file is read) as a fresh parse makes it
/// (`note::stored_first_line_markdown`: past the front matter of a note whose front matter didn't parse), in batches. A
/// row with no body (a stand-in) takes its `first_line`, as a new index has it.
fn add_first_line_md(tx: &Transaction) -> Result<()> {
    tx.execute_batch("ALTER TABLE notes ADD COLUMN first_line_md TEXT NOT NULL DEFAULT ''")?;
    let mut last = 0_i64;
    loop {
        let rows: Vec<(i64, String)> = {
            let mut st = tx.prepare("SELECT rowid, body FROM notes WHERE rowid > ?1 AND body <> '' ORDER BY rowid LIMIT 200")?;
            let rows = st.query_map([last], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect::<std::result::Result<_, _>>()?
        };
        let Some(&(end, _)) = rows.last() else { break };
        let mut set = tx.prepare_cached("UPDATE notes SET first_line_md = ?1 WHERE rowid = ?2")?;
        for (rowid, body) in &rows {
            set.execute(params![crate::note::stored_first_line_markdown(body), rowid])?;
        }
        last = end;
    }
    tx.execute_batch("UPDATE notes SET first_line_md = first_line WHERE body = ''")?;
    Ok(())
}

/// 9 → 10: `notes.picture_kinds`, made from each row's stored `body` and path (no file is read), in batches.
fn add_picture_kinds(tx: &Transaction) -> Result<()> {
    tx.execute_batch("ALTER TABLE notes ADD COLUMN picture_kinds INT NOT NULL DEFAULT 0")?;
    // Kinds are non-empty only when attachments are, so the rest keep 0.
    let mut last = 0_i64;
    loop {
        let rows: Vec<(i64, String, String)> = {
            let mut st = tx.prepare(
                "SELECT rowid, rel_path, body FROM notes WHERE rowid > ?1 AND has_attachments = 1 ORDER BY rowid LIMIT 200",
            )?;
            let rows = st.query_map([last], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            rows.collect::<std::result::Result<_, _>>()?
        };
        let Some(&(end, ..)) = rows.last() else { break };
        let mut set = tx.prepare_cached("UPDATE notes SET picture_kinds = ?1 WHERE rowid = ?2")?;
        for (rowid, rel, body) in &rows {
            set.execute(params![crate::note::picture_kinds(Path::new(rel), body).bits(), rowid])?;
        }
        last = end;
    }
    Ok(())
}

#[derive(Debug, thiserror::Error)]
pub enum IndexError {
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("corrupt index: {0}")]
    Corrupt(String),
}

impl IndexError {
    /// The index file is damaged: a bad row, a failed `quick_check`, or SQLite's own verdict.
    pub fn is_corrupt(&self) -> bool {
        match self {
            IndexError::Corrupt(_) => true,
            IndexError::Sqlite(rusqlite::Error::SqliteFailure(e, _)) => {
                matches!(e.code, rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase)
            }
            _ => false,
        }
    }

    /// Another connection holds the file (`SQLITE_BUSY` past the busy timeout, or `SQLITE_LOCKED`): the file is
    /// whole and must be left alone.
    pub fn is_busy(&self) -> bool {
        match self {
            IndexError::Sqlite(rusqlite::Error::SqliteFailure(e, _)) => {
                matches!(e.code, rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
            }
            _ => false,
        }
    }
}

type Result<T> = std::result::Result<T, IndexError>;

#[derive(Clone, Debug)]
pub struct NoteSummary {
    pub id: Ulid,
    pub rel_path: PathBuf,
    pub created: DateTime<FixedOffset>,
    pub first_line: String,
    /// `first_line` with its inline Markdown kept (`note::first_line_markdown`).
    pub first_line_md: String,
    pub tags: Vec<String>,
    pub has_attachments: bool,
    /// Which kinds of picture the note has (`PictureKinds`).
    pub picture_kinds: PictureKinds,
    /// Listed under its path's id: its front matter claims an id that a file with a shorter path holds.
    pub copy: bool,
    /// Listed from a stand-in's name and dates (`note::stand_in_note`): its text is still in the cloud.
    pub downloading: bool,
}

#[derive(Clone, Debug)]
pub struct SearchHit {
    pub note: NoteSummary,
    pub snippet: String,
    /// True when the match is in OCR text only (the snippet is from the OCR text).
    pub in_ocr: bool,
    /// The note's tags (`note.tags`, in its order) a `#` filter in the query matched; empty with no `#` filter.
    pub tag_hits: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct TagCount {
    pub display: String,
    pub key: String,
    pub count: u32,
}

/// One app notes were written in: its key (`pages::app_key`), the name its newest note used, and how
/// many notes it has.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppCount {
    pub display: String,
    pub key: String,
    pub count: u32,
}

/// What a page lists (spec §7): every note, a day's (created on it or appended to on it), a tag's
/// (nested tags included), an app's (by `pages::app_key`), a project's (its rule's title matches, tag
/// and links; a suggestion's preview is a rule with an empty slug) or the notes with no tag (`UNTAGGED`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PageQuery {
    All,
    Day(NaiveDate),
    Tag(String),
    App(String),
    Project(ProjectRule),
    Untagged,
}

/// How a note is listed under its day: created on it, or appended to on it (an append marker).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DayKind {
    Created,
    Appended,
}

/// A note as a page lists it.
#[derive(Clone, Debug)]
pub struct PageNote {
    pub note: NoteSummary,
    /// The day it is listed under on this page.
    pub day: NaiveDate,
    pub kind: DayKind,
    pub app: Option<String>,
    /// `notes.bundle`: the app's key (`pages::app_key`).
    pub bundle: Option<String>,
    pub window: Option<String>,
    pub body: String,
    /// The first non-blank line of the OCR text, trimmed, `OCR_FIRST_CHARS` chars at most.
    pub ocr_first: String,
    /// How many notes link to it (`Index::backlinks`).
    pub backlinks: u32,
    /// The pages it is pinned to, in its order.
    pub pins: Vec<String>,
}

impl PageNote {
    /// Its place on its page, to seek from.
    pub fn cursor(&self) -> PageCursor {
        PageCursor { day: self.day, kind: self.kind, created: self.note.created, id: self.note.id }
    }
}

/// A note's place on a page (`PageNote::cursor`). A page runs newest first: by day, then created notes
/// before appended ones (only a Day page has those), then by time and id.
#[derive(Clone, Debug, PartialEq)]
pub struct PageCursor {
    pub day: NaiveDate,
    pub kind: DayKind,
    pub created: DateTime<FixedOffset>,
    pub id: Ulid,
}

/// Where a chunk of a page starts.
#[derive(Clone, Debug, PartialEq)]
pub enum Seek {
    /// At the newest note.
    Newest,
    /// Just older than the cursor.
    Before(PageCursor),
    /// The nearest ones newer than the cursor.
    After(PageCursor),
    /// At the newest note on the day or before it (a date jump).
    From(NaiveDate),
}

/// A page's number of notes and the days of its oldest and newest.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PageStats {
    pub count: u32,
    pub first: Option<NaiveDate>,
    pub last: Option<NaiveDate>,
}

/// A day of the Today page's digest: its number of created notes and the first lines of the newest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DayDigest {
    pub day: NaiveDate,
    pub count: u32,
    pub first_lines: Vec<String>,
}

/// What the index says about a note's pictures (`Index::picture_mentions`), read under its lock; `resolve` looks on
/// disk after it.
#[derive(Debug)]
pub struct PictureMentions {
    /// The pictures kept with no look on disk: a link row names them, or every one while another note downloads.
    kept: HashSet<PathBuf>,
    /// The others, by slash path.
    open: HashMap<String, PathBuf>,
    /// The picture lines (`![`) of the other notes' bodies, each with its note's path.
    lines: Vec<(PathBuf, String)>,
}

impl PictureMentions {
    /// The pictures some other note shows or links to, `root` being the notes folder: those kept, and each open one a
    /// picture line names, resolved for its own note as the app resolves it for display (`pictures::resolve_picture`,
    /// with Obsidian's `attachment_folder`), so a same-named picture in another folder is not this one. Its stats and
    /// the `.obsidian/app.json` read happen here, with the index lock let go.
    pub fn resolve(mut self, root: &Path) -> HashSet<PathBuf> {
        #[cfg(any(test, feature = "test-seams"))]
        if let Some(mut f) = WHILE_RESOLVING.with(|h| h.borrow_mut().take()) {
            f();
        }
        if self.open.is_empty() {
            return self.kept;
        }
        let attachments = crate::pictures::attachment_folder(root);
        for (rel, line) in &self.lines {
            let Some(pic) = crate::pictures::parse_picture_line(line) else { continue };
            let Some(found) = crate::pictures::resolve_picture(root, rel, &pic, attachments.as_deref()) else { continue };
            let Ok(found) = found.strip_prefix(root) else { continue };
            if let Some(p) = self.open.remove(&links::slash_path(found)) {
                self.kept.insert(p);
                if self.open.is_empty() {
                    break;
                }
            }
        }
        self.kept
    }
}

/// The most chars of OCR text a `PageNote` carries.
const OCR_FIRST_CHARS: usize = 120;

pub struct Index {
    conn: Connection,
    /// How many times a result's tags were read (`fill_tags`).
    #[cfg(test)]
    tag_reads: std::cell::Cell<u32>,
}

/// UTC, fixed-width, so lexical order equals chronological order.
fn sort_key(dt: &DateTime<FixedOffset>) -> String {
    dt.with_timezone(&Utc).format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

fn rfc(dt: &DateTime<FixedOffset>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::Secs, false)
}

/// A day as `notes.day` and `note_days.day` hold it.
fn day_text(d: NaiveDate) -> String {
    d.format("%Y-%m-%d").to_string()
}

/// A stored day.
fn parse_day(s: &str) -> Result<NaiveDate> {
    NaiveDate::parse_from_str(s, "%Y-%m-%d").map_err(|_| IndexError::Corrupt(format!("day {s:?}")))
}

/// The first non-blank line of `ocr`, trimmed, `OCR_FIRST_CHARS` chars at most.
fn first_ocr_line(ocr: &str) -> String {
    ocr.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("").chars().take(OCR_FIRST_CHARS).collect()
}

/// A note's listing from the seven columns `id, rel_path, created, first_line, has_attachments, copy, downloading`
/// and `first_line_md`, which comes last in a select and is read by name, its tags left empty for `Index::fill_tags`.
fn summary(row: &rusqlite::Row) -> Result<NoteSummary> {
    let id: String = row.get(0)?;
    let rel: String = row.get(1)?;
    let created: String = row.get(2)?;
    let has: i64 = row.get(4)?;
    Ok(NoteSummary {
        id: Ulid::from_string(&id).map_err(|_| IndexError::Corrupt(id.clone()))?,
        rel_path: PathBuf::from(rel),
        created: DateTime::parse_from_rfc3339(&created).map_err(|_| IndexError::Corrupt(created.clone()))?,
        first_line: row.get(3)?,
        first_line_md: row.get("first_line_md")?,
        tags: Vec::new(),
        has_attachments: has != 0,
        picture_kinds: PictureKinds::from_bits(row.get("picture_kinds")?),
        copy: row.get(5)?,
        downloading: row.get(6)?,
    })
}

/// Whether the note `n` has a tag whose key is `$key` (an SQL expression, a lowercased key or NULL) or is
/// under it, `tags::tag_matches`' rule, as one `EXISTS`: a note is listed once however many of its tags
/// match. The Tag page's rule and the Project page's tag arm.
macro_rules! has_tag {
    ($key:literal) => {
        concat!(
            "EXISTS (SELECT 1 FROM note_tags t WHERE t.id = n.id AND (t.key = ",
            $key,
            " OR substr(t.key, 1, length(",
            $key,
            ") + 1) = ",
            $key,
            " || '/'))"
        )
    };
}

/// The conflict copies' `$col` (`rowid` or `id`), as a subquery for `NOT IN`: the lists leave them out
/// (`mark_conflict_copies`). For a query that reads no `notes` row of its own, or reads `notes` through a
/// covering index (`notes_day`), which testing `conflict_copy` would turn into a read of every row; one that
/// reads its rows anyway tests `conflict_copy = 0` on them. Every conflict copy is a copy, so `notes_copy_of`
/// finds the few there are.
macro_rules! conflict_copies {
    ($col:literal) => {
        concat!("(SELECT ", $col, " FROM notes WHERE copy_of IS NOT NULL AND conflict_copy = 1)")
    };
}

/// Whether the note `n` is untagged: it has no tag, and it isn't a stand-in, whose tags aren't known yet. A macro
/// so the Untagged page's `concat!` can use it.
macro_rules! untagged {
    () => {
        "n.downloading = 0 AND NOT EXISTS (SELECT 1 FROM note_tags t WHERE t.id = n.id)"
    };
}

/// A page's rows, for the CTE `p(note, day, k)`: each note's rowid, the day it is listed under, and `k`,
/// 0 when the note was created that day and 1 when it was appended to (only a Day page has 1s). `?1` is
/// `page_key`; `All` has none. A Tag page lists the notes `has_tag!`. A Project page lists a note once
/// whichever of its arms match: a title holding the needle in one of the rule's apps, the rule's tag
/// (`has_tag!`), a link to the page. No page lists a conflict copy.
fn page_rows(q: &PageQuery) -> &'static str {
    match q {
        PageQuery::All => concat!("SELECT rowid, day, 0 FROM notes WHERE rowid NOT IN ", conflict_copies!("rowid")),
        PageQuery::Day(_) => concat!(
            "SELECT note, day, kind <> 'created' FROM note_days WHERE day = ?1 AND note NOT IN ",
            conflict_copies!("rowid")
        ),
        PageQuery::Tag(_) => concat!("SELECT n.rowid, n.day, 0 FROM notes n WHERE n.conflict_copy = 0 AND ", has_tag!("?1")),
        PageQuery::App(_) => "SELECT rowid, day, 0 FROM notes WHERE bundle = ?1 AND conflict_copy = 0",
        PageQuery::Project(_) => PROJECT_ROWS,
        PageQuery::Untagged => concat!("SELECT n.rowid, n.day, 0 FROM notes n WHERE n.conflict_copy = 0 AND ", untagged!()),
    }
}

/// A Project page's `page_rows`, `?1` its `project_key`; a `project:` search term reads them too
/// (`Index::search_match`).
const PROJECT_ROWS: &str = concat!(
    "SELECT n.rowid, n.day, 0 FROM notes n
     WHERE n.conflict_copy = 0
       AND ((instr(n.proj_key, json_extract(?1, '$.needle')) > 0
             AND n.bundle IN (SELECT value FROM json_each(?1, '$.bundles')))
            OR ",
    has_tag!("json_extract(?1, '$.tag')"),
    "
            OR n.rowid IN (SELECT src FROM links WHERE kind = 'page' AND target_path = json_extract(?1, '$.uri')))"
);

/// `page_rows`' `?1`: the day, the tag key (lowercased, as keys are stored), the app key, or a project's
/// rule as one JSON object (`project_key`).
fn page_key(q: &PageQuery) -> Option<String> {
    match q {
        PageQuery::All | PageQuery::Untagged => None,
        PageQuery::Day(d) => Some(day_text(*d)),
        PageQuery::Tag(k) => Some(k.to_lowercase()),
        PageQuery::App(k) => Some(k.clone()),
        PageQuery::Project(r) => Some(project_key(r)),
    }
}

/// A Project page's `?1`: `{"needle", "bundles", "tag", "uri"}`, the name wrapped in `SEP` as `proj_key`
/// holds it, the bundle ids, the tag key lowercased (or null) and the page's address (null for a
/// preview's empty slug, so no link matches).
fn project_key(r: &ProjectRule) -> String {
    let sep = projects::SEP;
    let or_null = |s: Option<String>| s.as_deref().map_or_else(|| "null".to_string(), json_string);
    format!(
        r#"{{"needle":{},"bundles":{},"tag":{},"uri":{}}}"#,
        json_string(&format!("{sep}{}{sep}", r.matches)),
        json_strings(r.bundles.iter().map(String::as_str)),
        or_null(r.tag.as_ref().map(|t| t.to_lowercase())),
        or_null((!r.slug.is_empty()).then(|| PageUri::Project(r.slug.clone()).to_uri())),
    )
}

/// What `Index::read_page` reads, over a page's row `p` (`page_rows`) and its note `n`: the seven columns
/// of `summary`, then the day, `k`, the app columns, the body, the OCR text and the rowid.
const PAGE_COLUMNS: &str = "n.id, n.rel_path, n.created, n.first_line, n.has_attachments, n.copy_of IS NOT NULL,
    n.downloading, p.day, p.k, n.app, n.bundle, n.window, n.body, (SELECT ocr FROM notes_fts WHERE rowid = n.rowid), n.rowid,
    n.first_line_md, n.picture_kinds";

/// `Index::page_stats`' statement: the count of `q`'s rows (`page_rows`) and their first and last days.
fn page_stats_sql(q: &PageQuery) -> String {
    format!("WITH p(note, day, k) AS ({}) SELECT count(*), min(day), max(day) FROM p", page_rows(q))
}

/// `Index::recent_days`' count: the `?2` most recent days before `?1` with a created note, newest first, each with
/// its number of created notes.
const RECENT_DAY_COUNTS: &str = concat!(
    "SELECT day, count(*) FROM notes WHERE day < ?1 AND rowid NOT IN ",
    conflict_copies!("rowid"),
    " GROUP BY day ORDER BY day DESC LIMIT ?2"
);

/// `Index::page`'s statement over `rows` (`page_rows`). A page runs newest first, by the tuple
/// `(day, -k, created_sort, id)` descending; `newer` reads it the other way, nearest first, for `After`
/// (turned around after). The seek is bound, each part NULL when unused: `?2`–`?5` a tuple to stay
/// below (`Before`), `?6`–`?9` one to stay above (`After`), `?10` the last day (`From`), `?11` the limit.
///
/// The day range repeats the seek in a form an index can serve (`'~'` sorts after any day), and the
/// order has no other first term, so on an All, Day or Tag page SQLite walks the days in order and stops
/// at the limit instead of sorting the page. App and Project pages are the exceptions: an App page reads
/// the app's notes through `bundle`'s index, a Project page the notes its rule matches, and each sorts
/// them all (a temp B-tree). The chunk is picked on the keys alone;
/// only its notes' columns are read (a body can be megabytes).
fn page_sql(rows: &str, newer: bool) -> String {
    let order = if newer { "p.day, p.k DESC, n.created_sort, n.id" } else { "p.day DESC, p.k, n.created_sort DESC, n.id DESC" };
    format!(
        "WITH p(note, day, k) AS ({rows}),
         chunk(note, day, k) AS (
           SELECT p.note, p.day, p.k FROM p JOIN notes n ON n.rowid = p.note
           WHERE p.day BETWEEN coalesce(?6, '') AND coalesce(?2, ?10, '~')
             AND (?2 IS NULL OR (p.day, -p.k, n.created_sort, n.id) < (?2, ?3, ?4, ?5))
             AND (?6 IS NULL OR (p.day, -p.k, n.created_sort, n.id) > (?6, ?7, ?8, ?9))
           ORDER BY {order} LIMIT ?11)
         SELECT {PAGE_COLUMNS} FROM chunk p JOIN notes n ON n.rowid = p.note ORDER BY {order}"
    )
}

/// One `#tag` filter from the typed query. `complete` is true when whitespace follows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagTerm {
    pub key: String,
    pub complete: bool,
}

/// The day a date term names. `Today` and `Yesterday` are read against `SearchContext::today` when a search runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Day {
    Today,
    Yesterday,
    Date(NaiveDate),
}

/// `on:`, `before:` or `after:` a day (the last two strictly).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DateTerm {
    On(Day),
    Before(Day),
    After(Day),
}

/// `words`: the phrase's words, one space apart. `open`: its quote wasn't closed (the last word is a prefix).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Phrase {
    pub words: String,
    pub open: bool,
}

impl Phrase {
    /// The phrase as FTS5 matches it: quoted (`"red green"`), a prefix when `open` (`"red gre"*`).
    fn fts(&self) -> String {
        format!("\"{}\"{}", self.words, if self.open { "*" } else { "" })
    }
}

/// The typed query split into word terms, phrases, `#tag` filters, the words, phrases and tags it excludes (`-word`,
/// `-"a phrase"`, `-#tag`) and its operators: `app:` and `project:` (their values lowercased), `on:`, `before:` and
/// `after:`, `has:picture` and `is:untagged`.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Query {
    pub terms: Vec<String>,
    pub phrases: Vec<Phrase>,
    pub tags: Vec<TagTerm>,
    pub not_terms: Vec<String>,
    pub not_phrases: Vec<Phrase>,
    pub not_tags: Vec<TagTerm>,
    pub apps: Vec<String>,
    pub projects: Vec<String>,
    pub dates: Vec<DateTerm>,
    pub has_picture: bool,
    pub untagged: bool,
}

impl Query {
    pub fn is_empty(&self) -> bool {
        self.terms.is_empty()
            && self.phrases.is_empty()
            && self.tags.is_empty()
            && self.not_terms.is_empty()
            && self.not_phrases.is_empty()
            && self.not_tags.is_empty()
            && self.apps.is_empty()
            && self.projects.is_empty()
            && self.dates.is_empty()
            && !self.has_picture
            && !self.untagged
    }

    /// The word terms and phrases as an FTS5 expression: every term a quoted prefix (`"herb"* "patch"*`), every phrase
    /// quoted (`"red green"`, a prefix when `open`: `"red gre"*`), all required, any order.
    fn fts(&self) -> Option<String> {
        let terms = self.terms.iter().map(|t| format!("\"{t}\"*"));
        let phrases = self.phrases.iter().map(Phrase::fts);
        let all: Vec<String> = terms.chain(phrases).collect();
        (!all.is_empty()).then(|| all.join(" "))
    }
}

/// What a search finds relative to: the day `today` and `yesterday` name, and the project rules `project:` reads.
#[derive(Clone, Debug)]
pub struct SearchContext {
    pub today: NaiveDate,
    pub projects: Vec<ProjectRule>,
}

impl SearchContext {
    /// The local day, and no projects.
    pub fn local() -> Self {
        SearchContext { today: chrono::Local::now().date_naive(), projects: Vec::new() }
    }
}

const UNTAGGED: &str = untagged!();

/// A search's match as SQL (`Index::search_match`): whether it has an FTS expression (`?1`, over `notes_fts`), the
/// filters on `n` (each ` AND …`), and the values they bind; and the `#tag` filters as Rust (never an excluded tag), to
/// tell which tags matched.
struct SearchMatch {
    fts: bool,
    filters: String,
    binds: Vec<rusqlite::types::Value>,
    tags: Vec<TagFilter>,
}

/// One `#tag` filter as `search_match` applies it: `exact` matches the key and the keys under it
/// (`tags::tag_matches`), otherwise every key starting with it.
struct TagFilter {
    key: String,
    exact: bool,
}

impl TagFilter {
    fn matches(&self, key: &str) -> bool {
        if self.exact {
            crate::tags::tag_matches(&self.key, key)
        } else {
            key.starts_with(&self.key)
        }
    }
}

/// The ranges of the tags in `markdown` (`tags::tag_spans`) a filter matches, in order.
fn matched_tag_spans(markdown: &str, filters: &[TagFilter]) -> Vec<Range<usize>> {
    crate::tags::tag_spans(markdown).into_iter().filter(|t| filters.iter().any(|f| f.matches(&t.key))).map(|t| t.range).collect()
}

/// A tag-only search reads at most this many chars of a body (`Index::search`), so a tag past them is not in its line.
const TAG_SCAN_CHARS: usize = 65536;
/// A tag-only line keeps at most this many chars before its tag (`tag_snippet`).
const SNIP_BEFORE_CHARS: usize = 40;
/// A tag-only line is at most this many chars: before, tag and after, marks and `…` not counted (`tag_snippet`).
const SNIP_CHARS: usize = 120;

/// A tag-only search's line: the text around the first tag in `body` (as indexed, `fts_body`, and cut to
/// `TAG_SCAN_CHARS`) a filter matches, up to 5 words before it and 6 after (a word is a run of non-whitespace; text
/// touching the tag is one), at most `SNIP_BEFORE_CHARS` before it and `SNIP_CHARS` in all, `…` on a side where text
/// was cut, and every matched tag in it marked as a word match is (`\u{2}`…`\u{3}`). Where a cap cuts, it cuts inside
/// a word, at a char boundary; a tag longer than the line is cut too. A `body` `TAG_SCAN_CHARS` long was cut at its
/// end: a line reaching it gets a `…`, and a tag ending there is passed over, as it may go on. `None` when no matched
/// tag is in the text: the cheap look for `#key` comes first, so most notes skip the Markdown scan.
fn tag_snippet(body: &str, filters: &[TagFilter]) -> Option<String> {
    let lower = body.to_lowercase();
    if !filters.iter().any(|f| lower.contains(&format!("#{}", f.key))) {
        return None;
    }
    let scan_cut = body.len() >= TAG_SCAN_CHARS && body.chars().count() >= TAG_SCAN_CHARS;
    let mut spans = matched_tag_spans(body, filters);
    if scan_cut {
        spans.retain(|r| r.end < body.len());
    }
    let first = spans.first()?.clone();
    let tag = body[first.clone()].chars().count();
    let start = words_before(body, first.start, 5, SNIP_BEFORE_CHARS.min(SNIP_CHARS.saturating_sub(tag)));
    let end = match SNIP_CHARS.checked_sub(body[start..first.end].chars().count()) {
        Some(room) => words_after(body, first.end, 6, room),
        None => chars_after(body, start, SNIP_CHARS),
    };
    let inside: Vec<_> = spans.iter().filter(|r| r.start < end).map(|r| r.start - start..r.end.min(end) - start).collect();
    let cut = |s: &str| !s.trim().is_empty();
    let mut out = String::new();
    if cut(&body[..start]) {
        out.push('…');
    }
    out += &wrap_marks(&body[start..end], &inside);
    if cut(&body[end..]) || (scan_cut && end == body.len()) {
        out.push('…');
    }
    Some(out)
}

/// Where the `n` words before byte `at` of `s` start (fewer when `s` starts sooner), keeping at most `max` chars:
/// past them, the start is cut inside a word, at a char boundary.
fn words_before(s: &str, at: usize, n: usize, max: usize) -> usize {
    let floor = s[..at].char_indices().rev().take(max).last().map_or(at, |(i, _)| i);
    let mut start = at;
    for _ in 0..n {
        let rest = s[floor..start].trim_end();
        if rest.is_empty() {
            break;
        }
        start = rest.char_indices().rfind(|(_, c)| c.is_whitespace()).map_or(floor, |(i, c)| floor + i + c.len_utf8());
    }
    start
}

/// Where the `n` words after byte `at` of `s` end (fewer when `s` ends sooner), keeping at most `max` chars: past
/// them, the end is cut inside a word, at a char boundary.
fn words_after(s: &str, at: usize, n: usize, max: usize) -> usize {
    let s = &s[..chars_after(s, at, max)];
    let mut end = at;
    for _ in 0..n {
        let start = s.len() - s[end..].trim_start().len();
        if start == s.len() {
            break;
        }
        end = s[start..].find(char::is_whitespace).map_or(s.len(), |i| start + i);
    }
    end
}

/// The byte `n` chars after byte `at` of `s`, or its end.
fn chars_after(s: &str, at: usize, n: usize) -> usize {
    s[at..].char_indices().nth(n).map_or(s.len(), |(i, _)| at + i)
}

/// `snippet` (a body line with its word matches marked) with each matched tag in it marked too, unless it overlaps a
/// word match, whose marks stay where they are. The tags are read from the line with its marks taken out.
fn mark_tags(snippet: &str, filters: &[TagFilter]) -> String {
    let mut plain = String::with_capacity(snippet.len());
    let mut marked: Vec<Range<usize>> = Vec::new();
    for c in snippet.chars() {
        match c {
            '\u{2}' => marked.push(plain.len()..plain.len()),
            '\u{3}' => {
                if let Some(m) = marked.last_mut() {
                    m.end = plain.len();
                }
            }
            c => plain.push(c),
        }
    }
    let mut spans = matched_tag_spans(&plain, filters);
    spans.retain(|r| !marked.iter().any(|m| r.start < m.end && m.start < r.end));
    wrap_marks(snippet, &spans)
}

/// `text` with each of `ranges` (in order, apart, in `text` with any marks it has taken out) wrapped in the marks.
fn wrap_marks(text: &str, ranges: &[Range<usize>]) -> String {
    let mut out = String::with_capacity(text.len() + 2 * ranges.len());
    let mut opens = ranges.iter().map(|r| r.start).peekable();
    let mut closes = ranges.iter().map(|r| r.end).peekable();
    let mut at = 0;
    for c in text.chars() {
        let is_mark = matches!(c, '\u{2}' | '\u{3}');
        if !is_mark && opens.next_if_eq(&at).is_some() {
            out.push('\u{2}');
        }
        out.push(c);
        if !is_mark {
            at += c.len_utf8();
            if closes.next_if_eq(&at).is_some() {
                out.push('\u{3}');
            }
        }
    }
    out
}

/// One term of the typed query (`raw_terms`).
enum Raw<'a> {
    Word(&'a str),
    /// `"…"`, or `-"…"` (`not`): the quoted text, and whether its quote was closed.
    Phrase { text: &'a str, closed: bool, not: bool },
    /// `app:"…"` / `project:"…"`: the operator's name as typed, and the quoted value.
    Named { op: &'a str, value: &'a str },
}

/// The query's terms, split on whitespace outside quotes. A `"` opens a quote only at a term's start (a phrase), right
/// after a `-` there (an excluded phrase), or right after `app:` / `project:` there (a name); it runs to the next `"`,
/// or the end of the query, and ends its term there.
fn raw_terms(q: &str) -> Vec<Raw<'_>> {
    let mut out = Vec::new();
    let mut rest = q.trim_start();
    while !rest.is_empty() {
        let named = ["app:\"", "project:\""].into_iter().find(|p| rest.get(..p.len()).is_some_and(|h| h.eq_ignore_ascii_case(p)));
        let not = rest.starts_with("-\"");
        let open = named.map(str::len).or(not.then_some(2)).or(rest.starts_with('"').then_some(1));
        let end = match open {
            Some(open) => {
                let (text, closed, end) = match rest[open..].find('"') {
                    Some(i) => (&rest[open..open + i], true, open + i + 1),
                    None => (&rest[open..], false, rest.len()),
                };
                out.push(match named {
                    Some(p) => Raw::Named { op: &rest[..p.len() - 2], value: text },
                    None => Raw::Phrase { text, closed, not },
                });
                end
            }
            None => {
                let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
                out.push(Raw::Word(&rest[..end]));
                end
            }
        };
        rest = rest[end..].trim_start();
    }
    out
}

/// Reads the query's terms (`raw_terms`) in order, all ANDed:
/// - A phrase keeps its words one space apart (none: dropped). `-"…"` excludes the phrase.
/// - A `#` term is a tag filter keyed by its leading run of tag chars, lowercased in Rust (SQLite folds ASCII only); a
///   `#` with an empty run is dropped, and one whose run has only digits once its trailing `/` and `-` are trimmed
///   (`#123`, `#-`: not a tag) is a word term.
/// - A `-` followed by a letter or `#` excludes the rest of its term: a tag as above (`-#work`), else a word
///   (`-draft`); followed by `"`, a phrase (above). Any other `-` term (`-5`, `--flag`) is a word, and a lone `-` is
///   dropped.
/// - `name:value`, its name one of `app project on before after has is` in any case, is an operator when its value
///   is valid: a name for `app:` and `project:` (lowercased, quoted when it has spaces: `app:"Google Chrome"`), a day
///   (exactly `YYYY-MM-DD`, `today` or `yesterday`: `term_day`) for `on:`, `before:` and `after:`, `has:picture`,
///   `is:untagged` (values in any case). Anything else (`foo:bar`, `app:`, `on:12/3`, `on:2026-1-5`) is a word.
/// - Every other term is a word, its `"` dropped.
///
/// A tag (excluded or not) is complete unless it is the last term and the query ends right after it.
pub fn parse_query(q: &str) -> Query {
    let raws = raw_terms(q);
    let ends_open = !q.ends_with(char::is_whitespace);
    let mut out = Query::default();
    for (i, raw) in raws.iter().enumerate() {
        match *raw {
            Raw::Phrase { text, closed, not } => {
                let words = text.split_whitespace().collect::<Vec<_>>().join(" ");
                if !words.is_empty() {
                    let to = if not { &mut out.not_phrases } else { &mut out.phrases };
                    to.push(Phrase { words, open: !closed });
                }
            }
            Raw::Named { op, value } => match value.trim().to_lowercase() {
                v if v.is_empty() => out.terms.push(format!("{op}:")),
                v if op.eq_ignore_ascii_case("app") => out.apps.push(v),
                v => out.projects.push(v),
            },
            Raw::Word(w) => read_word(&mut out, w, !(ends_open && i + 1 == raws.len())),
        }
    }
    out
}

/// What a `#` term is (`hash_term`).
enum HashTerm {
    Tag(TagTerm),
    /// No tag char follows the `#`: the term is dropped.
    Nothing,
    /// Its tag chars are only digits (and a trailing `/` or `-`): no tag, a word.
    Word,
}

/// The `#` term whose text after the `#` is `rest` (`parse_query`'s rule), its tag `complete` as given.
fn hash_term(rest: &str, complete: bool) -> HashTerm {
    let key: String = rest.chars().take_while(|&c| crate::tags::is_tag_char(c)).collect();
    if key.is_empty() {
        HashTerm::Nothing
    } else if crate::tags::has_non_digit(key.trim_end_matches(['/', '-'])) {
        HashTerm::Tag(TagTerm { key: key.to_lowercase(), complete })
    } else {
        HashTerm::Word
    }
}

/// Reads the whitespace-separated term `w` into `out` (`parse_query`); a tag it names is `complete` as given.
fn read_word(out: &mut Query, w: &str, complete: bool) {
    let excluded = w.strip_prefix('-').filter(|r| r.starts_with('#') || r.chars().next().is_some_and(char::is_alphabetic));
    if let Some(rest) = w.strip_prefix('#') {
        match hash_term(rest, complete) {
            HashTerm::Tag(t) => out.tags.push(t),
            HashTerm::Nothing => {}
            HashTerm::Word => push_word(&mut out.terms, w),
        }
    } else if let Some(rest) = excluded {
        match rest.strip_prefix('#').map(|r| hash_term(r, complete)) {
            Some(HashTerm::Tag(t)) => out.not_tags.push(t),
            Some(HashTerm::Nothing) => {}
            Some(HashTerm::Word) | None => push_word(&mut out.not_terms, rest),
        }
    } else if !read_operator(out, w) {
        push_word(&mut out.terms, w);
    }
}

/// `w` with its `"` dropped onto `terms`, unless that leaves nothing or a lone `-`.
fn push_word(terms: &mut Vec<String>, w: &str) {
    let t = w.replace('"', "");
    if !t.is_empty() && t != "-" {
        terms.push(t);
    }
}

/// Reads `w` into `out` when it is an operator with a valid value (its `"` dropped), `parse_query`'s rule; false when
/// it is none, and so a word.
fn read_operator(out: &mut Query, w: &str) -> bool {
    let Some((name, value)) = w.split_once(':') else { return false };
    let value = value.replace('"', "");
    match (name.to_ascii_lowercase().as_str(), term_day(&value)) {
        ("app", _) if !value.is_empty() => out.apps.push(value.to_lowercase()),
        ("project", _) if !value.is_empty() => out.projects.push(value.to_lowercase()),
        ("on", Some(d)) => out.dates.push(DateTerm::On(d)),
        ("before", Some(d)) => out.dates.push(DateTerm::Before(d)),
        ("after", Some(d)) => out.dates.push(DateTerm::After(d)),
        ("has", _) if value.eq_ignore_ascii_case("picture") => out.has_picture = true,
        ("is", _) if value.eq_ignore_ascii_case("untagged") => out.untagged = true,
        _ => return false,
    }
    true
}

/// A date term's day: `today` or `yesterday` in any case, or exactly `YYYY-MM-DD` (ten chars, ASCII digits and `-` at
/// their places) that is a date. Anything else (`2026-1-5`, `26-12-04`) is none.
fn term_day(v: &str) -> Option<Day> {
    if v.eq_ignore_ascii_case("today") {
        Some(Day::Today)
    } else if v.eq_ignore_ascii_case("yesterday") {
        Some(Day::Yesterday)
    } else {
        let b = v.as_bytes();
        let at = |i: usize, c: &u8| if i == 4 || i == 7 { *c == b'-' } else { c.is_ascii_digit() };
        let shaped = b.len() == 10 && b.iter().enumerate().all(|(i, c)| at(i, c));
        shaped.then(|| NaiveDate::parse_from_str(v, "%Y-%m-%d").ok().map(Day::Date)).flatten()
    }
}

/// The body as searched (`links::strip_destinations`: links and images as their text, web addresses
/// kept, image-only lines and link reference definitions removed), without trailing whitespace, so a
/// snippet never ends in a line break.
fn fts_body(body: &str) -> String {
    let mut s = links::strip_destinations(body);
    s.truncate(s.trim_end().len());
    s
}

/// `s` as a JSON string.
fn json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if u32::from(c) < 0x20 => out.push_str(&format!("\\u{:04x}", u32::from(c))),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// `items` as a JSON array of strings, for `json_each`: one statement takes any number of values.
fn json_strings<'a>(items: impl IntoIterator<Item = &'a str>) -> String {
    format!("[{}]", items.into_iter().map(json_string).collect::<Vec<_>>().join(","))
}

/// `items` as a JSON array of numbers, for `json_each`.
fn json_ints(items: impl IntoIterator<Item = i64>) -> String {
    format!("[{}]", items.into_iter().map(|i| i.to_string()).collect::<Vec<_>>().join(","))
}

/// `backlinks`' rule by path, for the `/`-form paths in the JSON array `?1`: each row is a path and a
/// note (rowid) with a link whose path is that path, never the note at it nor a conflict copy.
const BACKLINKS_BY_PATH: &str = r"
    SELECT w.value, l.src FROM json_each(?1) w
    JOIN links l ON l.target_path = w.value
    JOIN notes s ON s.rowid = l.src
    WHERE replace(s.rel_path, '\', '/') != w.value AND s.conflict_copy = 0";

/// `backlinks`' rule by name, as `BACKLINKS_BY_PATH`: a link with the name of the note at the path, when
/// no other note has that name and the link's path is none or names no note. (`+` drops the column's
/// text affinity, which `notes_slash_path`, an index on an expression, can't serve.)
const BACKLINKS_BY_NAME: &str = r"
    SELECT w.value, l.src FROM json_each(?1) w
    JOIN notes n ON replace(n.rel_path, '\', '/') = w.value
    JOIN links l ON l.target_name = n.name_key
    JOIN notes s ON s.rowid = l.src
    WHERE l.src != n.rowid AND s.conflict_copy = 0
      AND (SELECT count(*) FROM notes WHERE name_key = n.name_key) = 1
      AND (l.target_path IS NULL
           OR NOT EXISTS (SELECT 1 FROM notes WHERE replace(rel_path, '\', '/') = +l.target_path))";

/// `backlinks`' rule by second try, as `BACKLINKS_BY_PATH`: the candidates, links with the name of the
/// note at the path whose own path names no note, each with its kind, its path and its note's `/`-form
/// path. A candidate counts when `second_try` reads its path as the note's (`backlink_sources`).
const BACKLINKS_BY_SECOND_TRY: &str = r"
    SELECT w.value, l.src, l.kind, l.target_path, replace(s.rel_path, '\', '/') FROM json_each(?1) w
    JOIN notes n ON replace(n.rel_path, '\', '/') = w.value
    JOIN links l ON l.target_name = n.name_key
    JOIN notes s ON s.rowid = l.src
    WHERE l.src != n.rowid AND s.conflict_copy = 0 AND l.target_path IS NOT NULL
      AND NOT EXISTS (SELECT 1 FROM notes WHERE replace(rel_path, '\', '/') = +l.target_path)";

/// `tags`' rows: per tag key, its display form in its newest note (the greatest `created_sort`, then
/// `id`), and its number of notes. One pass over `note_tags_key`; a key written in more than one form
/// asks `notes` which note is newest. Every `note_tags` row is a note's, under the id it is listed under
/// (`insert`, `rekey` and `take` move them together), so counting rows counts notes, duplicates included;
/// a conflict copy's rows are left out.
const NEWEST_TAG_NAMES: &str = concat!(
    "
    SELECT key,
           CASE WHEN min(display) = max(display) THEN min(display) ELSE
             (SELECT t2.display FROM note_tags t2 JOIN notes n ON n.id = t2.id
              WHERE t2.key = t.key AND n.conflict_copy = 0
              ORDER BY n.created_sort DESC, n.id DESC LIMIT 1) END,
           count(*)
    FROM note_tags t WHERE id NOT IN ",
    conflict_copies!("id"),
    " GROUP BY key ORDER BY count(*) DESC, key"
);

/// `apps`' rows, as `NEWEST_TAG_NAMES`: per bundle (`notes_bundle`), the app name of its newest note.
const NEWEST_APP_NAMES: &str = "
    SELECT bundle,
           CASE WHEN min(app) = max(app) THEN min(app) ELSE
             (SELECT n2.app FROM notes n2 WHERE n2.bundle = n.bundle AND n2.conflict_copy = 0
              ORDER BY n2.created_sort DESC, n2.id DESC LIMIT 1) END,
           count(*)
    FROM notes n WHERE bundle IS NOT NULL AND conflict_copy = 0 GROUP BY bundle ORDER BY count(*) DESC, bundle";

/// The folder of a `/`-form path; `None` at the root.
fn folder_of(slash: &str) -> Option<&str> {
    slash.rsplit_once('/').map(|(dir, _)| dir)
}

/// `resolve_link`'s second try at a link's stored `path`, for a link written in a note in `folder`: a
/// Markdown destination read from the root (`extract` joined it to the folder; Obsidian writes both
/// forms), or a wikilink path read from the folder. None at the root, where both reads are the first.
fn second_try(kind: LinkKind, path: &str, folder: Option<&str>) -> Option<String> {
    let folder = folder?;
    match kind {
        LinkKind::Markdown => path.strip_prefix(folder)?.strip_prefix('/').map(str::to_string),
        LinkKind::Wiki => Some(format!("{folder}/{path}")),
        LinkKind::Page => None,
    }
}

/// A stored `links.kind`.
fn link_kind(s: &str) -> Result<LinkKind> {
    LinkKind::parse(s).ok_or_else(|| IndexError::Corrupt(format!("link kind {s:?}")))
}

/// Where a file ranks among the files whose front matter claims `claim`: first the file at the path the
/// id is derived from (Nōtrino's first save of a file with no front matter wrote it there), then the
/// shortest path, in chars, then in byte order.
fn rank<'a>(claim: &str, rel: &'a str) -> (bool, usize, &'a [u8]) {
    (derived_id(Path::new(rel)).to_string() != claim, rel.chars().count(), rel.as_bytes())
}

/// Moves a row to another id, its tags with it (the FTS row is keyed by rowid and stays).
fn rekey(tx: &Transaction, rowid: i64, old_id: &str, new_id: &str, copy_of: Option<&str>) -> Result<()> {
    tx.execute("UPDATE notes SET id = ?2, copy_of = ?3 WHERE rowid = ?1", params![rowid, new_id, copy_of])?;
    tx.execute("UPDATE note_tags SET id = ?2 WHERE id = ?1", params![old_id, new_id])?;
    Ok(())
}

/// A listed file, as `settle` weighs it.
struct Listed {
    rowid: i64,
    /// The id it is listed under now.
    key: String,
    copy_of: Option<String>,
    rel: String,
    /// The id its front matter claims (or its path's, without one).
    claim: String,
    /// `derived_id(rel)`.
    own: String,
}

/// The files that can hold `claim` once something changed: its holder, its best-ranked copy, and a file
/// just indexed (listed under a `~` placeholder until `settle` lists it). Any other copy is outranked
/// by that best copy, so it stays a copy and nothing that depends on it changes.
fn contenders(tx: &Transaction, claim: &str) -> Result<Vec<Listed>> {
    let mut out = Vec::new();
    for sql in [
        "SELECT rowid, id, copy_of, rel_path FROM notes WHERE id = ?1 AND copy_of IS NULL",
        // `rank` order: a listed copy is never the file at its claim's path (that one always holds), and
        // SQLite's `length` counts chars and its text order is byte order.
        "SELECT rowid, id, copy_of, rel_path FROM notes WHERE copy_of = ?1 AND id NOT LIKE '~%'
         ORDER BY length(rel_path), rel_path LIMIT 1",
        "SELECT rowid, id, copy_of, rel_path FROM notes WHERE copy_of = ?1 AND id LIKE '~%'",
    ] {
        let mut st = tx.prepare_cached(sql)?;
        let rows = st.query_map([claim], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, String>(3)?))
        })?;
        for row in rows {
            let (rowid, key, copy_of, rel) = row?;
            let own = derived_id(Path::new(&rel)).to_string();
            out.push(Listed { rowid, claim: copy_of.clone().unwrap_or_else(|| key.clone()), key, copy_of, rel, own });
        }
    }
    Ok(out)
}

/// Lists again every file a change to the claims in `seeds` can reach, by the holder rule.
///
/// A file holds the id its front matter claims (it is listed under it) unless a better-ranked file
/// claims it too (`rank`), or the file at the path the id is derived from is listed under that id as a
/// copy. Otherwise it is a copy, listed under its own path's id with `copy_of` the claim. "Holds" is
/// the greatest solution of those rules: a loop of files that each claim the next one's path id (two
/// notes Nōtrino saved that swapped names) all hold, rather than all being copies, which would fit the
/// rules too. The greatest solution is unique, so the end state depends only on the files, never on
/// the order they arrive in, and every file is listed.
///
/// A file's listing depends on its claim's other claimants and on the file at its claim's path, so
/// the part a change reaches is the contenders for each seed and, for each of them, the contenders for
/// its own path's id, and so on. The rest of the index keeps its listing. Every copy of the claims weighed
/// is then marked a conflict copy or not against its holder as it now stands (`mark_conflict_copies`).
fn settle(tx: &Transaction, seeds: &[String]) -> Result<()> {
    let mut files: Vec<Listed> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut queue = seeds.to_vec();
    while let Some(claim) = queue.pop() {
        if seen.insert(claim.clone()) {
            for f in contenders(tx, &claim)? {
                queue.push(f.own.clone());
                files.push(f);
            }
        }
    }
    let mut best: std::collections::HashMap<&str, usize> = Default::default();
    for (i, f) in files.iter().enumerate() {
        let b = best.entry(f.claim.as_str()).or_insert(i);
        if rank(&f.claim, &f.rel) < rank(&files[*b].claim, &files[*b].rel) {
            *b = i;
        }
    }
    let by_own: std::collections::HashMap<&str, usize> = files.iter().enumerate().map(|(i, f)| (f.own.as_str(), i)).collect();
    // A claim whose path's file is not weighed here and is listed under it as a copy can't be held.
    let mut blocked: std::collections::HashMap<&str, bool> = Default::default();
    for f in &files {
        if !by_own.contains_key(f.claim.as_str()) && !blocked.contains_key(f.claim.as_str()) {
            let copy_there =
                tx.query_row("SELECT 1 FROM notes WHERE id = ?1 AND copy_of IS NOT NULL", [&f.claim], |_| Ok(())).optional()?.is_some();
            blocked.insert(f.claim.as_str(), copy_there);
        }
    }
    // From "all hold" down to the greatest solution; each pass only turns holders into copies.
    let mut holds = vec![true; files.len()];
    loop {
        let mut changed = false;
        for (i, f) in files.iter().enumerate() {
            let free = match by_own.get(f.claim.as_str()) {
                Some(&j) => holds[j],
                None => !blocked[f.claim.as_str()],
            };
            let h = f.claim == f.own || (best[f.claim.as_str()] == i && free);
            if h != holds[i] {
                holds[i] = h;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    // Rows that move step aside to an id of their own first (no ULID starts with `~`), so no two rows
    // ever share an id, even when two swap.
    let want = |i: usize| if holds[i] { (files[i].claim.as_str(), None) } else { (files[i].own.as_str(), Some(files[i].claim.as_str())) };
    let moving: Vec<usize> =
        (0..files.len()).filter(|&i| (files[i].key.as_str(), files[i].copy_of.as_deref()) != want(i)).collect();
    for &i in &moving {
        rekey(tx, files[i].rowid, &files[i].key, &format!("~{}", files[i].rel), files[i].copy_of.as_deref())?;
    }
    for &i in &moving {
        let (key, copy_of) = want(i);
        rekey(tx, files[i].rowid, &format!("~{}", files[i].rel), key, copy_of)?;
    }
    mark_conflict_copies(tx, &seen)
}

/// Sets `conflict_copy` on the rows of each of `claims`: 1 on a copy whose name is the holder's plus a same-id
/// suffix (`copies::is_same_id_copy`), 0 on any other copy, on the holder, and on every copy of a claim no file
/// holds. Every copy of a claim is weighed, not only `contenders`': a new holder can make one a conflict copy, or
/// stop it being one. Only rows whose mark changes are written.
fn mark_conflict_copies(tx: &Transaction, claims: &HashSet<String>) -> Result<()> {
    let mut holder = tx.prepare_cached("SELECT rowid, rel_path, conflict_copy FROM notes WHERE id = ?1 AND copy_of IS NULL")?;
    let mut copies_of = tx.prepare_cached("SELECT rowid, rel_path, conflict_copy FROM notes WHERE copy_of = ?1")?;
    let mut mark = tx.prepare_cached("UPDATE notes SET conflict_copy = ?2 WHERE rowid = ?1")?;
    let row = |r: &rusqlite::Row| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, bool>(2)?));
    for claim in claims {
        let held = holder.query_row([claim], row).optional()?;
        let mut rows: Vec<(i64, bool, bool)> = held.iter().map(|(rowid, _, was)| (*rowid, false, *was)).collect();
        for r in copies_of.query_map([claim], row)? {
            let (rowid, rel, was) = r?;
            let is = held.as_ref().is_some_and(|(_, note, _)| copies::is_same_id_copy(Path::new(&rel), Path::new(note)));
            rows.push((rowid, is, was));
        }
        for (rowid, is, was) in rows {
            if is != was {
                mark.execute(params![rowid, is])?;
            }
        }
    }
    Ok(())
}

/// Removes the note at `rel`, its rows in every table (`TABLES`), and returns the id it claimed.
fn take(tx: &Transaction, rel: &str) -> Result<Option<String>> {
    let found: Option<(i64, String, Option<String>)> = tx
        .query_row("SELECT rowid, id, copy_of FROM notes WHERE rel_path = ?1", [rel], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()?;
    let Some((rowid, id, copy_of)) = found else { return Ok(None) };
    for t in TABLES {
        match t.rows {
            NoteRows::Rowid(col) => tx.prepare_cached(&format!("DELETE FROM {} WHERE {col} = ?1", t.name))?.execute([rowid])?,
            NoteRows::Id(col) => tx.prepare_cached(&format!("DELETE FROM {} WHERE {col} = ?1", t.name))?.execute([&id])?,
            NoteRows::DropOnly => 0,
        };
    }
    Ok(Some(copy_of.unwrap_or(id)))
}

/// `rel` as a row's `rel_path` holds it: its OS path, as `to_string_lossy` gives it. Windows takes `/` as a separator
/// too (`Path` holds `a/b.md` and `a\b.md` equal), so there a `/` is written `\`: both name the one row. Elsewhere it
/// is unchanged.
fn rel_key(rel: &Path) -> std::borrow::Cow<'_, str> {
    let s = rel.to_string_lossy();
    if cfg!(windows) && s.contains('/') {
        return std::borrow::Cow::Owned(s.replace('/', "\\"));
    }
    s
}

/// Indexes `n` under a placeholder id, as a claimant of its id; `settle` then lists it, and the files its
/// claim and its path reach, by the holder rule.
fn insert(tx: &Transaction, n: &ParsedNote, ocr: &str, pending: usize) -> Result<()> {
    let claim = n.id.to_string();
    let rel = rel_key(&n.rel_path).into_owned();
    let old = take(tx, &rel)?;
    let (id, copy_of) = (format!("~{rel}"), Some(claim.clone()));
    let ctx = n.app_context.as_ref();
    let stem = n.rel_path.file_stem().map(|s| s.to_string_lossy()).unwrap_or_default();
    let day = capture_day(&n.created);
    let proj_key = ctx.map(|c| projects::proj_key(c.window.as_deref(), Some(&c.app), c.bundle.as_deref())).unwrap_or_default();
    tx.execute(
        "INSERT INTO notes(id, rel_path, created, created_sort, updated, first_line, has_attachments, ocr_pending,
                           copy_of, mtime_ns, ctime_ns, size, app, bundle, window, proj_key, name_key, day, body,
                           downloading, first_line_md, picture_kinds)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22)",
        params![
            id,
            rel,
            rfc(&n.created),
            sort_key(&n.created),
            n.updated.as_ref().map(rfc),
            n.first_line,
            !n.attachments.is_empty(),
            pending as i64,
            copy_of,
            n.stamp.mtime_ns,
            n.stamp.ctime_ns,
            i64::try_from(n.stamp.size).unwrap_or(i64::MAX),
            ctx.map(|c| c.app.as_str()),
            ctx.map(pages::app_key),
            ctx.and_then(|c| c.window.as_deref()),
            proj_key,
            links::name_key(&stem),
            day_text(day),
            n.body,
            n.downloading,
            n.first_line_md,
            n.picture_kinds.bits(),
        ],
    )?;
    let rowid = tx.last_insert_rowid();
    let mut st = tx.prepare_cached(
        "INSERT INTO links(src, kind, target_path, target_name, subpath, embed, text) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )?;
    for l in links::extract(&n.rel_path, &n.body) {
        st.execute(params![rowid, l.kind.as_str(), l.target_path, l.target_name, l.subpath, l.embed, l.text])?;
    }
    let mut st = tx.prepare_cached("INSERT INTO note_days(note, day, kind) VALUES (?1, ?2, ?3)")?;
    st.execute(params![rowid, day_text(day), "created"])?;
    for d in append_days(&n.body).into_iter().filter(|d| *d != day) {
        st.execute(params![rowid, day_text(d), "appended"])?;
    }
    let mut st = tx.prepare_cached("INSERT OR IGNORE INTO pins(note, page_uri) VALUES (?1, ?2)")?;
    for p in &n.pins {
        st.execute(params![rowid, p])?;
    }
    let mut keys = Vec::new();
    for t in &n.tags {
        tx.execute(
            "INSERT OR REPLACE INTO note_tags(id, key, display) VALUES (?1, ?2, ?3)",
            params![id, t.key, t.display],
        )?;
        keys.push(t.key.as_str());
    }
    tx.execute(
        "INSERT INTO notes_fts(rowid, body, tags, ocr) VALUES (?1, ?2, ?3, ?4)",
        params![rowid, fts_body(&n.body), keys.join(" "), ocr],
    )?;
    let mut seeds = vec![claim, derived_id(Path::new(&rel)).to_string()];
    seeds.extend(old);
    settle(tx, &seeds)
}

/// Removes the row at `rel` and lists again the files its claim and path reached (`settle`).
fn delete(tx: &Transaction, rel: &str) -> Result<()> {
    match take(tx, rel)? {
        Some(claim) => settle(tx, &[claim, derived_id(Path::new(rel)).to_string()]),
        None => Ok(()),
    }
}

#[cfg(any(test, feature = "test-seams"))]
thread_local! {
    /// Run once by `PictureMentions::resolve` on this thread, inside it: a test looks at the index lock from there.
    pub static WHILE_RESOLVING: std::cell::RefCell<Option<Box<dyn FnMut()>>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
thread_local! {
    /// How many times `quick_check` has run on this thread, for tests.
    static QUICK_CHECKS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Whether `meta` holds the `closed_clean` mark: the last session ended through `mark_closed_clean`. A missing `meta`
/// table, or a file too damaged to read it, reads as no mark.
fn has_clean_mark(conn: &Connection) -> bool {
    conn.query_row("SELECT 1 FROM meta WHERE key = 'closed_clean' AND value = '1'", [], |_| Ok(())).optional().is_ok_and(|r| r.is_some())
}

/// `Ok` when `PRAGMA quick_check` finds nothing wrong; else the first problem it names.
fn quick_check(conn: &Connection) -> Result<()> {
    #[cfg(test)]
    QUICK_CHECKS.with(|c| c.set(c.get() + 1));
    let mut st = conn.prepare("PRAGMA quick_check")?;
    let lines = st.query_map([], |r| r.get::<_, String>(0))?.collect::<std::result::Result<Vec<_>, _>>()?;
    if lines != ["ok"] {
        return Err(IndexError::Corrupt(format!("quick_check: {}", lines.first().map_or("no result", String::as_str))));
    }
    Ok(())
}

/// A note whose window title gave a project key, as candidates count it: its app (`notes.bundle`), its
/// day, the segments of its `proj_key` and its tag keys.
struct KeyedNote {
    bundle: Option<String>,
    day: String,
    segments: Vec<String>,
    tags: Vec<String>,
}

/// `part` of `whole`, as a fraction.
fn share(part: usize, whole: usize) -> f64 {
    part as f64 / whole as f64
}

/// The candidate `name` makes from its notes `own` (each holding it; at least one): their apps, days, and
/// the exact tag key carried by the most of them (the first key on a tie) when it covers `TAG_SHARE`.
fn tally(name: &str, own: &[&KeyedNote]) -> Candidate {
    let days: HashSet<&str> = own.iter().map(|n| n.day.as_str()).collect();
    let bundles: BTreeSet<&str> = own.iter().filter_map(|n| n.bundle.as_deref()).collect();
    let mut tags: BTreeMap<&str, usize> = BTreeMap::new();
    for t in own.iter().flat_map(|n| &n.tags) {
        *tags.entry(t).or_default() += 1;
    }
    let most = tags.values().copied().max().unwrap_or(0);
    let tag = tags.into_iter().find(|&(_, n)| n == most && share(n, own.len()) >= projects::TAG_SHARE);
    Candidate {
        name: name.to_string(),
        bundles: bundles.into_iter().map(String::from).collect(),
        notes: u32::try_from(own.len()).unwrap_or(u32::MAX),
        days: u32::try_from(days.len()).unwrap_or(u32::MAX),
        tag: tag.map(|(k, _)| k.to_string()),
    }
}

impl Index {
    /// Opens the index at `path`, made if missing. After a session that didn't end with `mark_closed_clean`, a file
    /// damaged anywhere is an `Err` (`quick_check`), not only one whose first pages are; after a clean close the check
    /// is skipped, and a file damaged since is still found by the first read or write that meets the damage. The mark
    /// is consumed by this open, so a session that doesn't end cleanly leaves none. The file is write-ahead (WAL),
    /// synced at checkpoints, so a write in progress never holds up a reader (`open_reader`). A write waits up to 5 s
    /// for another connection's. An index at an older schema is brought up to date by `UPGRADES`, one step at a time,
    /// in one transaction, when there are steps from its version; otherwise every table is dropped and made again, for
    /// a rebuild.
    pub fn open(path: &Path) -> Result<Index> {
        if let Some(p) = path.parent() {
            fs::create_dir_all(p)?;
        }
        let mut conn = Connection::open(path)?;
        conn.busy_timeout(Duration::from_secs(5))?;
        // As the history does. An index in memory keeps its own journal.
        conn.pragma_update_and_check(None, "journal_mode", "WAL", |r| r.get::<_, String>(0))?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.set_prepared_statement_cache_capacity(STATEMENTS);
        if !has_clean_mark(&conn) {
            quick_check(&conn)?;
        }
        // Immediate: the version is read under the write lock (waiting for another connection's), so two opens never
        // both upgrade one index.
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut v: i64 = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        for (from, step) in UPGRADES {
            if v == *from {
                step(&tx)?;
                v = from + 1;
            }
        }
        if v != SCHEMA_VERSION {
            for t in TABLES {
                tx.execute_batch(&format!("DROP TABLE IF EXISTS {}", t.name))?;
            }
        }
        tx.execute_batch(SCHEMA)?;
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        tx.execute("DELETE FROM meta WHERE key = 'closed_clean'", [])?;
        tx.commit()?;
        let mut ix = Index {
            conn,
            #[cfg(test)]
            tag_reads: Default::default(),
        };
        let parser: Option<String> = ix.conn.query_row("SELECT value FROM meta WHERE key = 'proj_parser'", [], |r| r.get(0)).optional()?;
        if parser.as_deref() != Some(&projects::PARSER_VERSION.to_string()) {
            ix.reparse_projects()?;
        }
        Ok(ix)
    }

    /// Opens the index file at `path`, which `open` made, read-only, for the window's reads: a write in progress never
    /// holds them up (the file is write-ahead). No check, no schema work, and the clean mark is left as it is. Its busy
    /// timeout and statement cache are `open`'s.
    pub fn open_reader(path: &Path) -> Result<Index> {
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.set_prepared_statement_cache_capacity(STATEMENTS);
        Ok(Index {
            conn,
            #[cfg(test)]
            tag_reads: Default::default(),
        })
    }

    /// Records that this session ends cleanly, so the next `open` skips its `quick_check`.
    pub fn mark_closed_clean(&self) -> Result<()> {
        self.conn.execute("INSERT OR REPLACE INTO meta(key, value) VALUES ('closed_clean', '1')", [])?;
        Ok(())
    }

    /// Whether the mark `mark_closed_clean` writes is in place now.
    pub fn is_marked_closed(&self) -> bool {
        has_clean_mark(&self.conn)
    }

    /// For the stall tests: holds a write open, as a rescan's commit does, until `end_held_write`: an exclusive
    /// transaction with a row written and not committed. In rollback-journal mode that blocks every other connection's
    /// reads; under WAL it blocks none. Every test of a held write uses this pair.
    #[cfg(any(test, feature = "test-seams"))]
    pub fn begin_held_write(&self) -> Result<()> {
        self.conn.execute_batch("BEGIN EXCLUSIVE")?;
        if let Err(e) = self.conn.execute("INSERT OR REPLACE INTO meta(key, value) VALUES ('held', '1')", []) {
            let _ = self.conn.execute_batch("ROLLBACK");
            return Err(e.into());
        }
        Ok(())
    }

    /// Ends `begin_held_write`'s write; nothing it wrote is kept (`ROLLBACK`).
    #[cfg(any(test, feature = "test-seams"))]
    pub fn end_held_write(&self) {
        if let Err(e) = self.conn.execute_batch("ROLLBACK") {
            log::warn!("ending a held index write: {e}");
        }
    }

    /// For the app's tests of an index damaged under its open connections: moves every page the log holds into the
    /// index file at `path` and empties the log (`wal_checkpoint(TRUNCATE)`), through a connection of its own, with no
    /// check or schema work. Panics when a read in progress keeps it from finishing.
    #[cfg(any(test, feature = "test-seams"))]
    pub fn checkpoint_file(path: &Path) -> Result<()> {
        let conn = Connection::open(path)?;
        conn.busy_timeout(Duration::from_secs(5))?;
        let blocked: i64 = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))?;
        assert_eq!(blocked, 0, "the checkpoint of {} didn't finish", path.display());
        Ok(())
    }

    /// For the same tests: commits a write to the first page of the index file at `path` alone (`application_id`),
    /// through a connection of its own, so every connection open on it drops the pages it cached and reads the file
    /// again.
    #[cfg(any(test, feature = "test-seams"))]
    pub fn touch_first_page(path: &Path) -> Result<()> {
        let conn = Connection::open(path)?;
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.pragma_update(None, "application_id", 1)?;
        Ok(())
    }

    /// Recomputes every note's `proj_key` from its own `window`, `app` and `bundle` columns (no file is
    /// read) and records the parser version, in one transaction. Returns the rows rewritten.
    pub fn reparse_projects(&mut self) -> Result<usize> {
        let tx = self.conn.transaction()?;
        let rows: Vec<(i64, Option<String>, Option<String>, Option<String>, String)> = {
            let mut st = tx.prepare("SELECT rowid, window, app, bundle, proj_key FROM notes")?;
            let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?;
            rows.collect::<std::result::Result<_, _>>()?
        };
        let mut n = 0;
        {
            let mut up = tx.prepare("UPDATE notes SET proj_key = ?1 WHERE rowid = ?2")?;
            for (rowid, window, app, bundle, old) in rows {
                let key = projects::proj_key(window.as_deref(), app.as_deref(), bundle.as_deref());
                if key != old {
                    up.execute(params![key, rowid])?;
                    n += 1;
                }
            }
        }
        tx.execute("INSERT OR REPLACE INTO meta(key, value) VALUES ('proj_parser', ?1)", [projects::PARSER_VERSION.to_string()])?;
        tx.commit()?;
        Ok(n)
    }

    #[cfg(test)]
    pub(crate) fn upsert(&mut self, n: &ParsedNote, ocr: &str) -> Result<()> {
        self.upsert_pending(n, ocr, 0)
    }

    /// Like `upsert`, recording how many of the note's screenshots still await OCR.
    pub fn upsert_pending(&mut self, n: &ParsedNote, ocr: &str, pending: usize) -> Result<()> {
        let tx = self.conn.transaction()?;
        insert(&tx, n, ocr, pending)?;
        tx.commit()?;
        Ok(())
    }

    pub fn remove(&mut self, rel: &Path) -> Result<()> {
        let tx = self.conn.transaction()?;
        delete(&tx, &rel_key(rel))?;
        tx.commit()?;
        Ok(())
    }

    /// Each indexed file's stamp, by path: its stat when it was last read.
    pub fn stamps(&self) -> Result<HashMap<PathBuf, Stamp>> {
        let mut st = self.conn.prepare_cached("SELECT rel_path, mtime_ns, ctime_ns, size FROM notes")?;
        let rows = st.query_map([], |r| {
            let size: i64 = r.get(3)?;
            Ok((PathBuf::from(r.get::<_, String>(0)?), Stamp { mtime_ns: r.get(1)?, ctime_ns: r.get(2)?, size: u64::try_from(size).unwrap_or(0) }))
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// The paths of the `downloading` rows: notes listed from their stand-ins (`note::stand_in_note`), never read here.
    pub fn downloading(&self) -> Result<HashSet<PathBuf>> {
        let mut st = self.conn.prepare_cached("SELECT rel_path FROM notes WHERE downloading = 1")?;
        let rows = st.query_map([], |r| r.get::<_, String>(0))?;
        rows.map(|r| Ok(PathBuf::from(r?))).collect()
    }

    /// Whether the row at `rel` holds its note's text: there is one, and it was read from the file (not `downloading`).
    pub fn holds_text(&self, rel: &Path) -> Result<bool> {
        let mut st = self.conn.prepare_cached("SELECT 1 FROM notes WHERE rel_path = ?1 AND downloading = 0")?;
        Ok(st.exists([rel_key(rel)])?)
    }

    /// The OCR text the row at `rel` holds, as search reads it; `None` when there is no row.
    pub fn indexed_ocr(&self, rel: &Path) -> Result<Option<String>> {
        let mut st = self.conn.prepare_cached(
            "SELECT f.ocr FROM notes n JOIN notes_fts f ON f.rowid = n.rowid WHERE n.rel_path = ?1",
        )?;
        Ok(st.query_row([rel_key(rel)], |r| r.get::<_, Option<String>>(0)).optional()?.map(Option::unwrap_or_default))
    }

    /// Upserts (each note with its OCR text and pending count) and removals, in one transaction,
    /// each through the holder rule as `upsert_pending` and `remove` apply it.
    pub fn apply(&mut self, upserts: &[(ParsedNote, String, usize)], removes: &[PathBuf]) -> Result<()> {
        let tx = self.conn.transaction()?;
        for (n, ocr, pending) in upserts {
            insert(&tx, n, ocr, *pending)?;
        }
        for rel in removes {
            delete(&tx, &rel_key(rel))?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Clears every note's rows (`TABLES`; `meta` stays) and indexes every note in the folder (`reconcile::scan`, `reconcile::read_note`)
    /// in one transaction: for a fresh index at open, while nothing else uses it. A stand-in
    /// (`NoteStore::is_stand_in`) is never read: with no row to keep, it is listed `downloading`
    /// (`reconcile::stand_in_of`), and in the report's `fetch`; nor is an OCR sidecar that is one (`local_ocr_text`).
    /// The report lists the copies found. A file that can't be
    /// read is skipped and reported; a root that can't be read is an `Err`, and nothing changes.
    pub fn rebuild_report(&mut self, store: &NoteStore) -> Result<Report> {
        let scan = reconcile::scan(store.root())?;
        let mut report = Report { skipped: scan.skipped, batches: 1, copies: scan.copies, ..Default::default() };
        let tx = self.conn.transaction()?;
        for t in TABLES.iter().filter(|t| !matches!(t.rows, NoteRows::DropOnly)) {
            tx.execute_batch(&format!("DELETE FROM {}", t.name))?;
        }
        for (rel, _) in scan.files {
            let in_cloud = store.is_stand_in(&store.root().join(&rel));
            let found = if in_cloud { reconcile::stand_in_of(store.root(), &rel) } else { reconcile::read_note(store, &rel) };
            match found {
                Ok(n) => {
                    // A sidecar in the cloud is never read: with no row to keep, the note has no OCR text.
                    insert(&tx, &n, &store.local_ocr_text(&n).unwrap_or_default(), store.pending_ocr(&n).len())?;
                    report.upserted += 1;
                    if in_cloud {
                        report.fetch.push(rel);
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => report.skipped.push((rel, e.to_string())),
            }
        }
        tx.commit()?;
        Ok(report)
    }

    /// `rebuild_report`'s count of notes indexed.
    pub fn rebuild(&mut self, store: &NoteStore) -> Result<usize> {
        self.rebuild_report(store).map(|r| r.upserted)
    }

    /// Fills in the tags of `notes` (their displays, by key) with one query for all of them.
    fn fill_tags<'a>(&self, notes: impl IntoIterator<Item = &'a mut NoteSummary>) -> Result<()> {
        let mut notes: Vec<&mut NoteSummary> = notes.into_iter().collect();
        if notes.is_empty() {
            return Ok(());
        }
        #[cfg(test)]
        self.tag_reads.set(self.tag_reads.get() + 1);
        let ids: Vec<String> = notes.iter().map(|n| n.id.to_string()).collect();
        let mut st = self.conn.prepare_cached(
            "SELECT id, display FROM note_tags WHERE id IN (SELECT value FROM json_each(?1)) ORDER BY id, key",
        )?;
        let mut rows = st.query([json_strings(ids.iter().map(String::as_str))])?;
        let mut by_id: HashMap<String, Vec<String>> = HashMap::new();
        while let Some(r) = rows.next()? {
            by_id.entry(r.get(0)?).or_default().push(r.get(1)?);
        }
        for (n, id) in notes.iter_mut().zip(&ids) {
            n.tags = by_id.get(id).cloned().unwrap_or_default();
        }
        Ok(())
    }

    pub fn recent(&self, before: Option<(DateTime<FixedOffset>, Ulid)>, limit: usize) -> Result<Vec<NoteSummary>> {
        let (bs, bid) = match before {
            Some((t, id)) => (Some(sort_key(&t)), id.to_string()),
            None => (None, String::new()),
        };
        self.listed(
            "SELECT id, rel_path, created, first_line, has_attachments, copy_of IS NOT NULL, downloading, first_line_md, picture_kinds FROM notes
             WHERE conflict_copy = 0 AND (?1 IS NULL OR created_sort < ?1 OR (created_sort = ?1 AND id < ?3))
             ORDER BY created_sort DESC, id DESC LIMIT ?2",
            params![bs, limit as i64, bid],
        )
    }

    /// The notes whose label (the first line; the file's stem, as `name_key` folds it, when the first line is blank)
    /// holds `needle`'s characters in order, ASCII case aside (SQLite `LIKE`, its wildcards in `needle` taken as
    /// written), newest first, at most `limit`, strictly older than `before` (created, then id: `recent`'s keyset).
    /// The labels only: no full-text search, no snippet.
    pub fn labels_like(&self, needle: &str, before: Option<(DateTime<FixedOffset>, Ulid)>, limit: usize) -> Result<Vec<NoteSummary>> {
        let mut pattern = String::from("%");
        for c in needle.chars() {
            if matches!(c, '%' | '_' | '\\') {
                pattern.push('\\');
            }
            pattern.push(c);
            pattern.push('%');
        }
        let (bs, bid) = match before {
            Some((t, id)) => (Some(sort_key(&t)), id.to_string()),
            None => (None, String::new()),
        };
        self.listed(
            r"SELECT id, rel_path, created, first_line, has_attachments, copy_of IS NOT NULL, downloading, first_line_md, picture_kinds FROM notes
             WHERE conflict_copy = 0
               AND (CASE WHEN trim(first_line) = '' THEN name_key ELSE first_line END) LIKE ?1 ESCAPE '\'
               AND (?3 IS NULL OR created_sort < ?3 OR (created_sort = ?3 AND id < ?4))
             ORDER BY created_sort DESC, id DESC LIMIT ?2",
            params![pattern, limit as i64, bs, bid],
        )
    }

    /// A page's notes, newest first (`PageCursor`'s order), `limit` at most from where `seek` says.
    /// A Day page lists its created notes, then the ones appended to on it, every one under its day;
    /// the others list each note `Created` under `notes.day`. `After` reads the `limit` nearest newer
    /// notes and still returns them newest first.
    pub fn page(&self, q: &PageQuery, seek: &Seek, limit: usize) -> Result<Vec<PageNote>> {
        use rusqlite::types::Value;
        let tuple = |c: &PageCursor| -> [Value; 4] {
            let k = match c.kind {
                DayKind::Created => 0,
                DayKind::Appended => -1,
            };
            [day_text(c.day).into(), Value::Integer(k), sort_key(&c.created).into(), c.id.to_string().into()]
        };
        let none = || [Value::Null, Value::Null, Value::Null, Value::Null];
        let (below, above, last_day) = match seek {
            Seek::Newest => (none(), none(), Value::Null),
            Seek::Before(c) => (tuple(c), none(), Value::Null),
            Seek::After(c) => (none(), tuple(c), Value::Null),
            Seek::From(d) => (none(), none(), day_text(*d).into()),
        };
        let key = page_key(q).map_or(Value::Null, Value::Text);
        let binds = std::iter::once(key).chain(below).chain(above).chain([last_day, Value::Integer(limit as i64)]);
        let newer = matches!(seek, Seek::After(_));
        let mut out = self.read_page(&page_sql(page_rows(q), newer), rusqlite::params_from_iter(binds))?;
        if newer {
            out.reverse();
        }
        Ok(out)
    }

    /// How many notes a page lists, and the days of its oldest and newest.
    pub fn page_stats(&self, q: &PageQuery) -> Result<PageStats> {
        let mut st = self.conn.prepare_cached(&page_stats_sql(q))?;
        let read = |r: &rusqlite::Row| -> rusqlite::Result<(i64, Option<String>, Option<String>)> {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        };
        let (count, first, last) = match page_key(q) {
            Some(key) => st.query_row([key], read)?,
            None => st.query_row([], read)?,
        };
        let day = |d: Option<String>| d.as_deref().map(parse_day).transpose();
        Ok(PageStats { count: u32::try_from(count).unwrap_or(u32::MAX), first: day(first)?, last: day(last)? })
    }

    /// The note at `rel` as the page `q` lists it (`page_rows`: the day and kind are the page's), or
    /// `None` when the page doesn't list it or the index doesn't have it.
    pub fn page_note(&self, q: &PageQuery, rel: &Path) -> Result<Option<PageNote>> {
        let sql = format!(
            "WITH p(note, day, k) AS ({})
             SELECT {PAGE_COLUMNS} FROM p JOIN notes n ON n.rowid = p.note WHERE n.rel_path = ?2 ORDER BY p.k LIMIT 1",
            page_rows(q)
        );
        let rel = rel_key(rel);
        Ok(self.read_page(&sql, params![page_key(q), rel.as_ref()])?.pop())
    }

    /// The notes at `rels`, in that order, each `Created` under its own day; a path the index doesn't
    /// list, a conflict copy's included, is skipped.
    pub fn page_notes(&self, rels: &[PathBuf]) -> Result<Vec<PageNote>> {
        let rels: Vec<String> = rels.iter().map(|r| rel_key(r).into_owned()).collect();
        let sql = format!(
            "WITH p(note, day, k, at) AS
               (SELECT n.rowid, n.day, 0, w.key FROM json_each(?1) w JOIN notes n ON n.rel_path = w.value
                WHERE n.conflict_copy = 0)
             SELECT {PAGE_COLUMNS} FROM p JOIN notes n ON n.rowid = p.note ORDER BY p.at"
        );
        self.read_page(&sql, [json_strings(rels.iter().map(String::as_str))])
    }

    /// The heat map's counts from `from` to `to`, both included, ascending, only days with a count. `All`
    /// and `Day` count `note_days` rows (spec §11: a note appended to counts on that day too); `Tag`,
    /// `App` and `Project` count the page's notes by `notes.day`.
    pub fn heat(&self, q: &PageQuery, from: NaiveDate, to: NaiveDate) -> Result<Vec<(NaiveDate, u32)>> {
        let sql = match q {
            PageQuery::All | PageQuery::Day(_) => {
                concat!(
                    "SELECT day, count(*) FROM note_days WHERE day BETWEEN ?2 AND ?3 AND note NOT IN ",
                    conflict_copies!("rowid"),
                    " GROUP BY day ORDER BY day"
                )
                .to_string()
            }
            PageQuery::Tag(_) | PageQuery::App(_) | PageQuery::Project(_) | PageQuery::Untagged => format!(
                "WITH p(note, day, k) AS ({}) SELECT day, count(*) FROM p WHERE day BETWEEN ?2 AND ?3 GROUP BY day ORDER BY day",
                page_rows(q)
            ),
        };
        let mut st = self.conn.prepare_cached(&sql)?;
        let rows = st.query_map(params![page_key(q), day_text(from), day_text(to)], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })?;
        rows.map(|row| {
            let (day, n) = row?;
            Ok((parse_day(&day)?, u32::try_from(n).unwrap_or(u32::MAX)))
        })
        .collect()
    }

    /// The names in window titles worth suggesting as projects (spec §12), most notes first, then by
    /// name. Every segment of every `proj_key` is counted. A segment beside another in at least
    /// `CO_SHARE` of its own notes is a file in that project and never a candidate when the other has
    /// more notes, or as many and is `confirmed` (confirming a project never brings up its files). A
    /// `dismissed` name shadows nothing (window chrome dismissed leaves the project it hid), unless it is
    /// confirmed too. The rest need `MIN_NOTES` notes on `MIN_DAYS` days and must be neither confirmed
    /// nor dismissed. Names are compared after `links::name_key`.
    pub fn project_candidates(&self, confirmed: &[String], dismissed: &[String]) -> Result<Vec<Candidate>> {
        let notes = self.keyed_notes(None)?;
        let mut by_segment: HashMap<&str, Vec<&KeyedNote>> = HashMap::new();
        for n in &notes {
            for s in &n.segments {
                by_segment.entry(s).or_default().push(n);
            }
        }
        let confirmed: HashSet<String> = confirmed.iter().map(|k| links::name_key(k)).collect();
        let dismissed: HashSet<String> = dismissed.iter().map(|k| links::name_key(k)).collect();
        // Each segment as a known name: Some(true) confirmed, Some(false) dismissed only, None neither.
        let known: HashMap<&str, Option<bool>> = by_segment
            .keys()
            .map(|s| {
                let key = links::name_key(s);
                (*s, if confirmed.contains(&key) { Some(true) } else { dismissed.contains(&key).then_some(false) })
            })
            .collect();
        let shadows = |other: &str, beside: usize, own: usize| {
            let theirs = by_segment[other].len();
            share(beside, own) >= projects::CO_SHARE
                && match known[other] {
                    Some(true) => theirs >= own,
                    Some(false) => false,
                    None => theirs > own,
                }
        };
        let shadowed = |segment: &str, own: &[&KeyedNote]| {
            let mut beside: HashMap<&str, usize> = HashMap::new();
            for s in own.iter().flat_map(|n| &n.segments).filter(|s| *s != segment) {
                *beside.entry(s).or_default() += 1;
            }
            beside.into_iter().any(|(s, n)| shadows(s, n, own.len()))
        };
        let mut out: Vec<Candidate> = by_segment
            .iter()
            .filter(|(segment, _)| known[*segment].is_none())
            .filter(|(segment, own)| !shadowed(segment, own))
            .map(|(segment, own)| tally(segment, own))
            .filter(|c| c.notes >= projects::MIN_NOTES && c.days >= projects::MIN_DAYS)
            .collect();
        out.sort_by(|a, b| b.notes.cmp(&a.notes).then_with(|| a.name.cmp(&b.name)));
        Ok(out)
    }

    /// `name` (after `links::name_key`) as a candidate whatever the thresholds and shadowing: a
    /// suggestion's preview. `None` when no note's title holds it.
    pub fn candidate(&self, name: &str) -> Result<Option<Candidate>> {
        let name = links::name_key(name);
        let sep = projects::SEP;
        let notes = self.keyed_notes(Some(&format!("{sep}{name}{sep}")))?;
        let own: Vec<&KeyedNote> = notes.iter().collect();
        Ok((!own.is_empty()).then(|| tally(&name, &own)))
    }

    /// The notes with a project key (only those whose key holds `needle`, when given), each with its tag
    /// keys (`note_tags` is keyed by `notes.id`).
    fn keyed_notes(&self, needle: Option<&str>) -> Result<Vec<KeyedNote>> {
        let mut st = self.conn.prepare_cached(
            "SELECT n.rowid, n.bundle, n.day, n.proj_key, t.key FROM notes n LEFT JOIN note_tags t ON t.id = n.id
             WHERE n.proj_key <> '' AND n.conflict_copy = 0 AND (?1 IS NULL OR instr(n.proj_key, ?1) > 0) ORDER BY n.rowid",
        )?;
        let mut rows = st.query([needle])?;
        let mut out: Vec<KeyedNote> = Vec::new();
        let mut last = None;
        while let Some(r) = rows.next()? {
            let rowid: i64 = r.get(0)?;
            if last != Some(rowid) {
                last = Some(rowid);
                let key: String = r.get(3)?;
                let segments = key.split(projects::SEP).filter(|s| !s.is_empty()).map(String::from).collect();
                out.push(KeyedNote { bundle: r.get(1)?, day: r.get(2)?, segments, tags: Vec::new() });
            }
            if let (Some(tag), Some(n)) = (r.get::<_, Option<String>>(4)?, out.last_mut()) {
                n.tags.push(tag);
            }
        }
        Ok(out)
    }

    /// The Today page's digest: the `days` most recent days before `before` with a created note, newest
    /// first, each with its number of created notes and the first lines of its newest notes, `lines` at
    /// most, newest first (a note whose first line is blank gives none).
    pub fn recent_days(&self, before: NaiveDate, days: usize, lines: usize) -> Result<Vec<DayDigest>> {
        let found: Vec<(String, i64)> = {
            let mut st = self.conn.prepare_cached(RECENT_DAY_COUNTS)?;
            let rows = st.query_map(params![day_text(before), days as i64], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect::<std::result::Result<_, _>>()?
        };
        let mut st = self.conn.prepare_cached(
            "SELECT first_line FROM notes WHERE day = ?1 AND conflict_copy = 0 ORDER BY created_sort DESC, id DESC",
        )?;
        let mut out = Vec::with_capacity(found.len());
        for (day, count) in found {
            let mut first_lines = Vec::new();
            let mut rows = st.query([&day])?;
            while first_lines.len() < lines {
                let Some(r) = rows.next()? else { break };
                let line: String = r.get(0)?;
                if !line.trim().is_empty() {
                    first_lines.push(line);
                }
            }
            out.push(DayDigest { day: parse_day(&day)?, count: u32::try_from(count).unwrap_or(u32::MAX), first_lines });
        }
        Ok(out)
    }

    /// The `PAGE_COLUMNS` rows of `sql`, in its order, each a `PageNote`. Their tags, pins and backlinks
    /// take one read each for the whole result.
    fn read_page(&self, sql: &str, p: impl rusqlite::Params) -> Result<Vec<PageNote>> {
        let (mut out, mut rowids) = (Vec::new(), Vec::new());
        {
            let mut st = self.conn.prepare_cached(sql)?;
            let mut rows = st.query(p)?;
            while let Some(r) = rows.next()? {
                let day: String = r.get(7)?;
                let ocr: Option<String> = r.get(13)?;
                out.push(PageNote {
                    note: summary(r)?,
                    day: parse_day(&day)?,
                    kind: if r.get::<_, i64>(8)? == 0 { DayKind::Created } else { DayKind::Appended },
                    app: r.get(9)?,
                    bundle: r.get(10)?,
                    window: r.get(11)?,
                    body: r.get(12)?,
                    ocr_first: first_ocr_line(ocr.as_deref().unwrap_or_default()),
                    backlinks: 0,
                    pins: Vec::new(),
                });
                rowids.push(r.get::<_, i64>(14)?);
            }
        }
        if out.is_empty() {
            return Ok(out);
        }
        self.fill_tags(out.iter_mut().map(|n| &mut n.note))?;
        let mut pins: HashMap<i64, Vec<String>> = HashMap::new();
        {
            let mut st = self.conn.prepare_cached(
                "SELECT note, page_uri FROM pins WHERE note IN (SELECT value FROM json_each(?1)) ORDER BY note, rowid",
            )?;
            let mut rows = st.query([json_ints(rowids.iter().copied())])?;
            while let Some(r) = rows.next()? {
                pins.entry(r.get(0)?).or_default().push(r.get(1)?);
            }
        }
        let rels: Vec<PathBuf> = out.iter().map(|n| n.note.rel_path.clone()).collect();
        let backlinks = self.backlink_counts(&rels)?;
        for (n, rowid) in out.iter_mut().zip(&rowids) {
            n.pins = pins.get(rowid).cloned().unwrap_or_default();
            n.backlinks = backlinks.get(&n.note.rel_path).copied().unwrap_or(0);
        }
        Ok(out)
    }

    /// Notes with at least one screenshot still awaiting OCR.
    pub fn ocr_pending(&self) -> Result<Vec<PathBuf>> {
        let mut st = self.conn.prepare_cached("SELECT rel_path FROM notes WHERE ocr_pending > 0 ORDER BY created_sort, id")?;
        let v = st.query_map([], |r| r.get::<_, String>(0))?.collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(v.into_iter().map(PathBuf::from).collect())
    }

    /// Searches word terms, phrases, `#tag` filters and operators (`parse_query`); all are ANDed. `search_in` on the
    /// local day with no projects, so `project:` finds nothing here.
    ///
    /// Word terms are quoted prefixes over body, tags and OCR, ranked by `bm25` with weights
    /// body 1.0, tags 4.0, OCR 0.5, then newest first. A phrase matches its words in order, its last word a prefix
    /// while its quote is open. A tag filter is complete when whitespace
    /// follows it in the query and partial when the query ends right after it. A partial tag
    /// matches note tags by prefix (`#wo` finds `#work` and `#workshop`). A complete tag matches
    /// the key itself or keys under it (`#project ` finds `#project/notrino`, not `#projection`).
    /// A complete tag that no note has falls back to prefix. `-#tag` and `-word` leave out the notes the tag or the
    /// word would find. `app:` finds the notes captured in an app whose name (`apps`) contains its value, `project:`
    /// those a project whose name contains it lists (its page's rows, `PROJECT_ROWS`), case-insensitively. `on:`,
    /// `before:` and `after:` hold together on one of the days a note was written (created or appended: `note_days`),
    /// `before:` and `after:` strictly. `has:picture` finds the notes with pictures of their own (`has_attachments`),
    /// `is:untagged` those with no tag (`UNTAGGED`). A query with no words and no phrases lists matches
    /// newest first; its line is the text around the note's first matched tag in the body's first
    /// `TAG_SCAN_CHARS` chars (`tag_snippet`), else (or with no `#` filter) the first line. A matched tag is marked in any
    /// body line, as a word match is, and each hit lists the tags that matched (`SearchHit::tag_hits`); what the query
    /// leaves out and operator values are never marked.
    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<SearchHit>> {
        self.search_in(query, &SearchContext::local(), limit)
    }

    /// `search` with `ctx`'s day for `today` and `yesterday` and its rules for `project:`.
    pub fn search_in(&self, query: &str, ctx: &SearchContext, limit: usize) -> Result<Vec<SearchHit>> {
        let Some(SearchMatch { fts, filters, mut binds, tags }) = self.search_match(query, ctx)? else { return Ok(vec![]) };
        binds.push((limit as i64).into());
        let lim = binds.len();
        let sql = if fts {
            format!(
                "SELECT n.id, n.rel_path, n.created, n.first_line, n.has_attachments, n.copy_of IS NOT NULL, n.downloading,
                        snippet(notes_fts, 0, char(2), char(3), '…', 12),
                        snippet(notes_fts, 2, char(2), char(3), '…', 12), n.first_line_md, n.picture_kinds
                 FROM notes_fts JOIN notes n ON n.rowid = notes_fts.rowid
                 WHERE notes_fts MATCH ?1 AND n.conflict_copy = 0{filters}
                 ORDER BY bm25(notes_fts, 1.0, 4.0, 0.5), n.created_sort DESC LIMIT ?{lim}"
            )
        } else {
            // With no `#` filter there is no tag to find in the body: no body is read.
            let body = if tags.is_empty() {
                "''".to_string()
            } else {
                format!("coalesce(substr((SELECT body FROM notes_fts WHERE rowid = n.rowid), 1, {TAG_SCAN_CHARS}), '')")
            };
            format!(
                "SELECT n.id, n.rel_path, n.created, n.first_line, n.has_attachments, n.copy_of IS NOT NULL, n.downloading,
                        {body}, '', n.first_line_md, n.picture_kinds
                 FROM notes n WHERE n.conflict_copy = 0{filters}
                 ORDER BY n.created_sort DESC, n.id DESC LIMIT ?{lim}"
            )
        };
        let mut st = self.conn.prepare_cached(&sql)?;
        let mut rows = st.query(rusqlite::params_from_iter(binds))?;
        let mut out = Vec::new();
        while let Some(r) = rows.next()? {
            let note = summary(r)?;
            // With words, the body's snippet; without, the body's start (`TAG_SCAN_CHARS`), or nothing with no `#` filter.
            let body: String = r.get(7)?;
            let (snippet, in_ocr) = if !fts {
                (tag_snippet(&body, &tags).unwrap_or_else(|| note.first_line.clone()), false)
            } else if body.contains('\u{2}') {
                (if tags.is_empty() { body } else { mark_tags(&body, &tags) }, false)
            } else {
                let ocr_snip: String = r.get(8)?;
                if ocr_snip.contains('\u{2}') {
                    (ocr_snip, true)
                } else {
                    (note.first_line.clone(), false)
                }
            };
            out.push(SearchHit { note, snippet, in_ocr, tag_hits: Vec::new() });
        }
        drop(rows);
        self.fill_tags(out.iter_mut().map(|h| &mut h.note))?;
        for h in &mut out {
            h.tag_hits = h.note.tags.iter().filter(|d| tags.iter().any(|f| f.matches(&d.to_lowercase()))).cloned().collect();
        }
        Ok(out)
    }

    /// How many notes `search` finds for `query` with no limit, and the days of the oldest and newest: one count over
    /// the same match. An empty query (`Query::is_empty`) finds none. `search_stats_in` on the local day with no
    /// projects.
    pub fn search_stats(&self, query: &str) -> Result<PageStats> {
        self.search_stats_in(query, &SearchContext::local())
    }

    /// `search_stats` with `ctx` as `search_in` takes it.
    pub fn search_stats_in(&self, query: &str, ctx: &SearchContext) -> Result<PageStats> {
        let Some(SearchMatch { fts, filters, binds, .. }) = self.search_match(query, ctx)? else {
            return Ok(PageStats::default());
        };
        let sql = if fts {
            format!(
                "SELECT count(*), min(n.day), max(n.day) FROM notes_fts JOIN notes n ON n.rowid = notes_fts.rowid
                 WHERE notes_fts MATCH ?1 AND n.conflict_copy = 0{filters}"
            )
        } else {
            format!("SELECT count(*), min(n.day), max(n.day) FROM notes n WHERE n.conflict_copy = 0{filters}")
        };
        let mut st = self.conn.prepare_cached(&sql)?;
        let (count, first, last) = st.query_row(rusqlite::params_from_iter(binds), |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, Option<String>>(2)?))
        })?;
        let day = |d: Option<String>| d.as_deref().map(parse_day).transpose();
        Ok(PageStats { count: u32::try_from(count).unwrap_or(u32::MAX), first: day(first)?, last: day(last)? })
    }

    /// What `search_in` and `search_stats_in` match for `query` (`None`: an empty query): the FTS expression when it
    /// has words or phrases (bound first, as `?1`), then its filters on `n`: each `#tag`'s and each `-#tag`'s, one for
    /// the `-word`s and `-"phrase"`s, each `app:`'s and `project:`'s, one for the date terms, `has:picture`'s and
    /// `is:untagged`'s.
    fn search_match(&self, query: &str, ctx: &SearchContext) -> Result<Option<SearchMatch>> {
        let q = parse_query(query);
        if q.is_empty() {
            return Ok(None);
        }
        let mut binds: Vec<rusqlite::types::Value> = Vec::new();
        let fts = q.fts();
        if let Some(f) = &fts {
            binds.push(f.clone().into());
        }
        // Binds `v`; its number.
        let mut bind = |v: String| {
            binds.push(v.into());
            binds.len()
        };
        let mut filters = String::new();
        let mut tags = Vec::new();
        let mut known = self.conn.prepare_cached(
            "SELECT 1 FROM note_tags WHERE key = ?1 OR substr(key, 1, length(?1) + 1) = ?1 || '/' LIMIT 1",
        )?;
        for (t, excluded) in q.tags.iter().map(|t| (t, false)).chain(q.not_tags.iter().map(|t| (t, true))) {
            let exact = t.complete && known.exists([&t.key])?;
            let n = bind(t.key.clone());
            let not = if excluded { "NOT " } else { "" };
            filters += &if exact {
                format!(
                    " AND {not}EXISTS (SELECT 1 FROM note_tags t WHERE t.id = n.id AND \
                     (t.key = ?{n} OR substr(t.key, 1, length(?{n}) + 1) = ?{n} || '/'))"
                )
            } else {
                format!(
                    " AND {not}EXISTS (SELECT 1 FROM note_tags t WHERE t.id = n.id AND \
                     substr(t.key, 1, length(?{n})) = ?{n})"
                )
            };
            if !excluded {
                tags.push(TagFilter { key: t.key.clone(), exact });
            }
        }
        if !q.not_terms.is_empty() || !q.not_phrases.is_empty() {
            let terms = q.not_terms.iter().map(|t| format!("\"{t}\"*"));
            let phrases = q.not_phrases.iter().map(Phrase::fts);
            let n = bind(terms.chain(phrases).collect::<Vec<_>>().join(" OR "));
            filters += &format!(" AND n.rowid NOT IN (SELECT rowid FROM notes_fts WHERE notes_fts MATCH ?{n})");
        }
        if !q.apps.is_empty() {
            let apps = self.apps()?;
            for a in &q.apps {
                let keys = apps.iter().filter(|c| c.display.to_lowercase().contains(a.as_str())).map(|c| c.key.as_str());
                let n = bind(json_strings(keys));
                filters += &format!(" AND n.bundle IN (SELECT value FROM json_each(?{n}))");
            }
        }
        for p in &q.projects {
            let rules = ctx.projects.iter().filter(|r| r.name.to_lowercase().contains(p.as_str()));
            let arms: Vec<String> = rules
                .map(|r| {
                    let rows = PROJECT_ROWS.replace("?1", &format!("?{}", bind(project_key(r))));
                    format!("n.rowid IN (WITH p(note, day, k) AS ({rows}) SELECT note FROM p)")
                })
                .collect();
            filters += &if arms.is_empty() { " AND 0".to_string() } else { format!(" AND ({})", arms.join(" OR ")) };
        }
        if !q.dates.is_empty() {
            let mut held = String::new();
            for t in &q.dates {
                let (op, day) = match *t {
                    DateTerm::On(d) => ("=", d),
                    DateTerm::Before(d) => ("<", d),
                    DateTerm::After(d) => (">", d),
                };
                let day = match day {
                    Day::Today => ctx.today,
                    Day::Yesterday => ctx.today.pred_opt().unwrap_or(ctx.today),
                    Day::Date(d) => d,
                };
                held += &format!(" AND d.day {op} ?{}", bind(day_text(day)));
            }
            filters += &format!(" AND EXISTS (SELECT 1 FROM note_days d WHERE d.note = n.rowid{held})");
        }
        if q.has_picture {
            filters += " AND n.has_attachments = 1";
        }
        if q.untagged {
            filters += &format!(" AND {UNTAGGED}");
        }
        Ok(Some(SearchMatch { fts: fts.is_some(), filters, binds, tags }))
    }

    /// One per tag key, named as its newest note wrote it, most notes first, then by key. A listed copy (a
    /// duplicate) counts like any other note; a conflict copy, in no list, counts nowhere.
    pub fn tags(&self) -> Result<Vec<TagCount>> {
        self.counted(NEWEST_TAG_NAMES, |key, display, count| TagCount { display, key, count })
    }

    /// One per app (`notes.bundle`), named as its newest note named it, most notes first, then by key.
    /// Copies count as in `tags`.
    pub fn apps(&self) -> Result<Vec<AppCount>> {
        self.counted(NEWEST_APP_NAMES, |key, display, count| AppCount { display, key, count })
    }

    /// The `(key, name, count)` rows of a `NEWEST_*_NAMES` query, each made into a `T`.
    fn counted<T>(&self, sql: &str, make: impl Fn(String, String, u32) -> T) -> Result<Vec<T>> {
        let mut st = self.conn.prepare_cached(sql)?;
        let rows = st.query_map([], |r| {
            let count: i64 = r.get(2)?;
            Ok(make(r.get(0)?, r.get(1)?, u32::try_from(count).unwrap_or(u32::MAX)))
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// The file that holds `id`. Never a copy, even one listed under `id` because `id` is derived from its
    /// path: a copy claims another id.
    pub fn path_for_id(&self, id: Ulid) -> Result<Option<PathBuf>> {
        let mut st = self.conn.prepare_cached("SELECT rel_path FROM notes WHERE id = ?1 AND copy_of IS NULL")?;
        let mut rows = st.query([id.to_string()])?;
        Ok(match rows.next()? {
            Some(r) => Some(PathBuf::from(r.get::<_, String>(0)?)),
            None => None,
        })
    }

    /// The id the file at `rel` claims, when the index lists it under `id` as a copy (its front matter
    /// claims an id that a file with a shorter path holds). `None` for a holder or an unknown file.
    pub fn copy_of(&self, id: Ulid, rel: &Path) -> Result<Option<Ulid>> {
        let mut st = self.conn.prepare_cached("SELECT copy_of FROM notes WHERE id = ?1 AND rel_path = ?2 AND copy_of IS NOT NULL")?;
        let claim: Option<String> = st.query_row(params![id.to_string(), rel_key(rel)], |r| r.get(0)).optional()?;
        claim.map(|c| Ulid::from_string(&c).map_err(|_| IndexError::Corrupt(c.clone()))).transpose()
    }

    pub fn id_for_path(&self, rel: &Path) -> Result<Option<Ulid>> {
        let mut st = self.conn.prepare_cached("SELECT id FROM notes WHERE rel_path = ?1")?;
        let mut rows = st.query([rel_key(rel)])?;
        match rows.next()? {
            Some(r) => {
                let id: String = r.get(0)?;
                Ok(Some(Ulid::from_string(&id).map_err(|_| IndexError::Corrupt(id.clone()))?))
            }
            None => Ok(None),
        }
    }

    /// (copy, note) for every listed copy whose name is its holder's plus a same-id suffix (they leave the lists).
    pub fn conflict_copies(&self) -> Result<Vec<(PathBuf, PathBuf)>> {
        self.copy_pairs(true)
    }

    /// (copy, note) for every other copy: Finder's `note copy.md` and the like, still listed with "· copy".
    pub fn duplicates(&self) -> Result<Vec<(PathBuf, PathBuf)>> {
        self.copy_pairs(false)
    }

    /// Each copy whose `conflict_copy` is `conflict`, with the file that holds the id it claims, by copy path. A copy
    /// of an id no file holds (the file at the id's path is listed there as a copy of another) has no note to pair
    /// with, and is left out.
    fn copy_pairs(&self, conflict: bool) -> Result<Vec<(PathBuf, PathBuf)>> {
        let mut st = self.conn.prepare_cached(
            "SELECT c.rel_path, h.rel_path FROM notes c JOIN notes h ON h.id = c.copy_of AND h.copy_of IS NULL
             WHERE c.copy_of IS NOT NULL AND c.conflict_copy = ?1",
        )?;
        let rows = st.query_map([conflict], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        let mut out = Vec::new();
        for row in rows {
            let (copy, note) = row?;
            out.push((PathBuf::from(copy), PathBuf::from(note)));
        }
        out.sort();
        Ok(out)
    }

    /// The notes a query selects (`summary`'s seven columns), in its order, with their tags.
    fn listed(&self, sql: &str, p: impl rusqlite::Params) -> Result<Vec<NoteSummary>> {
        let mut out = Vec::new();
        {
            let mut st = self.conn.prepare_cached(sql)?;
            let mut rows = st.query(p)?;
            while let Some(r) = rows.next()? {
                out.push(summary(r)?);
            }
        }
        self.fill_tags(&mut out)?;
        Ok(out)
    }

    /// The note at the `/`-form path `slash`, as listed.
    fn note_at(&self, slash: &str) -> Result<Option<PathBuf>> {
        let mut st = self
            .conn
            .prepare_cached(r"SELECT rel_path FROM notes WHERE replace(rel_path, '\', '/') = ?1 ORDER BY rel_path LIMIT 1")?;
        Ok(st.query_row([slash], |r| r.get::<_, String>(0)).optional()?.map(PathBuf::from))
    }

    /// The links of the note at `rel` as written (`links::extract`), in document order; none for a path
    /// the index doesn't list.
    pub fn links_from(&self, rel: &Path) -> Result<Vec<RawLink>> {
        let mut st = self.conn.prepare_cached(
            r"SELECT l.kind, l.target_path, l.target_name, l.subpath, l.embed, l.text
              FROM notes n JOIN links l ON l.src = n.rowid
              WHERE replace(n.rel_path, '\', '/') = ?1 ORDER BY l.rowid",
        )?;
        let rows = st.query_map([links::slash_path(rel)], |r| {
            let link = RawLink {
                kind: LinkKind::Wiki,
                target_path: r.get(1)?,
                target_name: r.get(2)?,
                subpath: r.get(3)?,
                embed: r.get(4)?,
                text: r.get(5)?,
            };
            Ok((r.get::<_, String>(0)?, link))
        })?;
        rows.map(|row| {
            let (kind, link) = row?;
            Ok(RawLink { kind: link_kind(&kind)?, ..link })
        })
        .collect()
    }

    /// Where `link`, written in the note at `src`, leads now (spec §10 "Resolution"). Nothing is
    /// written, so a rename or delete outside Nōtrino changes only the answer.
    /// 1. A page link: its page, if the address still parses.
    /// 2. The note at the link's path. A Markdown destination is also read from the root (Obsidian
    ///    writes both forms), and a wikilink path from `src`'s folder.
    /// 3. The note with the link's name: the one, or of several the one in `src`'s folder, or else all
    ///    of them, ambiguous.
    ///
    /// Copies are files like any other.
    pub fn resolve_link(&self, src: &Path, link: &RawLink) -> Result<Resolved> {
        if link.kind == LinkKind::Page {
            let page = link.target_path.as_deref().and_then(PageUri::parse);
            return Ok(page.map_or(Resolved::Unresolved, Resolved::Page));
        }
        let src = links::slash_path(src);
        let folder = folder_of(&src);
        if let Some(path) = &link.target_path {
            for p in std::iter::once(path.clone()).chain(second_try(link.kind, path, folder)) {
                if let Some(rel) = self.note_at(&p)? {
                    return Ok(Resolved::Note(rel));
                }
            }
        }
        let Some(name) = &link.target_name else { return Ok(Resolved::Unresolved) };
        // Shortest path first: SQLite's `length` counts chars, and its text order is byte order.
        let mut st = self.conn.prepare_cached(
            r"SELECT rel_path FROM notes WHERE name_key = ?1 ORDER BY length(rel_path), replace(rel_path, '\', '/')",
        )?;
        let named: Vec<String> = st.query_map([name], |r| r.get(0))?.collect::<std::result::Result<_, _>>()?;
        let beside: Vec<&String> =
            named.iter().filter(|r| folder_of(&links::slash_path(Path::new(r.as_str()))) == folder).collect();
        Ok(match (named.as_slice(), beside.as_slice()) {
            ([], _) => Resolved::Unresolved,
            ([one], _) => Resolved::Note(PathBuf::from(one)),
            (_, [one]) => Resolved::Note(PathBuf::from(one)),
            _ => Resolved::Ambiguous(named.into_iter().map(PathBuf::from).collect()),
        })
    }

    /// The notes (rowids) that link to each `/`-form path in `slash`, by `backlinks`' rule: one query
    /// per part of the rule, whatever the number of paths. A path with none is absent.
    fn backlink_sources(&self, slash: &[String]) -> Result<HashMap<String, HashSet<i64>>> {
        let paths = json_strings(slash.iter().map(String::as_str));
        let mut out: HashMap<String, HashSet<i64>> = HashMap::new();
        for sql in [BACKLINKS_BY_PATH, BACKLINKS_BY_NAME] {
            let mut st = self.conn.prepare_cached(sql)?;
            let mut rows = st.query([&paths])?;
            while let Some(r) = rows.next()? {
                out.entry(r.get(0)?).or_default().insert(r.get(1)?);
            }
        }
        let mut st = self.conn.prepare_cached(BACKLINKS_BY_SECOND_TRY)?;
        let mut rows = st.query([&paths])?;
        while let Some(r) = rows.next()? {
            let (path, kind, target, src_path): (String, String, String, String) =
                (r.get(0)?, r.get(2)?, r.get(3)?, r.get(4)?);
            if second_try(link_kind(&kind)?, &target, folder_of(&src_path)).as_deref() == Some(path.as_str()) {
                out.entry(path).or_default().insert(r.get(1)?);
            }
        }
        Ok(out)
    }

    /// The notes that link to the note at `rel` (spec §7 "Links to a single note"), each once, newest
    /// first, never the note itself nor a conflict copy:
    /// - a link whose path is `rel`'s;
    /// - a link whose path names no note and whose path read the second way (`resolve_link`'s second
    ///   try: a Markdown destination from the root, a wikilink path from the linking note's folder) is
    ///   `rel`'s;
    /// - a link with the name of the note at `rel`, when no other note has that name and the link's
    ///   path is none or names no note.
    ///
    /// So a link that `resolve_link` settles by folder counts here only when the name is unique, and a
    /// path the index doesn't list has only the links written with its path.
    pub fn backlinks(&self, rel: &Path) -> Result<Vec<NoteSummary>> {
        let slash = links::slash_path(rel);
        let sources = self.backlink_sources(std::slice::from_ref(&slash))?.remove(&slash).unwrap_or_default();
        let rowids = json_ints(sources);
        self.listed(
            "SELECT id, rel_path, created, first_line, has_attachments, copy_of IS NOT NULL, downloading, first_line_md, picture_kinds FROM notes
             WHERE rowid IN (SELECT value FROM json_each(?1)) AND conflict_copy = 0 ORDER BY created_sort DESC, id DESC",
            [rowids],
        )
    }

    /// How many notes `backlinks` lists for each of `rels`, in one query per part of its rule. A note
    /// with none is absent.
    pub fn backlink_counts(&self, rels: &[PathBuf]) -> Result<HashMap<PathBuf, u32>> {
        let slash: Vec<String> = rels.iter().map(|r| links::slash_path(r)).collect();
        let sources = self.backlink_sources(&slash)?;
        Ok(rels
            .iter()
            .zip(&slash)
            .filter_map(|(rel, s)| sources.get(s).map(|n| (rel.clone(), u32::try_from(n.len()).unwrap_or(u32::MAX))))
            .collect())
    }

    /// The notes whose body links to `page`'s address, each once, newest first. A pin is not a link.
    pub fn linked_here(&self, page: &PageUri) -> Result<Vec<NoteSummary>> {
        self.listed(
            "SELECT id, rel_path, created, first_line, has_attachments, copy_of IS NOT NULL, downloading, first_line_md, picture_kinds FROM notes
             WHERE rowid IN (SELECT src FROM links WHERE target_path = ?1 AND kind = ?2) AND conflict_copy = 0
             ORDER BY created_sort DESC, id DESC",
            params![page.to_uri(), LinkKind::Page.as_str()],
        )
    }

    /// The notes pinned to `page` (a `pins` row for its address), holders and listed copies alike: by
    /// `created`, oldest first, then by id.
    pub fn pinned(&self, page: &PageUri) -> Result<Vec<PathBuf>> {
        let mut st = self.conn.prepare_cached(
            "SELECT rel_path FROM notes WHERE rowid IN (SELECT note FROM pins WHERE page_uri = ?1) AND conflict_copy = 0
             ORDER BY created_sort, id",
        )?;
        let rows = st.query_map([page.to_uri()], |r| r.get::<_, String>(0))?;
        rows.map(|r| Ok(PathBuf::from(r?))).collect()
    }

    /// The notes with the tag `key` or one under it (`hobby` covers `hobby/soup`, not `hobbyx`), newest first, conflict copies
    /// left out. `key` is the lowercase key.
    pub fn notes_tagged(&self, key: &str) -> Result<Vec<NoteRef>> {
        self.note_refs(
            "SELECT id, rel_path FROM notes n WHERE conflict_copy = 0 AND EXISTS (SELECT 1 FROM note_tags t WHERE t.id = n.id
               AND (t.key = ?1 OR substr(t.key, 1, length(?1) + 1) = ?1 || '/'))
             ORDER BY created_sort DESC, id DESC",
            [key],
        )
    }

    /// The notes `q` lists, each once, newest first (`created_sort`, then id).
    pub fn page_refs(&self, q: &PageQuery) -> Result<Vec<NoteRef>> {
        let sql = format!(
            "WITH p(note, day, k) AS ({})
             SELECT id, rel_path FROM notes WHERE rowid IN (SELECT note FROM p) ORDER BY created_sort DESC, id DESC",
            page_rows(q)
        );
        self.note_refs(&sql, rusqlite::params_from_iter(page_key(q)))
    }

    /// The notes `search_stats_in` counts for `query`, newest first.
    pub fn search_refs(&self, query: &str, ctx: &SearchContext) -> Result<Vec<NoteRef>> {
        let Some(SearchMatch { fts, filters, binds, .. }) = self.search_match(query, ctx)? else { return Ok(vec![]) };
        let sql = if fts {
            format!(
                "SELECT n.id, n.rel_path FROM notes_fts JOIN notes n ON n.rowid = notes_fts.rowid
                 WHERE notes_fts MATCH ?1 AND n.conflict_copy = 0{filters} ORDER BY n.created_sort DESC, n.id DESC"
            )
        } else {
            format!(
                "SELECT n.id, n.rel_path FROM notes n WHERE n.conflict_copy = 0{filters}
                 ORDER BY n.created_sort DESC, n.id DESC"
            )
        };
        self.note_refs(&sql, rusqlite::params_from_iter(binds))
    }

    /// The tags `notes` have, by exact key: each with how many of them have it, named as `tags` names it, most notes
    /// first, then by key.
    pub fn tags_among(&self, notes: &[NoteRef]) -> Result<Vec<TagCount>> {
        let ids: Vec<String> = notes.iter().map(|n| n.id.to_string()).collect();
        let mut st = self.conn.prepare_cached(
            "SELECT key, min(display), count(*) FROM note_tags WHERE id IN (SELECT value FROM json_each(?1))
             GROUP BY key ORDER BY count(*) DESC, key",
        )?;
        let rows = st.query_map([json_strings(ids.iter().map(String::as_str))], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?))
        })?;
        let rows = rows.collect::<std::result::Result<Vec<_>, _>>()?;
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        let names: HashMap<String, String> = self.tags()?.into_iter().map(|t| (t.key, t.display)).collect();
        Ok(rows
            .into_iter()
            .map(|(key, own, count)| TagCount {
                display: names.get(&key).cloned().unwrap_or(own),
                key,
                count: u32::try_from(count).unwrap_or(u32::MAX),
            })
            .collect())
    }

    /// How each of `notes` that has exactly the tag `key` spells it (its own `note_tags.display`), by note id.
    pub fn tag_spellings(&self, notes: &[NoteRef], key: &str) -> Result<HashMap<Ulid, String>> {
        let ids: Vec<String> = notes.iter().map(|n| n.id.to_string()).collect();
        let mut st = self.conn.prepare_cached(
            "SELECT id, display FROM note_tags WHERE key = ?2 AND id IN (SELECT value FROM json_each(?1))",
        )?;
        let rows = st.query_map(params![json_strings(ids.iter().map(String::as_str)), key], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        let mut out = HashMap::new();
        for row in rows {
            let (id, display) = row?;
            if let Ok(id) = Ulid::from_string(&id) {
                out.insert(id, display);
            }
        }
        Ok(out)
    }

    /// The notes a rename of the tag `key` (and the tags under it) touches: `notes_tagged`, plus the notes pinned to
    /// the tag's page or one under it, plus the notes whose body links to one. Each once, newest first, conflict
    /// copies left out.
    pub fn notes_for_tag_rename(&self, key: &str) -> Result<Vec<NoteRef>> {
        let uri = PageUri::Tag(key.to_string()).to_uri();
        self.note_refs(
            "SELECT id, rel_path FROM notes n WHERE conflict_copy = 0 AND (
               EXISTS (SELECT 1 FROM note_tags t WHERE t.id = n.id
                 AND (t.key = ?1 OR substr(t.key, 1, length(?1) + 1) = ?1 || '/'))
               OR EXISTS (SELECT 1 FROM pins p WHERE p.note = n.rowid
                 AND (p.page_uri = ?2 OR substr(p.page_uri, 1, length(?2) + 1) = ?2 || '/'))
               OR EXISTS (SELECT 1 FROM links l WHERE l.src = n.rowid AND l.kind = ?3
                 AND (l.target_path = ?2 OR substr(l.target_path, 1, length(?2) + 1) = ?2 || '/')))
             ORDER BY created_sort DESC, id DESC",
            params![key, uri, LinkKind::Page.as_str()],
        )
    }

    /// What the index says about `pictures` (paths from the root, `/` or OS form), the pictures of the note at `note`:
    /// the queries of `pictures_linked_elsewhere`, and nothing on disk. Its `resolve` looks on disk, after the lock.
    /// - While any other note is still downloading, every picture is kept: a note not downloaded has no text to look in.
    /// - A picture another note has a link row to (`![[x.png]]`) is kept: by `links.target_path`, or, with no path, by
    ///   the file's name (kept to be safe).
    /// - Each other picture is open, with the picture lines (`![`) of the other notes' bodies, which the links table
    ///   doesn't hold (`![](…)`, the form the app writes).
    ///
    /// Conflict copies count: the file is theirs too.
    pub fn picture_mentions(&self, note: &Path, pictures: &[PathBuf]) -> Result<PictureMentions> {
        let own = links::slash_path(note);
        let mut m = PictureMentions { kept: HashSet::new(), open: HashMap::new(), lines: Vec::new() };
        let mut downloading = self.conn.prepare_cached(
            r"SELECT 1 FROM notes WHERE downloading = 1 AND replace(rel_path, '\', '/') != ?1 LIMIT 1",
        )?;
        if downloading.exists([&own])? {
            m.kept = pictures.iter().cloned().collect();
            return Ok(m);
        }
        let mut by = self.conn.prepare_cached(
            r"SELECT 1 FROM links l JOIN notes s ON s.rowid = l.src
              WHERE replace(s.rel_path, '\', '/') != ?1
                AND (l.target_path = ?2 OR (l.target_path IS NULL AND l.target_name = ?3)) LIMIT 1",
        )?;
        for pic in pictures {
            let slash = links::slash_path(pic);
            let name = slash.rsplit('/').next().unwrap_or(&slash);
            if by.exists(params![own, slash, name])? {
                m.kept.insert(pic.clone());
            } else {
                m.open.insert(slash, pic.clone());
            }
        }
        if m.open.is_empty() {
            return Ok(m);
        }
        let mut st = self.conn.prepare_cached(
            r"SELECT rel_path, body FROM notes WHERE replace(rel_path, '\', '/') != ?1 AND instr(body, '![') > 0",
        )?;
        let mut rows = st.query([&own])?;
        while let Some(r) = rows.next()? {
            let (rel, body) = (PathBuf::from(r.get::<_, String>(0)?), r.get::<_, String>(1)?);
            let lines = body.lines().filter(|l| l.trim_start().starts_with("![")).map(|l| (rel.clone(), l.to_string()));
            m.lines.extend(lines);
        }
        Ok(m)
    }

    /// The pictures among `pictures` (paths from the root, `/` or OS form) that some note other than `note` shows
    /// or links to, `root` being the notes folder: `picture_mentions`, then its `resolve`.
    /// - a link row (`![[x.png]]`): by `links.target_path`, or, with no path, by the file's name (kept to be safe);
    /// - a picture line (`![](…)`, the form the app writes), which the links table doesn't hold: read from the
    ///   note's body here, each resolved for its own note as the app resolves it for display
    ///   (`pictures::resolve_picture`), so a same-named picture in another folder is not this one.
    ///
    /// Conflict copies count: the file is theirs too. While any other note is still downloading, every picture is
    /// kept: a note not downloaded has no text to look in. No note file is read.
    pub fn pictures_linked_elsewhere(&self, root: &Path, note: &Path, pictures: &[PathBuf]) -> Result<HashSet<PathBuf>> {
        Ok(self.picture_mentions(note, pictures)?.resolve(root))
    }

    /// The notes `sql` selects (`id`, `rel_path`), as references; a row whose id isn't one is left out.
    fn note_refs(&self, sql: &str, p: impl rusqlite::Params) -> Result<Vec<NoteRef>> {
        let mut st = self.conn.prepare_cached(sql)?;
        let rows = st.query_map(p, |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        let mut out = Vec::new();
        for row in rows {
            let (id, rel) = row?;
            if let Ok(id) = Ulid::from_string(&id) {
                out.push(NoteRef { id, rel_path: PathBuf::from(rel) });
            }
        }
        Ok(out)
    }

    /// The pictures recorded with `hash`.
    pub fn pictures_with_hash(&self, hash: &[u8; 32]) -> Result<Vec<PictureRow>> {
        let mut st = self.conn.prepare_cached("SELECT rel_path, size, mtime_ns, hash FROM pictures WHERE hash = ?1")?;
        let rows = st.query_map([&hash[..]], |r| {
            let hash: Vec<u8> = r.get(3)?;
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?, hash))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (rel, size, mtime_ns, hash) = row?;
            // A row whose hash isn't 32 bytes was not written here; it matches nothing.
            if let Ok(hash) = <[u8; 32]>::try_from(hash) {
                out.push(PictureRow { rel_path: PathBuf::from(rel), size: size as u64, mtime_ns, hash });
            }
        }
        Ok(out)
    }

    /// Records `row`, replacing the row for the same path.
    pub fn record_picture(&self, row: &PictureRow) -> Result<()> {
        self.conn
            .prepare_cached("INSERT OR REPLACE INTO pictures(rel_path, size, mtime_ns, hash) VALUES (?1, ?2, ?3, ?4)")?
            .execute(params![rel_key(&row.rel_path), row.size as i64, row.mtime_ns, &row.hash[..]])?;
        Ok(())
    }

    /// Drops the row for the picture at `rel_path`, if any.
    pub fn forget_picture(&self, rel_path: &Path) -> Result<()> {
        self.conn.prepare_cached("DELETE FROM pictures WHERE rel_path = ?1")?.execute([rel_key(rel_path)])?;
        Ok(())
    }

    /// Every note as one line of `|`-separated fields, sorted: its listing, tags and FTS columns, then
    /// its app, name, day and body columns and its `links`, `note_days` and `pins` rows (sorted), with
    /// `NULL` told from empty where a column can hold both. Line breaks are written `\n`.
    pub fn dump(&self) -> Result<Vec<String>> {
        let mut st = self.conn.prepare(
            "SELECT n.id, n.rel_path, IFNULL(n.copy_of,''), n.conflict_copy, n.downloading, n.created, IFNULL(n.updated,''), n.first_line, n.has_attachments, n.ocr_pending,
                    (SELECT group_concat(key || '=' || display, ',') FROM
                       (SELECT key, display FROM note_tags WHERE id = n.id ORDER BY key)),
                    (SELECT body FROM notes_fts WHERE rowid = n.rowid),
                    (SELECT ocr FROM notes_fts WHERE rowid = n.rowid),
                    quote(n.app), quote(n.bundle), quote(n.window), n.proj_key, n.name_key, n.day, n.body,
                    (SELECT group_concat(r, ';') FROM
                       (SELECT kind || ',' || quote(target_path) || ',' || quote(target_name) || ',' || quote(subpath)
                               || ',' || embed || ',' || quote(text) AS r
                        FROM links WHERE src = n.rowid ORDER BY r)),
                    (SELECT group_concat(day || '=' || kind, ',') FROM
                       (SELECT day, kind FROM note_days WHERE note = n.rowid ORDER BY day)),
                    (SELECT group_concat(page_uri, ',') FROM
                       (SELECT page_uri FROM pins WHERE note = n.rowid ORDER BY page_uri))
             FROM notes n",
        )?;
        let width = st.column_count();
        let mut rows = st.query([])?;
        let mut out = Vec::new();
        while let Some(r) = rows.next()? {
            let mut fields = Vec::with_capacity(width);
            for i in 0..width {
                fields.push(match r.get_ref(i)? {
                    rusqlite::types::ValueRef::Null => String::new(),
                    rusqlite::types::ValueRef::Integer(v) => v.to_string(),
                    rusqlite::types::ValueRef::Text(t) => String::from_utf8_lossy(t).replace('\n', "\\n"),
                    v => return Err(IndexError::Corrupt(format!("dump: column {i} holds {:?}", v.data_type()))),
                });
            }
            out.push(fields.join("|"));
        }
        out.sort();
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::note::{parse_note, AppContext};
    use crate::store::NoteStore;
    use chrono::{DateTime, FixedOffset};
    use std::fs;
    use std::path::PathBuf;
    use std::slice::from_ref;
    use ulid::Ulid;

    /// Busy or locked (another connection holds the file) is told apart from damage: the file must be left alone.
    #[test]
    fn busy_and_locked_are_not_damage() {
        let sqlite = |code| IndexError::Sqlite(rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(code), None));
        for code in [rusqlite::ffi::SQLITE_BUSY, rusqlite::ffi::SQLITE_LOCKED] {
            assert!(sqlite(code).is_busy() && !sqlite(code).is_corrupt(), "{code}");
        }
        for e in [sqlite(rusqlite::ffi::SQLITE_CORRUPT), sqlite(rusqlite::ffi::SQLITE_NOTADB), IndexError::Corrupt("x".into())] {
            assert!(!e.is_busy() && e.is_corrupt(), "{e}");
        }
        assert!(!sqlite(rusqlite::ffi::SQLITE_FULL).is_busy());
    }

    /// The check runs on a new index and after an unclean close; a clean close skips it once, the mark being consumed.
    #[test]
    fn the_check_runs_only_after_an_unclean_close() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("index.db");
        let runs = || QUICK_CHECKS.with(std::cell::Cell::get);
        let before = runs();
        let ix = Index::open(&path).unwrap();
        assert_eq!(runs() - before, 1, "new index");
        ix.mark_closed_clean().unwrap();
        drop(ix);
        let ix = Index::open(&path).unwrap();
        assert_eq!(runs() - before, 1, "after a clean close");
        assert!(!ix.is_marked_closed(), "the open consumed the mark");
        drop(ix);
        let _ = Index::open(&path).unwrap();
        assert_eq!(runs() - before, 2, "after an unclean close");
    }

    /// With no `meta` table to hold a mark, the check runs.
    #[test]
    fn a_missing_meta_table_reads_as_unclean() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("index.db");
        let ix = Index::open(&path).unwrap();
        ix.mark_closed_clean().unwrap();
        ix.conn.execute_batch("DROP TABLE meta").unwrap();
        drop(ix);
        let before = QUICK_CHECKS.with(std::cell::Cell::get);
        Index::open(&path).unwrap();
        assert_eq!(QUICK_CHECKS.with(std::cell::Cell::get) - before, 1);
    }

    /// `ix`'s journal mode.
    fn journal_mode(ix: &Index) -> String {
        ix.conn.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap()
    }

    /// `setup`'s index file, opened read-only (`Index::open_reader`).
    fn reader(d: &Path) -> Index {
        Index::open_reader(&d.join(crate::hidden::DIR).join("index.db")).unwrap()
    }

    /// The writer keeps a write-ahead log, synced at checkpoints: its writes never block a reader.
    #[test]
    fn open_sets_wal_and_synchronous_normal() {
        let (_d, _s, ix) = setup();
        let synchronous: i64 = ix.conn.query_row("PRAGMA synchronous", [], |r| r.get(0)).unwrap();
        assert_eq!((journal_mode(&ix).as_str(), synchronous), ("wal", 1));
    }

    /// A write held open on the index (a rescan's commit) doesn't hold up the reader: it reads, at once, what was
    /// committed before.
    #[test]
    fn a_reader_reads_while_a_write_is_held() {
        let (d, s, mut ix) = setup();
        add(&s, &mut ix, "first", "2026-11-08T09:00:00-08:00");
        add(&s, &mut ix, "second", "2026-11-08T09:01:00-08:00");
        let reader = reader(d.path());
        assert_eq!(journal_mode(&reader), "wal");
        ix.begin_held_write().unwrap();
        let start = std::time::Instant::now();
        let read = reader.recent(None, 5);
        let took = start.elapsed();
        ix.end_held_write();
        assert_eq!(read.unwrap().len(), 2);
        let bound = crate::fixtures::time_limit(crate::seams::BOUND.as_millis() as u64);
        assert!(took < bound, "the reader waited {} ms (limit {} ms)", took.as_millis(), bound.as_millis());
    }

    /// A write the writer commits shows in the reader's next read.
    #[test]
    fn a_reader_sees_a_committed_write() {
        let (d, s, mut ix) = setup();
        let reader = reader(d.path());
        assert!(reader.search("okapi", 10).unwrap().is_empty());
        let r = s.create("okapi tracks", &[], None, dt("2026-11-08T09:00:00-08:00")).unwrap();
        ix.upsert(&s.read(&r.rel_path).unwrap(), "").unwrap();
        assert_eq!(reader.search("okapi", 10).unwrap().len(), 1);
    }

    /// The reader is read-only: a write through it fails, and the file keeps no mark of it.
    #[test]
    fn a_reader_refuses_writes() {
        let (d, _s, ix) = setup();
        let reader = reader(d.path());
        assert!(reader.mark_closed_clean().is_err());
        assert!(!ix.is_marked_closed());
    }

    fn dt(s: &str) -> DateTime<FixedOffset> {
        DateTime::parse_from_rfc3339(s).unwrap()
    }
    fn setup() -> (tempfile::TempDir, NoteStore, Index) {
        let d = tempfile::tempdir().unwrap();
        let s = NoteStore::open(d.path()).unwrap();
        let ix = Index::open(&d.path().join(crate::hidden::DIR).join("index.db")).unwrap();
        (d, s, ix)
    }
    fn reindex(s: &NoteStore, ix: &mut Index, rel: &Path) {
        let n = s.read(rel).unwrap();
        ix.upsert_pending(&n, &s.ocr_text(&n), s.pending_ocr(&n).len()).unwrap();
    }
    /// An index with no file behind it, for tests that build many.
    fn mem() -> Index {
        Index::open(Path::new(":memory:")).unwrap()
    }
    /// `setup` with an index in memory.
    fn setup_mem() -> (tempfile::TempDir, NoteStore, Index) {
        let d = tempfile::tempdir().unwrap();
        let s = NoteStore::open(d.path()).unwrap();
        (d, s, mem())
    }
    fn add(s: &NoteStore, ix: &mut Index, body: &str, at: &str) -> crate::note::NoteRef {
        let r = s.create(body, &[], None, dt(at)).unwrap();
        reindex(&s, ix, &r.rel_path);
        r
    }

    #[test]
    fn search_finds_body_and_tags() {
        let (_d, s, mut ix) = setup();
        add(&s, &mut ix, "hello world #sailing", "2026-11-08T09:00:00-08:00");
        add(&s, &mut ix, "other", "2026-11-08T09:01:00-08:00");
        assert_eq!(ix.search("world", 10).unwrap().len(), 1);
        assert_eq!(ix.search("sailing", 10).unwrap().len(), 1);
    }

    #[test]
    fn search_prefix_every_term() {
        let (_d, s, mut ix) = setup();
        add(&s, &mut ix, "Herb patch windows", "2026-11-08T09:00:00-08:00");
        assert_eq!(ix.search("herb pat", 10).unwrap().len(), 1);
        assert_eq!(ix.search("pat win", 10).unwrap().len(), 1, "an earlier term is a prefix too");
        assert_eq!(ix.search("win herb", 10).unwrap().len(), 1, "any order");
        assert!(ix.search("pat xyz", 10).unwrap().is_empty(), "every term is required");
    }

    #[test]
    fn search_special_chars_never_error() {
        let (_d, s, mut ix) = setup();
        add(&s, &mut ix, "hello", "2026-11-08T09:00:00-08:00");
        for q in [
            "\"", "a\"b", "*", "-x", "a:b", "(x", "NEAR", "AND", "x OR", "\" \"", "#", "#\"", "#*", "#(", "# #", "#-", "#/", "app:\"", "-\"",
            "-#", "on:", "project:\"x", "\"a", "-", "is:untagged -x", "-#-", "a -#/ -b",
        ] {
            assert!(ix.search(q, 10).is_ok(), "{q}");
        }
        assert!(ix.search("", 10).unwrap().is_empty());
    }

    fn ids(h: Vec<SearchHit>) -> Vec<Ulid> {
        h.into_iter().map(|h| h.note.id).collect()
    }
    fn id_set(h: Vec<SearchHit>) -> std::collections::BTreeSet<Ulid> {
        ids(h).into_iter().collect()
    }

    #[test]
    fn parse_query_splits_terms_and_tags() {
        let q = parse_query("#Work  lun\"ch #  #, #CAFÉ x");
        let t = |k: &str, complete| TagTerm { key: k.into(), complete };
        assert_eq!(q.terms, ["lunch", "x"]);
        assert_eq!(q.tags, [t("work", true), t("café", true)]);
        assert_eq!(parse_query("x #wo").tags, [t("wo", false)]);
        assert_eq!(parse_query("x #wo ").tags, [t("wo", true)]);
        assert!(parse_query(" # #, ").is_empty());
        // A run of only digits is not a tag (Obsidian's rule): the whole term is a word.
        let q = parse_query("#123 #a1");
        assert_eq!(q.terms, ["#123"]);
        assert_eq!(q.tags, [t("a1", false)]);
        let q = parse_query("#- #/ #1_");
        assert_eq!(q.terms, ["#-", "#/"]);
        assert_eq!(q.tags, [t("1_", false)]);
    }

    #[test]
    fn parse_query_reads_operators() {
        let q = parse_query("App:chrome project:\"Home office\" on:today BEFORE:2026-07-01 after:Yesterday has:picture is:untagged -#work -draft \"exact  phrase\" lunch #x ");
        let t = |k: &str, complete| TagTerm { key: k.into(), complete };
        assert_eq!((q.apps, q.projects), (vec!["chrome".to_string()], vec!["home office".to_string()]));
        assert_eq!(q.dates, [DateTerm::On(Day::Today), DateTerm::Before(Day::Date(ymd("2026-07-01"))), DateTerm::After(Day::Yesterday)]);
        assert!(q.has_picture && q.untagged);
        assert_eq!((q.not_tags, q.not_terms), (vec![t("work", true)], vec!["draft".to_string()]));
        assert_eq!(q.phrases, [Phrase { words: "exact phrase".into(), open: false }]);
        assert_eq!((q.terms, q.tags), (vec!["lunch".to_string()], vec![t("x", true)]));
        // Quotes: a name's, an unclosed phrase to the end, and one inside a word dropped as before.
        let q = parse_query("app:\"Google Chrome\"x lun\"ch \"a  b");
        assert_eq!((q.apps, q.terms), (vec!["google chrome".to_string()], vec!["x".to_string(), "lunch".to_string()]));
        assert_eq!(q.phrases, [Phrase { words: "a b".into(), open: true }]);
        assert_eq!(parse_query("x -#wo").not_tags, [t("wo", false)], "partial while typed, as #wo");
        assert_eq!(parse_query("app:CAFÉ").apps, ["café"], "lowercased in Rust");
    }

    #[test]
    fn bad_operators_are_words() {
        for q in ["foo:bar", "app:", "on:12/3", "on:2026-02-30", "before:", "has:pictures", "is:tagged", "project:"] {
            let p = parse_query(q);
            assert_eq!(p.terms, [q], "{q}");
            assert!(p.apps.is_empty() && p.projects.is_empty() && p.dates.is_empty() && !p.has_picture && !p.untagged, "{q}");
        }
        assert_eq!(parse_query("app:\"\"").terms, ["app:"]);
        assert_eq!(parse_query("-#123").not_terms, ["#123"], "digits only: not a tag");
        for q in ["-", " - ", "-\"", "-#", "\"\"", "\" \""] {
            assert!(parse_query(q).is_empty(), "{q:?}");
        }
    }

    /// Final review: a day is `today`, `yesterday` or exactly `YYYY-MM-DD`; a shorter form is words, as any other bad
    /// value.
    #[test]
    fn a_day_is_exactly_yyyy_mm_dd() {
        for q in ["on:2026-1-5", "on:2026-12-1", "before:26-12-04", "after:+026-12-04", "on:2026-12-01x"] {
            let p = parse_query(q);
            assert_eq!(p.terms, [q], "{q}");
            assert!(p.dates.is_empty(), "{q}");
        }
        assert_eq!(parse_query("on:2026-12-01").dates, [DateTerm::On(Day::Date(ymd("2026-12-01")))]);
        assert_eq!(parse_query("ON:Today").dates, [DateTerm::On(Day::Today)]);
    }

    /// Final review: `-"…"` excludes a phrase, unclosed a prefix phrase, as `"…"` requires one; it is never a word.
    #[test]
    fn a_dash_before_a_quote_excludes_a_phrase() {
        let q = parse_query("lunch -\"draft  notes\" x");
        assert_eq!(q.not_phrases, [Phrase { words: "draft notes".into(), open: false }]);
        assert_eq!(q.terms, ["lunch", "x"]);
        assert!(q.phrases.is_empty() && q.not_terms.is_empty());
        let q = parse_query("-\"draft no");
        assert_eq!(q.not_phrases, [Phrase { words: "draft no".into(), open: true }]);
        assert!(q.terms.is_empty() && q.phrases.is_empty());
        let q = parse_query("-app:x -is:untagged");
        assert_eq!(q.not_terms, ["app:x", "is:untagged"], "negated operators stay as they were");
        assert!(q.not_phrases.is_empty());
    }

    #[test]
    fn an_excluded_phrase_leaves_out_the_notes_with_it_and_is_never_marked() {
        let (_d, s, mut ix) = setup();
        let a = add(&s, &mut ix, "the draft notes are here", "2026-11-08T09:00:00-08:00").id;
        let b = add(&s, &mut ix, "notes draft here", "2026-11-08T09:01:00-08:00").id;
        let c = add(&s, &mut ix, "drafting other things here", "2026-11-08T09:02:00-08:00").id;
        assert_eq!(ids(ix.search("-\"draft notes\"", 10).unwrap()), [c, b]);
        assert_eq!(ids(ix.search("-\"notes draft\"", 10).unwrap()), [c, a], "words in another order: kept");
        assert_eq!(ids(ix.search("-\"draft no", 10).unwrap()), [c, b], "unclosed: a prefix phrase");
        assert_eq!(ids(ix.search("-\"drafti", 10).unwrap()), [b, a], "drafting");
        let h = ix.search("here -\"notes draft\"", 10).unwrap();
        assert_eq!(id_set(h.clone()), [a, c].into_iter().collect());
        assert!(h.iter().all(|h| h.snippet.contains("\u{2}here\u{3}")), "{h:?}");
        assert!(h.iter().all(|h| !h.snippet.contains("\u{2}draft") && !h.snippet.contains("\u{2}notes")), "{h:?}");
        assert!(ix.search("-\"draft notes\"", 10).unwrap().iter().all(|h| !h.snippet.contains('\u{2}')));
        for q in ["-\"draft notes\"", "-\"drafti", "here -\"notes draft\""] {
            assert_eq!(ix.search_stats(q).unwrap().count as usize, ix.search(q, 100).unwrap().len(), "{q}");
        }
    }

    /// A `-` excludes only before a letter or `#`.
    #[test]
    fn a_dash_before_anything_else_is_a_word() {
        let q = parse_query("-5 --flag -é -x1 -_x");
        assert_eq!(q.terms, ["-5", "--flag", "-_x"]);
        assert_eq!(q.not_terms, ["é", "x1"]);
        assert!(parse_query("-5").not_terms.is_empty() && parse_query("--flag").not_terms.is_empty());
    }

    /// Review Focus 1.
    #[test]
    fn ordinary_dashes_and_colons_stay_words() {
        let q = parse_query("well-known 2026-12-04 10:30 https://x.dev note:");
        assert_eq!(q.terms, ["well-known", "2026-12-04", "10:30", "https://x.dev", "note:"]);
        assert!(q.not_terms.is_empty() && q.dates.is_empty());
    }

    #[test]
    fn hash_number_is_a_word_term() {
        let (_d, s, mut ix) = setup();
        let a = add(&s, &mut ix, "fixed #123 today", "2026-11-08T09:00:00-08:00").id;
        add(&s, &mut ix, "fixed 99 today", "2026-11-08T09:01:00-08:00");
        assert_eq!(ids(ix.search("#123", 10).unwrap()), [a]);
    }

    #[test]
    fn tag_filter_matches_the_key_case_insensitively() {
        let (_d, s, mut ix) = setup();
        let a = add(&s, &mut ix, "lunch #Work", "2026-11-08T09:00:00-08:00").id;
        add(&s, &mut ix, "lunch #home", "2026-11-08T09:01:00-08:00");
        add(&s, &mut ix, "work lunch", "2026-11-08T09:02:00-08:00");
        let d = add(&s, &mut ix, "#CAFÉ day", "2026-11-08T09:03:00-08:00").id;
        assert_eq!(ids(ix.search("#work lunch", 10).unwrap()), [a]);
        assert_eq!(ids(ix.search("#WORK", 10).unwrap()), [a]);
        assert_eq!(ids(ix.search("#CAFÉ", 10).unwrap()), [d]);
    }

    fn tag_notes() -> (tempfile::TempDir, Index, [Ulid; 6]) {
        let (d, s, mut ix) = setup();
        let mut a = |b: &str, m: u32| add(&s, &mut ix, b, &format!("2026-11-08T09:0{m}:00-08:00")).id;
        let ids = [
            a("a #work #x", 0),
            a("b #workshop", 1),
            a("c #project/notrino #x", 2),
            a("d #project", 3),
            a("e #a_b", 4),
            a("f #axb", 5),
        ];
        (d, ix, ids)
    }

    #[test]
    fn the_bulk_readers_cover_every_note_of_a_page() {
        let (_d, ix, [n1, _n2, n3, n4, _e, _f]) = tag_notes();
        let ids = |v: Vec<crate::note::NoteRef>| v.into_iter().map(|n| n.id).collect::<Vec<_>>();
        let page = ix.page_refs(&PageQuery::Tag("project".into())).unwrap();
        assert_eq!(ids(page.clone()), [n4, n3]);
        let ctx = SearchContext::local();
        assert_eq!(ids(ix.search_refs("#x", &ctx).unwrap()), [n3, n1]);
        assert_eq!(ix.search_refs("-#x", &ctx).unwrap().len() as u32, ix.search_stats("-#x").unwrap().count);
        assert!(ix.search_refs("", &ctx).unwrap().is_empty());
        let among: Vec<(String, u32)> = ix.tags_among(&page).unwrap().into_iter().map(|t| (t.key, t.count)).collect();
        assert_eq!(among, [("project".to_string(), 1), ("project/notrino".to_string(), 1), ("x".to_string(), 1)]);
        assert!(ix.tags_among(&[]).unwrap().is_empty());
        let spelled = ix.tag_spellings(&page, "project").unwrap();
        assert_eq!(spelled, std::collections::HashMap::from([(n4, "project".to_string())]), "the exact key only");
    }

    #[test]
    fn partial_tags_prefix_complete_tags_exact_and_filters_and_together() {
        let (_d, ix, [n1, n2, n3, n4, e, _f]) = tag_notes();
        let set = |v: &[Ulid]| v.iter().copied().collect::<std::collections::BTreeSet<_>>();
        assert_eq!(id_set(ix.search("#wo", 10).unwrap()), set(&[n1, n2]));
        assert_eq!(ids(ix.search("#work ", 10).unwrap()), [n1]);
        assert_eq!(id_set(ix.search("#wor ", 10).unwrap()), set(&[n1, n2]));
        assert_eq!(id_set(ix.search("#project ", 10).unwrap()), set(&[n3, n4]));
        assert_eq!(ids(ix.search("#work #x", 10).unwrap()), [n1]);
        assert_eq!(ids(ix.search("#x #proj", 10).unwrap()), [n3]);
        assert_eq!(ids(ix.search("#a_", 10).unwrap()), [e]);
    }

    #[test]
    fn tag_only_query_is_newest_first() {
        let (_d, ix, [_, _, n3, n4, _, _]) = tag_notes();
        let h = ix.search("#project", 10).unwrap();
        assert!(h.iter().all(|h| h.snippet.contains("\u{2}#project") && !h.in_ocr));
        assert_eq!(ids(h), [n4, n3]);
    }

    #[test]
    fn a_tag_search_shows_the_tag_in_its_text() {
        let (_d, s, mut ix) = setup();
        add(&s, &mut ix, "one two three four five six seven #work eight nine ten eleven twelve thirteen fourteen", "2026-11-08T09:00:00-08:00");
        let h = ix.search("#work", 10).unwrap();
        assert_eq!(h[0].snippet, "…three four five six seven \u{2}#work\u{3} eight nine ten eleven twelve thirteen…");
        assert_eq!(h[0].tag_hits, ["work"]);
        assert!(!h[0].in_ocr);
    }

    #[test]
    fn a_tag_at_either_end_has_no_cut_mark_there() {
        let (_d, s, mut ix) = setup();
        add(&s, &mut ix, "#work first", "2026-11-08T09:00:00-08:00");
        add(&s, &mut ix, "last #plan", "2026-11-08T09:01:00-08:00");
        assert_eq!(ix.search("#work", 10).unwrap()[0].snippet, "\u{2}#work\u{3} first");
        assert_eq!(ix.search("#plan", 10).unwrap()[0].snippet, "last \u{2}#plan\u{3}");
    }

    #[test]
    fn a_tag_only_in_front_matter_keeps_the_first_line() {
        let (_d, _s, mut ix) = setup();
        let t = "---\nid: 01J00000000000000000000000\ntags: [work]\n---\nplain words";
        ix.upsert(&parse_note(Path::new("t.md"), t, dt("2026-11-08T09:00:00-08:00")).unwrap(), "").unwrap();
        let h = ix.search("#work", 10).unwrap();
        assert_eq!(h[0].snippet, h[0].note.first_line);
        assert_eq!(h[0].tag_hits, ["work"]);
    }

    #[test]
    fn a_tag_in_code_or_escaped_is_passed_over() {
        let (_d, s, mut ix) = setup();
        add(&s, &mut ix, "`#work` and \\#work\n\n```\n#work\n```\n\nthen #work here", "2026-11-08T09:00:00-08:00");
        let h = ix.search("#work", 10).unwrap();
        assert_eq!(h[0].snippet.matches('\u{2}').count(), 1, "{}", h[0].snippet);
        assert!(h[0].snippet.ends_with("then \u{2}#work\u{3} here"), "{}", h[0].snippet);
    }

    #[test]
    fn a_tag_is_marked_as_written() {
        let (_d, s, mut ix) = setup();
        add(&s, &mut ix, "notes for #Work today", "2026-11-08T09:00:00-08:00");
        let h = ix.search("#work", 10).unwrap();
        assert_eq!(h[0].snippet, "notes for \u{2}#Work\u{3} today");
        assert_eq!(h[0].tag_hits, ["Work"]);
    }

    #[test]
    fn a_long_run_before_the_tag_is_cut_to_keep_it_in_view() {
        let (_d, s, mut ix) = setup();
        add(&s, &mut ix, &format!("Title https://example.com/{} #toread", "a".repeat(100)), "2026-11-08T09:00:00-08:00");
        let snip = &ix.search("#toread", 10).unwrap()[0].snippet;
        assert!(snip.starts_with('…'), "{snip}");
        assert_eq!(snip.split('\u{2}').next().unwrap().chars().count(), 41, "{snip}");
        assert!(snip.ends_with("\u{2}#toread\u{3}"), "{snip}");
    }

    #[test]
    fn a_long_run_after_the_tag_is_cut() {
        let (_d, s, mut ix) = setup();
        add(&s, &mut ix, &format!("see #work {}", "x".repeat(500)), "2026-11-08T09:00:00-08:00");
        let snip = &ix.search("#work", 10).unwrap()[0].snippet;
        assert!(snip.starts_with("see \u{2}#work\u{3} "), "{snip}");
        assert!(snip.ends_with('…'), "{snip}");
        assert!(snip.chars().filter(|c| !matches!(c, '\u{2}' | '\u{3}' | '…')).count() <= 120, "{snip}");
    }

    #[test]
    fn a_tag_longer_than_the_line_is_cut_in_it() {
        let (_d, s, mut ix) = setup();
        add(&s, &mut ix, &format!("before #{} after", "t".repeat(200)), "2026-11-08T09:00:00-08:00");
        let snip = &ix.search("#ttt", 10).unwrap()[0].snippet;
        assert_eq!(*snip, format!("…\u{2}#{}\u{3}…", "t".repeat(119)));
    }

    #[test]
    fn a_tag_past_the_scanned_text_keeps_the_first_line() {
        let (_d, s, mut ix) = setup();
        add(&s, &mut ix, &format!("{} #late", "word ".repeat(14_000)), "2026-11-08T09:00:00-08:00");
        let h = ix.search("#late", 10).unwrap();
        assert_eq!(h[0].snippet, h[0].note.first_line);
        assert_eq!(h[0].tag_hits, ["late"]);
    }

    #[test]
    fn a_line_at_the_end_of_the_scanned_text_is_cut_there() {
        let (_d, s, mut ix) = setup();
        // The scan ends right after `ef`.
        let body = format!("{}#late a b c d ef g h", "word ".repeat((TAG_SCAN_CHARS - 16) / 5));
        add(&s, &mut ix, &body, "2026-11-08T09:00:00-08:00");
        let snip = &ix.search("#late", 10).unwrap()[0].snippet;
        assert_eq!(snip, "…word word word word word \u{2}#late\u{3} a b c d ef…");
    }

    #[test]
    fn a_word_match_inside_a_tag_is_not_marked_twice() {
        let (_d, s, mut ix) = setup();
        add(&s, &mut ix, "lunch with the #work crew", "2026-11-08T09:00:00-08:00");
        let snip = &ix.search("work #work", 10).unwrap()[0].snippet;
        let mut open = false;
        for c in snip.chars() {
            match c {
                '\u{2}' => {
                    assert!(!open, "a mark inside a mark: {snip}");
                    open = true;
                }
                '\u{3}' => open = false,
                _ => {}
            }
        }
        assert_eq!(snip.matches("#\u{2}work\u{3}").count() + snip.matches("\u{2}#work\u{3}").count(), 1, "{snip}");
    }

    #[test]
    fn punctuation_touching_the_tag_counts_as_a_word() {
        let (_d, s, mut ix) = setup();
        add(&s, &mut ix, "a b c d e f (#work). g h i j k l m", "2026-11-08T09:00:00-08:00");
        assert_eq!(ix.search("#work", 10).unwrap()[0].snippet, "…c d e f (\u{2}#work\u{3}). g h i j k…");
    }

    #[test]
    fn a_window_across_lines_keeps_the_tag() {
        let (_d, s, mut ix) = setup();
        add(&s, &mut ix, "# Heading\n\n- item one #work\n- item two", "2026-11-08T09:00:00-08:00");
        let snip = &ix.search("#work", 10).unwrap()[0].snippet;
        assert_eq!(snip.matches("\u{2}#work\u{3}").count(), 1, "{snip}");
    }

    #[test]
    fn tag_marks_follow_the_search_rule() {
        let (_d, ix, [n1, n2, n3, n4, _, _]) = tag_notes();
        let by = |q: &str| -> Vec<(Ulid, String, Vec<String>)> {
            let mut v: Vec<_> = ix.search(q, 10).unwrap().into_iter().map(|h| (h.note.id, h.snippet, h.tag_hits)).collect();
            v.sort();
            v
        };
        let s = |x: &str| x.to_string();
        // Partial: every tag starting `wo`, marked whole.
        let mut want = vec![(n1, s("a \u{2}#work\u{3} #x"), vec![s("work")]), (n2, s("b \u{2}#workshop\u{3}"), vec![s("workshop")])];
        want.sort();
        assert_eq!(by("#wo"), want);
        // Complete: the tag and the tags under it.
        let mut want = vec![
            (n3, s("c \u{2}#project/notrino\u{3} #x"), vec![s("project/notrino")]),
            (n4, s("d \u{2}#project\u{3}"), vec![s("project")]),
        ];
        want.sort();
        assert_eq!(by("#project "), want);
        // Complete but no note has it: prefix, as the match.
        assert_eq!(by("#proj "), want);
        // Two filters: both marked in the line, both listed.
        assert_eq!(by("#work #x"), [(n1, s("a \u{2}#work\u{3} \u{2}#x\u{3}"), vec![s("work"), s("x")])]);
    }

    #[test]
    fn a_mixed_query_marks_a_tag_in_its_line() {
        let (_d, s, mut ix) = setup();
        add(&s, &mut ix, "lunch with the #work crew", "2026-11-08T09:00:00-08:00");
        let h = ix.search("lunch #work", 10).unwrap();
        assert!(h[0].snippet.contains("\u{2}lunch\u{3}"), "{}", h[0].snippet);
        assert!(h[0].snippet.contains("\u{2}#work\u{3}"), "{}", h[0].snippet);
        assert_eq!(h[0].tag_hits, ["work"]);
        assert!(ix.search("lunch", 10).unwrap()[0].tag_hits.is_empty());
    }

    #[test]
    fn an_ocr_line_has_no_tag_marks() {
        let (_d, _s, mut ix) = setup();
        let t = "---\nid: 01J00000000000000000000000\n---\nzzz #work";
        ix.upsert(&parse_note(Path::new("t.md"), t, dt("2026-11-08T09:00:00-08:00")).unwrap(), "lunch #work").unwrap();
        let h = ix.search("lunch #work", 10).unwrap();
        assert!(h[0].in_ocr);
        assert!(!h[0].snippet.contains("\u{2}#"), "{}", h[0].snippet);
        assert_eq!(h[0].tag_hits, ["work"]);
    }

    #[test]
    fn bare_hash_is_ignored() {
        let (_d, s, mut ix) = setup();
        add(&s, &mut ix, "lunch", "2026-11-08T09:00:00-08:00");
        assert!(ix.search("#", 10).unwrap().is_empty());
        assert_eq!(ids(ix.search("# lunch", 10).unwrap()), ids(ix.search("lunch", 10).unwrap()));
        assert_eq!(ix.search("# lunch", 10).unwrap().len(), 1);
    }

    #[test]
    fn search_ranks_tag_over_body_over_ocr() {
        let (_d, s, mut ix) = setup();
        let t = "---\nid: 01J00000000000000000000000\ntags: [kiwi]\n---\nzzz body";
        ix.upsert(&parse_note(Path::new("t.md"), t, dt("2026-11-08T09:00:00-08:00")).unwrap(), "").unwrap();
        let tid = "01J00000000000000000000000".parse::<Ulid>().unwrap();
        let b = add(&s, &mut ix, "lunch with kiwi", "2026-11-08T09:01:00-08:00").id;
        let o = "01J00000000000000000000001";
        let on = format!("---\nid: {o}\n---\nhello there");
        ix.upsert(&parse_note(Path::new("o.md"), &on, dt("2026-11-08T09:02:00-08:00")).unwrap(), "kiwi").unwrap();
        for i in 0..6 {
            add(&s, &mut ix, "filler note", &format!("2026-11-08T08:0{i}:00-08:00"));
        }
        let want = [tid, b, o.parse().unwrap()];
        assert_eq!(ids(ix.search("kiwi", 10).unwrap()), want);
        assert_eq!(ids(ix.search("kiw", 10).unwrap()), want);
    }

    #[test]
    fn search_snippet_has_markers() {
        let (_d, s, mut ix) = setup();
        add(&s, &mut ix, "alpha beta gamma", "2026-11-08T09:00:00-08:00");
        let h = ix.search("beta", 10).unwrap();
        assert!(h[0].snippet.contains("\u{2}beta\u{3}"), "{}", h[0].snippet);
        let t = "---\nid: 01J00000000000000000000000\ntags: [onlytag]\n---\nzzz body";
        ix.upsert(&parse_note(Path::new("t.md"), t, dt("2026-11-08T09:05:00-08:00")).unwrap(), "").unwrap();
        let h = ix.search("onlytag", 10).unwrap();
        assert_eq!(h[0].snippet, h[0].note.first_line);
    }

    #[test]
    fn search_stats_count_every_match_with_their_days() {
        let (_d, s, mut ix) = setup();
        add(&s, &mut ix, "an okapi #zoo", "2026-11-02T09:00:00-08:00");
        add(&s, &mut ix, "okapis again", "2026-11-08T09:00:00-08:00");
        add(&s, &mut ix, "a zebra #zoo", "2026-11-05T09:00:00-08:00");
        add(&s, &mut ix, "unrelated", "2026-11-09T09:00:00-08:00");
        let day = |d: u32| NaiveDate::from_ymd_opt(2026, 11, d);
        let stats = |q: &str| ix.search_stats(q).unwrap();
        assert_eq!(stats("okapi"), PageStats { count: 2, first: day(2), last: day(8) });
        assert_eq!(stats("okapi").count as usize, ix.search("okapi", 1).unwrap().len() + 1, "past the search's limit");
        assert_eq!(stats("#zoo"), PageStats { count: 2, first: day(2), last: day(5) }, "a tag alone");
        assert_eq!(stats("#zoo okapi").count, 1, "a tag and a word");
        for q in ["", "#", "nothing", "\"("] {
            assert_eq!(stats(q), PageStats::default(), "{q}");
        }
    }

    fn found(ix: &Index, ctx: &SearchContext, q: &str) -> Vec<PathBuf> {
        ix.search_in(q, ctx, 50).unwrap().into_iter().map(|h| h.note.rel_path).collect()
    }

    #[test]
    fn app_and_project_filters_match_names_that_contain_the_value() {
        let mut ix = mem();
        let chrome = titled(&mut ix, "c.md", "2026-11-05T09:00:00-08:00", ("Google Chrome", "com.google.Chrome"), "Inbox", "mail");
        let code = titled(&mut ix, "k.md", "2026-11-06T09:00:00-08:00", CODE, "lib.rs — note_app", "edit");
        let tagged = note(&mut ix, "t.md", "2026-11-07T09:00:00-08:00", "", "later #jot");
        let PageQuery::Project(rule) = project("note-app", "note_app", &[CODE.1], Some("jot")) else { unreachable!() };
        let rule = ProjectRule { name: "Note App".into(), ..rule };
        let ctx = SearchContext { today: ymd("2026-11-18"), projects: vec![rule.clone()] };
        assert_eq!(found(&ix, &ctx, "app:chrome"), from_ref(&chrome));
        assert_eq!(found(&ix, &ctx, "APP:\"google chr\""), from_ref(&chrome));
        assert_eq!(found(&ix, &ctx, "app:o"), [code.clone(), chrome], "both names hold an o: newest first");
        assert_eq!(found(&ix, &ctx, "project:\"note a\""), newest(&ix, &PageQuery::Project(rule)), "the Project page's notes");
        assert_eq!(found(&ix, &ctx, "project:app"), [tagged, code.clone()]);
        assert_eq!(found(&ix, &ctx, "project:app edit"), [code]);
        assert!(found(&ix, &ctx, "project:zzz").is_empty() && found(&ix, &ctx, "app:zzz").is_empty());
        assert!(ix.search("project:app", 10).unwrap().is_empty(), "no rules given: no project");
    }

    #[test]
    fn date_terms_hold_on_one_written_day() {
        let mut ix = mem();
        let june = note(&mut ix, "june.md", "2026-06-10T09:00:00-08:00", "", "j");
        let split = note(&mut ix, "split.md", "2026-01-05T09:00:00-08:00", "", "a\n\n*+ 2026-12-01 10:15*\nb");
        let ctx = SearchContext { today: ymd("2026-12-02"), projects: vec![] };
        let f = |q: &str| found(&ix, &ctx, q);
        assert_eq!(f("after:2026-06-01 before:2026-07-01"), from_ref(&june), "not the note written in January and December");
        assert_eq!(f("on:2026-12-01"), from_ref(&split), "an appended day counts");
        assert_eq!(f("on:yesterday"), from_ref(&split));
        assert_eq!((f("before:2026-06-10"), f("after:2026-06-10")), (vec![split.clone()], vec![split]), "strictly");
        assert_eq!(f("on:2026-06-10 after:2026-06-01"), [june]);
        assert!(f("on:2026-06-10 before:2026-06-10").is_empty() && f("on:2026-01-05 on:2026-12-01").is_empty());
        assert!(f("on:today").is_empty());
    }

    #[test]
    fn exclusions_list_the_rest_newest_first_and_mark_nothing() {
        let (_d, ix, [n1, n2, n3, n4, e, f]) = tag_notes();
        assert_eq!(ids(ix.search("-#work ", 10).unwrap()), [f, e, n4, n3, n2], "exactly #work: #workshop stays");
        assert_eq!(ids(ix.search("-#wo", 10).unwrap()), [f, e, n4, n3], "partial: every tag starting wo");
        assert_eq!(ids(ix.search("#x -#work ", 10).unwrap()), [n3]);
        assert_eq!(ids(ix.search("-b -c -d -e -f", 10).unwrap()), [n1]);
        assert_eq!(ids(ix.search("wo -#x", 10).unwrap()), [n2], "words with an exclusion: work and workshop, less #x");
        let h = ix.search("#wo -#x", 10).unwrap();
        assert_eq!((h.len(), h[0].snippet.as_str(), h[0].tag_hits.clone()), (1, "b \u{2}#workshop\u{3}", vec!["workshop".to_string()]));
        assert!(ix.search("-#work ", 10).unwrap().iter().all(|h| !h.snippet.contains('\u{2}') && h.tag_hits.is_empty()));
        for q in ["-#work ", "-#wo", "#x -#work ", "-b -c", "wo -#x", "wo -zzz", "-zzz"] {
            assert_eq!(ix.search_stats(q).unwrap().count as usize, ix.search(q, 100).unwrap().len(), "{q}");
        }
    }

    #[test]
    fn has_picture_and_is_untagged_filter() {
        let (_d, s, mut ix) = setup();
        let shot = shot_note(&s, &mut ix, "with a shot #pic", "2026-11-08T09:00:00-08:00").id;
        let plain = add(&s, &mut ix, "plain words", "2026-11-08T09:01:00-08:00").id;
        put_stand_in(&mut ix, "cloud.md");
        assert_eq!(ids(ix.search("has:picture", 10).unwrap()), [shot]);
        assert_eq!(ids(ix.search("is:untagged", 10).unwrap()), [plain], "a stand-in's tags aren't known");
        assert_eq!(ids(ix.search("plain IS:untagged", 10).unwrap()), [plain]);
        assert!(ix.search("is:untagged has:picture", 10).unwrap().is_empty());
        assert_eq!(ix.search_stats("is:untagged").unwrap().count, 1);
    }

    #[test]
    fn a_phrase_matches_words_in_order() {
        let (_d, s, mut ix) = setup();
        let a = add(&s, &mut ix, "red green blue", "2026-11-08T09:00:00-08:00").id;
        add(&s, &mut ix, "green red blue", "2026-11-08T09:01:00-08:00");
        assert_eq!(ids(ix.search("\"red green\"", 10).unwrap()), [a]);
        assert_eq!(ids(ix.search("\"red gre", 10).unwrap()), [a], "unclosed: the last word is a prefix");
        assert!(ix.search("\"red gre\"", 10).unwrap().is_empty(), "closed: exact");
        assert!(ix.search("\"red green\" blue", 10).unwrap()[0].snippet.contains('\u{2}'));
    }

    #[test]
    fn recent_paginates_newest_first() {
        let (_d, s, mut ix) = setup();
        for i in 0..5 {
            add(&s, &mut ix, &format!("n{i}"), &format!("2026-11-08T09:0{i}:00-08:00"));
        }
        let a = ix.recent(None, 2).unwrap();
        let l: Vec<_> = a.iter().map(|n| n.first_line.as_str()).collect();
        assert_eq!(l, ["n4", "n3"]);
        let b = ix.recent(Some((a[1].created, a[1].id)), 2).unwrap();
        let l: Vec<_> = b.iter().map(|n| n.first_line.as_str()).collect();
        assert_eq!(l, ["n2", "n1"]);
    }

    /// A note's label is its first line, else its file's stem: `labels_like` finds the labels holding the needle's
    /// characters in order, ASCII case aside, its wildcards taken as written, newest first, at most `limit`.
    #[test]
    fn labels_like_matches_first_lines_and_file_stems_by_chars_in_order() {
        let mut ix = mem();
        let mut put = |rel: &str, body: &str, at: &str| ix.upsert(&parse_note(Path::new(rel), body, dt(at)).unwrap(), "").unwrap();
        put("a/meeting.md", "Meeting notes\nbody", "2026-11-01T09:00:00-08:00");
        put("a/mortgage.md", "Mortgage", "2026-11-03T09:00:00-08:00");
        put("a/lunch.md", "lunch\nmtg in the body only", "2026-11-04T09:00:00-08:00");
        put("a/0905-MTG-shot.md", "![s](s.png)\n", "2026-11-05T09:00:00-08:00");
        put("a/half.md", "50% done", "2026-11-06T09:00:00-08:00");
        put("a/most.md", "500 done", "2026-11-07T09:00:00-08:00");
        // A first line keeps no `_` (`clean_first_line`): these are labeled by their stems.
        put("a/a_b.md", "![s](s.png)\n", "2026-11-08T09:00:00-08:00");
        put("a/axb.md", "![s](s.png)\n", "2026-11-09T09:00:00-08:00");
        put("a/slash.md", "a\\b", "2026-11-10T09:00:00-08:00");
        let rels_before = |needle: &str, before: Option<(DateTime<FixedOffset>, Ulid)>, limit: usize| -> Vec<String> {
            let found = ix.labels_like(needle, before, limit).unwrap();
            found.iter().map(|n| n.rel_path.to_string_lossy().replace('\\', "/")).collect()
        };
        let rels = |needle: &str, limit: usize| rels_before(needle, None, limit);
        assert_eq!(rels("mtg", 10), ["a/0905-MTG-shot.md", "a/mortgage.md", "a/meeting.md"], "a blank first line by its stem");
        assert_eq!(rels("MTG", 10), rels("mtg", 10), "ASCII case aside");
        assert_eq!(rels("mtg", 2), ["a/0905-MTG-shot.md", "a/mortgage.md"], "newest first, cut to the limit");
        assert_eq!(rels("50%", 10), ["a/half.md"], "a % is a %");
        assert_eq!(rels("a_b", 10), ["a/a_b.md"], "an _ is an _");
        assert_eq!(rels("a\\b", 10), ["a/slash.md"], "a \\ is a \\");
        // Only notes older than `before` (created, then id), as `recent` pages.
        let mortgage = ix.labels_like("mortgage", None, 1).unwrap().remove(0);
        assert_eq!(rels_before("mtg", Some((mortgage.created, mortgage.id)), 10), ["a/meeting.md"], "older only");
        assert_eq!(rels_before("mtg", Some((mortgage.created, Ulid(u128::MAX))), 10), ["a/mortgage.md", "a/meeting.md"], "the same time, a smaller id");
        let n = &ix.labels_like("meeting", None, 10).unwrap()[0];
        assert_eq!(n.first_line, "Meeting notes");
    }

    #[test]
    fn recent_orders_across_time_zones() {
        let (_d, s, mut ix) = setup();
        // 10:00+09:00 = 01:00Z (older); 02:00-08:00 = 10:00Z (newer)
        add(&s, &mut ix, "tokyo", "2026-11-08T10:00:00+09:00");
        add(&s, &mut ix, "pacific", "2026-11-08T02:00:00-08:00");
        let a = ix.recent(None, 10).unwrap();
        assert_eq!(a[0].first_line, "pacific");
        let b = ix.recent(Some((a[0].created, a[0].id)), 10).unwrap();
        assert_eq!(b.len(), 1);
        assert_eq!(b[0].first_line, "tokyo");
    }

    #[test]
    fn recent_paginates_ties_without_skips() {
        let (_d, s, mut ix) = setup();
        for i in 0..5 {
            add(&s, &mut ix, &format!("t{i}"), "2026-11-08T09:00:00-08:00");
        }
        let mut seen = Vec::new();
        let mut cur = None;
        loop {
            let p = ix.recent(cur, 2).unwrap();
            if p.is_empty() {
                break;
            }
            let l = p.last().unwrap();
            cur = Some((l.created, l.id));
            seen.extend(p.into_iter().map(|n| n.id));
        }
        let mut u = seen.clone();
        u.sort();
        u.dedup();
        assert_eq!((seen.len(), u.len()), (5, 5));
    }

    #[test]
    fn recent_subsecond_mtime_no_repeat() {
        let (_d, _s, mut ix) = setup();
        for i in 0..3 {
            let t = format!("2026-11-08T09:00:00.{}00-08:00", i + 1);
            let n = crate::note::parse_note_lenient(Path::new(&format!("h{i}.md")), "x", dt(&t));
            ix.upsert(&n, "").unwrap();
        }
        let a = ix.recent(None, 2).unwrap();
        let l = a.last().unwrap();
        let b = ix.recent(Some((l.created, l.id)), 2).unwrap();
        let mut ids: Vec<_> = a.iter().chain(b.iter()).map(|n| n.id).collect();
        ids.sort();
        ids.dedup();
        assert_eq!((a.len() + b.len(), ids.len()), (3, 3));
    }

    #[test]
    fn tags_counts() {
        let (_d, s, mut ix) = setup();
        add(&s, &mut ix, "a #SOUP #x", "2026-11-08T09:00:00-08:00");
        add(&s, &mut ix, "b #soup", "2026-11-08T09:01:00-08:00");
        add(&s, &mut ix, "c #soup #y", "2026-11-08T09:02:00-08:00");
        let t = ix.tags().unwrap();
        assert_eq!((t[0].key.as_str(), t[0].count), ("soup", 3));
        assert_eq!(t[0].display, "soup");
        assert_eq!(t[1].key, "x");
        assert_eq!(t[2].key, "y");
    }

    /// A tag and an app are named as their newest note names them (on a tie in time, the greater id), and
    /// a listed copy (a duplicate) counts like any other note.
    #[test]
    fn tags_and_apps_take_the_newest_name_and_count_copies() {
        let mut ix = mem();
        let id = Ulid::new();
        let put = |ix: &mut Index, rel: &str, id: &str, at: &str, tag: &str, app: &str| {
            let text = format!("---\nid: {id}\napp_context: {{app: {app}, bundle: com.x}}\n---\nx #{tag}\n");
            ix.upsert(&parse_note(Path::new(rel), &text, dt(at)).unwrap(), "").unwrap();
        };
        put(&mut ix, "n.md", &id.to_string(), "2026-11-08T09:00:00-08:00", "Work", "Old");
        put(&mut ix, "n copy.md", &id.to_string(), "2026-11-08T09:01:00-08:00", "WORK", "Mid");
        put(&mut ix, "a.md", "01J00000000000000000000001", "2026-11-08T09:02:00-08:00", "work", "Low");
        put(&mut ix, "b.md", "01J00000000000000000000002", "2026-11-08T09:02:00-08:00", "wOrk", "High");
        assert_eq!(ix.recent(None, 10).unwrap().iter().filter(|n| n.copy).count(), 1, "one copy");
        let t = ix.tags().unwrap();
        assert_eq!(t.iter().map(|t| (t.key.as_str(), t.display.as_str(), t.count)).collect::<Vec<_>>(), [("work", "wOrk", 4)]);
        assert_eq!(ix.apps().unwrap(), [AppCount { display: "High".into(), key: "com.x".into(), count: 4 }]);
    }

    /// `tags` and `apps` over 10k notes, timed (`cargo test -p notrino-core -- --ignored --nocapture tags_and_apps_time`).
    #[test]
    #[ignore]
    fn tags_and_apps_time_over_10k_notes() {
        let mut ix = mem();
        let notes: Vec<(ParsedNote, String, usize)> = (0..10_000)
            .map(|i| {
                let text = format!(
                    "---\napp_context: {{app: App {a}, bundle: com.app{a}}}\n---\nnote {i} #tag{t} #Topic{u} #common\n",
                    a = i % 40,
                    t = i % 300,
                    u = i % 7
                );
                let at = dt("2026-01-01T00:00:00Z") + chrono::Duration::minutes(i);
                (parse_note(Path::new(&format!("n{i}.md")), &text, at).unwrap(), String::new(), 0)
            })
            .collect();
        ix.apply(&notes, &[]).unwrap();
        let time = |f: &dyn Fn() -> usize| {
            (0..5)
                .map(|_| {
                    let t = std::time::Instant::now();
                    let n = f();
                    (t.elapsed(), n)
                })
                .min()
                .unwrap()
        };
        let (tags, nt) = time(&|| ix.tags().unwrap().len());
        let (apps, na) = time(&|| ix.apps().unwrap().len());
        eprintln!("10k notes: tags() {tags:?} ({nt} tags), apps() {apps:?} ({na} apps), best of 5");
        assert_eq!((nt, na), (308, 40));
    }

    #[test]
    fn path_for_id() {
        let (_d, s, mut ix) = setup();
        let r = add(&s, &mut ix, "hi", "2026-11-08T09:00:00-08:00");
        assert_eq!(ix.path_for_id(r.id).unwrap(), Some(r.rel_path.clone()));
        assert_eq!(ix.path_for_id(Ulid::new()).unwrap(), None);
        assert_eq!(ix.id_for_path(&r.rel_path).unwrap(), Some(r.id));
        assert_eq!(ix.id_for_path(Path::new("nope.md")).unwrap(), None);
        ix.remove(&r.rel_path).unwrap();
        assert_eq!(ix.id_for_path(&r.rel_path).unwrap(), None);
        assert_eq!(ix.path_for_id(r.id).unwrap(), None);
        assert!(ix.search("hi", 10).unwrap().is_empty());
    }

    /// A note's path written with `/` and the same path joined (`\` on Windows) name one row: it is found, and
    /// removed, under either, and a save under the other updates it. Off Windows a `\` is part of a name, and stays.
    #[test]
    fn a_path_names_its_row_whichever_separator_it_has() {
        let (_d, s, mut ix) = setup();
        let r = s.create("okapi", &[], None, dt("2026-11-08T09:00:00-08:00")).unwrap();
        let slashed = PathBuf::from(r.rel_path.to_string_lossy().replace('\\', "/"));
        let joined: PathBuf = slashed.components().collect();
        assert!(slashed.components().count() > 1, "{slashed:?}: in a day's folder");
        let mut n = s.read(&slashed).unwrap();
        ix.upsert(&n, "").unwrap();
        assert_eq!((ix.id_for_path(&slashed).unwrap(), ix.id_for_path(&joined).unwrap()), (Some(r.id), Some(r.id)));
        n.rel_path = joined.clone();
        n.body = "walrus".into();
        ix.upsert(&n, "").unwrap();
        assert_eq!(ix.recent(None, 5).unwrap().len(), 1, "one row");
        assert_eq!((ix.search("okapi", 5).unwrap().len(), ix.search("walrus", 5).unwrap().len()), (0, 1));
        ix.remove(&slashed).unwrap();
        assert_eq!(ix.id_for_path(&joined).unwrap(), None);
        assert!(ix.recent(None, 5).unwrap().is_empty());
        assert_eq!(rel_key(Path::new("back\\slash.md")), "back\\slash.md", "a `\\` is kept");
        assert_eq!(rel_key(Path::new("a/b.md")), if cfg!(windows) { "a\\b.md" } else { "a/b.md" });
    }

    /// Twenty tagged notes, and notes with links, an append marker, a pin and app contexts. Returns
    /// every note's path.
    fn fixture(d: &tempfile::TempDir, s: &NoteStore) -> Vec<PathBuf> {
        let mut rels: Vec<PathBuf> = (0..20)
            .map(|i| s.create(&format!("note {i} #t{}", i % 3), &[], None, dt(&format!("2026-11-08T09:{i:02}:00-08:00"))).unwrap().rel_path)
            .collect();
        let linked = s
            .create("see [GC](../2026-11-05/0942-gc.md#Plan) and [[Daily/Log|log]] ![[b]]", &[], None, dt("2026-11-08T10:00:00-08:00"))
            .unwrap();
        rels.push(s.append(&linked, "more [t](notrino://tag/Work)", &[], dt("2026-11-09T08:00:00-08:00")).unwrap().rel_path);
        let code = AppContext { app: "Code".into(), bundle: Some("com.microsoft.VSCode".into()), window: Some("lib.rs — note_app".into()) };
        rels.push(s.create("from code", &[], Some(&code), dt("2026-11-08T10:01:00-08:00")).unwrap().rel_path);
        let nameless = AppContext { app: "My Editor".into(), bundle: None, window: None };
        rels.push(s.create("from my editor", &[], Some(&nameless), dt("2026-11-08T10:02:00-08:00")).unwrap().rel_path);
        fs::write(
            d.path().join("Pinned.md"),
            "---\ncreated: 2026-11-05T09:00:00-08:00\nnotrino_pins: [notrino://tag/Work, notrino://day/2026-11-05]\n---\nthe page text\n",
        )
        .unwrap();
        rels.push(PathBuf::from("Pinned.md"));
        rels
    }

    #[test]
    fn rebuild_identical() {
        let (d, s, mut a) = setup();
        let n = fixture(&d, &s).len();
        assert_eq!(a.rebuild(&s).unwrap(), n);
        let mut b = Index::open(&d.path().join("b.db")).unwrap();
        b.rebuild(&s).unwrap();
        assert_eq!(a.dump().unwrap(), b.dump().unwrap());
        assert_eq!(a.dump().unwrap().len(), n);
        a.rebuild(&s).unwrap();
        assert_eq!(a.dump().unwrap(), b.dump().unwrap());
    }

    #[test]
    fn a_rebuild_stores_what_upserts_store() {
        let (d, s, mut a) = setup_mem();
        for rel in fixture(&d, &s) {
            reindex(&s, &mut a, &rel);
        }
        let mut b = mem();
        b.rebuild(&s).unwrap();
        let dump = a.dump().unwrap();
        assert_eq!(dump, b.dump().unwrap());
        // The dump holds what the new tables and columns store, so the comparison covers them.
        let all = dump.join("\n");
        for want in [
            "Daily/Log.md",
            "2026-11-09=appended",
            "notrino://tag/work",
            "notrino://day/2026-11-05",
            "'com.microsoft.VSCode'",
            "'app:my editor'",
            "'lib.rs — note_app'",
        ] {
            assert!(all.contains(want), "{want}: {all}");
        }
    }

    /// One count per table, in `TABLES` order.
    fn counts(ix: &Index) -> Vec<(&'static str, i64)> {
        TABLES
            .iter()
            .map(|t| (t.name, ix.conn.query_row(&format!("SELECT count(*) FROM {}", t.name), [], |r| r.get(0)).unwrap()))
            .collect()
    }

    #[test]
    fn the_table_list_names_every_table() {
        let ix = mem();
        let mut st = ix.conn.prepare("SELECT name FROM sqlite_master WHERE type = 'table'").unwrap();
        let tables: std::collections::BTreeSet<String> = st
            .query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|r| r.unwrap())
            .filter(|t| !t.starts_with("notes_fts_"))
            .collect();
        let listed: std::collections::BTreeSet<String> = TABLES.iter().map(|t| t.name.to_string()).collect();
        assert_eq!(listed.len(), TABLES.len(), "each table is listed once");
        assert_eq!(tables, listed);
        assert!(listed.contains("meta"));
    }

    #[test]
    fn removing_a_note_leaves_no_row_in_any_table() {
        let (d, s, mut ix) = setup_mem();
        fs::write(
            d.path().join("n.md"),
            "---\ncreated: 2026-11-05T09:00:00-08:00\nnotrino_pins: [notrino://tag/x]\n---\nhi #x [[a]] [b](b.md)\n\n*+ 2026-11-07 10:15*\nmore\n",
        )
        .unwrap();
        reindex(&s, &mut ix, Path::new("n.md"));
        for (t, n) in counts(&ix) {
            assert!(n > 0 || t == "meta" || t == "pictures", "{t} has no row to remove");
        }
        assert_eq!(ix.conn.query_row("SELECT count(*) FROM links", [], |r| r.get::<_, i64>(0)).unwrap(), 2);
        ix.remove(Path::new("n.md")).unwrap();
        for (t, n) in counts(&ix) {
            // `meta` keeps the parser version `open` wrote.
            assert_eq!(n, i64::from(t == "meta"), "{t}");
        }
    }

    #[test]
    fn a_version_bump_drops_every_table_and_the_meta() {
        let (d, s, mut ix) = setup();
        add(&s, &mut ix, "hello [[a]]", "2026-11-08T09:00:00-08:00");
        // Version 4 stored link destinations, link reference definitions and image destinations as search text.
        ix.conn.execute_batch("PRAGMA user_version = 4; INSERT INTO meta(key, value) VALUES ('k', 'v');").unwrap();
        drop(ix);
        let ix = Index::open(&d.path().join(crate::hidden::DIR).join("index.db")).unwrap();
        assert!(ix.recent(None, 10).unwrap().is_empty());
        for (t, n) in counts(&ix) {
            // Only the parser version `open` wrote is left in `meta`; the old `k` row is gone.
            assert_eq!(n, i64::from(t == "meta"), "{t}");
        }
        assert_eq!(ix.conn.query_row("SELECT count(*) FROM meta WHERE key = 'k'", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
        assert_eq!(ix.conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), SCHEMA_VERSION);
    }

    /// Schema 5's `notes` columns, as they were. A test of an upgrade from 5 makes its `notes` table with these
    /// (`as_version`), never by taking columns off today's, so no later schema needs to change it.
    const NOTES_5: &str = "
        id TEXT PRIMARY KEY, rel_path TEXT UNIQUE NOT NULL, created TEXT NOT NULL,
        created_sort TEXT NOT NULL, updated TEXT, first_line TEXT NOT NULL,
        has_attachments INT NOT NULL DEFAULT 0, ocr_pending INT NOT NULL DEFAULT 0,
        copy_of TEXT, mtime_ns INTEGER NOT NULL DEFAULT 0, ctime_ns INTEGER NOT NULL DEFAULT 0,
        size INTEGER NOT NULL DEFAULT 0,
        app TEXT, bundle TEXT, window TEXT,
        proj_key TEXT NOT NULL DEFAULT '', name_key TEXT NOT NULL DEFAULT '',
        day TEXT NOT NULL DEFAULT '', body TEXT NOT NULL DEFAULT ''";
    /// Schema 6's `notes` columns, as they were (`NOTES_5`).
    const NOTES_6: &str = "
        id TEXT PRIMARY KEY, rel_path TEXT UNIQUE NOT NULL, created TEXT NOT NULL,
        created_sort TEXT NOT NULL, updated TEXT, first_line TEXT NOT NULL,
        has_attachments INT NOT NULL DEFAULT 0, ocr_pending INT NOT NULL DEFAULT 0,
        copy_of TEXT, mtime_ns INTEGER NOT NULL DEFAULT 0, ctime_ns INTEGER NOT NULL DEFAULT 0,
        size INTEGER NOT NULL DEFAULT 0,
        app TEXT, bundle TEXT, window TEXT,
        proj_key TEXT NOT NULL DEFAULT '', name_key TEXT NOT NULL DEFAULT '',
        day TEXT NOT NULL DEFAULT '', body TEXT NOT NULL DEFAULT '',
        conflict_copy INT NOT NULL DEFAULT 0";

    /// Schema 8's `notes` columns, as they were (`NOTES_5`).
    const NOTES_8: &str = "
        id TEXT PRIMARY KEY, rel_path TEXT UNIQUE NOT NULL, created TEXT NOT NULL,
        created_sort TEXT NOT NULL, updated TEXT, first_line TEXT NOT NULL,
        has_attachments INT NOT NULL DEFAULT 0, ocr_pending INT NOT NULL DEFAULT 0,
        copy_of TEXT, mtime_ns INTEGER NOT NULL DEFAULT 0, ctime_ns INTEGER NOT NULL DEFAULT 0,
        size INTEGER NOT NULL DEFAULT 0,
        app TEXT, bundle TEXT, window TEXT,
        proj_key TEXT NOT NULL DEFAULT '', name_key TEXT NOT NULL DEFAULT '',
        day TEXT NOT NULL DEFAULT '', body TEXT NOT NULL DEFAULT '',
        conflict_copy INT NOT NULL DEFAULT 0, downloading INT NOT NULL DEFAULT 0";

    /// An index from schema 8 gains `first_line_md` in place, filled from each row's stored body.
    #[test]
    fn an_index_at_eight_upgrades_to_nine_filling_the_markdown_first_line() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("index.db");
        {
            let mut ix = Index::open(&p).unwrap();
            note(&mut ix, "a.md", "2026-11-04T09:00:00-08:00", "", "**bold** x\n");
            let stand_in = crate::note::stand_in_note(Path::new("0942-grocery-list.md"), dt("2026-11-18T12:00:00-08:00").into());
            ix.upsert(&stand_in, "").unwrap();
            as_version(&ix, 8, NOTES_8);
        }
        let ix = Index::open(&p).unwrap();
        assert_eq!(ix.conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), SCHEMA_VERSION);
        let n = ix.recent(None, 10).unwrap();
        let a = n.iter().find(|n| !n.downloading).unwrap();
        assert_eq!((a.first_line.as_str(), a.first_line_md.as_str()), ("bold x", "**bold** x"));
        let s = n.iter().find(|n| n.downloading).unwrap();
        assert_eq!((s.first_line.as_str(), s.first_line_md.as_str()), ("grocery list", "grocery list"));
    }

    /// A note whose front matter didn't parse is stored with its whole file as its body: the upgrade gives it the first
    /// line a fresh index does, past the front matter, never a line of its YAML.
    #[test]
    fn the_upgrade_to_nine_reads_a_broken_front_matter_note_as_a_fresh_index_does() {
        let text = "---\nid: [unclosed\n---\nReal **title**\n";
        let parsed = crate::note::parse_note_lenient(Path::new("bad.md"), text, dt("2026-11-18T12:00:00-08:00"));
        assert_eq!(parsed.body, text, "leniently parsed: the whole file");
        let d = tempfile::tempdir().unwrap();
        let first_md = |p: &Path| Index::open(p).unwrap().recent(None, 10).unwrap().remove(0).first_line_md;
        let fresh = d.path().join("fresh.db");
        Index::open(&fresh).unwrap().upsert(&parsed, "").unwrap();
        let old = d.path().join("old.db");
        {
            let mut ix = Index::open(&old).unwrap();
            ix.upsert(&parsed, "").unwrap();
            as_version(&ix, 8, NOTES_8);
        }
        assert_eq!(first_md(&old), "Real **title**");
        assert_eq!(first_md(&old), first_md(&fresh), "as a fresh index stores it");
    }

    /// Schema 9's `notes` columns, as they were (`NOTES_5`).
    const NOTES_9: &str = "
        id TEXT PRIMARY KEY, rel_path TEXT UNIQUE NOT NULL, created TEXT NOT NULL,
        created_sort TEXT NOT NULL, updated TEXT, first_line TEXT NOT NULL,
        has_attachments INT NOT NULL DEFAULT 0, ocr_pending INT NOT NULL DEFAULT 0,
        copy_of TEXT, mtime_ns INTEGER NOT NULL DEFAULT 0, ctime_ns INTEGER NOT NULL DEFAULT 0,
        size INTEGER NOT NULL DEFAULT 0,
        app TEXT, bundle TEXT, window TEXT,
        proj_key TEXT NOT NULL DEFAULT '', name_key TEXT NOT NULL DEFAULT '',
        day TEXT NOT NULL DEFAULT '', body TEXT NOT NULL DEFAULT '',
        conflict_copy INT NOT NULL DEFAULT 0, downloading INT NOT NULL DEFAULT 0,
        first_line_md TEXT NOT NULL DEFAULT ''";

    /// An index from schema 9 gains `picture_kinds` in place, from each row's stored body and path: every row ends with
    /// the kinds a fresh index of the same notes stores, the broken-front-matter and stand-in rows among them.
    #[test]
    fn an_index_at_nine_upgrades_to_ten_filling_the_picture_kinds() {
        use crate::note::PictureKinds;
        let at = dt("2026-11-18T12:00:00-08:00");
        let lenient = |rel: &str, text: &str| crate::note::parse_note_lenient(Path::new(rel), text, at);
        let parsed = vec![
            lenient("shot.md", "a\n\n![screenshot 09:00](shot.assets/s.png)\n"),
            lenient("pic.md", "b\n\n![](pic.assets/p.png)\n"),
            lenient("both.md", "c\n\n![screenshot 09:00](both.assets/s.png)\n![](both.assets/p.png)\n"),
            lenient("none.md", "d\n"),
            lenient("hand.md", "e\n\n![shot of it](hand.assets/x.png)\n"),
            lenient("bad.md", "---\nid: [unclosed\n---\nReal\n\n![screenshot 09:00](bad.assets/s.png)\n"),
            crate::note::stand_in_note(Path::new("0942-grocery-list.md"), at.into()),
        ];
        let d = tempfile::tempdir().unwrap();
        let fill = |p: &Path, version: Option<(i64, &str)>| {
            let mut ix = Index::open(p).unwrap();
            for n in &parsed {
                ix.upsert(n, "").unwrap();
            }
            if let Some((v, columns)) = version {
                as_version(&ix, v, columns);
            }
        };
        let kinds = |p: &Path| -> Vec<(String, PictureKinds)> {
            let ix = Index::open(p).unwrap();
            let mut v: Vec<_> = ix.recent(None, 20).unwrap().into_iter().map(|n| (n.rel_path.to_string_lossy().into_owned(), n.picture_kinds)).collect();
            v.sort_by(|a, b| a.0.cmp(&b.0));
            v
        };
        let (fresh, old) = (d.path().join("fresh.db"), d.path().join("old.db"));
        fill(&fresh, None);
        fill(&old, Some((9, NOTES_9)));
        let up = kinds(&old);
        assert_eq!(up, kinds(&fresh), "as a fresh index stores them");
        let of = |rel: &str| up.iter().find(|(p, _)| p == rel).unwrap().1;
        let (shot, pic) = (PictureKinds { shot: true, picture: false }, PictureKinds { shot: false, picture: true });
        assert_eq!(
            [of("shot.md"), of("pic.md"), of("both.md"), of("none.md"), of("hand.md"), of("bad.md")],
            [shot, pic, PictureKinds { shot: true, picture: true }, PictureKinds::default(), pic, shot]
        );
        assert_eq!(of("0942-grocery-list.md"), PictureKinds::default());
    }

    #[test]
    fn recent_carries_the_markdown_first_line() {
        let d = tempfile::tempdir().unwrap();
        let mut ix = Index::open(&d.path().join("index.db")).unwrap();
        note(&mut ix, "a.md", "2026-11-04T09:00:00-08:00", "", "# Head *it*\n");
        let n = ix.recent(None, 10).unwrap();
        assert_eq!((n[0].first_line.as_str(), n[0].first_line_md.as_str()), ("Head it", "Head *it*"));
    }

    /// Makes `ix` an index at `version`: its `notes` table is made again with that version's `columns`, each row kept
    /// (its rowid and the columns it still has), and the version set. The indexes on `notes` go; `open` makes them.
    fn as_version(ix: &Index, version: i64, columns: &str) {
        ix.conn.execute_batch(&format!("CREATE TABLE notes_old({columns})")).unwrap();
        let names: Vec<String> = {
            let mut st = ix.conn.prepare("SELECT name FROM pragma_table_info('notes_old')").unwrap();
            st.query_map([], |r| r.get(0)).unwrap().map(|r| r.unwrap()).collect()
        };
        let names = names.join(", ");
        ix.conn
            .execute_batch(&format!(
                "INSERT INTO notes_old(rowid, {names}) SELECT rowid, {names} FROM notes;
                 DROP TABLE notes; ALTER TABLE notes_old RENAME TO notes; PRAGMA user_version = {version};"
            ))
            .unwrap();
    }

    /// An index from schema 5 is brought up to date in place, from its own rows: a note whose file isn't here (one
    /// still in the cloud) keeps its text, `meta` stays, and the same-id copies it lists leave the lists.
    #[test]
    fn an_old_index_upgrades_without_reading_notes() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("index.db");
        let id = Ulid::new();
        let before = {
            let mut ix = Index::open(&p).unwrap();
            for rel in ["n.md", "n 2.md"] {
                same_note(&mut ix, rel, id);
            }
            note(&mut ix, "cloud.md", "2026-11-04T09:00:00-08:00", "", "text only the index has");
            ix.conn.execute_batch("INSERT INTO meta(key, value) VALUES ('k', 'v')").unwrap();
            let before = ix.dump().unwrap();
            as_version(&ix, 5, NOTES_5);
            before
        };
        assert!(!d.path().join("cloud.md").exists());
        let ix = Index::open(&p).unwrap();
        assert_eq!(ix.conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), SCHEMA_VERSION);
        let body: String = ix.conn.query_row("SELECT body FROM notes WHERE rel_path = 'cloud.md'", [], |r| r.get(0)).unwrap();
        assert_eq!(body, "text only the index has");
        assert_eq!(ids(ix.search("only", 10).unwrap()), [crate::note::derived_id(Path::new("cloud.md"))]);
        assert_eq!(ix.conn.query_row("SELECT value FROM meta WHERE key = 'k'", [], |r| r.get::<_, String>(0)).unwrap(), "v");
        assert_eq!(paths(ix.recent(None, 10).unwrap()), [PathBuf::from("n.md"), PathBuf::from("cloud.md")]);
        assert_eq!(ix.conflict_copies().unwrap(), [(PathBuf::from("n 2.md"), PathBuf::from("n.md"))]);
        assert_eq!(ix.dump().unwrap(), before);
    }

    /// An index from schema 6 gains `downloading` in place: no note file is read, every row stays as it was, none is
    /// `downloading`, and `meta` stays.
    #[test]
    fn an_index_at_six_upgrades_to_seven_in_place() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("index.db");
        let id = Ulid::new();
        let before = {
            let mut ix = Index::open(&p).unwrap();
            for rel in ["n.md", "n 2.md"] {
                same_note(&mut ix, rel, id);
            }
            note(&mut ix, "cloud.md", "2026-11-04T09:00:00-08:00", "", "text only the index has");
            ix.conn.execute_batch("INSERT INTO meta(key, value) VALUES ('k', 'v')").unwrap();
            let before = ix.dump().unwrap();
            as_version(&ix, 6, NOTES_6);
            before
        };
        assert!(!d.path().join("cloud.md").exists());
        let ix = Index::open(&p).unwrap();
        assert_eq!(ix.conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), SCHEMA_VERSION);
        assert_eq!(ix.dump().unwrap(), before);
        assert_eq!(ids(ix.search("only", 10).unwrap()), [crate::note::derived_id(Path::new("cloud.md"))]);
        assert!(ix.recent(None, 10).unwrap().iter().all(|n| !n.downloading));
        assert_eq!(ix.conn.query_row("SELECT value FROM meta WHERE key = 'k'", [], |r| r.get::<_, String>(0)).unwrap(), "v");
        assert_eq!(ix.conflict_copies().unwrap(), [(PathBuf::from("n 2.md"), PathBuf::from("n.md"))]);
    }

    /// An index from schema 7 gains an empty `pictures` table in place: its notes stay, and the table works.
    #[test]
    fn an_index_at_version_7_upgrades_with_an_empty_picture_table() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("index.db");
        let (a, hash) = (PictureRow { rel_path: "n.assets/a.png".into(), size: 1, mtime_ns: 5, hash: [1; 32] }, [1; 32]);
        {
            let mut ix = Index::open(&p).unwrap();
            note(&mut ix, "n.md", "2026-11-04T09:00:00-08:00", "", "hello");
            ix.record_picture(&a).unwrap();
            ix.conn.execute_batch("DROP TABLE pictures").unwrap();
            as_version(&ix, 7, NOTES_8); // 7 and 8 differ by the `pictures` table alone
        }
        let ix = Index::open(&p).unwrap();
        assert_eq!(paths(ix.recent(None, 10).unwrap()), [PathBuf::from("n.md")]);
        assert!(ix.pictures_with_hash(&hash).unwrap().is_empty());
        ix.record_picture(&a).unwrap();
        assert_eq!(ix.pictures_with_hash(&hash).unwrap(), [a]);
    }

    /// The note at `rel`'s `note_days` rows, by day.
    fn days(ix: &Index, rel: &str) -> Vec<(String, String)> {
        let mut st = ix
            .conn
            .prepare("SELECT d.day, d.kind FROM note_days d JOIN notes n ON n.rowid = d.note WHERE n.rel_path = ?1 ORDER BY d.day")
            .unwrap();
        st.query_map([rel], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(|r| r.unwrap()).collect()
    }
    fn day_row(day: &str, kind: &str) -> (String, String) {
        (day.into(), kind.into())
    }

    #[test]
    fn the_day_is_the_capture_local_date_not_utc() {
        let mut ix = mem();
        let text = "---\ncreated: 2026-11-05T23:30:00-08:00\n---\nlate\n"; // the 6th in UTC
        ix.upsert(&parse_note(Path::new("a.md"), text, dt("2026-11-08T09:00:00-08:00")).unwrap(), "").unwrap();
        let day: String = ix.conn.query_row("SELECT day FROM notes", [], |r| r.get(0)).unwrap();
        assert_eq!(day, "2026-11-05");
        assert_eq!(days(&ix, "a.md"), [day_row("2026-11-05", "created")]);
    }

    #[test]
    fn append_markers_add_days_once_each() {
        let mut ix = mem();
        let note = |rel: &str, body: &str| {
            let text = format!("---\ncreated: 2026-11-05T09:00:00-08:00\n---\n{body}");
            parse_note(Path::new(rel), &text, dt("2026-11-08T09:00:00-08:00")).unwrap()
        };
        let body = "a\n\n*+ 2026-11-07 10:15*\nb\n\n*+ 2026-11-07 11:00*\nc\n\n*+ 2026-11-05 23:50*\nd";
        ix.upsert(&note("a.md", body), "").unwrap();
        assert_eq!(days(&ix, "a.md"), [day_row("2026-11-05", "created"), day_row("2026-11-07", "appended")]);
        ix.upsert(&note("b.md", "a\n\n```\n*+ 2026-11-07 10:15*\n```\n"), "").unwrap();
        assert_eq!(days(&ix, "b.md"), [day_row("2026-11-05", "created")]);
    }

    #[test]
    fn the_app_columns_follow_the_app_context() {
        let (_d, s, mut ix) = setup_mem();
        let code = AppContext { app: "Code".into(), bundle: Some("com.microsoft.VSCode".into()), window: Some("lib.rs — note_app".into()) };
        let mut make = |body: &str, ctx: Option<&AppContext>, at: &str| {
            let r = s.create(body, &[], ctx, dt(at)).unwrap();
            reindex(&s, &mut ix, &r.rel_path);
            r.rel_path.to_string_lossy().into_owned()
        };
        // The newest note names the app.
        make("older", Some(&AppContext { app: "Visual Studio Code".into(), ..code.clone() }), "2026-11-08T09:00:00-08:00");
        let a = make("with a bundle", Some(&code), "2026-11-08T09:01:00-08:00");
        let b = make("without one", Some(&AppContext { bundle: None, ..code.clone() }), "2026-11-08T09:02:00-08:00");
        let c = make("no app", None, "2026-11-08T09:03:00-08:00");
        type Cols = (Option<String>, Option<String>, Option<String>);
        let cols = |rel: &str| -> Cols {
            ix.conn.query_row("SELECT app, bundle, window FROM notes WHERE rel_path = ?1", [rel], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap()
        };
        let some = |s: &str| Some(s.to_string());
        assert_eq!(cols(&a), (some("Code"), some("com.microsoft.VSCode"), some("lib.rs — note_app")));
        assert_eq!(cols(&b).1, some("app:code"));
        assert_eq!(cols(&c), (None, None, None));
        let app = |display: &str, key: &str, count| AppCount { display: display.into(), key: key.into(), count };
        assert_eq!(ix.apps().unwrap(), [app("Code", "com.microsoft.VSCode", 2), app("Code", "app:code", 1)]);
    }

    #[test]
    fn the_name_key_is_the_file_stem_folded() {
        let mut ix = mem();
        let n = parse_note(Path::new("Daily/Cafe\u{301} Notes.md"), "x", dt("2026-11-08T09:00:00-08:00")).unwrap();
        ix.upsert(&n, "").unwrap();
        let (key, body): (String, String) = ix.conn.query_row("SELECT name_key, body FROM notes", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!((key.as_str(), body.as_str()), ("caf\u{e9} notes", "x"));
    }

    #[test]
    fn search_ignores_link_destinations() {
        let (_d, s, mut ix) = setup();
        add(&s, &mut ix, "see [GC](../2026-11-05/0942-gc.md)", "2026-11-08T09:00:00-08:00");
        assert!(ix.search("2026", 10).unwrap().is_empty());
        assert!(ix.search("md", 10).unwrap().is_empty());
        assert_eq!(ix.search("GC", 10).unwrap().len(), 1);
    }

    #[test]
    fn search_finds_a_web_address_and_never_a_note_path() {
        let (_d, s, mut ix) = setup();
        add(&s, &mut ix, "see [repo](https://github.com/acme/notrino) and [GC](../2026-11-05/0942-gc.md)", "2026-11-08T09:00:00-08:00");
        for found in ["github", "acme", "https", "repo", "GC"] {
            assert_eq!(ix.search(found, 10).unwrap().len(), 1, "{found}");
        }
        for missed in ["2026", "11", "0942", "md"] {
            assert!(ix.search(missed, 10).unwrap().is_empty(), "{missed}");
        }
    }

    #[test]
    fn search_ignores_reference_definitions_and_image_destinations() {
        let (_d, s, mut ix) = setup();
        let body = "[GC][gc] and ![diagram](n.assets/screen-1.png) here\n\n[gc]: ../2026-11-05/0942-gc.md \"Plan\"\n";
        add(&s, &mut ix, body, "2026-11-08T09:00:00-08:00");
        for found in ["GC", "diagram", "here"] {
            assert_eq!(ix.search(found, 10).unwrap().len(), 1, "{found}");
        }
        for missed in ["plan", "2026", "0942", "md", "assets", "screen", "png"] {
            assert!(ix.search(missed, 10).unwrap().is_empty(), "{missed}");
        }
    }

    #[test]
    fn a_snippet_never_ends_in_a_line_break() {
        let (_d, s, mut ix) = setup();
        add(&s, &mut ix, "same budget\n", "2026-11-08T09:00:00-08:00");
        shot_note(&s, &mut ix, "shot budget", "2026-11-08T09:01:00-08:00");
        let mut snippets: Vec<String> = ix.search("budget", 10).unwrap().into_iter().map(|h| h.snippet.replace(['\u{2}', '\u{3}'], "")).collect();
        snippets.sort();
        assert_eq!(snippets, ["same budget", "shot budget"]);
    }

    #[test]
    fn rebuild_skips_conflict_and_hidden_files() {
        let (d, s, mut ix) = setup();
        s.create("real", &[], None, dt("2026-11-08T09:00:00-08:00")).unwrap();
        for hidden in [crate::hidden::DIR, crate::hidden::LEGACY_DIR] {
            fs::create_dir_all(d.path().join(hidden)).unwrap();
            fs::write(d.path().join(hidden).join("x.md"), "hidden").unwrap();
        }
        fs::write(d.path().join("n.sync-conflict-20261108-1234-ABC.md"), "conflict").unwrap();
        fs::write(d.path().join("n.txt"), "txt").unwrap();
        assert_eq!(ix.rebuild(&s).unwrap(), 1);
    }

    #[test]
    fn indexes_file_without_front_matter() {
        let (d, s, mut ix) = setup();
        fs::write(d.path().join("hand.md"), "plain words here").unwrap();
        assert_eq!(ix.rebuild(&s).unwrap(), 1);
        assert_eq!(ix.search("plain", 10).unwrap().len(), 1);
        assert_eq!(ix.recent(None, 5).unwrap()[0].rel_path, PathBuf::from("hand.md"));
    }

    #[test]
    fn indexes_file_with_invalid_front_matter() {
        let (d, s, mut ix) = setup();
        fs::write(d.path().join("bad.md"), "---\n: [\n---\nbroken zebra").unwrap();
        assert_eq!(ix.rebuild(&s).unwrap(), 1);
        assert_eq!(ix.search("zebra", 10).unwrap().len(), 1);
    }

    #[test]
    fn index_one_megabyte_note_under_200ms() {
        // In memory: the indexing cost, not the disk's. Under the parallel tests' F_FULLFSYNC load a
        // commit to a file waits ~400 ms for its fsync, while the upsert itself takes ~10 ms.
        let mut ix = mem();
        let body = "lorem ipsum dolor sit amet #tag ".repeat(32_000);
        let n = parse_note(Path::new("big.md"), &body, dt("2026-11-08T09:00:00-08:00")).unwrap();
        // Best of 3: other tests compete for the CPU.
        let el = (0..3)
            .map(|_| {
                let t = std::time::Instant::now();
                ix.upsert(&n, "").unwrap();
                t.elapsed()
            })
            .min()
            .unwrap();
        eprintln!("1MB upsert (best of 3): {el:?}");
        let limit = crate::fixtures::time_limit(200);
        assert!(el < limit, "{el:?} (limit {limit:?})");
    }

    fn shot_note(s: &NoteStore, ix: &mut Index, body: &str, at: &str) -> crate::note::NoteRef {
        let r = s
            .create(body, &[crate::store::NewAttachment::Screenshot { png: std::sync::Arc::new(b"PNG".to_vec().into()), captured: dt(at) }], None, dt(at))
            .unwrap();
        reindex(s, ix, &r.rel_path);
        r
    }

    #[test]
    fn search_finds_ocr_text_with_badge() {
        let (_d, s, mut ix) = setup();
        let r = shot_note(&s, &mut ix, "hello", "2026-11-08T09:00:00-08:00");
        let n = s.read(&r.rel_path).unwrap();
        s.write_ocr(&r.rel_path, &n.attachments[0], "a marigold diagram").unwrap();
        reindex(&s, &mut ix, &r.rel_path);
        let h = ix.search("mari", 10).unwrap();
        assert_eq!(h.len(), 1);
        assert!(h[0].in_ocr);
        assert!(h[0].snippet.contains('\u{2}'), "{}", h[0].snippet);
        let h = ix.search("hello", 10).unwrap();
        assert_eq!(h.len(), 1);
        assert!(!h[0].in_ocr);
    }

    #[test]
    fn search_ignores_image_link_text() {
        let (_d, s, mut ix) = setup();
        shot_note(&s, &mut ix, "hi", "2026-11-08T09:00:00-08:00");
        assert!(ix.search("screenshot", 10).unwrap().is_empty());
        assert!(ix.search("png", 10).unwrap().is_empty());
        assert_eq!(ix.search("hi", 10).unwrap().len(), 1);
    }

    #[test]
    fn has_attachments_and_ocr_pending() {
        let (_d, s, mut ix) = setup();
        let r = shot_note(&s, &mut ix, "hi", "2026-11-08T09:00:00-08:00");
        assert!(ix.recent(None, 5).unwrap()[0].has_attachments);
        assert_eq!(ix.ocr_pending().unwrap(), vec![r.rel_path.clone()]);
        let n = s.read(&r.rel_path).unwrap();
        s.write_ocr(&r.rel_path, &n.attachments[0], "text").unwrap();
        reindex(&s, &mut ix, &r.rel_path);
        assert!(ix.ocr_pending().unwrap().is_empty());
    }

    #[test]
    fn picture_kinds_are_indexed() {
        use crate::note::PictureKinds;
        use crate::store::{NewAttachment, PictureSource};
        let (_d, s, mut ix) = setup();
        let kinds = |ix: &Index, rel: &Path| ix.recent(None, 20).unwrap().into_iter().find(|n| n.rel_path == rel).unwrap().picture_kinds;
        let (shot, picture) = (PictureKinds { shot: true, picture: false }, PictureKinds { shot: false, picture: true });
        let src = tempfile::tempdir().unwrap();
        let file = src.path().join("outside.png");
        std::fs::write(&file, b"other bytes").unwrap();
        let pic = || NewAttachment::Picture(PictureSource::File(file.clone()));
        let shot_at = |at: &str| NewAttachment::Screenshot { png: std::sync::Arc::new(b"PNG".to_vec().into()), captured: dt(at) };
        let make = |ix: &mut Index, body: &str, at: &str, with: &[NewAttachment]| {
            let r = s.create(body, with, None, dt(at)).unwrap();
            reindex(&s, ix, &r.rel_path);
            r.rel_path
        };
        let a = make(&mut ix, "shot", "2026-11-08T09:00:00-08:00", &[shot_at("2026-11-08T09:00:00-08:00")]);
        let b = make(&mut ix, "pic", "2026-11-08T09:01:00-08:00", &[pic()]);
        let c = make(&mut ix, "both", "2026-11-08T09:02:00-08:00", &[shot_at("2026-11-08T09:02:00-08:00"), pic()]);
        let n = make(&mut ix, "none", "2026-11-08T09:03:00-08:00", &[]);
        assert_eq!(kinds(&ix, &a), shot);
        assert_eq!(kinds(&ix, &b), picture);
        assert_eq!(kinds(&ix, &c), PictureKinds { shot: true, picture: true });
        assert_eq!(kinds(&ix, &n), PictureKinds::default());

        // A link written by hand has no front matter entry, so it is a picture however it was made.
        let e = make(&mut ix, "hand", "2026-11-08T09:04:00-08:00", &[]);
        let assets = e.with_extension("assets");
        let text = format!("hand\n\n![]({}/x.png)\n", assets.file_name().unwrap().to_string_lossy());
        let parsed = crate::note::parse_note_with(&e, &text, dt("2026-11-08T09:04:00-08:00"), |_| Some(dt("2026-11-08T09:04:00-08:00"))).unwrap();
        assert_eq!(parsed.picture_kinds, picture, "a captured time from the file's mtime does not make a screenshot");
        ix.upsert_pending(&parsed, "", 0).unwrap();
        assert_eq!(kinds(&ix, &e), picture);

        let h = make(&mut ix, "hand shot", "2026-11-08T09:05:00-08:00", &[]);
        let text = format!("hand shot\n\n![screenshot 09:00]({}/s.png)\n", h.with_extension("assets").file_name().unwrap().to_string_lossy());
        let parsed = crate::note::parse_note_with(&h, &text, dt("2026-11-08T09:05:00-08:00"), |_| None).unwrap();
        ix.upsert_pending(&parsed, "", 0).unwrap();
        assert_eq!(kinds(&ix, &h), shot);

        // The column is rebuilt from the files.
        ix.rebuild(&s).unwrap();
        assert_eq!(kinds(&ix, &a), shot);
        assert_eq!(kinds(&ix, &c), PictureKinds { shot: true, picture: true });
    }

    #[test]
    fn bits_round_trip() {
        use crate::note::PictureKinds;
        for (shot, picture) in [(false, false), (true, false), (false, true), (true, true)] {
            let k = PictureKinds { shot, picture };
            assert_eq!(PictureKinds::from_bits(k.bits()), k);
        }
        assert_eq!(PictureKinds { shot: true, picture: true }.bits(), 3);
    }

    #[test]
    fn rebuild_identical_with_ocr() {
        let (d, s, mut a) = setup();
        for i in 0..5 {
            s.create(&format!("note {i}"), &[], None, dt(&format!("2026-11-08T09:{i:02}:00-08:00"))).unwrap();
        }
        let r = shot_note(&s, &mut a, "with shot", "2026-11-08T10:00:00-08:00");
        let n = s.read(&r.rel_path).unwrap();
        s.write_ocr(&r.rel_path, &n.attachments[0], "marigold").unwrap();
        let r2 = shot_note(&s, &mut a, "pending shot", "2026-11-08T10:01:00-08:00");
        a.rebuild(&s).unwrap();
        let before = a.dump().unwrap();
        assert!(before.iter().any(|l| l.contains("marigold")));
        drop(a);
        let p = d.path().join(crate::hidden::DIR).join("index.db");
        fs::remove_file(&p).unwrap();
        let mut b = Index::open(&p).unwrap();
        b.rebuild(&s).unwrap();
        assert_eq!(before, b.dump().unwrap());
        assert_eq!(b.ocr_pending().unwrap(), vec![r2.rel_path]);
    }

    #[test]
    fn ocr_text_never_reads_outside() {
        let (d, s, _ix) = setup();
        fs::write(d.path().join("secret.txt"), "TOPSECRET").unwrap();
        let outer = d.path().join("a/b");
        fs::create_dir_all(&outer).unwrap();
        let text = "---\nid: 01J00000000000000000000000\nattachments:\n  - {file: n.assets/s.png, ocr: ../../../secret.txt}\n---\n![x](n.assets/s.png)\n";
        fs::write(outer.join("n.md"), text).unwrap();
        let n = s.read(Path::new("a/b/n.md")).unwrap();
        assert_eq!(n.attachments.len(), 1);
        assert_eq!(s.ocr_text(&n), "");
        assert!(s.pending_ocr(&n).is_empty());
    }

    #[test]
    fn write_ocr_is_own_write() {
        let (_d, s, mut ix) = setup();
        let r = shot_note(&s, &mut ix, "hi", "2026-11-08T09:00:00-08:00");
        let n = s.read(&r.rel_path).unwrap();
        let a = &n.attachments[0];
        s.write_ocr(&r.rel_path, a, "words").unwrap();
        let side = r.rel_path.parent().unwrap().join(a.ocr.as_ref().unwrap());
        assert!(s.is_own_write(&side, &crate::fsutil::content_hash(b"words")));
        let bad = crate::note::Attachment { file: "x.png".into(), ocr: Some("../x.txt".into()), captured: None };
        assert!(matches!(s.write_ocr(&r.rel_path, &bad, "x"), Err(crate::store::StoreError::InvalidPath)));
    }

    #[test]
    fn pending_ocr_only_png() {
        let (d, s, mut ix) = setup();
        let r = shot_note(&s, &mut ix, "hi", "2026-11-08T09:00:00-08:00");
        let dir = d.path().join(r.rel_path.parent().unwrap());
        let stem = r.rel_path.file_stem().unwrap().to_string_lossy().into_owned();
        fs::write(dir.join(format!("{stem}.assets/pic.jpg")), b"J").unwrap();
        let mut n = s.read(&r.rel_path).unwrap();
        n.attachments.push(crate::note::Attachment { file: format!("{stem}.assets/pic.jpg").into(), ocr: Some(format!("{stem}.assets/pic.ocr.txt").into()), captured: None });
        let p = s.pending_ocr(&n);
        assert_eq!(p.len(), 1);
        let f = p[0].file.to_string_lossy();
        assert!(f.contains("screen-1-") && f.ends_with(".png"), "{f}");
    }

    #[test]
    fn pending_ocr_skips_missing_png() {
        let (d, s, mut ix) = setup();
        let r = shot_note(&s, &mut ix, "hi", "2026-11-08T09:00:00-08:00");
        let n = s.read(&r.rel_path).unwrap();
        assert_eq!(s.pending_ocr(&n).len(), 1);
        fs::remove_file(d.path().join(r.rel_path.parent().unwrap()).join(&n.attachments[0].file)).unwrap();
        assert!(s.pending_ocr(&n).is_empty());
    }

    /// The same front matter in `n.md` and `n copy.md` (Finder's Duplicate, which no sync program makes).
    fn twins(d: &tempfile::TempDir) -> Ulid {
        let id = Ulid::new();
        for f in ["n.md", "n copy.md"] {
            fs::write(d.path().join(f), format!("---\nid: {id}\n---\nsame text\n")).unwrap();
        }
        id
    }

    #[test]
    fn copies_index_the_same_in_any_order() {
        let (d, s, mut a) = setup();
        twins(&d);
        a.rebuild(&s).unwrap();
        let want = a.dump().unwrap();
        assert_eq!(want.len(), 2, "{want:?}");
        for order in [["n copy.md", "n.md"], ["n.md", "n copy.md"]] {
            let mut b = mem();
            for f in order {
                reindex(&s, &mut b, Path::new(f));
            }
            assert_eq!(b.dump().unwrap(), want, "{order:?}");
        }
    }

    #[test]
    fn two_files_with_one_id_are_both_listed_and_the_shorter_path_holds_it() {
        let (d, s, mut ix) = setup();
        let id = twins(&d);
        ix.rebuild(&s).unwrap();
        assert_eq!(ix.path_for_id(id).unwrap(), Some(PathBuf::from("n.md")));
        let copy = ix.recent(None, 10).unwrap().into_iter().find(|n| n.rel_path == Path::new("n copy.md")).unwrap();
        assert_eq!((copy.copy, copy.id), (true, crate::note::derived_id(Path::new("n copy.md"))));
        assert_eq!(ix.copy_of(copy.id, Path::new("n copy.md")).unwrap(), Some(id));
        assert_eq!(ix.copy_of(id, Path::new("n.md")).unwrap(), None, "the holder is no copy");
        assert_eq!(ix.copy_of(id, Path::new("n copy.md")).unwrap(), None, "listed under its own id only");
        let hits = ix.search("same", 10).unwrap();
        assert_eq!(hits.iter().map(|h| (h.note.rel_path.to_string_lossy().into_owned(), h.note.copy)).collect::<std::collections::BTreeSet<_>>(), [("n copy.md".into(), true), ("n.md".into(), false)].into());
    }

    #[test]
    fn removing_the_holder_promotes_the_copy() {
        let (d, s, mut ix) = setup();
        let id = twins(&d);
        ix.rebuild(&s).unwrap();
        fs::remove_file(d.path().join("n.md")).unwrap();
        ix.remove(Path::new("n.md")).unwrap();
        assert_eq!(ix.path_for_id(id).unwrap(), Some(PathBuf::from("n copy.md")));
        assert!(!ix.recent(None, 10).unwrap()[0].copy);
    }

    #[test]
    fn removing_a_copy_leaves_the_holder_alone() {
        let (d, s, mut ix) = setup();
        let id = twins(&d);
        ix.rebuild(&s).unwrap();
        fs::remove_file(d.path().join("n copy.md")).unwrap();
        ix.remove(Path::new("n copy.md")).unwrap();
        assert_eq!(ix.path_for_id(id).unwrap(), Some(PathBuf::from("n.md")));
        assert_eq!(ix.dump().unwrap().len(), 1);
    }

    #[test]
    fn a_holder_that_becomes_a_copy_keeps_its_tags() {
        let (d, s, mut ix) = setup();
        let id = Ulid::new();
        fs::write(d.path().join("n copy.md"), format!("---\nid: {id}\ntags: [twin]\n---\nsame text #copied\n")).unwrap();
        reindex(&s, &mut ix, Path::new("n copy.md"));
        fs::write(d.path().join("n.md"), format!("---\nid: {id}\n---\nsame text\n")).unwrap();
        reindex(&s, &mut ix, Path::new("n.md"));
        let copy = crate::note::derived_id(Path::new("n copy.md"));
        assert_eq!(ids(ix.search("#twin #copied", 10).unwrap()), [copy]);
        assert_eq!(ix.tags().unwrap().iter().map(|t| (t.key.as_str(), t.count)).collect::<Vec<_>>(), [("copied", 1), ("twin", 1)]);
        // A save to the holder leaves the copy as it was.
        reindex(&s, &mut ix, Path::new("n.md"));
        assert_eq!(ids(ix.search("#twin", 10).unwrap()), [copy]);
        assert_eq!(ix.path_for_id(id).unwrap(), Some(PathBuf::from("n.md")));
    }

    /// Indexes the file `rel` claiming `id`, with the text every file of that note has here: created on November 5,
    /// captured from a `note_app` window in Code, pinned to the Work tag's page, with `#work`, a link by name to
    /// `other.md`, one by path to `third.md`, and one to the Work tag's page.
    fn same_note(ix: &mut Index, rel: &str, id: Ulid) {
        let text = format!(
            "---\nid: {id}\ncreated: 2026-11-05T09:00:00-08:00\nnotrino_pins: [notrino://tag/work]\n---\n\
             same text #work [[other]] [t](third.md) [w](notrino://tag/work)\n"
        );
        let mut n = parse_note(Path::new(rel), &text, dt("2026-11-18T12:00:00-08:00")).unwrap();
        n.app_context = Some(AppContext { app: CODE.0.into(), bundle: Some(CODE.1.into()), window: Some("lib.rs — note_app".into()) });
        ix.upsert(&n, "").unwrap();
    }
    /// Each file the index lists, by path, and whether it is listed as a copy.
    fn listed(ix: &Index) -> Vec<(PathBuf, bool)> {
        let mut v: Vec<(PathBuf, bool)> = ix.recent(None, 100).unwrap().into_iter().map(|n| (n.rel_path, n.copy)).collect();
        v.sort();
        v
    }
    fn pair(copy: &str, note: &str) -> (PathBuf, PathBuf) {
        (PathBuf::from(copy), PathBuf::from(note))
    }

    /// `n 2.md` (iCloud's, or Finder's Keep Both) claims `n.md`'s id: a conflict copy. No list or count has it, and
    /// `conflict_copies` pairs it with its note; a lookup by id or path finds it as before.
    #[test]
    fn a_same_id_copy_by_name_leaves_the_lists() {
        let mut ix = mem();
        let other = note(&mut ix, "other.md", "2026-11-04T09:00:00-08:00", "", "other");
        let third = note(&mut ix, "third.md", "2026-11-04T09:01:00-08:00", "", "third");
        let id = Ulid::new();
        for rel in ["n.md", "n 2.md"] {
            same_note(&mut ix, rel, id);
        }
        let (n, copy) = (PathBuf::from("n.md"), Path::new("n 2.md"));
        let only_n = || vec![n.clone()];
        assert_eq!(paths(ix.recent(None, 10).unwrap()), [n.clone(), third.clone(), other.clone()]);
        let found = |q: &str| ix.search(q, 10).unwrap().into_iter().map(|h| h.note.rel_path).collect::<Vec<_>>();
        assert_eq!((found("same"), found("#work"), ix.search_stats("same").unwrap().count), (only_n(), only_n(), 1));
        assert_eq!(paths(ix.labels_like("same", None, 10).unwrap()), only_n());
        assert_eq!(newest(&ix, &PageQuery::All), [n.clone(), third.clone(), other.clone()]);
        assert_eq!(ix.page_stats(&PageQuery::All).unwrap().count, 3);
        let d5 = ymd("2026-11-05");
        let project = project("note-app", "note_app", &[CODE.1], None);
        for q in [PageQuery::All, PageQuery::Day(d5), tag("work"), PageQuery::App(CODE.1.into()), project] {
            if q != PageQuery::All {
                assert_eq!((newest(&ix, &q), ix.page_stats(&q).unwrap().count), (only_n(), 1), "{q:?}");
            }
            assert_eq!(ix.heat(&q, d5, d5).unwrap(), [(d5, 1)], "{q:?}");
            assert!(ix.page_note(&q, copy).unwrap().is_none(), "{q:?}");
        }
        assert_eq!(rels(&ix.page_notes(&[copy.to_path_buf(), n.clone()]).unwrap()), only_n());
        assert_eq!(ix.recent_days(ymd("2026-11-06"), 1, 5).unwrap()[0].count, 1);
        assert_eq!((ix.tags().unwrap()[0].count, ix.apps().unwrap()[0].count), (1, 1));
        assert_eq!(ix.candidate("note_app").unwrap().map(|c| c.notes), Some(1));
        let work = PageUri::Tag("work".into());
        assert_eq!((ix.pinned(&work).unwrap(), paths(ix.linked_here(&work).unwrap())), (only_n(), only_n()));
        assert_eq!((paths(ix.backlinks(&other).unwrap()), paths(ix.backlinks(&third).unwrap())), (only_n(), only_n()));
        assert_eq!(ix.backlink_counts(&[other.clone(), third.clone()]).unwrap(), [(other, 1), (third, 1)].into());
        assert_eq!(ix.conflict_copies().unwrap(), [pair("n 2.md", "n.md")]);
        assert!(ix.duplicates().unwrap().is_empty());
        let own = crate::note::derived_id(copy);
        assert_eq!(
            (ix.path_for_id(id).unwrap(), ix.id_for_path(copy).unwrap(), ix.copy_of(own, copy).unwrap()),
            (Some(n), Some(own), Some(id))
        );
    }

    /// Finder's Duplicate, `n copy.md`, claims `n.md`'s id under a name no sync program makes: it stays listed, as a
    /// copy, and `duplicates` pairs it with its note.
    #[test]
    fn a_duplicate_under_another_name_stays_listed() {
        let mut ix = mem();
        let id = Ulid::new();
        for rel in ["n.md", "n copy.md"] {
            same_note(&mut ix, rel, id);
        }
        assert_eq!(listed(&ix), [(PathBuf::from("n copy.md"), true), (PathBuf::from("n.md"), false)]);
        assert_eq!(ix.search("same", 10).unwrap().len(), 2);
        assert_eq!(ix.duplicates().unwrap(), [pair("n copy.md", "n.md")]);
        assert!(ix.conflict_copies().unwrap().is_empty());
    }

    /// `1042-grocery-list.md` is named like OneDrive's copy of `1042-grocery.md`, but each claims its own id: two
    /// notes, both listed.
    #[test]
    fn a_look_alike_with_its_own_id_is_a_note() {
        let mut ix = mem();
        for rel in ["1042-grocery.md", "1042-grocery-list.md"] {
            same_note(&mut ix, rel, Ulid::new());
        }
        assert_eq!(listed(&ix), [(PathBuf::from("1042-grocery-list.md"), false), (PathBuf::from("1042-grocery.md"), false)]);
        assert!(ix.conflict_copies().unwrap().is_empty());
        assert!(ix.duplicates().unwrap().is_empty());
    }

    /// The copy indexed first holds the id until its note arrives; the rows end the same in either order.
    #[test]
    fn the_copy_inserted_first_settles_the_same() {
        let id = Ulid::new();
        let build = |order: [&str; 2]| {
            let mut ix = mem();
            for rel in order {
                same_note(&mut ix, rel, id);
            }
            ix
        };
        let (want, got) = (build(["n.md", "n 2.md"]), build(["n 2.md", "n.md"]));
        assert_eq!(got.dump().unwrap(), want.dump().unwrap());
        assert_eq!(listed(&got), [(PathBuf::from("n.md"), false)]);
        assert_eq!(got.conflict_copies().unwrap(), [pair("n 2.md", "n.md")]);
    }

    #[test]
    fn removing_the_note_lists_its_copy_again() {
        let mut ix = mem();
        let id = Ulid::new();
        for rel in ["n.md", "n 2.md"] {
            same_note(&mut ix, rel, id);
        }
        ix.remove(Path::new("n.md")).unwrap();
        assert_eq!(listed(&ix), [(PathBuf::from("n 2.md"), false)]);
        assert_eq!(ix.path_for_id(id).unwrap(), Some(PathBuf::from("n 2.md")));
        assert!(ix.conflict_copies().unwrap().is_empty());
    }

    /// `n 2 2.md` is no conflict copy of `n.md` but is one of `n 2.md`. When `n.md` goes, `n 2.md` holds the id, and
    /// `n 2 2.md`, a copy the change never weighed (`contenders`), is weighed against it all the same, as a rebuild
    /// would; and it is listed again when `n.md` comes back.
    #[test]
    fn a_new_holder_reweighs_every_copy() {
        let id = Ulid::new();
        let build = |rels: &[&str]| {
            let mut ix = mem();
            for rel in rels {
                same_note(&mut ix, rel, id);
            }
            ix
        };
        let mut ix = build(&["n.md", "n 2.md", "n 2 2.md"]);
        assert_eq!(listed(&ix), [(PathBuf::from("n 2 2.md"), true), (PathBuf::from("n.md"), false)]);
        assert_eq!((ix.conflict_copies().unwrap(), ix.duplicates().unwrap()), (vec![pair("n 2.md", "n.md")], vec![pair("n 2 2.md", "n.md")]));
        ix.remove(Path::new("n.md")).unwrap();
        assert_eq!(listed(&ix), [(PathBuf::from("n 2.md"), false)]);
        assert_eq!(ix.conflict_copies().unwrap(), [pair("n 2 2.md", "n 2.md")]);
        assert_eq!(ix.dump().unwrap(), build(&["n 2.md", "n 2 2.md"]).dump().unwrap());
        same_note(&mut ix, "n.md", id);
        assert_eq!(ix.dump().unwrap(), build(&["n.md", "n 2.md", "n 2 2.md"]).dump().unwrap());
    }

    /// Nōtrino's first save wrote `id: derived_id("Untitled.md")`; the note was renamed, then a new
    /// `Untitled.md` was made. The new file is at the path the id comes from, so it holds the id.
    #[test]
    fn the_file_at_the_path_an_id_comes_from_holds_it_and_the_renamed_note_is_the_copy() {
        let id = crate::note::derived_id(Path::new("Untitled.md"));
        for renamed in ["Idea.md", "Untitled renamed.md"] {
            for new_first in [false, true] {
                let case = format!("{renamed}, new file first: {new_first}");
                let (d, s, mut ix) = setup_mem();
                fs::write(d.path().join(renamed), format!("---\nid: {id}\n---\nthe original\n")).unwrap();
                fs::write(d.path().join("Untitled.md"), "a fresh note\n").unwrap();
                let order = if new_first { ["Untitled.md", renamed] } else { [renamed, "Untitled.md"] };
                for f in order {
                    reindex(&s, &mut ix, Path::new(f));
                }
                assert_eq!(ix.path_for_id(id).unwrap(), Some(PathBuf::from("Untitled.md")), "{case}");
                let rows = ix.recent(None, 10).unwrap();
                assert_eq!(rows.len(), 2, "{case}");
                let copy = rows.iter().find(|n| n.rel_path == Path::new(renamed)).unwrap();
                assert_eq!((copy.copy, copy.id), (true, crate::note::derived_id(Path::new(renamed))), "{case}");
                assert_eq!(ix.copy_of(copy.id, Path::new(renamed)).unwrap(), Some(id), "{case}");
                assert_eq!(ix.search("fresh", 10).unwrap().len(), 1, "{case}");
                let mut b = mem();
                b.rebuild(&s).unwrap();
                assert_eq!(ix.dump().unwrap(), b.dump().unwrap(), "{case}");
                // The new file goes: the renamed note takes the id back.
                fs::remove_file(d.path().join("Untitled.md")).unwrap();
                ix.remove(Path::new("Untitled.md")).unwrap();
                assert_eq!(ix.path_for_id(id).unwrap(), Some(PathBuf::from(renamed)), "{case}");
                assert!(!ix.recent(None, 10).unwrap()[0].copy, "{case}");
            }
        }
    }

    /// `Untitled.md` is a copy of `Plan.md` (they claim one id), so it is listed under its own path's id,
    /// which `Idea.md` claims (it was `Untitled.md` when Nōtrino first saved it). All three are listed,
    /// in every arrival order, and removals hand ids back as a rebuild would.
    #[test]
    fn an_id_derived_from_a_path_stays_with_the_file_there_in_any_order() {
        let (d, s, mut a) = setup_mem();
        let x = Ulid::new();
        let untitled = crate::note::derived_id(Path::new("Untitled.md"));
        fs::write(d.path().join("Plan.md"), format!("---\nid: {x}\n---\nthe plan\n")).unwrap();
        fs::write(d.path().join("Untitled.md"), format!("---\nid: {x}\n---\nthe plan, duplicated\n")).unwrap();
        fs::write(d.path().join("Idea.md"), format!("---\nid: {untitled}\n---\nthe idea\n")).unwrap();
        a.rebuild(&s).unwrap();
        let want = a.dump().unwrap();
        assert_eq!(want.len(), 3, "{want:?}");
        assert_eq!(a.path_for_id(x).unwrap(), Some(PathBuf::from("Plan.md")));
        assert_eq!(a.path_for_id(untitled).unwrap(), None, "listed there as a copy of the plan, not as the idea");
        assert_eq!(a.copy_of(untitled, Path::new("Untitled.md")).unwrap(), Some(x));
        assert_eq!(a.copy_of(crate::note::derived_id(Path::new("Idea.md")), Path::new("Idea.md")).unwrap(), Some(untitled));
        let files = ["Plan.md", "Untitled.md", "Idea.md"];
        for order in [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]] {
            let mut b = mem();
            for f in order {
                reindex(&s, &mut b, Path::new(files[f]));
            }
            assert_eq!(b.dump().unwrap(), want, "{order:?}");
        }
        // Each removal ends as a rebuild of what is left would.
        for gone in files {
            let mut b = mem();
            for f in files {
                reindex(&s, &mut b, Path::new(f));
            }
            let text = fs::read(d.path().join(gone)).unwrap();
            fs::remove_file(d.path().join(gone)).unwrap();
            b.remove(Path::new(gone)).unwrap();
            let mut c = mem();
            c.rebuild(&s).unwrap();
            assert_eq!((b.dump().unwrap().len(), b.dump().unwrap()), (2, c.dump().unwrap()), "without {gone}");
            fs::write(d.path().join(gone), text).unwrap();
        }
    }

    /// The orders `0..n` can arrive in.
    fn orders(n: usize) -> Vec<Vec<usize>> {
        if n == 0 {
            return vec![vec![]];
        }
        let mut out = Vec::new();
        for rest in orders(n - 1) {
            for at in 0..=rest.len() {
                let mut o = rest.clone();
                o.insert(at, n - 1);
                out.push(o);
            }
        }
        out
    }

    /// Every row is listed under its claim (a holder) or under its own path's id (a copy).
    fn assert_well_formed(ix: &Index, case: &str) {
        for line in ix.dump().unwrap() {
            let f: Vec<&str> = line.split('|').collect();
            let own = crate::note::derived_id(Path::new(f[1])).to_string();
            assert!(f[2].is_empty() || (f[0] == own && f[2] != own), "{case}: {line}");
        }
    }

    /// Two notes Nōtrino saved swap names (each now claims the other's path id), and a file with a
    /// shorter name claims one of those ids. Every file is listed, and every arrival order ends as the
    /// rebuild does. The reviewer's two name sets.
    #[test]
    fn a_loop_of_path_ids_settles_the_same_in_any_order() {
        for [a, b, z] in [["Alpha.md", "Beta.md", "Z.md"], ["Plan.md", "Todo.md", "Idea.md"]] {
            let (d, s, mut want) = setup_mem();
            let id = |p: &str| crate::note::derived_id(Path::new(p));
            fs::write(d.path().join(a), format!("---\nid: {}\n---\nwas at b\n", id(b))).unwrap();
            fs::write(d.path().join(b), format!("---\nid: {}\n---\nwas at a\n", id(a))).unwrap();
            fs::write(d.path().join(z), format!("---\nid: {}\n---\nwas at b, copied\n", id(b))).unwrap();
            assert_eq!(want.rebuild(&s).unwrap(), 3);
            let want = want.dump().unwrap();
            assert_eq!(want.len(), 3, "{want:?}");
            // The shorter name outranks the note in the loop, which breaks the loop: all three are copies.
            for f in [a, b, z] {
                assert!(want.iter().any(|l| l.starts_with(&format!("{}|{f}|", id(f)))), "{f}: {want:?}");
            }
            let files = [a, b, z];
            for order in orders(3) {
                let mut ix = mem();
                for &i in &order {
                    reindex(&s, &mut ix, Path::new(files[i]));
                }
                assert_eq!(ix.dump().unwrap(), want, "{order:?}");
            }
            // Without the shorter file the swapped pair keep each other's ids, in either order.
            fs::remove_file(d.path().join(z)).unwrap();
            let mut pair = mem();
            pair.rebuild(&s).unwrap();
            assert_eq!(pair.path_for_id(id(b)).unwrap(), Some(PathBuf::from(a)));
            assert_eq!(pair.path_for_id(id(a)).unwrap(), Some(PathBuf::from(b)));
            for order in [[a, b], [b, a]] {
                let mut ix = mem();
                for f in order {
                    reindex(&s, &mut ix, Path::new(f));
                }
                assert_eq!(ix.dump().unwrap(), pair.dump().unwrap(), "{order:?}");
            }
            // And removing the shorter file from the three hands the pair their ids back.
            let mut ix = mem();
            fs::write(d.path().join(z), format!("---\nid: {}\n---\nwas at b, copied\n", id(b))).unwrap();
            ix.rebuild(&s).unwrap();
            fs::remove_file(d.path().join(z)).unwrap();
            ix.remove(Path::new(z)).unwrap();
            assert_eq!(ix.dump().unwrap(), pair.dump().unwrap());
        }
    }

    /// Every world of `paths.len()` files whose claims come from `pool`, in every arrival order: no
    /// error, every file listed and well formed, the end state the same as in path order, and removing
    /// any one file the same as never having had it.
    fn check_every_world(paths: &[&str], pool: &[Ulid]) {
        let at = dt("2026-11-08T09:00:00-08:00");
        let n = paths.len();
        let note = |i: usize, claim: Ulid| parse_note(Path::new(paths[i]), &format!("---\nid: {claim}\n---\nnote {i}\n"), at).unwrap();
        let build = |claims: &[Ulid], order: &[usize]| {
            let mut ix = mem();
            for &i in order {
                ix.upsert(&note(i, claims[i]), "").unwrap();
            }
            ix
        };
        let all: Vec<usize> = (0..n).collect();
        let mut claims = vec![pool[0]; n];
        for world in 0..pool.len().pow(n as u32) {
            let mut w = world;
            for c in claims.iter_mut() {
                *c = pool[w % pool.len()];
                w /= pool.len();
            }
            let case = format!("{claims:?}");
            let want = build(&claims, &all).dump().unwrap();
            assert_eq!(want.len(), n, "{case}");
            for order in orders(n) {
                let ix = build(&claims, &order);
                assert_well_formed(&ix, &case);
                assert_eq!(ix.dump().unwrap(), want, "{case} {order:?}");
            }
            for gone in 0..n {
                let mut ix = build(&claims, &all);
                ix.remove(Path::new(paths[gone])).unwrap();
                let rest: Vec<usize> = all.iter().copied().filter(|&i| i != gone).collect();
                assert_eq!(ix.dump().unwrap(), build(&claims, &rest).dump().unwrap(), "{case} without {gone}");
            }
        }
    }

    #[test]
    fn every_small_world_indexes_the_same_in_any_order() {
        let d = |p: &str| crate::note::derived_id(Path::new(p));
        // Three files, each claiming one of their path ids or an id of their own: loops, chains, copies.
        check_every_world(&["a.md", "bb.md", "c.md"], &[d("a.md"), d("bb.md"), d("c.md"), Ulid::new()]);
        // Four files, so a claim can have a holder and two copies, the worse one never weighed.
        check_every_world(&["a.md", "bb.md", "c.md", "dddd.md"], &[d("a.md"), d("bb.md"), Ulid::new()]);
        // Names with same-id suffixes: `a 2 2.md` is a conflict copy of `a 2.md`, and only a duplicate of `a.md`.
        check_every_world(&["a.md", "a 2.md", "a 2 2.md"], &[d("a.md"), d("a 2.md"), Ulid::new()]);
    }

    #[test]
    fn a_damaged_index_file_does_not_open() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("i.db");
        let s = NoteStore::open(d.path()).unwrap();
        {
            let mut ix = Index::open(&p).unwrap();
            for i in 0..40 {
                s.create(&format!("note {i}"), &[], None, dt("2026-11-08T09:00:00-08:00")).unwrap();
            }
            ix.rebuild(&s).unwrap();
        }
        let mut b = fs::read(&p).unwrap();
        for x in &mut b[4096..] {
            *x = 0x55;
        }
        fs::write(&p, b).unwrap();
        assert!(Index::open(&p).is_err());
    }

    #[test]
    fn corrupt_errors_are_recognized() {
        use rusqlite::ffi;
        let e = |c| IndexError::Sqlite(rusqlite::Error::SqliteFailure(ffi::Error::new(c), None));
        assert!(e(ffi::SQLITE_CORRUPT).is_corrupt() && e(ffi::SQLITE_NOTADB).is_corrupt() && !e(ffi::SQLITE_BUSY).is_corrupt());
        assert!(IndexError::Corrupt("quick_check: x".into()).is_corrupt());
        assert!(!IndexError::Io(std::io::ErrorKind::NotFound.into()).is_corrupt());
    }

    #[test]
    fn a_second_connection_waits_for_the_lock() {
        let (d, _s, a) = setup();
        a.conn.execute_batch("BEGIN IMMEDIATE").unwrap();
        let p = d.path().join(crate::hidden::DIR).join("index.db"); // the file `setup` opened
        let t = std::thread::spawn(move || {
            let mut b = Index::open(&p).unwrap();
            let n = crate::note::parse_note(Path::new("x.md"), "x", dt("2026-11-08T09:00:00-08:00")).unwrap();
            b.upsert_pending(&n, "", 0)
        });
        std::thread::sleep(std::time::Duration::from_millis(300));
        a.conn.execute_batch("COMMIT").unwrap();
        assert!(t.join().unwrap().is_ok());
    }

    #[test]
    fn insert_writes_the_stamp() {
        let (d, s, mut ix) = setup();
        fs::write(d.path().join("a.md"), "plain").unwrap();
        reindex(&s, &mut ix, Path::new("a.md"));
        let st = s.read(Path::new("a.md")).unwrap().stamp;
        let row: (i64, i64, i64) = ix
            .conn
            .query_row("SELECT mtime_ns, ctime_ns, size FROM notes WHERE rel_path = 'a.md'", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap();
        assert_eq!(row, (st.mtime_ns, st.ctime_ns, st.size as i64));
        assert_eq!(st.size, 5);
    }

    /// Indexes a note at `rel`, a `/`-form path stored as an OS path (`\` between folders on Windows,
    /// as the store writes it), created `m` minutes after 09:00.
    fn put(ix: &mut Index, rel: &str, m: u32, body: &str) -> PathBuf {
        let rel = links::from_slash_path(rel);
        let text = format!("---\ncreated: 2026-11-08T09:{m:02}:00-08:00\n---\n{body}");
        ix.upsert(&parse_note(&rel, &text, dt("2026-11-08T12:00:00-08:00")).unwrap(), "").unwrap();
        rel
    }
    fn paths(notes: Vec<NoteSummary>) -> Vec<PathBuf> {
        notes.into_iter().map(|n| n.rel_path).collect()
    }
    /// How the note at `src` resolves its one link.
    fn resolve_only(ix: &Index, src: &Path) -> Resolved {
        let stored = ix.links_from(src).unwrap();
        assert_eq!(stored.len(), 1, "{stored:?}");
        ix.resolve_link(src, &stored[0]).unwrap()
    }

    #[test]
    fn a_path_link_resolves_to_the_file_at_that_path() {
        let mut ix = mem();
        let five = put(&mut ix, "2026/11/2026-11-05/0942-screenshot.md", 0, "five");
        put(&mut ix, "2026/11/2026-11-06/0942-screenshot.md", 1, "six");
        let log = put(&mut ix, "Daily/Log.md", 2, "log");
        let other_log = put(&mut ix, "Other/Log.md", 3, "other log");
        let c = put(&mut ix, "2026/11/2026-11-07/sub/c.md", 4, "c");
        put(&mut ix, "x/c.md", 5, "another c");
        // Each name below has two files, so only the path can pick one.
        let a = put(&mut ix, "2026/11/2026-11-07/a.md", 6, "[s](../2026-11-05/0942-screenshot.md)");
        assert_eq!(resolve_only(&ix, &a), Resolved::Note(five.clone()));
        // Obsidian also writes a Markdown destination from the root.
        let b = put(&mut ix, "2026/11/2026-11-07/b.md", 7, "[l](Daily/Log.md)");
        assert_eq!(resolve_only(&ix, &b), Resolved::Note(log.clone()));
        // A wikilink path is read from the root, then from the note's folder.
        let d = put(&mut ix, "2026/11/2026-11-07/d.md", 8, "[[Other/Log]]");
        assert_eq!(resolve_only(&ix, &d), Resolved::Note(other_log.clone()));
        let e = put(&mut ix, "2026/11/2026-11-07/e.md", 9, "[[sub/c]]");
        assert_eq!(resolve_only(&ix, &e), Resolved::Note(c.clone()));
        // Each link is a backlink of the note it resolves to, whichever try found it.
        for (target, src) in [(&five, &a), (&log, &b), (&other_log, &d), (&c, &e)] {
            assert_eq!(paths(ix.backlinks(target).unwrap()), from_ref(src), "{target:?}");
        }
        let all = [five, log, other_log, c];
        assert_eq!(ix.backlink_counts(&all).unwrap(), all.iter().map(|p| (p.clone(), 1)).collect());
    }

    /// The path the index doesn't list (a note deleted outside Nōtrino) keeps the links written with
    /// its path, and gains none by name: those lead to the note that has the name.
    #[test]
    fn a_path_the_index_does_not_list_has_only_its_path_links() {
        let mut ix = mem();
        let gone = PathBuf::from("gone.md");
        let elsewhere = put(&mut ix, "Elsewhere/gone.md", 0, "the one gone");
        let by_path = put(&mut ix, "y.md", 1, "[g](gone.md)");
        let by_name = put(&mut ix, "x.md", 2, "[[gone]]");
        assert_eq!(paths(ix.backlinks(&gone).unwrap()), from_ref(&by_path));
        assert_eq!(ix.backlink_counts(from_ref(&gone)).unwrap(), HashMap::from([(gone, 1)]));
        // Both resolve by the unique name, and are its backlinks.
        assert_eq!(resolve_only(&ix, &by_path), Resolved::Note(elsewhere.clone()));
        assert_eq!(paths(ix.backlinks(&elsewhere).unwrap()), [by_name, by_path]);
    }

    #[test]
    fn a_stale_path_falls_back_to_the_unique_file_name() {
        let mut ix = mem();
        let old = put(&mut ix, "2026/11/2026-11-05/0942-gc-windows.md", 0, "GC windows");
        let b = put(&mut ix, "2026/11/2026-11-07/1000-b.md", 1, "see [a](../2026-11-05/0942-gc-windows.md)");
        assert_eq!(resolve_only(&ix, &b), Resolved::Note(old.clone()));
        assert_eq!(paths(ix.backlinks(&old).unwrap()), from_ref(&b));
        // Moved in Finder to the next day's folder.
        ix.remove(&old).unwrap();
        let new = put(&mut ix, "2026/11/2026-11-06/0942-gc-windows.md", 0, "GC windows");
        assert_eq!(resolve_only(&ix, &b), Resolved::Note(new.clone()));
        assert_eq!(paths(ix.backlinks(&new).unwrap()), [b]);
        assert_eq!(ix.backlink_counts(from_ref(&new)).unwrap(), HashMap::from([(new, 1)]));
    }

    #[test]
    fn a_duplicate_file_name_is_ambiguous_and_never_guessed() {
        let mut ix = mem();
        let five = put(&mut ix, "2026/11/2026-11-05/0942-screenshot.md", 0, "five");
        let six = put(&mut ix, "2026/11/2026-11-06/0942-screenshot.md", 1, "six");
        let c = put(&mut ix, "2026/11/2026-11-07/1000-c.md", 2, "[[0942-screenshot]]");
        assert_eq!(resolve_only(&ix, &c), Resolved::Ambiguous(vec![five.clone(), six.clone()]));
        assert!(ix.backlinks(&five).unwrap().is_empty());
        assert!(ix.backlinks(&six).unwrap().is_empty());
        assert!(ix.backlink_counts(&[five.clone(), six.clone()]).unwrap().is_empty());
        let d = put(&mut ix, "2026/11/2026-11-07/1001-d.md", 3, "[s](../2026-11-05/0942-screenshot.md)");
        assert_eq!(resolve_only(&ix, &d), Resolved::Note(five.clone()));
        assert_eq!(paths(ix.backlinks(&five).unwrap()), [d]);
        assert!(ix.backlinks(&six).unwrap().is_empty());
        // Shortest path first: in chars (`éé` is two, in four bytes), then in bytes.
        let ee = put(&mut ix, "\u{e9}\u{e9}/0942-screenshot.md", 4, "ee");
        let zzz = put(&mut ix, "zzz/0942-screenshot.md", 5, "zzz");
        assert_eq!(resolve_only(&ix, &c), Resolved::Ambiguous(vec![ee, zzz, five, six]));
    }

    #[test]
    fn a_tie_goes_to_the_note_in_the_same_folder() {
        let mut ix = mem();
        put(&mut ix, "2026/11/2026-11-05/0942-screenshot.md", 0, "five");
        let six = put(&mut ix, "2026/11/2026-11-06/0942-screenshot.md", 1, "six");
        let c = put(&mut ix, "2026/11/2026-11-06/1000-c.md", 2, "[[0942-screenshot]]");
        assert_eq!(resolve_only(&ix, &c), Resolved::Note(six.clone()));
        // It resolves, but the name isn't unique, so it is no backlink.
        assert!(ix.backlinks(&six).unwrap().is_empty());
        // The root is a folder too.
        let idea = put(&mut ix, "Idea.md", 3, "idea");
        put(&mut ix, "Sub/idea.md", 4, "another idea");
        let r = put(&mut ix, "r.md", 5, "[[IDEA]]");
        assert_eq!(resolve_only(&ix, &r), Resolved::Note(idea));
        // Two in the folder is no tie broken.
        let x = put(&mut ix, "Sub/Idea.md", 6, "a third idea");
        let s = put(&mut ix, "Sub/s.md", 7, "[[idea]]");
        let all = match resolve_only(&ix, &s) {
            Resolved::Ambiguous(v) => v,
            other => panic!("{other:?}"),
        };
        assert_eq!(all.len(), 3);
        assert!(all.contains(&x));
    }

    #[test]
    fn a_name_matches_whatever_its_case_or_normalization() {
        let mut ix = mem();
        let cafe = put(&mut ix, "Daily/Cafe\u{301} Notes.md", 0, "x");
        let src = put(&mut ix, "2026/11/2026-11-07/a.md", 1, "[[CAF\u{c9} notes]]");
        assert_eq!(resolve_only(&ix, &src), Resolved::Note(cafe.clone()));
        assert_eq!(paths(ix.backlinks(&cafe).unwrap()), [src]);
    }

    #[test]
    fn an_unresolved_link_stays_unresolved_and_stored() {
        let mut ix = mem();
        let body = "[[nowhere]] [gone](gone.md) ![[Daily/Missing#Plan|m]]";
        let a = put(&mut ix, "2026/11/2026-11-07/a.md", 0, body);
        let stored = ix.links_from(&a).unwrap();
        assert_eq!(stored.len(), 3);
        assert_eq!(stored, links::extract(&a, body));
        for l in &stored {
            assert_eq!(ix.resolve_link(&a, l).unwrap(), Resolved::Unresolved, "{l:?}");
        }
        // A page address that no longer parses.
        let page = RawLink {
            kind: LinkKind::Page,
            target_path: Some("notrino://moon/x".into()),
            target_name: None,
            subpath: None,
            embed: false,
            text: "m".into(),
        };
        assert_eq!(ix.resolve_link(&a, &page).unwrap(), Resolved::Unresolved);
        assert!(ix.links_from(Path::new("nope.md")).unwrap().is_empty());
    }

    #[test]
    fn a_note_is_never_its_own_backlink_and_a_source_counts_once() {
        let mut ix = mem();
        let a = put(&mut ix, "2026/11/2026-11-05/0942-a.md", 0, "me: [[0942-a]] [me](0942-a.md)");
        let b = put(&mut ix, "2026/11/2026-11-06/1000-b.md", 1, "[[0942-a]] [a](../2026-11-05/0942-a.md) ![[0942-a]]");
        assert_eq!(paths(ix.backlinks(&a).unwrap()), from_ref(&b));
        assert!(ix.backlinks(&b).unwrap().is_empty());
        assert_eq!(ix.backlink_counts(&[a.clone(), b.clone()]).unwrap(), HashMap::from([(a.clone(), 1)]));
        // Newest first.
        let c = put(&mut ix, "c.md", 2, "[[0942-a]]");
        let older = put(&mut ix, "older.md", 0, "[a](2026/11/2026-11-05/0942-a.md)");
        assert_eq!(paths(ix.backlinks(&a).unwrap()), [c, b, older]);
        assert_eq!(ix.backlink_counts(from_ref(&a)).unwrap(), HashMap::from([(a, 3)]));
    }

    #[test]
    fn linked_here_lists_the_notes_that_link_to_the_page_address() {
        let mut ix = mem();
        let first = put(&mut ix, "a.md", 0, "[t](notrino://tag/Work)");
        let second = put(&mut ix, "b.md", 1, "[d](notrino://day/2026-11-05)");
        let work = PageUri::Tag("work".into());
        let day = PageUri::Day(chrono::NaiveDate::from_ymd_opt(2026, 11, 5).unwrap());
        assert_eq!(paths(ix.linked_here(&work).unwrap()), from_ref(&first));
        assert_eq!(paths(ix.linked_here(&day).unwrap()), from_ref(&second));
        assert_eq!(resolve_only(&ix, &first), Resolved::Page(work.clone()));
        // Pins are not links: a pinned note is listed only when its body links too.
        let pinned = |rel: &str, m: u32, body: &str| {
            let text = format!("---\ncreated: 2026-11-08T09:{m:02}:00-08:00\nnotrino_pins: [notrino://tag/work]\n---\n{body}");
            parse_note(Path::new(rel), &text, dt("2026-11-08T12:00:00-08:00")).unwrap()
        };
        ix.upsert(&pinned("p.md", 2, "pinned only"), "").unwrap();
        ix.upsert(&pinned("q.md", 3, "pinned and [w](notrino://tag/work)"), "").unwrap();
        // Each source once, newest first.
        let twice = put(&mut ix, "c.md", 4, "[a](notrino://tag/work) [b](notrino://tag/Work/)");
        assert_eq!(paths(ix.linked_here(&work).unwrap()), [twice, PathBuf::from("q.md"), first]);
    }

    #[test]
    fn notes_tagged_finds_the_key_and_under_it() {
        let mut ix = mem();
        let hobby = put(&mut ix, "hobby.md", 0, "a #hobby");
        let soup = put(&mut ix, "soup.md", 1, "b #hobby/soup");
        put(&mut ix, "hobbyx.md", 2, "c #hobbyx");
        let id = Ulid::new();
        for rel in ["n.md", "n 2.md"] {
            let text = format!("---\nid: {id}\ncreated: 2026-11-05T09:00:00-08:00\n---\nsame #hobby\n");
            ix.upsert(&parse_note(Path::new(rel), &text, dt("2026-11-18T12:00:00-08:00")).unwrap(), "").unwrap();
        }
        let got: Vec<PathBuf> = ix.notes_tagged("hobby").unwrap().into_iter().map(|n| n.rel_path).collect();
        // The note at `n.md` has the tag too; its copy `n 2.md` is left out.
        assert_eq!(got, [soup, hobby, PathBuf::from("n.md")]);
        assert!(ix.notes_tagged("none").unwrap().is_empty());
    }

    #[test]
    fn notes_for_tag_rename_adds_pinned_and_page_linked_notes() {
        let mut ix = mem();
        let tagged = put(&mut ix, "t.md", 0, "a #hobby");
        let pinned_text = "---\ncreated: 2026-11-08T09:01:00-08:00\nnotrino_pins: [notrino://tag/hobby]\n---\nno tag\n";
        ix.upsert(&parse_note(Path::new("p.md"), pinned_text, dt("2026-11-08T12:00:00-08:00")).unwrap(), "").unwrap();
        let linked = put(&mut ix, "l.md", 2, "see [p](notrino://tag/hobby/soup) and [q](notrino://tag/hobby/soup)");
        // Tagged, pinned and linked at once: still once.
        let all = "---\ncreated: 2026-11-08T09:03:00-08:00\nnotrino_pins: [notrino://tag/hobby]\n---\n#hobby [p](notrino://tag/hobby)\n";
        ix.upsert(&parse_note(Path::new("all.md"), all, dt("2026-11-08T12:00:00-08:00")).unwrap(), "").unwrap();
        put(&mut ix, "other.md", 4, "[p](notrino://tag/hobbyx) #hobbyx");
        let got: Vec<PathBuf> = ix.notes_for_tag_rename("hobby").unwrap().into_iter().map(|n| n.rel_path).collect();
        assert_eq!(got, [PathBuf::from("all.md"), linked, PathBuf::from("p.md"), tagged]);
    }

    #[test]
    fn pictures_linked_elsewhere_by_path_and_bare_name() {
        let mut ix = mem();
        put(&mut ix, "a.md", 0, "![[a.assets/x.png]] ![[y.png]]");
        put(&mut ix, "b.md", 1, "![[../a.assets/x.png]]");
        put(&mut ix, "c.md", 2, "![[y.png]]");
        let pics = |names: &[&str]| names.iter().map(PathBuf::from).collect::<Vec<_>>();
        let all = pics(&["a.assets/x.png", "a.assets/y.png", "a.assets/z.png"]);
        // `a.md`'s own links never count; `b.md` links `x` by its path, `c.md` `y` by its bare name.
        let root = tempfile::tempdir().unwrap();
        let kept = ix.pictures_linked_elsewhere(root.path(), Path::new("a.md"), &all).unwrap();
        assert_eq!(kept, pics(&["a.assets/x.png", "a.assets/y.png"]).into_iter().collect());
        // Seen from `b.md`, `a.md` links `x` too, and `c.md` still links `y`.
        let kept = ix.pictures_linked_elsewhere(root.path(), Path::new("c.md"), &all).unwrap();
        assert_eq!(kept, pics(&["a.assets/x.png", "a.assets/y.png"]).into_iter().collect());
        let kept = ix.pictures_linked_elsewhere(root.path(), Path::new("a.md"), &pics(&["a.assets/z.png"])).unwrap();
        assert!(kept.is_empty());
    }

    /// A note listed from its stand-in, `downloading`, as the scan makes it.
    fn put_stand_in(ix: &mut Index, rel: &str) {
        let meta = crate::dates::FileMeta::from(dt("2026-11-08T12:00:00-08:00"));
        ix.upsert(&crate::note::stand_in_note(Path::new(rel), meta), "").unwrap();
    }

    #[test]
    fn pictures_are_all_kept_while_another_note_is_downloading() {
        let mut ix = mem();
        let root = tempfile::tempdir().unwrap();
        put(&mut ix, "a.md", 0, "![[a.assets/x.png]]");
        put_stand_in(&mut ix, "b.md");
        let pics: Vec<PathBuf> = ["a.assets/x.png", "a.assets/y.png"].iter().map(PathBuf::from).collect();
        let kept = ix.pictures_linked_elsewhere(root.path(), Path::new("a.md"), &pics).unwrap();
        assert_eq!(kept, pics.iter().cloned().collect(), "its text can't be looked in");
        put(&mut ix, "b.md", 1, "no pictures");
        let kept = ix.pictures_linked_elsewhere(root.path(), Path::new("a.md"), &pics).unwrap();
        assert!(kept.is_empty(), "downloaded: looked in as usual");
    }

    #[test]
    fn a_downloading_note_being_deleted_does_not_keep_its_own_pictures() {
        let mut ix = mem();
        let root = tempfile::tempdir().unwrap();
        put_stand_in(&mut ix, "a.md");
        let pics = [PathBuf::from("a.assets/x.png")];
        assert!(ix.pictures_linked_elsewhere(root.path(), Path::new("a.md"), &pics).unwrap().is_empty());
    }

    #[test]
    fn pictures_linked_elsewhere_counts_markdown_images_as_the_app_resolves_them() {
        let mut ix = mem();
        let root = tempfile::tempdir().unwrap();
        let file = |rel: &str| {
            let p = root.path().join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, b"png").unwrap();
        };
        for f in ["a.assets/x.png", "a.assets/a b.png", "a.assets/lone.png", "trip.assets/screen-1.png", "f/trip.assets/screen-1.png"] {
            file(f);
        }
        // `a.md` owns its pictures and shows them; its own links never count.
        put(&mut ix, "a.md", 0, "![](a.assets/x.png)\n![](<a.assets/a b.png>)\n![](a.assets/lone.png)");
        // Another folder, a relative path, and the percent-encoded form.
        put(&mut ix, "d/b.md", 1, "![](../a.assets/x.png)\n![shot](../a.assets/a%20b.png)");
        // The same folder and file names as `trip.md`'s picture, but its own: not a link to it.
        put(&mut ix, "trip.md", 2, "![](trip.assets/screen-1.png)");
        put(&mut ix, "f/g.md", 3, "![](trip.assets/screen-1.png)");
        let pics: Vec<PathBuf> = ["a.assets/x.png", "a.assets/a b.png", "a.assets/lone.png"].iter().map(PathBuf::from).collect();
        let kept = ix.pictures_linked_elsewhere(root.path(), Path::new("a.md"), &pics).unwrap();
        assert_eq!(kept, pics[..2].iter().cloned().collect());
        let trip = [PathBuf::from("trip.assets/screen-1.png")];
        assert!(ix.pictures_linked_elsewhere(root.path(), Path::new("trip.md"), &trip).unwrap().is_empty());
        // `f/g.md` does show its own, and `trip.md` is another note to it.
        let own = [PathBuf::from("f/trip.assets/screen-1.png")];
        assert_eq!(ix.pictures_linked_elsewhere(root.path(), Path::new("f/g.md"), &own).unwrap().len(), 0);
        assert_eq!(ix.pictures_linked_elsewhere(root.path(), Path::new("trip.md"), &own).unwrap().len(), 1);
    }

    #[test]
    fn a_rename_outside_changes_answers_without_rewriting_rows() {
        let mut ix = mem();
        let old = put(&mut ix, "2026/11/2026-11-05/0942-gc.md", 0, "GC");
        let b = put(&mut ix, "2026/11/2026-11-07/1000-b.md", 1, "[gc](../2026-11-05/0942-gc.md) [[0942-gc]]");
        let row = |ix: &Index| {
            let rel = b.to_string_lossy().into_owned();
            ix.dump().unwrap().into_iter().find(|l| l.split('|').nth(1) == Some(rel.as_str())).unwrap()
        };
        let resolved = |ix: &Index| -> Vec<Resolved> {
            ix.links_from(&b).unwrap().iter().map(|l| ix.resolve_link(&b, l).unwrap()).collect()
        };
        let before = row(&ix);
        assert_eq!(resolved(&ix), [Resolved::Note(old.clone()), Resolved::Note(old.clone())]);
        ix.remove(&old).unwrap();
        assert_eq!(resolved(&ix), [Resolved::Unresolved, Resolved::Unresolved]);
        let new = put(&mut ix, "Archive/0942-gc.md", 0, "GC");
        assert_eq!(resolved(&ix), [Resolved::Note(new.clone()), Resolved::Note(new.clone())]);
        assert_eq!(paths(ix.backlinks(&new).unwrap()), from_ref(&b));
        assert_eq!(row(&ix), before);
    }

    /// R1: `notes.rel_path` holds OS paths and link targets the `/` form; every comparison goes
    /// through the `/` form, so a path stored with `\` matches on any platform.
    #[test]
    fn paths_stored_with_backslashes_match_link_targets() {
        let mut ix = mem();
        let at = dt("2026-11-08T12:00:00-08:00");
        let mut up = |rel: &str, m: u32, body: &str| {
            let text = format!("---\ncreated: 2026-11-08T09:{m:02}:00-08:00\n---\n{body}");
            ix.upsert(&parse_note(Path::new(rel), &text, at).unwrap(), "").unwrap();
            PathBuf::from(rel)
        };
        let a = up("2026\\11\\2026-11-05\\a.md", 0, "target");
        let b = up("2026\\11\\2026-11-07\\b.md", 1, "[a](../2026-11-05/a.md) [[2026/11/2026-11-05/a]]");
        let stored = ix.links_from(&b).unwrap();
        assert_eq!(stored[0].target_path.as_deref(), Some("2026/11/2026-11-05/a.md"));
        for l in &stored {
            assert_eq!(ix.resolve_link(&b, l).unwrap(), Resolved::Note(a.clone()), "{l:?}");
        }
        assert_eq!(paths(ix.backlinks(&a).unwrap()), from_ref(&b));
        assert!(ix.backlinks(&b).unwrap().is_empty());
        assert_eq!(ix.backlink_counts(&[a.clone(), b]).unwrap(), HashMap::from([(a, 1)]));
        // The `/` form of a stored path names the same note.
        assert_eq!(ix.links_from(Path::new("2026/11/2026-11-07/b.md")).unwrap(), stored);
    }

    /// The index keeps more statements prepared than rusqlite's default 16: the browse window's loader alone runs more
    /// than that, and one let go is parsed and planned again on its next run.
    #[test]
    fn the_index_keeps_its_statements_prepared() {
        let ix = mem();
        let run = |i: usize| {
            let mut st = ix.conn.prepare_cached(&format!("SELECT {i}")).unwrap();
            let n: i64 = st.query_row([], |r| r.get(0)).unwrap();
            assert_eq!(n, i as i64);
        };
        for i in 0..STATEMENTS / 2 {
            run(i);
        }
        let first = ix.conn.prepare_cached("SELECT 0").unwrap();
        assert_eq!(first.get_status(rusqlite::StatementStatus::Run), 1, "the statement prepared first, run once");
    }

    /// Each part of the backlink rule finds its rows through an index, whatever the number of notes:
    /// the only scan is of the paths it was handed, and no index is built for the query.
    #[test]
    fn the_backlink_rules_never_scan_a_table() {
        let ix = mem();
        for sql in [BACKLINKS_BY_PATH, BACKLINKS_BY_NAME, BACKLINKS_BY_SECOND_TRY] {
            let mut st = ix.conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
            let plan: Vec<String> = st.query_map(["[]"], |r| r.get(3)).unwrap().map(|r| r.unwrap()).collect();
            for step in &plan {
                assert!(!step.starts_with("SCAN") || step.contains("VIRTUAL TABLE"), "{step}: {plan:#?}");
                assert!(!step.contains("AUTOMATIC"), "{step}: {plan:#?}");
            }
        }
    }

    /// The counts every browse read runs whatever the page is, the All page's (`page_stats`, the total) and the Today
    /// digest's (`recent_days`), read `notes` only through `notes_day`, never its rows, so their cost follows the
    /// number of notes and not the size of their bodies.
    #[test]
    fn the_note_counts_read_only_the_day_index() {
        let ix = mem();
        for sql in [page_stats_sql(&PageQuery::All), RECENT_DAY_COUNTS.to_string()] {
            let mut st = ix.conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
            let nulls = std::iter::repeat_n(rusqlite::types::Value::Null, st.parameter_count());
            let plan: Vec<String> =
                st.query_map(rusqlite::params_from_iter(nulls), |r| r.get(3)).unwrap().map(|r| r.unwrap()).collect();
            assert!(plan.iter().any(|s| s.contains("notes USING COVERING INDEX notes_day")), "{sql}: {plan:#?}");
            assert!(!plan.iter().any(|s| s.starts_with("SCAN notes") && !s.contains("COVERING INDEX")), "{sql}: {plan:#?}");
        }
    }

    /// `backlink_counts` hands its paths to SQL as one JSON array.
    #[test]
    fn any_path_reaches_sql_as_written() {
        let ix = mem();
        let odd = ["a \"quoted\" name.md", "tab\there\u{1}.md", "caf\u{e9}/\u{1f600}.md", "back\\slash.md", ""];
        let mut st = ix.conn.prepare("SELECT value FROM json_each(?1)").unwrap();
        let back: Vec<String> =
            st.query_map([json_strings(odd.iter().copied())], |r| r.get(0)).unwrap().map(|r| r.unwrap()).collect();
        assert_eq!(back, odd);
    }

    fn ymd(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }
    /// Indexes a note at `rel` created at `at`, with the lines `fm` added to its front matter.
    fn note(ix: &mut Index, rel: &str, at: &str, fm: &str, body: &str) -> PathBuf {
        let text = format!("---\ncreated: {at}\n{fm}---\n{body}");
        ix.upsert(&parse_note(Path::new(rel), &text, dt("2026-11-18T12:00:00-08:00")).unwrap(), "").unwrap();
        PathBuf::from(rel)
    }
    fn rels(p: &[PageNote]) -> Vec<PathBuf> {
        p.iter().map(|n| n.note.rel_path.clone()).collect()
    }
    fn newest(ix: &Index, q: &PageQuery) -> Vec<PathBuf> {
        rels(&ix.page(q, &Seek::Newest, 100).unwrap())
    }
    fn tag(key: &str) -> PageQuery {
        PageQuery::Tag(key.into())
    }
    #[test]
    fn the_untagged_page_lists_notes_with_no_tag() {
        let mut ix = mem();
        let a = note(&mut ix, "a.md", "2026-11-05T09:00:00-08:00", "", "plain");
        let b = note(&mut ix, "b.md", "2026-11-06T09:00:00-08:00", "", "also plain");
        note(&mut ix, "t.md", "2026-11-07T09:00:00-08:00", "", "has #work");
        note(&mut ix, "f.md", "2026-11-07T09:01:00-08:00", "tags: [home]\n", "a front matter tag");
        put_stand_in(&mut ix, "cloud.md");
        // `u 2.md` is a conflict copy of `u.md`.
        let u = note(&mut ix, "u.md", "2026-11-04T09:00:00-08:00", "id: 01J00000000000000000000009\n", "twin");
        note(&mut ix, "u 2.md", "2026-11-04T09:00:00-08:00", "id: 01J00000000000000000000009\n", "twin");
        let q = PageQuery::Untagged;
        assert_eq!(newest(&ix, &q), [b.clone(), a.clone(), u.clone()]);
        assert_eq!(in_chunks(&ix, &q, 1), [b.clone(), a.clone(), u.clone()]);
        assert_eq!(ix.page_stats(&q).unwrap(), PageStats { count: 3, first: Some(ymd("2026-11-04")), last: Some(ymd("2026-11-06")) });
        assert_eq!(ix.heat(&q, ymd("2026-11-05"), ymd("2026-11-30")).unwrap(), [(ymd("2026-11-05"), 1), (ymd("2026-11-06"), 1)]);
        // A note that gains a tag leaves it; `is:untagged` finds the same notes.
        note(&mut ix, "a.md", "2026-11-05T09:00:00-08:00", "", "plain #now");
        assert_eq!(newest(&ix, &q), [b.clone(), u.clone()]);
        assert!(ix.page_note(&q, &a).unwrap().is_none());
        let found: Vec<PathBuf> = ix.search("is:untagged", 10).unwrap().into_iter().map(|h| h.note.rel_path).collect();
        assert_eq!(found, [b, u]);
    }
    /// The whole page, read in chunks of `n` from the newest on (`Seek::Before` the last of each).
    fn in_chunks(ix: &Index, q: &PageQuery, n: usize) -> Vec<PathBuf> {
        let (mut seen, mut seek) = (Vec::new(), Seek::Newest);
        loop {
            let chunk = ix.page(q, &seek, n).unwrap();
            let Some(last) = chunk.last() else { return seen };
            assert!(chunk.len() <= n);
            seek = Seek::Before(last.cursor());
            seen.extend(rels(&chunk));
        }
    }

    #[test]
    fn a_page_is_newest_first_and_pages_without_gaps_or_repeats() {
        let mut ix = mem();
        // `n1` is the newest. The day (capture-local) orders before the time (UTC): `n4`, on the 7th in
        // Tokyo, is older in UTC than `n5`, on the 6th in California. `n2` and `n3` share a time.
        for (rel, at, fm) in [
            ("n5.md", "2026-11-06T23:30:00-08:00", ""),
            ("n1.md", "2026-11-07T15:00:00-08:00", ""),
            ("n7.md", "2026-11-05T10:00:00-08:00", ""),
            ("n3.md", "2026-11-07T09:00:00-08:00", "id: 01J00000000000000000000001\n"),
            ("n6.md", "2026-11-06T08:00:00-08:00", ""),
            ("n2.md", "2026-11-07T09:00:00-08:00", "id: 01J00000000000000000000002\n"),
            ("n4.md", "2026-11-07T01:00:00+09:00", ""),
        ] {
            note(&mut ix, rel, at, fm, "x #work");
        }
        note(&mut ix, "other.md", "2026-11-07T12:00:00-08:00", "", "not tagged");
        let want: Vec<PathBuf> = (1..=7).map(|i| PathBuf::from(format!("n{i}.md"))).collect();
        let q = tag("work");
        let first = ix.page(&q, &Seek::Newest, 3).unwrap();
        assert_eq!(rels(&first), want[..3]);
        assert_eq!(in_chunks(&ix, &q, 3), want);
        let all = ix.page(&q, &Seek::Newest, 10).unwrap();
        assert_eq!((all[3].day, all[4].day), (ymd("2026-11-07"), ymd("2026-11-06")));
        assert!(all.iter().all(|n| n.kind == DayKind::Created));
        // The nearest newer ones, still newest first.
        assert_eq!(rels(&ix.page(&q, &Seek::After(all[3].cursor()), 2).unwrap()), want[1..3]);
        assert_eq!(rels(&ix.page(&q, &Seek::After(all[3].cursor()), 9).unwrap()), want[..3]);
        assert!(ix.page(&q, &Seek::After(all[0].cursor()), 9).unwrap().is_empty());
    }

    #[test]
    fn a_date_jump_starts_at_the_newest_note_on_or_before_the_day() {
        let mut ix = mem();
        let a = note(&mut ix, "a.md", "2026-11-05T08:00:00-08:00", "", "a");
        let b = note(&mut ix, "b.md", "2026-11-05T09:00:00-08:00", "", "b");
        let c = note(&mut ix, "c.md", "2026-11-07T09:00:00-08:00", "", "c");
        let from = |d: &str, n| rels(&ix.page(&PageQuery::All, &Seek::From(ymd(d)), n).unwrap());
        assert_eq!(from("2026-11-06", 10), [b.clone(), a]);
        assert_eq!(from("2026-11-07", 2), [c, b]);
        assert!(from("2026-11-04", 10).is_empty());
    }

    #[test]
    fn a_tag_page_includes_nested_tags_and_front_matter_tags() {
        let mut ix = mem();
        let a = note(&mut ix, "a.md", "2026-11-05T09:00:00-08:00", "", "plain #work");
        let b = note(&mut ix, "b.md", "2026-11-05T09:01:00-08:00", "", "nested #work/q3");
        let c = note(&mut ix, "c.md", "2026-11-06T09:02:00-08:00", "tags: work\n", "in the front matter only");
        // Two of the page's tags: listed and counted once.
        let d = note(&mut ix, "d.md", "2026-11-06T09:03:00-08:00", "", "both #Work and #work/q3");
        let e = note(&mut ix, "e.md", "2026-11-06T09:04:00-08:00", "", "not #workshop");
        let q = tag("work");
        let page = ix.page(&q, &Seek::Newest, 10).unwrap();
        assert_eq!(rels(&page), [d.clone(), c, b.clone(), a]);
        // `tags::tag_matches` is the rule.
        let on_page = |tags: &[String]| tags.iter().any(|t| crate::tags::tag_matches("work", &t.to_lowercase()));
        assert!(page.iter().all(|n| on_page(&n.note.tags)));
        assert!(!on_page(&ix.page_notes(from_ref(&e)).unwrap()[0].note.tags));
        let range = (Some(ymd("2026-11-05")), Some(ymd("2026-11-06")));
        assert_eq!(ix.page_stats(&q).unwrap(), PageStats { count: 4, first: range.0, last: range.1 });
        assert_eq!(ix.heat(&q, ymd("2026-11-01"), ymd("2026-11-30")).unwrap(), [(ymd("2026-11-05"), 2), (ymd("2026-11-06"), 2)]);
        assert_eq!(in_chunks(&ix, &q, 1).len(), 4);
        // A nested tag's page has only its own notes; a key is matched in any case.
        assert_eq!(newest(&ix, &tag("work/q3")), [d.clone(), b.clone()]);
        assert_eq!(newest(&ix, &tag("Work/Q3")), [d, b]);
        assert!(newest(&ix, &tag("wor")).is_empty());
    }

    #[test]
    fn an_app_page_is_keyed_by_app_key() {
        let mut ix = mem();
        let code = AppContext { app: "Code".into(), bundle: Some("com.microsoft.VSCode".into()), window: Some("lib.rs — note_app".into()) };
        let editor = AppContext { app: "My Editor".into(), bundle: None, window: None };
        let mut with = |rel: &str, m: u32, ctx: Option<AppContext>| {
            let text = format!("---\ncreated: 2026-11-08T09:{m:02}:00-08:00\n---\n{rel}");
            let mut n = parse_note(Path::new(rel), &text, dt("2026-11-08T12:00:00-08:00")).unwrap();
            n.app_context = ctx;
            ix.upsert(&n, "").unwrap();
            PathBuf::from(rel)
        };
        // Two display names, one bundle id.
        let a = with("a.md", 0, Some(AppContext { app: "Visual Studio Code".into(), ..code.clone() }));
        let b = with("b.md", 1, Some(code.clone()));
        let c = with("c.md", 2, Some(editor.clone()));
        let d = with("d.md", 3, None);
        let page = |key: String| ix.page(&PageQuery::App(key), &Seek::Newest, 10).unwrap();
        let vs = page(pages::app_key(&code));
        assert_eq!(rels(&vs), [b, a]);
        assert_eq!(vs.iter().map(|n| n.app.as_deref()).collect::<Vec<_>>(), [Some("Code"), Some("Visual Studio Code")]);
        assert_eq!((vs[0].bundle.as_deref(), vs[0].window.as_deref()), (Some("com.microsoft.VSCode"), Some("lib.rs — note_app")));
        assert_eq!(pages::app_key(&editor), "app:my editor");
        assert_eq!(rels(&page(pages::app_key(&editor))), [c]);
        // A note with no app is on no App page.
        let apps = ix.apps().unwrap();
        assert_eq!(apps.len(), 2);
        for app in apps {
            assert!(!rels(&page(app.key)).contains(&d));
        }
        assert!(newest(&ix, &PageQuery::All).contains(&d));
        assert_eq!(ix.page_stats(&PageQuery::App(pages::app_key(&code))).unwrap().count, 2);
    }

    #[test]
    fn a_day_page_lists_created_then_appended_notes() {
        let mut ix = mem();
        let d5 = ymd("2026-11-05");
        // `a` is created on the 5th (in Tokyo); `b` and `c` are appended to on the 5th. `c` was created
        // on the 4th in Samoa, later than `a` in UTC: created notes still come first.
        let a = note(&mut ix, "a.md", "2026-11-05T01:00:00+09:00", "", "a");
        let b = note(&mut ix, "b.md", "2026-11-03T09:00:00-08:00", "", "b\n\n*+ 2026-11-05 10:15*\nmore");
        let c = note(&mut ix, "c.md", "2026-11-04T23:00:00-12:00", "", "c\n\n*+ 2026-11-05 09:00*\nmore");
        let q = PageQuery::Day(d5);
        let p = ix.page(&q, &Seek::Newest, 10).unwrap();
        assert_eq!(rels(&p), [a.clone(), c.clone(), b.clone()]);
        let kinds: Vec<(DayKind, NaiveDate)> = p.iter().map(|n| (n.kind, n.day)).collect();
        assert_eq!(kinds, [(DayKind::Created, d5), (DayKind::Appended, d5), (DayKind::Appended, d5)]);
        assert_eq!(p[1].cursor().kind, DayKind::Appended);
        // Chunk edges keep that order, both ways.
        assert_eq!(in_chunks(&ix, &q, 1), [a.clone(), c.clone(), b.clone()]);
        assert_eq!(rels(&ix.page(&q, &Seek::After(p[2].cursor()), 1).unwrap()), from_ref(&c));
        assert_eq!(rels(&ix.page(&q, &Seek::After(p[1].cursor()), 5).unwrap()), from_ref(&a));
        // On its own day, `b` is created.
        let own = ix.page(&PageQuery::Day(ymd("2026-11-03")), &Seek::Newest, 10).unwrap();
        assert_eq!((rels(&own), own[0].kind, own[0].day), (vec![b], DayKind::Created, ymd("2026-11-03")));
    }

    #[test]
    fn today_never_lists_a_future_note() {
        let mut ix = mem();
        let today = ymd("2026-11-18");
        let t = note(&mut ix, "t.md", "2026-11-18T09:00:00-08:00", "", "today");
        note(&mut ix, "y.md", "2026-11-17T09:00:00-08:00", "", "yesterday");
        let f = note(&mut ix, "f.md", "2062-01-01T09:00:00-08:00", "", "a typo in the year");
        assert_eq!(newest(&ix, &PageQuery::Day(today)), [t]);
        assert_eq!(newest(&ix, &PageQuery::Day(ymd("2062-01-01"))), [f]);
        let digest: Vec<NaiveDate> = ix.recent_days(today, 10, 3).unwrap().into_iter().map(|d| d.day).collect();
        assert_eq!(digest, [ymd("2026-11-17")]);
    }

    #[test]
    fn heat_counts_note_days_for_all_and_page_notes_for_a_tag() {
        let mut ix = mem();
        let (d3, d4, d5) = (ymd("2026-11-03"), ymd("2026-11-04"), ymd("2026-11-05"));
        note(&mut ix, "a.md", "2026-11-05T09:00:00-08:00", "", "a");
        note(&mut ix, "b.md", "2026-11-03T09:00:00-08:00", "", "b #work\n\n*+ 2026-11-05 10:15*\nmore");
        let month = |q: &PageQuery| ix.heat(q, ymd("2026-11-01"), ymd("2026-11-30")).unwrap();
        assert_eq!(month(&PageQuery::All), [(d3, 1), (d5, 2)]);
        assert_eq!(month(&PageQuery::Day(d3)), month(&PageQuery::All));
        assert_eq!(month(&tag("work")), [(d3, 1)]);
        assert!(month(&PageQuery::App("com.x".into())).is_empty());
        // The bounds are inclusive.
        assert_eq!(ix.heat(&PageQuery::All, d5, d5).unwrap(), [(d5, 2)]);
        assert_eq!(ix.heat(&PageQuery::All, d3, d4).unwrap(), [(d3, 1)]);
        assert!(ix.heat(&PageQuery::All, d4, d4).unwrap().is_empty());
    }

    #[test]
    fn recent_days_skips_empty_days_and_caps_the_lines() {
        let mut ix = mem();
        let today = ymd("2026-11-18");
        for (rel, at, body) in [
            ("t.md", "2026-11-18T09:00:00-08:00", "today"),
            ("s1.md", "2026-11-17T09:00:00-08:00", "s1"),
            ("s2.md", "2026-11-17T10:00:00-08:00", "s2"),
            ("s3.md", "2026-11-17T11:00:00-08:00", "s3"),
            ("f1.md", "2026-11-15T09:00:00-08:00", "f1"),
            ("f2.md", "2026-11-15T10:00:00-08:00", "f2"),
            ("w1.md", "2026-11-12T09:00:00-08:00", "w1"),
            ("w2.md", "2026-11-12T10:00:00-08:00", "w2"),
            ("w3.md", "2026-11-12T11:00:00-08:00", "w3"),
            // The newest note of the 12th is a picture only: no first line.
            ("w4.md", "2026-11-12T12:00:00-08:00", "![shot](w4.assets/screen-1.png)"),
            // Appended to on the 16th, which has no created note.
            ("x.md", "2026-11-10T09:00:00-08:00", "x\n\n*+ 2026-11-16 10:00*\nmore"),
        ] {
            note(&mut ix, rel, at, "", body);
        }
        let digest = |day: &str, count, lines: &[&str]| DayDigest {
            day: ymd(day),
            count,
            first_lines: lines.iter().map(|l| l.to_string()).collect(),
        };
        let fifteenth = digest("2026-11-15", 2, &["f2", "f1"]);
        assert_eq!(
            ix.recent_days(today, 3, 2).unwrap(),
            [digest("2026-11-17", 3, &["s3", "s2"]), fifteenth.clone(), digest("2026-11-12", 4, &["w3", "w2"])]
        );
        assert_eq!(ix.recent_days(today, 9, 2).unwrap().last(), Some(&digest("2026-11-10", 1, &["x"])));
        assert_eq!(ix.recent_days(ymd("2026-11-17"), 1, 5).unwrap(), [fifteenth]);
    }

    #[test]
    fn page_stats_give_the_count_and_the_range() {
        let mut ix = mem();
        assert_eq!(ix.page_stats(&PageQuery::All).unwrap(), PageStats::default());
        let (d3, d5, d9) = (ymd("2026-11-03"), ymd("2026-11-05"), ymd("2026-11-09"));
        note(&mut ix, "a.md", "2026-11-05T09:00:00-08:00", "", "a #work");
        note(&mut ix, "b.md", "2026-11-03T09:00:00-08:00", "", "b\n\n*+ 2026-11-05 10:15*\nmore");
        note(&mut ix, "c.md", "2026-11-09T09:00:00-08:00", "", "c #work/q3");
        let stats = |count, first, last| PageStats { count, first: Some(first), last: Some(last) };
        assert_eq!(ix.page_stats(&PageQuery::All).unwrap(), stats(3, d3, d9));
        assert_eq!(ix.page_stats(&tag("work")).unwrap(), stats(2, d5, d9));
        assert_eq!(ix.page_stats(&PageQuery::Day(d5)).unwrap(), stats(2, d5, d5));
        assert_eq!(ix.page_stats(&PageQuery::Day(ymd("2026-11-04"))).unwrap(), PageStats::default());
        assert_eq!(ix.page_stats(&PageQuery::App("com.x".into())).unwrap(), PageStats::default());
    }

    #[test]
    fn a_page_note_carries_its_body_ocr_line_backlinks_and_pins() {
        let mut ix = mem();
        let fm = "notrino_pins: [notrino://tag/work, notrino://day/2026-11-05]\n";
        let text = format!("---\ncreated: 2026-11-05T09:00:00-08:00\n{fm}---\nhello\nworld #work\n");
        let mut n = parse_note(Path::new("target.md"), &text, dt("2026-11-18T12:00:00-08:00")).unwrap();
        n.app_context = Some(AppContext { app: "Code".into(), bundle: Some("com.microsoft.VSCode".into()), window: Some("lib.rs".into()) });
        let long = "y".repeat(130);
        ix.upsert(&n, &format!("\n  \n  {long}  \nsecond line")).unwrap();
        let x = note(&mut ix, "x.md", "2026-11-06T09:00:00-08:00", "", "see [[target]]");
        note(&mut ix, "y.md", "2026-11-07T09:00:00-08:00", "", "and [t](target.md)");
        let p = ix.page(&tag("work"), &Seek::Newest, 10).unwrap();
        assert_eq!(rels(&p), [PathBuf::from("target.md")]);
        let t = &p[0];
        assert_eq!(t.body, n.body);
        assert_eq!(t.ocr_first, "y".repeat(120));
        assert_eq!(t.backlinks, 2);
        assert_eq!(t.pins, ["notrino://tag/work", "notrino://day/2026-11-05"]);
        assert_eq!((t.app.as_deref(), t.bundle.as_deref(), t.window.as_deref()), (Some("Code"), Some("com.microsoft.VSCode"), Some("lib.rs")));
        assert_eq!((t.note.tags.as_slice(), t.day, t.kind), (["work".to_string()].as_slice(), ymd("2026-11-05"), DayKind::Created));
        assert_eq!(t.note.first_line, "hello");
        // No OCR text, no app, no pins and no links to it.
        let o = &ix.page_notes(from_ref(&x)).unwrap()[0];
        assert_eq!((o.ocr_first.as_str(), o.backlinks, o.pins.len(), o.app.as_deref()), ("", 0, 0, None));
    }

    #[test]
    fn pinned_notes_come_oldest_first() {
        let mut ix = mem();
        let work = "notrino_pins: [notrino://tag/Work]\n";
        let (id1, id2) = ("01J00000000000000000000001", "01J00000000000000000000002");
        note(&mut ix, "late.md", "2026-11-09T09:00:00-08:00", work, "late");
        note(&mut ix, "b.md", "2026-11-05T09:00:00-08:00", &format!("id: {id2}\n{work}"), "same time, greater id");
        note(&mut ix, "a.md", "2026-11-05T09:00:00-08:00", &format!("id: {id1}\n{work}"), "same time, lesser id");
        // In UTC this one is the oldest: its offset is ahead of the others'.
        note(&mut ix, "east.md", "2026-11-05T09:00:00+09:00", "notrino_pins: notrino://tag/work\n", "earliest");
        note(&mut ix, "other.md", "2026-11-01T09:00:00-08:00", "notrino_pins: [notrino://tag/play]\n", "another page");
        note(&mut ix, "linked.md", "2026-11-01T09:00:00-08:00", "", "a link is no pin: [w](notrino://tag/work)");
        // A copy is pinned like its holder.
        note(&mut ix, "n 2.md", "2026-11-07T09:00:00-08:00", &format!("id: {id1}\n{work}"), "a copy of a.md");
        let want: Vec<PathBuf> = ["east.md", "a.md", "b.md", "n 2.md", "late.md"].map(PathBuf::from).into();
        assert_eq!(ix.pinned(&PageUri::Tag("work".into())).unwrap(), want);
        assert_eq!(ix.pinned(&PageUri::Tag("play".into())).unwrap(), [PathBuf::from("other.md")]);
        assert!(ix.pinned(&PageUri::Tag("none".into())).unwrap().is_empty());
    }

    /// One note as a page lists it: its day and kind are the page's (a Day page lists an appended note under that day,
    /// appended); a note the page doesn't list, or the index doesn't have, is none.
    #[test]
    fn page_note_reads_one_note_as_its_page_lists_it() {
        let mut ix = mem();
        let d5 = ymd("2026-11-05");
        let a = note(&mut ix, "a.md", "2026-11-05T09:00:00-08:00", "", "a #work");
        let b = note(&mut ix, "b.md", "2026-11-03T09:00:00-08:00", "", "b\n\n*+ 2026-11-05 10:15*\nmore");
        let day = PageQuery::Day(d5);
        let got = ix.page_note(&day, &b).unwrap().expect("b is appended to on the 5th");
        assert_eq!((&got.note.rel_path, got.day, got.kind), (&b, d5, DayKind::Appended));
        assert_eq!(got.body, "b\n\n*+ 2026-11-05 10:15*\nmore", "the whole body: the loader cuts its section");
        let got = ix.page_note(&day, &a).unwrap().expect("a is created on the 5th");
        assert_eq!((got.day, got.kind, got.note.tags.clone()), (d5, DayKind::Created, vec!["work".to_string()]));
        assert_eq!(ix.page_note(&tag("work"), &a).unwrap().map(|n| n.note.rel_path), Some(a.clone()));
        assert!(ix.page_note(&tag("work"), &b).unwrap().is_none(), "not on the tag's page");
        assert!(ix.page_note(&PageQuery::Day(ymd("2026-11-04")), &a).unwrap().is_none());
        let all = ix.page_note(&PageQuery::All, &b).unwrap().expect("every note is on All");
        assert_eq!((all.day, all.kind), (ymd("2026-11-03"), DayKind::Created));
        assert!(ix.page_note(&day, Path::new("gone.md")).unwrap().is_none());
    }

    #[test]
    fn page_notes_keep_the_order_given_and_skip_unknown_paths() {
        let mut ix = mem();
        let a = note(&mut ix, "a.md", "2026-11-05T09:00:00-08:00", "", "a");
        let b = note(&mut ix, "b.md", "2026-11-03T09:00:00-08:00", "", "b\n\n*+ 2026-11-05 10:15*\nmore");
        let p = ix.page_notes(&[b.clone(), PathBuf::from("gone.md"), a.clone()]).unwrap();
        assert_eq!(rels(&p), [b, a]);
        let kinds: Vec<(DayKind, NaiveDate)> = p.iter().map(|n| (n.kind, n.day)).collect();
        assert_eq!(kinds, [(DayKind::Created, ymd("2026-11-03")), (DayKind::Created, ymd("2026-11-05"))]);
        assert!(ix.page_notes(&[]).unwrap().is_empty());
    }

    #[test]
    fn a_result_reads_its_tags_in_one_query() {
        let mut ix = mem();
        for i in 0..150u32 {
            let tags = ["#b/c #A", "#Zed", ""][i as usize % 3];
            let at = format!("2026-11-{:02}T09:{:02}:00-08:00", 1 + i / 60, i % 60);
            note(&mut ix, &format!("n{i:03}.md"), &at, "", &format!("n{i} {tags} [[n000]] [p](notrino://tag/a)"));
        }
        // What `summary` read per row before.
        let per_row = |ix: &Index, id: Ulid| -> Vec<String> {
            let mut st = ix.conn.prepare("SELECT display FROM note_tags WHERE id = ?1 ORDER BY key").unwrap();
            st.query_map([id.to_string()], |r| r.get(0)).unwrap().map(|r| r.unwrap()).collect()
        };
        let check = |what: &str, run: &dyn Fn(&Index) -> Vec<NoteSummary>| {
            let before = ix.tag_reads.get();
            let notes = run(&ix);
            assert_eq!(ix.tag_reads.get() - before, 1, "{what}");
            assert!(notes.len() > 1, "{what}");
            for n in &notes {
                assert_eq!(n.tags, per_row(&ix, n.id), "{what}");
            }
            notes.len()
        };
        let summaries = |p: Vec<PageNote>| p.into_iter().map(|n| n.note).collect::<Vec<_>>();
        assert_eq!(check("page", &|ix| summaries(ix.page(&PageQuery::All, &Seek::Newest, 150).unwrap())), 150);
        assert_eq!(check("recent", &|ix| ix.recent(None, 150).unwrap()), 150);
        check("search", &|ix| ix.search("#a", 150).unwrap().into_iter().map(|h| h.note).collect());
        check("page_notes", &|ix| summaries(ix.page_notes(&[PathBuf::from("n001.md"), PathBuf::from("n000.md")]).unwrap()));
        check("backlinks", &|ix| ix.backlinks(Path::new("n000.md")).unwrap());
        check("linked_here", &|ix| ix.linked_here(&PageUri::Tag("a".into())).unwrap());
        // By key, as before: `n149` has none, `n148` `#Zed`, `n147` `#b/c #A`.
        let tags: Vec<Vec<String>> = ix.recent(None, 3).unwrap().into_iter().map(|n| n.tags).collect();
        assert_eq!(tags, [vec![], vec!["Zed".to_string()], vec!["A".to_string(), "b/c".to_string()]]);
    }

    /// A chunk of a long All, Day or Tag page walks its days in order through an index from where the
    /// seek starts, and stops at the limit: the page is never scanned or sorted whole, only within a day.
    /// (An App page sorts its app's notes: `page_sql`.)
    #[test]
    fn a_page_chunk_never_sorts_the_whole_page() {
        let ix = mem();
        for q in [PageQuery::All, tag("work"), PageQuery::Day(ymd("2026-11-05"))] {
            for newer in [false, true] {
                let sql = page_sql(page_rows(&q), newer);
                let mut st = ix.conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
                let nulls = std::iter::repeat(rusqlite::types::Value::Null).take(11);
                let plan: Vec<String> =
                    st.query_map(rusqlite::params_from_iter(nulls), |r| r.get(3)).unwrap().map(|r| r.unwrap()).collect();
                // The chunk's steps come before its rows are read (`SCAN p`).
                let chunk = &plan[..plan.iter().position(|s| s == "SCAN p").expect("a chunk")];
                for step in chunk {
                    assert!(!step.starts_with("SCAN"), "{q:?} {newer}: {step}: {plan:#?}");
                    assert!(!step.contains("B-TREE FOR ORDER BY"), "{q:?} {newer}: {step}: {plan:#?}");
                }
            }
        }
    }

    fn keys(ix: &Index) -> Vec<String> {
        let mut st = ix.conn.prepare("SELECT proj_key FROM notes ORDER BY rel_path").unwrap();
        st.query_map([], |r| r.get(0)).unwrap().map(|r| r.unwrap()).collect()
    }
    fn two_project_notes(s: &NoteStore, ix: &mut Index) {
        let ctx = |w: &str| AppContext { app: "Code".into(), bundle: Some("com.microsoft.VSCode".into()), window: Some(w.into()) };
        for (body, w, at) in [("one", "lib.rs — note_app", "2026-11-08T09:00:00-08:00"), ("two", "main.rs — dotfiles", "2026-11-08T09:01:00-08:00")] {
            let r = s.create(body, &[], Some(&ctx(w)), dt(at)).unwrap();
            reindex(s, ix, &r.rel_path);
        }
    }
    const BOTH: [&str; 2] = ["\u{1f}lib.rs\u{1f}note_app\u{1f}", "\u{1f}main.rs\u{1f}dotfiles\u{1f}"];

    #[test]
    fn inserts_store_the_project_key() {
        let (_d, s, mut ix) = setup_mem();
        two_project_notes(&s, &mut ix);
        let mut got = keys(&ix);
        got.sort();
        let mut want: Vec<String> = BOTH.iter().map(|s| s.to_string()).collect();
        want.sort();
        assert_eq!(got, want);
    }

    #[test]
    fn a_parser_change_reparses_from_the_window_column_without_files() {
        let (d, s, mut ix) = setup();
        two_project_notes(&s, &mut ix);
        let want = keys(&ix);
        assert!(want.iter().all(|k| !k.is_empty()));
        ix.conn.execute_batch("UPDATE notes SET proj_key = ''; INSERT OR REPLACE INTO meta(key, value) VALUES ('proj_parser', '0')").unwrap();
        drop(ix);
        for e in walk_md(d.path()) {
            fs::remove_file(e).unwrap();
        }
        let ix = Index::open(&d.path().join(crate::hidden::DIR).join("index.db")).unwrap();
        assert_eq!(keys(&ix), want);
        let v: String = ix.conn.query_row("SELECT value FROM meta WHERE key = 'proj_parser'", [], |r| r.get(0)).unwrap();
        assert_eq!(v, "1");
    }

    fn walk_md(dir: &Path) -> Vec<PathBuf> {
        let mut out = vec![];
        for e in fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                out.extend(walk_md(&p));
            } else if p.extension().is_some_and(|x| x == "md") {
                out.push(p);
            }
        }
        out
    }

    #[test]
    fn an_index_from_plan_one_gets_its_keys_at_the_next_open() {
        let (d, s, mut ix) = setup();
        two_project_notes(&s, &mut ix);
        ix.conn.execute_batch("UPDATE notes SET proj_key = ''; DELETE FROM meta WHERE key = 'proj_parser'").unwrap();
        drop(ix);
        let ix = Index::open(&d.path().join(crate::hidden::DIR).join("index.db")).unwrap();
        let mut got = keys(&ix);
        got.sort();
        assert_eq!(got, BOTH);
    }

    /// An app's name and bundle id.
    type App = (&'static str, &'static str);
    const CODE: App = ("Code", "com.microsoft.VSCode");
    const TERMINAL: App = ("Terminal", "com.apple.Terminal");
    const OWN: App = ("Nōtrino", projects::OWN_BUNDLE);

    /// Indexes a note at `rel` created at `at`, captured from `window` in `app`.
    fn titled(ix: &mut Index, rel: &str, at: &str, app: App, window: &str, body: &str) -> PathBuf {
        let text = format!("---\ncreated: {at}\n---\n{body}");
        let mut n = parse_note(Path::new(rel), &text, dt("2026-11-18T12:00:00-08:00")).unwrap();
        n.app_context = Some(AppContext { app: app.0.into(), bundle: Some(app.1.into()), window: Some(window.into()) });
        ix.upsert(&n, "").unwrap();
        PathBuf::from(rel)
    }
    /// `n` notes `<prefix><i>.md` captured from `window` in `app`, the `i`th on November `days[i % days.len()]`
    /// with the tags `tags[i]` (none past its end).
    fn titled_run(ix: &mut Index, prefix: &str, n: usize, days: &[u32], app: App, window: &str, tags: &[&str]) {
        for i in 0..n {
            let at = format!("2026-11-{:02}T09:{i:02}:00-08:00", days[i % days.len()]);
            titled(ix, &format!("{prefix}{i}.md"), &at, app, window, &format!("x {}", tags.get(i).unwrap_or(&"")));
        }
    }
    fn candidates(ix: &Index) -> Vec<Candidate> {
        ix.project_candidates(&[], &[]).unwrap()
    }
    /// The names suggested with the rules' matches `confirmed` and the names `dismissed`.
    fn suggested(ix: &Index, confirmed: &[&str], dismissed: &[&str]) -> Vec<String> {
        let strings = |v: &[&str]| v.iter().map(|k| k.to_string()).collect::<Vec<String>>();
        ix.project_candidates(&strings(confirmed), &strings(dismissed)).unwrap().into_iter().map(|c| c.name).collect()
    }
    fn names(c: &[Candidate]) -> Vec<&str> {
        c.iter().map(|c| c.name.as_str()).collect()
    }
    fn project(slug: &str, matches: &str, bundles: &[&str], tag: Option<&str>) -> PageQuery {
        PageQuery::Project(ProjectRule {
            slug: slug.into(),
            name: matches.into(),
            matches: matches.into(),
            bundles: bundles.iter().map(|b| b.to_string()).collect(),
            tag: tag.map(Into::into),
        })
    }

    #[test]
    fn five_notes_on_two_days_make_a_candidate() {
        let mut ix = mem();
        titled_run(&mut ix, "a", 4, &[5, 6], CODE, "lib.rs — note_app", &[]);
        assert!(candidates(&ix).is_empty());
        let mut one_day = mem();
        titled_run(&mut one_day, "a", 5, &[5], CODE, "note_app", &[]);
        assert!(candidates(&one_day).is_empty());
        titled(&mut ix, "a4.md", "2026-11-06T10:00:00-08:00", CODE, "note_app", "x");
        let want = Candidate { name: "note_app".into(), bundles: vec![CODE.1.into()], notes: 5, days: 2, tag: None };
        assert_eq!(candidates(&ix), [want]);
    }

    #[test]
    fn bundles_merge_under_one_name() {
        let mut ix = mem();
        titled_run(&mut ix, "c", 3, &[5, 6], CODE, "x.rs — note_app", &[]);
        titled_run(&mut ix, "t", 2, &[7], TERMINAL, "~/code/note_app — zsh — 80×24", &[]);
        let c = candidates(&ix);
        assert_eq!(names(&c), ["note_app"]);
        assert_eq!((c[0].notes, c[0].days), (5, 3));
        assert_eq!(c[0].bundles, [TERMINAL.1, CODE.1]);
    }

    #[test]
    fn a_file_name_that_repeats_inside_a_project_is_not_a_candidate() {
        let mut ix = mem();
        titled_run(&mut ix, "l", 6, &[5, 6], CODE, "lib.rs — note_app", &[]);
        titled_run(&mut ix, "m", 3, &[7], CODE, "main.rs — note_app", &[]);
        let c = candidates(&ix);
        assert_eq!((names(&c), c[0].notes), (vec!["note_app"], 9));
        // Beside it in less than `CO_SHARE` of its notes (6 of 8), it is a name of its own.
        titled_run(&mut ix, "s", 2, &[8], CODE, "lib.rs — scratch", &[]);
        assert_eq!(names(&candidates(&ix)), ["note_app", "lib.rs"]);
    }

    #[test]
    fn known_names_are_never_candidates() {
        let mut ix = mem();
        titled_run(&mut ix, "l", 6, &[5, 6], CODE, "lib.rs — note_app", &[]);
        titled_run(&mut ix, "m", 3, &[7], CODE, "main.rs — note_app", &[]);
        titled_run(&mut ix, "d", 5, &[5, 6], TERMINAL, "~/dotfiles", &[]);
        titled_run(&mut ix, "c", 5, &[5, 6], TERMINAL, "~/Caf\u{e9}", &[]);
        // Most notes first, then by name.
        assert_eq!(suggested(&ix, &[], &[]), ["note_app", "caf\u{e9}", "dotfiles"]);
        // Compared after `name_key`. The file name always beside a confirmed name stays hidden.
        assert_eq!(suggested(&ix, &["Note_App"], &[]), ["caf\u{e9}", "dotfiles"]);
        assert_eq!(suggested(&ix, &["note_app"], &[]), ["caf\u{e9}", "dotfiles"]);
        assert_eq!(suggested(&ix, &[], &["Cafe\u{301}", "dotfiles"]), ["note_app"]);
        // A dismissed name shadows nothing: the name always beside it is a name of its own (window chrome dismissed
        // leaves the project it hid).
        assert_eq!(suggested(&ix, &[], &["Note_App"]), ["lib.rs", "caf\u{e9}", "dotfiles"]);
        // Confirmed again after a removal dismissed it, it is a project: it shadows.
        assert_eq!(suggested(&ix, &["note_app"], &["note_app"]), ["caf\u{e9}", "dotfiles"]);
    }

    /// A name beside a confirmed one in at least `CO_SHARE` of its notes is a file in that project even when the two
    /// have as many notes; beside a dismissed name, or one not confirmed, it is a name of its own.
    #[test]
    fn a_name_as_frequent_as_the_confirmed_one_beside_it_is_not_a_candidate() {
        let mut ix = mem();
        titled_run(&mut ix, "m", 5, &[5, 6], CODE, "main.rs — note_app", &[]);
        assert_eq!(suggested(&ix, &[], &[]), ["main.rs", "note_app"]);
        assert!(suggested(&ix, &["note_app"], &[]).is_empty());
        assert_eq!(suggested(&ix, &[], &["note_app"]), ["main.rs"]);
    }

    #[test]
    fn a_tag_on_most_notes_is_offered_and_one_on_few_is_not() {
        let tag_of = |tags: &[&str]| {
            let mut ix = mem();
            titled_run(&mut ix, "n", 5, &[5, 6], CODE, "note_app", tags);
            candidates(&ix)[0].tag.clone()
        };
        assert_eq!(tag_of(&["#jot", "#Jot", "#jot"]), Some("jot".into()));
        assert_eq!(tag_of(&["#jot", "#jot"]), None);
        // Exact keys: a nested tag counts for itself only.
        assert_eq!(tag_of(&["#jot", "#jot", "#jot/x"]), None);
        // A tie goes to the key that sorts first.
        assert_eq!(tag_of(&["#b #a", "#b #a", "#a #b"]), Some("a".into()));
    }

    #[test]
    fn a_project_page_joins_title_matches_the_tag_and_links() {
        let mut ix = mem();
        // A title match from a listed app, also tagged.
        let code = titled(&mut ix, "code.md", "2026-11-05T09:00:00-08:00", CODE, "lib.rs — note_app", "#jot");
        // A title match from an app the rule doesn't list.
        titled(&mut ix, "term.md", "2026-11-06T09:00:00-08:00", TERMINAL, "~/code/note_app", "in the terminal");
        let tagged = note(&mut ix, "tagged.md", "2026-11-07T09:00:00-08:00", "", "no app #Jot/later");
        let linked = note(&mut ix, "linked.md", "2026-11-08T09:00:00-08:00", "", "#jot and [it](notrino://project/note-app)");
        // Not its segment, another project's link, another tag.
        titled(&mut ix, "near.md", "2026-11-09T09:00:00-08:00", CODE, "note_application", "#jotter [it](notrino://project/other)");
        let q = project("note-app", "note_app", &[CODE.1], Some("Jot"));
        let want = [linked.clone(), tagged.clone(), code.clone()];
        assert_eq!(newest(&ix, &q), want);
        assert_eq!(in_chunks(&ix, &q, 1), want);
        assert_eq!(ix.page_stats(&q).unwrap(), PageStats { count: 3, first: Some(ymd("2026-11-05")), last: Some(ymd("2026-11-08")) });
        let heat = ix.heat(&q, ymd("2026-11-01"), ymd("2026-11-30")).unwrap();
        assert_eq!(heat, [(ymd("2026-11-05"), 1), (ymd("2026-11-07"), 1), (ymd("2026-11-08"), 1)]);
        // Each arm alone: no tag; no bundles (an empty list matches no title); the preview's empty slug.
        assert_eq!(newest(&ix, &project("note-app", "note_app", &[CODE.1], None)), [linked.clone(), code.clone()]);
        assert_eq!(newest(&ix, &project("note-app", "note_app", &[], None)), [linked]);
        assert_eq!(newest(&ix, &project("", "note_app", &[CODE.1], None)), [code]);
        // A name reaches SQL as written.
        let odd = titled(&mut ix, "odd.md", "2026-11-10T09:00:00-08:00", CODE, r#"say "hi" \ there"#, "x");
        assert_eq!(newest(&ix, &project("odd", r#"say "hi" \ there"#, &[CODE.1], None)), [odd]);
    }

    #[test]
    fn notes_captured_from_notrino_itself_never_match() {
        let mut ix = mem();
        titled_run(&mut ix, "own", 5, &[5, 6], OWN, "note_app — Nōtrino", &[]);
        assert!(candidates(&ix).is_empty());
        assert_eq!(ix.candidate("note_app").unwrap(), None);
        let q = project("note-app", "note_app", &[CODE.1, OWN.1], None);
        assert!(newest(&ix, &q).is_empty());
        titled_run(&mut ix, "code", 5, &[5, 6], CODE, "note_app", &[]);
        let c = candidates(&ix);
        assert_eq!((names(&c), c[0].notes, c[0].bundles.as_slice()), (vec!["note_app"], 5, [CODE.1.to_string()].as_slice()));
        assert_eq!(ix.page_stats(&q).unwrap().count, 5);
    }

    #[test]
    fn the_preview_of_a_name_ignores_the_thresholds() {
        let mut ix = mem();
        titled_run(&mut ix, "n", 2, &[5], CODE, "lib.rs — note_app", &["#jot"]);
        assert!(candidates(&ix).is_empty());
        let want = Candidate { name: "note_app".into(), bundles: vec![CODE.1.into()], notes: 2, days: 1, tag: None };
        assert_eq!(ix.candidate("note_app").unwrap(), Some(want.clone()));
        assert_eq!(ix.candidate("Note_App").unwrap(), Some(want));
        // Shadowing too: `note_app` in one note more, `lib.rs` (always beside it) is shadowed, and still previewed. A name
        // no note's title holds is none.
        titled(&mut ix, "solo.md", "2026-11-05T10:00:00-08:00", CODE, "note_app", "x");
        assert_eq!(ix.candidate("lib.rs").unwrap().map(|c| c.notes), Some(2));
        assert_eq!(ix.candidate("note").unwrap(), None);
    }
}
