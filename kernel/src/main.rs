//! Forgeframe OS kernel, Milestones 0 through 1G.
//!
//! The bootloader (Limine, UEFI x86_64) loads this ELF, sets up a stack and a
//! higher-half direct map, then jumps to `_start`. This kernel:
//!
//!   1. clears `CR0.EM`/`CR0.TS` and sets `CR4.OSFXSR`/`CR4.OSXMMEXCPT` so
//!      user SSE and FXSAVE/FXRSTOR work (the kernel target itself emits no
//!      SSE instructions),
//!   2. initialises COM1 and reports every boot fact on serial,
//!   3. confirms the Limine base revision it asked for was honoured,
//!   4. installs a kernel-owned GDT, TSS, and IDT (Milestone 1A), with a
//!      dedicated IST stack for the double fault and one for NMI,
//!   5. reports the bootloader memory map (entry count and usable total),
//!   6. builds and publishes the Milestone 1B 4 KiB physical frame allocator
//!      and proves its exclusions,
//!   7. builds kernel page tables from those frames, enables NX and `CR0.WP`,
//!      verifies the mappings, and switches `CR3` (Milestone 1C),
//!   8. starts the tick source (Milestone 1D PIC fallback or Milestone 1E local
//!      APIC timer), installs its gates, and only then enables interrupts,
//!  9. moves RSP to the guarded 64 KiB kernel stack and never returns to the
//!      Limine boot stack (Milestone 1F),
//! 10. verifies the guarded M1G heap window and publishes the kernel heap for
//!      the Rust `alloc` crate,
//! 11. draws the Forgeframe logo boot screen if a supported framebuffer exists,
//! 12. prints `BOOT COMPLETE` and sleeps in `hlt` until the next timer tick.
//!
//! Ring-3 processes and the M2C round-robin scheduler live in `process.rs` and
//! `sched.rs`; the timer hook only preempts a running user process. Ring-0
//! faults report to COM1 and stop the CPU; ring-3 faults are contained.

#![no_std]
#![no_main]
#![deny(unsafe_op_in_unsafe_fn)]

extern crate alloc;

use core::sync::atomic::{AtomicU64, Ordering};

mod acpi;
mod arch;
mod console;
mod display;
mod i8042;
mod input;
mod ioapic;
mod keyboard;
mod ps2mouse;
// virtio-net and the M5B-2 network stack are built into every kernel, and the
// driver depends on PCI enumeration, so `pci` is always compiled (including
// qemu-test-exit builds without a gate feature).
#[cfg_attr(not(feature = "m3c-gate-test"), allow(dead_code))]
mod pci;
#[cfg(feature = "m3c-gate-test")]
mod m3c_tests;
#[cfg(feature = "m3d-gate-test")]
mod m3d_tests;
#[cfg(feature = "m3e-gate-test")]
mod m3e_tests;
#[cfg(feature = "m4a-gate-test")]
mod m4a_tests;
#[cfg(feature = "m4a-crash-test")]
mod m4a_crash_tests;
#[cfg(feature = "m4b-gate-test")]
mod m4b_tests;
#[cfg(feature = "m4d-gate-test")]
mod m4d_tests;
#[cfg(feature = "m4c-gate-test")]
mod m4c_tests;
#[cfg(feature = "m4e-gate-test")]
mod m4e_tests;
#[cfg(feature = "m4f-gate-test")]
mod m4f_tests;
#[cfg(feature = "m4f-stress-test")]
mod m4f_stress_tests;
#[cfg(feature = "m4-enablers-test")]
mod m4_enablers_tests;
#[cfg(feature = "m5a-gate-test")]
mod m5a_tests;
#[cfg(feature = "m5b-gate-test")]
mod m5b_tests;
#[cfg(any(feature = "m5b2-gate-test", feature = "e1000-gate-test"))]
mod m5b2_tests;
#[cfg(feature = "m5c-gate-test")]
mod m5c_tests;
#[cfg(feature = "m5p-gate-test")]
mod m5p_tests;
#[cfg(feature = "m6-usb-gate-test")]
mod m6_tests;
mod usb;
mod net;
mod supervisor;
#[cfg(feature = "m3b-gate-test")]
mod m3b_tests;
// `fat32` is compiled into every kernel and uses the block layer, which now
// owns the virtio-blk/NVMe dispatch. Compile all three everywhere and allow
// unused gate-only helpers in configurations that do not exercise a disk.
#[cfg_attr(not(feature = "m3c-gate-test"), allow(dead_code))]
mod virtio_blk;
#[cfg_attr(not(feature = "m3c-gate-test"), allow(dead_code))]
mod block;
#[cfg_attr(not(feature = "nvme-gate-test"), allow(dead_code))]
mod nvme;
#[cfg_attr(not(feature = "ahci-gate-test"), allow(dead_code))]
mod ahci;
#[cfg_attr(not(feature = "e1000-gate-test"), allow(dead_code))]
mod e1000;
#[cfg(feature = "nvme-gate-test")]
mod nvme_tests;
#[cfg(feature = "ahci-gate-test")]
mod ahci_tests;
#[cfg(any(feature = "nvme-gate-test", feature = "ahci-gate-test"))]
mod gpt_fixtures;
// The driver is compiled into every kernel configuration (the PCI log and the
// network gates use it); gate-only helpers are unused in some configurations.
#[allow(dead_code)]
mod virtio_net;
#[allow(dead_code)]
mod netdev;
#[cfg(any(
    feature = "m1a-pf-test",
    feature = "m1a-gp-test",
    feature = "m1a-df-test",
    feature = "m1a-rsp-test"
))]
mod exception_tests;
#[cfg(feature = "m1b-frame-test")]
mod frame_tests;
#[cfg(any(
    feature = "m1c-rodata-test",
    feature = "m1c-exec-test",
    feature = "m1c-guard-test",
    feature = "m1c-hhdm-test"
))]
mod m1c_tests;
#[cfg(any(
    feature = "m1d-timer-test",
    feature = "m1d-masked-test",
    feature = "m1d-x2apic-test"
))]
mod m1d_tests;
#[cfg(any(feature = "m1e-timer-test", feature = "m1e-masked-test"))]
mod m1e_tests;
#[cfg(any(
    feature = "m1f-stack-overflow-test",
    feature = "m1f-stack-load-test"
))]
mod m1f_tests;
#[cfg(any(
    feature = "m1g-heap-test",
    feature = "m1g-irq-alloc-test",
    feature = "m1g-uaf-test",
    feature = "m1g-oom-panic-test"
))]
mod m1g_tests;
mod elf;
mod fat32;
mod framebuffer;
mod pipe;
mod heap;
mod ipc;
mod limine;
#[cfg(any(
    feature = "m2a-gate-test",
    feature = "m2a-neg-user-bit",
    feature = "m2a-neg-kernel-user-bit"
))]
mod m2a_tests;
#[cfg(feature = "m2b-gate-test")]
mod m2b_tests;
#[cfg(feature = "m2c-gate-test")]
mod m2c_tests;
#[cfg(feature = "m3a-gate-test")]
mod m3a_tests;
mod memory;
mod panic_handler;
mod anon;
mod pat;
mod process;
mod fpu;
mod ramfs;
mod rtc;
mod sched;
mod serial;
mod timer;
mod vfs;

