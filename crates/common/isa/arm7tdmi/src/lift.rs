//! Lifting ARM and Thumb instructions to IR.

use crate::*;
use hoist_ir::{BinOp, Builder, Exit, JumpKind, Size, Temp};

fn word(fetch: &mut dyn FnMut(u32) -> u8, addr: u32) -> u32 {
    half(fetch, addr) | half(fetch, addr.wrapping_add(2)) << 16
}

fn half(fetch: &mut dyn FnMut(u32) -> u8, addr: u32) -> u32 {
    u16::from_le_bytes([fetch(addr), fetch(addr.wrapping_add(1))]) as u32
}

/// Sign-extend the low `bits` of `v`.
const fn sext(v: u32, bits: u32) -> u32 {
    (((v << (32 - bits)) as i32) >> (32 - bits)) as u32
}

const fn bit(w: u32, n: u32) -> bool {
    w >> n & 1 != 0
}

/// The bits a status register has. The rest read as 0.
const PSR_BITS: u32 = 0xF000_00FF;

/// Data processing operations, as ARM numbers them.
mod alu {
    pub const AND: u32 = 0;
    pub const EOR: u32 = 1;
    pub const SUB: u32 = 2;
    pub const RSB: u32 = 3;
    pub const ADD: u32 = 4;
    pub const ADC: u32 = 5;
    pub const SBC: u32 = 6;
    pub const RSC: u32 = 7;
    pub const TST: u32 = 8;
    pub const TEQ: u32 = 9;
    pub const CMP: u32 = 10;
    pub const CMN: u32 = 11;
    pub const ORR: u32 = 12;
    pub const MOV: u32 = 13;
    pub const BIC: u32 = 14;
    pub const MVN: u32 = 15;

    /// Only sets flags.
    pub const fn compares(op: u32) -> bool {
        matches!(op, TST..=CMN)
    }

    /// Sets the carry from the shifter, and leaves the overflow flag.
    pub const fn logical(op: u32) -> bool {
        matches!(op, AND | EOR | TST | TEQ | ORR | MOV | BIC | MVN)
    }
}

/// A jump an instruction makes.
struct Jump {
    target: Temp,
    kind: JumpKind,
}

/// One instruction being lifted.
struct Lift {
    b: Builder,
    /// Its address, with [`THUMB`].
    addr: u32,
    jump: Option<Jump>,
}

/// How much a shift is by.
enum Amount {
    Imm(u32),
    Reg(Temp),
}

/// What a load gives.
#[derive(Clone, Copy, PartialEq)]
enum Load {
    Word,
    Half,
    Byte,
    SignedHalf,
    SignedByte,
}

impl Lift {
    fn thumb(&self) -> bool {
        self.addr & THUMB != 0
    }

    /// The program counter as the instruction reads it: two instructions on.
    fn pc(&self) -> u32 {
        if self.thumb() {
            (self.addr & !1).wrapping_add(4)
        } else {
            self.addr.wrapping_add(8)
        }
    }

    /// Where the next instruction is, with [`THUMB`].
    fn next(&self) -> u32 {
        self.addr.wrapping_add(if self.thumb() { 2 } else { 4 })
    }

    fn fetch(&mut self) {
        let at = self.b.konst(self.pc() | (self.addr & THUMB));
        self.b.call(FETCH, &[at]);
    }

    fn idle(&mut self, n: u32) {
        let n = self.b.konst(n);
        self.b.call(IDLE, &[n]);
    }

    /// Register `r`; the program counter reads `ahead` bytes further on.
    fn get_ahead(&mut self, r: u32, ahead: u32) -> Temp {
        if r == 15 {
            self.b.konst(self.pc().wrapping_add(ahead))
        } else {
            self.b.get(gpr(r))
        }
    }

    fn get(&mut self, r: u32) -> Temp {
        self.get_ahead(r, 0)
    }

    /// Jump to `target`, which has [`THUMB`] set if it is Thumb code.
    fn jump(&mut self, target: Temp, kind: JumpKind) {
        self.b.call(REFILL, &[target]);
        self.jump = Some(Jump { target, kind });
    }

    /// Jump to `to` in the current state, as every write of the program
    /// counter but `BX` does.
    fn jump_here(&mut self, to: Temp, kind: JumpKind) {
        let target = if self.thumb() {
            let one = self.b.konst(1);
            self.b.or(to, one)
        } else {
            self.b.and_k(to, !3)
        };
        self.jump(target, kind);
    }

    /// Jump to `to`, in Thumb if `thumb` is not 0.
    fn jump_state(&mut self, to: Temp, thumb: Temp, kind: JumpKind) {
        let one = self.b.konst(1);
        let t = self.b.or(to, one);
        let a = self.b.and_k(to, !3);
        let target = self.b.select(thumb, t, a);
        self.jump(target, kind);
    }

    /// Write `v` to register `r`; a write of the program counter jumps.
    fn set(&mut self, r: u32, v: Temp, kind: JumpKind) {
        if r == 15 {
            self.jump_here(v, kind);
        } else {
            self.b.set(gpr(r), v);
        }
    }

    // ---- The status registers ----

    /// Set the negative and zero flags from `v`.
    fn set_nz(&mut self, v: Temp) {
        let n = self.b.shr_k(v, 31);
        self.b.set(N, n);
        let z = self.b.is_zero(v);
        self.b.set(Z, z);
    }

    /// The status register.
    fn cpsr(&mut self) -> Temp {
        let b = &mut self.b;
        let mut v = b.get(MODE);
        for (r, at) in [(N, 31), (Z, 30), (C, 29), (V, 28), (I, 7), (F, 6)] {
            let x = b.get(r);
            let x = b.shl_k(x, at);
            v = b.or(v, x);
        }
        if self.addr & THUMB != 0 {
            let t = b.konst(1 << 5);
            v = b.or(v, t);
        }
        v
    }

