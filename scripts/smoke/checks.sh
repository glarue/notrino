# scripts/smoke/checks.sh: the smoke run's checks. Sourced by scripts/smoke.sh, never run.
#
# One function per check, check_<name> (a dash in the name is an underscore here), given:
#   $S       the sandbox (canonical): the notes in $S/notes, Recently Deleted in $S/notes/.notrino/trash, the scratch
#            trash in $S/trash, HOME is $S/home (the sandbox keeps the default 30 days, so a committed delete waits in
#            Recently Deleted and the scratch trash stays empty);
#   $PID     the sandbox app, checked before any input (sandbox-on, ready, instance.lock, pid-path, lsof);
#   $TRACE   its trace (JSONL);
#   $DRIVER  the driver, called as "$DRIVER" <command> …: it runs the input watch before each step, and refuses any
#            pid but $PID.
# and lib.sh's smoke_show (the show signal), smoke_relaunch (quit, then the same app again in the same sandbox, checked
# as at launch), smoke_launch_again (a second launch of a binary while the app runs: BIN_REAL, the app's, or OTHER_BIN,
# the other app's), smoke_sleep, trace_mark and new_notes_with. A check returns non-zero with a reason on stdout. Waits are
# on trace events, $T_WAIT_MS each; a state no event marks (a button, a row, the editor's text) is polled through the AX
# tree for as long. The fixed waits are the panel kept shown past a delete's 8 s, after its Undo (delete-undo,
# two-window).
#
# No wait may hold up Graham's input or a signal: bash runs a trap only between commands. So a wait-trace goes through
# "$DRIVER" outside $(…) (it waits in half-second steps and leaves its line in EV), a fixed wait is smoke_sleep (the
# same steps), and a plain sleep is 0.5 s at most. scripts/tests/smoke-script-test.sh holds this file to that.

# The labels the checks press or look for (a11y names). The panel's footer trash button and its prompt's red button
# are both "Delete": the checks press the footer's before the prompt exists, then answer the prompt with Return. In
# browse, "Delete" is the last item of a note's menu.
L_TRASH="Delete"
L_RESTORE="Restore draft" # the footer's ↺, shown while there are drafts
L_UNDO="Undo"
L_BROWSE="Browse notes"
L_NOTE_ACTIONS="Note actions"
L_SAVE="Save"
L_CLOSE="Close"
L_SAVE_EDIT="Save edit" # Save while a note is open for editing
L_APPEND="Append"       # and for append
L_CANCEL="Cancel"       # the delete prompt's

# The panel's window in `driver labels` (its AX title); the browse window's is "Nōtrino".
W_PANEL="notrino"

# The seeded notes the checks use, from the notes root.
N_LONG=2026/11/2026-11-22/1100-a-long-first-line-that-runs.md      # the newest; its first line runs past 40 characters
N_TRIP=2026/11/2026-11-20/0900-trip-notes.md                        # its own picture pic-1, and pic-2, which N_VIEW shows
N_VIEW=2026/11/2026-11-20/0930-second-view-of-the-trip-picture.md

# --- helpers ---

VALUE="" VALUE_NONE=0 # the editor's text, as wait_value last read it; 1 when there was none to read

# A note file's text after its front matter.
body_of() { awk 'fm >= 2 { print; next } /^---$/ { fm++ }' "$1"; }
# The first line of the seeded note $1 after its front matter (a Recent row is named by it).
first_line() { body_of "$SMOKE_DIR/seed/$1" | awk 'NF { print; exit }'; }

