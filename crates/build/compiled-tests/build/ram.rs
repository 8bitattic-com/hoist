//! Made up games whose code in RAM is changed while it runs, just ahead of
//! what runs or behind it in a loop: by its own stores (to where it is, or to
//! another address of the same memory), by DMA, by a bank switch and by an
//! interrupt. What runs then counts up in a register, and what it is changed
//! to counts down. Each first runs with nothing changed, or that code would
//! not be compiled. The games do it all over again for ever.

/// What the CPUs have in common.
struct Cpu {
    /// Count up, and down.
    up: u8,
    down: u8,
    nop: u8,
    ret: &'static [u8],
    /// Store A at an address.
    store: fn(u32) -> Vec<u8>,
    /// The same, as a routine in RAM does it: the Game Boy and the Master
    /// System by HL, which [`Cpu::call`] sets.
    store_in: fn(u32) -> Vec<u8>,
    /// Count the loop down, and branch if it isn't done.
    again: &'static [u8],
    /// Load A.
    load: u8,
    /// Call a routine, with A, the loop's count and where it stores.
    call: fn(at: u32, a: u8, count: u8, to: u32) -> Vec<u8>,
}

/// Instructions with a 16-bit operand.
pub fn op16(op: u8, v: u32) -> Vec<u8> {
    vec![op, v as u8, (v >> 8) as u8]
}

/// And with a 24-bit one.
#[cfg(feature = "snes")]
fn op24(op: u8, v: u32) -> Vec<u8> {
    vec![op, v as u8, (v >> 8) as u8, (v >> 16) as u8]
}

#[cfg(any(feature = "gb", feature = "sms"))]
const fn z80(store: fn(u32) -> Vec<u8>) -> Cpu {
    Cpu {
        up: 0x0C, // inc c
        down: 0x0D,
        nop: 0x00,
        ret: &[0xC9],
        store,
        store_in: |_| vec![0x77], // ld (hl),a
        again: &[0x05, 0x20],     // dec b; jr nz
        load: 0x3E,
        call: |at, a, count, to| {
            // ld hl,to; ld b,count; ld a,a; call at
            [op16(0x21, to), vec![0x06, count, 0x3E, a], op16(0xCD, at)].concat()
        },
    }
}

struct Game {
    cpu: Cpu,
    code: Vec<u8>,
}

impl Game {
    fn put(&mut self, bytes: &[u8]) {
        self.code.extend(bytes);
    }

    /// Store `v` at `at`.
    fn set(&mut self, at: u32, v: u8) {
        self.put(&[self.cpu.load, v]);
        self.put(&(self.cpu.store)(at));
    }

    fn copy(&mut self, at: u32, bytes: &[u8]) {
        for (at, &b) in (at..).zip(bytes) {
            self.set(at, b);
        }
    }

    fn call(&mut self, at: u32, a: u8, count: u8, to: u32) {
        self.put(&(self.cpu.call)(at, a, count, to));
    }

    /// A loop that starts with `body`.
    fn looping(&self, body: &[u8]) -> Vec<u8> {
        let mut code = [body, self.cpu.again].concat();
        code.push((code.len() as u8 + 1).wrapping_neg());
        [&code, self.cpu.ret].concat()
    }

    /// Routines at `at` and on that store over themselves, by what is at
    /// `at` being at `alias` too: over the next instruction, the one after,
    /// and a loop's first.
    fn stores(&mut self, at: u32, alias: u32) {
        let (up, down, nop) = (self.cpu.up, self.cpu.down, self.cpu.nop);
        let len = (self.cpu.store_in)(0).len() as u32;
        for (i, ahead) in [0, 1].into_iter().enumerate() {
            let i = i as u32 * 0x10;
            let to = alias + i + len + ahead;
            let mut code = (self.cpu.store_in)(to);
            code.extend(vec![nop; ahead as usize]);
            code.push(up);
            code.extend(self.cpu.ret);
            self.copy(at + i, &code);
            self.call(at + i, up, 1, to);
            self.call(at + i, down, 1, to);
        }
        let (at, to) = (at + 0x20, alias + 0x20);
        let code = self.looping(&[&[up][..], &(self.cpu.store_in)(to)].concat());
        self.copy(at, &code);
        self.call(at, down, 3, to);
    }

