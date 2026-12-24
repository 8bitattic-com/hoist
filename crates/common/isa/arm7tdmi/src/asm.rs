//! Assembly text, for the comments in generated code.

use crate::NAMES;

const CONDITIONS: [&str; 16] = [
    "eq", "ne", "cs", "cc", "mi", "pl", "vs", "vc", "hi", "ls", "ge", "lt", "gt", "le", "", "nv",
];
const SHIFTS: [&str; 4] = ["lsl", "lsr", "asr", "ror"];
const ALU: [&str; 16] = [
    "and", "eor", "sub", "rsb", "add", "adc", "sbc", "rsc", "tst", "teq", "cmp", "cmn", "orr",
    "mov", "bic", "mvn",
];

fn reg(w: u32, at: u32) -> &'static str {
    NAMES[(w >> at & 15) as usize]
}

const fn bit(w: u32, n: u32) -> bool {
    w >> n & 1 != 0
}

/// The registers in `list`, a bit each.
fn registers(list: u32) -> String {
    let names: Vec<&str> = (0..16)
        .filter(|&r| bit(list, r))
        .map(|r| NAMES[r as usize])
        .collect();
    format!("{{{}}}", names.join(", "))
}

/// Register `rm` with its shift, bits 0 to 11 of `w`.
fn shifted(w: u32) -> String {
    let (rm, kind) = (reg(w, 0), w >> 5 & 3);
    if bit(w, 4) {
        return format!("{rm}, {} {}", SHIFTS[kind as usize], reg(w, 8));
    }
    match (kind, w >> 7 & 31) {
        (0, 0) => rm.into(),
        (3, 0) => format!("{rm}, rrx"),
        (_, n) => format!(
            "{rm}, {} #{}",
            SHIFTS[kind as usize],
            if n == 0 { 32 } else { n }
        ),
    }
}

/// A single transfer's address.
fn address(w: u32, offset: &str) -> String {
    let (rn, sign) = (reg(w, 16), if bit(w, 23) { "" } else { "-" });
    let offset = match offset.strip_prefix('#') {
        Some(n) => format!("#{sign}{n}"),
        None => format!("{sign}{offset}"),
    };
    match (bit(w, 24), bit(w, 21)) {
        (true, false) => format!("[{rn}, {offset}]"),
        (true, true) => format!("[{rn}, {offset}]!"),
        (false, _) => format!("[{rn}], {offset}"),
    }
}

/// Assembly text for the ARM instruction `w` at `pc`.
pub fn arm_asm(pc: u32, w: u32) -> String {
    let c = CONDITIONS[(w >> 28) as usize];
    let s = if bit(w, 20) { "s" } else { "" };
    let (rn, rd, rs, rm) = (reg(w, 16), reg(w, 12), reg(w, 8), reg(w, 0));
    match w >> 25 & 7 {
        0 if w & 0x0FFF_FFD0 == 0x012F_FF10 => format!("bx{c} {rm}"),
        0 if w & 0x90 == 0x90 => match (w >> 5 & 3, w >> 23 & 3) {
            (0, 0) if bit(w, 21) => format!("mla{c}{s} {rn}, {rm}, {rs}, {rd}"),
            (0, 0) => format!("mul{c}{s} {rn}, {rm}, {rs}"),
            (0, 1) => {
                let sign = if bit(w, 22) { "s" } else { "u" };
                let op = if bit(w, 21) { "mlal" } else { "mull" };
                format!("{sign}{op}{c}{s} {rd}, {rn}, {rm}, {rs}")
            }
            (0, _) => {
                let b = if bit(w, 22) { "b" } else { "" };
                format!("swp{c}{b} {rd}, {rm}, [{rn}]")
            }
            (kind, _) => {
                let op = if bit(w, 20) { "ldr" } else { "str" };
                let size = ["", "h", "sb", "sh"][kind as usize];
                let offset = if bit(w, 22) {
                    format!("#{:#x}", (w >> 4 & 0xF0) | (w & 15))
                } else {
                    rm.into()
                };
                format!("{op}{c}{size} {rd}, {}", address(w, &offset))
            }
        },
        0 | 1 if w >> 23 & 3 == 2 && !bit(w, 20) => {
            let psr = if bit(w, 22) { "spsr" } else { "cpsr" };
            if !bit(w, 21) {
                return format!("mrs{c} {rd}, {psr}");
            }
            let fields: String = (0..4)
                .filter(|&k| bit(w, 16 + k))
                .map(|k| ['c', 'x', 's', 'f'][k as usize])
                .collect();
            let v = if bit(w, 25) {
                format!("#{:#x}", (w & 0xFF).rotate_right((w >> 8 & 15) * 2))
            } else {
                rm.into()
            };
            format!("msr{c} {psr}_{fields}, {v}")
        }
        0 | 1 => {
            let op = w >> 21 & 15;
            let name = ALU[op as usize];
            let y = if bit(w, 25) {
                format!("#{:#x}", (w & 0xFF).rotate_right((w >> 8 & 15) * 2))
            } else {
                shifted(w)
            };
            match op {
                8..=11 => format!("{name}{c} {rn}, {y}"),
                13 | 15 => format!("{name}{c}{s} {rd}, {y}"),
                _ => format!("{name}{c}{s} {rd}, {rn}, {y}"),
            }
        }
        2 | 3 if !(bit(w, 25) && bit(w, 4)) => {
            let op = if bit(w, 20) { "ldr" } else { "str" };
            let b = if bit(w, 22) { "b" } else { "" };
            let offset = if bit(w, 25) {
                shifted(w)
            } else {
                format!("#{:#x}", w & 0xFFF)
            };
            format!("{op}{c}{b} {rd}, {}", address(w, &offset))
        }
        4 => {
            let op = if bit(w, 20) { "ldm" } else { "stm" };
            let how = ["da", "ia", "db", "ib"][(w >> 23 & 3) as usize];
            let back = if bit(w, 21) { "!" } else { "" };
            let user = if bit(w, 22) { "^" } else { "" };
            format!("{op}{c}{how} {rn}{back}, {}{user}", registers(w & 0xFFFF))
        }
        5 => {
            let to = pc
                .wrapping_add(8)
                .wrapping_add((((w << 8) as i32) >> 6) as u32);
            format!("b{}{c} {to:#x}", if bit(w, 24) { "l" } else { "" })
        }
        7 if bit(w, 24) => format!("swi{c} {:#x}", w & 0xFF_FFFF),
        _ => format!(".word {w:#010x}"),
    }
}

