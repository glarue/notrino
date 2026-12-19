//! The viewer window's controller: lays the picture out, zooms and pans it, steps through the note's pictures, and puts
//! what the decoder delivers on screen. Nothing here waits on the decoder: it asks, and takes what comes in
//! `on_decoded`.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::Duration;

use slint::{ComponentHandle, Image};

use super::decode::{self, Decoded, Decoder};
use super::geometry::{Step, View};
use super::gpu::{GpuHandle, GPU_MIN_BYTES};
use super::zoom::ZoomAnim;
use super::ViewPicture;
use crate::motion::config::ViewerCfg;
use crate::motion::prim::Spring;
use crate::placement::{self, Display, Rect};
use crate::theme::tokens::Tokens;
use crate::{thumbs, ViewerWindow};

/// Where a picture opens when no display is known: a 1280 × 800 work area at scale 1.
const NO_DISPLAY: (Rect, f64) = (Rect { x: 0, y: 0, w: 1280, h: 800 }, 1.0);
/// Zooms closer than this are the same.
const EPS: f64 = 1e-9;
/// How long a close waits for its cleared frame to be drawn before its `done` runs anyway.
const CLOSE_FALLBACK: Duration = Duration::from_millis(100);
/// Frames asked for after a texture leaves the window: wgpu frees it 2–5 frames later.
const SETTLE_TEXTURE: u32 = 5;

/// What the graphics hook (`ViewerCtl::set_graphics_hook`) does with the window's GPU memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Graphics {
    /// A show, before the window is ordered front: call off a coming release, or rebuild what `Release` let go of.
    Restore,
    /// A close's cleared frame is drawn: order the window out, and let go of its surface, textures and drawables once
    /// it has stayed out for 30 s.
    Release,
}

/// Where the full picture of the one on screen is: not wanted, asked of the decoder, or in the window as a buffer or as
/// a texture on the window's device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Full {
    None,
    Asked,
    Here,
    Texture,
}

/// What the window's rendering notifier says, as `ViewerCtl::rendering` takes it.
pub enum Rendering {
    /// The window's graphics were set up: a new device.
    Setup,
    /// A frame is about to be drawn; with the window's device and queue when `ViewerCtl::wants_gpu` said so.
    Before(Option<GpuHandle>),
    /// A frame was drawn.
    After,
    /// The window's graphics are let go of: its device goes.
    Teardown,
}

/// "<label>, picture <n> of <of>": what VoiceOver reads for the picture.
pub fn spoken(label: &str, n: usize, of: usize) -> String {
    format!("{label}, picture {n} of {of}")
}

/// Drives a `ViewerWindow`: the picture's rect, its zoom (a spring, a pinch or at once) and pan, ←/→ through the note's
/// pictures, and the buffers the decoder delivers for the picture on screen: the copy shown at fit, and the full picture
/// only while zoomed past fit.
pub struct ViewerCtl {
    win: slint::Weak<ViewerWindow>,
    decoder: Rc<Decoder>,
    /// The note's pictures in body order, and the one chosen (the one on screen while open).
    pics: RefCell<Vec<ViewPicture>>,
    index: Cell<usize>,
    /// The work area and backing scale of the display the viewer opened on: ←/→ refit on it.
    work: Cell<(Rect, f64)>,
    /// The last id handed out: the picture on screen's while open. Deliveries for any other change nothing.
    id: Cell<u64>,
    /// The picture's zoom and pan; `None` while closed.
    view: RefCell<Option<View>>,
    /// Where the full picture is: asked for as a zoom past fit starts, dropped once the zoom rests at fit.
    full: Cell<Full>,
    anim: Cell<ZoomAnim>,
    /// The zoom when the running pinch began.
    pinch: Cell<Option<f64>>,
    /// The window's rendering notifier ticks zooms (without one, a zoom lands at once).
    ticked: Cell<bool>,
    /// The test clock, when set (the test ticks zooms with `frame`).
    clock: Cell<Option<f64>>,
    /// The time of the last tick (or the zoom's start), ms.
    last: Cell<f64>,
    spring: RefCell<Box<dyn Fn() -> Spring>>,
    reduce: RefCell<Box<dyn Fn() -> bool>>,
    frame_hook: RefCell<Box<dyn Fn(Rect)>>,
    graphics_hook: RefCell<Box<dyn Fn(Graphics) -> bool>>,
    /// A close's `done`, waiting for the cleared frame to be drawn (or the fallback timer).
    closing: RefCell<Option<Box<dyn FnOnce()>>>,
    closing_timer: slint::Timer,
    /// Frames still to ask for once one is drawn. A picture went into or out of the window: wgpu frees an upload's
    /// staging copy and a dropped buffer's texture only at a later frame's submit (one frame), a dropped texture of ours
    /// 2–5 frames later (`SETTLE_TEXTURE`).
    settle: Cell<u32>,
    /// The size of the picture on screen, px, as read at its load: what its full copy costs.
    px: Cell<(u32, u32)>,
    /// The window's device and queue while open, from a frame's `BeforeRendering`, for the decoder's uploads. Let go of at
    /// close and with its device generation.
    gpu: RefCell<Option<GpuHandle>>,
    /// The window's device generation: one up at every `RenderingSetup` and `RenderingTeardown`. A texture made in an
    /// older one is dropped on arrival: drawing it aborts the app.
    generation: Cell<u64>,
    /// The GPU path is off for the session: Slint wouldn't wrap a texture.
    gpu_off: Cell<bool>,
    /// A full copy over this many bytes goes to the GPU; one no bigger stays a buffer.
    gpu_min_bytes: Cell<usize>,
    me: Weak<ViewerCtl>,
}

impl ViewerCtl {
    /// Takes over `win`'s callbacks, except `close-requested` and `quit` (the app's).
    pub fn new(win: &ViewerWindow, decoder: Rc<Decoder>) -> Rc<ViewerCtl> {
        let c = Rc::new_cyclic(|me| ViewerCtl {
            win: win.as_weak(),
            decoder,
            pics: RefCell::default(),
            index: Cell::new(0),
            work: Cell::new(NO_DISPLAY),
            id: Cell::new(0),
            view: RefCell::new(None),
            full: Cell::new(Full::None),
            anim: Cell::default(),
            pinch: Cell::new(None),
            ticked: Cell::new(false),
            clock: Cell::new(None),
            last: Cell::new(0.0),
            spring: RefCell::new(Box::new(|| ViewerCfg::default().zoom())),
            reduce: RefCell::new(Box::new(|| false)),
            frame_hook: RefCell::new(Box::new(|_| {})),
            graphics_hook: RefCell::new(Box::new(|_| true)),
            closing: RefCell::new(None),
            closing_timer: slint::Timer::default(),
            settle: Cell::new(0),
            px: Cell::new((1, 1)),
            gpu: RefCell::new(None),
            generation: Cell::new(0),
            gpu_off: Cell::new(false),
            gpu_min_bytes: Cell::new(GPU_MIN_BYTES),
            me: me.clone(),
        });
        let w = Rc::downgrade(&c);
        win.on_step(move |d| with(&w, |c| c.step(d)));
        let w = Rc::downgrade(&c);
        win.on_zoom_in(move || with(&w, |c| c.zoom_step(Step::In)));
        let w = Rc::downgrade(&c);
        win.on_zoom_out(move || with(&w, |c| c.zoom_step(Step::Out)));
        let w = Rc::downgrade(&c);
        win.on_zoom_fit(move || with(&w, |c| c.zoom_fit()));
        let w = Rc::downgrade(&c);
        win.on_clicked(move |x, y| with(&w, |c| c.click((f64::from(x), f64::from(y)))));
        let w = Rc::downgrade(&c);
        win.on_dragged(move |dx, dy| with(&w, |c| c.pan(f64::from(dx), f64::from(dy))));
        let w = Rc::downgrade(&c);
        win.on_scrolled(move |dx, dy| with(&w, |c| c.pan(f64::from(dx), f64::from(dy))));
        let w = Rc::downgrade(&c);
        win.on_pinch_started(move || with(&w, |c| c.pinch_started()));
        let w = Rc::downgrade(&c);
        win.on_pinch_updated(move |s, x, y| with(&w, |c| c.pinch_updated(f64::from(s), (f64::from(x), f64::from(y)))));
        let w = Rc::downgrade(&c);
        win.on_pinch_ended(move || with(&w, |c| c.pinch_ended()));
        let w = Rc::downgrade(&c);
        let notified = win.window().set_rendering_notifier(move |state, api| {
            with(&w, |c| match state {
                slint::RenderingState::RenderingSetup => c.rendering(Rendering::Setup),
                // The device and queue are cloned only when wanted, not every frame.
                slint::RenderingState::BeforeRendering => {
                    c.rendering(Rendering::Before(if c.wants_gpu() { gpu_handle(api, c.generation.get()) } else { None }))
                }
                slint::RenderingState::AfterRendering => c.rendering(Rendering::After),
                slint::RenderingState::RenderingTeardown => c.rendering(Rendering::Teardown),
                _ => {}
            })
        });
        match notified {
            Ok(()) => c.ticked.set(true),
            // The testing backend has none; tests tick with `frame` on a test clock and draw with `rendered`. Without
            // one, a close finishes on its fallback.
            Err(e) => log::warn!("viewer rendering notifier unavailable ({e}); zooms land at once"),
        }
        c
    }

    /// What the next `show` shows: `pics` in body order, opening at `index` (past the end: the last).
    pub fn set_pictures(&self, pics: Vec<ViewPicture>, index: usize) {
        self.index.set(index.min(pics.len().saturating_sub(1)));
        *self.pics.borrow_mut() = pics;
    }

    /// Lays the chosen picture out fitted on the display under `cursor` (else the first; with none, a 1280×800 one at
    /// scale 1), asks for its decode, and returns the window's frame. `None` without pictures. A close still waiting
    /// for its frame (`close_then`) never finishes: the window must not be hidden under this show. The window's graphics
    /// are rebuilt first (`Graphics::Restore`); `None`, and nothing changed, when they can't be.
    pub fn show(&self, displays: &[Display], cursor: (f64, f64)) -> Option<Rect> {
        if self.pics.borrow().is_empty() {
            return None;
        }
        // Before the close is dropped: a close still waiting released nothing yet, so this rebuilds nothing then.
        if !(self.graphics_hook.borrow())(Graphics::Restore) {
            return None;
        }
        self.cancel_close();
        self.work.set(placement::under_cursor(displays, cursor).map_or(NO_DISPLAY, |d| (d.work, d.scale)));
        Some(self.load(self.index.get()))
    }

