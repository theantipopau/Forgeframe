//! Milestone 5B: ICMP echo request, echo reply and echo responder.
//!
//! The ICMP checksum is verified over the full message length from the IPv4
//! total length. Echo requests for this host are answered when the sender's MAC
//! is in the ARP cache; echo replies to a pending gate probe are recorded and
//! logged with their identifier, sequence and byte count.

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::kprintln;

use super::{
    checksum, ipv4, note_bad_checksum, note_dropped, note_echo_answered, note_echo_reply,
    note_echo_request, note_malformed, read_be16, write_be16,
};

const TYPE_ECHO_REPLY: u8 = 0;
const TYPE_ECHO_REQUEST: u8 = 8;
const MIN_ICMP_BYTES: usize = 8;
const MAX_ICMP_BYTES: usize = 1472;

static ECHO_REQUESTS: AtomicU64 = AtomicU64::new(0);
static ECHO_REPLIES: AtomicU64 = AtomicU64::new(0);
static LAST_REQUEST_SEQ: AtomicU64 = AtomicU64::new(u64::MAX);
static PENDING_ID: AtomicU64 = AtomicU64::new(u64::MAX);
static PENDING_SEQ: AtomicU64 = AtomicU64::new(u64::MAX);
static PENDING_GOT: AtomicBool = AtomicBool::new(false);
static PENDING_BYTES: AtomicU64 = AtomicU64::new(0);

/// Parse and handle one ICMP message (IPv4 payload only).
pub fn handle(source: [u8; 4], message: &[u8]) {
    let length = message.len();
    if length < MIN_ICMP_BYTES {
        note_malformed("truncated-icmp", length);
        return;
    }
    if checksum(message) != 0 {
        note_bad_checksum("bad-icmp-checksum", length);
        return;
    }
    let kind = message[0];
    let code = message[1];
    let id = read_be16(message, 4);
    let seq = read_be16(message, 6);
    if kind == TYPE_ECHO_REQUEST && code == 0 {
        if length > MAX_ICMP_BYTES {
            note_malformed("icmp-too-large", length);
            return;
        }
        ECHO_REQUESTS.fetch_add(1, Ordering::Relaxed);
        note_echo_request();
        LAST_REQUEST_SEQ.store(seq as u64, Ordering::SeqCst);
        let mut reply = [0u8; MAX_ICMP_BYTES];
        reply[..length].copy_from_slice(message);
        reply[0] = TYPE_ECHO_REPLY;
        reply[1] = 0;
        reply[2] = 0;
        reply[3] = 0;
        let sum = checksum(&reply[..length]);
        write_be16(&mut reply, 2, sum);
        let sent = ipv4::send(source, ipv4::PROTOCOL_ICMP, &reply[..length]);
        if sent {
            note_echo_answered();
        }
        kprintln!(
            "FORGEFRAME: m5b icmp request from={}.{}.{}.{} id={} seq={} bytes={} replied={}",
            source[0], source[1], source[2], source[3],
            id,
            seq,
            length,
            if sent { "yes" } else { "no" }
        );
    } else if kind == TYPE_ECHO_REPLY && code == 0 {
        ECHO_REPLIES.fetch_add(1, Ordering::Relaxed);
        note_echo_reply();
        let matched = PENDING_ID.load(Ordering::SeqCst) == id as u64
            && PENDING_SEQ.load(Ordering::SeqCst) == seq as u64;
        if matched {
            PENDING_BYTES.store(length as u64, Ordering::SeqCst);
            PENDING_GOT.store(true, Ordering::SeqCst);
        }
        kprintln!(
            "FORGEFRAME: m5b icmp echo-reply from={}.{}.{}.{} id={} seq={} bytes={} match={}",
            source[0], source[1], source[2], source[3],
            id,
            seq,
            length,
            if matched { "yes" } else { "no" }
        );
    } else {
        note_dropped();
    }
}

/// Send one ICMP echo request with a deterministic payload pattern.
#[allow(dead_code)]
pub fn send_echo(destination: [u8; 4], id: u16, seq: u16, payload_len: usize) -> bool {
    if payload_len > MAX_ICMP_BYTES - MIN_ICMP_BYTES {
        return false;
    }
    let length = MIN_ICMP_BYTES + payload_len;
    let mut message = [0u8; MAX_ICMP_BYTES];
    message[0] = TYPE_ECHO_REQUEST;
    message[1] = 0;
    write_be16(&mut message, 4, id);
    write_be16(&mut message, 6, seq);
    for (index, byte) in message[MIN_ICMP_BYTES..length].iter_mut().enumerate() {
        *byte = (index as u8).wrapping_mul(3).wrapping_add(17);
    }
    let sum = checksum(&message[..length]);
    write_be16(&mut message, 2, sum);
    PENDING_ID.store(id as u64, Ordering::SeqCst);
    PENDING_SEQ.store(seq as u64, Ordering::SeqCst);
    PENDING_BYTES.store(0, Ordering::SeqCst);
    PENDING_GOT.store(false, Ordering::SeqCst);
    ipv4::send(destination, ipv4::PROTOCOL_ICMP, &message[..length])
}

#[allow(dead_code)]
pub fn echo_reply_matches(id: u16, seq: u16) -> bool {
    PENDING_GOT.load(Ordering::SeqCst)
        && PENDING_ID.load(Ordering::SeqCst) == id as u64
        && PENDING_SEQ.load(Ordering::SeqCst) == seq as u64
}

#[allow(dead_code)]
pub fn pending_reply_bytes() -> u64 {
    PENDING_BYTES.load(Ordering::SeqCst)
}

#[allow(dead_code)]
pub fn last_request_seq() -> u64 {
    LAST_REQUEST_SEQ.load(Ordering::SeqCst)
}

#[allow(dead_code)]
pub fn request_count() -> u64 {
    ECHO_REQUESTS.load(Ordering::Relaxed)
}

#[allow(dead_code)]
pub fn reply_count() -> u64 {
    ECHO_REPLIES.load(Ordering::Relaxed)
}
