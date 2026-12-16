//! Milestone 1F: the guarded kernel stack.
//!
//! Until M1F the kernel ran on the 512 KiB stack Limine allocates inside its own
//! reclaimable memory. M1E let the timer interrupt whatever ran on that stack,
//! so a fault in the interrupted code would build its frame below the current
//! RSP with no guard page and no safe place to go. This module moves kernel
//! execution to a stack the kernel owns, and leaves the boot stack for good.
//!
//! # Layout
//!
//! One fixed window in the higher half, and nothing else may use these pages:
//!
//! | virtual range | bytes | use |
//! | --- | --- | --- |
//! | `0xffff_ffff_8fff_f000..0xffff_ffff_9000_0000` | 4096 | guard, never mapped |
//! | `0xffff_ffff_9000_0000..0xffff_ffff_9001_0000` | 65536 | kernel stack, RW NX |
//!
//! The stack is 16 frames from the M1B allocator. They need not be physically
//! contiguous because each page is mapped on its own. Every frame is claimed as
//! kernel-owned, so `free` rejects it even if a caller has the physical
//! address. The guard page is checked absent through the new page-table root
//! before the switch, and again through the active root afterwards.
//!
//! # The trampoline
//!
//! `forgeframe_stack_switch` moves RSP to the new top, sets RBP to zero (the
//! frame-pointer chain must not point into the boot stack), and calls
//! `kernel_main_after_stack_switch` with the old RSP as its first argument and
//! the RSP the call will leave at the Rust entry as its second. It never
//! returns: the continuation is `-> !` and owns the rest of the boot. Returning
//! would resume the abandoned `kernel_main` frame on the boot stack. RSP is
//! 16-byte aligned before the `call`, so the Rust entry sees `RSP + 8` aligned
//! (entry RSP is 8 mod 16), which is the System V x86_64 requirement. The
//! report checks that measured entry value, not only the top constant.
//!
//! The boot stack is **not** reclaimed in M1F. `docs/milestone-1f.md` records
//! why it is not reclaimable yet.

use crate::arch::x86_64::{cpu, paging};
use crate::kprintln;
use crate::memory::frames;

/// First byte of the kernel stack.
pub const KERNEL_STACK_BASE: u64 = 0xffff_ffff_9000_0000;
/// Number of 4 KiB pages in the kernel stack.
pub const KERNEL_STACK_PAGES: u64 = 16;
/// Size of the kernel stack in bytes (64 KiB).
pub const KERNEL_STACK_BYTES: u64 = KERNEL_STACK_PAGES * 4096;
/// One past the last byte of the kernel stack. RSP starts here.
pub const KERNEL_STACK_TOP: u64 = KERNEL_STACK_BASE + KERNEL_STACK_BYTES;
/// First byte of the unmapped guard page directly below the stack.
pub const KERNEL_STACK_GUARD_START: u64 = KERNEL_STACK_BASE - 4096;
/// One past the last byte of the guard page: the stack base.
pub const KERNEL_STACK_GUARD_END: u64 = KERNEL_STACK_BASE;

/// Bytes above the stack base that count as saved-RSP evidence of an overflow.
///
/// A #DF overflow frame can land with its saved RSP in the guard page or just
/// above the stack base, depending on the interrupted frame layout. The range
/// `guard-base .. stack-base + 64` covers both without accepting an RSP deep in
/// the live stack.
pub const OVERFLOW_RSP_WINDOW_BYTES: u64 = 64;
/// One past the last saved RSP accepted as overflow evidence.
pub const OVERFLOW_RSP_END: u64 = KERNEL_STACK_BASE + OVERFLOW_RSP_WINDOW_BYTES;

/// True when `address` is inside the unmapped guard page.
///
/// A faulting stack address in this range is the evidence that the kernel
/// stack overflowed, not that an unrelated pointer was bad.
pub fn guard_contains(address: u64) -> bool {
    address >= KERNEL_STACK_GUARD_START && address < KERNEL_STACK_GUARD_END
}

/// True when `address` is inside the saved-RSP overflow range:
/// `guard-base .. stack-base + 64 bytes`.
pub fn overflow_rsp_contains(address: u64) -> bool {
    address >= KERNEL_STACK_GUARD_START && address < OVERFLOW_RSP_END
}

/// True when `address` is inside the mapped part of the kernel stack.
pub fn contains(address: u64) -> bool {
    address >= KERNEL_STACK_BASE && address < KERNEL_STACK_TOP
}

