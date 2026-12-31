//! Made up Mega Drive games, as there are no free test ROMs to build.
//!
//! [`rom`] has blocks of random instructions, each with its own registers, that
//! run one after another for ever. Interrupts come as they will. An instruction
//! that fails, as one that reads a word from an odd address does, goes on to
//! the next block. In [`z80`], the Z80 changes the 68000's code as it runs.
//! In [`banks`], the 68000 changes the bank it runs from. [`interrupts`] waits
//! for them. [`colours`] is the one with a picture and sound.

use crate::random::Random;
use hoist_genesis::cpu::lift;
use hoist_ir::{Exit, Inst, Op, any, sets};
use hoist_isa_68000::{A7, OSP, SYS, d};

const BLOCKS: u32 = 800;
/// Where code starts, past the vectors and the header.
const START: u32 = 0x400;
const STACK: u32 = 0xFF_FF00;
/// Some blocks run from RAM, two at each place from here.
const IN_RAM: u32 = 0xFF_C000;

struct Writer {
    rom: Vec<u16>,
    random: Random,
}

impl Writer {
    fn here(&self) -> u32 {
        self.rom.len() as u32 * 2
    }

    fn put(&mut self, words: &[u16]) {
        self.rom.extend(words);
    }

    /// An instruction with a 32-bit operand.
    fn long(&mut self, op: u16, v: u32) {
        self.put(&[op, (v >> 16) as u16, v as u16]);
    }

    /// A random instruction that goes on to the next one or fails, leaves
    /// the CPU's mode alone, and is one `ok` allows.
    fn instruction(&mut self, ok: impl Fn(&Inst) -> bool) -> Vec<u16> {
        loop {
            let mut words: Vec<u16> = (0..5).map(|_| self.random.next() as u16).collect();
            // More of the kinds that have few encodings.
            words[0] = match self.random.next() % 32 {
                0..5 => 0x4000 | words[0] & 0xFFF,
                5 => 0x80C0 | words[0] & 0xF3F, // divu
                6 => 0x81C0 | words[0] & 0xE3F, // divs
                7 => 0x4180 | words[0] & 0xE3F, // chk
                8 => 0x4E40 | words[0] & 0x3F,  // trap and others
                _ => words[0],
            };
            let inst = lift(0, &mut |a| {
                words
                    .get(a as usize / 2)
                    .map_or(0, |w| w.to_be_bytes()[a as usize & 1])
            });
            let name = inst.asm.split(['.', ' ']).next().unwrap_or("");
            let fails = matches!(name, "divs" | "divu" | "chk" | "trapv" | "trap");
            // Pushes and pops are all that move the stack, which has to stay
            // where a failure can use it.
            let stack = fails
                || !sets(&inst.ops, &[A7])
                || name == "pea"
                || (inst.asm.contains("(a7)+") || inst.asm.contains("-(a7)"))
                    && !inst.asm.ends_with(",a7")
                    && name != "movem";
            let mode = sets(&inst.ops, &[SYS, OSP]);
            if (inst.exit == Exit::Next && !mode || fails) && stack && ok(&inst) {
                return words[..inst.len as usize / 2].to_vec();
            }
        }
    }

    /// A block's instructions, with a loop, branches and a call.
    fn body(&mut self, count: u32, subroutine: Option<u32>) {
        let mut top = None;
        for i in 0..count {
            if i == 2 && self.random.one_in(3) {
                self.put(&[0x7E03]); // moveq #3,d7
                top = Some(self.here());
            }
            let looping = top.is_some();
            let words = self.instruction(|i| !looping || !sets(&i.ops, &[d(7)]));
            if self.random.one_in(4) {
                // Bcc past it.
                let condition = 2 + self.random.next() as u16 % 14;
                self.put(&[0x6000 | condition << 8 | (words.len() as u16 * 2)]);
            }
            self.put(&words);
            if self.random.one_in(16) {
                self.put(&[0x4E56, 0xFFF8, 0x4E5E]); // link a6,#-8; unlk a6
            }
            if let Some(at) = top.filter(|_| i == 5) {
                let back = at.wrapping_sub(self.here() + 2);
                self.put(&[0x51CF, back as u16]); // dbra d7
                top = None;
            }
        }
        if let Some(at) = subroutine {
            self.long(0x4EB9, at); // jsr
            let words = self.instruction(|_| true);
            self.put(&words);
        }
    }

