//! Forgeframe M5B-2 `/disk/bin/ping`.
#![no_std]
#![no_main]

#[path = "args.rs"]
mod args;
#[path = "sys.rs"]
mod sys;
#[path = "net_tools.rs"]
mod net_tools;

use core::arch::global_asm;

global_asm!(
    r#"
    .section .text._start, "ax"
    .global _start
_start:
    jmp user_main
    "#
);

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo<'_>) -> ! {
    sys::exit(99)
}

const PAYLOAD_BYTES: u64 = 32;
const INTERVAL_TICKS: u64 = 100;
const REPLY_TTL: u64 = 64;

fn usage() -> ! {
    net_tools::puts(b"Usage: ping [-n count] [-t] <host|address>\r\n");
    sys::exit(1);
}

#[no_mangle]
pub extern "C" fn user_main(args_ptr: u64, argc_hint: u64) -> ! {
    // SAFETY: SYS_SPAWN supplies the fixed read-only argument page.
    let parsed = match unsafe { args::Args::new(args_ptr, argc_hint) } {
        Ok(parsed) => parsed,
        Err(_) => sys::exit(90),
    };
    let mut count: u64 = 4;
    let mut continuous = false;
    let mut host: Option<&'static [u8]> = None;
    let mut index = 1usize;
    while index < parsed.len() {
        let Some(argument) = parsed.get(index) else {
            break;
        };
        if argument == b"-t" {
            continuous = true;
        } else if argument == b"-n" {
            index += 1;
            let Some(value) = parsed.get(index) else {
                usage();
            };
            match net_tools::parse_u64(value) {
                Some(parsed_count) if parsed_count >= 1 && parsed_count <= 1000 => {
                    count = parsed_count;
                }
                _ => usage(),
            }
        } else if argument.len() > 0 && argument[0] == b'-' {
            usage();
        } else if host.is_some() {
            usage();
        } else {
            host = Some(argument);
        }
        index += 1;
    }
    let Some(host) = host else {
        usage();
    };
    if host.is_empty() || host.len() > 253 {
        usage();
    }
    let mut net = sys::NetInfo::ZERO;
    if sys::net_info(&mut net) != 0 {
        net_tools::puts(b"ping: cannot read network information\r\n");
        sys::exit(1);
    }
    if net.link == 0 {
        net_tools::puts(b"ping: network link is down\r\n");
        sys::exit(1);
    }
    if net.ipv4 == 0 {
        net_tools::puts(b"ping: no IPv4 configuration\r\n");
        sys::exit(1);
    }
    let destination = if let Some(ip) = net_tools::parse_ipv4(host) {
        ip
    } else {
        let mut out = [0u8; 16];
        let result = sys::dns_resolve(host, &mut out, 300);
        if result <= 0 {
            net_tools::puts(b"ping: could not resolve ");
            net_tools::puts(host);
            net_tools::puts(b" (error ");
            net_tools::put_i64(result);
            net_tools::puts(b")\r\n");
            sys::exit(1);
        }
        [out[0], out[1], out[2], out[3]]
    };
    net_tools::crlf();
    net_tools::puts(b"Pinging ");
    net_tools::puts(host);
    net_tools::puts(b" with 32 bytes of data:\r\n");
    let mut sent: u64 = 0;
    let mut received: u64 = 0;
    let mut min_ticks: u64 = u64::MAX;
    let mut max_ticks: u64 = 0;
    let mut total_ticks: u64 = 0;
    loop {
        if !continuous && sent >= count {
            break;
        }
        let result = sys::icmp_echo(destination, PAYLOAD_BYTES, INTERVAL_TICKS);
        sent += 1;
        let sleep_ticks;
        if result >= 0 {
            received += 1;
            let rtt_ticks = result as u64;
            total_ticks = total_ticks.saturating_add(rtt_ticks);
            if rtt_ticks < min_ticks {
                min_ticks = rtt_ticks;
            }
            if rtt_ticks > max_ticks {
                max_ticks = rtt_ticks;
            }
            net_tools::puts(b"Reply from ");
            net_tools::put_ip(destination);
            net_tools::puts(b": bytes=32 time=");
            net_tools::put_dec(rtt_ticks.saturating_mul(10));
            net_tools::puts(b"ms TTL=");
            net_tools::put_dec(REPLY_TTL);
            net_tools::crlf();
            sleep_ticks = INTERVAL_TICKS.saturating_sub(rtt_ticks.min(INTERVAL_TICKS));
        } else {
            net_tools::puts(b"Request timed out.\r\n");
            // The failed echo already waited its full one-second timeout.
            sleep_ticks = 0;
        }
        if !continuous && sent >= count {
            break;
        }
        if sleep_ticks > 0 {
            sys::sleep_ticks(sleep_ticks);
        }
    }
    let lost = sent - received;
    let loss_percent = if sent > 0 { lost * 100 / sent } else { 0 };
    let min_ms = if received > 0 { min_ticks.saturating_mul(10) } else { 0 };
    let max_ms = if received > 0 { max_ticks.saturating_mul(10) } else { 0 };
    let avg_ms = if received > 0 {
        (total_ticks / received).saturating_mul(10)
    } else {
        0
    };
    net_tools::crlf();
    net_tools::puts(b"Ping statistics for ");
    net_tools::put_ip(destination);
    net_tools::puts(b":\r\n");
    net_tools::puts(b"    Packets: Sent = ");
    net_tools::put_dec(sent);
    net_tools::puts(b", Received = ");
    net_tools::put_dec(received);
    net_tools::puts(b", Lost = ");
    net_tools::put_dec(lost);
    net_tools::puts(b" (");
    net_tools::put_dec(loss_percent);
    net_tools::puts(b"% loss),\r\n");
    net_tools::puts(b"Approximate round trip times in milli-seconds:\r\n");
    net_tools::puts(b"    Minimum = ");
    net_tools::put_dec(min_ms);
    net_tools::puts(b"ms, Maximum = ");
    net_tools::put_dec(max_ms);
    net_tools::puts(b"ms, Average = ");
    net_tools::put_dec(avg_ms);
    net_tools::puts(b"ms\r\n");
    sys::exit(0);
}
