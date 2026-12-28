//! Shared syscall helpers for the M2B/M2C/M3A/M3B/M3C/M3D user programs.
//!
//! Syscall surface: exit, write, read, yield, wait, open, close, readdir,
//! sysinfo, the M3D VFS calls (unlink, mkdir, rmdir, rename, fsync, chdir,
//! readdir_fd) and the M3C gate-only block helper. The kernel validates every
//! user pointer before copying and returns the documented negative error codes.

#![allow(dead_code)]

use core::arch::asm;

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
pub const SYS_STAT: u64 = 34;
pub const SYS_SHUTDOWN: u64 = 35;
pub const SYS_PROCESS_LIST: u64 = 36;
/// M5P event wait: wait_event(msg_ptr, msg_len, fds_ptr, fd_count, timeout).
pub const SYS_WAIT_EVENT: u64 = 37;
/// M4V event wait with a nanosecond deadline: same arguments as SYS_WAIT_EVENT,
/// but r8 is an absolute monotonic-nanosecond deadline (0 polls, u64::MAX no
/// timeout). syscall 37 is unchanged and reads no register beyond its five
/// documented arguments.
pub const SYS_WAIT_EVENT_NS: u64 = 46;
/// M5B-2 network syscalls. net_info(ptr, len) -> 0;
/// icmp_echo(addr, payload_len, timeout_ticks) -> round-trip ticks or error;
/// dns_resolve(name_ptr, name_len, out_ptr, timeout_ticks) -> address count or error.
pub const SYS_NET_INFO: u64 = 38;
pub const SYS_ICMP_ECHO: u64 = 39;
pub const SYS_DNS_RESOLVE: u64 = 40;
/// M6 set_attr: set FAT32 attributes on a `/disk` file or folder.
pub const SYS_SET_ATTR: u64 = 41;
/// M4V monotonic nanosecond clock: clock_ns() -> nanoseconds.
pub const SYS_CLOCK_NS: u64 = 43;
/// M4V anonymous memory: map_anon(pages) -> address or negative error;
/// unmap_anon(addr) -> 0 or negative error.
pub const SYS_MAP_ANON: u64 = 44;
pub const SYS_UNMAP_ANON: u64 = 45;
/// M4V read-only seal: shm_seal_ro(handle) -> 0, -1 bad handle, -3 writable mapping live.
pub const SYS_SHM_SEAL_RO: u64 = 47;
/// Clock source identifiers reported in SysInfo.clock_source.
pub const CLOCK_SOURCE_TSC: u64 = 1;
pub const CLOCK_SOURCE_TICKS: u64 = 2;
/// sleep() flags: bit 63 wakes on channel work, bit 62 makes the low 62 bits
/// an absolute monotonic-nanosecond deadline from clock_ns().
pub const SLEEP_WAKE_CHANNEL: u64 = 1 << 63;
pub const SLEEP_DEADLINE_NS: u64 = 1 << 62;
/// FAT32 attribute bits accepted by `set_attr` (other bits are refused).
pub const ATTR_READ_ONLY: u64 = 0x01;
pub const ATTR_HIDDEN: u64 = 0x02;
pub const ATTR_SYSTEM: u64 = 0x04;
/// M5B-2 network error codes (negative syscall returns).
pub const E_NET_INVALID: i64 = -1;
pub const E_NET_BAD_POINTER: i64 = -2;
pub const E_NET_NO_LINK: i64 = -20;
pub const E_NET_TIMEOUT: i64 = -21;
pub const E_NET_UNREACHABLE: i64 = -22;
pub const E_NET_UNCONFIGURED: i64 = -23;
pub const E_NET_BAD_NAME: i64 = -24;
pub const E_NET_NO_DATA: i64 = -25;
pub const E_NET_DNS_FAILURE: i64 = -26;
pub const E_NET_DNS_SEND: i64 = -27;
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
/// M4A blocking sleep: sleep(ticks).
pub const SYS_SLEEP: u64 = 27;
/// M4B compositor-only input read: input_read(event_ptr, 32, timeout_ticks).
/// `timeout_ticks` is 0 to block, or a bounded 100 Hz tick timeout.
pub const SYS_INPUT_READ: u64 = 28;
/// Compositor-only nonblocking batch input read.
pub const SYS_INPUT_READ_BATCH: u64 = 42;
/// Return value of a compositor input read whose bounded timeout expired.
pub const INPUT_READ_TIMEOUT: i64 = 2;
/// Special input_read timeout value that polls without blocking.
pub const INPUT_READ_POLL: u64 = u64::MAX;
/// M4C current process id: getpid() -> pid.
pub const SYS_GETPID: u64 = 29;
/// M4C non-blocking child poll: wait_nohang(pid, status_ptr).
pub const SYS_WAIT_NOHANG: u64 = 30;
/// M5A pipes and stdio redirection syscalls (single table in
/// docs/process-model.md).
/// pipe(fds_ptr) -> 0; writes two little-endian u64 fds (read, write).
pub const SYS_PIPE: u64 = 31;
/// spawn_stdio(path_ptr, path_len, argv_ptr, argc, stdio_ptr) -> child pid.
pub const SYS_SPAWN_STDIO: u64 = 32;
/// kill(pid) -> 0 when a parent kills its own direct child, else -3.
pub const SYS_KILL: u64 = 33;

/// M4B input event kinds and modifier bits (must match kernel/src/input.rs).
pub const INPUT_KEY_DOWN: u32 = 1;
pub const INPUT_KEY_UP: u32 = 2;
pub const INPUT_MOUSE_MOVE: u32 = 3;
pub const INPUT_MOUSE_DOWN: u32 = 4;
pub const INPUT_MOUSE_UP: u32 = 5;
pub const INPUT_MOUSE_WHEEL: u32 = 6;
pub const MOD_SHIFT: u32 = 1;
pub const MOD_CTRL: u32 = 2;
pub const MOD_ALT: u32 = 4;
pub const MOD_WIN: u32 = 8;
pub const INPUT_EVENT_BYTES: u64 = 32;
/// Maximum shared-memory object size (1920x1080 32-bit window buffer).
pub const SHM_MAX_OBJECT_BYTES: u64 = 8_294_400;

