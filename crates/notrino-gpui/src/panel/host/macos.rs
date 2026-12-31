//! The Mac's panel host: restyles GPUI's hidden pop-up (already an NSPanel, GPUI's `GPUIPanel`) into the panel, and
//! carries out the shell host's calls on it (`PanelOps`). Ported from the Slint app's host, without its class swap
//! (GPUI's window is an NSPanel already) or its frame constraint (winit's transient Titled mask, which GPUI doesn't
//! have): a frame AppKit changes is logged, not patched over.
//!
//! Main thread, and outside any GPUI update: AppKit calls back into GPUI's window synchronously (a resize, a key
//! change), and GPUI updates the app there.
use std::cell::{Cell, RefCell};
use std::ptr::NonNull;

use notrino_app::placement::Rect;
use notrino_app::platform::{Backdrop, Focus, FocusRestore};
use notrino_app::window::{self, DockPolicy, Level};
use notrino_app::dlog;
use notrino_core::WindowBehavior;
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Sel};
use objc2::{sel, ClassType, MainThreadMarker};
use objc2_app_kit::{
    NSAppearance, NSAppearanceCustomization, NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSApplication,
    NSApplicationActivationPolicy, NSBezierPath, NSColor, NSImage, NSImageResizingMode, NSPanel, NSScreen, NSView,
    NSVisualEffectBlendingMode, NSVisualEffectMaterial, NSVisualEffectState, NSVisualEffectView, NSWindow,
    NSWindowAnimationBehavior, NSWindowCollectionBehavior, NSWindowOrderingMode, NSWindowStyleMask,
};
use objc2_foundation::{NSEdgeInsets, NSPoint, NSRect, NSSize};
use raw_window_handle::RawWindowHandle;

use crate::panel::ops::PanelOps;

/// `NSFloatingWindowLevel`: a floating panel's level.
const FLOATING: isize = 3;
/// The blur's mask has the card's corners.
const CARD_RADIUS: f64 = crate::panel::CARD_RADIUS as f64;

/// The panel's NSWindow, GPUI's view in it, what had the keyboard before a show and before a drag of files, and the
/// blur under the card.
pub struct PanelHost {
    win: Retained<NSWindow>,
    /// GPUI's view: the window's first responder, with the blur under it.
    view: Retained<NSView>,
    mtm: MainThreadMarker,
    focus: RefCell<Focus>,
    /// The app files were dragged from (`record_drag_front`): apart from the show's, which the hide gives back.
    drag_focus: RefCell<Focus>,
    /// The blur under the card, below full opacity (`set_backdrop`); none at 100.
    blur: RefCell<Option<Blur>>,
    /// The card's last rect from `set_card_rect` (top, height, width): a blur view made later starts on it.
    card: Cell<Option<(f64, f64, f64)>>,
}

/// The blur view and the appearance it wears.
struct Blur {
    view: Retained<NSVisualEffectView>,
    dark: bool,
}

/// GPUI's `PopUp` is a `GPUIPanel` with NonactivatingPanel and CanJoinAllSpaces | FullScreenAuxiliary, but Titled |
/// FullSizeContentView, at the pop-up level, with NSPanel's hidesOnDeactivate and the utility window's ordering
/// animation. This gives it the Slint panel's treatment: Borderless | NonactivatingPanel, `_setPreventsActivation:`
/// where the window answers it, never hidden on deactivation, on all Spaces and beside a full-screen app, AppKit's
/// default ordering animation, and the system shadow (the window is the card at rest). GPUI's own transparent
/// background stays.
fn make_panel(win: &NSWindow) {
    win.setStyleMask(NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel);
    // SAFETY: a private selector, sent only when the window answers it.
    unsafe {
        let o: &AnyObject = win;
        let ok: bool = objc2::msg_send![o, respondsToSelector: sel!(_setPreventsActivation:)];
        if ok {
            let _: () = objc2::msg_send![o, _setPreventsActivation: true];
        }
    }
    win.setHidesOnDeactivate(false);
    win.setCollectionBehavior(NSWindowCollectionBehavior::CanJoinAllSpaces | NSWindowCollectionBehavior::FullScreenAuxiliary);
    win.setAnimationBehavior(NSWindowAnimationBehavior::Default);
    win.setHasShadow(true);
}

/// The window behavior's level: a floating panel at the floating level, or a plain panel at the normal one.
fn apply_level(win: &NSWindow, b: WindowBehavior) {
    let floating = window::level(b) == Level::Floating;
    if let Some(panel) = win.downcast_ref::<NSPanel>() {
        panel.setFloatingPanel(floating);
    }
    win.setLevel(if floating { FLOATING } else { 0 });
}

