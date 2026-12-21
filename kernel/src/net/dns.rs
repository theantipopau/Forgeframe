//! Milestone 5B-2: DNS A-record resolver with a bounded, TTL-aware cache.
//!
//! Responses are untrusted. IDs are random per attempt, only replies from the
//! configured server address and port 53 are accepted, compression pointers
//! must move backwards, pointer chains have a jump limit, every name and RDATA
//! length is bounds-checked, names over 255 bytes are rejected, and CNAME
//! chains are bounded.

use core::sync::atomic::{AtomicU64, Ordering};

use crate::kprintln;
use crate::timer;

use super::{
    bump_dns_bad_id, bump_dns_bad_source, bump_dns_cache_eviction, bump_dns_cache_expired,
    bump_dns_cache_hit, bump_dns_cache_miss, bump_dns_drop_format, bump_dns_query, bump_dns_reply,
    bump_dns_retry, bump_dns_timeout, configured, dns_ip, link_up, local_ip, random_u32,
    read_be16, udp, write_be16,
};

pub const DNS_PORT: u16 = 53;
pub const MAX_CACHE_ENTRIES: usize = 8;
pub const MAX_ADDRESSES: usize = 4;
pub const CNAME_LIMIT: usize = 8;
pub const TTL_CAP_SECONDS: u32 = 3600;
pub const MAX_NAME_BYTES: usize = 253;
pub const MAX_TIMEOUT_TICKS: u64 = 3000;
pub const ATTEMPTS: u32 = 3;
const MAX_POINTER_JUMPS: usize = 16;
const MAX_ANSWERS: usize = 16;
const MAX_QUESTIONS: usize = 4;
const LOG_LINES_MAX: u64 = 128;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ResolveError {
    InvalidName,
    NoLink,
    Unconfigured,
    Timeout,
    NoData,
    ServerFailure,
    SendFailed,
}

impl ResolveError {
    pub fn code(self) -> i64 {
        match self {
            ResolveError::InvalidName => -24,
            ResolveError::NoLink => -20,
            ResolveError::Unconfigured => -23,
            ResolveError::Timeout => -21,
            ResolveError::NoData => -25,
            ResolveError::ServerFailure => -26,
            ResolveError::SendFailed => -27,
        }
    }
}

#[derive(Clone, Copy)]
struct CacheEntry {
    valid: bool,
    name_len: u16,
    name: [u8; MAX_NAME_BYTES],
    addresses: [[u8; 4]; MAX_ADDRESSES],
    count: u8,
    ttl_seconds: u32,
    expires: u64,
}

impl CacheEntry {
    const EMPTY: Self = Self {
        valid: false,
        name_len: 0,
        name: [0; MAX_NAME_BYTES],
        addresses: [[0; 4]; MAX_ADDRESSES],
        count: 0,
        ttl_seconds: 0,
        expires: 0,
    };
}

static mut CACHE: [CacheEntry; MAX_CACHE_ENTRIES] = [CacheEntry::EMPTY; MAX_CACHE_ENTRIES];
static LOG_LINES: AtomicU64 = AtomicU64::new(0);

fn cache() -> &'static mut [CacheEntry; MAX_CACHE_ENTRIES] {
    // SAFETY: single core; every access runs with IF=0 in poll/syscall context.
    unsafe { &mut *core::ptr::addr_of_mut!(CACHE) }
}

fn log_drop(reason: &str, len: usize) {
    let line = LOG_LINES.fetch_add(1, Ordering::Relaxed);
    if line < LOG_LINES_MAX {
        kprintln!("FORGEFRAME: m5b dns drop reason={} len={}", reason, len);
    }
}

fn drop_format(reason: &str, len: usize) {
    bump_dns_drop_format();
    log_drop(reason, len);
}

