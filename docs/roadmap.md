# Roadmap

Document only. Nothing in M1-M6 is implemented in this tree, and M1 does not
start without approval.

## M0 - First boot (done)

Freestanding kernel, Limine boot protocol, UEFI image, serial report, bootloader
memory map report, boot screen, headless smoke test with a negative control.
See `docs/milestone-0.md`.

## M1 - Kernel foundations

- Physical page allocation over the bootloader memory map (usable +
  bootloader-reclaimable once reclaimed).
- Kernel-owned page tables and a virtual memory map (the kernel currently runs
  on Limine's tables and relies on the bootloader's higher-half direct map).
- Exception handling: IDT, `#PF`/`#GP`/`#DF` with registers and `CR2` printed,
  double fault on its own stack.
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

## Recommended first task for M1

**Make faults observable before adding memory management.** Install an IDT with
handlers for `#PF`, `#GP`, and `#DF` (double fault on a dedicated IST stack) that
print the fault address, `RIP`, error code, and `RSP` to serial and halt.

Reason: the frame allocator and the first kernel-owned page tables will be
debugged through faults. Without a handler, every mistake is a silent triple
fault and a VM reset, which turns M1 into guesswork. This also matches the
product goal of diagnosing failures clearly.
