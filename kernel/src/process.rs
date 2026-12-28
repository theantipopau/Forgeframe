//! Milestone 2B/2C: isolated ring-3 processes loaded from static ELF64 files.
//!
//! This module owns the single ELF loading path, the legacy synchronous runner
//! used by the M2A/M2B gates, the user-copy helpers and syscall dispatch. M2C
//! adds the scheduler in `sched.rs`, which creates every live process through
//! [`create_process_image`] and uses the per-slot guarded kernel stacks below.
//! Each process gets a fresh
//! page-table root that shares the kernel higher half (supervisor-only) and maps
//! only the validated `PT_LOAD` segments of one embedded static ELF64 image,
//! plus:
//!
//! | virtual range | bytes | mapping |
//! | --- | --- | --- |
//! | ELF `PT_LOAD` pages | <= 512 KiB | per segment: R, RX, or RW; user |
//! | `0x0000_0000_007f_0000..0x0000_0000_0080_0000` | 64 KiB user stack | RW NX, user |
//! | `0x0000_0000_007e_f000..0x0000_0000_007f_0000` | 4 KiB user stack guard | never mapped |
//! | `0xffff_ff00_0000_0000..0xffff_ff00_0000_1000` | 4 KiB process stack guard | never mapped |
//! | `0xffff_ff00_0000_1000..0xffff_ff00_0000_5000` | 16 KiB process kernel stack | RW NX, supervisor |
//!
//! The embedded images are built as static, non-PIE ELF64 executables at
//! `0x400000`: `build/user/hello.elf` for the normal-boot hello and
//! `build/user/user.elf` for the test cases. [`crate::elf`] is the only code
//! that reads raw ELF bytes; it validates the whole file before the process
//! allocates a page table or frame. Every mapped user and page-table frame is
//! zeroed before mapping; teardown frees frames without zeroing them again.
//!
//! # Ring 3 boundary
//!
//! GDT order: null, kernel code 0x08, kernel data 0x10, user data 0x18, user
//! code 0x20, TSS 0x28. SYSRET loads SS = STAR[63:48]+8 and CS =
//! STAR[63:48]+16, so the user descriptors are in that order and
//! `IA32_STAR = 0x0010_0008_0000_0000` (kernel CS 0x08, user base 0x10):
//!
//! * `IA32_STAR[47:32] = 0x08` -> SYSCALL loads CS=0x08, SS=0x10.
//! * `IA32_STAR[63:48] = 0x10` -> SYSRET loads SS=0x18|3 (0x1b) and CS=0x20|3
//!   (0x23).
//! * `IA32_LSTAR` is the physical address of `forgeframe_syscall_entry`.
//! * `IA32_FMASK = 0x0004_0700` clears IF (bit 9), DF (bit 10), TF (bit 8) and
//!   AC (bit 18) on every SYSCALL entry.
//!
//! The entry stub `swapgs`s to the current process's `SyscallState` and saves
//! the user RSP at `gs:0` before loading that process's kernel RSP from `gs:8`;
//! no global holds a saved user RSP. Before every ring-3 launch the scheduler
//! loads `IA32_GS_BASE=0` and `IA32_KERNEL_GS_BASE=&pcb.syscall_state`, so a
//! switch can never mix two processes' stacks. Interrupts are never enabled
//! inside a SYSCALL: `IA32_FMASK` clears IF on entry and every handler keeps it
//! clear. The next ring-3 entry restores IF=1 from the process's saved RFLAGS;
//! the idle loop enables IF only around `hlt`.
//!
//! Before SYSRET the dispatcher checks that the saved return RIP in RCX is
//! canonical and below [`paging::USER_ADDRESS_LIMIT`]. If not, it never executes
//! SYSRET: it prints the refusal, kills the process, and returns to the kernel.
//! Intel defines SYSRET with a non-canonical RCX as #GP in ring 0, which would
//! fault the kernel instead of returning to ring 3.
//!
//! # Fault containment and teardown
//!
//! A ring-3 fault runs on TSS.rsp0 (the process kernel stack). The exception
//! dispatcher recognises saved CS RPL 3, prints the fault kind, address and pid,
//! records the kill reason, and handles the process. A legacy M2A/M2B process
//! returns to the kernel continuation and is torn down immediately. A scheduled
//! M2C process becomes a zombie with crash status and switches to the scheduler;
//! the scheduler loop frees its user pages, page-table pages and guarded kernel
//! stack outside interrupt context on the kernel root. Ring-0 faults keep the
//! existing diagnostic halt path.
//!
//! # SMEP and SMAP
//!
//! SMEP is enabled and verified before any process runs. SMAP is enabled when
//! CPUID reports it. All explicit reads and writes of user memory go through
//! `copy_from_user` and `copy_to_user`, which validate the range against the
//! process page tables and bracket the copy with STAC/CLAC.

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::arch::x86_64::exceptions::{vector_name, ExceptionFrame};
use crate::arch::x86_64::{cpu, gdt, halt_forever, paging};
use crate::elf;
use crate::kprintln;
use crate::limine;
use crate::memory::frames;
use crate::serial;

/// User stack: sixteen writable, non-executable pages (64 KiB).
pub const USER_STACK_PAGES: u64 = 16;
pub const USER_STACK_BYTES: u64 = USER_STACK_PAGES * 4096;
/// One past the last byte of the user stack.
pub const USER_STACK_TOP: u64 = 0x80_0000;
pub const USER_STACK_BASE: u64 = USER_STACK_TOP - USER_STACK_BYTES;
/// Unmapped user stack guard page, directly below the stack.
pub const USER_STACK_GUARD_START: u64 = USER_STACK_BASE - 4096;
/// One past the last byte of the user stack guard.
pub const USER_STACK_GUARD_END: u64 = USER_STACK_BASE;
/// M3E argument page: read-only, user-visible, non-executable, directly below
/// the user stack guard page. Guard remains unmapped between arg and stack.
pub const USER_ARG_BASE: u64 = USER_STACK_GUARD_START - 4096;
/// One past the last byte of the argument page.
pub const USER_ARG_PAGE_SIZE: usize = 4096;
pub const USER_ARG_END: u64 = USER_ARG_BASE + USER_ARG_PAGE_SIZE as u64;
/// Documented M3E spawn limits (docs/process-model.md).
pub const MAX_SPAWN_ARGC: usize = 8;
pub const MAX_SPAWN_ARG_BYTES: usize = 2048;
pub const MAX_SPAWN_FILE_BYTES: usize = 256 * 1024;
pub const SPAWN_ARG_HEADER_BYTES: usize = 24;
pub const SPAWN_ARG_ENTRY_BYTES: usize = 16;

/// Private higher-half process kernel stack windows (PML4 index 510).
/// Slot 0 keeps the M2A/M2B addresses. Every scheduler slot has its own guard
/// and stack window at a 64 KiB stride, so CR3, the kernel stack and TSS.rsp0
/// change together on every switch.
pub const PROCESS_KERNEL_STACK_GUARD_START: u64 = 0xffff_ff00_0000_0000;
pub const PROCESS_KERNEL_STACK_BASE: u64 = 0xffff_ff00_0000_1000;
pub const PROCESS_KERNEL_STACK_PAGES: u64 = 4;
pub const PROCESS_KERNEL_STACK_BYTES: u64 = PROCESS_KERNEL_STACK_PAGES * 4096;
pub const PROCESS_KERNEL_STACK_TOP: u64 =
    PROCESS_KERNEL_STACK_BASE + PROCESS_KERNEL_STACK_BYTES;
pub const PROCESS_KERNEL_STACK_STRIDE: u64 = 0x1_0000;
pub const PROCESS_KERNEL_STACK_SLOTS: usize = 8;

pub fn kernel_stack_guard_start(slot: usize) -> u64 {
    assert!(slot < PROCESS_KERNEL_STACK_SLOTS);
    PROCESS_KERNEL_STACK_GUARD_START + slot as u64 * PROCESS_KERNEL_STACK_STRIDE
}

pub fn kernel_stack_base(slot: usize) -> u64 {
    kernel_stack_guard_start(slot) + 4096
}

pub fn kernel_stack_top(slot: usize) -> u64 {
    kernel_stack_base(slot) + PROCESS_KERNEL_STACK_BYTES
}

// Syscall ABI (docs/process-model.md).
pub const SYS_EXIT: u64 = 0;
pub const SYS_WRITE: u64 = 1;
pub const SYS_READ: u64 = 2;
pub const SYS_YIELD: u64 = 3;
pub const SYS_WAIT: u64 = 4;
pub const SYS_OPEN: u64 = 5;
pub const SYS_CLOSE: u64 = 6;
pub const SYS_READDIR: u64 = 7;
pub const SYS_SYSINFO: u64 = 8;
/// M3D filesystem syscalls (single table in docs/process-model.md).
pub const SYS_UNLINK: u64 = 10;
pub const SYS_MKDIR: u64 = 11;
pub const SYS_RMDIR: u64 = 12;
pub const SYS_RENAME: u64 = 13;
pub const SYS_FSYNC: u64 = 14;
pub const SYS_CHDIR: u64 = 15;
pub const SYS_READDIR_FD: u64 = 16;
/// M3E exec-from-disk syscall: spawn(path_ptr, path_len, argv_ptr, argc).
pub const SYS_SPAWN: u64 = 17;
/// M4A shared-memory, handle, channel and framebuffer syscalls.
pub const SYS_SHM_CREATE: u64 = 18;
pub const SYS_SHM_MAP: u64 = 19;
pub const SYS_SHM_UNMAP: u64 = 20;
pub const SYS_HANDLE_CLOSE: u64 = 21;
pub const SYS_CHANNEL_OPEN: u64 = 22;
pub const SYS_CHANNEL_SEND: u64 = 23;
pub const SYS_CHANNEL_RECV: u64 = 24;
pub const SYS_FB_MAP: u64 = 25;
pub const SYS_SHM_SIZE: u64 = 26;
/// M4A blocking sleep syscall: sleep(ticks).
pub const SYS_SLEEP: u64 = 27;
/// M4V sleep argument flags: bit 63 wakes on channel work, bit 62 makes the
/// low 62 bits an absolute monotonic-nanosecond deadline from SYS_CLOCK_NS.
pub const SLEEP_WAKE_CHANNEL: u64 = 1 << 63;
pub const SLEEP_DEADLINE_NS: u64 = 1 << 62;
/// M4V monotonic nanosecond clock: clock_ns() -> nanoseconds.
pub const SYS_CLOCK_NS: u64 = 43;
/// M4V anonymous memory: map_anon(pages) -> base or error; unmap_anon(addr).
pub const SYS_MAP_ANON: u64 = 44;
pub const SYS_UNMAP_ANON: u64 = 45;
/// M4B compositor batching helper: input_read_batch(events_ptr, max_events).
pub const SYS_INPUT_READ_BATCH: u64 = 42;