/// Validate and lower-case a query name into the fixed cache key buffer.
fn normalize_name(name: &[u8]) -> Result<([u8; MAX_NAME_BYTES], usize), ResolveError> {
    let mut input = name;
    if input.ends_with(b".") {
        input = &input[..input.len() - 1];
    }
    if input.is_empty() || input.len() > MAX_NAME_BYTES {
        return Err(ResolveError::InvalidName);
    }
    let mut output = [0u8; MAX_NAME_BYTES];
    let mut label_len = 0usize;
    for (index, &byte) in input.iter().enumerate() {
        if byte == b'.' {
            if label_len == 0 || label_len > 63 {
                return Err(ResolveError::InvalidName);
            }
            label_len = 0;
            output[index] = b'.';
            continue;
        }
        let lower = if byte.is_ascii_uppercase() {
            byte + 32
        } else {
            byte
        };
        if !(lower.is_ascii_alphanumeric() || lower == b'-' || lower == b'_') {
            return Err(ResolveError::InvalidName);
        }
        label_len += 1;
        if label_len > 63 {
            return Err(ResolveError::InvalidName);
        }
        output[index] = lower;
    }
    if label_len == 0 || label_len > 63 {
        return Err(ResolveError::InvalidName);
    }
    Ok((output, input.len()))
}

fn lookup_cache(name: &[u8]) -> Option<([ [u8; 4]; MAX_ADDRESSES ], usize)> {
    let now = timer::ticks();
    let entries = cache();
    for entry in entries.iter_mut() {
        if !entry.valid || entry.name_len as usize != name.len() || &entry.name[..name.len()] != name {
            continue;
        }
        if now >= entry.expires {
            entry.valid = false;
            bump_dns_cache_expired();
            break;
        }
        let mut addresses = [[0u8; 4]; MAX_ADDRESSES];
        let count = entry.count as usize;
        addresses[..count].copy_from_slice(&entry.addresses[..count]);
        bump_dns_cache_hit();
        return Some((addresses, count));
    }
    bump_dns_cache_miss();
    None
}

fn insert_cache(name: &[u8], addresses: &[[u8; 4]], count: usize, ttl_seconds: u32) {
    if ttl_seconds == 0 || count == 0 || name.len() > MAX_NAME_BYTES {
        return;
    }
    let capped = ttl_seconds.min(TTL_CAP_SECONDS);
    let expires = timer::ticks().saturating_add((capped as u64).saturating_mul(timer::TICK_HZ));
    let entries = cache();
    let mut slot = None;
    for (index, entry) in entries.iter_mut().enumerate() {
        if entry.valid && entry.name_len as usize == name.len() && &entry.name[..name.len()] == name {
            slot = Some(index);
            break;
        }
    }
    if slot.is_none() {
        for (index, entry) in entries.iter().enumerate() {
            if !entry.valid {
                slot = Some(index);
                break;
            }
        }
    }
    if slot.is_none() {
        let mut victim = 0usize;
        for (index, entry) in entries.iter().enumerate() {
            if entry.expires < entries[victim].expires {
                victim = index;
            }
        }
        entries[victim].valid = false;
        bump_dns_cache_eviction();
        slot = Some(victim);
    }
    if let Some(index) = slot {
        let entry = &mut entries[index];
        *entry = CacheEntry::EMPTY;
        entry.valid = true;
        entry.name_len = name.len() as u16;
        entry.name[..name.len()].copy_from_slice(name);
        let copy_count = count.min(MAX_ADDRESSES);
        for address in 0..copy_count {
            entry.addresses[address] = addresses[address];
        }
        entry.count = copy_count as u8;
        entry.ttl_seconds = capped;
        entry.expires = expires;
    }
}

/// Expire cache entries whose TTL deadline passed. Called from net::poll().
pub fn tick(now: u64) {
    for entry in cache().iter_mut() {
        if entry.valid && now >= entry.expires {
            entry.valid = false;
            bump_dns_cache_expired();
        }
    }
}

/// Earliest DNS cache expiry for the scheduler's one-shot idle timer.
pub fn next_deadline() -> Option<u64> {
    let mut earliest: Option<u64> = None;
    for entry in cache().iter() {
        if entry.valid {
            earliest = Some(match earliest {
                Some(current) => current.min(entry.expires),
                None => entry.expires,
            });
        }
    }
    earliest
}

/// Number of live entries in the bounded cache.
pub fn cache_len() -> usize {
    cache().iter().filter(|entry| entry.valid).count()
}

