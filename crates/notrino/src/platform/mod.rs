//! The OS side of Nōtrino: screen capture, OCR and app context, the panel's window host, scrolling and appearance,
//! activation, the Settings window's frame and folder dialog, the picture dialog, what a paste finds and where the
//! pointer is in a window, files, the Trash and iCloud's conflict versions for syncing, launch at login and
//! relaunching. Every call is gated by platform, with a no-op or "not available" fallback.
#[cfg(target_os = "macos")]
mod macos_capture;
#[cfg(target_os = "macos")]
use macos_capture as imp;
#[cfg(target_os = "macos")]
pub use macos_capture::SubprocessOcr;

#[cfg(not(target_os = "macos"))]
mod windows;
#[cfg(not(target_os = "macos"))]
use windows as imp;

#[cfg(target_os = "macos")]
mod macos_appearance;
#[cfg(target_os = "macos")]
mod macos_files;
#[cfg(target_os = "macos")]
use macos_files as files;
#[cfg(not(target_os = "macos"))]
use windows as files;
#[cfg(target_os = "macos")]
mod macos_paste;
#[cfg(target_os = "macos")]
pub mod macos_scroll;
#[cfg(target_os = "macos")]
mod macos_tray_pulse;
/// The menu-bar icon's pulse for a plain save (`toast::Pulse`). macOS only: elsewhere the toaster has none, and a plain
/// save says "Saved" in the tooltip.
#[cfg(target_os = "macos")]
pub use macos_tray_pulse::TrayPulse;
#[cfg(target_os = "macos")]
pub mod macos_window;
#[cfg(target_os = "macos")]
pub use macos_window as window_host;
#[cfg(not(target_os = "macos"))]
pub mod windows_window;
#[cfg(not(target_os = "macos"))]
pub use windows_window as window_host;

pub mod login;

/// Hands keyboard focus back to the app that was frontmost before the panel showed.
pub trait FocusRestore {
    fn record(&mut self);
    /// True if focus had to be handed back (we held it).
    fn restore(&mut self) -> bool;
}

