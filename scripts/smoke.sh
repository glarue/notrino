#!/usr/bin/env bash
# The smoke run: builds the dev app, runs it in a throwaway sandbox that can't reach Graham's data, his Trash or his
# apps, drives it by pid, checks the files on disk, and prints pass / fail / not run per check.
#   [SMOKE_APP=slint|gpui] scripts/smoke.sh [--now] [--keep] [--with-screenshot] [check…]
# SMOKE_APP picks the app under test: slint (the default) or gpui (the GPUI port), each with its own checks.
# Exit 0 pass (flaky included), 1 fail, 2 not run. The steps are in scripts/smoke/lib.sh, the checks in
# scripts/smoke/checks.sh.
# It runs a window only under the idle rule (3 minutes idle, the screen unlocked, none of Graham's Nōtrino windows on
# screen); --now skips the idle wait and is for the owner's go only.
set -uo pipefail
HERE="$(cd "$(dirname "$0")" && pwd -P)"
. "$HERE/smoke/lib.sh"
. "$HERE/smoke/checks.sh"
smoke_main "$@"
