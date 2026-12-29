# Hardware bring-up plan

This document sets the order of work before Forgeframe's first boot on a real
PC. It is a plan, not a result.

**All real-hardware statements in this document are unverified.** Forgeframe
has never booted on real hardware. Every gate and measurement recorded in this
repository so far is a QEMU (TCG) result with the pinned OVMF and Limine, and
VM results are kept separate from hardware results
([`hardware-observability.md`](hardware-observability.md)). A row becomes
verified on hardware only after a named run on the test PC is recorded with the
exact configuration and raw log.

## Test PC: likely hardware (unverified)

The candidate test machine has not been approved or tested. The parts below are
the likely hardware reported by the coordinator; the firmware, memory size, port
layout and serial access are unknown. **Every cell in this table is
unverified.**

| Part | Likely hardware (unverified) | Relevance to Forgeframe (unverified) |
| --- | --- | --- |
| CPU | AMD Ryzen 7 9800X3D | Modern x86_64 CPU; it may hand over in x2APIC mode (unverified). Forgeframe runs on one core. |
| GPU | AMD Radeon RX 9070 XT | No Forgeframe driver. The boot display depends on a UEFI GOP linear framebuffer from firmware (unverified). |
| Storage | NVMe SSD | Most PCs boot from NVMe. The runtime volume needs a Forgeframe NVMe driver. |
| USB | xHCI controller; keyboard and mouse, possibly behind a hub or wireless receiver | The xHCI driver enumerates root ports only; hubs are unsupported. |
| Firmware | UEFI (vendor, version and Secure Boot state unknown) | Limine must load from the ESP; ACPI `_S5` may live in an SSDT; the memory map may extend above 4 GiB. |
| Memory | Unknown; a modern desktop likely has more than 4 GiB | The frame allocator fails closed when usable memory ends above 4 GiB. |
| Serial | Unknown | Kernel diagnostics need a COM1 port or header, or another capture path (unverified). |

## What Forgeframe has today (QEMU only)

None of this is verified on the test PC. The current verified scope is:

- **Boot:** pinned Limine 12.11.3 UEFI loader on OVMF, q35/pc, from an MBR and
  FAT16 EFI System Partition image (`BOOTX64.EFI`, `limine.conf`,
  `FORGE/KERNEL.ELF`); COM1 serial log; framebuffer boot logo.
- **Memory and CPU:** single core, 4-level paging, W^X, guard pages and the
  in-tree heap; 4 KiB frame allocator over usable memory up to a 4 GiB cap
  (the boot stops with `FATAL` above it); SMEP/SMAP; FXSAVE only.
- **Interrupts and time:** GDT/TSS/IDT, 8259 PIC legacy path, MADT/IOAPIC
  routing, xAPIC MMIO or firmware-handover x2APIC MSR timer calibrated against
  the PIT, tickless one-shot idle with periodic fallback. A firmware handover
  in x2APIC mode runs the LAPIC timer through the x2APIC MSRs.
- **ACPI and power:** RSDP/XSDT/RSDT/MADT/FADT/MCFG and DSDT `_S5` parsed as
  untrusted input (tables loaded by declared length up to 1 MiB below 4 GiB);
  PM1a/PM1b poweroff and FADT reset with labelled QEMU fallbacks; no SSDT scan.
- **Storage:** PCI enumeration (MCFG ECAM and legacy config); modern virtio-blk
  with MSI-X/INTx completion and polling fallback; NVMe driver with MSI-X/INTx
  completion, polling fallback, bounded DMA, timeout recovery and read-only
  GPT parsing; VFS, FAT32 and `spawn` from disk; NVMe mount write rules and
  physical-disk write protection. NVMe is QEMU-verified at 256 and 512 MiB;
  real-PC NVMe is unverified. AHCI has a separate driver; no USB storage.
