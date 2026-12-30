//! Assembly text, written into generated code as comments.

use crate::{Chip, Fields, NAMES, branch_target, jump_target};

/// Assembly text for the instruction word `w` at `pc`, if it is one that
/// more than one of the chips have.
pub fn asm(chip: Chip, pc: u32, w: u32) -> Option<String> {
    let f = Fields::of(w);
    let [rs, rt, rd] = [f.rs, f.rt, f.rd].map(|r| NAMES[r as usize]);
    let (sa, imm) = (f.sa, f.imm);
    let simm = imm as u16 as i16;
    let branch_to = chip.code(branch_target(pc, w));
    let mem = |name: &str| format!("{name} {rt}, {simm}({rs})");
    Some(match f.op {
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
            0x0C | 0x10..=0x1B if chip == Chip::Rsp => return None,
            0x0C => "syscall".into(),
            0x10 => format!("mfhi {rd}"),
            0x11 => format!("mthi {rs}"),
            0x12 => format!("mflo {rd}"),
            0x13 => format!("mtlo {rs}"),
            0x18 => format!("mult {rs}, {rt}"),
            0x19 => format!("multu {rs}, {rt}"),
            0x1A => format!("div {rs}, {rt}"),
            0x1B => format!("divu {rs}, {rt}"),
            0x28 | 0x29 if chip == Chip::Vr4300 => return None,
            f @ 0x20..=0x2B => {
                let name = [
                    "add", "addu", "sub", "subu", "and", "or", "xor", "nor", "?", "?", "slt",
                    "sltu",
                ][(f - 0x20) as usize];
                format!("{name} {rd}, {rs}, {rt}")
            }
            _ => return None,
        },
        0x01 if chip != Chip::Vr4300 => {
            let name = match (f.rt & 1, chip.links(f.rt)) {
                (0, false) => "bltz",
                (_, false) => "bgez",
                (0, true) => "bltzal",
                _ => "bgezal",
            };
            format!("{name} {rs}, {branch_to:#x}")
        }
        0x02 => format!("j {:#x}", chip.code(jump_target(pc, w))),
        0x03 => format!("jal {:#x}", chip.code(jump_target(pc, w))),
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
        0x22 | 0x26 | 0x2A | 0x2E if chip == Chip::Rsp => return None,
        0x27 if chip == Chip::R3000 => return None,
        0x20 => mem("lb"),
        0x21 => mem("lh"),
        0x22 => mem("lwl"),
        0x23 => mem("lw"),
        0x24 => mem("lbu"),
        0x25 => mem("lhu"),
        0x26 => mem("lwr"),
        0x27 => mem("lwu"),
        0x28 => mem("sb"),
        0x29 => mem("sh"),
        0x2A => mem("swl"),
        0x2B => mem("sw"),
        0x2E => mem("swr"),
        _ => return None,
    })
}
