![Forgeframe hero banner](imgs/hero_banner_ondark.png)

# Forgeframe

**Familiar on the surface. Built differently underneath.**

Forgeframe is a lightweight operating system with a Rust kernel that aims to
feel familiar to Windows users. It aims to run as many Windows programs as
possible through a compatibility layer, work with common Windows file formats
and network services, ship free open-source Rust apps as the default, use few
resources and boot quickly. The same kernel also aims to run as a lightweight,
headless server edition.

**Status:** Early development. Boots in QEMU. Not usable as a daily operating
system or server yet.

Read [`CONTRIBUTING.md`](CONTRIBUTING.md) for build commands, project rules,
tests and how to send changes.

![Forgeframe boot screen](imgs/boot-screen.png)

*Real boot screen captured from QEMU with `scripts/screenshot.py` (1280x800): the real Forgeframe mark and wordmark rendered on the documented `#0c0f14` background, with the existing status block below.*

![Forgeframe shell session](imgs/shell-session.png)

*Real QEMU capture of the built-in shell after `help` and `dir`, mirrored to the framebuffer terminal (`scripts/screenshot.py --send help --send dir`).*

## Milestones

| Milestone | Name | Status | Scope |
| --- | --- | --- | --- |
| M0 | First boot | **Done** | Freestanding kernel, Limine, UEFI image, serial report, boot screen, smoke test with negative control |
| M1 | Kernel foundations | **Done** | Exceptions, frames, page tables, timers, guarded stacks, heap |
| M2 | User mode | **Done** | Ring-3 processes, static ELF64 loader, preemptive scheduler, `yield` and `wait` |
| M3 | Interactive VM | **Done** | M3A read-only RAM filesystem done (`4bed792`); M3B interrupt routing, console input and built-in shell done (`163e11d`); real-logo boot screen done (`df4cd19`); M3C PCI enumeration and modern virtio-blk done (`975bfa6`); M3D VFS and FAT32 on virtio-blk done (`e09a672`); M3E exec from disk done |
| M4 | Desktop slice | **Planned** | Tickless idle and the desktop work split into M4A to M4E below |
| M4A | Compositor and window model | **Planned** | User-space framebuffer compositor, shared app buffers, window chrome and placement |
| M4B | Input | **Planned** | Mouse pointer, click-to-focus, keyboard focus and Windows-familiar shortcuts |
| M4C | Taskbar, Start menu and Quick Settings | **Planned** | Centred taskbar, Start menu, tray, clock and notification flyouts |
| M4D | Shared toolkit and theme | **Planned** | One Rust UI toolkit and theme, light/dark, scaling, keyboard and high-contrast support |
| M4E | Files app | **Planned** | File manager on the rustyfiles design basis; open folders, switch windows and copy files |
| M5 | Networking and storage | **Planned** | virtio-net, TCP/IP, persistent filesystem, hardware bring-up |
| M6 | Server edition | **Planned** | Headless boot profile, service supervisor, remote console, server apps |
| M7 | Rust app suite | **Planned** | Rust `std` target, `winit` + `softbuffer`, curated apps |
| M8 | Windows compatibility | **Planned** | User-space compatibility layer for as many Windows programs as possible; runtime decision open; NTFS read, SMB and RDP clients |

M2 is complete: M2A (`8a53b36`), M2B (`8914296`) and M2C (`57891c7`). M3A
(`4bed792`) and M3B (`163e11d`) are committed, and the real-logo boot screen is
committed as its own change (`df4cd19`). M3C (PCI enumeration and modern
virtio-blk) is committed as `975bfa6`. M3D (VFS and FAT32 on virtio-blk) is
committed as `e09a672` after verification at 256 and 512 MiB. M3E (exec from
disk) is implemented, verified at 256 and 512 MiB and committed; **M3 is
complete**, and M4A is next.
See [`docs/milestone-3b.md`](docs/milestone-3b.md),
[`docs/milestone-3c.md`](docs/milestone-3c.md),
[`docs/milestone-3d.md`](docs/milestone-3d.md),
[`docs/milestone-3e.md`](docs/milestone-3e.md),
[`docs/boot-screen.md`](docs/boot-screen.md) and [`docs/roadmap.md`](docs/roadmap.md)
for the full plan.

## Three goals

### 1. Feels familiar to Windows users and runs as many Windows programs as possible

