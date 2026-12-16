# Milestone 1G: kernel heap

Status: implemented, verified, and committed. M1 is complete.

M1G gives the kernel a heap so the Rust `alloc` crate (`Box`, `Vec`, `String`,
`format!`) works. The allocator is written in this repository and links no
external crate. It starts from the M1B frame allocator and M1C page tables,
keeps the single-core/interrupt rules of M1D and M1E, and adds no scheduler or
user-space allocation.

## What changed

| file | change |
| --- | --- |
| `kernel/src/heap.rs` | new: window, guard, size-class/page allocator, critical section, interrupt-context refusal, test-only poison, statistics |
| `kernel/src/arch/x86_64/cpu.rs` | `read_rflags`, `restore_interrupts`, `invlpg` |
| `kernel/src/arch/x86_64/paging.rs` | `map_active_4k` for on-demand heap pages; heap guard proved absent in the builder and active root |
| `kernel/src/memory/frames.rs` | owned-frame allowance raised to 4608 for heap pages, page tables and the stack |
| `kernel/src/main.rs` | `extern crate alloc`, `mod heap`, global allocator, `heap::init`, heap stats at BOOT COMPLETE, M1G test dispatch |
| `kernel/src/timer.rs` | marks interrupt context around IRQ dispatch; timer-handler negative-control allocation |
| `kernel/src/arch/x86_64/exceptions.rs` | marks interrupt context at exception dispatch |
| `kernel/src/m1g_tests.rs` | new: functional/exhaustion gate and three negative-control images |
| `kernel/src/arch/x86_64/mod.rs`, `kernel/Cargo.toml` | heap exit status 53 and four M1G test features |
| `scripts/build.sh`, `scripts/heap_test.py` | heap image flags and assertions |
| `scripts/resources.py`, `scripts/test.sh` | heap figures in the resource report and M1G gates |
| `docs/...`, `README.md` | design, commands, limits, and status |

## Heap window

The heap has one fixed higher-half virtual window. No other object may use
these pages. The M1C builder walks the guard and proves it absent, and `heap::init`
walks the guard and all 4096 heap pages through the active root before the heap
is published and before any interrupt is enabled.

| virtual range | bytes | use |
| --- | --- | --- |
| `0xffff_ffff_afff_f000..0xffff_ffff_b000_0000` | 4096 | guard, never mapped |
| `0xffff_ffff_b000_0000..0xffff_ffff_b100_0000` | 16 MiB | heap window, 4096 pages, mapped RW NX on demand |

The window is the hard cap: at most 4096 heap pages (16 MiB). It sits above the
kernel stack (`0xffffffff90000000`) and the APIC window (`0xffffffffa0000000`),
in the higher half reserved for kernel memory in `docs/process-model.md`.

Pages are mapped on demand with `paging::map_active_4k` from M1B frames, RW NX.
Every heap frame is claimed with `frames::claim_frame`, so the M1B allocator
cannot hand it out again. Intermediate page-table frames needed by a heap
mapping are also allocated and claimed there. M1G does **not** return heap pages
to the frame allocator: a page stays mapped and is reused inside the heap.

Normal boot does no heap allocation, so the BOOT COMPLETE line and resource
report show `heap-mapped-bytes=0 heap-in-use-bytes=0`.

## Allocation policy

- Small allocations (size at most 2 KiB and alignment at most 2 KiB) use eight
  power-of-two size classes from 16 bytes to 2048 bytes. The class is
  `max(16, size, align)` rounded up to a power of two. A page assigned to a
  class becomes a slab page divided into blocks of that class and stays with the
  class; free blocks are tracked in a 256-bit bitmap per page. Every returned
  block is naturally aligned to the requested alignment.
- Larger allocations, and any allocation whose alignment is 4096, use whole
  pages: `ceil(size / 4096)` consecutive virtual page slots, each mapped to its
  own frame. Page-aligned virtual addresses satisfy every alignment up to 4096.
- Alignment above 4096 is refused cleanly: `GlobalAlloc::alloc` returns null
  and changes no allocator state. A size above the 16 MiB cap returns null
  without mapping pages, counts the refusal, and prints a clear
  `FORGEFRAME: heap out of memory: allocation size=... align=... returned
  null ...` line.
- `heap-in-use-bytes` counts reserved bytes: block bytes for live small
  allocations and page bytes for live whole-page allocations. It returns to its
  starting value when everything is freed.

## Interrupts, critical section, and single-core safety

Every allocator entry checks an atomic `IN_INTERRUPT` flag first. The IRQ
dispatch (`forgeframe_irq_dispatch`) and exception dispatch
(`forgeframe_exception_dispatch`) set it on entry; the IRQ path clears it on
return. An allocation or free attempted with the flag set prints a clear
`FATAL` line naming the interrupt context and stops the CPU (fail closed). It
never takes the allocator lock or changes heap state in a handler. Normal timer
handlers still allocate nothing and print nothing.

