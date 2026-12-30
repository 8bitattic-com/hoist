//! Console-agnostic intermediate representation (IR).
//!
//! Every guest CPU is described as a translation from one machine instruction
//! to one [`Inst`]: a short list of [`Op`]s over temporaries and guest
//! registers, followed by an [`Exit`] that says where control goes next.
//!
//! The same IR feeds every consumer, so they cannot disagree about semantics:
//! the interpreter (`hoist-interp`) executes it, the code generator
//! (`hoist-codegen`) turns it into Rust, and code discovery evaluates it for
//! constant jump targets.
//!
//! Conventions:
//! - Temporaries and register values are `u32`. Arithmetic wraps at 32 bits;
//!   lifters mask explicitly where the guest is narrower.
//! - CPUs with 64-bit registers also have 64-bit values: a register wider
//!   than 32 bits, a [`Size::Dword`] load, [`Op::Const64`], [`Op::Bin64`]
//!   and [`Op::Ext`] give a `u64`, and [`Op::Trunc`] goes back. Every other
//!   op takes and gives `u32`; [`Inst::wide`] says which temporaries are
//!   which. Consoles with no register over 32 bits never see a `u64`.
//! - Writing a register masks the value to that register's declared width.
//! - Comparison ops produce 0 or 1.
//! - Loads of a [`Size`] zero-extend. The console's bus decides the byte
//!   order; the interpreter's default accessors are little-endian.

mod builder;

pub use builder::Builder;

/// Index of a guest register in the ISA's register file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Reg(pub u16);

/// Index of a temporary within one [`Inst`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Temp(pub u16);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    And,
    Or,
    Xor,
    /// Logical shift left; shift amounts of 32 or more give 0.
    Shl,
    /// Logical shift right; shift amounts of 32 or more give 0.
    Shr,
    Eq,
    /// Unsigned less-than.
    LtU,
    /// Unsigned greater-than.
    GtU,
    /// Signed less-than.
    LtS,
    /// Arithmetic shift right; shift amounts of 32 or more give the sign.
    Sar,
    /// The low 32 bits of the product.
    Mul,
    /// The high 32 bits of the unsigned 64-bit product.
    MulHiU,
    /// The high 32 bits of the signed 64-bit product.
    MulHiS,
    /// Unsigned quotient; dividing by 0 gives `u32::MAX`.
    DivU,
    /// Unsigned remainder; dividing by 0 gives the dividend.
    RemU,
    /// Signed quotient. Dividing by 0 gives -1 for a dividend of 0 or more,
    /// else 1; `i32::MIN / -1` gives `i32::MIN` (as a MIPS CPU does).
    DivS,
    /// Signed remainder; dividing by 0 gives the dividend, `i32::MIN % -1` gives 0.
    RemS,
}

impl BinOp {
    /// The op on 64-bit values ([`Op::Bin64`]): shifts saturate at 64 rather
    /// than 32, `MulHiU` and `MulHiS` give the high 64 bits of the 128-bit
    /// product, and the signed ops treat their operands as `i64`.
    pub fn eval64(self, a: u64, b: u64) -> u64 {
        match self {
            BinOp::Add => a.wrapping_add(b),
            BinOp::Sub => a.wrapping_sub(b),
            BinOp::And => a & b,
            BinOp::Or => a | b,
            BinOp::Xor => a ^ b,
            BinOp::Shl => a.checked_shl(b.min(64) as u32).unwrap_or(0),
            BinOp::Shr => a.checked_shr(b.min(64) as u32).unwrap_or(0),
            BinOp::Eq => (a == b) as u64,
            BinOp::LtU => (a < b) as u64,
            BinOp::GtU => (a > b) as u64,
            BinOp::LtS => ((a as i64) < (b as i64)) as u64,
            BinOp::Sar => ((a as i64) >> b.min(63)) as u64,
            BinOp::Mul => a.wrapping_mul(b),
            BinOp::MulHiU => ((a as u128 * b as u128) >> 64) as u64,
            BinOp::MulHiS => ((a as i64 as i128 * b as i64 as i128) >> 64) as u64,
            BinOp::DivU => a.checked_div(b).unwrap_or(u64::MAX),
            BinOp::RemU => a.checked_rem(b).unwrap_or(a),
            BinOp::DivS => match b {
                0 if (a as i64) < 0 => 1,
                0 => u64::MAX,
                _ => (a as i64).wrapping_div(b as i64) as u64,
            },
            BinOp::RemS => match b {
                0 => a,
                _ => (a as i64).wrapping_rem(b as i64) as u64,
            },
        }
    }

