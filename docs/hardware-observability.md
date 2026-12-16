# Hardware integration: what "better" means

This is a design contract for M5, not an implemented feature. Nothing in this
document exists in the M0 tree. It is written now because it constrains how M1
and M3 must structure devices and timing, and because "better than Windows" must
mean something testable rather than a slogan.

The claim Forgeframe aims to earn is **not** "faster than Windows". The claim is:

1. device behaviour is observable,
2. failures are diagnosed clearly,
3. performance improves only where repeatable measurements support it.

## 1. Device records

Every discovered device produces one record. The same fields appear in the
kernel log and, once a filesystem exists, in a machine-readable file.

| Field | Content |
| --- | --- |
| `id` | Bus and address (for PCI: segment, bus, device, function), vendor, device, subsystem, class and subclass |
| `path` | Firmware path: ACPI namespace path or the PCI path from the root bridge |
| `state` | `bound`, `unbound`, `failed`, `ignored-by-policy` |
| `driver` | Driver name and version, or `none` |
| `reason` | For anything not bound: a stable code plus a human sentence, for example `no-driver`, `probe-failed: mmio-map`, `probe-failed: firmware-reported-error` |
| `resources` | MMIO windows, interrupt vector(s), DMA mask, and bus master state, each with an owner |

Rules:

- A device with no driver is still listed. Silence is not allowed.
- A failure reason is a stable string that tests can match, plus prose that a
  user can act on.
- A driver cannot bind until it has declared ownership of its MMIO windows, its
  interrupt vector, and any DMA buffers. There is no implicit sharing.

## 2. Ownership

When interrupts and DMA arrive (M1 and later), each of these has exactly one
owner, recorded at bind time:

- interrupt vector or message-signalled interrupt,
- MMIO region and its mapping attributes,
- DMA buffers and their lifetime,
- power state transitions.

A second claim on the same resource is a bind failure with an explicit reason,
not undefined behaviour. This is the kernel-side counterpart of the desktop
rule that a failure must be visible.

## 3. Timing instrumentation

Every measurement records its clock source and units. The clock is the TSC with
a measured frequency for sub-microsecond work, and the monotonic kernel tick for
coarser phases.

- **Boot phases**: firmware handoff, kernel entry, memory ready, interrupt
  controller ready, first user process, shell ready, first frame presented.
- **Input to display**: timestamp at input interrupt, timestamp at compositor
  frame presentation. Report the end-to-end number, and the queue time
  separately, so a slow path can be attributed.
- **Storage I/O**: submit timestamp, completion timestamp, request size, and
  queue depth.

## 4. Measurement protocol

Any reported number must state:

1. the exact hardware or the exact VM configuration (machine type, CPU model,
   memory, devices, firmware version, accelerators),
2. the workload (what program, what input, what size),
3. the sample count and how warm-up was handled,
4. median and tail (p95 and p99), not just an average,
5. the raw samples, archived with the harness that produced them.

Rules:

- VM results and bare-metal results are reported separately. A VM result is
  never presented as a hardware result.
- A Forgeframe VM result is never compared with a native Windows result as if
  the two were equivalent.
- A "faster" claim needs a commit-pinned harness, a reproducible workload, and
  the raw data. One lucky run is not a result.

## 5. What M0 provides

M0 has no device discovery, no timing instrumentation, and no drivers beyond
polled COM1. The boot log already follows the spirit of the contract: every
number is labelled with its source (`source=bootloader`), and a condition that
prevents drawing the boot screen is logged rather than hidden.
