//! Forgeframe M5B-2 `/disk/bin/ipconfig` and `ipconfig /all`.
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

fn label(text: &[u8]) {
    net_tools::puts(b"   ");
    net_tools::puts(text);
    net_tools::puts(b" : ");
}

fn main_impl(all: bool) -> ! {
    let mut info = sys::SysInfo::ZERO;
    let info_result = sys::sysinfo_raw(&mut info, core::mem::size_of::<sys::SysInfo>() as u64);
    let mut net = sys::NetInfo::ZERO;
    let net_result = sys::net_info(&mut net);
    if info_result <= 0 || net_result != 0 {
        net_tools::puts(b"ipconfig: cannot read configuration\r\n");
        sys::exit(1);
    }
    net_tools::puts(b"\r\nForgeframe IP Configuration\r\n\r\n");
    if all {
        net_tools::puts(b"   Host Name . . . . . . . . . . . . : ");
        net_tools::puts(net_tools::HOSTNAME);
        net_tools::crlf();
        net_tools::puts(b"   Primary Dns Suffix  . . . . . . . :\r\n");
        net_tools::puts(b"   Node Type . . . . . . . . . . . . : Hybrid\r\n");
        net_tools::puts(b"   IP Routing Enabled. . . . . . . . : No\r\n");
        net_tools::puts(b"   WINS Proxy Enabled. . . . . . . . : No\r\n\r\n");
    }
    net_tools::puts(b"Ethernet adapter Forgeframe Ethernet:\r\n\r\n");
    if net.link == 0 || net.ipv4 == 0 {
        net_tools::puts(b"   Media State . . . . . . . . . . . : Media disconnected\r\n");
        if all {
            net_tools::puts(b"   Description . . . . . . . . . . . : Forgeframe virtual Ethernet\r\n");
            label(b"Physical Address. . . . . . . . .");
            net_tools::put_mac(net.mac);
            net_tools::crlf();
            net_tools::puts(b"   DHCP Enabled. . . . . . . . . . . : ");
            net_tools::puts(if net.dhcp_enabled != 0 { b"Yes" } else { b"No" });
            net_tools::crlf();
            net_tools::puts(b"   DHCP Server . . . . . . . . . . . : (none)\r\n");
            net_tools::puts(b"   DNS Servers . . . . . . . . . . . : (none)\r\n");
        }
        sys::exit(0);
    }
    net_tools::puts(b"   Connection-specific DNS Suffix  . :\r\n");
    if all {
        net_tools::puts(b"   Description . . . . . . . . . . . : Forgeframe virtual Ethernet\r\n");
        label(b"Physical Address. . . . . . . . .");
        net_tools::put_mac(net.mac);
        net_tools::crlf();
        net_tools::puts(b"   DHCP Enabled. . . . . . . . . . . : ");
        net_tools::puts(if net.dhcp_enabled != 0 { b"Yes" } else { b"No" });
        net_tools::crlf();
    }
    net_tools::puts(b"   IPv4 Address. . . . . . . . . . . : ");
    net_tools::put_ip_packed(net.ipv4);
    if all {
        net_tools::puts(b"(Preferred)");
    }
    net_tools::crlf();
    label(b"Subnet Mask . . . . . . . . . . .");
    net_tools::put_ip_packed(net.netmask);
    net_tools::crlf();
    if all {
        if net.dhcp_enabled != 0 && net.lease_start_epoch != 0 {
            net_tools::puts(b"   Lease Obtained. . . . . . . . . . : ");
            net_tools::put_epoch(net.lease_start_epoch, info.timezone_offset_minutes);
            net_tools::crlf();
            net_tools::puts(b"   Lease Expires . . . . . . . . . . : ");
            net_tools::put_epoch(net.lease_expires_epoch, info.timezone_offset_minutes);
            net_tools::crlf();
        } else {
            net_tools::puts(b"   Lease Obtained. . . . . . . . . . : (none)\r\n");
            net_tools::puts(b"   Lease Expires . . . . . . . . . . : (none)\r\n");
        }
    }
    label(b"Default Gateway . . . . . . . . .");
    if net.gateway != 0 {
        net_tools::put_ip_packed(net.gateway);
    } else {
        net_tools::puts(b"(none)");
    }
    net_tools::crlf();
    if all {
        label(b"DHCP Server . . . . . . . . . . .");
        if net.dhcp_server != 0 {
            net_tools::put_ip_packed(net.dhcp_server);
        } else {
            net_tools::puts(b"(none)");
        }
        net_tools::crlf();
        label(b"DNS Servers . . . . . . . . . . .");
        if net.dns != 0 {
            net_tools::put_ip_packed(net.dns);
        } else {
            net_tools::puts(b"(none)");
        }
        net_tools::crlf();
    }
    sys::exit(0);
}

#[no_mangle]
pub extern "C" fn user_main(args_ptr: u64, argc_hint: u64) -> ! {
    // SAFETY: SYS_SPAWN supplies the fixed read-only argument page.
    let parsed = match unsafe { args::Args::new(args_ptr, argc_hint) } {
        Ok(parsed) => parsed,
        Err(_) => sys::exit(90),
    };
    let all = match parsed.len() {
        1 => false,
        2 => match parsed.get(1) {
            Some(argument) if net_tools::equals_ignore_case(argument, b"/all") => true,
            _ => {
                net_tools::puts(b"Usage: ipconfig [/all]\r\n");
                sys::exit(1);
            }
        },
        _ => {
            net_tools::puts(b"Usage: ipconfig [/all]\r\n");
            sys::exit(1);
        }
    };
    main_impl(all);
}
