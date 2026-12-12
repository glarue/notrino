//! This computer's history of each note's versions: the ones it wrote (`Here`, `Merged`) and the ones it saw arrive
//! from elsewhere (`Arrived`, or `Seen` by the first run). It's a SQLite file in this computer's own data folder, never
//! in the notes folder. A merge takes its base candidates from it (`candidates`) and asks it which lines another device
//! has had (`shared_lines`). A note's key is its front-matter `id`, else its path's own id (`note::note_key`).
//!
//! A text is kept once per hash, verbatim (front matter included), and only for `Arrived`, `Seen` and `Merged`
//! versions and each note's first. A `Here` version keeps only its hash and its parent (the hash of the version it
//! replaced), so an autosave costs a row, not a copy.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use rusqlite::types::Type;
use rusqlite::{params, params_from_iter, Connection, OptionalExtension, Row, Transaction};
use ulid::Ulid;

use crate::fsutil::hex_hash;
use crate::merge::Candidate;

/// Where a version came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// Written by this computer, autosaves included.
    Here,
    /// A merge this computer wrote.
    Merged,
    /// Seen on disk, not written here.
    Arrived,
    /// Recorded by the first run's pass over every note.
    Seen,
}

/// An automatic merge, kept `MERGES_KEEP_DAYS` for Undo: the note, when, and the hashes of its two sides, its base
/// and its result, whose texts the history keeps (`keep_text`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeRecord {
    pub id: i64,
    pub key: Ulid,
    pub rel_path: PathBuf,
    pub at_ms: i64,
    pub x: String,
    pub y: String,
    pub base: Option<String>,
    pub result: String,
}

/// The most base candidates `candidates` gives.
pub const CANDIDATES: usize = 200;
/// How long a version's record is kept (each note's newest is kept longer: `prune`).
pub const KEEP_DAYS: i64 = 90;
/// How long a merge's record is kept.
pub const MERGES_KEEP_DAYS: i64 = 7;