    fn set_flags_from(&mut self, v: Temp) {
        for (r, at) in [(N, 31), (Z, 30), (C, 29), (V, 28)] {
            let x = self.b.shr_k(v, at);
            self.b.set(r, x);
        }
    }

    /// Set the status register's low byte from `v`: the interrupt masks and
    /// the mode, whose registers swap in.
    fn set_control_from(&mut self, v: Temp) {
        let i = self.b.shr_k(v, 7);
        self.b.set(I, i);
        let f = self.b.shr_k(v, 6);
        self.b.set(F, f);
        // Bit 4 of the mode is always set on this chip.
        let m = self.b.and_k(v, 0x0F);
        let sixteen = self.b.konst(0x10);
        let m = self.b.or(m, sixteen);
        self.set_mode(m);
    }

    /// Whether mode `m` uses each bank.
    fn banks_of(&mut self, m: Temp) -> [Temp; BANKS.len()] {
        let b = &mut self.b;
        let mut other = b.konst(0);
        let mut uses = [other; BANKS.len()];
        for (u, bank) in uses.iter_mut().zip(BANKS).skip(1) {
            *u = b.bin_k(BinOp::Eq, m, bank.mode);
            other = b.or(other, *u);
        }
        uses[0] = b.not1(other);
        uses
    }

    fn copy(&mut self, to: Reg, from: Reg) {
        let v = self.b.get(from);
        self.b.set(to, v);
    }

    /// Switch to mode `m`: put the current mode's registers away, and get the
    /// new one's.
    fn set_mode(&mut self, m: Temp) {
        let old = self.b.get(MODE);
        let same = self.b.bin(BinOp::Eq, old, m);
        let differs = self.b.not1(same);
        let from = self.banks_of(old);
        let to = self.banks_of(m);
        self.b.begin_if(differs);
        for (used, bank) in from.into_iter().zip(BANKS) {
            self.b.begin_if(used);
            self.copy(bank.sp, SP);
            self.copy(bank.lr, LR);
            self.copy(bank.spsr, SPSR);
            self.b.end_if();
        }
        for (used, bank) in to.into_iter().zip(BANKS) {
            self.b.begin_if(used);
            self.copy(SP, bank.sp);
            self.copy(LR, bank.lr);
            self.copy(SPSR, bank.spsr);
            self.b.end_if();
        }
        // In or out of FIQ mode.
        let fiq = self.b.xor(from[1], to[1]);
        self.b.begin_if(fiq);
        for n in 0..5 {
            let (here, there) = (gpr(8 + n), Reg(OTHER_R8.0 + n as u16));
            let x = self.b.get(here);
            let y = self.b.get(there);
            self.b.set(here, y);
            self.b.set(there, x);
        }
        self.b.end_if();
        self.b.set(MODE, m);
        self.b.end_if();
    }

    /// Whether the current mode has a saved status register: user and system
    /// mode don't.
    fn has_spsr(&mut self) -> Temp {
        let m = self.b.get(MODE);
        let user = self.banks_of(m)[0];
        self.b.not1(user)
    }

    /// The saved status register, or the status register in a mode without one.
    fn spsr(&mut self) -> Temp {
        let has = self.has_spsr();
        let s = self.b.get(SPSR);
        let c = self.cpsr();
        self.b.select(has, s, c)
    }

    /// End an exception handler: the saved status register becomes the
    /// status register, and the CPU carries on at `to`.
    fn restore(&mut self, to: Temp) {
        let s = self.spsr();
        self.set_flags_from(s);
        self.set_control_from(s);
        let t = self.b.and_k(s, 1 << 5);
        self.jump_state(to, t, JumpKind::ReturnFromInterrupt);
    }

    /// Take an exception into mode `m` at `vector`, returning after this
    /// instruction.
    fn exception(&mut self, m: u32, vector: u32) {
        let s = self.cpsr();
        let m = self.b.konst(m);
        self.set_mode(m);
        self.b.set(SPSR, s);
        self.b.set_const(LR, self.next() & !THUMB);
        self.b.set_const(I, 1);
        let to = self.b.konst(vector);
        let ret = self.next();
        self.jump(to, JumpKind::Call { ret });
    }

    /// Whether the condition `cond` (0 to 13) holds.
    fn condition(&mut self, cond: u32) -> Temp {
        let b = &mut self.b;
        let holds = match cond >> 1 {
            0 => b.get(Z),
            1 => b.get(C),
            2 => b.get(N),
            3 => b.get(V),
            4 => {
                let (c, z) = (b.get(C), b.get(Z));
                let nz = b.not1(z);
                b.and(c, nz)
            }
            k => {
                let (n, v) = (b.get(N), b.get(V));
                let differ = b.xor(n, v);
                let ge = b.not1(differ);
                if k == 5 {
                    ge
                } else {
                    let z = b.get(Z);
                    let nz = b.not1(z);
                    b.and(ge, nz)
                }
            }
        };
        if cond & 1 != 0 { b.not1(holds) } else { holds }
    }

    // ---- Arithmetic ----

