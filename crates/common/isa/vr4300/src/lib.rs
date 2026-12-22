//! The NEC VR4300 (MIPS III), as in the Nintendo 64, described in hoist IR.
//!
//! Every instruction is one big-endian 32-bit word. Registers are 64 bits:
//! 32-bit instructions work on the low half and sign-extend their result,
//! as the CPU does. Addresses are 32 bits, as games run in 32-bit mode.
//!
//! A jump or branch takes effect after its delay slot, so the two are lifted
//! as one [`Inst`] of 8 bytes, as on the R3000 (see `hoist-isa-r3000`). A
//! "likely" branch runs its delay slot only when taken. The delay slot is
//! lifted again as an instruction of its own, for code that jumps straight
//! to it.
//!
//! Coprocessor 0 (the TLB, the timer, exceptions) and the FPU
//! (coprocessor 1) live in the console's runtime: their instructions are
//! [`hoist_ir::Op::Call`]s of the functions numbered [`COP0_READ`] and on,
//! with 32-bit arguments and results. The FPU's arithmetic is one call,
//! [`FPU_OP`], given the instruction word to decode.
//!
//! Simplifications:
//! - `ADD`, `ADDI`, `SUB`, `DADD`, `DADDI` and `DSUB` don't trap on
//!   overflow, and unaligned accesses and TLB misses raise no exception
//!   (the bus decides what a miss reads).
//! - A jump in a delay slot does not jump. An exception in a delay slot
//!   (`SYSCALL`, `BREAK`, a trap, `ERET`) stops the game as illegal.
//! - The FPU's exceptions aren't raised. The coprocessor-unusable
//!   exception is the runtime's to raise, before an instruction that
//!   [`uses_fpu`] while the status register says it can't.
//! - `CACHE` and `SYNC` do nothing; the caches aren't modelled.
//!
//! [`Inst::cycles`] is the CPU's own cost in pipeline cycles: one an
//! instruction, plus multiply and divide. The console adds what memory
//! accesses cost.

mod asm;
mod lift;

use hoist_ir::{Inst, Isa, Reg, RegInfo};

pub use asm::decode_asm;
pub use lift::{lift, lift_moved};

/// General-purpose register `n` (0 to 31). `r0` reads as 0 and is never written.
pub const fn gpr(n: u32) -> Reg {
    Reg(n as u16)
}

pub const RA: Reg = gpr(31);
pub const SP: Reg = gpr(29);
/// Multiply and divide results.
pub const HI: Reg = Reg(32);
pub const LO: Reg = Reg(33);
/// Set by `LL` and `LLD`, cleared by `ERET`; `SC` and `SCD` store only while it is set.
pub const LLBIT: Reg = Reg(34);
/// Not the CPU's: how far moved code ([`lift_moved`]) runs from where it
/// was compiled. Only moved code reads it.
pub const DELTA: Reg = Reg(35);

/// Number of registers.
pub const COUNT: usize = 36;

pub const REGISTERS: &[RegInfo] = &{
    let mut r = [RegInfo { bits: 64 }; COUNT];
    r[LLBIT.0 as usize] = RegInfo { bits: 1 };
    r
};

