//! Made up Nintendo 64 games.
//!
//! [`random`] is random FPU instructions, which it runs over and over. Each
//! pass takes other numbers, special ones among them, in other rounding modes
//! and with registers in pairs or not. The FPU is often unusable: the exception
//! that raises makes it usable again.
//!
//! In [`side_by_side`] the RSP keeps loading a word the CPU keeps changing, and
//! adds up what it saw, so that the sum shows when each ran.
//!
//! [`mapped`] runs code the TLB maps, and keeps changing where to. [`moved`]
//! loads code to one address after another, relocated for each. [`sram`],
//! [`flash`] and [`eeprom`] save, load that back, and count how long they wait.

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
    const MTC0: u32 = 0x4080_0000;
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

// The registers of the rest: what they compute in, ANY and the five after it,
// some of their own, and the return address.
const T: u32 = 12;
const AT: u32 = 13;
const POLLS: u32 = 14;
const SUM: u32 = 16;
const CALL: u32 = 25;
const RA: u32 = 31;

const LUI: u32 = 0x0F;
const ADDIU: u32 = 0x09;
const ANDI: u32 = 0x0C;
const XORI: u32 = 0x0E;
const BNE: u32 = 0x05;
const LW: u32 = 0x23;
const SW: u32 = 0x2B;
const ADDU: u32 = 0x21;
const XOR: u32 = 0x26;
const ERET: u32 = 0x4200_0018;
const TLBWI: u32 = 0x4200_0002;

// Coprocessor 0's registers.
const INDEX: u32 = 0;
const ENTRY_LO0: u32 = 2;
const ENTRY_LO1: u32 = 3;
const PAGE_MASK: u32 = 5;
const ENTRY_HI: u32 = 10;

const fn mtc0(rt: u32, rd: u32) -> u32 {
    0x4080_0000 | rt << 16 | rd << 11
}

/// A jump by `op`, `J` or `JAL`, to `to`.
const fn jump(op: u32, to: u32) -> u32 {
    op << 26 | (to & 0x0FFF_FFFF) >> 2
}
const J: u32 = 2;
const JAL: u32 = 3;
const JR_RA: u32 = special(0x08, RA, 0, 0);

/// Integer arithmetic on ANY and the five after it.
fn arithmetic(r: &mut Random) -> u32 {
    let v = r.next();
    let (d, s, t) = (ANY + v % 6, ANY + (v >> 4) % 6, ANY + (v >> 8) % 6);
    match r.next() % 8 {
        0 => special(0x23, s, t, d),              // subu
        1 => special(0x2B, s, t, d),              // sltu
        2 => special(0, 0, t, d) | (v & 31) << 6, // sll
        3 | 4 => special(XOR, s, t, d),
        5 => immediate(XORI, s, d, v >> 16),
        6 => immediate(ADDIU, s, d, v >> 16),
        _ => special(ADDU, s, t, d),
    }
}

/// Call the code at `at`, and add up what it computed: nothing computes with
/// the sum, which could undo it. The next starts from another number.
fn call(code: &mut Vec<u32>, at: u32) {
    code.extend(set(CALL, at));
    code.extend([special(0x09, CALL, 0, RA), 0]); // jalr
    for reg in ANY..ANY + 6 {
        code.push(special(ADDU, SUM, reg, SUM));
    }
    code.push(special(ADDU, ANY, RA, ANY));
}

/// Store `v` at `at`.
fn store(code: &mut Vec<u32>, at: u32, v: u32) {
    code.extend(set(AT, at));
    code.extend(set(T, v));
    code.push(immediate(SW, AT, T, 0));
}

/// Write `v` to coprocessor 0's register `rd`.
fn control(code: &mut Vec<u32>, rd: u32, v: u32) {
    code.extend(set(T, v));
    code.push(mtc0(T, rd));
}

/// Where the next instruction of `code` is.
fn here(code: &[u32]) -> u32 {
    ENTRY + code.len() as u32 * 4
}

