# scripts/smoke/lib.sh: what scripts/smoke.sh does. Sourced, never run. Bash 3.2 (macOS's /bin/bash).
#
# A run, in order:
#  1. the run lock (a mkdir lock holding the pid: a live holder means not run, a dead one is taken);
#  2. the arming gate (the real binary runs only once scripts/smoke/armed exists; a fake script bypasses it);
#  3. the build (cargo build -p notrino -p notrino-gpui, both apps: second-launch starts the other's binary; then
#     build-tools.sh for the driver);
#  4. the gates (no sandbox app an earlier run left behind, check-access, idle >= 180 s unless --now, session-ok, no
#     other Nōtrino window on screen);
#  5. per check, a fresh sandbox; 6. the launch, and the checks before any input (sandbox-on names the sandbox,
#     ready and instance.lock name the child, pid-path is the binary, lsof sees the app's files and no escape);
#  7. the tripwire; 8. the input watch before each driver step, every half second of a long wait, and after each look
#     at a second launch's files (a step: 0.1 s and one lsof, a second lsof 0.2 s later when the first is blind);
#  9. the check; 10. the teardown; 11. one retry of a failed check.
#  12. The trap quits the child, stops the tripwire and frees the lock on INT, TERM, HUP or EXIT. Bash runs a trap only
#     between commands, so no wait in a check runs longer than about half a second at a time.
#
# Signals go only to the child this script launched ($PID, checked to be alive and the script's own child), to its own
# tripwire helper, and to a second launch it started ($AGAIN_PID, its own child too) that outlives its wait or trips
# the tripwire. The one SIGKILL is the hung-child fallback (and the tripwire's, on an escape or a blind look): the child
# pid alone; and that second launch's. Nothing here lists or reads the account's home, or stats anything in it but this
# repo's target/ (the binaries' hard links): the tripwire asks lsof which files the child, or a second launch, has
# open, and resolves the home folder's own path. The orphan gate reads the process list (pid, parent, executable path)
# and matches this worktree's binaries, both apps', by their paths; it signals nothing.
#
# SMOKE_APP picks the app under test: slint (the default), the Slint app (cargo package notrino, target/debug/notrino)
# and its checks; or gpui, the GPUI port (notrino-gpui, target/debug/notrino-gpui) and its own (launch, shell,
# japanese, second-launch), then the Slint app's new-note, draft and relaunch. Anything else is not run. A named check
# that only the other app has is refused before anything runs. The other app's binary is second-launch's second
# hand-off.
#
# Test seams, honored only as named: NOTRINO_SMOKE_BIN (the app; a script bypasses arming, anything else must be this
# worktree's binary of the app under test), NOTRINO_SMOKE_DRIVER, NOTRINO_SMOKE_NO_BUILD=1, NOTRINO_SMOKE_REAL_HOME
# (one more tree the tripwire guards), NOTRINO_SMOKE_LOCK_DIR, NOTRINO_SMOKE_EXTRA_CHECKS (a file of check functions to
# source), NOTRINO_SMOKE_LSOF (the tripwire's lsof), NOTRINO_SMOKE_OTHER_BIN (the other app, a fake as well; a fake
# app's other is itself without it). NOTRINO_SMOKE_DRIVER, NOTRINO_SMOKE_EXTRA_CHECKS, NOTRINO_SMOKE_LSOF and
# NOTRINO_SMOKE_OTHER_BIN are refused unless the app is a fake.
#
# scripts/smoke/allow-paths: open paths under a guarded tree the tripwire lets through, one absolute path per line (the
# path or anything under it; blank lines and lines starting with # are skipped). Only a read is ever let through: an
# open for writing escapes whatever the list says. A new entry needs the owner's OK.

SMOKE_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
SMOKE_ROOT="$(cd "$SMOKE_DIR/../.." && pwd -P)"
SMOKE_SHELL=$$

# The checks, in run order. With none named, those that checks.sh defines run; screenshot only with --with-screenshot.
SMOKE_ALL_CHECKS="new-note append draft delete-undo delete-commit two-window relaunch second-launch"
# The GPUI app's checks (SMOKE_APP=gpui), in run order: its own, then the compose checks it shares with the Slint app.
# append, delete-undo, delete-commit, two-window and screenshot open a note or Browse, which it doesn't have yet.
SMOKE_GPUI_CHECKS="launch shell japanese second-launch new-note draft relaunch"

T_READY=15        # s: the launch's ready
T_WAIT_MS=5000    # any other wait
T_QUIT_MS=10000   # quit, then the hung-child fallback
T_AFTER_CMDQ=10   # s: after the fallback's ⌘Q, before the kill
T_AGAIN=10        # s: a second launch's exit (second-launch), then the kill
POST_SLACK_MS=300 # input this soon after our last post counts as the post's own
IDLE_MIN=180      # s: the idle rule
STEP_MS=500       # a long wait's step: the input watch and the tripwire between steps, and a signal's trap
LSOF=/usr/sbin/lsof

OPT_NOW=0 OPT_KEEP=0 OPT_SHOT=0
CHECKS="" SUMMARY="" ANY_FAIL=0 ANY_NOTRUN=0 STOPPED="" DONE_CHECKS=0 EV=""
LOCK="" LOCK_HELD=0 RUN_DIR="" BIN="" BIN_REAL="" FAKE=0 DRV="" GUARDED="" RUN_T0_MS=""
APP_NAME="" APP_PKG="" APP_BIN="" APP_LINK="" APP_CHECKS="" APP_HAS="" APP_WHY="" APP_OTHER_BIN="" APP_OTHER_LINK=""
OTHER_BIN=""
S="" PID="" AGAIN_PID="" OWN_SOURCE="" TRACE="" TRIP_PID="" DRIVER=smoke_drv DEFERRED="" CLEANED=0 CLEANUP_TRIP="" CUR_CHECK="" CUR_T0=0 VERIFIED=0

# The summary goes to fd 9 and messages to fd 8, the script's own stdout and stderr, saved at the start: a trap can run
# while a command's output is redirected. The child gets neither.
say() { echo "smoke: $*" >&8; }
indent() { sed 's/^/    /' >&8; }
is_uint() { case "${1:-}" in '' | *[!0-9]*) return 1 ;; esac; }
# Text on one line: a summary line never spans several.
one_line() { printf '%s' "$1" | tr '\n\t' '  ' | sed 's/  */ /g; s/ $//'; }
add_line() { SUMMARY="$SUMMARY$(one_line "$1")
"; }
usage() {
  cat <<'EOF'
usage: [SMOKE_APP=slint|gpui] scripts/smoke.sh [--now] [--keep] [--with-screenshot] [check…]
  Runs the dev build in a throwaway sandbox and drives it by pid. Exit 0 pass (flaky included), 1 fail, 2 not run.
  SMOKE_APP          the app under test: slint (the default) or gpui (the GPUI port)
  --now              skip the idle wait (only with the owner's go, hands off)
  --keep             keep the sandbox after a pass
  --with-screenshot  add the screenshot check (it captures the screen into the sandbox, always deleted)
EOF
}

# --- the app ---

# The app under test, from SMOKE_APP: its cargo package, its binary in this worktree, the prefix of the binary's cargo
# hard link in target/debug/deps, the checks run when none is named, the checks it has, and the other app's binary in
# this worktree and its hard link's prefix. Anything else: APP_WHY.
pick_app() {
  local other
  APP_NAME="${SMOKE_APP:-slint}"
  case "$APP_NAME" in
    slint)
      APP_PKG=notrino APP_LINK=notrino- other=notrino-gpui APP_OTHER_LINK=notrino_gpui-
      APP_CHECKS="$SMOKE_ALL_CHECKS" APP_HAS="$SMOKE_ALL_CHECKS screenshot"
      ;;
    gpui)
      APP_PKG=notrino-gpui APP_LINK=notrino_gpui- other=notrino APP_OTHER_LINK=notrino-
      APP_CHECKS="$SMOKE_GPUI_CHECKS" APP_HAS="$SMOKE_GPUI_CHECKS"
      ;;
    *) APP_WHY="unknown SMOKE_APP=$APP_NAME (slint or gpui)"; return 1 ;;
  esac
  APP_BIN="$SMOKE_ROOT/target/debug/$APP_PKG"
  APP_OTHER_BIN="$SMOKE_ROOT/target/debug/$other"
}
# Whether $1 is one of the apps' own checks that the app under test doesn't have (a fake app's extra checks are
# load_checks' to find).
app_lacks() {
  case " $SMOKE_ALL_CHECKS screenshot $SMOKE_GPUI_CHECKS " in *" $1 "*) ;; *) return 1 ;; esac
  case " $APP_HAS " in *" $1 "*) return 1 ;; esac
}
# Whether the app under test has every named check that is one of the apps' own. On a refusal, APP_WHY names the
# checks it lacks.
app_has_checks() {
  local c lacks="" n=0
  for c in $CHECKS; do
    app_lacks "$c" || continue
    lacks="$lacks, $c"
    n=$((n + 1))
  done
  [ $n -eq 0 ] && return 0
  if [ $n -eq 1 ]; then APP_WHY="the $APP_NAME app has no check"; else APP_WHY="the $APP_NAME app has no checks"; fi
  APP_WHY="$APP_WHY ${lacks#, }"
  return 1
}

