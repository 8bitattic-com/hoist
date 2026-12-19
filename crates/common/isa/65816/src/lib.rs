//! The WDC 65C816 as used in the Super NES (Ricoh 5A22), described in hoist
//! IR.
//!
//! How an instruction decodes depends on the CPU's mode: the M and X flags
//! set the width of the accumulator and the index registers, and with them
//! the length of immediate operands, and emulation mode (E) changes the
//! stack. So a lifter is made for one [`Mode`], and the console picks the
//! lifter (and the compiled code) by the flags as each instruction starts.
//! The mode flags are registers too ([`FM`], [`FX`], [`FE`]): instructions
//! that change them (`REP`, `SEP`, `PLP`, `RTI`, `XCE`) write the registers,
//! and the next instruction is decoded by what they then hold.
//!
//! Addresses are 24 bits: an instruction's address is its bank and program
//! counter (`K:PC`), and the program counter wraps within the bank.
//!
//! Cycles. On the 65816 a cycle's length depends on the address it accesses,
//! so the console charges every fetch, read and write itself.
//! [`Inst::cycles`] counts only an instruction's internal cycles, the ones
//! without a bus access. Internal cycles that depend on data (a direct page
//! that is not page-aligned, an 8-bit index crossing a page) are counted
//! into [`EXTRA`], which the console adds and clears.
//!
//! Interrupts, and `WAI` waiting for one, are the console runtime's job.

mod lift;

use hoist_ir::{Inst, Isa, Reg, RegInfo};

/// The accumulator, all 16 bits (`C`). With an 8-bit accumulator the high
/// byte (`B`) is kept.
pub const A: Reg = Reg(0);
/// Index registers. With 8-bit index registers their high bytes are zero.
pub const X: Reg = Reg(1);
pub const Y: Reg = Reg(2);
/// Stack pointer. In emulation mode its high byte is 1.
pub const S: Reg = Reg(3);
/// Direct page register.
pub const D: Reg = Reg(4);
/// Data bank register.
pub const DBR: Reg = Reg(5);
pub const FC: Reg = Reg(6);
pub const FZ: Reg = Reg(7);
/// Interrupt disable.
pub const FI: Reg = Reg(8);
/// Decimal mode.
pub const FD: Reg = Reg(9);
pub const FV: Reg = Reg(10);
pub const FN: Reg = Reg(11);
/// 8-bit accumulator and memory.
pub const FM: Reg = Reg(12);
/// 8-bit index registers.
pub const FX: Reg = Reg(13);
/// Emulation mode.
pub const FE: Reg = Reg(14);
/// Data-dependent internal cycles of the last instruction; see the module docs.
pub const EXTRA: Reg = Reg(15);

pub const REGISTERS: &[RegInfo] = &[
    RegInfo { bits: 16 }, // a
    RegInfo { bits: 16 }, // x
    RegInfo { bits: 16 }, // y
    RegInfo { bits: 16 }, // s
    RegInfo { bits: 16 }, // d
    RegInfo { bits: 8 },  // dbr
    RegInfo { bits: 1 },  // fc
    RegInfo { bits: 1 },  // fz
    RegInfo { bits: 1 },  // fi
    RegInfo { bits: 1 },  // fd
    RegInfo { bits: 1 },  // fv
    RegInfo { bits: 1 },  // fn
    RegInfo { bits: 1 },  // fm
    RegInfo { bits: 1 },  // fx
    RegInfo { bits: 1 },  // fe
    RegInfo { bits: 8 },  // extra
];

/// Interrupt vectors, all in bank 0.
pub const NATIVE_COP_VECTOR: u16 = 0xFFE4;
pub const NATIVE_BRK_VECTOR: u16 = 0xFFE6;
pub const NATIVE_NMI_VECTOR: u16 = 0xFFEA;
pub const NATIVE_IRQ_VECTOR: u16 = 0xFFEE;
pub const EMULATION_COP_VECTOR: u16 = 0xFFF4;
pub const EMULATION_NMI_VECTOR: u16 = 0xFFFA;
pub const RESET_VECTOR: u16 = 0xFFFC;
/// IRQ and `BRK` share a vector in emulation mode.
pub const EMULATION_IRQ_VECTOR: u16 = 0xFFFE;

/// The CPU mode an instruction is decoded in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Mode {
    /// 8-bit accumulator and memory.
    pub m: bool,
    /// 8-bit index registers.
    pub x: bool,
    /// Emulation mode, which also means `m` and `x`.
    pub e: bool,
}

impl Mode {
    /// The mode at reset.
    pub const EMULATION: Mode = Mode {
        m: true,
        x: true,
        e: true,
    };

    /// The five modes there are.
    pub const ALL: [Mode; 5] = [
        Mode::from_bits(0),
        Mode::from_bits(1),
        Mode::from_bits(2),
        Mode::from_bits(3),
        Mode::EMULATION,
    ];

    /// The mode as a small number: bit 0 is M, bit 1 is X, bit 2 is E.
    pub const fn bits(self) -> u16 {
        self.m as u16 | (self.x as u16) << 1 | (self.e as u16) << 2
    }

    /// The mode [`Mode::bits`] numbers. Emulation mode forces M and X.
    pub const fn from_bits(bits: u16) -> Mode {
        let e = bits & 4 != 0;
        Mode {
            m: e || bits & 1 != 0,
            x: e || bits & 2 != 0,
            e,
        }
    }

    /// The mode the flag registers hold.
    pub fn of(get: &dyn Fn(Reg) -> u32) -> Mode {
        Mode::from_bits((get(FM) | get(FX) << 1 | get(FE) << 2) as u16)
    }
}

/// The 65816 decoding in one [`Mode`].
#[derive(Debug, Clone, Copy)]
pub struct W65816 {
    pub mode: Mode,
}

impl Isa for W65816 {
    fn registers(&self) -> &'static [RegInfo] {
        REGISTERS
    }

    /// Lift the instruction at `addr` (`K:PC`). `fetch` is asked for bytes
    /// in the same bank.
    fn lift(&self, addr: u32, fetch: &mut dyn FnMut(u32) -> u8) -> Inst {
        lift::lift(addr & 0xFF_FFFF, fetch, self.mode)
    }
}

/// Pack the flags into P (`NVMXDIZC`) as an interrupt pushes it. In
/// emulation mode bits 5 and 4 are 1 and B, and an interrupt pushes B clear.
pub fn pack_p(get: &dyn Fn(Reg) -> u32) -> u8 {
    let (bit5, bit4) = if get(FE) != 0 {
        (1, 0)
    } else {
        (get(FM), get(FX))
    };
    (get(FN) << 7
        | get(FV) << 6
        | bit5 << 5
        | bit4 << 4
        | get(FD) << 3
        | get(FI) << 2
        | get(FZ) << 1
        | get(FC)) as u8
}

#[cfg(test)]
mod tests;