    pub fn eval(self, a: u32, b: u32) -> u32 {
        match self {
            BinOp::Add => a.wrapping_add(b),
            BinOp::Sub => a.wrapping_sub(b),
            BinOp::And => a & b,
            BinOp::Or => a | b,
            BinOp::Xor => a ^ b,
            BinOp::Shl => a.checked_shl(b).unwrap_or(0),
            BinOp::Shr => a.checked_shr(b).unwrap_or(0),
            BinOp::Eq => (a == b) as u32,
            BinOp::LtU => (a < b) as u32,
            BinOp::GtU => (a > b) as u32,
            BinOp::LtS => ((a as i32) < (b as i32)) as u32,
            BinOp::Sar => ((a as i32) >> b.min(31)) as u32,
            BinOp::Mul => a.wrapping_mul(b),
            BinOp::MulHiU => ((a as u64 * b as u64) >> 32) as u32,
            BinOp::MulHiS => ((a as i32 as i64 * b as i32 as i64) >> 32) as u32,
            BinOp::DivU => a.checked_div(b).unwrap_or(u32::MAX),
            BinOp::RemU => a.checked_rem(b).unwrap_or(a),
            BinOp::DivS => match b {
                0 if (a as i32) < 0 => 1,
                0 => u32::MAX,
                _ => (a as i32).wrapping_div(b as i32) as u32,
            },
            BinOp::RemS => match b {
                0 => a,
                _ => (a as i32).wrapping_rem(b as i32) as u32,
            },
        }
    }
}

/// Width of a memory access.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Size {
    Byte,
    Half,
    Word,
    /// Eight bytes, loaded and stored as a `u64`.
    Dword,
}

impl Size {
    pub const fn bytes(self) -> u32 {
        match self {
            Size::Byte => 1,
            Size::Half => 2,
            Size::Word => 4,
            Size::Dword => 8,
        }
    }

    pub const fn bits(self) -> u32 {
        self.bytes() * 8
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Op {
    Const {
        dst: Temp,
        value: u32,
    },
    /// A 64-bit constant.
    Const64 {
        dst: Temp,
        value: u64,
    },
    Get {
        dst: Temp,
        reg: Reg,
    },
    Set {
        reg: Reg,
        src: Temp,
    },
    /// Read `size` bytes, zero-extended.
    Load {
        dst: Temp,
        addr: Temp,
        size: Size,
    },
    /// Write the low `size` bytes of `src`.
    Store {
        addr: Temp,
        src: Temp,
        size: Size,
    },
    Bin {
        dst: Temp,
        op: BinOp,
        a: Temp,
        b: Temp,
    },
    /// `op` on two 64-bit values, giving a 64-bit value (comparisons too);
    /// see [`BinOp::eval64`].
    Bin64 {
        dst: Temp,
        op: BinOp,
        a: Temp,
        b: Temp,
    },
    /// Widen a 32-bit value to 64 bits, copying its sign bit up when `signed`.
    Ext {
        dst: Temp,
        src: Temp,
        signed: bool,
    },
    /// The low 32 bits of a 64-bit value.
    Trunc {
        dst: Temp,
        src: Temp,
    },
    /// `dst = if cond != 0 { a } else { b }`, as wide as `a` and `b`.
    Select {
        dst: Temp,
        cond: Temp,
        a: Temp,
        b: Temp,
    },
    /// Run `ops` only when `cond != 0` (for example, the stack pops of a conditional return).
    If {
        cond: Temp,
        ops: Vec<Op>,
    },
    /// A console-defined operation with side effects, such as a
    /// coprocessor command: function `func` of the console's runtime, given
    /// `args`, giving `dst` (0 if it gives nothing).
    Call {
        dst: Temp,
        func: u16,
        args: Vec<Temp>,
    },
}

impl Op {
    /// The temporary the op sets.
    pub fn dst(&self) -> Option<Temp> {
        match *self {
            Op::Const { dst, .. }
            | Op::Const64 { dst, .. }
            | Op::Get { dst, .. }
            | Op::Load { dst, .. }
            | Op::Bin { dst, .. }
            | Op::Bin64 { dst, .. }
            | Op::Ext { dst, .. }
            | Op::Trunc { dst, .. }
            | Op::Select { dst, .. }
            | Op::Call { dst, .. } => Some(dst),
            Op::Set { .. } | Op::Store { .. } | Op::If { .. } => None,
        }
    }
}

/// Whether `is` holds for any of `ops`, or of those inside an [`Op::If`].
pub fn any(ops: &[Op], is: impl Fn(&Op) -> bool + Copy) -> bool {
    ops.iter().any(|op| match op {
        Op::If { ops, .. } => any(ops, is),
        _ => is(op),
    })
}

/// Whether the ops write any of `regs`.
pub fn sets(ops: &[Op], regs: &[Reg]) -> bool {
    any(
        ops,
        |op| matches!(op, Op::Set { reg, .. } if regs.contains(reg)),
    )
}

/// What kind of control transfer an exit is. Code discovery follows calls and
/// stops at returns, and code generation treats a return from an interrupt
/// specially; it does not change what the instruction does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JumpKind {
    Jump,
    /// A subroutine call. `ret` is where the callee returns to.
    Call {
        ret: u32,
    },
    Return,
    /// Return that also re-enables interrupts, or similar.
    ReturnFromInterrupt,
}

/// Where control goes after an instruction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Exit {
    /// Continue at `addr + len`.
    Next,
    /// Unconditional transfer to the address in `target`.
    Jump { target: Temp, kind: JumpKind },
    /// Transfer to `target` when `cond != 0`, otherwise continue at `addr + len`.
    /// A taken branch costs `taken_cycles` more than the instruction's base `cycles`.
    Branch {
        cond: Temp,
        target: Temp,
        kind: JumpKind,
        taken_cycles: u32,
    },
    /// Stop executing until an interrupt arrives.
    Halt,
    /// Low-power stop (the console defines what wakes it).
    Stop,
    /// The opcode has no defined behaviour on this CPU.
    Illegal,
}

