use super::*;
use hoist_interp::{Bus, Event, Registers, Scratch, execute};
use hoist_ir::{Exit, JumpKind, Size};

/// 64 KiB of big-endian memory at address 0 (and its mirrors), and stand-in
/// coprocessors that keep their registers.
struct Mem {
    bytes: Vec<u8>,
    cop0: [u64; 32],
    fpr: [u64; 32],
    condition: u32,
    fpu_ops: Vec<u32>,
    erets: usize,
}

impl Bus for Mem {
    fn read8(&mut self, a: u32) -> u8 {
        self.bytes[(a & 0xFFFF) as usize]
    }
    fn write8(&mut self, a: u32, v: u8) {
        self.bytes[(a & 0xFFFF) as usize] = v;
    }
    fn read(&mut self, a: u32, size: Size) -> u32 {
        (0..size.bytes()).fold(0, |v, i| v << 8 | self.read8(a + i) as u32)
    }
    fn write(&mut self, a: u32, size: Size, v: u32) {
        let n = size.bytes();
        for i in 0..n {
            self.write8(a + i, (v >> (8 * (n - 1 - i))) as u8);
        }
    }
    fn read64(&mut self, a: u32) -> u64 {
        (self.read(a, Size::Word) as u64) << 32 | self.read(a + 4, Size::Word) as u64
    }
    fn write64(&mut self, a: u32, v: u64) {
        self.write(a, Size::Word, (v >> 32) as u32);
        self.write(a + 4, Size::Word, v as u32);
    }
    fn call(&mut self, func: u16, args: &[u32]) -> u32 {
        let wide = |lo: u32, hi: u32| (hi as u64) << 32 | lo as u64;
        match func {
            COP0_READ => self.cop0[args[0] as usize] as u32,
            COP0_READ_HI => (self.cop0[args[0] as usize] >> 32) as u32,
            COP0_WRITE => {
                self.cop0[args[0] as usize] = wide(args[1], args[2]);
                0
            }
            EXCEPTION => {
                self.cop0[cop0::EPC as usize] = args[1] as i32 as u64;
                self.cop0[cop0::CAUSE as usize] = (args[0] << 2) as u64;
                0x8000_0180
            }
            ERET => {
                self.erets += 1;
                self.cop0[cop0::EPC as usize] as u32
            }
            FPU_READ => self.fpr[args[0] as usize] as u32,
            FPU_READ_HI => (self.fpr[args[0] as usize] >> 32) as u32,
            FPU_WRITE => {
                self.fpr[args[0] as usize] = args[1] as u64;
                0
            }
            FPU_WRITE64 => {
                self.fpr[args[0] as usize] = wide(args[1], args[2]);
                0
            }
            FPU_CONDITION => self.condition,
            FPU_OP => {
                self.fpu_ops.push(args[0]);
                0
            }
            _ => panic!("{func}"),
        }
    }
}

struct Cpu {
    mem: Mem,
    regs: Registers,
    pc: u32,
}

impl Cpu {
    fn new(code: &[u32]) -> Cpu {
        let mut bytes = vec![0; 0x10000];
        for (i, w) in code.iter().enumerate() {
            bytes[i * 4..i * 4 + 4].copy_from_slice(&w.to_be_bytes());
        }
        Cpu {
            mem: Mem {
                bytes,
                cop0: [0; 32],
                fpr: [0; 32],
                condition: 0,
                fpu_ops: Vec::new(),
                erets: 0,
            },
            regs: Registers::new(REGISTERS),
            pc: 0,
        }
    }

    fn reg(&self, n: u32) -> u64 {
        self.regs.get64(gpr(n))
    }

    fn set(&mut self, n: u32, v: u64) {
        self.regs.set64(gpr(n), v);
    }

    /// Run `n` instructions (a branch and its delay slot count as one).
    fn run(&mut self, n: usize) {
        for _ in 0..n {
            let mem = &self.mem.bytes;
            let inst = lift(self.pc, &mut |a| mem[(a & 0xFFFF) as usize]);
            let out = execute(
                &inst,
                &mut self.regs,
                &mut self.mem,
                &mut Scratch::default(),
            );
            assert_eq!(out.event, Event::None, "{}", inst.asm);
            self.pc = out.next_pc;
        }
    }
}

