use super::*;
use hoist_interp::{Bus, Event, Registers, Scratch, execute};
use hoist_ir::{Exit, JumpKind, Size};

struct Ram(Vec<u8>);

impl Bus for Ram {
    fn read8(&mut self, a: u32) -> u8 {
        self.0[(a & ADDRESS) as usize]
    }
    fn write8(&mut self, a: u32, v: u8) {
        self.0[(a & ADDRESS) as usize] = v;
    }
    fn read(&mut self, a: u32, size: Size) -> u32 {
        (0..size.bytes()).fold(0, |v, i| v << 8 | self.read8(a + i) as u32)
    }
    fn write(&mut self, a: u32, size: Size, v: u32) {
        for i in 0..size.bytes() {
            self.write8(a + i, (v >> (8 * (size.bytes() - 1 - i))) as u8);
        }
    }
    fn call(&mut self, func: u16, args: &[u32]) -> u32 {
        call(func, args)
    }
}

impl exception::Memory for Ram {
    fn write_word(&mut self, addr: u32, value: u16) {
        self.write(addr, Size::Half, value as u32);
    }
    fn read_word(&mut self, addr: u32) -> u16 {
        self.read(addr, Size::Half) as u16
    }
}

const START: u32 = 0x1000;

fn ram(code: &[u16]) -> Ram {
    let mut ram = Ram(vec![0; 1 << 24]);
    for (i, &w) in code.iter().enumerate() {
        ram.write(START + 2 * i as u32, Size::Half, w as u32);
    }
    // Every vector leads to its own address.
    for v in 2..64 {
        ram.write(v * 4, Size::Word, 0x2000 + v * 0x10);
    }
    ram
}

fn machine(code: &[u16], setup: &[(Reg, u32)]) -> (Ram, Registers) {
    let mut regs = Registers::new(REGISTERS);
    regs.set(SYS, sys::S);
    regs.set(A7, 0x8000);
    regs.set(OSP, 0x6000);
    for &(r, v) in setup {
        regs.set(r, v);
    }
    (ram(code), regs)
}

/// Run the one instruction `code` holds. Returns the registers, memory,
/// where it goes and its cycles.
fn run(code: &[u16], setup: &[(Reg, u32)]) -> (Registers, Ram, u32, u32) {
    let (mut ram, mut regs) = machine(code, setup);
    let inst = lift_one(code);
    let out = execute(&inst, &mut regs, &mut ram, &mut Scratch::default());
    assert_ne!(out.event, Event::Illegal);
    let cycles = out.cycles + regs.get(EXTRA);
    regs.set(EXTRA, 0);
    (regs, ram, out.next_pc, cycles)
}

fn lift_one(code: &[u16]) -> Inst {
    let ram = ram(code);
    M68000 { tas_writes: false }.lift(START, &mut |a| ram.0[a as usize])
}

#[test]
fn every_opcode_lifts() {
    let mut legal = 0;
    for op in 0..=0xFFFFu32 {
        let code = [
            (op >> 8) as u8,
            op as u8,
            0x12,
            0x34,
            0x56,
            0x78,
            0,
            0x10,
            0,
            0x20,
        ];
        let cpu = M68000 { tas_writes: false };
        let inst = cpu.lift(START, &mut |a| code[(a - START) as usize]);
        assert!((2..=10).contains(&inst.len), "{op:04x} {}", inst.asm);
        assert!(inst.cycles >= 4, "{op:04x} {}", inst.asm);
        legal += !inst.asm.starts_with("dc.w") as u32;
    }
    // As many as Motorola's opcode map has.
    assert_eq!(legal, 45_815);
}

#[test]
fn division_by_zero() {
    // divu d1,d0 with d1 = 0, which the test suites leave out.
    let (r, ram, pc, cycles) = run(&[0x80C1], &[(d(0), 0x12345), (FC, 1), (FN, 1)]);
    assert_eq!((pc, cycles), (0x2050, 38));
    assert_eq!((r.get(d(0)), r.get(A7)), (0x12345, 0x7FFA));
    assert_eq!(ram.0[0x7FFA..0x8000], [0x20, 0, 0, 0, 0x10, 2]);
    assert_eq!((r.get(FC), r.get(FN)), (0, 0));
    // Without one, it goes on.
    let (r, _, pc, _) = run(&[0x80C1], &[(d(0), 100), (d(1), 7)]);
    assert_eq!((pc, r.get(d(0))), (0x1002, 2 << 16 | 14));
}