impl Exit {
    /// Whether it always goes to its target, as a `kind`.
    pub fn is_jump(&self, kind: JumpKind) -> bool {
        matches!(self, Exit::Jump { kind: k, .. } if *k == kind)
    }
}

/// One guest instruction, lifted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inst {
    pub addr: u32,
    /// Encoded length in bytes.
    pub len: u32,
    /// Base cost in the CPU's clock units (T-cycles on the Game Boy).
    pub cycles: u32,
    /// Assembly text: a comment in generated code, and what tells apart a few
    /// instructions that builds treat specially.
    pub asm: String,
    pub ops: Vec<Op>,
    pub exit: Exit,
    /// Number of temporaries used.
    pub temps: u16,
}

impl Inst {
    pub fn next_addr(&self) -> u32 {
        self.addr.wrapping_add(self.len)
    }

    /// Which temporaries hold 64-bit values, given the CPU's `registers`.
    pub fn wide(&self, registers: &[RegInfo]) -> Vec<bool> {
        fn walk(ops: &[Op], registers: &[RegInfo], w: &mut [bool]) {
            for op in ops {
                match *op {
                    Op::Const64 { dst, .. } | Op::Bin64 { dst, .. } | Op::Ext { dst, .. } => {
                        w[dst.0 as usize] = true
                    }
                    Op::Get { dst, reg } => w[dst.0 as usize] = registers[reg.0 as usize].wide(),
                    Op::Load { dst, size, .. } => w[dst.0 as usize] = size == Size::Dword,
                    Op::Select { dst, a, .. } => w[dst.0 as usize] = w[a.0 as usize],
                    Op::If { ref ops, .. } => walk(ops, registers, w),
                    Op::Const { .. }
                    | Op::Set { .. }
                    | Op::Store { .. }
                    | Op::Bin { .. }
                    | Op::Trunc { .. }
                    | Op::Call { .. } => {}
                }
            }
        }
        let mut w = vec![false; self.temps as usize];
        walk(&self.ops, registers, &mut w);
        w
    }
}

/// Static description of a guest register.
#[derive(Debug, Clone, Copy)]
pub struct RegInfo {
    pub bits: u8,
}

impl RegInfo {
    /// The mask of the register's low 32 bits.
    pub const fn mask(&self) -> u32 {
        if self.bits >= 32 {
            u32::MAX
        } else {
            (1u32 << self.bits) - 1
        }
    }

