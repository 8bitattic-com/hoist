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
//! - Writing a register masks the value to that register's declared width.
//! - Comparison ops produce 0 or 1.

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
}

impl BinOp {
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
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Op {
    Const {
        dst: Temp,
        value: u32,
    },
    Get {
        dst: Temp,
        reg: Reg,
    },
    Set {
        reg: Reg,
        src: Temp,
    },
    /// Read one byte.
    Load {
        dst: Temp,
        addr: Temp,
    },
    /// Write the low byte of `src`.
    Store {
        addr: Temp,
        src: Temp,
    },
    Bin {
        dst: Temp,
        op: BinOp,
        a: Temp,
        b: Temp,
    },
    /// `dst = if cond != 0 { a } else { b }`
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
#[derive(Debug, PartialEq, Eq)]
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
    /// Whether execution can fall through to the next instruction.
    pub fn falls_through(&self) -> bool {
        matches!(
            self,
            Exit::Next | Exit::Branch { .. } | Exit::Halt | Exit::Stop
        )
    }
}

/// One guest instruction, lifted.
#[derive(Debug, PartialEq, Eq)]
pub struct Inst {
    pub addr: u32,
    /// Encoded length in bytes.
    pub len: u32,
    /// Base cost in the CPU's clock units (T-cycles on the Game Boy).
    pub cycles: u32,
    /// Assembly text, written into generated code as a comment.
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
}

/// Static description of a guest register.
#[derive(Debug, Clone, Copy)]
pub struct RegInfo {
    pub bits: u8,
}

impl RegInfo {
    pub const fn mask(&self) -> u32 {
        if self.bits >= 32 {
            u32::MAX
        } else {
            (1u32 << self.bits) - 1
        }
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
    }

    #[test]
    fn reg_masks() {
        assert_eq!(RegInfo { bits: 8 }.mask(), 0xFF);
        assert_eq!(RegInfo { bits: 32 }.mask(), u32::MAX);
        assert_eq!(RegInfo { bits: 1 }.mask(), 1);
    }
}
