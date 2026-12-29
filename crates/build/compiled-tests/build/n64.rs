//! Two made up Nintendo 64 games. One is random FPU instructions, which it runs over
//! and over. Each pass takes other numbers, special ones
//! among them, in other rounding modes and with registers in pairs or not. The
//! FPU is often unusable: the exception that raises makes it usable again.
//!
//! In the other the RSP keeps loading a word the CPU keeps changing, and adds
//! up what it saw, so that the sum shows when each ran.

use crate::random::Random;

const INSTRUCTIONS: u32 = 6000;
/// Where the game is loaded, and what exceptions go to.
const ENTRY: u32 = 0x8000_0400;
const VECTOR: u32 = 0x8000_0180;
/// The numbers, and where results are stored: 32 KiB each.
const NUMBERS: u32 = 0x8008_0000;
const RESULTS: u32 = 0x8009_0000;
const COUNT: u32 = 0x1000;

// Registers: random ones, the numbers this pass takes, the results, the pass,
// and the exception handler's.
const ANY: u32 = 2;
const FROM: u32 = 8;
const TO: u32 = 9;
const PASS: u32 = 10;
const STATUS: u32 = 11;
const K0: u32 = 26;
const K1: u32 = 27;

const CU1: u32 = 1 << 29;
const FR: u32 = 1 << 26;

const fn special(function: u32, rs: u32, rt: u32, rd: u32) -> u32 {
    rs << 21 | rt << 16 | rd << 11 | function
}

const fn immediate(op: u32, rs: u32, rt: u32, v: u32) -> u32 {
    op << 26 | rs << 21 | rt << 16 | v & 0xFFFF
}

const fn cop1(rs: u32, rt: u32, fs: u32) -> u32 {
    0x11 << 26 | rs << 21 | rt << 16 | fs << 11
}

/// `mtc0 rt, status`, and back.
const fn set_status(rt: u32) -> u32 {
    0x4080_6000 | rt << 16
}

const fn set(reg: u32, v: u32) -> [u32; 2] {
    [
        immediate(0x0F, 0, reg, v >> 16),
        immediate(0x0D, reg, reg, v),
    ]
}

/// What a pass may start from: random bits, or a number that is special to
/// some instruction, as either format or an integer.
fn number(r: &mut Random) -> u64 {
    let bits = (r.next() as u64) << 32 | r.next() as u64;
    let sign = r.next() & 1 << 31;
    let singles = [
        0.0,
        1.0,
        0.5,
        1.5,
        2.5,
        f32::MIN_POSITIVE,
        f32::MAX,
        f32::INFINITY,
        2147483648.0,
        9.223_372e18,
    ];
    let doubles = [
        0.0,
        1.0,
        0.5,
        2.5,
        1.0 + 1e-9,
        1e300,
        f64::MIN_POSITIVE,
        f64::MAX,
        f64::INFINITY,
        2147483647.5,
        2147483648.0,
        9.223372036854775e18,
    ];
    let single = |r: &mut Random| (r.pick(&singles).to_bits() + r.next() % 3) | sign;
    match r.next() % 8 {
        0 => bits,
        // Denormals and NaNs of both kinds.
        1 => bits & 0x807F_FFFF_807F_FFFF,
        2 => bits | 0x7F80_0000_7F80_0000,
        3 | 4 => (single(r) as u64) << 32 | single(r) as u64,
        5 | 6 => (r.pick(&doubles).to_bits() + r.next() as u64 % 3) | (sign as u64) << 32,
        // Integers, small ones and near the ends.
        _ => ((bits as i64) >> (r.next() % 64)) as u64,
    }
}

