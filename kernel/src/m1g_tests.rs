//! Milestone 1G heap tests.
//!
//! * `m1g-heap-test`: exercises `Box`, `Vec` growth, `String`, a real global
//!   allocator pass with `black_box` inputs and results that proves heap stats
//!   rise while live and return to the start, many allocate
//!   and free cycles across every size class (16 bytes to 2 KiB), whole-page
//!   allocations, alignments 1..4096, clean refusal above 4096, the heap guard
//!   page through the page-table walker, the 16 MiB cap exhaustion returning a
//!   clean null, a layout above the 16 MiB cap refused with a clear heap
//!   out-of-memory report, and recovery after everything is freed. Exit status
//!   53.
//! * `m1g-irq-alloc-test`: negative control. A timer interrupt handler tries
//!   to allocate; the allocator must detect interrupt context, print a clear
//!   FATAL line and stop. It must fail the gate, not time out.
//! * `m1g-uaf-test`: negative control. A freed block is modified, then
//!   reallocated; the test-build poison check must detect the corruption and
//!   print a clear FATAL line. It must fail the gate, not time out.
//! * `m1g-oom-panic-test`: fills the heap to the cap and asks `Box::new` for
//!   one more allocation; the kernel must print the out-of-memory panic over
//!   serial and stop without resetting.

#[cfg(any(
    feature = "m1g-heap-test",
    feature = "m1g-uaf-test",
    feature = "m1g-oom-panic-test"
))]
use core::alloc::{GlobalAlloc, Layout};
#[cfg(any(feature = "m1g-heap-test", feature = "m1g-oom-panic-test"))]
use alloc::boxed::Box;
#[cfg(feature = "m1g-heap-test")]
use alloc::format;
#[cfg(feature = "m1g-heap-test")]
use alloc::string::String;
#[cfg(feature = "m1g-heap-test")]
use alloc::vec::Vec;
#[cfg(feature = "m1g-irq-alloc-test")]
use core::sync::atomic::{AtomicBool, Ordering};

#[cfg(feature = "m1g-heap-test")]
use crate::arch::x86_64::{paging, qemu_test_exit, QEMU_HEAP_EXIT_CODE};
#[cfg(not(feature = "m1g-irq-alloc-test"))]
use crate::arch::x86_64::halt_forever;
#[cfg(feature = "m1g-heap-test")]
use crate::heap::{self, HEAP_CAP_BYTES, HEAP_CAP_PAGES};
use crate::kprintln;
#[cfg(feature = "m1g-heap-test")]
use crate::limine;

#[cfg(any(
    feature = "m1g-heap-test",
    feature = "m1g-uaf-test",
    feature = "m1g-oom-panic-test"
))]
fn fail(what: &str) -> ! {
    kprintln!("FORGEFRAME: FATAL: m1g heap test failed check={}", what);
    halt_forever()
}

#[cfg(feature = "m1g-heap-test")]
fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}

#[cfg(any(
    feature = "m1g-heap-test",
    feature = "m1g-uaf-test",
    feature = "m1g-oom-panic-test"
))]
fn heap_alloc(layout: Layout) -> *mut u8 {
    // Direct calls to the allocator are regular calls. The optimizer may
    // otherwise eliminate `alloc::alloc::alloc` calls whose result is only
    // null-checked (the GlobalAlloc contract allows assuming infallibility),
    // which would hide the refusal, poison, and exhaustion paths under test.
    // SAFETY: the global allocator is initialised before any test runs.
    unsafe { crate::heap::HeapAllocator.alloc(layout) }
}

#[cfg(any(feature = "m1g-heap-test", feature = "m1g-uaf-test"))]
fn heap_dealloc(pointer: *mut u8, layout: Layout) {
    // SAFETY: the pointer came from the matching allocation and is freed once.
    unsafe { crate::heap::HeapAllocator.dealloc(pointer, layout) }
}

// ---------------------------------------------------------------------------
// Functional heap gate and exhaustion.
// ---------------------------------------------------------------------------

