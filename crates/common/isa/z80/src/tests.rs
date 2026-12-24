//! What the SingleStepTests sample (`tests/single_step.rs`) doesn't cover:
//! interrupts, and how instructions end.

use super::*;
use hoist_interp::{Bus, Event, Outcome, Registers, Scratch, execute};
use hoist_ir::{Exit, JumpKind};

struct Ram(Vec<u8>);
impl Bus for Ram {
    fn read8(&mut self, a: u32) -> u8 {
        self.0[a as usize]
    }
    fn write8(&mut self, a: u32, v: u8) {
        self.0[a as usize] = v
    }
}

/// A CPU with interrupts on and SP at `D000`, and memory holding `code` at 0.
fn machine(code: &[u8]) -> (Registers, Ram) {
    let mut ram = Ram(vec![0; 0x10000]);
    ram.0[..code.len()].copy_from_slice(code);
    let mut regs = Registers::new(REGISTERS);
    for (r, v) in [(SP, 0xD000), (IFF1, 1), (IFF2, 1), (Q, 1)] {
        regs.set(r, v);
    }
    (regs, ram)
}

fn run(timed: &Timed, regs: &mut Registers, ram: &mut Ram) -> Outcome {
    let out = execute(&timed.inst, regs, ram, &mut Scratch::default());
    Outcome {
        next_pc: out.next_pc & 0xFFFF,
        ..out
    }
}

fn lift(bytes: &[u8]) -> Timed {
    Z80.lift_timed(0, &mut |a| bytes.get(a as usize).copied().unwrap_or(0))
}

#[test]
fn every_opcode_lifts() {
    for prefix in [
        &[][..],
        &[0xCB],
        &[0xED],
        &[0xDD],
        &[0xFD],
        &[0xDD, 0xCB, 5],
        &[0xFD, 0xCB, 5],
    ] {
        for op in 0..=255u8 {
            let mut bytes = prefix.to_vec();
            bytes.extend([op, 0x12, 0x34]);
            let t = lift(&bytes);
            let inst = &t.inst;
            assert!((1..=4).contains(&inst.len), "{bytes:02x?}");
            assert_ne!(inst.exit, Exit::Illegal, "{bytes:02x?}");
            assert!(inst.cycles >= 4, "{bytes:02x?}");
            assert!(t.accesses.is_sorted(), "{bytes:02x?}");
        }
    }
}

#[test]
fn mode_1_interrupt() {
    let (mut regs, mut ram) = machine(&[]);
    regs.set(R, 0x7F);
    let out = run(&Z80.interrupt(0x1234, 1, 0xFF), &mut regs, &mut ram);
    assert_eq!((out.next_pc, out.cycles), (0x38, 13));
    assert_eq!(regs.get(SP), 0xCFFE);
    assert_eq!(ram.0[0xCFFE..0xD000], [0x34, 0x12]);
    for r in [IFF1, IFF2, Q, R] {
        assert_eq!(regs.get(r), 0, "{r:?}");
    }
    assert_eq!(regs.get(WZ), 0x38);
}

#[test]
fn mode_2_interrupt_reads_its_table() {
    let (mut regs, mut ram) = machine(&[]);
    regs.set(I, 0xC1);
    ram.0[0xC1FF..0xC201].copy_from_slice(&[0x78, 0x56]);
    let out = run(&Z80.interrupt(0x1234, 2, 0xFF), &mut regs, &mut ram);
    assert_eq!((out.next_pc, out.cycles), (0x5678, 19));
    assert_eq!(ram.0[0xCFFE..0xD000], [0x34, 0x12]);
}

