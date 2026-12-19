//! macOS app-level calls: activation, the app's observers (terminate, wake and mount, reopen, open URL), whether the
//! app is active, the click count, the displays and the cursor, and focus hand-back (`Focus`). Main thread only.
use std::ptr::NonNull;
use std::rc::Rc;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol};
use objc2::{sel, AnyThread, DefinedClass, MainThreadMarker};
use objc2_app_kit::{NSApplication, NSApplicationActivationOptions, NSEvent, NSRunningApplication, NSScreen, NSWorkspace};
use objc2_foundation::{NSAppleEventManager, NSString, NSUserDefaults};

use super::FocusRestore;
use crate::placement::{Display, Rect};

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn CGDisplayCreateUUIDFromDisplayID(id: u32) -> *mut objc2_core_foundation::CFUUID;
}

/// Makes the app active, ahead of the app in front. Main thread only (a no-op elsewhere).
///
/// Not the cooperative `activate`: a launched Nōtrino choosing an item from its menu bar menu was refused by it, so
/// Settings or Browse opened behind the app in front and only came forward on the second try (whose raise goes through
/// winit's `focus_window`, which forces it). A copy started from Terminal was let through, Terminal being in front.
pub fn activate_app() {
    if let Some(mtm) = MainThreadMarker::new() {
        #[allow(deprecated)]
        NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
    }
}

/// Calls `f` when the app is about to terminate: the menu bar's Quit (⌘Q), the Dock's Quit, a logout. `terminate:`
/// exits the process once the notification is delivered, never returning to the event loop, so `f` must finish its
/// work before it returns. Lives for the process; call once.
pub fn observe_terminate(f: impl Fn() + 'static) {
    use objc2_app_kit::NSApplicationWillTerminateNotification;
    use objc2_foundation::NSNotificationCenter;
    let blk = block2::RcBlock::new(move |_n: NonNull<objc2_foundation::NSNotification>| f());
    // SAFETY: the block runs on the posting thread (queue None; AppKit posts this on the main thread); the token and
    // the block are leaked so the observer lives for the process.
    unsafe {
        let t = NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(Some(NSApplicationWillTerminateNotification), None, None, &blk);
        std::mem::forget((t, blk));
    }
}

/// Calls `f` each time the Mac wakes from sleep or a volume is mounted (`NSWorkspaceDidWakeNotification`,
/// `NSWorkspaceDidMountNotification`, which AppKit posts on the main thread). Lives for the process; call once.
pub fn observe_wake_and_mount(f: impl Fn() + 'static) {
    use objc2_app_kit::{NSWorkspaceDidMountNotification, NSWorkspaceDidWakeNotification};
    let f = Rc::new(f);
    let center = NSWorkspace::sharedWorkspace().notificationCenter();
    // SAFETY: AppKit's notification name constants, read once.
    let names = unsafe { [NSWorkspaceDidWakeNotification, NSWorkspaceDidMountNotification] };
    for name in names {
        let f = f.clone();
        let blk = block2::RcBlock::new(move |_n: NonNull<objc2_foundation::NSNotification>| f());
        // SAFETY: the block runs on the posting thread (queue None); the token and the block are leaked so the
        // observer lives for the process.
        unsafe {
            let t = center.addObserverForName_object_queue_usingBlock(Some(name), None, None, &blk);
            std::mem::forget((t, blk));
        }
    }
}

/// `kCoreEventClass` and `kAEReopenApplication`: the Apple event a running app gets when it is opened again.
const CORE_EVENT_CLASS: u32 = u32::from_be_bytes(*b"aevt");
const REOPEN_APPLICATION: u32 = u32::from_be_bytes(*b"rapp");
/// The Get URL event's class and id (both `'GURL'`), and the keyword of its direct object (`'----'`).
const GET_URL: u32 = u32::from_be_bytes(*b"GURL");
const DIRECT_OBJECT: u32 = u32::from_be_bytes(*b"----");

