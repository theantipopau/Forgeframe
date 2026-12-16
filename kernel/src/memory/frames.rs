//! Milestone 1B: single-core 4 KiB physical frame allocator.
//!
//! # What is managed
//!
//! The allocator manages one physical window `[0, managed_end)`, where
//! `managed_end` is the highest end of a Limine `USABLE` range, rounded down to
//! a frame and capped at [`MAX_MANAGED_BYTES`]. It is derived from usable
//! memory only: a framebuffer or a reserved MMIO entry above RAM never enlarges
//! it, and the 1 TiB reserved hole at `0xfd00000000` in this VM is ignored.
//!
//! A frame is **eligible** only when all 4096 bytes lie inside a single
//! `USABLE` entry. Partial frames at a range edge are not admitted, and ranges
//! with an overflow, a zero length, or an overlap are rejected before anything
//! is published.
//!
//! `bootloader-reclaimable`, `acpi-reclaimable`, `acpi-nvs`, `framebuffer`,
//! `reserved`, `reserved-mapped`, `bad-memory` and `kernel-and-modules` are
//! never admitted. M1B does not reclaim bootloader memory: Limine's page
//! tables, its own structures, the boot stack and the tail of this kernel's
//! `.bss` live there.
//!
//! # State
//!
//! Two bitmaps, one bit per frame of the managed window:
//!
//! * `eligible` — immutable after `admit`. 1 means the map admits the frame.
//! * `used` — starts at 1 for **every** frame, so nothing is available until it
//!   is deliberately admitted. A frame becomes 0 only when it is eligible and
//!   not reserved.
//!
//! Eligibility and allocation state are therefore separate: `free` can reject
//! an ineligible frame even if its `used` bit is clear, and a reserved frame
//! stays used even though it is eligible.
//!
//! The bitmaps are sized from the managed range (`ceil(frames / 8)` bytes each),
//! not from a constant and not from the highest address in the map. They are
//! placed in the first contiguous run of eligible frames whose direct-map alias
//! the page-table walk confirms writable, and that run is reserved **before**
//! the allocator is published. The metadata limit is
//! [`MAX_MANAGED_BYTES`]: a map whose usable span is larger fails the boot with
//! a clear message instead of allocating an unbounded bitmap.
//!
//! # Exclusions
//!
//! Map-derived: the kernel image, the bootloader's page tables and live data,
//! the boot stack, the framebuffer and every ACPI or reserved range are outside
//! `USABLE`, so no code path can return them.
//!
//! Explicit: the bitmap's own frames and `[0, 1 MiB)` low memory. Both are
//! eligible by the map, so they are recorded as reservations and counted as
//! `reserved`, not as free.
//!
//! Kernel-owned: a frame allocated for a live kernel object can be claimed with
//! [`claim_frame`]. M1C claims every page-table frame and M1F claims every
//! kernel-stack frame. A claimed frame stays counted as allocated and `free`
//! returns [`FreeError::Owned`] for it, so a caller holding its physical address
//! still cannot return it to the free set.
//!
//! Verified before publication: every frame of the kernel image, GDT, TSS, IDT,
//! IST stacks, boot stack, active page tables and framebuffer is checked and
//! must not be free. A single contradiction fails the boot.
//!
//! # Concurrency and aliasing
//!
//! Single core, interrupts disabled. Access is serialised by one atomic `BUSY`
//! flag: every public entry point acquires it, runs one operation, and releases
//! it. No `&FrameRange`, `&[u8]` bitmap, or `&'static` state is ever handed out.
//! The only references to the range and its bitmaps live inside that one call.
//!
//! A nested call (same core, deeper stack: an exception handler that faults again
//! while an allocator call is running) sees `BUSY` set and fails closed instead of
//! creating a second mutable reference: `alloc` returns `None`, `free` returns
//! [`FreeError::Busy`], and every query returns `None`/`false`. Exception
//! handlers in this kernel never call the allocator, so this path cannot run
//! today; it exists so a future one cannot silently alias.
//!
//! `init` takes the same flag. It refuses a second call, and a fault during
//! initialisation leaves the flag set, so nothing can use a half-built allocator.
//!
//! # Physical frame 0 and low memory
//!
//! Frame 0 is never metadata and is never allocated: the low-memory reservation
//! starts at 0, and `alloc` skips absolute frame 0 even if a reservation were
//! lost. Frames below 1 MiB are reserved as `low-memory` for a future AP start
//! trampoline. They stay eligible by the map (the host gate can check that), but
//! they are never free. The bitmap is placed at or above 1 MiB.

// A normal image publishes the allocator and M1C allocates page tables from it;
// the rest of the API is exercised by the `m1b-frame-test` image. Do not let the
// unused `pub` items look like neglect in the build log.
#![cfg_attr(not(feature = "m1b-frame-test"), allow(dead_code))]

use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::x86_64::{cpu, paging};
use crate::kprintln;
use crate::limine::{self, memmap_type, MemmapResponse};

/// Physical frame size. This is the only allocation granularity in M1B.
pub const FRAME_SIZE: u64 = 4096;

/// Metadata limit. The usable span may not exceed this, because the bitmaps are
/// `2 * ceil(frames / 8)` bytes and must stay bounded.
pub const MAX_MANAGED_BYTES: u64 = 4 * 1024 * 1024 * 1024;

