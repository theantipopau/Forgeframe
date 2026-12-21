//! Milestone 5B-2: DHCP client (DISCOVER, OFFER, REQUEST, ACK) with T1 renewal,
//! T2 rebinding, lease expiry and a static fallback when no server answers.
//!
//! Replies are untrusted. Every option length is bounds-checked, parsing stops
//! at END (255), overruns, missing END, oversize packets and wrong message
//! types are dropped and counted, and replies with the wrong transaction ID or
//! client MAC are ignored and counted.

use core::sync::atomic::{AtomicU64, Ordering};

use crate::kprintln;
use crate::timer;

use super::{
    bump_dhcp_ack, bump_dhcp_bad_mac, bump_dhcp_bad_option, bump_dhcp_bad_type, bump_dhcp_bad_xid,
    bump_dhcp_drop, bump_dhcp_expired, bump_dhcp_fallback, bump_dhcp_missing_end, bump_dhcp_nak,
    bump_dhcp_offer, bump_dhcp_oversize, bump_dhcp_rebind, bump_dhcp_renewal, bump_dhcp_rx,
    bump_dhcp_timeout, bump_dhcp_tx, clear_config, configure, configure_fallback, local_ip,
    random_u32, set_config_state, set_lease_start_tick, udp, write_be16,
    STATE_BOUND, STATE_DISCOVERING, STATE_FALLBACK, STATE_REBINDING, STATE_RENEWING,
    STATE_REQUESTING, STATE_UNCONFIGURED,
};

/// Documented lease acquisition bound: 3 seconds at the 100 Hz tick.
pub const LEASE_TIMEOUT_TICKS: u64 = 300;
const DISCOVER_RETRY_TICKS: u64 = 40;
const REQUEST_RETRY_TICKS: u64 = 25;
const LEASE_RETRY_TICKS: u64 = 25;
const REACQUIRE_DELAY_TICKS: u64 = 10;
const BOOTP_MIN_BYTES: usize = 300;
/// Standard untrusted DHCP message bound; larger payloads are dropped as
/// oversize before option parsing.
const MAX_DHCP_BYTES: usize = 576;
const DHCP_CLIENT_PORT: u16 = 68;
const DHCP_SERVER_PORT: u16 = 67;
const COOKIE: [u8; 4] = [99, 130, 83, 99];
const MSG_DISCOVER: u8 = 1;
const MSG_OFFER: u8 = 2;
const MSG_REQUEST: u8 = 3;
const MSG_ACK: u8 = 5;
const MSG_NAK: u8 = 6;
const LOG_LINES_MAX: u64 = 96;

#[derive(Clone, Copy)]
struct LeaseOptions {
    msg_type: Option<u8>,
    mask: Option<[u8; 4]>,
    gateway: Option<[u8; 4]>,
    dns: Option<[u8; 4]>,
    lease: Option<u32>,
    server: Option<[u8; 4]>,
    t1: Option<u32>,
    t2: Option<u32>,
}

impl LeaseOptions {
    const EMPTY: Self = Self {
        msg_type: None,
        mask: None,
        gateway: None,
        dns: None,
        lease: None,
        server: None,
        t1: None,
        t2: None,
    };
}

struct DhcpState {
    enabled: bool,
    state: u64,
    xid: u32,
    start_tick: u64,
    next_retry: u64,
    t1_deadline: u64,
    t2_deadline: u64,
    lease_deadline: u64,
    offer_valid: bool,
    offered_ip: [u8; 4],
    offered_mask: [u8; 4],
    offered_gateway: [u8; 4],
    offered_dns: [u8; 4],
    offered_server: [u8; 4],
    offered_lease_secs: u32,
    offered_t1_secs: Option<u32>,
    offered_t2_secs: Option<u32>,
}

impl DhcpState {
    const fn new() -> Self {
        Self {
            enabled: false,
            state: STATE_UNCONFIGURED,
            xid: 0,
            start_tick: 0,
            next_retry: 0,
            t1_deadline: 0,
            t2_deadline: 0,
            lease_deadline: 0,
            offer_valid: false,
            offered_ip: [0; 4],
            offered_mask: [0; 4],
            offered_gateway: [0; 4],
            offered_dns: [0; 4],
            offered_server: [0; 4],
            offered_lease_secs: 0,
            offered_t1_secs: None,
            offered_t2_secs: None,
        }
    }
}

