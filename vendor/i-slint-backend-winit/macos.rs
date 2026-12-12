// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

//! Keeps a freshly shown window invisible until its first frame is submitted.
//!
//! wgpu's Metal surface hands out no drawable while the hosting `NSWindow` reports itself
//! as not visible (gfx-rs/wgpu#8309).
//! A window that hasn't been ordered front yet counts as such.
//! So the frame rendered before showing the window is dropped,
//! and AppKit maps the window with an empty content layer.
//! The title bar shows up alone until `occlusionState` catches up and a redraw lands.
//! Ordering the window front with an alpha of zero hides that gap.
//! The window server still reports such a window as visible, so the redraw goes through,
//! and the alpha is restored once a frame is submitted.
//!
//! wgpu fixes this in <https://github.com/gfx-rs/wgpu/pull/10302>.
//! Remove this module once every wgpu version Slint builds against contains that fix.

use objc2::rc::Retained;
use objc2_app_kit::{NSView, NSWindow};

/// Makes a window fully transparent for as long as this value lives.
/// Drop it when the first frame is submitted.
pub(crate) struct RevealOnFirstFrame {
    ns_window: Retained<NSWindow>,
    alpha: f64,
    /// NOTRINO PATCH: when the wait began (see `overdue`).
    since: std::time::Instant,
}

/// NOTRINO PATCH: the longest a shown window stays invisible waiting for its first frame (see `overdue`).
const REVEAL_LIMIT: std::time::Duration = std::time::Duration::from_millis(250);

impl RevealOnFirstFrame {
    pub(crate) fn new(winit_window: &winit::window::Window) -> Option<Self> {
        let ns_window = ns_view(winit_window)?.window()?;
        let alpha = ns_window.alphaValue();
        ns_window.setAlphaValue(0.0);
        Some(Self { ns_window, alpha, since: std::time::Instant::now() })
    }

    /// NOTRINO PATCH: the wait has gone on for `REVEAL_LIMIT` without a frame. A window that can't present (nothing
    /// lands while frames aren't being presented) shows as it is rather than stay invisible holding the keyboard.
    pub(crate) fn overdue(&self) -> bool {
        self.since.elapsed() >= REVEAL_LIMIT
    }
}

impl Drop for RevealOnFirstFrame {
    fn drop(&mut self) {
        self.ns_window.setAlphaValue(self.alpha);
    }
}

/// NOTRINO PATCH: runs `f` with the window at an alpha of zero, then restores its alpha.
pub(crate) fn while_transparent<R>(
    winit_window: &winit::window::Window,
    f: impl FnOnce() -> R,
) -> R {
    let ns_window = ns_view(winit_window).and_then(|view| view.window());
    let alpha = ns_window.as_ref().map(|w| {
        let alpha = w.alphaValue();
        w.setAlphaValue(0.0);
        alpha
    });
    let result = f();
    if let (Some(w), Some(alpha)) = (ns_window, alpha) {
        w.setAlphaValue(alpha);
    }
    result
}

/// NOTRINO PATCH: a Metal layer taken out of a window's view by `detach_metal_layers`, emptied, and what it held as its
/// `contents`: the `CAImageQueue` its drawables are shown through. A CAMetalLayer sets that once, when it is made, and
/// never again: put back without it, the layer shows none of the frames presented to it.
pub(crate) struct ParkedLayer {
    layer: Retained<objc2::runtime::AnyObject>,
    contents: Option<Retained<objc2::runtime::AnyObject>>,
}

/// NOTRINO PATCH: takes the Metal layers out of the window's view, emptied, commits that at once (`flush`), and returns
/// them. wgpu (through `raw-window-metal`) adds one as a sublayer for each surface, and the layer outlives the surface
/// with its pool of drawables and its last frame. Call it while the window is ordered in: the window server keeps what
/// a window showed when it was ordered out, the layer's last frame included.
pub(crate) fn detach_metal_layers(winit_window: &winit::window::Window) -> Vec<ParkedLayer> {
    view_layer(winit_window).map_or_else(Vec::new, |root| detach_metal_sublayers(&root))
}

/// NOTRINO PATCH: the layer of the window's view, or nil.
fn view_layer(winit_window: &winit::window::Window) -> Option<Retained<objc2::runtime::AnyObject>> {
    let view = ns_view(winit_window)?;
    // SAFETY: `-[NSView layer]` returns a `CALayer` or nil.
    unsafe { objc2::msg_send![view, layer] }
}

