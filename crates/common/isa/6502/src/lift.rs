//! 6502 instruction decoding and lifting to IR.
//!
//! The 151 official opcodes are lifted, and the 86 others that do the same
//! on every chip, as <https://www.nesdev.org/wiki/Programming_with_unofficial_opcodes>
//! has them. The rest, which stop the CPU or depend on its temperature, lift
//! to [`Exit::Illegal`]. Cycle counts follow the standard 6502 tables.

use crate::{A, EXTRA, FC, FD, FI, FN, FV, FZ, S, X, Y};
use hoist_ir::{BinOp, Builder, Exit, Inst, JumpKind, Reg, Temp};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    Imp,
    Acc,
    Imm,
    Zp,
    Zpx,
    Zpy,
    Abs,
    Abx,
    Aby,
    Izx,
    Izy,
    Ind,
    Rel,
}

impl Mode {
    /// The index register of the modes with `,x` or `,y`, and its name.
    fn index(self) -> (Reg, &'static str) {
        match self {
            Mode::Zpx | Mode::Abx => (X, "x"),
            _ => (Y, "y"),
        }
    }
}

#[rustfmt::skip]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mn {
    Adc, And, Asl, Bcc, Bcs, Beq, Bit, Bmi, Bne, Bpl, Brk, Bvc, Bvs, Clc,
    Cld, Cli, Clv, Cmp, Cpx, Cpy, Dec, Dex, Dey, Eor, Inc, Inx, Iny, Jmp,
    Jsr, Lda, Ldx, Ldy, Lsr, Nop, Ora, Pha, Php, Pla, Plp, Rol, Ror, Rti,
    Rts, Sbc, Sec, Sed, Sei, Sta, Stx, Sty, Tax, Tay, Tsx, Txa, Txs, Tya,
    // Not official.
    Alr, Anc, Arr, Axs, Dcp, Isc, Las, Lax, Rla, Rra, Sax, Slo, Sre,
}

impl Mn {
    fn name(self) -> String {
        format!("{self:?}").to_lowercase()
    }
    /// The register that loads, stores and compares are of.
    fn register(self) -> Reg {
        match self {
            Mn::Ldx | Mn::Stx | Mn::Cpx => X,
            Mn::Ldy | Mn::Sty | Mn::Cpy => Y,
            _ => A,
        }
    }
    fn is_store(self) -> bool {
        matches!(self, Mn::Sta | Mn::Stx | Mn::Sty | Mn::Sax)
    }
    fn is_rmw(self) -> bool {
        matches!(
            self,
            Mn::Asl | Mn::Lsr | Mn::Rol | Mn::Ror | Mn::Inc | Mn::Dec
        ) || self.halves().is_some()
    }
    /// The two official instructions that an unofficial one is: one that
    /// changes memory, then one that has A and what it wrote.
    fn halves(self) -> Option<(Mn, Mn)> {
        Some(match self {
            Mn::Slo => (Mn::Asl, Mn::Ora),
            Mn::Rla => (Mn::Rol, Mn::And),
            Mn::Sre => (Mn::Lsr, Mn::Eor),
            Mn::Rra => (Mn::Ror, Mn::Adc),
            Mn::Dcp => (Mn::Dec, Mn::Cmp),
            Mn::Isc => (Mn::Inc, Mn::Sbc),
            _ => return None,
        })
    }
}

