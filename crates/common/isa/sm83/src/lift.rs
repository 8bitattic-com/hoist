//! SM83 instruction decoding and lifting to IR.
//!
//! Opcode layout follows the usual octal decomposition (`xx yyy zzz`), see
//! "Decoding Gameboy Z80 opcodes" and Pan Docs.

use crate::{A, B, C, D, E, FC, FH, FN, FZ, H, IME, IME_PENDING, L, SP};
use hoist_ir::{BinOp, Builder, Exit, Inst, JumpKind, Reg, Temp};

const R8_NAMES: [&str; 8] = ["b", "c", "d", "e", "h", "l", "(hl)", "a"];
const R8_REGS: [Reg; 8] = [B, C, D, E, H, L, A /* unused for (hl) */, A];
const CC_NAMES: [&str; 4] = ["nz", "z", "nc", "c"];

/// Register pairs. `Sp` and `Af` only appear in their own encodings.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pair {
    Bc,
    De,
    Hl,
    Sp,
    Af,
}

impl Pair {
    fn rp(i: u8) -> Pair {
        [Pair::Bc, Pair::De, Pair::Hl, Pair::Sp][i as usize]
    }
    fn rp2(i: u8) -> Pair {
        [Pair::Bc, Pair::De, Pair::Hl, Pair::Af][i as usize]
    }
    fn name(self) -> &'static str {
        match self {
            Pair::Bc => "bc",
            Pair::De => "de",
            Pair::Hl => "hl",
            Pair::Sp => "sp",
            Pair::Af => "af",
        }
    }
    fn halves(self) -> (Reg, Reg) {
        match self {
            Pair::Bc => (B, C),
            Pair::De => (D, E),
            Pair::Hl => (H, L),
            Pair::Sp | Pair::Af => unreachable!("no 8-bit halves"),
        }
    }
}

/// Lifting context: builder plus the instruction's address and fetched bytes.
struct Cx<'a> {
    b: Builder,
    addr: u32,
    len: u32,
    fetch: &'a mut dyn FnMut(u32) -> u8,
}

