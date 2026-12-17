# Slint vs GPUI panel benchmark on Windows (throwaway spike)

The Windows version of the benchmark in [README.md](README.md). It asks whether GPUI beats Slint on Windows for memory,
latency and idle CPU, and whether GPUI can make a proper panel window there. A proper panel has transparent rounded
corners, no taskbar button, stays on top, takes typing as soon as it shows, and gives focus back when it hides.

The three stacks are the same panel as on macOS (640×220 logical px, transparent window, opaque #1e1f24 card with
12 px corners, a multi-line field inset 16 px, 15 px system font):

| stack | renderer on Windows |
|---|---|
| `slint` | Slint 1.18.1, femtovg on wgpu 30, **DX12 only**, presenting through DirectComposition (`Dx12SwapchainKind::DxgiFromVisual`). This is the path planned for Nōtrino on Windows. |
| `slint-gl` | the same exe on femtovg's OpenGL renderer (glutin: WGL, falling back to EGL) |
| `gpui` | GPUI 0.3.0 on its own Windows platform: a D3D11 renderer with a premultiplied-alpha swapchain on a DirectComposition visual |

All three get the same Win32 treatment from one shared file, [common/win_panel.rs](common/win_panel.rs):
- `WS_EX_TOOLWINDOW` without `WS_EX_APPWINDOW`, so no taskbar button and no Alt+Tab entry.
- Topmost, centered on the primary monitor's work area, with DWM corner rounding and the DWM border turned off.
- **Show:** remember `GetForegroundWindow()`, show without activating, then `SetForegroundWindow(panel)` (with one
  `AttachThreadInput` retry) and `SetFocus`.
- **Esc:** `SetForegroundWindow(remembered window)`, then `SW_HIDE`.
- The hotkey is **Ctrl+Alt+Shift+F19**. It toggles the panel.

## Running it (Graham)

1. **Download.** On GitHub, open Actions → **GPUI bench (Windows)** → the latest run on `spike/gpui-bench` → the artifact
   **gpui-bench-win** (a zip). Unzip it into a folder of its own, such as `Downloads\gpui-bench-win`. The folder
   holds `harness.exe`, `slint-panel.exe`, `gpui-panel.exe` and this file. CI's own smoke-run output in `logs\` and
   `results*` can be deleted.
2. **SmartScreen.** The exes are unsigned, so Windows may say "Windows protected your PC". Click **More info → Run
   anyway**. If Windows blocks one outright, right-click it → Properties → tick **Unblock** → OK.
3. **Prepare.** Plug in a laptop. Quit busy apps, and close anything that runs as administrator: an elevated window
   in front would swallow the synthetic keys. Use a normal (not administrator) Windows Terminal or PowerShell window.
4. **Run.** In that folder, run:

   ```
   .\harness.exe --run
   ```

   It checks that the panel exes are there, says what it will do, counts down 5 s, and then runs 3 rounds of
   (slint, slint-gl, gpui) with 20 cycles each. **Don't touch the keyboard or mouse for about 13 minutes**, until
   `SUMMARY` appears. It keeps the screen awake while it runs. Ctrl+C stops it and closes the panel it launched.
   - Quick look first: `.\harness.exe --run --rounds 1 --cycles 5` (about 3 minutes).
   - One stack only: `--stacks gpui` (comma-separated).
5. **Send back:** `results-<run id>.txt`, the `logs` folder, and screenshots (Win+Shift+S) of any panel that looks
   wrong (see the checklist below). `results.jsonl` has the same numbers as JSON.

## Hand checklist

Each panel has a manual mode: `--show` shows it once at launch, as the hotkey would.

```
.\slint-panel.exe --show
.\slint-panel.exe --show --gl
.\gpui-panel.exe --show
```

