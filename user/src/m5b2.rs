//! Forgeframe M5B-2 gate user probe: network syscalls and sysinfo fields.
//!
//! Case 1 (online): net_info validation and snapshot, icmp_echo to the
//! gateway, timeout error, real dns_resolve through the QEMU resolver and
//! pointer/argument error contracts. Case 2: print the network fields from
//! SYS_SYSINFO together with the syscall 38 snapshot for the host to compare.
//! Case 0 is the flood scheduler probe reusing m5b-busy.
#![no_std]
#![no_main]

#[path = "sys.rs"]
mod sys;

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

fn put(bytes: &[u8]) {
    let mut offset = 0usize;
    while offset < bytes.len() {
        let result = sys::write(1, &bytes[offset..]);
        if result <= 0 {
            return;
        }
        offset += result as usize;
    }
}

fn put_u64(mut value: u64) {
    let mut digits = [0u8; 20];
    let mut count = 0usize;
    if value == 0 {
        put(b"0");
        return;
    }
    while value != 0 {
        digits[count] = b'0' + (value % 10) as u8;
        value /= 10;
        count += 1;
    }
    while count != 0 {
        count -= 1;
        put(&[digits[count]]);
    }
}

fn put_i64(value: i64) {
    if value < 0 {
        put(b"-");
        put_u64(value.unsigned_abs());
    } else {
        put_u64(value as u64);
    }
}

fn put_hex32(value: u32) {
    let digits = b"0123456789abcdef";
    let mut shift = 28i32;
    while shift >= 0 {
        let nibble = ((value >> shift) & 0x0f) as usize;
        put(&[digits[nibble]]);
        shift -= 4;
    }
}

fn put_ip(packed: u64) {
    put_u64((packed >> 24) & 0xff);
    put(b".");
    put_u64((packed >> 16) & 0xff);
    put(b".");
    put_u64((packed >> 8) & 0xff);
    put(b".");
    put_u64(packed & 0xff);
}

fn put_ip_bytes(ip: [u8; 4]) {
    put_u64(ip[0] as u64);
    put(b".");
    put_u64(ip[1] as u64);
    put(b".");
    put_u64(ip[2] as u64);
    put(b".");
    put_u64(ip[3] as u64);
}

fn sysinfo() -> sys::SysInfo {
    let mut info = sys::SysInfo::ZERO;
    let result = sys::sysinfo_raw(&mut info, core::mem::size_of::<sys::SysInfo>() as u64);
    if result <= 0 {
        put(b"FORGEFRAME: m5b2 user sysinfo-failed ret=");
        put_i64(result);
        put(b"\n");
        sys::exit(2);
    }
    info
}

fn print_snapshot() {
    let info = sysinfo();
    let mut net = sys::NetInfo::ZERO;
    let net_ret = sys::net_info(&mut net);
    put(b"FORGEFRAME: m5b2 user sysinfo link=");
    put_u64(info.net_link_up);
    put(b" state=");
    put_u64(info.net_config_state);
    put(b" ipv4=");
    put_ip(info.net_ipv4);
    put(b" netmask=");
    put_ip(info.net_netmask);
    put(b" gateway=");
    put_ip(info.net_gateway);
    put(b" dns=");
    put_ip(info.net_dns);
    put(b" dhcp-server=");
    put_ip(info.net_dhcp_server);
    put(b" lease-seconds=");
    put_u64(info.net_lease_seconds);
    put(b" lease-remaining-ticks=");
    put_u64(info.net_lease_remaining_ticks);
    put(b" dhcp-enabled=");
    put_u64(info.net_dhcp_enabled);
    put(b" net-info-ret=");
    put_i64(net_ret);
    if net_ret == 0 {
        put(b" net-info-ipv4=");
        put_ip(net.ipv4);
        put(b" net-info-mask=");
        put_ip(net.netmask);
        put(b" net-info-gateway=");
        put_ip(net.gateway);
        put(b" net-info-dns=");
        put_ip(net.dns);
        put(b" net-info-lease=");
        put_u64(net.lease_seconds);
        put(b" net-info-remaining=");
        put_u64(net.lease_remaining_ticks);
        put(b" net-info-state=");
        put_u64(net.state);
    }
    put(b"\n");
}