// ---- Screen capture, OCR and app context (Plan 2) ----

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Permission {
    Granted,
    Denied,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureError {
    NeedsPermission,
    /// Allowed this launch: the OS honors it only after a relaunch.
    NeedsRelaunch,
    /// Turned off since this launch started without asking (`capture::declined`).
    Revoked,
    Unsupported,
    Failed(String),
    /// OCR only: the recognizer couldn't run (its helper didn't start, timed out, or ended without a result), so nothing
    /// is known about the image. Never the image's failure (`Failed`).
    Environment(String),
}

pub trait ScreenCapture: Send + Sync {
    fn permission(&self) -> Permission;
    /// Shows the OS prompt at most once per launch; returns the state after it.
    fn request_permission(&self) -> Permission;
    /// Display under the mouse cursor, excluding every window of this process. ≤ 3 s or Failed("timeout").
    /// Blocks the calling thread: never call it from the main thread.
    fn capture(&self) -> Result<notrino_core::image::Frame, CaptureError>;
}

/// The OCR helper's (`notrino --ocr <png>`) exit code when the recognizer gave its result for the image: it can't read
/// it (`CaptureError::Failed`). Any other failed exit (another code, a signal, a crash) means the helper couldn't run
/// (`CaptureError::Environment`).
pub const OCR_UNREADABLE_EXIT: i32 = 3;

pub trait TextRecognizer: Send + Sync {
    fn recognize_png(&self, png: &[u8]) -> Result<String, CaptureError>;
    fn recognize_path(&self, path: &std::path::Path) -> Result<String, CaptureError> {
        let png = std::fs::read(path).map_err(|e| CaptureError::Failed(e.to_string()))?;
        self.recognize_png(&png)
    }
}

pub fn screen_capture() -> std::sync::Arc<dyn ScreenCapture> {
    std::sync::Arc::new(imp::Capture::default())
}

/// App-side recognizer: on macOS runs Vision in a short-lived helper process to keep memory out of the app.
pub fn text_recognizer() -> std::sync::Arc<dyn TextRecognizer> {
    #[cfg(target_os = "macos")]
    return std::sync::Arc::new(imp::SubprocessOcr::default());
    #[cfg(not(target_os = "macos"))]
    std::sync::Arc::new(imp::Ocr)
}

/// Recognizer that runs in this process (used by the `--ocr` helper and fixture tests).
pub fn in_process_recognizer() -> std::sync::Arc<dyn TextRecognizer> {
    std::sync::Arc::new(imp::Ocr)
}

/// Frontmost app by pid (from FocusRestore). Window title only when the OS returns it.
pub fn app_context(pid: i32) -> Option<notrino_core::note::AppContext> {
    imp::app_context(pid)
}


// ---- Syncing: the Trash, iCloud's conflict versions, downloads ----

/// Moves the file or folder at `path` to the Trash. macOS: `NSFileManager trashItemAtURL:resultingItemURL:error:`,
/// `NotFound` for a missing one; elsewhere, with no Trash call, it is deleted (`delete_item`).
pub fn trash(path: &std::path::Path) -> std::io::Result<()> {
    files::trash(path)
}

/// Deletes the item at `path`, as `trash` does where there is no Trash: a folder with everything in it
/// (`fs::remove_dir_all`), anything else as a file. Told apart by `fs::symlink_metadata`, so a link to a folder is
/// removed as a link, never followed (on Windows, where a folder link is removed as a folder, by `fs::remove_dir`).
/// `NotFound` for a missing one.
pub fn delete_item(path: &std::path::Path) -> std::io::Result<()> {
    let meta = std::fs::symlink_metadata(path)?;
    if meta.is_dir() {
        return std::fs::remove_dir_all(path);
    }
    match std::fs::remove_file(path) {
        Err(e) if meta.file_type().is_symlink() => std::fs::remove_dir(path).map_err(|_| e),
        r => r,
    }
}

/// iCloud's unresolved conflict versions of the note at `path`, each version's file read as text. macOS, for an item
/// `NSFileManager isUbiquitousItemAtURL:`: `NSFileVersion unresolvedConflictVersionsOfItemAtURL:`. Empty elsewhere and
/// for anything else.
pub fn icloud_versions(path: &std::path::Path) -> Vec<notrino_core::syncer::HiddenVersion> {
    files::icloud_versions(path)
}

/// Marks the listed conflict versions of the note at `path` resolved, and removes them; any other is left alone. macOS:
/// each unresolved version whose id `versions` lists is set resolved and removed (`removeAndReturnError:`). Ok(())
/// elsewhere.
pub fn resolve_icloud_versions(path: &std::path::Path, versions: &[notrino_core::syncer::HiddenVersion]) -> std::io::Result<()> {
    files::resolve_icloud_versions(path, versions)
}

/// Asks the system to download the note at `path`, for an iCloud stub. macOS:
/// `startDownloadingUbiquitousItemAtURL:error:`, true when it was asked; false elsewhere.
pub fn start_download(path: &std::path::Path) -> bool {
    files::start_download(path)
}

/// Whether the item at `path` (the notes folder) is in iCloud. macOS: `NSFileManager isUbiquitousItemAtURL:`; false
/// elsewhere.
pub fn in_icloud(path: &std::path::Path) -> bool {
    files::in_icloud(path)
}

/// The real hooks for the sync engine: the Trash, iCloud's conflict versions and whether a folder is in iCloud, through
/// the calls above.
pub struct OsHooks;

impl notrino_core::syncer::SyncHooks for OsHooks {
    fn trash(&self, abs: &std::path::Path) -> std::io::Result<()> {
        trash(abs)
    }

    fn hidden_versions(&self, abs: &std::path::Path) -> Vec<notrino_core::syncer::HiddenVersion> {
        icloud_versions(abs)
    }

    fn resolve_hidden(&self, abs: &std::path::Path, versions: &[notrino_core::syncer::HiddenVersion]) -> std::io::Result<()> {
        resolve_icloud_versions(abs, versions)
    }

    fn in_icloud(&self, abs: &std::path::Path) -> bool {
        in_icloud(abs)
    }
}

// ---- Scroll phases, haptics and Reduce Motion (S2) ----

/// Routes the panel's scroll-wheel events (with finger and momentum phases) to `f`; true swallows one.
/// Non-macOS: a no-op (the Slint `wheel` callback feeds the machine instead).
pub fn install_scroll_monitor(host: &window_host::PanelHost, f: impl FnMut(crate::motion::scroll::ScrollEv) -> bool + 'static) {
    #[cfg(target_os = "macos")]
    macos_scroll::install_scroll_monitor(host.ns_window(), f);
    #[cfg(not(target_os = "macos"))]
    let _ = (host, f);
}

/// A haptic alignment tick.
pub fn haptic_tick() {
    #[cfg(target_os = "macos")]
    macos_scroll::haptic_tick();
}

/// The system's Reduce Motion setting. Tests read it as off, so a test of motion doesn't depend on the machine it runs on
/// (CI's Macs have Reduce Motion on); a test that wants it on sets `appearance.reduce_motion` to `On`.
pub fn reduce_motion() -> bool {
    #[cfg(test)]
    return false;
    #[cfg(all(not(test), target_os = "macos"))]
    return macos_scroll::reduce_motion();
    #[cfg(all(not(test), not(target_os = "macos")))]
    false
}

// ---- System appearance (S3b-2a) ----

/// True when the system appearance is dark. macOS: the app's effective appearance (dark off the main thread or
/// without a match); elsewhere false.
pub fn system_dark() -> bool {
    #[cfg(target_os = "macos")]
    return macos_appearance::system_dark();
    #[cfg(not(target_os = "macos"))]
    false
}

/// True when the system asks for Reduce transparency (macOS: Accessibility > Display). Elsewhere false.
pub fn reduce_transparency() -> bool {
    #[cfg(target_os = "macos")]
    return macos_appearance::reduce_transparency();
    #[cfg(not(target_os = "macos"))]
    false
}

// ---- The panel's backdrop (panel opacity) ----

/// What the panel's window host puts behind the card. The app speaks only this; each platform's `PanelHost` maps it
/// to that platform's own system blur:
/// - macOS: an `NSVisualEffectView` under the card (behind-window blending, the HUD material, Aqua or Dark Aqua).
/// - Windows: DWM Acrylic (`DWMSBT_TRANSIENTWINDOW`) once the Windows panel host exists; a no-op until then.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backdrop {
    /// Nothing behind the card: the panel is opaque (opacity 100, or Reduce transparency on).
    None,
    /// A blur of what is behind the window, under the card; `dark` is the palette's polarity (`Tokens::dark`).
    Blur { dark: bool },
}

// ---- Activation (S3b-2b) ----

/// Makes Nōtrino the active app, so the Settings window takes the keyboard (the panel never activates it). macOS:
/// `activateIgnoringOtherApps`; elsewhere a no-op.
pub fn activate_app() {
    #[cfg(target_os = "macos")]
    macos_window::activate_app();
}

/// Calls `f` just before the OS terminates the app without going through the event loop (macOS: the menu bar's Quit
/// ⌘Q, the Dock's Quit, a logout); `f` must finish before it returns. Elsewhere a no-op: every quit goes through the
/// tray.
pub fn on_terminate(f: impl Fn() + 'static) {
    #[cfg(target_os = "macos")]
    macos_window::observe_terminate(f);
    #[cfg(not(target_os = "macos"))]
    let _ = f;
}