# Whether `driver labels` (a line per element: role, label and value, tab-separated) has a line holding the text $1
# (with $3 = line, a line that is exactly $1); with $2 = panel, in the panel's window alone. 0 yes, 1 no, 2 the driver
# couldn't say (a refused step, the input watch, the app gone).
ax_has() {
  local out whole=""
  out="$("$DRIVER" labels "$PID" 2>/dev/null)" || return 2
  if [ "${2:-}" = panel ]; then
    out="$(printf '%s\n' "$out" | awk -F '\t' -v w="$W_PANEL" '$1 == "AXWindow" { on = ($2 == w) } on')"
  fi
  [ "${3:-}" = line ] && whole=-x
  printf '%s\n' "$out" | grep -qF $whole -- "$1" && return 0
  return 1
}
# An element labeled exactly $1: the label is the field between the two tabs.
has_label() { ax_has "$(printf '\t%s\t' "$1")" "${2:-}"; }
# Waits for ax_has $1 $2 $3. The first AX query of a launch wakes accesskit and finds the window alone: the polling
# covers that too.
wait_ax() {
  local end=$((SECONDS + T_WAIT_MS / 1000 + 1)) rc
  while :; do
    ax_has "$1" "${2:-}" "${3:-}"
    rc=$?
    [ $rc -eq 1 ] || return $rc
    [ $SECONDS -lt $end ] || return 1
    sleep 0.1
  done
}
# Waits for an element labeled $1 ($2 = panel: in the panel's window).
wait_label() { wait_ax "$(printf '\t%s\t' "$1")" "${2:-}"; }
# Presses the element labeled $1 once it is there.
press_label() {
  wait_label "$1" || { echo "no element labeled \"$1\" to press"; return 1; }
  "$DRIVER" press "$PID" "$1" >/dev/null || { echo "pressing \"$1\" failed"; return 1; }
}
# The editor's text, on stdout: the focused element's value in the Slint app; in the GPUI app, which never names a
# focused element (it is never the active app), the panel's text area. The driver's exit 10 is nothing to read.
editor_text() {
  if [ "$APP_NAME" = gpui ]; then "$DRIVER" editor "$PID" "$W_PANEL"; else "$DRIVER" value "$PID"; fi
}
# Waits for the editor's text (editor_text) to be $2 ($1 = is) or to hold it ($1 = has). The driver's exit 10 (no
# focused element, or one without a value; in the GPUI app, no text area in the panel) is "not yet" while waiting and a
# failure at the end: nothing to read is never a blank editor. VALUE is the last value read, and held() says it for a
# reason.
wait_value() {
  local end=$((SECONDS + T_WAIT_MS / 1000 + 1)) rc
  while :; do
    VALUE="$(editor_text 2>/dev/null)"
    rc=$?
    case $rc in
      0)
        VALUE_NONE=0
        if [ "$1" = is ]; then
          [ "$VALUE" = "$2" ] && return 0
        else
          case "$VALUE" in *"$2"*) return 0 ;; esac
        fi
        ;;
      10) VALUE="" VALUE_NONE=1 ;;
      *) return 2 ;;
    esac
    [ $SECONDS -lt $end ] || return 1
    sleep 0.1
  done
}
# A reason is one line: the value's line breaks show as \n.
held() {
  if [ "$VALUE_NONE" = 0 ]; then
    printf '"%s"\n' "${VALUE//$'\n'/\\n}"
  elif [ "$APP_NAME" = gpui ]; then
    echo "nothing (no text area in the panel to read)"
  else
    echo "nothing (no focused text to read)"
  fi
}