    /// The registers a block starts with: D0-D7 and A0-A6.
    fn registers(&mut self) {
        for i in 0..15 {
            let v = self.random.next();
            let v = match (i < 8, self.random.next() % 8) {
                (true, 0) => 0,
                (true, 1) => 0x8000_0000,
                (true, 2) => v & 0xFF,
                (true, 3) => (v & 0x7F).wrapping_neg(),
                (true, _) => v,
                // Mostly somewhere words can be.
                (false, 0) => v,
                (false, _) => 0xFF_0000 | v & 0xFFFE,
            };
            self.put(&[(v >> 16) as u16, v as u16]);
        }
    }

    /// Write `v` over the operand at `at`.
    fn patch(&mut self, at: u32, v: u32) {
        self.rom[at as usize / 2] = (v >> 16) as u16;
        self.rom[at as usize / 2 + 1] = v as u16;
    }
}

pub fn rom() -> Vec<u8> {
    let mut w = Writer {
        rom: vec![0; START as usize / 2],
        random: Random(0x2545_F491),
    };
    // What fails: on to the next block, which the user's stack pointer has.
    let failed = w.here();
    w.long(0x4FF9, STACK); // lea STACK,sp
    w.put(&[0x4E68, 0x4ED0]); // move usp,a0; jmp (a0)
    let interrupt = w.here();
    w.long(0x52B9, STACK + 4); // addq.l #1,STACK+4
    w.put(&[0x4E73]); // rte
    let mut subroutines = Vec::new();
    for _ in 0..32 {
        subroutines.push(w.here());
        for _ in 0..4 {
            let stores = |op: &Op| matches!(op, Op::Store { .. });
            let words = w.instruction(|i| !sets(&i.ops, &[A7]) && !any(&i.ops, stores));
            w.put(&words);
        }
        w.put(&[0x4E75]); // rts
    }

    let first = w.here();
    for n in 0..BLOCKS {
        if n % 64 == 0 {
            // Both of the VDP's interrupts, and the display, on again.
            for register in [0x8014u16, 0x8164, 0x8A20, 0x8F02] {
                w.put(&[0x33FC, register, 0x00C0, 0x0004]);
            }
        }
        if n % 64 == 32 {
            // The interrupts off, so that they wait for the write above.
            for register in [0x8004u16, 0x8144] {
                w.put(&[0x33FC, register, 0x00C0, 0x0004]);
            }
        }
        let ram = IN_RAM + n / 8 % 50 * 0x80;
        let in_ram = n % 8 == 7;
        let mut source = 0;
        if in_ram {
            source = w.here() + 2;
            w.long(0x41F9, 0); // lea source,a0
            w.long(0x43F9, ram); // lea ram,a1
            w.put(&[0x303C, 0x3F, 0x32D8, 0x51C8, 0xFFFC]); // 64 words
        }
        let next = w.here() + 2;
        w.long(0x41F9, 0); // lea next,a0
        w.put(&[0x4E60]); // move a0,usp
        w.long(0x4FF9, STACK); // lea STACK,sp
        w.put(&[0x4CF9, 0x7FFF, 0, 0]); // movem.l registers,d0-a6
        let registers = w.here() - 4;
        // move #flags,sr
        let flags = w.random.next() as u16 & 0x1F;
        w.put(&[0x46FC, 0x2300 | flags]);
        if in_ram {
            w.long(0x4EF9, ram); // jmp ram
            let at = w.here();
            w.patch(source, at);
        }
        let start = w.here();
        let call = w.random.one_in(4);
        let call = call.then(|| subroutines[w.random.next() as usize % 32]);
        // RAM's have less room.
        let count = 6 + w.random.next() % if in_ram { 2 } else { 8 };
        w.body(count, call);
        let jump = w.here() + 2;
        w.long(0x4EF9, 0); // jmp next
        assert!(!in_ram || w.here() - start <= 0x80, "a block too long");
        let at = w.here();
        w.patch(registers, at);
        w.registers();
        let after = if n == BLOCKS - 1 { first } else { w.here() };
        w.patch(next, after);
        w.patch(jump, after);
    }

    w.patch(0, STACK);
    w.patch(4, first);
    for vector in 2..64 {
        let by = if matches!(vector, 28 | 30) {
            interrupt
        } else {
            failed
        };
        w.patch(vector * 4, by);
    }
    image(&w.rom, b"INSTRUCTIONS")
}

