//! Milestone 5B-2: UDP with checksum validation, closed-port ICMP unreachable
//! and bounded per-port receive queues.
//!
//! There is no user sockets API. Kernel clients (DHCP, DNS, the gate driver)
//! bind a port, send datagrams, and receive from that port's fixed 8-entry
//! queue. A datagram that arrives for a bound port whose queue is full is
//! dropped and counted; a datagram for an unbound port sends ICMP destination
//! unreachable (port unreachable).

use core::sync::atomic::{AtomicU64, Ordering};

use crate::kprintln;

use super::{
    ipv4, note_bad_checksum, note_malformed, note_udp_bad_checksum,
    note_udp_malformed, note_udp_no_port, note_udp_queue_drop, note_udp_rx, note_udp_tx,
    note_udp_tx_drop, note_udp_unreachable_sent, read_be16, udp_checksum, write_be16,
};

pub const MAX_PORTS: usize = 8;
pub const QUEUE_CAP: usize = 8;
/// Largest UDP payload stored in a per-port queue. Larger valid datagrams are
/// dropped and counted as queue drops rather than truncated.
pub const MAX_DATAGRAM_BYTES: usize = 1024;
const UDP_HEADER_BYTES: usize = 8;
const MAX_LOG_LINES: u64 = 32;

#[derive(Clone, Copy)]
struct Datagram {
    len: u16,
    src_ip: [u8; 4],
    src_port: u16,
    data: [u8; MAX_DATAGRAM_BYTES],
}

impl Datagram {
    const EMPTY: Self = Self {
        len: 0,
        src_ip: [0; 4],
        src_port: 0,
        data: [0; MAX_DATAGRAM_BYTES],
    };
}

#[derive(Clone, Copy)]
struct PortQueue {
    bound: bool,
    port: u16,
    drops: u64,
    head: u64,
    tail: u64,
    items: [Datagram; QUEUE_CAP],
}

impl PortQueue {
    const EMPTY: Self = Self {
        bound: false,
        port: 0,
        drops: 0,
        head: 0,
        tail: 0,
        items: [Datagram::EMPTY; QUEUE_CAP],
    };
}

static mut QUEUES: [PortQueue; MAX_PORTS] = [PortQueue::EMPTY; MAX_PORTS];
static LOG_LINES: AtomicU64 = AtomicU64::new(0);

fn queues() -> &'static mut [PortQueue; MAX_PORTS] {
    // SAFETY: single core; every access runs with IF=0 in poll/syscall/gate
    // context and there are no other references.
    unsafe { &mut *core::ptr::addr_of_mut!(QUEUES) }
}

fn log_event(reason: &str, value: u64) {
    let line = LOG_LINES.fetch_add(1, Ordering::Relaxed);
    if line < MAX_LOG_LINES {
        kprintln!("FORGEFRAME: m5b udp {}={}", reason, value);
    }
}

/// Result returned by [`take`].
pub struct Received {
    pub src_ip: [u8; 4],
    pub src_port: u16,
    pub len: usize,
}

/// Bind a local UDP port. Fails for port 0, a full port table, or a duplicate.
pub fn bind(port: u16) -> bool {
    if port == 0 {
        return false;
    }
    let table = queues();
    for queue in table.iter() {
        if queue.bound && queue.port == port {
            return false;
        }
    }
    for queue in table.iter_mut() {
        if !queue.bound {
            *queue = PortQueue::EMPTY;
            queue.bound = true;
            queue.port = port;
            return true;
        }
    }
    false
}

pub fn unbind(port: u16) -> bool {
    for queue in queues().iter_mut() {
        if queue.bound && queue.port == port {
            *queue = PortQueue::EMPTY;
            return true;
        }
    }
    false
}

pub fn is_bound(port: u16) -> bool {
    queues().iter().any(|queue| queue.bound && queue.port == port)
}

/// Number of queued datagrams for `port`.
pub fn queued(port: u16) -> usize {
    for queue in queues().iter() {
        if queue.bound && queue.port == port {
            return (queue.tail.wrapping_sub(queue.head) as usize).min(QUEUE_CAP);
        }
    }
    0
}

/// Total datagrams dropped for `port` because its queue was full or the
/// datagram exceeded the queue payload bound.
pub fn port_drops(port: u16) -> u64 {
    for queue in queues().iter() {
        if queue.bound && queue.port == port {
            return queue.drops;
        }
    }
    0
}

/// Pop the oldest datagram for `port` into `buffer`. Returns its source and
/// copied length, or None when no datagram is queued.
pub fn take(port: u16, buffer: &mut [u8]) -> Option<Received> {
    let table = queues();
    for queue in table.iter_mut() {
        if queue.bound && queue.port == port {
            if queue.head == queue.tail {
                return None;
            }
            let slot = (queue.head as usize) % QUEUE_CAP;
            let item = queue.items[slot];
            queue.items[slot] = Datagram::EMPTY;
            queue.head = queue.head.wrapping_add(1);
            let len = (item.len as usize).min(buffer.len());
            buffer[..len].copy_from_slice(&item.data[..len]);
            return Some(Received {
                src_ip: item.src_ip,
                src_port: item.src_port,
                len,
            });
        }
    }
    None
}

