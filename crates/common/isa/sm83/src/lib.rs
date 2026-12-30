//! The Sharp SM83, the Game Boy and Game Boy Color CPU, described in hoist IR.
//!
//! [`Sm83::lift`] turns one instruction into IR. Cycle counts are in T-cycles
//! (4 per machine cycle). Flags are kept as four 1-bit registers rather than
//! packed into F, so later passes can drop flag work that nothing reads; F is
//! only assembled for `PUSH AF` and split again by `POP AF`.
//!
//! Interrupt dispatch, HALT wake-up and the one-instruction delay of `EI` are
//! the console runtime's job (they depend on I/O registers), so the lifter only
//! records them in [`IME`] / [`IME_PENDING`] and the `Halt` / `Stop` exits.

mod lift;

use hoist_ir::{Exit, Inst, Isa, JumpKind, Op, Reg, RegInfo};

pub const A: Reg = Reg(0);
pub const B: Reg = Reg(1);
pub const C: Reg = Reg(2);
pub const D: Reg = Reg(3);
pub const E: Reg = Reg(4);
pub const H: Reg = Reg(5);
pub const L: Reg = Reg(6);
pub const SP: Reg = Reg(7);
/// Zero flag.
pub const FZ: Reg = Reg(8);
/// Subtract flag.
pub const FN: Reg = Reg(9);
/// Half-carry flag.
pub const FH: Reg = Reg(10);
/// Carry flag.
pub const FC: Reg = Reg(11);
/// Interrupt master enable.
pub const IME: Reg = Reg(12);
/// Set by `EI`; the console's runtime promotes it to [`IME`] after the next instruction.
pub const IME_PENDING: Reg = Reg(13);

pub const REGISTERS: &[RegInfo] = &[
    RegInfo { bits: 8 },  // a
    RegInfo { bits: 8 },  // b
    RegInfo { bits: 8 },  // c
    RegInfo { bits: 8 },  // d
    RegInfo { bits: 8 },  // e
    RegInfo { bits: 8 },  // h
    RegInfo { bits: 8 },  // l
    RegInfo { bits: 16 }, // sp
    RegInfo { bits: 1 },  // fz
    RegInfo { bits: 1 },  // fn
    RegInfo { bits: 1 },  // fh
    RegInfo { bits: 1 },  // fc
    RegInfo { bits: 1 },  // ime
    RegInfo { bits: 1 },  // ime_pending
];

/// Where interrupt `n` (0 V-blank, 1 STAT, 2 timer, 3 serial, 4 joypad) jumps.
pub const fn interrupt_vector(n: u16) -> u16 {
    0x40 + 8 * n
}

/// Interrupt dispatch cost in T-cycles (5 machine cycles).
pub const INTERRUPT_CYCLES: u32 = 20;

/// When an instruction's first data access (a load or store op) happens,
/// in T-cycles from its start. Each machine cycle does one memory access:
/// the opcode and operand bytes are fetched first, then the data accesses
/// follow one per machine cycle, in the order of the instruction's ops.
/// Pushes (`PUSH`, `CALL`, `RST`) and a taken `RET cc` spend a machine
/// cycle on their own before the stack.
pub fn first_access(inst: &Inst) -> u32 {
    let waits = match inst.exit {
        Exit::Branch { kind, .. } => matches!(kind, JumpKind::Call { .. } | JumpKind::Return),
        Exit::Jump { kind, .. } => matches!(kind, JumpKind::Call { .. }),
        // `PUSH` alone stores and then moves SP.
        _ => {
            matches!(inst.ops.last(), Some(Op::Set { reg: SP, .. }))
                && inst.ops.iter().any(|op| matches!(op, Op::Store { .. }))
        }
    };
    4 * (inst.len + waits as u32)
}

/// T-cycles between one data access and the next.
pub const ACCESS_CYCLES: u32 = 4;

#[derive(Debug, Default, Clone, Copy)]
pub struct Sm83;