**Status: Planned.** Forgeframe aims to offer a familiar desktop and run as many
Windows programs as possible through a compatibility layer, along with common
Windows file formats and network services. Every claimed program needs a named
test and a place on the public list; no program is claimed without a passing
test. The runtime is open for maintainer decision: an own Rust PE32+ loader and
Win32 layer, unmodified Wine as a separate user-space component on a POSIX
layer, or a virtualisation fallback. All options stay in user space; the kernel
does not implement the NT kernel ABI or Windows drivers. See
[`docs/adr-0002-windows-compatibility.md`](docs/adr-0002-windows-compatibility.md).

**Forgeframe does not run Windows programs today.** The compatibility list is
empty until named tests pass.

### 2. Free, open-source Rust app suite

**Status: Planned.** Forgeframe aims to ship a curated suite of free,
open-source Rust apps as the default in place of the usual Windows
applications. Choose the lightest app that meets the need; native Rust apps are
the default, and a Windows app through the compatibility layer is a fallback
only when no good Rust app exists. The plan and licensing rules are in
[`docs/app-strategy.md`](docs/app-strategy.md).

| Role | Planned app or base | Windows app it replaces |
| --- | --- | --- |
| File explorer | rustyfiles design basis, UI rewritten | File Explorer |
| Terminal | Rust terminal emulator | Windows Terminal |
| Text editor | Small Rust editor | Notepad |
| Browser | Rust browser engine or native shell | Edge |
| Image viewer | Rust image viewer | Photos |
| Settings | Native settings app | Settings |

These are candidates, not dependencies. Each licence is verified before
bundling, and each app needs a named test before it ships.

### 3. Uses few resources, boots quickly and scales to a server edition

**Status: Planned.** Forgeframe aims to use few resources and boot quickly,
with boot and size targets recorded in [`docs/charter.md`](docs/charter.md).
Those targets are **unverified** until measured. The same Rust kernel aims to
run as a headless server edition with a serial or SSH console, no graphics
stack loaded, idle memory under 128 MiB and a base install under 200 MiB. See
[`docs/app-strategy.md`](docs/app-strategy.md) for the planned server apps.

## What works today

Every item below is backed by a passing gate in `scripts/test.sh`:

- **Boot screen with logo:** the real Forgeframe mark and wordmark render on
  the documented `#0c0f14` background at 1280x800 and downscale at 800x600,
  with malformed-data and too-small-screen fallback checks.
- **Isolated processes:** each ring-3 process has its own lower-half page
  table and guarded stack; a fault kills only that process.
- **Preemptive scheduler:** multiple live processes share the CPU fairly while
  XMM0..15 and MXCSR survive preemption, with no frame or heap leaks.
- **Shell with Windows and Unix command names:** the built-in shell accepts
  serial and PS/2 input and provides Windows and Unix file commands and aliases
  (`dir`/`ls`, `type`/`cat`, `copy`/`cp`, `del`/`rm`, `md`/`mkdir`,
  `rd`/`rmdir`, `ren`/`mv`, `cls`/`clear`).
- **Read-only RAM files:** the host-generated `FFRAMFS1` image is validated as
  untrusted input and read through `open`/`read`/`close`.
- **PCI and virtio-blk:** ACPI MCFG and PCI enumeration work on ECAM and
  legacy `0xCF8`/`0xCFC` paths, and the modern virtio-blk driver reads and
  writes a scratch disk.
- **FAT32 read and write checked with 7-Zip:** the VFS mounts `/`, `/ram` and
  `/disk`, persists files across cold and warm boots, and host checks read the
  image with 7-Zip and verify contents, fixed timestamps and FAT consistency
  with `scripts/fat32_check.py`.
- **Programs from disk:** `SYS_SPAWN` loads an ELF64 from `/disk` through the
  M2B loader with a read-only argument page, and the shell runs a non-built-in
  name from `/disk/bin`, waits for it and prints `exit status N` for a normal
  non-zero exit or `killed: <reason>` for a killed child. Malformed, oversize
  and disallowed paths are refused cleanly; a crashing disk program kills only
  itself and the shell survives.

### Detailed evidence

- **W^X mappings:** kernel text is read+execute, data is read-write NX, and
  user ELF segments are R, R+X or R+W. No page is writable and executable.
- **Guard pages on every stack:** an unmapped guard page sits below the kernel
  stack, each IST stack, the kernel heap, and every user stack.
