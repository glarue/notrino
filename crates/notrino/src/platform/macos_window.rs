//! macOS panel host: restyles Slint's NSWindow into a non-activating, borderless, transparent panel with the system
//! shadow, sized to the card (`FrameCtl` drives it through `WindowOps`); focus hand-back. The picture viewer's host
//! (`ViewerHost`) gets the same non-activating treatment (`make_nonactivating`). Main thread only.
//! Techniques (make_panel, hide_panel, `perform_on_main`) come from an earlier window spike.
use std::cell::{Cell, RefCell};
use std::ffi::{c_void, CStr};
use std::ptr::NonNull;
use std::rc::Rc;

use notrino_core::WindowBehavior;
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject, Bool, ClassBuilder, NSObject, NSObjectProtocol, Sel};
use objc2::{sel, AnyThread, ClassType, DefinedClass, MainThreadMarker};
use objc2_app_kit::{
    NSAppearance, NSAppearanceCustomization, NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSApplication, NSApplicationActivationOptions,
    NSApplicationActivationPolicy, NSBezierPath, NSColor, NSEvent, NSEventType, NSImage, NSImageResizingMode, NSRunningApplication, NSScreen, NSView,
    NSVisualEffectBlendingMode, NSVisualEffectMaterial, NSVisualEffectState, NSVisualEffectView, NSWindow, NSWindowCollectionBehavior, NSWindowOrderingMode,
    NSWindowStyleMask, NSWorkspace,
};
use objc2_foundation::{NSAppleEventManager, NSEdgeInsets, NSPoint, NSRect, NSSize};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::ComponentHandle;

use super::{Backdrop, FocusRestore};
use crate::panel::frame_ctl::WindowOps;
use crate::placement::{self, Display, Rect};
use crate::window::{self, DockPolicy, Level};
use crate::PanelWindow;

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn CGDisplayCreateUUIDFromDisplayID(id: u32) -> *mut objc2_core_foundation::CFUUID;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRunLoopGetMain() -> *mut c_void;
    fn CFRunLoopPerformBlock(rl: *mut c_void, mode: *const c_void, block: &block2::Block<dyn Fn()>);
    fn CFRunLoopWakeUp(rl: *mut c_void);
    static kCFRunLoopCommonModes: *const c_void;
}

/// Runs `f` on the main run loop, outside whatever (winit) callout is running now. A `setFrame:` there makes winit
/// dispatch `Resized` synchronously, so Slint has the new size when `setFrame:` returns (S0).
fn perform_on_main(f: impl FnOnce() + 'static) {
    let cell = Cell::new(Some(f));
    let blk = block2::RcBlock::new(move || {
        if let Some(f) = cell.take() {
            f();
        }
    });
    // SAFETY: CF copies the block; the main run loop and the mode constant live for the process.
    unsafe {
        let rl = CFRunLoopGetMain();
        CFRunLoopPerformBlock(rl, kCFRunLoopCommonModes, &blk);
        CFRunLoopWakeUp(rl);
    }
}

extern "C-unwind" fn yes(_this: &AnyObject, _sel: Sel) -> Bool {
    Bool::YES
}
extern "C-unwind" fn no(_this: &AnyObject, _sel: Sel) -> Bool {
    Bool::NO
}

thread_local! {
    /// The frame our own `setFrame:` last asked for (a `WindowOps::resize` block, `show_at`), AppKit coordinates.
    static REQUESTED: Cell<Option<NSRect>> = const { Cell::new(None) };
}

/// Our own `setFrame:`: remembered first, so `constrained` keeps it whenever AppKit re-constrains it.
fn set_own_frame(win: &NSWindow, r: NSRect) {
    REQUESTED.with(|q| q.set(Some(r)));
    win.setFrame_display(r, false);
}

fn frame_of(r: NSRect) -> window::Frame {
    window::Frame { x: r.origin.x, y: r.origin.y, w: r.size.width, h: r.size.height }
}

