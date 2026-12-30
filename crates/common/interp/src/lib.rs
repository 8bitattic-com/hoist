//! Generic interpreter for hoist IR.
//!
//! It knows nothing about any console. A console supplies the register file
//! (through [`hoist_ir::Isa`]) and a [`Bus`] for memory, then calls
//! [`execute`] once per instruction.

mod decoded;

pub use decoded::Decoded;

use hoist_ir::{Exit, Inst, Op, RegInfo, Size};

/// Guest memory as seen by the CPU. Accesses may have side effects (I/O registers).
pub trait Bus {
    fn read8(&mut self, addr: u32) -> u8;
    fn write8(&mut self, addr: u32, value: u8);
    /// A store of `value`'s low byte. A console where more than that byte
    /// reaches the bus says so here. By default, the byte.
    fn store8(&mut self, addr: u32, value: u32) {
        self.write8(addr, value as u8);
    }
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
    /// Read 8 bytes ([`Size::Dword`]). By default, two words, low first.
    fn read64(&mut self, addr: u32) -> u64 {
        let lo = self.read(addr, Size::Word) as u64;
        lo | (self.read(addr.wrapping_add(4), Size::Word) as u64) << 32
    }
    /// Write 8 bytes ([`Size::Dword`]). By default, two words, low first.
    fn write64(&mut self, addr: u32, value: u64) {
        self.write(addr, Size::Word, value as u32);
        self.write(addr.wrapping_add(4), Size::Word, (value >> 32) as u32);
    }
    /// The console's function `func` ([`Op::Call`]). CPUs without any never call it.
    fn call(&mut self, func: u16, _args: &[u32]) -> u32 {
        panic!("this console has no function {func}")
    }
}

/// Register values plus their masks. The low 32 bits of every register
/// are [`Registers::values`]; registers wider than that keep their upper
/// bits apart, read with [`Registers::get64`].
#[derive(Debug)]
pub struct Registers {
    values: Vec<u32>,
    high: Vec<u32>,
    masks: Vec<u64>,
}

impl Registers {
    pub fn new(info: &[RegInfo]) -> Self {
        Registers {
            values: vec![0; info.len()],
            high: vec![0; info.len()],
            masks: info.iter().map(RegInfo::mask64).collect(),
        }
    }

    /// The register's low 32 bits.
    pub fn get(&self, reg: hoist_ir::Reg) -> u32 {
        self.values[reg.0 as usize]
    }

    /// Set the register's low 32 bits, and clear any above them.
    pub fn set(&mut self, reg: hoist_ir::Reg, value: u32) {
        self.set64(reg, value as u64);
    }

    pub fn get64(&self, reg: hoist_ir::Reg) -> u64 {
        let i = reg.0 as usize;
        self.values[i] as u64 | (self.high[i] as u64) << 32
    }

    pub fn set64(&mut self, reg: hoist_ir::Reg, value: u64) {
        let i = reg.0 as usize;
        let v = value & self.masks[i];
        self.values[i] = v as u32;
        self.high[i] = (v >> 32) as u32;
    }

    /// Set every register, as [`Registers::set64`] does each.
    pub fn set_all64(&mut self, values: &[u64]) {
        let registers = self.values.iter_mut().zip(&mut self.high).zip(&self.masks);
        for (((low, high), mask), v) in registers.zip(values) {
            let v = v & mask;
            *low = v as u32;
            *high = (v >> 32) as u32;
        }
    }

    /// Copy every register to `values`.
    pub fn get_all64(&self, values: &mut [u64]) {
        for (v, (low, high)) in values.iter_mut().zip(self.values.iter().zip(&self.high)) {
            *v = *low as u64 | (*high as u64) << 32;
        }
    }

    /// Every register's low 32 bits.
    pub fn values(&self) -> &[u32] {
        &self.values
    }

    /// Every register's low 32 bits, to change in place: for registers of
    /// 32 bits, which nothing masks.
    pub fn values_mut(&mut self) -> &mut [u32] {
        &mut self.values
    }
}

/// Register access shared by the interpreter's registers and compiled code's array.
pub trait RegFile {
    fn get(&self, r: hoist_ir::Reg) -> u32;
    fn set(&mut self, r: hoist_ir::Reg, v: u32);
}

impl RegFile for Registers {
    #[inline]
    fn get(&self, r: hoist_ir::Reg) -> u32 {
        Registers::get(self, r)
    }
    #[inline]
    fn set(&mut self, r: hoist_ir::Reg, v: u32) {
        Registers::set(self, r, v)
    }
}

