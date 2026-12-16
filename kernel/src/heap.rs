//! Milestone 1G: the kernel heap and the Rust global allocator.
//!
//! The heap gives the kernel `alloc` (`Box`, `Vec`, `String`) without any
//! external crate. It is a small allocator written here, backed by whole pages
//! taken on demand from the M1B frame allocator.
//!
//! # Virtual window
//!
//! One fixed higher-half window, documented and reserved for the heap alone:
//!
//! | virtual range | bytes | use |
//! | --- | --- | --- |
//! | `0xffff_ffff_afff_f000..0xffff_ffff_b000_0000` | 4096 | guard, never mapped |
//! | `0xffff_ffff_b000_0000..0xffff_ffff_b100_0000` | 16 MiB | heap, mapped RW NX on demand |
//!
//! The cap is the 16 MiB window itself: at most 4096 heap pages. No other
//! object may use these pages; M1C and `init` prove the guard and the whole
//! window absent through the page-table walker before the first allocation.
//! Pages are claimed with `frames::claim_frame` when mapped, so the M1B
//! allocator can never hand a heap frame out again. Returning heap pages to the
//! frame allocator is out of scope for M1G: a mapped page stays mapped and may
//! be reused inside the heap, but is never released.
//!
//! # Allocation policy
//!
//! * Small allocations, size at most 2 KiB and alignment at most 2 KiB, use
//!   power-of-two size classes from 16 bytes to 2 KiB. The class is
//!   `max(16, size, align)` rounded up to a power of two, so every block is
//!   naturally aligned to the requested alignment up to its class size. A page
//!   assigned to a class is divided into blocks of that class and stays with the
//!   class; free blocks are tracked in a 256-bit bitmap per page.
//! * Larger allocations, and any allocation whose alignment is 4 KiB, use whole
//!   pages: `ceil(size / 4096)` consecutive virtual page slots, each mapped to a
//!   frame of its own. Page-aligned virtual addresses satisfy every alignment
//!   up to 4096.
//! * Alignment above 4096 is refused cleanly: `alloc` returns null and changes
//!   no state.
//! * A size above the 16 MiB cap, running out of physical frames, or a full
//!   free page list returns null without corrupting memory, resetting, or
//!   handing out a double allocation. The allocator counts the refusal and,
//!   after releasing the critical section, prints
//!   `FORGEFRAME: heap out of memory: allocation size=... align=... returned
//!   null cap-bytes=... mapped-bytes=... in-use-bytes=... oom-refusals=...`.
//!   A null from `Box`/`Vec`/`String` then reaches the Rust alloc error handler,
//!   which raises the kernel panic: `FORGEFRAME: PANIC` and
//!   `FORGEFRAME: panic message=memory allocation of N bytes failed` over
//!   serial, then halts without a reset.
//!
//! If a multi-page allocation fails partway through mapping, the earlier pages
//! stay mapped, claimed, and free for reuse (`kind` is still free). The call
//! returns null and `in-use-bytes` does not change, but `mapped-bytes` can grow
//! because heap pages are never returned to the frame allocator.
//!
//! `heap-in-use-bytes` counts the bytes reserved by live allocations: block
//! bytes for small allocations and page bytes for whole-page allocations. It
//! returns to its starting value when every live allocation is freed.
//!
//! # Concurrency and interrupt context
//!
//! Single core. Every public allocator entry takes a short critical section:
//! it saves RFLAGS, runs `cli`, changes state, and restores the saved interrupt
//! flag. With `IF` clear the timer interrupt cannot run on this CPU, and there
//! is no other CPU (SMP is out of scope), so no second execution context can
//! observe or modify half-updated heap metadata. On a single core `cli` is
//! enough; no lock or spin can deadlock behind an interrupted allocator call.
//! The critical section is one allocator call (bookkeeping, frame allocation
//! for a new page, and the page mapping). Compiler fences on both sides of the
//! `cli`/restore pair stop the compiler from moving heap accesses across it.
//! Normal serial reports (init, test summaries, out-of-memory report) run
//! outside the section; fatal diagnostics on impossible allocator state or
//! poison corruption print on the halt path while interrupts are disabled. NMI
//! is not maskable, but the NMI path allocates nothing and never touches heap
//! state, and an attempted allocation there is refused by the interrupt-context
//! check below.
//!
//! Allocating or freeing from interrupt context is forbidden. The IRQ and
//! exception entry points set an atomic flag while they run; an allocator call
//! with that flag set prints a FATAL line naming the interrupt context and
//! stops the CPU (fail closed), instead of taking the critical section inside a
//! handler. The timer handler keeps its M1D/M1E rule: it allocates nothing and
//! prints nothing on the normal path.
//!
//! # Poison checking in test builds
//!
//! When built with `qemu-test-exit` (every test image), freed blocks and freed
//! page ranges are filled with `0xA5`. On reuse the allocator checks that the
//! poison is intact before returning the memory. A byte changed while free is a
//! use-after-free and prints `FORGEFRAME: FATAL: heap use-after-free detected`
//! with the offset and the offending byte, then halts. Hardware images compile
//! the poison fills and checks out; fresh pages are zeroed instead.

