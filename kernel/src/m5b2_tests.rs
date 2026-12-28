//! Milestone 5B-2 gate: DHCP client, kernel UDP, DNS resolver and network
//! syscalls.
//!
//! One image runs three host-selected network scenarios:
//!  * online:  QEMU user-mode networking supplies DHCP and the real resolver;
//!  * peer:    a socket-hub peer acts as DHCP server (short leases, malformed
//!             replies) and DNS/UDP/ICMP fixture server;
//!  * fallback: a socket-only hub with no peer proves the static fallback.
//!
//! The host selects the scenario by what it attaches at boot; the guest
//! branches on whether a lease arrived and whether it is a short peer lease.

use core::sync::atomic::{AtomicU64, Ordering};

use crate::arch::x86_64::{
    cpu, qemu_test_exit, QEMU_M5B2_EXIT_CODE,
};
use crate::heap;
use crate::kprintln;
use crate::memory::frames;
use crate::net::{self, arp, dns, icmp, udp};
use crate::process;
use crate::sched::{self, SpawnError};
use crate::timer;
use crate::netdev;

const PEER_HOST_IP: [u8; 4] = [10, 0, 2, 2];
const PEER_DEAD_IP: [u8; 4] = [10, 0, 2, 254];
const UDP_TEST_PORT: u16 = 7777;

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
    kprintln!("FORGEFRAME: FATAL: m5b2 gate failed check={}", what);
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

fn log_ip(label: &str, ip: [u8; 4]) -> [u8; 4] {
    kprintln!(
        "FORGEFRAME: m5b2 gate {}={}.{}.{}.{}",
        label, ip[0], ip[1], ip[2], ip[3]
    );
    ip
}

fn record_baseline() {
    let Some(stats) = frames::stats() else {
        fail("baseline-frame-stats");
    };
    let heap_stats = heap::stats();
    BASELINE_FREE_FRAMES.store(stats.free, Ordering::SeqCst);
    BASELINE_HEAP_IN_USE.store(heap_stats.in_use_bytes, Ordering::SeqCst);
    kprintln!(
        "FORGEFRAME: m5b2 gate baseline frames-allocated={} free-frames={} heap-in-use-bytes={} net-frames-owned={}",
        stats.allocated,
        stats.free,
        heap_stats.in_use_bytes,
        netdev::owned_frame_count()
    );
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
        "FORGEFRAME: m5b2 gate leak label={} free-frames={} free-baseline={} free-equal={} heap-in-use={} heap-baseline={} heap-equal={} live={} zombies={} occupied={} pass=yes",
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

/// Wait in tickless idle, processing incoming frames on every wake, until
/// `predicate` holds or `timeout_ticks` elapsed.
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
        let wake = match net::next_deadline() {
            Some(net_deadline) => deadline.min(net_deadline),
            None => deadline,
        };
        if timer::arm_idle_until(Some(wake)) == timer::IdleArm::Expired {
            continue;
        }
        // SAFETY: IDT gates, APIC timer and net IRQ are ready; the caller is
        // in kernel context with nothing half-updated.
        unsafe { cpu::wait_for_interrupt() };
    }
}

fn spawn_elf(name: &'static str, image: &[u8], label: &'static str, case: u64) -> u64 {
    match sched::spawn(name, image, label, case, 0) {
        Ok(pid) => pid,
        Err(SpawnError::TableFull) => fail("spawn-table-full"),
        Err(SpawnError::ElfRefused(reason)) => {
            kprintln!("FORGEFRAME: m5b2 spawn failed reason=elf-refused code={}", reason);
            fail("spawn-elf-refused")
        }
        Err(SpawnError::OutOfFrames) => fail("spawn-out-of-frames"),
        Err(SpawnError::Invariant(reason)) => {
            kprintln!("FORGEFRAME: m5b2 spawn failed reason={}", reason);
            fail("spawn-invariant")
        }
    }
}

fn run_user(name: &'static str, image: &[u8], label: &'static str, case: u64) -> u64 {
    let pid = spawn_elf(name, image, label, case);
    sched::run_until_pid_gone(pid);
    let record = sched::history_for(pid).unwrap_or_else(|| fail("user-history"));
    record.status
}