/// Upper bound on explicit reservations. M1B needs two (low memory and the
/// bitmap); the page tables use the owned list instead.
const MAX_RESERVATIONS: usize = 4;

/// Cap on map entries, so a corrupt response cannot cause a huge scan.
const MAX_MAP_ENTRIES: u64 = 1024;

/// Low memory kept out of general allocation: `[0, 1 MiB)`.
///
/// Frame 0 is never used for metadata and never returned by `alloc`. The rest is
/// held for a future AP start trampoline (real mode needs identity-mapped low
/// memory). Nothing builds that trampoline yet.
pub const LOW_MEMORY_BYTES: u64 = 1024 * 1024;

/// Frames covered by [`LOW_MEMORY_BYTES`].
pub const LOW_MEMORY_FRAMES: u64 = LOW_MEMORY_BYTES / FRAME_SIZE;

/// One explicit reservation, in absolute frame indexes, half-open.
#[derive(Clone, Copy)]
pub struct Reservation {
    pub start_frame: u64,
    pub end_frame: u64,
    pub name: &'static str,
}

/// Why a frame was not freed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FreeError {
    NotReady,
    Busy,
    Unaligned,
    OutOfRange,
    NotEligible,
    Reserved,
    /// Allocated by the kernel for a live object (for example a page table).
    Owned,
    AlreadyFree,
}

/// Frame counts. All values are frames, not bytes.
#[derive(Clone, Copy)]
pub struct Stats {
    pub managed_end: u64,
    pub total: u64,
    pub eligible: u64,
    pub reserved: u64,
    pub free: u64,
    pub allocated: u64,
    pub unavailable: u64,
    pub consistent: bool,
    pub ready: bool,
}

/// A frame range backed by two caller-owned bitmaps.
///
/// The real allocator uses one instance over the managed window; the test
/// fixture uses a separate instance over a small synthetic space, so a fixture
/// bug cannot corrupt the real state.
pub struct FrameRange {
    base_frame: u64,
    frame_count: u64,
    eligible: *mut u8,
    used: *mut u8,
    bitmap_bytes: usize,
    reservations: [Reservation; MAX_RESERVATIONS],
    reservation_count: usize,
    eligible_count: u64,
    reserved_count: u64,
    free_count: u64,
    allocated_count: u64,
    next_hint: u64,
    ready: bool,
}

impl FrameRange {
    /// Create a range over `frame_count` frames starting at `base_frame`.
    ///
    /// The bitmaps must each hold at least `ceil(frame_count / 8)` bytes. The
    /// range starts unavailable: call [`admit`](Self::admit).
    pub fn new(
        base_frame: u64,
        frame_count: u64,
        eligible: *mut u8,
        used: *mut u8,
        bitmap_bytes: usize,
    ) -> Self {
        Self {
            base_frame,
            frame_count,
            eligible,
            used,
            bitmap_bytes,
            reservations: [Reservation {
                start_frame: 0,
                end_frame: 0,
                name: "",
            }; MAX_RESERVATIONS],
            reservation_count: 0,
            eligible_count: 0,
            reserved_count: 0,
            free_count: 0,
            allocated_count: 0,
            next_hint: 0,
            ready: false,
        }
    }

    pub fn base_frame(&self) -> u64 {
        self.base_frame
    }

    pub fn frame_count(&self) -> u64 {
        self.frame_count
    }

    /// Record a reservation. Returns false on overlap with an existing one, on
    /// an empty or reversed range, or when the table is full.
    pub fn add_reservation(&mut self, name: &'static str, start: u64, end: u64) -> bool {
        if end <= start || self.reservation_count == MAX_RESERVATIONS {
            return false;
        }
        for existing in &self.reservations[..self.reservation_count] {
            if start < existing.end_frame && existing.start_frame < end {
                return false;
            }
        }
        self.reservations[self.reservation_count] = Reservation {
            start_frame: start,
            end_frame: end,
            name,
        };
        self.reservation_count += 1;
        true
    }

    pub fn reservations(&self) -> &[Reservation] {
        &self.reservations[..self.reservation_count]
    }

    pub fn is_reserved(&self, frame: u64) -> bool {
        self.reservations[..self.reservation_count]
            .iter()
            .any(|r| frame >= r.start_frame && frame < r.end_frame)
    }

    /// ADmit frames: every frame starts used, and only frames the predicate
    /// accepts and that are not reserved become free.
    ///
    /// The predicate receives an absolute frame index and must be pure.
    pub fn admit(&mut self, mut is_eligible: impl FnMut(u64) -> bool) {
        self.ready = false;
        self.eligible_count = 0;
        self.reserved_count = 0;
        self.free_count = 0;
        self.allocated_count = 0;
        self.next_hint = 0;

        // SAFETY: the caller guaranteed `bitmap_bytes` writable bytes behind
        // each pointer, and the sizes are the ones passed to `new`.
        unsafe {
            ptr::write_bytes(self.used, 0xff, self.bitmap_bytes);
            ptr::write_bytes(self.eligible, 0x00, self.bitmap_bytes);
        }

        for index in 0..self.frame_count {
            let frame = self.base_frame + index;
            if !is_eligible(frame) {
                continue;
            }
            // SAFETY: `index` is inside the bitmap.
            unsafe { set_bit(self.eligible, index, true) };
            self.eligible_count += 1;
            if self.is_reserved(frame) {
                self.reserved_count += 1;
            } else {
                // SAFETY: as above.
                unsafe { set_bit(self.used, index, false) };
                self.free_count += 1;
            }
        }

        self.ready = self.eligible_count == self.reserved_count + self.free_count;
    }

