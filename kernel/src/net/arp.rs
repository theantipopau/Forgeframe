//! Milestone 5B: ARP with a bounded cache and expiry.
//!
//! The cache holds at most [`CACHE_SIZE`] entries. Each entry expires after
//! [`CACHE_TTL_TICKS`] timer ticks. Lookups count hits, misses and expiries.
//! ARP packets are parsed only after a full bounds and size check: hardware
//! type 1, protocol 0x0800, hardware length 6 and protocol length 4.

use core::sync::atomic::{AtomicU64, Ordering};

use crate::kprintln;

use super::{
    eth, note_arp_expired, note_arp_hit, note_arp_miss, note_arp_reply, note_arp_request,
    note_malformed, read_be16, GATEWAY_IP, LOCAL_IP,
};

pub const CACHE_SIZE: usize = 8;
/// 2 seconds at the 100 Hz tick.
pub const CACHE_TTL_TICKS: u64 = 200;

const ARP_REQUEST: u16 = 1;
const ARP_REPLY: u16 = 2;

#[derive(Clone, Copy)]
struct Entry {
    valid: bool,
    ip: [u8; 4],
    mac: [u8; 6],
    expires: u64,
}

impl Entry {
    const EMPTY: Self = Self {
        valid: false,
        ip: [0; 4],
        mac: [0; 6],
        expires: 0,
    };
}

static mut CACHE: [Entry; CACHE_SIZE] = [Entry::EMPTY; CACHE_SIZE];
static mut EVICTIONS: AtomicU64 = AtomicU64::new(0);

fn cache() -> &'static mut [Entry; CACHE_SIZE] {
    // SAFETY: single core; every access runs in poll/init/gate context with
    // interrupts disabled and no other reference exists.
    unsafe { &mut *core::ptr::addr_of_mut!(CACHE) }
}

fn now() -> u64 {
    crate::timer::ticks()
}

fn is_cacheable(ip: [u8; 4]) -> bool {
    if ip == [0, 0, 0, 0] || ip == [255, 255, 255, 255] {
        return false;
    }
    ip[0] != 0 && ip[0] < 224
}

fn learn(ip: [u8; 4], mac: [u8; 6]) {
    if !is_cacheable(ip) {
        return;
    }
    if mac.iter().all(|&byte| byte == 0) || mac[0] & 1 != 0 {
        return;
    }
    let entries = cache();
    let expires = now().saturating_add(CACHE_TTL_TICKS);
    for entry in entries.iter_mut() {
        if entry.valid && entry.ip == ip {
            entry.mac = mac;
            entry.expires = expires;
            return;
        }
    }
    for entry in entries.iter_mut() {
        if !entry.valid {
            *entry = Entry {
                valid: true,
                ip,
                mac,
                expires,
            };
            return;
        }
    }
    // Cache is full: evict the entry that expires first (bounded replacement).
    let mut victim = 0usize;
    for (index, entry) in entries.iter().enumerate() {
        if entry.expires < entries[victim].expires {
            victim = index;
        }
    }
    entries[victim] = Entry {
        valid: true,
        ip,
        mac,
        expires,
    };
    // SAFETY: single core scalar counter; used only for diagnostics.
    unsafe {
        (*core::ptr::addr_of!(EVICTIONS)).fetch_add(1, Ordering::Relaxed);
    }
}

fn drop_expired(entry: &mut Entry, ticks: u64) -> bool {
    if entry.valid && ticks >= entry.expires {
        entry.valid = false;
        note_arp_expired();
        return true;
    }
    false
}

/// Look up `ip` in the bounded cache, expiring stale entries. Every call counts
/// one hit or one miss.
pub fn lookup(ip: [u8; 4]) -> Option<[u8; 6]> {
    let ticks = now();
    let entries = cache();
    for entry in entries.iter_mut() {
        if entry.valid && entry.ip == ip {
            if drop_expired(entry, ticks) {
                note_arp_miss();
                return None;
            }
            let mac = entry.mac;
            note_arp_hit();
            return Some(mac);
        }
    }
    note_arp_miss();
    None
}

/// True when `ip` has a live cache entry. Expired entries are invalidated and
/// counted, but no hit/miss counter changes.
#[allow(dead_code)]
pub fn resolved(ip: [u8; 4]) -> bool {
    let ticks = now();
    let entries = cache();
    for entry in entries.iter_mut() {
        if entry.valid && entry.ip == ip {
            if drop_expired(entry, ticks) {
                return false;
            }
            return true;
        }
    }
    false
}