impl Cx<'_> {
    fn imm8(&mut self) -> u8 {
        let v = (self.fetch)((self.addr + self.len) & 0xFFFF);
        self.len += 1;
        v
    }

    fn imm16(&mut self) -> u16 {
        let lo = self.imm8() as u16;
        let hi = self.imm8() as u16;
        lo | (hi << 8)
    }

    fn next_pc(&self) -> u32 {
        (self.addr + self.len) & 0xFFFF
    }

    // ---- register helpers ----

    fn get16(&mut self, p: Pair) -> Temp {
        match p {
            Pair::Sp => self.b.get(SP),
            Pair::Af => {
                let a = self.b.get(A);
                let f = self.pack_f();
                let hi = self.b.shl_k(a, 8);
                self.b.or(hi, f)
            }
            _ => {
                let (hr, lr) = p.halves();
                let hi = self.b.get(hr);
                let lo = self.b.get(lr);
                let hi = self.b.shl_k(hi, 8);
                self.b.or(hi, lo)
            }
        }
    }

    fn set16(&mut self, p: Pair, v: Temp) {
        match p {
            Pair::Sp => self.b.set(SP, v),
            Pair::Af => {
                let a = self.b.shr_k(v, 8);
                self.b.set(A, a);
                for (bit, reg) in [(7, FZ), (6, FN), (5, FH), (4, FC)] {
                    let f = self.b.shr_k(v, bit);
                    self.b.set(reg, f); // register mask keeps bit 0
                }
            }
            _ => {
                let (hr, lr) = p.halves();
                let hi = self.b.shr_k(v, 8);
                self.b.set(hr, hi);
                self.b.set(lr, v);
            }
        }
    }

    fn pack_f(&mut self) -> Temp {
        let mut acc = self.b.konst(0);
        for (bit, reg) in [(7, FZ), (6, FN), (5, FH), (4, FC)] {
            let f = self.b.get(reg);
            let f = self.b.shl_k(f, bit);
            acc = self.b.or(acc, f);
        }
        acc
    }

    fn hl(&mut self) -> Temp {
        self.get16(Pair::Hl)
    }

    /// Read operand `r8[i]`; index 6 is memory at HL.
    fn read_r8(&mut self, i: u8) -> Temp {
        if i == 6 {
            let hl = self.hl();
            self.b.load(hl)
        } else {
            self.b.get(R8_REGS[i as usize])
        }
    }

    fn write_r8(&mut self, i: u8, v: Temp) {
        if i == 6 {
            let hl = self.hl();
            self.b.store(hl, v);
        } else {
            self.b.set(R8_REGS[i as usize], v);
        }
    }

    fn flags(&mut self, z: Option<Temp>, n: Option<u32>, h: Option<Temp>, c: Option<Temp>) {
        if let Some(z) = z {
            self.b.set(FZ, z);
        }
        if let Some(n) = n {
            self.b.set_const(FN, n);
        }
        if let Some(h) = h {
            self.b.set(FH, h);
        }
        if let Some(c) = c {
            self.b.set(FC, c);
        }
    }

    fn zero8(&mut self, v: Temp) -> Temp {
        let m = self.b.and_k(v, 0xFF);
        self.b.is_zero(m)
    }

    fn cond(&mut self, cc: u8) -> Temp {
        let (reg, want) = match cc {
            0 => (FZ, 0),
            1 => (FZ, 1),
            2 => (FC, 0),
            _ => (FC, 1),
        };
        let f = self.b.get(reg);
        if want == 1 { f } else { self.b.not1(f) }
    }

    // ---- stack ----

    /// The high byte goes first, to SP - 1, as on hardware: the order
    /// matters when the stack reaches I/O registers.
    fn push16(&mut self, v: Temp) {
        let sp = self.b.get(SP);
        let hi_at = self.b.bin_k(BinOp::Sub, sp, 1);
        let hi_at = self.b.and_k(hi_at, 0xFFFF);
        let hi = self.b.shr_k(v, 8);
        self.b.store(hi_at, hi);
        let sp = self.b.bin_k(BinOp::Sub, sp, 2);
        let sp = self.b.and_k(sp, 0xFFFF);
        self.b.store(sp, v);
        self.b.set(SP, sp);
    }

    fn pop16(&mut self) -> Temp {
        let sp = self.b.get(SP);
        let v = self.load16(sp);
        let sp2 = self.b.add_k(sp, 2);
        self.b.set(SP, sp2);
        v
    }

    /// 16-bit accesses as two byte accesses, so the address wraps at 0xFFFF.
    fn load16(&mut self, addr: Temp) -> Temp {
        let lo = self.b.load(addr);
        let a1 = self.b.add_k(addr, 1);
        let a1 = self.b.and_k(a1, 0xFFFF);
        let hi = self.b.load(a1);
        let hi = self.b.shl_k(hi, 8);
        self.b.or(hi, lo)
    }

    fn store16(&mut self, addr: Temp, v: Temp) {
        self.b.store(addr, v);
        let a1 = self.b.add_k(addr, 1);
        let a1 = self.b.and_k(a1, 0xFFFF);
        let hi = self.b.shr_k(v, 8);
        self.b.store(a1, hi);
    }

    // ---- ALU ----

    /// `A <- A op x` for the eight ALU operations (CP leaves A alone).
    fn alu(&mut self, op: u8, x: Temp) {
        let a = self.b.get(A);
        match op {
            0 | 1 => {
                // ADD, ADC
                let cin = if op == 1 {
                    self.b.get(FC)
                } else {
                    self.b.konst(0)
                };
                let r = self.b.add(a, x);
                let r = self.b.add(r, cin);
                let al = self.b.and_k(a, 0xF);
                let xl = self.b.and_k(x, 0xF);
                let hs = self.b.add(al, xl);
                let hs = self.b.add(hs, cin);
                let h = self.b.bin_k(BinOp::GtU, hs, 0xF);
                let c = self.b.bin_k(BinOp::GtU, r, 0xFF);
                let z = self.zero8(r);
                self.b.set(A, r);
                self.flags(Some(z), Some(0), Some(h), Some(c));
            }
            2 | 3 | 7 => {
                // SUB, SBC, CP
                let cin = if op == 3 {
                    self.b.get(FC)
                } else {
                    self.b.konst(0)
                };
                let r = self.b.sub(a, x);
                let r = self.b.sub(r, cin);
                let al = self.b.and_k(a, 0xF);
                let xl = self.b.and_k(x, 0xF);
                let xl = self.b.add(xl, cin);
                let h = self.b.bin(BinOp::LtU, al, xl);
                let xc = self.b.add(x, cin);
                let c = self.b.bin(BinOp::LtU, a, xc);
                let z = self.zero8(r);
                if op != 7 {
                    self.b.set(A, r);
                }
                self.flags(Some(z), Some(1), Some(h), Some(c));
            }
            4..=6 => {
                // AND, XOR, OR
                let bop = [BinOp::And, BinOp::Xor, BinOp::Or][(op - 4) as usize];
                let r = self.b.bin(bop, a, x);
                let z = self.zero8(r);
                let h = self.b.konst((op == 4) as u32);
                let c = self.b.konst(0);
                self.b.set(A, r);
                self.flags(Some(z), Some(0), Some(h), Some(c));
            }
            _ => unreachable!(),
        }
    }

    /// CB-prefixed rotate/shift group. Returns the result; sets Z, N, H, C.
    fn rot(&mut self, op: u8, v: Temp, set_z: bool) -> Temp {
        let bit7 = self.b.shr_k(v, 7);
        let bit7 = self.b.and_k(bit7, 1);
        let bit0 = self.b.and_k(v, 1);
        let (r, c) = match op {
            0 => {
                // RLC
                let s = self.b.shl_k(v, 1);
                (self.b.or(s, bit7), bit7)
            }
            1 => {
                // RRC
                let s = self.b.shr_k(v, 1);
                let t = self.b.shl_k(bit0, 7);
                (self.b.or(s, t), bit0)
            }
            2 => {
                // RL
                let cf = self.b.get(FC);
                let s = self.b.shl_k(v, 1);
                (self.b.or(s, cf), bit7)
            }
            3 => {
                // RR
                let cf = self.b.get(FC);
                let s = self.b.shr_k(v, 1);
                let t = self.b.shl_k(cf, 7);
                (self.b.or(s, t), bit0)
            }
            4 => (self.b.shl_k(v, 1), bit7), // SLA
            5 => {
                // SRA
                let s = self.b.shr_k(v, 1);
                let top = self.b.and_k(v, 0x80);
                (self.b.or(s, top), bit0)
            }
            6 => {
                // SWAP
                let lo = self.b.and_k(v, 0xF);
                let lo = self.b.shl_k(lo, 4);
                let hi = self.b.shr_k(v, 4);
                let hi = self.b.and_k(hi, 0xF);
                (self.b.or(lo, hi), self.b.konst(0))
            }
            _ => (self.b.shr_k(v, 1), bit0), // SRL
        };
        let r = self.b.and_k(r, 0xFF);
        let z = if set_z {
            self.b.is_zero(r)
        } else {
            self.b.konst(0)
        };
        let h = self.b.konst(0);
        self.flags(Some(z), Some(0), Some(h), Some(c));
        r
    }

    fn finish(self, cycles: u32, asm: String, exit: Exit) -> Inst {
        self.b.finish(self.addr, self.len, cycles, asm, exit)
    }
}

