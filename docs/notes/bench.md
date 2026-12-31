# The bench build, the hand checks and the bench run

The **bench build** is an app built with the `bench` feature (`cargo build -p notrino --release --features bench` for the
Slint app, `cargo build -p notrino-gpui --release --features bench` for the GPUI app): optimized like a release, but it
starts only in a sandbox. Without `NOTRINO_SANDBOX` and `NOTRINO_TRASH_DIR` it
refuses to start, and with them it runs every check of the smoke run's sandbox guard, so it can't reach your notes,
your Trash or your settings. It registers only the test shortcuts, never the one in your settings:

| | macOS | Windows |
|---|---|---|
| the harness's hotkey (show and hide) | Ctrl+Opt+Cmd+F19 | Ctrl+Alt+Shift+F19 |
| hand checks: open the panel | Ctrl+Opt+Cmd+J | Ctrl+Alt+Shift+J |

A release build without the feature refuses both variables, as it always has.

**Only the owner runs these.** The hand-check launchers put the app on screen for a person to use, and the bench run
posts keys for several minutes; the bench run starts on the owner's go. Everyone else (agents, CI) tests the scripts
with a fake app only: `scripts/tests/sandbox-lib-test.sh`, and `scripts/tests/handcheck-test.ps1` on Windows (CI).

## The sandbox
`scripts/lib/sandbox.sh` makes a new folder `notrino-bench.XXXXXX` in `$TMPDIR` for each launch, holding:
- `home/Library/Application Support/Notrino/settings.toml`: the smoke run's settings (`scripts/smoke/settings.toml.in`):
  no shortcut, no screen capture, the notes root `notes/` inside the sandbox;
- `tmp`, `trash` (every trash goes there, not to the Trash) and `notes`, which `notrino-bench seed` fills: the seeder
  writes only into a new or empty `notes` of a sandbox, links followed first. That is a `notrino-bench.*` folder
  strictly below the system's temp folder, with a `home` beside `notes`. No link may stand at `notes`, at `home` or
  on the way from `home` to the drafts folder. Anything else is refused before anything is written, with a draft or
  without one;
- for the bench run, one dismissed draft in the app's drafts folder
  (`home/Library/Application Support/Notrino/drafts`), which `notrino-bench seed --draft-chars N` writes through the
  store's draft writer (see the long-draft phase below);
- the app's trace, `home/Library/Logs/jot-spike/notrino.jsonl`, and its output, `app-output.log`.

The app is launched as the smoke run launches it: `env -i`, with `HOME`, `TMPDIR` and the trash inside the sandbox.
The sandbox is removed only when it is a folder of its own named `notrino-bench.*` strictly inside a temp folder;
anything else is left alone, and the script says so.

## Hand checks
### macOS
```zsh
scripts/handcheck.sh [slint|gpui] [--keep] [--behavior normal|hide_on_click_away|always_on_top]
    [--opacity 50..100]
```
`--behavior` sets the sandbox settings' `window_behavior` (default `normal`, the template's). The sandbox guard refuses
`hide_on_click_away` (a focus blip would hide the panel and commit a waiting delete) unless the app's env has
`NOTRINO_SANDBOX_HANDCHECK=1`, which only the two hand-check launchers set; the smoke run and the bench run never do.
`--opacity` is the panel's opacity in percent (default 100; below it the card is see-through, over a blur).

It builds the bench build, makes a sandbox with 2000 seeded notes, launches the app and prints
`Press Ctrl+Opt+Cmd+J to open the panel. Quit Nōtrino from its menu-bar icon to finish.` When the app quits, the
sandbox is removed; with `--keep` it stays (its notes, settings, trace and the app's output) and its path is printed:
remove it when you're done. Ctrl+C stops the app and removes the sandbox. No permission is needed: you press the keys.

### Windows
The Slint app has no Windows panel host; this hand check is for the GPUI app. `scripts/handcheck.ps1` runs beside
`notrino-bench.exe`, which seeds the notes. From the repo:
```powershell
cargo build -p notrino-gpui --release --features bench
cargo build -p notrino-bench --release
Copy-Item scripts\handcheck.ps1 target\release\
powershell -ExecutionPolicy Bypass -File target\release\handcheck.ps1 -Exe target\release\notrino-gpui.exe `
    [-Notes 2000] [-Keep] [-Behavior normal|hide_on_click_away|always_on_top] `
    [-Bench [-Rounds 3] [-Cycles 20]]
```
CI uploads the same files as the `notrino-gpui-win` artifact, with `docs/notes/handcheck-windows.md` (the steps for the
person running it).
The sandbox is `notrino-bench.<random>` in the system's `LocalAppData\Temp` (the known folder, whatever `TEMP` or
`TMP` say: the guard takes a sandbox only there), holding `home\AppData\Roaming\Notrino\settings.toml`, `tmp`, `trash`
and `notes`. The app gets `NOTRINO_HOME` (which stands in for the home folder on Windows), `TEMP`, `TMP`,
`NOTRINO_TRACE=1`, `NOTRINO_SANDBOX` and `NOTRINO_TRASH_DIR` for its own process only. Press Ctrl+Alt+Shift+J to
open the panel and quit Nōtrino from its tray icon to finish; the sandbox is removed then (kept with `-Keep`), and the
script prints the app's exit code.
`-Behavior` sets the settings' `window_behavior` (default `hide_on_click_away`, Windows' default; the script gives the
app `NOTRINO_SANDBOX_HANDCHECK=1`, which the sandbox guard needs to take that value).

