//! Benchmark spike: the Slint quick-capture panel. Slint is set up as Notrino sets it up on macOS (winit backend,
//! Accessory activation policy, femtovg on wgpu/Metal, Notrino's vendored winit backend). See ../README.md for the
//! log contract and for what differs from the GPUI panel.

use std::cell::{Cell, RefCell};
use std::io::Write;
use std::rc::Rc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Sel};
use objc2::{sel, ClassType, MainThreadMarker};
use objc2_app_kit::{NSColor, NSPanel, NSScreen, NSView, NSWindow, NSWindowCollectionBehavior, NSWindowStyleMask};
use objc2_foundation::{NSPoint, NSString, NSUserDefaults};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::{ComponentHandle, RenderingState};

slint::include_modules!();

/// `slint`, or `slint-gl` for the OpenGL run (run.sh sets BENCH_STACK and BENCH_SLINT_RENDERER together).
static STACK: std::sync::LazyLock<String> =
    std::sync::LazyLock::new(|| std::env::var("BENCH_STACK").unwrap_or_else(|_| "slint".into()));

fn now_us() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_micros()
}

/// Appends one JSON line to ~/Library/Logs/notrino-bench/slint.jsonl (`extra` starts with a comma, or is empty).
fn log(ev: &str, extra: &str) {
    let stack = STACK.as_str();
    let line = format!("{{\"stack\":\"{stack}\",\"ev\":\"{ev}\",\"t_us\":{}{extra}}}\n", now_us());
    let dir = std::path::PathBuf::from(std::env::var("HOME").unwrap()).join("Library/Logs/notrino-bench");
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join(format!("{stack}.jsonl"))) {
        let _ = f.write_all(line.as_bytes());
    }
}

thread_local! {
    static WIN: RefCell<Option<Retained<NSWindow>>> = const { RefCell::new(None) };
    static UI: RefCell<Option<slint::Weak<Panel>>> = const { RefCell::new(None) };
    static VISIBLE: Cell<bool> = const { Cell::new(false) };
    /// Set by `focused`: the next rendered frame logs `frame`.
    static AWAIT_FRAME: Cell<bool> = const { Cell::new(false) };
    /// False from a show until `focused` is logged.
    static FOCUS_LOGGED: Cell<bool> = const { Cell::new(true) };
    /// The text length after the latest edit not yet on screen: the next rendered frame logs `typed_frame`.
    static AWAIT_TYPED: Cell<Option<usize>> = const { Cell::new(None) };
}

