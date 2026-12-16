//! Shared syscall helpers for the M2B/M2C user programs.
//!
//! M2C syscall surface: exit(status), write(fd, buf, len), yield() and
//! wait(pid, status_ptr). The kernel validates every user pointer before
//! copying and returns the documented negative error codes.

#![allow(dead_code)]

use core::arch::asm;

pub const SYS_EXIT: u64 = 0;
pub const SYS_WRITE: u64 = 1;
pub const SYS_READ: u64 = 2;
pub const SYS_YIELD: u64 = 3;
pub const SYS_WAIT: u64 = 4;
pub const SYS_OPEN: u64 = 5;
pub const SYS_CLOSE: u64 = 6;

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

pub fn close(fd: u64) -> i64 {
    // SAFETY: close takes one descriptor number and returns a result.
    unsafe { syscall3(SYS_CLOSE, fd, 0, 0) as i64 }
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
