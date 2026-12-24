# Milestone 4A - user-space compositor and window model

Status: **implemented and verified** (uncommitted working tree at the time of
the M4A handoff). Follows
[`adr-0003-compositor-and-toolkit.md`](adr-0003-compositor-and-toolkit.md) and
[`design-language.md`](design-language.md).

## Scope

M4A adds the first desktop slice:

- a ring-3 `no_std` compositor (`user/src/compositor.rs`),
- a bounded window model: create, destroy, move, resize, raise, show/hide,
  with z-order and damage-tracked redraw,
- client-owned shared-memory buffers passed to the compositor as handles,
- two demo clients (`user/src/demo.rs`) drawing distinct animated patterns,
- kernel mechanisms for shared memory, handles, bounded channels and the
  compositor framebuffer grant.

Out of scope for M4A: mouse and keyboard focus (M4B), taskbar and Start menu
(M4C), text and the shared toolkit (M4D), GPU drivers, transparency and blur.

## Kernel mechanisms

All state is static and bounded; no syscall allocates from the kernel heap and
no interrupt handler touches M4A state. User pointers are validated through
the existing copy helpers.

M4A originally used 8 handles/mappings, 128 pages (512 KiB) per object and
512 pages (2 MiB) system-wide. M4B raised the page limits and mapping slots;
M4C raised the handle, mapping and object counts. The current values are:

| Limit | Value |
| --- | --- |
| Handles per process | 20 |
| Shared-memory objects system-wide | 24 |
| Pages per shared-memory object | 2025 (8,294,400 bytes = 1920x1080 32-bit buffer) |
| Shared-memory pages per process | 4096 (16 MiB), counting each referenced object once |
| Shared-memory pages system-wide | `min(free_frames_at_boot / 8, 16384)`, cap 64 MiB |
| Shared-memory mappings per process | 20 |
| Channels | 8 |
| Messages per channel direction | 8 |
| Message size | 64 bytes |
| Shared-memory mapping window | `0x40000000`, twenty 8,294,400-byte slots |
| Framebuffer mapping window | `0x50000000`, up to 4096 pages |

- **Shared memory**: `shm_create`, `shm_map(handle, flags)`, `shm_unmap`,
  `shm_size`, `handle_close`. Sizes must be non-zero multiples of 4096.
  Mappings are NX and user; `flags=0` maps read/write and
  `flags=1` (`SHM_MAP_FLAG_READ_ONLY`) maps read-only pages (R, NX, user). A
  write to a read-only mapping faults with `user-write-denied` and kills only
  the process that wrote. The writable+executable combination is refused.
  Objects are freed when the last handle and the last mapping are gone.
  M4V adds `shm_seal_ro(handle)` at syscall 47: it returns `-3` while any
  writable mapping is live, then permanently refuses writable `shm_map` calls
  with `-3` for the owner and for a receiver; read-only maps, handle passing
  and `shm_unmap` still work.
- **Handles**: a per-process table of 20 entries. A handle is meaningful only
  in its owning process. Handles are translated only when a message carries
  `MSG_FLAG_PASS_HANDLE` through the compositor channel; a forged or closed
  handle returns `-1`.
- **Framebuffer grant**: only the first process spawned with the compositor
  role may call `fb_map`; any other process gets `-3`. The mapping uses
  PCD+PWT (uncached; IA32_PAT is not reprogrammed) and NX. When the compositor
  maps it, the kernel stops drawing the text console to the screen and keeps
  serial output. When the compositor dies, the kernel unmaps its pages, takes
  the screen back, redraws the console and logs
  `FORGEFRAME: m4a compositor ended pid=... reason=... action=restore-kernel-console`.
- **Channels**: one bounded channel per client to the compositor, with an
  8-message queue in each direction. A client's `channel_recv` blocks in
  `ProcessState::BlockedChannel`; the scheduler loop completes it when a
  message arrives or the compositor dies. The compositor's receive blocks the
  same way until a client message or a synthetic `MSG_PEER_GONE` arrives. A
  full queue returns `-4`; a dead peer returns `-5`.
- **Message layout** (little-endian, 64 bytes): `kind u32@0`, `flags u32@4`,
  `sender_pid u64@8`, `arg0..arg4 u64@16..48`, `handle u64@56`.
  Kinds: `WINDOW_CREATE=1`, `DESTROY=2`, `MOVE=3`, `RESIZE=4`, `RAISE=5`,
  `SHOW=6`, `BUFFER_UPDATE=7`, `NOOP=8`, `ACK=0x8001`, `PEER_GONE=0x8002`.