    /// `x` shifted by shift `kind` (0 to 3), and the carry out if `carry` is
    /// asked for.
    fn shift(&mut self, kind: u32, x: Temp, by: Amount, carry: bool) -> (Temp, Option<Temp>) {
        let b = &mut self.b;
        match by {
            Amount::Imm(n) => {
                let bit_of = |b: &mut Builder, n: u32| {
                    let v = b.shr_k(x, n);
                    b.and_k(v, 1)
                };
                match (kind, n) {
                    (0, 0) => (x, carry.then(|| b.get(C))),
                    (0, _) => (b.shl_k(x, n), carry.then(|| bit_of(b, 32 - n))),
                    // An amount of 0 stands for 32.
                    (1, 0) => (b.konst(0), carry.then(|| b.shr_k(x, 31))),
                    (1, _) => (b.shr_k(x, n), carry.then(|| bit_of(b, n - 1))),
                    (2, 0) => (b.bin_k(BinOp::Sar, x, 31), carry.then(|| b.shr_k(x, 31))),
                    (2, _) => (b.bin_k(BinOp::Sar, x, n), carry.then(|| bit_of(b, n - 1))),
                    // For a rotate, it is by one through the carry.
                    (_, 0) => {
                        let c = b.get(C);
                        let top = b.shl_k(c, 31);
                        let rest = b.shr_k(x, 1);
                        (b.or(top, rest), carry.then(|| b.and_k(x, 1)))
                    }
                    _ => {
                        let lo = b.shr_k(x, n);
                        let hi = b.shl_k(x, 32 - n);
                        (b.or(lo, hi), carry.then(|| bit_of(b, n - 1)))
                    }
                }
            }
            Amount::Reg(n) => {
                let n = b.and_k(n, 0xFF);
                let less = |b: &mut Builder| {
                    let one = b.konst(1);
                    b.sub(n, one)
                };
                // Shifts by 32 and over give 0 (or the sign), as the CPU's
                // do, and a shift by 0 is told apart below.
                let (v, out) = match kind {
                    0 => {
                        let v = b.bin(BinOp::Shl, x, n);
                        let out = carry.then(|| {
                            let k = b.konst(32);
                            let up = b.sub(k, n);
                            b.bin(BinOp::Shr, x, up)
                        });
                        (v, out)
                    }
                    1 | 2 => {
                        let op = if kind == 1 { BinOp::Shr } else { BinOp::Sar };
                        let v = b.bin(op, x, n);
                        let out = carry.then(|| {
                            let up = less(b);
                            b.bin(op, x, up)
                        });
                        (v, out)
                    }
                    _ => {
                        let v = rotate(b, x, n);
                        (v, carry.then(|| b.shr_k(v, 31)))
                    }
                };
                let out = out.map(|o| {
                    let o = b.and_k(o, 1);
                    let c = b.get(C);
                    b.select(n, o, c)
                });
                (v, out)
            }
        }
    }

    /// `x + y`, or with `carry` (0 or 1) added too.
    fn add(&mut self, x: Temp, y: Temp, carry: Option<Temp>, flags: bool) -> Temp {
        let b = &mut self.b;
        let mut v = b.add(x, y);
        if let Some(c) = carry {
            v = b.add(v, c);
        }
        if flags {
            let mut out = b.bin(BinOp::LtU, v, x);
            if let Some(c) = carry {
                // All ones and a carry added come back to `x`.
                let same = b.bin(BinOp::Eq, v, x);
                let wrapped = b.and(same, c);
                out = b.or(out, wrapped);
            }
            b.set(C, out);
            let p = b.xor(x, v);
            let q = b.xor(y, v);
            let o = b.and(p, q);
            let o = b.shr_k(o, 31);
            b.set(V, o);
            self.set_nz(v);
        }
        v
    }

    /// `x - y`, or with `carry` (0 or 1) less `1 - carry`.
    fn sub(&mut self, x: Temp, y: Temp, carry: Option<Temp>, flags: bool) -> Temp {
        let b = &mut self.b;
        let mut v = b.sub(x, y);
        if let Some(c) = carry {
            let borrow = b.not1(c);
            v = b.sub(v, borrow);
        }
        if flags {
            // The carry is set when there is no borrow.
            let out = match carry {
                None => {
                    let borrow = b.bin(BinOp::LtU, x, y);
                    b.not1(borrow)
                }
                Some(c) => {
                    let more = b.bin(BinOp::GtU, x, y);
                    let same = b.bin(BinOp::Eq, x, y);
                    let exact = b.and(same, c);
                    b.or(more, exact)
                }
            };
            b.set(C, out);
            let p = b.xor(x, y);
            let q = b.xor(x, v);
            let o = b.and(p, q);
            let o = b.shr_k(o, 31);
            b.set(V, o);
            self.set_nz(v);
        }
        v
    }

    /// Data processing operation `op` on `x` and `y`. `carry` is the
    /// shifter's, for the flags of logical operations.
    fn alu(&mut self, op: u32, x: Temp, y: Temp, carry: Option<Temp>, flags: bool) -> Temp {
        let c = matches!(op, alu::ADC | alu::SBC | alu::RSC).then(|| self.b.get(C));
        let v = match op {
            alu::SUB | alu::CMP | alu::SBC => return self.sub(x, y, c, flags),
            alu::RSB | alu::RSC => return self.sub(y, x, c, flags),
            alu::ADD | alu::CMN | alu::ADC => return self.add(x, y, c, flags),
            alu::AND | alu::TST => self.b.and(x, y),
            alu::EOR | alu::TEQ => self.b.xor(x, y),
            alu::ORR => self.b.or(x, y),
            alu::MOV => y,
            alu::BIC => {
                let not = self.b.bin_k(BinOp::Xor, y, u32::MAX);
                self.b.and(x, not)
            }
            _ => self.b.bin_k(BinOp::Xor, y, u32::MAX),
        };
        if flags {
            self.set_nz(v);
            if let Some(c) = carry {
                self.b.set(C, c);
            }
        }
        v
    }

    /// The internal cycles multiplying by `y` takes, plus `more`: one for
    /// each byte up to the last that isn't all zeros (or all ones, when
    /// `signed`).
    fn multiply_time(&mut self, y: Temp, signed: bool, more: u32) {
        let b = &mut self.b;
        let y = if signed {
            let sign = b.bin_k(BinOp::Sar, y, 31);
            b.xor(y, sign)
        } else {
            y
        };
        let mut n = b.konst(1 + more);
        for k in [0xFF, 0xFFFF, 0xFF_FFFF] {
            let over = b.bin_k(BinOp::GtU, y, k);
            n = b.add(n, over);
        }
        b.call(IDLE, &[n]);
    }

