//! Milestone 2C: single-core preemptive round-robin scheduler.
//!
//! The scheduler owns a bounded static process table of eight control blocks.
//! Each block holds pid, state (ready, running, blocked, zombie), parent pid,
//! CR3 root, per-slot guarded kernel stack, saved user trap frame, saved
//! FXSAVE FPU/SSE area and exit status. No heap allocation occurs in the timer
//! handler or anywhere in interrupt context.
//!
//! The APIC timer delivers vector 64. Every [`TIME_SLICE_TICKS`] ticks while a
//! user process is running, the handler saves the interrupted frame and FPU
//! state and returns to the scheduler loop on the main kernel stack. The loop
//! completes pending waits, reaps orphaned zombies outside interrupt context,
//! picks the next ready process in round-robin order, and launches it by
//! switching CR3, the per-process kernel stack, TSS.rsp0 and the GS syscall
//! state together. The user RSP lives in the process's own `SyscallState`,
//! selected by `swapgs` in the SYSCALL stub; there is no global user RSP.
//!
//! Syscalls never enable interrupts: IF is cleared by IA32_FMASK on SYSCALL
//! entry and stays clear through the handler. A blocking, yielding or exiting
//! syscall switches to this loop; the next ring-3 entry restores IF=1 from that
//! process's saved RFLAGS. The scheduler-owned idle task (`idle_forever` for a
//! normal boot with no live processes, and the bounded gate observer) sets IF
//! only around `hlt`; when only blocked processes remain, the scheduler loop
//! itself halts the CPU with IF enabled instead of spinning.
#![cfg_attr(not(any(feature = "m2c-gate-test", feature = "m3a-gate-test")), allow(dead_code))]

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::arch::x86_64::idt::TrapFrame;
use crate::arch::x86_64::{cpu, gdt, halt_forever, paging};
use crate::fpu::FpuState;
use crate::heap;
use crate::kprintln;
use crate::process::{
    self, ProcessResources, SyscallFrame, SyscallState, E_BAD_POINTER, E_INVALID_ARGUMENT,
    E_NOT_PERMITTED,
};
use crate::console;
use crate::process::{CreateError, USER_STACK_TOP};

/// M3E bounded spawn buffers. Single core, interrupts disabled during the
/// syscall; guarded by the scheduler's non-reentrant syscall path.
static mut SPAWN_ELF_BUFFER: [u8; process::MAX_SPAWN_FILE_BYTES] =
    [0u8; process::MAX_SPAWN_FILE_BYTES];
static mut SPAWN_ARG_PAGE: [u8; process::USER_ARG_PAGE_SIZE] =
    [0u8; process::USER_ARG_PAGE_SIZE];
use crate::pipe;
use crate::ramfs;
use crate::vfs;
#[cfg(any(
    feature = "m2c-gate-test",
    feature = "m4a-gate-test",
    feature = "m4a-crash-test",
    feature = "m4b-gate-test",
    feature = "m4d-gate-test",
    feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "m6-usb-gate-test"
))]
use crate::timer;

/// Documented maximum live/zombie processes in the table.
pub const MAX_PROCESSES: usize = 8;
/// Documented preemptive time slice. At the configured 100 Hz APIC tick this
/// is about 20 ms per slice.
pub const TIME_SLICE_TICKS: u64 = 2;
/// Fairness tolerance used by the M2C gate: slice count and run-tick count
/// may differ by at most 10% of the longer run, with small absolute floors.
///
/// Under QEMU TCG the APIC timer follows host time while the guest
/// instruction rate changes with host load. Equal busy-loop processes can
/// therefore finish a few slices apart when the host is busy; a fixed
/// 2-slice/6-tick tolerance failed once with a 4-slice and 8-tick skew.
/// Ten percent still rejects a real unfair scheduler (for example unequal
/// 4-tick/1-tick slices, or a 3:1 CPU share) while tolerating host jitter.
#[cfg(feature = "m2c-gate-test")]
pub const FAIRNESS_PERCENT: u64 = 10;
#[cfg(feature = "m2c-gate-test")]
pub const FAIRNESS_SLICE_FLOOR: u64 = 4;
#[cfg(feature = "m2c-gate-test")]
pub const FAIRNESS_TICK_FLOOR: u64 = 8;
#[cfg(feature = "m2c-gate-test")]
pub fn fairness_slice_limit(max_slices: u64) -> u64 {
    ((max_slices * FAIRNESS_PERCENT) / 100).max(FAIRNESS_SLICE_FLOOR)
}
#[cfg(feature = "m2c-gate-test")]
pub fn fairness_tick_limit(max_ticks: u64) -> u64 {
    ((max_ticks * FAIRNESS_PERCENT) / 100).max(FAIRNESS_TICK_FLOOR)
}
/// M2C negative-control switch: deliberately unequal slice lengths for the
/// `unfair-a`/`unfair-b` busy pair (4 ticks and 1 tick).
#[cfg(feature = "m2c-gate-test")]
static UNFAIR_SLICE_MODE: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "m2c-gate-test")]
pub fn set_unfair_slice_mode(enabled: bool) {
    UNFAIR_SLICE_MODE.store(enabled, Ordering::SeqCst);
}

const NO_SLOT: usize = usize::MAX;
const HISTORY_SIZE: usize = 128;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ProcessState {
    Empty,
    Ready,
    Running,
    Blocked,
    BlockedConsole,
    BlockedFsLock,
    BlockedChannel,
    BlockedSleep,
    BlockedInput,
    BlockedDisk,
    BlockedPipeRead,
    BlockedPipeWrite,
    BlockedWaitEvent,
    Zombie,
}

/// Saved kernel-mode continuation for a process blocked inside a syscall
/// (M5A disk wait). The field order is the assembly ABI used by
/// `forgeframe_save_continuation` and `forgeframe_resume_kernel_continuation`.
#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct KernelContinuation {
    rip: u64,
    rsp: u64,
    rbx: u64,
    rbp: u64,
    r12: u64,
    r13: u64,
    r14: u64,
    r15: u64,
}

impl KernelContinuation {
    const EMPTY: Self = Self {
        rip: 0,
        rsp: 0,
        rbx: 0,
        rbp: 0,
        r12: 0,
        r13: 0,
        r14: 0,
        r15: 0,
    };
}

#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct Pcb {
    state: ProcessState,
    pid: u64,
    parent_pid: u64,
    name: &'static str,
    root: u64,
    kernel_stack_top: u64,
    saved: TrapFrame,
    fpu: FpuState,
    syscall_state: SyscallState,
    resources: ProcessResources,
    waiting_pid: u64,
    waiting_status_ptr: u64,
    pending_wait_child: u64,
    exit_status: u64,
    killed: bool,
    kill_reason: &'static str,
    slices: u64,
    run_ticks: u64,
    slice_used: u64,
    preemptions: u64,
    yields: u64,
    wait_blocks: u64,
    syscalls: u64,
    console_pending: bool,
    console_ptr: u64,
    console_len: u64,
    cwd: [u8; vfs::MAX_PATH_BYTES],
    cwd_len: u8,
    fs_pending: bool,
    fs_nr: u64,
    fs_args: [u64; 4],
    fs_aux: u64,
    fds: [vfs::FdEntry; vfs::MAX_FDS],
    stdio: [vfs::FdEntry; 3],
    pipe_pending: bool,
    pipe_write: bool,
    pipe_id: u16,
    pipe_ptr: u64,
    pipe_len: u64,
    wait_pending: bool,
    wait_msg_ptr: u64,
    wait_deadline: u64,
    wait_deadline_ns: u64,
    wait_fd_count: u8,
    wait_pipe_ids: [u16; 4],
    wait_pipe_write: [bool; 4],
    is_compositor: bool,
    is_shell: bool,
    channel_pending: bool,
    channel_ptr: u64,
    sleep_deadline: u64,
    sleep_deadline_ns: u64,
    sleep_slices: u64,
    sleep_run_ticks: u64,
    sleep_wake_channel: bool,
    input_pending: bool,
    input_ptr: u64,
    input_deadline: u64,
    kernel_cont: KernelContinuation,
    kernel_resume: bool,
    disk_irq_gen: u64,
    disk_deadline: u64,
    disk_timed_out: bool,
    #[cfg(feature = "qemu-test-exit")]
    livelock_window: u64,
    #[cfg(feature = "qemu-test-exit")]
    livelock_syscalls: u64,
    #[cfg(feature = "qemu-test-exit")]
    livelock_switches: u64,
    #[cfg(feature = "qemu-test-exit")]
    livelock_last_syscall: u64,
    #[cfg(feature = "qemu-test-exit")]
    livelock_last_ret: i64,
    #[cfg(feature = "qemu-test-exit")]
    livelock_progress: u64,
    #[cfg(feature = "qemu-test-exit")]
    livelock_reported: bool,
}

const EMPTY_CWD: [u8; vfs::MAX_PATH_BYTES] = {
    let mut cwd = [0u8; vfs::MAX_PATH_BYTES];
    cwd[0] = b'/';
    cwd
};

impl Pcb {
    const EMPTY: Self = Self {
        state: ProcessState::Empty,
        pid: 0,
        parent_pid: 0,
        name: "",
        root: 0,
        kernel_stack_top: 0,
        saved: TrapFrame::EMPTY,
        fpu: FpuState::clean(),
        syscall_state: SyscallState {
            user_rsp: 0,
            kernel_rsp: 0,
        },
        resources: ProcessResources::empty(),
        waiting_pid: 0,
        waiting_status_ptr: 0,
        pending_wait_child: 0,
        exit_status: 0,
        killed: false,
        kill_reason: "",
        slices: 0,
        run_ticks: 0,
        slice_used: 0,
        preemptions: 0,
        yields: 0,
        wait_blocks: 0,
        syscalls: 0,
        console_pending: false,
        console_ptr: 0,
        console_len: 0,
        cwd: EMPTY_CWD,
        cwd_len: 1,
        fs_pending: false,
        fs_nr: 0,
        fs_args: [0; 4],
        fs_aux: 0,
        fds: [vfs::FdEntry::CLOSED; vfs::MAX_FDS],
        stdio: vfs::DEFAULT_STDIO,
        pipe_pending: false,
        pipe_write: false,
        pipe_id: 0,
        pipe_ptr: 0,
        pipe_len: 0,
        wait_pending: false,
        wait_msg_ptr: 0,
        wait_deadline: 0,
        wait_deadline_ns: 0,
        wait_fd_count: 0,
        wait_pipe_ids: [0; 4],
        wait_pipe_write: [false; 4],
        is_compositor: false,
        is_shell: false,
        channel_pending: false,
        channel_ptr: 0,
        sleep_deadline: 0,
        sleep_deadline_ns: 0,
        sleep_slices: 0,
        sleep_run_ticks: 0,
        sleep_wake_channel: false,
        input_pending: false,
        input_ptr: 0,
        input_deadline: 0,
        kernel_cont: KernelContinuation::EMPTY,
        kernel_resume: false,
        disk_irq_gen: 0,
        disk_deadline: 0,
        disk_timed_out: false,
        #[cfg(feature = "qemu-test-exit")]
        livelock_window: u64::MAX,
        #[cfg(feature = "qemu-test-exit")]
        livelock_syscalls: 0,
        #[cfg(feature = "qemu-test-exit")]
        livelock_switches: 0,
        #[cfg(feature = "qemu-test-exit")]
        livelock_last_syscall: 0,
        #[cfg(feature = "qemu-test-exit")]
        livelock_last_ret: 0,
        #[cfg(feature = "qemu-test-exit")]
        livelock_progress: 0,
        #[cfg(feature = "qemu-test-exit")]
        livelock_reported: false,
    };
}

/// One completed process record, retained for gate checks and fairness figures.
#[cfg_attr(not(feature = "m2c-gate-test"), allow(dead_code))]
#[derive(Clone, Copy)]
pub struct RunRecord {
    pub pid: u64,
    pub status: u64,
    pub killed: bool,
    pub kill_reason: &'static str,
    pub slices: u64,
    pub run_ticks: u64,
    pub preemptions: u64,
    pub yields: u64,
    pub wait_blocks: u64,
    pub syscalls: u64,
    pub reaped_reason: &'static str,
}

impl RunRecord {
    const EMPTY: Self = Self {
        pid: 0,
        status: 0,
        killed: false,
        kill_reason: "",
        slices: 0,
        run_ticks: 0,
        preemptions: 0,
        yields: 0,
        wait_blocks: 0,
        syscalls: 0,
        reaped_reason: "",
    };
}

pub enum SpawnError {
    TableFull,
    OutOfFrames,
    ElfRefused(&'static str),
    Invariant(&'static str),
}

static mut PROCS: [Pcb; MAX_PROCESSES] = [Pcb::EMPTY; MAX_PROCESSES];
static mut CURRENT_SLOT: usize = NO_SLOT;
static mut LAST_SLOT: usize = NO_SLOT;
static mut HISTORY: [RunRecord; HISTORY_SIZE] = [RunRecord::EMPTY; HISTORY_SIZE];
static mut HISTORY_NEXT: usize = 0;

/// Main scheduler stack pointer saved by `forgeframe_run_scheduled_context`.
#[no_mangle]
static mut FORGEFRAME_SCHED_RSP: u64 = 0;
/// Kernel page-table root restored by `forgeframe_enter_scheduler`.
#[no_mangle]
static mut FORGEFRAME_SCHED_KERNEL_CR3: u64 = 0;

static INITIALIZED: AtomicBool = AtomicBool::new(false);
static TOTAL_SWITCHES: AtomicU64 = AtomicU64::new(0);
/// Test-build livelock detector: window length in 100 Hz timer ticks (1 s) and
/// the per-process syscall threshold that must be exceeded in one quiet window.
#[cfg(feature = "qemu-test-exit")]
const LIVELOCK_WINDOW_TICKS: u64 = 100;
#[cfg(feature = "qemu-test-exit")]
const LIVELOCK_SYSCALL_THRESHOLD: u64 = 2_000;
/// Successful user writes reported in the current detector window. A gate
/// progress marker is a successful user `write(1, ...)`.
#[cfg(feature = "qemu-test-exit")]
static PROGRESS_MARKERS: AtomicU64 = AtomicU64::new(0);
static CONSOLE_BLOCKS: AtomicU64 = AtomicU64::new(0);
static PIPE_BLOCKS: AtomicU64 = AtomicU64::new(0);
static WAIT_EVENT_BLOCKS: AtomicU64 = AtomicU64::new(0);
static WAIT_EVENT_READY_LOGS: AtomicU64 = AtomicU64::new(0);
static WAIT_EVENT_WAKES: AtomicU64 = AtomicU64::new(0);
static IDLE_HALTS: AtomicU64 = AtomicU64::new(0);
static FS_LOCK_BLOCKS: AtomicU64 = AtomicU64::new(0);
static FS_LOCK_WAITERS: AtomicU64 = AtomicU64::new(0);
static SLEEP_BLOCKS: AtomicU64 = AtomicU64::new(0);
static SLEEP_VIOLATIONS: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "m4f-stress-test")]
static STRESS_SLEEP_WAKES: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "m4f-stress-test")]
static STRESS_SLEEP_MAX_LATE: AtomicU64 = AtomicU64::new(0);
#[cfg(any(
    not(feature = "qemu-test-exit"),
    feature = "m3c-gate-test",
    feature = "m3d-gate-test",
    feature = "m3e-gate-test",
    feature = "m4c-gate-test",
    feature = "m4e-gate-test",
    feature = "m4f-gate-test",
    feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test"
))]
static DISK_BLOCKS: AtomicU64 = AtomicU64::new(0);
#[cfg(any(
    not(feature = "qemu-test-exit"),
    feature = "m3c-gate-test",
    feature = "m3d-gate-test",
    feature = "m3e-gate-test",
    feature = "m4c-gate-test",
    feature = "m4e-gate-test",
    feature = "m4f-gate-test",
    feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test"
))]
static DISK_IRQ_WAKEUPS: AtomicU64 = AtomicU64::new(0);
#[cfg(any(
    not(feature = "qemu-test-exit"),
    feature = "m3c-gate-test",
    feature = "m3d-gate-test",
    feature = "m3e-gate-test",
    feature = "m4c-gate-test",
    feature = "m4e-gate-test",
    feature = "m4f-gate-test",
    feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test"
))]
static DISK_TIMEOUT_WAKEUPS: AtomicU64 = AtomicU64::new(0);
static DISK_WAIT_HALTS: AtomicU64 = AtomicU64::new(0);
#[cfg(any(
    not(feature = "qemu-test-exit"),
    feature = "m3c-gate-test",
    feature = "m3d-gate-test",
    feature = "m3e-gate-test",
    feature = "m4c-gate-test",
    feature = "m4e-gate-test",
    feature = "m4f-gate-test",
    feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test"
))]
const DISK_WAIT_TIMEOUT_TICKS: u64 = 200;
static mut FS_LOCK_HELD: bool = false;

core::arch::global_asm!(
    r#"
    .section .text._m2c_sched, "ax"

    /* Launch one saved user context from the scheduler main stack.
     * rdi = pointer to the saved TrapFrame, rsi = process CR3 root,
     * rdx = process kernel stack top. Saves the scheduler's callee-saved
     * registers and stack pointer, switches CR3, builds the 176-byte trap
     * frame on the selected kernel stack, restores all user registers and
     * returns to ring 3 with iretq. */
    .global forgeframe_run_scheduled_context
forgeframe_run_scheduled_context:
    cli
    push rbx
    push rbp
    push r12
    push r13
    push r14
    push r15
    mov [rip + FORGEFRAME_SCHED_RSP], rsp
    mov rbx, rdi
    mov cr3, rsi
    mov rsp, rdx
    sub rsp, 176
    mov rdi, rsp
    mov rsi, rbx
    mov rcx, 22
    cld
    rep movsq
    pop r15
    pop r14
    pop r13
    pop r12
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdi
    pop rsi
    pop rbp
    pop rbx
    pop rdx
    pop rcx
    pop rax
    add rsp, 16
    iretq

    /* M5A: save a kernel-mode continuation. rdi points to KernelContinuation.
     * Layout: rip, rsp, rbx, rbp, r12, r13, r14, r15. Returns 0 on the save
     * path; the resume path below jumps back here with rax = 1. */
    .global forgeframe_save_continuation
forgeframe_save_continuation:
    mov rax, [rsp]
    mov [rdi], rax
    lea rax, [rsp + 8]
    mov [rdi + 8], rax
    mov [rdi + 16], rbx
    mov [rdi + 24], rbp
    mov [rdi + 32], r12
    mov [rdi + 40], r13
    mov [rdi + 48], r14
    mov [rdi + 56], r15
    xor eax, eax
    ret

    /* M5A: resume a kernel-mode continuation from the scheduler main stack.
     * rdi = continuation pointer, rsi = process CR3 root. The scheduler's
     * callee-saved registers and stack are saved in the same layout as
     * forgeframe_run_scheduled_context so enter_scheduler returns to the loop. */
    .global forgeframe_resume_kernel_continuation
forgeframe_resume_kernel_continuation:
    cli
    push rbx
    push rbp
    push r12
    push r13
    push r14
    push r15
    mov [rip + FORGEFRAME_SCHED_RSP], rsp
    mov cr3, rsi
    mov rcx, [rdi]
    mov rbx, [rdi + 16]
    mov rbp, [rdi + 24]
    mov r12, [rdi + 32]
    mov r13, [rdi + 40]
    mov r14, [rdi + 48]
    mov r15, [rdi + 56]
    mov rsp, [rdi + 8]
    mov rax, 1
    jmp rcx

    /* Leave the current process's kernel stack (after its context was saved)
     * and return to the scheduler loop on the main kernel stack. The main
     * stack is mapped in every process root; CR3 then switches to the kernel
     * root before any reaping. */
    .global forgeframe_enter_scheduler
forgeframe_enter_scheduler:
    cli
    mov rsp, [rip + FORGEFRAME_SCHED_RSP]
    mov rax, [rip + FORGEFRAME_SCHED_KERNEL_CR3]
    mov cr3, rax
    pop r15
    pop r14
    pop r13
    pop r12
    pop rbp
    pop rbx
    ret
    "#
);

extern "C" {
    fn forgeframe_run_scheduled_context(
        frame: *const TrapFrame,
        root: u64,
        kernel_stack_top: u64,
    );
    #[cfg(any(
        not(feature = "qemu-test-exit"),
        feature = "m3c-gate-test",
        feature = "m3d-gate-test",
        feature = "m3e-gate-test",
        feature = "m4c-gate-test",
        feature = "m4e-gate-test",
        feature = "m4f-gate-test",
        feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test"
    ))]
    fn forgeframe_save_continuation(continuation: *mut KernelContinuation) -> u64;
    fn forgeframe_resume_kernel_continuation(
        continuation: *const KernelContinuation,
        root: u64,
    );
    fn forgeframe_enter_scheduler() -> !;
}

fn pcb_ref(slot: usize) -> &'static Pcb {
    // SAFETY: slot is checked by callers; single core, accesses happen with
    // interrupts disabled or from the only active context.
    unsafe { &(*core::ptr::addr_of!(PROCS))[slot] }
}

fn pcb_mut(slot: usize) -> &'static mut Pcb {
    // SAFETY: as `pcb_ref`, and callers hold exclusive single-core access.
    unsafe { &mut (*core::ptr::addr_of_mut!(PROCS))[slot] }
}

fn write_volatile_u64(pointer: *mut u64, value: u64) {
    // SAFETY: single core; the assembly reads these words only while IF=0.
    unsafe { core::ptr::write_volatile(pointer, value) }
}

fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}

fn kernel_stack_frames_are_zero(resources: &ProcessResources, hhdm: u64) -> bool {
    for frame in &resources.kernel_stack_frames {
        if *frame == 0 {
            return false;
        }
        let base = hhdm + *frame;
        for offset in (0..4096u64).step_by(8) {
            // SAFETY: managed frame allocated to this process's kernel stack is
            // mapped writable in the HHDM, 8-byte aligned, and no process runs
            // on it yet when spawn checks the freshly zeroed stack.
            if unsafe { core::ptr::read_volatile((base + offset) as *const u64) } != 0 {
                return false;
            }
        }
    }
    true
}

fn fatal(what: &str) -> ! {
    kprintln!("FORGEFRAME: FATAL: m2c {}", what);
    halt_forever()
}

fn slot_for_pid(pid: u64) -> Option<usize> {
    if pid == 0 {
        return None;
    }
    for slot in 0..MAX_PROCESSES {
        let pcb = pcb_ref(slot);
        if pcb.state != ProcessState::Empty && pcb.pid == pid {
            return Some(slot);
        }
    }
    None
}