    /// A loop at `at` that something else changes.
    fn waits(&mut self, at: u32) {
        let code = self.looping(&[self.cpu.up]);
        self.copy(at, &code);
        self.call(at, 0, 0xFF, 0);
    }
}

pub fn place(rom: &mut [u8], at: usize, bytes: &[u8]) {
    rom[at..at + bytes.len()].copy_from_slice(bytes);
}

/// A Game Boy Color's game, with cartridge RAM of the size `ram` in its header.
/// `play` writes what it does.
#[cfg(feature = "gb")]
fn gb_game(ram: u8, play: fn(&mut Game, &mut [u8])) -> Vec<u8> {
    const START: usize = 0x150;
    /// Where interrupts change a loop.
    const LOOP: u32 = 0xC700;
    let mut rom = vec![0; 0x8000];
    let mut g = Game {
        cpu: z80(|at| op16(0xEA, at)),
        code: Vec::new(),
    };
    g.put(&[0x31, 0xF0, 0xC0, 0x0E, 0]); // ld sp,C0F0; ld c,0
    g.set(0x0000, 0x0A); // the cartridge's RAM
    g.set(0xFF40, 0x91);
    g.set(0xFF06, 0xC1); // the timer
    g.set(0xFF07, 0x05);
    g.set(0xFFFF, 0x04);
    g.put(&[0xFB]); // ei
    let again = START + g.code.len();
    play(&mut g, &mut rom);
    g.waits(LOOP);
    g.put(&op16(0xC3, again as u32)); // jp

    place(&mut rom, START, &g.code);
    place(&mut rom, 0x100, &op16(0xC3, START as u32));
    // The timer's interrupt: push af; ld a,(LOOP); xor 1; ld (LOOP),a;
    // pop af; reti.
    let change = [op16(0xFA, LOOP), vec![0xEE, 1], op16(0xEA, LOOP)].concat();
    place(
        &mut rom,
        0x50,
        &[&[0xF5][..], &change, &[0xF1, 0xD9]].concat(),
    );
    rom[0x143] = 0x80; // a Game Boy Color's,
    rom[0x147] = 0x1B; // on an MBC5 with RAM
    rom[0x149] = ram;
    rom
}

#[cfg(feature = "gb")]
pub fn gb() -> Vec<u8> {
    gb_game(3, gb_play)
}

/// With two kilobytes of cartridge RAM, which repeat.
#[cfg(feature = "gb")]
pub fn gb_small() -> Vec<u8> {
    gb_game(1, |g, _| g.stores(0xA100, 0xA900))
}

