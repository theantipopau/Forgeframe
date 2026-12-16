//! Milestone 1B allocator tests. Compiled only into the `m1b-frame-test` image.
//!
//! Two parts:
//!
//! 1. A bounded fixture with its own 8-byte bitmaps and a synthetic map. It
//!    covers holes, exhaustion, invalid frees, count recovery and bitmap
//!    self-reservation without touching the real allocator.
//! 2. The real map: alignment, uniqueness, reserved exclusion, a verified HHDM
//!    read/write, invalid frees, count recovery, reuse and an unchanged CR3.
//!
//! The gate in `scripts/frame_test.py` recomputes the counts from the raw
//! bootloader map and the kernel's reported reservations; it does not trust the
//! numbers this file prints.

use core::ptr;

use crate::arch::x86_64::{cpu, paging, qemu_test_exit};
use crate::kprintln;
use crate::limine;
use crate::memory::frames::{self, FreeError, FrameRange, Stats, FRAME_SIZE, LOW_MEMORY_FRAMES};

/// QEMU exit value: `(0x12 << 1) | 1` = 37. A failure uses 0x13 = 39.
const FRAME_EXIT_OK: u32 = 0x12;
const FRAME_EXIT_FAIL: u32 = 0x13;

// ---------------------------------------------------------------------------
// Bounded fixture.
// ---------------------------------------------------------------------------

const FIXTURE_BASE: u64 = 1000;
const FIXTURE_FRAMES: u64 = 64;
const FIXTURE_BITMAP_BYTES: usize = 8;
const FIXTURE_RESERVED_START: u64 = 1020;
const FIXTURE_RESERVED_END: u64 = 1022;
/// Eligible relative frames: 0..=2, 5..=10, 12..=61 = 59 frames. Holes at 3, 4,
/// 11 and the tail 62..63 stay unavailable.
const FIXTURE_ELIGIBLE: u64 = 59;
const FIXTURE_FREE: u64 = FIXTURE_ELIGIBLE - (FIXTURE_RESERVED_END - FIXTURE_RESERVED_START);

static mut FIXTURE_ELIGIBLE_BITS: [u8; FIXTURE_BITMAP_BYTES] = [0; FIXTURE_BITMAP_BYTES];
static mut FIXTURE_USED_BITS: [u8; FIXTURE_BITMAP_BYTES] = [0; FIXTURE_BITMAP_BYTES];

fn fixture_eligible(frame: u64) -> bool {
    let relative = frame - FIXTURE_BASE;
    matches!(relative, 0..=2 | 5..=10 | 12..=61)
}

// A second, tiny fixture that starts at absolute frame 0. It proves the hard
// rule in `alloc` and the low-memory reservation together: frame 0 is never
// returned even when the caller asks for it first.
static mut ZERO_ELIGIBLE_BITS: [u8; 2] = [0; 2];
static mut ZERO_USED_BITS: [u8; 2] = [0; 2];

fn frame_zero_fixture() -> bool {
    kprintln!();
    kprintln!("FORGEFRAME: m1b frame-zero fixture start (16 frames at 0, frame 0 reserved)");

    let mut range = FrameRange::new(
        0,
        16,
        ptr::addr_of_mut!(ZERO_ELIGIBLE_BITS) as *mut u8,
        ptr::addr_of_mut!(ZERO_USED_BITS) as *mut u8,
        2,
    );
    let reserved = range.add_reservation("low-memory", 0, 1);
    range.admit(|_| true);

    let first = range.alloc();
    let zero_free = range.is_free(0);
    let free_zero = range.free(0);
    let stats = range.stats();
    let ok = reserved
        && first == Some(FRAME_SIZE)
        && !zero_free
        && free_zero == Err(FreeError::Reserved)
        && stats.consistent
        && stats.allocated == 1;
    kprintln!(
        "FORGEFRAME: m1b frame-zero first=0x{:x} frame0-free={} free-frame0={:?} consistent={} pass={}",
        first.unwrap_or(0),
        yes_no(zero_free),
        free_zero,
        yes_no(stats.consistent),
        yes_no(ok)
    );
    let _ = range.free(FRAME_SIZE);
    ok
}

