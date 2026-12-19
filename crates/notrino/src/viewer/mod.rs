//! The in-app picture viewer: [`notrino_app::viewer`], and its geometry, decode worker, GPU upload and controller, which
//! stay here.
pub use notrino_app::viewer::*;

pub mod ctl;
pub mod decode;
pub mod geometry;
pub mod gpu;