    pub fn stats(&self) -> Stats {
        Stats {
            managed_end: (self.base_frame + self.frame_count) * FRAME_SIZE,
            total: self.frame_count,
            eligible: self.eligible_count,
            reserved: self.reserved_count,
            free: self.free_count,
            allocated: self.allocated_count,
            unavailable: self.frame_count - self.eligible_count,
            consistent: self.eligible_count
                == self.reserved_count + self.free_count + self.allocated_count,
            ready: self.ready,
        }
    }

    /// True when the frame is eligible, unreserved and not allocated.
    pub fn is_free(&self, frame: u64) -> bool {
        let Some(index) = self.index_of(frame) else {
            return false;
        };
        // SAFETY: `index` is inside the bitmap.
        unsafe {
            get_bit(self.eligible, index)
                && !get_bit(self.used, index)
                && !self.is_reserved(frame)
        }
    }

    /// True when the frame is eligible, not reserved, and marked used.
    pub fn is_allocated(&self, frame: u64) -> bool {
        let Some(index) = self.index_of(frame) else {
            return false;
        };
        // SAFETY: `index` is inside the bitmap.
        unsafe {
            get_bit(self.eligible, index) && get_bit(self.used, index) && !self.is_reserved(frame)
        }
    }

    /// True when the map admits the frame, regardless of allocation state.
    pub fn is_eligible(&self, frame: u64) -> bool {
        let Some(index) = self.index_of(frame) else {
            return false;
        };
        // SAFETY: `index` is inside the bitmap.
        unsafe { get_bit(self.eligible, index) }
    }

    fn index_of(&self, frame: u64) -> Option<u64> {
        if frame < self.base_frame {
            return None;
        }
        let index = frame - self.base_frame;
        if index >= self.frame_count {
            return None;
        }
        Some(index)
    }

    /// Allocate one frame. Returns its physical address, 4 KiB aligned.
    pub fn alloc(&mut self) -> Option<u64> {
        if !self.ready {
            return None;
        }
        let mut index = self.next_hint;
        while index < self.frame_count {
            // Frame 0 is never allocatable, independent of the reservation
            // table. This is a hard rule, not a policy the caller can drop.
            if self.base_frame == 0 && index == 0 {
                index = 1;
                continue;
            }
            // SAFETY: `index` is inside the bitmap.
            let (eligible, used) = unsafe {
                (get_bit(self.eligible, index), get_bit(self.used, index))
            };
            if eligible && !used {
                // SAFETY: as above.
                unsafe { set_bit(self.used, index, true) };
                self.free_count -= 1;
                self.allocated_count += 1;
                self.next_hint = index + 1;
                return Some((self.base_frame + index) * FRAME_SIZE);
            }
            index += 1;
        }
        self.next_hint = self.frame_count;
        None
    }

    /// Free one frame. On error no bit and no count changes.
    pub fn free(&mut self, physical: u64) -> Result<(), FreeError> {
        if !self.ready {
            return Err(FreeError::NotReady);
        }
        if physical % FRAME_SIZE != 0 {
            return Err(FreeError::Unaligned);
        }
        let frame = physical / FRAME_SIZE;
        if frame == 0 {
            return Err(FreeError::Reserved);
        }
        let Some(index) = self.index_of(frame) else {
            return Err(FreeError::OutOfRange);
        };
        // SAFETY: `index` is inside the bitmap.
        let (eligible, used) = unsafe {
            (get_bit(self.eligible, index), get_bit(self.used, index))
        };
        if !eligible {
            return Err(FreeError::NotEligible);
        }
        if self.is_reserved(frame) {
            return Err(FreeError::Reserved);
        }
        if !used {
            return Err(FreeError::AlreadyFree);
        }
        // SAFETY: as above.
        unsafe { set_bit(self.used, index, false) };
        self.free_count += 1;
        self.allocated_count -= 1;
        if index < self.next_hint {
            self.next_hint = index;
        }
        Ok(())
    }
}

/// True when the whole frame is inside `base..base+length`, with no overflow.
pub fn frame_complete_in(base: u64, length: u64, frame: u64) -> bool {
    let Some(end) = base.checked_add(length) else {
        return false;
    };
    let Some(frame_end) = frame.checked_add(FRAME_SIZE) else {
        return false;
    };
    base <= frame && frame_end <= end
}