/// `-[NSWindow constrainFrameRect:toScreen:]`. The sizer already keeps every frame we ask for inside the work area, but
/// AppKit can still move it: on each `Resized` (inside our `setFrame:`, or later when winit queued it) Slint's
/// `window_state_event` calls winit's `is_zoomed`, which gives the borderless window the Titled|Resizable mask for a
/// moment. AppKit then constrains a frame 32 pt taller (the title bar) against the menu bar, and the window ends 32 pt
/// low at the work area's top (seen on a notched display: asked y 33, got 65). `window::keep_frame` recognizes our
/// frame and that transient; anything else (a drag, a display change) gets AppKit's normal constraint.
extern "C-unwind" fn constrained(this: &AnyObject, _sel: Sel, rect: NSRect, screen: *mut AnyObject) -> NSRect {
    // SAFETY: `this` is a NotrinoPanel, an NSWindow subclass.
    let current = unsafe { &*(this as *const AnyObject as *const NSWindow) }.frame();
    if window::keep_frame(frame_of(rect), frame_of(current), REQUESTED.with(|q| q.get()).map(frame_of)) {
        return rect;
    }
    // SAFETY: NSPanel implements `constrainFrameRect:toScreen:`; `this` is a NotrinoPanel (an NSPanel subclass).
    unsafe { objc2::msg_send![super(this, objc2_app_kit::NSPanel::class()), constrainFrameRect: rect, toScreen: screen] }
}

/// `NSFloatingWindowLevel`: a floating panel's level.
const FLOATING: isize = 3;
/// The viewer's level: above a floating panel.
const VIEWER_LEVEL: isize = FLOATING + 1;

/// The NSPanel subclass `name`, registered once: key but never main, and with the panel's frame constraint
/// (`constrained`) when `constrain`.
fn key_panel_class(name: &CStr, constrain: bool) -> &'static AnyClass {
    AnyClass::get(name).unwrap_or_else(|| {
        let mut cb = ClassBuilder::new(name, objc2_app_kit::NSPanel::class()).expect("each panel class is registered once");
        // SAFETY: the two BOOL getters take no arguments, as `yes` and `no`; `constrainFrameRect:toScreen:` takes an
        // NSRect and an NSScreen (or nil) and returns an NSRect, as `constrained`.
        unsafe {
            cb.add_method(sel!(canBecomeKeyWindow), yes as extern "C-unwind" fn(_, _) -> _);
            cb.add_method(sel!(canBecomeMainWindow), no as extern "C-unwind" fn(_, _) -> _);
            if constrain {
                cb.add_method(sel!(constrainFrameRect:toScreen:), constrained as extern "C-unwind" fn(_, _, _, _) -> _);
            }
        }
        cb.register()
    })
}

/// `NotrinoPanel`, registered once: key but never main, with the panel's `constrainFrameRect:toScreen:`.
fn panel_class() -> &'static AnyClass {
    key_panel_class(c"NotrinoPanel", true)
}

/// `NotrinoViewer`, registered once: key but never main, with AppKit's own frame constraint.
fn viewer_class() -> &'static AnyClass {
    key_panel_class(c"NotrinoViewer", false)
}

/// The treatment the panel and the viewer share: the class swap, Borderless | NonactivatingPanel,
/// `_setPreventsActivation:` where the window answers it, `hidesOnDeactivate` off, and
/// CanJoinAllSpaces | FullScreenAuxiliary.
fn make_nonactivating(ns: &NSWindow, class: &AnyClass) {
    // SAFETY: swaps the winit window's class for an NSPanel subclass (`key_panel_class`) that adds methods and no ivars.
    unsafe { objc2::ffi::object_setClass(ns as *const NSWindow as *mut _, class as *const AnyClass as *const _) };
    // Borderless + NSWindowStyleMaskNonactivatingPanel (1 << 7).
    ns.setStyleMask(NSWindowStyleMask::Borderless | NSWindowStyleMask::from_bits_retain(1 << 7));
    // SAFETY: private selector, only called when the window responds to it.
    unsafe {
        let o: &AnyObject = ns;
        let ok: bool = objc2::msg_send![o, respondsToSelector: sel!(_setPreventsActivation:)];
        if ok {
            let _: () = objc2::msg_send![o, _setPreventsActivation: true];
        }
    }
    ns.setHidesOnDeactivate(false);
    ns.setCollectionBehavior(NSWindowCollectionBehavior::CanJoinAllSpaces | NSWindowCollectionBehavior::FullScreenAuxiliary);
}

/// winit's content view behind `w`, which must already be shown (so it has one).
fn content_view(w: &slint::Window) -> *const NSView {
    match w.window_handle().window_handle().expect("no window handle").as_raw() {
        RawWindowHandle::AppKit(h) => h.ns_view.as_ptr() as *const NSView,
        _ => panic!("not an AppKit window"),
    }
}