# --- paths ---

# A file's canonical path: symlinks resolved, then its folder's physical path.
real_path() {
  local p="$1" t n=0
  while [ -L "$p" ] && [ $n -lt 40 ]; do
    t="$(readlink "$p")" || return 1
    case "$t" in /*) p="$t" ;; *) p="$(dirname "$p")/$t" ;; esac
    n=$((n + 1))
  done
  t="$(cd "$(dirname "$p")" 2>/dev/null && pwd -P)" || return 1
  echo "$t/$(basename "$p")"
}
# Whether path $1 is root $2 or under it.
is_under() {
  [ "$2" = / ] && return 0
  [ "$1" = "$2" ] && return 0
  case "$1" in "$2"/*) return 0 ;; esac
  return 1
}
# The trees the tripwire guards, one per line: the account's home (from the directory service, not $HOME) and
# NOTRINO_SMOKE_REAL_HOME, each as given, physical, and through the Data volume's firmlink.
guarded_roots() {
  local h r p
  h="$(/usr/bin/dscl . -read "/Users/$(id -un)" NFSHomeDirectory 2>/dev/null |
    sed -n 's/^NFSHomeDirectory: *//p' | head -n 1)"
  case "$h" in /*) ;; *) return 1 ;; esac
  GUARDED=""
  for r in "$h" ${NOTRINO_SMOKE_REAL_HOME:+"$NOTRINO_SMOKE_REAL_HOME"}; do
    case "$r" in /*) ;; *) return 1 ;; esac
    r="${r%/}"
    [ -n "$r" ] || r=/
    p="$(cd "$r" 2>/dev/null && pwd -P)" || p="$r"
    GUARDED="$GUARDED$r
$p
/System/Volumes/Data$r
/System/Volumes/Data$p
"
  done
}
under_guarded() {
  local g
  while IFS= read -r g; do
    [ -n "$g" ] && is_under "$1" "$g" && return 0
  done <<EOF
$GUARDED
EOF
  return 1
}
allowed() {
  local a
  [ -f "$SMOKE_DIR/allow-paths" ] || return 1
  while IFS= read -r a; do
    case "$a" in '' | '#'*) continue ;; /*) is_under "$1" "${a%/}" && return 0 ;; esac
  done <"$SMOKE_DIR/allow-paths"
  return 1
}
# Whether path $1 is the binary ($2, canonical; the app's, BIN_REAL, by default): its path, or (cargo hard-links
# target/debug/notrino and target/debug/deps/notrino-*) a file of this repo's target/ with the binary's device and
# inode. Only paths in target/ are ever stat'ed.
is_bin() {
  local want="${2:-$BIN_REAL}"
  [ "$1" = "$want" ] || { [ "$want" = "$BIN_REAL" ] && [ "$1" = "$BIN" ]; } && return 0
  case "$1" in "$SMOKE_ROOT"/target/*) ;; *) return 1 ;; esac
  [ "$(stat -f %d:%i "$1" 2>/dev/null)" = "$(stat -f %d:%i "$want" 2>/dev/null)" ]
}
# Whether an open path escapes: under a guarded tree, and not the binary itself ($3, as is_bin's $2) or an allow-listed
# path read-only. $2 is lsof's access mode (r, w, u, or blank for a mapped file or the cwd).
escapes() {
  under_guarded "$1" || return 1
  case "$2" in *w* | *u*) return 0 ;; esac
  is_bin "$1" "${3:-}" && return 1
  allowed "$1" && return 1
  return 0
}
# One look at pid $1's open files (lsof looks at that pid alone), a process of binary $2 (as is_bin's; the app's by
# default): 0 with the first open path that escapes printed; 1 when none does; 2 when the look is blind. A look must
# show an entry the app is sure to have, its cwd the sandbox $S or its binary: an lsof that fails or prints nothing must
# not read as clean.
lsof_look() {
  local out line fd="" acc="" name seen=0 bin="${2:-}"
  out="$("$LSOF" -w -n -P -p "$1" -Fan 2>/dev/null 8>&- 9>&-)"
  while IFS= read -r line; do
    case "$line" in
      f*) fd="${line#f}" acc="" ;;
      a*) acc="${line#a}" ;;
      n/*)
        name="${line#n}"
        if escapes "$name" "$acc" "$bin"; then
          printf '%s\n' "$name"
          return 0
        fi
        if [ $seen = 0 ]; then
          if [ "$fd" = cwd ] && [ -n "$S" ] && [ "$name" = "$S" ]; then
            seen=1
          elif [ "$fd" = txt ] && is_bin "$name" "$bin"; then
            seen=1
          fi
        fi
        ;;
    esac
  done <<EOF
$out
EOF
  [ $seen = 1 ] && return 1
  return 2
}
# lsof_look, once more after a moment when blind; a child that has exited by then had nothing left to see.
lsof_hit() {
  local rc
  lsof_look "$1"
  rc=$?
  [ $rc -eq 2 ] || return $rc
  child_alive || return 1
  sleep 0.2
  lsof_look "$1"
  rc=$?
  [ $rc -eq 2 ] && ! child_alive && return 1
  return $rc
}

# --- the child ---

child_alive() {
  [ -n "$PID" ] && kill -0 "$PID" 2>/dev/null || return 1
  case "$(ps -o stat= -p "$PID" 2>/dev/null)" in Z*) return 1 ;; esac
  return 0
}
# Whether $PID is alive, not a zombie, and still this script's own child.
own_child() {
  child_alive || return 1
  [ "$(ps -o ppid= -p "$PID" 2>/dev/null | tr -d ' ')" = "$SMOKE_SHELL" ]
}
# Signal $1 to the child pid alone, only while it is this script's own live child.
signal_child() {
  own_child || return 1
  kill "-$1" "$PID" 2>/dev/null
}
kill_child() { signal_child KILL; }
# Quit the child: terminate() through the driver. When the driver says 6 (no application for the pid, or it outlived
# the wait), show the panel and send ⌘Q, then wait; never when $1 is "gentle" or Graham has touched something (nothing
# goes on screen then). Otherwise the quit's grace runs out (the driver may have returned at once). Then the hung-child
# fallback. The tripwire keeps watching all the while. Sets QUIT_KILLED.
quit_child() {
  local rc i mark t0
  QUIT_KILLED=0
  [ -n "$PID" ] || return 0
  if own_child; then
    t0=$SECONDS
    "$DRV" quit "$PID" "$T_QUIT_MS" >/dev/null 2>&1
    rc=$?
    if [ $rc -eq 6 ] && [ "${1:-}" != gentle ] && own_child && input_watch; then
      say "the app didn't quit (driver exit $rc): showing the panel and sending cmd+q"
      mark="$(trace_mark)"
      signal_child USR2
      "$DRV" wait-trace "$TRACE" shown 2000 "$mark" >/dev/null 2>&1
      own_child && SMOKE_POST_STAMP="$RUN_DIR/last-post" "$DRV" key "$PID" cmd+q >/dev/null 2>&1
      i=0
      while child_alive && [ $i -lt $((T_AFTER_CMDQ * 10)) ]; do sleep 0.1; i=$((i + 1)); done
    else
      while child_alive && [ $((SECONDS - t0)) -lt $((T_QUIT_MS / 1000)) ]; do sleep 0.1; done
    fi
    if child_alive; then
      say "the app (pid $PID) won't quit: killing that pid alone"
      kill_child && QUIT_KILLED=1
      i=0
      while child_alive && [ $i -lt 50 ]; do sleep 0.1; i=$((i + 1)); done
    fi
  fi
  child_alive || wait "$PID" 2>/dev/null
}
# Whether the tripwire runs: its helper alive, not a zombie, and this script's own child.
tripwire_on() {
  [ -n "$TRIP_PID" ] && kill -0 "$TRIP_PID" 2>/dev/null || return 1
  case "$(ps -o stat= -p "$TRIP_PID" 2>/dev/null)" in Z*) return 1 ;; esac
  [ "$(ps -o ppid= -p "$TRIP_PID" 2>/dev/null | tr -d ' ')" = "$SMOKE_SHELL" ]
}
stop_tripwire() {
  [ -n "$TRIP_PID" ] || return 0
  if kill -0 "$TRIP_PID" 2>/dev/null && [ "$(ps -o ppid= -p "$TRIP_PID" 2>/dev/null | tr -d ' ')" = "$SMOKE_SHELL" ]; then
    kill "$TRIP_PID" 2>/dev/null
  fi
  wait "$TRIP_PID" 2>/dev/null
  TRIP_PID=""
}
# The tripwire's verdict, as one line in its file: lsof_hit's $1 (0 an escape, the path $2; 2 a blind look).
trip_write() {
  if [ "$1" = 0 ]; then
    printf 'tripwire: the app opened %s\n' "$2"
  else
    echo "the tripwire can't see the app's files (lsof shows neither its folder $S nor its binary)"
  fi >"$RUN_DIR/tripwire"
}
# Every second until the child exits: an escape or a blind look writes the verdict, kills the child pid alone, and
# ends the watch.
start_tripwire() {
  (
    trap - EXIT
    while child_alive; do
      hit="$(lsof_hit "$PID")"
      rc=$?
      if [ $rc -ne 1 ]; then
        trip_write $rc "$hit"
        kill_child
        exit 0
      fi
      sleep 1
    done
  ) &
  TRIP_PID=$!
}
tripped() {
  [ -s "$RUN_DIR/tripwire" ] && { cat "$RUN_DIR/tripwire"; return 0; }
  return 1
}
# A synchronous sample, before the first input and after the check.
sample_tripwire() {
  local hit rc
  child_alive || return 0
  hit="$(lsof_hit "$PID")"
  rc=$?
  [ $rc -eq 1 ] && return 0
  trip_write $rc "$hit"
  kill_child
  return 1
}

# --- the input watch ---

# Our own posted keys reset the idle counters just as Graham's input does (postToPid resets both the CG counter and
# HIDIdleTime), so neither counter alone can tell them apart. The driver's type, key and press stamp the moment just
# after their last posted event into $RUN_DIR/last-post (SMOKE_POST_STAMP), and last-input-ms gives the time of the
# last input of any kind, on the same clock as the run's start (now-ms). Graham touched something when the last input
# came after the run started, and either before any post of ours or more than POST_SLACK_MS after our last one.
# Unreadable readings count as touched.
# The blind spot: for a step that posts (type, key, press), input from the watch's read of last-input-ms before the
# step, through the driver's start, its work (for press, the walk of the AX tree to find the element) and its posting,
# until POST_SLACK_MS after the stamp it writes once it has posted, is taken for ours and not seen: our post resets the
# counter past it, or it falls within the slack.
input_watch() {
  local li lp
  [ -e "$RUN_DIR/touched" ] && return 1
  li="$("$DRV" last-input-ms 2>/dev/null)"
  if ! is_uint "$li" || ! is_uint "$RUN_T0_MS"; then
    echo "input watch: unreadable (last input '${li}', run start '${RUN_T0_MS}')" >"$RUN_DIR/touched"
    return 1
  fi
  [ "$li" -gt "$RUN_T0_MS" ] || return 0
  if [ ! -e "$RUN_DIR/last-post" ]; then
    echo "input during the run: the last input at ${li} ms came after the run started at ${RUN_T0_MS} ms, before any" \
      "post of ours" >"$RUN_DIR/touched"
    return 1
  fi
  lp="$(tr -d ' \t\n' <"$RUN_DIR/last-post" 2>/dev/null)"
  if ! is_uint "$lp"; then
    echo "input watch: unreadable (our last post '${lp}')" >"$RUN_DIR/touched"
    return 1
  fi
  [ "$li" -gt $((lp + POST_SLACK_MS)) ] || return 0
  echo "input during the run: the last input at ${li} ms came more than ${POST_SLACK_MS} ms after our last post at" \
    "${lp} ms (run start ${RUN_T0_MS} ms)" >"$RUN_DIR/touched"
  return 1
}

# What the checks call as "$DRIVER": pid commands only for the sandbox app, and before each step, the tripwire's
# verdict and the input watch. A wait-trace goes in steps (wait_trace_steps); its line is printed and kept in EV, so a
# check can call it outside $(…): bash holds a trap until a command substitution ends.
smoke_drv() {
  case "${1:-}" in
    type | key | press | value | editor | labels | quit | pid-path)
      [ "${2:-}" = "$PID" ] && own_child ||
        { say "refusing $1 for pid ${2:-none}: not the sandbox app's live pid ($PID)"; return 97; } ;;
    wait-trace | idle | last-input-ms | now-ms | session-ok | others-panel | frontmost | check-access | input-source) ;;
    *) say "unknown driver step ${1:-}"; return 64 ;;
  esac
  [ -s "$RUN_DIR/tripwire" ] && return 98
  input_watch || return 99
  case "$1" in
    type | key | press) SMOKE_POST_STAMP="$RUN_DIR/last-post" "$DRV" "$@" ;;
    wait-trace) shift; wait_trace_steps "$@" ;;
    *) "$DRV" "$@" ;;
  esac
}
# The driver's wait-trace <file> <ev> <timeout-ms> [from-line], STEP_MS at a time, with the tripwire's verdict and the
# input watch between steps: input, a hit or a signal stops a long wait within about half a second. 5 on the timeout,
# 98 the tripwire, 99 input; the event's line is printed and kept in EV.
wait_trace_steps() {
  local f="${1:-}" ev="${2:-}" left="${3:-}" from="${4:-1}" step out rc
  EV=""
  is_uint "$left" || { "$DRV" wait-trace "$@"; return; }
  while :; do
    step=$STEP_MS
    [ "$left" -lt "$step" ] && step=$left
    out="$("$DRV" wait-trace "$f" "$ev" "$step" "$from")"
    rc=$?
    if [ $rc -ne 5 ]; then
      [ $rc -eq 0 ] && EV="$out" && printf '%s\n' "$out"
      return $rc
    fi
    left=$((left - step))
    [ "$left" -gt 0 ] || return 5
    [ -s "$RUN_DIR/tripwire" ] && return 98
    input_watch || return 99
  done
}
# A fixed wait in a check: $1 whole seconds, in steps of half a second with the tripwire's verdict and the input watch
# between them, as wait_trace_steps. 98 the tripwire, 99 input.
smoke_sleep() {
  local n=$(($1 * 1000 / STEP_MS)) step
  step="$(printf '%d.%03d' $((STEP_MS / 1000)) $((STEP_MS % 1000)))"
  while [ "$n" -gt 0 ]; do
    [ -s "$RUN_DIR/tripwire" ] && return 98
    input_watch || return 99
    sleep "$step"
    n=$((n - 1))
  done
  [ -s "$RUN_DIR/tripwire" ] && return 98
  input_watch || return 99
}
# Switches the session's keyboard to $1 for a check. The one in use before the run's first switch is Graham's own
# (OWN_SOURCE, kept until it is back); smoke_own_source puts it back after every try and in the trap, and says so when it
# can't: macOS can take a switch and not carry it out, on a busy machine.
smoke_input_source() {
  [ -n "$OWN_SOURCE" ] || OWN_SOURCE="$("$DRV" input-source)"
  [ -n "$OWN_SOURCE" ] || { echo "can't tell which keyboard is in use"; return 1; }
  "$DRIVER" input-source "$1" || { echo "can't switch to the keyboard $1"; return 1; }
}
smoke_own_source() {
  local i=0
  [ -n "$OWN_SOURCE" ] || return 0
  while [ $i -lt 10 ]; do
    "$DRV" input-source "$OWN_SOURCE" 2>/dev/null
    sleep 0.2
    # Put back: forgotten, so a later switch of Graham's own stands.
    [ "$("$DRV" input-source)" = "$OWN_SOURCE" ] && { OWN_SOURCE=""; return 0; }
    i=$((i + 1))
  done
  say "THE KEYBOARD IS STILL $("$DRV" input-source): switch it back to $OWN_SOURCE"
  return 1
}
# Shows the panel: SIGUSR2 to the sandbox app (its show signal, wired only in sandbox mode).
smoke_show() {
  [ -s "$RUN_DIR/tripwire" ] && return 98
  input_watch || return 99
  signal_child USR2
}
# The trace line a wait should start from: the one after the last.
trace_mark() {
  local n
  n="$(wc -l <"$TRACE" 2>/dev/null | tr -d ' ')"
  echo $((${n:-0} + 1))
}
# The notes under $S/notes, not from the seed, that hold the text $1 (paths from the root, one per line).
new_notes_with() {
  local f rel
  (cd "$S/notes" && find . -name '.?*' -prune -o -type f -name '*.md' -print) | while IFS= read -r f; do
    rel="${f#./}"
    [ -e "$SMOKE_DIR/seed/$rel" ] && continue
    grep -qF -- "$1" "$S/notes/$rel" && echo "$rel"
  done
}

# --- the lock, arming, the build, the gates ---

pid_alive() { is_uint "$1" && ps -p "$1" -o pid= >/dev/null 2>&1; }
take_lock() {
  local holder stale n
  LOCK="${TMPDIR:-/tmp/}"
  LOCK="${NOTRINO_SMOKE_LOCK_DIR:-${LOCK%/}/notrino-smoke.lock}"
  for n in 1 2 3; do
    if mkdir "$LOCK" 2>/dev/null; then
      echo "$SMOKE_SHELL" >"$LOCK/pid"
      LOCK_HELD=1
      return 0
    fi
    holder="$(cat "$LOCK/pid" 2>/dev/null)"
    [ -n "$holder" ] || { sleep 1; holder="$(cat "$LOCK/pid" 2>/dev/null)"; }
    if pid_alive "$holder"; then
      LOCK_WHY="another smoke run (pid $holder) holds the run lock $LOCK"
      return 1
    fi
    # A dead holder: move the lock aside, make sure it is still that one, and take a new one.
    stale="$LOCK.stale.$SMOKE_SHELL"
    mv "$LOCK" "$stale" 2>/dev/null || continue
    if [ "$(cat "$stale/pid" 2>/dev/null)" != "$holder" ]; then
      mv "$stale" "$LOCK" 2>/dev/null
      LOCK_WHY="the run lock $LOCK changed hands"
      return 1
    fi
    say "taking the run lock from pid ${holder:-unknown}, which is gone"
    rm -f "$stale/pid"
    rmdir "$stale" 2>/dev/null
  done
  LOCK_WHY="couldn't take the run lock $LOCK"
  return 1
}
release_lock() {
  [ "$LOCK_HELD" = 1 ] || return 0
  if [ "$(cat "$LOCK/pid" 2>/dev/null)" = "$SMOKE_SHELL" ]; then
    rm -f "$LOCK/pid"
    rmdir "$LOCK" 2>/dev/null
  fi
  LOCK_HELD=0
}
# A fake: a script (it starts with #!), not named like the app and not in this repo's target/.
is_fake() {
  local real
  real="$(real_path "$1")" || return 1
  case "$real" in "$SMOKE_ROOT"/target/*) return 1 ;; esac
  case "$(basename "$real")" in notrino | notrino-*) return 1 ;; esac
  [ "$(head -c 2 "$real" 2>/dev/null)" = "#!" ]
}
# This worktree's binary of the app under test (target/debug/notrino or notrino-gpui), or its cargo hard link in
# target/debug/deps (same device and inode).
is_worktree_bin() {
  local want="$APP_BIN" real
  real="$(real_path "$1")" || return 1
  [ "$real" = "$want" ] && return 0
  case "$real" in "$SMOKE_ROOT"/target/debug/deps/"$APP_LINK"*) ;; *) return 1 ;; esac
  [ -f "$want" ] && [ "$(stat -f %d:%i "$real" 2>/dev/null)" = "$(stat -f %d:%i "$want" 2>/dev/null)" ]
}
# The real binary runs only once scripts/smoke/armed is committed (after the owner's watched run), and
# only this worktree's. A fake (FAKE=1) bypasses arming. On a refusal, ARM_WHY is the line to print.
arming() {
  FAKE=0
  if [ -n "${NOTRINO_SMOKE_BIN:-}" ]; then
    BIN="$NOTRINO_SMOKE_BIN"
    if is_fake "$BIN"; then
      FAKE=1
      return 0
    fi
  else
    BIN="$APP_BIN"
  fi
  [ -f "$SMOKE_DIR/armed" ] || { ARM_WHY="smoke: not armed (waits for the first watched run)"; return 1; }
  if [ -n "${NOTRINO_SMOKE_BIN:-}" ] && ! is_worktree_bin "$BIN"; then
    ARM_WHY="smoke: refusing NOTRINO_SMOKE_BIN=$BIN: the real app is only $APP_BIN"
    return 1
  fi
}
# The driver, extra-checks and lsof seams are for a fake app only.
seams() {
  if [ "$FAKE" = 1 ]; then
    LSOF="${NOTRINO_SMOKE_LSOF:-$LSOF}"
    if [ -n "${NOTRINO_SMOKE_OTHER_BIN:-}" ] && ! is_fake "$NOTRINO_SMOKE_OTHER_BIN"; then
      SEAM_WHY="refusing NOTRINO_SMOKE_OTHER_BIN=$NOTRINO_SMOKE_OTHER_BIN: the other app of a fake is a fake too"
      return 1
    fi
    return 0
  fi
  [ -z "${NOTRINO_SMOKE_LSOF:-}" ] ||
    { SEAM_WHY="refusing NOTRINO_SMOKE_LSOF: the tripwire of a real run uses $LSOF"; return 1; }
  [ -z "${NOTRINO_SMOKE_EXTRA_CHECKS:-}" ] ||
    { SEAM_WHY="refusing NOTRINO_SMOKE_EXTRA_CHECKS: extra checks run only against a fake app"; return 1; }
  [ -z "${NOTRINO_SMOKE_OTHER_BIN:-}" ] ||
    { SEAM_WHY="refusing NOTRINO_SMOKE_OTHER_BIN: the other app is only $APP_OTHER_BIN"; return 1; }
  [ -z "${NOTRINO_SMOKE_DRIVER:-}" ] ||
    { SEAM_WHY="refusing NOTRINO_SMOKE_DRIVER: the real app is driven only by target/smoke/driver"; return 1; }
}
# Both apps' packages: second-launch starts the other app's binary too.
build() {
  if [ "${NOTRINO_SMOKE_NO_BUILD:-}" != 1 ]; then
    say "building: cargo build -p notrino -p notrino-gpui"
    (cd "$SMOKE_ROOT" && cargo build -p notrino -p notrino-gpui) >&2 ||
      { BUILD_WHY="cargo build -p notrino -p notrino-gpui failed"; return 1; }
  fi
  if [ "$FAKE" = 1 ] && [ -n "${NOTRINO_SMOKE_DRIVER:-}" ]; then
    DRV="$NOTRINO_SMOKE_DRIVER"
  else
    DRV="$(bash "$SMOKE_DIR/build-tools.sh" | tail -n 1)" || { BUILD_WHY="scripts/smoke/build-tools.sh failed"; return 1; }
  fi
  [ -x "$DRV" ] || { BUILD_WHY="no driver at $DRV"; return 1; }
  [ -f "$BIN" ] && [ -x "$BIN" ] || { BUILD_WHY="no app at $BIN"; return 1; }
  BIN_REAL="$(real_path "$BIN")" || { BUILD_WHY="can't resolve $BIN"; return 1; }
  # The other app's binary (second-launch): this worktree's; a fake's is the seam's fake, or itself. Canonical, as
  # BIN_REAL: the tripwire knows a second launch's binary by its path.
  if [ "$FAKE" = 1 ]; then
    OTHER_BIN="${NOTRINO_SMOKE_OTHER_BIN:-$BIN_REAL}"
  else
    OTHER_BIN="$APP_OTHER_BIN"
  fi
  OTHER_BIN="$(real_path "$OTHER_BIN")" || { BUILD_WHY="can't resolve the other app's binary"; return 1; }
  [ -x "$LSOF" ] || { BUILD_WHY="no $LSOF for the tripwire"; return 1; }
  guarded_roots || { BUILD_WHY="can't tell the account's home (dscl) or NOTRINO_SMOKE_REAL_HOME"; return 1; }
}
# Before every launch: the session and the screen, and none of Graham's Nōtrino windows (only exit 1 is clear).
screen_gates() {
  local out rc
  out="$("$DRV" session-ok 2>&1)"
  rc=$?
  [ $rc -eq 0 ] ||
    { GATE_WHY="session-ok: $(one_line "${out:-exit $rc}") (screen locked or asleep, or not on the console)"; return 1; }
  "$DRV" others-panel 0 >/dev/null 2>&1
  rc=$?
  case $rc in
    1) return 0 ;;
    0) GATE_WHY="another Nōtrino window is on screen" ;;
    *) GATE_WHY="others-panel could not tell (exit $rc)" ;;
  esac
  return 1
}
# A sandbox app an earlier run left behind (a SIGKILL skips the traps), or a second launch of one: a process running
# this worktree's binary of either app (target/debug/notrino or notrino-gpui: second-launch starts both), or its cargo
# hard link in target/debug/deps, whose parent is gone (it is launchd's, pid 1). It is matched by the executable path
# in the process list, as text first, so nothing outside this repo's target/ is stat'ed; nothing is signaled. Graham's
# installed Nōtrino never runs from this worktree's target/; a run of his own from there is refused too, and
# docs/notes/smoke.md says how to tell a sandbox app (its cwd) before quitting one.
orphan_gate() {
  local list pid ppid path want link
  list="$(ps -axo pid=,ppid=,comm= 2>/dev/null)"
  [ -n "$list" ] ||
    { GATE_WHY="can't list the processes (ps) to look for a sandbox app an earlier run left behind"; return 1; }
  while read -r pid ppid path; do
    [ "$ppid" = 1 ] || continue
    for want in "$APP_BIN" "$APP_OTHER_BIN"; do
      if [ "$want" = "$APP_BIN" ]; then link="$APP_LINK"; else link="$APP_OTHER_LINK"; fi
      case "$path" in "$want" | "$SMOKE_ROOT"/target/debug/deps/"$link"*) ;; *) continue ;; esac
      if [ "$path" = "$want" ] ||
        { [ -f "$want" ] && [ "$(stat -f %d:%i "$path" 2>/dev/null)" = "$(stat -f %d:%i "$want" 2>/dev/null)" ]; }; then
        GATE_WHY="an earlier run's sandbox app is still running: pid $pid ($path), its parent gone; quit it first"
        GATE_WHY="$GATE_WHY (docs/notes/smoke.md, \"A sandbox app left running\")"
        return 1
      fi
    done
  done <<EOF
$list
EOF
}
gates() {
  local out rc idle
  orphan_gate || return 1
  out="$("$DRV" check-access 2>&1)"
  rc=$?
  [ $rc -eq 0 ] || { GATE_WHY="check-access: $(one_line "${out:-exit $rc}")"; return 1; }
  if [ "$OPT_NOW" != 1 ]; then
    idle="$("$DRV" idle 2>/dev/null)"
    is_uint "$idle" || { GATE_WHY="the idle counter is unreadable"; return 1; }
    [ "$idle" -ge $IDLE_MIN ] || { GATE_WHY="idle ${idle}s < ${IDLE_MIN}s (someone is at the computer)"; return 1; }
  fi
  screen_gates
}
# The run's start, from the driver's clock (the one last-input-ms and the post stamps use).
start_watch() {
  RUN_T0_MS="$("$DRV" now-ms 2>/dev/null)"
}

# --- the sandbox and the launch ---

# A sandbox the app's guard will take: strictly in a temp folder, plain characters, apart from every guarded tree.
sandbox_ok() {
  local g
  case "$1" in
    /private/var/folders/?* | /private/tmp/?*) ;;
    *) SB_WHY="not in /private/var/folders or /private/tmp"; return 1 ;;
  esac
  case "$1" in *[\"\\]* | *"
"*) SB_WHY="odd characters in its path"; return 1 ;; esac
  while IFS= read -r g; do
    [ -n "$g" ] || continue
    if is_under "$1" "$g" || is_under "$g" "$1"; then SB_WHY="it meets the guarded tree $g"; return 1; fi
  done <<EOF
$GUARDED
EOF
}
make_sandbox() {
  local t="${TMPDIR:-/tmp/}" made tpl
  made="$(mktemp -d "${t%/}/notrino-smoke.XXXXXX")" || { WHY="mktemp -d failed"; return 1; }
  S="$(cd "$made" && pwd -P)" || { WHY="can't resolve the sandbox $made"; S=""; return 1; }
  if ! sandbox_ok "$S"; then
    WHY="refusing the sandbox $S: $SB_WHY"
    rmdir "$made"
    S=""
    return 1
  fi
  mkdir -p "$S/home/Library/Application Support/Notrino" "$S/tmp" "$S/trash" "$S/notes" ||
    { WHY="can't fill the sandbox"; return 1; }
  cp -R "$SMOKE_DIR/seed/." "$S/notes/" || { WHY="can't seed the notes"; return 1; }
  tpl="$(cat "$SMOKE_DIR/settings.toml.in")" || { WHY="no settings.toml.in"; return 1; }
  printf '%s\n' "${tpl//@NOTES@/$S/notes}" >"$S/home/Library/Application Support/Notrino/settings.toml"
  TRACE="$S/home/Library/Logs/jot-spike/notrino.jsonl"
}
remove_sandbox() {
  [ -n "$S" ] && [ -d "$S" ] && sandbox_ok "$S" && rm -rf "$S"
}
# Becomes binary $1, from the sandbox, with exactly the sandbox's environment: every launch's. Run in a subshell.
sandbox_exec() {
  cd "$S" && exec env -i HOME="$S/home" CFFIXED_USER_HOME="$S/home" TMPDIR="$S/tmp" PATH=/usr/bin:/bin \
    NOTRINO_TRACE=1 NOTRINO_SANDBOX="$S" NOTRINO_TRASH_DIR="$S/trash" "$1"
}
launch() {
  (sandbox_exec "$BIN_REAL") </dev/null >"$S/app-output.log" 2>&1 8>&- 9>&- &
  PID=$!
}
# Signals that land while a child or helper is being started wait until its pid is known.
defer_signals() {
  DEFERRED=""
  trap 'DEFERRED=INT' INT
  trap 'DEFERRED=TERM' TERM
  trap 'DEFERRED=HUP' HUP
}
arm_signals() {
  trap 'smoke_on_signal INT' INT
  trap 'smoke_on_signal TERM' TERM
  trap 'smoke_on_signal HUP' HUP
  if [ -n "$DEFERRED" ]; then smoke_on_signal "$DEFERRED"; fi
}

# Before any input: the guard is on for this sandbox, the trace's ready and the instance lock name the child, the
# pid's executable is the binary, and lsof finds no escape.
wait_ready() {
  local i=0 line pid rc refused
  while [ $i -lt $((T_READY * 10)) ]; do
    if ! child_alive; then
      wait "$PID" 2>/dev/null
      rc=$?
      refused="$(grep -m 1 '^notrino sandbox: refusing: ' "$S/app-output.log" 2>/dev/null)"
      WHY="${refused:-the app exited (code $rc) before ready}"
      return 1
    fi
    line="$(grep -m 1 -F '"ev":"ready"' "$TRACE" 2>/dev/null)"
    if [ -n "$line" ]; then
      pid="$(printf '%s\n' "$line" | sed -n 's/.*"pid":\([0-9][0-9]*\).*/\1/p')"
      [ "$pid" = "$PID" ] && return 0
      WHY="the trace's ready names pid ${pid:-none}, not the child $PID"
      return 1
    fi
    sleep 0.1
    i=$((i + 1))
  done
  WHY="no ready in the trace within ${T_READY}s"
  return 1
}
guard_on() {
  local ev line other ok=0
  ev="$(grep -F '"ev":"sandbox-on"' "$TRACE" 2>/dev/null)"
  line="$(grep '^notrino sandbox: on ' "$S/app-output.log" 2>/dev/null)"
  if [ -n "$ev" ]; then
    other="$(printf '%s\n' "$ev" | grep -vF "\"dir\":\"$S\"" | head -n 1)"
    [ -z "$other" ] || { WHY="sandbox-on names another folder: $(one_line "$other")"; return 1; }
    ok=1
  fi
  if [ -n "$line" ]; then
    other="$(printf '%s\n' "$line" | grep -vxF "notrino sandbox: on $S" | head -n 1)"
    [ -z "$other" ] || { WHY="the guard is on for another folder: $(one_line "$other")"; return 1; }
    ok=1
  fi
  [ $ok = 1 ] || { WHY="no sandbox-on naming $S: the guard isn't on"; return 1; }
}
lock_holds_child() {
  local f="$S/home/Library/Application Support/Notrino/instance.lock" v="" i=0
  while [ $i -lt $((T_WAIT_MS / 100)) ]; do
    v="$(tr -d ' \t\n' <"$f" 2>/dev/null)"
    [ -n "$v" ] && break
    sleep 0.1
    i=$((i + 1))
  done
  [ "$v" = "$PID" ] || { WHY="instance.lock holds ${v:-nothing}, not the child $PID"; return 1; }
}
pid_path_is_bin() {
  local p pr
  p="$("$DRV" pid-path "$PID" 2>/dev/null)"
  pr="$(real_path "$p" 2>/dev/null)" || pr="$p"
  [ -n "$p" ] && is_bin "$pr" || { WHY="pid-path is ${p:-unknown}, not $BIN_REAL"; return 1; }
}
before_input() {
  wait_ready || return 1
  guard_on || return 1
  lock_holds_child || return 1
  pid_path_is_bin || return 1
  sample_tripwire || { WHY="$(tripped)"; return 1; }
}