fn hex8(v: u8) -> String {
    format!("${v:02x}")
}

fn hex16(v: u16) -> String {
    format!("${v:04x}")
}

pub(crate) fn lift(addr: u32, fetch: &mut dyn FnMut(u32) -> u8) -> Inst {
    let op = fetch(addr);
    let mut cx = Cx {
        b: Builder::new(),
        addr,
        len: 1,
        fetch,
    };
    if op == 0xCB {
        return lift_cb(cx);
    }
    let x = op >> 6;
    let y = (op >> 3) & 7;
    let z = op & 7;
    let p = y >> 1;
    let q = y & 1;

    match x {
        0 => match z {
            0 => match y {
                0 => cx.finish(4, "nop".into(), Exit::Next),
                1 => {
                    // LD (a16),SP
                    let a = cx.imm16();
                    let at = cx.b.konst(a as u32);
                    let sp = cx.b.get(SP);
                    cx.store16(at, sp);
                    cx.finish(20, format!("ld ({}),sp", hex16(a)), Exit::Next)
                }
                2 => {
                    let _ = cx.imm8(); // STOP is two bytes
                    cx.finish(4, "stop".into(), Exit::Stop)
                }
                _ => {
                    // JR e8 / JR cc,e8
                    let e = cx.imm8() as i8;
                    let target = (cx.next_pc() as i32 + e as i32) as u32 & 0xFFFF;
                    let t = cx.b.konst(target);
                    if y == 3 {
                        cx.finish(
                            12,
                            format!("jr {}", hex16(target as u16)),
                            Exit::Jump {
                                target: t,
                                kind: JumpKind::Jump,
                            },
                        )
                    } else {
                        let cc = y - 4;
                        let c = cx.cond(cc);
                        let exit = Exit::Branch {
                            cond: c,
                            target: t,
                            kind: JumpKind::Jump,
                            taken_cycles: 4,
                        };
                        cx.finish(
                            8,
                            format!("jr {},{}", CC_NAMES[cc as usize], hex16(target as u16)),
                            exit,
                        )
                    }
                }
            },
            1 => {
                let rp = Pair::rp(p);
                if q == 0 {
                    // LD rp,n16
                    let n = cx.imm16();
                    let t = cx.b.konst(n as u32);
                    cx.set16(rp, t);
                    cx.finish(12, format!("ld {},{}", rp.name(), hex16(n)), Exit::Next)
                } else {
                    // ADD HL,rp
                    let hl = cx.hl();
                    let v = cx.get16(rp);
                    let r = cx.b.add(hl, v);
                    let hl12 = cx.b.and_k(hl, 0xFFF);
                    let v12 = cx.b.and_k(v, 0xFFF);
                    let hs = cx.b.add(hl12, v12);
                    let h = cx.b.bin_k(BinOp::GtU, hs, 0xFFF);
                    let c = cx.b.bin_k(BinOp::GtU, r, 0xFFFF);
                    cx.set16(Pair::Hl, r);
                    cx.flags(None, Some(0), Some(h), Some(c));
                    cx.finish(8, format!("add hl,{}", rp.name()), Exit::Next)
                }
            }
            2 => {
                // LD (rp),A / LD A,(rp) with HL+ / HL-
                let (addr_t, name) = match p {
                    0 => (cx.get16(Pair::Bc), "(bc)"),
                    1 => (cx.get16(Pair::De), "(de)"),
                    _ => {
                        let hl = cx.hl();
                        let next = if p == 2 {
                            cx.b.add_k(hl, 1)
                        } else {
                            cx.b.bin_k(BinOp::Sub, hl, 1)
                        };
                        let next = cx.b.and_k(next, 0xFFFF);
                        cx.set16(Pair::Hl, next);
                        (hl, if p == 2 { "(hl+)" } else { "(hl-)" })
                    }
                };
                if q == 0 {
                    let a = cx.b.get(A);
                    cx.b.store(addr_t, a);
                    cx.finish(8, format!("ld {name},a"), Exit::Next)
                } else {
                    let v = cx.b.load(addr_t);
                    cx.b.set(A, v);
                    cx.finish(8, format!("ld a,{name}"), Exit::Next)
                }
            }
            3 => {
                // INC rp / DEC rp
                let rp = Pair::rp(p);
                let v = cx.get16(rp);
                let r = if q == 0 {
                    cx.b.add_k(v, 1)
                } else {
                    cx.b.bin_k(BinOp::Sub, v, 1)
                };
                let r = cx.b.and_k(r, 0xFFFF);
                cx.set16(rp, r);
                cx.finish(
                    8,
                    format!("{} {}", if q == 0 { "inc" } else { "dec" }, rp.name()),
                    Exit::Next,
                )
            }
            4 | 5 => {
                // INC r8 / DEC r8
                let v = cx.read_r8(y);
                let lo = cx.b.and_k(v, 0xF);
                let (r, h) = if z == 4 {
                    let r = cx.b.add_k(v, 1);
                    (r, cx.b.bin_k(BinOp::Eq, lo, 0xF))
                } else {
                    let r = cx.b.bin_k(BinOp::Sub, v, 1);
                    (r, cx.b.is_zero(lo))
                };
                let r = cx.b.and_k(r, 0xFF);
                let zf = cx.b.is_zero(r);
                cx.write_r8(y, r);
                cx.flags(Some(zf), Some((z == 5) as u32), Some(h), None);
                let cyc = if y == 6 { 12 } else { 4 };
                cx.finish(
                    cyc,
                    format!(
                        "{} {}",
                        if z == 4 { "inc" } else { "dec" },
                        R8_NAMES[y as usize]
                    ),
                    Exit::Next,
                )
            }
            6 => {
                // LD r8,n8
                let n = cx.imm8();
                let t = cx.b.konst(n as u32);
                cx.write_r8(y, t);
                let cyc = if y == 6 { 12 } else { 8 };
                cx.finish(
                    cyc,
                    format!("ld {},{}", R8_NAMES[y as usize], hex8(n)),
                    Exit::Next,
                )
            }
            _ => lift_acc_misc(cx, y),
        },
        1 => {
            if op == 0x76 {
                return cx.finish(4, "halt".into(), Exit::Halt);
            }
            // LD r8,r8
            let v = cx.read_r8(z);
            cx.write_r8(y, v);
            let cyc = if y == 6 || z == 6 { 8 } else { 4 };
            cx.finish(
                cyc,
                format!("ld {},{}", R8_NAMES[y as usize], R8_NAMES[z as usize]),
                Exit::Next,
            )
        }
        2 => {
            let v = cx.read_r8(z);
            cx.alu(y, v);
            let cyc = if z == 6 { 8 } else { 4 };
            cx.finish(
                cyc,
                format!("{} a,{}", ALU_NAMES[y as usize], R8_NAMES[z as usize]),
                Exit::Next,
            )
        }
        _ => lift_x3(cx, op, y, z, p, q),
    }
}