/// The M1G global allocator for `alloc` (`Box`, `Vec`, `String`).
#[global_allocator]
static GLOBAL_ALLOCATOR: heap::HeapAllocator = heap::HeapAllocator;

use arch::x86_64::{gdt, halt_forever, idt, paging, stack};
#[cfg(feature = "legacy-pic-timer")]
use arch::x86_64::pic;

// One test per image: an M1A test ends in a fault and an M1B test ends in its
// own exit, so two could never both run. Fail the build instead of producing an
// image that silently skips one.
const _: () = {
    let m1a = cfg!(feature = "m1a-pf-test") as u8
        + cfg!(feature = "m1a-gp-test") as u8
        + cfg!(feature = "m1a-df-test") as u8
        + cfg!(feature = "m1a-rsp-test") as u8;
    let m1b = cfg!(feature = "m1b-frame-test") as u8;
    let m1c = cfg!(feature = "m1c-rodata-test") as u8
        + cfg!(feature = "m1c-exec-test") as u8
        + cfg!(feature = "m1c-guard-test") as u8
        + cfg!(feature = "m1c-hhdm-test") as u8;
    let m1d = cfg!(feature = "m1d-timer-test") as u8
        + cfg!(feature = "m1d-masked-test") as u8
        + cfg!(feature = "m1d-x2apic-test") as u8;
    let m1e = cfg!(feature = "m1e-timer-test") as u8
        + cfg!(feature = "m1e-masked-test") as u8;
    let m1f = cfg!(feature = "m1f-stack-overflow-test") as u8
        + cfg!(feature = "m1f-stack-load-test") as u8;
    let m1g = cfg!(feature = "m1g-heap-test") as u8
        + cfg!(feature = "m1g-irq-alloc-test") as u8
        + cfg!(feature = "m1g-uaf-test") as u8
        + cfg!(feature = "m1g-oom-panic-test") as u8;
    let m2a = cfg!(feature = "m2a-gate-test") as u8
        + cfg!(feature = "m2a-neg-user-bit") as u8
        + cfg!(feature = "m2a-neg-kernel-user-bit") as u8;
    let m2b = cfg!(feature = "m2b-gate-test") as u8;
    let m2c = cfg!(feature = "m2c-gate-test") as u8;
    let m3a = cfg!(feature = "m3a-gate-test") as u8;
    let m3b = cfg!(feature = "m3b-gate-test") as u8;
    let m3c = cfg!(feature = "m3c-gate-test") as u8;
    let m3d = cfg!(feature = "m3d-gate-test") as u8;
    let m3e = cfg!(feature = "m3e-gate-test") as u8;
    let m4a_gate = cfg!(feature = "m4a-gate-test") as u8;
    let m4a_crash = cfg!(feature = "m4a-crash-test") as u8;
    let m4b_gate = cfg!(feature = "m4b-gate-test") as u8;
    let m4d_gate = cfg!(feature = "m4d-gate-test") as u8;
    let m4c_gate = cfg!(feature = "m4c-gate-test") as u8;
    let m4e_gate = cfg!(feature = "m4e-gate-test") as u8;
    let m4f_gate = cfg!(feature = "m4f-gate-test") as u8;
    let m4f_stress = cfg!(feature = "m4f-stress-test") as u8;
    let m4_enablers = cfg!(feature = "m4-enablers-test") as u8;
    let m5a_gate = cfg!(feature = "m5a-gate-test") as u8;
    let m5b_gate = cfg!(feature = "m5b-gate-test") as u8;
    let m5b2_gate = cfg!(feature = "m5b2-gate-test") as u8;
    let e1000_gate = cfg!(feature = "e1000-gate-test") as u8;
    let m5c_gate = cfg!(feature = "m5c-gate-test") as u8;
    let m5p_gate = cfg!(feature = "m5p-gate-test") as u8;
    let m6_usb_gate = cfg!(feature = "m6-usb-gate-test") as u8;
    let nvme_gate = cfg!(feature = "nvme-gate-test") as u8;
    let ahci_gate = cfg!(feature = "ahci-gate-test") as u8;
    // The M1E images test the APIC timer; the legacy feature selects the PIC.
    let legacy_conflict = cfg!(feature = "legacy-pic-timer") as u8
        * (m1e + m3b + m3c + m3d + m3e + m4a_gate + m4a_crash + m4b_gate + m4d_gate + m4c_gate + m4e_gate + m4f_gate + m4f_stress + m4_enablers + m5a_gate + m5b_gate + m5b2_gate + m5c_gate + m5p_gate + m6_usb_gate + nvme_gate + ahci_gate + e1000_gate);
    assert!(
        m1a + m1b + m1c + m1d + m1e + m1f + m1g + m2a + m2b + m2c + m3a + m3b + m3c + m3d + m3e
            + m4a_gate + m4a_crash + m4b_gate + m4d_gate + m4c_gate + m4e_gate + m4f_gate + m4f_stress + m4_enablers + m5a_gate + m5b_gate + m5b2_gate + m5c_gate + m5p_gate + m6_usb_gate + nvme_gate + ahci_gate + e1000_gate
            <= 1
            && legacy_conflict == 0,
        "build one test image at a time, and never combine an APIC timer image with the legacy PIC timer"
    );
};

