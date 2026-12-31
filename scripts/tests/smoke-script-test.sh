#!/usr/bin/env bash
# Test scripts/smoke.sh with a fake app and a fake driver (smoke-fake-app.sh, smoke-fake-driver.sh beside this file).
# It never runs Nōtrino or the real driver, and never passes --now. Every run uses a copy of scripts/smoke.sh and
# scripts/smoke/ in a temp root that has no target/ and no armed file, so no path in the script under test can reach
# the real binary. An argument runs only the cases whose function name holds it (e.g. `interrupt`).
set -uo pipefail
ONLY="${1:-}"

ROOT="$(cd "$(dirname "$0")/../.." && pwd -P)"
SRC="$ROOT/scripts/smoke.sh"
FAKE_APP="$ROOT/scripts/tests/smoke-fake-app.sh"
FAKE_DRIVER="$ROOT/scripts/tests/smoke-fake-driver.sh"
for v in $(env | sed -n 's/^\(NOTRINO_SMOKE_[A-Z_]*\)=.*/\1/p'); do unset "$v"; done
unset SMOKE_APP

if [ ! -f "$SRC" ]; then
  echo "FAIL: $SRC does not exist"
  exit 1
fi

TMP="$(mktemp -d)" && [ -d "$TMP" ] || { echo "refusing: no temp dir" >&2; exit 2; }
TMP="$(cd "$TMP" && pwd -P)" || exit 2
case "$TMP" in
  /private/var/folders/?* | /private/tmp/?*) ;;
  *) echo "refusing: temp dir $TMP is not in a temp folder" >&2; exit 2 ;;
esac

fails=0
fail() { echo "FAIL: $*"; fails=$((fails + 1)); }
check() {
  local msg="$1"
  shift
  case "$1" in *"$ONLY"* | bystander_alive) ;; *) return 0 ;; esac
  "$@" || fail "$msg"
}

# A bystander the test started, named like the app: nothing the script does may touch it.
(exec -a notrino sleep 900) &
BYSTANDER=$!

cleanup() {
  kill "$BYSTANDER" 2>/dev/null
  wait "$BYSTANDER" 2>/dev/null
  # A fake app a broken run left behind, or a stand-in orphan: only pids the fakes and the cases recorded, and only
  # while they still run a file from $TMP.
  local f p
  for f in "$TMP"/c/*/ctl/launched "$TMP"/c/*/root/target/debug/launched "$TMP/stray-pids"; do
    [ -f "$f" ] || continue
    while read -r p; do
      case "$(ps -o args= -p "$p" 2>/dev/null)" in *"$TMP/"*) kill -KILL "$p" 2>/dev/null ;; esac
    done <"$f"
  done
  rm -rf "$TMP"
}
trap cleanup EXIT

# The script tree under test, copied without armed, without target/, and without the real driver's sources and build
# script, so even a broken seam check could never build or run the real driver.
copy_root() {
  mkdir -p "$1/scripts/smoke"
  cp "$SRC" "$1/scripts/smoke.sh"
  cp -R "$ROOT/scripts/smoke/." "$1/scripts/smoke/"
  rm -f "$1/scripts/smoke/armed" "$1/scripts/smoke/build-tools.sh" "$1/scripts/smoke/driver.swift" \
    "$1/scripts/smoke/fixture.swift"
  rm -rf "$1/target"
}
R="$TMP/root"
copy_root "$R"

# One case: its control folder (the fakes and their control files), its TMPDIR, lock and stand-in real home.
new_case() {
  C="$TMP/c/$1"
  CTL="$C/ctl"
  mkdir -p "$CTL" "$C/tmp" "$C/realhome"
  cp "$FAKE_APP" "$CTL/app"
  cp "$FAKE_DRIVER" "$CTL/driver"
  : >"$CTL/app.ctl"
  : >"$CTL/driver.ctl"
  BIN="$CTL/app"
  EXTRA=""
  LSOF_SEAM=""
  UNDER_TEST="$R"
  REAL="$C/realhome"
  APP=""       # SMOKE_APP, when set
  OTHER=""     # NOTRINO_SMOKE_OTHER_BIN, when set
  NO_BUILD=1   # NOTRINO_SMOKE_NO_BUILD=1, unless cleared (with a fake cargo first on the PATH, CARGO_DIR)
  CARGO_DIR=""
}
# Checks for the retry and summary cases, sourced by the script (NOTRINO_SMOKE_EXTRA_CHECKS).
write_extra() {
  EXTRA="$C/extra.sh"
  cat >"$EXTRA" <<'EOF'
check_passes() { return 0; }
check_fails_always() { echo "always fails"; return 1; }
check_fails_once() {
  local mark
  mark="$(dirname "${BASH_SOURCE[0]}")/failed-once"
  [ -e "$mark" ] && return 0
  : >"$mark"
  echo "first try fails"
  return 1
}
EOF
}

start_smoke() {
  env NOTRINO_SMOKE_DRIVER="$CTL/driver" ${NO_BUILD:+NOTRINO_SMOKE_NO_BUILD=1} NOTRINO_SMOKE_LOCK_DIR="$C/lock" \
    NOTRINO_SMOKE_REAL_HOME="$REAL" TMPDIR="$C/tmp/" ${BIN:+NOTRINO_SMOKE_BIN="$BIN"} \
    ${EXTRA:+NOTRINO_SMOKE_EXTRA_CHECKS="$EXTRA"} ${LSOF_SEAM:+NOTRINO_SMOKE_LSOF="$LSOF_SEAM"} \
    ${APP:+SMOKE_APP="$APP"} ${OTHER:+NOTRINO_SMOKE_OTHER_BIN="$OTHER"} ${CARGO_DIR:+PATH="$CARGO_DIR:$PATH"} \
    bash "$UNDER_TEST/scripts/smoke.sh" "$@" >"$C/out" 2>"$C/err" &
  SMOKE_PID=$!
}
# Waits for the run (60 s at most), then sets RC.
finish_smoke() {
  local i=0
  while kill -0 "$SMOKE_PID" 2>/dev/null; do
    i=$((i + 1))
    if [ "$i" -eq 600 ]; then
      echo "watchdog: stopped a run after 60 s" >>"$C/err"
      kill "$SMOKE_PID"
    fi
    sleep 0.1
  done
  wait "$SMOKE_PID"
  RC=$?
}
run_smoke() {
  start_smoke "$@"
  finish_smoke
}

now_ms() { /usr/bin/perl -MTime::HiRes=time -e 'printf("%d\n", time() * 1000)'; }
# The fake driver's last input, $1 seconds ago.
set_idle() { echo $(($(now_ms) - $1 * 1000)) >"$CTL/last-input.new" && mv "$CTL/last-input.new" "$CTL/last-input"; }
launched() { cat "$CTL/launched" 2>/dev/null; }
n_launched() { launched | grep -c .; }
first_pid() { launched | head -n 1; }
all_gone() {
  local p
  for p in $(launched); do kill -0 "$p" 2>/dev/null && return 1; done
  return 0
}
bystander_alive() { kill -0 "$BYSTANDER" 2>/dev/null; }
no_input() { [ ! -e "$CTL/shown" ] && ! cat "$CTL"/inbox.* 2>/dev/null | grep -qE '^(type|key|press) '; }
nothing_launched() { [ ! -e "$CTL/launched" ] && [ -z "$(ls -A "$C/tmp")" ]; }
n_left() { ls -A "$C/tmp" | grep -c .; }
out_has() { grep -qE "$1" "$C/out"; }
last_line_is() { [ "$(tail -n 1 "$C/out")" = "$1" ]; }
lock_gone() { [ ! -e "$C/lock" ]; }
helpers_gone() { # the process list is taken first, so the grep can't find itself
  local ps_out
  ps_out="$(ps -axo args=)"
  ! grep -qF "$UNDER_TEST/scripts/smoke.sh" <<<"$ps_out"
}
show() { echo "--- out"; cat "$C/out"; echo "--- err"; tail -n 30 "$C/err"; }
# Waits (15 s at most) for the file or command $1 to be there / succeed.
wait_for() { local i=0; until eval "$1"; do i=$((i + 1)); [ $i -lt 150 ] || return 1; sleep 0.1; done; }