/// True while a pid exists in the table, including ready, running, blocked
/// and zombie entries. Pid allocation skips every such value.
pub fn pid_in_use(pid: u64) -> bool {
    slot_for_pid(pid).is_some()
}

fn free_slot() -> Option<usize> {
    for slot in 0..MAX_PROCESSES {
        if pcb_ref(slot).state == ProcessState::Empty {
            return Some(slot);
        }
    }
    None
}

pub fn current_pid() -> Option<u64> {
    let slot = unsafe { *core::ptr::addr_of!(CURRENT_SLOT) };
    if slot < MAX_PROCESSES && pcb_ref(slot).state == ProcessState::Running {
        Some(pcb_ref(slot).pid)
    } else {
        None
    }
}

pub fn current_root() -> Option<u64> {
    let slot = unsafe { *core::ptr::addr_of!(CURRENT_SLOT) };
    if slot < MAX_PROCESSES && pcb_ref(slot).state == ProcessState::Running {
        Some(pcb_ref(slot).root)
    } else {
        None
    }
}

/// True when the current execution context can block in the scheduler on a
/// disk completion. Boot/fs-mount code, interrupts and the scheduler idle task
/// cannot block and therefore use the documented polling fallback.
#[cfg(any(
    not(feature = "qemu-test-exit"),
    feature = "m3c-gate-test",
    feature = "m3d-gate-test",
    feature = "m3e-gate-test",
    feature = "m4c-gate-test",
    feature = "m4e-gate-test",
    feature = "m4f-gate-test",
    feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test"
))]
pub fn can_block_on_disk() -> bool {
    if heap::in_interrupt_context() {
        return false;
    }
    let slot = current_slot();
    slot < MAX_PROCESSES && pcb_ref(slot).state == ProcessState::Running
}

/// Block the current process inside a kernel-mode disk wait until the virtio
/// completion generation changes or the bounded timeout expires. Returns true
/// when the wait timed out and the caller must fall back to polling.
#[cfg(any(
    not(feature = "qemu-test-exit"),
    feature = "m3c-gate-test",
    feature = "m3d-gate-test",
    feature = "m3e-gate-test",
    feature = "m4c-gate-test",
    feature = "m4e-gate-test",
    feature = "m4f-gate-test",
    feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test"
))]
#[inline(never)]
pub fn block_current_on_disk(irq_generation: u64) -> bool {
    let slot = current_slot();
    if slot >= MAX_PROCESSES
        || pcb_ref(slot).state != ProcessState::Running
        || heap::in_interrupt_context()
    {
        return true;
    }
    let cont_pointer = unsafe {
        let pcb = pcb_mut(slot);
        // SAFETY: this process's own 16-byte aligned FPU area, IF=0, CPL0.
        pcb.fpu.save();
        core::ptr::addr_of_mut!(pcb.kernel_cont)
    };
    // SAFETY: assembly saves this kernel continuation on the process kernel
    // stack; it returns here only when the scheduler resumes the continuation.
    let resumed = unsafe { forgeframe_save_continuation(cont_pointer) };
    if resumed == 0 {
        let pcb = pcb_mut(slot);
        pcb.kernel_resume = true;
        pcb.disk_irq_gen = irq_generation;
        pcb.disk_deadline = crate::timer::ticks().saturating_add(DISK_WAIT_TIMEOUT_TICKS);
        pcb.disk_timed_out = false;
        pcb.state = ProcessState::BlockedDisk;
        DISK_BLOCKS.fetch_add(1, Ordering::Relaxed);
        enter_scheduler()
    }
    let slot = current_slot();
    if slot < MAX_PROCESSES {
        pcb_ref(slot).disk_timed_out
    } else {
        true
    }
}

/// Wake disk waiters whose completion generation changed or whose bounded
/// timeout elapsed. Runs in the scheduler loop outside interrupt context; the
/// interrupt handler itself only advances atomics.
#[cfg(any(
    not(feature = "qemu-test-exit"),
    feature = "m3c-gate-test",
    feature = "m3d-gate-test",
    feature = "m3e-gate-test",
    feature = "m4c-gate-test",
    feature = "m4e-gate-test",
    feature = "m4f-gate-test",
    feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test"
))]
fn complete_disk_waits() {
    let _ = complete_disk_waits_at(crate::timer::ticks());
}

/// Wake disk waiters whose completion generation changed or whose bounded
/// timeout elapsed. Returns true when a completion IRQ readied a waiter.
#[cfg(any(
    not(feature = "qemu-test-exit"),
    feature = "m3c-gate-test",
    feature = "m3d-gate-test",
    feature = "m3e-gate-test",
    feature = "m4c-gate-test",
    feature = "m4e-gate-test",
    feature = "m4f-gate-test",
    feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test"
))]
fn complete_disk_waits_at(now: u64) -> bool {
    let generation = crate::virtio_blk::irq_generation();
    let mut irq_woke = false;
    for slot in 0..MAX_PROCESSES {
        let (blocked, wait_gen, deadline) = {
            let pcb = pcb_ref(slot);
            (
                pcb.state == ProcessState::BlockedDisk,
                pcb.disk_irq_gen,
                pcb.disk_deadline,
            )
        };
        if !blocked {
            continue;
        }
        let irq = generation != wait_gen;
        let expired = now >= deadline;
        if !irq && !expired {
            continue;
        }
        let pcb = pcb_mut(slot);
        pcb.state = ProcessState::Ready;
        pcb.disk_timed_out = expired && !irq;
        if irq {
            DISK_IRQ_WAKEUPS.fetch_add(1, Ordering::Relaxed);
            irq_woke = true;
        } else {
            DISK_TIMEOUT_WAKEUPS.fetch_add(1, Ordering::Relaxed);
        }
    }
    irq_woke
}

/// M5A: complete disk waiters from the completion IRQ path so a waiter becomes
/// runnable as soon as its interrupt arrives. Returns true when an IRQ readied
/// a process. No allocation, lock or printing runs here.
#[cfg(any(
    not(feature = "qemu-test-exit"),
    feature = "m3c-gate-test",
    feature = "m3d-gate-test",
    feature = "m3e-gate-test",
    feature = "m4c-gate-test",
    feature = "m4e-gate-test",
    feature = "m4f-gate-test",
    feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test"
))]
pub fn wake_disk_waiters_from_irq() -> bool {
    complete_disk_waits_at(crate::timer::ticks())
}

#[cfg(any(
    not(feature = "qemu-test-exit"),
    feature = "m3c-gate-test",
    feature = "m3d-gate-test",
    feature = "m3e-gate-test",
    feature = "m4c-gate-test",
    feature = "m4e-gate-test",
    feature = "m4f-gate-test",
    feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test"
))]
pub fn disk_block_count() -> u64 {
    DISK_BLOCKS.load(Ordering::Relaxed)
}

#[cfg(any(
    not(feature = "qemu-test-exit"),
    feature = "m3c-gate-test",
    feature = "m3d-gate-test",
    feature = "m3e-gate-test",
    feature = "m4c-gate-test",
    feature = "m4e-gate-test",
    feature = "m4f-gate-test",
    feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test"
))]
pub fn disk_irq_wakeup_count() -> u64 {
    DISK_IRQ_WAKEUPS.load(Ordering::Relaxed)
}

#[cfg(any(
    not(feature = "qemu-test-exit"),
    feature = "m3c-gate-test",
    feature = "m3d-gate-test",
    feature = "m3e-gate-test",
    feature = "m4c-gate-test",
    feature = "m4e-gate-test",
    feature = "m4f-gate-test",
    feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test"
))]
pub fn disk_timeout_wakeup_count() -> u64 {
    DISK_TIMEOUT_WAKEUPS.load(Ordering::Relaxed)
}

#[cfg(any(
    not(feature = "qemu-test-exit"),
    feature = "m3c-gate-test",
    feature = "m3d-gate-test",
    feature = "m3e-gate-test",
    feature = "m4c-gate-test",
    feature = "m4e-gate-test",
    feature = "m4f-gate-test",
    feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test"
))]
pub fn disk_idle_halt_count() -> u64 {
    DISK_WAIT_HALTS.load(Ordering::Relaxed)
}

fn has_blocked_disk() -> bool {
    for slot in 0..MAX_PROCESSES {
        if pcb_ref(slot).state == ProcessState::BlockedDisk {
            return true;
        }
    }
    false
}

fn current_slot() -> usize {
    unsafe { *core::ptr::addr_of!(CURRENT_SLOT) }
}

fn set_current_slot(slot: usize) {
    // SAFETY: single core, IF clear at every call site.
    unsafe { *core::ptr::addr_of_mut!(CURRENT_SLOT) = slot; }
}

pub fn live_count() -> u64 {
    let mut count = 0;
    for slot in 0..MAX_PROCESSES {
        match pcb_ref(slot).state {
            ProcessState::Ready
            | ProcessState::Running
            | ProcessState::Blocked
            | ProcessState::BlockedConsole
            | ProcessState::BlockedFsLock
            | ProcessState::BlockedChannel
            | ProcessState::BlockedSleep
            | ProcessState::BlockedInput
            | ProcessState::BlockedDisk
            | ProcessState::BlockedPipeRead
            | ProcessState::BlockedPipeWrite => count += 1,
            _ => {}
        }
    }
    count
}

/// True when the live process `pid` is blocked waiting on a channel.
/// Used by gates that wait for finite client programs to finish their work.
#[allow(dead_code)]
pub fn process_blocked_channel(pid: u64) -> bool {
    match slot_for_pid(pid) {
        Some(slot) => pcb_ref(slot).state == ProcessState::BlockedChannel,
        None => false,
    }
}

pub fn zombie_count() -> u64 {
    let mut count = 0;
    for slot in 0..MAX_PROCESSES {
        if pcb_ref(slot).state == ProcessState::Zombie {
            count += 1;
        }
    }
    count
}

/// Number of runnable processes (excludes the halt-only idle task).
#[cfg(any(feature = "m4b-gate-test", feature = "m4d-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "m6-usb-gate-test"))]
pub fn ready_count() -> u64 {
    let mut count = 0;
    for slot in 0..MAX_PROCESSES {
        if pcb_ref(slot).state == ProcessState::Ready {
            count += 1;
        }
    }
    count
}

pub fn occupied_count() -> u64 {
    let mut count = 0;
    for slot in 0..MAX_PROCESSES {
        if pcb_ref(slot).state != ProcessState::Empty {
            count += 1;
        }
    }
    count
}

/// Initialise the scheduler once, after process init and the kernel heap.
pub fn init() -> bool {
    if INITIALIZED.load(Ordering::SeqCst) {
        kprintln!("FORGEFRAME: FATAL: m2c scheduler init called twice");
        return false;
    }
    let Some(kernel_root) = paging::kernel_root() else {
        kprintln!("FORGEFRAME: FATAL: m2c scheduler needs the kernel page-table root");
        return false;
    };
    write_volatile_u64(
        core::ptr::addr_of_mut!(FORGEFRAME_SCHED_KERNEL_CR3),
        kernel_root,
    );
    let clean_ok = crate::fpu::clean_constants_ok();
    kprintln!(
        "FORGEFRAME: m2c scheduler init max-processes={} time-slice-ticks={} policy=preemptive-round-robin timer=apic-vector-64 fpu=fxsave fpu-area-bytes=512 fpu-clean=fwc=0x037f,mxcsr=0x1f80 fpu-clean-ok={} kernel-sse=not-used target=x86_64-unknown-none syscall-rsp=per-process-gs reaping=outside-interrupt",
        MAX_PROCESSES,
        TIME_SLICE_TICKS,
        yes_no(clean_ok)
    );
    if !clean_ok {
        kprintln!("FORGEFRAME: FATAL: m2c clean FPU state constants are wrong");
        return false;
    }
    #[cfg(any(
        not(feature = "qemu-test-exit"),
        feature = "m4a-gate-test",
        feature = "m4a-crash-test",
        feature = "m4b-gate-test",
        feature = "m4d-gate-test",
        feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m4-enablers-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test",
        feature = "m6-usb-gate-test"
    ))]
    crate::ipc::init();
    INITIALIZED.store(true, Ordering::SeqCst);
    true
}

fn history_record(record: RunRecord) {
    // SAFETY: single core; called from the scheduler loop/reap path with IF=0.
    unsafe {
        let next = *core::ptr::addr_of!(HISTORY_NEXT);
        (*core::ptr::addr_of_mut!(HISTORY))[next % HISTORY_SIZE] = record;
        *core::ptr::addr_of_mut!(HISTORY_NEXT) = next.wrapping_add(1);
    }
}

pub fn history_for(pid: u64) -> Option<RunRecord> {
    // SAFETY: single core read; gate queries after the scheduler loop stops.
    unsafe {
        let array = &*core::ptr::addr_of!(HISTORY);
        let next = *core::ptr::addr_of!(HISTORY_NEXT);
        let limit = next.min(HISTORY_SIZE);
        for index in 0..limit {
            let record = array[(next.wrapping_sub(1 + index)) % HISTORY_SIZE];
            if record.pid == pid {
                return Some(record);
            }
        }
        None
    }
}

/// Scratch result for `spawn_configured`. Accesses are serialised because the
/// scheduler disables interrupts before calling the loader; the ownership of
/// every frame in `resources` is copied into the target PCB before returning.
static mut SPAWN_BUILT: process::ProcessImage = process::ProcessImage::EMPTY;

/// Spawn one process from a static ELF64 image through the M2B loader path.
/// A full table is refused before validation or allocation, with no leak.
pub fn spawn(
    name: &'static str,
    image: &[u8],
    elf_label: &'static str,
    case: u64,
    parent_pid: u64,
) -> Result<u64, SpawnError> {
    spawn_configured(name, image, elf_label, case, parent_pid, None, 0, false, false)
}

/// M5C: spawn a process with the shell role (may shut down/restart and kill
/// non-system processes). The supervisor uses this for the shell.
#[allow(dead_code)]
pub fn spawn_shell(
    name: &'static str,
    image: &[u8],
    elf_label: &'static str,
    case: u64,
    parent_pid: u64,
) -> Result<u64, SpawnError> {
    spawn_configured(name, image, elf_label, case, parent_pid, None, 0, false, true)
}

/// Spawn the first process with the M4A compositor role. A second call spawns
/// an ordinary process whose framebuffer request is refused with -3.
#[allow(dead_code)]
pub fn spawn_compositor(
    name: &'static str,
    image: &[u8],
    elf_label: &'static str,
    case: u64,
    parent_pid: u64,
) -> Result<u64, SpawnError> {
    spawn_configured(name, image, elf_label, case, parent_pid, None, 0, true, false)
}

/// M3E spawn path with an optional argument page. The existing internal
/// callers keep the `spawn` entry point above, with no argument page.
fn spawn_configured(
    name: &'static str,
    image: &[u8],
    elf_label: &'static str,
    case: u64,
    parent_pid: u64,
    args_page: Option<&[u8; process::USER_ARG_PAGE_SIZE]>,
    argc: u64,
    compositor_role: bool,
    shell_role: bool,
) -> Result<u64, SpawnError> {
    if !INITIALIZED.load(Ordering::SeqCst) {
        return Err(SpawnError::Invariant("scheduler-uninitialised"));
    }
    let flags = cpu::read_rflags();
    cpu::disable_interrupts();
    let Some(slot) = free_slot() else {
        kprintln!(
            "FORGEFRAME: m2c create refused reason=table-full max-processes={} frames-unchanged=yes heap-unchanged=yes",
            MAX_PROCESSES
        );
        cpu::restore_interrupts(flags);
        return Err(SpawnError::TableFull);
    };
    let built = unsafe { &mut *core::ptr::addr_of_mut!(SPAWN_BUILT) };
    match process::create_process_image(name, elf_label, image, case, slot, args_page, built) {
        Ok(()) => {}
        Err(CreateError::Refused(reason)) => {
            kprintln!(
                "FORGEFRAME: m2c create refused reason=elf-refused code={} max-processes={}",
                reason,
                MAX_PROCESSES
            );
            cpu::restore_interrupts(flags);
            return Err(SpawnError::ElfRefused(reason));
        }
        Err(CreateError::OutOfFrames) => {
            cpu::restore_interrupts(flags);
            return Err(SpawnError::OutOfFrames);
        }
        Err(CreateError::MapFailed(_)) => {
            cpu::restore_interrupts(flags);
            return Err(SpawnError::OutOfFrames);
        }
        Err(CreateError::Invariant(reason)) => {
            cpu::restore_interrupts(flags);
            return Err(SpawnError::Invariant(reason));
        }
    }
    let kstack_top = process::kernel_stack_top(slot);
    let kstack_base = kstack_top - process::PROCESS_KERNEL_STACK_BYTES;
    let Some(hhdm) = crate::limine::hhdm_offset() else {
        let _ = process::release_resources(&built.resources);
        cpu::restore_interrupts(flags);
        return Err(SpawnError::Invariant("no-hhdm"));
    };
    let stack_zero = kernel_stack_frames_are_zero(&built.resources, hhdm);
    if !stack_zero {
        let _ = process::release_resources(&built.resources);
        kprintln!(
            "FORGEFRAME: m2c create refused reason=scratch-not-zero max-processes={}",
            MAX_PROCESSES
        );
        cpu::restore_interrupts(flags);
        return Err(SpawnError::Invariant("scratch-not-zero"));
    }
    let pid = built.pid;
    {
        let pcb = pcb_mut(slot);
        *pcb = Pcb::EMPTY;
        pcb.state = ProcessState::Ready;
        pcb.pid = pid;
        pcb.parent_pid = parent_pid;
        pcb.name = name;
        pcb.root = built.root;
        pcb.kernel_stack_top = kstack_top;
        pcb.resources = built.resources;
        pcb.syscall_state = SyscallState {
            user_rsp: 0,
            kernel_rsp: kstack_top,
        };
        pcb.saved = TrapFrame::EMPTY;
        if args_page.is_some() {
            pcb.saved.rdi = process::USER_ARG_BASE;
            pcb.saved.rsi = argc;
        } else {
            pcb.saved.rdi = case;
        }
        pcb.saved.rip = built.entry;
        pcb.saved.cs = gdt::USER_CODE_SELECTOR as u64 | 3;
        pcb.saved.rflags = 0x202;
        pcb.saved.rsp = USER_STACK_TOP - 8;
        pcb.saved.ss = gdt::USER_DATA_SELECTOR as u64 | 3;
        let assigned = if compositor_role {
            crate::ipc::assign_compositor(slot, pid)
        } else {
            false
        };
        pcb.is_compositor = assigned;
        pcb.is_shell = shell_role;
        if compositor_role {
            kprintln!(
                "FORGEFRAME: m4a compositor role pid={} slot={} assigned={}",
                pid,
                slot,
                yes_no(assigned)
            );
        }
    }
    // Ownership has moved into the target PCB; clear the static scratch copy
    // so stale frame ids cannot be mistaken for frames still owned by it.
    built.resources.clear_ownership();
    kprintln!(
        "FORGEFRAME: m2c spawn pid={} name={} elf={} slot={} parent={} state=ready entry=0x{:016x} kernel-stack=0x{:016x}..0x{:016x} scratch-zero={}",
        pid,
        name,
        elf_label,
        slot,
        parent_pid,
        built.entry,
        kstack_base,
        kstack_top,
        yes_no(stack_zero)
    );
    if args_page.is_some() {
        kprintln!(
            "FORGEFRAME: m3e spawn pid={} parent={} name={} elf={} argc={} bytes={} entry=0x{:016x} live={} occupied={} state=ready",
            pid,
            parent_pid,
            name,
            elf_label,
            argc,
            image.len(),
            built.entry,
            live_count(),
            occupied_count()
        );
    }
    cpu::restore_interrupts(flags);
    Ok(pid)
}

/// Copy and validate the M3E argument vector into the static argument page.
/// `argc` must already be bounded by `MAX_SPAWN_ARGC`. Strings are raw bytes,
/// each NUL-terminated; the total byte budget includes terminators.
fn build_spawn_arg_page(
    root: u64,
    argv_ptr: u64,
    argc: u64,
) -> Result<(), (u64, &'static str)> {
    let page = unsafe { &mut *core::ptr::addr_of_mut!(SPAWN_ARG_PAGE) };
    for byte in page.iter_mut() {
        *byte = 0;
    }
    page[0..8].copy_from_slice(b"FFARGV1\0");
    page[8..16].copy_from_slice(&argc.to_le_bytes());
    page[16..24].copy_from_slice(&(process::SPAWN_ARG_HEADER_BYTES as u64).to_le_bytes());
    let argc = argc as usize;
    if argc == 0 {
        return Ok(());
    }
    let mut pointer_bytes = [0u8; process::MAX_SPAWN_ARGC * 8];
    if let Err(_) = process::copy_from_user_in_root(root, &mut pointer_bytes[..argc * 8], argv_ptr) {
        return Err((process::E_BAD_POINTER, "bad-argument-pointer"));
    }
    let strings_base = process::SPAWN_ARG_HEADER_BYTES + argc * process::SPAWN_ARG_ENTRY_BYTES;
    let mut used = 0usize;
    for index in 0..argc {
        let mut arg_ptr_bytes = [0u8; 8];
        arg_ptr_bytes.copy_from_slice(&pointer_bytes[index * 8..index * 8 + 8]);
        let arg_ptr = u64::from_le_bytes(arg_ptr_bytes);
        let entry_offset = process::SPAWN_ARG_HEADER_BYTES + index * process::SPAWN_ARG_ENTRY_BYTES;
        let string_ptr = process::USER_ARG_BASE + (strings_base + used) as u64;
        let mut length = 0usize;
        loop {
            if used + length >= process::MAX_SPAWN_ARG_BYTES {
                return Err((process::E_TOO_LARGE, "arg-too-large"));
            }
            let Some(address) = arg_ptr.checked_add(length as u64) else {
                return Err((process::E_BAD_POINTER, "bad-argument-pointer"));
            };
            let mut byte = [0u8; 1];
            if process::copy_from_user_in_root(root, &mut byte, address).is_err() {
                return Err((process::E_BAD_POINTER, "bad-argument-pointer"));
            }
            if byte[0] == 0 {
                page[strings_base + used + length] = 0;
                break;
            }
            page[strings_base + used + length] = byte[0];
            length += 1;
        }
        page[entry_offset..entry_offset + 8].copy_from_slice(&string_ptr.to_le_bytes());
        page[entry_offset + 8..entry_offset + 16].copy_from_slice(&(length as u64).to_le_bytes());
        used += length + 1;
    }
    Ok(())
}

