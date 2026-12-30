//! Lifting R3000A instructions to IR.

use crate::*;
use hoist_ir::{BinOp, Builder, Exit, Inst, JumpKind, Size};
use hoist_isa_mips::{Chip, Fields, Flow, ILLEGAL, NEXT, address, asm, exit, get, set};

fn word(fetch: &mut dyn FnMut(u32) -> u8, addr: u32) -> u32 {
    u32::from_le_bytes([
        fetch(addr),
        fetch(addr.wrapping_add(1)),
        fetch(addr.wrapping_add(2)),
        fetch(addr.wrapping_add(3)),
    ])
}

/// Take exception `code` at `pc`: save where, say why, switch the status
/// register's modes, and go to the vector.
fn trap(b: &mut Builder, pc: u32, code: u32) -> Flow {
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
    let target = b.select(bev, rom, ram);
    // The exception handler returns after the instruction, as from a call.
    let ret = pc.wrapping_add(4);
    Flow::Now(exit(None, target, JumpKind::Call { ret }))
}

/// Emit one instruction's ops. Returns how it passes control on, and its
/// extra cycles.
fn ops(b: &mut Builder, pc: u32, w: u32) -> (Flow, u32) {
    if let Some(flow) = hoist_isa_mips::ops(b, Chip::R3000, pc, w) {
        return (flow, 0);
    }
    let Fields {
        op,
        rs,
        rt,
        rd,
        imm,
        ..
    } = Fields::of(w);
    let mut extra = 0;
    match op {
        0x00 => match w & 63 {
            0x0C => return (trap(b, pc, exc::SYSCALL), 0),
            0x0D => return (trap(b, pc, exc::BREAK), 0),
            0x10 | 0x12 => {
                let v = b.get(if w & 63 == 0x10 { HI } else { LO });
                set(b, rd, v);
            }
            0x11 | 0x13 => {
                let v = get(b, rs);
                b.set(if w & 63 == 0x11 { HI } else { LO }, v);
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
            }
            _ => return (ILLEGAL, 0),
        },
        0x10 => cop0(b, w, rs, rt, rd),
        0x12 => {
            if w & (1 << 25) != 0 {
                let cmd = w & 0x01FF_FFFF;
                let k = b.konst(cmd);
                b.call(GTE_COMMAND, &[k]);
                extra = gte_cycles(cmd).saturating_sub(1);
            } else {
                match rs {
                    0x00 | 0x02 => {
                        let n = b.konst(rd);
                        let f = if rs == 0 { GTE_READ } else { GTE_READ_CONTROL };
                        let v = b.call(f, &[n]);
                        set(b, rt, v);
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
                    }
                    // The rest do nothing (a console raises no exception).
                    _ => {}
                }
            }
        }
        // COP1 and COP3 aren't there, and their instructions, and loads and
        // stores of COP0, COP1 and COP3, do nothing on a console (with the
        // coprocessor enabled).
        0x11 | 0x13 | 0x30 | 0x31 | 0x33 | 0x38 | 0x39 | 0x3B => {}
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
        }
        0x32 => {
            let a = address(b, rs, imm);
            let v = b.load_sized(a, Size::Word);
            let n = b.konst(rt);
            b.call(GTE_WRITE, &[n, v]);
        }
        0x3A => {
            let a = address(b, rs, imm);
            let n = b.konst(rt);
            let v = b.call(GTE_READ, &[n]);
            b.store_sized(a, v, Size::Word);
        }
        _ => return (ILLEGAL, 0),
    }
    (NEXT, extra)
}

/// The bits of `DCIC` that can be written.
const DCIC_WRITABLE: u32 = 0xFF80_F03F;

fn cop0(b: &mut Builder, w: u32, rs: u32, rt: u32, rd: u32) {
    if w & (1 << 25) != 0 {
        // Only RFE does anything: the TLB's commands, and the other
        // numbers, raise no exception on a console.
        if w & 63 != 0x10 {
            return;
        }
        // RFE: back to the modes before the exception.
        let s = b.get(SR);
        let down = b.shr_k(s, 2);
        let down = b.and_k(down, 0x0F);
        let keep = b.and_k(s, !0x0F);
        let v = b.or(keep, down);
        b.set(SR, v);
        return;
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
        }
        // CFC0, CTC0 and the other numbers do nothing.
        _ => {}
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
    let mut exit = match flow {
        Flow::Now(exit) => return b.finish(addr, 4, 1 + extra, text, exit),
        Flow::Delayed(exit) => exit,
    };
    let slot = addr.wrapping_add(4);
    let d = word(fetch, slot);
    let (dflow, dextra) = ops(&mut b, slot, d);
    let text = format!("{text}; {}", decode_asm(slot, d));
    match dflow {
        // A jump in a delay slot is not followed.
        NEXT | Flow::Delayed(_) => {}
        // An exception in a delay slot is not supported.
        Flow::Now(_) => return Builder::new().finish(addr, 8, 2, text, Exit::Illegal),
    }
    // `jr k0; rfe` ends an exception handler.
    if d == 0x4200_0010
        && let Exit::Jump { kind, .. } | Exit::Branch { kind, .. } = &mut exit
        && matches!(kind, JumpKind::Jump | JumpKind::Return)
    {
        *kind = JumpKind::ReturnFromInterrupt;
    }
    b.finish(addr, 8, 2 + extra + dextra, text, exit)
}

/// Assembly text for the instruction word `w` at `pc`.
pub fn decode_asm(pc: u32, w: u32) -> String {
    if let Some(text) = asm(Chip::R3000, pc, w) {
        return text;
    }
    let Fields {
        op,
        rs,
        rt,
        rd,
        imm,
        ..
    } = Fields::of(w);
    let simm = imm as u16 as i16;
    let base = NAMES[rs as usize];
    let reg = NAMES[rt as usize];
    match op {
        0x10 if w & (1 << 25) != 0 => "rfe".into(),
        0x10 => format!("{} {reg}, ${rd}", if rs == 4 { "mtc0" } else { "mfc0" }),
        0x12 if is_gte_command(w) => format!("cop2 {:#x}", w & 0x01FF_FFFF),
        0x12 => {
            let name = match rs {
                0 => "mfc2",
                2 => "cfc2",
                4 => "mtc2",
                6 => "ctc2",
                _ => "cop2?",
            };
            format!("{name} {reg}, ${rd}")
        }
        0x32 => format!("lwc2 ${rt}, {simm}({base})"),
        0x3A => format!("swc2 ${rt}, {simm}({base})"),
        _ => format!(".word {w:#010x}"),
    }
}