impl Isa for Sm83 {
    fn registers(&self) -> &'static [RegInfo] {
        REGISTERS
    }

    fn lift(&self, addr: u32, fetch: &mut dyn FnMut(u32) -> u8) -> Inst {
        lift::lift(addr & 0xFFFF, fetch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hoist_interp::{Bus, Registers, Scratch, execute};

    struct Ram(Vec<u8>);
    impl Bus for Ram {
        fn read8(&mut self, a: u32) -> u8 {
            self.0[a as usize & 0xFFFF]
        }
        fn write8(&mut self, a: u32, v: u8) {
            self.0[a as usize & 0xFFFF] = v
        }
    }

    fn run(code: &[u8], setup: &[(Reg, u32)]) -> (Registers, Ram) {
        let mut ram = Ram(vec![0; 0x10000]);
        ram.0[..code.len()].copy_from_slice(code);
        let mut regs = Registers::new(REGISTERS);
        for &(r, v) in setup {
            regs.set(r, v);
        }
        let mut pc = 0;
        let mut scratch = Scratch::default();
        while (pc as usize) < code.len() {
            let mut fetch = |a: u32| ram.0[a as usize & 0xFFFF];
            let inst = Sm83.lift(pc, &mut fetch);
            pc = execute(&inst, &mut regs, &mut ram, &mut scratch).next_pc;
        }
        (regs, ram)
    }

    #[test]
    fn every_opcode_lifts() {
        for op in 0..=255u8 {
            for cb in [0u8, 0x46, 0xFF] {
                let bytes = [op, cb, 0x12];
                let mut fetch = |a: u32| bytes.get(a as usize).copied().unwrap_or(0);
                let inst = Sm83.lift(0, &mut fetch);
                assert!(inst.len >= 1 && inst.len <= 3, "{op:02x}: len {}", inst.len);
                let illegal = [
                    0xD3, 0xDB, 0xDD, 0xE3, 0xE4, 0xEB, 0xEC, 0xED, 0xF4, 0xFC, 0xFD,
                ];
                assert_eq!(
                    inst.exit == Exit::Illegal,
                    illegal.contains(&op),
                    "{op:02x}"
                );
            }
        }
    }

    #[test]
    fn pushes_and_conditional_returns_wait() {
        for op in 0..=255u8 {
            let inst = Sm83.lift(0, &mut |a| if a == 0 { op } else { 0 });
            let waits = matches!(
                op,
                0xC0 | 0xC8 | 0xD0 | 0xD8 // ret cc
                    | 0xC4 | 0xCC | 0xD4 | 0xDC | 0xCD // call
                    | 0xC5 | 0xD5 | 0xE5 | 0xF5 // push
            ) || op & 0xC7 == 0xC7; // rst
            assert_eq!(first_access(&inst) == 4 * inst.len + 4, waits, "{op:02x}");
        }
    }

    #[test]
    fn daa_after_bcd_add() {
        // ld a,$45 ; add a,$38 ; daa  =>  a = $83
        let (r, _) = run(&[0x3E, 0x45, 0xC6, 0x38, 0x27], &[]);
        assert_eq!(r.get(A), 0x83);
        assert_eq!(r.get(FC), 0);
    }

    #[test]
    fn push_pop_af_masks_low_nibble() {
        // ld sp,$d000 ; ld bc,$12ff ; push bc ; pop af
        let (r, _) = run(&[0x31, 0x00, 0xD0, 0x01, 0xFF, 0x12, 0xC5, 0xF1], &[]);
        assert_eq!(r.get(A), 0x12);
        assert_eq!((r.get(FZ), r.get(FN), r.get(FH), r.get(FC)), (1, 1, 1, 1));
    }

    #[test]
    fn conditional_call_only_pushes_when_taken() {
        // call nz,$1234 with Z set: no push, SP unchanged.
        let (r, _) = run(&[0xC4, 0x34, 0x12], &[(SP, 0xD000), (FZ, 1)]);
        assert_eq!(r.get(SP), 0xD000);
    }
}
