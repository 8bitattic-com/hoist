//! Lifting VR4300 instructions to IR.

use crate::*;
use hoist_ir::{BinOp, Builder, Exit, Inst, JumpKind, Size, Temp};

/// How an instruction passes control on.
enum Flow {
    Next,
    /// A jump or branch, taken after the delay slot. `cond` is `None` for
    /// an unconditional jump; a `likely` branch runs its delay slot only
    /// when taken.
    Jump {
        cond: Option<Temp>,
        target: Temp,
        kind: JumpKind,
        likely: bool,
    },
    /// An exception, when `cond` (or always): the call has updated
    /// coprocessor 0; go to `target`.
    Trap {
        cond: Option<Temp>,
        target: Temp,
    },
    /// `ERET`, which has no delay slot.
    Eret {
        target: Temp,
    },
    Illegal,
}

const fn sext16(x: u32) -> u32 {
    x as u16 as i16 as i32 as u32
}

const fn sext16_64(x: u32) -> u64 {
    x as u16 as i16 as i64 as u64
}

/// An address as a 64-bit register holds it in 32-bit mode.
const fn sext32(x: u32) -> u64 {
    x as i32 as i64 as u64
}

/// The whole of register `r`.
fn get(b: &mut Builder, r: u32) -> Temp {
    if r == 0 { b.konst64(0) } else { b.get(gpr(r)) }
}

/// The low 32 bits of register `r`.
fn get32(b: &mut Builder, r: u32) -> Temp {
    if r == 0 {
        b.konst(0)
    } else {
        let v = b.get(gpr(r));
        b.trunc(v)
    }
}

fn set(b: &mut Builder, r: u32, v: Temp) {
    if r != 0 {
        b.set(gpr(r), v);
    }
}

/// Set register `r` to the 32-bit `v`, sign-extended.
fn set32(b: &mut Builder, r: u32, v: Temp) {
    if r != 0 {
        let e = b.ext(v, true);
        b.set(gpr(r), e);
    }
}

/// Sign-extend the low `bits` of the 32-bit `v`.
fn sext(b: &mut Builder, v: Temp, bits: u32) -> Temp {
    let up = b.shl_k(v, 32 - bits);
    b.bin_k(BinOp::Sar, up, 32 - bits)
}

/// A 64-bit comparison, as a 32-bit 0 or 1.
fn cmp64(b: &mut Builder, op: BinOp, x: Temp, y: Temp) -> Temp {
    let c = b.bin64(op, x, y);
    b.trunc(c)
}

/// `op` on the 64-bit `x` and a constant.
fn bin64_k(b: &mut Builder, op: BinOp, x: Temp, k: u64) -> Temp {
    let y = b.konst64(k);
    b.bin64(op, x, y)
}

/// The 64-bit value `hi:lo` of two 32-bit halves.
fn join(b: &mut Builder, lo: Temp, hi: Temp) -> Temp {
    let lo = b.ext(lo, false);
    let hi = b.ext(hi, false);
    let hi = bin64_k(b, BinOp::Shl, hi, 32);
    b.bin64(BinOp::Or, hi, lo)
}

/// The two 32-bit halves of the 64-bit `v`, low first.
fn split(b: &mut Builder, v: Temp) -> (Temp, Temp) {
    let lo = b.trunc(v);
    let hi = bin64_k(b, BinOp::Shr, v, 32);
    let hi = b.trunc(hi);
    (lo, hi)
}

/// How far moved code is from where it was compiled ([`DELTA`]).
fn delta(b: &mut Builder) -> Temp {
    let d = b.get(DELTA);
    b.trunc(d)
}

/// The constant `k` in moved code, as where the code runs has it: `k`
/// plus [`DELTA`] when `moved`.
fn runtime(b: &mut Builder, k: u32, moved: bool) -> Temp {
    let v = b.konst(k);
    if moved {
        let d = delta(b);
        b.add(v, d)
    } else {
        v
    }
}

/// An address the CPU runs at, as moved code's own addresses have it.
fn compiled(b: &mut Builder, v: Temp) -> Temp {
    let d = delta(b);
    b.sub(v, d)
}

/// The immediate of an instruction that may be the low half of a moved
/// address (`lo`, [`Moved::Lo`]): sign-extended.
fn immediate(b: &mut Builder, imm: u32, lo: Option<u32>) -> Temp {
    match lo {
        Some(addr) => {
            let v = runtime(b, addr, true);
            sext(b, v, 16)
        }
        None => b.konst(sext16(imm)),
    }
}