fn bounded_fixture() -> bool {
    kprintln!();
    kprintln!("FORGEFRAME: m1b fixture start (64 frames, holes at 3/4/11, reserved 20..22)");

    // These statics are only used here, and `FrameRange` writes exactly the 8
    // bytes it is given.
    let mut range = FrameRange::new(
        FIXTURE_BASE,
        FIXTURE_FRAMES,
        ptr::addr_of_mut!(FIXTURE_ELIGIBLE_BITS) as *mut u8,
        ptr::addr_of_mut!(FIXTURE_USED_BITS) as *mut u8,
        FIXTURE_BITMAP_BYTES,
    );
    if !range.add_reservation("fixture", FIXTURE_RESERVED_START, FIXTURE_RESERVED_END) {
        kprintln!("FORGEFRAME: m1b fixture reservation FAILED");
        return false;
    }
    range.admit(fixture_eligible);

    let mut passed = 0u32;
    let mut total = 0u32;
    let mut check = |ok: bool, what: &'static str| {
        total += 1;
        if ok {
            passed += 1;
        } else {
            kprintln!("FORGEFRAME: m1b fixture FAIL {}", what);
        }
    };

    let initial = range.stats();
    check(initial.total == 64, "total");
    check(initial.eligible == FIXTURE_ELIGIBLE, "eligible count");
    check(
        initial.reserved == FIXTURE_RESERVED_END - FIXTURE_RESERVED_START,
        "reserved count",
    );
    check(initial.free == FIXTURE_FREE, "free count");
    check(initial.unavailable == 5, "unavailable count");
    check(initial.consistent && initial.ready, "invariant after admit");

    // Allocate every free frame: alignment, uniqueness, eligibility, no
    // reserved frame.
    let mut seen = [false; FIXTURE_FRAMES as usize];
    let mut allocated = 0u32;
    let mut unique = true;
    let mut aligned = true;
    let mut owned = true;
    let mut no_reserved = true;
    for _ in 0..FIXTURE_FREE {
        let Some(physical) = range.alloc() else {
            break;
        };
        allocated += 1;
        aligned &= physical % FRAME_SIZE == 0;
        let frame = physical / FRAME_SIZE;
        let slot = (frame - FIXTURE_BASE) as usize;
        if slot >= seen.len() || seen[slot] {
            unique = false;
        } else {
            seen[slot] = true;
        }
        owned &= range.is_eligible(frame) && frame >= FIXTURE_BASE && frame < FIXTURE_BASE + FIXTURE_FRAMES;
        no_reserved &= !range.is_reserved(frame);
    }
    check(allocated as u64 == FIXTURE_FREE, "allocated every free frame");
    check(aligned, "alignment");
    check(unique, "uniqueness");
    check(owned, "managed and eligible");
    check(no_reserved, "reserved frames never allocated");
    check(range.stats().free == 0 && range.stats().allocated == FIXTURE_FREE, "counts after allocation");
    check(range.alloc().is_none(), "exhaustion returns None");

    // Invalid frees: each must be rejected without changing any state.
    let before = range.stats();
    let mut rejected = 0u32;
    if range.free(FIXTURE_BASE * FRAME_SIZE + 1) == Err(FreeError::Unaligned) {
        rejected += 1;
    }
    if range.free((FIXTURE_BASE + FIXTURE_FRAMES) * FRAME_SIZE) == Err(FreeError::OutOfRange) {
        rejected += 1;
    }
    if range.free((FIXTURE_BASE + 3) * FRAME_SIZE) == Err(FreeError::NotEligible) {
        rejected += 1;
    }
    if range.free(FIXTURE_RESERVED_START * FRAME_SIZE) == Err(FreeError::Reserved) {
        rejected += 1;
    }
    check(rejected == 4, "invalid frees rejected with the right error");
    let after = range.stats();
    check(
        before.free == after.free && before.allocated == after.allocated,
        "invalid frees change no state",
    );

    // Bitmap self-reservation: the reserved frames were never handed out.
    check(
        !seen[(FIXTURE_RESERVED_START - FIXTURE_BASE) as usize]
            && !seen[(FIXTURE_RESERVED_END - 1 - FIXTURE_BASE) as usize],
        "fixture reserved frames stayed unavailable",
    );

    // Free every allocated frame, recover the count, and require the lowest
    // freed frame to be reused first.
    let mut freed = 0u32;
    for relative in 0..FIXTURE_FRAMES {
        let frame = FIXTURE_BASE + relative;
        if !fixture_eligible(frame) || range.is_reserved(frame) {
            continue;
        }
        if range.free(frame * FRAME_SIZE).is_ok() {
            freed += 1;
        }
    }
    let recovered = range.stats();
    check(
        recovered.free == FIXTURE_FREE && recovered.allocated == 0,
        "count recovered after freeing every frame",
    );
    check(freed as u64 == FIXTURE_FREE, "freed every allocated frame once");
    check(
        range.alloc() == Some(FIXTURE_BASE * FRAME_SIZE),
        "freed frame is reused first",
    );
    let _ = range.free(FIXTURE_BASE * FRAME_SIZE);

    // Pure helpers: partial frames, overflow, overlap, adjacency.
    let partial = frames::frame_complete_in(0x1000, 0x800, 0x1000);
    let complete = frames::frame_complete_in(0x1000, 0x1000, 0x1000);
    let tail = frames::frame_complete_in(0x1000, 0x1800, 0x1000);
    check(!partial && complete && tail, "partial frames are excluded");
    check(
        frames::validate_entries(&[(0x1000, 0x2000), (0x2000, 0x1000)]).is_err(),
        "overlap is rejected",
    );
    check(
        frames::validate_entries(&[(u64::MAX - 16, 32)]).is_err(),
        "overflow is rejected",
    );
    check(
        frames::validate_entries(&[(0x1000, 0)]).is_err(),
        "zero length is rejected",
    );
    check(
        frames::validate_entries(&[(0x1000, 0x1000), (0x2000, 0x1000)]).is_ok(),
        "adjacent ranges are accepted",
    );

    kprintln!("FORGEFRAME: m1b fixture pass={}/{}", passed, total);
    passed == total
}