- **Isolated ring-3 processes:** each process has its own lower-half page
  table; a ring-3 fault kills only that process.
- **Preemptive scheduler with FPU isolation:** two non-yielding busy processes
  share the CPU fairly, and XMM0..15 plus MXCSR survive many preemptions.
- **Untrusted ELF64 validation:** 33 malformed ELF files are refused with
  stable reason codes, while frames and heap stay unchanged.
- **Zeroed memory between processes:** every user, page-table, user-stack and
  kernel-stack frame is zeroed before mapping; a marker fill/scan pair finds
  zero markers in reused frames.
- **No leaks:** the M2B, M2C, M3A, M3B, M3C and M3D gates return free frames and
  heap in-use bytes to baseline after every wave (M2C: 95/95 checks, 31
  processes, 12 waves; M3A: 40/40 checks, 7 processes, 6 waves; M3B: 63/63 host
  assertions, four shell launches with exit/crash restarts and unchanged
  baseline frames and heap, plus the boot-logo fixture and layout checks; M3C:
  five driver-owned DMA frames freed on teardown and frames/heap equal to
  baseline; M3D: 46/46 gate checks, 34/34 FAT fixtures, 7 process waves and
  equal baselines with an empty process table).
- **Read-only RAM filesystem (M3A, `4bed792`):** a host-generated `FFRAMFS1`
  image is validated at boot as untrusted input, 21 malformed fixtures are
  refused without a fault, user programs read files with `open`/`read`/`close`,
  two processes keep independent offsets, and descriptors close automatically on
  exit and fault. Writing and creating files are refused cleanly.
- **Interrupt routing, console input and shell (M3B, `163e11d`):** ACPI
  RSDP/XSDT/RSDT/MADT are parsed as untrusted input and ten malformed/positive
  fixtures pass; every IOAPIC page from the MADT is mapped uncached and NX
  (verified by the page walker); IRQ1 keyboard and IRQ4 COM1 are routed to
  vectors 65/66 with all other entries masked; COM1 and PS/2 keyboard feed one
  32-byte raw ring; `read(0)` blocks in `BlockedConsole` without spinning; and a
  built-in user-space shell provides line editing, both command names per
  command, `readdir`/`sysinfo` syscalls (including bad-pointer/length checks),
  and a restart supervisor with a three-restart limit and no leaks across
  restarts.
- **PCI enumeration and modern virtio-blk (M3C, committed):** ACPI MCFG is
  parsed as untrusted input and 13 malformed/positive fixtures pass; PCI
  enumeration uses ECAM when MCFG is present (proved on q35) and legacy
  `0xCF8`/`0xCFC` otherwise (the `pc` machine), logging every device with
  vendor, device, subsystem, class, state, driver and reason. BAR pages are
  mapped in the higher-half MMIO window uncached and NX, verified by the page
  walker. The modern virtio-blk driver negotiates `VIRTIO_F_VERSION_1`, uses
  one queue of 16 descriptors with polled completion, owns five DMA frames,
  bounds-checks device write-back values, frees everything on teardown, and
  rejects past-end, zero-length, misaligned, too-large and not-ready requests
  with documented errors. A gate-only sector syscall in the reserved
  `0x7F00..=0x7FFF` test range writes patterns on a fresh scratch disk and
  proves them after a QEMU reboot at 256 and 512 MiB; an absent-device boot
  passes with no fault and normal builds return invalid argument for both the
  old number 9 and the test-range number `0x7F00`. See
  [`docs/milestone-3c.md`](docs/milestone-3c.md).
- **VFS and FAT32 on virtio-blk (M3D, committed as `e09a672`):** mounts are
  `/` (root listing), `/ram` (read-only M3A files) and `/disk` (FAT32 on
  modern virtio-blk). The documented 64 MiB scratch disk
  has 512-byte clusters, mirrored FAT copies and fixed `1980-01-01 00:00:00`
  timestamps (checked with 7-Zip). Untrusted-volume validation refuses 30
  malformed fixtures without a fault while accepting whole-disk, MBR `0x0B`,
  dirty read-only and lying-FSInfo positives. Syscalls 10..16 add `unlink`,
  `mkdir`, `rmdir`, `rename`, `fsync`, `chdir` and `readdir_fd`; `open` adds
  read/write/create/truncate/append/directory flags. Names are
  case-insensitive and case-preserving with VFAT LFN checksums, valid 8.3
  `~N` short names, forbidden/reserved-name refusal, 128-byte paths and
  per-process cwd with relative/`.`/`..` normalization. Writes use data-first
  then both FAT copies then directory order; a filesystem lock blocks waiters
  in the scheduler without spinning; a fault closes open descriptors; clean
  unmount sets the clean bit in both FAT copies and updates FSInfo; a dirty
  volume mounts read-only without changing a single byte. The shell adds
  `dir`/`ls`, `type`/`cat`, `copy`/`cp`, `del`/`rm`, `md`/`mkdir`, `rd`/`rmdir`,
  `ren`/`mv`, `write` and `cd` with the 64-byte line limit. Cold and warm
  boots on the same image persist files across reboot, `scripts/m3d_test.py`
  checks hashes, contents, timestamps and FAT consistency on the host, and the
  normal-build shell is exercised over `/ram` and `/disk`. See
  [`docs/milestone-3d.md`](docs/milestone-3d.md).
