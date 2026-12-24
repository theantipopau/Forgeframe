# Windows 11 parity

Forgeframe must feel immediately familiar to a Windows 11 user: the same
placement, function names, shortcuts, gestures and defaults. Only the identity
differs (icons, logo, wallpaper, sounds, fonts, app names; no Microsoft assets
or names).

Before designing any UI, write a 3 to 5 line "Windows 11 reference behaviour"
note in its spec. If a task is silent, copy Windows. A deviation needs a
written reason (unsafe, impossible, or a deliberate improvement) in this file.

Status values: **Done** (implemented and gated), **Planned** (accepted gap
with an owner), **Deviation** (deliberately different; reason required).

## Windows 11 reference behaviour (M4L-3)

Windows 11 Terminal runs command-line programs in the window, streams their
output, forwards typed input, and uses Ctrl+C to copy a selection or interrupt
the running program. Its taskbar tray shows connected, no-link and no-IP
network glyphs with a hover tooltip, and Quick Settings shows the connection
name and address. Forgeframe follows these behaviours for Ethernet only.

## Shell

| Windows 11 behaviour | Forgeframe status | Reason | Owner |
| --- | --- | --- | --- |
| Centred taskbar with Start, pinned apps, running apps, tray and clock | Done | M4C shell, verified by M4C/M4E/M4J gates | Agent 2 |
| Start menu with pinned grid, Search, Recommended/recent and All apps | Planned | All apps not built yet | Agent 2 |
| Start Power button (Sleep, Shut down, Restart) | Planned | M4M Start Power uses the shell shutdown syscall | Agent 2 |
| Taskbar clock shows time and date | Planned | Time only in M4C; date text arrives with taskbar polish | Agent 2 |
| Show desktop corner at the far right of the taskbar | Planned | Not built yet | Agent 2 |
| Win+I opens Settings; Win+R Run; Win+V clipboard history; Win+Tab Task View; Win+arrows snap/focus; Ctrl+Shift+Esc Task Manager | Planned | Win+E, Win+D, Win+A, Win+N and Alt+Tab are Done; these are M4M | Agent 2 |

## Files

| Windows 11 behaviour | Forgeframe status | Reason | Owner |
| --- | --- | --- | --- |
| Command bar: New (folder, text file), Cut, Copy, Paste, Rename, Delete, Sort, View | Done | M4L single-window command bar with work icons; New is a split button (left: New folder, arrow: menu) | Agent 2 |
| Search box right of the address bar filters the current folder as you type | Done | M4L search field with substring, case-insensitive filter and match log | Agent 2 |
| Editable address bar: click to type, Enter goes, Ctrl+L focuses | Done | M4L path field; only `/disk` and `/ram` trees are accepted | Agent 2 |
| Shortcuts: Ctrl+C/X/V/A, F2, Delete, Shift+Delete, Alt+Left/Right/Up, F5, Ctrl+Shift+N, Enter, Backspace, Ctrl+L | Done | M4L gate exercises each shortcut | Agent 2 |
| Delete moves files to the Recycle Bin without a confirmation prompt | Done | M4L2 normal Delete moves to `/disk/$RECYCLE.BIN` immediately; Shift+Delete keeps its confirmation; `/ram` stays read-only | Agent 2 |
| Shift+Delete permanently deletes after a confirmation prompt | Done | M4L2; Escape cancels, Enter permanently deletes; `/ram` stays read-only and is never recycled | Agent 2 |
| Ctrl+Z restores the last delete from the Recycle Bin | Done | M4L2 restores the last normal Delete to its original path and removes its index line | Agent 2 |
| Recycle Bin lives at the volume root with hidden/system attributes and an index | Done | M4L/M4L2 Files marks `/disk/$RECYCLE.BIN` hidden+system with `set_attr` syscall 41 and records `/disk/$RECYCLE.BIN/INDEX.TXT` with original path, kind, stored name and time; folders move with same-volume rename and store `D` | Agent 2 |
| Recycle Bin view offers Restore and Empty | Done | M4L sidebar Recycle view, Restore button, Empty with confirmation, Delete permanently | Agent 2 |
| Item context menu top group Cut, Copy, Rename, Delete, then Open, Properties | Done | M4L six-item menu | Agent 2 |
| Empty-area context menu View, Sort by, New, Paste, Properties | Done | M4L five-item menu | Agent 2 |
| Details view with Name, Type, Date modified, Size; List view; Sort by Name or Date modified | Done | Date modified uses day-first Australian order and 12-hour clock (`22/12/2026 8:30 am`) | Agent 2 |
| Properties dialog: name, type, size, location, Created, Modified, Accessed | Done | M4L reads FAT32 timestamps from stat | Agent 2 |
| Copy and paste files with progress and cancel; cut then paste moves | Done | M4L2 copy uses the existing progress and cancel UI; cut then paste moves folders on the same volume | Agent 2 |
| Copying directories recursively | Done | M4L2 creates the destination folder and copies files and subfolders recursively with `copy-start kind=dir`, progress bytes and cancel cleanup; the copy lists as a folder | Agent 2 |

## Editor

| Windows 11 behaviour | Forgeframe status | Reason | Owner |
| --- | --- | --- | --- |
| Find, Replace and Go to line | Planned | M4I Editor has selection, clipboard, undo/redo, word wrap and Save; find/replace/goto are not built yet | Agent 2 |
| Ctrl+F, Ctrl+H, Ctrl+G shortcuts | Planned | Follows the find/replace/goto work | Agent 2 |
| File Open/Save/Save As, unsaved-changes prompt, LF/CRLF preservation | Done | M4I/M4J gates | Agent 2 |
| Tab inserts four spaces; no rich text | Deviation | Deliberate simple plain-text editor within the 64 KiB file limit | Agent 2 |