The allocator state is protected by a short critical section in every public
entry (`init`, `stats`, alloc, dealloc): save RFLAGS, execute `cli`, update
state (including frame allocation and page-table mapping for a new page), then
restore the saved interrupt flag. Compiler fences on both sides of the
`cli`/restore pair stop the compiler moving heap accesses across the section.
On one CPU, `IF=0` stops the timer interrupt, and SMP is out of scope, so there
is no second execution context that can see or modify half-updated heap
metadata. No spin lock can deadlock behind an interrupted allocator call.
Normal serial reports (init, test summaries, out-of-memory report) run outside
the section; fatal diagnostics on impossible allocator state or poison
corruption print while interrupts are disabled on the halt path. NMI is not
maskable, but the NMI path allocates nothing and an attempted allocation there
is refused by the interrupt-context check.

## Poison checking (test builds only)

With `qemu-test-exit` (every test image), freed slab blocks and freed page
ranges are filled with `0xA5`. On reuse the allocator verifies every byte of the
poison before returning the memory; a changed byte prints
`FORGEFRAME: FATAL: heap use-after-free detected`, with address, offset, span
and expected/found bytes, then halts. Fresh pages are zeroed in hardware builds
and poisoned in test builds; hardware builds compile out the poison writes and
checks.

## Out of memory

Physical-frame exhaustion, a full cap, a layout larger than 16 MiB, a full
slab page list, or a missing direct map returns a null pointer; the allocator
never corrupts memory, never resets, and counts the refusal. After releasing
the critical section it prints a heap-specific report:
`FORGEFRAME: heap out of memory: allocation size=... align=... returned null
cap-bytes=16777216 mapped-bytes=... in-use-bytes=... oom-refusals=...`. When
`Box`, `Vec`, `String`, or `format!` gets a null from the global allocator,
Rust's stable alloc error path then raises the kernel panic handler. It prints
`FORGEFRAME: PANIC` and `FORGEFRAME: panic message=memory allocation of N bytes
failed` over serial, then halts without resetting. No unstable
`#[alloc_error_handler]` is required. If a multi-page allocation fails partway
through mapping, earlier pages stay mapped, claimed, and free for reuse;
`in-use-bytes` does not change, but `mapped-bytes` can grow.

## Tests and real output

`scripts/heap_test.py --kind functional` boots `m1g-heap-test` (exit status 53)
and checks the kernel log. The image exercises `Box`, `Vec` growth (2048
`u64`), `String`/`format!`, a separate real global-allocator pass where `Box`,
`Vec` growth and `String` values go through `core::hint::black_box`, with a
stats line after each step proving in-use bytes rose and a final line proving
they returned to the starting value, eight size classes with 8 cycles of 64 allocated
blocks including reuse, whole-page allocations (2049, 4096, 8192, 65536 and
1 MiB) with page-walker RW NX checks, all alignments 1..4096, clean refusal at
alignment 8192 with unchanged state, a 16 MiB + 1 byte layout refused with a
clear heap out-of-memory report and unchanged mapped/in-use bytes, the guard
page through the page walker, and in-use returning to its starting zero.

Exhaustion allocates whole pages until the 16 MiB cap returns null, frees every
one, verifies in-use returns to zero and that a page and `Box::new` work again.

Raw refusal, poison and exhaustion loops call the global allocator's methods
directly. Rust's `GlobalAlloc` contract lets the optimizer assume global
allocation is infallible and eliminate unused global allocations; direct calls
keep those test paths observable. `Box`, `Vec`, `String` and `format!` still use
the normal `alloc` crate path.

256 MiB heap excerpt:

```
FORGEFRAME: m1g heap init base=0xffffffffb0000000 end=0xffffffffb1000000 cap-bytes=16777216 cap-pages=4096 guard=0xffffffffaffff000..0xffffffffb0000000 guard-walked=yes guard-present=no window-absent=yes page-size=4096 permissions=rw-nx small-classes=16..2048 large=whole-pages max-alignment=4096 refuse-above=4096 poison=on
FORGEFRAME: m1g heap guard=0xffffffffaffff000..0xffffffffb0000000 walked=yes present=no source=page-walker
FORGEFRAME: m1g heap ready mapped-bytes=0 in-use-bytes=0 source=m1g-heap
FORGEFRAME: heap out of memory: allocation size=16777217 align=16 returned null cap-bytes=16777216 mapped-bytes=1314816 in-use-bytes=0 oom-refusals=1
FORGEFRAME: m1g heap alignments count=13 range=1..4096 refused-alignment=8192 null=yes state-unchanged=yes refused-over-cap=yes
FORGEFRAME: m1g heap functional PASS checks=10369/10369 start-in-use-bytes=0 end-in-use-bytes=0 mapped-bytes=1314816 slab-pages=65 alloc-calls=6181 dealloc-calls=6181 guard-present=no
FORGEFRAME: heap out of memory: allocation size=4096 align=4096 returned null cap-bytes=16777216 mapped-bytes=16777216 in-use-bytes=16510976 oom-refusals=2
FORGEFRAME: m1g heap exhaustion null-returned=yes allocated-large-pages=4031 cap-pages=4096 cap-bytes=16777216 mapped-bytes=16777216 in-use-bytes=16510976 oom-refusals=2
FORGEFRAME: m1g heap exhaustion PASS null=yes freed-large-pages=4031 recovered=yes end-in-use-bytes=0 mapped-bytes=16777216 large-pages-live=0
FORGEFRAME: M1G HEAP PASS start-in-use-bytes=0 end-in-use-bytes=0 mapped-bytes=16777216 checks=10374/10374 guard-present=no poison=yes alignments=1..4096 exhausted-large-pages=4031 recovered=yes
```