/// M4B compositor-only input event read: input_read(event_ptr, len, timeout_ticks).
/// `rdx` is 0 to block until input or channel work, or a bounded 100 Hz tick
/// timeout; `INPUT_READ_TIMEOUT` (2) is returned when the timeout expires.
pub const SYS_INPUT_READ: u64 = 28;
/// M4H compositor input_read return when its bounded timeout expired.
pub const INPUT_READ_TIMEOUT: u64 = 2;
/// M4C current process id: getpid() -> pid.
pub const SYS_GETPID: u64 = 29;
/// M4C non-blocking child poll: wait_nohang(pid, status_ptr).
pub const SYS_WAIT_NOHANG: u64 = 30;
/// M5A pipes and stdio redirection syscalls (single table in
/// docs/process-model.md).
/// pipe(fds_ptr) -> 0; writes two little-endian u64 fds (read, write).
pub const SYS_PIPE: u64 = 31;
/// spawn_stdio(path_ptr, path_len, argv_ptr, argc, stdio_ptr) -> child pid.
/// rdi, rsi, rdx, r10, r8; stdio_ptr is three little-endian i64 fds or 0.
pub const SYS_SPAWN_STDIO: u64 = 32;
/// kill(pid) -> 0 when a parent kills its own direct child, else -3.
pub const SYS_KILL: u64 = 33;
/// M5C filesystem metadata: stat(path_ptr, path_len, stat_ptr) -> 0.
pub const SYS_STAT: u64 = 34;
/// M5C shutdown(mode): 1 power off, 2 restart. Shell role only, else -3.
pub const SYS_SHUTDOWN: u64 = 35;
/// M5C process_list(entries_ptr, max_entries) -> count, bounded to 8.
pub const SYS_PROCESS_LIST: u64 = 36;
/// M5P wait_event(msg_ptr, msg_len, fds_ptr, fd_count, timeout_ticks) -> mask.
pub const SYS_WAIT_EVENT: u64 = 37;
/// M4V wait_event_ns(msg_ptr, msg_len, fds_ptr, fd_count, deadline_ns) -> mask.
/// Same as syscall 37, but r8 is an absolute monotonic-nanosecond deadline
/// (`0` polls, `u64::MAX` waits without timeout). syscall 37 reads no register
/// beyond rdi, rsi, rdx, r10 and r8; this new syscall keeps its ABI unchanged.
pub const SYS_WAIT_EVENT_NS: u64 = 46;
/// M4V read-only seal: shm_seal_ro(handle) -> 0, -1 bad handle, -3 writable mapping live.
pub const SYS_SHM_SEAL_RO: u64 = 47;
/// M5B-2 network syscalls. net_info(ptr, len) -> 0;
/// icmp_echo(addr, payload_len, timeout_ticks) -> round-trip ticks or error;
/// dns_resolve(name_ptr, name_len, out_ptr, timeout_ticks) -> address count or error.
pub const SYS_NET_INFO: u64 = 38;
pub const SYS_ICMP_ECHO: u64 = 39;
pub const SYS_DNS_RESOLVE: u64 = 40;
/// M6 set_attr(path_ptr, path_len, attrs) -> 0 or negative error.
pub const SYS_SET_ATTR: u64 = 41;
/// Test-only syscalls live in the reserved range 0x7F00..=0x7FFF and are
/// compiled only into the gate images that need them. Normal builds never
/// dispatch this range: every number in it returns -1 invalid argument.
#[cfg(feature = "m3c-gate-test")]
pub const SYS_BLOCK: u64 = 0x7F00;
#[cfg(feature = "m3c-gate-test")]
pub const E_BLK_PAST_END: u64 = (-4i64) as u64;
#[cfg(feature = "m3c-gate-test")]
pub const E_BLK_ZERO_LENGTH: u64 = (-5i64) as u64;
#[cfg(feature = "m3c-gate-test")]
pub const E_BLK_BAD_ALIGNMENT: u64 = (-6i64) as u64;
#[cfg(feature = "m3c-gate-test")]
pub const E_BLK_DEVICE: u64 = (-7i64) as u64;
#[cfg(feature = "m3c-gate-test")]
pub const E_BLK_TIMEOUT: u64 = (-8i64) as u64;
#[cfg(feature = "m3c-gate-test")]
pub const E_BLK_NOT_READY: u64 = (-9i64) as u64;
#[cfg(feature = "m3c-gate-test")]
pub const E_BLK_TOO_LARGE: u64 = (-10i64) as u64;
#[allow(dead_code)]
pub const E_INVALID_ARGUMENT: u64 = (-1i64) as u64;
#[allow(dead_code)]
pub const E_BAD_POINTER: u64 = (-2i64) as u64;
#[allow(dead_code)]
pub const E_NOT_PERMITTED: u64 = (-3i64) as u64;
/// M4A channel queue full.
pub const E_QUEUE_FULL: u64 = (-4i64) as u64;
#[allow(dead_code)]
pub const E_NOT_FOUND: u64 = (-5i64) as u64;
#[allow(dead_code)]
pub const E_NO_FDS: u64 = (-6i64) as u64;
#[allow(dead_code)]
pub const E_EXISTS: u64 = (-7i64) as u64;
#[allow(dead_code)]
pub const E_NOT_DIR: u64 = (-8i64) as u64;
#[allow(dead_code)]
pub const E_IS_DIR: u64 = (-9i64) as u64;
#[allow(dead_code)]
pub const E_NOT_EMPTY: u64 = (-10i64) as u64;
#[allow(dead_code)]
pub const E_NO_SPACE: u64 = (-11i64) as u64;
#[allow(dead_code)]
pub const E_TOO_LARGE: u64 = (-12i64) as u64;
/// M5A pipe write with every read end closed.
pub const E_BROKEN_PIPE: u64 = (-13i64) as u64;
#[allow(dead_code)]
pub const E_IO: u64 = (-14i64) as u64;
pub const MAX_WRITE_BYTES: usize = 256;

/// Read-only system figures copied out by `SYS_SYSINFO` (M3B). The layout
/// matches `user/src/sys.rs::SysInfo`; every field is a little-endian u64.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct SysInfo {
    pub free_frames: u64,
    pub total_frames: u64,
    pub allocated_frames: u64,
    pub heap_in_use_bytes: u64,
    pub heap_mapped_bytes: u64,
    pub ticks: u64,
    pub tick_hz: u64,
    pub idle_halts: u64,
    pub console_blocks: u64,
    pub console_overflow: u64,
    pub shell_restarts: u64,
    pub max_shell_restarts: u64,
    pub console_pushed: u64,
    pub display_scale_percent: u64,
    /// M5A wall clock: UTC Unix epoch seconds, fractional ticks, signed fixed
    /// time zone offset in minutes, and 1 when the RTC result is valid.
    pub wall_time_seconds: u64,
    pub wall_time_fraction_ticks: u64,
    pub timezone_offset_minutes: i64,
    pub wall_time_rtc_valid: u64,
    /// Serial bytes dropped after the bounded transmit wait timed out.
    pub serial_dropped: u64,
    /// M5B network counters: frames received/transmitted, dropped frames, bad
    /// checksums, malformed frames, ARP events and refused IPv4 fragments.
    pub net_rx_frames: u64,
    pub net_tx_frames: u64,
    pub net_rx_dropped: u64,
    pub net_bad_checksum: u64,
    pub net_malformed: u64,
    pub net_arp_requests: u64,
    pub net_arp_replies: u64,
    pub net_arp_cache_hits: u64,
    pub net_arp_cache_misses: u64,
    pub net_arp_expired: u64,
    pub net_fragments_refused: u64,
    /// M5B-2 configuration for the taskbar network icon: link state, DHCP
    /// state, packed IPv4/mask/gateway/DNS/server, lease seconds and remaining
    /// ticks, and whether DHCP supplied the configuration.
    pub net_link_up: u64,
    pub net_config_state: u64,
    pub net_ipv4: u64,
    pub net_netmask: u64,
    pub net_gateway: u64,
    pub net_dns: u64,
    pub net_dhcp_server: u64,
    pub net_lease_seconds: u64,
    pub net_lease_remaining_ticks: u64,
    pub net_dhcp_enabled: u64,
    /// M4V high-resolution clock: source (1 = invariant TSC, 2 = ticks) and
    /// rate in hertz (calibrated TSC rate or 100 for the tick-derived clock).
    pub clock_source: u64,
    pub clock_hz: u64,
}

const _: () = assert!(core::mem::size_of::<SysInfo>() == 336);

/// First released `SysInfo` size (M3B's 13 fields, 104 bytes). `SYS_SYSINFO`
/// accepts any buffer length from this minimum upward, copies
/// `min(len, struct size)` bytes and returns the bytes written.
pub const SYSINFO_MIN_BYTES: usize = 104;

/// M5B-2 read-only network snapshot copied out by `SYS_NET_INFO` (67 u64
/// fields, 536 bytes). Layout matches `user/src/sys.rs::NetInfo`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct NetInfo {
    pub link: u64,
    pub state: u64,
    pub mac: u64,
    pub ipv4: u64,
    pub netmask: u64,
    pub gateway: u64,
    pub dns: u64,
    pub dhcp_server: u64,
    pub dhcp_enabled: u64,
    pub lease_seconds: u64,
    pub lease_remaining_ticks: u64,
    pub lease_t1_ticks: u64,
    pub lease_t2_ticks: u64,
    pub lease_start_epoch: u64,
    pub lease_expires_epoch: u64,
    pub rx_frames: u64,
    pub tx_frames: u64,
    pub rx_dropped: u64,
    pub bad_checksum: u64,
    pub malformed: u64,
    pub arp_requests: u64,
    pub arp_replies: u64,
    pub arp_cache_hits: u64,
    pub arp_cache_misses: u64,
    pub arp_expired: u64,
    pub fragments_refused: u64,
    pub dhcp_tx: u64,
    pub dhcp_rx: u64,
    pub dhcp_offers: u64,
    pub dhcp_acks: u64,
    pub dhcp_naks: u64,
    pub dhcp_bad_xid: u64,
    pub dhcp_bad_mac: u64,
    pub dhcp_bad_option: u64,
    pub dhcp_oversize: u64,
    pub dhcp_missing_end: u64,
    pub dhcp_bad_type: u64,
    pub dhcp_drops: u64,
    pub dhcp_timeouts: u64,
    pub dhcp_fallbacks: u64,
    pub dhcp_renewals: u64,
    pub dhcp_rebinds: u64,
    pub dhcp_expired: u64,
    pub udp_tx: u64,
    pub udp_rx: u64,
    pub udp_bad_checksum: u64,
    pub udp_queue_drops: u64,
    pub udp_no_port: u64,
    pub udp_unreachable_sent: u64,
    pub udp_malformed: u64,
    pub udp_tx_drops: u64,
    pub dns_queries: u64,
    pub dns_replies: u64,
    pub dns_retries: u64,
    pub dns_timeouts: u64,
    pub dns_bad_id: u64,
    pub dns_bad_source: u64,
    pub dns_drops_format: u64,
    pub dns_cache_hits: u64,
    pub dns_cache_misses: u64,
    pub dns_cache_expired: u64,
    pub dns_cache_evictions: u64,
    pub dns_cache_entries: u64,
    pub icmp_echo_sent: u64,
    pub icmp_echo_replies: u64,
    pub icmp_unreachable_rx: u64,
    pub icmp_unreachable_sent: u64,
}

const _: () = assert!(core::mem::size_of::<NetInfo>() == 536);

/// M5B network counter snapshot; also the layout used by `SysInfo`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct NetCounters {
    pub rx_frames: u64,
    pub tx_frames: u64,
    pub rx_dropped: u64,
    pub bad_checksum: u64,
    pub malformed: u64,
    pub arp_requests: u64,
    pub arp_replies: u64,
    pub arp_cache_hits: u64,
    pub arp_cache_misses: u64,
    pub arp_expired: u64,
    pub fragments_refused: u64,
}