fn log_counters(label: &str) {
    let c = net::extended_counters();
    kprintln!(
        "FORGEFRAME: m5b2 counters label={} rx-frames={} tx-frames={} rx-dropped={} dhcp-tx={} dhcp-rx={} dhcp-offers={} dhcp-acks={} dhcp-bad-xid={} dhcp-bad-mac={} dhcp-bad-option={} dhcp-oversize={} dhcp-missing-end={} dhcp-bad-type={} dhcp-drops={} dhcp-timeouts={} dhcp-fallbacks={} dhcp-renewals={} dhcp-rebinds={} dhcp-expired={} udp-tx={} udp-rx={} udp-bad-checksum={} udp-queue-drops={} udp-no-port={} udp-unreachable-sent={} dns-queries={} dns-replies={} dns-retries={} dns-timeouts={} dns-bad-id={} dns-bad-source={} dns-drops-format={} dns-cache-hits={} dns-cache-misses={} dns-cache-expired={} dns-cache-evictions={} dns-cache-entries={} icmp-echo-sent={} icmp-echo-replies={} icmp-unreachable-sent={} queue-drops={}",
        label,
        c.rx_frames,
        c.tx_frames,
        c.rx_dropped,
        c.dhcp_tx,
        c.dhcp_rx,
        c.dhcp_offers,
        c.dhcp_acks,
        c.dhcp_bad_xid,
        c.dhcp_bad_mac,
        c.dhcp_bad_option,
        c.dhcp_oversize,
        c.dhcp_missing_end,
        c.dhcp_bad_type,
        c.dhcp_drops,
        c.dhcp_timeouts,
        c.dhcp_fallbacks,
        c.dhcp_renewals,
        c.dhcp_rebinds,
        c.dhcp_expired,
        c.udp_tx,
        c.udp_rx,
        c.udp_bad_checksum,
        c.udp_queue_drops,
        c.udp_no_port,
        c.udp_unreachable_sent,
        c.dns_queries,
        c.dns_replies,
        c.dns_retries,
        c.dns_timeouts,
        c.dns_bad_id,
        c.dns_bad_source,
        c.dns_drops_format,
        c.dns_cache_hits,
        c.dns_cache_misses,
        c.dns_cache_expired,
        c.dns_cache_evictions,
        c.dns_cache_entries,
        c.icmp_echo_sent,
        c.icmp_echo_replies,
        c.icmp_unreachable_sent,
        netdev::rx_queue_drops()
    );
}

fn teardown(passed: &mut u32, total: &mut u32) {
    let Some(before) = frames::stats() else {
        fail("teardown-frame-stats");
    };
    let owned = netdev::owned_frame_count() as u64;
    let result = netdev::teardown();
    require(result.is_ok(), "teardown-pass", passed, total);
    let Some(after) = frames::stats() else {
        fail("teardown-frame-stats-after");
    };
    require(
        after.free == before.free + owned && owned > 0,
        "teardown-freed-all-dma-frames",
        passed,
        total,
    );
    kprintln!(
        "FORGEFRAME: m5b2 gate teardown free-frames-before={} free-frames-after={} frames-freed={} owned-remaining=0 pass=yes",
        before.free,
        after.free,
        owned
    );
}

fn finish_gate(mode: &str, passed: u32, total: u32) -> ! {
    log_counters("final");
    kprintln!(
        "FORGEFRAME: M5B2 PASS checks={}/{} mode={}",
        passed,
        total,
        mode
    );
    kprintln!(
        "FORGEFRAME: m5b2 gate exit via port 0xf4 code=0x{:x}",
        QEMU_M5B2_EXIT_CODE
    );
    // SAFETY: this image is built with the QEMU-only exit device.
    unsafe { qemu_test_exit(QEMU_M5B2_EXIT_CODE) }
}

fn idle_window(mode: &str, passed: &mut u32, total: &mut u32) {
    let (_, _, irqs_before) = timer::tickless_stats();
    let ticks_before = timer::ticks();
    let _ = wait_net(120, || false);
    let ticks_after = timer::ticks();
    let (_, _, irqs_after) = timer::tickless_stats();
    let elapsed = ticks_after.saturating_sub(ticks_before);
    let irqs = irqs_after.saturating_sub(irqs_before);
    require(elapsed >= 110, "idle-window-elapsed", passed, total);
    require(irqs <= 4, "idle-tickless", passed, total);
    kprintln!(
        "FORGEFRAME: m5b2 gate idle mode={} elapsed-ticks={} timer-irqs={} tickless={}",
        mode,
        elapsed,
        irqs,
        yes_no(irqs <= 4)
    );
}