/// M4A message kinds and flags (must match kernel/src/ipc.rs).
pub const MSG_FLAG_PASS_HANDLE: u32 = 1;
/// M4D opt-in: the compositor routes pointer events to this window.
pub const MSG_FLAG_POINTER_EVENTS: u32 = 2;
/// M4C shell surface flags (frameless, no chrome, shell layer).
pub const MSG_FLAG_SHELL: u32 = 4;
pub const MSG_FLAG_SHELL_FLYOUT: u32 = 8;
pub const MSG_FLAG_INITIAL_HIDDEN: u32 = 16;
pub const MSG_WINDOW_CREATE: u32 = 1;
pub const MSG_WINDOW_DESTROY: u32 = 2;
pub const MSG_WINDOW_MOVE: u32 = 3;
pub const MSG_WINDOW_RESIZE: u32 = 4;
pub const MSG_WINDOW_RAISE: u32 = 5;
pub const MSG_WINDOW_SHOW: u32 = 6;
pub const MSG_BUFFER_UPDATE: u32 = 7;
pub const MSG_NOOP: u32 = 8;
/// M4D window title: up to 32 bytes packed little-endian in arg1..arg4.
pub const MSG_WINDOW_SET_TITLE: u32 = 9;
/// M4C shell/client messages.
pub const MSG_WINDOW_ACTIVATE: u32 = 10;
pub const MSG_WINDOW_MINIMIZE: u32 = 11;
pub const MSG_SHELL_HELLO: u32 = 12;
pub const MSG_TEST_NOTIFY: u32 = 13;
pub const MSG_SHELL_READY: u32 = 14;
pub const MSG_ACK: u32 = 0x8001;
pub const MSG_PEER_GONE: u32 = 0x8002;
/// Compositor -> focused client: one keyboard input event encoded in arg0..2.
pub const MSG_INPUT: u32 = 0x8003;
pub const MSG_WINDOW_STATE: u32 = 0x8004;
pub const MSG_SHELL_DISMISS: u32 = 0x8005;
pub const MSG_SHELL_COMMAND: u32 = 0x8006;
pub const MSG_SHELL_SCREEN: u32 = 0x8007;
pub const MSG_SHELL_NOTIFY: u32 = 0x8008;
pub const MSG_SHELL_REAP: u32 = 0x8009;
pub const MSG_SHELL_STATE_ACK: u32 = 0x800B;
/// M4H compositor -> client window close request: arg0 = window id.
pub const MSG_WINDOW_CLOSE: u32 = 0x800C;
/// M4H client -> compositor close acknowledgement: the client owns the close
/// (for example while prompting) and the compositor cancels its deadline.
pub const MSG_WINDOW_CLOSE_ACK: u32 = 0x800D;
/// M4J compositor -> client: clipboard reply. arg0 = bytes, arg1 = owner pid.
pub const MSG_CLIPBOARD_DATA: u32 = 0x800E;
/// M4J compositor -> client: close transient popups (context menus).
pub const MSG_POPUP_DISMISS: u32 = 0x800F;
/// M4J compositor -> client: desktop theme changed. arg0 = theme index
/// (0 = dark, 1 = light, 2 = high-contrast), arg1 = accent index,
/// arg2 = wallpaper mode (0 default, 1 solid), arg3 = solid colour 0xRRGGBB.
pub const MSG_THEME: u32 = 0x8010;
/// Compositor -> client: shared read-only UI font. flags has
/// MSG_FLAG_PASS_HANDLE when handle is a valid FFFONT2 shared object
/// (map it with SHM_MAP_FLAG_READ_ONLY). arg0 = display scale percent,
/// arg1 = font generation, arg2 = fallback reason code (0 = ok).
pub const MSG_FONT: u32 = 0x8011;
/// M4V-2 compositor -> client: shared read-only FFICON2 icon handle. Sent
/// after window-create ACK and on scale change. arg0 = display scale percent,
/// arg1 = icon generation, arg2 = fallback reason code (0 = ok), arg3 = bytes,
/// arg4 = pages, passed handle = shared blob.
pub const MSG_ICONS: u32 = 0x8012;
/// App query for the work area and cascade slot before creating a default window.
pub const MSG_SCREEN_QUERY: u32 = 0x8013;
/// Compositor reply to MSG_SCREEN_QUERY: arg0=width, arg1=work height,
/// arg2=scale percent, arg3=cascade slot.
pub const MSG_SCREEN_INFO: u32 = 0x8014;
/// M4J desktop clipboard service messages (client -> compositor).
/// SET: arg0 = length, passed handle = shared buffer with the text.
/// GET: arg0 = maximum length, passed handle = shared buffer to fill.
pub const MSG_CLIPBOARD_SET: u32 = 15;
pub const MSG_CLIPBOARD_GET: u32 = 16;
/// M4K client -> compositor settings change request (next free ID after 16).
/// arg0 = theme index, arg1 = accent index, arg2 = wallpaper mode
/// (0 default, 1 solid), arg3 = solid colour 0xRRGGBB.
pub const MSG_SETTINGS_CHANGE: u32 = 17;
pub const WALLPAPER_MODE_DEFAULT: u64 = 0;
pub const WALLPAPER_MODE_SOLID: u64 = 1;
/// M4J clipboard bound in bytes (one 4 KiB shared page).
pub const CLIPBOARD_MAX: usize = 4096;
/// M4J mouse button codes in input events (matches kernel src/input.rs).
pub const MOUSE_LEFT: u32 = 0;
pub const MOUSE_RIGHT: u32 = 1;
/// Test-only raw sector syscall in the reserved test range (0x7F00..=0x7FFF);
/// exists only in the M3C gate kernel image.
pub const SYS_BLOCK: u64 = 0x7F00;

