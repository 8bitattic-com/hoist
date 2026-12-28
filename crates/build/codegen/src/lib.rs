//! Console-agnostic code generation: hoist IR to Rust source.
//!
//! The generator writes Rust rather than WASM directly. The Rust compiler (LLVM)
//! then does register allocation, constant folding, dead flag elimination
//! and the rest, and the same source can be built natively to test it
//! against the interpreter.
//!
//! This crate knows the IR, and code discovery's description of code copied
//! to RAM, but no console. [`emit_ops`] turns one instruction's ops
//! into Rust; [`regions`] lays a whole program out as region functions;
//! [`ram_code`] does what code compiled by pages of RAM needs.
//! Guest register `n` is the local `r{n}`. A console supplies a [`Target`]
//! that says how memory is accessed, and a [`regions::Space`] for what its
//! CPU needs at instruction boundaries.

pub mod ram_code;
pub mod regions;

use hoist_ir::{BinOp, Inst, Op, Reg, RegInfo, Size, Temp};
use std::fmt::{self, Write};

/// A value in generated code: a constant known at build time, or a Rust
/// expression of type `u32` (or `u64`, for a 64-bit temporary).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Val {
    Const(u32),
    Const64(u64),
    Expr(String),
}

impl Val {
    /// The value, when it is a 32-bit constant.
    pub fn konst(&self) -> Option<u32> {
        match self {
            Val::Const(v) => Some(*v),
            _ => None,
        }
    }

    /// The value, when it is a 64-bit constant.
    pub fn konst64(&self) -> Option<u64> {
        match self {
            Val::Const64(v) => Some(*v),
            _ => None,
        }
    }
}

impl fmt::Display for Val {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Val::Const(v) if *v < 10 => write!(f, "{v}u32"),
            Val::Const(v) => write!(f, "{v:#x}u32"),
            Val::Const64(v) if *v < 10 => write!(f, "{v}u64"),
            Val::Const64(v) => write!(f, "{v:#x}u64"),
            Val::Expr(e) => f.write_str(e),
        }
    }
}

/// How the console's generated code reaches memory.
pub trait Target {
    /// A `u32` expression that loads `size` bytes at `addr` (a `u64` one
    /// for [`Size::Dword`]). CPUs with an 8-bit bus only load bytes.
    fn load(&self, addr: &Val, size: Size) -> String;
    /// A statement (without `;`) that stores the low `size` bytes of `value`
    /// (a `u64` for [`Size::Dword`]) to `addr`.
    fn store(&self, addr: &Val, value: &Val, size: Size) -> String;
    /// A `u32` expression that calls the console's function `func`
    /// ([`Op::Call`]). CPUs without any never call it.
    fn call(&self, func: u16, _args: &[Val]) -> String {
        panic!("this console has no function {func}")
    }
    /// A statement (without `;`) for a function called only for its effect,
    /// whose value is always 0. None for the ones [`Target::call`] is for.
    /// Rust checks a function's code once per local that nothing reads, so
    /// this keeps large regions quick to compile.
    fn effect(&self, _func: u16, _args: &[Val]) -> Option<String> {
        None
    }
}

/// The Rust code for one instruction's ops, plus how to refer to its temporaries afterwards.
pub struct Emitted {
    pub code: String,
    vals: Vec<Option<Val>>,
}

impl Emitted {
    /// The value of a temporary after the ops ran (for the exit's target or condition).
    pub fn val(&self, t: Temp) -> Val {
        self.vals[t.0 as usize]
            .clone()
            .unwrap_or_else(|| Val::Expr(temp_name(t)))
    }
}

fn temp_name(t: Temp) -> String {
    format!("t{}", t.0)
}

/// The local a region keeps guest register `reg` in.
pub fn reg_name(reg: Reg) -> String {
    format!("r{}", reg.0)
}

/// How often each temporary is assigned, and whether only at the top level.
fn count_defs(ops: &[Op], depth: u32, defs: &mut [(u32, bool)]) {
    for op in ops {
        let dst = match op {
            Op::Const { dst, .. }
            | Op::Const64 { dst, .. }
            | Op::Bin64 { dst, .. }
            | Op::Ext { dst, .. }
            | Op::Trunc { dst, .. }
            | Op::Get { dst, .. }
            | Op::Load { dst, .. }
            | Op::Call { dst, .. }
            | Op::Bin { dst, .. }
            | Op::Select { dst, .. } => Some(*dst),
            Op::If { ops, .. } => {
                count_defs(ops, depth + 1, defs);
                None
            }
            Op::Set { .. } | Op::Store { .. } => None,
        };
        if let Some(d) = dst {
            let e = &mut defs[d.0 as usize];
            e.0 += 1;
            if depth > 0 {
                e.1 = false;
            }
        }
    }
}

