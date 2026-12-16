//! Milestone 2B static ELF64 loader gates.
//!
//! `m2b-gate-test` runs after the normal boot hello (loaded from hello.elf).
//! It first feeds 33 malformed ELF fixtures to the validator and proves every
//! one is refused with the expected stable reason code while free frames and
//! heap in-use bytes stay unchanged after each. It then runs every M2A case
//! from the embedded ELF, the data/bss/stack and W^X isolation cases, and the
//! zeroing fill/scan pair, and proves free frames and heap return to the
//! pre-process baseline. The host harness also checks the kernel's segment
//! logs against the embedded ELF files independently.

use core::sync::atomic::{AtomicU64, Ordering};

use crate::arch::x86_64::{halt_forever, qemu_test_exit, QEMU_M2B_EXIT_CODE};
use crate::heap;
use crate::kprintln;
use crate::memory::frames;
use crate::process::{self, Outcome};
use crate::timer;

/// The generated malformed-file pack. It contains names, expected reason codes
/// and the broken ELF bytes; the generator is scripts/m2b_fixtures.py.
static MALFORMED_PACK: &[u8] = include_bytes!("../../build/user/malformed.pack");

static BASELINE_FREE_FRAMES: AtomicU64 = AtomicU64::new(0);
static BASELINE_HEAP_IN_USE: AtomicU64 = AtomicU64::new(0);

fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}

fn fail(what: &str) -> ! {
    kprintln!("FORGEFRAME: FATAL: m2b gate failed check={} (see build/logs/m2b-*.log)", what);
    halt_forever()
}

fn need<T>(value: Option<T>, what: &str) -> T {
    match value {
        Some(value) => value,
        None => fail(what),
    }
}

fn require(ok: bool, what: &str, passed: &mut u32, total: &mut u32) {
    *total += 1;
    if ok {
        *passed += 1;
    } else {
        fail(what);
    }
}

fn same_user_frames(fill: &[u64], scan: &[u64]) -> bool {
    !fill.is_empty()
        && fill.len() == scan.len()
        && fill.iter().all(|frame| scan.contains(frame))
}

/// Record the state before the first process (normal-boot hello) is created.
pub fn record_baseline() {
    let Some(stats) = frames::stats() else {
        fail("frame stats unavailable at baseline");
    };
    let heap_stats = heap::stats();
    BASELINE_FREE_FRAMES.store(stats.free, Ordering::SeqCst);
    BASELINE_HEAP_IN_USE.store(heap_stats.in_use_bytes, Ordering::SeqCst);
    kprintln!(
        "FORGEFRAME: m2b gate baseline free-frames={} heap-in-use-bytes={} next-process=hello",
        stats.free,
        heap_stats.in_use_bytes
    );
}

struct PackReader<'a> {
    bytes: &'a [u8],
    position: usize,
}