    // ---- Memory ----

    /// Load from `at` as `how` says, as the CPU does from any address: a word
    /// or halfword that isn't aligned comes rotated.
    fn load(&mut self, at: Temp, how: Load) -> Temp {
        let b = &mut self.b;
        match how {
            Load::Word => {
                let v = b.load_sized(at, Size::Word);
                self.rotated(v, at, 3)
            }
            Load::Half => {
                let v = b.load_sized(at, Size::Half);
                self.rotated(v, at, 1)
            }
            Load::Byte => b.load_sized(at, Size::Byte),
            Load::SignedByte => {
                let v = b.load_sized(at, Size::Byte);
                let v = b.shl_k(v, 24);
                b.bin_k(BinOp::Sar, v, 24)
            }
            Load::SignedHalf => {
                // From an odd address, the sign-extended byte there.
                let v = b.load_sized(at, Size::Half);
                let v = b.shl_k(v, 16);
                let odd = b.and_k(at, 1);
                let odd = b.shl_k(odd, 3);
                let k = b.konst(16);
                let by = b.add(k, odd);
                b.bin(BinOp::Sar, v, by)
            }
        }
    }

    /// `v`, loaded from `at`, rotated by the bytes `at` is off (by `mask`).
    fn rotated(&mut self, v: Temp, at: Temp, mask: u32) -> Temp {
        let b = &mut self.b;
        let off = b.and_k(at, mask);
        let by = b.shl_k(off, 3);
        rotate(b, v, by)
    }

    /// Load a register: the internal cycle that writes it, and `writeback`
    /// first, which the loaded value wins over.
    fn load_reg(&mut self, r: u32, at: Temp, how: Load, writeback: Option<(u32, Temp)>) {
        let v = self.load(at, how);
        self.idle(1);
        if let Some((base, to)) = writeback {
            self.b.set(gpr(base), to);
        }
        self.set(r, v, JumpKind::Jump);
    }

    /// Load or store the registers in `list` (a bit each) from the address
    /// `start` on. `base` is the base register, and `end` what it is written
    /// back as, if it is. `user` moves user mode's registers.
    fn block(
        &mut self,
        load: bool,
        list: u32,
        start: Temp,
        writeback: Option<(u32, Temp)>,
        user: bool,
    ) {
        // An empty list moves the program counter alone.
        let list = if list & 0xFFFF == 0 { 1 << 15 } else { list };
        let lowest = list.trailing_zeros();
        let mut at = start;
        let mut pc = None;
        let mut first = true;
        if load && let Some((base, to)) = writeback {
            // Before the loads, so a loaded base wins.
            self.b.set(gpr(base), to);
        }
        for r in (0..16).filter(|&r| bit(list, r)) {
            if load {
                let v = if first {
                    self.b.load_sized(at, Size::Word)
                } else {
                    self.b.call(LOAD_NEXT, &[at])
                };
                match r {
                    15 => pc = Some(v),
                    _ if user => self.set_user(r, v),
                    _ => self.b.set(gpr(r), v),
                }
            } else {
                let v = if user {
                    self.get_user(r)
                } else {
                    // The stored program counter is an instruction further on.
                    let ahead = if self.thumb() { 2 } else { 4 };
                    self.get_ahead(r, ahead)
                };
                // The base is stored as it was if it is the first, and as
                // it will be if not.
                let v = match writeback {
                    Some((base, to)) if base == r && r != lowest => to,
                    _ => v,
                };
                if first {
                    self.b.store_sized(at, v, Size::Word);
                } else {
                    self.b.call(STORE_NEXT, &[at, v]);
                }
            }
            at = self.b.add_k(at, 4);
            first = false;
        }
        if !load {
            if let Some((base, to)) = writeback {
                self.b.set(gpr(base), to);
            }
            return;
        }
        self.idle(1);
        if let Some(pc) = pc {
            self.jump_here(pc, JumpKind::Return);
        }
    }

    /// Where user mode's register `r` (8 to 14) is, if not current, and
    /// whether that is so.
    fn user_place(&mut self, r: u32) -> (Reg, Temp) {
        let m = self.b.get(MODE);
        let banks = self.banks_of(m);
        match r {
            8..=12 => (Reg(OTHER_R8.0 + (r - 8) as u16), banks[1]),
            _ => {
                let away = self.b.not1(banks[0]);
                let place = if r == 13 { BANKS[0].sp } else { BANKS[0].lr };
                (place, away)
            }
        }
    }

    /// User mode's register `r`, whatever the mode.
    fn get_user(&mut self, r: u32) -> Temp {
        if !(8..15).contains(&r) {
            return self.get_ahead(r, 4);
        }
        let (place, away) = self.user_place(r);
        let there = self.b.get(place);
        let here = self.b.get(gpr(r));
        self.b.select(away, there, here)
    }

    fn set_user(&mut self, r: u32, v: Temp) {
        if r < 8 {
            return self.b.set(gpr(r), v);
        }
        let (place, away) = self.user_place(r);
        self.b.begin_if(away);
        self.b.set(place, v);
        self.b.end_if();
        let here = self.b.not1(away);
        self.b.begin_if(here);
        self.b.set(gpr(r), v);
        self.b.end_if();
    }
}

/// `x` rotated right by `n`, of which the low 5 bits count.
fn rotate(b: &mut Builder, x: Temp, n: Temp) -> Temp {
    let n = b.and_k(n, 31);
    let lo = b.bin(BinOp::Shr, x, n);
    let k = b.konst(32);
    let up = b.sub(k, n);
    // By 32 for no rotation, which gives 0.
    let hi = b.bin(BinOp::Shl, x, up);
    b.or(lo, hi)
}