/// True for a normal boot, the smoke test image and the dedicated M3B gate.
/// Earlier M0-M3A test images keep their exact pre-M3B boot path so their old
/// gates stay comparable; M3B hardware setup runs only where it is needed.
const M3B_BOOT: bool = cfg!(feature = "m3b-gate-test")
    || cfg!(feature = "m3c-gate-test")
    || cfg!(feature = "m3d-gate-test")
    || cfg!(feature = "m3e-gate-test")
    || cfg!(feature = "m4a-gate-test")
    || cfg!(feature = "m4a-crash-test")
    || cfg!(feature = "m4b-gate-test")
    || cfg!(feature = "m4d-gate-test")
    || cfg!(feature = "m4c-gate-test")
    || cfg!(feature = "m4e-gate-test")
    || cfg!(feature = "m4f-gate-test")
    || cfg!(feature = "m4f-stress-test")
    || cfg!(feature = "m4-enablers-test")
    || cfg!(feature = "m5a-gate-test")
    || cfg!(feature = "m5b-gate-test")
    || cfg!(feature = "m5b2-gate-test")
    || cfg!(feature = "m5c-gate-test")
    || cfg!(feature = "m5p-gate-test")
    || cfg!(feature = "m6-usb-gate-test")
    || cfg!(feature = "nvme-gate-test")
    || cfg!(feature = "ahci-gate-test")
    || cfg!(feature = "e1000-gate-test")
    || !cfg!(any(
        feature = "m1a-pf-test",
        feature = "m1a-gp-test",
        feature = "m1a-df-test",
        feature = "m1a-rsp-test",
        feature = "m1b-frame-test",
        feature = "m1c-rodata-test",
        feature = "m1c-exec-test",
        feature = "m1c-guard-test",
        feature = "m1c-hhdm-test",
        feature = "m1d-timer-test",
        feature = "m1d-masked-test",
        feature = "m1d-x2apic-test",
        feature = "m1e-timer-test",
        feature = "m1e-masked-test",
        feature = "m1f-stack-overflow-test",
        feature = "m1f-stack-load-test",
        feature = "m1g-heap-test",
        feature = "m1g-irq-alloc-test",
        feature = "m1g-uaf-test",
        feature = "m1g-oom-panic-test",
        feature = "m2a-gate-test",
        feature = "m2a-neg-user-bit",
        feature = "m2a-neg-kernel-user-bit",
        feature = "m2b-gate-test",
        feature = "m2c-gate-test",
        feature = "m3a-gate-test"
    ));

/// Usable bytes reported before the M1F stack switch. The continuation reads
/// this instead of printing the memory map a second time.
static USABLE_BYTES: AtomicU64 = AtomicU64::new(0);

// Entry trampoline. This is the only hand-written assembly in the boot path and
// it stays deliberately small:
//
//   * `cld` makes the string direction flag explicit (the protocol clears it).
//   * CR0.EM (bit 2) and CR0.TS (bit 3) are cleared and CR0.MP (bit 1) is set
//     so SSE instructions cannot fault, then CR4.OSFXSR (bit 9) and
//     CR4.OSXMMEXCPT (bit 10) are set and `fninit` resets the x87/SSE state.
//     Base revision 5 guarantees every other CR0/CR4 bit is clear on entry, so
//     these bits are not already set by the bootloader.
//   * The stack pointer is aligned to 16 bytes, which gives `kernel_main` the
//     8-mod-16 entry alignment the System V x86_64 ABI expects.
//   * `kernel_main` is `-> !`, so control never comes back here. The trailing
//     halt loop is a safety net.
core::arch::global_asm!(
    r#"
    .section .text._start, "ax"
    .global _start
_start:
    cld
    mov rax, cr0
    btr rax, 2
    btr rax, 3
    bts rax, 1
    mov cr0, rax
    mov rax, cr4
    or  rax, 0x600
    mov cr4, rax
    fninit
    and rsp, -16
    xor ebp, ebp
    call kernel_main
1:
    cli
    hlt
    jmp 1b
    "#
);

/// Draw one boot stage on the on-screen log and write the matching serial
/// marker. Does nothing unless `forgeframe.bootlog=screen` is on the command
/// line.
fn boot_stage(stage: &str) {
    if framebuffer::bootlog_active() {
        framebuffer::bootlog_stage(stage);
        kprintln!("FORGEFRAME: bootlog stage={}", stage);
    }
    #[cfg(feature = "bootlog-gate-test")]
    if stage == "display" {
        kprintln!("FORGEFRAME: bootlog gate halt stage=display action=halt");
        halt_forever();
    }
}