/// `-[NSView hitTest:]` for the blur view: never a hit, so every click, drag and scroll on the card goes to GPUI's
/// view, as without the blur.
extern "C-unwind" fn no_hit(_this: &AnyObject, _sel: Sel, _point: NSPoint) -> *mut AnyObject {
    std::ptr::null_mut()
}

/// `NotrinoBlur`: an `NSVisualEffectView` that takes no input (`no_hit`). Registered once.
fn blur_class() -> &'static AnyClass {
    AnyClass::get(c"NotrinoBlur").unwrap_or_else(|| {
        let mut cb = ClassBuilder::new(c"NotrinoBlur", NSVisualEffectView::class()).expect("NotrinoBlur is registered once");
        // SAFETY: `hitTest:` takes an NSPoint and returns an NSView or nil; `no_hit` has that shape.
        unsafe { cb.add_method(sel!(hitTest:), no_hit as extern "C-unwind" fn(_, _, _) -> _) };
        cb.register()
    })
}

/// The blur's material: HUD, unless `NOTRINO_BLUR_MATERIAL` (read once) gives another's number, for hand checks.
fn blur_material() -> NSVisualEffectMaterial {
    static MATERIAL: std::sync::OnceLock<NSVisualEffectMaterial> = std::sync::OnceLock::new();
    *MATERIAL.get_or_init(|| match std::env::var("NOTRINO_BLUR_MATERIAL").ok().and_then(|v| v.trim().parse().ok()) {
        Some(n) => {
            dlog!("blur material {n} (NOTRINO_BLUR_MATERIAL)");
            NSVisualEffectMaterial(n)
        }
        None => NSVisualEffectMaterial::HUDWindow,
    })
}

/// The blur's mask: a rounded rectangle of `radius` with cap insets of `radius`, so it stretches to any size and keeps
/// its corners. (A behind-window blur ignores its layer's `cornerRadius`.)
fn rounded_mask(radius: f64) -> Retained<NSImage> {
    let side = 2.0 * radius + 1.0;
    let draw = block2::RcBlock::new(move |r: NSRect| -> Bool {
        NSColor::blackColor().setFill();
        NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(r, radius, radius).fill();
        Bool::YES
    });
    let mask = NSImage::imageWithSize_flipped_drawingHandler(NSSize::new(side, side), false, &draw);
    mask.setCapInsets(NSEdgeInsets { top: radius, left: radius, bottom: radius, right: radius });
    // NSImageResizingModeStretch is 0 only under the x86_64 ABI; on arm64 (`TARGET_ABI_USES_IOS_VALUES`) it is 1 and 0
    // is Tile (SDK `NSImage.h`). objc2-app-kit's constant follows one ABI, so it isn't used.
    mask.setResizingMode(NSImageResizingMode(if cfg!(target_arch = "x86_64") { 0 } else { 1 }));
    mask
}

/// Dark Aqua or Aqua on the blur only (the window keeps the system's, which is how GPUI tells a system flip).
fn wear(view: &NSVisualEffectView, dark: bool) {
    // SAFETY: AppKit's appearance-name constants are immutable `NSString`s, valid for the life of the process.
    let name = unsafe { if dark { NSAppearanceNameDarkAqua } else { NSAppearanceNameAqua } };
    view.setAppearance(NSAppearance::appearanceNamed(name).as_deref());
}

/// A new blur view: behind-window blending, always active (the panel's app is never the active one), the material,
/// the rounded mask, and `dark`'s appearance. Main thread only.
fn new_blur(dark: bool) -> Retained<NSVisualEffectView> {
    // SAFETY: `NotrinoBlur` is an NSVisualEffectView subclass; `alloc` gives an instance for `initWithFrame:`.
    let alloc: Allocated<NSVisualEffectView> = unsafe { objc2::msg_send![blur_class(), alloc] };
    let view = NSVisualEffectView::initWithFrame(alloc, NSRect::ZERO);
    view.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
    view.setState(NSVisualEffectState::Active);
    view.setMaterial(blur_material());
    view.setMaskImage(Some(&rounded_mask(CARD_RADIUS)));
    wear(&view, dark);
    view
}

/// The primary display's height (AppKit's y flips about it).
fn main_h(mtm: MainThreadMarker) -> f64 {
    NSScreen::screens(mtm).iter().next().map_or(0.0, |s| s.frame().size.height)
}