# The show signal, then the editor's focus and the panel's AX tree (its Close button). A shown panel is raised, and
# logs shown and focused all the same.
show_panel() {
  local from
  from="$(trace_mark)"
  smoke_show || { echo "couldn't send the show signal"; return 1; }
  "$DRIVER" wait-trace "$TRACE" shown "$T_WAIT_MS" "$from" >/dev/null || { echo "no shown after the show signal"; return 1; }
  # The app logs shown, then focuses the editor: keys go in after focused.
  "$DRIVER" wait-trace "$TRACE" focused "$T_WAIT_MS" "$from" >/dev/null || { echo "no focused after shown"; return 1; }
  wait_label "$L_CLOSE" panel || { echo "the panel's AX tree has no \"$L_CLOSE\""; return 1; }
}
# ⌥↑: Recent opens with the newest note selected. Waits for it to open and for the panel's row named $1 (a first line).
open_recent() {
  local from
  from="$(trace_mark)"
  "$DRIVER" key "$PID" opt+up || { echo "opt+up failed"; return 1; }
  "$DRIVER" wait-trace "$TRACE" hist_opened "$T_WAIT_MS" "$from" >/dev/null || { echo "no hist_opened after opt+up"; return 1; }
  wait_label "$1" panel || { echo "Recent has no row \"$1\""; return 1; }
}
# Return on Recent's selected row: its note opens for editing. Waits for Save edit and for a text area of the panel's
# to start with $1 (the editor; in a note with pictures, its first run of text).
edit_selected() {
  "$DRIVER" key "$PID" return || { echo "return failed"; return 1; }
  wait_label "$L_SAVE_EDIT" panel || { echo "return didn't open a note for editing (no \"$L_SAVE_EDIT\")"; return 1; }
  wait_ax "$(printf 'AXTextArea\t\t%s' "$1")" panel || { echo "the note open for editing isn't the one that starts \"$1\""; return 1; }
}
# Asks to delete the note open for editing, with its trash button ($1 = button) or ⇧⌘⌫ ($1 = keys), then Return once
# the prompt is drawn (only then does Return answer). The button is pressed while no prompt is open, so the only
# "Delete" there is the footer's.
trash_open_note() {
  if [ "$1" = keys ]; then
    "$DRIVER" key "$PID" cmd+shift+delete || { echo "cmd+shift+delete failed"; return 1; }
  else
    press_label "$L_TRASH" || return 1
  fi
  wait_label "$L_CANCEL" panel || { echo "no prompt after asking to trash the note"; return 1; }
  "$DRIVER" key "$PID" return || { echo "return failed"; return 1; }
}
# Show, type $1, Esc: a dismissed draft and a hide.
leave_draft() {
  local from
  show_panel || return 1
  "$DRIVER" type "$PID" "$1" || { echo "typing the line failed"; return 1; }
  from="$(trace_mark)"
  "$DRIVER" key "$PID" esc || { echo "esc failed"; return 1; }
  "$DRIVER" wait-trace "$TRACE" draft-kept "$T_WAIT_MS" "$from" >/dev/null || { echo "no draft-kept after esc"; return 1; }
  "$DRIVER" wait-trace "$TRACE" hidden "$T_WAIT_MS" "$from" >/dev/null || { echo "no hidden after esc"; return 1; }
}
# Show, then in the blank editor the footer's ↺ ($2 = button: "Restore draft") or ⌥⌘Z ($2 = keys): the newest draft
# comes back. Passes when the editor is blank before and holds $1 exactly after.
restore_draft() {
  local how
  show_panel || return 1
  if [ "$2" = button ]; then how="pressing $L_RESTORE"; else how="opt+cmd+z"; fi
  wait_value is "" || { echo "before $how the editor isn't blank: it holds $(held)"; return 1; }
  if [ "$2" = button ]; then
    press_label "$L_RESTORE" || return 1
  else
    "$DRIVER" key "$PID" opt+cmd+z || { echo "opt+cmd+z failed"; return 1; }
  fi
  wait_value is "$1" || { echo "after $how the editor holds $(held), not the draft's text"; return 1; }
}
# After a delete's Return: the panel shows a blank new note, and the footer line names the note, `Deleted "$1"` (a cut
# line is a button named by the whole line).
delete_shown() {
  wait_label "$L_SAVE" panel ||
    { echo "the panel doesn't show a blank new note after the delete (no \"$L_SAVE\")"; return 1; }
  wait_value is "" ||
    { echo "the panel doesn't show a blank new note after the delete (the editor holds $(held))"; return 1; }
  wait_ax "Deleted \"$1\"" panel || { echo "the footer line doesn't say Deleted \"$1\""; return 1; }
}
index_ready() {
  "$DRIVER" wait-trace "$TRACE" index-ready "$T_WAIT_MS" 1 >/dev/null || { echo "no index-ready"; return 1; }
}
# Recently Deleted in the sandbox's notes folder: an entry `<when>-<id>` per committed delete.
rd_dir() { echo "$S/notes/.notrino/trash"; }
# Nothing was deleted: the scratch trash and Recently Deleted are both empty (a Recently Deleted never made is empty).
nothing_deleted() {
  local left
  left="$(ls -A "$S/trash")"
  [ -z "$left" ] || { echo "the trash holds $(printf '%s' "$left" | tr '\n' ' ')"; return 1; }
  left="$(ls -A "$(rd_dir)" 2>/dev/null)"
  [ -z "$left" ] || { echo "Recently Deleted holds $(printf '%s' "$left" | tr '\n' ' ')"; return 1; }
}

# --- the checks ---

