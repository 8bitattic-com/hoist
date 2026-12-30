//! Lifting VR4300 instructions to IR.

use crate::*;
use hoist_ir::{BinOp, Builder, Exit, Inst, JumpKind, Size, Temp};
use hoist_isa_mips::{
    Fields, Flow, ILLEGAL, NEXT, branch_target, exit, jump_kind, jump_target, register_jump_kind,
    set, sext, sext16,
};

/// Whether the branch `w` is a "likely" one: its delay slot runs only when
/// it is taken.
const fn likely(w: u32) -> bool {
    let Fields { op, rt, .. } = Fields::of(w);
    matches!(op, 0x14..=0x17) || matches!(op, 0x01 | 0x11) && rt & 2 != 0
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

/// Set register `r` to the 32-bit `v`, sign-extended.
fn set32(b: &mut Builder, r: u32, v: Temp) {
    if r != 0 {
        let e = b.ext(v, true);
        b.set(gpr(r), e);
    }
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

/// The constant `k` of moved code, as where the code runs has it.
fn runtime(b: &mut Builder, k: u32) -> Temp {
    let v = b.konst(k);
    let d = delta(b);
    b.add(v, d)
}

/// An address the CPU runs at, as moved code's own addresses have it.
fn compiled(b: &mut Builder, v: Temp, moved: Option<Moved>) -> Temp {
    if moved.is_none() {
        return v;
    }
    let d = delta(b);
    b.sub(v, d)
}

/// The immediate of an instruction that may be the low half of a moved
/// address, sign-extended.
fn immediate(b: &mut Builder, imm: u32, moved: Option<Moved>) -> Temp {
    match moved {
        Some(Moved::Lo(addr)) => {
            let v = runtime(b, addr);
            sext(b, v, 16)
        }
        _ => b.konst(sext16(imm)),
    }
}

/// The address `imm(rs)`; `imm` as [`immediate`].
fn address(b: &mut Builder, rs: u32, imm: u32, moved: Option<Moved>) -> Temp {
    let base = get32(b, rs);
    let off = immediate(b, imm, moved);
    b.add(base, off)
}

/// Take exception `code` at `pc`, giving the vector.
fn exception(b: &mut Builder, pc: u32, code: u32, moved: Option<Moved>) -> Temp {
    let c = b.konst(code);
    let p = match moved {
        Some(_) => runtime(b, pc),
        None => b.konst(pc),
    };
    b.call(EXCEPTION, &[c, p])
}

/// Go to an exception's vector, when `cond` or always. The handler returns
/// after the instruction at `pc`, as from a call.
fn trap(b: &mut Builder, pc: u32, cond: Option<Temp>, vector: Temp, moved: Option<Moved>) -> Flow {
    let target = compiled(b, vector, moved);
    let ret = pc.wrapping_add(4);
    Flow::Now(exit(cond, target, JumpKind::Call { ret }))
}

/// A trap when `cond`.
fn trap_if(b: &mut Builder, pc: u32, cond: Temp, moved: Option<Moved>) -> Flow {
    // The vector is only defined when the trap is taken, which is when it is used.
    let vector = b.temp();
    b.begin_if(cond);
    let v = exception(b, pc, exc::TRAP, moved);
    b.assign(vector, v);
    b.end_if();
    trap(b, pc, Some(cond), vector, moved)
}

/// Emit one instruction's ops. Returns how it passes control on, and its
/// extra cycles. `moved` says how the word moves in moved code
/// ([`lift_moved`]), and is `None` for code lifted where it is. In moved
/// code, the instruction's own addresses (branch targets, and moved jumps)
/// are where it was compiled; addresses that leave it (links, register
/// jumps, exceptions) are where it runs.
fn ops(b: &mut Builder, pc: u32, w: u32, moved: Option<Moved>) -> (Flow, u32) {
    let Fields {
        op,
        rs,
        rt,
        rd,
        sa,
        imm,
    } = Fields::of(w);
    let after = pc.wrapping_add(8);
    let branch_to = branch_target(pc, w);
    let mut extra = 0;
    let link = |b: &mut Builder, r: u32| {
        if r != 0 {
            if moved.is_some() {
                let v = runtime(b, after);
                set32(b, r, v);
            } else {
                let v = b.konst64(sext32(after));
                b.set(gpr(r), v);
            }
        }
    };
    match op {
        0x00 => match w & 63 {
            // SLL, SRL: on the low word.
            0x00 | 0x02 => {
                let x = get32(b, rt);
                let v = b.bin_k(if w & 63 == 0 { BinOp::Shl } else { BinOp::Shr }, x, sa);
                set32(b, rd, v);
            }
            // SRA shifts the whole register, keeping the low word.
            0x03 => {
                let x = get(b, rt);
                let v = bin64_k(b, BinOp::Sar, x, sa as u64);
                let v = b.trunc(v);
                set32(b, rd, v);
            }
            0x04 | 0x06 => {
                let x = get32(b, rt);
                let n = get32(b, rs);
                let n = b.and_k(n, 31);
                let v = b.bin(if w & 63 == 4 { BinOp::Shl } else { BinOp::Shr }, x, n);
                set32(b, rd, v);
            }
            0x07 => {
                let x = get(b, rt);
                let n = get32(b, rs);
                let n = b.and_k(n, 31);
                let n = b.ext(n, false);
                let v = b.bin64(BinOp::Sar, x, n);
                let v = b.trunc(v);
                set32(b, rd, v);
            }
            0x08 | 0x09 => {
                let target = get32(b, rs);
                let target = compiled(b, target, moved);
                let is_link = w & 63 == 0x09;
                if is_link {
                    link(b, rd);
                }
                let kind = register_jump_kind(is_link, rs, after);
                return (Flow::Delayed(exit(None, target, kind)), 0);
            }
            0x0C | 0x0D => {
                let code = if w & 63 == 0x0C {
                    exc::SYSCALL
                } else {
                    exc::BREAK
                };
                let vector = exception(b, pc, code, moved);
                return (trap(b, pc, None, vector, moved), 0);
            }
            // SYNC
            0x0F => {}
            0x10 | 0x12 => {
                let v = b.get(if w & 63 == 0x10 { HI } else { LO });
                set(b, rd, v);
            }
            0x11 | 0x13 => {
                let v = get(b, rs);
                b.set(if w & 63 == 0x11 { HI } else { LO }, v);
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
            }
            // ADD, ADDU, SUB, SUBU: on the low words.
            0x20..=0x23 => {
                let x = get32(b, rs);
                let y = get32(b, rt);
                let v = b.bin(if w & 2 == 0 { BinOp::Add } else { BinOp::Sub }, x, y);
                set32(b, rd, v);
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
            }
            0x2A | 0x2B => {
                let x = get(b, rs);
                let y = get(b, rt);
                let v = b.bin64(if w & 1 == 0 { BinOp::LtS } else { BinOp::LtU }, x, y);
                set(b, rd, v);
            }
            // TGE, TGEU, TLT, TLTU, TEQ, TNE
            0x30..=0x34 | 0x36 => {
                let x = get(b, rs);
                let y = get(b, rt);
                let cond = trap_cond(b, w & 7, x, y);
                return (trap_if(b, pc, cond, moved), 0);
            }
            // DSLL, DSRL, DSRA and their 32 forms.
            0x38 | 0x3A | 0x3B | 0x3C | 0x3E | 0x3F => {
                let op = [BinOp::Shl, BinOp::Shl, BinOp::Shr, BinOp::Sar][(w & 3) as usize];
                let n = sa + if w & 4 != 0 { 32 } else { 0 };
                let x = get(b, rt);
                let v = bin64_k(b, op, x, n as u64);
                set(b, rd, v);
            }
            _ => return (ILLEGAL, 0),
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
                let target = b.konst(branch_to);
                let kind = jump_kind(is_link, after);
                return (Flow::Delayed(exit(Some(cond), target, kind)), 0);
            }
            // TGEI, TGEIU, TLTI, TLTIU, TEQI, TNEI
            0x08..=0x0C | 0x0E => {
                let x = get(b, rs);
                let y = b.konst64(sext16_64(imm));
                let cond = trap_cond(b, rt & 7, x, y);
                return (trap_if(b, pc, cond, moved), 0);
            }
            _ => return (ILLEGAL, 0),
        },
        0x02 | 0x03 => {
            let is_link = op == 0x03;
            if is_link {
                link(b, 31);
            }
            let target = b.konst(jump_target(pc, w));
            // A jump to somewhere else the code was compiled with is where it runs.
            let target = match moved {
                Some(Moved::Jump) => target,
                _ => compiled(b, target, moved),
            };
            let kind = jump_kind(is_link, after);
            return (Flow::Delayed(exit(None, target, kind)), 0);
        }
        // BEQ, BNE, BLEZ, BGTZ and their likely forms.
        0x04..=0x07 | 0x14..=0x17 => {
            let x = get(b, rs);
            let cond = match op & 3 {
                // `beq x, x` is an unconditional branch (`b`).
                0 if rs == rt && !likely(w) => None,
                0 | 1 => {
                    let y = get(b, rt);
                    let eq = cmp64(b, BinOp::Eq, x, y);
                    Some(if op & 1 == 0 { eq } else { b.not1(eq) })
                }
                _ => {
                    let zero = b.konst64(0);
                    let gt = cmp64(b, BinOp::LtS, zero, x);
                    Some(if op & 1 != 0 { gt } else { b.not1(gt) })
                }
            };
            let target = b.konst(branch_to);
            return (Flow::Delayed(exit(cond, target, JumpKind::Jump)), 0);
        }
        // ADDI, ADDIU
        0x08 | 0x09 => {
            let x = get32(b, rs);
            let k = immediate(b, imm, moved);
            let v = b.add(x, k);
            set32(b, rt, v);
        }
        // SLTI, SLTIU: against the immediate sign-extended to 64 bits.
        0x0A | 0x0B => {
            let x = get(b, rs);
            let y = b.konst64(sext16_64(imm));
            let v = b.bin64(if op == 0x0A { BinOp::LtS } else { BinOp::LtU }, x, y);
            set(b, rt, v);
        }
        0x0C..=0x0E => {
            let x = get(b, rs);
            let op = [BinOp::And, BinOp::Or, BinOp::Xor][(op - 0x0C) as usize];
            let v = bin64_k(b, op, x, imm as u64);
            set(b, rt, v);
        }
        0x0F => {
            if let Some(Moved::Hi(addr)) = moved {
                // The high half of the moved address, rounded for its low
                // half's sign.
                let v = runtime(b, addr.wrapping_add(0x8000));
                let v = b.and_k(v, 0xFFFF_0000);
                set32(b, rt, v);
            } else {
                let v = b.konst64(sext32(imm << 16));
                set(b, rt, v);
            }
        }
        0x10 => return (cop0(b, w, moved), 0),
        0x11 => {
            return match cop1(b, w, branch_to) {
                NEXT => (NEXT, cost::fpu(w)),
                flow => (flow, 0),
            };
        }
        // There is no coprocessor 2 (and its usable bit is never set).
        0x12 => {}
        // DADDI, DADDIU
        0x18 | 0x19 => {
            let x = get(b, rs);
            let v = bin64_k(b, BinOp::Add, x, sext16_64(imm));
            set(b, rt, v);
        }
        // LDL, LDR
        0x1A | 0x1B => {
            let a = address(b, rs, imm, moved);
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
        }
        0x20 | 0x21 | 0x23 | 0x24 | 0x25 | 0x27 | 0x37 => {
            let a = address(b, rs, imm, moved);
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
        }
        // LWL, LWR: merge part of the aligned word into the low word of `rt`.
        0x22 | 0x26 => {
            let a = address(b, rs, imm, moved);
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
        }
        0x28 | 0x29 | 0x2B | 0x3F => {
            let a = address(b, rs, imm, moved);
            let (v, size) = match op {
                0x28 => (get32(b, rt), Size::Byte),
                0x29 => (get32(b, rt), Size::Half),
                0x2B => (get32(b, rt), Size::Word),
                _ => (get(b, rt), Size::Dword),
            };
            b.store_sized(a, v, size);
        }
        // SWL, SWR: merge part of `rt`'s low word into the aligned word.
        0x2A | 0x2E => {
            let a = address(b, rs, imm, moved);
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
        }
        // SDL, SDR
        0x2C | 0x2D => {
            let a = address(b, rs, imm, moved);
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
        }
        // CACHE
        0x2F => {}
        // LL, LLD: load, and remember the link.
        0x30 | 0x34 => {
            let a = address(b, rs, imm, moved);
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
        }
        // SC, SCD: store while the link holds; `rt` says whether it did.
        0x38 | 0x3C => {
            let a = address(b, rs, imm, moved);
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
        }
        // LWC1, LDC1, SWC1, SDC1
        0x31 => {
            let a = address(b, rs, imm, moved);
            let v = b.load_sized(a, Size::Word);
            let n = b.konst(rt);
            b.call(FPU_WRITE, &[n, v]);
        }
        0x35 => {
            let a = address(b, rs, imm, moved);
            let v = b.load_sized(a, Size::Dword);
            let (lo, hi) = split(b, v);
            let n = b.konst(rt);
            b.call(FPU_WRITE64, &[n, lo, hi]);
        }
        0x39 => {
            let a = address(b, rs, imm, moved);
            let n = b.konst(rt);
            let v = b.call(FPU_READ, &[n]);
            b.store_sized(a, v, Size::Word);
        }
        0x3D => {
            let a = address(b, rs, imm, moved);
            let n = b.konst(rt);
            let lo = b.call(FPU_READ, &[n]);
            let hi = b.call(FPU_READ_HI, &[n]);
            let v = join(b, lo, hi);
            b.store_sized(a, v, Size::Dword);
        }
        // Loads and stores of coprocessor 2, which isn't there.
        0x32 | 0x36 | 0x3A | 0x3E => {}
        _ => return (ILLEGAL, 0),
    }
    (NEXT, extra)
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

fn cop0(b: &mut Builder, w: u32, moved: Option<Moved>) -> Flow {
    let Fields { rs, rt, rd, .. } = Fields::of(w);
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
                NEXT
            }
            0x18 => {
                b.set_const(LLBIT, 0);
                let target = b.call(ERET, &[]);
                let target = compiled(b, target, moved);
                Flow::Now(exit(None, target, JumpKind::ReturnFromInterrupt))
            }
            _ => ILLEGAL,
        };
    }
    let n = b.konst(rd);
    match rs {
        // MFC0: the low word, sign-extended.
        0x00 => {
            let v = b.call(COP0_READ, &[n]);
            set32(b, rt, v);
        }
        // DMFC0
        0x01 => {
            let lo = b.call(COP0_READ, &[n]);
            let hi = b.call(COP0_READ_HI, &[n]);
            let v = join(b, lo, hi);
            set(b, rt, v);
        }
        // MTC0: the low word, sign-extended.
        0x04 => {
            let v = get32(b, rt);
            let hi = b.bin_k(BinOp::Sar, v, 31);
            b.call(COP0_WRITE, &[n, v, hi]);
        }
        // DMTC0
        0x05 => {
            let v = get(b, rt);
            let (lo, hi) = split(b, v);
            b.call(COP0_WRITE, &[n, lo, hi]);
        }
        _ => return ILLEGAL,
    }
    NEXT
}

