# Signed dev builds

## Nōtrino

Run `scripts/notrino-app.sh` (`--release` for the release profile, `--no-open` to build only, `--print-path` for the .app path). It builds `notrino`, assembles `target/<profile>/bundle/Nōtrino.app` with bundle id `dev.notrino.app`, signs it with your `Apple Development:` identity (to get one: Xcode › Settings › Accounts › add an Apple ID, a free one works › Manage Certificates › + › Apple Development; check with `security find-identity -v -p codesigning`), checks the signature (`codesign --verify --strict`), then quits a running Nōtrino and opens the new one.

- **Grants survive rebuilds** because an ad-hoc or unsigned binary's identity is its cdhash, which changes every build, while a signed build's designated requirement names the bundle id and certificate, which is stable. A `cargo run` binary is at most ad-hoc signed, so test capture from the bundle.
- **Reset a grant:** `tccutil reset ScreenCapture dev.notrino.app`
- **Later:** Developer ID signing and notarization come after the MVP.
- **Login Items:** from the bundle, Launch at login registers Nōtrino with `SMAppService`, and it shows in System Settings › General › Login Items (macOS may ask you to allow it there first). From `cargo run`, it writes `~/Library/LaunchAgents/dev.notrino.login.plist` instead, which launchd loads at the next login (nothing calls `launchctl`). The two are separate: the switch shows and changes only the one the running build uses, so turn it off from the same kind of build, or delete the plist by hand.

## Packaging and a fresh start

- `scripts/package.sh` builds a signed release and wraps it in `target/release/Nōtrino-<version>.dmg`.
- `scripts/fresh-start.sh` lists what it would clear, asks, and only on `yes` quits Nōtrino, resets its privacy grants (`tccutil reset All dev.notrino.app`) and moves these to the Trash (never deletes): `~/Library/Application Support/Notrino`, `~/Library/Application Support/jot` (the old app's settings, which a first launch would otherwise copy back), `~/Library/Logs/Notrino`, `~/Library/Caches/Notrino`, `~/Library/LaunchAgents/dev.notrino.login.plist`, `/Applications/Nōtrino.app` and `~/Notrino`. `~/Notes` is never touched. Run it only when you mean to lose this Mac's Nōtrino state.
- **Quitting:** it quits an installed bundle itself after you confirm. A `cargo run` copy is never killed: it tells you to quit it from its menu and run again.
- **Login item:** only the `cargo run` login agent plist is removed. A bundle's login item must be turned off in System Settings › General › Login Items.
- **Eject first:** eject the old disk image before re-packaging. `hdiutil create -ov` succeeds while an old image is mounted, and the mounted volume keeps the stale app.
- **Test order:** fresh start, package, drag Nōtrino to Applications from the disk image, open it.
