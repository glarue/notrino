//! The panel's native window on this system (`PanelHost`), as the shell host drives it (`PanelOps`): the Mac's
//! (`macos`); elsewhere none yet (`NullPanel` under that name).
#[cfg(target_os = "macos")]
pub mod macos;

#[cfg(target_os = "macos")]
pub use macos::PanelHost;

#[cfg(not(target_os = "macos"))]
pub use super::ops::NullPanel as PanelHost;
