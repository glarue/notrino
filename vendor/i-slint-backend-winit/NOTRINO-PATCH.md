# Nōtrino's patch to i-slint-backend-winit 1.18.1

This is the crates.io release of `i-slint-backend-winit` 1.18.1. It is patched in through `[patch.crates-io]` in the
workspace `Cargo.toml`. Each edit is marked `NOTRINO PATCH`. There are three: hidden windows stop retrying frames at the
display rate, a window shown again waits for a fresh frame, and a window hidden for 30 s lets go of its GPU memory. The
first two are in `winitwindowadapter.rs`; the third is there and in `lib.rs`, `renderer/femtovg.rs` and `macos.rs`.

## The bug

On macOS, `WinitWindowAdapter::draw` re-arms a redraw whenever the renderer skips a frame. When a shown window isn't
visible, femtovg's WGPU backend returns `DrawOutcome::Occluded`. That happens when the window is fully covered,
ordered out, or on another Space. The re-armed redraw keeps the `CADisplayLink` unpaused, so `draw` runs again at the
display's refresh rate (up to 120 Hz), for as long as the window stays hidden. No frame is ever produced, so
`SLINT_DEBUG_PERFORMANCE` shows 0 fps.

Measured on 2026-11-20, a covered Browse window cost about 1.3% CPU, against 0.0% for the same app with no window
waiting. Any redraw request on a hidden window starts the loop. Nōtrino's panel is ordered out rather than hidden, so
Slint still thinks it is shown, and an update to its history while it is closed starts the loop too.

## The fix

The change applies only after a window's first frame is up:
- An `Occluded` frame sets `redraw_when_visible` and returns, without re-arming. The display link then pauses.
- The existing `WindowEvent::Occluded(false)` handler draws when either `redraw_when_visible` or `pending_redraw` is
  set.
- wgpu and winit both read `NSWindow.occlusionState`, so the window becoming visible always sends that event.

Two cases keep upstream's behavior:
- A window waiting for its first frame (`reveal_on_first_frame`) still retries every tick.
- Other outcomes (`Skipped`, `Timeout`) still re-arm as before.

## A window shown again

On macOS, hiding a window orders it out but keeps its layer, so showing it again puts its last frame on screen until
the next one is drawn. Upstream holds only a window's first show invisible for its first frame
(`macos::RevealOnFirstFrame`). A window that changed while hidden came back with its old contents for a moment: About
Nōtrino, after a theme change in Settings, showed the old colors first (2026-11-21).

The fix: every show after the first also orders the window front at an alpha of zero, asks for a redraw, and restores
the alpha once a frame is submitted (or times out), as a first show does. While it waits it retries every tick, so a
window shown fully covered keeps trying until it's uncovered, as a first show does.

## A hidden window's GPU memory

On macOS a hidden window kept everything it drew with: its wgpu device and surface (each window has its own), the
FemtoVG canvas with every texture the item caches hold (pictures, glyph atlases, shadows), and the Metal layer with its
pool of three drawables, each the window's size in pixels. Measured on 2026-11-25, after a session that opened Browse and
a near full-screen picture viewer, the closed windows held 104 MB of drawables (IOSurface) and 65 MB of GPU memory
("Owned physical footprint (unmapped) (graphics)"), out of a 440 MB footprint.

The fix, for the FemtoVG WGPU renderer (`WinitWindowAdapter::order_out_releasing_graphics` and around it):
- Hiding a window through Slint parks its graphics (`HiddenGraphics::Parked`), while the window is still ordered in and
  at an alpha of zero so the emptied window never shows: its Metal layer's `contents` are cleared and that is committed
  (`CATransaction flush`), then the layer comes out of the view and that is committed too (`macos::detach_metal_layers`);
  then the window is ordered out. The window server holds a layer's last frame (a drawable's worth) for as long as the
  layer lives, unless it sees the contents cleared while the layer is in the window. The surface, device, canvas and
  layer stay.
