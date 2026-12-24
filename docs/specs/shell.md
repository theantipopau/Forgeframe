# M4C shell specification

Status: **Specification** for M4C (taskbar, Start menu, Quick Settings and
notification flyout); M4L-3 adds the network tooltip surface. It follows
[`design-language.md`](../design-language.md),
[`adr-0003-compositor-and-toolkit.md`](../adr-0003-compositor-and-toolkit.md)
and [`tokens.md`](tokens.md).

## Windows 11 reference behaviour

Windows 11 shell flies out panels from the taskbar and shows small hover
tooltips above the tray for network status. Forgeframe keeps those behaviours
for its Start, Quick Settings, Notifications and network tooltip surfaces
with its own geometry, colours and logs.

Surface details are in [`taskbar.md`](taskbar.md),
[`start-menu.md`](start-menu.md),
[`quick-settings.md`](quick-settings.md) and
[`notifications.md`](notifications.md). This document owns all shared rules:
metrics, flyout geometry, state machine, dismissal reasons, focus and log
formats. Surface documents state only their own contents and deltas.

All dimensions are logical pixels at 100% display scale. `W` and `H` are the
screen width and height. At 125, 150 and 200 percent display scale every
metric, hit target, icon box and flyout size scales with `ui::scale::px`
(round half up, minimum 1 px), following [`tokens.md`](tokens.md); the shell
reads the active percentage from the compositor's `MSG_SHELL_SCREEN.arg2`.
Icons keep their logical boxes and use the nearest stored asset from
[`icons.md`](icons.md).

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

## Shared metrics and geometry

### Shell metrics

| Metric | Value |
| --- | --- |
| Taskbar height | 48; top at `H - 48` |
| Taskbar icon button | 40x40, 24x24 icon box (Start icon 16x16) |
| Search button | 96x32; 16x16 icon and `Search` label (48 px) |
| Tray Quick Settings button | 64x40; three 16x16 glyphs |
| Tray notifications button | 40x40; 16x16 bell glyph |
| Clock button | 64x40; `HH:MM` text 40x16 |
| Flyout screen margin | 8 from left, right and top |
| Flyout bottom gap | 8 above the taskbar (`y + h = H - 56`) |
| Flyout fill / border / radius | `color_surface`, 1 px `color_border`, `radius_lg` (12) |
| Focus ring | `focus_width` inside the control, `color_focus` |
| Body text / heading text | `font_scale_body` (8x16) / `font_scale_heading` (16x32, clock only) |
| Standard button hit target | at least 40x40 |

### Flyout sizes and positions

| Flyout | Size | Position |
| --- | --- | --- |
| Start menu | 560 wide, `272 + grid_h` high; `grid_h = rows * 76 + (rows - 1) * 8`; 348 high for 6 pinned apps | `x = (W - 560) / 2`, `y = H - 56 - h` |
| Quick Settings | 384 x 196 | `x = W - 8 - 384`, `y = H - 56 - 196` |
| Notifications | 384 x `min(480, H - 64)` | `x = W - 8 - 384`, `y = H - 56 - h` |

Positions at the two gates (Start height 348, Notifications height 480):

| Screen | Start | Quick Settings | Notifications |
| --- | --- | --- | --- |
| 1280x800 | (360, 396) | (888, 548) | (888, 264) |
| 800x600 | (120, 196) | (408, 348) | (408, 64) |

All flyouts fit inside the 8 px margins at 800x600 and above. On a screen
shorter than 544 px the notification content is clipped to the capped height;
the M4C gates use 800x600 and 1280x800.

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
   app windows. The shell surface cap is five: taskbar, Start, Quick Settings,
   Notifications and the M4L-3 network tooltip. M4F raises the shell surface
   limits so 200 percent scaling fits: a taskbar up to screen width x 128 px
   and flyouts up to 1280x1024 px, inside
   the existing shared-memory per-object limit. The shell uses at most 4 windows
   and 4 shared-memory mappings.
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
   - When focus moves to an app window by any other path (Alt+Tab or
     compositor activation), the compositor sends the shell the same dismiss
     event; the shell closes with reason `focus`.
   - A lone Win press and release (no other key held and no Win shortcut fired)
     toggles Start. Win+A toggles Quick Settings and Win+N toggles the
     notification flyout. Win+D closes any open flyout. Win+E, Win+arrows,
     Win+X and Win+L keep their existing behaviour. Theme, accent and
     wallpaper changes come from the Settings app (M4K), not from a keyboard
     shortcut. No other undocumented shortcuts are claimed.
6. **Wall-clock source.** The taskbar clock and calendar need local wall time.
   The kernel exposes wall time through `SYS_SYSINFO` (M5A: `wall_time_seconds`,
   `wall_time_fraction_ticks`, `timezone_offset_minutes`,
   `wall_time_rtc_valid`), backed by the CMOS RTC plus the tick counter. The
   time zone is a documented fixed offset from the boot option
   `forgeframe.tz=UTC|+HH:MM|-HH:MM` (range -12:00 to +14:00, default +10:00
   (AEST, Queensland; fixed offset, no daylight saving)). At startup the shell
   logs
   `clock source=rtc time=<HH:MM> date=<YYYY-MM-DD> tz=<+HH:MM>` when the RTC
   result is valid. When the kernel rejected the RTC it logs
   `clock source=none` on the kernel fallback line (`source=fixed valid=no`)
   and uses the fixed start time 2026-12-17 00:00:00 UTC plus elapsed ticks.