/// Whether the instruction at `addr` (with [`THUMB`]) is one the CPU has no
/// meaning for: it takes the undefined instruction exception. (The others
/// that no compiler makes do something, if only by accident.)
pub fn is_undefined(addr: u32, fetch: &mut dyn FnMut(u32) -> u8) -> bool {
    if addr & THUMB != 0 {
        let w = half(fetch, addr & !1);
        // A branch on the condition that isn't one, and the encodings later
        // CPUs use.
        return matches!(w >> 8, 0xDE | 0xB1..=0xB3 | 0xB6..=0xBB | 0xBE | 0xBF)
            || w >> 11 == 0b11101;
    }
    let w = word(fetch, addr);
    // The gap between the loads, and the coprocessors: there are none.
    (w >> 25 & 7 == 3 && bit(w, 4)) || matches!(w >> 24 & 15, 0xC..=0xE)
}

/// Whether `lo` and `hi`, two Thumb instructions in a row, are a `BL`.
pub const fn thumb_bl(lo: u32, hi: u32) -> bool {
    lo >> 11 == 0b11110 && hi >> 11 == 0b11111
}

/// Lift the instruction at `addr`.
pub fn lift(addr: u32, fetch: &mut dyn FnMut(u32) -> u8) -> Inst {
    let mut l = Lift {
        b: Builder::new(),
        addr,
        jump: None,
    };
    if addr & THUMB != 0 {
        let at = addr & !1;
        let w = half(fetch, at);
        let (mut len, mut text) = (2, thumb_asm(at, w));
        let mut cond = None;
        l.fetch();
        if w >> 11 == 0b11110 && thumb_bl(w, half(fetch, at.wrapping_add(2))) {
            let low = half(fetch, at.wrapping_add(2));
            // As two instructions, which only differ from this in between.
            let high = l.pc().wrapping_add(sext(w & 0x7FF, 11) << 12);
            let to = high.wrapping_add((low & 0x7FF) << 1);
            let next = l.b.konst(l.pc().wrapping_add(2) | THUMB);
            l.b.call(FETCH, &[next]);
            let ret = addr.wrapping_add(4);
            l.b.set_const(LR, ret);
            let target = l.b.konst(to | THUMB);
            l.jump(target, JumpKind::Call { ret });
            (len, text) = (4, format!("bl {to:#x}"));
        } else {
            cond = l.thumb_ops(w);
        }
        return l.finish(cond, len, text);
    }
    let w = word(fetch, addr);
    // Whether the instruction before set the link register for this to
    // return after it, as calls through a register are made.
    let linked = matches!(
        word(fetch, addr.wrapping_sub(4)),
        // mov lr, pc; add lr, pc, #0
        0xE1A0_E00F | 0xE28F_E000
    );
    l.fetch();
    let cond = match w >> 28 {
        14 => None,
        // Never.
        15 => Some(l.b.konst(0)),
        c => Some(l.condition(c)),
    };
    // Outside the condition, so that the exit has a constant.
    let branch = l.pc().wrapping_add(sext(w & 0xFF_FFFF, 24) << 2);
    let branch = (w >> 25 & 7 == 5).then(|| l.b.konst(branch));
    if let Some(c) = cond {
        l.b.begin_if(c);
    }
    match branch {
        Some(to) => l.branch(to, bit(w, 24)),
        None => l.arm_ops(w),
    }
    if cond.is_some() {
        l.b.end_if();
    }
    if linked && let Some(j) = &mut l.jump {
        j.kind = JumpKind::Call {
            ret: addr.wrapping_add(4),
        };
    }
    l.finish(cond, 4, arm_asm(addr, w))
}

impl Lift {
    /// The instruction, which runs only if `cond` when there is one.
    fn finish(self, cond: Option<Temp>, len: u32, text: String) -> Inst {
        let exit = match (self.jump, cond) {
            (None, _) => Exit::Next,
            (Some(Jump { target, kind }), None) => Exit::Jump { target, kind },
            (Some(Jump { target, kind }), Some(cond)) => Exit::Branch {
                cond,
                target,
                kind,
                taken_cycles: 0,
            },
        };
        self.b.finish(self.addr, len, 0, text, exit)
    }

    // ---- ARM ----

    /// B and BL.
    fn branch(&mut self, to: Temp, link: bool) {
        let kind = if link {
            let ret = self.next();
            self.b.set_const(LR, ret);
            JumpKind::Call { ret }
        } else {
            JumpKind::Jump
        };
        self.jump(to, kind);
    }