use alloc::alloc::GlobalAlloc;
use core::alloc::Layout;
use core::ptr;
use core::sync::atomic::{compiler_fence, AtomicBool, Ordering};

use crate::arch::x86_64::{cpu, halt_forever, paging};
use crate::kprintln;
use crate::limine;
use crate::memory::frames;

/// First byte of the unmapped guard page directly below the heap.
pub const HEAP_GUARD_START: u64 = 0xffff_ffff_afff_f000;
/// First byte of the heap virtual window.
pub const HEAP_BASE: u64 = 0xffff_ffff_b000_0000;
/// Hard cap on the heap window: 16 MiB.
pub const HEAP_CAP_BYTES: u64 = 16 * 1024 * 1024;
/// One heap page.
pub const HEAP_PAGE_BYTES: usize = 4096;
/// Maximum number of heap pages (the cap divided by the page size).
pub const HEAP_CAP_PAGES: usize = (HEAP_CAP_BYTES as usize) / HEAP_PAGE_BYTES;
/// One past the last byte of the heap window.
pub const HEAP_END: u64 = HEAP_BASE + HEAP_CAP_BYTES;

const PAGE_SIZE: usize = HEAP_PAGE_BYTES;
const SMALL_MIN: usize = 16;
const SMALL_MAX: usize = 2048;
const SMALL_CLASSES: usize = 8;
const MAX_BLOCKS_PER_PAGE: usize = PAGE_SIZE / SMALL_MIN;
const BLOCK_WORDS: usize = MAX_BLOCKS_PER_PAGE / 64;
const NO_PAGE: u16 = u16::MAX;
const PAGE_FREE: u8 = 0;
const PAGE_SLAB: u8 = 1;
const PAGE_LARGE: u8 = 2;
const MAX_ALIGNMENT: usize = 4096;
#[cfg(feature = "qemu-test-exit")]
const POISON: u8 = 0xA5;

const _: () = {
    assert!(HEAP_GUARD_START + PAGE_SIZE as u64 == HEAP_BASE);
    assert!(HEAP_BASE % PAGE_SIZE as u64 == 0);
    assert!(HEAP_CAP_BYTES == (HEAP_CAP_PAGES * PAGE_SIZE) as u64);
    assert!(SMALL_CLASSES == 8);
    assert!(MAX_BLOCKS_PER_PAGE == 256);
    assert!(BLOCK_WORDS == 4);
};

/// True when `address` is inside the heap virtual window.
pub fn contains(address: u64) -> bool {
    address >= HEAP_BASE && address < HEAP_END
}

/// How one layout is served.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Route {
    Small(usize),
    Large(usize),
    RefuseAlignment,
    RefuseSize,
}

fn class_size(class: usize) -> usize {
    SMALL_MIN << class
}

fn blocks_per_page(class: usize) -> usize {
    PAGE_SIZE / class_size(class)
}

fn route(layout: Layout) -> Route {
    let size = layout.size();
    let align = layout.align();
    if align == 0 || !align.is_power_of_two() || align > MAX_ALIGNMENT {
        return Route::RefuseAlignment;
    }
    if size <= SMALL_MAX && align <= SMALL_MAX {
        let requested = size.max(align).max(SMALL_MIN);
        let rounded = requested.next_power_of_two();
        if rounded <= SMALL_MAX {
            let class = (rounded.trailing_zeros() - SMALL_MIN.trailing_zeros()) as usize;
            return Route::Small(class);
        }
    }
    let bytes = size.max(1);
    let Some(total) = bytes.checked_add(PAGE_SIZE - 1) else {
        return Route::RefuseSize;
    };
    let pages = total / PAGE_SIZE;
    if pages == 0 || pages > HEAP_CAP_PAGES {
        return Route::RefuseSize;
    }
    Route::Large(pages)
}