    /// Drops the pictures, the buffers and a running zoom, and lets go of the window's device; whatever the decoder still
    /// has on its way for them is stale.
    pub fn close(&self) {
        self.forget();
        self.gpu.take();
        // The cleared frame is the close's last; the window is about to be ordered out.
        self.settle.set(0);
        *self.view.borrow_mut() = None;
        self.pics.borrow_mut().clear();
        self.index.set(0);
        if let Some(w) = self.win.upgrade() {
            w.set_error("".into());
            w.set_label("".into());
        }
        self.decoder.release();
    }

    /// Closes (`close`), and runs `done` on the event loop's turn after a frame has been drawn after it (never inside
    /// the render), or after `CLOSE_FALLBACK` without one;
    /// a `show` before then drops it. The app orders the window out in `done`: its last frame, which the next open
    /// shows for a moment, holds no picture, and the picture's texture goes with that frame. Just before `done`, the
    /// window's graphics are let go of (`Graphics::Release`).
    pub fn close_then(&self, done: impl FnOnce() + 'static) {
        self.close();
        *self.closing.borrow_mut() = Some(Box::new(done));
        let me = self.me.clone();
        self.closing_timer.start(slint::TimerMode::SingleShot, CLOSE_FALLBACK, move || {
            crate::dlog!("viewer close: no frame drawn, done anyway");
            with(&me, |c| c.finish_close());
        });
        if let Some(w) = self.win.upgrade() {
            w.window().request_redraw();
        }
    }

    /// A picture is on screen (`show` came after the last `close`).
    pub fn is_open(&self) -> bool {
        self.view.borrow().is_some()
    }

    /// Puts what the decoder delivered for the picture on screen in the window; a delivery for any other picture, or
    /// after `close`, changes nothing. A full picture is taken only while asked for, and dropped on arrival when the zoom
    /// already rests at fit again; one that can't be decoded leaves the fit copy up, and the next zoom asks again. So
    /// does a texture from an older device generation, which is dropped unwrapped. A texture Slint won't wrap turns the
    /// GPU path off and asks for the buffer at once.
    pub fn on_decoded(&self, d: Decoded) {
        let id = match &d {
            Decoded::Placeholder { id, .. }
            | Decoded::Fit { id, .. }
            | Decoded::Full { id, .. }
            | Decoded::FullTexture { id, .. }
            | Decoded::FullFailed { id }
            | Decoded::Failed { id, .. } => *id,
        };
        if !self.is_open() || id != self.id.get() {
            return;
        }
        let Some(w) = self.win.upgrade() else { return };
        match d {
            Decoded::Placeholder { buf, .. } => {
                if w.get_fit_copy().size().width == 0 {
                    w.set_placeholder(Image::from_rgba8(buf));
                }
            }
            Decoded::Fit { buf, .. } => {
                w.set_fit_copy(Image::from_rgba8(buf));
                self.settle_for(1);
                w.set_placeholder(Image::default());
            }
            Decoded::Full { buf, .. } => {
                if self.full.get() != Full::Asked {
                    return;
                }
                if self.resting_at_fit() {
                    self.full.set(Full::None);
                } else {
                    w.set_full(Image::from_rgba8(buf));
                    self.settle_for(1);
                    self.full.set(Full::Here);
                }
            }
            Decoded::FullTexture { generation, pic, .. } => {
                if self.full.get() != Full::Asked {
                    return;
                }
                // Its device is gone: drawing it would abort the app.
                if self.resting_at_fit() || generation != self.generation.get() {
                    self.full.set(Full::None);
                    return;
                }
                match pic.into_image() {
                    Ok(img) => {
                        w.set_full(img);
                        self.settle_for(1);
                        self.full.set(Full::Texture);
                    }
                    Err(e) => {
                        log::warn!("viewer: a texture couldn't be shown ({e:?}); full pictures stay buffers from now on");
                        self.gpu_off.set(true);
                        self.gpu.take();
                        self.full.set(Full::None);
                        // Not resting at fit (above): the buffer, at once. With the GPU path off, it asks with no handle.
                        self.want_full();
                    }
                }
            }
            Decoded::FullFailed { .. } => {
                if self.full.get() == Full::Asked {
                    self.full.set(Full::None);
                }
            }
            Decoded::Failed { why, .. } => {
                w.set_placeholder(Image::default());
                w.set_error(why.line().into());
            }
        }
    }

    /// The zoom now, in device px per picture px (1 while closed).
    pub fn zoom(&self) -> f64 {
        self.view.borrow().as_ref().map_or(1.0, View::zoom)
    }

    /// Where a new frame goes after ←/→ (the app: `ViewerHost::set_frame`).
    pub fn set_frame_hook(&self, f: impl Fn(Rect) + 'static) {
        *self.frame_hook.borrow_mut() = Box::new(f);
    }

    /// What a show and a finished close do with the window's GPU memory (the app: `platform::restore_graphics` and
    /// `platform::release_graphics`). It returns false when a `Restore` failed; a `Release`'s answer is ignored.
    /// Default: nothing, and true.
    pub fn set_graphics_hook(&self, f: impl Fn(Graphics) -> bool + 'static) {
        *self.graphics_hook.borrow_mut() = Box::new(f);
    }

    /// The zoom spring (the live motion config), read at every tick. Default: `ViewerCfg::default().zoom()`.
    pub fn set_spring_source(&self, f: impl Fn() -> Spring + 'static) {
        *self.spring.borrow_mut() = Box::new(f);
    }

    /// Reduce Motion, read at every zoom from a click or key. Default: off.
    pub fn set_reduce_source(&self, f: impl Fn() -> bool + 'static) {
        *self.reduce.borrow_mut() = Box::new(f);
    }

    /// The test clock, ms; `frame` is one tick of a running zoom (the window's rendering notifier calls it otherwise).
    pub fn set_clock(&self, t: Option<f64>) {
        self.clock.set(t);
    }

    /// One tick of a running zoom; asks for the next frame while it runs, and lets it rest once it lands.
    pub fn frame(&self) {
        let mut a = self.anim.get();
        if !a.active() {
            return;
        }
        let now = self.now();
        let dt = (now - self.last.replace(now)).max(0.0);
        let spring = (self.spring.borrow())();
        let ticked = a.tick(dt, spring);
        self.anim.set(a);
        if let (Some((z, at)), Some(v)) = (ticked, self.view.borrow_mut().as_mut()) {
            v.set_zoom(z, at);
        }
        if a.active() {
            self.put();
            if let Some(w) = self.win.upgrade() {
                w.window().request_redraw();
            }
        } else {
            self.rest();
        }
    }

    /// What the window's rendering notifier says (tests call it directly). `Setup` and `Teardown` each start a device
    /// generation and let go of the handle, whose device is the last one; `Teardown` also takes the full picture out of
    /// the window, since drawing a texture from a device that's gone aborts the app. `Before` ticks a running zoom
    /// (`frame`) and keeps its handle while `wants_gpu`; `After` asks for the frames still due (`rendered`).
    pub fn rendering(&self, r: Rendering) {
        match r {
            Rendering::Setup => {
                self.next_generation();
                if self.full.get() == Full::Texture {
                    self.take_full_out();
                }
            }
            Rendering::Before(h) => {
                if let Some(h) = h.filter(|h| self.wants_gpu() && h.generation() == self.generation.get()) {
                    *self.gpu.borrow_mut() = Some(h);
                }
                self.frame();
            }
            Rendering::After => self.rendered(),
            Rendering::Teardown => {
                self.next_generation();
                self.take_full_out();
            }
        }
    }

    /// The window's device and queue are wanted for a frame's `Before`: the viewer is open, holds none, and the GPU
    /// path is on.
    pub fn wants_gpu(&self) -> bool {
        self.is_open() && self.gpu.borrow().is_none() && !self.gpu_off.get()
    }

    /// A full copy over `n` bytes goes to the GPU. Default `GPU_MIN_BYTES`.
    #[cfg(test)]
    pub fn set_gpu_min_bytes(&self, n: usize) {
        self.gpu_min_bytes.set(n);
    }

    /// The window wears `k` (the app gives it Browse's colors: opaque, whatever the panel's opacity).
    pub fn apply_theme(&self, k: &Tokens) {
        if let Some(w) = self.win.upgrade() {
            crate::theme::apply(&w.global::<crate::Theme>(), k);
        }
    }

    fn now(&self) -> f64 {
        self.clock.get().unwrap_or_else(crate::motion::now_ms)
    }

    /// A frame was drawn (the window's rendering notifier, after it renders): a close waiting for it finishes on the
    /// event loop's next turn. Not here, inside the render: its release would drop what the renderer still uses. A show
    /// before then keeps the viewer up (`cancel_close` stops the timer).
    fn rendered(&self) {
        let n = self.settle.get();
        if n > 0 {
            self.settle.set(n - 1);
            if let Some(w) = self.win.upgrade() {
                w.window().request_redraw();
            }
        }
        if self.closing.borrow().is_some() {
            let me = self.me.clone();
            self.closing_timer.start(slint::TimerMode::SingleShot, Duration::ZERO, move || {
                with(&me, |c| c.finish_close());
            });
        }
    }

    /// Lets go of the window's graphics and runs the waiting close's `done`, once.
    fn finish_close(&self) {
        self.closing_timer.stop();
        let done = self.closing.borrow_mut().take();
        if let Some(done) = done {
            (self.graphics_hook.borrow())(Graphics::Release);
            done();
        }
    }

    /// Drops the waiting close's `done` unrun.
    fn cancel_close(&self) {
        self.closing_timer.stop();
        let done = self.closing.borrow_mut().take();
        drop(done);
    }

    /// Shows picture `i` under a new id, fitted on the display the viewer opened on, without the last one's buffers or
    /// line, and asks for its copy at fit. Returns the window's frame.
    fn load(&self, i: usize) -> Rect {
        let (pic, of) = {
            let pics = self.pics.borrow();
            (pics[i].clone(), pics.len())
        };
        let id = self.id.get() + 1;
        self.id.set(id);
        self.index.set(i);
        self.forget();
        // A failed open sets no `Fit` to ask later; the dropped fit copy still needs a frame to go.
        self.settle_for(1);
        let (work, scale) = self.work.get();
        // A size that can't be read counts as 1×1 (the minimum window); the decoder's `Failed` says why.
        self.px.set(thumbs::image_size(&pic.path).unwrap_or((1, 1)));
        let view = View::new(self.px.get(), work, scale);
        let (frame, fit) = (view.frame(), view.fit_px());
        *self.view.borrow_mut() = Some(view);
        if let Some(w) = self.win.upgrade() {
            w.set_error("".into());
            w.set_label(spoken(&pic.label, i + 1, of).into());
        }
        self.put();
        self.decoder.open(id, pic.path, fit);
        frame
    }

