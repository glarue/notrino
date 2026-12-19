//! `seed`: a notes folder for a bench run. The same count gives the same notes, by the same names.
use chrono::{DateTime, TimeDelta};
use notrino_core::store::{NoteStore, StoreError};
use std::io;
use std::path::Path;

/// The newest note's time; each next one is `STEP_MINUTES` earlier.
const NEWEST: &str = "2026-12-01T12:00:00+00:00";
const STEP_MINUTES: i64 = 37;
const WORDS_PER_NOTE: usize = 40;
const WORDS: [&str; 64] = [
    "alpha", "anchor", "apple", "arrow", "autumn", "basket", "beacon", "bridge", "candle", "canyon", "cedar", "circle",
    "cloud", "copper", "corner", "crystal", "delta", "desert", "dragon", "echo", "ember", "falcon", "feather", "forest",
    "garden", "glacier", "harbor", "hollow", "island", "ivory", "jasmine", "kettle", "lantern", "lemon", "marble",
    "meadow", "mirror", "nectar", "noble", "ocean", "orbit", "paper", "pebble", "pepper", "quartz", "quiet", "raven",
    "ribbon", "river", "saddle", "shadow", "silver", "spring", "summit", "thunder", "timber", "tunnel", "velvet",
    "violet", "walnut", "willow", "winter", "yellow", "zephyr",
];

/// Writes `notes` notes into `root` through the store (`NoteStore::create`), note `i` dated `i` steps before `NEWEST`,
/// and returns how many it wrote.
pub fn seed(root: &Path, notes: usize) -> io::Result<usize> {
    let store = NoteStore::open(root).map_err(io_error)?;
    let newest = DateTime::parse_from_rfc3339(NEWEST).expect("NEWEST is an RFC 3339 time");
    for i in 0..notes {
        let at = newest - TimeDelta::minutes(STEP_MINUTES * i as i64);
        store.create(&body(i), &[], None, at).map_err(io_error)?;
    }
    Ok(notes)
}

/// "Note {i}", a blank line, then `WORDS_PER_NOTE` words picked by `i`; every fifth note is tagged `#bench`.
fn body(i: usize) -> String {
    // 11 is prime to 64, so a note's words are all different.
    let words: Vec<&str> = (0..WORDS_PER_NOTE).map(|k| WORDS[(i * 7 + k * 11) % WORDS.len()]).collect();
    let tag = if i.is_multiple_of(5) { " #bench" } else { "" };
    format!("Note {i}\n\n{}{tag}\n", words.join(" "))
}

fn io_error(e: StoreError) -> io::Error {
    match e {
        StoreError::Io(e) => e,
        e => io::Error::other(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    /// Every `*.md` below `dir`.
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(&p, out);
            } else if p.extension().is_some_and(|x| x == "md") {
                out.push(p);
            }
        }
    }

    /// The `*.md` below `dir`, relative to it, sorted.
    fn names(dir: &Path) -> Vec<PathBuf> {
        let mut files = Vec::new();
        walk(dir, &mut files);
        let mut rel: Vec<PathBuf> = files.iter().map(|p| p.strip_prefix(dir).unwrap().to_path_buf()).collect();
        rel.sort();
        rel
    }

    #[test]
    fn seeding_writes_that_many_notes_the_store_reads_back() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(seed(d.path(), 25).unwrap(), 25);
        let mut files = Vec::new();
        walk(d.path(), &mut files); // every *.md below the root
        assert_eq!(files.len(), 25);
        let store = notrino_core::store::NoteStore::open(d.path()).unwrap();
        let first = store.read(files[0].strip_prefix(d.path()).unwrap()).unwrap();
        assert!(first.body.starts_with("Note "));
    }

    #[test]
    fn seeding_twice_gives_the_same_names() {
        let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        seed(a.path(), 10).unwrap();
        seed(b.path(), 10).unwrap();
        assert_eq!(names(a.path()), names(b.path())); // relative paths, sorted
    }
}
