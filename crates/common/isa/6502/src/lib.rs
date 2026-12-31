//! The MOS 6502 as used in the NES (Ricoh 2A03: no decimal mode), described
//! in hoist IR.
//!
//! [`Mos6502::lift`] turns one instruction into IR. Cycle counts are CPU
//! cycles. Flags are separate 1-bit registers, like the SM83's, and P is
//! only assembled for `PHP` / `BRK` and split again by `PLP` / `RTI`.
//!
//! Timing that depends on data: reads through `abs,X`, `abs,Y` and `(zp),Y`
//! take one more cycle when the index carries into the next page. The lifter
//! puts that cycle in [`EXTRA`]; the console's runtime adds it to the instruction's
//! cost and clears it. (Branch costs are known when lifting: taken branches
//! use the exit's `taken_cycles`.)
//!
//! Interrupts (NMI, IRQ) and the delayed effect of `CLI` / `SEI` / `PLP` on
//! IRQs are the console runtime's job.

mod lift;

use hoist_ir::{Inst, Isa, Reg, RegInfo};

pub use lift::{fixed_len, is_official};

pub const A: Reg = Reg(0);
pub const X: Reg = Reg(1);
pub const Y: Reg = Reg(2);
/// Stack pointer (the stack is page 1: `0x0100 | S`).
pub const S: Reg = Reg(3);
pub const FC: Reg = Reg(4);
pub const FZ: Reg = Reg(5);
/// Interrupt disable.
pub const FI: Reg = Reg(6);
/// Decimal flag: kept, but the 2A03 does no decimal arithmetic.
pub const FD: Reg = Reg(7);
pub const FV: Reg = Reg(8);
pub const FN: Reg = Reg(9);
/// Extra cycles taken by the last instruction (page crossing); see the module docs.
pub const EXTRA: Reg = Reg(10);

pub const REGISTERS: &[RegInfo] = &[
    RegInfo { bits: 8 }, // a
    RegInfo { bits: 8 }, // x
    RegInfo { bits: 8 }, // y
    RegInfo { bits: 8 }, // s
    RegInfo { bits: 1 }, // fc
    RegInfo { bits: 1 }, // fz
    RegInfo { bits: 1 }, // fi
    RegInfo { bits: 1 }, // fd
    RegInfo { bits: 1 }, // fv
    RegInfo { bits: 1 }, // fn
    RegInfo { bits: 8 }, // extra
];

pub const NMI_VECTOR: u16 = 0xFFFA;
pub const RESET_VECTOR: u16 = 0xFFFC;
pub const IRQ_VECTOR: u16 = 0xFFFE;
/// Cycles to take an interrupt (push PC and P, read the vector).
pub const INTERRUPT_CYCLES: u32 = 7;

#[derive(Debug, Default, Clone, Copy)]
pub struct Mos6502;

impl Isa for Mos6502 {
    fn registers(&self) -> &'static [RegInfo] {
        REGISTERS
    }

    fn lift(&self, addr: u32, fetch: &mut dyn FnMut(u32) -> u8) -> Inst {
        lift::lift(addr & 0xFFFF, fetch, false)
    }
}

/// Lift for code in RAM that may patch its own operands: immediates and data
/// addresses are read from the instruction's bytes when it runs. Only the
/// first [`fixed_len`] bytes are compiled in and need guarding.
pub fn lift_live(addr: u32, fetch: &mut dyn FnMut(u32) -> u8) -> Inst {
    lift::lift(addr & 0xFFFF, fetch, true)
}

/// Pack flags into P (`NV1BDIZC`) as an interrupt pushes it, with B clear.
/// (`PHP` and `BRK` push it with B set; the lifter builds that itself.)
pub fn pack_p(c: u32, z: u32, i: u32, d: u32, v: u32, n: u32) -> u8 {
    (n << 7 | v << 6 | 1 << 5 | d << 3 | i << 2 | z << 1 | c) as u8
}

#[cfg(test)]
mod tests {
    use super::*;
    use hoist_interp::{Bus, Registers, Scratch, execute};
    use hoist_ir::Exit;

    struct Ram(Vec<u8>);
    impl Bus for Ram {
        fn read8(&mut self, a: u32) -> u8 {
            self.0[a as usize & 0xFFFF]
        }
        fn write8(&mut self, a: u32, v: u8) {
            self.0[a as usize & 0xFFFF] = v
        }
    }

    /// Run `code` placed at 0x8000 until PC leaves it; returns registers, RAM and cycles.
    fn run(code: &[u8], setup: &[(Reg, u32)]) -> (Registers, Ram, u32) {
        let mut ram = Ram(vec![0; 0x10000]);
        ram.0[0x8000..0x8000 + code.len()].copy_from_slice(code);
        let mut regs = Registers::new(REGISTERS);
        regs.set(S, 0xFD);
        for &(r, v) in setup {
            regs.set(r, v);
        }
        let (mut pc, mut cycles) = (0x8000u32, 0);
        let mut scratch = Scratch::default();
        while (0x8000..0x8000 + code.len() as u32).contains(&pc) {
            let mut fetch = |a: u32| ram.0[a as usize & 0xFFFF];
            let inst = Mos6502.lift(pc, &mut fetch);
            let out = execute(&inst, &mut regs, &mut ram, &mut scratch);
            cycles += out.cycles + regs.get(EXTRA);
            regs.set(EXTRA, 0);
            pc = out.next_pc;
        }
        (regs, ram, cycles)
    }