fn cop1(b: &mut Builder, w: u32, branch_to: u32) -> Flow {
    let Fields { rs, rt, rd: fs, .. } = Fields::of(w);
    let n = b.konst(fs);
    match rs {
        // MFC1, CFC1
        0x00 | 0x02 => {
            let f = if rs == 0 { FPU_READ } else { FPU_READ_CONTROL };
            let v = b.call(f, &[n]);
            set32(b, rt, v);
        }
        // DMFC1
        0x01 => {
            let lo = b.call(FPU_READ, &[n]);
            let hi = b.call(FPU_READ_HI, &[n]);
            let v = join(b, lo, hi);
            set(b, rt, v);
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
        }
        // DMTC1
        0x05 => {
            let v = get(b, rt);
            let (lo, hi) = split(b, v);
            b.call(FPU_WRITE64, &[n, lo, hi]);
        }
        // BC1F, BC1T, BC1FL, BC1TL
        0x08 => {
            let c = b.call(FPU_CONDITION, &[]);
            let cond = if rt & 1 != 0 { c } else { b.not1(c) };
            let target = b.konst(branch_to);
            return Flow::Delayed(exit(Some(cond), target, JumpKind::Jump));
        }
        // S, D, W and L formats.
        0x10 | 0x11 | 0x14 | 0x15 => {
            let k = b.konst(w);
            b.call(FPU_OP, &[k]);
        }
        _ => return ILLEGAL,
    }
    NEXT
}

