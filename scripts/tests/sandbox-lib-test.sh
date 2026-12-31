#!/usr/bin/env bash
# Test scripts/lib/sandbox.sh, scripts/bench.sh and scripts/handcheck.sh with fake apps (sandbox-fake-app.sh beside
# this file, and the ones the cases write) and a fake harness the test writes. It never runs Nōtrino, the harness or
# cargo: the scripts under test are copies in a temp root that has no target/ and no Cargo.toml, run with the three test
# seams (NOTRINO_BENCH_APP, NOTRINO_BENCH_HARNESS, NOTRINO_BENCH_NO_BUILD=1), so no path in them can reach a real
# binary or start a build. Every sandbox is made in a case's own TMPDIR inside the test's temp folder. sandbox_remove is
# handed only fakes inside that temp folder; the account's real paths (/, the home) go only to sandbox_ok, and to a copy
# of the library whose rm is an echo (and that holds no rm at all, else the case stops first).
# An argument runs only the cases whose function name holds it (e.g. `remove`).
set -uo pipefail
ONLY="${1:-}"

ROOT="$(cd "$(dirname "$0")/../.." && pwd -P)"
FAKE_APP="$ROOT/scripts/tests/sandbox-fake-app.sh"
for v in $(env | sed -n 's/^\(NOTRINO_BENCH_[A-Z_]*\)=.*/\1/p'); do unset "$v"; done
unset ROUNDS CYCLES NOTES DRAFT_CHARS APPS FAKE_HARNESS_FAIL

for f in scripts/lib/sandbox.sh scripts/bench.sh scripts/handcheck.sh; do
  if [ ! -f "$ROOT/$f" ]; then
    echo "FAIL: $ROOT/$f does not exist"
    exit 1
  fi
done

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
  case "$1" in *"$ONLY"*) ;; *) return 0 ;; esac
  "$@" || fail "$msg"
}

cleanup() {
  # A fake app or stand-in a broken case left behind: only pids the cases and the fake harness recorded, and only while
  # they still run a file from $TMP.
  local f p
  for f in "$TMP"/c/*/ctl/pids "$TMP/stray-pids"; do
    [ -f "$f" ] || continue
    while read -r p; do
      case "$(ps -o args= -p "$p" 2>/dev/null)" in *"$TMP/"*) kill -KILL "$p" 2>/dev/null ;; esac
    done <"$f"
  done
  /bin/rm -rf "$TMP"
}
trap cleanup EXIT

# The scripts under test, copied without target/ or a Cargo.toml.
copy_root() {
  mkdir -p "$1/scripts/lib" "$1/scripts/smoke" "$1/scripts/tests"
  cp "$ROOT/scripts/bench.sh" "$ROOT/scripts/handcheck.sh" "$1/scripts/"
  cp "$ROOT/scripts/lib/sandbox.sh" "$1/scripts/lib/"
  cp "$ROOT/scripts/smoke/settings.toml.in" "$1/scripts/smoke/"
  cp "$FAKE_APP" "$1/scripts/tests/"
}
R="$TMP/root"
copy_root "$R"
LIB="$R/scripts/lib/sandbox.sh"
. "$LIB"

# One case: its control folder (the fake harness and what it records) and its TMPDIR, where the sandboxes go.
new_case() {
  C="$TMP/c/$1"
  CTL="$C/ctl"
  mkdir -p "$CTL" "$C/tmp"
  SB_TMP="$(cd "$C/tmp" && pwd -P)"
  write_harness
  APP_SEAM="$R/scripts/tests/sandbox-fake-app.sh"
  UNDER_TEST="$R"
  EXTRA=""
  APPS_IN=""
  RC=""
}
# The test's stand-in for notrino-bench.
write_harness() {
  cat >"$CTL/harness" <<'EOF'
#!/bin/bash
# The test's stand-in for notrino-bench: it never posts a key. Each call goes to calls.log beside it; seed also notes
# whether its root was an empty folder, and a measure call records --pid in pids and waits (10 s at most) for that pid's
# ready in --log, as the harness does. FAKE_HARNESS_FAIL=measure fails a measure call.
CTL="$(cd "$(dirname "$0")" && pwd -P)"
arg() {
  local k="$1"
  shift
  while [ $# -gt 1 ]; do
    [ "$1" = "$k" ] && { printf '%s' "$2"; return 0; }
    shift
  done
  return 1
}
echo "$*" >>"$CTL/calls.log"
case "${1:-}" in
  seed)
    root="$(arg --root "$@")"
    [ -d "$root" ] && [ -z "$(ls -A "$root")" ] && echo "seed-root-empty" >>"$CTL/calls.log"
    exit 0
    ;;
  --summary) exit 0 ;;
esac
log="$(arg --log "$@")"
pid="$(arg --pid "$@")"
echo "$pid" >>"$CTL/pids"
i=0
until grep -qF "\"pid\":$pid}" "$log" 2>/dev/null; do
  i=$((i + 1))
  [ $i -lt 100 ] || exit 3
  sleep 0.1
done
[ "${FAKE_HARNESS_FAIL:-}" = measure ] && exit 1
exit 0
EOF
  chmod +x "$CTL/harness"
}

# Runs scripts/$1 of $UNDER_TEST (the rest are its arguments) in the background with the three seams, the case's
# TMPDIR, $EXTRA (NAME=value words) and APPS (when $APPS_IN is set, which may hold spaces); finish waits for it (60 s
# at most) and sets RC.
start() {
  local script="$1"
  shift
  # shellcheck disable=SC2086 # EXTRA is NAME=value words
  env NOTRINO_BENCH_NO_BUILD=1 NOTRINO_BENCH_APP="$APP_SEAM" NOTRINO_BENCH_HARNESS="$CTL/harness" TMPDIR="$C/tmp/" \
    ${APPS_IN:+"APPS=$APPS_IN"} $EXTRA bash "$UNDER_TEST/scripts/$script" "$@" >"$C/out" 2>&1 &
  RUN_PID=$!
}
finish() {
  local i=0
  while kill -0 "$RUN_PID" 2>/dev/null; do
    i=$((i + 1))
    if [ "$i" -eq 600 ]; then
      echo "watchdog: stopped a run after 60 s" >>"$C/out"
      kill "$RUN_PID"
    fi
    sleep 0.1
  done
  wait "$RUN_PID"
  RC=$?
}
run() {
  start "$@"
  finish
}

# Whether $1 is a notrino-bench.XXXXXX folder directly in the case's TMPDIR (a case's ? matches a /, so the rest is
# checked alone).
is_sb_name() {
  case "$1" in "$SB_TMP"/notrino-bench.??????) ;; *) return 1 ;; esac
  case "${1#"$SB_TMP"/}" in */*) return 1 ;; esac
}
# The notrino-bench.* folders in the case's TMPDIR.
n_left() { ls -A "$C/tmp" | grep -c '^notrino-bench\.'; }
none_left() { [ "$(n_left)" -eq 0 ]; }
# No pid the fake harness was handed still runs.
pids_gone() {
  local p
  [ -f "$CTL/pids" ] || return 0
  while read -r p; do kill -0 "$p" 2>/dev/null && return 1; done <"$CTL/pids"
  return 0
}
calls() { cat "$CTL/calls.log" 2>/dev/null; }
# grep on calls.log itself: a grep -q at the end of a pipe could fail the pipe (pipefail) when it stops reading early.
calls_grep() { grep "$@" "$CTL/calls.log" 2>/dev/null; }
show() {
  echo "--- out (exit ${RC:-none})"
  tail -n 30 "$C/out" 2>/dev/null
  echo "--- calls"
  calls
  echo "--- left in TMPDIR"
  ls -A "$C/tmp"
}
# Waits (10 s at most) for the command $1 to succeed.
wait_for() { local i=0; until eval "$1"; do i=$((i + 1)); [ $i -lt 100 ] || return 1; sleep 0.1; done; }