## State machine and close reasons

The shell has one open-surface state: `Closed`, `Start`, `QuickSettings` or
`Notifications`. At most one flyout is open.

| Trigger | Closed | Same flyout open | Other flyout open |
| --- | --- | --- | --- |
| Start or Search button | open Start, focus search | close Start (`button`) | close other (`switch`), open Start |
| Win tap | open Start, focus search | close Start (`shortcut`) | close other (`switch`), open Start |
| Quick Settings tray button | open Quick Settings | close Quick Settings (`button`) | close other (`switch`), open Quick Settings |
| Win+A | open Quick Settings | close Quick Settings (`shortcut`) | close other (`switch`), open Quick Settings |
| Notifications tray button or clock button | open Notifications | close Notifications (`button`) | close other (`switch`), open Notifications |
| Win+N | open Notifications | close Notifications (`shortcut`) | close other (`switch`), open Notifications |
| Escape (flyout focused) | no-op | close (`escape`) | n/a |
| Outside press | no-op | close (`outside`), consume press | n/a |
| Focus moves to an app (Alt+Tab) | no-op | close (`focus`) | n/a |
| Win+D | no-op | close (`shortcut`), toggle desktop | n/a |
| Taskbar app button | launch or activate | Start closes (`launch`), then launch/activate; panel closes (`taskbar`), then launch/activate | same |
| App activated in Start | n/a | close Start (`launch`), then launch | n/a |
| Quick Settings Settings link | n/a | n/a | closes Quick Settings (`link`), then launches Settings |

Close reasons:

| Reason | Meaning |
| --- | --- |
| `button` | Pointer click on the flyout's own taskbar trigger |
| `escape` | Escape key while the flyout has focus |
| `outside` | Pointer press outside the open flyout (app window or desktop) |
| `focus` | Focus moved to an app window (Alt+Tab or activation) |
| `switch` | Another flyout opened |
| `launch` | Start closed because a taskbar app button or Start result was activated |
| `shortcut` | Win tap closed Start, Win+A/N closed that panel, or Win+D closed a flyout |
| `taskbar` | Taskbar app button clicked while Quick Settings or Notifications was open |
| `link` | Quick Settings Settings link activated |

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
  hit-test only inside their bounds. Wheel events affect only lists that
  scroll.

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

Every line starts with `FORGEFRAME: m4c shell ` on COM1. Surface documents
use these formats and do not redefine them.

- `ready pid=<pid>`
- `taskbar shown w=<W> h=48`
- `taskbar-run state=<running|focused|none> name=<name>`
- `start-open trigger=<button|search|win>`
- `start-close reason=<button|escape|outside|focus|launch|switch|shortcut|taskbar>`
- `panel-open name=<quick-settings|notifications> trigger=<tray|clock|key>`
- `panel-close name=<quick-settings|notifications> reason=<button|escape|outside|focus|switch|shortcut|taskbar>`
- `app-launch name=<name> result=<ok|code>` where `code` is the negative
  spawn error when launch fails
- `quick-toggle name=<dnd|network|sound> on=<0|1>`
- `notification-add count=<n>`
- `notification-dismiss count=<n>`
- `notifications-clear count=0`
- `clock source=rtc time=<HH:MM> date=<YYYY-MM-DD> tz=<+HH:MM>` or `clock source=none`
  at startup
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
toast banners; notification badges/sounds; display-scale and time-zone
setting UI (Settings shows them read-only as boot options; M4K covers theme,
accent and wallpaper); searching files or settings; window controls, snap
layouts and drag-to-snap; widgets; blur, transparency and shadows; start menu
app grid editing; touch and gestures.

## Required gate

`scripts/test.sh` runs an M4C gate (image builds plus 256 MiB and 512 MiB
runs) that boots the desktop profile and drives QMP input and real QEMU
screenshots to check:

- taskbar pixels and layout at 1280x800 and 800x600, including the centred
  group with 2 pinned and up to 4 running buttons, and the tray with Quick
  Settings, notifications and clock buttons;
- Start open, search focus, typing a filter, result row, Escape and outside
  click dismissal, and Win tap toggle;
- clicking a pinned app closes Start with reason `launch` and adds a
  notification on launch failure;
- Quick Settings open from the tray, Do Not Disturb toggle changes state and
  logs, disabled tiles do not toggle;
- notification flyout opens from both the tray notifications button and the
  clock, shows the notification row, row dismissal and Clear all produce the
  empty state and defined focus result;
- Alt+Tab while a flyout is open closes it with reason `focus`;
- the Quick Settings Settings link closes Quick Settings with reason `link`
  and launches Settings; the M4K gate covers Settings, live theme/accent/
  wallpaper changes, authorisation refusals, persistence and malformed files;
- clicking a taskbar app button while a flyout is open closes it with reason
  `taskbar` or `launch` and performs the app action;
- a running app window gets a taskbar button; clicking activates and
  minimizes it; running and focused indicators change;
- idle window with no minute boundary: zero shell buffer updates, zero
  compositor pixels copied, CPU halting;
- no frame, heap or process-table leaks, and all M0-M4B gates still pass.
