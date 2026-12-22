//! Milestone 5B-2: Ethernet, ARP, IPv4, ICMP, UDP, DHCP and DNS over virtio-net.
//!
//! Everything here is `no_std` and uses no external crates. The default
//! configuration is QEMU user-mode networking: address 10.0.2.15, netmask
//! 255.255.255.0, gateway 10.0.2.2 and DNS 10.0.2.3. DHCP starts when the
//! driver is ready; a documented timeout falls back to that static address.
//!
//! Every parser bounds-checks against the received length with checked
//! arithmetic. Frame processing runs from [`poll`], which is called from the
//! scheduler loop and from gate waits with interrupts disabled, never from the
//! interrupt handler. Log lines start with `FORGEFRAME:`.

// The stack is compiled into every kernel configuration. Gate and diagnostic
// helpers are used only by the network gate images, so unused items are
// allowed in hardware and other gate builds.
#![allow(dead_code)]

pub mod arp;
pub mod dhcp;
pub mod dns;
pub mod eth;
pub mod icmp;
pub mod ipv4;
pub mod udp;

use core::sync::atomic::{AtomicU64, Ordering};

use crate::arch::x86_64::cpu;
use crate::kprintln;
use crate::process::NetCounters;
use crate::virtio_net::{self, RxKind, RX_SLOT_BYTES, VIRTIO_NET_HDR_LEN};

/// Static fallback IPv4 address for QEMU user-mode networking.
pub const LOCAL_IP: [u8; 4] = [10, 0, 2, 15];
/// Static fallback netmask.
pub const NETMASK: [u8; 4] = [255, 255, 255, 0];
/// Static fallback default gateway.
pub const GATEWAY_IP: [u8; 4] = [10, 0, 2, 2];
/// Static fallback DNS server (QEMU user-mode networking).
pub const DNS_IP: [u8; 4] = [10, 0, 2, 3];
/// Maximum Ethernet frame carried by this stack (without FCS).
pub const MAX_FRAME_BYTES: usize = 1514;
/// Maximum frames processed by one [`poll`] call. Bounding the work keeps a
/// frame flood from starving the scheduler.
pub const MAX_FRAMES_PER_POLL: usize = 8;
/// Bounded number of per-frame drop log lines. A flood cannot flood COM1.
const MAX_DROP_LOGS: u64 = 64;

/// Network configuration states reported by sysinfo and net_info.
pub const STATE_UNCONFIGURED: u64 = 0;
pub const STATE_DISCOVERING: u64 = 1;
pub const STATE_REQUESTING: u64 = 2;
pub const STATE_BOUND: u64 = 3;
pub const STATE_RENEWING: u64 = 4;
pub const STATE_REBINDING: u64 = 5;
pub const STATE_FALLBACK: u64 = 6;

/// Network syscall error codes shared by ICMP echo, net_info and DNS.
pub const E_NET_NO_LINK: i64 = -20;
pub const E_NET_TIMEOUT: i64 = -21;
pub const E_NET_UNREACHABLE: i64 = -22;
pub const E_NET_UNCONFIGURED: i64 = -23;

static CFG_IP: AtomicU64 = AtomicU64::new(0);
static CFG_NETMASK: AtomicU64 = AtomicU64::new(0);
static CFG_GATEWAY: AtomicU64 = AtomicU64::new(0);
static CFG_DNS: AtomicU64 = AtomicU64::new(0);
static CFG_SERVER: AtomicU64 = AtomicU64::new(0);
static CFG_STATE: AtomicU64 = AtomicU64::new(STATE_UNCONFIGURED);
static CFG_DHCP: AtomicU64 = AtomicU64::new(0);
static CFG_LEASE_SECONDS: AtomicU64 = AtomicU64::new(0);
static CFG_LEASE_TICKS: AtomicU64 = AtomicU64::new(0);
static CFG_LEASE_REMAINING: AtomicU64 = AtomicU64::new(0);
static CFG_LEASE_START: AtomicU64 = AtomicU64::new(0);
static CFG_LEASE_EXPIRES: AtomicU64 = AtomicU64::new(0);
static CFG_T1_DEADLINE: AtomicU64 = AtomicU64::new(0);
static CFG_T2_DEADLINE: AtomicU64 = AtomicU64::new(0);
static CFG_LEASE_DEADLINE: AtomicU64 = AtomicU64::new(0);