/// M3E syscall: spawn a program from `/disk` as a child of the caller.
/// No heap allocation and no fork: the ELF is read into a static bounded
/// buffer and passed through the existing M2B loader.
pub fn syscall_spawn_current(frame: &SyscallFrame) -> u64 {
    let slot = current_slot();
    if slot >= MAX_PROCESSES {
        fatal("spawn without a running process");
    }
    let args = [frame.rdi, frame.rsi, frame.rdx, frame.r10];
    if !fs_lock_try_acquire() {
        let pid = pcb_ref(slot).pid;
        save_current_syscall_context(frame, 0);
        let pcb = pcb_mut(slot);
        pcb.state = ProcessState::BlockedFsLock;
        pcb.fs_pending = true;
        pcb.fs_nr = process::SYS_SPAWN;
        pcb.fs_args = args;
        FS_LOCK_BLOCKS.fetch_add(1, Ordering::Relaxed);
        FS_LOCK_WAITERS.fetch_add(1, Ordering::Relaxed);
        kprintln!(
            "FORGEFRAME: m3d fs-lock blocked pid={} nr={} state=blocked-fs-lock lock-held=yes wait=yes",
            pid,
            process::SYS_SPAWN
        );
        enter_scheduler()
    }
    let pid = pcb_ref(slot).pid;
    let result = spawn_from_args(slot, pid, args);
    fs_lock_release();
    result
}

/// Spawn body shared by the direct syscall and `complete_fs_waits`. The caller
/// holds the filesystem lock for the full ELF read and process creation, and
/// the lock remains held if the read blocks on disk I/O. `stdio_ptr` is
/// `Some(pointer)` for `spawn_stdio` and `None` for the legacy `spawn`.
fn spawn_from_args(slot: usize, pid: u64, args: [u64; 4]) -> u64 {
    spawn_program(slot, pid, args, None)
}

fn spawn_stdio_from_args(slot: usize, pid: u64, args: [u64; 4], stdio_ptr: u64) -> u64 {
    spawn_program(slot, pid, args, Some(stdio_ptr))
}

/// M5A syscall: spawn a `/disk` program with redirected stdio.
/// `spawn_stdio(path_ptr, path_len, argv_ptr, argc, stdio_ptr)`; `stdio_ptr`
/// points at three little-endian i64 fd numbers (stdin, stdout, stderr) taken
/// from the caller's table, each -1 for the default (console-input,
/// console-output, console-output).
pub fn syscall_spawn_stdio_current(frame: &SyscallFrame) -> u64 {
    let slot = current_slot();
    if slot >= MAX_PROCESSES {
        fatal("spawn_stdio without a running process");
    }
    let args = [frame.rdi, frame.rsi, frame.rdx, frame.r10];
    let stdio_ptr = frame.r8;
    if !fs_lock_try_acquire() {
        let pid = pcb_ref(slot).pid;
        save_current_syscall_context(frame, 0);
        let pcb = pcb_mut(slot);
        pcb.state = ProcessState::BlockedFsLock;
        pcb.fs_pending = true;
        pcb.fs_nr = process::SYS_SPAWN_STDIO;
        pcb.fs_args = args;
        pcb.fs_aux = stdio_ptr;
        FS_LOCK_BLOCKS.fetch_add(1, Ordering::Relaxed);
        FS_LOCK_WAITERS.fetch_add(1, Ordering::Relaxed);
        kprintln!(
            "FORGEFRAME: m3d fs-lock blocked pid={} nr={} state=blocked-fs-lock lock-held=yes wait=yes",
            pid,
            process::SYS_SPAWN_STDIO
        );
        enter_scheduler()
    }
    let pid = pcb_ref(slot).pid;
    let result = spawn_stdio_from_args(slot, pid, args, stdio_ptr);
    fs_lock_release();
    result
}

fn describe_stdio(entry: &vfs::FdEntry) -> &'static str {
    match entry.kind {
        vfs::FdKind::Closed => "closed",
        vfs::FdKind::ConsoleIn => "console-in",
        vfs::FdKind::ConsoleOut => "console-out",
        vfs::FdKind::PipeRead { .. } => "pipe-read",
        vfs::FdKind::PipeWrite { .. } => "pipe-write",
        vfs::FdKind::RamFile { .. } => "ram-file",
        vfs::FdKind::RamDir => "ram-dir",
        vfs::FdKind::RootDir => "root-dir",
        vfs::FdKind::DiskDir { .. } => "disk-dir",
        vfs::FdKind::DiskFile { .. } => "disk-file",
    }
}

/// Validate the three `spawn_stdio` fd numbers against the caller's table and
/// resolve the child's stdio bindings. No pipe references are added here; the
/// caller adds one reference per inherited pipe end after the spawn succeeds.
fn resolve_stdio_bindings(
    slot: usize,
    pid: u64,
    root: u64,
    stdio_ptr: u64,
) -> Result<[vfs::FdEntry; 3], u64> {
    let mut requested = [-1i64; 3];
    if stdio_ptr != 0 {
        let mut raw = [0u8; 24];
        if process::copy_from_user_in_root(root, &mut raw, stdio_ptr).is_err() {
            kprintln!(
                "FORGEFRAME: m5a spawn-stdio refused pid={} reason=bad-stdio-pointer ptr=0x{:016x} ret=-2",
                pid,
                stdio_ptr
            );
            return Err(process::E_BAD_POINTER);
        }
        for index in 0..3 {
            let mut bytes = [0u8; 8];
            bytes.copy_from_slice(&raw[index * 8..index * 8 + 8]);
            requested[index] = i64::from_le_bytes(bytes);
        }
    }
    let defaults = [
        vfs::FdEntry::CONSOLE_IN,
        vfs::FdEntry::CONSOLE_OUT,
        vfs::FdEntry::CONSOLE_OUT,
    ];
    let mut bindings = [vfs::FdEntry::CLOSED; 3];
    for index in 0..3 {
        let requested_fd = requested[index];
        if requested_fd == -1 {
            bindings[index] = defaults[index];
            continue;
        }
        let limit = (vfs::FD_BASE + vfs::MAX_FDS as u64) as i64;
        if requested_fd < 0 || requested_fd >= limit {
            kprintln!(
                "FORGEFRAME: m5a spawn-stdio refused pid={} reason=bad-fd slot={} fd={} ret=-1",
                pid,
                index,
                requested_fd
            );
            return Err(process::E_INVALID_ARGUMENT);
        }
        let fd = requested_fd as u64;
        let entry = if fd < vfs::FD_BASE {
            pcb_ref(slot).stdio[fd as usize]
        } else {
            pcb_ref(slot).fds[(fd - vfs::FD_BASE) as usize]
        };
        if !entry.is_open() {
            kprintln!(
                "FORGEFRAME: m5a spawn-stdio refused pid={} reason=closed-fd slot={} fd={} ret=-1",
                pid,
                index,
                fd
            );
            return Err(process::E_INVALID_ARGUMENT);
        }
        let want_read = index == 0;
        if (want_read && !entry.readable) || (!want_read && !entry.writable) {
            kprintln!(
                "FORGEFRAME: m5a spawn-stdio refused pid={} reason=wrong-direction slot={} fd={} ret=-3",
                pid,
                index,
                fd
            );
            return Err(process::E_NOT_PERMITTED);
        }
        if entry.is_dir() {
            kprintln!(
                "FORGEFRAME: m5a spawn-stdio refused pid={} reason=is-a-directory slot={} fd={} ret=-9",
                pid,
                index,
                fd
            );
            return Err(process::E_IS_DIR);
        }
        bindings[index] = entry;
    }
    Ok(bindings)
}

fn spawn_program(
    slot: usize,
    pid: u64,
    args: [u64; 4],
    stdio_ptr: Option<u64>,
) -> u64 {
    let path_pointer = args[0];
    let path_length = args[1];
    let argv_pointer = args[2];
    let argc = args[3];
    if argc > process::MAX_SPAWN_ARGC as u64 {
        kprintln!(
            "FORGEFRAME: m3e spawn refused pid={} path=\"?\" argc={} reason=argc-too-large max={} ret=-12",
            pid,
            argc,
            process::MAX_SPAWN_ARGC
        );
        return process::E_TOO_LARGE;
    }
    let root = pcb_ref(slot).root;
    let (cwd, cwd_len) = {
        let pcb = pcb_ref(slot);
        (pcb.cwd, pcb.cwd_len)
    };
    if let Err((code, reason)) = build_spawn_arg_page(root, argv_pointer, argc) {
        kprintln!(
            "FORGEFRAME: m3e spawn refused pid={} path=\"?\" argc={} reason={} ret={}",
            pid,
            argc,
            reason,
            code as i64
        );
        return code;
    }
    let elf_pointer = core::ptr::addr_of_mut!(SPAWN_ELF_BUFFER);
    let elf_buffer = unsafe {
        core::slice::from_raw_parts_mut(elf_pointer as *mut u8, process::MAX_SPAWN_FILE_BYTES)
    };
    let mut normalized_path = [0u8; vfs::MAX_PATH_BYTES];
    let (size, normalized_len) = match vfs::read_spawn_file(
        root,
        pid,
        &cwd,
        cwd_len,
        path_pointer,
        path_length,
        elf_buffer,
        &mut normalized_path,
    ) {
        Ok(result) => result,
        Err((code, _reason)) => return code as u64,
    };
    let path = core::str::from_utf8(&normalized_path[..normalized_len]).unwrap_or("?");
    // M5A: resolve the optional stdio bindings before creating the child. The
    // caller's table is stable while the syscall runs, and no pipe reference
    // is added until the child exists.
    let bindings = match stdio_ptr {
        Some(pointer) => match resolve_stdio_bindings(slot, pid, root, pointer) {
            Ok(bindings) => Some(bindings),
            Err(code) => return code,
        },
        None => None,
    };
    let image = unsafe { core::slice::from_raw_parts(elf_pointer as *const u8, size) };
    let arg_page = unsafe { &*core::ptr::addr_of!(SPAWN_ARG_PAGE) };
    match spawn_configured("disk-program", image, "disk.elf", 0, pid, Some(arg_page), argc, false, false) {
        Ok(child) => {
            if let Some(bindings) = bindings {
                if let Some(child_slot) = slot_for_pid(child) {
                    pcb_mut(child_slot).stdio = bindings;
                    for entry in bindings.iter() {
                        match entry.kind {
                            vfs::FdKind::PipeRead { pipe: id } => {
                                pipe::add_reader(id as usize);
                            }
                            vfs::FdKind::PipeWrite { pipe: id } => {
                                pipe::add_writer(id as usize);
                            }
                            _ => {}
                        }
                    }
                    kprintln!(
                        "FORGEFRAME: m5a spawn-stdio pid={} child={} stdin={} stdout={} stderr={} state=ready",
                        pid,
                        child,
                        describe_stdio(&bindings[0]),
                        describe_stdio(&bindings[1]),
                        describe_stdio(&bindings[2])
                    );
                }
            }
            child
        }
        Err(SpawnError::ElfRefused(reason)) => {
            kprintln!(
                "FORGEFRAME: m3e spawn refused pid={} path=\"{}\" argc={} reason=elf-refused code={} ret=-1",
                pid,
                path,
                argc,
                reason
            );
            process::E_INVALID_ARGUMENT
        }
        Err(SpawnError::TableFull) => {
            kprintln!(
                "FORGEFRAME: m3e spawn refused pid={} path=\"{}\" argc={} reason=table-full ret=-11",
                pid,
                path,
                argc
            );
            process::E_NO_SPACE
        }
        Err(SpawnError::OutOfFrames) => {
            kprintln!(
                "FORGEFRAME: m3e spawn refused pid={} path=\"{}\" argc={} reason=out-of-frames ret=-11",
                pid,
                path,
                argc
            );
            process::E_NO_SPACE
        }
        Err(SpawnError::Invariant(reason)) => {
            kprintln!(
                "FORGEFRAME: m3e spawn refused pid={} path=\"{}\" argc={} reason={} ret=-14",
                pid,
                path,
                argc,
                reason
            );
            process::E_IO
        }
    }
}

/// Test-harness helper: attach a previously spawned child to its parent before
/// the scheduler starts running processes.
#[cfg(feature = "m2c-gate-test")]
pub fn set_parent(child_pid: u64, parent_pid: u64) -> bool {
    let flags = cpu::read_rflags();
    cpu::disable_interrupts();
    let Some(slot) = slot_for_pid(child_pid) else {
        cpu::restore_interrupts(flags);
        return false;
    };
    pcb_mut(slot).parent_pid = parent_pid;
    cpu::restore_interrupts(flags);
    true
}

/// Test-harness helper: update the initial argument of a process that has not
/// run yet. Returns false once the process has been scheduled.
#[cfg(feature = "m2c-gate-test")]
pub fn set_initial_argument(pid: u64, argument: u64) -> bool {
    let flags = cpu::read_rflags();
    cpu::disable_interrupts();
    let Some(slot) = slot_for_pid(pid) else {
        cpu::restore_interrupts(flags);
        return false;
    };
    let pcb = pcb_mut(slot);
    if pcb.slices != 0 || pcb.state != ProcessState::Ready {
        cpu::restore_interrupts(flags);
        return false;
    }
    pcb.saved.rdi = argument;
    cpu::restore_interrupts(flags);
    true
}

fn enter_scheduler() -> ! {
    set_current_slot(NO_SLOT);
    // SAFETY: scheduler loop is suspended on the saved main stack; IF=0; the
    // calling context has already saved the process state and FPU area.
    unsafe { forgeframe_enter_scheduler() }
}

fn save_syscall_context(frame: &SyscallFrame, user_rsp: u64, return_rax: u64) -> TrapFrame {
    let mut saved = TrapFrame::EMPTY;
    saved.r15 = frame.r15;
    saved.r14 = frame.r14;
    saved.r13 = frame.r13;
    saved.r12 = frame.r12;
    saved.r11 = frame.r11;
    saved.r10 = frame.r10;
    saved.r9 = frame.r9;
    saved.r8 = frame.r8;
    saved.rdi = frame.rdi;
    saved.rsi = frame.rsi;
    saved.rbp = frame.rbp;
    saved.rbx = frame.rbx;
    saved.rdx = frame.rdx;
    saved.rcx = frame.rcx;
    saved.rax = return_rax;
    saved.rip = frame.rcx;
    saved.cs = gdt::USER_CODE_SELECTOR as u64 | 3;
    saved.rflags = frame.r11;
    saved.rsp = user_rsp;
    saved.ss = gdt::USER_DATA_SELECTOR as u64 | 3;
    saved
}

fn save_current_syscall_context(frame: &SyscallFrame, return_rax: u64) {
    let slot = current_slot();
    if slot >= MAX_PROCESSES {
        return;
    }
    let user_rsp = pcb_ref(slot).syscall_state.user_rsp;
    let saved = save_syscall_context(frame, user_rsp, return_rax);
    let pcb = pcb_mut(slot);
    pcb.saved = saved;
    // SAFETY: this process's own 16-byte-aligned FPU area, IF=0, CPL0.
    unsafe { pcb.fpu.save() };
}

pub fn note_syscall(number: u64) {
    let slot = current_slot();
    if slot < MAX_PROCESSES {
        let pcb = pcb_mut(slot);
        pcb.syscalls += 1;
        #[cfg(feature = "qemu-test-exit")]
        {
            pcb.livelock_syscalls += 1;
            pcb.livelock_last_syscall = number;
        }
        #[cfg(not(feature = "qemu-test-exit"))]
        let _ = number;
    }
}

