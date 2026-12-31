# The smoke run

`scripts/smoke.sh` builds the dev app, runs it in a throwaway sandbox that can't reach your notes, your Trash or
your apps, drives it by pid, and checks the files on disk. About a minute after the build. The steps are in `scripts/smoke/lib.sh`, the checks in
`scripts/smoke/checks.sh`.

```zsh
[SMOKE_APP=slint|gpui] scripts/smoke.sh [--now] [--keep] [--with-screenshot] [check…]
```

With no check named it runs all of the app's checks, in the order below (the screenshot check only with its option).
Each check gets a fresh sandbox and a fresh launch.

## The app: `SMOKE_APP`
- `slint` (the default): the Slint app, `target/debug/notrino`, and every check below but launch, shell and
  japanese.
- `gpui`: the GPUI port, `target/debug/notrino-gpui`, and its own checks (launch, shell, japanese and second-launch),
  then the Slint app's new-note, draft and relaunch, the same checks against either app. The GPUI app never names a
  focused element (it is never the active app), so there the checks read the editor's text from the panel's text area
  (`driver editor`), not the focused element's value. append, delete-undo, delete-commit, two-window and screenshot
  open a note or Browse, which the GPUI app doesn't have yet: they come with phase 2b and phase 3.

Either way the build is `cargo build -p notrino -p notrino-gpui`: second-launch starts the other app's binary too.
Anything else is `not run` (exit 2). A check named that the app doesn't have (append under `gpui`, launch under
`slint`) is `NOT RUN` with exit 2, before the lock, the build or a launch; each such check names itself, and the
others named with it say the run was refused for them. The arming gate takes the chosen app's binary; the orphan
gate, both apps' (see "A sandbox app left running").

## What it covers
- **new-note:** show, type a line, ⌘↩: one new note holds the line, and the panel hides.
- **append:** ⌥↑ to Recent, ⌥↩ on the newest note, type, ⌘↩: the note keeps its old text and ends with the line.
- **draft:** type, Esc: a draft in the drafts folder and no new note. Show again: a blank editor; the footer's ↺
  (Restore draft): the text is back.
- **delete-undo:** open a note for editing, its trash button (Delete), Return: a blank new note and the footer line
  `Deleted "<first line>"`. Undo within 8 s, the panel kept shown 10 s: the note is still at its path, the scratch
  trash and Recently Deleted are empty, and the note is open again.
- **delete-commit:** ⇧⌘⌫ on a note open for editing, Return, no Undo: the panel shows a blank new note with
  `Deleted "<first line>"` and Undo on its footer line; the delete commits no sooner than about 8 s later;
  then the note and its own picture wait in one new entry in Recently Deleted (`notes/.notrino/trash/<when>-<id>/`, at
  their paths from the notes root), the scratch trash is empty, and a picture another note shows stays.
- **two-window:** a note deleted in browse (its block, Note actions, Delete) leaves the panel's Recent; Undo in
  browse brings it back, and 10 s after the delete the scratch trash and Recently Deleted are empty.
- **relaunch:** leave a draft, quit, launch again in the same sandbox: the seeded notes are unchanged and ⌥⌘Z brings
  the draft back (so draft covers ↺, and this ⌥⌘Z).
- **screenshot** (only with `--with-screenshot`): ⌘⇧S with the caret on a note's first line puts a `screen-1-…` line
  after it, and the file is in the note's `.assets`.
- **second-launch** (both apps): with the app up, its own binary started again, then the other app's (the GPUI
  app's under `slint`, the Slint app's under `gpui`), each from the sandbox with the same environment: each hands off
  to the running app and exits 0 within 10 s (one that doesn't is killed, that pid alone), and after each the instance
  lock still holds the app's pid and the app still runs. They run inside the tripwire: one is started only while the
  tripwire watches the app (without it the run fails, and none is started), and while it runs its open files are
  looked at as the app's are (its own binary instead of the app's); an escape or a blind look fails the run and kills
  it, that pid alone. The other app's binary is taken by its canonical path.
