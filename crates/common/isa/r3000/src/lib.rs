//! The MIPS R3000A, as in the PlayStation, described in hoist IR.
//!
//! Every instruction is one 32-bit word. A jump or branch takes effect after
//! the instruction that follows it (its delay slot) has run, so the two are
//! lifted as one [`Inst`] of 8 bytes: the branch's condition, target and
//! link are worked out from the registers first, then the delay slot's ops
//! run, then control moves. An interrupt is never taken between them. The
//! delay slot is lifted again as an instruction of its own, for code that
//! jumps straight to it.
//!
//! Simplifications, as most PlayStation emulators make them:
//! - A load's result is visible to the next instruction at once (the
//!   hardware's load delay slot is not modelled). Compiled code never relies
//!   on it.
//! - `ADD`, `ADDI` and `SUB` do not trap on overflow, and unaligned
//!   accesses do not raise address errors.
//! - A jump in a delay slot does not jump.
//!
//! Coprocessor 0 (the system control registers the CPU needs: status,
//! cause, the exception return address) is part of the register file.
//! The GTE (coprocessor 2) is the console's: its instructions are
//! [`hoist_ir::Op::Call`]s of the functions numbered [`GTE_READ`] and on.
//!
//! [`Inst::cycles`] is the CPU's own cost: one cycle an instruction, plus
//! multiply and divide and GTE commands. The console adds what memory
//! accesses cost.

mod lift;

use hoist_ir::{Inst, Isa, Reg, RegInfo};

pub use lift::{decode_asm, gte_cycles, is_gte_command};

/// General-purpose register `n` (0 to 31). `r0` reads as 0 and is never written.
pub const fn gpr(n: u32) -> Reg {
    Reg(n as u16)
}

pub const RA: Reg = gpr(31);
pub const SP: Reg = gpr(29);
/// Multiply and divide results.
pub const HI: Reg = Reg(32);
pub const LO: Reg = Reg(33);
/// Coprocessor 0 register 12: interrupt enables, modes, cache isolation.
pub const SR: Reg = Reg(34);
/// Coprocessor 0 register 13: the last exception's cause, and pending interrupts.
pub const CAUSE: Reg = Reg(35);
/// Coprocessor 0 register 14: where the last exception happened.
pub const EPC: Reg = Reg(36);
/// Coprocessor 0 register 8: the bad address of an address error.
pub const BADV: Reg = Reg(37);
/// Coprocessor 0's breakpoint registers: code and data addresses, their
/// masks, and what stops on them (nothing does here). LibCrypt keeps its key
/// and its place in them.
pub const BPC: Reg = Reg(38);
pub const BDA: Reg = Reg(39);
pub const DCIC: Reg = Reg(40);
pub const BDAM: Reg = Reg(41);
pub const BPCM: Reg = Reg(42);

/// Number of registers.
pub const COUNT: usize = 43;

pub const REGISTERS: &[RegInfo] = &[RegInfo { bits: 32 }; COUNT];

/// Status register bits.
pub mod sr {
    /// Interrupts enabled (current).
    pub const IEC: u32 = 1 << 0;
    /// Interrupt mask for the hardware interrupt line (`IM2`).
    pub const IM_HW: u32 = 1 << 10;
    /// Software interrupt masks.
    pub const IM_SW: u32 = 3 << 8;
    /// Isolate the cache: stores go to the cache, not memory.
    pub const ISC: u32 = 1 << 16;
    /// Exception vectors in ROM (boot).
    pub const BEV: u32 = 1 << 22;
}

/// Cause register bits.
pub mod cause {
    /// The hardware interrupt is pending (`IP2`).
    pub const IP_HW: u32 = 1 << 10;
    /// Software interrupts pending (writable).
    pub const IP_SW: u32 = 3 << 8;
    /// The exception happened in a branch delay slot.
    pub const BD: u32 = 1 << 31;
}

/// Exception codes (`Cause.ExcCode`).
pub mod exc {
    pub const INTERRUPT: u32 = 0;
    pub const SYSCALL: u32 = 8;
    pub const BREAK: u32 = 9;
    pub const RESERVED: u32 = 10;
}

/// Where exceptions go: in RAM normally, in ROM while `SR.BEV` is set.
pub const VECTOR_RAM: u32 = 0x8000_0080;
pub const VECTOR_ROM: u32 = 0xBFC0_0180;
/// Where the CPU starts.
pub const RESET: u32 = 0xBFC0_0000;

/// GTE functions, as [`hoist_ir::Op::Call`] numbers. Read a data register
/// (`args: [n]`), giving its value.
pub const GTE_READ: u16 = 0;
/// Write a data register: `args: [n, value]`.
pub const GTE_WRITE: u16 = 1;
/// Read a control register: `args: [n]`.
pub const GTE_READ_CONTROL: u16 = 2;
/// Write a control register: `args: [n, value]`.
pub const GTE_WRITE_CONTROL: u16 = 3;
/// Run a command: `args: [the instruction's low 25 bits]`.
pub const GTE_COMMAND: u16 = 4;

/// The R3000A.
#[derive(Debug, Clone, Copy, Default)]
pub struct R3000;

impl Isa for R3000 {
    fn registers(&self) -> &'static [RegInfo] {
        REGISTERS
    }

    fn lift(&self, addr: u32, fetch: &mut dyn FnMut(u32) -> u8) -> Inst {
        lift::lift(addr, fetch)
    }
}

/// What an exception does to the status register: the interrupt-enable and
/// mode bits shift into their "previous" places, leaving interrupts off.
pub const fn enter_exception(sr: u32) -> u32 {
    (sr & !0x3F) | ((sr << 2) & 0x3F)
}

/// What `RFE` does: the previous bits shift back.
pub const fn leave_exception(sr: u32) -> u32 {
    (sr & !0x0F) | ((sr >> 2) & 0x0F)
}

/// The vector exceptions go to with status `sr`.
pub const fn vector(sr: u32) -> u32 {
    if sr & sr::BEV != 0 {
        VECTOR_ROM
    } else {
        VECTOR_RAM
    }
}

/// The cause register after exception `code`, outside a delay slot.
pub const fn raise_cause(cause: u32, code: u32) -> u32 {
    (cause & !(cause::BD | 0x7C)) | (code << 2)
}

/// Register names, for assembly text.
pub const NAMES: [&str; 32] = [
    "zero", "at", "v0", "v1", "a0", "a1", "a2", "a3", "t0", "t1", "t2", "t3", "t4", "t5", "t6",
    "t7", "s0", "s1", "s2", "s3", "s4", "s5", "s6", "s7", "t8", "t9", "k0", "k1", "gp", "sp", "fp",
    "ra",
];

#[cfg(test)]
mod tests;
