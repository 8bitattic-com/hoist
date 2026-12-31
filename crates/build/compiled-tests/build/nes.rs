//! Made up NES games, for what the test ROMs don't reach.

use crate::ram::{op16, place};

/// Store `v` at `at`: lda #v; sta at
fn set(at: u16, v: u8) -> Vec<u8> {
    [vec![0xA9, v], op16(0x8D, at as u32)].concat()
}

/// Watches the picture's flag and keeps count, while a sample plays and the
/// frame's and the frame counter's interrupts note how far the count is: any
/// difference in timing shows. On a console from a region, as NES 2.0
/// headers number them.
fn timing(region: u8) -> Vec<u8> {
    const START: u16 = 0xC000;
    let mut code = vec![0x78, 0xD8, 0xA2, 0xFF, 0x9A]; // sei; cld; ldx #FF; txs
    for (at, v) in [
        (0x4010, 0x4F), // a sample, over and over
        (0x4012, 0x00),
        (0x4013, 0x04),
        (0x4015, 0x1F),
        (0x4017, 0x00), // the frame counter's interrupt
        (0x4000, 0xBF),
        (0x4003, 0x01),
        (0x400C, 0x3F),
        (0x400E, 0x04),
        (0x400F, 0x00),
        (0x2001, 0x1E),
        (0x2000, 0x80), // the frame's
    ] {
        code.extend(set(at, v));
    }
    code.push(0x58); // cli
    let again = START + code.len() as u16;
    // inc 10; bne; inc 11; bit 2002; bpl; inc 12; adc 10; tax; inc 300,x; jmp
    code.extend([0xE6, 0x10, 0xD0, 0x02, 0xE6, 0x11, 0x2C, 0x02, 0x20]);
    code.extend([0x10, 0x02, 0xE6, 0x12, 0x65, 0x10, 0xAA, 0xFE, 0x00, 0x03]);
    code.extend(op16(0x4C, again as u32));
    let nmi = START + code.len() as u16;
    // pha; inc 20; lda 10; sta 21; sta 4002; pla; rti
    code.extend([0x48, 0xE6, 0x20, 0xA5, 0x10, 0x85, 0x21]);
    code.extend([0x8D, 0x02, 0x40, 0x68, 0x40]);
    let irq = START + code.len() as u16;
    // pha; lda 4015; inc 22; lda 10; sta 23; pla; rti
    code.extend([0x48, 0xAD, 0x15, 0x40, 0xE6, 0x22]);
    code.extend([0xA5, 0x10, 0x85, 0x23, 0x68, 0x40]);

    let mut rom = b"NES\x1a\x01\x01\x00\x08\0\0\0\0".to_vec();
    rom.push(region);
    rom.resize(0x10 + 0x4000 + 0x2000, 0);
    place(&mut rom, 0x10, &code);
    for (at, to) in [(0x3FFA, nmi), (0x3FFC, START), (0x3FFE, irq)] {
        place(&mut rom, 0x10 + at, &to.to_le_bytes());
    }
    rom
}

pub fn ntsc() -> Vec<u8> {
    timing(0)
}

pub fn pal() -> Vec<u8> {
    timing(1)
}

/// A board to try.
#[derive(Default)]
struct Board {
    mapper: u8,
    submapper: u8,
    /// KiB of each.
    prg: usize,
    chr: usize,
    /// Code to run first.
    setup: Vec<u8>,
    /// Whether to run what is at $6000 too.
    low: bool,
    /// What to write to its registers, over and over. After each, a routine
    /// in every window runs, whatever bank is there now.
    writes: Vec<(u16, u8)>,
    /// What to read each time too.
    reads: Vec<u16>,
    /// What its interrupt writes, to acknowledge it.
    acknowledge: Vec<(u16, u8)>,
}

