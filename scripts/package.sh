#!/usr/bin/env bash
# Build a signed Nōtrino.app and wrap it in a disk image with an Applications shortcut.
# Usage: scripts/package.sh [--install]   (prints the image's path, relative to the repo root, as its last line)
#   --install  also replace /Applications/Nōtrino.app with the new build and relaunch it (the running copy quits
#              first, storing its drafts), with no disk image to mount
set -euo pipefail

INSTALL=0
for arg in "$@"; do
  case "$arg" in
    --install) INSTALL=1 ;;
    *)
      echo "error: unknown flag '$arg'" >&2
      echo "usage: scripts/package.sh [--install]" >&2
      exit 2
      ;;
  esac
done

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
# shellcheck source=lib/bundle.sh
source "$ROOT/scripts/lib/bundle.sh"

IDENTITY="$(notrino_identity)"
echo "Signing with: $IDENTITY"

cd "$ROOT"
cargo build -p notrino --release

VERSION="$(notrino_version)"
APP="$ROOT/target/release/package/Nōtrino.app"
DMG="target/release/Nōtrino-$VERSION.dmg"

notrino_bundle "$ROOT/target/release/notrino" "$APP" "$IDENTITY"

STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT
ditto "$APP" "$STAGE/Nōtrino.app"
ln -s /Applications "$STAGE/Applications"

# `diskutil image` replaces `hdiutil create` (deprecated) where it exists; older macOS has only hdiutil. Neither
# overwrites, so the last image goes first.
rm -f "$DMG"
if diskutil image create from --help >/dev/null 2>&1; then
    diskutil image create from --format UDZO --volumeName "Nōtrino" "$STAGE" "$DMG" >/dev/null
else
    hdiutil create -volname "Nōtrino" -srcfolder "$STAGE" -format UDZO "$DMG" >/dev/null
fi
if [[ $INSTALL -eq 1 ]]; then
  notrino_install "$APP"
fi
echo "$DMG"