#[no_mangle]
pub extern "C" fn kernel_main() -> ! {
    let serial_ok = serial::init();

    kprintln!();
    kprintln!("FORGEFRAME: BOOT BEGIN");
    kprintln!("FORGEFRAME: kernel entry at limine handoff");
    if serial_ok {
        kprintln!("FORGEFRAME: serial COM1 initialised (loopback self-test ok)");
    } else {
        kprintln!("FORGEFRAME: serial COM1 initialised (loopback self-test FAILED)");
    }

    // Copy the executable command line while the bootloader response is still
    // mapped, before the M1C CR3 switch. The M4A desktop profile and the
    // on-screen boot log (`forgeframe.bootlog=screen`) are selected from it.
    limine::capture_cmdline();
    framebuffer::bootlog_begin();
    boot_stage("limine-handoff");

    let (honoured, reported_revision) = limine::base_revision();
    if honoured {
        kprintln!(
            "FORGEFRAME: limine base revision {} requested, honoured",
            limine::BASE_REVISION
        );
        boot_stage("base-revision-ok");
    } else {
        // The protocol requires the executable to refuse this case.
        kprintln!(
            "FORGEFRAME: FATAL: limine base revision {} not honoured (bootloader reports {})",
            limine::BASE_REVISION,
            reported_revision
        );
        halt_forever();
    }
    #[cfg(any(
        not(feature = "qemu-test-exit"),
        feature = "m4a-gate-test",
        feature = "m4a-crash-test",
        feature = "m4b-gate-test",
        feature = "m4d-gate-test",
        feature = "m4c-gate-test",
        feature = "m4e-gate-test",
        feature = "m4f-gate-test",
        feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test",
        feature = "m5b-gate-test", feature = "m5b2-gate-test", feature = "e1000-gate-test",
        feature = "m4f-stress-test",
        feature = "m4-enablers-test",
        feature = "m6-usb-gate-test"
    ))]
    kprintln!(
        "FORGEFRAME: boot profile={} cmdline-bytes={}",
        if limine::desktop_profile_requested() {
            "desktop"
        } else {
            "default"
        },
        limine::cmdline_len()
    );

    // Install exception handling before any bootloader pointer is dereferenced.
    // After this point a bad pointer produces a report instead of a silent
    // triple fault and a VM reset.
    //
    // SAFETY: `kernel_main` runs once, on the boot stack, at CPL0, with
    // interrupts disabled, and this is the only call site of both functions.
    unsafe {
        if !gdt::install() {
            kprintln!("FORGEFRAME: FATAL: kernel GDT/TSS/IST failed its read-back or write probe");
            halt_forever();
        }
        if !idt::init() {
            kprintln!("FORGEFRAME: FATAL: kernel IDT failed its read-back");
            halt_forever();
        }
    }

    let hhdm = limine::hhdm_offset();
    match hhdm {
        Some(offset) => kprintln!("FORGEFRAME: hhdm offset=0x{:016x}", offset),
        None => kprintln!("FORGEFRAME: hhdm unavailable from bootloader"),
    }

    if !gdt::verify_boot_mapping(hhdm) {
        kprintln!("FORGEFRAME: FATAL: the page-table walk contradicts the IST write probe");
        halt_forever();
    }

    // The readiness marker comes after the read-backs, not after the intent to
    // install. If this line appears, the CPU is using the tables built above.
    kprintln!(
        "FORGEFRAME: EXCEPTION READY (vectors 0..31, double fault on ist{}, interrupts disabled)",
        gdt::DOUBLE_FAULT_IST_INDEX
    );
    boot_stage("exception-tables-ready");

    let usable_bytes = match memory::report() {
        Some(bytes) => bytes,
        None => {
            kprintln!("FORGEFRAME: FATAL: bootloader provided no memory map");
            halt_forever();
        }
    };
    // Read by the continuation after the M1F stack switch. The boot screen
    // needs the same number, and the report must not run twice.
    USABLE_BYTES.store(usable_bytes, Ordering::Relaxed);
    boot_stage("memory-map");

    // SAFETY: single-threaded boot, at CPL0, interrupts disabled, after the
    // GDT/IDT are installed and before any allocation or framebuffer access.
    // This is the only call site.
    if !unsafe { memory::frames::init(hhdm) } {
        kprintln!("FORGEFRAME: FATAL: physical frame allocator did not initialise");
        halt_forever();
    }
    boot_stage("frames");

    // M1C: build kernel-owned page tables, verify every mapping, then switch
    // CR3. The framebuffer is drawn after the switch, so its mapping is proved
    // first. A failure leaves the old CR3 in place and halts.
    let Some(hhdm_offset) = hhdm else {
        kprintln!("FORGEFRAME: FATAL: kernel page tables need the direct map offset");
        halt_forever();
    };
    if !paging::install_kernel_tables(hhdm_offset) {
        kprintln!("FORGEFRAME: FATAL: kernel page tables did not install");
        halt_forever();
    }
    boot_stage("page-tables");

    // M1F: the guarded kernel stack is mapped and verified. Leave the Limine
    // boot stack for good: the trampoline sets RSP to the new top and calls the
    // continuation, which never returns to this frame.
    //
    // SAFETY: `install_kernel_tables` built and verified the stack mapping
    // through the new root, switched CR3, and re-verified it through the active
    // root. Interrupts are still disabled.
    unsafe { stack::switch() }
}

