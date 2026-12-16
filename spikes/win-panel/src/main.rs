//! Throwaway spike: a Slint winit window restyled with Win32 into a Nōtrino-style panel. See SPIKE.md.

slint::slint! {
    export component Panel inherits Window {
        in property <string> info: "Renderer: waiting for the first frame…";
        in property <string> status;
        in property <bool> acrylic;
        callback escape();
        callback quit();
        public function focus-field() { field.focus(); }
        title: "win-panel-spike";
        no-frame: true;
        background: transparent;
        width: 560px;
        height: 360px;
        FocusScope {
            capture-key-pressed(e) => {
                if (e.text == Key.Escape) { root.escape(); return accept; }
                if (e.modifiers.control && (e.text == "q" || e.text == "Q" || e.text == "\u{11}")) { root.quit(); return accept; }
                reject
            }
            card := Rectangle {
                x: root.acrylic ? 0 : 16px;
                y: self.x;
                width: root.width - 2 * self.x;
                height: root.height - 2 * self.x;
                border-radius: root.acrylic ? 0 : 14px;
                // Opaque card by default; translucent over the DWM Acrylic backdrop in --acrylic.
                background: root.acrylic ? #1c1c1e66 : #26272b;
                border-width: 1px;
                border-color: #ffffff26;
                drop-shadow-blur: root.acrylic ? 0 : 12px;
                drop-shadow-offset-y: 2px;
                drop-shadow-color: #000000b0;
                VerticalLayout {
                    padding: 20px;
                    spacing: 12px;
                    Text { text: "Nōtrino Windows panel spike"; color: #ffffff; font-size: 18px; font-weight: 600; }
                    Rectangle {
                        height: 38px;
                        border-radius: 7px;
                        background: #00000050;
                        border-width: 1px;
                        border-color: field.has-focus ? #6b9bff : #ffffff30;
                        field := TextInput {
                            x: 10px;
                            width: parent.width - 20px;
                            height: parent.height;
                            vertical-alignment: center;
                            single-line: true;
                            color: #ffffff;
                            font-size: 15px;
                        }
                        Text {
                            x: 10px;
                            height: parent.height;
                            vertical-alignment: center;
                            visible: field.text == "";
                            text: "Type here…";
                            color: #ffffff60;
                            font-size: 15px;
                        }
                    }
                    Text { text: root.info; color: #d6dae2; font-size: 13px; wrap: word-wrap; }
                    Text { text: root.status; color: #9aa0aa; font-size: 12px; wrap: word-wrap; vertical-stretch: 1; }
                }
            }
        }
    }
}

#[cfg(not(windows))]
fn main() {
    let _ = Panel::new; // the .slint above still compiles here
    eprintln!("win-panel-spike: Windows only (see SPIKE.md)");
    std::process::exit(1);
}

#[cfg(windows)]
fn main() {
    std::process::exit(win::run());
}

#[cfg(windows)]
mod win {
    use super::Panel;
    use slint::winit_030::{winit, EventResult, WinitWindowAccessor};
    use slint::{ComponentHandle, GraphicsAPI, RenderingState, Timer};
    use std::cell::{Cell, RefCell};
    use std::ffi::{c_void, CStr};
    use std::io::Write;
    use std::mem::{size_of, zeroed};
    use std::ptr::null_mut;
    use std::sync::OnceLock;
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::{HWND, RECT};
    use windows_sys::Win32::Graphics::Dwm::*;
    use windows_sys::Win32::Graphics::Gdi::*;
    use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus};
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    #[derive(Clone, Copy, PartialEq, Debug)]
    enum Mode { Wgpu, Dx12, Dx12Hwnd, Vulkan, Gl }

    #[derive(Clone, Copy)]
    struct Opts { mode: Mode, acrylic: bool, noredir: bool, selftest: bool }

    impl Opts {
        fn tag(&self) -> String {
            let m = match self.mode { Mode::Wgpu => "wgpu", Mode::Dx12 => "dx12", Mode::Dx12Hwnd => "dx12-hwnd", Mode::Vulkan => "vulkan", Mode::Gl => "gl" };
            format!("{m}{}{}", if self.acrylic { "-acrylic" } else { "" }, if self.noredir { "-noredir" } else { "" })
        }
    }

    /// Per-thread state (everything runs on the UI thread). Cells, so no borrow is held across a Win32 call.
    struct G { ui: RefCell<slint::Weak<Panel>>, hwnd: Cell<HWND>, prev: Cell<HWND>, shown: Cell<bool>, frames: Cell<u32>, exit: Cell<i32>, opts: Cell<Option<Opts>>, status: RefCell<String> }
    thread_local! {
        static G: G = G { ui: RefCell::new(slint::Weak::default()), hwnd: Cell::new(null_mut()), prev: Cell::new(null_mut()), shown: Cell::new(false), frames: Cell::new(0), exit: Cell::new(1), opts: Cell::new(None), status: RefCell::new(String::new()) };
    }

    static START: OnceLock<Instant> = OnceLock::new();

    fn next_to_exe(name: &str) -> std::path::PathBuf {
        std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join(name))).unwrap_or_else(|| name.into())
    }

    fn log(msg: impl AsRef<str>) {
        let line = format!("[{:8.3}] {}", START.get_or_init(Instant::now).elapsed().as_secs_f64(), msg.as_ref());
        eprintln!("{line}");
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(next_to_exe("win-panel-spike.log")) {
            let _ = writeln!(f, "{line}");
        }
    }

    fn status(add: &str) {
        G.with(|g| {
            let mut s = g.status.borrow_mut();
            s.push_str(add);
            if let Some(ui) = g.ui.borrow().upgrade() { ui.set_status(s.as_str().into()); }
        });
    }

    fn os_build() -> String {
        use windows_sys::Wdk::System::SystemServices::RtlGetVersion;
        use windows_sys::Win32::System::SystemInformation::OSVERSIONINFOW;
        let mut v: OSVERSIONINFOW = unsafe { zeroed() };
        v.dwOSVersionInfoSize = size_of::<OSVERSIONINFOW>() as u32;
        unsafe { RtlGetVersion(&mut v) };
        format!("{}.{}.{}", v.dwMajorVersion, v.dwMinorVersion, v.dwBuildNumber)
    }

    /// HWND, title and owning pid of a window, for the log.
    fn desc(h: HWND) -> String {
        if h.is_null() { return "null".into(); }
        let mut buf = [0u16; 200];
        let n = unsafe { GetWindowTextW(h, buf.as_mut_ptr(), buf.len() as i32) }.max(0) as usize;
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(h, &mut pid) };
        let us = if pid == std::process::id() { " (this process)" } else { "" };
        format!("{h:?} \"{}\" pid {pid}{us}", String::from_utf16_lossy(&buf[..n]))
    }

    fn parse() -> Opts {
        let mut o = Opts { mode: Mode::Wgpu, acrylic: false, noredir: false, selftest: false };
        for a in std::env::args().skip(1) {
            match a.as_str() {
                "--wgpu" => o.mode = Mode::Wgpu,
                "--dx12" => o.mode = Mode::Dx12,
                "--dx12-hwnd" => o.mode = Mode::Dx12Hwnd,
                "--vulkan" => o.mode = Mode::Vulkan,
                "--gl" => o.mode = Mode::Gl,
                "--acrylic" => o.acrylic = true,
                "--noredir" => o.noredir = true,
                "--selftest" => o.selftest = true,
                other => log(format!("ignoring unknown argument {other}")),
            }
        }
        o
    }

    fn select(o: &Opts) -> Result<(), slint::PlatformError> {
        use slint::wgpu_30::{wgpu, WGPUConfiguration, WGPUSettings};
        let mut sel = slint::BackendSelector::new().backend_name("winit".into());
        sel = if o.mode == Mode::Gl {
            sel.renderer_name("femtovg".into())
        } else {
            // WGPUSettings is #[non_exhaustive]: start from the default and set its public fields.
            let mut s = WGPUSettings::default();
            s.backend_options.dx12.presentation_system =
                if o.mode == Mode::Dx12Hwnd { wgpu::Dx12SwapchainKind::DxgiFromHwnd } else { wgpu::Dx12SwapchainKind::DxgiFromVisual };
            match o.mode {
                Mode::Dx12 | Mode::Dx12Hwnd => s.backends = wgpu::Backends::DX12,
                Mode::Vulkan => s.backends = wgpu::Backends::VULKAN,
                _ => {}
            }
            log(format!("wgpu settings: backends {:?}, DX12 presentation {:?}, power {:?}", s.backends, s.backend_options.dx12.presentation_system, s.power_preference));
            sel.renderer_name("femtovg-wgpu".into()).require_wgpu_30(WGPUConfiguration::Automatic(s))
        };
        if o.noredir {
            sel = sel.with_winit_window_attributes_hook(|a| {
                use winit::platform::windows::WindowAttributesExtWindows;
                a.with_no_redirection_bitmap(true)
            });
        }
        sel.select()
    }

    fn describe(api: &GraphicsAPI<'_>) -> String {
        match api {
            GraphicsAPI::NativeOpenGL { get_proc_address } => {
                let p = get_proc_address(c"glGetString");
                if p.is_null() { return "OpenGL (glGetString not found)".into(); }
                let gl_get_string: extern "system" fn(u32) -> *const std::ffi::c_char = unsafe { std::mem::transmute(p) };
                let s = |e: u32| {
                    let r = gl_get_string(e);
                    if r.is_null() { "?".to_string() } else { unsafe { CStr::from_ptr(r) }.to_string_lossy().into_owned() }
                };
                format!("OpenGL: {} | {} | {}", s(0x1F00), s(0x1F01), s(0x1F02))
            }
            GraphicsAPI::WGPU30 { device, .. } => {
                let i = device.adapter_info();
                format!("wgpu {:?}: {} ({:?}; driver {} {})", i.backend, i.name, i.device_type, i.driver, i.driver_info)
            }
            other => format!("{other:?}"),
        }
    }

    fn hwnd_of(ui: &Panel) -> Option<HWND> {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        match ui.window().window_handle().window_handle().ok()?.as_raw() {
            RawWindowHandle::Win32(h) => Some(h.hwnd.get() as HWND),
            _ => None,
        }
    }

    unsafe fn dwm_set(hwnd: HWND, attr: DWMWINDOWATTRIBUTE, v: u32, name: &str) {
        let hr = DwmSetWindowAttribute(hwnd, attr as u32, &v as *const u32 as *const c_void, 4);
        log(format!("DwmSetWindowAttribute({name} = {v:#x}) -> HRESULT {hr:#010x}"));
    }

    /// The Win32 restyle: tool window (no taskbar button), topmost, DWM corners and backdrop.
    fn restyle(hwnd: HWND, acrylic: bool) {
        unsafe {
            ShowWindow(hwnd, SW_HIDE);
            let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
            let new = (ex | WS_EX_TOOLWINDOW) & !WS_EX_APPWINDOW;
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new as isize);
            log(format!("exstyle {ex:#x} -> {new:#x}; style {:#x}; DPI {}", GetWindowLongPtrW(hwnd, GWL_STYLE), GetDpiForWindow(hwnd)));
            if acrylic {
                dwm_set(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, 1, "USE_IMMERSIVE_DARK_MODE");
                dwm_set(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND as u32, "WINDOW_CORNER_PREFERENCE ROUND");
                let m = windows_sys::Win32::UI::Controls::MARGINS { cxLeftWidth: -1, cxRightWidth: -1, cyTopHeight: -1, cyBottomHeight: -1 };
                log(format!("DwmExtendFrameIntoClientArea(-1) -> HRESULT {:#010x}", DwmExtendFrameIntoClientArea(hwnd, &m)));
                dwm_set(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, DWMSBT_TRANSIENTWINDOW as u32, "SYSTEMBACKDROP_TYPE TRANSIENTWINDOW (Acrylic)");
            } else {
                dwm_set(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND as u32, "WINDOW_CORNER_PREFERENCE DONOTROUND");
                dwm_set(hwnd, DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE, "BORDER_COLOR NONE");
            }
        }
    }

    /// Centered on the primary monitor's work area, a sixth of the way down.
    fn place(hwnd: HWND) -> (i32, i32) {
        let (mut wa, mut r): (RECT, RECT) = unsafe { (zeroed(), zeroed()) };
        unsafe {
            SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut wa as *mut RECT as *mut c_void, 0);
            GetWindowRect(hwnd, &mut r);
        }
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        let (x, y) = (wa.left + (wa.right - wa.left - w) / 2, wa.top + (wa.bottom - wa.top) / 6);
        log(format!("work area ({},{})-({},{}); window {w}x{h} px -> at ({x},{y})", wa.left, wa.top, wa.right, wa.bottom));
        (x, y)
    }

    /// Foreground, focus and the panel's ex-style a moment later (winit rewrites GWL_EXSTYLE on its own flag changes).
    fn later_fg(what: &'static str) {
        Timer::single_shot(Duration::from_millis(300), move || unsafe {
            let ex = GetWindowLongPtrW(G.with(|g| g.hwnd.get()), GWL_EXSTYLE) as u32;
            log(format!("  {what} +300 ms: foreground {}; focus {:?}; exstyle {ex:#x}", desc(GetForegroundWindow()), GetFocus()));
        });
    }

    fn show(reason: &str) {
        let (hwnd, ui) = G.with(|g| (g.hwnd.get(), g.ui.borrow().clone()));
        if hwnd.is_null() { return; }
        unsafe {
            let fg = GetForegroundWindow();
            log(format!("SHOW ({reason}): foreground before {}", desc(fg)));
            if !fg.is_null() && fg != hwnd { G.with(|g| g.prev.set(fg)); }
            let (x, y) = place(hwnd);
            let ok = SetWindowPos(hwnd, HWND_TOPMOST, x, y, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
            log(format!("  SetWindowPos(HWND_TOPMOST, NOACTIVATE|SHOWWINDOW) -> {ok}"));
            let ok = SetForegroundWindow(hwnd);
            log(format!("  SetForegroundWindow(panel) -> {ok}"));
            if ok == 0 {
                let fg_tid = GetWindowThreadProcessId(GetForegroundWindow(), null_mut());
                let me = GetCurrentThreadId();
                let att = AttachThreadInput(me, fg_tid, 1);
                let ok2 = SetForegroundWindow(hwnd);
                AttachThreadInput(me, fg_tid, 0);
                log(format!("  fallback: AttachThreadInput -> {att}, SetForegroundWindow -> {ok2}"));
            }
            log(format!("  SetFocus(panel) -> previous {:?}", SetFocus(hwnd)));
            G.with(|g| g.shown.set(true));
            if let Some(ui) = ui.upgrade() { ui.invoke_focus_field(); }
            let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
            log(format!("  after: foreground {}; focus {:?}; exstyle {ex:#x} (TOOLWINDOW {}, TOPMOST {}, APPWINDOW {})",
                desc(GetForegroundWindow()), GetFocus(), ex & WS_EX_TOOLWINDOW != 0, ex & WS_EX_TOPMOST != 0, ex & WS_EX_APPWINDOW != 0));
        }
        later_fg("show");
    }

    /// `restore`: hand foreground back to the window that had it before the show. Not on deactivation: the window
    /// the person clicked keeps it.
    fn hide(reason: &str, restore: bool) {
        let (hwnd, prev) = G.with(|g| (g.hwnd.get(), g.prev.get()));
        if hwnd.is_null() || !G.with(|g| g.shown.replace(false)) { return; }
        unsafe {
            log(format!("HIDE ({reason}): foreground before {}", desc(GetForegroundWindow())));
            if restore && IsWindow(prev) != 0 {
                log(format!("  SetForegroundWindow(remembered {}) -> {}", desc(prev), SetForegroundWindow(prev)));
            } else if restore {
                log("  no remembered window to restore");
            }
            log(format!("  ShowWindow(SW_HIDE) -> was visible {}", ShowWindow(hwnd, SW_HIDE)));
            log(format!("  after: foreground {}", desc(GetForegroundWindow())));
        }
        later_fg("hide");
    }

    fn toggle() {
        if G.with(|g| g.shown.get()) { hide("hotkey", true) } else { show("hotkey") }
    }

    fn init_host(w: slint::Weak<Panel>, o: Opts, tries: u32) {
        let Some(ui) = w.upgrade() else { return };
        let Some(hwnd) = hwnd_of(&ui) else {
            if tries > 100 { log("no HWND after 5 s"); slint::quit_event_loop().ok(); return; }
            Timer::single_shot(Duration::from_millis(50), move || init_host(w, o, tries + 1));
            return;
        };
        log(format!("HWND {}", desc(hwnd)));
        G.with(|g| g.hwnd.set(hwnd));
        restyle(hwnd, o.acrylic);
        show("startup");
        if o.selftest {
            Timer::single_shot(Duration::from_secs(2), move || {
                let rendered = G.with(|g| g.frames.get()) > 0;
                if let Err(e) = capture(hwnd, &format!("selftest-{}.png", o.tag())) { log(format!("capture failed: {e}")); }
                log(format!("selftest: {} frames; rendered {rendered}", G.with(|g| g.frames.get())));
                G.with(|g| g.exit.set(if rendered { 0 } else { 1 }));
                slint::quit_event_loop().ok();
            });
        }
    }

    /// GDI BitBlt of the screen under the window (plus a margin), so the PNG shows the desktop through any transparency.
    fn capture(hwnd: HWND, name: &str) -> Result<(), String> {
        const M: i32 = 24;
        let mut r: RECT = unsafe { zeroed() };
        unsafe { GetWindowRect(hwnd, &mut r) };
        let (ww, wh) = (r.right - r.left, r.bottom - r.top);
        let (x0, y0, w, h) = (r.left - M, r.top - M, ww + 2 * M, wh + 2 * M);
        let mut buf = vec![0u8; (w * h * 4) as usize];
        unsafe {
            let sdc = GetDC(null_mut());
            let mdc = CreateCompatibleDC(sdc);
            let bmp = CreateCompatibleBitmap(sdc, w, h);
            let old = SelectObject(mdc, bmp);
            let blt = BitBlt(mdc, 0, 0, w, h, sdc, x0, y0, SRCCOPY | CAPTUREBLT);
            let mut bi: BITMAPINFO = zeroed();
            bi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            bi.bmiHeader.biWidth = w;
            bi.bmiHeader.biHeight = -h; // top-down
            bi.bmiHeader.biPlanes = 1;
            bi.bmiHeader.biBitCount = 32;
            bi.bmiHeader.biCompression = BI_RGB;
            let lines = GetDIBits(mdc, bmp, 0, h as u32, buf.as_mut_ptr() as *mut c_void, &mut bi, DIB_RGB_COLORS);
            SelectObject(mdc, old);
            DeleteObject(bmp);
            DeleteDC(mdc);
            ReleaseDC(null_mut(), sdc);
            log(format!("capture ({x0},{y0}) {w}x{h}: BitBlt -> {blt}, GetDIBits -> {lines} lines"));
            if blt == 0 || lines == 0 { return Err("GDI capture failed".into()); }
        }
        let px = |x: i32, y: i32| { let i = ((y * w + x) * 4) as usize; [buf[i + 2], buf[i + 1], buf[i]] };
        let close = |a: [u8; 3], b: [u8; 3]| a.iter().zip(b).all(|(p, q)| p.abs_diff(q) <= 24);
        let scale = unsafe { GetDpiForWindow(hwnd) } as i32 * 1000 / 96;
        let (corner, outside) = (px(M + 2, M + 2), px(M - 6, M + 2));
        let card = px(M + ww - 40 * scale / 1000, M + wh - 40 * scale / 1000);
        log(format!("  window corner (2,2) {corner:?}; desktop just outside {outside:?}; corner looks transparent: {}; corner is black: {}",
            close(corner, outside), corner == [0, 0, 0]));
        log(format!("  card pixel near bottom-right {card:?} (opaque card is [38, 39, 43]); card shows: {}", close(card, [38, 39, 43])));
        let rgb: Vec<u8> = buf.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]).collect();
        let path = next_to_exe(name);
        let file = std::fs::File::create(&path).map_err(|e| e.to_string())?;
        let mut enc = png::Encoder::new(std::io::BufWriter::new(file), w as u32, h as u32);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header().and_then(|mut wr| wr.write_image_data(&rgb)).map_err(|e| e.to_string())?;
        log(format!("  wrote {}", path.display()));
        Ok(())
    }

    fn register_hotkey() -> Option<global_hotkey::GlobalHotKeyManager> {
        use global_hotkey::hotkey::{Code, HotKey, Modifiers};
        use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
        let m = match GlobalHotKeyManager::new() {
            Ok(m) => m,
            Err(e) => { log(format!("GlobalHotKeyManager::new failed: {e}")); status("\nHotkey manager FAILED: see log."); return None; }
        };
        match m.register(HotKey::new(Some(Modifiers::CONTROL | Modifiers::SHIFT), Code::Space)) {
            Ok(()) => log("hotkey Ctrl+Shift+Space registered"),
            Err(e) => { log(format!("hotkey registration failed: {e}")); status("\nHotkey Ctrl+Shift+Space FAILED to register: see log."); }
        }
        // Runs inside the WM_HOTKEY window procedure on this (the UI) thread; act on the next event loop turn.
        GlobalHotKeyEvent::set_event_handler(Some(|e: GlobalHotKeyEvent| {
            if e.state == HotKeyState::Pressed {
                log("WM_HOTKEY: Ctrl+Shift+Space pressed");
                let _ = slint::invoke_from_event_loop(toggle);
            }
        }));
        Some(m)
    }

    pub fn run() -> i32 {
        let o = parse();
        log(format!("=== win-panel-spike {} | args {:?} | Windows {} | SLINT_WGPU_CPU={:?} WGPU_BACKEND={:?}",
            env!("CARGO_PKG_VERSION"), std::env::args().skip(1).collect::<Vec<_>>(), os_build(),
            std::env::var("SLINT_WGPU_CPU").ok(), std::env::var("WGPU_BACKEND").ok()));
        std::panic::set_hook(Box::new(|p| log(format!("PANIC: {p}"))));
        if o.selftest {
            std::thread::spawn(|| {
                std::thread::sleep(Duration::from_secs(30));
                log("selftest watchdog: no result after 30 s, exiting 3");
                std::process::exit(3);
            });
        }
        if let Err(e) = select(&o) { log(format!("BackendSelector::select failed: {e}")); return 2; }
        let ui = match Panel::new() { Ok(u) => u, Err(e) => { log(format!("Panel::new failed: {e}")); return 2; } };
        G.with(|g| { *g.ui.borrow_mut() = ui.as_weak(); g.opts.set(Some(o)); });
        ui.set_acrylic(o.acrylic);
        status(&format!("Ctrl+Shift+Space shows/hides · Esc hides · Ctrl+Q quits (while focused)\nMode {}{} · log next to the exe",
            o.tag(), if o.selftest { " · selftest" } else { "" }));

        let w = ui.as_weak();
        let notifier = ui.window().set_rendering_notifier(move |state, api| match state {
            RenderingState::RenderingSetup => {
                let d = describe(api);
                log(format!("RenderingSetup: {d}"));
                let w = w.clone();
                let mode = G.with(|g| g.opts.get()).map(|o| o.tag()).unwrap_or_default();
                Timer::single_shot(Duration::ZERO, move || {
                    if let Some(ui) = w.upgrade() { ui.set_info(format!("Mode {mode}\n{d}").into()); }
                });
            }
            RenderingState::AfterRendering => {
                if G.with(|g| g.frames.replace(g.frames.get() + 1)) == 0 { log("first frame rendered"); }
            }
            RenderingState::RenderingTeardown => log("RenderingTeardown"),
            _ => {}
        });
        if let Err(e) = notifier { log(format!("set_rendering_notifier failed: {e:?}")); }

        ui.window().on_winit_window_event(|_, e| {
            if let winit::event::WindowEvent::Focused(f) = e {
                log(format!("winit Focused({f})"));
                let selftest = G.with(|g| g.opts.get()).is_some_and(|o| o.selftest);
                if !*f && !selftest && G.with(|g| g.shown.get()) {
                    Timer::single_shot(Duration::ZERO, || hide("deactivated", false));
                }
            }
            EventResult::Propagate
        });
        ui.on_escape(|| hide("Esc", true));
        ui.on_quit(|| { log("Ctrl+Q: quit"); slint::quit_event_loop().ok(); });

        let _hotkey = if o.selftest { None } else { register_hotkey() };
        ui.window().set_position(slint::PhysicalPosition::new(-20000, -20000)); // created off screen; restyled, then placed
        if let Err(e) = ui.show() { log(format!("show failed: {e}")); return 2; }
        let w = ui.as_weak();
        Timer::single_shot(Duration::ZERO, move || init_host(w, o, 0));
        let r = slint::run_event_loop_until_quit();
        let frames = G.with(|g| g.frames.get());
        log(format!("event loop ended: {r:?}; {frames} frames"));
        if r.is_err() { return 2; }
        if o.selftest { G.with(|g| g.exit.get()) } else { 0 }
    }
}
