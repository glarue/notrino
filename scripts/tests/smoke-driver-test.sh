#!/usr/bin/env bash
# Test scripts/smoke/driver.swift against a throwaway fixture panel. Never runs Notrino.
# Exit 0 pass, 1 fail, 2 not run (a window would show while Graham may be at the machine).
# Pass --now only with the owner's go. --no-window runs only the tests that need no window (for an unattended run
# that must never put one on screen, even under the idle rule) and exits 2 after them.
set -uo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
BUILD="$ROOT/scripts/smoke/build-tools.sh"
DRIVER="$ROOT/target/smoke/driver"
FIXTURE="$ROOT/target/smoke/fixture"

NOW=0
NO_WINDOW=0
[ "${1:-}" = "--now" ] && NOW=1
[ "${1:-}" = "--no-window" ] && NO_WINDOW=1

fails=0
fail() { echo "FAIL: $*"; fails=$((fails + 1)); }
check() { local msg="$1"; shift; "$@" || fail "$msg"; }

if [ ! -f "$BUILD" ]; then
  echo "FAIL: $BUILD does not exist"
  exit 1
fi
bash "$BUILD" >/dev/null || { echo "FAIL: build-tools.sh failed"; exit 1; }

TMP="$(mktemp -d)" && [ -d "$TMP" ] || { echo "refusing: no temp dir" >&2; exit 2; }
PID=""
cleanup() {
  [ -n "$PID" ] && kill -0 "$PID" 2>/dev/null && kill "$PID" 2>/dev/null
  rm -rf "$TMP"
}
trap cleanup EXIT

# --- no window needed ---
now_ms() { python3 -c 'import time;print(int(time.time()*1000))'; }

wait_trace_sees_an_event() {
  local f="$TMP/t1.jsonl" out rc
  echo '{"ev":"a"}' > "$f"
  ( sleep 0.2; echo '{"ev":"x","n":1}' >> "$f" ) &
  out="$("$DRIVER" wait-trace "$f" x 3000)"; rc=$?
  wait
  [ $rc -eq 0 ] && [[ "$out" == *'"ev":"x"'* ]]
}
wait_trace_times_out() {
  local f="$TMP/t2.jsonl" t0 t1 rc
  echo '{"ev":"a"}' > "$f"
  t0=$(now_ms)
  "$DRIVER" wait-trace "$f" x 500 >/dev/null; rc=$?
  t1=$(now_ms)
  [ $rc -eq 5 ] && [ $((t1 - t0)) -le 700 ]
}
wait_trace_skips_earlier_lines() {
  local f="$TMP/t3.jsonl" rc
  printf '{"ev":"x"}\n{"ev":"a"}\n{"ev":"b"}\n' > "$f"
  "$DRIVER" wait-trace "$f" x 300 2 >/dev/null; rc=$?
  [ $rc -eq 5 ]
}
check "wait-trace sees an event appended later" wait_trace_sees_an_event
check "wait-trace times out with exit 5" wait_trace_times_out
check "wait-trace skips lines before from-line" wait_trace_skips_earlier_lines

# The input watch's clock: last-input-ms is an epoch-ms time not after now (and not absurdly old); now-ms is now.
is_int() { case "${1:-}" in '' | *[!0-9]*) return 1 ;; esac; }
last_input_ms_is_sane() {
  local v now
  v="$("$DRIVER" last-input-ms)" || return 1
  now=$(now_ms)
  is_int "$v" && [ "$v" -le $((now + 1000)) ] && [ "$v" -gt $((now - 30 * 24 * 3600 * 1000)) ]
}
now_ms_is_now() {
  local v now
  v="$("$DRIVER" now-ms)" || return 1
  now=$(now_ms)
  is_int "$v" && [ $((v - now)) -le 1000 ] && [ $((now - v)) -le 1000 ]
}
check "last-input-ms prints a sane epoch-ms time" last_input_ms_is_sane
check "now-ms prints now" now_ms_is_now

# the identity guard refuses a pid outside target/ (this shell)
guard_refuses_a_foreign_pid() {
  "$DRIVER" key $$ a 2>/dev/null; [ $? -eq 8 ] || return 1
  "$DRIVER" type $$ a 2>/dev/null; [ $? -eq 8 ]
}
check "the guard refuses a pid outside target/" guard_refuses_a_foreign_pid

# value has nothing to read for a process with no window: exit 10, never "" (which a caller would take for a blank
# editor). The process is a helper of ours in target/ (the driver itself, waiting on a trace no one writes).
value_with_nothing_focused_exits_10() {
  local p out rc
  "$DRIVER" wait-trace "$TMP/no-trace.jsonl" x 3000 &
  p=$!
  sleep 0.2
  out="$("$DRIVER" value "$p" 2>/dev/null)"
  rc=$?
  kill "$p" 2>/dev/null
  wait "$p" 2>/dev/null
  [ $rc -eq 10 ] && [ -z "$out" ] || { echo "value: exit $rc, printed '$out'"; return 1; }
}
check "value exits 10 when nothing is focused" value_with_nothing_focused_exits_10

# --- gate: the idle rule ---
if [ $NO_WINDOW -eq 1 ]; then
  [ $fails -ne 0 ] && { echo "$fails failure(s)"; exit 1; }
  echo "not run · --no-window (the no-window tests passed)"
  exit 2
