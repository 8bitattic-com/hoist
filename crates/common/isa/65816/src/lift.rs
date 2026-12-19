//! 65816 instruction decoding and lifting to IR.
//!
//! All 256 opcodes are instructions. Internal cycle counts follow the WDC
//! data sheet: each instruction's cycles less its fetches, reads and writes.

use crate::{A, D, DBR, EXTRA, FC, FD, FE, FI, FM, FN, FV, FX, FZ, Mode, S, X, Y};
use hoist_ir::{BinOp, Builder, Exit, Inst, JumpKind, Reg, Temp};

/// Addressing modes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Am {
    Imp,
    Acc,
    /// Immediate, as wide as the accumulator.
    ImmM,
    /// Immediate, as wide as the index registers.
    ImmX,
    Imm8,
    Dp,
    DpX,
    DpY,
    /// `(dp)`
    DpInd,
    /// `(dp,x)`
    DpIndX,
    /// `(dp),y`
    DpIndY,
    /// `[dp]`
    DpLong,
    /// `[dp],y`
    DpLongY,
    Abs,
    AbsX,
    AbsY,
    Long,
    LongX,
    /// `sr,s`
    Sr,
    /// `(sr,s),y`
    SrIndY,
    Rel,
    RelLong,
    /// `(abs)`
    AbsInd,
    /// `(abs,x)`
    AbsIndX,
    /// `[abs]`
    AbsIndLong,
    /// The two bank bytes of a block move.
    Move,
}

#[rustfmt::skip]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mn {
    Adc, And, Asl, Bcc, Bcs, Beq, Bit, Bmi, Bne, Bpl, Bra, Brk, Brl, Bvc,
    Bvs, Clc, Cld, Cli, Clv, Cmp, Cop, Cpx, Cpy, Dec, Dex, Dey, Eor, Inc,
    Inx, Iny, Jml, Jmp, Jsl, Jsr, Lda, Ldx, Ldy, Lsr, Mvn, Mvp, Nop, Ora,
    Pea, Pei, Per, Pha, Phb, Phd, Phk, Php, Phx, Phy, Pla, Plb, Pld, Plp,
    Plx, Ply, Rep, Rol, Ror, Rti, Rtl, Rts, Sbc, Sec, Sed, Sei, Sep, Sta,
    Stp, Stx, Sty, Stz, Tax, Tay, Tcd, Tcs, Tdc, Trb, Tsb, Tsc, Tsx, Txa,
    Txs, Txy, Tya, Tyx, Wai, Wdm, Xba, Xce,
}

/// Decode an opcode into its mnemonic and addressing mode.
fn decode(op: u8) -> (Mn, Am) {
    use Am::*;
    use Mn::*;
    // The eight "group one" instructions share their addressing-mode columns.
    let odd = op & 0x10 != 0;
    let group_one = match (op & 0xF, odd) {
        (0x1, false) => Some(DpIndX),
        (0x1, true) => Some(DpIndY),
        (0x2, true) => Some(DpInd),
        (0x3, false) => Some(Sr),
        (0x3, true) => Some(SrIndY),
        (0x5, false) => Some(Dp),
        (0x5, true) => Some(DpX),
        (0x7, false) => Some(DpLong),
        (0x7, true) => Some(DpLongY),
        (0x9, false) if op != 0x89 => Some(ImmM),
        (0x9, true) => Some(AbsY),
        (0xD, false) => Some(Abs),
        (0xD, true) => Some(AbsX),
        (0xF, false) => Some(Long),
        (0xF, true) => Some(LongX),
        _ => None,
    };
    if let Some(am) = group_one {
        let mn = [Ora, And, Eor, Adc, Sta, Lda, Cmp, Sbc][(op >> 5) as usize];
        return (mn, am);
    }
    match op {
        0x00 => (Brk, Imm8),
        0x10 => (Bpl, Rel),
        0x20 => (Jsr, Abs),
        0x30 => (Bmi, Rel),
        0x40 => (Rti, Imp),
        0x50 => (Bvc, Rel),
        0x60 => (Rts, Imp),
        0x70 => (Bvs, Rel),
        0x80 => (Bra, Rel),
        0x90 => (Bcc, Rel),
        0xA0 => (Ldy, ImmX),
        0xB0 => (Bcs, Rel),
        0xC0 => (Cpy, ImmX),
        0xD0 => (Bne, Rel),
        0xE0 => (Cpx, ImmX),
        0xF0 => (Beq, Rel),

        0x02 => (Cop, Imm8),
        0x22 => (Jsl, Long),
        0x42 => (Wdm, Imm8),
        0x62 => (Per, RelLong),
        0x82 => (Brl, RelLong),
        0xA2 => (Ldx, ImmX),
        0xC2 => (Rep, Imm8),
        0xE2 => (Sep, Imm8),

        0x04 => (Tsb, Dp),
        0x14 => (Trb, Dp),
        0x24 => (Bit, Dp),
        0x34 => (Bit, DpX),
        0x44 => (Mvp, Move),
        0x54 => (Mvn, Move),
        0x64 => (Stz, Dp),
        0x74 => (Stz, DpX),
        0x84 => (Sty, Dp),
        0x94 => (Sty, DpX),
        0xA4 => (Ldy, Dp),
        0xB4 => (Ldy, DpX),
        0xC4 => (Cpy, Dp),
        0xD4 => (Pei, Dp),
        0xE4 => (Cpx, Dp),
        0xF4 => (Pea, Abs),

        0x06 => (Asl, Dp),
        0x16 => (Asl, DpX),
        0x26 => (Rol, Dp),
        0x36 => (Rol, DpX),
        0x46 => (Lsr, Dp),
        0x56 => (Lsr, DpX),
        0x66 => (Ror, Dp),
        0x76 => (Ror, DpX),
        0x86 => (Stx, Dp),
        0x96 => (Stx, DpY),
        0xA6 => (Ldx, Dp),
        0xB6 => (Ldx, DpY),
        0xC6 => (Dec, Dp),
        0xD6 => (Dec, DpX),
        0xE6 => (Inc, Dp),
        0xF6 => (Inc, DpX),

        0x08 => (Php, Imp),
        0x18 => (Clc, Imp),
        0x28 => (Plp, Imp),
        0x38 => (Sec, Imp),
        0x48 => (Pha, Imp),
        0x58 => (Cli, Imp),
        0x68 => (Pla, Imp),
        0x78 => (Sei, Imp),
        0x88 => (Dey, Imp),
        0x98 => (Tya, Imp),
        0xA8 => (Tay, Imp),
        0xB8 => (Clv, Imp),
        0xC8 => (Iny, Imp),
        0xD8 => (Cld, Imp),
        0xE8 => (Inx, Imp),
        0xF8 => (Sed, Imp),

        0x89 => (Bit, ImmM),

        0x0A => (Asl, Acc),
        0x1A => (Inc, Acc),
        0x2A => (Rol, Acc),
        0x3A => (Dec, Acc),
        0x4A => (Lsr, Acc),
        0x5A => (Phy, Imp),
        0x6A => (Ror, Acc),
        0x7A => (Ply, Imp),
        0x8A => (Txa, Imp),
        0x9A => (Txs, Imp),
        0xAA => (Tax, Imp),
        0xBA => (Tsx, Imp),
        0xCA => (Dex, Imp),
        0xDA => (Phx, Imp),
        0xEA => (Nop, Imp),
        0xFA => (Plx, Imp),

        0x0B => (Phd, Imp),
        0x1B => (Tcs, Imp),
        0x2B => (Pld, Imp),
        0x3B => (Tsc, Imp),
        0x4B => (Phk, Imp),
        0x5B => (Tcd, Imp),
        0x6B => (Rtl, Imp),
        0x7B => (Tdc, Imp),
        0x8B => (Phb, Imp),
        0x9B => (Txy, Imp),
        0xAB => (Plb, Imp),
        0xBB => (Tyx, Imp),
        0xCB => (Wai, Imp),
        0xDB => (Stp, Imp),
        0xEB => (Xba, Imp),
        0xFB => (Xce, Imp),

        0x0C => (Tsb, Abs),
        0x1C => (Trb, Abs),
        0x2C => (Bit, Abs),
        0x3C => (Bit, AbsX),
        0x4C => (Jmp, Abs),
        0x5C => (Jml, Long),
        0x6C => (Jmp, AbsInd),
        0x7C => (Jmp, AbsIndX),
        0x8C => (Sty, Abs),
        0x9C => (Stz, Abs),
        0xAC => (Ldy, Abs),
        0xBC => (Ldy, AbsX),
        0xCC => (Cpy, Abs),
        0xDC => (Jml, AbsIndLong),
        0xEC => (Cpx, Abs),
        0xFC => (Jsr, AbsIndX),

        0x0E => (Asl, Abs),
        0x1E => (Asl, AbsX),
        0x2E => (Rol, Abs),
        0x3E => (Rol, AbsX),
        0x4E => (Lsr, Abs),
        0x5E => (Lsr, AbsX),
        0x6E => (Ror, Abs),
        0x7E => (Ror, AbsX),
        0x8E => (Stx, Abs),
        0x9E => (Stz, AbsX),
        0xAE => (Ldx, Abs),
        0xBE => (Ldx, AbsY),
        0xCE => (Dec, Abs),
        0xDE => (Dec, AbsX),
        0xEE => (Inc, Abs),
        0xFE => (Inc, AbsX),

        _ => unreachable!("opcode {op:02x} is in group one"),
    }
}

