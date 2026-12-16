//! The viewer's GPU seam (`notrino::viewer::gpu`) end to end, on a real window's device. The 11207×4803 panorama,
//! uploaded in strips, draws byte for byte as its buffer does: at fit, at 1:1 across a strip boundary, and turned upright
//! from EXIF orientation 6. It settles at about one copy where the buffer holds two, and leaves no texture behind once
//! it's cleared.
//!
//! It shows a small window for a few seconds, so it runs only when asked, and on macOS only:
//! `MallocLargeCache=0 NOTRINO_GPU_PROBE=1 cargo test -p notrino --test gpu_probe -- --nocapture`.
//! No test harness: the window's event loop needs the main thread.

fn main() {
    #[cfg(target_os = "macos")]
    std::process::exit(probe::run());
    #[cfg(not(target_os = "macos"))]
    println!("gpu_probe: skipped (macOS only)");
}

#[cfg(target_os = "macos")]
mod probe {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{mpsc, Arc, Mutex};
    use std::thread;
    use std::time::{Duration, Instant};

    use notrino::viewer::gpu::{self, GpuHandle, GpuPicture};
    use slint::wgpu_30::wgpu;
    use slint::{ComponentHandle, GraphicsAPI, Image, RenderingState, Rgba8Pixel, SharedPixelBuffer};

    slint::slint! {
        export component Probe inherits Window {
            title: "gpu probe";
            width: 480px;
            height: 300px;
            always-on-top: true;
            background: #202020;
            in property <image> pic;
            in property <bool> crop;
            in property <int> crop-x;
            in property <int> crop-y;
            in property <int> crop-w;
            in property <int> crop-h;
            Image {
                width: 100%;
                height: 100%;
                source: root.pic;
                image-fit: root.crop ? ImageFit.fill : ImageFit.contain;
                source-clip-x: root.crop ? root.crop-x : 0;
                source-clip-y: root.crop ? root.crop-y : 0;
                source-clip-width: root.crop ? root.crop-w : root.pic.width;
                source-clip-height: root.crop ? root.crop-h : root.pic.height;
            }
        }
    }

    /// The panorama.
    const W: u32 = 11207;
    const H: u32 = 4803;
    /// One full-size RGBA copy of it.
    const COPY: f64 = W as f64 * H as f64 * 4.0;
    const MB: f64 = 1024.0 * 1024.0;

    // ---- memory (as tests/decode_memory.rs) ----

    /// `task_vm_info` up to its rev 3 ledgers.
    #[repr(C)]
    #[derive(Default)]
    struct TaskVmInfo {
        virtual_size: u64,
        region_count: i32,
        page_size: i32,
        /// `resident_size` to `compressed_lifetime`.
        sizes: [u64; 16],
        phys_footprint: u64,
        min_address: u64,
        max_address: u64,
        ledger_phys_footprint_peak: i64,
        ledgers: [i64; 20],
    }

    extern "C" {
        static mach_task_self_: u32;
        fn task_info(task: u32, flavor: i32, info: *mut i32, count: *mut u32) -> i32;
    }

    const TASK_VM_INFO: i32 = 22;

    /// The process's physical footprint, bytes.
    fn footprint() -> u64 {
        let mut info = TaskVmInfo::default();
        let mut count = (std::mem::size_of::<TaskVmInfo>() / 4) as u32;
        // SAFETY: `info` is `count` natural_t long, laid out as the kernel's rev 3 `task_vm_info`.
        let kr = unsafe { task_info(mach_task_self_, TASK_VM_INFO, (&mut info as *mut TaskVmInfo).cast(), &mut count) };
        assert_eq!(kr, 0, "task_info");
        info.phys_footprint
    }

    /// Samples the footprint every 200 µs on a thread of its own, keeping the highest since `reset`.
    struct Peak {
        max: Arc<AtomicU64>,
        stop: Arc<AtomicBool>,
    }

    impl Peak {
        fn start() -> Peak {
            let (max, stop) = (Arc::new(AtomicU64::new(footprint())), Arc::new(AtomicBool::new(false)));
            let (m, s) = (max.clone(), stop.clone());
            thread::spawn(move || {
                while !s.load(Ordering::SeqCst) {
                    m.fetch_max(footprint(), Ordering::SeqCst);
                    thread::sleep(Duration::from_micros(200));
                }
            });
            Peak { max, stop }
        }