# --- the library ---
make() {
  local ok=0 st d
  new_case make
  TMPDIR="$C/tmp/" sandbox_make || { echo "sandbox_make: $SANDBOX_WHY"; return 1; }
  st="$S/home/Library/Application Support/Notrino/settings.toml"
  sandbox_ok "$S" || { echo "sandbox_ok refuses $S: $SANDBOX_WHY"; ok=1; }
  is_sb_name "$S" || { echo "S=$S isn't a notrino-bench.XXXXXX folder in $SB_TMP"; ok=1; }
  for d in home tmp trash notes; do [ -d "$S/$d" ] || { echo "no $d folder"; ok=1; }; done
  [ -f "$st" ] || { echo "no $st"; ok=1; }
  grep -qxF "root = \"$S/notes\"" "$st" || { echo "the settings' root isn't $S/notes"; ok=1; }
  grep -qxF 'hotkey = ""' "$st" && grep -qxF 'hotkey_screenshot = ""' "$st" || { echo "a hotkey isn't \"\""; ok=1; }
  [ "$(grep -v '^root = ' "$st")" = "$(grep -v '^root = ' "$R/scripts/smoke/settings.toml.in")" ] ||
    { echo "the settings aren't the smoke run's"; ok=1; }
  [ -z "$(ls -A "$S/notes")" ] || { echo "the notes folder isn't empty"; ok=1; }
  [ "$TRACE" = "$S/home/Library/Logs/jot-spike/notrino.jsonl" ] || { echo "TRACE is $TRACE"; ok=1; }
  sandbox_remove
  return $ok
}
refuses() {
  local ok=0 p
  new_case refuses
  mkdir -p "$SB_TMP/notrino-bench.real" "$SB_TMP/elsewhere"
  ln -s "$SB_TMP/elsewhere" "$SB_TMP/notrino-bench.link"
  : >"$SB_TMP/notrino-bench.file"
  for p in "" / /private/tmp /private/var/folders "$HOME" /private/tmp/other.abc notrino-bench.abc "$SB_TMP" \
    "$SB_TMP/elsewhere" "$SB_TMP/notrino-bench.link" "$SB_TMP/notrino-bench.file" "$SB_TMP/notrino-bench.missing" \
    "$SB_TMP/notrino-bench.real/" "$SB_TMP/elsewhere/../notrino-bench.real" "$SB_TMP/notrino-bench.real/.."; do
    if sandbox_ok "$p"; then
      echo "sandbox_ok takes '$p'"
      ok=1
    fi
  done
  # Outside the temp folders the text alone refuses, before anything is looked at on disk.
  for p in /opt/notrino-bench.abc "$HOME/notrino-bench.abc"; do
    if sandbox_ok "$p" || case "$SANDBOX_WHY" in *"isn't strictly below"*) false ;; *) true ;; esac; then
      echo "sandbox_ok on '$p': ${SANDBOX_WHY:-taken}"
      ok=1
    fi
  done
  sandbox_ok "$SB_TMP/notrino-bench.real" || { echo "sandbox_ok refuses a good one: $SANDBOX_WHY"; ok=1; }
  return $ok
}
# sandbox_remove of library $1 with S set to $2 (unset for --unset), in a child bash under set -u; what it printed goes
# to stdout and stderr, its status is the child's.
remove_with() {
  /bin/bash -uc '. "$1" || exit 90; if [ "$2" = --unset ]; then unset S; else S="$2"; fi; sandbox_remove' _ "$1" "$2"
}
# sandbox_remove is handed only fakes inside the test's own temp folder: a stand-in home and a scratch folder (each
# holding a file), the case's TMPDIR itself, a notrino-bench.* link to the scratch folder and notrino-bench.x/.. (the
# TMPDIR again). Each is refused with "not removing", and each is still there.
remove_guard() {
  local ok=0 v rc f
  new_case remove_guard
  mkdir -p "$SB_TMP/home" "$SB_TMP/scratch" "$SB_TMP/notrino-bench.x" &&
    echo keep >"$SB_TMP/home/file" && echo keep >"$SB_TMP/scratch/file" || return 1
  ln -s "$SB_TMP/scratch" "$SB_TMP/notrino-bench.link"
  for v in --unset "" "$SB_TMP" "$SB_TMP/home" "$SB_TMP/scratch" "$SB_TMP/notrino-bench.link" \
    "$SB_TMP/notrino-bench.x/.."; do
    remove_with "$LIB" "$v" >"$C/err" 2>&1
    rc=$?
    if [ $rc -eq 0 ] || ! grep -q 'not removing' "$C/err"; then
      echo "sandbox_remove with S='$v': exit $rc: $(cat "$C/err")"
      ok=1
    fi
  done
  for f in home/file scratch/file; do [ -f "$SB_TMP/$f" ] || { echo "$SB_TMP/$f is gone"; ok=1; }; done
  [ -L "$SB_TMP/notrino-bench.link" ] && [ -d "$SB_TMP/notrino-bench.x" ] || { echo "a fake folder is gone"; ok=1; }
  return $ok
}
# The account's real paths reach sandbox_remove only in a copy of the library whose `/bin/rm -rf` is `echo WOULD-REMOVE`
# (a recorder). The copy must hold the recorder and no rm at all, else the case stops before handing it anything. As a
# control, a real sandbox is recorded (and stays); for the real paths nothing is recorded, and each is refused.
remove_guard_recorder() {
  local ok=0 v rc sb rec
  new_case remove_guard_recorder
  rec="$C/rec/scripts/lib/sandbox.sh"
  mkdir -p "$C/rec/scripts/lib"
  sed 's#/bin/rm -rf#echo WOULD-REMOVE#' "$LIB" >"$rec"
  if ! grep -qF 'echo WOULD-REMOVE "$S"' "$rec" ||
    /bin/bash -c '. "$1" && declare -f sandbox_remove' _ "$rec" | grep -nE '(^|[^A-Za-z_-])(/bin/)?rm[[:space:]]'; then
    echo "the recorder copy has no recorder or sandbox_remove still holds an rm: nothing handed to it"
    return 1
  fi
  TMPDIR="$C/tmp/" sandbox_make || { echo "sandbox_make: $SANDBOX_WHY"; return 1; }
  sb="$S"
  remove_with "$rec" "$sb" >"$C/err" 2>&1
  grep -qxF "WOULD-REMOVE $sb" "$C/err" && [ -d "$sb" ] ||
    { echo "the recorder didn't record the control sandbox: $(cat "$C/err")"; ok=1; }
  for v in / "$HOME" "$HOME/" /private/tmp /private/var/folders "$TMP"; do
    remove_with "$rec" "$v" >"$C/err" 2>&1
    rc=$?
    if [ $rc -eq 0 ] || grep -q WOULD-REMOVE "$C/err" || ! grep -q 'not removing' "$C/err"; then
      echo "sandbox_remove with S='$v': exit $rc: $(cat "$C/err")"
      ok=1
    fi
  done
  S="$sb"
  sandbox_remove
  return $ok
}
remove() {
  local s
  new_case remove
  TMPDIR="$C/tmp/" sandbox_make || { echo "sandbox_make: $SANDBOX_WHY"; return 1; }
  s="$S"
  echo note >"$S/notes/a.md"
  sandbox_remove || { echo "sandbox_remove failed for $s"; return 1; }
  [ ! -e "$s" ] || { echo "$s is still there"; return 1; }
}
launch_env() {
  local ok=0 rc p kv want got
  new_case launch_env
  TMPDIR="$C/tmp/" sandbox_make || { echo "sandbox_make: $SANDBOX_WHY"; return 1; }
  cd "$R" || return 1
  sandbox_launch scripts/tests/sandbox-fake-app.sh
  rc=$?
  cd "$ROOT" || return 1
  p="$PID"
  [ -n "$p" ] && echo "$p" >>"$TMP/stray-pids"
  [ $rc -eq 0 ] && [ -n "$p" ] && kill -0 "$p" 2>/dev/null || { echo "no live PID (rc $rc): $SANDBOX_WHY"; ok=1; }
  wait_for '[ -s "$S/env.txt" ] && grep -qF "\"pid\":$p}" "$TRACE" 2>/dev/null' ||
    { echo "no env.txt or no ready naming $p in $TRACE"; ok=1; }
  kill -0 "$p" 2>/dev/null || { echo "the fake app isn't running"; ok=1; }
  want="$(printf '%s\n' CFFIXED_USER_HOME HOME MallocLargeCache NOTRINO_SANDBOX NOTRINO_TRACE NOTRINO_TRASH_DIR PATH \
    PWD SHLVL TMPDIR _ | sort)"
  got="$(sed 's/=.*//' "$S/env.txt" | sort)"
  [ "$got" = "$want" ] || { echo "env.txt names: $(echo $got)"; ok=1; }
  for kv in "HOME=$S/home" "CFFIXED_USER_HOME=$S/home" "TMPDIR=$S/tmp" "PATH=/usr/bin:/bin" "NOTRINO_TRACE=1" \
    "NOTRINO_SANDBOX=$S" "NOTRINO_TRASH_DIR=$S/trash" "MallocLargeCache=0" "PWD=$S"; do
    grep -qxF "$kv" "$S/env.txt" || { echo "env.txt has no $kv"; ok=1; }
  done
  [ -f "$S/app-output.log" ] || { echo "no app-output.log"; ok=1; }
  sandbox_stop
  if kill -0 "$p" 2>/dev/null; then echo "sandbox_stop left $p running"; ok=1; fi
  [ -z "$PID" ] || { echo "PID is still $PID"; ok=1; }
  sandbox_remove
  return $ok
}