Corner artifacts on GPUI's panel (white lines at the top corners, a ghost of the square window at the bottom; seen
on run 20261217-143403): `gpui-panel.exe` takes `--popup-style` (swap GPUI's caption/frame styles for `WS_POPUP`) and
`--no-frame-render` (`DWMWA_NCRENDERING_POLICY = DWMNCRP_DISABLED`), alone or together, to see which one removes them.
The `ready` line records both.

Esc hides the panel. Run the command again to show it again, and press Ctrl+C in the console to quit. Most keyboards
have no F19 key, so the hotkey is only for the harness. Check each of the three:

- [ ] **Corners:** around the rounded card you see the desktop, not black, white or gray squares. Check over a light
  window. Note anything around the whole 640×220 rectangle too: a border line, a shadow, or a faint gray box.
- [ ] **Taskbar:** no taskbar button while the panel is shown, and no Alt+Tab entry. A button that flashes at launch
  is worth noting too.
- [ ] **On top:** click a normal window behind the panel. The panel should stay in front.
- [ ] **Typing:** type right away, without clicking. The text should appear in the field with a blinking caret. Try
  Backspace and Enter. If you use a dead key or an IME, try an accented letter.
- [ ] **Focus back:** Esc hides the panel, and typing goes straight back to the console you started it from.
- [ ] The text looks crisp and the same size in all three. The caret blinks at your system rate.

## What the run measures on Windows

It uses the same cycle as on macOS (README.md, "Harness contract"): hotkey → `frame`, 10 keys 60 ms apart, Esc →
`hidden`, then a 30 s hidden idle and a 10 s shown idle. The log contract is the same too. The panels write
`logs\<stack>.jsonl` next to the exe.

- **Keys:** `SendInput`. The hotkey is sent globally, because `RegisterHotKey` fires on injected input. A typed key
  or Esc goes only while `GetForegroundWindow()` belongs to the panel's process, because SendInput is global. A key
  that can't go is skipped and counted as dropped. If Esc can't go, the hotkey hides the panel instead, and the
  harness counts that. The keys are virtual-key codes `A`..`J` with their scan codes, so the text goes through the
  normal route a person's typing takes (`WM_KEYDOWN` → `TranslateMessage` → `WM_CHAR`, and IMM32 for GPUI).
- **Per cycle,** the harness also checks whether the panel owned the foreground once `frame` was in, and whether the
  window that was in front before the hotkey was back in front after the hide. The summary has rows for both.
- **CPU %:** `GetProcessTimes` (user + kernel) deltas over the idle window. 100% is one core.
- **Memory,** at the end of each idle window:
  - private bytes (`PrivateUsage`) and working set (`WorkingSetSize`) from `GetProcessMemoryInfo`;
  - GPU memory from the PDH counters `\GPU Process Memory(pid_<PID>_*)\Dedicated Usage` and `Shared Usage`, summed
    over the process's instances (one per adapter). The counter set is read as `(*)` and filtered by name.

  If PDH fails, the cells show `-` and the line says why.
- **Wakeups and context switches:** not measured on Windows (printed as `-`).
- **Binary size:** from the exe path. `slint` and `slint-gl` are the same exe.
- Each panel's `ready` names the renderer it actually got. For Slint that's the rendering notifier's `GraphicsAPI` (the
  wgpu adapter and backend, or the GL vendor, renderer and version). A silent fallback from GL to wgpu shows up there.
  For GPUI it's `d3d11` with the DXGI adapter. `ready` also logs the window's style, ex-style, client size in px and
  the primary monitor's DPI. Each `shown` logs whether the panel became foreground and whether it still had
  `WS_EX_TOOLWINDOW` and `WS_EX_TOPMOST`.
- The run's header line gives the Windows build, the CPU, the primary display's resolution and refresh rate, and the
  power state.

## What GPUI's `PopUp` and transparency do on Windows

Read from the gpui_platform_windows 0.3.0 and gpui_renderer_d3d11 0.3.0 sources; nothing here was run.

- **`WindowKind::PopUp`** creates the window with `WS_EX_TOOLWINDOW | WS_EX_TOPMOST` and window style `0`. That is an
  overlapped window, to which Windows adds a caption. GPUI hides the title bar by keeping the top edge in
  `WM_NCCALCSIZE`, and turns off a pop-up's Windows 11 DWM border (`DWMWA_BORDER_COLOR = NONE`). There's no
  `WS_EX_APPWINDOW`, so it gets no taskbar button.
- **DirectComposition** is on by default (`GPUI_DISABLE_DIRECT_COMPOSITION` turns it off). The window gets
  `WS_EX_NOREDIRECTIONBITMAP`, and D3D11 draws into a swapchain made with `CreateSwapChainForComposition`
  (flip-sequential, `DXGI_ALPHA_MODE_PREMULTIPLIED`, 3 buffers, `Present(0, 0)`), shown on a DComp visual. That gives
  per-pixel transparency.
- **`WindowBackgroundAppearance::Transparent`** clears each frame to transparent. It also calls the undocumented
  `SetWindowCompositionAttribute` with `ACCENT_ENABLE_TRANSPARENTGRADIENT`. (`Blurred` uses the acrylic accent; Mica
  uses `DWMWA_SYSTEMBACKDROP_TYPE`.)
- **The HWND** comes from `raw-window-handle` (`HasWindowHandle` on `gpui::Window` gives `RawWindowHandle::Win32`).
- **What the spike adds:**
  - DWM corner rounding off, as for the Slint window.
  - A size for the window. With `show: false`, GPUI only applies its placement on its first `activate()`, which also
    injects a fake Alt press. The spike never calls `activate()`, so it sizes the hidden window itself: a 640×220
    logical client area at the primary monitor's DPI.
  - The show, hide and foreground handoff, which the spike does with Win32 calls. It leaves GPUI's window style and
    focus alone.