impl NetCounters {
    #[allow(dead_code)]
    pub const ZERO: Self = Self {
        rx_frames: 0,
        tx_frames: 0,
        rx_dropped: 0,
        bad_checksum: 0,
        malformed: 0,
        arp_requests: 0,
        arp_replies: 0,
        arp_cache_hits: 0,
        arp_cache_misses: 0,
        arp_expired: 0,
        fragments_refused: 0,
    };
}

/// Crash statuses stored by `wait` are above this base; normal exit passes the
/// user status through unchanged. The low bits are a documented kill reason.
pub const CRASH_STATUS_BASE: u64 = 0x4000_0000_0000_0000;

pub fn kill_status(reason: &'static str) -> u64 {
    let code = match reason {
        "user-stack-guard" => 1,
        "kernel-address" => 2,
        "unmapped-write" => 3,
        "unmapped-access" => 4,
        "user-fetch-denied" => 5,
        "user-write-denied" => 6,
        "divide-error" => 7,
        "noncanonical-return" => 8,
        "kernel-return" => 9,
        "page-fault" => 10,
        "invalid-opcode" => 11,
        "general-protection" => 12,
        "killed-by-parent" => 13,
        "killed-by-shell" => 14,
        "shutdown-stop" => 15,
        _ => 63,
    };
    CRASH_STATUS_BASE | code
}

// Syscall MSRs and documented values.
pub const IA32_STAR: u32 = 0xC000_0081;
pub const IA32_LSTAR: u32 = 0xC000_0082;
pub const IA32_FMASK: u32 = 0xC000_0084;
/// Kernel CS in bits 47:32, user base 0x10 in bits 63:48.
pub const STAR_VALUE: u64 = (0x10u64 << 48) | (0x08u64 << 32);
/// IF (1<<9), DF (1<<10), TF (1<<8), AC (1<<18) cleared on SYSCALL entry.
pub const FMASK_VALUE: u64 = (1 << 8) | (1 << 9) | (1 << 10) | (1 << 18);
/// Test-only non-canonical return address forced into saved RCX.
pub const NONCANONICAL_RETURN: u64 = 0x0000_8000_0000_0000;

pub const MAX_USER_FRAMES: usize = elf::MAX_LOAD_PAGES + USER_STACK_PAGES as usize + 1;

/// The embedded static ELF64 programs built by `scripts/build-user.sh`.
static HELLO_ELF: &[u8] = include_bytes!("../../build/user/hello.elf");
static USER_ELF: &[u8] = include_bytes!("../../build/user/user.elf");
/// M2C multi-process test program (same static ELF64 layout), embedded only
/// in the M2C gate image so normal and earlier gate images do not carry it.
#[cfg(feature = "m2c-gate-test")]
pub static M2C_ELF: &[u8] = include_bytes!("../../build/user/m2c.elf");
/// M3A file-system test program, embedded only in the M3A gate image.
#[cfg(feature = "m3a-gate-test")]
pub static M3A_ELF: &[u8] = include_bytes!("../../build/user/m3a.elf");
/// M3B built-in shell, loaded through the M2B ELF loader. Embedded only where
/// the shell can actually run: the normal image and the M3B gate image.
#[cfg(any(feature = "m3b-gate-test", not(feature = "qemu-test-exit")))]
pub static SHELL_ELF: &[u8] = include_bytes!("../../build/user/m3b.elf");
/// M3C virtio-blk gate user program, embedded only in the M3C gate image.
#[cfg(feature = "m3c-gate-test")]
pub static M3C_ELF: &[u8] = include_bytes!("../../build/user/m3c.elf");
/// M3D VFS/FAT32 gate user program, embedded only in the M3D gate image.
#[cfg(feature = "m3d-gate-test")]
pub static M3D_ELF: &[u8] = include_bytes!("../../build/user/m3d.elf");
/// M3E exec-from-disk gate user program, embedded only in the M3E gate image.
#[cfg(feature = "m3e-gate-test")]
pub static M3E_ELF: &[u8] = include_bytes!("../../build/user/m3e.elf");
/// NVMe gate user program, embedded only in the NVMe gate image.
#[cfg(feature = "nvme-gate-test")]
pub static NVME_ELF: &[u8] = include_bytes!("../../build/user/nvme.elf");
/// AHCI gate user program, embedded only in the AHCI gate image.
#[cfg(feature = "ahci-gate-test")]
pub static AHCI_ELF: &[u8] = include_bytes!("../../build/user/ahci.elf");
/// M5A FAT32/pipe gate driver, embedded only in the M5A gate image.
#[cfg(feature = "m5a-gate-test")]
pub static M5A_ELF: &[u8] = include_bytes!("../../build/user/m5a.elf");
/// M5C parity gate driver and helpers, embedded only in the M5C gate image.
#[cfg(feature = "m5c-gate-test")]
pub static M5C_ELF: &[u8] = include_bytes!("../../build/user/m5c.elf");
#[cfg(feature = "m5c-gate-test")]
pub static M5C_BUSY_ELF: &[u8] = include_bytes!("../../build/user/m5c-busy.elf");
/// M5P wait_event gate programs, embedded only in the M5P gate image.
#[cfg(feature = "m5p-gate-test")]
pub static M5P_ELF: &[u8] = include_bytes!("../../build/user/m5p.elf");
#[cfg(feature = "m5p-gate-test")]
pub static M5P_COMPOSITOR_ELF: &[u8] = include_bytes!("../../build/user/m5p-compositor.elf");
/// M5B network flood scheduler probe, embedded in the M5B and M5B-2 gates.
#[cfg(any(feature = "m5b-gate-test", feature = "m5b2-gate-test", feature = "e1000-gate-test"))]
pub static M5B_BUSY_ELF: &[u8] = include_bytes!("../../build/user/m5b-busy.elf");
/// M5B-2 user network syscall and sysinfo probe, embedded in its gate image.
#[cfg(any(feature = "m5b2-gate-test", feature = "e1000-gate-test"))]
pub static M5B2_ELF: &[u8] = include_bytes!("../../build/user/m5b2.elf");
/// M4A compositor and demo clients, embedded for the desktop profile and the
/// M4A gate/crash images.
#[cfg(any(
    feature = "m4a-desktop",
    feature = "m4a-gate-test",
    feature = "m4a-crash-test",
    feature = "m4b-gate-test",
    feature = "m4d-gate-test",
    feature = "m4c-gate-test",
    feature = "m4e-gate-test",
    feature = "m4f-gate-test",
    feature = "m4-enablers-test",
    feature = "m6-usb-gate-test"
))]
pub static COMPOSITOR_ELF: &[u8] = include_bytes!("../../build/user/compositor.elf");
#[cfg(any(
    feature = "m4a-gate-test",
    feature = "m4a-crash-test",
    feature = "m4b-gate-test",
    feature = "m6-usb-gate-test"
))]
pub static DEMO_ELF: &[u8] = include_bytes!("../../build/user/demo.elf");
/// M4D toolkit demo, embedded only for the M4D/M4C/M4F gates.
#[cfg(any(feature = "m4d-gate-test", feature = "m4c-gate-test", feature = "m4f-gate-test"))]
pub static TOOLKIT_DEMO_ELF: &[u8] = include_bytes!("../../build/user/toolkit-demo.elf");
/// M4C desktop shell and test client, embedded for desktop and the M4C gate.
#[cfg(any(feature = "m4a-desktop", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m4-enablers-test"))]
pub static DESKTOP_SHELL_ELF: &[u8] = include_bytes!("../../build/user/shell.elf");
/// M4V pacing and anonymous-memory probes, embedded only in the enablers gate.
#[cfg(feature = "m4-enablers-test")]
pub static M4V_PACE_ELF: &[u8] = include_bytes!("../../build/user/m4v-pace.elf");
#[cfg(feature = "m4-enablers-test")]
pub static M4V_ANON_ELF: &[u8] = include_bytes!("../../build/user/m4v-anon.elf");
/// M4F Files window and sleep probe, embedded only in the M4F gate image.
#[cfg(feature = "m4f-gate-test")]
pub static M4F_FILES_ELF: &[u8] = include_bytes!("../../build/user/m4c-files.elf");
#[cfg(feature = "m4f-gate-test")]
pub static M4F_PROBE_ELF: &[u8] = include_bytes!("../../build/user/m4f-probe.elf");
/// M4F stress sleepers and input/text consumer, embedded only in its gate image.
#[cfg(feature = "m4f-stress-test")]
pub static M4F_STRESS_ELF: &[u8] = include_bytes!("../../build/user/m4f-stress.elf");
/// M6 USB input gate text/typematic probe (compositor role).
#[allow(dead_code)]
pub static M6_PROBE_ELF: &[u8] = include_bytes!("../../build/user/m6-probe.elf");
#[cfg(feature = "m4c-gate-test")]
pub static M4C_TEST_CLIENT_ELF: &[u8] = include_bytes!("../../build/user/m4c-test-client.elf");
/// M4E compositor window-cap probe, embedded only in the M4E gate image.
#[cfg(feature = "m4e-gate-test")]
pub static M4E_CAP_PROBE_ELF: &[u8] = include_bytes!("../../build/user/m4e-cap-probe.elf");
/// M4A isolation/limit probe, embedded only in the M4A gate image.
#[cfg(feature = "m4a-gate-test")]
pub static M4A_PROBE_ELF: &[u8] = include_bytes!("../../build/user/m4a-probe.elf");
/// M4A read-only shared-memory receiver fault probe, embedded only in the M4A gate image.
#[cfg(feature = "m4a-gate-test")]
pub static M4A_RO_RECEIVER_ELF: &[u8] = include_bytes!("../../build/user/m4a-ro-receiver.elf");
/// M4B buffer-limit and input-isolation probe, embedded only in the M4B gate.
#[cfg(feature = "m4b-gate-test")]
pub static M4B_PROBE_ELF: &[u8] = include_bytes!("../../build/user/m4b-probe.elf");

const _: () = {
    assert!(USER_STACK_PAGES == 16);
    assert!(USER_STACK_BYTES == 64 * 1024);
    assert!(USER_STACK_TOP == 0x800000);
    assert!(USER_STACK_BASE == 0x7f0000);
    assert!(USER_STACK_GUARD_START == 0x7ef000);
    assert!(USER_STACK_GUARD_START + 4096 == USER_STACK_BASE);
    assert!(USER_STACK_GUARD_END == USER_STACK_BASE);
    assert!(USER_ARG_BASE == 0x7ee000);
    assert!(USER_ARG_END == USER_STACK_GUARD_START);
    assert!(USER_ARG_BASE % 4096 == 0);
    assert!(PROCESS_KERNEL_STACK_GUARD_START + 4096 == PROCESS_KERNEL_STACK_BASE);
    assert!(PROCESS_KERNEL_STACK_TOP - PROCESS_KERNEL_STACK_BASE == 16 * 1024);
    assert!((PROCESS_KERNEL_STACK_SLOTS as u64) * PROCESS_KERNEL_STACK_STRIDE <= 0x80_0000_0000);
    assert!(((STAR_VALUE >> 48) & 0xffff) + 16 == gdt::USER_CODE_SELECTOR as u64);
    assert!(((STAR_VALUE >> 48) & 0xffff) + 8 == gdt::USER_DATA_SELECTOR as u64);
    assert!(((STAR_VALUE >> 32) & 0xffff) == gdt::KERNEL_CODE_SELECTOR as u64);
    assert!(FMASK_VALUE == 0x0004_0700);
    assert!(MAX_USER_FRAMES == 145);
    assert!(MAX_USER_FRAMES <= 160);
};