fi
reason=""
"$DRIVER" check-access >/dev/null 2>&1 || reason="check-access failed (permissions)"
if [ -n "$reason" ]; then
  [ $fails -ne 0 ] && { echo "$fails failure(s)"; exit 1; }
  echo "not run · $reason"; exit 2
fi
if [ $NOW -eq 0 ]; then
  if [ -z "$reason" ]; then
    idle="$("$DRIVER" idle 2>/dev/null || echo 0)"
    [ "${idle:-0}" -ge 180 ] 2>/dev/null || reason="idle ${idle}s < 180s (someone is at the machine)"
  fi
  [ -z "$reason" ] && { "$DRIVER" session-ok >/dev/null 2>&1 || reason="session not on console, locked, or display asleep"; }
  if [ -z "$reason" ]; then
    "$DRIVER" others-panel 0 >/dev/null 2>&1; orc=$?
    case $orc in
      1) ;;
      0) reason="another Notrino has a window on screen" ;;
      *) reason="others-panel could not tell (exit $orc)" ;;
    esac
  fi
  if [ -n "$reason" ]; then
    if [ $fails -ne 0 ]; then echo "$fails failure(s)"; exit 1; fi
    echo "not run · $reason"
    exit 2
  fi
fi

# --- window tests ---
FIX_PID_FILE="$TMP/fixture.pid"
PING="$TMP/ping"
: > "$PING"
"$FIXTURE" "$FIX_PID_FILE" "$PING" >"$TMP/fixture.err" 2>&1 &
PID=$!
for _ in $(seq 1 80); do [ -s "$FIX_PID_FILE" ] && break; sleep 0.1; done
# Preconditions: each has its own message, none is a keys failure.
if [ ! -s "$FIX_PID_FILE" ] || [ "$(cat "$FIX_PID_FILE")" != "$PID" ]; then
  echo "not run · precondition: the fixture never became ready, its panel key (fixture: $(tr '\n' ' ' <"$TMP/fixture.err"))"
  exit 2
fi
# macOS 27 may leave the fixture frontmost (it deactivates once, then goes on): the probe runs anyway.
if [ "$("$DRIVER" frontmost)" = "$PID" ]; then
  echo "note: the fixture is frontmost; the inactive-panel premise is not tested (the real run covers delivery to Nōtrino)"
fi
v="$("$DRIVER" value "$PID")"
vrc=$?
if [ $vrc -ne 0 ] || [ "$v" != "" ]; then
  echo "not run · precondition: the fixture's field is not empty and focused (value exit $vrc)"; exit 2
fi

STAMP="$TMP/post-stamp"
keys_reach_an_inactive_panel() {
  SMOKE_POST_STAMP="$STAMP" "$DRIVER" type "$PID" "hello smoke"; sleep 0.3
  [ "$("$DRIVER" value "$PID")" = "hello smoke" ]
}
# Our own posts reset the idle counters; the stamp written just after the last one must cover that reset (the smoke
# script's input watch ignores input up to 300 ms after it). Hands off: the last input is ours.
the_stamp_covers_our_own_post() {
  local s li
  s="$(tr -d ' \n' <"$STAMP" 2>/dev/null)"
  li="$("$DRIVER" last-input-ms)"
  is_int "$s" && is_int "$li" && [ "$li" -le $((s + 300)) ] || { echo "stamp ${s:-none}, last input ${li:-none}"; return 1; }
}
a_combo_reaches_it() {
  "$DRIVER" key "$PID" cmd+a; sleep 0.2
  "$DRIVER" type "$PID" x; sleep 0.3
  [ "$("$DRIVER" value "$PID")" = "x" ]
}
# A combo posts its modifier's own press and release (flagsChanged) around the key, as Slint needs: cmd down
# (flags 1048576), then cmd up (flags 0). The fixture logs each flagsChanged it receives in the ping file.
a_combo_posts_its_modifier_down_and_up() {
  local seq
  seq="$(grep '^flags:' "$PING" | tr '\n' ' ')"
  case " $seq" in *" flags:1048576 flags:0 "*) return 0 ;; esac
  echo "flagsChanged seen: ${seq:-none}"
  return 1
}
press_finds_a_label() {
  "$DRIVER" press "$PID" Ping; sleep 0.3
  grep -q pinged "$PING" || return 1
  "$DRIVER" press "$PID" Nope; [ $? -eq 4 ]
}
labels_lists_the_button() { "$DRIVER" labels "$PID" | grep -q "Ping"; }
pid_path_names_the_fixture() { [ "$("$DRIVER" pid-path "$PID")" = "$FIXTURE" ]; }
quit_ends_it() {
  "$DRIVER" quit "$PID" 5000; local rc=$?
  wait "$PID" 2>/dev/null
  [ $rc -eq 0 ] && ! kill -0 "$PID" 2>/dev/null && PID=""
}
check "KEYS DID NOT ARRIVE at the inactive panel (BLOCKED)" keys_reach_an_inactive_panel
check "the post stamp covers our own post's reset" the_stamp_covers_our_own_post
check "a combo reaches it" a_combo_reaches_it
check "a combo posts its modifier down and up" a_combo_posts_its_modifier_down_and_up
check "press finds a label (and exits 4 for none)" press_finds_a_label
check "labels lists the button" labels_lists_the_button
check "pid-path names the fixture" pid_path_names_the_fixture
check "quit ends it" quit_ends_it

[ $fails -eq 0 ] && { echo "PASS"; exit 0; }
echo "$fails failure(s)"; exit 1