struct HeapState {
    initialized: bool,
    phys: [u64; HEAP_CAP_PAGES],
    kind: [u8; HEAP_CAP_PAGES],
    class: [u8; HEAP_CAP_PAGES],
    used: [u16; HEAP_CAP_PAGES],
    bits: [[u64; BLOCK_WORDS]; HEAP_CAP_PAGES],
    next: [u16; HEAP_CAP_PAGES],
    head: [u16; SMALL_CLASSES],
    mapped_pages: u64,
    in_use_bytes: u64,
    slab_pages: u64,
    large_pages_live: u64,
    alloc_calls: u64,
    dealloc_calls: u64,
    oom_refusals: u64,
}

// All-zero initial values keep this roughly 184 KiB structure in `.bss`
// instead of bloating the kernel ELF in `.data`. `init` fills the free-list
// sentinels (`NO_PAGE`) before marking the heap ready.
static mut HEAP: HeapState = HeapState {
    initialized: false,
    phys: [0; HEAP_CAP_PAGES],
    kind: [PAGE_FREE; HEAP_CAP_PAGES],
    class: [0; HEAP_CAP_PAGES],
    used: [0; HEAP_CAP_PAGES],
    bits: [[0; BLOCK_WORDS]; HEAP_CAP_PAGES],
    next: [0; HEAP_CAP_PAGES],
    head: [0; SMALL_CLASSES],
    mapped_pages: 0,
    in_use_bytes: 0,
    slab_pages: 0,
    large_pages_live: 0,
    alloc_calls: 0,
    dealloc_calls: 0,
    oom_refusals: 0,
};

/// A snapshot of the heap counters, in bytes and pages.
#[derive(Clone, Copy)]
#[cfg_attr(not(feature = "m1g-heap-test"), allow(dead_code))]
pub struct HeapStats {
    pub ready: bool,
    pub mapped_bytes: u64,
    pub in_use_bytes: u64,
    pub slab_pages: u64,
    pub large_pages_live: u64,
    pub alloc_calls: u64,
    pub dealloc_calls: u64,
    pub oom_refusals: u64,
    pub poison_enabled: bool,
}

// ---------------------------------------------------------------------------
// Interrupt context and critical section.
// ---------------------------------------------------------------------------

static IN_INTERRUPT: AtomicBool = AtomicBool::new(false);

/// Mark that the CPU is executing in an interrupt or exception handler.
pub fn enter_interrupt_context() {
    IN_INTERRUPT.store(true, Ordering::SeqCst);
}

/// Mark the end of a returning interrupt handler.
pub fn leave_interrupt_context() {
    IN_INTERRUPT.store(false, Ordering::SeqCst);
}

fn inside_interrupt_context() -> bool {
    IN_INTERRUPT.load(Ordering::SeqCst)
}

/// Read-only interrupt-context state for evidence logs (reaping must observe
/// this as false). Used by the M2C scheduler gate; earlier images never reap.
#[cfg_attr(not(feature = "m2c-gate-test"), allow(dead_code))]
pub fn in_interrupt_context() -> bool {
    inside_interrupt_context()
}

fn refuse_interrupt(operation: &'static str, size: usize, align: usize) -> ! {
    kprintln!(
        "FORGEFRAME: FATAL: heap {} refused reason=interrupt-context context=interrupt-handler size={} align={} (interrupt handlers never allocate or free)",
        operation,
        size,
        align
    );
    halt_forever()
}

/// Save RFLAGS and disable maskable interrupts for one allocator operation.
fn lock() -> u64 {
    let flags = cpu::read_rflags();
    compiler_fence(Ordering::SeqCst);
    cpu::disable_interrupts();
    compiler_fence(Ordering::SeqCst);
    flags
}

/// Restore the interrupt flag saved by [`lock`].
fn unlock(flags: u64) {
    compiler_fence(Ordering::SeqCst);
    cpu::restore_interrupts(flags);
    compiler_fence(Ordering::SeqCst);
}

fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}

fn poison_enabled() -> bool {
    cfg!(feature = "qemu-test-exit")
}

