//! Milestone 5B: Ethernet frame parsing.
//!
//! A frame is accepted only when it is at least 14 bytes, addressed to this
//! station or broadcast, and carries ARP (0x0806) or IPv4 (0x0800). Every
//! length is checked against the received slice before any field is read.

use crate::virtio_net;

use super::{arp, ipv4, note_dropped, note_malformed, read_be16};

pub const ETHERTYPE_IPV4: u16 = 0x0800;
pub const ETHERTYPE_ARP: u16 = 0x0806;

fn is_for_us(destination: &[u8], mac: [u8; 6]) -> bool {
    let broadcast = destination.iter().all(|&byte| byte == 0xff);
    broadcast || destination == mac
}

pub fn handle(frame: &[u8]) {
    let length = frame.len();
    if length < 14 {
        note_malformed("truncated-ethernet", length);
        return;
    }
    if length > super::MAX_FRAME_BYTES {
        note_malformed("oversize-frame", length);
        return;
    }
    let mac = virtio_net::mac();
    if !is_for_us(&frame[0..6], mac) {
        note_dropped();
        return;
    }
    let ethertype = read_be16(frame, 12);
    match ethertype {
        ETHERTYPE_ARP => arp::handle(frame),
        ETHERTYPE_IPV4 => ipv4::handle(frame),
        _ => note_dropped(),
    }
}

/// Build one Ethernet frame around `payload` and hand it to the driver.
pub fn send(destination: [u8; 6], ethertype: u16, payload: &[u8]) -> bool {
    let total = 14usize.checked_add(payload.len());
    let Some(total) = total else {
        return false;
    };
    if total > super::MAX_FRAME_BYTES {
        return false;
    }
    let mut frame = [0u8; super::MAX_FRAME_BYTES];
    let source = virtio_net::mac();
    frame[0..6].copy_from_slice(&destination);
    frame[6..12].copy_from_slice(&source);
    super::write_be16(&mut frame, 12, ethertype);
    frame[14..14 + payload.len()].copy_from_slice(payload);
    // Pad to the 60-byte Ethernet minimum without counting the padding in the
    // upper-layer length field.
    let send_len = total.max(60);
    super::transmit_frame(&frame[..send_len])
}
