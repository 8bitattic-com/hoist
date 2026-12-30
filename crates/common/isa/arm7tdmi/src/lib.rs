//! The ARM7TDMI, as in the Game Boy Advance, described in hoist IR.
//!
//! The CPU runs two instruction sets: ARM, in words, and Thumb, in
//! halfwords. Which one is part of where code is: an address handed to
//! [`Arm7::lift`], and every address a jump goes to, has [`THUMB`] (bit 0)
//! set for Thumb code, as the operand of `BX` has. Real code addresses are
//! even, so nothing is lost, and the same bytes run in the other state are
//! other code.
//!
//! The status register is kept apart: each flag, the interrupt masks and the
//! mode are registers of their own, and the Thumb bit is in the address. The
//! registers of the current mode are always `r0` to `r14` and [`SPSR`];
//! those of the other modes wait in registers of their own ([`BANKS`]), and
//! an instruction that changes the mode swaps them.
//!
//! Every bus cycle is in the ops, in order, as calls of the console's
//! functions numbered [`FETCH`] and on, since what a cycle costs depends on
//! where it goes and what came before. So [`Inst::cycles`] is 0. The CPU
//! fetches two instructions ahead: an instruction fetches the one after the
//! next, and a jump fetches the first two at its target.
//!
//! Simplifications:
//! - Code runs as it is in memory when it runs, not as it was when the
//!   pipeline fetched it, up to two instructions before.
//! - `BL` in Thumb is two instructions; when both are there they are lifted
//!   as one [`Inst`] of 4 bytes, so no interrupt is taken between them.
//! - The multiplies that set flags leave the carry as it was. The chip leaves
//!   a by-product of its multiplier there.
//! - A write of the status register's Thumb bit by `MSR` is ignored.

mod asm;
mod lift;

use hoist_ir::{Inst, Isa, Reg, RegInfo};

pub use asm::{arm_asm, thumb_asm};
pub use lift::{is_undefined, thumb_bl};

/// In an address: Thumb code.
pub const THUMB: u32 = 1;

/// Register `n` (0 to 14) of the current mode.
pub const fn gpr(n: u32) -> Reg {
    Reg(n as u16)
}

pub const SP: Reg = gpr(13);
pub const LR: Reg = gpr(14);
/// The condition flags, a bit each.
pub const N: Reg = Reg(15);
pub const Z: Reg = Reg(16);
pub const C: Reg = Reg(17);
pub const V: Reg = Reg(18);
/// Interrupts masked (`IRQ` and `FIQ`), a bit each.
pub const I: Reg = Reg(19);
pub const F: Reg = Reg(20);
/// The mode, as in the status register's low 5 bits ([`mode`]).
pub const MODE: Reg = Reg(21);
/// The current mode's saved status register.
pub const SPSR: Reg = Reg(22);
/// `r8` to `r12` of FIQ mode, or in it those of the other modes.
pub const OTHER_R8: Reg = Reg(23);
/// The first of the modes' own registers: see [`Bank`].
const BANKED: u16 = 28;

/// Number of registers.
pub const COUNT: usize = 46;

pub const REGISTERS: &[RegInfo] = &{
    let mut r = [RegInfo { bits: 32 }; COUNT];
    let mut i = N.0 as usize;
    while i <= F.0 as usize {
        r[i] = RegInfo { bits: 1 };
        i += 1;
    }
    r[MODE.0 as usize] = RegInfo { bits: 5 };
    r
};

/// Processor modes.
pub mod mode {
    pub const USER: u32 = 0x10;
    pub const FIQ: u32 = 0x11;
    pub const IRQ: u32 = 0x12;
    pub const SUPERVISOR: u32 = 0x13;
    pub const ABORT: u32 = 0x17;
    pub const UNDEFINED: u32 = 0x1B;
    /// With user mode's registers.
    pub const SYSTEM: u32 = 0x1F;
}

/// A mode with a stack pointer, link register and saved status register of
/// its own, and where they wait while another mode is current.
#[derive(Debug, Clone, Copy)]
pub struct Bank {
    pub mode: u32,
    pub sp: Reg,
    pub lr: Reg,
    pub spsr: Reg,
}

const fn bank(mode: u32, i: u16) -> Bank {
    Bank {
        mode,
        sp: Reg(BANKED + i * 3),
        lr: Reg(BANKED + i * 3 + 1),
        spsr: Reg(BANKED + i * 3 + 2),
    }
}

/// Every bank. The first is user and system mode's, whose saved status
/// register is never used.
pub const BANKS: [Bank; 6] = [
    bank(mode::USER, 0),
    bank(mode::FIQ, 1),
    bank(mode::IRQ, 2),
    bank(mode::SUPERVISOR, 3),
    bank(mode::ABORT, 4),
    bank(mode::UNDEFINED, 5),
];

/// The bank of mode `m`: user mode's for the numbers that are no mode's.
pub fn bank_of(m: u32) -> &'static Bank {
    BANKS.iter().find(|b| b.mode == m).unwrap_or(&BANKS[0])
}

/// The bus, as [`hoist_ir::Op::Call`] numbers. Fetch the instruction at
/// `args: [address]` ([`THUMB`] set for a halfword), carrying on from the
/// last fetch unless something else used the bus since.
pub const FETCH: u16 = 0;
/// A jump to `args: [address]`: fetch the two instructions there.
pub const REFILL: u16 = 1;
/// `args: [n]` cycles without the bus.
pub const IDLE: u16 = 2;
/// Read the word at `args: [address]`, following on from the last access.
/// (An [`hoist_ir::Op::Load`] or [`hoist_ir::Op::Store`] starts anew.)
pub const LOAD_NEXT: u16 = 3;
/// Write a word, following on: `args: [address, value]`.
pub const STORE_NEXT: u16 = 4;

/// Exception vectors.
pub mod vector {
    pub const RESET: u32 = 0x00;
    pub const UNDEFINED: u32 = 0x04;
    pub const SWI: u32 = 0x08;
    pub const IRQ: u32 = 0x18;
}

/// The ARM7TDMI.
#[derive(Debug, Clone, Copy, Default)]
pub struct Arm7;

impl Isa for Arm7 {
    fn registers(&self) -> &'static [RegInfo] {
        REGISTERS
    }

    /// `addr` has [`THUMB`] set for Thumb code. `fetch` is given real
    /// addresses, without it.
    fn lift(&self, addr: u32, fetch: &mut dyn FnMut(u32) -> u8) -> Inst {
        lift::lift(addr, fetch)
    }
}

/// Register names, for assembly text.
pub const NAMES: [&str; 16] = [
    "r0", "r1", "r2", "r3", "r4", "r5", "r6", "r7", "r8", "r9", "r10", "r11", "r12", "sp", "lr",
    "pc",
];

const fn bit(w: u32, n: u32) -> bool {
    w >> n & 1 != 0
}

#[cfg(test)]
mod tests;