- **Exec from disk (M3E):** syscall 17
  `spawn(path, len, argv_ptr, argc)` reads an ELF64 from `/disk` into a bounded
  `262144`-byte kernel buffer and reuses the M2B validator and loader. The
  argument page is mapped read-only/NX/user at `0x7fd000..0x7fe000` below the
  stack guard with limits of 8 arguments and 2048 bytes including terminators;
  over-limit returns `-12`. Missing files (`-5`), directories (`-9`),
  non-`/disk` paths including `/ram` (`-3`), bad paths/pointers (`-1`/`-2`),
  oversize files (`-12`), malformed ELFs with M2B reason codes (`-1`), I/O
  errors (`-14`) and a full process table (`-11`) are refused cleanly with no
  fault or leak. `scripts/m3e_test.py` stages `args`, `readfile`, a readme,
  nine malformed ELF fixtures (including one overlapping the argument page)
  and an oversize ELF into `/disk/bin`; gate runs pass 64/64 checks at 256 and
  512 MiB with 24/24 kernel driver checks over five waves, two concurrent disk
  programs, crash containment, path/argument limits and frame/heap/table
  baseline equality. The normal-build shell check drives `/disk/bin` (`args`,
  `readfile`, missing commands, `../args` refusal, `cd /disk/bin`, a crashing
  program), records zero supervisor restarts and unchanged `mem` baselines,
  and passes 22/22 checks. A host check rejects user ELFs with dynamic
  relocations or a GOT entry outside a mapped segment of the same ELF; `.got`
  stays in the read-only `PT_LOAD` segment because compiler-builtin calls need
  it even with `relocation-model=static`. The crash check expects the shell to
  print `killed: divide-error` instead of a raw hex status. See
  [`docs/milestone-3e.md`](docs/milestone-3e.md).
- **Real-logo boot screen:** `scripts/logo_asset.py` converts the brand source
  PNGs at build time using only the Python standard library into a palette plus
  RLE blob with alpha kept (51,804 bytes, within the 150 KiB stripped-kernel
  budget). The kernel treats it as untrusted input, binds every write to the
  framebuffer pitch/pixel format, alpha-blends onto `#0c0f14`, centres the mark
  above the wordmark, integer-downscales when needed (proved at 800x600), and
  falls back to the text status block for malformed data or a too-small screen;
  truncated, run-past-end and bad-dimension fixtures pass. See
  [`docs/boot-screen.md`](docs/boot-screen.md).
- **Fault containment:** ring-3 faults, bad pointers and a non-canonical
  `SYSRET` target are contained without a kernel fault.

## Architecture

```mermaid
flowchart TB
    FW[UEFI firmware] --> LIM[Limine bootloader]
    LIM --> KERNEL

    subgraph KERNEL[Forgeframe kernel - ring 0]
        MEM[Frames, page tables, heap]
        CPU[Exceptions, IDT, timers]
        SCH[Scheduler and process table]
        ELF[Static ELF64 loader]
        SYS[Syscall boundary]
    end

    subgraph USER[User space - ring 3]
        NATIVE[Native Forgeframe processes]
        WIN["Windows compatibility layer<br/>runtime decision open<br/>PLANNED"]
        WEXE["Tested Windows programs<br/>PLANNED"]
    end

    KERNEL --> SYS
    SYS --> NATIVE
    SYS -. planned public syscalls .-> WIN
    WIN -.-> WEXE

    classDef planned stroke-dasharray: 5 5,fill:#f6f6f6;
    class WIN,WEXE planned;
```

