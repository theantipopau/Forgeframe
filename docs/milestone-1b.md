# Milestone 1B verification record: physical frame allocator

Date: 2026-12-14. Host: Windows 11 x86_64, Git Bash. Guest: QEMU 10.2.0 (TCG),
OVMF `edk2-stable202611-r1`, one vCPU, **256 MiB and 512 MiB**. No physical
hardware was used.

Scope: a single-core allocator for 4 KiB physical frames. Limine's `CR3` and
mappings are untouched. There are no kernel page tables, no kernel heap, no
reclaim of bootloader memory, and no user mode. This slice is deliberately left
**uncommitted** for review; M1C has not started.

## Baseline

`scripts/test.sh` passed at `eec3719` (M1A): M0 smoke test, three permanent
negative controls, real #PF/#GP/#DF/#UD images with per-vector assertions, and
four value negative controls. That suite still passes with the allocator in the
boot path; see the gate table below.

## What was added

| File | Purpose |
| --- | --- |
| `kernel/src/memory/frames.rs` | map validation, eligibility, two bitmaps, allocation, frees, reservations, object verification |
| `kernel/src/memory.rs` | now declares `frames` and says the map is consumed by the allocator |
| `kernel/src/frame_tests.rs` | bounded fixture and real-map gate, compiled only into `m1b-frame-test` |
| `kernel/src/arch/x86_64/paging.rs` | `for_each_table_frame`: walk every table page from `CR3` |
| `kernel/src/arch/x86_64/cpu.rs` | `read_rsp` |
| `kernel/src/arch/x86_64/gdt.rs`, `idt.rs` | physical-range accessors for the GDT, TSS, and IDT |
| `kernel/Cargo.toml` | feature `m1b-frame-test` (implies the QEMU exit device) |
| `scripts/build.sh` | `--frame` |
| `scripts/qemu.py`, `scripts/smoke_test.py` | `--memory`, so one harness runs both RAM sizes |
| `scripts/frame_test.py` | the allocator gate; recomputes the expected counts from the raw map |
| `scripts/test.sh` | runs the gate at both RAM sizes plus two negative controls |

## Managed range and eligibility

The managed window is `[0, managed_end)`, where `managed_end` is the highest end
of a **`USABLE`** range, rounded down to a frame:

| RAM | managed end | frames | eligible | reserved | free | unavailable |
| --- | --- | --- | --- | --- | --- | --- |
| 256 MiB | `0xdc7e000` | 56446 | 51769 | 163 | 51606 | 4677 |
| 512 MiB | `0x1dc7e000` | 121982 | 117305 | 167 | 117138 | 4677 |

`reserved` is 159 eligible frames in the low 1 MiB plus 4 bitmap frames at
256 MiB (8 at 512 MiB). The low-memory frames are eligible by the map, so they
are counted as reserved, not as unavailable.

A frame is admitted only when all 4096 bytes lie inside **one** `USABLE` entry.
A partial frame at the end of a range is not admitted, and a frame that merely
overlaps a usable range is rejected. The map itself is validated first: a
zero-length entry, `base + length` overflow, or any overlap between two entries
stops the boot before a bitmap is written.

`managed_end` comes from usable memory only. The framebuffer entry lives at
`0x80000000` (2 GiB, inside the 32-bit PCI MMIO window) and is **4000 KiB**,
not 4 GiB; together with the 1 TiB reserved hole at `0xfd00000000` and every
ACPI or reclaimable entry it is ignored when sizing the window, so a large MMIO
address cannot inflate the metadata. The metadata limit is 4 GiB of managed memory; a
map whose usable span is larger prints
`FATAL: usable memory ends at 0x..., above the 4096 MiB metadata limit` and
halts. That is a deliberate M1B limit, not a guess.

## State and invariants

Two bitmaps, one bit per managed frame:

* `eligible` — the map's answer, immutable after admission.
* `used` — initialised to **1 for every frame**, so nothing is allocatable until
  it is deliberately admitted. Admission clears the bit only for eligible,
  unreserved frames.

The bitmap bytes are `ceil(frames / 8)` each, derived from the managed range:
7056 bytes at 256 MiB and 15248 bytes at 512 MiB. Both bitmaps live in the
first contiguous run of eligible frames **at or above 1 MiB** whose direct-map
alias the page-table walk confirms present and writable — 2+2 frames at
256 MiB (`0x100000` and `0x102000`) and 4+4 at 512 MiB (`0x100000` and
`0x104000`). The run is recorded as an explicit reservation **before** the
allocator is published, so it can never be allocated or freed.

Eligibility and allocation state are separate:

* `free` rejects an unaligned address, an address outside the window, an
  ineligible frame, a reserved frame, and an already-free frame, each with its
  own error and with **no** bit or count change. Frame 0 is always `Reserved`.