    /// The mask of the whole register.
    pub const fn mask64(&self) -> u64 {
        if self.bits >= 64 {
            u64::MAX
        } else {
            (1u64 << self.bits) - 1
        }
    }

    /// Whether the register holds more than 32 bits, so reads give a `u64`.
    pub const fn wide(&self) -> bool {
        self.bits > 32
    }
}

/// A guest CPU described in IR terms.
pub trait Isa {
    /// The register file. `Reg(i)` refers to `registers()[i]`.
    fn registers(&self) -> &'static [RegInfo];
    /// Lift the instruction at `addr`. `fetch` reads code bytes without side effects.
    fn lift(&self, addr: u32, fetch: &mut dyn FnMut(u32) -> u8) -> Inst;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shifts_saturate() {
        assert_eq!(BinOp::Shl.eval(1, 40), 0);
        assert_eq!(BinOp::Shr.eval(0x80, 7), 1);
        assert_eq!(BinOp::Sar.eval(0x8000_0000, 31), u32::MAX);
        assert_eq!(BinOp::Sar.eval(0x8000_0000, 40), u32::MAX);
    }

    #[test]
    fn mips_arithmetic() {
        let m = (-3i32) as u32;
        assert_eq!(BinOp::LtS.eval(m, 2), 1);
        assert_eq!(BinOp::MulHiS.eval(m, 2), u32::MAX);
        assert_eq!(BinOp::MulHiU.eval(u32::MAX, 2), 1);
        assert_eq!(BinOp::DivU.eval(7, 0), u32::MAX);
        assert_eq!(BinOp::RemU.eval(7, 0), 7);
        assert_eq!(BinOp::DivS.eval(m, 0), 1);
        assert_eq!(BinOp::DivS.eval(3, 0), u32::MAX);
        assert_eq!(BinOp::DivS.eval(0x8000_0000, u32::MAX), 0x8000_0000);
        assert_eq!(BinOp::RemS.eval(0x8000_0000, u32::MAX), 0);
        assert_eq!(BinOp::DivS.eval(m, 2), u32::MAX);
        assert_eq!(BinOp::RemS.eval(m, 2), u32::MAX);
    }

    #[test]
    fn arithmetic_64() {
        let m = (-3i64) as u64;
        assert_eq!(BinOp::Shl.eval64(1, 40), 1 << 40);
        assert_eq!(BinOp::Shl.eval64(1, 64), 0);
        assert_eq!(BinOp::Sar.eval64(1 << 63, 70), u64::MAX);
        assert_eq!(BinOp::LtS.eval64(m, 2), 1);
        assert_eq!(BinOp::MulHiS.eval64(m, 2), u64::MAX);
        assert_eq!(BinOp::MulHiU.eval64(u64::MAX, 2), 1);
        assert_eq!(BinOp::DivS.eval64(1 << 63, u64::MAX), 1 << 63);
        assert_eq!(BinOp::RemS.eval64(1 << 63, u64::MAX), 0);
        assert_eq!(BinOp::DivU.eval64(7, 0), u64::MAX);
    }

    #[test]
    fn widths() {
        let regs = [RegInfo { bits: 64 }, RegInfo { bits: 32 }];
        let mut b = Builder::new();
        let a = b.get(Reg(0));
        let n = b.get(Reg(1));
        let t = b.trunc(a);
        let e = b.ext(n, true);
        let s = b.bin64(BinOp::Add, a, e);
        let addr = b.konst(0);
        let d = b.load_sized(addr, Size::Dword);
        let inst = b.finish(0, 4, 1, "t".into(), Exit::Next);
        let w = inst.wide(&regs);
        assert!(w[a.0 as usize] && !w[n.0 as usize] && !w[t.0 as usize]);
        assert!(w[e.0 as usize] && w[s.0 as usize] && w[d.0 as usize]);
        assert!(!w[addr.0 as usize]);
    }

    #[test]
    fn reg_masks() {
        assert_eq!(RegInfo { bits: 8 }.mask(), 0xFF);
        assert_eq!(RegInfo { bits: 32 }.mask(), u32::MAX);
        assert_eq!(RegInfo { bits: 1 }.mask(), 1);
        assert_eq!(RegInfo { bits: 64 }.mask(), u32::MAX);
        assert_eq!(RegInfo { bits: 64 }.mask64(), u64::MAX);
        assert_eq!(RegInfo { bits: 40 }.mask64(), (1 << 40) - 1);
    }
}
