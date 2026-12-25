//! What the screen shows while the panel's window grows and shrinks on Windows, read back from the screen itself.
//!
//! Windows shows a window's new rect and its new content separately: DWM moves the window at its next frame, and
//! GPUI's swap chain (a DirectComposition visual anchored to the window's top-left corner) changes when it presents.
//! The panel grows upward, so a frame composed between the two shows the old picture 200 px out of place, or nothing
//! where the window is new. The trace can't see it (GPUI painted every frame at the right size); this can.
//!
//! A real GPUI window with the panel's native host, over a magenta window: a green card, and a blue band above it
//! while grown. A thread reads one column of the screen over and over and counts the resizes that showed anything but
//! the card in its place, with or without the band. Its own `main`: GPUI's loop wants the process's main thread.
//!
//! It covers part of the screen for a minute, so it runs only when asked: `NOTRINO_SCREEN_TESTS=1` (CI sets it).
#[cfg(not(windows))]
fn main() {
    println!("win_resize: Windows only, nothing to do here");
}

#[cfg(windows)]
fn main() {
    win::main()
}

#[cfg(windows)]
mod win {
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::ptr::{null, null_mut};
    use std::rc::Rc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use gpui::{div, prelude::*, px, rgb, size, AsyncApp, Bounds, Context, Entity, MouseButton, Window};
    use gpui::{WindowBackgroundAppearance, WindowBounds, WindowKind, WindowOptions};
    use notrino_app::placement::Rect;
    use notrino_gpui::panel::host::windows::PanelHost;
    use notrino_gpui::panel::ops::PanelOps;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::Graphics::Dwm::DwmFlush;
    use windows_sys::Win32::Graphics::Gdi::{
        BitBlt, CreateCompatibleDC, CreateDIBSection, CreateRectRgn, CreateSolidBrush, GdiFlush, GetDC, RedrawWindow,
        SelectObject, SetWindowRgn, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, RDW_INVALIDATE, RDW_UPDATENOW, SRCCOPY,
    };
    use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_MOUSE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, RegisterClassW, SetCursorPos, SetWindowPos, HWND_TOPMOST, MA_NOACTIVATE,
        SWP_NOACTIVATE, SWP_NOZORDER, SWP_SHOWWINDOW, WM_LBUTTONDOWN, WM_MOUSEACTIVATE, WNDCLASSW, WS_EX_TOOLWINDOW,
        WS_EX_TOPMOST, WS_POPUP,
    };

    const W: i32 = 640;
    const BASE: i32 = 220;
    const GROW: i32 = 200;
    const TALL: i32 = BASE + GROW;
    /// The tall frame's top-left corner.
    const AT: (i32, i32) = (100, 100);
    /// Resizes per way: half grow, half shrink. The tall window gets more: it is the one that must show none.
    const RESIZES: usize = 120;
    const RESIZES_TALL: usize = 480;

    /// How the new rect and the new content are put on the screen.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Way {
        /// The rect; the content at GPUI's next frame (what the port did first).
        Plain,
        /// The content drawn and presented before the call returns.
        AtOnce,
        /// As `AtOnce`, begun right after a frame of DWM's, so both have the longest time to make the next one.
        Timed,
        /// The window keeps its tallest rect, see-through above the card; only its region follows (what takes the mouse).
        Tall,
    }

    struct Card {
        grown: bool,
        /// Left presses the panel's window got.
        presses: usize,
    }

    impl Render for Card {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, _| this.presses += 1))
                .size_full()
                .flex()
                .flex_col()
                .justify_end()
                .when(self.grown, |d| d.child(div().flex_none().h(px(GROW as f32)).w_full().bg(rgb(0x0000ff))))
                .child(div().flex_none().h(px(BASE as f32)).w_full().bg(rgb(0x00ff00)))
        }
    }

    /// Left presses the window behind the panel got.
    static BEHIND: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "system" fn behind(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        match msg {
            // It stays behind the panel when clicked.
            WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
            WM_LBUTTONDOWN => {
                BEHIND.fetch_add(1, Ordering::SeqCst);
                0
            }
            _ => DefWindowProcW(hwnd, msg, w, l),
        }
    }

    /// A magenta window behind the panel, so what shows through is known.
    fn backdrop() {
        let class: Vec<u16> = "notrino-win-resize\0".encode_utf16().collect();
        // SAFETY: plain Win32 calls; the class name outlives them, the brush lives as long as the class.
        unsafe {
            let mut wc: WNDCLASSW = std::mem::zeroed();
            wc.lpfnWndProc = Some(behind);
            wc.hbrBackground = CreateSolidBrush(0x00ff_00ff);
            wc.lpszClassName = class.as_ptr();
            assert!(RegisterClassW(&wc) != 0, "RegisterClassW: {}", std::io::Error::last_os_error());
            let ex = WS_EX_TOPMOST | WS_EX_TOOLWINDOW;
            let hwnd = CreateWindowExW(ex, class.as_ptr(), null(), WS_POPUP, 0, 0, 1, 1, null_mut(), null_mut(), null_mut(), null());
            assert!(!hwnd.is_null(), "CreateWindowExW: {}", std::io::Error::last_os_error());
            SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 1000, 700, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        }
    }

    /// What one look at the screen saw at three heights: in the band, at the card's top and at its bottom.
    type Look = [char; 3];

    fn name(bgra: u32) -> char {
        match bgra & 0x00ff_ffff {
            0x00ff_00ff => '-', // the backdrop: nothing of the panel there
            0x0000_00ff => 'B',
            0x0000_ff00 => 'G',
            _ => '?',
        }
    }

    /// The card where it belongs, with the band or without.
    fn right(l: Look) -> bool {
        l == ['-', 'G', 'G'] || l == ['B', 'G', 'G']
    }

    /// What the reader saw.
    #[derive(Default)]
    struct Seen {
        looks: usize,
        /// The wrong looks: during which resize, what.
        wrong: Vec<(usize, Look)>,
        last: Option<Look>,
    }

    /// Reads a column of the screen until `stop`, telling each look apart by the resize under way (`step`).
    fn read(step: Arc<AtomicUsize>, stop: Arc<AtomicBool>) -> Seen {
        let mut seen = Seen::default();
        // SAFETY: GDI calls on DCs and a bitmap this thread made; `bits` points at TALL 32-bit pixels.
        unsafe {
            let screen = GetDC(null_mut());
            let mem = CreateCompatibleDC(screen);
            let mut info: BITMAPINFO = std::mem::zeroed();
            info.bmiHeader = BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: 1,
                biHeight: -TALL,
                biPlanes: 1,
                biBitCount: 32,
                ..std::mem::zeroed()
            };
            let mut bits = null_mut();
            let dib = CreateDIBSection(mem, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            assert!(!dib.is_null() && !bits.is_null(), "CreateDIBSection");
            SelectObject(mem, dib);
            let bits = bits.cast::<u32>();
            while !stop.load(Ordering::SeqCst) {
                let at = step.load(Ordering::SeqCst);
                BitBlt(mem, 0, 0, 1, TALL, screen, AT.0 + W / 2, AT.1, SRCCOPY);
                GdiFlush();
                let look = [GROW / 2, GROW + 20, TALL - 30].map(|y| name(bits.add(y as usize).read_volatile()));
                seen.looks += 1;
                seen.last = Some(look);
                if !right(look) {
                    seen.wrong.push((at, look));
                }
            }
        }
        seen
    }

    fn rect(grown: bool) -> Rect {
        let h = if grown { TALL } else { BASE };
        Rect { x: AT.0, y: AT.1 + TALL - h, w: W, h }
    }

    fn set_rect(hwnd: HWND, r: Rect) {
        // SAFETY: GPUI's live window, on its thread, outside any GPUI update.
        unsafe { SetWindowPos(hwnd, null_mut(), r.x, r.y, r.w, r.h, SWP_NOACTIVATE | SWP_NOZORDER) };
    }

    /// The part of the tall window that is the panel: the bottom `h`.
    fn set_region(hwnd: HWND, h: i32) {
        // SAFETY: as `set_rect`; Windows owns the region after the call.
        unsafe { SetWindowRgn(hwnd, CreateRectRgn(0, TALL - h, W, TALL), 0) };
    }

    fn draw_now(hwnd: HWND) {
        // SAFETY: as `set_rect`: `WM_PAINT` comes inside the call.
        unsafe { RedrawWindow(hwnd, null(), null_mut(), RDW_INVALIDATE | RDW_UPDATENOW) };
    }

    fn resize(way: Way, hwnd: HWND, grown: bool, draw: impl FnOnce()) {
        let r = rect(grown);
        match way {
            Way::Plain => {
                set_rect(hwnd, r);
                draw();
            }
            Way::AtOnce => {
                set_rect(hwnd, r);
                draw();
                draw_now(hwnd);
            }
            Way::Timed => {
                // SAFETY: waits for DWM's next frame, nothing more.
                unsafe { DwmFlush() };
                set_rect(hwnd, r);
                draw();
                draw_now(hwnd);
            }
            // The region covers the band while anything of it may show: it grows first and shrinks last.
            Way::Tall => {
                if grown {
                    set_region(hwnd, r.h);
                }
                draw();
                draw_now(hwnd);
                if !grown {
                    set_region(hwnd, r.h);
                }
            }
        }
    }

    async fn measure(way: Way, hwnd: HWND, view: &Entity<Card>, cx: &mut AsyncApp) -> usize {
        view.update(cx, |v, cx| {
            v.grown = false;
            cx.notify();
        });
        if way == Way::Tall {
            set_rect(hwnd, rect(true));
            set_region(hwnd, BASE);
        } else {
            // SAFETY: as `set_region`; no region.
            unsafe { SetWindowRgn(hwnd, null_mut(), 0) };
            set_rect(hwnd, rect(false));
        }
        cx.background_executor().timer(Duration::from_millis(600)).await;
        let (step, stop) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicBool::new(false)));
        let reader = std::thread::spawn({
            let (step, stop) = (step.clone(), stop.clone());
            move || read(step, stop)
        });
        let t0 = Instant::now();
        let resizes_asked = if way == Way::Tall { RESIZES_TALL } else { RESIZES };
        for i in 1..=resizes_asked {
            // A press comes at any point of a frame: the waits differ by a few ms, 90 to 121.
            cx.background_executor().timer(Duration::from_millis(90 + (i as u64 * 13) % 32)).await;
            step.store(i, Ordering::SeqCst);
            let grown = i % 2 == 1;
            let mut app = cx.clone();
            resize(way, hwnd, grown, || {
                view.update(&mut app, |v, cx| {
                    v.grown = grown;
                    cx.notify();
                })
            });
        }
        cx.background_executor().timer(Duration::from_millis(300)).await;
        let took = t0.elapsed();
        stop.store(true, Ordering::SeqCst);
        let seen = reader.join().expect("the reader");
        assert_eq!(seen.last, Some(['-', 'G', 'G']), "{way:?}: at rest the card is alone in its place");
        let mut resizes: Vec<usize> = seen.wrong.iter().map(|w| w.0).collect();
        resizes.dedup();
        let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
        for (at, look) in &seen.wrong {
            let what = if at % 2 == 1 { "grow" } else { "shrink" };
            *kinds.entry(format!("{what} {}", look.iter().collect::<String>())).or_default() += 1;
        }
        println!(
            "win_resize {way:?}: {} of {resizes_asked} resizes showed a wrong frame; {} looks, one every {:.1} ms; wrong looks {kinds:?}",
            resizes.len(),
            seen.looks,
            took.as_secs_f64() * 1000.0 / seen.looks as f64,
        );
        resizes.len()
    }

    /// Clicks at `y` px under the tall frame's top, with the real mouse; who got the press: (the panel, the window behind).
    async fn click(y: i32, view: &Entity<Card>, cx: &mut AsyncApp) -> (usize, usize) {
        let before = (view.read_with(cx, |v, _| v.presses), BEHIND.load(Ordering::SeqCst));
        // SAFETY: plain input calls, with one mouse INPUT each.
        unsafe {
            SetCursorPos(AT.0 + W / 2, AT.1 + y);
            for flags in [MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP] {
                let mut input: INPUT = std::mem::zeroed();
                input.r#type = INPUT_MOUSE;
                input.Anonymous.mi.dwFlags = flags;
                SendInput(1, &input, std::mem::size_of::<INPUT>() as i32);
            }
        }
        cx.background_executor().timer(Duration::from_millis(300)).await;
        (view.read_with(cx, |v, _| v.presses) - before.0, BEHIND.load(Ordering::SeqCst) - before.1)
    }

    /// The tall window's see-through part takes no click: the window behind gets it. The card takes its own, and so
    /// does the band once the panel has grown over that place.
    async fn clicks(hwnd: HWND, view: &Entity<Card>, cx: &mut AsyncApp) {
        let mut got = Vec::new();
        for (grown, y) in [(false, GROW + 50), (true, GROW / 2), (false, GROW / 2)] {
            let mut app = cx.clone();
            resize(Way::Tall, hwnd, grown, || {
                view.update(&mut app, |v, cx| {
                    v.grown = grown;
                    cx.notify();
                })
            });
            cx.background_executor().timer(Duration::from_millis(300)).await;
            got.push(click(y, view, cx).await);
        }
        println!("win_resize clicks (panel, behind): card {:?}, band {:?}, above the card {:?}", got[0], got[1], got[2]);
        assert_eq!(got, [(1, 0), (1, 0), (0, 1)]);
    }

    pub fn main() {
        if std::env::var_os("NOTRINO_SCREEN_TESTS").is_none() {
            println!("win_resize: skipped (NOTRINO_SCREEN_TESTS=1 runs it)");
            return;
        }
        gpui_platform::application().run(move |cx| {
            backdrop();
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(W as f32), px(BASE as f32)), cx))),
                titlebar: None,
                focus: false,
                show: false,
                kind: WindowKind::PopUp,
                is_movable: false,
                is_resizable: false,
                is_minimizable: false,
                window_background: WindowBackgroundAppearance::Transparent,
                ..Default::default()
            };
            let made = Rc::new(RefCell::new(None));
            let m = made.clone();
            let opening = cx.open_window(options, move |_, cx| {
                let view = cx.new(|_| Card { grown: false, presses: 0 });
                *m.borrow_mut() = Some(view.clone());
                view
            });
            cx.spawn(async move |cx: &mut AsyncApp| {
                let window = opening.await.expect("the window opens");
                let view = made.borrow_mut().take().expect("its view");
                let handle = window
                    .update(cx, |_, w, _| HasWindowHandle::window_handle(w).map(|h| h.as_raw()))
                    .expect("a live window")
                    .expect("its handle");
                let RawWindowHandle::Win32(h) = handle else { panic!("not a Win32 window") };
                let hwnd = h.hwnd.get() as HWND;
                let host = PanelHost::attach(handle, notrino_core::WindowBehavior::AlwaysOnTop).expect("the panel's host");
                host.show_at(rect(false));
                // SAFETY: a plain query.
                assert_eq!(unsafe { GetDpiForWindow(hwnd) }, 96, "the rects here are pixels: 100 % scaling only");
                for way in [Way::Plain, Way::AtOnce, Way::Timed, Way::Tall] {
                    let wrong = measure(way, hwnd, &view, cx).await;
                    assert!(way != Way::Tall || wrong == 0, "the tall window showed {wrong} wrong frames");
                }
                clicks(hwnd, &view, cx).await;
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
    }
}