The planned Windows compatibility layer is drawn in user space on purpose: it
gets no kernel privileges, uses only the public syscall surface, and a Windows
program that crashes kills only its own process.

### Roadmap

```mermaid
flowchart LR
    M0[M0 First boot<br/>Done] --> M1[M1 Kernel foundations<br/>Done]
    M1 --> M2[M2 User mode<br/>Done]
    M2 --> M3[M3 Interactive VM<br/>Done]
    M3 --> M4[M4 Desktop slice<br/>Planned]
    M4 --> M5[M5 Networking and storage<br/>Planned]
    M5 --> M6[M6 Server edition<br/>Planned]
    M6 --> M7[M7 Rust app suite<br/>Planned]
    M7 --> M8[M8 Windows compatibility<br/>Planned]
```

## Resource figures

These figures come from `build/logs/resources.txt`, recorded by
`scripts/test.sh` in a 256 MiB QEMU TCG run. They are **QEMU measurements, not
hardware results**, and they do not verify a charter target. The current run
includes the committed M3E exec-from-disk code; the logo budget rows keep the
committed Gate 2 measurement.

| Measurement | Value |
| --- | --- |
| Kernel ELF, test build (`qemu-test-exit`) | 2,583,440 bytes |
| Stripped release kernel ELF (M3E, committed) | 476,568 bytes |
| Stripped release kernel ELF (M3D, committed `e09a672`) | 460,064 bytes |
| Stripped release kernel ELF (M3C, committed `975bfa6`) | 363,624 bytes |
| Stripped release kernel ELF after logo (Gate 2 commit `df4cd19`) | 330,840 bytes |
| Stripped release kernel ELF before logo (M3B) | 286,768 bytes |
| Stripped release kernel delta for logo (Gate 2 measurement) | 44,072 bytes (budget 153,600; within budget at `df4cd19`) |
| M3C stripped release delta (beyond Gate 2) | 32,784 bytes (363,624 - 330,840) |
| M3D stripped release delta (beyond M3C) | 96,440 bytes (460,064 - 363,624) |
| M3E stripped release delta (beyond M3D) | 16,504 bytes (476,568 - 460,064) |
| Cumulative stripped release delta from M3B (reported in `resources.txt`) | 189,800 bytes; the logo budget was a Gate 2 measurement, while later slices add kernel code |
| Embedded boot logo data | 51,804 bytes (mark 19,810, wordmark 31,982) |
| Boot image | 34,603,008 bytes (33 MiB) |
| Files on ESP | 2,989,585 bytes |
| `BOOTX64.EFI` (Limine) | 405,504 bytes |
| `limine.conf` | 641 bytes |
| Frames allocated at `BOOT COMPLETE` | 46 |
| Frames free / total at 256 MiB | 51,051 / 56,446 |
| Heap mapped / in use at `BOOT COMPLETE` | 0 / 0 bytes |
| Kernel entry to `BOOT COMPLETE` | 0.109 s approximate under QEMU TCG |
| Host wall time to `BOOT COMPLETE` | 4.312 s approximate, includes OVMF |
| Kernel entry to shell ready (normal image) | 0.265 s approximate under QEMU TCG |

## Quick start

The scripts are written for a Windows 10/11 x86_64 host with Git Bash. No
administrator rights are needed. Pinned QEMU, OVMF and Limine are extracted
into the gitignored `tools/` directory by `scripts/fetch-deps.sh`.

Prerequisites:

- Git Bash (`bash`, `curl`, `unzip`, `sha256sum`).
- Python 3.10 or newer (`python` on `PATH`). No Python packages are needed.
- 7-Zip (set `SEVENZIP` if it is not in the default location).
- `rustup`; `kernel/rust-toolchain.toml` pins Rust 1.100.0 with the
  `x86_64-unknown-none` target.
- About 1.5 GB of free disk and a network connection for the first fetch.

