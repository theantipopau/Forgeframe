# Forgeframe OS

**Familiar on the surface. Built differently underneath.**

![ForgeFrame OS banner](imgs/hero_banner_ondark.png)

Forgeframe is an independent desktop operating system. It boots its own kernel
and will run its own user processes, services, and desktop shell. It is not a
Linux distribution, not a Windows shell replacement, and not a mock-up.

## Milestones 0, 1A, 1B (complete) and 1C (implemented)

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
  bootloader data and reported before the frame allocator is built,
- builds a 4 KiB physical frame allocator from `USABLE` ranges only, reserves
  frame 0 and all memory below 1 MiB, places its bitmaps above 1 MiB, and
  checks the kernel image, tables, stacks, page tables and framebuffer frame by
  frame before it is published,
- builds its own page tables from those frames, maps the kernel by section with
  `NX` permissions, maps the direct map without the kernel image, maps the
  512 KiB boot stack and the framebuffer, leaves an unmapped guard page below
  the IST stack, claims its page-table frames as kernel-owned, enables
  `CR0.WP`, and switches `CR3` after every mapping is verified,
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

Status and evidence: [`docs/milestone-0.md`](docs/milestone-0.md),
[`docs/milestone-1a.md`](docs/milestone-1a.md), and
[`docs/milestone-1b.md`](docs/milestone-1b.md).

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
#    #GP, #DF, and #UD image with per-vector assertions, then the M1B frame
#    allocator gate at 256 MiB and 512 MiB
scripts/test.sh

# 4b. Build and boot a single exception test image (pf, gp, df, or rsp)
scripts/build.sh --exception pf
python scripts/exception_test.py --kind pf --image build/forgeframe-test-pf.img \
    --log build/logs/exception-pf.log

# 4c. Frame allocator gate only, at one RAM size
scripts/build.sh --frame
python scripts/frame_test.py --image build/forgeframe-test-frame.img \
    --log build/logs/frames-256M.log --memory 256M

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

Then it builds the M1B frame image and boots it at 256 MiB and 512 MiB.
`scripts/frame_test.py` re-reads the raw memory map from the serial log and
recomputes the eligible frame count itself, intersects it with the kernel's
reserved ranges, and compares every number with the kernel's report. It also
requires 32 aligned unique allocations, an HHDM write that the page-table walk
verified first, reserved frames refused by `free`, invalid frees with no state
change, an exact count recovery, an unchanged `CR3`, and a bounded 64-frame
fixture. An off-by-one count or an available protected frame fails the gate.

## Boot flow

1. OVMF reads the MBR, finds the EFI System Partition (type `0xEF`), and loads
   `\EFI\BOOT\BOOTX64.EFI` (Limine) through the UEFI loader.
2. Limine reads `\EFI\BOOT\limine.conf`, loads `\FORGE\KERNEL.ELF`, fills in the
   requested protocol structures, exits boot services, and jumps to `_start`.
3. `_start` enables SSE, aligns the stack, and calls `kernel_main` (Rust).
4. `kernel_main` installs the GDT, TSS, and IDT, reads them back, verifies the
   double-fault stack, reports the memory map, builds the physical frame
   allocator and proves its exclusions, builds kernel page tables and switches
   `CR3`, draws the boot screen, prints `BOOT COMPLETE`, and halts (or asks QEMU
   to exit in a test build).

The image is built by `scripts/mkimage.py`: a raw 33 MiB disk with an MBR and a
FAT16 EFI System Partition. It is written directly because `xorriso` and
`mtools` are not available on the host and no ISO is needed.

## Repository layout

```
README.md
imgs/                   brand assets (banner, marks, wordmark, app icon)
kernel/                 freestanding kernel crate (no_std, no alloc)
  Cargo.toml            one binary; test-only features (test exit, one per M1A
                        or M1C fault test, one for the M1B gate); at most one
                        test per image
  rust-toolchain.toml   Rust 1.100.0 + x86_64-unknown-none
  linker.ld             higher-half layout, .limine_requests section
  .cargo/config.toml    target flags (static, kernel code model, link script)
  src/main.rs           entry trampoline, boot sequence
  src/limine.rs         Limine protocol structures and accessors
  src/memory.rs         memory map reporting and the frame allocator module
  src/memory/frames.rs  4 KiB physical frame allocator (M1B)
  src/framebuffer.rs    boot screen, 5x7 glyph data defined here
  src/serial.rs         16550 COM1 driver and kprint!/kprintln!
  src/panic_handler.rs  panic marker and halt
  src/exception_tests.rs  M1A fault-injection tests (test images only)
  src/frame_tests.rs    M1B fixture and real-map gate (test image only)
  src/m1c_tests.rs      M1C permission and IST guard tests (test images only)
  src/arch/x86_64/      port I/O, hlt, test exit, GDT/TSS/IDT, fault reports,
                        page-table walk, builder and CR3 switch
boot/limine.conf        bootloader configuration
scripts/
  fetch-deps.sh         download and verify pinned tools
  build.sh              cargo build + image build
  test.sh               acceptance test with negative control
  run.sh                launch QEMU (window or --headless)
  smoke_test.py         headless boot harness (markers, timeout, exit status)
  exception_test.py     per-vector assertions on one exception test log
  frame_test.py         allocator gate: recomputes counts from the raw map
  mkimage.py            MBR + FAT16 + long-filename image writer
  screenshot.py         QEMU screendump to PNG
  qemu.py               the one definition of the test VM (machine, firmware, disk)
  ovmf.py               OVMF code/vars selection and per-run NVRAM reset
docs/
  architecture-decision-0001.md
  limine-boot-protocol.md
  dependencies.md
  app-strategy.md       Rust std target, winit/softbuffer, curated app suite (plan)
  appsuite_plan.md      longer app-suite and licensing draft (plan)
  process-model.md      plan for user processes and the syscall surface (M2, not built)
  hardware-observability.md  what "better" means for devices and timing (M5, not built)
  milestone-0.md
  milestone-1a.md       exception handling: design, gates, real fault output
  milestone-1b.md       physical frame allocator: design, gates, frame counts
  milestone-1c.md       kernel page tables: mappings, CR3 switch, fault gates
  roadmap.md
```

