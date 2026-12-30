//! Lifting RSP scalar instructions to IR.

use crate::*;
use hoist_ir::{Builder, Exit, Inst};
use hoist_isa_mips::{Chip, Fields, Flow, ILLEGAL, NEXT, asm, get, set};

/// The bits of an IMEM address.
const PC_MASK: u32 = 0xFFC;

fn word(fetch: &mut dyn FnMut(u32) -> u8, addr: u32) -> u32 {
    u32::from_be_bytes([0, 1, 2, 3].map(|i| fetch((addr + i) & 0xFFF)))
}

fn ops(b: &mut Builder, pc: u32, w: u32) -> Flow {
    if let Some(flow) = hoist_isa_mips::ops(b, Chip::Rsp, pc, w) {
        return flow;
    }
    let Fields { op, rs, rt, rd, .. } = Fields::of(w);
    match op {
        0x00 if w & 63 == 0x0D => return Flow::Now(Exit::Halt), // BREAK
        // The rest (multiply, divide, the R4000's others) do nothing on the RSP.
        0x00 => {}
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
        }
        0x32 | 0x3A => {
            let k = b.konst(w);
            let base = get(b, rs);
            b.call(if op == 0x32 { VU_LOAD } else { VU_STORE }, &[k, base]);
        }
        _ => return ILLEGAL,
    }
    NEXT
}

/// Lift the instruction at IMEM offset `addr`, with its delay slot if it has one.
pub fn lift(addr: u32, fetch: &mut dyn FnMut(u32) -> u8) -> Inst {
    let addr = addr & PC_MASK;
    let w = word(fetch, addr);
    let mut b = Builder::new();
    let flow = ops(&mut b, addr, w);
    let text = decode_asm(addr, w);
    let exit = match flow {
        Flow::Now(exit) => return b.finish(addr, 4, 1, text, exit),
        Flow::Delayed(exit) => exit,
    };
    let slot = (addr + 4) & PC_MASK;
    let d = word(fetch, slot);
    let dflow = ops(&mut b, slot, d);
    let text = format!("{text}; {}", decode_asm(slot, d));
    match dflow {
        NEXT => {}
        Flow::Now(Exit::Halt) => {
            b.call(BREAK, &[]);
        }
        // A branch in a branch's slot is not modelled.
        _ => return Builder::new().finish(addr, 8, 2, text, Exit::Illegal),
    }
    b.finish(addr, 8, 2, text, exit)
}

/// Assembly text for the word `w` at IMEM offset `pc`.
pub fn decode_asm(pc: u32, w: u32) -> String {
    if let Some(text) = asm(Chip::Rsp, pc, w) {
        return text;
    }
    let Fields { op, rs, rt, rd, .. } = Fields::of(w);
    let base = NAMES[rs as usize];
    let reg = NAMES[rt as usize];
    match op {
        0x10 => format!(
            "{} {reg}, ${}",
            if rs == 4 { "mtc0" } else { "mfc0" },
            rd & 15
        ),
        0x12 if w & (1 << 25) != 0 => format!(
            "vop {:#x} $v{}, $v{rd}, $v{rt}[{}]",
            w & 63,
            (w >> 6) & 31,
            rs & 15
        ),
        0x12 => {
            let name = match rs {
                0 => "mfc2",
                2 => "cfc2",
                4 => "mtc2",
                _ => "ctc2",
            };
            format!("{name} {reg}, $v{rd}[{}]", (w >> 7) & 15)
        }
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
            let off = ((w & 0x7F) as i32) << 25 >> 25;
            format!(
                "{} $v{rt}[{}], {off}({base})",
                names.get(rd as usize).unwrap_or(&"v?"),
                (w >> 7) & 15
            )
        }
        _ => format!(".word {w:#010x}"),
    }
}