# Whether no process holds the flock on file $1 (the app's instance lock; a missing file is free).
lock_free() {
  /usr/bin/perl -e 'use Fcntl qw(:flock); open(my $f, "<", $ARGV[0]) or exit 0; exit(flock($f, LOCK_EX | LOCK_NB) ? 0 : 1)' "$1"
}
# For a check: quits the sandbox app through terminate() (the menu's Quit), waits for it to exit and its instance lock
# to be free, then launches it again in the same sandbox with the same env, under a new tripwire, and runs the checks
# before any input on the new pid (until they pass, the teardown quits it gently). The first launch's trace and output
# are kept as notrino.first.jsonl and app-output.first.log. Non-zero with a reason on stdout.
smoke_relaunch() {
  local lockf="$S/home/Library/Application Support/Notrino/instance.lock" i=0 rc
  # The driver waits a second for the exit (6 when it outlives that); the rest of the grace is waited here in short
  # steps, so a signal isn't held up.
  "$DRIVER" quit "$PID" 1000 >/dev/null
  rc=$?
  case $rc in 0 | 6) ;; *) echo "the app didn't quit through terminate() (driver exit $rc)"; return 1 ;; esac
  while child_alive && [ $i -lt $((T_QUIT_MS / 100)) ]; do sleep 0.1; i=$((i + 1)); done
  if child_alive; then
    [ $rc -eq 0 ] && echo "the app (pid $PID) didn't exit after terminate()" ||
      echo "the app didn't quit through terminate() (driver exit $rc)"
    return 1
  fi
  wait "$PID" 2>/dev/null
  stop_tripwire # it ended with the child: an escape during the quit is in its file
  tripped && return 1
  i=0
  until lock_free "$lockf"; do
    i=$((i + 1))
    [ $i -lt $((T_WAIT_MS / 100)) ] || { echo "instance.lock was still held after the app exited"; return 1; }
    sleep 0.1
  done
  mv "$TRACE" "${TRACE%.jsonl}.first.jsonl" && mv "$S/app-output.log" "$S/app-output.first.log" ||
    { echo "couldn't set the first launch's trace and output aside"; return 1; }
  VERIFIED=0
  defer_signals
  launch
  start_tripwire
  arm_signals
  say "$CUR_CHECK: relaunched pid $PID in $S"
  before_input || { echo "after the relaunch: $WHY"; return 1; }
  VERIFIED=1
}