    /// The ops of the ARM instruction `w`, but for its condition and
    /// branches.
    fn arm_ops(&mut self, w: u32) {
        let rn = w >> 16 & 15;
        let rd = w >> 12 & 15;
        let rs = w >> 8 & 15;
        let rm = w & 15;
        match w >> 25 & 7 {
            0 if w & 0x0FFF_FFD0 == 0x012F_FF10 => self.bx(rm),
            0 if w & 0x90 == 0x90 => match w >> 5 & 3 {
                0 if w >> 23 & 3 == 0 => {
                    // MUL, MLA.
                    let x = self.get(rm);
                    let y = self.get(rs);
                    let accumulate = bit(w, 21);
                    let mut v = self.b.bin(BinOp::Mul, x, y);
                    if accumulate {
                        // Read a cycle after the others.
                        let a = self.get_ahead(rd, 4);
                        v = self.b.add(v, a);
                    }
                    self.multiply_time(y, true, accumulate as u32);
                    if bit(w, 20) {
                        self.set_nz(v);
                    }
                    self.set(rn, v, JumpKind::Jump);
                }
                0 if w >> 23 & 3 == 1 => self.multiply_long(w),
                0 => {
                    // SWP: the write holds the bus from the read on.
                    let at = self.get(rn);
                    let src = self.get_ahead(rm, 4);
                    if bit(w, 22) {
                        let v = self.load(at, Load::Byte);
                        self.b.store_sized(at, src, Size::Byte);
                        self.idle(1);
                        self.set(rd, v, JumpKind::Jump);
                    } else {
                        let v = self.load(at, Load::Word);
                        self.b.store_sized(at, src, Size::Word);
                        self.idle(1);
                        self.set(rd, v, JumpKind::Jump);
                    }
                }
                sh => {
                    let offset = if bit(w, 22) {
                        self.b.konst((w >> 4 & 0xF0) | rm)
                    } else {
                        self.get(rm)
                    };
                    let how = match (bit(w, 20), sh) {
                        (true, 1) => Some(Load::Half),
                        (true, 2) => Some(Load::SignedByte),
                        (true, _) => Some(Load::SignedHalf),
                        (false, _) => None,
                    };
                    self.transfer(w, offset, how, Size::Half);
                }
            },
            0 | 1 if w >> 23 & 3 == 2 && !bit(w, 20) => self.status(w),
            0 | 1 => self.data_processing(w),
            2 | 3 => {
                if bit(w, 25) && bit(w, 4) {
                    return self.exception(mode::UNDEFINED, vector::UNDEFINED);
                }
                let offset = if bit(w, 25) {
                    let x = self.get(rm);
                    self.shift(w >> 5 & 3, x, Amount::Imm(w >> 7 & 31), false).0
                } else {
                    self.b.konst(w & 0xFFF)
                };
                let (how, size) = if bit(w, 22) {
                    (Load::Byte, Size::Byte)
                } else {
                    (Load::Word, Size::Word)
                };
                self.transfer(w, offset, bit(w, 20).then_some(how), size);
            }
            4 => {
                let list = w & 0xFFFF;
                let base = self.get(rn);
                // An empty list moves the base as if it had them all.
                let size = if list == 0 { 64 } else { list.count_ones() * 4 };
                let (up, before) = (bit(w, 23), bit(w, 24));
                let end = if up {
                    self.b.add_k(base, size)
                } else {
                    let k = self.b.konst(size);
                    self.b.sub(base, k)
                };
                // Registers go from the lowest address up either way.
                let low = if up { base } else { end };
                let start = if up == before {
                    self.b.add_k(low, 4)
                } else {
                    low
                };
                let load = bit(w, 20);
                let writeback = (bit(w, 21) && rn != 15).then_some((rn, end));
                let special = bit(w, 22);
                if special && load && bit(list, 15) {
                    self.block_restore(list, start, writeback);
                } else {
                    self.block(load, list, start, writeback, special);
                }
            }
            7 if bit(w, 24) => self.exception(mode::SUPERVISOR, vector::SWI),
            // No coprocessors.
            _ => self.exception(mode::UNDEFINED, vector::UNDEFINED),
        }
    }

    fn bx(&mut self, rm: u32) {
        let to = self.get(rm);
        let t = self.b.and_k(to, 1);
        let kind = if rm == 14 {
            JumpKind::Return
        } else {
            JumpKind::Jump
        };
        self.jump_state(to, t, kind);
    }

    /// UMULL, UMLAL, SMULL and SMLAL.
    fn multiply_long(&mut self, w: u32) {
        let (hi, lo) = (w >> 16 & 15, w >> 12 & 15);
        let (signed, accumulate) = (bit(w, 22), bit(w, 21));
        let x = self.get(w & 15);
        let y = self.get(w >> 8 & 15);
        let mut l = self.b.bin(BinOp::Mul, x, y);
        let op = if signed { BinOp::MulHiS } else { BinOp::MulHiU };
        let mut h = self.b.bin(op, x, y);
        if accumulate {
            let (al, ah) = (self.get(lo), self.get(hi));
            l = self.b.add(l, al);
            let carry = self.b.bin(BinOp::LtU, l, al);
            h = self.b.add(h, ah);
            h = self.b.add(h, carry);
        }
        self.multiply_time(y, signed, 1 + accumulate as u32);
        if bit(w, 20) {
            let n = self.b.shr_k(h, 31);
            self.b.set(N, n);
            let any = self.b.or(l, h);
            let z = self.b.is_zero(any);
            self.b.set(Z, z);
        }
        self.set(lo, l, JumpKind::Jump);
        self.set(hi, h, JumpKind::Jump);
    }

    /// MRS and MSR.
    fn status(&mut self, w: u32) {
        let saved = bit(w, 22);
        if !bit(w, 21) {
            let v = if saved { self.spsr() } else { self.cpsr() };
            return self.set(w >> 12 & 15, v, JumpKind::Jump);
        }
        let v = if bit(w, 25) {
            self.b.konst((w & 0xFF).rotate_right((w >> 8 & 15) * 2))
        } else {
            self.get(w & 15)
        };
        let (control, flags) = (bit(w, 16), bit(w, 19));
        if saved {
            let mask = (0..4)
                .filter(|&k| bit(w, 16 + k))
                .fold(0, |m, k| m | 0xFF << (8 * k))
                & PSR_BITS;
            let has = self.has_spsr();
            self.b.begin_if(has);
            let old = self.b.get(SPSR);
            let old = self.b.and_k(old, !mask);
            let new = self.b.and_k(v, mask);
            let new = self.b.or(old, new);
            self.b.set(SPSR, new);
            self.b.end_if();
            return;
        }
        if flags {
            self.set_flags_from(v);
        }
        if control {
            // User mode can't change it.
            let m = self.b.get(MODE);
            let user = self.b.bin_k(BinOp::Eq, m, mode::USER);
            let may = self.b.not1(user);
            self.b.begin_if(may);
            self.set_control_from(v);
            self.b.end_if();
        }
    }