#[allow(dead_code)]
pub fn cache_len() -> usize {
    let ticks = now();
    let entries = cache();
    let mut count = 0usize;
    for entry in entries.iter() {
        if entry.valid && ticks < entry.expires {
            count += 1;
        }
    }
    count
}

fn send_packet(destination_mac: [u8; 6], opcode: u16, target_mac: [u8; 6], target_ip: [u8; 4]) -> bool {
    let mut packet = [0u8; 28];
    super::write_be16(&mut packet, 0, 1);
    super::write_be16(&mut packet, 2, super::eth::ETHERTYPE_IPV4);
    packet[4] = 6;
    packet[5] = 4;
    super::write_be16(&mut packet, 6, opcode);
    let source = crate::virtio_net::mac();
    packet[8..14].copy_from_slice(&source);
    packet[14..18].copy_from_slice(&LOCAL_IP);
    packet[18..24].copy_from_slice(&target_mac);
    packet[24..28].copy_from_slice(&target_ip);
    eth::send(destination_mac, super::eth::ETHERTYPE_ARP, &packet)
}

/// Broadcast an ARP request for `ip`.
pub fn send_request(ip: [u8; 4]) -> bool {
    send_packet(
        [0xff; 6],
        ARP_REQUEST,
        [0; 6],
        ip,
    )
}

fn handle_request(sender_mac: [u8; 6], sender_ip: [u8; 4], target_ip: [u8; 4]) {
    note_arp_request();
    learn(sender_ip, sender_mac);
    if target_ip != LOCAL_IP {
        return;
    }
    let replied = send_packet(sender_mac, ARP_REPLY, sender_mac, sender_ip);
    kprintln!(
        "FORGEFRAME: m5b arp request from={}.{}.{}.{} mac={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} target={}.{}.{}.{} replied={}",
        sender_ip[0], sender_ip[1], sender_ip[2], sender_ip[3],
        sender_mac[0], sender_mac[1], sender_mac[2], sender_mac[3], sender_mac[4], sender_mac[5],
        target_ip[0], target_ip[1], target_ip[2], target_ip[3],
        if replied { "yes" } else { "no" }
    );
}

fn handle_reply(sender_mac: [u8; 6], sender_ip: [u8; 4], target_ip: [u8; 4]) {
    note_arp_reply();
    learn(sender_ip, sender_mac);
    let cached = lookup(sender_ip) == Some(sender_mac);
    kprintln!(
        "FORGEFRAME: m5b arp reply ip={}.{}.{}.{} mac={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} target={}.{}.{}.{} cached={}",
        sender_ip[0], sender_ip[1], sender_ip[2], sender_ip[3],
        sender_mac[0], sender_mac[1], sender_mac[2], sender_mac[3], sender_mac[4], sender_mac[5],
        target_ip[0], target_ip[1], target_ip[2], target_ip[3],
        if cached { "yes" } else { "no" }
    );
    let _ = GATEWAY_IP;
}

/// Parse and handle one ARP frame (Ethernet header included).
pub fn handle(frame: &[u8]) {
    let length = frame.len();
    let Some(payload) = length.checked_sub(14) else {
        note_malformed("truncated-arp", length);
        return;
    };
    if payload < 28 {
        note_malformed("truncated-arp", length);
        return;
    }
    let arp = &frame[14..14 + 28];
    let hardware_type = read_be16(arp, 0);
    let protocol_type = read_be16(arp, 2);
    let hardware_len = arp[4];
    let protocol_len = arp[5];
    if hardware_type != 1 || protocol_type != super::eth::ETHERTYPE_IPV4 {
        note_malformed("bad-arp-format", length);
        return;
    }
    if hardware_len != 6 || protocol_len != 4 {
        note_malformed("bad-arp-sizes", length);
        return;
    }
    let opcode = read_be16(arp, 6);
    let mut sender_mac = [0u8; 6];
    sender_mac.copy_from_slice(&arp[8..14]);
    let mut sender_ip = [0u8; 4];
    sender_ip.copy_from_slice(&arp[14..18]);
    let mut target_ip = [0u8; 4];
    target_ip.copy_from_slice(&arp[24..28]);
    match opcode {
        ARP_REQUEST => handle_request(sender_mac, sender_ip, target_ip),
        ARP_REPLY => handle_reply(sender_mac, sender_ip, target_ip),
        _ => note_malformed("bad-arp-opcode", length),
    }
}
