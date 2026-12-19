//! One test per system, so the environment change has the process to itself.

#[cfg(windows)]
use notrino_core::{cache, config, local, places, Settings};
#[cfg(not(windows))]
use notrino_core::places;

#[cfg(windows)]
#[test]
fn notrino_home_moves_every_folder_on_windows() {
    let d = tempfile::tempdir().unwrap();
    std::env::set_var(places::HOME_OVERRIDE, d.path());
    let local = d.path().join("AppData").join("Local");
    assert_eq!(config::try_home(), Some(d.path().join("AppData").join("Roaming").join("Notrino")));
    assert_eq!((cache::home(), local::data_home()), (local.join("Notrino"), local.join("Notrino")));
    assert_eq!(Settings::default().root, d.path().join("Notrino"));
    assert_ne!(places::system_home_dir().as_deref(), Some(d.path()));
}

#[cfg(not(windows))]
#[test]
fn notrino_home_changes_nothing_off_windows() {
    std::env::set_var(places::HOME_OVERRIDE, "/nonexistent-notrino-home");
    assert_eq!(places::home_dir(), places::system_home_dir());
    assert_eq!(places::data_local_dir(), places::system_data_local_dir());
}
