#!/bin/bash
# A stand-in for Nōtrino in scripts/tests/smoke-script-test.sh. It is never the real app and never puts a window on
# screen. The test copies it into a control folder; `app.ctl` there (sourced, FAKE_* variables) says how it behaves,
# and the fake driver leaves the keys and quits it is sent in `inbox.<pid>` there. It writes what the app writes: the
# guard's stderr line, the trace, the log (FAKE_LOG; by default the lines the GPUI app logs once its fonts are picked
# and its menu-bar icon is built), the instance lock, notes and drafts. What the panel shows for the fake driver's
# labels and value is `ui.<pid>` (its elements, a line each) and `buffer.<pid>` (the editor's text) there: a blank
# editor, with Restore draft (↺) while there are drafts; Recent (⌥↑, the newest note's row); a note open for editing
# (Return on that row); the delete prompt (its trash button, Delete, or ⇧⌘⌫); a delete (Return in the prompt: a blank
# new note, the footer line and Undo); and Undo. Close hides. Started while another fake holds the instance lock, it is a
# second launch: it hands off and exits.
CTL="$(cd "$(dirname "$0")" && pwd -P)"
[ -f "$CTL/app.ctl" ] && . "$CTL/app.ctl"
ME=$$
TRACE="$HOME/Library/Logs/jot-spike/notrino.jsonl"
SUPPORT="$HOME/Library/Application Support/Notrino"
INBOX="$CTL/inbox.$ME"

ev() { printf '{"stack":"notrino","ev":"%s","t_us":%s000000%s}\n' "$1" "$(date +%s)" "${2:-}" >>"$TRACE"; }

# What it was given, for the test to look at.
echo "$ME" >>"$CTL/launched"
basename "$0" >"$CTL/bin.$ME"
env >"$CTL/env.$ME"
pwd -P >"$CTL/cwd.$ME"
cp "$SUPPORT/settings.toml" "$CTL/settings.$ME" 2>/dev/null
(cd "$NOTRINO_SANDBOX/notes" 2>/dev/null && find . -type f | sort) >"$CTL/notes.$ME"

if [ -n "${FAKE_EXIT:-}" ]; then
  echo "notrino sandbox: refusing: x" >&2
  exit "$FAKE_EXIT"
fi
mkdir -p "$(dirname "$TRACE")" "$SUPPORT"
# A second launch: the instance lock names another live pid. It hands off and exits as the app does, with a log line
# and FAKE_AGAIN_EXIT (0); FAKE_AGAIN_TAKES_LOCK writes its own pid to the lock first; FAKE_AGAIN_HANG stays up.
held="$(tr -d ' \t\n' <"$SUPPORT/instance.lock" 2>/dev/null)"
if [ -n "$held" ] && [ "$held" != "$ME" ] && kill -0 "$held" 2>/dev/null; then
  [ -n "${FAKE_AGAIN_TAKES_LOCK:-}" ] && printf '%s' "$ME" >"$SUPPORT/instance.lock"
  mkdir -p "$HOME/Library/Logs/Notrino"
  echo "INFO notrino: Nōtrino is already running (pid $held); handed off to it" >>"$HOME/Library/Logs/Notrino/notrino.log"
  [ -n "${FAKE_AGAIN_HANG:-}" ] && exec sleep "${FAKE_MAX_LIFE:-90}"
  exit "${FAKE_AGAIN_EXIT:-0}"
fi
[ -n "${FAKE_OPEN_AT_LAUNCH:-}" ] && exec 3<"$FAKE_OPEN_AT_LAUNCH"
[ -n "${FAKE_WRITE_AT_LAUNCH:-}" ] && exec 5>>"$FAKE_WRITE_AT_LAUNCH"
if [ -z "${FAKE_NO_SANDBOX_ON:-}" ]; then
  echo "notrino sandbox: on ${FAKE_SANDBOX_DIR:-$NOTRINO_SANDBOX}" >&2
  ev sandbox-on ",\"dir\":\"${FAKE_SANDBOX_DIR:-$NOTRINO_SANDBOX}\""
fi
printf '%s' "${FAKE_LOCK_PID:-$ME}" >"$SUPPORT/instance.lock"
mkdir -p "$HOME/Library/Logs/Notrino"
LOG_DEFAULT=$'INFO notrino_gpui::fonts: fonts: ui .AppleSystemUIFont, mono Menlo\nINFO notrino_gpui::app: tray: built'
printf '%s\n' "${FAKE_LOG:-$LOG_DEFAULT}" >>"$HOME/Library/Logs/Notrino/notrino.log"
# A relaunch (smoke_relaunch set the first launch's trace aside) whose ready names another pid.
[ -n "${FAKE_RELAUNCH_READY_PID:-}" ] && [ -f "${TRACE%.jsonl}.first.jsonl" ] && FAKE_READY_PID=$FAKE_RELAUNCH_READY_PID
ev ready ",\"pid\":${FAKE_READY_PID:-$ME}"
ev index-ready

