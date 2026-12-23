# Roadmap

M0, M1A, M1B, M1C, M1D, M1E, M1F, M1G, the Gate 1 fixes, M2A, M2B, M2C, M3A,
M3B, M3C, M3D and M3E are committed. **M1 is complete.** M2A is `8a53b36`, M2B
(static ELF64 loader) is `8914296`, M2C (preemptive scheduler and multiple live
processes) is `57891c7`, and M3A (read-only RAM filesystem) is `4bed792`.
**M2 is complete** (see `docs/milestone-2c.md`). M3B (ACPI MADT/IOAPIC
interrupt routing, COM1/PS2 console input and a built-in shell with restart
supervisor) is committed as `163e11d`, and the Gate 2 real-logo boot screen is
committed as `df4cd19`. M3C (PCI enumeration and modern virtio-blk,
`975bfa6`) is committed. M3D (VFS and FAT32 on virtio-blk) is implemented,
verified at 256 MiB and 512 MiB and committed as `e09a672` (see
`docs/milestone-3d.md`). M3E (exec from disk) is implemented, verified at
256 MiB and 512 MiB and committed with the M3 completion change (see
`docs/milestone-3e.md`); **M3 is complete.** M4A to M4F are implemented,
verified and committed (see `docs/milestone-4a.md` through
`docs/milestone-4f.md`); **M4 is complete.** M5 is split into M5A to M5D,
with M5A implemented and verified; M6 to M8 are **planned**.

## M0 - First boot (done)

Freestanding kernel, Limine boot protocol, UEFI image, serial report, bootloader
memory map report, boot screen, headless smoke test with a negative control.
See `docs/milestone-0.md`.

## M1 - Kernel foundations

M1 is split so each part can be proven before the next one depends on it.

### M1A - Exception handling (done)

- Kernel-owned GDT, TSS, and IDT, verified by read-back.
- `#PF`/`#GP`/`#DF`/`#UD` reported with vector, error code, faulting `RIP`,
  handler stack, and `CR2` where it is meaningful; double fault on its own IST
  stack.
- 64-bit frames are 56 bytes: the CPU pushes `SS:RSP` unconditionally and aligns
  the push base to 16 bytes, so the interrupted `RSP` is read from its slot and
  checked against `frame + 56 == RSP & !15`. A saved-RSP regression records the
  exact pre-fault RSP at a deliberately unaligned address.
- Negative controls for the marker check, the per-vector assertions, the exit
  status, and the timeout.
- See `docs/milestone-1a.md`. There is no guard page and no recovery path.

### M1B - Physical frames (done, `1d6c7f5`)

- 4 KiB frame allocation from Limine `USABLE` ranges only. Bootloader and ACPI
  reclaimable memory is **not** reclaimed, so the boot stack, Limine's page
  tables and its own data stay out of the free set by classification.
- Two bitmaps (eligible, used), all frames start unavailable, the bitmap's own
  frames are reserved before publication, and the managed window is capped at
  4 GiB with a clear failure above that.
- Frame 0 is never metadata and never allocated. All memory below 1 MiB is an
  explicit `low-memory` reservation for a future AP start trampoline; metadata
  is placed at or above 1 MiB.
- One guard serialises every allocator call. A nested call fails closed
  instead of creating a second reference to the range or its bitmaps.
- The kernel image, GDT/TSS/IDT, IST stack, boot stack, active page tables and
  framebuffer are checked frame by frame before the allocator is published.
- A bounded fixture, a frame-zero fixture, a re-entry probe, a full allocation
  sweep, and a real-map gate at 256 MiB and 512 MiB; the host gate recomputes
  the counts from the raw memory map. `CR3` is not changed.
- See `docs/milestone-1b.md`. M1C starts from this commit.

### M1C - Kernel page tables (done, `388dc74`)

- Kernel-owned page tables built from M1B frames, with `CR3` switched to them.
- Kernel sections mapped by linker symbol: `.text` read+execute, `.rodata`
  read-only NX, `.data`/`.bss` read-write NX.
