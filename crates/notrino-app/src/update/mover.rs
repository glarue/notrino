//! Move to Applications: the way out when updates pause because Nōtrino runs from a place it can't replace itself in,
//! the disk image or Gatekeeper's read-only copy of a quarantined download. The app is copied into Applications (or
//! `~/Applications` when this user can't write `/Applications`), its quarantine cleared, and the copy started, so this
//! one can quit. The file work and the question go through a [`MoveOps`], so a test runs it in a temp dir.
use std::io;
use std::path::{Path, PathBuf};

use super::place::Placement;

/// The Applications folder every user's apps go in.
pub const APPLICATIONS: &str = "/Applications";

/// What the move does to files and asks the user. The real one is [`MacOps`].
pub trait MoveOps {
    /// Whether this user can write `/Applications`.
    fn applications_writable(&self) -> bool;
    /// `~/Applications`, which the copy makes when it is missing.
    fn home_applications(&self) -> PathBuf;
    /// Whether anything is at `p`.
    fn exists(&self, p: &Path) -> bool;
    /// Whether `a` and `b` are the same item on disk (false when either is missing).
    fn same_item(&self, a: &Path, b: &Path) -> bool;
    /// The native alert `Replace Nōtrino in Applications?` with Replace and Cancel, Cancel the default: true for Replace.
    fn confirm_replace(&self, dest: &Path) -> bool;
    /// Copies the bundle `from` to `to` (nothing there yet), making `to`'s folder when it is missing. Real: `ditto`.
    fn copy(&self, from: &Path, to: &Path) -> io::Result<()>;
    /// Removes the `com.apple.quarantine` attribute from `p` and everything in it.
    fn clear_quarantine(&self, p: &Path) -> io::Result<()>;
    /// Moves `p` to the Trash. Real: `NSFileManager trashItemAtURL`.
    fn trash(&self, p: &Path) -> io::Result<()>;
    /// Renames `from` to `to`, in the same folder.
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()>;
    /// Deletes `p`, a copy of the move's own that won't be used.
    fn remove(&self, p: &Path) -> io::Result<()>;
    /// Starts the app at `app` as a new instance: `open -n <app> --args --relaunched` (`instance::RELAUNCHED_ARG`), so
    /// it waits for this one to quit.
    fn relaunch(&self, app: &Path) -> io::Result<()>;
}

/// How a move ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Moved {
    /// The app is at this path and started from there: this one quits next.
    Done(PathBuf),
    /// The user kept the copy already in Applications: nothing changed.
    Cancelled,
}

// Why a move failed, as the About card says it (`ctl::move_failed_line`: "Couldn't move Nōtrino: <why>").
/// Nothing to move: not on the disk image, not translocated.
pub const WHY_NOT_MOVABLE: &str = "it isn't on the disk image or translocated";
/// A copy or an old app left by an earlier move couldn't be cleared.
pub const WHY_STALE: &str = "an earlier copy is in the way";
pub const WHY_COPY: &str = "copying it failed";
pub const WHY_QUARANTINE: &str = "its quarantine couldn't be cleared";
/// The app already in Applications couldn't be moved aside for the copy.
pub const WHY_REPLACE: &str = "the one in Applications couldn't be replaced";
pub const WHY_RENAME: &str = "the copy couldn't take its place";
/// The moved copy didn't start.
pub const WHY_START: &str = "the copy didn't open";

/// The bundle's name in Applications.
fn app_name() -> String {
    format!("{}.app", crate::DISPLAY_NAME)
}

/// The name the app a move replaces takes beside it while the copy takes its place, and keeps in the Trash after:
/// `Nōtrino (previous).app`, which the user can find there.
fn previous_name() -> String {
    format!("{} (previous).app", crate::DISPLAY_NAME)
}

