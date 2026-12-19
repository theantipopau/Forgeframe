//! Forgeframe Milestone 2C multi-process test program.
//!
//! One static ELF64 image with several case entry points selected by the
//! argument passed in RDI at process start. It exercises busy loops, crashes,
//! blocking and immediate wait/exit, explicit yield, SSE/XMM and MXCSR
//! isolation, deep-stack write syscalls and orphan children. It runs only
//! behind the kernel's M2C scheduler gate.

#![no_std]
#![no_main]

#[path = "sys.rs"]
mod sys;

use core::arch::global_asm;
use sys::{exit, syscall3, write};

const CASE_SIMPLE_EXIT: u64 = 1;
const CASE_EXIT_7: u64 = 2;
const CASE_EXIT_9: u64 = 3;
const CASE_EXIT_3: u64 = 4;
const CASE_ORPHAN_CHILD: u64 = 5;
const CASE_CRASH_DIVIDE: u64 = 6;
const CASE_BUSY: u64 = 7;
const CASE_FPU: u64 = 8;
const CASE_STACK_WRITER_A: u64 = 9;
const CASE_STACK_WRITER_B: u64 = 10;
const CASE_WAIT_NORMAL: u64 = 11;
const CASE_WAIT_CRASH: u64 = 12;
const CASE_WAIT_NONCHILD: u64 = 13;
const CASE_WAIT_BADPTR: u64 = 14;
const CASE_SURVIVE: u64 = 15;
const CASE_YIELD: u64 = 16;
const CASE_WAIT_IMMEDIATE: u64 = 17;
const CASE_EXIT_7_DELAYED: u64 = 18;

const CRASH_STATUS_BASE: u64 = 0x4000_0000_0000_0000;
const CRASH_DIVIDE_ZERO: u64 = CRASH_STATUS_BASE | 7;
const E_BAD_POINTER: i64 = -2;
const E_NOT_PERMITTED: i64 = -3;

const MSG_BUSY: &[u8] = b"FORGEFRAME: m2c user busy done\n";
const MSG_SURVIVOR: &[u8] = b"FORGEFRAME: m2c user survivor done\n";
const MSG_FPU: &[u8] = b"FORGEFRAME: m2c user fpu ok\n";
const MSG_WRITER: &[u8] = b"FORGEFRAME: m2c user writer done\n";
const MSG_WAIT: &[u8] = b"FORGEFRAME: m2c user wait ok\n";
const MSG_YIELD: &[u8] = b"FORGEFRAME: m2c user yield ok\n";

const BUSY_ITERATIONS: u64 = 8_000_000;
const SURVIVE_ITERATIONS: u64 = 6_000_000;
const ORPHAN_ITERATIONS: u64 = 2_000_000;
const CRASH_DELAY_ITERATIONS: u64 = 1_000_000;
const IMMEDIATE_DELAY_ITERATIONS: u64 = 2_000_000;
const FPU_ITERATIONS: u64 = 120_000_000;
const WRITER_ITERATIONS: u64 = 8_000;
const WRITER_SPIN: u64 = 250;

#[repr(C, align(16))]
struct FpuBuffer([u8; 256]);

#[repr(C, align(4))]
struct MxcsrWord(u32);

static mut FPU_BUF: FpuBuffer = FpuBuffer([0; 256]);
static mut FPU_MXCSR: MxcsrWord = MxcsrWord(0x1f80);
static mut WRITE_DUMMY: [u8; 8] = [0; 8];

extern "C" {
    fn forgeframe_m2c_fpu_hold(buf: *mut u8, iterations: u64, mxcsr: *mut u32);
}

