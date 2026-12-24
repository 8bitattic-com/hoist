//! Lifting 68000 instructions to IR.
//!
//! The lifter follows the order the 68000 does things in, keeping time as it
//! goes ([`Lifter::fetch_next`], [`Lifter::idle`], [`Lifter::load`],
//! [`Lifter::store`]), so each access knows when it happens. Registers are
//! written when all of that is done: until then their new values are kept
//! aside, and reading a register gives the one it is about to have.

use crate::{A7, ADDRESS, EXTRA, FC, FN, FV, FX, FZ, M68000, OSP, SYS, a, d, func, sys};
use hoist_ir::{BinOp, Builder, Exit, Inst, JumpKind, Op, Reg, Size, Temp};

/// Exception vectors instructions raise.
const ILLEGAL: u32 = 4;
const ZERO_DIVIDE: u32 = 5;
const CHK: u32 = 6;
const TRAPV: u32 = 7;
const PRIVILEGE: u32 = 8;
const LINE_A: u32 = 10;
const LINE_F: u32 = 11;
const TRAP: u32 = 32;

/// Cycles an exception of an instruction's own takes, unless its microcode
/// does something else first.
const EXCEPTION: u32 = 34;

/// An operand.
#[derive(Clone, Copy)]
enum Ea {
    Data(u32),
    Address(u32),
    Memory(Temp),
    Immediate(Temp),
}

struct Lifter<'f> {
    b: Builder,
    fetch: &'f mut dyn FnMut(u32) -> u8,
    /// The opcode's address.
    addr: u32,
    /// Where the next extension word is.
    pc: u32,
    /// Cycles since the instruction started.
    time: u32,
    /// The constants that hold accesses' times ([`crate::access_time`]),
    /// with when each access starts: known once the instruction's end is.
    accesses: Vec<(Temp, u32)>,
    /// Registers' new values, written at the end.
    new: Vec<(Reg, Temp)>,
    asm: String,
}

/// The mask of a value of `size`.
fn mask(size: Size) -> u32 {
    match size {
        Size::Byte => 0xFF,
        Size::Half => 0xFFFF,
        _ => u32::MAX,
    }
}

fn bits(size: Size) -> u32 {
    size.bytes() * 8
}

fn suffix(size: Size) -> &'static str {
    match size {
        Size::Byte => ".b",
        Size::Half => ".w",
        _ => ".l",
    }
}

/// The size in bits 6 and 7 of most opcodes.
fn size_of(op: u32) -> Option<Size> {
    [Some(Size::Byte), Some(Size::Half), Some(Size::Word), None][(op >> 6 & 3) as usize]
}

const CONDITIONS: [&str; 16] = [
    "t", "f", "hi", "ls", "cc", "cs", "ne", "eq", "vc", "vs", "pl", "mi", "ge", "lt", "gt", "le",
];

/// Kinds of operand an instruction takes, for [`allowed`].
const DATA: u32 = 1;
const ADDRESS_REG: u32 = 2;
/// Memory that can be written.
const ALTERABLE: u32 = 4;
/// Memory at an address: not `(An)+` or `-(An)`.
const CONTROL: u32 = 8;
const PC_RELATIVE: u32 = 16;
const IMMEDIATE: u32 = 32;
const DATA_ALTERABLE: u32 = DATA | ALTERABLE;
const ANY: u32 = DATA | ADDRESS_REG | ALTERABLE | PC_RELATIVE | IMMEDIATE;
const DATA_ANY: u32 = ANY & !ADDRESS_REG;
const CONTROL_ANY: u32 = CONTROL | PC_RELATIVE;

/// Whether the operand `mode` and `reg` name is one of `kinds`.
fn allowed(mode: u32, reg: u32, kinds: u32) -> bool {
    let kind = match (mode, reg) {
        (0, _) => DATA,
        (1, _) => ADDRESS_REG,
        (3 | 4, _) => ALTERABLE,
        (2 | 5 | 6, _) | (7, 0 | 1) => ALTERABLE | CONTROL,
        (7, 2 | 3) => PC_RELATIVE,
        (7, 4) => IMMEDIATE,
        _ => 0,
    };
    kind & kinds != 0
}