/// The address `imm(rs)`; `lo` as [`immediate`].
fn address(b: &mut Builder, rs: u32, imm: u32, lo: Option<u32>) -> Temp {
    let base = get32(b, rs);
    if lo.is_none() {
        return b.add_k(base, sext16(imm));
    }
    let off = immediate(b, imm, lo);
    b.add(base, off)
}

/// Take exception `code` at `pc` (moved code's, if `moved`), giving the vector.
fn exception(b: &mut Builder, pc: u32, code: u32, moved: bool) -> Temp {
    let c = b.konst(code);
    let p = runtime(b, pc, moved);
    b.call(EXCEPTION, &[c, p])
}

/// A trap when `cond`.
fn trap_if(b: &mut Builder, pc: u32, cond: Temp, moved: bool) -> Flow {
    // The vector is only defined when the trap is taken, which is when it is used.
    let target = b.temp();
    b.begin_if(cond);
    let v = exception(b, pc, exc::TRAP, moved);
    b.assign(target, v);
    b.end_if();
    Flow::Trap {
        cond: Some(cond),
        target,
    }
}

/// How the words of moved code move ([`lift_moved`]), or `None` for code
/// lifted where it is.
type MovedBy<'a> = Option<&'a dyn Fn(u32) -> Moved>;

/// Emit one instruction's ops. Returns how it passes control on, and its
/// extra cycles. In moved code (`mv`), the instruction's own addresses
/// (branch targets, and moved jumps) are where it was compiled; addresses
/// that leave it (links, register jumps, exceptions) are where it runs.
fn ops(b: &mut Builder, pc: u32, w: u32, mv: MovedBy) -> (Flow, u32) {
    let moved = mv.is_some();
    let field = mv.map_or(Moved::Fixed, |f| f(pc));
    let lo = match field {
        Moved::Lo(addr) => Some(addr),
        _ => None,
    };
    let (flow, extra) = ops_in(b, pc, w, moved, field, lo);
    if !moved {
        return (flow, extra);
    }
    // Where an exception or `ERET` goes is where the CPU runs.
    let flow = match flow {
        Flow::Trap { cond, target } => Flow::Trap {
            cond,
            target: compiled(b, target),
        },
        Flow::Eret { target } => Flow::Eret {
            target: compiled(b, target),
        },
        f => f,
    };
    (flow, extra)
}

