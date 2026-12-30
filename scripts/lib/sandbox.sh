# scripts/lib/sandbox.sh: the throwaway sandbox that scripts/bench.sh and scripts/handcheck.sh run the bench build in.
# Sourced, never run. Bash 3.2 (macOS's /bin/bash); safe under set -u.
#
# A sandbox is a new folder notrino-bench.XXXXXX in $TMPDIR (else /tmp), resolved, holding the app's home with the
# smoke run's settings (home/Library/Application Support/Notrino/settings.toml: no shortcut, no capture, the notes root
# inside the sandbox), tmp, trash and an empty notes folder for the seeder. The app is launched there as the smoke run
# launches it: env -i, with HOME, TMPDIR and the trash inside the sandbox, so the bench build's guard lets it start and
# it can't reach the account's notes, Trash or settings.
#
#   sandbox_make            sets S to a new sandbox (and TRACE); 1 with SANDBOX_WHY on any failure
#   sandbox_ok <dir>        0 only for a folder of its own named notrino-bench.* strictly below a temp folder
#   sandbox_remove          removes $S only when sandbox_ok "$S"; otherwise says why and removes nothing
#   sandbox_launch <bin>    starts <bin> in $S and sets PID; the app's output goes to $S/app-output.log
#   sandbox_stop            stops $PID (TERM, then KILL after 5 s), only while it is this shell's own child
#   bench_app <app>         prints the app to run: the NOTRINO_BENCH_APP seam, or target/bench/notrino-<app>
#   bench_harness           prints the harness to run: the NOTRINO_BENCH_HARNESS seam, or target/release/notrino-bench
#   bench_build <app>       builds the bench app (slint or gpui) into target/bench/notrino-<app> and prints its path
#   bench_build_harness     builds the harness (tools/bench) and prints its path
#
# Test seams, honored only as named: NOTRINO_BENCH_APP (a fake app, refused unless a #! script), NOTRINO_BENCH_HARNESS
# (the harness and seeder), NOTRINO_BENCH_NO_BUILD=1 (no cargo build). scripts/tests/sandbox-lib-test.sh runs them.

# shellcheck disable=SC2034 # S, PID and TRACE are for the scripts that source this
SANDBOX_LIB_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
SANDBOX_ROOT="$(cd "$SANDBOX_LIB_DIR/../.." && pwd -P)"
SANDBOX_SETTINGS="$SANDBOX_ROOT/scripts/smoke/settings.toml.in"
S="" PID="" TRACE="" SANDBOX_WHY=""
# Set to 1 by scripts/handcheck.sh alone: sandbox_launch then gives the app NOTRINO_SANDBOX_HANDCHECK=1 (the guard
# lets a hand check use hide_on_click_away). The smoke run and the bench run never set it.
SANDBOX_HANDCHECK=""
# How the hand check has the GPUI app show Markdown (handcheck.sh --look): plain or styled, given to the app as
# NOTRINO_MD_LOOK. Empty: the app's own.
SANDBOX_LOOK=""

# Whether $1 is a sandbox: non-empty, absolute, strictly below /private/var/folders or /private/tmp, named
# notrino-bench.*, plain characters, and a folder (not a link) whose resolved path is $1 itself (no ., .. or link in
# it). The text is judged first: nothing outside the temp folders is ever looked at on disk.
sandbox_ok() {
  local d="${1:-}" r
  [ -n "$d" ] || { SANDBOX_WHY="no path"; return 1; }
  case "$d" in /*) ;; *) SANDBOX_WHY="$d isn't absolute"; return 1 ;; esac
  case "$d" in
    /private/var/folders/?* | /private/tmp/?*) ;;
    *) SANDBOX_WHY="$d isn't strictly below /private/var/folders or /private/tmp"; return 1 ;;
  esac
  case "${d##*/}" in notrino-bench.?*) ;; *) SANDBOX_WHY="$d isn't named notrino-bench.*"; return 1 ;; esac
  case "$d" in *[\"\\]* | *"
"*) SANDBOX_WHY="$d has odd characters in it"; return 1 ;; esac
  if [ -L "$d" ] || [ ! -d "$d" ]; then
    SANDBOX_WHY="$d isn't a folder"
    return 1
  fi
  r="$(cd "$d" 2>/dev/null && pwd -P)"
  [ "$r" = "$d" ] || { SANDBOX_WHY="$d isn't its own resolved path (${r:-unresolved})"; return 1; }
}