# --- arming ---
refuses_the_real_binary_until_armed() {
  new_case not-armed
  BIN=""
  set_idle 0 # even a broken gate stops at the idle rule, before any launch
  run_smoke new-note
  [ "$RC" -eq 1 ] && grep -qxF "smoke: not armed (waits for the first watched run)" "$C/out" &&
    [ ! -s "$CTL/driver.log" ] && nothing_launched && lock_gone || { show; return 1; }
}
a_compiled_bin_still_needs_arming() {
  new_case compiled
  cp /usr/bin/true "$CTL/app" # named app: the #! rule, not the name rule, is what refuses it
  BIN="$CTL/app"
  set_idle 0
  run_smoke new-note
  [ "$RC" -eq 1 ] && grep -qxF "smoke: not armed (waits for the first watched run)" "$C/out" &&
    [ ! -s "$CTL/driver.log" ] && nothing_launched || { show; return 1; }
}
# With armed, the real app is this worktree's target/debug/notrino (or its deps hard link) alone, and it never takes
# the driver or extra-checks seams. A stand-in script at the copy's target/debug/notrino plays the real app; every
# case here is refused before the build, the gates or a launch.
refused_when_armed() { # $1 what the refusal names (stdout or stderr), $2 the check (new-note)
  run_smoke "${2:-new-note}"
  [ "$RC" -eq 1 ] && cat "$C/out" "$C/err" | grep -qF -- "$1" &&
    ! grep -qF "not armed" "$C/out" && [ ! -s "$CTL/driver.log" ] && nothing_launched || { show; return 1; }
}
armed_runs_only_the_worktree_app_and_no_seams() {
  local root ok=0
  new_case armed
  root="$C/root"
  copy_root "$root"
  echo "test" >"$root/scripts/smoke/armed"
  mkdir -p "$root/target/debug/deps"
  cp "$FAKE_APP" "$root/target/debug/notrino"
  ln "$root/target/debug/notrino" "$root/target/debug/deps/notrino-0123abcd"
  UNDER_TEST="$root"
  # The armed gate opens for the worktree's app and its hard link; then the fake driver is refused.
  BIN=""
  refused_when_armed "refusing NOTRINO_SMOKE_DRIVER" || ok=1
  BIN="$root/target/debug/deps/notrino-0123abcd"
  refused_when_armed "refusing NOTRINO_SMOKE_DRIVER" || ok=1
  # Extra checks are refused too, and so is another lsof.
  BIN=""
  write_extra
  refused_when_armed "refusing NOTRINO_SMOKE_EXTRA_CHECKS" || ok=1
  EXTRA=""
  LSOF_SEAM=/usr/bin/true
  refused_when_armed "refusing NOTRINO_SMOKE_LSOF" || ok=1
  LSOF_SEAM=""
  OTHER="$CTL/app"
  refused_when_armed "refusing NOTRINO_SMOKE_OTHER_BIN" || ok=1
  OTHER=""
  # Any other app that isn't a fake is refused, armed or not.
  cp /usr/bin/true "$CTL/app"
  BIN="$CTL/app"
  refused_when_armed "refusing NOTRINO_SMOKE_BIN=$CTL/app" || ok=1
  return $ok
}
check "refuses the real binary until armed" refuses_the_real_binary_until_armed
check "a compiled NOTRINO_SMOKE_BIN still needs arming" a_compiled_bin_still_needs_arming
check "armed runs only the worktree's app, and no seam" armed_runs_only_the_worktree_app_and_no_seams

