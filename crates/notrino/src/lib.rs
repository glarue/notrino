pub use notrino_app::{dlog, APP_NAME, DISPLAY_NAME};

pub mod app;
pub mod appstate;
pub mod attach;
pub mod browse;
pub mod capture;
pub mod draft_writer;
pub mod editor;
pub mod error;
pub mod fetch;
pub use notrino_app::file_drop;
pub use notrino_app::folder;
pub mod follow;
pub mod health;
pub mod hotkey;
pub use notrino_app::instance;
pub use notrino_app::io_worker;
pub(crate) mod lines;
pub mod linkpick;
pub use notrino_app::logfile;
pub use notrino_app::motion;
pub mod note_actions;
pub mod ocrjob;
pub mod panel;
pub use notrino_app::picture_decode;
pub mod pixels;
pub use notrino_app::placement;
pub mod platform;
pub mod projects;
pub mod recently_deleted;
pub mod sandbox;
pub mod service;
pub mod settings;
pub use notrino_app::shell;
pub use notrino_app::sizer;
pub mod slint_loop;
pub use notrino_app::spell;
#[cfg(test)]
use notrino_app::stall;
pub use notrino_app::statefile;
#[cfg(test)]
mod styled_probe;
pub mod sync;
pub mod theme;
pub use notrino_app::thumbs;
pub mod toast;
pub mod trash_wait;
pub use notrino_app::trace;
pub use notrino_app::uiloop;
pub mod update;
pub mod viewer;
pub mod watch;
pub use notrino_app::window;


slint::include_modules!();

#[cfg(test)]
mod tests {
    /// `cargo test -p notrino` builds the shared crate with `test-support` on, so `main` refuses to run that binary.
    #[test]
    #[allow(clippy::assertions_on_constants, reason = "the constant is what this build was made with")]
    fn a_cargo_test_build_has_test_support_on() {
        assert!(notrino_app::TEST_SUPPORT);
    }
}