#[cfg(feature = "m1g-heap-test")]
static mut OOM_PTRS: [u64; HEAP_CAP_PAGES] = [0; HEAP_CAP_PAGES];

#[cfg(feature = "m1g-heap-test")]
fn require(ok: bool, what: &str, passed: &mut u32, total: &mut u32) {
    *total += 1;
    if ok {
        *passed += 1;
    } else {
        fail(what);
    }
}

#[cfg(feature = "m1g-heap-test")]
pub fn heap_functional() -> ! {
    kprintln!();
    kprintln!("FORGEFRAME: m1g heap test begin");
    let mut passed = 0u32;
    let mut total = 0u32;
    let start = heap::stats();
    require(start.ready, "heap-ready", &mut passed, &mut total);
    require(
        start.in_use_bytes == 0,
        "initial-in-use-zero",
        &mut passed,
        &mut total,
    );

    // Guard page proof through the active page-table walker.
    let hhdm = limine::hhdm_offset();
    let guard = paging::probe(heap::HEAP_GUARD_START, hhdm);
    let guard_ok = guard.walked && !guard.mapped;
    kprintln!(
        "FORGEFRAME: m1g heap guard=0x{:016x}..0x{:016x} walked={} present={} source=page-walker",
        heap::HEAP_GUARD_START,
        heap::HEAP_BASE,
        yes_no(guard.walked),
        yes_no(guard.mapped)
    );
    require(guard_ok, "guard-absent", &mut passed, &mut total);

    // Box.
    let boxed = Box::new(0x1234_5678_9abc_def0u64);
    let box_address = Box::as_ref(&boxed) as *const u64 as u64;
    require(
        *boxed == 0x1234_5678_9abc_def0,
        "box-value",
        &mut passed,
        &mut total,
    );
    require(
        heap::contains(box_address),
        "box-in-heap",
        &mut passed,
        &mut total,
    );
    let box_mapping = paging::probe(box_address, hhdm);
    require(
        box_mapping.mapped
            && box_mapping.writable
            && box_mapping.no_execute
            && box_mapping.page_size == 4096,
        "box-page-rw-nx",
        &mut passed,
        &mut total,
    );
    drop(boxed);

    // Vec growth: 2048 * 8 = 16 KiB, crossing from size classes into pages.
    let mut vector: Vec<u64> = Vec::new();
    for value in 0..2048u64 {
        vector.push(value);
    }
    require(
        vector.len() == 2048,
        "vec-len",
        &mut passed,
        &mut total,
    );
    require(
        vector
            .iter()
            .enumerate()
            .all(|(index, value)| *value == index as u64),
        "vec-growth-values",
        &mut passed,
        &mut total,
    );
    drop(vector);

    // String with growth and format!.
    let mut text = String::from("forgeframe");
    for _ in 0..64 {
        text.push_str("-heap");
    }
    let expected_len = 10 + 64 * 5;
    require(
        text.len() == expected_len,
        "string-len",
        &mut passed,
        &mut total,
    );
    require(
        text.as_str().starts_with("forgeframe-heap"),
        "string-content",
        &mut passed,
        &mut total,
    );
    let formatted = format!("{}-{}", text.len(), 64);
    require(
        formatted.as_str() == "330-64",
        "format-alloc",
        &mut passed,
        &mut total,
    );
    drop(formatted);
    drop(text);

    let after_core = heap::stats();
    require(
        after_core.in_use_bytes == start.in_use_bytes,
        "core-free-returns-in-use",
        &mut passed,
        &mut total,
    );
    kprintln!(
        "FORGEFRAME: m1g heap core box=ok vec-growth=ok string=ok format=ok in-use-bytes={} mapped-bytes={}",
        after_core.in_use_bytes,
        after_core.mapped_bytes
    );

    // Real global allocator path: Box, Vec growth and String with black_box
    // inputs and results, so the optimizer cannot fold or remove them. The
    // heap stats must show live memory during the test and return to the
    // starting value after every allocation is freed.
    let global_start = heap::stats();
    let box_seed = core::hint::black_box(0x5A17_0000_0000_00A5u64);
    // Pass the raw allocation pointer through black_box so the compiler must
    // keep the real global allocation instead of promoting the Box to the
    // stack or folding the value.
    let boxed_raw = core::hint::black_box(Box::into_raw(Box::new(box_seed)));
    // SAFETY: `boxed_raw` is the live allocation from Box::new above.
    let boxed_value = core::hint::black_box(unsafe { core::ptr::read_volatile(boxed_raw) });
    require(boxed_value == box_seed, "global-box-value", &mut passed, &mut total);
    require(
        heap::contains(boxed_raw as u64),
        "global-box-in-heap",
        &mut passed,
        &mut total,
    );
    let global_box_stats = heap::stats();
    require(
        global_box_stats.in_use_bytes > global_start.in_use_bytes,
        "global-box-stats-changed",
        &mut passed,
        &mut total,
    );
    kprintln!(
        "FORGEFRAME: m1g heap global-allocator step=box in-use-bytes={} delta={}",
        global_box_stats.in_use_bytes,
        global_box_stats.in_use_bytes - global_start.in_use_bytes
    );
    // SAFETY: reconstruct the Box from the same pointer once and drop it.
    drop(unsafe { Box::from_raw(boxed_raw) });

    let vec_count = core::hint::black_box(2048usize);
    let vec_seed = core::hint::black_box(0x9E37_79B9_7F4A_7C15u64);
    let mut vector: Vec<u64> = Vec::new();
    for index in 0..vec_count {
        vector.push(core::hint::black_box(
            vec_seed.wrapping_add(index as u64),
        ));
    }
    let vec_len = core::hint::black_box(vector.len());
    let vec_ptr = core::hint::black_box(vector.as_ptr());
    // SAFETY: `vec_ptr` points at `vec_len` live elements.
    let vec_last = core::hint::black_box(unsafe { core::ptr::read_volatile(vec_ptr.add(vec_len - 1)) });
    require(
        vec_len == vec_count
            && vec_last == vec_seed.wrapping_add((vec_count - 1) as u64),
        "global-vec-growth-value",
        &mut passed,
        &mut total,
    );
    require(
        heap::contains(vec_ptr as u64),
        "global-vec-in-heap",
        &mut passed,
        &mut total,
    );
    let global_vec_stats = heap::stats();
    require(
        global_vec_stats.in_use_bytes > global_start.in_use_bytes,
        "global-vec-stats-changed",
        &mut passed,
        &mut total,
    );
    kprintln!(
        "FORGEFRAME: m1g heap global-allocator step=vec-growth in-use-bytes={} delta={}",
        global_vec_stats.in_use_bytes,
        global_vec_stats.in_use_bytes - global_start.in_use_bytes
    );
    drop(vector);

    let mut text = String::new();
    let text_chunk = core::hint::black_box("-forgeframe-heap");
    let text_chunks = core::hint::black_box(32usize);
    for _ in 0..text_chunks {
        text.push_str(core::hint::black_box(text_chunk));
    }
    let text_len = core::hint::black_box(text.len());
    let text_ptr = core::hint::black_box(text.as_ptr());
    // SAFETY: `text_ptr` points at `text_len` live bytes.
    let text_last = core::hint::black_box(unsafe { core::ptr::read_volatile(text_ptr.add(text_len - 1)) });
    require(
        text_len == text_chunks * text_chunk.len() && text_last == b'p',
        "global-string-value",
        &mut passed,
        &mut total,
    );
    require(
        heap::contains(text_ptr as u64),
        "global-string-in-heap",
        &mut passed,
        &mut total,
    );
    let global_string_stats = heap::stats();
    require(
        global_string_stats.in_use_bytes > global_start.in_use_bytes,
        "global-string-stats-changed",
        &mut passed,
        &mut total,
    );
    kprintln!(
        "FORGEFRAME: m1g heap global-allocator step=string in-use-bytes={} delta={}",
        global_string_stats.in_use_bytes,
        global_string_stats.in_use_bytes - global_start.in_use_bytes
    );
    drop(text);

    let global_end = heap::stats();
    require(
        global_end.in_use_bytes == global_start.in_use_bytes,
        "global-stats-return",
        &mut passed,
        &mut total,
    );
    kprintln!(
        "FORGEFRAME: m1g heap global-allocator PASS box=ok vec-growth=ok string=ok black-box=yes stats-changed=yes start-in-use-bytes={} end-in-use-bytes={}",
        global_start.in_use_bytes,
        global_end.in_use_bytes
    );

    // Many small allocate and free cycles across every size class.
    for class in 0..8usize {
        let size = 16usize << class;
        let layout = Layout::from_size_align(size, 16).unwrap();
        let mut cycles = 0u32;
        while cycles < 8 {
            let mut blocks = [core::ptr::null_mut::<u8>(); 64];
            for (index, slot) in blocks.iter_mut().enumerate() {
                let pointer = heap_alloc(layout);
                if pointer.is_null() {
                    fail("small-alloc-null");
                }
                require(
                    (pointer as usize) % size == 0,
                    "small-block-alignment",
                    &mut passed,
                    &mut total,
                );
                let pattern = (0x30 + class as u8) ^ index as u8;
                // SAFETY: the block is `size` bytes and owned by this test.
                unsafe {
                    core::ptr::write_bytes(pointer, pattern, size);
                }
                *slot = pointer;
            }
            for (index, pointer) in blocks.iter().enumerate() {
                let pattern = (0x30 + class as u8) ^ index as u8;
                // SAFETY: the block is live and `size` bytes long.
                let (first, last) = unsafe {
                    (
                        core::ptr::read_volatile(*pointer),
                        core::ptr::read_volatile((*pointer).add(size - 1)),
                    )
                };
                require(
                    first == pattern && last == pattern,
                    "small-block-pattern",
                    &mut passed,
                    &mut total,
                );
            }
            // Free every other block, then allocate them again to exercise
            // reuse and the poison check on each freed block.
            let mut index = 0usize;
            while index < blocks.len() {
                heap_dealloc(blocks[index], layout);
                blocks[index] = core::ptr::null_mut();
                index += 2;
            }
            let mut index = 0usize;
            while index < blocks.len() {
                let pointer = heap_alloc(layout);
                if pointer.is_null() {
                    fail("small-reuse-null");
                }
                require(
                    (pointer as usize) % size == 0,
                    "small-reuse-alignment",
                    &mut passed,
                    &mut total,
                );
                // SAFETY: the block is `size` bytes and owned by this test.
                unsafe {
                    core::ptr::write_bytes(pointer, 0x5C, size);
                }
                blocks[index] = pointer;
                index += 2;
            }
            for pointer in blocks.iter() {
                if !pointer.is_null() {
                    heap_dealloc(*pointer, layout);
                }
            }
            require(
                heap::stats().in_use_bytes == start.in_use_bytes,
                "small-cycle-in-use",
                &mut passed,
                &mut total,
            );
            cycles += 1;
        }
        kprintln!(
            "FORGEFRAME: m1g heap size-class bytes={} cycles={} blocks-per-cycle=64 in-use-bytes={}",
            size,
            cycles,
            heap::stats().in_use_bytes
        );
    }

    // Whole-page allocations, mapped RW NX.
    let large_sizes = [2049usize, 4096, 8192, 65536, 1024 * 1024];
    for &size in &large_sizes {
        let layout = Layout::from_size_align(size, 4096).unwrap();
        let pointer = heap_alloc(layout);
        if pointer.is_null() {
            fail("large-alloc-null");
        }
        require(
            (pointer as usize) % 4096 == 0,
            "large-page-alignment",
            &mut passed,
            &mut total,
        );
        let first = paging::probe(pointer as u64, hhdm);
        let last = paging::probe(pointer as u64 + size as u64 - 1, hhdm);
        require(
            first.mapped
                && first.writable
                && first.no_execute
                && last.mapped
                && last.writable
                && last.no_execute,
            "large-mapping-rw-nx",
            &mut passed,
            &mut total,
        );
        // SAFETY: the allocation is `size` bytes and owned by this test.
        let (a, b) = unsafe {
            core::ptr::write_volatile(pointer, 0xA1);
            core::ptr::write_volatile(pointer.add(size - 1), 0xB2);
            (
                core::ptr::read_volatile(pointer),
                core::ptr::read_volatile(pointer.add(size - 1)),
            )
        };
        require(
            a == 0xA1 && b == 0xB2,
            "large-pattern",
            &mut passed,
            &mut total,
        );
        heap_dealloc(pointer, layout);
        require(
            heap::stats().in_use_bytes == start.in_use_bytes,
            "large-free-in-use",
            &mut passed,
            &mut total,
        );
    }
    kprintln!(
        "FORGEFRAME: m1g heap large count={} sizes-bytes=2049,4096,8192,65536,1048576 alignment=4096 mappings=rw-nx in-use-bytes={}",
        large_sizes.len(),
        heap::stats().in_use_bytes
    );

    // Alignments from 1 to 4096, and clean refusal above 4096.
    let alignments = [1usize, 2, 4, 8, 16, 32, 64, 128, 256, 512, 1024, 2048, 4096];
    for &align in &alignments {
        let layout = Layout::from_size_align(24, align).unwrap();
        let pointer = heap_alloc(layout);
        if pointer.is_null() {
            fail("alignment-alloc-null");
        }
        require(
            (pointer as usize) % align == 0,
            "alignment-honoured",
            &mut passed,
            &mut total,
        );
        // SAFETY: the allocation is 24 bytes and owned by this test.
        let ok = unsafe {
            core::ptr::write_bytes(pointer, 0x7E, 24);
            core::ptr::read_volatile(pointer) == 0x7E
                && core::ptr::read_volatile(pointer.add(23)) == 0x7E
        };
        require(ok, "alignment-pattern", &mut passed, &mut total);
        heap_dealloc(pointer, layout);
    }
    let before_refusal = heap::stats();
    let refused = heap_alloc(Layout::from_size_align(16, 8192).unwrap());
    let after_refusal = heap::stats();
    require(refused.is_null(), "align-8192-refused", &mut passed, &mut total);
    require(
        after_refusal.in_use_bytes == before_refusal.in_use_bytes
            && after_refusal.mapped_bytes == before_refusal.mapped_bytes,
        "refusal-no-state-change",
        &mut passed,
        &mut total,
    );
    let over_before = heap::stats();
    let over_layout = Layout::from_size_align(HEAP_CAP_BYTES as usize + 1, 16).unwrap();
    let over = heap_alloc(over_layout);
    let over_after = heap::stats();
    require(over.is_null(), "size-over-cap-refused", &mut passed, &mut total);
    require(
        over_after.in_use_bytes == over_before.in_use_bytes
            && over_after.mapped_bytes == over_before.mapped_bytes,
        "size-over-cap-state-unchanged",
        &mut passed,
        &mut total,
    );
    require(
        over_after.oom_refusals == over_before.oom_refusals + 1,
        "size-over-cap-counted",
        &mut passed,
        &mut total,
    );
    kprintln!(
        "FORGEFRAME: m1g heap alignments count={} range=1..4096 refused-alignment=8192 null=yes state-unchanged=yes refused-over-cap=yes",
        alignments.len()
    );

    let functional = heap::stats();
    require(
        functional.in_use_bytes == start.in_use_bytes,
        "functional-in-use-returns",
        &mut passed,
        &mut total,
    );
    require(
        functional.mapped_bytes > 0,
        "functional-mapped-nonzero",
        &mut passed,
        &mut total,
    );
    kprintln!(
        "FORGEFRAME: m1g heap functional PASS checks={}/{} start-in-use-bytes={} end-in-use-bytes={} mapped-bytes={} slab-pages={} alloc-calls={} dealloc-calls={} guard-present=no",
        passed,
        total,
        start.in_use_bytes,
        functional.in_use_bytes,
        functional.mapped_bytes,
        functional.slab_pages,
        functional.alloc_calls,
        functional.dealloc_calls
    );

    // Exhaustion: allocate one page at a time until the cap yields a null.
    kprintln!(
        "FORGEFRAME: m1g heap exhaustion begin cap-bytes={} cap-pages={}",
        HEAP_CAP_BYTES,
        HEAP_CAP_PAGES
    );
    let page_layout = Layout::from_size_align(4096, 4096).unwrap();
    let pointers = core::ptr::addr_of_mut!(OOM_PTRS) as *mut u64;
    let mut count = 0usize;
    loop {
        let pointer = heap_alloc(page_layout);
        if pointer.is_null() {
            break;
        }
        if count >= HEAP_CAP_PAGES {
            fail("exhaustion-exceeded-cap");
        }
        // SAFETY: `count` is below the static array length.
        unsafe { pointers.add(count).write(pointer as u64) };
        count += 1;
    }
    let exhausted = heap::stats();
    require(
        exhausted.mapped_bytes == HEAP_CAP_BYTES,
        "exhaustion-mapped-cap",
        &mut passed,
        &mut total,
    );
    kprintln!(
        "FORGEFRAME: m1g heap exhaustion null-returned=yes allocated-large-pages={} cap-pages={} cap-bytes={} mapped-bytes={} in-use-bytes={} oom-refusals={}",
        count,
        HEAP_CAP_PAGES,
        HEAP_CAP_BYTES,
        exhausted.mapped_bytes,
        exhausted.in_use_bytes,
        exhausted.oom_refusals
    );
    for index in 0..count {
        // SAFETY: this slot was written above.
        let pointer = unsafe { pointers.add(index).read() } as *mut u8;
        heap_dealloc(pointer, page_layout);
    }
    let recovered = heap::stats();
    require(
        recovered.in_use_bytes == start.in_use_bytes,
        "exhaustion-free-in-use",
        &mut passed,
        &mut total,
    );
    let pointer = heap_alloc(page_layout);
    require(!pointer.is_null(), "exhaustion-recovery-page", &mut passed, &mut total);
    if !pointer.is_null() {
        heap_dealloc(pointer, page_layout);
    }
    let boxed = Box::new(0x42u32);
    require(*boxed == 0x42, "exhaustion-recovery-box", &mut passed, &mut total);
    drop(boxed);
    let end = heap::stats();
    require(
        end.in_use_bytes == start.in_use_bytes,
        "final-in-use-returns",
        &mut passed,
        &mut total,
    );
    kprintln!(
        "FORGEFRAME: m1g heap exhaustion PASS null=yes freed-large-pages={} recovered=yes end-in-use-bytes={} mapped-bytes={} large-pages-live={}",
        count,
        end.in_use_bytes,
        end.mapped_bytes,
        end.large_pages_live
    );
    kprintln!(
        "FORGEFRAME: M1G HEAP PASS start-in-use-bytes={} end-in-use-bytes={} mapped-bytes={} checks={}/{} guard-present=no poison={} alignments=1..4096 exhausted-large-pages={} recovered=yes",
        start.in_use_bytes,
        end.in_use_bytes,
        end.mapped_bytes,
        passed,
        total,
        yes_no(end.poison_enabled),
        count
    );

    // SAFETY: this image is built with the QEMU-only exit device.
    unsafe { qemu_test_exit(QEMU_HEAP_EXIT_CODE) }
}