/// Remaining TTL in ticks for a cached name (used by gate checks for the cap).
#[allow(dead_code)]
pub fn cached_ttl_ticks(name: &[u8]) -> Option<u64> {
    let Ok((key, len)) = normalize_name(name) else {
        return None;
    };
    let now = timer::ticks();
    for entry in cache().iter() {
        if entry.valid && entry.name_len as usize == len && &entry.name[..len] == &key[..len] {
            return Some(entry.expires.saturating_sub(now));
        }
    }
    None
}

/// Parse one DNS name at `start`, returning the offset just past the name in
/// the original byte stream. Compression pointers must point backwards, loops
/// are rejected, the jump count is bounded and the expanded name is limited to
/// 255 wire bytes (253 text bytes of labels).
fn skip_name(packet: &[u8], start: usize) -> Result<usize, &'static str> {
    if start >= packet.len() {
        return Err("truncated-name");
    }
    let mut offset = start;
    let mut next_after = start;
    let mut jumped = false;
    let mut jumps = 0usize;
    let mut total = 0usize;
    let mut visited = [usize::MAX; MAX_POINTER_JUMPS + 1];
    loop {
        if offset >= packet.len() {
            return Err("truncated-name");
        }
        let byte = packet[offset];
        if byte == 0 {
            total += 1;
            if total > 255 {
                return Err("name-too-long");
            }
            if !jumped {
                next_after = offset + 1;
            }
            return Ok(next_after);
        }
        if byte & 0xc0 == 0xc0 {
            if offset + 1 >= packet.len() {
                return Err("truncated-name");
            }
            let target = (((byte & 0x3f) as usize) << 8) | packet[offset + 1] as usize;
            if target >= packet.len() {
                return Err("bad-pointer");
            }
            if target == offset {
                return Err("pointer-loop");
            }
            for skip in 0..jumps {
                if visited[skip] == target {
                    return Err("pointer-loop");
                }
            }
            if target > offset {
                return Err("forward-pointer");
            }
            if jumps >= MAX_POINTER_JUMPS {
                return Err("pointer-loop");
            }
            visited[jumps] = offset;
            jumps += 1;
            if !jumped {
                next_after = offset + 2;
                jumped = true;
            }
            offset = target;
            continue;
        }
        if byte & 0xc0 != 0 {
            return Err("bad-label-type");
        }
        let label_len = byte as usize;
        if label_len > 63 {
            return Err("bad-label-length");
        }
        total += label_len + 1;
        if total > 255 {
            return Err("name-too-long");
        }
        offset += 1;
        if offset.checked_add(label_len).map_or(true, |end| end > packet.len()) {
            return Err("truncated-name");
        }
        offset += label_len;
        if !jumped {
            next_after = offset;
        }
    }
}

struct ParsedResponse {
    addresses: [[u8; 4]; MAX_ADDRESSES],
    count: usize,
    ttl_seconds: u32,
    rcode: u8,
}

