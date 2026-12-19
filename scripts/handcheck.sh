#!/usr/bin/env bash
# A hand check of the bench build: builds it, makes a throwaway sandbox (scripts/lib/sandbox.sh), seeds 2000 notes into
# its new, empty notes folder, launches the app there and waits for it to quit; then removes the sandbox.
#   scripts/handcheck.sh [slint] [--keep]
# --keep leaves the sandbox (notes, settings, trace and the app's output) and prints its path. Ctrl+C stops the app and
# removes the sandbox. Exit 0 when the app quit cleanly, 1 when it didn't, 2 when it never started. Only the owner runs
# it (docs/notes/bench.md). Test seams, honored only as named (scripts/lib/sandbox.sh): NOTRINO_BENCH_APP,
# NOTRINO_BENCH_HARNESS (the seeder), NOTRINO_BENCH_NO_BUILD=1.
set -uo pipefail
HERE="$(cd "$(dirname "$0")" && pwd -P)"
. "$HERE/lib/sandbox.sh"
cd "$SANDBOX_ROOT" || exit 2

NOTES=2000
say() { echo "handcheck: $*"; }
usage() {
  echo "usage: scripts/handcheck.sh [slint] [--keep]" >&2
  exit 2
}

APP=slint KEEP=0
for a in "$@"; do
  case "$a" in
    --keep) KEEP=1 ;;
    slint) APP="$a" ;;
    *) usage ;;
  esac
done

BIN="$(bench_app "$APP")" || exit 2
HARNESS="$(bench_harness)" || exit 2

# The end, and the traps': stop the app (that pid alone), then remove the sandbox, or keep it with --keep.
finish() {
  sandbox_stop
  [ -n "$S" ] || return 0
  if [ "$KEEP" = 1 ]; then
    say "kept the sandbox $S"
  else
    sandbox_remove
  fi
  S=""
}
on_signal() {
  trap '' INT TERM HUP
  say "interrupted ($1): stopping the app"
  finish
  exit 130
}
trap finish EXIT
trap 'on_signal INT' INT
trap 'on_signal TERM' TERM
trap 'on_signal HUP' HUP

sandbox_make || { say "$SANDBOX_WHY"; exit 2; }
"$HARNESS" seed --root "$S/notes" --notes "$NOTES" || { say "seeding $S/notes failed"; exit 2; }
sandbox_launch "$BIN" || { say "$SANDBOX_WHY"; exit 2; }
echo "Press Ctrl+Opt+Cmd+J to open the panel. Quit Nōtrino from its menu-bar icon to finish."
wait "$PID"
rc=$?
PID=""
if [ "$rc" -ne 0 ]; then
  say "the app exited with code $rc; its output (last lines):"
  tail -n 20 "$S/app-output.log" | sed 's/^/    /'
  exit 1
fi
exit 0