/// Moves the app running at `running`, its bundle at `bundle`, into Applications and starts it there:
/// 1. The source is the original of a translocated app (where the user put it), or `bundle` on the disk image.
/// 2. It goes to `/Applications/Nōtrino.app`, or to `~/Applications` (made when missing) when `/Applications` can't be
///    written. An app already there is replaced only after `confirm_replace` says so. When that app is the source itself
///    (a quarantined app in Applications, run translocated), there is nothing to ask: it is replaced by its own copy.
/// 3. The copy is made beside it under a hidden name first, and its quarantine cleared; then it is swapped in
///    (`swap_in`), with an app at the destination at every step: the old app is set aside as `Nōtrino (previous).app`
///    (`previous_name`), the copy takes its name, and only then does the old app go to the Trash, where that name finds
///    it. What an earlier move left behind is cleared first: its copy removed, an old app set aside to the Trash.
/// 4. The copy is started. Then a translocated app's original goes to the Trash. A trash failure is logged, not fatal,
///    and nothing on the disk image is ever trashed.
///
/// `Cancelled` when the user keeps the app already there. An error is the short reason the About card shows (one of
/// the `WHY_` lines; what failed, with its paths and error, is logged), and nothing was started.
pub fn move_to_applications(running: &Placement, bundle: &Path, ops: &dyn MoveOps) -> Result<Moved, String> {
    let (source, original) = match running {
        Placement::Translocated { original } => (original.as_path(), Some(original.as_path())),
        Placement::DiskImage => (bundle, None),
        Placement::Writable | Placement::ReadOnly => return Err(WHY_NOT_MOVABLE.into()),
    };
    let folder = if ops.applications_writable() { PathBuf::from(APPLICATIONS) } else { ops.home_applications() };
    let dest = folder.join(app_name());
    let replacing = ops.exists(&dest);
    // The source itself there (a protected copy, run translocated) needs no question: its own copy loses nothing.
    if replacing && !ops.same_item(source, &dest) && !ops.confirm_replace(&dest) {
        return Ok(Moved::Cancelled);
    }
    let staged = folder.join(format!(".{}.moving", app_name()));
    let aside = folder.join(previous_name());
    if ops.exists(&staged) {
        failed(ops.remove(&staged), WHY_STALE, || format!("couldn't remove {}", staged.display()))?;
    }
    if ops.exists(&aside) {
        failed(ops.trash(&aside), WHY_STALE, || format!("couldn't move {} to the Trash", aside.display()))?;
    }
    swap_in(ops, source, &staged, &aside, &dest, replacing)?;
    failed(ops.relaunch(&dest), WHY_START, || format!("couldn't start {}", dest.display()))?;
    // A translocated app replaced in place: its original is now the app just moved in.
    if let Some(original) = original.filter(|o| !ops.same_item(o, &dest)) {
        if let Err(e) = ops.trash(original) {
            log::warn!("{} moved to {}, but {} couldn't go to the Trash: {e}", crate::DISPLAY_NAME, dest.display(), original.display());
        }
    }
    Ok(Moved::Done(dest))
}

/// Copies `source` to `staged` and clears its quarantine; then, when `replacing`, renames the app at `dest` to `aside`;
/// then renames the copy to `dest`; then trashes `aside` (a failure there is logged: the move is done). So `dest`
/// holds an app at every failure:
/// - before the old app is set aside, nothing else changed, and the copy is removed;
/// - once it is set aside, the copy is never removed: when the copy can't take its place the old app is renamed back,
///   and the copy is left for the next move to clear.
///
/// Stops at the first failure, with its short reason.
fn swap_in(ops: &dyn MoveOps, source: &Path, staged: &Path, aside: &Path, dest: &Path, replacing: bool) -> Result<(), String> {
    let staging = failed(ops.copy(source, staged), WHY_COPY, || format!("couldn't copy {} to {}", source.display(), staged.display()))
        .and_then(|()| failed(ops.clear_quarantine(staged), WHY_QUARANTINE, || format!("couldn't clear the quarantine of {}", staged.display())))
        .and_then(|()| {
            if !replacing {
                return Ok(());
            }
            failed(ops.rename(dest, aside), WHY_REPLACE, || format!("couldn't rename {} to {}", dest.display(), aside.display()))
        });
    if let Err(why) = staging {
        if ops.exists(staged) {
            if let Err(e) = ops.remove(staged) {
                log::warn!("couldn't remove {}: {e}", staged.display());
            }
        }
        return Err(why);
    }
    if let Err(why) = failed(ops.rename(staged, dest), WHY_RENAME, || format!("couldn't rename {} to {}", staged.display(), dest.display())) {
        if replacing {
            if let Err(e) = ops.rename(aside, dest) {
                log::error!("couldn't put {} back at {}: {e}", aside.display(), dest.display());
            }
        } else if let Err(e) = ops.remove(staged) {
            log::warn!("couldn't remove {}: {e}", staged.display());
        }
        return Err(why);
    }
    if replacing {
        if let Err(e) = ops.trash(aside) {
            log::warn!("{} is in place, but the one it replaced couldn't go to the Trash from {}: {e}", dest.display(), aside.display());
        }
    }
    Ok(())
}

/// `r`, or its failure as the short reason `why`, with `what` failed and the error logged.
fn failed(r: io::Result<()>, why: &str, what: impl FnOnce() -> String) -> Result<(), String> {
    r.map_err(|e| {
        log::warn!("{}: {e}", what());
        why.to_owned()
    })
}

/// The real ops: `ditto`, `xattr`, the Finder's Trash, `open`, and an `NSAlert` for the question.
#[cfg(target_os = "macos")]
#[derive(Clone, Copy, Debug, Default)]
pub struct MacOps;

#[cfg(target_os = "macos")]
impl MoveOps for MacOps {
    /// `access(W_OK)` on `/Applications`.
    fn applications_writable(&self) -> bool {
        super::place::mac::may_write(Path::new(APPLICATIONS))
    }

    fn home_applications(&self) -> PathBuf {
        notrino_core::places::home_dir().unwrap_or_else(|| PathBuf::from("/")).join("Applications")
    }

    /// Anything, a broken link too.
    fn exists(&self, p: &Path) -> bool {
        p.symlink_metadata().is_ok()
    }