/// Send one UDP datagram from `source_ip:src_port` to `destination:dst_port`
/// with a computed checksum. Returns false when the frame could not be queued
/// (for example, the next-hop MAC is not cached yet and an ARP request was
/// sent instead).
pub fn send_from(
    source_ip: [u8; 4],
    src_port: u16,
    destination: [u8; 4],
    dst_port: u16,
    payload: &[u8],
) -> bool {
    if payload.len() > MAX_DATAGRAM_BYTES || src_port == 0 || dst_port == 0 {
        super::note_udp_tx_drop();
        return false;
    }
    let udp_len = UDP_HEADER_BYTES + payload.len();
    let mut packet = [0u8; UDP_HEADER_BYTES + MAX_DATAGRAM_BYTES];
    write_be16(&mut packet, 0, src_port);
    write_be16(&mut packet, 2, dst_port);
    write_be16(&mut packet, 4, udp_len as u16);
    write_be16(&mut packet, 6, 0);
    packet[UDP_HEADER_BYTES..udp_len].copy_from_slice(payload);
    let mut sum = udp_checksum(source_ip, destination, &packet[..udp_len]);
    if sum == 0 {
        sum = 0xffff;
    }
    write_be16(&mut packet, 6, sum);
    if ipv4::send_from(source_ip, destination, ipv4::PROTOCOL_UDP, &packet[..udp_len]) {
        note_udp_tx();
        true
    } else {
        note_udp_tx_drop();
        false
    }
}

pub fn send(
    src_port: u16,
    destination: [u8; 4],
    dst_port: u16,
    payload: &[u8],
) -> bool {
    send_from(super::local_ip(), src_port, destination, dst_port, payload)
}

fn enqueue(
    source_ip: [u8; 4],
    source_port: u16,
    destination_port: u16,
    data: &[u8],
) -> Result<(), &'static str> {
    if data.len() > MAX_DATAGRAM_BYTES {
        // Valid UDP but too large for the bounded queue: count as a drop.
        note_udp_queue_drop();
        log_event("queue-drop-too-large", data.len() as u64);
        return Err("queue-drop");
    }
    let table = queues();
    for queue in table.iter_mut() {
        if queue.bound && queue.port == destination_port {
            if queue.tail.wrapping_sub(queue.head) >= QUEUE_CAP as u64 {
                queue.drops = queue.drops.saturating_add(1);
                note_udp_queue_drop();
                log_event("queue-drop-port", destination_port as u64);
                return Err("queue-full");
            }
            let slot = (queue.tail as usize) % QUEUE_CAP;
            let item = &mut queue.items[slot];
            item.len = data.len() as u16;
            item.src_ip = source_ip;
            item.src_port = source_port;
            item.data[..data.len()].copy_from_slice(data);
            queue.tail = queue.tail.wrapping_add(1);
            return Ok(());
        }
    }
    Err("no-port")
}

/// Parse and dispatch one UDP datagram. `ip_packet` is the complete IPv4 packet
/// (header and payload) and `payload` is its UDP slice.
pub fn handle(source_ip: [u8; 4], ip_packet: &[u8], payload: &[u8]) {
    let length = payload.len();
    if length < UDP_HEADER_BYTES {
        note_malformed("truncated-udp", length);
        note_udp_malformed();
        return;
    }
    let source_port = read_be16(payload, 0);
    let destination_port = read_be16(payload, 2);
    let udp_len = read_be16(payload, 4) as usize;
    if udp_len < UDP_HEADER_BYTES || udp_len > length {
        note_malformed("bad-udp-length", length);
        note_udp_malformed();
        return;
    }
    if ip_packet.len() < 20 {
        note_malformed("bad-udp-ip-header", ip_packet.len());
        note_udp_malformed();
        return;
    }
    let mut destination_ip = [0u8; 4];
    destination_ip.copy_from_slice(&ip_packet[16..20]);
    let datagram = &payload[..udp_len];
    let stored = read_be16(datagram, 6);
    if stored != 0 && udp_checksum(source_ip, destination_ip, datagram) != 0 {
        note_bad_checksum("bad-udp-checksum", udp_len);
        note_udp_bad_checksum();
        return;
    }
    note_udp_rx();
    let data = &datagram[UDP_HEADER_BYTES..udp_len];
    match enqueue(source_ip, source_port, destination_port, data) {
        Ok(()) => {}
        Err("no-port") => {
            note_udp_no_port();
            log_event("no-port", destination_port as u64);
            let ihl = ((ip_packet[0] & 0x0f) as usize) * 4;
            let quote_len = (ihl + UDP_HEADER_BYTES).min(ip_packet.len());
            if crate::net::icmp::send_port_unreachable(source_ip, &ip_packet[..quote_len]) {
                note_udp_unreachable_sent();
            }
        }
        Err(_) => {
            // Queue full or datagram too large; already counted per port and
            // in the global UDP drop counter.
        }
    }
}

#[allow(dead_code)]
pub fn reset() {
    *queues() = [PortQueue::EMPTY; MAX_PORTS];
}

#[allow(dead_code)]
pub fn log_count() -> u64 {
    LOG_LINES.load(Ordering::Relaxed)
}
