#!/bin/bash
# A stand-in for target/smoke/driver in scripts/tests/smoke-script-test.sh: it posts no event, reads no window and
# signals nothing. The test copies it into a control folder beside the fake app. It answers from `driver.ctl` there
# (sourced, FAKE_* variables), passes keys and quits to the fake app through `inbox.<pid>`, and logs every call in
# `driver.log`. The idle counters are the file `last-input` (epoch ms of the last input; 999 s ago when missing): like
# the real driver's posts, its type, key and press reset it, then write $SMOKE_POST_STAMP when that is set. Its labels
# are the panel's window, then the fake app's `ui.<pid>` lines (Save and Close when there is none), then the editor:
# a text area holding `buffer.<pid>` (FAKE_NO_FIELD_TEXT: an empty one, as if the text never reached the tree), which
# value and editor print. input-source reads and switches the keyboard in `source`, which the fake app reads too
# (FAKE_SOURCE_UNREADABLE, FAKE_SOURCE_REFUSED, FAKE_SOURCE_STUCK, FAKE_SOURCE_STUCK_CALLS: see input-source below).
CTL="$(cd "$(dirname "$0")" && pwd -P)"
[ -f "$CTL/driver.ctl" ] && . "$CTL/driver.ctl"
echo "$*" >>"$CTL/driver.log"

now_ms() { /usr/bin/perl -MTime::HiRes=time -e 'printf("%d\n", time() * 1000)'; }
# Written whole (a reader never sees it half-written).
put_last_input() { echo "$1" >"$CTL/last-input.$$" && mv "$CTL/last-input.$$" "$CTL/last-input"; }
last_input() {
  [ -f "$CTL/last-input" ] || put_last_input $(($(now_ms) - 999000))
  cat "$CTL/last-input"
}
# A post: it resets the counter, then stamps the moment after it. FAKE_RESET_AFTER_POST_MS=n puts an input of
# Graham's n ms after the stamp (written ahead of time).
posted() {
  local t
  put_last_input "$(now_ms)"
  if [ -n "${SMOKE_POST_STAMP:-}" ]; then
    t="$(now_ms)"
    echo "$t" >"$SMOKE_POST_STAMP.tmp" && mv "$SMOKE_POST_STAMP.tmp" "$SMOKE_POST_STAMP"
    [ -n "${FAKE_RESET_AFTER_POST_MS:-}" ] && put_last_input $((t + FAKE_RESET_AFTER_POST_MS))
  fi
  return 0
}
gone() { ! kill -0 "$1" 2>/dev/null || case "$(ps -o stat= -p "$1" 2>/dev/null)" in Z*) true ;; *) false ;; esac; }
pid_cmd() { gone "$1" && { echo "pid $1 is not alive" >&2; exit 7; }; }