#[test]
fn mode_0_interrupt_runs_the_devices_opcode() {
    for pc in [0x1234, 0] {
        let (mut regs, mut ram) = machine(&[]);
        let out = run(&Z80.interrupt(pc, 0, 0xEF), &mut regs, &mut ram);
        assert_eq!((out.next_pc, out.cycles), (0x28, 13));
        assert_eq!(ram.0[0xCFFE..0xD000], [pc as u8, (pc >> 8) as u8]);
        assert_eq!(regs.get(IFF1), 0);
        // Anything else that is one byte just runs, and PC stays.
        let out = run(&Z80.interrupt(pc, 0, 0x04), &mut regs, &mut ram);
        assert_eq!((out.next_pc, out.cycles), (pc, 6));
        assert_eq!(regs.get(B), 1);
    }
}

#[test]
fn nmi_keeps_iff2_for_retn() {
    let (mut regs, mut ram) = machine(&[0xED, 0x45]);
    let out = run(&Z80.nmi(0x1234), &mut regs, &mut ram);
    assert_eq!((out.next_pc, out.cycles), (0x66, 11));
    assert_eq!((regs.get(IFF1), regs.get(IFF2)), (0, 1));
    let retn = lift(&[0xED, 0x45]);
    assert!(matches!(
        retn.inst.exit,
        Exit::Jump {
            kind: JumpKind::ReturnFromInterrupt,
            ..
        }
    ));
    let out = run(&retn, &mut regs, &mut ram);
    assert_eq!((out.next_pc, out.cycles), (0x1234, 14));
    assert_eq!((regs.get(IFF1), regs.get(SP)), (1, 0xD000));
}

#[test]
fn ei_and_chained_prefixes_hold_interrupts() {
    for (bytes, holds) in [
        (&[0xFB][..], true),          // ei
        (&[0xDD, 0xFD], true),        // a prefix another replaces
        (&[0xFD, 0xED, 0x5F], true),  // the same
        (&[0xDD, 0x21, 1, 2], false), // ld ix,$0201
        (&[0xF3], false),             // di
        (&[0xED, 0x4D], false),       // reti
    ] {
        let t = lift(bytes);
        assert_eq!(holds_interrupts(&t.inst), holds, "{}", t.inst.asm);
    }
    // The prefix takes its own fetch, and leaves the rest alone.
    let t = lift(&[0xDD, 0xFD, 0x21, 1, 2]);
    assert_eq!((t.inst.len, t.inst.cycles), (1, 4));
}

#[test]
fn halt_stops_after_itself() {
    let (mut regs, mut ram) = machine(&[0x76]);
    let out = run(&lift(&[0x76]), &mut regs, &mut ram);
    assert_eq!((out.next_pc, out.event), (1, Event::Halt));
}

#[test]
fn a_repeating_instruction_is_a_pass_at_a_time() {
    // ldir
    let (mut regs, mut ram) = machine(&[0xED, 0xB0, 7, 8]);
    for (r, v) in [(L, 2), (D, 0xC0), (C, 2)] {
        regs.set(r, v);
    }
    let t = lift(&[0xED, 0xB0]);
    let out = run(&t, &mut regs, &mut ram);
    assert_eq!((out.next_pc, out.cycles), (0, 21));
    let out = run(&t, &mut regs, &mut ram);
    assert_eq!((out.next_pc, out.cycles), (2, 16));
    assert_eq!(ram.0[0xC000..0xC003], [7, 8, 0]);
}

#[test]
fn accesses_follow_the_machine_cycles() {
    let at = |bytes: &[u8]| lift(bytes).accesses;
    assert_eq!(at(&[0xD3, 0xBE]), [7]); // out ($be),a
    assert_eq!(at(&[0xED, 0xA3]), [9, 12]); // outi
    assert_eq!(at(&[0x34]), [4, 8]); // inc (hl)
    assert_eq!(at(&[0xDD, 0x36, 5, 1]), [16]); // ld (ix+5),1
    assert_eq!(at(&[0xC5]), [5, 8]); // push bc
    // A call not taken makes none of its accesses.
    let call = lift(&[0xC4, 0, 0]);
    assert_eq!((call.accesses, call.inst.cycles), (vec![11, 14], 10));
}