/// Runs code in every bank the writes put in a window, which reads all the
/// windows, with the picture on. Each bank of ROM has bytes of its own.
fn board(b: &Board) -> Vec<u8> {
    const PRG: usize = 0x10;
    const BANK: usize = 0x2000;
    /// The last bank has the game, or the last of every four, as some boards
    /// switch 32 KiB at a time.
    const GAME: u16 = 0xE100;
    /// Where each bank has its routine.
    const ROUTINE: usize = 0x10;

    let jsr = |at: usize| op16(0x20, at as u32);
    // The subroutine that calls them all, and reads.
    let mut visit = vec![];
    for window in (0x6000..0x10000).step_by(BANK).skip(!b.low as usize) {
        visit.extend(jsr(window + ROUTINE));
    }
    for &at in &b.reads {
        visit.extend(op16(0xAD, at as u32)); // lda at; adc 12; sta 12
        visit.extend([0x65, 0x12, 0x85, 0x12]);
    }
    visit.push(0x60);
    let start = GAME as usize + visit.len();

    let mut code = vec![0x78, 0xD8, 0xA2, 0xFF, 0x9A]; // sei; cld; ldx #FF; txs
    for _ in 0..2 {
        code.extend([0x2C, 0x02, 0x20, 0x10, 0xFB]); // bit 2002; bpl
    }
    code.extend([set(0x2006, 0x20), set(0x2006, 0)].concat());
    // ldx #0; ldy #8; stx 2007; inx; bne; dey; bne: every tile, twice for
    // each of two nametables
    code.extend([
        0xA2, 0x00, 0xA0, 0x08, 0x8E, 0x07, 0x20, 0xE8, 0xD0, 0xFA, 0x88, 0xD0, 0xF7,
    ]);
    code.extend([set(0x2006, 0x3F), set(0x2006, 0)].concat());
    // stx 2007; inx; cpx #20; bne
    code.extend([0x8E, 0x07, 0x20, 0xE8, 0xE0, 0x20, 0xD0, 0xF8]);
    for (at, v) in [(0x4017, 0x40), (0x2001, 0x1E), (0x2000, 0x88)] {
        code.extend(set(at, v));
    }
    code.extend(&b.setup);
    code.push(0x58); // cli
    let again = start + code.len();
    for &(at, v) in &b.writes {
        code.extend([0xE6, 0x10]); // inc 10
        code.extend(set(at, v));
        code.extend(jsr(GAME as usize));
    }
    code.extend(op16(0x4C, again as u32));
    let nmi = start + code.len();
    // pha; inc 20; lda 10; sta 21; pla; rti
    code.extend([0x48, 0xE6, 0x20, 0xA5, 0x10, 0x85, 0x21, 0x68, 0x40]);
    let irq = start + code.len();
    // pha; inc 22; lda 10; sta 23; ...; pla; rti
    code.extend([0x48, 0xE6, 0x22, 0xA5, 0x10, 0x85, 0x23]);
    for &(at, v) in &b.acknowledge {
        code.extend(set(at, v));
    }
    code.extend([0x68, 0x40]);
    let game = [visit, code].concat();

    let mut rom = b"NES\x1a".to_vec();
    rom.extend([(b.prg / 16) as u8, (b.chr / 8) as u8]);
    rom.extend([b.mapper << 4, b.mapper & 0xF0 | 8, b.submapper << 4]);
    rom.resize(PRG, 0);
    let mut random = 0x2545_F491u32;
    rom.resize_with(PRG + (b.prg + b.chr) * 0x400, || {
        random ^= random << 13;
        random ^= random >> 17;
        random ^= random << 5;
        random as u8
    });
    let banks = b.prg * 0x400 / BANK;
    for bank in 0..banks {
        let at = PRG + bank * BANK;
        // lda #bank; adc 12; adc 8000; adc A001; adc C002; adc E003; sta 12;
        // tax; inc 300,x; rts
        let mut routine = vec![0xA9, bank as u8, 0x65, 0x12];
        for window in 0..4 {
            routine.extend(op16(0x6D, 0x8000 + window * 0x2001));
        }
        routine.extend([0x85, 0x12, 0xAA, 0xFE, 0x00, 0x03, 0x60]);
        place(&mut rom, at + ROUTINE, &routine);
        if bank % 4 == 3 || bank == banks - 1 {
            place(&mut rom, at + GAME as usize % BANK, &game);
            for (v, to) in [(0x1FFA, nmi), (0x1FFC, start), (0x1FFE, irq)] {
                place(&mut rom, at + v, &(to as u16).to_le_bytes());
            }
        }
    }
    rom
}