/// A ROM of `words`, with a header.
fn image(words: &[u16], title: &[u8]) -> Vec<u8> {
    let mut rom: Vec<u8> = words.iter().flat_map(|w| w.to_be_bytes()).collect();
    rom[0x100..0x110].copy_from_slice(b"SEGA MEGA DRIVE ");
    rom[0x150..0x150 + title.len()].copy_from_slice(title);
    rom[0x1F0..0x1F3].copy_from_slice(b"JUE");
    rom
}

/// Changes the backdrop's colour as fast as it can, so that the picture shows
/// how long each instruction takes. Each frame's interrupt adds what is pressed
/// to the colour, and plays a note by it.
pub fn colours() -> Vec<u8> {
    let mut w = Writer {
        rom: vec![0; START as usize / 2],
        random: Random(0),
    };
    let interrupt = w.here();
    w.put(&[0x1239, 0x00A1, 0x0003]); // move.b A10003,d1
    w.put(&[0xD641]); // add.w d1,d3
    w.put(&[0x1803]); // move.b d3,d4
    w.put(&[0x0204, 0x000F]); // andi.b #F,d4
    w.put(&[0x0004, 0x0080]); // ori.b #80,d4
    w.put(&[0x1144, 0x0011]); // move.b d4,11(a0): the first channel's pitch
    w.put(&[0x117C, 0x0090, 0x0011]); // move.b #90,11(a0): and its volume
    w.put(&[0x4E73]); // rte

    let first = w.here();
    w.put(&[0x13FC, 0x0040, 0x00A1, 0x0009]); // move.b #40,A10009
    w.put(&[0x13FC, 0x0040, 0x00A1, 0x0003]); // move.b #40,A10003
    w.long(0x41F9, 0xC0_0000); // lea C00000,a0
    // The VDP's mode, with the picture and its interrupt on, the backdrop's
    // colour and the address's step.
    for v in [0x8004, 0x8164, 0x8700, 0x8C81, 0x8F02] {
        w.put(&[0x317C, v, 0x0004]); // move.w #v,4(a0)
    }
    w.put(&[0x7200, 0x7600]); // moveq #0,d1; moveq #0,d3
    w.put(&[0x46FC, 0x2300]); // move #2300,sr
    w.put(&[0x217C, 0xC000, 0x0000, 0x0004]); // move.l #C0000000,4(a0)
    w.put(&[0x5243, 0x3083]); // addq.w #1,d3; move.w d3,(a0)
    w.put(&[0x60F2]); // bra.s, to the move.l

    w.patch(0, STACK);
    w.patch(4, first);
    for vector in 2..64 {
        w.patch(vector * 4, interrupt);
    }
    image(&w.rom, b"COLOURS")
}