/// Per-process syscall state addressed through GS after `swapgs` on SYSCALL.
/// Offset 0 holds the saved user RSP and offset 8 the process kernel stack top.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct SyscallState {
    pub user_rsp: u64,
    pub kernel_rsp: u64,
}

const _: () = {
    assert!(core::mem::offset_of!(SyscallState, user_rsp) == 0);
    assert!(core::mem::offset_of!(SyscallState, kernel_rsp) == 8);
    assert!(core::mem::size_of::<SyscallState>() == 16);
};

/// Syscall state for the legacy one-process runner used by M2A/M2B gates.
static mut LEGACY_SYSCALL_STATE: SyscallState = SyscallState {
    user_rsp: 0,
    kernel_rsp: 0,
};

/// Saved main-kernel RSP used to resume after a legacy user process exits/faults.
#[no_mangle]
static mut FORGEFRAME_KERNEL_RESUME_RSP: u64 = 0;

/// One syscall frame, exactly as `forgeframe_syscall_entry` pushes it.
#[repr(C)]
#[allow(dead_code)]
pub struct SyscallFrame {
    pub pad: u64,
    pub r15: u64,
    pub r14: u64,
    pub r13: u64,
    pub r12: u64,
    pub rbp: u64,
    pub rbx: u64,
    pub rax: u64,
    pub rdi: u64,
    pub rsi: u64,
    pub rdx: u64,
    pub r10: u64,
    pub r8: u64,
    pub r9: u64,
    pub rcx: u64,
    pub r11: u64,
}

const _: () = assert!(core::mem::size_of::<SyscallFrame>() == 128);
const _: () = assert!(core::mem::offset_of!(SyscallFrame, rax) == 56);
const _: () = assert!(core::mem::offset_of!(SyscallFrame, rcx) == 112);

core::arch::global_asm!(
    r#"
    .section .text._m2a_user, "ax"

    /* Enter ring 3. rdi = entry RIP, rsi = user RSP, rdx = user argument.
     * Callee-saved registers and the current kernel RSP are saved so the
     * process exit/fault path can resume the Rust caller on the main kernel
     * stack. The iretq frame returns to user CS 0x23, SS 0x1b with IF=1. */
    .global forgeframe_enter_user
forgeframe_enter_user:
    push rbx
    push rbp
    push r12
    push r13
    push r14
    push r15
    mov [rip + FORGEFRAME_KERNEL_RESUME_RSP], rsp
    push 0x1b
    push rsi
    push 0x202
    push 0x23
    push rdi
    mov rdi, rdx
    xor eax, eax
    xor ebx, ebx
    xor ecx, ecx
    xor edx, edx
    xor esi, esi
    xor ebp, ebp
    xor r8d, r8d
    xor r9d, r9d
    xor r10d, r10d
    xor r11d, r11d
    xor r12d, r12d
    xor r13d, r13d
    xor r14d, r14d
    xor r15d, r15d
    iretq

    /* Resume the saved kernel continuation with the result in RAX. Never
     * returns to this assembly frame; it returns from forgeframe_enter_user. */
    .global forgeframe_resume_kernel
forgeframe_resume_kernel:
    mov rax, rdi
    mov rsp, [rip + FORGEFRAME_KERNEL_RESUME_RSP]
    pop r15
    pop r14
    pop r13
    pop r12
    pop rbp
    pop rbx
    ret

    /* SYSCALL entry. IA32_FMASK has already cleared IF, DF, TF and AC.
     * `swapgs` exposes this process's SyscallState through GS. The user RSP is
     * saved in that per-process state (offset 0), then RSP is loaded from the
     * same state (offset 8) before any user memory or stack is touched. No
     * global holds a user RSP before a possible switch. */
    .global forgeframe_syscall_entry
forgeframe_syscall_entry:
    swapgs
    cld
    mov qword ptr gs:[0], rsp
    mov rsp, qword ptr gs:[8]
    push r11
    push rcx
    push r9
    push r8
    push r10
    push rdx
    push rsi
    push rdi
    push rax
    push rbx
    push rbp
    push r12
    push r13
    push r14
    push r15
    sub rsp, 8
    mov rdi, rsp
    call forgeframe_syscall_dispatch
    mov [rsp + 56], rax
    add rsp, 8
    pop r15
    pop r14
    pop r13
    pop r12
    pop rbp
    pop rbx
    pop rax
    pop rdi
    pop rsi
    pop rdx
    pop r10
    pop r8
    pop r9
    pop rcx
    pop r11
    /* Restore this process's user RSP, hide the kernel state again, and
     * return. The per-process state stays ready for the next SYSCALL. */
    mov rsp, qword ptr gs:[0]
    swapgs
    sysretq
    "#
);

extern "C" {
    fn forgeframe_enter_user(entry: u64, user_rsp: u64, argument: u64) -> u64;
    fn forgeframe_resume_kernel(value: u64) -> !;
    fn forgeframe_syscall_entry();
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Exited(u64),
    Killed(&'static str),
}

pub struct ProcessResult {
    pub pid: u64,
    pub name: &'static str,
    pub outcome: Outcome,
    /// Physical user frames used by this process (ELF pages then stack), kept
    /// after teardown so the M2B zeroing gate can prove the next process reuses
    /// the same frames before they are zeroed for mapping.
    #[cfg(feature = "m2b-gate-test")]
    pub user_frames: [u64; MAX_USER_FRAMES],
    #[cfg(feature = "m2b-gate-test")]
    pub user_frame_count: usize,
}

struct CurrentProcess {
    pid: u64,
    root: u64,
    inject_noncanonical_return: bool,
    outcome: Option<Outcome>,
}

static mut CURRENT: CurrentProcess = CurrentProcess {
    pid: 0,
    root: 0,
    inject_noncanonical_return: false,
    outcome: None,
};

static NEXT_PID: AtomicU64 = AtomicU64::new(1);
static INITIALIZED: AtomicBool = AtomicBool::new(false);

fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}

fn fatal(what: &str) -> ! {
    kprintln!("FORGEFRAME: FATAL: m2a {}", what);
    halt_forever()
}

fn current() -> &'static CurrentProcess {
    // SAFETY: single core; mutations happen only with interrupts disabled in
    // process setup/teardown, syscall entry (FMASK clears IF) or a ring-3 fault
    // handler (interrupt gate cleared IF).
    unsafe { &*core::ptr::addr_of!(CURRENT) }
}

fn current_mut() -> &'static mut CurrentProcess {
    // SAFETY: as `current`.
    unsafe { &mut *core::ptr::addr_of_mut!(CURRENT) }
}

/// Program the GS bases used by the SYSCALL/SYSRET pair: user GS is zero and
/// the kernel GS slot names the current process's `SyscallState`.
pub fn set_user_gs_state(state_pointer: u64) {
    // SAFETY: single core, IF clear, IA32_GS_BASE and IA32_KERNEL_GS_BASE are
    // CPL0 MSRs owned by this kernel. `swapgs` in the syscall entry swaps them.
    unsafe {
        cpu::write_msr(cpu::IA32_GS_BASE, 0);
        cpu::write_msr(cpu::IA32_KERNEL_GS_BASE, state_pointer);
    }
}

/// Program the GS bases for resuming a kernel-mode syscall continuation.
/// The SYSCALL stub already executed `swapgs` before blocking, so GS must
/// address this process's `SyscallState` and the kernel slot must be zero;
/// the syscall exit stub reads `%gs:0` and then executes `swapgs` + `sysretq`.
pub fn set_kernel_gs_state(state_pointer: u64) {
    // SAFETY: same MSR ownership as `set_user_gs_state`.
    unsafe {
        cpu::write_msr(cpu::IA32_GS_BASE, state_pointer);
        cpu::write_msr(cpu::IA32_KERNEL_GS_BASE, 0);
    }
}

fn resume_kernel(value: u64) -> ! {
    // SAFETY: the caller is in the user exit/fault path on the process kernel
    // stack; the saved main-kernel RSP is valid and maps in the active root.
    unsafe { forgeframe_resume_kernel(value) }
}

/// Initialise user mode once: enable SMEP/SMAP, program STAR/LSTAR/FMASK and
/// EFER.SCE, and prove every value by read-back.
pub fn init() -> bool {
    if INITIALIZED.load(Ordering::SeqCst) {
        kprintln!("FORGEFRAME: FATAL: m2a process init called twice");
        return false;
    }
    if limine::hhdm_offset().is_none() || paging::kernel_root().is_none() {
        kprintln!("FORGEFRAME: FATAL: m2a process init needs M1C kernel root and HHDM");
        return false;
    }

    let isolation = cpu::enable_smep_smap();
    kprintln!(
        "FORGEFRAME: m2a cpu smep-supported={} smep-enabled={} smap-supported={} smap-enabled={} copy-helpers=explicit",
        yes_no(isolation.smep_supported),
        yes_no(isolation.smep_enabled),
        yes_no(isolation.smap_supported),
        yes_no(isolation.smap_enabled)
    );
    if !isolation.smep_enabled {
        kprintln!("FORGEFRAME: FATAL: m2a SMEP could not be enabled");
        return false;
    }
    if !isolation.smap_enabled {
        kprintln!(
            "FORGEFRAME: m2a note SMAP is not available on this CPU; explicit copy-in/copy-out helpers remain in use and SMAP is the next hardening step on a supporting CPU"
        );
    }

    let lstar = forgeframe_syscall_entry as *const () as usize as u64;
    let efer = cpu::read_msr(cpu::EFER_MSR);
    // SAFETY: EFER.NXE is already set by M1C; OR in SCE only. STAR/LSTAR/FMASK
    // are programmed once at CPL0 before any process exists.
    unsafe {
        cpu::write_msr(cpu::EFER_MSR, efer | cpu::EFER_SCE);
        cpu::write_msr(IA32_STAR, STAR_VALUE);
        cpu::write_msr(IA32_LSTAR, lstar);
        cpu::write_msr(IA32_FMASK, FMASK_VALUE);
    }
    let efer_after = cpu::read_msr(cpu::EFER_MSR);
    let star_after = cpu::read_msr(IA32_STAR);
    let lstar_after = cpu::read_msr(IA32_LSTAR);
    let fmask_after = cpu::read_msr(IA32_FMASK);
    let ok = efer_after & cpu::EFER_SCE != 0
        && star_after == STAR_VALUE
        && lstar_after == lstar
        && fmask_after == FMASK_VALUE;
    kprintln!(
        "FORGEFRAME: m2a syscall msr star=0x{:016x} lstar=0x{:016x} fmask=0x{:08x} clears=IF,DF,TF,AC efer-sce={} readback={}",
        star_after,
        lstar_after,
        fmask_after,
        yes_no(efer_after & cpu::EFER_SCE != 0),
        yes_no(ok)
    );
    if !ok {
        kprintln!("FORGEFRAME: FATAL: m2a syscall MSR read-back failed");
        return false;
    }
    INITIALIZED.store(true, Ordering::SeqCst);
    true
}