    fn data_processing(&mut self, w: u32) {
        let op = w >> 21 & 15;
        let flags = bit(w, 20);
        let (rn, rd) = (w >> 16 & 15, w >> 12 & 15);
        let carry = flags && alu::logical(op);
        let mut ahead = 0;
        let (y, c) = if bit(w, 25) {
            let turn = (w >> 8 & 15) * 2;
            let v = (w & 0xFF).rotate_right(turn);
            let c = (carry && turn != 0).then(|| self.b.konst(v >> 31));
            (self.b.konst(v), c)
        } else {
            let by = if bit(w, 4) {
                // Reading the amount takes a cycle, and the program counter
                // has moved on by the time the others are read.
                self.idle(1);
                ahead = 4;
                Amount::Reg(self.get(w >> 8 & 15))
            } else {
                Amount::Imm(w >> 7 & 31)
            };
            let x = self.get_ahead(w & 15, ahead);
            self.shift(w >> 5 & 3, x, by, carry)
        };
        let x = if matches!(op, alu::MOV | alu::MVN) {
            y
        } else {
            self.get_ahead(rn, ahead)
        };
        if rd == 15 && flags {
            // The saved status register's flags replace these, in a mode
            // with one.
            let v = self.alu(op, x, y, c, true);
            if alu::compares(op) {
                let s = self.spsr();
                self.set_flags_from(s);
                self.set_control_from(s);
            } else {
                self.restore(v);
            }
            return;
        }
        let v = self.alu(op, x, y, c, flags);
        if !alu::compares(op) {
            let kind = if op == alu::MOV && w & 0x0FFF == 14 {
                JumpKind::Return
            } else {
                JumpKind::Jump
            };
            self.set(rd, v, kind);
        }
    }

    /// Load (as `how` says) or store one register, at an offset from another.
    fn transfer(&mut self, w: u32, offset: Temp, how: Option<Load>, size: Size) {
        let (rn, rd) = (w >> 16 & 15, w >> 12 & 15);
        let base = self.get(rn);
        let moved = if bit(w, 23) {
            self.b.add(base, offset)
        } else {
            self.b.sub(base, offset)
        };
        let before = bit(w, 24);
        let at = if before { moved } else { base };
        // An offset added after always is written back.
        let writeback = ((!before || bit(w, 21)) && rn != 15).then_some((rn, moved));
        match how {
            Some(how) => {
                self.load_reg(rd, at, how, writeback);
                // `ldr pc, [sp], #4` pops where to return to.
                if rd == 15
                    && rn == 13
                    && !before
                    && let Some(j) = &mut self.jump
                {
                    j.kind = JumpKind::Return;
                }
            }
            None => {
                let v = self.get_ahead(rd, 4);
                self.b.store_sized(at, v, size);
                if let Some((base, to)) = writeback {
                    self.b.set(gpr(base), to);
                }
            }
        }
    }

    /// Load registers and the program counter, ending an exception.
    fn block_restore(&mut self, list: u32, start: Temp, writeback: Option<(u32, Temp)>) {
        if let Some((base, to)) = writeback {
            self.b.set(gpr(base), to);
        }
        let mut at = start;
        let mut v = start;
        for (i, r) in (0..16).filter(|&r| bit(list, r)).enumerate() {
            v = if i == 0 {
                self.b.load_sized(at, Size::Word)
            } else {
                self.b.call(LOAD_NEXT, &[at])
            };
            if r != 15 {
                self.b.set(gpr(r), v);
            }
            at = self.b.add_k(at, 4);
        }
        self.idle(1);
        // The last one loaded.
        self.restore(v);
    }

    // ---- Thumb ----

