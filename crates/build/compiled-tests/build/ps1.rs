//! PlayStation games, each a BIOS alone: a free one, and one made up of blocks
//! of random instructions. Each block has its own registers, and they run one
//! after another for ever. Interrupts come as they will. An instruction that
//! fails, as one that reads a word from an odd address does, goes on to the
//! next block.

use crate::random::Random;
use hoist_ps1::disc::{BootPack, DiscInfo, SECTOR, Track};

const BLOCKS: u32 = 800;
/// Where the BIOS is, and what fails or interrupts goes to.
const BIOS: u32 = 0xBFC0_0000;
const VECTOR: u32 = BIOS + 0x180;
const SIZE: usize = 512 << 10;
/// Some blocks run from RAM, two at each place from here, and two places to
/// a page: code in RAM is compiled a page at a time.
const IN_RAM: u32 = 0x8010_0000;
const RAM_STEP: u32 = 0x800;
const RAM_BLOCK: u32 = 0x100;
/// Others change instructions of their own just before those run: two at
/// each place too, each alone on a page. Half end across the page's end, and
/// change their last delay slot, on the next: nothing else, as any change to
/// a page has the whole of it checked again. Each block runs twice, and the
/// first time what it stores is what was there.
const CHANGING: u32 = 0x8014_0000;
const CHANGING_STEP: u32 = 0x2000;
/// What such a block stores, a word for each of its changes.
const CHANGED: u32 = 0x8002_0000;
const CHANGES: u32 = 2;
/// What loads and stores reach, 32 KiB each way.
const DATA: u32 = 0x0003_0000;
/// The status register: vectors in ROM, the GTE on, interrupts on.
const STATUS: u32 = 0x5040_0401;
/// With the cache taking the stores, among them an interrupt handler's, so
/// interrupts are off.
const ISOLATED: u32 = 0x5041_0400;

// Registers that random instructions leave alone.
const COUNT: u32 = 19;
/// In RAM, for loads and stores, and one for the scratchpad.
const BASES: [u32; 3] = [20, 21, 22];
const PAD: u32 = 23;
/// For a jump, just before it.
const FAR: u32 = 25;
/// The interrupt handler's.
const K0: u32 = 26;
const K1: u32 = 27;
/// The next block.
const NEXT: u32 = 28;
const RA: u32 = 31;

const fn special(function: u32, rs: u32, rt: u32, rd: u32) -> u32 {
    rs << 21 | rt << 16 | rd << 11 | function
}

const fn immediate(op: u32, rs: u32, rt: u32, v: u32) -> u32 {
    op << 26 | rs << 21 | rt << 16 | v & 0xFFFF
}

const fn jr(rs: u32) -> u32 {
    special(0x08, rs, 0, 0)
}

const NOP: u32 = 0;
const RFE: u32 = 0x4200_0010;
/// mtc0 r24, the status register
const SET_STATUS: u32 = 0x4098_6000;

struct Writer {
    bios: Vec<u32>,
    random: Random,
}

impl Writer {
    fn here(&self) -> u32 {
        BIOS + self.bios.len() as u32 * 4
    }

    fn put(&mut self, words: &[u32]) {
        self.bios.extend(words);
    }

    /// Set `reg` to `v`, in two instructions.
    fn set(&mut self, reg: u32, v: u32) {
        self.put(&[immediate(0x0F, 0, reg, v >> 16)]); // lui
        self.put(&[immediate(0x0D, reg, reg, v)]); // ori
    }

    /// `set` written at `at` before `v` was known.
    fn patch(&mut self, at: u32, v: u32) {
        let i = (at - BIOS) as usize / 4;
        self.bios[i] = self.bios[i] & !0xFFFF | v >> 16;
        self.bios[i + 1] = self.bios[i + 1] & !0xFFFF | v & 0xFFFF;
    }

    /// Any register.
    fn from(&mut self) -> u32 {
        self.random.next() % 32
    }

