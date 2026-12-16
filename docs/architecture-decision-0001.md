# ADR-0001: a freestanding Rust kernel on Limine, x86_64 UEFI, tested in QEMU

- Status: accepted
- Date: 2026-12-14
- Milestone: M0 (first boot)

## Context

Forgeframe must boot its own kernel and, later, its own user processes and
desktop shell. The first milestone must prove that a kernel written in this
repository takes control from firmware on a real boot path, without inventing
hardware support that does not exist yet. The development machine is a Windows
host with no boot media work allowed, so the boot path must be reproducible in
emulation.

Constraints that shaped the decision:

- No access to physical disks, host boot configuration, or boot media.
- No system-wide installs without approval.
- Small, reviewable increments; the milestone is first boot, not a desktop.
- Every claim must be reproducible from a clean checkout with pinned versions.

## Decision

1. **Target x86_64 with UEFI first.** The eventual bare-metal target is a
   desktop x86_64 machine. UEFI gives a simple, documented handoff and avoids
   building a BIOS chainloader for M0.
2. **Limine 12.11.3 as the initial bootloader**, pinned. Limine loads a
   relocatable ELF, builds the higher-half direct map, provides a memory map, an
   optional framebuffer, and a stack. The kernel keeps its own architecture,
   memory, and device boundaries.
3. **The kernel is Rust, freestanding (`no_std`, no `alloc`), on stable 1.100.0**
   with the `x86_64-unknown-none` target. No nightly features and no `build-std`
   are required, which keeps the build reproducible.
4. **Architecture-specific assembly stays in three small places**: the entry
   trampoline (SSE enable, stack alignment, call into Rust), port I/O, and
   `hlt`/test-exit. Everything else is Rust.
5. **Modular monolithic kernel.** Modules in M0: `arch::x86_64`, `serial`,
   `limine`, `memory`, `framebuffer`, panic handler. Each has one job and a
   narrow interface. Memory, interrupts, and device discovery get their own
   modules as they arrive (M1 onward); nothing is stubbed in advance.
6. **QEMU 10.2.0 with OVMF (edk2-stable202611) as the verification target**, TCG
   software emulation as the portable baseline. Serial output is the test
   channel; framebuffer output is checked by screenshot, not by a log line.
7. **The image is a raw disk with an MBR and one FAT16 EFI System Partition**
   built by `scripts/mkimage.py`, because neither `xorriso` nor `mtools` is
   available on the host. UEFI firmware boots `\EFI\BOOT\BOOTX64.EFI` from it.

## The main trade-off

**Simple bring-up now, clear subsystem boundaries so isolation remains a free
choice later.**

A microkernel with a user-space device manager would be the more "different
underneath" design, but at M0 it would force an IPC design, an address-space
design, and a scheduler before anything can prove that the kernel runs at all.
A modular monolithic kernel lets the first boot be one binary with a serial
driver, and still leaves every future isolation decision open, because the shell
and compositor will be user-space processes talking to kernel services over a
small syscall surface (M2-M4). The cost of this choice is that kernel bugs can
take down the whole machine for now, and that a later move of a subsystem into
user space will need a real interface where a function call exists today. The
module boundaries are the preparation for that move, not a substitute for it.

## Consequences

- The kernel depends on the Limine boot protocol (base revision 6). The protocol
  contract is written down in `docs/limine-boot-protocol.md`.
- No physical page allocator exists at M0. Every memory figure the kernel prints
  is bootloader data, labelled as such.
- The image boots under UEFI only. BIOS/legacy boot is out of scope for M0.
- `limine.conf` lives next to `BOOTX64.EFI` (`/EFI/BOOT/limine.conf`), which is
  Limine's recommended location for UEFI and removes ambiguity about which
  partition `boot():` refers to.
- The test image is the normal image plus one Cargo feature that enables the
  QEMU `isa-debug-exit` port. Evidence from the test image therefore transfers
  to the normal image, and the kernel cannot accidentally exit a real machine
  through a test-only port.

## Alternatives considered

| Alternative | Why not now |
| --- | --- |
| Custom UEFI application instead of a kernel | It would be a firmware application, not an OS, and would not prove kernel handoff. |
| Multiboot2 + GRUB (BIOS) | Targets legacy BIOS, adds a stage-2 loader, and loses the UEFI path the eventual hardware uses. |
| Custom bootloader | Months of work with no bearing on kernel architecture; Limine is a documented, replaceable dependency. |
| Microkernel with user space from day one | Forces IPC, scheduler, and address-space design before the kernel is proven. Kept open as a later choice. |
| C kernel | Rust's type system and explicit `unsafe` are the point of this project's safety story. |
| Building QEMU/xorriso from source | Slow, and the apps are not needed; a prebuilt emulator with pinned hashes is enough. |