/// The caret's whole visible-hidden cycle, by Slint 1.18.1's own rule on macOS (`cursor_flash_cycle` in
/// i-slint-backend-winit): none when Accessibility asks for a non-blinking caret, else `NSTextInsertionPointBlinkPeriod`
/// from the user defaults, else 1000 ms. Only logged here (Slint applies it itself); the GPUI panel uses the same rule.
fn cursor_flash_cycle() -> Duration {
    extern "C" {
        fn dlopen(path: *const std::ffi::c_char, mode: std::ffi::c_int) -> *mut std::ffi::c_void;
        fn dlsym(handle: *mut std::ffi::c_void, symbol: *const std::ffi::c_char) -> *mut std::ffi::c_void;
    }
    let prefers_steady = unsafe {
        let fw = dlopen(c"/System/Library/Frameworks/Accessibility.framework/Accessibility".as_ptr(), 1);
        let sym = if fw.is_null() { std::ptr::null_mut() } else { dlsym(fw, c"AXPrefersNonBlinkingTextInsertionIndicator".as_ptr()) };
        !sym.is_null() && std::mem::transmute::<*mut std::ffi::c_void, unsafe extern "C" fn() -> Bool>(sym)().as_bool()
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

/// The renderer and activation policy of Notrino's `select_backend` (crates/notrino/src/app.rs).
fn select_backend() -> Result<(), slint::PlatformError> {
    use slint::winit_030::winit::{
        event_loop::EventLoop,
        platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS},
    };
    let mut b = EventLoop::with_user_event();
    b.with_activation_policy(ActivationPolicy::Accessory);
    b.with_activate_ignoring_other_apps(false);
    slint::BackendSelector::new().with_winit_event_loop_builder(b).renderer_name(std::env::var("BENCH_SLINT_RENDERER").unwrap_or_else(|_| "femtovg-wgpu".into())).select()
}

extern "C-unwind" fn yes(_this: &AnyObject, _sel: Sel) -> Bool {
    Bool::YES
}
extern "C-unwind" fn no(_this: &AnyObject, _sel: Sel) -> Bool {
    Bool::NO
}

/// Notrino's panel treatment (`make_nonactivating` + `attach` in crates/notrino/src/platform/macos_window.rs): the
/// winit NSWindow becomes an NSPanel subclass that can be key but never main, Borderless | NonactivatingPanel, floating,
/// on all Spaces and over full-screen apps, transparent with the system shadow.
fn make_panel(ns: &NSWindow) {
    let class = AnyClass::get(c"NotrinoBenchPanel").unwrap_or_else(|| {
        let mut cb = ClassBuilder::new(c"NotrinoBenchPanel", NSPanel::class()).unwrap();
        unsafe {
            cb.add_method(sel!(canBecomeKeyWindow), yes as extern "C-unwind" fn(_, _) -> _);
            cb.add_method(sel!(canBecomeMainWindow), no as extern "C-unwind" fn(_, _) -> _);
        }
        cb.register()
    });
    unsafe { objc2::ffi::object_setClass(ns as *const NSWindow as *mut _, class as *const AnyClass as *const _) };
    ns.setStyleMask(NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel);
    unsafe {
        let o: &AnyObject = ns;
        let ok: bool = objc2::msg_send![o, respondsToSelector: sel!(_setPreventsActivation:)];
        if ok {
            let _: () = objc2::msg_send![o, _setPreventsActivation: true];
        }
        let _: () = objc2::msg_send![o, setFloatingPanel: true];
    }
    ns.setHidesOnDeactivate(false);
    ns.setCollectionBehavior(NSWindowCollectionBehavior::CanJoinAllSpaces | NSWindowCollectionBehavior::FullScreenAuxiliary);
    ns.setLevel(3); // NSFloatingWindowLevel
    ns.setOpaque(false);
    ns.setBackgroundColor(Some(&NSColor::clearColor()));
    ns.setHasShadow(true);
}

fn center_on_main_screen(win: &NSWindow) {
    let mtm = MainThreadMarker::new().unwrap();
    if let Some(s) = NSScreen::mainScreen(mtm) {
        let (f, w) = (s.frame(), win.frame().size);
        win.setFrameOrigin(NSPoint::new(
            f.origin.x + ((f.size.width - w.width) / 2.0).round(),
            f.origin.y + ((f.size.height - w.height) / 2.0).round(),
        ));
    }
}

fn ns_window() -> Option<Retained<NSWindow>> {
    WIN.with(|w| w.borrow().clone())
}

fn ui() -> Option<Panel> {
    UI.with(|u| u.borrow().as_ref().and_then(|w| w.upgrade()))
}

fn note_focused() {
    if !FOCUS_LOGGED.replace(true) {
        log("focused", "");
        AWAIT_FRAME.set(true);
    }
}

fn show_panel() {
    let (Some(win), Some(ui)) = (ns_window(), ui()) else { return };
    FOCUS_LOGGED.set(false);
    AWAIT_FRAME.set(false);
    center_on_main_screen(&win);
    // As Notrino's `PanelHost::show_at`: fully opaque (`unconceal`; also undoes a first-frame wait the backend gave up
    // on while the window was ordered out), and as the app is never active, ordered front regardless, then key.
    win.setAlphaValue(1.0);
    win.orderFrontRegardless();
    win.makeKeyWindow();
    VISIBLE.set(true);
    log("shown", "");
    ui.invoke_focus_editor();
    if ui.get_editor_focused() {
        note_focused();
    }
    ui.window().request_redraw();
}

fn hide_panel() {
    let Some(win) = ns_window() else { return };
    win.orderOut(None);
    VISIBLE.set(false);
    AWAIT_FRAME.set(false);
    log("hidden", "");
}

/// Once winit's NSWindow exists: restyle it, order it out, take the hotkey, and log `ready`.
fn attach(ui: &Panel) {
    let view = match ui.window().window_handle().window_handle().unwrap().as_raw() {
        RawWindowHandle::AppKit(h) => h.ns_view.as_ptr() as *const NSView,
        _ => panic!("not an AppKit window"),
    };
    let win = unsafe { &*view }.window().expect("no NSWindow");
    make_panel(&win);
    win.orderOut(None);
    WIN.with(|w| *w.borrow_mut() = Some(win));

    let mgr = GlobalHotKeyManager::new().expect("hotkey manager");
    // Ctrl+Opt+Cmd+F19: unused by Notrino (Cmd+Shift+Space) and by macOS.
    let hk = HotKey::new(Some(Modifiers::CONTROL | Modifiers::ALT | Modifiers::META), Code::F19);
    mgr.register(hk).expect("register Ctrl+Opt+Cmd+F19 (is another process holding it?)");
    std::mem::forget(mgr);
    GlobalHotKeyEvent::set_event_handler(Some(move |e: GlobalHotKeyEvent| {
        if e.id == hk.id() && e.state == HotKeyState::Pressed {
            log("hotkey", "");
            let _ = slint::invoke_from_event_loop(|| if VISIBLE.get() { hide_panel() } else { show_panel() });
        }
    }));
    log("ready", &format!(",\"pid\":{},\"blink_cycle_ms\":{}", std::process::id(), cursor_flash_cycle().as_millis()));
}

fn main() {
    select_backend().expect("winit backend with femtovg-wgpu");
    let ui = Panel::new().unwrap();
    ui.window()
        .set_rendering_notifier(|state, _| {
            if !matches!(state, RenderingState::AfterRendering) {
                return;
            }
            if AWAIT_FRAME.replace(false) {
                log("frame", "");
            }
            if let Some(len) = AWAIT_TYPED.take() {
                log("typed_frame", &format!(",\"len\":{len}"));
            }
        })
        .expect("rendering notifier");
    ui.on_escape(hide_panel);
    ui.on_focused(note_focused);
    ui.on_edited(|text| {
        let len = text.chars().count();
        log("text", &format!(",\"len\":{len}"));
        AWAIT_TYPED.set(Some(len));
    });
    UI.with(|u| *u.borrow_mut() = Some(ui.as_weak()));

    // As Notrino: the NSWindow only exists once shown, so park it offscreen, then restyle and order it out as soon
    // as its handle exists (polled every 10 ms). It is never destroyed; the hotkey orders it in and out.
    ui.window().set_position(slint::PhysicalPosition::new(-10_000, -10_000));
    ui.show().unwrap();
    let poll = Rc::new(slint::Timer::default());
    let (poll2, ui2) = (poll.clone(), ui.as_weak());
    poll.start(slint::TimerMode::Repeated, Duration::from_millis(10), move || {
        let Some(ui) = ui2.upgrade() else { return };
        if ui.window().window_handle().window_handle().is_err() {
            return;
        }
        poll2.stop();
        attach(&ui);
    });
    slint::run_event_loop_until_quit().unwrap();
    drop(ui);
}