    /// One a random instruction may write.
    fn to(&mut self) -> u32 {
        loop {
            let reg = self.random.next() % RA;
            if !matches!(reg, COUNT..=PAD | K0..=NEXT) {
                return reg;
            }
        }
    }

    /// A random instruction that goes on to the next one or fails.
    fn instruction(&mut self) -> u32 {
        let (rs, rt, rd) = (self.from(), self.from(), self.to());
        let v = self.random.next();
        match self.random.next() % 32 {
            // Shifts, by a constant and by a register.
            0..3 => special(self.random.pick(&[0x00, 0x02, 0x03]), 0, rt, rd) | v & 0x7C0,
            3..5 => special(self.random.pick(&[0x04, 0x06, 0x07]), rs, rt, rd),
            // To and from HI and LO, multiplies and divisions.
            5..7 => special(self.random.pick(&[0x10, 0x12]), 0, 0, rd),
            7 => special(self.random.pick(&[0x11, 0x13]), rs, 0, 0),
            8..10 => special(self.random.pick(&[0x18, 0x19, 0x1A, 0x1B]), rs, rt, 0),
            // add to nor, and slt and sltu. add and sub can fail.
            10..15 => special(self.random.pick(&[0x20, 0x22]) | v & 1, rs, rt, rd),
            15..17 => special(0x24 | v & 3, rs, rt, rd),
            17 => special(0x2A | v & 1, rs, rt, rd),
            // addi to lui.
            18..21 => immediate(0x08 | v >> 16 & 7, rs, rd, v),
            // lb to lwr, and sb to swr.
            21..25 => {
                let op = 0x20 | (self.random.next() % 7);
                self.access(op, rd)
            }
            25..28 => {
                let op = self.random.pick(&[0x28, 0x29, 0x2A, 0x2B, 0x2E]);
                self.access(op, rt)
            }
            // The GTE's registers: mfc2, cfc2, mtc2, ctc2, lwc2 and swc2.
            28 => match v % 3 {
                0 => 0x4800_0000 | (v >> 8 & 1) << 22 | rd << 16 | rs << 11,
                1 => 0x4880_0000 | (v >> 8 & 1) << 22 | rt << 16 | rs << 11,
                _ => {
                    let op = self.random.pick(&[0x32, 0x3A]);
                    self.access(op, rt)
                }
            },
            // Its functions.
            29..31 => {
                let function = self.random.pick(&[
                    0x01, 0x06, 0x0C, 0x10, 0x11, 0x12, 0x13, 0x14, 0x16, 0x1B, 0x1C, 0x1E, 0x20,
                    0x28, 0x29, 0x2A, 0x2D, 0x2E, 0x30, 0x3D, 0x3E, 0x3F,
                ]);
                0x4A00_0000 | v & 0x1F_FFC0 | function
            }
            // Rarely: syscall, break, mtc0 and mfc0 of the breakpoint
            // registers, and mfc0 of the status register.
            _ => match v % 8 {
                0 => 0x0C,
                1 => 0x0D,
                2..4 => 0x4080_0000 | rt << 16 | self.random.pick(&[3, 5, 7, 9, 11]) << 11,
                4..6 => 0x4000_0000 | rd << 16 | self.random.pick(&[3, 5, 7, 9, 11]) << 11,
                _ => 0x4000_0000 | rd << 16 | 12 << 11,
            },
        }
    }

    /// One for the delay slot of a jump, where failing isn't supported.
    fn slot(&mut self) -> u32 {
        loop {
            let word = self.instruction();
            if !matches!(word, 0x0C | 0x0D) {
                return word;
            }
        }
    }

    /// The load or store `op`, mostly where its address may be.
    fn access(&mut self, op: u32, rt: u32) -> u32 {
        let v = self.random.next();
        let (base, offset) = match v >> 16 & 7 {
            0 => (PAD, v & 0x3FF),
            _ => (self.random.pick(&BASES), v),
        };
        let size = match op {
            0x21 | 0x25 | 0x29 => 2,
            0x23 | 0x2B | 0x32 | 0x3A => 4,
            _ => 1,
        };
        let fails = self.random.one_in(16);
        immediate(
            op,
            base,
            rt,
            if fails { offset } else { offset & !(size - 1) },
        )
    }