```bash
# Fetch pinned Limine, OVMF and QEMU into tools/
scripts/fetch-deps.sh

# Build the kernel, user test programs and bootable image
scripts/build.sh

# Boot in QEMU with a window (serial also goes to the terminal)
scripts/run.sh

# Boot headless
scripts/run.sh --headless

# Full acceptance suite: M0 through M3E, negative controls and x2APIC -cpu max
scripts/test.sh

# M3D VFS/FAT32 gate only (fresh 64 MiB scratch disk, cold/warm/dirty checks)
./scripts/build.sh --m3d-gate
python scripts/fat32_image.py --out build/m3d-scratch.img
python scripts/m3d_test.py --image build/forgeframe-test-m3d-gate.img \
    --log-prefix build/logs/m3d-gate-256M --memory 256M \
    --scratch build/m3d-scratch.img

# Capture the boot screen with QEMU screendump
python scripts/screenshot.py --image build/forgeframe.img --png imgs/boot-screen.png

# Capture the shell after help and dir (real QEMU screendump)
python scripts/screenshot.py --image build/forgeframe.img --png imgs/shell-session.png --send help --send dir
```

`scripts/build.sh` writes `build/forgeframe.img`. The test image uses
`-cpu qemu64,+smep,+smap`; the x2APIC gate uses `-cpu max`. The recorded
results use QEMU TCG. Optional local speed-up: `ACCEL=whpx scripts/run.sh`.

## Repository layout

```text
README.md
CONTRIBUTING.md
LICENSE-MIT, LICENSE-APACHE
.github/                issue templates and pull request template
imgs/                   brand assets and real QEMU screenshots
kernel/                 freestanding no_std Rust kernel crate
  src/main.rs           boot sequence and gate wiring
  src/arch/x86_64/      GDT/TSS/IDT, page tables, APIC/PIC/PIT, CPU helpers
  src/memory/frames.rs  4 KiB physical frame allocator
  src/heap.rs           in-tree kernel heap
  src/elf.rs            untrusted static ELF64 validator and loader
  src/process.rs        address spaces, ring-3 boundary, syscalls, teardown
  src/fpu.rs            FXSAVE/FXRSTOR area and clean FPU state
  src/sched.rs          bounded PCB table, preemptive scheduler, wait/reap, idle
  src/acpi.rs           M3B RSDP/XSDT/RSDT/MADT and M3C MCFG parsing as untrusted input
  src/ioapic.rs         M3B IOAPIC mapping, masking and IRQ1/IRQ4 routing
  src/pci.rs            M3C PCI enumeration (MCFG ECAM or legacy CF8/CFC), BAR mapping
  src/virtio_blk.rs     M3C modern virtio 1.x virtio-blk driver, polled completion, DMA ownership
  src/keyboard.rs       M3B PS/2 scan-code-set-1 keyboard driver
  src/console.rs        M3B 32-byte console input ring and IRQ paths
  src/supervisor.rs     M3B shell restart supervisor and leak checks
  src/framebuffer.rs    boot logo decoder/layout, text status block, shell console
  src/ramfs.rs          M3A read-only RAM filesystem image validation and lookup
  src/fat32.rs          M3D FAT32 volume validation, writes and clean unmount
  src/vfs.rs            M3D VFS mounts, paths, descriptors and filesystem syscalls
  src/m2a_tests.rs      M2A gate
  src/m2b_tests.rs      M2B ELF loader gate
  src/m2c_tests.rs      M2C scheduler gate
  src/m3a_tests.rs      M3A RAM filesystem gate
  src/m3b_tests.rs      M3B interrupt/console/shell gate
  src/m3c_tests.rs      M3C MCFG fixtures, PCI/virtio-blk gate and NO-LEAK check
  src/m3d_tests.rs      M3D VFS/FAT32 gate and NO-LEAK check
  src/m3e_tests.rs      M3E exec-from-disk gate, waves and NO-LEAK check
  src/arch/...          x86_64 primitives
user/                   static non-PIE ELF64 programs (hello, user, m2c, m3a, m3b shell, m3c gate, m3d gate, m3e gate, disk args/readfile)
  ramfs/                M3A read-only source files (image generated by host script)
boot/limine.conf        Limine configuration
scripts/                fetch, build, run, test, image, gate and logo_asset.py scripts
docs/                   design records, milestones and roadmap
```

`kernel/` links no external crates. `core` and `alloc` come from the pinned
Rust toolchain; `alloc` uses the in-tree heap.

## Documentation

- [`CONTRIBUTING.md`](CONTRIBUTING.md): build commands, project rules, tests and
  pull request process.
- [`docs/charter.md`](docs/charter.md): aim, status labels, desktop and server
  targets, safety principles.
- [`docs/adr-0002-windows-compatibility.md`](docs/adr-0002-windows-compatibility.md):
  Windows compatibility options, principles and open runtime decision.