objc2::define_class!(
    /// The reopen Apple event's handler object: its one method runs the closure it holds.
    // SAFETY: NSObject has no subclassing requirements, and `ReopenTarget` does not implement `Drop`.
    #[unsafe(super(NSObject))]
    #[name = "NotrinoReopenTarget"]
    #[ivars = Box<dyn Fn()>]
    struct ReopenTarget;

    impl ReopenTarget {
        /// Called by `NSAppleEventManager` with the event and its reply, both unused. Each is an `Option`, so a nil
        /// from the manager is safe.
        #[unsafe(method(handleReopen:withReply:))]
        fn handle_reopen(&self, _event: Option<&AnyObject>, _reply: Option<&AnyObject>) {
            (self.ivars())();
        }
    }

    unsafe impl NSObjectProtocol for ReopenTarget {}
);

/// A reopen handler object that runs `f`.
fn reopen_target(f: Box<dyn Fn()>) -> Retained<ReopenTarget> {
    let this = ReopenTarget::alloc().set_ivars(f);
    // SAFETY: NSObject's `init` on a freshly allocated object whose ivars are set.
    unsafe { objc2::msg_send![super(this), init] }
}

/// Calls `f` each time the running app is opened again (Finder, Spotlight, `open`, a Dock click): a handler for the
/// reopen Apple event on `NSAppleEventManager`, which replaces AppKit's own for that event. winit's application delegate
/// is left alone: it has no `applicationShouldHandleReopen:hasVisibleWindows:`, and winit panics on a delegate that is
/// not its own. Main thread only (a no-op elsewhere). Lives for the process; call once, after AppKit has finished
/// launching (it installs its own handler then, and the later one wins).
pub fn observe_reopen(f: impl Fn() + 'static) {
    if MainThreadMarker::new().is_none() {
        return;
    }
    let target = reopen_target(Box::new(f));
    let manager = NSAppleEventManager::sharedAppleEventManager();
    // SAFETY: `handleReopen:withReply:` takes two objects (the event and the reply) and returns nothing, the shape the
    // manager calls a handler with; the event class and id are `AEEventClass` and `AEEventID` (both `u32`).
    unsafe {
        let _: () = objc2::msg_send![
            &*manager,
            setEventHandler: &*target,
            andSelector: sel!(handleReopen:withReply:),
            forEventClass: CORE_EVENT_CLASS,
            andEventID: REOPEN_APPLICATION
        ];
    }
    // The manager does not retain its handler: the target lives for the process.
    std::mem::forget(target);
}

objc2::define_class!(
    /// The Get URL Apple event's handler object: its one method hands the event's URL to the closure it holds.
    // SAFETY: NSObject has no subclassing requirements, and `OpenUrlTarget` does not implement `Drop`.
    #[unsafe(super(NSObject))]
    #[name = "NotrinoOpenUrlTarget"]
    #[ivars = Box<dyn Fn(String)>]
    struct OpenUrlTarget;

    impl OpenUrlTarget {
        /// Called by `NSAppleEventManager` with the event and its reply (unused). A missing or empty URL is ignored.
        #[unsafe(method(handleGetURL:withReply:))]
        fn handle_get_url(&self, event: Option<&AnyObject>, _reply: Option<&AnyObject>) {
            let Some(event) = event else { return };
            // SAFETY: `event` is an NSAppleEventDescriptor: `paramDescriptorForKeyword:` takes a four-char code
            // (`u32`) and returns a descriptor or nil; `stringValue` returns an NSString or nil.
            let url = unsafe {
                let desc: Option<Retained<AnyObject>> = objc2::msg_send![event, paramDescriptorForKeyword: DIRECT_OBJECT];
                let Some(desc) = desc else { return };
                let s: Option<Retained<objc2_foundation::NSString>> = objc2::msg_send![&*desc, stringValue];
                s.map(|s| s.to_string())
            };
            if let Some(url) = url.filter(|u| !u.is_empty()) {
                (self.ivars())(url);
            }
        }
    }

    unsafe impl NSObjectProtocol for OpenUrlTarget {}
);

/// Calls `f` with each URL the system opens the app with (the Get URL Apple event, which `CFBundleURLTypes` in the
/// Info.plist routes here). Main thread only (a no-op elsewhere). Lives for the process; call once, after AppKit has
/// finished launching.
pub fn observe_open_url(f: impl Fn(String) + 'static) {
    if MainThreadMarker::new().is_none() {
        return;
    }
    let this = OpenUrlTarget::alloc().set_ivars(Box::new(f) as Box<dyn Fn(String)>);
    // SAFETY: NSObject's `init` on a freshly allocated object whose ivars are set.
    let target: Retained<OpenUrlTarget> = unsafe { objc2::msg_send![super(this), init] };
    let manager = NSAppleEventManager::sharedAppleEventManager();
    // SAFETY: as `observe_reopen`: a two-object handler, with `u32` event class and id.
    unsafe {
        let _: () = objc2::msg_send![
            &*manager,
            setEventHandler: &*target,
            andSelector: sel!(handleGetURL:withReply:),
            forEventClass: GET_URL,
            andEventID: GET_URL
        ];
    }
    // The manager does not retain its handler: the target lives for the process.
    std::mem::forget(target);
}

