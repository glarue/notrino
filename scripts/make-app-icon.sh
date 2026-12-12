#!/bin/bash
# Regenerates crates/notrino/assets/AppIcon.icns from docs/brand/notrino-mark.svg.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

swift "$root/scripts/make-app-icon.swift" "$tmp/AppIcon.iconset"
iconutil -c icns "$tmp/AppIcon.iconset" -o "$root/crates/notrino/assets/AppIcon.icns"
echo "wrote crates/notrino/assets/AppIcon.icns"