#[cfg(feature = "gb")]
fn gb_play(g: &mut Game, rom: &mut [u8]) {
    /// What DMA copies: each routine there, and with its instruction changed.
    const FROM: usize = 0x3F00;
    for (at, alias) in [
        (0xC100, 0xC100),
        (0xC200, 0xE200),
        (0xE300, 0xC300),
        (0xE400, 0xE400),
        (0xD100, 0xF100),
        (0xFF90, 0xFF90),
        (0xA100, 0xA100),
        (0x8800, 0x8800),
    ] {
        g.stores(at, alias);
    }
    // Over the edge of the switched bank.
    g.set(0xFF70, 2);
    g.stores(0xCFFF, 0xCFFF);
    g.stores(0xEFFF, 0xCFFF);
    g.set(0xFF70, 1);

    // Bank switches: work RAM's, and the cartridge's.
    for (at, select, code) in [
        (0xD200, 0xFF70, &[0xE0, 0x70][..]), // ldh (70),a
        (0xA200, 0x4000, &[0x77]),
    ] {
        for (bank, count) in [(2, 0x0D), (1, 0x0C)] {
            g.set(select, bank);
            g.copy(at, &[code, &[count, 0xC9]].concat());
        }
        g.call(at, 1, 1, select);
        g.call(at, 2, 1, select);
        g.set(select, 1);
    }

    // DMA to video RAM: at once, and in the next horizontal blank.
    for (at, a, count, code) in [
        (0x8900u32, 0, 1, &[0xE0, 0x55, 0x0C, 0xC9][..]), // ldh (55),a
        (
            0x8A00,
            0x80,
            0xFF,
            &[0xE0, 0x55, 0x0C, 0x05, 0x20, 0xFC, 0xC9],
        ),
    ] {
        g.copy(at, code);
        let from = FROM + (at as usize >> 3 & 0xE0);
        place(rom, from, code);
        place(rom, from + 0x10, code);
        rom[from + 0x12] = 0x0D;
        for from in [from, from + 0x10] {
            g.set(0xFF51, (from >> 8) as u8);
            g.set(0xFF52, from as u8);
            g.set(0xFF53, (at >> 8) as u8);
            g.set(0xFF54, at as u8);
            g.call(at, a, count, 0);
        }
    }
}

#[cfg(feature = "sms")]
pub fn sms() -> Vec<u8> {
    const START: usize = 0x100;
    const LOOP: u32 = 0xC700;
    // Too large to do without a mapper.
    let mut rom = vec![0; 0x1_0000];
    let mut g = Game {
        cpu: z80(|at| op16(0x32, at)),
        code: Vec::new(),
    };
    // ld sp,DFF0; ld c,0; im 1
    g.put(&[0x31, 0xF0, 0xDF, 0x0E, 0, 0xED, 0x56]);
    // The frame's interrupt: ld a,E0; out (BF),a; ld a,81; out (BF),a; ei
    g.put(&[0x3E, 0xE0, 0xD3, 0xBF, 0x3E, 0x81, 0xD3, 0xBF, 0xFB]);
    g.set(0xFFFC, 8); // the cartridge's RAM
    let again = START + g.code.len();

    for (at, alias) in [
        (0xC100, 0xC100),
        (0xC200, 0xE200),
        (0xE300, 0xC300),
        (0xE400, 0xE400),
        (0x8100, 0x8100),
    ] {
        g.stores(at, alias);
    }
    // The cartridge's RAM changes banks.
    for (bank, count) in [(0x0C, 0x0D), (0x08, 0x0C)] {
        g.set(0xFFFC, bank);
        g.copy(0x8200, &[0x77, count, 0xC9]);
    }
    g.call(0x8200, 0x08, 1, 0xFFFC);
    g.call(0x8200, 0x0C, 1, 0xFFFC);
    g.set(0xFFFC, 8);

    g.waits(LOOP);
    g.put(&op16(0xC3, again as u32)); // jp

    place(&mut rom, START, &g.code);
    place(
        &mut rom,
        0,
        &[&[0xF3][..], &op16(0xC3, START as u32)].concat(),
    );
    // push af; in a,(BF); ld a,(LOOP); xor 1; ld (LOOP),a; pop af; ei; reti
    let change = [op16(0x3A, LOOP), vec![0xEE, 1], op16(0x32, LOOP)].concat();
    let (first, last) = ([0xF5, 0xDB, 0xBF], [0xF1, 0xFB, 0xED, 0x4D]);
    place(&mut rom, 0x38, &[&first[..], &change, &last].concat());
    place(&mut rom, 0x7FF0, b"TMR SEGA");
    rom[0x7FFF] = 0x4C;
    rom
}

