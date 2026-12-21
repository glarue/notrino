//! The panel's native window on this system (`PanelHost`), as the shell host drives it (`PanelOps`): the Mac's
//! (`macos`) and Windows' (`windows`); elsewhere none (`NullPanel` under that name). And the displays and the cursor a
//! show places the panel by (`screens`).
#[cfg(target_os = "macos")]
pub mod macos;
/// Its styles and units are pure and tested on every system; the host itself is Windows only.
#[cfg(any(windows, test))]
pub mod windows;

#[cfg(target_os = "macos")]
pub use macos::PanelHost;
#[cfg(windows)]
pub use windows::{screens, PanelHost};

#[cfg(not(any(target_os = "macos", windows)))]
pub use super::ops::NullPanel as PanelHost;

/// The displays and the cursor now (`platform::displays`, `platform::cursor`). Windows reads the cursor once for both
/// (`windows::screens`).
#[cfg(not(windows))]
pub fn screens() -> (Vec<notrino_app::placement::Display>, Option<(f64, f64)>) {
    (notrino_app::platform::displays(), notrino_app::platform::cursor())
}
