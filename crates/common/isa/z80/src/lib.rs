//! The Zilog Z80 (NMOS), described in hoist IR: every opcode, undocumented
//! ones and flags included. It knows no console.
//!
//! [`Z80::lift`] turns one instruction into IR; [`Z80::lift_timed`] also says
//! when it reaches memory and ports. Cycle counts are T-states, exact as long
//! as nothing holds the CPU's `WAIT` line. F is kept as eight 1-bit registers
//! rather than packed, so later passes can drop flag work that nothing reads;
//! it is only assembled for `PUSH AF` and `EX AF,AF'`.
//!
//! # Ports
//!
//! `IN` and `OUT` are calls ([`hoist_ir::Op::Call`]) to the functions [`IN`]
//! (given the port, returning the byte) and [`OUT`] (given the port and the
//! byte). The port is all 16 bits of the address bus: consoles that decode
//! only the low 8 mask it.
//!
//! # What the runtime does
//!
//! Interrupt lines are the console's, so its runtime looks at them between
//! instructions. In this order, before each instruction:
//!
//! 1. Read [`EI_PENDING`] and clear it.
//! 2. If an NMI is waiting, accept it: run [`Z80::nmi`]'s instruction. An NMI
//!    is an edge, taken once however long the line stays down.
//! 3. Otherwise, if the INT line is down, [`IFF1`] is 1 and [`EI_PENDING`] was
//!    0, accept that: run [`Z80::interrupt`]'s instruction. INT is a level: it
//!    is taken again for as long as the device holds it.
//! 4. Otherwise run the instruction at PC.
//!
//! - **`EI`** sets [`IFF1`] and [`IFF2`] at once, and [`EI_PENDING`] to keep an
//!   INT out until the instruction after it has run. Of the instructions only
//!   `EI`, and a prefix that another prefix follows, set it, and none clears
//!   it. A real NMI isn't accepted between two prefixes either.
//!   Compiled code must return to its dispatcher right after an instruction
//!   that sets it ([`holds_interrupts`]), and again after the one that follows.
//! - **`RETN` and `RETI`** ([`hoist_ir::JumpKind::ReturnFromInterrupt`]) copy
//!   [`IFF2`] to [`IFF1`], so an INT that was waiting may be taken next.
//! - **`HALT`** ends in [`Exit::Halt`](hoist_ir::Exit::Halt) with PC after it.
//!   The CPU then repeats 4 T-state fetches, each adding 1 to [`R`], until it
//!   accepts an interrupt, whose return address is that PC.
//! - **Repeating block instructions** (`LDIR` and so on) are one pass each,
//!   jumping back to themselves, so interrupts fall between passes.
//! - **Reset** leaves PC, [`I`], [`R`], [`IM`] and both flip-flops 0, SP and AF
//!   `FFFF`, and the rest undefined.
//!
//! One thing is left out: on an NMOS Z80, an INT accepted right after
//! `LD A,I` or `LD A,R` makes that instruction's P flag 0.
//!
//! # When accesses happen
//!
//! [`Timed::accesses`] has the T-state at which each data access's machine
//! cycle starts. Memory's byte moves two T-states into it, a port's three; a
//! runtime for hardware that changes that fast adds what suits it.

mod lift;

use hoist_ir::{Inst, Isa, Op, Reg, RegInfo};

pub const A: Reg = Reg(0);
pub const B: Reg = Reg(1);
pub const C: Reg = Reg(2);
pub const D: Reg = Reg(3);
pub const E: Reg = Reg(4);
pub const H: Reg = Reg(5);
pub const L: Reg = Reg(6);
pub const IXH: Reg = Reg(7);
pub const IXL: Reg = Reg(8);
pub const IYH: Reg = Reg(9);
pub const IYL: Reg = Reg(10);
pub const SP: Reg = Reg(11);
/// Sign flag, bit 7 of F.
pub const FS: Reg = Reg(12);
/// Zero flag, bit 6.
pub const FZ: Reg = Reg(13);
/// Undocumented, bit 5: mostly a copy of the result's.
pub const FY: Reg = Reg(14);
/// Half-carry flag, bit 4.
pub const FH: Reg = Reg(15);
/// Undocumented, bit 3: mostly a copy of the result's.
pub const FX: Reg = Reg(16);
/// Parity or overflow flag, bit 2.
pub const FP: Reg = Reg(17);
/// Subtract flag, bit 1.
pub const FN: Reg = Reg(18);
/// Carry flag, bit 0.
pub const FC: Reg = Reg(19);
/// `AF'`, with F packed.
pub const AF2: Reg = Reg(20);
/// `BC'`.
pub const BC2: Reg = Reg(21);
/// `DE'`.
pub const DE2: Reg = Reg(22);
/// `HL'`.
pub const HL2: Reg = Reg(23);
/// The upper half of interrupt mode 2's table address.
pub const I: Reg = Reg(24);
/// The refresh counter's low 7 bits, which count opcode fetches.
pub const R: Reg = Reg(25);
/// Bit 7 of the refresh register, which only `LD R,A` changes.
pub const R7: Reg = Reg(26);
/// Interrupt mode: 0, 1 or 2.
pub const IM: Reg = Reg(27);
/// Whether INTs are accepted.
pub const IFF1: Reg = Reg(28);
/// What [`IFF1`] was before an NMI, which `RETN` brings back.
pub const IFF2: Reg = Reg(29);
/// Set when no INT may be accepted before the next instruction. The
/// console's runtime clears it.
pub const EI_PENDING: Reg = Reg(30);
/// MEMPTR, or WZ: an internal address register that shows in two flags.
pub const WZ: Reg = Reg(31);
/// Whether the last instruction changed the flags, which `SCF` and `CCF` show.
/// Accepting an interrupt clears it.
pub const Q: Reg = Reg(32);