# new-note: show the panel and wait for the editor's focus, type a line, ⌘↩: a save and a hide, and exactly one new
# note holds the line.
check_new_note() {
  local line from n
  line="smoke new note $(date +%s) $RANDOM"
  from="$(trace_mark)"
  smoke_show || { echo "couldn't send the show signal"; return 1; }
  "$DRIVER" wait-trace "$TRACE" shown "$T_WAIT_MS" "$from" >/dev/null || { echo "no shown after the show signal"; return 1; }
  # The app logs shown, then focuses the editor: keys go in after focused.
  "$DRIVER" wait-trace "$TRACE" focused "$T_WAIT_MS" "$from" >/dev/null || { echo "no focused after shown"; return 1; }
  "$DRIVER" type "$PID" "$line" || { echo "typing the line failed"; return 1; }
  "$DRIVER" key "$PID" cmd+return || { echo "cmd+return failed"; return 1; }
  "$DRIVER" wait-trace "$TRACE" saved "$T_WAIT_MS" "$from" >/dev/null || { echo "no saved after cmd+return"; return 1; }
  "$DRIVER" wait-trace "$TRACE" hidden "$T_WAIT_MS" "$from" >/dev/null || { echo "no hidden after the save"; return 1; }
  n="$(new_notes_with "$line" | grep -c .)"
  [ "$n" -eq 1 ] || { echo "$n new notes hold the line"; return 1; }
}

# append: show, ⌥↑ to Recent (the newest seeded note selected), ⌥↩ opens it for append; type a line, ⌘↩: a save of
# that note, and its text (after the front matter, which gains `updated:`) starts with its old text and ends with the
# line (the append's time stamp line comes between).
check_append() {
  local line from ev old new last
  line="smoke append $(date +%s) $RANDOM"
  show_panel || return 1
  open_recent "$(first_line "$N_LONG")" || return 1
  "$DRIVER" key "$PID" opt+return || { echo "opt+return failed"; return 1; }
  wait_label "$L_APPEND" panel || { echo "opt+return didn't open the note for append (no \"$L_APPEND\")"; return 1; }
  "$DRIVER" type "$PID" "$line" || { echo "typing the line failed"; return 1; }
  from="$(trace_mark)"
  "$DRIVER" key "$PID" cmd+return || { echo "cmd+return failed"; return 1; }
  "$DRIVER" wait-trace "$TRACE" saved "$T_WAIT_MS" "$from" >/dev/null || { echo "no saved after cmd+return"; return 1; }
  ev="$EV"
  case "$ev" in *"\"path\":\"$N_LONG\""*) ;; *) echo "the save wasn't to $N_LONG: $ev"; return 1 ;; esac
  old="$(body_of "$SMOKE_DIR/seed/$N_LONG")"
  new="$(body_of "$S/notes/$N_LONG")"
  case "$new" in "$old"*) ;; *) echo "$N_LONG doesn't start with its old text any more"; return 1 ;; esac
  last="$(printf '%s\n' "$new" | tail -n 1)"
  [ "$last" = "$line" ] || { echo "$N_LONG doesn't end with the line: its last line is \"$last\""; return 1; }
}

# draft: show, type, Esc: a draft kept in the drafts folder and no new note. Show again, the footer's ↺ (Restore draft):
# the editor holds the text. (relaunch restores with ⌥⌘Z, so both ways are covered.)
check_draft() {
  local line n drafts="$S/home/Library/Application Support/Notrino/drafts"
  line="smoke draft $(date +%s) $RANDOM"
  leave_draft "$line" || return 1
  grep -rqF -- "$line" "$drafts" 2>/dev/null || { echo "no draft under $drafts holds the line"; return 1; }
  n="$(new_notes_with "" | grep -c .)"
  [ "$n" -eq 0 ] || { echo "esc made $n new notes"; return 1; }
  restore_draft "$line" button || return 1
}

# delete-undo: open the long-titled note for editing, its trash button (Delete), Return: a blank new note and the
# footer line, as in delete-commit. Undo within 8 s; the panel stays shown for 10 s. The note is still at its path, the
# trash and Recently Deleted are empty, and the note is open again.
check_delete_undo() {
  local first t0 t1
  first="$(first_line "$N_LONG")"
  index_ready || return 1
  show_panel || return 1
  open_recent "$first" || return 1
  edit_selected "$first" || return 1
  t0="$("$DRIVER" now-ms)" || { echo "no clock"; return 1; }
  trash_open_note button || return 1
  delete_shown "$first" || return 1
  press_label "$L_UNDO" || return 1
  t1="$("$DRIVER" now-ms)" || { echo "no clock"; return 1; }
  [ $((t1 - t0)) -lt 8000 ] || { echo "Undo came $((t1 - t0)) ms after the delete, past its 8 s"; return 1; }
  # The panel stays shown past the delete's 8 s.
  smoke_sleep 10 || { echo "the wait past the delete's 8 s stopped (input or the tripwire)"; return 1; }
  [ -f "$S/notes/$N_LONG" ] || { echo "$N_LONG left its path"; return 1; }
  nothing_deleted || return 1
  wait_value has "$first" || { echo "the note isn't open again: the editor holds $(held)"; return 1; }
}

