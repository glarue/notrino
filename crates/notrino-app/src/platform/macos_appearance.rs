//! The system's dark or light appearance (macOS).
use objc2::MainThreadMarker;
use objc2_app_kit::{NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSApplication, NSWorkspace};
use objc2_foundation::NSArray;

/// True when the app's effective appearance is Dark Aqua. Dark off the main thread or without a match.
pub fn system_dark() -> bool {
    let Some(mtm) = MainThreadMarker::new() else { return true };
    // SAFETY: AppKit's appearance-name constants are immutable `NSString`s, valid for the life of the process.
    let (dark, aqua) = unsafe { (NSAppearanceNameDarkAqua, NSAppearanceNameAqua) };
    let names = NSArray::from_slice(&[dark, aqua]);
    NSApplication::sharedApplication(mtm)
        .effectiveAppearance()
        .bestMatchFromAppearancesWithNames(&names)
        .is_none_or(|m| m.isEqualToString(dark))
}

/// True when Accessibility's Reduce transparency is on. `NSWorkspace` is read from any thread.
pub fn reduce_transparency() -> bool {
    NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceTransparency()
}
