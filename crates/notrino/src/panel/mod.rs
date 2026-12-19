//! Panel views: view-models are pure Rust (no Slint types); `app.rs` binds them to the UI.
//! `history_ctl` is the one glue module that does touch `PanelWindow` (scroll, keys, paging, frame clock).
pub use notrino_app::panel::*;

pub mod column_ctl;
pub mod compose;
pub mod frame_ctl;
pub mod history;
pub mod history_ctl;
pub mod nav;
pub mod nav_ctl;
pub mod note_ctl;
pub mod reading;
pub mod search;
pub mod search_ctl;