- **USB input:** xHCI driver with MSI-X/MSI/INTx completion, root ports and
  USB 2.0/USB 3.x hubs (hub descriptor, port power, port status change,
  reset, bounded depth, route strings and TT fields), boot-protocol keyboard
  and mouse, hot-plug and DMA cleanup; the i8042 probe continues USB-only when
  PS/2 is absent. Tested only against QEMU `qemu-xhci` with a USB 2.0 hub;
  USB 3.x hub handling is fixture-tested only.
- **Display:** Limine GOP framebuffer (RGB, 16/24/32 bpp, validated channel
  masks) mapped uncached NX; user-space compositor, toolkit and apps verified at
  1280x800 and 800x600. No GPU driver, modesetting or write-combining mapping.
- **Network:** modern virtio-net only; DHCP, ARP, IPv4/ICMP, UDP and DNS; no
  TCP, sockets API or real NIC driver.
- **Devices:** PCI log lines with state, bound driver and failure reason. The
  full M5D device inventory and benchmark protocol are not implemented.

## Order of work before the first real boot

Rows are in order. Each row names one owner and the check that turns the item
from unverified to verified. Real-hardware steps cannot pass until the
coordinator approves the test PC and someone records the run; until then they
stay unverified. Do not raise timeouts or weaken a gate to make a
real-hardware run pass.