/// Lift the instruction at `addr`, with its delay slot if it has one.
pub fn lift(addr: u32, fetch: &mut dyn FnMut(u32) -> u8) -> Inst {
    lift_with(addr, fetch, &|_| None)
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
    lift_with(addr, fetch, &|pc| Some(field(pc)))
}

fn lift_with(
    addr: u32,
    fetch: &mut dyn FnMut(u32) -> u8,
    moved: &dyn Fn(u32) -> Option<Moved>,
) -> Inst {
    let w = word(fetch, addr);
    let mut b = Builder::new();
    let (flow, extra) = ops(&mut b, addr, w, moved(addr));
    let text = decode_asm(addr, w);
    let exit = match flow {
        Flow::Now(exit) => return b.finish(addr, 4, 1 + extra, text, exit),
        Flow::Delayed(exit) => exit,
    };
    let slot = addr.wrapping_add(4);
    let d = word(fetch, slot);
    let only_if = match exit {
        Exit::Branch { cond, .. } if likely(w) => Some(cond),
        _ => None,
    };
    if let Some(cond) = only_if {
        b.begin_if(cond);
    }
    let (dflow, dextra) = ops(&mut b, slot, d, moved(slot));
    if only_if.is_some() {
        b.end_if();
    }
    let text = format!("{text}; {}", decode_asm(slot, d));
    match dflow {
        // A jump in a delay slot is not followed.
        NEXT | Flow::Delayed(_) => {}
        // An exception in a delay slot is not supported.
        Flow::Now(_) => return Builder::new().finish(addr, 8, 2, text, Exit::Illegal),
    }
    b.finish(addr, 8, 2 + extra + dextra, text, exit)
}
