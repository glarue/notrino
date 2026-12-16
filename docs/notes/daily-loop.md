# The daily loop: hand checks after each phase

Lines marked `(smoke)` may be skipped for an installed build whose smoke run passed (`docs/notes/smoke.md`), but
`(smoke)` never covers toast wording or how things look: check those by eye.

Run this after each phase's rebuild and reinstall (`scripts/package.sh`). About 30 minutes.
Tick the boxes as you go. Date of this run: ______   Phase: ______
Use a scratch notes folder, or notes you don't mind editing. The sync checks need a second computer, or a second
copy of the folder that the sync tool keeps in step.
Wording and keys follow the app and the other checklists. Where a key isn't settled, the line says what to do.

## Capture
- [ ] Press the global hotkey (⌘⇧Space unless changed): the panel opens over the app you're in, with the cursor in a blank editor.
- [ ] Type a line and press ⌘↩: the panel closes, the menu-bar icon pulses green, and the note is a new `.md` file in the notes folder. (smoke)
- [ ] Reopen the panel and press ⌥↑, then ⌥↩ on the newest note: the note opens for append, and the Save button reads "Append". Type a line and press ⌘↩: the toast says "Added to <time>", and the note file keeps its text and ends with the new line. (smoke)
- [ ] In the panel press ⌘⇧S (or the 📷 button): a thumbnail chip with × appears. Save: the note shows the picture, and the new file in the note's `.assets` folder in Finder is named `screen-<n>-<hash6>.png` (for example `screen-1-a1b2c3.png`).
- [ ] Open a note from Recent, put the cursor on its first line and press 📷: a screenshot line appears under it, and after ⌘↩ its file in `.assets` is `screen-<n>-<hash6>.png`.
- [ ] Drag a picture file from Finder onto the open panel: a drop line shows, the picture lands in the note, and its copy in `.assets` is in Finder.
- [ ] Copy a picture (for example from Preview) and press ⌘V in the panel: it attaches, and after saving its file is named `pasted-<n>-<hash6>.<ext>`.
- [ ] Type a line, press Esc: the panel closes, the toast says "Draft kept · ⌥⌘Z to restore", and no note file is made. (smoke)
- [ ] Reopen the panel and press ↺ (or ⌥⌘Z): your text is back. (smoke)
- [ ] In light and in dark, the panel footer's search, history (clock), camera and undo icons, and the search bar's magnifier, read clearly at the size they're shown, in the same line weight as the browse and picture icons beside them.