- A show within `RELEASE_GRAPHICS_AFTER` (30 s, the one constant; Graham's choice, 2026-11-25) calls the release off and
  puts the layer back (`restore_graphics`): it draws as fast as before. The layer goes back with the `contents` it had
  (`macos::ParkedLayer`): a CAMetalLayer's contents is the `CAImageQueue` its drawables are shown through, set once when
  the layer is made and never again. Put back emptied, the layer showed none of the frames presented to it: the picture
  viewer, opened again within 30 s of a close, rendered every frame and stayed invisible (2026-11-25). `macos::tests`
  checks it: `cargo test --lib --features renderer-femtovg-wgpu` in this directory (in a git worktree nested inside
  another checkout, in a copy of it outside: cargo looks past the workspace that excludes the crate to the outer one).
- After 30 s hidden, `release_timer` lets it all go (`release_parked_graphics`): `clear_graphics_context`, as `suspend`
  does, then the parked layer. The window stays ordered out.
- Showing it after that rebuilds the device, surface and canvas for the same window before anything else
  (`restore_graphics`, through the renderer's `init_surface`, split out of `resume`). Either way the window then waits
  invisible for its fresh frame, as above; `RevealOnFirstFrame` gives up after 250 ms (`overdue`), so a window that can't
  present shows as it is rather than stay invisible holding the keyboard.
- Unless its graphics are kept, `draw` does nothing; the restore asks for a frame.
- A hide asked for while the window draws (from its own rendering notifier, or a change handler run during the render)
  waits until `draw` returns (`in_draw`, `release_after_draw`; upstream's `draw` is now `draw_frame`, wrapped), and the
  timer's release never runs inside a draw either. Run inside the render, `clear_graphics_context` panicked on the
  renderer's notifier `RefCell`, and the frame's present would have found the queue gone. A show before then drops the
  waiting hide.
- When the rebuild fails, the show fails and the window stays hidden (`shown` goes back to `Hidden`), so the next show
  tries again. A window hidden before its native window exists is still created hidden, as upstream.
- `WinitWindowAccessor::release_graphics` and `restore_graphics` do the same for a window the app shows and hides
  itself while Slint keeps it shown (Nōtrino's picture viewer, ordered in and out natively). Its restore also makes the
  window wait invisible for its next frame, and returns the rebuild's error so the app can leave the window out.

Measured with a 900×600 probe window (a 3456×2234 picture, cleared before hiding, 16 thumbnails, 40 lines of text):
- Hidden 5 s: 113 MB, the same as before the patch. Shown again then: first frame 15–24 ms (render 2 ms), as before.
- Hidden 32 s: 69–70 MB, with no IOSurface and no GPU memory left (before the patch: 113 MB, with 17 MB of IOSurface and
  19 MB of GPU memory). Releasing at once on hide reached the same 69 MB, and in a lighter scene matched destroying the
  window (`SLINT_DESTROY_WINDOW_ON_HIDE`).
- Shown again after that: first frame 51–79 ms (render 34–61 ms). The rebuild itself takes 2–4 ms; the frame redraws
  everything from scratch (glyphs, text layout, textures, pipelines). Destroying and recreating the window took 131 ms.
- What the window server keeps: releasing after the window was ordered out left 8.6 MB (one drawable), as did taking the
  layer out at hide without clearing its contents first (the reviewer's measurements and mine, 2026-11-25). Clearing
  the contents and taking the layer out in a single commit didn't help either. Keeping the layer left all three
  drawables, and each show added another layer.

The panel, ordered out natively and shown at once, keeps its graphics: a show would have to wait for a rebuilt first
frame.

## Removing it

Drop the `[patch.crates-io]` entry, the `exclude` entry and this directory once upstream does all three: it stops
retrying occluded frames at the display rate, a window shown again waits for a fresh frame, and a hidden window lets go
of its GPU memory. Check the first by covering an open Browse window with another app: the app should go to 0% CPU.
Check the second by changing the theme in Settings, closing it, and opening About Nōtrino: it shows the new colors at
once. Check the third with `footprint -p <pid>` 30 s after opening and closing Browse and the picture viewer: no IOSurface of
their size, and little "Owned physical footprint (unmapped) (graphics)". Nōtrino calls the accessor's
`release_graphics`/`restore_graphics` (`platform::release_graphics`), which upstream lacks: replace those first.