global_asm!(
    r#"
    .section .text._start, "ax"
    .global _start
_start:
    jmp user_main

    /* Load XMM0..XMM15 and MXCSR, run a long integer-only loop so the timer
     * preempts this process many times, then store both back for checking.
     * rdi = 16-byte aligned 256-byte buffer, rsi = iterations,
     * rdx = 4-byte aligned MXCSR word. */
    .section .text.fpu_hold, "ax"
    .global forgeframe_m2c_fpu_hold
forgeframe_m2c_fpu_hold:
    ldmxcsr [rdx]
    movdqa xmm0,  [rdi]
    movdqa xmm1,  [rdi + 16]
    movdqa xmm2,  [rdi + 32]
    movdqa xmm3,  [rdi + 48]
    movdqa xmm4,  [rdi + 64]
    movdqa xmm5,  [rdi + 80]
    movdqa xmm6,  [rdi + 96]
    movdqa xmm7,  [rdi + 112]
    movdqa xmm8,  [rdi + 128]
    movdqa xmm9,  [rdi + 144]
    movdqa xmm10, [rdi + 160]
    movdqa xmm11, [rdi + 176]
    movdqa xmm12, [rdi + 192]
    movdqa xmm13, [rdi + 208]
    movdqa xmm14, [rdi + 224]
    movdqa xmm15, [rdi + 240]
    mov rcx, rsi
1:
    dec rcx
    jnz 1b
    movdqa [rdi],       xmm0
    movdqa [rdi + 16],  xmm1
    movdqa [rdi + 32],  xmm2
    movdqa [rdi + 48],  xmm3
    movdqa [rdi + 64],  xmm4
    movdqa [rdi + 80],  xmm5
    movdqa [rdi + 96],  xmm6
    movdqa [rdi + 112], xmm7
    movdqa [rdi + 128], xmm8
    movdqa [rdi + 144], xmm9
    movdqa [rdi + 160], xmm10
    movdqa [rdi + 176], xmm11
    movdqa [rdi + 192], xmm12
    movdqa [rdi + 208], xmm13
    movdqa [rdi + 224], xmm14
    movdqa [rdi + 240], xmm15
    stmxcsr [rdx]
    ret
    "#
);

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo<'_>) -> ! {
    exit(99)
}

#[inline(never)]
fn busy(iterations: u64) {
    let mut index = 0u64;
    while index < iterations {
        index = core::hint::black_box(index.wrapping_add(1));
        core::hint::spin_loop();
    }
    core::hint::black_box(index);
}

fn pattern_byte(index: usize, tag: u64) -> u8 {
    ((index as u64)
        .wrapping_mul(37)
        .wrapping_add(tag.wrapping_mul(29))
        .wrapping_add((index as u64) << 3)
        & 0xff) as u8
}

fn fpu_worker(tag: u64) -> ! {
    let chosen_mxcsr = if tag == 0xa1 { 0x1f80u32 } else { 0x7f80u32 };
    let buf = core::ptr::addr_of_mut!(FPU_BUF) as *mut u8;
    let mxcsr = core::ptr::addr_of_mut!(FPU_MXCSR) as *mut u32;
    unsafe {
        for index in 0..256usize {
            core::ptr::write_volatile(buf.add(index), pattern_byte(index, tag));
        }
        core::ptr::write_volatile(mxcsr, chosen_mxcsr);
        forgeframe_m2c_fpu_hold(buf, FPU_ITERATIONS, mxcsr);
    }
    let mut mismatch = 0u64;
    for index in 0..256usize {
        let got = unsafe { core::ptr::read_volatile(buf.add(index)) };
        if got != pattern_byte(index, tag) {
            mismatch += 1;
        }
    }
    let got_mxcsr = unsafe { core::ptr::read_volatile(mxcsr) };
    if mismatch == 0 && got_mxcsr == chosen_mxcsr {
        let _ = write(1, MSG_FPU);
        exit(0)
    } else if mismatch != 0 {
        exit(60)
    } else {
        exit(61)
    }
}

/// Recurse to a process-specific stack depth while making one syscall at the
/// deepest frame, and verify this frame's canary after the syscall returns.
/// A user RSP restored from another process corrupts the frame or faults.
#[inline(never)]
fn deep_zero_write(depth: u64, dummy_ptr: u64, canary: u64) -> i64 {
    let mut frame = [0u8; 96];
    let tag = (depth as u8) ^ (canary as u8);
    unsafe {
        core::ptr::write_volatile(&mut frame[0], tag);
        core::ptr::write_volatile(&mut frame[48], depth as u8);
        core::ptr::write_volatile(&mut frame[95], tag ^ 0xa5);
    }
    let result = if depth == 0 {
        unsafe { syscall3(sys::SYS_WRITE, 1, dummy_ptr, 0) as i64 }
    } else {
        deep_zero_write(depth - 1, dummy_ptr, canary)
    };
    let ok = unsafe {
        core::ptr::read_volatile(&frame[0]) == tag
            && core::ptr::read_volatile(&frame[48]) == depth as u8
            && core::ptr::read_volatile(&frame[95]) == (tag ^ 0xa5)
    };
    core::hint::black_box(&frame);
    if !ok {
        return -999;
    }
    result
}