- The HHDM ranges the kernel uses, the full 512 KiB boot stack, and the
  framebuffer mapped with `NX`; the framebuffer is uncached.
- An unmapped guard page directly below the page-aligned IST stack.
- The kernel image left out of the direct map, so the HHDM is not a writable
  alias of `.text`/`.rodata`.
- Page-table frames claimed as kernel-owned, so `free` rejects them.
- `NX` and `CR0.WP` enabled only after a CPU check and read back.
- Real fault tests for a `.rodata` write, a `.data` execute, the guard page, and
  the direct-map alias;
  the M1B allocator gate still passes on the new tables.
- See `docs/milestone-1c.md`. M1D builds on this commit.

### M1D - Timer (committed as `a7137c8`)

- The 8259 PICs remapped to vectors 32..47, with every line masked except IRQ0
  and the mask read back from both controllers.
- PIT channel 0 in mode 2 at divisor 11931, a configured 100.0069 Hz. The rate
  is configured, not measured, and not a real-time guarantee.
- IRQ0 on vector 32 increments an atomic monotonic counter and sends EOI. The
  handler takes no lock, allocates nothing, and prints nothing.
- Spurious IRQ7 gets no EOI; spurious IRQ15 gets an EOI to the primary only.
- The local APIC is disabled so the 8259 can reach the CPU: OVMF leaves it
  enabled with LINT0 masked, which blocks the legacy path.
- `sti` runs only after the gates, the masks and the PIT are ready, and `IF` is
  read back. A normal boot sleeps in `hlt` instead of spinning.
- A tick gate at 256 and 512 MiB, and a negative control whose IRQ0 mask must
  make it fail by timeout.
- The x2APIC exit path was audited against the SDM: x2APIC to disabled is one
  write that clears EXTD and EN. A dedicated image proves it on an x2APIC-capable
  QEMU CPU model.
- See `docs/milestone-1d.md`.

### M1E - Local APIC timer (committed as `a0596d6`)

- The APIC MMIO page is mapped uncached and NX at the `IA32_APIC_BASE` address,
  and its frame is reserved before the allocator admits anything.
- The APIC stays globally enabled; software enables it through SVR. A global
  disable would reset SVR, TPR and the LVT, and the audit found no reason to
  risk an x2APIC transition.
- Calibration against PIT channel 2 over a 10 ms window, divide-by-16. The
  measured count is used as the periodic reload and labelled approximate under
  TCG.
- Periodic tick on vector 64, EOI to the APIC, no EOI on the spurious vector
  255. The handler still touches only an atomic and the EOI register.
- Every 8259 line is masked and the remap is kept; a stray PIC vector is counted
  and acknowledged, and the gate requires zero.
- `legacy-pic-timer` keeps the M1D path buildable and its gate passing.
- Tick gate at 256 and 512 MiB plus a masked negative control.
- See `docs/milestone-1e.md`.

### M1F - Guarded kernel stack and higher-half APIC mapping (committed as `fe9f2f8`)

- Kernel execution leaves the Limine boot stack for a 64 KiB stack allocated
  from M1B frames, mapped RW NX in the higher half with an unmapped guard page
  directly below it. The trampoline that moves RSP never returns to code that
  still uses the boot stack, and RSP is aligned for the Rust call.
- #DF stays on IST1. NMI gets its own IST2 stack with a separate guard page. No
  IRQ vector uses an IST slot, so nesting cannot overwrite an interrupted frame
  on a shared IST entry.
- A #DF whose CR2 or saved RSP is inside the kernel-stack guard page is labelled
  "kernel stack overflow". The overflow image is delivered as #DF on IST1 after
  the #PF on the guard cannot be pushed on the exhausted stack.
- The xAPIC MMIO page moves from the identity address to `0xffffffffa0000000`,
  with PCD+PWT and NX, checked by a page walk before first use; the physical
  base still comes from `IA32_APIC_BASE`. The lower-half identity mapping is
  proved absent by the walker.
- The Limine boot stack is not reclaimed; the docs record why it cannot be
  reclaimed yet.
