//! `seed`: a notes folder for a bench run. The same count gives the same names and bodies (each note's id is new).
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
/// and returns how many it wrote. `root` must be missing (it is made) or an empty folder: one that holds anything, a
/// real notes folder given by mistake, is refused before anything is written.
pub fn seed(root: &Path, notes: usize) -> io::Result<usize> {
    match std::fs::read_dir(root) {
        Ok(mut entries) => {
            if entries.next().is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("{} already has something in it; seed writes only into a new or empty folder", root.display()),
                ));
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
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

    /// The folder's entries, recursively: relative path and, for a file, its bytes.
    fn tree(dir: &Path) -> Vec<(PathBuf, Option<Vec<u8>>)> {
        let mut out = Vec::new();
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            let rel = p.strip_prefix(dir).unwrap().to_path_buf();
            if p.is_dir() {
                out.push((rel.clone(), None));
                out.extend(tree(&p).into_iter().map(|(r, b)| (rel.join(r), b)));
            } else {
                out.push((rel, Some(std::fs::read(&p).unwrap())));
            }
        }
        out.sort();
        out
    }

    #[test]
    fn seeding_refuses_a_root_that_holds_anything_and_leaves_it_unchanged() {
        // A file in it, or only an empty folder: either is refused.
        let with_file = tempfile::tempdir().unwrap();
        std::fs::write(with_file.path().join("mine.md"), "my own note\n").unwrap();
        let with_folder = tempfile::tempdir().unwrap();
        std::fs::create_dir(with_folder.path().join("2026")).unwrap();
        for root in [with_file.path(), with_folder.path()] {
            let before = tree(root);
            let e = seed(root, 5).unwrap_err();
            assert!(e.to_string().contains(&root.display().to_string()), "{e}");
            assert_eq!(tree(root), before);
        }
        // A root that isn't there yet is made.
        let parent = tempfile::tempdir().unwrap();
        let fresh = parent.path().join("notes");
        assert_eq!(seed(&fresh, 3).unwrap(), 3);
        assert_eq!(names(&fresh).len(), 3);
    }
}