/// Record the return value of a completed syscall and advance the progress
/// marker counter for a successful user write. Test builds only.
pub fn note_syscall_result(number: u64, result: u64) {
    #[cfg(feature = "qemu-test-exit")]
    {
        let slot = current_slot();
        if slot < MAX_PROCESSES {
            let pcb = pcb_mut(slot);
            pcb.livelock_last_syscall = number;
            pcb.livelock_last_ret = result as i64;
            if number == crate::process::SYS_WRITE && result > 0 {
                PROGRESS_MARKERS.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
    #[cfg(not(feature = "qemu-test-exit"))]
    {
        let _ = (number, result);
    }
}

/// Test-build livelock detector. A process that makes more than
/// [`LIVELOCK_SYSCALL_THRESHOLD`] syscalls in a [`LIVELOCK_WINDOW_TICKS`]
/// timer-tick window while no gate progress marker advances is logged once
/// per episode from the scheduler path. It never stops the process.
#[cfg(feature = "qemu-test-exit")]
fn check_livelock() {
    let now = crate::timer::ticks();
    let window = now / LIVELOCK_WINDOW_TICKS;
    let progress = PROGRESS_MARKERS.load(Ordering::Relaxed);
    for slot in 0..MAX_PROCESSES {
        let pcb = pcb_mut(slot);
        if pcb.state == ProcessState::Empty {
            continue;
        }
        if pcb.livelock_window == window {
            continue;
        }
        let syscalls = pcb.livelock_syscalls;
        let quiet = progress == pcb.livelock_progress;
        if syscalls > LIVELOCK_SYSCALL_THRESHOLD && quiet {
            if !pcb.livelock_reported {
                kprintln!(
                    "FORGEFRAME: livelock pid={} name={} syscall={} ret={} rate={}/window",
                    pcb.pid,
                    pcb.name,
                    pcb.livelock_last_syscall,
                    pcb.livelock_last_ret,
                    syscalls
                );
                pcb.livelock_reported = true;
            }
        } else {
            pcb.livelock_reported = false;
        }
        pcb.livelock_window = window;
        pcb.livelock_syscalls = 0;
        pcb.livelock_switches = 0;
        pcb.livelock_progress = progress;
    }
}

fn sleepers_expired(now: u64) -> bool {
    let now_ns = crate::timer::clock_ns();
    for slot in 0..MAX_PROCESSES {
        let pcb = pcb_ref(slot);
        if pcb.state != ProcessState::BlockedSleep {
            continue;
        }
        if pcb.sleep_deadline_ns != 0 {
            if now_ns >= pcb.sleep_deadline_ns {
                return true;
            }
        } else if now >= pcb.sleep_deadline {
            return true;
        }
    }
    false
}

/// Wake processes whose tick deadline has passed. Runs outside interrupt
/// context in the scheduler loop, so logging is safe here.
fn complete_sleeps() {
    let now = crate::timer::ticks();
    let now_ns = crate::timer::clock_ns();
    for slot in 0..MAX_PROCESSES {
        let (blocked, deadline, deadline_ns) = {
            let pcb = pcb_ref(slot);
            (
                pcb.state == ProcessState::BlockedSleep,
                pcb.sleep_deadline,
                pcb.sleep_deadline_ns,
            )
        };
        let expired = blocked
            && if deadline_ns != 0 {
                now_ns >= deadline_ns
            } else {
                now >= deadline
            };
        if !expired {
            continue;
        }
        let (pid, slices_asleep, run_asleep) = {
            let pcb = pcb_mut(slot);
            let slices_asleep = pcb.slices.saturating_sub(pcb.sleep_slices);
            let run_asleep = pcb.run_ticks.saturating_sub(pcb.sleep_run_ticks);
            pcb.sleep_deadline = 0;
            pcb.sleep_deadline_ns = 0;
            pcb.sleep_slices = 0;
            pcb.sleep_run_ticks = 0;
            pcb.sleep_wake_channel = false;
            pcb.state = ProcessState::Ready;
            pcb.saved.rax = 0;
            (pcb.pid, slices_asleep, run_asleep)
        };
        if slices_asleep != 0 || run_asleep != 0 {
            SLEEP_VIOLATIONS.fetch_add(1, Ordering::Relaxed);
        }
        #[cfg(feature = "m4f-stress-test")]
        {
            let _ = pid;
            let late = if deadline_ns != 0 {
                0
            } else {
                now.saturating_sub(deadline)
            };
            STRESS_SLEEP_WAKES.fetch_add(1, Ordering::Relaxed);
            let mut current = STRESS_SLEEP_MAX_LATE.load(Ordering::Relaxed);
            while late > current {
                match STRESS_SLEEP_MAX_LATE.compare_exchange_weak(
                    current,
                    late,
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => break,
                    Err(next) => current = next,
                }
            }
        }
        #[cfg(not(feature = "m4f-stress-test"))]
        if deadline_ns == 0 {
            kprintln!(
                "FORGEFRAME: m4a sleep done pid={} deadline={} now={} slices-while-asleep={} run-ticks-while-asleep={}",
                pid,
                deadline,
                now,
                slices_asleep,
                run_asleep
            );
        }
    }
}

/// Timer tick hook called from the APIC/PIC tick path while IF=0 and the heap
/// interrupt-context flag is set. It prints nothing and allocates nothing.
pub fn on_timer_tick(frame: *mut TrapFrame) {
    let slot = current_slot();
    if slot >= MAX_PROCESSES || pcb_ref(slot).state != ProcessState::Running {
        return;
    }
    if frame.is_null() {
        return;
    }
    // SAFETY: the IRQ stub passes the live 176-byte trap frame on the stack.
    let trap = unsafe { &*frame };
    if trap.cs & 3 != 3 {
        return;
    }
    let sleeper_ready = sleepers_expired(crate::timer::ticks());
    let preempt = {
        let pcb = pcb_mut(slot);
        pcb.run_ticks += 1;
        pcb.slice_used += 1;
        #[cfg(feature = "m2c-gate-test")]
        let slice_limit = if UNFAIR_SLICE_MODE.load(Ordering::Relaxed) {
            if pcb.name == "unfair-a" {
                4
            } else if pcb.name == "unfair-b" {
                1
            } else {
                TIME_SLICE_TICKS
            }
        } else {
            TIME_SLICE_TICKS
        };
        #[cfg(not(feature = "m2c-gate-test"))]
        let slice_limit = TIME_SLICE_TICKS;
        if pcb.slice_used >= slice_limit || sleeper_ready {
            pcb.saved = *trap;
            // SAFETY: current process's FPU area, IF=0, CPL0.
            unsafe { pcb.fpu.save() };
            pcb.state = ProcessState::Ready;
            pcb.slice_used = 0;
            pcb.preemptions += 1;
            true
        } else {
            false
        }
    };
    if preempt {
        // The scheduler loop runs outside interrupt context and may reap.
        heap::leave_interrupt_context();
        enter_scheduler();
    }
}

pub fn syscall_yield_current(frame: &SyscallFrame) -> ! {
    let slot = current_slot();
    if slot >= MAX_PROCESSES {
        fatal("yield without a running process");
    }
    save_current_syscall_context(frame, 0);
    let pcb = pcb_mut(slot);
    pcb.state = ProcessState::Ready;
    pcb.slice_used = 0;
    pcb.yields += 1;
    enter_scheduler()
}

/// Block the current process until `ticks` timer ticks have elapsed, or until
/// an absolute monotonic-nanosecond deadline when bit 62 is set. Bit 63 keeps
/// the wake-on-channel behaviour. The process uses no time slices while it is
/// in `BlockedSleep`.
pub fn syscall_sleep_current(frame: &SyscallFrame, ticks: u64) -> u64 {
    let slot = current_slot();
    if slot >= MAX_PROCESSES {
        fatal("sleep without a running process");
    }
    let wakeable = ticks & process::SLEEP_WAKE_CHANNEL != 0;
    let ns_deadline = ticks & process::SLEEP_DEADLINE_NS != 0;
    let value = ticks & !(process::SLEEP_WAKE_CHANNEL | process::SLEEP_DEADLINE_NS);
    if value == 0 {
        return 0;
    }
    if wakeable && crate::ipc::client_has_pending(slot) {
        return 1;
    }
    let pid = pcb_ref(slot).pid;
    let now = crate::timer::ticks();
    let now_ns = crate::timer::clock_ns();
    let (deadline, deadline_ns) = if ns_deadline {
        if value <= now_ns {
            return 0;
        }
        (0, value)
    } else {
        (now.saturating_add(value), 0)
    };
    save_current_syscall_context(frame, 0);
    let pcb = pcb_mut(slot);
    pcb.sleep_deadline = deadline;
    pcb.sleep_deadline_ns = deadline_ns;
    pcb.sleep_slices = pcb.slices;
    pcb.sleep_run_ticks = pcb.run_ticks;
    pcb.sleep_wake_channel = wakeable;
    pcb.slice_used = 0;
    pcb.state = ProcessState::BlockedSleep;
    SLEEP_BLOCKS.fetch_add(1, Ordering::Relaxed);
    #[cfg(feature = "m4f-stress-test")]
    let _ = pid;
    #[cfg(not(feature = "m4f-stress-test"))]
    if !ns_deadline {
        kprintln!(
            "FORGEFRAME: m4a sleep block pid={} ticks={} now={} deadline={} state=blocked-sleep",
            pid,
            value,
            now,
            deadline
        );
    }
    enter_scheduler()
}

/// Execute one M4V anonymous-memory syscall for the current process.
pub fn syscall_anon_current(frame: &SyscallFrame, number: u64) -> u64 {
    let slot = current_slot();
    if slot >= MAX_PROCESSES {
        fatal("anon syscall without a running process");
    }
    let (pid, root) = {
        let pcb = pcb_ref(slot);
        (pcb.pid, pcb.root)
    };
    match number {
        process::SYS_MAP_ANON => {
            let pcb = pcb_mut(slot);
            crate::anon::map(slot, pid, root, &mut pcb.resources, frame.rdi)
        }
        process::SYS_UNMAP_ANON => crate::anon::unmap(slot, pid, root, frame.rdi),
        _ => process::E_INVALID_ARGUMENT,
    }
}

/// M4B compositor-only input read. Copies one fixed 32-byte event and returns
/// 0, returns 1 without copying when channel work is pending, returns -1 bad
/// length, -2 bad pointer or -3 for any non-compositor caller. Blocks in
/// `BlockedInput` when neither input nor channel work is ready. `rdx` is an
/// optional bounded timeout in 100 Hz ticks (0 blocks indefinitely); when it
/// expires the call returns `INPUT_READ_TIMEOUT` (2) without copying an event.
pub fn syscall_input_current(frame: &SyscallFrame) -> u64 {
    let slot = current_slot();
    if slot >= MAX_PROCESSES {
        fatal("input syscall without a running process");
    }
    let (pid, root, is_compositor) = {
        let pcb = pcb_ref(slot);
        (pcb.pid, pcb.root, pcb.is_compositor)
    };
    if !is_compositor {
        kprintln!(
            "FORGEFRAME: m4b input read refused pid={} reason=not-compositor ret=-3",
            pid
        );
        return E_NOT_PERMITTED;
    }
    let pointer = frame.rdi;
    let length = frame.rsi;
    if length != crate::input::INPUT_EVENT_BYTES as u64 {
        kprintln!(
            "FORGEFRAME: m4b input read refused pid={} reason=bad-length len={} want={} ret=-1",
            pid,
            length,
            crate::input::INPUT_EVENT_BYTES
        );
        return E_INVALID_ARGUMENT;
    }
    if let Err(reason) =
        process::validate_user_write(root, pointer, crate::input::INPUT_EVENT_BYTES as u64)
    {
        kprintln!(
            "FORGEFRAME: m4b input read refused pid={} reason={} ptr=0x{:016x} ret=-2",
            pid,
            reason,
            pointer
        );
        return E_BAD_POINTER;
    }
    // M4G: drain queued input events before channel work so a client flooding
    // buffer updates during a disk listing cannot starve pointer and keyboard
    // input; once the ring is empty the next call reports channel work.
    if let Some(event) = crate::input::pop_event() {
        let bytes = event.to_bytes();
        if let Err(reason) = process::copy_to_user_in_root(root, pointer, &bytes) {
            kprintln!(
                "FORGEFRAME: m4b input read refused pid={} reason={} ptr=0x{:016x} ret=-2",
                pid,
                reason,
                pointer
            );
            return E_BAD_POINTER;
        }
        return 0;
    }
    if crate::ipc::compositor_has_work() {
        return 1;
    }
    let timeout = frame.rdx;
    // A maximum tick count polls without blocking so the compositor can drain
    // a fast input burst while it is already running.
    if timeout == u64::MAX {
        return crate::process::INPUT_READ_TIMEOUT;
    }
    save_current_syscall_context(frame, 0);
    let deadline = if timeout == 0 {
        0
    } else {
        crate::timer::ticks().saturating_add(timeout)
    };
    let pcb = pcb_mut(slot);
    pcb.state = ProcessState::BlockedInput;
    pcb.input_pending = false;
    pcb.input_ptr = pointer;
    pcb.input_deadline = deadline;
    enter_scheduler()
}

/// M4B compositor-only nonblocking batch input read. Copies up to
/// `max_events` (1..=32) queued events to user memory and returns the count, or
/// 0 when the ring is empty. Used to drain a fast key burst with few syscalls.
pub fn syscall_input_batch_current(frame: &SyscallFrame) -> u64 {
    let slot = current_slot();
    if slot >= MAX_PROCESSES {
        fatal("input batch without a running process");
    }
    let (pid, root, is_compositor) = {
        let pcb = pcb_ref(slot);
        (pcb.pid, pcb.root, pcb.is_compositor)
    };
    if !is_compositor {
        kprintln!(
            "FORGEFRAME: m4b input batch refused pid={} reason=not-compositor ret=-3",
            pid
        );
        return E_NOT_PERMITTED;
    }
    let pointer = frame.rdi;
    let max_events = frame.rsi;
    if max_events == 0 || max_events > 32 {
        kprintln!(
            "FORGEFRAME: m4b input batch refused pid={} reason=bad-count count={} ret=-1",
            pid,
            max_events
        );
        return E_INVALID_ARGUMENT;
    }
    let bytes = max_events * crate::input::INPUT_EVENT_BYTES as u64;
    if let Err(reason) = process::validate_user_write(root, pointer, bytes) {
        kprintln!(
            "FORGEFRAME: m4b input batch refused pid={} reason={} ptr=0x{:016x} ret=-2",
            pid,
            reason,
            pointer
        );
        return E_BAD_POINTER;
    }
    // Pop into a kernel staging buffer, then copy the whole slice in one
    // validated pass. Per-event copy_out would repeat page-table walks in the
    // interrupt-starved capture window.
    let staging = unsafe { &mut *core::ptr::addr_of_mut!(INPUT_BATCH_STAGING) };
    let mut count = 0usize;
    while count < max_events as usize {
        let Some(event) = crate::input::pop_event() else {
            break;
        };
        staging[count] = event;
        count += 1;
    }
    if count == 0 {
        return 0;
    }
    // SAFETY: InputEvent is repr(C) with size 32 and its field layout matches
    // the user ABI; only the initialized prefix is copied.
    let raw = unsafe {
        core::slice::from_raw_parts(
            staging.as_ptr() as *const u8,
            count * crate::input::INPUT_EVENT_BYTES,
        )
    };
    if let Err(reason) = process::copy_to_user_in_root(root, pointer, raw) {
        kprintln!(
            "FORGEFRAME: m4b input batch refused pid={} reason={} ptr=0x{:016x} ret=-2",
            pid,
            reason,
            pointer
        );
        return E_BAD_POINTER;
    }
    count as u64
}

static mut INPUT_BATCH_STAGING: [crate::input::InputEvent; 32] =
    [crate::input::InputEvent::EMPTY; 32];

/// Wake the compositor blocked in input_read. Called with IF=0: only
/// scheduler state changes, no allocation, lock or printing. Returns true
/// when a blocked compositor became ready.
fn wake_compositor_in_input() -> bool {
    let mut slot = 0usize;
    while slot < MAX_PROCESSES {
        let pcb = pcb_mut(slot);
        if pcb.state == ProcessState::BlockedInput && pcb.is_compositor {
            pcb.state = ProcessState::Ready;
            pcb.input_pending = true;
            return true;
        }
        slot += 1;
    }
    false
}

/// Set when a device IRQ readied a process. The IRQ exit path then reschedules
/// at once instead of returning to a running process or waiting for a tick.
static IRQ_WAKE_PENDING: AtomicBool = AtomicBool::new(false);

/// Note that an IRQ readied a process; consumed by the IRQ exit path.
pub fn note_irq_wake() {
    IRQ_WAKE_PENDING.store(true, Ordering::Relaxed);
}

/// True once after an IRQ readied a process.
pub fn take_irq_wake() -> bool {
    IRQ_WAKE_PENDING.swap(false, Ordering::Relaxed)
}

/// Wake the compositor blocked in input_read from the input IRQ path.
pub fn wake_input_reader_from_irq() {
    if wake_compositor_in_input() {
        note_irq_wake();
    }
}

/// Wake the compositor blocked in input_read when channel work arrives or a
/// client dies.
pub fn wake_compositor_for_channel() {
    let _ = wake_compositor_in_input();
}

/// Reschedule from a non-timer IRQ exit when the IRQ readied a process. If the
/// interrupt hit a running ring-3 process, save its context and enter the
/// scheduler immediately, exactly like a timer preemption. When it hit the
/// scheduler idle halt (no current process), returning to the loop already
/// reschedules at once. Called with IF=0 inside interrupt context.
pub fn reschedule_from_irq(frame: *mut TrapFrame) {
    let slot = current_slot();
    if slot >= MAX_PROCESSES || pcb_ref(slot).state != ProcessState::Running {
        return;
    }
    if frame.is_null() {
        return;
    }
    // SAFETY: the IRQ stub passes the live 176-byte trap frame on the stack.
    let trap = unsafe { &*frame };
    if trap.cs & 3 != 3 {
        return;
    }
    if pick_ready().is_none() {
        return;
    }
    let pcb = pcb_mut(slot);
    pcb.saved = *trap;
    // SAFETY: this process's own 16-byte-aligned FPU area, IF=0, CPL0.
    unsafe { pcb.fpu.save() };
    pcb.state = ProcessState::Ready;
    pcb.slice_used = 0;
    pcb.preemptions += 1;
    heap::leave_interrupt_context();
    enter_scheduler();
}

/// Wake a process sleeping with the wake-on-channel flag when a channel
/// message is queued for it. Timeout sleepers keep their full deadline.
pub fn wake_client_for_channel(slot: usize) {
    if slot >= MAX_PROCESSES {
        return;
    }
    let pcb = pcb_mut(slot);
    if pcb.state == ProcessState::BlockedSleep && pcb.sleep_wake_channel {
        pcb.sleep_deadline = 0;
        pcb.sleep_deadline_ns = 0;
        pcb.sleep_slices = 0;
        pcb.sleep_run_ticks = 0;
        pcb.sleep_wake_channel = false;
        pcb.state = ProcessState::Ready;
        pcb.saved.rax = 1;
    } else if pcb.state == ProcessState::BlockedWaitEvent && pcb.wait_pending {
        pcb.state = ProcessState::Ready;
    }
}

/// Complete a woken input read in scheduler context, outside interrupt
/// context. Copies one event, returns 1 for pending channel work, or blocks
/// again when neither is ready.
fn complete_input_reads() {
    for slot in 0..MAX_PROCESSES {
        let (ready, pending, is_compositor) = {
            let pcb = pcb_ref(slot);
            (
                pcb.state == ProcessState::Ready,
                pcb.input_pending,
                pcb.is_compositor,
            )
        };
        if !ready || !pending || !is_compositor {
            continue;
        }
        let (root, pointer) = {
            let pcb = pcb_ref(slot);
            (pcb.root, pcb.input_ptr)
        };
        if let Some(event) = crate::input::pop_event() {
            let bytes = event.to_bytes();
            let result = match process::copy_to_user_in_root(root, pointer, &bytes) {
                Ok(()) => 0u64,
                Err(_) => E_BAD_POINTER,
            };
            let pcb = pcb_mut(slot);
            pcb.input_pending = false;
            pcb.input_ptr = 0;
            pcb.input_deadline = 0;
            pcb.saved.rax = result;
            continue;
        }
        if crate::ipc::compositor_has_work() {
            let pcb = pcb_mut(slot);
            pcb.input_pending = false;
            pcb.input_ptr = 0;
            pcb.input_deadline = 0;
            pcb.saved.rax = 1;
            continue;
        }
        let pcb = pcb_mut(slot);
        pcb.input_pending = false;
        pcb.state = ProcessState::BlockedInput;
    }
}

/// Complete bounded input_read timeouts for the compositor. The call returns
/// `INPUT_READ_TIMEOUT` (2) so the compositor can run its bounded close
/// timeout fallback and then block again.
fn complete_input_timeouts() {
    let now = crate::timer::ticks();
    for slot in 0..MAX_PROCESSES {
        let (blocked, deadline, is_compositor) = {
            let pcb = pcb_ref(slot);
            (
                pcb.state == ProcessState::BlockedInput,
                pcb.input_deadline,
                pcb.is_compositor,
            )
        };
        if !blocked || !is_compositor || deadline == 0 || now < deadline {
            continue;
        }
        let pcb = pcb_mut(slot);
        pcb.input_deadline = 0;
        pcb.input_pending = false;
        pcb.input_ptr = 0;
        pcb.state = ProcessState::Ready;
        pcb.saved.rax = process::INPUT_READ_TIMEOUT;
    }
}

fn fs_lock_held() -> bool {
    // SAFETY: single core; bool read only.
    unsafe { *core::ptr::addr_of!(FS_LOCK_HELD) }
}

fn fs_lock_try_acquire() -> bool {
    if fs_lock_held() {
        return false;
    }
    // SAFETY: single core, IF=0 inside syscalls or scheduler loop.
    unsafe {
        *core::ptr::addr_of_mut!(FS_LOCK_HELD) = true;
    }
    true
}

fn fs_lock_release() {
    // SAFETY: single core, IF=0 inside syscalls or scheduler loop.
    unsafe {
        *core::ptr::addr_of_mut!(FS_LOCK_HELD) = false;
    }
}

fn fs_syscall_needs_lock(number: u64) -> bool {
    matches!(
        number,
        vfs::SYS_OPEN
            | vfs::SYS_CLOSE
            | vfs::SYS_READ
            | vfs::SYS_WRITE
            | vfs::SYS_UNLINK
            | vfs::SYS_MKDIR
            | vfs::SYS_RMDIR
            | vfs::SYS_RENAME
            | vfs::SYS_FSYNC
            | vfs::SYS_CHDIR
            | vfs::SYS_READDIR_FD
            | vfs::SYS_STAT
            | vfs::SYS_SET_ATTR
    )
}

/// Execute one VFS syscall for the current process. Mutating filesystem calls
/// acquire the kernel filesystem lock for the duration of the kernel work and
/// release it before returning to user mode. If the lock is held, the process
/// saves its syscall context, becomes `BlockedFsLock`, and sleeps in the
/// scheduler until the lock is released and `complete_fs_waits` retries it.
pub fn syscall_vfs_current(frame: &SyscallFrame, number: u64) -> u64 {
    let slot = current_slot();
    if slot >= MAX_PROCESSES {
        fatal("vfs syscall without a running process");
    }
    let pid = pcb_ref(slot).pid;
    let args = [frame.rdi, frame.rsi, frame.rdx, frame.r10];
    let needs_lock = fs_syscall_needs_lock(number);
    let mut acquired = false;
    if needs_lock {
        if !fs_lock_try_acquire() {
            save_current_syscall_context(frame, 0);
            let pcb = pcb_mut(slot);
            pcb.state = ProcessState::BlockedFsLock;
            pcb.fs_pending = true;
            pcb.fs_nr = number;
            pcb.fs_args = args;
            FS_LOCK_BLOCKS.fetch_add(1, Ordering::Relaxed);
            FS_LOCK_WAITERS.fetch_add(1, Ordering::Relaxed);
            kprintln!(
                "FORGEFRAME: m3d fs-lock blocked pid={} nr={} state=blocked-fs-lock lock-held=yes wait=yes",
                pid,
                number
            );
            enter_scheduler()
        }
        acquired = true;
    }
    let root = pcb_ref(slot).root;
    let result = {
        let pcb = pcb_mut(slot);
        vfs::dispatch(
            number,
            args,
            root,
            pid,
            &mut pcb.fds,
            &mut pcb.stdio,
            &mut pcb.cwd,
            &mut pcb.cwd_len,
        )
    };
    if acquired {
        fs_lock_release();
    }
    result
}

/// Complete filesystem syscalls that blocked on the filesystem lock. Runs in
/// the scheduler loop outside interrupt context when the lock is free.
fn complete_fs_waits() {
    for slot in 0..MAX_PROCESSES {
        let (blocked, pending) = {
            let pcb = pcb_ref(slot);
            (
                pcb.state == ProcessState::BlockedFsLock,
                pcb.fs_pending,
            )
        };
        if !blocked || !pending {
            continue;
        }
        if !fs_lock_try_acquire() {
            return;
        }
        let (number, args, aux, root, pid) = {
            let pcb = pcb_ref(slot);
            (pcb.fs_nr, pcb.fs_args, pcb.fs_aux, pcb.root, pcb.pid)
        };
        let result = if number == process::SYS_SPAWN {
            spawn_from_args(slot, pid, args)
        } else if number == process::SYS_SPAWN_STDIO {
            spawn_stdio_from_args(slot, pid, args, aux)
        } else {
            let pcb = pcb_mut(slot);
            vfs::dispatch(
                number,
                args,
                root,
                pid,
                &mut pcb.fds,
                &mut pcb.stdio,
                &mut pcb.cwd,
                &mut pcb.cwd_len,
            )
        };
        fs_lock_release();
        let pcb = pcb_mut(slot);
        pcb.fs_pending = false;
        pcb.fs_nr = 0;
        pcb.fs_args = [0; 4];
        pcb.fs_aux = 0;
        pcb.state = ProcessState::Ready;
        pcb.saved.rax = result;
        FS_LOCK_WAITERS.fetch_sub(1, Ordering::Relaxed);
        kprintln!(
            "FORGEFRAME: m3d fs-lock completed pid={} nr={} ret={} state=ready",
            pid,
            number,
            result as i64
        );
    }
}

/// Complete M4A channel receives that blocked in the scheduler loop. Runs
/// outside interrupt context; no allocation and no spinning.
fn complete_channel_waits() {
    for slot in 0..MAX_PROCESSES {
        let (blocked, pending) = {
            let pcb = pcb_ref(slot);
            (
                pcb.state == ProcessState::BlockedChannel,
                pcb.channel_pending,
            )
        };
        if !blocked || !pending {
            continue;
        }
        let (pid, root, pointer, is_compositor) = {
            let pcb = pcb_ref(slot);
            (pcb.pid, pcb.root, pcb.channel_ptr, pcb.is_compositor)
        };
        if let Some(result) =
            crate::ipc::try_complete_recv(slot, pid, root, is_compositor, pointer)
        {
            let pcb = pcb_mut(slot);
            pcb.channel_pending = false;
            pcb.channel_ptr = 0;
            pcb.state = ProcessState::Ready;
            pcb.saved.rax = result;
            kprintln!(
                "FORGEFRAME: m4a channel recv completed pid={} ret={} state=ready",
                pid,
                result as i64
            );
        }
    }
}

/// Execute one M4A syscall for the current process. A blocking receive saves
/// the syscall context, marks the process BlockedChannel and sleeps in the
/// scheduler until `complete_channel_waits` wakes it.
pub fn syscall_ipc_current(frame: &SyscallFrame, number: u64) -> u64 {
    let slot = current_slot();
    if slot >= MAX_PROCESSES {
        fatal("ipc syscall without a running process");
    }
    let (pid, root, is_compositor) = {
        let pcb = pcb_ref(slot);
        (pcb.pid, pcb.root, pcb.is_compositor)
    };
    let outcome = {
        let pcb = pcb_mut(slot);
        crate::ipc::dispatch(
            number,
            frame,
            slot,
            pid,
            root,
            &mut pcb.resources,
            is_compositor,
        )
    };
    match outcome {
        crate::ipc::IpcOutcome::Done(value) => value,
        crate::ipc::IpcOutcome::Block { ptr } => {
            save_current_syscall_context(frame, 0);
            let pcb = pcb_mut(slot);
            pcb.state = ProcessState::BlockedChannel;
            pcb.channel_pending = true;
            pcb.channel_ptr = ptr;
            kprintln!(
                "FORGEFRAME: m4a channel recv blocked pid={} ptr=0x{:016x} state=blocked-channel",
                pid,
                ptr
            );
            enter_scheduler()
        }
    }
}

fn syscall_console_read_current(frame: &SyscallFrame, slot: usize) -> u64 {
    let pid = pcb_ref(slot).pid;
    let pointer = frame.rsi;
    let length = frame.rdx;
    if length > ramfs::MAX_READ_BYTES as u64 {
        kprintln!(
            "FORGEFRAME: m3b console read refused pid={} reason=length-too-large len={} max={} ret=-1",
            pid,
            length,
            ramfs::MAX_READ_BYTES
        );
        return E_INVALID_ARGUMENT;
    }
    if length == 0 {
        return 0;
    }
    let root = pcb_ref(slot).root;
    if let Err(reason) = process::validate_user_write(root, pointer, length) {
        kprintln!(
            "FORGEFRAME: m3b console read refused pid={} reason={} ptr=0x{:016x} len={} ret=-2",
            pid,
            reason,
            pointer,
            length
        );
        return E_BAD_POINTER;
    }
    let want = (length as usize).min(64);
    let mut buffer = [0u8; 64];
    let count = console::pop_into(&mut buffer[..want]);
    if count != 0 {
        if let Err(reason) = process::copy_to_user_in_root(root, pointer, &buffer[..count]) {
            kprintln!(
                "FORGEFRAME: m3b console read refused pid={} reason={} ptr=0x{:016x} len={} ret=-2",
                pid,
                reason,
                pointer,
                count
            );
            return E_BAD_POINTER;
        }
        return count as u64;
    }
    // No input is ready: save the syscall context, record the blocked-on-console
    // state and sleep in the scheduler. No spinning and no polling here.
    save_current_syscall_context(frame, 0);
    let pcb = pcb_mut(slot);
    pcb.state = ProcessState::BlockedConsole;
    pcb.console_pending = false;
    pcb.console_ptr = pointer;
    pcb.console_len = length;
    CONSOLE_BLOCKS.fetch_add(1, Ordering::Relaxed);
    enter_scheduler()
}

/// Wake the first process blocked on fd 0. Called from the console IRQ path
/// with IF=0: it only flips scheduler state, no allocation, lock or printing.
pub fn wake_console_reader_from_irq() {
    let mut slot = 0usize;
    while slot < MAX_PROCESSES {
        let pcb = pcb_mut(slot);
        if pcb.state == ProcessState::BlockedConsole {
            pcb.state = ProcessState::Ready;
            pcb.console_pending = true;
            note_irq_wake();
            return;
        }
        slot += 1;
    }
}

/// Complete a woken console read in scheduler context, outside interrupt
/// context. If the ring was emptied before the copy, the process blocks again.
fn complete_console_reads() {
    for slot in 0..MAX_PROCESSES {
        let (ready, pending) = {
            let pcb = pcb_ref(slot);
            (
                pcb.state == ProcessState::Ready,
                pcb.console_pending,
            )
        };
        if !ready || !pending {
            continue;
        }
        let pointer = pcb_ref(slot).console_ptr;
        let length = pcb_ref(slot).console_len;
        let root = pcb_ref(slot).root;
        let pid = pcb_ref(slot).pid;
        let want = (length as usize).min(64);
        let mut buffer = [0u8; 64];
        let count = console::pop_into(&mut buffer[..want]);
        if count == 0 {
            let pcb = pcb_mut(slot);
            pcb.state = ProcessState::BlockedConsole;
            pcb.console_pending = false;
            continue;
        }
        let result = process::copy_to_user_in_root(root, pointer, &buffer[..count]);
        let pcb = pcb_mut(slot);
        pcb.console_pending = false;
        pcb.console_ptr = 0;
        pcb.console_len = 0;
        match result {
            Ok(()) => {
                pcb.saved.rax = count as u64;
            }
            Err(reason) => {
                pcb.saved.rax = E_BAD_POINTER;
                kprintln!(
                    "FORGEFRAME: m3b console wake copy failed pid={} reason={} ptr=0x{:016x} len={}",
                    pid,
                    reason,
                    pointer,
                    count
                );
            }
        }
    }
}

/// List one file name from the read-only RAM filesystem. Returns the name
/// length, 0 at end of directory, -1 on a bad argument and -2 on a bad user
/// pointer.
pub fn syscall_readdir_current(frame: &SyscallFrame) -> u64 {
    let slot = current_slot();
    if slot >= MAX_PROCESSES {
        fatal("readdir without a running process");
    }
    let pid = pcb_ref(slot).pid;
    let index = frame.rdi;
    let pointer = frame.rsi;
    let length = frame.rdx;
    if length == 0 || length > 4096 {
        kprintln!(
            "FORGEFRAME: m3b readdir refused pid={} reason=bad-length len={} ret=-1",
            pid,
            length
        );
        return E_INVALID_ARGUMENT;
    }
    let root = pcb_ref(slot).root;
    if let Err(reason) = process::validate_user_write(root, pointer, length) {
        kprintln!(
            "FORGEFRAME: m3b readdir refused pid={} reason={} ptr=0x{:016x} len={} ret=-2",
            pid,
            reason,
            pointer,
            length
        );
        return E_BAD_POINTER;
    }
    let count = ramfs::file_count() as u64;
    if index >= count {
        return 0;
    }
    let Some(file) = ramfs::file(index as usize) else {
        return 0;
    };
    let name = file.name.as_bytes();
    if name.is_empty() || length < (name.len() + 1) as u64 || name.len() >= 80 {
        kprintln!(
            "FORGEFRAME: m3b readdir refused pid={} index={} reason=buffer-too-small len={} ret=-1",
            pid,
            index,
            length
        );
        return E_INVALID_ARGUMENT;
    }
    let mut buffer = [0u8; 80];
    let mut position = 0usize;
    while position < name.len() {
        buffer[position] = name[position];
        position += 1;
    }
    buffer[position] = 0;
    if let Err(reason) = process::copy_to_user_in_root(root, pointer, &buffer[..position + 1]) {
        kprintln!(
            "FORGEFRAME: m3b readdir refused pid={} reason={} ptr=0x{:016x} len={} ret=-2",
            pid,
            reason,
            pointer,
            length
        );
        return E_BAD_POINTER;
    }
    name.len() as u64
}

/// Copy the read-only kernel figures out to a validated user buffer.
pub fn syscall_sysinfo_current(frame: &SyscallFrame) -> u64 {
    let slot = current_slot();
    if slot >= MAX_PROCESSES {
        fatal("sysinfo without a running process");
    }
    let pid = pcb_ref(slot).pid;
    let pointer = frame.rdi;
    let length = frame.rsi;
    let size = core::mem::size_of::<process::SysInfo>() as u64;
    let min_size = process::SYSINFO_MIN_BYTES as u64;
    if length < min_size {
        kprintln!(
            "FORGEFRAME: m3b sysinfo refused pid={} reason=short-buffer len={} need={} ret=-1",
            pid,
            length,
            min_size
        );
        return E_INVALID_ARGUMENT;
    }
    // M4K compatibility: accept any buffer from the first released 13-field
    // size (104 bytes) upward, copy min(len, struct size) and return the
    // bytes written so callers can detect fields past a shorter kernel struct.
    let copy_len = if length < size { length } else { size };
    let root = pcb_ref(slot).root;
    if let Err(reason) = process::validate_user_write(root, pointer, copy_len) {
        kprintln!(
            "FORGEFRAME: m3b sysinfo refused pid={} reason={} ptr=0x{:016x} len={} ret=-2",
            pid,
            reason,
            pointer,
            length
        );
        return E_BAD_POINTER;
    }
    let frame_stats = crate::memory::frames::stats();
    let heap_stats = crate::heap::stats();
    let (wall_seconds, wall_fraction, timezone_minutes, rtc_valid) = crate::rtc::wall_time();
    let net_counters = crate::net::counters();
    let net_config = crate::net::extended_counters();
    let info = process::SysInfo {
        free_frames: frame_stats.map(|stats| stats.free).unwrap_or(0),
        total_frames: frame_stats.map(|stats| stats.total).unwrap_or(0),
        allocated_frames: frame_stats.map(|stats| stats.allocated).unwrap_or(0),
        heap_in_use_bytes: heap_stats.in_use_bytes,
        heap_mapped_bytes: heap_stats.mapped_bytes,
        ticks: crate::timer::ticks(),
        tick_hz: crate::timer::TICK_HZ,
        idle_halts: idle_halt_count(),
        console_blocks: console_block_count(),
        console_overflow: crate::console::overflow_count(),
        shell_restarts: crate::supervisor::restarts(),
        max_shell_restarts: crate::supervisor::max_restarts(),
        console_pushed: crate::console::pushed_count(),
        display_scale_percent: crate::display::scale_percent(),
        wall_time_seconds: wall_seconds,
        wall_time_fraction_ticks: wall_fraction,
        timezone_offset_minutes: timezone_minutes,
        wall_time_rtc_valid: if rtc_valid { 1 } else { 0 },
        serial_dropped: crate::serial::dropped_count(),
        net_rx_frames: net_counters.rx_frames,
        net_tx_frames: net_counters.tx_frames,
        net_rx_dropped: net_counters.rx_dropped,
        net_bad_checksum: net_counters.bad_checksum,
        net_malformed: net_counters.malformed,
        net_arp_requests: net_counters.arp_requests,
        net_arp_replies: net_counters.arp_replies,
        net_arp_cache_hits: net_counters.arp_cache_hits,
        net_arp_cache_misses: net_counters.arp_cache_misses,
        net_arp_expired: net_counters.arp_expired,
        net_fragments_refused: net_counters.fragments_refused,
        net_link_up: net_config.link,
        net_config_state: net_config.state,
        net_ipv4: net_config.ipv4,
        net_netmask: net_config.netmask,
        net_gateway: net_config.gateway,
        net_dns: net_config.dns,
        net_dhcp_server: net_config.dhcp_server,
        net_lease_seconds: net_config.lease_seconds,
        net_lease_remaining_ticks: net_config.lease_remaining_ticks,
        net_dhcp_enabled: net_config.dhcp_enabled,
        clock_source: crate::timer::clock_source(),
        clock_hz: crate::timer::clock_hz(),
    };
    // SAFETY: SysInfo is repr(C) with 42 plain 8-byte fields (336 bytes) and
    // no padding; the pointer is valid for the duration of this copy.
    let bytes = unsafe {
        core::slice::from_raw_parts(
            &info as *const process::SysInfo as *const u8,
            copy_len as usize,
        )
    };
    if let Err(reason) = process::copy_to_user_in_root(root, pointer, bytes) {
        kprintln!(
            "FORGEFRAME: m3b sysinfo refused pid={} reason={} ptr=0x{:016x} len={} ret=-2",
            pid,
            reason,
            pointer,
            length
        );
        return E_BAD_POINTER;
    }
    copy_len
}

/// M5B-2 network syscalls. Validates every user pointer and argument before
/// copying or touching the network. ICMP echo and DNS resolve block in tickless
/// idle inside the syscall until their tick deadline or a reply arrives.
pub fn syscall_net_current(frame: &SyscallFrame, number: u64) -> u64 {
    let slot = current_slot();
    if slot >= MAX_PROCESSES {
        fatal("net syscall without a running process");
    }
    let pid = pcb_ref(slot).pid;
    let root = pcb_ref(slot).root;
    match number {
        process::SYS_NET_INFO => {
            let pointer = frame.rdi;
            let length = frame.rsi;
            let size = core::mem::size_of::<process::NetInfo>() as u64;
            if length < size {
                kprintln!(
                    "FORGEFRAME: m5b net_info refused pid={} reason=short-buffer len={} need={} ret=-1",
                    pid, length, size
                );
                return E_INVALID_ARGUMENT;
            }
            if let Err(reason) = process::validate_user_write(root, pointer, size) {
                kprintln!(
                    "FORGEFRAME: m5b net_info refused pid={} reason={} ptr=0x{:016x} len={} ret=-2",
                    pid, reason, pointer, length
                );
                return E_BAD_POINTER;
            }
            let info = crate::net::extended_counters();
            // SAFETY: NetInfo is repr(C) with 67 plain u64 fields and no padding.
            let bytes = unsafe {
                core::slice::from_raw_parts(&info as *const process::NetInfo as *const u8, size as usize)
            };
            if let Err(reason) = process::copy_to_user_in_root(root, pointer, bytes) {
                kprintln!(
                    "FORGEFRAME: m5b net_info refused pid={} reason={} ptr=0x{:016x} ret=-2",
                    pid, reason, pointer
                );
                return E_BAD_POINTER;
            }
            0
        }
        process::SYS_ICMP_ECHO => {
            let raw_addr = frame.rdi;
            let payload_len = frame.rsi;
            let timeout_ticks = frame.rdx;
            if raw_addr > u32::MAX as u64 || payload_len > crate::net::icmp::MAX_ECHO_PAYLOAD as u64 {
                return E_INVALID_ARGUMENT;
            }
            let destination = [
                ((raw_addr >> 24) & 0xff) as u8,
                ((raw_addr >> 16) & 0xff) as u8,
                ((raw_addr >> 8) & 0xff) as u8,
                (raw_addr & 0xff) as u8,
            ];
            let result = crate::net::icmp::echo_request(destination, payload_len as usize, timeout_ticks);
            kprintln!(
                "FORGEFRAME: m5b icmp_echo syscall pid={} dst={}.{}.{}.{} payload={} timeout={} ret={}",
                pid, destination[0], destination[1], destination[2], destination[3],
                payload_len, timeout_ticks, result
            );
            result as u64
        }
        process::SYS_DNS_RESOLVE => {
            let name_ptr = frame.rdi;
            let name_len = frame.rsi;
            let out_ptr = frame.rdx;
            let timeout_ticks = frame.r10;
            if name_len == 0 || name_len > crate::net::dns::MAX_NAME_BYTES as u64 {
                kprintln!(
                    "FORGEFRAME: m5b dns_resolve refused pid={} reason=bad-name-length len={} ret=-1",
                    pid, name_len
                );
                return E_INVALID_ARGUMENT;
            }
            let mut name = [0u8; crate::net::dns::MAX_NAME_BYTES + 1];
            if let Err(reason) = process::copy_from_user_in_root(root, &mut name[..name_len as usize], name_ptr) {
                kprintln!(
                    "FORGEFRAME: m5b dns_resolve refused pid={} reason={} ptr=0x{:016x} ret=-2",
                    pid, reason, name_ptr
                );
                return E_BAD_POINTER;
            }
            let out_size = (crate::net::dns::MAX_ADDRESSES * 4) as u64;
            if let Err(reason) = process::validate_user_write(root, out_ptr, out_size) {
                kprintln!(
                    "FORGEFRAME: m5b dns_resolve refused pid={} reason={} out=0x{:016x} ret=-2",
                    pid, reason, out_ptr
                );
                return E_BAD_POINTER;
            }
            let mut addresses = [[0u8; 4]; crate::net::dns::MAX_ADDRESSES];
            let result = crate::net::dns::resolve(&name[..name_len as usize], timeout_ticks, &mut addresses);
            let code = match result {
                Ok(count) => {
                    let bytes = (count * 4) as usize;
                    // SAFETY: `addresses` is a live stack array and `bytes` is
                    // at most its full 16-byte size (count <= MAX_ADDRESSES).
                    let address_bytes = unsafe {
                        core::slice::from_raw_parts(addresses.as_ptr() as *const u8, bytes)
                    };
                    if let Err(reason) = process::copy_to_user_in_root(root, out_ptr, address_bytes) {
                        kprintln!(
                            "FORGEFRAME: m5b dns_resolve refused pid={} reason={} out=0x{:016x} ret=-2",
                            pid, reason, out_ptr
                        );
                        return E_BAD_POINTER;
                    }
                    count as i64
                }
                Err(error) => error.code(),
            };
            kprintln!(
                "FORGEFRAME: m5b dns_resolve syscall pid={} name-len={} timeout={} ret={}",
                pid, name_len, timeout_ticks, code
            );
            code as u64
        }
        _ => E_INVALID_ARGUMENT,
    }
}

/// Descriptor binding for `fd`: stdio slots 0..2 live in the PCB stdio array,
/// descriptor slots 3..10 in the fd table. Returns None for out-of-range fds.
fn fd_kind_for(slot: usize, fd: u64) -> Option<vfs::FdKind> {
    if fd < vfs::FD_BASE {
        Some(pcb_ref(slot).stdio[fd as usize].kind)
    } else if fd < vfs::FD_BASE + vfs::MAX_FDS as u64 {
        Some(pcb_ref(slot).fds[(fd - vfs::FD_BASE) as usize].kind)
    } else {
        None
    }
}

fn clear_fd_entry(slot: usize, fd: u64) {
    let pcb = pcb_mut(slot);
    if fd < vfs::FD_BASE {
        pcb.stdio[fd as usize] = vfs::FdEntry::CLOSED;
    } else if fd < vfs::FD_BASE + vfs::MAX_FDS as u64 {
        pcb.fds[(fd - vfs::FD_BASE) as usize] = vfs::FdEntry::CLOSED;
    }
}

/// Wake blocked pipe readers when data is available or every writer is closed,
/// and blocked writers when space is available or every reader is closed.
/// Called with IF=0; it only changes scheduler state (no allocation or print).
fn wake_pipe_waiters(pipe_id: u16) {
    let index = pipe_id as usize;
    let active = pipe::is_active(index);
    let available = if active { pipe::available(index) } else { 0 };
    let free = if active { pipe::free_space(index) } else { 0 };
    let readers = if active { pipe::readers(index) } else { 0 };
    let writers = if active { pipe::writers(index) } else { 0 };
    for slot in 0..MAX_PROCESSES {
        let pcb = pcb_mut(slot);
        if pcb.pipe_pending && pcb.pipe_id == pipe_id {
            if pcb.state == ProcessState::BlockedPipeRead && (available > 0 || writers == 0) {
                pcb.state = ProcessState::Ready;
            } else if pcb.state == ProcessState::BlockedPipeWrite && (free > 0 || readers == 0) {
                pcb.state = ProcessState::Ready;
            }
        }
        if pcb.state == ProcessState::BlockedWaitEvent && pcb.wait_pending {
            let count = pcb.wait_fd_count as usize;
            let mut watches = false;
            let mut i = 0usize;
            while i < count && i < 4 {
                if pcb.wait_pipe_ids[i] == pipe_id {
                    watches = true;
                    break;
                }
                i += 1;
            }
            if watches {
                pcb.state = ProcessState::Ready;
            }
        }
    }
}

/// True when a pipe end is ready for the corresponding read or write call.
fn pipe_end_ready(pipe_id: u16, is_write: bool) -> bool {
    let index = pipe_id as usize;
    if !pipe::is_active(index) {
        return true;
    }
    if is_write {
        pipe::free_space(index) > 0 || pipe::readers(index) == 0
    } else {
        pipe::available(index) > 0 || pipe::writers(index) == 0
    }
}

/// Evaluate a waiting process's message and pipe readiness. Consumes a queued
/// message when the waiter passed a destination pointer. Runs with IF=0 in
/// syscall or scheduler context.
fn evaluate_wait_event_args(
    slot: usize,
    pid: u64,
    root: u64,
    msg_ptr: u64,
    count: usize,
    ids: [u16; 4],
    writes: [bool; 4],
) -> Result<u64, u64> {
    let mut mask = 0u64;
    match crate::ipc::wait_event_message(slot, pid, root, msg_ptr) {
        Ok(true) => mask |= 1,
        Ok(false) => {}
        Err(code) => return Err(code),
    }
    let mut i = 0usize;
    while i < count && i < 4 {
        if pipe_end_ready(ids[i], writes[i]) {
            mask |= 1u64 << (1 + i);
        }
        i += 1;
    }
    Ok(mask)
}

/// Evaluate a blocked wait_event call from the saved PCB description.
fn evaluate_wait_event(slot: usize) -> Result<u64, u64> {
    let (pid, root, msg_ptr, count, ids, writes) = {
        let pcb = pcb_ref(slot);
        (
            pcb.pid,
            pcb.root,
            pcb.wait_msg_ptr,
            pcb.wait_fd_count as usize,
            pcb.wait_pipe_ids,
            pcb.wait_pipe_write,
        )
    };
    evaluate_wait_event_args(slot, pid, root, msg_ptr, count, ids, writes)
}

fn finish_wait_event(slot: usize, result: u64, log_wake: bool) {
    {
        let pcb = pcb_mut(slot);
        pcb.wait_pending = false;
        pcb.wait_msg_ptr = 0;
        pcb.wait_deadline = 0;
        pcb.wait_deadline_ns = 0;
        pcb.wait_fd_count = 0;
        pcb.wait_pipe_ids = [0; 4];
        pcb.wait_pipe_write = [false; 4];
        pcb.state = ProcessState::Ready;
        pcb.saved.rax = result;
    }
    if log_wake {
        let wakes = WAIT_EVENT_WAKES.fetch_add(1, Ordering::Relaxed) + 1;
        if wakes <= 4 || wakes % 2000 == 0 {
            kprintln!(
                "FORGEFRAME: m5p wait_event complete pid={} result={} wakes={}",
                pcb_ref(slot).pid,
                result as i64,
                wakes
            );
        }
    }
}

/// Complete woken or timed-out wait_event calls in scheduler context.
fn complete_wait_events() {
    let now = crate::timer::ticks();
    let now_ns = crate::timer::clock_ns();
    for slot in 0..MAX_PROCESSES {
        let (pending, state, deadline, deadline_ns) = {
            let pcb = pcb_ref(slot);
            (
                pcb.wait_pending,
                pcb.state,
                pcb.wait_deadline,
                pcb.wait_deadline_ns,
            )
        };
        if !pending {
            continue;
        }
        let woke = state == ProcessState::Ready;
        let blocked = state == ProcessState::BlockedWaitEvent;
        if !woke && !blocked {
            continue;
        }
        let timed_out = if deadline_ns != 0 {
            now_ns >= deadline_ns
        } else {
            deadline != 0 && now >= deadline
        };
        let expired = blocked && timed_out;
        if blocked && !expired {
            continue;
        }
        match evaluate_wait_event(slot) {
            Ok(mask) if mask != 0 => finish_wait_event(slot, mask, true),
            Err(code) => finish_wait_event(slot, code, true),
            Ok(_) => {
                if timed_out {
                    finish_wait_event(slot, 0, true);
                } else {
                    pcb_mut(slot).state = ProcessState::BlockedWaitEvent;
                }
            }
        }
    }
}

/// M5P wait_event(msg_ptr, msg_len, fds_ptr, fd_count, timeout_ticks).
/// Validates every argument and descriptor before any event is consumed; the
/// final readiness check runs with interrupts disabled immediately before the
/// process enters BlockedWaitEvent, so a concurrent wake-up cannot be lost.
/// This syscall reads only rdi, rsi, rdx, r10 and r8; it never reads r9.
pub fn syscall_wait_event_current(frame: &SyscallFrame) -> u64 {
    syscall_wait_event_impl(frame, false)
}

/// M4V wait_event_ns(msg_ptr, msg_len, fds_ptr, fd_count, deadline_ns).
/// Same ABI and blocking rules as syscall 37, but r8 is an absolute
/// monotonic-nanosecond deadline from clock_ns() (`0` polls, `u64::MAX` waits
/// without timeout). It also reads only rdi, rsi, rdx, r10 and r8.
pub fn syscall_wait_event_ns_current(frame: &SyscallFrame) -> u64 {
    syscall_wait_event_impl(frame, true)
}

fn syscall_wait_event_impl(frame: &SyscallFrame, ns_deadline: bool) -> u64 {
    let slot = current_slot();
    if slot >= MAX_PROCESSES {
        fatal("wait_event without a running process");
    }
    let (pid, root) = {
        let pcb = pcb_ref(slot);
        (pcb.pid, pcb.root)
    };
    let msg_ptr = frame.rdi;
    let msg_len = frame.rsi;
    let fds_ptr = frame.rdx;
    let fd_count = frame.r10;
    let timeout = frame.r8;
    let invalid = |reason: &'static str| -> u64 {
        kprintln!(
            "FORGEFRAME: m5p wait_event refused pid={} reason={} ret=-1",
            pid, reason
        );
        E_INVALID_ARGUMENT
    };
    if fd_count > 4 {
        return invalid("fd-count");
    }
    if msg_ptr == 0 {
        if msg_len != 0 {
            return invalid("msg-len");
        }
    } else if msg_len != 64 {
        return invalid("msg-len");
    }
    if fd_count > 0 && fds_ptr == 0 {
        return invalid("fds-pointer");
    }
    if msg_ptr != 0 {
        if let Err(reason) = process::validate_user_write(root, msg_ptr, 64) {
            kprintln!(
                "FORGEFRAME: m5p wait_event refused pid={} reason={} ptr=0x{:016x} ret=-2",
                pid, reason, msg_ptr
            );
            return E_BAD_POINTER;
        }
    }
    let mut ids = [0u16; 4];
    let mut writes = [false; 4];
    if fd_count > 0 {
        let mut raw = [0u8; 32];
        let bytes = (fd_count * 8) as usize;
        if let Err(reason) = process::copy_from_user_in_root(root, &mut raw[..bytes], fds_ptr) {
            kprintln!(
                "FORGEFRAME: m5p wait_event refused pid={} reason={} ptr=0x{:016x} ret=-2",
                pid, reason, fds_ptr
            );
            return E_BAD_POINTER;
        }
        let mut i = 0usize;
        while i < fd_count as usize {
            let fd = i64::from_le_bytes([
                raw[i * 8],
                raw[i * 8 + 1],
                raw[i * 8 + 2],
                raw[i * 8 + 3],
                raw[i * 8 + 4],
                raw[i * 8 + 5],
                raw[i * 8 + 6],
                raw[i * 8 + 7],
            ]);
            if fd < 0 {
                return invalid("fd");
            }
            match fd_kind_for(slot, fd as u64) {
                Some(vfs::FdKind::PipeRead { pipe }) => {
                    ids[i] = pipe;
                    writes[i] = false;
                }
                Some(vfs::FdKind::PipeWrite { pipe }) => {
                    ids[i] = pipe;
                    writes[i] = true;
                }
                _ => return invalid("fd"),
            }
            i += 1;
        }
    }
    if msg_ptr != 0 && !crate::ipc::wait_event_channel_valid(slot, pid) {
        kprintln!(
            "FORGEFRAME: m5p wait_event refused pid={} reason=no-compositor-channel ret=-3",
            pid
        );
        return E_NOT_PERMITTED;
    }
    // Final readiness check with interrupts disabled immediately before the
    // state change to BlockedWaitEvent. SYSCALL enters with IF=0 and this path
    // never enables interrupts, so no wake-up can slip between check and block.
    let mask = match evaluate_wait_event_args(slot, pid, root, msg_ptr, fd_count as usize, ids, writes) {
        Ok(mask) => mask,
        Err(code) => return code,
    };
    if mask != 0 {
        let ready = WAIT_EVENT_READY_LOGS.fetch_add(1, Ordering::Relaxed) + 1;
        if ready <= 4 || ready % 2000 == 0 {
            kprintln!(
                "FORGEFRAME: m5p wait_event ready pid={} mask=0x{:x} blocked=no ready-count={}",
                pid, mask, ready
            );
        }
        return mask;
    }
    if timeout == 0 {
        return 0;
    }
    let (deadline, deadline_ns) = if ns_deadline {
        if timeout == u64::MAX {
            (0, 0)
        } else {
            let now_ns = crate::timer::clock_ns();
            if timeout <= now_ns {
                return 0;
            }
            (0, timeout)
        }
    } else if timeout == u64::MAX {
        (0, 0)
    } else {
        (crate::timer::ticks().saturating_add(timeout), 0)
    };
    save_current_syscall_context(frame, 0);
    {
        let pcb = pcb_mut(slot);
        pcb.wait_pending = true;
        pcb.wait_msg_ptr = msg_ptr;
        pcb.wait_deadline = deadline;
        pcb.wait_deadline_ns = deadline_ns;
        pcb.wait_fd_count = fd_count as u8;
        pcb.wait_pipe_ids = ids;
        pcb.wait_pipe_write = writes;
        pcb.state = ProcessState::BlockedWaitEvent;
        pcb.slice_used = 0;
    }
    let blocks = WAIT_EVENT_BLOCKS.fetch_add(1, Ordering::Relaxed) + 1;
    if blocks <= 4 || blocks % 2000 == 0 {
        kprintln!(
            "FORGEFRAME: m5p wait_event block pid={} fds={} msg={} timeout={} deadline={} blocks={} state=blocked-wait-event",
            pid,
            fd_count,
            yes_no(msg_ptr != 0),
            if timeout == u64::MAX { -1i64 } else { timeout as i64 },
            if deadline_ns != 0 { deadline_ns } else { deadline },
            blocks
        );
    }
    enter_scheduler()
}

/// Gate helper: wait_event block and completion counts.
#[allow(dead_code)]
pub fn wait_event_counts() -> (u64, u64) {
    (
        WAIT_EVENT_BLOCKS.load(Ordering::Relaxed),
        WAIT_EVENT_WAKES.load(Ordering::Relaxed),
    )
}

fn syscall_pipe_read_current(frame: &SyscallFrame, slot: usize, pipe_id: u16) -> u64 {
    let pid = pcb_ref(slot).pid;
    let root = pcb_ref(slot).root;
    let pointer = frame.rsi;
    let length = frame.rdx;
    let index = pipe_id as usize;
    if !pipe::is_active(index) {
        kprintln!(
            "FORGEFRAME: m5a pipe eof pid={} pipe={} role=reader bytes=0 ret=0",
            pid,
            pipe_id
        );
        return 0;
    }
    if length > vfs::MAX_IO_BYTES as u64 {
        kprintln!(
            "FORGEFRAME: m5a pipe read refused pid={} pipe={} reason=length-too-large len={} max={} ret=-1",
            pid,
            pipe_id,
            length,
            vfs::MAX_IO_BYTES
        );
        return process::E_INVALID_ARGUMENT;
    }
    if length == 0 {
        return 0;
    }
    if let Err(reason) = process::validate_user_write(root, pointer, length) {
        kprintln!(
            "FORGEFRAME: m5a pipe read refused pid={} pipe={} reason={} ptr=0x{:016x} len={} ret=-2",
            pid,
            pipe_id,
            reason,
            pointer,
            length
        );
        return process::E_BAD_POINTER;
    }
    if pipe::available(index) > 0 {
        let mut buffer = [0u8; vfs::MAX_IO_BYTES];
        let count = pipe::pop(index, &mut buffer[..length as usize]);
        if let Err(reason) = process::copy_to_user_in_root(root, pointer, &buffer[..count]) {
            kprintln!(
                "FORGEFRAME: m5a pipe read refused pid={} pipe={} reason={} ptr=0x{:016x} len={} ret=-2",
                pid,
                pipe_id,
                reason,
                pointer,
                count
            );
            return process::E_BAD_POINTER;
        }
        wake_pipe_waiters(pipe_id);
        kprintln!(
            "FORGEFRAME: m5a pipe read pid={} pipe={} bytes={} ret={} available-left={}",
            pid,
            pipe_id,
            count,
            count,
            pipe::available(index)
        );
        return count as u64;
    }
    if pipe::writers(index) == 0 {
        kprintln!(
            "FORGEFRAME: m5a pipe eof pid={} pipe={} role=reader bytes=0 ret=0",
            pid,
            pipe_id
        );
        return 0;
    }
    save_current_syscall_context(frame, 0);
    let pcb = pcb_mut(slot);
    pcb.state = ProcessState::BlockedPipeRead;
    pcb.pipe_pending = true;
    pcb.pipe_write = false;
    pcb.pipe_id = pipe_id;
    pcb.pipe_ptr = pointer;
    pcb.pipe_len = length;
    PIPE_BLOCKS.fetch_add(1, Ordering::Relaxed);
    kprintln!(
        "FORGEFRAME: m5a pipe block pid={} pipe={} role=reader len={} available=0 writers={} state=blocked-pipe-read",
        pid,
        pipe_id,
        length,
        pipe::writers(index)
    );
    enter_scheduler()
}

fn syscall_pipe_write_current(frame: &SyscallFrame, slot: usize, pipe_id: u16) -> u64 {
    let pid = pcb_ref(slot).pid;
    let root = pcb_ref(slot).root;
    let pointer = frame.rsi;
    let length = frame.rdx;
    let index = pipe_id as usize;
    if length > vfs::MAX_IO_BYTES as u64 {
        kprintln!(
            "FORGEFRAME: m5a pipe write refused pid={} pipe={} reason=length-too-large len={} max={} ret=-1",
            pid,
            pipe_id,
            length,
            vfs::MAX_IO_BYTES
        );
        return process::E_INVALID_ARGUMENT;
    }
    if length == 0 {
        return 0;
    }
    if !pipe::is_active(index) || pipe::readers(index) == 0 {
        kprintln!(
            "FORGEFRAME: m5a pipe write refused pid={} pipe={} reason=broken-pipe ret=-13",
            pid,
            pipe_id
        );
        return process::E_BROKEN_PIPE;
    }
    let free = pipe::free_space(index);
    if free > 0 {
        let want = (length as usize).min(free);
        let mut buffer = [0u8; vfs::MAX_IO_BYTES];
        if let Err(reason) = process::copy_from_user_in_root(root, &mut buffer[..want], pointer) {
            kprintln!(
                "FORGEFRAME: m5a pipe write refused pid={} pipe={} reason={} ptr=0x{:016x} len={} ret=-2",
                pid,
                pipe_id,
                reason,
                pointer,
                want
            );
            return process::E_BAD_POINTER;
        }
        let written = pipe::push(index, &buffer[..want]);
        wake_pipe_waiters(pipe_id);
        kprintln!(
            "FORGEFRAME: m5a pipe write pid={} pipe={} bytes={} requested={} ret={} free-left={}",
            pid,
            pipe_id,
            written,
            length,
            written,
            pipe::free_space(index)
        );
        return written as u64;
    }
    // The pipe is full. Validate the source buffer before blocking so a bad
    // pointer fails immediately, then sleep in the scheduler.
    let mut probe = [0u8; vfs::MAX_IO_BYTES];
    if let Err(reason) = process::copy_from_user_in_root(root, &mut probe[..length as usize], pointer)
    {
        kprintln!(
            "FORGEFRAME: m5a pipe write refused pid={} pipe={} reason={} ptr=0x{:016x} len={} ret=-2",
            pid,
            pipe_id,
            reason,
            pointer,
            length
        );
        return process::E_BAD_POINTER;
    }
    save_current_syscall_context(frame, 0);
    let pcb = pcb_mut(slot);
    pcb.state = ProcessState::BlockedPipeWrite;
    pcb.pipe_pending = true;
    pcb.pipe_write = true;
    pcb.pipe_id = pipe_id;
    pcb.pipe_ptr = pointer;
    pcb.pipe_len = length;
    PIPE_BLOCKS.fetch_add(1, Ordering::Relaxed);
    kprintln!(
        "FORGEFRAME: m5a pipe block pid={} pipe={} role=writer len={} free=0 readers={} state=blocked-pipe-write",
        pid,
        pipe_id,
        length,
        pipe::readers(index)
    );
    enter_scheduler()
}

/// Complete pipe reads and writes that were woken in `wake_pipe_waiters`.
/// Runs in the scheduler loop outside interrupt context. If the condition no
/// longer holds (another end took the data or filled the space), the process
/// blocks again rather than spinning.
fn complete_pipe_waits() {
    for slot in 0..MAX_PROCESSES {
        let (ready, pending) = {
            let pcb = pcb_ref(slot);
            (
                pcb.state == ProcessState::Ready && pcb.pipe_pending,
                pcb.pipe_pending,
            )
        };
        if !ready || !pending {
            continue;
        }
        let (pid, root, pipe_id, is_write, pointer, length) = {
            let pcb = pcb_ref(slot);
            (
                pcb.pid,
                pcb.root,
                pcb.pipe_id,
                pcb.pipe_write,
                pcb.pipe_ptr,
                pcb.pipe_len,
            )
        };
        let index = pipe_id as usize;
        if !pipe::is_active(index) {
            let pcb = pcb_mut(slot);
            pcb.pipe_pending = false;
            pcb.pipe_id = 0;
            pcb.pipe_ptr = 0;
            pcb.pipe_len = 0;
            pcb.saved.rax = if is_write {
                process::E_BROKEN_PIPE
            } else {
                0
            };
            continue;
        }
        if !is_write {
            let writers = pipe::writers(index);
            if pipe::available(index) == 0 && writers != 0 {
                pcb_mut(slot).state = ProcessState::BlockedPipeRead;
                continue;
            }
            let want = (length as usize).min(vfs::MAX_IO_BYTES);
            let mut buffer = [0u8; vfs::MAX_IO_BYTES];
            let count = pipe::pop(index, &mut buffer[..want]);
            let result = if count == 0 {
                kprintln!(
                    "FORGEFRAME: m5a pipe eof pid={} pipe={} role=reader bytes=0 ret=0 path=wake",
                    pid,
                    pipe_id
                );
                0u64
            } else {
                match process::copy_to_user_in_root(root, pointer, &buffer[..count]) {
                    Ok(()) => count as u64,
                    Err(_) => process::E_BAD_POINTER,
                }
            };
            {
                let pcb = pcb_mut(slot);
                pcb.pipe_pending = false;
                pcb.pipe_id = 0;
                pcb.pipe_ptr = 0;
                pcb.pipe_len = 0;
                pcb.saved.rax = result;
            }
            if count != 0 {
                wake_pipe_waiters(pipe_id);
            }
            kprintln!(
                "FORGEFRAME: m5a pipe wake-complete pid={} pipe={} role=reader bytes={} ret={}",
                pid,
                pipe_id,
                count,
                result as i64
            );
            continue;
        }
        let readers = pipe::readers(index);
        if readers == 0 {
            let pcb = pcb_mut(slot);
            pcb.pipe_pending = false;
            pcb.pipe_id = 0;
            pcb.pipe_ptr = 0;
            pcb.pipe_len = 0;
            pcb.saved.rax = process::E_BROKEN_PIPE;
            kprintln!(
                "FORGEFRAME: m5a pipe wake-complete pid={} pipe={} role=writer bytes=0 ret=-13 reason=broken-pipe",
                pid,
                pipe_id
            );
            continue;
        }
        let free = pipe::free_space(index);
        if free == 0 {
            pcb_mut(slot).state = ProcessState::BlockedPipeWrite;
            continue;
        }
        let want = (length as usize).min(free).min(vfs::MAX_IO_BYTES);
        let mut buffer = [0u8; vfs::MAX_IO_BYTES];
        let result = match process::copy_from_user_in_root(root, &mut buffer[..want], pointer) {
            Ok(()) => {
                let written = pipe::push(index, &buffer[..want]);
                written as u64
            }
            Err(_) => process::E_BAD_POINTER,
        };
        {
            let pcb = pcb_mut(slot);
            pcb.pipe_pending = false;
            pcb.pipe_id = 0;
            pcb.pipe_ptr = 0;
            pcb.pipe_len = 0;
            pcb.saved.rax = result;
        }
        wake_pipe_waiters(pipe_id);
        kprintln!(
            "FORGEFRAME: m5a pipe wake-complete pid={} pipe={} role=writer bytes={} ret={}",
            pid,
            pipe_id,
            result,
            result as i64
        );
    }
}

/// Read from one descriptor into a validated user buffer. Pipe read ends block
/// in the scheduler; fd 0 defaults to the blocking raw console; file
/// descriptors go through the VFS (RAM and disk).
pub fn syscall_read_current(frame: &SyscallFrame) -> u64 {
    let slot = current_slot();
    if slot >= MAX_PROCESSES {
        fatal("read without a running process");
    }
    let fd = frame.rdi;
    match fd_kind_for(slot, fd) {
        Some(vfs::FdKind::PipeRead { pipe: pipe_id }) => {
            syscall_pipe_read_current(frame, slot, pipe_id)
        }
        Some(vfs::FdKind::PipeWrite { .. }) => {
            let pid = pcb_ref(slot).pid;
            kprintln!(
                "FORGEFRAME: m5a pipe read refused pid={} fd={} reason=wrong-direction ret=-3",
                pid,
                fd
            );
            E_NOT_PERMITTED
        }
        Some(vfs::FdKind::ConsoleIn) if fd == 0 => syscall_console_read_current(frame, slot),
        _ => syscall_vfs_current(frame, vfs::SYS_READ),
    }
}

/// Write from a validated user buffer. Pipe write ends block in the scheduler;
/// the console output slot writes to the serial/framebuffer console; files go
/// through the VFS.
pub fn syscall_write_current(frame: &SyscallFrame) -> u64 {
    let slot = current_slot();
    if slot >= MAX_PROCESSES {
        fatal("write without a running process");
    }
    let fd = frame.rdi;
    match fd_kind_for(slot, fd) {
        Some(vfs::FdKind::PipeWrite { pipe: pipe_id }) => {
            syscall_pipe_write_current(frame, slot, pipe_id)
        }
        Some(vfs::FdKind::PipeRead { .. }) => {
            let pid = pcb_ref(slot).pid;
            kprintln!(
                "FORGEFRAME: m5a pipe write refused pid={} fd={} reason=wrong-direction ret=-3",
                pid,
                fd
            );
            E_NOT_PERMITTED
        }
        Some(vfs::FdKind::ConsoleOut) => {
            process::syscall_console_write(fd, frame.rsi, frame.rdx)
        }
        _ => syscall_vfs_current(frame, vfs::SYS_WRITE),
    }
}

/// Close a descriptor. Pipe ends release their reference and wake the other
/// end; all other descriptors use the VFS close path.
pub fn syscall_close_current(frame: &SyscallFrame) -> u64 {
    let slot = current_slot();
    if slot >= MAX_PROCESSES {
        fatal("close without a running process");
    }
    let fd = frame.rdi;
    let pid = pcb_ref(slot).pid;
    match fd_kind_for(slot, fd) {
        Some(vfs::FdKind::PipeRead { pipe: pipe_id }) => {
            clear_fd_entry(slot, fd);
            let closed = pipe::close_reader(pipe_id as usize);
            wake_pipe_waiters(pipe_id);
            kprintln!(
                "FORGEFRAME: m5a pipe close pid={} pipe={} role=reader fd={} closed={} readers={} writers={} active={}",
                pid,
                pipe_id,
                fd,
                yes_no(closed),
                pipe::readers(pipe_id as usize),
                pipe::writers(pipe_id as usize),
                yes_no(pipe::is_active(pipe_id as usize))
            );
            0
        }
        Some(vfs::FdKind::PipeWrite { pipe: pipe_id }) => {
            clear_fd_entry(slot, fd);
            let closed = pipe::close_writer(pipe_id as usize);
            wake_pipe_waiters(pipe_id);
            kprintln!(
                "FORGEFRAME: m5a pipe close pid={} pipe={} role=writer fd={} closed={} readers={} writers={} active={}",
                pid,
                pipe_id,
                fd,
                yes_no(closed),
                pipe::readers(pipe_id as usize),
                pipe::writers(pipe_id as usize),
                yes_no(pipe::is_active(pipe_id as usize))
            );
            0
        }
        _ => syscall_vfs_current(frame, vfs::SYS_CLOSE),
    }
}

/// M5A syscall: pipe(fds_ptr) creates a bounded 4 KiB pipe and writes two
/// descriptors (read end, write end) as little-endian u64 values to fds_ptr.
/// Per-process pipe-end cap (-11), free fd slots (-6), then the system pipe
/// table (-11) are checked in that order.
pub fn syscall_pipe_current(frame: &SyscallFrame) -> u64 {
    let slot = current_slot();
    if slot >= MAX_PROCESSES {
        fatal("pipe without a running process");
    }
    let pid = pcb_ref(slot).pid;
    let root = pcb_ref(slot).root;
    let fds_pointer = frame.rdi;
    if let Err(reason) = process::validate_user_write(root, fds_pointer, 8) {
        kprintln!(
            "FORGEFRAME: m5a pipe create refused pid={} reason={} ptr=0x{:016x} ret=-2",
            pid,
            reason,
            fds_pointer
        );
        return process::E_BAD_POINTER;
    }
    let (free_a, free_b, held_ends) = {
        let pcb = pcb_ref(slot);
        let free = vfs::find_two_free_fds(&pcb.fds);
        let mut ends = 0usize;
        for entry in pcb.fds.iter() {
            if entry.is_pipe() {
                ends += 1;
            }
        }
        for entry in pcb.stdio.iter() {
            if entry.is_pipe() {
                ends += 1;
            }
        }
        (
            free.map(|pair| pair.0),
            free.map(|pair| pair.1),
            ends,
        )
    };
    if held_ends + 2 > pipe::MAX_PIPE_ENDS_PER_PROCESS {
        kprintln!(
            "FORGEFRAME: m5a pipe create refused pid={} reason=per-process-pipe-limit open={} max={} ret=-11",
            pid,
            held_ends,
            pipe::MAX_PIPE_ENDS_PER_PROCESS
        );
        return process::E_NO_SPACE;
    }
    let (Some(read_slot), Some(write_slot)) = (free_a, free_b) else {
        kprintln!(
            "FORGEFRAME: m5a pipe create refused pid={} reason=fd-table-full max-fds={} ret=-6",
            pid,
            vfs::MAX_FDS
        );
        return process::E_NO_FDS;
    };
    let Some(pipe_id) = pipe::create() else {
        kprintln!(
            "FORGEFRAME: m5a pipe create refused pid={} reason=system-pipe-limit max-pipes={} ret=-11",
            pid,
            pipe::MAX_PIPES
        );
        return process::E_NO_SPACE;
    };
    pipe::add_reader(pipe_id as usize);
    pipe::add_writer(pipe_id as usize);
    let read_fd = vfs::FD_BASE + read_slot as u64;
    let write_fd = vfs::FD_BASE + write_slot as u64;
    {
        let pcb = pcb_mut(slot);
        pcb.fds[read_slot] = vfs::FdEntry::pipe_read(pipe_id);
        pcb.fds[write_slot] = vfs::FdEntry::pipe_write(pipe_id);
    }
    let mut out = [0u8; 16];
    out[0..8].copy_from_slice(&read_fd.to_le_bytes());
    out[8..16].copy_from_slice(&write_fd.to_le_bytes());
    if let Err(reason) = process::copy_to_user_in_root(root, fds_pointer, &out) {
        {
            let pcb = pcb_mut(slot);
            pcb.fds[read_slot] = vfs::FdEntry::CLOSED;
            pcb.fds[write_slot] = vfs::FdEntry::CLOSED;
        }
        pipe::close_reader(pipe_id as usize);
        pipe::close_writer(pipe_id as usize);
        wake_pipe_waiters(pipe_id);
        kprintln!(
            "FORGEFRAME: m5a pipe create refused pid={} reason={} ptr=0x{:016x} ret=-2",
            pid,
            reason,
            fds_pointer
        );
        return process::E_BAD_POINTER;
    }
    kprintln!(
        "FORGEFRAME: m5a pipe create pid={} pipe={} read-fd={} write-fd={} active={} ends={}",
        pid,
        pipe_id,
        read_fd,
        write_fd,
        pipe::active_count(),
        pipe::total_ends()
    );
    0
}

/// M5A syscall: kill(pid). A parent may kill only its own direct children; the
/// victim becomes a zombie with status CRASH_STATUS_BASE | 13
/// (`killed-by-parent`). Any other target returns -3 without side effects.
pub fn syscall_kill_current(frame: &SyscallFrame) -> u64 {
    let slot = current_slot();
    if slot >= MAX_PROCESSES {
        fatal("kill without a running process");
    }
    let parent_pid = pcb_ref(slot).pid;
    let caller_shell = pcb_ref(slot).is_shell;
    let target_pid = frame.rdi;
    let Some(child_slot) = slot_for_pid(target_pid) else {
        kprintln!(
            "FORGEFRAME: m5a kill refused parent={} target={} reason=not-child ret=-3",
            parent_pid,
            target_pid
        );
        return E_NOT_PERMITTED;
    };
    let target = pcb_ref(child_slot);
    let target_system = target.is_compositor || target.is_shell || target.name == "supervisor";
    let allowed = target_pid != parent_pid
        && (target.parent_pid == parent_pid || (caller_shell && !target_system));
    if !allowed {
        kprintln!(
            "FORGEFRAME: m5a kill refused parent={} target={} reason={} ret=-3",
            parent_pid,
            target_pid,
            if caller_shell && target_system { "system-process" } else { "not-child" }
        );
        return E_NOT_PERMITTED;
    }
    if pcb_ref(child_slot).state == ProcessState::Zombie {
        kprintln!(
            "FORGEFRAME: m5a kill parent={} child={} result=already-zombie ret=0 status=0x{:x}",
            parent_pid,
            target_pid,
            pcb_ref(child_slot).exit_status
        );
        return 0;
    }
    let reason = if caller_shell { "killed-by-shell" } else { "killed-by-parent" };
    let status = process::kill_status(reason);
    mark_zombie(child_slot, status, true, reason);
    kprintln!(
        "FORGEFRAME: m5a kill parent={} child={} result=killed status=0x{:x} reason={} ret=0",
        parent_pid,
        target_pid,
        status,
        reason
    );
    0
}

fn process_state_code(state: ProcessState) -> u64 {
    match state {
        ProcessState::Empty => 0,
        ProcessState::Ready => 1,
        ProcessState::Running => 2,
        ProcessState::Blocked => 3,
        ProcessState::BlockedConsole => 4,
        ProcessState::BlockedFsLock => 5,
        ProcessState::BlockedChannel => 6,
        ProcessState::BlockedSleep => 7,
        ProcessState::BlockedInput => 8,
        ProcessState::BlockedDisk => 9,
        ProcessState::BlockedPipeRead => 10,
        ProcessState::BlockedPipeWrite => 11,
        ProcessState::Zombie => 12,
        ProcessState::BlockedWaitEvent => 13,
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct ProcessListEntry {
    pid: u64,
    parent: u64,
    state: u64,
    pages: u64,
    cpu_ticks: u64,
    name: [u8; 24],
}

/// M5C read-only process list. Layout: up to 8 entries of 64 bytes each:
/// pid, parent, state (1 ready, 2 running, 3-11 blocked variants,
/// 12 zombie; 4 console, 5 fs-lock, 6 channel, 7 sleep, 8 input, 9 disk,
/// 10 pipe-read, 11 pipe-write), memory pages, CPU ticks (run_ticks), then a
/// 24-byte NUL-padded name. Returns the number of entries filled or a negative
/// error.
pub fn syscall_process_list_current(frame: &SyscallFrame) -> u64 {
    let slot = current_slot();
    if slot >= MAX_PROCESSES {
        fatal("process_list without a running process");
    }
    let (pid, root) = {
        let pcb = pcb_ref(slot);
        (pcb.pid, pcb.root)
    };
    let pointer = frame.rdi;
    let requested = frame.rsi;
    if requested == 0 {
        return E_INVALID_ARGUMENT;
    }
    let max_entries = requested.min(MAX_PROCESSES as u64) as usize;
    let mut out = [ProcessListEntry {
        pid: 0,
        parent: 0,
        state: 0,
        pages: 0,
        cpu_ticks: 0,
        name: [0u8; 24],
    }; MAX_PROCESSES];
    let mut count = 0usize;
    for source in 0..MAX_PROCESSES {
        let pcb = pcb_ref(source);
        if pcb.state == ProcessState::Empty || count >= max_entries {
            continue;
        }
        let mut entry = ProcessListEntry {
            pid: pcb.pid,
            parent: pcb.parent_pid,
            state: process_state_code(pcb.state),
            pages: (pcb.resources.user_frame_count
                + pcb.resources.kernel_stack_frames.len()
                + pcb.resources.table_frame_count) as u64,
            cpu_ticks: pcb.run_ticks,
            name: [0u8; 24],
        };
        let bytes = pcb.name.as_bytes();
        let copy = bytes.len().min(23);
        entry.name[..copy].copy_from_slice(&bytes[..copy]);
        out[count] = entry;
        count += 1;
    }
    let total = count * core::mem::size_of::<ProcessListEntry>();
    if let Err(reason) = process::validate_user_write(root, pointer, total as u64) {
        kprintln!(
            "FORGEFRAME: m5c process-list refused pid={} reason={} ptr=0x{:016x} ret=-2",
            pid, reason, pointer
        );
        return E_BAD_POINTER;
    }
    let source = unsafe {
        core::slice::from_raw_parts(out.as_ptr() as *const u8, total)
    };
    if let Err(_) = process::copy_to_user_in_root(root, pointer, source) {
        return E_BAD_POINTER;
    }
    kprintln!(
        "FORGEFRAME: m5c process-list pid={} count={} max={} bytes={} ret={}",
        pid, count, max_entries, total, count
    );
    count as u64
}

fn stop_compositor_for_shutdown() -> bool {
    for slot in 0..MAX_PROCESSES {
        let stop = {
            let pcb = pcb_ref(slot);
            pcb.is_compositor
                && pcb.state != ProcessState::Empty
                && pcb.state != ProcessState::Zombie
        };
        if stop {
            let pid = pcb_ref(slot).pid;
            mark_zombie(slot, 0, false, "shutdown-stop");
            kprintln!(
                "FORGEFRAME: m5c shutdown compositor pid={} stopped=yes reason=clean-stop",
                pid
            );
            return true;
        }
    }
    false
}

/// M5C shutdown(mode): 1 = power off, 2 = restart. Allowed only for the shell
/// role; every other caller gets -3. Flushes/unmounts FAT32 cleanly, stops the
/// compositor, logs the path, then powers off or resets the machine.
pub fn syscall_shutdown_current(frame: &SyscallFrame) -> u64 {
    let slot = current_slot();
    if slot >= MAX_PROCESSES {
        fatal("shutdown without a running process");
    }
    let (pid, is_shell) = {
        let pcb = pcb_ref(slot);
        (pcb.pid, pcb.is_shell)
    };
    if !is_shell {
        kprintln!(
            "FORGEFRAME: m5c shutdown refused pid={} reason=not-shell ret=-3",
            pid
        );
        return E_NOT_PERMITTED;
    }
    let mode = frame.rdi;
    if mode != 1 && mode != 2 {
        kprintln!(
            "FORGEFRAME: m5c shutdown refused pid={} reason=bad-mode mode={} ret=-1",
            pid, mode
        );
        return E_INVALID_ARGUMENT;
    }
    let mode_name = if mode == 1 { "power-off" } else { "restart" };
    kprintln!(
        "FORGEFRAME: m5c shutdown start pid={} mode={} action=flush-fat32-clean",
        pid, mode_name
    );
    let fat = match crate::fat32::flush_runtime() {
        Ok(()) => "flushed",
        Err(reason) => {
            kprintln!("FORGEFRAME: m5c shutdown fat-flush result=skipped reason={}", reason);
            "skipped"
        }
    };
    let clean = match crate::fat32::unmount_clean() {
        Ok(()) => "yes",
        Err(reason) => {
            kprintln!("FORGEFRAME: m5c shutdown fat-unmount result=skipped reason={}", reason);
            "no"
        }
    };
    let compositor_stopped = stop_compositor_for_shutdown();
    kprintln!(
        "FORGEFRAME: m5c shutdown prepared pid={} mode={} fat-flush={} fat-clean={} compositor-stopped={} action={}",
        pid,
        mode_name,
        fat,
        clean,
        yes_no(compositor_stopped),
        mode_name
    );
    if mode == 1 {
        crate::acpi::power_off()
    } else {
        crate::acpi::restart()
    }
}

/// Close every open descriptor on process exit or fault, releasing pipe end
/// references and waking the opposite ends. No allocation, no frames.
fn close_open_fds(slot: usize, reason: &'static str) -> usize {
    let pcb = pcb_mut(slot);
    let mut open = 0usize;
    let mut pipe_ends = 0usize;
    for entry in pcb.fds.iter_mut() {
        if entry.is_open() {
            if release_pipe_entry(entry) {
                pipe_ends += 1;
            }
            *entry = vfs::FdEntry::CLOSED;
            open += 1;
        }
    }
    for entry in pcb.stdio.iter_mut() {
        if entry.is_bound() {
            if release_pipe_entry(entry) {
                pipe_ends += 1;
            }
            *entry = vfs::FdEntry::CLOSED;
            open += 1;
        }
    }
    let pid = pcb.pid;
    if open != 0 {
        kprintln!(
            "FORGEFRAME: m3a fds-closed pid={} open={} reason={}",
            pid,
            open,
            reason
        );
    }
    if pipe_ends != 0 {
        kprintln!(
            "FORGEFRAME: m5a pipe release pid={} pipe-ends={} reason={} active={} ends={}",
            pid,
            pipe_ends,
            reason,
            pipe::active_count(),
            pipe::total_ends()
        );
    }
    open
}

fn release_pipe_entry(entry: &vfs::FdEntry) -> bool {
    match entry.kind {
        vfs::FdKind::PipeRead { pipe: pipe_id } => {
            pipe::close_reader(pipe_id as usize);
            wake_pipe_waiters(pipe_id);
            true
        }
        vfs::FdKind::PipeWrite { pipe: pipe_id } => {
            pipe::close_writer(pipe_id as usize);
            wake_pipe_waiters(pipe_id);
            true
        }
        _ => false,
    }
}

fn copy_status_out(parent_root: u64, pointer: u64, status: u64) -> Result<(), &'static str> {
    process::copy_to_user_in_root(parent_root, pointer, &status.to_le_bytes())
}

fn record_and_reap(slot: usize, reason: &'static str) {
    if slot >= MAX_PROCESSES || pcb_ref(slot).state != ProcessState::Zombie {
        fatal("reap called for a non-zombie slot");
    }
    if current_slot() == slot {
        fatal("process attempted to reap its own running slot");
    }
    let outside_interrupt = !heap::in_interrupt_context();
    if !outside_interrupt {
        kprintln!(
            "FORGEFRAME: FATAL: m2c reap attempted inside interrupt context pid={}",
            pcb_ref(slot).pid
        );
        halt_forever();
    }
    // Defensive: exit/fault already closed every descriptor in mark_zombie.
    // Clear any leftover entry before the slot is released.
    let _ = close_open_fds(slot, "reap");
    let snapshot = *pcb_ref(slot);
    if !snapshot.killed {
        kprintln!(
            "FORGEFRAME: m2a process exit pid={} name={} status={}",
            snapshot.pid,
            snapshot.name,
            snapshot.exit_status
        );
    } else {
        kprintln!(
            "FORGEFRAME: m2a process killed pid={} name={} reason={}",
            snapshot.pid,
            snapshot.name,
            snapshot.kill_reason
        );
    }
    // M4V: unmap anonymous mappings and free their data frames on exit, fault
    // or kill, before the process's own page-table frames are freed.
    let anon_reason = if snapshot.killed {
        snapshot.kill_reason
    } else {
        "exit"
    };
    crate::anon::release_process(slot, snapshot.pid, snapshot.root, anon_reason);
    // M4A: unmap shared/framebuffer pages and release handles/channels before
    // the process's own page-table frames are freed.
    crate::ipc::release_process(slot, snapshot.pid, snapshot.root);
    #[cfg(any(not(feature = "qemu-test-exit"), feature = "framebuffer-console"))]
    if snapshot.is_compositor {
        crate::framebuffer::console_restore_after_compositor();
        let reason = if snapshot.killed {
            snapshot.kill_reason
        } else {
            "exit"
        };
        kprintln!(
            "FORGEFRAME: m4a compositor ended pid={} reason={} action=restore-kernel-console",
            snapshot.pid,
            reason
        );
    }
    let (freed, failed) = process::release_resources(&snapshot.resources);
    history_record(RunRecord {
        pid: snapshot.pid,
        status: snapshot.exit_status,
        killed: snapshot.killed,
        kill_reason: snapshot.kill_reason,
        slices: snapshot.slices,
        run_ticks: snapshot.run_ticks,
        preemptions: snapshot.preemptions,
        yields: snapshot.yields,
        wait_blocks: snapshot.wait_blocks,
        syscalls: snapshot.syscalls,
        reaped_reason: reason,
    });
    if !snapshot.killed {
        kprintln!(
            "FORGEFRAME: m2c stats pid={} name={} status=0x{:x} slices={} run-ticks={} preemptions={} yields={} wait-blocks={} syscalls={} reaped={}",
            snapshot.pid,
            snapshot.name,
            snapshot.exit_status,
            snapshot.slices,
            snapshot.run_ticks,
            snapshot.preemptions,
            snapshot.yields,
            snapshot.wait_blocks,
            snapshot.syscalls,
            reason
        );
    } else {
        kprintln!(
            "FORGEFRAME: m2c stats pid={} name={} status=0x{:x} killed=yes reason={} slices={} run-ticks={} preemptions={} yields={} wait-blocks={} syscalls={} reaped={}",
            snapshot.pid,
            snapshot.name,
            snapshot.exit_status,
            snapshot.kill_reason,
            snapshot.slices,
            snapshot.run_ticks,
            snapshot.preemptions,
            snapshot.yields,
            snapshot.wait_blocks,
            snapshot.syscalls,
            reason
        );
    }
    process::log_process_teardown(snapshot.pid, &snapshot.resources, freed, failed);
    kprintln!(
        "FORGEFRAME: m2c reap pid={} name={} reason={} status=0x{:x} freed-frames={} failed={} outside-interrupt={}",
        snapshot.pid,
        snapshot.name,
        reason,
        snapshot.exit_status,
        freed,
        failed,
        yes_no(outside_interrupt)
    );
    if failed != 0 {
        kprintln!(
            "FORGEFRAME: FATAL: m2c reap failed to free {} frame(s) pid={}",
            failed,
            snapshot.pid
        );
        halt_forever();
    }
    let pcb = pcb_mut(slot);
    *pcb = Pcb::EMPTY;
}

fn mark_zombie(slot: usize, status: u64, killed: bool, reason: &'static str) {
    let pid = pcb_ref(slot).pid;
    let parent_pid = pcb_ref(slot).parent_pid;
    // Auto-close every open file on normal exit and on a fault. This only
    // clears the descriptor table; it allocates nothing and frees no frames.
    let _ = close_open_fds(slot, if killed { "fault" } else { "exit" });
    {
        let pcb = pcb_mut(slot);
        pcb.state = ProcessState::Zombie;
        pcb.exit_status = status;
        pcb.killed = killed;
        pcb.kill_reason = reason;
        pcb.waiting_pid = 0;
        pcb.waiting_status_ptr = 0;
        pcb.pending_wait_child = 0;
        pcb.console_pending = false;
        pcb.console_ptr = 0;
        pcb.console_len = 0;
        pcb.channel_pending = false;
        pcb.channel_ptr = 0;
        pcb.sleep_deadline = 0;
        pcb.sleep_deadline_ns = 0;
        pcb.sleep_slices = 0;
        pcb.sleep_run_ticks = 0;
        pcb.sleep_wake_channel = false;
        pcb.input_pending = false;
        pcb.input_ptr = 0;
        pcb.input_deadline = 0;
        pcb.kernel_resume = false;
        pcb.disk_irq_gen = 0;
        pcb.disk_deadline = 0;
        pcb.disk_timed_out = false;
        pcb.pipe_pending = false;
        pcb.pipe_write = false;
        pcb.pipe_id = 0;
        pcb.pipe_ptr = 0;
        pcb.pipe_len = 0;
        if pcb.fs_pending {
            FS_LOCK_WAITERS.fetch_sub(1, Ordering::Relaxed);
        }
        pcb.fs_pending = false;
        pcb.fs_nr = 0;
        pcb.fs_args = [0; 4];
        pcb.fs_aux = 0;
    }
    // M4A: release channel queues and mark the compositor dead immediately.
    // This only updates bounded static state; no allocation or frame free.
    crate::ipc::on_process_zombie(slot, pid);
    // Children of an exiting process become orphans; the kernel reaps them.
    for child in 0..MAX_PROCESSES {
        if child == slot {
            continue;
        }
        let child_pcb = pcb_ref(child);
        if child_pcb.state != ProcessState::Empty && child_pcb.parent_pid == pid {
            pcb_mut(child).parent_pid = 0;
        }
    }
    // Wake a parent blocked in wait on this child.
    if parent_pid != 0 {
        if let Some(parent) = slot_for_pid(parent_pid) {
            let parent_pcb = pcb_mut(parent);
            if parent_pcb.state == ProcessState::Blocked && parent_pcb.waiting_pid == pid {
                parent_pcb.pending_wait_child = pid;
                parent_pcb.state = ProcessState::Ready;
            }
        }
    }
}

pub fn syscall_exit_current(status: u64) -> ! {
    let slot = current_slot();
    if slot >= MAX_PROCESSES {
        fatal("exit without a running process");
    }
    mark_zombie(slot, status, false, "");
    enter_scheduler()
}

pub fn kill_current_scheduled(reason: &'static str) -> ! {
    let slot = current_slot();
    if slot >= MAX_PROCESSES {
        fatal("kill without a running process");
    }
    mark_zombie(slot, process::kill_status(reason), true, reason);
    enter_scheduler()
}

pub fn syscall_getpid_current() -> u64 {
    let slot = current_slot();
    if slot >= MAX_PROCESSES {
        fatal("getpid without a running process");
    }
    pcb_ref(slot).pid
}

/// M4C non-blocking poll of a child. Returns 0 when the child was reaped into
/// `status_ptr`, 1 when the child is still live, -2 for a bad status pointer
/// and -3 when the target is not this process's child.
pub fn syscall_wait_nohang_current(frame: &SyscallFrame) -> u64 {
    let parent_slot = current_slot();
    if parent_slot >= MAX_PROCESSES {
        fatal("wait-nohang without a running process");
    }
    let parent_pid = pcb_ref(parent_slot).pid;
    let target_pid = frame.rdi;
    let status_ptr = frame.rsi;
    let Some(child_slot) = slot_for_pid(target_pid) else {
        return E_NOT_PERMITTED;
    };
    if target_pid == parent_pid || pcb_ref(child_slot).parent_pid != parent_pid {
        return E_NOT_PERMITTED;
    }
    let parent_root = pcb_ref(parent_slot).root;
    if let Err(_reason) = process::validate_user_write(parent_root, status_ptr, 8) {
        return E_BAD_POINTER;
    }
    if pcb_ref(child_slot).state != ProcessState::Zombie {
        return 1;
    }
    let status = pcb_ref(child_slot).exit_status;
    match copy_status_out(parent_root, status_ptr, status) {
        Ok(()) => {
            kprintln!(
                "FORGEFRAME: m4c wait-nohang complete parent={} child={} status=0x{:x} result=0x{:x} ptr=0x{:016x} copy=ok",
                parent_pid,
                target_pid,
                status,
                status,
                status_ptr
            );
            record_and_reap(child_slot, "wait-nohang");
            0
        }
        Err(_reason) => E_BAD_POINTER,
    }
}

pub fn syscall_wait_current(frame: &SyscallFrame) -> u64 {
    let parent_slot = current_slot();
    if parent_slot >= MAX_PROCESSES {
        fatal("wait without a running process");
    }
    let parent_pid = pcb_ref(parent_slot).pid;
    let target_pid = frame.rdi;
    let status_ptr = frame.rsi;
    let Some(child_slot) = slot_for_pid(target_pid) else {
        kprintln!(
            "FORGEFRAME: m2c wait refused parent={} target={} reason=not-child ret=-3 immediate=yes",
            parent_pid,
            target_pid
        );
        return E_NOT_PERMITTED;
    };
    if target_pid == parent_pid || pcb_ref(child_slot).parent_pid != parent_pid {
        kprintln!(
            "FORGEFRAME: m2c wait refused parent={} target={} reason=not-child ret=-3 immediate=yes",
            parent_pid,
            target_pid
        );
        return E_NOT_PERMITTED;
    }
    let parent_root = pcb_ref(parent_slot).root;
    if let Err(reason) = process::validate_user_write(parent_root, status_ptr, 8) {
        kprintln!(
            "FORGEFRAME: m2c wait refused parent={} target={} reason={} ret=-2 immediate=yes",
            parent_pid,
            target_pid,
            reason
        );
        return E_BAD_POINTER;
    }
    if pcb_ref(child_slot).state == ProcessState::Zombie {
        let status = pcb_ref(child_slot).exit_status;
        let result = match copy_status_out(parent_root, status_ptr, status) {
            Ok(()) => {
                kprintln!(
                    "FORGEFRAME: m2c wait complete parent={} child={} status=0x{:x} result=0x{:x} ptr=0x{:016x} path=immediate copy=ok",
                    parent_pid,
                    target_pid,
                    status,
                    status,
                    status_ptr
                );
                record_and_reap(child_slot, "wait");
                status
            }
            Err(reason) => {
                kprintln!(
                    "FORGEFRAME: m2c wait copy failed parent={} child={} reason={} ret=-2",
                    parent_pid,
                    target_pid,
                    reason
                );
                E_BAD_POINTER
            }
        };
        return result;
    }
    save_current_syscall_context(frame, 0);
    let parent = pcb_mut(parent_slot);
    parent.state = ProcessState::Blocked;
    parent.waiting_pid = target_pid;
    parent.waiting_status_ptr = status_ptr;
    parent.wait_blocks += 1;
    enter_scheduler()
}

fn complete_pending_wait(parent_slot: usize) {
    let child_pid = pcb_ref(parent_slot).pending_wait_child;
    let parent_pid = pcb_ref(parent_slot).pid;
    let Some(child_slot) = slot_for_pid(child_pid) else {
        // Defensive: child is gone; complete with an error rather than hang.
        let pcb = pcb_mut(parent_slot);
        pcb.pending_wait_child = 0;
        pcb.waiting_pid = 0;
        pcb.waiting_status_ptr = 0;
        pcb.saved.rax = E_NOT_PERMITTED;
        return;
    };
    if pcb_ref(child_slot).state != ProcessState::Zombie {
        return;
    }
    let status = pcb_ref(child_slot).exit_status;
    let status_ptr = pcb_ref(parent_slot).waiting_status_ptr;
    let parent_root = pcb_ref(parent_slot).root;
    match copy_status_out(parent_root, status_ptr, status) {
        Ok(()) => {
            kprintln!(
                "FORGEFRAME: m2c wait complete parent={} child={} status=0x{:x} result=0x{:x} ptr=0x{:016x} path=blocked copy=ok",
                parent_pid,
                child_pid,
                status,
                status,
                status_ptr
            );
            record_and_reap(child_slot, "wait");
            let pcb = pcb_mut(parent_slot);
            pcb.saved.rax = status;
            pcb.pending_wait_child = 0;
            pcb.waiting_pid = 0;
            pcb.waiting_status_ptr = 0;
        }
        Err(reason) => {
            kprintln!(
                "FORGEFRAME: FATAL: m2c wait copy failed parent={} child={} reason={}",
                parent_pid,
                child_pid,
                reason
            );
            halt_forever();
        }
    }
}

fn parent_alive(parent_pid: u64) -> bool {
    if parent_pid == 0 {
        return false;
    }
    match slot_for_pid(parent_pid) {
        Some(slot) => matches!(
            pcb_ref(slot).state,
            ProcessState::Ready
                | ProcessState::Running
                | ProcessState::Blocked
                | ProcessState::BlockedConsole
                | ProcessState::BlockedFsLock
                | ProcessState::BlockedChannel
                | ProcessState::BlockedSleep
                | ProcessState::BlockedInput
                | ProcessState::BlockedDisk
                | ProcessState::BlockedPipeRead
                | ProcessState::BlockedPipeWrite
                | ProcessState::BlockedWaitEvent
        ),
        None => false,
    }
}

fn reap_deferred() {
    // First finish any wait whose child has become a zombie and woke its parent.
    for slot in 0..MAX_PROCESSES {
        let pcb = pcb_ref(slot);
        if pcb.state == ProcessState::Ready && pcb.pending_wait_child != 0 {
            complete_pending_wait(slot);
        }
    }
    // Reap orphaned zombies now that the CPU is off every process stack and on
    // the kernel root, outside interrupt context.
    for slot in 0..MAX_PROCESSES {
        let pcb = pcb_ref(slot);
        if pcb.state == ProcessState::Zombie && !parent_alive(pcb.parent_pid) {
            record_and_reap(slot, "orphan");
        }
    }
    // A parent may have exited after its last scan; one more wait pass handles
    // a parent that was woken while reaping an unrelated orphan.
    for slot in 0..MAX_PROCESSES {
        let pcb = pcb_ref(slot);
        if pcb.state == ProcessState::Ready && pcb.pending_wait_child != 0 {
            complete_pending_wait(slot);
        }
    }
}

fn pick_ready() -> Option<usize> {
    let last = unsafe { *core::ptr::addr_of!(LAST_SLOT) };
    let start = if last == NO_SLOT { 0 } else { (last + 1) % MAX_PROCESSES };
    for offset in 0..MAX_PROCESSES {
        let slot = (start + offset) % MAX_PROCESSES;
        if pcb_ref(slot).state == ProcessState::Ready {
            return Some(slot);
        }
    }
    None
}

fn launch_slot(slot: usize) {
    // M4F: arm the next 100 Hz tick (one-shot) before entering user mode. If
    // one-shot is unavailable the periodic tick is already running.
    crate::timer::arm_running_tick();
    let pcb = pcb_mut(slot);
    pcb.state = ProcessState::Running;
    pcb.slice_used = 0;
    pcb.slices += 1;
    #[cfg(feature = "qemu-test-exit")]
    {
        pcb.livelock_switches += 1;
    }
    let resume_kernel = pcb.kernel_resume;
    pcb.kernel_resume = false;
    let kernel_stack_top = pcb.kernel_stack_top;
    let root = pcb.root;
    let frame_pointer = core::ptr::addr_of!(pcb.saved);
    let cont_pointer = core::ptr::addr_of!(pcb.kernel_cont);
    let syscall_state_pointer = core::ptr::addr_of!(pcb.syscall_state) as u64;
    let fpu_pointer = core::ptr::addr_of!(pcb.fpu);
    // Keep the per-process kernel stack top current for the SYSCALL stub even
    // if this process last switched away inside a blocking syscall.
    pcb.syscall_state.kernel_rsp = kernel_stack_top;

    set_current_slot(slot);
    unsafe {
        *core::ptr::addr_of_mut!(LAST_SLOT) = slot;
    }
    TOTAL_SWITCHES.fetch_add(1, Ordering::Relaxed);

    // CR3, the kernel stack and TSS.rsp0 switch together with IF clear: the
    // assembly switches CR3 and RSP before any memory access on the new stack,
    // and TSS.rsp0 was set to this process's guarded stack top just above.
    gdt::set_rsp0(kernel_stack_top);
    if gdt::rsp0() != kernel_stack_top {
        fatal("TSS rsp0 did not match the selected kernel stack");
    }
    if resume_kernel {
        // Resuming inside the SYSCALL path after its entry `swapgs`.
        process::set_kernel_gs_state(syscall_state_pointer);
    } else {
        process::set_user_gs_state(syscall_state_pointer);
    }
    // SAFETY: this process's own FXSAVE area, IF=0, CPL0, kernel does not use
    // SSE between this restore and the iretq into ring 3.
    unsafe { (*fpu_pointer).restore() };
    if resume_kernel {
        // SAFETY: the continuation was saved on this process's kernel stack,
        // its CR3 root is selected, and IF=0. The assembly restores the
        // scheduler frame so enter_scheduler returns to this loop.
        unsafe { forgeframe_resume_kernel_continuation(cont_pointer, root) };
    } else {
        // SAFETY: the saved frame is in the shared kernel half, the selected root
        // maps the shared kernel code/data and its own kernel stack, and IF=0.
        unsafe {
            forgeframe_run_scheduled_context(frame_pointer, root, kernel_stack_top)
        };
    }
    // On return, forgeframe_enter_scheduler restored the kernel root and the
    // scheduler stack. CURRENT_SLOT is NO_SLOT until the next launch.
}

fn idle_halt_once() {
    if has_blocked_disk() {
        DISK_WAIT_HALTS.fetch_add(1, Ordering::Relaxed);
    }
    IDLE_HALTS.fetch_add(1, Ordering::Relaxed);
    // SAFETY: all IDT gates and timer sources are ready; the scheduler loop
    // has no half-updated state while halted. `sti; hlt; cli` enables the
    // pending-IRQ window only for that pair after the IF=0 ready check.
    unsafe {
        cpu::wait_for_interrupt();
    }
}

/// Earliest timer deadline among sleeping processes. Interrupt-blocked
/// processes (console, channel, input, fs-lock, child wait) have no timeout
/// by default; the compositor's bounded input_read timeout is reported by
/// `next_input_deadline`.
fn next_sleep_deadline() -> Option<u64> {
    let mut earliest: Option<u64> = None;
    for slot in 0..MAX_PROCESSES {
        let pcb = pcb_ref(slot);
        if pcb.state == ProcessState::BlockedSleep && pcb.sleep_deadline != 0 {
            earliest = Some(match earliest {
                Some(current) => current.min(pcb.sleep_deadline),
                None => pcb.sleep_deadline,
            });
        }
    }
    earliest
}

/// Earliest bounded timeout among processes blocked on disk I/O.
fn next_disk_deadline() -> Option<u64> {
    let mut earliest: Option<u64> = None;
    for slot in 0..MAX_PROCESSES {
        let pcb = pcb_ref(slot);
        if pcb.state == ProcessState::BlockedDisk && pcb.disk_deadline != 0 {
            earliest = Some(match earliest {
                Some(current) => current.min(pcb.disk_deadline),
                None => pcb.disk_deadline,
            });
        }
    }
    earliest
}

/// Earliest bounded input_read timeout among the compositor's input waits.
fn next_input_deadline() -> Option<u64> {
    let mut earliest: Option<u64> = None;
    for slot in 0..MAX_PROCESSES {
        let pcb = pcb_ref(slot);
        if pcb.state == ProcessState::BlockedInput && pcb.input_deadline != 0 {
            earliest = Some(match earliest {
                Some(current) => current.min(pcb.input_deadline),
                None => pcb.input_deadline,
            });
        }
    }
    earliest
}

/// Earliest absolute nanosecond deadline among sleeps and wait_event waits.
/// Returns `None` when no blocked process uses a nanosecond deadline.
fn next_ns_deadline() -> Option<u64> {
    let mut earliest: Option<u64> = None;
    for slot in 0..MAX_PROCESSES {
        let pcb = pcb_ref(slot);
        let candidate = if pcb.state == ProcessState::BlockedSleep && pcb.sleep_deadline_ns != 0 {
            Some(pcb.sleep_deadline_ns)
        } else if pcb.state == ProcessState::BlockedWaitEvent && pcb.wait_deadline_ns != 0 {
            Some(pcb.wait_deadline_ns)
        } else {
            None
        };
        if let Some(value) = candidate {
            earliest = Some(match earliest {
                Some(current) => current.min(value),
                None => value,
            });
        }
    }
    earliest
}

/// Earliest bounded wait_event timeout among waiting processes.
fn next_wait_event_deadline() -> Option<u64> {
    let mut earliest: Option<u64> = None;
    for slot in 0..MAX_PROCESSES {
        let pcb = pcb_ref(slot);
        if pcb.state == ProcessState::BlockedWaitEvent && pcb.wait_deadline != 0 {
            earliest = Some(match earliest {
                Some(current) => current.min(pcb.wait_deadline),
                None => pcb.wait_deadline,
            });
        }
    }
    earliest
}

fn combine_deadline(first: Option<u64>, second: Option<u64>) -> Option<u64> {
    match (first, second) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

/// Idle one scheduler pass: when one-shot mode is available, program the APIC
/// timer for the earliest deadline only (a sleep, a wait timeout, the clock
/// minute update or the scheduler's stop deadline). With no deadline the timer
/// runs at its far-future maximum count and any interrupt converts elapsed
/// counts into ticks before the loop resumes.
fn idle_wait(loop_deadline: Option<u64>) {
    let deadline = combine_deadline(
        combine_deadline(
            combine_deadline(loop_deadline, next_sleep_deadline()),
            combine_deadline(
                combine_deadline(next_disk_deadline(), next_input_deadline()),
                next_wait_event_deadline(),
            ),
        ),
        combine_deadline(crate::net::next_deadline(), crate::usb::next_deadline()),
    );
    let deadline_ns = next_ns_deadline();
    if crate::timer::arm_idle_until_ns(deadline, deadline_ns) == crate::timer::IdleArm::Expired {
        // The earliest deadline is already due: re-run completions instead of
        // halting with an expired deadline.
        return;
    }
    // Interrupts are off from the caller's ready check through here, so this
    // final check and the `sti; hlt` inside idle_halt_once are atomic.
    if pick_ready().is_some() {
        return;
    }
    idle_halt_once();
}

/// Count of scheduler idle halts (while only blocked processes remain).
pub fn idle_halt_count() -> u64 {
    IDLE_HALTS.load(Ordering::Relaxed)
}

/// Count of read(0) calls that blocked because no console input was ready.
pub fn console_block_count() -> u64 {
    CONSOLE_BLOCKS.load(Ordering::Relaxed)
}

/// Count of blocking sleep calls.
#[allow(dead_code)]
pub fn sleep_block_count() -> u64 {
    SLEEP_BLOCKS.load(Ordering::Relaxed)
}

/// Count of sleeps that wrongly used time slices or run ticks while blocked.
#[allow(dead_code)]
pub fn sleep_violation_count() -> u64 {
    SLEEP_VIOLATIONS.load(Ordering::Relaxed)
}

fn scheduler_loop(
    stop_live_at_most: Option<u64>,
    stop_on_fs_lock: bool,
    stop_pid: Option<u64>,
    stop_after_ticks: Option<u64>,
    stop_all_blocked: bool,
) {
    if !INITIALIZED.load(Ordering::SeqCst) {
        fatal("scheduler used before init");
    }
    cpu::disable_interrupts();
    let deadline = stop_after_ticks.map(|ticks| crate::timer::ticks().saturating_add(ticks));
    loop {
        #[cfg(feature = "qemu-test-exit")]
        check_livelock();
        crate::net::poll();
        crate::usb::service();
        reap_deferred();
        complete_console_reads();
        complete_fs_waits();
        complete_channel_waits();
        complete_pipe_waits();
        complete_wait_events();
        complete_sleeps();
        complete_input_reads();
        complete_input_timeouts();
        #[cfg(any(
            not(feature = "qemu-test-exit"),
            feature = "m3c-gate-test",
            feature = "m3d-gate-test",
            feature = "m3e-gate-test",
            feature = "m4c-gate-test",
            feature = "m4e-gate-test",
            feature = "m4f-gate-test",
            feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test"
        ))]
        complete_disk_waits();
        if let Some(pid) = stop_pid {
            if slot_for_pid(pid).is_none() {
                return;
            }
        }
        if let Some(deadline) = deadline {
            if crate::timer::ticks() >= deadline {
                return;
            }
        }
        if stop_on_fs_lock {
            let mut blocked = false;
            for slot in 0..MAX_PROCESSES {
                if pcb_ref(slot).state == ProcessState::BlockedFsLock {
                    blocked = true;
                    break;
                }
            }
            if blocked {
                return;
            }
        }
        if let Some(limit) = stop_live_at_most {
            if live_count() <= limit {
                return;
            }
        }
        // A pending compositor input deadline (M4L2 idle grace or a bounded
        // input_read wait) is a timer wakeup like a sleep deadline: let it
        // expire and run the woken compositor before reporting all blocked.
        // An in-flight disk wait can likewise complete from the completion
        // IRQ and ready its process; finish it first so a following idle probe
        // cannot be interrupted by a newly runnable process.
        if stop_all_blocked
            && pick_ready().is_none()
            && live_count() > 0
            && next_input_deadline().is_none()
            && !has_blocked_disk()
        {
            return;
        }
        if let Some(slot) = pick_ready() {
            launch_slot(slot);
            continue;
        }
        if live_count() == 0 {
            // Reap any last orphan left by the final process.
            reap_deferred();
            if live_count() == 0 && zombie_count() == 0 {
                if deadline.is_none() {
                    // The system is idle: the next round-robin search starts at
                    // slot 0 rather than an old cursor from a recycled slot.
                    unsafe {
                        *core::ptr::addr_of_mut!(LAST_SLOT) = NO_SLOT;
                    }
                    return;
                }
                // A timed run (screenshot window) keeps halting until its
                // deadline even after every process has exited.
                idle_wait(deadline);
                continue;
            }
            continue;
        }
        // Only blocked processes remain. Program the next deadline only, then
        // halt; a system with nothing ready never spins.
        idle_wait(deadline);
    }
}

/// Run ready processes round robin until there are no live processes left.
/// All reaping and wait completion happen here, outside interrupt context.
pub fn run_until_no_live() {
    scheduler_loop(None, false, None, None, false);
}

/// M4A gate/desktop helper: run until the given pid has been reaped.
#[allow(dead_code)]
pub fn run_until_pid_gone(pid: u64) {
    scheduler_loop(None, false, Some(pid), None, false);
}

/// M4A gate/desktop helper: run the scheduler for at least `ticks` timer ticks.
#[allow(dead_code)]
pub fn run_for_ticks(ticks: u64) {
    scheduler_loop(None, false, None, Some(ticks), false);
}

/// M4A gate helper: run until every live process is blocked.
#[cfg(any(
    feature = "m4a-gate-test",
    feature = "m4a-crash-test",
    feature = "m4b-gate-test",
    feature = "m4d-gate-test",
    feature = "m4c-gate-test",
    feature = "m4e-gate-test",
    feature = "m4f-gate-test",
    feature = "m4-enablers-test",
    feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "m6-usb-gate-test"
))]
pub fn run_until_all_blocked() {
    scheduler_loop(None, false, None, None, true);
}

