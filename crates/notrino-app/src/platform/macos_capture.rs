//! macOS: ScreenCaptureKit capture, Vision OCR, CGWindowList app context.
//! No Accessibility permission is used anywhere here.
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use block2::RcBlock;
use notrino_core::image::Frame;
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::AnyObject;
use objc2::AnyThread;
use objc2_app_kit::NSRunningApplication;
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    kCGColorSpaceSRGB, CGBitmapContextCreate, CGBitmapInfo, CGColorSpace, CGContext, CGEvent,
    CGImage, CGImageAlphaInfo, CGMainDisplayID, CGPreflightScreenCaptureAccess,
    CGRequestScreenCaptureAccess, CGWindowListCopyWindowInfo, CGWindowListOption,
};
use objc2_foundation::{
    NSArray, NSData, NSDictionary, NSError, NSNumber, NSOperatingSystemVersion, NSProcessInfo,
    NSString,
};
use objc2_screen_capture_kit::{
    SCContentFilter, SCDisplay, SCScreenshotManager, SCShareableContent, SCStreamConfiguration,
    SCWindow,
};
use objc2_vision::{
    VNImageRequestHandler, VNRecognizeTextRequest, VNRequest, VNRequestTextRecognitionLevel,
};

use super::{CaptureError, Permission, ScreenCapture, TextRecognizer};

const TIMEOUT: Duration = Duration::from_secs(3);
/// SCStreamErrorUserDeclined: TCC says no (what a just-granted, not-yet-relaunched process sees, and one whose
/// permission was turned off since: `capture::declined` tells them apart).
const SC_ERR_USER_DECLINED: isize = -3801;

#[derive(Default)]
pub struct Capture {
    requested: AtomicBool,
}

impl ScreenCapture for Capture {
    fn permission(&self) -> Permission {
        if CGPreflightScreenCaptureAccess() {
            Permission::Granted
        } else if self.requested.load(Ordering::Relaxed) {
            Permission::Denied
        } else {
            Permission::Unknown
        }
    }

    fn request_permission(&self) -> Permission {
        // The OS shows its prompt only on the first call per launch; guard so we never re-ask.
        if CGPreflightScreenCaptureAccess() {
            return Permission::Granted;
        }
        if self.requested.swap(true, Ordering::Relaxed) {
            return Permission::Denied;
        }
        if CGRequestScreenCaptureAccess() {
            Permission::Granted
        } else {
            Permission::Denied
        }
    }

    fn capture(&self) -> Result<Frame, CaptureError> {
        // Runs on a pooled worker thread with no ambient pool: drain autoreleased ObjC objects per capture.
        autoreleasepool(|_| self.capture_inner())
    }
}

impl Capture {
    fn capture_inner(&self) -> Result<Frame, CaptureError> {
        // SCScreenshotManager, contentRect and pointPixelScale are macOS 14+; on older systems objc2
        // would panic on the missing class inside the completion handler.
        if !NSProcessInfo::processInfo().isOperatingSystemAtLeastVersion(NSOperatingSystemVersion {
            majorVersion: 14,
            minorVersion: 0,
            patchVersion: 0,
        }) {
            return Err(CaptureError::Unsupported);
        }
        if !CGPreflightScreenCaptureAccess() {
            // Asked this launch and still false: the user most likely just granted it; TCC applies on relaunch.
            return Err(if self.requested.load(Ordering::Relaxed) {
                CaptureError::NeedsRelaunch
            } else {
                CaptureError::NeedsPermission
            });
        }
        let asked = self.requested.load(Ordering::Relaxed);
        let (tx, rx) = mpsc::channel::<Result<Frame, CaptureError>>();
        let tx2 = tx.clone();
        // Everything non-Send stays inside the completion handlers; only the finished Frame crosses.
        let outer = RcBlock::new(move |content: *mut SCShareableContent, err: *mut NSError| {
            let r = autoreleasepool(|_| match NonNull::new(content) {
                // SAFETY: SCK passes a valid object (or null with an error) for the duration of the call.
                Some(c) => capture_from_content(unsafe { c.as_ref() }, tx2.clone(), asked),
                None => Err(map_error(err, asked)),
            });
            if let Err(e) = r {
                let _ = tx2.send(Err(e));
            }
        });
        // SAFETY: valid block; completion handler may run on any queue, which is what we handle.
        unsafe { SCShareableContent::getShareableContentWithCompletionHandler(&outer) };
        drop(tx);
        match rx.recv_timeout(TIMEOUT) {
            Ok(r) => r,
            Err(mpsc::RecvTimeoutError::Timeout) => Err(CaptureError::Failed("timeout".into())),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err(CaptureError::Failed("capture handler dropped".into()))
            }
        }
    }
}