`-Bench` replaces the wait with the bench run: per round, in a fresh sandbox seeded as the macOS run's (the notes and
an 18,000-character draft, in `home\AppData\Local\Notrino\drafts`), it starts the app, runs
`notrino-bench.exe --stack gpui --log <trace> --pid <pid> --results results.jsonl --cycles <Cycles> --draft-chars 18000 --run-id <id> --round <n>`,
stops that pid and removes the sandbox; then `notrino-bench.exe --summary`. The hand check seeds the notes alone.
`results.jsonl` and `results-<id>.txt` (the run's output and errors, and the app's own stdout and stderr) land beside
the script; the hand check writes the same `results-<id>.txt`. Don't touch the keyboard or mouse until SUMMARY appears.

## The bench run (macOS)
```zsh
[ROUNDS=3] [CYCLES=20] [NOTES=2000] [DRAFT_CHARS=18000] [APPS="slint"] scripts/bench.sh
```
`APPS` is `slint`, `gpui` or both (`APPS="slint gpui"`): each round runs the apps one after the other, so the two
interleave, which is how the phase gates run it.
It builds each app's bench build (copied to `target/bench/notrino-<app>`) and the harness (`tools/bench`) once. Then,
per round and app: a fresh sandbox seeded with `NOTES` notes and a `DRAFT_CHARS`-character draft, the app launched
there, the harness on that pid (`CYCLES` show, type and hide cycles through the hotkey, then 30 s idle hidden and 10 s
idle shown, then the long-draft phase), that pid stopped, its trace copied and the sandbox removed. About 90 s per
round and app, so roughly 5 minutes for the defaults, after the build; leave the computer alone meanwhile.

### The long-draft phase
Typing at the end of a long draft, once per round, after the idle windows (so the idle numbers are of a panel that has
typed only into an empty field). The seeder writes the draft through `notrino_core::drafts` (`Drafts::push`), never by
hand: `DRAFT_CHARS` characters in lines of 60 (the line break included), each with a `**bold**` word, a `#bench` tag
and one misspelled word. Its last character is never a break or a space (a `.` takes its place). So nothing at its
end can be trimmed, and a restore shows all `DRAFT_CHARS` characters; both apps keep a final break as well. It is a
new note's draft, dismissed a day after the seed, so it stays the newest of the drafts the cycles dismiss (one per
cycle, by Esc) and the drafts' limits never prune it. The phase: the hotkey and
`frame`; ⌥⌘Z (Windows: Alt+Ctrl+Z), restore the newest draft; a `text` with `len` at least `DRAFT_CHARS` (5 s at
most); then 40 keys 60 ms apart, 300 ms, and Esc. Only keys sent after that `text` are matched, as the cycles' are:
inject to `text`, inject to `typed_frame`, and a key with neither is dropped. The round's line gets `key_long_p50` and
`key_long_p95` (inject to `typed_frame`, ms; null when the draft never came back), the phase's detail in
`keystrokes_long`, and its timeouts and dropped keys in `timeouts` and `keys_dropped`. The summary has the two rows
`key long: inject->typed_frame p50, ms` and `... p95, ms`. Both apps go through the same steps. A draft that never
comes back is a timeout, and the phase types nothing.

- Results: one line per round in `target/bench/results.jsonl`; the run ends with the harness's summary of its run id
  (`notrino-bench --summary --run-id <id> --results target/bench/results.jsonl`). The summary has a column for each
  stack in the run, in the order first seen (the labels are the `APPS` words: `slint`, `gpui`).
- Traces: `target/bench/logs/<run id>-<app>-r<round>.jsonl`.
- Exit 0 done, 1 a round failed (the run stops there, after printing the app's last output lines), 2 not started.
- It warns in Low Power Mode (the numbers come out slower).
- It refuses to start while a process from `target/bench/` runs: an earlier run's app (a SIGKILL skips its cleanup) or
  a hand check would take the test hotkeys too. To clear one: `ps -axww -o pid=,ppid=,comm= | grep -F "$(pwd -P)/target/bench/"`,
  check that its working folder is a sandbox (`lsof -a -p <pid> -d cwd -Fn` names a `notrino-bench.XXXXXX` folder),
  then quit it with `kill <pid>`.

### The permission it needs
The harness posts the hotkey and the keystrokes as events, which macOS allows only to an app with Accessibility:
System Settings > Privacy & Security > Accessibility, turn on the terminal app you run `scripts/bench.sh` from, then
restart that terminal. Without it the harness stops at the first round ("this process may not post events").

## The log contract
With `NOTRINO_TRACE=1` the app writes JSONL timing events to its trace; the harness measures it through these eight:

| ev | fields | when |
|----|--------|------|
| `ready` | `pid`, `blink_cycle_ms` | once, the app up |
| `hotkey` | | the global hotkey fired |
| `shown` | | the panel is shown |
| `focused` | | the editor has focus after a show |
| `frame` | | the first frame drawn after `focused` |
| `text` | `len` (characters) | the editor's text changed (the long-draft phase waits for one after its restore) |
| `typed_frame` | `len` | the first frame drawn after a `text` |
| `hidden` | | the panel is hidden |

Other events (`caret`, `shot-hotkey`, ...) may appear too; the harness ignores them. Every line has `stack`
(`notrino`), `ev` and `t_us` (microseconds since the epoch). The source of truth is `crates/notrino-app/src/trace.rs`.

## Test seams
`scripts/bench.sh` and `scripts/handcheck.sh` honor these only as named: `NOTRINO_BENCH_APP` (a fake app, refused
unless it is a `#!` script), `NOTRINO_BENCH_HARNESS` (a fake harness and seeder) and `NOTRINO_BENCH_NO_BUILD=1` (no
cargo build). `scripts/tests/sandbox-lib-test.sh` runs both scripts with all three, from a copy of the scripts that has
no `target/`.