The 4031 large pages plus the 65 slab pages that the functional checks keep
assigned add up to the 4096 mapped pages (16 MiB). After the large pages are
freed, `heap-in-use-bytes` is zero while all pages stay mapped, as designed.

Negative controls (each stops early with a clear line; none time out):

```
FORGEFRAME: m1g interrupt-alloc control begin arm=yes target=timer-handler
FORGEFRAME: FATAL: heap allocation refused reason=interrupt-context context=interrupt-handler size=16 align=16 (interrupt handlers never allocate or free)
```

```
FORGEFRAME: m1g use-after-free control wrote-freed-block address=0xffffffffb0000000 offset=7
FORGEFRAME: FATAL: heap use-after-free detected reason=poison-corrupted address=0xffffffffb0000000 offset=7 span-bytes=32 expected=0xa5 found=0x22 check=slab-block (freed memory was modified before reuse)
```

```
FORGEFRAME: heap out of memory: allocation size=4096 align=4096 returned null cap-bytes=16777216 mapped-bytes=16777216 in-use-bytes=16777216 oom-refusals=1
FORGEFRAME: m1g oom panic control heap-full pages=4096 trigger=Box::new
FORGEFRAME: heap out of memory: allocation size=1 align=1 returned null cap-bytes=16777216 mapped-bytes=16777216 in-use-bytes=16777216 oom-refusals=2
FORGEFRAME: PANIC
FORGEFRAME: panic message=memory allocation of 1 bytes failed
```

## Gates and resource report

`scripts/test.sh` runs the functional heap image at 256 MiB and 512 MiB and the
three negative controls. All existing gates still run at 256 MiB and 512 MiB,
including the M1D x2APIC transition on `-cpu max`. Final suite log:
`build/logs/m1g-gate-final.log` (exit 0, no compiler warnings).

| gate | 256 MiB | 512 MiB |
| --- | --- | --- |
| M0 smoke + negative control | PASS | PASS |
| M1A/M1C exception tests (eight kinds) | PASS | PASS |
| M1B frame allocator | PASS | PASS |
| M1D PIC timer + masked control + x2APIC `-cpu max` | PASS | PASS |
| M1E APIC timer + masked control | PASS | PASS |
| M1F stack overflow + negative controls | PASS | - |
| M1F deep legal stack load | PASS | PASS |
| M1G heap functional + exhaustion + recovery | PASS | PASS |
| M1G interrupt-context allocation negative control | PASS (FATAL, 3.9 s, not timeout) | - |
| M1G use-after-free poison negative control | PASS (FATAL, 3.9 s, not timeout) | - |
| M1G out-of-memory panic at the cap | PASS (PANIC, 3.9 s, not timeout) | - |

Resource report at 256 MiB (`build/logs/resources.txt`, non-gating):

| field | value |
| --- | --- |
| `kernel-elf-bytes` (test build) | 1644776 |
| `kernel-elf-stripped-release-bytes` (release build) | 103304 |
| `boot-image-bytes` | 34603008 |
| `esp-files-bytes` | 2050921 |
| `frames-allocated-at-boot-complete` | 45 |
| `frames-free` / `frames-total` | 51403 / 56446 |
| `heap-mapped-bytes` | 0 |
| `heap-in-use-bytes` | 0 |

The roughly 184 KiB heap metadata structure is kept in `.bss` (its `NO_PAGE`
free-list sentinels are written in `heap::init`), so it does not inflate the
kernel ELF; the stripped release ELF is 103304 bytes. The page-table count is
29 (one more than M1F's 28, so 45 frames allocated at boot instead of 44); the
heap claims no frames until the first allocation.

## Limits

- Heap pages are never returned to the frame allocator. A slab page stays with
  its size class for the heap's lifetime, freed whole pages stay mapped for
  reuse, and a failed multi-page mapping can leave earlier pages mapped and
  free for reuse (mapped bytes can grow while a null is returned). The
  mapped-bytes figure does not shrink after the first use.
- The cap is a fixed 16 MiB window. There is no growth beyond it and no
  compaction.
- One CPU only: the critical section relies on disabling interrupts on the
  single core. SMP, per-CPU caches, user-space allocation, and x2APIC are out of
  scope for M1G.
- Allocation and free from interrupt or exception context are refused with a
  diagnostic stop, not supported.
- Out-of-memory is a panic stop, not a recoverable failure path.
- No scheduler or user mode yet.