/// Validate a list of `(base, length)` ranges before any of them is used.
///
/// Rejects zero lengths, `base + length` overflow, and overlapping ranges.
pub fn validate_entries(entries: &[(u64, u64)]) -> Result<(), &'static str> {
    for (base, length) in entries.iter() {
        if *length == 0 {
            return Err("zero-length range");
        }
        if base.checked_add(*length).is_none() {
            return Err("base + length overflows");
        }
    }
    for (index, (base, length)) in entries.iter().enumerate() {
        let end = base + length;
        for (other_base, other_length) in entries.iter().skip(index + 1) {
            let other_end = other_base + other_length;
            if *base < other_end && *other_base < end {
                return Err("overlapping ranges");
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Global allocator.
// ---------------------------------------------------------------------------

static mut GLOBAL: Option<FrameRange> = None;

/// Frames the kernel has claimed for a live object. The list is append-only.
/// It covers page tables, the kernel stack, and (M1G) every heap page, up to the
/// 16 MiB heap cap plus room for its page tables. `free` rejects an entry before
/// it looks at the bitmaps, so a live page table, stack page or heap page cannot
/// be returned to the free set and handed out again.
const MAX_OWNED_FRAMES: usize = 4608;
static mut OWNED_FRAMES: [u64; MAX_OWNED_FRAMES] = [0; MAX_OWNED_FRAMES];
static mut OWNED_COUNT: usize = 0;

/// True when `frame` (an absolute frame index) is kernel-owned.
pub fn is_owned_frame(frame: u64) -> bool {
    // SAFETY: single core, interrupts disabled. The array is append-only and
    // the count only grows.
    let count = unsafe { OWNED_COUNT };
    for index in 0..count {
        // SAFETY: `index` is below the recorded count.
        if unsafe { OWNED_FRAMES[index] } == frame {
            return true;
        }
    }
    false
}

/// Claim an already allocated frame for a kernel object.
///
/// Returns false when the address is unaligned, when the frame is not currently
/// allocated to the caller, or when the owned list is full. Claiming the same
/// frame twice is accepted.
pub fn claim_frame(physical: u64) -> bool {
    if physical % FRAME_SIZE != 0 {
        return false;
    }
    let frame = physical / FRAME_SIZE;
    if is_owned_frame(frame) {
        return true;
    }
    if !with_range(|range| range.is_allocated(frame)).unwrap_or(false) {
        return false;
    }
    // SAFETY: single core, interrupts disabled. `with_range` has returned, so
    // nothing else touches the allocator lists; an exception handler cannot
    // allocate, and the append is the only write.
    unsafe {
        if OWNED_COUNT == MAX_OWNED_FRAMES {
            return false;
        }
        OWNED_FRAMES[OWNED_COUNT] = frame;
        OWNED_COUNT += 1;
    }
    true
}

/// Set for the whole of one allocator call. See the module section
/// "Concurrency and aliasing". An atomic is used instead of a plain flag so the
/// compiler cannot reorder the guarded access across the acquire/release pair.
static BUSY: AtomicBool = AtomicBool::new(false);

/// Run `f` with the one live `&mut FrameRange`, or fail closed.
///
/// Returns `None` when `BUSY` is already set (nested or re-entrant call) or when
/// the allocator has not been published. It never waits and never spins: on a
/// single core a spin would deadlock behind the interrupted call.
fn with_range<T>(f: impl FnOnce(&mut FrameRange) -> T) -> Option<T> {
    if BUSY
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        return None;
    }

    // SAFETY: `BUSY` is held for this whole call, so this is the only live
    // reference to GLOBAL and to the bitmaps it points at. The closure cannot
    // get a second one: a nested call stops at the check above.
    let slot = unsafe { &mut *ptr::addr_of_mut!(GLOBAL) };
    let result = slot.as_mut().map(f);

    BUSY.store(false, Ordering::Release);
    result
}

/// Allocate one physical frame, or `None` when exhausted, not ready, or called
/// from inside another allocator call.
pub fn alloc_frame() -> Option<u64> {
    with_range(|range| range.alloc()).flatten()
}

/// Free one physical frame. Rejects anything the allocator does not own, and
/// returns [`FreeError::Busy`] on a nested call.
pub fn free_frame(physical: u64) -> Result<(), FreeError> {
    if physical % FRAME_SIZE == 0 && is_owned_frame(physical / FRAME_SIZE) {
        return Err(FreeError::Owned);
    }
    match with_range(|range| range.free(physical)) {
        Some(result) => result,
        None if BUSY.load(Ordering::Relaxed) => Err(FreeError::Busy),
        None => Err(FreeError::NotReady),
    }
}

/// Current counts, or `None` before `init` or during another call.
pub fn stats() -> Option<Stats> {
    with_range(|range| range.stats())
}

/// True when the frame is currently allocatable.
pub fn is_free_frame(frame: u64) -> bool {
    with_range(|range| range.is_free(frame)).unwrap_or(false)
}

/// True when the frame is covered by an explicit reservation.
pub fn is_reserved_frame(frame: u64) -> bool {
    with_range(|range| range.is_reserved(frame)).unwrap_or(false)
}

/// The bitmap's reservation, if the allocator is published.
pub fn bitmap_reservation() -> Option<Reservation> {
    with_range(|range| {
        range
            .reservations()
            .iter()
            .find(|r| r.name == "bitmap")
            .copied()
    })
    .flatten()
}

/// First frame inside the managed window that the map does not admit. Used by
/// the test image to exercise `NotEligible`; `None` when every frame is
/// eligible.
pub fn first_ineligible_frame() -> Option<u64> {
    with_range(|range| {
        (range.base_frame()..range.base_frame() + range.frame_count())
            .find(|frame| !range.is_eligible(*frame))
    })
    .flatten()
}

/// Test-only regression for the fail-closed guard: while one allocator call
/// holds `BUSY`, every nested entry point must refuse to touch the state.
#[cfg(feature = "m1b-frame-test")]
pub fn reentry_probe() -> bool {
    with_range(|_range| {
        let alloc_blocked = alloc_frame().is_none();
        let stats_blocked = stats().is_none();
        let free_blocked = free_frame(0) == Err(FreeError::Busy);
        let query_blocked = !is_reserved_frame(0);
        alloc_blocked && stats_blocked && free_blocked && query_blocked
    })
    .unwrap_or(false)
}

// ---------------------------------------------------------------------------
// Initialisation.
// ---------------------------------------------------------------------------

/// Build and publish the allocator. Returns false after printing a `FATAL`
/// line; the caller must not continue in that case.
///
/// # Safety
/// Must run once, at CPL0, single core, with interrupts disabled, after the
/// GDT/IDT are installed and before any allocation.
pub unsafe fn init(hhdm: Option<u64>) -> bool {
    if BUSY
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        kprintln!("FORGEFRAME: FATAL: frames init called twice or re-entered");
        return false;
    }

    let Some(hhdm) = hhdm else {
        kprintln!("FORGEFRAME: FATAL: frames unavailable: no direct map to place or read the bitmaps");
        return false;
    };
    let Some(map) = limine::memmap() else {
        kprintln!("FORGEFRAME: FATAL: frames unavailable: no bootloader memory map");
        return false;
    };

    kprintln!("FORGEFRAME: frames init (single core, interrupts disabled, no lock, no reclaim)");

    // 1. Validate every entry before using any of them. A malformed or
    //    overlapping map is a boot failure, not something to work around.
    if let Err(reason) = validate_map(map) {
        kprintln!(
            "FORGEFRAME: FATAL: frames map rejected: {} (entry count {})",
            reason,
            map.entry_count
        );
        return false;
    }
    kprintln!(
        "FORGEFRAME: frames map validated entries={} (no zero length, no overflow, no overlap)",
        map.entry_count
    );

    // 2. Managed window: usable memory only.
    let mut highest: u64 = 0;
    for index in 0..map.entry_count {
        let Some(entry) = entry_at(map, index) else {
            continue;
        };
        if entry.type_ == memmap_type::USABLE {
            let end = entry.base + entry.length;
            if end > highest {
                highest = end;
            }
        }
    }
    if highest == 0 {
        kprintln!("FORGEFRAME: FATAL: frames map has no usable range");
        return false;
    }
    if highest > MAX_MANAGED_BYTES {
        kprintln!(
            "FORGEFRAME: FATAL: usable memory ends at 0x{:x}, above the {} MiB metadata limit (raise MAX_MANAGED_BYTES or reduce the bitmap scope)",
            highest,
            MAX_MANAGED_BYTES / (1024 * 1024)
        );
        return false;
    }
    let managed_end = highest & !(FRAME_SIZE - 1);
    let frame_count = managed_end / FRAME_SIZE;
    if frame_count == 0 {
        kprintln!("FORGEFRAME: FATAL: managed window holds no complete frames");
        return false;
    }

    // 3. Fixed-size metadata derived from the managed range.
    let bitmap_bytes = ((frame_count + 7) / 8) as usize;
    let frames_per_bitmap = (bitmap_bytes as u64 + FRAME_SIZE - 1) / FRAME_SIZE;
    let need = frames_per_bitmap * 2;

    kprintln!(
        "FORGEFRAME: frames managed base=0x0 end=0x{:x} frames={} limit={} MiB bitmap-bytes={} bitmap-frames={}",
        managed_end,
        frame_count,
        MAX_MANAGED_BYTES / (1024 * 1024),
        bitmap_bytes,
        frames_per_bitmap
    );

    // 4. Place both bitmaps at or above 1 MiB, in the first run of map-eligible
    //    frames whose direct-map alias the page-table walk confirms writable.
    let Some(run) = find_bitmap_run(map, frame_count, need, hhdm) else {
        kprintln!(
            "FORGEFRAME: FATAL: no contiguous {} eligible frame(s) above 1 MiB with a writable direct-map alias for the bitmaps",
            need
        );
        return false;
    };
    let eligible_phys = run * FRAME_SIZE;
    let used_phys = eligible_phys + frames_per_bitmap * FRAME_SIZE;
    kprintln!(
        "FORGEFRAME: frames bitmap eligible-phys=0x{:x} used-phys=0x{:x} frames={}+{} hhdm=verified writable=yes",
        eligible_phys,
        used_phys,
        frames_per_bitmap,
        frames_per_bitmap
    );

    // 5. Build the range, reserve the bitmaps before admitting anything, then
    //    admit only complete frames in USABLE ranges.
    //
    // SAFETY: the run is `need` contiguous map-eligible frames, the walk
    // verified that `hhdm + eligible_phys .. hhdm + used_phys + bitmap size` is
    // mapped writable, and no other code uses those physical frames.
    // SAFETY: `eligible_phys` is at or above 1 MiB, the run is `need`
    // contiguous map-eligible frames, the walk verified that the direct-map
    // alias of both bitmaps is present and writable, and no allocator-returned
    // frame can alias them because both reservations are installed before the
    // range is published. The frames are not references: only `*mut u8` writes
    // touch them, and only inside `with_range`.
    let mut range = FrameRange::new(
        0,
        frame_count,
        (hhdm + eligible_phys) as *mut u8,
        (hhdm + used_phys) as *mut u8,
        bitmap_bytes,
    );
    if !range.add_reservation("low-memory", 0, LOW_MEMORY_FRAMES) {
        kprintln!("FORGEFRAME: FATAL: could not reserve low memory");
        return false;
    }
    // The local APIC MMIO page must never become an allocatable frame. In QEMU
    // it sits at 0xFEE00000, far above the managed window, so the window already
    // excludes it; when a machine has enough RAM for it to fall inside, reserve
    // it explicitly. This must happen before `admit`, or the frame is already
    // free.
    if let Some(apic_base) = cpu::apic_base() {
        let frame = apic_base / FRAME_SIZE;
        if frame < frame_count {
            if !range.add_reservation("apic", frame, frame + 1) {
                kprintln!("FORGEFRAME: FATAL: could not reserve the local APIC frame");
                return false;
            }
            kprintln!(
                "FORGEFRAME: frames reserved object=apic base=0x{:x} frames=1 source=ia32-apic-base",
                apic_base
            );
        } else {
            kprintln!(
                "FORGEFRAME: frames apic frame=0x{:x} inside-managed-window=no note=window-already-excludes-it",
                frame
            );
        }
    }
    if !range.add_reservation("bitmap", run, run + need) {
        kprintln!("FORGEFRAME: FATAL: could not reserve the bitmap frames");
        return false;
    }
    range.admit(|frame| {
        frame_complete_in(0, managed_end, frame * FRAME_SIZE)
            && frame_complete_in_usable(map, frame * FRAME_SIZE)
    });

    let stats = range.stats();
    kprintln!(
        "FORGEFRAME: frames low-memory limit=0x{:x} frames={} policy=reserved-never-allocate reason=frame-zero-and-ap-trampoline",
        LOW_MEMORY_BYTES,
        LOW_MEMORY_FRAMES
    );
    let low_eligible = (0..LOW_MEMORY_FRAMES)
        .filter(|frame| range.is_eligible(*frame))
        .count() as u64;
    kprintln!(
        "FORGEFRAME: frames reserved object=low-memory base=0x0 frames={} eligible={} source=explicit",
        LOW_MEMORY_FRAMES,
        low_eligible
    );
    let bitmap_eligible = (run..run + need)
        .filter(|frame| range.is_eligible(*frame))
        .count() as u64;
    kprintln!(
        "FORGEFRAME: frames reserved object=bitmap base=0x{:x} frames={} eligible={} source=explicit",
        eligible_phys,
        need,
        bitmap_eligible
    );
    if !stats.consistent || !stats.ready {
        kprintln!(
            "FORGEFRAME: FATAL: frames admission is inconsistent (eligible={} reserved={} free={} allocated={})",
            stats.eligible,
            stats.reserved,
            stats.free,
            stats.allocated
        );
        return false;
    }

    // 6. Prove the protected objects cannot be returned.
    let cr3 = cpu::read_cr3();
    if !verify_objects(map, &range, hhdm, cr3) {
        kprintln!("FORGEFRAME: FATAL: a required exclusion could not be established");
        return false;
    }

    // 7. Publish only now.
    let summary = stats;
    // SAFETY: `BUSY` is held (taken at entry), so this is the only access to
    // GLOBAL. The range, its reservations, and its verified bitmaps are fully
    // built; nothing can observe a half-published allocator.
    unsafe { *ptr::addr_of_mut!(GLOBAL) = Some(range) };
    BUSY.store(false, Ordering::Release);

    kprintln!(
        "FORGEFRAME: frames summary managed=0x0..0x{:x} total={} eligible={} reserved={} free={} unavailable={} allocated={} consistent=yes",
        summary.managed_end,
        summary.total,
        summary.eligible,
        summary.reserved,
        summary.free,
        summary.unavailable,
        summary.allocated
    );
    kprintln!(
        "FORGEFRAME: frames cr3=0x{:x} (read only here; M1C builds and switches later)",
        cr3
    );
    true
}

fn entry_at(map: &MemmapResponse, index: u64) -> Option<&'static limine::MemmapEntry> {
    // SAFETY: `index` is below `entry_count`, which `validate_map` bounded, and
    // the bootloader wrote the array before handoff. It is never mutated.
    unsafe {
        let pointer = *map.entries.add(index as usize);
        if pointer.is_null() {
            None
        } else {
            Some(&*pointer)
        }
    }
}

