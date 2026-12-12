//! The index's record of the pictures the store writes, so a picture attached again can be found by its bytes' hash.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, TryLockError};

use crate::index::Index;

/// A picture file the store wrote into an `.assets` folder, as the index's `pictures` table holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PictureRow {
    pub rel_path: PathBuf,
    pub size: u64,
    pub mtime_ns: i64,
    pub hash: [u8; 32],
}

/// Where the store records the pictures it writes and finds another note's copy of one. Never waits: when the
/// table is busy, `with_hash` finds nothing and `record` and `forget` do nothing.
pub trait PictureTable: Send + Sync {
    fn with_hash(&self, hash: &[u8; 32]) -> Vec<PictureRow>;
    fn record(&self, row: &PictureRow);
    fn forget(&self, rel_path: &Path);
}

/// Runs `f` on the index if it is free now; a busy index is `None`, an error is logged and is `None` too.
fn try_with<T, E: std::fmt::Display>(index: &Mutex<Index>, what: &str, f: impl FnOnce(&Index) -> Result<T, E>) -> Option<T> {
    let guard = match index.try_lock() {
        Ok(g) => g,
        Err(TryLockError::WouldBlock) => return None,
        Err(TryLockError::Poisoned(p)) => p.into_inner(),
    };
    match f(&guard) {
        Ok(v) => Some(v),
        Err(e) => {
            log::warn!("picture table: {what}: {e}");
            None
        }
    }
}

impl PictureTable for Mutex<Index> {
    fn with_hash(&self, hash: &[u8; 32]) -> Vec<PictureRow> {
        try_with(self, "lookup", |ix| ix.pictures_with_hash(hash)).unwrap_or_default()
    }

    fn record(&self, row: &PictureRow) {
        try_with(self, "record", |ix| ix.record_picture(row));
    }

    fn forget(&self, rel_path: &Path) {
        try_with(self, "forget", |ix| ix.forget_picture(rel_path));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::NoteStore;

    const H: [u8; 32] = [1; 32];
    const K: [u8; 32] = [2; 32];

    fn row(rel: &str, size: u64, hash: [u8; 32]) -> PictureRow {
        PictureRow { rel_path: PathBuf::from(rel), size, mtime_ns: 5, hash }
    }

    fn mem() -> Index {
        Index::open(Path::new(":memory:")).unwrap()
    }

    #[test]
    fn pictures_are_found_by_hash_and_replaced_by_path() {
        let ix = mem();
        let (a, b, c) = (row("n.assets/a.png", 1, H), row("m.assets/a.png", 2, H), row("n.assets/c.png", 3, K));
        for r in [&a, &b, &c] {
            ix.record_picture(r).unwrap();
        }
        let mut found = ix.pictures_with_hash(&H).unwrap();
        found.sort_by(|x, y| x.rel_path.cmp(&y.rel_path));
        assert_eq!(found, [b.clone(), a]);
        assert_eq!(ix.pictures_with_hash(&K).unwrap(), [c]);

        let a9 = row("n.assets/a.png", 9, H);
        ix.record_picture(&a9).unwrap();
        let mut found = ix.pictures_with_hash(&H).unwrap();
        found.sort_by(|x, y| x.rel_path.cmp(&y.rel_path));
        assert_eq!(found, [b, a9.clone()]);

        ix.forget_picture(Path::new("m.assets/a.png")).unwrap();
        assert_eq!(ix.pictures_with_hash(&H).unwrap(), [a9]);
    }

    #[test]
    fn a_busy_table_finds_nothing_and_records_nothing() {
        let table = Mutex::new(mem());
        let a = row("n.assets/a.png", 1, H);
        let held = table.lock().unwrap();
        let t: &dyn PictureTable = &table;
        assert!(t.with_hash(&H).is_empty());
        t.record(&a);
        drop(held);
        assert!(t.with_hash(&H).is_empty(), "nothing was recorded while it was busy");
        t.record(&a);
        assert_eq!(t.with_hash(&H), std::slice::from_ref(&a));
        t.forget(&a.rel_path);
        assert!(t.with_hash(&H).is_empty());
    }

    #[test]
    fn a_rebuild_leaves_the_picture_rows() {
        let d = tempfile::tempdir().unwrap();
        let store = NoteStore::open(d.path()).unwrap();
        let mut ix = mem();
        let a = row("n.assets/a.png", 1, H);
        ix.record_picture(&a).unwrap();
        ix.rebuild_report(&store).unwrap();
        assert_eq!(ix.pictures_with_hash(&H).unwrap(), [a]);
    }
}