# Removes $S, only when sandbox_ok takes it. The guard comes first: an unset, empty or refused S removes nothing.
sandbox_remove() {
  if ! sandbox_ok "${S:-}"; then
    echo "sandbox: not removing '${S:-}': $SANDBOX_WHY" >&2
    return 1
  fi
  /bin/rm -rf "$S"
}

sandbox_make() {
  local t="${TMPDIR:-/tmp}" made tpl
  S="" PID="" TRACE="" SANDBOX_WHY=""
  made="$(mktemp -d "${t%/}/notrino-bench.XXXXXX")" || { SANDBOX_WHY="mktemp -d failed in $t"; return 1; }
  S="$(cd "$made" && pwd -P)" || S=""
  if ! sandbox_ok "$S"; then
    SANDBOX_WHY="refusing the sandbox ${S:-$made}: $SANDBOX_WHY"
    rmdir "$made" 2>/dev/null # mktemp just made it: empty
    S=""
    return 1
  fi
  tpl="$(cat "$SANDBOX_SETTINGS" 2>/dev/null)"
  case "$tpl" in
    *@NOTES@*)
      # The root's one @NOTES@, split out rather than substituted (no pattern rules apply to the path).
      if mkdir -p "$S/home/Library/Application Support/Notrino" "$S/tmp" "$S/trash" "$S/notes" &&
        printf '%s%s%s\n' "${tpl%%@NOTES@*}" "$S/notes" "${tpl#*@NOTES@}" \
          >"$S/home/Library/Application Support/Notrino/settings.toml"; then
        TRACE="$S/home/Library/Logs/jot-spike/notrino.jsonl"
        return 0
      fi
      SANDBOX_WHY="can't fill the sandbox $S"
      ;;
    *) SANDBOX_WHY="no settings template with @NOTES@ at $SANDBOX_SETTINGS" ;;
  esac
  sandbox_remove
  S=""
  return 1
}

# Starts $1 in $S as the smoke run starts the app: in the sandbox, with only the sandbox's env.
sandbox_launch() {
  local bin dir
  PID=""
  sandbox_ok "${S:-}" || { SANDBOX_WHY="no sandbox to launch in: $SANDBOX_WHY"; return 1; }
  [ -f "${1:-}" ] && [ -x "$1" ] || { SANDBOX_WHY="${1:-(none)} isn't an executable file"; return 1; }
  dir="$(cd "$(dirname "$1")" && pwd -P)" || { SANDBOX_WHY="can't resolve $1"; return 1; }
  bin="$dir/$(basename "$1")"
  TRACE="$S/home/Library/Logs/jot-spike/notrino.jsonl"
  (cd "$S" && exec env -i HOME="$S/home" CFFIXED_USER_HOME="$S/home" TMPDIR="$S/tmp" PATH=/usr/bin:/bin \
    NOTRINO_TRACE=1 NOTRINO_SANDBOX="$S" NOTRINO_TRASH_DIR="$S/trash" MallocLargeCache=0 \
    ${SANDBOX_HANDCHECK:+NOTRINO_SANDBOX_HANDCHECK=1} ${SANDBOX_LOOK:+NOTRINO_MD_LOOK="$SANDBOX_LOOK"} "$bin") \
    </dev/null >"$S/app-output.log" 2>&1 &
  PID=$!
}