static mut STATE: DhcpState = DhcpState::new();
static LOG_LINES: AtomicU64 = AtomicU64::new(0);

fn state() -> &'static mut DhcpState {
    // SAFETY: single core; all access is with IF=0 in poll/syscall/gate context.
    unsafe { &mut *core::ptr::addr_of_mut!(STATE) }
}

struct LogBuf {
    bytes: [u8; 384],
    len: usize,
}

impl core::fmt::Write for LogBuf {
    fn write_str(&mut self, text: &str) -> core::fmt::Result {
        for byte in text.as_bytes() {
            if self.len < self.bytes.len() {
                self.bytes[self.len] = *byte;
                self.len += 1;
            }
        }
        Ok(())
    }
}

fn log_event(args: core::fmt::Arguments) {
    let line = LOG_LINES.fetch_add(1, Ordering::Relaxed);
    if line >= LOG_LINES_MAX {
        return;
    }
    use core::fmt::Write;
    let mut buffer = LogBuf {
        bytes: [0; 384],
        len: 0,
    };
    let _ = buffer.write_fmt(args);
    if let Ok(text) = core::str::from_utf8(&buffer.bytes[..buffer.len]) {
        kprintln!("{}", text);
    }
}

/// Begin the DHCP client on port 68. Called after the virtio-net driver is
/// ready; sends the first DISCOVER immediately.
pub fn start() {
    let s = state();
    *s = DhcpState::new();
    if !udp::bind(DHCP_CLIENT_PORT) {
        kprintln!("FORGEFRAME: m5b dhcp refused port=68 reason=udp-bind-failed");
        return;
    }
    clear_config(STATE_DISCOVERING);
    s.enabled = true;
    s.state = STATE_DISCOVERING;
    s.xid = random_u32();
    let now = timer::ticks();
    s.start_tick = now;
    s.next_retry = now;
    s.offer_valid = false;
    kprintln!(
        "FORGEFRAME: m5b dhcp start xid=0x{:08x} client-port=68 server-port=67 timeout-ticks={}",
        s.xid,
        LEASE_TIMEOUT_TICKS
    );
    send_discover(s, now);
}

fn send_discover(s: &mut DhcpState, now: u64) {
    let packet = build_packet(MSG_DISCOVER, s.xid, [0; 4], true, None, None);
    if udp::send_from([0; 4], DHCP_CLIENT_PORT, [255, 255, 255, 255], DHCP_SERVER_PORT, &packet[..BOOTP_MIN_BYTES]) {
        bump_dhcp_tx();
    }
    s.next_retry = now.saturating_add(DISCOVER_RETRY_TICKS);
    log_event(format_args!(
        "FORGEFRAME: m5b dhcp discover xid=0x{:08x} next-retry={}",
        s.xid, s.next_retry
    ));
}

fn send_selecting_request(s: &mut DhcpState, now: u64) {
    let packet = build_packet(
        MSG_REQUEST,
        s.xid,
        [0; 4],
        true,
        Some(s.offered_ip),
        Some(s.offered_server),
    );
    if udp::send_from([0; 4], DHCP_CLIENT_PORT, [255, 255, 255, 255], DHCP_SERVER_PORT, &packet[..BOOTP_MIN_BYTES]) {
        bump_dhcp_tx();
    }
    s.next_retry = now.saturating_add(REQUEST_RETRY_TICKS);
}

fn send_renew_request(s: &mut DhcpState, now: u64, rebinding: bool) {
    let ip = local_ip();
    let server = s.offered_server;
    let packet = build_packet(
        MSG_REQUEST,
        s.xid,
        ip,
        rebinding,
        None,
        if rebinding { None } else { Some(server) },
    );
    let destination = if rebinding { [255, 255, 255, 255] } else { server };
    if udp::send_from(ip, DHCP_CLIENT_PORT, destination, DHCP_SERVER_PORT, &packet[..BOOTP_MIN_BYTES]) {
        bump_dhcp_tx();
    }
    s.next_retry = now.saturating_add(LEASE_RETRY_TICKS);
    log_event(format_args!(
        "FORGEFRAME: m5b dhcp {} xid=0x{:08x} dst={}.{}.{}.{} next-retry={}",
        if rebinding { "rebind-request" } else { "renew-request" },
        s.xid,
        destination[0], destination[1], destination[2], destination[3],
        s.next_retry
    ));
}

