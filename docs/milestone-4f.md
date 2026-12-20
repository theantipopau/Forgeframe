# Milestone 4F: tickless idle and display scaling

Status: **implemented and verified**. Out of scope: x2APIC one-shot support,
hardware timer calibration beyond the existing PIT/APIC calibration, a
user-facing display settings app, arbitrary scales other than 100/125/150/200,
vector fonts and non-integer glyph scales.

M4F closes M4 by adding the two remaining desktop items:

1. tickless idle on the local APIC one-shot timer, with periodic fallback;
2. display scaling at 100, 125, 150 and 200 percent with a documented
   resolution rule and boot option override.

## Tickless idle

- **Periodic at boot.** The APIC timer still starts in periodic vector-64 mode,
  so earlier gates and the boot path keep their existing timing. The timer
  logs `FORGEFRAME: m4f timer one-shot available=yes|no mode=periodic-at-boot
  fallback=periodic`.
- **One-shot probe.** `lapic::probe_one_shot()` writes vector 64 with the
  periodic and mask bits clear to LVT timer and reads it back. If the read-back
  differs (or on a `legacy-pic-timer` build), `ONE_SHOT_OK` stays false and the
  periodic tick remains the fallback.
- **Idle-only one-shot switch.** The timer switches to one-shot mode only when
  the scheduler has no ready process. `scheduler_loop()` calls `pick_ready()`;
  only when it returns `None` does it call `idle_wait()`, which calls
  `timer::arm_idle_until(deadline)`. That is the only caller of
  `arm_idle_until()`, and it calls `enter_one_shot_mode()` and logs
  `FORGEFRAME: m4f tickless mode=oneshot available=yes vector=64 tick-hz=100
  fallback=periodic-if-unavailable` once.
