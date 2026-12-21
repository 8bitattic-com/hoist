//! Assembly text, written into generated code as comments.

use crate::NAMES;

/// Assembly text for the instruction word `w` at `pc`.
pub fn decode_asm(pc: u32, w: u32) -> String {
    let op = w >> 26;
    let rs = NAMES[((w >> 21) & 31) as usize];
    let rt = NAMES[((w >> 16) & 31) as usize];
    let rd = NAMES[((w >> 11) & 31) as usize];
    let sa = (w >> 6) & 31;
    let imm = w & 0xFFFF;
    let simm = imm as u16 as i16;
    let branch_to = pc.wrapping_add(4).wrapping_add((simm as i32 as u32) << 2);
    let mem = |name: &str| format!("{name} {rt}, {simm}({rs})");
    let fmem = |name: &str| format!("{name} $f{}, {simm}({rs})", (w >> 16) & 31);
    let word = || format!(".word {w:#010x}");
    match op {
        0x00 => {
            let f = w & 63;
            let name = match f {
                0x00 if w == 0 => return "nop".into(),
                0x00 => "sll",
                0x02 => "srl",
                0x03 => "sra",
                0x38 => "dsll",
                0x3A => "dsrl",
                0x3B => "dsra",
                0x3C => "dsll32",
                0x3E => "dsrl32",
                0x3F => "dsra32",
                _ => "",
            };
            if !name.is_empty() {
                return format!("{name} {rd}, {rt}, {sa}");
            }
            match f {
                0x04 | 0x06 | 0x07 | 0x14 | 0x16 | 0x17 => {
                    let name = ["sllv", "", "srlv", "srav", "dsllv", "", "dsrlv", "dsrav"]
                        [(f & 3 | (f >> 2 & 4)) as usize];
                    format!("{name} {rd}, {rt}, {rs}")
                }
                0x08 => format!("jr {rs}"),
                0x09 => format!("jalr {rd}, {rs}"),
                0x0C => "syscall".into(),
                0x0D => "break".into(),
                0x0F => "sync".into(),
                0x10 => format!("mfhi {rd}"),
                0x11 => format!("mthi {rs}"),
                0x12 => format!("mflo {rd}"),
                0x13 => format!("mtlo {rs}"),
                0x18..=0x1F => {
                    let name = [
                        "mult", "multu", "div", "divu", "dmult", "dmultu", "ddiv", "ddivu",
                    ][(f - 0x18) as usize];
                    format!("{name} {rs}, {rt}")
                }
                0x20..=0x27 | 0x2A..=0x2F => {
                    let name = [
                        "add", "addu", "sub", "subu", "and", "or", "xor", "nor", "", "", "slt",
                        "sltu", "dadd", "daddu", "dsub", "dsubu",
                    ][(f - 0x20) as usize];
                    format!("{name} {rd}, {rs}, {rt}")
                }
                0x30..=0x34 | 0x36 => {
                    let name = ["tge", "tgeu", "tlt", "tltu", "teq", "", "tne"][(f & 7) as usize];
                    format!("{name} {rs}, {rt}")
                }
                _ => word(),
            }
        }
        0x01 => {
            let r = (w >> 16) & 31;
            let name = match r {
                0x00 => "bltz",
                0x01 => "bgez",
                0x02 => "bltzl",
                0x03 => "bgezl",
                0x10 => "bltzal",
                0x11 => "bgezal",
                0x12 => "bltzall",
                0x13 => "bgezall",
                0x08..=0x0C | 0x0E => {
                    let name =
                        ["tgei", "tgeiu", "tlti", "tltiu", "teqi", "", "tnei"][(r & 7) as usize];
                    return format!("{name} {rs}, {simm}");
                }
                _ => return word(),
            };
            format!("{name} {rs}, {branch_to:#x}")
        }
        0x02 | 0x03 => format!(
            "{} {:#x}",
            if op == 2 { "j" } else { "jal" },
            (pc.wrapping_add(4) & 0xF000_0000) | ((w & 0x03FF_FFFF) << 2)
        ),
        0x04 | 0x05 | 0x14 | 0x15 => {
            let name = ["beq", "bne", "beql", "bnel"][((op & 1) | (op >> 3 & 2)) as usize];
            format!("{name} {rs}, {rt}, {branch_to:#x}")
        }
        0x06 | 0x07 | 0x16 | 0x17 => {
            let name = ["blez", "bgtz", "blezl", "bgtzl"][((op & 1) | (op >> 3 & 2)) as usize];
            format!("{name} {rs}, {branch_to:#x}")
        }
        0x08 => format!("addi {rt}, {rs}, {simm}"),
        0x09 => format!("addiu {rt}, {rs}, {simm}"),
        0x0A => format!("slti {rt}, {rs}, {simm}"),
        0x0B => format!("sltiu {rt}, {rs}, {simm}"),
        0x0C => format!("andi {rt}, {rs}, {imm:#x}"),
        0x0D => format!("ori {rt}, {rs}, {imm:#x}"),
        0x0E => format!("xori {rt}, {rs}, {imm:#x}"),
        0x0F => format!("lui {rt}, {imm:#x}"),
        0x10 if w & (1 << 25) != 0 => match w & 63 {
            0x01 => "tlbr".into(),
            0x02 => "tlbwi".into(),
            0x06 => "tlbwr".into(),
            0x08 => "tlbp".into(),
            0x18 => "eret".into(),
            _ => word(),
        },
        0x10 => {
            let name = match (w >> 21) & 31 {
                0 => "mfc0",
                1 => "dmfc0",
                4 => "mtc0",
                5 => "dmtc0",
                _ => return word(),
            };
            format!("{name} {rt}, ${}", (w >> 11) & 31)
        }
        0x11 => cop1(w, rt, branch_to),
        0x18 => format!("daddi {rt}, {rs}, {simm}"),
        0x19 => format!("daddiu {rt}, {rs}, {simm}"),
        0x1A => mem("ldl"),
        0x1B => mem("ldr"),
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
        0x2C => mem("sdl"),
        0x2D => mem("sdr"),
        0x2E => mem("swr"),
        0x2F => format!("cache {:#x}, {simm}({rs})", (w >> 16) & 31),
        0x30 => mem("ll"),
        0x31 => fmem("lwc1"),
        0x34 => mem("lld"),
        0x35 => fmem("ldc1"),
        0x37 => mem("ld"),
        0x38 => mem("sc"),
        0x39 => fmem("swc1"),
        0x3C => mem("scd"),
        0x3D => fmem("sdc1"),
        0x3F => mem("sd"),
        _ => word(),
    }
}

