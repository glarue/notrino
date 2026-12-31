//! `seed`: a notes folder for a bench run. The same count gives the same names and bodies (each note's id is new).
//! With a draft's length, also one dismissed draft that long in the sandbox's drafts folder, for the bench's long-draft
//! phase.
use chrono::{DateTime, FixedOffset, TimeDelta};
use notrino_core::drafts::{DraftMode, Drafts};
use notrino_core::places::{self, Kind};
use notrino_core::store::{NoteStore, StoreError};
use std::io;
use std::path::{Path, PathBuf};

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
    new_or_empty(root)?;
    let store = NoteStore::open(root).map_err(io_error)?;
    let newest = DateTime::parse_from_rfc3339(NEWEST).expect("NEWEST is an RFC 3339 time");
    for i in 0..notes {
        let at = newest - TimeDelta::minutes(STEP_MINUTES * i as i64);
        store.create(&body(i), &[], None, at).map_err(io_error)?;
    }
    Ok(notes)
}

/// What a bench run's sandbox is seeded with: `notes` notes in `root` (`seed`), and with `draft_chars`, one dismissed
/// draft of that many characters (`draft_text`) in the drafts folder of the sandbox `root` is the notes folder of
/// (`sandbox_drafts`). Returns that drafts folder. Everything is checked before anything is written: a `root` outside a
/// sandbox, or either folder holding anything, is refused.
///
/// The draft goes in through the store's draft writer (`Drafts::push`), a new note's, dismissed `DRAFT_AHEAD` after
/// `now`: each of the bench's show, type and hide cycles dismisses a draft of its own, and ⌥⌘Z restores the newest.
pub fn seed_sandbox(root: &Path, notes: usize, draft_chars: Option<usize>, now: DateTime<FixedOffset>) -> io::Result<Option<PathBuf>> {
    let drafts = draft_chars.map(|_| sandbox_drafts(root)).transpose()?;
    new_or_empty(root)?;
    if let Some(dir) = &drafts {
        new_or_empty(dir)?;
    }
    seed(root, notes)?;
    if let (Some(dir), Some(chars)) = (&drafts, draft_chars) {
        // The limits (the settings' defaults) matter only to a prune, and this is the folder's one draft.
        Drafts::new(dir, 10, 7).push(&draft_text(chars), None, DraftMode::New, None, None, &[], now + DRAFT_AHEAD)?;
    }
    Ok(drafts)
}

/// How long after the seed the seeded draft is dismissed: well past a round, and short of the drafts' days, so no prune
/// takes it for a clock that jumped.
const DRAFT_AHEAD: TimeDelta = TimeDelta::days(1);

/// The drafts folder of the sandbox whose notes folder is `root` (`<sandbox>/notes`), where the app launched there
/// keeps its drafts: `local::data_home` with the sandbox's home, then `local::DRAFTS`. Refused unless `root` is a folder
/// named `notes` in a `notrino-bench.*` folder that holds `home`: the draft is written only inside a sandbox.
fn sandbox_drafts(root: &Path) -> io::Result<PathBuf> {
    let refused = || {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} isn't a sandbox's notes folder (notes beside home in a notrino-bench.* folder); a draft is seeded only there", root.display()),
        )
    };
    let sandbox = root.parent().filter(|_| root.file_name().is_some_and(|n| n == "notes")).ok_or_else(refused)?;
    let named = sandbox.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("notrino-bench."));
    if !named || !sandbox.join("home").is_dir() {
        return Err(refused());
    }
    let home = sandbox.join("home");
    // `local::data_home` under that home: on Windows the app's home is NOTRINO_HOME (`places`'s override), on the Mac
    // HOME, whose `Library/Application Support` is the system's data folder.
    let data = if cfg!(windows) {
        places::overridden(Kind::DataLocal, Some(home.as_os_str())).ok_or_else(refused)?
    } else {
        home.join("Library").join("Application Support")
    };
    Ok(data.join("Notrino").join(notrino_core::local::DRAFTS))
}

/// `chars` characters in lines of 60, the line break included, each with a `**bold**` word, a `#tag` and one misspelled
/// word, and numbered so that no two are alike. A length that isn't a multiple of 60 cuts the last line short.
fn draft_text(chars: usize) -> String {
    let mut text = String::with_capacity(chars + 60);
    let mut i = 0;
    while text.len() < chars {
        // 59 characters and the break.
        text.push_str(&format!("{:05} has a **bold** word, a #bench tag and one wrold in it\n", (i + 1) % 100_000));
        i += 1;
    }
    // ASCII only: a byte is a character.
    text.truncate(chars);
    text
}