/// Decode an unofficial opcode, if it does the same on every chip.
fn decode_unofficial(op: u8) -> Option<(Mn, Mode)> {
    use Mn::*;
    use Mode::*;
    let column = ((op >> 2) & 7) as usize;
    Some(match op {
        // Those that read nothing, an operand, or memory, for nothing.
        0x1A | 0x3A | 0x5A | 0x7A | 0xDA | 0xFA => (Nop, Imp),
        0x80 | 0x82 | 0x89 | 0xC2 | 0xE2 => (Nop, Imm),
        0x04 | 0x44 | 0x64 => (Nop, Zp),
        0x14 | 0x34 | 0x54 | 0x74 | 0xD4 | 0xF4 => (Nop, Zpx),
        0x0C => (Nop, Abs),
        0x1C | 0x3C | 0x5C | 0x7C | 0xDC | 0xFC => (Nop, Abx),
        0x0B | 0x2B => (Anc, Imm),
        0x4B => (Alr, Imm),
        0x6B => (Arr, Imm),
        0xCB => (Axs, Imm),
        0xEB => (Sbc, Imm),
        0x83 | 0x87 | 0x8F => (Sax, [Izx, Zp, Imm, Abs][column]),
        0x97 => (Sax, Zpy),
        0xA3 | 0xA7 | 0xAF | 0xB3 => (Lax, [Izx, Zp, Imm, Abs, Izy][column]),
        0xB7 => (Lax, Zpy),
        0xBF => (Lax, Aby),
        0xBB => (Las, Aby),
        // What is left of these rows has the modes of the "group one" ones.
        _ if op & 3 == 3 && !(0x80..0xC0).contains(&op) => {
            let mn = [Slo, Rla, Sre, Rra, Sax, Lax, Dcp, Isc][(op >> 5) as usize];
            (mn, [Izx, Zp, Imm, Abs, Izy, Zpx, Aby, Abx][column])
        }
        _ => return None,
    })
}

/// Whether `op` is one of the opcodes the CPU's makers describe. Hardly any
/// game has another, so one is a sign that what is there isn't code.
pub fn is_official(op: u8) -> bool {
    decode_official(op).is_some()
}

/// Decode an opcode into its mnemonic and addressing mode.
fn decode(op: u8) -> Option<(Mn, Mode)> {
    decode_official(op).or_else(|| decode_unofficial(op))
}

fn decode_official(op: u8) -> Option<(Mn, Mode)> {
    use Mn::*;
    use Mode::*;
    // The eight "group one" ALU instructions share one layout: aaabbb01.
    if op & 3 == 1 {
        let mn = [Ora, And, Eor, Adc, Sta, Lda, Cmp, Sbc][(op >> 5) as usize];
        let mode = [Izx, Zp, Imm, Abs, Izy, Zpx, Aby, Abx][((op >> 2) & 7) as usize];
        if mn == Sta && mode == Imm {
            return None;
        }
        return Some((mn, mode));
    }
    Some(match op {
        0x0A => (Asl, Acc),
        0x06 => (Asl, Zp),
        0x16 => (Asl, Zpx),
        0x0E => (Asl, Abs),
        0x1E => (Asl, Abx),
        0x2A => (Rol, Acc),
        0x26 => (Rol, Zp),
        0x36 => (Rol, Zpx),
        0x2E => (Rol, Abs),
        0x3E => (Rol, Abx),
        0x4A => (Lsr, Acc),
        0x46 => (Lsr, Zp),
        0x56 => (Lsr, Zpx),
        0x4E => (Lsr, Abs),
        0x5E => (Lsr, Abx),
        0x6A => (Ror, Acc),
        0x66 => (Ror, Zp),
        0x76 => (Ror, Zpx),
        0x6E => (Ror, Abs),
        0x7E => (Ror, Abx),
        0x86 => (Stx, Zp),
        0x96 => (Stx, Zpy),
        0x8E => (Stx, Abs),
        0x84 => (Sty, Zp),
        0x94 => (Sty, Zpx),
        0x8C => (Sty, Abs),
        0xA2 => (Ldx, Imm),
        0xA6 => (Ldx, Zp),
        0xB6 => (Ldx, Zpy),
        0xAE => (Ldx, Abs),
        0xBE => (Ldx, Aby),
        0xA0 => (Ldy, Imm),
        0xA4 => (Ldy, Zp),
        0xB4 => (Ldy, Zpx),
        0xAC => (Ldy, Abs),
        0xBC => (Ldy, Abx),
        0xC6 => (Dec, Zp),
        0xD6 => (Dec, Zpx),
        0xCE => (Dec, Abs),
        0xDE => (Dec, Abx),
        0xE6 => (Inc, Zp),
        0xF6 => (Inc, Zpx),
        0xEE => (Inc, Abs),
        0xFE => (Inc, Abx),
        0xE0 => (Cpx, Imm),
        0xE4 => (Cpx, Zp),
        0xEC => (Cpx, Abs),
        0xC0 => (Cpy, Imm),
        0xC4 => (Cpy, Zp),
        0xCC => (Cpy, Abs),
        0x24 => (Bit, Zp),
        0x2C => (Bit, Abs),
        0x4C => (Jmp, Abs),
        0x6C => (Jmp, Ind),
        0x20 => (Jsr, Abs),
        0x10 => (Bpl, Rel),
        0x30 => (Bmi, Rel),
        0x50 => (Bvc, Rel),
        0x70 => (Bvs, Rel),
        0x90 => (Bcc, Rel),
        0xB0 => (Bcs, Rel),
        0xD0 => (Bne, Rel),
        0xF0 => (Beq, Rel),
        0x00 => (Brk, Imp),
        0x40 => (Rti, Imp),
        0x60 => (Rts, Imp),
        0x08 => (Php, Imp),
        0x28 => (Plp, Imp),
        0x48 => (Pha, Imp),
        0x68 => (Pla, Imp),
        0x18 => (Clc, Imp),
        0x38 => (Sec, Imp),
        0x58 => (Cli, Imp),
        0x78 => (Sei, Imp),
        0xB8 => (Clv, Imp),
        0xD8 => (Cld, Imp),
        0xF8 => (Sed, Imp),
        0xAA => (Tax, Imp),
        0xA8 => (Tay, Imp),
        0xBA => (Tsx, Imp),
        0x8A => (Txa, Imp),
        0x9A => (Txs, Imp),
        0x98 => (Tya, Imp),
        0xCA => (Dex, Imp),
        0x88 => (Dey, Imp),
        0xE8 => (Inx, Imp),
        0xC8 => (Iny, Imp),
        0xEA => (Nop, Imp),
        _ => return None,
    })
}

