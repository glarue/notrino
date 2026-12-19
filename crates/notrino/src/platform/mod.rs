//! The OS side of Nōtrino (`notrino_app::platform`), with what takes a Slint window: the panel's and the viewer's window
//! hosts, the Settings window's frame, a window's GPU memory, the scroll monitor on the panel, the folder and picture
//! dialogs as sheets on a Slint window, and where the pointer is in one.
pub use notrino_app::platform::*;

#[cfg(target_os = "macos")]
pub mod macos_window;
#[cfg(target_os = "macos")]
pub use macos_window as window_host;
#[cfg(not(target_os = "macos"))]
pub mod windows_window;
#[cfg(not(target_os = "macos"))]
pub use windows_window as window_host;

// ---- Scroll phases (S2) ----

/// Routes the panel's scroll-wheel events (with finger and momentum phases) to `f`; true swallows one.
/// Non-macOS: a no-op (the Slint `wheel` callback feeds the machine instead).
pub fn install_scroll_monitor(host: &window_host::PanelHost, f: impl FnMut(crate::motion::scroll::ScrollEv) -> bool + 'static) {
    #[cfg(target_os = "macos")]
    macos_scroll::install_scroll_monitor(host.ns_window(), f);
    #[cfg(not(target_os = "macos"))]
    let _ = (host, f);
}

// ---- The Settings window's frame ----

/// Dresses a titled window's frame (its title bar and edges, which Slint doesn't draw): `Some` gives it the chrome's
/// appearance and a transparent title bar over the chrome's background; `None` gives it back the system's appearance.
/// macOS only; elsewhere a no-op.
pub fn dress_frame(win: &slint::Window, chrome: Option<crate::window::Chrome>) {
    #[cfg(target_os = "macos")]
    macos_window::dress_frame(win, chrome);
    #[cfg(not(target_os = "macos"))]
    let _ = (win, chrome);
}

// ---- GPU memory of a window shown natively ----

/// Orders `win` out; its GPU surface, textures and drawables go once it has stayed out for 30 s (the vendored winit
/// backend's `release_graphics`, where the delay is). For a window shown and hidden natively while Slint keeps it shown:
/// the viewer. A window hidden through Slint does the same on its own. macOS only; elsewhere a no-op.
pub fn release_graphics(win: &slint::Window) {
    #[cfg(target_os = "macos")]
    {
        use slint::winit_030::WinitWindowAccessor;
        if let Err(e) = win.release_graphics() {
            log::warn!("couldn't release a window's graphics: {e}");
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = win;
}

/// Undoes `release_graphics` before `win` is ordered front: calls off a release still to come, or rebuilds what it let
/// go of; it stays invisible until its next frame is drawn. False when the rebuild failed: the window must not be shown
/// then, as it would take the keyboard without drawing. macOS only; elsewhere a no-op, and true.
pub fn restore_graphics(win: &slint::Window) -> bool {
    #[cfg(target_os = "macos")]
    {
        use slint::winit_030::WinitWindowAccessor;
        if let Err(e) = win.restore_graphics() {
            log::warn!("couldn't restore a window's graphics: {e}");
            return false;
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = win;
    true
}

// ---- The folder and picture dialogs ----

/// Asks for a folder in the system's dialog, titled "Choose the notes folder" and starting at `start`; `done` gets the
/// pick, or `None` when it is canceled. The dialog is a sheet on `parent` (on the Settings window, never on the hidden
/// panel). Returns at once: the dialog runs on the event loop, through rfd's async dialog (its blocking `FileDialog` runs
/// a modal loop that re-enters winit). macOS and Windows; elsewhere `done(None)` at once.
pub fn pick_folder(parent: &slint::Window, start: &std::path::Path, done: Box<dyn FnOnce(Option<std::path::PathBuf>)>) {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        let picked = folder_dialog(&parent.window_handle(), start);
        if let Err(e) = slint::spawn_local(async move { done(picked.await) }) {
            log::warn!("couldn't open the folder dialog: {e}");
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = (parent, start);
        done(None);
    }
}

/// Asks for pictures in the system's open dialog, titled "Attach Picture": several may be picked, and only pictures
/// (`PICTURE_EXTENSIONS`) can be. `done` gets the files picked, none when it is canceled. The dialog is a sheet on
/// `parent` (the panel, or the browse window). Returns at once: the dialog runs on the event loop, through rfd's async
/// dialog, as `pick_folder`'s does. macOS and Windows; elsewhere `done` gets none at once.
pub fn pick_pictures(parent: &slint::Window, done: Box<dyn FnOnce(Vec<std::path::PathBuf>)>) {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        let picked = pictures_dialog(&parent.window_handle());
        if let Err(e) = slint::spawn_local(async move { done(picked.await) }) {
            log::warn!("couldn't open the picture dialog: {e}");
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = parent;
        done(Vec::new());
    }
}

// ---- Where the pointer is ----

/// The pointer in `window`, in its logical px from the top left of its content, where Slint lays it out: where files
/// dragged over it from Finder would drop. macOS reads it from the system (`macos_window::pointer_in`). Elsewhere it's
/// `None`, so a drop lands where a paste would (Windows' `GetCursorPos` waits for Windows CI).
pub fn pointer_in(window: &slint::Window) -> Option<(f32, f32)> {
    #[cfg(target_os = "macos")]
    {
        macos_window::pointer_in(window)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = window;
        None
    }
}