/// Continuation after the M1F stack switch.
///
/// `old_rsp` is the boot-stack RSP the trampoline left and `entry_rsp` is the
/// RSP the `call` left at this entry. Both are reported, neither is used. This
/// function owns the rest of the boot and never returns to `kernel_main`, so no
/// code resumes on the boot stack.
#[no_mangle]
pub extern "C" fn kernel_main_after_stack_switch(old_rsp: u64, entry_rsp: u64) -> ! {
    if !stack::report_switch(old_rsp, entry_rsp) {
        halt_forever();
    }
    boot_stage("stack");
    // M1G: prove the heap guard and window absent through the active page
    // tables, then publish the heap. Interrupts are still disabled.
    if !heap::init() {
        halt_forever();
    }
    boot_stage("heap");
    let usable_mib = USABLE_BYTES.load(Ordering::Relaxed) / (1024 * 1024);

    // M3B: parse ACPI MADT as untrusted input, install the IOAPIC vectors,
    // initialise the console input devices and route IRQ1/IRQ4 through the
    // IOAPIC before interrupts are enabled by the timer init below.
    if M3B_BOOT {
        if let Err(reason) = m3b_init() {
            kprintln!("FORGEFRAME: FATAL: m3b init failed reason={}", reason);
            halt_forever();
        }
    }
    boot_stage("acpi");

    // M3C: enumerate PCI (MCFG ECAM when a valid table is present, otherwise
    // legacy 0xCF8/0xCFC), log every device, probe the modern virtio-blk
    // driver and verify its BAR mappings. Runs before interrupts are enabled.
    #[cfg(any(not(feature = "qemu-test-exit"), feature = "m3c-gate-test", feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test", feature = "m5b-gate-test", feature = "m5b2-gate-test", feature = "e1000-gate-test", feature = "m6-usb-gate-test"))]
    if let Err(reason) = m3c_init() {
        kprintln!("FORGEFRAME: FATAL: m3c init failed reason={}", reason);
        halt_forever();
    }
    boot_stage("pci");

    // M3D: initialise the bound virtio-blk device and mount the FAT32 scratch
    // disk at /disk. A missing or malformed disk is logged and leaves /disk
    // unmounted; boot continues.
    #[cfg(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test"))]
    m3d_boot();
    boot_stage("disk");

    // M5B: initialise the bound virtio-net device and log the static network
    // configuration. A missing device is logged and boot continues.
    #[cfg(any(not(feature = "qemu-test-exit"), feature = "m5b-gate-test", feature = "m5b2-gate-test", feature = "e1000-gate-test"))]
    m5b_boot();
    boot_stage("net");

    // M6: bring up the xHCI USB controller (when present) and enumerate root
    // ports. Runs before interrupts are enabled; control transfers poll the
    // event ring. Absent controllers and devices are logged and boot continues.
    #[cfg(any(not(feature = "qemu-test-exit"), feature = "m6-usb-gate-test"))]
    usb_boot();
    boot_stage("usb");

    // M1D/M1E: the first hardware interrupts. The default build uses the local
    // APIC timer; `legacy-pic-timer` keeps the 8259 path as the fallback. The
    // M1D negative control builds every PIC line masked instead, so its gate
    // can prove it fails by timeout.
    #[cfg(feature = "legacy-pic-timer")]
    let primary_mask = if cfg!(feature = "m1d-masked-test") {
        pic::ALL_MASKED
    } else {
        pic::PRIMARY_IRQ0_ONLY
    };
    // SAFETY: single core, page tables active, interrupts still disabled by
    // `cli` from the bootloader. This is the only call site.
    #[cfg(feature = "legacy-pic-timer")]
    let timer_ok = unsafe { timer::init_pic(primary_mask) };
    #[cfg(not(feature = "legacy-pic-timer"))]
    let timer_ok = unsafe { timer::init_apic() };
    if !timer_ok {
        kprintln!("FORGEFRAME: FATAL: the timer did not start");
        halt_forever();
    }
    boot_stage("timer");
    // M5A: read the CMOS RTC once the tick source is anchored. Untrusted or
    // invalid values fall back to the fixed start time with a log line.
    rtc::init();
    boot_stage("rtc");

    // M4V visual enabler: program PAT entry 4 as write-combining when the CPU
    // reports PAT. Other PAT entries stay as the firmware left them.
    if M3B_BOOT {
        pat::init();
    }

    match limine::framebuffer() {
        Some(fb) => {
            display::init(fb.width, fb.height);
            if M3B_BOOT {
                match limine::resolution_option() {
                    limine::ResolutionOption::Valid { width, height } => kprintln!(
                        "FORGEFRAME: m4v resolution requested={}x{} actual={}x{} match={} source=cmdline rule=limine-resolution-directive",
                        width,
                        height,
                        fb.width,
                        fb.height,
                        if width == fb.width && height == fb.height { "yes" } else { "no" }
                    ),
                    limine::ResolutionOption::Absent => kprintln!(
                        "FORGEFRAME: m4v resolution requested=none actual={}x{} match=yes source=boot-profile rule=limine-resolution-directive",
                        fb.width,
                        fb.height
                    ),
                    limine::ResolutionOption::Invalid => kprintln!(
                        "FORGEFRAME: m4v resolution requested=invalid actual={}x{} action=use-actual-mode source=cmdline rule=limine-resolution-directive",
                        fb.width,
                        fb.height
                    ),
                }
            }
            kprintln!(
                "FORGEFRAME: framebuffer {}x{} pitch={} bpp={} memory_model={} r:{}@{} g:{}@{} b:{}@{}",
                fb.width,
                fb.height,
                fb.pitch,
                fb.bpp,
                fb.memory_model,
                fb.red_mask_size,
                fb.red_mask_shift,
                fb.green_mask_size,
                fb.green_mask_shift,
                fb.blue_mask_size,
                fb.blue_mask_shift
            );
            match limine::framebuffer_rotation(fb) {
                Some(rotation) => kprintln!("FORGEFRAME: framebuffer rotation={}", rotation),
                None => kprintln!(
                    "FORGEFRAME: framebuffer rotation=not-reported (response revision below 2)"
                ),
            }
            if M3B_BOOT {
                pat::benchmark_full_frame(fb);
            }
            if framebuffer::bootlog_active() {
                kprintln!(
                    "FORGEFRAME: boot screen skipped reason=bootlog-screen action=keep-boot-log"
                );
            } else {
                match framebuffer::draw_boot_screen(fb, usable_mib) {
                    framebuffer::BootScreenOutcome::Logo {
                        divisor,
                        mark_width,
                        mark_height,
                        wordmark_width,
                        wordmark_height,
                        status_scale,
                    } => kprintln!(
                        "FORGEFRAME: boot screen rendered logo=yes downscale={} mark={}x{} wordmark={}x{} status-scale={} background=0x0c0f14 alpha=blended frame={}x{}",
                        divisor,
                        mark_width,
                        mark_height,
                        wordmark_width,
                        wordmark_height,
                        status_scale,
                        fb.width,
                        fb.height
                    ),
                    framebuffer::BootScreenOutcome::TextFallback { reason } => kprintln!(
                        "FORGEFRAME: boot screen fallback logo=no reason={} action=text-status memory-mib={} frame={}x{}",
                        reason,
                        usable_mib,
                        fb.width,
                        fb.height
                    ),
                    framebuffer::BootScreenOutcome::Unsupported => kprintln!(
                        "FORGEFRAME: boot screen skipped reason=unsupported-framebuffer action=serial-only"
                    ),
                }
            }
        }
        None => {
            display::init(0, 0);
            kprintln!(
                "FORGEFRAME: boot screen fallback logo=no reason=no-framebuffer action=serial-status memory-mib={}",
                usable_mib
            );
        }
    }
    boot_stage("display");

    // M2A: enable SMEP/SMAP and the syscall MSRs before the first process. The
    // embedded hello program runs once on every boot, exits with status 0, and
    // returns to the kernel so boot continues to BOOT COMPLETE. The gate image
    // then runs the isolation proof, bad-pointer, non-canonical and timer cases
    // in the same boot before the resource report.
    if !process::init() {
        halt_forever();
    }
    if !ramfs::init() {
        halt_forever();
    }
    vfs::init();
    if M3B_BOOT {
        if !sched::init() {
            halt_forever();
        }
    }
    #[cfg(feature = "m2c-gate-test")]
    {
        if !sched::init() {
            halt_forever();
        }
        m2c_tests::record_baseline();
    }
    #[cfg(feature = "m3a-gate-test")]
    {
        if !sched::init() {
            halt_forever();
        }
        m3a_tests::record_baseline();
    }
    #[cfg(feature = "m2a-gate-test")]
    m2a_tests::record_baseline();
    #[cfg(feature = "m2b-gate-test")]
    m2b_tests::record_baseline();
    boot_stage("scheduler");
    process::run_hello();
    boot_stage("hello");
    #[cfg(feature = "m2a-gate-test")]
    m2a_tests::run_gate();
    #[cfg(feature = "m2b-gate-test")]
    m2b_tests::run_gate();
    #[cfg(feature = "m2c-gate-test")]
    m2c_tests::run_gate();
    #[cfg(feature = "m3a-gate-test")]
    m3a_tests::run_gate();

    #[cfg(feature = "serial-drop-test")]
    {
        let before = serial::dropped_count();
        serial::force_drops_for_test(3);
        let after = serial::dropped_count();
        kprintln!(
            "FORGEFRAME: serial drop probe forced=3 dropped-before={} dropped-after={} delta={} source=bounded-wait-test-hook",
            before,
            after,
            after - before
        );
    }
    // Resource baseline for scripts/test.sh: the M1B allocator state, the
    // M1G heap state and the serial dropped-byte counter at the end of boot.
    if let Some(stats) = memory::frames::stats() {
        let heap_stats = heap::stats();
        kprintln!(
            "FORGEFRAME: resources at-boot-complete frames-allocated={} frames-free={} frames-total={} consistent={} heap-mapped-bytes={} heap-in-use-bytes={} serial-dropped={} source=m1b-allocator+m1g-heap",
            stats.allocated,
            stats.free,
            stats.total,
            if stats.consistent { "yes" } else { "no" },
            heap_stats.mapped_bytes,
            heap_stats.in_use_bytes,
            serial::dropped_count()
        );
    }
    kprintln!("FORGEFRAME: BOOT COMPLETE");
    boot_stage("boot-complete");
    run_exception_test();
    finish()
}