fn build_packet(
    msg_type: u8,
    xid: u32,
    ciaddr: [u8; 4],
    broadcast: bool,
    requested_ip: Option<[u8; 4]>,
    server_id: Option<[u8; 4]>,
) -> [u8; BOOTP_MIN_BYTES] {
    let mut packet = [0u8; BOOTP_MIN_BYTES];
    packet[0] = 1; // BOOTREQUEST
    packet[1] = 1; // Ethernet
    packet[2] = 6; // hardware length
    packet[3] = 0; // hops
    packet[4..8].copy_from_slice(&xid.to_be_bytes());
    packet[8..10].copy_from_slice(&0u16.to_be_bytes()); // secs
    let flags: u16 = if broadcast { 0x8000 } else { 0 };
    write_be16(&mut packet, 10, flags);
    packet[12..16].copy_from_slice(&ciaddr);
    let mac = crate::virtio_net::mac();
    packet[28..34].copy_from_slice(&mac);
    packet[236..240].copy_from_slice(&COOKIE);
    let mut offset = 240usize;
    packet[offset] = 53;
    packet[offset + 1] = 1;
    packet[offset + 2] = msg_type;
    offset += 3;
    if let Some(ip) = requested_ip {
        packet[offset] = 50;
        packet[offset + 1] = 4;
        packet[offset + 2..offset + 6].copy_from_slice(&ip);
        offset += 6;
    }
    if let Some(server) = server_id {
        packet[offset] = 54;
        packet[offset + 1] = 4;
        packet[offset + 2..offset + 6].copy_from_slice(&server);
        offset += 6;
    }
    // Client identifier: type 1 (Ethernet) plus MAC.
    packet[offset] = 61;
    packet[offset + 1] = 7;
    packet[offset + 2] = 1;
    packet[offset + 3..offset + 9].copy_from_slice(&mac);
    offset += 9;
    // Parameter request list: mask, router, DNS, lease, T1, T2.
    packet[offset] = 55;
    packet[offset + 1] = 6;
    packet[offset + 2..offset + 8].copy_from_slice(&[1, 3, 6, 51, 58, 59]);
    offset += 8;
    packet[offset] = 255;
    packet
}

fn option_ip(data: &[u8]) -> [u8; 4] {
    [data[0], data[1], data[2], data[3]]
}

fn option_u32(data: &[u8]) -> u32 {
    u32::from_be_bytes([data[0], data[1], data[2], data[3]])
}

/// Parse the BOOTP fixed header and option list. Every length is checked.
fn parse_options(packet: &[u8]) -> Result<LeaseOptions, &'static str> {
    if packet.len() < 240 {
        return Err("truncated-options");
    }
    if packet.len() > MAX_DHCP_BYTES {
        return Err("oversize");
    }
    if packet[236..240] != COOKIE {
        return Err("bad-cookie");
    }
    let mut options = LeaseOptions::EMPTY;
    let mut index = 240usize;
    let mut ended = false;
    while index < packet.len() {
        let code = packet[index];
        index += 1;
        if code == 0 {
            continue;
        }
        if code == 255 {
            ended = true;
            break;
        }
        if index >= packet.len() {
            return Err("truncated-options");
        }
        let length = packet[index] as usize;
        index += 1;
        let Some(end) = index.checked_add(length) else {
            return Err("option-past-end");
        };
        if end > packet.len() {
            return Err("option-past-end");
        }
        let data = &packet[index..end];
        match code {
            1 => {
                if length != 4 {
                    return Err("bad-mask-length");
                }
                options.mask = Some(option_ip(data));
            }
            3 => {
                if length == 0 || length % 4 != 0 {
                    return Err("bad-router-length");
                }
                options.gateway = Some(option_ip(data));
            }
            6 => {
                if length == 0 || length % 4 != 0 {
                    return Err("bad-dns-length");
                }
                options.dns = Some(option_ip(data));
            }
            51 => {
                if length != 4 {
                    return Err("bad-lease-length");
                }
                options.lease = Some(option_u32(data));
            }
            53 => {
                if length != 1 {
                    return Err("bad-type-length");
                }
                if !matches!(data[0], MSG_OFFER | MSG_ACK | MSG_NAK) {
                    return Err("bad-type");
                }
                options.msg_type = Some(data[0]);
            }
            54 => {
                if length != 4 {
                    return Err("bad-server-length");
                }
                options.server = Some(option_ip(data));
            }
            58 => {
                if length != 4 {
                    return Err("bad-t1-length");
                }
                options.t1 = Some(option_u32(data));
            }
            59 => {
                if length != 4 {
                    return Err("bad-t2-length");
                }
                options.t2 = Some(option_u32(data));
            }
            _ => {
                // Unknown options are accepted only within their bounds and
                // never interpreted. Maximum message size is 576 bytes; a
                // declared size over 1024 is rejected by the packet bound.
            }
        }
        index = end;
    }
    if !ended {
        return Err("missing-end");
    }
    if options.msg_type.is_none() {
        return Err("missing-message-type");
    }
    Ok(options)
}