#[derive(Debug, thiserror::Error)]
pub enum HistoryError {
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// The history, on one connection. A call that answers a question logs an error and answers as if nothing were
/// recorded; a call that records something without returning a `Result` logs its error.
pub struct History {
    conn: Mutex<Connection>,
}

/// The most parent links `is_ancestor` follows.
const ANCESTOR_STEPS: usize = 10_000;
const DAY_MS: i64 = 24 * 60 * 60 * 1000;
const SCHEMA_VERSION: i64 = 1;

/// The schema, made where missing.
///
/// - `versions`: one row per version recorded, `source` one of `Source::as_str`'s; `parent` for `here` and `merged`;
///   `first` on a note's first record.
/// - `texts`: each kept text, by its hash.
/// - `merges`: `MergeRecord`s.
/// - `held`: the held copies, by path. `told`: the (copy, hash) pairs already told about.
/// - `meta`: `seeded`, when the first run's pass was done (ms).
///
/// Paths are relative to the notes folder, as `to_string_lossy` gives them; keys are ULID strings; hashes `hex_hash`'s.
const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS versions(
        id INTEGER PRIMARY KEY, key TEXT NOT NULL, rel_path TEXT NOT NULL, hash TEXT NOT NULL,
        seen_ms INTEGER NOT NULL, source TEXT NOT NULL, parent TEXT, first INTEGER NOT NULL DEFAULT 0);
    CREATE INDEX IF NOT EXISTS versions_key_hash ON versions(key, hash);
    CREATE INDEX IF NOT EXISTS versions_seen ON versions(seen_ms);
    CREATE TABLE IF NOT EXISTS texts(hash TEXT PRIMARY KEY, text TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS merges(
        id INTEGER PRIMARY KEY, key TEXT NOT NULL, rel_path TEXT NOT NULL, at_ms INTEGER NOT NULL,
        x TEXT NOT NULL, y TEXT NOT NULL, base TEXT, result TEXT NOT NULL);
    CREATE INDEX IF NOT EXISTS merges_at ON merges(at_ms);
    CREATE TABLE IF NOT EXISTS held(copy TEXT PRIMARY KEY);
    CREATE TABLE IF NOT EXISTS told(copy TEXT NOT NULL, hash TEXT NOT NULL, PRIMARY KEY(copy, hash));
    CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
";

/// The versions another device is known to have had: a merge's base candidates and the guard's shared lines.
const SHARED: &str = "source IN ('arrived', 'seen')";
/// The versions this computer wrote: those whose parent links `is_ancestor` follows.
const WRITTEN: &str = "source IN ('here', 'merged')";

impl Source {
    fn as_str(self) -> &'static str {
        match self {
            Source::Here => "here",
            Source::Merged => "merged",
            Source::Arrived => "arrived",
            Source::Seen => "seen",
        }
    }
}

fn path_text(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// Logs `what`'s error and gives `fallback`.
fn or_log<T>(what: &str, r: rusqlite::Result<T>, fallback: T) -> T {
    r.unwrap_or_else(|e| {
        log::warn!("history: {what}: {e}");
        fallback
    })
}

/// Keeps `text` under its hash `hash`, once.
fn keep(conn: &Connection, hash: &str, text: &str) -> rusqlite::Result<()> {
    conn.execute("INSERT OR IGNORE INTO texts(hash, text) VALUES (?1, ?2)", params![hash, text]).map(drop)
}

/// Whether the note `key` has any record.
fn known(tx: &Transaction<'_>, key: &str) -> rusqlite::Result<bool> {
    tx.query_row("SELECT EXISTS(SELECT 1 FROM versions WHERE key = ?1)", [key], |r| r.get(0))
}

/// Whether the note `key` has a record of the version `hash`, from any source (one lookup in `versions_key_hash`).
fn has_version(tx: &Transaction<'_>, key: Ulid, hash: &str) -> rusqlite::Result<bool> {
    tx.query_row("SELECT EXISTS(SELECT 1 FROM versions WHERE key = ?1 AND hash = ?2)", params![key.to_string(), hash], |r| r.get(0))
}

/// A version's text and its hash (`hex_hash`), for a writer that has the hash already.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Version<'a> {
    pub text: &'a str,
    pub hash: &'a str,
}

/// Records the version `v` of the note `key`. It's the note's first (a base candidate) when it has no parent and the
/// note has no record yet: an edit or a merge of a note the history hasn't seen is never first. Its text is kept
/// unless it's a `Here` version other than the first.
fn record(tx: &Transaction<'_>, key: Ulid, rel: &Path, v: Version<'_>, source: Source, parent: Option<&str>, at_ms: i64) -> rusqlite::Result<()> {
    let key = key.to_string();
    let (text, hash) = (v.text, v.hash);
    let first = parent.is_none() && !known(tx, &key)?;
    if source != Source::Here || first {
        keep(tx, hash, text)?;
    }
    tx.execute(
        "INSERT INTO versions(key, rel_path, hash, seen_ms, source, parent, first) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![key, path_text(rel), hash, at_ms, source.as_str(), parent, first],
    )?;
    Ok(())
}

/// The columns `merge_row` reads, in its order.
const MERGE_COLUMNS: &str = "id, key, rel_path, at_ms, x, y, base, result";

/// A `merges` row read as `MERGE_COLUMNS`.
fn merge_row(r: &Row<'_>) -> rusqlite::Result<MergeRecord> {
    let key: String = r.get(1)?;
    let key = Ulid::from_string(&key).map_err(|e| rusqlite::Error::FromSqlConversionFailure(1, Type::Text, Box::new(e)))?;
    Ok(MergeRecord {
        id: r.get(0)?,
        key,
        rel_path: PathBuf::from(r.get::<_, String>(2)?),
        at_ms: r.get(3)?,
        x: r.get(4)?,
        y: r.get(5)?,
        base: r.get(6)?,
        result: r.get(7)?,
    })
}

impl History {
    /// The history in the file at `path`, made, with its folder, when missing. A write waits up to 5 s for another
    /// connection's.
    pub fn open(path: &Path) -> Result<History, HistoryError> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let conn = Connection::open(path)?;
        conn.busy_timeout(Duration::from_secs(5))?;
        // A record per save: write-ahead, synced at checkpoints, costs a save the least. The file is this computer's
        // own, never in a synced folder.
        conn.pragma_update_and_check(None, "journal_mode", "WAL", |r| r.get::<_, String>(0))?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        Ok(Self::made(conn)?)
    }

    /// A history in memory, for this run only.
    pub fn in_memory() -> History {
        let conn = Connection::open_in_memory().expect("an in-memory SQLite database");
        Self::made(conn).expect("the history's schema in memory")
    }

    fn made(conn: Connection) -> rusqlite::Result<History> {
        conn.execute_batch(SCHEMA)?;
        conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        Ok(History { conn: Mutex::new(conn) })
    }

