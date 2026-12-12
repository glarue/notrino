# Nōtrino mark and wordmark

Every line in the mark comes from the 1970 bubble-chamber photograph of the first neutrino seen in a hydrogen bubble chamber (Argonne National Laboratory, November 13, 1970; public domain).

## Files
- `notrino-mark.svg`, `notrino-mark-light.svg`: the app icon (the chosen mark: full left stem at 45%).
- `notrino-mark-bare.svg`: the bare mark, without the added stem (ν).
- `notrino-menubar-template.svg`, `notrino-menubar-template-bare.svg`: monochrome template images for the menu bar. The menu-bar copy draws the left stem at 75%, since 45% vanishes at 18 pt.
- `notrino-menubar-22.png`, `notrino-menubar-44.png`: that template rendered for the app (tray-icon shows it 22 pt tall; the app embeds the 44 px copy as `crates/notrino/assets/menubar-icon-44.rgba`).
- `notrino-wordmark.svg`, `notrino-wordmark-dark.svg`: the wordmark, with the traced curl as the macron.
- `notrino-wordmark-subdued.svg`, `notrino-wordmark-subdued-dark.svg`: the wordmark with the subdued (scalloped) macron.
- `tracks.json`: the fitted tracks (photo pixels), the collision point, and the transform to the mark.
- `curl.json`: the hand trace of the curl, the refined curve, and the subdued macron.

## The derivation, briefly
- The proton, μ-meson and π-meson tracks were traced and fitted (within 0.15–0.32 px of each stroke's center); they meet within 0.05 px at (562.5, 290.1).
- The mark is those curves rotated 36.8° clockwise and scaled by 0.457. The proton's full length sets the N's height; the μ-meson is cut at that height. The left stem is the only added line, at 45% opacity.
- The macron is the electron curl straight above the collision point, traced by hand, snapped to the strokes and smoothed with its small hooks kept.

The wordmark's lettering is Helvetica Neue Light as a stand-in; outline the final face before production use.

`notrino-wordmark.png` and `notrino-wordmark-dark.png` are the two wordmarks rendered at 1440×520 (resvg, with the text in
Helvetica Neue) for the repository page, where the SVGs' text would fall back to another font.