# --- the app (SMOKE_APP) ---
# The build builds both apps' packages (second-launch starts the other app's binary). The launch check reads the
# app's log: here the fake app's. A fake cargo first on the PATH stands in for the build. Armed, the real app is this
# worktree's target/debug/notrino-gpui (or its deps hard link) alone, and the Slint app's binary is refused.
gpui_app_uses_its_binary_and_checks() {
  local root ok=0 log n=0
  new_case gpui
  APP=gpui NO_BUILD="" CARGO_DIR="$CTL/bin"
  mkdir -p "$CARGO_DIR"
  printf '#!/bin/bash\necho "$*" >>"%s"\n' "$CTL/cargo.log" >"$CARGO_DIR/cargo"
  chmod +x "$CARGO_DIR/cargo"
  run_smoke launch
  { [ "$RC" -eq 0 ] && [ "$(sed -E 's/ [0-9]+s$/ Ns/' "$C/out")" = "$(printf 'PASS launch Ns\nsmoke: pass')" ] &&
    [ "$(cat "$CTL/cargo.log")" = "build -p notrino -p notrino-gpui" ] &&
    grep -qF "building: cargo build -p notrino -p notrino-gpui" "$C/err" &&
    [ "$(n_launched)" -eq 1 ] && all_gone && lock_gone; } || { show; ok=1; }
  # The launch check reads the log: a tray or hotkey manager that failed, or no tray built, fails it.
  for log in 'WARN notrino_gpui::app: tray failed: x|tray failed: x' \
    $'INFO notrino_gpui::app: tray: built\nWARN notrino_gpui::app: hotkey manager failed: x|hotkey manager failed: x' \
    'INFO notrino_gpui::app: nothing|no "tray: built"'; do
    n=$((n + 1))
    new_case "gpui-log-$n"
    APP=gpui
    printf 'FAKE_LOG=%q\n' "${log%|*}" >"$CTL/app.ctl"
    run_smoke launch
    { [ "$RC" -eq 1 ] && grep -E '^FAIL launch [0-9]+s · ' "$C/out" | grep -qF -- "${log#*|}" &&
      [ "$(n_launched)" -eq 2 ] && all_gone; } || { show; ok=1; }
  done
  new_case gpui-armed
  APP=gpui
  root="$C/root"
  copy_root "$root"
  echo "test" >"$root/scripts/smoke/armed"
  mkdir -p "$root/target/debug/deps"
  cp "$FAKE_APP" "$root/target/debug/notrino-gpui"
  ln "$root/target/debug/notrino-gpui" "$root/target/debug/deps/notrino_gpui-0123abcd"
  cp "$FAKE_APP" "$root/target/debug/notrino"
  UNDER_TEST="$root"
  # Its binary and the hard link pass the arming gate; then the fake driver is refused.
  BIN=""
  refused_when_armed "refusing NOTRINO_SMOKE_DRIVER" launch || ok=1
  BIN="$root/target/debug/deps/notrino_gpui-0123abcd"
  refused_when_armed "refusing NOTRINO_SMOKE_DRIVER" launch || ok=1
  BIN="$root/target/debug/notrino"
  refused_when_armed "refusing NOTRINO_SMOKE_BIN=$BIN: the real app is only $root/target/debug/notrino-gpui" launch || ok=1
  return $ok
}
an_unknown_smoke_app_is_not_run() {
  new_case unknown-app
  APP=qt
  run_smoke new-note
  [ "$RC" -eq 2 ] && last_line_is "smoke: not run" && grep -qF "SMOKE_APP=qt" "$C/err" && nothing_launched &&
    [ ! -s "$CTL/driver.log" ] && lock_gone || { show; return 1; }
}
# A check of the other app's is refused before the lock, the build or a launch: append under gpui, launch under slint.
a_check_the_app_lacks_is_refused() {
  local ok=0 app check
  for app in gpui slint; do
    new_case "lacks-$app"
    APP=$app
    check=append
    [ "$app" = slint ] && check=launch
    run_smoke "$check"
    { [ "$RC" -eq 2 ] && grep -qxF "NOT RUN $check · the $app app has no check $check" "$C/out" &&
      last_line_is "smoke: not run" && nothing_launched && [ ! -s "$CTL/driver.log" ] && lock_gone; } || { show; ok=1; }
  done
  # Each refused check names itself; one the app has names the checks that stopped the run.
  new_case lacks-mixed
  APP=gpui
  run_smoke launch append delete-undo
  { [ "$RC" -eq 2 ] && [ "$(cat "$C/out")" = "$(printf '%s\n' \
    'NOT RUN launch · refused with the run: the gpui app has no checks append, delete-undo' \
    'NOT RUN append · the gpui app has no check append' 'NOT RUN delete-undo · the gpui app has no check delete-undo' \
    'smoke: not run')" ] && nothing_launched; } || { show; ok=1; }
  return $ok
}
# SMOKE_APP=gpui with no check named runs its own, then the compose checks the Slint app has too, in order: launch,
# shell, japanese, second-launch, new-note, draft and relaunch (ruling R41). The compose checks are the Slint app's,
# unchanged; the editor's text is read from the panel's text area (driver editor), never the focused element's value,
# which the GPUI app never names. shell, on the fake's panel: the show (shown, focused, Close), "hello gpui" typed and
# then in the panel's AX tree as the field's value, Esc and hidden, shown again to an empty field, Close and hidden; and
# the log names the fonts, none of them fallen back. Each of those missing fails it, with its reason.
gpui_checks_are_its_own_and_the_compose_checks() {
  local ok=0 p want log checks
  checks="$(cd "$R" && SMOKE_APP=gpui bash -c '. scripts/smoke/lib.sh && pick_app && echo "$APP_CHECKS"')"
  [ "$checks" = "launch shell japanese second-launch new-note draft relaunch" ] ||
    { echo "the gpui app's checks: $checks"; ok=1; }
  new_case gpui-checks
  APP=gpui OTHER="$CTL/other-app"
  cp "$FAKE_APP" "$OTHER"
  run_smoke
  { [ "$RC" -eq 0 ] &&
    [ "$(sed -E 's/ [0-9]+s$/ Ns/' "$C/out")" = "$(printf '%s\n' 'PASS launch Ns' 'PASS shell Ns' 'PASS japanese Ns' \
      'PASS second-launch Ns' 'PASS new-note Ns' 'PASS draft Ns' 'PASS relaunch Ns' 'smoke: pass')" ] &&
    [ "$(n_launched)" -eq 10 ] && all_gone && lock_gone; } || { show; ok=1; }
  grep -q '^editor ' "$CTL/driver.log" && ! grep -q '^value ' "$CTL/driver.log" ||
    { echo "the gpui run read the focused element's value"; ok=1; }
  # draft's own launch (the eighth) restored with the button, relaunch's second (the tenth) with opt+cmd+z.
  grep -qx 'press Restore draft' "$CTL/inbox.$(launched | sed -n 8p)" &&
    grep -qx 'key opt+cmd+z' "$CTL/inbox.$(launched | sed -n 10p)" || { echo "draft or relaunch didn't restore"; ok=1; }
  # shell's own launch (the second) got exactly this, in this order (then the teardown's quit).
  p="$(launched | sed -n 2p)"
  want="$(printf 'type hello gpui\nkey esc\npress Close\nquit')"
  [ "$(cat "$CTL/inbox.$p" 2>/dev/null)" = "$want" ] || { echo "shell's input:"; cat "$CTL/inbox.$p"; ok=1; }
  # The typed text missing from the panel's tree (GPUI's window read from outside) prints the labels.
  shell_fails no-text driver.ctl 'FAKE_NO_FIELD_TEXT=1' 'the panel.s AX tree has no AXTextArea holding "hello gpui"' || ok=1
  grep -qF 'labels:' "$C/err" || { echo "no labels printed"; ok=1; }
  shell_fails not-empty app.ctl 'FAKE_ESC_KEEPS_TEXT=1' 'shown again, the field isn.t empty' || ok=1
  shell_fails close-stays app.ctl 'FAKE_CLOSE_STAYS=1' 'no hidden after pressing Close' || ok=1
  log=$'INFO notrino_gpui::fonts: fonts: ui A, mono B\nWARN notrino_gpui::fonts: font fell back: wanted A, using B'
  shell_fails fell-back app.ctl "$(printf 'FAKE_LOG=%q' "$log")" 'the log says: WARN .*font fell back: wanted A' || ok=1
  shell_fails no-fonts app.ctl "$(printf 'FAKE_LOG=%q' 'INFO notrino_gpui::app: tray: built')" 'the log has no "fonts: ui "' || ok=1
  return $ok
}
# japanese, on the fake's input method: nihongo composes with no text line and goes in at Return, and Esc in an
# unfinished word drops it with the panel up; the keyboard in use before the run (one not U.S. here) is put back, once.
# Each of those missing fails it, with its own reason; so does a keyboard that can't be read or switched. A switch back
# that takes only on a retry is retried; one that never takes is said loudly, and the trap tries again.
gpui_japanese_composes_and_the_keyboard_comes_back() {
  local ok=0
  new_case gpui-japanese
  APP=gpui
  echo com.apple.keylayout.Dvorak >"$CTL/source"
  run_smoke japanese
  { [ "$RC" -eq 0 ] && grep -qE '^PASS japanese [0-9]+s$' "$C/out" && [ "$(cat "$CTL/source")" = com.apple.keylayout.Dvorak ] &&
    [ "$(switches_to com.apple.keylayout.Dvorak)" -eq 1 ] && all_gone; } || { show; ok=1; }
  japanese_fails latin 'FAKE_JP_LATIN=1' 'composing nihongo, the field holds "nihongo"' || ok=1
  japanese_fails early 'FAKE_JP_TEXT_EARLY=1' 'the app took the unfinished word for text' || ok=1
  japanese_fails late 'FAKE_JP_TEXT_LATE=1' 'the app took the unfinished word for text' || ok=1
  japanese_fails swallowed 'FAKE_JP_RETURN_SWALLOWED=1' 'Return put nothing in' || ok=1
  japanese_fails after-return 'FAKE_JP_WORD=nihongo' 'after Return the field holds "nihongo"' || ok=1
  japanese_fails wrong-word 'FAKE_JP_WORD=二本後' 'nihongo went in as "二本後"' || ok=1
  japanese_fails ni 'FAKE_JP_NI_LATIN=1' 'composing に, the field holds "日本語ni"' || ok=1
  japanese_fails esc-clears 'FAKE_JP_ESC_CLEARS=1' 'after Esc the field holds "", not "日本語"' || ok=1
  japanese_fails esc-hides 'FAKE_JP_ESC_HIDES=1' 'Esc in an unfinished word hid the panel' || ok=1
  japanese_fails refused 'FAKE_SOURCE_REFUSED=1' "can't switch to the keyboard com.apple.inputmethod.Kotoeri" driver.ctl || ok=1
  japanese_fails unreadable 'FAKE_SOURCE_UNREADABLE=1' "can't tell which keyboard is in use" driver.ctl || ok=1
  new_case gpui-japanese-slow-back
  APP=gpui
  echo com.apple.keylayout.Dvorak >"$CTL/source"
  echo 'FAKE_SOURCE_STUCK_CALLS=2' >"$CTL/driver.ctl"
  run_smoke japanese
  { [ "$RC" -eq 0 ] && [ "$(cat "$CTL/source")" = com.apple.keylayout.Dvorak ] &&
    [ "$(switches_to com.apple.keylayout.Dvorak)" -eq 3 ] && ! grep -qF 'THE KEYBOARD IS STILL' "$C/out" "$C/err"; } ||
    { show; ok=1; }
  new_case gpui-japanese-stuck
  APP=gpui
  echo 'FAKE_SOURCE_STUCK=1' >"$CTL/driver.ctl"
  run_smoke japanese
  grep -qF 'THE KEYBOARD IS STILL' "$C/out" "$C/err" || { echo "a keyboard that won't switch back went unsaid"; show; ok=1; }
  # Ten tries after the check, ten more in the trap.
  [ "$(switches_to com.apple.keylayout.US)" -eq 20 ] ||
    { echo "switches back: $(switches_to com.apple.keylayout.US), not 20"; ok=1; }
  return $ok
}
# How often the fake driver was told to switch to the keyboard $1.
switches_to() { grep -cxF "input-source $1" "$CTL/driver.log"; }
# japanese under SMOKE_APP=gpui with the line $2 in the fake's $4 (app.ctl), in case $1: it fails (twice) with the ERE
# $3 in its summary line, and the keyboard is U.S. again.
japanese_fails() {
  new_case "japanese-$1"
  APP=gpui
  printf '%s\n' "$2" >"$CTL/${4:-app.ctl}"
  run_smoke japanese
  [ "$RC" -eq 1 ] && grep -E '^FAIL japanese [0-9]+s · ' "$C/out" | grep -qE -- "$3" && [ "$(n_launched)" -eq 2 ] &&
    [ "$(cat "$CTL/source" 2>/dev/null || echo com.apple.keylayout.US)" = com.apple.keylayout.US ] && all_gone ||
    { show; return 1; }
}
# A run interrupted during japanese: the trap puts the keyboard back.
an_interrupted_japanese_check_puts_the_keyboard_back() {
  new_case japanese-interrupt
  APP=gpui
  echo com.apple.keylayout.Dvorak >"$CTL/source"
  echo 'FAKE_JP_LATIN=1' >"$CTL/app.ctl"
  start_smoke japanese
  wait_for 'grep -q "^editor " "$CTL/driver.log" 2>/dev/null' || { kill "$SMOKE_PID"; finish_smoke; show; return 1; }
  kill -TERM "$SMOKE_PID"
  finish_smoke
  [ "$RC" -eq 2 ] && out_has '^NOT RUN japanese · interrupted \(TERM\)' &&
    [ "$(cat "$CTL/source")" = com.apple.keylayout.Dvorak ] && all_gone && lock_gone || { show; return 1; }
}
# shell under SMOKE_APP=gpui with the line $3 in the fake's $2 (app.ctl or driver.ctl), in case $1: it fails (twice)
# with the ERE $4 in its summary line.
shell_fails() {
  new_case "shell-$1"
  APP=gpui
  printf '%s\n' "$3" >"$CTL/$2"
  run_smoke shell
  [ "$RC" -eq 1 ] && grep -E '^FAIL shell [0-9]+s · ' "$C/out" | grep -qE -- "$4" && [ "$(n_launched)" -eq 2 ] && all_gone ||
    { show; return 1; }
}
# The Slint app's checks gain second-launch, last. With the app up, second-launch starts the same binary again, then
# the other app's (NOTRINO_SMOKE_OTHER_BIN, a fake only), each from the sandbox with exactly the app's environment: each
# hands off and exits 0, the instance lock still holds the app's pid, and the app runs on. A second launch that exits
# non-zero or takes the lock fails it; one that outlives 10 s fails it and is killed, that pid alone.
slint_checks_gain_second_launch() {
  local ok=0 checks p p1 p2 p3 hung
  checks="$(cd "$R" && bash -c '. scripts/smoke/lib.sh && pick_app && echo "$APP_CHECKS"')"
  [ "$checks" = "new-note append draft delete-undo delete-commit two-window relaunch second-launch" ] ||
    { echo "the slint app's checks: $checks"; ok=1; }
  new_case second
  OTHER="$CTL/other-app"
  cp "$FAKE_APP" "$OTHER"
  run_smoke second-launch
  { [ "$RC" -eq 0 ] && out_has '^PASS second-launch [0-9]+s$' && [ "$(n_launched)" -eq 3 ] && all_gone; } || { show; ok=1; }
  p1="$(launched | sed -n 1p)" p2="$(launched | sed -n 2p)" p3="$(launched | sed -n 3p)"
  [ "$(cat "$CTL/bin.$p1" "$CTL/bin.$p2" "$CTL/bin.$p3" 2>/dev/null | tr '\n' ' ')" = "app app other-app " ] ||
    { echo "launched: $(cat "$CTL"/bin.* | tr '\n' ' ')"; ok=1; }
  for p in "$p2" "$p3"; do
    [ "$(grep -vE '^(_|PWD|SHLVL)=' "$CTL/env.$p" | sort)" = "$(grep -vE '^(_|PWD|SHLVL)=' "$CTL/env.$p1" | sort)" ] &&
      [ "$(cat "$CTL/cwd.$p")" = "$(cat "$CTL/cwd.$p1")" ] || { echo "second launch $p: another env or folder"; ok=1; }
  done
  # The other app's binary is the one the seam's link names, canonical.
  new_case second-link
  OTHER="$CTL/other-link"
  cp "$FAKE_APP" "$CTL/other-app"
  ln -s other-app "$OTHER"
  run_smoke second-launch
  { [ "$RC" -eq 0 ] && [ "$(cat "$CTL/bin.$(launched | sed -n 3p)" 2>/dev/null)" = other-app ]; } ||
    { echo "the other app wasn't run by its canonical path"; show; ok=1; }
  second_fails exit 'FAKE_AGAIN_EXIT=3' 'the second launch of .*/app exited 3' || ok=1
  second_fails lock 'FAKE_AGAIN_TAKES_LOCK=1' 'instance.lock holds [0-9]+, not the app.s [0-9]+' || ok=1
  second_fails hang 'FAKE_AGAIN_HANG=1' 'the second launch of .*/app was still running after 10 s: killed' || ok=1
  for hung in $(launched | sed -n '2p;4p'); do
    kill -0 "$hung" 2>/dev/null && { echo "the hung second launch $hung still runs"; ok=1; }
  done
  bystander_alive || ok=1
  # The other app's seam takes a fake only.
  new_case second-real-other
  OTHER=/usr/bin/true
  run_smoke second-launch
  { [ "$RC" -eq 1 ] && grep -qF "refusing NOTRINO_SMOKE_OTHER_BIN=/usr/bin/true" "$C/err" && nothing_launched; } ||
    { show; ok=1; }
  return $ok
}
# A second launch runs inside the tripwire: one started while no tripwire watches the app fails the run, with no retry,
# and isn't started; one that opens a path under a guarded tree (here a stand-in for the other app) trips it as the
# app would, and so does a look that can't see its files: the run fails and stops, and that second launch is killed,
# that pid alone. With no app running, none is started: the check fails with that reason, as any check does.
a_second_launch_runs_inside_the_tripwire() {
  local ok=0 p
  new_case again-unwatched
  write_extra
  echo 'check_again_unwatched() { stop_tripwire; smoke_launch_again "$BIN_REAL"; }' >>"$EXTRA"
  run_smoke again-unwatched passes
  { [ "$RC" -eq 1 ] && grep -E '^FAIL again-unwatched [0-9]+s · ' "$C/out" | grep -qF "no tripwire watches the app" &&
    out_has '^NOT RUN passes · the run stopped: ' && last_line_is "smoke: fail" && [ "$(n_launched)" -eq 1 ] &&
    all_gone && lock_gone; } || { show; ok=1; }
  new_case again-escapes
  : >"$C/realhome/secret"
  OTHER="$CTL/other-app"
  printf '#!/bin/bash\necho $$ >>"%s"\nexec 3<"%s"\nexec sleep 5\n' "$CTL/launched" "$C/realhome/secret" >"$OTHER"
  chmod +x "$OTHER"
  write_extra
  run_smoke second-launch passes
  p="$(launched | sed -n 3p)"
  { [ "$RC" -eq 1 ] && grep -E '^FAIL second-launch [0-9]+s · ' "$C/out" |
    grep -qF "tripwire: the second launch of $OTHER opened $C/realhome/secret" &&
    out_has '^NOT RUN passes · the run stopped: ' && [ "$(n_launched)" -eq 3 ] && [ -n "$p" ] &&
    ! kill -0 "$p" 2>/dev/null && all_gone && bystander_alive && lock_gone; } || { show; ok=1; }
  # An lsof that sees the app's files (the first pid launched) and nothing of any other pid's; the second launch stays
  # up (FAKE_AGAIN_HANG), so its looks are blind while it runs.
  new_case again-blind
  LSOF_SEAM="$CTL/lsof"
  cat >"$LSOF_SEAM" <<EOF
#!/bin/bash
app="\$(sed -n 1p "$CTL/launched" 2>/dev/null)" prev="" pid=""
for a; do [ "\$prev" = -p ] && pid="\$a"; prev="\$a"; done
[ -n "\$app" ] && [ "\$pid" = "\$app" ] && exec /usr/sbin/lsof "\$@"
exit 1
EOF
  chmod +x "$LSOF_SEAM"
  echo 'FAKE_AGAIN_HANG=1' >"$CTL/app.ctl"
  write_extra
  run_smoke second-launch passes
  p="$(launched | sed -n 2p)"
  { [ "$RC" -eq 1 ] && grep -E '^FAIL second-launch [0-9]+s · ' "$C/out" |
    grep -qF "the tripwire can't see the files of the second launch of $CTL/app" &&
    out_has '^NOT RUN passes · the run stopped: ' && [ "$(n_launched)" -eq 2 ] && [ -n "$p" ] &&
    ! kill -0 "$p" 2>/dev/null && all_gone && bystander_alive && lock_gone; } || { show; ok=1; }
  # The app's pid, to smoke_launch_again, one that has exited (the app itself stays up: a check whose app quits fails
  # on that first).
  new_case again-dead
  write_extra
  echo 'check_again_dead() { local gone; sleep 0 & gone=$!; wait "$gone"; (PID="$gone"; smoke_launch_again "$BIN_REAL"); }' \
    >>"$EXTRA"
  run_smoke again-dead
  { [ "$RC" -eq 1 ] && grep -E '^FAIL again-dead [0-9]+s · ' "$C/out" |
    grep -qE "the app \(pid [0-9]+\) isn't running: no second launch of $CTL/app" && [ "$(n_launched)" -eq 2 ] &&
    all_gone && lock_gone; } || { show; ok=1; }
  return $ok
}
# second-launch with the line $2 in the fake app's app.ctl, in case $1: it fails (twice) with the ERE $3 in its line.
second_fails() {
  new_case "second-$1"
  OTHER="$CTL/other-app"
  cp "$FAKE_APP" "$OTHER"
  printf '%s\n' "$2" >"$CTL/app.ctl"
  run_smoke second-launch
  [ "$RC" -eq 1 ] && grep -E '^FAIL second-launch [0-9]+s · ' "$C/out" | grep -qE -- "$3" && all_gone || { show; return 1; }
}
check "SMOKE_APP=gpui uses its binary and its checks" gpui_app_uses_its_binary_and_checks
check "the GPUI app's checks are its own and the compose checks" gpui_checks_are_its_own_and_the_compose_checks
check "japanese composes, fails with its reason, and puts the keyboard back" gpui_japanese_composes_and_the_keyboard_comes_back
check "an interrupted japanese check puts the keyboard back" an_interrupted_japanese_check_puts_the_keyboard_back
check "the Slint app's checks gain second-launch" slint_checks_gain_second_launch
check "a second launch runs inside the tripwire" a_second_launch_runs_inside_the_tripwire
check "an unknown SMOKE_APP is not run" an_unknown_smoke_app_is_not_run
check "a check the app lacks is refused" a_check_the_app_lacks_is_refused