# Whether $PID runs, isn't a zombie, and is still this shell's own child (a pid reused by another process is not).
sandbox_child_alive() {
  [ -n "${PID:-}" ] && kill -0 "$PID" 2>/dev/null || return 1
  case "$(ps -o stat= -p "$PID" 2>/dev/null)" in Z*) return 1 ;; esac
  [ "$(ps -o ppid= -p "$PID" 2>/dev/null | tr -d ' ')" = "$$" ]
}
# Stops $PID alone, only while it is this shell's own live child: TERM, then KILL after 5 s; then reaps it.
sandbox_stop() {
  local i=0
  [ -n "${PID:-}" ] || return 0
  if sandbox_child_alive; then
    kill -TERM "$PID" 2>/dev/null
    while sandbox_child_alive && [ $i -lt 50 ]; do
      sleep 0.1
      i=$((i + 1))
    done
    sandbox_child_alive && kill -KILL "$PID" 2>/dev/null
  fi
  wait "$PID" 2>/dev/null
  PID=""
}

# Whether $1 is a script (starts with #!), as the NOTRINO_BENCH_APP seam must be.
sandbox_is_script() {
  [ -f "$1" ] && [ "$(head -c 2 "$1" 2>/dev/null)" = '#!' ]
}
bench_app() {
  local app="${1:-}"
  if [ -n "${NOTRINO_BENCH_APP:-}" ]; then
    if ! sandbox_is_script "$NOTRINO_BENCH_APP" || [ ! -x "$NOTRINO_BENCH_APP" ]; then
      echo "refusing NOTRINO_BENCH_APP=$NOTRINO_BENCH_APP: the seam takes an executable #! script (a fake app) only" >&2
      return 1
    fi
    echo "$NOTRINO_BENCH_APP"
  elif [ "${NOTRINO_BENCH_NO_BUILD:-}" = 1 ]; then
    [ -x "$SANDBOX_ROOT/target/bench/notrino-$app" ] ||
      { echo "no target/bench/notrino-$app to run (NOTRINO_BENCH_NO_BUILD=1)" >&2; return 1; }
    echo "$SANDBOX_ROOT/target/bench/notrino-$app"
  else
    bench_build "$app"
  fi
}
bench_harness() {
  if [ -n "${NOTRINO_BENCH_HARNESS:-}" ]; then
    [ -f "$NOTRINO_BENCH_HARNESS" ] && [ -x "$NOTRINO_BENCH_HARNESS" ] ||
      { echo "refusing NOTRINO_BENCH_HARNESS=$NOTRINO_BENCH_HARNESS: not an executable file" >&2; return 1; }
    echo "$NOTRINO_BENCH_HARNESS"
  elif [ "${NOTRINO_BENCH_NO_BUILD:-}" = 1 ]; then
    [ -x "$SANDBOX_ROOT/target/release/notrino-bench" ] ||
      { echo "no target/release/notrino-bench to run (NOTRINO_BENCH_NO_BUILD=1)" >&2; return 1; }
    echo "$SANDBOX_ROOT/target/release/notrino-bench"
  else
    bench_build_harness
  fi
}
# Builds package $2 (binary $3) as a bench build and moves it to target/bench/notrino-$1. Cargo's output goes to stderr:
# stdout is the path alone. The binary is a new file moved into place, never the old one rewritten: macOS can kill a
# signed binary changed in place (its code signature is cached), and a bench app may still be running the old one. A
# failed copy or move leaves no .new file.
bench_build_pkg() {
  local app="$1" pkg="$2" bin="$3" dest="$SANDBOX_ROOT/target/bench/notrino-$1"
  (cd "$SANDBOX_ROOT" && cargo build -p "$pkg" --release --features bench) >&2 || return 1
  if ! { mkdir -p "$SANDBOX_ROOT/target/bench" &&
    cp "$SANDBOX_ROOT/target/release/$bin" "$dest.new" &&
    mv -f "$dest.new" "$dest"; }; then
    /bin/rm -f "$dest.new"
    return 1
  fi
  echo "$dest"
}
bench_build() {
  case "${1:-}" in
    slint) bench_build_pkg slint notrino notrino ;;
    gpui) bench_build_pkg gpui notrino-gpui notrino-gpui ;;
    *)
      echo "bench_build: no bench build for '${1:-}' (slint, gpui)" >&2
      return 1
      ;;
  esac
}
bench_build_harness() {
  (cd "$SANDBOX_ROOT" && cargo build -p notrino-bench --release) >&2 || return 1
  echo "$SANDBOX_ROOT/target/release/notrino-bench"
}