- Overflow and deep legal load gates, normal-boot switch log, and all earlier
  gates at 256 and 512 MiB.
- See `docs/milestone-1f.md`.

### M1G - Kernel heap (done, committed)

- An in-tree allocator in `kernel/src/heap.rs`; the Rust `alloc` crate (`Box`,
  `Vec`, `String`) works without external crates.
- Fixed higher-half window `0xffffffffb0000000..0xffffffffb1000000` with an
  unmapped guard page directly below it and a hard 16 MiB cap. Pages are mapped
  on demand from M1B frames, RW NX, and every heap frame is claimed as
  kernel-owned.
- Small allocations use eight power-of-two size classes from 16 bytes to
  2 KiB; larger allocations and alignment 4096 use whole pages. Alignment up to
  4096 is honoured; larger alignments are refused cleanly with no state change,
  and a size above 16 MiB returns null with a clear heap out-of-memory report.
- Allocation and free from interrupt context fail closed with a clear `FATAL`
  line. Allocator state is guarded by a short `cli`/RFLAGS critical section;
  the single-core reason is documented.
- Test builds fill freed memory with `0xA5` and check it on reuse. Out-of-memory
  or the cap returns null and prints a heap-specific out-of-memory line;
  `Box`/`Vec`/`String` then report a clear panic over serial and halt without a
  reset.
- `heap-mapped-bytes` and `heap-in-use-bytes` at `BOOT COMPLETE` in
  `build/logs/resources.txt`.
- Heap functional/exhaustion gates at 256 and 512 MiB, guard proof by the page
  walker, interrupt-context and poison negative controls, and OOM panic gate;
  all earlier gates still pass at 256 and 512 MiB including x2APIC `-cpu max`.
- See `docs/milestone-1g.md`. M1G is committed and M1 is complete.

## M2 - User mode

### M2A - First isolated user process (implemented, verified, committed as `8a53b36`)

- One process at a time on one core, with a per-process page-table root sharing
  the supervisor-only kernel higher half and mapping only lower-half user RX
  code, one RW NX user stack with an unmapped guard below it, and a guarded
  private supervisor kernel stack in PML4 slot 510. W^X is enforced.
- Tiny `no_std` flat user binary at `0x400000`, built in-repo and embedded in
  the kernel (superseded by the M2B static ELF64 loader).
- Ring-3 GDT descriptors in SYSRET order (`0x18` user data, `0x20` user code),
  documented `IA32_STAR`/`LSTAR`/`FMASK`, an entry stub that swaps to the
  process kernel stack before anything else, and a pre-SYSRET check of saved
  RCX (canonical and user-half) that kills the process instead of raising a
  ring-0 `#GP`.
- SMEP enabled; SMAP enabled when supported; all user access goes through
  explicit validated copies with `STAC`/`CLAC`. TSS.rsp0 points at the guarded
  process kernel stack.
- Syscalls `exit(status)` and `write(fd, buf, len)` only (fd 1 serial, fixed
  256-byte kernel buffer, documented `-1`/`-2`/`-3` errors, unknown number
  returns `-1`).
- Ring-3 faults print kind, address, pid, and reason, kill only that process,
  and return to the kernel; ring-0 faults still halt. Teardown frees every
  user page, kernel stack page, and page-table frame.
- Real 256 MiB and 512 MiB gates for hello, four isolation cases, bad pointers,
  non-canonical SYSRET refusal, ring-3 timer ticks, zero frame/heap leaks, and
  two mapping-invariant negative controls. Existing M0/M1 gates still pass.
- See `docs/milestone-2a.md`.

### M2B - Static ELF64 loader (implemented, verified, committed as `8914296`)

- Static, non-PIE ELF64 x86_64 `ET_EXEC` user programs at the fixed lower-half
  address `0x400000`, built in-repo (`hello.elf` and `user.elf`) and embedded in
  the kernel; no external kernel crates.
