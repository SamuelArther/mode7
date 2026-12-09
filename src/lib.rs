//! Mode7: a from-scratch Super Nintendo emulator.
//!
//! This is the "library" half. The `mode7` program (src/main.rs), the tests,
//! and any future frontend all use the same pieces from here.

pub mod cart;
pub mod cpu;
pub mod disasm;
