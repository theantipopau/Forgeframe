# M4C Start menu specification

Status: **Specification** for M4C. Shared rules are in
[`shell.md`](shell.md); tokens are in [`tokens.md`](tokens.md). Dimensions
are logical pixels at 100%. `W` and `H` are the screen size.

## Surface and layout

- Flyout surface, fill `color_surface`, 1 px `color_border`, clipped to
  `radius_lg` (12) by the compositor.
- Width 560 (`min(560, W - 16)`), horizontally centred: `x = (W - 560) / 2`.
  Bottom edge 8 px above the taskbar: `y + h = H - 56`.
- Height `h = 272 + grid_h`, where `grid_h` is the pinned grid height:
  `rows * 76 + (rows - 1) * 8` for `rows = ceil(pinned_count / 6)`. With the
  six pinned apps below, `rows = 1`, `grid_h = 76` and `h = 348`.
- All inner content is left-aligned at `x + 20` except the search field at
  `x + 16`, the pinned grid at `x + 20`, and text and icons centred inside
  their cells and rows.
- No title bar. No close button; use Escape, the Start button, an outside
  press, Win tap or another flyout trigger.

## Search field

- Rectangle `(x + 16, y + 16, 528, 32)`, fill `color_field_bg`, `radius_sm`.
  Unfocused outline is 1 px `color_border`; focused outline is the 2 px
  `color_focus` ring drawn inside the rectangle.
- Text starts at `(x + 24, y + 24)`, body scale, `color_text`, clipped to the
  field. Placeholder when empty: `Search apps` in `color_text_muted`.
- Typing appends printable ASCII up to 32 characters. Backspace deletes the
  last character. The solid 2 px `color_cursor` caret sits at
  `x + 24 + len * 8`, height 16, and is drawn only while the field is focused.
  The caret never blinks. Left and Right arrows do not move the caret in M4C.
- The field takes keyboard focus every time Start opens, with the old query
  cleared. Clicking anywhere in the field focuses it.

## Empty query: pinned grid and recommended

When the query is empty the panel shows the pinned grid and recommended area.

### Pinned area

- Label `Pinned` at `(x + 20, y + 64)`, body scale, `color_text_muted`.
- Grid origin `(x + 20, y + 88)`, six columns, cell 80x76, column and row gap
  8 px, grid width 520. Cells are filled row-major in this order:
  1. `Files` - `/disk/bin/files` - folder outline glyph
  2. `Terminal` - `/disk/bin/terminal` - prompt glyph
  3. `Editor` - `/disk/bin/editor` - page with lines glyph
  4. `Browser` - `/disk/bin/browser` - globe ring glyph
  5. `Photos` - `/disk/bin/photos` - framed picture glyph
  6. `Settings` - `/disk/bin/settings` - slider/gear squares glyph
- Each app glyph is an original Forgeframe geometric icon, 32x32, drawn from
  rectangles at `(cell_x + 24, cell_y + 8)` in `color_text`. Labels are body
  scale, `color_text`, centred horizontally at `cell_y + 48`; each label is
  at most 10 ASCII characters.
- Cell states: normal shows the panel surface; hover paints the cell
  `color_hover` with `radius_md`; pressed paints `color_pressed` with
  `radius_md`; keyboard focus draws the 2 px `color_focus` ring inside the
  cell with `radius_md`. Icon and label stay `color_text` in all these states.
- Unused cells beyond the pinned entries are blank and not focusable. The grid
  supports up to 18 pinned apps (three rows); extra rows add 84 px to `grid_h`
  each.

### Recommended area

- Label `Recommended` at `(x + 20, y + grid_bottom + 16)`, where
  `grid_bottom = y + 88 + grid_h`; body scale, `color_text_muted`.
- Rows start at `(x + 20, y + grid_bottom + 40)`: three 520x40 rows with 4 px
  gaps, row area 128 px high, bottom padding 16 px.
- A row has fill `color_list_bg`, 1 px `color_border`, `radius_sm`, a 24x24
  app glyph at `(row_x + 8, row_y + 8)` and a label at
  `(row_x + 40, row_y + 12)`, both `color_text`. Hover fill `color_hover`;
  pressed fill `color_pressed`; keyboard focus ring 2 px `color_focus` inside
  the row. Hover, pressed and focus keep the glyph and label `color_text`.
- Content: apps launched from Start in this shell session, newest first,
  unique labels, at most 3. When empty, the first row position shows
  `No recent items yet` in `color_text_muted` at `(x + 24, row_y + 12)`.
  Empty state is not focusable.

## Non-empty query: results

When the query has at least one character, the pinned grid, both section
labels and the recommended area are replaced by a results list starting at
`(x + 20, y + 64)`. Panel height stays the same.

- Rows are 520x40 with 4 px gaps; five rows fit visibly (`y + 64` to
  `y + 280`). Row styling matches a recommended row.
- Each result is a pinned app or recent app whose label contains the query,
  ASCII case-insensitive. Prefix matches come first in pinned order, then
  other substring matches in pinned order followed by recent order; duplicate
  labels appear once. Up to 9 results exist (6 pinned + 3 recent).
- With no match, show `No results` in `color_text_muted` at `(x + 24, y + 76)`.
- Arrow Up and Down move focus between search and result rows; when focus
  moves below the fifth row the list scrolls by one row. Enter in the search
  field activates the first result when one exists. Pointer wheel scrolls the
  list by one row.

## Focus and activation

- Focus order with an empty query: search field, pinned cells in row-major
  order, recent rows in order, then search field again. Tab and Shift+Tab
  follow this order and wrap.
- Focus order with a query: search field, result rows, search field. Tab and
  Shift+Tab follow this order and wrap.
- In the pinned grid, Left and Right move to the previous or next pinned cell
  and wrap within the row; Up and Down move by six cells, clamped to the
  pinned list. In lists, Up and Down move to the previous or next focusable
  control; Down from the last row and Up from the first row go to the search
  field. Enter and Space activate the focused cell or row.
- Activating an app:
  1. Close Start with reason `launch` (keyboard focus returns to the previous
     app or none).
  2. Attempt to start the app path with `SYS_SPAWN`.
  3. On success (`pid >= 0`): log
     `FORGEFRAME: m4c shell app-launch name=<label> result=ok`, add the label
     to the recent list (front, unique, max 3), and let the compositor's
     window-state event add its taskbar button.
  4. On failure (negative code): log
     `FORGEFRAME: m4c shell app-launch name=<label> result=<code>` and add a
     notification with title `<label>` and body `Not installed yet` for `-5`,
     otherwise `Could not start (code <code>)`.
- The M4C disk image has no binaries for the six pinned app paths, so the
  failure path is the normal one until those apps ship. The failure path is
  how the gate produces a notification.
- Escape closes Start with reason `escape`. An outside press, Win+D or a
  switch to another flyout uses its reason from [`shell.md`](shell.md).

## Logs

- `FORGEFRAME: m4c shell start-open trigger=<button|search|win>`
- `FORGEFRAME: m4c shell start-close reason=<button|escape|outside|launch|switch|shortcut>`
- `FORGEFRAME: m4c shell app-launch name=<label> result=<ok|code>`
- `FORGEFRAME: m4c shell notification-add count=<n>` when a failed launch
  adds a notification