    /// The same device and inode, whatever the paths' spelling (`Nōtrino` composed or not, any case).
    fn same_item(&self, a: &Path, b: &Path) -> bool {
        use std::os::unix::fs::MetadataExt;
        matches!((a.metadata(), b.metadata()), (Ok(a), Ok(b)) if (a.dev(), a.ino()) == (b.dev(), b.ino()))
    }

    fn confirm_replace(&self, dest: &Path) -> bool {
        log::info!("asking before replacing {}", dest.display());
        mac::confirm_replace()
    }

    /// `ditto`, which makes `to`'s folders.
    fn copy(&self, from: &Path, to: &Path) -> io::Result<()> {
        mac::run(std::process::Command::new("/usr/bin/ditto").arg(from).arg(to))
    }

    /// `xattr -d -r -s`: each item, and each link itself rather than what it points at (a broken link would fail).
    fn clear_quarantine(&self, p: &Path) -> io::Result<()> {
        mac::run(std::process::Command::new("/usr/bin/xattr").args(["-d", "-r", "-s", "com.apple.quarantine"]).arg(p))
    }

    fn trash(&self, p: &Path) -> io::Result<()> {
        crate::platform::trash(p)
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        std::fs::rename(from, to)
    }

    fn remove(&self, p: &Path) -> io::Result<()> {
        crate::platform::delete_item(p)
    }

    /// `open -n <app> --args --relaunched` (`platform::relaunch_command`), which returns once the app is started.
    fn relaunch(&self, app: &Path) -> io::Result<()> {
        let paths = crate::platform::AppPaths { bundle: Some(app.to_path_buf()), exe: PathBuf::new() };
        let (program, args) = crate::platform::relaunch_command(&paths);
        mac::run(std::process::Command::new(program).args(args))
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSAlert, NSAlertSecondButtonReturn};
    use objc2_foundation::NSString;
    use std::io;
    use std::process::Command;

    /// The question before an app already in Applications is replaced.
    const REPLACE_TITLE: &str = "Replace Nōtrino in Applications?";

    /// Runs `cmd` to its end: an error, with what it said on stderr, unless it succeeded.
    pub(super) fn run(cmd: &mut Command) -> io::Result<()> {
        let out = cmd.output()?;
        if out.status.success() {
            return Ok(());
        }
        let said = String::from_utf8_lossy(&out.stderr);
        Err(io::Error::other(format!("{} {}: {}", cmd.get_program().to_string_lossy(), out.status, said.trim())))
    }

    /// Asks `Replace Nōtrino in Applications?` in an app-modal alert, in front: Cancel is the default (Return), with
    /// Replace beside it marked destructive. True for Replace. Main thread only; elsewhere it answers Cancel.
    pub(super) fn confirm_replace() -> bool {
        let Some(mtm) = MainThreadMarker::new() else {
            log::warn!("the replace question was asked off the main thread; taken as Cancel");
            return false;
        };
        crate::platform::activate_app();
        let alert = NSAlert::new(mtm);
        alert.setMessageText(&NSString::from_str(REPLACE_TITLE));
        // Added most prominent first: the first is the default.
        alert.addButtonWithTitle(&NSString::from_str("Cancel"));
        alert.addButtonWithTitle(&NSString::from_str("Replace")).setHasDestructiveAction(true);
        alert.runModal() == NSAlertSecondButtonReturn
    }
}