fn validate_map(map: &MemmapResponse) -> Result<(), &'static str> {
    if map.entries.is_null() || map.entry_count == 0 {
        return Err("empty or missing entry array");
    }
    if map.entry_count > MAX_MAP_ENTRIES {
        return Err("too many entries");
    }
    for index in 0..map.entry_count {
        let Some(entry) = entry_at(map, index) else {
            return Err("null entry");
        };
        if entry.length == 0 {
            return Err("zero-length range");
        }
        if entry.base.checked_add(entry.length).is_none() {
            return Err("base + length overflows");
        }
    }
    for index in 0..map.entry_count {
        let Some(first) = entry_at(map, index) else {
            return Err("null entry");
        };
        let first_end = first.base + first.length;
        for other in index + 1..map.entry_count {
            let Some(second) = entry_at(map, other) else {
                return Err("null entry");
            };
            let second_end = second.base + second.length;
            if first.base < second_end && second.base < first_end {
                return Err("overlapping ranges");
            }
        }
    }
    Ok(())
}

/// True when the whole frame sits inside one `USABLE` entry.
fn frame_complete_in_usable(map: &MemmapResponse, physical: u64) -> bool {
    for index in 0..map.entry_count {
        let Some(entry) = entry_at(map, index) else {
            continue;
        };
        if entry.type_ != memmap_type::USABLE {
            continue;
        }
        if frame_complete_in(entry.base, entry.length, physical) {
            return true;
        }
    }
    false
}

