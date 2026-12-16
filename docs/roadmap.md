# Roadmap

M0, M1A, M1B, M1C, M1D, M1E, M1F, M1G, and the Gate 1 fixes are committed. M1
is complete. Everything from M2 onward is documented, not built, and does not
start without approval.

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

### M1D - Timer (committed as `5b50380`)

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

### M1E - Local APIC timer (committed as `1c8c37c`)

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

### M1F - Guarded kernel stack and higher-half APIC mapping (committed as `5157253`)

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

- Isolated address spaces per process.
- ELF loader for a static user binary.
- A small syscall ABI (`exit`, `write`, `read`, `mmap`-like, `yield`).
- A user process that faults without taking down the kernel.
- A scheduler that picks the next runnable process and switches its address
  space and kernel stack.
- Tickless idle: program the timer only for the next deadline, so an idle
  system sleeps.

## M3 - Interactive VM

- Keyboard input.
- RAM-backed filesystem (no new on-disk format).
- A simple user-space shell.
- Virtual block storage (virtio-blk) and persistence.

## M4 - Desktop slice

- Resource targets for this milestone are in [`charter.md`](charter.md); they
  are unverified targets, not claims.
- One shared UI toolkit and theme for all apps.
- User-space compositor, two independent windows, keyboard focus.
- Taskbar, app launcher, clock.
- Basic file manager: open a folder, switch windows, copy a file. rustyfiles
  (MIT) is the design basis; see `docs/app-strategy.md`.
- Prove the workflow end to end, not screen by screen.

## M5 - Hardware bring-up

- A separately approved test machine (candidate: Ryzen 7 9800X3D, Radeon RX
  9070 XT; a future compatibility target, not a dependency).
- Device inventory with identity, bound driver, state, and failure reason.
- x2APIC timer path required; firmware may hand over in x2APIC mode on modern
  hardware. M1E currently fails closed in that case.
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

**First M2 slice: isolated per-process page tables and a minimal ring-3
process.** Give one user process its own lower-half address space with the
kernel higher half shared, a guarded per-process kernel stack selected on
entry, and the `exit`/`write` syscalls. Then prove each user fault (unmapped
write, jump to a kernel address, divide by zero, stack guard overflow) kills
only that process and prints a reason while the kernel keeps running.

Reason: every other M2 item (scheduler, ELF loader, shell, compositor) depends
on separate address spaces and a safe ring-3 entry and exit boundary. Proving
fault containment first gives the scheduler a safe thing to switch between.
The x2APIC timer path remains a prerequisite for M5 hardware bring-up; it is
still a separate task after M2 has its first slice.