/// Assembly text for the Thumb instruction `w` at `pc`.
pub fn thumb_asm(pc: u32, w: u32) -> String {
    let low = |at: u32| NAMES[(w >> at & 7) as usize];
    let (rd, rs, rn, r8) = (low(0), low(3), low(6), low(8));
    let imm5 = w >> 6 & 31;
    let imm8 = w & 0xFF;
    match w >> 12 {
        0 | 1 if w >> 11 != 3 => {
            let n = if imm5 == 0 && w >> 11 != 0 { 32 } else { imm5 };
            format!("{}s {rd}, {rs}, #{n}", SHIFTS[(w >> 11) as usize])
        }
        1 => {
            let op = if bit(w, 9) { "sub" } else { "add" };
            if bit(w, 10) {
                format!("{op}s {rd}, {rs}, #{}", w >> 6 & 7)
            } else {
                format!("{op}s {rd}, {rs}, {rn}")
            }
        }
        2 | 3 => {
            let op = ["movs", "cmp", "adds", "subs"][(w >> 11 & 3) as usize];
            format!("{op} {r8}, #{imm8:#x}")
        }
        4 if w >> 10 == 0b010000 => {
            let op = [
                "ands", "eors", "lsls", "lsrs", "asrs", "adcs", "sbcs", "rors", "tst", "negs",
                "cmp", "cmn", "orrs", "muls", "bics", "mvns",
            ][(w >> 6 & 15) as usize];
            format!("{op} {rd}, {rs}")
        }
        4 if w >> 10 == 0b010001 => {
            let (rd, rs) = (NAMES[(w & 7 | w >> 4 & 8) as usize], reg(w, 3));
            match w >> 8 & 3 {
                0 => format!("add {rd}, {rs}"),
                1 => format!("cmp {rd}, {rs}"),
                2 => format!("mov {rd}, {rs}"),
                _ => format!("bx {rs}"),
            }
        }
        4 => {
            let at = (pc.wrapping_add(4) & !3).wrapping_add(imm8 << 2);
            format!("ldr {r8}, [{at:#x}]")
        }
        5 => {
            let op = [
                "str", "strh", "strb", "ldrsb", "ldr", "ldrh", "ldrb", "ldrsh",
            ][(w >> 9 & 7) as usize];
            format!("{op} {rd}, [{rs}, {rn}]")
        }
        6..=8 => {
            let op = if bit(w, 11) { "ldr" } else { "str" };
            let (size, scale) = [("", 2), ("b", 0), ("h", 1)][(w >> 12) as usize - 6];
            format!("{op}{size} {rd}, [{rs}, #{:#x}]", imm5 << scale)
        }
        9 => {
            let op = if bit(w, 11) { "ldr" } else { "str" };
            format!("{op} {r8}, [sp, #{:#x}]", imm8 << 2)
        }
        10 => {
            let base = if bit(w, 11) { "sp" } else { "pc" };
            format!("add {r8}, {base}, #{:#x}", imm8 << 2)
        }
        11 if w >> 8 & 15 == 0 => {
            let op = if bit(w, 7) { "sub" } else { "add" };
            format!("{op} sp, #{:#x}", (w & 0x7F) << 2)
        }
        11 if w >> 9 & 3 == 2 => {
            let (op, extra) = if bit(w, 11) {
                ("pop", 15)
            } else {
                ("push", 14)
            };
            format!("{op} {}", registers(imm8 | (w >> 8 & 1) << extra))
        }
        12 => {
            let op = if bit(w, 11) { "ldm" } else { "stm" };
            format!("{op} {r8}!, {}", registers(imm8))
        }
        13 if w >> 8 & 15 == 15 => format!("swi {imm8:#x}"),
        13 if w >> 8 & 15 < 14 => {
            let to = pc
                .wrapping_add(4)
                .wrapping_add((w as u8 as i8 as i32 as u32) << 1);
            format!("b{} {to:#x}", CONDITIONS[(w >> 8 & 15) as usize])
        }
        14 if !bit(w, 11) => {
            let to = pc
                .wrapping_add(4)
                .wrapping_add((((w << 21) as i32) >> 20) as u32);
            format!("b {to:#x}")
        }
        15 => format!("bl {} half", if bit(w, 11) { "second" } else { "first" }),
        _ => format!(".hword {w:#06x}"),
    }
}