- Untrusted validation before any frame or page-table allocation: magic, class,
  data encoding, version, machine, `ET_EXEC` type, ELF64 header sizes; program
  header table bounds and checked arithmetic; `PT_LOAD` file range, address
  overflow/user-half exit, `p_filesz <= p_memsz`, alignment, page overlap;
  W^X; `PT_INTERP`/`PT_DYNAMIC`; entry inside an executable `PT_LOAD`; and
  documented limits (32 program headers, 8 `PT_LOAD` segments, 128 mapped
  pages / 512 KiB; raised from 64 pages in M4G, see `docs/process-model.md`).
  Every refusal has a stable reason code.
- Only the loader reads raw file bytes, and only after a per-read bounds check.
  Each `PT_LOAD` page maps as R, R+X or R+W; `p_filesz` bytes are copied and
  the rest of `p_memsz` and any partial page are zero. Every user, page-table,
  user-stack and kernel-stack frame is zeroed before mapping; teardown frees
  frames without zeroing them again.
- Real 256 MiB and 512 MiB gates: 33 malformed ELFs refused with expected codes
  and unchanged frames/heap; all M2A cases loaded from ELF; `.text`/`.rodata`/
  `.data`/`.bss` data, zero-BSS and whole-stack zero checks; `.rodata` write and
  `.data` jump each kill only their process; marker fill/scan zeroing test with
  zero matches; host-side independent ELF parse checks logged segment addresses,
  sizes and permissions; no frame or heap leaks. Flat-binary path and
  `scripts/flat_binary.py` removed. All M0/M1/M2A gates still pass, including
  x2APIC on `-cpu max`.
- See `docs/milestone-2b.md`.

### M2C - Preemptive scheduler and multiple processes (done, committed as `57891c7`)

- Single core, static bounded process table of 8 PCBs with pid, state
  (`Ready`/`Running`/`Blocked`/`Zombie`), parent pid, CR3 root, guarded per-slot
  kernel stack, saved register context, saved FPU/SSE state, per-process syscall
  state and exit status; pid allocation never reuses a live zombie pid; ninth
  creation is refused with no frame or heap leak.
- Preemptive round robin driven by the APIC vector-64 timer with a documented
  two-tick slice (about 20 ms at nominal 100 Hz). CR3, kernel stack and TSS.rsp0
  switch together with IF=0; the M2B ELF loader stays the only creation path.
- FXSAVE/FXRSTOR 512-byte areas (not XSAVE) with documented clean FPU state
  (`FCW=0x037f`, `FTW=0`, `MXCSR=0x1f80`, zero XMM). Kernel target has `fxsr`
  and no `sse`/`sse2`; disassembly shows no SSE data instructions.
- Per-process saved user RSP in `SyscallState` through GS/`swapgs`; interrupts
  are never enabled inside a syscall, and the idle loop enables IF only around
  `hlt`.
- `yield()` and `wait(pid, status_ptr)` with validated copy-out and documented
  errors (`-2` bad pointer, `-3` non-child immediate); exit and ring-3 fault
  become a zombie with status (`CRASH_STATUS_BASE | code` for crashes); frames,
  page tables and kernel stacks are freed only outside interrupt context and
  never on a running stack; orphans are reaped by the kernel. `wait` has both
  blocked-parent and immediate-zombie paths; a spawn while a zombie exists gets
  a distinct pid, and explicit `yield` returns 0, increments the yield count and
  makes progress.
- Idle task runs `hlt` when nothing is ready (`sched::idle_forever` for a normal
  boot, bounded gate observer for the test), and the scheduler loop halts while
  only blocked processes remain; timer ticks still advance while sleeping.
- Real 256 MiB and 512 MiB gates: 95/95 checks over 31 scheduled processes and 12
  waves plus the idle probe: fair slices/ticks for two non-yielding busy
  processes within documented tolerance, fault containment, wait normal/crash/
  immediate/non-child/bad-pointer, spawn during zombie with distinct pid,
  explicit yield, FPU isolation across XMM0..15 and distinct MXCSR over many
  preemptions, 8002 write calls each in two deep-stack writers with canaries
  intact, table-full refusal, orphan reaping, idle hlt ticks, and no frame/heap
  leaks after every wave. All M0/M1/M2A/M2B gates and x2APIC `-cpu max` still
  pass. See `docs/milestone-2c.md`.

