//! Forgeframe Milestone 2A user program.
//!
//! Tiny no_std test binary linked at fixed address 0x400000 and embedded in the
//! kernel as a flat binary. The kernel passes the test case number in RDI and
//! supplies one readable/executable code page region and one writable stack
//! page with an unmapped guard page below it.
//!
//! Only two syscalls exist in M2A:
//!   0 exit(status)
//!   1 write(fd, buf, len) for fd 1 (serial)

#![no_std]
#![no_main]

use core::arch::{asm, global_asm};

const SYS_EXIT: u64 = 0;
const SYS_WRITE: u64 = 1;

const CASE_HELLO: u64 = 0;
const CASE_UNMAPPED_WRITE: u64 = 1;
const CASE_KERNEL_JUMP: u64 = 2;
const CASE_DIVIDE_ZERO: u64 = 3;
const CASE_STACK_OVERFLOW: u64 = 4;
const CASE_BAD_POINTERS: u64 = 5;
const CASE_NONCANONICAL_RETURN: u64 = 6;
const CASE_TIMER_LOOP: u64 = 7;

const MSG_HELLO: &[u8] = b"FORGEFRAME: m2a user hello\n";
const MSG_BAD_POINTERS: &[u8] = b"FORGEFRAME: m2a user bad-pointers rejected\n";
const MSG_NONCANONICAL: &[u8] = b"FORGEFRAME: m2a user noncanonical trigger\n";
const MSG_TIMER_DONE: &[u8] = b"FORGEFRAME: m2a user timer loop done\n";

global_asm!(
    r#"
    .section .text._start, "ax"
    .global _start
_start:
    /* RDI = test case from the kernel. Entry RSP is 8 mod 16 (ABI entry). */
    jmp user_main
    "#
);

#[inline(always)]
unsafe fn syscall3(number: u64, a0: u64, a1: u64, a2: u64) -> u64 {
    let result: u64;
    // SAFETY: the kernel installs the M2A syscall entry and preserves all
    // registers except rax, rcx and r11.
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

fn write_bytes(ptr: u64, len: u64) -> i64 {
    // SAFETY: the caller passes a pointer into this image or stack.
    unsafe { syscall3(SYS_WRITE, 1, ptr, len) as i64 }
}

fn write(fd: u64, bytes: &[u8]) -> i64 {
    // SAFETY: `bytes` is a live user pointer and the kernel validates it.
    unsafe { syscall3(SYS_WRITE, fd, bytes.as_ptr() as u64, bytes.len() as u64) as i64 }
}

fn exit(status: u64) -> ! {
    // SAFETY: exit never returns.
    unsafe {
        asm!(
            "syscall",
            in("rax") SYS_EXIT,
            in("rdi") status,
            options(noreturn, nostack)
        );
    }
}

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo<'_>) -> ! {
    exit(99)
}

#[allow(unconditional_recursion)]
#[inline(never)]
fn stack_overflow(depth: u64) -> u64 {
    let mut frame = [0u8; 512];
    // Volatile writes and black_box keep the frame and the recursive call from
    // being tail-call optimised into a loop that never consumes the stack.
    unsafe {
        core::ptr::write_volatile(&mut frame[0], depth as u8);
        core::ptr::write_volatile(&mut frame[511], core::hint::black_box(depth) as u8);
    }
    let marker = core::hint::black_box(frame[0]) as u64;
    let child = stack_overflow(core::hint::black_box(depth.wrapping_add(1)));
    core::hint::black_box(marker.wrapping_add(child))
}

#[no_mangle]
pub extern "C" fn user_main(case: u64) -> ! {
    match case {
        CASE_HELLO => {
            let _ = write(1, MSG_HELLO);
            exit(0)
        }
        CASE_UNMAPPED_WRITE => {
            // 0x10000000 is in the lower half but is not mapped in this process.
            unsafe { core::ptr::write_volatile(0x1000_0000 as *mut u8, 0xA5) };
            exit(10)
        }
        CASE_KERNEL_JUMP => {
            // Kernel text is mapped in the higher half as supervisor-only.
            // Fetching it from CPL3 must fault without killing the kernel.
            let target: u64 = 0xffff_ffff_8000_0000;
            unsafe {
                asm!("jmp {target}", target = in(reg) target, options(noreturn));
            }
        }
        CASE_DIVIDE_ZERO => {
            // A real integer divide by zero raises #DE (vector 0).
            unsafe {
                asm!(
                    "xor eax, eax",
                    "xor edx, edx",
                    "xor ecx, ecx",
                    "div ecx",
                    options(noreturn)
                );
            }
        }
        CASE_STACK_OVERFLOW => {
            // Recurse down the single mapped stack page into its unmapped guard.
            let _ = core::hint::black_box(stack_overflow(0));
            exit(11)
        }
        CASE_BAD_POINTERS => {
            // 1. kernel address, 2. unmapped user address, 3. length overflow,
            // 4. unknown syscall number must return -1 invalid argument.
            let kernel = 0xffff_ffff_8000_0000u64;
            let unmapped = 0x1000_0000u64;
            let wrap = u64::MAX - 7;
            let r0 = write_bytes(kernel, 4);
            let r1 = write_bytes(unmapped, 4);
            let r2 = write_bytes(wrap, 16);
            let unknown = unsafe { syscall3(99, 0, 0, 0) as i64 };
            if r0 == -2 && r1 == -2 && r2 == -2 && unknown == -1 {
                let _ = write(1, MSG_BAD_POINTERS);
                exit(0)
            } else if r0 != -2 {
                exit(20)
            } else if r1 != -2 {
                exit(21)
            } else if r2 != -2 {
                exit(22)
            } else {
                exit(23)
            }
        }
        CASE_NONCANONICAL_RETURN => {
            // The kernel injects a non-canonical saved RCX on this syscall and
            // must refuse SYSRET and kill only this process.
            let _ = write(1, MSG_NONCANONICAL);
            // Reaching here means the syscall returned normally; fail the case.
            exit(42)
        }
        CASE_TIMER_LOOP => {
            // Busy loop in ring 3 while the timer interrupt fires on this CPU.
            let mut index = 0u64;
            let limit = core::hint::black_box(10_000_000u64);
            while index < limit {
                index = core::hint::black_box(index.wrapping_add(1));
                core::hint::spin_loop();
            }
            let _ = write(1, MSG_TIMER_DONE);
            exit(0)
        }
        _ => exit(127),
    }
}