// ---------------------------------------------------------------------------
// Real map.
// ---------------------------------------------------------------------------

const SAMPLE: usize = 32;

fn real_map() -> bool {
    kprintln!();
    kprintln!("FORGEFRAME: m1b real-map start");

    let Some(initial) = frames::stats() else {
        kprintln!("FORGEFRAME: m1b FAIL: no published allocator");
        return false;
    };
    let Some(hhdm) = limine::hhdm_offset() else {
        kprintln!("FORGEFRAME: m1b FAIL: no direct map");
        return false;
    };
    let cr3_before = cpu::read_cr3();
    let mut ok = true;

    // 1. A sample of allocations: alignment, uniqueness, reserved exclusion,
    //    managed range, and that each one left the free list.
    let mut sample = [0u64; SAMPLE];
    let mut count = 0usize;
    while count < SAMPLE {
        match frames::alloc_frame() {
            Some(physical) => {
                sample[count] = physical;
                count += 1;
            }
            None => break,
        }
    }
    let mut aligned = true;
    let mut unique = true;
    let mut managed = true;
    let mut no_reserved = true;
    for (index, physical) in sample[..count].iter().enumerate() {
        aligned &= physical % FRAME_SIZE == 0;
        managed &= *physical < initial.managed_end;
        let frame = physical / FRAME_SIZE;
        no_reserved &= !frames::is_reserved_frame(frame) && !frames::is_free_frame(frame);
        for other in &sample[..index] {
            if other == physical {
                unique = false;
            }
        }
    }
    let after_alloc = frames::stats().unwrap_or(initial);
    kprintln!(
        "FORGEFRAME: m1b sample count={} aligned={} unique={} managed-and-owned={} no-reserved={} free={} (was {})",
        count,
        yes_no(aligned),
        yes_no(unique),
        yes_no(managed),
        yes_no(no_reserved),
        after_alloc.free,
        initial.free
    );
    ok &= report(count == SAMPLE && aligned && unique && managed && no_reserved, "sample");
    ok &= report(after_alloc.free + SAMPLE as u64 == initial.free, "sample-free-count");
    ok &= report(
        after_alloc.allocated == initial.allocated + SAMPLE as u64,
        "sample-allocated-count",
    );

    // 2. HHDM read/write only after the walk confirms the frame is mapped and
    //    writable there.
    if count > 0 {
        let physical = sample[0];
        let virtual_address = hhdm + physical;
        let start = paging::probe(virtual_address, Some(hhdm));
        let end = paging::probe(virtual_address + FRAME_SIZE - 1, Some(hhdm));
        let verified = start.walked && start.mapped && start.writable && end.walked && end.mapped && end.writable;
        let mut written = false;
        if verified {
            const PATTERN: u64 = 0x3142_5f46_5241_4d45; // "EMARF_B1"
            // SAFETY: the walk just proved the direct-map alias is present and
            // writable, and this frame is allocated to us for the whole test.
            unsafe {
                core::ptr::write_volatile(virtual_address as *mut u64, PATTERN);
                written = core::ptr::read_volatile(virtual_address as *mut u64) == PATTERN;
                core::ptr::write_volatile(virtual_address as *mut u64, 0);
            }
        }
        kprintln!(
            "FORGEFRAME: m1b hhdm frame=0x{:x} virtual=0x{:x} mapped={} writable={} write-read-back={}",
            physical,
            virtual_address,
            yes_no(start.mapped),
            yes_no(start.writable && end.writable),
            yes_no(written)
        );
        ok &= report(verified && written, "hhdm");
    } else {
        ok = false;
    }

    // 3. Free the sample, recover the count, and require reuse of the first.
    let allocated_before_recovery = frames::stats().map_or(0, |s| s.allocated);
    let mut freed = 0usize;
    for physical in &sample[..count] {
        if frames::free_frame(*physical).is_ok() {
            freed += 1;
        }
    }
    let recovered = frames::stats().unwrap_or(initial);
    let reused = frames::alloc_frame() == Some(sample[0]);
    let reused_freed = reused && frames::free_frame(sample[0]).is_ok();
    kprintln!(
        "FORGEFRAME: m1b recovery freed={} free={} expected={} reused-first={} allocated={}",
        freed,
        recovered.free,
        initial.free,
        yes_no(reused),
        frames::stats().map_or(0, |s| s.allocated)
    );
    ok &= report(freed == count, "free-all");
    ok &= report(
        recovered.free == initial.free && recovered.allocated == initial.allocated,
        "recovery-counts",
    );
    ok &= report(
        allocated_before_recovery == initial.allocated + count as u64,
        "allocated-before-free",
    );
    ok &= report(reused_freed, "reuse");

    // 4. The bitmap frames are reserved: free must refuse them, and allocation
    //    must never return one.
    let mut reserved_ok = false;
    if let Some(bitmap) = frames::bitmap_reservation() {
        let mut refused = 0u64;
        let mut in_sample = 0u64;
        for frame in bitmap.start_frame..bitmap.end_frame {
            if frames::free_frame(frame * FRAME_SIZE) == Err(FreeError::Reserved) {
                refused += 1;
            }
            if sample[..count].iter().any(|p| p / FRAME_SIZE == frame) {
                in_sample += 1;
            }
        }
        let state = frames::stats().unwrap_or(initial);
        kprintln!(
            "FORGEFRAME: m1b reserved base=0x{:x} frames={} free-refused={} in-sample={} state-unchanged={}",
            bitmap.start_frame * FRAME_SIZE,
            bitmap.end_frame - bitmap.start_frame,
            refused,
            in_sample,
            yes_no(state.free == initial.free && state.allocated == initial.allocated)
        );
        reserved_ok = refused == bitmap.end_frame - bitmap.start_frame
            && in_sample == 0
            && state.free == initial.free
            && state.allocated == initial.allocated;
    }
    ok &= report(reserved_ok, "reserved");

    // 4b. Low memory: frame 0 is never free and never returned, and every
    //     frame below 1 MiB is outside general allocation.
    let mut low_free = 0u64;
    for frame in 0..LOW_MEMORY_FRAMES {
        if frames::is_free_frame(frame) {
            low_free += 1;
        }
    }
    let zero_refused = frames::free_frame(0) == Err(FreeError::Reserved);
    let zero_in_sample = sample[..count].iter().any(|p| *p < FRAME_SIZE);
    let low_ok = low_free == 0 && zero_refused && !zero_in_sample;
    kprintln!(
        "FORGEFRAME: m1b low-memory frames={} free={} frame0-free-refused={} frame0-in-sample={} pass={}",
        LOW_MEMORY_FRAMES,
        low_free,
        yes_no(zero_refused),
        yes_no(zero_in_sample),
        yes_no(low_ok)
    );
    ok &= report(low_ok, "low-memory");

    // 4c. Fail-closed re-entry: while one call holds the allocator, every
    //     nested entry point must refuse instead of aliasing its state.
    let reentry = frames::reentry_probe();
    kprintln!(
        "FORGEFRAME: m1b reentry nested-alloc=blocked nested-stats=blocked nested-free=busy nested-query=blocked pass={}",
        yes_no(reentry)
    );
    ok &= report(reentry, "reentry");

    // 5. Invalid frees on the real allocator, each with no state change.
    let before = frames::stats().unwrap_or(initial);
    let unaligned = frames::free_frame(initial.managed_end - FRAME_SIZE + 8) == Err(FreeError::Unaligned);
    let out_of_range = frames::free_frame(initial.managed_end + FRAME_SIZE) == Err(FreeError::OutOfRange);
    let not_eligible_frame = frames::first_ineligible_frame();
    let not_eligible = not_eligible_frame
        .is_some_and(|frame| frames::free_frame(frame * FRAME_SIZE) == Err(FreeError::NotEligible));
    let already_free = frames::free_frame(sample[0]) == Err(FreeError::AlreadyFree);
    let after = frames::stats().unwrap_or(initial);
    let unchanged = before.free == after.free && before.allocated == after.allocated;
    kprintln!(
        "FORGEFRAME: m1b invalid-frees unaligned={} out-of-range={} not-eligible={} already-free={} reserved={} state-unchanged={}",
        yes_no(unaligned),
        yes_no(out_of_range),
        yes_no(not_eligible),
        yes_no(already_free),
        yes_no(reserved_ok),
        yes_no(unchanged)
    );
    let _ = not_eligible_frame;
    ok &= report(
        unaligned && out_of_range && not_eligible && already_free && unchanged,
        "invalid-frees",
    );

    // 6. CR3 is Limine's and M1B never writes it.
    let cr3_after = cpu::read_cr3();
    kprintln!(
        "FORGEFRAME: m1b cr3 before=0x{:x} after=0x{:x} unchanged={}",
        cr3_before,
        cr3_after,
        yes_no(cr3_before == cr3_after)
    );
    ok &= report(cr3_before == cr3_after, "cr3");

    // 6b. Full sweep: allocate every free frame, prove no reserved frame (and
    //     no frame below 1 MiB) is ever returned, then free every frame and
    //     recover the exact count. This is the exhaustive form of the 32-frame
    //     sample and the bitmap-aliasing regression.
    let sweep = full_sweep(initial);
    ok &= report(sweep, "sweep");

    // 7. Final accounting.
    let final_stats = frames::stats().unwrap_or(initial);
    let accounting = final_stats.consistent
        && final_stats.free == initial.free
        && final_stats.allocated == initial.allocated
        && final_stats.eligible == initial.eligible
        && final_stats.reserved == initial.reserved;
    kprintln!(
        "FORGEFRAME: m1b accounting eligible={} reserved={} free={} allocated={} consistent={}",
        final_stats.eligible,
        final_stats.reserved,
        final_stats.free,
        final_stats.allocated,
        yes_no(accounting)
    );
    ok &= report(accounting, "accounting");

    ok
}