fn ops_in(
    b: &mut Builder,
    pc: u32,
    w: u32,
    moved: bool,
    field: Moved,
    lo: Option<u32>,
) -> (Flow, u32) {
    let op = w >> 26;
    let rs = (w >> 21) & 31;
    let rt = (w >> 16) & 31;
    let rd = (w >> 11) & 31;
    let sa = (w >> 6) & 31;
    let imm = w & 0xFFFF;
    let after = pc.wrapping_add(8);
    let branch_to = pc.wrapping_add(4).wrapping_add(sext16(imm) << 2);
    let mut extra = 0;
    let link = |b: &mut Builder, r: u32| {
        if r != 0 {
            if moved {
                let v = runtime(b, after, true);
                set32(b, r, v);
            } else {
                let v = b.konst64(sext32(after));
                b.set(gpr(r), v);
            }
        }
    };
    let flow = match op {
        0x00 => match w & 63 {
            // SLL, SRL: on the low word.
            0x00 | 0x02 => {
                let x = get32(b, rt);
                let v = b.bin_k(if w & 63 == 0 { BinOp::Shl } else { BinOp::Shr }, x, sa);
                set32(b, rd, v);
                Flow::Next
            }
            // SRA shifts the whole register, keeping the low word.
            0x03 => {
                let x = get(b, rt);
                let v = bin64_k(b, BinOp::Sar, x, sa as u64);
                let v = b.trunc(v);
                set32(b, rd, v);
                Flow::Next
            }
            0x04 | 0x06 => {
                let x = get32(b, rt);
                let n = get32(b, rs);
                let n = b.and_k(n, 31);
                let v = b.bin(if w & 63 == 4 { BinOp::Shl } else { BinOp::Shr }, x, n);
                set32(b, rd, v);
                Flow::Next
            }
            0x07 => {
                let x = get(b, rt);
                let n = get32(b, rs);
                let n = b.and_k(n, 31);
                let n = b.ext(n, false);
                let v = b.bin64(BinOp::Sar, x, n);
                let v = b.trunc(v);
                set32(b, rd, v);
                Flow::Next
            }
            0x08 | 0x09 => {
                let target = get32(b, rs);
                let target = if moved { compiled(b, target) } else { target };
                let is_link = w & 63 == 0x09;
                if is_link {
                    link(b, rd);
                }
                let kind = match (is_link, rs) {
                    (true, _) => JumpKind::Call { ret: after },
                    (false, 31) => JumpKind::Return,
                    (false, _) => JumpKind::Jump,
                };
                Flow::Jump {
                    cond: None,
                    target,
                    kind,
                    likely: false,
                }
            }
            0x0C => Flow::Trap {
                cond: None,
                target: exception(b, pc, exc::SYSCALL, moved),
            },
            0x0D => Flow::Trap {
                cond: None,
                target: exception(b, pc, exc::BREAK, moved),
            },
            // SYNC
            0x0F => Flow::Next,
            0x10 | 0x12 => {
                let v = b.get(if w & 63 == 0x10 { HI } else { LO });
                set(b, rd, v);
                Flow::Next
            }
            0x11 | 0x13 => {
                let v = get(b, rs);
                b.set(if w & 63 == 0x11 { HI } else { LO }, v);
                Flow::Next
            }
            // DSLLV, DSRLV, DSRAV
            0x14 | 0x16 | 0x17 => {
                let op = [BinOp::Shl, BinOp::Shl, BinOp::Shr, BinOp::Sar][(w & 3) as usize];
                let x = get(b, rt);
                let n = get32(b, rs);
                let n = b.and_k(n, 63);
                let n = b.ext(n, false);
                let v = b.bin64(op, x, n);
                set(b, rd, v);
                Flow::Next
            }
            // MULT, MULTU: the 64-bit product's halves, each sign-extended.
            0x18 | 0x19 => {
                let signed = w & 63 == 0x18;
                let x = get32(b, rs);
                let y = get32(b, rt);
                let x = b.ext(x, signed);
                let y = b.ext(y, signed);
                let p = b.bin64(BinOp::Mul, x, y);
                let (lo, hi) = split(b, p);
                let lo = b.ext(lo, true);
                let hi = b.ext(hi, true);
                b.set(LO, lo);
                b.set(HI, hi);
                extra = cost::MULT;
                Flow::Next
            }
            // DIV, DIVU
            0x1A | 0x1B => {
                let (q, r) = if w & 63 == 0x1A {
                    (BinOp::DivS, BinOp::RemS)
                } else {
                    (BinOp::DivU, BinOp::RemU)
                };
                let x = get32(b, rs);
                let y = get32(b, rt);
                let lo = b.bin(q, x, y);
                let hi = b.bin(r, x, y);
                let lo = b.ext(lo, true);
                let hi = b.ext(hi, true);
                b.set(LO, lo);
                b.set(HI, hi);
                extra = cost::DIV;
                Flow::Next
            }
            // DMULT, DMULTU
            0x1C | 0x1D => {
                let high = if w & 63 == 0x1C {
                    BinOp::MulHiS
                } else {
                    BinOp::MulHiU
                };
                let x = get(b, rs);
                let y = get(b, rt);
                let lo = b.bin64(BinOp::Mul, x, y);
                let hi = b.bin64(high, x, y);
                b.set(LO, lo);
                b.set(HI, hi);
                extra = cost::DMULT;
                Flow::Next
            }
            // DDIV, DDIVU
            0x1E | 0x1F => {
                let (q, r) = if w & 63 == 0x1E {
                    (BinOp::DivS, BinOp::RemS)
                } else {
                    (BinOp::DivU, BinOp::RemU)
                };
                let x = get(b, rs);
                let y = get(b, rt);
                let lo = b.bin64(q, x, y);
                let hi = b.bin64(r, x, y);
                b.set(LO, lo);
                b.set(HI, hi);
                extra = cost::DDIV;
                Flow::Next
            }
            // ADD, ADDU, SUB, SUBU: on the low words.
            0x20..=0x23 => {
                let x = get32(b, rs);
                let y = get32(b, rt);
                let v = b.bin(if w & 2 == 0 { BinOp::Add } else { BinOp::Sub }, x, y);
                set32(b, rd, v);
                Flow::Next
            }
            0x24..=0x27 | 0x2C..=0x2F => {
                let x = get(b, rs);
                let y = get(b, rt);
                let v = match w & 63 {
                    0x24 => b.bin64(BinOp::And, x, y),
                    0x25 => b.bin64(BinOp::Or, x, y),
                    0x26 => b.bin64(BinOp::Xor, x, y),
                    0x27 => {
                        let v = b.bin64(BinOp::Or, x, y);
                        bin64_k(b, BinOp::Xor, v, u64::MAX)
                    }
                    0x2C | 0x2D => b.bin64(BinOp::Add, x, y),
                    _ => b.bin64(BinOp::Sub, x, y),
                };
                set(b, rd, v);
                Flow::Next
            }
            0x2A | 0x2B => {
                let x = get(b, rs);
                let y = get(b, rt);
                let v = b.bin64(if w & 1 == 0 { BinOp::LtS } else { BinOp::LtU }, x, y);
                set(b, rd, v);
                Flow::Next
            }
            // TGE, TGEU, TLT, TLTU, TEQ, TNE
            0x30..=0x34 | 0x36 => {
                let x = get(b, rs);
                let y = get(b, rt);
                let cond = trap_cond(b, w & 7, x, y);
                trap_if(b, pc, cond, moved)
            }
            // DSLL, DSRL, DSRA and their 32 forms.
            0x38 | 0x3A | 0x3B | 0x3C | 0x3E | 0x3F => {
                let op = [BinOp::Shl, BinOp::Shl, BinOp::Shr, BinOp::Sar][(w & 3) as usize];
                let n = sa + if w & 4 != 0 { 32 } else { 0 };
                let x = get(b, rt);
                let v = bin64_k(b, op, x, n as u64);
                set(b, rd, v);
                Flow::Next
            }
            _ => Flow::Illegal,
        },
        0x01 => match rt {
            // BLTZ, BGEZ, BLTZL, BGEZL, and the same that link.
            0x00..=0x03 | 0x10..=0x13 => {
                let x = get(b, rs);
                let zero = b.konst64(0);
                let neg = cmp64(b, BinOp::LtS, x, zero);
                let cond = if rt & 1 != 0 { b.not1(neg) } else { neg };
                let is_link = rt & 0x10 != 0;
                if is_link {
                    // The link is written whether or not the branch is taken.
                    link(b, 31);
                }
                Flow::Jump {
                    cond: Some(cond),
                    target: b.konst(branch_to),
                    kind: if is_link {
                        JumpKind::Call { ret: after }
                    } else {
                        JumpKind::Jump
                    },
                    likely: rt & 2 != 0,
                }
            }
            // TGEI, TGEIU, TLTI, TLTIU, TEQI, TNEI
            0x08..=0x0C | 0x0E => {
                let x = get(b, rs);
                let y = b.konst64(sext16_64(imm));
                let cond = trap_cond(b, rt & 7, x, y);
                trap_if(b, pc, cond, moved)
            }
            _ => Flow::Illegal,
        },
        0x02 | 0x03 => {
            let target = (pc.wrapping_add(4) & 0xF000_0000) | ((w & 0x03FF_FFFF) << 2);
            let is_link = op == 0x03;
            if is_link {
                link(b, 31);
            }
            // A jump to somewhere else the code was compiled with is where it runs.
            let target = if moved && !matches!(field, Moved::Jump) {
                let t = b.konst(target);
                compiled(b, t)
            } else {
                b.konst(target)
            };
            Flow::Jump {
                cond: None,
                target,
                kind: if is_link {
                    JumpKind::Call { ret: after }
                } else {
                    JumpKind::Jump
                },
                likely: false,
            }
        }
        // BEQ, BNE, BLEZ, BGTZ and their likely forms.
        0x04..=0x07 | 0x14..=0x17 => {
            let likely = op & 0x10 != 0;
            let x = get(b, rs);
            if op & 3 == 0 && rs == rt && !likely {
                // `beq x, x` is an unconditional branch (`b`).
                return (
                    Flow::Jump {
                        cond: None,
                        target: b.konst(branch_to),
                        kind: JumpKind::Jump,
                        likely: false,
                    },
                    0,
                );
            }
            let cond = match op & 3 {
                0 | 1 => {
                    let y = get(b, rt);
                    let eq = cmp64(b, BinOp::Eq, x, y);
                    if op & 1 == 0 { eq } else { b.not1(eq) }
                }
                _ => {
                    let zero = b.konst64(0);
                    let gt = cmp64(b, BinOp::LtS, zero, x);
                    if op & 1 != 0 { gt } else { b.not1(gt) }
                }
            };
            Flow::Jump {
                cond: Some(cond),
                target: b.konst(branch_to),
                kind: JumpKind::Jump,
                likely,
            }
        }
        // ADDI, ADDIU
        0x08 | 0x09 => {
            let x = get32(b, rs);
            let v = if lo.is_some() {
                let k = immediate(b, imm, lo);
                b.add(x, k)
            } else {
                b.add_k(x, sext16(imm))
            };
            set32(b, rt, v);
            Flow::Next
        }
        // SLTI, SLTIU: against the immediate sign-extended to 64 bits.
        0x0A | 0x0B => {
            let x = get(b, rs);
            let y = b.konst64(sext16_64(imm));
            let v = b.bin64(if op == 0x0A { BinOp::LtS } else { BinOp::LtU }, x, y);
            set(b, rt, v);
            Flow::Next
        }
        0x0C..=0x0E => {
            let x = get(b, rs);
            let op = [BinOp::And, BinOp::Or, BinOp::Xor][(op - 0x0C) as usize];
            let v = bin64_k(b, op, x, imm as u64);
            set(b, rt, v);
            Flow::Next
        }
        0x0F => {
            if let Moved::Hi(addr) = field {
                // The high half of the moved address, rounded for its low
                // half's sign.
                let v = runtime(b, addr.wrapping_add(0x8000), true);
                let v = b.and_k(v, 0xFFFF_0000);
                set32(b, rt, v);
                return (Flow::Next, 0);
            }
            let v = b.konst64(sext32(imm << 16));
            set(b, rt, v);
            Flow::Next
        }
        0x10 => cop0(b, w, rs, rt, rd),
        0x11 => {
            extra = cost::fpu(w);
            cop1(b, w, rs, rt, rd, branch_to)
        }
        // There is no coprocessor 2 (and its usable bit is never set).
        0x12 => Flow::Next,
        // DADDI, DADDIU
        0x18 | 0x19 => {
            let x = get(b, rs);
            let v = bin64_k(b, BinOp::Add, x, sext16_64(imm));
            set(b, rt, v);
            Flow::Next
        }
        // LDL, LDR
        0x1A | 0x1B => {
            let a = address(b, rs, imm, lo);
            let aligned = b.and_k(a, !7);
            let data = b.load_sized(aligned, Size::Dword);
            let low = b.and_k(a, 7);
            let sh = b.shl_k(low, 3);
            let old = get(b, rt);
            let ones = b.konst64(u64::MAX);
            let v = if op == 0x1A {
                // rt = rt & !(!0 << sh) | data << sh
                let sh = b.ext(sh, false);
                let mask = b.bin64(BinOp::Shl, ones, sh);
                let new = b.bin64(BinOp::Shl, data, sh);
                merge64(b, old, mask, new)
            } else {
                // rt = rt & !(!0 >> (56 - sh)) | data >> (56 - sh)
                let k = b.konst(56);
                let n = b.sub(k, sh);
                let n = b.ext(n, false);
                let mask = b.bin64(BinOp::Shr, ones, n);
                let new = b.bin64(BinOp::Shr, data, n);
                merge64(b, old, mask, new)
            };
            set(b, rt, v);
            Flow::Next
        }
        0x20 | 0x21 | 0x23 | 0x24 | 0x25 | 0x27 | 0x37 => {
            let a = address(b, rs, imm, lo);
            let size = match op {
                0x20 | 0x24 => Size::Byte,
                0x21 | 0x25 => Size::Half,
                0x37 => Size::Dword,
                _ => Size::Word,
            };
            let v = b.load_sized(a, size);
            match op {
                0x20 => {
                    let v = sext(b, v, 8);
                    set32(b, rt, v);
                }
                0x21 => {
                    let v = sext(b, v, 16);
                    set32(b, rt, v);
                }
                0x23 => set32(b, rt, v),
                0x37 => set(b, rt, v),
                _ => {
                    let v = b.ext(v, false);
                    set(b, rt, v);
                }
            }
            Flow::Next
        }
        // LWL, LWR: merge part of the aligned word into the low word of `rt`.
        0x22 | 0x26 => {
            let a = address(b, rs, imm, lo);
            let aligned = b.and_k(a, !3);
            let data = b.load_sized(aligned, Size::Word);
            let low = b.and_k(a, 3);
            let sh = b.shl_k(low, 3);
            let old = get32(b, rt);
            let ones = b.konst(u32::MAX);
            let v = if op == 0x22 {
                // rt = rt & !(!0 << sh) | data << sh
                let mask = b.bin(BinOp::Shl, ones, sh);
                let new = b.bin(BinOp::Shl, data, sh);
                merge(b, old, mask, new)
            } else {
                // rt = rt & !(!0 >> (24 - sh)) | data >> (24 - sh)
                let k = b.konst(24);
                let n = b.sub(k, sh);
                let mask = b.bin(BinOp::Shr, ones, n);
                let new = b.bin(BinOp::Shr, data, n);
                merge(b, old, mask, new)
            };
            set32(b, rt, v);
            Flow::Next
        }
        0x28 | 0x29 | 0x2B | 0x3F => {
            let a = address(b, rs, imm, lo);
            let (v, size) = match op {
                0x28 => (get32(b, rt), Size::Byte),
                0x29 => (get32(b, rt), Size::Half),
                0x2B => (get32(b, rt), Size::Word),
                _ => (get(b, rt), Size::Dword),
            };
            b.store_sized(a, v, size);
            Flow::Next
        }
        // SWL, SWR: merge part of `rt`'s low word into the aligned word.
        0x2A | 0x2E => {
            let a = address(b, rs, imm, lo);
            let aligned = b.and_k(a, !3);
            let data = b.load_sized(aligned, Size::Word);
            let low = b.and_k(a, 3);
            let sh = b.shl_k(low, 3);
            let r = get32(b, rt);
            let ones = b.konst(u32::MAX);
            let v = if op == 0x2A {
                // data & !(!0 >> sh) | rt >> sh
                let mask = b.bin(BinOp::Shr, ones, sh);
                let new = b.bin(BinOp::Shr, r, sh);
                merge(b, data, mask, new)
            } else {
                // data & !(!0 << (24 - sh)) | rt << (24 - sh)
                let k = b.konst(24);
                let n = b.sub(k, sh);
                let mask = b.bin(BinOp::Shl, ones, n);
                let new = b.bin(BinOp::Shl, r, n);
                merge(b, data, mask, new)
            };
            b.store_sized(aligned, v, Size::Word);
            Flow::Next
        }
        // SDL, SDR
        0x2C | 0x2D => {
            let a = address(b, rs, imm, lo);
            let aligned = b.and_k(a, !7);
            let data = b.load_sized(aligned, Size::Dword);
            let low = b.and_k(a, 7);
            let sh = b.shl_k(low, 3);
            let r = get(b, rt);
            let ones = b.konst64(u64::MAX);
            let v = if op == 0x2C {
                let sh = b.ext(sh, false);
                let mask = b.bin64(BinOp::Shr, ones, sh);
                let new = b.bin64(BinOp::Shr, r, sh);
                merge64(b, data, mask, new)
            } else {
                let k = b.konst(56);
                let n = b.sub(k, sh);
                let n = b.ext(n, false);
                let mask = b.bin64(BinOp::Shl, ones, n);
                let new = b.bin64(BinOp::Shl, r, n);
                merge64(b, data, mask, new)
            };
            b.store_sized(aligned, v, Size::Dword);
            Flow::Next
        }
        // CACHE
        0x2F => Flow::Next,
        // LL, LLD: load, and remember the link.
        0x30 | 0x34 => {
            let a = address(b, rs, imm, lo);
            if op == 0x30 {
                let v = b.load_sized(a, Size::Word);
                set32(b, rt, v);
            } else {
                let v = b.load_sized(a, Size::Dword);
                set(b, rt, v);
            }
            b.set_const(LLBIT, 1);
            let n = b.konst(cop0::LL_ADDR);
            let p = b.and_k(a, 0x1FFF_FFFF);
            let p = b.shr_k(p, 4);
            let zero = b.konst(0);
            b.call(COP0_WRITE, &[n, p, zero]);
            Flow::Next
        }
        // SC, SCD: store while the link holds; `rt` says whether it did.
        0x38 | 0x3C => {
            let a = address(b, rs, imm, lo);
            let (v, size) = if op == 0x38 {
                (get32(b, rt), Size::Word)
            } else {
                (get(b, rt), Size::Dword)
            };
            let ok = b.get(LLBIT);
            b.begin_if(ok);
            b.store_sized(a, v, size);
            b.end_if();
            let ok = b.ext(ok, false);
            set(b, rt, ok);
            Flow::Next
        }
        // LWC1, LDC1, SWC1, SDC1
        0x31 => {
            let a = address(b, rs, imm, lo);
            let v = b.load_sized(a, Size::Word);
            let n = b.konst(rt);
            b.call(FPU_WRITE, &[n, v]);
            Flow::Next
        }
        0x35 => {
            let a = address(b, rs, imm, lo);
            let v = b.load_sized(a, Size::Dword);
            let (lo, hi) = split(b, v);
            let n = b.konst(rt);
            b.call(FPU_WRITE64, &[n, lo, hi]);
            Flow::Next
        }
        0x39 => {
            let a = address(b, rs, imm, lo);
            let n = b.konst(rt);
            let v = b.call(FPU_READ, &[n]);
            b.store_sized(a, v, Size::Word);
            Flow::Next
        }
        0x3D => {
            let a = address(b, rs, imm, lo);
            let n = b.konst(rt);
            let lo = b.call(FPU_READ, &[n]);
            let hi = b.call(FPU_READ_HI, &[n]);
            let v = join(b, lo, hi);
            b.store_sized(a, v, Size::Dword);
            Flow::Next
        }
        // Loads and stores of coprocessor 2, which isn't there.
        0x32 | 0x36 | 0x3A | 0x3E => Flow::Next,
        _ => Flow::Illegal,
    };
    (flow, extra)
}

