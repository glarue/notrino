//! An experiment: can Windows' compositor hold a window's picture to the window's bottom edge, so that a panel that
//! grows upward shows no wrong frame, whichever of the new rect and the new picture lands first?
//!
//! `Dcomp` puts the swap chain on screen as GPUI does (a DirectComposition visual at the window's top-left). `Anchored`
//! hands the same swap chain to a `Windows.UI.Composition` brush that isn't stretched and is aligned to one edge of a
//! visual as large as the window. Each runs with the two in a race, and with one held back for three frames on purpose.
//!
//! No GPUI here: a bare window, D3D11, and a reader of the screen (as `notrino-gpui`'s `win_resize`). Runs only with
//! `NOTRINO_SCREEN_TESTS=1`.
#[cfg(not(windows))]
fn main() {
    println!("win_anchor: Windows only, nothing to do here");
}

#[cfg(windows)]
fn main() -> windows::core::Result<()> {
    win::main()
}

#[cfg(windows)]
mod win {
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use windows::core::{w, Interface, Result};
    use windows::Win32::Foundation::{COLORREF, HMODULE, HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
    use windows::Win32::Graphics::Direct3D11::*;
    use windows::Win32::Graphics::DirectComposition::*;
    use windows::Win32::Graphics::Dwm::DwmFlush;
    use windows::Win32::Graphics::Dxgi::Common::*;
    use windows::Win32::Graphics::Dxgi::*;
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::System::WinRT::Composition::{ICompositorDesktopInterop, ICompositorInterop};
    use windows::Win32::System::WinRT::{
        CreateDispatcherQueueController, DispatcherQueueOptions, DQTAT_COM_STA, DQTYPE_THREAD_CURRENT,
    };
    use windows::Win32::UI::WindowsAndMessaging::*;
    use windows::System::DispatcherQueueController;
    use windows::UI::Composition::Desktop::DesktopWindowTarget;
    use windows::UI::Composition::{CompositionStretch, CompositionSurfaceBrush, Compositor, SpriteVisual};
    use windows_numerics::Vector2;

    const W: i32 = 640;
    const BASE: i32 = 220;
    const GROW: i32 = 200;
    const TALL: i32 = BASE + GROW;
    /// The card's top-left corner on the screen; the window grows `GROW` above it or below.
    const CARD: (i32, i32) = (100, 260);
    /// What the reader reads: the card, and the room above and below.
    const SEEN: i32 = GROW + BASE + GROW;

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Way {
        Dcomp,
        Anchored,
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Order {
        /// The rect, then the picture at once: they race.
        RectThenPicture,
        PictureThenRect,
        /// The rect; the picture three frames later. What lies between is on the screen for sure.
        RectHeld,
        PictureHeld,
    }

    /// The edge that moves.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Side {
        Up,
        Down,
    }

    unsafe extern "system" fn proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        unsafe { DefWindowProcW(hwnd, msg, w, l) }
    }