fn note_drop(reason: &'static str, len: usize) {
    bump_dhcp_drop();
    match reason {
        "bad-type" => bump_dhcp_bad_type(),
        "missing-end" => bump_dhcp_missing_end(),
        "oversize" => bump_dhcp_oversize(),
        _ => bump_dhcp_bad_option(),
    }
    log_event(format_args!(
        "FORGEFRAME: m5b dhcp drop reason={} len={}",
        reason, len
    ));
}

fn valid_mask(mask: [u8; 4]) -> bool {
    let value = u32::from_be_bytes(mask);
    if value == 0 {
        return false;
    }
    let inverted = !value;
    inverted & inverted.wrapping_add(1) == 0
}

fn lease_timing(lease_secs: u32, t1_secs: Option<u32>, t2_secs: Option<u32>) -> Result<(u64, u64, u64), &'static str> {
    if lease_secs == 0 {
        return Err("zero-lease");
    }
    let hz = timer::TICK_HZ;
    let lease_ticks = (lease_secs as u64).checked_mul(hz).ok_or("lease-overflow")?;
    let t1_ticks = match t1_secs {
        Some(value) => (value as u64).checked_mul(hz).ok_or("t1-overflow")?,
        None => lease_ticks / 2,
    };
    let t2_ticks = match t2_secs {
        Some(value) => (value as u64).checked_mul(hz).ok_or("t2-overflow")?,
        None => lease_ticks.saturating_mul(7) / 8,
    };
    if t1_ticks == 0 || t2_ticks <= t1_ticks || t2_ticks >= lease_ticks {
        return Err("bad-timing");
    }
    Ok((lease_ticks, t1_ticks, t2_ticks))
}

fn apply_lease(
    s: &mut DhcpState,
    ip: [u8; 4],
    mask: [u8; 4],
    gateway: [u8; 4],
    dns: [u8; 4],
    server: [u8; 4],
    lease_secs: u32,
    t1_secs: Option<u32>,
    t2_secs: Option<u32>,
    now: u64,
    event: &'static str,
) {
    let Ok((lease_ticks, t1_ticks, t2_ticks)) = lease_timing(lease_secs, t1_secs, t2_secs) else {
        note_drop("bad-lease", 0);
        return;
    };
    let t1_deadline = now.saturating_add(t1_ticks);
    let t2_deadline = now.saturating_add(t2_ticks);
    let lease_deadline = now.saturating_add(lease_ticks);
    let start_epoch = crate::rtc::wall_time().0;
    let expires_epoch = start_epoch.saturating_add(lease_secs as u64);
    configure(
        ip,
        mask,
        gateway,
        dns,
        server,
        STATE_BOUND,
        true,
        lease_secs as u64,
        lease_ticks,
        t1_deadline,
        t2_deadline,
        lease_deadline,
        start_epoch,
        expires_epoch,
    );
    set_lease_start_tick(now);
    s.state = STATE_BOUND;
    s.t1_deadline = t1_deadline;
    s.t2_deadline = t2_deadline;
    s.lease_deadline = lease_deadline;
    s.offered_ip = ip;
    s.offered_mask = mask;
    s.offered_gateway = gateway;
    s.offered_dns = dns;
    s.offered_server = server;
    s.offered_lease_secs = lease_secs;
    s.offered_t1_secs = t1_secs;
    s.offered_t2_secs = t2_secs;
    s.offer_valid = true;
    log_event(format_args!(
        "FORGEFRAME: m5b dhcp bound event={} xid=0x{:08x} ip={}.{}.{}.{} netmask={}.{}.{}.{} gateway={}.{}.{}.{} dns={}.{}.{}.{} server={}.{}.{}.{} lease-seconds={} lease-ticks={} t1-ticks={} t2-ticks={}",
        event, s.xid, ip[0], ip[1], ip[2], ip[3], mask[0], mask[1], mask[2], mask[3],
        gateway[0], gateway[1], gateway[2], gateway[3], dns[0], dns[1], dns[2], dns[3],
        server[0], server[1], server[2], server[3], lease_secs, lease_ticks, t1_ticks, t2_ticks
    ));
}

