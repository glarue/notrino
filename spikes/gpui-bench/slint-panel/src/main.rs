//! Benchmark spike: the Slint quick-capture panel. Slint is set up as Notrino sets it up on macOS (winit backend,
//! Accessory activation policy, femtovg on wgpu/Metal, Notrino's vendored winit backend). See ../README.md for the
//! log contract and for what differs from the GPUI panel. On Windows: femtovg on wgpu DX12 presenting through
//! DirectComposition, and the Win32 panel host in ../common/win_panel.rs (../README-WINDOWS.md).

use std::cell::{Cell, RefCell};
use std::io::Write;
use std::rc::Rc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
#[cfg(target_os = "macos")]
use objc2::rc::Retained;
#[cfg(target_os = "macos")]
use objc2::runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Sel};
#[cfg(target_os = "macos")]
use objc2::{sel, ClassType, MainThreadMarker};
#[cfg(target_os = "macos")]
use objc2_app_kit::{NSColor, NSPanel, NSScreen, NSView, NSWindow, NSWindowCollectionBehavior, NSWindowStyleMask};
#[cfg(target_os = "macos")]
use objc2_foundation::{NSPoint, NSString, NSUserDefaults};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::{ComponentHandle, RenderingState};

#[cfg(windows)]
#[path = "../../common/win_panel.rs"]
mod win_panel;

slint::include_modules!();

/// `--gl`: the `slint-gl` stack (femtovg on OpenGL) without setting the environment, for hand checks.
static GL_FLAG: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| std::env::args().any(|a| a == "--gl"));

/// `slint`, or `slint-gl` for the OpenGL run (run.sh sets BENCH_STACK and BENCH_SLINT_RENDERER together).
static STACK: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    std::env::var("BENCH_STACK").unwrap_or_else(|_| if *GL_FLAG { "slint-gl" } else { "slint" }.into())
});

/// The renderer to ask for: BENCH_SLINT_RENDERER, else femtovg (OpenGL) with `--gl`, else femtovg-wgpu.
fn renderer_name() -> String {
    std::env::var("BENCH_SLINT_RENDERER").unwrap_or_else(|_| if *GL_FLAG { "femtovg" } else { "femtovg-wgpu" }.into())
}

/// Hand check (`--show` or BENCH_SHOW_AT_LAUNCH=1): show once at launch, as the hotkey would.
fn show_at_launch() -> bool {
    std::env::var_os("BENCH_SHOW_AT_LAUNCH").is_some() || std::env::args().any(|a| a == "--show")
}

fn now_us() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_micros()
}

/// ~/Library/Logs/notrino-bench on macOS, `logs` next to the exe on Windows.
fn log_dir() -> std::path::PathBuf {
    #[cfg(windows)]
    return win_panel::logs_dir();
    #[cfg(not(windows))]
    std::path::PathBuf::from(std::env::var("HOME").unwrap()).join("Library/Logs/notrino-bench")
}

/// Appends one JSON line to <log dir>/<stack>.jsonl (`extra` starts with a comma, or is empty).
fn log(ev: &str, extra: &str) {
    let stack = STACK.as_str();
    let line = format!("{{\"stack\":\"{stack}\",\"ev\":\"{ev}\",\"t_us\":{}{extra}}}\n", now_us());
    let dir = log_dir();
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join(format!("{stack}.jsonl"))) {
        let _ = f.write_all(line.as_bytes());
    }
}