/// Base cycles, before page-crossing and branch costs.
fn cycles(mn: Mn, mode: Mode) -> u32 {
    use Mode::*;
    match mode {
        Imp | Acc => match mn {
            Mn::Brk => 7,
            Mn::Pha | Mn::Php => 3,
            Mn::Pla | Mn::Plp => 4,
            Mn::Rti | Mn::Rts => 6,
            _ => 2,
        },
        Imm | Rel => 2,
        Zp if mn.is_rmw() => 5,
        Zp => 3,
        Zpx | Zpy if mn.is_rmw() => 6,
        Zpx | Zpy => 4,
        Abs => match mn {
            Mn::Jmp => 3,
            Mn::Jsr => 6,
            _ if mn.is_rmw() => 6,
            _ => 4,
        },
        Abx | Aby if mn.is_rmw() => 7,
        Abx | Aby if mn.is_store() => 5,
        Abx | Aby => 4,
        Izx | Izy if mn.is_rmw() => 8,
        Izx => 6,
        Izy if mn.is_store() => 6,
        Izy => 5,
        Ind => 5,
    }
}

struct Cx<'a> {
    b: Builder,
    addr: u32,
    len: u32,
    fetch: &'a mut dyn FnMut(u32) -> u8,
    /// Read data operands (immediates and addresses) from memory when the
    /// instruction runs, for code in RAM that patches its own operands.
    live: bool,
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

    /// A data operand byte: a constant, or read from the instruction when live.
    fn data8(&mut self) -> (Temp, u8) {
        let at = (self.addr + self.len) & 0xFFFF;
        let v = self.imm8();
        let t = if self.live {
            self.load8_at(at)
        } else {
            self.b.konst(v as u32)
        };
        (t, v)
    }

    /// A data operand word and its low byte.
    fn data16(&mut self) -> (Temp, Temp, u16) {
        let (lo, l) = self.data8();
        let (hi, h) = self.data8();
        let w = if self.live {
            self.word(lo, hi)
        } else {
            self.b.konst(l as u32 | (h as u32) << 8)
        };
        (w, lo, l as u16 | (h as u16) << 8)
    }

    fn next_pc(&self) -> u32 {
        (self.addr + self.len) & 0xFFFF
    }

    fn load8_at(&mut self, addr: u32) -> Temp {
        let a = self.b.konst(addr);
        self.b.load(a)
    }

    /// Set N and Z from the low 8 bits of `v`.
    fn nz(&mut self, v: Temp) {
        let lo = self.b.and_k(v, 0xFF);
        let z = self.b.is_zero(lo);
        self.b.set(FZ, z);
        let n = self.b.shr_k(lo, 7);
        self.b.set(FN, n);
    }

    fn push(&mut self, v: Temp) {
        let s = self.b.get(S);
        let a = self.b.bin_k(BinOp::Or, s, 0x100);
        self.b.store(a, v);
        let one = self.b.konst(1);
        let s = self.b.sub(s, one);
        self.b.set(S, s); // the 8-bit register wraps
    }

    fn pull(&mut self) -> Temp {
        let s = self.b.get(S);
        let s = self.b.add_k(s, 1);
        let s = self.b.and_k(s, 0xFF);
        self.b.set(S, s);
        let a = self.b.bin_k(BinOp::Or, s, 0x100);
        self.b.load(a)
    }

    fn pack_p(&mut self, b_flag: bool) -> Temp {
        let mut acc = self.b.konst(if b_flag { 0x30 } else { 0x20 });
        for (bit, reg) in [(0, FC), (1, FZ), (2, FI), (3, FD), (6, FV), (7, FN)] {
            let f = self.b.get(reg);
            let f = self.b.shl_k(f, bit);
            acc = self.b.or(acc, f);
        }
        acc
    }

    fn unpack_p(&mut self, p: Temp) {
        for (bit, reg) in [(0, FC), (1, FZ), (2, FI), (3, FD), (6, FV), (7, FN)] {
            let f = self.b.shr_k(p, bit);
            self.b.set(reg, f); // the 1-bit register keeps bit 0
        }
    }

    /// `hi << 8 | lo`
    fn word(&mut self, lo: Temp, hi: Temp) -> Temp {
        let hi = self.b.shl_k(hi, 8);
        self.b.or(hi, lo)
    }

    /// `base + index` within 16 bits; when `penalty`, also put the page-crossing
    /// cycle in EXTRA.
    fn indexed(&mut self, base: Temp, base_lo: Temp, index: Reg, penalty: bool) -> Temp {
        let i = self.b.get(index);
        if penalty {
            let lo = self.b.add(base_lo, i);
            let cross = self.b.shr_k(lo, 8);
            self.b.set(EXTRA, cross);
        }
        let a = self.b.add(base, i);
        self.b.and_k(a, 0xFFFF)
    }

    /// Effective address of a memory operand, and its assembly text.
    fn address(&mut self, mode: Mode, penalty: bool) -> (Temp, String) {
        match mode {
            Mode::Zp => {
                let (t, z) = self.data8();
                (t, format!("${z:02x}"))
            }
            Mode::Zpx | Mode::Zpy => {
                let (zt, z) = self.data8();
                let (r, n) = mode.index();
                let i = self.b.get(r);
                let a = self.b.add(i, zt);
                (self.b.and_k(a, 0xFF), format!("${z:02x},{n}"))
            }
            Mode::Abs => {
                let (t, _, a) = self.data16();
                (t, format!("${a:04x}"))
            }
            Mode::Abx | Mode::Aby => {
                let (base, lo, a) = self.data16();
                let (r, n) = mode.index();
                let base_lo = if self.live {
                    lo
                } else {
                    self.b.konst(a as u32 & 0xFF)
                };
                (
                    self.indexed(base, base_lo, r, penalty),
                    format!("${a:04x},{n}"),
                )
            }
            Mode::Izx => {
                let (zt, z) = self.data8();
                let x = self.b.get(X);
                let p = self.b.add(x, zt);
                let p = self.b.and_k(p, 0xFF);
                let lo = self.b.load(p);
                let p1 = self.b.add_k(p, 1);
                let p1 = self.b.and_k(p1, 0xFF);
                let hi = self.b.load(p1);
                (self.word(lo, hi), format!("(${z:02x},x)"))
            }
            Mode::Izy => {
                let (zt, z) = self.data8();
                let lo = self.b.load(zt);
                let z1 = self.b.add_k(zt, 1);
                let z1 = self.b.and_k(z1, 0xFF);
                let hi = self.b.load(z1);
                let base = self.word(lo, hi);
                (self.indexed(base, lo, Y, penalty), format!("(${z:02x}),y"))
            }
            Mode::Imp | Mode::Acc | Mode::Imm | Mode::Ind | Mode::Rel => {
                unreachable!("{mode:?} has no memory operand")
            }
        }
    }

    /// Read the operand of a read instruction.
    fn operand(&mut self, mode: Mode) -> (Temp, String) {
        match mode {
            Mode::Imm => {
                let (t, v) = self.data8();
                (t, format!("#${v:02x}"))
            }
            _ => {
                let (a, text) = self.address(mode, true);
                (self.b.load(a), text)
            }
        }
    }

    fn adc(&mut self, m: Temp) {
        let a = self.b.get(A);
        let c = self.b.get(FC);
        let sum = self.b.add(a, m);
        let sum = self.b.add(sum, c);
        let carry = self.b.shr_k(sum, 8);
        self.b.set(FC, carry);
        let x1 = self.b.xor(a, sum);
        let x2 = self.b.xor(m, sum);
        let v = self.b.and(x1, x2);
        let v = self.b.shr_k(v, 7);
        self.b.set(FV, v);
        self.b.set(A, sum);
        self.nz(sum);
    }

    /// The ALU instructions, but for `bit`, of `m`.
    fn alu(&mut self, mn: Mn, m: Temp) {
        match mn {
            Mn::Ora | Mn::And | Mn::Eor => {
                let a = self.b.get(A);
                let op = match mn {
                    Mn::Ora => BinOp::Or,
                    Mn::And => BinOp::And,
                    _ => BinOp::Xor,
                };
                let r = self.b.bin(op, a, m);
                self.b.set(A, r);
                self.nz(r);
            }
            Mn::Adc => self.adc(m),
            Mn::Sbc => {
                let inv = self.b.bin_k(BinOp::Xor, m, 0xFF);
                self.adc(inv);
            }
            Mn::Cmp | Mn::Cpx | Mn::Cpy => self.compare(mn.register(), m),
            _ => unreachable!(),
        }
    }

    fn compare(&mut self, reg: Reg, m: Temp) {
        let r = self.b.get(reg);
        let lt = self.b.bin(BinOp::LtU, r, m);
        let c = self.b.not1(lt);
        self.b.set(FC, c);
        let d = self.b.sub(r, m);
        self.nz(d);
    }

    /// The shift/rotate/inc/dec family on a value; returns the 8-bit result.
    fn modify(&mut self, mn: Mn, v: Temp) -> Temp {
        let r = match mn {
            Mn::Asl | Mn::Rol => {
                let c_out = self.b.shr_k(v, 7);
                let mut r = self.b.shl_k(v, 1);
                if mn == Mn::Rol {
                    let c = self.b.get(FC);
                    r = self.b.or(r, c);
                }
                self.b.set(FC, c_out);
                r
            }
            Mn::Lsr | Mn::Ror => {
                let c_out = self.b.and_k(v, 1);
                let mut r = self.b.shr_k(v, 1);
                if mn == Mn::Ror {
                    let c = self.b.get(FC);
                    let c = self.b.shl_k(c, 7);
                    r = self.b.or(r, c);
                }
                self.b.set(FC, c_out);
                r
            }
            Mn::Inc => self.b.add_k(v, 1),
            Mn::Dec => {
                let one = self.b.konst(1);
                self.b.sub(v, one)
            }
            _ => unreachable!(),
        };
        let r = self.b.and_k(r, 0xFF);
        self.nz(r);
        r
    }

    fn finish(self, cycles: u32, asm: String, exit: Exit) -> Inst {
        self.b.finish(self.addr, self.len, cycles, asm, exit)
    }
}