/// NOTRINO PATCH: `detach_metal_layers` for the layer `root`. On the main thread for a view's layer.
fn detach_metal_sublayers(root: &objc2::runtime::AnyObject) -> Vec<ParkedLayer> {
    use objc2::runtime::{AnyClass, AnyObject};
    let Some(metal) = AnyClass::get(c"CAMetalLayer") else {
        return Vec::new();
    };
    let mut detached = Vec::new();
    // SAFETY: `sublayers` returns an `NSArray` of `CALayer`s, or nil; `objectAtIndex:` is in bounds;
    // `removeFromSuperlayer` is called on the thread that owns the tree (the main thread for a view's layer).
    unsafe {
        let sublayers: Option<Retained<AnyObject>> = objc2::msg_send![root, sublayers];
        if let Some(sublayers) = sublayers {
            let count: usize = objc2::msg_send![&*sublayers, count];
            for i in 0..count {
                let layer: Retained<AnyObject> = objc2::msg_send![&*sublayers, objectAtIndex: i];
                let is_metal: bool = objc2::msg_send![&*layer, isKindOfClass: metal];
                if is_metal {
                    let contents: Option<Retained<AnyObject>> = objc2::msg_send![&*layer, contents];
                    detached.push(ParkedLayer { layer, contents });
                }
            }
        }
        // The window server holds a layer's last frame (its `contents`) for as long as the layer lives, unless it sees
        // the contents cleared while the layer is still in the window: clear them and commit before taking it out.
        for parked in &detached {
            let nil: *const AnyObject = core::ptr::null();
            let _: () = objc2::msg_send![&*parked.layer, setContents: nil];
        }
    }
    flush();
    // SAFETY: as above.
    unsafe {
        for parked in &detached {
            let _: () = objc2::msg_send![&*parked.layer, removeFromSuperlayer];
        }
    }
    flush();
    detached
}

/// NOTRINO PATCH: puts layers taken out by `detach_metal_layers` back into the window's view, each with the contents it
/// held. Until its next frame is drawn, a layer shows its last one again.
pub(crate) fn attach_layers(winit_window: &winit::window::Window, layers: Vec<ParkedLayer>) {
    if let Some(root) = view_layer(winit_window) {
        attach_sublayers(&root, layers);
    }
}

/// NOTRINO PATCH: `attach_layers` for the layer `root`. On the main thread for a view's layer.
fn attach_sublayers(root: &objc2::runtime::AnyObject, layers: Vec<ParkedLayer>) {
    // SAFETY: `root` and each layer are `CALayer`s, and each contents is what that layer held; on the thread that owns
    // the tree.
    unsafe {
        for ParkedLayer { layer, contents } in layers {
            if let Some(contents) = contents {
                let _: () = objc2::msg_send![&*layer, setContents: &*contents];
            }
            let _: () = objc2::msg_send![root, addSublayer: &*layer];
        }
    }
}

/// NOTRINO PATCH: `detach_metal_layers`, dropping them.
pub(crate) fn remove_metal_layers(winit_window: &winit::window::Window) {
    drop(detach_metal_layers(winit_window));
}

/// NOTRINO PATCH: commits the layer changes made so far now, not at the end of the event loop's turn.
pub(crate) fn flush() {
    use objc2::runtime::AnyClass;
    if let Some(transaction) = AnyClass::get(c"CATransaction") {
        // SAFETY: `+[CATransaction flush]` takes nothing and returns nothing; main thread.
        let _: () = unsafe { objc2::msg_send![transaction, flush] };
    }
}

pub(crate) fn ns_view(winit_window: &winit::window::Window) -> Option<&NSView> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let RawWindowHandle::AppKit(handle) = winit_window.window_handle().ok()?.as_raw() else {
        return None;
    };
    Some(unsafe { handle.ns_view.cast().as_ref() })
}

#[cfg(test)]
mod tests {
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject};

    /// A new layer of the class `name` (QuartzCore's).
    fn layer(name: &core::ffi::CStr) -> Retained<AnyObject> {
        let class = AnyClass::get(name).expect("QuartzCore is loaded");
        // SAFETY: `+[CALayer layer]` returns a new layer of the receiving class.
        unsafe { objc2::msg_send![class, layer] }
    }

    fn contents(layer: &AnyObject) -> Option<Retained<AnyObject>> {
        // SAFETY: `-[CALayer contents]` returns an object or nil.
        unsafe { objc2::msg_send![layer, contents] }
    }

    fn sublayer_count(root: &AnyObject) -> usize {
        // SAFETY: `-[CALayer sublayers]` returns an `NSArray` or nil.
        unsafe {
            let sublayers: Option<Retained<AnyObject>> = objc2::msg_send![root, sublayers];
            sublayers.map_or(0, |s| objc2::msg_send![&*s, count])
        }
    }

    /// A CAMetalLayer shows its drawables through the `CAImageQueue` it holds as its `contents` from the start, and
    /// never sets it again: emptied for the window server at hide, a parked layer must come back with it, or every frame
    /// it presents is lost (2026-11-25: the picture viewer, opened again within 30 s of a close, never appeared).
    #[test]
    fn a_parked_metal_layer_comes_back_with_the_queue_it_shows_its_frames_through() {
        objc2::rc::autoreleasepool(|_| {
            let root = layer(c"CALayer");
            let metal = layer(c"CAMetalLayer");
            // SAFETY: both are `CALayer`s, in a tree this thread owns.
            unsafe {
                let _: () = objc2::msg_send![&*root, addSublayer: &*metal];
            }
            let queue = contents(&metal).expect("a CAMetalLayer holds its image queue from the start");

            let parked = super::detach_metal_sublayers(&root);
            assert_eq!(sublayer_count(&root), 0);
            assert!(contents(&metal).is_none(), "emptied, so the window server lets go of the last frame");

            super::attach_sublayers(&root, parked);
            assert_eq!(sublayer_count(&root), 1);
            let back = contents(&metal).expect("back with its image queue");
            assert!(core::ptr::eq(&*back, &*queue), "the same queue");
        });
    }
}
