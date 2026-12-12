//! The Velopack [`Backend`]: reads the feed, downloads the update and hands it to Velopack's updater.
use std::sync::{Arc, Mutex};

use velopack::sources::HttpSource;
use velopack::{UpdateCheck, UpdateInfo, UpdateManager};

use super::{Backend, FEED_URL};

struct Velo {
    manager: UpdateManager,
    /// What the last `check` found, for `download` and `hand_off`.
    found: Mutex<Option<UpdateInfo>>,
}

impl Velo {
    fn found(&self, what: &str) -> Result<UpdateInfo, String> {
        self.found.lock().map_err(|e| e.to_string())?.clone().ok_or_else(|| format!("no update to {what}"))
    }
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
        self.manager.download_updates(&self.found("download")?, None).map_err(|e| e.to_string())
    }

    fn hand_off(&self, args: &[String]) -> Result<(), String> {
        let info = self.found("apply")?;
        self.manager.wait_exit_then_apply_updates(&info.TargetFullRelease, true, true, args).map_err(|e| e.to_string())
    }
}

/// The updater for this run, or `None` in a development build (no Velopack updater in the bundle) and under test.
pub fn velopack_backend() -> Option<Arc<dyn Backend>> {
    if cfg!(test) {
        return None;
    }
    let manager = UpdateManager::new(HttpSource::new(FEED_URL), None, None).ok()?;
    Some(Arc::new(Velo { manager, found: Mutex::new(None) }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn velopack_backend_is_off_under_test() {
        assert!(velopack_backend().is_none());
    }
}