# delete-commit: open the seeded note with a picture of its own for editing, ⇧⌘⌫, Return, and no Undo: the panel shows
# a blank new note with the footer line `Deleted "<first line>"` and its Undo, and stays shown until the
# delete commits, about 8 s after the Return. The note and its own picture wait in one new entry in Recently Deleted,
# at their paths from the notes root, and the trash is empty; the picture the other note shows too stays.
check_delete_commit() {
  local first from ev stem trashed assets t_ret t_done entries entry
  first="$(first_line "$N_TRIP")"
  stem="$(basename "$N_TRIP" .md)"
  assets="$S/notes/$(dirname "$N_TRIP")/$stem.assets"
  index_ready || return 1
  show_panel || return 1
  open_recent "$first" || return 1
  # From the newest (N_LONG), past N_VIEW, to N_TRIP.
  "$DRIVER" key "$PID" up && "$DRIVER" key "$PID" up || { echo "up failed"; return 1; }
  edit_selected "$first" || return 1
  from="$(trace_mark)"
  trash_open_note keys || return 1
  # Read just after the Return went in, so the time to the commit below is, if anything, short.
  t_ret="$("$DRIVER" now-ms)" || { echo "no clock"; return 1; }
  delete_shown "$first" || return 1
  wait_label "$L_UNDO" panel || { echo "the footer line has no \"$L_UNDO\""; return 1; }
  "$DRIVER" wait-trace "$TRACE" trash-committed $((8000 + T_WAIT_MS)) "$from" >/dev/null ||
    { echo "no trash-committed within 8 s and $T_WAIT_MS ms"; return 1; }
  ev="$EV"
  # The event's t_us and now-ms share the wall clock.
  t_done="$(printf '%s\n' "$ev" | sed -n 's/.*"t_us":\([0-9][0-9]*\).*/\1/p')"
  [ -n "$t_done" ] || { echo "trash-committed has no time: $ev"; return 1; }
  t_done=$((t_done / 1000))
  [ $((t_done - t_ret)) -ge 7500 ] ||
    { echo "the delete committed $((t_done - t_ret)) ms after the Return, before its 8 s were up"; return 1; }
  case "$ev" in *"\"path\":\"$N_TRIP\""*) ;; *) echo "the delete that committed wasn't $N_TRIP's: $ev"; return 1 ;; esac
  case "$ev" in *'"outcome":"done"'*) ;; *) echo "the delete of $N_TRIP didn't commit as done: $ev"; return 1 ;; esac
  trashed="$(ls -A "$S/trash")"
  [ -z "$trashed" ] || {
    echo "the trash holds $(printf '%s' "$trashed" | tr '\n' ' '): the delete didn't wait in Recently Deleted"
    return 1
  }
  entries="$(ls -A "$(rd_dir)" 2>/dev/null)"
  [ "$(printf '%s' "$entries" | grep -c .)" -eq 1 ] ||
    { echo "Recently Deleted holds $(printf '%s' "${entries:-nothing}" | tr '\n' ' '), not one entry"; return 1; }
  printf '%s\n' "$entries" | grep -qE '^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{6}Z-[a-z0-9]{6}$' ||
    { echo "Recently Deleted's entry \"$entries\" isn't named <when>-<id>"; return 1; }
  entry="$(rd_dir)/$entries"
  [ -f "$entry/$N_TRIP" ] || { echo "the entry $entries has no $N_TRIP"; return 1; }
  [ -f "$entry/$(dirname "$N_TRIP")/$stem.assets/pic-1.png" ] ||
    { echo "the entry $entries has no $stem.assets/pic-1.png, the note's own picture"; return 1; }
  [ ! -e "$S/notes/$N_TRIP" ] || { echo "$N_TRIP is still in the notes"; return 1; }
  [ ! -e "$assets/pic-1.png" ] || { echo "pic-1.png, the note's own picture, is still in $assets"; return 1; }
  [ -f "$assets/pic-2.png" ] || { echo "pic-2.png, which $(basename "$N_VIEW") shows, left $assets"; return 1; }
}

