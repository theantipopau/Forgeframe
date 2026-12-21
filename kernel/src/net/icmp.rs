//! Milestone 5B-2: ICMP echo, echo responder and destination unreachable.
//!
//! The ICMP checksum is verified over the full message length from the IPv4
//! total length. Echo requests for this host are answered when the sender's MAC
//! is in the ARP cache; echo replies to gate probes and syscall probes are
//! matched by identifier, sequence and source address.

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::kprintln;
use crate::timer;

use super::{
    checksum, configured, ipv4, link_up, local_ip, note_bad_checksum, note_dropped,
    note_echo_answered, note_echo_reply, note_echo_request, note_icmp_echo_reply,
    note_icmp_echo_sent, note_icmp_unreachable_rx, note_icmp_unreachable_sent, note_malformed,
    random_u32, read_be16, write_be16, E_NET_NO_LINK, E_NET_TIMEOUT, E_NET_UNCONFIGURED,
};

const TYPE_ECHO_REPLY: u8 = 0;
const TYPE_DEST_UNREACHABLE: u8 = 3;
const TYPE_ECHO_REQUEST: u8 = 8;
const CODE_PORT_UNREACHABLE: u8 = 3;
const MIN_ICMP_BYTES: usize = 8;
const MAX_ICMP_BYTES: usize = 1472;
/// Largest payload accepted by the `icmp_echo` syscall.
pub const MAX_ECHO_PAYLOAD: usize = 1400;
const MAX_ECHO_TIMEOUT_TICKS: u64 = 3000;

static ECHO_REQUESTS: AtomicU64 = AtomicU64::new(0);
static ECHO_REPLIES: AtomicU64 = AtomicU64::new(0);
static LAST_REQUEST_SEQ: AtomicU64 = AtomicU64::new(u64::MAX);
static PENDING_ID: AtomicU64 = AtomicU64::new(u64::MAX);
static PENDING_SEQ: AtomicU64 = AtomicU64::new(u64::MAX);
static PENDING_GOT: AtomicBool = AtomicBool::new(false);
static PENDING_BYTES: AtomicU64 = AtomicU64::new(0);

static SYNC_ID: AtomicU64 = AtomicU64::new(u64::MAX);
static SYNC_SEQ: AtomicU64 = AtomicU64::new(u64::MAX);
static SYNC_DEST: AtomicU64 = AtomicU64::new(0);
static SYNC_GOT: AtomicBool = AtomicBool::new(false);
static SYNC_SENT_TICK: AtomicU64 = AtomicU64::new(0);
static SYNC_RTT: AtomicU64 = AtomicU64::new(0);
static SYNC_SEQ_COUNTER: AtomicU64 = AtomicU64::new(1);

fn pack_ip(ip: [u8; 4]) -> u64 {
    super::pack_ip(ip)
}

fn build_echo(id: u16, seq: u16, payload_len: usize) -> Option<[u8; MAX_ICMP_BYTES]> {
    if payload_len > MAX_ICMP_BYTES - MIN_ICMP_BYTES {
        return None;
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
    Some(message)
}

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
        let sent = ipv4::send_from(local_ip(), source, ipv4::PROTOCOL_ICMP, &reply[..length]);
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
        note_icmp_echo_reply();
        let matched = PENDING_ID.load(Ordering::SeqCst) == id as u64
            && PENDING_SEQ.load(Ordering::SeqCst) == seq as u64;
        if matched {
            PENDING_BYTES.store(length as u64, Ordering::SeqCst);
            PENDING_GOT.store(true, Ordering::SeqCst);
        }
        if SYNC_ID.load(Ordering::SeqCst) == id as u64
            && SYNC_SEQ.load(Ordering::SeqCst) == seq as u64
            && SYNC_DEST.load(Ordering::SeqCst) == pack_ip(source)
        {
            let now = timer::ticks();
            let sent_tick = SYNC_SENT_TICK.load(Ordering::SeqCst);
            SYNC_RTT.store(now.saturating_sub(sent_tick), Ordering::SeqCst);
            SYNC_GOT.store(true, Ordering::SeqCst);
        }
        kprintln!(
            "FORGEFRAME: m5b icmp echo-reply from={}.{}.{}.{} id={} seq={} bytes={} match={}",
            source[0], source[1], source[2], source[3],
            id,
            seq,
            length,
            if matched { "yes" } else { "no" }
        );
    } else if kind == TYPE_DEST_UNREACHABLE {
        note_icmp_unreachable_rx();
        kprintln!(
            "FORGEFRAME: m5b icmp unreachable from={}.{}.{}.{} code={} bytes={}",
            source[0], source[1], source[2], source[3], code, length
        );
        // A port-unreachable for a pending probe is surfaced as a failure by
        // leaving SYNC_GOT clear; the caller times out or gets the code below.
        if code == CODE_PORT_UNREACHABLE {
            SYNC_RTT.store(0, Ordering::SeqCst);
        }
    } else {
        note_dropped();
    }
}