# --- the sandbox ---
the_sandbox_env_is_exact() {
  new_case env
  run_smoke new-note
  [ "$RC" -eq 0 ] || { show; return 1; }
  local p e keys sb l
  p="$(first_pid)"
  e="$CTL/env.$p"
  # bash adds PWD, SHLVL and _ to its own env; the launch gives exactly the rest.
  keys="$(sed -n 's/=.*//p' "$e" | grep -vxE 'PWD|SHLVL|_' | sort | tr '\n' ' ')"
  [ "$keys" = "CFFIXED_USER_HOME HOME NOTRINO_SANDBOX NOTRINO_TRACE NOTRINO_TRASH_DIR PATH TMPDIR " ] ||
    { echo "env keys: $keys"; return 1; }
  sb="$(sed -n 's/^NOTRINO_SANDBOX=//p' "$e")"
  case "$sb" in "$C/tmp/"?*) ;; *) echo "sandbox $sb is not in TMPDIR"; return 1 ;; esac
  for l in "HOME=$sb/home" "CFFIXED_USER_HOME=$sb/home" "TMPDIR=$sb/tmp" "PATH=/usr/bin:/bin" "NOTRINO_TRACE=1" \
    "NOTRINO_TRASH_DIR=$sb/trash"; do
    grep -qxF "$l" "$e" || { echo "env lacks $l"; return 1; }
  done
  [ "$(cat "$CTL/cwd.$p")" = "$sb" ] || { echo "cwd $(cat "$CTL/cwd.$p")"; return 1; }
}
the_settings_are_seeded() {
  new_case settings
  run_smoke new-note
  [ "$RC" -eq 0 ] || { show; return 1; }
  local p s sb l
  p="$(first_pid)"
  s="$CTL/settings.$p"
  sb="$(sed -n 's/^NOTRINO_SANDBOX=//p' "$CTL/env.$p")"
  for l in "root = \"$sb/notes\"" 'hotkey = ""' 'hotkey_screenshot = ""' 'precapture = false' \
    'screenshot_default = false' 'ocr_enabled = false' 'menu_bar_icon = true' 'window_behavior = "normal"' \
    'panel_position = "center"'; do
    grep -qxF "$l" "$s" || { echo "settings lack: $l"; return 1; }
  done
  [ "$(cd "$ROOT/scripts/smoke/seed" && find . -type f | sort)" = "$(cat "$CTL/notes.$p")" ] ||
    { echo "the notes are not the seed"; return 1; }
}
check "the sandbox env is exact, and the cwd is the sandbox" the_sandbox_env_is_exact
check "the settings and the notes are seeded" the_settings_are_seeded