/// `cart`, with `data` at `at` too.
fn cart_with(code: Vec<u32>, at: u32, data: &[u32]) -> Vec<u8> {
    let mut rom = cart(code, std::iter::empty());
    let from = 0x1000 + (at - ENTRY) as usize;
    for (at, w) in (from..).step_by(4).zip(data) {
        rom[at..at + 4].copy_from_slice(&w.to_be_bytes());
    }
    rom
}

/// Pages of code, each with a few routines, run at addresses that the TLB maps
/// to any of them. The last routine goes on into the next page. Which page
/// is where changes all the time: by the exception for an address without an
/// entry, by the code between calls, and by a routine that changes where it is
/// itself. A store changes an instruction of one page each time round.
///
/// No address has more code than is compiled for it: six pages, two of them
/// twice, and what the store makes.
pub fn mapped() -> Vec<u8> {
    const STEPS: u32 = 500;
    const PAGE: u32 = 0x1000;
    const PAGES: u32 = 8;
    const DIFFERENT: usize = 6;
    /// The page a store changes.
    const CHANGED: u32 = 3;
    /// Where the pages are, and the entries for the exception to write.
    const CODE: u32 = 0x8004_0000;
    const TABLE: u32 = 0x8007_0000;
    /// Pairs of pages, whose entry has the number of the address's bits 13 and
    /// 14, and one of 16 KiB pages.
    const PAIRS: [u32; 4] = [0x0040_0000, 0x0040_2000, 0x7F00_4000, 0xE000_6000];
    const LARGE: u32 = 0x0055_0000;
    /// The routine that writes a TLB entry, the one a store changes, and the
    /// one that goes on into the next page.
    const WRITES: u32 = 0x600;
    const WRITES_AT: u32 = WRITES + 4;
    const CHANGES: u32 = 0x300;
    const LAST: u32 = 0xFC0;
    let r = &mut Random(0x0246_8ACE);

    let mut pages = Vec::new();
    for page in 0..DIFFERENT as u32 {
        for word in 0..PAGE / 4 {
            let at = word * 4;
            pages.push(match at {
                WRITES_AT => TLBWI,
                0xFFC if page & 1 == 0 => immediate(0x04, 0, 0, 4), // beq
                LAST.. => arithmetic(r),
                0x700.. => 0,
                _ => match at & 0xFF {
                    0..0x30 | 0x34 => arithmetic(r),
                    0x30 => JR_RA,
                    _ => 0,
                },
            });
        }
    }

    pages.extend_from_within(..(PAGES as usize - DIFFERENT) * PAGE as usize / 4);

    let mut code = Vec::new();
    // The entry for the page: its number, then what the table has.
    copy(
        &mut code,
        0x8000_0000,
        &[
            0x4000_0000 | K0 << 16 | ENTRY_HI << 11, // mfc0
            special(0x02, 0, K0, K0) | 13 << 6,      // srl
            immediate(ANDI, K0, K0, 3),
            mtc0(K0, INDEX),
            special(0, 0, K0, K0) | 3 << 6, // sll
            immediate(LUI, 0, K1, TABLE >> 16),
            special(ADDU, K1, K0, K1),
            immediate(LW, K1, K0, 0),
            mtc0(K0, ENTRY_LO0),
            immediate(LW, K1, K0, 4),
            mtc0(K0, ENTRY_LO1),
            mtc0(0, PAGE_MASK),
            immediate(ADDIU, PASS, PASS, 1),
            TLBWI,
            ERET,
            0,
        ],
    );
    control(&mut code, 12, CU1 | FR);
    // Cached, writable and valid; and global, for the last two pairs.
    let low = |page: u32, pair: usize| {
        ((CODE + page * PAGE) & 0x1FFF_FFFF) >> 6 | 3 << 3 | 6 | (pair >= 2) as u32
    };
    for (pair, _) in PAIRS.iter().enumerate() {
        for half in 0..2 {
            let at = TABLE + pair as u32 * 8 + half * 4;
            store(&mut code, at, low(pair as u32 * 2 + half, pair));
        }
    }
    let large = |code: &mut Vec<u32>, first: u32| {
        control(code, INDEX, 4);
        control(code, PAGE_MASK, 0x6000);
        control(code, ENTRY_HI, LARGE);
        control(code, ENTRY_LO0, low(first * 4, 2));
        control(code, ENTRY_LO1, low((first ^ 1) * 4, 2));
        code.push(TLBWI);
        control(code, PAGE_MASK, 0);
    };
    let start = here(&code);
    large(&mut code, 0);
    // addiu SUM,SUM,the pass & 1
    code.push(immediate(ADDIU, POLLS, POLLS, 1));
    code.push(immediate(ANDI, POLLS, T, 1));
    code.push(immediate(LUI, 0, AT, immediate(ADDIU, SUM, SUM, 0) >> 16));
    code.push(special(ADDU, T, AT, T));
    code.extend(set(AT, CODE + CHANGED * PAGE + CHANGES));
    code.push(immediate(SW, AT, T, 0));
    for _ in 0..STEPS {
        let routine = r.pick(&[0, 0x100, 0x200, CHANGES, 0x400, 0x500, LAST, LAST]);
        let pair = r.next() as usize % 4;
        let at = PAIRS[pair] + r.next() % 2 * PAGE;
        match r.next() % 16 {
            // Another two pages for a pair, by the exception or right now, or
            // by the code that is there.
            0..5 => {
                let new = [r.next() % PAGES, r.next() % PAGES].map(|page| low(page, pair));
                for (half, new) in (0..).zip(new) {
                    store(&mut code, TABLE + pair as u32 * 8 + half * 4, new);
                }
                let how = r.next() % 3;
                // An address that is never looked for.
                let none = 0x8000_0000 + pair as u32 * 0x2000;
                let hi = if how == 0 { none } else { PAIRS[pair] };
                control(&mut code, INDEX, pair as u32);
                control(&mut code, ENTRY_HI, hi | (r.next() % 2));
                control(&mut code, ENTRY_LO0, new[0]);
                control(&mut code, ENTRY_LO1, new[1]);
                if how == 2 {
                    call(&mut code, at + WRITES);
                } else {
                    code.push(TLBWI);
                }
            }
            // Other addresses without an entry: another process's.
            5 => control(&mut code, ENTRY_HI, r.next() % 2),
            6 => large(&mut code, r.next() % 2),
            7..11 => call(&mut code, LARGE + r.next() % 8 * PAGE + routine),
            _ => call(&mut code, at + routine),
        }
    }
    code.extend([jump(J, start), 0]);
    assert!(here(&code) < CODE, "too many steps");
    cart_with(code, CODE, &pages)
}