fn expire(s: &mut DhcpState, now: u64) {
    bump_dhcp_expired();
    log_event(format_args!(
        "FORGEFRAME: m5b dhcp expired xid=0x{:08x} now={} state=unconfigured",
        s.xid, now
    ));
    clear_config(STATE_UNCONFIGURED);
    s.state = STATE_UNCONFIGURED;
    s.offer_valid = false;
    s.t1_deadline = 0;
    s.t2_deadline = 0;
    s.lease_deadline = 0;
    s.next_retry = now.saturating_add(REACQUIRE_DELAY_TICKS);
}

fn fallback_to_static(s: &mut DhcpState, now: u64) {
    bump_dhcp_timeout();
    bump_dhcp_fallback();
    configure_fallback();
    s.state = STATE_FALLBACK;
    s.offer_valid = false;
    log_event(format_args!(
        "FORGEFRAME: m5b dhcp fallback ip=10.0.2.15 netmask=255.255.255.0 gateway=10.0.2.2 dns=10.0.2.3 reason=timeout ticks={} timeout-ticks={}",
        now, LEASE_TIMEOUT_TICKS
    ));
}

fn begin_discover(s: &mut DhcpState, now: u64) {
    clear_config(STATE_DISCOVERING);
    s.state = STATE_DISCOVERING;
    s.xid = random_u32();
    s.start_tick = now;
    s.offer_valid = false;
    s.next_retry = now;
    send_discover(s, now);
}

fn handle_offer(s: &mut DhcpState, options: LeaseOptions, yiaddr: [u8; 4], source_ip: [u8; 4]) {
    bump_dhcp_offer();
    if s.state != STATE_DISCOVERING {
        bump_dhcp_drop();
        return;
    }
    let Some(mask) = options.mask else {
        note_drop("missing-mask", 0);
        return;
    };
    let Some(gateway) = options.gateway else {
        note_drop("missing-router", 0);
        return;
    };
    let Some(dns) = options.dns else {
        note_drop("missing-dns", 0);
        return;
    };
    let Some(lease) = options.lease else {
        note_drop("missing-lease", 0);
        return;
    };
    let server = options.server.unwrap_or(source_ip);
    if yiaddr == [0; 4] || yiaddr == [255, 255, 255, 255] || !valid_mask(mask) {
        note_drop("bad-address", 0);
        return;
    }
    if lease_timing(lease, options.t1, options.t2).is_err() {
        note_drop("bad-lease", 0);
        return;
    }
    s.offer_valid = true;
    s.offered_ip = yiaddr;
    s.offered_mask = mask;
    s.offered_gateway = gateway;
    s.offered_dns = dns;
    s.offered_server = server;
    s.offered_lease_secs = lease;
    s.offered_t1_secs = options.t1;
    s.offered_t2_secs = options.t2;
    s.state = STATE_REQUESTING;
    set_config_state(STATE_REQUESTING);
    let now = timer::ticks();
    log_event(format_args!(
        "FORGEFRAME: m5b dhcp offer xid=0x{:08x} ip={}.{}.{}.{} server={}.{}.{}.{} lease-seconds={}",
        s.xid, yiaddr[0], yiaddr[1], yiaddr[2], yiaddr[3],
        server[0], server[1], server[2], server[3], lease
    ));
    send_selecting_request(s, now);
}