/// Nothing is written into a folder that holds anything: `dir` must be missing or empty.
fn new_or_empty(dir: &Path) -> io::Result<()> {
    match std::fs::read_dir(dir) {
        Ok(mut entries) => match entries.next() {
            Some(_) => Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("{} already has something in it; seed writes only into a new or empty folder", dir.display()),
            )),
            None => Ok(()),
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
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

    /// A sandbox as bench.sh and handcheck.ps1 make it: a `notrino-bench.*` folder holding `home` and an empty `notes`.
    fn sandbox() -> (tempfile::TempDir, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let sb = d.path().join("notrino-bench.test");
        std::fs::create_dir_all(sb.join("home")).unwrap();
        std::fs::create_dir_all(sb.join("notes")).unwrap();
        (d, sb)
    }

    /// Where the app in sandbox `sb` keeps its drafts.
    fn app_drafts(sb: &Path) -> PathBuf {
        // Joined a part at a time, so that on Windows the path reads as the seeder's does.
        let data = if cfg!(windows) { sb.join("home").join("AppData").join("Local") } else { sb.join("home").join("Library").join("Application Support") };
        data.join("Notrino").join(notrino_core::local::DRAFTS)
    }

    #[test]
    fn seed_writes_a_draft_the_store_lists() {
        let (_d, sb) = sandbox();
        let now = chrono::Local::now().fixed_offset();
        let dir = seed_sandbox(&sb.join("notes"), 2, Some(600), now).unwrap();
        assert_eq!(dir.as_deref(), Some(app_drafts(&sb).as_path()));
        assert_eq!(names(&sb.join("notes")).len(), 2, "the notes too");
        let listed = notrino_core::drafts::Drafts::new(&app_drafts(&sb), 10, 7).list().unwrap();
        assert_eq!(listed.len(), 1);
        let draft = &listed[0];
        assert_eq!(draft.text.chars().count(), 600);
        // Lines of 60 characters, the break included, each with a bold word, a tag and one misspelled word.
        let lines: Vec<&str> = draft.text.split_inclusive('\n').collect();
        assert_eq!(lines.len(), 10);
        for line in &lines {
            assert_eq!(line.chars().count(), 60, "{line:?}");
            assert!(line.ends_with('\n') && line.contains(" **bold** ") && line.contains(" #bench ") && line.contains(" wrold "), "{line:?}");
        }
        assert_ne!(lines[0], lines[1], "each line its own");
        // A new note's, newer than any the round's cycles dismiss: ⌥⌘Z restores the newest.
        assert!(draft.target.is_none() && draft.dismissed_at > now);
    }

    #[test]
    fn a_draft_is_seeded_only_beside_a_sandboxs_empty_notes_and_into_an_empty_drafts_folder() {
        let now = chrono::Local::now().fixed_offset();
        // Not a sandbox's notes folder: refused, nothing written.
        let plain = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(plain.path().join("home")).unwrap();
        let before = tree(plain.path());
        let e = seed_sandbox(&plain.path().join("notes"), 3, Some(600), now).unwrap_err();
        assert!(e.to_string().contains("sandbox"), "{e}");
        assert_eq!(tree(plain.path()), before);
        let (_d, sb) = sandbox();
        std::fs::remove_dir(sb.join("home")).unwrap();
        assert!(seed_sandbox(&sb.join("notes"), 3, Some(600), now).is_err(), "a sandbox without its home");
        assert!(names(&sb.join("notes")).is_empty());
        // A drafts folder that holds anything: refused before the notes are written.
        let (_d, sb) = sandbox();
        std::fs::create_dir_all(app_drafts(&sb)).unwrap();
        std::fs::write(app_drafts(&sb).join("draft.md"), "mine\n").unwrap();
        let before = tree(&sb);
        let e = seed_sandbox(&sb.join("notes"), 3, Some(600), now).unwrap_err();
        assert!(e.to_string().contains(&app_drafts(&sb).display().to_string()), "{e}");
        assert_eq!(tree(&sb), before);
        // Without a draft, the notes alone, anywhere seed takes them.
        assert_eq!(seed_sandbox(&plain.path().join("notes"), 3, None, now).unwrap(), None);
        assert_eq!(names(&plain.path().join("notes")).len(), 3);
    }
}