/// A routine linked to run at `base`, the same for each but for its addresses:
/// it has a loop, jumps and calls within it, a call of `far`, and data that
/// it loads and stores.
fn routine(seed: u32, base: u32, far: u32) -> Vec<u32> {
    const KEPT: u32 = 24;
    const TIMES: u32 = 15;
    const WORDS: u32 = 80;
    const DATA: u32 = WORDS - 4;
    const INNER: u32 = 56;
    let r = &mut Random(seed);
    let at = |word: u32| base + word * 4;
    let mut code = vec![arithmetic(r), special(0x25, RA, 0, KEPT)]; // move
    let some = |code: &mut Vec<u32>, r: &mut Random, n: u32| {
        code.extend((0..n).map(|_| arithmetic(r)));
    };
    some(&mut code, r, 5);
    for (op, word) in [(LW, 0), (SW, 1), (LW, 2)] {
        // An address in two halves, the low one of either sign.
        let data = at(DATA + word);
        let reg = ANY + r.next() % 6;
        code.push(immediate(LUI, 0, T, (data + 0x8000) >> 16));
        some(&mut code, r, 1);
        code.push(immediate(op, T, reg, data));
    }
    code.push(immediate(ADDIU, 0, TIMES, 5));
    some(&mut code, r, 4);
    code.push(immediate(ADDIU, TIMES, TIMES, 0u32.wrapping_sub(1)));
    code.push(immediate(BNE, TIMES, 0, 0u32.wrapping_sub(6)));
    some(&mut code, r, 1);
    code.push(jump(JAL, at(INNER)));
    some(&mut code, r, 3);
    code.push(jump(J, at(code.len() as u32 + 5)));
    some(&mut code, r, 6);
    code.push(jump(JAL, far));
    some(&mut code, r, 2);
    code.extend([special(0x25, KEPT, 0, RA), JR_RA]);
    some(&mut code, r, 1);
    assert!(code.len() <= INNER as usize);
    code.resize(INNER as usize, 0);
    some(&mut code, r, 5);
    code.push(JR_RA);
    some(&mut code, r, 1);
    code.resize(DATA as usize, 0);
    code.extend((0..4).map(|_| r.next()));
    code
}