/// `NSApp.isActive` (false off the main thread).
pub fn app_active() -> bool {
    MainThreadMarker::new().is_some_and(|mtm| NSApplication::sharedApplication(mtm).isActive())
}

/// Click count of the mouse event being handled (2 on a double click, by the system's own timing).
pub fn click_count() -> i64 {
    MainThreadMarker::new().and_then(|m| NSApplication::sharedApplication(m).currentEvent()).map_or(0, |e| e.clickCount() as i64)
}

/// Stable per-display key: the CG display UUID (distinguishes identical monitors; survives replug/reboot).
fn display_uuid(screen: &NSScreen) -> Option<String> {
    use objc2_core_foundation::{CFRetained, CFUUID};
    use objc2_foundation::{ns_string, NSNumber};
    let desc = screen.deviceDescription();
    let id = desc.objectForKey(ns_string!("NSScreenNumber"))?.downcast_ref::<NSNumber>()?.unsignedIntValue();
    // SAFETY: Create-rule CFUUIDRef (or null); ownership moves into CFRetained.
    let uuid: CFRetained<CFUUID> = unsafe { CFRetained::from_raw(NonNull::new(CGDisplayCreateUUIDFromDisplayID(id))?) };
    Some(CFUUID::new_string(None, Some(&uuid))?.to_string())
}

/// Connected displays in logical points, y down from the primary display's top. Main thread only.
pub fn displays() -> Vec<Display> {
    let Some(mtm) = MainThreadMarker::new() else { return Vec::new() };
    let screens = NSScreen::screens(mtm);
    let Some(main_h) = screens.iter().next().map(|s| s.frame().size.height) else { return Vec::new() };
    let rect = |f: objc2_core_foundation::CGRect| Rect {
        x: f.origin.x.round() as i32,
        y: (main_h - (f.origin.y + f.size.height)).round() as i32,
        w: f.size.width.round() as i32,
        h: f.size.height.round() as i32,
    };
    screens
        .iter()
        .map(|s| Display {
            id: display_uuid(&s).unwrap_or_else(|| s.localizedName().to_string()),
            full: rect(s.frame()),
            work: rect(s.visibleFrame()),
            scale: s.backingScaleFactor(),
        })
        .collect()
}

/// Mouse position in the same space as [`displays`].
pub fn cursor() -> Option<(f64, f64)> {
    let mtm = MainThreadMarker::new()?;
    let main_h = NSScreen::screens(mtm).iter().next()?.frame().size.height;
    let p = NSEvent::mouseLocation();
    Some((p.x, main_h - p.y))
}

#[derive(Default)]
pub struct Focus {
    prev: Option<Retained<NSRunningApplication>>,
}

impl Focus {
    pub fn record_frontmost(&mut self) {
        let front = NSWorkspace::sharedWorkspace().frontmostApplication();
        self.prev = front.filter(|a| a.processIdentifier() as u32 != std::process::id());
    }
}

impl Focus {
    /// Pid of the recorded app, if any.
    pub fn recorded_pid(&self) -> Option<i32> {
        self.prev.as_ref().map(|a| a.processIdentifier())
    }
}

impl FocusRestore for Focus {
    fn record(&mut self) {
        self.record_frontmost();
    }

    /// Hands focus back on hide: always deactivate ourselves, then activate the recorded app if it is
    /// still running. The record is consumed here, since this is called once per hide. Returns whether an
    /// activation was attempted.
    fn restore(&mut self) -> bool {
        let prev = self.prev.take();
        let Some(mtm) = MainThreadMarker::new() else { return false };
        NSApplication::sharedApplication(mtm).deactivate();
        match prev.filter(|p| !p.isTerminated()) {
            Some(p) => {
                p.activateWithOptions(NSApplicationActivationOptions::empty());
                true
            }
            None => false,
        }
    }
}

