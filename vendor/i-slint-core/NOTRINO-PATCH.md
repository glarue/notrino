# Nōtrino's patch to i-slint-core 1.18.1

This is the crates.io release of `i-slint-core` 1.18.1. It is patched in through `[patch.crates-io]` in the workspace
`Cargo.toml`. The patch makes four changes to Slint's built-in text elements, each edit marked `NOTRINO PATCH`:
1. `StyledText`'s pointer handling: what isn't on a link reaches what is under the text, and a double click opens a
   link once (`items/text.rs`).
2. A `StyledText` with `max-lines: 1` elides (`items/text.rs`).
3. A left press over a `Text` or `StyledText` records where in its text it landed (`items/text.rs`,
   `textlayout/sharedparley.rs`, `styled_text.rs`).
4. Inline `code` in a `StyledText` is Menlo on a faint tint, with no outline (`textlayout/sharedparley/shaping.rs`,
   `draw.rs`, `layout.rs`).

It is also checked in as `notrino.patch`, a diff that `patch -p1` applies in this directory.

## 1. StyledText pointer handling

### The bug

Stock `StyledText` accepts every `Pressed`, `Released` and `Moved` event in its bounds, whether or not it is over a link
and whatever the button. So nothing under a `StyledText` is clickable or hovered: Browse draws note lines with it, and
would lose click-to-select, double-click-to-edit, the right-click menu and the hover tint on every block. And
`link-clicked` fires on each click of a double click, so a double click on a link opens it twice.

### The fix

In the one function, `StyledTextItem::input_event`:
- A left press over a link, and a move over one, are the text's: the cursor becomes the pointer and the event is
  accepted, as upstream.
- A left release over a link is accepted too, and calls `link-clicked` only on a single click (`click_count` 0; Slint
  counts a double click's second click as 1). So a double click opens the link once.
- Everything else is ignored, so what is under the text gets it: any event not over a link, and any button but the left.

By design, a quick second click on the same link (at the same place, within Slint's double-click interval:
`Platform::click_interval`, 500 ms by default) is swallowed. Slint counts it as a double click's second click
(`click_count` 1), so it opens nothing; and its press and release over the link are the text's, so nothing under the
text gets it either.

## 2. A one-line StyledText elides

### Why

The panel draws each history row as a `StyledText { max-lines: 1; }` and relies on Slint to cut it to the row. Stock
`StyledText` always word-wraps and clips (its `wrap` and `overflow` are fixed, not properties), so with `max-lines: 1` it
shows the first wrapped line, cut at a word with no "…", and can't shrink below its longest word.

### The fix

`StyledTextItem`'s `RenderText::wrap` and `overflow`: with `max-lines: 1` they are `NoWrap` and `Elide`, so the text
lays out and draws as a `Text` with `wrap: no-wrap; overflow: elide`: one line, "…" at the cut, and as narrow as the
"…". Any other `max-lines` keeps `WordWrap` and `Clip`, as upstream.

## 3. A press records where it landed

### Why

A click on a line of the panel's reading view (a note drawn formatted, in Browse's look) puts the editor's caret where it
landed. The click goes to a `TouchArea`
under the line (a non-link press falls through a `StyledText`, by change 1; a `Text` never takes one), and that
`TouchArea`'s grab means the release never reaches the text. Slint has no way to ask a `Text` or `StyledText` which
text position is under a point.

### The fix

- `styled_text.rs`: `PressOffset { text, offset }` and `take_press_offset()`, over a thread-local. `take` clears it; the
  next press replaces it.