/// Run `code` from address 0 with registers `init`, one instruction per word.
fn run(code: &[u32], init: &[(u32, u64)]) -> Cpu {
    run_n(code, init, code.len())
}

/// Run the first `n` instructions of `code` (a branch and its delay slot count as one).
fn run_n(code: &[u32], init: &[(u32, u64)], n: usize) -> Cpu {
    let mut cpu = Cpu::new(code);
    for &(r, v) in init {
        cpu.set(r, v);
    }
    cpu.run(n);
    cpu
}

// Encoders for the tests.
const fn r(funct: u32, rs: u32, rt: u32, rd: u32, sa: u32) -> u32 {
    rs << 21 | rt << 16 | rd << 11 | sa << 6 | funct
}
const fn i(op: u32, rs: u32, rt: u32, imm: u16) -> u32 {
    op << 26 | rs << 21 | rt << 16 | imm as u32
}

const NEG: u64 = 0xFFFF_FFFF_8000_0000;

#[test]
fn word_ops_sign_extend() {
    // addu, addiu, subu, sll, lui
    let cpu = run(
        &[
            r(0x21, 1, 2, 3, 0),
            i(0x09, 1, 4, 0x7FFF),
            r(0x23, 0, 1, 5, 0),
            r(0x00, 0, 2, 6, 4),
            i(0x0F, 0, 7, 0x8000),
        ],
        &[(1, 0x7FFF_FFFF), (2, 1)],
    );
    assert_eq!(cpu.reg(3), NEG);
    assert_eq!(cpu.reg(4), 0xFFFF_FFFF_8000_7FFE);
    assert_eq!(cpu.reg(5), 0xFFFF_FFFF_8000_0001);
    assert_eq!(cpu.reg(6), 16);
    assert_eq!(cpu.reg(7), NEG);
}

#[test]
fn word_ops_ignore_the_high_half() {
    // addu of registers whose high halves are junk.
    let cpu = run(
        &[r(0x21, 1, 2, 3, 0), r(0x02, 0, 1, 4, 1)],
        &[(1, 0x1234_5678_0000_0002), (2, 0xABCD_0000_0000_0003)],
    );
    assert_eq!(cpu.reg(3), 5);
    assert_eq!(cpu.reg(4), 1);
}

#[test]
fn sra_shifts_the_whole_register() {
    // sra on a value that isn't a sign-extended word, as the VR4300 does.
    let cpu = run(
        &[r(0x03, 0, 1, 2, 4), r(0x07, 3, 1, 4, 0)],
        &[(1, 0x0000_0001_0000_0000), (3, 32)],
    );
    assert_eq!(cpu.reg(2), 0x1000_0000);
    // srav by 32 & 31 = 0.
    assert_eq!(cpu.reg(4), 0);
}

#[test]
fn doubleword_ops() {
    let cpu = run(
        &[
            r(0x2D, 1, 2, 3, 0),   // daddu
            r(0x3C, 0, 2, 4, 4),   // dsll32 by 36
            r(0x3F, 0, 4, 5, 0),   // dsra32 by 32
            r(0x3A, 0, 1, 6, 8),   // dsrl by 8
            r(0x14, 7, 2, 8, 0),   // dsllv by 33 & 63
            i(0x19, 0, 9, 0xFFFF), // daddiu -1
            r(0x2A, 9, 0, 10, 0),  // slt -1 < 0
            r(0x2B, 0, 9, 11, 0),  // sltu 0 < max
            r(0x27, 0, 0, 12, 0),  // nor
        ],
        &[(1, 0xFFFF_FFFF_FFFF_FFFF), (2, 1), (7, 33)],
    );
    assert_eq!(cpu.reg(3), 0);
    assert_eq!(cpu.reg(4), 1 << 36);
    assert_eq!(cpu.reg(5), 16);
    assert_eq!(cpu.reg(6), 0x00FF_FFFF_FFFF_FFFF);
    assert_eq!(cpu.reg(8), 1 << 33);
    assert_eq!(cpu.reg(9), u64::MAX);
    assert_eq!(cpu.reg(10), 1);
    assert_eq!(cpu.reg(11), 1);
    assert_eq!(cpu.reg(12), u64::MAX);
}

