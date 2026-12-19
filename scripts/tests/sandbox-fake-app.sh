#!/bin/bash
# A stand-in for Nōtrino in scripts/tests/sandbox-lib-test.sh. It is never the real app and never puts a window on
# screen. It writes its environment to $NOTRINO_SANDBOX/env.txt, appends the trace's ready (naming its pid) where the
# app writes its trace, and sleeps: 30 s at most, as its own pid, so a TERM or KILL to that pid ends it.
[ -n "${NOTRINO_SANDBOX:-}" ] || exit 64
env >"$NOTRINO_SANDBOX/env.txt"
TRACE="$HOME/Library/Logs/jot-spike/notrino.jsonl"
mkdir -p "$(dirname "$TRACE")"
printf '{"stack":"notrino","ev":"ready","t_us":1,"pid":%s}\n' "$$" >>"$TRACE"
exec -a "$0" /bin/sleep 30
