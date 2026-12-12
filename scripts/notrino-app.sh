#!/usr/bin/env bash
# Build a signed Nōtrino.app, so Login Items and TCC grants (Screen Recording) see one stable app across rebuilds.
# Usage: scripts/notrino-app.sh [--release] [--no-open] [--print-path]
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
source "$ROOT/scripts/lib/bundle.sh"

PROFILE=debug
NO_OPEN=0
PRINT_PATH=0
for arg in "$@"; do
  case "$arg" in
    --release) PROFILE=release ;;
    --no-open) NO_OPEN=1 ;;
    --print-path) PRINT_PATH=1 ;;
    *)
      echo "error: unknown flag '$arg'" >&2
      echo "usage: scripts/notrino-app.sh [--release] [--no-open] [--print-path]" >&2
      exit 2
      ;;
  esac
done

APP="$ROOT/target/$PROFILE/bundle/Nōtrino.app"

if [[ $PRINT_PATH -eq 1 ]]; then
  echo "$APP"
  exit 0
fi

IDENTITY="$(notrino_identity)"
echo "Signing with: $IDENTITY"

cd "$ROOT"
if [[ $PROFILE == release ]]; then
  cargo build -p notrino --release
else
  cargo build -p notrino
fi
notrino_bundle "target/$PROFILE/notrino" "$APP" "$IDENTITY"
echo "Built $APP"

[[ $NO_OPEN -eq 1 ]] && exit 0

if ! notrino_quit_running; then
  echo "warning: not opening" >&2
  exit 1
fi
open "$APP"
