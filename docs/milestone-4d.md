# Milestone 4D-core: shared UI toolkit and text

Status: **implemented** (M4D-core). Out of scope: taskbar, Start menu, Quick
Settings, vector fonts, anti-aliasing, images and GPU.

## Scope

M4D-core adds one small `no_std` Rust UI library in `user/src/ui/` that every
Forgeframe app links: the compositor, the toolkit demo and any later base app.
No external crates are used. The library follows
[`design-language.md`](design-language.md) and
[ADR-0003](adr-0003-compositor-and-toolkit.md).

- **Drawing (`ui::draw`):** a software renderer into a client-owned 32-bit
  shared buffer. It provides `fill_rect`, `fill_rounded_rect`, one-pixel
  `stroke_rect` and `stroke_rounded_rect`, `blit`, and a clip rectangle. Every
  write checks the clip rectangle and the backing slice length; a bad
  coordinate or short buffer cannot write out of bounds.
- **Text (`ui::font`):** the Forgeframe Console bitmap font (8x16, and 16x32 at
  2x) parsed from the same `FFFONT1\0` compiled blob format the kernel uses.
  The blob is treated as untrusted: every header field, table entry, offset
  and length is validated. A malformed blob falls back to a built-in safe
  replacement glyph and never reads outside the slice or writes outside the
  canvas clip. The blob is **embedded** in each app with `include_bytes!` from
  `build/generated/console_font.bin`; `scripts/build.sh` now generates the font
  asset before building user programs. Font sources and the blob format are
  unchanged.
- **Theme (`ui::theme`):** colour, spacing, radius, typography, focus-width and
  motion tokens in one module with `DARK`, `LIGHT` and `HIGH_CONTRAST` values
  and one shared `ACCENT` colour. Names and values follow
  `docs/specs/tokens.md`; the token delta (`color_accent_text`, 
  `color_selection_text`, `focus_width`, motion timings and the high-contrast
  theme) is applied.
- **Widgets (`ui::widgets`):** label, button (normal, hover, pressed, focused,
  disabled), single-line text field (cursor and backspace), list (scroll,
  selection, hover) and title bar. Tab and Shift+Tab move keyboard focus;
  Enter or Space activates a focused button.
- **Window client and damage (`ui::app`):** `WindowClient` creates the shared
  buffer, window and title, exposes a bounds-checked `Canvas`, sends one
  `MSG_BUFFER_UPDATE` per damage rectangle, and blocks in `channel_recv` when
  idle. `DamageList` is bounded and merges pending rectangles if full.
- **Compositor:** draws window titles with the toolkit `TitleBar` widget into a
  bounded title cache. Titles arrive through `MSG_WINDOW_SET_TITLE` (kind 9,
  up to 32 bytes packed into `arg1..arg4`). Toolkit windows opt into pointer
  events with `MSG_FLAG_POINTER_EVENTS = 2`; legacy M4A/M4B demo windows do not
  set the flag, so their behaviour and pixel checks are unchanged.
- **Demo:** the desktop profile and M4D gate use one `toolkit_demo` app with a
  heading label, a text field, two buttons (one enabled, one disabled), a
  scrollable list and a status label. The legacy `demo.rs` clients remain only
  for the M4A/M4B gate images that need two windows and fixed pixel patterns.
  The compositor, toolkit demo, legacy demo and M4A/M4B probes line-buffer
  each log line into one write syscall so COM1 output never interleaves.

## Theme token names (canonical, from `docs/specs/tokens.md`)

Colour tokens: `color_bg`, `color_surface`, `color_surface_alt`, `color_text`,
`color_text_muted`, `color_border`, `color_accent`, `color_accent_text`,
`color_focus`, `color_hover`, `color_pressed`, `color_disabled`,
`color_selection`, `color_selection_text`, `color_field_bg`, `color_list_bg`,
`color_button`, `color_button_text`, `color_title_bg`, `color_title_text`,
`color_cursor`.

Spacing tokens: `space_xs` (4), `space_sm` (8), `space_md` (12), `space_lg`
(16), `space_xl` (24).

Radius tokens: `radius_sm` (4), `radius_md` (8), `radius_lg` (12).

Typography tokens: `font_scale_body` (1, 8x16), `font_scale_heading` (2,
16x32).