fn cop1(w: u32, rt: &str, branch_to: u32) -> String {
    let fmt = (w >> 21) & 31;
    let ft = (w >> 16) & 31;
    let fs = (w >> 11) & 31;
    let fd = (w >> 6) & 31;
    match fmt {
        0x00 => format!("mfc1 {rt}, $f{fs}"),
        0x01 => format!("dmfc1 {rt}, $f{fs}"),
        0x02 => format!("cfc1 {rt}, ${fs}"),
        0x04 => format!("mtc1 {rt}, $f{fs}"),
        0x05 => format!("dmtc1 {rt}, $f{fs}"),
        0x06 => format!("ctc1 {rt}, ${fs}"),
        0x08 => {
            let name = ["bc1f", "bc1t", "bc1fl", "bc1tl"][(ft & 3) as usize];
            format!("{name} {branch_to:#x}")
        }
        0x10 | 0x11 | 0x14 | 0x15 => {
            let f = match fmt {
                0x10 => "s",
                0x11 => "d",
                0x14 => "w",
                _ => "l",
            };
            let funct = w & 63;
            let three = |name: &str| format!("{name}.{f} $f{fd}, $f{fs}, $f{ft}");
            let two = |name: &str| format!("{name}.{f} $f{fd}, $f{fs}");
            match funct {
                0x00 => three("add"),
                0x01 => three("sub"),
                0x02 => three("mul"),
                0x03 => three("div"),
                0x04 => two("sqrt"),
                0x05 => two("abs"),
                0x06 => two("mov"),
                0x07 => two("neg"),
                0x08 => two("round.l"),
                0x09 => two("trunc.l"),
                0x0A => two("ceil.l"),
                0x0B => two("floor.l"),
                0x0C => two("round.w"),
                0x0D => two("trunc.w"),
                0x0E => two("ceil.w"),
                0x0F => two("floor.w"),
                0x20 => two("cvt.s"),
                0x21 => two("cvt.d"),
                0x24 => two("cvt.w"),
                0x25 => two("cvt.l"),
                0x30..=0x3F => {
                    let cond = [
                        "f", "un", "eq", "ueq", "olt", "ult", "ole", "ule", "sf", "ngle", "seq",
                        "ngl", "lt", "nge", "le", "ngt",
                    ][(funct & 15) as usize];
                    format!("c.{cond}.{f} $f{fs}, $f{ft}")
                }
                _ => format!(".word {w:#010x}"),
            }
        }
        _ => format!(".word {w:#010x}"),
    }
}