/// Where a memory operand is: the address of its low byte, and whether the
/// bytes after it wrap within bank 0 (direct page and stack operands) or
/// carry on into the next bank.
struct Ea {
    addr: Temp,
    bank0: bool,
}

/// What an instruction does with its memory operand, which decides the cost
/// of indexing.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Access {
    Read,
    /// A store or a read-modify-write.
    Write,
}

/// The flags that are single bits of P, with their bit numbers. M and X
/// (bits 5 and 4) depend on the mode.
const P_FLAGS: [(u32, Reg); 6] = [(0, FC), (1, FZ), (2, FI), (3, FD), (6, FV), (7, FN)];

struct Cx<'a> {
    b: Builder,
    /// `K:PC` of the instruction.
    addr: u32,
    len: u32,
    fetch: &'a mut dyn FnMut(u32) -> u8,
    mode: Mode,
    /// Internal cycles so far.
    internal: u32,
    /// Internal cycles that depend on data, for [`EXTRA`].
    extra: Option<Temp>,
    /// The instruction is one the 6502 does not have: in emulation mode
    /// its pushes and pulls may leave page 1, and the stack pointer is put
    /// back there once it is done.
    wide_stack: bool,
}

impl Cx<'_> {
    /// The program bank, in place: `K << 16`.
    fn bank(&self) -> u32 {
        self.addr & 0xFF_0000
    }

    /// The address `pc` in the program bank.
    fn at(&self, pc: u32) -> u32 {
        self.bank() | (pc & 0xFFFF)
    }

    fn imm8(&mut self) -> u32 {
        let at = self.at(self.addr + self.len);
        let v = (self.fetch)(at);
        self.len += 1;
        v as u32
    }

    fn imm16(&mut self) -> u32 {
        let lo = self.imm8();
        lo | self.imm8() << 8
    }

    fn imm24(&mut self) -> u32 {
        let lo = self.imm16();
        lo | self.imm8() << 16
    }

    fn next_pc(&self) -> u32 {
        self.at(self.addr + self.len)
    }

    fn m_bits(&self) -> u32 {
        if self.mode.m { 8 } else { 16 }
    }

    fn x_bits(&self) -> u32 {
        if self.mode.x { 8 } else { 16 }
    }

    fn add_extra(&mut self, cycles: Temp) {
        self.extra = Some(match self.extra {
            Some(e) => self.b.add(e, cycles),
            None => cycles,
        });
    }

    /// `hi << 8 | lo`
    fn word(&mut self, lo: Temp, hi: Temp) -> Temp {
        let hi = self.b.shl_k(hi, 8);
        self.b.or(hi, lo)
    }

    /// The address `n` bytes after an operand's first.
    fn after(&mut self, ea: &Ea, n: u32) -> Temp {
        let a = self.b.add_k(ea.addr, n);
        self.b.and_k(a, if ea.bank0 { 0xFFFF } else { 0xFF_FFFF })
    }

    fn read(&mut self, ea: &Ea, bits: u32) -> Temp {
        let lo = self.b.load(ea.addr);
        if bits == 8 {
            return lo;
        }
        let a = self.after(ea, 1);
        let hi = self.b.load(a);
        self.word(lo, hi)
    }

    fn read24(&mut self, ea: &Ea) -> Temp {
        let w = self.read(ea, 16);
        let a = self.after(ea, 2);
        let bank = self.b.load(a);
        let bank = self.b.shl_k(bank, 16);
        self.b.or(bank, w)
    }

    /// Store `v`, low byte first.
    fn write(&mut self, ea: &Ea, bits: u32, v: Temp) {
        self.b.store(ea.addr, v);
        if bits == 16 {
            let a = self.after(ea, 1);
            let hi = self.b.shr_k(v, 8);
            self.b.store(a, hi);
        }
    }

    /// Store `v` as a read-modify-write instruction does: high byte first.
    fn write_back(&mut self, ea: &Ea, bits: u32, v: Temp) {
        if bits == 16 {
            let a = self.after(ea, 1);
            let hi = self.b.shr_k(v, 8);
            self.b.store(a, hi);
        }
        self.b.store(ea.addr, v);
    }

    /// The address of a direct page operand, `D + offset` plus an index
    /// register, in bank 0; whether the direct page is page-aligned; and
    /// the offset. A direct page that is not page-aligned costs a cycle.
    ///
    /// In emulation mode, indexing within a page-aligned direct page stays
    /// in that page, as on a 6502.
    fn direct(&mut self, index: Option<Reg>) -> (Temp, Temp, u32) {
        let off = self.imm8();
        let d = self.b.get(D);
        let low = self.b.and_k(d, 0xFF);
        let aligned = self.b.is_zero(low);
        let cost = self.b.not1(aligned);
        self.add_extra(cost);
        let mut sum = self.b.add_k(d, off);
        if let Some(reg) = index {
            let i = self.b.get(reg);
            sum = self.b.add(sum, i);
            self.internal += 1;
        }
        let addr = self.b.and_k(sum, 0xFFFF);
        if !self.mode.e || index.is_none() {
            return (addr, aligned, off);
        }
        let page = self.b.and_k(d, 0xFF00);
        let within = self.b.and_k(sum, 0xFF);
        let wrapped = self.b.or(page, within);
        (self.b.select(aligned, wrapped, addr), aligned, off)
    }

    /// Read the 16-bit pointer at the direct page address `p`.
    ///
    /// In emulation mode the pointer's high byte comes from the same page
    /// as its low byte when the direct page is page-aligned, and for
    /// `(dp,x)` (`indexed`) even when it is not.
    fn pointer(&mut self, p: Temp, aligned: Temp, indexed: bool) -> Temp {
        let lo = self.b.load(p);
        let next = self.b.add_k(p, 1);
        let mut hi_at = self.b.and_k(next, 0xFFFF);
        if self.mode.e {
            let page = self.b.and_k(p, 0xFF00);
            let within = self.b.and_k(next, 0xFF);
            let wrapped = self.b.or(page, within);
            hi_at = if indexed {
                wrapped
            } else {
                self.b.select(aligned, wrapped, hi_at)
            };
        }
        let hi = self.b.load(hi_at);
        self.word(lo, hi)
    }

    /// A 16-bit address in the data bank.
    fn in_data_bank(&mut self, addr16: Temp) -> Temp {
        let dbr = self.b.get(DBR);
        let bank = self.b.shl_k(dbr, 16);
        self.b.or(bank, addr16)
    }

    /// `base + index`, which may carry into the next bank. Reads with an
    /// 8-bit index take one more cycle only when the index carries into the
    /// next page (`low` holds the base's low byte); everything else always
    /// takes it.
    fn indexed(&mut self, base: Temp, low: Temp, index: Reg, access: Access) -> Temp {
        let i = self.b.get(index);
        if access == Access::Read && self.mode.x {
            let low = self.b.and_k(low, 0xFF);
            let sum = self.b.add(low, i);
            let cross = self.b.shr_k(sum, 8);
            self.add_extra(cross);
        } else {
            self.internal += 1;
        }
        let a = self.b.add(base, i);
        self.b.and_k(a, 0xFF_FFFF)
    }

    /// Effective address of a memory operand, and its assembly text.
    fn address(&mut self, am: Am, access: Access) -> (Ea, String) {
        let bank0 = |addr| Ea { addr, bank0: true };
        let linear = |addr| Ea { addr, bank0: false };
        match am {
            Am::Dp => {
                let (a, _, off) = self.direct(None);
                (bank0(a), format!("${off:02x}"))
            }
            Am::DpX | Am::DpY => {
                let (r, n) = if am == Am::DpX { (X, "x") } else { (Y, "y") };
                let (a, _, off) = self.direct(Some(r));
                (bank0(a), format!("${off:02x},{n}"))
            }
            Am::DpInd => {
                let (p, aligned, off) = self.direct(None);
                let ptr = self.pointer(p, aligned, false);
                (linear(self.in_data_bank(ptr)), format!("(${off:02x})"))
            }
            Am::DpIndX => {
                let (p, aligned, off) = self.direct(Some(X));
                let ptr = self.pointer(p, aligned, true);
                (linear(self.in_data_bank(ptr)), format!("(${off:02x},x)"))
            }
            Am::DpIndY => {
                let (p, aligned, off) = self.direct(None);
                let ptr = self.pointer(p, aligned, false);
                let base = self.in_data_bank(ptr);
                (
                    linear(self.indexed(base, ptr, Y, access)),
                    format!("(${off:02x}),y"),
                )
            }
            Am::DpLong | Am::DpLongY => {
                let (p, _, off) = self.direct(None);
                let ptr = self.read24(&bank0(p));
                if am == Am::DpLong {
                    return (linear(ptr), format!("[${off:02x}]"));
                }
                let y = self.b.get(Y);
                let a = self.b.add(ptr, y);
                (
                    linear(self.b.and_k(a, 0xFF_FFFF)),
                    format!("[${off:02x}],y"),
                )
            }
            Am::Abs => {
                let w = self.imm16();
                let k = self.b.konst(w);
                (linear(self.in_data_bank(k)), format!("${w:04x}"))
            }
            Am::AbsX | Am::AbsY => {
                let w = self.imm16();
                let (r, n) = if am == Am::AbsX { (X, "x") } else { (Y, "y") };
                let k = self.b.konst(w);
                let base = self.in_data_bank(k);
                (
                    linear(self.indexed(base, k, r, access)),
                    format!("${w:04x},{n}"),
                )
            }
            Am::Long => {
                let l = self.imm24();
                (linear(self.b.konst(l)), format!("${l:06x}"))
            }
            Am::LongX => {
                let l = self.imm24();
                let x = self.b.get(X);
                let a = self.b.add_k(x, l);
                (linear(self.b.and_k(a, 0xFF_FFFF)), format!("${l:06x},x"))
            }
            Am::Sr | Am::SrIndY => {
                let off = self.imm8();
                let s = self.b.get(S);
                let a = self.b.add_k(s, off);
                self.internal += 1;
                let p = bank0(self.b.and_k(a, 0xFFFF));
                if am == Am::Sr {
                    return (p, format!("${off:02x},s"));
                }
                let ptr = self.read(&p, 16);
                self.internal += 1;
                let base = self.in_data_bank(ptr);
                let y = self.b.get(Y);
                let a = self.b.add(base, y);
                (
                    linear(self.b.and_k(a, 0xFF_FFFF)),
                    format!("(${off:02x},s),y"),
                )
            }
            _ => unreachable!("{am:?} has no memory operand"),
        }
    }

    /// Read the operand of a read instruction, `bits` wide.
    fn operand(&mut self, am: Am, bits: u32) -> (Temp, String) {
        match am {
            Am::ImmM | Am::ImmX if bits == 8 => {
                let v = self.imm8();
                (self.b.konst(v), format!("#${v:02x}"))
            }
            Am::ImmM | Am::ImmX => {
                let v = self.imm16();
                (self.b.konst(v), format!("#${v:04x}"))
            }
            _ => {
                let (ea, text) = self.address(am, Access::Read);
                (self.read(&ea, bits), text)
            }
        }
    }

    /// Set N and Z from the low `bits` of `v`.
    fn nz(&mut self, v: Temp, bits: u32) {
        let v = self.b.and_k(v, (1 << bits) - 1);
        let z = self.b.is_zero(v);
        self.b.set(FZ, z);
        let n = self.b.shr_k(v, bits - 1);
        self.b.set(FN, n);
    }

    /// The accumulator at its current width.
    fn acc(&mut self) -> Temp {
        let a = self.b.get(A);
        if self.mode.m {
            self.b.and_k(a, 0xFF)
        } else {
            a
        }
    }

    /// Write the accumulator at its current width: an 8-bit write keeps B.
    fn set_acc(&mut self, v: Temp) {
        if self.mode.m {
            let a = self.b.get(A);
            let hi = self.b.and_k(a, 0xFF00);
            let lo = self.b.and_k(v, 0xFF);
            let v = self.b.or(hi, lo);
            self.b.set(A, v);
        } else {
            self.b.set(A, v);
        }
    }

    /// Write an index register at its current width: 8-bit clears the high byte.
    fn set_index(&mut self, reg: Reg, v: Temp) {
        let v = if self.mode.x {
            self.b.and_k(v, 0xFF)
        } else {
            v
        };
        self.b.set(reg, v);
    }

    /// Clear the index registers' high bytes, as setting X does.
    fn narrow_index(&mut self) {
        for reg in [X, Y] {
            let v = self.b.get(reg);
            let v = self.b.and_k(v, 0xFF);
            self.b.set(reg, v);
        }
    }

    /// Write the stack pointer; emulation mode keeps it in page 1, except
    /// during the instructions the 6502 does not have ([`Cx::wide_stack`]).
    fn set_s(&mut self, s: Temp) {
        let s = if self.mode.e && !self.wide_stack {
            let lo = self.b.and_k(s, 0xFF);
            self.b.bin_k(BinOp::Or, lo, 0x100)
        } else {
            self.b.and_k(s, 0xFFFF)
        };
        self.b.set(S, s);
    }

    /// Put the stack pointer back in page 1 after an instruction that let
    /// it leave ([`Cx::wide_stack`]).
    fn settle_stack(&mut self) {
        if std::mem::take(&mut self.wide_stack) {
            let s = self.b.get(S);
            self.set_s(s);
        }
    }

    fn push8(&mut self, v: Temp) {
        let s = self.b.get(S);
        self.b.store(s, v);
        let one = self.b.konst(1);
        let s = self.b.sub(s, one);
        self.set_s(s);
    }

    fn push16(&mut self, v: Temp) {
        let hi = self.b.shr_k(v, 8);
        self.push8(hi);
        self.push8(v);
    }

    fn pull8(&mut self) -> Temp {
        let s = self.b.get(S);
        let s = self.b.add_k(s, 1);
        self.set_s(s);
        let s = self.b.get(S);
        self.b.load(s)
    }

    fn pull16(&mut self) -> Temp {
        let lo = self.pull8();
        let hi = self.pull8();
        self.word(lo, hi)
    }

    /// P as `PHP`, `BRK` and `COP` push it (B set in emulation mode).
    fn pack_p(&mut self) -> Temp {
        let Mode { m, x, e } = self.mode;
        let fixed = if e {
            0x30
        } else {
            (m as u32) << 5 | (x as u32) << 4
        };
        let mut acc = self.b.konst(fixed);
        for (bit, reg) in P_FLAGS {
            let f = self.b.get(reg);
            let f = self.b.shl_k(f, bit);
            acc = self.b.or(acc, f);
        }
        acc
    }

    /// Split a pulled P into the flags. Emulation mode keeps M and X set.
    fn unpack_p(&mut self, p: Temp) {
        for (bit, reg) in P_FLAGS {
            let f = self.b.shr_k(p, bit);
            self.b.set(reg, f); // the 1-bit register keeps bit 0
        }
        if !self.mode.e {
            let m = self.b.shr_k(p, 5);
            self.b.set(FM, m);
            let x = self.b.shr_k(p, 4);
            let x = self.b.and_k(x, 1);
            self.b.set(FX, x);
            self.b.begin_if(x);
            self.narrow_index();
            self.b.end_if();
        }
    }

    /// `REP` (`value` 0) and `SEP` (`value` 1) with the constant `mask`.
    fn set_p_bits(&mut self, mask: u32, value: u32) {
        for (bit, reg) in P_FLAGS {
            if mask & 1 << bit != 0 {
                self.b.set_const(reg, value);
            }
        }
        if self.mode.e {
            return;
        }
        // Only a change of width is written, so code that sets or clears
        // other flags is seen to stay in its mode.
        if mask & 0x20 != 0 && self.mode.m != (value == 1) {
            self.b.set_const(FM, value);
        }
        if mask & 0x10 != 0 && self.mode.x != (value == 1) {
            self.b.set_const(FX, value);
            if value == 1 {
                self.narrow_index();
            }
        }
    }

    /// `ADC` and `SBC` on the accumulator, `bits` wide, binary or decimal by
    /// the D flag. `SBC` adds the operand's complement; in decimal mode each
    /// digit is corrected in turn, low to high.
    fn arith(&mut self, m: Temp, bits: u32, sub: bool) {
        let mask = (1u32 << bits) - 1;
        let m = if sub {
            self.b.bin_k(BinOp::Xor, m, mask)
        } else {
            m
        };
        let a = self.acc();
        let c = self.b.get(FC);
        let sum = self.b.add(a, m);
        let sum = self.b.add(sum, c);
        // The result before the top digit's correction (which sets V), the
        // result, and the carry out.
        let before = self.b.temp();
        let result = self.b.temp();
        let carry = self.b.temp();
        self.b.assign(before, sum);
        self.b.assign(result, sum);
        let binary_carry = self.b.bin_k(BinOp::GtU, sum, mask);
        self.b.assign(carry, binary_carry);

        let decimal = self.b.get(FD);
        self.b.begin_if(decimal);
        let digits = bits / 4;
        let mut digit_carry = c;
        let mut low = self.b.konst(0);
        for i in 0..digits {
            let shift = 4 * i;
            let below = (1u32 << shift) - 1;
            let da = self.b.and_k(a, 0xF << shift);
            let dm = self.b.and_k(m, 0xF << shift);
            let cin = self.b.shl_k(digit_carry, shift);
            let r = self.b.add(da, dm);
            let r = self.b.add(r, cin);
            let r = self.b.add(r, low);
            if i + 1 == digits {
                self.b.assign(before, r);
            }
            // Addition corrects a digit above 9 by adding 6; subtraction
            // corrects a digit that borrowed by taking 6 off.
            let (corrected, cout) = if sub {
                let borrowed = self.b.bin_k(BinOp::LtU, r, 0x10 << shift);
                let fix = self.b.konst(6 << shift);
                let less = self.b.sub(r, fix);
                (self.b.select(borrowed, less, r), self.b.not1(borrowed))
            } else {
                let over = self.b.bin_k(BinOp::GtU, r, (0x9 << shift) | below);
                let more = self.b.add_k(r, 6 << shift);
                let fixed = self.b.select(over, more, r);
                let cout = self.b.bin_k(BinOp::GtU, fixed, (0xF << shift) | below);
                (fixed, cout)
            };
            digit_carry = cout;
            if i + 1 == digits {
                self.b.assign(result, corrected);
                self.b.assign(carry, cout);
            } else {
                low = self.b.and_k(corrected, (0x10 << shift) - 1);
            }
        }
        self.b.end_if();

        self.b.set(FC, carry);
        // Overflow: the operands' signs agree and the result's differs.
        let x1 = self.b.xor(a, before);
        let x2 = self.b.xor(m, before);
        let v = self.b.and(x1, x2);
        let v = self.b.shr_k(v, bits - 1);
        self.b.set(FV, v);
        self.set_acc(result);
        self.nz(result, bits);
    }

    fn compare(&mut self, r: Temp, m: Temp, bits: u32) {
        let lt = self.b.bin(BinOp::LtU, r, m);
        let c = self.b.not1(lt);
        self.b.set(FC, c);
        let d = self.b.sub(r, m);
        self.nz(d, bits);
    }

    /// The shifts, rotates, `INC`, `DEC`, `TSB` and `TRB` on a value `bits`
    /// wide; returns the result.
    fn modify(&mut self, mn: Mn, v: Temp, bits: u32) -> Temp {
        let mask = (1u32 << bits) - 1;
        let r = match mn {
            Mn::Asl | Mn::Rol => {
                let c_out = self.b.shr_k(v, bits - 1);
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
                    let c = self.b.shl_k(c, bits - 1);
                    r = self.b.or(r, c);
                }
                self.b.set(FC, c_out);
                r
            }
            Mn::Inc => self.b.add_k(v, 1),
            Mn::Dec => self.b.add_k(v, mask),
            Mn::Tsb | Mn::Trb => {
                let a = self.acc();
                let both = self.b.and(a, v);
                let z = self.b.is_zero(both);
                self.b.set(FZ, z);
                return if mn == Mn::Tsb {
                    self.b.or(v, a)
                } else {
                    let keep = self.b.bin_k(BinOp::Xor, a, mask);
                    self.b.and(v, keep)
                };
            }
            _ => unreachable!(),
        };
        let r = self.b.and_k(r, mask);
        self.nz(r, bits);
        r
    }

    /// The target of `(abs,x)`: a pointer in the program bank.
    fn indexed_pointer(&mut self, base: u32) -> Temp {
        let bank = self.bank();
        let x = self.b.get(X);
        let a0 = self.b.add_k(x, base);
        let a0 = self.b.and_k(a0, 0xFFFF);
        let a1 = self.b.add_k(a0, 1);
        let a1 = self.b.and_k(a1, 0xFFFF);
        self.internal += 1;
        let a0 = self.b.bin_k(BinOp::Or, a0, bank);
        let lo = self.b.load(a0);
        let a1 = self.b.bin_k(BinOp::Or, a1, bank);
        let hi = self.b.load(a1);
        let w = self.word(lo, hi);
        self.b.bin_k(BinOp::Or, w, bank)
    }

    fn finish(mut self, asm: String, exit: Exit) -> Inst {
        self.settle_stack();
        if let Some(extra) = self.extra {
            self.b.set(EXTRA, extra);
        }
        self.b.finish(self.addr, self.len, self.internal, asm, exit)
    }
}