### Remaining M2 items after M2C

- No remaining M2 items. M2 is complete.
- `open`, `read` and `close` are implemented by M3A (`4bed792`). The anonymous `map` syscall remains planned for a later memory slice.
- Tickless idle moves to M4, after the M2C scheduler: program the timer only
  for the next deadline so an idle system sleeps without periodic ticks. The
  M2C idle task still halts with periodic ticks advancing.

## M3 - Interactive VM (in progress)

- M3A (first slice, committed `4bed792`): RAM-backed read-only filesystem with
  `open`, `read` and `close`, a host-generated `FFRAMFS1` image validated as
  untrusted input at boot, 21 malformed fixtures refused without fault, a
  per-process 8-entry descriptor table auto-closed on exit and fault,
  independent offsets, and documented errors. No writable disk and no new
  process-creation path. See `docs/milestone-3a.md`.
- M3B (second slice, committed `163e11d`):
  Limine RSDP + ACPI RSDP/XSDT/RSDT/MADT parsing with malformed-table refusal,
  IOAPIC MMIO mapping verified uncached NX, IRQ1/IRQ4 redirection to vectors
  65/66 with overrides and all other entries masked, COM1 receive and PS/2
  scan-code-set-1 keyboard drivers feeding one 32-byte ring, blocking
  `read(fd 0)` via `BlockedConsole`, 104-byte read-only `sysinfo`, `readdir`,
  and a built-in user-space shell with line editing and a kernel restart
  supervisor (limit 3 restarts). The supervisor loop is the first step towards
  the M6 server edition service supervisor. See `docs/milestone-3b.md`.
- M3C (third slice, committed): PCI enumeration with MCFG ECAM/legacy fallback and modern virtio-blk. See `docs/milestone-3c.md`.
- M3D (committed as `e09a672`): VFS and FAT32 on virtio-blk, with `/`, `/ram` and `/disk` mounts, 64 MiB documented scratch disk, fixed timestamps, untrusted-volume validation, syscalls 10..16 and shell file commands. See `docs/milestone-3d.md`.
- M3E (done): exec from disk. Syscall 17 `spawn` loads an ELF64 program from `/disk` through the M2B loader with a read-only argument page, clean refusals, shell `/disk/bin` lookup, readable kill statuses, crash containment, concurrency and no leaks. `.got` stays in the read-only `PT_LOAD` segment and a host check verifies static user ELFs have no dynamic relocations and mapped GOT entries. See `docs/milestone-3e.md`.

## M4 - Desktop slice (M4A-M4F verified; complete)

M3E (exec from disk) is verified, so M4 can start with M4A. Resource targets
for this milestone are in [`charter.md`](charter.md); they are unverified
targets, not claims. The design direction and process model are in
[`design-language.md`](design-language.md) and
[`adr-0003-compositor-and-toolkit.md`](adr-0003-compositor-and-toolkit.md).

### M4A - Framebuffer compositor and window model

- User-space framebuffer compositor and window model.
- One shared buffer per app; no cross-app pixel or input access.
- Window chrome and placement: rounded corners, title-bar layout, move and
  resize constraints, damage-tracked redraw.

### M4B - Input (mouse and keyboard focus)

- Mouse pointer, click-to-focus and keyboard focus.
- Keyboard navigation and focus order, Alt+Tab, snap invocation and the
  Windows-familiar shortcuts (Win+E, Win+D, Win+arrows, Win+X, Win+L).

### M4C - Taskbar, Start menu and Quick Settings

- Centred taskbar with Start, search, pinned and running apps, plus tray and
  clock on the right.
- Start menu with search, pinned grid and recommended area.
- Quick Settings and notification flyouts.

### M4D - Shared toolkit and theme

- One shared Rust UI toolkit and theme for all base apps.
- Light and dark themes, accent colour, 100/125/150/200 percent scaling,
  keyboard navigation and high-contrast mode.
- Own icons, logo, colours, wallpapers, sounds, motion timing and app names
  under [`design-language.md`](design-language.md).