/// Read coprocessor 0 register `args[0]`: its low 32 bits.
pub const COP0_READ: u16 = 0;
/// Read coprocessor 0 register `args[0]`: its high 32 bits.
pub const COP0_READ_HI: u16 = 1;
/// Write coprocessor 0 register: `args: [n, low, high]`. The runtime must
/// look for interrupts after it.
pub const COP0_WRITE: u16 = 2;
/// A TLB command: `args: [`[`tlb::READ`]` etc.]`.
pub const TLB: u16 = 3;
/// Take an exception: `args: [code, pc]`. Gives the vector to go to.
pub const EXCEPTION: u16 = 4;
/// `ERET`: leave the exception level. Gives the address to return to.
pub const ERET: u16 = 5;
/// An FPU arithmetic, conversion or compare instruction: `args: [word]`.
pub const FPU_OP: u16 = 6;
/// Read FPU register `args[0]` as a word (`MFC1`, `SWC1`).
pub const FPU_READ: u16 = 7;
/// Read the high 32 bits of FPU register `args[0]` as a doubleword.
pub const FPU_READ_HI: u16 = 8;
/// Write a word to an FPU register: `args: [n, value]` (`MTC1`, `LWC1`).
pub const FPU_WRITE: u16 = 9;
/// Write a doubleword to an FPU register: `args: [n, low, high]`.
pub const FPU_WRITE64: u16 = 10;
/// Read FPU control register `args[0]` (`CFC1`).
pub const FPU_READ_CONTROL: u16 = 11;
/// Write FPU control register: `args: [n, value]` (`CTC1`).
pub const FPU_WRITE_CONTROL: u16 = 12;
/// The FPU's compare condition, 0 or 1 (`BC1F`, `BC1T`).
pub const FPU_CONDITION: u16 = 13;

/// How a word of code moves when the code is loaded somewhere else and
/// relocated, as linkers' relocations move it ([`lift_moved`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Moved {
    /// It stays as it is.
    Fixed,
    /// `J` or `JAL` to code that moves with it: the target moves.
    Jump,
    /// `LUI` of the high half of an address that moves (the address it
    /// was, whole).
    Hi(u32),
    /// The low half of an address that moves, as an immediate added to a
    /// register (`ADDIU`, a load or store).
    Lo(u32),
}

impl Moved {
    /// The word `w` as it is once the code has moved by `delta`.
    pub fn word(self, w: u32, delta: u32) -> u32 {
        match self {
            Moved::Fixed => w,
            Moved::Jump => {
                let target = (w & 0x03FF_FFFF) << 2;
                w & 0xFC00_0000 | (target.wrapping_add(delta) >> 2) & 0x03FF_FFFF
            }
            Moved::Hi(addr) => {
                w & 0xFFFF_0000 | addr.wrapping_add(delta).wrapping_add(0x8000) >> 16
            }
            Moved::Lo(addr) => w & 0xFFFF_0000 | addr.wrapping_add(delta) & 0xFFFF,
        }
    }
}

/// The word `w` without the fields relocation may change (a jump's target,
/// the immediate of `LUI`, `ADDIU`, loads and stores), so that code that
/// moved looks the same as where it was compiled.
pub const fn unmoved(w: u32) -> u32 {
    match w >> 26 {
        0x02 | 0x03 => w & 0xFC00_0000,
        0x09 | 0x0F | 0x20..=0x3F => w & 0xFFFF_0000,
        _ => w,
    }
}

/// Whether the instruction word `w` uses the FPU: coprocessor 1's
/// instructions, and its loads and stores.
pub const fn uses_fpu(w: u32) -> bool {
    matches!(w >> 26, 0x11 | 0x31 | 0x35 | 0x39 | 0x3D)
}

/// Whether a call is to one of the FPU's functions.
pub const fn is_fpu_call(func: u16) -> bool {
    func >= FPU_OP && func <= FPU_CONDITION
}

/// [`TLB`] commands.
pub mod tlb {
    pub const READ: u32 = 0;
    pub const WRITE_INDEXED: u32 = 1;
    pub const WRITE_RANDOM: u32 = 2;
    pub const PROBE: u32 = 3;
}