#[cfg(any(test, feature = "test-support"))]
// Off macOS only the settings' and the app's tests use them, not all of them.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub mod fakes {
    use super::MoveOps;
    use std::cell::{Cell, RefCell};
    use std::fs;
    use std::io;
    use std::path::{Path, PathBuf};
    use tempfile::TempDir;

    /// Where the fakes keep a quarantined download.
    pub const DOWNLOADS: &str = "/Users/someone/Downloads/Nōtrino.app";
    /// Gatekeeper's read-only copy of it, as the app sees its own bundle: never copied from.
    pub const TRANSLOCATED: &str = "/private/var/folders/xy/T/AppTranslocation/0A1B/d/Nōtrino.app";
    /// The app on the mounted DMG.
    pub const ON_DMG: &str = "/Volumes/Nōtrino/Nōtrino.app";
    pub const IN_APPLICATIONS: &str = "/Applications/Nōtrino.app";
    pub(crate) const HOME_APPLICATIONS: &str = "/Users/someone/Applications";

    /// A `MoveOps` over a temp dir: each absolute path it is given is that path under the dir (`at`), where it copies,
    /// renames, removes and trashes for real (the Trash is the dir's `Trash` folder). An app is a folder whose
    /// `Contents/Info.plist` says which one it is (`put`, `app`). The download and the DMG's app are there from the
    /// start, and `/Applications` too, empty; `~/Applications` isn't. It logs each change, and each question to the user,
    /// in order; a change whose log line starts with what `fail_on` gave fails (a copy leaves a partial one behind).
    pub struct FakeOps {
        pub(crate) dir: TempDir,
        pub(crate) applications_writable: Cell<bool>,
        /// What `confirm_replace` answers.
        pub(crate) replace: Cell<bool>,
        fail: RefCell<Option<String>>,
        log: RefCell<Vec<String>>,
    }

    impl FakeOps {
        #[allow(clippy::new_without_default, reason = "each makes a temp folder of its own: no default to share")]
        pub fn new() -> FakeOps {
            let ops = FakeOps {
                dir: tempfile::tempdir().unwrap(),
                applications_writable: Cell::new(true),
                replace: Cell::new(false),
                fail: RefCell::new(None),
                log: RefCell::new(Vec::new()),
            };
            ops.put(DOWNLOADS, "downloaded");
            ops.put(ON_DMG, "disk image");
            fs::create_dir_all(ops.at(super::APPLICATIONS)).unwrap();
            ops
        }

        /// `p` under the temp dir.
        pub(crate) fn at(&self, p: impl AsRef<Path>) -> PathBuf {
            let p = p.as_ref();
            self.dir.path().join(p.strip_prefix("/").unwrap_or(p))
        }

        /// An app at `p` that says `which`.
        pub(crate) fn put(&self, p: &str, which: &str) {
            let contents = self.at(p).join("Contents");
            fs::create_dir_all(&contents).unwrap();
            fs::write(contents.join("Info.plist"), which).unwrap();
        }

        /// Which app is at `p`, if one is.
        pub fn app(&self, p: &str) -> Option<String> {
            fs::read_to_string(self.at(p).join("Contents/Info.plist")).ok()
        }

        /// The names in the folder `p`, sorted; hidden ones too.
        #[cfg(test)]
        pub(crate) fn names(&self, p: &str) -> Vec<String> {
            let names = fs::read_dir(self.at(p)).map(|d| d.map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect());
            let mut v: Vec<String> = names.unwrap_or_default();
            v.sort();
            v
        }

        /// Which apps are in the Trash, by what they say, sorted.
        #[cfg(test)]
        pub(crate) fn trashed(&self) -> Vec<String> {
            let mut v: Vec<String> = self.names("/Trash").iter().filter_map(|n| self.app(&format!("/Trash/{n}"))).collect();
            v.sort();
            v
        }

        #[cfg(test)]
        pub(crate) fn log(&self) -> Vec<String> {
            self.log.borrow().clone()
        }

        /// From now on, each change whose log line starts with `call` ("copy", "rename /Applications/Nōtrino.app")
        /// fails.
        pub fn fail_on(&self, call: &str) {
            self.fail.replace(Some(call.to_owned()));
        }

        /// From now on, nothing fails.
        #[cfg(test)]
        pub(crate) fn succeed(&self) {
            self.fail.replace(None);
        }

        /// Each file under `p`, by its path there, with what it holds, sorted: to tell an app's bytes unchanged.
        #[cfg(test)]
        pub(crate) fn tree(&self, p: &str) -> Vec<(String, String)> {
            fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, String)>) {
                for e in fs::read_dir(dir).unwrap() {
                    let path = e.unwrap().path();
                    if path.is_dir() {
                        walk(root, &path, out);
                    } else {
                        let rel = path.strip_prefix(root).unwrap().display().to_string();
                        out.push((rel, fs::read_to_string(&path).unwrap()));
                    }
                }
            }
            let mut v = Vec::new();
            walk(&self.at(p), &self.at(p), &mut v);
            v.sort();
            v
        }

        /// Logs `what` with its paths; an error when its line starts with what `fail_on` gave.
        fn call(&self, what: &'static str, paths: &[&Path]) -> io::Result<()> {
            let paths: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
            let line = format!("{what} {}", paths.join(" → "));
            let fails = self.fail.borrow().as_deref().is_some_and(|f| line.starts_with(f));
            self.log.borrow_mut().push(line);
            if fails {
                return Err(io::Error::other(format!("{what} failed")));
            }
            Ok(())
        }
    }

    /// Copies the folder `from` into `to`, as `ditto` does.
    fn copy_tree(from: &Path, to: &Path) -> io::Result<()> {
        fs::create_dir_all(to)?;
        for e in fs::read_dir(from)? {
            let e = e?;
            if e.file_type()?.is_dir() {
                copy_tree(&e.path(), &to.join(e.file_name()))?;
            } else {
                fs::copy(e.path(), to.join(e.file_name()))?;
            }
        }
        Ok(())
    }

    impl MoveOps for FakeOps {
        fn applications_writable(&self) -> bool {
            self.applications_writable.get()
        }

        fn home_applications(&self) -> PathBuf {
            HOME_APPLICATIONS.into()
        }

        fn exists(&self, p: &Path) -> bool {
            self.at(p).exists()
        }

        fn same_item(&self, a: &Path, b: &Path) -> bool {
            matches!((fs::canonicalize(self.at(a)), fs::canonicalize(self.at(b))), (Ok(a), Ok(b)) if a == b)
        }

        fn confirm_replace(&self, dest: &Path) -> bool {
            self.call("confirm_replace", &[dest]).unwrap();
            self.replace.get()
        }

        fn copy(&self, from: &Path, to: &Path) -> io::Result<()> {
            if let Err(e) = self.call("copy", &[from, to]) {
                fs::create_dir_all(self.at(to).join("Contents")).unwrap();
                return Err(e);
            }
            copy_tree(&self.at(from), &self.at(to))
        }

        fn clear_quarantine(&self, p: &Path) -> io::Result<()> {
            self.call("clear_quarantine", &[p])?;
            fs::metadata(self.at(p)).map(drop)
        }

        fn trash(&self, p: &Path) -> io::Result<()> {
            self.call("trash", &[p])?;
            let trash = self.at("/Trash");
            fs::create_dir_all(&trash)?;
            let n = fs::read_dir(&trash)?.count();
            fs::rename(self.at(p), trash.join(format!("{n} {}", p.file_name().unwrap().to_string_lossy())))
        }

        fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
            self.call("rename", &[from, to])?;
            fs::rename(self.at(from), self.at(to))
        }

        fn remove(&self, p: &Path) -> io::Result<()> {
            self.call("remove", &[p])?;
            fs::remove_dir_all(self.at(p))
        }

        fn relaunch(&self, app: &Path) -> io::Result<()> {
            self.call("relaunch", &[app])?;
            fs::metadata(self.at(app)).map(drop)
        }
    }
}

