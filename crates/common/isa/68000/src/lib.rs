//! The Motorola 68000, described in hoist IR.
//!
//! One lifter serves every console with a 68000; what differs between them
//! (what a bus access costs, and whether `TAS` can write to memory) is the
//! console's.
//!
//! Addresses are 24 bits, as the 68000 has 24 address lines. The top byte of
//! an address handed to the bus says *when* the access happens: how long
//! before the end of the instruction it starts, in units of two cycles
//! ([`access_time`]). [`Inst::cycles`] is the instruction's whole time, its
//! fetches and accesses included, so a console that counts it before the
//! instruction runs can still place each access exactly, which is what a
//! write to a picture chip needs. A long access is two of a word, 4 cycles
//! apart.
//!
//! Time that depends on data (shifts by a register, multiplications and
//! divisions, branches that differ by more than one way) is counted into
//! [`EXTRA`], which the console adds and clears. It always falls after the
//! instruction's accesses.
//!
//! The status register is kept as a register per condition code and one for
//! the system byte ([`SYS`]), and [`A7`] is always the stack pointer in use:
//! the other one is in [`OSP`], and they are swapped when the S bit changes.
//!
//! Exceptions the instructions themselves raise (`TRAP`, `CHK`, dividing by
//! zero, privilege, illegal opcodes) are part of the IR. The rest is in
//! [`exception`]: interrupts, trace, and address errors. A word access to an
//! odd address makes the bus note a fault; every register an instruction
//! changes is written at its end, so a console can undo it and call
//! [`exception::address_error`].
//!
//! The prefetch queue is not modelled as such: an instruction that rewrites
//! the one after it sees the new one.

pub mod exception;
mod lift;

use hoist_ir::{Inst, Isa, Reg, RegInfo};

/// Data register `n`.
pub const fn d(n: u32) -> Reg {
    Reg(n as u16)
}

/// Address register `n`.
pub const fn a(n: u32) -> Reg {
    Reg(8 + n as u16)
}

/// The stack pointer in use.
pub const A7: Reg = a(7);
/// The other stack pointer: the user's in supervisor mode, and the reverse.
pub const OSP: Reg = Reg(16);
pub const FX: Reg = Reg(17);
pub const FN: Reg = Reg(18);
pub const FZ: Reg = Reg(19);
pub const FV: Reg = Reg(20);
pub const FC: Reg = Reg(21);
/// The status register's upper byte: trace, supervisor mode and the
/// interrupt mask.
pub const SYS: Reg = Reg(22);
/// Data-dependent cycles of the last instruction; see the module docs.
pub const EXTRA: Reg = Reg(23);

/// How many registers there are.
pub const COUNT: usize = 24;

/// Bits of [`SYS`].
pub mod sys {
    /// Trace.
    pub const T: u32 = 0x80;
    /// Supervisor mode.
    pub const S: u32 = 0x20;
    /// The interrupt mask.
    pub const IPL: u32 = 0x07;
    /// The bits there are.
    pub const MASK: u32 = T | S | IPL;
}

const LONG: RegInfo = RegInfo { bits: 32 };
const FLAG: RegInfo = RegInfo { bits: 1 };

pub const REGISTERS: &[RegInfo; COUNT] = &{
    let mut regs = [LONG; COUNT];
    let mut i = FX.0 as usize;
    while i <= FC.0 as usize {
        regs[i] = FLAG;
        i += 1;
    }
    regs[SYS.0 as usize] = RegInfo { bits: 8 };
    regs[EXTRA.0 as usize] = RegInfo { bits: 16 };
    regs
};

/// The bits of an address the 68000 puts on its bus.
pub const ADDRESS: u32 = 0xFF_FFFF;

/// How many cycles before the instruction's end the access at `addr`, as the
/// bus is given it, starts.
#[inline]
pub const fn access_time(addr: u32) -> u32 {
    (addr >> 24) * 2
}

/// Functions the IR calls ([`hoist_ir::Op::Call`]), all pure: a console
/// passes them to [`call`].
pub mod func {
    /// The cycles `DIVU` takes, for a dividend and a divisor of 16 bits.
    pub const DIVU_CYCLES: u16 = 0;
    /// The cycles `DIVS` takes, for a dividend and a sign-extended divisor.
    pub const DIVS_CYCLES: u16 = 1;
}

/// Run one of the functions in [`func`].
pub fn call(func: u16, args: &[u32]) -> u32 {
    match func {
        func::DIVU_CYCLES => divu_cycles(args[0], args[1]),
        _ => divs_cycles(args[0] as i32, args[1] as i32),
    }
}

/// The time of the 68000's division microcode, which shifts and subtracts a
/// bit at a time (as measured and published by Jorge Cwik).
fn divu_cycles(dividend: u32, divisor: u32) -> u32 {
    if dividend >> 16 >= divisor {
        return 10;
    }
    let high = divisor << 16;
    let mut rest = dividend;
    let mut cycles = 76;
    for _ in 0..15 {
        let carry = rest >> 31 != 0;
        rest <<= 1;
        if carry {
            rest = rest.wrapping_sub(high);
        } else if rest >= high {
            rest -= high;
            cycles += 2;
        } else {
            cycles += 4;
        }
    }
    cycles
}

fn divs_cycles(dividend: i32, divisor: i32) -> u32 {
    let (n, d) = (dividend.unsigned_abs(), divisor.unsigned_abs());
    let mut cycles = if dividend < 0 { 14 } else { 12 };
    if n >> 16 >= d {
        return cycles + 4;
    }
    cycles += 110;
    if divisor >= 0 {
        if dividend >= 0 {
            cycles -= 2;
        } else {
            cycles += 2;
        }
    }
    // Two cycles more for each 0 in the quotient's upper 15 bits.
    let quotient = (n / d) as u16;
    cycles + 2 * (quotient | 1).count_zeros()
}

/// The 68000 as a console has it.
#[derive(Debug, Clone, Copy)]
pub struct M68000 {
    /// Whether `TAS` writes its operand in memory back. It reads and writes
    /// in one bus cycle, which not every console's memory takes part in.
    pub tas_writes: bool,
}

impl Isa for M68000 {
    fn registers(&self) -> &'static [RegInfo] {
        REGISTERS
    }

    fn lift(&self, addr: u32, fetch: &mut dyn FnMut(u32) -> u8) -> Inst {
        lift::lift(addr & ADDRESS, fetch, *self)
    }
}

/// The status register, from its parts.
pub fn pack_sr(get: &dyn Fn(Reg) -> u32) -> u16 {
    (get(SYS) << 8 | get(FX) << 4 | get(FN) << 3 | get(FZ) << 2 | get(FV) << 1 | get(FC)) as u16
}

#[cfg(test)]
mod tests;