- **Periodic restore for running processes.** Before a ready process runs,
  `launch_slot()` calls `timer::arm_running_tick()`, which calls
  `enter_periodic_mode()` and restores the periodic LVT through
  `lapic::start_periodic_count()`. The first shortened reload consumes the
  elapsed part of the current period; the next timer IRQ restores the full
  reload. If fewer than `PERIODIC_RELOAD / 16` counts remain, that tick is
  counted immediately and the full periodic reload starts, so a near-zero
  periodic interval (which starves QEMU TCG's timer loop under parallel load)
  is never programmed. While two busy processes run, the timer therefore stays
  periodic and the M2C round-robin fairness gate is unchanged.
- **Tick accounting.** One-shot arms convert elapsed APIC counts against the
  calibrated `PERIODIC_RELOAD` count into whole ticks and carry the remainder
  in `RESIDUAL_COUNTS`; the tick count stays monotonic across mode switches and
  long idle gaps. `sync_hardware_interrupt()` converts elapsed counts when the
  keyboard, COM1 or PS/2 mouse IRQ arrives during an idle gap.
- **Idle.** When no process is ready, the scheduler computes the earliest
  deadline from sleeping processes (including the shell's wake-on-channel clock
  minute sleep) and any scheduler stop deadline, calls
  `timer::arm_idle_until(deadline)` and halts. Deadlines longer than the 32-bit
  count are chained; with no deadline the timer is loaded with its maximum count
  and the next hardware interrupt or expiry converts elapsed counts into ticks.
  A one-shot is therefore armed for the next deadline only.

## Display scaling

- **Resolution rule (`kernel/src/display.rs`).** The default scale follows the
  framebuffer width:

  | Framebuffer width | Scale | Console font |
  | --- | --- | --- |
  | `< 1600` | 100% | 8x16 |
  | `1600..2239` | 125% | 8x16 |
  | `2240..2879` | 150% | 8x16 |
  | `>= 2880` | 200% | 16x32 |

- **Boot override.** `forgeframe.scale=100|125|150|200` on the Limine command
  line overrides the rule (`source=cmdline`). An invalid value is ignored and
  leaves the rule result in force (`source=rule-invalid-cmdline-ignored`). The
  decision is logged as
  `FORGEFRAME: m4f display scale=N percent source=rule|cmdline|rule-invalid-cmdline-ignored resolution=WxH rule=width<1600:100,width<2240:125,width<2880:150,else:200 console-font=8x16|16x32`.
- **Propagation.** The scale is published in `SYSINFO.display_scale_percent`
  (SysInfo grew from 13 to 14 `u64` fields, 104 to 112 bytes in M4F; M5A
  extends it to 18 fields / 144 bytes with wall time and time zone, and the
  stabilisation change adds `serial_dropped` as field 19 / 152 bytes) and in
  `FbInfo.reserved` for the compositor. The framebuffer console uses the 8x16
  font at 100/125/150 and the 16x32 font at 200.
- **Toolkit (`user/src/ui/scale.rs`, `theme.rs`, `widgets.rs`).** `scale::px_at`
  scales logical lengths with round-half-up and a minimum of 1 px for positive
  non-zero lengths; `Theme::scaled(percent)` scales spacing, radii, focus width
  and integer glyph tokens. Glyph scales stay integer: 100/125/150 keep body
  8x16 and heading 16x32; 200 doubles both to the 16x32 cell. Icons pass the
  active percentage to the loader, which picks the nearest stored asset as
  specified in [`specs/icons.md`](specs/icons.md).
- **Compositor.** It logs `FORGEFRAME: m4f compositor scale=N percent`, sends
  the percentage to the shell in `MSG_SHELL_SCREEN.arg2`, raises shell surface
  limits to a 1280x1024 flyout and 128 px taskbar height, and keeps the
  512-px title mask anchored to the right edge for wider scaled windows.
- **Shell, Files and toolkit demo.** All geometry, hit testing, redraw
  rectangles, text field and window sizes use scaled logical constants. Each
  logs its scaled layout and `clipped=no`:
  `FORGEFRAME: m4f shell layout scale=N screen=WxH taskbar-h=... start=... qs=... notif=... clipped=no`,
  `FORGEFRAME: m4f files layout scale=N window=WxH at=X,Y clipped=no`, and
  `FORGEFRAME: m4f toolkit layout scale=N window=WxH clipped=no`.

## Gate

- **Kernel gate (`kernel/src/m4f_tests.rs`).** At boot it checks the display
  rule boundaries, logs the active scale and console font, records a 10-second
  (1000-tick) periodic baseline with the timer forced periodic, spawns the
  compositor and shell at tick 0, and checks the shell registered the clock
  deadline at tick 6000. It then moves the tick count to 5850, measures a
  20-tick idle gap before the clock (one timer IRQ instead of 20), runs past
  the minute boundary and verifies the clock wake and next deadline at 12000,
  runs a 1-second (100-tick)
  sleep probe (`m4f-probe.elf`) with a +2-tick tolerance, then spawns Files and
  later the toolkit demo while logging phases `desktop`, `start`, `qs`, `notif`,
  `toolkit` and `final`. It then measures a 10-second (1000-tick) tickless
  desktop idle window with `idle-begin`/`idle-end` markers, checks the ratio
  against the periodic baseline, finishes with a frame/heap/process-table
  no-leak check and `FORGEFRAME: M4F PASS`, exiting QEMU with status 85 (`0x2a`).
- **Host gate (`scripts/m4f_test.py`).** It boots six configurations:
  `scale-100` at 1280x800 auto (`source=rule`), `scale-100-override` at
  1600x1200 with `forgeframe.scale=100`, `scale-125` at 1600x1200 auto,
  `scale-150` at 1600x1200 with `forgeframe.scale=150`, `scale-200` at
  1600x1200 with `forgeframe.scale=200`, and `scale-200` at 512 MiB with
  `forgeframe.scale=200`. For each it checks the display log (scale, source,
  resolution, console font), one-shot and tickless logs, the 10-second periodic
  baseline vs the 10-second desktop idle IRQ count and ratio, host wall time for
  the 10-second idle window within ±1.0 s, clock wake (`clock-update
  time=00:01`), 1-second sleep probe elapsed 100..102 ticks, compositor/shell/
  Files/toolkit layout logs and `clipped=no`, captures screenshots of the
  desktop, Start, Quick Settings, Notifications and toolkit demo to
  `build/screenshots/m4f-gate/<config>/`, and pixel-checks scaled taskbar
  edges, Files surfaces, flyout fields/tiles/surfaces and toolkit controls.
- **Image/build wiring.** `scripts/build.sh --m4f-gate` builds
  `build/forgeframe-test-m4f-gate.img` with features
  `qemu-test-exit,framebuffer-console,m4f-gate-test` and
  `boot/limine-m4f.conf` (`forgeframe.milestone=4f forgeframe.boot=limine`).
  `scripts/test.sh` runs the M4F section after M4E, including the 512 MiB
  `scale-200` configuration.

## Verification

### Full suite

`./scripts/test.sh` was run with the M4F section and the 512 MiB `scale-200`
configuration. Full-suite result: **PASS** (exit 0) with **0 warnings**. All
earlier gates and negative controls passed. The M4F section passed 372/372
checks across six configurations: 310 checks for the five 256 MiB runs and 62
checks for the 512 MiB `scale-200` run.

### Tickless evidence

Measured over the same 10-second (1000-tick) guest interval at 100 Hz:

| Measurement | Periodic forced | Tickless idle | Tolerance / result |
| --- | --- | --- | --- |
| 10 s guest window | 1000 ticks, 1000 timer IRQs | 1000 ticks, 1 timer IRQ | Ratio **1000:1**; idle IRQs ≤ 2 and ≤ 1% of baseline |
| 1 s sleep probe | — | requested 100 ticks, elapsed 100 ticks | 100..102 ticks (±2 ticks = ±20 ms); pass in all six runs |
| Clock minute | — | deadline tick 6000, shell logs `clock-update time=00:01`, next deadline 12000 (M5A also covers timezone offsets) | Wakes at the minute boundary; 2 timer IRQs in the 180-tick sample |
| Uptime after 10 s idle | — | tick delta 1000 ticks (10.00 s guest) | Tick delta 1000..1002 (±2 ticks); host wall 10.05–10.08 s (512 MiB: 10.06 s) within ±1.0 s |

The 20-tick idle gap before the clock used 1 timer IRQ instead of 20. The
1-second probe's own sleep elapsed was 100 ticks in all six runs; the
end-to-end gate tick delta was 101–102 ticks (spawn and scheduling overhead
included).

### One-shot only when no process is ready

- `kernel/src/sched.rs`: `scheduler_loop()` calls `pick_ready()`; only when it
  returns `None` does it call `idle_wait()`. `idle_wait()` is the only caller of
  `timer::arm_idle_until()`.
- `kernel/src/sched.rs`: `launch_slot()` calls `timer::arm_running_tick()`
  before entering a ready process.
- `kernel/src/timer.rs`: `arm_running_tick()` calls `enter_periodic_mode()`,
  which restores the periodic LVT via `lapic::start_periodic_count()`;
  `arm_idle_until()` calls `enter_one_shot_mode()`. `apic_dispatch()` restores
  the full periodic reload after the first shortened period.
- The M2C fairness gate passed at 256 MiB and 512 MiB with two busy
  non-yielding processes: 256 MiB slices 72/72 and run ticks 143/143; 512 MiB
  slices 69/70 and run ticks 137/139. Its `m2c fairness` log line appears before
  the `m4f tickless mode=oneshot` line, which is emitted only at the later
  idle-task wave.

### Stabilisation gate coverage

- M4F stress gate (`scripts/m4f_stress_test.py`, `--m4f-stress` image):
  10,000 sleep/wake cycles (7 sleepers x 1,429 one-tick sleeps, tolerance
  2 ticks, observed max lateness 0), 10,000 acknowledged mouse input/wake
  cycles and 2,000 exact QMP-typed characters with mouse motion. Passing
  runs report 10,003 sleep wakes, 15,000 input events pushed (including the
  typing phase), 0 dropped/pending, ticks advancing, exit QEMU 87.
- M4C gate waits were reduced from the f1468d6 values (30/30/30/25 s) after the
  timer and i8042 fixes; the current 5 s count, 10 s marker, 25 s phase and
  4 s cursor waits passed 10 of 10 runs at 512 MiB 800x600.
- `scripts/smoke_test.py` now waits for the complete forbidden-marker line
  (including the trailing newline) before stopping QEMU for a negative-control
  failure, so a truncated serial prefix cannot fail the gate spuriously.
- Every `scripts/test.sh` run writes serial logs, QMP logs, screenshots,
  scratch/FAT images and FAT32 reports under its own unique
  `build/logs/run-<UTCstamp>-<pid>/` directory.
- Serial transmit is bounded: `serial::write_byte` waits at most 100,000 LSR
  polls, drops the byte and counts it otherwise. The BOOT COMPLETE resource
  line and `SysInfo.serial_dropped` report the count; every gate fails when it
  is non-zero except the dedicated `--serial-drop-test` image, which forces
  three drops and checks the probe, resource line and sysinfo. Gates use a
  per-run serial file tailed by a reader thread (or a continuously drained
  socket for the serial-input shell gates), so QEMU cannot block on serial
  output; QMP stays on its own socket.

### Invalid-icon log line

The invalid-icon log line is emitted as
`FORGEFRAME: icons result=invalid reason=<code>` by `log_icons()` in
`user/src/shell.rs` and `user/src/m4c_files.rs`. No `FOREGROUND:` prefix exists
in the source tree or in the gate logs, so no code or test change was needed.

### Screenshots

All 25 screenshots in `build/screenshots/m4f-gate/` (five screens per
configuration) were reviewed; no clipped controls were found. One desktop
screenshot per scale was kept for the README refresh:

- `build/screenshots/m4f-gate/readme/scale-100.png`
- `build/screenshots/m4f-gate/readme/scale-125.png`
- `build/screenshots/m4f-gate/readme/scale-150.png`
- `build/screenshots/m4f-gate/readme/scale-200.png`

Source files: `build/screenshots/m4f-gate/scale-100/desktop.png`,
`scale-125/desktop.png`, `scale-150/desktop.png` and `scale-200/desktop.png`.