core::arch::global_asm!(
    r#"
    .section .text._stack_switch, "ax"
    .global forgeframe_stack_switch
forgeframe_stack_switch:
        mov rax, rdi        /* new stack top, 16-byte aligned */
        mov rcx, rsp        /* old boot-stack RSP, for the report */
        mov rsp, rax
        xor ebp, ebp        /* no frame-pointer chain into the boot stack */
        mov rdi, rcx        /* first argument: old RSP */
        lea rsi, [rax - 8]  /* second argument: RSP after `call` pushes RIP */
        call kernel_main_after_stack_switch
1:
        cli
        hlt
        jmp 1b
    "#
);

extern "C" {
    /// Switch RSP to `new_top` and enter the Rust continuation. Never returns.
    fn forgeframe_stack_switch(new_top: u64) -> !;
}

/// Allocate, zero, map and verify the kernel stack in `tables`.
///
/// Returns false after printing a `FATAL` line. The caller must halt. The stack
/// is mapped in the tables being built, before `CR3` is switched to them, and
/// every page is checked with the same walker the boot uses for other objects.
///
/// # Safety
/// Must run once, after the frame allocator is published, on one core with
/// interrupts disabled, and `tables` must be the builder that will become the
/// active root. The 16 frames are never handed back.
pub unsafe fn prepare(tables: &mut paging::PageTables, hhdm: u64) -> bool {
    kprintln!(
        "FORGEFRAME: m1f kernel stack begin virt=0x{:016x}..0x{:016x} bytes={} guard=0x{:016x}..0x{:016x}",
        KERNEL_STACK_BASE,
        KERNEL_STACK_TOP,
        KERNEL_STACK_BYTES,
        KERNEL_STACK_GUARD_START,
        KERNEL_STACK_GUARD_END
    );

    // The window belongs to this stack alone. If anything already maps any
    // page of it, the "no other object shares those pages" rule is already
    // broken, so fail instead of overwriting a mapping.
    for page in (KERNEL_STACK_BASE..KERNEL_STACK_TOP).step_by(4096) {
        if !tables.is_absent(page) {
            kprintln!(
                "FORGEFRAME: FATAL: m1f the kernel stack page 0x{:x} was already mapped",
                page
            );
            return false;
        }
    }

    let mut physical = [0u64; KERNEL_STACK_PAGES as usize];
    for index in 0..KERNEL_STACK_PAGES as usize {
        let Some(frame) = frames::alloc_frame() else {
            kprintln!(
                "FORGEFRAME: FATAL: m1f the frame allocator ran out at stack page {}",
                index
            );
            return false;
        };
        if frame % 4096 != 0 || frames::is_free_frame(frame / 4096) {
            kprintln!(
                "FORGEFRAME: FATAL: m1f stack frame 0x{:x} is not aligned or not allocated",
                frame
            );
            return false;
        }
        if !frames::claim_frame(frame) {
            kprintln!(
                "FORGEFRAME: FATAL: m1f could not claim stack frame 0x{:x} as kernel-owned",
                frame
            );
            return false;
        }
        // SAFETY: the frame is allocated to this stack for the kernel's whole
        // life, the direct map covers managed frames, and nothing else has a
        // reference to it. Zeroing keeps stale memory out of a fresh stack.
        unsafe {
            core::ptr::write_bytes((hhdm + frame) as *mut u8, 0, 4096);
        }
        physical[index] = frame;
    }

    let mut owned = 0u64;
    for (index, frame) in physical.iter().enumerate() {
        let is_owned = frames::is_owned_frame(*frame / 4096);
        if is_owned {
            owned += 1;
        }
        kprintln!(
            "FORGEFRAME: m1f kernel stack frame={} phys=0x{:x} owned={}",
            index,
            frame,
            yes_no(is_owned)
        );
    }
    if owned != KERNEL_STACK_PAGES {
        kprintln!(
            "FORGEFRAME: FATAL: m1f only {} of {} stack frames are kernel-owned",
            owned,
            KERNEL_STACK_PAGES
        );
        return false;
    }

    for (index, frame) in physical.iter().enumerate() {
        let virt = KERNEL_STACK_BASE + index as u64 * 4096;
        if !tables.map_verified(virt, *frame, paging::Permissions::read_write()) {
            kprintln!(
                "FORGEFRAME: FATAL: m1f stack page virt=0x{:x} phys=0x{:x} did not map or verify",
                virt,
                frame
            );
            return false;
        }
        let mapping = paging::probe_from(tables.root(), virt, Some(hhdm));
        if !mapping.walked
            || !mapping.mapped
            || mapping.physical != *frame
            || !mapping.writable
            || !mapping.no_execute
        {
            kprintln!(
                "FORGEFRAME: FATAL: m1f stack page 0x{:x} walked to phys=0x{:x} rw={} nx={}",
                virt,
                mapping.physical,
                yes_no(mapping.writable),
                yes_no(mapping.no_execute)
            );
            return false;
        }
    }

    if !tables.is_absent(KERNEL_STACK_GUARD_START) {
        kprintln!(
            "FORGEFRAME: FATAL: m1f the kernel stack guard 0x{:x} is mapped",
            KERNEL_STACK_GUARD_START
        );
        return false;
    }

    let contiguous = physical
        .iter()
        .enumerate()
        .all(|(index, frame)| *frame == physical[0] + index as u64 * 4096);
    kprintln!(
        "FORGEFRAME: m1f kernel stack prepare frames={} virt=0x{:016x}..0x{:016x} bytes={} rw=yes nx=yes walked=yes guard=0x{:016x}..0x{:016x} guard-present=no first-phys=0x{:x} last-phys=0x{:x} contiguous={} owned={}",
        KERNEL_STACK_PAGES,
        KERNEL_STACK_BASE,
        KERNEL_STACK_TOP,
        KERNEL_STACK_BYTES,
        KERNEL_STACK_GUARD_START,
        KERNEL_STACK_GUARD_END,
        physical[0],
        physical[KERNEL_STACK_PAGES as usize - 1],
        yes_no(contiguous),
        owned
    );
    true
}

