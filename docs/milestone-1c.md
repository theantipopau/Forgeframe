# Milestone 1C verification record: kernel-owned page tables

Date: 2026-12-14. Host: Windows 11 x86_64, Git Bash. Guest: QEMU 10.2.0 (TCG),
OVMF `edk2-stable202611-r1`, one vCPU, **256 MiB and 512 MiB**. No physical
hardware was used.

Scope: build page tables from M1B frames, verify them, switch `CR3`, and enforce
section permissions with `NX` and `CR0.WP`. There is no heap, timer, scheduler,
user mode, filesystem, or app port. This slice is left **uncommitted** for
review and is not pushed.

## What changed

| File | Purpose |
| --- | --- |
| `kernel/src/arch/x86_64/paging.rs` | page-table builder, 4 KiB and 2 MiB mappings, section/HHDM/framebuffer/boot-stack maps, verification, `CR3` switch |
| `kernel/src/arch/x86_64/cpu.rs` | `CR0`/`CR3` writes, `rdmsr`/`wrmsr`, CPUID NX check, NX and WP enable with read-back |
| `kernel/src/arch/x86_64/gdt.rs` | IST moved to its own page-aligned `.ist_stack` section, guard accessor, layout check |
| `kernel/linker.ld` | page-aligned section symbols and the linker-reserved IST guard page |
| `kernel/src/m1c_tests.rs` | three fault images: `.rodata` write, `.data` execute, IST guard write |
| `kernel/src/memory/frames.rs` | kernel-owned frame claim, so `free` rejects a live page-table frame |
| `kernel/src/main.rs`, `kernel/Cargo.toml` | one-shot `install_kernel_tables` call and the four test features |
| `scripts/build.sh`, `scripts/exception_test.py`, `scripts/test.sh` | new images, per-kind assertions, 512 MiB runs, M1C negative controls |
| `scripts/frame_test.py` | counts relative to the page tables M1C allocates; switched-`CR3` checks |

The M1B allocator is unchanged in behaviour except that its test now runs on the
new tables and treats the 25 page-table frames as the baseline allocation.

## CPU state before the switch

```
FORGEFRAME: m1c cpu nx-supported=yes efer-nxe=yes cr0-wp=yes
```

`CPUID.80000001H:EDX[20]` reports NX. `EFER.NXE` (MSR `0xC0000080`, bit 11) and
`CR0.WP` (bit 16) are written only after that check, then read back. If either
read-back failed, the boot would print `FATAL` and halt without touching `CR3`.

## IST stack and guard page

The stack is now a 16 KiB `.ist_stack` input section with `repr(align(4096))`.
The linker places it at `__ist_stack_start`, reserves one page before it
(`__ist_guard_start`), and aligns the end. No input section is placed in the
guard.

```
FORGEFRAME: ist stack base=0xffffffff80013000 top=0xffffffff80017000 bytes=16384 aligned16=yes aligned4096=yes guard=0xffffffff80012000 guard-bytes=4096 layout=ok
FORGEFRAME: m1c guard virt=0xffffffff80015000 bytes=4096 walked=yes present=no source=linker-hole
```

The exact addresses move with the image. The new page tables map the `.bss`
range page by page and **skip** the guard page, so the walker reports it
walked and not present. Because the page is not mapped, no object can live
there: any access faults, which is exactly what the guard test proves.

The TSS `ist[0]` entry is written from `ist_top()`, so moving the stack updated
`ist1` with no other change. All M1A gates, including the #DF IST-containment
gate, still pass.

## Mappings

| Range | Permissions | Page size |
| --- | --- | --- |
| `.limine_requests` | read + write, NX | 4 KiB |
| `.text` | read + execute | 4 KiB |
| `.rodata` | read only, NX | 4 KiB |
| `.data`, `.bss` (guard skipped) | read + write, NX | 4 KiB |
| HHDM `[0, managed_end)` | read + write, NX | 2 MiB |
| HHDM chunk holding the kernel image | 4 KiB pages; kernel image **absent** | 4 KiB |
| Framebuffer, 1000 frames | read + write, NX, uncached | 4 KiB |
| Boot stack window (512 KiB) | read + write, NX | 4 KiB |
| Bootloader-reclaimable data | read + write, NX | 4 KiB |
| IST guard | **not present** | — |

Section ranges come from linker symbols (`__kernel_start`, `__text_start`,
`__text_end`, `__rodata_start`, `__rodata_end`, `__data_start`, `__data_end`,
`__bss_start`, `__bss_end`, `__ist_guard_start`), not hard-coded addresses. Each
kernel page is translated through the old tables before it is mapped, so a
non-contiguous load would fail the boot instead of guessing a slide.