/// Every value of a board's one register that switches something, and more.
fn latch(mapper: u8, submapper: u8, prg: usize, chr: usize) -> Vec<u8> {
    let writes = (0..64u8).flat_map(|v| {
        let v = v.wrapping_mul(0x4D);
        // The second is where Fire Hawk's board has its other register.
        [(0xC000 | (v as u16) << 4, v), (0x9000, v >> 1)]
    });
    board(&Board {
        mapper,
        submapper,
        prg,
        chr,
        writes: writes.collect(),
        ..Board::default()
    })
}

pub fn uxrom() -> Vec<u8> {
    latch(2, 2, 128, 0)
}

pub fn cnrom() -> Vec<u8> {
    latch(3, 0, 32, 32)
}

pub fn axrom() -> Vec<u8> {
    latch(7, 0, 256, 0)
}

pub fn color_dreams() -> Vec<u8> {
    latch(11, 0, 128, 128)
}

pub fn gxrom() -> Vec<u8> {
    latch(66, 0, 128, 32)
}

pub fn camerica() -> Vec<u8> {
    latch(71, 0, 256, 0)
}

/// Numbers from 0 to 255, as if random.
fn mixed(i: usize) -> u8 {
    ((i * i * 7 + i * 0x4D) >> 3) as u8
}

/// Code that copies the routine of the last bank to `to`.
fn copy_routine(to: u32) -> Vec<u8> {
    // ldx #1F; lda E010,x; sta to,x; dex; bpl
    let copy = [op16(0xBD, 0xE010), op16(0x9D, to)].concat();
    [&[0xA2, 0x1F][..], &copy, &[0xCA, 0x10, 0xF7]].concat()
}

/// ROM and RAM at $6000, with code in both, and the 5B's sound.
pub fn fme7() -> Vec<u8> {
    let register = |r: u8, v: u8| [(0x8000, r), (0xA000, v)];
    let interrupt = [register(15, 2), register(13, 0x81)].concat();
    let mut writes = Vec::new();
    for i in 0..48 {
        let v = mixed(i);
        writes.extend(register(
            (i % 13) as u8,
            if i % 13 == 8 { v & 0x3F } else { v },
        ));
        writes.extend([(0xC000, i as u8 % 14), (0xE000, v)]);
        if i % 8 == 5 {
            writes.extend(register(8, 0xC0));
            // One may have come between the two writes above, and left this
            // off.
            writes.extend(&interrupt);
        }
    }
    let ram = register(8, 0xC0).map(|(at, v)| set(at, v)).concat();
    board(&Board {
        mapper: 69,
        prg: 128,
        chr: 256,
        setup: [
            ram,
            copy_routine(0x6010),
            interrupt.iter().flat_map(|&(at, v)| set(at, v)).collect(),
        ]
        .concat(),
        low: true,
        writes,
        acknowledge: interrupt,
        ..Board::default()
    })
}

/// The interrupt of the VRC4 and later, by the addresses of its registers:
/// writes that start it, by lines or by cycles.
fn vrc_irq(latch: &[u16], control: u16, by_cycle: bool) -> Vec<(u16, u8)> {
    let (count, mode) = if by_cycle { (0x20, 7) } else { (0xF8, 3) };
    // Off first, or one of a few cycles would leave no time for the rest.
    let off = [(control, 0)];
    let count: &[(u16, u8)] = match *latch {
        // The low four bits first, and the high ones.
        [low, high] => &[(low, count), (high, count >> 4)],
        _ => &[(latch[0], count)],
    };
    [&off, count, &[(control, mode)]].concat()
}

