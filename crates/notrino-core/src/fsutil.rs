use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use crate::hidden;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// The suffix of `atomic_write`'s temp files, which are named `.<name>.<pid>.<n>.notrino-tmp`.
pub const TEMP_SUFFIX: &str = ".notrino-tmp";
/// The suffix older versions used; their leftovers are still cleaned up.
pub const LEGACY_TEMP_SUFFIX: &str = ".jot-tmp";
/// How old a temp file must be before `clear_temp_leftovers` removes it, in the usual call.
pub const LEFTOVER_MIN_AGE: Duration = Duration::from_secs(3600);

/// True for a name `atomic_write` (this version or an older one) could leave behind: it starts
/// with `.` and ends with `TEMP_SUFFIX` or `LEGACY_TEMP_SUFFIX`.
pub fn is_temp_leftover(name: &str) -> bool {
    name.starts_with('.') && (name.ends_with(TEMP_SUFFIX) || name.ends_with(LEGACY_TEMP_SUFFIX))
}

/// The unique hidden temp path next to `path`: `.<name>.<pid>.<n>.notrino-tmp`. Nothing is made there.
pub(crate) fn temp_path(path: &Path) -> io::Result<PathBuf> {
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no file name"))?
        .to_string_lossy();
    let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    Ok(path.with_file_name(format!(".{name}.{}.{n}{TEMP_SUFFIX}", std::process::id())))
}

/// Removes the temp leftovers directly in `dir` (no recursion): regular files (symlinks are not
/// followed) that pass `is_temp_leftover` and were last modified at least `min_age` ago. A
/// future mtime counts as young. Returns how many it removed; errors are skipped.
pub fn clear_temp_leftovers(dir: &Path, min_age: Duration) -> usize {
    let now = SystemTime::now();
    let Ok(entries) = fs::read_dir(dir) else { return 0 };
    let mut removed = 0;
    for e in entries.flatten() {
        if !e.file_type().is_ok_and(|k| k.is_file()) || !is_temp_leftover(&e.file_name().to_string_lossy()) {
            continue;
        }
        let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| now.duration_since(t).ok()).is_some_and(|age| age >= min_age);
        if old && fs::remove_file(e.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// Writes via a uniquely named hidden temp file (`.<name>.<pid>.<n>.notrino-tmp`) + rename, so
/// concurrent writers to the same path never share a temp file. The temp name starts with
/// `.`, so `is_note_file` (and the watcher) ignore it. It is `atomic_write_checked` with a check
/// that always passes.
///
/// The replace keeps the file: a symlinked `path` is written through (the temp file sits next
/// to the target, the rename replaces the target, and the link stays), and an existing target's
/// permissions, extended attributes (Finder tags) and ACL go onto the temp file before the
/// rename. A failure to copy those is ignored. The temp file is always a new file, never wider
/// than the target (`create_temp`). After the rename the folder is synced; an error there is
/// ignored too, since the rename has happened. Any error before the rename leaves the old file
/// as it was and removes the temp file.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    atomic_write_checked(path, bytes, || Ok(()))
}

/// `atomic_write` that runs `before_rename` once the temp file is written, flushed and closed, and
/// renames only when it is `Ok`. On `Err` the temp file is removed, the target is left as it was,
/// and that error is returned. It is the last moment to check the target is still the file the
/// bytes were made from.
pub fn atomic_write_checked(path: &Path, bytes: &[u8], before_rename: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    folder_gate(path);
    let target = match fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => fs::canonicalize(path)?,
        _ => path.to_path_buf(),
    };
    let old = fs::metadata(&target).ok();
    let (tmp, f) = create_temp(&target, old.as_ref())?;
    let res = (|| {
        let mut f = f;
        f.write_all(bytes)?;
        if let Some(old) = &old {
            let _ = f.set_permissions(old.permissions());
            #[cfg(target_os = "macos")]
            copy_xattrs_and_acl(&target, &tmp);
        }
        sync_file(&f)?;
        drop(f);
        before_rename()?;
        fs::rename(&tmp, &target)
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
        return res;
    }
    sync_dir(target.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new(".")));
    Ok(())
}

/// Read-only, or on macOS locked or append-only (`st_flags` & (UF_IMMUTABLE 0x2 | UF_APPEND 0x4 | SF_IMMUTABLE
/// 0x0002_0000 | SF_APPEND 0x0004_0000)): a copy of it would be too, and such a file can't be renamed or removed.
pub fn is_locked(meta: &fs::Metadata) -> bool {
    #[cfg(target_os = "macos")]
    {
        use std::os::macos::fs::MetadataExt;
        if meta.st_flags() & (libc::UF_IMMUTABLE | libc::UF_APPEND | libc::SF_IMMUTABLE | libc::SF_APPEND) != 0 {
            return true;
        }
    }
    meta.permissions().readonly()
}

/// How many temp names `create_temp` tries before it gives up on names that are taken.
const TEMP_TRIES: usize = 8;

/// Makes `atomic_write`'s temp file for `target`: always a new file (`create_new`, so neither a file
/// already there nor a link planted at the name is opened), and, on Unix, made with the target's
/// permission bits (`old`'s; 0o644 for a new file), narrowed by the umask, so it is never readable
/// by more users than the note. A name already taken (a crash's leftover from a process that had
/// the same pid) is left alone and the next one is tried.
pub(crate) fn create_temp(target: &Path, old: Option<&fs::Metadata>) -> io::Result<(PathBuf, File)> {
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        opts.mode(old.map_or(0o644, |m| m.permissions().mode() & 0o777));
    }
    #[cfg(not(unix))]
    let _ = old;
    let mut tries = 1;
    loop {
        let tmp = temp_path(target)?;
        match opts.open(&tmp) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && tries < TEMP_TRIES => tries += 1,
            r => return r.map(|f| (tmp, f)),
        }
    }
}

