//! Milestone 6 gate: xHCI USB controller enumeration, HID boot keyboard and
//! mouse input, typematic repeat, Caps Lock LED, desktop focus/drag/right-click
//! and shortcuts, runtime device removal/re-insertion, malformed fixtures,
//! tickless idle and leak checks. The host harness (scripts/m6_test.py) drives
//! QMP input and device hot-plug.

use core::sync::atomic::{AtomicU64, Ordering};

use crate::arch::x86_64::{qemu_test_exit, QEMU_M6_EXIT_CODE};
use crate::heap;
use crate::input;
use crate::ipc;
use crate::kprintln;
use crate::memory::frames;
use crate::process;
use crate::sched::{self, SpawnError};
use crate::timer;
use crate::usb;
use crate::usb::descriptors::{DRIVER_HUB, DRIVER_KEYBOARD, DRIVER_MOUSE};

static BASELINE_FREE_FRAMES: AtomicU64 = AtomicU64::new(0);
static BASELINE_ALLOCATED: AtomicU64 = AtomicU64::new(0);
static BASELINE_HEAP_IN_USE: AtomicU64 = AtomicU64::new(0);
static BASELINE_USB_OWNED: AtomicU64 = AtomicU64::new(0);

fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}

fn fail(what: &str) -> ! {
    kprintln!("FORGEFRAME: FATAL: m6 gate failed check={}", what);
    // SAFETY: this image is built with the QEMU-only exit device.
    unsafe { qemu_test_exit(0x7F) }
}

fn require(condition: bool, what: &str, passed: &mut u32, total: &mut u32) {
    *total += 1;
    if condition {
        *passed += 1;
    } else {
        fail(what);
    }
}

fn record_baseline() {
    let Some(stats) = frames::stats() else {
        fail("baseline-frame-stats");
    };
    let heap_stats = heap::stats();
    BASELINE_FREE_FRAMES.store(stats.free, Ordering::SeqCst);
    BASELINE_ALLOCATED.store(stats.allocated, Ordering::SeqCst);
    BASELINE_HEAP_IN_USE.store(heap_stats.in_use_bytes, Ordering::SeqCst);
    BASELINE_USB_OWNED.store(usb::owned_frames() as u64, Ordering::SeqCst);
    kprintln!(
        "FORGEFRAME: m6 gate baseline frames-allocated={} free-frames={} heap-in-use-bytes={} usb-owned-frames={} kbd={} mouse={}",
        stats.allocated,
        stats.free,
        heap_stats.in_use_bytes,
        usb::owned_frames(),
        usb::driver_count(DRIVER_KEYBOARD),
        usb::driver_count(DRIVER_MOUSE)
    );
}

fn wait_pid_gone(pid: u64, max_ticks: u64) -> bool {
    let mut elapsed = 0u64;
    while elapsed < max_ticks {
        if sched::history_for(pid).is_some() {
            return true;
        }
        sched::run_for_ticks(10);
        elapsed += 10;
    }
    sched::history_for(pid).is_some()
}

fn wait_driver_count(driver: u8, want: usize, max_ticks: u64) -> bool {
    let mut elapsed = 0u64;
    while elapsed < max_ticks {
        sched::service_pass();
        if usb::driver_count(driver) == want {
            return true;
        }
        sched::run_for_ticks(2);
        elapsed += 2;
    }
    usb::driver_count(driver) == want
}

fn wait_condition<F: FnMut() -> bool>(max_ticks: u64, mut condition: F) -> bool {
    let mut elapsed = 0u64;
    while elapsed < max_ticks {
        sched::service_pass();
        if condition() {
            return true;
        }
        sched::run_for_ticks(2);
        elapsed += 2;
    }
    condition()
}

