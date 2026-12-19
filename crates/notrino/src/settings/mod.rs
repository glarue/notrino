//! The settings: [`notrino_app::settings`] (the registry, the value codec and a color row's contrast warning), and the
//! store that owns the live `Settings`, the window's controller, its rows, the ledger and the About card, which stay
//! here.
pub use notrino_app::settings::*;

pub mod about;
pub mod ctl;
pub mod ledger;
pub mod rows;
pub mod store;

pub use store::{Apply, SettingsStore};
