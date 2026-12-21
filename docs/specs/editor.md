# Editor

`/disk/bin/editor` is a Notepad-style text editor built on the shared
Forgeframe toolkit and the embedded Forgeframe Console font. It is a
multi-window app: each Editor process owns one 720x480 logical window with a
text area, File and Edit menus, a word-wrap toggle and a status bar.

## Layout

- **Title bar:** shows the file name, with ` *` appended while the document has
  unsaved changes (for example `saved.txt *`). New documents are `Untitled`.
  The toolkit title bar carries the minimise, maximise and close buttons.
- **Menu bar:** `File` (New, Open, Save, Save As), `Edit` (Undo, Redo, Cut,
  Copy, Paste, Select All) and a `Wrap: on` / `Wrap: off` toggle.
- **Text area:** 88 columns by 26 rows at 100 percent scaling, using the 8x16
  console face. Invalid UTF-8 bytes render as U+FFFD.
- **Status bar:** line, column, line ending (`LF` or `CRLF`), `UTF-8`, and the
  byte count. `/ram` documents also show that they are read-only.

All logical coordinates scale with the compositor display scale.

## Editing

- **Cursor movement:** arrow keys, Home/End, Ctrl+Home/Ctrl+End,
  PageUp/PageDown and mouse clicks. The status bar line and column use
  1-based line and column numbers, and columns count UTF-8 characters.
- **Selection:** hold Shift with movement keys and Home/End, or drag with the
  left mouse button. A normal click or non-Shift move clears the selection.
- **Clipboard:** Cut (`Ctrl+X`), Copy (`Ctrl+C`), Paste (`Ctrl+V`) and
  Select All (`Ctrl+A`) use the shared desktop clipboard service in the
  compositor. The clipboard holds plain UTF-8 text up to 4096 bytes, has an
  explicit owner process and is cleared when the owner exits. Editor sends
  its text through its own 4 KiB shared-memory page; the compositor maps a
  copy and never reads Editor memory. Paste is asynchronous: Editor requests
  the text, then applies `MSG_CLIPBOARD_DATA`. An empty clipboard logs
  `paste bytes=0` and shows `Clipboard is empty`.
- **Context menu:** right-click inside the text area opens a four-item menu
  (Cut, Copy, Paste, Select All) drawn with the shared toolkit `ContextMenu`
  component and theme tokens. The selection is kept. Up/Down moves the
  highlight, Enter activates, Escape closes, and a left click outside the menu
  or a focus change closes it. The menu is clamped to the window bounds.
- **Shortcuts:** `Ctrl+C`, `Ctrl+V`, `Ctrl+X`, `Ctrl+A`, `Ctrl+S`,
  `Ctrl+Shift+S` (Save As), `Ctrl+Z` and `Ctrl+Y` are active in Editor; the
  Edit and File menus keep working.
- **Undo/redo:** `Ctrl+Z` and `Ctrl+Y` (also Edit menu). Up to 16 operations
  per stack are kept as byte deltas. Each stack has a 12 KiB data slab; when
  the slab is full the oldest undo or redo entries are dropped. A single
  replacement with more than 12 KiB of stored bytes is not added to that
  stack, so very large pastes or deletions may not be undoable or redoable.
- **Word wrap:** on by default. With wrap on, long lines wrap at the text-area
  width; with wrap off, long lines clip and the view scrolls horizontally.
- **Newline:** Enter inserts the document's detected line ending (`\n` for LF,
  `\r\n` for CRLF). A CRLF pair moves and deletes as one unit.

## Files

- **New:** clears the document to `Untitled` with LF line endings.
- **Open and Save As:** use a file picker built on the Files list view. It has
  `..` for the parent folder, directory and file rows, a scrollable list of up
  to 16 entries per folder, a file-name text field and Open/Save and Cancel
  buttons. Open loads the selected file or enters the selected folder; Save
  writes the name in the text field into the current folder. The picker starts
  in the current document's folder, or `/disk` for untitled documents.