    /// Drops the buffers, a running zoom and a pinch.
    fn forget(&self) {
        let mut a = self.anim.get();
        a.cancel();
        self.anim.set(a);
        self.pinch.set(None);
        self.take_full_out();
        self.full.set(Full::None);
        if let Some(w) = self.win.upgrade() {
            w.set_full(Image::default());
            w.set_fit_copy(Image::default());
            w.set_placeholder(Image::default());
        }
    }

    /// No zoom or pinch is running.
    fn resting(&self) -> bool {
        !self.anim.get().active() && self.pinch.get().is_none()
    }

    /// The zoom rests at fit: no zoom or pinch is running, and the picture is fitted.
    fn resting_at_fit(&self) -> bool {
        self.resting() && self.view.borrow().as_ref().is_some_and(View::at_fit)
    }

    /// Puts the picture's rect in the window.
    fn put(&self) {
        let Some(w) = self.win.upgrade() else { return };
        let view = self.view.borrow();
        let Some(v) = view.as_ref() else { return };
        let ((x, y), (pw, ph)) = (v.origin(), v.size());
        w.set_pic_x(x as f32);
        w.set_pic_y(y as f32);
        w.set_pic_w(pw as f32);
        w.set_pic_h(ph as f32);
    }

    /// The zoom may have come to rest: puts the rect, and once it rests at fit drops the full picture, leaving the fit
    /// copy. One still on its way stays asked for: it is dropped as it lands if the zoom is at fit then.
    fn rest(&self) {
        self.put();
        if self.resting_at_fit() {
            self.take_full_out();
        }
    }

    /// Takes the full picture out of the window, if it's there, and asks for the frames that free it: `SETTLE_TEXTURE`
    /// for a texture, one for a buffer.
    fn take_full_out(&self) {
        let frames = match self.full.get() {
            Full::Texture => SETTLE_TEXTURE,
            Full::Here => 1,
            Full::None | Full::Asked => return,
        };
        if let Some(w) = self.win.upgrade() {
            w.set_full(Image::default());
        }
        self.settle_for(frames);
        self.full.set(Full::None);
    }

    /// At least `frames` more are asked for once one is drawn.
    fn settle_for(&self, frames: u32) {
        self.settle.set(self.settle.get().max(frames));
    }

    /// A new device generation (`RenderingSetup`, `RenderingTeardown`): the handle held is the old device's, so it goes.
    fn next_generation(&self) {
        self.generation.set(self.generation.get() + 1);
        self.gpu.take();
    }

    /// A zoom past fit is starting: asks for the full picture, unless the fit copy already is the whole picture, it is
    /// on its way or here, or the picture failed to open.
    fn want_full(&self) {
        if self.win.upgrade().is_some_and(|w| !w.get_error().is_empty()) {
            return;
        }
        let needs = self.view.borrow().as_ref().is_some_and(View::needs_full);
        if !needs || self.full.get() != Full::None {
            return;
        }
        self.full.set(Full::Asked);
        let path = self.pics.borrow()[self.index.get()].path.clone();
        let (w, h) = decode::capped(self.px.get());
        let bytes = (w as usize).saturating_mul(h as usize).saturating_mul(4);
        let gpu = if bytes > self.gpu_min_bytes.get() { self.gpu.borrow().clone() } else { None };
        self.decoder.full(self.id.get(), path, gpu);
    }

    /// ← or →: the previous or next picture, refitted on the same display, its frame sent to the hook. Nothing past
    /// either end.
    fn step(&self, by: i32) {
        if !self.is_open() {
            return;
        }
        let Some(i) = self.index.get().checked_add_signed(by as isize).filter(|i| *i < self.pics.borrow().len()) else {
            return;
        };
        let frame = self.load(i);
        (self.frame_hook.borrow())(frame);
    }

    /// A click: fitted ↔ actual pixels, keeping the clicked spot.
    fn click(&self, at: (f64, f64)) {
        let target = self.view.borrow().as_ref().and_then(View::click_target);
        if let Some(t) = target {
            self.zoom_to(t, at);
        }
    }

    /// ⌘+ or ⌘−: a step about the middle, from where a running zoom is headed (so a quick second press isn't lost).
    fn zoom_step(&self, s: Step) {
        let headed = self.anim.get().target();
        let target = self.view.borrow().as_ref().map(|v| (v.step_target_from(headed.unwrap_or(v.zoom()), s), v.center()));
        if let Some((t, at)) = target {
            self.zoom_to(t, at);
        }
    }

    /// ⌘0: back to fitted, about the middle.
    fn zoom_fit(&self) {
        let target = self.view.borrow().as_ref().map(|v| (v.fitted(), v.center()));
        if let Some((t, at)) = target {
            self.zoom_to(t, at);
        }
    }

    /// Springs the zoom to `target` about `at`, or sets it at once under Reduce Motion (or with nothing to tick it).
    /// Nothing during a pinch. A target past fit asks for the full picture as the zoom starts.
    fn zoom_to(&self, target: f64, at: (f64, f64)) {
        let Some((from, fitted)) = self.view.borrow().as_ref().map(|v| (v.zoom(), v.fitted())) else { return };
        let mut a = self.anim.get();
        if self.pinch.get().is_some() || (!a.active() && (target - from).abs() < EPS) {
            return;
        }
        if target > fitted + EPS {
            self.want_full();
        }
        if (self.reduce.borrow())() || !(self.ticked.get() || self.clock.get().is_some()) {
            a.cancel();
            self.anim.set(a);
            if let Some(v) = self.view.borrow_mut().as_mut() {
                v.set_zoom(target, at);
            }
            self.rest();
        } else {
            a.start(from, target, at);
            self.anim.set(a);
            self.last.set(self.now());
            self.put();
            if let Some(w) = self.win.upgrade() {
                w.window().request_redraw();
            }
        }
    }

    /// A drag or a scroll: pans, and stops a running zoom where it is. A still one (a trackpad scroll's phases begin
    /// and end with them) does neither.
    fn pan(&self, dx: f64, dy: f64) {
        if dx == 0.0 && dy == 0.0 {
            return;
        }
        let mut a = self.anim.get();
        let stopped = a.active();
        a.cancel();
        self.anim.set(a);
        if let Some(v) = self.view.borrow_mut().as_mut() {
            v.pan_by(dx, dy);
        }
        if stopped {
            self.rest();
        } else {
            self.put();
        }
    }

    /// A pinch began: a running zoom stops, the zoom now is what the pinch scales. The full picture waits until the pinch moves past fit.
    fn pinch_started(&self) {
        let Some(z) = self.view.borrow().as_ref().map(View::zoom) else { return };
        let mut a = self.anim.get();
        a.cancel();
        self.anim.set(a);
        self.pinch.set(Some(z));
        self.put();
    }

    /// The pinch moved: the zoom at its start times `scale`, about its center. Past fit, it asks for the full picture
    /// (once).
    fn pinch_updated(&self, scale: f64, at: (f64, f64)) {
        let Some(start) = self.pinch.get() else { return };
        if !(scale.is_finite() && scale > 0.0) {
            return;
        }
        if let Some(v) = self.view.borrow_mut().as_mut() {
            v.set_zoom(start * scale, at);
        }
        if self.view.borrow().as_ref().is_some_and(|v| v.zoom() > v.fitted() + EPS) {
            self.want_full();
        }
        self.put();
    }

    /// The pinch ended (or was cancelled): the zoom rests where it is.
    fn pinch_ended(&self) {
        if self.pinch.take().is_some() {
            self.rest();
        }
    }
}

/// Runs `f` on the controller behind `w`, if it is still alive.
fn with(w: &Weak<ViewerCtl>, f: impl FnOnce(&ViewerCtl)) {
    if let Some(c) = w.upgrade() {
        f(&c);
    }
}

/// The window's device and queue, as the rendering notifier hands them out, in device generation `generation`. macOS
/// only (wgpu on Metal); elsewhere, and on another renderer, none.
#[cfg(target_os = "macos")]
fn gpu_handle(api: &slint::GraphicsAPI<'_>, generation: u64) -> Option<GpuHandle> {
    match api {
        slint::GraphicsAPI::WGPU30 { device, queue, .. } => Some(GpuHandle::wgpu(device.clone(), queue.clone(), generation)),
        _ => None,
    }
}