fn full_sweep(initial: Stats) -> bool {
    let bitmap = frames::bitmap_reservation();
    let mut allocated = 0u64;
    let mut reserved_returned = 0u64;
    let mut zero_returned = 0u64;
    while let Some(physical) = frames::alloc_frame() {
        allocated += 1;
        let frame = physical / FRAME_SIZE;
        if frame == 0 {
            zero_returned += 1;
        }
        let in_bitmap = bitmap
            .is_some_and(|b| frame >= b.start_frame && frame < b.end_frame);
        if frames::is_reserved_frame(frame) || in_bitmap {
            reserved_returned += 1;
        }
    }
    let exhausted = frames::stats().unwrap_or(initial);

    let mut freed = 0u64;
    let mut protected = 0u64;
    for frame in 0..initial.managed_end / FRAME_SIZE {
        match frames::free_frame(frame * FRAME_SIZE) {
            Ok(()) => freed += 1,
            // The page tables are kernel-owned; `free` must reject them even
            // with a valid physical address. This is the test's own guarantee
            // that it cannot return the tables it runs on to the free list.
            Err(frames::FreeError::Owned) => protected += 1,
            Err(_) => {}
        }
    }
    let recovered = frames::stats().unwrap_or(initial);

    let ok = allocated == initial.free
        && reserved_returned == 0
        && zero_returned == 0
        && freed == allocated
        && protected == initial.allocated
        && exhausted.free == 0
        && exhausted.allocated == initial.allocated + initial.free
        && recovered.free == initial.free
        && recovered.allocated == initial.allocated;
    kprintln!(
        "FORGEFRAME: m1b sweep allocated={} expected={} reserved-returned={} frame-zero-returned={} freed={} protected={} free={} expected-free={} exhausted={} pass={}",
        allocated,
        initial.free,
        reserved_returned,
        zero_returned,
        freed,
        protected,
        recovered.free,
        initial.free,
        yes_no(exhausted.free == 0),
        yes_no(ok)
    );
    ok
}

fn report(ok: bool, what: &'static str) -> bool {
    if !ok {
        kprintln!("FORGEFRAME: m1b FAIL {}", what);
    }
    ok
}

pub fn run() -> ! {
    let fixture = bounded_fixture() & frame_zero_fixture();
    let real = real_map();
    let ok = fixture && real;
    if ok {
        kprintln!("FORGEFRAME: m1b frame-test PASS");
    } else {
        kprintln!("FORGEFRAME: m1b frame-test FAIL");
    }
    kprintln!(
        "FORGEFRAME: m1b exit via port 0xf4 (test image, code 0x{:x})",
        if ok { FRAME_EXIT_OK } else { FRAME_EXIT_FAIL }
    );
    // SAFETY: this image is built with `qemu-test-exit`, so the device exists.
    unsafe { qemu_test_exit(if ok { FRAME_EXIT_OK } else { FRAME_EXIT_FAIL }) }
}

fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}