- **Save:** writes the current `/disk` document in place with the existing
  file syscalls. `Ctrl+S` is the shortcut; `Ctrl+Shift+S` opens Save As.
- **`/ram` files:** files under `/ram` open read-only. Editing is refused with
  `Read-only: use Save As`, and Save opens Save As to write a copy under
  `/disk`. After a successful Save As the document becomes that `/disk` file.
- **Opening from Files:** the shared association table
  (`user/src/file_assoc.rs`) maps `.txt` and `.cfg` (extension matched
  without case) to `/disk/bin/editor`, launched with the selected path as its
  argument. Other file types use the table's program or unsupported result.
  If the Editor ELF is missing or cannot be started, Files logs
  `editor-error` and shows `Could not start Editor`.

## Size limit

The maximum document size is **65,536 bytes (64 KiB)**. A larger file is not
loaded: opening it logs `open-refused ... reason=too-large max=65536` and the
status bar shows `File is too large (max 64 KB)`. Edits that would grow the
document past 64 KiB are refused with `edit-refused reason=full` and
`File is full (max 64 KB)`.

The Editor ELF is size-optimized (`opt-level = "z"`, stripped) and uses delta
undo slabs so its mapped image stays inside the kernel's 256 KiB
`MAX_LOAD_BYTES` limit (60 of 64 pages).

## Encoding and line endings

- Text is stored as raw bytes. Rendering decodes UTF-8 with the toolkit
  decoder; invalid bytes display as U+FFFD and are counted in the open log's
  `invalid=` field.
- Saving writes the raw byte buffer unchanged unless the document was edited.
  Invalid bytes are therefore preserved exactly on save.
- On open, the first line ending determines the document mode: if the first
  `\n` is preceded by `\r` the document is CRLF, otherwise LF. Save keeps that
  line ending and never rewrites existing line endings.

## Close protocol

Closing the window sends `MSG_WINDOW_CLOSE`. A clean document destroys its
window and exits. A dirty document shows a prompt with three buttons:

- **Save:** writes the file (or opens Save As for a read-only document), then
  closes once the save succeeds.
- **Don't save:** discards the edits, destroys the window and exits.
- **Cancel:** closes the prompt and keeps the window open.

## Log lines

The Editor logs `FORGEFRAME: m4i editor ...` lines: `layout`, `open`,
`open-refused`, `status`, `title`, `ready`, `new`, `save`, `save-error`,
`picker mode=...`, `picker-entry`, `picker-list`, `picker dir=...`,
`picker-select`, `picker-open`, `picker-save`, `picker-cancel`,
`select`, `copy`, `cut`, `paste`, `undo`, `redo`, `select-all`, `wrap`,
`page`, `edit-refused`, `close-request state=prompt|closing`, `prompt-save`,
`close-cancel`, `close-discard`, `close-save`, `window-destroy`, and the M4J
menu lines `menu open kind=context x=<x> y=<y> items=4`,
`menu close reason=escape|outside-click|key|focus-lost|close`, and
`menu action=cut|copy|paste|select-all`.

## Gate

`scripts/m4i_test.py` boots the desktop image with a 64 MiB FAT32 scratch disk
staged by `scripts/m4i_fixtures.py` and drives real QMP input at 1280x800:
Files opens `sample.txt`; the gate types text, inserts lines, uses Ctrl+Home,
End, arrows, Home, PageUp/PageDown, mouse drag selection, Ctrl+X, Ctrl+V,
Ctrl+Z, Ctrl+Y, word wrap, Ctrl+S and Save As; closes and reopens `saved.txt`
from Start with File > Open (capturing screenshots of the file open and the
unsaved-changes prompt); tests Cancel, Save and Don't save; checks CRLF
preservation in `crlf.cfg`, raw-byte preservation in `invalid.txt`, the
65,537-byte refusal of `big.txt`, read-only `/ram/hello.txt` and Save As to
`/disk/ramcopy.txt`. `scripts/fat32_check.py --allow-dirty` then validates the
volume and compares each saved file's size and SHA-256 with the expected bytes.