/// Three routines, each loaded to many addresses over and over, linked for
/// where it goes, and called there by both of the segments the TLB doesn't map.
/// Half of the places have room for one and part of the next, which has another.
/// A store now and then changes the first one, where there is more room.
pub fn moved() -> Vec<u8> {
    const STEPS: u32 = 400;
    const PLACES: u32 = 24;
    /// How many of them have little room.
    const TIGHT: u32 = 12;
    const ROUTINES: u32 = 3;
    /// Where they are, linked for each place.
    const LINKED: u32 = 0x8004_0000;
    let r = &mut Random(0x1122_3344);
    let mut code = Vec::new();
    control(&mut code, 12, CU1 | FR);
    // Over what comes next, once that is known.
    let over = code.len();
    code.extend([0, 0]);
    // Copy T words from FROM to TO: the first call's.
    let load = here(&code);
    code.extend([
        immediate(LW, FROM, AT, 0),
        immediate(ADDIU, FROM, FROM, 4),
        immediate(SW, TO, AT, 0),
        immediate(ADDIU, T, T, 0u32.wrapping_sub(1)),
        immediate(BNE, T, 0, 0u32.wrapping_sub(5)),
        immediate(ADDIU, TO, TO, 4),
        JR_RA,
        0,
    ]);
    // What each calls that doesn't move: add up the address this is at, by
    // the segment it was called from.
    let far = here(&code);
    code.extend([
        special(0x25, RA, 0, T),     // move
        immediate(0x01, 0, 0x11, 1), // bgezal zero, past the next
        0,
        special(ADDU, ANY, RA, ANY),
        special(0x08, T, 0, 0), // jr
        arithmetic(r),
    ]);
    code[over] = jump(J, here(&code));

    let places: Vec<u32> = (0..PLACES)
        .map(|n| {
            let near = r.pick(&[0x20, 0x100]);
            let at = match n {
                0..TIGHT => n / 2 * 0x2000 + n % 2 * near,
                _ => n * 0x2000 + r.next() % 64 * 4,
            };
            let at = 0x8030_0000 + at + r.next() % 8 * 4;
            at | r.pick(&[0, 0, 0, 0x2000_0000])
        })
        .collect();
    let linked: Vec<Vec<u32>> = (0..PLACES * ROUTINES)
        .map(|n| routine(0x5EED + n % ROUTINES, places[(n / ROUTINES) as usize], far))
        .collect();
    let words = linked[0].len() as u32;

    let start = here(&code);
    for _ in 0..STEPS {
        let place = r.next() % PLACES;
        let at = places[place as usize];
        let tight = place < TIGHT;
        let routine = if tight { place } else { r.next() } % ROUTINES;
        let from = LINKED + (place * ROUTINES + routine) * words * 4;
        code.extend(set(FROM, from));
        code.extend(set(TO, at));
        code.push(immediate(ADDIU, 0, T, words));
        code.extend([jump(JAL, load), 0]);
        call(&mut code, at);
        if !tight && routine == 0 && r.one_in(3) {
            store(&mut code, at, 0x2442_0001); // addiu
            call(&mut code, at);
        }
        if r.one_in(4) {
            call(&mut code, at ^ 0x2000_0000);
        }
    }
    code.extend([jump(J, start), 0]);
    assert!(here(&code) < LINKED, "too many steps");
    cart_with(code, LINKED, &linked.concat())
}