/// Resizes asked for since the last block ran, oldest first.
type Resizes = RefCell<Vec<(Rect, Box<dyn FnOnce()>)>>;

pub struct PanelHost {
    win: Retained<NSWindow>,
    /// winit's content view (its layer holds the wgpu Metal layer).
    view: Retained<NSView>,
    mtm: MainThreadMarker,
    /// Slint's view of the window size (the sync-path check).
    ui: slint::Weak<PanelWindow>,
    resizes: Rc<Resizes>,
    /// A block is queued: later resizes in the same burst join it.
    scheduled: Rc<Cell<bool>>,
    /// The blur under the card, below full opacity (`set_backdrop`); none at 100.
    blur: RefCell<Option<Blur>>,
    /// The card's last rect from `set_card_rect` (top, height, width): a blur view made later starts on it.
    card: Cell<Option<(f64, f64, f64)>>,
    /// The missing Metal layer (the GL renderer) was logged: no blur, the tint alone.
    no_metal_logged: Cell<bool>,
}

/// The blur view and the appearance it wears.
struct Blur {
    view: Retained<NSVisualEffectView>,
    dark: bool,
}

/// `Theme.card-radius`: the blur's mask has the card's corners.
const CARD_RADIUS: f64 = 12.0;

/// `-[NSView hitTest:]` for the blur view: never a hit, so every click, drag and scroll on the card goes to winit's
/// content view, as without the blur.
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
            crate::dlog!("blur material {n} (NOTRINO_BLUR_MATERIAL)");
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

/// Dark Aqua or Aqua on the blur only (the window keeps the system's, which is how Slint tells a system flip).
fn wear(view: &NSVisualEffectView, dark: bool) {
    // SAFETY: AppKit's appearance-name constants are immutable `NSString`s, valid for the life of the process.
    let name = unsafe { if dark { NSAppearanceNameDarkAqua } else { NSAppearanceNameAqua } };
    view.setAppearance(NSAppearance::appearanceNamed(name).as_deref());
}