Focus and motion: `focus_width` (2, high contrast 3), `motion_fast_ms` (90),
`motion_normal_ms` (160), `motion_slow_ms` (220).

Themes: `DARK`, `LIGHT`, `HIGH_CONTRAST`. Accent: `ACCENT = 0x004C9AFF`
(shared by all themes).

## Toolkit API summary

- `ui::draw::{Color, Rect, Canvas}`: `Canvas::new`, `pixel`, `fill_rect`,
  `fill_rounded_rect`, `stroke_rect`, `stroke_rounded_rect`, `blit`, `clear`,
  `set_clip`, `reset_clip`.
- `ui::font::{Font, CONSOLE_FONT_BLOB, embedded_font, draw_text, text_width,
  draw_text_clipped}`: `Font::parse`, `Font::from_blob`, `is_valid`, `reason`,
  `for_each_run`, `find`, `index_for`, `glyph_count`, `fallback_index`.
- `ui::theme::{Theme, DARK, LIGHT, HIGH_CONTRAST, ACCENT}`.
- `ui::widgets::{Label, Button, ButtonState, TextField, List, TitleBar,
  TextBuffer}`.
- `ui::app::{WindowClient, DamageList}`.

## Verification

The M4D gate (`scripts/m4d_test.py`, `m4d-gate-test` image) boots at 256 MiB
and 512 MiB and checks:

- screenshot pixels at known widget positions and text pixels (initial,
  hover, pressed, focused and final states);
- typing into the text field through QMP shows the typed text, and Backspace
  removes the last character;
- Tab and Shift+Tab move focus, Enter and Space activate the focused button,
  clicking selects a list item and the wheel scrolls the list;
- idle: 0 compositor pixels copied, CPU halting, demo app blocked;
- malformed font blobs fall back safely in the toolkit font probe;
- no frame, heap or process-table leaks;
- all M0-M4B gates still pass, including x2APIC `-cpu max`.

### Recorded results (256 MiB and 512 MiB)

- `scripts/m4d_test.py`: **86/86 checks passed** at both 256 MiB and 512 MiB;
  kernel gate `FORGEFRAME: M4D PASS checks=18/18`; QEMU exit status 79.
- Idle figures (final full-suite run): 256 MiB `ticks-before=16 ticks-after=36 halts=20 idle-halts-before=0 idle-halts-after=20 ready-before=0 ready-after=0 input-pending=0 action=idle-halt`;
  512 MiB `ticks-before=16 ticks-after=36 halts=20 idle-halts-before=0 idle-halts-after=20 ready-before=0 ready-after=0 input-pending=0 action=idle-halt`,
  with **0** compositor frames and **0** pixels copied in the idle window.
- Input: `pushed=41 dropped=0 ring-pending=0 mouse-packets=20 sync-errors=0 overflow-errors=0 wheel=yes`.
- No leaks: `free-frames=50686` (256 MiB) / `116218` (512 MiB), equal to
  baseline; `frames-allocated=47`, `heap-in-use=0`, `live=0 zombies=0 table-occupied=0`.
- Malformed-font probe: `fixtures=13/13 valid=yes`, every fixture fell back to
  the safe replacement glyph with bounded runs and drawn pixels.
- Desktop profile (`scripts/m4a_test.py --mode desktop`): 26/26 checks passed
  with the single toolkit demo window; the M4A/M4B gate images keep the legacy
  two-window demo.

Screenshots (real QEMU screendumps):

- `build/screenshots/m4d-gate-256M-initial.png`, `-hover.png`, `-pressed.png`,
  `-focused.png`, `m4d-gate-256M.png`
- `build/screenshots/m4d-gate-512M-initial.png`, `-hover.png`, `-pressed.png`,
  `-focused.png`, `m4d-gate-512M.png`

Exact commands:

```sh
./scripts/build.sh --m4d-gate
python scripts/m4d_test.py --image build/forgeframe-test-m4d-gate.img \
  --memory 256M --log-prefix build/logs/m4d-gate-256M \
  --png build/screenshots/m4d-gate-256M.png --timeout 180
python scripts/m4d_test.py --image build/forgeframe-test-m4d-gate.img \
  --memory 512M --log-prefix build/logs/m4d-gate-512M \
  --png build/screenshots/m4d-gate-512M.png --timeout 180
./scripts/test.sh
```