fn run_fallback(passed: &mut u32, total: &mut u32) -> ! {
    kprintln!("FORGEFRAME: m5b2 gate mode=fallback");
    let c = net::extended_counters();
    let ip = log_ip("fallback-ip", net::local_ip());
    let mask = net::netmask();
    let gateway = net::gateway_ip();
    let server_dns = net::dns_ip();
    require(net::config_state() == net::STATE_FALLBACK, "fallback-state", passed, total);
    require(!net::dhcp_enabled(), "fallback-static-dhcp-off", passed, total);
    require(ip == [10, 0, 2, 15], "fallback-address", passed, total);
    require(mask == [255, 255, 255, 0], "fallback-mask", passed, total);
    require(gateway == [10, 0, 2, 2], "fallback-gateway", passed, total);
    require(server_dns == [10, 0, 2, 3], "fallback-dns", passed, total);
    require(net::lease_seconds() == 0, "fallback-no-lease", passed, total);
    require(c.dhcp_fallbacks >= 1 && c.dhcp_timeouts >= 1, "fallback-counted", passed, total);
    kprintln!(
        "FORGEFRAME: m5b2 gate fallback ip={}.{}.{}.{} netmask={}.{}.{}.{} gateway={}.{}.{}.{} dns={}.{}.{}.{} fallbacks={} timeouts={} dhcp-enabled=0 lease-seconds=0",
        ip[0], ip[1], ip[2], ip[3], mask[0], mask[1], mask[2], mask[3],
        gateway[0], gateway[1], gateway[2], gateway[3],
        server_dns[0], server_dns[1], server_dns[2], server_dns[3],
        c.dhcp_fallbacks, c.dhcp_timeouts
    );
    record_baseline();
    let status = run_user("m5b2-sysinfo", process::M5B2_ELF, "m5b2.elf", 2);
    require(status == 0, "fallback-user-sysinfo-exit", passed, total);
    kprintln!("FORGEFRAME: m5b2 gate sysinfo-user mode=fallback status={}", status);
    idle_window("fallback", passed, total);
    check_no_leak("final", passed, total);
    teardown(passed, total);
    finish_gate("fallback", *passed, *total)
}

fn run_online(passed: &mut u32, total: &mut u32) -> ! {
    kprintln!("FORGEFRAME: m5b2 gate mode=online");
    let c = net::extended_counters();
    let ip = log_ip("online-ip", net::local_ip());
    require(net::config_state() == net::STATE_BOUND, "online-bound", passed, total);
    require(net::dhcp_enabled(), "online-dhcp-enabled", passed, total);
    require(ip == [10, 0, 2, 15], "online-slirp-address", passed, total);
    require(net::gateway_ip() == [10, 0, 2, 2], "online-slirp-gateway", passed, total);
    require(net::dns_ip() == [10, 0, 2, 3], "online-slirp-dns", passed, total);
    require(c.dhcp_acks >= 1 && c.dhcp_offers >= 1, "online-dhcp-exchange", passed, total);
    require(c.lease_seconds >= 3600, "online-long-lease", passed, total);
    kprintln!(
        "FORGEFRAME: m5b2 gate dhcp-bound mode=online ip={}.{}.{}.{} netmask={}.{}.{}.{} gateway={}.{}.{}.{} dns={}.{}.{}.{} server={}.{}.{}.{} lease-seconds={} offers={} acks={}",
        ip[0], ip[1], ip[2], ip[3],
        net::netmask()[0], net::netmask()[1], net::netmask()[2], net::netmask()[3],
        net::gateway_ip()[0], net::gateway_ip()[1], net::gateway_ip()[2], net::gateway_ip()[3],
        net::dns_ip()[0], net::dns_ip()[1], net::dns_ip()[2], net::dns_ip()[3],
        net::dhcp_server()[0], net::dhcp_server()[1], net::dhcp_server()[2], net::dhcp_server()[3],
        c.lease_seconds, c.dhcp_offers, c.dhcp_acks
    );
    record_baseline();
    let online_status = run_user("m5b2-online", process::M5B2_ELF, "m5b2.elf", 1);
    require(online_status == 0, "online-user-exit", passed, total);
    kprintln!("FORGEFRAME: m5b2 gate online-user status={}", online_status);
    let sysinfo_status = run_user("m5b2-sysinfo", process::M5B2_ELF, "m5b2.elf", 2);
    require(sysinfo_status == 0, "online-user-sysinfo-exit", passed, total);
    kprintln!("FORGEFRAME: m5b2 gate sysinfo-user mode=online status={}", sysinfo_status);
    let final_c = net::extended_counters();
    require(final_c.icmp_echo_sent >= 1 && final_c.icmp_echo_replies >= 1, "online-echo-counters", passed, total);
    require(final_c.dns_queries >= 1 && final_c.dns_replies >= 1, "online-dns-counters", passed, total);
    idle_window("online", passed, total);
    check_no_leak("final", passed, total);
    teardown(passed, total);
    finish_gate("online", *passed, *total)
}