#[cfg(feature = "qemu-test-exit")]
fn initialise_memory(address: u64, len: usize) {
    // SAFETY: `address` is a mapped heap page owned by the allocator for `len`
    // bytes, and the critical section excludes the timer interrupt.
    unsafe { ptr::write_bytes(address as *mut u8, POISON, len) };
}

#[cfg(not(feature = "qemu-test-exit"))]
fn initialise_memory(address: u64, len: usize) {
    // SAFETY: as above; hardware builds zero fresh heap memory.
    unsafe { ptr::write_bytes(address as *mut u8, 0, len) };
}

#[cfg(feature = "qemu-test-exit")]
fn check_poison(address: u64, len: usize, what: &'static str) {
    let base = address as *const u8;
    let mut index = 0usize;
    while index < len {
        // SAFETY: the range is mapped heap memory owned by the allocator.
        let byte = unsafe { ptr::read_volatile(base.add(index)) };
        if byte != POISON {
            kprintln!(
                "FORGEFRAME: FATAL: heap use-after-free detected reason=poison-corrupted address=0x{:016x} offset={} span-bytes={} expected=0x{:02x} found=0x{:02x} check={} (freed memory was modified before reuse)",
                address,
                index,
                len,
                POISON,
                byte,
                what
            );
            halt_forever();
        }
        index += 1;
    }
}