#[test]
fn immediates() {
    let cpu = run(
        &[
            i(0x0D, 1, 2, 0xFFFF), // ori: zero-extended
            i(0x0B, 3, 4, 0xFFFF), // sltiu against -1 as 64 bits
            i(0x0A, 3, 5, 0xFFFF), // slti 5 < -1
        ],
        &[(1, NEG), (3, 5)],
    );
    assert_eq!(cpu.reg(2), 0xFFFF_FFFF_8000_FFFF);
    assert_eq!(cpu.reg(4), 1);
    assert_eq!(cpu.reg(5), 0);
}

#[test]
fn multiply_and_divide() {
    let mult = run(
        &[r(0x18, 1, 2, 0, 0)],
        &[(1, (-3i64) as u64), (2, 0x4000_0000)],
    );
    // -3 * 2^30 = -0xC0000000: HI = -1, LO = 0x40000000.
    assert_eq!(mult.regs.get64(HI), u64::MAX);
    assert_eq!(mult.regs.get64(LO), 0x4000_0000);
    let multu = run(&[r(0x19, 1, 2, 0, 0)], &[(1, 0xFFFF_FFFF), (2, 2)]);
    assert_eq!(multu.regs.get64(HI), 1);
    assert_eq!(multu.regs.get64(LO), 0xFFFF_FFFF_FFFF_FFFE);
    let div0 = run(&[r(0x1A, 1, 0, 0, 0)], &[(1, NEG)]);
    assert_eq!(div0.regs.get64(LO), 1);
    assert_eq!(div0.regs.get64(HI), NEG);
    let dmultu = run(&[r(0x1D, 1, 1, 0, 0)], &[(1, u64::MAX)]);
    assert_eq!(dmultu.regs.get64(HI), u64::MAX - 1);
    assert_eq!(dmultu.regs.get64(LO), 1);
    let ddiv = run(&[r(0x1E, 1, 2, 0, 0)], &[(1, (-7i64) as u64), (2, 2)]);
    assert_eq!(ddiv.regs.get64(LO), (-3i64) as u64);
    assert_eq!(ddiv.regs.get64(HI), u64::MAX);
    let inst = lift(0, &mut |_| 0).cycles;
    let mut cpu = Cpu::new(&[r(0x1F, 1, 2, 0, 0)]);
    let mem = &cpu.mem.bytes;
    assert_eq!(lift(0, &mut |a| mem[a as usize]).cycles, inst + cost::DDIV);
    cpu.run(1);
}

#[test]
fn loads_and_stores_are_big_endian() {
    let mut cpu = Cpu::new(&[
        i(0x2B, 0, 1, 0x100), // sw
        i(0x20, 0, 2, 0x100), // lb
        i(0x24, 0, 3, 0x100), // lbu
        i(0x21, 0, 4, 0x102), // lh
        i(0x27, 0, 5, 0x100), // lwu
        i(0x3F, 0, 6, 0x108), // sd
        i(0x37, 0, 7, 0x108), // ld
        i(0x23, 0, 8, 0x108), // lw
    ]);
    cpu.set(1, 0x8081_F2F3);
    cpu.set(6, 0x0102_0304_0506_0708);
    cpu.run(8);
    assert_eq!(cpu.mem.bytes[0x100..0x104], [0x80, 0x81, 0xF2, 0xF3]);
    assert_eq!(cpu.reg(2), 0xFFFF_FFFF_FFFF_FF80);
    assert_eq!(cpu.reg(3), 0x80);
    assert_eq!(cpu.reg(4), 0xFFFF_FFFF_FFFF_F2F3);
    assert_eq!(cpu.reg(5), 0x8081_F2F3);
    assert_eq!(cpu.mem.bytes[0x108], 1);
    assert_eq!(cpu.reg(7), 0x0102_0304_0506_0708);
    assert_eq!(cpu.reg(8), 0x0102_0304);
}