/// What the games that save load from and to in RDRAM.
const BUFFER: u32 = 0x8010_0000;
const LOADED: u32 = 0x8011_0000;
/// The cart's save memory, as DMA has it and as the CPU does.
const DOMAIN_2: u32 = 0x0800_0000;
const CPU_DOMAIN_2: u32 = 0xA800_0000;

/// Read `at` until none of `bits` is set there, or (`until`) one is, and count.
fn wait(code: &mut Vec<u32>, at: u32, bits: u32, until: bool) {
    code.extend(set(AT, at));
    code.extend([
        immediate(LW, AT, T, 0),
        immediate(ADDIU, POLLS, POLLS, 1),
        immediate(ANDI, T, T, bits),
        immediate(if until { 0x04 } else { BNE }, T, 0, 0u32.wrapping_sub(4)),
        0,
    ]);
}

/// Copy `len` bytes from RDRAM at `ram` to the address in `T` in the cart, or
/// back, and wait until that is done.
fn pi_dma(code: &mut Vec<u32>, ram: u32, len: u32, to_cart: bool) {
    const PI: u32 = 0xA460_0000;
    code.extend(set(AT, PI));
    code.push(immediate(SW, AT, T, 4));
    code.extend(set(T, ram & 0x1FFF_FFFF));
    code.push(immediate(SW, AT, T, 0));
    code.push(immediate(ADDIU, 0, T, len - 1));
    code.push(immediate(SW, AT, T, if to_cart { 8 } else { 12 }));
    wait(code, PI + 0x10, 3, false);
}

/// Store `n` words from `at` on that are other ones each pass.
fn fill(code: &mut Vec<u32>, at: u32, n: u32) {
    code.extend(set(AT, at));
    for i in 0..n {
        code.push(immediate(XORI, ANY, ANY, 0x1234 + i));
        code.push(special(ADDU, ANY, PASS, ANY));
        code.push(immediate(SW, AT, ANY, i * 4));
    }
}

/// Add up `n` words from `at` on.
fn sum(code: &mut Vec<u32>, at: u32, n: u32) {
    code.extend(set(AT, at));
    for i in 0..n {
        code.push(immediate(LW, AT, T, i * 4));
        code.push(special(ADDU, ANY + 1, T, ANY + 1));
    }
}

/// A game that does what `play` writes over and over, and says that it saves
/// in the memory `kind`, as homebrew does.
fn saving(kind: u8, play: impl Fn(&mut Vec<u32>)) -> Vec<u8> {
    let mut code = Vec::new();
    control(&mut code, 12, CU1 | FR);
    let start = here(&code);
    code.push(immediate(ADDIU, PASS, PASS, 1));
    play(&mut code);
    code.extend([jump(J, start), 0]);
    let mut rom = cart(code, std::iter::empty());
    rom[0x3B..0x40].copy_from_slice(&[b'N', b'E', b'D', 0, kind]);
    rom
}

/// Saves other words each time, and a routine that is one of four, which it
/// runs where it loads it back to.
pub fn sram() -> Vec<u8> {
    const AT_ROUTINE: u32 = DOMAIN_2 + 0x7000;
    saving(0x30, |code| {
        fill(code, BUFFER, 32);
        for to_cart in [true, false] {
            // T = the address, by the pass.
            code.push(immediate(ANDI, PASS, T, 0x3F));
            code.push(special(0, 0, T, T) | 8 << 6);
            code.push(immediate(LUI, 0, AT, DOMAIN_2 >> 16));
            code.push(special(ADDU, T, AT, T));
            let ram = if to_cart { BUFFER } else { LOADED };
            pi_dma(code, ram, 0x80, to_cart);
        }
        sum(code, LOADED, 32);

        // addiu v0,v0,pass & 3; jr ra; nop
        code.push(immediate(ANDI, PASS, T, 3));
        code.push(immediate(LUI, 0, AT, 0x2442));
        code.push(special(ADDU, T, AT, T));
        code.extend(set(AT, BUFFER + 0x100));
        code.push(immediate(SW, AT, T, 0));
        store(code, BUFFER + 0x104, JR_RA);
        store(code, BUFFER + 0x108, 0);
        for (ram, to_cart) in [(BUFFER + 0x100, true), (LOADED + 0x100, false)] {
            code.extend(set(T, AT_ROUTINE));
            pi_dma(code, ram, 0x10, to_cart);
        }
        call(code, LOADED + 0x100);
    })
}