/// Leave the boot path. Exactly one of these is compiled in.
#[cfg(feature = "qemu-test-exit")]
fn finish() -> ! {
    kprintln!("FORGEFRAME: test exit via port 0x{:x}", 0xF4);
    // SAFETY: `isa-debug-exit` exists only in the QEMU test command line, and
    // this code is compiled only with the `qemu-test-exit` feature.
    unsafe { arch::x86_64::qemu_test_exit(0x10) }
}

#[cfg(not(feature = "qemu-test-exit"))]
fn finish() -> ! {
    kprintln!(
        "FORGEFRAME: m3b shell supervisor starting; max-restarts={}",
        supervisor::MAX_SHELL_RESTARTS
    );
    boot_stage("supervisor");
    let _ = supervisor::supervise();
    kprintln!("FORGEFRAME: idle (shell supervisor stopped; scheduler idle task: hlt with interrupts enabled until the next deadline or interrupt)");
    crate::sched::idle_forever()
}

/// M3B boot-time hardware setup. Returns a stable reason on failure; the caller
/// prints FATAL and halts. All of this runs at CPL0 with interrupts disabled,
/// after the heap and the active page tables exist and before the timer's STI.
/// M3C boot-time PCI enumeration and virtio-blk probe. A missing virtio-blk
/// device is logged as absent, not a boot failure.
#[cfg(any(not(feature = "qemu-test-exit"), feature = "m3c-gate-test", feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test", feature = "m5b-gate-test", feature = "m5b2-gate-test", feature = "e1000-gate-test", feature = "m6-usb-gate-test"))]
fn m3c_init() -> Result<(), &'static str> {
    let hhdm = limine::hhdm_offset().ok_or("hhdm-missing")?;
    pci::enumerate(hhdm);
    Ok(())
}

/// M6 boot: initialise USB input from the xHCI controller when present.
#[cfg(any(not(feature = "qemu-test-exit"), feature = "m6-usb-gate-test"))]
fn usb_boot() {
    let Some(hhdm) = limine::hhdm_offset() else {
        kprintln!("FORGEFRAME: m6 usb controller absent reason=no-hhdm driver=none action=continue");
        return;
    };
    usb::init(hhdm);
}

/// M5B boot: bring up virtio-net when present. Absent devices and probe or
/// init failures are logged; boot always continues.
#[cfg(any(not(feature = "qemu-test-exit"), feature = "m5b-gate-test", feature = "m5b2-gate-test", feature = "e1000-gate-test"))]
fn m5b_boot() {
    let Some(hhdm) = limine::hhdm_offset() else {
        kprintln!("FORGEFRAME: m5b virtio-net init refused reason=no-hhdm action=continue");
        return;
    };
    if !netdev::is_present() {
        kprintln!("FORGEFRAME: m5b virtio-net absent reason=no-device action=continue");
        kprintln!(
            "FORGEFRAME: m5b net absent backend={} reason=no-device action=continue",
            netdev::backend_name()
        );
        return;
    }
    if !netdev::is_bound() {
        kprintln!(
            "FORGEFRAME: m5b virtio-net probe-failed reason={} action=continue",
            netdev::probe_reason()
        );
        kprintln!(
            "FORGEFRAME: m5b net probe-failed backend={} reason={} action=continue",
            netdev::backend_name(),
            netdev::probe_reason()
        );
        return;
    }
    match netdev::init(hhdm) {
        Ok(()) => {
            let mac = netdev::mac();
            kprintln!(
                "FORGEFRAME: m5b net config mode=dhcp ip=0.0.0.0 netmask=0.0.0.0 gateway=0.0.0.0 dhcp=pending mac={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} completion={} irq-vector={} ready=yes",
                mac[0],
                mac[1],
                mac[2],
                mac[3],
                mac[4],
                mac[5],
                netdev::completion_name(),
                idt::NET_VECTOR
            );
            kprintln!(
                "FORGEFRAME: m5b net driver backend={} mac-source={} rx-queue={} tx-queue={}",
                netdev::backend_name(),
                netdev::mac_source(),
                netdev::rx_queue_size(),
                netdev::tx_queue_size()
            );
            crate::net::seed_rng();
            crate::net::dhcp::start();
        }
        Err(reason) => kprintln!(
            "FORGEFRAME: m5b virtio-net init failed reason={} action=continue",
            reason
        ),
    }
}

