# Hand check on Windows

For whoever runs the unsigned Windows build of the GPUI app on a Windows PC. It runs only in a throwaway sandbox: it
can't reach your notes, your settings or your Recycle Bin, and the script removes the sandbox when you're done.

## Set up
1. Download the `notrino-gpui-win` artifact and unzip the whole thing into one folder. It holds `notrino-gpui.exe`,
   `notrino-bench.exe`, `handcheck.ps1` and this note. Keep the three files together: the script looks for
   `notrino-bench.exe` beside itself.
2. The files are unsigned, so SmartScreen may stop them ("Windows protected your PC"): choose **More info > Run
   anyway**. Unblocking the zip first (Properties > **Unblock**) covers every file in it.
3. Open PowerShell in that folder and run:
   ```powershell
   powershell -ExecutionPolicy Bypass -File handcheck.ps1 -Exe .\notrino-gpui.exe
   ```
   The script makes the sandbox with 2000 seeded notes, starts the app there and waits.

## What to try
- **Open the panel:** Ctrl+Alt+Shift+J (the sandbox registers no other shortcut).
- **Tray:** the Nōtrino icon sits in the notification area (you may need to open the hidden icons with the up arrow).
  A left click opens the panel; a right click opens the menu, which has Quit. Quitting is how you finish. The script then removes the sandbox.
- **Typing:** use the panel as you would. Note anything that looks wrong or feels slow. The GPUI build is so far a
  plain text field (no tags, Browse or Settings yet).
- **Resize probe:** the **Resize probe** button at the panel's bottom right (or Ctrl+Shift+G, unless another app has taken
  it). Each press grows the panel at its top and the next shrinks it back: press it 20 times or so, and watch. The text
  field and the button must stay where they are, with nothing of the "room" band over them and no moment
  where the panel is see-through. Your eyes decide: the line the script prints when the app has quit
  (`resize probe: <n> runs, <m> not clean`) says only whether the app drew every frame at the right size, not what the
  screen showed.
  While the probe has grown the panel, any blur doesn't follow the new size yet (a known gap): judge the blur with the
  panel at its normal size.
- **Window behavior:** `-Behavior hide_on_click_away` (the default, as on a fresh install), `normal` or `always_on_top`:
  ```powershell
  powershell -ExecutionPolicy Bypass -File handcheck.ps1 -Exe .\notrino-gpui.exe -Behavior always_on_top
  ```
  With `hide_on_click_away`, clicking away from the panel hides it; try that with text typed in the field.
- `-Keep` leaves the sandbox (notes, settings, trace, output) and prints its folder; delete the folder when you're done.
  `-Notes 500` seeds fewer notes.

## The bench run
```powershell
powershell -ExecutionPolicy Bypass -File handcheck.ps1 -Exe .\notrino-gpui.exe -Bench [-Rounds 3] [-Cycles 20]
```
Per round it starts the app in a fresh sandbox, shows the panel with a test shortcut, types into it, hides it and
measures it idle, then removes the sandbox. It runs with `normal` window behavior; `-Behavior` is for the hand check only. **Don't touch the keyboard or the mouse until SUMMARY appears** (about five
minutes for the defaults); keys are sent only to the app's own window, but a click elsewhere spoils the round. Close any
other copy of the app first. The screen is kept awake meanwhile. Plug in the PC and turn off battery saver.

## What to send back
- For the hand check: `results-<run id>.txt`, written beside `handcheck.ps1` (it holds the app's own output, such as a
  refusal, the warnings and errors from its log, the `resize probe:` line and the exit code), plus what you saw that
  looked wrong or felt slow, and whether the tray icon, the shortcut and Quit worked.
- For `-Bench`: `results-<run id>.txt` and `results.jsonl`, both written beside `handcheck.ps1`.
- Any warning or error the script itself showed in the PowerShell window: not all of those reach the files.