        fn reset(&self) {
            self.max.store(footprint(), Ordering::SeqCst);
        }

        fn get(&self) -> u64 {
            self.max.load(Ordering::SeqCst).max(footprint())
        }
    }

    impl Drop for Peak {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
        }
    }

    /// `bytes` over `base`, in MB and in copies of the panorama.
    fn over(bytes: u64, base: u64) -> String {
        let d = bytes as f64 - base as f64;
        format!("{:+.1} MB ({:.2} copies)", d / MB, d / COPY)
    }

    // ---- the pictures ----

    /// The panorama's pixel at (`x`, `y`): a gradient with marks like lines of text, so a row or strip out of place shows.
    fn pixel(x: u32, y: u32) -> [u8; 4] {
        let (ly, gx) = (y % 28, x % 11);
        if (6..22).contains(&ly) && gx < 9 && (x / 2000 + y / 700) % 3 != 2 {
            let mut h = (x / 11).wrapping_mul(0x9E37_79B1) ^ (y / 28).wrapping_mul(0x85EB_CA77);
            h ^= h >> 15;
            h = h.wrapping_mul(0x2C1B_3C6D);
            h ^= h >> 13;
            let cell = ((ly - 6) / 4) * 3 + gx / 3;
            if (h >> cell) & 1 == 1 {
                return [(18 + (x & 7)) as u8, 20, (30 + (y & 7)) as u8, 255];
            }
        }
        [(x * 255 / W) as u8, (y * 255 / H) as u8, (((x + y) >> 6) & 0xff) as u8, 255]
    }

    /// A `w` × `h` picture whose pixel at (x, y) is `at(x, y)`, filled on 8 threads.
    fn picture(w: u32, h: u32, at: fn(u32, u32) -> [u8; 4]) -> SharedPixelBuffer<Rgba8Pixel> {
        let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(w, h);
        let row = w as usize * 4;
        let per = (h as usize).div_ceil(8);
        thread::scope(|s| {
            for (i, chunk) in buf.make_mut_bytes().chunks_mut(per * row).enumerate() {
                s.spawn(move || {
                    for (j, line) in chunk.chunks_exact_mut(row).enumerate() {
                        let y = (i * per + j) as u32;
                        for (x, px) in line.chunks_exact_mut(4).enumerate() {
                            px.copy_from_slice(&at(x as u32, y));
                        }
                    }
                });
            }
        });
        buf
    }

    /// The panorama, as its decode hands it over.
    fn panorama() -> SharedPixelBuffer<Rgba8Pixel> {
        picture(W, H, pixel)
    }

    /// The panorama stored as a camera stores it with EXIF orientation 6, set upright before the upload as its decode
    /// does: turned a quarter clockwise, `H` wide and `W` tall.
    fn turned() -> SharedPixelBuffer<Rgba8Pixel> {
        picture(H, W, |x, y| pixel(y, H - 1 - x))
    }

    // ---- the window ----

    /// What the window's rendering notifier keeps, as the viewer does.
    #[derive(Default)]
    struct Shared {
        frames: u64,
        generation: u64,
        /// The window's device and queue, from `RenderingSetup` to `RenderingTeardown`.
        gpu: Option<GpuHandle>,
        /// The device's largest texture side.
        max_side: u32,
        /// The window's wgpu instance, whose report counts the textures with live handles.
        instance: Option<wgpu::Instance>,
    }

    type Snaps = Vec<(&'static str, SharedPixelBuffer<Rgba8Pixel>)>;

    /// Runs the checks off the UI thread.
    struct Director {
        weak: slint::Weak<Probe>,
        shared: Arc<Mutex<Shared>>,
        peak: Peak,
        fails: Vec<String>,
    }

    impl Director {
        fn ui<R: Send + 'static>(&self, f: impl FnOnce(&Probe) -> R + Send + 'static) -> R {
            let (tx, rx) = mpsc::channel();
            self.weak
                .upgrade_in_event_loop(move |p| {
                    let _ = tx.send(f(&p));
                })
                .expect("event loop");
            rx.recv_timeout(Duration::from_secs(60)).expect("the UI thread answers")
        }

        /// Asks for `n` more frames and waits for them; false if they don't come within 5 s.
        fn frames(&self, n: u64) -> bool {
            let target = self.shared.lock().unwrap().frames + n;
            let deadline = Instant::now() + Duration::from_secs(5);
            while self.shared.lock().unwrap().frames < target {
                if Instant::now() > deadline {
                    return false;
                }
                self.ui(|p| p.window().request_redraw());
                thread::sleep(Duration::from_millis(15));
            }
            true
        }

        /// The footprint once a few frames and half a second have passed.
        fn settle(&self) -> u64 {
            self.frames(3);
            thread::sleep(Duration::from_millis(400));
            self.frames(2);
            thread::sleep(Duration::from_millis(100));
            footprint()
        }

        fn check(&mut self, name: &str, ok: bool, detail: String) {
            println!("  [{}] {name}: {detail}", if ok { "PASS" } else { "FAIL" });
            if !ok {
                self.fails.push(name.to_string());
            }
        }

        fn gpu(&self) -> GpuHandle {
            self.shared.lock().unwrap().gpu.clone().expect("the window has a device")
        }

        /// Textures with live handles on the window's device.
        fn live_textures(&self) -> Option<usize> {
            let report = self.shared.lock().unwrap().instance.as_ref()?.generate_report()?;
            Some(report.hub_report().textures.num_kept_from_user)
        }

        /// As the viewer will: a worker decodes the picture and uploads it through the seam, letting go of its copy and
        /// its handle when done, and the UI thread wraps the texture and shows it.
        fn show_texture(&self, decode: fn() -> SharedPixelBuffer<Rgba8Pixel>) -> Result<(), String> {
            let gpu = self.gpu();
            let generation = gpu.generation();
            let pic = thread::spawn(move || gpu.upload(&decode())).join().unwrap().map_err(|e| format!("upload: {e:?}"))?;
            self.deliver(pic, generation)?;
            self.frames(2);
            Ok(())
        }

        /// Wraps and shows `pic` on the UI thread, unless the device it was made on is gone.
        fn deliver(&self, pic: GpuPicture, generation: u64) -> Result<(), String> {
            let shared = self.shared.clone();
            self.ui(move |p| {
                if shared.lock().unwrap().generation != generation {
                    return Err("its device is gone".to_string());
                }
                p.set_pic(pic.into_image().map_err(|e| format!("into_image: {e:?}"))?);
                Ok(())
            })
        }

        /// As the viewer does today: a worker decodes, and the UI thread shows the buffer, which femtovg uploads.
        fn show_buffer(&self, decode: fn() -> SharedPixelBuffer<Rgba8Pixel>) {
            let buf = thread::spawn(decode).join().unwrap();
            self.ui(move |p| p.set_pic(Image::from_rgba8(buf)));
            self.frames(2);
        }

        /// Clears the picture, and draws the 5 frames wgpu may take to free its texture.
        fn clear(&self) {
            self.ui(|p| p.set_pic(Image::default()));
            self.frames(5);
        }

        fn snapshot(&self) -> Result<SharedPixelBuffer<Rgba8Pixel>, String> {
            self.ui(|p| p.window().take_snapshot().map_err(|e| e.to_string()))
        }

        /// The window at fit, then at 1:1 on window-sized crops: one centered on the boundary between two of the upload's
        /// middle strips, and the bottom-right corner, in the last strip.
        fn snaps(&self, (w, h): (u32, u32)) -> Result<Snaps, String> {
            let size = self.ui(|p| p.window().size());
            let (cw, ch) = (size.width, size.height);
            let strips = gpu::strips(h, w as usize * 4, gpu::STRIP_BYTES);
            let boundary = strips[strips.len() / 2].start;
            let views = [
                ("fit", None),
                ("1:1 across a strip boundary", Some(((w - cw) / 2, boundary - ch / 2))),
                ("1:1 at the corner", Some((w - cw, h - ch))),
            ];
            let mut out = Vec::new();
            for (name, crop) in views {
                self.ui(move |p| {
                    p.set_crop(crop.is_some());
                    let (x, y) = crop.unwrap_or_default();
                    p.set_crop_x(x as i32);
                    p.set_crop_y(y as i32);
                    p.set_crop_w(cw as i32);
                    p.set_crop_h(ch as i32);
                });
                out.push((name, self.snapshot()?));
            }
            self.ui(|p| p.set_crop(false));
            Ok(out)
        }

        /// The picture `decode` makes, `size` in pixels, drawn through the texture and through the buffer: the same pixels,
        /// and not the empty window.
        fn compare(&mut self, name: &str, decode: fn() -> SharedPixelBuffer<Rgba8Pixel>, size: (u32, u32), empty: &SharedPixelBuffer<Rgba8Pixel>) {
            let by_texture = self.show_texture(decode).and_then(|()| self.snaps(size));
            self.clear();
            self.show_buffer(decode);
            let by_buffer = self.snaps(size);
            self.clear();
            let (by_texture, by_buffer) = match (by_texture, by_buffer) {
                (Ok(t), Ok(b)) => (t, b),
                (t, b) => return self.check(&format!("{name}: drawn both ways"), false, format!("texture {:?}, buffer {:?}", t.err(), b.err())),
            };
            for ((view, t), (_, b)) in by_texture.iter().zip(&by_buffer) {
                let differ = t.as_bytes().iter().zip(b.as_bytes()).filter(|(x, y)| x != y).count();
                let ok = (t.width(), t.height()) == (b.width(), b.height()) && differ == 0 && t.as_bytes() != empty.as_bytes();
                self.check(
                    &format!("{name}, {view}: the texture draws as the buffer does"),
                    ok,
                    format!("{}x{}, {differ} differing bytes", t.width(), t.height()),
                );
            }
        }

        /// The footprint the panorama adds through the texture and through the buffer, and what the texture leaves behind.
        /// After `compare`, so the device's one-time cost of a first upload in strips is already paid.
        fn memory(&mut self) {
            let base = self.settle();
            let textures = self.live_textures();
            self.peak.reset();
            if let Err(e) = self.show_texture(panorama) {
                return self.check("texture path", false, e);
            }
            let peak = self.peak.get();
            let shown = self.live_textures();
            let texture_settled = self.settle();
            println!("  texture path: peak {}, settled {}", over(peak, base), over(texture_settled, base));
            self.clear();
            let after = self.live_textures();
            self.check(
                "no texture from the upload is alive after the clear and 5 frames",
                shown > textures && after == textures,
                format!("textures with live handles: {textures:?} before the upload, {shown:?} shown, {after:?} after"),
            );

            let base_b = self.settle();
            self.peak.reset();
            self.show_buffer(panorama);
            let peak = self.peak.get();
            let buffer_settled = self.settle();
            println!("  buffer path: peak {}, settled {}", over(peak, base_b), over(buffer_settled, base_b));
            self.clear();
            self.check(
                "the texture path settles below the buffer path",
                texture_settled as i64 - (base as i64) < buffer_settled as i64 - (base_b as i64),
                format!("{} against {}", over(texture_settled, base), over(buffer_settled, base_b)),
            );
        }

        /// What `upload` refuses on the device: a picture longer than its largest texture, and one wgpu itself refuses
        /// (none of its sides), as errors rather than wgpu's panic.
        fn refusals(&mut self) {
            let gpu = self.gpu();
            let max_side = self.shared.lock().unwrap().max_side;
            let too_long = gpu.upload(&SharedPixelBuffer::new(max_side + 1, 1));
            self.check(
                "a picture longer than the device's largest texture is refused",
                matches!(too_long, Err(gpu::UploadError::TooBig)),
                format!("{:?}", too_long.err()),
            );
            let empty = gpu.upload(&SharedPixelBuffer::new(0, 0));
            let detail = format!("{:?}", empty.as_ref().err()).lines().next().unwrap_or_default().to_string();
            self.check("a texture wgpu refuses is a Device error", matches!(empty, Err(gpu::UploadError::Device(_))), detail);
        }

        fn script(&mut self) {
            if !self.frames(5) {
                return self.check("the window draws", false, "no frames (the screen locked or asleep? the window covered?)".into());
            }
            let max_side = self.shared.lock().unwrap().max_side;
            let strips = gpu::strips(H, W as usize * 4, gpu::STRIP_BYTES);
            println!(
                "gpu_probe: {W}x{H} RGBA8, one copy {:.1} MB, {} strips of {} rows; the device's largest texture side {max_side}",
                COPY / MB,
                strips.len(),
                strips[0].len()
            );
            let empty = match self.snapshot() {
                Ok(s) => s,
                Err(e) => return self.check("snapshot", false, e),
            };
            println!("== the texture draws as the buffer does ==");
            self.compare("panorama", panorama, (W, H), &empty);
            self.compare("turned by orientation 6", turned, (H, W), &empty);
            println!("== footprint over a settled baseline, under MallocLargeCache=0 ==");
            self.memory();
            println!("== refusals ==");
            self.refusals();
        }
    }

    pub fn run() -> i32 {
        if std::env::var("NOTRINO_GPU_PROBE").as_deref() != Ok("1") {
            println!("gpu_probe: skipped (set NOTRINO_GPU_PROBE=1)");
            return 0;
        }
        // The app runs with `MallocLargeCache=0` (set by `scripts/lib/bundle.sh`): freed large blocks go back to the
        // system at once instead of being cached. libmalloc reads it only at process start, so run again in a process
        // that has it, and measure there.
        if std::env::var_os("MallocLargeCache").is_none() {
            let status =
                std::process::Command::new(std::env::current_exe().unwrap()).env("MallocLargeCache", "0").status().expect("the measuring run");
            return status.code().unwrap_or(1);
        }
        // The window must not stay on screen if the script hangs.
        thread::spawn(|| {
            thread::sleep(Duration::from_secs(180));
            eprintln!("gpu_probe: watchdog, quitting");
            std::process::exit(3);
        });
        {
            use slint::winit_030::winit::event_loop::EventLoop;
            use slint::winit_030::winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
            let mut b = EventLoop::with_user_event();
            b.with_activation_policy(ActivationPolicy::Accessory);
            b.with_activate_ignoring_other_apps(false);
            slint::BackendSelector::new().with_winit_event_loop_builder(b).renderer_name("femtovg-wgpu".into()).select().expect("backend");
        }
        let win = Probe::new().expect("window");
        let shared = Arc::new(Mutex::new(Shared::default()));
        {
            let shared = shared.clone();
            let weak = win.as_weak();
            win.window()
                .set_rendering_notifier(move |state, api| match state {
                    RenderingState::RenderingSetup => {
                        if let GraphicsAPI::WGPU30 { instance, device, queue, .. } = api {
                            let mut s = shared.lock().unwrap();
                            s.generation += 1;
                            s.gpu = Some(GpuHandle::wgpu(device.clone(), queue.clone(), s.generation));
                            s.max_side = device.limits().max_texture_dimension_2d;
                            s.instance = Some(instance.clone());
                        }
                    }
                    RenderingState::AfterRendering => shared.lock().unwrap().frames += 1,
                    RenderingState::RenderingTeardown => {
                        {
                            let mut s = shared.lock().unwrap();
                            s.generation += 1;
                            s.gpu = None;
                        }
                        // A texture drawn on the next device aborts the process.
                        if let Some(p) = weak.upgrade() {
                            p.set_pic(Image::default());
                        }
                    }
                    _ => {}
                })
                .expect("rendering notifier");
        }
        win.window().set_position(slint::LogicalPosition::new(48.0, 64.0));
        win.show().expect("show");

        let mut director = Director { weak: win.as_weak(), shared, peak: Peak::start(), fails: Vec::new() };
        let script = thread::spawn(move || {
            director.script();
            let _ = slint::invoke_from_event_loop(|| {
                let _ = slint::quit_event_loop();
            });
            director.fails
        });
        slint::run_event_loop_until_quit().expect("event loop");
        drop(win);
        let fails = script.join().unwrap();
        println!("gpu_probe: {} failed checks {fails:?}", fails.len());
        i32::from(!fails.is_empty())
    }
}