/// AppKit window origin (bottom-left, y up) for a top-left in placement units (y down from the primary display's top);
/// `win_h` is the window's height, `main_h` the primary display's.
fn to_appkit_origin(top_left: (f64, f64), win_h: f64, main_h: f64) -> (f64, f64) {
    (top_left.0, main_h - top_left.1 - win_h)
}

/// Placement top-left for an AppKit window origin.
fn from_appkit_origin(origin: (f64, f64), win_h: f64, main_h: f64) -> (f64, f64) {
    (origin.0, main_h - origin.1 - win_h)
}

/// The AppKit frame (bottom-left origin, y up) for a placement rect (y down from the primary display's top).
fn ns_rect(r: Rect, main_h: f64) -> NSRect {
    let (x, y) = to_appkit_origin((r.x as f64, r.y as f64), r.h as f64, main_h);
    NSRect::new(NSPoint::new(x, y), NSSize::new(r.w as f64, r.h as f64))
}

/// The placement rect (rounded) for an AppKit frame.
fn placement_rect(f: NSRect, main_h: f64) -> Rect {
    let (x, y) = from_appkit_origin((f.origin.x, f.origin.y), f.size.height, main_h);
    Rect { x: x.round() as i32, y: y.round() as i32, w: f.size.width.round() as i32, h: f.size.height.round() as i32 }
}

/// The blur view's frame `(x, y, w, h)` in its superview's coordinates for the card at `card_top` (y down from the
/// window's top) and `card_h` tall, `width` wide, in a superview `view_h` tall: the card's rect, held inside the view.
/// A flipped view counts y from its top, an unflipped one from its bottom.
fn blur_frame(card_top: f64, card_h: f64, width: f64, view_h: f64, flipped: bool) -> (f64, f64, f64, f64) {
    let view_h = view_h.max(0.0);
    let top = card_top.clamp(0.0, view_h);
    let bottom = (card_top + card_h.max(0.0)).clamp(top, view_h);
    let y = if flipped { top } else { view_h - bottom };
    (0.0, y, width.max(0.0), bottom - top)
}

impl PanelHost {
    /// Restyles GPUI's hidden pop-up into the panel (`make_panel`, the behavior's level), gives GPUI's view the
    /// keyboard again, and orders the window out. Once, outside any GPUI update, with the window's raw handle (GPUI's
    /// view: `HasWindowHandle` gives `RawWindowHandle::AppKit`).
    /// None, logged, when the handle isn't a live AppKit view in a window (the launch then runs without a panel).
    pub fn attach(handle: RawWindowHandle, b: WindowBehavior) -> Option<PanelHost> {
        let RawWindowHandle::AppKit(h) = handle else {
            log::error!("the panel's window isn't an AppKit window: no native panel");
            return None;
        };
        let Some(mtm) = MainThreadMarker::new() else {
            log::error!("the panel's host must attach on the main thread: no native panel");
            return None;
        };
        // SAFETY: GPUI's handle is its live view (an NSView subclass), kept by its window for the window's life.
        let Some(view) = (unsafe { Retained::retain(h.ns_view.as_ptr().cast::<NSView>()) }) else {
            log::error!("the panel's window has no view: no native panel");
            return None;
        };
        let Some(win) = view.window() else {
            log::error!("the panel's view is in no window: no native panel");
            return None;
        };
        make_panel(&win);
        apply_level(&win, b);
        // A style-mask change makes AppKit drop the first responder. Without GPUI's view there, key-downs still reach
        // GPUI (`performKeyEquivalent:`), but no text input context is active and typed text is lost.
        win.makeFirstResponder(Some(&view));
        win.orderOut(None);
        let (focus, drag_focus) = (RefCell::default(), RefCell::default());
        Some(PanelHost { win, view, mtm, focus, drag_focus, blur: RefCell::new(None), card: Cell::new(None) })
    }

