use crate::{BinOp, Exit, Inst, JumpKind, Op, Reg, Size, Temp};

/// Helper for writing lifters: allocates temporaries and appends ops.
#[derive(Debug)]
pub struct Builder {
    /// Stack of op lists; the last is where new ops go (nested for `If`).
    stack: Vec<Vec<Op>>,
    pending_conds: Vec<Temp>,
    temps: u16,
}

impl Default for Builder {
    fn default() -> Self {
        Self::new()
    }
}

impl Builder {
    pub fn new() -> Self {
        Builder {
            stack: vec![Vec::new()],
            pending_conds: Vec::new(),
            temps: 0,
        }
    }

    fn push(&mut self, op: Op) {
        self.stack.last_mut().expect("builder op stack").push(op);
    }

    pub fn temp(&mut self) -> Temp {
        let t = Temp(self.temps);
        self.temps += 1;
        t
    }

    pub fn konst(&mut self, value: u32) -> Temp {
        let dst = self.temp();
        self.push(Op::Const { dst, value });
        dst
    }

    pub fn konst64(&mut self, value: u64) -> Temp {
        let dst = self.temp();
        self.push(Op::Const64 { dst, value });
        dst
    }

    /// `op` on 64-bit values; see [`Op::Bin64`].
    pub fn bin64(&mut self, op: BinOp, a: Temp, b: Temp) -> Temp {
        let dst = self.temp();
        self.push(Op::Bin64 { dst, op, a, b });
        dst
    }

    /// Widen a 32-bit value to 64 bits, sign-extending when `signed`.
    pub fn ext(&mut self, src: Temp, signed: bool) -> Temp {
        let dst = self.temp();
        self.push(Op::Ext { dst, src, signed });
        dst
    }

    /// The low 32 bits of a 64-bit value.
    pub fn trunc(&mut self, src: Temp) -> Temp {
        let dst = self.temp();
        self.push(Op::Trunc { dst, src });
        dst
    }

    pub fn get(&mut self, reg: Reg) -> Temp {
        let dst = self.temp();
        self.push(Op::Get { dst, reg });
        dst
    }

    pub fn set(&mut self, reg: Reg, src: Temp) {
        self.push(Op::Set { reg, src });
    }

    pub fn set_const(&mut self, reg: Reg, value: u32) {
        let t = self.konst(value);
        self.set(reg, t);
    }

    /// Read the byte at `addr`.
    pub fn load(&mut self, addr: Temp) -> Temp {
        self.load_sized(addr, Size::Byte)
    }

    /// Write the low byte of `src` to `addr`.
    pub fn store(&mut self, addr: Temp, src: Temp) {
        self.store_sized(addr, src, Size::Byte);
    }

    /// Read `size` bytes at `addr`, zero-extended.
    pub fn load_sized(&mut self, addr: Temp, size: Size) -> Temp {
        let dst = self.temp();
        self.push(Op::Load { dst, addr, size });
        dst
    }

    /// Write the low `size` bytes of `src` to `addr`.
    pub fn store_sized(&mut self, addr: Temp, src: Temp, size: Size) {
        self.push(Op::Store { addr, src, size });
    }

    /// Call the console's function `func` with `args`; see [`Op::Call`].
    pub fn call(&mut self, func: u16, args: &[Temp]) -> Temp {
        let dst = self.temp();
        self.push(Op::Call {
            dst,
            func,
            args: args.to_vec(),
        });
        dst
    }

    pub fn bin(&mut self, op: BinOp, a: Temp, b: Temp) -> Temp {
        let dst = self.temp();
        self.push(Op::Bin { dst, op, a, b });
        dst
    }

    /// `op` with a constant right-hand side.
    pub fn bin_k(&mut self, op: BinOp, a: Temp, k: u32) -> Temp {
        let b = self.konst(k);
        self.bin(op, a, b)
    }

    pub fn add(&mut self, a: Temp, b: Temp) -> Temp {
        self.bin(BinOp::Add, a, b)
    }
    pub fn sub(&mut self, a: Temp, b: Temp) -> Temp {
        self.bin(BinOp::Sub, a, b)
    }
    pub fn and(&mut self, a: Temp, b: Temp) -> Temp {
        self.bin(BinOp::And, a, b)
    }
    pub fn or(&mut self, a: Temp, b: Temp) -> Temp {
        self.bin(BinOp::Or, a, b)
    }
    pub fn xor(&mut self, a: Temp, b: Temp) -> Temp {
        self.bin(BinOp::Xor, a, b)
    }
    pub fn and_k(&mut self, a: Temp, k: u32) -> Temp {
        self.bin_k(BinOp::And, a, k)
    }
    pub fn add_k(&mut self, a: Temp, k: u32) -> Temp {
        self.bin_k(BinOp::Add, a, k)
    }
    pub fn shl_k(&mut self, a: Temp, k: u32) -> Temp {
        self.bin_k(BinOp::Shl, a, k)
    }
    pub fn shr_k(&mut self, a: Temp, k: u32) -> Temp {
        self.bin_k(BinOp::Shr, a, k)
    }
    /// 1 if `a == 0`, else 0.
    pub fn is_zero(&mut self, a: Temp) -> Temp {
        self.bin_k(BinOp::Eq, a, 0)
    }
    /// Logical not of a 0/1 value.
    pub fn not1(&mut self, a: Temp) -> Temp {
        self.bin_k(BinOp::Xor, a, 1)
    }

    pub fn select(&mut self, cond: Temp, a: Temp, b: Temp) -> Temp {
        let dst = self.temp();
        self.push(Op::Select { dst, cond, a, b });
        dst
    }

    /// Start a block of ops that run only when `cond != 0`. Close it with [`Builder::end_if`].
    pub fn begin_if(&mut self, cond: Temp) {
        self.stack.push(Vec::new());
        self.pending_conds.push(cond);
    }

    pub fn end_if(&mut self) {
        let ops = self.stack.pop().expect("end_if without begin_if");
        let cond = self.pending_conds.pop().expect("end_if without begin_if");
        self.push(Op::If { cond, ops });
    }

    /// Copy `src` into an existing temporary `dst`.
    pub fn assign(&mut self, dst: Temp, src: Temp) {
        let zero = self.konst(0);
        self.push(Op::Bin {
            dst,
            op: BinOp::Or,
            a: src,
            b: zero,
        });
    }

    pub fn finish(mut self, addr: u32, len: u32, cycles: u32, asm: String, exit: Exit) -> Inst {
        assert!(
            self.stack.len() == 1 && self.pending_conds.is_empty(),
            "begin_if without end_if"
        );
        Inst {
            addr,
            len,
            cycles,
            asm,
            ops: self.stack.pop().unwrap(),
            exit,
            temps: self.temps,
        }
    }

    /// Convenience for a jump to a constant address.
    pub fn jump_to(&mut self, target: u32, kind: JumpKind) -> Exit {
        let t = self.konst(target);
        Exit::Jump { target: t, kind }
    }
}
