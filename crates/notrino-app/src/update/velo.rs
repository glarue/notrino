//! The Velopack [`Backend`]: reads the feed, downloads the update and hands it to Velopack's updater. Also what
//! Velopack's startup hook is about to apply at launch (`note_launch_apply`).
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex};

use velopack::sources::{HttpSource, NoneSource};
use velopack::{UpdateCheck, UpdateInfo, UpdateManager};

use super::{record, Backend, FEED_URL};

/// The variable Velopack's updater sets on the launch it restarts (velopack 1.2.161 `constants::HOOK_ENV_RESTART`, not
/// public): its startup hook applies nothing then.
const RESTARTED_ENV: &str = "VELOPACK_RESTART";
/// The variable for Velopack's debug mode (`constants::HOOK_ENV_DEBUG`): a fast-callback hook doesn't exit in it.
const DEBUG_ENV: &str = "VELOPACK_DEBUG";
/// Velopack's fast-callback hook args (`constants::HOOK_CLI_*`): given one and a version, its startup hook runs that hook
/// and exits, applying nothing.
const HOOK_ARGS: [&str; 4] = ["--veloapp-install", "--veloapp-updated", "--veloapp-obsolete", "--veloapp-uninstall"];

struct Velo {
    manager: UpdateManager,
    /// What the last `check` found, for `download`.
    found: Mutex<Option<UpdateInfo>>,
    /// What the last good `download` fetched, for `hand_off`: a later check finding something else (or nothing) leaves
    /// the downloaded update ready.
    downloaded: Mutex<Option<UpdateInfo>>,
}

/// What `slot` holds, else an error saying there is no update to `what`.
fn taken(slot: &Mutex<Option<UpdateInfo>>, what: &str) -> Result<UpdateInfo, String> {
    slot.lock().map_err(|e| e.to_string())?.clone().ok_or_else(|| format!("no update to {what}"))
}

impl Backend for Velo {
    fn check(&self) -> Result<Option<String>, String> {
        let version = match self.manager.check_for_updates().map_err(|e| e.to_string())? {
            UpdateCheck::UpdateAvailable(info) => {
                let version = info.TargetFullRelease.Version.clone();
                *self.found.lock().map_err(|e| e.to_string())? = Some(*info);
                Some(version)
            }
            UpdateCheck::NoUpdateAvailable | UpdateCheck::RemoteIsEmpty => {
                *self.found.lock().map_err(|e| e.to_string())? = None;
                None
            }
        };
        Ok(version)
    }

    fn download(&self) -> Result<(), String> {
        let info = taken(&self.found, "download")?;
        self.manager.download_updates(&info, None).map_err(|e| e.to_string())?;
        *self.downloaded.lock().map_err(|e| e.to_string())? = Some(info);
        Ok(())
    }

    fn hand_off(&self, args: &[String]) -> Result<(), String> {
        let info = taken(&self.downloaded, "apply")?;
        self.manager.wait_exit_then_apply_updates(&info.TargetFullRelease, true, true, args).map_err(|e| e.to_string())
    }
}

/// Whether Velopack's startup hook (velopack 1.2.161 `VelopackApp::run`) goes on to apply a downloaded update, as it
/// decides: only when `auto_apply` (`update::apply_at_launch`), never on a launch its updater `restarted`, and not when
/// this launch's `args` (without the program) are a fast-callback hook (`--veloapp-updated <version>` and the like, in
/// any case), which it runs and exits on unless in its `debug` mode.
fn hook_applies(auto_apply: bool, args: &[String], restarted: bool, debug: bool) -> bool {
    let fast_hook = args.len() >= 2 && HOOK_ARGS.contains(&args[0].to_ascii_lowercase().as_str());
    auto_apply && !restarted && (!fast_hook || debug)
}

/// The version of the newest update downloaded and waiting (a full package newer than this version in Velopack's
/// packages folder, as its startup hook finds it), or `None`: nothing waits, a development build, or under test.
pub fn pending_at_launch() -> Option<String> {
    if cfg!(any(test, feature = "test-support")) {
        return None;
    }
    let manager = UpdateManager::new(NoneSource {}, None, None).ok()?;
    manager.get_update_pending_restart().map(|a| a.Version)
}

