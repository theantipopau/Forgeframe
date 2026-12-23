# Window chrome specification

Status: **Specification** for M4G desktop polish. It follows
[`design-language.md`](../design-language.md) and
[`tokens.md`](tokens.md). The compositor draws every app window frame; the
shared toolkit and apps draw only the client content inside it.

All dimensions are logical pixels at 100% display scale. At 125, 150 and 200
percent every metric, hit target and glyph scales with `ui::scale::px`
(round half up, minimum 1 px).

## Frame metrics

| Metric | Value |
| --- | --- |
| Border | 2 px, inside the outer rounded rectangle |
| Corner radius | 8 px (`radius_md`) |
| Title bar height | 32 px, inside the border |
| Title bar icon | 16x16 logical box, left at border + 8 px, vertically centred |
| Title text | `font_scale_body`, left aligned at border + 8 + 16 + 8 px |
| Window control button | 32x32 logical, full title bar height |
| Control order (left to right) | minimise, maximise/restore, close, flush right |
| Control glyph box | 16x16 logical, centred in the button |
| Minimum hit target | 32x32 logical per control button |

The outer window is `w + 2 * border` wide and `h + border + title bar + border`
high for a `w x h` client buffer. Client content starts at outer
`(border, border + title bar)`.

## Colours and states

- The focused window border is `color_accent` (`#4c9aff` in the default
  themes). Unfocused windows use the neutral `color_border` token (`#3a4a5e`
  in dark). Only the focused window uses the accent border.
- The title bar fill is `color_title_bg`. The title text and icon use
  `color_title_text` when the window is focused and `color_text_muted` when it
  is unfocused.
- A control button is transparent over the title bar at rest, fills with
  `color_hover` on hover and `color_pressed` while the pointer is held on it.
  Its glyph uses `color_title_text` when focused, hovered or pressed and
  `color_text_muted` otherwise.
- The close glyph is an X, the maximise glyph is a square outline and the
  restore glyph is two overlapping square outlines. The minimise glyph is a
  short horizontal line.
- State is never carried by colour alone: the title text brightness, the
  accent border and the distinct button glyphs carry the state too.

## Actions

- **Minimise:** hides the window, clears focus when it owned focus, and leaves
  a running button on the taskbar. Clicking the taskbar button restores and
  focuses the window.
- **Maximise / restore:** maximises the window to the work area (the screen
  above the taskbar, `screen height - taskbar height`) and remembers its
  previous position. Restore returns it to that position. The client buffer
  and content size do not change; uncovered content area uses
  `color_surface`. A maximised window cannot be dragged.
- **Title double-click:** toggles maximise and restore, same as the
  maximise/restore button.
- **Close:** the compositor sends the window owner a fixed 64-byte
  `MSG_WINDOW_CLOSE` (kind `0x800C`, flags `0`, sender_pid `0`, arg0 = window
  id, arg1..arg4 = `0`, handle `0`) through `channel_send` and logs
  `window-action action=close close-request=sent`. The client owns the close:
  the toolkit client, Files, Terminal and Editor destroy their own window with
  `MSG_WINDOW_DESTROY`, the compositor logs `window-destroy`, and the client
  exits. Files asks for confirmation first only when a copy is running:
  Cancel resumes the copy; Close stops it, deletes the partial copy, destroys
  the window and exits. Editor asks Save / Don't save / Cancel when the
  document has unsaved changes; Terminal closes at once. A client that
  must ask the user first sends `MSG_WINDOW_CLOSE_ACK` (`0x800D`, `arg0` =
  window id, all other fields `0`) before showing its prompt; the compositor
  clears that window's deadline, logs `close-request=deferred`, and lets the
  client own the close (Cancel keeps the window open; Save/Close destroys it
  and exits). A client that neither destroys the window nor sends the ACK
  within 500 ticks (5 s at 100 Hz) is non-responsive: the compositor destroys
  the window itself (unmap buffer, forget focus, remove window, tell the
  shell) and logs `close-request=timeout`. If the client channel is full
  (`-4`), the compositor logs `close-request=pending ret=-4` and still waits for
  the bounded timeout; any other queue error logs `close-request=failed
  ret=<code>` and uses the destroy path at once.
- Clicking a control button raises and focuses its window first, like a click
  on the title bar.

## M4J desktop integration

- **Right-click routing:** the compositor routes right-button presses to the
  window under the pointer, raises and focuses it, and logs
  `FORGEFRAME: m4j compositor right-click owner=<pid> id=<id> x=<x> y=<y>`.
  The app opens its toolkit context menu. A press on the shell, desktop or
  taskbar, or any focus change, sends the previously focused app
  `MSG_POPUP_DISMISS` (`0x800F`) and logs
  `popup-dismiss owner=<pid> id=<id> reason=outside-click|focus-change`.
  A window close request closes any open context menu with `reason=close`
  before the close flow starts.
- **Clipboard privacy:** only the focused, visible window may read the
  clipboard, and only after a qualifying user input event (Ctrl+V, a menu
  activation key, or a left click). One read consumes the grant; focus changes,
  minimise and window teardown clear it. Refused reads log
  `FORGEFRAME: m4j clipboard refused action=get requester=<pid> reason=unfocused|minimized|no-input`,
  close the passed handle and return an empty `MSG_CLIPBOARD_DATA` reply.
