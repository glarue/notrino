//! What Nōtrino is without its UI toolkit: the app's state, its workers, the platform and the motion rules. The Slint
//! app builds on it, and so can another UI.

pub const APP_NAME: &str = "notrino";
/// User-visible name.
pub const DISPLAY_NAME: &str = "Nōtrino";

/// Whether this build has the `test-support` feature: the fakes and test seams in place of the real thing. `cargo test`
/// of the Slint crate turns it on, and builds its binary with it too.
pub const TEST_SUPPORT: bool = cfg!(feature = "test-support");

/// Why a build may not launch the app, if it may not: one with `test_support` ([`TEST_SUPPORT`]) would run on the
/// fakes.
pub fn launch_refusal(test_support: bool) -> Option<&'static str> {
    test_support.then_some("this binary was built by cargo test; build the app with cargo build")
}

pub mod appstate;
pub mod attach;
pub mod browse;
pub mod capture;
pub mod draft_writer;
pub mod error;
pub mod fetch;
pub mod file_drop;
pub mod folder;
pub mod follow;
pub mod health;
pub mod hotkey;
pub mod instance;
pub mod io_worker;
pub mod linkpick;
pub mod logfile;
pub mod motion;
pub mod note_actions;
pub mod ocrjob;
pub mod panel;
pub mod picture_decode;
pub mod pixels;
pub mod placement;
pub mod platform;
pub mod projects;
pub mod recently_deleted;
pub mod relaunch;
pub mod sandbox;
pub mod service;
pub mod settings;
pub mod shell;
pub mod sizer;
pub mod spell;
#[cfg(any(test, feature = "test-support"))]
pub mod stall;
pub mod statefile;
pub mod sync;
pub mod theme;
pub mod thumbs;
pub mod toast;
pub mod trace;
pub mod tray;
pub mod trash_wait;
pub mod uiloop;
pub mod update;
pub mod viewer;
pub mod watch;
pub mod window;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_name_is_distinct() {
        assert_ne!(APP_NAME, "jot");
    }

    /// The app's version comes from the app crate, passed in (`UpdateCtl::new`, `velo::note_launch_apply`).
    #[test]
    fn the_shared_crate_never_reads_its_own_version() {
        fn scan(dir: &std::path::Path, hits: &mut Vec<String>) {
            for e in std::fs::read_dir(dir).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    scan(&p, hits);
                } else if p.extension().is_some_and(|x| x == "rs") {
                    let text = std::fs::read_to_string(&p).unwrap();
                    if text.contains(concat!("CARGO_PKG_", "VERSION")) {
                        hits.push(p.display().to_string());
                    }
                }
            }
        }
        let mut hits = Vec::new();
        scan(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut hits);
        assert!(hits.is_empty(), "{hits:?}");
    }

    #[test]
    fn a_test_support_build_refuses_to_launch() {
        assert_eq!(launch_refusal(false), None);
        assert!(launch_refusal(true).unwrap().contains("cargo test"));
    }
}
