# Terminal app specification

Status: **Implemented** (M4H built-ins, M4J selection/clipboard, M4L-3 pipe
programs). Terminal is a toolkit window that runs the built-in shell commands
and `/disk/bin` programs over pipes. Terminal is staged as `/disk/bin/terminal`
and pinned in the Start menu and taskbar. It replaces the "Not installed yet"
failure for the pinned Terminal shortcut on desktop disks that include the
binary.

## Windows 11 reference behaviour

Windows 11 Terminal shows program output in the same scrollback as typed
commands, keeps the window responsive while a program runs, and passes typed
keys to the running program. Ctrl+C copies when text is selected, otherwise
it interrupts the running program. Forgeframe follows those expectations with
one direct child, bounded 512-line scrollback and `killed: <reason>` status
text.

## Window and typography

- Window title: `Terminal`. Toolkit window client with pointer events enabled.
- Logical size: 560x360 at 100, 125 and 150 percent; 560x280 at 200 percent so
  the window fits the 1600x1200 work area. Position: `(80, 80)` logical, with
  `y = 16` at 200 percent.
- Client background `color_field_bg`, text `color_text`, footer
  `color_surface_alt`, cursor `color_cursor`, selection `color_selection` with
  `color_selection_text`.
- Text uses the embedded Forgeframe Console font through `ui::font` at
  `ui::scale::font_scale_at(1, percent)`: 8x16 cells at 100/125/150 percent and
  the hand-drawn 16x32 cells at 200 percent. Padding and footer scale with
  `ui::scale::px`.
- Prompt and commands: `forgeframe> `, maximum 64 bytes per line. Typed bytes
  are echoed into the scrollback at the cursor, matching the console shell.
  Enter submits, Backspace erases, Ctrl+C cancels the line, Tab is ignored.

## Scrollback

- The buffer holds the 512 most recent lines, each wrapping at 64 columns.
- The mouse wheel scrolls three lines per notch, clamped to the scrollback.
  PageUp and PageDown scroll one screen. Typing or submitting a command
  returns the view to the bottom.
- `cls` / `clear` (ANSI `ESC[2J ESC[H`) clears the scrollback.
- A block cursor is drawn at the prompt while the view is at the bottom. The
  footer shows a hint line, or the last copy status.

## Selection, copy and paste

- Mouse down starts a drag selection over character cells of the visible
  scrollback; dragging extends it, and the selection stays anchored to lines
  while scrolling.
- Copy (`Ctrl+Shift+C`, also the context menu Copy item) sends the selection
  to the shared desktop clipboard in the compositor (plain UTF-8, 4096-byte
  bound, explicit Terminal owner) through Terminal's own shared-memory page.
  Lines are separated by CRLF. Copying other apps' text into Terminal with
  `Ctrl+V`, `Ctrl+Shift+V` or the context menu Paste item requests the shared
  clipboard asynchronously; CR, LF and CRLF submit the current line, printable
  bytes are inserted up to the 64-byte limit, and the view returns to the
  bottom. An empty clipboard does not change the line and shows
  `Clipboard is empty`. When Terminal exits its clipboard ownership is
  cleared by the compositor.
- `Ctrl+C` with an active selection copies it (same as Ctrl+Shift+C); with a
  running program and no selection it kills the direct child, closes stdin and
  drains output until `killed: killed-by-parent`; with no program and no
  selection it cancels the current input line. Ctrl+A/X/S/Z/Y stay inactive in
  Terminal. See [`terminal-programs.md`](terminal-programs.md).
- **Context menu:** right-click in the Terminal client opens a three-item
  menu (Copy, Paste, Clear) drawn with the shared toolkit `ContextMenu`
  component and theme tokens. Up/Down moves the highlight, Enter activates,
  Escape closes, and a left click outside the menu or a focus change closes
  it. The menu is clamped to the window bounds. Clear resets the scrollback to
  one prompt and logs `FORGEFRAME: m4j terminal cleared`.

## Hosted shell

- Terminal links the shared `shell_core` command engine also used by
  `m3b.elf`. Built-ins run in-process and write into the scrollback: `help`,
  `ver`, `uname`, `echo`, `dir`/`ls`, `type`/`cat`, `copy`/`cp`, `del`/`rm`,
  `md`/`mkdir`, `rd`/`rmdir`, `ren`/`mv`, `write`, `cd`, `cls`/`clear`, `mem`,
  `uptime`, and `exit`. `exit` closes the Terminal window and exits the app.
- Without kernel stdin/stdout routing, the hosted shell evaluates `args` in
  process and prints the same `FORGEFRAME: m3e user args argc=<n> argv=<...>`
  line as `/disk/bin/args` (and `exit status <n>` for `exit=<n>`).
- Other `/disk/bin` programs (`hostname`, `ping`, `ipconfig`, `nslookup` and
  test fixtures) run as one direct child over stdin/stdout pipes with
  `spawn_stdio`, `wait_event` on the compositor channel and output pipe, typed
  input forwarded to stdin, bounded 512-line scrollback, and crash/kill status
  lines. The implementation notes and gate are in
  [`terminal-programs.md`](terminal-programs.md).

## Close protocol

- On `MSG_WINDOW_CLOSE` (`0x800C`), Terminal asks the compositor for
  `MSG_WINDOW_DESTROY`, waits for the ACK, releases its buffer mapping and
  handle, logs `FORGEFRAME: m4h terminal window-destroy ret=<code>`, and exits.

## Log lines

- `FORGEFRAME: m4h terminal ready window=1 w=<w> h=<h> cols=64 rows=<rows> scale=<percent> font=yes|no`
- `FORGEFRAME: m4h terminal command=<line>` and `command-done` around each
  non-empty submitted line.
- `FORGEFRAME: m4h terminal scroll offset=<lines>`
- `FORGEFRAME: m4h terminal copy bytes=<n> lines=<m>`
- `FORGEFRAME: m4h terminal paste bytes=<n>`
- `FORGEFRAME: m4h terminal close-request window=1` and `window-destroy ret=<code>`
- `FORGEFRAME: m4j terminal shortcut name=ctrl-c action=cancel-line|paste|copy`
- `FORGEFRAME: m4j terminal menu open kind=context x=<x> y=<y> items=3`,
  `menu close reason=<reason>`, `menu action=copy|paste|clear`
- `FORGEFRAME: m4j terminal cleared`
- `FORGEFRAME: m4k terminal job-start pid=<p> path=<path>`, `job-read bytes=<n> total=<n>`, `job-write bytes=<n>`, `job-eof total=<t> scrollback=<lines> cap=512`, `job-reap pid=<p> status=0x<hex>`, `job-status <label>`, `job-kill pid=<p> ret=<n>`, `job-stdin bytes=<n>`, `job-close pid=<p> kill=<n>`, `job-spawn-fail path=<path> ret=<n>` and `job-line <text>`
