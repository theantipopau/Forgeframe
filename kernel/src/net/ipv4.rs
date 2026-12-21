//! Milestone 5B-2: IPv4 without fragmentation, with dynamic configuration.
//!
//! Only version 4, header lengths 20..60 bytes, total lengths that fit inside
//! the received frame, and fragment-free packets (MF clear, offset zero) are
//! accepted. Fragments are refused cleanly and counted. Header checksums are
//! verified. ICMP (protocol 1) and UDP (protocol 17) addressed to this host or
//! to a broadcast address are dispatched.

use core::sync::atomic::{AtomicU64, Ordering};

use crate::kprintln;

use super::{
    arp, checksum, configured, gateway_ip, icmp, local_ip, next_hop, note_bad_checksum,
    note_dropped, note_fragment_refused, note_malformed, read_be16, subnet_broadcast, udp,
    write_be16, MAX_FRAME_BYTES,
};

pub const PROTOCOL_ICMP: u8 = 1;
pub const PROTOCOL_UDP: u8 = 17;
const MIN_HEADER_BYTES: usize = 20;
const MAX_HEADER_BYTES: usize = 60;
const MAX_PAYLOAD_BYTES: usize = 1500;
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn is_broadcast(destination: [u8; 4]) -> bool {
    destination == [255, 255, 255, 255]
        || (configured() && destination == subnet_broadcast())
}

/// True when a unicast destination's next hop is already in the ARP cache.
/// Broadcast destinations need no neighbor resolution.
pub fn neighbor_ready(destination: [u8; 4]) -> bool {
    if is_broadcast(destination) {
        return true;
    }
    let hop = if configured() {
        next_hop(destination)
    } else {
        gateway_ip()
    };
    arp::resolved(hop)
}

/// Parse and handle one IPv4 frame (Ethernet header included).
pub fn handle(frame: &[u8]) {
    let total_frame = frame.len();
    let Some(ip) = total_frame.checked_sub(14) else {
        note_malformed("truncated-ipv4", total_frame);
        return;
    };
    if ip < MIN_HEADER_BYTES {
        note_malformed("truncated-ipv4-header", total_frame);
        return;
    }
    let packet = &frame[14..];
    let version = packet[0] >> 4;
    let ihl = ((packet[0] & 0x0f) as usize) * 4;
    if version != 4 || ihl < MIN_HEADER_BYTES || ihl > MAX_HEADER_BYTES || ihl > ip {
        note_malformed("bad-ipv4-header", total_frame);
        return;
    }
    let total_len = read_be16(packet, 2) as usize;
    if total_len < ihl || total_len > ip {
        note_malformed("bad-ipv4-length", total_frame);
        return;
    }
    let flags_and_fragment = read_be16(packet, 6);
    if flags_and_fragment & 0x3fff != 0 {
        // MF (0x2000) or a non-zero fragment offset (0x1fff). DF (0x4000) is fine.
        note_fragment_refused();
        super::note_dropped();
        kprintln!(
            "FORGEFRAME: m5b ipv4 refused reason=fragment flags-offset=0x{:04x} len={}",
            flags_and_fragment,
            total_len
        );
        return;
    }
    if checksum(&packet[..ihl]) != 0 {
        note_bad_checksum("bad-ipv4-checksum", total_len);
        return;
    }
    let mut source = [0u8; 4];
    source.copy_from_slice(&packet[12..16]);
    let mut destination = [0u8; 4];
    destination.copy_from_slice(&packet[16..20]);
    let protocol = packet[9];
    let payload = &packet[ihl..total_len];
    let dhcp_while_unconfigured = protocol == PROTOCOL_UDP
        && payload.len() >= 4
        && read_be16(payload, 2) == 68
        && !configured();
    if destination != local_ip() && !is_broadcast(destination) && !dhcp_while_unconfigured {
        note_dropped();
        return;
    }
    if protocol == PROTOCOL_ICMP {
        icmp::handle(source, payload);
    } else if protocol == PROTOCOL_UDP {
        udp::handle(source, &packet[..total_len], payload);
    } else {
        note_dropped();
    }
}

/// Build and transmit one IPv4 packet with an explicit source address. Returns
/// false when the next-hop MAC is not cached (an ARP request is sent) or the
/// frame would exceed the limit. Broadcast destinations bypass ARP.
pub fn send_from(
    source: [u8; 4],
    destination: [u8; 4],
    protocol: u8,
    payload: &[u8],
) -> bool {
    if payload.len() > MAX_PAYLOAD_BYTES {
        return false;
    }
    let total_len = MIN_HEADER_BYTES + payload.len();
    let frame_len = 14 + total_len;
    if frame_len > MAX_FRAME_BYTES {
        return false;
    }
    let destination_mac = if is_broadcast(destination) {
        [0xff; 6]
    } else {
        let hop = if configured() {
            next_hop(destination)
        } else {
            gateway_ip()
        };
        let Some(mac) = arp::lookup(hop) else {
            arp::send_request(hop);
            return false;
        };
        mac
    };
    let mut packet = [0u8; MAX_PAYLOAD_BYTES + MIN_HEADER_BYTES];
    packet[0] = 0x45;
    packet[1] = 0;
    write_be16(&mut packet, 2, total_len as u16);
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed) as u16;
    write_be16(&mut packet, 4, id);
    write_be16(&mut packet, 6, 0x4000);
    packet[8] = 64;
    packet[9] = protocol;
    write_be16(&mut packet, 10, 0);
    packet[12..16].copy_from_slice(&source);
    packet[16..20].copy_from_slice(&destination);
    let header_checksum = checksum(&packet[..MIN_HEADER_BYTES]);
    write_be16(&mut packet, 10, header_checksum);
    packet[MIN_HEADER_BYTES..total_len].copy_from_slice(payload);
    super::eth::send(destination_mac, super::eth::ETHERTYPE_IPV4, &packet[..total_len])
}

/// Build and transmit one IPv4 packet from the configured address.
pub fn send(destination: [u8; 4], protocol: u8, payload: &[u8]) -> bool {
    send_from(local_ip(), destination, protocol, payload)
}
