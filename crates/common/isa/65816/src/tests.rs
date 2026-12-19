use super::*;
use hoist_interp::{Bus, Event, Registers, Scratch, execute};
use hoist_ir::{Exit, JumpKind};

struct Ram(Vec<u8>);
impl Bus for Ram {
    fn read8(&mut self, a: u32) -> u8 {
        self.0[a as usize & 0xFF_FFFF]
    }
    fn write8(&mut self, a: u32, v: u8) {
        self.0[a as usize & 0xFF_FFFF] = v
    }
}

const START: u32 = 0x80_8000;

/// Run `code` placed at `80:8000` until the PC leaves it, following the
/// mode flags. Returns the registers, memory and internal cycles.
fn run(code: &[u8], setup: &[(Reg, u32)]) -> (Registers, Ram, u32) {
    let mut ram = Ram(vec![0; 1 << 24]);
    ram.0[START as usize..START as usize + code.len()].copy_from_slice(code);
    let mut regs = Registers::new(REGISTERS);
    regs.set(S, 0x1FF);
    for r in [FM, FX, FE] {
        regs.set(r, 1);
    }
    for &(r, v) in setup {
        regs.set(r, v);
    }
    let (mut pc, mut cycles) = (START, 0);
    let mut scratch = Scratch::default();
    while (START..START + code.len() as u32).contains(&pc) {
        let mode = Mode::of(&|r| regs.get(r));
        let inst = W65816 { mode }.lift(pc, &mut |a| ram.0[a as usize]);
        let out = execute(&inst, &mut regs, &mut ram, &mut scratch);
        assert_eq!(out.event, Event::None, "{}", inst.asm);
        cycles += out.cycles + regs.get(EXTRA);
        regs.set(EXTRA, 0);
        pc = out.next_pc;
    }
    (regs, ram, cycles)
}

const NATIVE: [(Reg, u32); 1] = [(FE, 0)];

fn lift_one(bytes: &[u8], mode: Mode) -> Inst {
    W65816 { mode }.lift(START, &mut |a| {
        bytes.get((a - START) as usize).copied().unwrap_or(0)
    })
}

#[test]
fn immediates_follow_the_mode() {
    let m8 = Mode::from_bits(3);
    let m16 = Mode::from_bits(2);
    let x16 = Mode::from_bits(1);
    assert_eq!(lift_one(&[0xA9, 0x34, 0x12], m8).len, 2);
    assert_eq!(lift_one(&[0xA9, 0x34, 0x12], m16).len, 3);
    assert_eq!(lift_one(&[0xA2, 0x34, 0x12], m16).len, 2);
    assert_eq!(lift_one(&[0xA2, 0x34, 0x12], x16).len, 3);
    assert_eq!(lift_one(&[0xA9, 0x34, 0x12], m16).asm, "lda #$1234");
    // REP and SEP always take one byte.
    assert_eq!(lift_one(&[0xC2, 0x30, 0x00], m16).len, 2);
}

#[test]
fn every_opcode_lifts() {
    for mode in Mode::ALL {
        for op in 0..=255u8 {
            let inst = lift_one(&[op, 0x12, 0x34, 0x56], mode);
            assert!((1..=4).contains(&inst.len), "{op:02x}");
            assert_ne!(inst.exit, Exit::Illegal, "{op:02x}");
        }
    }
}

#[test]
fn widths_change_mid_program() {
    // rep #$30 ; lda #$1234 ; tax ; sep #$10 ; inx
    let code = [0xC2, 0x30, 0xA9, 0x34, 0x12, 0xAA, 0xE2, 0x10, 0xE8];
    let (r, _, _) = run(&code, &NATIVE);
    assert_eq!(r.get(A), 0x1234);
    // Setting X dropped the index registers' high bytes.
    assert_eq!(r.get(X), 0x35);
    assert_eq!((r.get(FM), r.get(FX)), (0, 1));
}

#[test]
fn eight_bit_accumulator_keeps_b() {
    // lda #$7f ; adc #$01 with B = $12
    let (r, _, _) = run(&[0xA9, 0x7F, 0x69, 0x01], &[(FE, 0), (A, 0x1200)]);
    assert_eq!(r.get(A), 0x1280);
    assert_eq!((r.get(FV), r.get(FN), r.get(FC), r.get(FZ)), (1, 1, 0, 0));
    // xba swaps the halves and sets the flags from the new low byte.
    let (r, _, _) = run(&[0xEB], &[(FE, 0), (A, 0x8001)]);
    assert_eq!((r.get(A), r.get(FN)), (0x0180, 1));
}