# --- bench.sh ---
bench_run() {
  local ok=0 id p
  new_case bench_run
  EXTRA="ROUNDS=1"
  run bench.sh
  [ "$RC" -eq 0 ] || { echo "exit $RC"; ok=1; }
  none_left || { echo "a sandbox is left"; ok=1; }
  pids_gone || { echo "the fake app still runs"; ok=1; }
  # The long draft: --draft-chars reaches the seed call and the measure call, 18000 unless DRAFT_CHARS says otherwise.
  calls_grep -qE "^seed --root $SB_TMP/notrino-bench\.[A-Za-z0-9]{6}/notes --notes 2000 --draft-chars 18000\$" &&
    calls_grep -qx seed-root-empty || { echo "no seed of the sandbox's empty notes folder with the long draft"; ok=1; }
  calls_grep -qE "^--stack slint --log $SB_TMP/notrino-bench\.[A-Za-z0-9]{6}/home/Library/Logs/jot-spike/notrino\.jsonl --pid [0-9]+ --results target/bench/results\.jsonl --cycles 20 --draft-chars 18000 --run-id [0-9]{8}-[0-9]{6} --round 1\$" ||
    { echo "no measure call as expected"; ok=1; }
  id="$(calls | sed -n 's/^--stack .* --run-id \([^ ]*\) --round 1$/\1/p')"
  calls_grep -qxF -- "--summary --run-id $id --results target/bench/results.jsonl" ||
    { echo "no summary of run $id from target/bench/results.jsonl"; ok=1; }
  [ "$(calls_grep -c .)" -eq 4 ] || { echo "not 4 lines in calls.log"; ok=1; }
  p="$(head -n 1 "$CTL/pids" 2>/dev/null)"
  grep -qF "\"pid\":$p}" "$R/target/bench/logs/$id-slint-r1.jsonl" 2>/dev/null ||
    { echo "no trace copy at target/bench/logs/$id-slint-r1.jsonl"; ok=1; }
  [ $ok -eq 0 ] || show
  return $ok
}
# APPS="slint gpui": the rounds interleave the two apps, each measured under its own label.
bench_run_gpui() {
  local ok=0 id
  new_case bench_run_gpui
  EXTRA="ROUNDS=1"
  APPS_IN="slint gpui"
  run bench.sh
  [ "$RC" -eq 0 ] || { echo "exit $RC"; ok=1; }
  none_left || { echo "a sandbox is left"; ok=1; }
  pids_gone || { echo "a fake app still runs"; ok=1; }
  [ "$(calls_grep -c '^--stack slint ')" -eq 1 ] && [ "$(calls_grep -c '^--stack gpui ')" -eq 1 ] &&
    [ "$(calls_grep -c '^--stack ')" -eq 2 ] || { echo "not one measure call per app"; ok=1; }
  [ "$(calls_grep -n '^--stack ' | sed 's/^\([0-9]*\):--stack \([a-z]*\) .*/\2/' | tr '\n' ' ')" = "slint gpui " ] ||
    { echo "the apps weren't measured in order"; ok=1; }
  id="$(calls | sed -n 's/^--stack slint .* --run-id \([^ ]*\) --round 1$/\1/p')"
  calls_grep -qxF -- "--summary --run-id $id --results target/bench/results.jsonl" ||
    { echo "no summary of run $id"; ok=1; }
  [ -f "$R/target/bench/logs/$id-slint-r1.jsonl" ] && [ -f "$R/target/bench/logs/$id-gpui-r1.jsonl" ] ||
    { echo "no trace copy for each app"; ok=1; }
  [ "$(calls_grep -c '^seed ')" -eq 2 ] && [ "$(calls_grep -c '^--summary ')" -eq 1 ] || { echo "not 2 seeds, 1 summary"; ok=1; }
  [ $ok -eq 0 ] || show
  return $ok
}
# DRAFT_CHARS sets the long draft's length in both calls; one that isn't a whole number of 1 or more is refused before
# a sandbox is made.
bench_draft_chars() {
  local ok=0 bad
  new_case bench_draft_chars
  EXTRA="ROUNDS=1 DRAFT_CHARS=600"
  run bench.sh
  [ "$RC" -eq 0 ] && calls_grep -qE '^seed --root .* --notes 2000 --draft-chars 600$' &&
    calls_grep -qE '^--stack slint .* --draft-chars 600 --run-id ' || { echo "DRAFT_CHARS=600 didn't reach both calls"; ok=1; }
  for bad in 0 -1 12x; do
    : >"$CTL/calls.log"
    EXTRA="ROUNDS=1 DRAFT_CHARS=$bad"
    run bench.sh
    [ "$RC" -eq 2 ] && grep -qF "DRAFT_CHARS must be a whole number" "$C/out" && [ -z "$(calls)" ] && none_left ||
      { echo "DRAFT_CHARS=$bad:"; show; ok=1; }
  done
  [ $ok -eq 0 ] || show
  return $ok
}
# The bench run never gives the app the hand check's opt-in.
bench_env_lacks_handcheck() {
  new_case bench_env_lacks_handcheck
  printf '#!/bin/bash\nenv >"%s"\nexec "%s"\n' "$CTL/env.copy" "$R/scripts/tests/sandbox-fake-app.sh" >"$CTL/env-app"
  chmod +x "$CTL/env-app"
  APP_SEAM="$CTL/env-app"
  EXTRA="ROUNDS=1 SANDBOX_HANDCHECK=1 NOTRINO_SANDBOX_HANDCHECK=1"
  run bench.sh
  [ "$RC" -eq 0 ] && [ -s "$CTL/env.copy" ] && grep -q '^NOTRINO_SANDBOX=' "$CTL/env.copy" &&
    ! grep -q HANDCHECK "$CTL/env.copy" || { show; cat "$CTL/env.copy" 2>/dev/null; return 1; }
}
bench_harness_fails() {
  new_case bench_harness_fails
  EXTRA="ROUNDS=2 FAKE_HARNESS_FAIL=measure"
  run bench.sh
  [ "$RC" -eq 1 ] && none_left && pids_gone && [ "$(calls_grep -c '^--stack ')" -eq 1 ] &&
    ! calls_grep -q '^--summary' || { show; return 1; }
}
bench_refuses_running() {
  local root sp ok=0
  new_case bench_refuses_running
  root="$C/root"
  copy_root "$root"
  mkdir -p "$root/target/bench"
  # A stand-in for an earlier run's app: a copy of sleep (signed again, so a system binary's launch rules don't stop it).
  cp /bin/sleep "$root/target/bench/stand-in" && codesign -f -s - "$root/target/bench/stand-in" 2>/dev/null
  "$root/target/bench/stand-in" 60 &
  sp=$!
  echo "$sp" >>"$TMP/stray-pids"
  sleep 0.3
  kill -0 "$sp" 2>/dev/null || { echo "can't start the stand-in"; return 1; }
  UNDER_TEST="$root"
  run bench.sh
  kill "$sp" 2>/dev/null
  wait "$sp" 2>/dev/null
  [ "$RC" -ne 0 ] && grep -qF "pid $sp " "$C/out" && none_left && [ -z "$(calls)" ] || { show; ok=1; }
  return $ok
}
seam_refuses_binary() {
  local ok=0 s
  new_case seam_refuses_binary
  cp /usr/bin/true "$CTL/app"
  APP_SEAM="$CTL/app"
  for s in bench.sh handcheck.sh; do
    run "$s"
    [ "$RC" -ne 0 ] && grep -qF "refusing NOTRINO_BENCH_APP" "$C/out" && none_left && [ -z "$(calls)" ] ||
      { echo "$s:"; show; ok=1; }
  done
  return $ok
}
# bench_build in a copy root, with a fake cargo first on a PATH that leaves out the real one: the second build moves a
# new target/bench/notrino-slint into place rather than rewriting the first in place, as a hard link to the first shows.
bench_build_replaces() {
  local ok=0 root out
  new_case bench_build_replaces
  root="$C/root"
  copy_root "$root"
  mkdir -p "$CTL/bin"
  cat >"$CTL/bin/cargo" <<'EOF'
#!/bin/bash
# The test's stand-in for cargo: records its arguments and "builds" target/release/notrino as a numbered text file.
LOG="$(cd "$(dirname "$0")/.." && pwd -P)/cargo.log"
echo "$*" >>"$LOG"
mkdir -p target/release && printf 'build %s\n' "$(grep -c . "$LOG")" >target/release/notrino && chmod +x target/release/notrino
EOF
  chmod +x "$CTL/bin/cargo"
  out="$(fake_cargo_build "$root")" && [ "$out" = "$root/target/bench/notrino-slint" ] ||
    { echo "first build: '$out' $(cat "$C/err")"; return 1; }
  ln "$root/target/bench/notrino-slint" "$C/first"
  out="$(fake_cargo_build "$root")" || { echo "second build: $(cat "$C/err")"; return 1; }
  [ "$(cat "$C/first")" = "build 1" ] || { echo "the first binary was rewritten in place"; ok=1; }
  [ "$(cat "$root/target/bench/notrino-slint")" = "build 2" ] || { echo "the second build isn't in place"; ok=1; }
  [ -x "$root/target/bench/notrino-slint" ] || { echo "the bench binary isn't executable"; ok=1; }
  [ "$(ls -A "$root/target/bench")" = notrino-slint ] || { echo "target/bench holds $(ls -A "$root/target/bench")"; ok=1; }
  [ "$(sort -u "$CTL/cargo.log")" = "build -p notrino --release --features bench" ] ||
    { echo "cargo was asked: $(cat "$CTL/cargo.log")"; ok=1; }
  return $ok
}
# bench_build gpui: cargo is asked for notrino-gpui's bench build, a new target/bench/notrino-gpui is moved into place,
# a copy that fails leaves no .new file, and an app that has no bench build is refused with both names.
bench_build_gpui() {
  local ok=0 root out
  new_case bench_build_gpui
  root="$C/root"
  copy_root "$root"
  mkdir -p "$CTL/bin"
  cat >"$CTL/bin/cargo" <<'EOF'
#!/bin/bash
LOG="$(cd "$(dirname "$0")/.." && pwd -P)/cargo.log"
echo "$*" >>"$LOG"
mkdir -p target/release && printf 'build %s\n' "$(grep -c . "$LOG")" >target/release/notrino-gpui && chmod +x target/release/notrino-gpui
EOF
  chmod +x "$CTL/bin/cargo"
  out="$(fake_cargo_build "$root" gpui)" && [ "$out" = "$root/target/bench/notrino-gpui" ] ||
    { echo "first build: '$out' $(cat "$C/err")"; return 1; }
  ln "$root/target/bench/notrino-gpui" "$C/first"
  out="$(fake_cargo_build "$root" gpui)" || { echo "second build: $(cat "$C/err")"; return 1; }
  [ "$(cat "$C/first")" = "build 1" ] && [ "$(cat "$root/target/bench/notrino-gpui")" = "build 2" ] ||
    { echo "the second build isn't a new file in place"; ok=1; }
  [ "$(ls -A "$root/target/bench")" = notrino-gpui ] || { echo "target/bench holds $(ls -A "$root/target/bench")"; ok=1; }
  [ "$(sort -u "$CTL/cargo.log")" = "build -p notrino-gpui --release --features bench" ] ||
    { echo "cargo was asked: $(cat "$CTL/cargo.log")"; ok=1; }
  # A cargo that builds nothing: the copy fails, and no .new file stays.
  /bin/rm -rf "$root/target"
  printf '#!/bin/bash\nmkdir -p target/release target/bench\n: >target/bench/notrino-gpui.new\n' >"$CTL/bin/cargo"
  if fake_cargo_build "$root" gpui >/dev/null; then echo "a missing build output was taken"; ok=1; fi
  [ -z "$(ls -A "$root/target/bench" 2>/dev/null)" ] || { echo "a failed copy left $(ls -A "$root/target/bench")"; ok=1; }
  fake_cargo_build "$root" nope >/dev/null
  grep -qF "slint" "$C/err" && grep -qF "gpui" "$C/err" || { echo "the unknown-app error says: $(cat "$C/err")"; ok=1; }
  return $ok
}
fake_cargo_build() {
  PATH="$CTL/bin:/usr/bin:/bin" /bin/bash -c '. "$1" && bench_build "$2"' _ "$1/scripts/lib/sandbox.sh" "${2:-slint}" 2>"$C/err"
}