// ---------------------------------------------------------------------------
// Negative control: allocation from the timer interrupt handler.
// ---------------------------------------------------------------------------

#[cfg(feature = "m1g-irq-alloc-test")]
static IRQ_ALLOC_ARMED: AtomicBool = AtomicBool::new(false);

#[cfg(feature = "m1g-irq-alloc-test")]
pub fn irq_alloc_armed() -> bool {
    IRQ_ALLOC_ARMED.load(Ordering::SeqCst)
}

#[cfg(feature = "m1g-irq-alloc-test")]
pub fn irq_allocation_control() -> ! {
    kprintln!();
    kprintln!("FORGEFRAME: m1g interrupt-alloc control begin arm=yes target=timer-handler");
    IRQ_ALLOC_ARMED.store(true, Ordering::SeqCst);
    loop {
        crate::arch::x86_64::cpu::hlt();
    }
}

// ---------------------------------------------------------------------------
// Negative control: deliberate use-after-free caught by the poison check.
// ---------------------------------------------------------------------------

#[cfg(feature = "m1g-uaf-test")]
pub fn use_after_free_control() -> ! {
    kprintln!();
    kprintln!("FORGEFRAME: m1g use-after-free control begin size=32 align=16");
    let layout = Layout::from_size_align(32, 16).unwrap();
    let pointer = heap_alloc(layout);
    if pointer.is_null() {
        fail("uaf-alloc-null");
    }
    // SAFETY: the block is live and 32 bytes long.
    unsafe {
        core::ptr::write_bytes(pointer, 0x11, 32);
    }
    heap_dealloc(pointer, layout);
    // SAFETY: deliberate use-after-free in a dedicated negative-control image.
    // The block stays mapped and is filled with the poison pattern on free;
    // this write corrupts one poison byte before the block is reused.
    unsafe {
        core::ptr::write_volatile(pointer.add(7), 0x22);
    }
    kprintln!(
        "FORGEFRAME: m1g use-after-free control wrote-freed-block address=0x{:016x} offset=7",
        pointer as u64
    );
    let second = heap_alloc(layout);
    kprintln!(
        "FORGEFRAME: m1g use-after-free control second-allocation=0x{:016x}",
        second as u64
    );
    if !second.is_null() {
        heap_dealloc(second, layout);
    }
    kprintln!("FORGEFRAME: FATAL: m1g heap use-after-free was NOT detected");
    halt_forever()
}