The framebuffer is mapped **uncached** (`PCD` and `PWT`, the UC- memory type).
M1C does not program `IA32_PAT`, so write-combining is not claimed. A later
slice can set PAT entry 4 and switch to WC without changing the mapping shape.

The direct map covers every managed frame, so the allocator bitmaps, all page
tables, all allocated frames, and the boot stack stay reachable through the
HHDM. The framebuffer sits at 2 GiB and is outside that range, so it has its own
mapping at the address Limine reported.

### The direct map is not a writable alias of the kernel image

The kernel image is also physical memory, so a flat read-write direct map would
let a write through `hhdm + phys` bypass the read-only `.rodata` mapping. M1C
leaves every page of the kernel image physical range out of the direct map:

```
FORGEFRAME: m1c hhdm-kernel-hole phys=0xbc12000..0xbc2c000 pages=26 present=no
```

The chunk that contains the image is mapped with 4 KiB pages so the rest of the
chunk stays mapped; every kernel page is verified absent. A dedicated image
(`m1c-hhdm-test`) then writes through the alias of a real `.rodata` object and
must fault with `present=0`, `write=1`, `CR2 = hhdm + physical`.

## Boot stack

M1C maps the page after the current `RSP` and the full 512 KiB below it, and
checks the whole containing `bootloader-reclaimable` entry:

```
FORGEFRAME: m1c boot-stack rsp=0xffff80000bc0d600 window=0xbb8e000..0xbc0e000 frames=128 free=0 entry=0xbb6c000..0xbc12000 entry-free=0 reclaim=forbidden-while-in-use
```

`free=0` and `entry-free=0` mean no frame the kernel is running on can be
returned by the allocator. Bootloader-reclaimable memory must not be reclaimed
while this stack is in use; M1C maps it but never frees it.

## Frame ownership

Allocation alone only marks a frame used; `free` would still accept its address.
M1C therefore **claims** every frame it uses for a page table:

* `claim_frame` checks that the frame is currently allocated, then appends it to
a fixed kernel-owned list (160 entries).
* `free_frame` checks that list first and returns `Owned` for a claimed frame.
* The list is append-only, single-core, and guarded by the same no-reentry rule
as the allocator. Claiming twice is accepted.

This is why the M1B sweep now attempts to free every frame instead of skipping a
test-only page-table list: the refusal is the property under test. If a table
frame were still free, the claim would have failed and the boot would stop.

## Switch and verification

The builder verifies every page through the new root **before** the switch. The
old `CR3` is kept until then; a read-back mismatch restores it and fails closed.

| RAM | old CR3 | new CR3 | table frames | mapped pages |
| --- | --- | --- | --- | --- |
| 256 MiB | `0xdcfa000` | `0x104000` | 26 | 9078 |
| 512 MiB | `0x1dcfa000` | `0x108000` | 26 | 9206 |

```
FORGEFRAME: m1c cr3 old=0xdcfa000 new=0x104000 switching=yes
FORGEFRAME: m1c CR3 SWITCHED old=0xdcfa000 new=0x104000 sections=5 hhdm=yes framebuffer=yes boot-stack=yes guard=yes
FORGEFRAME: m1c page tables active (kernel-owned, NX and WP on)
FORGEFRAME: BOOT COMPLETE
```

After the switch the walker re-checks each section (including
`.limine_requests`), the direct map, the first and last framebuffer and boot-stack
pages, the guard, the kernel-image hole, and the active `CR3` through the new
tables. The frame allocator reports the 26 table frames as allocated and
kernel-owned. The M1B sweep allocates every free frame, then offers every frame
to `free`: every ordinary frame is freed and every table frame is refused with
`Owned` (`protected=26`), so the test cannot free the tables it runs on.

## New fault gates

Each image boots normally through the switch, then makes one real access.

| Image | Access | Expected | Observed |
| --- | --- | --- | --- |
| `rodata` | write to a `.rodata` byte | #PF, error `0x3` (present+write), CR2 = target | `cr2=0xffffffff8000fb9a`, `present=1 write=1` |
| `exec` | call a function in `.data` | #PF, error `0x11` (present+fetch), CR2 = target | `cr2=0xffffffff800110e0`, `present=1 fetch=1` |
| `guard` | write to the IST guard page | #PF, error `0x2` (write, not present), CR2 inside the guard | `cr2=0xffffffff80014000`, `present=0 write=1` |
| `hhdm` | write through `hhdm + phys` of a `.rodata` page | #PF, error `0x2`, CR2 equals the alias | `cr2=0xffff80000bc22f20`, `present=0 write=1` |

