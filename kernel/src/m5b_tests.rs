//! Milestone 5B gate: virtio-net, ARP and ICMP echo.
//!
//! Runs after a complete boot in the dedicated `m5b-gate-test` image. The host
//! attaches QEMU user-mode networking (10.0.2.15, gateway 10.0.2.2) on a hub
//! with a socket peer, so the gate can prove real gateway ARP/ICMP, real
//! inbound ARP and echo requests, malformed fixtures, a bounded-queue flood
//! during a running user process, tickless idle and no leaks.

use core::sync::atomic::{AtomicU64, Ordering};

use crate::arch::x86_64::{
    cpu, qemu_test_exit, QEMU_M5B_ABSENT_EXIT_CODE, QEMU_M5B_EXIT_CODE,
};
use crate::heap;
use crate::kprintln;
use crate::memory::frames;
use crate::net::{self, arp, icmp, GATEWAY_IP, LOCAL_IP};
use crate::process;
use crate::sched::{self, SpawnError};
use crate::timer;
use crate::virtio_net;

const PING_ID: u16 = 0x4d35;
const PING_SEQ: u16 = 1;
const HOST_REQUEST_SEQ: u16 = 0x00ff;
const FLOOD_DONE_SEQ: u16 = 0x00fe;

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
    kprintln!("FORGEFRAME: FATAL: m5b gate failed check={}", what);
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
    BASELINE_HEAP_IN_USE.store(heap_stats.in_use_bytes, Ordering::SeqCst);
    kprintln!(
        "FORGEFRAME: m5b gate baseline frames-allocated={} free-frames={} heap-in-use-bytes={} net-frames-owned={}",
        stats.allocated,
        stats.free,
        heap_stats.in_use_bytes,
        virtio_net::owned_frame_count()
    );
}

fn log_stats(label: &str) {
    let counters = net::counters();
    kprintln!(
        "FORGEFRAME: m5b gate stats label={} rx-frames={} tx-frames={} rx-dropped={} bad-checksum={} malformed={} arp-requests={} arp-replies={} arp-cache-hits={} arp-cache-misses={} arp-expired={} fragments-refused={} queue-drops={} tx-completed={} irq-count={} echo-requests={} echo-replies={} echo-answered={}",
        label,
        counters.rx_frames,
        counters.tx_frames,
        counters.rx_dropped,
        counters.bad_checksum,
        counters.malformed,
        counters.arp_requests,
        counters.arp_replies,
        counters.arp_cache_hits,
        counters.arp_cache_misses,
        counters.arp_expired,
        counters.fragments_refused,
        virtio_net::rx_queue_drops(),
        virtio_net::tx_completed(),
        virtio_net::irq_count(),
        icmp::request_count(),
        icmp::reply_count(),
        net::echo_answered()
    );
}

/// Wait in tickless idle, processing incoming frames on every wake, until
/// `predicate` holds or `timeout_ticks` elapsed. Returns whether the predicate
/// held. Leaves interrupts disabled.
fn wait_net<F: Fn() -> bool>(timeout_ticks: u64, predicate: F) -> bool {
    let deadline = timer::ticks().saturating_add(timeout_ticks);
    loop {
        net::poll();
        if predicate() {
            return true;
        }
        let now = timer::ticks();
        if now >= deadline {
            net::poll();
            return predicate();
        }
        if timer::arm_idle_until(Some(deadline)) == timer::IdleArm::Expired {
            continue;
        }
        // SAFETY: IDT gates, APIC timer and net IRQ are ready; the caller is
        // in kernel context with nothing half-updated.
        unsafe { cpu::wait_for_interrupt() };
    }
}

fn spawn_maybe(name: &'static str, case: u64) -> u64 {
    match sched::spawn(name, process::M5B_BUSY_ELF, "m5b-busy.elf", case, 0) {
        Ok(pid) => pid,
        Err(SpawnError::TableFull) => fail("spawn-table-full"),
        Err(SpawnError::ElfRefused(reason)) => {
            kprintln!("FORGEFRAME: m5b spawn failed reason=elf-refused code={}", reason);
            fail("spawn-elf-refused")
        }
        Err(SpawnError::OutOfFrames) => fail("spawn-out-of-frames"),
        Err(SpawnError::Invariant(reason)) => {
            kprintln!("FORGEFRAME: m5b spawn failed reason={}", reason);
            fail("spawn-invariant")
        }
    }
}

