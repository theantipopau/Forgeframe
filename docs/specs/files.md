# Files app (Windows 11 style)

## Windows 11 reference behaviour

- File Explorer has an address bar with a search box to its right and a command bar beneath it.
- The command bar has New (folder, text file), Cut, Copy, Paste, Rename, Delete, Sort and View.
- Item menu: Cut, Copy, Rename, Delete, then Open and Properties. Empty-area menu: View, Sort by, New, Paste and Properties.
- Details view shows Name, Type, Date modified and Size, with day-first dates and a 12-hour clock.
- Delete moves items to the Recycle Bin, Shift+Delete deletes permanently after a confirm, and Ctrl+L focuses the address bar.

## Window and layout

- Client 512x384 at (80,48), title `Files`; sidebar Places `/disk`, `/ram` and
  `Recycle`, sidebar panel 8,74 96x264, list area 112,74 392x264, header 24 px, rows 24 px, status bar
  8,344 496x32.
- Address field 116,8 236x26; search field 356,8 148x26.
- Command bar row y=40 h=26: New 8..60 (main opens the folder prompt) with its
  arrow at 60..76 (opens the New menu), Cut 78..124, Copy 126..180, Paste
  182..244, Rename 246..316, Delete 318..388, Sort 390..444, View 446..500.
- In the Recycle Bin view the buttons are Restore 8..88, Empty 92..156, Delete
  160..230 (permanent), then Sort and View.
- All controls are logged in the layout check and fit inside 512x384 at every
  display scale.

## Address bar, search and focus

- Click the address field or press Ctrl+L to edit. Typing replaces an empty
  path field; Enter validates `/disk` or `/ram` and navigates. Invalid paths log
  `address error` and show `Path not found`.
- Click the search box or press Ctrl+F to filter the current folder as you
  type. Matching is case-insensitive substring on the displayed name. Each
  change logs `search query="..." matches=N`. Escape clears the filter.
- Navigation clears the filter except on a refresh (F5 or an action in the same
  folder).

## Command bar and menus

- New folder and New text file (empty file, validated name, no overwrite).
- Cut, Copy and Paste use an in-app clipboard: cut then paste renames (moves)
  on the same volume; copy then paste opens the destination-name prompt and
  uses the existing progress and cancel UI. Copying a folder creates the
  destination folder and recursively copies each file and subfolder with the
  same progress (`copy-progress` bytes and total) and cancel cleanup. Copy and
  paste are refused on `/ram` with
  `action-refused action=copy|paste reason=read-only`.
- Item context menu: Cut, Copy, Rename, Delete, Open, Properties (six items;
  Copy and paste are enabled for folders on `/disk` and disabled on `/ram`).
- Empty-area menu: View, Sort by, New, Paste, Properties (five items).
- Sort menu: Name (folders first, case-insensitive) or Date modified. View
  menu: Details (Name, Type, Date modified, Size) or List (Name with icon).
- Recycle item menu: Restore, Delete permanently, Properties.

## Shortcuts

Ctrl+C copy, Ctrl+X cut, Ctrl+V paste, Ctrl+A select all, F2 rename, Delete
move to Recycle Bin immediately without a confirmation prompt, Shift+Delete
permanent after confirm, Ctrl+Z undo the last delete from the Recycle Bin,
Alt+Left back, Alt+Right forward, Alt+Up parent, F5 refresh, Ctrl+Shift+N new
folder, Enter open, Backspace parent, Ctrl+L address bar, Ctrl+F search,
Escape clears search or closes a menu/prompt.

## Date modified and Properties

- FAT32 DOS timestamps are shown as `DD/MM/YYYY H:MM am` (day first, 12-hour
  clock), for example `22/12/2026 8:30 am`. `/ram` shows `--` when no timestamp
  exists.
- Properties shows Name, Type, Size in bytes and human units, Location,
  Created, Modified and Accessed. Values come from `SYS_STAT`.

## Recycle Bin

- Path `/disk/$RECYCLE.BIN`; index `/disk/$RECYCLE.BIN/INDEX.TXT`, one ASCII
  line per item: `stored|kind|original|time` where `stored` is `$R1`, `$R2`...
  and `kind` is `F` or `D`. Times are local `YYYY-MM-DD HH:MM:SS`.
- Normal Delete moves a file to the bin with `SYS_RENAME` on the same volume
  (same-volume rename, no copy) and appends the index line with fsync. Folders
  are moved with the same rename. Delete runs immediately with no confirmation.
  Ctrl+Z restores the last normal delete to its original path, removes its
  index line, drops the undo record and logs `undo name=... result=ok`.
- Shift+Delete keeps a confirmation prompt; Enter permanently removes the
  selected file or folder tree and Escape cancels.
- `/ram` is never recycled: delete is refused as read-only.
- Files hides `$RECYCLE.BIN` in the normal `/disk` listing by name. FAT32
  hidden/system `set_attr` (syscall 41) is on `main` in commit `616a029`, but
  this branch is based on `3305f7b`; Files does not call `set_attr` yet. This is
  recorded in `docs/specs/windows-parity.md`.
- Sidebar Recycle opens `/disk/$RECYCLE.BIN` and maps stored names back to
  original names. Restore renames to the original path (refuses if occupied),
  removes the index line and rewrites the index. Empty confirms, deletes each
  stored item, clears the index and keeps the folder and empty index file.
- On the second boot of the same disk image the bin and index still hold their
  items.

## Memory budgets

Files originally had a 4 KiB user stack page; the kernel now maps a 64 KiB
user stack (16 pages, still with one guard page below it). The earlier stack
overflow came from
large temporary buffers in `confirm_prompt`, `load_recycle_records` and the
recycle index writer. Those buffers now live in `static mut` storage:
`STATE` (entries, recycle records and history), `IO_BUF` (4 KiB copy chunk),
`INDEX_SCRATCH` (4 KiB index read), `NAME_SCRATCH` (256 B), `CONFIRM_A`,
`CONFIRM_B` and `CONFIRM_C` (3 x 128 B paths), `CONFIRM_NAME` (96 B),
`CONFIRM_ENTRY` (one `Entry`), `CONFIRM_REC` (one `RecycleRec`) and `LOG_BUF`
(512 B), `SEARCH_LOG_PENDING` and folder-copy/undo fields in `STATE`. Static
writable storage in the built ELF is 37,192 B (`.data` 25,760 B + `.bss`
11,432 B, about 36.3 KiB). The ELF is 214,672 B against the kernel 256 KiB
(262,144 B) spawn limit, leaving 47,472 B (46.4 KiB) headroom.

## Gate

`scripts/m4l_test.py` drives the M4L disk image with QMP input: cut, copy,
paste, rename, delete to bin, restore, empty, search filter, editable address
bar, each shortcut, sort by Date modified, Properties values, context menus,
list view, restart on the same disk image with bin survival, and a clean host
FAT32 check. `scripts/m4l2_test.py` adds the Files parity checks: normal Delete
without confirmation, Shift+Delete confirm and cancel, Ctrl+Z undo of a
Recycle Bin delete, recursive folder copy with progress, and exact 200
unpaced characters in the search field.