    /// A branch `over` instructions past its delay slot.
    fn branch(&mut self, over: u32) -> u32 {
        let (rs, rt) = (self.from(), self.from());
        match self.random.next() % 6 {
            // bltz and bgez, which can link.
            0 => immediate(0x01, rs, self.random.next() & 1, over),
            1 => immediate(0x01, rs, 0x10 | self.random.next() & 1, over),
            2 => immediate(0x06, rs, 0, over), // blez
            3 => immediate(0x07, rs, 0, over), // bgtz
            n => immediate(n, rs, rt, over),   // beq and bne
        }
    }

    /// Change `i` of a block: a store to the instruction `on` past it.
    /// Returns the `set` that needs that one's address, and the address,
    /// here in the BIOS.
    fn change(&mut self, i: u32, on: u32) -> (u32, u32) {
        self.set(FAR, CHANGED + i * 4);
        self.put(&[immediate(0x23, FAR, 24, 0)]); // lw r24,(FAR)
        let set = self.here();
        self.set(FAR, 0);
        self.put(&[immediate(0x2B, FAR, 24, 0)]); // sw r24,(FAR)
        (set, self.here() + on * 4)
    }

    /// Have a block's changes store other words than the ones there, then
    /// run it at `ram` again.
    fn again(&mut self, ram: u32) {
        self.set(FAR, CHANGED);
        for i in 0..CHANGES {
            let word = self.slot();
            self.set(24, word);
            self.put(&[immediate(0x2B, FAR, 24, i * 4)]); // sw r24,i*4(FAR)
        }
        self.set(FAR, ram);
        self.put(&[jr(FAR), NOP]);
    }

    /// A block's instructions, with a loop, branches and a call.
    fn body(&mut self, subroutine: Option<u32>) {
        let count = 8 + self.random.next() % 8;
        let mut top = None;
        for i in 0..count {
            if i == 2 && self.random.one_in(3) {
                self.put(&[immediate(0x09, 0, COUNT, 3)]); // li COUNT,3
                top = Some(self.here());
            }
            if self.random.one_in(4) {
                // Past one or two instructions, and one always run.
                let over = 1 + self.random.next() % 2;
                let branch = self.branch(over + 1);
                let slot = self.slot();
                self.put(&[branch, slot]);
                for _ in 0..over {
                    let word = self.instruction();
                    self.put(&[word]);
                }
            }
            let word = self.instruction();
            self.put(&[word]);
            if let Some(at) = top.filter(|_| i == 6) {
                self.put(&[immediate(0x09, COUNT, COUNT, 0xFFFF)]); // addiu COUNT,-1
                let back = at.wrapping_sub(self.here() + 4) >> 2;
                let slot = self.slot();
                self.put(&[immediate(0x05, COUNT, 0, back), slot]); // bnez COUNT
                top = None;
            }
        }
        if let Some(at) = subroutine {
            // A jump that reaches it from RAM too.
            self.set(FAR, at);
            let slot = self.slot();
            self.put(&[special(0x09, FAR, 0, RA), slot]); // jalr FAR
        }
    }
}