    /// The ops of the Thumb instruction `w`. Gives a branch's condition.
    fn thumb_ops(&mut self, w: u32) -> Option<Temp> {
        let (rd, rs, rn) = (w & 7, w >> 3 & 7, w >> 6 & 7);
        let r8 = w >> 8 & 7;
        let imm5 = w >> 6 & 31;
        let imm8 = w & 0xFF;
        match w >> 12 {
            0 | 1 if w >> 11 != 3 => {
                let x = self.get(rs);
                let (v, c) = self.shift(w >> 11, x, Amount::Imm(imm5), true);
                self.set_nz(v);
                if let Some(c) = c {
                    self.b.set(C, c);
                }
                self.b.set(gpr(rd), v);
            }
            1 => {
                let x = self.get(rs);
                let y = if bit(w, 10) {
                    self.b.konst(rn)
                } else {
                    self.get(rn)
                };
                let op = if bit(w, 9) { alu::SUB } else { alu::ADD };
                let v = self.alu(op, x, y, None, true);
                self.b.set(gpr(rd), v);
            }
            2 | 3 => {
                let op = [alu::MOV, alu::CMP, alu::ADD, alu::SUB][(w >> 11 & 3) as usize];
                let y = self.b.konst(imm8);
                let x = if op == alu::MOV { y } else { self.get(r8) };
                let v = self.alu(op, x, y, None, true);
                if op != alu::CMP {
                    self.b.set(gpr(r8), v);
                }
            }
            4 if w >> 10 == 0b010000 => self.thumb_alu(w >> 6 & 15, rd, rs),
            4 if w >> 10 == 0b010001 => {
                let rd = rd | (w >> 4 & 8);
                let rs = w >> 3 & 15;
                let op = w >> 8 & 3;
                if op == 3 {
                    self.bx(rs);
                    return None;
                }
                let y = self.get(rs);
                if op == 1 {
                    let x = self.get(rd);
                    self.alu(alu::CMP, x, y, None, true);
                    return None;
                }
                let v = if op == 0 {
                    let x = self.get(rd);
                    self.b.add(x, y)
                } else {
                    y
                };
                let kind = if op == 2 && rs == 14 {
                    JumpKind::Return
                } else {
                    JumpKind::Jump
                };
                self.set(rd, v, kind);
            }
            4 => {
                let at = self.b.konst((self.pc() & !3).wrapping_add(imm8 << 2));
                self.load_reg(r8, at, Load::Word, None);
            }
            5 => {
                let base = self.get(rs);
                let offset = self.get(rn);
                let at = self.b.add(base, offset);
                match w >> 9 & 7 {
                    0 => self.thumb_store(rd, at, Size::Word),
                    1 => self.thumb_store(rd, at, Size::Half),
                    2 => self.thumb_store(rd, at, Size::Byte),
                    3 => self.load_reg(rd, at, Load::SignedByte, None),
                    4 => self.load_reg(rd, at, Load::Word, None),
                    5 => self.load_reg(rd, at, Load::Half, None),
                    6 => self.load_reg(rd, at, Load::Byte, None),
                    _ => self.load_reg(rd, at, Load::SignedHalf, None),
                }
            }
            6..=8 => {
                let (scale, how, size) = match w >> 12 {
                    6 => (2, Load::Word, Size::Word),
                    7 => (0, Load::Byte, Size::Byte),
                    _ => (1, Load::Half, Size::Half),
                };
                let base = self.get(rs);
                let at = self.b.add_k(base, imm5 << scale);
                if bit(w, 11) {
                    self.load_reg(rd, at, how, None);
                } else {
                    self.thumb_store(rd, at, size);
                }
            }
            9 => {
                let base = self.b.get(SP);
                let at = self.b.add_k(base, imm8 << 2);
                if bit(w, 11) {
                    self.load_reg(r8, at, Load::Word, None);
                } else {
                    self.thumb_store(r8, at, Size::Word);
                }
            }
            10 => {
                let base = if bit(w, 11) {
                    self.b.get(SP)
                } else {
                    self.b.konst(self.pc() & !3)
                };
                let v = self.b.add_k(base, imm8 << 2);
                self.b.set(gpr(r8), v);
            }
            11 if w >> 8 & 15 == 0 => {
                let sp = self.b.get(SP);
                let k = (w & 0x7F) << 2;
                let v = if bit(w, 7) {
                    let k = self.b.konst(k);
                    self.b.sub(sp, k)
                } else {
                    self.b.add_k(sp, k)
                };
                self.b.set(SP, v);
            }
            11 if w >> 9 & 3 == 2 => {
                // PUSH and POP, with the link register or program counter.
                let load = bit(w, 11);
                let list = imm8 | (w >> 8 & 1) << if load { 15 } else { 14 };
                self.thumb_block(load, list, 13, !load);
            }
            12 => self.thumb_block(bit(w, 11), imm8, r8, false),
            13 if w >> 8 & 15 == 15 => self.exception(mode::SUPERVISOR, vector::SWI),
            // The condition that would be "always" is documented as undefined,
            // but it does branch.
            13 if w >> 8 & 15 == 14 => {
                let to = self.pc().wrapping_add(sext(imm8, 8) << 1);
                let target = self.b.konst(to | THUMB);
                self.jump(target, JumpKind::Jump);
            }
            13 => {
                let to = self.pc().wrapping_add(sext(imm8, 8) << 1);
                let cond = self.condition(w >> 8 & 15);
                let target = self.b.konst(to | THUMB);
                self.b.begin_if(cond);
                self.jump(target, JumpKind::Jump);
                self.b.end_if();
                return Some(cond);
            }
            14 if !bit(w, 11) => {
                let to = self.pc().wrapping_add(sext(w & 0x7FF, 11) << 1);
                let target = self.b.konst(to | THUMB);
                self.jump(target, JumpKind::Jump);
            }
            // BL's halves, on their own.
            15 if !bit(w, 11) => {
                let v = self.pc().wrapping_add(sext(w & 0x7FF, 11) << 12);
                self.b.set_const(LR, v);
            }
            15 => {
                let lr = self.b.get(LR);
                let to = self.b.add_k(lr, (w & 0x7FF) << 1);
                let ret = self.next();
                self.b.set_const(LR, ret);
                self.jump_here(to, JumpKind::Call { ret });
            }
            _ => self.exception(mode::UNDEFINED, vector::UNDEFINED),
        }
        None
    }

    fn thumb_store(&mut self, r: u32, at: Temp, size: Size) {
        let v = self.b.get(gpr(r));
        self.b.store_sized(at, v, size);
    }

    fn thumb_block(&mut self, load: bool, list: u32, base: u32, down: bool) {
        let from = self.b.get(gpr(base));
        let size = if list == 0 { 64 } else { list.count_ones() * 4 };
        let (start, end) = if down {
            let k = self.b.konst(size);
            let v = self.b.sub(from, k);
            (v, v)
        } else {
            (from, self.b.add_k(from, size))
        };
        self.block(load, list, start, Some((base, end)), false);
    }

    /// The two-register operations.
    fn thumb_alu(&mut self, op: u32, rd: u32, rs: u32) {
        let x = self.get(rd);
        let y = self.get(rs);
        let v = match op {
            2 | 3 | 4 | 7 => {
                let kind = if op == 7 { 3 } else { op - 2 };
                self.idle(1);
                let (v, c) = self.shift(kind, x, Amount::Reg(y), true);
                self.set_nz(v);
                if let Some(c) = c {
                    self.b.set(C, c);
                }
                v
            }
            9 => {
                let zero = self.b.konst(0);
                self.alu(alu::SUB, zero, y, None, true)
            }
            13 => {
                let v = self.b.bin(BinOp::Mul, x, y);
                self.multiply_time(x, true, 0);
                self.set_nz(v);
                v
            }
            _ => {
                let v = self.alu(op, x, y, None, true);
                if alu::compares(op) {
                    return;
                }
                v
            }
        };
        self.b.set(gpr(rd), v);
    }
}
