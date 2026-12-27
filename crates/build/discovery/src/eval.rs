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
    /// Unknown too when the store may not happen, as what is there then isn't known.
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
                        value: t[src.0 as usize]
                            .filter(|_| certain)
                            .map(|v| (v >> (8 * i) & 0xFF) as u32),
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
                None => {
                    // What it works out holds only if it ran.
                    let before = t.to_vec();
                    run(ops, c, t, out, load, false);
                    for (now, before) in t.iter_mut().zip(before) {
                        *now = now.filter(|_| *now == before);
                    }
                }
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hoist_ir::{Reg, Size, Temp};

    /// Set register 0 and store to $10 from a temporary that is 5, and 7
    /// once an `If` on register 1 has run.
    fn eval_with(flag: Option<u64>) -> (Consts, Evaluated) {
        const FIVE: Temp = Temp(0);
        const FLAG: Temp = Temp(1);
        const ADDR: Temp = Temp(2);
        let seven = Op::Const {
            dst: FIVE,
            value: 7,
        };
        let store = |src| Op::Store {
            addr: ADDR,
            src,
            size: Size::Byte,
        };
        let inst = Inst {
            addr: 0,
            len: 1,
            cycles: 1,
            asm: String::new(),
            ops: vec![
                Op::Const {
                    dst: FIVE,
                    value: 5,
                },
                Op::Const {
                    dst: ADDR,
                    value: 0x10,
                },
                Op::Get {
                    dst: FLAG,
                    reg: Reg(1),
                },
                Op::If {
                    cond: FLAG,
                    ops: vec![seven, store(FIVE)],
                },
                Op::Set {
                    reg: Reg(0),
                    src: FIVE,
                },
            ],
            exit: Exit::Next,
            temps: 3,
        };
        let mut consts = Consts {
            regs: vec![None, flag],
            masks: vec![u64::MAX; 2],
        };
        let out = eval(&inst, &mut consts, &|_| None);
        (consts, out)
    }

    #[test]
    fn what_an_if_that_may_not_run_does_is_unknown() {
        let stored = |value| {
            vec![Store {
                addr: Some(0x10),
                value,
            }]
        };
        let (consts, out) = eval_with(Some(0));
        assert_eq!((consts.regs[0], out.stores), (Some(5), vec![]));
        let (consts, out) = eval_with(Some(1));
        assert_eq!((consts.regs[0], out.stores), (Some(7), stored(Some(7))));
        let (consts, out) = eval_with(None);
        assert_eq!((consts.regs[0], out.stores), (None, stored(None)));
    }
}