/// Puts the Metal layer above the blur (`zPosition` 1), inside a `CATransaction` with actions disabled so it doesn't
/// animate there (an implicit 0.25 s). A layer already there is left alone; true when it had to be raised (a new
/// layer, or one rebuilt since). Main thread only.
fn raise_metal(ml: &AnyObject) -> bool {
    // SAFETY: CALayer's `zPosition` is a CGFloat; CATransaction's class methods; the main thread.
    unsafe {
        let z: f64 = objc2::msg_send![ml, zPosition];
        if z == 1.0 {
            return false;
        }
        let tx = AnyClass::get(c"CATransaction");
        if let Some(tx) = tx {
            let _: () = objc2::msg_send![tx, begin];
            let _: () = objc2::msg_send![tx, setDisableActions: true];
        }
        let _: () = objc2::msg_send![ml, setZPosition: 1.0f64];
        if let Some(tx) = tx {
            let _: () = objc2::msg_send![tx, commit];
        }
    }
    true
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

fn apply_level(win: &NSWindow, b: WindowBehavior) {
    let floating = window::level(b) == Level::Floating;
    // SAFETY: the window's class is our NSPanel subclass (see `attach`).
    unsafe {
        let o: &AnyObject = &*(win as *const NSWindow as *const AnyObject);
        let _: () = objc2::msg_send![o, setFloatingPanel: floating];
    }
    win.setLevel(if floating { FLOATING } else { 0 });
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

/// The blur view's frame `(x, y, w, h)` in the content view's coordinates for the card at `card_top` (y down from the
/// window's top) and `card_h` tall, `width` wide, in a content view `view_h` tall: the card's rect, held inside the
/// view. A flipped view counts y from its top, an unflipped one from its bottom.
fn blur_frame(card_top: f64, card_h: f64, width: f64, view_h: f64, flipped: bool) -> (f64, f64, f64, f64) {
    let view_h = view_h.max(0.0);
    let top = card_top.clamp(0.0, view_h);
    let bottom = (card_top + card_h.max(0.0)).clamp(top, view_h);
    let y = if flipped { top } else { view_h - bottom };
    (0.0, y, width.max(0.0), bottom - top)
}

impl PanelHost {
    /// Restyles the NSWindow behind `ui`. The Slint window must already be shown (so it has an NSView).
    pub fn attach(ui: &PanelWindow, b: WindowBehavior) -> PanelHost {
        let mtm = MainThreadMarker::new().expect("PanelHost::attach must run on the main thread");
        let ns_view = content_view(ui.window());
        // SAFETY: AppKit hands out a live NSView for a shown window.
        let view: &NSView = unsafe { &*ns_view };
        let ns = view.window().expect("no NSWindow");
        make_nonactivating(&ns, panel_class());
        ns.setOpaque(false);
        ns.setBackgroundColor(Some(&objc2_app_kit::NSColor::clearColor()));
        // The window is the card at rest, so the system shadow is the card's.
        ns.setHasShadow(true);
        apply_level(&ns, b);
        PanelHost {
            view: unsafe { Retained::retain(ns_view as *mut NSView).unwrap() },
            win: ns,
            mtm,
            ui: ui.as_weak(),
            resizes: Rc::default(),
            scheduled: Rc::default(),
            blur: RefCell::new(None),
            card: Cell::new(None),
            no_metal_logged: Cell::new(false),
        }
    }

    /// The wgpu `CAMetalLayer`: a sublayer of the content view's layer, found by a depth-limited walk. None with the
    /// GL renderer.
    fn metal_layer(&self) -> Option<Retained<AnyObject>> {
        unsafe fn find(l: &AnyObject, cls: &AnyClass, depth: usize) -> Option<Retained<AnyObject>> {
            let is: bool = objc2::msg_send![l, isKindOfClass: cls];
            if is {
                return Retained::retain(l as *const AnyObject as *mut AnyObject);
            }
            if depth > 4 {
                return None;
            }
            let subs: Option<Retained<objc2_foundation::NSArray<AnyObject>>> = objc2::msg_send![l, sublayers];
            subs.iter().flat_map(|a| a.iter()).find_map(|s| find(&s, cls, depth + 1))
        }
        let cls = AnyClass::get(c"CAMetalLayer")?;
        // SAFETY: plain message sends to CALayer/CAMetalLayer on the main thread.
        unsafe {
            let root: Option<Retained<AnyObject>> = objc2::msg_send![&*self.view, layer];
            root.and_then(|r| find(&r, cls, 0))
        }
    }

    /// Sets `presentsWithTransaction` on the wgpu `CAMetalLayer` (a sublayer of the content view's layer, found by a
    /// depth-limited walk) so a resize and its content present in one Core Animation transaction. Call after the first
    /// frame. False when there is no Metal layer (the GL renderer).
    pub fn enable_present_with_transaction(&self) -> bool {
        let Some(ml) = self.metal_layer() else {
            crate::dlog!("no CAMetalLayer under the content view");
            return false;
        };
        // SAFETY: plain message sends to a CAMetalLayer on the main thread.
        unsafe {
            let _: () = objc2::msg_send![&*ml, setPresentsWithTransaction: true];
            let on: bool = objc2::msg_send![&*ml, presentsWithTransaction];
            crate::dlog!("CAMetalLayer {:?} presentsWithTransaction={on}", ml.class());
            on
        }
    }

    /// Puts `b` behind the card. `Blur` makes the blur view once: a subview of the content view below its others, with
    /// the Metal layer raised above it (`raise_metal`) so the card draws over the blur, framed on the card's last rect.
    /// Later, a change of `dark` changes its appearance, and the Metal layer is raised again if it was rebuilt. `None` removes and releases it, so at 100 none exists. Without a
    /// Metal layer (the GL renderer) there is no blur, only the tint; that is logged once.
    pub fn set_backdrop(&self, b: Backdrop) {
        let Backdrop::Blur { dark } = b else {
            if let Some(old) = self.blur.borrow_mut().take() {
                old.view.removeFromSuperview();
                crate::dlog!("blur off");
            }
            return;
        };
        if let Some(on) = self.blur.borrow_mut().as_mut() {
            if on.dark != dark {
                wear(&on.view, dark);
                on.dark = dark;
                crate::dlog!("blur {}", if dark { "dark" } else { "light" });
            }
            // A Metal layer rebuilt since the blur was made would start at z 0, under it: raise it again.
            if self.metal_layer().is_some_and(|ml| raise_metal(&ml)) {
                crate::dlog!("the CAMetalLayer was below the blur: raised again");
            }
            return;
        }
        let Some(ml) = self.metal_layer() else {
            if !self.no_metal_logged.replace(true) {
                log::info!("no CAMetalLayer under the panel (the GL renderer?): no blur behind the card, the tint alone");
            }
            return;
        };
        raise_metal(&ml);
        let view = new_blur(dark);
        self.view.addSubview_positioned_relativeTo(&view, NSWindowOrderingMode::Below, None);
        crate::dlog!("blur on: {:?} under {:?} (zPosition 1), material {:?}, {}", view.class(), ml.class(), blur_material(), if dark { "dark" } else { "light" });
        *self.blur.borrow_mut() = Some(Blur { view, dark });
        if let Some((top, h, w)) = self.card.get() {
            self.set_card_rect(top, h, w);
        }
    }

    /// Frames the blur view on the card: `card_top` (down from the window's top) and `card_h`, `width` wide, in logical
    /// points, as Slint's `card-top` and `card-h`. Does nothing to a blur view that doesn't exist; the rect is kept for
    /// one made later.
    pub fn set_card_rect(&self, card_top: f64, card_h: f64, width: f64) {
        self.card.set(Some((card_top, card_h, width)));
        let blur = self.blur.borrow();
        let Some(b) = blur.as_ref() else { return };
        let (bounds, flipped) = (self.view.bounds(), self.view.isFlipped());
        let (x, y, w, h) = blur_frame(card_top, card_h, width, bounds.size.height, flipped);
        let r = NSRect::new(NSPoint::new(bounds.origin.x + x, bounds.origin.y + y), NSSize::new(w, h));
        b.view.setFrame(r);
        crate::dlog!("blur frame {r:?}: card top {card_top} h {card_h} w {width}, view h {} flipped {flipped}", bounds.size.height);
    }

    /// The panel's NSWindow (for the scroll monitor).
    pub fn ns_window(&self) -> &NSWindow {
        &self.win
    }

    /// Shows the window as `frame` (placement units): one `setFrame:` while it is still hidden, then to the front.
    pub fn show_at(&self, frame: Rect) {
        set_own_frame(&self.win, ns_rect(frame, main_h(self.mtm)));
        self.unconceal(); // a show during a hide's last frame (`WindowOps::conceal`)
        // Our app is never activated (non-activating panel, Accessory launch), so a plain makeKeyAndOrderFront
        // orders the window behind the active app's windows. Bring it to the front regardless, then take key.
        self.win.orderFrontRegardless();
        self.win.makeKeyWindow();
    }

    /// Brings the visible panel to the front and makes it key, exactly where it is (no `setFrame`).
    pub fn raise(&self) {
        self.win.orderFrontRegardless();
        self.win.makeKeyWindow();
    }

    /// The panel's frame: placement units, y down from the primary display's top.
    pub fn frame(&self) -> Rect {
        placement_rect(self.win.frame(), main_h(self.mtm))
    }

    /// Orders the window out, back to opaque and clickable for its next show (`WindowOps::conceal`).
    pub fn hide(&self) {
        self.win.orderOut(None);
        self.unconceal();
    }

    fn unconceal(&self) {
        self.win.setAlphaValue(1.0);
        self.win.setIgnoresMouseEvents(false);
    }

    pub fn set_behavior(&self, b: WindowBehavior) {
        apply_level(&self.win, b);
    }

    /// True while the panel is the key window.
    pub fn is_key(&self) -> bool {
        self.win.isKeyWindow()
    }

    /// Calls `on_resign` when the panel stops being key or the app resigns active, and `on_key` when the
    /// panel becomes key. The panel never activates the app, so the window notification is the one that
    /// fires on a click-away; the app one covers ⌘Tab. Lives for the process; call once.
    pub fn observe_focus(&self, on_resign: impl Fn() + Clone + 'static, on_key: impl Fn() + 'static) {
        use objc2_app_kit::{NSApplicationDidResignActiveNotification, NSWindowDidBecomeKeyNotification, NSWindowDidResignKeyNotification};
        use objc2_foundation::NSNotificationCenter;
        let nc = NSNotificationCenter::defaultCenter();
        let win: &AnyObject = &self.win;
        let r1 = on_resign.clone();
        let b_resign_key = block2::RcBlock::new(move |_n: NonNull<objc2_foundation::NSNotification>| r1());
        let b_resign_app = block2::RcBlock::new(move |_n: NonNull<objc2_foundation::NSNotification>| on_resign());
        let b_key = block2::RcBlock::new(move |_n: NonNull<objc2_foundation::NSNotification>| on_key());
        // SAFETY: blocks run on the main queue (queue None = posting thread, which is main for AppKit);
        // tokens and blocks are leaked so the observers live for the process.
        unsafe {
            let t1 = nc.addObserverForName_object_queue_usingBlock(Some(NSWindowDidResignKeyNotification), Some(win), None, &b_resign_key);
            let t2 = nc.addObserverForName_object_queue_usingBlock(Some(NSApplicationDidResignActiveNotification), None, None, &b_resign_app);
            let t3 = nc.addObserverForName_object_queue_usingBlock(Some(NSWindowDidBecomeKeyNotification), Some(win), None, &b_key);
            std::mem::forget((t1, t2, t3, b_resign_key, b_resign_app, b_key));
        }
    }

    pub fn set_dock(&self, p: DockPolicy) {
        let policy = match p {
            DockPolicy::Regular => NSApplicationActivationPolicy::Regular,
            DockPolicy::Accessory => NSApplicationActivationPolicy::Accessory,
        };
        NSApplication::sharedApplication(self.mtm).setActivationPolicy(policy);
    }
}

impl WindowOps for PanelHost {
    fn frame(&self) -> Rect {
        PanelHost::frame(self)
    }

    /// Queues `(frame, after)`; one block per burst runs a single `setFrame:` with the latest frame, outside winit,
    /// then every queued `after` in order. Each `after` tells `FrameCtl` the frame was issued; it raises the content
    /// only once Slint's size matches (here on the sync path, else in its `before_render`).
    fn resize(&self, frame: Rect, after: Box<dyn FnOnce()>) {
        self.resizes.borrow_mut().push((frame, after));
        if self.scheduled.replace(true) {
            return;
        }
        let (win, ui, mtm) = (self.win.clone(), self.ui.clone(), self.mtm);
        let (resizes, scheduled) = (self.resizes.clone(), self.scheduled.clone());
        perform_on_main(move || {
            scheduled.set(false);
            let batch = std::mem::take(&mut *resizes.borrow_mut());
            let Some(&(frame, _)) = batch.last() else { return };
            set_own_frame(&win, ns_rect(frame, main_h(mtm)));
            let size = ui.upgrade().map(|ui| ui.window().size().to_logical(ui.window().scale_factor()));
            let synced = size.is_some_and(|s| (s.width - frame.w as f32).abs() <= 0.5 && (s.height - frame.h as f32).abs() <= 0.5);
            if !synced {
                crate::dlog!("resize {frame:?}: queued path (Slint has {size:?}); before_render lands it");
            }
            if crate::trace::debug() {
                crate::dlog!("resize asked {frame:?}, applied {:?}", placement_rect(win.frame(), main_h(mtm)));
            }
            for (_, after) in batch {
                after();
            }
        });
    }

    /// AppKit's own window drag (`performWindowDragWithEvent:`, S1), from the event being handled: only a left-button
    /// down on this window starts one. AppKit moves the window and keeps it inside the work area (the frames it asks
    /// for go to `constrained`'s super); nothing is activated, ordered or made key.
    fn begin_drag(&self) -> bool {
        let Some(e) = NSApplication::sharedApplication(self.mtm).currentEvent() else {
            crate::dlog!("begin_drag: no current event");
            return false;
        };
        let here = e.window(self.mtm).is_some_and(|w| Retained::as_ptr(&w) == Retained::as_ptr(&self.win));
        if e.r#type() != NSEventType::LeftMouseDown || !here {
            crate::dlog!("begin_drag: current event {:?} (on this window: {here}) is not a left down here", e.r#type());
            return false;
        }
        self.win.performWindowDragWithEvent(&e);
        true
    }

    /// The dragged frame becomes `REQUESTED`: a later `is_zoomed` transient is kept, as after our own `setFrame:`, not
    /// constrained 32 pt low at the work area's top.
    fn adopt_frame(&self) {
        REQUESTED.with(|q| q.set(Some(self.win.frame())));
    }

    fn invalidate_shadow(&self) {
        self.win.invalidateShadow();
    }

    fn work_area(&self, card: Rect) -> Option<Rect> {
        let ds = displays();
        placement::display_for_rect(&ds, &card).map(|i| ds[i].work)
    }

    /// Fully transparent and click-through: off the screen at once while AppKit still displays it (`show_at` and
    /// `hide` undo it).
    fn conceal(&self) {
        self.win.setAlphaValue(0.0);
        self.win.setIgnoresMouseEvents(true);
    }

    fn order_out(&self) {
        self.hide();
    }
}

/// The picture viewer's host: its Slint window's NSWindow, made a non-activating floating panel above the panel. It
/// keeps AppKit's own frame constraint (never `set_own_frame`) and never activates the app. Main thread only.
pub struct ViewerHost {
    win: Retained<NSWindow>,
    mtm: MainThreadMarker,
}

impl ViewerHost {
    /// Restyles the NSWindow behind `w` (already shown once): `make_nonactivating` with `viewer_class()`, clear and
    /// not opaque, the system shadow, a floating panel at `VIEWER_LEVEL`.
    pub fn attach(w: &slint::Window) -> ViewerHost {
        let mtm = MainThreadMarker::new().expect("ViewerHost::attach must run on the main thread");
        // SAFETY: AppKit hands out a live NSView for a shown window.
        let ns = unsafe { &*content_view(w) }.window().expect("no NSWindow");
        make_nonactivating(&ns, viewer_class());
        ns.setOpaque(false);
        ns.setBackgroundColor(Some(&NSColor::clearColor()));
        ns.setHasShadow(true);
        // SAFETY: the window's class is now `NotrinoViewer`, an NSPanel subclass.
        unsafe {
            let o: &AnyObject = &ns;
            let _: () = objc2::msg_send![o, setFloatingPanel: true];
        }
        ns.setLevel(VIEWER_LEVEL);
        ViewerHost { win: ns, mtm }
    }

    /// Shows the viewer as `frame` (placement units): a plain `setFrame:` (never `set_own_frame`), then
    /// `orderFrontRegardless` and `makeKeyWindow`, as the panel does, so the app stays inactive.
    pub fn show_at(&self, frame: Rect) {
        self.set_frame(frame);
        self.win.orderFrontRegardless();
        self.win.makeKeyWindow();
    }

    /// Moves and sizes the viewer to `frame` (placement units) with a plain `setFrame:`.
    pub fn set_frame(&self, frame: Rect) {
        self.win.setFrame_display(ns_rect(frame, main_h(self.mtm)), false);
    }

    /// Hides the viewer (`orderOut`).
    pub fn hide(&self) {
        self.win.orderOut(None);
    }

    /// True while the viewer is the key window.
    pub fn is_key(&self) -> bool {
        self.win.isKeyWindow()
    }

    /// Calls `f` when the viewer stops being key while it shows: `true` when the keyboard went to another of Nōtrino's
    /// windows, `false` when it left the app. Lives for the process; call once.
    ///
    /// Two sources, each decided one main-loop turn later (inside the notification the new key window isn't known
    /// yet), and neither reports when the viewer is hidden by then:
    /// - `NSWindowDidResignKeyNotification` on the viewer: nothing when it is key again, else whether `NSApp.keyWindow`
    ///   is a window;
    /// - `NSApplicationDidResignActiveNotification` (⌘Tab away, which need not resign the viewer's key): `false`.
    ///
    /// One loss can be reported by both.
    pub fn observe_resign(&self, f: impl Fn(bool) + 'static) {
        use objc2_app_kit::{NSApplicationDidResignActiveNotification, NSWindowDidResignKeyNotification};
        use objc2_foundation::{NSNotification, NSNotificationCenter};
        let (f, mtm) = (Rc::new(f), self.mtm);
        let f_key = f.clone();
        let on_resign_key = block2::RcBlock::new(move |n: NonNull<NSNotification>| {
            // SAFETY: the center hands the block a live notification; its object is the viewer's NSWindow.
            let Some(win) = unsafe { n.as_ref() }.object().and_then(|o| o.downcast::<NSWindow>().ok()) else { return };
            let f = f_key.clone();
            perform_on_main(move || {
                if !win.isVisible() || win.isKeyWindow() {
                    return;
                }
                f(NSApplication::sharedApplication(mtm).keyWindow().is_some());
            });
        });
        let on_resign_app = block2::RcBlock::new(move |_n: NonNull<NSNotification>| {
            let f = f.clone();
            perform_on_main(move || {
                // The viewer is the app's one `NotrinoViewer`: found here, so the observer keeps no reference to it.
                let windows = NSApplication::sharedApplication(mtm).windows();
                if windows.iter().any(|w| std::ptr::eq(w.class(), viewer_class()) && w.isVisible()) {
                    f(false);
                }
            });
        });
        let nc = NSNotificationCenter::defaultCenter();
        let win: &AnyObject = &self.win;
        // SAFETY: the blocks run on the posting thread (queue None; AppKit posts these on the main thread); the tokens
        // and the blocks are leaked so the observers live for the process.
        unsafe {
            let t1 = nc.addObserverForName_object_queue_usingBlock(Some(NSWindowDidResignKeyNotification), Some(win), None, &on_resign_key);
            let t2 = nc.addObserverForName_object_queue_usingBlock(Some(NSApplicationDidResignActiveNotification), None, None, &on_resign_app);
            std::mem::forget((t1, t2, on_resign_key, on_resign_app));
        }
    }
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

/// Dresses the titled window `win`'s frame, which Slint doesn't draw. `Some`: the chrome's appearance for the title and
/// the traffic lights (winit's `set_theme`: `-[NSWindow setAppearance:]` with Aqua or Dark Aqua), and a transparent
/// title bar over a window background of the chrome's color. `None`: the system's appearance back (an `appearance` of
/// nil); the title bar and background stay. A no-op off the main thread or before winit has made the window.
pub fn dress_frame(win: &slint::Window, chrome: Option<window::Chrome>) {
    use slint::winit_030::winit::window::Theme;
    use slint::winit_030::WinitWindowAccessor;
    if MainThreadMarker::new().is_none() {
        return;
    }
    win.with_winit_window(|w| w.set_theme(chrome.map(|c| if c.dark { Theme::Dark } else { Theme::Light })));
    let Some(c) = chrome else { return };
    let handle = win.window_handle();
    let Ok(h) = handle.window_handle() else { return };
    let RawWindowHandle::AppKit(h) = h.as_raw() else { return };
    // SAFETY: AppKit hands out a live NSView for a window that exists; this is the main thread.
    let Some(ns) = unsafe { h.ns_view.cast::<NSView>().as_ref() }.window() else { return };
    ns.setTitlebarAppearsTransparent(true);
    let bg = c.background;
    ns.setBackgroundColor(Some(&objc2_app_kit::NSColor::colorWithSRGBRed_green_blue_alpha(bg.r, bg.g, bg.b, bg.a)));
}

/// The pointer in `win`'s content, in logical px from its top left: `NSEvent::mouseLocation` (on the screen, y up)
/// converted through the window (`convertPointFromScreen:`) into winit's content view, where Slint lays the window out,
/// y flipped unless the view is (winit's is). `None` off the main thread or before winit has made the window.
pub fn pointer_in(win: &slint::Window) -> Option<(f32, f32)> {
    MainThreadMarker::new()?;
    let handle = win.window_handle();
    let h = handle.window_handle().ok()?;
    let RawWindowHandle::AppKit(h) = h.as_raw() else { return None };
    // SAFETY: AppKit hands out a live NSView for a window that exists; this is the main thread.
    let view = unsafe { h.ns_view.cast::<NSView>().as_ref() };
    let in_window = view.window()?.convertPointFromScreen(NSEvent::mouseLocation());
    let p = view.convertPoint_fromView(in_window, None);
    let y = if view.isFlipped() { p.y } else { view.frame().size.height - p.y };
    Some((p.x as f32, y as f32))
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

#[cfg(test)]
mod tests {
    use super::*;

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
    fn the_viewer_class_is_a_panel_without_the_panels_frame_constraint() {
        let nspanel: &AnyClass = objc2_app_kit::NSPanel::class();
        let constrain = sel!(constrainFrameRect:toScreen:);
        let imp = |c: &AnyClass, s: Sel| c.instance_method(s).map(|m| m.implementation() as usize);
        for (name, c) in [("viewer", viewer_class()), ("panel", panel_class())] {
            assert_eq!(c.superclass(), Some(nspanel), "{name}: an NSPanel subclass");
            for s in [sel!(canBecomeKeyWindow), sel!(canBecomeMainWindow)] {
                assert!(imp(c, s).is_some() && imp(c, s) != imp(nspanel, s), "{name}: owns {s:?}");
            }
        }
        assert_eq!(imp(viewer_class(), constrain), imp(nspanel, constrain), "the viewer: AppKit's own constraint");
        assert_ne!(imp(panel_class(), constrain), imp(nspanel, constrain), "the panel: its own constraint");
        assert!(std::ptr::eq(viewer_class(), viewer_class()), "registered once");
    }

    #[test]
    fn the_viewer_floats_above_a_floating_panel() {
        assert_eq!(FLOATING, 3, "NSFloatingWindowLevel");
        const { assert!(VIEWER_LEVEL > FLOATING) };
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
