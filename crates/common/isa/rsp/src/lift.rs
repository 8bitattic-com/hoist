//! Lifting RSP scalar instructions to IR.

use crate::*;
use hoist_ir::{BinOp, Builder, Exit, Inst, JumpKind, Size, Temp};

/// The bits of an IMEM address.
const PC_MASK: u32 = 0xFFC;

enum Flow {
    Next,
    Jump {
        cond: Option<Temp>,
        target: Temp,
        kind: JumpKind,
    },
    Break,
    Illegal,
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

fn sext(b: &mut Builder, v: Temp, bits: u32) -> Temp {
    let up = b.shl_k(v, 32 - bits);
    b.bin_k(BinOp::Sar, up, 32 - bits)
}

fn word(fetch: &mut dyn FnMut(u32) -> u8, addr: u32) -> u32 {
    u32::from_be_bytes([0, 1, 2, 3].map(|i| fetch((addr + i) & 0xFFF)))
}

fn ops(b: &mut Builder, pc: u32, w: u32) -> Flow {
    let op = w >> 26;
    let rs = (w >> 21) & 31;
    let rt = (w >> 16) & 31;
    let rd = (w >> 11) & 31;
    let sa = (w >> 6) & 31;
    let imm = w & 0xFFFF;
    let after = (pc + 8) & PC_MASK;
    let branch_to = pc.wrapping_add(4).wrapping_add(sext16(imm) << 2) & PC_MASK;
    let alu = |b: &mut Builder, op: BinOp| {
        let x = get(b, rs);
        let y = get(b, rt);
        let v = b.bin(op, x, y);
        set(b, rd, v);
    };
    let alu_i = |b: &mut Builder, op: BinOp, k: u32| {
        let x = get(b, rs);
        let v = b.bin_k(op, x, k);
        set(b, rt, v);
    };
    match op {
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
                let t = get(b, rs);
                let target = b.and_k(t, PC_MASK);
                let link = w & 63 == 0x09;
                if link {
                    let r = b.konst(after);
                    set(b, rd, r);
                }
                Flow::Jump {
                    cond: None,
                    target,
                    kind: match (link, rs) {
                        (true, _) => JumpKind::Call { ret: after },
                        (false, 31) => JumpKind::Return,
                        _ => JumpKind::Jump,
                    },
                }
            }
            0x0D => Flow::Break,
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
            // The rest (multiply, divide, the R4000's others) do nothing on the RSP.
            _ => Flow::Next,
        },
        0x01 => {
            let x = get(b, rs);
            let neg = b.shr_k(x, 31);
            let cond = if rt & 1 != 0 { b.not1(neg) } else { neg };
            let link = rt & 0x10 != 0;
            if link {
                b.set_const(gpr(31), after);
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
            let target = (w << 2) & PC_MASK;
            let link = op == 0x03;
            if link {
                b.set_const(gpr(31), after);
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
        0x04..=0x07 => {
            let x = get(b, rs);
            if op == 0x04 && rs == rt {
                return Flow::Jump {
                    cond: None,
                    target: b.konst(branch_to),
                    kind: JumpKind::Jump,
                };
            }
            let cond = if op < 6 {
                let y = get(b, rt);
                let eq = b.bin(BinOp::Eq, x, y);
                if op == 4 { eq } else { b.not1(eq) }
            } else {
                let zero = b.konst(0);
                let gt = b.bin(BinOp::LtS, zero, x);
                if op == 7 { gt } else { b.not1(gt) }
            };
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
        0x10 => {
            let n = b.konst(rd & 15);
            match rs {
                0x00 => {
                    let v = b.call(COP0_READ, &[n]);
                    set(b, rt, v);
                }
                0x04 => {
                    let v = get(b, rt);
                    b.call(COP0_WRITE, &[n, v]);
                }
                _ => {}
            }
            Flow::Next
        }
        0x12 => {
            let k = b.konst(w);
            if w & (1 << 25) != 0 {
                b.call(VU_OP, &[k]);
            } else {
                match rs {
                    0x00 | 0x02 => {
                        let v = b.call(VU_READ, &[k]);
                        set(b, rt, v);
                    }
                    0x04 | 0x06 => {
                        let v = get(b, rt);
                        b.call(VU_WRITE, &[k, v]);
                    }
                    _ => {}
                }
            }
            Flow::Next
        }
        0x20 | 0x21 | 0x23 | 0x24 | 0x25 | 0x27 => {
            let base = get(b, rs);
            let a = b.add_k(base, sext16(imm));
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
        0x28 | 0x29 | 0x2B => {
            let base = get(b, rs);
            let a = b.add_k(base, sext16(imm));
            let v = get(b, rt);
            let size = match op {
                0x28 => Size::Byte,
                0x29 => Size::Half,
                _ => Size::Word,
            };
            b.store_sized(a, v, size);
            Flow::Next
        }
        0x32 | 0x3A => {
            let k = b.konst(w);
            let base = get(b, rs);
            b.call(if op == 0x32 { VU_LOAD } else { VU_STORE }, &[k, base]);
            Flow::Next
        }
        _ => Flow::Illegal,
    }
}

/// Lift the instruction at IMEM offset `addr`, with its delay slot if it has one.
pub fn lift(addr: u32, fetch: &mut dyn FnMut(u32) -> u8) -> Inst {
    let addr = addr & PC_MASK;
    let w = word(fetch, addr);
    let mut b = Builder::new();
    let flow = ops(&mut b, addr, w);
    let text = decode_asm(addr, w);
    match flow {
        Flow::Next => b.finish(addr, 4, 1, text, Exit::Next),
        Flow::Break => b.finish(addr, 4, 1, text, Exit::Halt),
        Flow::Illegal => b.finish(addr, 4, 1, text, Exit::Illegal),
        Flow::Jump { cond, target, kind } => {
            let slot = (addr + 4) & PC_MASK;
            let d = word(fetch, slot);
            let dflow = ops(&mut b, slot, d);
            let text = format!("{text}; {}", decode_asm(slot, d));
            match dflow {
                Flow::Next => {}
                Flow::Break => {
                    b.call(BREAK, &[]);
                }
                // A branch in a branch's slot is not modelled.
                Flow::Jump { .. } | Flow::Illegal => {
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
            b.finish(addr, 8, 2, text, exit)
        }
    }
}

/// Assembly text for the word `w` at IMEM offset `pc`.
pub fn decode_asm(pc: u32, w: u32) -> String {
    let op = w >> 26;
    let rs = NAMES[((w >> 21) & 31) as usize];
    let rt = NAMES[((w >> 16) & 31) as usize];
    let rd = NAMES[((w >> 11) & 31) as usize];
    let sa = (w >> 6) & 31;
    let imm = w & 0xFFFF;
    let simm = imm as u16 as i16;
    let branch_to = pc.wrapping_add(4).wrapping_add(sext16(imm) << 2) & PC_MASK;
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
            0x0D => "break".into(),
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
            let name = match (w >> 16) & 0x11 {
                0x00 => "bltz",
                0x01 => "bgez",
                0x10 => "bltzal",
                _ => "bgezal",
            };
            format!("{name} {rs}, {branch_to:#x}")
        }
        0x02 => format!("j {:#x}", (w << 2) & PC_MASK),
        0x03 => format!("jal {:#x}", (w << 2) & PC_MASK),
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
        0x10 => format!(
            "{} {rt}, ${}",
            if (w >> 21) & 31 == 4 { "mtc0" } else { "mfc0" },
            (w >> 11) & 15
        ),
        0x12 if w & (1 << 25) != 0 => format!(
            "vop {:#x} $v{}, $v{}, $v{}[{}]",
            w & 63,
            (w >> 6) & 31,
            (w >> 11) & 31,
            (w >> 16) & 31,
            (w >> 21) & 15
        ),
        0x12 => {
            let name = match (w >> 21) & 31 {
                0 => "mfc2",
                2 => "cfc2",
                4 => "mtc2",
                _ => "ctc2",
            };
            format!("{name} {rt}, $v{}[{}]", (w >> 11) & 31, (w >> 7) & 15)
        }
        0x20 => mem("lb"),
        0x21 => mem("lh"),
        0x23 => mem("lw"),
        0x24 => mem("lbu"),
        0x25 => mem("lhu"),
        0x27 => mem("lwu"),
        0x28 => mem("sb"),
        0x29 => mem("sh"),
        0x2B => mem("sw"),
        0x32 | 0x3A => {
            let names = if op == 0x32 {
                [
                    "lbv", "lsv", "llv", "ldv", "lqv", "lrv", "lpv", "luv", "lhv", "lfv", "lwv",
                    "ltv",
                ]
            } else {
                [
                    "sbv", "ssv", "slv", "sdv", "sqv", "srv", "spv", "suv", "shv", "sfv", "swv",
                    "stv",
                ]
            };
            let n = ((w >> 11) & 31) as usize;
            let off = ((w & 0x7F) as i32) << 25 >> 25;
            format!(
                "{} $v{}[{}], {off}({rs})",
                names.get(n).unwrap_or(&"v?"),
                (w >> 16) & 31,
                (w >> 7) & 15
            )
        }
        _ => format!(".word {w:#010x}"),
    }
}
