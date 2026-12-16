# Windows panel spike (throwaway)

A small `.exe` that tries the riskiest parts of the planned Windows panel host before the real port starts. It takes
a Slint 1.18.1 winit window and restyles it with Win32 calls. It renders with wgpu (DX12, or whatever wgpu picks) or
with OpenGL. None of it is app code: the exe depends on neither `notrino` nor `notrino-core`, and it uses stock
Slint, not the repo's `vendor/` backend.

## What the exe does

- Opens a borderless window of 560×360 logical px with a transparent background. Inside it sits an opaque, rounded
  dark card with a soft drop shadow, a text field, the renderer line and a hint line. The window is centered on the
  primary monitor's work area, a sixth of the way down.
- Restyles the window with Win32: adds `WS_EX_TOOLWINDOW` and removes `WS_EX_APPWINDOW` (no taskbar button), sets
  `HWND_TOPMOST`, and makes the DWM calls listed below.
- Registers the global hotkey `Ctrl+Shift+Space` with `global-hotkey` 0.9, the app's version and default.
  - **Show:** remembers `GetForegroundWindow()`, shows the panel without activating it, then calls
    `SetForegroundWindow(panel)`. If that call fails, it retries once with `AttachThreadInput`. It then calls
    `SetFocus` and focuses the text field.
  - **Hide (hotkey or Esc):** `SetForegroundWindow(remembered)`, then `ShowWindow(SW_HIDE)`.
  - **Hide on deactivation** (winit `Focused(false)`, for example a click on another window): hides the panel but
    does *not* restore the remembered window. This is a deliberate change from the brief, because the window you
    clicked should keep focus.
- **`Ctrl+Q`** quits while the panel has focus. Ctrl+C in its console window works too.
- Logs everything to `win-panel-spike.log` next to the exe, and to the console. The log is appended to, and each
  run starts with a `===` line.

## How to run it (Graham)

1. Download the exe. In GitHub, open Actions → **Windows panel spike** → the latest run on `spike/windows-panel` →
   the artifact **win-panel-spike** (a zip). Unzip it into a folder of its own, such as `Downloads\win-panel-spike`.
2. Open Windows Terminal in that folder and run `.\win-panel-spike.exe`, or add one of the flags below.
   Double-clicking works too, but the exe is a console app, so a console window opens next to the panel.
3. SmartScreen: the exe is unsigned, so Windows may show "Windows protected your PC". Click **More info → Run
   anyway**. If Windows blocks it outright, right-click the exe → Properties → tick **Unblock** → OK.
4. Run it once per flag. Send back `win-panel-spike.log`, plus screenshots (Win+Shift+S) of anything odd.

## Flags

| Flag | What it tests |
|---|---|
| *(none)* or `--wgpu` | Slint's FemtoVG-wgpu renderer with default backends: DX12 + Vulkan on Windows (Slint masks GL). DX12, if picked, presents through DirectComposition (`DxgiFromVisual`). The log says which backend and adapter wgpu actually chose. |
| `--dx12` | wgpu limited to DX12, with `DxgiFromVisual` presentation. **The planned path:** are the corners transparent? |
| `--dx12-hwnd` | wgpu limited to DX12 with the default `DxgiFromHwnd` swapchain. The control: expect black corners, since this swapchain is opaque only. |
| `--vulkan` | wgpu limited to Vulkan. The control in case `--wgpu` lands on Vulkan. |
| `--gl` | The FemtoVG OpenGL renderer (glutin: WGL first, EGL as the fallback). The planned fallback. |
| `--acrylic` | The second visual mode, combined with any renderer flag. The card fills the window and is translucent. Sets DWM `USE_IMMERSIVE_DARK_MODE`, `WINDOW_CORNER_PREFERENCE = ROUND`, `DwmExtendFrameIntoClientArea(-1)` and `SYSTEMBACKDROP_TYPE = TRANSIENTWINDOW` (Acrylic). Without it, the spike sets `DONOTROUND` and `BORDER_COLOR = NONE`. |
| `--noredir` | Creates the window with `WS_EX_NOREDIRECTIONBITMAP` (through the winit attributes hook), the classic DirectComposition setup. Try it with `--dx12` if `--dx12` alone gives black corners. With `--gl`, expect nothing to show. |
| `--selftest` | For CI. No hotkey and no hide on deactivation. Shows the panel, waits 2 s, then captures the screen under the window plus 24 px around it with GDI `BitBlt` from the screen DC. Saves `selftest-<mode>.png` next to the exe, logs pixel checks, and exits 0 if Slint rendered a frame (1 if not, 2 on a setup error, 3 on the 30 s watchdog). |

Suggested order: `--dx12`, `--gl`, `--wgpu`, `--dx12-hwnd`, then `--dx12 --acrylic` and `--gl --acrylic`, then
`--dx12 --noredir` if needed.

## Checklist

On screen:

- [ ] The panel appears near the top center, above other windows (try clicking an ordinary window after showing it
  with the hotkey).
- [ ] No taskbar button while it's shown, and none in Alt+Tab. A button may flash at startup; see the open questions.
- [ ] The corners around the rounded card show the desktop, not black or white squares. The soft shadow fades into
  the desktop.
- [ ] No faint rectangle, 1 px border or DWM shadow around the full 560×360 window (only around the card).
- [ ] The renderer line names the right GPU, for example `wgpu Dx12: AMD Radeon …` or `OpenGL: ATI Technologies … |
  AMD Radeon … | 4.6 …`, not WARP ("Microsoft Basic Render Driver") or "GDI Generic".
- [ ] Hotkey from another app (Notepad, Explorer): the panel shows, and typing goes straight into the field, with no
  click needed.
