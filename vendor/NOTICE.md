# Vendored crates

## Slint

`vendor/i-slint-core` and `vendor/i-slint-backend-winit` are Slint 1.18.1 by SixtyFPS GmbH, offered under
`GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0`. The license texts are in each
crate's `LICENSES/` folder. Both are modified as each crate's `NOTRINO-PATCH.md` describes.

Nōtrino's builds use them under the Slint Royalty-free Desktop license, whose "About Slint" credit the About window
shows.

Nōtrino's modifications to these two crates are offered under the same three licenses as Slint itself.

## GPUI

`vendor/gpui_renderer_d3d11` is GPUI's Direct3D 11 renderer, version 0.3.0, by Zed Industries, Inc., licensed under the
Apache License 2.0. The license text is `vendor/gpui_renderer_d3d11/LICENSE-APACHE`. It is modified as the crate's
`NOTRINO-PATCH.md` describes; the changed files say so where they were changed. Nōtrino's modifications to it are offered
under the same license.

## Nōtrino

Nōtrino's own code (everything outside `vendor/`) is MIT, see `LICENSE`.