/// `old & !mask | new`, on words.
fn merge(b: &mut Builder, old: Temp, mask: Temp, new: Temp) -> Temp {
    let keep = b.bin_k(BinOp::Xor, mask, u32::MAX);
    let keep = b.and(old, keep);
    b.or(keep, new)
}

/// `old & !mask | new`, on doublewords.
fn merge64(b: &mut Builder, old: Temp, mask: Temp, new: Temp) -> Temp {
    let keep = bin64_k(b, BinOp::Xor, mask, u64::MAX);
    let keep = b.bin64(BinOp::And, old, keep);
    b.bin64(BinOp::Or, keep, new)
}

/// The condition of trap number `n` (0 to 6: GE, GEU, LT, LTU, EQ, -, NE).
fn trap_cond(b: &mut Builder, n: u32, x: Temp, y: Temp) -> Temp {
    match n {
        0 => {
            let lt = cmp64(b, BinOp::LtS, x, y);
            b.not1(lt)
        }
        1 => {
            let lt = cmp64(b, BinOp::LtU, x, y);
            b.not1(lt)
        }
        2 => cmp64(b, BinOp::LtS, x, y),
        3 => cmp64(b, BinOp::LtU, x, y),
        4 => cmp64(b, BinOp::Eq, x, y),
        _ => {
            let eq = cmp64(b, BinOp::Eq, x, y);
            b.not1(eq)
        }
    }
}