# --- before any input ---
fails_before_input() { # $1 case, $2 app.ctl or driver.ctl line, $3 file, $4 what the FAIL line says
  new_case "$1"
  echo "$2" >"$CTL/$3"
  run_smoke new-note
  [ "$RC" -eq 1 ] && grep -E '^FAIL new-note [0-9]+s · ' "$C/out" | grep -qF -- "$4" && no_input && all_gone &&
    lock_gone || { show; return 1; }
}
a_ready_from_another_pid_fails() { fails_before_input ready-pid 'FAKE_READY_PID=1' app.ctl "ready"; }
a_lock_with_another_pid_fails() { fails_before_input lock-pid 'FAKE_LOCK_PID=1' app.ctl "instance.lock"; }
a_guard_refusal_fails_with_its_line() {
  fails_before_input guard 'FAKE_EXIT=78' app.ctl "notrino sandbox: refusing: x"
}
no_sandbox_on_means_no_input() { fails_before_input no-sandbox-on 'FAKE_NO_SANDBOX_ON=1' app.ctl "sandbox-on"; }
a_sandbox_on_for_another_dir_means_no_input() {
  fails_before_input other-sandbox 'FAKE_SANDBOX_DIR=/private/tmp/elsewhere' app.ctl "sandbox-on"
}
another_binary_means_no_input() { fails_before_input pid-path 'FAKE_PID_PATH=/usr/bin/true' driver.ctl "/usr/bin/true"; }
an_unverified_child_is_never_shown() {
  new_case unverified
  printf 'FAKE_READY_PID=1\nFAKE_IGNORE_QUIT=1\n' >"$CTL/app.ctl"
  run_smoke new-note
  [ "$RC" -eq 1 ] && out_has '^FAIL new-note [0-9]+s · .*ready.*would not quit' && no_input &&
    ! grep -q '^key ' "$CTL/driver.log" && [ "$(n_launched)" -eq 1 ] && all_gone && bystander_alive || { show; return 1; }
}
check "a ready from another pid fails, with no input" a_ready_from_another_pid_fails
check "a child not verified is never shown, even when it won't quit" an_unverified_child_is_never_shown
check "a lock with another pid fails, with no input" a_lock_with_another_pid_fails
check "a guard refusal fails with its line" a_guard_refusal_fails_with_its_line
check "no sandbox-on means no input" no_sandbox_on_means_no_input
check "a sandbox-on for another folder means no input" a_sandbox_on_for_another_dir_means_no_input
check "another binary at the pid means no input" another_binary_means_no_input

# --- the tripwire ---
a_real_home_path_open_fails_and_kills_only_the_child() {
  new_case tripwire
  write_extra
  : >"$C/realhome/secret"
  echo "FAKE_OPEN_AT_LAUNCH=$C/realhome/secret" >"$CTL/app.ctl"
  run_smoke new-note passes
  [ "$RC" -eq 1 ] && grep -E '^FAIL new-note [0-9]+s · ' "$C/out" | grep -qF "$C/realhome/secret" &&
    out_has '^NOT RUN passes · ' && last_line_is "smoke: fail" && [ "$(n_launched)" -eq 1 ] && no_input &&
    all_gone && bystander_alive && lock_gone || { show; return 1; }
}
# Held only mid-check (opened on show, closed before the save): no sample before input or after the check sees it, only
# the background watch.
a_path_opened_mid_check_trips_it_too() {
  new_case tripwire-late
  : >"$C/realhome/secret"
  printf 'FAKE_OPEN_ON_SHOW=%s\nFAKE_SAVE_DELAY=3\nFAKE_CLOSE_BEFORE_SAVE=1\n' "$C/realhome/secret" >"$CTL/app.ctl"
  run_smoke new-note
  [ "$RC" -eq 1 ] && grep -E '^FAIL new-note [0-9]+s · ' "$C/out" | grep -qF "$C/realhome/secret" &&
    [ "$(n_launched)" -eq 1 ] && all_gone && bystander_alive || { show; return 1; }
}
# The quit is watched too: the app flushes its drafts and state on the way out.
a_path_opened_while_quitting_trips_it() {
  new_case tripwire-quit
  write_extra
  : >"$C/realhome/secret"
  echo "FAKE_OPEN_ON_QUIT=$C/realhome/secret" >"$CTL/app.ctl"
  run_smoke new-note passes
  [ "$RC" -eq 1 ] && grep -E '^FAIL new-note [0-9]+s · ' "$C/out" | grep -qF "$C/realhome/secret" &&
    out_has '^NOT RUN passes · ' && [ "$(n_launched)" -eq 1 ] && all_gone && bystander_alive || { show; return 1; }
}
allow_paths_let_a_read_through_but_never_a_write() {
  local list="$R/scripts/smoke/allow-paths" ok=0 mode
  for mode in OPEN WRITE; do
    new_case "allow-$mode"
    mkdir -p "$C/realhome/fonts"
    : >"$C/realhome/fonts/f"
    echo "$C/realhome/fonts" >"$list"
    echo "FAKE_${mode}_AT_LAUNCH=$C/realhome/fonts/f" >"$CTL/app.ctl"
    run_smoke new-note
    if [ "$mode" = OPEN ]; then
      { [ "$RC" -eq 0 ] && out_has '^PASS new-note '; } || { show; ok=1; }
    else
      { [ "$RC" -eq 1 ] && grep -E '^FAIL new-note ' "$C/out" | grep -qF "$C/realhome/fonts/f"; } || { show; ok=1; }
    fi
  done
  cp "$ROOT/scripts/smoke/allow-paths" "$list"
  return $ok
}
# cargo hard-links target/debug/notrino and target/debug/deps/notrino-<hash>: the kernel may name either.
a_hard_link_of_the_binary_in_target_is_the_binary() {
  local deps="$R/target/debug/deps" ok=0 f
  for f in notrino-0123abcd other; do
    new_case "hard-link-$f"
    REAL="$R"
    mkdir -p "$deps"
    rm -f "$deps/notrino-0123abcd"
    ln "$CTL/app" "$deps/notrino-0123abcd"
    : >"$deps/other"
    echo "FAKE_PID_PATH=$deps/notrino-0123abcd" >"$CTL/driver.ctl"
    echo "FAKE_OPEN_AT_LAUNCH=$deps/$f" >"$CTL/app.ctl"
    run_smoke new-note
    if [ "$f" = other ]; then
      { [ "$RC" -eq 1 ] && grep -E '^FAIL new-note ' "$C/out" | grep -qF "$deps/other"; } || { show; ok=1; }
    else
      { [ "$RC" -eq 0 ] && out_has '^PASS new-note '; } || { show; ok=1; }
    fi
  done
  rm -rf "$R/target"
  return $ok
}
check "a real-home path open fails the run and kills only the child" a_real_home_path_open_fails_and_kills_only_the_child
check "a hard link of the binary in target/ is the binary" a_hard_link_of_the_binary_in_target_is_the_binary
check "a path held open only mid-check trips the background watch" a_path_opened_mid_check_trips_it_too
check "a path opened while quitting trips it" a_path_opened_while_quitting_trips_it
check "allow-paths let a read through, never a write" allow_paths_let_a_read_through_but_never_a_write

# The tripwire fails closed: a look at the app's files that shows neither its folder nor its binary (here an lsof that
# prints nothing) fails the run, before any input ($1 = launch) or during the check, once the panel has shown ($1 =
# show; the real lsof until then).
blind_lsof() {
  LSOF_SEAM="$CTL/lsof"
  printf '#!/bin/bash\n[ "%s" = show ] && [ ! -e "%s" ] && exec /usr/sbin/lsof "$@"\nexit 1\n' "$1" "$CTL/shown" \
    >"$LSOF_SEAM"
  chmod +x "$LSOF_SEAM"
}
a_blind_tripwire_fails_the_run() {
  local ok=0
  new_case blind-launch
  blind_lsof launch
  run_smoke new-note
  { [ "$RC" -eq 1 ] && grep -E '^FAIL new-note [0-9]+s · ' "$C/out" | grep -qF "the tripwire can't see the app's files" &&
    no_input && [ "$(n_launched)" -eq 1 ] && all_gone && bystander_alive && lock_gone; } || { show; ok=1; }
  new_case blind-show
  blind_lsof show
  echo 'FAKE_SAVE_DELAY=3' >"$CTL/app.ctl" # the background watch looks while the save waits
  run_smoke new-note
  { [ "$RC" -eq 1 ] && grep -E '^FAIL new-note [0-9]+s · ' "$C/out" | grep -qF "the tripwire can't see the app's files" &&
    [ -e "$CTL/shown" ] && [ "$(n_launched)" -eq 1 ] && all_gone && bystander_alive; } || { show; ok=1; }
  return $ok
}
check "a tripwire that can't see the app's files fails the run" a_blind_tripwire_fails_the_run