fn spawn_or_fail(
    name: &'static str,
    image: &[u8],
    label: &'static str,
    case: u64,
    compositor: bool,
) -> u64 {
    let result = if compositor {
        sched::spawn_compositor(name, image, label, case, 0)
    } else {
        sched::spawn(name, image, label, case, 0)
    };
    match result {
        Ok(pid) => pid,
        Err(SpawnError::TableFull) => fail("spawn-table-full"),
        Err(SpawnError::ElfRefused(reason)) => {
            kprintln!("FORGEFRAME: m6 spawn failed reason=elf-refused code={}", reason);
            fail("spawn-elf-refused")
        }
        Err(SpawnError::OutOfFrames) => fail("spawn-out-of-frames"),
        Err(SpawnError::Invariant(reason)) => {
            kprintln!("FORGEFRAME: m6 spawn failed reason={}", reason);
            fail("spawn-invariant")
        }
    }
}

fn check_final_state(label: &str, passed: &mut u32, total: &mut u32) {
    let Some(stats) = frames::stats() else {
        fail("frame-stats");
    };
    let heap_now = heap::stats();
    let base_free = BASELINE_FREE_FRAMES.load(Ordering::SeqCst);
    let base_alloc = BASELINE_ALLOCATED.load(Ordering::SeqCst);
    let base_heap = BASELINE_HEAP_IN_USE.load(Ordering::SeqCst);
    let base_usb = BASELINE_USB_OWNED.load(Ordering::SeqCst) as usize;
    let free_ok = stats.free == base_free && stats.allocated == base_alloc;
    let heap_ok = heap_now.in_use_bytes == base_heap;
    let usb_ok = usb::owned_frames() == base_usb;
    let table_ok = sched::occupied_count() == 0
        && sched::live_count() == 0
        && sched::zombie_count() == 0;
    require(free_ok, "no-frame-leak", passed, total);
    require(heap_ok, "no-heap-leak", passed, total);
    require(usb_ok, "no-dma-frame-leak", passed, total);
    require(table_ok, "table-empty", passed, total);
    let (_, _, _, _, dropped) = usb::bad_event_counters();
    let (_, malformed, _, _, _) = usb::misc_counters();
    require(dropped == 0, "no-usb-event-drops", passed, total);
    require(malformed == 0, "no-malformed-hid-reports", passed, total);
    require(input::pending_count() == 0, "input-ring-drained", passed, total);
    require(input::dropped_count() == 0, "input-ring-no-drops", passed, total);
    kprintln!(
        "FORGEFRAME: m6 gate no-leak label={} free-frames={} free-baseline={} free-equal={} frames-allocated={} heap-in-use={} heap-baseline={} heap-equal={} usb-owned={} usb-baseline={} usb-equal={} live={} zombies={} table-occupied={} pass={}",
        label,
        stats.free,
        base_free,
        yes_no(free_ok),
        stats.allocated,
        heap_now.in_use_bytes,
        base_heap,
        yes_no(heap_ok),
        usb::owned_frames(),
        base_usb,
        yes_no(usb_ok),
        sched::live_count(),
        sched::zombie_count(),
        sched::occupied_count(),
        yes_no(free_ok && heap_ok && usb_ok && table_ok)
    );
}