/// M4A gate helper: mark every live process for termination. The caller runs
/// the scheduler afterwards so reaping happens outside interrupt context.
#[cfg(any(
    feature = "m4a-gate-test",
    feature = "m4a-crash-test",
    feature = "m4b-gate-test",
    feature = "m4d-gate-test",
    feature = "m4c-gate-test",
    feature = "m4e-gate-test",
    feature = "m4f-gate-test",
    feature = "m4-enablers-test",
    feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "m6-usb-gate-test"
))]
pub fn gate_terminate_all() {
    for slot in 0..MAX_PROCESSES {
        let state = pcb_ref(slot).state;
        if state != ProcessState::Empty && state != ProcessState::Zombie {
            let pid = pcb_ref(slot).pid;
            mark_zombie(
                slot,
                process::kill_status("gate-terminate"),
                true,
                "gate-terminate",
            );
            kprintln!(
                "FORGEFRAME: m4a gate terminate pid={} reason=gate-terminate",
                pid
            );
        }
    }
}

/// M6 gate helper: one scheduler service pass without running a process.
#[cfg(feature = "m6-usb-gate-test")]
pub fn service_pass() {
    crate::net::poll();
    crate::usb::service();
}

/// M4F gate helper: nearest pending sleep/clock deadline (absolute tick).
#[cfg(feature = "m4f-gate-test")]
pub fn gate_next_sleep_deadline() -> Option<u64> {
    next_sleep_deadline()
}

