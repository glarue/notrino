//! Off the Mac. Windows: the Recycle Bin, and the displays and the cursor in placement units (`win_units`). Linux:
//! a trash is a delete, and there are no displays or cursor. Both: capture and OCR are unsupported, app context is
//! unknown, and there is no iCloud, click count or focus hand-back.
// ---- Capture / OCR / app context: not implemented on Windows yet ----
use super::{CaptureError, FocusRestore, Permission, ScreenCapture, TextRecognizer};
use crate::placement::Display;

#[derive(Default)]
pub struct Capture;

impl ScreenCapture for Capture {
    // Granted so capture() reports Unsupported instead of a bogus permission error.
    fn permission(&self) -> Permission {
        Permission::Granted
    }
    fn request_permission(&self) -> Permission {
        Permission::Granted
    }
    fn capture(&self) -> Result<notrino_core::image::Frame, CaptureError> {
        Err(CaptureError::Unsupported)
    }
}

pub struct Ocr;

impl TextRecognizer for Ocr {
    fn recognize_png(&self, _png: &[u8]) -> Result<String, CaptureError> {
        Err(CaptureError::Unsupported)
    }
}

pub fn app_context(_pid: i32) -> Option<notrino_core::note::AppContext> {
    None
}

// ---- Syncing's files: the Recycle Bin on Windows, a delete elsewhere; no iCloud here ----

/// Moves the file or folder at `path` to the Recycle Bin; it never deletes outright. Refused, with nothing touched: a
/// path that isn't absolute, or isn't a plain drive or share path (`InvalidInput`, `is_plain`); a missing one
/// (`NotFound`); one on a drive with no Recycle Bin (`Unsupported`: `SHQueryRecycleBinW` fails for the drive's root).
/// Then `SHFileOperationW` deletes it with undo (`FOF_ALLOWUNDO`), with no progress, confirmation or error UI, except
/// the system's warning when an item would be destroyed rather than recycled (`FOF_WANTNUKEWARNING`). A failure, or
/// that warning answered No, is an error.
#[cfg(windows)]
pub fn trash(path: &std::path::Path) -> std::io::Result<()> {
    use std::io::{Error, ErrorKind};
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Component, PathBuf};
    use windows_sys::Win32::UI::Shell::{
        SHFileOperationW, SHQueryRecycleBinW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOF_WANTNUKEWARNING, FO_DELETE,
        SHFILEOPSTRUCTW, SHQUERYRBINFO,
    };

    let refuse = |why: &str| Error::new(ErrorKind::InvalidInput, format!("{} can't go to the Recycle Bin: {why}", path.display()));
    // SHFileOperationW resolves a relative name against the working directory, and then doesn't recycle it.
    if !path.is_absolute() {
        return Err(refuse("the path isn't absolute"));
    }
    if !is_plain(path) {
        return Err(refuse("only a plain drive or share path, with no wildcard, can"));
    }
    std::fs::symlink_metadata(path)?;
    // UTF-16, with `/` as the `\` it stands for in a plain path.
    let wide = |p: &std::path::Path| p.as_os_str().encode_wide().map(|c| if c == u16::from(b'/') { u16::from(b'\\') } else { c }).collect::<Vec<u16>>();

    let root: PathBuf = path.components().take_while(|c| matches!(c, Component::Prefix(_) | Component::RootDir)).collect();
    let mut root_w = wide(&root);
    root_w.push(0);
    let mut info = SHQUERYRBINFO { cbSize: std::mem::size_of::<SHQUERYRBINFO>() as u32, i64Size: 0, i64NumItems: 0 };
    // SAFETY: a NUL-terminated root path and an SHQUERYRBINFO with its size set, both alive for the call.
    if unsafe { SHQueryRecycleBinW(root_w.as_ptr(), &mut info) } != 0 {
        return Err(Error::new(ErrorKind::Unsupported, format!("this drive has no Recycle Bin ({})", root.display())));
    }

    // The list of names: this one, ended by a NUL, then the NUL that ends the list.
    let mut from = wide(path);
    from.extend([0, 0]);
    let mut op = SHFILEOPSTRUCTW {
        hwnd: std::ptr::null_mut(),
        wFunc: FO_DELETE,
        pFrom: from.as_ptr(),
        pTo: std::ptr::null(),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI | FOF_WANTNUKEWARNING) as u16,
        fAnyOperationsAborted: 0,
        hNameMappings: std::ptr::null_mut(),
        lpszProgressTitle: std::ptr::null(),
    };
    // SAFETY: `op` names one absolute path in a double-NUL-terminated list that outlives the call; no destination, no
    // owner window, no name mappings asked for.
    let r = unsafe { SHFileOperationW(&mut op) };
    if r != 0 {
        return Err(Error::other(format!("{} didn't go to the Recycle Bin (SHFileOperationW {r:#x})", path.display())));
    }
    if op.fAnyOperationsAborted != 0 {
        return Err(Error::other(format!("{} didn't go to the Recycle Bin: the move was canceled", path.display())));
    }
    Ok(())
}