fn resolve_gateway(label: &str, passed: &mut u32, total: &mut u32) -> [u8; 6] {
    let before = net::counters();
    let sent = arp::send_request(GATEWAY_IP);
    require(sent, "arp-request-tx", passed, total);
    let resolved = wait_net(300, || {
        net::counters().arp_replies > before.arp_replies && arp::resolved(GATEWAY_IP)
    });
    require(resolved, "arp-resolve-timeout", passed, total);
    let mac = arp::lookup(GATEWAY_IP).unwrap_or_else(|| fail("arp-lookup-after-resolve"));
    let after = net::counters();
    require(
        after.arp_replies > before.arp_replies,
        "arp-reply-counted",
        passed,
        total,
    );
    require(
        after.arp_cache_hits > before.arp_cache_hits,
        "arp-cache-hit-counted",
        passed,
        total,
    );
    kprintln!(
        "FORGEFRAME: m5b arp resolved label={} ip={}.{}.{}.{} mac={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} cache-entries={}",
        label,
        GATEWAY_IP[0], GATEWAY_IP[1], GATEWAY_IP[2], GATEWAY_IP[3],
        mac[0], mac[1], mac[2], mac[3], mac[4], mac[5],
        arp::cache_len()
    );
    mac
}

fn check_no_leak(label: &str, passed: &mut u32, total: &mut u32) {
    let Some(stats) = frames::stats() else {
        fail("frame-stats");
    };
    let heap_now = heap::stats();
    let base_free = BASELINE_FREE_FRAMES.load(Ordering::SeqCst);
    let base_heap = BASELINE_HEAP_IN_USE.load(Ordering::SeqCst);
    let free_ok = stats.free == base_free;
    let heap_ok = heap_now.in_use_bytes == base_heap;
    let table_ok = sched::occupied_count() == 0
        && sched::live_count() == 0
        && sched::zombie_count() == 0;
    require(free_ok, "no-frame-leak", passed, total);
    require(heap_ok, "no-heap-leak", passed, total);
    require(table_ok, "process-table-empty", passed, total);
    kprintln!(
        "FORGEFRAME: m5b gate leak label={} free-frames={} free-baseline={} free-equal={} heap-in-use={} heap-baseline={} heap-equal={} live={} zombies={} occupied={} pass=yes",
        label,
        stats.free,
        base_free,
        yes_no(free_ok),
        heap_now.in_use_bytes,
        base_heap,
        yes_no(heap_ok),
        sched::live_count(),
        sched::zombie_count(),
        sched::occupied_count()
    );
}