#[test]
fn unaligned_words() {
    // lwl/lwr pair at 0x101: the word made of bytes 0x101..0x105.
    let mut cpu = Cpu::new(&[i(0x22, 0, 1, 0x101), i(0x26, 0, 1, 0x104)]);
    cpu.mem.bytes[0x100..0x108].copy_from_slice(&[0x10, 0x91, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17]);
    cpu.set(1, 0xAAAA_AAAA_AAAA_AAAA);
    cpu.run(2);
    assert_eq!(cpu.reg(1), 0xFFFF_FFFF_9112_1314);

    // lwl alone keeps the low bytes it doesn't load.
    let mut cpu = Cpu::new(&[i(0x22, 0, 1, 0x102)]);
    cpu.mem.bytes[0x100..0x104].copy_from_slice(&[0x10, 0x11, 0x12, 0x13]);
    cpu.set(1, 0xAABB_CCDD);
    cpu.run(1);
    assert_eq!(cpu.reg(1), 0x1213_CCDD);

    // swl/swr pair at 0x201.
    let mut cpu = Cpu::new(&[i(0x2A, 0, 1, 0x201), i(0x2E, 0, 1, 0x204)]);
    cpu.set(1, 0x1122_3344);
    cpu.run(2);
    assert_eq!(cpu.mem.bytes[0x200..0x206], [0, 0x11, 0x22, 0x33, 0x44, 0]);
}

#[test]
fn unaligned_doublewords() {
    let mut cpu = Cpu::new(&[
        i(0x1A, 0, 1, 0x103), // ldl
        i(0x1B, 0, 1, 0x10A), // ldr
        i(0x2C, 0, 1, 0x203), // sdl
        i(0x2D, 0, 1, 0x20A), // sdr
    ]);
    for k in 0..16 {
        cpu.mem.bytes[0x100 + k] = 0x40 + k as u8;
    }
    cpu.run(4);
    assert_eq!(cpu.reg(1), 0x4344_4546_4748_494A);
    assert_eq!(
        cpu.mem.bytes[0x202..0x20C],
        [0, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4A, 0]
    );
}

#[test]
fn jumps_link_sign_extended() {
    let mut cpu = Cpu::new(&[]);
    let at = 0x8000_0100u32;
    let base = (at & 0xFFFF) as usize;
    let jal: u32 = 3 << 26 | (0x8000_0200 & 0x0FFF_FFFF) >> 2;
    cpu.mem.bytes[base..base + 4].copy_from_slice(&jal.to_be_bytes());
    cpu.pc = at;
    cpu.run(1);
    assert_eq!(cpu.pc, 0x8000_0200);
    assert_eq!(cpu.reg(31), 0xFFFF_FFFF_8000_0108);
}

#[test]
fn likely_branches_skip_the_slot_when_not_taken() {
    // beql r1, r2 (not equal), with addiu r3 in the slot.
    let code = [i(0x14, 1, 2, 4), i(0x09, 0, 3, 7)];
    let cpu = run_n(&code, &[(1, 1), (2, 2)], 1);
    assert_eq!(cpu.reg(3), 0);
    assert_eq!(cpu.pc, 8);
    let cpu = run_n(&code, &[(1, 5), (2, 5)], 1);
    assert_eq!(cpu.reg(3), 7);
    assert_eq!(cpu.pc, 4 + 16);
    // A plain branch runs it either way.
    let cpu = run_n(&[i(0x04, 1, 2, 4), i(0x09, 0, 3, 7)], &[(1, 1), (2, 2)], 1);
    assert_eq!(cpu.reg(3), 7);
}

#[test]
fn branches_compare_whole_registers() {
    // bne on registers equal in their low words only.
    let cpu = run(&[i(0x05, 1, 2, 4)], &[(1, 1 << 32), (2, 0)]);
    assert_eq!(cpu.pc, 20);
    // bgtz on a value positive only as 64 bits.
    let cpu = run(&[i(0x07, 1, 0, 4)], &[(1, 0x0000_0000_8000_0000)]);
    assert_eq!(cpu.pc, 20);
    // bltzal links even when not taken.
    let cpu = run(&[i(0x01, 1, 0x10, 4)], &[(1, 1)]);
    assert_eq!(cpu.pc, 8);
    assert_eq!(cpu.reg(31), 8);
}

#[test]
fn linked_store() {
    let mut cpu = Cpu::new(&[
        i(0x30, 0, 1, 0x100), // ll
        i(0x38, 0, 2, 0x104), // sc: stores
        i(0x38, 0, 3, 0x108), // sc: stores again (the link holds)
    ]);
    cpu.set(2, 9);
    cpu.set(3, 10);
    cpu.run(3);
    assert_eq!(cpu.reg(2), 1);
    assert_eq!(cpu.mem.bytes[0x107], 9);
    assert_eq!(cpu.mem.cop0[cop0::LL_ADDR as usize], 0x10);
    let mut cpu = Cpu::new(&[i(0x38, 0, 2, 0x104)]);
    cpu.set(2, 9);
    cpu.run(1);
    assert_eq!(cpu.reg(2), 0);
    assert_eq!(cpu.mem.bytes[0x107], 0);
}