/// Coprocessor 0 register numbers.
pub mod cop0 {
    pub const INDEX: u32 = 0;
    pub const RANDOM: u32 = 1;
    pub const ENTRY_LO0: u32 = 2;
    pub const ENTRY_LO1: u32 = 3;
    pub const CONTEXT: u32 = 4;
    pub const PAGE_MASK: u32 = 5;
    pub const WIRED: u32 = 6;
    pub const BAD_VADDR: u32 = 8;
    pub const COUNT: u32 = 9;
    pub const ENTRY_HI: u32 = 10;
    pub const COMPARE: u32 = 11;
    pub const STATUS: u32 = 12;
    pub const CAUSE: u32 = 13;
    pub const EPC: u32 = 14;
    pub const PRID: u32 = 15;
    pub const CONFIG: u32 = 16;
    pub const LL_ADDR: u32 = 17;
    pub const WATCH_LO: u32 = 18;
    pub const WATCH_HI: u32 = 19;
    pub const XCONTEXT: u32 = 20;
    pub const PARITY_ERROR: u32 = 26;
    pub const CACHE_ERROR: u32 = 27;
    pub const TAG_LO: u32 = 28;
    pub const TAG_HI: u32 = 29;
    pub const ERROR_EPC: u32 = 30;
}

/// Exception codes (`Cause.ExcCode`).
pub mod exc {
    pub const INTERRUPT: u32 = 0;
    pub const TLB_MOD: u32 = 1;
    pub const TLB_LOAD: u32 = 2;
    pub const TLB_STORE: u32 = 3;
    pub const ADDRESS_LOAD: u32 = 4;
    pub const ADDRESS_STORE: u32 = 5;
    pub const SYSCALL: u32 = 8;
    pub const BREAK: u32 = 9;
    pub const RESERVED: u32 = 10;
    pub const UNUSABLE: u32 = 11;
    pub const OVERFLOW: u32 = 12;
    pub const TRAP: u32 = 13;
    pub const FLOATING_POINT: u32 = 15;
    pub const WATCH: u32 = 23;
}

/// Cycles multiply and divide take beyond the instruction's one.
pub mod cost {
    pub const MULT: u32 = 4;
    pub const DMULT: u32 = 7;
    pub const DIV: u32 = 36;
    pub const DDIV: u32 = 68;

    /// Extra cycles of the FPU instruction `w`, as the VR4300's manual
    /// gives its latencies (0 for moves and branches).
    pub const fn fpu(w: u32) -> u32 {
        let fmt = (w >> 21) & 31;
        if fmt < 0x10 {
            return 0;
        }
        let double = fmt == 0x11 || fmt == 0x15;
        let latency = match w & 63 {
            0x00 | 0x01 => 3,
            0x02 if double => 8,
            0x02 => 5,
            0x03 | 0x04 if double => 58,
            0x03 | 0x04 => 29,
            0x05..=0x07 => 1,
            // Conversions: to single from double is 2, to double from single 1.
            0x20 if fmt == 0x11 => 2,
            0x21 if fmt == 0x10 => 1,
            0x08..=0x0F | 0x20 | 0x21 | 0x24 | 0x25 => 5,
            _ => 1,
        };
        latency - 1
    }
}

/// Register names, for assembly text.
pub const NAMES: [&str; 32] = [
    "zero", "at", "v0", "v1", "a0", "a1", "a2", "a3", "t0", "t1", "t2", "t3", "t4", "t5", "t6",
    "t7", "s0", "s1", "s2", "s3", "s4", "s5", "s6", "s7", "t8", "t9", "k0", "k1", "gp", "sp", "fp",
    "ra",
];

/// The instruction word at `addr`.
pub fn word(fetch: &mut dyn FnMut(u32) -> u8, addr: u32) -> u32 {
    u32::from_be_bytes([
        fetch(addr),
        fetch(addr.wrapping_add(1)),
        fetch(addr.wrapping_add(2)),
        fetch(addr.wrapping_add(3)),
    ])
}

/// The VR4300.
#[derive(Debug, Clone, Copy, Default)]
pub struct Vr4300;

impl Isa for Vr4300 {
    fn registers(&self) -> &'static [RegInfo] {
        REGISTERS
    }

    fn lift(&self, addr: u32, fetch: &mut dyn FnMut(u32) -> u8) -> Inst {
        lift::lift(addr, fetch)
    }
}

#[cfg(test)]
mod tests;