- **Focus and IME.** On activation GPUI lets `DefWindowProc` set the keyboard focus. It handles `WM_KEYDOWN` before
  `TranslateMessage`, and `WM_CHAR` / `WM_IME_COMPOSITION` (IMM32, not TSF) feed the focused input handler. The macOS
  lesson (README item 15) was that a restyle lost GPUI's first responder. The Windows restyle changes only ex-style
  bits (none for GPUI's window, which already has `WS_EX_TOOLWINDOW`) and DWM attributes, and those don't move
  keyboard focus. Whether typed text arrives is measured on every keystroke: a key that doesn't produce a `text`
  event counts as dropped.
- **`WindowingRequest::Headless`** must not be used on Windows. There it means no graphics at all, and opening a
  window fails. (On macOS it's GPUI's name for the Accessory activation policy, which is why the macOS panel uses it.)
- **GPUI's Windows frame pacing:** a `VSyncProvider` thread calls `DwmFlush()` every display refresh for as long as
  the app runs. On every vsync it invalidates every GPUI window (`RedrawWindow`), hidden ones included. A frame is
  drawn only when the window is dirty. On macOS, by contrast, GPUI paused its display link when idle.

## Not equivalent on Windows

Between the three stacks:

1. **Renderer and presentation.**
   - `slint`: wgpu DX12 on a DComp visual (premultiplied alpha).
   - `slint-gl`: WGL/EGL on the window's redirection surface. Its corners are transparent only if the GL pixel format
     has alpha. If they aren't, that's a finding; the spike doesn't fix it.
   - `gpui`: D3D11 on a DComp visual, with `WS_EX_NOREDIRECTIONBITMAP`.
2. **Window style.**
   - Slint: winit's undecorated window. It keeps `WS_CAPTION` and removes the frame in `WM_NCCALCSIZE`, and the spike
     adds `WS_EX_TOOLWINDOW` after it's created.
   - GPUI: its own pop-up (style 0 plus a caption Windows adds, with the top edge kept in `WM_NCCALCSIZE`), already
     `WS_EX_TOOLWINDOW | WS_EX_TOPMOST`.
   - `ready` logs the style, ex-style and client size of each, so any difference in frame is visible.
3. **Launch.**
   - Slint draws the first frame of its winit window before it shows the window, parked at (-10000, -10000). winit
     then shows it, activated. The spike restyles it at once and hides it as soon as that frame is in, so `ready` can
     name the renderer. A taskbar button may flash at launch.
   - GPUI's window is created hidden and presents nothing before the first show.
   - So Slint's cycle 1 is warmer than GPUI's on Windows. On macOS both were cold.
4. **Idle behavior.**
   - GPUI's vsync thread runs every refresh, even while the panel is hidden (above). Slint/winit sleeps until an event
     arrives, except for Slint's caret blink timer (on macOS it kept firing while the panel was hidden).
   - Nōtrino's vendored Slint patches (README item 9) target macOS occlusion and GPU-memory release, and don't come
     into play on Windows. The panel is hidden with `SW_HIDE`, so Slint doesn't know it's hidden.
5. **Frame point.**
   - Slint's `frame` and `typed_frame` come at AfterRendering: after the wgpu queue submit or the GL draw, before the
     present or swap.
   - GPUI's come at the end of the update that drew the frame: after `Present(0, 0)` and the DComp commit.
   - GPUI paces its draws with its vsync thread, and it draws right after input.
6. **`focused` point.**
   - Slint: winit's `WM_SETFOCUS` → `Focused(true)` → `FocusIn`, through the `changed has-focus` handler.
   - GPUI: `WM_ACTIVATE` → its active-status callback, delivered asynchronously → the activation observer.
7. **Typing route.**
   - Slint/winit: `WM_KEYDOWN` / `WM_CHAR`, with winit's IME handling.
   - GPUI: `WM_KEYDOWN` dispatched as a GPUI key-down first, then `WM_CHAR` → its input handler, with IMM32.
   - GPUI's field is still the spike's minimal one (README item 5).
8. **Executable manifest.** GPUI's exe embeds one: PerMonitorV2 DPI, **Segment Heap**, Common Controls 6. The Slint exe
   has none: winit sets PerMonitorV2 at runtime, and the process uses the default NT heap. Segment Heap usually lowers
   private bytes. Nōtrino could get that too, with a manifest of its own.
9. **Text.**
   - Both use Segoe UI: GPUI maps its system font to Segoe UI through DirectWrite, and Slint's fontique picks the
     system UI font.
   - Rasterization differs: DirectWrite (GPUI) against femtovg's glyph atlas (Slint).
   - GPUI's line height is fixed at 18 px. Segoe UI's natural line height at 15 px is about 20 px.
10. **Hotkey hop.** Both stacks start from the same `WM_HOTKEY` (global-hotkey 0.9, `RegisterHotKey` with
    `MOD_NOREPEAT`, on a hidden window on the main thread).
    - Slint hops with `invoke_from_event_loop`, a winit user event.
    - GPUI hops through a channel to a foreground task, woken by a posted message.
11. **Executable size.** The Slint exe carries both renderers (wgpu/DX12 and GL). GPUI's carries precompiled HLSL.

Against the macOS measurements:

12. **Memory isn't comparable.**
    - On Apple silicon, memory is unified. The macOS footprint (`phys_footprint`) includes the GPU's allocations:
      IOSurface drawables, IOAccelerator and Metal buffers.
    - With a discrete AMD GPU on Windows, swapchain buffers, textures and atlases mostly live in VRAM. They show up as
      **GPU dedicated**, not in private bytes or working set.
    - **GPU shared** is system RAM mapped for the GPU, and may partly overlap the process's commit.
    - So compare the stacks within Windows. Don't compare Windows private bytes with the macOS footprint, and don't
      add the four rows together.
13. **Activation model.** On macOS the panels are non-activating: the app never becomes active, and the panel is key
    without activation. Windows has no such thing, so the panel takes the foreground (`SetForegroundWindow`) and hands
    it back on hide. A foreground change costs more than making a panel key, and both stacks pay it.
14. **Key delivery.**
    - macOS posted typed keys to the panel's pid.
    - Windows injects them globally, and only while the panel is foreground. The key-up of Esc reaches the window that
      gets the foreground back. That's harmless: it's a key-up without its key-down.
15. **No wakeup or context-switch counts on Windows,** and no system shadow is requested. On macOS the panels had the
    system shadow. On Windows, whether DWM draws a shadow around either kind of window is a hand check.
16. **The caret** blinks at `GetCaretBlinkTime()` × 2 in both stacks (Slint's rule on Windows), not at macOS's
    `NSTextInsertionPointBlinkPeriod`.
17. **CI smoke numbers are meaningless.** The runner has no GPU: Slint runs on WARP (`SLINT_WGPU_CPU=1`), GL likely on
    GDI Generic, and GPUI on the Basic Render Driver. There may be no interactive desktop either. The smoke run only
    proves that the build, launch, logs and results plumbing work.

## Not verified (built on a Mac)

- **Nothing here has run on Windows.**
  - `cargo check` and clippy pass for `x86_64-pc-windows-msvc` on macOS for all three crates.
  - For gpui-panel that needed a stand-in for `llvm-rc` (gpui's build script embeds its Windows manifest with a
    resource compiler).
  - A release build of gpui needs `fxc.exe` from the Windows SDK to compile its HLSL. CI does the real builds.
- **Untested behavior:**
  - DComp transparency on the AMD driver, for both GPUI and Slint.
  - Whether `slint-gl` gets an alpha pixel format.
  - The size GPUI's hidden window gets from the spike.
  - The foreground handoff on every show.
  - The PDH wildcard read of `GPU Process Memory`.
  - The harness's Ctrl+C handling.

## Results, run 20261217-143403 (Graham's PC; median of 3 rounds; full output in `windows-results-20261217-143403.txt`)

Ryzen 9 7950X, NVIDIA RTX 5070 Ti (driver 32.0.16.1742), 5120×2160 at 120 Hz, 144 dpi, Windows 11 (build 22631).
Every show took the foreground, every hide gave it back, no key was dropped, and `WS_EX_TOOLWINDOW`/`WS_EX_TOPMOST`
held on every show for all three stacks.

| | Slint, wgpu DX12 (planned Windows path) | Slint, OpenGL | GPUI (D3D11) |
|---|---|---|---|
| Hotkey → frame p50 / p95 | 14.9 / 16.6 ms | 13.1 / 16.7 ms | **9.7 / 11.0 ms** |
| Hotkey → frame, cold | **17.5 ms** | **17.5 ms** | 18.5 ms |
| Key → frame p50 / p95 / max | 11.3 / 12.5 / 25.1 ms | 9.3 / 10.9 / 11.9 ms | **4.3 / 6.2 / 6.6 ms** |
| Private bytes | 151 MB | 71 MB | **68 MB** |
| Working set | 105 MB | 73 MB | **55 MB** |
| GPU dedicated / shared | 70 / 37 MB | **17** / 12 MB | 19 / **1** MB |
| Idle CPU, hidden / shown | ~0 / 0.3% | 0 / 0 | ~0 / ~0 |
| Release binary | 16.5 MB | 16.5 MB | **12.4 MB** |

GPUI's `frame`/`typed_frame` come after its Present on Windows, Slint's before (item 5), so the latency comparison
favors Slint, and GPUI is still faster. GPUI's always-on vsync thread (item 4) cost no measurable idle CPU.
`slint-gl`'s round 1 had 124 MB private bytes; rounds 2 and 3 had 71 MB.
