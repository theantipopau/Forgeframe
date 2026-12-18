# Milestone 4C: desktop shell

Status: **implemented** (M4C). Out of scope: real network, audio or power
devices, app-to-shell notifications, toast banners, theme switcher, display
scale UI, desktop widgets, blur/shadows and touch.

> **M4E update:** the placeholder Files window described below was replaced in
> M4E by the real Files app (`user/src/m4c_files.rs`: 512x384 at (80,48), VFS
> navigation, copy/rename/delete and read-only `/ram`). The backend limits
> recorded below (20 handles, 20 mappings, 24 objects) were raised in M4E to a
> 64-window cap, 72 compositor-role handles and mappings, and 72 shared-memory
> objects. The verification figures and pixel checks below are the M4C
> placeholder results at commit `0ea2dde`; `scripts/m4c_test.py` now launches
> the real Files app. See `docs/milestone-4e.md`.

## Scope

M4C adds the ring-3 desktop shell and its supporting apps, compositor
behaviour and kernel calls. The shell follows
[`specs/shell.md`](specs/shell.md), [`specs/taskbar.md`](specs/taskbar.md),
[`specs/start-menu.md`](specs/start-menu.md),
[`specs/quick-settings.md`](specs/quick-settings.md),
[`specs/notifications.md`](specs/notifications.md) and
[`specs/tokens.md`](specs/tokens.md), using the M4D toolkit and theme tokens.

- **Shell (`user/src/shell.rs`):** a normal ring-3 process with static,
  bounded state and one event loop that blocks in `channel_recv` when idle and
  uses wake-on-channel `SYS_SLEEP` for the next minute boundary. It owns four
  shared-memory surfaces: taskbar, Start menu, Quick Settings and Notifications.
  It draws only into its own buffers with the shared toolkit renderer, font and
  tokens, and never maps another process's buffer or the framebuffer.
- **Taskbar:** 48 px high at `H - 48`, square corners. The centred group holds
  Start (40x40), Search (96x32), pinned Files and Terminal (40x40 each) and
  running app buttons (40x40 each, 4 px gaps). With four running apps the group
  is 416 px wide at both gate resolutions. The right tray holds Quick Settings
  (64x40, three glyphs), Notifications (40x40 bell) and the clock (64x40,
  `HH:MM`). Running buttons show a 6 px accent indicator when unfocused or
  minimised and a 16 px indicator when focused; the Files pinned button also
  shows the running/focused indicator. Icons are simple geometric 24x24 glyphs
  (Start 16x16).
- **Start menu:** 560x348 at `((W - 560) / 2, H - 56 - 348)`. It has a focused
  search field with caret and `Search apps` placeholder, a six-app pinned grid
  (Files, Terminal, Editor, Browser, Photos, Settings), a `Recommended` section
  with up to three recent apps or `No recent items yet`, and live filtering by
  typed query. Enter or a click launches the selected app through
  `spawn("/disk/bin/files", ...)`; a failed launch adds a notification. Close
  reasons are `button`, `escape`, `outside`, `launch`, `shortcut`, `switch` and
  `taskbar`; Win opens and closes Start, and the taskbar Start button toggles
  it.
- **Files app (`user/src/m4c_files.rs`):** at M4C this was a **placeholder
  window** (replaced by the real Files app in M4E; see
  `docs/milestone-4e.md`). It opened a 400x260 toolkit window at (320, 180),
  title `Files`, and drew five static sample rows (`Documents`, `Pictures`,
  `Music`, `Downloads`, `Notes.txt`). It did not read or change the
  filesystem, navigate directories or open files. It exited with status 0 on
  `q`; the shell reaped it with `wait_nohang` and removed its taskbar entry.
  Taskbar clicks focus, minimise and restore the window; Alt+Tab cycles app
  focus; clicking a running app while a flyout is open closes the flyout with
  reason `taskbar` and activates the app.
- **Quick Settings:** 384x196 at `(W - 8 - 384, H - 56 - 196)`. Network, Sound
  and Power render as disabled `Unavailable` tiles with no hover, press or
  focus. Do Not Disturb is a functional Off/On toggle, initial Off, with
  keyboard focus, hover, pressed and focus-ring states. Tab/Shift+Tab and
  arrows move between interactive tiles; Enter/Space toggles. Close reasons
  are `button`, `escape`, `outside`, `focus`, `shortcut`, `switch` and
  `taskbar`.