/// Leave the boot stack for good.
///
/// The continuation never returns to this frame, so no code still running on
/// the boot stack is resumed. `prepare` has mapped and verified the new stack
/// through the active root by the time the caller reaches this point.
///
/// # Safety
/// Must run once, after `install_kernel_tables` has switched `CR3` to the root
/// that contains the kernel stack mapping, with interrupts disabled.
pub unsafe fn switch() -> ! {
    // SAFETY: the caller guarantees the mapping is active and verified. The
    // trampoline loads the new top and never returns.
    unsafe { forgeframe_stack_switch(KERNEL_STACK_TOP) }
}

/// Report the switch and check the ABI alignment and stack bounds.
///
/// Called from the continuation: `old_rsp` is the boot-stack RSP it left and
/// `entry_rsp` is the RSP the trampoline computed for the Rust entry (after the
/// `call` pushed its return address). `new_rsp` is read here, after the Rust
/// prologue, so it is only reported and bounded, never used for alignment.
pub fn report_switch(old_rsp: u64, entry_rsp: u64) -> bool {
    let new_rsp = cpu::read_rsp();
    let expected_entry = KERNEL_STACK_TOP - 8;
    // System V x86_64: at function entry RSP + 8 must be 16-byte aligned, so
    // RSP itself is 8 mod 16. Here that also means top - 8.
    let entry_ok = entry_rsp == expected_entry && entry_rsp % 16 == 8;
    let inside = contains(entry_rsp) && contains(new_rsp) && new_rsp <= entry_rsp;
    kprintln!(
        "FORGEFRAME: m1f stack switch old-rsp=0x{:016x} entry-rsp=0x{:016x} new-rsp=0x{:016x} new-top=0x{:016x} stack=0x{:016x}..0x{:016x} bytes={} guard=0x{:016x}..0x{:016x} guard-present=no abi-entry-aligned={} new-in-stack={} old-region=limine-boot-stack new-region=kernel-stack",
        old_rsp,
        entry_rsp,
        new_rsp,
        KERNEL_STACK_TOP,
        KERNEL_STACK_BASE,
        KERNEL_STACK_TOP,
        KERNEL_STACK_BYTES,
        KERNEL_STACK_GUARD_START,
        KERNEL_STACK_GUARD_END,
        yes_no(entry_ok),
        yes_no(inside),
    );
    if !entry_ok {
        kprintln!(
            "FORGEFRAME: FATAL: m1f entry RSP 0x{:x} is not top-8 (0x{:x}) at 8 mod 16",
            entry_rsp,
            expected_entry
        );
    } else if !inside {
        kprintln!(
            "FORGEFRAME: FATAL: m1f new RSP 0x{:x} / entry RSP 0x{:x} is outside the kernel stack 0x{:x}..0x{:x}",
            new_rsp,
            entry_rsp,
            KERNEL_STACK_BASE,
            KERNEL_STACK_TOP
        );
    } else if new_rsp <= KERNEL_STACK_BASE + 8192 {
        kprintln!(
            "FORGEFRAME: FATAL: m1f the new RSP 0x{:x} is within 8 KiB of the guard",
            new_rsp
        );
    }
    entry_ok && inside && new_rsp > KERNEL_STACK_BASE + 8192
}

fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}
