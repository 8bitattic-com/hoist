//! Constant evaluation of IR: which registers hold known values, which stores
//! go to known addresses, and whether a jump target is a constant.

use hoist_ir::{Exit, Inst, Op, RegInfo};

/// Known register values (`None` = unknown), as wide as the registers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Consts {
    pub regs: Vec<Option<u64>>,
    masks: Vec<u64>,
}

impl Consts {
    pub fn unknown(info: &[RegInfo]) -> Self {
        Consts {
            regs: vec![None; info.len()],
            masks: info.iter().map(RegInfo::mask64).collect(),
        }
    }

    /// Keep only values both sides agree on. Returns true if `self` changed.
    pub fn merge(&mut self, other: &Consts) -> bool {
        let mut changed = false;
        for (a, b) in self.regs.iter_mut().zip(&other.regs) {
            if a.is_some() && a != b {
                *a = None;
                changed = true;
            }
        }
        changed
    }
}

/// A store observed during evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Store {
    pub addr: Option<u32>,
    pub value: Option<u32>,
}

#[derive(Debug, Default)]
pub struct Evaluated {
    pub stores: Vec<Store>,
    /// Constant jump/branch target, if any.
    pub target: Option<u32>,
}

/// Evaluate `inst` over `consts`, updating them. Loads give unknown values
/// unless `load` returns one (for example from ROM).
pub fn eval(inst: &Inst, consts: &mut Consts, load: &dyn Fn(u32) -> Option<u32>) -> Evaluated {
    let mut temps = vec![None; inst.temps as usize];
    let mut out = Evaluated::default();
    run(&inst.ops, consts, &mut temps, &mut out, load, true);
    let target = match &inst.exit {
        Exit::Jump { target, .. } | Exit::Branch { target, .. } => {
            temps[target.0 as usize].map(|v| v as u32)
        }
        _ => None,
    };
    out.target = target;
    out
}

fn run(
    ops: &[Op],
    c: &mut Consts,
    t: &mut [Option<u64>],
    out: &mut Evaluated,
    load: &dyn Fn(u32) -> Option<u32>,
    certain: bool,
) {
    // A 32-bit temporary's value; 64-bit ones are held whole.
    let w = |t: &[Option<u64>], x: hoist_ir::Temp| t[x.0 as usize].map(|v| v as u32);
    for op in ops {
        match *op {
            Op::Const { dst, value } => t[dst.0 as usize] = Some(value as u64),
            Op::Const64 { dst, value } => t[dst.0 as usize] = Some(value),
            Op::Get { dst, reg } => t[dst.0 as usize] = c.regs[reg.0 as usize],
            Op::Set { reg, src } => {
                let i = reg.0 as usize;
                let v = t[src.0 as usize].map(|v| v & c.masks[i]);
                // A set that may not happen leaves the register unknown unless it already matched.
                c.regs[i] = if certain || c.regs[i] == v { v } else { None };
            }
            Op::Load { dst, addr, size } => {
                t[dst.0 as usize] = w(t, addr).and_then(|a| {
                    (0..size.bytes()).try_fold(0u64, |v, i| {
                        Some(v | ((load(a.wrapping_add(i))? & 0xFF) as u64) << (8 * i))
                    })
                })
            }
            Op::Store { addr, src, size } => {
                // Each byte as its own store, as consoles watch byte addresses.
                for i in 0..size.bytes() {
                    out.stores.push(Store {
                        addr: w(t, addr).map(|a| a.wrapping_add(i)),
                        value: t[src.0 as usize].map(|v| (v >> (8 * i) & 0xFF) as u32),
                    })
                }
            }
            Op::Call { dst, .. } => t[dst.0 as usize] = None,
            Op::Bin { dst, op, a, b } => {
                t[dst.0 as usize] = match (w(t, a), w(t, b)) {
                    (Some(x), Some(y)) => Some(op.eval(x, y) as u64),
                    _ => None,
                }
            }
            Op::Bin64 { dst, op, a, b } => {
                t[dst.0 as usize] = match (t[a.0 as usize], t[b.0 as usize]) {
                    (Some(x), Some(y)) => Some(op.eval64(x, y)),
                    _ => None,
                }
            }
            Op::Ext { dst, src, signed } => {
                t[dst.0 as usize] =
                    w(t, src).map(|v| if signed { v as i32 as u64 } else { v as u64 })
            }
            Op::Trunc { dst, src } => t[dst.0 as usize] = w(t, src).map(|v| v as u64),
            Op::Select { dst, cond, a, b } => {
                t[dst.0 as usize] = match t[cond.0 as usize] {
                    Some(0) => t[b.0 as usize],
                    Some(_) => t[a.0 as usize],
                    None if t[a.0 as usize] == t[b.0 as usize] => t[a.0 as usize],
                    None => None,
                }
            }
            Op::If { cond, ref ops } => match t[cond.0 as usize] {
                Some(0) => {}
                Some(_) => run(ops, c, t, out, load, certain),
                None => run(ops, c, t, out, load, false),
            },
        }
    }
}