/// Parse a DNS response with the expected transaction ID.
fn parse_response(packet: &[u8], expected_id: u16) -> Result<ParsedResponse, &'static str> {
    let length = packet.len();
    if length < 12 {
        return Err("truncated-header");
    }
    if read_be16(packet, 0) != expected_id {
        return Err("wrong-id");
    }
    let flags = read_be16(packet, 2);
    if flags & 0x8000 == 0 {
        return Err("not-a-response");
    }
    if (flags >> 11) & 0x0f != 0 {
        return Err("bad-opcode");
    }
    if flags & 0x0200 != 0 {
        return Err("truncated-answer");
    }
    let rcode = (flags & 0x0f) as u8;
    let qdcount = read_be16(packet, 4) as usize;
    let ancount = read_be16(packet, 6) as usize;
    if qdcount > MAX_QUESTIONS {
        return Err("too-many-questions");
    }
    if ancount > MAX_ANSWERS {
        return Err("too-many-answers");
    }
    let mut offset = 12usize;
    for _ in 0..qdcount {
        offset = skip_name(packet, offset)?;
        if offset.checked_add(4).map_or(true, |end| end > length) {
            return Err("truncated-question");
        }
        offset += 4;
    }
    let mut addresses = [[0u8; 4]; MAX_ADDRESSES];
    let mut count = 0usize;
    let mut ttl_min = u32::MAX;
    let mut cname_count = 0usize;
    for _ in 0..ancount {
        offset = skip_name(packet, offset)?;
        if offset.checked_add(10).map_or(true, |end| end > length) {
            return Err("truncated-answer");
        }
        let rtype = read_be16(packet, offset);
        let rclass = read_be16(packet, offset + 2);
        let ttl = u32::from_be_bytes([
            packet[offset + 4],
            packet[offset + 5],
            packet[offset + 6],
            packet[offset + 7],
        ]);
        let rdlen = read_be16(packet, offset + 8) as usize;
        offset += 10;
        let Some(rdata_end) = offset.checked_add(rdlen) else {
            return Err("truncated-answer");
        };
        if rdata_end > length {
            return Err("truncated-answer");
        }
        if rtype == 5 && rclass == 1 {
            cname_count += 1;
            if cname_count > CNAME_LIMIT {
                return Err("cname-chain-too-long");
            }
            let after = skip_name(packet, offset)?;
            if after > rdata_end {
                return Err("truncated-answer");
            }
        } else if rtype == 1 && rclass == 1 {
            if rdlen != 4 {
                return Err("bad-a-length");
            }
            if count < MAX_ADDRESSES {
                addresses[count].copy_from_slice(&packet[offset..offset + 4]);
                count += 1;
            }
            if ttl < ttl_min {
                ttl_min = ttl;
            }
        }
        offset = rdata_end;
    }
    if rcode != 0 {
        return Ok(ParsedResponse {
            addresses,
            count: 0,
            ttl_seconds: 0,
            rcode,
        });
    }
    if count == 0 {
        return Err(if ancount == 0 { "no-answers" } else { "no-a-record" });
    }
    if ttl_min == u32::MAX {
        ttl_min = 0;
    }
    Ok(ParsedResponse {
        addresses,
        count,
        ttl_seconds: ttl_min,
        rcode,
    })
}

fn build_query(id: u16, name: &[u8]) -> Result<([u8; 320], usize), ResolveError> {
    let mut query = [0u8; 320];
    write_be16(&mut query, 0, id);
    write_be16(&mut query, 2, 0x0100); // RD
    write_be16(&mut query, 4, 1); // QDCOUNT
    let mut offset = 12usize;
    let mut label_start = 0usize;
    for (index, &byte) in name.iter().enumerate() {
        if byte == b'.' {
            let label_len = index - label_start;
            if label_len == 0 || label_len > 63 || offset + 1 + label_len >= query.len() {
                return Err(ResolveError::InvalidName);
            }
            query[offset] = label_len as u8;
            query[offset + 1..offset + 1 + label_len].copy_from_slice(&name[label_start..index]);
            offset += 1 + label_len;
            label_start = index + 1;
        }
    }
    let label_len = name.len() - label_start;
    if label_len == 0 || label_len > 63 || offset + 1 + label_len + 5 > query.len() {
        return Err(ResolveError::InvalidName);
    }
    query[offset] = label_len as u8;
    query[offset + 1..offset + 1 + label_len].copy_from_slice(&name[label_start..]);
    offset += 1 + label_len;
    query[offset] = 0;
    offset += 1;
    write_be16(&mut query, offset, 1); // QTYPE A
    write_be16(&mut query, offset + 2, 1); // QCLASS IN
    offset += 4;
    Ok((query, offset))
}

fn bind_ephemeral() -> Option<u16> {
    for _ in 0..32 {
        let port = 49152u16.wrapping_add((random_u32() % 16384) as u16);
        if udp::bind(port) {
            return Some(port);
        }
    }
    None
}