/// Everything a VRC4 does, or a VRC2, which has a part of its registers.
/// `lines` are the addresses of a register's four, from the first.
fn vrc4(mapper: u8, lines: [u16; 4]) -> Vec<u8> {
    let at = |r: u16| (r & 0xF000) + lines[r as usize & 3];
    let start = |by_cycle| vrc_irq(&[at(0xF000), at(0xF001)], at(0xF002), by_cycle);
    let mut writes = Vec::new();
    for i in 0..64 {
        let v = mixed(i);
        writes.push(match i % 8 {
            0 => (at(0x8000), v),
            1 => (at(0xA000), v),
            2 => (at(0x9000), v & 3),
            3 => (at(0x9002), v & 2),
            _ => (
                at(0xB000 + (v as u16 & 3) * 0x1000 + (i as u16 >> 3 & 3)),
                v,
            ),
        });
        if i % 16 == 7 {
            writes.extend(start(i % 32 == 7));
        }
    }
    board(&Board {
        mapper,
        prg: 256,
        chr: 256,
        writes,
        acknowledge: vec![(at(0xF003), 0)],
        ..Board::default()
    })
}

pub fn vrc4c() -> Vec<u8> {
    vrc4(21, [0, 0x40, 0x80, 0xC0])
}

pub fn vrc4d() -> Vec<u8> {
    vrc4(25, [0, 8, 4, 12])
}

pub fn vrc4e() -> Vec<u8> {
    vrc4(23, [0, 4, 8, 12])
}

pub fn vrc2a() -> Vec<u8> {
    vrc4(22, [0, 2, 1, 3])
}

/// Everything a VRC6 does. `lines` are as [`vrc4`]'s.
fn vrc6(mapper: u8, lines: [u16; 4]) -> Vec<u8> {
    let at = |r: u16| (r & 0xF000) + lines[r as usize & 3];
    let mut writes = Vec::new();
    for i in 0..80 {
        let v = mixed(i);
        writes.push(match i % 8 {
            0 => (at(0x8000), v),
            1 => (at(0xC000), v),
            2 => (at(0xB003), v | 0x80),
            3 => (
                at(0x9000 + (v as u16 & 3) * 0x1000 + (v as u16 >> 2 & 3)),
                v,
            ),
            4 => (at(0x9002 + (v as u16 & 1) * 0x1000), v | 0x80),
            5 => (at(0xB002), v | 0x80),
            _ => (
                at(0xD000 + (v as u16 & 1) * 0x1000 + (i as u16 >> 3 & 3)),
                v,
            ),
        });
        if i % 16 == 7 {
            writes.extend(vrc_irq(&[at(0xF000)], at(0xF001), i % 32 == 7));
        }
    }
    board(&Board {
        mapper,
        prg: 256,
        chr: 256,
        writes,
        acknowledge: vec![(at(0xF002), 0)],
        ..Board::default()
    })
}

pub fn vrc6a() -> Vec<u8> {
    vrc6(24, [0, 1, 2, 3])
}

pub fn vrc6b() -> Vec<u8> {
    vrc6(26, [0, 2, 1, 3])
}

/// Everything a Namco 163 does: banks, the counter and the sound's RAM, which
/// are read too.
pub fn namco163() -> Vec<u8> {
    let mut writes = Vec::new();
    for i in 0..80 {
        let v = mixed(i);
        writes.push(match i % 8 {
            0 => (0xE000, v & 0xBF),
            1 => (0xE800, v),
            2 => (0xF000, v),
            3 => (0xF800, v | 0x80),
            4 | 5 => (0x4800, v),
            // The nametables' too, and at times the console's memory.
            6 => (0x8000 + (i as u16 >> 3) * 0x800, v),
            _ => (0xD000 + (v as u16 & 1) * 0x800, 0xE0 | v),
        });
        if i % 16 == 7 {
            writes.extend([(0x5000, v), (0x5800, 0xFC)]);
        }
        if i % 16 == 9 {
            // Eight channels, or fewer, at their loudest.
            writes.extend([(0xF800, 0x7F), (0x4800, v | 0xF)]);
        }
    }
    let mut rom = board(&Board {
        mapper: 19,
        prg: 256,
        chr: 256,
        writes,
        reads: vec![0x4800, 0x5000, 0x5800],
        acknowledge: vec![(0x5800, 0xFD)],
        ..Board::default()
    });
    rom[6] |= 2; // a battery, for its RAM to be compared
    rom
}