- **Theme, accent and wallpaper (M4K Settings app):** Alt+T is removed. The
  Settings app (`/disk/bin/settings`) changes the theme, accent and wallpaper
  live by sending `MSG_SETTINGS_CHANGE` (`17`, the next free client message ID
  after `MSG_CLIPBOARD_GET = 16`; the ID table in
  `docs/process-model.md` lists row 17). `arg0` = theme index
  (`0` dark, `1` light, `2` high contrast), `arg1` = accent index `0..7`,
  `arg2` = wallpaper mode (`0` default, `1` solid), `arg3` = solid colour
  `0xRRGGBB` (ignored for default). The compositor accepts a request only from
  a focused, visible window after a fresh qualifying user input event (the same
  rule and grant as clipboard paste); focus changes, minimise, window teardown
  and desktop toggle clear the grant. Refused requests log
  `FORGEFRAME: m4k compositor settings refused requester=<pid> reason=unfocused|minimized|no-input|bad-request`
  and change nothing. Accepted requests log
  `FORGEFRAME: m4k compositor settings changed owner=<pid> theme=<name> accent=<token> wallpaper=<default|#rrggbb>`
  and `FORGEFRAME: m4j compositor theme index=<0|1|2> name=<dark|light|high-contrast>`,
  apply the change, repaint the screen once and broadcast `MSG_THEME`
  (`0x8010`) to every window owner and the shell: `arg0` = theme index,
  `arg1` = accent index, `arg2` = wallpaper mode, `arg3` = solid colour.
  New windows also receive the current full state right after creation. The
  shell and apps redraw in the new theme. The wallpaper follows the theme
  (dark or light wallpaper for default, a solid colour for solid mode; high
  contrast uses a plain solid `color_bg`, no pattern, ignoring the wallpaper
  choice). The switch redraws the whole screen once, then returns to idle with
  0 pixels copied. Context menus in Files, Editor and Terminal all draw from
  one shared token source (`Theme::menu_fill`, `menu_border`, `menu_selection`,
  `menu_selection_text`); high-contrast focus matches list selection (yellow
  fill with black text). Rounded window corners clip only the window and leave
  the pixels behind them untouched. Accent tokens reach focus borders, list
  and menu selection, primary buttons and the Start mark tint; high contrast
  ignores the accent and draws the Start mark in `color_text`.
- **Settings persistence:** accepted changes are saved by the Settings app to
  `/disk/etc/settings.cfg` (creating `etc` if needed) as plain UTF-8
  `key=value` lines: `theme=dark|light|high-contrast`, `accent=#rrggbb` (must
  match one of the eight accent tokens), `wallpaper=default|#rrggbb`. The file
  is bounded to 256 bytes and written to `settings.cfg.tmp`, fsynced, then
  renamed over `settings.cfg`. The compositor loads it at startup and carries
  the loaded values (with their file/defaults source) in the shell's startup
  screen message, so both compositor and shell apply the persisted settings at
  startup without a second blocking disk read.
  It is untrusted input: unknown keys are ignored, invalid values keep the
  default and log `invalid key=<k> reason=<r> action=default`, oversize or
  non-UTF-8 files are rejected with defaults and log
  `rejected reason=too-large|not-utf8 action=defaults`. Startup logs
  `FORGEFRAME: m4k compositor settings source=file|defaults theme=<name> accent=<token> wallpaper=<default|#rrggbb>`
  (same with `shell` in place of `compositor`). If `/disk` is missing, dirty
  or read-only, Settings still applies changes live for the session and shows
  `Settings will not be saved: <reason>` (logged as `m4k settings save
  result=failed reason=<reason> code=<n>` and `m4k settings warning text=...`).
- **Shared clipboard service:** the compositor owns the only clipboard copy:
  plain UTF-8 text up to 4096 bytes with an explicit owner pid. Apps publish
  with `MSG_CLIPBOARD_SET` (arg0 = length, one 4 KiB shm handle passed with
  `MSG_FLAG_PASS_HANDLE`) and read with `MSG_CLIPBOARD_GET` (arg0 = maximum,
  same handle-pass pattern). The compositor maps the caller's shm object,
  copies the bytes, unmaps and closes the handle; it never reads app private
  memory. Replies use `MSG_CLIPBOARD_DATA` (arg0 = bytes, arg1 = owner pid,
  arg2 = generation); see the privacy rule above. When the owner exits the
  compositor clears the clipboard (`reason=owner-exit`); shell exit clears it
  with `reason=session-end`. No kernel change is needed.
- **File associations:** one table in `user/src/file_assoc.rs` is shared by
  the desktop file launcher (Files). `.txt` and `.cfg` (case-insensitive) go
  to `/disk/bin/editor`. Otherwise the file header is checked as a static
  ELF64 executable and, if it matches, launched through the existing
  `SYS_SPAWN` path where the kernel ELF loader validates it. Any other file
  gets the clear no-app status `no app for this file type yet`; an extension
  such as `.exe` never causes execution.
- **Drag and drop:** design only; see [`drag-and-drop.md`](drag-and-drop.md).

## Log lines

The compositor logs:
- `FORGEFRAME: m4g compositor window-action action=minimize|maximize|restore|close source=button|title-double-click|timeout|client owner=<pid> id=<id> ...`;
  close outcomes are `close-request=sent`, `close-request=pending ret=-4`
  (channel full, timeout still armed), `close-request=deferred` (client ACK
  received, timeout cancelled), `close-request=timeout` (500-tick fallback) and
  `close-request=failed ret=<code>` (other queue failure, destroyed at once).
- `FORGEFRAME: m4a compositor window-destroy owner=<pid> id=<id>` when the
  window is destroyed.
- `FORGEFRAME: m4c shell taskbar-run state=none name=<app>` when the shell
  removes the taskbar running entry after the client destroys its window.