# Whether the second launch $AGAIN_PID runs: alive, not a zombie.
again_alive() {
  [ -n "$AGAIN_PID" ] && kill -0 "$AGAIN_PID" 2>/dev/null || return 1
  case "$(ps -o stat= -p "$AGAIN_PID" 2>/dev/null)" in Z*) return 1 ;; esac
  return 0
}
# Kills the second launch $AGAIN_PID, that pid alone, while it runs and is still this script's own child; then reaps it.
kill_again() {
  if again_alive && [ "$(ps -o ppid= -p "$AGAIN_PID" 2>/dev/null | tr -d ' ')" = "$SMOKE_SHELL" ]; then
    kill -KILL "$AGAIN_PID" 2>/dev/null
  fi
  wait "$AGAIN_PID" 2>/dev/null
  AGAIN_PID=""
}
# One look at the second launch $AGAIN_PID of binary $1, as lsof_hit looks at the app: 0 with the path that escapes
# printed, 1 none (or it has exited), 2 blind while it runs.
again_look() {
  local rc
  lsof_look "$AGAIN_PID" "$1"
  rc=$?
  [ $rc -eq 2 ] || return $rc
  again_alive || return 1
  sleep 0.2
  lsof_look "$AGAIN_PID" "$1"
  rc=$?
  [ $rc -eq 2 ] && ! again_alive && return 1
  return $rc
}
# For a check, while the sandbox app runs: starts binary $1 again in the sandbox with the same environment (a second
# launch, which hands off to the running app and exits), its output appended to app-output.second.log, and waits up to
# T_AGAIN s for it to exit, in short steps (the trap, the tripwire's verdict and the input watch after each). It runs
# inside the tripwire: only while the tripwire watches the app (else none is started, and that is the tripwire's
# verdict), and each step looks at its open files as the tripwire looks at the app's (again_look); an escape or a blind
# look is the tripwire's verdict, and kills it, that pid alone. 0 when it exited 0; otherwise non-zero with a reason on
# stdout, and one that outlives the wait is killed (that pid alone). It gets no input and no other signal.
smoke_launch_again() {
  local rc hit end
  child_alive || { echo "the app (pid $PID) isn't running: no second launch of $1"; return 1; }
  [ -s "$RUN_DIR/tripwire" ] && { echo "the tripwire tripped before the second launch of $1"; return 98; }
  if ! tripwire_on; then
    echo "no tripwire watches the app: the second launch of $1 wasn't started" >"$RUN_DIR/tripwire"
    cat "$RUN_DIR/tripwire"
    return 98
  fi
  input_watch || { echo "input before the second launch of $1"; return 99; }
  defer_signals
  (sandbox_exec "$1") </dev/null >>"$S/app-output.second.log" 2>&1 8>&- 9>&- &
  AGAIN_PID=$!
  arm_signals
  # In whole seconds, at least T_AGAIN of them: the looks make a step longer than its sleep.
  end=$((SECONDS + T_AGAIN + 1))
  while again_alive && [ $SECONDS -lt $end ]; do
    sleep 0.1
    hit="$(again_look "$1")"
    rc=$?
    if [ $rc -ne 1 ]; then
      if [ $rc -eq 0 ]; then
        printf 'tripwire: the second launch of %s opened %s\n' "$1" "$hit"
      else
        echo "the tripwire can't see the files of the second launch of $1 (lsof shows neither its folder $S nor its binary)"
      fi >"$RUN_DIR/tripwire"
      kill_again
      cat "$RUN_DIR/tripwire"
      return 98
    fi
    # Each step, after its look: no wait between two input watches is longer than a step.
    [ -s "$RUN_DIR/tripwire" ] && { kill_again; echo "the tripwire tripped during the second launch of $1"; return 98; }
    input_watch || { kill_again; echo "input during the second launch of $1"; return 99; }
  done
  if again_alive; then
    kill_again
    echo "the second launch of $1 was still running after ${T_AGAIN} s: killed"
    return 1
  fi
  wait "$AGAIN_PID" 2>/dev/null
  rc=$?
  AGAIN_PID=""
  [ $rc -eq 0 ] || { echo "the second launch of $1 exited $rc"; return 1; }
}

