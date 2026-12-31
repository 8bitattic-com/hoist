//! A made up Super NES game of interrupts, in random steps that it goes through
//! over and over. The timer's come at a position in the line, a line or both,
//! which keeps changing, often to one the picture is about to reach. The steps
//! turn interrupts off and on in every way there is, and wait for one either
//! way. The handlers note where the picture is, so that it shows if one came
//! at another instruction.

use crate::ram::{op16, place};
use crate::random::Random;

const START: u32 = 0x8000;
const STEPS: u32 = 1200;

// The CPU's registers.
const NMITIMEN: u32 = 0x4200;
const HTIME: u32 = 0x4207;
const VTIME: u32 = 0x4209;
const RDNMI: u32 = 0x4210;
const TIMEUP: u32 = 0x4211;

// Work RAM: how many interrupts came, and sums of where the picture was at
// the timer's, and of what the steps read.
const COUNT: u8 = 0x10;
const PLACES: u8 = 0x12;
const READS: u8 = 0x14;

/// `lda` and `sta` of an address.
const LDA: u8 = 0xAD;
const STA: u8 = 0x8D;

struct Writer {
    code: Vec<u8>,
    random: Random,
}

impl Writer {
    fn put(&mut self, bytes: &[u8]) {
        self.code.extend(bytes);
    }

    fn access(&mut self, op: u8, at: u32) {
        self.put(&op16(op, at));
    }

    /// Store `v` at `at`.
    fn set(&mut self, at: u32, v: u8) {
        self.put(&[0xA9, v]);
        self.access(STA, at);
    }

    /// Add A to the sum at `sum`, turned a bit so that the order counts.
    fn sum(&mut self, sum: u8) {
        self.put(&[0x18, 0x65, sum, 0x2A, 0x85, sum]); // clc; adc; rol; sta
    }

    /// A = the low byte of where the picture is: `register` of its latches.
    fn place(&mut self, register: u32) {
        self.access(LDA, 0x213F); // the low byte is next
        self.access(LDA, 0x2137);
        self.access(LDA, register);
    }

    /// Something for an interrupt to come in the middle of.
    fn work(&mut self) {
        match self.random.next() % 6 {
            0 => self.put(&[0xE8]),       // inx
            1 => self.put(&[0xEA, 0xC8]), // nop; iny
            2 => self.put(&[0x48, 0x68]), // pha; pla
            // rep #20; inc A; inc 20; sep #20
            3 => self.put(&[0xC2, 0x20, 0x1A, 0xE6, 0x20, 0xE2, 0x20]),
            // ldy #n; dey; bne
            4 => {
                let n = 1 + self.random.next() as u8 % 60;
                self.put(&[0xA0, n, 0x88, 0xD0, 0xFD]);
            }
            // lda; xba; mvn, of a few bytes to themselves
            _ => {
                let n = self.random.next() as u8 % 40;
                self.put(&[0xC2, 0x30, 0xA9, n, 0, 0xA2, 0, 3, 0xA0, 0, 3]);
                self.put(&[0x54, 0, 0, 0xE2, 0x30]);
            }
        }
    }

    fn step(&mut self) {
        match self.random.next() % 24 {
            // The timer off, by the position in the line, the line, or both.
            0..3 => {
                let by = self.random.pick(&[0x00, 0x10, 0x20, 0x20, 0x30]);
                self.set(NMITIMEN, 0x80 | by);
            }
            // Where: any place, one byte of it at a time or both at once.
            3 => {
                let (h, v) = (self.random.next() % 350, self.random.next() % 266);
                for (at, v) in [(HTIME, h), (VTIME, v)] {
                    self.set(at, v as u8);
                    self.set(at + 1, (v >> 8) as u8);
                }
            }
            4 => {
                let h = self.random.next() % 350;
                // rep #20; lda #h; sta; sep #20
                self.put(&[0xC2, 0x20, 0xA9, h as u8, (h >> 8) as u8]);
                self.access(STA, HTIME);
                self.put(&[0xE2, 0x20]);
            }
            // The line the picture is at, or one of the next two; or about
            // where in the line it is.
            5..8 => {
                let ahead = self.random.next() as u8 % 3;
                self.place(0x213D);
                self.put(&[0x18, 0x69, ahead]); // clc; adc
                self.access(STA, VTIME);
            }
            8 | 9 => {
                let ahead = self.random.next() as u8 % 80;
                self.place(0x213C);
                self.put(&[0x18, 0x69, ahead]);
                self.access(STA, HTIME);
            }
            // Interrupts on, and off.
            10 => self.put(&[0x58]),       // cli
            11 => self.put(&[0x78]),       // sei
            12 => self.put(&[0xC2, 0x04]), // rep #4
            13 => self.put(&[0xE2, 0x04]), // sep #4
            // php; cli or sei; ...; plp
            14 | 15 => {
                let flag = self.random.pick(&[0x58, 0x78]);
                self.put(&[0x08, flag]);
                self.work();
                self.put(&[0x28]);
            }
            // On for an instruction, or two.
            16 => self.put(&[0x58, 0x78]),
            17 => self.put(&[0x58, 0xEA, 0x78]),
            // Wait for one, which may be there already.
            18 => self.put(&[0xCB]), // wai
            // Look at whether one came, which ends the timer's.
            19 | 20 => {
                let at = self.random.pick(&[TIMEUP, TIMEUP, RDNMI, 0x4212]);
                self.access(LDA, at);
                self.sum(READS);
            }
            _ => self.work(),
        }
    }
}

