use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use chrono::{DateTime, Duration, FixedOffset, Local, SecondsFormat, Utc};
use ulid::Ulid;

use crate::frontmatter::{self, Document, FrontMatter};
use crate::fsutil::atomic_write;
use crate::note::NoteRef;
use crate::store::PictureSource;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DraftMode {
    New,
    Append,
    Edit,
}

impl DraftMode {
    fn as_str(self) -> &'static str {
        match self {
            DraftMode::New => "new",
            DraftMode::Append => "append",
            DraftMode::Edit => "edit",
        }
    }
    fn parse(s: &str) -> Option<DraftMode> {
        match s {
            "new" => Some(DraftMode::New),
            "append" => Some(DraftMode::Append),
            "edit" => Some(DraftMode::Edit),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Draft {
    pub id: Ulid,
    pub text: String,
    pub target: Option<NoteRef>,
    pub mode: DraftMode,
    pub base_hash: Option<String>,
    pub dismissed_at: DateTime<FixedOffset>,
    pub has_screenshot: bool,
    /// The pictures it holds, in order. A pasted one is listed without its bytes (`Taken` and `Restored` carry them).
    pub pictures: Vec<PictureSource>,
}

/// What `Drafts::take` removed: the dismissed draft, its screenshot PNG and its pictures (pasted ones with their bytes),
/// all read before its folder went.
#[derive(Clone, Debug)]
pub struct Taken {
    pub draft: Draft,
    pub png: Option<Vec<u8>>,
    pub pictures: Vec<PictureSource>,
}

/// What `Drafts::restore` did: the dismissed draft it made the current draft, its screenshot PNG (read before its folder
/// went), its pictures, and the dismissed draft it made of the current draft that was there (`set_aside`), if it had to.
#[derive(Clone, Debug)]
pub struct Restored {
    pub draft: Draft,
    pub png: Option<Vec<u8>>,
    /// Its pictures, pasted ones with their bytes.
    pub pictures: Vec<PictureSource>,
    pub set_aside: Option<Ulid>,
}

struct Parsed {
    text: String,
    target: Option<NoteRef>,
    mode: DraftMode,
    base_hash: Option<String>,
    dismissed_at: Option<DateTime<FixedOffset>>,
    pictures: Vec<PictureSource>,
}

/// The folder in a draft's folder that holds its pasted pictures.
const PICTURES: &str = "pictures";

/// A pasted picture's entry in `draft.md`: `pictures/pasted-N.<ext>`.
fn pasted_entry(n: usize, ext: &str) -> String {
    format!("{PICTURES}/pasted-{n}.{ext}")
}

/// `ext` cut to letters and digits, so it can't leave the pictures folder.
fn safe_ext(ext: &str) -> String {
    let e: String = ext.chars().filter(char::is_ascii_alphanumeric).collect();
    if e.is_empty() {
        "bin".to_string()
    } else {
        e
    }
}

/// A pasted picture's entry in `draft.md` and its bytes.
type PastedFile = (String, Arc<Vec<u8>>);

/// The `pictures:` entries for `pictures`, and the pasted data each pasted one is written as (its entry and bytes).
/// Pasted numbers start after `taken` (the pasted pictures a draft holds already).
fn picture_entries(pictures: &[PictureSource], taken: usize) -> (Vec<String>, Vec<PastedFile>) {
    let (mut entries, mut files, mut n) = (Vec::new(), Vec::new(), taken);
    for p in pictures {
        match p {
            PictureSource::File(path) => entries.push(path.to_string_lossy().into_owned()),
            PictureSource::Pasted { bytes, ext } => {
                n += 1;
                let entry = pasted_entry(n, &safe_ext(ext));
                files.push((entry.clone(), bytes.clone()));
                entries.push(entry);
            }
            // A draft keeps a screenshot as a pasted png.
            PictureSource::Screenshot { png, .. } => {
                n += 1;
                let entry = pasted_entry(n, "png");
                files.push((entry.clone(), Arc::new(png.to_vec())));
                entries.push(entry);
            }
        }
    }
    (entries, files)
}

/// What `draft.md` lists for one entry: a pasted picture (no bytes read) or a file. A pasted entry that names anything but
/// a file in the pictures folder is dropped.
fn parse_picture(entry: &str) -> Option<PictureSource> {
    let Some(name) = entry.strip_prefix("pictures/") else { return Some(PictureSource::File(PathBuf::from(entry))) };
    let (_, ext) = name.rsplit_once('.')?;
    let plain = !name.is_empty() && !name.contains(['/', '\\']) && name != "." && name != "..";
    plain.then(|| PictureSource::Pasted { bytes: Arc::new(Vec::new()), ext: ext.to_string() })
}

/// The `pictures:` entries of a `draft.md`, as written.
fn raw_entries(raw: &str) -> Vec<String> {
    frontmatter::parse(raw).ok().and_then(|d| d.fm).map(|fm| fm.get_list("pictures")).unwrap_or_default()
}

/// The pictures draft folder `folder` lists, each pasted one's bytes read from the file its entry names (never by
/// position). An entry that names nothing in the pictures folder, or a pasted file that is gone or can't be read, is
/// skipped (logged), so a damaged entry never keeps the draft from being taken or restored.
fn read_pictures(folder: &Path) -> io::Result<Vec<PictureSource>> {
    let Some(raw) = read_if_there(&folder.join("draft.md"))? else { return Ok(Vec::new()) };
    let mut out = Vec::new();
    for entry in raw_entries(&raw) {
        match parse_picture(&entry) {
            Some(PictureSource::Pasted { ext, .. }) => match fs::read(folder.join(&entry)) {
                Ok(bytes) => out.push(PictureSource::Pasted { bytes: Arc::new(bytes), ext }),
                Err(e) => log::warn!("a draft's pasted picture {entry} is skipped: {e}"),
            },
            Some(file) => out.push(file),
            None => log::warn!("a draft's picture entry {entry:?} is skipped"),
        }
    }
    Ok(out)
}

/// The highest `N` of the `pasted-N.<ext>` names among `entries` and the files in draft folder `folder`'s pictures
/// folder: new pasted pictures are numbered after it.
fn last_pasted_number(folder: &Path, entries: &[String]) -> usize {
    let number = |name: &str| name.strip_prefix("pasted-")?.split('.').next()?.parse::<usize>().ok();
    let listed = entries.iter().filter_map(|e| number(e.strip_prefix("pictures/")?));
    let on_disk = fs::read_dir(folder.join(PICTURES)).into_iter().flatten().flatten().filter_map(|e| number(&e.file_name().to_string_lossy()));
    listed.chain(on_disk).max().unwrap_or(0)
}

/// Writes the pasted data `files` (from `picture_entries`) into draft folder `folder`.
fn write_pasted(folder: &Path, files: &[PastedFile]) -> io::Result<()> {
    if files.is_empty() {
        return Ok(());
    }
    fs::create_dir_all(folder.join(PICTURES))?;
    for (entry, bytes) in files {
        atomic_write(&folder.join(entry), bytes)?;
    }
    Ok(())
}

/// The current draft handed over to be written (`Drafts::hand_current`, `hand_clear`), until the draft writer writes it
/// (`Drafts::write_handed`) or a newer write takes its place.
enum Handed {
    Text { text: String, target: Option<NoteRef>, mode: DraftMode, base_hash: Option<String> },
    Clear,
}

/// All mutations are serialized by `lock`, so concurrent autosave / dismiss / save
/// (separate IPC threads) can't interleave a read-modify-clear with a newer write.
pub struct Drafts {
    dir: PathBuf,
    /// Atomics, so the settings window can change them through a shared `Drafts`.
    keep: AtomicUsize,
    days: AtomicU32,
    lock: Mutex<()>,
    /// What was handed over and not yet written: only the latest. Lock order: `lock`, then this, wherever both are held;
    /// a handover takes this alone, and nothing takes `lock` while holding it.
    handed: Mutex<Option<Handed>>,
    /// The entry `park` set aside, until it is unparked (`unpark`, by its id), taken or restored, or another park
    /// replaces it: the limit leaves it out (`prune_locked`: it neither counts nor goes), and so do the app's lists
    /// (`parked`). Not kept on disk: after a relaunch it is an ordinary entry. Lock order: `lock`, then this; nothing
    /// takes `lock` while holding it.
    parked: Mutex<Option<Ulid>>,
    /// The holds alive (`hold_writes`), and the wake as each one drops.
    #[cfg(any(test, feature = "test-seams"))]
    holds: (Mutex<usize>, std::sync::Condvar),
}

/// A hold on the current draft's writes (`Drafts::hold_writes`): it ends when this drops, on any thread.
#[cfg(any(test, feature = "test-seams"))]
#[must_use = "the hold ends when it drops"]
pub struct DraftHold {
    drafts: Arc<Drafts>,
}

#[cfg(any(test, feature = "test-seams"))]
impl Drop for DraftHold {
    fn drop(&mut self) {
        let (n, freed) = &self.drafts.holds;
        *n.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
        freed.notify_all();
    }
}

fn render_draft(text: &str, target: Option<&NoteRef>, mode: DraftMode, base_hash: Option<&str>, dismissed_at: Option<DateTime<FixedOffset>>, pictures: &[String]) -> String {
    let mut fm = FrontMatter::new_empty();
    if let Some(t) = target {
        fm.set_scalar("target_id", &t.id.to_string());
        fm.set_scalar("target_path", &t.rel_path.to_string_lossy());
    }
    fm.set_scalar("mode", mode.as_str());
    if let Some(h) = base_hash {
        fm.set_scalar("base_hash", h);
    }
    if let Some(d) = dismissed_at {
        fm.set_scalar("dismissed_at", &d.to_rfc3339_opts(SecondsFormat::Secs, true));
    }
    if !pictures.is_empty() {
        fm.set_flow_list("pictures", pictures);
    }
    frontmatter::render(&Document { fm: Some(fm), body: text.to_string() })
}

fn parse_draft(raw: &str) -> Parsed {
    let plain = |text: String| Parsed { text, target: None, mode: DraftMode::New, base_hash: None, dismissed_at: None, pictures: Vec::new() };
    let Ok(doc) = frontmatter::parse(raw) else { return plain(raw.to_string()) };
    let Some(fm) = &doc.fm else { return plain(doc.body) };
    let target = match (fm.get_str("target_id").and_then(|s| s.parse().ok()), fm.get_str("target_path")) {
        (Some(id), Some(p)) => Some(NoteRef { id, rel_path: PathBuf::from(p) }),
        _ => None,
    };
    let default_mode = if target.is_some() { DraftMode::Append } else { DraftMode::New };
    let mode = fm.get_str("mode").and_then(|m| DraftMode::parse(&m)).unwrap_or(default_mode);
    let base_hash = fm.get_str("base_hash");
    let dismissed_at = fm.get_str("dismissed_at").and_then(|s| DateTime::parse_from_rfc3339(&s).ok());
    let pictures = fm.get_list("pictures").iter().filter_map(|e| parse_picture(e)).collect();
    Parsed { text: doc.body, target, mode, base_hash, dismissed_at, pictures }
}

impl Drafts {
    pub fn new(hidden_dir: &Path, keep: usize, days: u32) -> Drafts {
        Drafts {
            dir: hidden_dir.to_path_buf(),
            keep: AtomicUsize::new(keep),
            days: AtomicU32::new(days),
            lock: Mutex::new(()),
            handed: Mutex::new(None),
            parked: Mutex::new(None),
            #[cfg(any(test, feature = "test-seams"))]
            holds: Default::default(),
        }
    }

    /// For the stall tests: until the hold drops, `save_current` and `write_handed` wait before they take the drafts
    /// lock, as a draft write on a disk that stopped answering would.
    #[cfg(any(test, feature = "test-seams"))]
    pub fn hold_writes(self: &Arc<Self>) -> DraftHold {
        *self.holds.0.lock().unwrap_or_else(|e| e.into_inner()) += 1;
        DraftHold { drafts: self.clone() }
    }

    /// Waits while a hold is alive (`hold_writes`).
    #[cfg(any(test, feature = "test-seams"))]
    fn wait_while_held(&self) {
        let (n, freed) = &self.holds;
        drop(freed.wait_while(n.lock().unwrap_or_else(|e| e.into_inner()), |n| *n > 0).unwrap_or_else(|e| e.into_inner()));
    }

    /// How many dismissed drafts to keep, and for how many days; applies from the next prune.
    pub fn set_limits(&self, keep: usize, days: u32) {
        self.keep.store(keep, Ordering::Relaxed);
        self.days.store(days, Ordering::Relaxed);
    }

    fn guard(&self) -> MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn parked_slot(&self) -> MutexGuard<'_, Option<Ulid>> {
        self.parked.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The entry parked (`park`), if one is.
    pub fn parked(&self) -> Option<Ulid> {
        *self.parked_slot()
    }

    /// The parked entry is an ordinary one again, if it is `id`'s: a later park replaced it otherwise, and that one
    /// stays parked. True when it was. Takes only the parked slot, never the drafts lock.
    pub fn unpark(&self, id: Ulid) -> bool {
        self.parked_slot().take_if(|p| *p == id).is_some()
    }

    fn current_path(&self) -> PathBuf {
        self.dir.join("draft.md")
    }

    fn drafts_dir(&self) -> PathBuf {
        self.dir.join("drafts")
    }

    /// Writes `text` as the current draft. What was handed and not yet written goes unwritten: this is newer.
    pub fn save_current(&self, text: &str, target: Option<&NoteRef>, mode: DraftMode, base_hash: Option<&str>) -> io::Result<()> {
        #[cfg(any(test, feature = "test-seams"))]
        self.wait_while_held();
        let _g = self.guard();
        self.slot().take();
        self.save_current_locked(text, target, mode, base_hash)
    }

    fn save_current_locked(&self, text: &str, target: Option<&NoteRef>, mode: DraftMode, base_hash: Option<&str>) -> io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        atomic_write(&self.current_path(), render_draft(text, target, mode, base_hash, None, &[]).as_bytes())
    }

    /// Clears the current draft. What was handed and not yet written goes unwritten: this is newer.
    pub fn clear_current(&self) -> io::Result<()> {
        let _g = self.guard();
        self.slot().take();
        self.clear_current_locked()
    }

    /// Clears the current draft only when it holds `text` (surrounding whitespace aside), as one step: a save clears its
    /// own text's draft, never newer text typed while it ran. True when it cleared one. What was handed is written first,
    /// so it is what is compared, as are the current draft's other reads (`dismiss_current`, `restore`, `count`).
    pub fn clear_current_if(&self, text: &str) -> io::Result<bool> {
        let _g = self.guard();
        self.settle_locked()?;
        let raw = match fs::read_to_string(self.current_path()) {
            Ok(s) => s,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e),
        };
        if parse_draft(&raw).text.trim() != text.trim() {
            return Ok(false);
        }
        self.clear_current_locked()?;
        Ok(true)
    }

    /// The handed slot (`Drafts::handed`). Taken alone by a handover; inside the drafts lock everywhere else.
    fn slot(&self) -> MutexGuard<'_, Option<Handed>> {
        self.handed.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Hands `text` over to be written as the current draft by the draft writer (`write_handed`), in place of what was
    /// handed before. Memory only: it takes the handed slot's lock alone, so it never waits on a draft write. Until it is
    /// written, a read of the current draft writes it first, so it sees it (`settle_locked`).
    pub fn hand_current(&self, text: &str, target: Option<&NoteRef>, mode: DraftMode, base_hash: Option<&str>) {
        *self.slot() = Some(Handed::Text { text: text.to_string(), target: target.cloned(), mode, base_hash: base_hash.map(str::to_string) });
    }

    /// Hands over a clear of the current draft, as `hand_current` hands text.
    pub fn hand_clear(&self) {
        *self.slot() = Some(Handed::Clear);
    }

    /// Writes what is handed (`hand_current`, `hand_clear`) as the current draft (`atomic_write`, full sync), or clears
    /// it, under the drafts lock. True when something was handed. It waits while a test holds draft writes
    /// (`hold_writes`), before it takes the lock.
    pub fn write_handed(&self) -> io::Result<bool> {
        #[cfg(any(test, feature = "test-seams"))]
        self.wait_while_held();
        let _g = self.guard();
        self.settle_locked()
    }

    /// Under the drafts lock: writes what is handed, if anything (`write_handed`); true when something was. One that
    /// can't be written is handed again, unless newer was handed meanwhile: it stays in memory until it is written or
    /// replaced, and the error returns.
    fn settle_locked(&self) -> io::Result<bool> {
        let Some(handed) = self.slot().take() else { return Ok(false) };
        let wrote = match &handed {
            Handed::Text { text, target, mode, base_hash } => self.save_current_locked(text, target.as_ref(), *mode, base_hash.as_deref()),
            Handed::Clear => self.clear_current_locked(),
        };
        if let Err(e) = wrote {
            self.slot().get_or_insert(handed);
            return Err(e);
        }
        Ok(true)
    }

    fn clear_current_locked(&self) -> io::Result<()> {
        let path = self.current_path();
        match fs::remove_file(&path) {
            // Not there: nothing to clear. Unless a file holds the drafts folder's name: Windows says "not found" where
            // Unix says "not a directory", and either way the clear is refused.
            Err(e) if e.kind() == io::ErrorKind::NotFound && !under_a_file(&path) => Ok(()),
            r => r,
        }
    }

    /// Makes the current draft a dismissed one (blank, it just goes). What was handed is written first: it is the
    /// current draft dismissed.
    pub fn dismiss_current(&self, now: DateTime<FixedOffset>) -> io::Result<Option<Draft>> {
        let _g = self.guard();
        self.settle_locked()?;
        self.dismiss_current_locked(now)
    }

    /// Stores `text` as the current draft and dismisses it, as one step (no other draft
    /// write can land in between). Whitespace-only text just clears the current draft. What was handed and not yet
    /// written goes unwritten: this is newer.
    #[allow(clippy::too_many_arguments)]
    pub fn save_and_dismiss(&self, text: &str, target: Option<&NoteRef>, mode: DraftMode, base_hash: Option<&str>, screenshot: Option<&[u8]>, pictures: &[PictureSource], now: DateTime<FixedOffset>) -> io::Result<Option<Draft>> {
        let _g = self.guard();
        self.slot().take();
        if text.trim().is_empty() && screenshot.is_none() && pictures.is_empty() {
            self.clear_current_locked()?;
            return Ok(None);
        }
        self.save_current_locked(text, target, mode, base_hash)?;
        self.dismiss_locked(now, screenshot, pictures)
    }

    /// Keeps `text` as a dismissed entry and clears the current draft, as one step, for a draft being set aside to
    /// come back (the panel's Discard): the entry is parked (`parked`), in place of any parked before. Unlike a dismiss
    /// it never prunes, and while parked the limit never counts it: the entry is the one thing the caller may take
    /// back, and no old draft is lost to making it. What was handed and not yet written goes unwritten: this is newer.
    /// Blank text with no screenshot and no pictures keeps nothing: it clears the current draft.
    pub fn park(&self, text: &str, screenshot: Option<&[u8]>, pictures: &[PictureSource], now: DateTime<FixedOffset>) -> io::Result<Option<Draft>> {
        let _g = self.guard();
        self.slot().take();
        if text.trim().is_empty() && screenshot.is_none() && pictures.is_empty() {
            self.clear_current_locked()?;
            return Ok(None);
        }
        let d = self.push_locked(text.to_string(), None, DraftMode::New, None, screenshot, pictures, now)?;
        self.clear_current_locked()?;
        *self.parked_slot() = Some(d.id);
        Ok(Some(d))
    }

    fn dismiss_current_locked(&self, now: DateTime<FixedOffset>) -> io::Result<Option<Draft>> {
        self.dismiss_locked(now, None, &[])
    }

    fn dismiss_locked(&self, now: DateTime<FixedOffset>, screenshot: Option<&[u8]>, pictures: &[PictureSource]) -> io::Result<Option<Draft>> {
        let raw = match fs::read_to_string(self.current_path()) {
            Ok(s) => s,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let Parsed { text, target, mode, base_hash, .. } = parse_draft(&raw);
        if text.trim().is_empty() && screenshot.is_none() && pictures.is_empty() {
            self.clear_current_locked()?;
            return Ok(None);
        }
        let d = self.push_locked(text, target, mode, base_hash, screenshot, pictures, now)?;
        self.clear_current_locked()?;
        self.prune_locked(now, Some(d.id))?;
        Ok(Some(d))
    }

    /// Adds a dismissed-draft entry directly, leaving the current draft untouched.
    /// Blank text with no screenshot and no pictures is a no-op.
    #[allow(clippy::too_many_arguments)]
    pub fn push(&self, text: &str, target: Option<&NoteRef>, mode: DraftMode, base_hash: Option<&str>, screenshot: Option<&[u8]>, pictures: &[PictureSource], now: DateTime<FixedOffset>) -> io::Result<Option<Draft>> {
        let _g = self.guard();
        if text.trim().is_empty() && screenshot.is_none() && pictures.is_empty() {
            return Ok(None);
        }
        let d = self.push_locked(text.to_string(), target.cloned(), mode, base_hash.map(str::to_string), screenshot, pictures, now)?;
        self.prune_locked(now, Some(d.id))?;
        Ok(Some(d))
    }

    #[allow(clippy::too_many_arguments)]
    fn push_locked(&self, text: String, target: Option<NoteRef>, mode: DraftMode, base_hash: Option<String>, screenshot: Option<&[u8]>, pictures: &[PictureSource], now: DateTime<FixedOffset>) -> io::Result<Draft> {
        let id = Ulid::from_datetime(now.with_timezone(&Utc).into());
        let folder = self.drafts_dir().join(id.to_string());
        fs::create_dir_all(&folder)?;
        // PNG and pasted pictures first: a draft entry never references a missing file.
        if let Some(png) = screenshot {
            atomic_write(&folder.join("screen.png"), png)?;
        }
        let (entries, files) = picture_entries(pictures, 0);
        write_pasted(&folder, &files)?;
        atomic_write(&folder.join("draft.md"), render_draft(&text, target.as_ref(), mode, base_hash.as_deref(), Some(now), &entries).as_bytes())?;
        let pictures = entries.iter().filter_map(|e| parse_picture(e)).collect();
        Ok(Draft { id, text, target, mode, base_hash, dismissed_at: now, has_screenshot: screenshot.is_some(), pictures })
    }

    pub fn recover_on_launch(&self, now: DateTime<FixedOffset>) -> io::Result<Option<Draft>> {
        self.dismiss_current(now)
    }

    /// Dismissed drafts, newest first. One without a dismissal time is dated by its id, on this computer's clock.
    pub fn list(&self) -> io::Result<Vec<Draft>> {
        let mut out = Vec::new();
        for (id, folder, raw) in entries(&self.drafts_dir())? {
            let Parsed { text, target, mode, base_hash, dismissed_at: at, pictures } = parse_draft(&raw);
            let dismissed_at = at.unwrap_or_else(|| DateTime::<Local>::from(id.datetime()).fixed_offset());
            let has_screenshot = folder.join("screen.png").is_file();
            out.push(Draft { id, text, target, mode, base_hash, dismissed_at, has_screenshot, pictures });
        }
        out.sort_by(|a, b| (b.dismissed_at, b.id).cmp(&(a.dismissed_at, a.id)));
        Ok(out)
    }

    /// How many drafts there are: the dismissed ones `list` gives, and the current one when it has text (what was
    /// handed is written first, so it counts).
    pub fn count(&self) -> io::Result<usize> {
        let _g = self.guard();
        self.settle_locked()?;
        let current = match fs::read_to_string(self.current_path()) {
            Ok(raw) => !parse_draft(&raw).text.trim().is_empty(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => false,
            Err(e) => return Err(e),
        };
        Ok(self.list()?.len() + usize::from(current))
    }

    /// Returns the draft, its screenshot PNG and its pictures (read before the folder is removed). Taken, it is parked
    /// no more.
    pub fn take(&self, id: Ulid) -> io::Result<Option<Taken>> {
        let _g = self.guard();
        let Some(found) = self.list()?.into_iter().find(|d| d.id == id) else { return Ok(None) };
        let folder = self.drafts_dir().join(id.to_string());
        let png = screenshot(&folder)?;
        let pictures = read_pictures(&folder)?;
        fs::remove_dir_all(folder)?;
        self.unpark(id);
        Ok(Some(Taken { draft: found, png, pictures }))
    }

    /// Adds `png` as dismissed draft `id`'s screenshot (a screenshot that came back after its draft was kept without
    /// it). False, with nothing written, when there is no such draft or it has a screenshot already.
    pub fn attach_screenshot(&self, id: Ulid, png: &[u8]) -> io::Result<bool> {
        let _g = self.guard();
        let folder = self.drafts_dir().join(id.to_string());
        if !folder.join("draft.md").is_file() || fs::symlink_metadata(folder.join("screen.png")).is_ok() {
            return Ok(false);
        }
        atomic_write(&folder.join("screen.png"), png)?;
        Ok(true)
    }

    /// Adds `pictures` after those dismissed draft `id` holds (pictures that came back after its draft was kept without
    /// them). False, with nothing written, when there is no such draft.
    pub fn attach_pictures(&self, id: Ulid, pictures: &[PictureSource]) -> io::Result<bool> {
        let _g = self.guard();
        let folder = self.drafts_dir().join(id.to_string());
        let Some(raw) = read_if_there(&folder.join("draft.md"))? else { return Ok(false) };
        let Parsed { text, target, mode, base_hash, dismissed_at, .. } = parse_draft(&raw);
        // The entries already there stay as written; the new pasted ones are numbered after the last.
        let mut entries = raw_entries(&raw);
        let (added, written) = picture_entries(pictures, last_pasted_number(&folder, &entries));
        entries.extend(added);
        write_pasted(&folder, &written)?;
        atomic_write(&folder.join("draft.md"), render_draft(&text, target.as_ref(), mode, base_hash.as_deref(), dismissed_at, &entries).as_bytes())?;
        Ok(true)
    }

    /// Makes dismissed draft `id` the current draft again, as one step under the drafts lock, in an order that never
    /// leaves its text in neither place:
    /// 1. A current draft with text whose content (text, target, mode, base hash) differs is pushed as a draft
    ///    dismissed `now` first (`Restored::set_aside`): the text being typed is never overwritten.
    /// 2. The entry is written as the current draft, with its target, mode and base hash.
    /// 3. Only then does it leave the list (`remove_entry`): its folder is renamed aside, then removed. Once renamed the
    ///    restore is done: a removal that fails after it is only logged.
    ///
    /// An error at any step before that returns it: what was done stays (at worst the text is both current and listed).
    /// `None` when there is no such entry. Nothing is pruned: the history's size is as it was. `take` is for discarding.
    /// What was handed is written first, so step 1 sees it as the current draft. Restored, the entry is parked no more.
    pub fn restore(&self, id: Ulid, now: DateTime<FixedOffset>) -> io::Result<Option<Restored>> {
        let _g = self.guard();
        self.settle_locked()?;
        let Some(draft) = self.list()?.into_iter().find(|d| d.id == id) else { return Ok(None) };
        let folder = self.drafts_dir().join(id.to_string());
        let png = screenshot(&folder)?;
        let pictures = read_pictures(&folder)?;
        let content = |text: &str, target: Option<&NoteRef>, mode, hash: Option<&str>| render_draft(text, target, mode, hash, None, &[]);
        let mine = content(&draft.text, draft.target.as_ref(), draft.mode, draft.base_hash.as_deref());
        let set_aside = match read_if_there(&self.current_path())?.map(|raw| parse_draft(&raw)) {
            Some(cur) if !cur.text.trim().is_empty() && content(&cur.text, cur.target.as_ref(), cur.mode, cur.base_hash.as_deref()) != mine => {
                Some(self.push_locked(cur.text, cur.target, cur.mode, cur.base_hash, None, &[], now)?.id)
            }
            _ => None,
        };
        self.save_current_locked(&draft.text, draft.target.as_ref(), draft.mode, draft.base_hash.as_deref())?;
        remove_entry(&folder)?;
        self.unpark(id);
        Ok(Some(Restored { draft, png, pictures, set_aside }))
    }

    pub fn prune(&self, now: DateTime<FixedOffset>) -> io::Result<()> {
        let _g = self.guard();
        self.prune_locked(now, None)
    }

    /// Keeps the newest `keep` dismissed drafts (by dismissal time, then id), and of those, the ones dismissed within
    /// `days` of a reference read from the drafts' own times, so a clock that jumps costs nothing on the pass that sees
    /// it. Newest first as `t0 ≥ t1 ≥ …`, the reference is `t0`, or `t1` when `t0` is more than `days` after it (a lone
    /// draft far ahead: a clock jump looks the same as a long gap), and never later than `now` (drafts stamped in the
    /// future never age newer ones out). So a draft past `days` goes one dismissal later than its age alone says, and a
    /// clock that stays wrong ages drafts out from its second dismissal on.
    ///
    /// `kept` is the draft the push or dismissal calling this just wrote: it is never pruned. Dismissed with the clock
    /// behind the others' stamps it sorts last, past the newest `keep`; it then takes the place of the oldest of them, so
    /// the count still stays at `keep`.
    ///
    /// The parked entry (`park`) is left out before any of this: it neither counts nor goes.
    fn prune_locked(&self, now: DateTime<FixedOffset>, kept: Option<Ulid>) -> io::Result<()> {
        let (keep, days) = (self.keep.load(Ordering::Relaxed), Duration::days(self.days.load(Ordering::Relaxed) as i64));
        let parked = self.parked();
        let list: Vec<Draft> = self.list()?.into_iter().filter(|d| Some(d.id) != parked).collect();
        let reference = match list.as_slice() {
            [] => return Ok(()),
            [t0] => t0.dismissed_at,
            [t0, t1, ..] if t0.dismissed_at - t1.dismissed_at > days => t1.dismissed_at,
            [t0, ..] => t0.dismissed_at,
        };
        let cutoff = reference.min(now) - days;
        let late = kept.and_then(|k| list.iter().position(|d| d.id == k)).filter(|&i| i >= keep);
        let room = if late.is_some() { keep.saturating_sub(1) } else { keep };
        for (i, d) in list.into_iter().enumerate() {
            if Some(d.id) != kept && (i >= room || d.dismissed_at < cutoff) {
                fs::remove_dir_all(self.drafts_dir().join(d.id.to_string()))?;
            }
        }
        Ok(())
    }
}

/// Takes dismissed draft folder `folder` out of the list: it is renamed aside (to `.<id>.removing`, which no listing
/// reads) first, so a folder that can't be renamed (its `drafts` folder can't be written to) stays listed, whole, and
/// that is the error. Once renamed, the entry is out of the list whatever follows: a removal that then fails, part way
/// or not at all, is only logged and leaves the `.removing` folder behind, as a crash there would.
fn remove_entry(folder: &Path) -> io::Result<()> {
    let name = folder.file_name().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no folder name"))?.to_string_lossy();
    let aside = folder.with_file_name(format!(".{name}.removing"));
    fs::rename(folder, &aside)?;
    if let Err(e) = fs::remove_dir_all(&aside) {
        log::warn!("a restored draft's folder {} stays behind, out of the list: {e}", aside.display());
    }
    Ok(())
}

/// The dismissed drafts in `dir` (a hidden folder's `drafts`), as `Drafts::list` reads them: a folder named by its id
/// that holds a readable `draft.md`, given here with that folder and the file's text. A missing `dir` holds none.
fn entries(dir: &Path) -> io::Result<Vec<(Ulid, PathBuf, String)>> {
    let rd = match fs::read_dir(dir) {
        Ok(r) => r,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut out = Vec::new();
    for entry in rd {
        let entry = entry?;
        let Some(id) = entry.file_name().to_str().and_then(|s| s.parse::<Ulid>().ok()) else { continue };
        let Ok(raw) = fs::read_to_string(entry.path().join("draft.md")) else { continue };
        out.push((id, entry.path(), raw));
    }
    Ok(out)
}

/// The screenshot in draft folder `folder`, if it has one.
fn screenshot(folder: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::read(folder.join("screen.png")) {
        Ok(b) => Ok(Some(b)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// The file at `path`, `None` when there is none.
fn read_if_there(path: &Path) -> io::Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Moves every draft from one folder that holds drafts (`from_hidden`: a notes folder's hidden folder, or an older
/// version's) to another (`to_hidden`: this computer's drafts folder, or the hidden folder a `.jot` merges into) and
/// returns how many moved. A draft is what `Drafts` reads: `draft.md` (the current one) and each `drafts/<id>/` (a dismissed one,
/// with its `screen.png` and `pictures` folder when it has them). The same folder under two paths, or one without drafts, moves and removes
/// nothing: two paths to one folder on one volume are always recognized (`one_entry`); two mounts of one share only as
/// far as a file made through one shows through the other right away (`shows_through`), which is best effort, not a
/// guarantee (a client's cache can hide a file just made). A check that can't be made is an error, never "another
/// folder". Nothing is pruned and no target is rewritten (a draft for a note the new folder lacks restores through the
/// "note is gone" path).
///
/// A dismissed draft keeps its id, or takes a new one from the same millisecond (so the order holds) when the new folder
/// has another draft under it. One the new folder already holds (a rerun after a crash or an error), with the same
/// `draft.md` (so the same dismissal time) and screenshot, is not moved again, only removed.
///
/// The current draft becomes the new folder's when that has none with text; when that is the same draft (a rerun), it is
/// only removed. Otherwise it arrives as a draft dismissed `now`, or, when the new folder's history has the same draft
/// (a rerun, or the same text kept there long ago), that entry is dismissed `now` instead: it is never left as an old
/// entry the next prune would take. A blank current draft is removed.
///
/// A source someone else removed meanwhile counts as moved: its copy stays. The first error returns; what moved stays
/// moved, and a rerun finishes the rest.
pub fn move_all(from_hidden: &Path, to_hidden: &Path, now: DateTime<FixedOffset>) -> io::Result<usize> {
    for hidden in [from_hidden, to_hidden] {
        clear_probes(hidden);
    }
    if one_entry(from_hidden, to_hidden) || shows_through(from_hidden, to_hidden)? {
        return Ok(0);
    }
    let (from_dir, to_dir) = (from_hidden.join("drafts"), to_hidden.join("drafts"));
    clear_moving(&to_dir)?;
    // The new folder's dismissed drafts (folder, `draft.md`), with each one that arrives.
    let mut there: Vec<(PathBuf, String)> = entries(&to_dir)?.into_iter().map(|(_, folder, raw)| (folder, raw)).collect();
    let mut moved = 0;
    for (id, src, raw) in entries(&from_dir)? {
        if holds(&there, &src, &raw)? {
            remove_source(&src, true)?;
            continue;
        }
        fs::create_dir_all(&to_dir)?;
        let dst = to_dir.join(free_id(&to_dir, id).to_string());
        relocate(&src, &dst, false)?;
        there.push((dst, raw));
        moved += 1;
    }
    Ok(moved + move_current(from_hidden, to_hidden, now, &there)?)
}

/// Whether `there` (dismissed drafts: folder, `draft.md`) holds the draft in folder `src` whose `draft.md` is `raw`: one
/// with the same `draft.md`, screenshot and pasted pictures, or none in both. `src` itself, under any path, never counts.
fn holds(there: &[(PathBuf, String)], src: &Path, raw: &str) -> io::Result<bool> {
    for (folder, text) in there {
        if text == raw && !one_entry(folder, src) && screenshot(folder)? == screenshot(src)? && pasted_files(folder)? == pasted_files(src)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The pasted pictures in draft folder `folder`, as (name, bytes) in name order.
fn pasted_files(folder: &Path) -> io::Result<Vec<(std::ffi::OsString, Vec<u8>)>> {
    let rd = match fs::read_dir(folder.join(PICTURES)) {
        Ok(r) => r,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut out = Vec::new();
    for entry in rd {
        let entry = entry?;
        out.push((entry.file_name(), fs::read(entry.path())?));
    }
    out.sort();
    Ok(out)
}

/// `move_all`'s current draft, given the new folder's dismissed drafts `there` (folder, `draft.md`): 1 when a new draft
/// arrived. Its text always ends up in the new folder as its current draft or as a draft dismissed `now`. When the source
/// then can't be removed, what was written in the new folder is taken back before the error returns (a failed take-back
/// is named in it too): the text stays where it was, and a later try (the move stays pending) finds no copy there that
/// the next launch's recovery would keep as one more history entry. Taking back removes a new current draft (a blank one
/// it replaced is not restored) or a new entry (an emptied `drafts` folder may stay), and restores a refreshed entry.
fn move_current(from_hidden: &Path, to_hidden: &Path, now: DateTime<FixedOffset>, there: &[(PathBuf, String)]) -> io::Result<usize> {
    let src = from_hidden.join("draft.md");
    let Some(raw) = read_if_there(&src)? else { return Ok(0) };
    let mine = parse_draft(&raw);
    if mine.text.trim().is_empty() {
        remove_source(&src, false)?;
        return Ok(0);
    }
    // A draft's content: everything but when it was dismissed.
    let content = |p: &Parsed| render_draft(&p.text, p.target.as_ref(), p.mode, p.base_hash.as_deref(), None, &[]);
    let key = content(&mine);
    let dismissed = render_draft(&mine.text, mine.target.as_ref(), mine.mode, mine.base_hash.as_deref(), Some(now), &[]);
    let dst = to_hidden.join("draft.md");
    type Undo<'a> = Box<dyn FnOnce() -> io::Result<()> + 'a>;
    let (moved, undo): (usize, Undo) = match read_if_there(&dst)?.map(|r| parse_draft(&r)).filter(|t| !t.text.trim().is_empty()) {
        None => {
            fs::create_dir_all(to_hidden)?;
            atomic_write(&dst, raw.as_bytes())?;
            (1, Box::new(|| fs::remove_file(&dst)))
        }
        Some(theirs) if content(&theirs) == key => (0, Box::new(|| Ok(()))),
        Some(_) => match there.iter().find(|(_, t)| content(&parse_draft(t)) == key) {
            Some((folder, was)) => {
                let file = folder.join("draft.md");
                atomic_write(&file, dismissed.as_bytes())?;
                (0, Box::new(move || atomic_write(&file, was.as_bytes())))
            }
            None => {
                let to_dir = to_hidden.join("drafts");
                let folder = to_dir.join(free_id(&to_dir, Ulid::from_datetime(now.with_timezone(&Utc).into())).to_string());
                fs::create_dir_all(&folder)?;
                atomic_write(&folder.join("draft.md"), dismissed.as_bytes())?;
                (1, Box::new(move || fs::remove_dir_all(&folder)))
            }
        },
    };
    if let Err(e) = remove_source(&src, false) {
        return Err(match undo() {
            Ok(()) => e,
            Err(u) => io::Error::new(e.kind(), format!("{e} (and taking back its copy in the new folder failed: {u})")),
        });
    }
    Ok(moved)
}

/// What a test runs at a point in a move, given a path (`BEFORE_REMOVE`, `BEFORE_LOOK`).
#[cfg(test)]
type Hook = Option<Box<dyn Fn(&Path)>>;

#[cfg(test)]
thread_local! {
    /// Runs just before a moved draft's source is removed (a test removes it first, as another app might).
    static BEFORE_REMOVE: std::cell::RefCell<Hook> = const { std::cell::RefCell::new(None) };
}

/// Removes a moved draft's source: a dismissed draft's folder, or (`folder` false) the current `draft.md`. One already
/// gone (someone else removed it meanwhile) is fine: its copy has arrived. One gone together with the folder it was in
/// (the old volume went away mid-move) is an error: nothing says it was removed.
fn remove_source(src: &Path, folder: bool) -> io::Result<()> {
    #[cfg(test)]
    BEFORE_REMOVE.with(|h| {
        if let Some(f) = h.borrow().as_ref() {
            f(src)
        }
    });
    match if folder { fs::remove_dir_all(src) } else { fs::remove_file(src) } {
        Err(e) if e.kind() == io::ErrorKind::NotFound && src.parent().is_some_and(|p| p.is_dir()) => Ok(()),
        r => r,
    }
}

/// Whether paths `a` and `b` name one file or folder: equal, equal once canonicalized, or (unix) on the same device with
/// the same inode, which also catches paths canonicalizing leaves apart (a firmlink such as `/System/Volumes/Data/...`).
pub(crate) fn one_entry(a: &Path, b: &Path) -> bool {
    a == b || matches!((fs::canonicalize(a), fs::canonicalize(b)), (Ok(x), Ok(y)) if x == y) || same_inode(a, b)
}

#[cfg(unix)]
fn same_inode(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    matches!((fs::metadata(a), fs::metadata(b)), (Ok(x), Ok(y)) if (x.dev(), x.ino()) == (y.dev(), y.ino()))
}

#[cfg(not(unix))]
fn same_inode(_: &Path, _: &Path) -> bool {
    false
}

/// A probe file's name starts with this (`shows_through`).
pub(crate) const PROBE: &str = ".move-check-";

/// Whether a file made in folder `b` shows up in folder `a`: one folder under two paths that `one_entry` leaves apart
/// (two mounts of one share have different devices). Best effort: `a` is looked at twice, a moment apart, and a mount
/// that shows a new file later than that answers `false`. The probe file is removed again. `false` when either is
/// missing or not a folder. Anything that leaves the answer unknown (a folder or the probe can't be looked at, or the
/// probe is gone from `b` by the last look: another machine's `clear_probes` may have taken it) is an error.
fn shows_through(a: &Path, b: &Path) -> io::Result<bool> {
    if !is_folder(a)? || !is_folder(b)? {
        return Ok(false);
    }
    let name = format!("{PROBE}{}", Ulid::new());
    let probe = b.join(&name);
    fs::OpenOptions::new().write(true).create_new(true).open(&probe)?;
    #[cfg(test)]
    BEFORE_LOOK.with(|h| {
        if let Some(f) = h.borrow().as_ref() {
            f(&probe)
        }
    });
    let seen = look_twice(&a.join(&name)).and_then(|seen| {
        if seen || there(&probe)? {
            Ok(seen)
        } else {
            Err(io::Error::new(io::ErrorKind::NotFound, "the same-folder check's probe file went away"))
        }
    });
    let _ = fs::remove_file(&probe);
    seen
}

/// `there`, asked again after a moment when the first answer is "not there".
fn look_twice(path: &Path) -> io::Result<bool> {
    if there(path)? {
        return Ok(true);
    }
    std::thread::sleep(std::time::Duration::from_millis(50));
    there(path)
}

/// Whether something is at `path` (a link itself counts); an error when that can't be told.
fn there(path: &Path) -> io::Result<bool> {
    #[cfg(test)]
    if let Some(kind) = LOOK_FAILS.with(|k| k.get()) {
        return Err(kind.into());
    }
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
thread_local! {
    /// Makes `there` fail with this kind (a test's flaky mount).
    static LOOK_FAILS: std::cell::Cell<Option<io::ErrorKind>> = const { std::cell::Cell::new(None) };
    /// Runs with the probe file just made, before `shows_through` looks for it (a test removes it, as another machine's
    /// `clear_probes` might).
    static BEFORE_LOOK: std::cell::RefCell<Hook> = const { std::cell::RefCell::new(None) };
}

/// Whether `path` is a folder: `false` when nothing is there or it is something else, an error when that can't be told.
fn is_folder(path: &Path) -> io::Result<bool> {
    match fs::metadata(path) {
        Ok(m) => Ok(m.is_dir()),
        Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => Ok(false),
        Err(e) => Err(e),
    }
}

/// Removes probe files left in `hidden` (a crash, or a removal that failed), as far as it can: one that stays is an empty
/// file nothing reads. One made in the last minute is left alone: it may be another running check's. So is one dated
/// later than now (another machine's clock is ahead): its age can't be told.
fn clear_probes(hidden: &Path) {
    let Ok(rd) = fs::read_dir(hidden) else { return };
    let recent = |id: Ulid| std::time::SystemTime::now().duration_since(id.datetime()).map_or(true, |age| age.as_secs() < 60);
    for entry in rd.flatten() {
        let name = entry.file_name();
        let Some(id) = name.to_str().and_then(|n| n.strip_prefix(PROBE)) else { continue };
        if !id.parse::<Ulid>().is_ok_and(recent) && entry.file_type().is_ok_and(|t| t.is_file()) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// `first`, or when `dir` has something by that name, an id from the same millisecond with fresh random bits that it
/// doesn't.
fn free_id(dir: &Path, first: Ulid) -> Ulid {
    let mut id = first;
    while fs::symlink_metadata(dir.join(id.to_string())).is_ok() {
        id = Ulid::from_datetime(first.datetime());
    }
    id
}

/// Removes the `.<id>.moving` folders in `dir` (copies a crash cut short: their sources are still there).
fn clear_moving(dir: &Path) -> io::Result<()> {
    let rd = match fs::read_dir(dir) {
        Ok(r) => r,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    for entry in rd {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') && name.ends_with(".moving") && entry.file_type()?.is_dir() {
            fs::remove_dir_all(entry.path())?;
        }
    }
    Ok(())
}

/// Moves draft folder `src` to `dst` (free, in a folder that exists): a rename, or when that fails (another volume) or
/// `copy` asks for it, a copy into `.<name>.moving` beside `dst` (each file synced), renamed to `dst`, then `src` is
/// removed. A crash mid-copy leaves only the `.moving` folder (`move_all` clears it); one after the rename leaves `src`
/// beside its copy (`move_all` then only removes it).
fn relocate(src: &Path, dst: &Path, copy: bool) -> io::Result<()> {
    if !copy && fs::rename(src, dst).is_ok() {
        return Ok(());
    }
    let name = dst.file_name().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no folder name"))?.to_string_lossy();
    let part = dst.with_file_name(format!(".{name}.moving"));
    match fs::remove_dir_all(&part) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    copy_dir(src, &part)?;
    fs::rename(&part, dst)?;
    remove_source(src, true)
}

/// True when the folder `path` goes in is a file.
fn under_a_file(path: &Path) -> bool {
    path.parent().is_some_and(|d| fs::metadata(d).is_ok_and(|m| !m.is_dir()))
}

/// Copies folder `src` to `dst` (made here), syncing each file (`fsutil::sync_file`: a volume that rejects the full
/// flush gets a plain one, never a refused copy).
fn copy_dir(src: &Path, dst: &Path) -> io::Result<()> {
    fs::create_dir(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let (from, to) = (entry.path(), dst.join(entry.file_name()));
        if entry.file_type()?.is_dir() {
            copy_dir(&from, &to)?;
        } else {
            fs::copy(&from, &to)?;
            crate::fsutil::sync_file(&crate::fsutil::open_to_flush(&to)?)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn t(s: &str) -> DateTime<FixedOffset> {
        DateTime::parse_from_rfc3339(s).unwrap()
    }
    fn setup(keep: usize, days: u32) -> (TempDir, Drafts) {
        let d = TempDir::new().unwrap();
        let dr = Drafts::new(d.path(), keep, days);
        (d, dr)
    }

    /// A save clears the current draft only when it holds the text saved: newer text typed while it ran stays.
    #[test]
    fn the_current_draft_is_cleared_only_for_its_own_text() {
        let (_d, dr) = setup(10, 7);
        assert!(!dr.clear_current_if("typing").unwrap(), "none there");
        dr.save_current("typing more", None, DraftMode::New, None).unwrap();
        assert!(!dr.clear_current_if("typing").unwrap());
        assert!(dr.current_path().exists());
        assert!(dr.clear_current_if("typing more\n").unwrap(), "surrounding whitespace aside");
        assert!(!dr.current_path().exists());
    }

    /// Clearing the current draft with a file in place of the drafts folder is refused on every system (Unix says
    /// "not a directory", Windows "not found"); with no draft there, there is nothing to clear.
    #[test]
    fn clearing_the_draft_under_a_file_is_refused() {
        let d = TempDir::new().unwrap();
        let dir = d.path().join("drafts");
        fs::write(&dir, "in the way").unwrap();
        assert!(Drafts::new(&dir, 10, 7).clear_current().is_err());
        assert!(Drafts::new(&d.path().join("none yet"), 10, 7).clear_current().is_ok(), "no folder: nothing to clear");
        let (_e, dr) = setup(10, 7);
        assert!(dr.clear_current().is_ok(), "no draft: nothing to clear");
    }

    #[test]
    fn park_keeps_every_other_draft() {
        let (_d, dr) = setup(2, 7);
        dr.push("a", None, DraftMode::New, None, None, &[], at(0)).unwrap();
        dr.push("b", None, DraftMode::New, None, None, &[], at(1)).unwrap();
        dr.park("x", None, &[], at(2)).unwrap();
        let texts: Vec<_> = dr.list().unwrap().iter().map(|d| d.text.trim().to_string()).collect();
        assert_eq!(texts, ["x", "b", "a"], "a park never prunes");
    }

    #[test]
    fn park_clears_the_current_draft() {
        let (_d, dr) = setup(10, 7);
        dr.save_current("x", None, DraftMode::New, None).unwrap();
        dr.park("x", None, &[], at(0)).unwrap();
        assert_eq!(dr.count().unwrap(), 1);
        assert!(!dr.current_path().exists());
    }

    #[test]
    fn park_drops_a_handed_write() {
        let (_d, dr) = setup(10, 7);
        dr.hand_current("older", None, DraftMode::New, None);
        dr.park("x", None, &[], at(0)).unwrap();
        assert!(!dr.write_handed().unwrap());
        assert_eq!(dr.count().unwrap(), 1);
    }

    #[test]
    fn park_of_nothing_keeps_nothing() {
        let (_d, dr) = setup(10, 7);
        assert!(dr.park("  ", None, &[], at(0)).unwrap().is_none());
        assert!(dr.list().unwrap().is_empty());
    }

    #[test]
    fn a_parked_draft_keeps_its_screenshot_and_pictures() {
        let (_d, dr) = setup(10, 7);
        let d = dr.park("x", Some(b"PNG"), &[pasted(b"pic", "png")], at(0)).unwrap().unwrap();
        let listed = dr.list().unwrap();
        assert!(listed[0].has_screenshot);
        assert_eq!(listed[0].pictures.len(), 1);
        let r = dr.restore(d.id, at(1)).unwrap().unwrap();
        assert_eq!(r.png.as_deref(), Some(&b"PNG"[..]));
        assert_eq!(r.pictures.len(), 1);
    }

    /// The dismissed drafts' texts, trimmed, newest first, a parked one among them.
    fn trimmed(dr: &Drafts) -> Vec<String> {
        dr.list().unwrap().into_iter().map(|d| d.text.trim().to_string()).collect()
    }

    /// While parked, an entry never counts toward the limit: a push or a dismissal at the limit prunes no other draft.
    /// Unparked (by its own id only), it counts again.
    #[test]
    fn a_parked_draft_never_counts_toward_the_limit() {
        for how in ["a push", "a dismissal"] {
            let (_d, dr) = setup(3, 7);
            dr.push("a", None, DraftMode::New, None, None, &[], at(0)).unwrap();
            dr.push("b", None, DraftMode::New, None, None, &[], at(1)).unwrap();
            let x = dr.park("x", None, &[], at(2)).unwrap().unwrap();
            assert_eq!(dr.parked(), Some(x.id), "{how}");
            let added = match how {
                "a push" => dr.push("c", None, DraftMode::New, None, None, &[], at(3)),
                _ => dr.save_and_dismiss("c", None, DraftMode::New, None, None, &[], at(3)),
            };
            assert!(added.unwrap().is_some(), "{how}");
            assert_eq!(trimmed(&dr), ["c", "x", "b", "a"], "{how}: no other draft pruned");
            assert!(!dr.unpark(Ulid::new()), "{how}: another id leaves it parked");
            assert_eq!(dr.parked(), Some(x.id), "{how}");
            assert!(dr.unpark(x.id), "{how}");
            assert_eq!(dr.parked(), None, "{how}");
            dr.prune(at(4)).unwrap();
            assert_eq!(trimmed(&dr), ["c", "x", "b"], "{how}: unparked, the limit counts it");
        }
    }

    /// The limit never prunes the parked entry itself, however far past it the entry sorts.
    #[test]
    fn a_parked_draft_is_never_pruned() {
        let (_d, dr) = setup(1, 7);
        dr.park("x", None, &[], at(0)).unwrap();
        dr.push("c", None, DraftMode::New, None, None, &[], at(1)).unwrap();
        assert_eq!(trimmed(&dr), ["c", "x"]);
    }

    /// The parked entry taken or restored is parked no more; a later park replaces the parked one.
    #[test]
    fn taking_or_restoring_the_parked_draft_unparks_it() {
        let (_d, dr) = setup(10, 7);
        let x = dr.park("x", None, &[], at(0)).unwrap().unwrap();
        dr.take(x.id).unwrap().unwrap();
        assert_eq!(dr.parked(), None, "taken");
        let y = dr.park("y", None, &[], at(1)).unwrap().unwrap();
        let z = dr.park("z", None, &[], at(2)).unwrap().unwrap();
        assert_eq!(dr.parked(), Some(z.id), "the later park");
        assert!(!dr.unpark(y.id));
        dr.restore(z.id, at(3)).unwrap().unwrap();
        assert_eq!(dr.parked(), None, "restored");
    }

    #[test]
    fn dismiss_empty_is_none() {
        let (_d, dr) = setup(10, 7);
        dr.save_current("  \n ", None, DraftMode::New, None).unwrap();
        assert!(dr.dismiss_current(t("2026-11-08T10:00:00Z")).unwrap().is_none());
        assert!(dr.list().unwrap().is_empty());
        assert!(!dr.current_path().exists());
        assert!(dr.dismiss_current(t("2026-11-08T10:00:00Z")).unwrap().is_none());
    }

    #[test]
    fn dismiss_moves_and_clears() {
        let (_d, dr) = setup(10, 7);
        dr.save_current("hello", None, DraftMode::New, None).unwrap();
        let got = dr.dismiss_current(t("2026-11-08T10:00:00Z")).unwrap().unwrap();
        assert_eq!(got.text, "hello");
        assert!(!dr.current_path().exists());
        let l = dr.list().unwrap();
        assert_eq!(l.len(), 1);
        assert_eq!(l[0].text, "hello");
        assert_eq!(l[0].id, got.id);
        assert_eq!(l[0].dismissed_at, t("2026-11-08T10:00:00Z"));
    }

    #[test]
    fn dismiss_keeps_target() {
        let (_d, dr) = setup(10, 7);
        let r = NoteRef { id: Ulid::new(), rel_path: PathBuf::from("a/b.md") };
        dr.save_current("x", Some(&r), DraftMode::Append, None).unwrap();
        dr.dismiss_current(t("2026-11-08T10:00:00Z")).unwrap();
        let l = dr.list().unwrap();
        let tg = l[0].target.as_ref().unwrap();
        assert_eq!(tg.id, r.id);
        assert_eq!(tg.rel_path, r.rel_path);
    }

    #[test]
    fn prune_by_count() {
        let (_d, dr) = setup(10, 7);
        let base = t("2026-11-08T10:00:00Z");
        let mut first = None;
        for i in 0..11 {
            dr.save_current(&format!("d{i}"), None, DraftMode::New, None).unwrap();
            let d = dr.dismiss_current(base + Duration::minutes(i)).unwrap().unwrap();
            first.get_or_insert(d.id);
        }
        let l = dr.list().unwrap();
        assert_eq!(l.len(), 10);
        assert!(l.iter().all(|d| d.id != first.unwrap()));
        assert_eq!(l[0].text, "d10");
    }

    /// The dismissed drafts' texts, newest first.
    fn listed(dr: &Drafts) -> Vec<String> {
        dr.list().unwrap().into_iter().map(|d| d.text).collect()
    }

    /// A draft past `days` goes one dismissal later: the dismissal that first finds it that far back can't tell a long
    /// gap from a clock jump, so it measures from the draft before it.
    #[test]
    fn prune_by_age() {
        let (_d, dr) = setup(10, 7);
        let now = t("2026-11-08T10:00:00Z");
        dr.save_current("old", None, DraftMode::New, None).unwrap();
        dr.dismiss_current(now - Duration::days(8)).unwrap();
        assert_eq!(dr.list().unwrap().len(), 1);
        dr.save_current("new", None, DraftMode::New, None).unwrap();
        dr.dismiss_current(now).unwrap();
        assert_eq!(listed(&dr), ["new", "old"], "not yet");
        dr.save_current("newer", None, DraftMode::New, None).unwrap();
        dr.dismiss_current(now + Duration::minutes(1)).unwrap();
        assert_eq!(listed(&dr), ["newer", "new"]);
    }

    /// `days` 7, three drafts a day apart, then one dismissed with the clock a year ahead: the history stays whole.
    #[test]
    fn a_clock_far_ahead_does_not_empty_the_history() {
        let (_d, dr) = setup(10, 7);
        let at = t("2026-11-08T10:00:00Z");
        for (text, back) in [("a", 3), ("b", 2), ("c", 1)] {
            dr.push(text, None, DraftMode::New, None, None, &[], at - Duration::days(back)).unwrap();
        }
        dr.push("ahead", None, DraftMode::New, None, None, &[], at + Duration::days(365)).unwrap();
        assert_eq!(listed(&dr), ["ahead", "c", "b", "a"]);
    }

    /// Ten days without a dismissal: the next one keeps the old drafts (it looks like a clock jump), the one after it
    /// ages them out.
    #[test]
    fn after_a_gap_old_drafts_go_one_dismissal_later() {
        let (_d, dr) = setup(10, 7);
        let at = t("2026-11-08T10:00:00Z");
        for (text, when) in [("a", at - Duration::days(10)), ("b", at - Duration::days(9)), ("c", at)] {
            dr.push(text, None, DraftMode::New, None, None, &[], when).unwrap();
        }
        assert_eq!(dr.list().unwrap().len(), 3);
        dr.push("d", None, DraftMode::New, None, None, &[], at + Duration::hours(1)).unwrap();
        assert_eq!(listed(&dr), ["d", "c"]);
    }

    /// Drafts dismissed while the clock was a month ahead, then the clock set right: a draft dismissed now is measured
    /// from now, never from the future stamps, so nothing goes.
    #[test]
    fn drafts_stamped_in_the_future_never_age_newer_ones_out() {
        let (_d, dr) = setup(10, 7);
        let at = t("2026-11-08T10:00:00Z");
        for (text, when) in [("x", at + Duration::days(30)), ("y", at + Duration::days(30) + Duration::hours(1)), ("now", at)] {
            dr.push(text, None, DraftMode::New, None, None, &[], when).unwrap();
        }
        assert_eq!(listed(&dr), ["y", "x", "now"]);
    }

    /// `keep` 3, full of drafts dismissed while the clock was a month ahead, then one dismissed (or pushed) with the clock
    /// set right: it sorts last, yet the count never takes the draft just kept. The next-oldest goes instead.
    #[test]
    fn a_full_history_never_prunes_the_draft_just_kept() {
        for push in [false, true] {
            let (_d, dr) = setup(3, 7);
            let at = t("2026-11-08T10:00:00Z");
            for (text, h) in [("x", 0), ("y", 1), ("z", 2)] {
                dr.push(text, None, DraftMode::New, None, None, &[], at + Duration::days(30) + Duration::hours(h)).unwrap();
            }
            if push {
                dr.push("now", None, DraftMode::New, None, None, &[], at).unwrap().unwrap();
            } else {
                dr.save_current("now", None, DraftMode::New, None).unwrap();
                dr.dismiss_current(at).unwrap().unwrap();
            }
            assert_eq!(listed(&dr), ["z", "y", "now"], "push {push}");
        }
    }

    /// The entry is written as the current draft before its folder goes: when the folder can't be removed (`drafts`
    /// can't be written to), the text is in both places, never in neither.
    #[cfg(unix)]
    #[test]
    fn restore_writes_the_current_draft_before_removing_the_entry() {
        use std::os::unix::fs::PermissionsExt;
        let (d, dr) = setup(10, 7);
        let r = NoteRef { id: Ulid::new(), rel_path: PathBuf::from("a/b.md") };
        let kept = dr.push("kept", Some(&r), DraftMode::Edit, Some("h4sh"), None, &[], t("2026-11-08T10:00:00Z")).unwrap().unwrap();
        let drafts = d.path().join("drafts");
        let mode = |m| fs::set_permissions(&drafts, fs::Permissions::from_mode(m)).unwrap();
        mode(0o555);
        if fs::create_dir(drafts.join("probe")).is_ok() {
            mode(0o755);
            eprintln!("skipped: folder modes aren't enforced here (root?)");
            return;
        }
        let got = dr.restore(kept.id, t("2026-11-08T11:00:00Z"));
        mode(0o755);
        assert!(got.is_err(), "{:?}", got.map(|r| r.map(|r| r.draft.text)));
        let cur = parse_draft(&fs::read_to_string(dr.current_path()).unwrap());
        assert_eq!((cur.text.as_str(), cur.mode, cur.base_hash.as_deref()), ("kept", DraftMode::Edit, Some("h4sh")));
        assert_eq!(cur.target.map(|t| (t.id, t.rel_path)), Some((r.id, r.rel_path)));
        assert_eq!(listed(&dr), ["kept"], "the entry is still listed");
    }

    /// Once the entry's folder is renamed aside it is out of the list, and the restore is done: a removal that then fails
    /// (here a folder in it can't be emptied) leaves the renamed folder behind, never an error that says the draft stays.
    #[cfg(unix)]
    #[test]
    fn a_removal_that_fails_after_the_rename_still_restores() {
        use std::os::unix::fs::PermissionsExt;
        let (d, dr) = setup(10, 7);
        let at = t("2026-11-08T10:00:00Z");
        let kept = dr.push("kept", None, DraftMode::New, None, Some(b"PNG"), &[], at).unwrap().unwrap();
        let stuck = d.path().join("drafts").join(kept.id.to_string()).join("stuck");
        fs::create_dir(&stuck).unwrap();
        fs::write(stuck.join("x"), "x").unwrap();
        fs::set_permissions(&stuck, fs::Permissions::from_mode(0o555)).unwrap();
        let aside = d.path().join("drafts").join(format!(".{}.removing", kept.id)).join("stuck");
        let unstick = |p: &Path| fs::set_permissions(p, fs::Permissions::from_mode(0o755)).unwrap();
        if fs::write(stuck.join("probe"), "").is_ok() {
            unstick(&stuck);
            eprintln!("skipped: folder modes aren't enforced here (root?)");
            return;
        }
        let r = dr.restore(kept.id, at + Duration::minutes(1));
        for p in [&aside, &stuck] {
            if p.exists() {
                unstick(p);
            }
        }
        let r = r.expect("the text is the current draft: restored").unwrap();
        assert_eq!((r.draft.text.as_str(), r.png.as_deref()), ("kept", Some(&b"PNG"[..])));
        assert_eq!(parse_draft(&fs::read_to_string(dr.current_path()).unwrap()).text, "kept");
        assert!(dr.list().unwrap().is_empty(), "not listed");
    }

    /// A current draft with other text is pushed as a dismissed draft before the entry takes its place.
    #[test]
    fn restore_sets_a_busy_current_draft_aside_first() {
        let (_d, dr) = setup(10, 7);
        let at = t("2026-11-08T10:00:00Z");
        let kept = dr.push("kept", None, DraftMode::New, None, Some(b"PNG"), &[], at).unwrap().unwrap();
        dr.save_current("typing", None, DraftMode::New, None).unwrap();
        let r = dr.restore(kept.id, at + Duration::minutes(1)).unwrap().unwrap();
        assert_eq!((r.draft.text.as_str(), r.png.as_deref()), ("kept", Some(&b"PNG"[..])));
        assert_eq!(parse_draft(&fs::read_to_string(dr.current_path()).unwrap()).text, "kept");
        let l = dr.list().unwrap();
        assert_eq!(listed(&dr), ["typing"]);
        assert_eq!(r.set_aside, Some(l[0].id));
        // The same draft current already: nothing is set aside. An entry that isn't there restores nothing.
        dr.save_current("typing", None, DraftMode::New, None).unwrap();
        assert!(dr.restore(l[0].id, at + Duration::minutes(2)).unwrap().unwrap().set_aside.is_none());
        assert!(dr.list().unwrap().is_empty());
        assert!(dr.restore(l[0].id, at).unwrap().is_none());
    }

    /// A draft folder without a dismissal time lists at its id's time, on this computer's clock.
    #[test]
    fn a_draft_without_a_dismissal_time_lists_at_its_ids_local_time() {
        let (d, dr) = setup(10, 7);
        let id = Ulid::new();
        let f = d.path().join("drafts").join(id.to_string());
        fs::create_dir_all(&f).unwrap();
        fs::write(f.join("draft.md"), "no stamp").unwrap();
        let at = dr.list().unwrap()[0].dismissed_at;
        let local = chrono::DateTime::<chrono::Local>::from(id.datetime()).fixed_offset();
        assert_eq!((at, at.offset()), (local, local.offset()));
    }

    #[test]
    fn set_limits_applies_to_the_next_prune() {
        let (_d, dr) = setup(10, 7);
        let now = chrono::Local::now().fixed_offset();
        for t in ["a", "b", "c"] {
            dr.save_current(t, None, DraftMode::New, None).unwrap();
            dr.dismiss_current(now).unwrap();
        }
        dr.set_limits(1, 7);
        dr.prune(now).unwrap();
        assert_eq!(dr.list().unwrap().len(), 1);
    }

    /// Days lowered to 1: the next prune measures from the newest draft (the one before it is within a day) and takes
    /// the three-day-old one.
    #[test]
    fn set_limits_days_applies_to_the_next_prune() {
        let (_d, dr) = setup(10, 7);
        let now = t("2026-11-08T10:00:00Z");
        for (text, at) in [("old", now - Duration::days(3)), ("mid", now - Duration::hours(1)), ("new", now)] {
            dr.save_current(text, None, DraftMode::New, None).unwrap();
            dr.dismiss_current(at).unwrap();
        }
        assert_eq!(dr.list().unwrap().len(), 3);
        dr.set_limits(10, 1);
        dr.prune(now).unwrap();
        assert_eq!(listed(&dr), ["new", "mid"]);
    }

    #[test]
    fn take_removes() {
        let (_d, dr) = setup(10, 7);
        dr.save_current("a", None, DraftMode::New, None).unwrap();
        let d = dr.dismiss_current(t("2026-11-08T10:00:00Z")).unwrap().unwrap();
        let Taken { draft: got, png, .. } = dr.take(d.id).unwrap().unwrap();
        assert!(png.is_none());
        assert_eq!(got.text, "a");
        assert!(dr.list().unwrap().is_empty());
        assert!(dr.take(d.id).unwrap().is_none());
    }

    #[test]
    fn recover_on_launch_promotes_nonempty() {
        let (_d, dr) = setup(10, 7);
        dr.save_current("left over", None, DraftMode::New, None).unwrap();
        let got = dr.recover_on_launch(t("2026-11-08T10:00:00Z")).unwrap().unwrap();
        assert_eq!(got.text, "left over");
        assert_eq!(dr.list().unwrap().len(), 1);
        assert!(!dr.current_path().exists());
    }

    #[test]
    fn crash_between_steps_loses_nothing() {
        let (d, dr) = setup(10, 7);
        let now = t("2026-11-08T10:00:00Z");
        dr.save_current("text", None, DraftMode::New, None).unwrap();
        // simulate crash after step 1: copy exists, draft.md still present
        let earlier = now - Duration::minutes(1);
        let id = Ulid::from_datetime(earlier.with_timezone(&Utc).into());
        let f = d.path().join("drafts").join(id.to_string());
        fs::create_dir_all(&f).unwrap();
        fs::write(f.join("draft.md"), render_draft("text", None, DraftMode::New, None, Some(earlier), &[])).unwrap();
        dr.recover_on_launch(now).unwrap();
        let l = dr.list().unwrap();
        assert_eq!(l.len(), 2);
        assert!(l.iter().all(|x| x.text == "text"));
    }

    #[test]
    fn concurrent_save_and_dismiss_never_lose_text() {
        let (_d, dr) = setup(10_000, 365);
        let now = t("2026-11-08T10:00:00Z");
        const N: usize = 30;
        // Phase 1: autosaves race with dismisses. Only a later autosave may replace an
        // earlier one, so the last autosave is either dismissed or still current.
        std::thread::scope(|s| {
            s.spawn(|| {
                for i in 0..N {
                    dr.save_current(&format!("autosave-{i}"), None, DraftMode::New, None).unwrap();
                }
            });
            s.spawn(|| {
                for _ in 0..N {
                    dr.dismiss_current(now).unwrap();
                }
            });
        });
        dr.dismiss_current(now).unwrap();
        let texts: Vec<String> = dr.list().unwrap().into_iter().map(|d| d.text).collect();
        assert!(texts.iter().all(|x| x.starts_with("autosave-")), "unexpected dismissed text");
        assert!(texts.contains(&format!("autosave-{}", N - 1)), "last autosave lost");
        assert!(!dr.current_path().exists());
        // Phase 2: concurrent save_and_dismiss never loses any text.
        std::thread::scope(|s| {
            for k in 0..3 {
                let dr = &dr;
                s.spawn(move || {
                    for i in 0..N / 3 {
                        dr.save_and_dismiss(&format!("final-{k}-{i}"), None, DraftMode::New, None, None, &[], now).unwrap().unwrap();
                    }
                });
            }
        });
        let texts: Vec<String> = dr.list().unwrap().into_iter().map(|d| d.text).collect();
        assert!(texts.contains(&format!("autosave-{}", N - 1)), "autosave lost in phase 2");
        for k in 0..3 {
            for i in 0..N / 3 {
                assert!(texts.contains(&format!("final-{k}-{i}")), "final-{k}-{i} lost");
            }
        }
        assert!(!dr.current_path().exists());
        let leftovers: Vec<_> = fs::read_dir(dr.dir.clone()).unwrap().flatten().filter(|e| crate::fsutil::is_temp_leftover(&e.file_name().to_string_lossy())).collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn save_and_dismiss_whitespace_clears() {
        let (_d, dr) = setup(10, 7);
        dr.save_current("stale", None, DraftMode::New, None).unwrap();
        assert!(dr.save_and_dismiss("  \n", None, DraftMode::New, None, None, &[], t("2026-11-08T10:00:00Z")).unwrap().is_none());
        assert!(!dr.current_path().exists());
        assert!(dr.list().unwrap().is_empty());
    }

    #[test]
    fn dismiss_with_screenshot_only() {
        let (d, dr) = setup(10, 7);
        let got = dr.save_and_dismiss("  ", None, DraftMode::New, None, Some(b"PNGDATA"), &[], t("2026-11-08T10:00:00Z")).unwrap().unwrap();
        assert!(got.has_screenshot);
        assert!(d.path().join("drafts").join(got.id.to_string()).join("screen.png").exists());
        let l = dr.list().unwrap();
        assert_eq!(l.len(), 1);
        assert!(l[0].has_screenshot);
        assert!(!dr.current_path().exists());
    }

    #[test]
    fn take_returns_png_and_removes() {
        let (d, dr) = setup(10, 7);
        let got = dr.save_and_dismiss("hi", None, DraftMode::New, None, Some(b"PNGDATA"), &[], t("2026-11-08T10:00:00Z")).unwrap().unwrap();
        let Taken { draft: dd, png, .. } = dr.take(got.id).unwrap().unwrap();
        assert_eq!(dd.text, "hi");
        assert_eq!(png.as_deref(), Some(&b"PNGDATA"[..]));
        assert!(!d.path().join("drafts").join(got.id.to_string()).exists());
        assert!(dr.take(got.id).unwrap().is_none());
    }

    #[test]
    fn prune_removes_screenshot_folder() {
        let (d, dr) = setup(1, 7);
        let base = t("2026-11-08T10:00:00Z");
        let first = dr.save_and_dismiss("a", None, DraftMode::New, None, Some(b"P"), &[], base).unwrap().unwrap();
        dr.save_and_dismiss("b", None, DraftMode::New, None, None, &[], base + Duration::minutes(1)).unwrap().unwrap();
        assert!(!d.path().join("drafts").join(first.id.to_string()).exists());
        assert_eq!(dr.list().unwrap().len(), 1);
    }

    #[test]
    fn crash_after_png_before_entry() {
        let (d, dr) = setup(10, 7);
        let f = d.path().join("drafts").join(Ulid::new().to_string());
        fs::create_dir_all(&f).unwrap();
        fs::write(f.join("screen.png"), b"P").unwrap();
        assert!(dr.list().unwrap().is_empty());
        dr.prune(t("2026-11-08T10:00:00Z")).unwrap();
        assert!(dr.list().unwrap().is_empty());
    }

    #[test]
    fn edit_draft_roundtrip() {
        let (_d, dr) = setup(10, 7);
        let r = NoteRef { id: Ulid::new(), rel_path: PathBuf::from("a/b.md") };
        dr.save_and_dismiss("edited", Some(&r), DraftMode::Edit, Some("abc123"), None, &[], t("2026-11-08T10:00:00Z")).unwrap().unwrap();
        let l = dr.list().unwrap();
        assert_eq!(l[0].mode, DraftMode::Edit);
        assert_eq!(l[0].base_hash.as_deref(), Some("abc123"));
        assert_eq!(l[0].target.as_ref().unwrap().id, r.id);
        let d = dr.take(l[0].id).unwrap().unwrap().draft;
        assert_eq!((d.mode, d.base_hash.as_deref(), d.text.as_str()), (DraftMode::Edit, Some("abc123"), "edited"));
    }

    #[test]
    fn old_draft_file_defaults() {
        let (d, dr) = setup(10, 7);
        let raws = [
            (Ulid::new(), "---\ntarget_id: 01ARZ3NDEKTSV4RRFFQ69G5FAV\ntarget_path: a/b.md\ndismissed_at: 2026-11-08T10:00:00Z\n---\nold append"),
            (Ulid::new(), "---\ndismissed_at: 2026-11-08T10:00:00Z\n---\nold new"),
        ];
        for (i, raw) in raws {
            let f = d.path().join("drafts").join(i.to_string());
            fs::create_dir_all(&f).unwrap();
            fs::write(f.join("draft.md"), raw).unwrap();
        }
        let l = dr.list().unwrap();
        let a = l.iter().find(|x| x.text.starts_with("old append")).unwrap();
        assert_eq!((a.mode, a.base_hash.clone()), (DraftMode::Append, None));
        assert!(a.target.is_some());
        let n = l.iter().find(|x| x.text.starts_with("old new")).unwrap();
        assert_eq!((n.mode, n.base_hash.clone()), (DraftMode::New, None));
        assert!(n.target.is_none());
    }

    /// Two notes folders' hidden folders, made: `(dir, old/.notrino, new/.notrino)`.
    fn two() -> (TempDir, PathBuf, PathBuf) {
        let t = TempDir::new().unwrap();
        let (from, to) = (t.path().join("old").join(crate::hidden::DIR), t.path().join("new").join(crate::hidden::DIR));
        for hidden in [&from, &to] {
            fs::create_dir_all(hidden).unwrap();
        }
        (t, from, to)
    }

    /// A fixed time plus `n` seconds.
    fn at(n: i64) -> DateTime<FixedOffset> {
        t("2026-11-08T10:00:00Z") + Duration::seconds(n)
    }

    fn d(hidden: &Path) -> Drafts {
        Drafts::new(hidden, 10, 7)
    }

    /// The dismissed drafts' texts in `hidden`, trimmed, newest first.
    fn texts(hidden: &Path) -> Vec<String> {
        d(hidden).list().unwrap().into_iter().map(|x| x.text.trim().to_string()).collect()
    }

    #[test]
    fn move_all_carries_dismissed_drafts_their_screenshots_and_the_current_one() {
        let (_t, from, to) = two();
        let f = d(&from);
        f.push("older", None, DraftMode::New, None, Some(b"png"), &[], at(1)).unwrap();
        f.push("newer", None, DraftMode::New, None, None, &[], at(2)).unwrap();
        f.save_current("typing", None, DraftMode::New, None).unwrap();
        assert_eq!(f.count().unwrap(), 3);
        assert_eq!(move_all(&from, &to, at(9)).unwrap(), 3);
        assert_eq!(texts(&to), ["newer", "older"]);
        let l = d(&to).list().unwrap();
        assert!(l[1].has_screenshot && !l[0].has_screenshot);
        assert!(std::fs::read_to_string(to.join("draft.md")).unwrap().contains("typing"));
        assert_eq!((f.count().unwrap(), !from.join("draft.md").exists()), (0, true));
        assert_eq!(move_all(&from, &to, at(9)).unwrap(), 0, "a rerun finds nothing");
        assert_eq!(move_all(&to, &to, at(9)).unwrap(), 0);
        assert_eq!(d(&to).count().unwrap(), 3);
        assert_eq!(move_all(&to.join("missing"), &to, at(9)).unwrap(), 0, "a folder with no drafts at all");
    }

    #[test]
    fn an_id_taken_in_the_new_folder_gets_a_new_id_and_an_identical_draft_is_not_doubled() {
        let (_t, from, to) = two();
        let a = d(&from).push("mine", None, DraftMode::New, None, None, &[], at(1)).unwrap().unwrap();
        let copy = |into: &Path, text: &str| {
            let dir = into.join("drafts").join(a.id.to_string());
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("draft.md"), text).unwrap();
        };
        copy(&to, &std::fs::read_to_string(from.join("drafts").join(a.id.to_string()).join("draft.md")).unwrap());
        assert_eq!(move_all(&from, &to, at(9)).unwrap(), 0, "already there: the source goes, nothing doubles");
        assert_eq!(texts(&to), ["mine"]);
        assert_eq!(d(&from).count().unwrap(), 0);
        copy(&from, "theirs\n");
        assert_eq!(move_all(&from, &to, at(9)).unwrap(), 1);
        let l = d(&to).list().unwrap();
        assert_eq!(l.len(), 2);
        assert_ne!(l[0].id, l[1].id);
        assert!(l.iter().any(|x| x.text.trim() == "theirs") && l.iter().any(|x| x.text.trim() == "mine"));
    }

    #[test]
    fn a_current_draft_never_overwrites_the_new_folders_own() {
        let (_t, from, to) = two();
        d(&from).save_current("old folder's", None, DraftMode::New, None).unwrap();
        d(&to).save_current("new folder's", None, DraftMode::New, None).unwrap();
        assert_eq!(move_all(&from, &to, at(9)).unwrap(), 1);
        assert!(std::fs::read_to_string(to.join("draft.md")).unwrap().contains("new folder's"));
        assert_eq!(texts(&to), ["old folder's"]);
        assert_eq!(d(&to).list().unwrap()[0].dismissed_at, at(9));
        d(&from).save_current("  \n", None, DraftMode::New, None).unwrap();
        assert_eq!(move_all(&from, &to, at(9)).unwrap(), 0);
        assert!(!from.join("draft.md").exists());
    }

    /// A crash after every draft arrived but before any source went: a rerun only removes the sources. Covers a draft
    /// that arrived under a new id (its own was taken) and the current one, arriving as the new folder's current draft
    /// or (that folder has its own) as a dismissed one.
    #[test]
    fn a_rerun_after_a_crash_never_doubles_a_draft() {
        for theirs_too in [false, true] {
            let (t, from, to) = two();
            let a = d(&from).push("mine", None, DraftMode::New, None, Some(b"png"), &[], at(1)).unwrap().unwrap();
            let taken = to.join("drafts").join(a.id.to_string());
            fs::create_dir_all(&taken).unwrap();
            fs::write(taken.join("draft.md"), "theirs\n").unwrap();
            d(&from).save_current("typing", None, DraftMode::New, None).unwrap();
            if theirs_too {
                d(&to).save_current("new folder's", None, DraftMode::New, None).unwrap();
            }
            let kept = t.path().join("kept");
            copy_dir(&from, &kept).unwrap();
            assert_eq!(move_all(&from, &to, at(9)).unwrap(), 2);
            fs::remove_dir_all(&from).unwrap();
            fs::rename(&kept, &from).unwrap();
            let arrived = (texts(&to), fs::read_to_string(to.join("draft.md")).unwrap());
            assert_eq!(move_all(&from, &to, at(10)).unwrap(), 0, "theirs too: {theirs_too}");
            assert_eq!((texts(&to), fs::read_to_string(to.join("draft.md")).unwrap()), arrived);
            assert_eq!(d(&from).count().unwrap(), 0);
        }
    }

    /// The new folder's history holding the same text from long ago never stands in for the current draft (that old
    /// entry is the next one pruned): the current draft becomes the new folder's own, or (that folder has one) the old
    /// entry is dismissed now, as the arriving draft would be, and outlives the next prune.
    #[test]
    fn a_current_draft_still_arrives_when_the_new_folder_had_its_text_long_ago() {
        for theirs_too in [false, true] {
            let (_t, from, to) = two();
            d(&to).push("Call the bank", None, DraftMode::New, None, None, &[], at(0) - Duration::days(14)).unwrap();
            d(&from).save_current("Call the bank", None, DraftMode::New, None).unwrap();
            if theirs_too {
                d(&to).save_current("new folder's", None, DraftMode::New, None).unwrap();
            }
            move_all(&from, &to, at(9)).unwrap();
            assert!(!from.join("draft.md").exists());
            d(&to).prune(at(9)).unwrap(); // what the next dismissal there runs
            let current = fs::read_to_string(to.join("draft.md")).unwrap_or_default();
            if theirs_too {
                assert!(current.contains("new folder's"));
                let l = d(&to).list().unwrap();
                assert_eq!((l.len(), l[0].text.trim(), l[0].dismissed_at), (1, "Call the bank", at(9)), "dismissed now");
            } else {
                assert!(current.contains("Call the bank"), "it becomes the new folder's current draft");
            }
        }
    }

    /// Every file under `dir`, by its path there, with its bytes.
    fn files(dir: &Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
        let mut out = std::collections::BTreeMap::new();
        for e in fs::read_dir(dir).unwrap().flatten() {
            if e.file_type().unwrap().is_dir() {
                out.extend(files(&e.path()).into_iter().map(|(p, b)| (Path::new(&e.file_name()).join(p), b)));
            } else {
                out.insert(PathBuf::from(e.file_name()), fs::read(e.path()).unwrap());
            }
        }
        out
    }

    /// A current draft whose source can't be removed (a read-only old folder) leaves every file in the new folder as it
    /// was (a blank current draft there would be removed, not restored, and an emptied folder may stay), so the next try
    /// (the move stays pending) finds no copy: whether the current draft would have become the new folder's, arrived
    /// beside that folder's own, or brought an old entry of its text up to date. Run as root, the mode is not enforced:
    /// no check.
    #[cfg(unix)]
    #[test]
    fn a_current_draft_that_cant_leave_leaves_no_copy_in_the_new_folder() {
        use std::os::unix::fs::PermissionsExt;
        for case in ["becomes theirs", "beside theirs", "refreshes an old entry"] {
            let (_t, from, to) = two();
            d(&from).save_current("typing", None, DraftMode::New, None).unwrap();
            if case != "becomes theirs" {
                d(&to).save_current("new folder's", None, DraftMode::New, None).unwrap();
            }
            if case == "refreshes an old entry" {
                d(&to).push("typing", None, DraftMode::New, None, None, &[], at(0) - Duration::days(14)).unwrap();
            }
            let before = files(&to);
            fs::set_permissions(&from, fs::Permissions::from_mode(0o555)).unwrap();
            let enforced = fs::write(from.join("probe"), "").is_err();
            let r = move_all(&from, &to, at(9));
            fs::set_permissions(&from, fs::Permissions::from_mode(0o755)).unwrap();
            if !enforced {
                return;
            }
            assert!(r.is_err(), "{case}");
            assert_eq!(files(&to), before, "{case}");
            assert!(fs::read_to_string(from.join("draft.md")).unwrap().contains("typing"), "{case}");
        }
    }

    /// Old folder `from` with a dismissed draft (and its screenshot) and a current one.
    #[cfg(unix)]
    fn seed_both(from: &Path) {
        d(from).push("kept", None, DraftMode::New, None, Some(b"png"), &[], at(1)).unwrap();
        d(from).save_current("typing", None, DraftMode::New, None).unwrap();
    }

    /// The same folder under a second path (here a symlink) is the same folder: nothing moves and nothing is removed.
    #[cfg(unix)]
    #[test]
    fn a_second_path_to_the_same_folder_moves_and_removes_nothing() {
        let (t, from, _to) = two();
        seed_both(&from);
        let alias = t.path().join("alias");
        std::os::unix::fs::symlink(t.path().join("old"), &alias).unwrap();
        let before = files(&from);
        assert_eq!(move_all(&from, &alias.join(crate::hidden::DIR), at(9)).unwrap(), 0);
        assert_eq!(move_all(&alias.join(crate::hidden::DIR), &from, at(9)).unwrap(), 0);
        assert_eq!(files(&from), before);
    }

    /// A firmlinked path (`/System/Volumes/Data/private/...`), which canonicalizing leaves apart from `/private/...`, is
    /// still the same folder (the same device and inode). Skipped where there is no such second path.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_firmlinked_path_to_the_same_folder_moves_and_removes_nothing() {
        let (_t, from, _to) = two();
        seed_both(&from);
        let real = fs::canonicalize(&from).unwrap();
        let firm = Path::new("/System/Volumes/Data").join(real.strip_prefix("/").unwrap());
        if !firm.is_dir() || fs::canonicalize(&firm).unwrap() == real {
            return;
        }
        assert!(same_inode(&firm, &from) && one_entry(&firm, &from), "the device and inode alone say so");
        let before = files(&from);
        assert_eq!(move_all(&firm, &from, at(9)).unwrap(), 0);
        assert_eq!(files(&from), before);
    }

    /// Two paths that neither compare nor canonicalize equal (a hard link) are one entry by device and inode; two
    /// files are not.
    #[cfg(unix)]
    #[test]
    fn the_same_device_and_inode_are_one_entry_whatever_the_paths() {
        let (_t, from, to) = two();
        let (a, link, other) = (from.join("a"), to.join("link"), to.join("other"));
        fs::write(&a, "x").unwrap();
        fs::write(&other, "x").unwrap();
        fs::hard_link(&a, &link).unwrap();
        assert_ne!(fs::canonicalize(&a).unwrap(), fs::canonicalize(&link).unwrap());
        assert!(same_inode(&a, &link) && one_entry(&a, &link));
        assert!(!same_inode(&a, &other) && !one_entry(&a, &other));
        assert!(!one_entry(&a, &to.join("missing")));
    }

    /// A look into the old folder that fails (a flaky mount: anything but "not there") doesn't say "another folder":
    /// the move errs and touches nothing, so it stays pending. The probe is removed.
    #[test]
    fn a_same_folder_check_that_cant_be_made_stops_the_move() {
        let (_t, from, to) = two();
        d(&from).push("kept", None, DraftMode::New, None, Some(b"png"), &[], at(1)).unwrap();
        d(&from).save_current("typing", None, DraftMode::New, None).unwrap();
        let count = |hidden: &Path| fs::read_dir(hidden).unwrap().count();
        let before = (count(&from), d(&from).count().unwrap());
        LOOK_FAILS.with(|k| k.set(Some(io::ErrorKind::TimedOut)));
        let (probed, moved) = (shows_through(&from, &to), move_all(&from, &to, at(9)));
        LOOK_FAILS.with(|k| k.set(None));
        assert_eq!(probed.unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert_eq!(moved.unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert_eq!((count(&from), d(&from).count().unwrap()), before);
        assert_eq!(count(&to), 0, "nothing arrived and no probe is left");
        assert_eq!(move_all(&from, &to, at(9)).unwrap(), 2, "the next try moves them");
    }

    /// The same through the real call: an old folder that can't be searched (mode 000) is an error, not "another
    /// folder". Run as root, the mode is not enforced: no check.
    #[cfg(unix)]
    #[test]
    fn a_folder_that_cant_be_looked_into_is_not_another_folder() {
        use std::os::unix::fs::PermissionsExt;
        let (_t, from, to) = two();
        fs::set_permissions(&from, fs::Permissions::from_mode(0o000)).unwrap();
        let enforced = fs::read_dir(&from).is_err();
        let r = shows_through(&from, &to);
        fs::set_permissions(&from, fs::Permissions::from_mode(0o755)).unwrap();
        if !enforced {
            return;
        }
        assert_eq!(r.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(fs::read_dir(&to).unwrap().count(), 0, "no probe left");
        assert!(!shows_through(&from.join("missing"), &to).unwrap() && !shows_through(&from, &to.join("missing")).unwrap());
    }

    /// Probe files an earlier run left (a crash, a failed removal) go at the next move, from either folder; one just
    /// made (another check may be using it), one dated later than now (another machine's clock is ahead) and anything
    /// else stay.
    #[test]
    fn a_move_clears_the_probe_files_an_earlier_one_left() {
        let (_t, from, to) = two();
        let hour = std::time::Duration::from_secs(3600);
        let (old, later) = (Ulid::from_datetime(std::time::SystemTime::now() - hour), Ulid::from_datetime(std::time::SystemTime::now() + hour));
        let (stale, odd, fresh, ahead) = (format!("{PROBE}{old}"), format!("{PROBE}x"), format!("{PROBE}{}", Ulid::new()), format!("{PROBE}{later}"));
        for hidden in [&from, &to] {
            for name in [&stale, &odd, &fresh, &ahead] {
                fs::write(hidden.join(name), "").unwrap();
            }
            fs::write(hidden.join("positions"), "").unwrap();
        }
        assert_eq!(move_all(&from, &to, at(9)).unwrap(), 0);
        for hidden in [&from, &to] {
            let mut left: Vec<String> = fs::read_dir(hidden).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
            left.sort();
            let mut want = vec![fresh.clone(), ahead.clone(), "positions".to_string()];
            want.sort();
            assert_eq!(left, want);
        }
    }

    /// Sets what runs with the probe file just made, before `shows_through` looks for it (`None`: nothing).
    fn before_look(f: Hook) {
        BEFORE_LOOK.with(|h| *h.borrow_mut() = f);
    }

    /// The probe gone from the new folder before the look (another machine's cleanup took it) leaves the answer unknown,
    /// not "another folder": the move errs and touches nothing, so it stays pending. Through two paths to one folder
    /// the check errs too, where it would otherwise say "another folder" and the move would remove the only copies.
    #[test]
    fn a_probe_taken_before_the_look_stops_the_move() {
        let (_t, from, to) = two();
        d(&from).push("kept", None, DraftMode::New, None, None, &[], at(1)).unwrap();
        d(&from).save_current("typing", None, DraftMode::New, None).unwrap();
        let before = files(&from);
        before_look(Some(Box::new(|p: &Path| fs::remove_file(p).unwrap())));
        let moved = move_all(&from, &to, at(9));
        #[cfg(unix)]
        let aliased = {
            let alias = _t.path().join("alias");
            std::os::unix::fs::symlink(_t.path().join("old"), &alias).unwrap();
            shows_through(&from, &alias.join(crate::hidden::DIR))
        };
        before_look(None);
        assert_eq!(moved.unwrap_err().kind(), io::ErrorKind::NotFound);
        #[cfg(unix)]
        assert_eq!(aliased.unwrap_err().kind(), io::ErrorKind::NotFound);
        assert_eq!(files(&from), before, "nothing removed");
        assert!(files(&to).is_empty(), "nothing arrived");
        assert_eq!(move_all(&from, &to, at(9)).unwrap(), 2, "the next try moves them");
    }

    /// A source gone together with its folder (the old volume went away mid-move) is not "someone removed it": the move
    /// errs and stays pending, and the current draft's copy is taken back, so the text is in one place when the volume
    /// returns.
    #[test]
    fn a_source_gone_with_its_folder_is_an_error_not_a_move() {
        let (_t, from, to) = two();
        d(&from).save_current("typing", None, DraftMode::New, None).unwrap();
        before_remove(Some(Box::new(|p: &Path| fs::remove_dir_all(p.parent().unwrap()).unwrap())));
        let moved = move_all(&from, &to, at(9));
        before_remove(None);
        assert_eq!(moved.unwrap_err().kind(), io::ErrorKind::NotFound);
        assert!(!to.join("draft.md").exists(), "the copy is taken back");
        assert_eq!(d(&to).count().unwrap(), 0);

        let (_t, from, to) = two();
        let a = d(&from).push("far", None, DraftMode::New, None, None, &[], at(1)).unwrap().unwrap();
        let (src, dst) = (from.join("drafts").join(a.id.to_string()), to.join("drafts").join(a.id.to_string()));
        fs::create_dir_all(to.join("drafts")).unwrap();
        before_remove(Some(Box::new(|p: &Path| fs::remove_dir_all(p.parent().unwrap()).unwrap())));
        let copied = relocate(&src, &dst, true);
        before_remove(None);
        assert_eq!(copied.unwrap_err().kind(), io::ErrorKind::NotFound);
        assert_eq!(texts(&to), ["far"], "a dismissed draft's copy stays: a rerun finds it and only removes the source");
    }

    /// The check that also catches two paths the others leave apart (two mounts of one share): a file made through one
    /// shows through the other. It leaves nothing behind.
    #[cfg(unix)]
    #[test]
    fn a_file_made_through_one_path_shows_through_the_other() {
        let (t, from, to) = two();
        let alias = t.path().join("alias");
        std::os::unix::fs::symlink(t.path().join("old"), &alias).unwrap();
        assert!(shows_through(&from, &alias.join(crate::hidden::DIR)).unwrap());
        assert!(!shows_through(&from, &to).unwrap());
        assert!(files(&from).is_empty() && files(&to).is_empty(), "no probe left");
    }

    #[test]
    fn a_draft_is_never_its_own_copy() {
        let (_t, from, _to) = two();
        let a = d(&from).push("mine", None, DraftMode::New, None, None, &[], at(1)).unwrap().unwrap();
        let src = from.join("drafts").join(a.id.to_string());
        let raw = fs::read_to_string(src.join("draft.md")).unwrap();
        assert!(!holds(&[(src.clone(), raw.clone())], &src, &raw).unwrap());
    }

    /// Sets what runs just before a moved draft's source is removed (`None`: nothing).
    fn before_remove(f: Hook) {
        BEFORE_REMOVE.with(|h| *h.borrow_mut() = f);
    }

    /// Someone else (another app on the folder) removed the source first: its copy has arrived and stays, and the move
    /// counts it. Covers the current draft and a dismissed draft's folder (the copy path).
    #[test]
    fn a_source_someone_else_removed_first_still_counts_as_moved() {
        let (_t, from, to) = two();
        d(&from).save_current("typing", None, DraftMode::New, None).unwrap();
        let a = d(&from).push("far", None, DraftMode::New, None, Some(b"png"), &[], at(1)).unwrap().unwrap();
        before_remove(Some(Box::new(|p: &Path| if p.is_dir() { fs::remove_dir_all(p) } else { fs::remove_file(p) }.unwrap())));
        let (src, dst) = (from.join("drafts").join(a.id.to_string()), to.join("drafts").join(a.id.to_string()));
        fs::create_dir_all(to.join("drafts")).unwrap();
        let copied = relocate(&src, &dst, true);
        let moved = move_all(&from, &to, at(9));
        before_remove(None);
        copied.unwrap();
        assert_eq!(moved.unwrap(), 1);
        assert!(fs::read_to_string(to.join("draft.md")).unwrap().contains("typing"));
        assert!(!src.exists() && fs::read(dst.join("screen.png")).unwrap() == b"png");
        assert_eq!(texts(&to), ["far"]);
    }

    /// A source that can't be removed whose copy can't be taken back either says both in the error. Run as root, the
    /// mode is not enforced: no check.
    #[cfg(unix)]
    #[test]
    fn a_copy_that_cant_be_taken_back_says_so_in_the_error() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path, m: u32| fs::set_permissions(p, fs::Permissions::from_mode(m)).unwrap();
        let (_t, from, to) = two();
        d(&from).save_current("typing", None, DraftMode::New, None).unwrap();
        mode(&from, 0o555);
        let enforced = fs::write(from.join("probe"), "").is_err();
        let to2 = to.clone();
        before_remove(Some(Box::new(move |_: &Path| mode(&to2, 0o555))));
        let r = move_all(&from, &to, at(9));
        before_remove(None);
        mode(&from, 0o755);
        mode(&to, 0o755);
        if !enforced {
            return;
        }
        let e = r.unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
        assert!(e.to_string().contains("taking back"), "{e}");
        assert!(fs::read_to_string(from.join("draft.md")).unwrap().contains("typing"));
    }

    #[test]
    fn the_copy_path_moves_a_draft_whole() {
        let (_t, from, to) = two();
        let a = d(&from).push("far", None, DraftMode::New, None, Some(b"png"), &[], at(1)).unwrap().unwrap();
        let (src, dst) = (from.join("drafts").join(a.id.to_string()), to.join("drafts").join(a.id.to_string()));
        std::fs::create_dir_all(to.join("drafts")).unwrap();
        relocate(&src, &dst, true).unwrap();
        assert!(!src.exists() && std::fs::read(dst.join("screen.png")).unwrap() == b"png");
        assert_eq!(texts(&to), ["far"]);
        std::fs::create_dir_all(to.join("drafts/.x.moving")).unwrap();
        move_all(&from, &to, at(9)).unwrap();
        assert!(!to.join("drafts/.x.moving").exists(), "a crashed copy is cleared");
    }

    /// The copy path (another volume) flushes each file through `fsutil::sync_file`, which falls back to a plain fsync on
    /// a volume that rejects the full one: a bare `sync_all` (F_FULLFSYNC on macOS) refuses the copy there, so drafts
    /// on such a volume would never move.
    #[test]
    fn the_copy_path_syncs_each_file_through_sync_file() {
        let (_t, from, to) = two();
        let a = d(&from).push("far", None, DraftMode::New, None, Some(b"png"), &[], at(1)).unwrap().unwrap();
        let src = from.join("drafts").join(a.id.to_string());
        let before = crate::fsutil::SYNCED.with(|n| n.get());
        copy_dir(&src, &to.join("copy")).unwrap();
        assert_eq!(crate::fsutil::SYNCED.with(|n| n.get()) - before, 2, "draft.md and screen.png");
        assert_eq!(fs::read(to.join("copy/screen.png")).unwrap(), b"png");
    }

    #[test]
    fn a_screenshot_attaches_to_a_draft_that_has_none() {
        let (_d, dr) = setup(10, 7);
        let a = dr.push("kept", None, DraftMode::New, None, None, &[], t("2026-11-08T10:00:00Z")).unwrap().unwrap();
        assert!(dr.attach_screenshot(a.id, b"png").unwrap());
        assert!(dr.list().unwrap()[0].has_screenshot);
        assert!(!dr.attach_screenshot(a.id, b"other").unwrap(), "one it has stays");
        assert!(!dr.attach_screenshot(Ulid::new(), b"png").unwrap(), "no such draft");
        assert_eq!(dr.take(a.id).unwrap().unwrap().png.as_deref(), Some(&b"png"[..]));
    }

    #[test]
    fn crash_recovery_keeps_mode() {
        let (_d, dr) = setup(10, 7);
        let r = NoteRef { id: Ulid::new(), rel_path: PathBuf::from("a/b.md") };
        dr.save_current("half edited", Some(&r), DraftMode::Edit, Some("h1")).unwrap();
        let got = dr.recover_on_launch(t("2026-11-08T10:00:00Z")).unwrap().unwrap();
        assert_eq!((got.mode, got.base_hash.as_deref()), (DraftMode::Edit, Some("h1")));
        let l = dr.list().unwrap();
        assert_eq!((l[0].mode, l[0].base_hash.as_deref()), (DraftMode::Edit, Some("h1")));
    }

    fn file_pic(p: &str) -> crate::store::PictureSource {
        crate::store::PictureSource::File(PathBuf::from(p))
    }
    fn pasted(bytes: &[u8], ext: &str) -> crate::store::PictureSource {
        crate::store::PictureSource::Pasted { bytes: std::sync::Arc::new(bytes.to_vec()), ext: ext.to_string() }
    }

    #[test]
    fn a_dismissed_draft_keeps_its_pictures() {
        let (d, dr) = setup(10, 7);
        let pics = vec![file_pic("/x/IMG.heic"), pasted(b"P", "png")];
        let kept = dr.push("text", None, DraftMode::New, None, None, &pics, t("2026-11-08T10:00:00Z")).unwrap().unwrap();
        assert_eq!(kept.pictures.len(), 2);
        let folder = d.path().join("drafts").join(kept.id.to_string());
        assert_eq!(fs::read(folder.join("pictures/pasted-1.png")).unwrap(), b"P");
        let listed = dr.list().unwrap();
        assert_eq!(listed[0].pictures, vec![file_pic("/x/IMG.heic"), pasted(b"", "png")], "a list reads no bytes");
        let r = dr.restore(kept.id, t("2026-11-08T11:00:00Z")).unwrap().unwrap();
        assert_eq!(r.pictures, pics);
        assert_eq!(r.draft.pictures.len(), 2);
        assert!(dr.list().unwrap().is_empty());
    }

    #[test]
    fn a_draft_written_before_pictures_has_none() {
        let (d, dr) = setup(10, 7);
        let id = Ulid::from_datetime(t("2026-11-08T10:00:00Z").with_timezone(&Utc).into());
        let folder = d.path().join("drafts").join(id.to_string());
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("draft.md"), "---\nmode: new\n---\nold").unwrap();
        assert!(dr.list().unwrap()[0].pictures.is_empty());
    }

    #[test]
    fn a_draft_with_only_pictures_is_kept() {
        let (_d, dr) = setup(10, 7);
        let pics = [file_pic("/x/a.png")];
        let now = t("2026-11-08T10:00:00Z");
        assert!(dr.push("  ", None, DraftMode::New, None, None, &[], now).unwrap().is_none());
        assert!(dr.push("  ", None, DraftMode::New, None, None, &pics, now).unwrap().is_some());
        assert!(dr.save_and_dismiss(" ", None, DraftMode::New, None, None, &[], now).unwrap().is_none());
        let kept = dr.save_and_dismiss(" ", None, DraftMode::New, None, None, &pics, t("2026-11-08T10:00:05Z")).unwrap().unwrap();
        assert_eq!(kept.pictures, pics.to_vec());
        assert_eq!(dr.list().unwrap().len(), 2);
    }

    #[test]
    fn taking_a_draft_returns_its_pictures_and_removes_its_folder() {
        let (d, dr) = setup(10, 7);
        let pics = vec![pasted(b"one", "jpg"), file_pic("/x/b.png"), pasted(b"two", "heic")];
        let kept = dr.push("t", None, DraftMode::New, None, Some(b"png"), &pics, t("2026-11-08T10:00:00Z")).unwrap().unwrap();
        let taken = dr.take(kept.id).unwrap().unwrap();
        assert_eq!(taken.draft.id, kept.id);
        assert_eq!(taken.png.as_deref(), Some(&b"png"[..]));
        assert_eq!(taken.pictures, pics);
        assert!(!d.path().join("drafts").join(kept.id.to_string()).exists());
        assert!(dr.take(kept.id).unwrap().is_none());
    }

    #[test]
    fn pictures_attach_to_an_existing_entry() {
        let (d, dr) = setup(10, 7);
        let kept = dr.push("t", None, DraftMode::New, None, None, &[pasted(b"a", "png")], t("2026-11-08T10:00:00Z")).unwrap().unwrap();
        assert!(!dr.attach_pictures(Ulid::new(), &[file_pic("/x/a.png")]).unwrap());
        assert!(dr.attach_pictures(kept.id, &[pasted(b"b", "png"), file_pic("/x/c.png")]).unwrap());
        let folder = d.path().join("drafts").join(kept.id.to_string());
        assert_eq!(fs::read(folder.join("pictures/pasted-2.png")).unwrap(), b"b");
        let listed = dr.list().unwrap();
        assert_eq!(listed[0].dismissed_at, kept.dismissed_at, "its time is kept");
        assert_eq!(listed[0].text, "t");
        let r = dr.restore(kept.id, t("2026-11-08T11:00:00Z")).unwrap().unwrap();
        assert_eq!(r.pictures, vec![pasted(b"a", "png"), pasted(b"b", "png"), file_pic("/x/c.png")]);
    }

    #[test]
    fn moving_drafts_carries_their_pasted_pictures() {
        let d = TempDir::new().unwrap();
        let (from, to) = (d.path().join("from"), d.path().join("to"));
        let kept = Drafts::new(&from, 10, 7).push("t", None, DraftMode::New, None, None, &[pasted(b"P", "png"), file_pic("/x/a.png")], t("2026-11-08T10:00:00Z")).unwrap().unwrap();
        assert_eq!(move_all(&from, &to, t("2026-11-08T12:00:00Z")).unwrap(), 1);
        let moved = Drafts::new(&to, 10, 7);
        let r = moved.restore(kept.id, t("2026-11-08T13:00:00Z")).unwrap().unwrap();
        assert_eq!(r.pictures, vec![pasted(b"P", "png"), file_pic("/x/a.png")]);
    }

    #[test]
    fn pruning_removes_pasted_pictures() {
        let (d, dr) = setup(1, 7);
        let old = dr.push("old", None, DraftMode::New, None, None, &[pasted(b"P", "png")], t("2026-11-08T10:00:00Z")).unwrap().unwrap();
        dr.push("new", None, DraftMode::New, None, None, &[], t("2026-11-08T11:00:00Z")).unwrap();
        assert!(!d.path().join("drafts").join(old.id.to_string()).exists());
    }

    #[test]
    fn a_damaged_pictures_list_never_blocks_taking_or_restoring() {
        let (d, dr) = setup(10, 7);
        for restore in [false, true] {
            let id = Ulid::from_datetime(t(if restore { "2026-11-08T11:00:00Z" } else { "2026-11-08T10:00:00Z" }).with_timezone(&Utc).into());
            let folder = d.path().join("drafts").join(id.to_string());
            fs::create_dir_all(folder.join("pictures")).unwrap();
            fs::write(folder.join("pictures/pasted-2.png"), b"TWO").unwrap();
            fs::write(folder.join("pictures/pasted-3.png"), b"gone from disk's list").unwrap();
            fs::write(d.path().join("secret.png"), b"outside").unwrap();
            fs::write(
                folder.join("draft.md"),
                "---\nmode: new\npictures: [\"pictures/../draft.md\", \"pictures/a/b.png\", \"pictures/..\", \"pictures/pasted-1.png\", \"pictures/pasted-2.png\", \"/x/f.png\"]\n---\nt",
            )
            .unwrap();
            let expected = vec![pasted(b"TWO", "png"), file_pic("/x/f.png")];
            if restore {
                assert_eq!(dr.restore(id, t("2026-11-08T12:00:00Z")).unwrap().unwrap().pictures, expected);
            } else {
                assert_eq!(dr.take(id).unwrap().unwrap().pictures, expected);
                assert!(!folder.exists(), "take removes the folder");
            }
        }
        assert!(d.path().join("secret.png").exists());
    }

    #[test]
    fn pictures_attach_after_a_gap_without_renumbering() {
        let (d, dr) = setup(10, 7);
        let id = Ulid::from_datetime(t("2026-11-08T10:00:00Z").with_timezone(&Utc).into());
        let folder = d.path().join("drafts").join(id.to_string());
        fs::create_dir_all(folder.join("pictures")).unwrap();
        fs::write(folder.join("pictures/pasted-2.png"), b"TWO").unwrap();
        fs::write(folder.join("draft.md"), "---\nmode: new\npictures: [\"pictures/pasted-2.png\"]\n---\nt").unwrap();
        assert!(dr.attach_pictures(id, &[pasted(b"NEW", "png")]).unwrap());
        assert_eq!(fs::read(folder.join("pictures/pasted-2.png")).unwrap(), b"TWO");
        assert_eq!(fs::read(folder.join("pictures/pasted-3.png")).unwrap(), b"NEW");
        let r = dr.restore(id, t("2026-11-08T11:00:00Z")).unwrap().unwrap();
        assert_eq!(r.pictures, vec![pasted(b"TWO", "png"), pasted(b"NEW", "png")]);
    }

    /// The current draft's text, `None` when there is none.
    fn current(dr: &Drafts) -> Option<String> {
        read_if_there(&dr.current_path()).unwrap().map(|raw| parse_draft(&raw).text.trim().to_string())
    }

    /// A handover writes nothing; the writer then writes only the latest text handed, once.
    #[test]
    fn only_the_latest_handed_text_is_written() {
        let (_d, dr) = setup(10, 7);
        for text in ["a", "b", "c"] {
            dr.hand_current(text, None, DraftMode::New, None);
        }
        assert_eq!(current(&dr), None, "a handover writes nothing");
        assert!(dr.write_handed().unwrap());
        assert_eq!(current(&dr).as_deref(), Some("c"));
        assert!(!dr.write_handed().unwrap(), "nothing left to write");
    }

    /// A read right after a handover sees the text handed, written or not: a dismissal keeps it, and a save of that text
    /// clears it.
    #[test]
    fn a_read_after_a_handover_sees_the_new_text() {
        let (_d, dr) = setup(10, 7);
        dr.hand_current("abc", None, DraftMode::New, None);
        let d = dr.dismiss_current(t("2026-11-08T10:00:00Z")).unwrap().expect("an entry");
        assert_eq!(d.text.trim(), "abc");
        dr.hand_current("abc", None, DraftMode::New, None);
        assert!(dr.clear_current_if("abc").unwrap());
        assert_eq!(current(&dr), None);
        assert!(!dr.write_handed().unwrap(), "the reads wrote it");
    }

    /// A write of the current draft made directly is newer than what was handed: that goes unwritten.
    #[test]
    fn a_newer_direct_write_drops_what_was_handed() {
        let (_d, dr) = setup(10, 7);
        dr.hand_current("old", None, DraftMode::New, None);
        dr.save_current("new", None, DraftMode::New, None).unwrap();
        assert!(!dr.write_handed().unwrap());
        assert_eq!(current(&dr).as_deref(), Some("new"));
    }

    #[test]
    fn a_handed_clear_clears() {
        let (_d, dr) = setup(10, 7);
        dr.save_current("x", None, DraftMode::New, None).unwrap();
        dr.hand_clear();
        assert_eq!(current(&dr).as_deref(), Some("x"), "not yet");
        assert!(dr.write_handed().unwrap());
        assert!(!dr.current_path().exists());
    }

    /// A handover takes the handed slot's lock alone, so it never waits on a draft write, even one held. A read meanwhile
    /// still sees the text handed (it writes it, under the drafts lock), and the write held then finds nothing left.
    #[test]
    fn a_handover_never_waits_on_a_held_write() {
        let d = TempDir::new().unwrap();
        let dr = Arc::new(Drafts::new(d.path(), 10, 7));
        let hold = dr.hold_writes();
        dr.hand_current("abc", None, DraftMode::New, None);
        let (done, finished) = std::sync::mpsc::channel();
        let writer = {
            let dr = dr.clone();
            std::thread::spawn(move || {
                let wrote = dr.write_handed().unwrap();
                done.send(()).unwrap();
                wrote
            })
        };
        assert!(finished.recv_timeout(std::time::Duration::from_millis(50)).is_err(), "the write waits on the hold");
        let got = dr.dismiss_current(t("2026-11-08T10:00:00Z")).unwrap().expect("an entry");
        assert_eq!(got.text.trim(), "abc");
        drop(hold);
        assert!(!writer.join().unwrap(), "the read wrote it: nothing left");
    }

    #[test]
    fn count_sees_text_handed_and_not_yet_written() {
        let (_d, dr) = setup(10, 7);
        dr.hand_current("abc", None, DraftMode::New, None);
        assert_eq!(dr.count().unwrap(), 1);
    }

    /// Text handed that can't be written stays handed (the store keeps it until it is written), unless newer text takes
    /// its place: the next try writes it.
    #[test]
    fn handed_text_that_cant_be_written_stays_handed() {
        let d = TempDir::new().unwrap();
        let dir = d.path().join("hidden");
        fs::write(&dir, "in the way").unwrap();
        let dr = Drafts::new(&dir, 10, 7);
        dr.hand_current("abc", None, DraftMode::New, None);
        assert!(dr.write_handed().is_err());
        fs::remove_file(&dir).unwrap();
        assert!(dr.write_handed().unwrap());
        assert_eq!(current(&dr).as_deref(), Some("abc"));
    }
}