/// Flushes `f`'s data to the disk. On macOS that is `F_FULLFSYNC` (a plain fsync stops at the drive's cache); a
/// volume that rejects it (some network and FAT/exFAT volumes) gets a plain `fsync` instead, since refusing the
/// write would lose more than the weaker flush. Elsewhere it is `sync_all`.
pub fn sync_file(f: &File) -> io::Result<()> {
    #[cfg(test)]
    SYNCED.with(|n| n.set(n.get() + 1));
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::io::AsRawFd;
        sync_file_with(
            f,
            // SAFETY: `f` is an open descriptor for the whole call.
            |f| if unsafe { libc::fcntl(f.as_raw_fd(), libc::F_FULLFSYNC) } == -1 { Err(io::Error::last_os_error()) } else { Ok(()) },
            // SAFETY: as above.
            |f| if unsafe { libc::fsync(f.as_raw_fd()) } == -1 { Err(io::Error::last_os_error()) } else { Ok(()) },
        )
    }
    #[cfg(not(target_os = "macos"))]
    f.sync_all()
}

#[cfg(test)]
thread_local! {
    /// How many files `sync_file` flushed on this thread: a test checks a write goes through it.
    pub(crate) static SYNCED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// `sync_file`'s logic with the two syscalls as parameters, so a test can make the full sync fail.
#[cfg(target_os = "macos")]
fn sync_file_with(
    f: &File,
    full: impl FnOnce(&File) -> io::Result<()>,
    plain: impl FnOnce(&File) -> io::Result<()>,
) -> io::Result<()> {
    match full(f) {
        Err(e) if e.raw_os_error().is_some_and(full_sync_unsupported) => plain(f),
        r => r,
    }
}

/// Whether `errno` from `F_FULLFSYNC` means the volume doesn't do it (as opposed to a failed write).
#[cfg(target_os = "macos")]
pub fn full_sync_unsupported(errno: i32) -> bool {
    matches!(errno, libc::ENOTSUP | libc::EOPNOTSUPP | libc::EINVAL | libc::ENOTTY | libc::ENOSYS)
}

/// Opens the file `path` to flush it: read-only, except on Windows, which flushes only through a handle that may write.
pub(crate) fn open_to_flush(path: &Path) -> io::Result<File> {
    let mut o = fs::OpenOptions::new();
    if cfg!(windows) {
        o.write(true);
    } else {
        o.read(true);
    }
    o.open(path)
}

/// Records the renames and new entries in `dir` on disk, best effort: errors are ignored. A plain
/// fsync is enough there; the files themselves had the full flush before (`sync_file`: F_FULLFSYNC
/// on macOS, a plain fsync on a volume that rejects it).
pub(crate) fn sync_dir(dir: &Path) {
    if let Ok(d) = File::open(dir) {
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            // SAFETY: `d` is an open descriptor for the whole call.
            let _ = unsafe { libc::fsync(d.as_raw_fd()) };
        }
        #[cfg(not(unix))]
        let _ = d.sync_all();
    }
}

/// Copies `from`'s extended attributes and ACL onto `to`, best effort: it never touches data.
#[cfg(target_os = "macos")]
fn copy_xattrs_and_acl(from: &Path, to: &Path) {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let (Ok(from), Ok(to)) = (CString::new(from.as_os_str().as_bytes()), CString::new(to.as_os_str().as_bytes())) else {
        return;
    };
    // SAFETY: both are valid NUL-terminated paths, and a null state is allowed.
    unsafe { libc::copyfile(from.as_ptr(), to.as_ptr(), std::ptr::null_mut(), libc::COPYFILE_XATTR | libc::COPYFILE_ACL) };
}

/// Removes the temp files a crash left behind: files under `root` whose name starts with `.`
/// and ends with `TEMP_SUFFIX` or `LEGACY_TEMP_SUFFIX` (`is_temp_leftover`) and that were last modified more than `older_than` ago. It walks
/// non-hidden folders and the hidden folder (`hidden::DIR`, and `hidden::LEGACY_DIR` from older versions), never
/// follows a folder symlink, skips whatever it can't read or remove, and returns how many it removed.
pub fn sweep_temps(root: &Path, older_than: Duration) -> usize {
    let now = SystemTime::now();
    let mut removed = 0;
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for e in entries.flatten() {
            let Ok(kind) = e.file_type() else { continue };
            let name = e.file_name();
            let name = name.to_string_lossy();
            if kind.is_dir() {
                if !name.starts_with('.') || name == hidden::DIR || name == hidden::LEGACY_DIR {
                    dirs.push(e.path());
                }
            } else if kind.is_file() && is_temp_leftover(&name) {
                let stale = e
                    .metadata()
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| now.duration_since(t).ok())
                    .is_some_and(|age| age > older_than);
                if stale && fs::remove_file(e.path()).is_ok() {
                    removed += 1;
                }
            }
        }
    }
    removed
}

/// Which folder a path names, so a folder renamed away and another made at its path tell apart: on Unix its device and
/// inode; elsewhere its canonical path (hashed, so the id stays `Copy`), which a new folder at the same path shares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FolderId {
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(not(unix))]
    path: u64,
}

/// The id of whatever `path` names (a link is followed).
pub fn folder_id(path: &Path) -> io::Result<FolderId> {
    id_of(path, &fs::metadata(path)?)
}

/// `folder_id` of `path`, whose metadata is `m`.
#[cfg(unix)]
fn id_of(_: &Path, m: &fs::Metadata) -> io::Result<FolderId> {
    use std::os::unix::fs::MetadataExt;
    Ok(FolderId { dev: m.dev(), ino: m.ino() })
}

#[cfg(not(unix))]
fn id_of(path: &Path, _: &fs::Metadata) -> io::Result<FolderId> {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    fs::canonicalize(path)?.hash(&mut h);
    Ok(FolderId { path: h.finish() })
}

