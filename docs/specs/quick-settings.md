# M4C Quick Settings specification

Status: **Specification** for M4C. Shared rules are in
[`shell.md`](shell.md); tokens are in [`tokens.md`](tokens.md). Dimensions
are logical pixels at 100%. `W` and `H` are the screen size.

## Surface and layout

- Flyout surface 384x196, fill `color_surface`, 1 px `color_border`, clipped
  to `radius_lg` (12) by the compositor.
- Position: `x = W - 8 - 384`, `y = H - 56 - 196`. On 1280x800 that is
  (888, 548); on 800x600 it is (408, 348).
- Inner padding 16. Title `Quick Settings` in `color_text`, body scale, at
  `(x + 16, y + 16)`, height 16.
- Tile grid starts at `(x + 16, y + 44)`: two columns and two rows, tile size
  172x64, column and row gap 8. Column 0 is at `x + 16`, column 1 at
  `x + 196`; row 0 is at `y + 44`, row 1 at `y + 116`. The grid ends at
  `y + 180`; bottom padding is 16.

## Tiles

| Position | Label | Kind | Behaviour |
| --- | --- | --- | --- |
| Row 0, col 0 | `Network` | Toggle | Off/On when a network capability exists; disabled `Unavailable` otherwise |
| Row 0, col 1 | `Sound` | Toggle | On/Muted when an audio capability exists; disabled `Unavailable` otherwise |
| Row 1, col 0 | `Power` | Status | Shows `AC power` or `Battery <n>%` when power information exists; `Unavailable` otherwise |
| Row 1, col 1 | `Do Not Disturb` | Toggle | Functional Off/On toggle, initial Off |

- Each tile draws a 24x24 original geometric glyph at `(tile_x + 12,
  tile_y + 12)`, a label at `(tile_x + 44, tile_y + 12)` and a status line at
  `(tile_x + 44, tile_y + 32)`, both body scale. Label and status text are at
  most 14 ASCII characters (`Do Not Disturb` is 14 and fits).
- Toggle states:
  - **Off:** fill `color_button`; glyph, label and status (`Off`) in
    `color_button_text`.
  - **On:** fill `color_accent`; glyph, label and status (`On`) in
    `color_accent_text`.
  - **Disabled / unavailable:** fill `color_disabled`; glyph, label and
    status (`Unavailable`) in `color_text_muted`. The tile ignores hover,
    press and activation and is skipped by keyboard focus.
- Status tile (`Power`): fill `color_list_bg`, 1 px `color_border`. With
  information, label and status are `color_button_text`; without information
  the status is `Unavailable` in `color_text_muted`. The status tile is not
  focusable and does nothing on click.
- Enabled toggle feedback: hover draws a 2 px inset border in `color_text`
  (fill unchanged); pressed fills `color_pressed` and draws glyph, label and
  status in `color_button_text`; focus draws the 2 px `color_focus` ring
  inside the tile on top of any hover or pressed fill.
- Toggling changes state immediately, damages only the tile rectangle and
  logs `FORGEFRAME: m4c shell quick-toggle name=dnd on=<0|1>` for Do Not
  Disturb. Network and Sound log the same line with `name=network` or
  `name=sound` when their capability exists. There is no animation.
- M4C desktop images have no network stack, audio device or battery driver,
  so Network, Sound and Power render `Unavailable` and cannot be toggled. Do
  Not Disturb is always enabled and is the control the gate toggles. The
  capability hooks stay in place for later milestones; a missing capability
  never pretends to work.

## Input and focus

- Opens from the tray Quick Settings button or Win+A; a second trigger or
  Win+A closes it. Opening Start or Notifications closes Quick Settings with
  reason `switch`. Escape, an outside press and Win+D close it.
- On open, keyboard focus goes to the first enabled, interactive tile in
  visual order. With the M4C capability set that is `Do Not Disturb`. When all
  four tiles are interactive the order is Network, Sound, Do Not Disturb
  (Power is skipped).
- Tab and Shift+Tab move between interactive tiles and wrap. Arrow Left/Up
  moves to the previous interactive tile and Right/Down to the next, clamped
  at the ends of the visual order. Enter and Space toggle the focused tile.
- Pointer hover and click use tile-local hit testing. Releasing outside the
  pressed tile cancels the press. Clicking the title, padding or the Power
  tile does nothing and does not close the panel.
- Only changed tiles are damaged on hover, press, focus or toggle.

## Logs

- `FORGEFRAME: m4c shell panel-open name=quick-settings trigger=<tray|key>`
- `FORGEFRAME: m4c shell panel-close name=quick-settings reason=<button|escape|outside|switch|shortcut>`
- `FORGEFRAME: m4c shell quick-toggle name=dnd on=<0|1>`