#[cfg(not(target_os = "macos"))]
fn gpu_handle(_: &slint::GraphicsAPI<'_>, _: u64) -> Option<GpuHandle> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::key_tests::{backend, chord};
    use crate::pixels::SlintPixels;
    use crate::thumbs::{ThumbCache, THUMB_CACHE_BYTES};
    use crate::viewer::decode::Fail;
    use crate::viewer::gpu::GpuHandle;
    use i_slint_backend_testing::{AccessibleRole, ElementHandle};
    use slint::platform::Key;
    use slint::{Rgba8Pixel, SharedPixelBuffer, SharedString};
    use std::sync::mpsc::{self, Receiver};
    use std::time::Duration;
    use tempfile::TempDir;

    /// The longest a test waits on the decoder.
    const WAIT: Duration = Duration::from_secs(10);
    /// The pointer over display A.
    const ON_A: (f64, f64) = (100.0, 100.0);

    fn r(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }

    fn display(id: &str, x: i32) -> Display {
        Display { id: id.into(), full: r(x, 0, 800, 600), work: r(x, 0, 800, 600), scale: 1.0 }
    }

    /// Displays A, and B to its right.
    fn ab() -> [Display; 2] {
        [display("a", 0), display("b", 800)]
    }

    /// A Slint length as logical px.
    fn px(l: f32) -> f32 {
        l
    }

    fn size(i: &Image) -> (u32, u32) {
        (i.size().width, i.size().height)
    }

    struct Rig {
        dir: TempDir,
        win: crate::ViewerWindow,
        ctl: Rc<ViewerCtl>,
        dec: Rc<Decoder>,
        rx: Receiver<Decoded>,
        /// The frames the hook was sent.
        frames: Rc<RefCell<Vec<Rect>>>,
        reduce: Rc<Cell<bool>>,
    }

    /// A viewer on a decoder whose deliveries come to the rig's channel (placeholders from `<dir>/cache`), with Reduce
    /// Motion on and the frame hook recording. The pictures: `big.png` 1360×1020, `small.png` 400×300, `tiny.png` 100×50.
    fn rig() -> Rig {
        backend();
        let dir = tempfile::tempdir().unwrap();
        for (name, w, h) in [("big.png", 1360, 1020), ("small.png", 400, 300), ("tiny.png", 100, 50)] {
            std::fs::write(dir.path().join(name), thumbs::test_png(w, h)).unwrap();
        }
        let (tx, rx) = mpsc::channel();
        let dec = Rc::new(Decoder::spawn(Some(dir.path().join("cache")), move |d| {
            let _ = tx.send(d);
        }));
        let win = crate::ViewerWindow::new().unwrap();
        let ctl = ViewerCtl::new(&win, dec.clone());
        let frames = Rc::new(RefCell::new(vec![]));
        let f = frames.clone();
        ctl.set_frame_hook(move |at| f.borrow_mut().push(at));
        let reduce = Rc::new(Cell::new(true));
        let rd = reduce.clone();
        ctl.set_reduce_source(move || rd.get());
        win.show().unwrap();
        win.invoke_focus_root();
        Rig { dir, win, ctl, dec, rx, frames, reduce }
    }

    impl Rig {
        fn pic(&self, name: &str, label: &str) -> ViewPicture {
            ViewPicture { path: self.dir.path().join(name), label: label.into() }
        }

        /// Shows the pictures `names` (each labeled with its name) from `at`, the pointer over A.
        fn open(&self, names: &[&str], at: usize) -> Option<Rect> {
            self.ctl.set_pictures(names.iter().map(|n| self.pic(n, n)).collect(), at);
            self.ctl.show(&ab(), ON_A)
        }

        fn key(&self, mods: &[Key], key: impl Into<SharedString>) {
            chord(self.win.window(), mods, key);
        }

        /// The picture's rect in the window.
        fn rect(&self) -> (f32, f32, f32, f32) {
            let w = &self.win;
            (px(w.get_pic_x()), px(w.get_pic_y()), px(w.get_pic_w()), px(w.get_pic_h()))
        }

        /// The id of the picture on screen.
        fn id(&self) -> u64 {
            self.ctl.id.get()
        }
    }

    /// Hands the next delivery (waiting up to 10 s) to the controller; says what it was and for which picture.
    fn pump(v: &Rig) -> String {
        let d = v.rx.recv_timeout(WAIT).expect("a delivery within 10 s");
        let said = match &d {
            Decoded::Placeholder { id, .. } => format!("Placeholder {id}"),
            Decoded::Fit { id, .. } => format!("Fit {id}"),
            Decoded::Full { id, .. } => format!("Full {id}"),
            Decoded::FullTexture { id, .. } => format!("FullTexture {id}"),
            Decoded::FullFailed { id } => format!("FullFailed {id}"),
            Decoded::Failed { id, why } => format!("Failed {id} {why:?}"),
        };
        v.ctl.on_decoded(d);
        said
    }

    /// Runs the test clock from `from` to `to` ms, a frame every 16 ms.
    fn ticks(v: &Rig, from: f64, to: f64) {
        let mut t = from;
        while t < to {
            t += 16.0;
            v.ctl.set_clock(Some(t));
            v.ctl.frame();
        }
    }

    fn buf(w: u32, h: u32) -> SharedPixelBuffer<Rgba8Pixel> {
        SharedPixelBuffer::new(w, h)
    }

    #[test]
    fn it_opens_fitted_and_centered_on_the_display_under_the_pointer() {
        let v = rig();
        v.ctl.set_pictures(vec![v.pic("big.png", "big")], 0);
        assert_eq!(v.ctl.show(&ab(), (1000.0, 300.0)), Some(r(860, 45, 680, 510)));
        assert_eq!(v.rect(), (0.0, 0.0, 680.0, 510.0));
        assert_eq!(v.ctl.zoom(), 0.5);
        assert!(v.ctl.is_open());
        assert_eq!(pump(&v), format!("Fit {}", v.id()));
        assert_eq!(images(&v.win), [(0, 0), (680, 510), (0, 0)]);
        assert_eq!(v.dec.fulls_asked(), 0, "nothing more at open");
    }

    #[test]
    fn the_label_is_the_alt_or_name_and_the_place() {
        assert_eq!(spoken("shot", 2, 5), "shot, picture 2 of 5");
        let v = rig();
        v.ctl.set_pictures(vec![v.pic("big.png", "Diagram"), v.pic("tiny.png", "shot")], 1);
        v.ctl.show(&ab(), ON_A).unwrap();
        assert_eq!(v.win.get_label(), "shot, picture 2 of 2");
        let found: Vec<_> = ElementHandle::find_by_accessible_label(&v.win, "shot, picture 2 of 2").collect();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].accessible_role(), Some(AccessibleRole::Image));
    }

    #[test]
    fn esc_space_and_cmd_w_close_and_only_cmd_q_quits() {
        let v = rig();
        v.open(&["big.png"], 0).unwrap();
        let (c, q) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(0)));
        let (c2, q2) = (c.clone(), q.clone());
        v.win.on_close_requested(move || c2.set(c2.get() + 1));
        v.win.on_quit(move || q2.set(q2.get() + 1));
        v.key(&[], Key::Escape);
        v.key(&[], " ");
        v.key(&[Key::Control], "w");
        assert_eq!((c.get(), q.get()), (3, 0));
        v.key(&[Key::Control], "q");
        assert_eq!((c.get(), q.get()), (3, 1));
    }

    #[test]
    fn arrows_step_stop_at_the_ends_and_refit_the_window() {
        let v = rig();
        assert_eq!(v.open(&["big.png", "small.png"], 0), Some(r(60, 45, 680, 510)));
        let first = v.id();
        assert_eq!(pump(&v), format!("Fit {first}"));
        v.key(&[Key::Control], "=");
        assert_eq!(pump(&v), format!("Full {first}"));
        v.key(&[], Key::RightArrow);
        assert_eq!(images(&v.win), [(0, 0); 3], "nothing of the picture left until the next one's fit copy");
        assert_eq!(*v.frames.borrow(), [r(200, 150, 400, 300)]);
        assert!(v.win.get_label().ends_with("picture 2 of 2"), "{}", v.win.get_label());
        assert_eq!(v.id(), first + 1);
        assert_eq!(v.rect(), (0.0, 0.0, 400.0, 300.0));
        v.key(&[], Key::RightArrow);
        assert_eq!(v.frames.borrow().len(), 1, "no picture after the last");
        v.key(&[], Key::LeftArrow);
        assert_eq!(v.frames.borrow()[1..], [r(60, 45, 680, 510)]);
        assert_eq!(v.id(), first + 2);
        v.key(&[], Key::LeftArrow);
        assert_eq!(v.frames.borrow().len(), 2, "no picture before the first");
    }

    #[test]
    fn a_click_switches_fitted_and_actual_keeping_the_spot() {
        let v = rig();
        v.open(&["big.png"], 0).unwrap();
        v.win.invoke_clicked(170.0, 127.5);
        assert_eq!(v.ctl.zoom(), 1.0);
        assert_eq!(v.rect(), (-170.0, -127.5, 1360.0, 1020.0));
        v.win.invoke_clicked(170.0, 127.5);
        assert_eq!(v.ctl.zoom(), 0.5);
        assert_eq!(v.rect(), (0.0, 0.0, 680.0, 510.0));
        assert!(v.frames.borrow().is_empty(), "zooming never resizes the window");
        v.open(&["small.png"], 0).unwrap();
        let before = v.rect();
        v.win.invoke_clicked(100.0, 100.0);
        assert_eq!((v.ctl.zoom(), v.rect()), (1.0, before), "fitted already is actual pixels");
    }

    #[test]
    fn cmd_plus_minus_and_zero_step_about_the_middle() {
        let v = rig();
        v.open(&["big.png"], 0).unwrap();
        v.key(&[Key::Control], "=");
        assert_eq!(v.ctl.zoom(), 1.0);
        assert_eq!((px(v.win.get_pic_x()), px(v.win.get_pic_y())), (-340.0, -255.0));
        v.key(&[Key::Control], "+");
        assert_eq!(v.ctl.zoom(), 2.0);
        v.key(&[Key::Control], "-");
        assert_eq!(v.ctl.zoom(), 1.0);
        v.key(&[Key::Control], "0");
        assert_eq!(v.ctl.zoom(), 0.5);
        v.key(&[Key::Control], "-");
        assert_eq!(v.ctl.zoom(), 0.5, "fitted is the least");
    }

    /// The window's own pointer handling: a press that moves 4 px or less is a click where it was released; one that
    /// moves further drags, each move sending its delta (the first from the press), and its release is no click.
    #[test]
    fn the_pointer_clicks_drags_and_scrolls() {
        use slint::platform::{PointerEventButton, WindowEvent};
        use slint::LogicalPosition;
        let v = rig();
        v.open(&["big.png"], 0).unwrap();
        v.win.window().set_size(slint::LogicalSize::new(680.0, 510.0));
        let got = Rc::new(RefCell::new(Vec::<String>::new()));
        let g = got.clone();
        v.win.on_clicked(move |x, y| g.borrow_mut().push(format!("click {x},{y}")));
        let g = got.clone();
        v.win.on_dragged(move |x, y| g.borrow_mut().push(format!("drag {x},{y}")));
        let g = got.clone();
        v.win.on_scrolled(move |x, y| g.borrow_mut().push(format!("scroll {x},{y}")));
        let w = v.win.window();
        let at = |x: f32, y: f32| LogicalPosition::new(x, y);
        let button = PointerEventButton::Left;
        w.dispatch_event(WindowEvent::PointerMoved { position: at(100.0, 100.0) });
        w.dispatch_event(WindowEvent::PointerPressed { position: at(100.0, 100.0), button });
        w.dispatch_event(WindowEvent::PointerMoved { position: at(103.0, 104.0) });
        w.dispatch_event(WindowEvent::PointerReleased { position: at(103.0, 104.0), button });
        assert_eq!(*got.borrow(), ["click 103,104"]);
        got.borrow_mut().clear();
        w.dispatch_event(WindowEvent::PointerPressed { position: at(100.0, 100.0), button });
        w.dispatch_event(WindowEvent::PointerMoved { position: at(110.0, 100.0) });
        w.dispatch_event(WindowEvent::PointerMoved { position: at(115.0, 97.0) });
        w.dispatch_event(WindowEvent::PointerReleased { position: at(115.0, 97.0), button });
        assert_eq!(*got.borrow(), ["drag 10,0", "drag 5,-3"]);
        got.borrow_mut().clear();
        w.dispatch_event(WindowEvent::PointerScrolled { position: at(100.0, 100.0), delta_x: -6.0, delta_y: 9.0 });
        assert_eq!(*got.borrow(), ["scroll -6,9"]);
    }

    /// A second ⌘+ or ⌘− while a zoom still moves steps from where it is headed: no press is lost, and the zoom keeps to
    /// the doubling stops.
    #[test]
    fn a_step_key_during_a_zoom_steps_from_where_it_is_headed() {
        let v = rig();
        v.open(&["big.png"], 0).unwrap();
        v.reduce.set(false);
        v.ctl.set_clock(Some(0.0));
        v.key(&[Key::Control], "=");
        ticks(&v, 0.0, 16.0);
        let z = v.ctl.zoom();
        assert!(z > 0.5 && z < 1.0, "{z}");
        v.key(&[Key::Control], "=");
        ticks(&v, 16.0, 1600.0);
        assert_eq!(v.ctl.zoom(), 2.0);

        v.ctl.set_clock(Some(0.0));
        v.key(&[Key::Control], "-");
        ticks(&v, 0.0, 16.0);
        let z = v.ctl.zoom();
        assert!(z > 1.0 && z < 2.0, "{z}");
        v.key(&[Key::Control], "-");
        ticks(&v, 16.0, 1600.0);
        assert_eq!(v.ctl.zoom(), 0.5);
    }

    #[test]
    fn a_key_zoom_animates_and_reduce_motion_snaps() {
        let v = rig();
        v.open(&["big.png"], 0).unwrap();
        v.reduce.set(false);
        v.ctl.set_clock(Some(0.0));
        v.key(&[Key::Control], "=");
        assert_eq!(v.ctl.zoom(), 0.5, "the zoom starts on the next frame");
        v.ctl.set_clock(Some(16.0));
        v.ctl.frame();
        let z = v.ctl.zoom();
        assert!(z > 0.5 && z < 1.0, "{z}");
        ticks(&v, 16.0, 400.0);
        assert_eq!(v.ctl.zoom(), 1.0);
        v.key(&[Key::Control], "0");
        ticks(&v, 400.0, 800.0);
        assert_eq!(v.ctl.zoom(), 0.5);
        v.reduce.set(true);
        v.key(&[Key::Control], "=");
        assert_eq!(v.ctl.zoom(), 1.0, "at once");
    }

    #[test]
    fn a_pinch_stops_a_running_zoom_and_follows_the_fingers() {
        let v = rig();
        v.open(&["big.png"], 0).unwrap();
        v.reduce.set(false);
        v.ctl.set_clock(Some(0.0));
        v.key(&[Key::Control], "=");
        v.ctl.set_clock(Some(16.0));
        v.ctl.frame();
        let start = v.ctl.zoom();
        assert!(start > 0.5 && start < 1.0, "{start}");
        v.win.invoke_pinch_started();
        v.win.invoke_pinch_updated(1.5, 340.0, 255.0);
        assert_eq!(v.ctl.zoom(), start * 1.5);
        v.ctl.set_clock(Some(32.0));
        v.ctl.frame();
        assert_eq!(v.ctl.zoom(), start * 1.5, "the zoom that was running stopped");
        v.win.invoke_pinch_updated(100.0, 340.0, 255.0);
        assert_eq!(v.ctl.zoom(), 8.0);
        v.win.invoke_pinch_updated(0.001, 340.0, 255.0);
        assert_eq!(v.ctl.zoom(), 0.5);
        v.win.invoke_pinch_ended();
    }

    #[test]
    fn drag_and_scroll_pan_within_the_edges() {
        let v = rig();
        v.open(&["big.png"], 0).unwrap();
        v.win.invoke_dragged(50.0, 50.0);
        assert_eq!(v.rect(), (0.0, 0.0, 680.0, 510.0), "at fitted the picture stays");
        v.key(&[Key::Control], "=");
        v.win.invoke_dragged(-5000.0, -5000.0);
        assert_eq!(v.rect(), (-680.0, -510.0, 1360.0, 1020.0));
        v.win.invoke_scrolled(5000.0, 5000.0);
        assert_eq!(v.rect(), (0.0, 0.0, 1360.0, 1020.0));
        v.win.invoke_scrolled(-30.0, -20.0);
        assert_eq!(v.rect(), (-30.0, -20.0, 1360.0, 1020.0));
    }

    #[test]
    fn a_drag_stops_a_running_zoom() {
        let v = rig();
        v.open(&["big.png"], 0).unwrap();
        v.reduce.set(false);
        v.ctl.set_clock(Some(0.0));
        v.key(&[Key::Control], "=");
        v.ctl.set_clock(Some(16.0));
        v.ctl.frame();
        let z = v.ctl.zoom();
        v.win.invoke_dragged(-10.0, 0.0);
        v.ctl.set_clock(Some(32.0));
        v.ctl.frame();
        assert_eq!(v.ctl.zoom(), z);
    }

    #[test]
    fn a_scroll_stops_a_running_zoom() {
        let v = rig();
        v.open(&["big.png"], 0).unwrap();
        v.reduce.set(false);
        v.ctl.set_clock(Some(0.0));
        v.key(&[Key::Control], "=");
        ticks(&v, 0.0, 16.0);
        let z = v.ctl.zoom();
        assert!(z > 0.5 && z < 1.0, "{z}");
        v.win.invoke_scrolled(-10.0, 0.0);
        ticks(&v, 16.0, 1600.0);
        assert_eq!(v.ctl.zoom(), z);
    }

    /// A trackpad scroll's phases begin and end with still events: they neither pan nor stop a ⌘± zoom, which lands on
    /// its stop.
    #[test]
    fn a_still_scroll_leaves_a_running_zoom_running() {
        let v = rig();
        v.open(&["big.png"], 0).unwrap();
        v.reduce.set(false);
        v.ctl.set_clock(Some(0.0));
        v.key(&[Key::Control], "=");
        ticks(&v, 0.0, 16.0);
        let z = v.ctl.zoom();
        assert!(z > 0.5 && z < 1.0, "{z}");
        v.win.invoke_scrolled(0.0, 0.0);
        ticks(&v, 16.0, 1600.0);
        assert_eq!(v.ctl.zoom(), 1.0);
        assert_eq!(v.rect(), (-340.0, -255.0, 1360.0, 1020.0), "about the middle, unpanned");
    }

    /// A held Esc, Space or ⌘W closes once: its repeats would close the viewer the same key opened again.
    #[test]
    fn a_held_close_key_closes_once() {
        use slint::platform::WindowEvent;
        let v = rig();
        v.open(&["big.png"], 0).unwrap();
        let c = Rc::new(Cell::new(0));
        let c2 = c.clone();
        v.win.on_close_requested(move || c2.set(c2.get() + 1));
        let w = v.win.window();
        let held = |mods: &[Key], key: SharedString| {
            for m in mods {
                w.dispatch_event(WindowEvent::KeyPressed { text: (*m).into() });
            }
            w.dispatch_event(WindowEvent::KeyPressed { text: key.clone() });
            w.dispatch_event(WindowEvent::KeyPressRepeated { text: key.clone() });
            w.dispatch_event(WindowEvent::KeyPressRepeated { text: key.clone() });
            w.dispatch_event(WindowEvent::KeyReleased { text: key });
            for m in mods.iter().rev() {
                w.dispatch_event(WindowEvent::KeyReleased { text: (*m).into() });
            }
        };
        held(&[], Key::Escape.into());
        assert_eq!(c.get(), 1, "Esc");
        held(&[], " ".into());
        assert_eq!(c.get(), 2, "Space");
        held(&[Key::Control], "w".into());
        assert_eq!(c.get(), 3, "⌘W");
    }

    /// Advances the testing backend's clock by `ms`, running the timers due.
    fn mock(ms: u64) {
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(ms));
    }

    /// The sizes of the full picture, the fit copy and the placeholder in the window.
    fn images(w: &crate::ViewerWindow) -> [(u32, u32); 3] {
        [size(&w.get_full()), size(&w.get_fit_copy()), size(&w.get_placeholder())]
    }

    /// A close hides only once a frame without the picture has been drawn: `done` runs on the event loop's next turn
    /// after the render (never inside it), with the buffers already gone, and once.
    #[test]
    fn a_close_finishes_once_its_cleared_frame_is_drawn() {
        let v = rig();
        v.open(&["big.png"], 0).unwrap();
        let id = v.id();
        assert_eq!(pump(&v), format!("Fit {id}"));
        let seen = Rc::new(RefCell::new(vec![]));
        let (s, w) = (seen.clone(), v.win.as_weak());
        v.ctl.close_then(move || s.borrow_mut().push(images(&w.upgrade().unwrap())));
        assert!(!v.ctl.is_open());
        assert_eq!(images(&v.win), [(0, 0); 3], "cleared at once");
        assert!(seen.borrow().is_empty(), "not before a frame is drawn");
        v.ctl.rendered();
        assert!(seen.borrow().is_empty(), "not inside the render");
        mock(0);
        assert_eq!(*seen.borrow(), [[(0, 0); 3]]);
        v.ctl.rendered();
        mock(200);
        assert_eq!(seen.borrow().len(), 1, "once");
    }

    #[test]
    fn a_close_finishes_after_100ms_without_a_frame() {
        let v = rig();
        v.open(&["big.png"], 0).unwrap();
        let n = Rc::new(Cell::new(0));
        let n2 = n.clone();
        v.ctl.close_then(move || n2.set(n2.get() + 1));
        mock(99);
        assert_eq!(n.get(), 0);
        mock(1);
        assert_eq!(n.get(), 1);
        v.ctl.rendered();
        assert_eq!(n.get(), 1, "once");
    }

    /// A show before the cleared frame is drawn keeps the viewer up: the close's `done` never runs. A show with nothing
    /// to show leaves it to finish.
    #[test]
    fn a_show_during_a_close_keeps_the_viewer_up() {
        let v = rig();
        v.open(&["big.png"], 0).unwrap();
        let n = Rc::new(Cell::new(0));
        let n2 = n.clone();
        v.ctl.close_then(move || n2.set(n2.get() + 1));
        v.open(&["small.png"], 0).unwrap();
        v.ctl.rendered();
        mock(200);
        assert_eq!(n.get(), 0);
        assert!(v.ctl.is_open());

        let n2 = n.clone();
        v.ctl.close_then(move || n2.set(n2.get() + 1));
        v.ctl.set_pictures(vec![], 0);
        assert_eq!(v.ctl.show(&ab(), ON_A), None);
        v.ctl.rendered();
        mock(0);
        assert_eq!(n.get(), 1);
    }

    /// The graphics hook's calls, and `done`'s, in order. A rebuild succeeds while `rebuilds` is true.
    fn log_graphics(v: &Rig) -> (Rc<RefCell<Vec<String>>>, Rc<Cell<bool>>) {
        let log = Rc::new(RefCell::new(vec![]));
        let rebuilds = Rc::new(Cell::new(true));
        let (l, r) = (log.clone(), rebuilds.clone());
        v.ctl.set_graphics_hook(move |g| {
            l.borrow_mut().push(format!("{g:?}"));
            g == Graphics::Release || r.get()
        });
        (log, rebuilds)
    }

    /// A closed viewer keeps no GPU memory: once its cleared frame is drawn (or the fallback ran), its graphics are let
    /// go of, which orders the window out, before `done`; a show rebuilds them before the window is ordered front. The
    /// release waits for the event loop's next turn: inside the render, it would drop what the renderer still uses.
    #[test]
    fn a_close_releases_the_graphics_and_a_show_restores_them() {
        let v = rig();
        let (log, _) = log_graphics(&v);
        v.open(&["big.png"], 0).unwrap();
        assert_eq!(*log.borrow(), ["Restore"]);
        let l = log.clone();
        v.ctl.close_then(move || l.borrow_mut().push("done".into()));
        assert_eq!(*log.borrow(), ["Restore"], "not before the cleared frame");
        v.ctl.rendered();
        assert_eq!(*log.borrow(), ["Restore"], "not inside the render");
        mock(0);
        assert_eq!(*log.borrow(), ["Restore", "Release", "done"]);

        v.open(&["small.png"], 0).unwrap();
        let l = log.clone();
        v.ctl.close_then(move || l.borrow_mut().push("done".into()));
        mock(100);
        assert_eq!(*log.borrow(), ["Restore", "Release", "done", "Restore", "Release", "done"], "the fallback too");
    }

    /// A show before the cleared frame is drawn keeps the graphics: nothing is released, and a show with nothing to show
    /// rebuilds nothing.
    #[test]
    fn a_show_during_a_close_keeps_the_graphics() {
        let v = rig();
        let (log, _) = log_graphics(&v);
        v.open(&["big.png"], 0).unwrap();
        v.ctl.close_then(|| {});
        v.open(&["small.png"], 0).unwrap();
        v.ctl.rendered();
        mock(200);
        assert_eq!(*log.borrow(), ["Restore", "Restore"]);
        v.ctl.close_then(|| {});
        v.ctl.rendered();
        v.open(&["small.png"], 0).unwrap();
        mock(200);
        assert_eq!(*log.borrow(), ["Restore", "Restore", "Restore"], "drawn, but shown again before the next turn");
        v.ctl.set_pictures(vec![], 0);
        assert_eq!(v.ctl.show(&ab(), ON_A), None);
        assert_eq!(*log.borrow(), ["Restore", "Restore", "Restore"]);
    }

    /// A show whose graphics can't be rebuilt shows nothing (the window would take the keyboard without drawing), and
    /// leaves the viewer closed; the next show tries again.
    #[test]
    fn a_show_that_cant_rebuild_the_graphics_shows_nothing() {
        let v = rig();
        let (log, rebuilds) = log_graphics(&v);
        rebuilds.set(false);
        assert_eq!(v.open(&["big.png"], 0), None);
        assert!(!v.ctl.is_open());
        assert_eq!(*log.borrow(), ["Restore"]);
        rebuilds.set(true);
        assert!(v.open(&["big.png"], 0).is_some());
        assert!(v.ctl.is_open());
    }

    /// Opens `big.png` and hands the controller its fit copy.
    fn open_big(v: &Rig) {
        v.open(&["big.png"], 0).unwrap();
        assert_eq!(pump(v), format!("Fit {}", v.id()));
    }

    /// Caches a 200 px thumbnail of `big.png`: opening it delivers that as its placeholder first.
    fn cache_big(v: &Rig) {
        let cache = ThumbCache::new(v.dir.path().join("cache"), THUMB_CACHE_BYTES);
        let (tx, made) = mpsc::channel();
        cache.request(v.dir.path().join("big.png"), 200, Box::new(move |b: Option<SlintPixels>| tx.send(b.is_some()).unwrap()));
        assert!(made.recv_timeout(WAIT).unwrap());
    }

    #[test]
    fn a_zoom_in_asks_for_the_full_picture_once_as_it_starts() {
        let v = rig();
        open_big(&v);
        v.reduce.set(false);
        v.ctl.set_clock(Some(0.0));
        v.key(&[Key::Control], "=");
        assert_eq!(v.dec.fulls_asked(), 1, "at the start, before a frame");
        ticks(&v, 0.0, 16.0);
        v.key(&[Key::Control], "=");
        ticks(&v, 16.0, 1600.0);
        assert_eq!(v.ctl.zoom(), 2.0);
        assert_eq!(v.dec.fulls_asked(), 1);
        assert_eq!(pump(&v), format!("Full {}", v.id()));
        assert_eq!(images(&v.win), [(1360, 1020), (680, 510), (0, 0)]);
    }

    #[test]
    fn a_pinch_asks_for_the_full_picture_once_past_fit() {
        let v = rig();
        open_big(&v);
        v.win.invoke_pinch_started();
        v.win.invoke_pinch_updated(0.5, 340.0, 255.0);
        assert_eq!(v.dec.fulls_asked(), 0);
        v.win.invoke_pinch_updated(1.5, 340.0, 255.0);
        assert_eq!(v.dec.fulls_asked(), 1);
        v.win.invoke_pinch_updated(2.0, 340.0, 255.0);
        assert_eq!(v.dec.fulls_asked(), 1);
        v.win.invoke_pinch_ended();
    }

    #[test]
    fn a_picture_that_goes_out_on_a_step_asks_for_the_settle_frame() {
        let v = rig();
        v.open(&["big.png", "small.png"], 0).unwrap();
        assert_eq!(pump(&v), format!("Fit {}", v.id()));
        v.key(&[Key::Control], "=");
        assert_eq!(pump(&v), format!("Full {}", v.id()));
        v.ctl.rendered();
        assert_eq!(v.ctl.settle.get(), 0);
        v.key(&[], Key::RightArrow);
        assert_eq!(v.ctl.settle.get(), 1);
    }

    #[test]
    fn a_close_leaves_no_settle_request() {
        let v = rig();
        open_big(&v);
        v.key(&[Key::Control], "=");
        assert_eq!(pump(&v), format!("Full {}", v.id()));
        assert_eq!(v.ctl.settle.get(), 1, "the full picture went in");
        v.ctl.close();
        assert_eq!(v.ctl.settle.get(), 0);
    }

    #[test]
    fn a_picture_that_failed_to_open_asks_for_nothing_more() {
        let v = rig();
        // Larger than its fit, so only the failed open keeps it from asking; its header survives the cut.
        let png = thumbs::test_png(2720, 2040);
        std::fs::write(v.dir.path().join("cut.png"), &png[..png.len() / 2]).unwrap();
        v.open(&["cut.png"], 0).unwrap();
        assert_eq!(pump(&v), format!("Failed {} Damaged", v.id()));
        v.key(&[Key::Control], "=");
        v.win.invoke_pinch_started();
        v.win.invoke_pinch_updated(2.0, 340.0, 255.0);
        assert_eq!(v.dec.fulls_asked(), 0);
    }

    #[test]
    fn a_picture_no_bigger_than_its_fit_never_asks_for_more() {
        let v = rig();
        v.open(&["small.png"], 0).unwrap();
        assert_eq!(pump(&v), format!("Fit {}", v.id()));
        assert_eq!(images(&v.win), [(0, 0), (400, 300), (0, 0)]);
        v.key(&[Key::Control], "=");
        assert_eq!(v.ctl.zoom(), 2.0);
        v.win.invoke_pinch_started();
        v.win.invoke_pinch_ended();
        assert_eq!(v.dec.fulls_asked(), 0);
    }

    #[test]
    fn the_fit_copy_shows_until_the_full_picture_lands() {
        let v = rig();
        cache_big(&v);
        v.open(&["big.png"], 0).unwrap();
        assert_eq!(pump(&v), format!("Placeholder {}", v.id()));
        assert_eq!(pump(&v), format!("Fit {}", v.id()));
        assert_eq!(images(&v.win), [(0, 0), (680, 510), (0, 0)], "the placeholder goes");
        v.key(&[Key::Control], "=");
        assert_eq!(v.ctl.zoom(), 1.0);
        assert_eq!(images(&v.win), [(0, 0), (680, 510), (0, 0)], "the fit copy, stretched, never the placeholder");
        assert_eq!(pump(&v), format!("Full {}", v.id()));
        assert_eq!(images(&v.win), [(1360, 1020), (680, 510), (0, 0)]);
    }

    #[test]
    fn the_full_picture_goes_when_the_zoom_rests_at_fit() {
        let v = rig();
        open_big(&v);
        v.key(&[Key::Control], "=");
        assert_eq!(pump(&v), format!("Full {}", v.id()));
        v.key(&[Key::Control], "0");
        assert_eq!(images(&v.win), [(0, 0), (680, 510), (0, 0)]);
        v.key(&[Key::Control], "=");
        assert_eq!(v.dec.fulls_asked(), 2, "asked again");
        assert_eq!(pump(&v), format!("Full {}", v.id()));
        v.reduce.set(false);
        v.ctl.set_clock(Some(0.0));
        v.key(&[Key::Control], "0");
        ticks(&v, 0.0, 32.0);
        assert_eq!(images(&v.win)[0], (1360, 1020), "kept while the zoom runs");
        ticks(&v, 32.0, 1600.0);
        assert_eq!(images(&v.win)[0], (0, 0));
        v.win.invoke_pinch_started();
        v.win.invoke_pinch_updated(4.0, 340.0, 255.0);
        assert_eq!(pump(&v), format!("Full {}", v.id()));
        v.win.invoke_pinch_updated(0.001, 340.0, 255.0);
        assert_eq!(images(&v.win)[0], (1360, 1020), "kept while the pinch runs");
        v.win.invoke_pinch_ended();
        assert_eq!(images(&v.win)[0], (0, 0));
    }

    #[test]
    fn a_full_picture_that_lands_at_fit_is_dropped() {
        let v = rig();
        open_big(&v);
        v.key(&[Key::Control], "=");
        v.key(&[Key::Control], "0");
        assert_eq!(pump(&v), format!("Full {}", v.id()));
        assert_eq!(images(&v.win)[0], (0, 0));
        v.key(&[Key::Control], "=");
        assert_eq!(v.dec.fulls_asked(), 2);
    }

    #[test]
    fn zooming_in_again_before_it_lands_asks_nothing_more() {
        let v = rig();
        open_big(&v);
        for k in ["=", "0", "=", "0", "="] {
            v.key(&[Key::Control], k);
        }
        assert_eq!(v.dec.fulls_asked(), 1);
        assert_eq!(pump(&v), format!("Full {}", v.id()));
        assert_eq!(images(&v.win)[0], (1360, 1020));
    }

    #[test]
    fn a_zoom_before_the_fit_copy_lands_gets_both_in_order() {
        let v = rig();
        v.open(&["big.png"], 0).unwrap();
        v.key(&[Key::Control], "=");
        assert_eq!(pump(&v), format!("Fit {}", v.id()));
        assert_eq!(pump(&v), format!("Full {}", v.id()));
        assert_eq!(images(&v.win), [(1360, 1020), (680, 510), (0, 0)]);
    }

    #[test]
    fn a_failed_full_decode_leaves_the_fit_copy_and_no_error() {
        let v = rig();
        open_big(&v);
        std::fs::remove_file(v.dir.path().join("big.png")).unwrap();
        v.key(&[Key::Control], "=");
        assert_eq!(pump(&v), format!("FullFailed {}", v.id()));
        assert_eq!(v.win.get_error(), "");
        assert_eq!(images(&v.win), [(0, 0), (680, 510), (0, 0)]);
        v.key(&[Key::Control], "=");
        assert_eq!(v.dec.fulls_asked(), 2, "the next zoom tries again");
    }

    #[test]
    fn the_placeholder_fills_until_the_picture_arrives() {
        let v = rig();
        cache_big(&v);
        v.open(&["big.png"], 0).unwrap();
        let id = v.id();
        assert_eq!(pump(&v), format!("Placeholder {id}"));
        assert_ne!(size(&v.win.get_placeholder()), (0, 0));
        assert_eq!(size(&v.win.get_fit_copy()), (0, 0));
        assert_eq!(pump(&v), format!("Fit {id}"));
        assert_eq!(size(&v.win.get_fit_copy()), (680, 510));
        assert_eq!(size(&v.win.get_placeholder()), (0, 0));
    }

    #[test]
    fn a_picture_that_cant_be_read_shows_one_line_and_the_keys_still_work() {
        let v = rig();
        assert_eq!(v.open(&["gone.png", "small.png"], 0), Some(r(240, 200, 320, 200)));
        assert_eq!(pump(&v), format!("Failed {} Gone", v.id()));
        assert_eq!(v.win.get_error(), "Can't show this picture · it's gone");
        v.key(&[], Key::RightArrow);
        assert!(v.win.get_label().starts_with("small.png, "), "{}", v.win.get_label());
        assert_eq!(v.win.get_error(), "");
        let c = Rc::new(Cell::new(0));
        let c2 = c.clone();
        v.win.on_close_requested(move || c2.set(c2.get() + 1));
        v.key(&[], Key::Escape);
        assert_eq!(c.get(), 1);
    }

    #[test]
    fn a_delivery_for_a_picture_left_changes_nothing() {
        let v = rig();
        v.open(&["big.png", "small.png"], 0).unwrap();
        let big = v.id();
        assert_eq!(pump(&v), format!("Fit {big}"));
        v.key(&[Key::Control], "=");
        assert_eq!(pump(&v), format!("Full {big}"));
        v.key(&[], Key::RightArrow);
        assert_eq!(pump(&v), format!("Fit {}", v.id()));
        assert_eq!(images(&v.win), [(0, 0), (400, 300), (0, 0)]);
        v.ctl.on_decoded(Decoded::Fit { id: big, buf: buf(2, 2) });
        v.ctl.on_decoded(Decoded::Full { id: big, buf: buf(2, 2) });
        v.ctl.on_decoded(Decoded::FullFailed { id: big });
        v.ctl.on_decoded(Decoded::Placeholder { id: big, buf: buf(2, 2) });
        v.ctl.on_decoded(Decoded::Failed { id: big, why: Fail::Gone });
        assert_eq!(images(&v.win), [(0, 0), (400, 300), (0, 0)]);
        assert_eq!(v.win.get_error(), "");
    }

    #[test]
    fn a_picture_change_asks_for_one_more_frame_once() {
        let v = rig();
        v.open(&["big.png"], 0).unwrap();
        assert_eq!(pump(&v), format!("Fit {}", v.id()));
        assert_eq!(v.ctl.settle.get(), 1, "the fit copy went in");
        v.ctl.rendered();
        assert_eq!(v.ctl.settle.get(), 0);
        v.ctl.rendered();
        assert_eq!(v.ctl.settle.get(), 0, "once, not every frame");
        v.key(&[Key::Control], "=");
        assert_eq!(pump(&v), format!("Full {}", v.id()));
        assert_eq!(v.ctl.settle.get(), 1, "the full picture went in");
        v.ctl.rendered();
        v.key(&[Key::Control], "0");
        assert_eq!(v.ctl.settle.get(), 1, "the full picture went out");
    }

    #[test]
    fn closing_drops_the_buffers() {
        let v = rig();
        v.open(&["big.png"], 0).unwrap();
        let id = v.id();
        assert_eq!(pump(&v), format!("Fit {id}"));
        v.key(&[Key::Control], "=");
        assert_eq!(pump(&v), format!("Full {id}"));
        v.ctl.close();
        assert!(!v.ctl.is_open());
        assert_eq!(images(&v.win), [(0, 0); 3]);
        v.ctl.on_decoded(Decoded::Full { id, buf: buf(2, 2) });
        assert_eq!(images(&v.win), [(0, 0); 3], "a delivery after closing changes nothing");
    }

    #[test]
    fn an_empty_list_opens_nothing_and_an_index_past_the_end_is_the_last() {
        let v = rig();
        v.ctl.set_pictures(vec![], 0);
        assert_eq!(v.ctl.show(&ab(), ON_A), None);
        assert!(!v.ctl.is_open());
        assert_eq!(v.open(&["big.png", "small.png"], 9), Some(r(200, 150, 400, 300)));
        assert!(v.win.get_label().ends_with("picture 2 of 2"), "{}", v.win.get_label());
    }

    #[test]
    fn opening_another_picture_replaces_what_it_shows() {
        let v = rig();
        v.open(&["big.png"], 0).unwrap();
        let big = v.id();
        assert_eq!(pump(&v), format!("Fit {big}"));
        v.ctl.set_pictures(vec![v.pic("small.png", "small")], 0);
        assert_eq!(v.ctl.show(&ab(), ON_A), Some(r(200, 150, 400, 300)));
        assert_eq!(v.win.get_label(), "small, picture 1 of 1");
        assert_eq!(size(&v.win.get_full()), (0, 0));
        assert_eq!(size(&v.win.get_fit_copy()), (0, 0));
        v.ctl.on_decoded(Decoded::Fit { id: big, buf: buf(2, 2) });
        assert_eq!(size(&v.win.get_full()), (0, 0));
        assert_eq!(size(&v.win.get_fit_copy()), (0, 0));
        assert_eq!(pump(&v), format!("Fit {}", v.id()));
        assert_eq!(size(&v.win.get_fit_copy()), (400, 300));
    }

    #[test]
    fn with_no_display_known_it_still_opens() {
        let v = rig();
        v.ctl.set_pictures(vec![v.pic("small.png", "small")], 0);
        assert_eq!(v.ctl.show(&[], (0.0, 0.0)), Some(r(440, 250, 400, 300)));
    }

    #[test]
    fn a_picture_too_long_for_one_texture_stops_at_the_drawable_size() {
        let v = rig();
        std::fs::write(v.dir.path().join("long.png"), thumbs::test_png(20000, 1)).unwrap();
        v.open(&["long.png"], 0).unwrap();
        v.win.invoke_clicked(10.0, 10.0);
        assert_eq!(v.ctl.zoom(), 0.8192);
        for _ in 0..4 {
            v.key(&[Key::Control], "=");
        }
        assert_eq!(v.ctl.zoom(), 0.8192);
    }

    #[test]
    fn the_card_wears_the_tokens_it_is_given() {
        use crate::theme::palette::{by_id, Mode};
        use crate::theme::tokens::tokens;
        let v = rig();
        let k = tokens(&by_id("graphite").unwrap().light, Mode::Light);
        v.ctl.apply_theme(&k);
        let browse = crate::BrowseWindow::new().unwrap();
        crate::theme::apply(&browse.global::<crate::Theme>(), &k);
        let card = v.win.global::<crate::Theme>().get_card();
        assert_eq!(card, browse.global::<crate::Theme>().get_card());
        assert_eq!(card.alpha(), 255);
    }

    /// Hands the open viewer a fake GPU handle on the current device generation, as a frame's `BeforeRendering` does,
    /// and sends every full picture to the GPU (`gpu_min_bytes` 0). Returns a clone of the handle, and a `Weak` that
    /// dies once no clone is left.
    fn give_gpu(v: &Rig, fails: bool) -> (GpuHandle, std::sync::Weak<()>) {
        let (h, alive) = GpuHandle::fake(v.ctl.generation.get(), fails);
        v.ctl.set_gpu_min_bytes(0);
        assert!(v.ctl.wants_gpu(), "open, and holding none");
        v.ctl.rendering(Rendering::Before(Some(h.clone())));
        assert!(!v.ctl.wants_gpu(), "it holds one now");
        (h, alive)
    }

    /// No clone of a fake handle is left within 10 s: whoever held one let go.
    fn let_go(alive: &std::sync::Weak<()>) -> bool {
        let until = std::time::Instant::now() + WAIT;
        while alive.strong_count() > 0 {
            if std::time::Instant::now() > until {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        true
    }

    /// Hands deliveries to the controller (`pump`) until `want`.
    fn pump_until(v: &Rig, want: &str) {
        while pump(v) != want {}
    }

    #[test]
    fn a_big_pictures_zoom_asks_for_a_texture_and_a_small_one_a_buffer() {
        let v = rig();
        open_big(&v);
        let (_h, _alive) = give_gpu(&v, false);
        v.key(&[Key::Control], "=");
        assert_eq!(pump(&v), format!("FullTexture {}", v.id()));
        assert_eq!(images(&v.win)[0], (1360, 1020));
        v.key(&[Key::Control], "0");
        v.ctl.set_gpu_min_bytes(usize::MAX);
        v.key(&[Key::Control], "=");
        assert_eq!(pump(&v), format!("Full {}", v.id()));
        assert_eq!(images(&v.win)[0], (1360, 1020));
        // Only a full copy over the line goes: 1360 × 1020 px, 4 bytes each.
        for (min, came) in [(1360 * 1020 * 4 - 1, "FullTexture"), (1360 * 1020 * 4, "Full")] {
            v.key(&[Key::Control], "0");
            v.ctl.set_gpu_min_bytes(min);
            v.key(&[Key::Control], "=");
            assert_eq!(pump(&v), format!("{came} {}", v.id()), "at {min} bytes");
        }
    }

    #[test]
    fn the_texture_shows_until_the_zoom_rests_at_fit() {
        let v = rig();
        open_big(&v);
        let (_h, _alive) = give_gpu(&v, false);
        v.ctl.rendering(Rendering::After);
        assert_eq!(v.ctl.settle.get(), 0, "the fit copy's frame is drawn");
        v.key(&[Key::Control], "=");
        assert_eq!(pump(&v), format!("FullTexture {}", v.id()));
        assert_eq!(images(&v.win), [(1360, 1020), (680, 510), (0, 0)]);
        assert_eq!(v.ctl.settle.get(), 1, "the texture went in");
        v.ctl.rendering(Rendering::After);
        assert_eq!(v.ctl.settle.get(), 0);
        v.key(&[Key::Control], "0");
        assert_eq!(images(&v.win), [(0, 0), (680, 510), (0, 0)]);
        for left in (0..5).rev() {
            assert!(v.ctl.settle.get() > 0, "this frame asks for a redraw");
            v.ctl.rendering(Rendering::After);
            assert_eq!(v.ctl.settle.get(), left);
        }
        v.ctl.rendering(Rendering::After);
        assert_eq!(v.ctl.settle.get(), 0, "five frames, no more");
    }

    #[test]
    fn a_failed_upload_falls_back_to_the_buffer() {
        let v = rig();
        open_big(&v);
        let (_h, _alive) = give_gpu(&v, true);
        v.key(&[Key::Control], "=");
        assert_eq!(pump(&v), format!("Full {}", v.id()));
        assert_eq!(images(&v.win), [(1360, 1020), (680, 510), (0, 0)]);
        assert_eq!(v.win.get_error(), "");
    }

    /// Slint refuses the texture on its format or usage; a changed device never gets this far, the generation check
    /// catches it before `into_image`. Slint won't wrap the texture: the GPU path goes off for the session, and the zoom gets the buffer at once, with no
    /// error line.
    #[test]
    fn a_texture_slint_refuses_falls_back_to_the_buffer() {
        let v = rig();
        open_big(&v);
        let (h, alive) = GpuHandle::fake_refused(v.ctl.generation.get());
        v.ctl.set_gpu_min_bytes(0);
        v.ctl.rendering(Rendering::Before(Some(h)));
        assert!(!v.ctl.wants_gpu(), "it holds one");
        assert!(alive.strong_count() > 0, "the controller holds it");
        v.key(&[Key::Control], "=");
        let asked = v.dec.fulls_asked();
        assert_eq!(pump(&v), format!("FullTexture {}", v.id()), "refused as it's wrapped");
        assert!(!v.ctl.wants_gpu(), "the GPU path is off");
        assert_eq!(v.dec.fulls_asked(), asked + 1, "asked again at once");
        // The fake's uploads succeed: a job with the handle would come as a texture again.
        assert_eq!(pump(&v), format!("Full {}", v.id()));
        assert_eq!(images(&v.win), [(1360, 1020), (680, 510), (0, 0)]);
        assert_eq!(v.win.get_error(), "");
        assert!(let_go(&alive), "the controller and the worker let go");
        // Off for the session: a frame's handle isn't kept.
        let (h, alive) = GpuHandle::fake(v.ctl.generation.get(), false);
        v.ctl.rendering(Rendering::Before(Some(h)));
        assert_eq!(alive.strong_count(), 0);
    }

    #[test]
    fn a_texture_from_an_older_device_is_dropped() {
        let v = rig();
        open_big(&v);
        let (_, old_alive) = give_gpu(&v, false);
        assert!(old_alive.strong_count() > 0, "the controller holds it");
        v.key(&[Key::Control], "=");
        let generation = v.ctl.generation.get();
        v.ctl.rendering(Rendering::Setup);
        assert_eq!(v.ctl.generation.get(), generation + 1);
        // The worker's texture, made on the old device, handed over now.
        assert_eq!(pump(&v), format!("FullTexture {}", v.id()));
        assert_eq!(images(&v.win)[0], (0, 0));
        assert_eq!(v.ctl.full.get(), Full::None);
        assert!(let_go(&old_alive), "nothing holds the old device");
        // The next zoom asks again, on the new device.
        let (new, _new_alive) = give_gpu(&v, false);
        assert_eq!(new.generation(), generation + 1);
        let asked = v.dec.fulls_asked();
        v.key(&[Key::Control], "+");
        assert_eq!(v.dec.fulls_asked(), asked + 1);
        assert_eq!(pump(&v), format!("FullTexture {}", v.id()));
        assert_eq!(images(&v.win)[0], (1360, 1020));
    }

    #[test]
    fn a_teardown_clears_a_shown_texture() {
        let v = rig();
        open_big(&v);
        let (_, alive) = give_gpu(&v, false);
        assert!(alive.strong_count() > 0, "the controller holds it");
        v.key(&[Key::Control], "=");
        assert_eq!(pump(&v), format!("FullTexture {}", v.id()));
        assert_eq!(images(&v.win)[0], (1360, 1020));
        let generation = v.ctl.generation.get();
        v.ctl.rendering(Rendering::Teardown);
        assert_eq!(images(&v.win)[0], (0, 0));
        assert_eq!(v.ctl.full.get(), Full::None);
        assert_eq!(v.ctl.generation.get(), generation + 1);
        assert!(let_go(&alive), "the controller let go, and the worker once idle");
    }

    #[test]
    fn a_setup_clears_a_shown_texture() {
        let v = rig();
        open_big(&v);
        let (_, alive) = give_gpu(&v, false);
        assert!(alive.strong_count() > 0, "the controller holds it");
        v.key(&[Key::Control], "=");
        assert_eq!(pump(&v), format!("FullTexture {}", v.id()));
        assert_eq!(images(&v.win)[0], (1360, 1020));
        let generation = v.ctl.generation.get();
        v.ctl.rendering(Rendering::Setup);
        assert_eq!(images(&v.win)[0], (0, 0));
        assert_eq!(v.ctl.full.get(), Full::None);
        assert_eq!(v.ctl.generation.get(), generation + 1);
    }

    #[test]
    fn a_close_during_an_upload_lets_go_of_the_gpu() {
        let v = rig();
        open_big(&v);
        let (_, alive) = give_gpu(&v, false);
        assert!(alive.strong_count() > 0, "the controller holds it");
        v.key(&[Key::Control], "=");
        v.ctl.close_then(|| {});
        while let Ok(d) = v.rx.recv_timeout(Duration::from_secs(1)) {
            v.ctl.on_decoded(d);
        }
        assert_eq!(images(&v.win), [(0, 0); 3]);
        assert!(let_go(&alive), "the controller and the worker let go");
        // The next open works.
        open_big(&v);
        let (_, _alive) = give_gpu(&v, false);
        v.key(&[Key::Control], "=");
        assert_eq!(pump(&v), format!("FullTexture {}", v.id()));
        assert_eq!(images(&v.win)[0], (1360, 1020));
    }

    #[test]
    fn a_step_during_an_upload_drops_the_old_texture() {
        let v = rig();
        std::fs::write(v.dir.path().join("big2.png"), thumbs::test_png(1360, 1020)).unwrap();
        v.open(&["big.png", "big2.png"], 0).unwrap();
        let old = v.id();
        assert_eq!(pump(&v), format!("Fit {old}"));
        let (h, _alive) = give_gpu(&v, false);
        v.key(&[Key::Control], "=");
        v.key(&[], Key::RightArrow);
        let new = v.id();
        assert_ne!(new, old);
        let pic = h.upload(&buf(1360, 1020)).unwrap();
        v.ctl.on_decoded(Decoded::FullTexture { id: old, generation: h.generation(), pic });
        assert_eq!(images(&v.win)[0], (0, 0));
        let asked = v.dec.fulls_asked();
        v.key(&[Key::Control], "=");
        assert_eq!(v.dec.fulls_asked(), asked + 1, "the new picture asks for its own");
        pump_until(&v, &format!("FullTexture {new}"));
        assert_eq!(images(&v.win)[0], (1360, 1020));
    }

    #[test]
    fn no_handle_is_kept_while_closed() {
        let v = rig();
        open_big(&v);
        let (_, alive) = give_gpu(&v, false);
        assert!(alive.strong_count() > 0, "the controller holds it");
        v.ctl.close();
        assert!(!v.ctl.wants_gpu());
        assert_eq!(alive.strong_count(), 0, "close let go");
        let (h, alive) = GpuHandle::fake(v.ctl.generation.get(), false);
        assert!(alive.strong_count() > 0);
        v.ctl.rendering(Rendering::Before(Some(h)));
        assert_eq!(alive.strong_count(), 0, "nothing kept");
        assert!(!v.ctl.wants_gpu());
    }
}
