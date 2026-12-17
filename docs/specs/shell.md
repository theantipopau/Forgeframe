# M4C shell specification

Status: **Specification** for M4C (taskbar, Start menu, Quick Settings and
notification flyout). It follows [`design-language.md`](../design-language.md),
[`adr-0003-compositor-and-toolkit.md`](../adr-0003-compositor-and-toolkit.md)
and [`tokens.md`](tokens.md). It adds no code.

Surface details are in [`taskbar.md`](taskbar.md),
[`start-menu.md`](start-menu.md),
[`quick-settings.md`](quick-settings.md) and
[`notifications.md`](notifications.md). All dimensions are logical pixels at
100% display scale. `W` and `H` are the screen width and height.

## Process and ownership

- The M4C desktop shell is a normal ring-3 Rust process. In the desktop
  profile it starts after the compositor reports ready and before the desktop
  is interactive. The built-in serial command shell keeps working over COM1.
- The shell owns the taskbar, Start menu, Quick Settings and notification
  flyout. It draws only into its own shared-memory buffers with the shared
  toolkit renderer, font and tokens.
- The shell never maps another process's buffer, never reads the framebuffer
  and never receives input aimed at an app window. It gets only its own
  surface pointer events, keyboard events while one of its flyouts has focus,
  and the shell hotkeys and window-state metadata listed below.
- All state is static and bounded: no heap allocation, no interrupt work, one
  event loop that blocks in `channel_recv` when nothing changes.
- If the shell exits or faults, its surfaces disappear; the compositor and
  app windows keep running and the serial console stays available. The gate
  must show no kernel fault.

## Shared layout metrics

| Metric | Value |
| --- | --- |
| Taskbar height | 48 |
| Taskbar top | `H - 48` |
| Flyout bottom gap | 8 above the taskbar (`y + h = H - 56`) |
| Flyout screen margin | 8 from left, right and top |
| Flyout fill / border / radius | `color_surface`, 1 px `color_border`, `radius_lg` (12) |
| Focus ring | `focus_width` inside the control, `color_focus` |
| Body text | `font_scale_body` (8x16 cell) |
| Heading text | `font_scale_heading` (16x32 cell), clock time only |
| Standard button hit target | at least 40x40 |

Flyout sizes at 100%:

| Flyout | Size | Position |
| --- | --- | --- |
| Start menu | 560 wide, `272 + grid_h` high; 348 high for 6 pinned apps (`grid_h = 76`) | `x = (W - w) / 2`, bottom at `H - 56` |
| Quick Settings | 384 x 196 | `x = W - 8 - 384`, bottom at `H - 56` |
| Notifications | 384 x 480, height capped at `H - 64` | `x = W - 8 - 384`, bottom at `H - 56` |

On 1280x800: Start at (360, 396), Quick Settings at (888, 548),
Notifications at (888, 264). On 800x600: Start at (120, 196), Quick Settings
at (408, 348), Notifications at (408, 64). All fit inside the 8 px margins.

The compositor clips flyout surfaces to `radius_lg` rounded corners so the
desktop behind is visible at the corners; the taskbar has square corners
(radius 0). Flyouts are opaque: no transparency, blur, tint or drop shadow.

## Surface model and compositor requirements

M4C needs these compositor behaviours. Proposed wire names are hints; the
implementation may pick names, but the gate must prove the behaviour.

1. **Frameless shell layer.** A create flag marks a surface as a shell
   surface: no title bar, no border, no window chrome, no resize handles, no
   snapping, no drag-to-move, and not listed in Alt+Tab. Shell surfaces sit
   above every app window; among themselves, flyouts sit above the taskbar.
   The taskbar stays visible when Win+D shows the desktop; Win+D only hides
   app windows. Shell surface limits allow a taskbar up to screen width x 64
   and flyouts up to 640x640, inside the existing shared-memory per-object
   limit. The shell uses at most 4 windows and 4 shared-memory mappings.
2. **Rounded flyout clip.** Shell flyouts are clipped to a 12 px corner
   radius; the taskbar is not clipped.