* A reserved frame stays used even though it is eligible.
* `alloc` skips absolute frame 0 even if no reservation covers it, and never
  places metadata in the low 1 MiB window.
* All access goes through one `BUSY` guard. A nested call fails closed
  (`None`, `Busy`, or an empty query) instead of aliasing the bitmaps.
* `alloc` returns the physical address of the frame (not a pointer) and scans
  from a hint that a free lowers, so a freed frame is reused first.
* `stats()` checks `eligible == reserved + free + allocated` on every call.

## Exclusions, and where each one comes from

| Object | Frames | Source | Evidence |
| --- | --- | --- | --- |
| Kernel image (`kernel-and-modules`) | 25 | map | `free=0 all-unavailable=yes` |
| GDT | 1 | map + walk | inside the kernel image range |
| TSS | 1 | map + walk | inside the kernel image range |
| IDT | 2 | map + walk | inside the kernel image range |
| IST stack | 5 | map + walk | inside the kernel image range |
| Boot stack (`RSP - HHDM`) | 1 | map | `bootloader-reclaimable`; M1C maps and checks the full 512 KiB |
| Active page tables | 11 tables | walk from `CR3` | every table page `free=0` |
| Framebuffer | 1000 | map | `framebuffer` type, 4000 KiB at `0x80000000` |
| Low memory | 256 | explicit | `low-memory` reservation; 159 eligible, 0 free |
| Live bootloader data | 49,778,688 B | map | `bootloader-reclaimable`, `reclaimed=no` |
| ACPI reclaimable | 73,728 B | map | `reclaimed=no` |
| ACPI NVS | 2,084,864 B | map | `reclaimed=no` |

Map-derived exclusions need no reservation because no `USABLE` bit covers them.
There are two **explicit** reservations. `low-memory` covers `[0, 1 MiB)`:
frame 0 is never metadata and never allocated, and the rest is held for a future
AP start trampoline. `bitmap` covers the one kernel object chosen *from*
eligible memory. The `.bss` objects are additionally translated through the
active page tables and checked frame by frame: a single frame that is free fails
the boot with `FATAL: a required exclusion could not be established`.

In M1B, `CR3` is read once at init and never written. The test image reads it
again after every test and requires the same value (`0xdcfa000` at 256 MiB,
`0x1dcfa000` at 512 MiB).

## Test image

`m1b-frame-test` boots the normal path to `BOOT COMPLETE`, then runs:

1. **Bounded fixture** — 64 frames with its own 8-byte bitmaps, holes at 3/4/11,
   and a reserved range 20..22. It covers the admitted count (59), reserved
   count (2), free count (57), allocating every free frame, alignment,
   uniqueness, exhaustion (`None`), four invalid frees with unchanged counts,
   freeing every frame, count recovery, reuse of the lowest freed frame, partial
   frames, overflow, overlap, zero length, and adjacency. 24/24 assertions.
2. **Frame-zero fixture** — 16 frames starting at 0 with a one-frame
   `low-memory` reservation. The first allocation is `0x1000`, frame 0 is not
   free, and freeing it is `Reserved`.
3. **Real map** — 32 allocations with alignment, uniqueness, managed range and
   reserved exclusion; an HHDM write/read only after `paging::probe` reports the
   alias present and writable; every bitmap frame refused by `free`; low memory
   never free; nested access rejected; unaligned, out-of-range, not-eligible and
   already-free frees with unchanged counts; freeing all 32 and recovering the
   exact free count; reuse of the first frame; `CR3` unchanged; then a **full
   sweep** that allocates every free frame (51606 at 256 MiB, 117138 at
   512 MiB), proves none is reserved or frame 0, frees every frame and recovers
   the count; final accounting consistent.

The gate in `scripts/frame_test.py` does **not** trust those counters. It parses
the raw `memmap [n] type base..end` lines from the same log, recomputes the
eligible set itself (complete 4 KiB frames inside `USABLE`), intersects it with
the reservation lines, and compares every number. It also checks that no
protected object range intersects the host-side free set.

## Verification