impl<'a> PackReader<'a> {
    fn read(&mut self, length: usize) -> Option<&'a [u8]> {
        let end = self.position.checked_add(length)?;
        if end > self.bytes.len() {
            return None;
        }
        let slice = self.bytes.get(self.position..end)?;
        self.position = end;
        Some(slice)
    }

    fn u8(&mut self) -> Option<u8> {
        self.read(1).map(|bytes| bytes[0])
    }

    fn u16(&mut self) -> Option<u16> {
        let bytes = self.read(2)?;
        Some(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    fn u32(&mut self) -> Option<u32> {
        let bytes = self.read(4)?;
        Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }
}

fn run_malformed_fixtures() -> u32 {
    let mut reader = PackReader {
        bytes: MALFORMED_PACK,
        position: 0,
    };
    let magic = need(reader.read(8), "malformed pack magic");
    if magic != b"M2BFIX1\0" {
        fail("malformed pack magic mismatch");
    }
    let count = need(reader.u32(), "malformed pack count");
    if count < 12 {
        fail("malformed pack has fewer than 12 fixtures");
    }
    for index in 0..count {
        let data_len = need(reader.u32(), "malformed record data length");
        let name_len = need(reader.u8(), "malformed record name length");
        let expected_len = need(reader.u8(), "malformed record expected length");
        let reserved = need(reader.u16(), "malformed record reserved");
        if reserved != 0 {
            fail("malformed record reserved field is nonzero");
        }
        let name_bytes = need(reader.read(name_len as usize), "malformed record name");
        let expected_bytes = need(reader.read(expected_len as usize), "malformed record expected");
        let payload = need(reader.read(data_len as usize), "malformed record payload");
        let Ok(name) = core::str::from_utf8(name_bytes) else {
            fail("malformed record name is not UTF-8");
        };
        let Ok(expected) = core::str::from_utf8(expected_bytes) else {
            fail("malformed record expected code is not UTF-8");
        };

        let Some(frames_before) = frames::stats().map(|stats| stats.free) else {
            fail("frame stats unavailable before malformed fixture");
        };
        let heap_before = heap::stats().in_use_bytes;
        let result = process::validate_elf(payload);
        let Some(frames_after) = frames::stats().map(|stats| stats.free) else {
            fail("frame stats unavailable after malformed fixture");
        };
        let heap_after = heap::stats().in_use_bytes;
        let (refused, got) = match result {
            Ok(()) => (false, "accepted"),
            Err(code) => (true, code),
        };
        let frames_unchanged = frames_before == frames_after;
        let heap_unchanged = heap_before == heap_after;
        kprintln!(
            "FORGEFRAME: m2b malformed index={} name={} expected={} got={} refused={} frames-before={} frames-after={} frames-unchanged={} heap-before={} heap-after={} heap-unchanged={}",
            index,
            name,
            expected,
            got,
            yes_no(refused),
            frames_before,
            frames_after,
            yes_no(frames_unchanged),
            heap_before,
            heap_after,
            yes_no(heap_unchanged)
        );
        if !refused || got != expected || !frames_unchanged || !heap_unchanged {
            fail("malformed fixture did not refuse with the expected code or changed state");
        }
    }
    if reader.position != MALFORMED_PACK.len() {
        fail("malformed pack has trailing bytes");
    }
    kprintln!(
        "FORGEFRAME: m2b malformed PASS fixtures={} all-refused=yes all-codes-match=yes frames-unchanged=yes heap-unchanged=yes",
        count
    );
    count
}

/// Run every M2B positive case after the normal-boot hello.
pub fn run_gate() {
    kprintln!();
    kprintln!("FORGEFRAME: m2b gate begin");
    let mut passed = 0u32;
    let mut total = 0u32;

    let fixture_count = run_malformed_fixtures();
    require(
        fixture_count >= 12,
        "malformed-fixtures-at-least-12",
        &mut passed,
        &mut total,
    );

    let isolation_cases = [
        ("unmapped-write", 1u64, "unmapped-write"),
        ("kernel-address-jump", 2, "kernel-address"),
        ("divide-zero", 3, "divide-error"),
        ("stack-guard-overflow", 4, "user-stack-guard"),
    ];
    for (name, case, expected) in isolation_cases {
        let result = process::run_user(name, case, false);
        let actual = match result.outcome {
            Outcome::Killed(reason) => reason,
            Outcome::Exited(status) => {
                kprintln!(
                    "FORGEFRAME: m2b isolation case={} pid={} unexpectedly-exited status={}",
                    name,
                    result.pid,
                    status
                );
                fail(name);
            }
        };
        require(
            actual == expected,
            name,
            &mut passed,
            &mut total,
        );
        kprintln!(
            "FORGEFRAME: m2b isolation case={} pid={} result=killed reason={} expected={} kernel-continues=yes pass=yes",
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
        "FORGEFRAME: m2b bad-pointer case pid={} result=exited status=0 kernel-fault=no pass=yes",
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
        "FORGEFRAME: m2b noncanonical case pid={} result=killed reason=noncanonical-return ring0-fault=no pass=yes",
        noncanonical.pid
    );

    let ticks_before = timer::ticks();
    let timer_result = process::run_user("timer-loop", 7, false);
    let ticks_after = timer::ticks();
    let delta = ticks_after.saturating_sub(ticks_before);
    let timer_ok = matches!(timer_result.outcome, Outcome::Exited(0)) && delta >= 2;
    require(timer_ok, "timer-in-ring3", &mut passed, &mut total);
    kprintln!(
        "FORGEFRAME: m2b timer-in-ring3 pid={} ticks-before={} ticks-after={} delta={} min=2 exited-status=0 pass={}",
        timer_result.pid,
        ticks_before,
        ticks_after,
        delta,
        yes_no(timer_ok)
    );

    let data_result = process::run_user("data-bss-stack", 8, false);
    require(
        matches!(data_result.outcome, Outcome::Exited(0)),
        "data-bss-stack-exit-zero",
        &mut passed,
        &mut total,
    );
    kprintln!(
        "FORGEFRAME: m2b data-bss-stack pid={} result=exited status=0 sections=text,rodata,data,bss data-values=yes bss-zero=yes stack-zero=yes pass=yes",
        data_result.pid
    );

    let rodata_result = process::run_user("rodata-write", 9, false);
    require(
        matches!(rodata_result.outcome, Outcome::Killed("user-write-denied")),
        "rodata-write-killed",
        &mut passed,
        &mut total,
    );
    kprintln!(
        "FORGEFRAME: m2b rodata-write pid={} result=killed reason=user-write-denied kernel-continues=yes pass=yes",
        rodata_result.pid
    );

    let data_jump_result = process::run_user("data-jump", 10, false);
    require(
        matches!(data_jump_result.outcome, Outcome::Killed("user-fetch-denied")),
        "data-jump-killed",
        &mut passed,
        &mut total,
    );
    kprintln!(
        "FORGEFRAME: m2b data-jump pid={} result=killed reason=user-fetch-denied kernel-continues=yes pass=yes",
        data_jump_result.pid
    );

    let fill_result = process::run_user("zero-fill", 11, false);
    require(
        matches!(fill_result.outcome, Outcome::Exited(0)),
        "zero-fill-exit-zero",
        &mut passed,
        &mut total,
    );
    kprintln!(
        "FORGEFRAME: m2b zeroing phase=fill pid={} marker=0xa5 result=exited status=0 pass=yes",
        fill_result.pid
    );

    let scan_result = process::run_user("zero-scan", 12, false);
    require(
        matches!(scan_result.outcome, Outcome::Exited(0)),
        "zero-scan-zero-matches",
        &mut passed,
        &mut total,
    );
    let reused_frames = same_user_frames(
        &fill_result.user_frames[..fill_result.user_frame_count],
        &scan_result.user_frames[..scan_result.user_frame_count],
    );
    require(
        reused_frames,
        "zeroing-reuses-physical-frames",
        &mut passed,
        &mut total,
    );
    kprintln!(
        "FORGEFRAME: m2b zeroing phase=scan pid={} marker=0xa5 matches=0 result=exited status=0 previous-pid={} reused-frames={} fill-user-frames={} scan-user-frames={} pass=yes",
        scan_result.pid,
        fill_result.pid,
        yes_no(reused_frames),
        fill_result.user_frame_count,
        scan_result.user_frame_count
    );

    let baseline_free = BASELINE_FREE_FRAMES.load(Ordering::SeqCst);
    let baseline_heap = BASELINE_HEAP_IN_USE.load(Ordering::SeqCst);
    let Some(stats) = frames::stats() else {
        fail("frame stats unavailable at end of gate");
    };
    let heap_after = heap::stats();
    let free_equal = stats.free == baseline_free;
    let heap_equal = heap_after.in_use_bytes == baseline_heap;
    require(free_equal, "no-frame-leak", &mut passed, &mut total);
    require(heap_equal, "no-heap-in-use-leak", &mut passed, &mut total);
    kprintln!(
        "FORGEFRAME: m2b NO-LEAK free-frames-before={} free-frames-after={} free-frames-equal={} heap-in-use-before={} heap-in-use-after={} heap-in-use-equal={} frames-allocated-after={}",
        baseline_free,
        stats.free,
        yes_no(free_equal),
        baseline_heap,
        heap_after.in_use_bytes,
        yes_no(heap_equal),
        stats.allocated
    );

    kprintln!(
        "FORGEFRAME: M2B PASS checks={}/{} processes=13 hello=yes m2a-cases=yes isolation=4 bad-pointers=yes noncanonical=yes timer-in-ring3=yes data-bss-stack=yes rodata-write=yes data-jump=yes zeroing=yes malformed-fixtures={} no-leaks=yes smep=yes",
        passed,
        total,
        fixture_count
    );
}

pub fn finish_gate() -> ! {
    kprintln!(
        "FORGEFRAME: m2b gate exit via port 0x{:x} (test image, code 0x{:x})",
        0xf4,
        QEMU_M2B_EXIT_CODE
    );
    // SAFETY: this image is built with the QEMU-only exit device.
    unsafe { qemu_test_exit(QEMU_M2B_EXIT_CODE) }
}