fn handle_ack(s: &mut DhcpState, options: LeaseOptions, yiaddr: [u8; 4], source_ip: [u8; 4]) {
    bump_dhcp_ack();
    let now = timer::ticks();
    match s.state {
        STATE_REQUESTING => {
            let Some(mask) = options.mask else {
                note_drop("missing-mask", 0);
                return;
            };
            let Some(gateway) = options.gateway else {
                note_drop("missing-router", 0);
                return;
            };
            let Some(dns) = options.dns else {
                note_drop("missing-dns", 0);
                return;
            };
            let Some(lease) = options.lease else {
                note_drop("missing-lease", 0);
                return;
            };
            if yiaddr != s.offered_ip || yiaddr == [0; 4] || !valid_mask(mask) {
                note_drop("bad-address", 0);
                return;
            }
            let server = options.server.unwrap_or(s.offered_server);
            if lease_timing(lease, options.t1, options.t2).is_err() {
                note_drop("bad-lease", 0);
                return;
            }
            apply_lease(
                s, yiaddr, mask, gateway, dns, server, lease, options.t1, options.t2, now, "ack",
            );
        }
        STATE_RENEWING => {
            let lease = options.lease.unwrap_or(s.offered_lease_secs);
            let mask = options.mask.unwrap_or(s.offered_mask);
            let gateway = options.gateway.unwrap_or(s.offered_gateway);
            let dns = options.dns.unwrap_or(s.offered_dns);
            let server = options.server.unwrap_or(s.offered_server);
            let ip = if yiaddr == [0; 4] { local_ip() } else { yiaddr };
            if ip == [0; 4] || !valid_mask(mask) || lease_timing(lease, options.t1, options.t2).is_err() {
                note_drop("bad-lease", 0);
                return;
            }
            let _ = source_ip;
            apply_lease(
                s, ip, mask, gateway, dns, server, lease, options.t1, options.t2, now, "renew-ack",
            );
        }
        STATE_REBINDING => {
            let lease = options.lease.unwrap_or(s.offered_lease_secs);
            let mask = options.mask.unwrap_or(s.offered_mask);
            let gateway = options.gateway.unwrap_or(s.offered_gateway);
            let dns = options.dns.unwrap_or(s.offered_dns);
            let server = options.server.unwrap_or(s.offered_server);
            let ip = if yiaddr == [0; 4] { local_ip() } else { yiaddr };
            if ip == [0; 4] || !valid_mask(mask) || lease_timing(lease, options.t1, options.t2).is_err() {
                note_drop("bad-lease", 0);
                return;
            }
            apply_lease(
                s, ip, mask, gateway, dns, server, lease, options.t1, options.t2, now, "rebind-ack",
            );
        }
        _ => {
            bump_dhcp_drop();
        }
    }
}

/// Handle one DHCP reply received on UDP port 68. `source_port` must be 67.
pub fn handle(source_ip: [u8; 4], source_port: u16, packet: &[u8]) {
    let s = state();
    bump_dhcp_rx();
    if !s.enabled {
        return;
    }
    if source_port != DHCP_SERVER_PORT {
        note_drop("wrong-source-port", packet.len());
        return;
    }
    if s.state == STATE_FALLBACK || s.state == STATE_UNCONFIGURED {
        bump_dhcp_drop();
        return;
    }
    if packet.len() > MAX_DHCP_BYTES {
        note_drop("oversize", packet.len());
        return;
    }
    if packet.len() < 240 {
        note_drop("truncated-options", packet.len());
        return;
    }
    if packet[0] != 2 || packet[1] != 1 || packet[2] != 6 {
        note_drop("bad-bootp-header", packet.len());
        return;
    }
    let xid = u32::from_be_bytes([packet[4], packet[5], packet[6], packet[7]]);
    if xid != s.xid {
        bump_dhcp_bad_xid();
        note_drop("wrong-xid", packet.len());
        return;
    }
    let mac = crate::virtio_net::mac();
    if packet[28..34] != mac {
        bump_dhcp_bad_mac();
        note_drop("wrong-mac", packet.len());
        return;
    }
    let options = match parse_options(packet) {
        Ok(options) => options,
        Err(reason) => {
            note_drop(reason, packet.len());
            return;
        }
    };
    let mut yiaddr = [0u8; 4];
    yiaddr.copy_from_slice(&packet[16..20]);
    let msg_type = options.msg_type.unwrap_or(0);
    // Message type validity was checked while parsing; handle offer/ack/nak.
    match msg_type {
        MSG_OFFER => handle_offer(s, options, yiaddr, source_ip),
        MSG_ACK => handle_ack(s, options, yiaddr, source_ip),
        MSG_NAK => {
            bump_dhcp_nak();
            log_event(format_args!(
                "FORGEFRAME: m5b dhcp nak xid=0x{:08x} action=restart-discovery",
                s.xid
            ));
            let now = timer::ticks();
            clear_config(STATE_UNCONFIGURED);
            s.state = STATE_UNCONFIGURED;
            s.offer_valid = false;
            s.next_retry = now;
            begin_discover(s, now);
        }
        _ => note_drop("bad-type", packet.len()),
    }
}