/// Everything an MMC1 does on the board with the most, SXROM: 512 KiB of ROM
/// and 32 of RAM, all switched. Only the mode with the first bank fixed is
/// left out, in which the game itself would go.
pub fn sxrom() -> Vec<u8> {
    let mut writes = Vec::new();
    for i in 0..24 {
        let v = mixed(i);
        let (at, v) = match i % 4 {
            0 => (0x8000, v & 0x13 | if v & 8 != 0 { 0xC } else { 0 }),
            1 | 3 => (0xA000, v),
            _ => (0xE000, v & 0xF),
        };
        // One bit at a time.
        writes.extend((0..5).map(|bit| (at, v >> bit & 1)));
        writes.push((0x6000 + (v as u16 & 7), v));
        if i % 8 == 5 {
            // Two bits, and start over.
            writes.extend([(0xA000, 1), (0xA000, 1), (0xA000, 0x80)]);
        }
    }
    let mut rom = board(&Board {
        mapper: 1,
        prg: 512,
        writes,
        reads: vec![0x6000, 0x6003, 0x6005],
        ..Board::default()
    });
    rom[6] |= 2;
    rom[10] = 0x90;
    rom
}

/// The unofficial instructions that always do the same, each a few times with
/// other registers and memory, in ROM and in the cartridge's RAM, where their
/// operands are read as they run. What each leaves goes into one sum.
pub fn unofficial() -> Vec<u8> {
    const START: u16 = 0x8000;
    /// Pages of RAM they change, and a part of the first page.
    const DATA: u16 = 0x0500;
    const LOW: u8 = 0x60;
    /// Pointers to `DATA`, which nothing changes.
    const POINTERS: u8 = 0xA0;
    /// Those that stop the CPU or depend on its temperature.
    const LEFT_OUT: [u8; 7] = [0x8B, 0x93, 0x9B, 0x9C, 0x9E, 0x9F, 0xAB];
    let ops = (0..=255u8).filter(|op| match op & 3 {
        3 => !LEFT_OUT.contains(op),
        2 => matches!(op, 0x82 | 0xC2 | 0xE2) || op & 0x1F == 0x1A && !matches!(op, 0x9A | 0xBA),
        1 => *op == 0x89,
        _ => {
            matches!(
                op,
                0x04 | 0x44 | 0x64 | 0x0C | 0x80 | 0xD4 | 0xF4 | 0xDC | 0xFC
            ) || op & 0x80 == 0 && matches!(op & 0x1F, 0x14 | 0x1C)
        }
    });

    let mut all = vec![0xBA, 0x86, 0x45]; // tsx; stx 45
    for (i, op) in ops.chain([0x0C]).enumerate() {
        let (a, x, y) = (mixed(i), mixed(i + 100) & 0xF, mixed(i + 200));
        let column = op >> 2 & 7;
        // With a base in the first page, an index stays in the part to change.
        let y = if column == 5 { y & 0xF } else { y };
        let carry = if a & 1 != 0 { 0x38 } else { 0x18 };
        all.extend([0xA9, a, 0xA2, x, 0xA0, y, carry, op]);
        match (op & 3, column) {
            // The last reads the picture chip, which that changes.
            _ if i == 86 => all.extend([0x02, 0x20]),
            (2, 6) => {}
            (3, 0 | 4) => all.push(POINTERS + (mixed(i + 300) & 0x3F)),
            (_, 1 | 5) => all.push(LOW + (mixed(i + 300) & 0x1F)),
            (_, 3) => all.extend((DATA + a as u16).to_le_bytes()),
            (_, 7) => all.extend((DATA + 0xF8).to_le_bytes()),
            (3, 6) => all.extend((DATA + a as u16).to_le_bytes()),
            _ => all.push(mixed(i + 300)),
        }
        // php; sta 40; stx 41; tsx; stx 44; pla; sta 42; ldx 45; txs
        all.extend([0x08, 0x85, 0x40, 0x86, 0x41, 0xBA, 0x86, 0x44]);
        all.extend([0x68, 0x85, 0x42, 0xA6, 0x45, 0x9A]);
        // lda 43; rol; adc 40; eor 41; adc 42; eor 44; sta 43
        all.extend([0xA5, 0x43, 0x2A, 0x65, 0x40, 0x45, 0x41]);
        all.extend([0x65, 0x42, 0x45, 0x44, 0x85, 0x43]);
    }
    all.push(0x60);

    // sei; cld; ldx #FF; txs
    let mut code = vec![0x78, 0xD8, 0xA2, 0xFF, 0x9A];
    // ldx #5F; lda #5; sta A0,x; dex; bpl
    code.extend([0xA2, 0x5F, 0xA9, 0x05, 0x95, POINTERS, 0xCA, 0x10, 0xFB]);
    let copied = START + 0x100;
    for page in 0..=(all.len() as u32 >> 8) {
        // lda copied,x; sta 6000,x; inx; bne
        code.extend([0xA2, 0x00]);
        code.extend(op16(0xBD, copied as u32 + page * 0x100));
        code.extend(op16(0x9D, 0x6000 + page * 0x100));
        code.extend([0xE8, 0xD0, 0xF7]);
    }
    let again = START + code.len() as u16;
    code.extend(op16(0x20, copied as u32));
    // inc 10; ldx 10; sta 500,x; sta 600,x: other memory for the next
    code.extend([0xE6, 0x10, 0xA6, 0x10]);
    code.extend([op16(0x9D, 0x500), op16(0x9D, 0x600)].concat());
    code.extend(op16(0x20, 0x6000));
    code.extend(op16(0x4C, again as u32));
    assert!(code.len() <= 0x100 && all.len() < 0x2000);

    let mut rom = b"NES\x1a\x02\x01".to_vec();
    rom.resize(0x10 + 0x8000 + 0x2000, 0);
    place(&mut rom, 0x10, &code);
    place(&mut rom, 0x110, &all);
    place(&mut rom, 0x10 + 0x7FFC, &START.to_le_bytes());
    rom
}

