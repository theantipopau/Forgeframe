//! Forgeframe Milestone 5B gate scheduler probe and sysinfo snapshot.
//!
//! Case 0 runs in user mode while the host floods the virtio-net RX path: it
//! stays runnable for a fixed number of timer ticks, yields so the scheduler
//! loop runs its bounded frame processing, and exits 0. Case 1 reads the
//! network counters from SYS_SYSINFO once and prints them for the host check.

#![no_std]
#![no_main]

#[path = "sys.rs"]
mod sys;

use core::arch::global_asm;

const BUSY_TICKS: u64 = 250;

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
        let end = (offset + 200).min(bytes.len());
        let result = sys::write(1, &bytes[offset..end]);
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
    while value != 0 && count < 20 {
        digits[count] = b'0' + (value % 10) as u8;
        value /= 10;
        count += 1;
    }
    while count != 0 {
        count -= 1;
        put(&[digits[count]]);
    }
}

fn sysinfo() -> sys::SysInfo {
    let mut info = sys::SysInfo::ZERO;
    let result = sys::sysinfo_raw(
        &mut info,
        core::mem::size_of::<sys::SysInfo>() as u64,
    );
    if result <= 0 {
        put(b"FORGEFRAME: m5b user sysinfo-failed ret=");
        put_u64(result as u64);
        put(b"\n");
        sys::exit(2);
    }
    info
}

fn ticks() -> u64 {
    sysinfo().ticks
}

fn print_sysinfo() {
    let info = sysinfo();
    put(b"FORGEFRAME: m5b user sysinfo net-rx-frames=");
    put_u64(info.net_rx_frames);
    put(b" net-tx-frames=");
    put_u64(info.net_tx_frames);
    put(b" net-rx-dropped=");
    put_u64(info.net_rx_dropped);
    put(b" net-bad-checksum=");
    put_u64(info.net_bad_checksum);
    put(b" net-malformed=");
    put_u64(info.net_malformed);
    put(b" net-arp-requests=");
    put_u64(info.net_arp_requests);
    put(b" net-arp-replies=");
    put_u64(info.net_arp_replies);
    put(b" net-arp-cache-hits=");
    put_u64(info.net_arp_cache_hits);
    put(b" net-arp-cache-misses=");
    put_u64(info.net_arp_cache_misses);
    put(b" net-arp-expired=");
    put_u64(info.net_arp_expired);
    put(b" net-fragments-refused=");
    put_u64(info.net_fragments_refused);
    put(b"\n");
}

#[no_mangle]
pub extern "C" fn user_main(case: u64) -> ! {
    if case == 1 {
        print_sysinfo();
        sys::exit(0);
    }
    let start = ticks();
    let mut iterations = 0u64;
    let done = loop {
        let now = ticks();
        if now == u64::MAX {
            break false;
        }
        if now.saturating_sub(start) >= BUSY_TICKS {
            break true;
        }
        // Stay in user mode for a while so timer preemption drives the
        // scheduler, then yield once per round so the scheduler loop drains
        // its bounded network batch.
        for _ in 0..20_000 {
            core::hint::spin_loop();
        }
        iterations += 1;
        let _ = sys::yield_now();
    };
    put(b"FORGEFRAME: m5b user busy done ticks=");
    put_u64(ticks().saturating_sub(start));
    put(b" iterations=");
    put_u64(iterations);
    put(b" pass=");
    put(if done { b"yes\n" } else { b"no\n" });
    sys::exit(if done { 0 } else { 1 })
}