## Find
- [ ] In the panel press ⌘F and type a word from a note: results list with the match highlighted, and they follow what you type.
- [ ] In the same search type `#` and a tag: only notes with that tag show. Esc leaves search, then Esc closes the panel.
- [ ] Open the browse window (⌘⇧B, or the panel's browse button): it opens on Today and shows today's notes.
- [ ] Click a Day in the heat map or sidebar: that day's notes show, in order.
- [ ] Click a tag in the sidebar: the Tag page lists its notes and counts them.
- [ ] In browse, a note with **bold**, *italic*, ~~struck~~ and `code` text, a link to another note and a #tag reads styled, the link blue and the tag in its pill's color, both underlined. Click the link: it opens what its chip opens. Click the tag: its Tag page opens. Click, double-click and right-click the plain text beside them: the block is selected, edited (showing its Markdown) and shows its menu, as before.
- [ ] A note `#art is life` with `art` only inline shows no pill until selected; selected, `#art` × removes it.
- [ ] A note typed `Title⏎one⏎two` shows three lines in Browse, `Title` bold.
- [ ] Panel rows show **bold**, *italic*, `code`, ~~strike~~, links and colored #tags; a long row ends in '…'; a short row with an inline #tag has no pill for it.
- [ ] Inline `code` (in Browse and in panel rows) reads in Menlo on a faint tint with no outline, in light and dark; select across it and the selection still shows through the tint; in a row cut with "…" the tint stops where the text does, with none past the "…".
- [ ] A note opened from the list reads formatted, no chip in the bar; a key types at the end and shows the plain text.
- [ ] In a formatted note a web link opens the browser, a note link opens the note, #tag searches it.
- [ ] A note with a screenshot reads formatted with the picture in place; a click in the text after it edits there.
- [ ] A formatted note scrolls with ↑ ↓, Page Up/Down, Home and End (⇧ held too) and stays formatted; then a key types at the end. A list of a dozen items opens with its title in view.
- [ ] Drag a picture from Finder over a formatted note with a screenshot: it shows plain at once, with its drop line; dropped, the picture lands at that line.
- [ ] Click an app in the sidebar's Apps list: the App page lists the notes made over that app, with no add row.
- [ ] Press ⌘K, type part of a note's text, then a page name (a tag or day): picking a note opens its Day page scrolled to it and selected, and picking a page opens that page.

## Organize
- [ ] Select a block in browse and press Enter, change a word, press Esc: the block shows the change, and the `.md` file in Finder or Obsidian has it.
- [ ] Click `+ tag` on a block and add a tag: the pill shows on the block, and the note's front matter has the tag with its text unchanged.
- [ ] Right-click that pill and choose "Remove from this note": the pill goes, and the front matter loses the tag.
- [ ] On a Tag page for a tag used by one note, open ⋯ and choose "Rename tag…": the popup says "Renames #<tag> in 1 note". Rename it: the page follows to the new name, and the note's file has the new tag.
- [ ] In Browse, open Untagged, add a tag to all from ⋯, watch the count, then Undo: only those notes change back.
- [ ] Add a tag to a page of about 2,000 notes: note how long it takes, and capture a note with a screenshot from the panel meanwhile (it saves once the run ends).
- [ ] Start an Undo of a bulk change with the notes folder unavailable: the Undo comes back, and works once the folder is back.
- [ ] Right-click a block and choose "Delete" (or press ⌘⌫): the block goes, and the line under the toolbar says `Deleted "<first line>" · Undo`.
- [ ] Delete it again and press Undo within 8 s with Finder open: the block returns, and the note and its `.assets` folder are still at their paths.
- [ ] Delete a note with a picture and wait 8 s: it isn't in Finder's Trash. In Finder, press ⇧⌘. in the notes folder: `<stem>.md` and `<stem>.assets` are under `.notrino/trash/<date>-<id>/…`.
- [ ] In the panel, open a note whose first line runs past 40 characters from Recent: a red trash button sits right after ⋯. Click it: a prompt asks `Delete "<first line>"?`, naming the note by its whole first line, with `It stays in Recently Deleted for 30 days` under it and a red Delete. Press Esc: the prompt closes and the note stays open.
- [ ] Press ⇧⌘⌫ (or choose ⋯ → Delete Note ⇧⌘⌫): the same prompt opens. Press Return: the panel shows a blank new note with `Deleted "<first line>…" · Undo` on the footer line, and the delete commits about 8 s later. (smoke)
- [ ] After those 8 s, the note isn't in Finder's Trash: it waits in the notes folder under `.notrino/trash/<date>-<id>/…`. (smoke)
- [ ] Delete another note, then within 8 s press ⌥↑, and ⌘F with a word from it: it isn't in Recent or in the results. Click Undo on the footer line with the mouse: the note is open again for editing, and back in Recent and search.
- [ ] Delete a note with a long first line, then click the footer line's text (the pointer is a hand over it): a bubble above it shows the whole line, with the note's full first line. Press Esc: the bubble closes and the panel stays. Open it again and wait out the 8 s: it closes with the line.
- [ ] Delete a note whose first line is one short word (say `Hi`): `Deleted "Hi"` shows whole, the pointer stays an arrow over it, and a click on it opens nothing (a drag there moves the panel).
- [ ] Delete a note, then press Esc at once: the panel closes, and the note isn't in Finder's Trash: it waits under `.notrino/trash/<date>-<id>/…`.
- [ ] Reopen a draft from Recent (click its row): the red trash button's tip says `Discard draft ⇧⌘⌫`. Press ⇧⌘⌫: a prompt asks `Discard "<first line>"?` with a red Discard. Press Return: the box empties, and the footer line says `Discarded "<first line>"` with Undo. Click Undo: the draft is back in the box. Discard it again and wait 8 s: it's gone from Recent.
- [ ] With the panel open on Recent (⌥↑), delete a note in browse: it leaves Recent at once. Undo in browse: it's back.
- [ ] Open browse: a `Recently Deleted` row with a count sits under Conflicts. Open it: the note you deleted is listed with `Deleted … · 29 days left`. Click it: its text shows, and you can't type in it.
- [ ] On Recently Deleted, click Restore on the note: the line says `Restored "<first line>" · Show`, the note is back in the panel's Recent and on its Day page, and Show opens it there.
- [ ] On Recently Deleted, click Delete Now on one note: it's in Finder's Trash. Then ⋯ → Empty Recently Deleted…: the prompt counts the rest; Esc keeps them, and Return sends them to Finder's Trash. Set Settings → Keep deleted notes for to 0, delete a note and wait 8 s: it's straight in Finder's Trash.

## Stay responsive (phase 2)
- [ ] Type in panel search (⌘F) during a full rescan of an iCloud folder: the letters appear as typed.
- [ ] Type quickly in a long browse note on a slow folder: no stutter.
- [ ] Press ⌘↩ in the panel on a slow folder: the panel closes at once, and the icon's green pulse follows.

## Search
- [ ] In ⌘F, search `#` and a tag you use: each row shows the tag highlighted in its text when the note has it there, and its pill highlighted and first.
- [ ] In ⌘F, the empty field shows the operator hint; `app:` completes an app; `on:yesterday -#work` finds yesterday's notes without that tag.

## Spelling
- [ ] Right-click in the panel's editor, uncheck Check Spelling: the squiggles go at once, and Settings ▸ General shows it off; check it again: they return. A word in `code` is never underlined.

## Restart
- [ ] Leave a draft (type, then Esc), then quit from the menu-bar menu and relaunch: the newest note and its history are there, and ↺ still restores the draft.
- [ ] Open browse and look at Today after the relaunch: the same notes show as before, with no rebuild or error line.

## Updates (an installed release, with a newer one published)
- [ ] Once About says `Nōtrino <x.y.z> is ready.`, open the panel: the footer says `Nōtrino <x.y.z> is ready` with Restart for about 8 s. Close it and open it again: the line doesn't show.
- [ ] Type a line in the panel without saving, then choose Restart to Update (<x.y.z>) from the menu-bar menu (just above Quit): Nōtrino quits and opens again as <x.y.z> (About says so), and ↺ restores the line.
- [ ] With an update ready, quit Nōtrino from the menu-bar menu and open it again: it opens as <x.y.z> (About says so, with Check for Updates), the update applied as it started.
- [ ] With an update ready, open Nōtrino again while it runs (from Applications or Spotlight): Settings comes forward, and nothing restarts: About still says `Nōtrino <x.y.z> is ready.`
- [ ] Quit Nōtrino, add `"updating_to": "9.9.9"` to `update.json` beside `settings.toml`, and open it: within the first minute (or with Automatically check for updates off, as the check a minute after launch replaces the line), About says `Couldn't update: the update to 9.9.9 didn't apply`, with Check for Updates.
- [ ] Quit Nōtrino, open the DMG and open Nōtrino from its window, in place: About says `Updates are paused: Nōtrino is running from the disk image.` Choose Move to Applications… from the menu-bar menu (just above Quit); if Nōtrino is already in Applications, `Replace Nōtrino in Applications?` asks first, with Cancel the default: press Replace. Nōtrino quits and opens again from Applications, where About shows Check for Updates.
- [ ] With Nōtrino in Applications, quit it, open it from the DMG again and choose Move to Applications…: at `Replace Nōtrino in Applications?` press Cancel: everything stays as it was (Nōtrino runs on from the disk image, still paused, and the app in Applications is unchanged). Choose it again and press Esc: the same.
- [ ] Quit Nōtrino, download the DMG with a browser, copy Nōtrino from it into Downloads and open it there: About says `Updates are paused: Nōtrino is running from Downloads.` Choose Move to Applications… (press Replace if it asks): Nōtrino quits and opens again from Applications, and the copy in Downloads is in the Trash (an app it replaced is there too, as `Nōtrino (previous).app`).

## Sync (on the folder's own sync tool)
- [ ] On the second computer, edit a note's last line: after the tool syncs, the first computer shows the change in browse and in the panel without a relaunch. Then edit a note's last line on the first computer: the second shows it the same way.
- [ ] Edit different lines of the same note on both computers (one offline), then reconnect: both changes end up in the note, once each, with no question (if it asks instead, note it as a failure).
- [ ] Change the same line differently on both: the menu-bar icon says "A note needs your choice", and the sidebar shows `Conflicts` with a count.
- [ ] Open Conflicts, pick the note, and choose Keep this, Keep other or Keep both: the row goes, the note holds your choice, and the sidebar's `Conflicts` row is gone.

## 0.1.1 — unreleased
- [ ] With the panel low on the screen, press ⌥↑ and click a note with a photo: the card glides one way to the note's height as the list closes, with no pop or spring-back. Press Esc: it glides back as the list reopens.
- [ ] Drag the panel up against the menu bar and do the same: both edges glide, each one way, with no pop or spring-back, and Esc glides it back.
- [ ] Still against the menu bar, repeat with a short list (a notes folder with two or three notes): the card grows up to the menu bar first and then down, never jumping, and Esc glides it back the same way.
- [ ] Still against the menu bar, open the photo note from search (⌘F, type, click its row), then press Esc: the card glides each way with no jump, and its top never goes behind the menu bar.
- [ ] In the panel, type lines until the editor needs more room: the card grows at once with each line, no glide.
- [ ] Turn on Reduce Motion (System Settings ▸ Accessibility ▸ Display) and open the photo note from the list again: the card takes the note's height at once.
- [ ] In scrollback (⌥↑), a note with a screenshot shows a camera at the end of its row, a note with an attached picture shows a picture glyph, and a note with both shows the camera then the picture, each 12 px and dim.
- [ ] Dismiss a draft that has an attached picture and no screenshot: its row shows the picture glyph only.
- [ ] In Browse with thumbnails off, a note whose pictures are all screenshots shows the camera as its row's mark; one with an attached picture shows the picture glyph.
- [ ] Update from 0.1.0 with notes that have screenshots and attached pictures: on the first launch, scrollback shows the camera and picture glyphs at once, with no rebuild asked for (the index upgrades itself).
- [ ] Save a new note (⌘↩) in a light menu bar, then in a dark one: no text shows beside the icon, and a small green dot fades in and out over the mark's bottom dot, in about a second.
- [ ] Save twice quickly: the pulse starts over with the second save.
- [ ] Append to a note, and make a save fail (or lose its screenshot): "Added to …" and the error still show as text beside the icon.
- [ ] Make a save lose its screenshot, and while its line shows beside the icon, save another note: the line stays for its full time and the dot pulses. Again with Show menu-bar icon off (Settings ▸ General): the icon shows for the line, stays through the second save with the pulse, and goes only when the line ends.
- [ ] With Reduce Motion on (System Settings ▸ Accessibility ▸ Display), save a note: the green dot shows at once for the same time, then goes, without fading.
- [ ] Do the same with System Settings' Reduce Motion off and the app's own on (Settings ▸ Motion and lists ▸ Reduce motion: On): the dot shows without fading. Set it to Off with the system's on: the dot fades.
- [ ] With a line pinned on the icon (drafts waiting in memory), save a note: the line stays, and the pulse sits over the mark's dot, not over the text.

## Viewer memory (step 2)
- [ ] Zoom into the panorama and other large pictures from Browse and from the panel. Detail lands with no hitch, and the picture is upright, a turned photo included.
- [ ] Zoom back to fit, then step ←/→ while zoomed; each picture shows its own detail.
- [ ] Close and reopen within 30 s, then after 30 s, and zoom again each time. Nothing is blank or stale, and the app doesn't crash.
- [ ] Run `swift scripts/memwatch.swift` through a session like the 0.1.1 one. The spec's expected costs: about +215 MB settled and about +455 MB peak over the viewer at fit, +290 / +535 the first time after launch or a 30 s release.