/// Resolve an A record. `timeout_ticks` is the overall bound and is split over
/// up to three attempts (initial query plus two retries). Returns the number of
/// addresses copied into `out` or a documented error.
pub fn resolve(
    name: &[u8],
    timeout_ticks: u64,
    out: &mut [[u8; 4]; MAX_ADDRESSES],
) -> Result<usize, ResolveError> {
    if !link_up() {
        return Err(ResolveError::NoLink);
    }
    if !configured() {
        return Err(ResolveError::Unconfigured);
    }
    if timeout_ticks == 0 || timeout_ticks > MAX_TIMEOUT_TICKS {
        return Err(ResolveError::InvalidName);
    }
    let (key, key_len) = normalize_name(name)?;
    let key = &key[..key_len];
    if let Some((addresses, count)) = lookup_cache(key) {
        let copy = count.min(MAX_ADDRESSES);
        out[..copy].copy_from_slice(&addresses[..copy]);
        return Ok(copy);
    }
    let Some(port) = bind_ephemeral() else {
        return Err(ResolveError::SendFailed);
    };
    let server = dns_ip();
    if server == [0; 4] {
        udp::unbind(port);
        return Err(ResolveError::Unconfigured);
    }
    let start = timer::ticks();
    let overall_deadline = start.saturating_add(timeout_ticks);
    let per_attempt = (timeout_ticks / ATTEMPTS as u64).max(1);
    let mut buffer = [0u8; udp::MAX_DATAGRAM_BYTES];
    let mut result: Result<usize, ResolveError> = Err(ResolveError::Timeout);
    for attempt in 0..ATTEMPTS {
        let now = timer::ticks();
        if now >= overall_deadline {
            break;
        }
        if attempt > 0 {
            bump_dns_retry();
        }
        let id = random_u32() as u16;
        let (query, query_len) = match build_query(id, key) {
            Ok(query) => query,
            Err(error) => {
                result = Err(error);
                break;
            }
        };
        // Wait for ARP before consuming an attempt: an uncached next hop
        // makes `send_from` emit an ARP request and return false, and that
        // control packet must not count as a lost DNS query.
        let mut sent = udp::send_from(local_ip(), port, server, DNS_PORT, &query[..query_len]);
        let mut last_arp_request = timer::ticks();
        while !sent {
            let now = timer::ticks();
            if now >= overall_deadline {
                break;
            }
            if super::ipv4::neighbor_ready(server) {
                sent = udp::send_from(local_ip(), port, server, DNS_PORT, &query[..query_len]);
                if sent {
                    break;
                }
            } else if now.saturating_sub(last_arp_request) >= 20 {
                let _ = udp::send_from(local_ip(), port, server, DNS_PORT, &query[..query_len]);
                last_arp_request = now;
            }
            let wake = now.saturating_add(5).min(overall_deadline);
            if wake <= now {
                break;
            }
            super::wait_until(wake);
        }
        if !sent {
            result = Err(ResolveError::Timeout);
            break;
        }
        bump_dns_query();
        let attempt_deadline = timer::ticks()
            .saturating_add(per_attempt)
            .min(overall_deadline);
        let mut heard = false;
        loop {
            super::poll();
            loop {
                let Some(received) = udp::take(port, &mut buffer) else {
                    break;
                };
                heard = true;
                let packet = &buffer[..received.len];
                if received.src_ip != server || received.src_port != DNS_PORT {
                    bump_dns_bad_source();
                    log_drop("wrong-source", received.len);
                    continue;
                }
                if packet.len() < 2 || read_be16(packet, 0) != id {
                    bump_dns_bad_id();
                    log_drop("wrong-id", received.len);
                    continue;
                }
                bump_dns_reply();
                match parse_response(packet, id) {
                    Ok(parsed) => {
                        if parsed.rcode == 3 {
                            result = Err(ResolveError::NoData);
                            break;
                        }
                        if parsed.rcode != 0 {
                            result = Err(ResolveError::ServerFailure);
                            break;
                        }
                        let copy = parsed.count.min(MAX_ADDRESSES);
                        out[..copy].copy_from_slice(&parsed.addresses[..copy]);
                        insert_cache(key, &parsed.addresses[..copy], copy, parsed.ttl_seconds);
                        result = Ok(copy);
                        break;
                    }
                    Err(reason) => drop_format(reason, packet.len()),
                }
            }
            if result.is_ok() || matches!(result, Err(ResolveError::NoData) | Err(ResolveError::ServerFailure)) {
                udp::unbind(port);
                return result;
            }
            let now = timer::ticks();
            if heard || now >= attempt_deadline {
                break;
            }
            super::wait_until(attempt_deadline);
        }
    }
    udp::unbind(port);
    bump_dns_timeout();
    result
}