# --- the idle rule and the other gates ---
not_run_before_launch() { # $1 case, $2 file, $3 line, $4 what the NOT RUN line says
  new_case "$1"
  echo "$3" >"$CTL/$2"
  run_smoke new-note
  [ "$RC" -eq 2 ] && grep -E '^NOT RUN new-note · ' "$C/out" | grep -qF -- "$4" && last_line_is "smoke: not run" &&
    nothing_launched && lock_gone || { show; return 1; }
}
not_idle_means_not_run() {
  new_case idle
  set_idle 10
  run_smoke new-note
  [ "$RC" -eq 2 ] && grep -E '^NOT RUN new-note · ' "$C/out" | grep -qF -- "< 180s" && last_line_is "smoke: not run" &&
    nothing_launched && lock_gone || { show; return 1; }
}
his_panel_open_means_not_run() { not_run_before_launch panel driver.ctl 'FAKE_OTHERS=0' "Nōtrino window"; }
an_unsure_panel_check_means_not_run() { not_run_before_launch panel-unsure driver.ctl 'FAKE_OTHERS=9' "exit 9"; }
a_locked_screen_means_not_run() { not_run_before_launch locked driver.ctl 'FAKE_SESSION=1' "session"; }
missing_access_means_not_run() { not_run_before_launch access driver.ctl 'FAKE_ACCESS=3' "Accessibility"; }
input_during_the_run_stops_it() {
  new_case touch
  write_extra
  echo 'FAKE_TOUCH_ON_SHOW=1' >"$CTL/app.ctl"
  run_smoke new-note passes
  [ "$RC" -eq 2 ] && out_has '^NOT RUN new-note · input during the run: .*before any post of ours' &&
    out_has '^NOT RUN passes · ' && last_line_is "smoke: not run" && [ "$(n_launched)" -eq 1 ] &&
    ! grep -qE '^(type|key) ' "$CTL"/inbox.* && all_gone && lock_gone || { show; return 1; }
}
# Our own posts reset the counters too (the fake driver's, like the real one's): an input up to 300 ms after our last
# post is taken for the post's own; one a second later is Graham's.
a_reset_just_after_our_post_is_ours() {
  new_case post-100
  echo 'FAKE_RESET_AFTER_POST_MS=100' >"$CTL/driver.ctl"
  run_smoke new-note
  [ "$RC" -eq 0 ] && out_has '^PASS new-note ' || { show; return 1; }
}
a_reset_a_second_after_our_post_is_graham() {
  new_case post-1000
  echo 'FAKE_RESET_AFTER_POST_MS=1000' >"$CTL/driver.ctl"
  run_smoke new-note
  [ "$RC" -eq 2 ] && out_has '^NOT RUN new-note · input during the run: .*more than 300 ms after our last post' &&
    [ "$(grep -c '^key ' "$CTL/driver.log")" -eq 0 ] && all_gone && lock_gone || { show; return 1; }
}
# An input before the run started (just past the idle rule) is not one during it.
a_reset_before_the_run_is_not_input() {
  new_case before-run
  set_idle 181
  run_smoke new-note
  [ "$RC" -eq 0 ] && out_has '^PASS new-note ' || { show; return 1; }
}
an_unreadable_last_input_counts_as_input() {
  new_case unreadable
  echo 'FAKE_LAST_INPUT_FAIL=1' >"$CTL/driver.ctl"
  run_smoke new-note
  [ "$RC" -eq 2 ] && out_has '^NOT RUN new-note · input watch: unreadable' && no_input && all_gone ||
    { show; return 1; }
}
check "not idle means not run" not_idle_means_not_run
check "his panel open means not run" his_panel_open_means_not_run
check "a panel check that can't tell means not run" an_unsure_panel_check_means_not_run
check "a locked screen means not run" a_locked_screen_means_not_run
check "missing Accessibility means not run" missing_access_means_not_run
check "input during the run stops it" input_during_the_run_stops_it
check "an input just after our own post is ours" a_reset_just_after_our_post_is_ours
check "an input a second after our own post is Graham's" a_reset_a_second_after_our_post_is_graham
check "an input before the run is not one during it" a_reset_before_the_run_is_not_input
check "an unreadable last input counts as input" an_unreadable_last_input_counts_as_input

# --- a sandbox app an earlier run left behind ---
# A SIGKILL skips the traps and leaves the sandbox app running, launchd's (pid 1), or a second launch of either app's
# binary. The next run is not run while a process runs this worktree's target/debug/notrino or notrino-gpui, or its
# deps hard link, with parent 1, whichever app is under test, and it signals nothing. A stand-in (a copy of sleep,
# signed ad hoc so it runs) is the copy's target/debug/notrino; under SMOKE_APP=gpui it is the other app's.
orphan_root() {
  ORPHAN_ROOT="$TMP/orphan-root"
  [ -x "$ORPHAN_ROOT/target/debug/notrino" ] && return 0
  copy_root "$ORPHAN_ROOT"
  mkdir -p "$ORPHAN_ROOT/target/debug/deps"
  cp /bin/sleep "$ORPHAN_ROOT/target/debug/notrino" &&
    codesign -f -s - "$ORPHAN_ROOT/target/debug/notrino" 2>/dev/null &&
    ln "$ORPHAN_ROOT/target/debug/notrino" "$ORPHAN_ROOT/target/debug/deps/notrino-0123abcd"
}
an_orphaned_sandbox_app_means_not_run() {
  local p bin check ok=0
  orphan_root || { echo "no stand-in binary"; return 1; }
  # Its parent alive (this test): not an orphan, so the run goes on.
  new_case orphan-parent
  UNDER_TEST="$ORPHAN_ROOT"
  "$ORPHAN_ROOT/target/debug/notrino" 60 &
  p=$!
  echo "$p" >>"$TMP/stray-pids"
  run_smoke new-note
  { [ "$RC" -eq 0 ] && out_has '^PASS new-note ' && kill -0 "$p"; } || { show; ok=1; }
  kill "$p" 2>/dev/null
  wait "$p" 2>/dev/null
  # The binary, then its hard link, its parent gone; under either app.
  for bin in notrino deps/notrino-0123abcd gpui:notrino gpui:deps/notrino-0123abcd; do
    new_case "orphan-$(echo "$bin" | tr ':/' '--')"
    UNDER_TEST="$ORPHAN_ROOT"
    check=new-note
    case "$bin" in gpui:*) APP=gpui check=launch bin="${bin#gpui:}" ;; esac
    ("$ORPHAN_ROOT/target/debug/$bin" 60 >/dev/null 2>&1 & echo $! >"$C/orphan")
    p="$(cat "$C/orphan")"
    echo "$p" >>"$TMP/stray-pids"
    wait_for '[ "$(ps -o ppid= -p "$p" | tr -d " ")" = 1 ]' || { echo "pid $p never became launchd's"; ok=1; }
    run_smoke "$check"
    { [ "$RC" -eq 2 ] && grep -E "^NOT RUN $check · " "$C/out" | grep -qF "sandbox app is still running: pid $p (" &&
      last_line_is "smoke: not run" && nothing_launched && [ ! -s "$CTL/driver.log" ] && kill -0 "$p" && lock_gone; } ||
      { echo "$APP:$bin"; show; ok=1; }
    kill "$p" 2>/dev/null
  done
  return $ok
}
check "a sandbox app an earlier run left behind means not run" an_orphaned_sandbox_app_means_not_run

# --- long waits ---
# No wait in a check holds up Graham's input or a signal for more than about half a second: delete-undo's 10 s past
# the delete (smoke_sleep), and a long wait-trace (it goes in steps). A check that waits 13 s for an event never logged:
write_long_wait_extra() {
  EXTRA="$C/extra.sh"
  cat >"$EXTRA" <<'EOF'
check_long_wait() {
  smoke_show
  : >"$(dirname "${BASH_SOURCE[0]}")/waiting"
  "$DRIVER" wait-trace "$TRACE" never-logged 13000 >/dev/null || { echo "no never-logged"; return 1; }
}
EOF
}
# Starts the run of check $1, waits for the condition $2 and a second more, does $3 (set_idle 0, Graham's input, or a
# TERM), and waits for the run's end: STOP_MS is how long that took.
stop_mid_wait() {
  local t0
  start_smoke "$1"
  wait_for "$2" || { echo "never reached: $2"; finish_smoke; return 1; }
  sleep 1
  t0="$(now_ms)"
  eval "$3"
  finish_smoke
  STOP_MS=$(($(now_ms) - t0))
}
input_during_a_long_wait_stops_the_run_at_once() {
  local ok=0
  new_case long-sleep-input
  stop_mid_wait delete-undo 'grep -qx "press Undo" "$CTL"/inbox.* 2>/dev/null' 'set_idle 0'
  { [ "$RC" -eq 2 ] && out_has '^NOT RUN delete-undo · input during the run' && [ "$STOP_MS" -le 3000 ] && all_gone; } ||
    { echo "stopped after ${STOP_MS:-?} ms"; show; ok=1; }
  new_case long-trace-input
  write_long_wait_extra
  stop_mid_wait long-wait '[ -e "$C/waiting" ]' 'set_idle 0'
  { [ "$RC" -eq 2 ] && out_has '^NOT RUN long-wait · input during the run' && [ "$STOP_MS" -le 3000 ] && all_gone; } ||
    { echo "stopped after ${STOP_MS:-?} ms"; show; ok=1; }
  return $ok
}
a_term_during_a_long_wait_ends_the_run_at_once() {
  local ok=0
  new_case long-sleep-term
  stop_mid_wait delete-undo 'grep -qx "press Undo" "$CTL"/inbox.* 2>/dev/null' 'kill -TERM "$SMOKE_PID"'
  { [ "$RC" -eq 2 ] && out_has '^NOT RUN delete-undo · interrupted \(TERM\)' && [ "$STOP_MS" -le 3000 ] && all_gone &&
    lock_gone && helpers_gone; } || { echo "stopped after ${STOP_MS:-?} ms"; show; ok=1; }
  new_case long-trace-term
  write_long_wait_extra
  stop_mid_wait long-wait '[ -e "$C/waiting" ]' 'kill -TERM "$SMOKE_PID"'
  { [ "$RC" -eq 2 ] && out_has '^NOT RUN long-wait · interrupted \(TERM\)' && [ "$STOP_MS" -le 3000 ] && all_gone &&
    lock_gone && helpers_gone; } || { echo "stopped after ${STOP_MS:-?} ms"; show; ok=1; }
  return $ok
}
# checks.sh keeps to it: no plain sleep over 0.5 s, and no wait-trace inside $(…) (bash holds a trap until it ends).
the_checks_never_wait_long_in_one_command() {
  local f="$ROOT/scripts/smoke/checks.sh" long subst
  long="$(grep -oE '(^|[^_[:alnum:]])sleep +[0-9.]+' "$f" | grep -oE '[0-9.]+$' | awk '$1 + 0 > 0.5')"
  subst="$(grep -nF '$("$DRIVER" wait-trace' "$f")"
  [ -z "$long" ] && [ -z "$subst" ] || { echo "sleeps over 0.5 s: ${long:-none}; wait-traces in \$(…): ${subst:-none}"; return 1; }
}
check "input during a long wait stops the run at once" input_during_a_long_wait_stops_the_run_at_once
check "a TERM during a long wait ends the run at once" a_term_during_a_long_wait_ends_the_run_at_once
check "the checks never wait long in one command" the_checks_never_wait_long_in_one_command