/// A ScreenCaptureKit error as a `CaptureError`; a decline goes through `capture::declined` with `asked`, whether the
/// permission was requested this launch.
fn map_error(err: *mut NSError, asked: bool) -> CaptureError {
    // SAFETY: the pointer is either null or a live NSError for the duration of the handler.
    match unsafe { err.as_ref() } {
        Some(e) if e.code() == SC_ERR_USER_DECLINED => crate::capture::declined(asked),
        Some(e) => CaptureError::Failed(e.localizedDescription().to_string()),
        None => CaptureError::Failed("unknown ScreenCaptureKit error".into()),
    }
}

/// Runs inside the shareable-content handler. Returns Err only for synchronous failures;
/// the screenshot result itself is sent on `tx` from the second handler.
fn capture_from_content(
    content: &SCShareableContent,
    tx: mpsc::Sender<Result<Frame, CaptureError>>,
    asked: bool,
) -> Result<(), CaptureError> {
    // SAFETY: plain getters on live SCK objects.
    unsafe {
        let displays = content.displays();
        let cursor = cursor_location();
        let display: Retained<SCDisplay> = displays
            .iter()
            .find(|d| {
                let f = d.frame();
                cursor.is_some_and(|(x, y)| {
                    x >= f.origin.x
                        && x < f.origin.x + f.size.width
                        && y >= f.origin.y
                        && y < f.origin.y + f.size.height
                })
            })
            .or_else(|| displays.iter().find(|d| d.displayID() == CGMainDisplayID()))
            .or_else(|| displays.iter().next())
            .ok_or_else(|| CaptureError::Failed("no display".into()))?;

        let pid = std::process::id() as i32;
        let ours: Vec<_> = content
            .applications()
            .iter()
            .filter(|a| a.processID() == pid)
            .collect();
        let filter = if !ours.is_empty() {
            let excluded = NSArray::from_retained_slice(&ours);
            SCContentFilter::initWithDisplay_excludingApplications_exceptingWindows(
                SCContentFilter::alloc(),
                &display,
                &excluded,
                &NSArray::new(),
            )
        } else {
            // Our app isn't listed: exclude our windows one by one. Never capture un-excluded.
            let own: Vec<Retained<SCWindow>> = content
                .windows()
                .iter()
                .filter(|w| w.owningApplication().is_some_and(|a| a.processID() == pid))
                .collect();
            if own.is_empty() {
                if has_own_visible_window(pid) {
                    return Err(CaptureError::Failed("cannot exclude own windows".into()));
                }
                // No windows of ours exist, so there is nothing to leak.
                SCContentFilter::initWithDisplay_excludingWindows(
                    SCContentFilter::alloc(),
                    &display,
                    &NSArray::new(),
                )
            } else {
                SCContentFilter::initWithDisplay_excludingWindows(
                    SCContentFilter::alloc(),
                    &display,
                    &NSArray::from_retained_slice(&own),
                )
            }
        };

        // Point size × backing scale = the display's pixel size.
        let rect = filter.contentRect();
        let scale = f64::from(filter.pointPixelScale()).max(1.0);
        let (w, h) = (
            (rect.size.width * scale).round() as usize,
            (rect.size.height * scale).round() as usize,
        );
        if w == 0 || h == 0 {
            return Err(CaptureError::Failed("empty display".into()));
        }
        let config = SCStreamConfiguration::new();
        config.setWidth(w);
        config.setHeight(h);
        config.setShowsCursor(false);

        let inner = RcBlock::new(move |image: *mut CGImage, err: *mut NSError| {
            // SCK's queue has no pool we drain: objects autoreleased by the draw (color-converted copies of
            // the full-screen image) would otherwise outlive the capture.
            let r = autoreleasepool(|_| match NonNull::new(image) {
                Some(i) => frame_from_image(i.as_ref()),
                None => Err(map_error(err, asked)),
            });
            let _ = tx.send(r);
        });
        SCScreenshotManager::captureImageWithFilter_configuration_completionHandler(
            &filter,
            &config,
            Some(&inner),
        );
    }
    Ok(())
}