/// The caret's whole visible-hidden cycle by Slint's rule on macOS: none when Accessibility asks for a non-blinking
/// caret, else `NSTextInsertionPointBlinkPeriod` from the user defaults, else 1000 ms.
pub fn caret_blink_cycle() -> std::time::Duration {
    use std::time::Duration;
    extern "C" {
        fn dlopen(path: *const std::ffi::c_char, mode: std::ffi::c_int) -> *mut std::ffi::c_void;
        fn dlsym(handle: *mut std::ffi::c_void, symbol: *const std::ffi::c_char) -> *mut std::ffi::c_void;
    }
    let prefers_steady = unsafe {
        let fw = dlopen(c"/System/Library/Frameworks/Accessibility.framework/Accessibility".as_ptr(), 1);
        let sym = if fw.is_null() { std::ptr::null_mut() } else { dlsym(fw, c"AXPrefersNonBlinkingTextInsertionIndicator".as_ptr()) };
        !sym.is_null() && std::mem::transmute::<*mut std::ffi::c_void, unsafe extern "C" fn() -> objc2::runtime::Bool>(sym)().as_bool()
    };
    if prefers_steady {
        return Duration::ZERO;
    }
    let period = NSUserDefaults::standardUserDefaults().integerForKey(&NSString::from_str("NSTextInsertionPointBlinkPeriod"));
    match period {
        p if p < 0 => Duration::ZERO,
        0 => Duration::from_millis(1000),
        p => Duration::from_millis(p as u64),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn the_terminate_observer_runs_on_will_terminate() {
        use objc2_app_kit::NSApplicationWillTerminateNotification;
        use objc2_foundation::NSNotificationCenter;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        let n = Arc::new(AtomicUsize::new(0));
        let n2 = n.clone();
        observe_terminate(move || {
            n2.fetch_add(1, Ordering::SeqCst);
        });
        // SAFETY: a notification with no object; observers with no queue run on this thread before the post returns.
        unsafe { NSNotificationCenter::defaultCenter().postNotificationName_object(NSApplicationWillTerminateNotification, None) };
        assert_eq!(n.load(Ordering::SeqCst), 1, "ran before the post returned (AppKit exits right after)");
    }

    #[test]
    fn the_wake_and_mount_observer_runs_on_each() {
        use objc2_app_kit::{NSWorkspaceDidMountNotification, NSWorkspaceDidWakeNotification, NSWorkspaceWillSleepNotification};
        let n = Rc::new(Cell::new(0));
        let n2 = n.clone();
        observe_wake_and_mount(move || n2.set(n2.get() + 1));
        let center = NSWorkspace::sharedWorkspace().notificationCenter();
        // SAFETY: notifications with no object; observers with no queue run on this thread before the post returns.
        unsafe {
            center.postNotificationName_object(NSWorkspaceDidWakeNotification, None);
            center.postNotificationName_object(NSWorkspaceDidMountNotification, None);
            center.postNotificationName_object(NSWorkspaceWillSleepNotification, None);
        }
        assert_eq!(n.get(), 2, "a wake and a mount, not a sleep");
    }

    #[test]
    fn a_reopen_event_runs_the_handler() {
        let n = Rc::new(Cell::new(0));
        let n2 = n.clone();
        let t = reopen_target(Box::new(move || n2.set(n2.get() + 1)));
        assert!(t.respondsToSelector(sel!(handleReopen:withReply:)));
        let any = NSObject::new();
        // SAFETY: the method takes two objects and returns nothing; the handler reads neither.
        let _: () = unsafe { objc2::msg_send![&*t, handleReopen: &*any, withReply: &*any] };
        assert_eq!(n.get(), 1);
        // SAFETY: as above, with nil for both (each argument is an `Option`).
        let _: () = unsafe { objc2::msg_send![&*t, handleReopen: None::<&AnyObject>, withReply: None::<&AnyObject>] };
        assert_eq!(n.get(), 2, "a nil event and reply are fine");
        assert_eq!((CORE_EVENT_CLASS, REOPEN_APPLICATION), (0x6165_7674, 0x7261_7070));
        assert_eq!((GET_URL, DIRECT_OBJECT), (0x4755_524C, 0x2D2D_2D2D));
    }
}
