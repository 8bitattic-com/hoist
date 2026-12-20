//! Generic interpreter for hoist IR.
//!
//! It knows nothing about any console. A console supplies the register file
//! (through [`hoist_ir::Isa`]) and a [`Bus`] for memory, then calls
//! [`execute`] once per instruction.

use hoist_ir::{Exit, Inst, Op, RegInfo, Size};

/// Guest memory as seen by the CPU. Accesses may have side effects (I/O registers).
pub trait Bus {
    fn read8(&mut self, addr: u32) -> u8;
    fn write8(&mut self, addr: u32, value: u8);
    /// Read `size` bytes, little-endian. By default, byte by byte.
    fn read(&mut self, addr: u32, size: Size) -> u32 {
        (0..size.bytes()).fold(0, |v, i| {
            v | (self.read8(addr.wrapping_add(i)) as u32) << (8 * i)
        })
    }
    /// Write the low `size` bytes of `value`, little-endian. By default, byte by byte.
    fn write(&mut self, addr: u32, size: Size, value: u32) {
        for i in 0..size.bytes() {
            self.write8(addr.wrapping_add(i), (value >> (8 * i)) as u8);
        }
    }
    /// The console's function `func` ([`Op::Call`]). CPUs without any never call it.
    fn call(&mut self, func: u16, _args: &[u32]) -> u32 {
        panic!("this console has no function {func}")
    }
}

/// Register values plus their masks.
#[derive(Debug)]
pub struct Registers {
    values: Vec<u32>,
    masks: Vec<u32>,
}

impl Registers {
    pub fn new(info: &[RegInfo]) -> Self {
        Registers {
            values: vec![0; info.len()],
            masks: info.iter().map(RegInfo::mask).collect(),
        }
    }

    pub fn get(&self, reg: hoist_ir::Reg) -> u32 {
        self.values[reg.0 as usize]
    }

    pub fn set(&mut self, reg: hoist_ir::Reg, value: u32) {
        let i = reg.0 as usize;
        self.values[i] = value & self.masks[i];
    }

    pub fn values(&self) -> &[u32] {
        &self.values
    }
}

/// What happened when an instruction ran.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Outcome {
    pub next_pc: u32,
    pub cycles: u32,
    pub event: Event,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    None,
    Halt,
    Stop,
    Illegal,
}

/// Scratch space reused across calls to avoid allocation.
#[derive(Debug, Default)]
pub struct Scratch {
    temps: Vec<u32>,
}

/// Execute one lifted instruction.
pub fn execute(
    inst: &Inst,
    regs: &mut Registers,
    bus: &mut dyn Bus,
    scratch: &mut Scratch,
) -> Outcome {
    if scratch.temps.len() < inst.temps as usize {
        scratch.temps.resize(inst.temps as usize, 0);
    }
    run_ops(&inst.ops, regs, bus, &mut scratch.temps);
    let t = &scratch.temps;
    let fall = inst.next_addr();
    let (next_pc, cycles, event) = match &inst.exit {
        Exit::Next => (fall, inst.cycles, Event::None),
        Exit::Jump { target, .. } => (t[target.0 as usize], inst.cycles, Event::None),
        Exit::Branch {
            cond,
            target,
            taken_cycles,
            ..
        } => {
            if t[cond.0 as usize] != 0 {
                (
                    t[target.0 as usize],
                    inst.cycles + taken_cycles,
                    Event::None,
                )
            } else {
                (fall, inst.cycles, Event::None)
            }
        }
        Exit::Halt => (fall, inst.cycles, Event::Halt),
        Exit::Stop => (fall, inst.cycles, Event::Stop),
        Exit::Illegal => (inst.addr, inst.cycles, Event::Illegal),
    };
    Outcome {
        next_pc,
        cycles,
        event,
    }
}

fn run_ops(ops: &[Op], regs: &mut Registers, bus: &mut dyn Bus, t: &mut [u32]) {
    for op in ops {
        match *op {
            Op::Const { dst, value } => t[dst.0 as usize] = value,
            Op::Get { dst, reg } => t[dst.0 as usize] = regs.get(reg),
            Op::Set { reg, src } => regs.set(reg, t[src.0 as usize]),
            Op::Load {
                dst,
                addr,
                size: Size::Byte,
            } => t[dst.0 as usize] = bus.read8(t[addr.0 as usize]) as u32,
            Op::Load { dst, addr, size } => t[dst.0 as usize] = bus.read(t[addr.0 as usize], size),
            Op::Store {
                addr,
                src,
                size: Size::Byte,
            } => bus.write8(t[addr.0 as usize], t[src.0 as usize] as u8),
            Op::Store { addr, src, size } => bus.write(t[addr.0 as usize], size, t[src.0 as usize]),
            Op::Call {
                dst,
                func,
                ref args,
            } => {
                let mut v = [0u32; 8];
                for (slot, a) in v.iter_mut().zip(args) {
                    *slot = t[a.0 as usize];
                }
                t[dst.0 as usize] = bus.call(func, &v[..args.len()]);
            }
            Op::Bin { dst, op, a, b } => {
                t[dst.0 as usize] = op.eval(t[a.0 as usize], t[b.0 as usize])
            }
            Op::Select { dst, cond, a, b } => {
                t[dst.0 as usize] = if t[cond.0 as usize] != 0 {
                    t[a.0 as usize]
                } else {
                    t[b.0 as usize]
                }
            }
            Op::If { cond, ref ops } => {
                if t[cond.0 as usize] != 0 {
                    run_ops(ops, regs, bus, t);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hoist_ir::{Builder, JumpKind, Reg};

    struct Ram(Vec<u8>);
    impl Bus for Ram {
        fn read8(&mut self, a: u32) -> u8 {
            self.0[a as usize]
        }
        fn write8(&mut self, a: u32, v: u8) {
            self.0[a as usize] = v
        }
    }

    const REGS: &[RegInfo] = &[RegInfo { bits: 8 }, RegInfo { bits: 16 }];

    #[test]
    fn masks_and_memory() {
        let mut b = Builder::new();
        let a = b.get(Reg(0));
        let x = b.add_k(a, 0x1FF); // wraps to 8 bits on set
        b.set(Reg(0), x);
        let addr = b.konst(2);
        let v = b.load(addr);
        b.set(Reg(1), v);
        let inst = b.finish(0, 1, 4, "test".into(), Exit::Next);

        let mut regs = Registers::new(REGS);
        regs.set(Reg(0), 3);
        let mut ram = Ram(vec![0, 0, 0x34, 0x12]);
        let out = execute(&inst, &mut regs, &mut ram, &mut Scratch::default());
        assert_eq!(regs.get(Reg(0)), 2);
        assert_eq!(regs.get(Reg(1)), 0x34);
        assert_eq!(
            out,
            Outcome {
                next_pc: 1,
                cycles: 4,
                event: Event::None
            }
        );
    }

    #[test]
    fn conditional_ops_and_branch() {
        let mut b = Builder::new();
        let c = b.konst(0);
        b.begin_if(c);
        b.set_const(Reg(0), 9);
        b.end_if();
        let target = b.konst(0x100);
        let exit = Exit::Branch {
            cond: c,
            target,
            kind: JumpKind::Jump,
            taken_cycles: 4,
        };
        let inst = b.finish(0x10, 2, 8, "test".into(), exit);
        let mut regs = Registers::new(REGS);
        let out = execute(&inst, &mut regs, &mut Ram(vec![]), &mut Scratch::default());
        assert_eq!(regs.get(Reg(0)), 0);
        assert_eq!(out.next_pc, 0x12);
        assert_eq!(out.cycles, 8);
    }
}