/// Mouse position in the same top-left global space as SCDisplay.frame.
fn cursor_location() -> Option<(f64, f64)> {
    let ev = CGEvent::new(None)?;
    let p = CGEvent::location(Some(&ev));
    Some((p.x, p.y))
}

/// Draw the image into an sRGB RGBA8 bitmap context: no assumptions about the source byte order,
/// alpha or stride. The context writes straight into the output buffer (no intermediate copy).
fn frame_from_image(img: &CGImage) -> Result<Frame, CaptureError> {
    let (w, h) = (CGImage::width(Some(img)), CGImage::height(Some(img)));
    if w == 0 || h == 0 {
        return Err(CaptureError::Failed("empty image".into()));
    }
    let mut rgba = notrino_core::pagebuf::PageBuf::zeroed(w * h * 4);
    let space = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB }))
        .ok_or_else(|| CaptureError::Failed("no sRGB color space".into()))?;
    let info = CGBitmapInfo(CGImageAlphaInfo::PremultipliedLast.0);
    // SAFETY: the buffer is w*h*4 bytes, matches the declared geometry, and outlives `ctx`.
    let ctx = unsafe {
        CGBitmapContextCreate(
            rgba.as_mut_ptr().cast(),
            w,
            h,
            8,
            w * 4,
            Some(&space),
            info.0,
        )
    }
    .ok_or_else(|| CaptureError::Failed("bitmap context".into()))?;
    let rect = CGRect {
        origin: CGPoint { x: 0.0, y: 0.0 },
        size: CGSize {
            width: w as f64,
            height: h as f64,
        },
    };
    CGContext::draw_image(Some(&ctx), rect, Some(img));
    drop(ctx);
    // Screen content is opaque; make sure of it.
    for px in rgba.chunks_exact_mut(4) {
        px[3] = 255;
    }
    Ok(Frame {
        width: w as u32,
        height: h as u32,
        rgba,
    })
}

pub struct Ocr;

impl TextRecognizer for Ocr {
    fn recognize_png(&self, png: &[u8]) -> Result<String, CaptureError> {
        // Vision runs synchronously on the calling (non-main) thread; accurate mode on a full
        // screenshot can take longer than the capture timeout, so no timeout is applied here.
        autoreleasepool(|_| {
            let data = NSData::with_bytes(png);
            let handler = VNImageRequestHandler::initWithData_options(
                VNImageRequestHandler::alloc(),
                &data,
                &NSDictionary::new(),
            );
            let request = VNRecognizeTextRequest::new();
            request.setRecognitionLevel(VNRequestTextRecognitionLevel::Accurate);
            request.setUsesLanguageCorrection(true);
            request.setAutomaticallyDetectsLanguage(true);
            let as_request: Retained<VNRequest> =
                Retained::into_super(Retained::into_super(request.clone()));
            handler
                .performRequests_error(&NSArray::from_retained_slice(&[as_request]))
                .map_err(|e| CaptureError::Failed(e.localizedDescription().to_string()))?;
            let mut lines: Vec<(f64, f64, String)> = Vec::new();
            if let Some(results) = request.results() {
                for obs in results.iter() {
                    // SAFETY: plain getter on a live observation.
                    let b = unsafe { obs.boundingBox() };
                    if let Some(top) = obs.topCandidates(1).iter().next() {
                        // Vision's origin is bottom-left: top-to-bottom means descending maxY.
                        lines.push((
                            b.origin.y + b.size.height,
                            b.origin.x,
                            top.string().to_string(),
                        ));
                    }
                }
            }
            lines.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.total_cmp(&b.1)));
            Ok(lines
                .into_iter()
                .map(|l| l.2)
                .collect::<Vec<_>>()
                .join("\n"))
        })
    }
}

/// Runs Vision in a short-lived child (`notrino --ocr <png>`) so its ~20 MB of model memory never
/// stays resident in the app. 120 s timeout (first Vision run can take ~25 s); child killed on expiry.
#[derive(Default)]
pub struct SubprocessOcr {
    exe: Option<std::path::PathBuf>,
}