#[test]
fn exceptions_and_eret() {
    let syscall = lift(0x40, &mut |a| [0, 0, 0, 0x0C][a as usize & 3]);
    assert!(matches!(
        syscall.exit,
        Exit::Jump {
            kind: JumpKind::Call { ret: 0x44 },
            ..
        }
    ));
    let mut cpu = Cpu::new(&[0x0000_000C]);
    cpu.run(1);
    assert_eq!(cpu.pc, 0x8000_0180);
    assert_eq!(
        cpu.mem.cop0[cop0::CAUSE as usize],
        (exc::SYSCALL << 2) as u64
    );
    // teq r1, r2: taken only when equal.
    let cpu = run(&[r(0x34, 1, 2, 0, 0)], &[(1, 3), (2, 4)]);
    assert_eq!(cpu.pc, 4);
    let cpu = run(&[r(0x34, 1, 2, 0, 0)], &[(1, 3), (2, 3)]);
    assert_eq!(cpu.pc, 0x8000_0180);
    assert_eq!(cpu.mem.cop0[cop0::EPC as usize], 0);
    // eret goes to EPC and clears the link, with no delay slot.
    let mut cpu = Cpu::new(&[0x4200_0018]);
    cpu.mem.cop0[cop0::EPC as usize] = 0x80;
    cpu.regs.set(LLBIT, 1);
    cpu.run(1);
    assert_eq!(cpu.pc, 0x80);
    assert_eq!(cpu.regs.get(LLBIT), 0);
    assert_eq!(cpu.mem.erets, 1);
}

#[test]
fn coprocessor_0_moves() {
    let mut cpu = Cpu::new(&[
        0x4081_6000, // mtc0 r1, $12
        0x4002_6000, // mfc0 r2, $12
        0x40A3_7000, // dmtc0 r3, $14
        0x4024_7000, // dmfc0 r4, $14
    ]);
    cpu.set(1, 0x8000_0001);
    cpu.set(3, 0x1234_5678_9ABC_DEF0);
    cpu.run(4);
    assert_eq!(cpu.mem.cop0[12], 0xFFFF_FFFF_8000_0001);
    assert_eq!(cpu.reg(2), 0xFFFF_FFFF_8000_0001);
    assert_eq!(cpu.reg(4), 0x1234_5678_9ABC_DEF0);
}

#[test]
fn fpu_moves_and_branches() {
    let mut cpu = Cpu::new(&[
        i(0x35, 0, 2, 0x100), // ldc1 $f2
        i(0x3D, 0, 2, 0x108), // sdc1 $f2
        0x4402_1000,          // mfc1 r2, $f2
        0x44A2_2000,          // dmtc1 r2, $f4
        0x4600_2080,          // add.s $f2, $f4, $f0
        0x4501_0004,          // bc1t +4
    ]);
    cpu.mem.bytes[0x100..0x108].copy_from_slice(&[1, 2, 3, 4, 0x85, 6, 7, 8]);
    cpu.mem.condition = 1;
    cpu.run(6);
    assert_eq!(cpu.mem.fpr[2], 0x0102_0304_8506_0708);
    assert_eq!(cpu.mem.bytes[0x108..0x110], [1, 2, 3, 4, 0x85, 6, 7, 8]);
    assert_eq!(cpu.reg(2), 0xFFFF_FFFF_8506_0708);
    assert_eq!(cpu.mem.fpr[4], 0xFFFF_FFFF_8506_0708);
    assert_eq!(cpu.mem.fpu_ops, [0x4600_2080]);
    assert_eq!(cpu.pc, 0x14 + 4 + 16);
}

#[test]
fn reserved_instructions_are_illegal() {
    for w in [0x4C00_0000u32, i(0x01, 0, 0x05, 0), r(0x01, 0, 0, 0, 0)] {
        let inst = lift(0, &mut |a| w.to_be_bytes()[a as usize & 3]);
        assert_eq!(inst.exit, Exit::Illegal, "{w:#x}");
    }
}