pub fn run_gate() -> ! {
    kprintln!();
    kprintln!("FORGEFRAME: m6 gate begin");
    let mut passed = 0u32;
    let mut total = 0u32;

    let ready = usb::is_ready();
    let hub_initial = usb::driver_count(DRIVER_HUB);
    let kbd_initial = usb::driver_count(DRIVER_KEYBOARD);
    let mouse_initial = usb::driver_count(DRIVER_MOUSE);
    let present_initial = usb::present_count();
    let owned_initial = usb::owned_frames();
    let xhci_frames = usb::misc_counters().4 as usize;
    let device_frames = owned_initial.saturating_sub(xhci_frames);
    require(ready, "xhci-controller-ready", &mut passed, &mut total);
    require(hub_initial == 1, "usb-hub-enumerated", &mut passed, &mut total);
    require(kbd_initial == 1, "usb-keyboard-enumerated", &mut passed, &mut total);
    require(mouse_initial == 1, "usb-mouse-enumerated", &mut passed, &mut total);
    require(present_initial == 3, "hub-and-two-usb-devices", &mut passed, &mut total);
    require(
        xhci_frames == 4 && device_frames == 15,
        "dma-frames-owned-by-driver",
        &mut passed,
        &mut total,
    );
    kprintln!(
        "FORGEFRAME: m6 gate enumeration ready={} hub={} kbd={} mouse={} present={} xhci-frames={} device-frames={} owned-frames={} irq-mode={} irq-count={}",
        yes_no(ready),
        hub_initial,
        kbd_initial,
        mouse_initial,
        present_initial,
        xhci_frames,
        device_frames,
        owned_initial,
        usb::irq_mode_name(),
        usb::irq_count()
    );

    record_baseline();

    let fixtures_ok = usb::run_fixtures();
    require(fixtures_ok, "malformed-fixtures", &mut passed, &mut total);
    let bad_after_fixtures = usb::bad_event_counters();
    let ctrl_after_fixtures = usb::ctrl_counters();

    // ---- Text phase: 2,000 typed characters while the mouse moves, then
    // ---- Caps Lock LED and typematic repeat. ----
    input::set_desktop_mode(true);
    input::clear();
    let probe_pid = spawn_or_fail("m6-probe", process::M6_PROBE_ELF, "m6-probe.elf", 2, true);
    kprintln!("FORGEFRAME: m6 gate spawn probe-pid={}", probe_pid);
    kprintln!("FORGEFRAME: m6 gate phase=text-ready");
    let probe_gone = wait_pid_gone(probe_pid, 12000);
    require(probe_gone, "probe-exit-within-bound", &mut passed, &mut total);
    let record = sched::history_for(probe_pid).unwrap_or_else(|| fail("probe-history"));
    require(
        !record.killed && record.status == 0,
        "probe-exit-status",
        &mut passed,
        &mut total,
    );
    // The probe held the compositor role to read the input ring; release it so
    // the real compositor process can claim the role for the desktop phase.
    ipc::release_gate_compositor_role();

    let (key_downs, key_ups, repeats, mouse_moves, mouse_downs, mouse_ups, led_updates, led_failures, rollover) =
        usb::counters_summary();
    let (bad_slot, bad_ep, bad_residual, unknown, dropped_events) = usb::bad_event_counters();
    let (ctrl_ok, ctrl_fail, removals_before, enumerations_before, enum_failures) = usb::ctrl_counters();
    require(key_downs >= 2000, "text-key-downs", &mut passed, &mut total);
    require(key_ups >= 2000, "text-key-ups", &mut passed, &mut total);
    require(repeats >= 3, "typematic-repeat-events", &mut passed, &mut total);
    require(
        led_updates >= 1 && led_failures == 0,
        "caps-lock-led-set-report",
        &mut passed,
        &mut total,
    );
    require(rollover == 0, "no-rollover-reports", &mut passed, &mut total);
    require(
        bad_slot == bad_after_fixtures.0
            && bad_ep == bad_after_fixtures.1
            && bad_residual == bad_after_fixtures.2,
        "no-unexpected-bad-events",
        &mut passed,
        &mut total,
    );
    require(ctrl_fail == ctrl_after_fixtures.1, "no-control-transfer-failures", &mut passed, &mut total);
    require(dropped_events == 0, "no-deferred-event-drops", &mut passed, &mut total);
    require(input::pending_count() == 0, "probe-drained-input-ring", &mut passed, &mut total);
    require(input::dropped_count() == 0, "input-ring-zero-drops", &mut passed, &mut total);
    kprintln!(
        "FORGEFRAME: m6 gate text-complete key-downs={} key-ups={} repeats={} mouse-moves={} led-updates={} led-failures={} rollover={} ctrl-ok={} ctrl-fail={} unknown-events={} ring-pushed={} ring-dropped={}",
        key_downs,
        key_ups,
        repeats,
        mouse_moves,
        led_updates,
        led_failures,
        rollover,
        ctrl_ok,
        ctrl_fail,
        unknown,
        input::pushed_count(),
        input::dropped_count()
    );

    // ---- Desktop phase: compositor + two demo windows driven by USB mouse
    // ---- and keyboard (focus, drag, right-click, modifiers, shortcuts). ----
    input::clear();
    let comp_pid = spawn_or_fail(
        "compositor",
        process::COMPOSITOR_ELF,
        "compositor.elf",
        0,
        true,
    );
    let demo_a = spawn_or_fail("demo-a", process::DEMO_ELF, "demo.elf", 0, false);
    let demo_b = spawn_or_fail("demo-b", process::DEMO_ELF, "demo.elf", 7, false);
    sched::run_until_all_blocked();
    require(sched::live_count() == 3, "desktop-three-live", &mut passed, &mut total);
    require(ipc::compositor_alive(), "desktop-compositor-alive", &mut passed, &mut total);
    require(ipc::compositor_fb_mapped(), "desktop-fb-mapped", &mut passed, &mut total);
    require(input::desktop_mode(), "desktop-input-mode", &mut passed, &mut total);
    // Let the demo clients finish their finite animation frames and settle in
    // their channel receive loop before host input starts.
    sched::run_for_ticks(200);
    require(sched::live_count() == 3, "desktop-three-live-settled", &mut passed, &mut total);
    kprintln!(
        "FORGEFRAME: m6 gate spawn compositor-pid={} demo-a-pid={} demo-b-pid={}",
        comp_pid,
        demo_a,
        demo_b
    );
    kprintln!("FORGEFRAME: m6 gate phase=desktop-ready");
    sched::run_for_ticks(1500);
    kprintln!("FORGEFRAME: m6 gate phase=desktop-done");

    let (_, _, _, _, mouse_downs_after, mouse_ups_after, _, _, _) = usb::counters_summary();
    require(ipc::compositor_alive(), "compositor-alive-after-input", &mut passed, &mut total);
    require(mouse_downs_after > mouse_downs, "usb-mouse-button-down", &mut passed, &mut total);
    require(mouse_ups_after > mouse_ups, "usb-mouse-button-up", &mut passed, &mut total);
    sched::gate_terminate_all();
    sched::run_until_no_live();
    input::clear();

    // ---- Hot-plug: remove and re-add keyboard and mouse at run time. ----
    kprintln!("FORGEFRAME: m6 gate phase=unplug-kbd");
    let removed = wait_driver_count(DRIVER_KEYBOARD, 0, 2000);
    require(removed, "hotplug-kbd-removed", &mut passed, &mut total);
    require(usb::driver_count(DRIVER_MOUSE) == 1, "mouse-alive-after-kbd-remove", &mut passed, &mut total);
    kprintln!(
        "FORGEFRAME: m6 gate hotplug step=kbd-removed kbd={} mouse={} owned-frames={}",
        usb::driver_count(DRIVER_KEYBOARD),
        usb::driver_count(DRIVER_MOUSE),
        usb::owned_frames()
    );

    kprintln!("FORGEFRAME: m6 gate phase=replug-kbd");
    let added = wait_driver_count(DRIVER_KEYBOARD, 1, 2000);
    require(added, "hotplug-kbd-added", &mut passed, &mut total);
    require(usb::driver_count(DRIVER_MOUSE) == 1, "mouse-alive-after-kbd-add", &mut passed, &mut total);
    kprintln!(
        "FORGEFRAME: m6 gate hotplug step=kbd-added kbd={} mouse={} owned-frames={}",
        usb::driver_count(DRIVER_KEYBOARD),
        usb::driver_count(DRIVER_MOUSE),
        usb::owned_frames()
    );

    kprintln!("FORGEFRAME: m6 gate phase=unplug-mouse");
    let removed = wait_driver_count(DRIVER_MOUSE, 0, 2000);
    require(removed, "hotplug-mouse-removed", &mut passed, &mut total);
    require(usb::driver_count(DRIVER_KEYBOARD) == 1, "kbd-alive-after-mouse-remove", &mut passed, &mut total);
    kprintln!(
        "FORGEFRAME: m6 gate hotplug step=mouse-removed kbd={} mouse={} owned-frames={}",
        usb::driver_count(DRIVER_KEYBOARD),
        usb::driver_count(DRIVER_MOUSE),
        usb::owned_frames()
    );

    let kd_before = usb::counters_summary().0;
    kprintln!("FORGEFRAME: m6 gate phase=kbd-without-mouse");
    let kbd_works = wait_condition(600, || usb::counters_summary().0 > kd_before);
    require(kbd_works, "kbd-works-without-mouse", &mut passed, &mut total);
    input::clear();
    kprintln!(
        "FORGEFRAME: m6 gate hotplug other=kbd-without-mouse key-downs-delta={} pass=yes",
        usb::counters_summary().0.saturating_sub(kd_before)
    );

    kprintln!("FORGEFRAME: m6 gate phase=replug-mouse");
    let added = wait_driver_count(DRIVER_MOUSE, 1, 2000);
    require(added, "hotplug-mouse-added", &mut passed, &mut total);
    require(usb::driver_count(DRIVER_KEYBOARD) == 1, "kbd-alive-after-mouse-add", &mut passed, &mut total);
    kprintln!(
        "FORGEFRAME: m6 gate hotplug step=mouse-added kbd={} mouse={} owned-frames={}",
        usb::driver_count(DRIVER_KEYBOARD),
        usb::driver_count(DRIVER_MOUSE),
        usb::owned_frames()
    );

    kprintln!("FORGEFRAME: m6 gate phase=unplug-kbd-2");
    let removed = wait_driver_count(DRIVER_KEYBOARD, 0, 2000);
    require(removed, "hotplug-kbd-removed-2", &mut passed, &mut total);
    require(usb::driver_count(DRIVER_MOUSE) == 1, "mouse-alive-after-kbd-remove-2", &mut passed, &mut total);
    kprintln!(
        "FORGEFRAME: m6 gate hotplug step=kbd-removed-2 kbd={} mouse={} owned-frames={}",
        usb::driver_count(DRIVER_KEYBOARD),
        usb::driver_count(DRIVER_MOUSE),
        usb::owned_frames()
    );

    let mm_before = usb::counters_summary().3;
    kprintln!("FORGEFRAME: m6 gate phase=mouse-without-kbd");
    let mouse_works = wait_condition(600, || usb::counters_summary().3 > mm_before);
    require(mouse_works, "mouse-works-without-kbd", &mut passed, &mut total);
    input::clear();
    kprintln!(
        "FORGEFRAME: m6 gate hotplug other=mouse-without-kbd mouse-moves-delta={} pass=yes",
        usb::counters_summary().3.saturating_sub(mm_before)
    );

    kprintln!("FORGEFRAME: m6 gate phase=replug-kbd-2");
    let added = wait_driver_count(DRIVER_KEYBOARD, 1, 2000);
    require(added, "hotplug-kbd-added-2", &mut passed, &mut total);
    require(usb::driver_count(DRIVER_MOUSE) == 1, "mouse-alive-after-kbd-add-2", &mut passed, &mut total);
    kprintln!(
        "FORGEFRAME: m6 gate hotplug step=kbd-added-2 kbd={} mouse={} owned-frames={}",
        usb::driver_count(DRIVER_KEYBOARD),
        usb::driver_count(DRIVER_MOUSE),
        usb::owned_frames()
    );

    let (_, _, removals, enumerations, enum_failures_final) = usb::ctrl_counters();
    require(usb::driver_count(DRIVER_KEYBOARD) == 1 && usb::driver_count(DRIVER_MOUSE) == 1, "hotplug-final-both", &mut passed, &mut total);
    require(usb::driver_count(DRIVER_HUB) == 1, "hotplug-final-hub", &mut passed, &mut total);
    require(usb::present_count() == 3, "hotplug-final-present", &mut passed, &mut total);
    require(
        usb::owned_frames() == BASELINE_USB_OWNED.load(Ordering::SeqCst) as usize,
        "hotplug-dma-frames-restored",
        &mut passed,
        &mut total,
    );
    require(removals >= removals_before + 3, "three-device-removals", &mut passed, &mut total);
    require(enumerations >= enumerations_before + 3, "three-device-re-enumerations", &mut passed, &mut total);
    let _ = enum_failures;
    let _ = enum_failures_final;
    kprintln!(
        "FORGEFRAME: m6 gate hotplug done kbd={} mouse={} present={} owned-frames={} removals={} enumerations={}",
        usb::driver_count(DRIVER_KEYBOARD),
        usb::driver_count(DRIVER_MOUSE),
        usb::present_count(),
        usb::owned_frames(),
        removals,
        enumerations
    );

    // ---- Tickless idle: no runnable work and no USB deadline; one-shot
    // ---- timer must cover the whole idle window with at most one wake. ----
    let one_shot = timer::one_shot_available();
    let usb_deadline = usb::next_deadline();
    require(one_shot, "one-shot-available", &mut passed, &mut total);
    require(usb_deadline.is_none(), "usb-idle-no-deadline", &mut passed, &mut total);
    let irqs_before = timer::timer_interrupt_count();
    let halts_before = sched::idle_halt_count();
    let ready_before = sched::ready_count();
    let input_before = input::pending_count();
    kprintln!("FORGEFRAME: m6 gate idle-begin");
    let (tick_before, tick_after, halts) = sched::idle_task_until_ticks(25);
    let irqs_after = timer::timer_interrupt_count();
    let halts_after = sched::idle_halt_count();
    let ready_after = sched::ready_count();
    let input_after = input::pending_count();
    let idle_irqs = irqs_after.saturating_sub(irqs_before);
    require(
        tick_after > tick_before && tick_after - tick_before >= 25 && halts > 0,
        "idle-ticks-and-halts",
        &mut passed,
        &mut total,
    );
    require(
        one_shot && idle_irqs <= 3 && halts_after > halts_before,
        "idle-stays-tickless",
        &mut passed,
        &mut total,
    );
    require(
        ready_before == 0 && ready_after == 0 && input_before == 0 && input_after == 0,
        "idle-no-runnable-work",
        &mut passed,
        &mut total,
    );
    kprintln!(
        "FORGEFRAME: m6 gate idle one-shot={} ticks-before={} ticks-after={} halts={} timer-irqs-before={} timer-irqs-after={} idle-halts-before={} idle-halts-after={} ready-before={} ready-after={} input-pending={} tickless=yes action=idle-halt",
        yes_no(one_shot),
        tick_before,
        tick_after,
        halts,
        irqs_before,
        irqs_after,
        halts_before,
        halts_after,
        ready_before,
        ready_after,
        input_after
    );

    // ---- Final leak and counter checks. ----
    check_final_state("final", &mut passed, &mut total);
    let (_, malformed, _, _, _) = usb::misc_counters();
    let (bad_slot_end, bad_ep_end, bad_residual_end, _, _) = usb::bad_event_counters();
    let (_, ctrl_fail_end, _, _, _) = usb::ctrl_counters();
    require(malformed == 0, "final-malformed-zero", &mut passed, &mut total);
    require(
        bad_slot_end == bad_after_fixtures.0
            && bad_ep_end == bad_after_fixtures.1
            && bad_residual_end == bad_after_fixtures.2,
        "final-bad-events-unchanged",
        &mut passed,
        &mut total,
    );
    require(ctrl_fail_end == ctrl_after_fixtures.1, "final-ctrl-failures-zero", &mut passed, &mut total);
    let (kd, _, rep, mm, md, mu, lu, lf, _) = usb::counters_summary();
    kprintln!(
        "FORGEFRAME: m6 gate done key-downs={} key-ups={} repeats={} mouse-moves={} mouse-downs={} mouse-ups={} led-updates={} led-failures={} removals={} enumerations={} owned-frames={}",
        kd,
        key_ups,
        rep,
        mm,
        md,
        mu,
        lu,
        lf,
        removals,
        enumerations,
        usb::owned_frames()
    );
    kprintln!(
        "FORGEFRAME: M6 PASS checks={}/{} fixtures=yes kbd=1 mouse=1 hotplug=yes tickless=yes leaks=none",
        passed,
        total
    );
    // SAFETY: this image is built with the QEMU-only exit device.
    unsafe { qemu_test_exit(QEMU_M6_EXIT_CODE) }
}