    /// Calls `on_resign` when the panel stops being key or the app resigns active, and `on_key` when the panel becomes
    /// key. The panel never activates the app, so the window notification is the one that fires on a click-away; the
    /// app one covers ⌘Tab. Lives for the process; call once.
    pub fn observe_focus(&self, on_resign: impl Fn() + Clone + 'static, on_key: impl Fn() + 'static) {
        use objc2_app_kit::{NSApplicationDidResignActiveNotification, NSWindowDidBecomeKeyNotification, NSWindowDidResignKeyNotification};
        use objc2_foundation::{NSNotification, NSNotificationCenter};
        let nc = NSNotificationCenter::defaultCenter();
        let win: &AnyObject = &self.win;
        let r1 = on_resign.clone();
        let b_resign_key = block2::RcBlock::new(move |_n: NonNull<NSNotification>| r1());
        let b_resign_app = block2::RcBlock::new(move |_n: NonNull<NSNotification>| on_resign());
        let b_key = block2::RcBlock::new(move |_n: NonNull<NSNotification>| on_key());
        // SAFETY: the blocks run on the posting thread (queue None; AppKit posts these on the main thread); the tokens
        // and the blocks are leaked so the observers live for the process.
        unsafe {
            let t1 = nc.addObserverForName_object_queue_usingBlock(Some(NSWindowDidResignKeyNotification), Some(win), None, &b_resign_key);
            let t2 = nc.addObserverForName_object_queue_usingBlock(Some(NSApplicationDidResignActiveNotification), None, None, &b_resign_app);
            let t3 = nc.addObserverForName_object_queue_usingBlock(Some(NSWindowDidBecomeKeyNotification), Some(win), None, &b_key);
            std::mem::forget((t1, t2, t3, b_resign_key, b_resign_app, b_key));
        }
    }

    /// Has GPUI draw what has changed now, also while the window is hidden: nothing else draws a hidden window, whose
    /// layer keeps the picture it left with. The picture is presented with the current Core Animation transaction.
    fn draw_now(&self) {
        // SAFETY: plain message sends on the main thread. GPUI's view is its layer's delegate: `displayIfNeeded` calls its
        // `displayLayer:`, which draws and presents.
        unsafe {
            let layer: Option<Retained<AnyObject>> = objc2::msg_send![&*self.view, layer];
            let Some(layer) = layer else { return };
            let _: () = objc2::msg_send![&*layer, setNeedsDisplay];
            let _: () = objc2::msg_send![&*layer, displayIfNeeded];
        }
    }

    /// One `setFrame:display:` with `frame` (placement units). A frame AppKit changed is logged, not patched over;
    /// with `NOTRINO_DEBUG_WINDOW=1` every one is.
    fn set_frame(&self, what: &str, frame: Rect, display: bool) {
        self.win.setFrame_display(ns_rect(frame, main_h(self.mtm)), display);
        let applied = self.frame();
        if applied == frame {
            dlog!("{what} asked {frame:?}, applied {applied:?}");
        } else {
            log::warn!("panel: {what} asked for {frame:?}, AppKit applied {applied:?}");
        }
    }
}

impl PanelOps for PanelHost {
    /// One `setFrame:` while the window is still hidden, then to the front with the keyboard. The app is never
    /// activated (a non-activating panel in an Accessory app), so a plain `makeKeyAndOrderFront:` would order the
    /// window behind the active app's windows: it is brought to the front regardless, then made key.
    ///
    /// The new show is drawn first (`draw_now`) and handed to the system (`flush`, which waits for no frame): the window
    /// would come up with the last one's text for a frame.
    fn show_at(&self, frame: Rect) {
        self.set_frame("show_at", frame, false);
        // The blur too: the last show's card may have been taller.
        self.set_card_rect(0.0, frame.h as f64, frame.w as f64);
        self.draw_now();
        if let Some(transaction) = AnyClass::get(c"CATransaction") {
            // SAFETY: a class method that takes and returns nothing, on the main thread.
            unsafe {
                let _: () = objc2::msg_send![transaction, flush];
            }
        }
        self.win.setAlphaValue(1.0);
        self.win.orderFrontRegardless();
        self.win.makeKeyWindow();
    }

    /// In front and key again, exactly where it is.
    fn raise(&self) {
        self.win.orderFrontRegardless();
        self.win.makeKeyWindow();
    }

    fn hide(&self) {
        self.win.orderOut(None);
    }

    /// Placement units, y down from the primary display's top.
    fn frame(&self) -> Rect {
        placement_rect(self.win.frame(), main_h(self.mtm))
    }

    /// The whole frame in one `setFrame:display:`. GPUI's view resizes inside it (`setFrameSize:`: the Metal drawable
    /// and GPUI's viewport take the new size), and `display` has AppKit display the view's layer before the call
    /// returns: GPUI's `displayLayer:` draws the new size there and presents it with the Core Animation transaction
    /// that carries the frame. A frame that is the window's already displays nothing, so what has changed is drawn after.
    fn resize(&self, frame: Rect) {
        self.set_frame("resize", frame, true);
        self.draw_now();
    }