/// Calls `f` on the main thread each time the Mac wakes from sleep or a volume is mounted, when the watcher may have
/// stopped (a remount) or missed changes (another Mac's, on a shared or synced folder). macOS only; elsewhere a no-op.
/// Lives for the process; call once.
pub fn on_wake_or_mount(f: impl Fn() + 'static) {
    #[cfg(target_os = "macos")]
    macos_window::observe_wake_and_mount(f);
    #[cfg(not(target_os = "macos"))]
    let _ = f;
}

/// Calls `f` on the main thread each time the running app is opened again (Finder, Spotlight, `open`, a Dock click).
/// macOS only; elsewhere a no-op. Lives for the process; call once, after the event loop has started (AppKit installs its
/// own handler while launching, and the later one wins).
pub fn on_reopen(f: impl Fn() + 'static) {
    #[cfg(target_os = "macos")]
    macos_window::observe_reopen(f);
    #[cfg(not(target_os = "macos"))]
    let _ = f;
}

/// Calls `f` on the main thread with each URL the system hands the app (the Get URL Apple event: a `notrino://` link
/// clicked elsewhere). macOS only; elsewhere a no-op. Lives for the process; call once, after the event loop has started.
pub fn on_open_url(f: impl Fn(String) + 'static) {
    #[cfg(target_os = "macos")]
    macos_window::observe_open_url(f);
    #[cfg(not(target_os = "macos"))]
    let _ = f;
}

/// True while Nōtrino is the active app. macOS: `isActive`; elsewhere true.
pub fn app_active() -> bool {
    #[cfg(target_os = "macos")]
    return macos_window::app_active();
    #[cfg(not(target_os = "macos"))]
    true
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

// ---- Bundles (S3b-2c) ----

/// The `X.app` that holds `exe` when `exe` is its binary (`X.app/Contents/MacOS/<file>`), otherwise `None`. Pure path
/// logic, on every platform.
pub fn bundle_of(exe: &std::path::Path) -> Option<std::path::PathBuf> {
    let macos = exe.parent()?;
    let contents = macos.parent()?;
    let app = contents.parent()?;
    let bundled = macos.file_name()? == "MacOS" && contents.file_name()? == "Contents" && app.extension()? == "app";
    bundled.then(|| app.to_path_buf())
}

// ---- App paths, relaunch and the folder dialog (S3b-2c) ----

/// Where this Nōtrino runs from: its bundle (`X.app`, macOS only) and its binary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPaths {
    pub bundle: Option<std::path::PathBuf>,
    /// Empty when the OS can't say.
    pub exe: std::path::PathBuf,
}

static APP_PATHS: std::sync::OnceLock<AppPaths> = std::sync::OnceLock::new();

/// This process's paths, read once, at the first call: `main` makes it first, since an update can swap the binary
/// behind a running app. macOS: the main bundle's (`NSBundle`), its path only when it is an `.app`; elsewhere, or
/// without an executable path from it, `current_exe()`.
pub fn app_paths() -> &'static AppPaths {
    APP_PATHS.get_or_init(|| {
        #[cfg(target_os = "macos")]
        let (bundle, exe) = {
            let b = objc2_foundation::NSBundle::mainBundle();
            (Some(b.bundlePath().to_string().into()), b.executablePath().map(|p| p.to_string().into()))
        };
        #[cfg(not(target_os = "macos"))]
        let (bundle, exe) = (None, None);
        paths_from(bundle, exe, std::env::current_exe)
    })
}

/// `AppPaths` from what the OS reports: `bundle` only when it is an `.app` (a bare binary's main bundle is its folder),
/// `exe`, else `current()`, else an empty path.
fn paths_from(bundle: Option<std::path::PathBuf>, exe: Option<std::path::PathBuf>, current: impl FnOnce() -> std::io::Result<std::path::PathBuf>) -> AppPaths {
    let bundle = bundle.filter(|b| b.extension().is_some_and(|e| e == "app"));
    let exe = exe.or_else(|| current().ok()).unwrap_or_default();
    AppPaths { bundle, exe }
}

/// How to start Nōtrino again: a bundle through `open -n <X.app>` (a new instance, as Finder starts it, so it keeps its
/// bundle identity), otherwise the binary directly. Only macOS has bundles. Either way with `instance::RELAUNCHED_ARG`,
/// so the new one waits for this one to quit and let go of the instance lock.
pub fn relaunch_command(paths: &AppPaths) -> (std::path::PathBuf, Vec<std::ffi::OsString>) {
    let relaunched = crate::instance::RELAUNCHED_ARG.into();
    match &paths.bundle {
        Some(app) => ("/usr/bin/open".into(), vec!["-n".into(), app.clone().into_os_string(), "--args".into(), relaunched]),
        None => (paths.exe.clone(), vec![relaunched]),
    }
}

/// [`relaunch_command`], or a `NotFound` error when what it starts (the bundle, else the binary) is gone since launch:
/// moved to the Trash or deleted, or a binary the OS couldn't name (empty). (`open` would still start, then fail on its
/// own, after this one had quit.) One whose existence can't be checked is tried.
fn checked_relaunch_command(paths: &AppPaths) -> std::io::Result<(std::path::PathBuf, Vec<std::ffi::OsString>)> {
    let source = paths.bundle.as_deref().unwrap_or(&paths.exe);
    if source.as_os_str().is_empty() || !source.try_exists().unwrap_or(true) {
        return Err(std::io::Error::new(std::io::ErrorKind::NotFound, format!("{} is gone", source.display())));
    }
    Ok(relaunch_command(paths))
}

/// Starts a new Nōtrino (`relaunch_command` for `app_paths`) and does not wait for it (this one quits next). The error
/// says what couldn't be started: `NotFound`, with nothing started, when the bundle or binary is gone.
pub fn relaunch() -> std::io::Result<()> {
    let (program, args) = checked_relaunch_command(app_paths())?;
    match std::process::Command::new(&program).args(&args).spawn() {
        Ok(_) => Ok(()),
        Err(e) => Err(std::io::Error::new(e.kind(), format!("{}: {e}", program.display()))),
    }
}