### M4E - Files app on the rustyfiles design

- Basic file manager: open a folder, switch windows, copy a file. rustyfiles
  (MIT) is the design basis; see [`app-strategy.md`](app-strategy.md).

**Acceptance test:** open a folder, switch windows and copy a file. Prove the
workflow end to end, not screen by screen.

### M4F - Tickless idle and display scaling

- Tickless idle: when no process is ready, program the local APIC timer for the
  next deadline only (the earliest sleep, wait timeout or clock minute update)
  instead of a fixed periodic tick, keep the tick count correct across the gap,
  and fall back to periodic mode if one-shot is unavailable.
- Display scaling at 100, 125, 150 and 200 percent per
  [`specs/tokens.md`](specs/tokens.md): toolkit sizes, shell metrics, icon
  sizes and the console font (8x16 or 16x32), chosen from the framebuffer width
  with the boot option `forgeframe.scale=100|125|150|200` as an override.
- Acceptance: an idle desktop shows far fewer timer interrupts than the
  periodic baseline over the same time, sleeps and the clock wake on time, and
  screenshots at each scale show scaled layouts with no clipped controls. See
  [`milestone-4f.md`](milestone-4f.md).

## M5 - Networking, storage and bare metal (M5A-M5D)

- Time zone database with daylight saving and a Settings control.

### M5A - Clock, disk interrupts, FAT32 unlink, pipes and stdio (verified)

- **CMOS RTC wall clock.** Read the RTC at boot with BCD/binary and 12/24-hour
  decoding, update-in-progress handling and two matching reads. Reject
  impossible dates and fall back to the fixed start time with a log line.
  Expose wall time (whole seconds plus fractional ticks), a fixed time-zone
  offset and an RTC-valid flag through the 152-byte `SYS_SYSINFO` (M5A was 144
  bytes; stabilisation adds `serial_dropped`); the offset
  boot option is `forgeframe.tz=UTC|+HH:MM|-HH:MM` (range -12:00 to +14:00),
  default +10:00 (AEST, Queensland; fixed offset, no daylight saving). The
  shell taskbar clock shows real local time.
- **virtio-blk interrupt completion.** Prefer MSI-X, otherwise route the legacy
  PCI INTx line through the IOAPIC, and keep polling as the documented fallback
  (`forgeframe.blk=poll`, boot/contexts that cannot block, or interrupt
  failure/timeout). A process waiting on disk I/O blocks in `BlockedDisk`; the
  scheduler restores its kernel continuation when the completion interrupt or
  bounded timeout arrives, and the CPU records idle halts while I/O is in
  flight.
- **Files copy and gate.** Instrument Files large-copy progress with tick
  timing, prove idle halts and blocked waits during the large copy, and compare
  interrupt throughput against the same flow booted with `forgeframe.blk=poll`
  (interrupt throughput must be no worse than polling). Adaptive chunk sizing
  with a frame-time budget and a persistent on-disk filesystem remain follow-on
  storage work in this slice.
- **FAT32 unlink without a FAT scan (Gate 2).** The runtime volume keeps the
  free-cluster count and next-free hint in memory from the one mount-time FAT
  scan; `unlink` adjusts them arithmetically by the chain length and FSInfo is
  written from memory at flush, `fsync` and clean unmount. Gate evidence logs
  `fat-full-scans=1` and the host FAT32 checker confirms FSInfo equals actual
  free clusters. Deleting 200 small files at 256M measured 407 ticks before
  and 284-296 ticks after.
- **Pipes and stdio redirection (Gate 3).** Syscalls 31 `pipe`, 32
  `spawn_stdio` and 33 `kill`; bounded 4 KiB rings (16 system-wide, 8 pipe ends
  per process), scheduler blocking for full writers and empty readers, EOF on
  last writer close, `-13` broken pipe on last reader close, `spawn_stdio`
  binds caller fds or -1 defaults to child fds 0..2 with reference-counted
  pipe ends released on exit/fault, legacy `spawn` unchanged, and parent-only
  `kill` with `killed-by-parent` reason code 13 (`0x4000_0000_0000_000d`) and
  `-3` for any non-child. Gate runs at 256M and 512M with no frame, heap, fd or
  pipe leaks; ptys, signals, job control and line discipline stay out of scope.