/// `op` as a value for one local: never in parentheses, which it doesn't need
/// there. Looking at whether to warn of those, allowed or not, takes rustc a
/// copy of the rest of the file each time.
fn bin_expr(op: BinOp, a: &Val, b: &Val) -> Val {
    if let (Some(x), Some(y)) = (a.konst(), b.konst()) {
        return Val::Const(op.eval(x, y));
    }
    let e = match op {
        BinOp::Add => format!("{a}.wrapping_add({b})"),
        BinOp::Sub => format!("{a}.wrapping_sub({b})"),
        BinOp::And => format!("{a} & {b}"),
        BinOp::Or => format!("{a} | {b}"),
        BinOp::Xor => format!("{a} ^ {b}"),
        BinOp::Shl => match b.konst() {
            Some(k) if k < 32 => format!("{a} << {k}"),
            Some(_) => return Val::Const(0),
            None => format!("{a}.checked_shl({b}).unwrap_or(0)"),
        },
        BinOp::Shr => match b.konst() {
            Some(k) if k < 32 => format!("{a} >> {k}"),
            Some(_) => return Val::Const(0),
            None => format!("{a}.checked_shr({b}).unwrap_or(0)"),
        },
        BinOp::Eq => format!("(({a}) == ({b})) as u32"),
        BinOp::LtU => format!("(({a}) < ({b})) as u32"),
        BinOp::GtU => format!("(({a}) > ({b})) as u32"),
        BinOp::LtS => format!("((({a}) as i32) < (({b}) as i32)) as u32"),
        BinOp::Sar => match b.konst() {
            Some(k) => format!("((({a}) as i32) >> {}) as u32", k.min(31)),
            None => format!("((({a}) as i32) >> ({b}).min(31)) as u32"),
        },
        BinOp::Mul => format!("{a}.wrapping_mul({b})"),
        BinOp::MulHiU => format!("((({a}) as u64 * ({b}) as u64) >> 32) as u32"),
        BinOp::MulHiS => {
            format!("((({a}) as i32 as i64 * ({b}) as i32 as i64) >> 32) as u32")
        }
        // As the IR defines dividing by 0, which is as a MIPS CPU does.
        BinOp::DivU => format!("({a}).checked_div({b}).unwrap_or(u32::MAX)"),
        BinOp::RemU => format!("match ({a}, {b}) {{ (x, 0) => x, (x, y) => x % y }}"),
        BinOp::DivS => format!(
            "match ({a}, {b}) {{ (x, 0) => if (x as i32) < 0 {{ 1 }} else {{ u32::MAX }}, (x, y) => (x as i32).wrapping_div(y as i32) as u32 }}"
        ),
        BinOp::RemS => format!(
            "match ({a}, {b}) {{ (x, 0) => x, (x, y) => (x as i32).wrapping_rem(y as i32) as u32 }}"
        ),
    };
    Val::Expr(e)
}

/// [`bin_expr`] on 64-bit values, as [`BinOp::eval64`] defines it.
fn bin64_expr(op: BinOp, a: &Val, b: &Val) -> Val {
    if let (Some(x), Some(y)) = (a.konst64(), b.konst64()) {
        return Val::Const64(op.eval64(x, y));
    }
    let e = match op {
        BinOp::Add => format!("{a}.wrapping_add({b})"),
        BinOp::Sub => format!("{a}.wrapping_sub({b})"),
        BinOp::And => format!("{a} & {b}"),
        BinOp::Or => format!("{a} | {b}"),
        BinOp::Xor => format!("{a} ^ {b}"),
        BinOp::Shl => match b.konst64() {
            Some(k) if k < 64 => format!("{a} << {k}"),
            Some(_) => return Val::Const64(0),
            None => format!("{a}.checked_shl(({b}).min(64) as u32).unwrap_or(0)"),
        },
        BinOp::Shr => match b.konst64() {
            Some(k) if k < 64 => format!("{a} >> {k}"),
            Some(_) => return Val::Const64(0),
            None => format!("{a}.checked_shr(({b}).min(64) as u32).unwrap_or(0)"),
        },
        BinOp::Eq => format!("(({a}) == ({b})) as u64"),
        BinOp::LtU => format!("(({a}) < ({b})) as u64"),
        BinOp::GtU => format!("(({a}) > ({b})) as u64"),
        BinOp::LtS => format!("((({a}) as i64) < (({b}) as i64)) as u64"),
        BinOp::Sar => match b.konst64() {
            Some(k) => format!("((({a}) as i64) >> {}) as u64", k.min(63)),
            None => format!("((({a}) as i64) >> ({b}).min(63)) as u64"),
        },
        BinOp::Mul => format!("{a}.wrapping_mul({b})"),
        BinOp::MulHiU => format!("((({a}) as u128 * ({b}) as u128) >> 64) as u64"),
        BinOp::MulHiS => {
            format!("((({a}) as i64 as i128 * ({b}) as i64 as i128) >> 64) as u64")
        }
        BinOp::DivU => format!("({a}).checked_div({b}).unwrap_or(u64::MAX)"),
        BinOp::RemU => format!("match ({a}, {b}) {{ (x, 0) => x, (x, y) => x % y }}"),
        BinOp::DivS => format!(
            "match ({a}, {b}) {{ (x, 0) => if (x as i64) < 0 {{ 1 }} else {{ u64::MAX }}, (x, y) => (x as i64).wrapping_div(y as i64) as u64 }}"
        ),
        BinOp::RemS => format!(
            "match ({a}, {b}) {{ (x, 0) => x, (x, y) => (x as i64).wrapping_rem(y as i64) as u64 }}"
        ),
    };
    Val::Expr(e)
}

