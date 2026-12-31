# Known issues

Status: open. Owner of the compositor fix: Agent 2 (`user/src/compositor.rs`,
`user/src/shell.rs`).

## 1. M4J: compositor animation stall when Settings opens during an Editor menu theme capture

### Impact

- Gate: **M4J** (Desktop usability), phase `editor context menu`
  (`scripts/m4j_test.py::capture_context_themes -> set_theme_via_settings`,
  waiting for `FORGEFRAME: m4k settings ready pid=` with a 15 s timeout).
- Configuration: **256 MiB RAM, 1280x800**, fresh desktop image, QEMU TCG
  (`clock source=ticks tick-hz=100 invariant-tsc=no resolution-ns=10000000`,
  `m4f timer one-shot available=yes`).
- Symptom: the Settings window-opening animation starts and never ends. The
  compositor stops logging frames and never logs `motion-end kind=open`, the
  taskbar entry stays `state=running name=Settings`, and the Settings process
  (pid 11) is still blocked in channel receive when the host timeout fires.

### Observed stall log

`build/logs/m4j-fix.log` (3351 lines, untraced build, 2026-12-31 09:13). Last
compositor lines, in order:

```text
FORGEFRAME: m4a compositor frame=385 windows=8 damage_rects=13 pixels-copied=638226
FORGEFRAME: m4v2 compositor motion-present frame=385 dt-us=4350000 damage-rects=13 pixels-copied=638226
FORGEFRAME: m4a compositor window-create owner=11 id=1 x=304 y=198 w=768 h=451 outer=772x487 z=7
FORGEFRAME: m4a compositor frame=386 windows=8 damage_rects=1 pixels-copied=1600
FORGEFRAME: m4v2 compositor motion-present frame=386 dt-us=60000 damage-rects=1 pixels-copied=1600
FORGEFRAME: m4a compositor frame=387 windows=8 damage_rects=5 pixels-copied=638226
FORGEFRAME: m4v2 compositor motion-present frame=387 dt-us=0 damage-rects=5 pixels-copied=638226
FORGEFRAME: m4a compositor frame=388 windows=8 damage_rects=1 pixels-copied=61440
FORGEFRAME: m4v2 compositor motion-present frame=388 dt-us=80000 damage-rects=1 pixels-copied=61440
FORGEFRAME: m4a compositor frame=389 windows=8 damage_rects=1 pixels-copied=24576
FORGEFRAME: m4v2 compositor motion-present frame=389 dt-us=10000 damage-rects=1 pixels-copied=24576
FORGEFRAME: m4d compositor title-set owner=11 id=1 len=8 title=Settings
FORGEFRAME: m4a channel recv completed pid=3 ret=0 state=ready
FORGEFRAME: m4a channel recv completed pid=11 ret=0 state=ready
FORGEFRAME: m4c shell taskbar-run state=running name=Settings
FORGEFRAME: m4a channel recv blocked pid=3 ptr=0x00000000007ffce8 state=blocked-channel
```

What is missing after `motion-start kind=open owner=11 id=1 dur-us=167000
curve=enter` (earlier in the same log):

- no `FORGEFRAME: m4v2 compositor motion-end kind=open owner=11 id=1 ...`
- no further `m4a compositor frame=` lines
- no `m4a compositor idle` marker
- no `m4k settings ready pid=11 window=1` (Settings logs this only after the
  compositor reaches the animation end and replies; in the traced run it
  appears right after `motion-end`).

The last kernel-side line is zero pid=3 (shell) blocked on its compositor
channel; pid 11 (Settings) is also blocked in channel receive. No failure
refusal or fault is logged by the kernel, so this is not a crash.

### Trace run

Temporary instrumentation is saved on the local, unpushed branch
`debug/anim-stall` (commit `77ea99a`, based on `9595c5c`). It adds
`m4v2trace seq=N tag ...` lines around `present()` and the compositor main
loop (`user_main`): `sleep`, `wake`, `poll`, `msg`, `msgdone`, `tickchk`,
`ticked`, `idle`, `idlewake`, with a 600-call budget that resets on each
`ANIM_OPEN`.

Trace run log: `build/logs/m4j-trace.log` (15421 `m4v2trace` lines,
`build/logs/m4j-trace.out`). Result:

- The stall did **not** reproduce; all 26 `motion-start kind=open` animations
  had a matching `motion-end kind=open`.
- Every traced `sleep` had `a=0`, i.e. the absolute nanosecond deadline passed
  to `sleep_until_ns(deadline)` was already in the past when the syscall ran,
  so `syscall_sleep_current` returned immediately without blocking. Wake
  lateness (`wake a=`) was 23–153 ms late.
- Why: the serial trace in `present()` makes every frame overrun the 16.667 ms
  frame deadline, so the compositor always takes the `value <= now_ns` early
  return. The future nanosecond-deadline sleep path was never exercised under
  trace. In the untraced stall the loop is fast enough to sleep on a future
  deadline, so the trace instrumentation masks the fault.
- Kernel review: `syscall_sleep_current`, `complete_sleeps`, `sleepers_expired`,
  `next_ns_deadline`, `arm_idle_until_ns` (tick-derived clock path), the
  one-shot APIC timer handler and the channel send/recv wake paths were read.
  The single-process `m4v pace` probe (120 frames of future
  `sleep_until_ns`, tick-derived clock) passes in the ENABLERS logs
  (max error 6.7 ms), so the basic future-deadline path works alone. No kernel
  change was made; a lost wake or lost tick that only happens with the desktop
  processes present is not ruled out, and the compositor-side loop between
  `handle_set_title`/`maybe_send_state` and the next `motion_tick` is also
  still a candidate. The missing `motion-end` and silence of both the
  compositor and kernel after `title-set` are the key evidence.

### Exact reproduction

```bash
# From the repo root, on a clean main build (no trace instrumentation).
python3 scripts/m4j_test.py
# or, to build the desktop image and run only the gate:
scripts/test.sh --only M4J
```

Sequence: boot the desktop at 256 MiB / 1280x800; open Editor; right-click to
open its context menu; the gate captures dark, light and high-contrast menu
screenshots, switching themes through Settings (`set_theme_via_settings` ->
Settings taskbar pin 2). In the failing run the Settings window (`owner=11`)
opens during the dark/light capture; its open animation starts and stops after
frame 389/`title-set`, and the gate fails the 15 s wait for
`m4k settings ready pid=`.

Evidence files kept in `build/logs/` (untracked, local):
`m4j-fix.log`, `m4j-fix.out`, `m4j-trace.log`, `m4j-trace.out`,
`settings-twice.log` / `settings_twice.py` (a two-launch Settings scratch
repro that passed), `compositor.rs.pretrace`.

### Frequency

Intermittent, not yet quantified. On 2026-12-31 the untraced M4J run stalled
once (`m4j-fix.log`); the traced run completed all 26 open animations (trace
masks it); the two-launch Settings scratch repro passed; earlier M4J runs on
2026-12-23/24 passed 10/10 and 194/0 before the M4V layout conversion. Run the
untraced gate repeatedly to estimate the rate.

## 2. M4J gate pixel-model asserts fail independently of the stall

The current M4J gate on `main` fails model assertions even when the animation
does not stall (`build/logs/m4j-trace.out`: **149 passed, 45 failed**):

- 30 acrylic context-menu border/fill pixel checks (dark, light,
  high-contrast; focused/unfocused; Files, Editor, Terminal) expect flat token
  colours, but the M4V renderer draws a per-pixel noisy acrylic fill with a
  stroke blend; the expectations need the noise/alpha model from
  `user/src/ui/surface.rs`.
- 12 rounded-corner screenshots of the dragged Files window: the model does
  not account for the Editor title glyph under the top-left corner or the
  focused/inactive dim and shadow alpha at the other corners.
- 2 "menus share border and fill tokens" checks compare raw noisy pixels across
  apps instead of the modelled tokens.
- 1 wallpaper pixel model mismatch at (640,700) dark, and `light: idle copies
  0 pixels after the theme switch`.
- `log has no 'reason=queue-full' failure`: one
  `m4a channel send refused pid=2 peer=3 reason=queue-full ret=-4`
  (compositor to shell) appears in the M4J log.

These are gate-expectation issues (and one snapshot queue refusal), separate
from the compositor animation stall above. The unused `focused_window` helper
kept on `debug/anim-stall` was started for the focus-dependent corner and dim
model; wire it in with the acrylic model when the M4J expectations are fixed.