fn online_case() {
    let mut net = sys::NetInfo::ZERO;
    let net_ret = sys::net_info(&mut net);
    put(b"FORGEFRAME: m5b2 user net_info ret=");
    put_i64(net_ret);
    if net_ret == 0 {
        put(b" link=");
        put_u64(net.link);
        put(b" state=");
        put_u64(net.state);
        put(b" ipv4=");
        put_ip(net.ipv4);
        put(b" netmask=");
        put_ip(net.netmask);
        put(b" gateway=");
        put_ip(net.gateway);
        put(b" dns=");
        put_ip(net.dns);
        put(b" lease=");
        put_u64(net.lease_seconds);
        put(b" remaining=");
        put_u64(net.lease_remaining_ticks);
        put(b" dhcp=");
        put_u64(net.dhcp_enabled);
    }
    put(b"\n");
    let bad_len = sys::net_info_raw(&mut net as *mut sys::NetInfo as u64, 8);
    let bad_ptr = sys::net_info_raw(0x10, core::mem::size_of::<sys::NetInfo>() as u64);
    put(b"FORGEFRAME: m5b2 user net_info_errors short=");
    put_i64(bad_len);
    put(b" badptr=");
    put_i64(bad_ptr);
    put(b"\n");

    // Packed gateway 10.0.2.2 = 0x0a000202.
    let rtt = sys::icmp_echo_raw(0x0a00_0202, 32, 400);
    put(b"FORGEFRAME: m5b2 user icmp_echo ret=");
    put_i64(rtt);
    put(b"\n");
    let echo_bad_payload = sys::icmp_echo_raw(0x0a00_0202, 1401, 400);
    let echo_bad_timeout = sys::icmp_echo_raw(0x0a00_0202, 32, 0);
    let echo_bad_addr = sys::icmp_echo_raw(0x1_0000_0000, 32, 400);
    let echo_timeout = sys::icmp_echo_raw(0x0a00_02fe, 32, 80);
    put(b"FORGEFRAME: m5b2 user icmp_errors payload=");
    put_i64(echo_bad_payload);
    put(b" timeout=");
    put_i64(echo_bad_timeout);
    put(b" addr=");
    put_i64(echo_bad_addr);
    put(b" dead=");
    put_i64(echo_timeout);
    put(b"\n");

    let name = b"example.com";
    let mut out = [0u8; 16];
    let count = sys::dns_resolve(name, &mut out, 800);
    put(b"FORGEFRAME: m5b2 user dns_resolve ret=");
    put_i64(count);
    if count > 0 {
        let mut index = 0usize;
        while index < count as usize && index < 4 {
            put(b" addr");
            put_u64(index as u64);
            put(b"=");
            put_ip_bytes([out[index * 4], out[index * 4 + 1], out[index * 4 + 2], out[index * 4 + 3]]);
            index += 1;
        }
    }
    put(b"\n");
    let dns_zero = sys::dns_resolve_raw(name.as_ptr() as u64, 0, out.as_mut_ptr() as u64, 200);
    let dns_bad_name_ptr = sys::dns_resolve_raw(0x10, 4, out.as_mut_ptr() as u64, 200);
    let dns_bad_out_ptr = sys::dns_resolve_raw(name.as_ptr() as u64, name.len() as u64, 0x10, 200);
    let invalid_name = b"bad name!";
    let dns_bad_name = sys::dns_resolve(invalid_name, &mut out, 200);
    put(b"FORGEFRAME: m5b2 user dns_errors zero=");
    put_i64(dns_zero);
    put(b" bad-name-ptr=");
    put_i64(dns_bad_name_ptr);
    put(b" bad-out-ptr=");
    put_i64(dns_bad_out_ptr);
    put(b" bad-name=");
    put_i64(dns_bad_name);
    put(b"\n");
    let mut name_big = [b'a'; 254];
    name_big[0] = b'a';
    let dns_too_long = sys::dns_resolve(&name_big, &mut out, 200);
    put(b"FORGEFRAME: m5b2 user dns_too_long ret=");
    put_i64(dns_too_long);
    put(b"\n");
    let _ = put_hex32 as fn(u32);
}

#[no_mangle]
pub extern "C" fn user_main(case: u64, _unused: u64) -> ! {
    if case == 2 {
        print_snapshot();
        sys::exit(0);
    }
    online_case();
    print_snapshot();
    sys::exit(0);
}
