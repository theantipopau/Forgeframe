//! Forgeframe Milestone 2B user test program.
//!
//! A static, non-PIE ELF64 ET_EXEC linked at the fixed lower-half address
//! 0x400000. It has separate `.text` (RX), `.rodata` (R), `.data` (RW) and
//! `.bss` (RW, zero) regions. The kernel passes the test case number in RDI
//! and enters `_start` with RSP at the top of the one-page user stack.
//!
//! `_start` scans the whole stack page before touching the stack. The scan
//! result is passed to `user_main`: bit 0 says any byte was nonzero, and bits
//! 1.. count bytes equal to the zeroing marker 0xA5. The data/bss/stack case
//! requires a completely zero stack; the zero-scan case requires zero marker
//! matches in the writable image pages and the stack.

#![no_std]
#![no_main]

mod sys;

use core::arch::{asm, global_asm};
use sys::{write, write_bytes, syscall3};

const CASE_HELLO: u64 = 0;
const CASE_UNMAPPED_WRITE: u64 = 1;
const CASE_KERNEL_JUMP: u64 = 2;
const CASE_DIVIDE_ZERO: u64 = 3;
const CASE_STACK_OVERFLOW: u64 = 4;
const CASE_BAD_POINTERS: u64 = 5;
const CASE_NONCANONICAL_RETURN: u64 = 6;
const CASE_TIMER_LOOP: u64 = 7;
const CASE_DATA_BSS_STACK: u64 = 8;
const CASE_RODATA_WRITE: u64 = 9;
const CASE_DATA_JUMP: u64 = 10;
const CASE_ZERO_FILL: u64 = 11;
const CASE_ZERO_SCAN: u64 = 12;

const MSG_HELLO: &[u8] = b"FORGEFRAME: m2a user hello\n";
const MSG_BAD_POINTERS: &[u8] = b"FORGEFRAME: m2a user bad-pointers rejected\n";
const MSG_NONCANONICAL: &[u8] = b"FORGEFRAME: m2a user noncanonical trigger\n";
const MSG_TIMER_DONE: &[u8] = b"FORGEFRAME: m2a user timer loop done\n";
const MSG_DATA_OK: &[u8] = b"FORGEFRAME: m2b user data-bss-stack PASS\n";
const MSG_ZERO_CLEAN: &[u8] = b"FORGEFRAME: m2b user zero-scan matches=0\n";
const MSG_ZERO_FOUND: &[u8] = b"FORGEFRAME: m2b user zero-scan marker-found\n";

const ZERO_MARKER: u8 = 0xA5;
const BSS_LEN: usize = 8192;

const DATA_EXPECTED: [u64; 4] = [
    0x1122_3344_5566_7788,
    0x0f1e_2d3c_4b5a_6978,
    0x0102_0304_0506_0708,
    0x1112_1314_1516_1718,
];

const RODATA_EXPECTED: [u64; 4] = [
    0xfeed_face_cafe_beef,
    0x0123_4567_89ab_cdef,
    0xdead_beef_0bad_f00d,
    0x1357_9bdf_2468_ace0,
];

#[used]
static mut DATA_VALUES: [u64; 4] = DATA_EXPECTED;
#[used]
static RODATA_VALUES: [u64; 4] = RODATA_EXPECTED;
#[used]
static mut BSS_POOL: [u8; BSS_LEN] = [0; BSS_LEN];

extern "C" {
    static __rw_start: u8;
    static __rw_end: u8;
    fn forgeframe_fill_stack_and_exit() -> !;
}

global_asm!(
    r#"
    .section .text._start, "ax"
    .global _start
_start:
    /* Scan the whole stack page before any push or call touches it. */
    xor r8d, r8d
    xor r9d, r9d
    mov rax, 0x7ff000
    mov rdx, 0x800000
1:
    cmp rax, rdx
    jae 2f
    movzx ecx, byte ptr [rax]
    test cl, cl
    jz 3f
    mov r8d, 1
    cmp cl, 0xa5
    jne 3f
    inc r9d
3:
    inc rax
    jmp 1b
2:
    mov rsi, r9
    shl rsi, 1
    or rsi, r8
    jmp user_main

    /* Fill the full user stack page with the marker and exit without ever
     * returning through the overwritten stack. */
    .global forgeframe_fill_stack_and_exit
forgeframe_fill_stack_and_exit:
    mov rdi, 0x7ff000
    mov rcx, 0x800000
    mov al, 0xa5
1:
    cmp rdi, rcx
    jae 2f
    mov byte ptr [rdi], al
    inc rdi
    jmp 1b
2:
    mov eax, 0
    xor edi, edi
    syscall
    ud2
    "#
);

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo<'_>) -> ! {
    sys::exit(99)
}

