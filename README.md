<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/brand/notrino-wordmark-dark.png">
    <img alt="Nōtrino" src="docs/brand/notrino-wordmark.png" width="360">
  </picture>
</h1>

[![CI](https://github.com/glarue/notrino/actions/workflows/ci.yml/badge.svg)](https://github.com/glarue/notrino/actions/workflows/ci.yml)

A menu-bar quick-capture notes app for macOS. Press a global hotkey (⌘⇧Space by default) and a small panel opens over
whatever you're doing, so you can jot a note, attach a screenshot and move on. A Browse window shows your notes by day
and by tag. Notes are plain Markdown files in a folder you choose, so other tools (Obsidian, for one) can read and edit
them too.

Attaching a screenshot asks for macOS's Screen Recording permission the first time. Allow it in System Settings › Privacy & Security, then relaunch Nōtrino if it says so.

## Install

Download `Notrino-<version>.dmg` from the [latest release](https://github.com/glarue/notrino/releases/latest), open it and drag Nōtrino to Applications. Or with Homebrew:

```
brew install --cask glarue/tap/notrino
```

Requires an Apple Silicon Mac running macOS 13 or later.

The first time you attach a screenshot, macOS asks for Screen Recording permission; it asks once more if you move from a self-built copy to the released app.

Updates arrive in the app: Nōtrino › About › Check for Updates, or leave "Automatically check for updates" on.

## Requirements

- macOS 13 (Ventura) or later
- Rust, pinned by `rust-toolchain.toml` (rustup picks it up)
- Xcode command line tools (`xcode-select --install`)
- An `Apple Development` code-signing identity (Xcode › Settings › Accounts › add an Apple ID, a free one works › Manage Certificates › + › Apple Development; check with `security find-identity -v -p codesigning`); see [docs/notes/signing.md](docs/notes/signing.md)

## Build and install

```
scripts/package.sh            # build a signed release and wrap it in a disk image
scripts/package.sh --install  # instead, replace /Applications/Nōtrino.app with the new build and relaunch it
```

The first form prints the disk image's path as its last line. Drag Nōtrino to Applications from the image.

The build isn't notarized yet. On another Mac, macOS will refuse to open it at first: open System Settings, then
Privacy & Security, and choose Open Anyway.

To reset this Mac to a first run (it lists what it would move to the Trash, and asks first):

```
scripts/fresh-start.sh
```

## Development

```
cargo test -p notrino-core
cargo test -p notrino-app
cargo test -p notrino
```

Hand checks after a change are in [docs/notes/daily-loop.md](docs/notes/daily-loop.md), and the automated run of the
installed app is described in [docs/notes/smoke.md](docs/notes/smoke.md). `scripts/notrino-app.sh` builds a signed dev
bundle (`--release`, `--no-open` and `--print-path` are its flags).

## License

MIT, see [LICENSE](LICENSE). The code under `vendor/` is Slint's and GPUI's, under their own licenses; see
[vendor/NOTICE.md](vendor/NOTICE.md). The Nōtrino mark is traced from a public-domain photograph of a neutrino
interaction, taken at Argonne National Laboratory on 13 November 1970.