pub(crate) fn lift(addr: u32, fetch: &mut dyn FnMut(u32) -> u8, mode: Mode) -> Inst {
    let op = fetch(addr);
    let mut cx = Cx {
        b: Builder::new(),
        addr,
        len: 1,
        fetch,
        mode,
        internal: 0,
        extra: None,
        wide_stack: false,
    };
    let (mn, am) = decode(op);
    cx.wide_stack = mode.e
        && (matches!(
            mn,
            Mn::Phd | Mn::Plb | Mn::Pld | Mn::Pea | Mn::Pei | Mn::Per | Mn::Jsl | Mn::Rtl
        ) || (mn == Mn::Jsr && am == Am::AbsIndX));
    let name = format!("{mn:?}").to_lowercase();
    let (mb, xb) = (cx.m_bits(), cx.x_bits());
    let bank = cx.bank();
    let mut exit = Exit::Next;

    let asm = match mn {
        // ---- loads and arithmetic on the accumulator ----
        Mn::Lda | Mn::Ora | Mn::And | Mn::Eor | Mn::Adc | Mn::Sbc | Mn::Cmp | Mn::Bit => {
            let (m, text) = cx.operand(am, mb);
            match mn {
                Mn::Lda => {
                    cx.set_acc(m);
                    cx.nz(m, mb);
                }
                Mn::Ora | Mn::And | Mn::Eor => {
                    let a = cx.acc();
                    let op = match mn {
                        Mn::Ora => BinOp::Or,
                        Mn::And => BinOp::And,
                        _ => BinOp::Xor,
                    };
                    let r = cx.b.bin(op, a, m);
                    cx.set_acc(r);
                    cx.nz(r, mb);
                }
                Mn::Adc => cx.arith(m, mb, false),
                Mn::Sbc => cx.arith(m, mb, true),
                Mn::Cmp => {
                    let a = cx.acc();
                    cx.compare(a, m, mb);
                }
                _ => {
                    let a = cx.acc();
                    let r = cx.b.and(a, m);
                    let z = cx.b.is_zero(r);
                    cx.b.set(FZ, z);
                    // An immediate operand leaves N and V alone.
                    if am != Am::ImmM {
                        let n = cx.b.shr_k(m, mb - 1);
                        cx.b.set(FN, n);
                        let v = cx.b.shr_k(m, mb - 2);
                        cx.b.set(FV, v);
                    }
                }
            }
            format!("{name} {text}")
        }

        // ---- loads and compares on the index registers ----
        Mn::Ldx | Mn::Ldy | Mn::Cpx | Mn::Cpy => {
            let (m, text) = cx.operand(am, xb);
            let reg = if matches!(mn, Mn::Ldx | Mn::Cpx) {
                X
            } else {
                Y
            };
            if matches!(mn, Mn::Ldx | Mn::Ldy) {
                cx.set_index(reg, m);
                cx.nz(m, xb);
            } else {
                let r = cx.b.get(reg);
                cx.compare(r, m, xb);
            }
            format!("{name} {text}")
        }

        // ---- stores ----
        Mn::Sta | Mn::Stx | Mn::Sty | Mn::Stz => {
            let (ea, text) = cx.address(am, Access::Write);
            let (v, bits) = match mn {
                Mn::Sta => (cx.b.get(A), mb),
                Mn::Stx => (cx.b.get(X), xb),
                Mn::Sty => (cx.b.get(Y), xb),
                _ => (cx.b.konst(0), mb),
            };
            cx.write(&ea, bits, v);
            format!("{name} {text}")
        }

        // ---- read-modify-write ----
        Mn::Asl | Mn::Lsr | Mn::Rol | Mn::Ror | Mn::Inc | Mn::Dec | Mn::Tsb | Mn::Trb => {
            cx.internal += 1;
            if am == Am::Acc {
                let v = cx.acc();
                let r = cx.modify(mn, v, mb);
                cx.set_acc(r);
                format!("{name} a")
            } else {
                let (ea, text) = cx.address(am, Access::Write);
                let v = cx.read(&ea, mb);
                let r = cx.modify(mn, v, mb);
                cx.write_back(&ea, mb, r);
                format!("{name} {text}")
            }
        }

        // ---- registers ----
        Mn::Inx | Mn::Iny | Mn::Dex | Mn::Dey => {
            let (reg, d) = match mn {
                Mn::Inx => (X, 1),
                Mn::Iny => (Y, 1),
                Mn::Dex => (X, 0xFFFF),
                _ => (Y, 0xFFFF),
            };
            cx.internal += 1;
            let v = cx.b.get(reg);
            let v = cx.b.add_k(v, d);
            cx.set_index(reg, v);
            cx.nz(v, xb);
            name
        }
        Mn::Tax | Mn::Tay | Mn::Tsx | Mn::Txy | Mn::Tyx => {
            let (from, to) = match mn {
                Mn::Tax => (A, X),
                Mn::Tay => (A, Y),
                Mn::Tsx => (S, X),
                Mn::Txy => (X, Y),
                _ => (Y, X),
            };
            cx.internal += 1;
            let v = cx.b.get(from);
            cx.set_index(to, v);
            cx.nz(v, xb);
            name
        }
        Mn::Txa | Mn::Tya => {
            cx.internal += 1;
            let v = cx.b.get(if mn == Mn::Txa { X } else { Y });
            cx.set_acc(v);
            cx.nz(v, mb);
            name
        }
        Mn::Txs | Mn::Tcs => {
            cx.internal += 1;
            let v = cx.b.get(if mn == Mn::Txs { X } else { A });
            cx.set_s(v);
            name
        }
        Mn::Tcd | Mn::Tdc | Mn::Tsc => {
            let (from, to) = match mn {
                Mn::Tcd => (A, D),
                Mn::Tdc => (D, A),
                _ => (S, A),
            };
            cx.internal += 1;
            let v = cx.b.get(from);
            cx.b.set(to, v);
            cx.nz(v, 16);
            name
        }
        Mn::Xba => {
            cx.internal += 2;
            let a = cx.b.get(A);
            let b = cx.b.shr_k(a, 8);
            let lo = cx.b.and_k(a, 0xFF);
            let hi = cx.b.shl_k(lo, 8);
            let r = cx.b.or(hi, b);
            cx.b.set(A, r);
            cx.nz(b, 8);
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
            cx.internal += 1;
            cx.b.set_const(r, v);
            name
        }
        Mn::Rep | Mn::Sep => {
            let mask = cx.imm8();
            cx.internal += 1;
            cx.set_p_bits(mask, (mn == Mn::Sep) as u32);
            format!("{name} #${mask:02x}")
        }
        Mn::Xce => {
            // Swap C and E. Entering emulation mode narrows everything.
            cx.internal += 1;
            let c = cx.b.get(FC);
            cx.b.set_const(FC, mode.e as u32);
            cx.b.set(FE, c);
            cx.b.begin_if(c);
            cx.b.set_const(FM, 1);
            cx.b.set_const(FX, 1);
            cx.narrow_index();
            let s = cx.b.get(S);
            let s = cx.b.and_k(s, 0xFF);
            let s = cx.b.bin_k(BinOp::Or, s, 0x100);
            cx.b.set(S, s);
            cx.b.end_if();
            name
        }
        Mn::Nop => {
            cx.internal += 1;
            name
        }
        Mn::Wdm => {
            let v = cx.imm8();
            format!("{name} #${v:02x}")
        }

        // ---- stack ----
        Mn::Pha | Mn::Phx | Mn::Phy => {
            let (reg, bits) = match mn {
                Mn::Pha => (A, mb),
                Mn::Phx => (X, xb),
                _ => (Y, xb),
            };
            cx.internal += 1;
            let v = cx.b.get(reg);
            if bits == 8 {
                cx.push8(v);
            } else {
                cx.push16(v);
            }
            name
        }
        Mn::Php | Mn::Phb | Mn::Phk => {
            cx.internal += 1;
            let v = match mn {
                Mn::Php => cx.pack_p(),
                Mn::Phb => cx.b.get(DBR),
                _ => cx.b.konst(bank >> 16),
            };
            cx.push8(v);
            name
        }
        Mn::Phd => {
            cx.internal += 1;
            let d = cx.b.get(D);
            cx.push16(d);
            name
        }
        Mn::Pla | Mn::Plx | Mn::Ply => {
            let bits = if mn == Mn::Pla { mb } else { xb };
            cx.internal += 2;
            let v = if bits == 8 { cx.pull8() } else { cx.pull16() };
            match mn {
                Mn::Pla => cx.set_acc(v),
                Mn::Plx => cx.set_index(X, v),
                _ => cx.set_index(Y, v),
            }
            cx.nz(v, bits);
            name
        }
        Mn::Plp => {
            cx.internal += 2;
            let p = cx.pull8();
            cx.unpack_p(p);
            name
        }
        Mn::Plb => {
            cx.internal += 2;
            let v = cx.pull8();
            cx.b.set(DBR, v);
            cx.nz(v, 8);
            name
        }
        Mn::Pld => {
            cx.internal += 2;
            let v = cx.pull16();
            cx.b.set(D, v);
            cx.nz(v, 16);
            name
        }
        Mn::Pea => {
            let w = cx.imm16();
            let k = cx.b.konst(w);
            cx.push16(k);
            format!("{name} ${w:04x}")
        }
        Mn::Pei => {
            let (ea, text) = cx.address(Am::Dp, Access::Read);
            let v = cx.read(&ea, 16);
            cx.push16(v);
            format!("{name} ({text})")
        }
        Mn::Per => {
            let rel = cx.imm16();
            let target = cx.next_pc().wrapping_add(rel) & 0xFFFF;
            cx.internal += 1;
            let k = cx.b.konst(target);
            cx.push16(k);
            format!("{name} ${target:04x}")
        }

        // ---- block moves ----
        Mn::Mvn | Mn::Mvp => {
            // One byte per pass: the instruction runs again until C wraps
            // past zero, so interrupts are taken between bytes.
            let dst = cx.imm8();
            let src = cx.imm8();
            let step = if mn == Mn::Mvn { 1 } else { 0xFFFF };
            let x = cx.b.get(X);
            let from = cx.b.bin_k(BinOp::Or, x, src << 16);
            let v = cx.b.load(from);
            let y = cx.b.get(Y);
            let to = cx.b.bin_k(BinOp::Or, y, dst << 16);
            cx.b.store(to, v);
            cx.internal += 2;
            let x = cx.b.add_k(x, step);
            cx.set_index(X, x);
            let y = cx.b.add_k(y, step);
            cx.set_index(Y, y);
            cx.b.set_const(DBR, dst);
            let a = cx.b.get(A);
            let a = cx.b.add_k(a, 0xFFFF);
            let a = cx.b.and_k(a, 0xFFFF);
            cx.b.set(A, a);
            let done = cx.b.bin_k(BinOp::Eq, a, 0xFFFF);
            let cond = cx.b.not1(done);
            let target = cx.b.konst(addr);
            exit = Exit::Branch {
                cond,
                target,
                kind: JumpKind::Jump,
                taken_cycles: 0,
            };
            format!("{name} ${src:02x},${dst:02x}")
        }

        // ---- control flow ----
        Mn::Bpl | Mn::Bmi | Mn::Bvc | Mn::Bvs | Mn::Bcc | Mn::Bcs | Mn::Bne | Mn::Beq | Mn::Bra => {
            let e = cx.imm8() as u8 as i8;
            let next = cx.next_pc();
            let target = cx.at(next.wrapping_add(e as u32));
            // Emulation mode pays for a branch into another page.
            let taken = 1 + (mode.e && next & 0xFF00 != target & 0xFF00) as u32;
            if mn == Mn::Bra {
                cx.internal += taken;
                exit = cx.b.jump_to(target, JumpKind::Jump);
            } else {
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
                exit = Exit::Branch {
                    cond,
                    target: t,
                    kind: JumpKind::Jump,
                    taken_cycles: taken,
                };
            }
            format!("{name} ${:04x}", target & 0xFFFF)
        }
        Mn::Brl => {
            let rel = cx.imm16();
            let target = cx.at(cx.next_pc().wrapping_add(rel));
            cx.internal += 1;
            exit = cx.b.jump_to(target, JumpKind::Jump);
            format!("{name} ${:04x}", target & 0xFFFF)
        }
        Mn::Jmp | Mn::Jml => match am {
            Am::Abs => {
                let w = cx.imm16();
                exit = cx.b.jump_to(bank | w, JumpKind::Jump);
                format!("{name} ${w:04x}")
            }
            Am::Long => {
                let l = cx.imm24();
                exit = cx.b.jump_to(l, JumpKind::Jump);
                format!("{name} ${l:06x}")
            }
            Am::AbsInd | Am::AbsIndLong => {
                // The pointer is in bank 0.
                let w = cx.imm16();
                let p = Ea {
                    addr: cx.b.konst(w),
                    bank0: true,
                };
                let (target, text) = if am == Am::AbsInd {
                    let ptr = cx.read(&p, 16);
                    (cx.b.bin_k(BinOp::Or, ptr, bank), format!("(${w:04x})"))
                } else {
                    (cx.read24(&p), format!("[${w:04x}]"))
                };
                exit = Exit::Jump {
                    target,
                    kind: JumpKind::Jump,
                };
                format!("{name} {text}")
            }
            _ => {
                let w = cx.imm16();
                let target = cx.indexed_pointer(w);
                exit = Exit::Jump {
                    target,
                    kind: JumpKind::Jump,
                };
                format!("{name} (${w:04x},x)")
            }
        },
        Mn::Jsr | Mn::Jsl => {
            // The address pushed is that of the instruction's last byte.
            let (target, text) = match am {
                Am::Abs => {
                    let w = cx.imm16();
                    (Ok(bank | w), format!("${w:04x}"))
                }
                Am::Long => {
                    let l = cx.imm24();
                    (Ok(l), format!("${l:06x}"))
                }
                _ => {
                    let w = cx.imm16();
                    (Err(w), format!("(${w:04x},x)"))
                }
            };
            let ret = cx.next_pc();
            if mn == Mn::Jsl {
                let k = cx.b.konst(bank >> 16);
                cx.push8(k);
            }
            let pushed = cx.b.konst(ret.wrapping_sub(1) & 0xFFFF);
            cx.push16(pushed);
            let kind = JumpKind::Call { ret };
            exit = match target {
                Ok(t) => {
                    cx.internal += 1;
                    cx.b.jump_to(t, kind)
                }
                Err(table) => Exit::Jump {
                    target: cx.indexed_pointer(table),
                    kind,
                },
            };
            format!("{name} {text}")
        }
        Mn::Rts | Mn::Rtl => {
            cx.internal += 2;
            let w = cx.pull16();
            let w = cx.b.add_k(w, 1);
            let w = cx.b.and_k(w, 0xFFFF);
            let target = if mn == Mn::Rts {
                cx.internal += 1;
                cx.b.bin_k(BinOp::Or, w, bank)
            } else {
                let k = cx.pull8();
                let k = cx.b.shl_k(k, 16);
                cx.b.or(k, w)
            };
            exit = Exit::Jump {
                target,
                kind: JumpKind::Return,
            };
            name
        }
        Mn::Rti => {
            cx.internal += 2;
            let p = cx.pull8();
            cx.unpack_p(p);
            let w = cx.pull16();
            let target = if mode.e {
                cx.b.bin_k(BinOp::Or, w, bank)
            } else {
                let k = cx.pull8();
                let k = cx.b.shl_k(k, 16);
                cx.b.or(k, w)
            };
            exit = Exit::Jump {
                target,
                kind: JumpKind::ReturnFromInterrupt,
            };
            name
        }
        Mn::Brk | Mn::Cop => {
            // Both skip a signature byte and go through a vector in bank 0.
            let signature = cx.imm8();
            let ret = cx.next_pc();
            if !mode.e {
                let k = cx.b.konst(bank >> 16);
                cx.push8(k);
            }
            let pc = cx.b.konst(ret & 0xFFFF);
            cx.push16(pc);
            let p = cx.pack_p();
            cx.push8(p);
            cx.b.set_const(FI, 1);
            cx.b.set_const(FD, 0);
            let vector = match (mn, mode.e) {
                (Mn::Brk, false) => crate::NATIVE_BRK_VECTOR,
                (Mn::Brk, true) => crate::EMULATION_IRQ_VECTOR,
                (_, false) => crate::NATIVE_COP_VECTOR,
                (_, true) => crate::EMULATION_COP_VECTOR,
            };
            let p = Ea {
                addr: cx.b.konst(vector as u32),
                bank0: true,
            };
            let target = cx.read(&p, 16);
            exit = Exit::Jump {
                target,
                kind: JumpKind::Call { ret },
            };
            format!("{name} #${signature:02x}")
        }
        Mn::Wai => {
            cx.internal += 2;
            exit = Exit::Halt;
            name
        }
        Mn::Stp => {
            cx.internal += 2;
            exit = Exit::Stop;
            name
        }
    };

    cx.finish(asm, exit)
}