- **Limits/errors:** `SysInfo` is 19 8-byte fields (152 bytes including the
  stabilisation `serial_dropped` field); an RTC timeout,
  unstable read, malformed BCD or impossible date logs `source=fixed` with the
  reason and falls back to 2026-12-17 00:00:00 UTC; an invalid time zone option
  is ignored with `timezone-source=invalid-cmdline-ignored` and the +10:00
  default is used; a
  blocked disk wait has a bounded timeout and then falls back to polling. Disk
  requests carry at most 64 sectors / 32 KiB in eight scatter-gather data
  frames; runtime data caches are 32 KiB read-ahead and 64 KiB write-behind,
  and `SYS_BLOCK` keeps its 1..8-sector gate limit.

### M5B - virtio-net, DHCP, UDP, DNS and network tools (M5B-1 and M5B-2 verified; TCP/sockets next)

- **M5B-1 (verified):** modern virtio-net PCI driver with MSI-X/INTx interrupt
  completion, driver-owned DMA buffers, bounded 8-slot RX queue and a
  scheduler-visible poll path; no_std Ethernet, ARP (bounded 8-entry cache,
  200-tick expiry), IPv4 without fragmentation and ICMP echo echo request/reply
  handling; eleven network counters in `SysInfo` (rx/tx/dropped, bad checksum,
  malformed, ARP events, fragments refused). Gate at 256M and 512M with pcap
  evidence, host socket peer, malformed fixtures, bounded-queue flood during a
  runnable user process, tickless idle, no leaks and an absent-device boot.
- **M5B-2 (verified):** DHCP client (random xid, DISCOVER/OFFER/REQUEST/ACK,
  untrusted option parsing, address/mask/gateway/DNS/lease, T1 renew, T2
  rebind, expiry to unconfigured, 300-tick acquisition timeout and logged
  static QEMU fallback); kernel UDP (checksum validation, closed-port ICMP
  unreachable, 8-port bounded queues with drop counters); DNS resolver over
  UDP (A records, random IDs, 3 attempts, TTL-capped 8-entry cache, untrusted
  parser with backward-only pointers/loop limit, bounded names and CNAME
  chains); `net_info` (38), `icmp_echo` (39) and `dns_resolve` (40) syscalls;
  `SysInfo` extended to 320 bytes with link/config/lease fields for the
  taskbar icon; `/disk/bin` `ping`, `ipconfig`, `ipconfig /all`, `nslookup`
  and `hostname` with shell and Terminal `help` entries. Gates at 256M and
  512M with pcap per run: online slirp, socket-hub peer DHCP/DNS/fixture
  server, and silent fallback; plus normal-shell tool output checks. Out of
  scope: TCP, sockets API, IPv6, TLS, server services, DNS over TCP, DHCP
  relay/static UI.
- **Next slices:** TCP and the sockets API (M5C); TCP, sockets, IPv6 and
  server services remain out of M5B-2.

### M5P - Windows-parity kernel items (verified)

- **FAT32 timestamps and stat.** Live RTC wall time with the configured fixed
  time-zone offset, 2-second DOS resolution and 1980..2107 clamping; created,
  modified and accessed dates on create, write, truncate, rename and mkdir;
  host-made dates preserved; modified time and attributes exposed through
  `readdir_fd` and `SYS_STAT` (34); fallback to the fixed 1980 date with a log
  line when the RTC was invalid at boot.
- **Shutdown and restart.** ACPI FADT and DSDT `\_S5` parsed as untrusted
  input; clean FAT32 flush and unmount, compositor stop and log before
  `SYS_SHUTDOWN` (35, shell role only). Power off uses PM1a/PM1b with
  SLP_TYPa/b from the DSDT and keeps the documented QEMU port as a labelled
  fallback; restart uses the FADT reset register with keyboard-controller and
  PCI reset fallbacks.
