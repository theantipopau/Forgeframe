# Forgeframe design language

Status: **Planned** for the M4 desktop slice. This document defines the design
direction. It adds no GUI code.

## Goal

The Forgeframe desktop must feel immediately familiar to Windows 11 users in
its **layout, placement and behaviour**. A user who knows Windows 11 should
find the Start button, taskbar, window controls, snap layouts and shortcuts
where they expect them.

The visual identity is Forgeframe's own: our icons, logo, colours, wallpapers,
sounds, motion timing and app names. Familiar behaviour does not mean copied
assets or a Windows theme.

## What we match

These are behaviour and placement commitments for M4. Sizes and exact visuals
come from Forgeframe's own design tokens.

### Taskbar

- The taskbar is centred at the bottom of the screen.
- The centred group holds the Start button, search, pinned apps and running
  apps.
- Running apps show a clear running indicator.
- The tray and clock sit on the right.
- The tray opens Quick Settings and the notification flyout.

### Start menu

- Search is at the top and takes keyboard focus when the Start menu opens.
- A pinned app grid is available from the Start menu.
- A recommended area shows recent or suggested items when that data exists.
- Start opens and closes from the taskbar button, the keyboard and Escape.

### Flyouts

- Quick Settings opens from the tray and shows quick controls, sound, network
  and power where those features exist.
- The notification flyout opens from the tray or clock and shows notifications
  and the clock and calendar.
- Flyouts close when focus moves elsewhere or Escape is pressed.

### Windows

- Windows sit on a conventional desktop with move, resize, minimise,
  maximise, restore and close.
- Window corners are rounded.
- Title-bar controls are in the familiar order and placement, with clear hit
  targets and visible hover and pressed states.
- Snap layouts open from the maximise control and from dragging a window to a
  screen edge or corner.
- Alt+Tab switches between open windows, with a visible list while the keys
  are held.

### Keyboard shortcuts

| Shortcut | Expected action |
| --- | --- |
| Win+E | Open the Files app |
| Win+D | Show or restore the desktop |
| Win+Left / Win+Right | Snap the active window to the left or right half |
| Win+Up / Win+Down | Maximise/restore, or minimise the active window, following Windows behaviour |
| Win+X | Open the Quick Link menu |
| Win+L | Lock the session |

Alt+Tab and the Win shortcuts above are the only desktop shortcuts. Theme,
accent colour and wallpaper change live from the Settings app; there is no
theme shortcut.

## What is ours

Forgeframe owns every visual and audio asset in the base system.

- **Icons:** an original Forgeframe icon set with consistent stroke, corner and
  metaphor rules. Do not use, copy or trace any Microsoft icon.