- `items/text.rs`: `record_press_offset`, called by `Text` (Slint's `SimpleText` and `ComplexText`) and `StyledText`
  from `input_event_filter_before_children`. That filter sees every event over the item before anything handles it (a
  `Text`'s `input_event` is never called: its filter returns `ForwardAndIgnore`). On a left press it stores the item's
  plain text (`text`, or `get_raw_text` of the styled text) and the byte offset in it of the caret spot nearest the
  press. Each filter returns what it did before, so recording changes nothing about the event: a link still opens, a
  non-link press still falls through.
- `textlayout/sharedparley.rs`: `byte_offset_under_cursor`, beside `link_under_cursor`. It lays the text out as that
  does, takes the paragraph under the press, asks `parley::editing::Cursor::from_point`, and adds the paragraph's start
  in the plain text. A styled paragraph's `range` is `0..0`, so its start is counted from the paragraphs before it and
  the `'\n'` that `get_raw_text` puts between each.

Where the text shows nothing (below a `max-lines` cut, or a styled text without paragraphs), a press stores nothing,
clearing an earlier one. Texts that overlap under a press each record it, front to back, so the backmost one's stays.

## 4. Inline code in Menlo on a faint tint

### Why

Stock draws inline `code` in the generic monospace (Courier on macOS) at 85% size inside an outlined gray box. It reads
as a boxed widget and doesn't match the app's fenced code blocks (Menlo 13px on `#ffffff0f`).

### The fix

- `shaping.rs`: the `Style::Code` arm pushes the family list `Menlo`, then the generic monospace (for a Mac without
  Menlo); `INLINE_CODE_FONT_SCALE` is 13/15, so code is 13px in 15px text.
- `draw.rs`, `draw_inline_code_backgrounds`: no outline. The fill is white at alpha 20 when the text is light
  (luminance > 140, as before) and black at alpha 16 when it is dark; `Theme.row-hover` is alpha 15, and these sit a
  touch above it as they lie under glyphs. It reaches 2 logical px past the glyph run on each side, kept inside the
  text's box (`Layout::box_width`; a clipping text would cut the rounded corners) and ending where the "…" cuts a
  one-line text (`Layout::drawn_run_end`, which must track `glyphs_with_elision`). It is drawn only: layout, line height, selection, hit-testing and change 3's press offset are unchanged. Corner radius as before
  (height x 0.22, clamped to 2-5 logical px).

## The tests

`cargo test -p notrino --lib styled_probe` (`crates/notrino/src/styled_probe.rs`):
- `a_click_beside_a_link_reaches_what_is_under_it` (change 1) clicks, double clicks and right clicks beside a link and
  on it, with a `TouchArea` under the text. It fails on stock Slint.
- `a_styled_line_wraps_to_the_height_of_its_plain_text` checks the heights Browse relies on, and passes on both.
- `a_one_line_styled_text_elides_instead_of_wrapping` (change 2): a `max-lines: 1` styled line at 100px stays one line
  tall and is as narrow as a `Text` with `overflow: elide` can be. It fails on stock Slint, whose minimum width is the
  line's longest word (52px against 14px); the height is one line on both, as stock `max-lines` caps it.
- `inline_code_is_menlo_at_thirteen_fifteenths` and `inline_code_keeps_the_line_height` (change 4): a 15px styled text
  of only inline code is as wide (within 1px) as a 13px Menlo `Text` of the same characters, and a styled line with
  inline code wraps to the plain text's height (at widths where no line holds only code, which is shorter than body
  text). The Menlo probe uses 144 characters, as Menlo and Courier differ by under 1px in 36. The first fails on
  stock Slint (Courier at 12.75px, about 25px narrower).
- `a_press_on_styled_text_records_its_byte_offset`, `a_press_on_text_records_its_byte_offset` (a `SimpleText` and a
  `ComplexText`) and `a_press_on_a_link_records_it_and_still_opens_it` (change 3) press at the start, middle and past
  the end of a line, on a styled text's second paragraph, and on a link; the press still reaches the `TouchArea` under
  the text, or opens the link once. They don't build on stock Slint, which has no `take_press_offset`.

## Internal APIs

The app also calls `i_slint_core::styled_text::get_raw_text` (`lines::styled`), to read a styled line back
and draw it plain when Slint reads it as other text than the line's. It is internal to `i-slint-core` and outside
Slint's semver promise; it is why `crates/notrino/Cargo.toml` depends on `i-slint-core` directly. A Slint release can
change or drop it without notice, and the build then fails there. `take_press_offset` is this patch's own, and is gone
with it.

## A Slint bump

To move to a new Slint release while this patch is still needed:
1. Put the crates.io release of `i-slint-core` that the new `slint` pins in `vendor/i-slint-core`, in place of this one
   but for this file and `notrino.patch`. This unpacks it as `i-slint-core-X.Y.Z/`:
   ```
   curl -L https://static.crates.io/crates/i-slint-core/i-slint-core-X.Y.Z.crate | tar xz
   ```
   Commit it unchanged, so the patch reads as a diff against upstream.
2. Reapply the edits, in `vendor/i-slint-core`:
   ```
   patch -p1 < notrino.patch
   ```
   When a hunk doesn't apply, make the edit by hand (see each change's fix), commit it, and write `notrino.patch` again
   from the repository's root, `<unchanged>` and `<patched>` being the two commits:
   ```
   git diff --relative=vendor/i-slint-core <unchanged> <patched> -- vendor/i-slint-core/items/text.rs vendor/i-slint-core/textlayout/sharedparley.rs vendor/i-slint-core/textlayout/sharedparley/shaping.rs vendor/i-slint-core/textlayout/sharedparley/draw.rs vendor/i-slint-core/textlayout/sharedparley/layout.rs vendor/i-slint-core/styled_text.rs > vendor/i-slint-core/notrino.patch
   ```
3. Bump `i-slint-core` in `crates/notrino/Cargo.toml` to the new version, as `slint` is bumped there.
4. Run `cargo test -p notrino --lib styled_probe`: every probe passes on the patched copy. Then all of
   `cargo test -p notrino`. Check that `Layout::drawn_run_end` (change 4) still mirrors the horizontal test of
   `glyphs_with_elision`, as the tint ends where the glyphs do.
5. Update the version in this file.

## Upstream

To be sent. The issue or PR link goes here once there is one.

## Removing it

Drop the `[patch.crates-io]` entry, the `exclude` entry and this directory once upstream has the first three
changes (change 4 is the app's look; it goes too, or moves to app code): an event that isn't on a link reaches what is
under the text, and a double click opens a link once; a one-line `StyledText` that elides; and a way to learn where in
a `Text` or `StyledText` a press landed, which the app's reading view and the press probes then call in place of
`take_press_offset`. The probe tests stay and say whether upstream does.
