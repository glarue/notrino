//! What the screen shows while the panel's window grows and shrinks on Windows, read back from the screen itself.
//!
//! Windows shows a window's new rect and its new picture separately. As released, GPUI pins the picture to the window's
//! top-left corner; the panel grows upward, so a frame composed between the two shows the old picture 200 px out of
//! place, or nothing where the card is. The panel's host holds the picture to the bottom edge instead
//! (`vendor/gpui_renderer_d3d11/NOTRINO-PATCH.md`). The trace can't tell (GPUI painted every frame at the right size
//! either way); this can.
//!
//! A real GPUI window with the panel's native host, over a magenta window: a green card, and a blue band beside it while
//! grown. A thread reads one column of the screen over and over and counts the resizes that showed anything but the card
//! in its place, with or without the band: none may. One run holds the picture to the wrong edge and must show plenty:
//! the reader sees the bug when it is there. Its own `main`: GPUI's loop wants the process's main thread.
//!
//! It covers part of the screen for two minutes, so it runs only when asked: `NOTRINO_SCREEN_TESTS=1` (CI sets it).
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
    use std::collections::{BTreeMap, BTreeSet};
    use std::ptr::{null, null_mut};
    use std::rc::Rc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use gpui::{div, prelude::*, px, rgb, size, AsyncApp, Bounds, Context, Entity, Window};
    use gpui::{WindowBackgroundAppearance, WindowBounds, WindowKind, WindowOptions};
    use gpui_renderer_d3d11::{hold_edge, Edge};
    use notrino_app::placement::Rect;
    use notrino_gpui::panel::host::windows::PanelHost;
    use notrino_gpui::panel::ops::PanelOps;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::Foundation::{HWND, RECT};
    use windows_sys::Win32::Graphics::Dwm::DwmFlush;
    use windows_sys::Win32::Graphics::Gdi::{
        BitBlt, CreateCompatibleDC, CreateDIBSection, CreateSolidBrush, GdiFlush, GetDC, SelectObject, BITMAPINFO,
        BITMAPINFOHEADER, DIB_RGB_COLORS, SRCCOPY,
    };
    use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, GetClientRect, GetWindowRect, RegisterClassW, SetWindowPos, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOZORDER,
        SWP_SHOWWINDOW, WNDCLASSW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
    };

    const W: i32 = 640;
    const BASE: i32 = 220;
    const GROW: i32 = 200;
    const TALL: i32 = BASE + GROW;
    /// The grown window's top-left corner.
    const AT: (i32, i32) = (100, 100);
    /// Taller than any D3D11 texture: GPUI's renderer can't take it, and GPUI rebuilds its graphics device.
    const TOO_TALL: i32 = 17_000;

    /// When the new picture follows the new rect.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Picture {
        /// At GPUI's next frame, as in the app: the two race.
        Next,
        /// Three frames later: what lies between is on the screen for sure.
        Late,
    }

    struct Card {
        grown: bool,
        /// The window grows at its top (the panel), the band above the card; else at its bottom, the band below.
        up: bool,
    }

    impl Render for Card {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let band = || div().flex_none().h(px(GROW as f32)).w_full().bg(rgb(0x0000ff));
            div()
                .size_full()
                .flex()
                .flex_col()
                .when(self.up, |d| d.justify_end())
                .when(self.grown && self.up, |d| d.child(band()))
                .child(div().flex_none().h(px(BASE as f32)).w_full().bg(rgb(0x00ff00)))
                .when(self.grown && !self.up, |d| d.child(band()))
        }
    }

    /// A magenta window behind the panel, so what shows through is known.
    fn backdrop() {
        let class: Vec<u16> = "notrino-win-resize\0".encode_utf16().collect();
        // SAFETY: plain Win32 calls; the class name outlives them, the brush lives as long as the class.
        unsafe {
            let mut wc: WNDCLASSW = std::mem::zeroed();
            wc.lpfnWndProc = Some(DefWindowProcW);
            wc.hbrBackground = CreateSolidBrush(0x00ff_00ff);
            wc.lpszClassName = class.as_ptr();
            assert!(RegisterClassW(&wc) != 0, "RegisterClassW: {}", std::io::Error::last_os_error());
            let ex = WS_EX_TOPMOST | WS_EX_TOOLWINDOW;
            let hwnd = CreateWindowExW(ex, class.as_ptr(), null(), WS_POPUP, 0, 0, 1, 1, null_mut(), null_mut(), null_mut(), null());
            assert!(!hwnd.is_null(), "CreateWindowExW: {}", std::io::Error::last_os_error());
            SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 1000, 700, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        }
    }

    /// What one look at the screen saw at three heights: the band's middle, and the card's rows nearest the band and
    /// farthest from it (so a picture one pixel off shows).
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
        /// The resizes during which the band was there.
        band: BTreeSet<usize>,
        last: Option<Look>,
    }

    /// Reads a column of the screen until `stop`, telling each look apart by the resize under way (`step`).
    fn read(up: bool, step: Arc<AtomicUsize>, stop: Arc<AtomicBool>) -> Seen {
        let mut seen = Seen::default();
        let heights = [GROW / 2, GROW, TALL - 1].map(|y| if up { y } else { TALL - 1 - y });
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
                let look = heights.map(|y| name(bits.add(y as usize).read_volatile()));
                seen.looks += 1;
                seen.last = Some(look);
                if look[0] == 'B' {
                    seen.band.insert(at);
                }
                if !right(look) {
                    seen.wrong.push((at, look));
                }
            }
        }
        seen
    }

    fn rect(up: bool, grown: bool) -> Rect {
        let h = if grown { TALL } else { BASE };
        Rect { x: AT.0, y: if up { AT.1 + TALL - h } else { AT.1 }, w: W, h }
    }

    async fn sleep(ms: u64, cx: &AsyncApp) {
        cx.background_executor().timer(Duration::from_millis(ms)).await;
    }

    fn draw(view: &Entity<Card>, up: bool, grown: bool, cx: &mut AsyncApp) {
        view.update(cx, |v, cx| {
            (v.up, v.grown) = (up, grown);
            cx.notify();
        });
    }

    /// A run of resizes, half of them growing.
    struct Run {
        what: &'static str,
        up: bool,
        picture: Picture,
        resizes: usize,
    }

    /// How many of the run's resizes showed a wrong frame. Starts and ends at rest, not grown.
    async fn measure(run: Run, host: &PanelHost, view: &Entity<Card>, cx: &mut AsyncApp) -> usize {
        let Run { what, up, picture, resizes } = run;
        host.resize(rect(up, false));
        draw(view, up, false, cx);
        sleep(600, cx).await;
        let (step, stop) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicBool::new(false)));
        let reader = std::thread::spawn({
            let (step, stop) = (step.clone(), stop.clone());
            move || read(up, step, stop)
        });
        let t0 = Instant::now();
        for i in 1..=resizes {
            // A press comes at any point of a frame: the waits differ by a few ms, 90 to 121.
            sleep(90 + (i as u64 * 13) % 32, cx).await;
            step.store(i, Ordering::SeqCst);
            let grown = i % 2 == 1;
            host.resize(rect(up, grown));
            if picture == Picture::Late {
                for _ in 0..3 {
                    // SAFETY: waits for DWM's next frame, nothing more.
                    unsafe { DwmFlush() };
                }
            }
            draw(view, up, grown, cx);
        }
        sleep(300, cx).await;
        let took = t0.elapsed();
        stop.store(true, Ordering::SeqCst);
        let seen = reader.join().expect("the reader");
        let mut wrong: Vec<usize> = seen.wrong.iter().map(|w| w.0).collect();
        wrong.dedup();
        let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
        for (at, look) in &seen.wrong {
            let way = if at % 2 == 1 { "grow" } else { "shrink" };
            *kinds.entry(format!("{way} {}", look.iter().collect::<String>())).or_default() += 1;
        }
        let grown = seen.band.iter().filter(|i| *i % 2 == 1).count();
        println!(
            "win_resize {what}, picture {picture:?}: {} of {resizes} resizes showed a wrong frame; the band seen in {grown} of {} grows; {} looks, one every {:.1} ms; wrong looks {kinds:?}",
            wrong.len(),
            resizes / 2,
            seen.looks,
            took.as_secs_f64() * 1000.0 / seen.looks as f64,
        );
        assert_eq!(seen.last, Some(['-', 'G', 'G']), "{what}: at rest the card is alone in its place");
        // A look may miss a grow or two when the runner stalls; a window or a picture that didn't follow misses them all.
        assert!(grown * 10 >= resizes / 2 * 9, "{what}: the band was seen in only {grown} grows");
        wrong.len()
    }

    /// Makes GPUI give the window a new graphics device by the way it takes when Windows removes one: a size its renderer
    /// can't take, and at once the old one again. GPUI's frame thread sees the failure and starts over. (The old device
    /// still works here, so GPUI's first try succeeds: its retries aren't covered.)
    async fn lose_the_device(hwnd: HWND, host: &PanelHost, cx: &mut AsyncApp) {
        // DIAGNOSIS: which size gets through to the renderer.
        for (w, h) in [(W, TOO_TALL), (TOO_TALL, BASE), (W, 32_000), (W, 60_000)] {
            let (mut frame, mut client) = (RECT { left: 0, top: 0, right: 0, bottom: 0 }, RECT { left: 0, top: 0, right: 0, bottom: 0 });
            // SAFETY: GPUI's live window, on its thread, outside any GPUI update.
            let ok = unsafe {
                let ok = SetWindowPos(hwnd, null_mut(), AT.0, AT.1, w, h, SWP_NOACTIVATE | SWP_NOZORDER);
                GetWindowRect(hwnd, &mut frame);
                GetClientRect(hwnd, &mut client);
                ok
            };
            println!(
                "win_resize asked {w}x{h}: ok {ok}, window {}x{}, client {}x{}, last error {}",
                frame.right - frame.left,
                frame.bottom - frame.top,
                client.right,
                client.bottom,
                std::io::Error::last_os_error(),
            );
            host.resize(rect(true, false));
            sleep(2000, cx).await;
            println!("win_resize devices rebuilt so far: {}", logger::rebuilt());
        }
        let t0 = Instant::now();
        while logger::rebuilt() == 0 && t0.elapsed() < Duration::from_secs(20) {
            sleep(100, cx).await;
        }
        assert_eq!(logger::rebuilt(), 1, "GPUI rebuilt its graphics device once");
        // The windows get it after that, and a new frame 200 ms later.
        sleep(1500, cx).await;
    }

    pub fn main() {
        if std::env::var_os("NOTRINO_SCREEN_TESTS").is_none() {
            println!("win_resize: skipped (NOTRINO_SCREEN_TESTS=1 runs it)");
            return;
        }
        logger::install();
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
                let view = cx.new(|_| Card { grown: false, up: true });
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
                host.show_at(rect(true, false));
                // SAFETY: a plain query.
                assert_eq!(unsafe { GetDpiForWindow(hwnd) }, 96, "the rects here are pixels: 100 % scaling only");

                let run = |what, up, picture, resizes| Run { what, up, picture, resizes };
                let mut wrong = 0;
                wrong += measure(run("panel", true, Picture::Next, 480), &host, &view, cx).await;
                wrong += measure(run("panel", true, Picture::Late, 120), &host, &view, cx).await;

                // GPUI's own edge, every other window's. It is the wrong one for the panel, and the reader must see that...
                hold_edge(hwnd as isize, Edge::Top).expect("a window with a picture");
                let shown = measure(run("held to the wrong edge", true, Picture::Late, 20), &host, &view, cx).await;
                assert!(shown > 10, "the bug is there, and only {shown} of 20 resizes showed it: the reader is blind");
                // ... and the right one for a window that grows at its bottom.
                wrong += measure(run("held to its top", false, Picture::Late, 120), &host, &view, cx).await;

                // The panel's edge again, and a new graphics device under it.
                hold_edge(hwnd as isize, Edge::Bottom).expect("a window with a picture");
                assert_eq!(logger::rebuilt(), 0, "the device is GPUI's first");
                lose_the_device(hwnd, &host, cx).await;
                wrong += measure(run("panel, new device", true, Picture::Late, 120), &host, &view, cx).await;

                assert_eq!(wrong, 0, "resizes with a wrong frame");
                assert!(hold_edge(0, Edge::Top).is_err(), "no such window");
                println!("win_resize: ok");
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
    }

    /// Prints warnings and errors, and counts the graphics devices GPUI rebuilt (only its log says so).
    mod logger {
        use std::sync::atomic::{AtomicUsize, Ordering};

        use log::{Level, LevelFilter, Log, Metadata, Record};

        static REBUILT: AtomicUsize = AtomicUsize::new(0);

        struct Logger;

        impl Log for Logger {
            fn enabled(&self, _: &Metadata) -> bool {
                true
            }

            fn log(&self, record: &Record) {
                let text = record.args().to_string();
                if text == "DirectX devices successfully recreated." {
                    REBUILT.fetch_add(1, Ordering::SeqCst);
                }
                if record.level() <= Level::Info {
                    println!("{}: {text}", record.level());
                }
            }

            fn flush(&self) {}
        }

        pub fn install() {
            log::set_logger(&Logger).expect("the first logger");
            log::set_max_level(LevelFilter::Info);
        }

        pub fn rebuilt() -> usize {
            REBUILT.load(Ordering::SeqCst)
        }
    }
}