- **Notifications:** 384x480 at `(W - 8 - 384, H - 56 - 480)`. It shows the
  clock, date, December 2026 calendar with today highlighted, a `Notifications`
  header, `Clear all` when non-empty, and up to four visible rows of an
  in-memory queue of at most eight notifications (newest first). Rows dismiss
  on click or Enter/Space; Clear all empties the queue; wheel and focus scroll
  the list. Empty state shows `No notifications`. Close reasons are `button`,
  `escape`, `outside`, `shortcut` and `switch`. There is no toast banner.
- **Test client (`user/src/m4c_test_client.rs`):** posts a notification through
  the test-only `MSG_TEST_NOTIFY` message so the gate can prove the queue and
  panel. The compositor accepts this message only when it is started in the
  M4C gate test mode (spawn case 1); normal desktop runs reject it with `-1`.
  This is not a production app-to-shell notification protocol.
- **Compositor (`user/src/compositor.rs`):** adds shell surface flags
  (`MSG_FLAG_SHELL`, `MSG_FLAG_SHELL_FLYOUT`, `MSG_FLAG_INITIAL_HIDDEN`),
  frameless shell layers, flyout rounded-corner clipping, activation and
  minimise messages, shell dismissal/command/state/reap routing, and
  test-notification forwarding. Base app/desktop pixels are composed first,
  then non-flyout shell surfaces (taskbar), then flyouts, so flyouts sit above
  app windows and the taskbar stays visible.
- **Kernel:** adds `SYS_GETPID` (29) and `SYS_WAIT_NOHANG` (30), raises
  `MAX_HANDLES` and `MAX_SHM_MAPPINGS` from 8 to 20 per process and
  `MAX_SHM_OBJECTS` from 12 to 24 system-wide so the compositor, shell and
  launched Files window fit at once, and adds the `m4c-gate-test` feature and
  gate phases.

## Spec deviations and documented limits

- **Clock (M4C historical; superseded by M5A):** no RTC existed yet. The shell derives the time from
  `SYS_SYSINFO.ticks` and `tick_hz` with the documented fixed start
  `2026-12-17 00:00:00 UTC` (epoch day 20804, Thursday) and logs
  `clock source=none`. It sleeps with `SYS_SLEEP` until the next minute boundary
  using the wake-on-channel flag so input is not delayed, logs
  `clock-update time=HH:MM`, redraws only the taskbar clock rectangle and, at
  midnight, the date and calendar when Notifications is open. This overrides
  the spec `--:--` / `Date unavailable` fallback until an RTC exists. The
  calendar and date are therefore shown. M5A replaces this with the CMOS RTC
  plus the fixed time-zone boot option and keeps the fixed start only as the
  kernel's logged invalid-RTC fallback.
- **Quick Settings capabilities:** M4C has no network stack, audio device or
  battery driver. Network, Sound and Power are visual/state-only `Unavailable`
  tiles; Do Not Disturb is functional and logs
  `quick-toggle name=dnd on=<0|1>`. Capability hooks remain for later
  milestones.
- **Notifications:** the queue is in-memory and bounded to eight entries.
  Toast banners and a production app-to-shell notification protocol are out of
  scope; the test client uses a test-only message to post one notification.
- **Backend limits (superseded in M4E):** at M4C, `MAX_HANDLES = 20` and
  `MAX_SHM_MAPPINGS = 20` per process and `MAX_SHM_OBJECTS = 24` system-wide.
  The compositor needed 9 handles and 9 mappings at gate time (four demo
  buffers, four shell surfaces and the Files window), the shell needed 4
  handles and 4 mappings for its surfaces, and each demo or Files app needed 1.
  The old cap of 8 failed when the compositor received the Files buffer
  (`channel send refused reason=handle-pass ret=-11`). The cap of 20 left
  bounded headroom above the 9 live buffers and was tested by the M4A probe.
  The system-wide object cap of 24 kept the 9 M4C objects and let the M4A probe
  hold 2 demo objects plus create 20 handles to prove the 20-handle limit. The
  per-process shared-memory page quota (`4096` pages / 16 MiB) was unchanged,
  counting each referenced object once; the system-wide page limit
  `min(free_frames_at_boot / 8, 16384)` was also unchanged. M4E raises these
  limits to `MAX_WINDOWS = 64`, compositor-role `MAX_COMPOSITOR_HANDLES = 72`
  and `MAX_COMPOSITOR_MAPPINGS = 72`, and `MAX_SHM_OBJECTS = 72` (ordinary
  processes keep 20 handles and 20 mappings); see `docs/process-model.md` and
  `docs/milestone-4e.md`.