impl<const N: usize> RegFile for [u32; N] {
    #[inline]
    fn get(&self, r: hoist_ir::Reg) -> u32 {
        self[r.0 as usize]
    }
    #[inline]
    fn set(&mut self, r: hoist_ir::Reg, v: u32) {
        self[r.0 as usize] = v;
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

/// Scratch space reused across calls to avoid allocation. Temporaries are
/// held as `u64`; a 32-bit one has its upper half clear.
#[derive(Debug, Default)]
pub struct Scratch {
    temps: Vec<u64>,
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
        Exit::Jump { target, .. } => (t[target.0 as usize] as u32, inst.cycles, Event::None),
        Exit::Branch {
            cond,
            target,
            taken_cycles,
            ..
        } => {
            if t[cond.0 as usize] != 0 {
                (
                    t[target.0 as usize] as u32,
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

fn run_ops(ops: &[Op], regs: &mut Registers, bus: &mut dyn Bus, t: &mut [u64]) {
    // A 32-bit temporary's value.
    let w = |t: &[u64], x: hoist_ir::Temp| t[x.0 as usize] as u32;
    for op in ops {
        match *op {
            Op::Const { dst, value } => t[dst.0 as usize] = value as u64,
            Op::Const64 { dst, value } => t[dst.0 as usize] = value,
            Op::Get { dst, reg } => t[dst.0 as usize] = regs.get64(reg),
            Op::Set { reg, src } => regs.set64(reg, t[src.0 as usize]),
            Op::Load {
                dst,
                addr,
                size: Size::Byte,
            } => t[dst.0 as usize] = bus.read8(w(t, addr)) as u64,
            Op::Load {
                dst,
                addr,
                size: Size::Dword,
            } => t[dst.0 as usize] = bus.read64(w(t, addr)),
            Op::Load { dst, addr, size } => t[dst.0 as usize] = bus.read(w(t, addr), size) as u64,
            Op::Store {
                addr,
                src,
                size: Size::Byte,
            } => bus.store8(w(t, addr), w(t, src)),
            Op::Store {
                addr,
                src,
                size: Size::Dword,
            } => bus.write64(w(t, addr), t[src.0 as usize]),
            Op::Store { addr, src, size } => bus.write(w(t, addr), size, w(t, src)),
            Op::Call {
                dst,
                func,
                ref args,
            } => {
                let mut v = [0u32; 8];
                for (slot, a) in v.iter_mut().zip(args) {
                    *slot = w(t, *a);
                }
                t[dst.0 as usize] = bus.call(func, &v[..args.len()]) as u64;
            }
            Op::Bin { dst, op, a, b } => t[dst.0 as usize] = op.eval(w(t, a), w(t, b)) as u64,
            Op::Bin64 { dst, op, a, b } => {
                t[dst.0 as usize] = op.eval64(t[a.0 as usize], t[b.0 as usize])
            }
            Op::Ext { dst, src, signed } => {
                let v = w(t, src);
                t[dst.0 as usize] = if signed { v as i32 as u64 } else { v as u64 }
            }
            Op::Trunc { dst, src } => t[dst.0 as usize] = w(t, src) as u64,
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
    fn wide_values() {
        use hoist_ir::BinOp;
        const WIDE: &[RegInfo] = &[RegInfo { bits: 64 }, RegInfo { bits: 32 }];
        let mut b = Builder::new();
        let a = b.get(Reg(0));
        let k = b.konst(0xFFFF_FFFE);
        let e = b.ext(k, true);
        let s = b.bin64(BinOp::Add, a, e);
        b.set(Reg(0), s);
        let lo = b.trunc(s);
        b.set(Reg(1), lo);
        let addr = b.konst(0);
        let d = b.load_sized(addr, Size::Dword);
        let one = b.konst64(1);
        let d1 = b.bin64(BinOp::Add, d, one);
        let at = b.konst(8);
        b.store_sized(at, d1, Size::Dword);
        let inst = b.finish(0, 4, 1, "test".into(), Exit::Next);

        let mut regs = Registers::new(WIDE);
        regs.set64(Reg(0), 0x1_0000_0001);
        let mut ram = Ram((1..=16).collect());
        execute(&inst, &mut regs, &mut ram, &mut Scratch::default());
        assert_eq!(regs.get64(Reg(0)), 0xFFFF_FFFF);
        assert_eq!(regs.get(Reg(1)), 0xFFFF_FFFF);
        assert_eq!(ram.0[8..], [2, 2, 3, 4, 5, 6, 7, 8]);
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