thread_local! {
    #[cfg(target_os = "macos")]
    static WIN: RefCell<Option<Retained<NSWindow>>> = const { RefCell::new(None) };
    static UI: RefCell<Option<slint::Weak<Panel>>> = const { RefCell::new(None) };
    static VISIBLE: Cell<bool> = const { Cell::new(false) };
    /// Set by `focused`: the next rendered frame logs `frame`.
    static AWAIT_FRAME: Cell<bool> = const { Cell::new(false) };
    /// False from a show until `focused` is logged.
    static FOCUS_LOGGED: Cell<bool> = const { Cell::new(true) };
    /// The text length after the latest edit not yet on screen: the next rendered frame logs `typed_frame`.
    static AWAIT_TYPED: Cell<Option<usize>> = const { Cell::new(None) };
    /// Windows: the renderer and adapter Slint actually set up (its rendering notifier's `GraphicsAPI`), for `ready`.
    #[cfg(windows)]
    static RENDERER: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// The caret's whole visible-hidden cycle, by Slint 1.18.1's own rule on macOS (`cursor_flash_cycle` in
/// i-slint-backend-winit): none when Accessibility asks for a non-blinking caret, else `NSTextInsertionPointBlinkPeriod`
/// from the user defaults, else 1000 ms. Only logged here (Slint applies it itself); the GPUI panel uses the same rule.
#[cfg(target_os = "macos")]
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

/// Windows: Slint's own rule there (`GetCaretBlinkTime`), as the GPUI panel uses.
#[cfg(windows)]
fn cursor_flash_cycle() -> Duration {
    win_panel::caret_blink_cycle()
}

/// The renderer and activation policy of Notrino's `select_backend` (crates/notrino/src/app.rs).
#[cfg(target_os = "macos")]
fn select_backend() -> Result<(), slint::PlatformError> {
    use slint::winit_030::winit::{
        event_loop::EventLoop,
        platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS},
    };
    let mut b = EventLoop::with_user_event();
    b.with_activation_policy(ActivationPolicy::Accessory);
    b.with_activate_ignoring_other_apps(false);
    slint::BackendSelector::new().with_winit_event_loop_builder(b).renderer_name(renderer_name()).select()
}

/// Windows: femtovg-wgpu on DX12 only, presenting through DirectComposition (`DxgiFromVisual`: the HWND swapchain is
/// opaque, so its corners would be black), as planned for Notrino on Windows; or femtovg on OpenGL (`slint-gl`).
#[cfg(windows)]
fn select_backend() -> Result<(), slint::PlatformError> {
    use slint::wgpu_30::{wgpu, WGPUConfiguration, WGPUSettings};
    let renderer = renderer_name();
    let sel = slint::BackendSelector::new().renderer_name(renderer.clone());
    if renderer != "femtovg-wgpu" {
        return sel.select();
    }
    // WGPUSettings is #[non_exhaustive]: start from the default and set its public fields.
    let mut s = WGPUSettings::default();
    s.backends = wgpu::Backends::DX12;
    s.backend_options.dx12.presentation_system = wgpu::Dx12SwapchainKind::DxgiFromVisual;
    sel.require_wgpu_30(WGPUConfiguration::Automatic(s)).select()
}

/// The renderer Slint set up, from its rendering notifier's `GraphicsAPI`.
#[cfg(windows)]
fn describe(api: &slint::GraphicsAPI<'_>) -> String {
    match api {
        slint::GraphicsAPI::NativeOpenGL { get_proc_address } => {
            let p = get_proc_address(c"glGetString");
            if p.is_null() {
                return "OpenGL (glGetString not found)".into();
            }
            let gl_get_string: extern "system" fn(u32) -> *const std::ffi::c_char = unsafe { std::mem::transmute(p) };
            let s = |e: u32| {
                let r = gl_get_string(e);
                if r.is_null() { "?".to_string() } else { unsafe { std::ffi::CStr::from_ptr(r) }.to_string_lossy().into_owned() }
            };
            // GL_VENDOR, GL_RENDERER, GL_VERSION
            format!("OpenGL: {} | {} | {}", s(0x1F00), s(0x1F01), s(0x1F02))
        }
        slint::GraphicsAPI::WGPU30 { device, .. } => {
            let i = device.adapter_info();
            format!("wgpu {:?}: {} ({:?}; driver {} {})", i.backend, i.name, i.device_type, i.driver, i.driver_info)
        }
        other => format!("{other:?}"),
    }
}

#[cfg(target_os = "macos")]
extern "C-unwind" fn yes(_this: &AnyObject, _sel: Sel) -> Bool {
    Bool::YES
}
#[cfg(target_os = "macos")]
extern "C-unwind" fn no(_this: &AnyObject, _sel: Sel) -> Bool {
    Bool::NO
}

#[cfg(target_os = "macos")]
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

#[cfg(target_os = "macos")]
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

#[cfg(target_os = "macos")]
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

#[cfg(target_os = "macos")]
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