    /// Poison-tolerant: a panic elsewhere must not stop the history.
    fn lock(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A version this computer wrote: `Merged` when `merged`, else `Here`; text kept for `Merged` and a note's first record.
    /// The first record is one with no `parent` on a note with none (`record`).
    pub fn wrote(&self, key: Ulid, rel: &Path, text: &str, parent: Option<&str>, merged: bool, at_ms: i64) -> Result<(), HistoryError> {
        let source = if merged { Source::Merged } else { Source::Here };
        let hash = hex_hash(text.as_bytes());
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        record(&tx, key, rel, Version { text, hash: &hash }, source, parent, at_ms)?;
        tx.commit()?;
        Ok(())
    }

    /// `wrote` for the version `new`, written over the version `old` (its parent; `None` for a new note). When the
    /// note has no record of `old` (a note written elsewhere that the first run's pass hasn't reached, or a change from
    /// outside not read since), `old` is recorded first as `Seen`, its text kept: the version this computer started
    /// from is then a base candidate, and the write itself isn't.
    pub(crate) fn wrote_version(&self, key: Ulid, rel: &Path, old: Option<Version<'_>>, new: Version<'_>, merged: bool, at_ms: i64) -> Result<(), HistoryError> {
        let source = if merged { Source::Merged } else { Source::Here };
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        if let Some(old) = old {
            if !has_version(&tx, key, old.hash)? {
                record(&tx, key, rel, old, Source::Seen, None, at_ms)?;
            }
        }
        record(&tx, key, rel, new, source, old.map(|o| o.hash), at_ms)?;
        tx.commit()?;
        Ok(())
    }

    /// Text seen on disk (`Arrived`, or `Seen` by the first run); false, recording nothing, when `key` already has this hash.
    pub fn observed(&self, key: Ulid, rel: &Path, text: &str, source: Source, at_ms: i64) -> Result<bool, HistoryError> {
        let hash = hex_hash(text.as_bytes());
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        if has_version(&tx, key, &hash)? {
            return Ok(false);
        }
        record(&tx, key, rel, Version { text, hash: &hash }, source, None, at_ms)?;
        tx.commit()?;
        Ok(true)
    }

    /// Whether this computer wrote the version `hash` of the note `key` (`Here` or `Merged`).
    pub fn written_here(&self, key: Ulid, hash: &str) -> bool {
        let conn = self.lock();
        let sql = format!("SELECT EXISTS(SELECT 1 FROM versions WHERE key = ?1 AND hash = ?2 AND {WRITTEN})");
        or_log("written_here", conn.query_row(&sql, params![key.to_string(), hash], |r| r.get(0)), false)
    }

    /// Whether `newer` descends from `older` through `Here`/`Merged` parent links (at most 10 000 steps).
    pub fn is_ancestor(&self, key: Ulid, older: &str, newer: &str) -> bool {
        let conn = self.lock();
        let walk = || -> rusqlite::Result<bool> {
            let sql = format!("SELECT DISTINCT parent FROM versions WHERE key = ?1 AND hash = ?2 AND {WRITTEN} AND parent IS NOT NULL");
            let mut parents = conn.prepare(&sql)?;
            let key = key.to_string();
            let (mut todo, mut visited) = (vec![newer.to_string()], HashSet::new());
            while let Some(hash) = todo.pop() {
                if visited.len() >= ANCESTOR_STEPS {
                    return Ok(false);
                }
                if !visited.insert(hash.clone()) {
                    continue;
                }
                for p in parents.query_map(params![key, hash], |r| r.get::<_, String>(0))? {
                    let p = p?;
                    if p == older {
                        return Ok(true);
                    }
                    if !visited.contains(&p) {
                        todo.push(p);
                    }
                }
            }
            Ok(false)
        };
        or_log("is_ancestor", walk(), false)
    }

    /// `Arrived`/`Seen` versions plus the note's first, newest first, at most `CANDIDATES`, none whose hash is in `exclude`.
    pub fn candidates(&self, key: Ulid, exclude: &[&str]) -> Vec<Candidate> {
        let conn = self.lock();
        let marks = vec!["?"; exclude.len()].join(", ");
        let sql = format!(
            "SELECT t.text, MAX(v.seen_ms) AS ms, MAX(v.id) AS last FROM versions v JOIN texts t ON t.hash = v.hash
             WHERE v.key = ? AND ({SHARED} OR v.first) AND v.hash NOT IN ({marks})
             GROUP BY v.hash ORDER BY ms DESC, last DESC LIMIT {CANDIDATES}"
        );
        let args = std::iter::once(key.to_string()).chain(exclude.iter().map(|h| h.to_string()));
        let read = || -> rusqlite::Result<Vec<Candidate>> {
            let mut st = conn.prepare(&sql)?;
            let rows = st.query_map(params_from_iter(args), |r| Ok(Candidate { text: r.get(0)?, seen_ms: r.get(1)? }))?;
            rows.collect()
        };
        or_log("candidates", read(), Vec::new())
    }

    /// The lines (CRLF read as LF) of the note's `Arrived` and `Seen` versions: the lines another device is known to
    /// have had.
    pub fn shared_lines(&self, key: Ulid) -> HashSet<String> {
        let conn = self.lock();
        let read = || -> rusqlite::Result<HashSet<String>> {
            let sql = format!("SELECT text FROM texts WHERE hash IN (SELECT hash FROM versions WHERE key = ?1 AND {SHARED})");
            let mut st = conn.prepare(&sql)?;
            let mut lines = HashSet::new();
            for text in st.query_map([key.to_string()], |r| r.get::<_, String>(0))? {
                lines.extend(text?.lines().map(String::from));
            }
            Ok(lines)
        };
        or_log("shared_lines", read(), HashSet::new())
    }

    /// The text kept under `hash`, if any.
    pub fn text(&self, hash: &str) -> Option<String> {
        let conn = self.lock();
        or_log("text", conn.query_row("SELECT text FROM texts WHERE hash = ?1", [hash], |r| r.get(0)).optional(), None)
    }

    /// Keeps `text` (for a `MergeRecord`) and returns its hash.
    pub fn keep_text(&self, text: &str) -> String {
        let hash = hex_hash(text.as_bytes());
        or_log("keep_text", keep(&self.lock(), &hash, text), ());
        hash
    }

    /// Records the merge `m` (its `id` aside) and returns its id.
    pub fn add_merge(&self, m: &MergeRecord) -> Result<i64, HistoryError> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO merges(key, rel_path, at_ms, x, y, base, result) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![m.key.to_string(), path_text(&m.rel_path), m.at_ms, m.x, m.y, m.base, m.result],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// The merges made at or after `since_ms`, newest first.
    pub fn merges_since(&self, since_ms: i64) -> Vec<MergeRecord> {
        let conn = self.lock();
        let read = || -> rusqlite::Result<Vec<MergeRecord>> {
            let sql = format!("SELECT {MERGE_COLUMNS} FROM merges WHERE at_ms >= ?1 ORDER BY at_ms DESC, id DESC");
            let mut st = conn.prepare(&sql)?;
            let rows = st.query_map([since_ms], merge_row)?;
            rows.collect()
        };
        or_log("merges_since", read(), Vec::new())
    }

    /// The merge `id`, if it's still recorded.
    pub fn merge(&self, id: i64) -> Option<MergeRecord> {
        let conn = self.lock();
        let sql = format!("SELECT {MERGE_COLUMNS} FROM merges WHERE id = ?1");
        or_log("merge", conn.query_row(&sql, [id], merge_row).optional(), None)
    }

    /// Forgets the merge `id`. Its texts go at the next `prune` unless something else refers to them.
    pub fn drop_merge(&self, id: i64) {
        or_log("drop_merge", self.lock().execute("DELETE FROM merges WHERE id = ?1", [id]).map(drop), ());
    }

    /// Whether the first run's pass has recorded every note (`set_seeded`).
    pub fn seeded(&self) -> bool {
        let conn = self.lock();
        or_log("seeded", conn.query_row("SELECT EXISTS(SELECT 1 FROM meta WHERE key = 'seeded')", [], |r| r.get(0)), false)
    }

    /// Notes that the first run's pass was done at `at_ms`.
    pub fn set_seeded(&self, at_ms: i64) {
        let sql = "INSERT OR REPLACE INTO meta(key, value) VALUES ('seeded', ?1)";
        or_log("set_seeded", self.lock().execute(sql, [at_ms.to_string()]).map(drop), ());
    }

    /// When the first run's pass was done (`set_seeded`), if it was.
    pub fn seeded_at(&self) -> Option<i64> {
        let conn = self.lock();
        let read = conn.query_row("SELECT value FROM meta WHERE key = 'seeded'", [], |r| r.get::<_, String>(0)).optional();
        or_log("seeded_at", read, None).and_then(|at| at.parse().ok())
    }

    /// Holds the copy at `copy`: it waits for a choice and is never merged automatically.
    pub fn hold(&self, copy: &Path) {
        let sql = "INSERT OR IGNORE INTO held(copy) VALUES (?1)";
        or_log("hold", self.lock().execute(sql, [path_text(copy)]).map(drop), ());
    }

    /// Whether the copy at `copy` is held (`hold`).
    pub fn is_held(&self, copy: &Path) -> bool {
        let conn = self.lock();
        let sql = "SELECT EXISTS(SELECT 1 FROM held WHERE copy = ?1)";
        or_log("is_held", conn.query_row(sql, [path_text(copy)], |r| r.get(0)), false)
    }

    /// Lets go of the copy at `copy` (`hold`).
    pub fn unhold(&self, copy: &Path) {
        or_log("unhold", self.lock().execute("DELETE FROM held WHERE copy = ?1", [path_text(copy)]).map(drop), ());
    }

    /// Whether the copy at `copy`, its version `hash`, has been told about (`tell`).
    pub fn told(&self, copy: &Path, hash: &str) -> bool {
        let conn = self.lock();
        let sql = "SELECT EXISTS(SELECT 1 FROM told WHERE copy = ?1 AND hash = ?2)";
        or_log("told", conn.query_row(sql, params![path_text(copy), hash], |r| r.get(0)), false)
    }

    /// Notes that the copy at `copy`, its version `hash`, has been told about.
    pub fn tell(&self, copy: &Path, hash: &str) {
        let sql = "INSERT OR IGNORE INTO told(copy, hash) VALUES (?1, ?2)";
        or_log("tell", self.lock().execute(sql, params![path_text(copy), hash]).map(drop), ());
    }

    /// Drops versions older than `KEEP_DAYS` except each note's newest and its newest base candidate (an `Arrived`,
    /// `Seen` or first version: `candidates`), so an idle note keeps a base; merges older than `MERGES_KEEP_DAYS`; and
    /// texts nothing refers to.
    pub fn prune(&self, now_ms: i64) {
        let mut conn = self.lock();
        let mut run = || -> rusqlite::Result<()> {
            let tx = conn.transaction()?;
            let newest = "ROW_NUMBER() OVER (PARTITION BY key ORDER BY seen_ms DESC, id DESC) AS n";
            tx.execute(
                &format!(
                    "DELETE FROM versions WHERE seen_ms < ?1 AND id NOT IN (
                        SELECT id FROM (SELECT id, {newest} FROM versions) WHERE n = 1
                        UNION SELECT id FROM (SELECT id, {newest} FROM versions WHERE {SHARED} OR first) WHERE n = 1)"
                ),
                [now_ms - KEEP_DAYS * DAY_MS],
            )?;
            tx.execute("DELETE FROM merges WHERE at_ms < ?1", [now_ms - MERGES_KEEP_DAYS * DAY_MS])?;
            tx.execute(
                "DELETE FROM texts WHERE hash NOT IN (
                    SELECT hash FROM versions UNION SELECT x FROM merges UNION SELECT y FROM merges
                    UNION SELECT base FROM merges WHERE base IS NOT NULL UNION SELECT result FROM merges)",
                [],
            )?;
            tx.commit()
        };
        or_log("prune", run(), ());
    }

    /// For tests: each of `key`'s records, oldest first, as (source, hash, parent).
    #[cfg(test)]
    pub(crate) fn records(&self, key: Ulid) -> Vec<(Source, String, Option<String>)> {
        let conn = self.lock();
        let mut st = conn.prepare("SELECT source, hash, parent FROM versions WHERE key = ?1 ORDER BY seen_ms, id").unwrap();
        let rows = st.query_map([key.to_string()], |r| Ok((r.get::<_, String>(0)?, r.get(1)?, r.get(2)?))).unwrap();
        rows.map(|r| {
            let (source, hash, parent) = r.unwrap();
            let source = [Source::Here, Source::Merged, Source::Arrived, Source::Seen].into_iter().find(|s| s.as_str() == source).unwrap();
            (source, hash, parent)
        })
        .collect()
    }

    /// For tests: a history whose every write fails.
    #[cfg(test)]
    pub(crate) fn broken() -> History {
        let h = History::in_memory();
        h.lock().execute_batch("DROP TABLE versions; DROP TABLE texts;").unwrap();
        h
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rel() -> &'static Path {
        Path::new("n.md")
    }

    fn texts(c: Vec<Candidate>) -> Vec<String> {
        c.into_iter().map(|c| c.text).collect()
    }

    fn h(text: &str) -> String {
        hex_hash(text.as_bytes())
    }

    #[test]
    fn is_send_sync() {
        fn f<T: Send + Sync>() {}
        f::<History>();
    }

    #[test]
    fn candidates_never_include_here_versions() {
        let hist = History::in_memory();
        let k = Ulid::new();
        hist.wrote(k, rel(), "v1", None, false, 1).unwrap();
        hist.wrote(k, rel(), "v2", Some(&h("v1")), false, 2).unwrap();
        hist.observed(k, rel(), "a3", Source::Arrived, 3).unwrap();
        hist.wrote(k, rel(), "m4", Some(&h("a3")), true, 4).unwrap();
        hist.observed(k, rel(), "s5", Source::Seen, 5).unwrap();
        let c = hist.candidates(k, &[]);
        assert_eq!(c.iter().map(|c| c.seen_ms).collect::<Vec<_>>(), [5, 3, 1]);
        assert_eq!(texts(c), ["s5", "a3", "v1"], "the Here v2 and the merge are no candidates; the first version is");
        assert_eq!(texts(hist.candidates(k, &[&h("s5"), &h("v1")])), ["a3"], "exclude drops by hash");
        assert!(hist.candidates(Ulid::new(), &[]).is_empty(), "another note's");

        let many = Ulid::new();
        for i in 0..205 {
            assert!(hist.observed(many, rel(), &format!("t{i}"), Source::Arrived, 1_000 + i).unwrap());
        }
        let c = hist.candidates(many, &[]);
        assert_eq!(c.len(), CANDIDATES);
        assert_eq!((c[0].text.as_str(), c[CANDIDATES - 1].text.as_str()), ("t204", "t5"), "the newest 200");
        assert!(c.windows(2).all(|w| w[0].seen_ms > w[1].seen_ms), "newest first");
    }

    /// Only a write with no parent (a new note) on a note with no records is its first version, a base candidate. An
    /// edit, or a merge, of a note the history hasn't seen is this computer's own, which the other side may never have
    /// had.
    #[test]
    fn a_merged_or_here_write_with_a_parent_is_never_first() {
        let hist = History::in_memory();
        let (edit, merge, new) = (Ulid::new(), Ulid::new(), Ulid::new());
        hist.wrote(edit, rel(), "edited", Some(&h("unseen")), false, 1).unwrap();
        hist.wrote(merge, rel(), "merged", Some(&h("unseen")), true, 1).unwrap();
        hist.wrote(new, rel(), "new", None, false, 1).unwrap();
        assert!(hist.candidates(edit, &[]).is_empty());
        assert!(hist.candidates(merge, &[]).is_empty());
        assert_eq!(hist.text(&h("edited")), None, "a Here version that isn't first keeps no text");
        assert_eq!(hist.text(&h("merged")).as_deref(), Some("merged"), "a merge's text is kept all the same");
        assert_eq!(texts(hist.candidates(new, &[])), ["new"], "a new note's first version is one");
        // A later write with no parent (the note written anew) on a note with records isn't first either.
        hist.wrote(edit, rel(), "rewritten", None, false, 2).unwrap();
        assert!(hist.candidates(edit, &[]).is_empty());
    }

    #[test]
    fn ancestors_follow_here_and_merged_parents() {
        let hist = History::in_memory();
        let k = Ulid::new();
        hist.wrote(k, rel(), "a", None, false, 1).unwrap();
        hist.wrote(k, rel(), "b", Some(&h("a")), false, 2).unwrap();
        hist.wrote(k, rel(), "c", Some(&h("b")), true, 3).unwrap();
        assert!(hist.is_ancestor(k, &h("a"), &h("c")));
        assert!(hist.is_ancestor(k, &h("b"), &h("c")));
        assert!(!hist.is_ancestor(k, &h("c"), &h("a")), "not the other way");
        assert!(!hist.is_ancestor(k, &h("c"), &h("c")), "no version descends from itself");
        assert!(!hist.is_ancestor(Ulid::new(), &h("a"), &h("c")), "another note's links don't count");

        // An arrived version has no parent, and a write over it links to it.
        hist.observed(k, rel(), "d", Source::Arrived, 4).unwrap();
        hist.wrote(k, rel(), "e", Some(&h("d")), false, 5).unwrap();
        assert!(hist.is_ancestor(k, &h("d"), &h("e")));
        assert!(!hist.is_ancestor(k, &h("c"), &h("e")));

        // A version written again over a later one makes a loop, which ends.
        hist.wrote(k, rel(), "a", Some(&h("c")), false, 6).unwrap();
        assert!(hist.is_ancestor(k, &h("c"), &h("a")));
        assert!(!hist.is_ancestor(k, &h("d"), &h("a")));
    }

    #[test]
    fn shared_lines_come_from_arrived_and_seen_only() {
        let hist = History::in_memory();
        let k = Ulid::new();
        hist.wrote(k, rel(), "first\nmine", None, false, 1).unwrap();
        hist.observed(k, rel(), "arrived\r\nboth\n", Source::Arrived, 2).unwrap();
        hist.observed(k, rel(), "seen\nboth", Source::Seen, 3).unwrap();
        hist.wrote(k, rel(), "merged\nline", Some(&h("seen\nboth")), true, 4).unwrap();
        hist.wrote(k, rel(), "here\nline", Some(&h("merged\nline")), false, 5).unwrap();
        hist.observed(Ulid::new(), rel(), "another note", Source::Arrived, 6).unwrap();
        let want: HashSet<String> = ["arrived", "both", "seen"].map(String::from).into();
        assert_eq!(hist.shared_lines(k), want);
    }

    #[test]
    fn a_version_seen_again_is_not_recorded_twice() {
        let hist = History::in_memory();
        let k = Ulid::new();
        assert!(hist.observed(k, rel(), "x", Source::Arrived, 1).unwrap());
        assert!(!hist.observed(k, rel(), "x", Source::Arrived, 2).unwrap());
        assert!(!hist.observed(k, rel(), "x", Source::Seen, 3).unwrap());
        hist.wrote(k, rel(), "y", Some(&h("x")), false, 4).unwrap();
        assert!(!hist.observed(k, rel(), "y", Source::Arrived, 5).unwrap(), "a version written here");
        assert_eq!(hist.records(k), [(Source::Arrived, h("x"), None), (Source::Here, h("y"), Some(h("x")))]);
        assert!(hist.observed(Ulid::new(), rel(), "x", Source::Arrived, 6).unwrap(), "another note's is its own");
    }

    #[test]
    fn written_here_is_here_or_merged() {
        let hist = History::in_memory();
        let k = Ulid::new();
        hist.wrote(k, rel(), "a", None, false, 1).unwrap();
        hist.wrote(k, rel(), "m", Some(&h("a")), true, 2).unwrap();
        hist.observed(k, rel(), "o", Source::Arrived, 3).unwrap();
        assert!(hist.written_here(k, &h("a")) && hist.written_here(k, &h("m")));
        assert!(!hist.written_here(k, &h("o")));
        assert!(!hist.written_here(Ulid::new(), &h("a")));
        assert_eq!(hist.text(&h("m")).as_deref(), Some("m"), "a merge's text is kept");
    }

    fn merge_at(hist: &History, at_ms: i64, tag: &str) -> i64 {
        let m = MergeRecord {
            id: 0,
            key: Ulid::new(),
            rel_path: PathBuf::from(format!("{tag}.md")),
            at_ms,
            x: hist.keep_text(&format!("{tag} x")),
            y: hist.keep_text(&format!("{tag} y")),
            base: None,
            result: hist.keep_text(&format!("{tag} result")),
        };
        hist.add_merge(&m).unwrap()
    }

    #[test]
    fn prune_keeps_ninety_days_and_each_notes_newest() {
        let hist = History::in_memory();
        let now = 1_000 * DAY_MS;
        let (a, b, idle) = (Ulid::new(), Ulid::new(), Ulid::new());
        hist.observed(a, rel(), "a old", Source::Arrived, now - 100 * DAY_MS).unwrap();
        hist.observed(a, rel(), "a new", Source::Arrived, now - 10 * DAY_MS).unwrap();
        hist.observed(b, rel(), "b only", Source::Seen, now - 100 * DAY_MS).unwrap();
        // An idle note last edited here keeps its newest base candidate as well as its newest record.
        hist.observed(idle, rel(), "idle older", Source::Arrived, now - 120 * DAY_MS).unwrap();
        hist.observed(idle, rel(), "idle base", Source::Arrived, now - 100 * DAY_MS).unwrap();
        hist.wrote(idle, rel(), "idle edit", Some(&h("idle base")), false, now - 95 * DAY_MS).unwrap();
        let kept = merge_at(&hist, now - 6 * DAY_MS, "kept");
        let gone = merge_at(&hist, now - 8 * DAY_MS, "gone");
        let orphan = hist.keep_text("nothing refers to this");
        hist.prune(now);
        assert_eq!(hist.records(a), [(Source::Arrived, h("a new"), None)]);
        assert_eq!(hist.records(b), [(Source::Seen, h("b only"), None)], "a note's newest stays");
        assert_eq!(texts(hist.candidates(a, &[])), ["a new"]);
        assert_eq!(hist.records(idle), [(Source::Arrived, h("idle base"), None), (Source::Here, h("idle edit"), Some(h("idle base")))]);
        assert_eq!(texts(hist.candidates(idle, &[])), ["idle base"]);
        assert_eq!(hist.merges_since(0).iter().map(|m| m.id).collect::<Vec<_>>(), [kept]);
        assert_eq!(hist.merge(gone), None);
        for gone in ["a old", "idle older", "gone x", "gone y", "gone result", "nothing refers to this"] {
            assert_eq!(hist.text(&h(gone)), None, "{gone}");
        }
        assert_eq!(hist.text(&orphan), None);
        for kept in ["a new", "b only", "idle base", "kept x", "kept y", "kept result"] {
            assert_eq!(hist.text(&h(kept)).as_deref(), Some(kept));
        }
    }

    #[test]
    fn merges_held_copies_told_pairs_and_seeded_are_kept() {
        let hist = History::in_memory();
        let k = Ulid::new();
        let base = hist.keep_text("base");
        let m = MergeRecord {
            id: 0,
            key: k,
            rel_path: PathBuf::from("a/n.md"),
            at_ms: 50,
            x: hist.keep_text("x"),
            y: hist.keep_text("y"),
            base: Some(base.clone()),
            result: hist.keep_text("result"),
        };
        let id = hist.add_merge(&m).unwrap();
        let other = hist.add_merge(&MergeRecord { at_ms: 40, base: None, ..m.clone() }).unwrap();
        assert_eq!(hist.merge(id), Some(MergeRecord { id, ..m.clone() }));
        assert_eq!(hist.merges_since(45).iter().map(|m| m.id).collect::<Vec<_>>(), [id]);
        assert_eq!(hist.merges_since(0).iter().map(|m| m.id).collect::<Vec<_>>(), [id, other], "newest first");
        hist.drop_merge(id);
        assert_eq!(hist.merge(id), None);
        assert_eq!(hist.text(&base).as_deref(), Some("base"));

        let copy = Path::new("a/n (notrino conflict 2026-11-23 104200).md");
        assert!(!hist.is_held(copy));
        hist.hold(copy);
        hist.hold(copy);
        assert!(hist.is_held(copy));
        hist.unhold(copy);
        assert!(!hist.is_held(copy));

        assert!(!hist.told(copy, "h1"));
        hist.tell(copy, "h1");
        hist.tell(copy, "h1");
        assert!(hist.told(copy, "h1") && !hist.told(copy, "h2"));

        assert!(!hist.seeded() && hist.seeded_at().is_none());
        hist.set_seeded(42);
        assert!(hist.seeded());
        assert_eq!(hist.seeded_at(), Some(42));
    }

    #[test]
    fn a_history_file_keeps_its_records() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("history").join("key.sqlite");
        let k = Ulid::new();
        {
            let hist = History::open(&path).unwrap();
            hist.wrote(k, rel(), "v1", None, false, 1).unwrap();
            hist.set_seeded(1);
        }
        let hist = History::open(&path).unwrap();
        assert!(hist.written_here(k, &h("v1")) && hist.seeded());
        assert_eq!(hist.text(&h("v1")).as_deref(), Some("v1"));
    }

    #[test]
    fn texts_are_kept_verbatim() {
        let hist = History::in_memory();
        let k = Ulid::new();
        let text = "---\nid: x\n---\r\nline \u{1F600}\r\n\n";
        hist.observed(k, rel(), text, Source::Arrived, 1).unwrap();
        assert_eq!(hist.text(&h(text)).as_deref(), Some(text));
        assert_eq!(texts(hist.candidates(k, &[])), [text]);
    }
}