/// How many leading bytes of the instruction with opcode `op`
/// [`crate::lift_live`] still compiles in: the opcode, plus the operand of
/// branches, `brk` and `jmp (ind)`. The rest are read when the instruction
/// runs.
pub fn fixed_len(op: u8) -> u32 {
    match decode(op) {
        Some((_, Mode::Ind)) => 3,
        Some((_, Mode::Rel)) | Some((Mn::Brk, _)) => 2,
        _ => 1,
    }
}

pub(crate) fn lift(addr: u32, fetch: &mut dyn FnMut(u32) -> u8, live: bool) -> Inst {
    let op = fetch(addr);
    let mut cx = Cx {
        b: Builder::new(),
        addr,
        len: 1,
        fetch,
        live,
    };
    let Some((mn, mode)) = decode(op) else {
        return cx.finish(0, format!("illegal ${op:02x}"), Exit::Illegal);
    };
    let base = cycles(mn, mode);
    let name = mn.name();
    let mut exit = Exit::Next;

    let asm = match mn {
        // ---- loads and ALU ----
        Mn::Lda
        | Mn::Ldx
        | Mn::Ldy
        | Mn::Ora
        | Mn::And
        | Mn::Eor
        | Mn::Adc
        | Mn::Sbc
        | Mn::Cmp
        | Mn::Cpx
        | Mn::Cpy
        | Mn::Bit => {
            let (m, text) = cx.operand(mode);
            match mn {
                Mn::Lda | Mn::Ldx | Mn::Ldy => {
                    cx.b.set(mn.register(), m);
                    cx.nz(m);
                }
                Mn::Bit => {
                    let a = cx.b.get(A);
                    let r = cx.b.and(a, m);
                    let z = cx.b.is_zero(r);
                    cx.b.set(FZ, z);
                    let n = cx.b.shr_k(m, 7);
                    cx.b.set(FN, n);
                    let v = cx.b.shr_k(m, 6);
                    cx.b.set(FV, v);
                }
                _ => cx.alu(mn, m),
            }
            format!("{name} {text}")
        }

        // ---- stores ----
        Mn::Sta | Mn::Stx | Mn::Sty => {
            let (a, text) = cx.address(mode, false);
            let v = cx.b.get(mn.register());
            cx.b.store(a, v);
            format!("{name} {text}")
        }
        Mn::Sax => {
            let (at, text) = cx.address(mode, false);
            let (a, x) = (cx.b.get(A), cx.b.get(X));
            let v = cx.b.and(a, x);
            cx.b.store(at, v);
            format!("{name} {text}")
        }

        // ---- unofficial mixtures of loads and ALU ----
        Mn::Lax | Mn::Las | Mn::Anc | Mn::Alr | Mn::Arr | Mn::Axs => {
            let (m, text) = cx.operand(mode);
            // All but the load AND it with a register, or two.
            let v = match mn {
                Mn::Lax => m,
                Mn::Las => {
                    let s = cx.b.get(S);
                    cx.b.and(s, m)
                }
                Mn::Axs => {
                    let (a, x) = (cx.b.get(A), cx.b.get(X));
                    cx.b.and(a, x)
                }
                _ => {
                    let a = cx.b.get(A);
                    cx.b.and(a, m)
                }
            };
            match mn {
                Mn::Lax | Mn::Las => {
                    for r in [A, X] {
                        cx.b.set(r, v);
                    }
                    if mn == Mn::Las {
                        cx.b.set(S, v);
                    }
                    cx.nz(v);
                }
                Mn::Anc => {
                    cx.b.set(A, v);
                    cx.nz(v);
                    let c = cx.b.shr_k(v, 7);
                    cx.b.set(FC, c);
                }
                Mn::Alr => {
                    let r = cx.modify(Mn::Lsr, v);
                    cx.b.set(A, r);
                }
                Mn::Arr => {
                    let r = cx.modify(Mn::Ror, v);
                    cx.b.set(A, r);
                    // C is bit 6, and V whether bit 5 differs from it.
                    let c = cx.b.shr_k(r, 6);
                    cx.b.set(FC, c);
                    let five = cx.b.shr_k(r, 5);
                    let o = cx.b.xor(c, five);
                    cx.b.set(FV, o);
                }
                _ => {
                    cx.b.set(X, v);
                    cx.compare(X, m);
                    let r = cx.b.sub(v, m);
                    let r = cx.b.and_k(r, 0xFF);
                    cx.b.set(X, r);
                }
            }
            format!("{name} {text}")
        }

        // ---- read-modify-write ----
        Mn::Slo | Mn::Rla | Mn::Sre | Mn::Rra | Mn::Dcp | Mn::Isc => {
            let (first, second) = mn.halves().expect("it is two");
            let (a, text) = cx.address(mode, false);
            let v = cx.b.load(a);
            cx.b.store(a, v);
            let r = cx.modify(first, v);
            cx.b.store(a, r);
            cx.alu(second, r);
            format!("{name} {text}")
        }
        Mn::Asl | Mn::Lsr | Mn::Rol | Mn::Ror | Mn::Inc | Mn::Dec => {
            if mode == Mode::Acc {
                let v = cx.b.get(A);
                let r = cx.modify(mn, v);
                cx.b.set(A, r);
                format!("{name} a")
            } else {
                let (a, text) = cx.address(mode, false);
                let v = cx.b.load(a);
                // The 6502 writes the unmodified value back first; that only
                // matters to I/O registers, which the console sees as two writes.
                cx.b.store(a, v);
                let r = cx.modify(mn, v);
                cx.b.store(a, r);
                format!("{name} {text}")
            }
        }

        // ---- register ops ----
        Mn::Inx | Mn::Iny | Mn::Dex | Mn::Dey => {
            let (r, d) = match mn {
                Mn::Inx => (X, 1),
                Mn::Iny => (Y, 1),
                Mn::Dex => (X, 0xFF),
                _ => (Y, 0xFF),
            };
            let v = cx.b.get(r);
            let v = cx.b.add_k(v, d);
            let v = cx.b.and_k(v, 0xFF);
            cx.b.set(r, v);
            cx.nz(v);
            name
        }
        Mn::Tax | Mn::Tay | Mn::Txa | Mn::Tya | Mn::Tsx | Mn::Txs => {
            let (from, to) = match mn {
                Mn::Tax => (A, X),
                Mn::Tay => (A, Y),
                Mn::Txa => (X, A),
                Mn::Tya => (Y, A),
                Mn::Tsx => (S, X),
                _ => (X, S),
            };
            let v = cx.b.get(from);
            cx.b.set(to, v);
            if mn != Mn::Txs {
                cx.nz(v);
            }
            name
        }
        Mn::Clc | Mn::Sec | Mn::Cli | Mn::Sei | Mn::Cld | Mn::Sed | Mn::Clv => {
            let (r, v) = match mn {
                Mn::Clc => (FC, 0),
                Mn::Sec => (FC, 1),
                Mn::Cli => (FI, 0),
                Mn::Sei => (FI, 1),
                Mn::Cld => (FD, 0),
                Mn::Sed => (FD, 1),
                _ => (FV, 0),
            };
            cx.b.set_const(r, v);
            name
        }
        Mn::Nop if mode == Mode::Imp => name,
        Mn::Nop => {
            let (_, text) = cx.operand(mode);
            format!("{name} {text}")
        }

        // ---- stack ----
        Mn::Pha => {
            let a = cx.b.get(A);
            cx.push(a);
            name
        }
        Mn::Php => {
            let p = cx.pack_p(true);
            cx.push(p);
            name
        }
        Mn::Pla => {
            let v = cx.pull();
            cx.b.set(A, v);
            cx.nz(v);
            name
        }
        Mn::Plp => {
            let p = cx.pull();
            cx.unpack_p(p);
            name
        }

        // ---- control flow ----
        Mn::Bpl | Mn::Bmi | Mn::Bvc | Mn::Bvs | Mn::Bcc | Mn::Bcs | Mn::Bne | Mn::Beq => {
            let e = cx.imm8() as i8;
            let next = cx.next_pc();
            let target = (next as i32 + e as i32) as u32 & 0xFFFF;
            let (flag, want) = match mn {
                Mn::Bpl => (FN, 0),
                Mn::Bmi => (FN, 1),
                Mn::Bvc => (FV, 0),
                Mn::Bvs => (FV, 1),
                Mn::Bcc => (FC, 0),
                Mn::Bcs => (FC, 1),
                Mn::Bne => (FZ, 0),
                _ => (FZ, 1),
            };
            let f = cx.b.get(flag);
            let cond = if want == 1 { f } else { cx.b.not1(f) };
            let t = cx.b.konst(target);
            let cross = (next & 0xFF00) != (target & 0xFF00);
            exit = Exit::Branch {
                cond,
                target: t,
                kind: JumpKind::Jump,
                taken_cycles: 1 + cross as u32,
            };
            format!("{name} ${target:04x}")
        }
        Mn::Jmp => {
            let (target, text) = if mode == Mode::Ind {
                // The high byte comes from the same page: ($10ff) reads $10ff and $1000.
                let p = cx.imm16() as u32;
                let lo = cx.load8_at(p);
                let hi = cx.load8_at((p & 0xFF00) | ((p + 1) & 0xFF));
                (cx.word(lo, hi), format!("(${p:04x})"))
            } else if cx.live {
                // A patched jump in RAM: the target is read when it runs.
                let (target, _, p) = cx.data16();
                (target, format!("${p:04x}"))
            } else {
                let p = cx.imm16();
                (cx.b.konst(p as u32), format!("${p:04x}"))
            };
            let kind = JumpKind::Jump;
            exit = Exit::Jump { target, kind };
            format!("{name} {text}")
        }
        Mn::Jsr => {
            let (target, _, t) = cx.data16();
            let ret = cx.next_pc();
            let pushed = ret.wrapping_sub(1) & 0xFFFF;
            let hi = cx.b.konst(pushed >> 8);
            cx.push(hi);
            let lo = cx.b.konst(pushed & 0xFF);
            cx.push(lo);
            let target = if cx.live {
                target
            } else {
                cx.b.konst(t as u32)
            };
            let kind = JumpKind::Call { ret };
            exit = Exit::Jump { target, kind };
            format!("jsr ${t:04x}")
        }
        Mn::Rts => {
            let lo = cx.pull();
            let hi = cx.pull();
            let w = cx.word(lo, hi);
            let w = cx.b.add_k(w, 1);
            let target = cx.b.and_k(w, 0xFFFF);
            let kind = JumpKind::Return;
            exit = Exit::Jump { target, kind };
            name
        }
        Mn::Rti => {
            let p = cx.pull();
            cx.unpack_p(p);
            let lo = cx.pull();
            let hi = cx.pull();
            let target = cx.word(lo, hi);
            let kind = JumpKind::ReturnFromInterrupt;
            exit = Exit::Jump { target, kind };
            name
        }
        Mn::Brk => {
            // BRK skips a padding byte: it returns to its address + 2.
            let pad = cx.imm8();
            let ret = cx.next_pc();
            let hi = cx.b.konst(ret >> 8);
            cx.push(hi);
            let lo = cx.b.konst(ret & 0xFF);
            cx.push(lo);
            let p = cx.pack_p(true);
            cx.push(p);
            cx.b.set_const(FI, 1);
            let lo = cx.load8_at(crate::IRQ_VECTOR as u32);
            let hi = cx.load8_at(crate::IRQ_VECTOR as u32 + 1);
            let target = cx.word(lo, hi);
            let kind = JumpKind::Call { ret };
            exit = Exit::Jump { target, kind };
            format!("brk #${pad:02x}")
        }
    };

    cx.finish(base, asm, exit)
}
