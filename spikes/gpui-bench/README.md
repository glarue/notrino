# Slint vs GPUI: quick-capture panel benchmark (throwaway spike)

Should Nōtrino (a Slint menu-bar notes app) consider GPUI? This spike builds the same minimal capture panel twice, once
in Slint set up the way Nōtrino sets it up and once in GPUI. One harness drives and measures both the same way:
hotkey-to-caret latency, keystroke-to-screen latency, idle CPU and memory, and binary size. It's spike code, so there
are no tests and no polish. The measurement points and every known difference between the two panels are documented
below.

```
spikes/gpui-bench/
  slint-panel/   Slint 1.18.1, winit backend, femtovg on wgpu (Metal); Nōtrino's vendored winit + core patches
  gpui-panel/    gpui 0.3.0 + gpui_platform 0.3.0 (crates.io), native Metal renderer
  harness/       Rust CLI: posts the hotkey and keys, reads the panels' logs, samples CPU and memory
  run.sh         builds all three (release), runs interleaved rounds, prints the summary
  results.jsonl  one JSON line per round (appended by the harness)
  common/        win_panel.rs: the Windows panel host both panels include
```

**Windows:** the same benchmark builds and runs on Windows 11 (CI: `.github/workflows/gpui-bench-win.yml`, artifact
`gpui-bench-win`; run `.\harness.exe --run`). See [README-WINDOWS.md](README-WINDOWS.md).

Each crate is standalone (an empty `[workspace]`), and `rust-toolchain.toml` pins all three to Rust 1.100.1: gpui 0.3.0
needs a newer rustc than the Mac's 1.92 stable (`slice_as_array`). The pin applies to this directory only, so the global
stable toolchain is unchanged.

## Running it

```
cd spikes/gpui-bench
./run.sh                    # 3 rounds x (slint, gpui), 20 cycles each: about 1.5 min per panel per round, ~10 min
ROUNDS=1 CYCLES=5 ./run.sh  # a quick look
```

- **Permissions:** the terminal that runs `run.sh` needs **Accessibility** (System Settings > Privacy & Security >
  Accessibility), because it posts keyboard events (`CGEventPost` for the hotkey, `CGEventPostToPid` for every other
  key). The harness checks `AXIsProcessTrusted()` and stops if it's missing. Restart the terminal after granting it.
- **Hotkey:** **Ctrl+Opt+Cmd+F19**. It doesn't clash with Nōtrino's Cmd+Shift+Space, so Nōtrino can keep running. Nothing
  checks whether another app holds this combo. If one does, the panel fails to register it and exits, and the
  harness reports that no `ready` arrived.
- **Other keys** (the typed characters and Esc) are posted to the panel's pid only, never globally, so they can't
  reach another app.
- **Conditions:** use AC power with Low Power Mode off (GPUI caps its frame rate in Low Power Mode; `run.sh` warns), and
  quit busy apps. The panel appears in the middle of the main screen for about 1 s per cycle, so leave the machine
  alone while it runs.
- `run.sh` refuses to start if a `slint-panel` or `gpui-panel` process is already running. It kills only the pid it
  launched, after each round and on Ctrl-C.
- **Output:** a table per round, then `SUMMARY` (the median over rounds with min..max for each headline number). Each
  round is also one line in `results.jsonl` (`run_id` ties the rounds of one run together). The full output goes to
  `last-run.log`, and each launch's event log is kept as `~/Library/Logs/notrino-bench/<run_id>-<stack>-r<round>.jsonl`.
- `harness --summary --run-id <id>` prints the summary again. `harness --stack slint|gpui [--pid N] [--cycles N]
  [--hidden-idle S] [--shown-idle S]` runs one round against a panel you started yourself.

## The panel (identical in both)