// M3D open flags (rdx of SYS_OPEN). Flags 0 keeps the legacy read-only open.
pub const O_READ: u64 = 1;
pub const O_WRITE: u64 = 2;
pub const O_CREATE: u64 = 4;
pub const O_TRUNC: u64 = 8;
pub const O_APPEND: u64 = 16;
pub const O_DIRECTORY: u64 = 32;

pub const E_INVALID_ARGUMENT: i64 = -1;
pub const E_BAD_POINTER: i64 = -2;
pub const E_NOT_PERMITTED: i64 = -3;
pub const E_QUEUE_FULL: i64 = -4;
pub const E_NOT_FOUND: i64 = -5;
pub const E_NO_FDS: i64 = -6;
pub const E_EXISTS: i64 = -7;
pub const E_NOT_DIR: i64 = -8;
pub const E_IS_DIR: i64 = -9;
pub const E_NOT_EMPTY: i64 = -10;
pub const E_NO_SPACE: i64 = -11;
pub const E_TOO_LARGE: i64 = -12;
pub const E_BROKEN_PIPE: i64 = -13;
pub const E_IO: i64 = -14;
pub const E_BLK_PAST_END: i64 = -4;
pub const E_BLK_ZERO_LENGTH: i64 = -5;
pub const E_BLK_BAD_ALIGNMENT: i64 = -6;
pub const E_BLK_TOO_LARGE: i64 = -10;

/// Read-only kernel figures copied out by `SYS_SYSINFO` (M3B). The layout
/// matches `process::SysInfo` in the kernel; all fields are little-endian u64.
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
    /// M5A wall clock from the kernel RTC and tick count.
    pub wall_time_seconds: u64,
    pub wall_time_fraction_ticks: u64,
    pub timezone_offset_minutes: i64,
    pub wall_time_rtc_valid: u64,
    /// Serial bytes dropped after the bounded transmit wait timed out.
    pub serial_dropped: u64,
    /// M5B network counters.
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
    /// M5B-2 dynamic network configuration for the taskbar icon.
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
    /// M4V high-resolution clock source and rate in hertz.
    pub clock_source: u64,
    pub clock_hz: u64,
}

/// M5B-2 read-only network snapshot copied out by `SYS_NET_INFO` (536 bytes).
/// Layout matches `process::NetInfo` in the kernel; all fields are u64 LE.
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

impl NetInfo {
    pub const ZERO: Self = Self {
        link: 0, state: 0, mac: 0, ipv4: 0, netmask: 0, gateway: 0, dns: 0,
        dhcp_server: 0, dhcp_enabled: 0, lease_seconds: 0, lease_remaining_ticks: 0,
        lease_t1_ticks: 0, lease_t2_ticks: 0, lease_start_epoch: 0, lease_expires_epoch: 0,
        rx_frames: 0, tx_frames: 0, rx_dropped: 0, bad_checksum: 0, malformed: 0,
        arp_requests: 0, arp_replies: 0, arp_cache_hits: 0, arp_cache_misses: 0,
        arp_expired: 0, fragments_refused: 0, dhcp_tx: 0, dhcp_rx: 0, dhcp_offers: 0,
        dhcp_acks: 0, dhcp_naks: 0, dhcp_bad_xid: 0, dhcp_bad_mac: 0, dhcp_bad_option: 0,
        dhcp_oversize: 0, dhcp_missing_end: 0, dhcp_bad_type: 0, dhcp_drops: 0,
        dhcp_timeouts: 0, dhcp_fallbacks: 0, dhcp_renewals: 0, dhcp_rebinds: 0,
        dhcp_expired: 0, udp_tx: 0, udp_rx: 0, udp_bad_checksum: 0, udp_queue_drops: 0,
        udp_no_port: 0, udp_unreachable_sent: 0, udp_malformed: 0, udp_tx_drops: 0,
        dns_queries: 0, dns_replies: 0, dns_retries: 0, dns_timeouts: 0, dns_bad_id: 0,
        dns_bad_source: 0, dns_drops_format: 0, dns_cache_hits: 0, dns_cache_misses: 0,
        dns_cache_expired: 0, dns_cache_evictions: 0, dns_cache_entries: 0,
        icmp_echo_sent: 0, icmp_echo_replies: 0, icmp_unreachable_rx: 0,
        icmp_unreachable_sent: 0,
    };
}

/// Fixed 32-byte M4B input event; layout matches kernel/src/input.rs.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct InputEvent {
    pub kind: u32,
    pub mods: u32,
    pub code: u32,
    pub value: i32,
    pub dx: i32,
    pub dy: i32,
    pub reserved: u64,
}

impl InputEvent {
    pub const EMPTY: Self = Self {
        kind: 0,
        mods: 0,
        code: 0,
        value: 0,
        dx: 0,
        dy: 0,
        reserved: 0,
    };
}

/// Fixed 64-byte M4A channel message; layout matches kernel/src/ipc.rs.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Message {
    pub kind: u32,
    pub flags: u32,
    pub sender_pid: u64,
    pub arg0: u64,
    pub arg1: u64,
    pub arg2: u64,
    pub arg3: u64,
    pub arg4: u64,
    pub handle: u64,
}

impl Message {
    pub const EMPTY: Self = Self {
        kind: 0,
        flags: 0,
        sender_pid: 0,
        arg0: 0,
        arg1: 0,
        arg2: 0,
        arg3: 0,
        arg4: 0,
        handle: 0,
    };
}

/// Framebuffer geometry copied out by `SYS_FB_MAP` (96 bytes).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct FbInfo {
    pub base: u64,
    pub width: u64,
    pub height: u64,
    pub pitch: u64,
    pub bpp: u64,
    pub red_size: u64,
    pub red_shift: u64,
    pub green_size: u64,
    pub green_shift: u64,
    pub blue_size: u64,
    pub blue_shift: u64,
    pub reserved: u64,
}