/// Whether the absolute `path` is one `SHFileOperationW` takes as named: a drive (`C:\…`) or share (`\\server\share\…`)
/// path, with no wildcard (`*`, `?`) or NUL. It fails on a verbatim (`\\?\`) path, reads `*` and `?` as wildcards
/// (unpredictably outside the file name), and a NUL would end the name and start a second one in its list.
#[cfg(windows)]
fn is_plain(path: &std::path::Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Component, Prefix};
    let drive_or_share = matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_) | Prefix::UNC(..)));
    drive_or_share && !path.as_os_str().encode_wide().any(|c| c == 0 || c == u16::from(b'*') || c == u16::from(b'?'))
}

/// Deletes the file or folder at `path` (`super::delete_item`): there is no Trash call here.
#[cfg(not(windows))]
pub fn trash(path: &std::path::Path) -> std::io::Result<()> {
    super::delete_item(path)
}

/// No hidden versions: there is no iCloud here.
pub fn icloud_versions(_path: &std::path::Path) -> Vec<notrino_core::syncer::HiddenVersion> {
    Vec::new()
}

/// Nothing to resolve.
pub fn resolve_icloud_versions(_path: &std::path::Path, _versions: &[notrino_core::syncer::HiddenVersion]) -> std::io::Result<()> {
    Ok(())
}

/// Not in iCloud: there is no iCloud here.
pub fn in_icloud(_path: &std::path::Path) -> bool {
    false
}

/// Nothing to download: never asked.
pub fn start_download(_path: &std::path::Path) -> bool {
    false
}

// ---- The app: the displays and the cursor (Windows only); no click count or focus hand-back here ----

/// The monitors as Win32 reports them (`EnumDisplayMonitors`; `GetMonitorInfoW`'s device name and full and work rects;
/// `GetDpiForMonitor`'s effective DPI, 96 when it gives none), the one under the cursor first (`cursor_first`). The
/// Windows panel host's list; `displays` is the same list in placement units.
#[cfg(windows)]
pub fn monitors() -> Vec<super::win_units::Monitor> {
    let all = enum_monitors();
    match cursor_px() {
        Some(p) => super::win_units::cursor_first(all, p),
        None => all,
    }
}

/// The monitors (`monitors`), each in its own placement units (`win_units::display_of`), the one under the cursor
/// first.
#[cfg(windows)]
pub fn displays() -> Vec<Display> {
    monitors().iter().map(super::win_units::display_of).collect()
}

/// The mouse position (`GetCursorPos`), in the placement units of the monitor that holds it (the first monitor's when
/// none does); `None` when Windows won't say (another desktop has the input) or there is no monitor.
#[cfg(windows)]
pub fn cursor() -> Option<(f64, f64)> {
    let p = cursor_px()?;
    let all = super::win_units::cursor_first(enum_monitors(), p);
    Some(super::win_units::point_units(all.first()?, p))
}

#[cfg(not(windows))]
pub fn displays() -> Vec<Display> {
    Vec::new()
}

#[cfg(not(windows))]
pub fn cursor() -> Option<(f64, f64)> {
    None
}

/// Every monitor, in `EnumDisplayMonitors`' order; one `GetMonitorInfoW` can't read is left out.
#[cfg(windows)]
fn enum_monitors() -> Vec<super::win_units::Monitor> {
    use windows_sys::Win32::Foundation::{BOOL, LPARAM, RECT, TRUE};
    use windows_sys::Win32::Graphics::Gdi::{EnumDisplayMonitors, HDC, HMONITOR};

    /// Collects each monitor's handle into the `Vec<HMONITOR>` that `data` points at.
    unsafe extern "system" fn each(monitor: HMONITOR, _dc: HDC, _clip: *mut RECT, data: LPARAM) -> BOOL {
        // SAFETY: `data` is `enum_monitors`' `&mut Vec<HMONITOR>`, alive and not otherwise borrowed while
        // `EnumDisplayMonitors` calls this.
        unsafe { (*(data as *mut Vec<HMONITOR>)).push(monitor) };
        TRUE
    }

    let mut handles: Vec<HMONITOR> = Vec::new();
    // SAFETY: no DC and no clip rect (every monitor); the callback runs only during the call, while `handles` lives.
    let ok = unsafe { EnumDisplayMonitors(std::ptr::null_mut(), std::ptr::null(), Some(each), &mut handles as *mut Vec<HMONITOR> as LPARAM) };
    if ok == 0 {
        log::warn!("couldn't list the monitors: {}", std::io::Error::last_os_error());
    }
    handles.into_iter().filter_map(monitor_of).collect()
}

