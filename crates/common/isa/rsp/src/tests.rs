use super::*;
use hoist_interp::{Bus, Event, Registers, Scratch, execute};
use hoist_ir::Size;

/// IMEM with the code, DMEM (big-endian, wrapping), and the calls made.
struct Mem {
    imem: Vec<u8>,
    dmem: Vec<u8>,
    calls: Vec<(u16, Vec<u32>)>,
}

impl Bus for Mem {
    fn read8(&mut self, a: u32) -> u8 {
        self.dmem[(a & 0xFFF) as usize]
    }
    fn write8(&mut self, a: u32, v: u8) {
        self.dmem[(a & 0xFFF) as usize] = v;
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
    fn call(&mut self, func: u16, args: &[u32]) -> u32 {
        self.calls.push((func, args.to_vec()));
        0x1234
    }
}

fn run(code: &[u32], n: usize, init: &[(u32, u32)]) -> (Registers, Mem, u32, Event) {
    let mut imem = vec![0; 0x1000];
    for (i, w) in code.iter().enumerate() {
        imem[i * 4..i * 4 + 4].copy_from_slice(&w.to_be_bytes());
    }
    let mut mem = Mem {
        imem,
        dmem: vec![0; 0x1000],
        calls: Vec::new(),
    };
    let mut regs = Registers::new(REGISTERS);
    for &(r, v) in init {
        regs.set(gpr(r), v);
    }
    let mut pc = 0;
    let mut event = Event::None;
    for _ in 0..n {
        let im = mem.imem.clone();
        let inst = lift(pc, &mut |a| im[a as usize & 0xFFF]);
        let out = execute(&inst, &mut regs, &mut mem, &mut Scratch::default());
        pc = out.next_pc;
        event = out.event;
        if event != Event::None {
            break;
        }
    }
    (regs, mem, pc, event)
}

const fn i(op: u32, rs: u32, rt: u32, imm: u16) -> u32 {
    op << 26 | rs << 21 | rt << 16 | imm as u32
}

#[test]
fn scalar_ops_and_dmem() {
    let (regs, mem, ..) = run(
        &[
            i(0x09, 0, 1, 0xFFFF), // addiu r1, -1
            i(0x2B, 0, 1, 0xFFE),  // sw r1, 0xffe: wraps around DMEM
            i(0x21, 0, 2, 0xFFF),  // lh r2, 0xfff
        ],
        3,
        &[],
    );
    assert_eq!(regs.get(gpr(1)), u32::MAX);
    assert_eq!(mem.dmem[0xFFE..], [0xFF, 0xFF]);
    assert_eq!(mem.dmem[..2], [0xFF, 0xFF]);
    assert_eq!(regs.get(gpr(2)), u32::MAX);
}

#[test]
fn branches_wrap_in_imem() {
    // bgez r0 back 2 words from the delay slot: wraps to 0xffc.
    let (_, _, pc, _) = run(&[i(0x01, 0, 1, 0xFFFE)], 1, &[]);
    assert_eq!(pc, 0xFFC);
    // jal links to the word after the delay slot.
    let (regs, _, pc, _) = run(&[0x0C00_0100], 1, &[]);
    assert_eq!(pc, 0x400);
    assert_eq!(regs.get(gpr(31)), 8);
}

#[test]
fn break_halts() {
    let (.., event) = run(&[0x0000_000D], 1, &[]);
    assert_eq!(event, Event::Halt);
}

#[test]
fn break_in_a_delay_slot_halts_after_the_branch() {
    // jal 0x400; break
    let (regs, mem, pc, event) = run(&[0x0C00_0100, 0x0000_000D], 1, &[]);
    assert_eq!(event, Event::None);
    assert_eq!(mem.calls, [(BREAK, vec![])]);
    assert_eq!(pc, 0x400);
    assert_eq!(regs.get(gpr(31)), 8);
}

#[test]
fn coprocessors_are_calls() {
    let mfc0 = 0x4002_2000; // mfc0 r2, $4
    let lqv = i(0x32, 3, 4, 0x2001);
    let vop = 0x4A00_0000 | 1 << 6; // a vector op
    let (regs, mem, ..) = run(&[mfc0, lqv, vop], 3, &[(3, 0x100)]);
    assert_eq!(regs.get(gpr(2)), 0x1234);
    assert_eq!(mem.calls[0], (COP0_READ, vec![4]));
    assert_eq!(mem.calls[1], (VU_LOAD, vec![lqv, 0x100]));
    assert_eq!(mem.calls[2], (VU_OP, vec![vop]));
}