impl FbInfo {
    pub const ZERO: Self = Self {
        base: 0,
        width: 0,
        height: 0,
        pitch: 0,
        bpp: 0,
        red_size: 0,
        red_shift: 0,
        green_size: 0,
        green_shift: 0,
        blue_size: 0,
        blue_shift: 0,
        reserved: 0,
    };
}

impl SysInfo {
    pub const ZERO: Self = Self {
        free_frames: 0,
        total_frames: 0,
        allocated_frames: 0,
        heap_in_use_bytes: 0,
        heap_mapped_bytes: 0,
        ticks: 0,
        tick_hz: 0,
        idle_halts: 0,
        console_blocks: 0,
        console_overflow: 0,
        shell_restarts: 0,
        max_shell_restarts: 0,
        console_pushed: 0,
        display_scale_percent: 100,
        wall_time_seconds: 0,
        wall_time_fraction_ticks: 0,
        timezone_offset_minutes: 0,
        wall_time_rtc_valid: 0,
        serial_dropped: 0,
        net_rx_frames: 0,
        net_tx_frames: 0,
        net_rx_dropped: 0,
        net_bad_checksum: 0,
        net_malformed: 0,
        net_arp_requests: 0,
        net_arp_replies: 0,
        net_arp_cache_hits: 0,
        net_arp_cache_misses: 0,
        net_arp_expired: 0,
        net_fragments_refused: 0,
        net_link_up: 0,
        net_config_state: 0,
        net_ipv4: 0,
        net_netmask: 0,
        net_gateway: 0,
        net_dns: 0,
        net_dhcp_server: 0,
        net_lease_seconds: 0,
        net_lease_remaining_ticks: 0,
        net_dhcp_enabled: 0,
        clock_source: 0,
        clock_hz: 0,
    };
}

#[inline(always)]
pub unsafe fn syscall3(number: u64, a0: u64, a1: u64, a2: u64) -> u64 {
    let result: u64;
    // SAFETY: the caller owns the syscall contract.
    unsafe {
        asm!(
            "syscall",
            inlateout("rax") number => result,
            in("rdi") a0,
            in("rsi") a1,
            in("rdx") a2,
            lateout("rcx") _,
            lateout("r11") _,
            options(nostack)
        );
    }
    result
}

pub fn write_bytes(ptr: u64, len: u64) -> i64 {
    // SAFETY: the caller passes a pointer into this image or stack.
    unsafe { syscall3(SYS_WRITE, 1, ptr, len) as i64 }
}

pub fn write(fd: u64, bytes: &[u8]) -> i64 {
    // SAFETY: `bytes` is a live user pointer and the kernel validates it.
    unsafe { syscall3(SYS_WRITE, fd, bytes.as_ptr() as u64, bytes.len() as u64) as i64 }
}

pub fn yield_now() -> i64 {
    // SAFETY: yield takes no arguments; the kernel returns 0 after rescheduling.
    unsafe { syscall3(SYS_YIELD, 0, 0, 0) as i64 }
}

pub fn wait(pid: u64, status_ptr: u64) -> i64 {
    // SAFETY: the kernel validates `status_ptr` before writing through it.
    unsafe { syscall3(SYS_WAIT, pid, status_ptr, 0) as i64 }
}

pub fn getpid() -> i64 {
    // SAFETY: no pointers; returns the calling process id.
    unsafe { syscall3(SYS_GETPID, 0, 0, 0) as i64 }
}

/// Poll a child without blocking: 0 = reaped, 1 = still running, <0 = error.
pub fn wait_nohang(pid: u64, status_ptr: u64) -> i64 {
    // SAFETY: the kernel validates `status_ptr` before writing through it.
    unsafe { syscall3(SYS_WAIT_NOHANG, pid, status_ptr, 0) as i64 }
}

pub fn open(path: &[u8]) -> i64 {
    // SAFETY: `path` is a live user slice and the kernel validates its bounds.
    unsafe { syscall3(SYS_OPEN, path.as_ptr() as u64, path.len() as u64, 0) as i64 }
}

/// Open with explicit M3D flags (O_READ/O_WRITE/O_CREATE/O_TRUNC/O_APPEND/
/// O_DIRECTORY); flags=0 is the same legacy read-only open as `open`.
pub fn open_flags(path: &[u8], flags: u64) -> i64 {
    // SAFETY: `path` is a live user slice and the kernel validates its bounds.
    unsafe {
        syscall3(
            SYS_OPEN,
            path.as_ptr() as u64,
            path.len() as u64,
            flags,
        ) as i64
    }
}

pub fn read(fd: u64, buffer: &mut [u8]) -> i64 {
    // SAFETY: the kernel validates the destination range before copying out.
    unsafe {
        syscall3(
            SYS_READ,
            fd,
            buffer.as_mut_ptr() as u64,
            buffer.len() as u64,
        ) as i64
    }
}

/// Raw pointer/length form used by the gate syscall error-contract check; the
/// kernel validates the arguments before touching memory.
pub fn read_raw(fd: u64, pointer: u64, length: u64) -> i64 {
    // SAFETY: the caller supplies arbitrary raw arguments for validation.
    unsafe { syscall3(SYS_READ, fd, pointer, length) as i64 }
}

pub fn close(fd: u64) -> i64 {
    // SAFETY: close takes one descriptor number and returns a result.
    unsafe { syscall3(SYS_CLOSE, fd, 0, 0) as i64 }
}

/// Create a bounded 4 KiB pipe. The kernel writes two little-endian u64 fds
/// (read end, write end) into `fds` and returns 0, or a negative error code.
pub fn pipe(fds: &mut [u64; 2]) -> i64 {
    // SAFETY: `fds` is a live 16-byte user buffer; the kernel validates it.
    unsafe { syscall3(SYS_PIPE, fds.as_mut_ptr() as u64, 0, 0) as i64 }
}