    fn resize_draws(&self) -> bool {
        true
    }

    /// One explicit Core Animation transaction: a flush inside it (AppKit's own, in a `setFrame:`) commits nothing before
    /// all of `f` is done.
    fn together(&self, f: &mut dyn FnMut()) {
        let Some(transaction) = AnyClass::get(c"CATransaction") else { return f() };
        // SAFETY: class methods that take and return nothing, on the main thread; one `commit` for the `begin`.
        unsafe {
            let _: () = objc2::msg_send![transaction, begin];
            f();
            let _: () = objc2::msg_send![transaction, commit];
        }
    }

    fn is_key(&self) -> bool {
        self.win.isKeyWindow()
    }

    fn set_behavior(&self, b: WindowBehavior) {
        apply_level(&self.win, b);
    }

    fn set_dock(&self, p: DockPolicy) {
        let policy = match p {
            DockPolicy::Regular => NSApplicationActivationPolicy::Regular,
            DockPolicy::Accessory => NSApplicationActivationPolicy::Accessory,
        };
        NSApplication::sharedApplication(self.mtm).setActivationPolicy(policy);
    }

    fn record_front(&self) {
        self.focus.borrow_mut().record();
    }

    fn restore_front(&self) -> bool {
        self.focus.borrow_mut().restore()
    }

    fn recorded_pid(&self) -> Option<i32> {
        self.focus.borrow().recorded_pid()
    }

    fn record_drag_front(&self) {
        self.drag_focus.borrow_mut().record();
    }

    /// The restore deactivates this app first: only when an app was remembered, or this one, in front at the drag,
    /// would be left inactive.
    fn restore_drag_front(&self) {
        let mut drag = self.drag_focus.borrow_mut();
        if drag.recorded_pid().is_some() {
            drag.restore();
        }
    }

    /// Puts `b` behind the card. `Blur` makes the blur view once, beside GPUI's view and below it (GPUI's layer draws
    /// the card over it), framed on the card's last rect; later, a change of `dark` changes its appearance. `None`
    /// removes and releases it, so at 100 none exists.
    fn set_backdrop(&self, b: Backdrop) {
        let Backdrop::Blur { dark } = b else {
            if let Some(old) = self.blur.borrow_mut().take() {
                old.view.removeFromSuperview();
                dlog!("blur off");
            }
            return;
        };
        if let Some(on) = self.blur.borrow_mut().as_mut() {
            if on.dark != dark {
                wear(&on.view, dark);
                on.dark = dark;
                dlog!("blur {}", if dark { "dark" } else { "light" });
            }
            return;
        }
        // SAFETY: main thread; GPUI's view is live, and so is the view that holds it (its window's content view).
        let Some(parent) = (unsafe { self.view.superview() }) else {
            log::warn!("GPUI's view has no superview: no blur behind the card, the tint alone");
            return;
        };
        let view = new_blur(dark);
        parent.addSubview_positioned_relativeTo(&view, NSWindowOrderingMode::Below, Some(&self.view));
        dlog!("blur on: {:?} under GPUI's view, material {:?}, {}", view.class(), blur_material(), if dark { "dark" } else { "light" });
        *self.blur.borrow_mut() = Some(Blur { view, dark });
        if let Some((top, h, w)) = self.card.get() {
            self.set_card_rect(top, h, w);
        }
    }

    /// Frames the blur view on the card: `card_top` (down from the window's top) and `card_h`, `width` wide, in
    /// logical points. Does nothing to a blur view that doesn't exist; the rect is kept for one made later.
    fn set_card_rect(&self, card_top: f64, card_h: f64, width: f64) {
        self.card.set(Some((card_top, card_h, width)));
        let blur = self.blur.borrow();
        let Some(b) = blur.as_ref() else { return };
        // SAFETY: as in `set_backdrop`.
        let Some(parent) = (unsafe { self.view.superview() }) else { return };
        let (bounds, flipped) = (parent.bounds(), parent.isFlipped());
        let (x, y, w, h) = blur_frame(card_top, card_h, width, bounds.size.height, flipped);
        let r = NSRect::new(NSPoint::new(bounds.origin.x + x, bounds.origin.y + y), NSSize::new(w, h));
        b.view.setFrame(r);
        dlog!("blur frame {r:?}: card top {card_top} h {card_h} w {width}, view h {} flipped {flipped}", bounds.size.height);
    }

    /// AppKit keeps the shape it took at the last frame change; the content may have changed since.
    fn update_shadow(&self) {
        self.win.invalidateShadow();
    }