/// The image `hoist build` would make of the made up one.
pub fn random() -> Vec<u8> {
    let mut w = Writer {
        bios: Vec::new(),
        random: Random(0x2545_F491),
    };
    // Set up the interrupts: the vertical blank's, and one every 5,000
    // cycles from the third timer.
    let start = w.here();
    w.set(8, 0x1F80_0000);
    for (at, v) in [(0x1128, 5000), (0x1124, 0x58), (0x1074, 0x41)] {
        w.put(&[immediate(0x09, 0, 9, v), immediate(0x2B, 8, 9, at)]);
    }
    w.set(24, STATUS);
    w.put(&[SET_STATUS]);
    let first = w.here() + 16;
    w.set(NEXT, first);
    w.put(&[jr(NEXT), NOP]);

    // The vector.
    assert!(w.here() <= VECTOR);
    w.bios.resize((VECTOR - BIOS) as usize / 4, 0);
    w.put(&[
        0x4000_6800 | K0 << 16,         // mfc0 K0,cause
        immediate(0x0F, 0, K1, 0x1F80), // lui K1,0x1F80
        immediate(0x0C, K0, K0, 0x7C),  // andi K0,0x7C
        immediate(0x05, K0, 0, 6),      // bnez K0,failed
        NOP,
        immediate(0x2B, K1, 0, 0x1070), // no interrupt waits
        0x4000_7000 | K0 << 16,         // mfc0 K0,epc
        NOP,
        jr(K0),
        RFE,
        jr(NEXT), // failed
        RFE,
    ]);

    let mut subroutines = Vec::new();
    for _ in 0..32 {
        subroutines.push(w.here());
        for _ in 0..4 {
            let word = w.instruction();
            w.put(&[word]);
        }
        let slot = w.slot();
        w.put(&[jr(RA), slot]);
    }

    // The set up jumps here.
    let blocks = w.here();
    w.patch(first - 16, blocks);
    for n in 0..BLOCKS {
        let next = w.here();
        w.set(NEXT, 0);
        for reg in 1..RA {
            if matches!(reg, COUNT | K0..=NEXT) {
                continue;
            }
            let v = w.random.next();
            let v = match (reg, v >> 28) {
                (PAD, _) => 0x1F80_0000,
                // RAM shows four times over, in each of three segments.
                (20..=22, _) => {
                    let segment = [0, 0x8000_0000, 0xA000_0000][(v >> 20) as usize % 3];
                    segment | (v >> 16 & 3) << 21 | (DATA + (v & 0x3FFC))
                }
                (_, 0) => 0,
                (_, 1) => 0x8000_0000,
                (_, 2..4) => v & 0xFF,
                (_, 4..6) => (v & 0x7F).wrapping_neg(),
                _ => v,
            };
            // Most can keep what the last block left.
            if matches!(reg, 20..=PAD) || w.random.one_in(3) {
                w.set(reg, v);
            }
        }
        if let 5 | 6 = n % 8 {
            w.set(24, if n % 8 == 5 { ISOLATED } else { STATUS });
            w.put(&[SET_STATUS]);
        }
        let changing = n % 8 == 3;
        let crossing = changing && n < BLOCKS / 2;
        let in_ram = n % 8 == 7 || changing;
        let mut ram = IN_RAM + n / 8 % (BLOCKS / 16) * RAM_STEP;
        let mut source = 0;
        // What sets where it goes, and where it is jumped to.
        let mut places = [0; 2];
        // And what sets the words it stores at first.
        let mut stored = Vec::new();
        if in_ram {
            source = w.here();
            w.set(24, 0);
            places[0] = w.here();
            w.set(25, 0);
            w.put(&[
                immediate(0x09, 25, 8, RAM_BLOCK), // addiu r8,r25,RAM_BLOCK
                immediate(0x23, 24, 9, 0),         // lw r9,(r24)
                immediate(0x09, 24, 24, 4),        // addiu r24,4
                immediate(0x2B, 25, 9, 0),         // sw r9,(r25)
                immediate(0x09, 25, 25, 4),        // addiu r25,4
                immediate(0x05, 25, 8, 0xFFFB),    // bne r25,r8,-5
                NOP,
            ]);
            if changing {
                w.set(FAR, CHANGED);
                for i in 0..CHANGES {
                    stored.push(w.here());
                    w.set(24, 0);
                    w.put(&[immediate(0x2B, FAR, 24, i * 4)]); // sw r24,i*4(FAR)
                }
            }
            places[1] = w.here();
            w.set(FAR, 0);
            w.put(&[jr(FAR), NOP]);
            let at = w.here();
            w.patch(source, at);
        }
        let start = w.here();
        let mut changes = Vec::new();
        if changing && !crossing {
            // The next instruction, then one a branch goes to, from its
            // delay slot.
            changes.push(w.change(0, 0));
            let word = w.instruction();
            w.put(&[word]);
            let (set, _) = w.change(1, 0);
            let store = w.bios.pop().unwrap();
            w.put(&[immediate(0x04, 0, 0, 2), store]); // b past the next
            let words = [w.instruction(), w.instruction()];
            w.put(&words);
            changes.push((set, w.here() - 4));
        }
        let call = w.random.one_in(4);
        let call = call.then(|| w.random.pick(&subroutines));
        w.body(call);
        if crossing {
            // The last delay slot.
            changes.push(w.change(0, 1));
        }
        let slot = w.slot();
        w.put(&[jr(NEXT), slot]);
        if in_ram {
            let length = w.here() - start;
            assert!(length <= RAM_BLOCK, "a block too long from {source:#x}");
            if changing {
                ram = CHANGING + n / 8 % (BLOCKS / 16) * CHANGING_STEP;
                if crossing {
                    ram += CHANGING_STEP / 2 + 4 - length;
                }
            }
            for at in places {
                w.patch(at, ram);
            }
            for (&(set, at), &stored) in changes.iter().zip(&stored) {
                w.patch(set, ram + at - start);
                let word = w.bios[(at - BIOS) as usize / 4];
                w.patch(stored, word);
            }
        }
        let mut next = next;
        if changing {
            let again = w.here();
            w.patch(next, again);
            next = again;
            w.set(NEXT, 0);
            w.again(ram);
        }
        let after = if n == BLOCKS - 1 { blocks } else { w.here() };
        w.patch(next, after);
    }

    assert_eq!(start, BIOS);
    let mut bios: Vec<u8> = w.bios.iter().flat_map(|w| w.to_le_bytes()).collect();
    assert!(bios.len() <= SIZE, "{} bytes", bios.len());
    bios.resize(SIZE, 0);
    image(bios)
}