/// The notes folder a write was meant for is gone: missing, not a folder, or another folder at its path.
#[derive(Debug)]
pub struct RootGone {
    pub root: PathBuf,
}

impl std::fmt::Display for RootGone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "notes folder {} is gone or was replaced", self.root.display())
    }
}

impl std::error::Error for RootGone {}

/// The error for a notes folder `root` that is gone: kind `NotFound`, carrying a `RootGone`.
pub fn root_gone(root: &Path) -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, RootGone { root: root.to_path_buf() })
}

/// Whether `e` is `root_gone`'s, not just any `NotFound`.
pub fn is_root_gone(e: &io::Error) -> bool {
    e.get_ref().is_some_and(|inner| inner.is::<RootGone>())
}

/// The notes folder as it was when opened. Every write checks it is still that folder, and folders are made only below
/// it, one level at a time: a folder renamed away, unmounted or replaced is never made again or written into. Clones
/// share what the guard holds to, so one that re-arms (`check`) re-arms them all.
#[derive(Clone, Debug)]
pub struct RootGuard {
    root: PathBuf,
    armed: std::sync::Arc<std::sync::Mutex<Armed>>,
}

/// What a `RootGuard` holds to.
#[derive(Debug)]
struct Armed {
    /// The folder at the root now (at open, or since the last re-arm).
    id: FolderId,
    /// The folder's id file below the root and the id it holds (`RootGuard::mark`).
    mark: Option<(PathBuf, String)>,
}