/// Short name of the map entry that contains `physical`, or `outside-map`.
fn map_type_at(map: &MemmapResponse, physical: u64) -> &'static str {
    for index in 0..map.entry_count {
        let Some(entry) = entry_at(map, index) else {
            continue;
        };
        if physical >= entry.base && physical < entry.base + entry.length {
            return memmap_type::name(entry.type_);
        }
    }
    "outside-map"
}

/// Every distinct map type touched by `physical..physical+bytes`, up to two.
fn map_types_in(map: &MemmapResponse, physical: u64, bytes: u64) -> (&'static str, &'static str) {
    let first = map_type_at(map, physical);
    let last = map_type_at(map, physical.saturating_add(bytes.saturating_sub(1)));
    (first, last)
}

fn find_bitmap_run(
    map: &MemmapResponse,
    frame_count: u64,
    need: u64,
    hhdm: u64,
) -> Option<u64> {
    let mut run = 0u64;
    // Never place metadata in the reserved low-memory window.
    for frame in LOW_MEMORY_FRAMES..frame_count {
        if frame_complete_in_usable(map, frame * FRAME_SIZE) {
            run += 1;
        } else {
            run = 0;
        }
        if run == need {
            let start = frame + 1 - need;
            if hhdm_range_writable(hhdm, start * FRAME_SIZE, need * FRAME_SIZE) {
                return Some(start);
            }
            run = 0;
        }
    }
    None
}