struct Gen<'t> {
    target: &'t dyn Target,
    registers: &'t [RegInfo],
    defs: Vec<(u32, bool)>,
    /// Which temporaries are `u64`.
    wide: Vec<bool>,
    vals: Vec<Option<Val>>,
    out: String,
}

impl Gen<'_> {
    fn val(&self, t: Temp) -> Val {
        self.vals[t.0 as usize]
            .clone()
            .unwrap_or_else(|| Val::Expr(temp_name(t)))
    }

    /// Whether `t` is assigned once, outside any `If`: it can be a `let` or a constant.
    fn single(&self, t: Temp) -> bool {
        let (n, top) = self.defs[t.0 as usize];
        n == 1 && top
    }

    fn ty(&self, t: Temp) -> &'static str {
        if self.wide[t.0 as usize] {
            "u64"
        } else {
            "u32"
        }
    }

    fn define(&mut self, indent: &str, dst: Temp, v: Val) {
        if self.single(dst) {
            match v {
                Val::Const(_) | Val::Const64(_) => self.vals[dst.0 as usize] = Some(v),
                Val::Expr(e) => {
                    let ty = self.ty(dst);
                    let _ = writeln!(self.out, "{indent}let {}: {ty} = {e};", temp_name(dst));
                }
            }
        } else {
            let _ = writeln!(self.out, "{indent}{} = {v};", temp_name(dst));
        }
    }

    fn ops(&mut self, ops: &[Op], indent: &str) {
        for op in ops {
            match op {
                Op::Const { dst, value } => self.define(indent, *dst, Val::Const(*value)),
                Op::Const64 { dst, value } => self.define(indent, *dst, Val::Const64(*value)),
                Op::Get { dst, reg } => {
                    self.define(indent, *dst, Val::Expr(reg_name(*reg)));
                }
                Op::Set { reg, src } => {
                    let info = self.registers[reg.0 as usize];
                    let place = reg_name(*reg);
                    let v = if info.wide() {
                        let mask = info.mask64();
                        match self.val(*src) {
                            Val::Const64(c) => Val::Const64(c & mask).to_string(),
                            e if mask == u64::MAX => e.to_string(),
                            e => format!("{e} & {mask:#x}"),
                        }
                    } else {
                        let mask = info.mask();
                        match self.val(*src) {
                            Val::Const(c) => Val::Const(c & mask).to_string(),
                            e if mask == u32::MAX => e.to_string(),
                            e => format!("{e} & {mask:#x}"),
                        }
                    };
                    let _ = writeln!(self.out, "{indent}{place} = {v};");
                }
                Op::Load { dst, addr, size } => {
                    let e = self.target.load(&self.val(*addr), *size);
                    self.define(indent, *dst, Val::Expr(e));
                }
                Op::Store { addr, src, size } => {
                    let s = self.target.store(&self.val(*addr), &self.val(*src), *size);
                    let _ = writeln!(self.out, "{indent}{s};");
                }
                Op::Call { dst, func, args } => {
                    let args: Vec<Val> = args.iter().map(|a| self.val(*a)).collect();
                    if let Some(s) = self.target.effect(*func, &args) {
                        let _ = writeln!(self.out, "{indent}{s};");
                        self.define(indent, *dst, Val::Const(0));
                        continue;
                    }
                    let e = self.target.call(*func, &args);
                    // Always a statement of its own: calls have side effects.
                    if self.single(*dst) {
                        let _ = writeln!(self.out, "{indent}let {}: u32 = {e};", temp_name(*dst));
                    } else {
                        let _ = writeln!(self.out, "{indent}{} = {e};", temp_name(*dst));
                    }
                }
                Op::Bin { dst, op, a, b } => {
                    let v = bin_expr(*op, &self.val(*a), &self.val(*b));
                    self.define(indent, *dst, v);
                }
                Op::Bin64 { dst, op, a, b } => {
                    let v = bin64_expr(*op, &self.val(*a), &self.val(*b));
                    self.define(indent, *dst, v);
                }
                Op::Ext { dst, src, signed } => {
                    let v = match (self.val(*src), signed) {
                        (Val::Const(c), true) => Val::Const64(c as i32 as u64),
                        (Val::Const(c), false) => Val::Const64(c as u64),
                        (e, true) => Val::Expr(format!("({e}) as i32 as u64")),
                        (e, false) => Val::Expr(format!("({e}) as u64")),
                    };
                    self.define(indent, *dst, v);
                }
                Op::Trunc { dst, src } => {
                    let v = match self.val(*src) {
                        Val::Const64(c) => Val::Const(c as u32),
                        e => Val::Expr(format!("({e}) as u32")),
                    };
                    self.define(indent, *dst, v);
                }
                Op::Select { dst, cond, a, b } => {
                    let v = match self.val(*cond).konst() {
                        Some(0) => self.val(*b),
                        Some(_) => self.val(*a),
                        None => Val::Expr(format!(
                            "if {} != 0 {{ {} }} else {{ {} }}",
                            self.val(*cond),
                            self.val(*a),
                            self.val(*b)
                        )),
                    };
                    self.define(indent, *dst, v);
                }
                Op::If { cond, ops } => match self.val(*cond).konst() {
                    Some(0) => {}
                    Some(_) => self.ops(ops, indent),
                    None => {
                        let _ = writeln!(self.out, "{indent}if {} != 0 {{", self.val(*cond));
                        let inner = format!("{indent}    ");
                        self.ops(ops, &inner);
                        let _ = writeln!(self.out, "{indent}}}");
                    }
                },
            }
        }
    }
}