/// Just before Velopack's startup hook runs with `auto_apply`: when it will apply a downloaded update, the record at
/// `path` (`rec` as loaded) names the version first (`record::record_launch_apply`), as Restart's hand-off does, so an
/// apply that fails is settled at the next launch and not tried again. Whether the hook may go on and apply (`recorded`):
/// not when that record can't be written. `current` is this build's version. Doesn't touch Velopack's variables.
pub fn note_launch_apply(path: &Path, rec: &record::Record, auto_apply: bool, current: &str) -> bool {
    let args: Vec<String> = std::env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned()).collect();
    // As Velopack reads them (`env::var(..).is_ok()`).
    let restarted = std::env::var(RESTARTED_ENV).is_ok();
    let debug = std::env::var(DEBUG_ENV).is_ok();
    let will_apply = hook_applies(auto_apply, &args, restarted, debug);
    let pending = if will_apply { pending_at_launch() } else { None };
    let after = record::record_launch_apply(rec, will_apply, pending.as_deref(), current);
    recorded(path, after.as_ref(), record::save)
}

/// Whether a launch apply may go ahead once the record `after` (`record::record_launch_apply`'s; none: nothing to
/// write) is written to `path` with `save`: always with nothing to write, else only when it was written. An apply the
/// record doesn't name could fail at every launch unnoticed.
fn recorded(path: &Path, after: Option<&record::Record>, save: impl FnOnce(&Path, &record::Record) -> io::Result<()>) -> bool {
    let Some(after) = after else { return true };
    match save(path, after) {
        Ok(()) => {
            log::info!("applying the update to {} at launch", after.updating_to.as_deref().unwrap_or_default());
            true
        }
        Err(e) => {
            log::warn!("couldn't write the update record {} ({e}); the downloaded update isn't applied at launch", path.display());
            false
        }
    }
}

/// The updater for this run, or `None` in a development build (no Velopack updater in the bundle) and under test.
pub fn velopack_backend() -> Option<Arc<dyn Backend>> {
    if cfg!(any(test, feature = "test-support")) {
        return None;
    }
    let manager = UpdateManager::new(HttpSource::new(FEED_URL), None, None).ok()?;
    Some(Arc::new(Velo { manager, found: Mutex::new(None), downloaded: Mutex::new(None) }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A launch apply goes ahead only once the record names it: with nothing to write it may (nothing applies, or the
    /// record says so already); with a record written it does; with one that can't be written it doesn't, so an apply
    /// nobody recorded can't fail at every launch.
    #[test]
    fn a_launch_apply_goes_ahead_only_once_recorded() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join(record::FILE);
        let after = record::Record { updating_to: Some("0.1.1".into()), ..record::Record::default() };
        let calls = std::cell::Cell::new(0);
        let saved = |_: &Path, _: &record::Record| {
            calls.set(calls.get() + 1);
            Ok(())
        };
        assert!(recorded(&path, None, saved), "nothing to write");
        assert_eq!(calls.get(), 0, "nothing written");
        assert!(recorded(&path, Some(&after), saved), "written");
        assert_eq!(calls.get(), 1);
        assert!(!recorded(&path, Some(&after), |_, _| Err(std::io::Error::other("disk full"))), "the save failed");
        // The real save, where a file sits in place of the record's folder.
        let blocked = d.path().join("file");
        std::fs::write(&blocked, "").unwrap();
        assert!(!recorded(&blocked.join(record::FILE), Some(&after), record::save), "the folder can't be made");
        assert!(recorded(&path, Some(&after), record::save));
        assert_eq!(record::load(&path), after);
    }

    #[test]
    fn velopack_backend_is_off_under_test() {
        assert!(velopack_backend().is_none());
        assert_eq!(pending_at_launch(), None);
    }

    /// Velopack's startup hook applies a downloaded update only when told to, never on a launch its updater restarted,
    /// and not when the args are a fast-callback hook (it runs that and exits), unless in its debug mode.
    #[test]
    fn the_hook_applies_as_velopack_decides() {
        let args = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let hook = args(&["--veloapp-updated", "0.1.1"]);
        assert!(hook_applies(true, &[], false, false));
        assert!(hook_applies(true, &args(&["--relaunched"]), false, false));
        assert!(!hook_applies(false, &[], false, false), "told not to");
        assert!(!hook_applies(true, &[], true, false), "restarted by its updater");
        assert!(!hook_applies(true, &hook, false, false), "a fast-callback hook exits first");
        assert!(!hook_applies(true, &args(&["--VELOAPP-Install", "0.1.1"]), false, false), "in any case");
        assert!(hook_applies(true, &hook, false, true), "unless in its debug mode");
        assert!(hook_applies(true, &args(&["--veloapp-updated"]), false, false), "a hook arg without its version");
    }
}