# --- quitting ---
a_child_that_wont_quit_is_killed_alone() {
  new_case hung
  echo 'FAKE_IGNORE_QUIT=1' >"$CTL/app.ctl"
  local t0=$SECONDS p
  run_smoke new-note
  p="$(first_pid)"
  [ "$RC" -eq 1 ] && out_has '^FAIL new-note [0-9]+s · .*quit' && [ $((SECONDS - t0)) -le 30 ] &&
    [ "$(n_launched)" -eq 1 ] && grep -qxF "key $p cmd+q" "$CTL/driver.log" && all_gone && bystander_alive &&
    [ "$(n_left)" -eq 1 ] && lock_gone || { show; return 1; }
}
# The fallback's cmd+q is a post of ours too: the next check's input watch must not take it for Graham's (the slow quit
# puts it well past the check's last post).
quit_falls_back_to_cmd_q() {
  new_case cmd-q
  write_extra
  printf 'FAKE_QUIT_EXIT=6\nFAKE_QUIT_SLOW=1\n' >"$CTL/driver.ctl"
  run_smoke new-note passes
  [ "$RC" -eq 0 ] && out_has '^PASS new-note ' && out_has '^PASS passes ' &&
    grep -qxF "key $(first_pid) cmd+q" "$CTL/driver.log" && all_gone || { show; return 1; }
}
an_interrupt_leaves_no_child() {
  new_case interrupt
  echo 'FAKE_SAVE_DELAY=2' >"$CTL/app.ctl"
  local i=0
  set -m # a job of its own, so SIGINT isn't ignored in it
  start_smoke new-note
  set +m
  while [ ! -e "$CTL/shown" ] && [ "$i" -lt 150 ]; do sleep 0.1; i=$((i + 1)); done
  [ -e "$CTL/shown" ] || { show; return 1; }
  kill -INT "$SMOKE_PID"
  finish_smoke
  [ "$RC" -eq 2 ] && out_has '^NOT RUN new-note · interrupted' && last_line_is "smoke: not run" && all_gone &&
    lock_gone && helpers_gone && bystander_alive || { show; return 1; }
}
# Only exit 6 shows the panel: an 8 (the identity guard) waits out the quit's grace, then kills.
only_exit_6_shows_the_panel() {
  new_case quit-8
  echo 'FAKE_QUIT_EXIT=8' >"$CTL/driver.ctl"
  local t0=$SECONDS p
  run_smoke new-note
  p="$(first_pid)"
  [ "$RC" -eq 1 ] && out_has '^FAIL new-note [0-9]+s · the app would not quit' && [ $((SECONDS - t0)) -ge 9 ] &&
    ! grep -q '^key [0-9]* cmd+q' "$CTL/driver.log" && [ "$(grep -c . "$CTL/shown")" -eq 1 ] && all_gone ||
    { show; return 1; }
}
# Graham touches something while the quit runs: no show and no cmd+q; the grace, then the kill; the run stops.
input_during_the_quit_means_nothing_shown() {
  new_case quit-touch
  write_extra
  printf 'FAKE_QUIT_EXIT=6\nFAKE_QUIT_TOUCH=1\n' >"$CTL/driver.ctl"
  run_smoke new-note passes
  [ "$RC" -eq 1 ] && out_has '^FAIL new-note [0-9]+s · the app would not quit' && out_has '^NOT RUN passes · .*input' &&
    ! grep -q '^key [0-9]* cmd+q' "$CTL/driver.log" && [ "$(grep -c . "$CTL/shown")" -eq 1 ] && all_gone ||
    { show; return 1; }
}
# A child not verified before input gets the quit's grace when the driver returns at once, and is never shown.
an_unverified_child_gets_the_quit_grace() {
  new_case unverified-grace
  printf 'FAKE_READY_PID=1\nFAKE_MAX_LIFE=3\n' >"$CTL/app.ctl"
  echo 'FAKE_QUIT_EXIT=6' >"$CTL/driver.ctl"
  run_smoke new-note
  [ "$RC" -eq 1 ] && out_has '^FAIL new-note [0-9]+s · .*ready' && ! out_has 'would not quit' && no_input &&
    ! grep -q '^key ' "$CTL/driver.log" && all_gone || { show; return 1; }
}
check "a child that won't quit is killed alone, within ~20 s" a_child_that_wont_quit_is_killed_alone
check "quit falls back to the panel's cmd+q" quit_falls_back_to_cmd_q
check "only exit 6 shows the panel" only_exit_6_shows_the_panel
check "input during the quit means nothing is shown" input_during_the_quit_means_nothing_shown
check "an unverified child gets the quit's grace" an_unverified_child_gets_the_quit_grace
check "an interrupt leaves no child" an_interrupt_leaves_no_child

# --keep never keeps the screenshot check's sandbox (a capture of the real screen), even when the run is interrupted;
# another check's it keeps. --with-screenshot with the check named runs it once.
an_interrupted_screenshot_check_never_keeps_its_sandbox() {
  new_case shot-keep
  start_smoke --keep --with-screenshot screenshot
  wait_for '[ -e "$CTL/shown" ]' && sleep 0.5
  kill -TERM "$SMOKE_PID"
  finish_smoke
  { [ "$RC" -eq 2 ] && out_has '^NOT RUN screenshot · interrupted' && [ "$(grep -c screenshot "$C/out")" -eq 1 ] &&
    [ -e "$CTL/shown" ] && [ "$(n_left)" -eq 0 ] && all_gone && lock_gone; } || { show; return 1; }
  new_case keep-interrupt
  echo 'FAKE_SAVE_DELAY=2' >"$CTL/app.ctl"
  start_smoke --keep new-note
  wait_for '[ -e "$CTL/shown" ]' && sleep 0.5
  kill -TERM "$SMOKE_PID"
  finish_smoke
  [ "$RC" -eq 2 ] && out_has '^NOT RUN new-note · interrupted' && [ "$(n_left)" -eq 1 ] && all_gone || { show; return 1; }
}
check "an interrupted screenshot check never keeps its sandbox, --keep or not" an_interrupted_screenshot_check_never_keeps_its_sandbox

# --- the run lock ---
a_live_lock_refuses_and_a_dead_one_is_taken() {
  new_case lock
  mkdir "$C/lock"
  echo "$BYSTANDER" >"$C/lock/pid"
  run_smoke new-note
  { [ "$RC" -eq 2 ] && grep -E '^NOT RUN new-note · ' "$C/out" | grep -qF "$BYSTANDER" && nothing_launched &&
    [ "$(cat "$C/lock/pid")" = "$BYSTANDER" ]; } || { show; return 1; }
  local d
  sh -c 'exit 0' &
  d=$!
  wait "$d"
  echo "$d" >"$C/lock/pid"
  run_smoke new-note
  [ "$RC" -eq 0 ] && out_has '^PASS new-note ' && lock_gone || { show; return 1; }
}
check "a live lock refuses and a dead one is taken" a_live_lock_refuses_and_a_dead_one_is_taken

