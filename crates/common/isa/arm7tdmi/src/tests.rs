//! Instructions worked out by hand, for what the single-step tests
//! (`tests/single_step.rs`) leave out, and since those need downloading.

use super::*;
use hoist_interp::{Bus, Event, Registers, Scratch, execute};
use hoist_ir::{Exit, JumpKind};

/// Memory, and the bus cycles used.
struct Mem {
    bytes: Vec<u8>,
    log: Vec<(u16, u32)>,
}

impl Bus for Mem {
    fn read8(&mut self, a: u32) -> u8 {
        self.bytes[a as usize & 0xFFF]
    }
    fn write8(&mut self, a: u32, v: u8) {
        self.bytes[a as usize & 0xFFF] = v;
    }
    fn call(&mut self, func: u16, args: &[u32]) -> u32 {
        self.log.push((func, args[0]));
        match func {
            LOAD_NEXT => return self.read(args[0], hoist_ir::Size::Word),
            STORE_NEXT => self.write(args[0], hoist_ir::Size::Word, args[1]),
            _ => {}
        }
        0
    }
}

struct Cpu {
    regs: Registers,
    mem: Mem,
    pc: u32,
}

impl Cpu {
    fn arm(code: &[u32]) -> Cpu {
        Cpu::new(0, code.iter().flat_map(|w| w.to_le_bytes()).collect())
    }

    fn thumb(code: &[u16]) -> Cpu {
        Cpu::new(THUMB, code.iter().flat_map(|w| w.to_le_bytes()).collect())
    }

    fn new(pc: u32, mut bytes: Vec<u8>) -> Cpu {
        bytes.resize(0x1000, 0);
        let mut regs = Registers::new(REGISTERS);
        regs.set(MODE, mode::SYSTEM);
        let log = Vec::new();
        Cpu {
            regs,
            mem: Mem { bytes, log },
            pc,
        }
    }

    fn step(&mut self) -> Inst {
        let mem = &self.mem.bytes;
        let inst = Arm7.lift(self.pc, &mut |a| mem[a as usize & 0xFFF]);
        let mut scratch = Scratch::default();
        let out = execute(&inst, &mut self.regs, &mut self.mem, &mut scratch);
        assert_eq!(out.event, Event::None);
        self.pc = out.next_pc;
        inst
    }

    fn r(&self, n: u32) -> u32 {
        self.regs.get(gpr(n))
    }
}

#[test]
fn addresses_carry_the_state() {
    // add r0, pc, #1; bx r0; then in Thumb: movs r1, #5; bx pc
    let mut cpu = Cpu::arm(&[0xE28F_0001, 0xE12F_FF10, 0x4778_2105]);
    cpu.step();
    assert_eq!(cpu.r(0), 9);
    cpu.step();
    assert_eq!(cpu.pc, 8 | THUMB);
    let mov = cpu.step();
    assert_eq!((mov.addr, mov.len, cpu.r(1)), (9, 2, 5));
    cpu.step();
    // Back in ARM, at the word the program counter reads as.
    assert_eq!(cpu.pc, 0xC);
}

#[test]
fn thumb_bl_is_one_instruction() {
    // bl 0x100
    let mut cpu = Cpu::thumb(&[0xF000, 0xF87E]);
    let bl = cpu.step();
    assert_eq!((bl.len, cpu.pc), (4, 0x101));
    assert_eq!(cpu.regs.get(LR), 5);
    let ret = JumpKind::Call { ret: 5 };
    assert!(matches!(bl.exit, Exit::Jump { kind, .. } if kind == ret));
    assert_eq!(bl.asm, "bl 0x100");
    // Both halves' cycles.
    assert_eq!(cpu.mem.log, [(FETCH, 5), (FETCH, 7), (REFILL, 0x101)]);
    // Back from 0x100 to 0x10: the upper half alone goes below 0.
    let code = [0xF7FFu16, 0xFF86].map(u16::to_le_bytes);
    let mut cpu = Cpu::new(0x101, [&[0; 0x100], code.as_flattened()].concat());
    cpu.step();
    assert_eq!(cpu.pc, 0x11);
    // Its second half alone goes by the link register.
    let mut cpu = Cpu::thumb(&[0xF87E]);
    cpu.regs.set(LR, 0x201);
    let half = cpu.step();
    assert_eq!((half.len, cpu.pc, cpu.regs.get(LR)), (2, 0x2FD, 3));
}