| Gate | Status | Evidence |
| --- | --- | --- |
| Full M0/M1A suite still passes | **PASS** | `scripts/test.sh` exit 0 |
| Allocator gate at 256 MiB | **PASS** | 51769 eligible, 163 reserved, 51606 free; `FRAME ALLOCATOR: PASS` |
| Allocator gate at 512 MiB | **PASS** | 117305 eligible, 167 reserved, 117138 free; `FRAME ALLOCATOR: PASS` |
| Host-side counts from the raw map | **PASS** | host and kernel agree on total, eligible, reserved, free, unavailable |
| CR3 unchanged | **PASS** | `0xdcfa000` before and after, both sizes |
| Alignment and uniqueness | **PASS** | 32-frame sample, `aligned=yes unique=yes` |
| Reserved-range exclusion | **PASS** | every bitmap frame `free`-refused, none allocated |
| Frame 0 and low memory | **PASS** | `frame0-free-refused=yes`, `no low-memory frame is free` |
| Nested access fails closed | **PASS** | `m1b reentry ... pass=yes` |
| Full allocation sweep | **PASS** | every free frame allocated and freed, `reserved-returned=0`, `frame-zero-returned=0` |
| Free/reuse and count recovery | **PASS** | `free=51606` restored, `reused-first=yes` |
| Bounded fixture (exhaustion, invalid frees, holes, partial, overflow) | **PASS** | `pass=24/24` + frame-zero fixture |
| Bitmap self-reservation | **PASS** | `0x100000` and above, reserved before publish, never free |
| HHDM mapping checked before read/write | **PASS** | `mapped=yes writable=yes write-read-back=yes` |
| Negative control: wrong total | **PASS** | gate fails on an off-by-one `total=` |
| Negative control: object marked available | **PASS** | gate fails when `all-unavailable=no` |
| Timeout, reset, panic, missing marker | **PASS (enforced)** | the shared harness fails on each; no such run occurred |
| Hardware | **NOT RUN** | out of scope |

## Failure modes (all fail closed)

* no memory map, or a null entry array;
* a zero-length entry, an overflowing `base + length`, or any overlapping pair;
* no `USABLE` range, or a usable end above 4 GiB;
* no direct map (the bitmaps cannot be placed or read);
* no contiguous eligible run above 1 MiB whose HHDM alias is writable;
* an admission whose counts do not satisfy `eligible == reserved + free`;
* any protected frame reported free;
* a page-table walk that fails or visits more than 4096 tables.

Each prints a `FATAL` line naming the reason and halts. The smoke harness treats
`FATAL` as a forbidden marker and also requires the test exit status, so a boot
that fails closed cannot be mistaken for a pass.

## What still depends on Limine

* **CR3 and the mappings.** The bitmap is written through the HHDM; the object
  checks read the active tables. Both are Limine's (`CR3 = 0xdcfa000`).
* **The memory map.** Every eligibility decision is the bootloader's
  classification. M1B does not reclaim `bootloader-reclaimable`, so the boot
  stack, the page tables and the bootloader's own data stay out of the free set
  by classification, not by a reservation.
* **Kernel placement.** The kernel image entry (`kernel-and-modules`, 100 KiB,
  25 frames) covers the GDT, TSS, IDT and IST. If a future build pushes `.bss`
  past that entry, the object check fails the boot instead of handing the frame
  out.
* **The direct map.** Without the HHDM offset there is no allocator at all.

## Limits and what is not done

* One managed window starting at 0, capped at 4 GiB; usable memory above the cap
  is refused, not described.
* The first 1 MiB is reserved, not available for general allocation. No AP start
  trampoline exists yet.
* Bootloader and ACPI reclaimable memory is not reclaimed.
* No guard page, no heap, no page tables of this kernel (M1C).
* Single core, interrupts disabled, one guard, no lock. The guard makes a nested
  call fail closed; it does not make the allocator safe to call from another
  core.
* No fragmentation policy: first fit from a hint, physical addresses only.
* The bitmap is placed at the first eligible run above 1 MiB (`0x100000` here).
  That is legal and verified, but it is not a long-term placement policy.
* No NUMA, no memory hotplug, no statistics API beyond the boot report.

## Corrections after review (2026-12-14)

These lines were wrong when this record was first written and are corrected
here, not rewritten silently:

1. **Framebuffer wording.** The text said "the 4 GiB framebuffer at
   `0x80000000`". `0x80000000` is 2 GiB, and the framebuffer entry is 4000 KiB
   (1000 frames). The sentence now names the entry and its real size.
2. **Counts.** The table, the exclusion table, and the verification table were
   captured before frame 0 and the low 1 MiB became a reservation and before the
   bitmaps moved above 1 MiB. They now show 51769/163/51606 at 256 MiB and
   117305/167/117138 at 512 MiB, the 25-frame kernel image, and 49,778,688 B of
   bootloader-reclaimable memory.
3. **Bitmap placement.** The old text placed the bitmaps at `0x0`/`0x2000`.
   They are now at `0x100000` (and `0x102000` or `0x104000`), and low memory is
   an explicit reservation.
4. **Test coverage.** The record now lists the frame-zero fixture, the
   re-entry probe, and the full allocation sweep that were added with the
   aliasing and low-memory fixes.
