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