/// A random instruction, or two.
fn instruction(r: &mut Random, out: &mut Vec<u32>) {
    let v = r.next();
    let (fd, fs, ft) = (v & 31, v >> 5 & 31, v >> 10 & 31);
    let reg = ANY + (v >> 15) % 6;
    let at = (v >> 17) % (COUNT / 4) * 2;
    match r.next() % 32 {
        // lwc1, ldc1, swc1, sdc1
        0..6 => out.push(immediate(0x31, FROM, ft, at * 4)),
        6..10 => out.push(immediate(0x35, FROM, ft, at * 4)),
        10 => out.push(immediate(0x39, TO, ft, at * 4)),
        11 => out.push(immediate(0x3D, TO, ft, at * 4)),
        // mfc1, dmfc1, cfc1, mtc1 and dmtc1
        12 => out.push(cop1(r.pick(&[0, 1]), reg, fs)),
        13 => out.push(cop1(2, reg, 31)),
        14 => out.push(cop1(r.pick(&[4, 5]), reg, fs)),
        // The condition, by a branch over an instruction or not, likely or
        // not, and the rounding mode.
        15..18 => out.extend([
            cop1(8, v >> 20 & 3, 0) | 2,
            immediate(0x09, reg, reg, v),
            immediate(0x09, reg, reg, 1),
        ]),
        18 => out.extend([immediate(0x0D, 0, reg, v >> 20 & 3), cop1(6, reg, 31)]),
        // Registers in pairs or not, and the FPU usable or not.
        19 => {
            let bits = r.pick(&[CU1, CU1 | FR, 0, FR]);
            out.extend(set(STATUS, bits));
            out.push(set_status(STATUS));
        }
        // Compares, conversions, and any function of any format.
        20..23 => out.push(cop1(r.pick(&[0x10, 0x11]), ft, fs) | 0x30 | v >> 20 & 15),
        23..25 => {
            let function = r.pick(&[0x20, 0x21, 0x24, 0x25]);
            out.push(cop1(r.pick(&[0x10, 0x11, 0x14, 0x15]), 0, fs) | fd << 6 | function);
        }
        25 => {
            let format = r.pick(&[0x10, 0x11, 0x14, 0x15]);
            out.push(cop1(format, ft, fs) | fd << 6 | v >> 20 & 63);
        }
        // Arithmetic, and rounding.
        _ => out.push(cop1(r.pick(&[0x10, 0x11]), ft, fs) | fd << 6 | v >> 20 & 15),
    }
}

/// The game's first MiB is loaded: its `code`, which is what runs, then `numbers`.
fn cart(code: Vec<u32>, numbers: impl Iterator<Item = u64>) -> Vec<u8> {
    let mut rom = vec![0; 0x1000];
    rom[..4].copy_from_slice(&[0x80, 0x37, 0x12, 0x40]);
    rom[8..12].copy_from_slice(&ENTRY.to_be_bytes());
    rom.extend(code.into_iter().flat_map(u32::to_be_bytes));
    rom.resize((NUMBERS - ENTRY) as usize + 0x1000, 0);
    rom.extend(numbers.flat_map(u64::to_be_bytes));
    rom.resize(0x10_1000, 0);
    rom
}

pub fn random() -> Vec<u8> {
    let r = &mut Random(0x1234_5678);
    let mut code = Vec::new();
    // The exception handler: make the FPU usable, and try again.
    let handler = [
        0x4000_6000 | K0 << 16,
        immediate(0x0F, 0, K1, CU1 >> 16),
        special(0x25, K0, K1, K0),
        set_status(K0),
        0x4200_0018,
        0,
    ];
    code.extend(set(K0, VECTOR));
    for (i, w) in handler.into_iter().enumerate() {
        code.extend(set(K1, w));
        code.push(immediate(0x2B, K0, K1, i as u32 * 4));
    }
    code.extend(set(STATUS, CU1 | FR));
    code.push(set_status(STATUS));
    code.push(immediate(0x09, 0, PASS, 0));
    // Each pass takes the numbers from one further on.
    let start = ENTRY + code.len() as u32 * 4;
    code.push(immediate(0x09, PASS, PASS, 1));
    code.push(immediate(0x0C, PASS, FROM, COUNT / 2 - 1));
    code.push(special(0, 0, FROM, FROM) | 3 << 6);
    code.extend(set(TO, NUMBERS));
    code.push(special(0x21, FROM, TO, FROM));
    code.extend(set(TO, RESULTS));
    for _ in 0..INSTRUCTIONS {
        instruction(r, &mut code);
        if !r.one_in(12) {
            continue;
        }
        // So that a block ends here.
        let next = ENTRY + code.len() as u32 * 4 + 8;
        code.extend([2 << 26 | (next & 0x0FFF_FFFF) >> 2, 0]);
    }
    code.extend([2 << 26 | (start & 0x0FFF_FFFF) >> 2, 0]);

    cart(code, (0..COUNT).map(|_| number(r)))
}

/// Store `words` from `to` on.
fn copy(code: &mut Vec<u32>, to: u32, words: &[u32]) {
    code.extend(set(K0, to));
    for (i, &w) in words.iter().enumerate() {
        code.extend(set(K1, w));
        code.push(immediate(0x2B, K0, K1, i as u32 * 4));
    }
}