// M5B-2 counters.
static DHCP_TX: AtomicU64 = AtomicU64::new(0);
static DHCP_RX: AtomicU64 = AtomicU64::new(0);
static DHCP_OFFERS: AtomicU64 = AtomicU64::new(0);
static DHCP_ACKS: AtomicU64 = AtomicU64::new(0);
static DHCP_NAKS: AtomicU64 = AtomicU64::new(0);
static DHCP_BAD_XID: AtomicU64 = AtomicU64::new(0);
static DHCP_BAD_MAC: AtomicU64 = AtomicU64::new(0);
static DHCP_BAD_OPTION: AtomicU64 = AtomicU64::new(0);
static DHCP_OVERSIZE: AtomicU64 = AtomicU64::new(0);
static DHCP_MISSING_END: AtomicU64 = AtomicU64::new(0);
static DHCP_BAD_TYPE: AtomicU64 = AtomicU64::new(0);
static DHCP_DROPS: AtomicU64 = AtomicU64::new(0);
static DHCP_TIMEOUTS: AtomicU64 = AtomicU64::new(0);
static DHCP_FALLBACKS: AtomicU64 = AtomicU64::new(0);
static DHCP_RENEWALS: AtomicU64 = AtomicU64::new(0);
static DHCP_REBINDS: AtomicU64 = AtomicU64::new(0);
static DHCP_EXPIRED: AtomicU64 = AtomicU64::new(0);
static UDP_TX: AtomicU64 = AtomicU64::new(0);
static UDP_RX: AtomicU64 = AtomicU64::new(0);
static UDP_BAD_CHECKSUM: AtomicU64 = AtomicU64::new(0);
static UDP_QUEUE_DROPS: AtomicU64 = AtomicU64::new(0);
static UDP_NO_PORT: AtomicU64 = AtomicU64::new(0);
static UDP_UNREACHABLE_SENT: AtomicU64 = AtomicU64::new(0);
static UDP_MALFORMED: AtomicU64 = AtomicU64::new(0);
static UDP_TX_DROPS: AtomicU64 = AtomicU64::new(0);
static DNS_QUERIES: AtomicU64 = AtomicU64::new(0);
static DNS_REPLIES: AtomicU64 = AtomicU64::new(0);
static DNS_RETRIES: AtomicU64 = AtomicU64::new(0);
static DNS_TIMEOUTS: AtomicU64 = AtomicU64::new(0);
static DNS_BAD_ID: AtomicU64 = AtomicU64::new(0);
static DNS_BAD_SOURCE: AtomicU64 = AtomicU64::new(0);
static DNS_DROP_FORMAT: AtomicU64 = AtomicU64::new(0);
static DNS_CACHE_HITS: AtomicU64 = AtomicU64::new(0);
static DNS_CACHE_MISSES: AtomicU64 = AtomicU64::new(0);
static DNS_CACHE_EXPIRED: AtomicU64 = AtomicU64::new(0);
static DNS_CACHE_EVICTIONS: AtomicU64 = AtomicU64::new(0);
static ICMP_ECHO_SENT: AtomicU64 = AtomicU64::new(0);
static ICMP_ECHO_REPLIES: AtomicU64 = AtomicU64::new(0);
static ICMP_UNREACHABLE_RX: AtomicU64 = AtomicU64::new(0);
static ICMP_UNREACHABLE_SENT: AtomicU64 = AtomicU64::new(0);

static RX_DROPPED: AtomicU64 = AtomicU64::new(0);
static BAD_CHECKSUM: AtomicU64 = AtomicU64::new(0);
static MALFORMED: AtomicU64 = AtomicU64::new(0);
static ARP_REQUESTS: AtomicU64 = AtomicU64::new(0);
static ARP_REPLIES: AtomicU64 = AtomicU64::new(0);
static ARP_CACHE_HITS: AtomicU64 = AtomicU64::new(0);
static ARP_CACHE_MISSES: AtomicU64 = AtomicU64::new(0);
static ARP_EXPIRED: AtomicU64 = AtomicU64::new(0);
static FRAGMENTS_REFUSED: AtomicU64 = AtomicU64::new(0);
static ECHO_REQUESTS: AtomicU64 = AtomicU64::new(0);
static ECHO_REPLIES: AtomicU64 = AtomicU64::new(0);
static ECHO_ANSWERED: AtomicU64 = AtomicU64::new(0);
static DROP_LOGS: AtomicU64 = AtomicU64::new(0);
static RNG_STATE: AtomicU64 = AtomicU64::new(0x9e37_79b9_7f4a_7c15);

pub fn pack_ip(ip: [u8; 4]) -> u64 {
    ((ip[0] as u64) << 24)
        | ((ip[1] as u64) << 16)
        | ((ip[2] as u64) << 8)
        | ip[3] as u64
}

fn unpack_ip(value: u64) -> [u8; 4] {
    [
        ((value >> 24) & 0xff) as u8,
        ((value >> 16) & 0xff) as u8,
        ((value >> 8) & 0xff) as u8,
        (value & 0xff) as u8,
    ]
}