# --- handcheck.sh ---
handcheck_run() {
  local ok=0 kept
  new_case handcheck_run
  printf '#!/bin/bash\nexit 0\n' >"$CTL/quick-app"
  chmod +x "$CTL/quick-app"
  APP_SEAM="$CTL/quick-app"
  run handcheck.sh
  [ "$RC" -eq 0 ] && none_left &&
    grep -qxF "Press Ctrl+Opt+Cmd+J to open the panel. Quit Nōtrino from its menu-bar icon to finish." "$C/out" &&
    calls_grep -qE "^seed --root $SB_TMP/notrino-bench\.[A-Za-z0-9]{6}/notes --notes 2000\$" &&
    calls_grep -qx seed-root-empty || { show; ok=1; }
  : >"$CTL/calls.log"
  run handcheck.sh --keep
  kept="$(sed -n 's/^handcheck: kept the sandbox //p' "$C/out")"
  [ "$RC" -eq 0 ] || { show; ok=1; }
  # Only a path that passed the checks (a notrino-bench.XXXXXX folder directly in the case's own TMPDIR, there) is handed
  # to sandbox_remove.
  if is_sb_name "$kept" && [ -d "$kept" ]; then
    S="$kept"
    sandbox_remove || { echo "sandbox_remove refused the kept sandbox"; ok=1; }
    S=""
    [ ! -e "$kept" ] || { echo "the kept sandbox is still there"; ok=1; }
  else
    echo "--keep printed no sandbox folder in $SB_TMP: '$kept'"
    ok=1
  fi
  return $ok
}
# The case's app: it copies its settings and its env and exits at once.
copy_app() {
  printf '#!/bin/bash\ncp "$HOME/Library/Application Support/Notrino/settings.toml" "%s"\nenv >"%s"\nexit 0\n' \
    "$CTL/settings.copy" "$CTL/env.copy" >"$CTL/copy-app"
  chmod +x "$CTL/copy-app"
  APP_SEAM="$CTL/copy-app"
}
# --behavior rewrites the sandbox settings' window_behavior line.
handcheck_gpui_behavior() {
  local ok=0 st
  new_case handcheck_gpui_behavior
  copy_app
  st="$CTL/settings.copy"
  run handcheck.sh gpui --behavior always_on_top
  [ "$RC" -eq 0 ] && none_left && grep -qxF 'window_behavior = "always_on_top"' "$st" &&
    [ "$(grep -c '^window_behavior' "$st")" -eq 1 ] || { echo "always_on_top:"; show; ok=1; }
  # The hand check, and only it, opts in to hide_on_click_away.
  grep -qxF 'NOTRINO_SANDBOX_HANDCHECK=1' "$CTL/env.copy" || { echo "no NOTRINO_SANDBOX_HANDCHECK=1 in the app's env"; ok=1; }
  # The rest of the settings are the template's.
  [ "$(grep -v '^\(root\|window_behavior\) = ' "$st")" = "$(grep -v '^\(root\|window_behavior\) = ' "$R/scripts/smoke/settings.toml.in")" ] ||
    { echo "the other settings changed"; ok=1; }
  rm -f "$st"
  # Without --behavior: the template's own normal.
  run handcheck.sh gpui
  [ "$RC" -eq 0 ] && grep -qxF 'window_behavior = "normal"' "$st" || { echo "default:"; show; ok=1; }
  # An unknown value, or none, never starts the app.
  : >"$CTL/calls.log"
  run handcheck.sh gpui --behavior sideways
  [ "$RC" -eq 2 ] && none_left && [ -z "$(calls)" ] || { echo "sideways:"; show; ok=1; }
  run handcheck.sh --behavior
  [ "$RC" -eq 2 ] && none_left && [ -z "$(calls)" ] || { echo "no value:"; show; ok=1; }
  return $ok
}
# The look went (G1: styled stays): --look is refused like any unknown flag, and starts nothing.
handcheck_no_look() {
  local ok=0 look
  new_case handcheck_no_look
  copy_app
  : >"$CTL/calls.log"
  for look in plain styled; do
    run handcheck.sh gpui --look "$look"
    [ "$RC" -eq 2 ] && none_left && [ -z "$(calls)" ] || { echo "$look:"; show; ok=1; }
  done
  grep -q -- '--look' "$C/out" && { echo "the usage still offers --look"; show; ok=1; }
  return $ok
}
# --opacity adds [appearance] to the sandbox's settings, after the template's own.
handcheck_opacity() {
  local ok=0 st bad
  new_case handcheck_opacity
  copy_app
  st="$CTL/settings.copy"
  run handcheck.sh gpui --opacity 70 --behavior always_on_top
  [ "$RC" -eq 0 ] && none_left && [ "$(tail -n 2 "$st")" = '[appearance]
opacity = 70' ] && [ "$(grep -c '^\[' "$st")" -eq 1 ] || { echo "70:"; show; ok=1; }
  grep -qxF 'window_behavior = "always_on_top"' "$st" || { echo "--behavior beside it was lost"; ok=1; }
  [ "$(sed '/^$/,$d' "$st" | grep -v '^\(root\|window_behavior\) = ')" = "$(grep -v '^\(root\|window_behavior\) = ' "$R/scripts/smoke/settings.toml.in")" ] ||
    { echo "the other settings changed"; ok=1; }
  run handcheck.sh --opacity 100
  grep -qxF 'opacity = 100' "$st" || { echo "100:"; show; ok=1; }
  run handcheck.sh gpui
  [ "$RC" -eq 0 ] && ! grep -q '^\[\|^opacity' "$st" || { echo "default:"; show; ok=1; }
  # The setting's own range.
  : >"$CTL/calls.log"
  for bad in 20 49 101 070 7x ""; do
    run handcheck.sh gpui --opacity "$bad"
    [ "$RC" -eq 2 ] && none_left && [ -z "$(calls)" ] || { echo "'$bad':"; show; ok=1; }
  done
  run handcheck.sh --opacity
  [ "$RC" -eq 2 ] && none_left && [ -z "$(calls)" ] || { echo "no value:"; show; ok=1; }
  return $ok
}
handcheck_app_fails() {
  new_case handcheck_app_fails
  printf '#!/bin/bash\necho "notrino sandbox: refusing: a test" >&2\nexit 78\n' >"$CTL/bad-app"
  chmod +x "$CTL/bad-app"
  APP_SEAM="$CTL/bad-app"
  run handcheck.sh
  [ "$RC" -eq 1 ] && grep -qF "notrino sandbox: refusing: a test" "$C/out" && none_left || { show; return 1; }
}
handcheck_interrupt() {
  local sb p
  new_case handcheck_interrupt
  start handcheck.sh
  wait_for 'sb="$(ls -d "$SB_TMP"/notrino-bench.* 2>/dev/null | head -n 1)"; [ -n "$sb" ] && grep -qF "\"ev\":\"ready\"" "$sb/home/Library/Logs/jot-spike/notrino.jsonl" 2>/dev/null' ||
    { kill "$RUN_PID"; finish; echo "the fake app never got ready"; show; return 1; }
  p="$(sed -n 's/.*"pid":\([0-9][0-9]*\)}.*/\1/p' "$sb/home/Library/Logs/jot-spike/notrino.jsonl" | head -n 1)"
  echo "$p" >>"$CTL/pids"
  kill -TERM "$RUN_PID"
  finish
  [ "$RC" -ne 0 ] && pids_gone && none_left || { show; return 1; }
}

# --- handcheck.ps1 (parse-checked in CI on Windows) ---
ps1_settings_match() {
  local ps1="$ROOT/scripts/handcheck.ps1" got
  [ -f "$ps1" ] || { echo "no $ps1"; return 1; }
  got="$(tr -d '\r' <"$ps1" | sed -n "/^\$SettingsTemplate = @'\$/,/^'@\$/p" | sed '1d;$d')"
  [ -n "$got" ] && [ "$got" = "$(cat "$ROOT/scripts/smoke/settings.toml.in")" ] ||
    { echo "handcheck.ps1's settings aren't scripts/smoke/settings.toml.in's"; return 1; }
  # Windows PowerShell 5.1 reads a script without a BOM as ANSI: ASCII only.
  [ "$(LC_ALL=C tr -d '\000-\177' <"$ps1" | wc -c | tr -d ' ')" -eq 0 ] || { echo "handcheck.ps1 isn't ASCII"; return 1; }
  grep -qF 'Press Ctrl+Alt+Shift+J to open the panel.' "$ps1" || { echo "no Press line"; return 1; }
  grep -qF "[string]\$Behavior = 'hide_on_click_away'" "$ps1" && grep -qF "'--stack', 'gpui'" "$ps1" ||
    { echo "handcheck.ps1 lost -Behavior or the -Bench call"; return 1; }
  # -Bench seeds the long draft and measures it, 18000 characters; the hand check seeds notes alone.
  [ "$(grep -c '^\$DraftChars = 18000$' "$ps1")" -eq 1 ] && grep -qF "'--draft-chars', \"\$DraftChars\"" "$ps1" &&
    grep -qF 'Initialize-Notes $sb $DraftChars' "$ps1" && grep -qF 'Initialize-Notes $sb 0' "$ps1" ||
    { echo "handcheck.ps1's -Bench doesn't seed and measure the long draft"; return 1; }
  ! grep -qF '$Look' "$ps1" || { echo "handcheck.ps1 still has -Look"; return 1; }
  # A $name: inside double quotes reads as a drive-qualified variable (a parse error); -Bench never opts in.
  ! grep -nE '"[^"]*\$[A-Za-z_][A-Za-z0-9_]*:[^"]*"' "$ps1" && grep -qF 'Start-App $sb $false' "$ps1" ||
    { echo "handcheck.ps1 has a \$name: in a string, or -Bench doesn't start the app without the opt-in"; return 1; }
}

check "make: a sandbox with the four folders and the smoke run's settings" make
check "refuses: sandbox_ok refuses what isn't a notrino-bench.* folder of its own in a temp folder" refuses
check "remove_guard: sandbox_remove removes nothing it doesn't own" remove_guard
check "remove_guard_recorder: the account's real paths are refused, and nothing is recorded" remove_guard_recorder
check "remove: sandbox_remove deletes the sandbox" remove
check "launch_env: the app gets only the sandbox's env" launch_env
check "bench_run: a round with the fakes leaves no sandbox and no app" bench_run
check "bench_run_gpui: APPS=\"slint gpui\" measures each app once per round" bench_run_gpui
check "bench_draft_chars: DRAFT_CHARS reaches the seed and the measure call; a bad one is refused" bench_draft_chars
check "bench_env_lacks_handcheck: the bench run never opts in to hide_on_click_away" bench_env_lacks_handcheck
check "bench_harness_fails: a failed round stops the run and cleans up" bench_harness_fails
check "bench_refuses_running: no run while an app from target/bench runs" bench_refuses_running
check "seam_refuses_binary: NOTRINO_BENCH_APP must be a script" seam_refuses_binary
check "bench_build_replaces: a new bench binary replaces the old one, never rewrites it" bench_build_replaces
check "bench_build_gpui: the GPUI bench build is cargo's, moved into place; a failed copy leaves no .new" bench_build_gpui
check "handcheck_run: the hand check waits, then removes or keeps the sandbox" handcheck_run
check "handcheck_gpui_behavior: --behavior sets the window behavior; an unknown one is refused" handcheck_gpui_behavior
check "handcheck_no_look: --look is gone, refused, and the usage doesn't offer it" handcheck_no_look
check "handcheck_opacity: --opacity is the panel's opacity in the settings, 50 to 100" handcheck_opacity
check "handcheck_app_fails: an app that fails is reported and the sandbox removed" handcheck_app_fails
check "handcheck_interrupt: a TERM stops the app and removes the sandbox" handcheck_interrupt
check "ps1_settings_match: handcheck.ps1 writes the smoke run's settings" ps1_settings_match

[ $fails -eq 0 ] && { echo "PASS"; exit 0; }
echo "$fails failure(s)"
exit 1