## Limitations

- **No hardware support is claimed.** Everything is verified in QEMU with virtual
  devices only. There is no bare-metal boot, no physical device support, and no
  GPU acceleration. The framebuffer is a linear pixel buffer, not a display
  driver.
- **UEFI only.** No BIOS/legacy boot, no Secure Boot support, no ISO image.
- **Physical frames and page tables.** M1B allocates 4 KiB frames from Limine
  `USABLE` ranges. Frame 0 and the first 1 MiB are reserved for a future AP
  start trampoline, not for general allocation. M1C owns the page tables and
  direct-map layout, but there is still no heap and no reclaim of bootloader or
  ACPI memory; the HHDM offset and the memory map are still Limine's.
- **No interrupts, no scheduler, no user mode, no filesystem, no persistence,
  no input, no networking.** Hardware interrupts stay disabled (`IF` clear). The
  kernel halts after the boot report. One CPU only.
- **Exceptions are diagnostic only.** #PF, #GP, and #DF report and stop the CPU;
  there is no recovery. The double-fault stack now has an unmapped guard page
  below its own page-aligned region, and the kernel runs on its own page tables
  (M1C, uncommitted).
- **The windowed path was started, not seen.** In the Milestone 1A session
  `scripts/run.sh` booted to `BOOT COMPLETE` with no SDL or video error, but no
  window was observed. Do not read this README as evidence that the GUI window
  appears.
- **Windows-hosted scripts.** `fetch-deps.sh` uses the 7-Zip path and the Windows
  QEMU build. The Rust, image, and Python steps are portable, but the fetch and
  launch scripts assume this host layout.
- **Test builds are not hardware builds.** `qemu-test-exit` enables a QEMU-only
  I/O port; never use that image outside the harness.

## Brand assets

The brand set is in [`imgs/`](imgs). The lockup pairs the colour mark with a
white wordmark; the standalone white mark is white; the large wordmark is white
with a blue `OS`. Use the white artwork on a dark background. The colour mark
works on light and dark backgrounds.

The text name is `Forgeframe` everywhere in this project. The artwork spells it
`ForgeFrame`. That is a known difference in the art, not a rename: prose, code,
and file names keep `Forgeframe`.

Three transparent files are cropped at the canvas edge and are working art, not
ready-to-place assets: `mark_colour_transparent.png` (right and bottom),
`mark_white_transparent.png` (left), and `wordmark_large_transparent.png`
(right). Use [`img_suite.png`](imgs/img_suite.png) or
[`lockup_horizontal_transparent.png`](imgs/lockup_horizontal_transparent.png)
when the full shape matters.

| File | Size | Use |
| --- | --- | --- |
| `hero_banner_ondark.png` | 1672x501 | README, slides, dark backgrounds |
| `img_suite.png` | 1672x941 | One-page reference sheet: icon, marks, lockup |
| `lockup_horizontal_transparent.png` | 497x112 | Mark plus wordmark, dark backgrounds |
| `mark_colour_transparent.png` | 203x218 | Colour mark; right and bottom edge cropped |
| `mark_white_transparent.png` | 184x214 | White mark; left edge cropped |
| `mark_large_ondark.png` | 299x315 | Mark on its dark tile |
| `wordmark_large_transparent.png` | 1032x145 | White wordmark with blue `OS`; right edge cropped |
| `app_icon_512.png` | 512x512 | Application icon, transparent corners |
| `forgeframe.ico` | 16-256 | Windows icon bundle |

No build step reads these files. They are project artwork, not runtime data.

## Third-party components

Pinned versions, hashes, licences, and the two environment problems that shaped
the setup are in [`docs/dependencies.md`](docs/dependencies.md). Short version:
Limine 12.11.3 (BSD-2-Clause), OVMF `edk2-stable202611-r1`
(BSD-2-Clause-Patent), QEMU 10.2.0 (GPL-2.0), Rust 1.100.0 (MIT OR Apache-2.0).
The kernel links no external crates.

## Roadmap

M1A (exception handling) is committed as `eec3719`. M1B (4 KiB physical frames)
is committed as `795f28f`. M1C (kernel page tables) is implemented and verified
in the working tree but **not committed**, awaiting review. The app strategy is
in [`docs/app-strategy.md`](docs/app-strategy.md); the rest of M1-M6 is in
[`docs/roadmap.md`](docs/roadmap.md), and M1D (a timer) is the next slice.
