# Product charter and resource budgets

## Aim

Forgeframe is a slimline, resource-saving operating system with a Rust kernel.
It aims to fit into existing Windows environments: a familiar desktop, support
for running selected Windows programs (`.exe` files), and compatibility with
common Windows file formats and network services. It ships a curated suite of
free, open-source Rust apps in place of the usual Windows applications (file
explorer, terminal, editor, browser and others). The same kernel also runs as a
lightweight, headless server edition.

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
| Running selected Windows `.exe` programs | **Planned** | M8; [`adr-0002-windows-compatibility.md`](adr-0002-windows-compatibility.md) |
| Windows file formats and network services (NTFS read, SMB client, RDP client) | **Planned** | M8; [`adr-0002-windows-compatibility.md`](adr-0002-windows-compatibility.md) |
| Curated free, open-source Rust app suite | **Planned** | M7; [`app-strategy.md`](app-strategy.md) |
| Lightweight headless server edition | **Planned** | M6; this document |

Nothing in this repository runs Windows programs today. The compatibility
track is a proposed design, not a working feature.

## Desktop budgets (targets, unverified)

Every number below is a **target**, not a fact. No target has a measurement
method yet, so no claim is made about any of them.

- **Installed base system plus core apps:** under 1 GB.
- **Idle desktop memory:** under 512 MB. This applies from M4.
- **Idle CPU and wake-ups:** near-zero idle CPU and minimal idle wake-ups.
- **Desktop smoothness:** a steady 60 fps desktop with no visible stutter.
- **Boot-to-desktop time:** measured on a VM and on hardware separately.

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
- **Tested list only:** publish a compatibility list of tested programs only.
  Every claimed program has a named test with written pass criteria.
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

Prefer lightweight apps that share one toolkit. Heavy apps are optional and
are not part of the base system. The planned Rust app suite is in
[`app-strategy.md`](app-strategy.md). Windows compatibility is a separate
user-space track, not a reason to weaken the native app rules.

## Where the numbers come from today

There is no measurement method for any target yet. Every run of
`scripts/test.sh` records baseline values in `build/logs/resources.txt`: kernel
ELF (test build) and test boot image sizes, the bytes of the files on the ESP,
a separate stripped release kernel ELF size, frames allocated at `BOOT COMPLETE`
from the M1B allocator, `heap-mapped-bytes` and `heap-in-use-bytes` at `BOOT
COMPLETE` from the M1G heap, and approximate arrival times of the `kernel
entry` and `BOOT COMPLETE` serial markers under QEMU TCG. They are recorded
for visibility, not gated, and do not verify a target.