pub fn local_ip() -> [u8; 4] {
    unpack_ip(CFG_IP.load(Ordering::Relaxed))
}
pub fn netmask() -> [u8; 4] {
    unpack_ip(CFG_NETMASK.load(Ordering::Relaxed))
}
pub fn gateway_ip() -> [u8; 4] {
    unpack_ip(CFG_GATEWAY.load(Ordering::Relaxed))
}
pub fn dns_ip() -> [u8; 4] {
    unpack_ip(CFG_DNS.load(Ordering::Relaxed))
}
pub fn dhcp_server() -> [u8; 4] {
    unpack_ip(CFG_SERVER.load(Ordering::Relaxed))
}
pub fn config_state() -> u64 {
    CFG_STATE.load(Ordering::Relaxed)
}
pub fn dhcp_enabled() -> bool {
    CFG_DHCP.load(Ordering::Relaxed) != 0
}
pub fn configured() -> bool {
    state_configured(config_state())
}
pub fn state_configured(state: u64) -> bool {
    state == STATE_BOUND
        || state == STATE_RENEWING
        || state == STATE_REBINDING
        || state == STATE_FALLBACK
}
pub fn link_up() -> bool {
    virtio_net::is_initialized()
}
pub fn lease_seconds() -> u64 {
    CFG_LEASE_SECONDS.load(Ordering::Relaxed)
}
pub fn lease_remaining_ticks() -> u64 {
    let deadline = CFG_LEASE_DEADLINE.load(Ordering::Relaxed);
    if deadline == 0 {
        return 0;
    }
    deadline.saturating_sub(crate::timer::ticks())
}
pub fn lease_start_epoch() -> u64 {
    CFG_LEASE_START.load(Ordering::Relaxed)
}
pub fn lease_expires_epoch() -> u64 {
    CFG_LEASE_EXPIRES.load(Ordering::Relaxed)
}
pub fn t1_deadline() -> u64 {
    CFG_T1_DEADLINE.load(Ordering::Relaxed)
}
pub fn t2_deadline() -> u64 {
    CFG_T2_DEADLINE.load(Ordering::Relaxed)
}
pub fn lease_deadline() -> u64 {
    CFG_LEASE_DEADLINE.load(Ordering::Relaxed)
}

/// Set the active IPv4 configuration. `state` must be one of the STATE_*
/// constants. Deadlines are absolute 100 Hz tick values (0 clears them).
pub fn configure(
    ip: [u8; 4],
    mask: [u8; 4],
    gateway: [u8; 4],
    dns: [u8; 4],
    server: [u8; 4],
    state: u64,
    dhcp: bool,
    lease_secs: u64,
    lease_ticks: u64,
    t1_deadline: u64,
    t2_deadline: u64,
    lease_deadline: u64,
    lease_start_epoch: u64,
    lease_expires_epoch: u64,
) {
    CFG_IP.store(pack_ip(ip), Ordering::Relaxed);
    CFG_NETMASK.store(pack_ip(mask), Ordering::Relaxed);
    CFG_GATEWAY.store(pack_ip(gateway), Ordering::Relaxed);
    CFG_DNS.store(pack_ip(dns), Ordering::Relaxed);
    CFG_SERVER.store(pack_ip(server), Ordering::Relaxed);
    CFG_DHCP.store(if dhcp { 1 } else { 0 }, Ordering::Relaxed);
    CFG_LEASE_SECONDS.store(lease_secs, Ordering::Relaxed);
    CFG_LEASE_TICKS.store(lease_ticks, Ordering::Relaxed);
    CFG_T1_DEADLINE.store(t1_deadline, Ordering::Relaxed);
    CFG_T2_DEADLINE.store(t2_deadline, Ordering::Relaxed);
    CFG_LEASE_DEADLINE.store(lease_deadline, Ordering::Relaxed);
    CFG_LEASE_START.store(lease_start_epoch, Ordering::Relaxed);
    CFG_LEASE_EXPIRES.store(lease_expires_epoch, Ordering::Relaxed);
    CFG_STATE.store(state, Ordering::Relaxed);
}

/// Transition state without changing the applied addresses (renewal/rebinding).
pub fn set_config_state(state: u64) {
    CFG_STATE.store(state, Ordering::Relaxed);
}

/// Clear the IPv4 configuration to the unconfigured state.
pub fn clear_config(state: u64) {
    configure(
        [0; 4], [0; 4], [0; 4], [0; 4], [0; 4], state, false, 0, 0, 0, 0, 0, 0, 0,
    );
    CFG_LEASE_REMAINING.store(0, Ordering::Relaxed);
}