fn resolve_code(name: &[u8], timeout_ticks: u64) -> (i64, [u8; 4]) {
    let mut out = [[0u8; 4]; dns::MAX_ADDRESSES];
    match dns::resolve(name, timeout_ticks, &mut out) {
        Ok(count) => (count as i64, out[0]),
        Err(error) => (error.code(), [0; 4]),
    }
}

fn run_peer(passed: &mut u32, total: &mut u32) -> ! {
    kprintln!("FORGEFRAME: m5b2 gate mode=peer");
    let initial = net::extended_counters();
    let ip = log_ip("peer-ip", net::local_ip());
    require(net::config_state() == net::STATE_BOUND, "peer-first-bound", passed, total);
    require(net::dhcp_enabled(), "peer-dhcp-enabled", passed, total);
    require(ip == [10, 0, 2, 60], "peer-address", passed, total);
    require(net::netmask() == [255, 255, 255, 0], "peer-mask", passed, total);
    require(net::gateway_ip() == PEER_HOST_IP, "peer-gateway", passed, total);
    require(net::dns_ip() == [10, 0, 2, 53], "peer-dns", passed, total);
    require(net::lease_seconds() == 15, "peer-first-short-lease", passed, total);
    let fixtures_ok = initial.dhcp_bad_xid >= 1
        && initial.dhcp_bad_mac >= 1
        && initial.dhcp_bad_option >= 2
        && initial.dhcp_oversize >= 1
        && initial.dhcp_missing_end >= 1
        && initial.dhcp_bad_type >= 1
        && initial.dhcp_drops >= 7;
    require(fixtures_ok, "peer-dhcp-fixtures-counted", passed, total);
    kprintln!(
        "FORGEFRAME: m5b2 gate dhcp-fixtures bad-xid={} bad-mac={} bad-option={} oversize={} missing-end={} bad-type={} drops={}",
        initial.dhcp_bad_xid,
        initial.dhcp_bad_mac,
        initial.dhcp_bad_option,
        initial.dhcp_oversize,
        initial.dhcp_missing_end,
        initial.dhcp_bad_type,
        initial.dhcp_drops
    );
    kprintln!(
        "FORGEFRAME: m5b2 gate dhcp-bound mode=peer ip={}.{}.{}.{} lease-seconds=15 offers={} acks={}",
        ip[0], ip[1], ip[2], ip[3], initial.dhcp_offers, initial.dhcp_acks
    );
    record_baseline();
    log_counters("peer-start");

    // Renewal: at T1 the peer ACKs with a shorter 4-second lease.
    let renewed = wait_net(1600, || {
        let c = net::extended_counters();
        c.dhcp_renewals >= 1 && c.dhcp_acks >= initial.dhcp_acks + 1 && net::config_state() == net::STATE_BOUND && net::lease_seconds() == 4
    });
    require(renewed, "peer-renewal-timeout", passed, total);
    let after_renew = net::extended_counters();
    kprintln!(
        "FORGEFRAME: m5b2 gate dhcp-renewal renewals={} acks={} lease-seconds={} state={}",
        after_renew.dhcp_renewals,
        after_renew.dhcp_acks,
        net::lease_seconds(),
        net::config_state()
    );

    // Expiry: the peer ignores renewal and rebinding, so T2 fires and the
    // lease expires back to unconfigured.
    let expired = wait_net(1200, || {
        let c = net::extended_counters();
        c.dhcp_expired >= 1 && net::config_state() == net::STATE_UNCONFIGURED
    });
    require(expired, "peer-expiry-timeout", passed, total);
    let after_expire = net::extended_counters();
    require(
        after_expire.dhcp_rebinds >= 1,
        "peer-rebind-counted",
        passed,
        total,
    );
    require(!net::configured(), "peer-expired-unconfigured", passed, total);
    kprintln!(
        "FORGEFRAME: m5b2 gate dhcp-expired expired={} rebinds={} renewals={} state={} ip={}.{}.{}.{}",
        after_expire.dhcp_expired,
        after_expire.dhcp_rebinds,
        after_expire.dhcp_renewals,
        net::config_state(),
        net::local_ip()[0], net::local_ip()[1], net::local_ip()[2], net::local_ip()[3]
    );

    // Reacquire: the client restarts discovery and the peer supplies a long
    // lease for the remaining protocol tests.
    let reacquired = wait_net(900, || {
        net::config_state() == net::STATE_BOUND && net::lease_seconds() >= 60 && net::local_ip() == [10, 0, 2, 60]
    });
    require(reacquired, "peer-reacquire-timeout", passed, total);
    let after_reacquire = net::extended_counters();
    let lease = net::lease_seconds();
    let ip = log_ip("ready-ip", net::local_ip());
    kprintln!(
        "FORGEFRAME: m5b2 gate dhcp-reacquired lease-seconds={} offers={} acks={} ip={}.{}.{}.{}",
        lease, after_reacquire.dhcp_offers, after_reacquire.dhcp_acks, ip[0], ip[1], ip[2], ip[3]
    );
    let mac = netdev::mac();
    kprintln!(
        "FORGEFRAME: m5b2 gate ready mac={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} ip={}.{}.{}.{} gateway={}.{}.{}.{} dns={}.{}.{}.{} lease-seconds={}",
        mac[0], mac[1], mac[2], mac[3], mac[4], mac[5],
        ip[0], ip[1], ip[2], ip[3],
        net::gateway_ip()[0], net::gateway_ip()[1], net::gateway_ip()[2], net::gateway_ip()[3],
        net::dns_ip()[0], net::dns_ip()[1], net::dns_ip()[2], net::dns_ip()[3],
        lease
    );
    let sysinfo_status = run_user("m5b2-sysinfo", process::M5B2_ELF, "m5b2.elf", 2);
    require(sysinfo_status == 0, "peer-user-sysinfo-exit", passed, total);
    kprintln!("FORGEFRAME: m5b2 gate sysinfo-user mode=peer status={}", sysinfo_status);

    idle_window("peer", passed, total);

    // ICMP echo syscall-style probe: real reply from the peer, then timeout.
    let echo_before = net::extended_counters();
    let rtt = icmp::echo_request(PEER_HOST_IP, 32, 300);
    let timeout_ret = icmp::echo_request(PEER_DEAD_IP, 32, 80);
    let echo_after = net::extended_counters();
    require(rtt >= 0, "peer-echo-reply", passed, total);
    require(timeout_ret == net::E_NET_TIMEOUT, "peer-echo-timeout", passed, total);
    require(
        echo_after.icmp_echo_sent > echo_before.icmp_echo_sent
            && echo_after.icmp_echo_replies > echo_before.icmp_echo_replies,
        "peer-echo-counters",
        passed,
        total,
    );
    kprintln!(
        "FORGEFRAME: m5b2 gate echo rtt-ticks={} timeout-ret={} sent={} replies={}",
        rtt, timeout_ret, echo_after.icmp_echo_sent, echo_after.icmp_echo_replies
    );

    // DNS untrusted-response fixtures. Resolve the DNS server's MAC first so
    // every resolver attempt actually transmits a query. Each malformed
    // response must be dropped and counted; the resolver retries and times out.
    let dns_server_ip = [10, 0, 2, 53];
    let _ = arp::send_request(dns_server_ip);
    let dns_arp = wait_net(200, || arp::resolved(dns_server_ip));
    require(dns_arp, "dns-arp-resolve", passed, total);
    let dns_before = net::extended_counters();
    let bad_names: [&[u8]; 7] = [
        b"loop.test",
        b"forward.test",
        b"truncated.test",
        b"oversizename.test",
        b"cname.test",
        b"wrongid.test",
        b"wrongsource.test",
    ];
    for name in bad_names {
        let (result, _) = resolve_code(name, 90);
        require(result == net::E_NET_TIMEOUT, "dns-fixture-timeout", passed, total);
        let mut label = [0u8; 32];
        let mut len = 0usize;
        while len < name.len() && len < label.len() {
            label[len] = name[len];
            len += 1;
        }
        kprintln!(
            "FORGEFRAME: m5b2 gate dns-fixture name={} ret={}",
            core::str::from_utf8(&label[..len]).unwrap_or("?"),
            result
        );
    }
    let dns_after = net::extended_counters();
    let format_delta = dns_after.dns_drops_format.saturating_sub(dns_before.dns_drops_format);
    let bad_id_delta = dns_after.dns_bad_id.saturating_sub(dns_before.dns_bad_id);
    let bad_source_delta = dns_after.dns_bad_source.saturating_sub(dns_before.dns_bad_source);
    let retry_delta = dns_after.dns_retries.saturating_sub(dns_before.dns_retries);
    let timeout_delta = dns_after.dns_timeouts.saturating_sub(dns_before.dns_timeouts);
    require(format_delta >= 15, "dns-format-drops-counted", passed, total);
    require(bad_id_delta >= 3, "dns-wrong-id-counted", passed, total);
    require(bad_source_delta >= 3, "dns-wrong-source-counted", passed, total);
    require(retry_delta >= 12, "dns-retries-counted", passed, total);
    require(timeout_delta >= 7, "dns-timeouts-counted", passed, total);
    kprintln!(
        "FORGEFRAME: m5b2 gate dns-fixture-summary drops-format={} bad-id={} bad-source={} retries={} timeouts={}",
        format_delta, bad_id_delta, bad_source_delta, retry_delta, timeout_delta
    );

    // DNS cache bound: nine distinct names, bounded to eight entries, with an
    // eviction, then a cache hit that sends no new query.
    let cache_before = net::extended_counters();
    let names: [&[u8]; 9] = [
        b"c0.test", b"c1.test", b"c2.test", b"c3.test", b"c4.test",
        b"c5.test", b"c6.test", b"c7.test", b"c8.test",
    ];
    let mut last_ip = [0u8; 4];
    for name in names {
        let (result, address) = resolve_code(name, 300);
        require(result == 1, "dns-cache-fixture-ok", passed, total);
        last_ip = address;
    }
    let entries = dns::cache_len();
    let cache_mid = net::extended_counters();
    let evictions = cache_mid.dns_cache_evictions.saturating_sub(cache_before.dns_cache_evictions);
    require(entries == dns::MAX_CACHE_ENTRIES, "dns-cache-bounded-8", passed, total);
    require(evictions >= 1, "dns-cache-eviction-counted", passed, total);
    let queries_mid = cache_mid.dns_queries;
    let (hit_result, hit_ip) = resolve_code(b"c3.test", 200);
    let cache_after = net::extended_counters();
    require(hit_result == 1 && hit_ip == [10, 0, 2, 73], "dns-cache-hit-address", passed, total);
    require(cache_after.dns_queries == queries_mid, "dns-cache-hit-no-query", passed, total);
    require(cache_after.dns_cache_hits > cache_before.dns_cache_hits, "dns-cache-hit-counted", passed, total);
    kprintln!(
        "FORGEFRAME: m5b2 gate dns-cache entries={} max={} evictions={} hits={} hit-ip={}.{}.{}.{} queries-delta={} last-ip={}.{}.{}.{}",
        entries,
        dns::MAX_CACHE_ENTRIES,
        evictions,
        cache_after.dns_cache_hits.saturating_sub(cache_before.dns_cache_hits),
        hit_ip[0], hit_ip[1], hit_ip[2], hit_ip[3],
        cache_after.dns_queries.saturating_sub(cache_before.dns_queries),
        last_ip[0], last_ip[1], last_ip[2], last_ip[3]
    );

    // TTL cap: a very large record TTL is capped at 3600 seconds.
    let (cap_result, cap_ip) = resolve_code(b"cap.test", 300);
    require(cap_result == 1 && cap_ip == [10, 0, 2, 61], "dns-cap-fixture-ok", passed, total);
    let cap_ttl = dns::cached_ttl_ticks(b"cap.test").unwrap_or(0);
    let cap_max = dns::TTL_CAP_SECONDS as u64 * timer::TICK_HZ;
    require(cap_ttl <= cap_max && cap_ttl > cap_max.saturating_sub(200), "dns-ttl-capped", passed, total);
    kprintln!(
        "FORGEFRAME: m5b2 gate dns-cap ttl-ticks={} cap-ticks={} ip={}.{}.{}.{} capped=yes",
        cap_ttl, cap_max, cap_ip[0], cap_ip[1], cap_ip[2], cap_ip[3]
    );

    // Cache TTL expiry: 1-second TTL, immediate cache hit, tickless expiry,
    // then a fresh query.
    let ttl_before = net::extended_counters();
    let (ttl_first, ttl_ip) = resolve_code(b"ttl.test", 300);
    require(ttl_first == 1 && ttl_ip == [10, 0, 2, 62], "dns-ttl-fixture-ok", passed, total);
    let ttl_initial = dns::cached_ttl_ticks(b"ttl.test").unwrap_or(0);
    require(ttl_initial > 0 && ttl_initial <= 100, "dns-ttl-initial", passed, total);
    let queries_after_first = net::extended_counters().dns_queries;
    let (ttl_second, _) = resolve_code(b"ttl.test", 200);
    require(ttl_second == 1, "dns-ttl-cache-hit", passed, total);
    require(net::extended_counters().dns_queries == queries_after_first, "dns-ttl-hit-no-query", passed, total);
    let expired = wait_net(150, || dns::cached_ttl_ticks(b"ttl.test").is_none());
    require(expired, "dns-ttl-expiry-timeout", passed, total);
    let after_expiry = net::extended_counters();
    require(
        after_expiry.dns_cache_expired > ttl_before.dns_cache_expired,
        "dns-ttl-expired-counted",
        passed,
        total,
    );
    let (ttl_third, ttl_ip_again) = resolve_code(b"ttl.test", 300);
    require(ttl_third == 1 && ttl_ip_again == [10, 0, 2, 62], "dns-ttl-requery-ok", passed, total);
    let after_requery = net::extended_counters();
    require(after_requery.dns_queries > queries_after_first, "dns-ttl-requery-sent", passed, total);
    kprintln!(
        "FORGEFRAME: m5b2 gate dns-ttl initial-ticks={} expired-delta={} cache-hits={} requery-queries={} ip={}.{}.{}.{}",
        ttl_initial,
        after_expiry.dns_cache_expired.saturating_sub(ttl_before.dns_cache_expired),
        after_requery.dns_cache_hits.saturating_sub(ttl_before.dns_cache_hits),
        after_requery.dns_queries.saturating_sub(queries_after_first),
        ttl_ip_again[0], ttl_ip_again[1], ttl_ip_again[2], ttl_ip_again[3]
    );

    // UDP: bind a test port, prove bad checksum drop, queue overflow drops,
    // closed-port ICMP unreachable, then drain exactly the bounded queue.
    require(udp::bind(UDP_TEST_PORT), "udp-bind", passed, total);
    let arp_before = net::counters();
    require(arp::send_request(PEER_HOST_IP), "udp-arp-send", passed, total);
    let resolved = wait_net(200, || arp::resolved(PEER_HOST_IP));
    require(resolved, "udp-arp-resolve", passed, total);
    let _ = arp_before;
    let udp_before = net::extended_counters();
    kprintln!(
        "FORGEFRAME: m5b2 gate udp-ready port={} ip={}.{}.{}.{}",
        UDP_TEST_PORT, ip[0], ip[1], ip[2], ip[3]
    );
    let udp_arrived = wait_net(400, || {
        let c = net::extended_counters();
        c.udp_queue_drops >= udp_before.udp_queue_drops + 4
            && c.udp_no_port >= udp_before.udp_no_port + 1
            && c.udp_bad_checksum >= udp_before.udp_bad_checksum + 1
    });
    require(udp_arrived, "udp-fixtures-timeout", passed, total);
    // Give the unreachable reply a moment to leave if it was pending on ARP.
    let _ = wait_net(30, || net::extended_counters().udp_unreachable_sent > udp_before.udp_unreachable_sent);
    let mut buffer = [0u8; 128];
    let mut queued = 0u64;
    let mut max_payload = 0usize;
    while let Some(received) = udp::take(UDP_TEST_PORT, &mut buffer) {
        queued += 1;
        if received.len > max_payload {
            max_payload = received.len;
        }
    }
    let port_drops = udp::port_drops(UDP_TEST_PORT);
    let udp_after = net::extended_counters();
    let bad_checksum_delta = udp_after.udp_bad_checksum.saturating_sub(udp_before.udp_bad_checksum);
    let queue_drop_delta = udp_after.udp_queue_drops.saturating_sub(udp_before.udp_queue_drops);
    let no_port_delta = udp_after.udp_no_port.saturating_sub(udp_before.udp_no_port);
    let unreachable_delta = udp_after.udp_unreachable_sent.saturating_sub(udp_before.udp_unreachable_sent);
    require(bad_checksum_delta >= 1, "udp-bad-checksum-counted", passed, total);
    require(queue_drop_delta >= 4, "udp-queue-drops-counted", passed, total);
    require(no_port_delta >= 1, "udp-closed-port-counted", passed, total);
    require(unreachable_delta >= 1, "udp-unreachable-sent", passed, total);
    require(queued == udp::QUEUE_CAP as u64, "udp-queue-cap-drained", passed, total);
    require(port_drops >= 4, "udp-port-drops-counted", passed, total);
    require(max_payload > 0 && max_payload <= udp::MAX_DATAGRAM_BYTES, "udp-payload-bounded", passed, total);
    require(udp::take(UDP_TEST_PORT, &mut buffer).is_none(), "udp-queue-empty-after-drain", passed, total);
    let _ = udp::unbind(UDP_TEST_PORT);
    kprintln!(
        "FORGEFRAME: m5b2 gate udp-done queued={} port-drops={} queue-drops={} bad-checksum={} no-port={} unreachable-sent={}",
        queued, port_drops, queue_drop_delta, bad_checksum_delta, no_port_delta, unreachable_delta
    );

    // Frame flood while a user process is runnable: the scheduler must still
    // run the process to completion and RX overflow must be counted.
    let flood_before = net::extended_counters();
    let queue_drops_before = netdev::rx_queue_drops();
    let busy_start = timer::ticks();
    kprintln!("FORGEFRAME: m5b2 gate flood-begin");
    let busy_pid = spawn_elf("m5b2-busy", process::M5B_BUSY_ELF, "m5b-busy.elf", 0);
    sched::run_until_pid_gone(busy_pid);
    let busy_end = timer::ticks();
    let busy_record = sched::history_for(busy_pid).unwrap_or_else(|| fail("busy-history"));
    require(!busy_record.killed && busy_record.status == 0, "flood-user-exit", passed, total);
    require(busy_record.slices >= 8, "flood-user-slices", passed, total);
    require(busy_end.saturating_sub(busy_start) >= 200, "flood-user-elapsed", passed, total);
    // Drain any in-flight flood frames before teardown.
    let _ = wait_net(100, || false);
    let flood_after = net::extended_counters();
    let flood_rx = flood_after.rx_frames.saturating_sub(flood_before.rx_frames);
    let flood_dropped = flood_after.rx_dropped.saturating_sub(flood_before.rx_dropped);
    let queue_drops = netdev::rx_queue_drops().saturating_sub(queue_drops_before);
    require(flood_rx >= 100, "flood-frames-observed", passed, total);
    require(flood_dropped >= 1, "flood-drops-counted", passed, total);
    require(queue_drops >= 1, "flood-queue-full-drops", passed, total);
    kprintln!(
        "FORGEFRAME: m5b2 gate flood-end rx-delta={} dropped-delta={} queue-full-drops={} user-slices={} user-run-ticks={} user-status={} user-killed={} elapsed-ticks={} scheduler-ran=yes",
        flood_rx, flood_dropped, queue_drops, busy_record.slices, busy_record.run_ticks,
        busy_record.status, yes_no(busy_record.killed), busy_end.saturating_sub(busy_start)
    );

    check_no_leak("final", passed, total);
    teardown(passed, total);
    finish_gate("peer", *passed, *total)
}

pub fn run_gate() -> ! {
    kprintln!();
    kprintln!("FORGEFRAME: m5b2 gate begin");
    if !netdev::is_initialized() {
        fail("driver-not-initialized");
    }
    let mut passed = 0u32;
    let mut total = 0u32;
    #[cfg(feature = "e1000-gate-test")]
    {
        let (fixture_passed, fixture_total) = crate::e1000::log_fixtures();
        require(
            fixture_total > 0 && fixture_passed == fixture_total,
            "e1000-fixtures",
            &mut passed,
            &mut total,
        );
    }
    let reached = wait_net(800, || {
        let state = net::config_state();
        state == net::STATE_BOUND || state == net::STATE_FALLBACK
    });
    require(reached, "dhcp-result-timeout", &mut passed, &mut total);
    if net::config_state() == net::STATE_FALLBACK {
        run_fallback(&mut passed, &mut total)
    } else if net::lease_seconds() <= 60 {
        run_peer(&mut passed, &mut total)
    } else {
        run_online(&mut passed, &mut total)
    }
}