impl SubprocessOcr {
    /// Spawn `exe` instead of this app's binary (`app_paths().exe`; tests, whose binary is the harness).
    pub fn with_exe(exe: impl Into<std::path::PathBuf>) -> Self {
        Self { exe: Some(exe.into()) }
    }
}

/// At most one Vision helper at a time, process-wide.
static OCR_GATE: std::sync::Mutex<()> = std::sync::Mutex::new(());

impl TextRecognizer for SubprocessOcr {
    fn recognize_png(&self, png: &[u8]) -> Result<String, CaptureError> {
        use std::io::Write;
        // Random name, created with O_EXCL and mode 0600; removed when dropped.
        let mut f = tempfile::Builder::new()
            .prefix("notrino-ocr-")
            .suffix(".png")
            .tempfile()
            .map_err(|e| CaptureError::Environment(format!("ocr temp: {e}")))?;
        f.write_all(png).and_then(|_| f.flush()).map_err(|e| CaptureError::Environment(format!("ocr temp: {e}")))?;
        self.recognize_path(f.path())
    }

    fn recognize_path(&self, path: &std::path::Path) -> Result<String, CaptureError> {
        let _gate = OCR_GATE.lock().unwrap_or_else(|p| p.into_inner());
        run_ocr_child(self.exe.as_deref(), path)
    }
}

/// Runs the helper on `path`. One that doesn't start, times out, or can't be waited for couldn't run
/// (`CaptureError::Environment`); otherwise its exit says what it found (`helper_result`).
fn run_ocr_child(exe: Option<&std::path::Path>, path: &std::path::Path) -> Result<String, CaptureError> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    let fail = |m: String| CaptureError::Environment(m);
    let exe = match exe {
        Some(p) => p.to_path_buf(),
        None => super::app_paths().exe.clone(),
    };
    let mut child = Command::new(exe)
        .arg("--ocr")
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| fail(format!("ocr spawn: {e}")))?;
    // Drain pipes on threads so a large output can't block the child.
    let mut out = child.stdout.take().unwrap();
    let mut err = child.stderr.take().unwrap();
    let t_out = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = out.read_to_end(&mut b);
        b
    });
    let t_err = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = err.read_to_end(&mut b);
        b
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    let status = loop {
        match child.try_wait() {
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(fail(e.to_string()));
            }
            Ok(Some(s)) => break s,
            Ok(None) if std::time::Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(fail("ocr timeout".into()));
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(50)),
        }
    };
    let out = t_out.join().unwrap_or_default();
    let err = t_err.join().unwrap_or_default();
    helper_result(status, &out, &err)
}

/// What the helper's exit says, with its output `out` and `err`: the text on success; the recognizer's failure on the
/// image (`OCR_UNREADABLE_EXIT`); any other failed exit (another code, a signal, a crash) means it couldn't run.
fn helper_result(status: std::process::ExitStatus, out: &[u8], err: &[u8]) -> Result<String, CaptureError> {
    if status.success() {
        return Ok(String::from_utf8_lossy(out).into_owned());
    }
    let msg = String::from_utf8_lossy(err).trim().to_string();
    let msg = if msg.is_empty() { format!("ocr helper failed: {status}") } else { msg };
    if status.code() == Some(super::OCR_UNREADABLE_EXIT) {
        Err(CaptureError::Failed(msg))
    } else {
        Err(CaptureError::Environment(msg))
    }
}

pub fn app_context(pid: i32) -> Option<notrino_core::note::AppContext> {
    autoreleasepool(|_| {
        let app = NSRunningApplication::runningApplicationWithProcessIdentifier(pid);
        // Non-bundled processes (CLI tools, test binaries) have no localized name: fall back to the process name.
        let name = app
            .as_ref()
            .and_then(|a| a.localizedName())
            .map(|n| n.to_string())
            .filter(|n| !n.is_empty())
            .or_else(|| proc_name(pid))?;
        Some(notrino_core::note::AppContext {
            app: name,
            bundle: app
                .and_then(|a| a.bundleIdentifier())
                .map(|b| b.to_string())
                .filter(|b| !b.is_empty()),
            window: window_title(pid),
        })
    })
}