// ---------------------------------------------------------------------------
// Out-of-memory panic: fill to the cap, then make Box::new fail.
// ---------------------------------------------------------------------------

#[cfg(feature = "m1g-oom-panic-test")]
pub fn oom_panic_control() -> ! {
    kprintln!();
    kprintln!(
        "FORGEFRAME: m1g oom panic control begin cap-bytes={}",
        crate::heap::HEAP_CAP_BYTES
    );
    let layout = Layout::from_size_align(4096, 4096).unwrap();
    let mut count = 0usize;
    loop {
        let pointer = heap_alloc(layout);
        if pointer.is_null() {
            break;
        }
        count += 1;
        if count > crate::heap::HEAP_CAP_PAGES {
            fail("oom-panic-exceeded-cap");
        }
    }
    kprintln!(
        "FORGEFRAME: m1g oom panic control heap-full pages={} trigger=Box::new",
        count
    );
    // Keep the Box pointer observable so the optimizer cannot replace the
    // global allocation with a stack value. At the cap, Box::new must reach
    // the alloc error panic instead of returning a null pointer.
    let boxed = Box::new(0x5Au8);
    let raw = Box::into_raw(boxed);
    // SAFETY: `raw` is the live pointer from Box::new; this line is reachable
    // only if the allocation unexpectedly succeeded.
    let observed = unsafe { core::ptr::read_volatile(raw) };
    kprintln!(
        "FORGEFRAME: FATAL: m1g oom panic control Box::new unexpectedly succeeded pointer=0x{:016x} value=0x{:02x}",
        raw as u64,
        observed
    );
    halt_forever()
}