fn cop0(b: &mut Builder, w: u32, rs: u32, rt: u32, rd: u32) -> Flow {
    if rs & 0x10 != 0 {
        return match w & 63 {
            0x01 | 0x02 | 0x06 | 0x08 => {
                let cmd = match w & 63 {
                    0x01 => tlb::READ,
                    0x02 => tlb::WRITE_INDEXED,
                    0x06 => tlb::WRITE_RANDOM,
                    _ => tlb::PROBE,
                };
                let k = b.konst(cmd);
                b.call(TLB, &[k]);
                Flow::Next
            }
            0x18 => {
                b.set_const(LLBIT, 0);
                Flow::Eret {
                    target: b.call(ERET, &[]),
                }
            }
            _ => Flow::Illegal,
        };
    }
    let n = b.konst(rd);
    match rs {
        // MFC0: the low word, sign-extended.
        0x00 => {
            let v = b.call(COP0_READ, &[n]);
            set32(b, rt, v);
            Flow::Next
        }
        // DMFC0
        0x01 => {
            let lo = b.call(COP0_READ, &[n]);
            let hi = b.call(COP0_READ_HI, &[n]);
            let v = join(b, lo, hi);
            set(b, rt, v);
            Flow::Next
        }
        // MTC0: the low word, sign-extended.
        0x04 => {
            let v = get32(b, rt);
            let hi = b.bin_k(BinOp::Sar, v, 31);
            b.call(COP0_WRITE, &[n, v, hi]);
            Flow::Next
        }
        // DMTC0
        0x05 => {
            let v = get(b, rt);
            let (lo, hi) = split(b, v);
            b.call(COP0_WRITE, &[n, lo, hi]);
            Flow::Next
        }
        _ => Flow::Illegal,
    }
}

