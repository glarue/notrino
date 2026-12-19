//! The in-app picture viewer: [`notrino_app::viewer`] (its geometry and zoom), and its decode worker, GPU upload and
//! controller, which stay here.
pub use notrino_app::viewer::*;

pub mod ctl;
pub mod decode;
pub mod gpu;