# --- a check ---

# After a failure: the sandbox's path, the trace, log and output tails, and the panel's AX tree ($1, taken before quit).
report_fail() {
  say "$CUR_CHECK failed: $ATT_WHY"
  if [ -d "$S" ]; then
    if [ "$CUR_CHECK" = screenshot ]; then say "the sandbox $S holds a screen capture: it is deleted"; else say "kept the sandbox $S"; fi
    echo "trace tail:" | indent
    tail -n 20 "$TRACE" 2>/dev/null | indent
    echo "log tail:" | indent
    tail -n 20 "$S/home/Library/Logs/Notrino/notrino.log" 2>/dev/null | indent
    echo "app output tail:" | indent
    tail -n 20 "$S/app-output.log" 2>/dev/null | indent
    if [ -s "$S/app-output.second.log" ]; then
      echo "second launches' output tail:" | indent
      tail -n 20 "$S/app-output.second.log" | indent
    fi
  fi
  if [ -s "$1" ]; then
    echo "labels:" | indent
    head -n 200 "$1" | indent
  fi
}
# One try of check $1 in a fresh sandbox. Sets ATT (pass, fail or notrun), ATT_WHY, and ATT_RETRY (0 when a retry
# can't help: an escape, a child that had to be killed); an escape or input from Graham also sets STOPPED.
attempt() {
  local fn rc labels="$RUN_DIR/labels"
  fn="check_$(echo "$1" | tr '-' '_')"
  ATT="" ATT_WHY="" ATT_RETRY=1 S="" PID="" TRACE="" TRIP_PID=""
  rm -f "$RUN_DIR/tripwire" "$RUN_DIR/why" "$labels"
  if ! input_watch; then
    ATT=notrun ATT_WHY="$(cat "$RUN_DIR/touched")" STOPPED="$ATT_WHY"
    return
  fi
  if ! screen_gates; then
    ATT=notrun ATT_WHY="$GATE_WHY" STOPPED="$GATE_WHY"
    return
  fi
  defer_signals
  if ! make_sandbox; then
    remove_sandbox
    S=""
    arm_signals
    ATT=fail ATT_WHY="$WHY"
    return
  fi
  launch
  start_tripwire
  arm_signals
  say "$1: launched pid $PID in $S"

  VERIFIED=0
  if ! before_input; then
    ATT=fail ATT_WHY="$WHY"
  else
    VERIFIED=1
    "$fn" >"$RUN_DIR/why"
    rc=$?
    smoke_own_source
    tripped >/dev/null || sample_tripwire
    if tripped >/dev/null; then
      : # below
    elif [ -e "$RUN_DIR/touched" ]; then
      ATT=notrun ATT_WHY="$(cat "$RUN_DIR/touched")" STOPPED="$ATT_WHY"
    elif ! child_alive; then
      wait "$PID" 2>/dev/null
      ATT=fail ATT_WHY="the app exited during the check (code $?)"
    elif [ $rc -ne 0 ]; then
      ATT=fail ATT_WHY="$(grep . "$RUN_DIR/why" | tail -n 1)"
      ATT_WHY="${ATT_WHY:-check_${1//-/_} returned $rc}"
      [ "$VERIFIED" = 1 ] && "$DRV" labels "$PID" >"$labels" 2>&1
    else
      ATT=pass
    fi
  fi
  # The tripwire watches the quit too (the app flushes its drafts and state): it ends when the child does. Nothing is
  # shown on a child not verified before input (a relaunched one too), or while Graham is at the computer.
  if [ "$ATT" = notrun ] || [ "$VERIFIED" = 0 ]; then quit_child gentle; else quit_child; fi
  stop_tripwire # after it has ended, nothing more can trip
  if tripped >/dev/null; then
    ATT=fail ATT_WHY="$(tripped)" ATT_RETRY=0 STOPPED="$(tripped)"
  fi
  if [ "$QUIT_KILLED" = 1 ]; then
    ATT_RETRY=0
    if [ "$ATT" = fail ]; then
      ATT_WHY="$ATT_WHY; and the app would not quit (killed)"
    else
      ATT=fail ATT_WHY="the app would not quit (killed)"
    fi
  fi
  PID=""

  case "$ATT" in
    fail) report_fail "$labels" ;;
    *) if [ "$OPT_KEEP" = 1 ]; then say "kept the sandbox $S"; else remove_sandbox; fi ;;
  esac
  [ "$1" = screenshot ] && remove_sandbox
  S=""
}
# A check, and once more in a fresh sandbox when it failed: FLAKY on a pass.
run_check() {
  local name="$1" t0=$SECONDS secs
  CUR_CHECK="$name" CUR_T0=$SECONDS
  attempt "$name"
  if [ "$ATT" = fail ] && [ "$ATT_RETRY" = 1 ] && [ -z "$STOPPED" ]; then
    say "$name: once more in a fresh sandbox"
    attempt "$name"
    [ "$ATT" = pass ] && ATT=flaky
  fi
  secs=$((SECONDS - t0))
  defer_signals # the line and the count go together
  case "$ATT" in
    pass) add_line "PASS $name ${secs}s" ;;
    flaky) add_line "FLAKY $name ${secs}s" ;;
    fail) add_line "FAIL $name ${secs}s · $ATT_WHY"; ANY_FAIL=1 ;;
    *) add_line "NOT RUN $name · $ATT_WHY"; ANY_NOTRUN=1 ;;
  esac
  DONE_CHECKS=$((DONE_CHECKS + 1))
  arm_signals
}