/// Random steps that wait for an interrupt with `STOP`, for either of the
/// VDP's or only the frame's, which keep changing when they come. In user mode
/// the instruction fails instead. The handlers note where the picture is, so
/// that it shows if one came at another time.
pub fn interrupts() -> Vec<u8> {
    const STEPS: u32 = 500;
    let mut w = Writer {
        rom: vec![0; START as usize / 2],
        random: Random(0x0BAD_CAFE),
    };
    // add.w C00008,d6; rol.w #1,d6
    let place = [0xDC79, 0x00C0, 0x0008, 0xE35E];
    let line = w.here();
    w.put(&[0x5280]); // addq.l #1,d0
    w.put(&place);
    w.put(&[0x4E73]); // rte
    let frame = w.here();
    w.put(&[0x5281]); // addq.l #1,d1
    w.put(&place);
    w.put(&[0x4E73]); // rte
    let failed = w.here();
    w.put(&[0x5282]); // addq.l #1,d2
    w.put(&place);
    w.put(&[0x58AF, 0x0002, 0x4E73]); // addq.l #4,2(sp), past it; rte
    let supervisor = w.here();
    w.put(&[0x0057, 0x2000, 0x4E73]); // ori.w #2000,(sp); rte

    let first = w.here();
    let vdp = |w: &mut Writer, v: u16| w.put(&[0x33FC, v, 0x00C0, 0x0004]);
    vdp(&mut w, 0x8014); // its lines' interrupt
    vdp(&mut w, 0x8164); // the picture, and the frame's
    let again = w.here();
    for _ in 0..STEPS {
        // Level 4 is the line's, and 6 the frame's.
        let mask = w.random.pick(&[0, 1, 2, 3, 3, 3, 3, 3, 3, 4, 5]) << 8;
        match w.random.next() % 16 {
            0 => {
                let v = w.random.pick(&[0x8004, 0x8014, 0x8014, 0x8014, 0x8014]);
                vdp(&mut w, v);
            }
            1 | 2 => {
                let lines = w.random.next() as u16 % 20;
                vdp(&mut w, 0x8A00 | lines);
            }
            // move #mask,sr
            3 | 4 => w.put(&[0x46FC, 0x2000 | mask]),
            5 => w.put(&[0x46FC, 0x2700]),
            // stop #mask, with any flags
            6..9 => {
                let flags = w.random.next() as u16 & 0x1F;
                w.put(&[0x4E72, 0x2000 | mask | flags]);
            }
            // Into user mode, by it or before it: move #mask,sr; addq.w #1,d3;
            // stop; and back: trap #0.
            9 => w.put(&[0x4E72, mask, 0x4E40]),
            10 => w.put(&[0x46FC, mask, 0x5243, 0x4E72, 0x2000 | mask, 0x4E40]),
            11 => w.put(&place),
            // move.w #n,d7; dbra d7,*
            12 | 13 => {
                let n = w.random.next() as u16 % 100;
                w.put(&[0x3E3C, n, 0x51CF, 0xFFFE]);
            }
            _ => w.put(&[0x5244, 0xD744]), // addq.w #1,d4; addx.w d4,d3
        }
    }
    w.long(0x4EF9, again); // jmp

    w.patch(0, STACK);
    w.patch(4, first);
    for vector in 2..64 {
        let by = match vector {
            28 => line,
            30 => frame,
            32 => supervisor,
            _ => failed,
        };
        w.patch(vector * 4, by);
    }
    image(&w.rom, b"INTERRUPTS")
}

/// Code past 4 MiB that puts another bank where it is itself, so that what
/// comes next is that one's: two banks, each going on in the other. Then code
/// in the 512 KiB that battery RAM is switched over the start of, and off. And
/// an instruction across two banks, the second of them switched.
pub fn banks() -> Vec<u8> {
    const BANK: usize = 0x8_0000;
    const REGISTER: u32 = 0xA1_30F3; // of the second 512 KiB
    const RAM: u32 = 0x20_0000;
    const BESIDE_RAM: u32 = RAM + 0x4000;
    const ACROSS: u32 = 6 * BANK as u32 - 4;
    let mut w = Writer {
        rom: vec![0; START as usize / 2],
        random: Random(0),
    };
    let set = |w: &mut Writer, bank: u16| {
        // move.b #bank,REGISTER
        w.put(&[0x13FC, bank, (REGISTER >> 16) as u16, REGISTER as u16]);
    };
    let first = w.here();
    for bank in [8, 9] {
        set(&mut w, bank);
        w.long(0x4EB9, BANK as u32); // jsr
    }
    for on in [1, 0] {
        w.put(&[0x13FC, on, 0x00A1, 0x30F1]); // move.b #on,A130F1
        w.long(0x4EB9, BESIDE_RAM); // jsr
    }
    // Not the bank that comes next in the ROM first.
    for bank in [7, 6] {
        // move.b #bank,A130FD: of the seventh 512 KiB
        w.put(&[0x13FC, bank, 0x00A1, 0x30FD]);
        w.long(0x4EB9, ACROSS); // jsr
    }
    w.long(0x4EF9, first); // jmp
    w.patch(0, STACK);
    for vector in 1..64 {
        w.patch(vector * 4, first);
    }
    let start = std::mem::take(&mut w.rom);
    w.rom = vec![0; 10 * BANK / 2];
    w.rom[..start.len()].copy_from_slice(&start);
    for (bank, other, count) in [(8, 9, 0x5240), (9, 8, 0x5641)] {
        let mut code = Writer {
            rom: Vec::new(),
            random: Random(0),
        };
        set(&mut code, other);
        code.put(&[count, 0x4E75]); // addq.w #1,d0, or #3,d1; rts
        let at = bank * BANK / 2;
        w.rom[at..at + code.rom.len()].copy_from_slice(&code.rom);
    }
    // move.w #999,d2
    // loop: move.b d2,RAM+1; add.b RAM+1,d3; dbra d2,loop; rts
    let beside = [
        0x343C, 999, 0x13C2, 0x0020, 1, 0xD639, 0x0020, 1, 0x51CA, 0xFFF2, 0x4E75,
    ];
    let at = BESIDE_RAM as usize / 2;
    w.rom[at..at + beside.len()].copy_from_slice(&beside);
    let at = ACROSS as usize / 2;
    w.rom[at..at + 2].copy_from_slice(&[0xD8BC, 1]); // add.l #$1xxxx,d4
    for (bank, low) in [(6, 0x1234), (7, 0x5678)] {
        let at = bank * BANK / 2;
        w.rom[at..at + 2].copy_from_slice(&[low, 0x4E75]); // rts
    }
    let mut rom = image(&w.rom, b"BANKS");
    // 8 KiB with a battery, on the odd addresses.
    rom[0x1B0..0x1BC].copy_from_slice(b"RA\xF8\x20\0\x20\0\x01\0\x20\x3F\xFF");
    rom
}