/// M3D boot: bring up the bound block device (virtio-blk preferred, NVMe
/// fallback) and mount FAT32.
#[cfg(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test"))]
fn m3d_boot() {
    let Some(hhdm) = limine::hhdm_offset() else {
        kprintln!(
            "FORGEFRAME: m3d fat mount refused reason=no-hhdm clusters=0 capacity-sectors=0 action=unmounted"
        );
        return;
    };
    if !block::is_bound() {
        kprintln!(
            "FORGEFRAME: m3d fat mount refused reason=no-device clusters=0 capacity-sectors=0 action=unmounted"
        );
        return;
    }
    if !block::is_initialized() {
        if let Err(reason) = block::init(hhdm) {
            kprintln!(
                "FORGEFRAME: m3d fat mount refused reason=block-init-{} clusters=0 capacity-sectors=0 action=unmounted",
                reason
            );
            return;
        }
    }
    let _ = fat32::mount_runtime();
}

fn m3b_init() -> Result<(), &'static str> {
    let hhdm = limine::hhdm_offset().ok_or("hhdm-missing")?;
    let madt = acpi::discover(hhdm)?;
    // Desktop boots (including the M4B gate) need the mouse IRQ12 route and
    // vector 67. The M3B gate and non-desktop boots keep the exact two routes.
    let include_mouse = limine::desktop_profile_requested()
        || cfg!(feature = "m4b-gate-test")
        || cfg!(feature = "m4d-gate-test")
        || cfg!(feature = "m4c-gate-test")
        || cfg!(feature = "m4e-gate-test")
        || cfg!(feature = "m4f-gate-test")
        || cfg!(feature = "m4f-stress-test")
        || cfg!(feature = "m4-enablers-test")
        || cfg!(feature = "m6-usb-gate-test");
    // Probe the i8042 with bounded timeouts. Machines without it (or with a
    // silent controller) continue USB-only instead of waiting forever.
    let i8042_status = crate::i8042::probe();
    let i8042_present = i8042_status == "ok";
    kprintln!(
        "FORGEFRAME: m3b i8042 probe present={} reason={} action={}",
        if i8042_present { "yes" } else { "no" },
        i8042_status,
        if i8042_present { "ps2-and-usb" } else { "continue-usb-only" }
    );
    let ps2_mouse = include_mouse && i8042_present;
    // SAFETY: IDT is installed and interrupts are disabled; this is boot.
    if !unsafe { idt::install_ioapic_gates(ps2_mouse) } {
        return Err("idt-gates");
    }
    // SAFETY: IDT is installed and interrupts are disabled; this is boot.
    if !unsafe { idt::install_disk_gate() } {
        return Err("idt-disk-gate");
    }
    #[cfg(any(not(feature = "qemu-test-exit"), feature = "m5b-gate-test", feature = "m5b2-gate-test", feature = "e1000-gate-test"))]
    {
        // SAFETY: IDT is installed and interrupts are disabled; this is boot.
        if !unsafe { idt::install_net_gate() } {
            return Err("idt-net-gate");
        }
    }
    #[cfg(any(not(feature = "qemu-test-exit"), feature = "m6-usb-gate-test"))]
    {
        // SAFETY: IDT is installed and interrupts are disabled; this is boot.
        if !unsafe { idt::install_usb_gate() } {
            return Err("idt-usb-gate");
        }
    }
    let _ = console::init_devices(i8042_present);
    crate::input::init(include_mouse);
    let boot_apic_id = arch::x86_64::cpu::initial_apic_id();
    kprintln!(
        "FORGEFRAME: m3b routing boot-apic-id={} keyboard-irq=1 keyboard-vector={} com1-irq=4 com1-vector={}",
        boot_apic_id,
        idt::IOAPIC_KEYBOARD_VECTOR,
        idt::IOAPIC_COM1_VECTOR
    );
    if ps2_mouse {
        if !crate::ps2mouse::init() {
            kprintln!("FORGEFRAME: m4b mouse init failed: continuing with keyboard input only");
        }
    }
    if !ioapic::init_and_program(&madt, hhdm, boot_apic_id, ps2_mouse) {
        if i8042_present {
            return Err("ioapic-programming");
        }
        kprintln!("FORGEFRAME: m3b ioapic route-unavailable reason=no-i8042 action=continue-usb-only");
    }
    Ok(())
}

// The exception tests run only after a complete normal boot, so the same image
// proves the M0 path still works. A normal image compiles the empty version.

#[cfg(feature = "m1a-pf-test")]
fn run_exception_test() {
    exception_tests::page_fault()
}

#[cfg(feature = "m1a-gp-test")]
fn run_exception_test() {
    exception_tests::general_protection()
}

#[cfg(feature = "m1a-df-test")]
fn run_exception_test() {
    exception_tests::double_fault()
}

#[cfg(feature = "m1a-rsp-test")]
fn run_exception_test() {
    exception_tests::saved_rsp()
}

#[cfg(feature = "m1b-frame-test")]
fn run_exception_test() {
    frame_tests::run()
}

#[cfg(feature = "m1c-rodata-test")]
fn run_exception_test() {
    m1c_tests::rodata_write()
}

#[cfg(feature = "m1c-exec-test")]
fn run_exception_test() {
    m1c_tests::data_execute()
}

#[cfg(feature = "m1c-guard-test")]
fn run_exception_test() {
    m1c_tests::ist_guard()
}

#[cfg(feature = "m1c-hhdm-test")]
fn run_exception_test() {
    m1c_tests::hhdm_alias()
}

#[cfg(feature = "m1d-timer-test")]
fn run_exception_test() {
    m1d_tests::timer_advance()
}

#[cfg(feature = "m1d-masked-test")]
fn run_exception_test() {
    m1d_tests::timer_masked()
}

// Runs after a complete boot. The M1D build ends with the APIC globally
// disabled, so entry is two legal writes (enable, then EXTD); the default M1E
// build leaves EN set, so the enable step is skipped. Leaving x2APIC is the
// one-write disable this image exists to prove.
#[cfg(feature = "m1d-x2apic-test")]
fn run_exception_test() {
    m1d_tests::x2apic_transition()
}

