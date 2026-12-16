//! Milestone 1F stack tests.
//!
//! `m1f-stack-overflow-test` recurses in the kernel with the APIC timer running
//! until a push reaches the unmapped guard page below the kernel stack. The
//! first fault is a `#PF`; delivering it on the same exhausted stack faults
//! again, so the CPU raises `#DF` on IST1. The exception report must label it
//! "kernel stack overflow" and name an address inside the guard page. A silent
//! reset or a timeout is a failure.
//!
//! `m1f-stack-load-test` uses the stack deeply but legally, keeping a fixed
//! headroom above the guard, and keeps doing so until the APIC timer has
//! advanced by [`LOAD_TICKS`]. It must finish with no fault and report the
//! deepest RSP it used.

use crate::arch::x86_64::{halt_forever, stack};
#[cfg(feature = "m1f-stack-load-test")]
use crate::arch::x86_64::{cpu, qemu_test_exit, QEMU_STACK_LOAD_EXIT_CODE};
use crate::kprintln;
#[cfg(feature = "m1f-stack-load-test")]
use crate::timer;

/// Bytes of padding in each recursion frame. Large enough to reach the guard
/// quickly, small enough that one frame cannot jump over the 4 KiB guard.
const PAD_BYTES: usize = 256;

/// Ticks the legal deep-stack test must span. The timer interrupts the deep
/// stack during this window, which is the point of the test.
#[cfg(feature = "m1f-stack-load-test")]
const LOAD_TICKS: u64 = 5;

/// Headroom kept above the guard during legal deep use. An interrupt frame and
/// the handler need far less, but the margin makes the test unambiguous.
#[cfg(feature = "m1f-stack-load-test")]
const HEADROOM_BYTES: u64 = 16 * 1024;

/// Recursion cap. Reaching it means the guard did not fault, which is a
/// failure, not a pass.
#[cfg(feature = "m1f-stack-overflow-test")]
const MAX_DEPTH: u64 = 1_000_000;

/// Overflow the kernel stack on purpose.
#[cfg(feature = "m1f-stack-overflow-test")]
pub fn stack_overflow() -> ! {
    kprintln!();
    kprintln!(
        "FORGEFRAME: m1f overflow test begin stack=0x{:016x}..0x{:016x} guard=0x{:016x}..0x{:016x} timer=running",
        stack::KERNEL_STACK_BASE,
        stack::KERNEL_STACK_TOP,
        stack::KERNEL_STACK_GUARD_START,
        stack::KERNEL_STACK_GUARD_END
    );
    let depth = overflow_recurse(0);
    kprintln!(
        "FORGEFRAME: M1F OVERFLOW NOT VERIFIED: recursion returned at depth={} without a fault",
        depth
    );
    halt_forever()
}

/// Non-tail recursion with a real frame. The guard must fault before the cap.
#[cfg(feature = "m1f-stack-overflow-test")]
#[inline(never)]
fn overflow_recurse(depth: u64) -> u64 {
    let mut pad = [0u8; PAD_BYTES];
    pad[depth as usize % PAD_BYTES] = (depth & 0xff) as u8;
    core::hint::black_box(&mut pad);
    if depth >= MAX_DEPTH {
        return 0;
    }
    let child = overflow_recurse(depth + 1);
    // The add keeps this a real call, not a tail call.
    core::hint::black_box(child).wrapping_add(pad[0] as u64)
}

/// Use the stack deeply but legally while the APIC timer runs.
#[cfg(feature = "m1f-stack-load-test")]
pub fn stack_load() -> ! {
    kprintln!();
    kprintln!(
        "FORGEFRAME: m1f stack load begin stack=0x{:016x}..0x{:016x} guard=0x{:016x} requested-ticks={} headroom-bytes={}",
        stack::KERNEL_STACK_BASE,
        stack::KERNEL_STACK_TOP,
        stack::KERNEL_STACK_GUARD_START,
        LOAD_TICKS,
        HEADROOM_BYTES
    );

    let start = timer::ticks();
    let mut rounds = 0u64;
    let mut max_depth = 0u64;
    let mut min_rsp = u64::MAX;
    while timer::ticks().wrapping_sub(start) < LOAD_TICKS {
        let (depth, low) = deep_use(0, u64::MAX);
        if depth > max_depth {
            max_depth = depth;
        }
        if low < min_rsp {
            min_rsp = low;
        }
        rounds += 1;
        if rounds > 10_000_000 {
            kprintln!(
                "FORGEFRAME: FATAL: m1f stack load made {} rounds without {} ticks",
                rounds,
                LOAD_TICKS
            );
            halt_forever();
        }
    }
    let end = timer::ticks();
    let delta = end.wrapping_sub(start);
    let headroom = min_rsp.saturating_sub(stack::KERNEL_STACK_BASE);
    let inside = stack::contains(min_rsp);
    let ok = delta >= LOAD_TICKS
        && inside
        && headroom >= HEADROOM_BYTES
        && rounds > 0
        && max_depth > 0;

    if !ok {
        kprintln!(
            "FORGEFRAME: FATAL: m1f stack load start={} end={} delta={} rounds={} depth={} min-rsp=0x{:x} inside={} headroom={}",
            start,
            end,
            delta,
            rounds,
            max_depth,
            min_rsp,
            yes_no(inside),
            headroom
        );
        halt_forever();
    }

    kprintln!(
        "FORGEFRAME: M1F STACK LOAD PASS ticks-start={} ticks-end={} delta={} requested={} rounds={} depth={} min-rsp=0x{:016x} stack-base=0x{:016x} headroom-bytes={} guard=0x{:016x} guard-hit=no",
        start,
        end,
        delta,
        LOAD_TICKS,
        rounds,
        max_depth,
        min_rsp,
        stack::KERNEL_STACK_BASE,
        headroom,
        stack::KERNEL_STACK_GUARD_START
    );

    // SAFETY: this image is built with the QEMU-only exit device.
    unsafe { qemu_test_exit(QEMU_STACK_LOAD_EXIT_CODE) }
}

/// Non-tail recursion that stops before the guard and reports the lowest RSP.
#[cfg(feature = "m1f-stack-load-test")]
#[inline(never)]
fn deep_use(depth: u64, mut min_rsp: u64) -> (u64, u64) {
    let mut pad = [0u8; PAD_BYTES];
    pad[depth as usize % PAD_BYTES] = (depth & 0xff) as u8;
    let here = cpu::read_rsp();
    if here < min_rsp {
        min_rsp = here;
    }
    core::hint::black_box(&mut pad);
    // Leave one extra page of margin below the required headroom so the
    // measured lowest RSP stays above `HEADROOM_BYTES` even after the prologue
    // of the next frame.
    if here < stack::KERNEL_STACK_BASE + HEADROOM_BYTES + 4096 {
        return (depth, min_rsp);
    }
    let result = deep_use(depth + 1, min_rsp);
    // The black box keeps this a real call, not a tail call, without changing
    // the reported values.
    core::hint::black_box(result)
}

#[cfg(feature = "m1f-stack-load-test")]
fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}