pub fn interrupts() -> Vec<u8> {
    let mut w = Writer {
        code: Vec::new(),
        random: Random(0x1357_9BDF),
    };
    // sei; clc; xce; rep #30; ldx #1FFF; txs; sep #30
    w.put(&[0x78, 0x18, 0xFB, 0xC2, 0x30, 0xA2, 0xFF, 0x1F, 0x9A]);
    w.put(&[0xE2, 0x30]);
    w.set(NMITIMEN, 0x80); // the frame's interrupt, so that a wait ends
    let again = START + w.code.len() as u32;
    for _ in 0..STEPS {
        w.step();
    }
    w.access(0x4C, again); // jmp

    // The timer's: rep #30; pha; sep #20; inc COUNT; note the place. One in
    // four doesn't end it, and is followed by another at once.
    let timer = START + w.code.len() as u32;
    w.put(&[0xC2, 0x30, 0x48, 0xE2, 0x20, 0xE6, COUNT]);
    for register in [0x213C, 0x213D] {
        w.place(register);
        w.sum(PLACES);
    }
    // lda COUNT; and #3; beq, past the read; rep #30; pla; rti
    w.put(&[0xA5, COUNT, 0x29, 3, 0xF0, 3]);
    w.access(LDA, TIMEUP);
    w.put(&[0xC2, 0x30, 0x68, 0x40]);
    // The frame's: inc COUNT+1; rti
    let frame = START + w.code.len() as u32;
    w.put(&[0xE6, COUNT + 1, 0x40]);

    let vectors = [(0x7FEA, frame), (0x7FEE, timer), (0x7FFC, START)];
    image(&w.code, b"INTERRUPTS           ", &vectors)
}

/// A LoROM cartridge of 32 KiB with `code` at its start.
fn image(code: &[u8], title: &[u8; 21], vectors: &[(usize, u32)]) -> Vec<u8> {
    let mut rom = vec![0; 0x8000];
    assert!(code.len() < 0x7FC0, "too much code");
    place(&mut rom, 0, code);
    place(&mut rom, 0x7FC0, title);
    // LoROM, then the checksum.
    place(&mut rom, 0x7FD5, &[0x20, 0, 5, 0, 1]);
    place(&mut rom, 0x7FDC, &[0xCD, 0xAB, 0x32, 0x54]);
    for &(at, to) in vectors {
        place(&mut rom, at, &(to as u16).to_le_bytes());
    }
    rom
}

/// Reads the controllers all the time, itself and as the console does each
/// frame, and keeps what it read. It turns the line that picks a multitap's
/// pair over and over, and reads further than any device answers.
pub fn controllers() -> Vec<u8> {
    const WRIO: u32 = 0x4201;
    let mut w = Writer {
        code: Vec::new(),
        random: Random(0),
    };
    // sei; clc; xce; sep #30
    w.put(&[0x78, 0x18, 0xFB, 0xE2, 0x30]);
    w.set(NMITIMEN, 1); // the console's own read
    let again = START + w.code.len() as u32;
    // `count` reads of each `from`, into work RAM.
    let read = |w: &mut Writer, from: &[u32], to: u32, count: u8, indexed: bool| {
        w.put(&[0xA2, 0]); // ldx #0
        let top = w.code.len();
        for (n, &from) in (0..).zip(from) {
            w.access(if indexed { 0xBD } else { LDA }, from);
            w.access(0x9D, to + n * 0x20); // sta to,x
            w.sum(READS);
        }
        w.put(&[0xE8, 0xE0, count, 0xD0]); // inx; cpx #count; bne
        let back = (top as u8).wrapping_sub(w.code.len() as u8 + 1);
        w.put(&[back]);
    };
    for strobe in [true, false] {
        if strobe {
            w.set(0x4016, 1);
            read(&mut w, &[0x4016, 0x4017], 0x200, 2, false);
            w.set(0x4016, 0);
        }
        for (n, line) in (0..).zip([0xFF, 0x7F, 0xFF]) {
            w.set(WRIO, line);
            read(&mut w, &[0x4016, 0x4017], 0x240 + n * 0x40, 11, false);
        }
        read(&mut w, &[0x4218], 0x300, 8, true);
    }
    w.access(0x4C, again); // jmp
    image(&w.code, b"CONTROLLERS          ", &[(0x7FFC, START)])
}