pub fn run_gate() -> ! {
    kprintln!();
    kprintln!("FORGEFRAME: m5b gate begin");
    if !virtio_net::is_present() {
        kprintln!("FORGEFRAME: m5b gate absent device=no pass=yes");
        kprintln!(
            "FORGEFRAME: m5b gate exit via port 0xf4 code=0x{:x}",
            QEMU_M5B_ABSENT_EXIT_CODE
        );
        // SAFETY: this image is built with the QEMU-only exit device.
        unsafe { qemu_test_exit(QEMU_M5B_ABSENT_EXIT_CODE) }
    }
    let mut passed = 0u32;
    let mut total = 0u32;
    require(virtio_net::is_bound(), "driver-bound", &mut passed, &mut total);
    require(
        virtio_net::is_initialized(),
        "driver-initialized",
        &mut passed,
        &mut total,
    );
    require(
        virtio_net::completion_name() == "msix" || virtio_net::completion_name() == "intx",
        "interrupt-completion",
        &mut passed,
        &mut total,
    );
    require(
        virtio_net::rx_queue_size() >= 4 && virtio_net::tx_queue_size() >= 4,
        "queue-sizes",
        &mut passed,
        &mut total,
    );
    let mac = virtio_net::mac();
    require(
        mac[0] & 1 == 0 && mac.iter().any(|&byte| byte != 0),
        "valid-mac",
        &mut passed,
        &mut total,
    );
    kprintln!(
        "FORGEFRAME: m5b gate driver completion={} irq-vector={} rx-queue-size={} tx-queue-size={} rx-buffers={} tx-buffers={} dma-frames={} mac={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} mac-source={} ip={}.{}.{}.{} gateway={}.{}.{}.{}",
        virtio_net::completion_name(),
        crate::arch::x86_64::idt::NET_VECTOR,
        virtio_net::rx_queue_size(),
        virtio_net::tx_queue_size(),
        virtio_net::RX_BUFFERS,
        virtio_net::TX_BUFFERS,
        virtio_net::owned_frame_count(),
        mac[0], mac[1], mac[2], mac[3], mac[4], mac[5],
        virtio_net::mac_source(),
        LOCAL_IP[0], LOCAL_IP[1], LOCAL_IP[2], LOCAL_IP[3],
        GATEWAY_IP[0], GATEWAY_IP[1], GATEWAY_IP[2], GATEWAY_IP[3]
    );
    // M5B-2: the stack now acquires its address by DHCP before ARP/ICMP tests.
    let dhcp_bound = wait_net(600, || net::config_state() == net::STATE_BOUND && net::dhcp_enabled());
    require(dhcp_bound, "dhcp-bound", &mut passed, &mut total);
    let bound_config = net::extended_counters();
    kprintln!(
        "FORGEFRAME: m5b dhcp bound ip={}.{}.{}.{} netmask={}.{}.{}.{} gateway={}.{}.{}.{} dns={}.{}.{}.{} lease-seconds={}",
        net::local_ip()[0], net::local_ip()[1], net::local_ip()[2], net::local_ip()[3],
        net::netmask()[0], net::netmask()[1], net::netmask()[2], net::netmask()[3],
        net::gateway_ip()[0], net::gateway_ip()[1], net::gateway_ip()[2], net::gateway_ip()[3],
        net::dns_ip()[0], net::dns_ip()[1], net::dns_ip()[2], net::dns_ip()[3],
        bound_config.lease_seconds
    );
    record_baseline();
    log_stats("begin");

    // 1. ARP resolves the user-mode gateway 10.0.2.2 from a real ARP reply.
    let _gateway_mac = resolve_gateway("gateway", &mut passed, &mut total);

    // 2. ICMP echo request to the gateway gets a real echo reply.
    let replies_before = net::counters().arp_replies;
    let echo_sent = icmp::send_echo(GATEWAY_IP, PING_ID, PING_SEQ, 32);
    require(echo_sent, "ping-send", &mut passed, &mut total);
    let got_reply = wait_net(300, || icmp::echo_reply_matches(PING_ID, PING_SEQ));
    require(got_reply, "ping-reply-timeout", &mut passed, &mut total);
    require(
        icmp::pending_reply_bytes() == 40,
        "ping-reply-length",
        &mut passed,
        &mut total,
    );
    kprintln!(
        "FORGEFRAME: m5b icmp ping dst={}.{}.{}.{} id={} seq={} payload={} reply=yes reply-bytes={}",
        GATEWAY_IP[0], GATEWAY_IP[1], GATEWAY_IP[2], GATEWAY_IP[3],
        PING_ID,
        PING_SEQ,
        32,
        icmp::pending_reply_bytes()
    );
    let _ = replies_before;

    // 3. The same counters are visible to a user process through SYS_SYSINFO.
    log_stats("sysinfo-expected");
    let snapshot_pid = spawn_maybe("m5b-sysinfo", 1);
    sched::run_until_pid_gone(snapshot_pid);
    let snapshot = sched::history_for(snapshot_pid).unwrap_or_else(|| fail("snapshot-history"));
    require(
        !snapshot.killed && snapshot.status == 0,
        "sysinfo-user-exit",
        &mut passed,
        &mut total,
    );

    // 4. The cached gateway entry expires after its TTL; wait in tickless idle
    //    and prove the timer did not keep firing every tick. Refresh the entry
    //    immediately before the measurement so the TTL window starts here.
    let _ = resolve_gateway("gateway-expiry", &mut passed, &mut total);
    let (_, _, irqs_before) = timer::tickless_stats();
    let ticks_before = timer::ticks();
    let expired = wait_net(arp::CACHE_TTL_TICKS + 60, || !arp::resolved(GATEWAY_IP));
    let ticks_after = timer::ticks();
    let (_, _, irqs_after) = timer::tickless_stats();
    require(expired, "arp-expiry-timeout", &mut passed, &mut total);
    let miss = arp::lookup(GATEWAY_IP);
    require(miss.is_none(), "arp-expired-lookup-miss", &mut passed, &mut total);
    let elapsed = ticks_after.saturating_sub(ticks_before);
    let timer_irqs = irqs_after.saturating_sub(irqs_before);
    require(elapsed >= arp::CACHE_TTL_TICKS, "arp-expiry-elapsed", &mut passed, &mut total);
    require(timer_irqs <= 4, "idle-tickless-during-expiry", &mut passed, &mut total);
    kprintln!(
        "FORGEFRAME: m5b gate arp-expired ip={}.{}.{}.{} elapsed-ticks={} timer-irqs={} tickless={} expired-count={} lookup-miss=yes",
        GATEWAY_IP[0], GATEWAY_IP[1], GATEWAY_IP[2], GATEWAY_IP[3],
        elapsed,
        timer_irqs,
        yes_no(timer_irqs <= 4),
        net::counters().arp_expired
    );

    // Re-resolve after expiry so the later host peer has a cached gateway too.
    let _ = resolve_gateway("gateway-again", &mut passed, &mut total);

    // 5. Real inbound frames from the socket peer: ARP request, echo request,
    //    malformed fixtures and a magic echo request that marks the end.
    log_stats("inbound-before");
    flush_sink();
    let inbound_before = net::counters();
    let requests_before = icmp::request_count();
    let answered_before = net::echo_answered();
    kprintln!(
        "FORGEFRAME: m5b gate host-ready mac={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} ip={}.{}.{}.{} gateway={}.{}.{}.{}",
        mac[0], mac[1], mac[2], mac[3], mac[4], mac[5],
        LOCAL_IP[0], LOCAL_IP[1], LOCAL_IP[2], LOCAL_IP[3],
        GATEWAY_IP[0], GATEWAY_IP[1], GATEWAY_IP[2], GATEWAY_IP[3]
    );
    let inbound_done = wait_net(1500, || {
        icmp::last_request_seq() == HOST_REQUEST_SEQ as u64
    });
    require(inbound_done, "host-inbound-timeout", &mut passed, &mut total);
    let inbound_after = net::counters();
    let malformed_delta = inbound_after.malformed.saturating_sub(inbound_before.malformed);
    let checksum_delta = inbound_after
        .bad_checksum
        .saturating_sub(inbound_before.bad_checksum);
    let fragments_delta = inbound_after
        .fragments_refused
        .saturating_sub(inbound_before.fragments_refused);
    let arp_requests_delta = inbound_after
        .arp_requests
        .saturating_sub(inbound_before.arp_requests);
    let requests_delta = icmp::request_count().saturating_sub(requests_before);
    let answered_delta = net::echo_answered().saturating_sub(answered_before);
    require(malformed_delta >= 4, "inbound-malformed-counted", &mut passed, &mut total);
    require(checksum_delta >= 1, "inbound-checksum-counted", &mut passed, &mut total);
    require(fragments_delta >= 1, "inbound-fragment-refused", &mut passed, &mut total);
    require(arp_requests_delta >= 1, "inbound-arp-request", &mut passed, &mut total);
    require(requests_delta >= 2, "inbound-echo-requests", &mut passed, &mut total);
    require(answered_delta >= 2, "inbound-echo-answered", &mut passed, &mut total);
    kprintln!(
        "FORGEFRAME: m5b gate inbound-done malformed-delta={} bad-checksum-delta={} fragments-delta={} arp-requests-delta={} echo-requests-delta={} echo-answered-delta={} last-seq={}",
        malformed_delta,
        checksum_delta,
        fragments_delta,
        arp_requests_delta,
        requests_delta,
        answered_delta,
        icmp::last_request_seq()
    );
    log_stats("inbound-done");

    // 6. Frame flood while a user process stays runnable. The scheduler loop
    //    polls a bounded batch per pass; the RX queue drops overflow and counts
    //    it. The user process must finish with status 0 during the flood.
    let flood_before = net::counters();
    let queue_drops_before = virtio_net::rx_queue_drops();
    let busy_start = timer::ticks();
    kprintln!("FORGEFRAME: m5b gate flood-begin");
    let busy_pid = spawn_maybe("m5b-busy", 0);
    sched::run_until_pid_gone(busy_pid);
    let busy_end = timer::ticks();
    let busy_record = sched::history_for(busy_pid).unwrap_or_else(|| fail("busy-history"));
    require(
        !busy_record.killed && busy_record.status == 0,
        "flood-user-exit",
        &mut passed,
        &mut total,
    );
    require(busy_record.slices >= 8, "flood-user-slices", &mut passed, &mut total);
    require(
        busy_end.saturating_sub(busy_start) >= 200,
        "flood-user-elapsed",
        &mut passed,
        &mut total,
    );
    let flood_magic = wait_net(1500, || {
        icmp::last_request_seq() == FLOOD_DONE_SEQ as u64
    });
    require(flood_magic, "flood-done-timeout", &mut passed, &mut total);
    let flood_after = net::counters();
    let flood_rx = flood_after.rx_frames.saturating_sub(flood_before.rx_frames);
    let flood_dropped = flood_after
        .rx_dropped
        .saturating_sub(flood_before.rx_dropped);
    let queue_drops = virtio_net::rx_queue_drops().saturating_sub(queue_drops_before);
    require(flood_rx >= 100, "flood-frames-observed", &mut passed, &mut total);
    require(flood_dropped >= 1, "flood-drops-counted", &mut passed, &mut total);
    require(queue_drops >= 1, "flood-queue-full-drops", &mut passed, &mut total);
    kprintln!(
        "FORGEFRAME: m5b gate flood-end rx-delta={} dropped-delta={} queue-full-drops={} user-slices={} user-run-ticks={} user-status={} user-killed={} elapsed-ticks={} scheduler-ran=yes",
        flood_rx,
        flood_dropped,
        queue_drops,
        busy_record.slices,
        busy_record.run_ticks,
        busy_record.status,
        yes_no(busy_record.killed),
        busy_end.saturating_sub(busy_start)
    );

    // 7. Idle after the flood stays tickless: one timer expiry over the window.
    let (_, _, idle_irqs_before) = timer::tickless_stats();
    let idle_ticks_before = timer::ticks();
    let _ = wait_net(120, || false);
    let idle_ticks_after = timer::ticks();
    let (_, _, idle_irqs_after) = timer::tickless_stats();
    let idle_elapsed = idle_ticks_after.saturating_sub(idle_ticks_before);
    let idle_irqs = idle_irqs_after.saturating_sub(idle_irqs_before);
    require(idle_elapsed >= 110, "idle-window-elapsed", &mut passed, &mut total);
    require(idle_irqs <= 4, "idle-post-flood-tickless", &mut passed, &mut total);
    kprintln!(
        "FORGEFRAME: m5b gate idle-after-flood elapsed-ticks={} timer-irqs={} tickless={}",
        idle_elapsed,
        idle_irqs,
        yes_no(idle_irqs <= 4)
    );

    check_no_leak("final", &mut passed, &mut total);
    log_stats("final");

    // 8. Teardown resets the device and returns every driver-owned DMA frame.
    let Some(before_teardown) = frames::stats() else {
        fail("teardown-frame-stats");
    };
    let owned = virtio_net::owned_frame_count() as u64;
    let teardown = virtio_net::teardown();
    require(teardown.is_ok(), "teardown-pass", &mut passed, &mut total);
    let Some(after_teardown) = frames::stats() else {
        fail("teardown-frame-stats-after");
    };
    require(
        after_teardown.free == before_teardown.free + owned && owned > 0,
        "teardown-freed-all-dma-frames",
        &mut passed,
        &mut total,
    );
    kprintln!(
        "FORGEFRAME: m5b gate teardown free-frames-before={} free-frames-after={} frames-freed={} owned-remaining=0 pass=yes",
        before_teardown.free,
        after_teardown.free,
        owned
    );

    let counters = net::counters();
    kprintln!(
        "FORGEFRAME: M5B PASS checks={}/{} rx-frames={} tx-frames={} rx-dropped={} bad-checksum={} malformed={} fragments-refused={} arp-requests={} arp-replies={} arp-cache-hits={} arp-cache-misses={} arp-expired={} queue-drops={} irq-count={} completion={} mac={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} no-leaks=yes",
        passed,
        total,
        counters.rx_frames,
        counters.tx_frames,
        counters.rx_dropped,
        counters.bad_checksum,
        counters.malformed,
        counters.fragments_refused,
        counters.arp_requests,
        counters.arp_replies,
        counters.arp_cache_hits,
        counters.arp_cache_misses,
        counters.arp_expired,
        virtio_net::rx_queue_drops(),
        virtio_net::irq_count(),
        virtio_net::completion_name(),
        mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]
    );
    kprintln!(
        "FORGEFRAME: m5b gate exit via port 0xf4 code=0x{:x}",
        QEMU_M5B_EXIT_CODE
    );
    // SAFETY: this image is built with the QEMU-only exit device.
    unsafe { qemu_test_exit(QEMU_M5B_EXIT_CODE) }
}

fn flush_sink() {}