#[cfg(not(feature = "qemu-test-exit"))]
fn check_poison(_address: u64, _len: usize, _what: &'static str) {}

#[cfg(feature = "qemu-test-exit")]
fn poison_freed(address: u64, len: usize) {
    // SAFETY: the block or page range is owned by the allocator and just freed.
    unsafe { ptr::write_bytes(address as *mut u8, POISON, len) };
}

#[cfg(not(feature = "qemu-test-exit"))]
fn poison_freed(_address: u64, _len: usize) {}

fn invalid_free(pointer: u64, why: &'static str) -> ! {
    kprintln!(
        "FORGEFRAME: FATAL: heap invalid free pointer=0x{:016x} reason={} (kernel stopped to protect the heap)",
        pointer,
        why
    );
    halt_forever()
}

// ---------------------------------------------------------------------------
// Heap state operations. All run inside the `lock` critical section.
// ---------------------------------------------------------------------------

impl HeapState {
    fn find_free_page(&self) -> Option<usize> {
        (0..HEAP_CAP_PAGES).find(|index| self.kind[*index] == PAGE_FREE)
    }

    fn find_free_run(&self, pages: usize) -> Option<usize> {
        if pages == 0 || pages > HEAP_CAP_PAGES {
            return None;
        }
        let mut run = 0usize;
        let mut first = 0usize;
        for index in 0..HEAP_CAP_PAGES {
            if self.kind[index] == PAGE_FREE {
                if run == 0 {
                    first = index;
                }
                run += 1;
                if run == pages {
                    return Some(first);
                }
            } else {
                run = 0;
            }
        }
        None
    }

    /// Map a heap page slot to a frame on first use. Returns false when the
    /// frame allocator or a page-table allocation fails; the caller returns a
    /// null allocation and no heap slot is marked in use.
    fn ensure_page_mapped(&mut self, index: usize, hhdm: u64) -> bool {
        if self.phys[index] != 0 {
            return true;
        }
        let Some(frame) = frames::alloc_frame() else {
            return false;
        };
        let virt = HEAP_BASE + (index as u64) * (PAGE_SIZE as u64);
        if !paging::map_active_4k(virt, frame, paging::Permissions::read_write(), hhdm) {
            // The frame is still allocated and not yet claimed, so give it back.
            let _ = frames::free_frame(frame);
            return false;
        }
        if !frames::claim_frame(frame) {
            kprintln!(
                "FORGEFRAME: FATAL: m1g heap could not claim mapped frame 0x{:x} as kernel-owned",
                frame
            );
            halt_forever();
        }
        self.phys[index] = frame;
        self.mapped_pages += 1;
        initialise_memory(virt, PAGE_SIZE);
        true
    }

    fn alloc_small(&mut self, class: usize, hhdm: u64) -> Option<*mut u8> {
        let size = class_size(class);
        let blocks = blocks_per_page(class);

        let mut cursor = self.head[class];
        while cursor != NO_PAGE {
            let page = cursor as usize;
            if (self.used[page] as usize) < blocks {
                let mut block = 0usize;
                while block < blocks {
                    let word = block / 64;
                    let bit = block % 64;
                    let mask = 1u64 << bit;
                    if self.bits[page][word] & mask == 0 {
                        let address = HEAP_BASE
                            + (page as u64) * (PAGE_SIZE as u64)
                            + (block * size) as u64;
                        check_poison(address, size, "slab-block");
                        self.bits[page][word] |= mask;
                        self.used[page] += 1;
                        self.in_use_bytes += size as u64;
                        self.alloc_calls += 1;
                        return Some(address as *mut u8);
                    }
                    block += 1;
                }
            }
            cursor = self.next[page];
        }

        // No free block in the class: take a free page slot and give it to the
        // class. Slab pages stay with their class for the heap's lifetime.
        let page = self.find_free_page()?;
        let page_address = HEAP_BASE + (page as u64) * (PAGE_SIZE as u64);
        if self.phys[page] != 0 {
            check_poison(page_address, PAGE_SIZE, "recycled-page");
        }
        if !self.ensure_page_mapped(page, hhdm) {
            return None;
        }
        initialise_memory(page_address, PAGE_SIZE);
        self.kind[page] = PAGE_SLAB;
        self.class[page] = class as u8;
        self.used[page] = 0;
        self.bits[page] = [0; BLOCK_WORDS];
        self.next[page] = self.head[class];
        self.head[class] = page as u16;
        self.slab_pages += 1;

        check_poison(page_address, size, "slab-block");
        self.bits[page][0] = 1;
        self.used[page] = 1;
        self.in_use_bytes += size as u64;
        self.alloc_calls += 1;
        Some(page_address as *mut u8)
    }

    fn alloc_large(&mut self, pages: usize, hhdm: u64) -> Option<*mut u8> {
        let start = self.find_free_run(pages)?;
        for offset in 0..pages {
            let index = start + offset;
            let address = HEAP_BASE + (index as u64) * (PAGE_SIZE as u64);
            if self.phys[index] != 0 {
                check_poison(address, PAGE_SIZE, "recycled-page");
            }
            if !self.ensure_page_mapped(index, hhdm) {
                // A failed multi-page allocation can leave earlier pages mapped
                // and still free (`kind` unchanged); they stay reusable and
                // `in-use-bytes` does not change, but `mapped-bytes` can grow.
                return None;
            }
        }
        for offset in 0..pages {
            self.kind[start + offset] = PAGE_LARGE;
        }
        self.in_use_bytes += (pages * PAGE_SIZE) as u64;
        self.large_pages_live += pages as u64;
        self.alloc_calls += 1;
        Some((HEAP_BASE + (start as u64) * (PAGE_SIZE as u64)) as *mut u8)
    }

    fn dealloc_small(&mut self, pointer: u64, class: usize) {
        if !contains(pointer) {
            invalid_free(pointer, "outside-heap");
        }
        let offset = pointer - HEAP_BASE;
        let page = (offset / PAGE_SIZE as u64) as usize;
        let within = (offset % PAGE_SIZE as u64) as usize;
        let size = class_size(class);
        let blocks = blocks_per_page(class);
        if within % size != 0 {
            invalid_free(pointer, "not-a-block-start");
        }
        let block = within / size;
        if block >= blocks {
            invalid_free(pointer, "block-out-of-range");
        }
        if self.kind[page] != PAGE_SLAB || self.class[page] as usize != class {
            invalid_free(pointer, "not-a-block-of-this-size-class");
        }
        let word = block / 64;
        let bit = block % 64;
        let mask = 1u64 << bit;
        if self.bits[page][word] & mask == 0 {
            invalid_free(pointer, "double-free-or-never-allocated");
        }
        self.bits[page][word] &= !mask;
        self.used[page] -= 1;
        if self.in_use_bytes < size as u64 {
            invalid_free(pointer, "accounting-underflow");
        }
        self.in_use_bytes -= size as u64;
        self.dealloc_calls += 1;
        poison_freed(pointer, size);
    }

    fn dealloc_large(&mut self, pointer: u64, pages: usize) {
        if !contains(pointer) {
            invalid_free(pointer, "outside-heap");
        }
        let offset = pointer - HEAP_BASE;
        if offset % PAGE_SIZE as u64 != 0 {
            invalid_free(pointer, "page-allocation-not-page-aligned");
        }
        let start = (offset / PAGE_SIZE as u64) as usize;
        if start + pages > HEAP_CAP_PAGES {
            invalid_free(pointer, "span-outside-heap");
        }
        for index in start..start + pages {
            if self.kind[index] != PAGE_LARGE {
                invalid_free(pointer, "page-not-part-of-a-live-large-allocation");
            }
        }
        for index in start..start + pages {
            self.kind[index] = PAGE_FREE;
        }
        let bytes = (pages * PAGE_SIZE) as u64;
        if self.in_use_bytes < bytes || self.large_pages_live < pages as u64 {
            invalid_free(pointer, "accounting-underflow");
        }
        self.in_use_bytes -= bytes;
        self.large_pages_live -= pages as u64;
        self.dealloc_calls += 1;
        poison_freed(pointer, pages * PAGE_SIZE);
    }
}

// ---------------------------------------------------------------------------
// Initialisation and statistics.
// ---------------------------------------------------------------------------

/// Verify the heap window and guard through the active page tables, then mark
/// the heap ready. Runs once after the CR3 switch, before interrupts start.
///
/// Returns false after printing a `FATAL` line; the caller must halt.
pub fn init() -> bool {
    let flags = lock();

    // SAFETY: `lock` disabled interrupts; this is the only reference to HEAP.
    let state = unsafe { &mut *ptr::addr_of_mut!(HEAP) };
    if state.initialized {
        unlock(flags);
        kprintln!("FORGEFRAME: FATAL: m1g heap init called twice");
        return false;
    }
    let Some(hhdm) = limine::hhdm_offset() else {
        unlock(flags);
        kprintln!("FORGEFRAME: FATAL: m1g heap init needs the direct map");
        return false;
    };
    let guard = paging::probe(HEAP_GUARD_START, Some(hhdm));
    if !guard.walked || guard.mapped {
        unlock(flags);
        kprintln!(
            "FORGEFRAME: FATAL: m1g heap guard 0x{:016x} walked={} present={} (must be walked and absent)",
            HEAP_GUARD_START,
            yes_no(guard.walked),
            yes_no(guard.mapped)
        );
        return false;
    }
    let mut walked = 0u64;
    let mut present = 0u64;
    let mut page = HEAP_BASE;
    while page < HEAP_END {
        let mapping = paging::probe(page, Some(hhdm));
        if mapping.walked {
            walked += 1;
        }
        if mapping.mapped {
            present += 1;
        }
        page += PAGE_SIZE as u64;
    }
    if walked != HEAP_CAP_PAGES as u64 || present != 0 {
        unlock(flags);
        kprintln!(
            "FORGEFRAME: FATAL: m1g heap window 0x{:016x}..0x{:016x} walked={}/{} present={} (must be walked and absent)",
            HEAP_BASE,
            HEAP_END,
            walked,
            HEAP_CAP_PAGES,
            present
        );
        return false;
    }
    state.next = [NO_PAGE; HEAP_CAP_PAGES];
    state.head = [NO_PAGE; SMALL_CLASSES];
    state.initialized = true;
    unlock(flags);

    kprintln!(
        "FORGEFRAME: m1g heap init base=0x{:016x} end=0x{:016x} cap-bytes={} cap-pages={} guard=0x{:016x}..0x{:016x} guard-walked=yes guard-present=no window-absent=yes page-size=4096 permissions=rw-nx small-classes=16..2048 large=whole-pages max-alignment=4096 refuse-above=4096 poison={}",
        HEAP_BASE,
        HEAP_END,
        HEAP_CAP_BYTES,
        HEAP_CAP_PAGES,
        HEAP_GUARD_START,
        HEAP_BASE,
        if poison_enabled() { "on" } else { "off" }
    );
    kprintln!(
        "FORGEFRAME: m1g heap guard=0x{:016x}..0x{:016x} walked=yes present=no source=page-walker",
        HEAP_GUARD_START,
        HEAP_BASE
    );
    kprintln!(
        "FORGEFRAME: m1g heap ready mapped-bytes=0 in-use-bytes=0 source=m1g-heap"
    );
    true
}

/// Read a consistent heap snapshot. Safe to call with interrupts enabled: it
/// takes the same short critical section as the allocator.
pub fn stats() -> HeapStats {
    let flags = lock();
    // SAFETY: interrupts are disabled, so this shared read cannot race with a
    // writer in another context on this single core.
    let state = unsafe { &*ptr::addr_of!(HEAP) };
    let snapshot = HeapStats {
        ready: state.initialized,
        mapped_bytes: state.mapped_pages * PAGE_SIZE as u64,
        in_use_bytes: state.in_use_bytes,
        slab_pages: state.slab_pages,
        large_pages_live: state.large_pages_live,
        alloc_calls: state.alloc_calls,
        dealloc_calls: state.dealloc_calls,
        oom_refusals: state.oom_refusals,
        poison_enabled: poison_enabled(),
    };
    unlock(flags);
    snapshot
}

// ---------------------------------------------------------------------------
// Global allocator entry points.
// ---------------------------------------------------------------------------

fn report_out_of_memory(size: usize, align: usize) {
    let snapshot = stats();
    kprintln!(
        "FORGEFRAME: heap out of memory: allocation size={} align={} returned null cap-bytes={} mapped-bytes={} in-use-bytes={} oom-refusals={}",
        size,
        align,
        HEAP_CAP_BYTES,
        snapshot.mapped_bytes,
        snapshot.in_use_bytes,
        snapshot.oom_refusals
    );
}

fn alloc_layout(layout: Layout) -> *mut u8 {
    if inside_interrupt_context() {
        refuse_interrupt("allocation", layout.size(), layout.align());
    }
    let route = route(layout);
    match route {
        Route::RefuseAlignment => return ptr::null_mut(),
        Route::RefuseSize => {
            let flags = lock();
            // SAFETY: `lock` disabled interrupts; this is the only reference to HEAP.
            let state = unsafe { &mut *ptr::addr_of_mut!(HEAP) };
            state.oom_refusals += 1;
            unlock(flags);
            report_out_of_memory(layout.size(), layout.align());
            return ptr::null_mut();
        }
        Route::Small(_) | Route::Large(_) => {}
    }

    let flags = lock();
    // SAFETY: `lock` disabled interrupts; this is the only reference to HEAP.
    let state = unsafe { &mut *ptr::addr_of_mut!(HEAP) };
    if !state.initialized {
        unlock(flags);
        return ptr::null_mut();
    }
    let Some(hhdm) = limine::hhdm_offset() else {
        state.oom_refusals += 1;
        unlock(flags);
        report_out_of_memory(layout.size(), layout.align());
        return ptr::null_mut();
    };
    let result = match route {
        Route::Small(class) => state.alloc_small(class, hhdm),
        Route::Large(pages) => state.alloc_large(pages, hhdm),
        Route::RefuseAlignment | Route::RefuseSize => None,
    };
    let pointer = match result {
        Some(pointer) => pointer,
        None => {
            state.oom_refusals += 1;
            unlock(flags);
            report_out_of_memory(layout.size(), layout.align());
            return ptr::null_mut();
        }
    };
    unlock(flags);
    pointer
}

fn dealloc_layout(pointer: *mut u8, layout: Layout) {
    if inside_interrupt_context() {
        refuse_interrupt("deallocation", layout.size(), layout.align());
    }
    if pointer.is_null() || layout.size() == 0 {
        return;
    }
    let route = route(layout);
    if matches!(route, Route::RefuseAlignment | Route::RefuseSize) {
        invalid_free(pointer as u64, "invalid-layout");
    }
    let flags = lock();
    // SAFETY: `lock` disabled interrupts; this is the only reference to HEAP.
    let state = unsafe { &mut *ptr::addr_of_mut!(HEAP) };
    if !state.initialized {
        unlock(flags);
        invalid_free(pointer as u64, "heap-not-initialised");
    }
    match route {
        Route::Small(class) => state.dealloc_small(pointer as u64, class),
        Route::Large(pages) => state.dealloc_large(pointer as u64, pages),
        Route::RefuseAlignment | Route::RefuseSize => {}
    }
    unlock(flags);
}

/// The Forgeframe global allocator for `alloc` (`Box`, `Vec`, `String`).
pub struct HeapAllocator;

// SAFETY: every method routes through `alloc_layout`/`dealloc_layout`, which
// take the single-core critical section, map pages RW NX from M1B frames, and
// return null on any failure instead of corrupting memory.
unsafe impl GlobalAlloc for HeapAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        alloc_layout(layout)
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        dealloc_layout(pointer, layout);
    }
}