#[test]
fn every_word_lifts() {
    // Every opcode and function number lifts without panicking, and has text.
    for op in 0..64u32 {
        for low in 0..64u32 {
            for mid in [0u32, 1, 2, 4, 5, 6, 8, 0x10, 0x11, 0x13, 0x14, 0x15] {
                let w = (op << 26) | (mid << 21) | (3 << 16) | low;
                let code = [w, 0];
                let inst = lift(0, &mut |a| {
                    code[(a / 4) as usize % 2].to_be_bytes()[a as usize & 3]
                });
                assert!(!inst.asm.is_empty());
            }
        }
    }
}

#[test]
fn moved_words() {
    // jal 0x1100, lui t0 for 0x1_8100 (rounded up), addiu t0, 0x8100.
    let jal = 0x0C00_0000 | 0x1100 >> 2;
    assert_eq!(Moved::Jump.word(jal, 0x2000), 0x0C00_0000 | 0x3100 >> 2);
    let lui = i(0x0F, 0, 8, 0x0002);
    assert_eq!(Moved::Hi(0x1_8100).word(lui, 0), lui);
    // Moved by 0x0FFF_0000 the low half is the same and the high half follows.
    assert_eq!(
        Moved::Hi(0x1_8100).word(lui, 0x10_0000),
        i(0x0F, 0, 8, 0x0012)
    );
    let addiu = i(0x09, 8, 8, 0x8100);
    assert_eq!(
        Moved::Lo(0x1_8100).word(addiu, 0x100),
        i(0x09, 8, 8, 0x8200)
    );
    // The low half crossing its sign: the high half rounds the other way.
    assert_eq!(
        Moved::Lo(0x1_8100).word(addiu, 0x7F00),
        i(0x09, 8, 8, 0x0000)
    );
    assert_eq!(Moved::Hi(0x1_8100).word(lui, 0x7F00), i(0x0F, 0, 8, 0x0002));
    assert_eq!(
        Moved::Lo(0x1_8100).word(addiu, -0x200i32 as u32),
        i(0x09, 8, 8, 0x7F00)
    );
    assert_eq!(
        Moved::Hi(0x1_8100).word(lui, -0x200i32 as u32),
        i(0x0F, 0, 8, 0x0001)
    );
    assert_eq!(unmoved(jal), 0x0C00_0000);
    assert_eq!(unmoved(addiu), addiu & 0xFFFF_0000);
    assert_eq!(unmoved(r(0x21, 4, 5, 6, 0)), r(0x21, 4, 5, 6, 0));
}

#[test]
fn moved_code_runs_where_it_moved_to() {
    // Compiled at 0x1000, where the copy was: the address 0x1100 built
    // with lui and addiu, a jal to 0x1100, and (there) jr ra.
    let code = [
        i(0x0F, 0, 8, 0x0000),
        i(0x09, 8, 8, 0x1100),
        0x0C00_0000 | 0x1100 >> 2,
        0,
    ];
    let field = |a: u32| match a {
        0x1000 => Moved::Hi(0x1100),
        0x1004 => Moved::Lo(0x1100),
        0x1008 => Moved::Jump,
        _ => Moved::Fixed,
    };
    let fetch = |a: u32| {
        let w = code
            .get(((a - 0x1000) / 4) as usize)
            .copied()
            .unwrap_or(0x03E0_0008);
        (w >> (24 - 8 * (a & 3))) as u8
    };
    // Running 0x2000 further on.
    let mut regs = Registers::new(REGISTERS);
    regs.set64(DELTA, 0x2000);
    let mut mem = Cpu::new(&[]).mem;
    let mut step = |regs: &mut Registers, pc: u32| {
        let inst = lift_moved(pc, &mut |a| fetch(a), &field);
        execute(&inst, regs, &mut mem, &mut Scratch::default()).next_pc
    };
    assert_eq!(step(&mut regs, 0x1000), 0x1004);
    assert_eq!(step(&mut regs, 0x1004), 0x1008);
    assert_eq!(regs.get64(gpr(8)), 0x3100, "the address moved");
    // The jump stays in the code as compiled; the link is where it runs.
    assert_eq!(step(&mut regs, 0x1008), 0x1100);
    assert_eq!(regs.get64(RA), 0x3010);
    // `jr ra` comes back to the code as compiled.
    assert_eq!(step(&mut regs, 0x1100), 0x1010);
}