const ALU_NAMES: [&str; 8] = ["add", "adc", "sub", "sbc", "and", "xor", "or", "cp"];

/// RLCA, RRCA, RLA, RRA, DAA, CPL, SCF, CCF.
fn lift_acc_misc(mut cx: Cx<'_>, y: u8) -> Inst {
    let names = ["rlca", "rrca", "rla", "rra", "daa", "cpl", "scf", "ccf"];
    match y {
        0..=3 => {
            let a = cx.b.get(A);
            let r = cx.rot(y, a, false);
            cx.b.set(A, r);
        }
        4 => {
            // DAA
            let a = cx.b.get(A);
            let n = cx.b.get(FN);
            let h = cx.b.get(FH);
            let c = cx.b.get(FC);
            let not_n = cx.b.not1(n);
            let gt99 = cx.b.bin_k(BinOp::GtU, a, 0x99);
            let lo = cx.b.and_k(a, 0xF);
            let lo_gt9 = cx.b.bin_k(BinOp::GtU, lo, 9);
            // Adding: adjust on carry/half-carry or out-of-range digits.
            // Subtracting: adjust on carry/half-carry only.
            let hi_add = cx.b.and(not_n, gt99);
            let hi = cx.b.or(c, hi_add);
            let lo_add = cx.b.and(not_n, lo_gt9);
            let lo_adj = cx.b.or(h, lo_add);
            let k60 = cx.b.konst(0x60);
            let k06 = cx.b.konst(0x06);
            let k0 = cx.b.konst(0);
            let o_hi = cx.b.select(hi, k60, k0);
            let o_lo = cx.b.select(lo_adj, k06, k0);
            let off = cx.b.or(o_hi, o_lo);
            let plus = cx.b.add(a, off);
            let minus = cx.b.sub(a, off);
            let r = cx.b.select(n, minus, plus);
            let r = cx.b.and_k(r, 0xFF);
            let z = cx.b.is_zero(r);
            let h0 = cx.b.konst(0);
            cx.b.set(A, r);
            cx.flags(Some(z), None, Some(h0), Some(hi));
        }
        5 => {
            let a = cx.b.get(A);
            let r = cx.b.bin_k(BinOp::Xor, a, 0xFF);
            cx.b.set(A, r);
            let one = cx.b.konst(1);
            cx.flags(None, Some(1), Some(one), None);
        }
        6 => {
            let zero = cx.b.konst(0);
            let one = cx.b.konst(1);
            cx.flags(None, Some(0), Some(zero), Some(one));
        }
        _ => {
            let c = cx.b.get(FC);
            let nc = cx.b.not1(c);
            let zero = cx.b.konst(0);
            cx.flags(None, Some(0), Some(zero), Some(nc));
        }
    }
    cx.finish(4, names[y as usize].into(), Exit::Next)
}

