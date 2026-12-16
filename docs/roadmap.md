# Roadmap

M0, M1A, M1B, and M1C are committed. M1D is implemented and verified in the
working tree but **not committed**, awaiting review. Everything from M2 onward
is documented, not built, and does not start without approval.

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

### M1B - Physical frames (done, `795f28f`)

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

### M1C - Kernel page tables (done, `4ff0397`)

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

### M1D - Timer (implemented, uncommitted)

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
- See `docs/milestone-1d.md`.

## M2 - User mode

- Isolated address spaces per process.
- ELF loader for a static user binary.
- A small syscall ABI (`exit`, `write`, `read`, `mmap`-like, `yield`).
- A user process that faults without taking down the kernel.

## M3 - Interactive VM

- Keyboard input.
- RAM-backed filesystem (no new on-disk format).
- A simple user-space shell.
- Virtual block storage (virtio-blk) and persistence.

## M4 - Desktop slice

- User-space compositor, two independent windows, keyboard focus.
- Taskbar, app launcher, clock.
- Basic file manager: open a folder, switch windows, copy a file. rustyfiles
  (MIT) is the design basis; see `docs/app-strategy.md`.
- Prove the workflow end to end, not screen by screen.

## M5 - Hardware bring-up

- A separately approved test machine (candidate: Ryzen 7 9800X3D, Radeon RX
  9070 XT; a future compatibility target, not a dependency).
- Device inventory with identity, bound driver, state, and failure reason.
- Explicit driver targets and repeatable benchmarks with sample counts, medians,
  and tail latencies, reported separately from VM results.

## M6 - App strategy

- A Rust `std` target for Forgeframe, then a `winit` plus `softbuffer` backend
  on the user-space compositor, then a curated suite of ported open-source Rust
  apps.
- Redox OS is the reference for how to sequence this.
- Windows binary compatibility is a separate research track. It is not claimed
  without test evidence.
- Every bundled app's licence is verified at its pinned version. See
  `docs/app-strategy.md`.

## Recommended next task

**Review and commit M1D, then take the LAPIC timer.** M1D works, but it runs with
the local APIC disabled because OVMF masks LINT0 before hand-off. A LAPIC timer
slice re-enables the APIC, calibrates against the PIT, and replaces the legacy
PIC tick with a per-CPU one. That removes the APIC-off compromise and is the
foundation for preemption and timeouts.

Reason: a kernel heap can wait until a real caller needs it. The LAPIC timer is
the next piece later slices depend on, and it closes a limit M1D had to accept.
