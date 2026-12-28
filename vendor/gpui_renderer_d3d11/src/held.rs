// NOTRINO PATCH: this file is not GPUI's (see NOTRINO-PATCH.md).
//! Puts the swap chain on its window through `Windows.UI.Composition`, held to the window's top or bottom edge.
//!
//! Windows puts a window's new rect and its new picture on the screen separately, in either order. GPUI's own visual
//! (DirectComposition) sits at the window's top-left corner, so a window that grows or shrinks at its top can show the
//! old picture out of place in between. A picture held to the edge that doesn't move is in place under either rect.
//!
//! All of it on the thread that owns the windows, as the renderers.
use std::cell::RefCell;
use std::collections::HashMap;
use std::mem::ManuallyDrop;
use std::rc::{Rc, Weak};

use anyhow::{Context, Result};
use windows::System::DispatcherQueue;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::{
    CompositionStretch, CompositionSurfaceBrush, Compositor, SpriteVisual,
};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Dxgi::{IDXGIDevice, IDXGISwapChain1};
use windows::Win32::System::WinRT::Composition::{ICompositorDesktopInterop, ICompositorInterop};
use windows::Win32::System::WinRT::{
    CreateDispatcherQueueController, DQTAT_COM_NONE, DQTYPE_THREAD_CURRENT, DispatcherQueueOptions,
};
use windows::core::Interface;
use windows_numerics::Vector2;

/// The edge of its window a picture is held to while the two differ in size.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Edge {
    /// As GPUI's own: right for a window that grows at its bottom.
    #[default]
    Top,
    /// For a window that grows at its top.
    Bottom,
}

impl Edge {
    fn ratio(self) -> f32 {
        match self {
            Edge::Top => 0.0,
            Edge::Bottom => 1.0,
        }
    }
}

thread_local! {
    /// The thread's compositor. Never released: a thread's locals are dropped after GPUI has closed COM.
    static COMPOSITOR: RefCell<Option<ManuallyDrop<Compositor>>> = const { RefCell::new(None) };
    /// Each window's edge, and the brush that applies it. The edge outlives the brush when the graphics device is lost.
    static WINDOWS: RefCell<HashMap<isize, (Edge, Weak<CompositionSurfaceBrush>)>> = RefCell::default();
}

/// Holds the picture of the window `hwnd` to `edge` from now on, also after a lost graphics device. A new window
/// holds the top.
///
/// Call it while the window is at rest: with the picture as large as the window, the change can't be seen. Windows
/// applies it a moment later, so a resize in the same breath may still go by the old edge.
///
/// An error when no open window of this thread has that handle, or when it has no visual
/// (`GPUI_DISABLE_DIRECT_COMPOSITION`).
pub fn hold_edge(hwnd: isize, edge: Edge) -> Result<()> {
    WINDOWS.with_borrow_mut(|windows| {
        let (held, brush) = windows
            .get_mut(&hwnd)
            .context("no composed picture on this window")?;
        let brush = brush
            .upgrade()
            .context("the window or its picture is gone")?;
        brush.SetVerticalAlignmentRatio(edge.ratio())?;
        *held = edge;
        Ok(())
    })
}

/// A new window holds the top, whatever a closed one with the same handle held. Closed windows are forgotten here.
pub(crate) fn new_window(hwnd: HWND) {
    WINDOWS.with_borrow_mut(|windows| {
        windows.retain(|_, (_, brush)| brush.strong_count() > 0);
        windows.remove(&(hwnd.0 as isize));
    })
}

/// The compositor commits from a dispatcher queue, which the thread's message loop runs. A thread has at most one.
fn compositor() -> Result<Compositor> {
    COMPOSITOR.with_borrow_mut(|made| {
        if let Some(compositor) = made {
            return Ok(Compositor::clone(compositor));
        }
        if DispatcherQueue::GetForCurrentThread().is_err() {
            let options = DispatcherQueueOptions {
                dwSize: size_of::<DispatcherQueueOptions>() as u32,
                threadType: DQTYPE_THREAD_CURRENT,
                apartmentType: DQTAT_COM_NONE,
            };
            let queue = unsafe { CreateDispatcherQueueController(options) }
                .context("Creating the dispatcher queue")?;
            // As the compositor: for as long as the thread runs. Microsoft asks for `ShutdownQueueAsync` before a thread
            // exits; this is the main thread, and the process ends with it.
            std::mem::forget(queue);
        }
        let compositor = Compositor::new().context("Creating the compositor")?;
        *made = Some(ManuallyDrop::new(compositor.clone()));
        Ok(compositor)
    })
}

/// A window's visual, in place of GPUI's `DirectComposition` struct and with its methods.
pub(crate) struct Held {
    compositor: Compositor,
    target: DesktopWindowTarget,
    brush: Rc<CompositionSurfaceBrush>,
}

impl Held {
    /// After a failure the next try (GPUI recovers from a lost graphics device in up to five) gets a new compositor.
    pub fn new(_: &IDXGIDevice, hwnd: HWND) -> Result<Self> {
        Self::on(hwnd).inspect_err(|_| COMPOSITOR.set(None))
    }

    fn on(hwnd: HWND) -> Result<Self> {
        let compositor = compositor()?;
        let interop: ICompositorDesktopInterop = compositor.cast()?;
        let target = unsafe { interop.CreateDesktopWindowTarget(hwnd, false) }
            .context("Creating the window's composition target")?;

        let edge = WINDOWS.with_borrow(|windows| {
            windows
                .get(&(hwnd.0 as isize))
                .map_or(Edge::default(), |(edge, _)| *edge)
        });
        let brush = compositor.CreateSurfaceBrush()?;
        // One pixel of the picture is one pixel of the window, whatever their sizes.
        brush.SetStretch(CompositionStretch::None)?;
        brush.SetHorizontalAlignmentRatio(0.0)?;
        brush.SetVerticalAlignmentRatio(edge.ratio())?;

        // As large as the window, also in the very frame that first shows the window's new size (measured, not
        // documented: NOTRINO-PATCH.md).
        let visual: SpriteVisual = compositor.CreateSpriteVisual()?;
        visual.SetRelativeSizeAdjustment(Vector2 { X: 1.0, Y: 1.0 })?;
        visual.SetBrush(&brush)?;
        target.SetRoot(&visual)?;

        let brush = Rc::new(brush);
        WINDOWS.with_borrow_mut(|windows| {
            windows.insert(hwnd.0 as isize, (edge, Rc::downgrade(&brush)));
        });
        Ok(Self {
            compositor,
            target,
            brush,
        })
    }

    pub fn set_swap_chain(&self, swap_chain: &IDXGISwapChain1) -> Result<()> {
        let interop: ICompositorInterop = self.compositor.cast()?;
        let surface = unsafe { interop.CreateCompositionSurfaceForSwapChain(swap_chain) }?;
        self.brush.SetSurface(&surface)?;
        Ok(())
    }
}

impl Drop for Held {
    /// A window takes one target at a time: closed now, it is free for the next (a lost graphics device).
    fn drop(&mut self) {
        self.target.Close().ok();
    }
}