/// M4F/M4V gate helper: terminate one process so a later phase can start
/// another app without opening a second overlapping window.
#[cfg(any(feature = "m4f-gate-test", feature = "m4-enablers-test"))]
pub fn gate_terminate_pid(pid: u64) {
    if let Some(slot) = slot_for_pid(pid) {
        mark_zombie(
            slot,
            process::kill_status("m4f-gate"),
            true,
            "m4f-gate",
        );
    }
}

/// Gate helper: run the scheduler until at most `limit` live processes remain,
/// leaving zombies in place so the gate can inspect them before more spawns.
#[cfg(feature = "m2c-gate-test")]
pub fn run_until_live_at_most(limit: u64) {
    scheduler_loop(Some(limit), false, None, None, false);
}

/// Gate helper: hold the filesystem lock from kernel context to prove that a
/// mutating syscall blocks in the scheduler and completes after release.
#[cfg(feature = "m3d-gate-test")]
pub fn fs_lock_test_hold() -> bool {
    fs_lock_try_acquire()
}

#[cfg(feature = "m3d-gate-test")]
pub fn fs_lock_test_release() {
    fs_lock_release();
}

#[cfg(feature = "m3d-gate-test")]
pub fn fs_lock_test_held() -> bool {
    fs_lock_held()
}

