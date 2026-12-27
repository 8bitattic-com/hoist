//! The Nintendo 64's RSP, described in hoist IR: its scalar core, a
//! 32-bit MIPS without multiply, divide, traps or exceptions, running from
//! its 4 KiB IMEM.
//!
//! Every instruction is one big-endian word. Addresses are IMEM offsets
//! (0 to 0xFFC) and wrap; data addresses are DMEM offsets, which the
//! console's bus wraps. A jump or branch takes effect after its delay slot,
//! and the two are lifted as one [`Inst`] of 8 bytes, as for the VR4300.
//!
//! `BREAK` stops the RSP ([`hoist_ir::Exit::Halt`]). The vector unit
//! (coprocessor 2) and the RSP's coprocessor 0 (the SP's and DP's
//! registers) are the console's: their instructions are
//! [`hoist_ir::Op::Call`]s of the functions numbered [`COP0_READ`] and on,
//! given the instruction word to decode where they need more than a
//! register number.

mod lift;

use hoist_ir::{Inst, Isa, Reg, RegInfo};

pub use lift::{decode_asm, lift};

/// General-purpose register `n` (0 to 31). `r0` reads as 0 and is never written.
pub const fn gpr(n: u32) -> Reg {
    Reg(n as u16)
}

pub const COUNT: usize = 32;
pub const REGISTERS: &[RegInfo] = &[RegInfo { bits: 32 }; COUNT];

/// Read coprocessor 0 register `args[0]`: the SP's registers (0 to 7) and the DP's (8 to 15).
pub const COP0_READ: u16 = 0;
/// Write coprocessor 0 register: `args: [n, value]`.
pub const COP0_WRITE: u16 = 1;
/// `MFC2` and `CFC2`: `args: [word]`, giving the value for `rt`.
pub const VU_READ: u16 = 2;
/// `MTC2` and `CTC2`: `args: [word, rt]`.
pub const VU_WRITE: u16 = 3;
/// A vector load (`LWC2`): `args: [word, base]`, with `base` the value of `rs`.
pub const VU_LOAD: u16 = 4;
/// A vector store (`SWC2`): `args: [word, base]`.
pub const VU_STORE: u16 = 5;
/// A vector computation (`COP2` with bit 25 set): `args: [word]`.
pub const VU_OP: u16 = 6;
/// `BREAK` in a delay slot: halt, once the branch is done.
pub const BREAK: u16 = 7;

/// Register names, for assembly text.
pub const NAMES: [&str; 32] = [
    "zero", "at", "v0", "v1", "a0", "a1", "a2", "a3", "t0", "t1", "t2", "t3", "t4", "t5", "t6",
    "t7", "s0", "s1", "s2", "s3", "s4", "s5", "s6", "s7", "t8", "t9", "k0", "k1", "gp", "sp", "fp",
    "ra",
];

/// The RSP's scalar core.
#[derive(Debug, Clone, Copy, Default)]
pub struct Rsp;

impl Isa for Rsp {
    fn registers(&self) -> &'static [RegInfo] {
        REGISTERS
    }

    fn lift(&self, addr: u32, fetch: &mut dyn FnMut(u32) -> u8) -> Inst {
        lift::lift(addr, fetch)
    }
}

#[cfg(test)]
mod tests;
