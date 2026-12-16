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
/// M3E exec-from-disk syscall: spawn(path_ptr, path_len, argv_ptr, argc).
pub const SYS_SPAWN: u64 = 17;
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
pub const E_NOT_FOUND: i64 = -5;
pub const E_NO_FDS: i64 = -6;
pub const E_EXISTS: i64 = -7;
pub const E_NOT_DIR: i64 = -8;
pub const E_IS_DIR: i64 = -9;
pub const E_NOT_EMPTY: i64 = -10;
pub const E_NO_SPACE: i64 = -11;
pub const E_TOO_LARGE: i64 = -12;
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

pub fn sysinfo_raw(pointer: *mut SysInfo, length: u64) -> i64 {
    // SAFETY: the caller supplies a writable SysInfo slot; the kernel checks
    // the pointer and length before copying the fixed structure out.
    unsafe { syscall3(SYS_SYSINFO, pointer as u64, length, 0) as i64 }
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