fn lift_x3(mut cx: Cx<'_>, op: u8, y: u8, z: u8, p: u8, q: u8) -> Inst {
    match z {
        0 => match y {
            0..=3 => {
                // RET cc: pop and jump only when the condition holds.
                let c = cx.cond(y);
                let target = cx.b.temp();
                cx.b.begin_if(c);
                let v = cx.pop16();
                cx.b.assign(target, v);
                cx.b.end_if();
                let exit = Exit::Branch {
                    cond: c,
                    target,
                    kind: JumpKind::Return,
                    taken_cycles: 12,
                };
                cx.finish(8, format!("ret {}", CC_NAMES[y as usize]), exit)
            }
            4 => {
                // LDH (a8),A
                let n = cx.imm8();
                let at = cx.b.konst(0xFF00 | n as u32);
                let a = cx.b.get(A);
                cx.b.store(at, a);
                cx.finish(12, format!("ldh ({}),a", hex8(n)), Exit::Next)
            }
            5 => {
                // ADD SP,e8
                let e = cx.imm8();
                let r = sp_plus(&mut cx, e);
                cx.b.set(SP, r);
                cx.finish(16, format!("add sp,{}", e as i8), Exit::Next)
            }
            6 => {
                // LDH A,(a8)
                let n = cx.imm8();
                let at = cx.b.konst(0xFF00 | n as u32);
                let v = cx.b.load(at);
                cx.b.set(A, v);
                cx.finish(12, format!("ldh a,({})", hex8(n)), Exit::Next)
            }
            _ => {
                // LD HL,SP+e8
                let e = cx.imm8();
                let r = sp_plus(&mut cx, e);
                cx.set16(Pair::Hl, r);
                cx.finish(12, format!("ld hl,sp{:+}", e as i8), Exit::Next)
            }
        },
        1 => {
            if q == 0 {
                // POP rp2
                let rp = Pair::rp2(p);
                let v = cx.pop16();
                cx.set16(rp, v);
                cx.finish(12, format!("pop {}", rp.name()), Exit::Next)
            } else {
                match p {
                    0 => {
                        let t = cx.pop16();
                        cx.finish(
                            16,
                            "ret".into(),
                            Exit::Jump {
                                target: t,
                                kind: JumpKind::Return,
                            },
                        )
                    }
                    1 => {
                        let t = cx.pop16();
                        cx.b.set_const(IME, 1);
                        cx.b.set_const(IME_PENDING, 0);
                        cx.finish(
                            16,
                            "reti".into(),
                            Exit::Jump {
                                target: t,
                                kind: JumpKind::ReturnFromInterrupt,
                            },
                        )
                    }
                    2 => {
                        let t = cx.hl();
                        cx.finish(
                            4,
                            "jp hl".into(),
                            Exit::Jump {
                                target: t,
                                kind: JumpKind::Jump,
                            },
                        )
                    }
                    _ => {
                        let hl = cx.hl();
                        cx.b.set(SP, hl);
                        cx.finish(8, "ld sp,hl".into(), Exit::Next)
                    }
                }
            }
        }
        2 => match y {
            0..=3 => {
                // JP cc,a16
                let a = cx.imm16();
                let c = cx.cond(y);
                let t = cx.b.konst(a as u32);
                let exit = Exit::Branch {
                    cond: c,
                    target: t,
                    kind: JumpKind::Jump,
                    taken_cycles: 4,
                };
                cx.finish(
                    12,
                    format!("jp {},{}", CC_NAMES[y as usize], hex16(a)),
                    exit,
                )
            }
            4 | 6 => {
                // LD (C),A / LD A,(C)
                let c = cx.b.get(C);
                let at = cx.b.bin_k(BinOp::Or, c, 0xFF00);
                if y == 4 {
                    let a = cx.b.get(A);
                    cx.b.store(at, a);
                    cx.finish(8, "ld (c),a".into(), Exit::Next)
                } else {
                    let v = cx.b.load(at);
                    cx.b.set(A, v);
                    cx.finish(8, "ld a,(c)".into(), Exit::Next)
                }
            }
            _ => {
                // LD (a16),A / LD A,(a16)
                let a = cx.imm16();
                let at = cx.b.konst(a as u32);
                if y == 5 {
                    let v = cx.b.get(A);
                    cx.b.store(at, v);
                    cx.finish(16, format!("ld ({}),a", hex16(a)), Exit::Next)
                } else {
                    let v = cx.b.load(at);
                    cx.b.set(A, v);
                    cx.finish(16, format!("ld a,({})", hex16(a)), Exit::Next)
                }
            }
        },
        3 => match y {
            0 => {
                let a = cx.imm16();
                let exit = cx.b.jump_to(a as u32, JumpKind::Jump);
                cx.finish(16, format!("jp {}", hex16(a)), exit)
            }
            6 => {
                cx.b.set_const(IME, 0);
                cx.b.set_const(IME_PENDING, 0);
                cx.finish(4, "di".into(), Exit::Next)
            }
            7 => {
                cx.b.set_const(IME_PENDING, 1);
                cx.finish(4, "ei".into(), Exit::Next)
            }
            _ => illegal(cx, op),
        },
        4 => {
            if y >= 4 {
                return illegal(cx, op);
            }
            // CALL cc,a16
            let a = cx.imm16();
            let ret = cx.next_pc();
            let c = cx.cond(y);
            cx.b.begin_if(c);
            let r = cx.b.konst(ret);
            cx.push16(r);
            cx.b.end_if();
            let t = cx.b.konst(a as u32);
            let exit = Exit::Branch {
                cond: c,
                target: t,
                kind: JumpKind::Call { ret },
                taken_cycles: 12,
            };
            cx.finish(
                12,
                format!("call {},{}", CC_NAMES[y as usize], hex16(a)),
                exit,
            )
        }
        5 => {
            if q == 0 {
                let rp = Pair::rp2(p);
                let v = cx.get16(rp);
                cx.push16(v);
                cx.finish(16, format!("push {}", rp.name()), Exit::Next)
            } else if p == 0 {
                let a = cx.imm16();
                let ret = cx.next_pc();
                let r = cx.b.konst(ret);
                cx.push16(r);
                let exit = cx.b.jump_to(a as u32, JumpKind::Call { ret });
                cx.finish(24, format!("call {}", hex16(a)), exit)
            } else {
                illegal(cx, op)
            }
        }
        6 => {
            let n = cx.imm8();
            let v = cx.b.konst(n as u32);
            cx.alu(y, v);
            cx.finish(
                8,
                format!("{} a,{}", ALU_NAMES[y as usize], hex8(n)),
                Exit::Next,
            )
        }
        _ => {
            // RST
            let target = (y as u32) * 8;
            let ret = cx.next_pc();
            let r = cx.b.konst(ret);
            cx.push16(r);
            let exit = cx.b.jump_to(target, JumpKind::Call { ret });
            cx.finish(16, format!("rst ${target:02x}"), exit)
        }
    }
}