fn proc_name(pid: i32) -> Option<String> {
    let mut buf = [0u8; 256];
    // SAFETY: buffer pointer and length are valid; proc_name NUL-terminates within it.
    let n = unsafe { libc::proc_name(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    (n > 0).then(|| String::from_utf8_lossy(&buf[..n as usize]).into_owned())
}

/// Whether `pid` owns any on-screen window.
fn has_own_visible_window(pid: i32) -> bool {
    with_window_list(|arr| {
        arr.iter()
            .any(|d| dict_num(&d, "kCGWindowOwnerPID") == Some(i64::from(pid)))
    })
    // Unknown: assume yes, so we fail closed.
    .unwrap_or(true)
}

fn dict_num(d: &NSDictionary<NSString, AnyObject>, k: &str) -> Option<i64> {
    let v = d.objectForKey(&NSString::from_str(k))?;
    v.downcast_ref::<NSNumber>().map(|n| n.as_i64())
}

fn with_window_list<R>(
    f: impl FnOnce(&NSArray<NSDictionary<NSString, AnyObject>>) -> R,
) -> Option<R> {
    let list = CGWindowListCopyWindowInfo(
        CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements,
        0,
    )?;
    // SAFETY: CFArray of CFDictionary is toll-free bridged to NSArray<NSDictionary>.
    let arr: &NSArray<NSDictionary<NSString, AnyObject>> =
        unsafe { &*(&*list as *const _ as *const NSArray<NSDictionary<NSString, AnyObject>>) };
    Some(f(arr))
}

/// Title of the FIRST layer-0 on-screen window owned by `pid` (front-to-back order); empty means none.
/// Titles are only returned by the OS once Screen Recording is granted.
fn window_title(pid: i32) -> Option<String> {
    with_window_list(|arr| {
        let d = arr.iter().find(|d| {
            dict_num(d, "kCGWindowOwnerPID") == Some(i64::from(pid))
                && dict_num(d, "kCGWindowLayer") == Some(0)
        })?;
        d.objectForKey(&NSString::from_str("kCGWindowName"))
            .and_then(|v| v.downcast_ref::<NSString>().map(|s| s.to_string()))
            .filter(|t| !t.is_empty())
    })
    .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;
    use std::process::ExitStatus;

    #[test]
    fn only_the_unreadable_exit_fails_the_image() {
        let exit = |code: i32| ExitStatus::from_raw(code << 8);
        assert_eq!(helper_result(exit(0), b"text", b""), Ok("text".into()));
        assert_eq!(helper_result(exit(super::super::OCR_UNREADABLE_EXIT), b"", b"bad png\n"), Err(CaptureError::Failed("bad png".into())));
        assert!(matches!(helper_result(exit(1), b"", b""), Err(CaptureError::Environment(m)) if m.starts_with("ocr helper failed")));
        assert!(matches!(helper_result(exit(101), b"", b"panicked"), Err(CaptureError::Environment(_))), "a crash");
        assert!(matches!(helper_result(ExitStatus::from_raw(9), b"", b""), Err(CaptureError::Environment(_))), "a signal");
    }

    /// A helper that can't start, or ends without a result, couldn't run; one that says it can't read the image fails it.
    #[test]
    fn a_helper_that_cannot_run_is_an_environment_failure() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let png = d.path().join("shot.png");
        std::fs::write(&png, b"png").unwrap();
        let missing = SubprocessOcr::with_exe(d.path().join("no-such-helper")).recognize_path(&png);
        assert!(matches!(missing, Err(CaptureError::Environment(m)) if m.starts_with("ocr spawn")));
        let script = |name: &str, body: &str| {
            let p = d.path().join(name);
            std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            SubprocessOcr::with_exe(p).recognize_path(&png)
        };
        assert!(matches!(script("dies", "exit 1"), Err(CaptureError::Environment(_))));
        let code = super::super::OCR_UNREADABLE_EXIT;
        assert_eq!(script("unreadable", &format!("echo 'bad png' >&2; exit {code}")), Err(CaptureError::Failed("bad png".into())));
        assert_eq!(script("reads", "printf 'marigold'"), Ok("marigold".into()));
    }
}