/// Reads the controllers all the time, further than any device answers, and
/// keeps what it read.
pub fn controllers() -> Vec<u8> {
    const START: u32 = 0xC000;
    let mut code = vec![0x78, 0xD8]; // sei; cld
    let again = START + code.len() as u32;
    // Also once with the strobe up.
    code.extend([0xA9, 1]);
    code.extend([op16(0x8D, 0x4016), op16(0xAD, 0x4016)].concat());
    code.extend([0x85, 0x12, 0xA9, 0]);
    code.extend(op16(0x8D, 0x4016));
    code.extend([0xA2, 0]); // ldx #0
    let read = code.len();
    for (port, to, sum) in [(0x4016, 0x200, 0x10), (0x4017, 0x280, 0x11)] {
        code.extend([op16(0xAD, port), op16(0x9D, to)].concat()); // lda; sta to,x
        code.extend([0x65, sum, 0x2A, 0x85, sum]); // adc; rol; sta
    }
    code.extend([0xE8, 0xE0, 40, 0xD0]); // inx; cpx #40; bne
    code.push((read as u8).wrapping_sub(code.len() as u8 + 1));
    code.extend(op16(0x4C, again)); // jmp

    let mut rom = vec![0; 0x10 + 0x4000 + 0x2000];
    place(&mut rom, 0, b"NES\x1A\x01\x01");
    place(&mut rom, 0x10, &code);
    for vector in [0x3FFA, 0x3FFC, 0x3FFE] {
        place(&mut rom, 0x10 + vector, &(START as u16).to_le_bytes());
    }
    rom
}