# two-window: a note saved now (so browse shows it on Today); browse from the panel's button, and there the note's
# block, Note actions, Delete. Shown again, the panel's Recent doesn't list it. Undo in browse: shown again,
# Recent lists it. Kept until 10 s after the delete: the trash and Recently Deleted are empty.
check_two_window() {
  local line from control t0 t1 left
  line="smoke two-window $(date +%s) $RANDOM"
  control="$(first_line "$N_LONG")"
  index_ready || return 1
  show_panel || return 1
  "$DRIVER" type "$PID" "$line" || { echo "typing the line failed"; return 1; }
  from="$(trace_mark)"
  "$DRIVER" key "$PID" cmd+return || { echo "cmd+return failed"; return 1; }
  "$DRIVER" wait-trace "$TRACE" saved "$T_WAIT_MS" "$from" >/dev/null || { echo "no saved after cmd+return"; return 1; }
  "$DRIVER" wait-trace "$TRACE" hidden "$T_WAIT_MS" "$from" >/dev/null || { echo "no hidden after the save"; return 1; }
  show_panel || return 1
  press_label "$L_BROWSE" || return 1
  # Browse opens on Today: the note's block is named by its line, and a press selects it.
  press_label "$line" || return 1
  press_label "$L_NOTE_ACTIONS" || return 1
  press_label "$L_TRASH" || return 1
  t0="$("$DRIVER" now-ms)" || { echo "no clock"; return 1; }
  show_panel || return 1
  open_recent "$control" || return 1
  has_label "$line" panel
  case $? in
    0) echo "the panel's Recent still lists the note after its delete in browse"; return 1 ;;
    1) ;;
    *) echo "couldn't read the panel's AX tree"; return 1 ;;
  esac
  # Esc closes Recent, so the ⌥↑ after the Undo opens it afresh.
  from="$(trace_mark)"
  "$DRIVER" key "$PID" esc || { echo "esc failed"; return 1; }
  "$DRIVER" wait-trace "$TRACE" hist_closed "$T_WAIT_MS" "$from" >/dev/null || { echo "no hist_closed after esc"; return 1; }
  press_label "$L_UNDO" || return 1
  show_panel || return 1
  open_recent "$line" || { echo "the panel's Recent doesn't list the note after Undo in browse"; return 1; }
  # Past the delete's 8 s, it never committed.
  t1="$("$DRIVER" now-ms)" || { echo "no clock"; return 1; }
  left=$(((t0 + 10000 - t1 + 999) / 1000))
  if [ "$left" -gt 0 ]; then
    smoke_sleep "$left" || { echo "the wait past the delete's 8 s stopped (input or the tripwire)"; return 1; }
  fi
  nothing_deleted || return 1
}

# relaunch: leave a draft, quit through terminate(), and launch again in the same sandbox: the seeded notes are as
# seeded, and ⌥⌘Z brings the draft back (draft restores with the ↺ button).
check_relaunch() {
  local line changed
  line="smoke relaunch $(date +%s) $RANDOM"
  leave_draft "$line" || return 1
  smoke_relaunch || return 1
  changed="$(cd "$SMOKE_DIR/seed" && find . -type f | while IFS= read -r f; do
    cmp -s "$f" "$S/notes/$f" || printf '%s ' "${f#./}"
  done)"
  [ -z "$changed" ] || { echo "seeded files changed across the relaunch: $changed"; return 1; }
  restore_draft "$line" keys || return 1
}

# screenshot (only with --with-screenshot; it captures the screen): open the long-titled note for editing, caret on
# line 1, ⌘⇧S: the screenshot shows after the first line. A note with a picture is edited in runs of text around it,
# and AX shows the picture, not its markdown line: so ⌘↩ saves the edit, and in the file the line after the first is
# `![screenshot …](<stem>.assets/screen-1-…)`, and that file is there. lib.sh removes the sandbox, pass or fail.
check_screenshot() {
  local first stem from ev shot rel
  first="$(first_line "$N_LONG")"
  stem="$(basename "$N_LONG" .md)"
  index_ready || return 1
  show_panel || return 1
  open_recent "$first" || return 1
  edit_selected "$first" || return 1
  "$DRIVER" key "$PID" cmd+up || { echo "cmd+up failed"; return 1; }
  "$DRIVER" key "$PID" cmd+shift+s || { echo "cmd+shift+s failed"; return 1; }
  # No event marks its landing: the panel's AX tree has the picture, named by its alt text, once it is in the note.
  wait_ax "$(printf 'AXImage\tscreenshot ')" panel || { echo "no screenshot in the note after cmd+shift+s"; return 1; }
  from="$(trace_mark)"
  "$DRIVER" key "$PID" cmd+return || { echo "cmd+return failed"; return 1; }
  "$DRIVER" wait-trace "$TRACE" saved "$T_WAIT_MS" "$from" >/dev/null || { echo "no saved after cmd+return"; return 1; }
  ev="$EV"
  case "$ev" in *"\"path\":\"$N_LONG\""*) ;; *) echo "the save wasn't to $N_LONG: $ev"; return 1 ;; esac
  shot="$(body_of "$S/notes/$N_LONG" | sed -n 2p)"
  case "$shot" in '![screenshot '*) ;; *) echo "the line after the first isn't a screenshot: \"$shot\""; return 1 ;; esac
  case "$shot" in *"($stem.assets/screen-1-"*) ;; *) echo "the screenshot line doesn't name $stem.assets/screen-1-: $shot"; return 1 ;; esac
  rel="$(printf '%s\n' "$shot" | sed -n 's/.*(\(.*\))$/\1/p')"
  [ -n "$rel" ] && [ -f "$S/notes/$(dirname "$N_LONG")/$rel" ] || { echo "no file ${rel:-(none)} beside the note"; return 1; }
}