/// One monitor as Win32 reports it; `None` when `GetMonitorInfoW` can't read it.
#[cfg(windows)]
fn monitor_of(monitor: windows_sys::Win32::Graphics::Gdi::HMONITOR) -> Option<super::win_units::Monitor> {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITORINFO, MONITORINFOEXW};
    use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};

    const NONE: RECT = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    let mut info = MONITORINFOEXW {
        monitorInfo: MONITORINFO { cbSize: std::mem::size_of::<MONITORINFOEXW>() as u32, rcMonitor: NONE, rcWork: NONE, dwFlags: 0 },
        szDevice: [0; 32],
    };
    // SAFETY: a MONITORINFOEXW with its size set, passed as the MONITORINFO it starts with; it outlives the call.
    if unsafe { GetMonitorInfoW(monitor, &mut info as *mut MONITORINFOEXW as *mut MONITORINFO) } == 0 {
        return None;
    }
    let (mut dpi, mut dpi_y) = (0u32, 0u32);
    // SAFETY: two u32s for the call to fill.
    let read = unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y) } == 0;
    let device = &info.szDevice;
    let id = String::from_utf16_lossy(&device[..device.iter().position(|&c| c == 0).unwrap_or(device.len())]);
    let edges = |r: RECT| [r.left, r.top, r.right, r.bottom];
    Some(super::win_units::Monitor {
        id,
        full: edges(info.monitorInfo.rcMonitor),
        work: edges(info.monitorInfo.rcWork),
        dpi: if read && dpi > 0 { dpi } else { 96 },
    })
}

/// The mouse position in physical pixels (`GetCursorPos`); `None` when Windows won't say.
#[cfg(windows)]
fn cursor_px() -> Option<(i32, i32)> {
    let mut p = windows_sys::Win32::Foundation::POINT { x: 0, y: 0 };
    // SAFETY: a POINT for the call to fill.
    let ok = unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut p) } != 0;
    ok.then_some((p.x, p.y))
}

/// Click count of the mouse event being handled.
pub fn click_count() -> i64 {
    0
}

#[derive(Default)]
pub struct Focus;

impl Focus {
    pub fn record_frontmost(&mut self) {}
    pub fn recorded_pid(&self) -> Option<i32> {
        None
    }
}

impl FocusRestore for Focus {
    fn record(&mut self) {}
    fn restore(&mut self) -> bool {
        false
    }
}

/// The caret's whole visible-hidden cycle by Slint's rule on Windows: `GetCaretBlinkTime()` is the half cycle; INFINITE
/// means no blink, 0 means 1000 ms.
#[cfg(windows)]
pub fn caret_blink_cycle() -> std::time::Duration {
    use std::time::Duration;
    match unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetCaretBlinkTime() } {
        u32::MAX => Duration::ZERO,
        0 => Duration::from_millis(1000),
        ms => Duration::from_millis(ms as u64 * 2),
    }
}

/// The Recycle Bin: the runner's own takes what these trash, each from a temp folder of its own.
#[cfg(all(test, windows))]
mod tests {
    use super::trash;
    use std::io::ErrorKind;
    use std::path::Path;

    #[test]
    fn a_trashed_file_leaves_its_path() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("note.md");
        std::fs::write(&file, "words").unwrap();
        trash(&file).unwrap();
        assert!(!file.exists());
    }

    #[test]
    fn a_trashed_folder_leaves_with_what_it_holds() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("note.assets");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("a.png"), "png").unwrap();
        trash(&dir).unwrap();
        assert!(!dir.exists());
    }

    #[test]
    fn a_missing_path_is_not_found_and_nothing_is_touched() {
        let d = tempfile::tempdir().unwrap();
        let sibling = d.path().join("kept.md");
        std::fs::write(&sibling, "words").unwrap();
        assert_eq!(trash(&d.path().join("missing.md")).unwrap_err().kind(), ErrorKind::NotFound);
        assert!(sibling.exists());
    }

    #[test]
    fn a_relative_path_is_refused() {
        assert_eq!(trash(Path::new("note.md")).unwrap_err().kind(), ErrorKind::InvalidInput);
    }
}
