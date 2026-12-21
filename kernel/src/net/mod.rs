//! Milestone 5B: Ethernet, ARP, IPv4 and ICMP echo over virtio-net.
//!
//! Everything here is `no_std` and uses no external crates. The static network
//! configuration is QEMU user-mode networking: address 10.0.2.15, netmask
//! 255.255.255.0 and gateway 10.0.2.2. DHCP, UDP, TCP, sockets, DNS and IPv6 are
//! out of scope for this slice.
//!
//! Every parser bounds-checks against the received length with checked
//! arithmetic. Frame processing runs from [`poll`], which is called from the
//! scheduler loop and from gate waits with interrupts disabled, never from the
//! interrupt handler. Log lines start with `FORGEFRAME:`.

pub mod arp;
pub mod eth;
pub mod icmp;
pub mod ipv4;

use core::sync::atomic::{AtomicU64, Ordering};

use crate::arch::x86_64::cpu;
use crate::kprintln;
use crate::process::NetCounters;
use crate::virtio_net::{self, RxKind, RX_SLOT_BYTES, VIRTIO_NET_HDR_LEN};

/// Static IPv4 address for QEMU user-mode networking.
pub const LOCAL_IP: [u8; 4] = [10, 0, 2, 15];
/// Static netmask.
pub const NETMASK: [u8; 4] = [255, 255, 255, 0];
/// Static default gateway.
pub const GATEWAY_IP: [u8; 4] = [10, 0, 2, 2];
/// Maximum Ethernet frame carried by this stack (without FCS).
pub const MAX_FRAME_BYTES: usize = 1514;
/// Maximum frames processed by one [`poll`] call. Bounding the work keeps a
/// frame flood from starving the scheduler.
pub const MAX_FRAMES_PER_POLL: usize = 8;
/// Bounded number of per-frame drop log lines. A flood cannot flood COM1.
const MAX_DROP_LOGS: u64 = 64;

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
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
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
    ip[0] == (LOCAL_IP[0] & NETMASK[0])
        && ip[1] == (LOCAL_IP[1] & NETMASK[1])
        && ip[2] == (LOCAL_IP[2] & NETMASK[2])
        && ip[3] == (LOCAL_IP[3] & NETMASK[3])
}

pub fn next_hop(ip: [u8; 4]) -> [u8; 4] {
    if ip_in_subnet(ip) {
        ip
    } else {
        GATEWAY_IP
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
    cpu::restore_interrupts(flags);
    processed
}

/// True when the driver is initialised and has a non-polled interrupt path.
#[allow(dead_code)]
pub fn available() -> bool {
    virtio_net::is_initialized()
}