#[test]
fn sixteen_bit_arithmetic() {
    // rep #$20 ; clc ; lda #$ffff ; adc #$0001
    let (r, _, _) = run(
        &[0xC2, 0x20, 0x18, 0xA9, 0xFF, 0xFF, 0x69, 0x01, 0x00],
        &NATIVE,
    );
    assert_eq!((r.get(A), r.get(FC), r.get(FZ), r.get(FV)), (0, 1, 1, 0));
    // rep #$20 ; sec ; lda #$8000 ; sbc #$0001 overflows
    let (r, _, _) = run(
        &[0xC2, 0x20, 0x38, 0xA9, 0x00, 0x80, 0xE9, 0x01, 0x00],
        &NATIVE,
    );
    assert_eq!((r.get(A), r.get(FC), r.get(FV)), (0x7FFF, 1, 1));
    // rep #$20 ; lda #$1234 ; cmp #$1235
    let (r, _, _) = run(&[0xC2, 0x20, 0xA9, 0x34, 0x12, 0xC9, 0x35, 0x12], &NATIVE);
    assert_eq!((r.get(FC), r.get(FN), r.get(FZ)), (0, 1, 0));
}

#[test]
fn decimal_arithmetic() {
    // sed ; clc ; lda #$19 ; adc #$28 = $47
    let (r, _, _) = run(&[0xF8, 0x18, 0xA9, 0x19, 0x69, 0x28], &NATIVE);
    assert_eq!((r.get(A), r.get(FC)), (0x47, 0));
    // sed ; sec ; lda #$99 ; adc #$01 = $01 with carry
    let (r, _, _) = run(&[0xF8, 0x38, 0xA9, 0x99, 0x69, 0x01], &NATIVE);
    assert_eq!((r.get(A), r.get(FC)), (0x01, 1));
    // sed ; sec ; lda #$42 ; sbc #$13 = $29
    let (r, _, _) = run(&[0xF8, 0x38, 0xA9, 0x42, 0xE9, 0x13], &NATIVE);
    assert_eq!((r.get(A), r.get(FC)), (0x29, 1));
    // sed ; sec ; lda #$10 ; sbc #$20 = $90 with borrow
    let (r, _, _) = run(&[0xF8, 0x38, 0xA9, 0x10, 0xE9, 0x20], &NATIVE);
    assert_eq!((r.get(A), r.get(FC)), (0x90, 0));
    // rep #$20 ; sed ; clc ; lda #$1999 ; adc #$0001 = $2000
    let code = [0xC2, 0x20, 0xF8, 0x18, 0xA9, 0x99, 0x19, 0x69, 0x01, 0x00];
    let (r, _, _) = run(&code, &NATIVE);
    assert_eq!((r.get(A), r.get(FC)), (0x2000, 0));
    // rep #$20 ; sed ; sec ; lda #$1000 ; sbc #$0001 = $0999
    let code = [0xC2, 0x20, 0xF8, 0x38, 0xA9, 0x00, 0x10, 0xE9, 0x01, 0x00];
    let (r, _, _) = run(&code, &NATIVE);
    assert_eq!((r.get(A), r.get(FC)), (0x0999, 1));
}

#[test]
fn addressing_reaches_the_right_bytes() {
    let mut code = vec![];
    // lda $7e1234 (long) ; sta $10 (direct, D = $0300) ; lda ($10),y
    code.extend([0xAF, 0x34, 0x12, 0x7E, 0x85, 0x10, 0xB1, 0x10]);
    let mut ram = Ram(vec![0; 1 << 24]);
    ram.0[START as usize..START as usize + code.len()].copy_from_slice(&code);
    ram.0[0x7E_1234] = 0x40;
    ram.0[0x0311] = 0x20; // pointer $2040 with the low byte stored above
    ram.0[0x12_2045] = 0x99; // in the data bank, plus Y
    let mut regs = Registers::new(REGISTERS);
    for (r, v) in [
        (FM, 1),
        (FX, 1),
        (D, 0x300),
        (DBR, 0x12),
        (Y, 5),
        (S, 0x1FF),
    ] {
        regs.set(r, v);
    }
    let mut pc = START;
    let mut scratch = Scratch::default();
    while pc < START + code.len() as u32 {
        let mode = Mode::of(&|r| regs.get(r));
        let inst = W65816 { mode }.lift(pc, &mut |a| ram.0[a as usize]);
        pc = execute(&inst, &mut regs, &mut ram, &mut scratch).next_pc;
    }
    assert_eq!(ram.0[0x0310], 0x40);
    assert_eq!(regs.get(A), 0x99);
}