# --- retries, sandboxes, the summary ---
a_failed_check_runs_once_more() {
  new_case flaky
  write_extra
  run_smoke fails-once
  { [ "$RC" -eq 0 ] && out_has '^FLAKY fails-once [0-9]+s$' && last_line_is "smoke: pass" &&
    [ "$(n_launched)" -eq 2 ]; } || { show; return 1; }
  new_case fails
  write_extra
  run_smoke fails-always
  [ "$RC" -eq 1 ] && out_has '^FAIL fails-always [0-9]+s · always fails$' && last_line_is "smoke: fail" &&
    [ "$(n_launched)" -eq 2 ] || { show; return 1; }
}
a_pass_removes_the_sandbox_and_a_fail_keeps_it() {
  new_case kept-pass
  run_smoke new-note
  { [ "$RC" -eq 0 ] && [ "$(n_left)" -eq 0 ]; } || { show; return 1; }
  new_case kept-keep
  run_smoke --keep new-note
  { [ "$RC" -eq 0 ] && [ "$(n_left)" -eq 1 ]; } || { show; return 1; }
  new_case kept-fail
  write_extra
  run_smoke fails-always
  [ "$RC" -eq 1 ] && [ "$(n_left)" -eq 2 ] || { show; return 1; }
  local d
  for d in "$C/tmp"/*; do grep -qF "$d" "$C/err" || { echo "kept $d is not named"; show; return 1; }; done
}
the_summary_has_one_line_per_check() {
  new_case summary
  write_extra
  run_smoke new-note fails-always passes
  local want got
  got="$(sed -E 's/ [0-9]+s( ·|$)/ Ns\1/' "$C/out")"
  want="$(printf 'PASS new-note Ns\nFAIL fails-always Ns · always fails\nPASS passes Ns\nsmoke: fail')"
  [ "$RC" -eq 1 ] && [ "$got" = "$want" ] || { echo "summary:"; cat "$C/out"; return 1; }
}
the_new_note_check_needs_one_new_note() {
  new_case two-notes
  echo 'FAKE_SAVE_COPIES=2' >"$CTL/app.ctl"
  run_smoke new-note
  { [ "$RC" -eq 1 ] && out_has '^FAIL new-note [0-9]+s · .*2 new notes'; } || { show; return 1; }
  new_case no-save
  echo 'FAKE_NO_SAVE=1' >"$CTL/app.ctl"
  run_smoke new-note
  [ "$RC" -eq 1 ] && out_has '^FAIL new-note [0-9]+s · .*saved' || { show; return 1; }
}
an_unknown_check_is_refused() {
  new_case unknown
  run_smoke no-such-check
  [ "$RC" -eq 1 ] && grep -qF "no-such-check" "$C/err" && nothing_launched && [ ! -s "$CTL/driver.log" ] ||
    { show; return 1; }
}
check "a failed check runs once more" a_failed_check_runs_once_more
check "a pass removes the sandbox and a fail keeps it" a_pass_removes_the_sandbox_and_a_fail_keeps_it
check "the summary has one line per check" the_summary_has_one_line_per_check
check "the new-note check needs exactly one new note with its line" the_new_note_check_needs_one_new_note
check "an unknown check is refused" an_unknown_check_is_refused

# --- the checks' assertions, on the fake app's panel ---
# draft: the editor is blank before its restore (the footer's ↺, Restore draft). An Esc that leaves the text in the
# editor and a restore that restores nothing would pass without that.
the_draft_check_needs_a_blank_editor_first() {
  new_case draft
  run_smoke draft
  { [ "$RC" -eq 0 ] && out_has '^PASS draft '; } || { show; return 1; }
  new_case draft-not-blank
  printf 'FAKE_ESC_KEEPS_TEXT=1\nFAKE_NO_RESTORE=1\n' >"$CTL/app.ctl"
  run_smoke draft
  [ "$RC" -eq 1 ] &&
    out_has "^FAIL draft [0-9]+s · before pressing Restore draft the editor isn't blank: it holds \"smoke draft " ||
    { show; return 1; }
}
# Both ways to restore a draft are covered: draft presses the footer's ↺ (Restore draft) and never keys ⌥⌘Z; relaunch
# keys ⌥⌘Z in the relaunched app and never presses ↺.
the_draft_and_relaunch_checks_cover_both_restores() {
  new_case restore-button
  run_smoke draft
  { [ "$RC" -eq 0 ] && out_has '^PASS draft ' && grep -qx 'press Restore draft' "$CTL"/inbox.* &&
    ! grep -qx 'key opt+cmd+z' "$CTL"/inbox.*; } || { show; return 1; }
  new_case restore-keys
  run_smoke relaunch
  { [ "$RC" -eq 0 ] && out_has '^PASS relaunch ' && [ "$(n_launched)" -eq 2 ] &&
    grep -qx 'key opt+cmd+z' "$CTL/inbox.$(launched | sed -n 2p)" &&
    ! grep -qx 'press Restore draft' "$CTL"/inbox.*; } || { show; return 1; }
}
# value's exit 10 (nothing focused to read) is "not yet" while a check waits, and never a blank editor.
nothing_to_read_is_never_a_blank_editor() {
  new_case value-late
  echo 'FAKE_VALUE_NONE_CALLS=3' >"$CTL/driver.ctl"
  run_smoke draft
  { [ "$RC" -eq 0 ] && out_has '^PASS draft '; } || { show; return 1; }
  new_case value-none
  echo 'FAKE_VALUE_NONE=1' >"$CTL/driver.ctl"
  run_smoke draft
  [ "$RC" -eq 1 ] && out_has "^FAIL draft [0-9]+s · before pressing Restore draft the editor isn't blank: it holds nothing" ||
    { show; return 1; }
}
# delete-undo: before its Undo, the delete shows a blank new note and the footer line naming the note.
delete_undo_checks_the_delete_before_its_undo() {
  local ok=0
  new_case undo
  run_smoke delete-undo
  { [ "$RC" -eq 0 ] && out_has '^PASS delete-undo ' && grep -qx 'press Undo' "$CTL"/inbox.*; } || { show; ok=1; }
  new_case undo-not-blank
  echo 'FAKE_DELETE_NOBLANK=1' >"$CTL/app.ctl"
  run_smoke delete-undo
  { [ "$RC" -eq 1 ] && out_has '^FAIL delete-undo [0-9]+s · the panel doesn.t show a blank new note' &&
    ! grep -qx 'press Undo' "$CTL"/inbox.*; } || { show; ok=1; }
  new_case undo-no-footer
  echo 'FAKE_DELETE_NOFOOTER=1' >"$CTL/app.ctl"
  run_smoke delete-undo
  { [ "$RC" -eq 1 ] && out_has '^FAIL delete-undo [0-9]+s · the footer line doesn.t say Deleted "A long first line' &&
    ! grep -qx 'press Undo' "$CTL"/inbox.*; } || { show; ok=1; }
  return $ok
}
check "the draft check needs a blank editor before its restore" the_draft_check_needs_a_blank_editor_first
check "draft restores with the button and relaunch with opt+cmd+z" the_draft_and_relaunch_checks_cover_both_restores
check "nothing to read is never a blank editor" nothing_to_read_is_never_a_blank_editor
check "delete-undo checks the delete before its Undo" delete_undo_checks_the_delete_before_its_undo

# "$DRIVER" pid commands go only to the live child: another pid, or the child once it is gone, is refused.
a_driver_step_for_anything_but_the_live_child_is_refused() {
  new_case drv-pid
  EXTRA="$C/extra.sh"
  cat >"$EXTRA" <<'EOF'
check_other_pid() {
  "$DRIVER" type 1 x
  [ $? -eq 97 ] || { echo "a type for pid 1 went through"; return 1; }
}
check_after_exit() {
  smoke_show
  sleep 1
  "$DRIVER" type "$PID" x
  [ $? -eq 97 ] || { echo "a type for the gone child went through"; return 1; }
}
EOF
  run_smoke other-pid
  { [ "$RC" -eq 0 ] && out_has '^PASS other-pid ' && ! grep -q '^type ' "$CTL/driver.log"; } || { show; return 1; }
  new_case drv-gone
  EXTRA="$TMP/c/drv-pid/extra.sh"
  echo 'FAKE_EXIT_ON_SHOW=1' >"$CTL/app.ctl"
  run_smoke after-exit
  [ "$RC" -eq 1 ] && out_has '^FAIL after-exit [0-9]+s · the app exited during the check' &&
    ! grep -q '^type ' "$CTL/driver.log" || { show; return 1; }
}
check "a driver step for anything but the live child is refused" a_driver_step_for_anything_but_the_live_child_is_refused

# --- smoke_relaunch ---
# A relaunch quits the app through the driver, launches it again in the same sandbox, and checks the new pid as at
# launch; the first trace is kept.
write_relaunch_extra() {
  EXTRA="$C/extra.sh"
  cat >"$EXTRA" <<'EOF'
check_relaunches() {
  local first="$PID"
  smoke_relaunch || return 1
  [ "$PID" != "$first" ] || { echo "the same pid"; return 1; }
  kill -0 "$first" 2>/dev/null && { echo "the first app still runs"; return 1; }
  [ -f "${TRACE%.jsonl}.first.jsonl" ] || { echo "no first trace"; return 1; }
  grep -qF "\"pid\":$PID}" "$TRACE" || { echo "the trace isn't the new app's"; return 1; }
}
EOF
}
a_relaunch_checks_the_new_app_as_at_launch() {
  new_case relaunch
  write_relaunch_extra
  run_smoke relaunches
  [ "$RC" -eq 0 ] && out_has '^PASS relaunches ' && [ "$(n_launched)" -eq 2 ] && all_gone &&
    grep -qx quit "$CTL/inbox.$(first_pid)" || { show; return 1; }
}
# A relaunched app that fails the checks before input gets no input, even when its quit falls back (driver exit 6):
# no show, no cmd+q, only the wait and the kill.
an_unverified_relaunch_gets_no_input() {
  new_case relaunch-unverified
  write_relaunch_extra
  echo 'FAKE_RELAUNCH_READY_PID=1' >"$CTL/app.ctl"
  echo 'FAKE_QUIT_EXIT_RELAUNCHED=6' >"$CTL/driver.ctl"
  run_smoke relaunches
  [ "$RC" -eq 1 ] && out_has '^FAIL relaunches [0-9]+s · after the relaunch: the trace.s ready names pid 1, .*killed' &&
    [ "$(n_launched)" -eq 2 ] && no_input && ! grep -q "^labels $(launched | sed -n 2p)\$" "$CTL/driver.log" && all_gone ||
    { show; return 1; }
}
check "a relaunch checks the new app as at launch" a_relaunch_checks_the_new_app_as_at_launch
check "an unverified relaunch gets no input" an_unverified_relaunch_gets_no_input

check "the bystander outlived every run" bystander_alive

[ $fails -eq 0 ] && { echo "PASS"; exit 0; }
echo "$fails failure(s)"
exit 1