/// Reads both ports all the time, in the ways of each device, and keeps what it
/// read. It waits before each, as long as a six-button pad needs to start over.
pub fn controllers() -> Vec<u8> {
    // The ports' registers, from A10000.
    const DATA: [u8; 2] = [3, 5];
    const CONTROL: [u8; 2] = [9, 0xB];
    let mut ways = Vec::new();
    for port in [0, 1] {
        let change = |from: u8, count| {
            let to = move |n| if n % 2 == 0 { from } else { 0 };
            (0..count).map(move |n| (DATA[port], to(n)))
        };
        // Pads, with six buttons or three.
        let pads = [(CONTROL[port], 0x40)].into_iter();
        ways.push(pads.chain(change(0x40, 18)).collect::<Vec<_>>());
        // The Team Player, past its end.
        let start = [(DATA[port], 0x60), (CONTROL[port], 0x60)].into_iter();
        let end = [(DATA[port], 0x40), (DATA[port], 0x60)];
        ways.push(start.chain(change(0x20, 24)).chain(end).collect());
    }
    // The 4-Way Play: what it is, then each pad.
    let mut four = vec![(CONTROL[0], 0x40), (CONTROL[1], 0x7F), (DATA[1], 0x7C)];
    for n in 0..9 {
        four.push((DATA[0], if n % 2 == 0 { 0x40 } else { 0 }));
        four.extend((0..4).map(|pad| (DATA[1], pad << 4 | 0xC)));
    }
    ways.push(four);

    let mut w = Writer {
        rom: vec![0; START as usize / 2],
        random: Random(0),
    };
    let mut tables = Vec::new();
    for way in &ways {
        tables.push((w.here(), way.len() as u16));
        for &(at, v) in way {
            w.put(&[u16::from_be_bytes([at, v])]);
        }
    }
    let go = w.here();
    w.put(&[0x3E3C, 2000, 0x51CF, 0xFFFE]); // move.w #2000,d7; dbra d7,*
    let write = w.here();
    w.put(&[0x121A, 0x141A]); // move.b (a2)+,d1; move.b (a2)+,d2
    w.put(&[0x1982, 0x1000, 0x4E71]); // move.b d2,(a4,d1.w); nop
    w.put(&[0x162C, 0x0003, 0x16C3]); // move.b 3(a4),d3; move.b d3,(a3)+
    w.put(&[0xDA43, 0xE35D]); // add.w d3,d5; rol.w #1,d5
    w.put(&[0x182C, 0x0005, 0x16C4]); // move.b 5(a4),d4; move.b d4,(a3)+
    w.put(&[0xDA44, 0xE35D]); // add.w d4,d5; rol.w #1,d5
    let back = write.wrapping_sub(w.here() + 2);
    w.put(&[0x51C8, back as u16, 0x4E75]); // dbra d0; rts
    let first = w.here();
    w.long(0x4FF9, STACK); // lea STACK,sp
    w.long(0x49F9, 0xA1_0000); // lea A10000,a4
    w.put(&[0x7200, 0x7600, 0x7800, 0x7A00]); // moveq #0,d1; d3; d4; d5
    let again = w.here();
    w.long(0x47F9, 0xFF_1000); // lea FF1000,a3
    for (table, count) in tables {
        w.long(0x45F9, table); // lea table,a2
        w.put(&[0x303C, count - 1]); // move.w #count-1,d0
        w.long(0x4EB9, go); // jsr
    }
    w.long(0x4EF9, again); // jmp

    w.patch(0, STACK);
    for vector in 1..64 {
        w.patch(vector * 4, first);
    }
    image(&w.rom, b"CONTROLLERS")
}

