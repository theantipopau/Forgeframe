//! Architecture-specific code.
//!
//! Milestone 0 only needs x86_64. Every architecture-specific instruction lives
//! here so that the rest of the kernel stays portable in shape.

pub mod x86_64;