#[test]
fn stack_relative_and_long_calls() {
    // jsl $808010 pushes K then the address of its last byte.
    let inst = lift_one(&[0x22, 0x10, 0x80, 0x80], Mode::from_bits(3));
    assert!(matches!(
        inst.exit,
        Exit::Jump {
            kind: JumpKind::Call { ret: 0x80_8004 },
            ..
        }
    ));
    let (r, ram, _) = run(&[0x22, 0x10, 0x90, 0x80], &NATIVE);
    assert_eq!(r.get(S), 0x1FC);
    assert_eq!(ram.0[0x1FD..0x200], [0x03, 0x80, 0x80]);
    // pea $1234 ; lda $01,s ; rep #$20 ; lda $01,s
    let (r, _, _) = run(
        &[0xF4, 0x34, 0x12, 0xA3, 0x01, 0xC2, 0x20, 0xA3, 0x01],
        &NATIVE,
    );
    assert_eq!(r.get(A), 0x1234);
}

#[test]
fn block_move_copies_and_repeats() {
    // mvn $7e,$7f copies C + 1 bytes from bank $7e to bank $7f.
    let mut ram = Ram(vec![0; 1 << 24]);
    ram.0[START as usize..START as usize + 3].copy_from_slice(&[0x54, 0x7F, 0x7E]);
    ram.0[0x7E_1000..0x7E_1003].copy_from_slice(&[1, 2, 3]);
    let mut regs = Registers::new(REGISTERS);
    for (r, v) in [(FM, 1), (A, 2), (X, 0x1000), (Y, 0x2000)] {
        regs.set(r, v);
    }
    let (mut pc, mut passes) = (START, 0);
    let mut scratch = Scratch::default();
    while pc == START {
        let inst = W65816 {
            mode: Mode::from_bits(1),
        }
        .lift(pc, &mut |a| ram.0[a as usize]);
        pc = execute(&inst, &mut regs, &mut ram, &mut scratch).next_pc;
        passes += 1;
    }
    assert_eq!(passes, 3);
    assert_eq!(ram.0[0x7F_2000..0x7F_2003], [1, 2, 3]);
    assert_eq!(
        (regs.get(A), regs.get(X), regs.get(DBR)),
        (0xFFFF, 0x1003, 0x7F)
    );
}

#[test]
fn emulation_mode_and_xce() {
    // In emulation mode the stack stays in page 1 and php pushes B.
    let (r, ram, _) = run(&[0x08], &[(S, 0x100), (FC, 1)]);
    assert_eq!(r.get(S), 0x1FF);
    assert_eq!(ram.0[0x100], 0x31);
    // clc ; xce enters native mode with M and X still set, C = old E.
    let (r, _, _) = run(&[0x18, 0xFB], &[]);
    assert_eq!((r.get(FE), r.get(FC), r.get(FM), r.get(FX)), (0, 1, 1, 1));
    // rep #$30 does nothing to M and X in emulation mode.
    let (r, _, _) = run(&[0xC2, 0x30], &[]);
    assert_eq!((r.get(FM), r.get(FX)), (1, 1));
}

#[test]
fn internal_cycles() {
    let internal = |bytes: &[u8], bits| lift_one(bytes, Mode::from_bits(bits)).cycles;
    assert_eq!(internal(&[0xEA], 3), 1); // nop
    assert_eq!(internal(&[0xA9, 0], 3), 0); // lda #
    assert_eq!(internal(&[0xB5, 0], 3), 1); // lda dp,x
    assert_eq!(internal(&[0x9D, 0, 0], 3), 1); // sta abs,x
    assert_eq!(internal(&[0xBD, 0, 0], 3), 0); // lda abs,x with an 8-bit index
    assert_eq!(internal(&[0xBD, 0, 0], 1), 1); // and with a 16-bit one
    assert_eq!(internal(&[0xFE, 0, 0], 3), 2); // inc abs,x
    assert_eq!(internal(&[0x60], 3), 3); // rts
    assert_eq!(internal(&[0x6B], 3), 2); // rtl
    assert_eq!(internal(&[0x22, 0, 0, 0], 3), 1); // jsl
    // An 8-bit index crossing a page, and an unaligned direct page, cost a cycle each.
    let (_, _, c) = run(&[0xA2, 0x01, 0xBD, 0xFF, 0x12], &NATIVE);
    assert_eq!(c, 1);
    let (_, _, c) = run(&[0xA5, 0x10], &[(FE, 0), (D, 0x101)]);
    assert_eq!(c, 1);
}