fn stack_writer(case: u64) -> ! {
    let (depth, tag) = if case == CASE_STACK_WRITER_A {
        (8u64, 0x1111_0000u64)
    } else {
        (3u64, 0x2222_0000u64)
    };
    let dummy = core::ptr::addr_of!(WRITE_DUMMY) as u64;
    let mut index = 0u64;
    while index < WRITER_ITERATIONS {
        let mut spin = 0u64;
        while spin < WRITER_SPIN {
            spin = core::hint::black_box(spin.wrapping_add(1));
            core::hint::spin_loop();
        }
        let result = deep_zero_write(depth, dummy, tag);
        if result != 0 {
            exit(70 + (index & 7));
        }
        index += 1;
    }
    let _ = write(1, MSG_WRITER);
    exit(0)
}

fn wait_parent(case: u64, target_pid: u64) -> ! {
    let mut status: u64 = 0xdead_beef;
    let stack_ptr = &mut status as *mut u64 as u64;
    let (ptr, want_ret, want_status): (u64, i64, u64) = match case {
        CASE_WAIT_NORMAL => (stack_ptr, 7, 7),
        CASE_WAIT_CRASH => (stack_ptr, CRASH_DIVIDE_ZERO as i64, CRASH_DIVIDE_ZERO),
        CASE_WAIT_NONCHILD => (stack_ptr, E_NOT_PERMITTED, 0xdead_beef),
        CASE_WAIT_BADPTR => (0x1000_0000u64, E_BAD_POINTER, 0xdead_beef),
        CASE_WAIT_IMMEDIATE => {
            // Let the timer preempt this parent so the child runs and exits
            // first; the wait below must take the immediate-zombie path.
            busy(IMMEDIATE_DELAY_ITERATIONS);
            (stack_ptr, 7, 7)
        }
        _ => exit(101),
    };
    let result = unsafe { syscall3(sys::SYS_WAIT, target_pid, ptr, 0) as i64 };
    if result == want_ret && status == want_status {
        let _ = write(1, MSG_WAIT);
        exit(0)
    } else if result != want_ret {
        exit(110)
    } else {
        exit(111)
    }
}

fn yield_worker(rounds: u64) -> ! {
    let mut yielded = 0u64;
    while yielded < rounds {
        if sys::yield_now() != 0 {
            exit(120 + (yielded & 7));
        }
        yielded += 1;
    }
    let written = write(1, MSG_YIELD);
    if written == MSG_YIELD.len() as i64 {
        exit(0)
    } else {
        exit(125)
    }
}

#[no_mangle]
pub extern "C" fn user_main(argument: u64) -> ! {
    let case = argument & 0xff;
    let param = argument >> 8;
    match case {
        CASE_SIMPLE_EXIT => exit(0),
        CASE_EXIT_7 => exit(7),
        CASE_EXIT_7_DELAYED => {
            // Sleep briefly so the parent is already blocked in wait when this
            // child exits; the immediate-zombie exit path is CASE_EXIT_7.
            sys::sleep_ticks(3);
            exit(7)
        }
        CASE_EXIT_9 => exit(9),
        CASE_EXIT_3 => exit(3),
        CASE_ORPHAN_CHILD => {
            busy(ORPHAN_ITERATIONS);
            exit(5)
        }
        CASE_CRASH_DIVIDE => {
            busy(CRASH_DELAY_ITERATIONS);
            unsafe {
                core::arch::asm!(
                    "xor eax, eax",
                    "xor edx, edx",
                    "xor ecx, ecx",
                    "div ecx",
                    options(noreturn)
                );
            }
        }
        CASE_BUSY => {
            busy(BUSY_ITERATIONS);
            let _ = write(1, MSG_BUSY);
            exit(0)
        }
        CASE_SURVIVE => {
            busy(SURVIVE_ITERATIONS);
            let _ = write(1, MSG_SURVIVOR);
            exit(0)
        }
        CASE_FPU => fpu_worker(param),
        CASE_STACK_WRITER_A | CASE_STACK_WRITER_B => stack_writer(case),
        CASE_WAIT_NORMAL | CASE_WAIT_CRASH | CASE_WAIT_NONCHILD | CASE_WAIT_BADPTR
        | CASE_WAIT_IMMEDIATE => wait_parent(case, param),
        CASE_YIELD => yield_worker(param),
        _ => exit(127),
    }
}