#[cfg(feature = "m1e-timer-test")]
fn run_exception_test() {
    m1e_tests::timer_advance()
}

#[cfg(feature = "m1e-masked-test")]
fn run_exception_test() {
    m1e_tests::timer_masked()
}

#[cfg(feature = "m1f-stack-overflow-test")]
fn run_exception_test() {
    m1f_tests::stack_overflow()
}

#[cfg(feature = "m1f-stack-load-test")]
fn run_exception_test() {
    m1f_tests::stack_load()
}

#[cfg(feature = "m1g-heap-test")]
fn run_exception_test() {
    m1g_tests::heap_functional()
}

#[cfg(feature = "m1g-irq-alloc-test")]
fn run_exception_test() {
    m1g_tests::irq_allocation_control()
}

#[cfg(feature = "m1g-uaf-test")]
fn run_exception_test() {
    m1g_tests::use_after_free_control()
}

#[cfg(feature = "m1g-oom-panic-test")]
fn run_exception_test() {
    m1g_tests::oom_panic_control()
}

#[cfg(feature = "m2a-gate-test")]
fn run_exception_test() {
    m2a_tests::finish_gate()
}

#[cfg(feature = "m2b-gate-test")]
fn run_exception_test() {
    m2b_tests::finish_gate()
}

#[cfg(feature = "m2c-gate-test")]
fn run_exception_test() {
    m2c_tests::finish_gate()
}

#[cfg(feature = "m3a-gate-test")]
fn run_exception_test() {
    m3a_tests::finish_gate()
}

#[cfg(feature = "m3b-gate-test")]
fn run_exception_test() {
    m3b_tests::run_gate()
}

#[cfg(feature = "m3c-gate-test")]
fn run_exception_test() {
    m3c_tests::run_gate()
}

#[cfg(feature = "m3d-gate-test")]
fn run_exception_test() {
    m3d_tests::run_gate()
}

#[cfg(feature = "m3e-gate-test")]
fn run_exception_test() {
    m3e_tests::run_gate()
}

#[cfg(feature = "m4a-gate-test")]
fn run_exception_test() {
    m4a_tests::run_gate()
}

#[cfg(feature = "m4a-crash-test")]
fn run_exception_test() {
    m4a_crash_tests::run_gate()
}

#[cfg(feature = "m4b-gate-test")]
fn run_exception_test() {
    m4b_tests::run_gate()
}

#[cfg(feature = "m4d-gate-test")]
fn run_exception_test() {
    m4d_tests::run_gate()
}

#[cfg(feature = "m4c-gate-test")]
fn run_exception_test() {
    m4c_tests::run_gate()
}

#[cfg(feature = "m4e-gate-test")]
fn run_exception_test() {
    m4e_tests::run_gate()
}

#[cfg(feature = "m4f-gate-test")]
fn run_exception_test() {
    m4f_tests::run_gate()
}

#[cfg(feature = "m4f-stress-test")]
fn run_exception_test() {
    m4f_stress_tests::run_gate()
}

#[cfg(feature = "m4-enablers-test")]
fn run_exception_test() {
    m4_enablers_tests::run_gate()
}

#[cfg(feature = "m5a-gate-test")]
fn run_exception_test() {
    m5a_tests::run_gate()
}

#[cfg(feature = "m5b-gate-test")]
fn run_exception_test() {
    m5b_tests::run_gate()
}

#[cfg(any(feature = "m5b2-gate-test", feature = "e1000-gate-test"))]
fn run_exception_test() {
    m5b2_tests::run_gate()
}

#[cfg(feature = "m5c-gate-test")]
fn run_exception_test() {
    m5c_tests::run_gate()
}

#[cfg(feature = "m6-usb-gate-test")]
fn run_exception_test() {
    m6_tests::run_gate()
}

#[cfg(feature = "m5p-gate-test")]
fn run_exception_test() {
    m5p_tests::run_gate()
}

#[cfg(feature = "nvme-gate-test")]
fn run_exception_test() {
    nvme_tests::run_gate()
}

#[cfg(feature = "ahci-gate-test")]
fn run_exception_test() {
    ahci_tests::run_gate()
}

#[cfg(any(feature = "m2a-neg-user-bit", feature = "m2a-neg-kernel-user-bit"))]
fn run_exception_test() {
    m2a_tests::negative_control()
}

#[cfg(not(any(
    feature = "m1a-pf-test",
    feature = "m1a-gp-test",
    feature = "m1a-df-test",
    feature = "m1a-rsp-test",
    feature = "m1b-frame-test",
    feature = "m1c-rodata-test",
    feature = "m1c-exec-test",
    feature = "m1c-guard-test",
    feature = "m1c-hhdm-test",
    feature = "m1d-timer-test",
    feature = "m1d-masked-test",
    feature = "m1d-x2apic-test",
    feature = "m1e-timer-test",
    feature = "m1e-masked-test",
    feature = "m1f-stack-overflow-test",
    feature = "m1f-stack-load-test",
    feature = "m1g-heap-test",
    feature = "m1g-irq-alloc-test",
    feature = "m1g-uaf-test",
    feature = "m1g-oom-panic-test",
    feature = "m2a-gate-test",
    feature = "m2a-neg-user-bit",
    feature = "m2a-neg-kernel-user-bit",
    feature = "m2b-gate-test",
    feature = "m2c-gate-test",
    feature = "m3a-gate-test",
    feature = "m3b-gate-test",
    feature = "m3c-gate-test",
    feature = "m3d-gate-test",
    feature = "m3e-gate-test",
    feature = "m4a-gate-test",
    feature = "m4a-crash-test",
    feature = "m4b-gate-test",
    feature = "m4d-gate-test",
    feature = "m4c-gate-test",
    feature = "m4e-gate-test",
    feature = "m4f-gate-test",
    feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test",
    feature = "m5b-gate-test",
    feature = "m5b2-gate-test",
    feature = "e1000-gate-test",
    feature = "m5c-gate-test",
    feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test",
    feature = "m4f-stress-test",
    feature = "m4-enablers-test",
    feature = "m6-usb-gate-test"
)))]
fn run_exception_test() {}