- [`docs/adr-0003-compositor-and-toolkit.md`](docs/adr-0003-compositor-and-toolkit.md):
  compositor and toolkit architecture for M4.
- [`docs/design-language.md`](docs/design-language.md): desktop visual design
  direction and layout rules.
- [`docs/roadmap.md`](docs/roadmap.md): M0 to M8.
- [`docs/process-model.md`](docs/process-model.md): address spaces, scheduler,
  syscalls, fault containment.
- [`docs/app-strategy.md`](docs/app-strategy.md): Rust app suite, server app
  candidates and Windows compatibility track.
- [`docs/appsuite_plan.md`](docs/appsuite_plan.md): longer app-suite draft.
- [`docs/dependencies.md`](docs/dependencies.md): pinned tools and licences.
- [`docs/boot-screen.md`](docs/boot-screen.md): logo conversion format, dark
  background, integer scaling, fallback reasons and the framebuffer shell console.
- [`docs/history.md`](docs/history.md): old-to-new commit ID mapping.
- [`docs/architecture-decision-0001.md`](docs/architecture-decision-0001.md),
  [`docs/limine-boot-protocol.md`](docs/limine-boot-protocol.md),
  [`docs/hardware-observability.md`](docs/hardware-observability.md): design and
  measurement notes.
- Milestones: [`docs/milestone-0.md`](docs/milestone-0.md),
  [`docs/milestone-1a.md`](docs/milestone-1a.md),
  [`docs/milestone-1b.md`](docs/milestone-1b.md),
  [`docs/milestone-1c.md`](docs/milestone-1c.md),
  [`docs/milestone-1d.md`](docs/milestone-1d.md),
  [`docs/milestone-1e.md`](docs/milestone-1e.md),
  [`docs/milestone-1f.md`](docs/milestone-1f.md),
  [`docs/milestone-1g.md`](docs/milestone-1g.md),
  [`docs/milestone-2a.md`](docs/milestone-2a.md),
  [`docs/milestone-2b.md`](docs/milestone-2b.md),
  [`docs/milestone-2c.md`](docs/milestone-2c.md),
  [`docs/milestone-3a.md`](docs/milestone-3a.md),
  [`docs/milestone-3b.md`](docs/milestone-3b.md),
  [`docs/milestone-3c.md`](docs/milestone-3c.md),
  [`docs/milestone-3d.md`](docs/milestone-3d.md),
  [`docs/milestone-3e.md`](docs/milestone-3e.md).

## Brand assets

| File | Size | Use |
| --- | --- | --- |
| `imgs/hero_banner_ondark.png` | 1672x501 | README, slides, dark backgrounds |
| `imgs/img_suite.png` | 1672x941 | One-page reference sheet: icon, marks, lockup |
| `imgs/lockup_horizontal_transparent.png` | 497x112 | Mark plus wordmark, dark backgrounds |
| `imgs/mark_colour_transparent.png` | 227x242 | Colour mark, 12 px transparent margin |
| `imgs/mark_white_transparent.png` | 208x238 | White mark, 12 px transparent margin |
| `imgs/mark_large_ondark.png` | 299x315 | Mark on its dark tile |
| `imgs/wordmark_large_transparent.png` | 1064x163 | White wordmark with blue `OS`, 12 px transparent margin |
| `imgs/app_icon_512.png` | 512x512 | Application icon, transparent corners |
| `imgs/forgeframe.ico` | 16-256 | Windows icon bundle |
| `imgs/boot-screen.png` | 1280x800 | Real QEMU boot screenshot (real-logo screen) |
| `imgs/shell-session.png` | 1280x800 | Real QEMU shell capture after `help` and `dir` |

## Licence

Forgeframe is dual-licensed under **MIT OR Apache-2.0**. See
[`LICENSE-MIT`](LICENSE-MIT) and [`LICENSE-APACHE`](LICENSE-APACHE).

Third-party components and their licences are listed in
[`docs/dependencies.md`](docs/dependencies.md). Limine and OVMF are downloaded
by `scripts/fetch-deps.sh`, not bundled in this repository. QEMU and the other
build tools are not part of the kernel or boot image.

Created by Matthew Hurley ([@theantipopau](https://github.com/theantipopau)).

Forgeframe is an independent project and is not affiliated with or endorsed by
Microsoft. Windows is a trademark of Microsoft Corporation. Forgeframe does
not include or redistribute any Microsoft software.