# launch (the GPUI app's, SMOKE_APP=gpui): past the checks before any input (the guard on, ready, the lock, pid-path,
# the tripwire), the app's log in the sandbox says the menu-bar icon was built, and neither the tray nor the hotkey
# manager failed. The quit and the freed lock are the harness's own teardown.
check_launch() {
  local log="$S/home/Library/Logs/Notrino/notrino.log" bad
  [ -f "$log" ] || { echo "no log at $log"; return 1; }
  bad="$(grep -m 1 -F -e 'tray failed' -e 'hotkey manager failed' "$log")"
  [ -z "$bad" ] || { echo "the log says: $(one_line "$bad")"; return 1; }
  grep -qF 'tray: built' "$log" || { echo "the log has no \"tray: built\""; return 1; }
}

# shell (the GPUI app's, SMOKE_APP=gpui): the first time a check reads and types into a GPUI window from outside. The
# panel shows with the field's focus and its Close; typed text is the field's value in the panel's AX tree (an
# unlabeled text area); Esc hides, and shown again (a fresh show) the field is empty; Close hides. The log names the
# fonts, and none fell back. A failure to find the window, its Close or the text prints the panel's AX tree (the labels).
check_shell() {
  local text="hello gpui" from log="$S/home/Library/Logs/Notrino/notrino.log" bad
  show_panel || return 1
  "$DRIVER" type "$PID" "$text" || { echo "typing \"$text\" failed"; return 1; }
  wait_ax "$(printf 'AXTextArea\t\t%s' "$text")" panel line ||
    { echo "the panel's AX tree has no AXTextArea holding \"$text\""; return 1; }
  from="$(trace_mark)"
  "$DRIVER" key "$PID" esc || { echo "esc failed"; return 1; }
  "$DRIVER" wait-trace "$TRACE" hidden "$T_WAIT_MS" "$from" >/dev/null || { echo "no hidden after esc"; return 1; }
  show_panel || return 1
  wait_ax "$(printf 'AXTextArea\t\t')" panel line || { echo "shown again, the field isn't empty"; return 1; }
  from="$(trace_mark)"
  press_label "$L_CLOSE" || return 1
  "$DRIVER" wait-trace "$TRACE" hidden "$T_WAIT_MS" "$from" >/dev/null ||
    { echo "no hidden after pressing $L_CLOSE"; return 1; }
  [ -f "$log" ] || { echo "no log at $log"; return 1; }
  grep -qF 'fonts: ui ' "$log" || { echo "the log has no \"fonts: ui \" line"; return 1; }
  bad="$(grep -m 1 -F 'font fell back' "$log")"
  [ -z "$bad" ] || { echo "the log says: $(one_line "$bad")"; return 1; }
}

