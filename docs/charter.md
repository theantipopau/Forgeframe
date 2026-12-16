# Product charter and resource budgets

## Aim

Forgeframe is a lightweight operating system that feels familiar to Windows
users. It runs as many Windows programs as possible through a compatibility
layer, ships free Rust apps as the default, uses few resources and boots
quickly. It also aims to work with common Windows file formats and network
services and to run the same kernel as a lightweight, headless server edition.

## Rust-first rule

Every base-system component is Rust. Any non-Rust component needs a recorded
exception with its reason before it enters the base system. The rule applies
to the kernel, drivers, services, shell, compositor, shared UI toolkit and base
apps.

## Status

The status labels are **Done**, **In progress** and **Planned**. A Done claim
needs a passing gate in this repository. Planned work is not a promise of a
date.

| Capability | Status | Where it is defined |
| --- | --- | --- |
| Rust kernel, isolated ring-3 processes, preemptive scheduler, static ELF64 loader | **Done** | M0 to M2; `docs/milestone-2c.md` |
| RAM-backed read-only filesystem, keyboard input and a simple shell | **In progress** | M3; `docs/roadmap.md` |
| Familiar desktop, compositor and shared UI toolkit | **Planned** | M4 |
| Running as many Windows `.exe` programs as possible through a compatibility layer | **Planned** | M8; [`adr-0002-windows-compatibility.md`](adr-0002-windows-compatibility.md) |
| Windows file formats and network services (NTFS read, SMB client, RDP client) | **Planned** | M8; [`adr-0002-windows-compatibility.md`](adr-0002-windows-compatibility.md) |
| Curated free, open-source Rust app suite | **Planned** | M7; [`app-strategy.md`](app-strategy.md) |
| Lightweight headless server edition | **Planned** | M6; this document |

Nothing in this repository runs Windows programs today. The compatibility
runtime is open for a maintainer decision in
[`adr-0002-windows-compatibility.md`](adr-0002-windows-compatibility.md).

## Desktop budgets (targets, unverified)

Every number below is an **unverified target**, not a fact. Do not present one
as a result until it is measured with the stated method and recorded with the
exact VM or hardware configuration, sample count, median and tail values
following [`hardware-observability.md`](hardware-observability.md). Keep VM
results and hardware results separate.

- **Base desktop install:** under 1 GB for the installed system image plus the
  base desktop apps. Method: sum the installed files in a clean install, state
  which apps are included, and report the size in bytes. Unverified until
  measured.
- **Kernel entry to shell (QEMU now):** under 1 second in QEMU. Method: take the
  serial timestamp difference between the `FORGEFRAME: kernel entry` marker and
  the shell-ready marker under the recorded QEMU TCG configuration, and record
  it as `kernel-entry-to-shell-seconds` in `build/logs/resources.txt`. Report
  it as a QEMU measurement, not a hardware result. Unverified as a target until
  compared with the recorded value.
- **Power-on to usable desktop (reference hardware later):** under 10 seconds
  on the named reference hardware. Method: measure from power-on to the first
  interactive desktop frame (taskbar and Start button ready for input) over at
  least 20 cold boots on the named reference hardware, using a hardware
  timestamp or high-speed camera log, and report median and worst case.
  Unverified until that hardware test runs.
- **Idle desktop memory:** under 512 MB. This applies from M4.
- **Idle CPU and wake-ups:** near-zero idle CPU and minimal idle wake-ups.
- **Desktop smoothness:** a steady 60 fps desktop with no visible stutter.

## Server-edition targets (targets, unverified)

These are targets for the planned headless server edition. They are not
measured and not verified.

- **Console:** headless with a serial or SSH console.
- **Idle memory:** under 128 MiB.
- **Base install:** under 200 MiB.
- **Graphics:** no graphics stack loaded.

Each target gains a measurement method before any claim is made, following
[`hardware-observability.md`](hardware-observability.md): state the exact VM or
hardware, the workload, the sample count, median and tail values, and keep VM
results separate from hardware results.

## Windows-compatibility principles

These principles apply to the planned compatibility subsystem in
[`adr-0002-windows-compatibility.md`](adr-0002-windows-compatibility.md).

- **User space only:** compatibility runs in user space with the same isolation
  as native programs.
- **No kernel privileges:** the compatibility layer gets no kernel privileges.
  The kernel does not implement the NT kernel ABI or Windows drivers.
- **Fault containment:** a Windows program that crashes kills only its own
  process. The rest of the system keeps running.
- **Tested list only:** run as many Windows programs as possible, each proven
  by a named test and listed publicly. No program is claimed without a passing
  test and written pass criteria.
- **No Microsoft files:** never bundle or redistribute Microsoft DLLs, fonts or
  other Microsoft files.

## Safety principles

These are in force now, or planned for the milestone named.

- **W^X (in force):** no page is writable and executable at the same time. The
  kernel maps its text read+execute and its data read-write NX, with `CR0.WP`
  enabled (M1C). User ELF segments follow the same rule (M2B).
- **Guard pages (in force):** an unmapped guard page sits directly below the
  kernel stack, below each of the #DF and NMI IST stacks, below the kernel heap
  (M1C, M1F, M1G), and below every user stack (M2A).
- **Isolated user processes (in force):** each process gets its own lower-half
  address space, and a fault in one process kills only that process (M2A). The
  M2C scheduler keeps that containment across multiple live processes.
- **Failures visible and contained (in force):** a kernel fault prints its kind,
  address, and handler context on serial instead of failing silently. A kernel
  fault or an out-of-memory panic stops the machine with a diagnostic report
  over serial, never a silent reset. A user fault reaps only that process and
  the system keeps running.

## App selection rule

Choose the lightest app that meets the need. Native Rust apps are the default;
a Windows app through the compatibility layer is a fallback when no good Rust
app exists. Prefer apps that share one toolkit. Heavy apps are optional and are
not part of the base system. The planned Rust app suite is in
[`app-strategy.md`](app-strategy.md). Windows compatibility is a separate
user-space track, not a reason to weaken the native app rules.

## Where the numbers come from today

The boot targets above now state their measurement methods; other targets still
need one before any claim. Every run of `scripts/test.sh` records baseline
values in `build/logs/resources.txt`: kernel ELF (test build) and test boot
image sizes, the bytes of the files on the ESP, a separate stripped release
kernel ELF size, frames allocated at `BOOT COMPLETE` from the M1B allocator,
`heap-mapped-bytes` and `heap-in-use-bytes` at `BOOT COMPLETE` from the M1G
heap, and approximate arrival times of the `kernel entry`, shell-ready and
`BOOT COMPLETE` serial markers under QEMU TCG. They are recorded for
visibility, not gated, and do not verify a target until compared with it using
the stated method.