/// Erases a sector, programs two pages of it and reads them back.
pub fn flash() -> Vec<u8> {
    const COMMAND: u32 = CPU_DOMAIN_2 + 0x1_0000;
    const READY: u32 = 0x80;
    saving(0x50, |code| {
        store(code, COMMAND, 0xE100_0000); // what it is
        sum(code, CPU_DOMAIN_2, 2);
        store(code, COMMAND, 0x4B00_0080); // erase a sector
        store(code, COMMAND, 0x7800_0000);
        wait(code, CPU_DOMAIN_2, READY, true);
        for page in [0x80, 0x93] {
            fill(code, BUFFER, 32);
            store(code, COMMAND, 0xB400_0000); // the page
            code.extend(set(T, DOMAIN_2));
            pi_dma(code, BUFFER, 0x80, true);
            store(code, COMMAND, 0xA500_0000 | page); // program it
            wait(code, CPU_DOMAIN_2, READY, true);
            store(code, COMMAND, 0xF000_0000); // read
            code.extend(set(T, DOMAIN_2 + page * 0x80));
            pi_dma(code, LOADED, 0x80, false);
            sum(code, LOADED, 32);
        }
    })
}

/// Writes a block, asks until that is done, and reads it back.
pub fn eeprom() -> Vec<u8> {
    const SI: u32 = 0xA480_0000;
    const PIF: u32 = 0x1FC0_07C0;
    /// Send the PIF the 64 bytes at BUFFER, and get its answer.
    fn exchange(code: &mut Vec<u32>) {
        for (ram, register) in [(BUFFER, 0x10), (LOADED, 0x04)] {
            store(code, SI, ram & 0x1FFF_FFFF);
            store(code, SI + register, PIF);
            wait(code, SI + 0x18, 3, false);
        }
    }
    /// A frame that skips the controllers, up to the command's block.
    fn frame(code: &mut Vec<u32>, sent: u32, back: u32, command: u32) {
        for i in 0..15 {
            store(code, BUFFER + i * 4, 0);
        }
        store(code, BUFFER + 60, 1);
        // The block, by the pass.
        code.push(immediate(ANDI, PASS, POLLS + 1, 63));
        code.extend(set(T, sent << 24 | back << 16 | command << 8));
        code.push(special(0x25, T, POLLS + 1, T));
        code.extend(set(AT, BUFFER));
        code.push(immediate(SW, AT, T, 4));
    }
    saving(0x10, |code| {
        frame(code, 10, 1, 5);
        fill(code, BUFFER + 8, 2);
        store(code, BUFFER + 16, 0x00FE_0000);
        exchange(code);
        // Its state: whether it is busy is the last of three bytes.
        frame(code, 1, 3, 0);
        store(code, BUFFER + 8, 0x0000_FE00);
        let again = here(code);
        exchange(code);
        code.extend(set(AT, LOADED));
        code.push(immediate(0x20, AT, T, 9)); // lb
        code.push(immediate(ANDI, T, T, 0x80));
        let back = again.wrapping_sub(here(code) + 4) >> 2;
        code.extend([immediate(BNE, T, 0, back), 0]);
        frame(code, 2, 8, 4);
        store(code, BUFFER + 16, 0xFE00_0000);
        exchange(code);
        sum(code, LOADED + 4, 4);
    })
}
