#!/usr/bin/env bash
# The bench run: each app's bench build, measured by the harness (tools/bench), in a fresh throwaway sandbox per round.
#   [ROUNDS=3] [CYCLES=20] [NOTES=2000] [DRAFT_CHARS=18000] [APPS="slint"] scripts/bench.sh
# APPS: slint, gpui or both ("slint gpui"): each round runs the apps one after the other, so the two interleave.
# It builds each app's bench build (target/bench/notrino-<app>) and the harness once, then per round and app: makes a
# sandbox (scripts/lib/sandbox.sh), seeds NOTES notes into its new, empty notes folder and one dismissed draft of
# DRAFT_CHARS characters into the app's drafts folder, launches the app there, runs the harness on that pid (CYCLES
# show, type and hide cycles, the idle windows, then the long-draft phase: that draft restored, and keys typed into
# it), stops that pid alone, copies the trace to target/bench/logs/<run id>-<app>-r<round>.jsonl and removes the
# sandbox. Each round adds a line to target/bench/results.jsonl; the run ends with the harness's summary of its run id
# (a column per app).
# Exit 0 done, 1 a round failed (the run stops there), 2 not started.
# It refuses to start while an app from target/bench/ runs, and warns in Low Power Mode. Only the owner runs it
# (docs/notes/bench.md): the harness posts the bench build's test hotkey and needs Accessibility for the terminal.
# Test seams, honored only as named (scripts/lib/sandbox.sh): NOTRINO_BENCH_APP, NOTRINO_BENCH_HARNESS,
# NOTRINO_BENCH_NO_BUILD=1.
set -uo pipefail
HERE="$(cd "$(dirname "$0")" && pwd -P)"
. "$HERE/lib/sandbox.sh"
set -f # no globbing: APPS is split unquoted below, and a '*' in it must stay a '*' (the label check refuses it)
cd "$SANDBOX_ROOT" || exit 2

RESULTS=target/bench/results.jsonl
LOGS=target/bench/logs
ROUNDS="${ROUNDS:-3}" CYCLES="${CYCLES:-20}" NOTES="${NOTES:-2000}" DRAFT_CHARS="${DRAFT_CHARS:-18000}"
APPS="${APPS:-slint}"

say() { echo "bench: $*"; }
not_started() {
  echo "bench: $*" >&2
  exit 2
}
is_uint() { case "${1:-}" in '' | *[!0-9]*) return 1 ;; esac; }

is_uint "$ROUNDS" && [ "$ROUNDS" -ge 1 ] || not_started "ROUNDS must be a whole number, 1 or more (it is '$ROUNDS')"
is_uint "$CYCLES" && [ "$CYCLES" -ge 1 ] || not_started "CYCLES must be a whole number, 1 or more (it is '$CYCLES')"
is_uint "$NOTES" || not_started "NOTES must be a whole number (it is '$NOTES')"
is_uint "$DRAFT_CHARS" && [ "$DRAFT_CHARS" -ge 1 ] ||
  not_started "DRAFT_CHARS must be a whole number, 1 or more (it is '$DRAFT_CHARS')"
[ -n "$(echo $APPS)" ] || not_started "APPS is empty"
for app in $APPS; do
  case "$app" in *[!a-z0-9-]*) not_started "APPS: '$app' isn't a label ([a-z0-9-]+)" ;; esac
done

# An app from any checkout's target/bench/ that still runs (an earlier run's, whose traps a SIGKILL skipped, or a hand
# check's) would take the test hotkeys too. It is matched by the executable path in the process list; nothing is
# signaled.
PROCS="$(ps -axww -o pid=,comm= 2>/dev/null)"
[ -n "$PROCS" ] || not_started "can't list the processes (ps) to look for a bench app that still runs"
while read -r pid path; do
  case "$path" in
    "$SANDBOX_ROOT"/target/bench/*|*/target/bench/notrino-*) not_started "refusing: pid $pid runs $path from target/bench/; quit it first" ;;
  esac
done <<EOF
$PROCS
EOF

if /usr/bin/pmset -g 2>/dev/null |
  awk '($1 == "lowpowermode" || $1 == "powermode") && $2 == 1 { on = 1 } END { exit !on }'; then
  say "WARNING: Low Power Mode is on: the app and the harness run slower than usual"
fi

# Each app's binary (one "app path" line each), then the harness: built once.
BINS=""
for app in $APPS; do
  bin="$(bench_app "$app")" || exit 2
  BINS="$BINS$app $bin
"
done
HARNESS="$(bench_harness)" || exit 2
bin_for() { printf '%s' "$BINS" | sed -n "s/^$1 //p" | head -n 1; }

# The round's end, and the traps': stop the app (that pid alone), remove the sandbox.
round_end() {
  sandbox_stop
  if [ -n "$S" ]; then
    sandbox_remove
    S=""
  fi
}
on_signal() {
  trap '' INT TERM HUP
  say "interrupted ($1): stopping the app and removing its sandbox"
  round_end
  exit 130
}
trap round_end EXIT
trap 'on_signal INT' INT
trap 'on_signal TERM' TERM
trap 'on_signal HUP' HUP

round_failed() {
  say "round $round, $app: $1"
  if [ -n "$S" ] && [ -s "$S/app-output.log" ]; then
    say "the app's output (last lines):"
    tail -n 20 "$S/app-output.log" | sed 's/^/    /'
  fi
  round_end
  exit 1
}
keep_trace() {
  if [ -f "$TRACE" ] && cp "$TRACE" "$LOGS/$RUN_ID-$app-r$round.jsonl"; then return 0; fi
  say "round $round, $app: no trace to keep"
}

RUN_ID="$(date +%Y%m%d-%H%M%S)"
mkdir -p "$LOGS" || not_started "can't make $LOGS"
say "run $RUN_ID: $ROUNDS round(s) of ($(echo $APPS)), $CYCLES cycles each, $NOTES notes, a draft of $DRAFT_CHARS characters"
round=0
while [ "$round" -lt "$ROUNDS" ]; do
  round=$((round + 1))
  for app in $APPS; do
    say "round $round/$ROUNDS: $app"
    sandbox_make || round_failed "$SANDBOX_WHY"
    "$HARNESS" seed --root "$S/notes" --notes "$NOTES" --draft-chars "$DRAFT_CHARS" ||
      round_failed "seeding $S failed"
    sandbox_launch "$(bin_for "$app")" || round_failed "$SANDBOX_WHY"
    "$HARNESS" --stack "$app" --log "$TRACE" --pid "$PID" --results "$RESULTS" --cycles "$CYCLES" \
      --draft-chars "$DRAFT_CHARS" --run-id "$RUN_ID" --round "$round"
    rc=$?
    sandbox_stop
    keep_trace
    [ "$rc" -eq 0 ] || round_failed "the harness failed (exit $rc)"
    round_end
  done
done

"$HARNESS" --summary --run-id "$RUN_ID" --results "$RESULTS" || exit 1
say "results: $RESULTS (run id $RUN_ID); traces: $LOGS/$RUN_ID-*.jsonl"