cmd="${1:-}"
shift
case "$cmd" in
  check-access) [ "${FAKE_ACCESS:-0}" -eq 0 ] || echo "missing: Accessibility (AXIsProcessTrusted)" >&2; exit "${FAKE_ACCESS:-0}" ;;
  idle)
    i=$((($(now_ms) - $(last_input)) / 1000))
    [ "$i" -ge 0 ] || i=0
    echo "$i"
    ;;
  last-input-ms)
    [ -n "${FAKE_LAST_INPUT_FAIL:-}" ] && exit 1
    last_input
    ;;
  now-ms) now_ms ;;
  session-ok) [ "${FAKE_SESSION:-0}" -eq 0 ] || echo "screen locked" >&2; exit "${FAKE_SESSION:-0}" ;;
  others-panel) exit "${FAKE_OTHERS:-1}" ;;
  pid-path)
    pid_cmd "$1"
    if [ -n "${FAKE_PID_PATH:-}" ]; then echo "$FAKE_PID_PATH"; exit 0; fi
    # A script runs as `<interpreter> <script>`: the script is what proc_pidpath would name for the real app.
    set -- $(ps -o args= -p "$1")
    echo "$(cd "$(dirname "$2")" && pwd -P)/$(basename "$2")"
    ;;
  frontmost) echo 0 ;;
  type) pid_cmd "$1"; echo "type $2" >>"$CTL/inbox.$1"; posted ;;
  key) pid_cmd "$1"; echo "key $2" >>"$CTL/inbox.$1"; posted ;;
  press) pid_cmd "$1"; echo "press $2" >>"$CTL/inbox.$1"; posted ;;
  value)
    pid_cmd "$1"
    # Nothing focused to read is 10, as the real driver's: always with FAKE_VALUE_NONE, for the first n calls with
    # FAKE_VALUE_NONE_CALLS=n.
    [ -n "${FAKE_VALUE_NONE:-}" ] && { echo "no focused element" >&2; exit 10; }
    if [ -n "${FAKE_VALUE_NONE_CALLS:-}" ]; then
      n=$(($(cat "$CTL/value-calls" 2>/dev/null || echo 0) + 1))
      echo "$n" >"$CTL/value-calls"
      [ "$n" -le "$FAKE_VALUE_NONE_CALLS" ] && { echo "no focused element" >&2; exit 10; }
    fi
    cat "$CTL/buffer.$1" 2>/dev/null
    echo
    ;;
  editor)
    # The panel's text area, read as value reads the focused element: 10 with FAKE_VALUE_NONE.
    pid_cmd "$1"
    [ -n "${FAKE_VALUE_NONE:-}" ] && { echo "no text area" >&2; exit 10; }
    cat "$CTL/buffer.$1" 2>/dev/null
    echo
    ;;
  input-source)
    # The keyboard in use is `source` here (U.S. when there is none); an id switches to it. FAKE_SOURCE_STUCK: a switch
    # away from Japanese is taken and never carried out, as a busy Mac can; with FAKE_SOURCE_STUCK_CALLS=n, only the
    # first n such switches. FAKE_SOURCE_REFUSED: a switch to Japanese fails. FAKE_SOURCE_UNREADABLE: a read fails.
    if [ $# -ge 1 ]; then
      case "$1" in *Kotoeri*) [ -n "${FAKE_SOURCE_REFUSED:-}" ] && { echo "no input source $1" >&2; exit 1; } ;; esac
      if grep -qF Kotoeri "$CTL/source" 2>/dev/null; then
        [ -n "${FAKE_SOURCE_STUCK:-}" ] && exit 0
        if [ -n "${FAKE_SOURCE_STUCK_CALLS:-}" ]; then
          n=$(($(cat "$CTL/stuck-calls" 2>/dev/null || echo 0) + 1))
          echo "$n" >"$CTL/stuck-calls"
          [ "$n" -le "$FAKE_SOURCE_STUCK_CALLS" ] && exit 0
        fi
      fi
      echo "$1" >"$CTL/source"
    elif [ -n "${FAKE_SOURCE_UNREADABLE:-}" ]; then
      exit 1
    else
      cat "$CTL/source" 2>/dev/null || echo com.apple.keylayout.US
    fi
    ;;
  labels)
    pid_cmd "$1"
    printf 'AXWindow\tnotrino\t\n'
    if [ -f "$CTL/ui.$1" ]; then cat "$CTL/ui.$1"; else printf 'AXButton\tSave\t\nAXButton\tClose\t\n'; fi
    if [ -n "${FAKE_NO_FIELD_TEXT:-}" ]; then
      printf 'AXTextArea\t\t\n'
    else
      printf 'AXTextArea\t\t%s\n' "$(cat "$CTL/buffer.$1" 2>/dev/null)"
    fi
    ;;
  wait-trace)
    f="$1" ev="$2" tries=$(($3 / 50)) from="${4:-1}" i=0
    while :; do
      line="$(tail -n "+$from" "$f" 2>/dev/null | grep -m1 -F "\"ev\":\"$ev\"")" && { echo "$line"; exit 0; }
      i=$((i + 1))
      [ "$i" -ge "$tries" ] && exit 5
      sleep 0.05
    done
    ;;
  quit)
    pid_cmd "$1"
    # Graham touches something while the quit runs.
    [ -n "${FAKE_QUIT_TOUCH:-}" ] && { sleep 0.5; put_last_input "$(now_ms)"; }
    # A quit that returns at once (or after FAKE_QUIT_SLOW s): 6 (no running application for the pid) or 8 (the
    # identity guard).
    [ -n "${FAKE_QUIT_SLOW:-}" ] && sleep "$FAKE_QUIT_SLOW"
    [ -n "${FAKE_QUIT_EXIT:-}" ] && { echo "quit: exit $FAKE_QUIT_EXIT" >&2; exit "$FAKE_QUIT_EXIT"; }
    # The same for a relaunched app only (its sandbox holds the first launch's trace).
    if [ -n "${FAKE_QUIT_EXIT_RELAUNCHED:-}" ]; then
      h="$(sed -n 's/^HOME=//p' "$CTL/env.$1" 2>/dev/null)"
      [ -n "$h" ] && [ -f "$h/Library/Logs/jot-spike/notrino.first.jsonl" ] &&
        { echo "quit: exit $FAKE_QUIT_EXIT_RELAUNCHED" >&2; exit "$FAKE_QUIT_EXIT_RELAUNCHED"; }
    fi
    echo quit >>"$CTL/inbox.$1"
    tries=$(($2 / 50)) i=0
    while ! gone "$1"; do
      i=$((i + 1))
      [ "$i" -ge "$tries" ] && exit 6
      sleep 0.05
    done
    ;;
  *) echo "unknown command $cmd" >&2; exit 64 ;;
esac