fn cop1(b: &mut Builder, w: u32, rs: u32, rt: u32, fs: u32, branch_to: u32) -> Flow {
    let n = b.konst(fs);
    match rs {
        // MFC1, CFC1
        0x00 | 0x02 => {
            let f = if rs == 0 { FPU_READ } else { FPU_READ_CONTROL };
            let v = b.call(f, &[n]);
            set32(b, rt, v);
            Flow::Next
        }
        // DMFC1
        0x01 => {
            let lo = b.call(FPU_READ, &[n]);
            let hi = b.call(FPU_READ_HI, &[n]);
            let v = join(b, lo, hi);
            set(b, rt, v);
            Flow::Next
        }
        // MTC1, CTC1
        0x04 | 0x06 => {
            let v = get32(b, rt);
            let f = if rs == 4 {
                FPU_WRITE
            } else {
                FPU_WRITE_CONTROL
            };
            b.call(f, &[n, v]);
            Flow::Next
        }
        // DMTC1
        0x05 => {
            let v = get(b, rt);
            let (lo, hi) = split(b, v);
            b.call(FPU_WRITE64, &[n, lo, hi]);
            Flow::Next
        }
        // BC1F, BC1T, BC1FL, BC1TL
        0x08 => {
            let c = b.call(FPU_CONDITION, &[]);
            let cond = if rt & 1 != 0 { c } else { b.not1(c) };
            Flow::Jump {
                cond: Some(cond),
                target: b.konst(branch_to),
                kind: JumpKind::Jump,
                likely: rt & 2 != 0,
            }
        }
        // S, D, W and L formats.
        0x10 | 0x11 | 0x14 | 0x15 => {
            let k = b.konst(w);
            b.call(FPU_OP, &[k]);
            Flow::Next
        }
        _ => Flow::Illegal,
    }
}