/// Install the documented static fallback configuration.
pub fn configure_fallback() {
    configure(
        LOCAL_IP,
        NETMASK,
        GATEWAY_IP,
        DNS_IP,
        [0; 4],
        STATE_FALLBACK,
        false,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
    );
}

/// Seed the network PRNG from the TSC, tick counter and MAC. Called once when
/// the network device initialises, before any transaction ID is generated.
pub fn seed_rng() {
    let tsc = unsafe { core::arch::x86_64::_rdtsc() };
    let mac = virtio_net::mac();
    let mac_word = (mac[0] as u64)
        | ((mac[1] as u64) << 8)
        | ((mac[2] as u64) << 16)
        | ((mac[3] as u64) << 24)
        | ((mac[4] as u64) << 32)
        | ((mac[5] as u64) << 40);
    let seed = tsc
        ^ mac_word.rotate_left(17)
        ^ crate::timer::ticks().rotate_left(33)
        ^ 0xa5a5_5a5a_3c3c_c3c3;
    RNG_STATE.store(seed | 1, Ordering::Relaxed);
}

/// xorshift64* random source for DHCP transaction IDs, DNS IDs and ephemeral
/// ports. Single-core and only used with interrupts disabled.
pub fn random_u64() -> u64 {
    let mut state = RNG_STATE.load(Ordering::Relaxed);
    if state == 0 {
        state = 0x9e37_79b9_7f4a_7c15;
    }
    state ^= state >> 12;
    state ^= state << 25;
    state ^= state >> 27;
    RNG_STATE.store(state, Ordering::Relaxed);
    state.wrapping_mul(0x2545_f491_4f6c_dd1d)
}

pub fn random_u32() -> u32 {
    random_u64() as u32
}

pub fn note_arp_request() {
    ARP_REQUESTS.fetch_add(1, Ordering::Relaxed);
}
pub fn note_arp_reply() {
    ARP_REPLIES.fetch_add(1, Ordering::Relaxed);
}
pub fn note_arp_hit() {
    ARP_CACHE_HITS.fetch_add(1, Ordering::Relaxed);
}
pub fn note_arp_miss() {
    ARP_CACHE_MISSES.fetch_add(1, Ordering::Relaxed);
}
pub fn note_arp_expired() {
    ARP_EXPIRED.fetch_add(1, Ordering::Relaxed);
}
pub fn note_fragment_refused() {
    FRAGMENTS_REFUSED.fetch_add(1, Ordering::Relaxed);
}
pub fn note_echo_request() {
    ECHO_REQUESTS.fetch_add(1, Ordering::Relaxed);
}
pub fn note_echo_reply() {
    ECHO_REPLIES.fetch_add(1, Ordering::Relaxed);
}
pub fn note_echo_answered() {
    ECHO_ANSWERED.fetch_add(1, Ordering::Relaxed);
}
pub fn note_udp_tx() {
    UDP_TX.fetch_add(1, Ordering::Relaxed);
}
pub fn note_udp_rx() {
    UDP_RX.fetch_add(1, Ordering::Relaxed);
}
pub fn note_udp_bad_checksum() {
    UDP_BAD_CHECKSUM.fetch_add(1, Ordering::Relaxed);
}
pub fn note_udp_queue_drop() {
    UDP_QUEUE_DROPS.fetch_add(1, Ordering::Relaxed);
}
pub fn note_udp_no_port() {
    UDP_NO_PORT.fetch_add(1, Ordering::Relaxed);
}
pub fn note_udp_unreachable_sent() {
    UDP_UNREACHABLE_SENT.fetch_add(1, Ordering::Relaxed);
}
pub fn note_udp_malformed() {
    UDP_MALFORMED.fetch_add(1, Ordering::Relaxed);
}
pub fn note_udp_tx_drop() {
    UDP_TX_DROPS.fetch_add(1, Ordering::Relaxed);
}
pub fn note_icmp_unreachable_rx() {
    ICMP_UNREACHABLE_RX.fetch_add(1, Ordering::Relaxed);
}
pub fn note_icmp_unreachable_sent() {
    ICMP_UNREACHABLE_SENT.fetch_add(1, Ordering::Relaxed);
}
pub fn note_icmp_echo_sent() {
    ICMP_ECHO_SENT.fetch_add(1, Ordering::Relaxed);
}
pub fn note_icmp_echo_reply() {
    ICMP_ECHO_REPLIES.fetch_add(1, Ordering::Relaxed);
}