/// Ask the active page tables whether every byte of the direct-map alias is
/// present and writable. Both ends are checked, which is enough because the
/// HHDM maps physical memory with page-sized granularity.
fn hhdm_range_writable(hhdm: u64, physical: u64, bytes: u64) -> bool {
    let Some(virtual_base) = hhdm.checked_add(physical) else {
        return false;
    };
    let Some(last) = virtual_base.checked_add(bytes.saturating_sub(1)) else {
        return false;
    };
    let start = paging::probe(virtual_base, Some(hhdm));
    let end = paging::probe(last, Some(hhdm));
    start.walked && start.mapped && start.writable && end.walked && end.mapped && end.writable
}

// ---------------------------------------------------------------------------
// Object verification.
// ---------------------------------------------------------------------------

fn verify_objects(
    map: &MemmapResponse,
    range: &FrameRange,
    hhdm: u64,
    cr3: u64,
) -> bool {
    let mut ok = true;

    // Kernel image: every EXECUTABLE_AND_MODULES entry.
    for index in 0..map.entry_count {
        let Some(entry) = entry_at(map, index) else {
            continue;
        };
        if entry.type_ == memmap_type::EXECUTABLE_AND_MODULES {
            ok &= verify_physical(map, range, "kernel-image", entry.base, entry.length, "map");
        }
        if entry.type_ == memmap_type::FRAMEBUFFER {
            ok &= verify_physical(map, range, "framebuffer", entry.base, entry.length, "map");
        }
    }

    // Kernel-owned tables and stacks: translate through the active tables.
    let objects: [(&'static str, u64, u64); 5] = [
        ("gdt", crate::arch::x86_64::gdt::gdt_base(), 40),
        ("tss", crate::arch::x86_64::gdt::tss_base(), 104),
        ("idt", crate::arch::x86_64::idt::idt_base(), 4096),
        (
            "ist",
            crate::arch::x86_64::gdt::ist_base(),
            crate::arch::x86_64::gdt::ist_top() - crate::arch::x86_64::gdt::ist_base(),
        ),
        (
            "nmi-ist",
            crate::arch::x86_64::gdt::nmi_base(),
            crate::arch::x86_64::gdt::nmi_top() - crate::arch::x86_64::gdt::nmi_base(),
        ),
    ];
    for (name, virtual_base, bytes) in objects {
        ok &= verify_virtual(map, range, hhdm, name, virtual_base, bytes);
    }

    // Boot stack: the frame holding the current RSP must not be free. RSP is a
    // direct-map address here, so subtract the HHDM offset to get physical.
    let rsp = cpu::read_rsp();
    if rsp < hhdm {
        kprintln!(
            "FORGEFRAME: FATAL: frames boot-stack rsp=0x{:x} is below the direct map 0x{:x}",
            rsp,
            hhdm
        );
        return false;
    }
    let physical = rsp - hhdm;
    let frame = physical / FRAME_SIZE;
    let frame_base = frame * FRAME_SIZE;
    let free = range.is_free(frame);
    let (first_type, last_type) = map_types_in(map, frame_base, 1);
    kprintln!(
        "FORGEFRAME: frames verify object=boot-stack base=0x{:x} bytes=4096 frames=1 map-type={} map-type-last={} free={} all-unavailable={} source=rsp rsp=0x{:x}",
        frame_base,
        first_type,
        last_type,
        if free { 1 } else { 0 },
        yes_no(!free),
        rsp
    );
    ok &= !free;

    // Active page tables: walk from CR3 and check every table page.
    let mut tables: u64 = 0;
    let mut free_tables: u64 = 0;
    match paging::for_each_table_frame(hhdm, |physical| {
        tables += 1;
        if range.is_free(physical / FRAME_SIZE) {
            free_tables += 1;
            kprintln!(
                "FORGEFRAME: frames page-table frame 0x{:x} is free; refusing to publish",
                physical
            );
        }
    }) {
        Ok(count) => {
            kprintln!(
                "FORGEFRAME: frames verify object=page-tables tables={} walked={} free={} all-unavailable={}",
                count,
                tables,
                free_tables,
                yes_no(free_tables == 0)
            );
            ok &= free_tables == 0;
        }
        Err(reason) => {
            kprintln!(
                "FORGEFRAME: frames verify object=page-tables failed: {} (CR3=0x{:x})",
                reason,
                cr3
            );
            ok = false;
        }
    }

    // Live bootloader data and other excluded classes: nothing is reclaimed, so
    // every frame in these entries is ineligible. Report the totals so the host
    // can check them against the raw map.
    for kind in [
        memmap_type::BOOTLOADER_RECLAIMABLE,
        memmap_type::ACPI_RECLAIMABLE,
        memmap_type::ACPI_NVS,
    ] {
        let mut entries: u64 = 0;
        let mut bytes: u64 = 0;
        for index in 0..map.entry_count {
            let Some(entry) = entry_at(map, index) else {
                continue;
            };
            if entry.type_ == kind {
                entries += 1;
                bytes += entry.length;
            }
        }
        kprintln!(
            "FORGEFRAME: frames excluded type={} entries={} bytes={} reclaimed=no",
            memmap_type::name(kind),
            entries,
            bytes
        );
    }

    ok
}

fn verify_virtual(
    map: &MemmapResponse,
    range: &FrameRange,
    hhdm: u64,
    name: &'static str,
    virtual_base: u64,
    bytes: u64,
) -> bool {
    let Some(last) = virtual_base.checked_add(bytes.saturating_sub(1)) else {
        kprintln!("FORGEFRAME: FATAL: frames verify object={} has an overflowing range", name);
        return false;
    };
    let start = paging::probe(virtual_base, Some(hhdm));
    let end = paging::probe(last, Some(hhdm));
    if !(start.walked && start.mapped && end.walked && end.mapped) {
        kprintln!(
            "FORGEFRAME: FATAL: frames verify object={} is not fully mapped (walked={} mapped={})",
            name,
            yes_no(start.walked && end.walked),
            yes_no(start.mapped && end.mapped)
        );
        return false;
    }
    if end.physical + 1 != start.physical + bytes {
        kprintln!(
            "FORGEFRAME: FATAL: frames verify object={} is not physically contiguous (0x{:x}..0x{:x} for {} bytes)",
            name,
            start.physical,
            end.physical,
            bytes
        );
        return false;
    }
    verify_physical(map, range, name, start.physical, bytes, "walk")
}

fn verify_physical(
    map: &MemmapResponse,
    range: &FrameRange,
    name: &'static str,
    physical_base: u64,
    bytes: u64,
    source: &'static str,
) -> bool {
    let Some(last) = physical_base.checked_add(bytes.saturating_sub(1)) else {
        kprintln!("FORGEFRAME: FATAL: frames verify object={} has an overflowing range", name);
        return false;
    };
    let first_frame = physical_base / FRAME_SIZE;
    let last_frame = last / FRAME_SIZE;
    let mut frames: u64 = 0;
    let mut free: u64 = 0;
    for frame in first_frame..=last_frame {
        frames += 1;
        if range.is_free(frame) {
            free += 1;
            kprintln!(
                "FORGEFRAME: frames object={} frame {} (0x{:x}) is free; refusing to publish",
                name,
                frame,
                frame * FRAME_SIZE
            );
        }
    }
    let (first_type, last_type) = map_types_in(map, physical_base, bytes);
    kprintln!(
        "FORGEFRAME: frames verify object={} base=0x{:x} bytes={} frames={} map-type={} map-type-last={} free={} all-unavailable={} source={}",
        name,
        physical_base,
        bytes,
        frames,
        first_type,
        last_type,
        free,
        yes_no(free == 0),
        source
    );
    free == 0
}

// ---------------------------------------------------------------------------
// Bitmap helpers.
// ---------------------------------------------------------------------------

/// # Safety
/// `bitmap` must have `index / 8` writable bytes.
unsafe fn get_bit(bitmap: *const u8, index: u64) -> bool {
    // SAFETY: caller guarantees the byte is inside the bitmap.
    unsafe { ptr::read(bitmap.add((index / 8) as usize)) & (1 << (index % 8)) != 0 }
}

/// # Safety
/// `bitmap` must have `index / 8` writable bytes.
unsafe fn set_bit(bitmap: *mut u8, index: u64, value: bool) {
    let byte = (index / 8) as usize;
    let mask = 1u8 << (index % 8);
    // SAFETY: caller guarantees the byte is inside the bitmap.
    unsafe {
        let current = ptr::read(bitmap.add(byte));
        let next = if value { current | mask } else { current & !mask };
        ptr::write(bitmap.add(byte), next);
    }
}

fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}