- **Process list and kill rules.** Read-only `SYS_PROCESS_LIST` (36) with
  bounded 64-byte records (pid, parent, state, pages, CPU ticks, name); the
  shell role may kill any non-system process (not compositor, shell role or
  supervisor). Layouts and role rules are in
  [`process-model.md`](process-model.md).
- **Event waiting.** `SYS_WAIT_EVENT` (37) waits for a compositor message
  and/or readiness on 1..4 pipe ends with an optional 100 Hz tick timeout,
  returns a ready bitmask and participates in tickless idle.

### M5C - TCP and sockets (planned)

- TCP state machine, retransmission and congestion basics.
- Socket syscalls and a small networking API for user programs.

### M5D - Bare-metal bring-up (planned)

- **USB hub support** is required before the first bare-metal boot. Real
  machines often attach keyboards and mice through hubs, and the current xHCI
  driver enumerates root ports only; hubs are logged as unsupported.
- ACPI tables larger than 4 KiB (DSDT/SSDT) must be mapped by header length
  (bounded) so shutdown uses \_S5 on real hardware.
- A separately approved test machine (candidate: Ryzen 7 9800X3D, Radeon
  RX 9070 XT; a future compatibility target, not a dependency).
- x2APIC timer path required: firmware may hand over in x2APIC mode on modern
  hardware; M1E currently fails closed in that case.
- Map the framebuffer write-combining through PAT instead of uncached, and
  measure frame copy time on real hardware.
- Device inventory with identity, bound driver, state and failure reason,
  explicit driver targets, and repeatable benchmarks with sample counts,
  medians and tail latencies reported separately from VM results.

### Remaining M5 items

- NVMe driver (required: most PCs boot from NVMe), USB hub support, x2APIC
  timer path, write-combining framebuffer, ACPI _S5 on real firmware (SSDT),
  TCP and sockets, tickless idle on real hardware, first bare-metal boot.
- Work order, owners and verification methods for these items are in
  [`hardware-bringup-plan.md`](hardware-bringup-plan.md).

## M6 - Server edition (planned)

- Headless boot profile, with no graphics stack loaded.
- Service supervisor for server apps.
- Remote console over serial or SSH.
- First server apps: SSH server, lightweight web server, DNS resolver,
  container or service runner, and system monitoring. Candidates and licence
  checks are in [`app-strategy.md`](app-strategy.md).
- Targets are in [`charter.md`](charter.md); they are unverified targets, not
  claims.

## M7 - Rust app suite (planned)

- A Rust `std` target for Forgeframe.
- A `winit` plus `softbuffer` backend on the user-space compositor.
- A curated suite of ported open-source Rust apps, including the file manager,
  terminal, editor, browser and others in [`app-strategy.md`](app-strategy.md).
- Redox OS is the reference for how to sequence this.
- Every bundled app's licence is verified at its pinned version before it
  ships.

## M8 - Windows compatibility (planned)

- Run as many Windows programs as possible through a user-space compatibility
  layer; the runtime choice (own Rust PE32+ loader and Win32 layer, unmodified
  Wine on a POSIX layer, or virtualisation fallback) is open in
  [`adr-0002-windows-compatibility.md`](adr-0002-windows-compatibility.md).
- 64-bit console programs first.
- A subset of Win32 GUI programs on the Forgeframe compositor second.
- NTFS read, SMB client and RDP client third.
- The kernel does not implement the NT kernel ABI or Windows drivers. No
  Windows program is claimed without a named test and written pass criteria.
  The compatibility list contains tested programs only.

## Recommended next task

**Start M5C (TCP and sockets).** M5A, M5B-1 and M5B-2 are implemented,
verified and committed; M5 is split into M5A to M5D. M5B-2 completes DHCP,
kernel UDP, DNS, the network syscalls and the `/disk/bin` network tools. M5C
adds TCP and the sockets API, building on the verified network configuration,
packet parsing and bounded-queue infrastructure.

Reason: TCP and sockets need the verified M5B-2 DHCP, UDP and syscall layers.
