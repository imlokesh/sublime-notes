# Sublime Notes

Select text in any app, press a hotkey, and it's in a note. **Ctrl+Alt+C** turns the selection
into a new note; **Ctrl+Alt+A** appends it to the open note without leaving the app you're in.
Sublime Notes sits in the tray (the menu bar on a Mac) on Windows and macOS, and **Ctrl+Alt+N**
brings it up.

The notes are never "unsaved", like Sublime Text's hot exit. There is no save button: every
keystroke is stored as you type, and closing and reopening shows everything exactly as you left
it (open note, cursor, scroll). Notes live in a sidebar with nested folders.

![Sublime Notes in the Paper theme](docs/screenshot.png)

Ctrl+Z / Ctrl+Y undo and redo within the session, per note: the 30 most recently opened notes
each keep their own undo history while the app runs (older ones lose it when they're closed
to make room). There is no visible version history. The undo is the app's own, not the
browser's: WebView2 keeps one undo stack for the whole page, which would mix notes together.

Windows 10/11 (needs the WebView2 runtime, preinstalled on current Windows) and macOS 10.15 or
later (Apple Silicon and Intel). This README uses the Windows keys; on a Mac the app's
shortcuts are on Cmd instead of Ctrl (⌘N, ⌘P…), and **⋯ → Keyboard shortcuts** (F1) lists
them with the right symbols.

An independent project, not affiliated with Sublime Text or Sublime HQ.

## Install