impl<'f> Lifter<'f> {
    fn new(addr: u32, fetch: &'f mut dyn FnMut(u32) -> u8) -> Lifter<'f> {
        Lifter {
            b: Builder::new(),
            fetch,
            addr,
            pc: addr.wrapping_add(2),
            time: 0,
            accesses: Vec::new(),
            new: Vec::new(),
            asm: String::new(),
        }
    }

    // ---- time and the bus ----

    fn idle(&mut self, cycles: u32) {
        self.time += cycles;
    }

    /// Fetch the word after those already read, as the 68000 does for each
    /// one it uses.
    fn fetch_next(&mut self) {
        self.time += 4;
    }

    /// The next extension word.
    fn word(&mut self) -> u32 {
        let hi = (self.fetch)(self.pc & ADDRESS) as u32;
        let lo = (self.fetch)(self.pc.wrapping_add(1) & ADDRESS) as u32;
        self.pc = self.pc.wrapping_add(2);
        self.fetch_next();
        hi << 8 | lo
    }

    fn long(&mut self) -> u32 {
        let hi = self.word();
        hi << 16 | self.word()
    }

    /// The bus address of an access to `addr` now.
    fn access(&mut self, addr: Temp) -> Temp {
        let masked = self.b.and_k(addr, ADDRESS);
        let when = self.b.konst(0);
        self.accesses.push((when, self.time));
        self.b.or(masked, when)
    }

    fn load(&mut self, addr: Temp, size: Size) -> Temp {
        let at = self.access(addr);
        self.time += if size == Size::Word { 8 } else { 4 };
        self.b.load_sized(at, size)
    }

    fn store(&mut self, addr: Temp, value: Temp, size: Size) {
        let at = self.access(addr);
        self.time += if size == Size::Word { 8 } else { 4 };
        self.b.store_sized(at, value, size);
    }

    // ---- registers ----

    fn get(&mut self, reg: Reg) -> Temp {
        match self.new.iter().find(|(r, _)| *r == reg) {
            Some(&(_, t)) => t,
            None => self.b.get(reg),
        }
    }

    fn set(&mut self, reg: Reg, value: Temp) {
        match self.new.iter_mut().find(|(r, _)| *r == reg) {
            Some(slot) => slot.1 = value,
            None => self.new.push((reg, value)),
        }
    }

    fn set_k(&mut self, reg: Reg, value: u32) {
        let t = self.b.konst(value);
        self.set(reg, t);
    }

    /// The low `size` of a register.
    fn low(&mut self, reg: Reg, size: Size) -> Temp {
        let v = self.get(reg);
        self.cut(v, size)
    }

    fn cut(&mut self, v: Temp, size: Size) -> Temp {
        match size {
            Size::Byte | Size::Half => self.b.and_k(v, mask(size)),
            _ => v,
        }
    }

    /// Set the low `size` of data register `n` to `v`, which has no bits above.
    fn set_data(&mut self, n: u32, v: Temp, size: Size) {
        let v = if size == Size::Word {
            v
        } else {
            let old = self.get(d(n));
            let kept = self.b.and_k(old, !mask(size));
            self.b.or(kept, v)
        };
        self.set(d(n), v);
    }

    fn extend(&mut self, v: Temp, size: Size) -> Temp {
        if size == Size::Word {
            return v;
        }
        let shift = 32 - bits(size);
        let up = self.b.shl_k(v, shift);
        self.b.bin_k(BinOp::Sar, up, shift)
    }

    // ---- operands ----

    /// The displacement of an index: a register, its size and 8 bits.
    fn index(&mut self, base: Temp, name: &str) -> (Temp, String) {
        self.idle(2);
        let w = self.word();
        let n = w >> 12 & 7;
        let (reg, letter) = if w & 0x8000 != 0 {
            (a(n), 'a')
        } else {
            (d(n), 'd')
        };
        let v = self.get(reg);
        let (v, s) = if w & 0x800 != 0 {
            (v, 'l')
        } else {
            (self.extend(v, Size::Half), 'w')
        };
        let disp = w as u8 as i8;
        let sum = self.b.add(base, v);
        let sum = self.b.add_k(sum, disp as u32);
        (sum, format!("{disp}({name},{letter}{n}.{s})"))
    }

    /// Work out an operand, reading its extension words. `(An)+` and `-(An)`
    /// change their register; `-(An)` takes 2 cycles to, unless `quick`.
    fn operand(&mut self, mode: u32, reg: u32, size: Size, quick: bool) -> (Ea, String) {
        // The stack pointer stays even.
        let step = if size == Size::Byte && reg == 7 {
            2
        } else {
            size.bytes()
        };
        match mode {
            0 => (Ea::Data(reg), format!("d{reg}")),
            1 => (Ea::Address(reg), format!("a{reg}")),
            2 => {
                let at = self.get(a(reg));
                (Ea::Memory(at), format!("(a{reg})"))
            }
            3 => {
                let at = self.get(a(reg));
                let after = self.b.add_k(at, step);
                self.set(a(reg), after);
                (Ea::Memory(at), format!("(a{reg})+"))
            }
            4 => {
                if !quick {
                    self.idle(2);
                }
                let before = self.get(a(reg));
                let at = self.b.add_k(before, step.wrapping_neg());
                self.set(a(reg), at);
                (Ea::Memory(at), format!("-(a{reg})"))
            }
            5 => {
                let disp = self.word() as i16;
                let base = self.get(a(reg));
                let at = self.b.add_k(base, disp as u32);
                (Ea::Memory(at), format!("{disp}(a{reg})"))
            }
            6 => {
                let base = self.get(a(reg));
                let (at, s) = self.index(base, &format!("a{reg}"));
                (Ea::Memory(at), s)
            }
            _ => match reg {
                0 => {
                    let at = self.word() as i16 as u32;
                    let t = self.b.konst(at);
                    (Ea::Memory(t), format!("(${:x}).w", at & ADDRESS))
                }
                1 => {
                    let at = self.long();
                    let t = self.b.konst(at);
                    (Ea::Memory(t), format!("(${at:x}).l"))
                }
                2 => {
                    let base = self.pc;
                    let at = base.wrapping_add(self.word() as i16 as u32);
                    let t = self.b.konst(at);
                    (Ea::Memory(t), format!("${:x}(pc)", at & ADDRESS))
                }
                3 => {
                    let base = self.b.konst(self.pc);
                    let (at, s) = self.index(base, "pc");
                    (Ea::Memory(at), s)
                }
                _ => {
                    let (t, s) = self.immediate(size);
                    (Ea::Immediate(t), s)
                }
            },
        }
    }

    fn immediate(&mut self, size: Size) -> (Temp, String) {
        let v = match size {
            Size::Word => self.long(),
            _ => self.word() & mask(size),
        };
        (self.b.konst(v), format!("#${v:x}"))
    }

    /// The operand's value, with no bits above `size`.
    fn read(&mut self, ea: Ea, size: Size) -> Temp {
        match ea {
            Ea::Data(n) => self.low(d(n), size),
            Ea::Address(n) => self.low(a(n), size),
            Ea::Memory(at) => self.load(at, size),
            Ea::Immediate(t) => t,
        }
    }

    /// Set the operand to `v`, which has no bits above `size`.
    fn write(&mut self, ea: Ea, v: Temp, size: Size) {
        match ea {
            Ea::Data(n) => self.set_data(n, v, size),
            Ea::Address(n) => self.set(a(n), v),
            Ea::Memory(at) => self.store(at, v, size),
            Ea::Immediate(_) => unreachable!("an immediate is not written"),
        }
    }

    // ---- condition codes ----

    /// N and Z from a result with no bits above `size`.
    fn nz(&mut self, v: Temp, size: Size) {
        let n = self.b.shr_k(v, bits(size) - 1);
        let z = self.b.is_zero(v);
        self.set(FN, n);
        self.set(FZ, z);
    }

    /// The codes of a move or a logic operation.
    fn logic(&mut self, v: Temp, size: Size) {
        self.nz(v, size);
        self.set_k(FV, 0);
        self.set_k(FC, 0);
    }

    /// `x + y`, or `x - y`, with N, V and C (into X too with `extend`), and
    /// Z, which only clears for the instructions that take X in (`carry`).
    fn arithmetic(
        &mut self,
        sub: bool,
        x: Temp,
        y: Temp,
        carry: Option<Temp>,
        size: Size,
        extend: bool,
    ) -> Temp {
        let op = if sub { BinOp::Sub } else { BinOp::Add };
        let mut wide = self.b.bin(op, x, y);
        if let Some(c) = carry {
            wide = self.b.bin(op, wide, c);
        }
        let r = self.cut(wide, size);
        let top = bits(size) - 1;
        // Overflow: the operands' signs are alike (or differ, to subtract)
        // and the result's is not x's.
        let xr = self.b.xor(x, wide);
        let other = if sub { x } else { wide };
        let yr = self.b.xor(y, other);
        let v = self.b.and(xr, yr);
        let v = self.b.shr_k(v, top);
        let v = self.b.and_k(v, 1);
        let c = if size != Size::Word {
            let c = self.b.shr_k(wide, bits(size));
            self.b.and_k(c, 1)
        } else if carry.is_none() {
            if sub {
                self.b.bin(BinOp::LtU, x, y)
            } else {
                self.b.bin(BinOp::LtU, r, x)
            }
        } else {
            // From the top bits: of x + y, both, or one and not the result;
            // of x - y the same, with x and the result the other way round.
            let (p, q) = if sub { (r, x) } else { (x, r) };
            let both = self.b.and(p, y);
            let one = self.b.or(p, y);
            let not = self.b.bin_k(BinOp::Xor, q, u32::MAX);
            let one = self.b.and(one, not);
            let c = self.b.or(both, one);
            self.b.shr_k(c, 31)
        };
        let n = self.b.shr_k(r, top);
        let mut z = self.b.is_zero(r);
        if carry.is_some() {
            let old = self.get(FZ);
            z = self.b.and(z, old);
        }
        self.set(FN, n);
        self.set(FZ, z);
        self.set(FV, v);
        self.set(FC, c);
        if extend {
            self.set(FX, c);
        }
        r
    }

    /// Decimal `x + y + X`, or `x - y - X`, of a byte each, with the codes
    /// the 68000 gives them (N and V are not documented).
    fn decimal(&mut self, sub: bool, x: Temp, y: Temp) -> Temp {
        let carry = self.get(FX);
        let b = &mut self.b;
        let op = if sub { BinOp::Sub } else { BinOp::Add };
        let s = b.bin(op, x, y);
        let s = b.bin(op, s, carry);
        let not = |b: &mut Builder, v| b.bin_k(BinOp::Xor, v, u32::MAX);
        // Carries out of each digit, as binary, then what decimal adds.
        let (nx, ns) = (not(b, x), not(b, s));
        let digits = if sub {
            let (p, q, r) = (b.and(nx, y), b.and(s, nx), b.and(s, y));
            let t = b.or(p, q);
            b.or(t, r)
        } else {
            let (p, q, r) = (b.and(x, y), b.and(ns, x), b.and(ns, y));
            let t = b.or(p, q);
            b.or(t, r)
        };
        let digits = b.and_k(digits, 0x88);
        let r = if sub {
            let low = b.shr_k(digits, 2);
            let fix = b.sub(digits, low);
            b.sub(s, fix)
        } else {
            let over = b.add_k(s, 0x66);
            let over = b.xor(over, s);
            let over = b.and_k(over, 0x110);
            let over = b.shr_k(over, 1);
            let all = b.or(digits, over);
            let low = b.shr_k(all, 2);
            let fix = b.sub(all, low);
            b.add(s, fix)
        };
        let nr = not(b, r);
        let (c, v) = if sub {
            (b.and(ns, r), b.and(s, nr))
        } else {
            (b.and(s, nr), b.and(ns, r))
        };
        let c = b.or(digits, c);
        let bit = |b: &mut Builder, v| {
            let v = b.shr_k(v, 7);
            b.and_k(v, 1)
        };
        let (c, v, n) = (bit(b, c), bit(b, v), bit(b, r));
        let r = b.and_k(r, 0xFF);
        let zero = b.is_zero(r);
        let old = self.get(FZ);
        let z = self.b.and(zero, old);
        for (reg, t) in [(FC, c), (FX, c), (FV, v), (FN, n), (FZ, z)] {
            self.set(reg, t);
        }
        r
    }

    /// Whether condition `cc` holds.
    fn condition(&mut self, cc: u32) -> Temp {
        let (c, z, v, n) = (FC, FZ, FV, FN);
        let t = match cc >> 1 {
            0 => return self.b.konst((cc == 0) as u32),
            1 => {
                let (c, z) = (self.get(c), self.get(z));
                let ls = self.b.or(c, z);
                self.b.not1(ls)
            }
            2 => {
                let c = self.get(c);
                self.b.not1(c)
            }
            3 => {
                let z = self.get(z);
                self.b.not1(z)
            }
            4 => {
                let v = self.get(v);
                self.b.not1(v)
            }
            5 => {
                let n = self.get(n);
                self.b.not1(n)
            }
            _ => {
                let (n, v) = (self.get(n), self.get(v));
                let mut lt = self.b.xor(n, v);
                if cc >> 1 == 7 {
                    let z = self.get(z);
                    lt = self.b.or(lt, z);
                }
                self.b.not1(lt)
            }
        };
        if cc & 1 != 0 { self.b.not1(t) } else { t }
    }

    // ---- the status register ----

    fn codes(&mut self) -> Temp {
        let mut sr = self.get(FC);
        for (reg, at) in [(FV, 1), (FZ, 2), (FN, 3), (FX, 4)] {
            let f = self.get(reg);
            let f = self.b.shl_k(f, at);
            sr = self.b.or(sr, f);
        }
        sr
    }

    fn status(&mut self) -> Temp {
        let codes = self.codes();
        let sys = self.get(SYS);
        let sys = self.b.shl_k(sys, 8);
        self.b.or(sys, codes)
    }

    fn set_codes(&mut self, sr: Temp) {
        for (reg, at) in [(FC, 0), (FV, 1), (FZ, 2), (FN, 3), (FX, 4)] {
            let f = self.b.shr_k(sr, at);
            let f = self.b.and_k(f, 1);
            self.set(reg, f);
        }
    }

    /// Set the system byte, taking the other stack pointer if S changes.
    fn set_system(&mut self, value: Temp) {
        let old = self.get(SYS);
        let new = self.b.and_k(value, sys::MASK);
        let changed = self.b.xor(old, new);
        let changed = self.b.and_k(changed, sys::S);
        let (sp, other) = (self.get(A7), self.get(OSP));
        let to = self.b.select(changed, other, sp);
        let from = self.b.select(changed, sp, other);
        self.set(A7, to);
        self.set(OSP, from);
        self.set(SYS, new);
    }

    fn set_status(&mut self, sr: Temp) {
        self.set_codes(sr);
        let high = self.b.shr_k(sr, 8);
        self.set_system(high);
    }

    // ---- exceptions ----

    /// Take exception `vector` when `cond` holds, returning to `ret`: push
    /// the program counter and status, and enter supervisor mode. Returns
    /// where it goes. Registers get their new values either way, unless
    /// `undo`, when an exception leaves them as they were.
    fn raise(&mut self, cond: Temp, vector: u32, ret: u32, undo: bool) -> Temp {
        let changed = if undo {
            std::mem::take(&mut self.new)
        } else {
            Vec::new()
        };
        let time = self.time;
        let sr = self.status();
        let old = self.get(SYS);
        let (sp, other) = (self.get(A7), self.get(OSP));
        let supervisor = self.b.and_k(old, sys::S);
        let base = self.b.select(supervisor, sp, other);
        let user = self.b.select(supervisor, other, sp);
        let frame = self.b.add_k(base, 6u32.wrapping_neg());
        self.b.begin_if(cond);
        // The accesses are timed from the end of the exception.
        self.time = time;
        let pc_at = self.b.add_k(frame, 2);
        let pc = self.b.konst(ret);
        self.store(pc_at, pc, Size::Word);
        self.store(frame, sr, Size::Half);
        let at = self.b.konst(vector * 4);
        let to = self.load(at, Size::Word);
        self.b.end_if();
        self.time = time;
        let high = self.b.and_k(old, sys::IPL);
        let high = self.b.bin_k(BinOp::Or, high, sys::S);
        for (reg, taken) in [(A7, frame), (OSP, user), (SYS, high)] {
            let now = match changed.iter().find(|(r, _)| *r == reg) {
                Some(&(_, t)) => t,
                None => self.get(reg),
            };
            let v = self.b.select(cond, taken, now);
            self.set(reg, v);
        }
        for (reg, t) in changed {
            if ![A7, OSP, SYS].contains(&reg) {
                let old = self.b.get(reg);
                let v = self.b.select(cond, old, t);
                self.set(reg, v);
            }
        }
        to
    }

    /// End an instruction that only supervisor mode may run.
    fn privileged(&mut self) -> Exit {
        let old = self.b.get(SYS);
        let s = self.b.and_k(old, sys::S);
        let user = self.b.is_zero(s);
        let target = self.raise(user, PRIVILEGE, self.addr, true);
        Exit::Branch {
            cond: user,
            target,
            kind: JumpKind::Jump,
            taken_cycles: EXCEPTION.saturating_sub(self.time),
        }
    }

    /// An opcode that is an exception.
    fn trap(&mut self, vector: u32, ret: u32, kind: JumpKind) -> Exit {
        let always = self.b.konst(1);
        self.time = 4;
        let target = self.raise(always, vector, ret, false);
        self.time = EXCEPTION;
        Exit::Jump { target, kind }
    }

    // ---- jumps ----

    fn push(&mut self, value: Temp, size: Size) {
        let sp = self.get(A7);
        let sp = self.b.add_k(sp, size.bytes().wrapping_neg());
        self.store(sp, value, size);
        self.set(A7, sp);
    }

    fn pull(&mut self, size: Size) -> Temp {
        let sp = self.get(A7);
        let v = self.load(sp, size);
        let sp = self.b.add_k(sp, size.bytes());
        self.set(A7, sp);
        v
    }

    fn jump(&mut self, target: Temp, kind: JumpKind) -> Exit {
        let target = self.b.and_k(target, ADDRESS);
        Exit::Jump { target, kind }
    }

    // ---- the instructions ----

    /// Lift `op`; `None` when it is not an instruction.
    fn instruction(&mut self, op: u32, isa: M68000) -> Option<Exit> {
        match op >> 12 {
            0 => self.line0(op),
            1..=3 => self.move_(op),
            4 => self.line4(op, isa),
            5 => self.line5(op),
            6 => Some(self.branch(op)),
            7 if op & 0x100 == 0 => {
                let v = op as u8 as i8;
                self.asm = format!("moveq #{v},d{}", op >> 9 & 7);
                let t = self.b.konst(v as u32);
                self.logic(t, Size::Word);
                self.set(d(op >> 9 & 7), t);
                self.fetch_next();
                Some(Exit::Next)
            }
            8 | 0xC => self.line8c(op),
            9 | 0xD => self.add_sub(op),
            0xB => self.compare(op),
            0xE => self.shift(op),
            _ => None,
        }
    }

    /// Immediate operations, single bits and `MOVEP`.
    fn line0(&mut self, op: u32) -> Option<Exit> {
        let (mode, reg) = (op >> 3 & 7, op & 7);
        if op & 0x100 != 0 && mode == 1 {
            return Some(self.movep(op));
        }
        if op & 0x100 != 0 || op >> 9 & 7 == 4 {
            return self.bit(op);
        }
        let size = size_of(op)?;
        let which = op >> 9 & 7;
        let name = ["ori", "andi", "subi", "addi", "", "eori", "cmpi", ""][which as usize];
        if which == 7 {
            return None;
        }
        // To the condition codes, or the whole status register.
        if op & 0x3F == 0x3C && matches!(which, 0 | 1 | 5) && size != Size::Word {
            let (v, s) = self.immediate(size);
            self.asm = format!(
                "{name} {s},{}",
                if size == Size::Byte { "ccr" } else { "sr" }
            );
            let old = self.status();
            let new = match which {
                0 => self.b.or(old, v),
                1 => self.b.and(old, v),
                _ => self.b.xor(old, v),
            };
            self.idle(8);
            self.fetch_next();
            self.fetch_next();
            if size == Size::Byte {
                self.set_codes(new);
                return Some(Exit::Next);
            }
            self.set_status(new);
            return Some(self.privileged());
        }
        if !allowed(mode, reg, DATA_ALTERABLE) {
            return None;
        }
        let (v, s) = self.immediate(size);
        let (ea, to) = self.operand(mode, reg, size, false);
        self.asm = format!("{name}{} {s},{to}", suffix(size));
        let old = self.read(ea, size);
        self.fetch_next();
        if mode == 0 && size == Size::Word {
            self.idle(if which == 6 { 2 } else { 4 });
        }
        let new = match which {
            0 => self.b.or(old, v),
            1 => self.b.and(old, v),
            5 => self.b.xor(old, v),
            2 | 6 => self.arithmetic(true, old, v, None, size, which == 2),
            _ => self.arithmetic(false, old, v, None, size, true),
        };
        if matches!(which, 0 | 1 | 5) {
            self.logic(new, size);
        }
        if which != 6 {
            self.write(ea, new, size);
        }
        Some(Exit::Next)
    }

    fn movep(&mut self, op: u32) -> Exit {
        let (n, reg) = (op >> 9 & 7, op & 7);
        let size = if op & 0x40 != 0 {
            Size::Word
        } else {
            Size::Half
        };
        let to_memory = op & 0x80 != 0;
        let (ea, s) = self.operand(5, reg, size, false);
        let Ea::Memory(at) = ea else {
            unreachable!("a displacement is in memory")
        };
        self.asm = if to_memory {
            format!("movep{} d{n},{s}", suffix(size))
        } else {
            format!("movep{} {s},d{n}", suffix(size))
        };
        let count = size.bytes();
        let data = self.get(d(n));
        let mut value = self.b.konst(0);
        for i in 0..count {
            let at = self.b.add_k(at, 2 * i);
            let shift = 8 * (count - 1 - i);
            if to_memory {
                let v = self.b.shr_k(data, shift);
                self.store(at, v, Size::Byte);
            } else {
                let v = self.load(at, Size::Byte);
                let v = self.b.shl_k(v, shift);
                value = self.b.or(value, v);
            }
        }
        if !to_memory {
            self.set_data(n, value, size);
        }
        self.fetch_next();
        Exit::Next
    }

    /// `BTST`, `BCHG`, `BCLR` and `BSET`.
    fn bit(&mut self, op: u32) -> Option<Exit> {
        let (mode, reg, which) = (op >> 3 & 7, op & 7, op >> 6 & 3);
        let dynamic = op & 0x100 != 0;
        let name = ["btst", "bchg", "bclr", "bset"][which as usize];
        let kinds = match (which, dynamic) {
            (0, true) => DATA_ANY,
            (0, false) => DATA_ALTERABLE | PC_RELATIVE,
            _ => DATA_ALTERABLE,
        };
        if !allowed(mode, reg, kinds) {
            return None;
        }
        let (number, s) = if dynamic {
            let n = op >> 9 & 7;
            (self.get(d(n)), format!("d{n}"))
        } else {
            self.immediate(Size::Byte)
        };
        let size = if mode == 0 { Size::Word } else { Size::Byte };
        let (ea, to) = self.operand(mode, reg, size, false);
        self.asm = format!("{name} {s},{to}");
        let old = self.read(ea, size);
        let number = self.b.and_k(number, bits(size) - 1);
        let one = self.b.konst(1);
        let bit = self.b.bin(BinOp::Shl, one, number);
        let held = self.b.and(old, bit);
        let z = self.b.is_zero(held);
        self.set(FZ, z);
        self.fetch_next();
        if matches!(ea, Ea::Immediate(_)) {
            self.idle(2);
        }
        if mode == 0 {
            // Bits of the upper word take longer to change.
            self.idle(if which == 2 { 4 } else { 2 });
            if which != 0 {
                let upper = self.b.shr_k(number, 4);
                let extra = self.b.shl_k(upper, 1);
                self.set(EXTRA, extra);
            }
        }
        if which != 0 {
            let new = match which {
                1 => self.b.xor(old, bit),
                2 => self.b.xor(old, held),
                _ => self.b.or(old, bit),
            };
            self.write(ea, new, size);
        }
        Some(Exit::Next)
    }

    fn move_(&mut self, op: u32) -> Option<Exit> {
        let size = [Size::Byte, Size::Word, Size::Half][(op >> 12) as usize - 1];
        let (mode, reg) = (op >> 3 & 7, op & 7);
        let (to_mode, to_reg) = (op >> 6 & 7, op >> 9 & 7);
        if !allowed(mode, reg, ANY)
            || !allowed(to_mode, to_reg, DATA_ALTERABLE | ADDRESS_REG)
            || (size == Size::Byte && (mode == 1 || to_mode == 1))
        {
            return None;
        }
        let (from, s) = self.operand(mode, reg, size, false);
        let v = self.read(from, size);
        if to_mode == 1 {
            self.asm = format!("movea{} {s},a{to_reg}", suffix(size));
            let v = self.extend(v, size);
            self.set(a(to_reg), v);
            self.fetch_next();
            return Some(Exit::Next);
        }
        if to_mode == 4 {
            // Its register is stepped down during the fetch.
            self.fetch_next();
        }
        // To an absolute long address, an operand from memory is written
        // before the last extension word is replaced.
        let late = to_mode == 7 && to_reg == 1 && matches!(from, Ea::Memory(_));
        let (to, t) = self.operand(to_mode, to_reg, size, true);
        self.asm = format!("move{} {s},{t}", suffix(size));
        if late {
            self.time -= 4;
        }
        self.logic(v, size);
        self.write(to, v, size);
        if late {
            self.fetch_next();
        }
        if to_mode != 4 {
            self.fetch_next();
        }
        Some(Exit::Next)
    }

    fn line4(&mut self, op: u32, isa: M68000) -> Option<Exit> {
        let (mode, reg) = (op >> 3 & 7, op & 7);
        if op & 0x1C0 == 0x1C0 {
            // LEA
            if !allowed(mode, reg, CONTROL_ANY) {
                return None;
            }
            let (ea, s) = self.operand(mode, reg, Size::Word, false);
            let Ea::Memory(at) = ea else { return None };
            self.asm = format!("lea {s},a{}", op >> 9 & 7);
            self.set(a(op >> 9 & 7), at);
            self.fetch_next();
            if mode == 6 || (mode == 7 && reg == 3) {
                self.idle(2);
            }
            return Some(Exit::Next);
        }
        if op & 0x1C0 == 0x180 {
            return self.chk(op);
        }
        if op & 0x100 != 0 {
            return None;
        }
        match op >> 6 & 0x3F {
            // MOVE from SR
            0o03 if allowed(mode, reg, DATA_ALTERABLE) => {
                let (ea, s) = self.operand(mode, reg, Size::Half, false);
                self.asm = format!("move sr,{s}");
                if mode != 0 {
                    self.read(ea, Size::Half);
                }
                self.fetch_next();
                if mode == 0 {
                    self.idle(2);
                }
                let sr = self.status();
                self.write(ea, sr, Size::Half);
                Some(Exit::Next)
            }
            // MOVE to CCR and to SR
            0o23 | 0o33 if allowed(mode, reg, DATA_ANY) => {
                let whole = op >> 6 & 0x3F == 0o33;
                let (ea, s) = self.operand(mode, reg, Size::Half, false);
                self.asm = format!("move {s},{}", if whole { "sr" } else { "ccr" });
                let v = if whole && matches!(ea, Ea::Memory(_)) {
                    // Not read where it isn't allowed.
                    let sys = self.b.get(SYS);
                    let s = self.b.and_k(sys, sys::S);
                    self.b.begin_if(s);
                    let v = self.read(ea, Size::Half);
                    self.b.end_if();
                    v
                } else {
                    self.read(ea, Size::Half)
                };
                self.idle(4);
                self.fetch_next();
                self.fetch_next();
                if !whole {
                    self.set_codes(v);
                    return Some(Exit::Next);
                }
                self.set_status(v);
                Some(self.privileged())
            }
            0o00..=0o32 if op >> 6 & 7 < 3 && op >> 9 & 7 < 4 => self.unary(op),
            0o40 if allowed(mode, reg, DATA_ALTERABLE) => {
                let (ea, s) = self.operand(mode, reg, Size::Byte, false);
                self.asm = format!("nbcd {s}");
                let v = self.read(ea, Size::Byte);
                let zero = self.b.konst(0);
                self.fetch_next();
                if mode == 0 {
                    self.idle(2);
                }
                let r = self.decimal(true, zero, v);
                self.write(ea, r, Size::Byte);
                Some(Exit::Next)
            }
            0o41 if mode == 0 => {
                self.asm = format!("swap d{reg}");
                let v = self.get(d(reg));
                let (hi, lo) = (self.b.shl_k(v, 16), self.b.shr_k(v, 16));
                let v = self.b.or(hi, lo);
                self.logic(v, Size::Word);
                self.set(d(reg), v);
                self.fetch_next();
                Some(Exit::Next)
            }
            0o41 if allowed(mode, reg, CONTROL_ANY) => {
                let (ea, s) = self.operand(mode, reg, Size::Word, false);
                let Ea::Memory(at) = ea else { return None };
                self.asm = format!("pea {s}");
                // An absolute address is pushed before the last fetch.
                let absolute = mode == 7 && reg < 2;
                if !absolute {
                    self.fetch_next();
                }
                if mode == 6 || (mode == 7 && reg == 3) {
                    self.idle(2);
                }
                self.push(at, Size::Word);
                if absolute {
                    self.fetch_next();
                }
                Some(Exit::Next)
            }
            0o42 | 0o43 if mode == 0 => {
                let size = if op & 0x40 != 0 {
                    Size::Word
                } else {
                    Size::Half
                };
                self.asm = format!("ext{} d{reg}", suffix(size));
                let half = if size == Size::Word {
                    Size::Half
                } else {
                    Size::Byte
                };
                let v = self.get(d(reg));
                let v = self.extend(v, half);
                let v = self.cut(v, size);
                self.logic(v, size);
                self.set_data(reg, v, size);
                self.fetch_next();
                Some(Exit::Next)
            }
            0o42 | 0o43 | 0o62 | 0o63 => self.movem(op),
            0o50..=0o52 if allowed(mode, reg, DATA_ALTERABLE) => {
                let size = size_of(op)?;
                let (ea, s) = self.operand(mode, reg, size, false);
                self.asm = format!("tst{} {s}", suffix(size));
                let v = self.read(ea, size);
                self.logic(v, size);
                self.fetch_next();
                Some(Exit::Next)
            }
            0o53 if allowed(mode, reg, DATA_ALTERABLE) => {
                let (ea, s) = self.operand(mode, reg, Size::Byte, false);
                self.asm = format!("tas {s}");
                let v = self.read(ea, Size::Byte);
                self.logic(v, Size::Byte);
                let new = self.b.bin_k(BinOp::Or, v, 0x80);
                if mode != 0 {
                    self.idle(2);
                }
                if mode == 0 || isa.tas_writes {
                    self.write(ea, new, Size::Byte);
                } else {
                    self.time += 4;
                }
                self.fetch_next();
                Some(Exit::Next)
            }
            0o71 => self.system(op),
            0o72 | 0o73 if allowed(mode, reg, CONTROL_ANY) => {
                let call = op & 0x40 == 0;
                let (ea, s) = self.operand(mode, reg, Size::Word, false);
                let Ea::Memory(at) = ea else { return None };
                self.asm = format!("{} {s}", if call { "jsr" } else { "jmp" });
                // The last extension word is not replaced.
                match (mode, reg) {
                    (2 | 6, _) | (7, 3) => {}
                    (7, 1) => self.time -= 4,
                    _ => self.time -= 2,
                }
                self.fetch_next();
                let kind = if call {
                    self.call(at);
                    JumpKind::Call {
                        ret: self.pc & ADDRESS,
                    }
                } else {
                    JumpKind::Jump
                };
                self.fetch_next();
                Some(self.jump(at, kind))
            }
            _ => None,
        }
    }

    /// Push the return address for a jump to `target`. The 68000 has
    /// fetched the first word there by now: an odd address stops it before
    /// the push.
    fn call(&mut self, target: Temp) {
        let ret = self.b.konst(self.pc);
        let odd = self.b.and_k(target, 1);
        let even = self.b.not1(odd);
        let sp = self.get(A7);
        let down = self.b.add_k(sp, 4u32.wrapping_neg());
        self.b.begin_if(even);
        self.store(down, ret, Size::Word);
        self.b.end_if();
        let sp = self.b.select(odd, sp, down);
        self.set(A7, sp);
    }

    /// `NEGX`, `CLR`, `NEG` and `NOT`.
    fn unary(&mut self, op: u32) -> Option<Exit> {
        let (mode, reg) = (op >> 3 & 7, op & 7);
        let size = size_of(op)?;
        if !allowed(mode, reg, DATA_ALTERABLE) {
            return None;
        }
        let which = op >> 9 & 7;
        let name = ["negx", "clr", "neg", "not"][which as usize];
        let (ea, s) = self.operand(mode, reg, size, false);
        self.asm = format!("{name}{} {s}", suffix(size));
        let old = self.read(ea, size);
        self.fetch_next();
        if mode == 0 && size == Size::Word {
            self.idle(2);
        }
        let zero = self.b.konst(0);
        let new = match which {
            0 => {
                let x = self.get(FX);
                self.arithmetic(true, zero, old, Some(x), size, true)
            }
            1 => zero,
            2 => self.arithmetic(true, zero, old, None, size, true),
            _ => self.b.bin_k(BinOp::Xor, old, mask(size)),
        };
        if which & 1 != 0 {
            self.logic(new, size);
        }
        self.write(ea, new, size);
        Some(Exit::Next)
    }

    fn chk(&mut self, op: u32) -> Option<Exit> {
        let (mode, reg, n) = (op >> 3 & 7, op & 7, op >> 9 & 7);
        if !allowed(mode, reg, DATA_ANY) {
            return None;
        }
        let (ea, s) = self.operand(mode, reg, Size::Half, false);
        self.asm = format!("chk {s},d{n}");
        let bound = self.read(ea, Size::Half);
        let bound = self.extend(bound, Size::Half);
        let v = self.get(d(n));
        let v = self.extend(v, Size::Half);
        let none = self.b.konst(0);
        let over = self.b.bin(BinOp::LtS, bound, v);
        let negative = self.b.shr_k(v, 31);
        let trap = self.b.or(over, negative);
        let z = self.b.is_zero(v);
        self.set(FN, negative);
        self.set(FZ, z);
        self.set_k(FV, 0);
        self.set_k(FC, 0);
        self.fetch_next();
        self.idle(6);
        // It subtracts the bound and looks at N and V, which find most traps
        // out 2 cycles sooner than the value's own sign.
        let past = self.b.sub(v, bound);
        let past = self.extend(past, Size::Half);
        let past = self.b.bin(BinOp::LtS, none, past);
        let soon = self.b.or(over, past);
        let extra = self.b.not1(soon);
        let extra = self.b.and(extra, trap);
        let extra = self.b.shl_k(extra, 1);
        self.set(EXTRA, extra);
        let target = self.raise(trap, CHK, self.pc, false);
        Some(Exit::Branch {
            cond: trap,
            target,
            kind: JumpKind::Jump,
            taken_cycles: 28,
        })
    }

    fn movem(&mut self, op: u32) -> Option<Exit> {
        let (mode, reg) = (op >> 3 & 7, op & 7);
        let size = if op & 0x40 != 0 {
            Size::Word
        } else {
            Size::Half
        };
        let to_registers = op & 0x400 != 0;
        let ok = if to_registers {
            allowed(mode, reg, CONTROL_ANY) || mode == 3
        } else {
            allowed(mode, reg, CONTROL) || mode == 4
        };
        if !ok {
            return None;
        }
        let list = self.word();
        // The list is the other way round for -(An).
        let has = |n: u32| list >> if mode == 4 { 15 - n } else { n } & 1 != 0;
        let all: Vec<u32> = (0..16).filter(|&n| has(n)).collect();
        let names: Vec<String> = all
            .iter()
            .map(|&n| format!("{}{}", if n < 8 { 'd' } else { 'a' }, n & 7))
            .collect();
        let names = names.join("/");
        let (at, s) = if mode == 3 || mode == 4 {
            let at = self.get(a(reg));
            let s = if mode == 3 {
                format!("(a{reg})+")
            } else {
                format!("-(a{reg})")
            };
            (at, s)
        } else {
            let (ea, s) = self.operand(mode, reg, size, false);
            let Ea::Memory(at) = ea else { return None };
            (at, s)
        };
        let step = size.bytes();
        if to_registers {
            self.asm = format!("movem{} {s},{names}", suffix(size));
            let mut loaded = Vec::new();
            for (i, &n) in all.iter().enumerate() {
                let at = self.b.add_k(at, i as u32 * step);
                let v = self.load(at, size);
                loaded.push((Reg(n as u16), self.extend(v, size)));
            }
            // It reads a word more than it needs.
            let end = self.b.add_k(at, all.len() as u32 * step);
            self.load(end, Size::Half);
            for (r, v) in loaded {
                self.set(r, v);
            }
            if mode == 3 {
                self.set(a(reg), end);
            }
        } else {
            self.asm = format!("movem{} {names},{s}", suffix(size));
            let count = all.len() as u32;
            for i in 0..count {
                // Down from the last register, or up from the first.
                let (n, offset) = if mode == 4 {
                    let k = count - 1 - i;
                    (all[k as usize], (i + 1).wrapping_mul(step).wrapping_neg())
                } else {
                    (all[i as usize], i * step)
                };
                let v = self.get(Reg(n as u16));
                let at = self.b.add_k(at, offset);
                self.store(at, v, size);
            }
            if mode == 4 {
                let end = self.b.add_k(at, (count * step).wrapping_neg());
                self.set(a(reg), end);
            }
        }
        self.fetch_next();
        Some(Exit::Next)
    }

    /// `TRAP`, `LINK`, `UNLK`, `MOVE USP` and the instructions without
    /// operands.
    fn system(&mut self, op: u32) -> Option<Exit> {
        let reg = op & 7;
        match op & 0x3F {
            0x00..=0x0F => {
                self.asm = format!("trap #{}", op & 0xF);
                let ret = self.pc;
                Some(self.trap(TRAP + (op & 0xF), ret, JumpKind::Call { ret }))
            }
            0x10..=0x17 => {
                let disp = self.word() as i16;
                self.asm = format!("link a{reg},#{disp}");
                let sp = self.get(A7);
                let frame = self.b.add_k(sp, 4u32.wrapping_neg());
                let v = self.get(a(reg));
                self.store(frame, v, Size::Word);
                self.set(a(reg), frame);
                let sp = self.b.add_k(frame, disp as u32);
                self.set(A7, sp);
                self.fetch_next();
                Some(Exit::Next)
            }
            0x18..=0x1F => {
                self.asm = format!("unlk a{reg}");
                let frame = self.get(a(reg));
                let v = self.load(frame, Size::Word);
                let sp = self.b.add_k(frame, 4);
                self.set(A7, sp);
                self.set(a(reg), v);
                self.fetch_next();
                Some(Exit::Next)
            }
            0x20..=0x2F => {
                self.fetch_next();
                if op & 8 == 0 {
                    self.asm = format!("move a{reg},usp");
                    let v = self.get(a(reg));
                    self.set(OSP, v);
                } else {
                    self.asm = format!("move usp,a{reg}");
                    let v = self.get(OSP);
                    self.set(a(reg), v);
                }
                Some(self.privileged())
            }
            0x30 => {
                self.asm = "reset".into();
                self.fetch_next();
                let old = self.get(SYS);
                let supervisor = self.b.and_k(old, sys::S);
                // 128 cycles more, unless it isn't allowed.
                let extra = self.b.shl_k(supervisor, 2);
                self.set(EXTRA, extra);
                Some(self.privileged())
            }
            0x31 => {
                self.asm = "nop".into();
                self.fetch_next();
                Some(Exit::Next)
            }
            0x32 => {
                // In user mode it changes nothing, and the console raises
                // the exception: see `exception::stop`.
                let v = self.word();
                self.asm = format!("stop #${v:x}");
                let v = self.b.konst(v);
                let old = self.get(SYS);
                let supervisor = self.b.and_k(old, sys::S);
                let sr = self.status();
                let v = self.b.select(supervisor, v, sr);
                self.set_status(v);
                Some(Exit::Halt)
            }
            0x33 => {
                self.asm = "rte".into();
                let sr = self.pull(Size::Half);
                let to = self.pull(Size::Word);
                self.set_status(sr);
                self.fetch_next();
                self.fetch_next();
                let old = self.b.get(SYS);
                let s = self.b.and_k(old, sys::S);
                let user = self.b.is_zero(s);
                let vector = self.raise(user, PRIVILEGE, self.addr, true);
                let extra = self.b.konst(EXCEPTION - 20);
                let zero = self.b.konst(0);
                let extra = self.b.select(user, extra, zero);
                self.set(EXTRA, extra);
                let to = self.b.select(user, vector, to);
                Some(self.jump(to, JumpKind::ReturnFromInterrupt))
            }
            0x35 => {
                self.asm = "rts".into();
                let to = self.pull(Size::Word);
                self.fetch_next();
                self.fetch_next();
                Some(self.jump(to, JumpKind::Return))
            }
            0x36 => {
                self.asm = "trapv".into();
                self.fetch_next();
                let v = self.get(FV);
                let target = self.raise(v, TRAPV, self.pc, false);
                Some(Exit::Branch {
                    cond: v,
                    target,
                    kind: JumpKind::Jump,
                    taken_cycles: EXCEPTION - 4,
                })
            }
            0x37 => {
                self.asm = "rtr".into();
                let codes = self.pull(Size::Half);
                let to = self.pull(Size::Word);
                self.set_codes(codes);
                self.fetch_next();
                self.fetch_next();
                Some(self.jump(to, JumpKind::Return))
            }
            _ => None,
        }
    }

    /// `ADDQ`, `SUBQ`, `Scc` and `DBcc`.
    fn line5(&mut self, op: u32) -> Option<Exit> {
        let (mode, reg) = (op >> 3 & 7, op & 7);
        let Some(size) = size_of(op) else {
            let cc = op >> 8 & 0xF;
            if mode == 1 {
                return Some(self.decrement_branch(cc, reg));
            }
            if !allowed(mode, reg, DATA_ALTERABLE) {
                return None;
            }
            let (ea, s) = self.operand(mode, reg, Size::Byte, false);
            self.asm = format!("s{} {s}", CONDITIONS[cc as usize]);
            if mode != 0 {
                self.read(ea, Size::Byte);
            }
            let holds = self.condition(cc);
            self.fetch_next();
            if mode == 0 {
                let extra = self.b.shl_k(holds, 1);
                self.set(EXTRA, extra);
            }
            let zero = self.b.konst(0);
            let all = self.b.sub(zero, holds);
            let all = self.b.and_k(all, 0xFF);
            self.write(ea, all, Size::Byte);
            return Some(Exit::Next);
        };
        if !allowed(mode, reg, DATA_ALTERABLE | ADDRESS_REG) || (mode == 1 && size == Size::Byte) {
            return None;
        }
        let n = (op >> 9 & 7).wrapping_sub(1) % 8 + 1;
        let sub = op & 0x100 != 0;
        let name = if sub { "subq" } else { "addq" };
        if mode == 1 {
            self.asm = format!("{name}{} #{n},a{reg}", suffix(size));
            let v = self.get(a(reg));
            let v = self.b.add_k(v, if sub { n.wrapping_neg() } else { n });
            self.set(a(reg), v);
            self.fetch_next();
            self.idle(4);
            return Some(Exit::Next);
        }
        let (ea, s) = self.operand(mode, reg, size, false);
        self.asm = format!("{name}{} #{n},{s}", suffix(size));
        let old = self.read(ea, size);
        self.fetch_next();
        if mode == 0 && size == Size::Word {
            self.idle(4);
        }
        let n = self.b.konst(n);
        let new = self.arithmetic(sub, old, n, None, size, true);
        self.write(ea, new, size);
        Some(Exit::Next)
    }

    fn decrement_branch(&mut self, cc: u32, reg: u32) -> Exit {
        let base = self.pc;
        let to = base.wrapping_add(self.word() as i16 as u32) & ADDRESS;
        self.asm = format!("db{} d{reg},${to:x}", CONDITIONS[cc as usize]);
        self.time = 10;
        let holds = self.condition(cc);
        let old = self.low(d(reg), Size::Half);
        let one = self.b.konst(1);
        let less = self.b.sub(old, one);
        let less = self.b.and_k(less, 0xFFFF);
        let expired = self.b.is_zero(old);
        let v = self.b.select(holds, old, less);
        self.set_data(reg, v, Size::Half);
        let stop = self.b.or(holds, expired);
        let taken = self.b.not1(stop);
        // 12 cycles when the condition holds, 14 when the count runs out.
        let (two, four, zero) = (self.b.konst(2), self.b.konst(4), self.b.konst(0));
        let extra = self.b.select(holds, two, four);
        let extra = self.b.select(taken, zero, extra);
        self.set(EXTRA, extra);
        let target = self.b.konst(to);
        Exit::Branch {
            cond: taken,
            target,
            kind: JumpKind::Jump,
            taken_cycles: 0,
        }
    }

    /// `BRA`, `BSR` and `Bcc`.
    fn branch(&mut self, op: u32) -> Exit {
        let cc = op >> 8 & 0xF;
        let base = self.pc;
        let short = op & 0xFF != 0;
        let disp = if short {
            op as u8 as i8 as u32
        } else {
            self.word() as i16 as u32
        };
        let to = base.wrapping_add(disp) & ADDRESS;
        let target = self.b.konst(to);
        let s = if short { ".s" } else { ".w" };
        match cc {
            0 => {
                self.asm = format!("bra{s} ${to:x}");
                self.time = 10;
                Exit::Jump {
                    target,
                    kind: JumpKind::Jump,
                }
            }
            1 => {
                self.asm = format!("bsr{s} ${to:x}");
                self.time = 2;
                let ret = self.b.konst(self.pc);
                self.push(ret, Size::Word);
                self.fetch_next();
                self.fetch_next();
                Exit::Jump {
                    target,
                    kind: JumpKind::Call {
                        ret: self.pc & ADDRESS,
                    },
                }
            }
            _ => {
                self.asm = format!("b{}{s} ${to:x}", CONDITIONS[cc as usize]);
                let cond = self.condition(cc);
                if short {
                    self.time = 8;
                    return Exit::Branch {
                        cond,
                        target,
                        kind: JumpKind::Jump,
                        taken_cycles: 2,
                    };
                }
                // Not taking a long branch costs 2 cycles more than taking it.
                self.time = 10;
                let not = self.b.not1(cond);
                let extra = self.b.shl_k(not, 1);
                self.set(EXTRA, extra);
                Exit::Branch {
                    cond,
                    target,
                    kind: JumpKind::Jump,
                    taken_cycles: 0,
                }
            }
        }
    }

    /// `OR`, `AND`, multiplication, division, `EXG` and decimal arithmetic.
    fn line8c(&mut self, op: u32) -> Option<Exit> {
        let (mode, reg, n) = (op >> 3 & 7, op & 7, op >> 9 & 7);
        let and = op >> 12 == 0xC;
        let Some(size) = size_of(op) else {
            if !allowed(mode, reg, DATA_ANY) {
                return None;
            }
            let signed = op & 0x100 != 0;
            return Some(if and {
                self.multiply(mode, reg, n, signed)
            } else {
                self.divide(mode, reg, n, signed)
            });
        };
        if op & 0x130 == 0x100 {
            // The register forms: pairs of registers rather than operands.
            return match (size, and, mode) {
                (Size::Byte, _, _) => Some(self.pair(op, |s, x, y| s.decimal(!and, x, y))),
                (Size::Half, true, 0 | 1) | (Size::Word, true, 1) => {
                    let (x, y) = match (size, mode) {
                        (Size::Half, 0) => (d(n), d(reg)),
                        (Size::Half, _) => (a(n), a(reg)),
                        _ => (d(n), a(reg)),
                    };
                    let name = |r: Reg| format!("{}{}", if r.0 < 8 { 'd' } else { 'a' }, r.0 & 7);
                    self.asm = format!("exg {},{}", name(x), name(y));
                    let (p, q) = (self.get(x), self.get(y));
                    self.set(x, q);
                    self.set(y, p);
                    self.fetch_next();
                    self.idle(2);
                    Some(Exit::Next)
                }
                _ => None,
            };
        }
        let op2 = if and { BinOp::And } else { BinOp::Or };
        let name = if and { "and" } else { "or" };
        self.dyadic(op, size, name, DATA_ANY, |s, x, y| {
            let v = s.b.bin(op2, x, y);
            s.logic(v, size);
            v
        })
    }

    /// An operation between a data register and an operand, either way round.
    fn dyadic(
        &mut self,
        op: u32,
        size: Size,
        name: &str,
        kinds: u32,
        f: impl FnOnce(&mut Self, Temp, Temp) -> Temp,
    ) -> Option<Exit> {
        let (mode, reg, n) = (op >> 3 & 7, op & 7, op >> 9 & 7);
        if op & 0x100 == 0 {
            if !allowed(mode, reg, kinds) {
                return None;
            }
            let (ea, s) = self.operand(mode, reg, size, false);
            self.asm = format!("{name}{} {s},d{n}", suffix(size));
            let y = self.read(ea, size);
            let x = self.low(d(n), size);
            self.fetch_next();
            if size == Size::Word {
                self.idle(if matches!(ea, Ea::Memory(_)) { 2 } else { 4 });
            }
            let v = f(self, x, y);
            self.set_data(n, v, size);
        } else {
            if !allowed(mode, reg, ALTERABLE) {
                return None;
            }
            let (ea, s) = self.operand(mode, reg, size, false);
            self.asm = format!("{name}{} d{n},{s}", suffix(size));
            let x = self.read(ea, size);
            let y = self.low(d(n), size);
            self.fetch_next();
            let v = f(self, x, y);
            self.write(ea, v, size);
        }
        Some(Exit::Next)
    }

    /// `ABCD`, `SBCD`, `ADDX` and `SUBX`: between two data registers, or
    /// between memory below two address registers.
    fn pair(&mut self, op: u32, f: impl FnOnce(&mut Self, Temp, Temp) -> Temp) -> Exit {
        let (reg, n) = (op & 7, op >> 9 & 7);
        let size = size_of(op).unwrap_or(Size::Byte);
        let decimal = matches!(op >> 12, 0x8 | 0xC);
        let name = match op >> 12 {
            0x8 => "sbcd",
            0x9 => "subx",
            0xC => "abcd",
            _ => "addx",
        };
        if op & 8 == 0 {
            self.asm = format!("{name}{} d{reg},d{n}", suffix(size));
            let (x, y) = (self.low(d(n), size), self.low(d(reg), size));
            self.fetch_next();
            if size == Size::Word {
                self.idle(4);
            } else if decimal {
                self.idle(2);
            }
            let v = f(self, x, y);
            self.set_data(n, v, size);
            return Exit::Next;
        }
        let (from, s) = self.operand(4, reg, size, false);
        let y = self.read(from, size);
        let (to, t) = self.operand(4, n, size, true);
        self.asm = format!("{name}{} {s},{t}", suffix(size));
        let x = self.read(to, size);
        let v = f(self, x, y);
        let Ea::Memory(at) = to else {
            return Exit::Next;
        };
        if size == Size::Word {
            // The lower word is written before the fetch, the upper after.
            let low = self.b.add_k(at, 2);
            self.store(low, v, Size::Half);
            self.fetch_next();
            let high = self.b.shr_k(v, 16);
            self.store(at, high, Size::Half);
        } else {
            self.fetch_next();
            self.store(at, v, size);
        }
        Exit::Next
    }

    fn multiply(&mut self, mode: u32, reg: u32, n: u32, signed: bool) -> Exit {
        let (ea, s) = self.operand(mode, reg, Size::Half, false);
        self.asm = format!("mul{} {s},d{n}", if signed { 's' } else { 'u' });
        let y = self.read(ea, Size::Half);
        let x = self.low(d(n), Size::Half);
        self.fetch_next();
        self.idle(34);
        // Two cycles for each 1 in the operand, or, signed, for each place
        // where its bits change.
        let marks = if signed {
            let up = self.b.shl_k(y, 1);
            let t = self.b.xor(up, y);
            self.b.and_k(t, 0xFFFF)
        } else {
            y
        };
        let count = self.ones(marks);
        let extra = self.b.shl_k(count, 1);
        self.set(EXTRA, extra);
        let (x, y) = if signed {
            (self.extend(x, Size::Half), self.extend(y, Size::Half))
        } else {
            (x, y)
        };
        let v = self.b.bin(BinOp::Mul, x, y);
        self.logic(v, Size::Word);
        self.set(d(n), v);
        Exit::Next
    }

    /// How many bits of the 16-bit `v` are 1.
    fn ones(&mut self, v: Temp) -> Temp {
        let b = &mut self.b;
        let mut v = v;
        for (shift, m) in [(1, 0x5555), (2, 0x3333), (4, 0x0F0F), (8, 0x00FF)] {
            let hi = b.shr_k(v, shift);
            let (hi, lo) = (b.and_k(hi, m), b.and_k(v, m));
            v = b.add(hi, lo);
        }
        v
    }

    fn divide(&mut self, mode: u32, reg: u32, n: u32, signed: bool) -> Exit {
        let (ea, s) = self.operand(mode, reg, Size::Half, false);
        self.asm = format!("div{} {s},d{n}", if signed { 's' } else { 'u' });
        let y = self.read(ea, Size::Half);
        let y = if signed {
            self.extend(y, Size::Half)
        } else {
            y
        };
        let x = self.get(d(n));
        self.fetch_next();
        let zero = self.b.is_zero(y);
        let (f, q, r) = if signed {
            (func::DIVS_CYCLES, BinOp::DivS, BinOp::RemS)
        } else {
            (func::DIVU_CYCLES, BinOp::DivU, BinOp::RemU)
        };
        let cycles = self.b.call(f, &[x, y]);
        let cycles = self.b.add_k(cycles, 4u32.wrapping_neg());
        let none = self.b.konst(0);
        let extra = self.b.select(zero, none, cycles);
        self.set(EXTRA, extra);
        let (quotient, rest) = (self.b.bin(q, x, y), self.b.bin(r, x, y));
        let over = if signed {
            let short = self.extend(quotient, Size::Half);
            let same = self.b.bin(BinOp::Eq, short, quotient);
            self.b.not1(same)
        } else {
            self.b.bin_k(BinOp::GtU, quotient, 0xFFFF)
        };
        let low = self.b.and_k(quotient, 0xFFFF);
        let high = self.b.shl_k(rest, 16);
        let v = self.b.or(high, low);
        let keep = self.b.or(over, zero);
        let v = self.b.select(keep, x, v);
        self.set(d(n), v);
        // An overflow leaves N set and Z clear, and dividing by zero clears
        // them all.
        let one = self.b.konst(1);
        let (neg, eq) = (self.b.shr_k(low, 15), self.b.is_zero(low));
        let neg = self.b.select(over, one, neg);
        let eq = self.b.select(over, none, eq);
        for (reg, t) in [(FN, neg), (FZ, eq), (FV, over)] {
            let t = self.b.select(zero, none, t);
            self.set(reg, t);
        }
        self.set(FC, none);
        let target = self.raise(zero, ZERO_DIVIDE, self.pc, false);
        Exit::Branch {
            cond: zero,
            target,
            kind: JumpKind::Jump,
            taken_cycles: EXCEPTION,
        }
    }

    /// `ADD`, `SUB` and their forms for address registers and with X.
    fn add_sub(&mut self, op: u32) -> Option<Exit> {
        let (mode, reg, n) = (op >> 3 & 7, op & 7, op >> 9 & 7);
        let sub = op >> 12 == 9;
        let name = if sub { "sub" } else { "add" };
        let Some(size) = size_of(op) else {
            let size = if op & 0x100 != 0 {
                Size::Word
            } else {
                Size::Half
            };
            if !allowed(mode, reg, ANY) {
                return None;
            }
            let (ea, s) = self.operand(mode, reg, size, false);
            self.asm = format!("{name}a{} {s},a{n}", suffix(size));
            let y = self.read(ea, size);
            let y = self.extend(y, size);
            let x = self.get(a(n));
            let v = self.b.bin(if sub { BinOp::Sub } else { BinOp::Add }, x, y);
            self.set(a(n), v);
            self.fetch_next();
            let quick = size == Size::Word && matches!(ea, Ea::Memory(_));
            self.idle(if quick { 2 } else { 4 });
            return Some(Exit::Next);
        };
        if op & 0x130 == 0x100 {
            return Some(self.pair(op, |s, x, y| {
                let carry = s.get(FX);
                s.arithmetic(sub, x, y, Some(carry), size, true)
            }));
        }
        let kinds = if size == Size::Byte { DATA_ANY } else { ANY };
        self.dyadic(op, size, name, kinds, |s, x, y| {
            s.arithmetic(sub, x, y, None, size, true)
        })
    }

    /// `CMP`, `CMPA`, `CMPM` and `EOR`.
    fn compare(&mut self, op: u32) -> Option<Exit> {
        let (mode, reg, n) = (op >> 3 & 7, op & 7, op >> 9 & 7);
        let Some(size) = size_of(op) else {
            let size = if op & 0x100 != 0 {
                Size::Word
            } else {
                Size::Half
            };
            if !allowed(mode, reg, ANY) {
                return None;
            }
            let (ea, s) = self.operand(mode, reg, size, false);
            self.asm = format!("cmpa{} {s},a{n}", suffix(size));
            let y = self.read(ea, size);
            let y = self.extend(y, size);
            let x = self.get(a(n));
            self.arithmetic(true, x, y, None, Size::Word, false);
            self.fetch_next();
            self.idle(2);
            return Some(Exit::Next);
        };
        if op & 0x100 == 0 {
            let kinds = if size == Size::Byte { DATA_ANY } else { ANY };
            if !allowed(mode, reg, kinds) {
                return None;
            }
            let (ea, s) = self.operand(mode, reg, size, false);
            self.asm = format!("cmp{} {s},d{n}", suffix(size));
            let y = self.read(ea, size);
            let x = self.low(d(n), size);
            self.arithmetic(true, x, y, None, size, false);
            self.fetch_next();
            if size == Size::Word {
                self.idle(2);
            }
            return Some(Exit::Next);
        }
        if mode == 1 {
            let (from, s) = self.operand(3, reg, size, false);
            let y = self.read(from, size);
            let (to, t) = self.operand(3, n, size, false);
            self.asm = format!("cmpm{} {s},{t}", suffix(size));
            let x = self.read(to, size);
            self.arithmetic(true, x, y, None, size, false);
            self.fetch_next();
            return Some(Exit::Next);
        }
        if !allowed(mode, reg, DATA_ALTERABLE) {
            return None;
        }
        let (ea, s) = self.operand(mode, reg, size, false);
        self.asm = format!("eor{} d{n},{s}", suffix(size));
        let x = self.read(ea, size);
        let y = self.low(d(n), size);
        let v = self.b.xor(x, y);
        self.logic(v, size);
        self.fetch_next();
        if mode == 0 && size == Size::Word {
            self.idle(4);
        }
        self.write(ea, v, size);
        Some(Exit::Next)
    }

    fn shift(&mut self, op: u32) -> Option<Exit> {
        let (mode, reg) = (op >> 3 & 7, op & 7);
        let left = op & 0x100 != 0;
        let names = ["as", "ls", "rox", "ro"];
        let side = if left { 'l' } else { 'r' };
        let Some(size) = size_of(op) else {
            // One place, in memory.
            if op & 0x800 != 0 || !allowed(mode, reg, ALTERABLE) {
                return None;
            }
            let kind = op >> 9 & 3;
            let (ea, s) = self.operand(mode, reg, Size::Half, false);
            self.asm = format!("{}{side} {s}", names[kind as usize]);
            let v = self.read(ea, Size::Half);
            let one = self.b.konst(1);
            let r = self.shifted(kind, left, v, one, Size::Half);
            self.fetch_next();
            self.write(ea, r, Size::Half);
            return Some(Exit::Next);
        };
        let kind = op >> 3 & 3;
        let n = op >> 9 & 7;
        self.fetch_next();
        self.idle(if size == Size::Word { 4 } else { 2 });
        let (count, s) = if op & 0x20 != 0 {
            let count = self.get(d(n));
            let count = self.b.and_k(count, 63);
            let extra = self.b.shl_k(count, 1);
            self.set(EXTRA, extra);
            (count, format!("d{n}"))
        } else {
            let count = n.wrapping_sub(1) % 8 + 1;
            self.idle(2 * count);
            (self.b.konst(count), format!("#{count}"))
        };
        self.asm = format!("{}{side}{} {s},d{reg}", names[kind as usize], suffix(size));
        let v = self.low(d(reg), size);
        let r = self.shifted(kind, left, v, count, size);
        self.set_data(reg, r, size);
        Some(Exit::Next)
    }

    /// `v` shifted or rotated by `count` places (0 to 63), with its codes.
    /// Kinds are 0 arithmetic, 1 logical, 2 rotate through X, 3 rotate.
    fn shifted(&mut self, kind: u32, left: bool, v: Temp, count: Temp, size: Size) -> Temp {
        use BinOp::{Sar, Shl, Shr};
        let width = bits(size);
        let none = self.b.is_zero(count);
        let less = self.b.add_k(count, u32::MAX);
        let old_x = self.get(FX);
        let zero = self.b.konst(0);
        // The last bit shifted out, for a count that isn't 0.
        let (r, out) = match (kind, left) {
            (0 | 1, true) => {
                let r = self.b.bin(Shl, v, count);
                let before = self.b.bin(Shl, v, less);
                let out = self.b.shr_k(before, width - 1);
                (r, self.b.and_k(out, 1))
            }
            (0, false) => {
                let wide = self.extend(v, size);
                let r = self.b.bin(Sar, wide, count);
                let before = self.b.bin(Sar, wide, less);
                (r, self.b.and_k(before, 1))
            }
            (1, false) => {
                let r = self.b.bin(Shr, v, count);
                let before = self.b.bin(Shr, v, less);
                (r, self.b.and_k(before, 1))
            }
            (2, _) => {
                // X is one more bit of what turns.
                let k = self.b.bin_k(BinOp::RemU, count, width + 1);
                let k1 = self.b.add_k(k, u32::MAX);
                let size_k = self.b.konst(width);
                let rest = self.b.sub(size_k, k);
                let rest1 = self.b.add_k(rest, 1);
                let (r, out) = if left {
                    let p = self.b.bin(Shl, v, k);
                    let q = self.b.bin(Shl, old_x, k1);
                    let s = self.b.bin(Shr, v, rest1);
                    let r = self.b.or(p, q);
                    (self.b.or(r, s), self.b.bin(Shr, v, rest))
                } else {
                    let p = self.b.bin(Shr, v, k);
                    let q = self.b.bin(Shl, old_x, rest);
                    let s = self.b.bin(Shl, v, rest1);
                    let r = self.b.or(p, q);
                    (self.b.or(r, s), self.b.bin(Shr, v, k1))
                };
                let out = self.b.and_k(out, 1);
                (r, self.b.select(k, out, old_x))
            }
            _ => {
                let k = self.b.and_k(count, width - 1);
                let size_k = self.b.konst(width);
                let rest = self.b.sub(size_k, k);
                let (p, q) = if left { (Shl, Shr) } else { (Shr, Shl) };
                let (p, q) = (self.b.bin(p, v, k), self.b.bin(q, v, rest));
                let r = self.b.or(p, q);
                let out = if left { r } else { self.b.shr_k(r, width - 1) };
                (r, self.b.and_k(out, 1))
            }
        };
        let r = self.cut(r, size);
        self.logic(r, size);
        let c = match kind {
            // A rotation through X by no places still copies X to C.
            2 => self.b.select(none, old_x, out),
            _ => self.b.select(none, zero, out),
        };
        self.set(FC, c);
        if kind != 3 {
            let x = self.b.select(none, old_x, out);
            self.set(FX, x);
        }
        if kind == 0 && left {
            // Overflow: the sign changed on the way, so the bits that were
            // it at some point are not all the same.
            let top = self.b.konst(mask(size));
            let kept = self.b.bin(Shr, top, count);
            let kept = self.b.shr_k(kept, 1);
            let signs = self.b.xor(top, kept);
            let held = self.b.and(v, signs);
            let some = self.b.is_zero(held);
            let some = self.b.not1(some);
            let all = self.b.bin(BinOp::Eq, held, signs);
            let mixed = self.b.not1(all);
            // By its whole width or more, zeros have been the sign too.
            let far = self.b.bin_k(BinOp::GtU, count, width - 1);
            let mixed = self.b.or(mixed, far);
            let v = self.b.and(some, mixed);
            self.set(FV, v);
        }
        r
    }
}

/// Lift the instruction at `addr`.
pub fn lift(addr: u32, fetch: &mut dyn FnMut(u32) -> u8, isa: M68000) -> Inst {
    let op = (fetch(addr) as u32) << 8 | fetch(addr.wrapping_add(1) & ADDRESS) as u32;
    let mut l = Lifter::new(addr, &mut *fetch);
    let exit = match l.instruction(op, isa) {
        Some(exit) => exit,
        None => {
            l = Lifter::new(addr, fetch);
            let vector = match op >> 12 {
                0xA => LINE_A,
                0xF => LINE_F,
                _ => ILLEGAL,
            };
            l.asm = format!("dc.w ${op:04x}");
            l.trap(vector, addr, JumpKind::Jump)
        }
    };
    let Lifter {
        mut b,
        pc,
        time,
        accesses,
        new,
        asm,
        ..
    } = l;
    for (reg, v) in new {
        b.set(reg, v);
    }
    let len = pc.wrapping_sub(addr);
    let mut inst = b.finish(addr, len, time, asm, exit);
    set_times(&mut inst.ops, &accesses, time);
    inst
}

/// Give each access its time before the instruction's end, now it is known.
fn set_times(ops: &mut [Op], accesses: &[(Temp, u32)], end: u32) {
    for op in ops {
        match op {
            Op::Const { dst, value } => {
                if let Some((_, at)) = accesses.iter().find(|(t, _)| t == dst) {
                    // An exception's accesses are past the end.
                    *value = (end.saturating_sub(*at) / 2).min(0xFF) << 24;
                }
            }
            Op::If { ops, .. } => set_times(ops, accesses, end),
            _ => {}
        }
    }
}