3. **App window metadata and activation.** The compositor sends the shell a
   bounded window-state summary on change: up to 8 app windows with owner pid,
   window id, title (up to 32 bytes), focused flag and visible/minimized flag.
   The shell can ask the compositor to activate (raise and focus) or minimize a
   window by window id. Both sides validate ids and refuse unknown windows with
   a negative code. Only metadata crosses to the shell; never app pixels.
4. **App launch and reap.** The shell launches pinned apps with `SYS_SPAWN`
   but must not block its event loop in `wait` while an app runs. Either the
   kernel exposes a non-blocking child-status or exit event, or the
   compositor/supervisor owns the child and reports exits. The shell reaps
   every child it starts; no zombie or process-table slot may remain, and the
   UI stays responsive while an app is open.
5. **Shell input.**
   - Pointer move, down and up on the topmost shell surface under the cursor
     go to the shell with content-local coordinates. The shell surface is
     frameless, so `(0, 0)` is the surface top-left.
   - Pressing a shell surface does not raise, focus or change the app window
     behind it.
   - While a flyout is open, the compositor gives it keyboard focus and sends
     it key down/up events. When the flyout closes, keyboard focus returns to
     the app window that had focus before it opened, without raising or
     reordering windows. If that app is gone, no window is focused.
   - A pointer press outside the open flyout (on an app window or the empty
     desktop) sends the shell a dismiss event and consumes that press; it does
     not also click the app.
   - A lone Win press and release (no other key held and no Win shortcut fired)
     toggles Start. Win+A toggles Quick Settings and Win+N toggles the
     notification flyout. Win+D closes any open flyout. Win+E, Win+arrows,
     Win+X and Win+L keep their existing behaviour.
6. **Wall-clock source.** The taskbar clock and calendar need UTC wall time.
   The kernel exposes it to user space (for example an extension of
   `SYS_SYSINFO` or a small syscall) backed by the CMOS RTC, plus the existing
   tick counter. If the source is missing or invalid, the shell shows
   `--:--`, `Date unavailable` and `Calendar unavailable` and logs
   `FORGEFRAME: m4c shell clock source=none`; it never shows a fake time.

## State machine and dismissal

The shell has one open-surface state: `Closed`, `Start`, `QuickSettings` or
`Notifications`. At most one flyout is open.

| Trigger | Closed | Same flyout open | Other flyout open |
| --- | --- | --- | --- |
| Start button or Search button | open Start, focus search | close Start | close other, open Start |
| Win tap | open Start, focus search | close Start | close other, open Start |
| Tray Quick Settings button or Win+A | open Quick Settings | close Quick Settings | close other, open Quick Settings |
| Clock button or Win+N | open Notifications | close Notifications | close other, open Notifications |
| Escape (flyout focused) | no-op | close | n/a |
| Outside press | no-op | close, consume the press | n/a |
| Win+D | no-op | close flyout, compositor toggles desktop | n/a |
| App launch from Start | n/a | close Start, then attempt launch | n/a |

- Opening a flyout draws it completely and sends one full-surface damage
  update. Hover, pressed and focus changes damage only the changed controls.
  Closing destroys or hides the flyout surface; the compositor repaints what
  is behind it.
- M4C transitions are immediate. There is no open or close animation and no
  idle animation. Tokens `motion_*` are reserved for later transitions and
  cap any animation added later at 220 ms.
- Hover tracks the pointer over any shell surface and restores the previous
  visual on leave. A press marks the pressed control on button down and
  activates only when the button comes up inside the same control; releasing
  outside cancels without activating. Dragging off and back on restores the
  pressed state. Disabled controls never hover, press or take focus.
- Pointer coordinates inside a flyout are relative to the panel; controls
  hit-test only inside their bounds. Wheel events affect only the notification
  list.

## Keyboard and text entry

- Shell flyouts are fully keyboard operable. Focus is always visible with a
  2 px `color_focus` ring (3 px in high contrast), drawn inside the control.
- Tab moves to the next focusable control; Shift+Tab moves back. Both wrap
  from the last control to the first in visual order.
