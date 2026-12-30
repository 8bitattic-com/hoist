//! Assembly text, written into generated code as comments.

use crate::NAMES;
use hoist_isa_mips::{Chip, Fields, asm, branch_target};

/// Assembly text for the instruction word `w` at `pc`.
pub fn decode_asm(pc: u32, w: u32) -> String {
    if let Some(text) = asm(Chip::Vr4300, pc, w) {
        return text;
    }
    let f = Fields::of(w);
    let [rs, rt, rd] = [f.rs, f.rt, f.rd].map(|r| NAMES[r as usize]);
    let simm = f.imm as u16 as i16;
    let branch_to = branch_target(pc, w);
    let mem = |name: &str| format!("{name} {rt}, {simm}({rs})");
    let fmem = |name: &str| format!("{name} $f{}, {simm}({rs})", f.rt);
    let word = || format!(".word {w:#010x}");
    match f.op {
        0x00 => {
            let n = w & 63;
            match n {
                0x38 | 0x3A | 0x3B | 0x3C | 0x3E | 0x3F => {
                    let name = ["dsll", "", "dsrl", "dsra", "dsll32", "", "dsrl32", "dsra32"]
                        [(n & 7) as usize];
                    format!("{name} {rd}, {rt}, {}", f.sa)
                }
                0x14 | 0x16 | 0x17 => {
                    let name = ["dsllv", "", "dsrlv", "dsrav"][(n & 3) as usize];
                    format!("{name} {rd}, {rt}, {rs}")
                }
                0x0F => "sync".into(),
                0x1C..=0x1F => {
                    let name = ["dmult", "dmultu", "ddiv", "ddivu"][(n & 3) as usize];
                    format!("{name} {rs}, {rt}")
                }
                0x2C..=0x2F => {
                    let name = ["dadd", "daddu", "dsub", "dsubu"][(n & 3) as usize];
                    format!("{name} {rd}, {rs}, {rt}")
                }
                0x30..=0x34 | 0x36 => {
                    let name = ["tge", "tgeu", "tlt", "tltu", "teq", "", "tne"][(n & 7) as usize];
                    format!("{name} {rs}, {rt}")
                }
                _ => word(),
            }
        }
        0x01 => {
            let name = match f.rt {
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
                        ["tgei", "tgeiu", "tlti", "tltiu", "teqi", "", "tnei"][(f.rt & 7) as usize];
                    return format!("{name} {rs}, {simm}");
                }
                _ => return word(),
            };
            format!("{name} {rs}, {branch_to:#x}")
        }
        0x14 | 0x15 => {
            let name = if f.op == 0x14 { "beql" } else { "bnel" };
            format!("{name} {rs}, {rt}, {branch_to:#x}")
        }
        0x16 | 0x17 => {
            let name = if f.op == 0x16 { "blezl" } else { "bgtzl" };
            format!("{name} {rs}, {branch_to:#x}")
        }
        0x10 if w & (1 << 25) != 0 => match w & 63 {
            0x01 => "tlbr".into(),
            0x02 => "tlbwi".into(),
            0x06 => "tlbwr".into(),
            0x08 => "tlbp".into(),
            0x18 => "eret".into(),
            _ => word(),
        },
        0x10 => {
            let name = match f.rs {
                0 => "mfc0",
                1 => "dmfc0",
                4 => "mtc0",
                5 => "dmtc0",
                _ => return word(),
            };
            format!("{name} {rt}, ${}", f.rd)
        }
        0x11 => cop1(w, rt, branch_to),
        0x18 => format!("daddi {rt}, {rs}, {simm}"),
        0x19 => format!("daddiu {rt}, {rs}, {simm}"),
        0x1A => mem("ldl"),
        0x1B => mem("ldr"),
        0x2C => mem("sdl"),
        0x2D => mem("sdr"),
        0x2F => format!("cache {:#x}, {simm}({rs})", f.rt),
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
    let Fields {
        rs: fmt,
        rt: ft,
        rd: fs,
        sa: fd,
        ..
    } = Fields::of(w);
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