- [ ] Hotkey again, or Esc: the panel hides, and typing goes back to the previous app.
- [ ] A click on another window hides the panel, and that window keeps focus.
- [ ] `--acrylic`: the card shows a blurred, tinted desktop with round corners.
- [ ] Moving the panel to a monitor with a different scale isn't tested; the panel always shows on the primary
  monitor.

In the log:

- [ ] `RenderingSetup:` gives the backend, adapter and driver.
- [ ] `exstyle … -> …` has TOOLWINDOW (0x80) set and APPWINDOW (0x40000) clear. The `+300 ms` lines show it was
  still that way later; winit can rewrite it.
- [ ] `DwmSetWindowAttribute(...) -> HRESULT 0x00000000` for each attribute (non-zero = failed; Acrylic needs build
  22621 or later, and the log's first line gives the build).
- [ ] Each `SHOW (hotkey)`: `SetForegroundWindow(panel) -> 1` without the fallback, and `after: foreground …(this
  process)`.
- [ ] Each `HIDE (hotkey|Esc)`: `SetForegroundWindow(remembered …) -> 1`, and the `+300 ms` foreground is that
  window.
- [ ] `--selftest`: `corner looks transparent: true` and `card shows: true`.

## Read from the 1.18.1 sources (registry), not run

- **wgpu DX12 transparency is reachable through Slint's public API.** `BackendSelector::require_wgpu_30(
  WGPUConfiguration::Automatic(settings))` takes `WGPUSettings`, whose public `backend_options.dx12.
  presentation_system` takes `Dx12SwapchainKind::DxgiFromVisual`. `WGPUSettings` is `#[non_exhaustive]`, so start
  from `WGPUSettings::default()` and set the fields. The env var `WGPU_DX12_PRESENTATION_SYSTEM=visual` also works.
  `settings.backends = Backends::DX12` gives DX12 only. `require_d3d()` does *not* work with FemtoVG-wgpu: the
  winit backend accepts only `WGPU30` there.
- In wgpu-hal 30, a DX12 surface made from an HWND advertises only `CompositeAlphaMode::Opaque`. A visual-based
  surface (`DxgiFromVisual`) advertises `PreMultiplied` and `PostMultiplied`. Slint's FemtoVG-wgpu renderer
  (`composite_alpha_mode`) picks PreMultiplied, then PostMultiplied, for a transparent window; when the surface
  offers neither, it stays Opaque. So the default DX12 setup cannot give transparent corners, and `DxgiFromVisual`
  should.
- On every platform except macOS, Slint's winit backend always creates the window with `with_transparent(true)`.
  winit then calls `DwmEnableBlurBehindWindow` with an empty region, unless `no_redirection_bitmap` is set.
- `BackendSelector::select()` refuses wgpu when no hardware adapter exists, unless `SLINT_WGPU_CPU=1` is set. CI
  sets it so the runner can use WARP.
- **winit rewrites `GWL_EXSTYLE` wholesale** (`WindowFlags::apply_diff`) whenever one of its own window flags
  changes. Slint's `show()`/`hide()` (winit `set_visible`), minimize, maximize and window-level changes all do this.
  The rewrite drops `WS_EX_TOOLWINDOW`, and drops `WS_EX_TOPMOST` unless winit's `ALWAYS_ON_TOP` is set. The spike
  therefore shows and hides with Win32 `ShowWindow` only, never Slint's `show`/`hide` after the first one.

## Not verified without Windows

- No Windows run of any kind. `cargo check --target x86_64-pc-windows-msvc` and clippy pass on macOS, and no build
  script needed MSVC. The CI job is the first real build and link.
- Whether transparency, DirectComposition with or without the redirection bitmap, Acrylic on a winit borderless
  window, the foreground handoff and the hotkey actually behave as intended.
- Whether GDI `BitBlt` from the screen DC captures DirectComposition content. A black PNG from `--dx12` alone doesn't
  prove the window was black; check it by eye.
- Whether `Ctrl+Q` reaches Slint as text `"q"` (the spike also accepts `\u{11}`).

## Open questions

1. **wgpu DX12 transparency through Slint:** the API exists (see above). Does `--dx12` (DComp visual, redirection
   bitmap kept) actually show clean, antialiased corners on the AMD driver, or does it need `--noredir`? Are colors
   right (premultiplied alpha, sRGB)?
2. Which backend does plain `--wgpu` pick on the AMD PC? If it's Vulkan, are the corners opaque? Then the port must
   pin DX12.
3. Does the system backdrop (Acrylic) apply to a winit undecorated window, which keeps `WS_CAPTION` and removes the
   frame in `WM_NCCALCSIZE`? Does it need the DComp path to show through the translucent card?
4. Is the `WM_HOTKEY` grant enough for `SetForegroundWindow` every time, including over elevated apps, full-screen
   apps and a freshly focused Start menu? Is the `AttachThreadInput` fallback ever needed?
5. Startup: Slint creates and shows the winit window before the spike can restyle it, so the spike creates it off
   screen and restyles it on the first timer tick. Does a taskbar button flash? The real host should pass winit
   attributes up front (`with_winit_window_attributes_hook`: `with_skip_taskbar`, `WindowLevel::AlwaysOnTop`).
   Then winit's own flags agree with the restyle, and an `apply_diff` can't undo it.
6. GL fallback: does WGL give a transparent pixel format on AMD, so the GL corners are transparent too?
7. CI runners have no GPU: `--wgpu`/`--dx12` there run on WARP, and `--gl` will likely fail (GDI Generic is GL 1.1).
   This is expected; the CI PNGs only show that the plumbing works.
