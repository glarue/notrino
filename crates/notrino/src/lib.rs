pub const APP_NAME: &str = "notrino";
/// User-visible name.
pub const DISPLAY_NAME: &str = "Nōtrino";

pub mod app;
pub mod appstate;
pub mod attach;
pub mod browse;
pub mod capture;
pub mod draft_writer;
pub mod editor;
pub mod error;
pub mod fetch;
pub mod file_drop;
pub mod folder;
pub mod follow;
pub mod health;
pub mod hotkey;
pub mod instance;
pub mod io_worker;
pub(crate) mod lines;
pub mod linkpick;
pub mod logfile;
pub mod motion;
pub mod note_actions;
pub mod ocrjob;
pub mod panel;
pub mod picture_decode;
pub mod placement;
pub mod platform;
pub mod projects;
pub mod recently_deleted;
pub mod sandbox;
pub mod service;
pub mod settings;
pub mod shell;
pub mod sizer;
pub mod spell;
#[cfg(test)]
mod stall;
pub mod statefile;
#[cfg(test)]
mod styled_probe;
pub mod sync;
pub mod theme;
pub mod thumbs;
pub mod toast;
pub mod trash_wait;
pub mod trace;
pub mod update;
pub mod viewer;
pub mod watch;
pub mod window;


slint::include_modules!();

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_name_is_distinct() {
        assert_ne!(APP_NAME, "jot");
    }
}