/// Raw M5A spawn_stdio call: `stdio` points at three little-endian i64 fd
/// numbers from the caller's table, each -1 for the default.
pub fn spawn_stdio_raw(
    path_ptr: u64,
    path_len: u64,
    argv_ptr: u64,
    argc: u64,
    stdio_ptr: u64,
) -> i64 {
    // SAFETY: the kernel validates every user pointer and argument limit.
    unsafe { syscall5(SYS_SPAWN_STDIO, path_ptr, path_len, argv_ptr, argc, stdio_ptr) as i64 }
}

/// Spawn a `/disk` program with explicit stdio bindings (fds from this
/// process's table, or -1 for the console default).
pub fn spawn_stdio(path: &[u8], argv: &[u64], stdio: &[i64; 3]) -> i64 {
    spawn_stdio_raw(
        path.as_ptr() as u64,
        path.len() as u64,
        argv.as_ptr() as u64,
        argv.len() as u64,
        stdio.as_ptr() as u64,
    )
}

/// M5A kill: a parent may terminate only its own direct children. Returns 0
/// on success, -3 for any other target.
pub fn kill(pid: u64) -> i64 {
    // SAFETY: kill takes one process id and returns a result.
    unsafe { syscall3(SYS_KILL, pid, 0, 0) as i64 }
}

pub fn readdir(index: u64, buffer: &mut [u8]) -> i64 {
    // SAFETY: the kernel validates the destination buffer before copying out.
    unsafe {
        syscall3(
            SYS_READDIR,
            index,
            buffer.as_mut_ptr() as u64,
            buffer.len() as u64,
        ) as i64
    }
}

/// List one entry of a VFS directory descriptor. The kernel copies a
/// NUL-terminated name into `buffer` and returns its length excluding NUL, 0 at
/// end of directory, or a negative error code.
pub fn readdir_fd(fd: u64, index: u64, buffer: &mut [u8]) -> i64 {
    // SAFETY: the kernel validates the destination buffer before copying out.
    unsafe {
        syscall4(
            SYS_READDIR_FD,
            fd,
            index,
            buffer.as_mut_ptr() as u64,
            buffer.len() as u64,
        ) as i64
    }
}

/// M5C stat: 64-byte metadata record for a path.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VfsStat {
    pub size: u64,
    pub kind: u64,
    pub attributes: u64,
    pub created_dos: u64,
    pub modified_dos: u64,
    pub accessed_dos: u64,
    pub first_cluster: u64,
    pub reserved: u64,
}
impl VfsStat {
    pub const ZERO: Self = Self {
        size: 0, kind: 0, attributes: 0, created_dos: 0,
        modified_dos: 0, accessed_dos: 0, first_cluster: 0, reserved: 0,
    };
}
pub fn stat(path: &[u8], out: &mut VfsStat) -> i64 {
    // SAFETY: kernel validates path and output buffer.
    unsafe {
        syscall3(
            SYS_STAT,
            path.as_ptr() as u64,
            path.len() as u64,
            out as *mut VfsStat as u64,
        ) as i64
    }
}

/// M6 set_attr: set hidden (0x02), system (0x04) and read-only (0x01) on an
/// existing `/disk` file or folder. Other bits return -1; `/ram` returns -3.
pub fn set_attr(path: &[u8], attrs: u64) -> i64 {
    // SAFETY: kernel validates the path pointer and length.
    unsafe {
        syscall3(
            SYS_SET_ATTR,
            path.as_ptr() as u64,
            path.len() as u64,
            attrs,
        ) as i64
    }
}

/// M5C shutdown: mode 1 = power off, 2 = restart. Shell role only.
pub fn shutdown(mode: u64) -> i64 {
    // SAFETY: one argument syscall.
    unsafe { syscall3(SYS_SHUTDOWN, mode, 0, 0) as i64 }
}

/// M5C process list entry (64 bytes: five u64 fields and a 24-byte NUL-padded name).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ProcessEntry {
    pub pid: u64,
    pub parent: u64,
    pub state: u64,
    pub pages: u64,
    pub cpu_ticks: u64,
    pub name: [u8; 24],
}
impl ProcessEntry {
    pub const ZERO: Self = Self {
        pid: 0, parent: 0, state: 0, pages: 0, cpu_ticks: 0, name: [0; 24],
    };
    pub fn name_str(&self) -> &str {
        let len = self.name.iter().position(|&b| b == 0).unwrap_or(24);
        core::str::from_utf8(&self.name[..len]).unwrap_or("?")
    }
}
/// M5C process_list: returns the number of entries filled or a negative error.
pub fn process_list(entries: &mut [ProcessEntry]) -> i64 {
    // SAFETY: kernel validates the output array length and pointer.
    unsafe {
        syscall3(
            SYS_PROCESS_LIST,
            entries.as_mut_ptr() as u64,
            entries.len() as u64,
            0,
        ) as i64
    }
}

pub fn unlink(path: &[u8]) -> i64 {
    // SAFETY: `path` is a live user slice and the kernel validates its bounds.
    unsafe { syscall3(SYS_UNLINK, path.as_ptr() as u64, path.len() as u64, 0) as i64 }
}

pub fn mkdir(path: &[u8]) -> i64 {
    // SAFETY: `path` is a live user slice and the kernel validates its bounds.
    unsafe { syscall3(SYS_MKDIR, path.as_ptr() as u64, path.len() as u64, 0) as i64 }
}

pub fn rmdir(path: &[u8]) -> i64 {
    // SAFETY: `path` is a live user slice and the kernel validates its bounds.
    unsafe { syscall3(SYS_RMDIR, path.as_ptr() as u64, path.len() as u64, 0) as i64 }
}

pub fn rename(old: &[u8], new: &[u8]) -> i64 {
    // SAFETY: both paths are live user slices; the kernel validates both.
    unsafe {
        syscall4(
            SYS_RENAME,
            old.as_ptr() as u64,
            old.len() as u64,
            new.as_ptr() as u64,
            new.len() as u64,
        ) as i64
    }
}

