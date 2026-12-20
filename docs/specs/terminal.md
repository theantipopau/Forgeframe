# Terminal app specification

Status: **Specification** for M4H. Terminal is a toolkit window that runs the
built-in shell commands. It is not a full terminal yet: output from programs
launched from `/disk/bin` still goes to the kernel console until stdout
routing exists. Terminal is staged as `/disk/bin/terminal` and pinned in the
Start menu and taskbar. It replaces the "Not installed yet" failure for the
pinned Terminal shortcut on desktop disks that include the binary.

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
- Ctrl+Shift+C copies the selection to an in-window 4096-byte clipboard.
  Lines are separated by CRLF. Ctrl+Shift+V pastes into the prompt; CR, LF and
  CRLF submit the current line, printable bytes are inserted up to the
  64-byte limit, and the view returns to the bottom. The clipboard lives only
  in the Terminal process.

## Hosted shell

- Terminal links the shared `shell_core` command engine also used by
  `m3b.elf`. Built-ins run in-process and write into the scrollback: `help`,
  `ver`, `uname`, `echo`, `dir`/`ls`, `type`/`cat`, `copy`/`cp`, `del`/`rm`,
  `md`/`mkdir`, `rd`/`rmdir`, `ren`/`mv`, `write`, `cd`, `cls`/`clear`, `mem`,
  `uptime`, and `exit`. `exit` closes the Terminal window and exits the app.
- Without kernel stdin/stdout routing, the hosted shell evaluates `args` in
  process and prints the same `FORGEFRAME: m3e user args argc=<n> argv=<...>`
  line as `/disk/bin/args` (and `exit status <n>` for `exit=<n>`). Other disk
  programs still run through `SYS_SPAWN`/`SYS_WAIT`; their child output goes to
  the kernel console.
- A kernel pseudo-terminal or stdin/stdout routing message is requested from
  the kernel owner so arbitrary `/disk/bin` programs can read input and write
  into the Terminal window.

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