/// The id in the id file `file`: `None` when there is none, or it holds no id.
fn read_mark(file: &Path) -> io::Result<Option<String>> {
    match fs::read_to_string(file) {
        Ok(s) => Ok(Some(s.trim().to_string()).filter(|id| ulid::Ulid::from_string(id).is_ok())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

impl RootGuard {
    /// The guard on the folder `root`, which must exist (`NotFound` otherwise) and be a folder.
    pub fn new(root: &Path) -> io::Result<RootGuard> {
        let m = fs::metadata(root)?;
        if !m.is_dir() {
            return Err(io::Error::new(io::ErrorKind::NotADirectory, format!("{} is not a folder", root.display())));
        }
        let armed = Armed { id: id_of(root, &m)?, mark: None };
        Ok(RootGuard { root: root.to_path_buf(), armed: std::sync::Arc::new(std::sync::Mutex::new(armed)) })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn armed(&self) -> std::sync::MutexGuard<'_, Armed> {
        self.armed.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Gives the guard (and its clones) the notes folder's id, so it knows the folder again after a remount gives it a
    /// new device number (`check`): the id in this computer's id file in `hidden` (`hidden::folder_id_name`), `hidden`
    /// being the hidden folder in use, below the root (`InvalidInput` otherwise). Only that file is read and written.
    /// When it is missing, the old `folder-id` (when it holds an id) is the starting id, else a random one; it is
    /// written (`atomic_write`). The old file is never written or removed. An `Err` leaves the guard as it was,
    /// holding to the folder's device and inode alone.
    pub fn mark(&self, hidden: &Path, computer: ulid::Ulid) -> io::Result<()> {
        if !hidden.starts_with(&self.root) || hidden == self.root {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{} is not below the notes folder {}", hidden.display(), self.root.display())));
        }
        let file = hidden.join(hidden::folder_id_name(computer));
        let id = match read_mark(&file)? {
            Some(id) => id,
            None => {
                self.check()?;
                let id = read_mark(&hidden.join(hidden::FOLDER_ID))?.unwrap_or_else(|| ulid::Ulid::new().to_string());
                atomic_write(&file, id.as_bytes())?;
                id
            }
        };
        self.armed().mark = Some((file, id));
        Ok(())
    }

    /// `root_gone` when the folder is missing, isn't a folder, or is another folder than the one opened. Another folder
    /// whose id file holds the id the guard was given (`mark`) is the same notes folder, remounted or put back: the guard
    /// holds to it from then on. Nothing is made here. Any other error looking at it (a stalled mount, say) is returned
    /// as it is.
    pub fn check(&self) -> io::Result<()> {
        let gone = |e: io::Error| match e.kind() {
            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => root_gone(&self.root),
            _ => e,
        };
        let m = fs::metadata(&self.root).map_err(gone)?;
        if !m.is_dir() {
            return Err(root_gone(&self.root));
        }
        let now = id_of(&self.root, &m).map_err(gone)?;
        let mut armed = self.armed();
        if now == armed.id {
            return Ok(());
        }
        match &armed.mark {
            Some((file, id)) if read_mark(file).ok().flatten().as_ref() == Some(id) => {
                log::info!("notes folder {} is back (its id file matches); writing to it again", self.root.display());
                armed.id = now;
                Ok(())
            }
            _ => Err(root_gone(&self.root)),
        }
    }

    /// Checks, then makes `dir`'s missing folders below the root, one `fs::create_dir` at a time, so the root itself
    /// is never made. `dir` must be the root or a plain path below it (`InvalidInput` otherwise: no `..`).
    pub fn create_dir(&self, dir: &Path) -> io::Result<()> {
        let rel = dir
            .strip_prefix(&self.root)
            .ok()
            .filter(|rel| rel.components().all(|c| matches!(c, std::path::Component::Normal(_))))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, format!("{} is not in the notes folder {}", dir.display(), self.root.display())))?;
        self.check()?;
        if dir.is_dir() {
            return Ok(());
        }
        let mut at = self.root.clone();
        for c in rel.components() {
            at.push(c);
            match fs::create_dir(&at) {
                Ok(()) => {}
                // There already, made meanwhile, or in a read-only folder that has it: as `create_dir_all`.
                Err(_) if at.is_dir() => {}
                // The folder it goes in went away: the root, or one below it.
                Err(e) if e.kind() == io::ErrorKind::NotFound => return self.check().and(Err(e)),
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}

pub fn content_hash(bytes: &[u8]) -> [u8; 32] {
    *blake3::hash(bytes).as_bytes()
}

/// `content_hash` as lowercase hex: the form of a save's `base_hash` (`NoteStore::read_for_edit`) and of the history's
/// hashes.
pub fn hex_hash(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

/// `rename(from, to)` in one step that fails with `EEXIST` (`AlreadyExists`) when `to` exists: `renamex_np` with
/// `RENAME_EXCL`.
#[cfg(target_os = "macos")]
fn rename_excl(from: &Path, to: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let c = |p: &Path| CString::new(p.as_os_str().as_bytes()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput));
    let (from, to) = (c(from)?, c(to)?);
    // SAFETY: both are valid NUL-terminated paths that live through the call.
    if unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Renames `from` to `to`, never over a file there: a name that's taken is `AlreadyExists`, and a `from` that's gone
/// is `NotFound`. On macOS it's one rename that refuses a taken name. Elsewhere, and on a macOS volume that can't do
/// that, `to` is made a hard link to `from`, which fails when the name is taken, then `from` goes; where hard links
/// aren't supported either, the name is checked, then renamed.
pub fn rename_no_clobber(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    match rename_excl(from, to) {
        Err(e) if matches!(e.raw_os_error(), Some(libc::ENOTSUP | libc::EINVAL)) => {}
        r => return r,
    }
    match fs::hard_link(from, to) {
        Ok(()) => fs::remove_file(from),
        Err(e) if e.kind() == io::ErrorKind::Unsupported => {
            if fs::symlink_metadata(to).is_ok() {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            fs::rename(from, to)
        }
        Err(e) => Err(e),
    }
}


/// Whether `rel`, a path from the root, is a note's: `*.md`, nothing hidden, no sync leftover or conflict copy
/// (`copies::copy_name`), and not in
/// Nōtrino's own folder (`projects::is_aux`).
pub fn is_note_file(rel: &Path) -> bool {
    if crate::projects::is_aux(rel) {
        return false;
    }
    let comps: Vec<String> = rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
    if comps.is_empty() || comps.iter().any(|c| c.starts_with('.') || c.starts_with("~syncthing~")) {
        return false;
    }
    let name = comps.last().unwrap();
    name.ends_with(".md") && !name.contains(".sync-conflict-") && crate::copies::copy_name(rel).is_none()
}

/// `folder_gate` without the `test-seams` feature: nothing.
#[cfg(not(any(test, feature = "test-seams")))]
#[inline(always)]
pub fn folder_gate(_path: &Path) {}

/// Blocks while `path` is under a folder a test holds (`hold_folder`), as a file-system call on a notes folder that
/// stopped answering would: reads, writes and stats alike. The calls a stall test times go through it first. With no
/// hold alive anywhere it costs one atomic load.
#[cfg(any(test, feature = "test-seams"))]
pub fn folder_gate(path: &Path) {
    use held::{lock, Held, FREED, HOLDS};
    if HOLDS.load(Ordering::SeqCst) == 0 {
        return;
    }
    let under = |h: &Held| h.roots.iter().any(|r| path.starts_with(r));
    let mut h = lock();
    if !under(&h) {
        return;
    }
    h.waiting.push(path.to_path_buf());
    let mut h = FREED.wait_while(h, |h| under(h)).unwrap_or_else(|e| e.into_inner());
    if let Some(i) = h.waiting.iter().position(|p| p == path) {
        h.waiting.swap_remove(i);
    }
}

/// Holds the folder `root` (`folder_gate`) until it drops: every gated call under it blocks meanwhile. Holds of other
/// folders, other tests', are apart.
#[cfg(any(test, feature = "test-seams"))]
pub fn hold_folder(root: &Path) -> FolderHold {
    let mut h = held::lock();
    h.roots.push(root.to_path_buf());
    held::HOLDS.fetch_add(1, Ordering::SeqCst);
    FolderHold { root: root.to_path_buf() }
}

/// How many threads are blocked in `folder_gate` on a path under `root` now.
#[cfg(any(test, feature = "test-seams"))]
pub fn folder_waiters(root: &Path) -> usize {
    held::lock().waiting.iter().filter(|p| p.starts_with(root)).count()
}

/// A folder held (`hold_folder`). It can be dropped on any thread; the threads it blocked go on then.
#[cfg(any(test, feature = "test-seams"))]
#[must_use = "the hold ends when it drops"]
pub struct FolderHold {
    root: PathBuf,
}

#[cfg(any(test, feature = "test-seams"))]
impl Drop for FolderHold {
    fn drop(&mut self) {
        let mut h = held::lock();
        if let Some(i) = h.roots.iter().position(|r| *r == self.root) {
            h.roots.swap_remove(i);
            held::HOLDS.fetch_sub(1, Ordering::SeqCst);
        }
        drop(h);
        held::FREED.notify_all();
    }
}

/// The folders held (`hold_folder`), process-wide: tests run side by side, each on its own folder.
#[cfg(any(test, feature = "test-seams"))]
mod held {
    use std::path::PathBuf;
    use std::sync::atomic::AtomicUsize;
    use std::sync::{Condvar, Mutex, MutexGuard};

    /// The holds alive: the gate's fast path.
    pub(super) static HOLDS: AtomicUsize = AtomicUsize::new(0);
    static HELD: Mutex<Held> = Mutex::new(Held { roots: Vec::new(), waiting: Vec::new() });
    /// Woken as each hold drops.
    pub(super) static FREED: Condvar = Condvar::new();

    pub(super) struct Held {
        /// One entry per hold alive.
        pub(super) roots: Vec<PathBuf>,
        /// The path of each thread blocked in the gate.
        pub(super) waiting: Vec<PathBuf>,
    }

    /// Poison-tolerant: a test that panicked holding it must not wedge the others.
    pub(super) fn lock() -> MutexGuard<'static, Held> {
        HELD.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn note_file_cases() {
        for (p, e) in [
            ("a/b.md", true),
            ("a/.hidden.md", false),
            ("a/n.sync-conflict-20261108-1234-ABC.md", false),
            ("a/~syncthing~n.md.tmp", false),
            ("a/.syncthing.n.md.tmp", false),
            ("a/n.txt", false),
            ("a/n (Ana's conflicted copy 2026-11-21).md", false),
            ("a/n [Conflict].md", false),
            ("a/n (notrino conflict 2026-11-23 104205).md", false),
            ("Meeting 2.md", true),
        ] {
            assert_eq!(is_note_file(Path::new(p)), e, "{p}");
        }
        for hidden in [crate::hidden::DIR, crate::hidden::LEGACY_DIR] {
            assert!(!is_note_file(&Path::new(hidden).join("x.md")), "{hidden}");
        }
    }

    #[test]
    fn atomic_write_overwrites_no_tmp() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("n.md");
        atomic_write(&p, b"one").unwrap();
        atomic_write(&p, b"two").unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"two");
        let names: Vec<_> = fs::read_dir(d.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names.len(), 1);
        assert_eq!(content_hash(b"a"), content_hash(b"a"));
    }

    #[test]
    fn concurrent_atomic_writes_never_fail() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("n.md");
        std::thread::scope(|s| {
            for i in 0..8 {
                let p = &p;
                s.spawn(move || {
                    for j in 0..20 {
                        atomic_write(p, format!("{i}-{j}").as_bytes()).unwrap();
                    }
                });
            }
        });
        let names: Vec<_> = fs::read_dir(d.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, ["n.md"], "no temp files left behind");
        assert!(!is_note_file(Path::new(".n.md.123.4.jot-tmp")));
    }

    /// The temp files `atomic_write` has in `dir` right now.
    fn temps_in(dir: &Path) -> Vec<PathBuf> {
        fs::read_dir(dir).unwrap().flatten().map(|e| e.path()).filter(|p| is_temp_leftover(&p.file_name().unwrap().to_string_lossy())).collect()
    }

    #[test]
    fn a_failed_check_before_rename_leaves_the_target_and_no_temp() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("n.md");
        fs::write(&p, "old").unwrap();
        let e = atomic_write_checked(&p, b"new", || {
            let t = temps_in(d.path());
            assert_eq!(t.len(), 1, "{t:?}");
            assert_eq!(fs::read(&t[0]).unwrap(), b"new", "the check runs after the temp file is written");
            Err(io::Error::other("changed"))
        })
        .unwrap_err();
        assert_eq!(e.to_string(), "changed");
        assert_eq!(fs::read(&p).unwrap(), b"old");
        let names: Vec<_> = fs::read_dir(d.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, ["n.md"], "no temp file left behind");
        // A check that passes lets the rename happen.
        let ran = std::cell::Cell::new(false);
        atomic_write_checked(&p, b"new", || {
            ran.set(true);
            Ok(())
        })
        .unwrap();
        assert!(ran.get());
        assert_eq!(fs::read(&p).unwrap(), b"new");
    }

    #[cfg(unix)]
    #[test]
    fn the_temp_file_starts_with_the_notes_mode() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("n.md");
        fs::write(&p, "a").unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o600)).unwrap();
        atomic_write_checked(&p, b"b", || {
            let t = temps_in(d.path());
            assert_eq!(t.len(), 1, "{t:?}");
            assert_eq!(fs::metadata(&t[0]).unwrap().permissions().mode() & 0o777, 0o600);
            Ok(())
        })
        .unwrap();
        assert_eq!(fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
    }

    /// The mode a temp file is made with, before anything else touches it: never wider than the note's
    /// (0o644 for a new one), and still writable when the note is read-only.
    #[cfg(unix)]
    #[test]
    fn a_temp_file_is_made_no_wider_than_the_note() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("n.md");
        fs::write(&p, "a").unwrap();
        for note in [0o600, 0o640, 0o400] {
            fs::set_permissions(&p, fs::Permissions::from_mode(note)).unwrap();
            let (tmp, mut f) = create_temp(&p, Some(&fs::metadata(&p).unwrap())).unwrap();
            let mode = fs::metadata(&tmp).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode & !note, 0, "{note:o}: the temp file was made {mode:o}");
            f.write_all(b"x").unwrap();
            fs::remove_file(&tmp).unwrap();
        }
        let (tmp, _f) = create_temp(&d.path().join("new.md"), None).unwrap();
        let mode = fs::metadata(&tmp).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode & !0o644, 0, "a new note's temp file was made {mode:o}");
    }

    /// A temp name already taken (a crash's leftover from a process with the same pid) is never opened
    /// or removed: the write takes the next name.
    #[test]
    fn a_taken_temp_name_is_skipped_and_kept() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("n.md");
        let next = TMP_SEQ.load(Ordering::Relaxed);
        let taken: Vec<PathBuf> = (next..next + 3).map(|n| d.path().join(format!(".n.md.{}.{n}{TEMP_SUFFIX}", std::process::id()))).collect();
        for t in &taken {
            fs::write(t, "someone else's").unwrap();
        }
        atomic_write(&p, b"note").unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"note");
        for t in &taken {
            assert_eq!(fs::read(t).unwrap(), b"someone else's", "{}", t.display());
        }
        assert_eq!(temps_in(d.path()).len(), 3, "only the taken names");
    }

    #[cfg(unix)]
    #[test]
    fn a_write_through_a_symlink_replaces_the_target_and_keeps_the_link() {
        let d = tempfile::tempdir().unwrap();
        let (t, l) = (d.path().join("real.md"), d.path().join("link.md"));
        fs::write(&t, "old").unwrap();
        std::os::unix::fs::symlink(&t, &l).unwrap();
        atomic_write(&l, b"new").unwrap();
        assert!(fs::symlink_metadata(&l).unwrap().file_type().is_symlink());
        assert_eq!(fs::read_to_string(&t).unwrap(), "new");
    }

    #[cfg(unix)]
    #[test]
    fn a_write_through_a_dangling_symlink_fails_and_changes_nothing() {
        let d = tempfile::tempdir().unwrap();
        let l = d.path().join("link.md");
        std::os::unix::fs::symlink(d.path().join("gone/real.md"), &l).unwrap();
        assert!(atomic_write(&l, b"new").is_err());
        assert!(fs::symlink_metadata(&l).unwrap().file_type().is_symlink());
        let names: Vec<_> = fs::read_dir(d.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, ["link.md"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_write_keeps_the_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("n.md");
        fs::write(&p, "a").unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o600)).unwrap();
        atomic_write(&p, b"b").unwrap();
        assert_eq!(fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
    }

    #[cfg(target_os = "macos")]
    fn set_xattr(p: &Path, name: &str, value: &[u8]) {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let (p, n) = (CString::new(p.as_os_str().as_bytes()).unwrap(), CString::new(name).unwrap());
        let r = unsafe { libc::setxattr(p.as_ptr(), n.as_ptr(), value.as_ptr().cast(), value.len(), 0, 0) };
        assert_eq!(r, 0, "setxattr: {}", io::Error::last_os_error());
    }

    #[cfg(target_os = "macos")]
    fn get_xattr(p: &Path, name: &str) -> Option<Vec<u8>> {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let (p, n) = (CString::new(p.as_os_str().as_bytes()).unwrap(), CString::new(name).unwrap());
        let mut buf = vec![0u8; 256];
        let len = unsafe { libc::getxattr(p.as_ptr(), n.as_ptr(), buf.as_mut_ptr().cast(), buf.len(), 0, 0) };
        (len >= 0).then(|| {
            buf.truncate(len as usize);
            buf
        })
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_write_keeps_extended_attributes() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("n.md");
        fs::write(&p, "a").unwrap();
        set_xattr(&p, "org.notrino.test", b"tag");
        atomic_write(&p, b"b").unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"b");
        assert_eq!(get_xattr(&p, "org.notrino.test").as_deref(), Some(&b"tag"[..]));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_read_only_note_keeps_its_mode_and_attributes() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("n.md");
        fs::write(&p, "a").unwrap();
        set_xattr(&p, "org.notrino.test", b"tag");
        fs::set_permissions(&p, fs::Permissions::from_mode(0o444)).unwrap();
        atomic_write(&p, b"b").unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"b");
        assert_eq!(fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o444);
        assert_eq!(get_xattr(&p, "org.notrino.test").as_deref(), Some(&b"tag"[..]));
    }

    #[test]
    fn sweep_removes_old_temp_files_only() {
        use crate::hidden::{DIR, LEGACY_DIR};
        let d = tempfile::tempdir().unwrap();
        let r = d.path();
        let draft = format!("{DIR}/drafts/01JCAAAAAAAAAAAAAAAAAAAAAA");
        for dir in ["", "2026/11", LEGACY_DIR, &draft, ".git"] {
            fs::create_dir_all(r.join(dir)).unwrap();
        }
        let old = |p: &str| {
            let f = fs::File::create(r.join(p)).unwrap();
            f.set_modified(std::time::SystemTime::now() - Duration::from_secs(3600)).unwrap();
        };
        for p in [
            ".a.md.1.0.jot-tmp".to_string(),
            "2026/11/.b.md.1.1.notrino-tmp".into(),
            format!("{LEGACY_DIR}/.draft.md.1.2.jot-tmp"),
            format!("{LEGACY_DIR}/.d.md.1.5.notrino-tmp"),
            format!("{DIR}/.draft.md.1.7.notrino-tmp"),
            format!("{draft}/.draft.md.1.8.notrino-tmp"),
            ".git/.c.md.1.3.jot-tmp".into(),
            "2026/11/keep.md".into(),
        ] {
            old(&p);
        }
        fs::write(r.join(".fresh.md.1.4.jot-tmp"), "").unwrap();
        fs::write(r.join(".fresh.md.1.6.notrino-tmp"), "").unwrap();
        assert_eq!(sweep_temps(r, Duration::from_secs(600)), 6);
        assert!(r.join(".fresh.md.1.4.jot-tmp").exists() && r.join(".fresh.md.1.6.notrino-tmp").exists() && r.join(".git/.c.md.1.3.jot-tmp").exists() && r.join("2026/11/keep.md").exists());
    }

    #[test]
    fn temp_leftover_names() {
        for (n, e) in [(".n.md.1.2.notrino-tmp", true), (".n.md.1.2.jot-tmp", true), ("n.md.jot-tmp", false), (".n.md", false), (".n.md.tmp", false)] {
            assert_eq!(is_temp_leftover(n), e, "{n}");
        }
    }

    #[test]
    fn atomic_write_temp_names_end_in_notrino_tmp() {
        let t = temp_path(Path::new("/a/n.md")).unwrap();
        let name = t.file_name().unwrap().to_str().unwrap();
        assert!(name.starts_with(".n.md.") && name.ends_with(".notrino-tmp"), "{name}");
        assert_eq!(TEMP_SUFFIX, ".notrino-tmp");
        assert_eq!(LEGACY_TEMP_SUFFIX, ".jot-tmp");
    }

    #[cfg(unix)]
    #[test]
    fn clear_temp_leftovers_takes_only_old_temp_files() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path();
        let aged = |p: &str, secs: u64| {
            let f = fs::File::create(dir.join(p)).unwrap();
            f.set_modified(SystemTime::now() - Duration::from_secs(secs)).unwrap();
        };
        for p in [".a.md.1.1.jot-tmp", ".b.md.1.1.notrino-tmp", "d.md"] {
            aged(p, 7200);
        }
        aged(".c.md.1.1.jot-tmp", 0);
        // A future mtime counts as young.
        let f = fs::File::create(dir.join(".f.md.1.1.notrino-tmp")).unwrap();
        f.set_modified(SystemTime::now() + Duration::from_secs(7200)).unwrap();
        fs::create_dir(dir.join(".e.jot-tmp")).unwrap();
        // A symlink named like a temp file is not followed or removed.
        std::os::unix::fs::symlink(dir.join("d.md"), dir.join(".g.md.1.1.jot-tmp")).unwrap();
        assert_eq!(clear_temp_leftovers(dir, LEFTOVER_MIN_AGE), 2);
        let mut left: Vec<String> = fs::read_dir(dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        left.sort();
        assert_eq!(left, [".c.md.1.1.jot-tmp", ".e.jot-tmp", ".f.md.1.1.notrino-tmp", ".g.md.1.1.jot-tmp", "d.md"]);
    }

    #[test]
    fn create_dir_makes_only_below_the_root() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("notes");
        fs::create_dir(&root).unwrap();
        let g = RootGuard::new(&root).unwrap();
        assert_eq!(g.root(), root);
        g.check().unwrap();
        g.create_dir(&root.join("a/b/c")).unwrap();
        assert!(root.join("a/b/c").is_dir());
        g.create_dir(&root.join("a/b/c")).unwrap();
        g.create_dir(&root).unwrap();
        for outside in [d.path().join("outside/x"), root.join("../escape")] {
            assert_eq!(g.create_dir(&outside).unwrap_err().kind(), io::ErrorKind::InvalidInput, "{}", outside.display());
        }
        assert!(!d.path().join("outside").exists() && !d.path().join("escape").exists());
        fs::remove_dir_all(&root).unwrap();
        let e = g.create_dir(&root.join("a")).unwrap_err();
        assert!(is_root_gone(&e), "{e}");
        assert_eq!(e.kind(), io::ErrorKind::NotFound);
        assert_eq!(e.to_string(), format!("notes folder {} is gone or was replaced", root.display()));
        assert!(is_root_gone(&g.check().unwrap_err()));
        assert!(!root.exists(), "the root is never made again");
        assert!(!is_root_gone(&io::Error::from(io::ErrorKind::NotFound)));
        fs::write(&root, "a file in its place").unwrap();
        assert!(is_root_gone(&g.check().unwrap_err()));
        assert_eq!(RootGuard::new(&d.path().join("never")).unwrap_err().kind(), io::ErrorKind::NotFound);
    }

    /// Copies the folder `from` to `to` (made here): files and folders.
    #[cfg(unix)]
    fn copy_tree(from: &Path, to: &Path) {
        fs::create_dir(to).unwrap();
        for e in fs::read_dir(from).unwrap().flatten() {
            let (src, dst) = (e.path(), to.join(e.file_name()));
            if e.file_type().unwrap().is_dir() {
                copy_tree(&src, &dst);
            } else {
                fs::copy(&src, &dst).unwrap();
            }
        }
    }

    /// A remount can give the notes folder a new device number, so a new `FolderId`; a copy put back at its path stands
    /// in for that here. The guard (and every clone: the store's) re-arms on a folder whose id file holds its id, and
    /// only then: another folder, one with another id, or an unmounted volume's empty stub stay gone, and nothing is made
    /// in them. Unix only: elsewhere a `FolderId` is the path, which a folder put back keeps.
    #[test]
    fn mark_writes_this_computers_own_file() {
        let d = tempfile::tempdir().unwrap();
        let (root, c1) = (d.path().join("notes"), ulid::Ulid::new());
        let hidden = root.join(hidden::DIR);
        fs::create_dir_all(&hidden).unwrap();
        RootGuard::new(&root).unwrap().mark(&hidden, c1).unwrap();
        let id = fs::read_to_string(hidden.join(hidden::folder_id_name(c1))).unwrap();
        assert!(ulid::Ulid::from_string(&id).is_ok(), "{id:?}");
        assert!(!hidden.join(hidden::FOLDER_ID).exists());
    }

    #[test]
    fn mark_starts_once_from_the_shared_file() {
        let d = tempfile::tempdir().unwrap();
        let (root, c1, u) = (d.path().join("notes"), ulid::Ulid::new(), ulid::Ulid::new().to_string());
        let hidden = root.join(hidden::DIR);
        fs::create_dir_all(&hidden).unwrap();
        fs::write(hidden.join(hidden::FOLDER_ID), &u).unwrap();
        RootGuard::new(&root).unwrap().mark(&hidden, c1).unwrap();
        assert_eq!(fs::read_to_string(hidden.join(hidden::folder_id_name(c1))).unwrap(), u);
        assert_eq!(fs::read_to_string(hidden.join(hidden::FOLDER_ID)).unwrap(), u, "the old file is unchanged");
    }

    #[test]
    fn another_computers_file_is_left_alone() {
        let d = tempfile::tempdir().unwrap();
        let (root, c1, c2, v) = (d.path().join("notes"), ulid::Ulid::new(), ulid::Ulid::new(), ulid::Ulid::new().to_string());
        let hidden = root.join(hidden::DIR);
        fs::create_dir_all(&hidden).unwrap();
        fs::write(hidden.join(hidden::folder_id_name(c2)), &v).unwrap();
        RootGuard::new(&root).unwrap().mark(&hidden, c1).unwrap();
        assert_ne!(fs::read_to_string(hidden.join(hidden::folder_id_name(c1))).unwrap(), v);
        assert_eq!(fs::read_to_string(hidden.join(hidden::folder_id_name(c2))).unwrap(), v);
    }

    #[cfg(unix)]
    #[test]
    fn a_guard_rearms_only_on_a_folder_its_id_file_names() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-11-17T10:00:00Z").unwrap();
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("notes");
        let hidden = root.join(hidden::DIR);
        fs::create_dir_all(&hidden).unwrap();
        let g = RootGuard::new(&root).unwrap();
        let c1 = ulid::Ulid::new();
        g.mark(&hidden, c1).unwrap();
        let id = fs::read_to_string(hidden.join(hidden::folder_id_name(c1))).unwrap();
        assert!(ulid::Ulid::from_string(&id).is_ok(), "{id:?}");
        RootGuard::new(&root).unwrap().mark(&hidden, c1).unwrap();
        assert_eq!(fs::read_to_string(hidden.join(hidden::folder_id_name(c1))).unwrap(), id, "an id there is kept");
        let store = crate::store::NoteStore::open_with_guard(g.clone()).unwrap();
        store.create("before", &[], None, now).unwrap();

        let away = d.path().join("away");
        fs::rename(&root, &away).unwrap();
        copy_tree(&away, &root);
        assert_ne!(folder_id(&root).unwrap(), folder_id(&away).unwrap());
        store.create("after the remount", &[], None, now).unwrap();
        // The store's clone re-armed the guard: it holds to the folder now, id file or not.
        fs::remove_file(hidden.join(hidden::folder_id_name(c1))).unwrap();
        g.check().unwrap();
        fs::write(hidden.join(hidden::folder_id_name(c1)), &id).unwrap();

        let others: [(&str, Option<String>); 3] = [("no id file", None), ("another id", Some(ulid::Ulid::new().to_string())), ("no id at all", Some("x".into()))];
        for (n, (what, file)) in others.into_iter().enumerate() {
            fs::rename(&root, d.path().join(format!("gone-{n}"))).unwrap();
            fs::create_dir_all(&hidden).unwrap();
            if let Some(f) = file {
                fs::write(hidden.join(hidden::folder_id_name(c1)), f).unwrap();
            }
            assert!(is_root_gone(&g.check().unwrap_err()), "{what}");
            assert!(store.create("into another folder", &[], None, now).is_err(), "{what}");
        }
        fs::rename(&root, d.path().join("gone-stub")).unwrap();
        fs::create_dir(&root).unwrap();
        assert!(is_root_gone(&g.check().unwrap_err()), "an empty stub");
        assert!(store.create("into a stub", &[], None, now).is_err());
        assert!(fs::read_dir(&root).unwrap().next().is_none(), "nothing is made in the stub");
        // The first folder back (its id file holds the id): writes go on.
        fs::remove_dir(&root).unwrap();
        fs::rename(&away, &root).unwrap();
        g.check().unwrap();
        store.create("back again", &[], None, now).unwrap();
        // A mark only goes into a hidden folder below the root, and one that can't be written leaves the guard as it was.
        assert_eq!(g.mark(d.path(), c1).unwrap_err().kind(), io::ErrorKind::InvalidInput);
        assert!(RootGuard::new(&root).unwrap().mark(&root.join("missing"), c1).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn sweep_never_follows_a_folder_symlink() {
        let d = tempfile::tempdir().unwrap();
        let (r, outside) = (d.path().join("notes"), d.path().join("outside"));
        fs::create_dir_all(&r).unwrap();
        fs::create_dir_all(&outside).unwrap();
        let f = fs::File::create(outside.join(".x.md.1.0.notrino-tmp")).unwrap();
        f.set_modified(std::time::SystemTime::now() - Duration::from_secs(3600)).unwrap();
        std::os::unix::fs::symlink(&outside, r.join("linked")).unwrap();
        assert_eq!(sweep_temps(&r, Duration::from_secs(600)), 0);
        assert!(outside.join(".x.md.1.0.notrino-tmp").exists());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn an_unsupported_full_sync_falls_back_to_fsync() {
        for e in [libc::ENOTSUP, libc::EOPNOTSUPP, libc::EINVAL, libc::ENOTTY, libc::ENOSYS] {
            assert!(full_sync_unsupported(e), "{e}");
        }
        for e in [libc::EIO, libc::ENOSPC] {
            assert!(!full_sync_unsupported(e), "{e}");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_rejected_full_sync_still_syncs() {
        use std::cell::Cell;
        let d = tempfile::tempdir().unwrap();
        let f = File::create(d.path().join("f")).unwrap();
        let plain = Cell::new(false);
        let r = sync_file_with(&f, |_| Err(io::Error::from_raw_os_error(libc::ENOTSUP)), |_| {
            plain.set(true);
            Ok(())
        });
        assert!(r.is_ok() && plain.get());
        // A real failure is not papered over.
        plain.set(false);
        let r = sync_file_with(&f, |_| Err(io::Error::from_raw_os_error(libc::EIO)), |_| {
            plain.set(true);
            Ok(())
        });
        assert!(r.is_err() && !plain.get());
    }

    #[test]
    fn a_read_only_file_is_locked() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.png");
        fs::write(&p, b"X").unwrap();
        assert!(!is_locked(&fs::metadata(&p).unwrap()));
        let mut read_only = fs::metadata(&p).unwrap().permissions();
        read_only.set_readonly(true);
        fs::set_permissions(&p, read_only).unwrap();
        assert!(is_locked(&fs::metadata(&p).unwrap()));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_file_locked_in_the_finder_or_append_only_is_locked() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.png");
        fs::write(&p, b"X").unwrap();
        let chflags = |flag: &str| std::process::Command::new("chflags").arg(flag).arg(&p).status().unwrap().success();
        assert!(chflags("uchg"));
        let locked = is_locked(&fs::metadata(&p).unwrap());
        // Unlocked before any assert, so the temp folder can go.
        assert!(chflags("nouchg"));
        assert!(locked);
        assert!(!is_locked(&fs::metadata(&p).unwrap()), "unlocked again");
        assert!(chflags("uappnd"));
        let append_only = is_locked(&fs::metadata(&p).unwrap());
        assert!(chflags("nouappnd"));
        assert!(append_only, "append-only");
        assert!(!is_locked(&fs::metadata(&p).unwrap()), "not append-only again");
    }
}