pub fn fsync(fd: u64) -> i64 {
    // SAFETY: fsync takes one descriptor number and returns a result.
    unsafe { syscall3(SYS_FSYNC, fd, 0, 0) as i64 }
}

pub fn chdir(path: &[u8]) -> i64 {
    // SAFETY: `path` is a live user slice and the kernel validates its bounds.
    unsafe { syscall3(SYS_CHDIR, path.as_ptr() as u64, path.len() as u64, 0) as i64 }
}

/// Raw pointer/length form used by the gate syscall error-contract check; the
/// kernel validates the arguments before touching memory.
pub fn readdir_raw(index: u64, pointer: u64, length: u64) -> i64 {
    // SAFETY: the caller supplies arbitrary raw arguments for validation.
    unsafe { syscall3(SYS_READDIR, index, pointer, length) as i64 }
}

/// Raw sysinfo call. `length` must be at least 104 (the first released M3B
/// struct size); the kernel copies `min(length, size_of::<SysInfo>())` bytes
/// and returns the bytes copied, so buffers between 104 bytes and the current
/// 320-byte struct work with older or newer kernels. Lengths below 104 return
/// `-1`; bad pointers return `-2`.
pub fn sysinfo_raw(pointer: *mut SysInfo, length: u64) -> i64 {
    // SAFETY: the caller supplies a writable SysInfo slot; the kernel checks
    // the pointer and length before copying the bounded range out.
    unsafe { syscall3(SYS_SYSINFO, pointer as u64, length, 0) as i64 }
}

/// Raw M5B-2 net_info call; the kernel validates the pointer, length and
/// argument limits before copying the 536-byte snapshot.
pub fn net_info_raw(pointer: u64, length: u64) -> i64 {
    // SAFETY: the caller supplies a raw pointer for kernel validation.
    unsafe { syscall3(SYS_NET_INFO, pointer, length, 0) as i64 }
}

pub fn net_info(info: &mut NetInfo) -> i64 {
    // SAFETY: `info` is a live 536-byte slot and the kernel validates it.
    net_info_raw(info as *mut NetInfo as u64, core::mem::size_of::<NetInfo>() as u64)
}

/// Pack an IPv4 address in network byte order into the low 32 bits expected
/// by `SYS_ICMP_ECHO`.
pub fn pack_ip(ip: [u8; 4]) -> u64 {
    u32::from_be_bytes(ip) as u64
}

/// Raw icmp_echo syscall: returns round-trip ticks or a negative error.
pub fn icmp_echo_raw(address: u64, payload_len: u64, timeout_ticks: u64) -> i64 {
    // SAFETY: all arguments are scalar and validated by the kernel.
    unsafe { syscall3(SYS_ICMP_ECHO, address, payload_len, timeout_ticks) as i64 }
}

pub fn icmp_echo(ip: [u8; 4], payload_len: u64, timeout_ticks: u64) -> i64 {
    icmp_echo_raw(pack_ip(ip), payload_len, timeout_ticks)
}

/// Raw dns_resolve syscall; `out_ptr` must be writable for 16 bytes and
/// receives up to four IPv4 addresses in network order.
pub fn dns_resolve_raw(
    name_ptr: u64,
    name_len: u64,
    out_ptr: u64,
    timeout_ticks: u64,
) -> i64 {
    // SAFETY: the kernel validates the name and output pointers and lengths.
    unsafe { syscall4(SYS_DNS_RESOLVE, name_ptr, name_len, out_ptr, timeout_ticks) as i64 }
}

pub fn dns_resolve(name: &[u8], out: &mut [u8; 16], timeout_ticks: u64) -> i64 {
    // SAFETY: both slices are live user buffers; the kernel validates them.
    dns_resolve_raw(
        name.as_ptr() as u64,
        name.len() as u64,
        out.as_mut_ptr() as u64,
        timeout_ticks,
    )
}

#[inline(always)]
pub unsafe fn syscall6(
    number: u64,
    a0: u64,
    a1: u64,
    a2: u64,
    a3: u64,
    a4: u64,
    a5: u64,
) -> u64 {
    let result: u64;
    // SAFETY: the caller owns the syscall contract.
    unsafe {
        asm!(
            "syscall",
            inlateout("rax") number => result,
            in("rdi") a0,
            in("rsi") a1,
            in("rdx") a2,
            in("r10") a3,
            in("r8") a4,
            in("r9") a5,
            lateout("rcx") _,
            lateout("r11") _,
            options(nostack)
        );
    }
    result
}

#[inline(always)]
pub unsafe fn syscall5(number: u64, a0: u64, a1: u64, a2: u64, a3: u64, a4: u64) -> u64 {
    let result: u64;
    // SAFETY: the caller owns the syscall contract.
    unsafe {
        asm!(
            "syscall",
            inlateout("rax") number => result,
            in("rdi") a0,
            in("rsi") a1,
            in("rdx") a2,
            in("r10") a3,
            in("r8") a4,
            lateout("rcx") _,
            lateout("r11") _,
            options(nostack)
        );
    }
    result
}

#[inline(always)]
pub unsafe fn syscall4(number: u64, a0: u64, a1: u64, a2: u64, a3: u64) -> u64 {
    let result: u64;
    // SAFETY: the caller owns the syscall contract.
    unsafe {
        asm!(
            "syscall",
            inlateout("rax") number => result,
            in("rdi") a0,
            in("rsi") a1,
            in("rdx") a2,
            in("r10") a3,
            lateout("rcx") _,
            lateout("r11") _,
            options(nostack)
        );
    }
    result
}

/// Gate-only block request. `operation` is 0 for read and 1 for write;
/// `pointer` must be a live, 512-byte-aligned user buffer of `count * 512`
/// bytes. Returns 0 on success or one of the documented negative errors.
pub fn block_raw(operation: u64, lba: u64, count: u64, pointer: u64) -> i64 {
    // SAFETY: the kernel validates every argument before touching memory.
    unsafe { syscall4(SYS_BLOCK, operation, lba, count, pointer) as i64 }
}