The `.rodata` test only faults when `CR0.WP` is effective; the `.data` test only
faults when `NX` is effective; the HHDM test only faults when the direct map
really omits the kernel image. A test whose access did not fault prints
`NOT VERIFIED` and produces no result markers, so the gate fails instead of
crediting an unenforced permission. All four run at 256 MiB and 512 MiB.

## Verification

| Gate | Status | Evidence |
| --- | --- | --- |
| Normal boot at 256 MiB | **PASS** | `BOOT COMPLETE`, exit 33 |
| Normal boot at 512 MiB | **PASS** | `BOOT COMPLETE`, exit 33 |
| Existing #PF, #GP, #DF, RSP gates on the new tables | **PASS** | `scripts/test.sh` exit 0 |
| `.rodata` write (#PF present+write) | **PASS** | 256 MiB and 512 MiB |
| `.data` execute (#PF fetch) | **PASS** | 256 MiB and 512 MiB |
| IST guard touch (#PF, CR2 inside) | **PASS** | 256 MiB and 512 MiB |
| HHDM alias of `.rodata` (#PF not present) | **PASS** | 256 MiB and 512 MiB |
| Image absent from the direct map | **PASS** | `hhdm-kernel-hole ... present=no`, 26 pages |
| Section permissions by page-table walk | **PASS** | every page of `.text`, `.rodata`, `.data`, `.bss`, plus `.limine_requests` |
| Guard not present | **PASS** | `walked=yes present=no` before and after the switch |
| Frame allocator after the switch | **PASS** | frame gate at 256 MiB and 512 MiB |
| Page-table frames allocated and owned | **PASS** | `frames=26 free=0 unowned=0`; sweep `protected=26` |
| `free` rejects a live page-table frame | **PASS** | 26 `Owned` errors, 0 table frames freed |
| Negative control: exec gate rejects rodata | **PASS** | `EXCEPTION EXEC: FAIL` |
| Negative control: guard CR2 outside the page | **PASS** | `EXCEPTION GUARD: FAIL` |
| Timeout, reset, panic, missing marker | **PASS (enforced)** | shared harness rejects each |
| Hardware | **NOT RUN** | out of scope |

## Failure modes (all fail closed)

* NX not reported by CPUID, or `EFER.NXE` / `CR0.WP` not readable after the write;
* a linker symbol range that is reversed, empty, or not mapped by Limine;
* a section page that is not 4 KiB mapped, or a conflicting mapping;
* the IST guard symbol disagreeing with the GDT layout;
* a framebuffer page Limine does not map, or a mapping conflict;
* a boot-stack frame that is free;
* a live Limine page that cannot be mapped;
* a guard page that walks as present;
* a `CR3` read-back that does not match the new root;
* any section, direct-map, or guard check that fails after the switch;
* a page-table frame still free or not claimed as kernel-owned;
* a direct-map page inside the kernel image range;
* a page-table claim failure;
* more than 160 table frames.

Each prints `FATAL` and halts (or restores the old `CR3` where possible). The
smoke harness forbids `FATAL` and requires the test exit status, so a failed
boot cannot be read as a pass.

## What still depends on Limine

* **The memory map.** Eligibility is still Limine's classification; M1C does
  not reclaim bootloader or ACPI memory.
* **The HHDM offset and the framebuffer address.** M1C reads both before the
  switch and maps the pages it needs. The response structures are mapped so the
  accessors keep working after the switch.
* **Placement.** The kernel image, boot stack, and Limine data are loaded where
  Limine put them. M1C maps those pages; it does not move them.
* **Limine's tables are left intact** (no reclaim), but they are no longer
  active after the switch.

## Limits and what is not done

* No heap, timer, scheduler, user mode, or filesystem.
* One core, interrupts disabled. No lock.
* The direct map covers managed memory only, plus the bootloader-reclaimable
  ranges and the framebuffer on demand. It is not a full physical map, and the
  kernel image is deliberately absent from it.
* The framebuffer is uncached, not write-combining.
* The boot stack has no guard page; its full 512 KiB is mapped.
* No huge-page use for the kernel image, so permissions are per 4 KiB page.
* `CR0.WP` makes supervisor writes honour read-only pages, but there is no
  read-only user/kernel split yet; that waits for M2.
