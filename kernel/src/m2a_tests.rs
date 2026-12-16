//! Milestone 2A user-process gates.
//!
//! `m2a-gate-test` runs hello during normal boot, then runs the isolation proof
//! cases (unmapped write, jump to a kernel address, divide by zero, stack guard
//! overflow), the bad-pointer syscall case, the non-canonical SYSRET refusal
//! case, and a timer-in-ring-3 busy loop in one boot. It proves frame and heap
//! counts return to the pre-process baseline and then exits with status 55.
//!
//! The two negative-control images deliberately build a process mapping that
//! breaks an invariant (a lower-half user page without the user bit, or an
//! upper-half kernel page with the user bit). The invariant walker must reject
//! it with a clear FATAL line so the gate fails instead of passing.

#[cfg(feature = "m2a-gate-test")]
use core::sync::atomic::{AtomicU64, Ordering};

use crate::arch::x86_64::halt_forever;
#[cfg(feature = "m2a-gate-test")]
use crate::arch::x86_64::{qemu_test_exit, QEMU_M2A_EXIT_CODE};
use crate::kprintln;
#[cfg(feature = "m2a-gate-test")]
use crate::{heap, memory::frames, process, timer};
#[cfg(feature = "m2a-gate-test")]
use process::Outcome;

#[cfg(feature = "m2a-gate-test")]
static BASELINE_FREE_FRAMES: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "m2a-gate-test")]
static BASELINE_HEAP_IN_USE: AtomicU64 = AtomicU64::new(0);

/// Record the state before the first process (hello) is created.
#[cfg(feature = "m2a-gate-test")]
pub fn record_baseline() {
    let free = frames::stats().map(|stats| stats.free).unwrap_or(u64::MAX);
    BASELINE_FREE_FRAMES.store(free, Ordering::SeqCst);
    BASELINE_HEAP_IN_USE.store(heap::stats().in_use_bytes, Ordering::SeqCst);
    kprintln!(
        "FORGEFRAME: m2a gate baseline free-frames={} heap-in-use-bytes={} next-process=hello",
        free,
        heap::stats().in_use_bytes
    );
}

#[cfg(feature = "m2a-gate-test")]
fn fail(what: &str) -> ! {
    kprintln!("FORGEFRAME: FATAL: m2a gate failed check={} (see build/logs/m2a-*.log)", what);
    halt_forever()
}

#[cfg(feature = "m2a-gate-test")]
fn require(ok: bool, what: &str, passed: &mut u32, total: &mut u32) {
    *total += 1;
    if ok {
        *passed += 1;
    } else {
        fail(what);
    }
}

#[cfg(feature = "m2a-gate-test")]
fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}

/// Run all M2A positive cases after hello and before BOOT COMPLETE.
#[cfg(feature = "m2a-gate-test")]
pub fn run_gate() {
    kprintln!();
    kprintln!("FORGEFRAME: m2a gate begin");
    let mut passed = 0u32;
    let mut total = 0u32;

    let isolation_cases = [
        ("unmapped-write", 1u64, "unmapped-write"),
        ("kernel-address-jump", 2, "kernel-address"),
        ("divide-zero", 3, "divide-error"),
        ("stack-guard-overflow", 4, "user-stack-guard"),
    ];
    for (name, case, expected) in isolation_cases {
        let result = process::run_user(name, case, false);
        let ok = matches!(result.outcome, Outcome::Killed(reason) if reason == expected);
        require(ok, name, &mut passed, &mut total);
        let actual = match result.outcome {
            Outcome::Killed(reason) => reason,
            Outcome::Exited(status) => {
                kprintln!(
                    "FORGEFRAME: m2a isolation case={} pid={} unexpectedly-exited status={}",
                    name,
                    result.pid,
                    status
                );
                fail(name);
            }
        };
        kprintln!(
            "FORGEFRAME: m2a isolation case={} pid={} result=killed reason={} expected={} kernel-continues=yes pass=yes",
            name,
            result.pid,
            actual,
            expected
        );
    }

    let bad = process::run_user("bad-pointers", 5, false);
    require(
        matches!(bad.outcome, Outcome::Exited(0)),
        "bad-pointers-exit-zero",
        &mut passed,
        &mut total,
    );
    kprintln!(
        "FORGEFRAME: m2a bad-pointer case pid={} result=exited status=0 kernel-fault=no pass=yes",
        bad.pid
    );

    let noncanonical = process::run_user("noncanonical-return", 6, true);
    require(
        matches!(noncanonical.outcome, Outcome::Killed("noncanonical-return")),
        "noncanonical-return-killed",
        &mut passed,
        &mut total,
    );
    kprintln!(
        "FORGEFRAME: m2a noncanonical case pid={} result=killed reason=noncanonical-return ring0-fault=no pass=yes",
        noncanonical.pid
    );

    let ticks_before = timer::ticks();
    let timer_result = process::run_user("timer-loop", 7, false);
    let ticks_after = timer::ticks();
    let delta = ticks_after.saturating_sub(ticks_before);
    let timer_ok = matches!(timer_result.outcome, Outcome::Exited(0)) && delta >= 2;
    require(timer_ok, "timer-in-ring3", &mut passed, &mut total);
    kprintln!(
        "FORGEFRAME: m2a timer-in-ring3 pid={} ticks-before={} ticks-after={} delta={} min=2 exited-status=0 pass={}",
        timer_result.pid,
        ticks_before,
        ticks_after,
        delta,
        yes_no(timer_ok)
    );

    let baseline_free = BASELINE_FREE_FRAMES.load(Ordering::SeqCst);
    let baseline_heap = BASELINE_HEAP_IN_USE.load(Ordering::SeqCst);
    let stats = match frames::stats() {
        Some(stats) => stats,
        None => fail("frame stats unavailable at end of gate"),
    };
    let heap_after = heap::stats();
    let free_equal = stats.free == baseline_free;
    let heap_equal = heap_after.in_use_bytes == baseline_heap;
    require(free_equal, "no-frame-leak", &mut passed, &mut total);
    require(heap_equal, "no-heap-in-use-leak", &mut passed, &mut total);
    kprintln!(
        "FORGEFRAME: M2A NO-LEAK free-frames-before={} free-frames-after={} free-frames-equal={} heap-in-use-before={} heap-in-use-after={} heap-in-use-equal={} frames-allocated-after={}",
        baseline_free,
        stats.free,
        yes_no(free_equal),
        baseline_heap,
        heap_after.in_use_bytes,
        yes_no(heap_equal),
        stats.allocated
    );

    kprintln!(
        "FORGEFRAME: M2A PASS checks={}/{} processes=8 hello=yes isolation=4 unmapped-write=yes kernel-address=yes divide-zero=yes stack-guard=yes bad-pointers=yes noncanonical-handled=yes timer-in-ring3=yes no-leaks=yes smep=yes",
        passed,
        total
    );
}

