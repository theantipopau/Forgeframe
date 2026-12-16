# Product charter and resource budgets

## Aim

Forgeframe is a slimline desktop operating system that saves resources. It
should feel familiar to Windows users. It runs a curated suite of free Rust
applications, looks polished, runs smoothly, and is safe by design. It does
not run Windows `.exe` programs; that stays a separate research track
([`app-strategy.md`](app-strategy.md)).

## Budgets (targets, unverified)

Every number below is a **target**, not a fact. No target has a measurement
method yet, so no claim is made about any of them.

- **Installed base system plus core apps:** under 1 GB.
- **Idle desktop memory:** under 512 MB. This applies from M4.
- **Idle CPU and wake-ups:** near-zero idle CPU and minimal idle wake-ups.
- **Desktop smoothness:** a steady 60 fps desktop with no visible stutter.
- **Boot-to-desktop time:** measured on a VM and on hardware separately.

Each target gains a measurement method before any claim is made, following
[`hardware-observability.md`](hardware-observability.md): state the exact VM or
hardware, the workload, the sample count, median and tail values, and keep VM
results separate from hardware results.

## Safety principles

These are in force now, or planned for the milestone named.

- **W^X (in force):** no page is writable and executable at the same time. The
  kernel maps its text read+execute and its data read-write NX, with `CR0.WP`
  enabled (M1C).
- **Guard pages (in force):** an unmapped guard page sits directly below the
  kernel stack, below each of the #DF and NMI IST stacks, and below the kernel
  heap (M1C, M1F, M1G). User stacks follow the same rule in M2.
- **Isolated user processes (planned for M2):** each process gets its own
  lower-half address space, and a fault in one process must kill only that
  process. This is the plan in [`process-model.md`](process-model.md); M2 has
  not started.
- **Failures visible and contained (in force for kernel faults, extended in
  M2):** a fault prints its kind, address, and handler context on serial
  instead of failing silently. A kernel fault or an out-of-memory panic stops
  the machine with a diagnostic report over serial, never a silent reset; once
  M2 exists, a user fault reaps only that process and the system keeps running.

## App selection rule

Prefer lightweight apps that share one toolkit. Heavy apps are optional and
are not part of the base system.

## Where the numbers come from today

There is no measurement method for any target yet. Every run of
`scripts/test.sh` records baseline values in `build/logs/resources.txt`: kernel
ELF (test build) and test boot image sizes, the bytes of the files on the ESP,
a separate stripped release kernel ELF size, frames allocated at `BOOT COMPLETE`
from the M1B allocator, `heap-mapped-bytes` and `heap-in-use-bytes` at `BOOT
COMPLETE` from the M1G heap, and approximate arrival times of the `kernel
entry` and `BOOT COMPLETE` serial markers under QEMU TCG. They are recorded
for visibility, not gated, and do not verify a target.