## Terminal

| Windows 11 behaviour | Forgeframe status | Reason | Owner |
| --- | --- | --- | --- |
| Ctrl+C copies selected text, otherwise interrupts the running command | Done | M4L-3: selection copies, running program gets `SYS_KILL` and `killed: killed-by-parent`; no selection or program keeps cancel-line | Agent 2 |
| Ctrl+V pastes clipboard text | Done | M4J shared desktop clipboard paste | Agent 2 |
| Terminal runs shell built-ins with scrollback | Done | M4H; M4L-3 runs `/disk/bin` programs over pipes with bounded 512-line scrollback and `killed: <reason>` | Agent 2 |
| Terminal runs commands with redirected stdin/stdout and event-driven output | Done | M4L-3: two pipes, `spawn_stdio`, `wait_event` with compositor channel and output pipe; one direct child | Agent 2 |

## Settings

| Windows 11 behaviour | Forgeframe status | Reason | Owner |
| --- | --- | --- | --- |
| Left navigation categories | Planned | M4M adds the Settings left navigation | Agent 2 |
| Search box to find settings | Planned | M4M | Agent 2 |
| Win+I opens Settings | Planned | Missing Win shortcut, tracked in the shell shortcuts table | Agent 2 |
| Theme, accent, wallpaper and read-only System information | Done | M4K Settings app, live changes and persistence | Agent 2 |

## Start

| Windows 11 behaviour | Forgeframe status | Reason | Owner |
| --- | --- | --- | --- |
| Centred panel with pinned apps and recent items | Done | M4C shell Start | Agent 2 |
| All apps list | Planned | M4M Start work | Agent 2 |
| Power button (Shut down, Restart) | Planned | M4M; needs shell shutdown syscall 35 | Agent 2 |
| Search box filtering apps | Planned | Start search is not built yet | Agent 2 |

## Taskbar

| Windows 11 behaviour | Forgeframe status | Reason | Owner |
| --- | --- | --- | --- |
| Centred pinned and running app buttons with focus indicators | Done | M4C shell, checked by M4C/M4J | Agent 2 |
| Clock shows time and date | Planned | Date arrives with taskbar polish | Agent 2 |
| Show desktop corner at the far right | Planned | Not built yet | Agent 2 |
| Quick Settings with Wi-Fi, volume, power/battery and Do Not Disturb | Done | M4C; M4L-3 network tile is display-only Ethernet name and IPv4 (no Wi-Fi); Sound and Power still `Unavailable` | Agent 2 |
| Tray network icon states (connected, no link, no IP) and hover tooltip with address | Done | M4L-3: distinct geometric glyphs, tooltip above the tray Quick Settings button; wired only | Agent 2 |
| Notification centre with dismiss | Done | M4C notifications | Agent 2 |

## Desktop

| Windows 11 behaviour | Forgeframe status | Reason | Owner |
| --- | --- | --- | --- |
| Desktop icons (Recycle Bin, This PC, user folders) | Planned | Not built yet; M4M/desktop icons later | Agent 2 |
| Desktop right-click menu (View, Sort by, Refresh, New) | Planned | Not built yet | Agent 2 |
| Wallpaper, accent, light/dark and high-contrast themes | Done | M4D/M4G/M4K | Agent 2 |

## Window chrome

| Windows 11 behaviour | Forgeframe status | Reason | Owner |
| --- | --- | --- | --- |
| Left-aligned app icon and title; minimise, maximise, close on the right | Done | M4A/M4G window chrome | Agent 2 |
| Click to focus, drag by title bar, close button | Done | M4A/M4B/M4H | Agent 2 |
| Alt+Tab focus cycling | Done | M4B compositor; overlay UI remains Planned for M4M | Agent 2 |
| Maximise/restore and snap layouts | Planned | Window buttons draw, snap layouts are not built | Agent 2 |
| Unsaved or active copy close confirmation | Done | M4H close protocol | Agent 2 |

## Shortcuts

| Windows 11 behaviour | Forgeframe status | Reason | Owner |
| --- | --- | --- | --- |
| Win opens Start; Win+E opens Files; Win+D shows desktop; Win+A opens Quick Settings | Done | M4B/M4C/M4J | Agent 2 |
| Win+N opens notifications; Win+L reserved; Alt+F4 closes; Alt+Tab cycles | Done | M4B/M4C/M4J | Agent 2 |
| Win+I opens Settings | Planned | Missing Win shortcut (M4M) | Agent 2 |
| Win+R opens Run | Planned | Missing Win shortcut (M4M) | Agent 2 |
| Win+V opens clipboard history | Planned | Missing Win shortcut (M4M) | Agent 2 |
| Win+Tab opens Task View | Planned | Missing Win shortcut (M4M) | Agent 2 |
| Win+arrows snap or focus windows | Planned | Missing Win shortcut (M4M) | Agent 2 |
| Ctrl+Shift+Esc opens Task Manager | Planned | Missing shortcut; Task Manager is M4M | Agent 2 |
| Ctrl+Alt+Delete security options | Deviation | Not safe or useful without a login/security subsystem; reserved and not offered | Agent 1 |
| Files shortcuts (Ctrl+C/X/V/A, F2, Delete, Shift+Delete, Alt+Left/Right/Up, F5, Ctrl+Shift+N, Ctrl+L) | Done | M4L Files; see the Files table | Agent 2 |
| Editor Ctrl+A/C/X/V/Z/Y/S and Ctrl+Shift+S | Done | M4J | Agent 2 |
| Terminal Ctrl+V paste and Ctrl+C copy-or-interrupt | Done | M4J paste; M4L-3 selection-aware Ctrl+C and direct-child kill | Agent 2 |
