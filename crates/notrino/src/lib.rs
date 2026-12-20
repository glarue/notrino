pub use notrino_app::{dlog, APP_NAME, DISPLAY_NAME};

pub mod app;
pub use notrino_app::appstate;
pub mod attach;
pub mod browse;
pub use notrino_app::capture;
pub use notrino_app::draft_writer;
pub mod editor;
pub use notrino_app::error;
pub use notrino_app::fetch;
pub use notrino_app::file_drop;
pub use notrino_app::folder;
pub use notrino_app::follow;
pub use notrino_app::health;
pub mod hotkey;
pub use notrino_app::instance;
pub use notrino_app::io_worker;
pub(crate) mod lines;
pub use notrino_app::linkpick;
pub use notrino_app::logfile;
pub use notrino_app::motion;
pub use notrino_app::note_actions;
pub use notrino_app::ocrjob;
pub mod panel;
pub use notrino_app::picture_decode;
pub mod pixels;
pub use notrino_app::placement;
pub mod platform;
pub use notrino_app::projects;
pub use notrino_app::recently_deleted;
pub use notrino_app::relaunch;
pub use notrino_app::sandbox;
pub use notrino_app::service;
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
pub use notrino_app::toast;
pub use notrino_app::trash_wait;
pub use notrino_app::trace;
pub use notrino_app::tray;
pub use notrino_app::uiloop;
pub use notrino_app::update;
pub mod viewer;
pub use notrino_app::watch;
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
