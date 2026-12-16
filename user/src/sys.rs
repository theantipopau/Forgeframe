//! Shared syscall helpers for the M2B user programs.
//!
//! Only the M2A syscall surface exists: exit(status) and write(fd, buf, len).
//! The kernel validates every user pointer before copying.

#![allow(dead_code)]

use core::arch::asm;

pub const SYS_EXIT: u64 = 0;
pub const SYS_WRITE: u64 = 1;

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