fn log_drop_bounded(reason: &str, len: usize) {
    let count = DROP_LOGS.fetch_add(1, Ordering::Relaxed);
    if count < MAX_DROP_LOGS {
        kprintln!("FORGEFRAME: m5b drop reason={} len={}", reason, len);
    }
}

/// Count and log one malformed frame drop.
pub fn note_malformed(reason: &str, len: usize) {
    MALFORMED.fetch_add(1, Ordering::Relaxed);
    RX_DROPPED.fetch_add(1, Ordering::Relaxed);
    log_drop_bounded(reason, len);
}

/// Count and log one bad-checksum frame drop.
pub fn note_bad_checksum(reason: &str, len: usize) {
    BAD_CHECKSUM.fetch_add(1, Ordering::Relaxed);
    RX_DROPPED.fetch_add(1, Ordering::Relaxed);
    log_drop_bounded(reason, len);
}

/// Count one dropped frame without a log line (unsupported protocol, frame for
/// another host, or a flood frame).
pub fn note_dropped() {
    RX_DROPPED.fetch_add(1, Ordering::Relaxed);
}

/// One's-complement Internet checksum. The result is 0 when a valid checksum
/// field is included in `data`.
pub fn checksum(data: &[u8]) -> u16 {
    let mut sum = 0u32;
    let mut index = 0usize;
    while index + 1 < data.len() {
        sum += u16::from_be_bytes([data[index], data[index + 1]]) as u32;
        index += 2;
    }
    if index < data.len() {
        sum += (data[index] as u32) << 8;
    }
    fold_checksum(sum)
}

