# Roadmap

Document only. M1A (exception handling) is the only slice built so far;
everything else in M1-M6 is not implemented, and the next slice does not start
without approval.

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

### M1B - Physical frames (next, not started)

- Physical page allocation over the bootloader memory map (usable +
  bootloader-reclaimable once reclaimed), with the kernel image, tables, IST
  stack, and framebuffer reserved.
- An in-kernel self-test and a QEMU test that check the counts against the
  bootloader map. `CR3` is not changed in this slice.

### M1C - Kernel page tables

- Kernel-owned page tables and a virtual memory map (the kernel currently runs
  on Limine's tables and relies on the bootloader's higher-half direct map).
- A guard page for the IST stack, which needs this slice.

### M1D - Time

- Timer interrupts (PIT or LAPIC timer) with a monotonic tick.
- Deterministic tests: in-kernel assertions and a QEMU-driven test mode that
  prints machine-readable results.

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
- Basic file manager: open a folder, switch windows, copy a file.
- Prove the workflow end to end, not screen by screen.

## M5 - Hardware bring-up

- A separately approved test machine (candidate: Ryzen 7 9800X3D, Radeon RX
  9070 XT; a future compatibility target, not a dependency).
- Device inventory with identity, bound driver, state, and failure reason.
- Explicit driver targets and repeatable benchmarks with sample counts, medians,
  and tail latencies, reported separately from VM results.

## M6 - App strategy

- Native SDK first.
- Separately evaluate compatibility layers or virtualisation for selected
  Windows applications. No Win32 ABI or driver compatibility is promised.

## Recommended next task

**M1B: a physical frame allocator, with no change to `CR3`.** Take the usable
ranges from the bootloader map, reserve the kernel image, the GDT/TSS/IDT, the
IST stack, the framebuffer, and bootloader memory until it is reclaimed, and
allocate from a bitmap with an in-kernel self-test plus a QEMU test that checks
the counts. Keep Limine's page tables for this slice; replacing them is M1C and
is where the IST guard page becomes possible.

Reason: exception handling (M1A) now makes allocator bugs visible instead of
silent, so the allocator can be built and proven on its own before the kernel
owns the page tables.
