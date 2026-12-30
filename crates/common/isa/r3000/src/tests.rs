use super::*;
use hoist_interp::{Bus, Event, Registers, Scratch, execute};
use hoist_ir::{Exit, JumpKind};

/// 64 KiB of memory at address 0, and a GTE that remembers writes.
struct Mem {
    bytes: Vec<u8>,
    gte: [u32; 64],
    commands: Vec<u32>,
}

impl Bus for Mem {
    fn read8(&mut self, a: u32) -> u8 {
        self.bytes[(a & 0xFFFF) as usize]
    }
    fn write8(&mut self, a: u32, v: u8) {
        self.bytes[(a & 0xFFFF) as usize] = v;
    }
    fn call(&mut self, func: u16, args: &[u32]) -> u32 {
        match func {
            GTE_READ => self.gte[args[0] as usize],
            GTE_WRITE => {
                self.gte[args[0] as usize] = args[1];
                0
            }
            GTE_READ_CONTROL => self.gte[32 + args[0] as usize],
            GTE_WRITE_CONTROL => {
                self.gte[32 + args[0] as usize] = args[1];
                0
            }
            GTE_COMMAND => {
                self.commands.push(args[0]);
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
            bytes[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
        }
        Cpu {
            mem: Mem {
                bytes,
                gte: [0; 64],
                commands: Vec::new(),
            },
            regs: Registers::new(REGISTERS),
            pc: 0,
        }
    }

    fn reg(&self, n: u32) -> u32 {
        self.regs.get(gpr(n))
    }

    fn set(&mut self, n: u32, v: u32) {
        self.regs.set(gpr(n), v);
    }

    /// Run `n` instructions (a branch and its delay slot count as one).
    fn run(&mut self, n: usize) {
        for _ in 0..n {
            let mem = &self.mem.bytes;
            let inst = lift::lift(self.pc, &mut |a| mem[(a & 0xFFFF) as usize]);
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

// Encoders for the tests.
const fn r(funct: u32, rs: u32, rt: u32, rd: u32, sa: u32) -> u32 {
    rs << 21 | rt << 16 | rd << 11 | sa << 6 | funct
}
const fn i(op: u32, rs: u32, rt: u32, imm: u32) -> u32 {
    op << 26 | rs << 21 | rt << 16 | (imm & 0xFFFF)
}
const NOP: u32 = 0;

#[test]
fn arithmetic_and_logic() {
    let mut c = Cpu::new(&[
        i(0x0F, 0, 8, 0x1234),  // lui t0, 0x1234
        i(0x0D, 8, 8, 0x5678),  // ori t0, t0, 0x5678
        i(0x09, 0, 9, 0xFFFF),  // addiu t1, zero, -1
        r(0x21, 8, 9, 10, 0),   // addu t2, t0, t1
        r(0x2A, 9, 0, 11, 0),   // slt t3, t1, zero
        r(0x2B, 9, 0, 12, 0),   // sltu t4, t1, zero
        r(0x03, 0, 9, 13, 4),   // sra t5, t1, 4
        r(0x02, 0, 9, 14, 28),  // srl t6, t1, 28
        r(0x27, 8, 0, 15, 0),   // nor t7, t0, zero
        i(0x0A, 9, 16, 0),      // slti s0, t1, 0
        i(0x0B, 0, 17, 0xFFFF), // sltiu s1, zero, -1
        i(0x09, 0, 0, 5),       // addiu zero, zero, 5
    ]);
    c.run(12);
    assert_eq!(c.reg(8), 0x1234_5678);
    assert_eq!(c.reg(10), 0x1234_5677);
    assert_eq!(c.reg(11), 1);
    assert_eq!(c.reg(12), 0);
    assert_eq!(c.reg(13), u32::MAX);
    assert_eq!(c.reg(14), 0xF);
    assert_eq!(c.reg(15), !0x1234_5678);
    assert_eq!(c.reg(16), 1);
    assert_eq!(c.reg(17), 1);
    assert_eq!(c.reg(0), 0);
}

#[test]
fn multiply_and_divide() {
    let mut c = Cpu::new(&[
        r(0x18, 8, 9, 0, 0),  // mult t0, t1
        r(0x10, 0, 0, 10, 0), // mfhi t2
        r(0x12, 0, 0, 11, 0), // mflo t3
        r(0x1A, 8, 0, 0, 0),  // div t0, zero
        r(0x10, 0, 0, 12, 0), // mfhi t4
        r(0x12, 0, 0, 13, 0), // mflo t5
    ]);
    c.set(8, (-7i32) as u32);
    c.set(9, 3);
    c.run(6);
    assert_eq!(c.reg(10), u32::MAX);
    assert_eq!(c.reg(11), (-21i32) as u32);
    assert_eq!(c.reg(12), (-7i32) as u32);
    assert_eq!(c.reg(13), 1);
}

#[test]
fn loads_and_stores() {
    let mut c = Cpu::new(&[
        i(0x2B, 0, 8, 0x100),  // sw t0, 0x100(zero)
        i(0x20, 0, 9, 0x103),  // lb t1, 0x103(zero)
        i(0x24, 0, 10, 0x103), // lbu t2, 0x103(zero)
        i(0x21, 0, 11, 0x102), // lh t3, 0x102(zero)
        i(0x25, 0, 12, 0x102), // lhu t4, 0x102(zero)
        i(0x28, 0, 8, 0x104),  // sb t0, 0x104(zero)
        i(0x23, 0, 13, 0x104), // lw t5, 0x104(zero)
    ]);
    c.set(8, 0x8899_AABB);
    c.run(7);
    assert_eq!(c.reg(9), 0xFFFF_FF88);
    assert_eq!(c.reg(10), 0x88);
    assert_eq!(c.reg(11), 0xFFFF_8899);
    assert_eq!(c.reg(12), 0x8899);
    assert_eq!(c.reg(13), 0xBB);
}

#[test]
fn unaligned_loads_and_stores() {
    // The usual pairs: lwl/lwr reading a word at an odd address, and
    // swl/swr writing one.
    let mut c = Cpu::new(&[
        i(0x22, 0, 8, 0x104), // lwl t0, 0x104(zero)
        i(0x26, 0, 8, 0x101), // lwr t0, 0x101(zero)
        i(0x2A, 0, 9, 0x205), // swl t1, 0x205(zero)
        i(0x2E, 0, 9, 0x202), // swr t1, 0x202(zero)
    ]);
    c.mem.bytes[0x100..0x108].copy_from_slice(&[0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17]);
    c.set(9, 0xA1A2_A3A4);
    c.run(4);
    assert_eq!(c.reg(8), 0x1413_1211);
    assert_eq!(
        &c.mem.bytes[0x200..0x208],
        &[0, 0, 0xA4, 0xA3, 0xA2, 0xA1, 0, 0]
    );
}

#[test]
fn branches_run_their_delay_slot() {
    let mut c = Cpu::new(&[
        i(0x04, 8, 9, 3),      // 0x00: beq t0, t1, 0x10
        i(0x09, 0, 10, 1),     // 0x04: addiu t2, zero, 1 (delay slot)
        i(0x09, 0, 11, 1),     // 0x08: addiu t3, zero, 1 (skipped)
        NOP,                   // 0x0c
        3 << 26 | (0x40 >> 2), // 0x10: jal 0x40
        r(0x21, 31, 0, 12, 0), // 0x14: addu t4, ra, zero (sees the link)
    ]);
    c.set(8, 5);
    c.set(9, 5);
    c.run(1);
    assert_eq!(c.pc, 0x10);
    assert_eq!(c.reg(10), 1);
    assert_eq!(c.reg(11), 0);
    c.run(1);
    assert_eq!(c.pc, 0x40);
    assert_eq!(c.reg(31), 0x18);
    assert_eq!(c.reg(12), 0x18);
}

#[test]
fn branch_reads_registers_before_its_delay_slot() {
    let mut c = Cpu::new(&[
        i(0x05, 8, 0, 3), // bne t0, zero, 0x10
        i(0x09, 0, 8, 0), // addiu t0, zero, 0 (delay slot clears t0)
        NOP,
        NOP,
        r(0x08, 9, 0, 0, 0), // 0x10: jr t1
        i(0x09, 0, 9, 0x77), // addiu t1, zero, 0x77
    ]);
    c.set(8, 1);
    c.set(9, 0x100);
    c.run(2);
    assert_eq!(c.pc, 0x100);
    assert_eq!(c.reg(9), 0x77);
}

#[test]
fn regimm_branches_and_link() {
    // bgezal links even when not taken.
    let mut c = Cpu::new(&[i(0x01, 8, 0x11, 3), NOP]);
    c.set(8, 0x8000_0000);
    c.run(1);
    assert_eq!(c.pc, 8);
    assert_eq!(c.reg(31), 8);
}

#[test]
fn syscall_and_rfe() {
    let mut c = Cpu::new(&[r(0x0C, 0, 0, 0, 0)]);
    c.regs.set(SR, sr::BEV | 0b01);
    c.run(1);
    assert_eq!(c.pc, VECTOR_ROM);
    assert_eq!(c.regs.get(EPC), 0);
    assert_eq!(c.regs.get(CAUSE), exc::SYSCALL << 2);
    assert_eq!(c.regs.get(SR), sr::BEV | 0b0100);
    assert_eq!(enter_exception(0b01), 0b0100);
    assert_eq!(leave_exception(0b0100), 0b01);

    // jr k0; rfe returns and restores the modes.
    let mut c = Cpu::new(&[r(0x08, 26, 0, 0, 0), 0x4200_0010]);
    c.set(26, 0x80);
    c.regs.set(SR, 0b0100);
    let mem = &c.mem.bytes;
    let inst = lift::lift(0, &mut |a| mem[a as usize]);
    assert!(matches!(
        inst.exit,
        Exit::Jump {
            kind: JumpKind::ReturnFromInterrupt,
            ..
        }
    ));
    c.run(1);
    assert_eq!(c.pc, 0x80);
    assert_eq!(c.regs.get(SR), 0b0001);
}

#[test]
fn gte_transfers_and_commands() {
    let mut c = Cpu::new(&[
        0x4800_0000 | 4 << 21 | 8 << 16 | 9 << 11,  // mtc2 t0, $9
        0x4800_0000 | 9 << 16 | 9 << 11,            // mfc2 t1, $9
        0x4800_0000 | 6 << 21 | 8 << 16 | 31 << 11, // ctc2 t0, $31
        i(0x32, 0, 3, 0x100),                       // lwc2 $3, 0x100(zero)
        i(0x3A, 0, 9, 0x104),                       // swc2 $9, 0x104(zero)
        0x4A18_0001,                                // rtps
    ]);
    c.set(8, 0x1234);
    c.mem.bytes[0x100] = 0x55;
    c.run(6);
    assert_eq!(c.reg(9), 0x1234);
    assert_eq!(c.mem.gte[32 + 31], 0x1234);
    assert_eq!(c.mem.gte[3], 0x55);
    assert_eq!(c.mem.bytes[0x104..0x106], [0x34, 0x12]);
    assert_eq!(c.mem.commands, vec![0x0018_0001]);
}

#[test]
fn cop0_moves() {
    let mut c = Cpu::new(&[
        0x4080_6000 | 8 << 16,  // mtc0 t0, $12
        0x4080_6800 | 8 << 16,  // mtc0 t0, $13
        0x4000_6800 | 9 << 16,  // mfc0 t1, $13
        0x4000_7800 | 10 << 16, // mfc0 t2, $15
    ]);
    c.set(8, 0xFFFF_FFFF);
    c.run(4);
    assert_eq!(c.regs.get(SR), 0xFFFF_FFFF);
    assert_eq!(c.reg(9), cause::IP_SW);
    assert_eq!(c.reg(10), 2);
}

/// The breakpoint registers keep what is written, as LibCrypt needs.
#[test]
fn breakpoint_registers_are_storage() {
    for (n, kept) in [
        (3, !0),
        (5, !0),
        (6, 0),
        (7, 0xFF80_F03F),
        (9, !0),
        (11, !0),
    ] {
        let mut c = Cpu::new(&[
            0x4080_0000 | 8 << 16 | n << 11, // mtc0 t0, $n
            0x4000_0000 | 9 << 16 | n << 11, // mfc0 t1, $n
        ]);
        c.set(8, 0xFFFF_FFFF);
        c.run(2);
        assert_eq!(c.reg(9), kept, "${n}");
    }
}

#[test]
fn disassembles() {
    assert_eq!(decode_asm(0, 0), "nop");
    assert_eq!(decode_asm(0, i(0x09, 29, 29, 0xFFE8)), "addiu sp, sp, -24");
    assert_eq!(decode_asm(0, i(0x23, 29, 31, 0x14)), "lw ra, 20(sp)");
    assert_eq!(decode_asm(0x8001_0000, 3 << 26 | 0x40), "jal 0x80000100");
}