fn active_pid() -> u64 {
    crate::sched::current_pid().unwrap_or_else(|| current().pid)
}

fn active_root() -> u64 {
    crate::sched::current_root().unwrap_or_else(|| current().root)
}

/// Validate a user pointer and length against a chosen process root.
///
/// Rejects overflow, kernel or non-canonical addresses, ranges leaving the
/// lower half, and any page that is absent, supervisor-only, or (for copy-out)
/// read-only. Returns a reason string; callers map it to E_BAD_POINTER.
fn validate_user_range_in(
    root: u64,
    pointer: u64,
    length: u64,
    require_writable: bool,
) -> Result<(), &'static str> {
    if length == 0 {
        return Ok(());
    }
    let Some(end) = pointer.checked_add(length) else {
        return Err("pointer-overflow");
    };
    if pointer >= paging::USER_ADDRESS_LIMIT {
        return Err("kernel-address");
    }
    if !paging::is_canonical(pointer) {
        return Err("non-canonical-address");
    }
    if end > paging::USER_ADDRESS_LIMIT {
        return Err("range-leaves-user-half");
    }
    let Some(hhdm) = limine::hhdm_offset() else {
        return Err("no-direct-map");
    };
    let last = end - 1;
    let mut page = pointer & !0xfff;
    loop {
        let mapping = paging::probe_from(root, page, Some(hhdm));
        if !mapping.walked || !mapping.mapped {
            return Err("unmapped-range");
        }
        if !mapping.user {
            return Err("supervisor-page");
        }
        if require_writable && !mapping.writable {
            return Err("read-only-page");
        }
        if page >= (last & !0xfff) {
            break;
        }
        page += 4096;
    }
    Ok(())
}

fn validate_user_range(pointer: u64, length: u64) -> Result<(), &'static str> {
    validate_user_range_in(active_root(), pointer, length, false)
}

/// Validate a copy-out range against a chosen process root. Used by `wait`
/// before it blocks and again by the validated copy-out helper.
pub fn validate_user_write(
    root: u64,
    pointer: u64,
    length: u64,
) -> Result<(), &'static str> {
    validate_user_range_in(root, pointer, length, true)
}

/// Copy `dst.len()` bytes from a validated user address into a kernel buffer.
pub(crate) fn copy_from_user(dst: &mut [u8], source: u64) -> Result<(), &'static str> {
    validate_user_range(source, dst.len() as u64)?;
    let smap = cpu::smap_enabled();
    if smap {
        cpu::stac();
    }
    for (index, slot) in dst.iter_mut().enumerate() {
        // SAFETY: every page of `source..source+len` was validated above as a
        // mapped user page, and SMAP is bypassed only for this bounded copy.
        *slot = unsafe { core::ptr::read_volatile((source + index as u64) as *const u8) };
    }
    if smap {
        cpu::clac();
    }
    Ok(())
}

/// Copy `dst.len()` bytes from a validated user address in a chosen process
/// root into a kernel buffer. Works from the scheduler's kernel root because
/// the copy reads through the validated HHDM physical alias.
pub fn copy_from_user_in_root(
    root: u64,
    dst: &mut [u8],
    source: u64,
) -> Result<(), &'static str> {
    if dst.is_empty() {
        return Ok(());
    }
    validate_user_range_in(root, source, dst.len() as u64, false)?;
    let Some(hhdm) = limine::hhdm_offset() else {
        return Err("no-direct-map");
    };
    let mut index = 0usize;
    while index < dst.len() {
        let address = source + index as u64;
        let page = address & !0xfff;
        let mapping = paging::probe_from(root, page, Some(hhdm));
        if !mapping.walked || !mapping.mapped || !mapping.user {
            return Err("unmapped-range");
        }
        let offset_in_page = (address & 0xfff) as usize;
        let chunk = (4096 - offset_in_page).min(dst.len() - index);
        let physical = mapping.physical;
        for sub in 0..chunk {
            // SAFETY: validation above proved this user page is mapped and
            // backed by a managed frame reachable through the HHDM.
            dst[index + sub] = unsafe {
                core::ptr::read_volatile((hhdm + physical + offset_in_page as u64 + sub as u64) as *const u8)
            };
        }
        index += chunk;
    }
    Ok(())
}

/// Copy `source.len()` bytes from a kernel buffer to a user address in the
/// active process, after validating every destination page writable.
fn copy_to_user(destination: u64, source: &[u8]) -> Result<(), &'static str> {
    copy_to_user_in_root(active_root(), destination, source)
}

/// Validated copy-out into a chosen process root.
///
/// The range is walked through that process's page tables and must be user,
/// present and writable. The write then goes through the direct map to each
/// validated physical user page, so it works from the scheduler's kernel root
/// without STAC/CLAC and without dereferencing an unvalidated user pointer.
pub fn copy_to_user_in_root(
    root: u64,
    destination: u64,
    source: &[u8],
) -> Result<(), &'static str> {
    if source.is_empty() {
        return Ok(());
    }
    validate_user_range_in(root, destination, source.len() as u64, true)?;
    let Some(hhdm) = limine::hhdm_offset() else {
        return Err("no-direct-map");
    };
    let mut index = 0usize;
    while index < source.len() {
        let address = destination + index as u64;
        let page = address & !0xfff;
        let mapping = paging::probe_from(root, page, Some(hhdm));
        if !mapping.walked || !mapping.mapped || !mapping.user || !mapping.writable {
            return Err("unmapped-range");
        }
        let offset_in_page = (address & 0xfff) as usize;
        let chunk = (4096 - offset_in_page).min(source.len() - index);
        // `mapping.physical` is the physical address of the page-aligned
        // `page`, so the target byte is at page base + offset within the page.
        let physical = mapping.physical;
        for sub in 0..chunk {
            // SAFETY: validation above proved this user page is mapped,
            // writable and backed by a managed frame that the HHDM maps. The
            // copy is bounded by the validated source slice.
            unsafe {
                core::ptr::write_volatile(
                    (hhdm + physical + offset_in_page as u64 + sub as u64) as *mut u8,
                    source[index + sub],
                );
            }
        }
        index += chunk;
    }
    Ok(())
}

fn syscall_write(fd: u64, pointer: u64, length: u64) -> u64 {
    if fd != 1 {
        let pid = active_pid();
        kprintln!(
            "FORGEFRAME: m2a syscall write refused pid={} reason=bad-fd fd={} ret=-3",
            pid,
            fd
        );
        return E_NOT_PERMITTED;
    }
    syscall_console_write(1, pointer, length)
}

/// M5A scheduled console output used when a stdio slot (fd 1, or fd 2 bound to
/// the console by spawn_stdio) holds a console-output binding.
pub fn syscall_console_write(fd: u64, pointer: u64, length: u64) -> u64 {
    let pid = active_pid();
    if length > MAX_WRITE_BYTES as u64 {
        kprintln!(
            "FORGEFRAME: m2a syscall write refused pid={} reason=length-too-large len={} max={} ret=-1",
            pid,
            length,
            MAX_WRITE_BYTES
        );
        return E_INVALID_ARGUMENT;
    }
    let mut buffer = [0u8; MAX_WRITE_BYTES];
    let slice = &mut buffer[..length as usize];
    if let Err(reason) = copy_from_user(slice, pointer) {
        kprintln!(
            "FORGEFRAME: m2a syscall write refused pid={} reason={} ptr=0x{:016x} len={} ret=-2",
            pid,
            reason,
            pointer,
            length
        );
        return E_BAD_POINTER;
    }
    for byte in slice.iter() {
        serial::write_byte(*byte);
        #[cfg(any(not(feature = "qemu-test-exit"), feature = "framebuffer-console"))]
        crate::framebuffer::terminal_user_byte(*byte);
    }
    let _ = fd;
    length
}

#[cfg(feature = "m3c-gate-test")]
#[repr(align(512))]
struct BlockBuffer([u8; 8 * 512]);

#[cfg(feature = "m3c-gate-test")]
fn blk_error_code(error: crate::virtio_blk::BlkError) -> u64 {
    use crate::virtio_blk::BlkError;
    match error {
        BlkError::PastEnd => E_BLK_PAST_END,
        BlkError::ZeroLength => E_BLK_ZERO_LENGTH,
        BlkError::MisalignedBuffer => E_BLK_BAD_ALIGNMENT,
        BlkError::TooLarge => E_BLK_TOO_LARGE,
        BlkError::NotReady => E_BLK_NOT_READY,
        BlkError::Timeout => E_BLK_TIMEOUT,
        BlkError::DeviceError | BlkError::BadDeviceResponse | BlkError::WriteProtected => E_BLK_DEVICE,
    }
}

#[cfg(feature = "m3c-gate-test")]
fn syscall_block(frame: &SyscallFrame) -> u64 {
    let operation = frame.rdi;
    let lba = frame.rsi;
    let count = frame.rdx;
    let pointer = frame.r10;
    if operation > 1 {
        return E_INVALID_ARGUMENT;
    }
    if count == 0 {
        return blk_error_code(crate::virtio_blk::BlkError::ZeroLength);
    }
    // The M3C gate syscall keeps its documented 8-sector cap; the block layer
    // itself accepts larger scatter-gather requests for filesystem I/O.
    if count > 8 {
        return blk_error_code(crate::virtio_blk::BlkError::TooLarge);
    }
    if pointer % 512 != 0 {
        return blk_error_code(crate::virtio_blk::BlkError::MisalignedBuffer);
    }
    let length = (count * 512) as usize;
    if pointer.checked_add(length as u64).is_none() {
        return E_BAD_POINTER;
    }
    let mut buffer = BlockBuffer([0u8; 8 * 512]);
    let slice = &mut buffer.0[..length];
    let result = if operation == 0 {
        let out = match crate::virtio_blk::read_sectors(lba, slice) {
            Ok(()) => 0u64,
            Err(error) => blk_error_code(error),
        };
        if out == 0 {
            if copy_to_user(pointer, slice).is_err() {
                E_BAD_POINTER
            } else {
                0
            }
        } else {
            out
        }
    } else {
        if copy_from_user(slice, pointer).is_err() {
            E_BAD_POINTER
        } else {
            match crate::virtio_blk::write_sectors(lba, slice) {
                Ok(()) => 0,
                Err(error) => blk_error_code(error),
            }
        }
    };
    if result != 0 {
        kprintln!(
            "FORGEFRAME: m3c syscall block refused pid={} op={} lba={} sectors={} ret={}",
            active_pid(),
            operation,
            lba,
            count,
            result as i64
        );
    }
    result
}

fn syscall_exit(status: u64) -> ! {
    if crate::sched::current_pid().is_some() {
        crate::sched::syscall_exit_current(status)
    }
    current_mut().outcome = Some(Outcome::Exited(status));
    resume_kernel(0)
}

