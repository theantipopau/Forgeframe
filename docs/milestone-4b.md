# Milestone 4B - input, focus and window buffer limits

Status: **implemented and verified, uncommitted** at the M4B handoff.

## Scope

- PS/2 mouse on the i8042 aux port, ISA IRQ12 through the IOAPIC (MADT
  overrides), 3-byte packets with sync checking and error counting, and
  IntelliMouse 4-byte wheel packets when the device reports wheel support.
- Desktop input events for key down/up with modifiers, mouse moves, buttons
  and wheel, delivered only to the compositor through `SYS_INPUT_READ` (28).
  Other processes receive `-3`.
- Software cursor with damage tracking and clamping; click focus/raise;
  title-bar drag; keyboard routing only to the focused client; distinct
  focused border; Alt+Tab focus cycle; Win+D desktop toggle.
- Shared-memory limits raised so a 1920x1080 32-bit buffer fits one object,
  with a dynamic system-wide limit from boot free frames and a documented cap.

Out of scope: taskbar, Start menu, text/toolkit, USB/virtio input, touch,
gestures and GPU.

## Kernel mechanisms

| Limit | Value |
| --- | --- |
| Input ring | 512 events x 32 bytes, static |
| Mouse IRQ | ISA IRQ12 -> vector 67 (desktop/M4B gate only) |
| Pages per shared-memory object | 2025 (8,294,400 bytes) |
| Shared-memory pages system-wide | `min(free_frames_at_boot/8, 16384)`, cap 64 MiB |
| Shared-memory mappings per process | 20 |
| Shared-memory mapping window | `0x40000000`, stride 8,294,400 bytes |

- `SYS_INPUT_READ` is compositor-only and blocks in `ProcessState::BlockedInput`.
  It returns `0` with one event, `1` when channel work is pending, `-1` bad
  length, `-2` bad pointer, `-3` not compositor.
- Shared input event layout (32 bytes): kind, mods, code, value, dx, dy,
  reserved. Kinds 1..6, modifier bits Shift/Ctrl/Alt/Win, set-1 key codes with
  `0x100` for E0-extended keys.
- The keyboard IRQ sends desktop key events to the input ring after `fb_map`
  enters desktop mode; COM1 and the non-desktop M3B console path are unchanged.

## Compositor and demo changes

- `user/src/compositor.rs` draws a clamped 12x18 cursor with old/new damage
  rectangles, handles click focus/raise, title-bar drag, Alt+Tab, Win+D and
  focused-only `MSG_INPUT` keyboard routing. Alt and Win are compositor
  shortcut modifiers: their key-down and key-up events are consumed and never
  sent to a client. The focused border is white; unfocused windows stay orange.
  The idle log includes the real cumulative pixel counter (`total-pixels`).
- `user/src/demo.rs` logs received `MSG_INPUT` events and never receives input
  intended for another window.
- `user/src/m4b_probe.rs` checks input denial, 1920x1080 create/map/stride/
  edge isolation, unmap/reuse, over-limit refusals and the system-wide limit.

## Verification (QEMU, 256 MiB and 512 MiB)

- `scripts/m4b_test.py` drives QMP `input-send-event` for mouse moves, clicks,
  title-bar drag, edge clamping moves, wheel, Alt+Tab, Win+D and keys. It checks
  cursor clamps at (0,0) and bottom-right, that cursor-only frames copy only
  old/new 12x18 rectangles (432 pixels), click focus/z-order, client receipt
  logs, focused-only routing with Alt/Win modifiers consumed by the compositor,
  unfocused isolation, decoder sync-loss recovery, the idle gate window
  containing zero compositor frame copies with no runnable work and the CPU
  halting, screenshot pixels at the dragged window position, the 1920x1080
  buffer probe and no leaks.
- Host cursor loop uses the compositor cursor logs; screenshots are written to
  `build/screenshots/m4b-gate-256M.png` and
  `build/screenshots/m4b-gate-512M.png` with serial logs
  `build/logs/m4b-gate-256M.log` and `build/logs/m4b-gate-512M.log`.
- Gate boot exits with QEMU status 77 (`QEMU_M4B_EXIT_CODE=0x26`).

## Commands

```bash
./scripts/build.sh --m4b-gate
python scripts/m4b_test.py --image build/forgeframe-test-m4b-gate.img --memory 256M --log-prefix build/logs/m4b-gate-256M --png build/screenshots/m4b-gate-256M.png --timeout 120
python scripts/m4b_test.py --image build/forgeframe-test-m4b-gate.img --memory 512M --log-prefix build/logs/m4b-gate-512M --png build/screenshots/m4b-gate-512M.png --timeout 120
./scripts/test.sh
```
