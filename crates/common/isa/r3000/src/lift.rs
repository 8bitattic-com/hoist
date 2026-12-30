//! Lifting R3000A instructions to IR.

use crate::*;
use hoist_ir::{BinOp, Builder, Exit, Inst, JumpKind, Size, Temp};

/// How an instruction passes control on.
enum Flow {
    Next,
    /// A jump or branch, taken after the delay slot. `cond` is `None` for
    /// an unconditional jump.
    Jump {
        cond: Option<Temp>,
        target: Temp,
        kind: JumpKind,
    },
    /// An exception: the ops have updated coprocessor 0; go to `target`.
    Trap {
        target: Temp,
    },
    Illegal,
}

fn word(fetch: &mut dyn FnMut(u32) -> u8, addr: u32) -> u32 {
    u32::from_le_bytes([
        fetch(addr),
        fetch(addr.wrapping_add(1)),
        fetch(addr.wrapping_add(2)),
        fetch(addr.wrapping_add(3)),
    ])
}

const fn sext16(x: u32) -> u32 {
    x as u16 as i16 as i32 as u32
}

fn get(b: &mut Builder, r: u32) -> Temp {
    if r == 0 { b.konst(0) } else { b.get(gpr(r)) }
}

fn set(b: &mut Builder, r: u32, v: Temp) {
    if r != 0 {
        b.set(gpr(r), v);
    }
}

/// Sign-extend the low `bits` of `v`.
fn sext(b: &mut Builder, v: Temp, bits: u32) -> Temp {
    let up = b.shl_k(v, 32 - bits);
    b.bin_k(BinOp::Sar, up, 32 - bits)
}

/// Take exception `code` at `pc`: save where, say why, switch the status
/// register's modes, and give the vector to go to.
fn trap(b: &mut Builder, pc: u32, code: u32) -> Temp {
    b.set_const(EPC, pc);
    let c = b.get(CAUSE);
    let c = b.and_k(c, !(cause::BD | 0x7C));
    let k = b.konst(code << 2);
    let c = b.or(c, k);
    b.set(CAUSE, c);
    let s = b.get(SR);
    let up = b.shl_k(s, 2);
    let up = b.and_k(up, 0x3F);
    let keep = b.and_k(s, !0x3F);
    let ns = b.or(keep, up);
    b.set(SR, ns);
    let bev = b.and_k(s, sr::BEV);
    let rom = b.konst(VECTOR_ROM);
    let ram = b.konst(VECTOR_RAM);
    b.select(bev, rom, ram)
}

/// The address `imm(rs)`.
fn address(b: &mut Builder, rs: u32, imm: u32) -> Temp {
    let base = get(b, rs);
    b.add_k(base, sext16(imm))
}

