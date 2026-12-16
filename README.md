# Forgeframe OS

**Familiar on the surface. Built differently underneath.**

Forgeframe is an independent desktop operating system. It boots its own kernel
and will run its own user processes, services, and desktop shell. It is not a
Linux distribution, not a Windows shell replacement, and not a mock-up.

## Milestones 0 and 1A (complete)

This tree builds a UEFI-bootable disk image that contains Limine and a
freestanding x86_64 kernel written in this repository. On boot, the kernel:

- takes control from the firmware and initialises COM1 as its own serial driver
  (with a loopback self-test),
- confirms that the bootloader honoured the requested Limine protocol base
  revision,
- installs its own GDT, TSS, and IDT, with a dedicated 16 KiB IST stack for the
  double fault, and verifies the tables by reading them back,
- reports the bootloader memory map: 34 entries and 202 MiB usable in the
  recorded 1A run (the entry count moves with the image size), labelled as
  bootloader data because no allocator exists yet,
- draws an original Forgeframe boot screen into the bootloader framebuffer,
  honouring the reported pitch and channel masks,
- prints `FORGEFRAME: BOOT COMPLETE` and halts.

A real page fault, general protection fault, or double fault now prints the
vector, error code, faulting RIP, handler stack, and (for #PF) CR2 to COM1, then
stops the CPU. A headless test boots each fault in its own image and asserts
those values. There is no recovery: a fault is a diagnostic stop.

A headless smoke test boots the image through OVMF, captures the serial log,
enforces a timeout, and requires the kernel markers plus a deliberate kernel
exit. Its negative control is part of the test run: the same boot with one
impossible marker must fail.

Status and evidence: [`docs/milestone-0.md`](docs/milestone-0.md) and
[`docs/milestone-1a.md`](docs/milestone-1a.md).

## Prerequisites

The scripts are written for a Windows 10/11 x86_64 host with Git Bash.

- Git Bash (provides `bash`, `curl`, `unzip`, `sha256sum`).
- Python 3.10 or newer (`python` on `PATH`). No Python packages are needed.
- 7-Zip (`C:\Program Files\7-Zip\7z.exe`, or set `SEVENZIP`). Used only to
  unpack the QEMU installer and the OVMF archive.
- rustup. `kernel/rust-toolchain.toml` pins Rust 1.100.0 with the
  `x86_64-unknown-none` target, so the first build downloads it if needed.
- About 1.5 GB of free disk for `tools/`, and a network connection for the first
  `fetch-deps.sh` run.

No administrator rights are needed. Nothing is installed system-wide: the pinned
QEMU build is extracted into `tools/qemu/`, Limine and OVMF into `tools/`. All of
`tools/`, `build/`, and `kernel/target/` are gitignored.

## Commands

```bash
# 1. Fetch the pinned tools (Limine 12.11.3, OVMF edk2-stable202611-r1, QEMU 10.2.0)
scripts/fetch-deps.sh

# 2. Build the kernel and the bootable image -> build/forgeframe.img
scripts/build.sh

# 3. Boot it in QEMU (a window; serial also goes to the terminal)
scripts/run.sh

# 3b. Same, without a window
scripts/run.sh --headless

# 4. Acceptance test: M0 smoke test and negative control, then one real #PF,
#    #GP, #DF, and #UD image with per-vector assertions
scripts/test.sh

# 4b. Build and boot a single exception test image (pf, gp, df, or rsp)
scripts/build.sh --exception pf
python scripts/exception_test.py --kind pf --image build/forgeframe-test-pf.img \
    --log build/logs/exception-pf.log

# 5. Capture the boot screen as PNG (QEMU screendump, no display needed)
python scripts/screenshot.py --image build/forgeframe.img --png build/boot-screen.png
```

`scripts/build.sh` prints the image size and the three files it contains.
`scripts/test.sh` writes `build/logs/smoke.log`, `build/logs/negative-control.log`,
and builds `build/forgeframe-test.img` (same sources, kernel compiled with the
test-only `qemu-test-exit` feature).

Optional local speed-up: `ACCEL=whpx scripts/run.sh` (or
`python scripts/smoke_test.py --accel whpx ...`). The recorded results use the
portable TCG baseline.

## What the test enforces

A pass requires all of:

1. every expected marker present in the serial log,
2. no `FORGEFRAME: PANIC` and no `FORGEFRAME: FATAL` line,
3. QEMU exiting by itself with status 33, which only happens because the kernel
   wrote to the test-only `isa-debug-exit` port,
4. all of the above within the timeout. A VM still running at the timeout fails.

Then `scripts/test.sh` runs the same image again with one extra marker that can
never appear and requires the harness to fail, while checking that the same log
shows a real boot to `BOOT COMPLETE`. That is the negative control for the
marker check itself.

Finally it builds one image per exception test. Each image boots normally, then
faults on purpose. `scripts/exception_test.py` asserts the vector, the error
code, the faulting RIP, the handler stack region, and, for #PF, that CR2 equals
the address the kernel verified unmapped. The `rsp` image faults with a known,
deliberately unaligned RSP and requires the handler's value to equal the one the
fault site recorded immediately before the fault. A fault with the wrong vector
or an unexpected exit status fails the run.

## Boot flow

1. OVMF reads the MBR, finds the EFI System Partition (type `0xEF`), and loads
   `\EFI\BOOT\BOOTX64.EFI` (Limine) through the UEFI loader.
2. Limine reads `\EFI\BOOT\limine.conf`, loads `\FORGE\KERNEL.ELF`, fills in the
   requested protocol structures, exits boot services, and jumps to `_start`.
3. `_start` enables SSE, aligns the stack, and calls `kernel_main` (Rust).
4. `kernel_main` installs the GDT, TSS, and IDT, reads them back, verifies the
   double-fault stack, reports on serial, draws the boot screen, prints
   `BOOT COMPLETE`, and halts (or asks QEMU to exit in a test build).

The image is built by `scripts/mkimage.py`: a raw 33 MiB disk with an MBR and a
FAT16 EFI System Partition. It is written directly because `xorriso` and
`mtools` are not available on the host and no ISO is needed.

## Repository layout

```
README.md
kernel/                 freestanding kernel crate (no_std, no alloc)
  Cargo.toml            one binary; four test-only features (test exit, one per
                        exception test); at most one exception test per image
  rust-toolchain.toml   Rust 1.100.0 + x86_64-unknown-none
  linker.ld             higher-half layout, .limine_requests section
  .cargo/config.toml    target flags (static, kernel code model, link script)
  src/main.rs           entry trampoline, boot sequence
  src/limine.rs         Limine protocol structures and accessors
  src/memory.rs         memory map reporting (no allocator)
  src/framebuffer.rs    boot screen, 5x7 glyph data defined here
  src/serial.rs         16550 COM1 driver and kprint!/kprintln!
  src/panic_handler.rs  panic marker and halt
  src/exception_tests.rs  M1A fault-injection tests (test images only)
  src/arch/x86_64/      port I/O, hlt, test exit, GDT/TSS/IDT, fault reports,
                        page-table walk
boot/limine.conf        bootloader configuration
scripts/
  fetch-deps.sh         download and verify pinned tools
  build.sh              cargo build + image build
  test.sh               acceptance test with negative control
  run.sh                launch QEMU (window or --headless)
  smoke_test.py         headless boot harness (markers, timeout, exit status)
  exception_test.py     per-vector assertions on one exception test log
  mkimage.py            MBR + FAT16 + long-filename image writer
  screenshot.py         QEMU screendump to PNG
  qemu.py               the one definition of the test VM (machine, firmware, disk)
  ovmf.py               OVMF code/vars selection and per-run NVRAM reset
docs/
  architecture-decision-0001.md
  limine-boot-protocol.md
  dependencies.md
  process-model.md      plan for user processes and the syscall surface (M2, not built)
  hardware-observability.md  what "better" means for devices and timing (M5, not built)
  milestone-0.md
  milestone-1a.md       exception handling: design, gates, real fault output
  roadmap.md
```

## Limitations

- **No hardware support is claimed.** Everything is verified in QEMU with virtual
  devices only. There is no bare-metal boot, no physical device support, and no
  GPU acceleration. The framebuffer is a linear pixel buffer, not a display
  driver.
- **UEFI only.** No BIOS/legacy boot, no Secure Boot support, no ISO image.
- **No allocator.** Memory figures are the bootloader's map. There is no heap,
  no page allocator, and no kernel page table of its own; the kernel runs on the
  bootloader's page tables and higher-half direct map.
- **No interrupts, no scheduler, no user mode, no filesystem, no persistence,
  no input, no networking.** Hardware interrupts stay disabled (`IF` clear). The
  kernel halts after the boot report. One CPU only.
- **Exceptions are diagnostic only.** #PF, #GP, and #DF report and stop the CPU;
  there is no recovery and no paging of any kind yet. The double-fault stack has
  **no guard page**, and the page tables are still Limine's.
- **The windowed path was started, not seen.** In the Milestone 1A session
  `scripts/run.sh` booted to `BOOT COMPLETE` with no SDL or video error, but no
  window was observed. Do not read this README as evidence that the GUI window
  appears.
- **Windows-hosted scripts.** `fetch-deps.sh` uses the 7-Zip path and the Windows
  QEMU build. The Rust, image, and Python steps are portable, but the fetch and
  launch scripts assume this host layout.
- **Test builds are not hardware builds.** `qemu-test-exit` enables a QEMU-only
  I/O port; never use that image outside the harness.

## Third-party components

Pinned versions, hashes, licences, and the two environment problems that shaped
the setup are in [`docs/dependencies.md`](docs/dependencies.md). Short version:
Limine 12.11.3 (BSD-2-Clause), OVMF `edk2-stable202611-r1`
(BSD-2-Clause-Patent), QEMU 10.2.0 (GPL-2.0), Rust 1.100.0 (MIT OR Apache-2.0).
The kernel links no external crates.

## Roadmap

M1A (exception handling) is done; the rest of M1-M6 is documented in
[`docs/roadmap.md`](docs/roadmap.md) and is **not** implemented. The next slice
(M1B, a physical frame allocator) does not start without approval.