/// Lift the instruction at `addr`, with its delay slot if it has one.
pub fn lift(addr: u32, fetch: &mut dyn FnMut(u32) -> u8) -> Inst {
    lift_with(addr, fetch, None)
}

/// Lift the instruction at `addr` of code compiled to run wherever it is
/// found moved to: its words move as `field` says, and it runs with
/// [`DELTA`] holding how far it moved. Its own addresses stay those it
/// was compiled at: a region of it runs at `pc - DELTA`.
pub fn lift_moved(
    addr: u32,
    fetch: &mut dyn FnMut(u32) -> u8,
    field: &dyn Fn(u32) -> Moved,
) -> Inst {
    lift_with(addr, fetch, Some(field))
}

fn lift_with(addr: u32, fetch: &mut dyn FnMut(u32) -> u8, mv: MovedBy) -> Inst {
    let w = word(fetch, addr);
    let mut b = Builder::new();
    let (flow, extra) = ops(&mut b, addr, w, mv);
    let text = decode_asm(addr, w);
    // The exception handler returns after the instruction, as from a call.
    let trap_kind = JumpKind::Call { ret: addr + 4 };
    match flow {
        Flow::Next => b.finish(addr, 4, 1 + extra, text, Exit::Next),
        Flow::Trap { cond: None, target } => b.finish(
            addr,
            4,
            1,
            text,
            Exit::Jump {
                target,
                kind: trap_kind,
            },
        ),
        Flow::Trap {
            cond: Some(cond),
            target,
        } => b.finish(
            addr,
            4,
            1,
            text,
            Exit::Branch {
                cond,
                target,
                kind: trap_kind,
                taken_cycles: 0,
            },
        ),
        Flow::Eret { target } => b.finish(
            addr,
            4,
            1,
            text,
            Exit::Jump {
                target,
                kind: JumpKind::ReturnFromInterrupt,
            },
        ),
        Flow::Illegal => b.finish(addr, 4, 1, text, Exit::Illegal),
        Flow::Jump {
            cond,
            target,
            kind,
            likely,
        } => {
            let slot = addr.wrapping_add(4);
            let d = word(fetch, slot);
            if let (true, Some(c)) = (likely, cond) {
                b.begin_if(c);
            }
            let (dflow, dextra) = ops(&mut b, slot, d, mv);
            if likely {
                b.end_if();
            }
            let text = format!("{text}; {}", decode_asm(slot, d));
            match dflow {
                // A jump in a delay slot is not followed.
                Flow::Next | Flow::Jump { .. } => {}
                // An exception in a delay slot is not supported.
                Flow::Trap { .. } | Flow::Eret { .. } | Flow::Illegal => {
                    return Builder::new().finish(addr, 8, 2, text, Exit::Illegal);
                }
            }
            let exit = match cond {
                Some(cond) => Exit::Branch {
                    cond,
                    target,
                    kind,
                    taken_cycles: 0,
                },
                None => Exit::Jump { target, kind },
            };
            b.finish(addr, 8, 2 + extra + dextra, text, exit)
        }
    }
}