/// Reads the line the picture is at, all the time, with and without a prefix
/// that does nothing but take 4 T-states: in its loop, and at every eighth
/// line's interrupt. Pause's NMI waits until such an interrupt waits too, and
/// drops it by reading the VDP's status: the next one comes after `retn`.
#[cfg(feature = "sms")]
pub fn sms_ports() -> Vec<u8> {
    const START: usize = 0x100;
    let mut code = vec![0x31, 0xF0, 0xDF, 0xED, 0x56]; // ld sp,DFF0; im 1
    // The VDP's registers: ld a,v; out (BF),a; ld a,80+n; out (BF),a
    for (n, v) in [(0, 0x14), (1, 0xE0), (10, 7)] {
        code.extend([0x3E, v, 0xD3, 0xBF, 0x3E, 0x80 | n, 0xD3, 0xBF]);
    }
    code.push(0xFB); // ei
    // in a,(7E); add a,e; rlca; ld e,a; and again with the prefix; jr
    code.extend([0xDB, 0x7E, 0x83, 0x07, 0x5F]);
    code.extend([0xDD, 0xDB, 0x7E, 0x83, 0x07, 0x5F, 0x18, 0xF3]);

    let mut rom = vec![0; 0x8000];
    let start = [&[0xF3][..], &op16(0xC3, START as u32)].concat(); // di; jp
    place(&mut rom, 0, &start);
    place(&mut rom, START, &code);
    // push af; in a,(7E); add a,d; rlca; ld d,a; in a,(BF); pop af; ei; reti
    let line = [
        0xF5, 0xDB, 0x7E, 0x82, 0x07, 0x57, 0xDB, 0xBF, 0xF1, 0xFB, 0xED, 0x4D,
    ];
    place(&mut rom, 0x38, &line);
    // push af; ld bc,300; dec bc; ld a,b; or c; jr nz, to the dec;
    // in a,(BF); pop af; retn
    let pause = [
        0xF5, 0x01, 0x00, 0x03, 0x0B, 0x78, 0xB1, 0x20, 0xFB, 0xDB, 0xBF, 0xF1, 0xED, 0x45,
    ];
    place(&mut rom, 0x66, &pause);
    place(&mut rom, 0x7FF0, b"TMR SEGA");
    rom[0x7FFF] = 0x4C;
    rom
}

/// A NES game of two 16 KiB banks on `mapper`. `play` writes what it does, and
/// its interrupts start with `first`.
#[cfg(feature = "nes")]
fn nes_game(mapper: u8, first: &[u8], play: fn(&mut Game)) -> Vec<u8> {
    const LOOP: u32 = 0x0700;
    /// The last bank, which is always there.
    const START: u32 = 0xE000;
    let mut g = Game {
        cpu: Cpu {
            up: 0xE8, // inx
            down: 0xCA,
            nop: 0xEA,
            ret: &[0x60],
            store: |at| op16(0x8D, at),
            store_in: |at| op16(0x8D, at),
            again: &[0x88, 0xD0], // dey; bne
            load: 0xA9,
            call: |at, a, count, _| [vec![0xA9, a, 0xA0, count], op16(0x20, at)].concat(),
        },
        code: Vec::new(),
    };
    // sei; cld; ldx #FF; txs; inx
    g.put(&[0x78, 0xD8, 0xA2, 0xFF, 0x9A, 0xE8]);
    let again = START + g.code.len() as u32;
    g.set(0x2000, 0x80); // the frame's interrupt
    play(&mut g);
    g.waits(LOOP);
    g.put(&op16(0x4C, again)); // jmp
    // pha; ...; lda LOOP; eor #up^down; sta LOOP; pla; rti
    let interrupt = START + g.code.len() as u32;
    let change = [op16(0xAD, LOOP), vec![0x49, 0xE8 ^ 0xCA], op16(0x8D, LOOP)].concat();
    g.put(&[&[0x48], first, &change, &[0x68, 0x40]].concat());

    let mut rom = vec![0; 0x10 + 0x8000 + 0x2000];
    place(&mut rom, 0, &[b'N', b'E', b'S', 0x1A, 2, 1, mapper << 4]);
    place(&mut rom, 0x10 + 0x6000, &g.code);
    for (at, to) in [(0x7FFA, interrupt), (0x7FFC, START), (0x7FFE, interrupt)] {
        place(&mut rom, 0x10 + at, &(to as u16).to_le_bytes());
    }
    rom
}