    #[test]
    fn opcodes_that_always_do_the_same_lift() {
        let (mut official, mut others) = (0, 0);
        for op in 0..=255u8 {
            let bytes = [op, 0x34, 0x12];
            let mut fetch = |a: u32| bytes.get(a as usize).copied().unwrap_or(0);
            let inst = Mos6502.lift(0, &mut fetch);
            assert!((1..=3).contains(&inst.len), "{op:02x}");
            if inst.exit != Exit::Illegal {
                official += is_official(op) as u32;
                others += !is_official(op) as u32;
            }
        }
        assert_eq!((official, others), (151, 86));
    }

    #[test]
    fn adc_sets_overflow_and_carry() {
        // lda #$50 ; adc #$50  => $a0, V set, C clear
        let (r, _, _) = run(&[0xA9, 0x50, 0x69, 0x50], &[]);
        assert_eq!((r.get(A), r.get(FV), r.get(FC), r.get(FN)), (0xA0, 1, 0, 1));
        // sec ; lda #$50 ; sbc #$f0  => $60, C clear (borrow), V clear
        let (r, _, _) = run(&[0x38, 0xA9, 0x50, 0xE9, 0xF0], &[]);
        assert_eq!((r.get(A), r.get(FV), r.get(FC)), (0x60, 0, 0));
    }

    /// Those nestest doesn't have.
    #[test]
    fn unofficial_mixtures() {
        let p = |r: &Registers| [FN, FV, FZ, FC].map(|f| r.get(f));
        for (code, a, c, result, flags) in [
            // anc: N goes to C too
            ([0x0B, 0xF0], 0x8F, 0, 0x80, [1, 0, 0, 1]),
            ([0x2B, 0x0F], 0xF0, 1, 0x00, [0, 0, 1, 0]),
            // alr: and, then lsr
            ([0x4B, 0x0F], 0xF7, 0, 0x03, [0, 0, 0, 1]),
            ([0x4B, 0xF0], 0x8F, 1, 0x40, [0, 0, 0, 0]),
            // arr: and, then ror, with C from bit 6, and V if bit 5 isn't it
            ([0x6B, 0xFF], 0x80, 0, 0x40, [0, 1, 0, 1]),
            ([0x6B, 0xFF], 0xC0, 1, 0xE0, [1, 0, 0, 1]),
            ([0x6B, 0x7F], 0xC0, 0, 0x20, [0, 1, 0, 0]),
            ([0x6B, 0x01], 0x01, 0, 0x00, [0, 0, 1, 0]),
        ] {
            let (r, _, cycles) = run(&code, &[(A, a), (FC, c)]);
            let case = format!("{code:02x?} of {a:02x}, carry {c}");
            assert_eq!((r.get(A), p(&r), cycles), (result, flags, 2), "{case}");
        }
        // axs: A and X, less the operand, whatever C is
        for (a, x, less, result, flags) in [
            (0xF3, 0x3F, 0x03, 0x30, [0, 0, 0, 1]),
            (0x0F, 0xF1, 0x01, 0x00, [0, 0, 1, 1]),
            (0x01, 0xFF, 0x02, 0xFF, [1, 0, 0, 0]),
        ] {
            for c in [0, 1] {
                let (r, _, cycles) = run(&[0xCB, less], &[(A, a), (X, x), (FC, c)]);
                assert_eq!((r.get(A), r.get(X), cycles), (a, result, 2));
                assert_eq!(p(&r), flags, "{a:02x} {x:02x} {less:02x}");
            }
        }
        // las $80ff,y, which reads its own first byte, and S with it
        let (r, _, cycles) = run(&[0xBB, 0xFF, 0x7F], &[(Y, 1), (S, 0x9D)]);
        assert_eq!([A, X, S].map(|x| r.get(x)), [0x99; 3]);
        assert_eq!((p(&r), cycles), ([1, 0, 0, 0], 5));
    }

    #[test]
    fn page_crossing_costs_a_cycle() {
        // ldx #$01 ; lda $12ff,x  => 2 + 5
        let (_, _, c) = run(&[0xA2, 0x01, 0xBD, 0xFF, 0x12], &[]);
        assert_eq!(c, 7);
        // ldx #$01 ; lda $1200,x  => 2 + 4
        let (_, _, c) = run(&[0xA2, 0x01, 0xBD, 0x00, 0x12], &[]);
        assert_eq!(c, 6);
    }

    #[test]
    fn jsr_and_stack() {
        // jsr pushes the address of its last byte; php pushes B and bit 5.
        let (r, ram, _) = run(&[0x08], &[(FC, 1)]);
        assert_eq!(r.get(S), 0xFC);
        assert_eq!(ram.0[0x1FD], 0x31);
        let mut fetch = |a: u32| [0x20u8, 0x00, 0x90][(a - 0x8000) as usize];
        let inst = Mos6502.lift(0x8000, &mut fetch);
        assert!(matches!(
            inst.exit,
            Exit::Jump {
                kind: hoist_ir::JumpKind::Call { ret: 0x8003 },
                ..
            }
        ));
    }

    #[test]
    fn indirect_jump_wraps_within_page() {
        let mut ram = Ram(vec![0; 0x10000]);
        ram.0[0x02FF] = 0x34;
        ram.0[0x0200] = 0x12; // high byte comes from $0200, not $0300
        ram.0[0x0300] = 0x99;
        let code = [0x6Cu8, 0xFF, 0x02];
        let mut fetch = |a: u32| code[(a - 0x8000) as usize];
        let inst = Mos6502.lift(0x8000, &mut fetch);
        let mut regs = Registers::new(REGISTERS);
        let out = execute(&inst, &mut regs, &mut ram, &mut Scratch::default());
        assert_eq!(out.next_pc, 0x1234);
    }
}