/// Send ICMP destination unreachable (port unreachable) quoting the original
/// IPv4 header and first 8 bytes of payload. Returns true when transmitted.
pub fn send_port_unreachable(destination: [u8; 4], quoted: &[u8]) -> bool {
    let quote_len = quoted.len().min(68);
    let length = MIN_ICMP_BYTES + quote_len;
    if length > MAX_ICMP_BYTES {
        return false;
    }
    let mut message = [0u8; MAX_ICMP_BYTES];
    message[0] = TYPE_DEST_UNREACHABLE;
    message[1] = CODE_PORT_UNREACHABLE;
    message[4..8].copy_from_slice(&[0; 4]);
    message[MIN_ICMP_BYTES..length].copy_from_slice(&quoted[..quote_len]);
    let sum = checksum(&message[..length]);
    write_be16(&mut message, 2, sum);
    let sent = ipv4::send_from(local_ip(), destination, ipv4::PROTOCOL_ICMP, &message[..length]);
    if sent {
        note_icmp_unreachable_sent();
    }
    sent
}

/// Send one ICMP echo request with a deterministic payload pattern.
#[allow(dead_code)]
pub fn send_echo(destination: [u8; 4], id: u16, seq: u16, payload_len: usize) -> bool {
    let Some(message) = build_echo(id, seq, payload_len) else {
        return false;
    };
    let length = MIN_ICMP_BYTES + payload_len;
    PENDING_ID.store(id as u64, Ordering::SeqCst);
    PENDING_SEQ.store(seq as u64, Ordering::SeqCst);
    PENDING_BYTES.store(0, Ordering::SeqCst);
    PENDING_GOT.store(false, Ordering::SeqCst);
    ipv4::send(destination, ipv4::PROTOCOL_ICMP, &message[..length])
}

/// Synchronous ICMP echo used by the `icmp_echo` syscall. Retries until the
/// deadline so a first ARP miss does not lose the probe. Returns round-trip
/// ticks or a negative network error code.
pub fn echo_request(destination: [u8; 4], payload_len: usize, timeout_ticks: u64) -> i64 {
    if !link_up() {
        return E_NET_NO_LINK;
    }
    if !configured() {
        return E_NET_UNCONFIGURED;
    }
    if payload_len > MAX_ECHO_PAYLOAD
        || timeout_ticks == 0
        || timeout_ticks > MAX_ECHO_TIMEOUT_TICKS
        || destination == [0, 0, 0, 0]
        || destination == [255, 255, 255, 255]
        || destination[0] >= 224
    {
        return -1;
    }
    let id = random_u32() as u16;
    let seq = SYNC_SEQ_COUNTER.fetch_add(1, Ordering::Relaxed) as u16;
    SYNC_ID.store(id as u64, Ordering::SeqCst);
    SYNC_SEQ.store(seq as u64, Ordering::SeqCst);
    SYNC_DEST.store(pack_ip(destination), Ordering::SeqCst);
    SYNC_GOT.store(false, Ordering::SeqCst);
    SYNC_RTT.store(0, Ordering::SeqCst);
    let start = timer::ticks();
    let deadline = start.saturating_add(timeout_ticks);
    let mut next_tx = start;
    loop {
        super::poll();
        if SYNC_GOT.load(Ordering::SeqCst) {
            return SYNC_RTT.load(Ordering::SeqCst) as i64;
        }
        let now = timer::ticks();
        if now >= deadline {
            return E_NET_TIMEOUT;
        }
        if now >= next_tx {
            if let Some(message) = build_echo(id, seq, payload_len) {
                let length = MIN_ICMP_BYTES + payload_len;
                if ipv4::send_from(local_ip(), destination, ipv4::PROTOCOL_ICMP, &message[..length]) {
                    note_icmp_echo_sent();
                    SYNC_SENT_TICK.store(now, Ordering::SeqCst);
                    next_tx = now.saturating_add(25);
                } else {
                    next_tx = now.saturating_add(10);
                }
            }
        }
        let wake = deadline.min(next_tx);
        if wake > timer::ticks() {
            super::wait_until(wake);
        }
    }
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
