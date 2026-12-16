//! Milestone 2C: per-process FPU/SSE state with FXSAVE/FXRSTOR.
//!
//! x86_64 always provides FXSR, and the build target reports `fxsr`. M2C uses
//! the 512-byte legacy FXSAVE/FXRSTOR area, not XSAVE. Each process owns one
//! 16-byte-aligned area in its control block. A new process starts from a
//! clean state: all 512 bytes zero, x87 control word `0x037F` (all exceptions
//! masked, 64-bit precision), and MXCSR `0x1F80` (all SSE exceptions masked,
//! round to nearest). The x87 tag word is zero (all registers empty) and every
//! XMM register is zero.
//!
//! The kernel target (`x86_64-unknown-none`) does not enable SSE or SSE2, so
//! the compiler emits no SSE instructions for kernel code. The kernel therefore
//! never changes the live XMM registers between a process's FXSAVE and the next
//! process's FXRSTOR. The scheduler drives save/restore in the M2C gate image;
//! earlier gate and normal images keep the single-process path.
#![cfg_attr(not(feature = "m2c-gate-test"), allow(dead_code))]

/// 512-byte FXSAVE area, aligned to the 16-byte requirement of FXSAVE/FXRSTOR.
#[repr(C, align(16))]
#[derive(Clone, Copy)]
pub struct FpuState {
    pub bytes: [u8; 512],
}

impl FpuState {
    /// Clean reset state for a new process.
    pub const fn clean() -> Self {
        let mut bytes = [0u8; 512];
        // x87 FCW = 0x037F, little endian at offset 0.
        bytes[0] = 0x7f;
        bytes[1] = 0x03;
        // MXCSR = 0x1F80, little endian at offset 24.
        bytes[24] = 0x80;
        bytes[25] = 0x1f;
        Self { bytes }
    }

    /// Save the live x87/SSE state into this area.
    ///
    /// # Safety
    /// `self` must be 16-byte aligned (guaranteed by the type) and must not be
    /// concurrently accessed. Must run at CPL0 with CR0.EM=0, CR0.TS=0 and
    /// CR4.OSFXSR=1.
    pub unsafe fn save(&mut self) {
        let pointer = self.bytes.as_mut_ptr();
        // SAFETY: the caller guarantees the FPU setup and exclusive access;
        // `FpuState` is 16-byte aligned, as FXSAVE requires.
        unsafe {
            core::arch::asm!(
                "fxsave64 [{}]",
                in(reg) pointer,
                options(nostack)
            );
        }
    }

    /// Restore this area into the live x87/SSE state.
    ///
    /// # Safety
    /// `self` must hold a valid FXSAVE image (or the documented clean state)
    /// and be 16-byte aligned. Must run at CPL0 with CR0.EM=0, CR0.TS=0 and
    /// CR4.OSFXSR=1.
    pub unsafe fn restore(&self) {
        let pointer = self.bytes.as_ptr();
        // SAFETY: the caller guarantees a valid image and the FPU setup;
        // `FpuState` is 16-byte aligned, as FXRSTOR requires.
        unsafe {
            core::arch::asm!(
                "fxrstor64 [{}]",
                in(reg) pointer,
                options(nostack)
            );
        }
    }
}

/// Confirm the clean image constants are where the architecture expects.
pub fn clean_constants_ok() -> bool {
    let state = FpuState::clean();
    let fcw = u16::from_le_bytes([state.bytes[0], state.bytes[1]]);
    let ftw = u16::from_le_bytes([state.bytes[2], state.bytes[3]]);
    let mxcsr = u32::from_le_bytes([
        state.bytes[24],
        state.bytes[25],
        state.bytes[26],
        state.bytes[27],
    ]);
    let rest_zero = state.bytes[4..24].iter().all(|byte| *byte == 0)
        && state.bytes[28..].iter().all(|byte| *byte == 0);
    fcw == 0x037f && ftw == 0 && mxcsr == 0x1f80 && rest_zero
}