#[cfg(target_os = "macos")]
fn hide_panel() {
    let Some(win) = ns_window() else { return };
    win.orderOut(None);
    VISIBLE.set(false);
    AWAIT_FRAME.set(false);
    log("hidden", "");
}

/// Windows: the shared Win32 show (topmost, centered, then foreground and focused), then Slint's focus as on macOS.
#[cfg(windows)]
fn show_panel() {
    let Some(ui) = ui() else { return };
    let hwnd = win_panel::hwnd();
    if hwnd.is_null() {
        return;
    }
    FOCUS_LOGGED.set(false);
    AWAIT_FRAME.set(false);
    let shown = win_panel::show(hwnd);
    VISIBLE.set(true);
    log("shown", &shown.json());
    ui.invoke_focus_editor();
    if ui.get_editor_focused() {
        note_focused();
    }
    ui.window().request_redraw();
}

/// Windows: the foreground goes back to the window that had it, then `SW_HIDE` (never Slint's `hide`).
#[cfg(windows)]
fn hide_panel() {
    let hwnd = win_panel::hwnd();
    if hwnd.is_null() {
        return;
    }
    win_panel::hide(hwnd);
    VISIBLE.set(false);
    AWAIT_FRAME.set(false);
    log("hidden", "");
}

/// Once winit's NSWindow exists: restyle it, order it out, take the hotkey, and log `ready`.
#[cfg(target_os = "macos")]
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
    if show_at_launch() {
        show_panel();
    }
}

/// Windows: once winit's window exists, restyle it (tool window, no DWM corners or border) while it is still shown at
/// its parking spot, take the hotkey, and wait for its first frame (so the renderer Slint set up is known; at most
/// 5 s), then hide it with `SW_HIDE` and log `ready`.
#[cfg(windows)]
fn attach(ui: &Panel) {
    let hwnd = match ui.window().window_handle().window_handle().unwrap().as_raw() {
        RawWindowHandle::Win32(h) => h.hwnd.get() as windows_sys::Win32::Foundation::HWND,
        _ => panic!("not a Win32 window"),
    };
    win_panel::restyle(hwnd);

    let mgr = GlobalHotKeyManager::new().expect("hotkey manager");
    // Ctrl+Alt+Shift+F19: unused by Windows and by Notrino.
    let hk = HotKey::new(Some(Modifiers::CONTROL | Modifiers::ALT | Modifiers::SHIFT), Code::F19);
    mgr.register(hk).expect("register Ctrl+Alt+Shift+F19 (is another process holding it?)");
    std::mem::forget(mgr);
    GlobalHotKeyEvent::set_event_handler(Some(move |e: GlobalHotKeyEvent| {
        if e.id == hk.id() && e.state == HotKeyState::Pressed {
            log("hotkey", "");
            let _ = slint::invoke_from_event_loop(|| if VISIBLE.get() { hide_panel() } else { show_panel() });
        }
    }));

    let started = std::time::Instant::now();
    let wait = Rc::new(slint::Timer::default());
    let wait2 = wait.clone();
    wait.start(slint::TimerMode::Repeated, Duration::from_millis(10), move || {
        let renderer = RENDERER.with(|r| r.borrow().clone());
        if renderer.is_none() && started.elapsed() < Duration::from_secs(5) {
            return;
        }
        wait2.stop();
        win_panel::hide_quietly(hwnd);
        let renderer = renderer.unwrap_or_else(|| "unknown (no frame within 5 s)".into());
        log(
            "ready",
            &format!(
                ",\"pid\":{},\"blink_cycle_ms\":{},\"renderer\":{}{}",
                std::process::id(),
                cursor_flash_cycle().as_millis(),
                win_panel::json_str(&renderer),
                win_panel::ready_json(hwnd)
            ),
        );
        if show_at_launch() {
            show_panel();
        }
    });
}

fn main() {
    select_backend().expect("winit backend with the requested renderer");
    let ui = Panel::new().unwrap();
    ui.window()
        .set_rendering_notifier(|state, _api| {
            #[cfg(windows)]
            if matches!(state, RenderingState::RenderingSetup) {
                let d = describe(_api);
                RENDERER.with(|r| *r.borrow_mut() = Some(d));
            }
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
    // (Windows: the same, with the HWND hidden once its first frame is drawn; see `attach`.)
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
