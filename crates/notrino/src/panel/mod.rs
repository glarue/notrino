//! Panel views: [`notrino_app::panel`] (the view-models, in pure Rust), and the controllers that bind them to the panel
//! window, which stay here.
pub use notrino_app::panel::*;

pub mod column_ctl;
pub mod frame_ctl;
pub mod history_ctl;
pub mod nav_ctl;
pub mod note_ctl;
pub mod reading;
pub mod search_ctl;