| # | Work item | Blocks first boot? | Today | Missing | Owner | Verification method |
| --- | --- | --- | --- | --- | --- | --- |
| 0 | Test PC approval and access | Yes | Candidate machine named in the roadmap; not approved or tested (unverified) | Written approval, physical access, a way to write a USB image and capture serial output | Coordinator | Written approval recorded; test-PC hardware and firmware inventory captured before any boot; real-hardware details stay unverified until then |
| 1 | Memory above 4 GiB | Yes, if the PC has more than 4 GiB RAM (unverified) | Frame allocator manages usable memory up to 4 GiB and stops with `FATAL` when usable memory ends above `MAX_MANAGED_BYTES` | Bounded metadata for a larger managed window (or a split-window scheme) so a PC with more than 4 GiB RAM boots; keep the bounded-bitmap and fail-closed rules | Agent 1 (kernel/memory) | QEMU boot at 8 GiB plus the existing 256/512 MiB gates: frames allocated above 4 GiB, host recomputes counts from the map, oversize-map negative control still fails closed; test-PC result unverified until run |
| 2 | x2APIC timer path | Yes, if firmware hands over in x2APIC mode (unverified) | xAPIC MMIO timer and firmware-handover x2APIC MSR timer with periodic and one-shot tickless wake, gated in QEMU; xAPIC and PIT fallbacks kept; real-PC x2APIC handover unverified | Run on the test PC with real firmware in x2APIC mode and record the mode line | Agent 1 (kernel/timer) | QEMU `-cpu max,x2apic=on` gate (`--x2apic-timer`) that enters x2APIC before timer init, takes periodic ticks and wakes from one-shot tickless idle at 256 and 512 MiB, plus the existing x2APIC transition, xAPIC and PIT gates; handover on the test PC unverified until run |
| 3 | ACPI `_S5` on real firmware (SSDT) | No for boot; yes for clean shutdown | Header-length table loading up to 1 MiB below 4 GiB; DSDT `_S5` parsed; PM1a/PM1b poweroff and FADT reset with QEMU fallback | Scan the SSDTs listed by the SDT for `_S5` when the DSDT has none, as untrusted input; verify tables larger than 4 KiB; real PM1 and reset registers unverified | Agent 1 (kernel/ACPI) | Fixtures for a larger-than-4-KiB DSDT, valid and malformed SSDT `_S5`, wrong signatures, bad checksums and no leaks; on the test PC run shell shutdown and restart and confirm power off and reset (unverified until run) |
| 4 | NVMe driver | Yes, for a `/disk` volume on NVMe (the likely test PC has no virtio-blk; unverified) | NVMe driver and read-only GPT implemented and QEMU-verified at 256 and 512 MiB; real-PC NVMe is unverified (`docs/nvme.md`) | Run on the test PC with a real controller, namespace, firmware and serial capture; AHCI remains separate work | Agent 1 (kernel/storage) | QEMU q35 with an NVMe device at 256 and 512 MiB: cold/warm/polled boots, 20 GPT + 5 CQE + 5 PRP fixtures, 4096-byte blocks, end of disk, past end, timeout fail-closed and recovery; read-only attribute and mismatched serial mounts leave the image hash unchanged; a Windows-style layout (ESP, MSR, NTFS, recovery) mounts nothing and leaves the image hash unchanged; read-write mount clears and restores the FAT dirty bit; absent-device boot; no leaks. On the test PC (unverified until run): boot with the NVMe disk and record the mount rule, read and write |
| 5 | USB hub support | Yes, if the keyboard or mouse is behind a hub (unverified) | USB 2.0 and USB 3.x hub descriptors, port power, change bits, reset, route strings, TT fields, bounded depth (4) and 8-device table implemented; QEMU gate uses a USB 2.0 hub; USB 3.x hub path is fixture-tested only; real-controller verification unverified | Run on the test PC with the real keyboard and mouse through the real ports and any hubs | Agent 1 (kernel/USB) | QEMU `qemu-xhci` with a 4-port `usb-hub` and keyboard and mouse behind it: hub descriptor, SET_FEATURE(PORT_POWER), port reset and change clearing, route/TT fields, typing, mouse, hot-plug behind the hub, malformed hub fixtures and no leaks; test-PC keyboard and mouse unverified until run |
| 6 | Write-combining framebuffer | No for boot; performance only | Framebuffer mapped uncached (PCD+PWT) NX; `IA32_PAT` not programmed; screenshots verified in QEMU | Program `IA32_PAT` and map the framebuffer write-combining with a verified page walk; validate the real GOP framebuffer format and fail clearly when unsupported; no GPU driver or modesetting | Agent 1 (kernel/display) | QEMU gates check PAT and mapping attributes and all screenshot gates still pass at 256 and 512 MiB; frame-copy timing measured separately in QEMU and on the test PC and recorded with the `hardware-observability.md` method; test-PC result unverified until run |
| 7 | First bare-metal boot | This is the milestone | MBR and FAT16 ESP image with Limine and the kernel, booted only with OVMF in QEMU | Written steps to write the image to a USB stick or copy the ESP to the chosen boot device; UEFI Secure Boot policy; serial capture on the test PC | Agent 1 (kernel/boot) | On the approved test PC (unverified until run): boot from the written image with Secure Boot off, capture the serial log, confirm Limine handoff, frames, ACPI, timer, PCI, NVMe, xHCI and desktop markers, keyboard and mouse input, and clean shutdown |
| 8 | Tickless idle on real hardware | No; verified on the test PC after first boot | One-shot tickless idle with periodic fallback verified under TCG; calibration against the PIT is labelled approximate | Prove one-shot mode, calibration accuracy, sleep and wake timing and idle interrupt count on the real CPU; remove TCG assumptions | Agent 1 (kernel/scheduler) | On the test PC (unverified until run): idle timer interrupt count over a 10 s window against a periodic baseline, sleep and clock-wake accuracy, and the M4F-style checks |
| 9 | Device inventory and real-hardware measurements | No; diagnostics and measurements after first boot | Per-driver PCI and USB log lines; the M5D inventory and benchmark protocol are planned | One record per discovered device (identity, bound driver, state, failure reason, resources); repeatable benchmarks with sample count, median and tail, reported separately from VM results | Agent 1 (kernel/observability) | QEMU gate for the inventory and benchmark harness; on the test PC a recorded inventory covers every PCI and USB device and the first measurements follow `hardware-observability.md` (unverified until run) |
| 10 | After the first boot: TCP and sockets (M5C) | No; not a first-boot dependency | Kernel UDP, DHCP and DNS; no TCP or sockets API | TCP state machine with retransmission and congestion basics; socket syscalls and a small networking API for user programs; a real NIC driver remains separate work | Agent 1 (kernel/network) | QEMU gates at 256 and 512 MiB against a host socket peer with pcap evidence and no leaks; real network hardware stays unverified until a real NIC driver and a test-PC run exist |