/// Loops in RAM that read a register of the hardware, which catches the Z80 up,
/// and count: a loop each for reads of a byte, a word and a long. The Z80 makes
/// them count up and down in turn, and writes the VDP's control port.
pub fn z80() -> Vec<u8> {
    const LOOPS: u32 = 0xFF_1000;
    // Its RAM, whose window here is from 8000.
    let mut z80 = vec![0x21, 0x00, 0x60]; // ld hl,6000
    let bank = LOOPS >> 15;
    for bit in 0..9 {
        z80.extend([0x36, (bank >> bit) as u8 & 1]); // ld (hl),bit
    }
    let again = z80.len();
    for (count, wait) in [(0x53, 7), (0x52, 9)] {
        z80.extend([0x3E, count]); // ld a,count
        for n in 0..3 {
            z80.extend([0x32, 0x06, 0x90 + n]); // ld (9006 + n * 100),a
        }
        z80.extend([0x3E, 0x8F, 0x32, 0x04, 0x7F]); // ld a,8F; ld (7F04),a
        z80.extend([0x06, wait, 0x10, 0xFE]); // ld b,wait; djnz *
    }
    z80.extend([0x18, (again as u8).wrapping_sub(z80.len() as u8 + 2)]); // jr again
    z80.resize(z80.len().next_multiple_of(2), 0);

    let mut w = Writer {
        rom: vec![0; START as usize / 2],
        random: Random(0),
    };
    let interrupt = w.here();
    w.put(&[0x4E73]); // rte
    let z80_at = w.here();
    let words: Vec<u16> = z80
        .chunks(2)
        .map(|b| u16::from_be_bytes([b[0], b[1]]))
        .collect();
    w.put(&words);
    let mut loops = Vec::new();
    // move.b (a2),d0; move.w (a2),d0; move.l (a2),d0
    for read in [0x1012, 0x3012, 0x2012] {
        loops.push(w.here());
        // move.w #999,d1; read; addq.w #1,d2; dbra d1,read; rts
        w.put(&[0x323C, 999, read, 0x5242, 0x51C9, 0xFFFA, 0x4E75]);
    }

    let first = w.here();
    let set = |w: &mut Writer, v: u16, at: u32| {
        w.put(&[0x33FC, v, (at >> 16) as u16, at as u16]); // move.w #v,at
    };
    set(&mut w, 0x100, 0xA1_1200); // the Z80's reset, and its bus
    set(&mut w, 0x100, 0xA1_1100);
    let copy = |w: &mut Writer, from: u32, to: u32, len: usize| {
        w.long(0x41F9, from); // lea from,a0
        w.long(0x43F9, to); // lea to,a1
        // move.w #len-1,d0; move.b (a0)+,(a1)+; dbra d0,*-2
        w.put(&[0x303C, len as u16 - 1, 0x12D8, 0x51C8, 0xFFFC]);
    };
    copy(&mut w, z80_at, 0xA0_0000, z80.len());
    for (n, &at) in loops.iter().enumerate() {
        copy(&mut w, at, LOOPS + n as u32 * 0x100, 14);
    }
    set(&mut w, 0, 0xA1_1200);
    set(&mut w, 0, 0xA1_1100);
    w.long(0x45F9, 0xA1_1100); // lea A11100,a2
    set(&mut w, 0x100, 0xA1_1200);
    let again = w.here();
    for n in 0..loops.len() as u32 {
        w.long(0x4EB9, LOOPS + n * 0x100); // jsr
    }
    w.long(0x4EF9, again); // jmp

    w.patch(0, STACK);
    w.patch(4, first);
    for vector in 2..64 {
        w.patch(vector * 4, interrupt);
    }
    image(&w.rom, b"Z80")
}