- **Blocking sleep**: syscall 27 `sleep(ticks)` puts the process in
  `ProcessState::BlockedSleep` until the tick deadline. It uses no time slices
  while asleep; the idle task halts the CPU between ticks.

Syscall numbers 18..27 are assigned in the single table in
[`process-model.md`](process-model.md). M4B later raises the shared-memory
object/total limits and the mapping stride (`docs/milestone-4b.md`, syscall 28).

## Compositor and demo clients

- The compositor is started by the supervisor before the shell when the boot
  command line contains `forgeframe.profile=desktop`. `scripts/build.sh
  --desktop` builds `build/forgeframe-desktop.img` with `boot/limine-desktop.conf`.
  The shell and serial console keep working.
- The compositor draws a `#1b2430` desktop, `#ff8a3d` window borders, `#2b3a4d`
  plain title bars, 8-pixel rounded corners and no text. Each window is backed
  by a client-owned shared buffer passed as a handle.
- Damage tracking keeps a list of changed rectangles. Only those pixels are
  recomposed and copied to the framebuffer. An idle desktop copies 0 pixels and
  the compositor blocks in `channel_recv`; the scheduler halts the CPU between
  frames.
- Demo A draws a blue pattern with a yellow marker in a 256x160 window at
  (120,100). Demo B draws a pink pattern with a cyan marker in a 256x160 window
  at (560,300). Both animate eight frames and then block. Continuous cases
  are used by the crash gate, and a crash-after-show case is used by the gate
  to check that a client crash removes only its own window.

## Verification

Commands:

```bash
./scripts/build.sh --m4a-gate
./scripts/build.sh --m4a-crash
./scripts/build.sh --desktop
python scripts/m4a_test.py --mode gate --image build/forgeframe-test-m4a-gate.img --memory 256M --log-prefix build/logs/m4a-gate-256M
python scripts/m4a_test.py --mode gate --image build/forgeframe-test-m4a-gate.img --memory 512M --log-prefix build/logs/m4a-gate-512M
python scripts/m4a_test.py --mode crash --image build/forgeframe-test-m4a-crash.img --memory 256M --log-prefix build/logs/m4a-crash-256M
python scripts/m4a_test.py --mode crash --image build/forgeframe-test-m4a-crash.img --memory 512M --log-prefix build/logs/m4a-crash-512M
python scripts/m4a_test.py --mode desktop --image build/forgeframe-desktop.img --memory 256M --log-prefix build/logs/m4a-desktop-256M
./scripts/test.sh
```

The gate harness captures a real QEMU screendump with QMP and checks known
pixels: desktop background, window borders, title bars, markers and frame-7
content for both windows. It also spawns a client that faults with a ring-3
divide error and checks that only that client's window is removed while the
compositor and the two demo windows remain. The crash harness captures the
restored kernel console and checks its background and text pixels. The desktop
harness also drives `help` over COM1 while the desktop is running.

Recorded figures from the M4A run:

- Initial desktop frame: 1,024,000 pixels copied (1280x800).
- Window create damage: 260x188 = 48,880 pixels per window.
- Each buffer update: 256x160 = 40,960 pixels copied.
- Idle desktop: 0 pixels copied; compositor blocked in `channel_recv`; idle
  halts advanced (20 halts over 20 ticks in the gate).
- Probe window operations: create 68x76 = 5,168 pixels; second create 36x52 =
  1,872; move 7,648; resize, raise, hide, show and destroy 9,200 each; second
  destroy 1,872.
- Client crash: create 48,880 pixels, eight updates of 40,960 pixels each, then
  removal 48,880 pixels; the compositor and the two demo windows remain.
- No leaks: frames and heap returned to baseline after all clients and the
  compositor exited (gate and crash images, 256M and 512M).

Screenshots (generated, not committed):

- `build/logs/m4a-gate-256M.png`, `build/logs/m4a-gate-512M.png`
- `build/logs/m4a-crash-256M.png`, `build/logs/m4a-crash-512M.png`
- `build/logs/m4a-desktop-256M.png`, `build/logs/m4a-desktop-512M.png`
