//! The app's base folders: the one place that asks the system where they are.
//!
//! On Windows `dirs` ignores `HOME`, so a sandbox cannot move the folders by setting it. There
//! `NOTRINO_HOME` stands in for it ([`HOME_OVERRIDE`]). On macOS and Linux the override is not
//! read at all: `dirs` answers, exactly as before.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// Windows only: stands in for `HOME`, which `dirs` ignores there. Set by the sandbox launchers, never by the app.
pub const HOME_OVERRIDE: &str = "NOTRINO_HOME";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Home,
    Config,
    Cache,
    DataLocal,
}

impl Kind {
    pub const ALL: [Kind; 4] = [Kind::Home, Kind::Config, Kind::Cache, Kind::DataLocal];
}

/// Where `kind` is under the override `over`: `None` unless `over` is non-empty and absolute.
/// Home: `over`. Config: `over/AppData/Roaming`. Cache and DataLocal: `over/AppData/Local`.
pub fn overridden(kind: Kind, over: Option<&OsStr>) -> Option<PathBuf> {
    let base = Path::new(over?);
    if base.as_os_str().is_empty() || !base.is_absolute() {
        return None;
    }
    Some(match kind {
        Kind::Home => base.to_path_buf(),
        Kind::Config => base.join("AppData").join("Roaming"),
        Kind::Cache | Kind::DataLocal => base.join("AppData").join("Local"),
    })
}

/// The override's answer on Windows; always `None` elsewhere.
fn from_override(kind: Kind) -> Option<PathBuf> {
    if cfg!(windows) {
        overridden(kind, std::env::var_os(HOME_OVERRIDE).as_deref())
    } else {
        None
    }
}

pub fn home_dir() -> Option<PathBuf> {
    from_override(Kind::Home).or_else(dirs::home_dir)
}

pub fn config_dir() -> Option<PathBuf> {
    from_override(Kind::Config).or_else(dirs::config_dir)
}

pub fn cache_dir() -> Option<PathBuf> {
    from_override(Kind::Cache).or_else(dirs::cache_dir)
}

pub fn data_local_dir() -> Option<PathBuf> {
    from_override(Kind::DataLocal).or_else(dirs::data_local_dir)
}

/// The account's home, never the override (the sandbox guard compares against it).
pub fn system_home_dir() -> Option<PathBuf> {
    dirs::home_dir()
}

/// The account's local data folder, never the override.
pub fn system_data_local_dir() -> Option<PathBuf> {
    dirs::data_local_dir()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_override_maps_each_folder_under_it() {
        let base = Path::new(if cfg!(windows) { r"C:\sb\home" } else { "/sb/home" });
        let o = Some(base.as_os_str());
        assert_eq!(overridden(Kind::Home, o), Some(base.to_path_buf()));
        assert_eq!(overridden(Kind::Config, o), Some(base.join("AppData").join("Roaming")));
        assert_eq!(overridden(Kind::Cache, o), Some(base.join("AppData").join("Local")));
        assert_eq!(overridden(Kind::DataLocal, o), Some(base.join("AppData").join("Local")));
    }

    #[test]
    fn an_unset_empty_or_relative_override_is_ignored() {
        for o in [None, Some(OsStr::new("")), Some(OsStr::new("home"))] {
            for k in Kind::ALL {
                assert_eq!(overridden(k, o), None);
            }
        }
    }
}