## Syscall and message additions

| Item | Value | Purpose |
| --- | --- | --- |
| `SYS_GETPID` | 29 | `getpid()` returns the calling process pid |
| `SYS_WAIT_NOHANG` | 30 | `wait_nohang(pid, status_ptr)` returns `0` after reaping an exited child, `1` while live, `-2` bad pointer, `-3` not a child; reap reason `wait-nohang` |
| `MSG_WINDOW_ACTIVATE` | 10 | shell asks the compositor to activate/focus a window |
| `MSG_WINDOW_MINIMIZE` | 11 | shell asks the compositor to minimise a window |
| `MSG_SHELL_HELLO` | 12 | shell registers with the compositor |
| `MSG_TEST_NOTIFY` | 13 | test-only notification post from the test client; accepted only when the compositor runs in M4C gate test mode |
| `MSG_SHELL_READY` | 14 | shell tells the compositor its surfaces are ready |
| `MSG_SHELL_DISMISS` | `0x8005` | compositor tells the shell to close a flyout with a reason |
| `MSG_SHELL_COMMAND` | `0x8006` | compositor forwards shell hotkeys/commands |
| `MSG_SHELL_SCREEN` | `0x8007` | compositor reports screen size to the shell |
| `MSG_SHELL_NOTIFY` | `0x8008` | compositor forwards a notification to the shell |
| `MSG_SHELL_REAP` | `0x8009` | compositor tells the shell a child exited |
| `MSG_SHELL_STATE_ACK` | `0x800B` | shell acknowledges window-state metadata |
| `MSG_FLAG_SHELL` | 4 | frameless shell surface |
| `MSG_FLAG_SHELL_FLYOUT` | 8 | flyout layer above taskbar |
| `MSG_FLAG_INITIAL_HIDDEN` | 16 | surface starts hidden |

## Files

New:

- `user/src/shell.rs` — desktop shell process.
- `user/src/m4c_files.rs` — placeholder Files window for the gate; replaced by the real Files app in M4E.
- `user/src/m4c_test_client.rs` — test client that posts a notification.
- `kernel/src/m4c_tests.rs` — kernel gate phases and checks.
- `scripts/m4c_test.py` — host QMP/pixel/log gate harness.
- `docs/milestone-4c.md` — this document.

Modified:

- `user/src/compositor.rs` — shell layers, flyout clipping, activation,
  minimise, dismissal/commands, state metadata, test notifications, layering
  fix.
- `user/src/sys.rs` — `SYS_GETPID`, `SYS_WAIT_NOHANG`, M4C message constants.
- `kernel/src/process.rs`, `kernel/src/sched.rs` — syscall dispatch and
  `wait_nohang` implementation.
- `kernel/src/ipc.rs` — `MAX_HANDLES = 20`, `MAX_SHM_MAPPINGS = 20`,
  `MAX_SHM_OBJECTS = 24`, wake-on-channel pending helper.
- `kernel/src/main.rs`, `kernel/src/arch/x86_64/mod.rs`,
  `kernel/src/arch/x86_64/paging.rs`, `kernel/src/acpi.rs`,
  `kernel/src/fat32.rs`, `kernel/src/supervisor.rs`, `kernel/Cargo.toml` —
  `m4c-gate-test` feature wiring and gate boot.
- `user/Cargo.toml`, `scripts/build-user.sh`, `scripts/build.sh` — shell,
  Files, test client binaries and `--m4c-gate` image.
- `scripts/m4a_test.py`, `scripts/m4b_test.py`, `user/src/m4a_probe.rs` —
  expected limits updated to 20 handles, 20 mappings and 24 objects.
- `scripts/test.sh` — M4C gate section for 256M/512M at 1280x800 and 800x600.
- `docs/process-model.md`, `docs/milestone-4a.md`, `docs/milestone-4b.md` —
  syscall table, M4C notes and limit prose.