#[cfg(feature = "m3d-gate-test")]
pub fn fs_lock_test_waiting() -> u64 {
    FS_LOCK_WAITERS.load(Ordering::Relaxed)
}

#[cfg(feature = "m3d-gate-test")]
pub fn fs_lock_block_count() -> u64 {
    FS_LOCK_BLOCKS.load(Ordering::Relaxed)
}

/// Gate helper: run until one process is blocked on the filesystem lock, or
/// until no live processes remain.
#[cfg(feature = "m3d-gate-test")]
pub fn run_until_fs_lock_blocked() -> Option<u64> {
    scheduler_loop(None, true, None, None, false);
    for slot in 0..MAX_PROCESSES {
        let pcb = pcb_ref(slot);
        if pcb.state == ProcessState::BlockedFsLock {
            return Some(pcb.pid);
        }
    }
    None
}

/// Scheduler-owned idle task for a normal boot with no live processes: halt
/// with interrupts enabled until the next deadline or interrupt, so the CPU
/// does not spin and tickless mode leaves the timer far in the future.
#[allow(dead_code)]
pub fn idle_forever() -> ! {
    loop {
        crate::net::poll();
        crate::usb::service();
        idle_wait(None);
    }
}

/// Idle task probe used by the M2C gate after every live process is gone: halt
/// with interrupts enabled until at least `min_ticks` timer ticks arrive.
#[cfg(any(
    feature = "m2c-gate-test",
    feature = "m4a-gate-test",
    feature = "m4a-crash-test",
    feature = "m4b-gate-test",
    feature = "m4d-gate-test",
    feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "m6-usb-gate-test"
))]
pub fn idle_task_until_ticks(min_ticks: u64) -> (u64, u64, u64) {
    cpu::disable_interrupts();
    let before = timer::ticks();
    let target = before.saturating_add(min_ticks);
    let mut halts = 0u64;
    while timer::ticks() < target {
        // Treat the probe target as a deadline so one shot covers the gap.
        let deadline = combine_deadline(
            combine_deadline(Some(target), next_sleep_deadline()),
            combine_deadline(
                combine_deadline(next_input_deadline(), next_wait_event_deadline()),
                combine_deadline(crate::net::next_deadline(), crate::usb::next_deadline()),
            ),
        );
        if crate::timer::arm_idle_until_ns(deadline, next_ns_deadline()) == crate::timer::IdleArm::Expired {
            continue;
        }
        idle_halt_once();
        halts += 1;
    }
    (before, timer::ticks(), halts)
}

/// M4F stress gate: completed sleep deadline wakes and worst lateness in ticks.
#[cfg(feature = "m4f-stress-test")]
pub fn stress_sleep_stats() -> (u64, u64) {
    (
        STRESS_SLEEP_WAKES.load(Ordering::Relaxed),
        STRESS_SLEEP_MAX_LATE.load(Ordering::Relaxed),
    )
}

#[cfg(feature = "m2c-gate-test")]
pub fn total_switches() -> u64 {
    TOTAL_SWITCHES.load(Ordering::Relaxed)
}

