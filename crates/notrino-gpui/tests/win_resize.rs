//! What the screen shows while the panel's window grows and shrinks on Windows, and as it is shown, read back from the
//! screen itself.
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
//! the reader sees the bug when it is there. Then the same window hidden and shown again with another card (`shows`): no
//! show may begin with the last one's. At the end, GPUI's renderer alone on a window that gets a new graphics device.
//! Its own `main`: GPUI's loop wants the process's main thread.
//!
//! It covers part of the screen for a little over two minutes, so it runs only when asked: `NOTRINO_SCREEN_TESTS=1` (CI sets it).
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

    use gpui::{div, prelude::*, px, rgb, size, AsyncApp, Bounds, Context, DevicePixels, Entity, Scene, Window};
    use gpui::{WindowBackgroundAppearance, WindowBounds, WindowKind, WindowOptions};
    use gpui_renderer_d3d11::{hold_edge, D3D11Session, Edge, FontRenderingParams};
    use notrino_app::placement::Rect;
    use notrino_gpui::panel::host::windows::PanelHost;
    use notrino_gpui::panel::ops::PanelOps;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::Graphics::Dwm::DwmFlush;
    use windows_sys::Win32::Graphics::Gdi::{
        BitBlt, CreateCompatibleDC, CreateDIBSection, CreateSolidBrush, GdiFlush, GetDC, SelectObject, BITMAPINFO,
        BITMAPINFOHEADER, DIB_RGB_COLORS, HBRUSH, HDC, SRCCOPY,
    };
    use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassW, SetWindowPos, HWND_TOPMOST, SWP_NOACTIVATE,
        HWND_TOP, SWP_NOZORDER, SWP_SHOWWINDOW, WINDOW_EX_STYLE, WNDCLASSW, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW,
        WS_EX_TOPMOST, WS_POPUP,
    };

    const W: i32 = 640;
    const BASE: i32 = 220;
    const GROW: i32 = 200;
    const TALL: i32 = BASE + GROW;
    /// The grown window's top-left corner.
    const AT: (i32, i32) = (100, 100);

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
        /// Red in place of green: every other show's (`shows`).
        red: bool,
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
                .child(div().flex_none().h(px(BASE as f32)).w_full().bg(rgb(if self.red { 0xff0000 } else { 0x00ff00 })))
                .when(self.grown && !self.up, |d| d.child(band()))
        }
    }

    /// A plain window in front of the others, not active.
    fn window(class: &str, ex: WINDOW_EX_STYLE, brush: HBRUSH, r: Rect) -> HWND {
        let class: Vec<u16> = class.encode_utf16().collect();
        // SAFETY: plain Win32 calls; the class name outlives them, the brush lives as long as the class.
        unsafe {
            let mut wc: WNDCLASSW = std::mem::zeroed();
            wc.lpfnWndProc = Some(DefWindowProcW);
            wc.hbrBackground = brush;
            wc.lpszClassName = class.as_ptr();
            assert!(RegisterClassW(&wc) != 0, "RegisterClassW: {}", std::io::Error::last_os_error());
            let ex = ex | WS_EX_TOPMOST | WS_EX_TOOLWINDOW;
            let hwnd = CreateWindowExW(ex, class.as_ptr(), null(), WS_POPUP, 0, 0, 1, 1, null_mut(), null_mut(), null_mut(), null());
            assert!(!hwnd.is_null(), "CreateWindowExW: {}", std::io::Error::last_os_error());
            SetWindowPos(hwnd, HWND_TOPMOST, r.x, r.y, r.w, r.h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
            hwnd
        }
    }

    fn set_rect(hwnd: HWND, r: Rect) {
        // SAFETY: this thread's live window.
        unsafe { SetWindowPos(hwnd, null_mut(), r.x, r.y, r.w, r.h, SWP_NOACTIVATE | SWP_NOZORDER) };
    }

    /// A magenta window behind the panel, so what shows through is known.
    fn backdrop() {
        // SAFETY: a brush for the class to keep.
        let magenta = unsafe { CreateSolidBrush(0x00ff_00ff) };
        window("notrino-win-resize\0", 0, magenta, Rect { x: 0, y: 0, w: 1000, h: 700 });
    }

    /// What one look at the screen saw at three heights: the band's middle, and the card's rows nearest the band and
    /// farthest from it (so a picture one pixel off shows).
    type Look = [char; 3];

    fn name(bgra: u32) -> char {
        match bgra & 0x00ff_ffff {
            0x00ff_00ff => '-', // the backdrop: nothing of the panel there
            0x0000_00ff => 'B',
            0x0000_ff00 => 'G',
            0x00ff_0000 => 'R', // the other show's card
            0x00ff_ffff => 'W', // `new_device`'s picture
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

    /// Looks at one column of the screen, `TALL` px of it, through the middle of the windows here.
    struct Eye {
        screen: HDC,
        mem: HDC,
        /// `TALL` 32-bit pixels, the bitmap in `mem`.
        bits: *const u32,
    }

    impl Eye {
        fn open() -> Eye {
            // SAFETY: GDI calls on DCs and a bitmap this thread makes and keeps.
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
                Eye { screen, mem, bits: bits.cast() }
            }
        }

        fn look(&self, up: bool) -> Look {
            // SAFETY: as `open`; every row is under `TALL`.
            unsafe {
                BitBlt(self.mem, 0, 0, 1, TALL, self.screen, AT.0 + W / 2, AT.1, SRCCOPY);
                GdiFlush();
                [GROW / 2, GROW, TALL - 1]
                    .map(|y| if up { y } else { TALL - 1 - y })
                    .map(|y| name(self.bits.add(y as usize).read_volatile()))
            }
        }
    }

    /// Looks over and over until `stop`, telling each look apart by the resize under way (`step`).
    fn read(up: bool, step: Arc<AtomicUsize>, stop: Arc<AtomicBool>) -> Seen {
        let mut seen = Seen::default();
        let eye = Eye::open();
        while !stop.load(Ordering::SeqCst) {
            let at = step.load(Ordering::SeqCst);
            let look = eye.look(up);
            seen.looks += 1;
            seen.last = Some(look);
            if look[0] == 'B' {
                seen.band.insert(at);
            }
            if !right(look) {
                seen.wrong.push((at, look));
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

    /// How a hidden panel is shown.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Showing {
        /// By its host.
        Host,
        /// By one `SetWindowPos`, as the host did it at first: GPUI isn't told that the window appears.
        Bare,
    }

    /// Waits until the screen shows `want`, the message loop running meanwhile: 2 s and more, so a runner that stalls
    /// fails nothing.
    async fn until(eye: &Eye, want: Look, what: &str, cx: &AsyncApp) {
        for _ in 0..200 {
            if eye.look(true) == want {
                return;
            }
            sleep(10, cx).await;
        }
        panic!("{what}: the screen shows {}, not {}", eye.look(true).iter().collect::<String>(), want.iter().collect::<String>());
    }

    /// From when this returns, every look of the reader counts for show `i` (0: for none).
    async fn count_for(i: usize, step: &AtomicUsize, looked: &AtomicUsize, cx: &AsyncApp) {
        step.store(i, Ordering::SeqCst);
        for n in 0..1000 {
            if looked.load(Ordering::SeqCst) == i {
                return;
            }
            sleep(3 + (i as u64 * 5 + n) % 14, cx).await;
        }
        panic!("the reader has stopped looking");
    }

    /// Hides the panel, gives its card the other color while it is hidden and shows it, `times` over; every other pair of
    /// the host's shows comes after a grown panel. How many shows had anything of the last one on the screen, at any
    /// look. The host's must get the new card up before the message loop runs again: GPUI can only have drawn it inside
    /// the show. How soon doesn't matter.
    async fn shows(showing: Showing, times: usize, hwnd: HWND, host: &PanelHost, view: &Entity<Card>, cx: &mut AsyncApp) -> usize {
        let at = rect(true, false);
        // The card of show `i`, and so of every other one.
        let card = |i: usize| if i % 2 == 1 { 'R' } else { 'G' };
        // The show that looks count for, and the one the reader's last look did.
        let (step, looked) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let stop = Arc::new(AtomicBool::new(false));
        let reader = std::thread::spawn({
            let (step, looked, stop) = (step.clone(), looked.clone(), stop.clone());
            move || {
                let (eye, mut looks) = (Eye::open(), Vec::new());
                while !stop.load(Ordering::SeqCst) {
                    let at = step.load(Ordering::SeqCst);
                    looks.push((at, eye.look(true)));
                    looked.store(at, Ordering::SeqCst);
                }
                looks
            }
        });
        let eye = Eye::open();
        let mut mine = Vec::new();
        let mut slowest = Duration::ZERO;
        for i in 1..=times {
            count_for(0, &step, &looked, cx).await;
            if showing == Showing::Host && i % 4 >= 2 {
                host.resize(rect(true, true));
                draw(view, true, true, cx);
                until(&eye, ['B', card(i - 1), card(i - 1)], "the panel grown before a hide", cx).await;
            }
            host.hide();
            until(&eye, ['-'; 3], "the panel hidden", cx).await;
            // The last show is gone from the screen.
            count_for(i, &step, &looked, cx).await;
            view.update(cx, |v, cx| {
                (v.red, v.grown) = (card(i) == 'R', false);
                cx.notify();
            });
            let new = ['-', card(i), card(i)];
            match showing {
                Showing::Host => {
                    let t0 = Instant::now();
                    host.show_at(at);
                    // No `await` here: the message loop, and with it GPUI's next frame, waits for the new card.
                    loop {
                        let look = eye.look(true);
                        mine.push((i, look));
                        if look == new {
                            break;
                        }
                        assert!(t0.elapsed() < Duration::from_secs(1), "show {i}: the new card wasn't drawn inside the show: {look:?}");
                    }
                    slowest = slowest.max(t0.elapsed());
                }
                Showing::Bare => {
                    // SAFETY: this thread's live window, outside any GPUI update; then waits for DWM's next frames.
                    unsafe {
                        SetWindowPos(hwnd, HWND_TOP, at.x, at.y, at.w, at.h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
                        for _ in 0..3 {
                            DwmFlush();
                        }
                    }
                    mine.push((i, eye.look(true)));
                    until(&eye, new, "the new card at GPUI's next frame", cx).await;
                }
            }
            sleep(30, cx).await;
        }
        stop.store(true, Ordering::SeqCst);
        let looks = reader.join().expect("the reader");
        // The last show's card, or its band.
        let last = |i: usize, l: &Look| i > 0 && (l.contains(&card(i - 1)) || l.contains(&'B'));
        let old: BTreeSet<usize> = looks.iter().chain(&mine).filter(|(i, l)| last(*i, l)).map(|(i, _)| *i).collect();
        println!(
            "win_resize shown by {showing:?}: {} of {times} shows had the last one on the screen; {} looks; the new card up within {:.0} ms (the host's)",
            old.len(),
            looks.len() + mine.len(),
            slowest.as_secs_f64() * 1000.0,
        );
        old.len()
    }

    /// A window on a new graphics device, given to it as GPUI does when Windows takes the old one away: by the renderer's
    /// `recover_renderer`. The picture comes back, held to the edge it was held to. On a bare window with GPUI's renderer:
    /// a running GPUI can't be told to lose its device. (GPUI's own retries, when this fails, aren't covered.)
    async fn new_device(cx: &mut AsyncApp) {
        let hwnd = window("notrino-new-device\0", WS_EX_NOREDIRECTIONBITMAP, null_mut(), rect(true, false));
        let fonts = FontRenderingParams {
            gamma_ratios: [0.0; 4],
            grayscale_enhanced_contrast: 0.0,
            subpixel_enhanced_contrast: 0.0,
            is_bgr: false,
        };
        let session = D3D11Session::new(false).expect("a graphics device");
        let mut renderer = session.create_renderer(windows::Win32::Foundation::HWND(hwnd), fonts).expect("a renderer");
        renderer.resize(size(DevicePixels(W), DevicePixels(BASE)));
        hold_edge(hwnd as isize, Edge::Bottom).expect("a window with a picture");
        let eye = Eye::open();
        for device in ["the first device", "a new device"] {
            if device == "a new device" {
                D3D11Session::new(false).expect("another device").recover_renderer(&mut renderer).expect("recovered");
                renderer.mark_drawable();
            }
            // Nothing but a white background, as large as the card.
            renderer.draw(&Scene::default(), WindowBackgroundAppearance::Opaque).expect("drawn");
            // The window grows and the picture doesn't: where it is now shows which edge holds it.
            for grown in [false, true] {
                set_rect(hwnd, rect(true, grown));
                sleep(300, cx).await;
                let look = eye.look(true);
                println!("win_resize {device}, window grown {grown}: {}", look.iter().collect::<String>());
                assert_eq!(look, ['-', 'W', 'W'], "{device}, window grown {grown}");
            }
        }
        drop(renderer);
        // SAFETY: this thread's window, not used again.
        unsafe { DestroyWindow(hwnd) };
        assert!(hold_edge(hwnd as isize, Edge::Top).is_err(), "a closed window has no picture to hold");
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
                // As the panel's (`panel::window_options`): no frame is refused.
                inactive_frame_interval: None,
                low_power_frame_interval: None,
                thermal_frame_interval: None,
                ..Default::default()
            };
            let made = Rc::new(RefCell::new(None));
            let m = made.clone();
            let opening = cx.open_window(options, move |_, cx| {
                let view = cx.new(|_| Card { grown: false, up: true, red: false });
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

                hold_edge(hwnd as isize, Edge::Bottom).expect("a window with a picture");
                host.resize(rect(true, false));
                draw(&view, true, false, cx);
                sleep(300, cx).await;
                let old = shows(Showing::Host, 60, hwnd, &host, &view, cx).await;
                // The way that shows the last picture, which must be seen. It stays for three frames, so a look can miss it
                // only when the runner stalls: more than half is plenty.
                let shown = shows(Showing::Bare, 12, hwnd, &host, &view, cx).await;
                assert!(shown > 6, "the bug is there, and only {shown} of 12 shows had it: the looks are blind");

                assert_eq!(wrong, 0, "resizes with a wrong frame");
                assert_eq!(old, 0, "shows that began with the last one's picture");
                host.hide();
                new_device(cx).await;
                println!("win_resize: ok");
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
    }
}