/// Raw M3E spawn call. `path` is not NUL-terminated; `argv` points to an
/// array of `argc` little-endian u64 pointers, each to a NUL-terminated string.
pub fn spawn_raw(path_ptr: u64, path_len: u64, argv_ptr: u64, argc: u64) -> i64 {
    // SAFETY: the kernel validates every user pointer and argument limit.
    unsafe { syscall4(SYS_SPAWN, path_ptr, path_len, argv_ptr, argc) as i64 }
}

/// Convenience wrapper for a live path slice and a live argv pointer array.
pub fn spawn(path: &[u8], argv: &[u64]) -> i64 {
    spawn_raw(
        path.as_ptr() as u64,
        path.len() as u64,
        argv.as_ptr() as u64,
        argv.len() as u64,
    )
}

pub fn shm_create(size: u64) -> i64 {
    // SAFETY: the kernel validates the size and returns a handle or error.
    unsafe { syscall3(SYS_SHM_CREATE, size, 0, 0) as i64 }
}

/// `shm_map` flag: map the object read-only (R, NX, user). A write by this
/// process faults and kills only this process.
pub const SHM_MAP_FLAG_READ_ONLY: u64 = 1;

/// Default `shm_map` wrapper: passes flags 0 (read/write). Every existing
/// caller uses this wrapper or `shm_map_read_only`, so the default stays
/// explicit in the ABI; new arguments belong in new syscalls from now on.
pub fn shm_map(handle: u64) -> i64 {
    shm_map_flags(handle, 0)
}

/// Map `handle` with `flags`: 0 maps read/write; `SHM_MAP_FLAG_READ_ONLY`
/// maps read-only. Other flag values return `-1`.
pub fn shm_map_flags(handle: u64, flags: u64) -> i64 {
    // SAFETY: the kernel validates the handle and flags before mapping.
    unsafe { syscall3(SYS_SHM_MAP, handle, flags, 0) as i64 }
}

pub fn shm_map_read_only(handle: u64) -> i64 {
    shm_map_flags(handle, SHM_MAP_FLAG_READ_ONLY)
}

/// Seal a shared-memory object read-only (syscall 47). Refused with `-3`
/// while any writable mapping of the object is live; after sealing every
/// writable `shm_map` of the object returns `-3`, read-only maps still work,
/// handle passing and `shm_unmap` are unchanged, and the seal is permanent.
pub fn shm_seal_ro(handle: u64) -> i64 {
    // SAFETY: the kernel validates the handle before sealing.
    unsafe { syscall3(SYS_SHM_SEAL_RO, handle, 0, 0) as i64 }
}

pub fn shm_unmap(address: u64) -> i64 {
    // SAFETY: the kernel validates the address before unmapping.
    unsafe { syscall3(SYS_SHM_UNMAP, address, 0, 0) as i64 }
}

pub fn handle_close(handle: u64) -> i64 {
    // SAFETY: the kernel validates the handle before closing it.
    unsafe { syscall3(SYS_HANDLE_CLOSE, handle, 0, 0) as i64 }
}

pub fn channel_open() -> i64 {
    // SAFETY: opens the calling process's channel to the compositor.
    unsafe { syscall3(SYS_CHANNEL_OPEN, 0, 0, 0) as i64 }
}

pub fn channel_send(peer_pid: u64, message: &Message) -> i64 {
    // SAFETY: `message` is a live 64-byte user structure; the kernel validates it.
    unsafe {
        syscall3(
            SYS_CHANNEL_SEND,
            peer_pid,
            message as *const Message as u64,
            0,
        ) as i64
    }
}

pub fn channel_recv(message: &mut Message) -> i64 {
    // SAFETY: the kernel validates the destination before copying 64 bytes.
    unsafe { syscall3(SYS_CHANNEL_RECV, message as *mut Message as u64, 0, 0) as i64 }
}

/// Raw M5P wait_event. `timeout_ticks` 0 polls and returns immediately,
/// `u64::MAX` waits without a timeout, and any other value is a 100 Hz tick
/// bound. Returns the ready bitmask (bit 0 message, bit 1+i fd i), 0 on
/// timeout, or a negative error.
pub fn wait_event_raw(
    msg_ptr: u64,
    msg_len: u64,
    fds_ptr: u64,
    fd_count: u64,
    timeout_ticks: u64,
) -> i64 {
    // SAFETY: the kernel validates every pointer, descriptor and argument.
    unsafe {
        syscall5(
            SYS_WAIT_EVENT,
            msg_ptr,
            msg_len,
            fds_ptr,
            fd_count,
            timeout_ticks,
        ) as i64
    }
}

/// Wait on an optional 64-byte compositor message destination and up to four
/// pipe descriptors. Pass `None` for `msg` to report a queued message without
/// consuming it.
pub fn wait_event(msg: Option<&mut Message>, fds: &[i64], timeout_ticks: u64) -> i64 {
    let (msg_ptr, msg_len) = match msg {
        Some(message) => (message as *mut Message as u64, 64u64),
        None => (0u64, 0u64),
    };
    let (fds_ptr, fd_count) = if fds.is_empty() {
        (0u64, 0u64)
    } else {
        (fds.as_ptr() as u64, fds.len() as u64)
    };
    wait_event_raw(msg_ptr, msg_len, fds_ptr, fd_count, timeout_ticks)
}

pub fn fb_map(info: &mut FbInfo) -> i64 {
    // SAFETY: the kernel validates the destination and length before copying.
    unsafe {
        syscall3(
            SYS_FB_MAP,
            info as *mut FbInfo as u64,
            core::mem::size_of::<FbInfo>() as u64,
            0,
        ) as i64
    }
}

pub fn shm_size(handle: u64) -> i64 {
    // SAFETY: the kernel validates the handle before reading the object size.
    unsafe { syscall3(SYS_SHM_SIZE, handle, 0, 0) as i64 }
}