Download `SublimeNotes-<version>-setup.exe` from the
[latest release](https://github.com/imlokesh/sublime-notes/releases/latest) and run it. It
installs for your user only (no admin prompt) into `%LOCALAPPDATA%\Programs\Sublime Notes`,
adds a Start menu shortcut, and can set the app to start with Windows. Running a newer setup
upgrades in place; it asks the running copy to quit first, and the copy saves before it goes.
Uninstall from Settings → Apps. Your notes in `%APPDATA%\sublime-notes` are kept.

### macOS

Download `SublimeNotes-<version>-macos.dmg` from the same release, open it and drag
**Sublime Notes** into Applications. It lives in the menu bar (and the Dock); the window's
close button hides it there, and Quit is in the menu bar icon's menu or ⌘Q.

The app isn't notarized by Apple, so the first launch is blocked: open **System Settings →
Privacy & Security** and click **Open Anyway** next to the message about Sublime Notes (or run
`xattr -dr com.apple.quarantine "/Applications/Sublime Notes.app"` once). Capturing selected
text needs Sublime Notes allowed under **Privacy & Security → Accessibility**: macOS asks the
first time you use a capture hotkey. Since the app is signed ad hoc, macOS may ask for that
permission again after an update. On a Mac the whole clipboard (images and files too) is put
back after a capture. Capture presses Cmd plus the key in the QWERTY C position, so on Dvorak or
Colemak it only works with the layout's "– QWERTY ⌘" variant. "Open at login" in the menu adds a LaunchAgent at
`~/Library/LaunchAgents/com.imlokesh.sublime-notes.plist`.

To build it yourself on a Mac: `sh macos/bundle.sh` (needs Rust and the Xcode command line
tools); the app and the .dmg land in `target/macos/`. GitHub Actions runs the same script
(`.github/workflows/macos.yml`) and attaches the .dmg to each published release.

### Build the installer

Needs Rust and [Inno Setup 6](https://jrsoftware.org/isinfo.php) (`winget install JRSoftware.InnoSetup`):

```powershell
cargo build --release
& "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe" installer\sublime-notes.iss
```

The setup lands in `target\installer\`. Its version is the one in `Cargo.toml`.

`sublime-notes --quit` asks a running copy to quit as the tray's Quit does (exit code 0 once
it's gone, 1 if it's still up after 8 s, e.g. because a note couldn't be saved).

## Global hotkeys

| Hotkey | What it does |
|---|---|
| Ctrl+Alt+N | Show the window, or hide it if it's in front |
| Ctrl+Alt+C | Copy the selected text in any app into a **new** note (and show the window) |
| Ctrl+Alt+A | **Append** the selected text to the open note (stays in the background) |

If another app already owns one of these, Sublime Notes says so when its window first opens
(also after starting hidden with Windows); change it in settings.json.

## In the app

| Keys | |
|---|---|
| Ctrl+N | New note (in the open note's folder) |
| Ctrl+P | Quick switcher |
| Ctrl+Shift+F | Search all notes |
| Ctrl+F | Find in this note (Enter / Shift+Enter or F3 / Shift+F3: next / previous) |
| Ctrl+Shift+E | Focus the sidebar (then arrows, Enter, F2 to rename a folder, Delete to trash) |
| Ctrl+Shift+Delete | Move the note to the trash (with Undo) |
| Ctrl+= / Ctrl+- / Ctrl+0 | Font size |
| Alt+Z | Word wrap |
| Ctrl+W | Hide the window |
| Ctrl+Z / Ctrl+Y (or Ctrl+Shift+Z) | Undo / redo |
| Ctrl+S | Nothing to do: says everything is saved automatically (or that a save is being retried) |
| F1 (or Ctrl+/) | All keyboard shortcuts |

The window's X hides it to the tray; minimize works as usual. Quit from the tray menu. If a
note can't be saved at that moment (the database is locked or the disk is full), Quit doesn't
exit: the window comes up with a red "Not saved" bar, and a second Quit exits anyway. Drag
notes and folders in the sidebar to move them; right-click for more.

## Themes

![The six themes: Paper, Graphite, Midnight, Fluent, Ember, Sublime](docs/themes.gif)

Pick one from the sidebar's **⋯** menu → **Theme**; it applies at once and is remembered.

| Theme | |
|---|---|
| Paper (default) | Light: warm off-white, ink text, terracotta accent |
| Graphite | Neutral near-black, violet accent |
| Midnight | Deep slate blue, sky-blue accent |
| Fluent | Windows 11 dark: grey layers, system blue, yellow folders |
| Ember | Warm charcoal, coral accent |
| Sublime | The original look: olive-dark with an amber accent |
| System | Paper while Windows is in light mode, Graphite in dark mode; follows a switch live |

The title bar goes light or dark with the theme. **⋯** → **Editor font** picks the note text's
typeface: **Mono** (the default; the `font_family` setting, Consolas unless you changed it),
**Sans** (Segoe UI Variable) or **Serif** (Charter, falling back to Georgia). Text size stays
on Ctrl+= / Ctrl+-.

## How capture works

The capture hotkeys wait until you let go of Ctrl/Alt/Shift, press Ctrl+C for the app in
front, read the text from the clipboard, then put your previous clipboard text back. Limits:

- Apps running as administrator ignore keystrokes from a normal app, so nothing is captured
  from them (run Sublime Notes elevated too if you need that).
- Only the clipboard's text (and HTML, if it had some) is put back. Other formats such as RTF
  are lost, so formatting copied from Word may paste as HTML or plain text afterwards. If the
  clipboard held no text at all (an image, files), the captured text stays on it instead.
- In consoles (Windows Terminal, cmd, PowerShell, mintty) it presses Ctrl+Insert instead,
  since Ctrl+C there would interrupt the running program.
- An app that takes more than half a second to copy counts as "no text selected"; if its copy
  lands within another second, your clipboard is put back over it.
- With Sublime Notes itself in front, Ctrl+Alt+C makes a new note from the editor's selection;
  Ctrl+Alt+A just says "Already in Sublime Notes".

## Data

Everything is in `%APPDATA%\sublime-notes\` (on macOS `~/Library/Application Support/sublime-notes/`;
tray → "Open data folder"):

| | |
|---|---|
| `notes.db` | All notes and folders (SQLite) |
| `backups\` | A copy of the database made once a day at startup; the newest 7 are kept |
| `settings.json` | Settings, see below |
| `log.txt` | Errors and housekeeping |
| `webview\` | WebView2's own data (Windows only) |

Trashed notes are deleted for good 30 days after they were trashed. A note that was empty when
you opened it (a fresh Ctrl+N) and is still empty when you switch to another note is deleted
right away instead of piling up as "Untitled"; a note you emptied yourself, or pinned, stays.
To restore a backup, quit
the app and copy a `backups\notes-YYYY-MM-DD.db` over `notes.db` (delete `notes.db-wal` and
`notes.db-shm` too).

## settings.json

Created with the defaults on first run; edit it by hand with the app closed (quit from the
tray), since the app rewrites it when the window moves or a setting changes in the app. If it isn't valid
JSON the app uses the defaults, and the first time it saves a setting it keeps your file as
`settings.json.bak`.

| Key | Default | |
|---|---|---|
| `hotkey_toggle` | `"Ctrl+Alt+N"` | Show/hide. Modifiers `Ctrl`, `Alt`, `Shift`, `Super`, then one key: `A`–`Z`, `0`–`9`, `F1`–`F24`, `Space`, `Backquote`… `""` turns it off |
| `hotkey_capture_new` | `"Ctrl+Alt+C"` | Selection → new note |
| `hotkey_capture_append` | `"Ctrl+Alt+A"` | Selection → end of the open note |
| `show_on_capture_new` | `true` | Bring the window up after a capture into a new note |
| `show_on_capture_append` | `false` | Same, for appends |
| `theme` | `"paper"` | `"system"`, `"paper"`, `"graphite"`, `"midnight"`, `"fluent"`, `"ember"` or `"sublime"`. Also ⋯ → Theme |
| `editor_font` | `"mono"` | `"mono"`, `"sans"` or `"serif"`. Also ⋯ → Editor font |
| `font_size` | `15` | Also Ctrl+= / Ctrl+- in the app |
| `font_family` | `"Consolas, 'Cascadia Mono', monospace"` | The editor font when `editor_font` is `"mono"`: any CSS font list |
| `word_wrap` | `true` | Also Alt+Z |
| `sidebar_width` | – | Set by dragging the sidebar edge |
| `window` | – | Last position and size, saved by the app |

## Building

```
cargo build --release
cargo test
```

The icon is `assets/icon.ico`, drawn by `python assets/make_icon.py` (Pillow) and embedded by
`build.rs`. The whole UI is `src/index.html`, embedded in the exe; debug builds have the
devtools (right-click → Inspect) and log IPC traffic to the console.