# --- the run ---

check_fn_exists() {
  case "$1" in '' | *[!a-z0-9-]*) return 1 ;; esac
  declare -F "check_$(echo "$1" | tr '-' '_')" >/dev/null
}
parse_args() {
  local a c named=""
  for a in "$@"; do
    case "$a" in
      --now) OPT_NOW=1 ;;
      --keep) OPT_KEEP=1 ;;
      --with-screenshot) OPT_SHOT=1 ;;
      -h | --help) usage; exit 0 ;;
      -*) say "unknown option $a"; usage >&2; return 1 ;;
      *) named="$named $a" ;;
    esac
  done
  if [ -z "$named" ]; then
    for c in $APP_CHECKS; do check_fn_exists "$c" && named="$named $c"; done
  fi
  if [ "$OPT_SHOT" = 1 ]; then
    case "$named " in *" screenshot "*) ;; *) named="$named screenshot" ;; esac
  fi
  CHECKS="${named# }"
  [ -n "$CHECKS" ] || { say "no checks to run"; return 1; }
}
# After the lock and the arming gate: the extra checks (a fake app only), then every named check must exist.
load_checks() {
  local c
  if [ "$FAKE" = 1 ] && [ -n "${NOTRINO_SMOKE_EXTRA_CHECKS:-}" ]; then
    . "$NOTRINO_SMOKE_EXTRA_CHECKS" || { say "can't load $NOTRINO_SMOKE_EXTRA_CHECKS"; return 1; }
  fi
  for c in $CHECKS; do
    check_fn_exists "$c" || { say "no check named $c"; return 1; }
    if [ "$c" = screenshot ] && [ "$OPT_SHOT" != 1 ]; then say "the screenshot check needs --with-screenshot"; return 1; fi
  done
}
# Every check not yet run is NOT RUN with $1.
not_run_rest() {
  local c i=0
  for c in $CHECKS; do
    i=$((i + 1))
    [ $i -le "$DONE_CHECKS" ] && continue
    add_line "NOT RUN $c · $1"
    ANY_NOTRUN=1
  done
  DONE_CHECKS=$i
}
finish() {
  printf '%s' "$SUMMARY" >&9
  if [ "$ANY_FAIL" = 1 ]; then echo "smoke: fail" >&9; exit 1; fi
  if [ "$ANY_NOTRUN" = 1 ]; then echo "smoke: not run" >&9; exit 2; fi
  echo "smoke: pass" >&9
  exit 0
}
smoke_cleanup() {
  [ "$CLEANED" = 1 ] && return 0
  CLEANED=1
  trap '' INT TERM HUP
  smoke_own_source
  [ -n "$AGAIN_PID" ] && kill_again
  if [ -n "$PID" ]; then quit_child gentle; fi
  stop_tripwire
  [ -n "$PID" ] && [ -d "$RUN_DIR" ] && CLEANUP_TRIP="$(tripped)"
  PID=""
  # --keep never keeps the screenshot check's sandbox: it holds a capture of the real screen.
  if [ -n "$S" ] && { [ "$OPT_KEEP" != 1 ] || [ "$CUR_CHECK" = screenshot ]; }; then remove_sandbox; fi
  release_lock
  case "$RUN_DIR" in */notrino-smoke-run.*) rm -rf "$RUN_DIR" ;; esac
}
smoke_on_signal() {
  trap '' INT TERM HUP
  say "interrupted ($1): quitting the sandbox app"
  smoke_cleanup
  if [ -n "$CLEANUP_TRIP" ]; then
    add_line "FAIL $CUR_CHECK $((SECONDS - CUR_T0))s · $CLEANUP_TRIP"
    ANY_FAIL=1
    DONE_CHECKS=$((DONE_CHECKS + 1))
  fi
  not_run_rest "interrupted ($1)"
  finish
}