/// On an MMC3 with RAM.
#[cfg(feature = "nes")]
pub fn nes() -> Vec<u8> {
    nes_game(4, &[], |g| {
        for (at, alias) in [
            (0x0010, 0x0010),
            (0x0040, 0x0840),
            (0x0300, 0x0300),
            (0x0400, 0x1C00),
            (0x0D00, 0x0500),
            (0x1E00, 0x1600),
            (0x6100, 0x6100),
        ] {
            g.stores(at, alias);
        }
    })
}

/// On an MMC5, whose RAM can be in the windows ROM is in on other boards, and
/// in several of them at once.
#[cfg(feature = "nes")]
pub fn nes_mmc5() -> Vec<u8> {
    // Reading $5204 acknowledges the line's interrupt.
    nes_game(5, &[0xAD, 0x04, 0x52], |g| {
        g.set(0x2001, 0x08); // lines, and an interrupt at one
        g.set(0x5203, 100);
        g.set(0x5204, 0x80);
        g.put(&[0x58]); // cli
        g.set(0x5104, 2); // both kinds of RAM can be written
        g.set(0x5102, 2);
        g.set(0x5103, 1);
        for (window, bank) in [(0x5113, 1), (0x5114, 1), (0x5115, 2), (0x5116, 2)] {
            g.set(window, bank);
        }
        for (at, alias) in [
            (0x5C80, 0x5C80),
            (0x6100, 0x8100),
            (0x8200, 0x6200),
            (0x8300, 0x8300),
            (0xA100, 0xC100),
            (0xC200, 0xC200),
        ] {
            g.stores(at, alias);
        }
        // Bank switches, by code in the bank that goes.
        for (bank, count) in [(5, 0xCA), (4, 0xE8)] {
            g.set(0x5114, bank);
            g.copy(0x8400, &[0x8D, 0x14, 0x51, count, 0x60]); // sta 5114
        }
        g.call(0x8400, 4, 1, 0);
        g.call(0x8400, 5, 1, 0);
    })
}

