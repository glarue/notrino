//! Non-macOS stubs: capture and OCR are unsupported, app context is unknown, and syncing's files have no Trash call
//! or iCloud.
// ---- Capture / OCR / app context: not implemented on Windows yet ----
use super::{CaptureError, Permission, ScreenCapture, TextRecognizer};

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

// ---- Syncing's files: no Trash call or iCloud here ----

/// Deletes the file or folder at `path` (`super::delete_item`): there is no Trash call here.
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