/// Advance retransmission, renewal, rebinding and expiry deadlines. Runs from
/// `net::poll()` in scheduler/syscall context with IF=0.
pub fn tick(now: u64) {
    // Drain replies delivered to UDP port 68 before running the state machine.
    // The receive buffer covers the full UDP queue bound so an oversize DHCP
    // datagram reaches `handle` and is counted as oversize rather than being
    // silently truncated to the DHCP protocol bound.
    let mut buffer = [0u8; udp::MAX_DATAGRAM_BYTES];
    let mut drained = 0usize;
    while drained < 8 {
        let Some(received) = udp::take(DHCP_CLIENT_PORT, &mut buffer) else {
            break;
        };
        handle(received.src_ip, received.src_port, &buffer[..received.len]);
        drained += 1;
    }
    let s = state();
    if !s.enabled {
        return;
    }
    match s.state {
        STATE_DISCOVERING | STATE_REQUESTING => {
            if now >= s.start_tick.saturating_add(LEASE_TIMEOUT_TICKS) {
                fallback_to_static(s, now);
                return;
            }
            if now >= s.next_retry {
                if s.state == STATE_DISCOVERING {
                    send_discover(s, now);
                } else {
                    send_selecting_request(s, now);
                }
            }
        }
        STATE_UNCONFIGURED => {
            if now >= s.next_retry {
                begin_discover(s, now);
            }
        }
        STATE_BOUND => {
            if now >= s.lease_deadline {
                expire(s, now);
            } else if now >= s.t1_deadline {
                s.state = STATE_RENEWING;
                set_config_state(STATE_RENEWING);
                s.xid = random_u32();
                bump_dhcp_renewal();
                log_event(format_args!(
                    "FORGEFRAME: m5b dhcp renew xid=0x{:08x} t1-deadline={} lease-deadline={}",
                    s.xid, s.t1_deadline, s.lease_deadline
                ));
                send_renew_request(s, now, false);
            }
        }
        STATE_RENEWING => {
            if now >= s.lease_deadline {
                expire(s, now);
            } else if now >= s.t2_deadline {
                s.state = STATE_REBINDING;
                set_config_state(STATE_REBINDING);
                s.xid = random_u32();
                bump_dhcp_rebind();
                log_event(format_args!(
                    "FORGEFRAME: m5b dhcp rebind xid=0x{:08x} t2-deadline={} lease-deadline={}",
                    s.xid, s.t2_deadline, s.lease_deadline
                ));
                send_renew_request(s, now, true);
            } else if now >= s.next_retry {
                send_renew_request(s, now, false);
            }
        }
        STATE_REBINDING => {
            if now >= s.lease_deadline {
                expire(s, now);
            } else if now >= s.next_retry {
                send_renew_request(s, now, true);
            }
        }
        _ => {}
    }
}

/// Earliest DHCP deadline for the scheduler's one-shot idle timer.
pub fn next_deadline() -> Option<u64> {
    let s = state();
    if !s.enabled {
        return None;
    }
    match s.state {
        STATE_DISCOVERING | STATE_REQUESTING => {
            let timeout = s.start_tick.saturating_add(LEASE_TIMEOUT_TICKS);
            Some(timeout.min(s.next_retry))
        }
        STATE_UNCONFIGURED => Some(s.next_retry),
        STATE_BOUND => Some(s.t1_deadline),
        STATE_RENEWING => Some(s.t2_deadline.min(s.next_retry).min(s.lease_deadline)),
        STATE_REBINDING => Some(s.next_retry.min(s.lease_deadline)),
        _ => None,
    }
}

#[allow(dead_code)]
pub fn active_state() -> u64 {
    state().state
}

#[allow(dead_code)]
pub fn drop_log_count() -> u64 {
    LOG_LINES.load(Ordering::Relaxed)
}