- **launch** (the GPUI app's, `SMOKE_APP=gpui`): past the checks before any input, the app's log in the sandbox
  (`home/Library/Logs/Notrino/notrino.log`) holds `tray: built`, and no `tray failed` or `hotkey manager failed`. The
  quit and the freed instance lock are the harness's own teardown.
- **shell** (the GPUI app's): the first read of a GPUI window from outside. Show (shown, focused, the panel's Close),
  type `hello gpui`: the panel's AX tree has an unlabeled text area holding exactly that. Esc: hidden; shown again, the
  field is empty. Close: hidden. The log holds a `fonts: ui ` line and no `font fell back`.
- **japanese** (the GPUI app's): switches the session's keyboard to Japanese (Romaji), shows the panel and types
  `nihongo` by key codes: the text area holds 日本語 (or にほんご) and the app hears of no text until Return puts the word
  in. Then `ni` (に) and Esc: the unfinished word is gone, the text stays and the panel stays up. The keyboard in use
  before is put back after each try and when the run is interrupted; if it won't go back, the run says so
  (`THE KEYBOARD IS STILL …`). It needs Japanese (Romaji) added in System Settings ▸ Keyboard ▸ Input Sources; without
  it the check fails.

## What it doesn't
- How anything looks: layout, color, motion, and the wording of toasts and prompts (the delete's footer line is the one
  piece of wording checked).
- The real Trash: the sandbox's is a scratch folder, by design. The sandbox keeps the default 30 days, so a committed
  delete waits in Recently Deleted; a delete at 0 days (straight to the Trash) isn't run.
- The global hotkey (the sandbox has none), the menu-bar menu (the show is SIGUSR2, the quit `terminate()`), mouse
  clicks and drags (presses go through Accessibility), and dropped or pasted pictures.
- Search, the browse pages beyond Today, tags, sync and conflicts, Settings.
- The installed bundle: it runs the debug binary, `target/debug/notrino` (or `target/debug/notrino-gpui`).
- Whether the GPUI panel grows and shrinks cleanly with its text. The hand check looks.

The daily loop's lines that a check fully covers end in `(smoke)` (see `docs/notes/daily-loop.md`).

## Running it unattended
Before merging into local main. Anyone whose change touches what it checks may run it, but only through
`scripts/smoke.sh`. A FAIL blocks the merge like a failing test. A "not run" is reported as such and doesn't hold up
the merge; pushes are always manual.

Run it with a tool timeout of at least 600 s, or in the background. A kill the script can't trap (SIGKILL, as when a
tool's timeout runs out) leaves the sandbox app running. An INT or TERM is caught: it stops a check within about half
a second, and the script quits the app before it exits.

### A sandbox app left running
While a process runs this worktree's `target/debug/notrino` or `target/debug/notrino-gpui` (or a hard link,
`target/debug/deps/notrino-<hash>` or `target/debug/deps/notrino_gpui-<hash>`) with its parent gone (parent pid 1),
every check is `NOT RUN` with the pid, whichever app is under test: second-launch starts both apps' binaries. Your
installed Nōtrino never runs from there, and the script signals nothing. To clear it, from the worktree:
1. Find it: `ps -axo pid=,ppid=,comm= | grep -F "$(pwd -P)/target/debug/"`; the lines with parent pid 1 are the ones.
2. Make sure it is a sandbox app: `lsof -a -p <pid> -d cwd -Fn` names a `notrino-smoke.XXXXXX` folder in `$TMPDIR`.
   If it doesn't, it is a run of your own: leave it.
3. Quit it: `target/smoke/driver quit <pid> 10000` (it acts only on a pid whose binary is in this repo's `target/`).
   If that exits 6, `kill <pid>`, that pid alone.
4. Delete that sandbox folder (a screenshot check's holds a capture of the screen).

## The idle rule and `--now`
The panel takes the keyboard on every show, so a run never overlaps your use. It starts only when the computer has had
no keyboard or mouse input for 3 minutes, the screen is unlocked and awake, and none of your Nōtrino windows is on
screen; otherwise every check is `NOT RUN`. Once it starts, input from you stops it: the check under way and the rest
come back `NOT RUN`. The run's own keys don't count (they are stamped as they are posted). They do reset the idle
counter, so a second run needs 3 more quiet minutes. One blind spot: input from the look just before one of the
run's steps, through the step's own work (for a press, its search of the Accessibility tree) and its keys, until
300 ms after them, is taken for the run's own. Input or a Ctrl-C during one of the checks' longer waits (an event, or
the panel kept shown past a delete's 8 s) stops the run within about half a second.

`--now` skips the 3-minute wait, for when you start a run yourself and keep your hands off. Unattended runs never pass it
without the owner's go.

## Options
- `--keep` keeps the sandbox after a pass too (its path is printed).
- `--with-screenshot` adds the screenshot check (naming the check too runs it once). It captures the real screen into
  the sandbox, and that sandbox is deleted at the end: pass or fail, with `--keep`, and when the run is interrupted.

## Exit codes and the summary
One line per check (`PASS`, `FLAKY`, `FAIL` with the reason, `NOT RUN` with the reason) and its time, then
`smoke: pass`, `smoke: fail` or `smoke: not run`.

| Code | Means |
|---|---|
| 0 | every check passed (a check that failed once and passed on its retry is `FLAKY` and counts as a pass) |
| 1 | a check failed, or the run couldn't start (not armed, a refused option, the build failed) |
| 2 | not run: not idle, input during the run, the screen locked or asleep, Accessibility missing, your panel open, another run holds the lock, a sandbox app an earlier run left running, the run was interrupted, an unknown `SMOKE_APP`, or a check the app doesn't have |

A failed check runs once more in a fresh sandbox, except after a tripwire hit or an app that had to be killed.

## A failed run's sandbox
It stays in `$TMPDIR`, as `notrino-smoke.XXXXXX` (the path is printed with the failure), with the tails of the trace,
the log and the app's output, and the panel's Accessibility tree. Inside it:
- `notes/`: the notes root (seeded from `scripts/smoke/seed/`);
- `notes/.notrino/trash/`: Recently Deleted, where a committed delete waits;
- `trash/`: the scratch trash, which stands in for your Trash (empty after these checks);
- `home/Library/Logs/jot-spike/notrino.jsonl`: the trace (`notrino.first.jsonl` is the first launch's in relaunch);
- `home/Library/Logs/Notrino/notrino.log`: the log;
- `home/Library/Application Support/Notrino/`: settings, drafts, state;
- `app-output.log`: the app's stdout and stderr (`app-output.second.log`: second-launch's second launches').

Delete it when you're done. A passing run's sandbox is deleted unless `--keep`; the screenshot check's always is.

## The arming file
`scripts/smoke/armed` (committed after the owner's first watched run on 2026-11-30): without it, the script refuses to
launch the real binary and exits 1 with `smoke: not armed`. Deleting it disarms the harness.

## The allow-list
`scripts/smoke/allow-paths` lists paths under your home that the tripwire lets the app open read-only (one absolute
path per line; the path or anything under it). It is empty. While a check runs, the tripwire asks `lsof` every second
which files the app has open; anything under your home that isn't the binary or on the list, or anything there opened
for writing, kills the app and fails the run. So does a look that shows neither the app's folder (its cwd, the
sandbox) nor its binary, as when `lsof` fails or prints nothing: "the tripwire can't see the app's files". A new entry
needs the owner's OK.

## Tests
- `scripts/tests/smoke-script-test.sh`: the script with a fake app and a fake driver; no window, no real app.
- `scripts/tests/smoke-driver-test.sh --no-window`: the driver's commands that need no window. Without
  `--no-window` it puts a fixture window on screen and waits for the idle rule.