/// Rust side of SYSCALL.
///
/// Runs on the process kernel stack with IF clear. It validates all user
/// pointers, copies through the fixed kernel buffer, and checks the saved
/// return RIP in RCX immediately before returning to the assembly stub for
/// SYSRET. A bad return address kills only this process.
///
/// Interrupts are never re-enabled in this handler or any syscall it calls:
/// IF stays clear from SYSCALL entry (IA32_FMASK) through normal SYSRET
/// return. A yielding, blocking or exiting process switches away through the
/// scheduler; the next process enters ring 3 with IF=1 through its iretq
/// frame, and the idle loop enables IF only around hlt.
#[no_mangle]
pub extern "C" fn forgeframe_syscall_dispatch(frame: *mut SyscallFrame) -> u64 {
    // SAFETY: the assembly stub pushed a 128-byte aligned frame on the process
    // kernel stack and passes its address; interrupts are disabled.
    let frame = unsafe { &mut *frame };
    let number = frame.rax;
    let scheduled = crate::sched::current_pid().is_some();
    if scheduled {
        crate::sched::note_syscall(number);
    }
    let result = match number {
        SYS_EXIT => syscall_exit(frame.rdi),
        SYS_WRITE => {
            if scheduled {
                crate::sched::syscall_write_current(frame)
            } else {
                syscall_write(frame.rdi, frame.rsi, frame.rdx)
            }
        }
        SYS_READ => {
            if scheduled {
                crate::sched::syscall_read_current(frame)
            } else {
                E_NOT_PERMITTED
            }
        }
        SYS_OPEN => {
            if scheduled {
                crate::sched::syscall_vfs_current(frame, SYS_OPEN)
            } else {
                E_NOT_PERMITTED
            }
        }
        SYS_CLOSE => {
            if scheduled {
                crate::sched::syscall_close_current(frame)
            } else {
                E_NOT_PERMITTED
            }
        }
        SYS_PIPE => {
            if scheduled {
                crate::sched::syscall_pipe_current(frame)
            } else {
                E_NOT_PERMITTED
            }
        }
        SYS_SPAWN_STDIO => {
            if scheduled {
                crate::sched::syscall_spawn_stdio_current(frame)
            } else {
                E_NOT_PERMITTED
            }
        }
        SYS_KILL => {
            if scheduled {
                crate::sched::syscall_kill_current(frame)
            } else {
                E_NOT_PERMITTED
            }
        }
        SYS_SHUTDOWN => {
            if scheduled {
                crate::sched::syscall_shutdown_current(frame)
            } else {
                E_NOT_PERMITTED
            }
        }
        SYS_PROCESS_LIST => {
            if scheduled {
                crate::sched::syscall_process_list_current(frame)
            } else {
                E_NOT_PERMITTED
            }
        }
        SYS_WAIT_EVENT => {
            if scheduled {
                crate::sched::syscall_wait_event_current(frame)
            } else {
                E_NOT_PERMITTED
            }
        }
        SYS_WAIT_EVENT_NS => {
            if scheduled {
                crate::sched::syscall_wait_event_ns_current(frame)
            } else {
                E_NOT_PERMITTED
            }
        }
        SYS_NET_INFO | SYS_ICMP_ECHO | SYS_DNS_RESOLVE => {
            if scheduled {
                crate::sched::syscall_net_current(frame, number)
            } else {
                E_NOT_PERMITTED
            }
        }
        SYS_UNLINK | SYS_MKDIR | SYS_RMDIR | SYS_RENAME | SYS_FSYNC | SYS_CHDIR
        | SYS_READDIR_FD | SYS_STAT | SYS_SET_ATTR => {
            if scheduled {
                crate::sched::syscall_vfs_current(frame, number)
            } else {
                E_NOT_PERMITTED
            }
        }
        SYS_SPAWN => {
            if scheduled {
                crate::sched::syscall_spawn_current(frame)
            } else {
                E_NOT_PERMITTED
            }
        }
        SYS_SHM_CREATE | SYS_SHM_MAP | SYS_SHM_UNMAP | SYS_HANDLE_CLOSE | SYS_CHANNEL_OPEN
        | SYS_CHANNEL_SEND | SYS_CHANNEL_RECV | SYS_FB_MAP | SYS_SHM_SIZE | SYS_SHM_SEAL_RO => {
            if scheduled {
                crate::sched::syscall_ipc_current(frame, number)
            } else {
                E_NOT_PERMITTED
            }
        }
        SYS_SLEEP => {
            if scheduled {
                crate::sched::syscall_sleep_current(frame, frame.rdi)
            } else {
                E_NOT_PERMITTED
            }
        }
        SYS_MAP_ANON | SYS_UNMAP_ANON => {
            if scheduled {
                crate::sched::syscall_anon_current(frame, number)
            } else {
                E_NOT_PERMITTED
            }
        }
        SYS_INPUT_READ => {
            if scheduled {
                crate::sched::syscall_input_current(frame)
            } else {
                E_NOT_PERMITTED
            }
        }
        SYS_INPUT_READ_BATCH => {
            if scheduled {
                crate::sched::syscall_input_batch_current(frame)
            } else {
                E_NOT_PERMITTED
            }
        }
        SYS_GETPID => {
            if scheduled {
                crate::sched::syscall_getpid_current()
            } else {
                E_NOT_PERMITTED
            }
        }
        SYS_CLOCK_NS => {
            if scheduled {
                crate::timer::clock_ns()
            } else {
                E_NOT_PERMITTED
            }
        }
        SYS_WAIT_NOHANG => {
            if scheduled {
                crate::sched::syscall_wait_nohang_current(frame)
            } else {
                E_NOT_PERMITTED
            }
        }
        SYS_YIELD => {
            if scheduled {
                crate::sched::syscall_yield_current(frame);
            }
            0
        }
        SYS_WAIT => {
            if scheduled {
                crate::sched::syscall_wait_current(frame)
            } else {
                E_NOT_PERMITTED
            }
        }
        SYS_READDIR => {
            if scheduled {
                crate::sched::syscall_readdir_current(frame)
            } else {
                E_NOT_PERMITTED
            }
        }
        SYS_SYSINFO => {
            if scheduled {
                crate::sched::syscall_sysinfo_current(frame)
            } else {
                E_NOT_PERMITTED
            }
        }
        #[cfg(feature = "m3c-gate-test")]
        SYS_BLOCK => {
            if scheduled {
                syscall_block(frame)
            } else {
                E_NOT_PERMITTED
            }
        }
        _ => {
            kprintln!(
                "FORGEFRAME: m2a syscall unknown pid={} number={} ret=-1",
                active_pid(),
                number
            );
            E_INVALID_ARGUMENT
        }
    };
    if scheduled {
        crate::sched::note_syscall_result(number, result);
    }

    // Test-only injection: force a non-canonical saved RCX so the return path
    // check is exercised by a real SYSCALL/SYSRET attempt.
    if !scheduled && current().inject_noncanonical_return {
        frame.rcx = NONCANONICAL_RETURN;
    }

    // Last check before the stub restores registers and executes SYSRET.
    let return_rip = frame.rcx;
    let canonical = paging::is_canonical(return_rip);
    let user_half = return_rip < paging::USER_ADDRESS_LIMIT;
    if !canonical || !user_half {
        let pid = active_pid();
        let reason = if !canonical {
            "noncanonical-return"
        } else {
            "kernel-return"
        };
        kprintln!(
            "FORGEFRAME: m2a SYSRET refused pid={} rc=0x{:016x} canonical={} user-half={} action=kill-process reason={} (Intel SYSRET would raise #GP in ring 0)",
            pid,
            return_rip,
            yes_no(canonical),
            yes_no(user_half),
            reason
        );
        if scheduled {
            crate::sched::kill_current_scheduled(reason)
        }
        current_mut().outcome = Some(Outcome::Killed(reason));
        resume_kernel(0);
    }
    result
}

/// Print one ring-3 fault, mark the process killed, and resume the kernel.
///
/// Never returns to the user program. The kernel tears down the address space
/// after the main kernel stack is active again.
pub fn handle_user_fault(frame: &ExceptionFrame, cr2_capture: u64) -> ! {
    let scheduled = crate::sched::current_pid().is_some();
    let pid = active_pid();
    let vector = frame.vector;
    let is_page_fault = vector == 14;
    let name = vector_name(vector);
    let address = if is_page_fault && cr2_capture != u64::MAX {
        cr2_capture
    } else {
        frame.rip
    };
    let source = if is_page_fault && cr2_capture != u64::MAX {
        "cr2"
    } else {
        "rip"
    };
    let error = frame.error_code;
    let reason = if is_page_fault {
        if address >= USER_STACK_GUARD_START && address < USER_STACK_GUARD_END {
            "user-stack-guard"
        } else if address >= paging::USER_ADDRESS_LIMIT {
            "kernel-address"
        } else if error & 1 == 0 && error & 2 != 0 {
            "unmapped-write"
        } else if error & 1 == 0 {
            "unmapped-access"
        } else if error & 16 != 0 {
            "user-fetch-denied"
        } else if error & 2 != 0 {
            "user-write-denied"
        } else {
            "page-fault"
        }
    } else if vector == 0 {
        "divide-error"
    } else {
        name
    };
    kprintln!(
        "FORGEFRAME: m2a user fault pid={} kind={} vector={} error=0x{:016x} rip=0x{:016x} address=0x{:016x} address-source={} reason={} cs=0x{:04x}",
        pid,
        name,
        vector,
        error,
        frame.rip,
        address,
        source,
        reason,
        frame.cs & 0xffff
    );
    crate::heap::leave_interrupt_context();
    if scheduled {
        crate::sched::kill_current_scheduled(reason)
    }
    current_mut().outcome = Some(Outcome::Killed(reason));
    resume_kernel(0)
}

#[derive(Clone, Copy)]
pub struct ProcessResources {
    pub user_frames: [u64; MAX_USER_FRAMES],
    pub user_frame_count: usize,
    pub kernel_stack_frames: [u64; PROCESS_KERNEL_STACK_PAGES as usize],
    pub table_frames: [u64; paging::MAX_PROCESS_TABLES],
    pub table_frame_count: usize,
}

impl ProcessResources {
    pub const fn empty() -> Self {
        Self {
            user_frames: [0; MAX_USER_FRAMES],
            user_frame_count: 0,
            kernel_stack_frames: [0; PROCESS_KERNEL_STACK_PAGES as usize],
            table_frames: [0; paging::MAX_PROCESS_TABLES],
            table_frame_count: 0,
        }
    }

    /// Drop all recorded frame ownership without freeing frames. Used after a
    /// scratch `ProcessImage` copies its resources into a PCB so the scratch
    /// cannot look like a second owner.
    pub fn clear_ownership(&mut self) {
        for frame in self.user_frames.iter_mut() {
            *frame = 0;
        }
        for frame in self.kernel_stack_frames.iter_mut() {
            *frame = 0;
        }
        for frame in self.table_frames.iter_mut() {
            *frame = 0;
        }
        self.user_frame_count = 0;
        self.table_frame_count = 0;
    }
}

/// A fully built address space and its owned frames. The caller decides when
/// to run or reap it; drop does not free frames.
pub struct ProcessImage {
    pub pid: u64,
    pub root: u64,
    pub entry: u64,
    pub resources: ProcessResources,
}

impl ProcessImage {
    pub const EMPTY: Self = Self {
        pid: 0,
        root: 0,
        entry: 0,
        resources: ProcessResources::empty(),
    };
}

