//! Forgeframe M5B-2 `/disk/bin/nslookup`.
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

fn reason(code: i64) -> &'static [u8] {
    match code {
        sys::E_NET_NO_LINK => b"link is down",
        sys::E_NET_TIMEOUT => b"timed out",
        sys::E_NET_UNREACHABLE => b"server unreachable",
        sys::E_NET_UNCONFIGURED => b"network is not configured",
        sys::E_NET_BAD_NAME => b"bad name",
        sys::E_NET_NO_DATA => b"no address records",
        sys::E_NET_DNS_FAILURE => b"server failure",
        sys::E_NET_DNS_SEND => b"could not send query",
        _ => b"lookup failed",
    }
}

#[no_mangle]
pub extern "C" fn user_main(args_ptr: u64, argc_hint: u64) -> ! {
    // SAFETY: SYS_SPAWN supplies the fixed read-only argument page.
    let parsed = match unsafe { args::Args::new(args_ptr, argc_hint) } {
        Ok(parsed) => parsed,
        Err(_) => sys::exit(90),
    };
    let Some(name) = parsed.get(1) else {
        net_tools::puts(b"Usage: nslookup <name>\r\n");
        sys::exit(1);
    };
    if parsed.len() > 2 || name.is_empty() || name.len() > 253 {
        net_tools::puts(b"Usage: nslookup <name>\r\n");
        sys::exit(1);
    }
    let mut net = sys::NetInfo::ZERO;
    if sys::net_info(&mut net) != 0 {
        net_tools::puts(b"nslookup: cannot read network information\r\n");
        sys::exit(1);
    }
    net_tools::puts(b"Server:  forgeframe-dns\r\n");
    net_tools::puts(b"Address:  ");
    if net.dns != 0 {
        net_tools::put_ip_packed(net.dns);
    } else {
        net_tools::puts(b"(none)");
    }
    net_tools::crlf();
    net_tools::crlf();
    if let Some(ip) = net_tools::parse_ipv4(name) {
        net_tools::puts(b"Name:    ");
        net_tools::puts(name);
        net_tools::crlf();
        net_tools::puts(b"Address:  ");
        net_tools::put_ip(ip);
        net_tools::crlf();
        sys::exit(0);
    }
    let mut out = [0u8; 16];
    let result = sys::dns_resolve(name, &mut out, 300);
    if result <= 0 {
        net_tools::puts(b"nslookup: ");
        net_tools::puts(name);
        net_tools::puts(b": ");
        net_tools::puts(reason(result));
        net_tools::puts(b" (error ");
        net_tools::put_i64(result);
        net_tools::puts(b")\r\n");
        sys::exit(1);
    }
    net_tools::puts(b"Name:    ");
    net_tools::puts(name);
    net_tools::crlf();
    let count = result as usize;
    let mut index = 0usize;
    while index < count && index < 4 {
        let mut ip = [0u8; 4];
        ip.copy_from_slice(&out[index * 4..index * 4 + 4]);
        net_tools::puts(b"Address:  ");
        net_tools::put_ip(ip);
        net_tools::crlf();
        index += 1;
    }
    sys::exit(0);
}