/// Asks for a folder in the system's dialog, titled "Choose the notes folder" and starting at `start`; `done` gets the
/// pick, or `None` when it is canceled. The dialog is a sheet on `parent` (on the Settings window, never on the hidden
/// panel). Returns at once: the dialog runs on the event loop, through rfd's async dialog (its blocking `FileDialog` runs
/// a modal loop that re-enters winit). macOS and Windows; elsewhere `done(None)` at once.
pub fn pick_folder(parent: &slint::Window, start: &std::path::Path, done: Box<dyn FnOnce(Option<std::path::PathBuf>)>) {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        let d = rfd::AsyncFileDialog::new().set_title("Choose the notes folder").set_directory(start).set_parent(&parent.window_handle());
        if let Err(e) = slint::spawn_local(async move { done(d.pick_folder().await.map(|h| h.path().to_path_buf())) }) {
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
        let d = rfd::AsyncFileDialog::new()
            .set_title("Attach Picture")
            .add_filter("Pictures", notrino_core::pictures::PICTURE_EXTENSIONS)
            .set_parent(&parent.window_handle());
        if let Err(e) = slint::spawn_local(async move {
            let picked = d.pick_files().await.unwrap_or_default();
            done(picked.iter().map(|h| h.path().to_path_buf()).collect());
        }) {
            log::warn!("couldn't open the picture dialog: {e}");
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = parent;
        done(Vec::new());
    }
}

/// What the pasteboard offers for a paste, for `attach::choose_paste`. macOS reads the general pasteboard
/// (`macos_paste::read`); elsewhere it offers nothing, so a paste stays text only.
pub fn read_paste() -> crate::attach::PasteOffer {
    #[cfg(target_os = "macos")]
    {
        macos_paste::read()
    }
    #[cfg(not(target_os = "macos"))]
    {
        crate::attach::PasteOffer::default()
    }
}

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

// ---- Files (S3b-2b) ----

/// Shows the folder `dir` in the file manager (macOS: `open`, which opens it in Finder; Windows: `explorer`);
/// elsewhere nothing. Does not wait: a thread runs [`reveal_now`].
pub fn reveal(dir: &std::path::Path) {
    if cfg!(any(target_os = "macos", target_os = "windows")) {
        let dir = dir.to_path_buf();
        std::thread::spawn(move || reveal_now(&dir));
    }
}

/// [`reveal`] on the calling thread: it returns once the file manager has the folder, for a process about to exit.
/// It reaps the child and logs a failure to start it or, from `open`, a failing exit status. (`explorer` exits 1 even
/// when it opened the folder, so its status says nothing.)
pub fn reveal_now(dir: &std::path::Path) {
    open_now(dir, "reveal");
}

/// Opens the image file `path` in its default app (macOS: `open`; Windows: `explorer`); elsewhere nothing. It is what
/// "Open in Preview" on a picture's menu runs. Only an image file opens (`preview_with`). Does not wait: a thread runs
/// the tool, as [`reveal`] does, and logs a failure.
pub fn preview(path: &std::path::Path) {
    preview_with(path, |path| {
        if cfg!(any(target_os = "macos", target_os = "windows")) {
            std::thread::spawn(move || open_now(&path, "open"));
        }
    });
}

/// What `preview` hands the file to (`open`; tests record instead): the file `path` names, canonicalized (a link is
/// followed to its target), when that is a regular file with a picture's name (`is_picture_name`). Anything
/// else (a folder, a program, a link to one, a file that is gone) opens nothing, and is logged.
fn preview_with(path: &std::path::Path, open: impl FnOnce(std::path::PathBuf)) {
    let target = std::fs::canonicalize(path).ok().map(plain_path).filter(|t| {
        let picture = t.file_name().and_then(|n| n.to_str()).is_some_and(notrino_core::pictures::is_picture_name);
        picture && std::fs::metadata(t).is_ok_and(|m| m.is_file())
    });
    match target {
        Some(t) => open(t),
        None => log::warn!("didn't open {} full size: it isn't a picture file", path.display()),
    }
}

/// `p` as the system's tools take it: on Windows, without the `\\?\` that `canonicalize` puts before a drive path.
fn plain_path(p: std::path::PathBuf) -> std::path::PathBuf {
    #[cfg(windows)]
    if let Some(s) = p.to_str().and_then(|s| s.strip_prefix(r"\\?\")).filter(|s| s.as_bytes().get(1) == Some(&b':')) {
        return std::path::PathBuf::from(s);
    }
    p
}

/// Hands `target` to what the system opens it with (`open` on macOS, `explorer` on Windows) and waits for the tool;
/// a failure is logged as "couldn't `what` …".
fn open_now(target: &std::path::Path, what: &str) {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        let tool = if cfg!(target_os = "macos") { "open" } else { "explorer" };
        let failed = match std::process::Command::new(tool).arg(target).status() {
            Ok(st) if st.success() || cfg!(target_os = "windows") => None,
            Ok(st) => Some(format!("{tool} {st}")),
            Err(e) => Some(e.to_string()),
        };
        if let Some(e) = failed {
            log::warn!("couldn't {what} {}: {e}", target.display());
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let _ = (target, what);
}

// ---- About (Settings) ----

/// The system the app runs on, for Settings' About section: e.g. `("macOS", "27.0", "Apple silicon")`.
#[derive(Clone, Debug, PartialEq)]
pub struct OsInfo {
    pub name: &'static str,
    /// Empty when the OS doesn't say.
    pub version: String,
    pub arch: &'static str,
}

/// This system. macOS: `NSProcessInfo`'s version, and "Apple silicon" or "Intel" (an Intel build under Rosetta counts as
/// Apple silicon: `hw.optional.arm64`). Windows: `RtlGetVersion`'s, as "11 (build 26100)", and "x64" or "ARM64".
/// Elsewhere: the OS's and the processor's names, with no version.
pub fn os_info() -> OsInfo {
    #[cfg(target_os = "macos")]
    return mac_os_info();
    #[cfg(windows)]
    return windows_os_info();
    #[cfg(not(any(target_os = "macos", windows)))]
    OsInfo { name: std::env::consts::OS, version: String::new(), arch: std::env::consts::ARCH }
}

#[cfg(target_os = "macos")]
fn mac_os_info() -> OsInfo {
    let v = objc2_foundation::NSProcessInfo::processInfo().operatingSystemVersion();
    let arm = cfg!(target_arch = "aarch64") || sysctl_on("hw.optional.arm64");
    OsInfo { name: "macOS", version: mac_version(v.majorVersion, v.minorVersion, v.patchVersion), arch: if arm { "Apple silicon" } else { "Intel" } }
}

/// The integer sysctl `name` is 1 (false when it isn't there).
#[cfg(target_os = "macos")]
fn sysctl_on(name: &str) -> bool {
    let Ok(c) = std::ffi::CString::new(name) else { return false };
    let mut v: libc::c_int = 0;
    let mut len = std::mem::size_of::<libc::c_int>();
    // SAFETY: a NUL-terminated name, an int to fill and its size; nothing is set.
    let r = unsafe { libc::sysctlbyname(c.as_ptr(), (&mut v as *mut libc::c_int).cast(), &mut len, std::ptr::null_mut(), 0) };
    r == 0 && v == 1
}

#[cfg(windows)]
fn windows_os_info() -> OsInfo {
    /// `OSVERSIONINFOW`.
    #[repr(C)]
    struct OsVersionInfo {
        size: u32,
        major: u32,
        minor: u32,
        build: u32,
        platform: u32,
        csd: [u16; 128],
    }
    #[link(name = "ntdll")]
    extern "system" {
        fn RtlGetVersion(info: *mut OsVersionInfo) -> i32;
    }
    let mut info = OsVersionInfo { size: std::mem::size_of::<OsVersionInfo>() as u32, major: 0, minor: 0, build: 0, platform: 0, csd: [0; 128] };
    // SAFETY: an `OSVERSIONINFOW` with its size set, for `RtlGetVersion` to fill (it returns 0, STATUS_SUCCESS).
    let ok = unsafe { RtlGetVersion(&mut info) } == 0;
    let version = if ok { windows_version(info.major, info.minor, info.build) } else { String::new() };
    let arch = if cfg!(target_arch = "aarch64") {
        "ARM64"
    } else if cfg!(target_arch = "x86_64") {
        "x64"
    } else {
        std::env::consts::ARCH
    };
    OsInfo { name: "Windows", version, arch }
}

/// macOS's version as it names itself: "27.0", "15.1.1" (a zero patch is left out).
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
fn mac_version(major: isize, minor: isize, patch: isize) -> String {
    if patch == 0 {
        format!("{major}.{minor}")
    } else {
        format!("{major}.{minor}.{patch}")
    }
}

/// Windows' version as it names itself: 10.0 from build 22000 on is Windows 11; "11 (build 26100)".
#[cfg_attr(not(any(test, windows)), allow(dead_code))]
fn windows_version(major: u32, minor: u32, build: u32) -> String {
    match (major, minor) {
        (10, 0) if build >= 22_000 => format!("11 (build {build})"),
        (m, 0) => format!("{m} (build {build})"),
        (m, n) => format!("{m}.{n} (build {build})"),
    }
}

/// Puts `text` on the clipboard as plain text (macOS: the general pasteboard; Windows: the clipboard's Unicode text);
/// elsewhere nothing. A failure is logged.
pub fn copy_text(text: &str) {
    #[cfg(target_os = "macos")]
    {
        use objc2_app_kit::{NSPasteboard, NSPasteboardTypeString};
        let pb = NSPasteboard::generalPasteboard();
        pb.clearContents();
        // SAFETY: `NSPasteboardTypeString` is AppKit's constant, set before any code runs.
        if !pb.setString_forType(&objc2_foundation::NSString::from_str(text), unsafe { NSPasteboardTypeString }) {
            log::warn!("couldn't copy to the clipboard");
        }
    }
    #[cfg(windows)]
    if let Err(e) = clipboard_win::set_clipboard_string(text) {
        log::warn!("couldn't copy to the clipboard: {e:?}");
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    let _ = text;
}

/// Opens `url` in the default browser (macOS: `open`; Windows: `explorer`; elsewhere: `xdg-open`), on a thread: only an
/// `http://` or `https://` URL (`open_url_with`).
pub fn open_url(url: &str) {
    open_url_with(url, |url| {
        std::thread::spawn(move || {
            let tool = if cfg!(target_os = "macos") {
                "open"
            } else if cfg!(windows) {
                "explorer"
            } else {
                "xdg-open"
            };
            // `explorer` exits 1 even when it opened the page, so its status says nothing.
            match std::process::Command::new(tool).arg(&url).status() {
                Ok(st) if st.success() || cfg!(windows) => {}
                Ok(st) => log::warn!("couldn't open {url}: {tool} {st}"),
                Err(e) => log::warn!("couldn't open {url}: {e}"),
            }
        });
    });
}

/// System Settings' Screen Recording pane (Privacy & Security).
#[cfg(target_os = "macos")]
const SCREEN_RECORDING_SETTINGS: &str = "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture";

/// Opens System Settings at Screen Recording, which window titles need (the browse window's Projects), with `open` on a
/// thread as `open_url` does: a URL of the system's own, past `open_url`'s web-only check. Elsewhere nothing.
pub fn open_screen_recording_settings() {
    #[cfg(target_os = "macos")]
    std::thread::spawn(|| match std::process::Command::new("open").arg(SCREEN_RECORDING_SETTINGS).status() {
        Ok(st) if st.success() => {}
        Ok(st) => log::warn!("couldn't open the Screen Recording setting: open {st}"),
        Err(e) => log::warn!("couldn't open the Screen Recording setting: {e}"),
    });
}

/// `url` is `https://` with something after it, and no space or control character: the only kind of link Nōtrino opens.
pub fn is_https_url(url: &str) -> bool {
    url.strip_prefix("https://").is_some_and(|rest| !rest.is_empty()) && !url.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// `url` is `http://` or `https://` (lowercase, as `notrino_core::blocks` writes a web link's scheme) with something after
/// it, and no space or control character: the only kind of link `open_url` opens (Graham, 2026-12-04: http too).
pub fn is_web_url(url: &str) -> bool {
    ["https://", "http://"].iter().any(|s| url.strip_prefix(s).is_some_and(|rest| !rest.is_empty()))
        && !url.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// What `open_url` hands the URL to (the browser; tests record instead): `url` when `is_web_url`. Anything else opens
/// nothing, and is logged.
fn open_url_with(url: &str, open: impl FnOnce(String)) {
    if is_web_url(url) {
        open(url.to_string());
    } else {
        log::warn!("didn't open {url:?}: only an http:// or https:// link opens");
    }
}

/// Shows `path` in the file manager: a file selected in its folder (macOS: `open -R`; Windows: `explorer /select,`), a
/// folder opened (`reveal_now`), and a path that is neither the nearest folder above it that exists. Elsewhere nothing.
/// It all runs on a thread, the stats too: on a share that doesn't answer they can hang.
pub fn show_in_file_manager(path: &std::path::Path) {
    if cfg!(any(target_os = "macos", windows)) {
        show_in_file_manager_with(path, file_manager_target, show_target, |job| {
            std::thread::spawn(job);
        });
    }
}

/// `show_in_file_manager`'s work, handed whole to `spawn`: `choose` picks the target (`file_manager_target`), `show`
/// shows it (`show_target`). The caller's thread touches no file.
fn show_in_file_manager_with(
    path: &std::path::Path,
    choose: impl FnOnce(&std::path::Path) -> (std::path::PathBuf, bool) + Send + 'static,
    show: impl FnOnce(std::path::PathBuf, bool) + Send + 'static,
    spawn: impl FnOnce(Box<dyn FnOnce() + Send>),
) {
    let path = path.to_path_buf();
    spawn(Box::new(move || {
        let (target, select) = choose(&path);
        show(target, select);
    }));
}

/// Shows `target` in the file manager, on the calling thread: selected in its folder (`select`), or opened.
fn show_target(target: std::path::PathBuf, select: bool) {
    if !select {
        reveal_now(&target);
        return;
    }
    #[cfg(target_os = "macos")]
    let status = std::process::Command::new("open").arg("-R").arg(&target).status();
    // `explorer` takes `/select,` and the path as one argument, quoted its own way.
    #[cfg(windows)]
    let status = {
        use std::os::windows::process::CommandExt;
        std::process::Command::new("explorer").raw_arg(format!("/select,\"{}\"", target.display())).status()
    };
    #[cfg(any(target_os = "macos", windows))]
    match status {
        Ok(st) if st.success() || cfg!(windows) => {}
        Ok(st) => log::warn!("couldn't show {} in the file manager: {st}", target.display()),
        Err(e) => log::warn!("couldn't show {} in the file manager: {e}", target.display()),
    }
}

/// What `show_in_file_manager` does with `path`: `(path, true)` selects a file, `(folder, false)` opens a folder.
fn file_manager_target(path: &std::path::Path) -> (std::path::PathBuf, bool) {
    if path.is_file() {
        return (path.to_path_buf(), true);
    }
    let dir = path.ancestors().find(|p| p.is_dir()).unwrap_or(path);
    (dir.to_path_buf(), false)
}

/// The alert for a failure that ends the app, shown before any event loop runs (or after it ended): `title`, `text`,
/// and the buttons "Reveal log" and "Quit". It blocks until one is pressed; true for "Reveal log". On Windows, rfd
/// without `common-controls-v6` shows OK and Cancel instead, and OK counts as "Reveal log". Elsewhere nothing is
/// shown: `false`.
pub fn fatal_alert(title: &str, text: &str) -> bool {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        use rfd::{MessageButtons, MessageDialog, MessageDialogResult, MessageLevel};
        const REVEAL: &str = "Reveal log";
        let pressed = MessageDialog::new()
            .set_level(MessageLevel::Error)
            .set_title(title)
            .set_description(text)
            .set_buttons(MessageButtons::OkCancelCustom(REVEAL.into(), "Quit".into()))
            .show();
        match pressed {
            MessageDialogResult::Custom(b) => b == REVEAL,
            MessageDialogResult::Ok => true,
            _ => false,
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = (title, text);
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    /// Tests never read the machine's Reduce Motion: on a Mac with it on (CI's), motion tests would see every spring
    /// land at once.
    #[test]
    fn tests_read_reduce_motion_as_off() {
        assert!(!reduce_motion());
    }

    /// Where there is no Trash, a file is deleted, and a folder with everything in it; a missing one is `NotFound`.
    #[test]
    fn delete_item_deletes_a_file_or_a_whole_folder() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("a.md");
        std::fs::write(&file, "note").unwrap();
        let dir = d.path().join("a.assets");
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("x.png"), "png").unwrap();
        std::fs::write(dir.join("sub/y.png"), "png").unwrap();
        delete_item(&file).unwrap();
        delete_item(&dir).unwrap();
        assert!(!file.exists() && !dir.exists());
        assert_eq!(delete_item(&file).unwrap_err().kind(), std::io::ErrorKind::NotFound);
    }

    /// A link to a folder is removed as a link: the folder it points at, and what's in it, stay.
    #[cfg(unix)]
    #[test]
    fn delete_item_removes_a_link_to_a_folder_and_never_follows_it() {
        let d = tempfile::tempdir().unwrap();
        let target = d.path().join("elsewhere");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("keep.png"), "png").unwrap();
        let link = d.path().join("a.assets");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        delete_item(&link).unwrap();
        assert!(std::fs::symlink_metadata(&link).is_err(), "the link is gone");
        assert_eq!(std::fs::read_to_string(target.join("keep.png")).unwrap(), "png");
    }

    #[test]
    fn a_bundle_relaunches_through_open_and_a_binary_directly() {
        use std::ffi::OsString;
        let bundled = AppPaths { bundle: Some("/A/Nōtrino.app".into()), exe: "/A/Nōtrino.app/Contents/MacOS/notrino".into() };
        let args = |a: &[&str]| a.iter().map(OsString::from).collect::<Vec<_>>();
        assert_eq!(relaunch_command(&bundled), (PathBuf::from("/usr/bin/open"), args(&["-n", "/A/Nōtrino.app", "--args", "--relaunched"])));
        let bare = AppPaths { bundle: None, exe: "/c/target/debug/notrino".into() };
        assert_eq!(relaunch_command(&bare), (PathBuf::from("/c/target/debug/notrino"), args(&["--relaunched"])));
    }

    /// A bundle (or, without one, a binary) that is gone since launch (moved to the Trash, deleted) starts nothing: the
    /// error is `NotFound`, before any spawn, so this Nōtrino goes on.
    #[test]
    fn a_relaunch_from_a_bundle_or_binary_that_is_gone_starts_nothing() {
        let d = tempfile::tempdir().unwrap();
        let app = d.path().join("Nōtrino.app");
        let exe = app.join("Contents/MacOS/notrino");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, "").unwrap();
        let bundled = AppPaths { bundle: Some(app.clone()), exe: exe.clone() };
        let bare = AppPaths { bundle: None, exe: exe.clone() };
        assert_eq!(checked_relaunch_command(&bundled).unwrap(), relaunch_command(&bundled));
        assert_eq!(checked_relaunch_command(&bare).unwrap(), relaunch_command(&bare));

        let moved = AppPaths { bundle: Some(d.path().join("Gone.app")), exe: exe.clone() };
        assert_eq!(checked_relaunch_command(&moved).unwrap_err().kind(), std::io::ErrorKind::NotFound, "the bundle is what starts");
        std::fs::remove_dir_all(&app).unwrap();
        for paths in [&bundled, &bare, &AppPaths { bundle: None, exe: PathBuf::new() }] {
            let e = checked_relaunch_command(paths).unwrap_err();
            assert_eq!(e.kind(), std::io::ErrorKind::NotFound, "{paths:?}");
        }
    }

    /// Only an `.app` counts as the bundle (a bare binary's main bundle is its folder), and without a binary path from
    /// the OS the process's own is used.
    #[test]
    fn app_paths_keep_only_an_app_bundle_and_fall_back_to_current_exe() {
        let app = paths_from(Some("/A/Nōtrino.app".into()), Some("/A/Nōtrino.app/Contents/MacOS/notrino".into()), || unreachable!());
        assert_eq!(app, AppPaths { bundle: Some("/A/Nōtrino.app".into()), exe: "/A/Nōtrino.app/Contents/MacOS/notrino".into() });
        let bare = paths_from(Some("/c/target/debug".into()), None, || Ok("/c/target/debug/notrino".into()));
        assert_eq!(bare, AppPaths { bundle: None, exe: "/c/target/debug/notrino".into() });
        assert_eq!(paths_from(None, None, || Err(std::io::Error::other("gone"))).exe, PathBuf::new(), "unknown");
    }

    /// The test binary runs outside any bundle: its paths are its own binary's, read once.
    #[test]
    fn a_bare_binary_has_no_bundle() {
        let p = app_paths();
        assert_eq!(p.bundle, None);
        let canon = |p: &Path| std::fs::canonicalize(p).unwrap();
        assert_eq!(canon(&p.exe), canon(&std::env::current_exe().unwrap()));
        assert!(std::ptr::eq(p, app_paths()), "read once");
    }

    #[test]
    fn preview_opens_a_heic() {
        let d = tempfile::tempdir().unwrap();
        let heic = d.path().join("a.heic");
        std::fs::write(&heic, b"pixels").unwrap();
        let mut got = Vec::new();
        preview_with(&heic, |t| got.push(t));
        assert_eq!(got, [plain_path(std::fs::canonicalize(&heic).unwrap())]);
    }

    #[test]
    fn preview_opens_only_an_image_file() {
        let d = tempfile::tempdir().unwrap();
        let opened = |p: &Path| {
            let mut got = Vec::new();
            preview_with(p, |t| got.push(t));
            got
        };
        let canon = |p: &Path| plain_path(std::fs::canonicalize(p).unwrap());
        let png = d.path().join("a.png");
        let jpeg = d.path().join("B.JPEG");
        for p in [&png, &jpeg] {
            std::fs::write(p, b"pixels").unwrap();
            assert_eq!(opened(p), [canon(p)], "{p:?}");
        }
        std::fs::create_dir(d.path().join("sub")).unwrap();
        assert_eq!(opened(&d.path().join("sub/../a.png")), [canon(&png)], "the canonical path");
        let md = d.path().join("notes.md");
        let app = d.path().join("x.command");
        std::fs::write(&md, b"words").unwrap();
        std::fs::write(&app, b"#!/bin/sh").unwrap();
        let dir = d.path().join("dir.png");
        std::fs::create_dir(&dir).unwrap();
        for p in [md, app.clone(), dir, d.path().join("missing.png")] {
            assert!(opened(&p).is_empty(), "{p:?}");
        }
        #[cfg(unix)]
        {
            let link = d.path().join("link.png");
            std::os::unix::fs::symlink(&app, &link).unwrap();
            assert!(opened(&link).is_empty(), "a picture's name on something else");
            let ok = d.path().join("ok.png");
            std::os::unix::fs::symlink(&png, &ok).unwrap();
            assert_eq!(opened(&ok), [canon(&png)], "a link to a picture opens the picture");
        }
    }

    #[test]
    fn os_versions_read_as_the_os_names_them() {
        assert_eq!(mac_version(27, 0, 0), "27.0");
        assert_eq!(mac_version(15, 1, 1), "15.1.1");
        assert_eq!(windows_version(10, 0, 19045), "10 (build 19045)");
        assert_eq!(windows_version(10, 0, 22000), "11 (build 22000)");
        assert_eq!(windows_version(10, 0, 26100), "11 (build 26100)");
        assert_eq!(windows_version(6, 3, 9600), "6.3 (build 9600)");
    }

    #[test]
    fn this_system_has_a_name_and_a_processor() {
        let os = os_info();
        assert!(!os.name.is_empty() && !os.arch.is_empty(), "{os:?}");
        #[cfg(target_os = "macos")]
        {
            assert_eq!(os.name, "macOS");
            assert!(os.version.starts_with(|c: char| c.is_ascii_digit()) && os.version.contains('.'), "{os:?}");
            assert!(["Apple silicon", "Intel"].contains(&os.arch), "{os:?}");
        }
    }

    #[test]
    fn only_a_web_url_opens() {
        let opened = |u: &str| {
            let mut got = Vec::new();
            open_url_with(u, |t| got.push(t));
            got
        };
        assert_eq!(opened("https://github.com/example/notrino"), ["https://github.com/example/notrino"]);
        assert_eq!(opened("http://example.com"), ["http://example.com"]);
        for u in ["http://", "http://a b", "file:///etc/passwd", "/Applications/Calculator.app", "https://", "https://a b", "https://a\nb", "-a Terminal"] {
            assert!(opened(u).is_empty(), "{u:?}");
        }
    }

    #[test]
    fn a_file_is_selected_and_a_folder_opened() {
        let d = tempfile::tempdir().unwrap();
        let (file, dir) = (d.path().join("notrino.log"), d.path().join("sub"));
        std::fs::write(&file, "").unwrap();
        std::fs::create_dir(&dir).unwrap();
        assert_eq!(file_manager_target(&file), (file.clone(), true));
        assert_eq!(file_manager_target(&dir), (dir.clone(), false));
        assert_eq!(file_manager_target(&dir.join("gone/notrino.log")), (dir.clone(), false), "the nearest folder that exists");
    }

    /// The target is chosen on the spawned thread, never the caller's: its stats can hang on a share that doesn't answer,
    /// and Settings calls this from the main thread.
    #[test]
    fn show_in_file_manager_stats_nothing_before_its_thread() {
        use std::sync::{Arc, Mutex};
        let log = Arc::new(Mutex::new(Vec::<String>::new()));
        let (chose, shown) = (log.clone(), log.clone());
        let mut job = None;
        show_in_file_manager_with(
            Path::new("/Volumes/share/notrino.log"),
            move |p: &Path| {
                chose.lock().unwrap().push(format!("chose {}", p.display()));
                (p.to_path_buf(), true)
            },
            move |t: PathBuf, select: bool| shown.lock().unwrap().push(format!("show {} {select}", t.display())),
            |j| job = Some(j),
        );
        assert!(log.lock().unwrap().is_empty(), "nothing on the caller's thread");
        job.expect("handed to a thread")();
        assert_eq!(*log.lock().unwrap(), ["chose /Volumes/share/notrino.log", "show /Volumes/share/notrino.log true"]);
    }

    /// A plain file (not in iCloud) has no hidden versions.
    #[test]
    fn a_plain_file_has_no_icloud_versions() {
        let d = tempfile::tempdir().unwrap();
        let note = d.path().join("n.md");
        std::fs::write(&note, "words").unwrap();
        assert!(icloud_versions(&note).is_empty());
    }

    #[test]
    fn a_plain_folder_is_not_in_icloud() {
        let d = tempfile::tempdir().unwrap();
        assert!(!in_icloud(d.path()));
    }

    #[test]
    fn start_download_declines_a_plain_file() {
        let d = tempfile::tempdir().unwrap();
        let note = d.path().join("n.md");
        std::fs::write(&note, "words").unwrap();
        assert!(!start_download(&note));
    }

    /// Resolving a plain file's versions, even listed ones, does nothing to it.
    #[test]
    fn resolving_a_plain_file_is_a_no_op() {
        let d = tempfile::tempdir().unwrap();
        let note = d.path().join("n.md");
        std::fs::write(&note, "words").unwrap();
        let listed = [notrino_core::syncer::HiddenVersion { id: "v".into(), text: "other words".into(), modified: None }];
        resolve_icloud_versions(&note, &listed).unwrap();
        assert_eq!(std::fs::read_to_string(&note).unwrap(), "words");
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 1, "nothing beside it");
    }

    #[test]
    fn a_bundle_is_found_from_its_binary() {
        assert_eq!(bundle_of(Path::new("/Applications/Nōtrino.app/Contents/MacOS/notrino")), Some(PathBuf::from("/Applications/Nōtrino.app")));
        for p in ["/Users/g/code/target/debug/notrino", "/x/MacOS/notrino", "/x/Contents/MacOS/notrino", "/x.app/MacOS/notrino", "notrino"] {
            assert_eq!(bundle_of(Path::new(p)), None, "{p}");
        }
    }
}