#[test]
fn traps_and_calls_say_where_they_return() {
    let kind = |code: &[u16]| match lift_one(code).exit {
        Exit::Jump { kind, .. } => Some(kind),
        _ => None,
    };
    let call = |ret| Some(JumpKind::Call { ret });
    assert_eq!(kind(&[0x4E42]), call(0x1002)); // trap #2
    assert_eq!(kind(&[0x4EB9, 0, 0x4000]), call(0x1006)); // jsr
    assert_eq!(kind(&[0x6100, 0x10]), call(0x1004)); // bsr.w
    assert_eq!(kind(&[0x4E75]), Some(JumpKind::Return));
    assert_eq!(kind(&[0x4E73]), Some(JumpKind::ReturnFromInterrupt));
    assert_eq!(kind(&[0x6010]), Some(JumpKind::Jump)); // bra.s
    let (_, _, pc, cycles) = run(&[0x4E42], &[]);
    assert_eq!((pc, cycles), (0x2000 + 34 * 0x10, 34));
}

#[test]
fn accesses_say_when_they_are() {
    // move.w (a0),($ff0000).l: read at 0, write at 8, of 20 cycles.
    let inst = lift_one(&[0x33D0, 0x00FF, 0]);
    assert_eq!(inst.cycles, 20);
    struct Log(Vec<u32>);
    impl Bus for Log {
        fn read8(&mut self, _: u32) -> u8 {
            0
        }
        fn write8(&mut self, _: u32, _: u8) {}
        fn read(&mut self, a: u32, _: Size) -> u32 {
            self.0.push(20 - access_time(a));
            0
        }
        fn write(&mut self, a: u32, _: Size, _: u32) {
            self.0.push(20 - access_time(a));
        }
    }
    let mut log = Log(Vec::new());
    let mut regs = Registers::new(REGISTERS);
    execute(&inst, &mut regs, &mut log, &mut Scratch::default());
    assert_eq!(log.0, [0, 8]);
}

#[test]
fn tas_can_leave_memory_alone() {
    let (r, ram, _, cycles) = run(&[0x4AD0], &[(a(0), 0x3000)]);
    assert_eq!((ram.0[0x3000], r.get(FZ), cycles), (0, 1, 14));
    let (mut ram, mut regs) = machine(&[0x4AD0], &[(a(0), 0x3000)]);
    let inst = M68000 { tas_writes: true }.lift(START, &mut |a| ram.0[a as usize]);
    execute(&inst, &mut regs, &mut ram, &mut Scratch::default());
    assert_eq!(ram.0[0x3000], 0x80);
}

#[test]
fn interrupts_and_trace() {
    let (mut ram, mut regs) = machine(&[], &[(SYS, 3), (FX, 1), (A7, 0x6000), (OSP, 0x8000)]);
    let regs = regs.values_mut();
    // Only above the mask, but for level 7.
    assert!(!exception::takes(regs, 3) && exception::takes(regs, 4));
    let to = exception::interrupt(regs, &mut ram, 0x12_3456, 6);
    assert_eq!(to, Some(0x2000 + 30 * 0x10));
    // From user mode, on the supervisor's stack.
    assert_eq!(regs[A7.0 as usize], 0x7FFA);
    assert_eq!(regs[OSP.0 as usize], 0x6000);
    assert_eq!(ram.0[0x7FFA..0x8000], [0x03, 0x10, 0, 0x12, 0x34, 0x56]);
    assert_eq!(exception::status(regs), 0x2610);
    assert!(!exception::takes(regs, 6) && exception::takes(regs, 7));
    // Trace keeps the mask, and ends tracing.
    regs[SYS.0 as usize] |= sys::T;
    assert_eq!(exception::trace(regs, &mut ram, 0x1000), Some(0x2090));
    assert_eq!(regs[SYS.0 as usize], sys::S | 6);
    // An odd stack stops the CPU.
    regs[A7.0 as usize] = 0x7001;
    assert_eq!(exception::interrupt(regs, &mut ram, 0x1000, 7), None);
}
