# Nōtrino's patch to gpui_renderer_d3d11 0.3.0

This is the crates.io release of `gpui_renderer_d3d11` 0.3.0, GPUI's Direct3D 11 renderer for Windows. It is patched in
through `[patch.crates-io]` in the workspace `Cargo.toml`. The patch makes one change: a window's picture can be held to
the window's bottom edge. It is one new file, `src/held.rs`, and small edits in `src/directx_renderer.rs`,
`src/gpui_renderer_d3d11.rs` and `Cargo.toml`, each marked `NOTRINO PATCH`. It is also checked in as `notrino.patch`, a
diff that `patch -p1` applies in this directory.

## The bug

Nōtrino's panel sits above its bottom edge: it grows and shrinks at its top. On Windows some of those resizes flashed:
for a frame the panel's contents stood 200 px too high or too low, or were gone.

Windows puts a window's new rect and its new picture on the screen separately. DWM moves the window at its next frame.
GPUI draws into a swap chain that a DirectComposition visual shows at the window's top-left corner, and it presents the
new picture whenever it has drawn it. No documented call puts both on the screen in one frame. When they land in
different frames, the old picture is shown at the new top-left corner, or the new one at the old corner.

## The fix

The bottom edge doesn't move when the panel grows. A picture held to that edge is in its place under the old rect and
under the new one, so it doesn't matter which lands first.

DirectComposition can't tie a visual to the window's bottom edge; `Windows.UI.Composition`, the same compositor's newer
interface, can. `Held` in `src/held.rs` replaces GPUI's `DirectComposition` struct for every window. It shows the same swap
chain through a surface brush that isn't stretched and is aligned to one edge, on a visual that is as large as the
window (`RelativeSizeAdjustment`). A window holds its top-left corner, as upstream, until `hold_edge(hwnd, Edge::Bottom)`
is called for it; the panel's host does that once (`crates/notrino-gpui/src/panel/host/windows.rs`). The edge stays
through a lost graphics device.

Good to know:
- The compositor needs a dispatcher queue on the windows' thread. A thread has at most one, so an existing one is used;
  otherwise the first window makes it. GPUI's message loop runs it.
- `hold_edge` takes effect a moment later, when that queue runs. To change the edge before a resize (a panel that is
  about to grow downward), call it while the window is at rest, not in the same breath.
- `GPUI_DISABLE_DIRECT_COMPOSITION` turns this off with the visual, as it does upstream; `hold_edge` then returns an error.
- The interfaces are public, from Windows 10 1803 on. That the visual takes the window's new size in the very frame
  that first shows it is measured, not documented.

## Measured

On GitHub's `windows-latest` (100 % scaling, no real graphics card), 2026-12-25, reading the screen back over and
over while a window grew and shrank by 200 px. Counted: the resizes that showed any wrong frame.

| | as released | bottom edge held |
|---|---|---|
| A GPUI window, three ways to time the draw | 13, 17 and 70 of 120; again 10, 5 and 70 | 0, 0 and 0 of 120 |
| A bare window, rect and picture racing | 106 and 97 of 120 | 0 and 0 of 480 |
| A bare window, one of the two three frames late | every one | 0 and 0 of 120 |

Setting up the compositor took 3.2 ms, once; DirectComposition took 0.7 ms.

`crates/notrino-gpui/tests/win_resize.rs` is the test. CI runs it on Windows: the panel's window with the picture at
GPUI's next frame and three frames late, again after a lost graphics device, and a window held to its top that grows at
its bottom. No resize may show a wrong frame.

## Updating GPUI

1. Replace everything here but `NOTRINO-PATCH.md` and `notrino.patch` with the new release, and commit it unchanged.
2. In this directory: `patch -p1 < notrino.patch`. When a hunk doesn't apply, make the edit by hand. Commit it, and write
   `notrino.patch` again from the repository's root, `<unchanged>` and `<patched>` being the two commits:
   ```
   git diff --relative=vendor/gpui_renderer_d3d11 <unchanged> <patched> -- vendor/gpui_renderer_d3d11/Cargo.toml vendor/gpui_renderer_d3d11/src > vendor/gpui_renderer_d3d11/notrino.patch
   ```
3. Bump `gpui_renderer_d3d11` in `crates/notrino-gpui/Cargo.toml` with the other GPUI crates, and the version in this
   file.
4. Let CI run `win_resize`, then try the panel's resize on a Windows PC with a real graphics card.

## Upstream

Not sent. The issue or PR link goes here once there is one.

## Removing it

Drop the `[patch.crates-io]` entry, the `exclude` entry, this directory and the host's `hold_bottom` once GPUI can hold a
window's picture to an edge itself, or shows a window's new rect and picture in one frame. `win_resize` stays and says
whether it does.