# japanese (the GPUI app's, SMOKE_APP=gpui): macOS's own Japanese input method, by real key codes, in a panel whose app
# was never activated. nihongo and Return puts one Japanese word in (日本語 where macOS converts as you type, else
# にほんご); the app hears of the text only when a word is in. Esc then takes back only the unfinished word: the text
# stays, and so does the panel. The keyboard is switched before the show: at the first show of a launch, an app that
# isn't the active one can miss a switch (a plain AppKit panel does too; 2 of 5). No Space: a Return posted to the app
# never reaches the input method's candidate list, so the word stays unfinished; by hand, Space then Return puts the
# chosen word in (2026-12-30).
JAPANESE=com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese
# Presses the keys $1, one by one.
press_keys() {
  local k
  for k in $1; do "$DRIVER" key "$PID" "$k" || { echo "$k failed"; return 1; }; done
}
# Reads the panel's editor into VALUE; 1 when there is none yet, 2 when the driver couldn't say.
read_editor() {
  VALUE="$("$DRIVER" editor "$PID" "$W_PANEL" 2>/dev/null)"
  case $? in 0) VALUE_NONE=0 ;; 10) VALUE="" VALUE_NONE=1; return 1 ;; *) return 2 ;; esac
}
# Waits for the panel's editor to hold exactly $1.
wait_editor() {
  local end=$((SECONDS + T_WAIT_MS / 1000 + 1))
  while :; do
    read_editor
    case $? in 0) [ "$VALUE" = "$1" ] && return 0 ;; 2) return 2 ;; esac
    [ $SECONDS -lt $end ] || return 1
    sleep 0.1
  done
}
# Waits for it to hold $1 and a Japanese word more, with no Latin letter in that.
wait_japanese() {
  local end=$((SECONDS + T_WAIT_MS / 1000 + 1)) more
  while :; do
    read_editor
    [ $? -ne 2 ] || return 2
    more="${VALUE#"$1"}"
    if [ -n "$more" ] && [ "$1$more" = "$VALUE" ] && ! printf '%s' "$more" | LC_ALL=C grep -q '[ -~]'; then return 0; fi
    [ $SECONDS -lt $end ] || return 1
    sleep 0.1
  done
}
# Whether $1 is nihongo's whole word.
is_word() { case "$1" in 日本語 | にほんご) ;; *) return 1 ;; esac; }
# Waits for the editor to hold that word: by then every key of nihongo has been handled.
wait_word() {
  local end=$((SECONDS + T_WAIT_MS / 1000 + 1))
  while :; do
    read_editor
    case $? in 0) is_word "$VALUE" && return 0 ;; 2) return 2 ;; esac
    [ $SECONDS -lt $end ] || return 1
    sleep 0.1
  done
}
check_japanese() {
  local word from
  smoke_input_source "$JAPANESE" || return 1
  show_panel || return 1
  from="$(trace_mark)"
  press_keys "n i h o n g o" || return 1
  wait_word || { echo "composing nihongo, the field holds $(held)"; return 1; }
  ! tail -n "+$from" "$TRACE" | grep -qF '"ev":"text"' || { echo "the app took the unfinished word for text"; return 1; }
  press_keys return || return 1
  "$DRIVER" wait-trace "$TRACE" text "$T_WAIT_MS" "$from" >/dev/null || { echo "Return put nothing in"; return 1; }
  wait_japanese "" || { echo "after Return the field holds $(held)"; return 1; }
  word="$VALUE"
  is_word "$word" || { echo "nihongo went in as $(held)"; return 1; }

  from="$(trace_mark)"
  press_keys "n i" || return 1
  wait_editor "${word}に" || { echo "composing に, the field holds $(held)"; return 1; }
  press_keys esc || return 1
  wait_editor "$word" || { echo "after Esc the field holds $(held), not \"$word\""; return 1; }
  smoke_sleep 1 || return 1
  ! tail -n "+$from" "$TRACE" | grep -qF '"ev":"hidden"' || { echo "Esc in an unfinished word hid the panel"; return 1; }
}

# second-launch (both apps): with the app up, its own binary started again, then the other app's (the GPUI app's under
# slint, the Slint app's under gpui), each from the sandbox with the same environment. Each hands off to the running
# app and exits 0 within 10 s; after each, the instance lock still holds the app's pid, and the app runs on.
check_second_launch() {
  local lockf="$S/home/Library/Application Support/Notrino/instance.lock" bin v
  for bin in "$BIN_REAL" "$OTHER_BIN"; do
    [ -f "$bin" ] && [ -x "$bin" ] || { echo "no app at $bin to launch again"; return 1; }
    smoke_launch_again "$bin" || return 1
    v="$(tr -d ' \t\n' <"$lockf" 2>/dev/null)"
    [ "$v" = "$PID" ] ||
      { echo "after the second launch of $bin instance.lock holds ${v:-nothing}, not the app's $PID"; return 1; }
    child_alive || { echo "the app (pid $PID) didn't outlive the second launch of $bin"; return 1; }
  done
}