    /// The view's input context drops its marked text (`discardMarkedText`): the input method forgets the composition.
    fn discard_composition(&self) {
        // SAFETY: on the main thread. `inputContext` is NSView's (nil for a view that takes no text), and
        // `discardMarkedText` NSTextInputContext's.
        unsafe {
            let cx: Option<Retained<AnyObject>> = objc2::msg_send![&*self.view, inputContext];
            if let Some(cx) = cx {
                let _: () = objc2::msg_send![&*cx, discardMarkedText];
            }
        }
    }

    /// GPUI's view commits the composition at every press already.
    fn complete_composition(&self) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use notrino_app::placement::Rect;

    #[test]
    fn attach_to_a_handle_of_the_wrong_kind_is_none() {
        use raw_window_handle::Win32WindowHandle;
        let h = Win32WindowHandle::new(std::num::NonZeroIsize::new(1).unwrap());
        assert!(PanelHost::attach(RawWindowHandle::Win32(h), notrino_core::WindowBehavior::default()).is_none());
    }

    #[test]
    fn blur_frame_in_a_flipped_view_is_the_card_rect() {
        assert_eq!(blur_frame(40.0, 300.0, 420.0, 400.0, true), (0.0, 40.0, 420.0, 300.0));
    }

    #[test]
    fn blur_frame_in_an_unflipped_view_counts_from_the_bottom() {
        // 400 - 40 - 300: the card's bottom edge is 60 above the view's.
        assert_eq!(blur_frame(40.0, 300.0, 420.0, 400.0, false), (0.0, 60.0, 420.0, 300.0));
    }

    #[test]
    fn blur_frame_never_exceeds_the_view() {
        for flipped in [true, false] {
            assert_eq!(blur_frame(-20.0, 500.0, 420.0, 400.0, flipped), (0.0, 0.0, 420.0, 400.0), "taller, from above (flipped {flipped})");
            assert_eq!(blur_frame(0.0, 900.0, 420.0, 400.0, flipped), (0.0, 0.0, 420.0, 400.0), "taller (flipped {flipped})");
        }
        // Above the top: cut at the view's top edge.
        assert_eq!(blur_frame(-50.0, 300.0, 420.0, 400.0, true), (0.0, 0.0, 420.0, 250.0));
        assert_eq!(blur_frame(-50.0, 300.0, 420.0, 400.0, false), (0.0, 150.0, 420.0, 250.0));
        // Past the bottom: cut at the view's bottom edge.
        assert_eq!(blur_frame(350.0, 100.0, 420.0, 400.0, true), (0.0, 350.0, 420.0, 50.0));
        assert_eq!(blur_frame(350.0, 100.0, 420.0, 400.0, false), (0.0, 0.0, 420.0, 50.0));
        // Wholly outside: nothing, never a negative size.
        for (top, flipped) in [(-200.0, true), (-200.0, false), (500.0, true), (500.0, false)] {
            let (_, y, w, h) = blur_frame(top, 100.0, 420.0, 400.0, flipped);
            assert_eq!(h, 0.0, "top {top} (flipped {flipped})");
            assert!((0.0..=400.0).contains(&y) && w >= 0.0, "top {top} (flipped {flipped}): y {y}");
        }
        assert_eq!(blur_frame(40.0, -10.0, -5.0, 400.0, true), (0.0, 40.0, 0.0, 0.0), "a negative size is empty");
    }

    #[test]
    fn appkit_origin_flips_y_around_the_primary_display() {
        // Primary 1080 high, window 640 high, top-left at y 300: its bottom is at 940 from the top = 140 from the bottom.
        assert_eq!(to_appkit_origin((100.0, 300.0), 640.0, 1080.0), (100.0, 140.0));
        assert_eq!(from_appkit_origin((100.0, 140.0), 640.0, 1080.0), (100.0, 300.0));
        // Above the primary display (a screen stacked over it): negative top-left, origin above main_h - win_h.
        assert_eq!(to_appkit_origin((0.0, -700.0), 640.0, 1080.0), (0.0, 1140.0));
        // Round trip, and through the rect helpers.
        let p = (-33.5, 71.25);
        assert_eq!(from_appkit_origin(to_appkit_origin(p, 640.0, 900.0), 640.0, 900.0), p);
        let r = Rect { x: -40, y: 33, w: 640, h: 228 };
        assert_eq!(placement_rect(ns_rect(r, 982.0), 982.0), r);
    }
}