/// Emit the ops of one instruction as Rust statements. `registers` is the
/// CPU's register file, whose widths mask register writes.
pub fn emit_ops(inst: &Inst, target: &dyn Target, registers: &[RegInfo], indent: &str) -> Emitted {
    let n = inst.temps as usize;
    let mut defs = vec![(0u32, true); n];
    count_defs(&inst.ops, 0, &mut defs);
    let mut g = Gen {
        target,
        registers,
        defs,
        wide: inst.wide(registers),
        vals: vec![None; n],
        out: String::new(),
    };
    // Temporaries assigned inside an `If` (or more than once) are plain mutable locals.
    let multi: Vec<String> = (0..n)
        .filter(|&i| g.defs[i].0 > 0 && !(g.defs[i].0 == 1 && g.defs[i].1))
        .map(|i| {
            let t = Temp(i as u16);
            format!("let mut {}: {} = 0;", temp_name(t), g.ty(t))
        })
        .collect();
    if !multi.is_empty() {
        let _ = writeln!(g.out, "{indent}{}", multi.join(" "));
    }
    g.ops(&inst.ops, indent);
    Emitted {
        code: g.out,
        vals: g.vals,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hoist_ir::{Builder, Exit};

    struct T;
    impl Target for T {
        fn load(&self, addr: &Val, size: Size) -> String {
            match size {
                Size::Dword => format!("rd64({addr})"),
                _ => format!("rd({addr})"),
            }
        }
        fn store(&self, addr: &Val, value: &Val, _size: Size) -> String {
            format!("wr({addr}, {value})")
        }
    }

    #[test]
    fn folds_constants() {
        let mut b = Builder::new();
        let x = b.konst(2);
        let y = b.add_k(x, 3);
        let v = b.load(y);
        let a = b.get(Reg(0));
        let s = b.add(a, v);
        b.set(Reg(0), s);
        let inst = b.finish(0, 1, 4, "t".into(), Exit::Next);
        let e = emit_ops(&inst, &T, &[RegInfo { bits: 8 }], "");
        assert!(e.code.contains("rd(5u32)"), "{}", e.code);
        assert!(
            e.code.contains("r0 = ") && e.code.contains("& 0xff"),
            "{}",
            e.code
        );
    }

    /// Such as `(a & b)` but not `(a) as u32`: see [`bin_expr`].
    fn in_parentheses(e: &str) -> bool {
        let mut depth = 0;
        let end = e.find(|c| {
            depth += (c == '(') as i32 - (c == ')') as i32;
            depth == 0
        });
        end.is_some_and(|end| end > 0 && end + 1 == e.len())
    }

    #[test]
    fn values_are_not_in_parentheses() {
        assert!(in_parentheses("((a) & b)") && !in_parentheses("(a) & (b)"));
        let ops = [
            [BinOp::Add, BinOp::Sub, BinOp::And, BinOp::Or, BinOp::Xor],
            [BinOp::Shl, BinOp::Shr, BinOp::Sar, BinOp::Eq, BinOp::LtU],
            [
                BinOp::GtU,
                BinOp::LtS,
                BinOp::Mul,
                BinOp::MulHiU,
                BinOp::MulHiS,
            ],
            [
                BinOp::DivU,
                BinOp::RemU,
                BinOp::DivS,
                BinOp::RemS,
                BinOp::Add,
            ],
        ];
        let mut b = Builder::new();
        for op in ops.into_iter().flatten() {
            for constant in [false, true] {
                let x = b.get(Reg(0));
                let y = if constant { b.konst(3) } else { b.get(Reg(1)) };
                let narrow = b.bin(op, x, y);
                b.set(Reg(0), narrow);
                let (x, y) = (b.ext(x, true), b.ext(y, false));
                let wide = b.bin64(op, x, y);
                let narrow = b.trunc(wide);
                b.set(Reg(1), narrow);
            }
        }
        let inst = b.finish(0, 4, 1, "t".into(), Exit::Next);
        let code = emit_ops(&inst, &T, &[RegInfo { bits: 32 }; 2], "").code;
        for line in code.lines() {
            let (_, value) = line.trim_end_matches(';').split_once(" = ").unwrap();
            assert!(!in_parentheses(value), "{line}");
        }
    }

    #[test]
    fn effects_are_statements() {
        struct E;
        impl Target for E {
            fn load(&self, addr: &Val, size: Size) -> String {
                T.load(addr, size)
            }
            fn store(&self, addr: &Val, value: &Val, size: Size) -> String {
                T.store(addr, value, size)
            }
            fn call(&self, func: u16, _args: &[Val]) -> String {
                format!("ask{func}()")
            }
            fn effect(&self, func: u16, args: &[Val]) -> Option<String> {
                (func == 0).then(|| format!("tick({})", args[0]))
            }
        }
        let mut b = Builder::new();
        let k = b.konst(3);
        let zero = b.call(0, &[k]);
        let v = b.call(1, &[]);
        let s = b.add(v, zero);
        b.set(Reg(0), s);
        let inst = b.finish(0, 4, 1, "t".into(), Exit::Next);
        let c = emit_ops(&inst, &E, &[RegInfo { bits: 32 }], "").code;
        assert_eq!(
            c,
            "tick(3u32);\nlet t2: u32 = ask1();\nlet t3: u32 = t2.wrapping_add(0u32);\nr0 = t3;\n"
        );
    }

    #[test]
    fn wide_values() {
        let regs = [RegInfo { bits: 64 }, RegInfo { bits: 32 }];
        let mut b = Builder::new();
        let k = b.konst(0xFFFF_8000);
        let e = b.ext(k, true);
        let a = b.get(Reg(0));
        let s = b.bin64(BinOp::Add, a, e);
        b.set(Reg(0), s);
        let lo = b.trunc(s);
        b.set(Reg(1), lo);
        let addr = b.konst(8);
        let d = b.load_sized(addr, Size::Dword);
        let sh = b.konst64(32);
        let hi = b.bin64(BinOp::Shr, d, sh);
        let hi = b.trunc(hi);
        b.set(Reg(1), hi);
        let inst = b.finish(0, 4, 1, "t".into(), Exit::Next);
        let e = emit_ops(&inst, &T, &regs, "");
        let c = &e.code;
        assert!(
            c.contains("t3: u64 = t2.wrapping_add(0xffffffffffff8000u64);"),
            "{c}"
        );
        assert!(c.contains("t4: u32 = (t3) as u32;"), "{c}");
        assert!(c.contains("t6: u64 = rd64(8u32);"), "{c}");
        assert!(c.contains("t8: u64 = t6 >> 32;"), "{c}");
        assert!(c.contains("t9: u32 = (t8) as u32;"), "{c}");
    }
}