pub const REGISTERS: &[RegInfo] = &[
    RegInfo { bits: 8 },  // a
    RegInfo { bits: 8 },  // b
    RegInfo { bits: 8 },  // c
    RegInfo { bits: 8 },  // d
    RegInfo { bits: 8 },  // e
    RegInfo { bits: 8 },  // h
    RegInfo { bits: 8 },  // l
    RegInfo { bits: 8 },  // ixh
    RegInfo { bits: 8 },  // ixl
    RegInfo { bits: 8 },  // iyh
    RegInfo { bits: 8 },  // iyl
    RegInfo { bits: 16 }, // sp
    RegInfo { bits: 1 },  // fs
    RegInfo { bits: 1 },  // fz
    RegInfo { bits: 1 },  // fy
    RegInfo { bits: 1 },  // fh
    RegInfo { bits: 1 },  // fx
    RegInfo { bits: 1 },  // fp
    RegInfo { bits: 1 },  // fn
    RegInfo { bits: 1 },  // fc
    RegInfo { bits: 16 }, // af'
    RegInfo { bits: 16 }, // bc'
    RegInfo { bits: 16 }, // de'
    RegInfo { bits: 16 }, // hl'
    RegInfo { bits: 8 },  // i
    RegInfo { bits: 7 },  // r, but for bit 7
    RegInfo { bits: 1 },  // r's bit 7
    RegInfo { bits: 2 },  // im
    RegInfo { bits: 1 },  // iff1
    RegInfo { bits: 1 },  // iff2
    RegInfo { bits: 1 },  // ei_pending
    RegInfo { bits: 16 }, // wz
    RegInfo { bits: 1 },  // q
];

/// The function [`hoist_ir::Op::Call`] names for reading a port:
/// `IN(port) -> byte`.
pub const IN: u16 = 0;
/// The function for writing a port: `OUT(port, byte)`.
pub const OUT: u16 = 1;

/// Where interrupt mode 1 jumps.
pub const IM1_VECTOR: u32 = 0x38;
/// Where an NMI jumps.
pub const NMI_VECTOR: u32 = 0x66;
/// T-states between one fetch and the next while the CPU is halted.
pub const HALT_CYCLES: u32 = 4;

/// One instruction, and when it reaches memory and ports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Timed {
    pub inst: Inst,
    /// For each data access (a load, store or port call), in the order of the
    /// instruction's ops, when its machine cycle starts, in T-states from the
    /// instruction's start. Those that only happen when a condition holds
    /// come last.
    pub accesses: Vec<u32>,
}

/// Whether no INT may be accepted right after `inst`: it sets [`EI_PENDING`].
pub fn holds_interrupts(inst: &Inst) -> bool {
    inst.ops
        .iter()
        .any(|op| matches!(op, Op::Set { reg, .. } if *reg == EI_PENDING))
}

#[derive(Debug, Default, Clone, Copy)]
pub struct Z80;

impl Z80 {
    /// Lift the instruction at `addr`, with the times of its accesses.
    pub fn lift_timed(&self, addr: u32, fetch: &mut dyn FnMut(u32) -> u8) -> Timed {
        lift::lift(addr & 0xFFFF, fetch)
    }

    /// What the CPU does to accept an INT at `pc` in interrupt mode `im` (the
    /// value of [`IM`]), as an instruction to run: it clears both flip-flops,
    /// pushes `pc` and jumps, to `38` in mode 1 and through the table at `I` in
    /// mode 2.
    ///
    /// `data` is the byte the interrupting device puts on the bus, `FF` where
    /// nothing does. Mode 2 takes it as the table address's lower half. Mode 0
    /// runs it as an opcode, which must be a whole instruction by itself: an
    /// `RST` in practice, and `FF` is `RST 38`.
    pub fn interrupt(&self, pc: u32, im: u32, data: u8) -> Timed {
        lift::interrupt(pc & 0xFFFF, im, data)
    }

    /// What the CPU does to accept an NMI at `pc`, as an instruction to run: it
    /// clears [`IFF1`], pushes `pc` and jumps to [`NMI_VECTOR`].
    pub fn nmi(&self, pc: u32) -> Timed {
        lift::nmi(pc & 0xFFFF)
    }
}

impl Isa for Z80 {
    fn registers(&self) -> &'static [RegInfo] {
        REGISTERS
    }

    fn lift(&self, addr: u32, fetch: &mut dyn FnMut(u32) -> u8) -> Inst {
        self.lift_timed(addr, fetch).inst
    }
}

#[cfg(test)]
mod tests;