#[test]
fn modes_have_registers_of_their_own() {
    // msr cpsr_c, #0xD1 (FIQ); mov r8, #1; mov sp, #2;
    // msr cpsr_c, #0xD2 (IRQ); mov sp, #3; msr cpsr_c, #0x1F (system)
    let mut cpu = Cpu::arm(&[
        0xE321_F0D1,
        0xE3A0_8001,
        0xE3A0_D002,
        0xE321_F0D2,
        0xE3A0_D003,
        0xE321_F01F,
    ]);
    cpu.regs.set(gpr(8), 80);
    cpu.regs.set(SP, 130);
    for _ in 0..3 {
        cpu.step();
    }
    assert_eq!((cpu.r(8), cpu.r(13)), (1, 2));
    cpu.step();
    assert_eq!((cpu.r(8), cpu.regs.get(I)), (80, 1));
    cpu.step();
    cpu.step();
    assert_eq!((cpu.r(8), cpu.r(13), cpu.regs.get(I)), (80, 130, 0));
    assert_eq!(cpu.regs.get(BANKS[1].sp), 2);
    assert_eq!(cpu.regs.get(BANKS[2].sp), 3);
}

#[test]
fn software_interrupts_return() {
    // In Thumb at 0x20: swi 5; at 8: movs pc, lr
    let mut code = vec![0u32; 9];
    code[2] = 0xE1B0_F00E;
    code[8] = 0xDF05;
    let mut cpu = Cpu::arm(&code);
    cpu.pc = 0x21;
    cpu.regs.set(C, 1);
    cpu.regs.set(LR, 99);
    cpu.step();
    assert_eq!((cpu.pc, cpu.regs.get(MODE)), (8, mode::SUPERVISOR));
    assert_eq!((cpu.r(14), cpu.regs.get(I)), (0x22, 1));
    assert_eq!(cpu.regs.get(SPSR), 1 << 29 | 1 << 5 | mode::SYSTEM);
    let back = cpu.step();
    let kind = JumpKind::ReturnFromInterrupt;
    assert!(matches!(back.exit, Exit::Jump { kind: k, .. } if k == kind));
    assert_eq!((cpu.pc, cpu.regs.get(MODE)), (0x23, mode::SYSTEM));
    assert_eq!((cpu.r(14), cpu.regs.get(I)), (99, 0));
}

#[test]
fn calls_through_registers_are_calls() {
    // mov lr, pc; bx r0; add lr, pc, #0; ldr pc, [r1]
    let cpu = Cpu::arm(&[0xE1A0_E00F, 0xE12F_FF10, 0xE28F_E000, 0xE591_F000]);
    for at in [4, 12] {
        let inst = Arm7.lift(at, &mut |a| cpu.mem.bytes[a as usize & 0xFFF]);
        let ret = JumpKind::Call { ret: at + 4 };
        assert!(matches!(inst.exit, Exit::Jump { kind, .. } if kind == ret));
    }
}

#[test]
fn multiplying_takes_longer_by_more_bytes() {
    // mul r2, r0, r1; umull r2, r3, r0, r1
    for (y, mul, umull) in [
        (0x12, 1, 2),
        (0x1234, 2, 3),
        (0x12_3456, 3, 4),
        (0x7FFF_FFFF, 4, 5),
        (0xFFFF_FFFE, 1, 5),
    ] {
        let mut cpu = Cpu::arm(&[0xE002_0190, 0xE083_2190]);
        cpu.regs.set(gpr(1), y);
        cpu.step();
        cpu.step();
        assert_eq!(
            cpu.mem.log,
            [(FETCH, 8), (IDLE, mul), (FETCH, 12), (IDLE, umull)],
            "by {y:#x}"
        );
    }
}
