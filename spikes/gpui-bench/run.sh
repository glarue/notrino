#!/usr/bin/env bash
# Builds the Slint panel, the GPUI panel and the harness (release), then runs interleaved rounds
# (slint, slint-gl, gpui, ...): launch a panel, let the harness wait for its `ready`, drive and measure it, then kill
# only the pid this script launched. Ends with the median over rounds. See README.md.
#
#   ./run.sh                      3 rounds of 20 cycles
#   ROUNDS=1 CYCLES=5 ./run.sh    a quick look
#
# Needs: the terminal running this allowed in System Settings > Privacy & Security > Accessibility (to post events).
# The hotkey is Ctrl+Opt+Cmd+F19; Notrino's own Cmd+Shift+Space is never touched.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
ROUNDS="${ROUNDS:-3}"
CYCLES="${CYCLES:-20}"
LOGDIR="$HOME/Library/Logs/notrino-bench"
RUN_ID="$(date +%Y%m%d-%H%M%S)"

for crate in slint-panel gpui-panel harness; do
  echo "== cargo build --release ($crate)"
  (cd "$HERE/$crate" && cargo build --release)
done

bin_for() { local c="${1%-gl}"; echo "$HERE/$c-panel/target/release/$c-panel"; } # (macOS's bash 3.2 has no associative arrays)
HARNESS="$HERE/harness/target/release/harness"

# A panel left over from an earlier run would hold the hotkey (and the new one would fail to start). Refuse; never kill
# what this script didn't launch.
for name in slint-panel gpui-panel; do
  if pids="$(pgrep -x "$name")"; then
    echo "ERROR: $name is already running (pid $pids). Quit it first." >&2
    exit 1
  fi
done

mkdir -p "$LOGDIR"
exec > >(tee "$HERE/last-run.log") 2>&1
echo "run $RUN_ID: $ROUNDS rounds x (slint, slint-gl, gpui), $CYCLES cycles each; $(sw_vers -productName) $(sw_vers -productVersion); $(sysctl -n machdep.cpu.brand_string)"
pmset -g batt | head -1 || true
if [[ "$(pmset -g | awk '/lowpowermode/ {print $2}')" == "1" ]]; then
  echo "WARN: Low Power Mode is on: GPUI caps its frame rate then, and every number gets noisier."
fi

PANEL_PID=""
cleanup() {
  if [[ -n "$PANEL_PID" ]] && kill -0 "$PANEL_PID" 2>/dev/null; then
    kill "$PANEL_PID" 2>/dev/null || true
    wait "$PANEL_PID" 2>/dev/null || true
  fi
  PANEL_PID=""
}
trap cleanup EXIT
trap 'cleanup; exit 130' INT TERM

failed=0
for round in $(seq 1 "$ROUNDS"); do
  for stack in slint slint-gl gpui; do
    echo
    echo "== round $round/$ROUNDS: $stack"
    log="$LOGDIR/$stack.jsonl"
    : > "$log" # this launch's events only
    # slint-gl: the same Slint panel on femtovg's OpenGL renderer. gpui: printable keys go in from its key handler.
    case "$stack" in
      slint) env BENCH_STACK=slint "$(bin_for "$stack")" > "$LOGDIR/$stack.out.log" 2>&1 & ;;
      slint-gl) env BENCH_STACK=slint-gl BENCH_SLINT_RENDERER=femtovg "$(bin_for "$stack")" > "$LOGDIR/$stack.out.log" 2>&1 & ;;
      gpui) env BENCH_KEYDOWN_INSERT=1 "$(bin_for "$stack")" > "$LOGDIR/$stack.out.log" 2>&1 & ;;
    esac
    PANEL_PID=$!
    if ! "$HARNESS" --stack "$stack" --pid "$PANEL_PID" --cycles "$CYCLES" --run-id "$RUN_ID" --round "$round"; then
      echo "round $round $stack: the harness failed (see above and $LOGDIR/$stack.out.log)"
      failed=1
    fi
    cleanup
    cp "$log" "$LOGDIR/$RUN_ID-$stack-r$round.jsonl"
    sleep 3
  done
done

"$HARNESS" --summary --run-id "$RUN_ID"
echo
echo "results: $HERE/results.jsonl (run_id $RUN_ID); logs: $LOGDIR/$RUN_ID-*.jsonl; this output: $HERE/last-run.log"
exit "$failed"