pub fn side_by_side() -> Vec<u8> {
    // The CPU's registers: the word and where it is, some code, and the SP's registers.
    const WORD: u32 = 8;
    const AT: u32 = 9;
    const CODE: u32 = 10;
    const SP: u32 = 13;
    const T: u32 = 12;
    const MTC0: u32 = 0x4080_0000;
    const SW: u32 = 0x2B;
    const LW: u32 = 0x23;
    const ADDIU: u32 = 0x09;
    let r = &mut Random(0x1234_5678);
    let mut code = Vec::new();
    // Exceptions: go on after a `syscall`, and end the RSP's interrupt.
    copy(
        &mut code,
        VECTOR,
        &[
            0x4000_6800 | K0 << 16, // mfc0 k0, cause
            immediate(0x0C, K0, K0, 0x7C),
            immediate(0x05, K0, 0, 4), // bne to `mfc0`
            immediate(ADDIU, 0, K1, 8),
            immediate(SW, SP, K1, 0x10),
            0x4200_0018, // eret
            0,
            0x4000_7000 | K0 << 16, // mfc0 k0, epc
            immediate(ADDIU, K0, K0, 4),
            MTC0 | K0 << 16 | 14 << 11,
            0x4200_0018,
            0,
        ],
    );
    // The microcode: load the word, add it up, and interrupt the CPU now and then.
    copy(
        &mut code,
        0xA400_1000,
        &[
            immediate(0x0F, 0, 1, (NUMBERS & 0xFF_FFFF) >> 16),
            immediate(ADDIU, 0, 2, 7),
            immediate(ADDIU, 0, 6, 1 << 4),
            MTC0,
            MTC0 | 1 << 16 | 1 << 11,
            MTC0 | 2 << 16 | 2 << 11,
            immediate(LW, 0, 4, 0),
            special(0, 0, 3, 7) | 5 << 6,
            special(0x21, 3, 7, 3),
            special(0x26, 3, 4, 3),
            immediate(ADDIU, 5, 5, 1),
            immediate(0x0C, 5, 7, 63),
            immediate(0x05, 7, 0, 0u32.wrapping_sub(10)),
            immediate(SW, 0, 3, 16),
            MTC0 | 6 << 16 | 4 << 11,
            2 << 26 | 3,
            0,
        ],
    );
    code.extend(set(AT, NUMBERS));
    code.extend(set(SP, 0xA404_0000));
    // Interrupts from the SP, and start it.
    code.extend(set(T, 0xA430_0000));
    code.push(immediate(ADDIU, 0, K1, 2));
    code.push(immediate(SW, T, K1, 0x0C));
    // The VI's each field too, but only the MI hears of those.
    code.extend(set(T, 0xA440_0000));
    code.push(immediate(ADDIU, 0, K1, 200));
    code.push(immediate(SW, T, K1, 0x0C));
    code.extend(set(STATUS, CU1 | FR | 1 << 10 | 1));
    code.push(set_status(STATUS));
    code.push(immediate(ADDIU, 0, K1, 1));
    code.push(immediate(SW, SP, K1, 0x10));
    let start = ENTRY + code.len() as u32 * 4;
    code.extend(set(CODE, start));
    for _ in 0..INSTRUCTIONS {
        let v = r.next();
        match v >> 8 & 63 {
            // What the hardware needn't be looked at for: another of
            // coprocessor 0's registers, a TLB command, an exception, and a
            // store to code, which stays as it was.
            0 => code.push(MTC0 | WORD << 16 | 14 << 11),
            1 => code.push(0x4200_0008),
            2 => code.push(0x0000_000C),
            3 | 4 => code.extend([immediate(LW, CODE, T, 0), immediate(SW, CODE, T, 0)]),
            // What it is: the SP's status.
            5 => code.push(immediate(LW, SP, T, 0x10)),
            6 | 7 => code.push(cop1(4, WORD, 0)),
            8..11 => {
                let next = ENTRY + code.len() as u32 * 4 + 8;
                code.extend([2 << 26 | (next & 0x0FFF_FFFF) >> 2, 0]);
            }
            _ => code.extend([
                immediate(ADDIU, WORD, WORD, v >> 16),
                immediate(SW, AT, WORD, 0),
            ]),
        }
    }
    code.extend([2 << 26 | (start & 0x0FFF_FFFF) >> 2, 0]);
    cart(code, std::iter::empty())
}