pub enum CreateError {
    OutOfFrames,
    MapFailed(u64),
    Refused(&'static str),
    Invariant(&'static str),
}

/// Allocate a fresh non-zero pid, skipping any value still present in the
/// scheduler table (including zombies, so a pid is never reused while one
/// exists).
pub fn allocate_pid() -> u64 {
    loop {
        let pid = NEXT_PID.fetch_add(1, Ordering::SeqCst);
        if pid != 0 && !crate::sched::pid_in_use(pid) {
            return pid;
        }
    }
}

fn alloc_zeroed_frame_checked(hhdm: u64) -> Option<u64> {
    let frame = frames::alloc_frame()?;
    // SAFETY: fresh frame owned by this builder; HHDM covers managed frames.
    unsafe {
        core::ptr::write_bytes((hhdm + frame) as *mut u8, 0, 4096);
    }
    Some(frame)
}

fn fill_table_frames(resources: &mut ProcessResources, tables: &paging::ProcessTables) {
    let frames = tables.table_frames();
    resources.table_frame_count = frames.len();
    for (index, frame) in frames.iter().enumerate() {
        resources.table_frames[index] = *frame;
    }
}

/// Return every frame listed in `resources` to the frame allocator.
///
/// Allocation zeroes before mapping; teardown frees without zeroing. This
/// function performs no allocation and must run outside interrupt context.
pub fn release_resources(resources: &ProcessResources) -> (u64, u64) {
    let mut freed = 0u64;
    let mut failed = 0u64;
    let mut free_one = |frame: u64| {
        if frame == 0 {
            return;
        }
        match frames::free_frame(frame) {
            Ok(()) => freed += 1,
            Err(_) => failed += 1,
        }
    };
    for frame in &resources.user_frames[..resources.user_frame_count] {
        free_one(*frame);
    }
    for frame in &resources.kernel_stack_frames {
        free_one(*frame);
    }
    for frame in &resources.table_frames[..resources.table_frame_count] {
        free_one(*frame);
    }
    (freed, failed)
}

pub fn log_process_teardown(
    pid: u64,
    resources: &ProcessResources,
    freed_frames: u64,
    failed_frames: u64,
) {
    let free_after = frames::stats().map(|stats| stats.free).unwrap_or(0);
    kprintln!(
        "FORGEFRAME: m2a process teardown pid={} freed-frames={} user-frames={} kernel-stack-frames={} table-frames={} failed={} frames-free={}",
        pid,
        freed_frames,
        resources.user_frame_count,
        PROCESS_KERNEL_STACK_PAGES,
        resources.table_frame_count,
        failed_frames,
        free_after
    );
}

fn cleanup_partial(resources: &mut ProcessResources, tables: &paging::ProcessTables) {
    fill_table_frames(resources, tables);
    let _ = release_resources(resources);
}

/// Validate and build one address space from a static ELF64 image. This is the
/// only creation path for both the legacy single-process runner and the M2C
/// scheduler. Interrupts must already be disabled. Validation happens before
/// any frame or page-table allocation; allocation failures free every frame
/// already acquired before returning.
pub fn create_process_image(
    name: &'static str,
    elf_label: &'static str,
    image: &[u8],
    case: u64,
    slot: usize,
    args_page: Option<&[u8; USER_ARG_PAGE_SIZE]>,
    out: &mut ProcessImage,
) -> Result<(), CreateError> {
    if !INITIALIZED.load(Ordering::SeqCst) {
        return Err(CreateError::Invariant("process-subsystem-uninitialised"));
    }
    let Some(hhdm) = limine::hhdm_offset() else {
        return Err(CreateError::Invariant("no-hhdm"));
    };
    let Some(kernel_root) = paging::kernel_root() else {
        return Err(CreateError::Invariant("no-kernel-root"));
    };
    if slot >= PROCESS_KERNEL_STACK_SLOTS {
        return Err(CreateError::Invariant("bad-kernel-stack-slot"));
    }
    // Validate the whole untrusted image before the first page-table frame or
    // user-frame allocation. A refusal leaves frame and heap state unchanged.
    let validated = elf::validate(image, USER_ARG_BASE, USER_STACK_TOP)
        .map_err(CreateError::Refused)?;

    let pid = allocate_pid();
    kprintln!(
        "FORGEFRAME: m2a process create pid={} name={} case={} elf={}",
        pid,
        name,
        case,
        elf_label
    );

    let kstack_guard = kernel_stack_guard_start(slot);
    let kstack_base = kernel_stack_base(slot);
    let kstack_top = kernel_stack_top(slot);

    // SAFETY: single core, interrupts disabled, frame allocator published and
    // kernel root installed. The new process root shares the kernel upper half.
    let Some(mut tables) = (unsafe { paging::ProcessTables::new_process(hhdm, kernel_root) }) else {
        return Err(CreateError::OutOfFrames);
    };
    out.resources = ProcessResources::empty();

    // 64 KiB user stack: sixteen writable, non-executable pages (zeroed).
    let mut stack_frames = [0u64; USER_STACK_PAGES as usize];
    let mut stack_count = 0usize;
    for index in 0..USER_STACK_PAGES as usize {
        let Some(frame) = alloc_zeroed_frame_checked(hhdm) else {
            for (slot, allocated) in stack_frames[..stack_count].iter().enumerate() {
                out.resources.user_frames[slot] = *allocated;
            }
            out.resources.user_frame_count = stack_count;
            cleanup_partial(&mut out.resources, &tables);
            return Err(CreateError::OutOfFrames);
        };
        let virt = USER_STACK_BASE + index as u64 * 4096;
        if !tables.map_4k(virt, frame, true, true, true) {
            stack_frames[stack_count] = frame;
            stack_count += 1;
            for (slot, allocated) in stack_frames[..stack_count].iter().enumerate() {
                out.resources.user_frames[slot] = *allocated;
            }
            out.resources.user_frame_count = stack_count;
            cleanup_partial(&mut out.resources, &tables);
            return Err(CreateError::MapFailed(virt));
        }
        stack_frames[stack_count] = frame;
        stack_count += 1;
    }

    // Guarded per-process kernel stack in this slot's private window.
    for index in 0..PROCESS_KERNEL_STACK_PAGES as usize {
        let Some(frame) = alloc_zeroed_frame_checked(hhdm) else {
            cleanup_partial(&mut out.resources, &tables);
            return Err(CreateError::OutOfFrames);
        };
        let virt = kstack_base + index as u64 * 4096;
        if !tables.map_4k(virt, frame, true, true, false) {
            out.resources.kernel_stack_frames[index] = frame;
            cleanup_partial(&mut out.resources, &tables);
            return Err(CreateError::MapFailed(virt));
        }
        out.resources.kernel_stack_frames[index] = frame;
    }

    // The ELF loader is the only code that reads raw image bytes. It allocates
    // and zeroes each segment frame before mapping and copies p_filesz bytes.
    let loaded = match elf::load_into(image, &validated, hhdm, &mut tables) {
        Ok(loaded) => loaded,
        Err(elf::LoadError::OutOfFrames) => {
            cleanup_partial(&mut out.resources, &tables);
            return Err(CreateError::OutOfFrames);
        }
        Err(elf::LoadError::MapFailed(virt)) => {
            cleanup_partial(&mut out.resources, &tables);
            return Err(CreateError::MapFailed(virt));
        }
        Err(elf::LoadError::Refused(reason)) => {
            cleanup_partial(&mut out.resources, &tables);
            return Err(CreateError::Refused(reason));
        }
    };

    // Keep the established frame order: ELF pages first, then user stack,
    // then the optional M3E argument page.
    let mut user_frame_count = 0usize;
    for index in 0..loaded.frame_count {
        out.resources.user_frames[user_frame_count] = loaded.frames[index];
        user_frame_count += 1;
    }
    for (index, frame) in stack_frames.iter().enumerate() {
        out.resources.user_frames[user_frame_count + index] = *frame;
    }
    user_frame_count += USER_STACK_PAGES as usize;
    out.resources.user_frame_count = user_frame_count;

    if let Some(args) = args_page {
        let Some(arg_frame) = alloc_zeroed_frame_checked(hhdm) else {
            cleanup_partial(&mut out.resources, &tables);
            return Err(CreateError::OutOfFrames);
        };
        // Copy the kernel-built argument page before it becomes user-visible.
        let base = (hhdm + arg_frame) as *mut u8;
        for (index, byte) in args.iter().enumerate() {
            // SAFETY: arg_frame is freshly allocated zeroed memory mapped by the
            // direct map; index is bounded by USER_ARG_PAGE_SIZE.
            unsafe { core::ptr::write_volatile(base.add(index), *byte) };
        }
        if !tables.map_4k(USER_ARG_BASE, arg_frame, false, true, true) {
            out.resources.user_frames[user_frame_count] = arg_frame;
            out.resources.user_frame_count += 1;
            cleanup_partial(&mut out.resources, &tables);
            return Err(CreateError::MapFailed(USER_ARG_BASE));
        }
        out.resources.user_frames[user_frame_count] = arg_frame;
        out.resources.user_frame_count += 1;
    }

    // Both guards must be walked and absent through this process root.
    for (label, guard) in [
        ("user-stack-guard", USER_STACK_GUARD_START),
        ("kernel-stack-guard", kstack_guard),
    ] {
        let mapping = paging::probe_from(tables.root(), guard, Some(hhdm));
        if !mapping.walked || mapping.mapped {
            cleanup_partial(&mut out.resources, &tables);
            kprintln!(
                "FORGEFRAME: FATAL: m2a {} 0x{:016x} walked={} present={}",
                label,
                guard,
                yes_no(mapping.walked),
                yes_no(mapping.mapped)
            );
            halt_forever();
        }
    }

    if let Err(reason) = tables.verify_invariants() {
        cleanup_partial(&mut out.resources, &tables);
        kprintln!(
            "FORGEFRAME: FATAL: m2a address-space invariant failed pid={} reason={}",
            pid,
            reason
        );
        halt_forever();
    }
    let lower_pages = match tables.lower_leaf_pages() {
        Ok(count) => count,
        Err(reason) => {
            cleanup_partial(&mut out.resources, &tables);
            kprintln!(
                "FORGEFRAME: FATAL: m2a lower-half page walk failed pid={} reason={}",
                pid,
                reason
            );
            halt_forever();
        }
    };
    let expected_lower_pages = loaded.page_count
        + USER_STACK_PAGES as u32
        + if args_page.is_some() { 1 } else { 0 };
    if lower_pages != expected_lower_pages {
        cleanup_partial(&mut out.resources, &tables);
        kprintln!(
            "FORGEFRAME: FATAL: m2b process has {} lower-half pages, expected {} (elf {} + stack {} + args {})",
            lower_pages,
            expected_lower_pages,
            loaded.page_count,
            USER_STACK_PAGES,
            if args_page.is_some() { 1 } else { 0 }
        );
        halt_forever();
    }

    let mut image_ok = loaded.segment_count > 0;
    for segment in loaded.segments() {
        let (want_writable, want_no_execute) = match segment.perms() {
            "r--" => (false, true),
            "r-x" => (false, false),
            "rw-" => (true, true),
            _ => (true, false),
        };
        let mut page = segment.page_start;
        while page < segment.page_end {
            let mapping = paging::probe_from(tables.root(), page, Some(hhdm));
            if !mapping.walked
                || !mapping.mapped
                || !mapping.user
                || mapping.writable != want_writable
                || mapping.no_execute != want_no_execute
            {
                image_ok = false;
                break;
            }
            page += 4096;
        }
        if !image_ok {
            break;
        }
    }
    let mut stack_ok = true;
    for page in (USER_STACK_BASE..USER_STACK_TOP).step_by(4096) {
        let stack_map = paging::probe_from(tables.root(), page, Some(hhdm));
        if !(stack_map.walked
            && stack_map.mapped
            && stack_map.user
            && stack_map.writable
            && stack_map.no_execute)
        {
            stack_ok = false;
            break;
        }
    }
    let kernel_stack_map = paging::probe_from(tables.root(), kstack_base, Some(hhdm));
    let kernel_stack_ok = kernel_stack_map.walked
        && kernel_stack_map.mapped
        && !kernel_stack_map.user
        && kernel_stack_map.writable
        && kernel_stack_map.no_execute;
    let arg_ok = if args_page.is_some() {
        let arg_map = paging::probe_from(tables.root(), USER_ARG_BASE, Some(hhdm));
        arg_map.walked
            && arg_map.mapped
            && arg_map.user
            && !arg_map.writable
            && arg_map.no_execute
    } else {
        true
    };
    if !image_ok || !stack_ok || !kernel_stack_ok || !arg_ok {
        cleanup_partial(&mut out.resources, &tables);
        kprintln!(
            "FORGEFRAME: FATAL: m2b process mapping permissions pid={} image-ok={} stack-ok={} kernel-stack-ok={} arg-ok={}",
            pid,
            yes_no(image_ok),
            yes_no(stack_ok),
            yes_no(kernel_stack_ok),
            yes_no(arg_ok)
        );
        halt_forever();
    }

    kprintln!(
        "FORGEFRAME: m2b load pid={} name={} elf={} entry=0x{:016x} bytes={} segments={} pages={}",
        pid,
        name,
        elf_label,
        loaded.entry,
        loaded.file_bytes,
        loaded.segment_count,
        loaded.page_count
    );
    for (index, segment) in loaded.segments().iter().enumerate() {
        kprintln!(
            "FORGEFRAME: m2b segment pid={} elf={} index={} flags=0x{:x} perms={} offset=0x{:x} vaddr=0x{:016x} map-start=0x{:016x} map-end=0x{:016x} filesz={} memsz={} pages={}",
            pid,
            elf_label,
            index,
            segment.flags,
            segment.perms(),
            segment.offset,
            segment.vaddr,
            segment.page_start,
            segment.page_end,
            segment.filesz,
            segment.memsz,
            segment.pages
        );
    }
    kprintln!(
        "FORGEFRAME: m2a address space pid={} root=0x{:x} elf={} entry=0x{:016x} segments={} lower-pages={} stack=0x{:016x}..0x{:016x} perms=rw-nx-user guard=0x{:016x}..0x{:016x} present=no kernel-stack=0x{:016x}..0x{:016x} pages={} perms=rw-nx-supervisor guard=0x{:016x}..0x{:016x} present=no table-frames={} user-frames={} kernel-stack-frames={} w-x=ok",
        pid,
        tables.root(),
        elf_label,
        loaded.entry,
        loaded.segment_count,
        lower_pages,
        USER_STACK_BASE,
        USER_STACK_TOP,
        USER_STACK_GUARD_START,
        USER_STACK_GUARD_END,
        kstack_base,
        kstack_top,
        PROCESS_KERNEL_STACK_PAGES,
        kstack_guard,
        kstack_base,
        tables.table_frame_count(),
        user_frame_count,
        PROCESS_KERNEL_STACK_PAGES
    );

    if let Some(args) = args_page {
        let argc = u64::from_le_bytes([
            args[8], args[9], args[10], args[11], args[12], args[13], args[14], args[15],
        ]);
        let magic_ok = args[0..8] == *b"FFARGV1\0";
        kprintln!(
            "FORGEFRAME: m3e arg-page pid={} base=0x{:016x} end=0x{:016x} perms=r-- user=yes nx=yes guard=0x{:016x}..0x{:016x} guard-present=no magic=FFARGV1 magic-ok={} argc={} frame=0x{:x}",
            pid,
            USER_ARG_BASE,
            USER_ARG_END,
            USER_STACK_GUARD_START,
            USER_STACK_GUARD_END,
            yes_no(magic_ok),
            argc,
            out.resources.user_frames[user_frame_count - 1]
        );
    }

    fill_table_frames(&mut out.resources, &tables);
    out.pid = pid;
    out.root = tables.root();
    out.entry = loaded.entry;
    Ok(())
}

/// Validate one ELF image as the loader would, without allocating a process or
/// any frames. The M2B malformed-file gate calls this for every broken fixture.
#[cfg(feature = "m2b-gate-test")]
pub fn validate_elf(image: &[u8]) -> Result<(), &'static str> {
    elf::validate(image, USER_ARG_BASE, USER_STACK_TOP).map(|_| ())
}

/// Run one test process from the embedded multi-case ELF.
#[cfg_attr(
    not(any(feature = "m2a-gate-test", feature = "m2b-gate-test")),
    allow(dead_code)
)]
pub fn run_user(name: &'static str, case: u64, inject_noncanonical_return: bool) -> ProcessResult {
    run_elf_process(name, "user.elf", USER_ELF, case, inject_noncanonical_return)
}