- Arrow keys move focus as described in each surface spec; Enter and Space
  activate the focused control button-style (Space on a focused button
  activates, and Space in the search field inserts a space). Escape closes the
  open flyout.
- Search text accepts printable ASCII from the US set-1 scan codes with the
  Shift modifier, up to 32 characters, and Backspace deletes the last
  character. Unmapped keys are ignored. The caret is a solid 2 px
  `color_cursor` bar (no blink) placed after the last character.
- Text is never wrapped. Clip text at the control edge; use three dots `...`
  only where a fixed label needs shortening.

## Logs

Every line starts with `FORGEFRAME: m4c shell ` on COM1:

- `ready pid=<pid>`
- `taskbar shown w=<W> h=48`
- `start-open trigger=<button|search|win>`
- `start-close reason=<button|escape|outside|launch|switch|shortcut>`
- `panel-open name=<quick-settings|notifications> trigger=<tray|clock|key>`
- `panel-close name=<quick-settings|notifications> reason=<button|escape|outside|switch|shortcut>`
- `app-launch name=<name> result=<ok|code>` where `code` is the negative
  spawn error when launch fails
- `taskbar-run state=<running|focused|none> name=<name>` when a taskbar app
  indicator changes
- `quick-toggle name=dnd on=<0|1>`
- `notification-add count=<n>`
- `notification-dismiss count=<n>`
- `notifications-clear count=0`
- `clock source=<rtc|none> time=<HH:MM> date=<YYYY-MM-DD>` (only when a clock
  source is present)
- `idle action=input-read` once on entering the idle block

## Quality rules

- **Accessibility:** every control is reachable by keyboard inside its
  surface; focus order follows visual order; text and focus contrast meet
  [`tokens.md`](tokens.md); state is never carried by colour alone (`On`/`Off`,
  `Unavailable`, focus ring, bar shape). High-contrast rules in tokens apply.
- **Performance:** the shell blocks in `channel_recv` when idle. The clock
  updates at most once per minute: sleep with `SYS_SLEEP` until the next
  minute boundary (from `SYS_SYSINFO.ticks` and `tick_hz`) and redraw only the
  clock rectangle and, at midnight, the date and calendar when open. No
  blinking caret, no per-tick redraw, no decorative animation. In an idle
  window without a minute boundary, the shell sends zero buffer updates and
  the compositor copies zero pixels.
- **Isolation:** no cross-app pixels or input; metadata only. All buffers are
  the shell's own shared memory with validated bounds through the toolkit
  `Canvas`.
- **Honest state:** controls without a backing feature render `Unavailable`
  and do nothing. M4C has no network stack, audio device or battery driver on
  the desktop gate, so Network, Sound and Power show `Unavailable`; Do Not
  Disturb is a real state toggle. Pinned apps that are not installed on the
  disk image fail to launch and report a notification instead of pretending
  to open.

## Out of scope for M4C

Real network, audio and power actions; app-to-shell notification protocol;
toast banners; notification badges/sounds; user theme or accent switching;
display-scale setting UI; searching files or settings; window controls, snap
layouts and drag-to-snap; widgets; blur, transparency and shadows; start menu
app grid editing; touch and gestures.

## Required gate

`scripts/test.sh` runs an M4C gate (image builds plus 256 MiB and 512 MiB
runs) that boots the desktop profile and drives QMP input and real QEMU
screenshots to check:

- taskbar pixels and layout at 1280x800 and 800x600, including the centred
  group and tray/clock area;
- Start open, search focus, typing a filter, result row, Escape and outside
  click dismissal, and Win tap toggle;
- clicking a pinned app closes Start and adds a notification on launch
  failure;
- Quick Settings open from the tray, Do Not Disturb toggle changes state and
  logs, disabled tiles do not toggle;
- notification flyout from the clock shows the notification row, row dismissal
  and Clear all produce the empty state;
- a running app window gets a taskbar button; clicking activates and
  minimizes it; running and focused indicators change;
- idle window with no minute boundary: zero shell buffer updates, zero
  compositor pixels copied, CPU halting;
- no frame, heap or process-table leaks, and all M0-M4B gates still pass.