/// Emit one instruction's ops. Returns how it passes control on, and its
/// extra cycles.
fn ops(b: &mut Builder, pc: u32, w: u32) -> (Flow, u32) {
    let op = w >> 26;
    let rs = (w >> 21) & 31;
    let rt = (w >> 16) & 31;
    let rd = (w >> 11) & 31;
    let sa = (w >> 6) & 31;
    let imm = w & 0xFFFF;
    let after = pc.wrapping_add(8);
    let branch_to = pc.wrapping_add(4).wrapping_add(sext16(imm) << 2);
    let mut extra = 0;
    // Two registers in, one out.
    let alu = |b: &mut Builder, op: BinOp| {
        let x = get(b, rs);
        let y = get(b, rt);
        let v = b.bin(op, x, y);
        set(b, rd, v);
    };
    // A register and the immediate in, `rt` out.
    let alu_i = |b: &mut Builder, op: BinOp, k: u32| {
        let x = get(b, rs);
        let v = b.bin_k(op, x, k);
        set(b, rt, v);
    };
    let flow = match op {
        0x00 => match w & 63 {
            0x00 | 0x02 | 0x03 => {
                let op = [BinOp::Shl, BinOp::Shl, BinOp::Shr, BinOp::Sar][(w & 3) as usize];
                let x = get(b, rt);
                let v = b.bin_k(op, x, sa);
                set(b, rd, v);
                Flow::Next
            }
            0x04 | 0x06 | 0x07 => {
                let op = [BinOp::Shl, BinOp::Shl, BinOp::Shr, BinOp::Sar][(w & 3) as usize];
                let x = get(b, rt);
                let n = get(b, rs);
                let n = b.and_k(n, 31);
                let v = b.bin(op, x, n);
                set(b, rd, v);
                Flow::Next
            }
            0x08 | 0x09 => {
                let target = get(b, rs);
                let link = w & 63 == 0x09;
                if link {
                    let r = b.konst(after);
                    set(b, rd, r);
                }
                let kind = match (link, rs) {
                    (true, _) => JumpKind::Call { ret: after },
                    (false, 31) => JumpKind::Return,
                    (false, _) => JumpKind::Jump,
                };
                Flow::Jump {
                    cond: None,
                    target,
                    kind,
                }
            }
            0x0C => Flow::Trap {
                target: trap(b, pc, exc::SYSCALL),
            },
            0x0D => Flow::Trap {
                target: trap(b, pc, exc::BREAK),
            },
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
            0x18..=0x1B => {
                let x = get(b, rs);
                let y = get(b, rt);
                let (lo, hi, cost) = match w & 63 {
                    0x18 => (BinOp::Mul, BinOp::MulHiS, 6),
                    0x19 => (BinOp::Mul, BinOp::MulHiU, 6),
                    0x1A => (BinOp::DivS, BinOp::RemS, 35),
                    _ => (BinOp::DivU, BinOp::RemU, 35),
                };
                let l = b.bin(lo, x, y);
                let h = b.bin(hi, x, y);
                b.set(LO, l);
                b.set(HI, h);
                extra = cost;
                Flow::Next
            }
            0x20 | 0x21 => {
                alu(b, BinOp::Add);
                Flow::Next
            }
            0x22 | 0x23 => {
                alu(b, BinOp::Sub);
                Flow::Next
            }
            0x24 => {
                alu(b, BinOp::And);
                Flow::Next
            }
            0x25 => {
                alu(b, BinOp::Or);
                Flow::Next
            }
            0x26 => {
                alu(b, BinOp::Xor);
                Flow::Next
            }
            0x27 => {
                let x = get(b, rs);
                let y = get(b, rt);
                let v = b.or(x, y);
                let v = b.bin_k(BinOp::Xor, v, u32::MAX);
                set(b, rd, v);
                Flow::Next
            }
            0x2A => {
                alu(b, BinOp::LtS);
                Flow::Next
            }
            0x2B => {
                alu(b, BinOp::LtU);
                Flow::Next
            }
            _ => Flow::Illegal,
        },
        0x01 => {
            // BLTZ, BGEZ, BLTZAL, BGEZAL, decoded as the chip does.
            let x = get(b, rs);
            let neg = b.shr_k(x, 31);
            let cond = if rt & 1 != 0 { b.not1(neg) } else { neg };
            let link = rt & 0x1E == 0x10;
            if link {
                // The link is written whether or not the branch is taken.
                b.set_const(RA, after);
            }
            Flow::Jump {
                cond: Some(cond),
                target: b.konst(branch_to),
                kind: if link {
                    JumpKind::Call { ret: after }
                } else {
                    JumpKind::Jump
                },
            }
        }
        0x02 | 0x03 => {
            let target = (pc.wrapping_add(4) & 0xF000_0000) | ((w & 0x03FF_FFFF) << 2);
            let link = op == 0x03;
            if link {
                b.set_const(RA, after);
            }
            Flow::Jump {
                cond: None,
                target: b.konst(target),
                kind: if link {
                    JumpKind::Call { ret: after }
                } else {
                    JumpKind::Jump
                },
            }
        }
        0x04 | 0x05 => {
            let x = get(b, rs);
            let y = get(b, rt);
            let eq = b.bin(BinOp::Eq, x, y);
            let cond = if op == 0x04 { eq } else { b.not1(eq) };
            if op == 0x04 && rs == rt {
                // `beq x, x` is an unconditional branch (`b`).
                return (
                    Flow::Jump {
                        cond: None,
                        target: b.konst(branch_to),
                        kind: JumpKind::Jump,
                    },
                    0,
                );
            }
            Flow::Jump {
                cond: Some(cond),
                target: b.konst(branch_to),
                kind: JumpKind::Jump,
            }
        }
        0x06 | 0x07 => {
            // BLEZ, BGTZ: signed comparisons with 0.
            let x = get(b, rs);
            let zero = b.konst(0);
            let gt = b.bin(BinOp::LtS, zero, x);
            let cond = if op == 0x07 { gt } else { b.not1(gt) };
            Flow::Jump {
                cond: Some(cond),
                target: b.konst(branch_to),
                kind: JumpKind::Jump,
            }
        }
        0x08 | 0x09 => {
            alu_i(b, BinOp::Add, sext16(imm));
            Flow::Next
        }
        0x0A => {
            alu_i(b, BinOp::LtS, sext16(imm));
            Flow::Next
        }
        0x0B => {
            alu_i(b, BinOp::LtU, sext16(imm));
            Flow::Next
        }
        0x0C => {
            alu_i(b, BinOp::And, imm);
            Flow::Next
        }
        0x0D => {
            alu_i(b, BinOp::Or, imm);
            Flow::Next
        }
        0x0E => {
            alu_i(b, BinOp::Xor, imm);
            Flow::Next
        }
        0x0F => {
            let v = b.konst(imm << 16);
            set(b, rt, v);
            Flow::Next
        }
        0x10 => cop0(b, w, rs, rt, rd),
        0x12 => {
            if w & (1 << 25) != 0 {
                let cmd = w & 0x01FF_FFFF;
                let k = b.konst(cmd);
                b.call(GTE_COMMAND, &[k]);
                extra = gte_cycles(cmd).saturating_sub(1);
                Flow::Next
            } else {
                match rs {
                    0x00 | 0x02 => {
                        let n = b.konst(rd);
                        let f = if rs == 0 { GTE_READ } else { GTE_READ_CONTROL };
                        let v = b.call(f, &[n]);
                        set(b, rt, v);
                        Flow::Next
                    }
                    0x04 | 0x06 => {
                        let n = b.konst(rd);
                        let v = get(b, rt);
                        let f = if rs == 4 {
                            GTE_WRITE
                        } else {
                            GTE_WRITE_CONTROL
                        };
                        b.call(f, &[n, v]);
                        Flow::Next
                    }
                    // The rest do nothing (a console raises no exception).
                    _ => Flow::Next,
                }
            }
        }
        // COP1 and COP3 aren't there, and their instructions, and loads and
        // stores of COP0, COP1 and COP3, do nothing on a console (with the
        // coprocessor enabled).
        0x11 | 0x13 | 0x30 | 0x31 | 0x33 | 0x38 | 0x39 | 0x3B => Flow::Next,
        0x20 | 0x21 | 0x23 | 0x24 | 0x25 => {
            let a = address(b, rs, imm);
            let size = match op {
                0x20 | 0x24 => Size::Byte,
                0x21 | 0x25 => Size::Half,
                _ => Size::Word,
            };
            let v = b.load_sized(a, size);
            let v = match op {
                0x20 => sext(b, v, 8),
                0x21 => sext(b, v, 16),
                _ => v,
            };
            set(b, rt, v);
            Flow::Next
        }
        0x22 | 0x26 => {
            // LWL, LWR: merge part of the aligned word into `rt`.
            let a = address(b, rs, imm);
            let aligned = b.and_k(a, !3);
            let word = b.load_sized(aligned, Size::Word);
            let low = b.and_k(a, 3);
            let sh = b.shl_k(low, 3); // 0, 8, 16, 24
            let old = get(b, rt);
            let v = if op == 0x22 {
                // rt = (rt & (0x00FFFFFF >> sh)) | (word << (24 - sh))
                let m = b.konst(0x00FF_FFFF);
                let m = b.bin(BinOp::Shr, m, sh);
                let keep = b.and(old, m);
                let k24 = b.konst(24);
                let up = b.sub(k24, sh);
                let new = b.bin(BinOp::Shl, word, up);
                b.or(keep, new)
            } else {
                // rt = (rt & (0xFFFFFF00 << (24 - sh))) | (word >> sh)
                let k24 = b.konst(24);
                let n = b.sub(k24, sh);
                let m = b.konst(0xFFFF_FF00);
                let m = b.bin(BinOp::Shl, m, n);
                let keep = b.and(old, m);
                let new = b.bin(BinOp::Shr, word, sh);
                b.or(keep, new)
            };
            set(b, rt, v);
            Flow::Next
        }
        0x28 | 0x29 | 0x2B => {
            let a = address(b, rs, imm);
            let v = get(b, rt);
            let size = match op {
                0x28 => Size::Byte,
                0x29 => Size::Half,
                _ => Size::Word,
            };
            b.store_sized(a, v, size);
            Flow::Next
        }
        0x2A | 0x2E => {
            // SWL, SWR: merge part of `rt` into the aligned word.
            let a = address(b, rs, imm);
            let aligned = b.and_k(a, !3);
            let word = b.load_sized(aligned, Size::Word);
            let low = b.and_k(a, 3);
            let sh = b.shl_k(low, 3);
            let r = get(b, rt);
            let v = if op == 0x2A {
                // (word & (0xFFFFFF00 << sh)) | (rt >> (24 - sh))
                let m = b.konst(0xFFFF_FF00);
                let m = b.bin(BinOp::Shl, m, sh);
                let keep = b.and(word, m);
                let k24 = b.konst(24);
                let n = b.sub(k24, sh);
                let new = b.bin(BinOp::Shr, r, n);
                b.or(keep, new)
            } else {
                // (word & (0x00FFFFFF >> (24 - sh))) | (rt << sh)
                let k24 = b.konst(24);
                let n = b.sub(k24, sh);
                let m = b.konst(0x00FF_FFFF);
                let m = b.bin(BinOp::Shr, m, n);
                let keep = b.and(word, m);
                let new = b.bin(BinOp::Shl, r, sh);
                b.or(keep, new)
            };
            b.store_sized(aligned, v, Size::Word);
            Flow::Next
        }
        0x32 => {
            let a = address(b, rs, imm);
            let v = b.load_sized(a, Size::Word);
            let n = b.konst(rt);
            b.call(GTE_WRITE, &[n, v]);
            Flow::Next
        }
        0x3A => {
            let a = address(b, rs, imm);
            let n = b.konst(rt);
            let v = b.call(GTE_READ, &[n]);
            b.store_sized(a, v, Size::Word);
            Flow::Next
        }
        _ => Flow::Illegal,
    };
    (flow, extra)
}