smoke_main() {
  local c t
  exec 8>&2 9>&1
  if ! pick_app; then
    say "$APP_WHY"
    echo "smoke: not run" >&9
    exit 2
  fi
  parse_args "$@" || exit 1
  # Before the lock, the build or a launch.
  if ! app_has_checks; then
    for c in $CHECKS; do
      if app_lacks "$c"; then
        add_line "NOT RUN $c · the $APP_NAME app has no check $c"
      else
        add_line "NOT RUN $c · refused with the run: $APP_WHY"
      fi
    done
    ANY_NOTRUN=1
    finish
  fi
  trap smoke_cleanup EXIT
  arm_signals
  if ! take_lock; then
    not_run_rest "$LOCK_WHY"
    finish
  fi
  t="${TMPDIR:-/tmp/}"
  RUN_DIR="$(mktemp -d "${t%/}/notrino-smoke-run.XXXXXX")" || { say "mktemp -d failed"; exit 1; }
  if ! arming; then
    echo "$ARM_WHY" >&9
    exit 1
  fi
  seams || { say "$SEAM_WHY"; exit 1; }
  load_checks || exit 1
  if ! build; then
    say "$BUILD_WHY"
    for c in $CHECKS; do add_line "FAIL $c 0s · $BUILD_WHY"; done
    ANY_FAIL=1
    finish
  fi
  if ! gates; then
    not_run_rest "$GATE_WHY"
    finish
  fi
  start_watch
  for c in $CHECKS; do
    if [ -n "$STOPPED" ]; then
      not_run_rest "the run stopped: $STOPPED"
      break
    fi
    run_check "$c"
  done
  finish
}