/// SP + signed 8-bit immediate, with the flag rules shared by `ADD SP,e8` and `LD HL,SP+e8`.
fn sp_plus(cx: &mut Cx<'_>, e: u8) -> Temp {
    let sp = cx.b.get(SP);
    let ext = (e as i8 as i32 as u32) & 0xFFFF;
    let r = cx.b.add_k(sp, ext);
    let r = cx.b.and_k(r, 0xFFFF);
    let spl = cx.b.and_k(sp, 0xF);
    let hs = cx.b.add_k(spl, (e & 0xF) as u32);
    let h = cx.b.bin_k(BinOp::GtU, hs, 0xF);
    let spb = cx.b.and_k(sp, 0xFF);
    let cs = cx.b.add_k(spb, e as u32);
    let c = cx.b.bin_k(BinOp::GtU, cs, 0xFF);
    let z = cx.b.konst(0);
    cx.flags(Some(z), Some(0), Some(h), Some(c));
    r
}

fn illegal(cx: Cx<'_>, op: u8) -> Inst {
    cx.finish(4, format!("illegal {}", hex8(op)), Exit::Illegal)
}

fn lift_cb(mut cx: Cx<'_>) -> Inst {
    let op = cx.imm8();
    let x = op >> 6;
    let y = (op >> 3) & 7;
    let z = op & 7;
    let v = cx.read_r8(z);
    let rn = R8_NAMES[z as usize];
    let mem = z == 6;
    match x {
        0 => {
            let r = cx.rot(y, v, true);
            cx.write_r8(z, r);
            let names = ["rlc", "rrc", "rl", "rr", "sla", "sra", "swap", "srl"];
            cx.finish(
                if mem { 16 } else { 8 },
                format!("{} {rn}", names[y as usize]),
                Exit::Next,
            )
        }
        1 => {
            let s = cx.b.shr_k(v, y as u32);
            let s = cx.b.and_k(s, 1);
            let zf = cx.b.is_zero(s);
            let one = cx.b.konst(1);
            cx.flags(Some(zf), Some(0), Some(one), None);
            cx.finish(
                if mem { 12 } else { 8 },
                format!("bit {y},{rn}"),
                Exit::Next,
            )
        }
        2 => {
            let r = cx.b.and_k(v, !(1u32 << y) & 0xFF);
            cx.write_r8(z, r);
            cx.finish(
                if mem { 16 } else { 8 },
                format!("res {y},{rn}"),
                Exit::Next,
            )
        }
        _ => {
            let r = cx.b.bin_k(BinOp::Or, v, 1 << y);
            cx.write_r8(z, r);
            cx.finish(
                if mem { 16 } else { 8 },
                format!("set {y},{rn}"),
                Exit::Next,
            )
        }
    }
}