/// Block until at least `ticks` timer ticks have elapsed. The kernel puts the
/// process in `BlockedSleep`; it uses no time slices while asleep and the idle
/// task halts the CPU.
pub fn sleep_ticks(ticks: u64) {
    // SAFETY: the kernel validates the tick count and blocks until the deadline.
    unsafe {
        syscall3(SYS_SLEEP, ticks, 0, 0);
    }
}

/// Sleep until `ticks` elapsed or a channel message is queued for this
/// process. Bit 63 asks the kernel to wake early with return value 1.
pub fn sleep_wakeable(ticks: u64) -> i64 {
    // SAFETY: the kernel masks the wake flag and validates the remaining ticks.
    unsafe { syscall3(SYS_SLEEP, ticks | (1u64 << 63), 0, 0) as i64 }
}

/// Monotonic nanoseconds from the kernel clock (calibrated invariant TSC, or
/// the 100 Hz tick count when the TSC is not invariant).
pub fn clock_ns() -> u64 {
    // SAFETY: no arguments; returns the monotonic nanosecond count.
    unsafe { syscall3(SYS_CLOCK_NS, 0, 0, 0) }
}

/// Absolute monotonic-nanosecond deadline for `wait_event_ns`.
pub const WAIT_DEADLINE_NONE: u64 = u64::MAX;

/// Raw wait_event_ns (syscall 46): `deadline_ns` is an absolute monotonic-ns
/// deadline from `clock_ns()` (`0` polls, `WAIT_DEADLINE_NONE` waits without a
/// timeout). Reads no register beyond the five documented arguments.
pub fn wait_event_ns_raw(
    msg_ptr: u64,
    msg_len: u64,
    fds_ptr: u64,
    fd_count: u64,
    deadline_ns: u64,
) -> i64 {
    // SAFETY: the kernel validates every pointer, descriptor and argument.
    unsafe {
        syscall5(
            SYS_WAIT_EVENT_NS,
            msg_ptr,
            msg_len,
            fds_ptr,
            fd_count,
            deadline_ns,
        ) as i64
    }
}

/// Wait on an optional 64-byte compositor message destination and up to four
/// pipe descriptors with an absolute monotonic-nanosecond deadline.
pub fn wait_event_ns(
    msg: Option<&mut Message>,
    fds: &[i64],
    deadline_ns: u64,
) -> i64 {
    let (msg_ptr, msg_len) = match msg {
        Some(message) => (message as *mut Message as u64, 64u64),
        None => (0u64, 0u64),
    };
    let (fds_ptr, fd_count) = if fds.is_empty() {
        (0u64, 0u64)
    } else {
        (fds.as_ptr() as u64, fds.len() as u64)
    };
    wait_event_ns_raw(msg_ptr, msg_len, fds_ptr, fd_count, deadline_ns)
}

/// Sleep until the absolute monotonic-nanosecond deadline from clock_ns().
pub fn sleep_until_ns(deadline_ns: u64) -> i64 {
    // SAFETY: the kernel validates the deadline and blocks until it passes.
    unsafe { syscall3(SYS_SLEEP, deadline_ns | SLEEP_DEADLINE_NS, 0, 0) as i64 }
}

/// Sleep until `nanoseconds` have elapsed, using the monotonic clock.
pub fn sleep_ns(nanoseconds: u64) -> i64 {
    let deadline = clock_ns().saturating_add(nanoseconds);
    sleep_until_ns(deadline)
}

/// Allocate `pages` zeroed read/write NX user pages in the per-process
/// anonymous window. Returns the base address (4 KiB aligned) or a negative
/// error: -1 invalid page count, -12 over the per-process page cap, -11 out of
/// frames or mapping slots.
pub fn map_anon(pages: u64) -> i64 {
    // SAFETY: scalar argument validated by the kernel.
    unsafe { syscall3(SYS_MAP_ANON, pages, 0, 0) as i64 }
}

/// Unmap an anonymous range previously returned by `map_anon`. Returns 0, or
/// -1 for an unknown/unaligned base address.
pub fn unmap_anon(address: u64) -> i64 {
    // SAFETY: scalar argument validated by the kernel.
    unsafe { syscall3(SYS_UNMAP_ANON, address, 0, 0) as i64 }
}

/// Compositor-only input read. Returns 0 when one 32-byte event was copied,
/// 1 when channel work is pending (no event copied), 2 when a nonzero
/// `timeout_ticks` bound expired (no event copied), or a negative error
/// (`-1` bad length, `-2` bad pointer, `-3` not the compositor). A zero
/// timeout blocks until input or channel work arrives.
pub fn input_read_timeout(event: &mut InputEvent, timeout_ticks: u64) -> i64 {
    // SAFETY: the kernel validates the destination, length and timeout before copying.
    unsafe {
        syscall3(
            SYS_INPUT_READ,
            event as *mut InputEvent as u64,
            INPUT_EVENT_BYTES,
            timeout_ticks,
        ) as i64
    }
}

/// Compositor-only input read with no timeout bound.
pub fn input_read(event: &mut InputEvent) -> i64 {
    input_read_timeout(event, 0)
}

/// Compositor-only nonblocking batch read: copy up to `events.len()` queued
/// events and return the count, 0 when the ring is empty, or a negative error.
pub fn input_read_batch(events: &mut [InputEvent]) -> i64 {
    let max = events.len() as u64;
    // SAFETY: the kernel validates the destination range and event bound.
    unsafe {
        syscall3(
            SYS_INPUT_READ_BATCH,
            events.as_mut_ptr() as u64,
            max,
            0,
        ) as i64
    }
}

pub fn exit(status: u64) -> ! {
    // SAFETY: exit never returns to user mode.
    unsafe {
        asm!(
            "syscall",
            in("rax") SYS_EXIT,
            in("rdi") status,
            options(noreturn, nostack)
        );
    }
}