/// The bits of `DCIC` that can be written.
const DCIC_WRITABLE: u32 = 0xFF80_F03F;

fn cop0(b: &mut Builder, w: u32, rs: u32, rt: u32, rd: u32) -> Flow {
    if w & (1 << 25) != 0 {
        // Only RFE does anything: the TLB's commands, and the other
        // numbers, raise no exception on a console.
        if w & 63 != 0x10 {
            return Flow::Next;
        }
        // RFE: back to the modes before the exception.
        let s = b.get(SR);
        let down = b.shr_k(s, 2);
        let down = b.and_k(down, 0x0F);
        let keep = b.and_k(s, !0x0F);
        let v = b.or(keep, down);
        b.set(SR, v);
        return Flow::Next;
    }
    match rs {
        0x00 => {
            let v = match rd {
                3 => b.get(BPC),
                5 => b.get(BDA),
                7 => b.get(DCIC),
                8 => b.get(BADV),
                9 => b.get(BDAM),
                11 => b.get(BPCM),
                12 => b.get(SR),
                13 => b.get(CAUSE),
                14 => b.get(EPC),
                // Processor id: an R3000A.
                15 => b.konst(2),
                _ => b.konst(0),
            };
            set(b, rt, v);
            Flow::Next
        }
        0x04 => {
            let v = get(b, rt);
            match rd {
                3 => b.set(BPC, v),
                5 => b.set(BDA, v),
                7 => {
                    let v = b.and_k(v, DCIC_WRITABLE);
                    b.set(DCIC, v);
                }
                9 => b.set(BDAM, v),
                11 => b.set(BPCM, v),
                12 => b.set(SR, v),
                13 => {
                    // Only the software interrupt bits can be written.
                    let c = b.get(CAUSE);
                    let c = b.and_k(c, !cause::IP_SW);
                    let v = b.and_k(v, cause::IP_SW);
                    let n = b.or(c, v);
                    b.set(CAUSE, n);
                }
                // The rest are read-only, or not there.
                _ => {}
            }
            Flow::Next
        }
        // CFC0, CTC0 and the other numbers do nothing.
        _ => Flow::Next,
    }
}

