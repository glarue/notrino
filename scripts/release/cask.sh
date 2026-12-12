#!/usr/bin/env bash
# Prints the Homebrew cask for a release, Casks/notrino.rb in glarue/homebrew-tap: its version and the DMG's sha256.
# Usage: scripts/release/cask.sh <x.y.z> <sha256>
# `zap` removes the app's support, cache, log and preference files and Velopack's cache, never the notes folder.
set -euo pipefail

usage() {
  echo "usage: scripts/release/cask.sh <x.y.z> <sha256>" >&2
  exit 2
}

[[ $# -eq 2 ]] || usage
version="$1"
sha256="$2"
version_re='^[0-9]+\.[0-9]+\.[0-9]+$'
sha256_re='^[0-9a-f]{64}$'
[[ "$version" =~ $version_re ]] || usage
[[ "$sha256" =~ $sha256_re ]] || usage

cat <<CASK
cask "notrino" do
  version "$version"
  sha256 "$sha256"

  url "https://github.com/glarue/notrino/releases/download/v#{version}/Notrino-#{version}.dmg"
  name "Nōtrino"
  desc "Menu-bar notes with a global hotkey, kept as Markdown"
  homepage "https://github.com/glarue/notrino"

  auto_updates true
  depends_on arch: :arm64
  depends_on macos: ">= :ventura"

  app "Nōtrino.app"

  uninstall quit: "dev.notrino.app"

  zap trash: [
    "~/Library/Application Support/Notrino",
    "~/Library/Caches/Notrino",
    "~/Library/Caches/velopack/Notrino",
    "~/Library/Logs/Notrino",
    "~/Library/Preferences/dev.notrino.app.plist",
  ]
end
CASK