- Accessory app: no Dock icon, no tray, never activated.
- One window, created hidden at launch and never destroyed: 640×220 logical px, borderless, transparent. It holds an
  opaque card (#1e1f24) with 12 px corners filling the window. The card holds a multi-line, word-wrapping text field
  inset 16 px: system font (SF) at 15 px, #e6e6e6 text, and a 2 px caret.
- A non-activating floating panel: an NSPanel with `NSWindowStyleMaskNonactivatingPanel` (Borderless | NonactivatingPanel),
  `_setPreventsActivation:`, `floatingPanel`, level `NSFloatingWindowLevel` (3), collection behavior CanJoinAllSpaces |
  FullScreenAuxiliary, `hidesOnDeactivate` off, and the system shadow. It takes key focus without activating the app.
- Hotkey: center on the main screen, alpha 1, `orderFrontRegardless` + `makeKeyWindow` (as Nōtrino's
  `PanelHost::show_at`), then focus the field. The hotkey toggles. **Esc** hides with `orderOut:` and keeps the draft
  text. The same window is ordered in and out every time.
- The caret blinks by Slint's rule on macOS. A cycle of `NSTextInsertionPointBlinkPeriod` from the user defaults
  (default 1000 ms), or no blink when Accessibility asks for a non-blinking caret, toggling every half cycle. It stays
  visible after each edit or move, and blinks only while the window is key and the field focused. Both panels log the
  cycle they use as `blink_cycle_ms` in `ready`.

## Log contract (both panels)

Each panel appends JSON lines to `~/Library/Logs/notrino-bench/<stack>.jsonl` (`slint` or `gpui`), for example
`{"stack":"gpui","ev":"frame","t_us":1765900000123456}`. Here `t_us` is wall-clock Unix time in microseconds, the
same clock the harness uses. `run.sh` empties the file before each launch.

| ev | when |
|----|------|
| `ready` | once, after the hidden panel exists, is restyled and the hotkey is registered. Has `pid` and `blink_cycle_ms`. |
| `hotkey` | first line of the global-hotkey handler (global-hotkey 0.9's Carbon handler, main thread), before the hop to the UI loop |
| `shown` | right after `orderFrontRegardless` + `makeKeyWindow` return |
| `focused` | once per show: the text field has keyboard focus as the framework sees it (see below) |
| `frame` | the first frame drawn after `focused` (see "frame" below) |
| `text` | the field's text changed (an edit); has `len`, the text's length in characters |
| `typed_frame` | the first frame drawn after a `text`; has `len` as of the latest edit it shows |
| `hidden` | right after `orderOut:` returns |

**`focused`**
- Slint: the TextInput's `has-focus` turns true. On the first show that happens at once, by the programmatic
  `focus()`. Later shows keep the focus item, so it happens when winit reports the window key: `set_active(true)`
  gives `FocusIn(WindowActivation)`. It's reported through a `changed has-focus` handler, which Slint runs on its
  change-handler pass before rendering. The show code also checks `has-focus` right after the focus call.
- GPUI: the window's activation observer sees the window active (GPUI's `active` flag, delivered asynchronously after
  `windowDidBecomeKey:`) with the field's `FocusHandle` focused. GPUI keeps focus across hides, so this is the
  activation.

**`frame` and `typed_frame`.** Neither waits for the GPU or for the display, so both mark "this frame's work is handed
to the GPU".
- Slint: the first `RenderingState::AfterRendering` notification. In i-slint-renderer-femtovg 1.18.1 that comes after
  the frame's commands are submitted to the wgpu queue (`queue.submit`), and before `present()` of the surface texture.
- GPUI: GPUI has no post-present hook. The text element's `paint` arms a `cx.defer`, which runs at the end of the GPUI
  update that drew the frame. That update draws (`Window::draw`) and then presents (`Window::present` →
  `MetalRenderer::draw`), so the deferred log runs after the Metal command buffer is committed with
  `presentDrawable:` scheduled. In the synchronous draw GPUI does inside `windowDidBecomeKey:`, it runs after
  `waitUntilScheduled` + `present`.
- So GPUI's point also includes scheduling the present, and Slint's doesn't. The gap should be well under 1 ms.

## Harness contract

Per round, against a panel that has logged `ready` (with the pid `run.sh` launched):

1. Wait 2 s.
2. **Cycles (20):**
   1. Post Ctrl+Opt+Cmd+F19 globally (HID tap) and record `t_us` just before posting.
   2. Wait for `frame` (2 s timeout).
   3. Type 10 characters ("abcdefghij") 60 ms apart, with `CGEventPostToPid` to the panel. Each event is key down,
      5 ms, key up, and carries its character.
   4. Wait 300 ms, post Esc to the pid, and wait for `hidden` (2 s; one retry).
   5. Sleep 700 ms.
3. **Hidden idle:** sample, wait 30 s, sample. CPU % and wakeups over those 30 s, then the footprint.
4. **Shown idle:** hotkey, wait for `frame`, wait 3 s, sample, wait 10 s, sample. CPU %, wakeups and footprint while
   shown with the caret blinking. Then Esc.
5. Release binary size (the panel's executable, found from its pid). Print the table and append the JSON line.

## What the numbers mean

| metric | definition |
|--------|------------|
| inject→hotkey / shown / focused / frame | ms from the hotkey's injection to the first such event at or after it. **inject→frame is the headline: hotkey to the focused panel with its caret on screen** (to GPU submission; see `frame`) |
| cycle 1 vs cycles 2..N | cycle 1 is the first show after launch: the window has never presented a frame, so shaders, pipelines, glyph atlases and the drawable pool are cold. It is reported on its own; p50/p95/max are over cycles 2..N |
| key inject→text | ms from a keystroke's injection to the `text` event that reached the expected length (the text before the cycle plus k+1): the framework has handled the key and the model changed |
| key inject→typed_frame | ms from the injection to the first `typed_frame` at or after that `text` whose `len` reaches it: the keystroke drawn (to GPU submission) |
| dropped | keystrokes with no matching `text` or `typed_frame` |
| CPU % | (user + system CPU time delta) / wall time × 100, for the whole process (all threads, ended ones included), from `proc_pidinfo(PROC_PIDTASKINFO)`. On Apple silicon the times come in Mach ticks and are converted with `mach_timebase_info`. 100% = one core |
| wakeups/s | package-idle + interrupt wakeups from `proc_pid_rusage(RUSAGE_INFO_V4)`, per second over the same window |
| footprint | `ri_phys_footprint` from `proc_pid_rusage` at the end of the window (the same number as `task_info`'s phys_footprint, Activity Monitor's Memory and `footprint`'s total). The JSON also has the `footprint <pid>` CLI's total and its categories of ≥1 MB dirty, e.g. IOSurface, IOAccelerator, Malloc |
| context switches/s, instructions, cycles | extra counters in the JSON (`pti_csw`, `ri_instructions`, `ri_cycles` deltas) |
| binary | size of the release executable (default release profile for both, so debuginfo is stripped and LTO is off, as Nōtrino builds) |

The summary takes the median of each per-round number over the rounds.

## Not equivalent

Every known place where the two panels, or their measurement points, differ:

1. **Frame point.** Slint's `frame` is AfterRendering: after `queue.submit`, before the surface `present()`. GPUI's is the
   end of the update that drew it: after the command buffer commit with the present scheduled (details above).
2. **Draw scheduling** (framework behavior, measured as is):
   - GPUI draws synchronously inside `makeKeyWindow` (its `windowDidBecomeKey:` handler, with `presentsWithTransaction`)
     whenever the window is dirty, before it considers itself active. It also draws right after a key press
     (`draw_after_input`) instead of waiting for the next display-link tick, and it pauses its CADisplayLink when idle.
   - Slint draws on winit's redraw path: on `Occluded(false)` with Nōtrino's patch, or on the next display-link tick.
3. **`focused` point.** Slint: `has-focus` via winit's `Focused(true)` → `FocusIn(WindowActivation)`, reported from a
   `changed` handler (synchronously on the very first show). GPUI: its activation observer, delivered asynchronously
   after `windowDidBecomeKey:`.
4. **NSPanel setup.**
   - Slint: winit's NSWindow gets its class swapped to an NSPanel subclass (canBecomeKey YES, canBecomeMain NO), exactly
     as Nōtrino does.
   - GPUI: `WindowKind::PopUp` already creates an NSPanel (its own `GPUIPanel`) with NonactivatingPanel and CanJoinAllSpaces
     | FullScreenAuxiliary. It is Titled | FullSizeContentView at the pop-up level 101 with UtilityWindow animation, so
     the spike resets the style mask, level, floatingPanel, hidesOnDeactivate, `_setPreventsActivation:` and animation
     behavior to match. Still different: GPUI's class answers canBecomeMain YES.
   - Window background: Slint's is `clearColor`; GPUI's is black at alpha 0.0001 (GPUI's choice, to keep the shadow).
5. **Text field.**
   - Slint's is its built-in TextInput: multi-line, word wrap, selection, IME, undo/redo, clipboard, full keyboard
     navigation, accessibility.
   - GPUI has no text field. Its `examples/input.rs` was adapted and made multi-line: wrapped paragraphs, insert,
     Backspace/Delete, Left/Right, Enter, click to place the caret, IME marked text. It has no selection drawing, undo,
     clipboard, Up/Down or accessibility node. A real one would do more work per keystroke.
6. **Caret.**
   - Same blink rule and timing. Slint's is its own TextCursorBlinker; GPUI's is a timer task in the spike's code that
     stops while the window isn't key.
   - Slint's blink timer keeps firing at 2 Hz while the panel is hidden. It no longer redraws anything, but it does wake
     the process, and that is Slint's own behavior.
   - Line height: Slint uses the font's natural metrics; GPUI's is fixed at 18 px (about the same for 15 px SF).
7. **Renderer and text stack.**
   - Slint: femtovg on wgpu 30 (Metal through wgpu-hal), with parley/fontique text and femtovg's glyph atlas.
   - GPUI: its own Metal renderer (one CAMetalLayer, at most 3 drawables, demand-driven CADisplayLink), with CoreText
     (`font-kit` feature) and GPUI's sprite atlas.
8. **Shaders.** GPUI is built with `runtime_shaders`: this Mac has Xcode but not the Metal Toolchain component, so GPUI
   compiles its Metal source when the renderer starts instead of loading a prebuilt metallib. wgpu translates its own
   shaders at pipeline creation either way. This affects launch only.
9. **Slint is patched as Nōtrino ships it.** The repo's `vendor/i-slint-backend-winit` and `vendor/i-slint-core` come in
   through `[patch.crates-io]`. Upstream 1.18.1 retries frames for a hidden window at the display rate, which would cost
   the hidden panel about 1% CPU (see `vendor/i-slint-backend-winit/NOTRINO-PATCH.md`). The patch's
   release-graphics-after-30-s doesn't apply here: as in Nōtrino, the panel is ordered out natively, so it keeps its
   GPU memory.
10. **Hotkey hop.** Both start in the same global-hotkey Carbon handler. Slint hops with `slint::invoke_from_event_loop`
    (a winit user event); GPUI hops through an unbounded channel that wakes a GPUI foreground task (the GCD main
    queue).
11. **Launch.**
    - Slint: winit only creates the NSWindow on show, so it's shown parked at (-10000, -10000), restyled as soon as its
      handle exists, and ordered out (as Nōtrino does). Its first frame is normally skipped as occluded.
    - GPUI: the window is created with `show: false`. GPUI lays out and paints a scene once but presents nothing until
      the first show.
    - Cycle 1 is cold for both.
12. **Activation policy.** Slint: winit's `ActivationPolicy::Accessory` + `activate_ignoring_other_apps(false)` (Nōtrino's
    `select_backend`). GPUI: `with_windowing(WindowingRequest::Headless)`, which on macOS sets Accessory before the run
    loop starts (windows still draw); GPUI never activates on its own.
13. **Accessibility.** Slint is built with its `accessibility` feature (AccessKit, as Nōtrino is); GPUI has AccessKit
    built in. Both are inert until an assistive client connects.
14. **Frame-rate caps.** GPUI caps an inactive window at about 30 fps and does the same in Low Power Mode or under
    thermal pressure. The panel is key whenever it's shown, so only Low Power Mode and thermal pressure could matter.
    Slint has no such caps.

15. **GPUI's first responder (a bug in this panel, fixed).** `make_panel` changes the style mask, and AppKit then drops
    the window's first responder (GPUI's own fullscreen code says so and restores it). The window, not GPUI's view, took
    the keys: key-downs still reached GPUI through `performKeyEquivalent:`, but no NSTextInputContext was active, so
    typed text was lost, by hand as well as from the harness. The panel now calls `makeFirstResponder:` with GPUI's view
    after the restyle, and typing (including dead keys: Opt+E, E → é) works by hand in the non-activating panel. Run
    20261217-100534 predates the fix and fed GPUI's keys through `BENCH_KEYDOWN_INSERT=1` (insert from `on_key_down`),
    so its GPUI key numbers skip the text-input step. `BENCH_SHOW_AT_LAUNCH=1` shows the panel once at launch for hand
    checks; `BENCH_DEBUG_KEYS=1` prints every key-down.
16. **Third stack, `slint-gl`.** The same Slint panel on femtovg's OpenGL renderer (`BENCH_SLINT_RENDERER=femtovg`,
    `BENCH_STACK=slint-gl`), as `NOTRINO_RENDERER=femtovg` does in Nōtrino. It shows how much of Slint's memory is its
    wgpu/Metal renderer rather than Slint itself.

## Status

Run on 2026-12-17 (M5 Pro, macOS 27.0.1). Lessons from the first runs:
- The Mac must be unlocked: a locked screen gets no synthetic keys. `run.sh` should be run under `caffeinate -dimsu`.
- A synthetic F19 fires a Carbon hotkey only with the fn flag (`CGEventFlagSecondaryFn`), which real F-keys carry.
- Restyling GPUI's window cost it its first responder, so typed text was lost (item 15).

## Results, run 20261217-100534 (median of 3 rounds; full table in `last-run.log`, rows in `results.jsonl`)

| | Slint (wgpu/Metal, as Nōtrino ships) | Slint (OpenGL) | GPUI |
|---|---|---|---|
| Hidden memory | 36.7 MB | 41.3 MB | **25.1 MB** |
| Shown memory | 190 MB | 138 MB | **117 MB** |
| Shown idle CPU | 0.50% | **0.14%** | **0.13%** |
| Hotkey → frame p50 / p95, warm | 24.2 / 30.6 ms | **11.0 / 12.9 ms** | 27.3 / 32.3 ms |
| Hotkey → frame, cold | 83 ms | **69 ms** | 82 ms |
| Key → frame p50 / p95 | 9.9 / 14.5 ms | 8.7 / 12.6 ms | **0.9 / 10.5 ms** (see items 2 and 15) |
| Release binary | 16.2 MB | 16.2 MB | **10.6 MB** |

GPUI rerun with the first-responder fix (run 20261217-103655, `run-20261217-103655-gpui.log`; keys through GPUI's
normal NSTextInputContext route): key → frame p50 / p95 **1.3 / 7.5 ms**, hotkey → frame p50 / p95 28.6 / 37.1 ms,
hidden 25.5 MB, shown 117.8 MB, shown idle CPU 0.12%.

GPUI's key → frame p50 is the end of a draw it does synchronously right after the key; the Slint numbers wait for the
next display tick. The pixels reach the screen at a display tick in both, so the real gap is smaller than the p50s.