## Verification

The M4C gate (`scripts/m4c_test.py`, `m4c-gate-test` image) boots at 256 MiB
and 512 MiB at 1280x800 and 800x600. It checks:

- taskbar geometry and pixels at both resolutions: top border, surface fill,
  centred group width 416 px, Start/Search/pinned/running glyphs, 6 px and
  16 px indicators, tray buttons and clock;
- Start open from button and Win, search field focus ring/caret/placeholder,
  six pinned glyphs and labels, `Recommended`, empty and recent states, typed
  filter `files` with one result row, launch of `/disk/bin/files`, and close
  reasons `button`, `launch`, `escape`, `outside`, `shortcut`, `switch` and
  `taskbar`;
- Files window pixels (title bar, rows, focused white border, unfocused orange
  border), taskbar focus/minimise/restore, Alt+Tab focus, taskbar-action close
  of Quick Settings, `q` exit, taskbar entry removal and `wait_nohang` reap;
- Quick Settings pixels and states: disabled Network/Sound/Power tiles,
  functional DND Off/On toggle, focus ring, keyboard Tab/Shift+Tab/arrows and
  Enter/Space, close reasons `button`, `escape`, `outside`, `shortcut`,
  `switch`, `focus` and `taskbar`;
- Notifications pixels and states: clock/date/calendar, today highlight,
  rows, focus ring, Clear all, empty state, test-client notification, dismiss
  and clear, close reasons `button`, `shortcut`, `escape`, `outside` and
  `switch`;
- clock advances from kernel ticks to `00:01` and logs `clock-update`;
- launch failure adds a `Terminal / Not installed yet` notification;
- initial and final idle windows: 0 compositor frames and 0 pixels copied, no
  runnable work, CPU halting, 20 idle halts;
- no frame, heap or process-table leaks; no kernel FATAL/panic/exception;
- QEMU exit status 81 (`QEMU_M4C_EXIT_CODE=0x28`) and kernel
  `FORGEFRAME: M4C PASS checks=21/21`.

### Recorded results (final full-suite run)

Full suite command `./scripts/test.sh` exited `0` with no build warnings. All
gates passed on the first run; no timing-sensitive gate needed a rerun.

| Config | Host checks | Kernel gate | Idle initial (`ticks-before/after`, `idle-halts-before/after`) | Idle final (`ticks-before/after`, `idle-halts-before/after`) | Input summary | No-leak baseline |
| --- | --- | --- | --- | --- | --- | --- |
| 256 MiB 1280x800 | 316 passed, 0 failed | `M4C PASS checks=21/21` | `79/99`, `0/20` | `7400/7420`, `7127/7147` | `pushed=370 dropped=0 ring-pending=0 mouse-packets=320 sync-errors=0 overflow-errors=0 wheel=yes` | `free-frames=49231 frames-allocated=57 heap-in-use=0 live=0 zombies=0 table-occupied=0` |
| 256 MiB 800x600 | 316 passed, 0 failed | `M4C PASS checks=21/21` | `73/93`, `0/20` | `7394/7414`, `7055/7075` | `pushed=303 dropped=0 ring-pending=0 mouse-packets=253 sync-errors=0 overflow-errors=0 wheel=yes` | `free-frames=49280 frames-allocated=56 heap-in-use=0 live=0 zombies=0 table-occupied=0` |
| 512 MiB 1280x800 | 316 passed, 0 failed | `M4C PASS checks=21/21` | `80/100`, `0/20` | `7402/7422`, `7126/7146` | `pushed=370 dropped=0 ring-pending=0 mouse-packets=320 sync-errors=0 overflow-errors=0 wheel=yes` | `free-frames=114763 frames-allocated=57 heap-in-use=0 live=0 zombies=0 table-occupied=0` |
| 512 MiB 800x600 | 316 passed, 0 failed | `M4C PASS checks=21/21` | `76/96`, `0/20` | `7397/7417`, `7034/7054` | `pushed=303 dropped=0 ring-pending=0 mouse-packets=253 sync-errors=0 overflow-errors=0 wheel=yes` | `free-frames=114812 frames-allocated=56 heap-in-use=0 live=0 zombies=0 table-occupied=0` |