/// Talks to the devices in both ports all the time, and keeps what they
/// answered: pads, a Multitap's one at a time and all together, and cards.
pub fn controllers() -> Vec<u8> {
    const KEPT: u32 = 0x8001_0000;
    const PORT: u32 = 8;
    const TABLE: u32 = 9;
    const TO: u32 = 10;
    const SELECT: u32 = 11;
    const LEFT: u32 = 12;
    const V: u32 = 13;
    const SUM: u32 = 14;
    const WAIT: u32 = 15;
    let mut w = Writer {
        bios: Vec::new(),
        random: Random(0),
    };
    // What to send, each with its length: all four pads get the bytes given.
    let all = |pad: [u8; 8]| [&[1, 0x42, 1][..], &pad.repeat(4)].concat();
    let config = |on| [0x43, 0, on, 0, 0, 0, 0, 0];
    let sends = [
        vec![1, 0x42, 0, 0, 0, 0, 0, 0, 0, 0],
        vec![3, 0x42, 0, 0, 0],
        vec![1, 0x42, 1, 0, 0],
        all(config(1)),
        all([0x44, 0, 1, 3, 0, 0, 0, 0]), // the sticks on
        all([0x4D, 0, 0, 1, 0xFF, 0xFF, 0xFF, 0xFF]),
        all(config(0)),
        all([0x42, 0, 1, 0x80, 0, 0, 0, 0]), // both motors
        all([0; 8]),
        vec![1, 0x42, 1, 0, 0],
        vec![1, 0x43, 0, 1, 0],
        vec![1, 0x42, 1, 0, 0],
        vec![4, 0x42, 0, 0, 0, 0, 0, 0, 0, 0],
        vec![0x81, 0x53, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        vec![0x82, 0x53, 0, 0],
    ];
    let first = w.here();
    w.set(PORT, 0x1F80_1040);
    w.set(SUM, 0);
    let again = w.here();
    let table = w.here();
    w.set(TABLE, 0);
    w.set(TO, KEPT);
    let send = w.here();
    w.put(&[
        immediate(0x24, TABLE, SELECT, 0),       // lbu SELECT,(TABLE)
        immediate(0x24, TABLE, LEFT, 1),         // lbu LEFT,1(TABLE)
        immediate(0x09, TABLE, TABLE, 2),        // addiu TABLE,2
        special(0, 0, SELECT, SELECT) | 13 << 6, // sll SELECT,13
        immediate(0x0D, SELECT, SELECT, 0x1013), // ori SELECT,0x1013
        immediate(0x29, PORT, 0, 0xA),           // sh 0,0xA(PORT)
        immediate(0x29, PORT, SELECT, 0xA),      // sh SELECT,0xA(PORT)
    ]);
    let byte = w.here();
    w.put(&[
        immediate(0x24, TABLE, V, 0),     // lbu V,(TABLE)
        immediate(0x09, TABLE, TABLE, 1), // addiu TABLE,1
        immediate(0x28, PORT, V, 0),      // sb V,(PORT)
        immediate(0x25, PORT, V, 4),      // lhu V,4(PORT)
        NOP,
        immediate(0x0C, V, V, 2),                  // andi V,2
        immediate(0x04, V, 0, -4i32 as u32),       // beqz V,-4
        immediate(0x0D, 0, WAIT, 15),              // ori WAIT,0,15
        immediate(0x05, WAIT, 0, -1i32 as u32),    // bnez WAIT,*
        immediate(0x09, WAIT, WAIT, -1i32 as u32), // addiu WAIT,-1
        // Whether it wants more, then what it answered.
        immediate(0x25, PORT, V, 4),
        NOP,
        special(0x21, SUM, V, SUM),  // addu SUM,V
        immediate(0x24, PORT, V, 0), // lbu V,(PORT)
        NOP,
        special(0x21, SUM, V, SUM),
        special(0, 0, SUM, WAIT) | 5 << 6,         // sll WAIT,SUM,5
        special(0x02, 0, SUM, SUM) | 27 << 6,      // srl SUM,27
        special(0x25, SUM, WAIT, SUM),             // or SUM,WAIT
        immediate(0x28, TO, V, 0),                 // sb V,(TO)
        immediate(0x09, TO, TO, 1),                // addiu TO,1
        immediate(0x09, LEFT, LEFT, -1i32 as u32), // addiu LEFT,-1
    ]);
    let branch = |w: &mut Writer, reg: u32, to: u32| {
        let back = (to as i32 - w.here() as i32 - 4) / 4;
        w.put(&[immediate(0x05, reg, 0, back as u32), NOP]); // bnez
    };
    branch(&mut w, LEFT, byte);
    w.put(&[immediate(0x24, TABLE, V, 0), NOP]); // lbu V,(TABLE), FF at the end
    w.put(&[immediate(0x0E, V, V, 0xFF)]); // xori V,FF
    branch(&mut w, V, send);
    w.set(NEXT, again);
    w.put(&[jr(NEXT), NOP]);
    let at = w.here();
    w.patch(table, at);
    assert_eq!(first, BIOS);

    let mut bios: Vec<u8> = w.bios.iter().flat_map(|w| w.to_le_bytes()).collect();
    for port in [0, 1] {
        for bytes in &sends {
            bios.extend([port, bytes.len() as u8]);
            bios.extend(bytes);
        }
    }
    bios.push(0xFF);
    bios.resize(SIZE, 0);
    image(bios)
}

/// The image of a console with `bios`, and a blank disc in.
pub fn image(bios: Vec<u8>) -> Vec<u8> {
    const SECTORS: u32 = 100;
    let disc = DiscInfo {
        tracks: vec![Track {
            number: 1,
            audio: false,
            pregap: 0,
            start: 0,
        }],
        sectors: SECTORS,
        gaps: vec![],
        bad_q: vec![],
        files: vec![],
        licence: String::new(),
    };
    let discs = vec![disc];
    BootPack { bios, discs }.write(&[&[0; SECTORS as usize * SECTOR]])
}