/// Create, load, run and tear down one legacy static ELF64 process. One process
/// at a time, single core, interrupts disabled during setup and teardown.
fn run_elf_process(
    name: &'static str,
    elf_label: &'static str,
    image: &[u8],
    case: u64,
    inject_noncanonical_return: bool,
) -> ProcessResult {
    if !INITIALIZED.load(Ordering::SeqCst) {
        fatal("process subsystem is not initialised");
    }
    let Some(kernel_root) = paging::kernel_root() else {
        fatal("no kernel page-table root");
    };
    let saved_flags = cpu::read_rflags();
    cpu::disable_interrupts();
    let mut built = ProcessImage::EMPTY;
    match create_process_image(name, elf_label, image, case, 0, None, &mut built) {
        Ok(()) => {}
        Err(CreateError::Refused(reason)) => {
            kprintln!(
                "FORGEFRAME: FATAL: m2b embedded elf invalid elf={} reason={}",
                elf_label,
                reason
            );
            halt_forever();
        }
        Err(CreateError::OutOfFrames) => fatal("frame allocator ran out while building a process"),
        Err(CreateError::MapFailed(virt)) => {
            kprintln!(
                "FORGEFRAME: FATAL: m2b could not map page virt=0x{:016x}",
                virt
            );
            halt_forever();
        }
        Err(CreateError::Invariant(reason)) => fatal(reason),
    }
    let pid = built.pid;
    let root = built.root;
    let entry = built.entry;

    *current_mut() = CurrentProcess {
        pid,
        root,
        inject_noncanonical_return,
        outcome: None,
    };

    // TSS.rsp0 catches ring-3 interrupts and faults on the guarded kernel stack.
    // SYSCALL enters through the per-process SyscallState selected by GS.
    gdt::set_rsp0(PROCESS_KERNEL_STACK_TOP);
    if gdt::rsp0() != PROCESS_KERNEL_STACK_TOP {
        fatal("TSS rsp0 read-back failed");
    }
    // SAFETY: single core, IF clear; the legacy runner is not concurrent with
    // the scheduler, so it owns this one static syscall state.
    unsafe {
        LEGACY_SYSCALL_STATE.user_rsp = 0;
        LEGACY_SYSCALL_STATE.kernel_rsp = PROCESS_KERNEL_STACK_TOP;
    }
    let legacy_state_pointer = core::ptr::addr_of!(LEGACY_SYSCALL_STATE) as u64;
    set_user_gs_state(legacy_state_pointer);

    // SAFETY: every mapping used by the kernel after this switch is in the
    // shared supervisor half; the process root was built and verified above.
    unsafe { cpu::write_cr3(root) };
    if cpu::read_cr3() != root {
        fatal("process CR3 did not become active");
    }

    // Exercise the explicit copy-out helper and seed the return slot at the
    // initial user RSP. SMAP, when active, requires STAC/CLAC around this copy.
    if let Err(reason) = copy_to_user(USER_STACK_TOP - 8, &[0u8; 8]) {
        kprintln!(
            "FORGEFRAME: FATAL: m2a copy_to_user seed failed pid={} reason={}",
            pid,
            reason
        );
        halt_forever();
    }

    // Interrupts stay disabled in ring 0 until iretq loads user RFLAGS with
    // IF=1; the timer can then fire in ring 3 on TSS.rsp0.
    // SAFETY: entry address, user stack and argument are the verified process
    // layout, and the saved kernel continuation is on the main kernel stack.
    let _resume_value = unsafe { forgeframe_enter_user(entry, USER_STACK_TOP - 8, case) };

    // Back on the main kernel stack. Switch to the kernel root before freeing
    // any process table or data frame.
    // SAFETY: the kernel root maps the running kernel stack and code.
    unsafe { cpu::write_cr3(kernel_root) };
    if cpu::read_cr3() != kernel_root {
        fatal("kernel CR3 did not restore after process");
    }
    cpu::disable_interrupts();
    gdt::set_rsp0(0);
    set_user_gs_state(0);

    let outcome = match current().outcome {
        Some(outcome) => outcome,
        None => fatal("process returned to the kernel without an exit or fault"),
    };
    match outcome {
        Outcome::Exited(status) => {
            kprintln!(
                "FORGEFRAME: m2a process exit pid={} name={} status={}",
                pid,
                name,
                status
            );
        }
        Outcome::Killed(reason) => {
            kprintln!(
                "FORGEFRAME: m2a process killed pid={} name={} reason={}",
                pid,
                name,
                reason
            );
        }
    }

    // Tear down outside interrupt context on the kernel root. Teardown frees
    // frames without zeroing; the next allocation zeroes before mapping.
    let (freed_frames, failed_frames) = release_resources(&built.resources);
    *current_mut() = CurrentProcess {
        pid: 0,
        root: 0,
        inject_noncanonical_return: false,
        outcome: None,
    };
    log_process_teardown(pid, &built.resources, freed_frames, failed_frames);
    if failed_frames != 0 {
        kprintln!(
            "FORGEFRAME: FATAL: m2a teardown failed to free {} frame(s) pid={}",
            failed_frames,
            pid
        );
        halt_forever();
    }

    cpu::restore_interrupts(saved_flags);
    ProcessResult {
        pid,
        name,
        outcome,
        #[cfg(feature = "m2b-gate-test")]
        user_frames: built.resources.user_frames,
        #[cfg(feature = "m2b-gate-test")]
        user_frame_count: built.resources.user_frame_count,
    }
}

/// Normal boot: load and run the embedded hello ELF once, prove status 0, and
/// return to the kernel so boot can continue to BOOT COMPLETE.
pub fn run_hello() {
    let result = run_elf_process("hello", "hello.elf", HELLO_ELF, 0, false);
    match result.outcome {
        Outcome::Exited(0) => {
            kprintln!(
                "FORGEFRAME: m2a hello PASS pid={} name={} status=0 continued-to-kernel=yes",
                result.pid,
                result.name
            );
        }
        other => {
            let status = match other {
                Outcome::Exited(code) => code,
                Outcome::Killed(reason) => {
                    kprintln!(
                        "FORGEFRAME: FATAL: m2a hello killed pid={} reason={}",
                        result.pid,
                        reason
                    );
                    halt_forever();
                }
            };
            kprintln!(
                "FORGEFRAME: FATAL: m2a hello exited with status {} pid={}",
                status,
                result.pid
            );
            halt_forever();
        }
    }
}