// macOS only: Move to Applications moves a macOS app bundle, and these fixtures are macOS paths (`/Applications/…`).
#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::fakes::{FakeOps, DOWNLOADS, HOME_APPLICATIONS, IN_APPLICATIONS, ON_DMG, TRANSLOCATED};
    use super::*;

    /// The copy's name beside the app while it is made.
    const STAGED: &str = "/Applications/.Nōtrino.app.moving";
    /// The old app's name while the copy takes its place, and in the Trash after.
    const ASIDE: &str = "/Applications/Nōtrino (previous).app";

    /// An old app in Applications, with a binary beside its `Info.plist`; its files and bytes, as `tree` lists them.
    fn old_app(ops: &FakeOps) -> Vec<(String, String)> {
        ops.put(IN_APPLICATIONS, "old");
        let binary = ops.at(IN_APPLICATIONS).join("Contents/MacOS/notrino");
        std::fs::create_dir_all(binary.parent().unwrap()).unwrap();
        std::fs::write(binary, "old binary").unwrap();
        ops.tree(IN_APPLICATIONS)
    }

    fn translocated() -> Placement {
        Placement::Translocated { original: DOWNLOADS.into() }
    }

    fn lines(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    /// A translocated app is copied from where the user put it (not from Gatekeeper's copy) into Applications under a
    /// name of its own, its quarantine cleared, then swapped in and started; then the download goes to the Trash.
    #[test]
    fn moves_a_translocated_app_and_trashes_the_original() {
        let ops = FakeOps::new();
        let moved = move_to_applications(&translocated(), Path::new(TRANSLOCATED), &ops);
        assert_eq!(moved, Ok(Moved::Done(IN_APPLICATIONS.into())));
        assert_eq!(
            ops.log(),
            lines(&[
                &format!("copy {DOWNLOADS} → {STAGED}"),
                &format!("clear_quarantine {STAGED}"),
                &format!("rename {STAGED} → {IN_APPLICATIONS}"),
                &format!("relaunch {IN_APPLICATIONS}"),
                &format!("trash {DOWNLOADS}"),
            ])
        );
        assert_eq!(ops.app(IN_APPLICATIONS).as_deref(), Some("downloaded"));
        assert_eq!(ops.names("/Applications"), ["Nōtrino.app"], "nothing else left beside it");
        assert_eq!(ops.app(DOWNLOADS), None);
        assert_eq!(ops.trashed(), ["downloaded"]);
    }

    /// From the disk image, the running bundle is copied, and nothing is trashed: the DMG's app stays.
    #[test]
    fn moves_from_the_disk_image_without_trashing() {
        let ops = FakeOps::new();
        let moved = move_to_applications(&Placement::DiskImage, Path::new(ON_DMG), &ops);
        assert_eq!(moved, Ok(Moved::Done(IN_APPLICATIONS.into())));
        assert_eq!(
            ops.log(),
            lines(&[
                &format!("copy {ON_DMG} → {STAGED}"),
                &format!("clear_quarantine {STAGED}"),
                &format!("rename {STAGED} → {IN_APPLICATIONS}"),
                &format!("relaunch {IN_APPLICATIONS}"),
            ])
        );
        assert_eq!(ops.app(IN_APPLICATIONS).as_deref(), Some("disk image"));
        assert_eq!(ops.app(ON_DMG).as_deref(), Some("disk image"), "the DMG's app stays");
        assert!(ops.trashed().is_empty());
    }

    /// Where this user can't write `/Applications`, the app goes to `~/Applications`, made by the copy.
    #[test]
    fn uses_home_applications_when_applications_is_locked() {
        let ops = FakeOps::new();
        ops.applications_writable.set(false);
        let dest = format!("{HOME_APPLICATIONS}/Nōtrino.app");
        let moved = move_to_applications(&Placement::DiskImage, Path::new(ON_DMG), &ops);
        assert_eq!(moved, Ok(Moved::Done(dest.clone().into())));
        assert_eq!(ops.app(&dest).as_deref(), Some("disk image"));
        assert_eq!(ops.names(HOME_APPLICATIONS), ["Nōtrino.app"]);
        assert!(ops.names("/Applications").is_empty(), "nothing in /Applications");
        assert_eq!(ops.log().last().map(String::as_str), Some(format!("relaunch {dest}").as_str()));
    }

    /// An app already in Applications is replaced only once the user says so: Cancel changes nothing. Replace stages
    /// the copy first, and only then trashes the old app and swaps the copy in.
    #[test]
    fn asks_before_replacing_and_honors_cancel() {
        let ops = FakeOps::new();
        ops.put(IN_APPLICATIONS, "old");
        let moved = move_to_applications(&translocated(), Path::new(TRANSLOCATED), &ops);
        assert_eq!(moved, Ok(Moved::Cancelled));
        assert_eq!(ops.log(), lines(&[&format!("confirm_replace {IN_APPLICATIONS}")]));
        assert_eq!(ops.app(IN_APPLICATIONS).as_deref(), Some("old"));
        assert_eq!(ops.app(DOWNLOADS).as_deref(), Some("downloaded"));
        assert_eq!(ops.names("/Applications"), ["Nōtrino.app"], "nothing copied");

        let ops = FakeOps::new();
        ops.put(IN_APPLICATIONS, "old");
        ops.replace.set(true);
        let moved = move_to_applications(&translocated(), Path::new(TRANSLOCATED), &ops);
        assert_eq!(moved, Ok(Moved::Done(IN_APPLICATIONS.into())));
        assert_eq!(
            ops.log(),
            lines(&[
                &format!("confirm_replace {IN_APPLICATIONS}"),
                &format!("copy {DOWNLOADS} → {STAGED}"),
                &format!("clear_quarantine {STAGED}"),
                &format!("rename {IN_APPLICATIONS} → {ASIDE}"),
                &format!("rename {STAGED} → {IN_APPLICATIONS}"),
                &format!("trash {ASIDE}"),
                &format!("relaunch {IN_APPLICATIONS}"),
                &format!("trash {DOWNLOADS}"),
            ])
        );
        assert_eq!(ops.app(IN_APPLICATIONS).as_deref(), Some("downloaded"));
        assert_eq!(ops.names("/Applications"), ["Nōtrino.app"], "nothing left beside it");
        assert_eq!(ops.trashed(), ["downloaded", "old"]);
        assert_eq!(ops.names("/Trash"), ["0 Nōtrino (previous).app", "1 Nōtrino.app"], "the replaced app, by a name to find");
    }

    /// A copy that fails, or a quarantine that can't be cleared: the partial copy is removed, the old app (its bytes
    /// unchanged) and the original are where they were, and nothing is started or trashed.
    #[test]
    fn a_failed_copy_changes_nothing() {
        for (fail, why) in [("copy", WHY_COPY), ("clear_quarantine", WHY_QUARANTINE)] {
            let ops = FakeOps::new();
            let old = old_app(&ops);
            ops.replace.set(true);
            ops.fail_on(fail);
            let moved = move_to_applications(&translocated(), Path::new(TRANSLOCATED), &ops);
            assert_eq!(moved, Err(why.to_owned()), "{fail}");
            assert_eq!(ops.log().last().map(String::as_str), Some(format!("remove {STAGED}").as_str()), "{fail}");
            assert!(!ops.log().iter().any(|l| l.starts_with("rename") || l.starts_with("relaunch") || l.starts_with("trash")), "{fail}");
            assert_eq!(ops.names("/Applications"), ["Nōtrino.app"], "{fail}: nothing left beside it");
            assert_eq!(ops.tree(IN_APPLICATIONS), old, "{fail}");
            assert_eq!(ops.app(DOWNLOADS).as_deref(), Some("downloaded"), "{fail}");
            assert!(ops.trashed().is_empty(), "{fail}");
        }
    }

    /// The old app that can't be set aside stays where it was, bytes and all; the copy is removed, and nothing is
    /// started or trashed.
    #[test]
    fn a_failed_set_aside_changes_nothing() {
        let ops = FakeOps::new();
        let old = old_app(&ops);
        ops.replace.set(true);
        ops.fail_on(&format!("rename {IN_APPLICATIONS}"));
        let moved = move_to_applications(&translocated(), Path::new(TRANSLOCATED), &ops);
        assert_eq!(moved, Err(WHY_REPLACE.to_owned()));
        assert_eq!(ops.log()[ops.log().len() - 2..], lines(&[&format!("rename {IN_APPLICATIONS} → {ASIDE}"), &format!("remove {STAGED}")]));
        assert_eq!(ops.tree(IN_APPLICATIONS), old);
        assert_eq!(ops.names("/Applications"), ["Nōtrino.app"]);
        assert_eq!(ops.app(DOWNLOADS).as_deref(), Some("downloaded"));
        assert!(ops.trashed().is_empty());
    }

    /// The copy that can't take the old app's place: the old app is renamed back, bytes and all, so Applications holds
    /// it again; the copy, made once the old app was set aside, is left for the next move to clear. Nothing is started
    /// or trashed.
    #[test]
    fn a_failed_swap_puts_the_old_app_back() {
        let ops = FakeOps::new();
        let old = old_app(&ops);
        ops.replace.set(true);
        ops.fail_on(&format!("rename {STAGED}"));
        let moved = move_to_applications(&translocated(), Path::new(TRANSLOCATED), &ops);
        assert_eq!(moved, Err(WHY_RENAME.to_owned()));
        assert_eq!(
            ops.log()[ops.log().len() - 3..],
            lines(&[
                &format!("rename {IN_APPLICATIONS} → {ASIDE}"),
                &format!("rename {STAGED} → {IN_APPLICATIONS}"),
                &format!("rename {ASIDE} → {IN_APPLICATIONS}"),
            ])
        );
        assert_eq!(ops.tree(IN_APPLICATIONS), old);
        assert_eq!(ops.names("/Applications"), [".Nōtrino.app.moving", "Nōtrino.app"], "the copy stays");
        assert_eq!(ops.app(DOWNLOADS).as_deref(), Some("downloaded"));
        assert!(ops.trashed().is_empty());

        ops.succeed();
        let moved = move_to_applications(&translocated(), Path::new(TRANSLOCATED), &ops);
        assert_eq!(moved, Ok(Moved::Done(IN_APPLICATIONS.into())), "the next move clears it");
        assert_eq!(ops.app(IN_APPLICATIONS).as_deref(), Some("downloaded"));
        assert_eq!(ops.names("/Applications"), ["Nōtrino.app"]);

        let ops = FakeOps::new();
        ops.fail_on(&format!("rename {STAGED}"));
        assert_eq!(move_to_applications(&Placement::DiskImage, Path::new(ON_DMG), &ops), Err(WHY_RENAME.to_owned()));
        assert_eq!(ops.log().last(), Some(&format!("remove {STAGED}")), "nothing set aside: the copy goes");
        assert!(ops.names("/Applications").is_empty());
    }

    /// The old app that can't go to the Trash once the copy is in its place stays set aside (logged); the move is done
    /// all the same.
    #[test]
    fn a_failed_trash_of_the_old_app_is_not_fatal() {
        let ops = FakeOps::new();
        old_app(&ops);
        ops.replace.set(true);
        ops.fail_on(&format!("trash {ASIDE}"));
        let moved = move_to_applications(&translocated(), Path::new(TRANSLOCATED), &ops);
        assert_eq!(moved, Ok(Moved::Done(IN_APPLICATIONS.into())));
        assert_eq!(ops.app(IN_APPLICATIONS).as_deref(), Some("downloaded"));
        assert_eq!(ops.app(ASIDE).as_deref(), Some("old"));
        assert!(ops.log().contains(&format!("relaunch {IN_APPLICATIONS}")));
        assert_eq!(ops.trashed(), ["downloaded"]);
    }

    /// The moved app that won't start keeps the original: this one stays running, so nothing of it is trashed.
    #[test]
    fn a_failed_relaunch_trashes_nothing() {
        let ops = FakeOps::new();
        ops.fail_on("relaunch");
        assert_eq!(move_to_applications(&translocated(), Path::new(TRANSLOCATED), &ops), Err(WHY_START.to_owned()));
        assert_eq!(ops.log().last().map(String::as_str), Some(format!("relaunch {IN_APPLICATIONS}").as_str()));
        assert_eq!(ops.app(DOWNLOADS).as_deref(), Some("downloaded"));
        assert!(ops.trashed().is_empty());
    }

    /// What a move that never finished left beside the app is cleared before a new copy is made: its copy removed, an
    /// old app it set aside (`Nōtrino (previous).app`) sent to the Trash.
    #[test]
    fn a_stale_copy_is_cleared_first() {
        let ops = FakeOps::new();
        ops.put(STAGED, "half");
        ops.put(ASIDE, "older");
        assert_eq!(ops.names("/Applications"), [".Nōtrino.app.moving", "Nōtrino (previous).app"]);
        let moved = move_to_applications(&Placement::DiskImage, Path::new(ON_DMG), &ops);
        assert_eq!(moved, Ok(Moved::Done(IN_APPLICATIONS.into())));
        assert_eq!(ops.log()[..3], lines(&[&format!("remove {STAGED}"), &format!("trash {ASIDE}"), &format!("copy {ON_DMG} → {STAGED}")]));
        assert_eq!(ops.app(IN_APPLICATIONS).as_deref(), Some("disk image"));
        assert_eq!(ops.names("/Applications"), ["Nōtrino.app"]);
        assert_eq!(ops.trashed(), ["older"]);
        assert_eq!(ops.names("/Trash"), ["0 Nōtrino (previous).app"]);
    }

    /// What an earlier move left that can't be cleared stops the move before anything is copied, saying why.
    #[test]
    fn a_stale_copy_in_the_way_says_why() {
        for (stale, fail) in [(STAGED, format!("remove {STAGED}")), (ASIDE, format!("trash {ASIDE}"))] {
            let ops = FakeOps::new();
            ops.put(stale, "stale");
            ops.fail_on(&fail);
            assert_eq!(move_to_applications(&Placement::DiskImage, Path::new(ON_DMG), &ops), Err(WHY_STALE.to_owned()), "{stale}");
            assert_eq!(ops.log(), lines(&[&fail]));
            assert_eq!(ops.app(stale).as_deref(), Some("stale"));
        }
    }

    /// A quarantined app in Applications, run translocated, is replaced by its own copy without the question (it is
    /// the app being moved), and the original, now the app moved in, is never trashed after.
    #[test]
    fn a_translocated_app_in_applications_replaces_itself() {
        let ops = FakeOps::new();
        ops.put(IN_APPLICATIONS, "quarantined");
        let running = Placement::Translocated { original: IN_APPLICATIONS.into() };
        let moved = move_to_applications(&running, Path::new(TRANSLOCATED), &ops);
        assert_eq!(moved, Ok(Moved::Done(IN_APPLICATIONS.into())));
        assert_eq!(
            ops.log(),
            lines(&[
                &format!("copy {IN_APPLICATIONS} → {STAGED}"),
                &format!("clear_quarantine {STAGED}"),
                &format!("rename {IN_APPLICATIONS} → {ASIDE}"),
                &format!("rename {STAGED} → {IN_APPLICATIONS}"),
                &format!("trash {ASIDE}"),
                &format!("relaunch {IN_APPLICATIONS}"),
            ])
        );
        assert_eq!(ops.app(IN_APPLICATIONS).as_deref(), Some("quarantined"));
        assert_eq!(ops.trashed(), ["quarantined"], "only the old one");
        assert_eq!(ops.names("/Trash"), ["0 Nōtrino (previous).app"]);
    }

    /// The real ops that stay in a temp dir: `ditto` makes the copy's folders and keeps its quarantine, which `xattr`
    /// then clears from everything in it (a link that points nowhere too); the copy is renamed and removed; and an item
    /// is the same however its name is spelled (`ō` composed or not). The Trash, Applications, the question and the
    /// relaunch are never touched here.
    #[cfg(target_os = "macos")]
    #[test]
    fn mac_ops_copy_and_clear_the_quarantine_in_a_temp_dir() {
        use std::process::Command;
        const Q: &str = "com.apple.quarantine";
        let quarantined = |p: &Path| Command::new("/usr/bin/xattr").args(["-s", "-p", Q]).arg(p).output().unwrap().status.success();
        let d = tempfile::tempdir().unwrap();
        let app = d.path().join("Nōtrino.app");
        let binary = app.join("Contents/MacOS/notrino");
        std::fs::create_dir_all(binary.parent().unwrap()).unwrap();
        std::fs::write(&binary, "bin").unwrap();
        std::os::unix::fs::symlink("/nonexistent", app.join("Contents/broken")).unwrap();
        for p in [&app, &binary] {
            assert!(Command::new("/usr/bin/xattr").args(["-w", Q, "0081;00000000;Test;"]).arg(p).status().unwrap().success());
        }
        let staged = d.path().join("Apps").join(".Nōtrino.app.moving");
        MacOps.copy(&app, &staged).unwrap();
        let staged_binary = staged.join("Contents/MacOS/notrino");
        assert_eq!(std::fs::read_to_string(&staged_binary).unwrap(), "bin");
        assert!(quarantined(&staged_binary), "ditto keeps the quarantine");
        MacOps.clear_quarantine(&staged).unwrap();
        assert!(!quarantined(&staged) && !quarantined(&staged_binary));
        assert!(quarantined(&binary), "the original keeps its own");

        let dest = d.path().join("Apps").join("Nōtrino.app");
        assert!(!MacOps.exists(&dest));
        MacOps.rename(&staged, &dest).unwrap();
        assert!(MacOps.exists(&dest) && !MacOps.exists(&staged));
        let decomposed = d.path().join("Apps").join("No\u{304}trino.app");
        assert!(MacOps.same_item(&dest, &decomposed));
        assert!(!MacOps.same_item(&dest, &app));
        assert!(!MacOps.same_item(&dest, &staged), "a missing item is no item");
        MacOps.remove(&dest).unwrap();
        assert!(!MacOps.exists(&dest));
        assert!(MacOps.copy(&staged, &dest).is_err(), "nothing to copy");
    }

    /// Only the disk image and a translocated app have something to move.
    #[test]
    fn nothing_to_move_from_elsewhere() {
        for running in [Placement::Writable, Placement::ReadOnly] {
            let ops = FakeOps::new();
            assert_eq!(move_to_applications(&running, Path::new(ON_DMG), &ops), Err(WHY_NOT_MOVABLE.to_owned()), "{running:?}");
            assert!(ops.log().is_empty(), "{running:?}");
        }
    }
}