on_show() {
  echo "$ME" >>"$CTL/shown"
  ev shown
  ev focused
  # Graham touches something as the panel shows (before any post): the counters' last input is now.
  if [ -n "${FAKE_TOUCH_ON_SHOW:-}" ]; then
    /usr/bin/perl -MTime::HiRes=time -e 'printf("%d\n", time() * 1000)' >"$CTL/last-input.$ME"
    mv "$CTL/last-input.$ME" "$CTL/last-input"
  fi
  [ "$STATE" = compose ] && compose_ui
  [ -n "${FAKE_OPEN_ON_SHOW:-}" ] && exec 4<"$FAKE_OPEN_ON_SHOW"
  [ -n "${FAKE_EXIT_ON_SHOW:-}" ] && exit 0
}
trap on_show USR2

BUF=""
T="$(printf '\t')"
STATE=compose # compose, recent, edit, prompt, deleted
NOTE=""       # the note Recent selects and edit opens, from the notes root
set_buf() { BUF="$1"; printf '%s%s' "$BUF" "$(shown_comp)" >"$CTL/buffer.$ME"; }
# Japanese, with the fake driver's `source` on Kotoeri's: a letter composes, shown after the text (nihongo as 日本語,
# ni as に, any other as its letters), and raises no text line; Return commits it (a text line), Esc drops it and
# leaves the panel up. FAKE_JP_LATIN: the input method never attaches, so letters go in as typed. FAKE_JP_TEXT_EARLY: a
# text line for each composing letter. FAKE_JP_TEXT_LATE: it stalls after ni (に in the editor), and raises a text line
# only with nihongo's last letter. FAKE_JP_RETURN_SWALLOWED: Return neither commits nor raises a text line.
# FAKE_JP_WORD: what Return commits instead. FAKE_JP_NI_LATIN: ni shows as its letters. In a composition, Esc also hides
# the panel, the text kept, with FAKE_JP_ESC_HIDES, and takes all the text with FAKE_JP_ESC_CLEARS.
COMP=""
japanese() {
  [ -z "${FAKE_JP_LATIN:-}" ] && [ "$(cat "$CTL/source" 2>/dev/null)" = com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese ]
}
shown_comp() {
  case "$COMP" in
    nihongo) printf '日本語' ;;
    ni) if [ -n "${FAKE_JP_NI_LATIN:-}" ]; then printf 'ni'; else printf 'に'; fi ;;
    *) printf '%s' "$COMP" ;;
  esac
}
letter() {
  if japanese; then
    COMP="$COMP$1"
    [ -n "${FAKE_JP_TEXT_EARLY:-}" ] && ev text
    [ -n "${FAKE_JP_TEXT_LATE:-}" ] && [ "$COMP" = nihongo ] && ev text
    set_buf "$BUF"
    [ -n "${FAKE_JP_TEXT_LATE:-}" ] && [ "$COMP" = ni ] && sleep 1
  else
    set_buf "$BUF$1"
    ev text
  fi
}
commit() {
  local w
  [ -n "${FAKE_JP_RETURN_SWALLOWED:-}" ] && return
  w="${FAKE_JP_WORD:-$(shown_comp)}"
  COMP=""
  set_buf "$BUF$w"
  ev text
}
drop_comp() {
  COMP=""
  [ -n "${FAKE_JP_ESC_CLEARS:-}" ] && BUF=""
  set_buf "$BUF"
  [ -n "${FAKE_JP_ESC_HIDES:-}" ] && ev hidden
}
# The panel's elements but the editor, a line each (role, label, value; tab-separated).
ui() { printf '%s\n' "$@" >"$CTL/ui.$ME.tmp" && mv "$CTL/ui.$ME.tmp" "$CTL/ui.$ME"; }
btn() { printf 'AXButton%s%s%s' "$T" "$1" "$T"; }
body() { awk 'fm >= 2 { print; next } /^---$/ { fm++ }' "$NOTRINO_SANDBOX/notes/$NOTE"; }
first() { body | awk 'NF { print; exit }'; }
newest() { (cd "$NOTRINO_SANDBOX/notes" && find . -name '*.md' | sed 's|^\./||' | sort | tail -n 1); }
# A blank editor: Save and Close, and ↺ (Restore draft) while there are drafts.
compose_ui() {
  if [ -n "$(ls -A "$SUPPORT/drafts" 2>/dev/null)" ]; then
    ui "$(btn Save)" "$(btn Close)" "$(btn "Restore draft")"
  else
    ui "$(btn Save)" "$(btn Close)"
  fi
}
edit_ui() { ui "$(btn "Save edit")" "$(btn Close)" "$(btn Delete)"; }
# Esc: a typed line is a draft (FAKE_ESC_KEEPS_TEXT: the editor keeps it), then the panel hides; in Recent, Recent
# closes.
esc() {
  if [ "$STATE" = recent ]; then
    STATE=compose
    compose_ui
    ev hist_closed
    return
  fi
  if [ "$STATE" = compose ] && [ -n "$BUF" ]; then
    mkdir -p "$SUPPORT/drafts"
    printf '%s\n' "$BUF" >"$SUPPORT/drafts/$(date +%s)-$RANDOM.md"
    ev draft-kept
    [ -n "${FAKE_ESC_KEEPS_TEXT:-}" ] || set_buf ""
  fi
  ev hidden
}
# ⌥⌘Z or ↺ (Restore draft): the newest draft back in the editor, and a `text`, as the apps log (none with
# FAKE_NO_RESTORE).
restore() {
  local d
  [ -n "${FAKE_NO_RESTORE:-}" ] && return
  d="$(ls -t "$SUPPORT/drafts" 2>/dev/null | head -n 1)"
  [ -n "$d" ] || return 0
  set_buf "$(cat "$SUPPORT/drafts/$d")"
  ev text
}
# Return: Recent's row opens its note for editing; the prompt's yes deletes it: a blank new note (FAKE_DELETE_NOBLANK:
# the note stays in the editor) and the footer line (none with FAKE_DELETE_NOFOOTER) with Undo.
ret() {
  case "$STATE" in
    recent) STATE=edit; set_buf "$(body)"; edit_ui ;;
    prompt)
      STATE=deleted
      [ -n "${FAKE_DELETE_NOBLANK:-}" ] || set_buf ""
      if [ -n "${FAKE_DELETE_NOFOOTER:-}" ]; then
        ui "$(btn Save)" "$(btn Close)" "$(btn Undo)"
      else
        ui "$(btn Save)" "$(btn Close)" "$(btn "Deleted \"$(first)\"")" "$(btn Undo)"
      fi
      ;;
  esac
}
ask_trash() {
  [ "$STATE" = edit ] || return
  STATE=prompt
  # The footer's Delete, then the prompt's Cancel and its red Delete.
  ui "$(btn "Save edit")" "$(btn Close)" "$(btn Delete)" "$(btn Cancel)" "$(btn Delete)"
}
undo() {
  [ "$STATE" = deleted ] || return
  STATE=edit
  set_buf "$(body)"
  edit_ui
}
save() {
  [ -n "${FAKE_NO_SAVE:-}" ] && return
  [ -n "${FAKE_SAVE_DELAY:-}" ] && sleep "$FAKE_SAVE_DELAY"
  [ -n "${FAKE_CLOSE_BEFORE_SAVE:-}" ] && exec 4<&-
  local day rel k
  day="$(date +%Y)/$(date +%m)/$(date +%Y-%m-%d)"
  for k in $(seq 1 "${FAKE_SAVE_COPIES:-1}"); do
    rel="$day/$(date +%H%M)-fake-$ME-$k.md"
    mkdir -p "$NOTRINO_SANDBOX/notes/$day"
    printf -- '---\nid: 01KAB0FAKE0000000000000000\ncreated: 2026-11-30T12:00:00-08:00\ntags: []\n---\n%s\n' "$BUF" \
      >"$NOTRINO_SANDBOX/notes/$rel"
    ev saved ",\"path\":\"$rel\""
  done
  ev hidden
  set_buf ""
}
quit() {
  [ -n "${FAKE_IGNORE_QUIT:-}" ] && return
  # Flushing on the way out: a file held open while it quits.
  [ -n "${FAKE_OPEN_ON_QUIT:-}" ] && { exec 6<"$FAKE_OPEN_ON_QUIT"; sleep 3; }
  exit 0
}
handle() {
  case "$1" in
    "type "*) set_buf "$BUF${1#type }" ;;
    "key cmd+return") save ;;
    "key cmd+q" | quit) quit ;;
    "key esc")
      if [ -n "$COMP" ]; then drop_comp; else esc; fi
      ;;
    "key "[a-z]) letter "${1#key }" ;;
    "key opt+up")
      STATE=recent NOTE="$(newest)"
      ui "$(btn Save)" "$(btn Close)" "$(btn "$(first)")"
      ev hist_opened
      ;;
    "key return") if [ -n "$COMP" ]; then commit; else ret; fi ;;
    "key opt+cmd+z" | "press Restore draft") restore ;;
    "key cmd+shift+delete" | "press Delete") ask_trash ;;
    "press Undo") undo ;;
    # Close hides the panel (not with FAKE_CLOSE_STAYS).
    "press Close") [ -n "${FAKE_CLOSE_STAYS:-}" ] || ev hidden ;;
  esac
}

# A broken test never leaves it running: it ends on its own after FAKE_MAX_LIFE seconds.
n=0
end=$(($(date +%s) + ${FAKE_MAX_LIFE:-90}))
while [ "$(date +%s)" -lt "$end" ]; do
  if [ -f "$INBOX" ]; then
    total=$(wc -l <"$INBOX" | tr -d ' ')
    while [ "$n" -lt "$total" ]; do
      n=$((n + 1))
      handle "$(sed -n "${n}p" "$INBOX")"
    done
  fi
  sleep 0.05
done
exit 0