fn fold_checksum(mut sum: u32) -> u16 {
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

/// UDP checksum over the IPv4 pseudo-header and the UDP datagram. The UDP
/// checksum field in `udp` must be zero before calling.
pub fn udp_checksum(source: [u8; 4], destination: [u8; 4], udp: &[u8]) -> u16 {
    let mut sum = 0u32;
    let mut add = |bytes: &[u8]| {
        let mut index = 0usize;
        while index + 1 < bytes.len() {
            sum += u16::from_be_bytes([bytes[index], bytes[index + 1]]) as u32;
            index += 2;
        }
        if index < bytes.len() {
            sum += (bytes[index] as u32) << 8;
        }
    };
    add(&source);
    add(&destination);
    add(&[0u8, 17, ((udp.len() >> 8) & 0xff) as u8, (udp.len() & 0xff) as u8]);
    add(udp);
    fold_checksum(sum)
}

/// Validate a UDP checksum field that includes the pseudo-header. A zero
/// checksum field is permitted on IPv4 (RFC 768) and treated as absent.
pub fn udp_checksum_valid(
    source: [u8; 4],
    destination: [u8; 4],
    udp: &[u8],
    stored: u16,
) -> bool {
    if stored == 0 {
        return true;
    }
    udp_checksum(source, destination, udp) == stored
}

pub fn read_be16(data: &[u8], offset: usize) -> u16 {
    u16::from_be_bytes([data[offset], data[offset + 1]])
}

pub fn write_be16(data: &mut [u8], offset: usize, value: u16) {
    let bytes = value.to_be_bytes();
    data[offset] = bytes[0];
    data[offset + 1] = bytes[1];
}

pub fn ip_in_subnet(ip: [u8; 4]) -> bool {
    let local = local_ip();
    let mask = netmask();
    ip[0] == (local[0] & mask[0])
        && ip[1] == (local[1] & mask[1])
        && ip[2] == (local[2] & mask[2])
        && ip[3] == (local[3] & mask[3])
}

pub fn subnet_broadcast() -> [u8; 4] {
    let local = local_ip();
    let mask = netmask();
    [
        local[0] | !mask[0],
        local[1] | !mask[1],
        local[2] | !mask[2],
        local[3] | !mask[3],
    ]
}

pub fn next_hop(ip: [u8; 4]) -> [u8; 4] {
    if ip == [255, 255, 255, 255] || ip == subnet_broadcast() {
        return [255, 255, 255, 255];
    }
    if ip_in_subnet(ip) {
        ip
    } else {
        gateway_ip()
    }
}

/// Transmit one Ethernet frame through the driver. The driver counts accepted
/// frames; a full TX ring is reported to the caller and the packet is dropped.
pub fn transmit_frame(frame: &[u8]) -> bool {
    virtio_net::transmit(frame).is_ok()
}

/// Snapshot every M5B network counter for `SYS_SYSINFO` and gate summaries.
pub fn counters() -> NetCounters {
    NetCounters {
        rx_frames: virtio_net::rx_frames(),
        tx_frames: virtio_net::tx_frames(),
        rx_dropped: RX_DROPPED.load(Ordering::Relaxed)
            + virtio_net::rx_queue_drops(),
        bad_checksum: BAD_CHECKSUM.load(Ordering::Relaxed),
        malformed: MALFORMED.load(Ordering::Relaxed),
        arp_requests: ARP_REQUESTS.load(Ordering::Relaxed),
        arp_replies: ARP_REPLIES.load(Ordering::Relaxed),
        arp_cache_hits: ARP_CACHE_HITS.load(Ordering::Relaxed),
        arp_cache_misses: ARP_CACHE_MISSES.load(Ordering::Relaxed),
        arp_expired: ARP_EXPIRED.load(Ordering::Relaxed),
        fragments_refused: FRAGMENTS_REFUSED.load(Ordering::Relaxed),
    }
}

/// Full M5B-2 counter snapshot used by `SYS_NET_INFO` and gate summaries.
pub fn extended_counters() -> crate::process::NetInfo {
    crate::process::NetInfo {
        link: if link_up() { 1 } else { 0 },
        state: config_state(),
        mac: {
            let mac = virtio_net::mac();
            (mac[0] as u64)
                | ((mac[1] as u64) << 8)
                | ((mac[2] as u64) << 16)
                | ((mac[3] as u64) << 24)
                | ((mac[4] as u64) << 32)
                | ((mac[5] as u64) << 40)
        },
        ipv4: CFG_IP.load(Ordering::Relaxed),
        netmask: CFG_NETMASK.load(Ordering::Relaxed),
        gateway: CFG_GATEWAY.load(Ordering::Relaxed),
        dns: CFG_DNS.load(Ordering::Relaxed),
        dhcp_server: CFG_SERVER.load(Ordering::Relaxed),
        dhcp_enabled: CFG_DHCP.load(Ordering::Relaxed),
        lease_seconds: CFG_LEASE_SECONDS.load(Ordering::Relaxed),
        lease_remaining_ticks: lease_remaining_ticks(),
        lease_t1_ticks: CFG_T1_DEADLINE
            .load(Ordering::Relaxed)
            .saturating_sub(CFG_LEASE_START_TICK.load(Ordering::Relaxed)),
        lease_t2_ticks: CFG_T2_DEADLINE
            .load(Ordering::Relaxed)
            .saturating_sub(CFG_LEASE_START_TICK.load(Ordering::Relaxed)),
        lease_start_epoch: CFG_LEASE_START.load(Ordering::Relaxed),
        lease_expires_epoch: CFG_LEASE_EXPIRES.load(Ordering::Relaxed),
        rx_frames: virtio_net::rx_frames(),
        tx_frames: virtio_net::tx_frames(),
        rx_dropped: RX_DROPPED.load(Ordering::Relaxed) + virtio_net::rx_queue_drops(),
        bad_checksum: BAD_CHECKSUM.load(Ordering::Relaxed),
        malformed: MALFORMED.load(Ordering::Relaxed),
        arp_requests: ARP_REQUESTS.load(Ordering::Relaxed),
        arp_replies: ARP_REPLIES.load(Ordering::Relaxed),
        arp_cache_hits: ARP_CACHE_HITS.load(Ordering::Relaxed),
        arp_cache_misses: ARP_CACHE_MISSES.load(Ordering::Relaxed),
        arp_expired: ARP_EXPIRED.load(Ordering::Relaxed),
        fragments_refused: FRAGMENTS_REFUSED.load(Ordering::Relaxed),
        dhcp_tx: DHCP_TX.load(Ordering::Relaxed),
        dhcp_rx: DHCP_RX.load(Ordering::Relaxed),
        dhcp_offers: DHCP_OFFERS.load(Ordering::Relaxed),
        dhcp_acks: DHCP_ACKS.load(Ordering::Relaxed),
        dhcp_naks: DHCP_NAKS.load(Ordering::Relaxed),
        dhcp_bad_xid: DHCP_BAD_XID.load(Ordering::Relaxed),
        dhcp_bad_mac: DHCP_BAD_MAC.load(Ordering::Relaxed),
        dhcp_bad_option: DHCP_BAD_OPTION.load(Ordering::Relaxed),
        dhcp_oversize: DHCP_OVERSIZE.load(Ordering::Relaxed),
        dhcp_missing_end: DHCP_MISSING_END.load(Ordering::Relaxed),
        dhcp_bad_type: DHCP_BAD_TYPE.load(Ordering::Relaxed),
        dhcp_drops: DHCP_DROPS.load(Ordering::Relaxed),
        dhcp_timeouts: DHCP_TIMEOUTS.load(Ordering::Relaxed),
        dhcp_fallbacks: DHCP_FALLBACKS.load(Ordering::Relaxed),
        dhcp_renewals: DHCP_RENEWALS.load(Ordering::Relaxed),
        dhcp_rebinds: DHCP_REBINDS.load(Ordering::Relaxed),
        dhcp_expired: DHCP_EXPIRED.load(Ordering::Relaxed),
        udp_tx: UDP_TX.load(Ordering::Relaxed),
        udp_rx: UDP_RX.load(Ordering::Relaxed),
        udp_bad_checksum: UDP_BAD_CHECKSUM.load(Ordering::Relaxed),
        udp_queue_drops: UDP_QUEUE_DROPS.load(Ordering::Relaxed),
        udp_no_port: UDP_NO_PORT.load(Ordering::Relaxed),
        udp_unreachable_sent: UDP_UNREACHABLE_SENT.load(Ordering::Relaxed),
        udp_malformed: UDP_MALFORMED.load(Ordering::Relaxed),
        udp_tx_drops: UDP_TX_DROPS.load(Ordering::Relaxed),
        dns_queries: DNS_QUERIES.load(Ordering::Relaxed),
        dns_replies: DNS_REPLIES.load(Ordering::Relaxed),
        dns_retries: DNS_RETRIES.load(Ordering::Relaxed),
        dns_timeouts: DNS_TIMEOUTS.load(Ordering::Relaxed),
        dns_bad_id: DNS_BAD_ID.load(Ordering::Relaxed),
        dns_bad_source: DNS_BAD_SOURCE.load(Ordering::Relaxed),
        dns_drops_format: DNS_DROP_FORMAT.load(Ordering::Relaxed),
        dns_cache_hits: DNS_CACHE_HITS.load(Ordering::Relaxed),
        dns_cache_misses: DNS_CACHE_MISSES.load(Ordering::Relaxed),
        dns_cache_expired: DNS_CACHE_EXPIRED.load(Ordering::Relaxed),
        dns_cache_evictions: DNS_CACHE_EVICTIONS.load(Ordering::Relaxed),
        dns_cache_entries: dns::cache_len() as u64,
        icmp_echo_sent: ICMP_ECHO_SENT.load(Ordering::Relaxed),
        icmp_echo_replies: ICMP_ECHO_REPLIES.load(Ordering::Relaxed),
        icmp_unreachable_rx: ICMP_UNREACHABLE_RX.load(Ordering::Relaxed),
        icmp_unreachable_sent: ICMP_UNREACHABLE_SENT.load(Ordering::Relaxed),
    }
}

// Atomic counter accessors used by the DHCP module and gate summaries.
pub fn bump_dhcp_tx() { DHCP_TX.fetch_add(1, Ordering::Relaxed); }
pub fn bump_dhcp_rx() { DHCP_RX.fetch_add(1, Ordering::Relaxed); }
pub fn bump_dhcp_offer() { DHCP_OFFERS.fetch_add(1, Ordering::Relaxed); }
pub fn bump_dhcp_ack() { DHCP_ACKS.fetch_add(1, Ordering::Relaxed); }
pub fn bump_dhcp_nak() { DHCP_NAKS.fetch_add(1, Ordering::Relaxed); }
pub fn bump_dhcp_bad_xid() { DHCP_BAD_XID.fetch_add(1, Ordering::Relaxed); }
pub fn bump_dhcp_bad_mac() { DHCP_BAD_MAC.fetch_add(1, Ordering::Relaxed); }
pub fn bump_dhcp_bad_option() { DHCP_BAD_OPTION.fetch_add(1, Ordering::Relaxed); }
pub fn bump_dhcp_oversize() { DHCP_OVERSIZE.fetch_add(1, Ordering::Relaxed); }
pub fn bump_dhcp_missing_end() { DHCP_MISSING_END.fetch_add(1, Ordering::Relaxed); }
pub fn bump_dhcp_bad_type() { DHCP_BAD_TYPE.fetch_add(1, Ordering::Relaxed); }
pub fn bump_dhcp_drop() { DHCP_DROPS.fetch_add(1, Ordering::Relaxed); }
pub fn bump_dhcp_timeout() { DHCP_TIMEOUTS.fetch_add(1, Ordering::Relaxed); }
pub fn bump_dhcp_fallback() { DHCP_FALLBACKS.fetch_add(1, Ordering::Relaxed); }
pub fn bump_dhcp_renewal() { DHCP_RENEWALS.fetch_add(1, Ordering::Relaxed); }
pub fn bump_dhcp_rebind() { DHCP_REBINDS.fetch_add(1, Ordering::Relaxed); }
pub fn bump_dhcp_expired() { DHCP_EXPIRED.fetch_add(1, Ordering::Relaxed); }
pub fn bump_dns_query() { DNS_QUERIES.fetch_add(1, Ordering::Relaxed); }
pub fn bump_dns_reply() { DNS_REPLIES.fetch_add(1, Ordering::Relaxed); }
pub fn bump_dns_retry() { DNS_RETRIES.fetch_add(1, Ordering::Relaxed); }
pub fn bump_dns_timeout() { DNS_TIMEOUTS.fetch_add(1, Ordering::Relaxed); }
pub fn bump_dns_bad_id() { DNS_BAD_ID.fetch_add(1, Ordering::Relaxed); }
pub fn bump_dns_bad_source() { DNS_BAD_SOURCE.fetch_add(1, Ordering::Relaxed); }
pub fn bump_dns_drop_format() { DNS_DROP_FORMAT.fetch_add(1, Ordering::Relaxed); }
pub fn bump_dns_cache_hit() { DNS_CACHE_HITS.fetch_add(1, Ordering::Relaxed); }
pub fn bump_dns_cache_miss() { DNS_CACHE_MISSES.fetch_add(1, Ordering::Relaxed); }
pub fn bump_dns_cache_expired() { DNS_CACHE_EXPIRED.fetch_add(1, Ordering::Relaxed); }
pub fn bump_dns_cache_eviction() { DNS_CACHE_EVICTIONS.fetch_add(1, Ordering::Relaxed); }

#[allow(dead_code)]
pub fn echo_requests() -> u64 {
    ECHO_REQUESTS.load(Ordering::Relaxed)
}
#[allow(dead_code)]
pub fn echo_replies() -> u64 {
    ECHO_REPLIES.load(Ordering::Relaxed)
}
#[allow(dead_code)]
pub fn echo_answered() -> u64 {
    ECHO_ANSWERED.load(Ordering::Relaxed)
}

/// Scheduler-visible frame processing. Call with interrupts enabled or
/// disabled; the function disables them around the bounded batch so the IRQ
/// cannot modify the RX queue while it is drained.
pub fn poll() -> usize {
    let flags = cpu::read_rflags();
    cpu::disable_interrupts();
    virtio_net::service();
    let mut processed = 0usize;
    let mut buffer = [0u8; RX_SLOT_BYTES];
    while processed < MAX_FRAMES_PER_POLL {
        let Some(record) = virtio_net::pop_rx(&mut buffer) else {
            break;
        };
        processed += 1;
        match record.kind {
            RxKind::Frame => {
                if record.len < VIRTIO_NET_HDR_LEN || record.len > RX_SLOT_BYTES {
                    note_malformed("bad-virtio-frame-length", record.len);
                } else {
                    eth::handle(&buffer[VIRTIO_NET_HDR_LEN..record.len]);
                }
            }
            RxKind::Oversize => note_malformed("oversize-frame", record.len),
            RxKind::TooShort => note_malformed("short-virtio-header", record.len),
        }
    }
    let now = crate::timer::ticks();
    dhcp::tick(now);
    dns::tick(now);
    cpu::restore_interrupts(flags);
    processed
}

/// Earliest network deadline (DHCP retry/lease or DNS cache expiry) for the
/// scheduler's one-shot idle timer. Returns None when nothing is armed.
pub fn next_deadline() -> Option<u64> {
    match (dhcp::next_deadline(), dns::next_deadline()) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

/// True when the driver is initialised and has a non-polled interrupt path.
#[allow(dead_code)]
pub fn available() -> bool {
    virtio_net::is_initialized()
}

/// Block the caller (IF=0) in tickless idle until `deadline` or any interrupt.
/// Polls the network after every wake. Callers bound their own deadlines.
pub fn wait_until(deadline: u64) {
    loop {
        poll();
        let now = crate::timer::ticks();
        if now >= deadline {
            break;
        }
        let wake = match next_deadline() {
            Some(net_deadline) => deadline.min(net_deadline),
            None => deadline,
        };
        if crate::timer::arm_idle_until(Some(wake)) == crate::timer::IdleArm::Expired {
            continue;
        }
        // SAFETY: called with IF=0 in kernel/syscall context; sti;hlt;cli is
        // atomic against missed wakeups because the deadline was just checked.
        unsafe { cpu::wait_for_interrupt() };
    }
    poll();
}

// T1/T2 tick base for net_info. Kept separate from lease start epoch seconds.
static CFG_LEASE_START_TICK: AtomicU64 = AtomicU64::new(0);

pub fn set_lease_start_tick(tick: u64) {
    CFG_LEASE_START_TICK.store(tick, Ordering::Relaxed);
}

pub fn lease_start_tick() -> u64 {
    CFG_LEASE_START_TICK.load(Ordering::Relaxed)
}