/// Whether `w` is a GTE command (`COP2 imm25`).
pub const fn is_gte_command(w: u32) -> bool {
    w >> 25 == 0x25
}

/// CPU cycles a GTE command takes (its command number is the low 6 bits).
pub const fn gte_cycles(cmd: u32) -> u32 {
    match cmd & 63 {
        0x01 => 15,
        0x06 => 8,
        0x0C => 6,
        0x10 => 8,
        0x11 => 8,
        0x12 => 8,
        0x13 => 19,
        0x14 => 13,
        0x16 => 44,
        0x1B => 17,
        0x1C => 11,
        0x1E => 14,
        0x20 => 30,
        0x28 => 5,
        0x29 => 8,
        0x2A => 17,
        0x2D => 5,
        0x2E => 6,
        0x30 => 23,
        0x3D => 5,
        0x3E => 5,
        0x3F => 39,
        _ => 2,
    }
}

/// Lift the instruction at `addr`, with its delay slot if it has one.
pub fn lift(addr: u32, fetch: &mut dyn FnMut(u32) -> u8) -> Inst {
    let w = word(fetch, addr);
    let mut b = Builder::new();
    let (flow, extra) = ops(&mut b, addr, w);
    let text = decode_asm(addr, w);
    match flow {
        Flow::Next => b.finish(addr, 4, 1 + extra, text, Exit::Next),
        // The exception handler returns after the instruction, as from a call.
        Flow::Trap { target } => b.finish(
            addr,
            4,
            1 + extra,
            text,
            Exit::Jump {
                target,
                kind: JumpKind::Call { ret: addr + 4 },
            },
        ),
        Flow::Illegal => b.finish(addr, 4, 1, text, Exit::Illegal),
        Flow::Jump { cond, target, kind } => {
            let slot = addr.wrapping_add(4);
            let d = word(fetch, slot);
            let (dflow, dextra) = ops(&mut b, slot, d);
            let text = format!("{text}; {}", decode_asm(slot, d));
            match dflow {
                // A jump in a delay slot is not followed.
                Flow::Next | Flow::Jump { .. } => {}
                // An exception in a delay slot is not supported.
                Flow::Trap { .. } | Flow::Illegal => {
                    return Builder::new().finish(addr, 8, 2, text, Exit::Illegal);
                }
            }
            // `jr k0; rfe` ends an exception handler.
            let rfe = d == 0x4200_0010;
            let kind = match kind {
                JumpKind::Jump | JumpKind::Return if rfe => JumpKind::ReturnFromInterrupt,
                k => k,
            };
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

/// Assembly text for the instruction word `w` at `pc`.
pub fn decode_asm(pc: u32, w: u32) -> String {
    let op = w >> 26;
    let rs = NAMES[((w >> 21) & 31) as usize];
    let rt = NAMES[((w >> 16) & 31) as usize];
    let rd = NAMES[((w >> 11) & 31) as usize];
    let sa = (w >> 6) & 31;
    let imm = w & 0xFFFF;
    let simm = imm as u16 as i16;
    let branch_to = pc.wrapping_add(4).wrapping_add(sext16(imm) << 2);
    let mem = |name: &str| format!("{name} {rt}, {simm}({rs})");
    match op {
        0x00 => match w & 63 {
            0x00 if w == 0 => "nop".into(),
            0x00 => format!("sll {rd}, {rt}, {sa}"),
            0x02 => format!("srl {rd}, {rt}, {sa}"),
            0x03 => format!("sra {rd}, {rt}, {sa}"),
            0x04 => format!("sllv {rd}, {rt}, {rs}"),
            0x06 => format!("srlv {rd}, {rt}, {rs}"),
            0x07 => format!("srav {rd}, {rt}, {rs}"),
            0x08 => format!("jr {rs}"),
            0x09 => format!("jalr {rd}, {rs}"),
            0x0C => "syscall".into(),
            0x0D => "break".into(),
            0x10 => format!("mfhi {rd}"),
            0x11 => format!("mthi {rs}"),
            0x12 => format!("mflo {rd}"),
            0x13 => format!("mtlo {rs}"),
            0x18 => format!("mult {rs}, {rt}"),
            0x19 => format!("multu {rs}, {rt}"),
            0x1A => format!("div {rs}, {rt}"),
            0x1B => format!("divu {rs}, {rt}"),
            f @ 0x20..=0x2B => {
                let name = [
                    "add", "addu", "sub", "subu", "and", "or", "xor", "nor", "?", "?", "slt",
                    "sltu",
                ][(f - 0x20) as usize];
                format!("{name} {rd}, {rs}, {rt}")
            }
            _ => format!(".word {w:#010x}"),
        },
        0x01 => {
            let r = (w >> 16) & 31;
            let name = match (r & 1, r & 0x1E == 0x10) {
                (0, false) => "bltz",
                (_, false) => "bgez",
                (0, true) => "bltzal",
                _ => "bgezal",
            };
            format!("{name} {rs}, {branch_to:#x}")
        }
        0x02 | 0x03 => format!(
            "{} {:#x}",
            if op == 2 { "j" } else { "jal" },
            (pc.wrapping_add(4) & 0xF000_0000) | ((w & 0x03FF_FFFF) << 2)
        ),
        0x04 => format!("beq {rs}, {rt}, {branch_to:#x}"),
        0x05 => format!("bne {rs}, {rt}, {branch_to:#x}"),
        0x06 => format!("blez {rs}, {branch_to:#x}"),
        0x07 => format!("bgtz {rs}, {branch_to:#x}"),
        0x08 => format!("addi {rt}, {rs}, {simm}"),
        0x09 => format!("addiu {rt}, {rs}, {simm}"),
        0x0A => format!("slti {rt}, {rs}, {simm}"),
        0x0B => format!("sltiu {rt}, {rs}, {simm}"),
        0x0C => format!("andi {rt}, {rs}, {imm:#x}"),
        0x0D => format!("ori {rt}, {rs}, {imm:#x}"),
        0x0E => format!("xori {rt}, {rs}, {imm:#x}"),
        0x0F => format!("lui {rt}, {imm:#x}"),
        0x10 if w & (1 << 25) != 0 => "rfe".into(),
        0x10 => format!(
            "{} {rt}, ${}",
            if (w >> 21) & 31 == 4 { "mtc0" } else { "mfc0" },
            (w >> 11) & 31
        ),
        0x12 if is_gte_command(w) => format!("cop2 {:#x}", w & 0x01FF_FFFF),
        0x12 => {
            let name = match (w >> 21) & 31 {
                0 => "mfc2",
                2 => "cfc2",
                4 => "mtc2",
                6 => "ctc2",
                _ => "cop2?",
            };
            format!("{name} {rt}, ${}", (w >> 11) & 31)
        }
        0x20 => mem("lb"),
        0x21 => mem("lh"),
        0x22 => mem("lwl"),
        0x23 => mem("lw"),
        0x24 => mem("lbu"),
        0x25 => mem("lhu"),
        0x26 => mem("lwr"),
        0x28 => mem("sb"),
        0x29 => mem("sh"),
        0x2A => mem("swl"),
        0x2B => mem("sw"),
        0x2E => mem("swr"),
        0x32 => format!("lwc2 ${}, {simm}({rs})", (w >> 16) & 31),
        0x3A => format!("swc2 ${}, {simm}({rs})", (w >> 16) & 31),
        _ => format!(".word {w:#010x}"),
    }
}