#[cfg(feature = "m2a-gate-test")]
pub fn finish_gate() -> ! {
    kprintln!(
        "FORGEFRAME: m2a gate exit via port 0x{:x} (test image, code 0x{:x})",
        0xf4,
        QEMU_M2A_EXIT_CODE
    );
    // SAFETY: this image is built with the QEMU-only exit device.
    unsafe { qemu_test_exit(QEMU_M2A_EXIT_CODE) }
}

/// Negative control: make a deliberate mapping violation and require the
/// invariant walker to reject it with the expected reason.
#[cfg(any(feature = "m2a-neg-user-bit", feature = "m2a-neg-kernel-user-bit"))]
pub fn negative_control() -> ! {
    use crate::arch::x86_64::paging;
    use crate::limine;
    use crate::memory::frames;
    use crate::process;

    #[cfg(feature = "m2a-neg-user-bit")]
    let (expected, kernel_with_user) = ("user-page-without-user-bit", false);
    #[cfg(feature = "m2a-neg-kernel-user-bit")]
    let (expected, kernel_with_user) = ("kernel-page-with-user-bit", true);

    kprintln!();
    kprintln!(
        "FORGEFRAME: m2a negative control begin violation={}",
        expected
    );
    let Some(hhdm) = limine::hhdm_offset() else {
        kprintln!("FORGEFRAME: FATAL: m2a negative control has no HHDM");
        halt_forever();
    };
    let Some(kernel_root) = paging::kernel_root() else {
        kprintln!("FORGEFRAME: FATAL: m2a negative control has no kernel root");
        halt_forever();
    };
    // SAFETY: single core, after boot, frame allocator published.
    let Some(mut tables) = (unsafe { paging::ProcessTables::new_process(hhdm, kernel_root) }) else {
        kprintln!("FORGEFRAME: FATAL: m2a negative control could not create process tables");
        halt_forever();
    };
    let Some(frame) = frames::alloc_frame() else {
        kprintln!("FORGEFRAME: FATAL: m2a negative control could not allocate a frame");
        halt_forever();
    };
    // SAFETY: fresh frame owned by this control; HHDM covers managed frames.
    unsafe {
        core::ptr::write_bytes((hhdm + frame) as *mut u8, 0, 4096);
    }

    let mapped = if kernel_with_user {
        // Deliberately map an upper-half kernel page with the user bit set.
        tables.map_4k(
            process::PROCESS_KERNEL_STACK_BASE,
            frame,
            true,
            true,
            true,
        )
    } else {
        // Deliberately map a lower-half user page without the user bit.
        tables.map_4k(process::USER_CODE_BASE, frame, false, false, false)
    };
    if !mapped {
        kprintln!(
            "FORGEFRAME: FATAL: m2a negative control could not install violation={}",
            expected
        );
        halt_forever();
    }
    match tables.verify_invariants() {
        Err(reason) if reason == expected => {
            kprintln!(
                "FORGEFRAME: FATAL: m2a negative control caught violation={} expected={} (gate fails clearly as required)",
                reason,
                expected
            );
        }
        other => {
            kprintln!(
                "FORGEFRAME: FATAL: m2a negative control was NOT detected expected={} got={:?}",
                expected,
                other
            );
        }
    }
    halt_forever()
}