fn rw_page_span() -> (u64, u64) {
    let start = core::ptr::addr_of!(__rw_start) as u64;
    let end = core::ptr::addr_of!(__rw_end) as u64;
    let page_start = start & !0xfff;
    let page_end = (end + 0xfff) & !0xfff;
    (page_start, page_end)
}

fn check_data_bss_stack(stack_scan: u64) -> u64 {
    if stack_scan != 0 {
        return 30;
    }
    for (index, expected) in DATA_EXPECTED.iter().enumerate() {
        let value = unsafe {
            core::ptr::read_volatile(
                (core::ptr::addr_of!(DATA_VALUES) as *const u64).add(index),
            )
        };
        if value != *expected {
            return 31 + index as u64;
        }
    }
    for (index, expected) in RODATA_EXPECTED.iter().enumerate() {
        let value = unsafe {
            core::ptr::read_volatile(
                (core::ptr::addr_of!(RODATA_VALUES) as *const u64).add(index),
            )
        };
        if value != *expected {
            return 40 + index as u64;
        }
    }
    for index in 0..BSS_LEN {
        let byte = unsafe {
            core::ptr::read_volatile((core::ptr::addr_of!(BSS_POOL) as *const u8).add(index))
        };
        if byte != 0 {
            return 50;
        }
    }
    // The rest of the final RW page after p_memsz must also be zero.
    let end = core::ptr::addr_of!(__rw_end) as u64;
    let (_, page_end) = rw_page_span();
    let mut address = end;
    while address < page_end {
        let byte = unsafe { core::ptr::read_volatile(address as *const u8) };
        if byte != 0 {
            return 51;
        }
        address += 1;
    }
    0
}

fn fill_writable_pages() -> ! {
    let (start, end) = rw_page_span();
    let mut address = start;
    while address < end {
        unsafe {
            core::ptr::write_volatile(address as *mut u8, ZERO_MARKER);
        }
        address += 1;
    }
    // The assembly helper fills every byte of the stack page, including the
    // active frame, and leaves through SYS_EXIT without using the stack.
    unsafe { forgeframe_fill_stack_and_exit() }
}

fn scan_for_marker(stack_scan: u64) -> ! {
    let (start, end) = rw_page_span();
    let mut matches = 0u64;
    let mut address = start;
    while address < end {
        let byte = unsafe { core::ptr::read_volatile(address as *const u8) };
        if byte == ZERO_MARKER {
            matches += 1;
        }
        address += 1;
    }
    let stack_nonzero = stack_scan & 1;
    let stack_matches = stack_scan >> 1;
    matches += stack_matches;
    if stack_nonzero != 0 && stack_matches == 0 {
        // Non-marker stale data in the stack is a failure too.
        matches += 1;
    }
    if matches == 0 {
        let _ = write(1, MSG_ZERO_CLEAN);
        sys::exit(0)
    } else {
        let _ = write(1, MSG_ZERO_FOUND);
        sys::exit(matches)
    }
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
pub extern "C" fn user_main(case: u64, stack_scan: u64) -> ! {
    match case {
        CASE_HELLO => {
            let _ = write(1, MSG_HELLO);
            sys::exit(0)
        }
        CASE_UNMAPPED_WRITE => {
            // 0x10000000 is in the lower half but is not mapped in this process.
            unsafe { core::ptr::write_volatile(0x1000_0000 as *mut u8, 0xA5) };
            sys::exit(10)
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
            sys::exit(11)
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
                sys::exit(0)
            } else if r0 != -2 {
                sys::exit(20)
            } else if r1 != -2 {
                sys::exit(21)
            } else if r2 != -2 {
                sys::exit(22)
            } else {
                sys::exit(23)
            }
        }
        CASE_NONCANONICAL_RETURN => {
            // The kernel injects a non-canonical saved RCX on this syscall and
            // must refuse SYSRET and kill only this process.
            let _ = write(1, MSG_NONCANONICAL);
            // Reaching here means the syscall returned normally; fail the case.
            sys::exit(42)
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
            sys::exit(0)
        }
        CASE_DATA_BSS_STACK => {
            let code = check_data_bss_stack(stack_scan);
            if code == 0 {
                let _ = write(1, MSG_DATA_OK);
                sys::exit(0)
            } else {
                sys::exit(code)
            }
        }
        CASE_RODATA_WRITE => {
            let target = core::ptr::addr_of!(RODATA_VALUES) as *mut u64;
            unsafe { core::ptr::write_volatile(target, 0) };
            sys::exit(12)
        }
        CASE_DATA_JUMP => {
            let target = core::ptr::addr_of!(DATA_VALUES) as u64;
            unsafe {
                asm!("jmp {target}", target = in(reg) target, options(noreturn));
            }
        }
        CASE_ZERO_FILL => fill_writable_pages(),
        CASE_ZERO_SCAN => scan_for_marker(stack_scan),
        _ => sys::exit(127),
    }
}