- **Logo and brand:** the Forgeframe frame-corner-and-ember mark (brand ink
  `#1b2430` or white frame, brand orange `#ff8a3d` ember) and the
  "Forgeframe OS" wordmark (white or brand ink "Forgeframe", interface blue
  `#4c9aff` "OS"), used through the brand rules in
  [`specs/icons.md`](specs/icons.md#brand-mark-v2).
- **Colours:** Forgeframe colour tokens for surfaces, text, borders, accent and
  states. Tokens support light, dark and high-contrast themes.
- **Wallpapers:** original Forgeframe wallpapers.
- **Sounds:** original Forgeframe sounds, or silence where a sound is not
  useful. Do not copy any Microsoft sound.
- **Motion:** Forgeframe motion timing and easing, within the performance
  rules below.
- **App names:** Forgeframe names for the Files app, terminal, editor,
  settings and other base apps. Familiar roles, not copied product names or
  artwork.

Do not use, copy or trace any Microsoft icon, font, image or sound. Windows is
used only as a reference for familiar layout, placement and behaviour. Font
rules are in the Fonts section below and in [`typography.md`](typography.md).

### Fonts

- **Segoe UI must not be shipped** or embedded, in whole or in part. Do not
  ship any Microsoft font (Cascadia is excluded unless its own licence is
  checked and recorded before use). Do not trace any font outline.
- **Forgeframe Sans** is the UI font for the shell, apps and controls. It is a
  derivative of **Inter** (The Inter Project Authors, OFL-1.1, no Reserved Font
  Name declared upstream) redesigned under the Forgeframe name for a distinct
  look. See [`typography.md`](typography.md) for the base evaluation, licence
  findings, redesign list (`a`, `g`, `y`, `R`, digits, punctuation) and build
  plan.
- **Forgeframe Console** is the bitmap font for the kernel console, terminal
  emulator and CLI text: refined 8x16 plus hand-drawn 16x32 ASCII, implemented
  now. **Forgeframe Mono** is only the planned vector CLI and terminal font, a
  custom Iosevka build plan (OFL-1.1) for M4D. See
  [`typography.md`](typography.md).
- **Licence:** all Forgeframe fonts are SIL Open Font License 1.1 (OFL-1.1)
  with Reserved Font Name **"Forgeframe"** ([`fonts/OFL.txt`](../fonts/OFL.txt)),
  separate from the MIT OR Apache-2.0 code licence. Ship the full OFL text and
  upstream copyright notices with any font files; modified versions must
  respect reserved-name rules.
- No vector font files are bundled in this step. When they are added, pin the
  release in [`dependencies.md`](dependencies.md), ship the upstream licence
  and copyright notice, and record hashes.

## Materials and surfaces

- **Wallpaper-tinted windows:** sample one tint from the wallpaper **once per
  wallpaper change** and store the small result. Window backgrounds use that
  tint with theme colour tokens. Do not sample or filter the wallpaper per
  frame or per window.
- **Live blur:** only small flyouts, such as Quick Settings or a notification
  flyout, may use live blur. Enable it only where measurements at the target
  resolution show it stays inside the frame budget. Otherwise use an opaque
  wallpaper-tinted surface. Start with the cheap tinted surface and add blur
  only after a measured need.
- **Transparency:** transparency never carries meaning on its own. Text,
  borders, focus and state indicators stay readable without it.

## Themes, accent, scaling and access

- **Light and dark themes:** both themes use the same semantic tokens. The
  system theme follows the user setting; an automatic schedule can come
  later. The wallpaper follows the active theme: dark uses the dark wallpaper,
  light uses the light wallpaper, and high contrast uses a plain solid colour
  from the high-contrast tokens with no pattern. Window corners show the
  content behind them unchanged, and all context menus use one shared border,
  fill and focus token source in every theme. The Settings app changes the
  theme (dark, light, high contrast), accent colour and wallpaper live.
- **Accent colour:** one user-selectable accent colour from a fixed palette of
  eight tokens drives highlights, selection, focus borders, primary buttons and
  the Start mark tint. Each accent token has a contrast-checked text colour
  (black, or white for plum) in dark and light themes. High contrast ignores
  the accent choice and uses its own fixed tokens; it also ignores the
  wallpaper choice and stays solid black.
- **Display scaling:** support 100, 125, 150 and 200 percent. Layout metrics,
  hit targets, icons, borders and text scale together; assets use vector
  drawing or enough resolution for 200 percent.
- **Keyboard navigation:** every control is reachable without a pointer.
  Focus order follows visual order, focus is always visible, and Tab, Shift+Tab,
  arrow keys, Enter, Space and Escape behave consistently. Shortcuts never
  trap focus or override text entry.
- **High-contrast mode:** uses opaque system colours, strong borders and a
  thick focus indicator. Wallpaper tint, transparency, blur, shadows and
  colour-only state cues are removed or replaced. Text and controls meet the
  chosen contrast target, and the mode works with every accent colour.

## Performance rules

These are **targets** until measured. Measurements use a named VM and hardware
configuration, with VM results kept separate from hardware results.

- **Damage-tracked redraw:** each window and the compositor track damaged
  rectangles. Redraw only damaged regions; do not repaint the full screen or
  every window every frame.
- **60 fps at 1920x1080 without a GPU:** the software path targets 60 frames
  per second (about 16.7 ms per frame) at 1920x1080 with no GPU acceleration.
  Dropped frames are measured, not estimated.
- **Short motion that never blocks input:** animations finish in under 250 ms.
  Input is read and acknowledged on every frame while an animation runs, and
  new input can reverse or cancel the animation immediately.
- **Near-zero idle CPU:** when nothing changes, the desktop stops animating and
  sleeps until input or the next scheduled event. No cursor blink, clock tick
  or decorative animation keeps the compositor spinning.
- **Blur budget:** live blur is allowed only on small flyouts and only after
  measurements show it stays within the frame budget. If it misses the budget,
  the tinted opaque surface stays.
- **Measure before claiming:** record frame times, dropped frames, input
  latency and idle wake-ups. Do not claim a target is met without those
  records.