    fn window(ex: WINDOW_EX_STYLE, brush: HBRUSH, class: windows::core::PCWSTR, r: RECT) -> Result<HWND> {
        unsafe {
            let wc = WNDCLASSW { lpfnWndProc: Some(proc), hbrBackground: brush, lpszClassName: class, ..Default::default() };
            assert!(RegisterClassW(&wc) != 0, "RegisterClassW");
            let hwnd = CreateWindowExW(
                ex | WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                class,
                w!(""),
                WS_POPUP,
                r.left,
                r.top,
                r.right - r.left,
                r.bottom - r.top,
                None,
                None,
                None,
                None,
            )?;
            SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW)?;
            Ok(hwnd)
        }
    }

    /// Runs the thread's messages for `ms` (the compositor commits from there).
    fn pump(ms: u64) {
        let until = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < until {
            let mut m = MSG::default();
            while unsafe { PeekMessageW(&mut m, None, 0, 0, PM_REMOVE) }.as_bool() {
                unsafe { DispatchMessageW(&m) };
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn frames(n: usize) {
        for _ in 0..n {
            let _ = unsafe { DwmFlush() };
        }
    }

    struct Gpu {
        device: ID3D11Device,
        context: ID3D11DeviceContext1,
        factory: IDXGIFactory2,
    }

    impl Gpu {
        fn new() -> Result<Gpu> {
            for kind in [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP] {
                let (mut device, mut context) = (None, None);
                let made = unsafe {
                    D3D11CreateDevice(
                        None,
                        kind,
                        HMODULE::default(),
                        D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                        None,
                        D3D11_SDK_VERSION,
                        Some(&mut device),
                        None,
                        Some(&mut context),
                    )
                };
                if let (Ok(()), Some(device), Some(context)) = (made, device, context) {
                    println!("win_anchor: driver {kind:?}");
                    let context = context.cast()?;
                    return Ok(Gpu { device, context, factory: unsafe { CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))? } });
                }
            }
            panic!("no D3D11 device");
        }

        /// As `gpui_renderer_d3d11`'s `create_swap_chain_for_composition`.
        fn swap_chain(&self, h: i32) -> Result<IDXGISwapChain1> {
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: W as u32,
                Height: h as u32,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 3,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                ..Default::default()
            };
            unsafe { self.factory.CreateSwapChainForComposition(&self.device, &desc, None) }
        }
    }

    /// What holds the swap chain on the window; dropped with it.
    #[allow(dead_code)]
    enum Shown {
        Dcomp(IDCompositionDevice, IDCompositionTarget, IDCompositionVisual),
        Anchored { compositor: Compositor, target: DesktopWindowTarget, visual: SpriteVisual, brush: CompositionSurfaceBrush },
    }

    struct Panel<'a> {
        gpu: &'a Gpu,
        hwnd: HWND,
        chain: IDXGISwapChain1,
        shown: Shown,
        side: Side,
    }

    impl Panel<'_> {
        fn new(gpu: &Gpu, way: Way, class: windows::core::PCWSTR) -> Result<Panel<'_>> {
            let r = RECT { left: CARD.0, top: CARD.1, right: CARD.0 + W, bottom: CARD.1 + BASE };
            let hwnd = window(WS_EX_NOREDIRECTIONBITMAP, HBRUSH::default(), class, r)?;
            let chain = gpu.swap_chain(BASE)?;
            let t0 = Instant::now();
            let shown = unsafe {
                match way {
                    Way::Dcomp => {
                        let device: IDCompositionDevice = DCompositionCreateDevice(&gpu.device.cast::<IDXGIDevice>()?)?;
                        let target = device.CreateTargetForHwnd(hwnd, false)?;
                        let visual = device.CreateVisual()?;
                        visual.SetContent(&chain)?;
                        target.SetRoot(&visual)?;
                        device.Commit()?;
                        Shown::Dcomp(device, target, visual)
                    }
                    Way::Anchored => {
                        let compositor = Compositor::new()?;
                        let target = compositor.cast::<ICompositorDesktopInterop>()?.CreateDesktopWindowTarget(hwnd, false)?;
                        let surface = compositor.cast::<ICompositorInterop>()?.CreateCompositionSurfaceForSwapChain(&chain)?;
                        let brush = compositor.CreateSurfaceBrushWithSurface(&surface)?;
                        brush.SetStretch(CompositionStretch::None)?;
                        brush.SetHorizontalAlignmentRatio(0.0)?;
                        brush.SetVerticalAlignmentRatio(1.0)?;
                        let visual = compositor.CreateSpriteVisual()?;
                        visual.SetRelativeSizeAdjustment(Vector2 { X: 1.0, Y: 1.0 })?;
                        visual.SetBrush(&brush)?;
                        target.SetRoot(&visual)?;
                        Shown::Anchored { compositor, target, visual, brush }
                    }
                }
            };
            println!("win_anchor {way:?}: set up in {:.1} ms", t0.elapsed().as_secs_f64() * 1000.0);
            let panel = Panel { gpu, hwnd, chain, shown, side: Side::Up };
            panel.picture(false)?;
            pump(600);
            Ok(panel)
        }

        /// The edge that stays is the picture's from here on. Asked at rest, when picture and window are the same size.
        fn hold(&mut self, side: Side) -> Result<()> {
            self.side = side;
            if let Shown::Anchored { brush, .. } = &self.shown {
                brush.SetVerticalAlignmentRatio(if side == Side::Up { 1.0 } else { 0.0 })?;
            }
            Ok(())
        }

        fn rect(&self, grown: bool) -> Result<()> {
            let (h, up) = if grown { (TALL, if self.side == Side::Up { GROW } else { 0 }) } else { (BASE, 0) };
            unsafe { SetWindowPos(self.hwnd, None, CARD.0, CARD.1 - up, W, h, SWP_NOACTIVATE | SWP_NOZORDER) }
        }

        fn size(&self, grown: bool) -> Result<()> {
            let h = if grown { TALL } else { BASE };
            unsafe {
                self.gpu.context.ClearState();
                self.gpu.context.Flush();
                self.chain.ResizeBuffers(0, W as u32, h as u32, DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(0))
            }
        }

        /// The card (green, with ten 1 px dark lines at its middle) and, grown, the blue band.
        fn picture(&self, grown: bool) -> Result<()> {
            let (green, blue, dark) = ([0.0, 1.0, 0.0, 1.0], [0.0, 0.0, 1.0, 1.0], [0.0, 0.0, 0.0, 1.0]);
            let top = if grown && self.side == Side::Up { GROW } else { 0 };
            let fill = |view: &ID3D11RenderTargetView, color: [f32; 4], y: i32, h: i32| unsafe {
                self.gpu.context.ClearView(view, &color, Some(&[RECT { left: 0, top: y, right: W, bottom: y + h }]));
            };
            unsafe {
                let back: ID3D11Texture2D = self.chain.GetBuffer(0)?;
                let mut view = None;
                self.gpu.device.CreateRenderTargetView(&back, None, Some(&mut view))?;
                let view = view.expect("a view");
                self.gpu.context.ClearRenderTargetView(&view, &[0.0; 4]);
                if grown {
                    fill(&view, blue, if self.side == Side::Up { 0 } else { BASE }, GROW);
                }
                fill(&view, green, top, BASE);
                for i in 0..10 {
                    fill(&view, dark, top + BASE / 2 + 2 * i, 1);
                }
                self.chain.Present(0, DXGI_PRESENT(0)).ok()
            }
        }

        fn resize(&self, order: Order, grown: bool) -> Result<()> {
            match order {
                Order::RectThenPicture | Order::RectHeld => {
                    self.rect(grown)?;
                    // As GPUI: the buffers at once, the picture later.
                    self.size(grown)?;
                    if order == Order::RectHeld {
                        frames(3);
                    }
                    self.picture(grown)
                }
                Order::PictureThenRect | Order::PictureHeld => {
                    self.size(grown)?;
                    self.picture(grown)?;
                    if order == Order::PictureHeld {
                        frames(3);
                    }
                    self.rect(grown)
                }
            }
        }
    }

    impl Drop for Panel<'_> {
        fn drop(&mut self) {
            let _ = unsafe { DestroyWindow(self.hwnd) };
        }
    }

    /// One look: above the card, its top, its bottom, below it.
    type Look = [char; 4];

    fn name(bgra: u32) -> char {
        match bgra & 0x00ff_ffff {
            0x00ff_00ff => '-',
            0x0000_00ff => 'B',
            0x0000_ff00 => 'G',
            _ => '?',
        }
    }

    fn right(l: Look) -> bool {
        l[1] == 'G' && l[2] == 'G' && matches!((l[0], l[3]), ('-', '-') | ('B', '-') | ('-', 'B'))
    }

    #[derive(Default)]
    struct Seen {
        looks: usize,
        wrong: Vec<(usize, Look)>,
        /// The last look, and whether the ten thin lines were sharp in it.
        last: Option<(Look, bool)>,
    }

    fn read(step: Arc<AtomicUsize>, stop: Arc<AtomicBool>) -> Seen {
        let mut seen = Seen::default();
        unsafe {
            let screen = GetDC(None);
            let mem = CreateCompatibleDC(Some(screen));
            let mut info = BITMAPINFO::default();
            info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            info.bmiHeader.biWidth = 1;
            info.bmiHeader.biHeight = -SEEN;
            info.bmiHeader.biPlanes = 1;
            info.bmiHeader.biBitCount = 32;
            let mut bits = std::ptr::null_mut();
            let dib = CreateDIBSection(Some(mem), &info, DIB_RGB_COLORS, &mut bits, None, 0).expect("CreateDIBSection");
            SelectObject(mem, dib.into());
            let at = |y: i32| bits.cast::<u32>().add(y as usize).read_volatile();
            while !stop.load(Ordering::SeqCst) {
                let n = step.load(Ordering::SeqCst);
                BitBlt(mem, 0, 0, 1, SEEN, Some(screen), CARD.0 + W / 2, CARD.1 - GROW, SRCCOPY).expect("BitBlt");
                let _ = GdiFlush();
                let look = [GROW / 2, GROW + 20, GROW + BASE - 20, GROW + BASE + GROW / 2].map(|y| name(at(y)));
                let sharp = (0..10).all(|i| {
                    let y = GROW + BASE / 2 + 2 * i;
                    at(y) & 0x00ff_ffff == 0 && at(y + 1) & 0x00ff_ffff == 0x0000_ff00
                });
                seen.looks += 1;
                seen.last = Some((look, sharp));
                if !right(look) {
                    seen.wrong.push((n, look));
                }
            }
        }
        seen
    }

    /// `n` resizes, half of them growing; the side they go to changes after every pair when `sides` holds both.
    fn measure(panel: &mut Panel, way: Way, order: Order, sides: &[Side], n: usize) -> Result<usize> {
        let (step, stop) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicBool::new(false)));
        let reader = std::thread::spawn({
            let (step, stop) = (step.clone(), stop.clone());
            move || read(step, stop)
        });
        let t0 = Instant::now();
        for i in 1..=n {
            let grown = i % 2 == 1;
            let side = sides[(i - 1) / 2 % sides.len()];
            if grown && panel.side != side {
                pump(60);
                panel.hold(side)?;
            }
            pump(90 + (i as u64 * 13) % 32);
            step.store(i, Ordering::SeqCst);
            panel.resize(order, grown)?;
        }
        pump(300);
        let took = t0.elapsed();
        stop.store(true, Ordering::SeqCst);
        let seen = reader.join().expect("the reader");
        let mut resizes: Vec<usize> = seen.wrong.iter().map(|w| w.0).collect();
        resizes.dedup();
        let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
        for (at, look) in &seen.wrong {
            let what = if at % 2 == 1 { "grow" } else { "shrink" };
            *kinds.entry(format!("{what} {}", look.iter().collect::<String>())).or_default() += 1;
        }
        println!(
            "win_anchor {way:?} {order:?} {sides:?}: {} of {n} resizes showed a wrong frame; {} looks, one every {:.1} ms; at rest {:?}; wrong looks {kinds:?}",
            resizes.len(),
            seen.looks,
            took.as_secs_f64() * 1000.0 / seen.looks as f64,
            seen.last,
        );
        Ok(resizes.len())
    }

    pub fn main() -> Result<()> {
        if std::env::var_os("NOTRINO_SCREEN_TESTS").is_none() {
            println!("win_anchor: skipped (NOTRINO_SCREEN_TESTS=1 runs it)");
            return Ok(());
        }
        // The compositor wants a dispatcher queue on its thread. It runs from the thread's message loop.
        let options = DispatcherQueueOptions {
            dwSize: size_of::<DispatcherQueueOptions>() as u32,
            threadType: DQTYPE_THREAD_CURRENT,
            apartmentType: DQTAT_COM_STA,
        };
        let _queue: DispatcherQueueController = unsafe { CreateDispatcherQueueController(options)? };
        let magenta = unsafe { CreateSolidBrush(COLORREF(0x00ff_00ff)) };
        window(WINDOW_EX_STYLE(0), magenta, w!("win-anchor-behind"), RECT { left: 0, top: 0, right: 1000, bottom: 740 })?;
        let gpu = Gpu::new()?;
        let mut anchored_wrong = 0;
        for way in [Way::Dcomp, Way::Anchored] {
            let class = if way == Way::Dcomp { w!("win-anchor-dcomp") } else { w!("win-anchor-anchored") };
            let mut panel = Panel::new(&gpu, way, class)?;
            for order in [Order::RectThenPicture, Order::PictureThenRect, Order::RectHeld, Order::PictureHeld] {
                let held = matches!(order, Order::RectHeld | Order::PictureHeld);
                let n = if way == Way::Anchored && !held { 480 } else { 120 };
                let wrong = measure(&mut panel, way, order, &[Side::Up], n)?;
                if way == Way::Anchored {
                    anchored_wrong += wrong;
                }
            }
            if way == Way::Anchored {
                for order in [Order::RectThenPicture, Order::RectHeld, Order::PictureHeld] {
                    anchored_wrong += measure(&mut panel, way, order, &[Side::Up, Side::Down], 120)?;
                }
            }
        }
        assert_eq!(anchored_wrong, 0, "resizes with a wrong frame while the compositor holds the edge");
        Ok(())
    }
}