#[cfg(feature = "snes")]
pub fn snes() -> Vec<u8> {
    const START: u32 = 0x8000;
    /// Where the frame's interrupt changes a loop, and where HDMA does.
    const LOOP: u32 = 0x7E_0700;
    const HDMA_LOOP: u32 = 0x7E_0600;
    /// What DMA and HDMA read.
    const DMA_FROM: u32 = 0xF000;
    const HDMA_FROM: u32 = 0xF100;
    let mut g = Game {
        cpu: Cpu {
            up: 0xE8, // inx
            down: 0xCA,
            nop: 0xEA,
            ret: &[0x6B], // rtl
            store: |at| op24(0x8F, at),
            store_in: |at| op24(0x8F, at),
            again: &[0x88, 0xD0], // dey; bne
            load: 0xA9,
            call: |at, a, count, _| [vec![0xA9, a, 0xA0, count], op24(0x22, at)].concat(),
        },
        code: Vec::new(),
    };
    let mut rom = vec![0; 0x8000];
    let rom_at = |a: u32| a as usize - 0x8000;
    // sei; clc; xce; rep #30; ldx #1FFF; txs; sep #30; ldx #0
    g.put(&[0x78, 0x18, 0xFB, 0xC2, 0x30, 0xA2, 0xFF, 0x1F, 0x9A]);
    g.put(&[0xE2, 0x30, 0xA2, 0]);
    // HDMA writes a line's change, then where the next goes, to $2180-$2183.
    let mut table = Vec::new();
    for _ in 0..2 {
        table.push(0x80 | 100);
        for line in 0..100 {
            table.push(if line & 1 == 0 { 0xCA } else { 0xE8 });
            table.extend(&op24(0, HDMA_LOOP)[1..]);
        }
    }
    place(&mut rom, rom_at(HDMA_FROM), &table);
    g.copy(
        0x4310,
        &[4, 0x80, HDMA_FROM as u8, (HDMA_FROM >> 8) as u8, 0],
    );
    let again = START + g.code.len() as u32;
    g.set(0x4200, 0x80); // the frame's interrupt

    for (at, alias) in [
        (0x7E_0300, 0x7E_0300),
        (0x7E_0400, 0x00_0400),
        (0x00_0500, 0x7E_0500),
        (0x80_0800, 0x3F_0800),
        (0x7F_1000, 0x7F_1000),
        (0x70_0100, 0x70_0100),
        (0x70_0200, 0xF0_0200),
        // Two kilobytes, which repeat.
        (0x70_0300, 0x70_0B00),
    ] {
        g.stores(at, alias);
    }

    // Sixteen bits, the first over a NOP: rep #20; sta; nop; inx; sep #20.
    let at = 0x7E_0900;
    let code = [
        vec![0xC2, 0x20],
        op24(0x8F, at + 6),
        vec![0xEA, 0xE8, 0xE2, 0x20, 0x6B],
    ];
    g.copy(at, &code.concat());
    for to in [0xE8, 0xCA] {
        g.put(&[0xA9, to, 0xEB]); // lda #to; xba
        g.call(at, 0xEA, 1, 0);
    }

    // By the register that writes to work RAM, which HDMA would move.
    g.set(0x420C, 0);
    let at = 0x7E_2000;
    g.copy(at, &[op24(0x8F, 0x2180), vec![0xE8, 0x6B]].concat());
    for to in [0xE8, 0xCA] {
        g.copy(0x2181, &op24(0, at + 4)[1..]);
        g.call(at, to, 1, 0);
    }

    // By DMA to it.
    let at = 0x7E_2100;
    let mut code = [op24(0x8F, 0x420B), vec![0xE8, 0x6B]].concat();
    g.copy(at, &code);
    for (from, to) in [(DMA_FROM, 0xE8), (DMA_FROM + 0x10, 0xCA)] {
        code[4] = to;
        place(&mut rom, rom_at(from), &code);
        g.copy(0x4300, &[0, 0x80, from as u8, (from >> 8) as u8, 0, 6, 0]);
        g.copy(0x2181, &op24(0, at)[1..]);
        g.call(at, 1, 1, 0);
    }

    // HDMA is turned on in the vertical blank: lda $004212; bpl
    g.put(&[0xAF, 0x12, 0x42, 0x00, 0x10, 0xFA]);
    g.copy(0x2181, &op24(0, HDMA_LOOP)[1..]);
    g.set(0x420C, 2);
    for _ in 0..8 {
        g.waits(HDMA_LOOP);
    }
    // Until the next.
    for _ in 0..24 {
        g.waits(LOOP);
    }
    g.put(&op16(0x4C, again)); // jmp
    // sep #20; pha; lda LOOP; eor #up^down; sta LOOP; pla; rti
    let interrupt = START + g.code.len() as u32;
    let change = [op24(0xAF, LOOP), vec![0x49, 0xE8 ^ 0xCA], op24(0x8F, LOOP)].concat();
    g.put(&[&[0xE2, 0x20, 0x48][..], &change, &[0x68, 0x40]].concat());

    place(&mut rom, 0, &g.code);
    place(&mut rom, 0x7FC0, b"CODE IN RAM          ");
    // LoROM with save RAM, then the checksum.
    place(&mut rom, 0x7FD5, &[0x20, 2, 5, 1, 1]);
    place(&mut rom, 0x7FDC, &[0xCD, 0xAB, 0x32, 0x54]);
    place(&mut rom, 0x7FEA, &(interrupt as u16).to_le_bytes());
    place(&mut rom, 0x7FFC, &(START as u16).to_le_bytes());
    rom
}