All four runs log `clock source=none` and `clock-update time=00:01` in the
original M4C builds (M5A changes the line to `clock source=rtc ... tz=...`).
`ready-before=0 ready-after=0 input-pending=0 action=idle-halt` in the final
idle window, and QEMU exit status 81. Both idle windows show zero compositor
frames and zero pixels copied, 20 halts, and no runnable work. The final
no-leak line has `free-equal=yes`, `heap-equal=yes`, `live=0 zombies=0
table-occupied=0 pass=yes`.

### Expected-pixel updates and why

- The M4C gate added new pixel checks for the shell layout at both
  resolutions: taskbar geometry (48 px bar, 416 px centred group with four
  running apps), Start panel (560x348), Quick Settings (384x196), Notifications
  (384x480), the placeholder Files window (400x260 at 320,180) and the shared
  theme tokens. After M4E, `scripts/m4c_test.py` checks the real Files window
  (512x384 at 80,48). These were new checks, not changes to existing gate
  pixels.
- The Files-minimised check expects `(321, 280)` to show the underlying demo
  window's disabled-button fill `(74, 85, 101)` instead of the Files focused
  border, because that point lies inside the demo window's Disabled button.
  The Files row pixel `(540, 288)` returns to the demo surface `(36, 48, 63)`.
- The gate parks the cursor at `(W - 20, 4)` instead of `(4, 4)` so the
  desktop background check at `(8, 8)` is not covered by the cursor glyph.
- The Start `win-start` check expects the recent `Files` row after Files has
  been launched, instead of the initial `No recent items yet` empty state.
- At M4C, M4A/M4B expected limits changed to 20 handles, 20 mappings and 24
  shared-memory objects to match the backend limit increase; the M4A probe
  then checked the twentieth mapping/handle and the 25th object refusal. M4E
  raises the system object cap to 72: the M4A probe now checks the 20-handle
  refusal after holding 20 mapped objects and 20 handles, and no gate
  exercises a 73rd-object refusal. M4D expected pixels are unchanged (Gate 3
  token delta was already committed).

### Screenshots

Each config writes 14 PNGs under `build/screenshots/m4c-gate-<size>-<res>/`:
`desktop.png`, `start.png`, `start-filter.png`, `files.png`,
`files-focused.png`, `files-minimized.png`, `files-restored.png`,
`win-start.png`, `qs.png`, `qs-dnd-on.png`, `notifications-2.png`,
`notifications-1.png`, `notifications-empty.png` and `final.png`.

### Gate status

| Gate | Status |
| --- | --- |
| Full suite (`./scripts/test.sh`) | PASS (exit 0, 0 warnings, no reruns) |
| M0-M3E (including x2APIC `-cpu max`) | PASS |
| M4A (gate, crash, desktop) | PASS |
| M4B | PASS |
| M4D-core | PASS |
| M4C 256 MiB 1280x800 | PASS |
| M4C 256 MiB 800x600 | PASS |
| M4C 512 MiB 1280x800 | PASS |
| M4C 512 MiB 800x600 | PASS |

## Commands

```bash
./scripts/build.sh --m4c-gate
python scripts/m4c_test.py --image build/forgeframe-test-m4c-gate.img --memory 256M --resolution 1280x800 --log-prefix build/logs/m4c-gate-256M-1280x800 --png-prefix build/screenshots/m4c-gate-256M-1280x800 --timeout 180
python scripts/m4c_test.py --image build/forgeframe-test-m4c-gate.img --memory 256M --resolution 800x600 --log-prefix build/logs/m4c-gate-256M-800x600 --png-prefix build/screenshots/m4c-gate-256M-800x600 --timeout 180
python scripts/m4c_test.py --image build/forgeframe-test-m4c-gate.img --memory 512M --resolution 1280x800 --log-prefix build/logs/m4c-gate-512M-1280x800 --png-prefix build/screenshots/m4c-gate-512M-1280x800 --timeout 180
python scripts/m4c_test.py --image build/forgeframe-test-m4c-gate.img --memory 512M --resolution 800x600 --log-prefix build/logs/m4c-gate-512M-800x600 --png-prefix build/screenshots/m4c-gate-512M-800x600 --timeout 180
./scripts/test.sh
```
