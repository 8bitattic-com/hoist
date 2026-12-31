//! The Super NES around the CPU: the memory map, the CPU's own registers
//! (interrupt timers, multiplier and divider, controllers), DMA and HDMA,
//! and the run loop that drives the 65816 through the IR interpreter.
//!
//! Time is counted in master clocks. A CPU cycle takes 6, 8 or 12 of them,
//! depending on the address it accesses: the bus charges each read and
//! write, and an instruction's fetches and internal cycles are charged
//! before its accesses run. Compiled code counts the same way, so the two
//! agree clock for clock.
//!
//! The rest of the hardware is caught up lazily ([`Machine::sync`]): when
//! code touches a register, and at each instruction boundary where an
//! interrupt, an HDMA transfer or the end of the frame may be due. The
//! picture is drawn a line at a time, at the start of each line's
//! horizontal blank.

use crate::apu::Apu;
use crate::cart::{CartError, Cartridge, Region};
use crate::cpu;
use crate::ppu::{self, Ppu};
use hoist_core::loc::LocHash;
use hoist_core::pages::PageLog;
use hoist_core::routine::Routine;
use hoist_core::{Loc, Misses, Plugs, RAM_SPACE};
use hoist_interp::{Bus, Decoded, Event, RegFile, Registers, Scratch, execute};
use hoist_ir::{Exit, Inst};
use hoist_isa_65816::{self as isa, Mode};
use std::collections::HashMap;

/// Controllers there can be: one in each port, or in the second a Super
/// Multitap's four, from 1.
pub const PADS: usize = 5;
/// What goes into a port, by its number for the host. Only the second takes
/// the Super Multitap.
const PAD: u32 = 0;
const MULTITAP: u32 = 1;

/// The controller's buttons in the bit order of [`Machine::set_buttons`]
/// masks, which is the order the pad shifts them out.
pub const BUTTONS: [&str; 12] = [
    "b", "y", "select", "start", "up", "down", "left", "right", "a", "x", "l", "r",
];

/// Master clocks per scanline.
const LINE: u64 = 1364;
/// Where in a line the horizontal blank starts (dot 274): the line is drawn
/// and HDMA runs.
const HBLANK: u64 = 1096;
/// How far into its line the timer raises an interrupt for a line alone.
const LINE_IRQ: u64 = 10;
/// How far into the vertical blank's first line the automatic controller read
/// starts. It varies on hardware, from here to clock 382.
const JOYPAD_START: u64 = 130;
/// Master clocks the read takes.
const JOYPAD_READ: u64 = 4224;
/// The sound unit's clock: 24.576 MHz / 24.
const APU_HZ: u64 = 1_024_000;

/// What one 4 KiB page of the bus reaches.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Nothing: reads give [`Machine::mdr`].
    Open,
    Wram,
    Rom,
    Sram,
    /// The registers at `$2000-$5FFF` of the system banks.
    Io,
}

/// Page speeds that are not a plain clock count.
const SPEED_ROM: u8 = 0;
const SPEED_JOYPAD: u8 = 1;

#[derive(Clone, Copy)]
struct Page {
    kind: Kind,
    /// Master clocks per access; [`SPEED_ROM`] for ROM the game can switch
    /// to fast access, [`SPEED_JOYPAD`] for the page whose first 512 bytes
    /// are slow.
    speed: u8,
    /// Where the page starts in its memory.
    base: u32,
}

/// One of the eight DMA channels (`$43x0-$43xA`).
#[derive(Clone, Copy, Default)]
struct Channel {
    control: u8,
    /// The register on the B bus (`$21xx`).
    dest: u8,
    a_addr: u16,
    a_bank: u8,
    /// DMA's byte count; HDMA's indirect address.
    count: u16,
    indirect_bank: u8,
    /// HDMA: where in its table the channel is.
    table: u16,
    /// HDMA: lines left for this entry, and its repeat flag.
    line: u8,
    unused: u8,
    /// HDMA: transfer on the next line.
    transfer: bool,
    /// HDMA: the table has ended for this frame.
    done: bool,
}

/// The B-bus register offsets a channel's transfer mode cycles through.
const PATTERNS: [&[u8]; 8] = [
    &[0],
    &[0, 1],
    &[0, 0],
    &[0, 0, 1, 1],
    &[0, 1, 2, 3],
    &[0, 1, 0, 1],
    &[0, 0],
    &[0, 0, 1, 1],
];

/// An interrupt the CPU is about to take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Interrupt {
    Nmi,
    Irq,
}

pub struct Machine {
    pub cart: Cartridge,
    pub ppu: Ppu,
    pub apu: Apu,
    wram: Box<[u8]>,
    pages: Box<[Page]>,
    /// Master clocks since power-on, including the instruction being run.
    pub clock: u64,
    /// Master clocks a ROM access in banks `$80-$FF` takes (`MEMSEL`).
    pub rom_speed: u64,
    /// The last value a register access left on the data bus, which unmapped
    /// reads return.
    mdr: u8,
    /// The frame's vertical blank has started. [`Snes::run_frame`] clears it.
    pub frame_done: bool,
    /// A register write may have changed when [`Machine::due`] is: compiled
    /// code takes the flag and asks again.
    pub replan: bool,

    // Where the line sequencer is: the line being drawn, when it and its
    // frame started, and the next of its two events per line.
    lines: u16,
    master_hz: u64,
    v: u16,
    line_time: u64,
    frame_time: u64,
    seq_time: u64,
    seq_hblank: bool,
    in_sync: bool,

    // Interrupts.
    nmitimen: u8,
    nmi_flag: bool,
    /// Whether the beam is at or past the line vertical blank starts on.
    in_vblank: bool,
    nmi_pending: bool,
    irq_flag: bool,
    irq_time: Option<u64>,
    htime: u16,
    vtime: u16,

    // Multiplier, divider and I/O port.
    wrio: u8,
    wrmpya: u8,
    wrdiv: u16,
    rddiv: u16,
    rdmpy: u16,

    // Controllers.
    pads: [u16; PADS],
    /// What is plugged in: an empty port reads 0s, so not even the standard
    /// pad's signature.
    plugs: Plugs<2, PADS>,
    /// What each controller has left to send, the lowest bit first.
    shift: [u32; PADS],
    strobe: bool,
    joy: [u16; 4],
    /// When the automatic read that hasn't happened yet is due.
    joy_due: Option<u64>,
    joy_busy_until: u64,

    channels: [Channel; 8],
    hdmaen: u8,
    /// `$2181-$2183`: where `$2180` reads and writes RAM.
    wmadd: u32,

    apu_synced: u64,
    apu_fraction: u64,
    apu_cycles: u64,
}

impl Machine {
    pub fn wram(&self) -> &[u8] {
        &self.wram
    }

    pub fn new(cart: Cartridge) -> Self {
        let pal = cart.header.region == Region::Pal;
        let mut ppu = Ppu::new();
        ppu.pal = pal;
        let pages = (0..0x1000u32).map(|p| page(&cart, p << 12)).collect();
        Machine {
            cart,
            ppu,
            apu: Apu::new(),
            wram: vec![0x55; 0x2_0000].into(),
            pages,
            clock: 0,
            rom_speed: 8,
            mdr: 0,
            frame_done: false,
            replan: false,
            lines: if pal { 312 } else { 262 },
            master_hz: if pal { 21_281_370 } else { 21_477_272 },
            v: 0,
            line_time: 0,
            frame_time: 0,
            seq_time: HBLANK,
            seq_hblank: true,
            in_sync: false,
            nmitimen: 0,
            nmi_flag: false,
            in_vblank: false,
            nmi_pending: false,
            irq_flag: false,
            irq_time: None,
            htime: 0x1FF,
            vtime: 0x1FF,
            wrio: 0xFF,
            wrmpya: 0xFF,
            wrdiv: 0xFFFF,
            rddiv: 0,
            rdmpy: 0,
            pads: [0; PADS],
            plugs: Plugs::default(),
            shift: [!0; PADS],
            strobe: false,
            joy: [0; 4],
            joy_due: None,
            joy_busy_until: 0,
            channels: [Channel {
                control: 0xFF,
                dest: 0xFF,
                a_addr: 0xFFFF,
                a_bank: 0xFF,
                count: 0xFFFF,
                indirect_bank: 0xFF,
                table: 0xFFFF,
                line: 0xFF,
                unused: 0xFF,
                transfer: false,
                done: false,
            }; 8],
            hdmaen: 0,
            wmadd: 0,
            apu_synced: 0,
            apu_fraction: 0,
            apu_cycles: 0,
        }
    }

    /// Frames per second: the master clock over a frame's clocks.
    /// The picture's dots a second.
    pub fn dot_hz(&self) -> f64 {
        self.master_hz as f64 / 4.0
    }

    pub fn fps(&self) -> f64 {
        self.master_hz as f64 / (LINE * self.lines as u64) as f64
    }

    /// The buttons held on each controller, and what is plugged in:
    /// what outlives the console being switched off.
    pub fn controllers(&self) -> ([u16; PADS], Plugs<2, PADS>) {
        (self.pads, self.plugs)
    }

    pub fn set_controllers(&mut self, (pads, plugs): ([u16; PADS], Plugs<2, PADS>)) {
        self.pads = pads;
        self.plugs = plugs;
    }

    pub fn set_buttons(&mut self, controller: usize, mask: u16) {
        if let Some(pad) = self.pads.get_mut(controller) {
            *pad = mask & 0xFFF;
        }
    }

    /// Put `device` into `port`, or leave it empty. Its controllers send
    /// nothing until the game's next strobe.
    pub fn plug(&mut self, port: usize, device: Option<u32>) {
        if port < 2 && self.plugs.device(port) != device {
            self.plugs.plug(port as u32, device);
            let pads = if port == 0 { 0..1 } else { 1..PADS };
            self.shift[pads].fill(0);
        }
    }

    pub fn connect(&mut self, controller: u32, connected: bool) {
        self.plugs.connect(controller, connected);
    }

    /// Whether `addr` is in the cartridge's ROM.
    pub fn is_rom(&self, addr: u32) -> bool {
        self.pages[(addr >> 12) as usize & 0xFFF].kind == Kind::Rom
    }

    /// Master clocks an access to `addr` takes: also an instruction fetch's.
    #[inline]
    pub fn speed(&self, addr: u32) -> u64 {
        self.cost(self.pages[(addr >> 12) as usize & 0xFFF], addr)
    }

    #[inline]
    fn cost(&self, page: Page, addr: u32) -> u64 {
        match page.speed {
            SPEED_ROM => self.rom_speed,
            SPEED_JOYPAD => {
                if addr & 0xFFF < 0x200 {
                    12
                } else {
                    6
                }
            }
            s => s as u64,
        }
    }

    /// Read memory without side effects (instruction fetch, tools).
    /// Registers read as zero.
    pub fn peek(&self, addr: u32) -> u8 {
        let page = self.pages[(addr >> 12) as usize & 0xFFF];
        let at = (page.base + (addr & 0xFFF)) as usize;
        match page.kind {
            Kind::Wram => self.wram[at],
            Kind::Rom => self.cart.rom().get(at).copied().unwrap_or(0),
            Kind::Sram => self.cart.sram[at & (self.cart.sram.len() - 1)],
            Kind::Io | Kind::Open => 0,
        }
    }

    /// Whether a store to `addr` may change the RAM routine `code`: work RAM
    /// is at several addresses, save RAM can repeat, and a register can start
    /// a DMA to either.
    #[inline]
    pub(crate) fn may_change(&self, code: &Routine, addr: u32) -> bool {
        let at = |a: u32| {
            let page = self.pages[(a >> 12) as usize & 0xFFF];
            (page.kind, page.base + (a & 0xFFF))
        };
        let (stored, start) = (at(addr), at(code.addr));
        match stored.0 {
            Kind::Io => true,
            Kind::Wram | Kind::Sram if stored.0 != start.0 => false,
            Kind::Wram => code.has(stored.1.wrapping_sub(start.1)),
            Kind::Sram => true,
            Kind::Rom | Kind::Open => false,
        }
    }

    /// The `len` bytes of work RAM from `addr`, if they are in one piece.
    pub(crate) fn ram_at(&self, addr: u32, len: usize) -> Option<&[u8]> {
        let page = self.pages[(addr >> 12) as usize & 0xFFF];
        let start = (page.base + (addr & 0xFFF)) as usize;
        // The system banks have only the first 8 KiB.
        let end = if addr >> 16 & 0x7E == 0x7E {
            0x2_0000
        } else {
            0x2000
        };
        (page.kind == Kind::Wram && start + len <= end).then(|| &self.wram[start..start + len])
    }

    /// A bus read, without its time.
    #[inline]
    fn read_raw(&mut self, page: Page, addr: u32) -> u8 {
        let at = (page.base + (addr & 0xFFF)) as usize;
        match page.kind {
            Kind::Wram => self.wram[at],
            Kind::Rom => self.cart.rom().get(at).copied().unwrap_or(0),
            Kind::Sram => self.cart.sram[at & (self.cart.sram.len() - 1)],
            Kind::Io => self.read_io(addr as u16),
            Kind::Open => self.mdr,
        }
    }

    /// A bus write, without its time.
    #[inline]
    fn write_raw(&mut self, page: Page, addr: u32, v: u8) {
        let at = (page.base + (addr & 0xFFF)) as usize;
        match page.kind {
            Kind::Wram => self.wram[at] = v,
            Kind::Sram => {
                let mask = self.cart.sram.len() - 1;
                self.cart.sram[at & mask] = v;
                self.cart.sram_dirty = true;
            }
            Kind::Io => self.write_io(addr as u16, v),
            Kind::Rom | Kind::Open => {}
        }
    }

    /// A DMA or HDMA read from the A bus.
    fn read_a(&mut self, bank: u8, addr: u16) -> u8 {
        let addr = (bank as u32) << 16 | addr as u32;
        self.read_raw(self.pages[(addr >> 12) as usize], addr)
    }

    // ---- registers ----

    fn read_io(&mut self, a: u16) -> u8 {
        let v = match a {
            0x2100..=0x21FF => {
                self.sync();
                self.read_b(a as u8)
            }
            0x4016 => self.read_pad(0) | (self.mdr & 0xFC),
            0x4017 => self.read_port_2() | 0x1C | (self.mdr & 0xE0),
            0x4200..=0x421F => {
                self.sync();
                self.read_cpu(a)
            }
            0x4300..=0x437F => self.read_channel(a),
            _ => self.mdr,
        };
        self.mdr = v;
        v
    }

    fn write_io(&mut self, a: u16, v: u8) {
        self.mdr = v;
        match a {
            0x2100..=0x21FF => {
                self.sync();
                self.write_b(a as u8, v);
            }
            0x4016 => {
                if self.has_multitap() {
                    self.sync_joypads();
                }
                if self.strobe && v & 1 == 0 {
                    // Twelve buttons, four zeros (a standard pad's
                    // signature), then ones.
                    self.shift = self.pads.map(|p| p as u32 | 0xFFFF_0000);
                }
                self.strobe = v & 1 != 0;
            }
            0x4200..=0x420D => {
                self.sync();
                self.write_cpu(a, v);
                self.replan = true;
            }
            0x4300..=0x437F => self.write_channel(a, v),
            _ => {}
        }
    }

    /// The buttons held on `pad`, none when it isn't in `device`, or that not
    /// in `port`.
    fn held(&self, port: usize, device: u32, pad: usize) -> u16 {
        if self.plugs.has(port, device, pad) {
            self.pads[pad]
        } else {
            0
        }
    }

    /// The next bit of `port`'s own pad.
    fn read_pad(&mut self, port: usize) -> u8 {
        if !self.plugs.has(port, PAD, port) {
            return 0;
        }
        if self.strobe {
            return self.pads[port] as u8 & 1;
        }
        self.next_bit(port)
    }

    fn next_bit(&mut self, pad: usize) -> u8 {
        let bit = self.shift[pad] & 1;
        self.shift[pad] = self.shift[pad] >> 1 | 0x8000_0000;
        bit as u8
    }

    /// The second port's two data lines.
    fn read_port_2(&mut self) -> u8 {
        if !self.has_multitap() {
            return self.read_pad(1);
        }
        self.sync_joypads();
        if self.strobe {
            // It says what it is.
            return 2;
        }
        let bits = self.multitap_pair().map(|pad| {
            let there = self.plugs.has(1, MULTITAP, pad);
            if there { self.next_bit(pad) } else { 0 }
        });
        bits[0] | bits[1] << 1
    }

    fn has_multitap(&self) -> bool {
        self.plugs.device(1) == Some(MULTITAP)
    }

    /// The two of a Super Multitap's controllers that the I/O port's top bit
    /// picks: only they are read, on a data line each, and move on.
    fn multitap_pair(&self) -> [usize; 2] {
        if self.wrio & 0x80 != 0 {
            [1, 2]
        } else {
            [3, 4]
        }
    }

    /// Do the automatic read that is due, before the game does something with
    /// the controllers itself.
    fn sync_joypads(&mut self) {
        self.sync();
        self.read_joypads();
    }

    /// Where the beam is: master clocks into the current line.
    fn h(&self) -> u64 {
        self.clock.saturating_sub(self.line_time)
    }

    fn vblank_line(&self) -> u16 {
        if self.ppu.overscan() { 240 } else { 225 }
    }

    fn latch_counters(&mut self) {
        let dot = (self.h() / 4).min(339) as u16;
        self.ppu.latch(dot, self.v);
    }

    /// Read a B-bus register (`$21xx`).
    fn read_b(&mut self, reg: u8) -> u8 {
        match reg {
            0x37 => {
                self.latch_counters();
                self.mdr
            }
            0x34..=0x3F => self.ppu.read(reg).unwrap_or(self.mdr),
            0x40..=0x7F => {
                self.sync_apu();
                self.apu.read_port(reg as usize & 3)
            }
            0x80 => {
                let v = self.wram[self.wmadd as usize];
                self.wmadd = (self.wmadd + 1) & 0x1_FFFF;
                v
            }
            _ => self.mdr,
        }
    }

    /// Write a B-bus register (`$21xx`).
    fn write_b(&mut self, reg: u8, v: u8) {
        match reg {
            0x00..=0x33 => {
                // SETINI can move the start of vertical blank.
                self.ppu.write(reg, v);
                if reg == 0x33 {
                    self.replan = true;
                    self.check_vblank();
                }
            }
            0x40..=0x7F => {
                self.sync_apu();
                self.apu.write_port(reg as usize & 3, v);
            }
            0x80 => {
                self.wram[self.wmadd as usize] = v;
                self.wmadd = (self.wmadd + 1) & 0x1_FFFF;
            }
            0x81 => self.wmadd = (self.wmadd & 0x1_FF00) | v as u32,
            0x82 => self.wmadd = (self.wmadd & 0x1_00FF) | (v as u32) << 8,
            0x83 => self.wmadd = (self.wmadd & 0x0_FFFF) | (v as u32 & 1) << 16,
            _ => {}
        }
    }

    /// Read one of the CPU's registers (`$4210-$421F`).
    fn read_cpu(&mut self, a: u16) -> u8 {
        match a {
            0x4210 => {
                let v = (self.nmi_flag as u8) << 7 | 0x02 | (self.mdr & 0x70);
                self.nmi_flag = false;
                v
            }
            0x4211 => {
                let v = (self.irq_flag as u8) << 7 | (self.mdr & 0x7F);
                self.irq_flag = false;
                v
            }
            0x4212 => {
                self.read_joypads();
                let h = self.h();
                let vblank = self.v >= self.vblank_line();
                let hblank = !(4..HBLANK).contains(&h);
                let busy = self.clock < self.joy_busy_until;
                (vblank as u8) << 7 | (hblank as u8) << 6 | busy as u8 | (self.mdr & 0x3E)
            }
            0x4213 => self.wrio,
            0x4214 => self.rddiv as u8,
            0x4215 => (self.rddiv >> 8) as u8,
            0x4216 => self.rdmpy as u8,
            0x4217 => (self.rdmpy >> 8) as u8,
            0x4218..=0x421F => {
                self.read_joypads();
                let word = self.joy[(a as usize - 0x4218) / 2];
                if a & 1 == 0 {
                    word as u8
                } else {
                    (word >> 8) as u8
                }
            }
            _ => self.mdr,
        }
    }

    /// Write one of the CPU's registers (`$4200-$420D`).
    fn write_cpu(&mut self, a: u16, v: u8) {
        let on_line = self.on_irq_line();
        match a {
            0x4200 => {
                self.read_joypads();
                // Turning NMIs on while the vertical blank flag is still
                // set raises one at once.
                if v & 0x80 != 0 && self.nmitimen & 0x80 == 0 && self.nmi_flag {
                    self.nmi_pending = true;
                }
                self.nmitimen = v;
                if v & 0x30 == 0 {
                    self.irq_flag = false;
                }
            }
            0x4201 => {
                self.read_joypads();
                if self.wrio & 0x80 != 0 && v & 0x80 == 0 {
                    self.latch_counters();
                }
                self.wrio = v;
            }
            0x4202 => self.wrmpya = v,
            0x4203 => {
                self.rdmpy = self.wrmpya as u16 * v as u16;
                // Multiplying shifts the multiplier through it.
                self.rddiv = v as u16;
            }
            0x4204 => self.wrdiv = (self.wrdiv & 0xFF00) | v as u16,
            0x4205 => self.wrdiv = (self.wrdiv & 0x00FF) | (v as u16) << 8,
            0x4206 => {
                (self.rddiv, self.rdmpy) = match v as u16 {
                    0 => (0xFFFF, self.wrdiv),
                    d => (self.wrdiv / d, self.wrdiv % d),
                };
            }
            0x4207 => self.htime = (self.htime & 0x100) | v as u16,
            0x4208 => self.htime = (self.htime & 0x0FF) | (v as u16 & 1) << 8,
            0x4209 => self.vtime = (self.vtime & 0x100) | v as u16,
            0x420A => self.vtime = (self.vtime & 0x0FF) | (v as u16 & 1) << 8,
            0x420B => self.dma(v),
            0x420C => self.hdmaen = v,
            0x420D => self.rom_speed = if v & 1 != 0 { 6 } else { 8 },
            _ => {}
        }
        if matches!(a, 0x4200 | 0x4207..=0x420A) {
            self.irq_time = self.next_irq(self.clock);
            if !on_line && self.on_irq_line() {
                self.irq_flag = true;
            }
        }
    }

    fn read_channel(&mut self, a: u16) -> u8 {
        let c = &self.channels[(a as usize >> 4) & 7];
        match a & 0xF {
            0x0 => c.control,
            0x1 => c.dest,
            0x2 => c.a_addr as u8,
            0x3 => (c.a_addr >> 8) as u8,
            0x4 => c.a_bank,
            0x5 => c.count as u8,
            0x6 => (c.count >> 8) as u8,
            0x7 => c.indirect_bank,
            0x8 => c.table as u8,
            0x9 => (c.table >> 8) as u8,
            0xA => c.line,
            0xB | 0xF => c.unused,
            _ => self.mdr,
        }
    }

    fn write_channel(&mut self, a: u16, v: u8) {
        let c = &mut self.channels[(a as usize >> 4) & 7];
        let (lo, hi) = (v as u16, (v as u16) << 8);
        match a & 0xF {
            0x0 => c.control = v,
            0x1 => c.dest = v,
            0x2 => c.a_addr = (c.a_addr & 0xFF00) | lo,
            0x3 => c.a_addr = (c.a_addr & 0x00FF) | hi,
            0x4 => c.a_bank = v,
            0x5 => c.count = (c.count & 0xFF00) | lo,
            0x6 => c.count = (c.count & 0x00FF) | hi,
            0x7 => c.indirect_bank = v,
            0x8 => c.table = (c.table & 0xFF00) | lo,
            0x9 => c.table = (c.table & 0x00FF) | hi,
            0xA => c.line = v,
            0xB | 0xF => c.unused = v,
            _ => {}
        }
    }

    // ---- DMA and HDMA ----

    /// Run the channels in `mask` to completion: the CPU stops meanwhile,
    /// for 8 clocks a byte.
    fn dma(&mut self, mask: u8) {
        if mask == 0 {
            return;
        }
        self.clock += 16;
        for ch in 0..8 {
            if mask & 1 << ch == 0 {
                continue;
            }
            self.clock += 8;
            let c = self.channels[ch];
            let pattern = PATTERNS[c.control as usize & 7];
            let step = match c.control >> 3 & 3 {
                0 => 1,
                2 => 0xFFFF,
                _ => 0,
            };
            let (mut addr, mut count, mut i) = (c.a_addr, c.count, 0);
            loop {
                self.clock += 8;
                self.sync();
                let reg = c.dest.wrapping_add(pattern[i % pattern.len()]);
                if c.control & 0x80 == 0 {
                    let v = self.read_a(c.a_bank, addr);
                    self.write_b(reg, v);
                } else {
                    let v = self.read_b(reg);
                    let a = (c.a_bank as u32) << 16 | addr as u32;
                    self.write_raw(self.pages[(a >> 12) as usize], a, v);
                }
                addr = addr.wrapping_add(step);
                count = count.wrapping_sub(1);
                i += 1;
                if count == 0 {
                    break;
                }
            }
            self.channels[ch].a_addr = addr;
            self.channels[ch].count = 0;
        }
    }

    /// Read a channel's next HDMA table entry: its line count, and for
    /// indirect channels the address of its data.
    fn hdma_load(&mut self, ch: usize) {
        let c = self.channels[ch];
        let line = self.read_a(c.a_bank, c.table);
        let mut table = c.table.wrapping_add(1);
        if c.control & 0x40 != 0 {
            let lo = self.read_a(c.a_bank, table);
            let hi = self.read_a(c.a_bank, table.wrapping_add(1));
            table = table.wrapping_add(2);
            self.channels[ch].count = u16::from_le_bytes([lo, hi]);
            self.clock += 16;
        }
        let c = &mut self.channels[ch];
        c.table = table;
        c.line = line;
        c.done = line == 0;
        c.transfer = true;
    }

    /// The start of a frame: every enabled channel goes back to the top of
    /// its table.
    fn hdma_init(&mut self) {
        for c in &mut self.channels {
            c.done = false;
            c.transfer = false;
        }
        if self.hdmaen == 0 {
            return;
        }
        self.clock += 18;
        for ch in 0..8 {
            if self.hdmaen & 1 << ch != 0 {
                self.channels[ch].table = self.channels[ch].a_addr;
                self.clock += 8;
                self.hdma_load(ch);
            }
        }
    }

    /// A visible line's horizontal blank: each live channel writes its
    /// registers and counts the line.
    fn hdma_run(&mut self) {
        if self.hdmaen == 0 {
            return;
        }
        self.clock += 18;
        for ch in 0..8 {
            let c = self.channels[ch];
            if self.hdmaen & 1 << ch == 0 || c.done {
                continue;
            }
            self.clock += 8;
            if c.transfer {
                let indirect = c.control & 0x40 != 0;
                let (mut table, mut data) = (c.table, c.count);
                for &offset in PATTERNS[c.control as usize & 7] {
                    let v = if indirect {
                        data = data.wrapping_add(1);
                        self.read_a(c.indirect_bank, data.wrapping_sub(1))
                    } else {
                        table = table.wrapping_add(1);
                        self.read_a(c.a_bank, table.wrapping_sub(1))
                    };
                    self.write_b(c.dest.wrapping_add(offset), v);
                    self.clock += 8;
                }
                self.channels[ch].table = table;
                self.channels[ch].count = data;
            }
            let line = c.line.wrapping_sub(1);
            self.channels[ch].line = line;
            self.channels[ch].transfer = line & 0x80 != 0;
            if line & 0x7F == 0 {
                self.hdma_load(ch);
            }
        }
    }

    // ---- time ----

    /// Bring the sound unit up to the current clock.
    pub fn sync_apu(&mut self) {
        let n = (self.clock - self.apu_synced) * APU_HZ + self.apu_fraction;
        self.apu_synced = self.clock;
        self.apu_cycles += n / self.master_hz;
        self.apu_fraction = n % self.master_hz;
        self.apu.run_to(self.apu_cycles);
    }

    /// Whether the timer is set to a line alone and the beam is on it. That
    /// matches for the whole line, so a write that makes it match raises the
    /// interrupt at once, wherever the beam is.
    fn on_irq_line(&self) -> bool {
        let line = if self.h() >= LINE_IRQ {
            self.v
        } else {
            self.v.checked_sub(1).unwrap_or(self.lines - 1)
        };
        self.nmitimen & 0x30 == 0x20 && self.vtime == line
    }

    /// When the H/V timer next matches after `after`, if it is on.
    fn next_irq(&self, after: u64) -> Option<u64> {
        let (use_h, use_v) = (self.nmitimen & 0x10 != 0, self.nmitimen & 0x20 != 0);
        if !use_h && !use_v {
            return None;
        }
        // The interrupt is raised a few dots after the position matches.
        let h = if use_h {
            self.htime as u64 * 4 + 14
        } else {
            LINE_IRQ
        };
        if h >= LINE {
            return None;
        }
        if use_v {
            if self.vtime >= self.lines {
                return None;
            }
            let t = self.frame_time + self.vtime as u64 * LINE + h;
            let frame = self.lines as u64 * LINE;
            Some(if t > after { t } else { t + frame })
        } else {
            let t = self.line_time + h;
            Some(if t > after { t } else { t + LINE })
        }
    }

    /// Start or end vertical blank if the beam is on the other side of its
    /// first line than it was: it moved, or SETINI moved the line.
    fn check_vblank(&mut self) {
        let vblank = self.v >= self.vblank_line();
        if vblank == std::mem::replace(&mut self.in_vblank, vblank) {
            return;
        }
        self.nmi_flag = vblank;
        if vblank {
            self.ppu.flush();
            self.frame_done = true;
            if self.nmitimen & 0x80 != 0 {
                self.nmi_pending = true;
            }
        }
    }

    /// Do the automatic controller read if it is due and on. A frame ends as
    /// the read's line starts and the host sets the next one's buttons then,
    /// so the read must not be early.
    fn read_joypads(&mut self) {
        let Some(due) = self.joy_due.filter(|&t| self.clock >= t) else {
            return;
        };
        self.joy_due = None;
        if self.nmitimen & 1 != 0 {
            // The buttons arrive first-out in the top bit.
            let read = |port, device, pad| self.held(port, device, pad).reverse_bits();
            let first = read(0, PAD, 0);
            self.joy = if self.has_multitap() {
                let pair = self.multitap_pair();
                let [b, d] = pair.map(|pad| read(1, MULTITAP, pad));
                // The read strobes all four, and empties the two it reads:
                // games then pick the others and read them themselves.
                self.shift[1..].copy_from_slice(&[1, 2, 3, 4].map(|n| {
                    let taken = pair.contains(&n);
                    let held = if taken { 0xFFFF } else { self.pads[n] };
                    held as u32 | 0xFFFF_0000
                }));
                [first, b, 0, d]
            } else {
                [first, read(1, PAD, 1), 0, 0]
            };
            self.joy_busy_until = due + JOYPAD_READ;
        }
    }

    /// The next of the two things that happen on every line: the start of
    /// its horizontal blank, and the start of the line after it.
    fn sequence(&mut self) {
        if self.seq_hblank {
            self.read_joypads();
            if self.v < self.vblank_line() {
                if self.v >= 1 && self.v as usize <= ppu::HEIGHT as usize {
                    self.ppu.render_line(self.v as usize - 1);
                }
                self.hdma_run();
            }
            self.seq_hblank = false;
            self.seq_time = self.line_time + LINE;
            return;
        }
        self.v += 1;
        self.line_time += LINE;
        if self.v == self.lines {
            self.v = 0;
            self.frame_time = self.line_time;
            self.ppu.frame_start();
            self.check_vblank();
            self.hdma_init();
        }
        if self.v == self.vblank_line() {
            self.ppu.vblank_start();
            self.check_vblank();
            self.joy_due = Some(self.line_time + JOYPAD_START);
        }
        self.seq_hblank = true;
        self.seq_time = self.line_time + HBLANK;
    }

    /// Bring the hardware up to the current clock.
    #[inline]
    pub fn sync(&mut self) {
        if self.clock >= self.seq_time || self.irq_time.is_some_and(|t| self.clock >= t) {
            self.catch_up();
        }
    }

    #[inline(never)]
    fn catch_up(&mut self) {
        // HDMA reading its table from a register must not start over.
        if std::mem::replace(&mut self.in_sync, true) {
            return;
        }
        loop {
            match self.irq_time {
                Some(t) if t <= self.clock && t < self.seq_time => {
                    self.irq_flag = true;
                    self.irq_time = self.next_irq(t);
                }
                _ if self.seq_time <= self.clock => self.sequence(),
                _ => break,
            }
        }
        self.in_sync = false;
    }

    /// The interrupt to take at this instruction boundary, if any.
    /// `irq_mask` is the I flag.
    pub fn poll(&mut self, irq_mask: bool) -> Option<Interrupt> {
        self.sync();
        if std::mem::take(&mut self.nmi_pending) {
            return Some(Interrupt::Nmi);
        }
        (self.irq_flag && !irq_mask).then_some(Interrupt::Irq)
    }

    /// The earliest clock at which [`Machine::poll`], an HDMA transfer or
    /// the end of the frame could be due, so compiled code can run until
    /// then without looking. Call it after a poll that found nothing.
    pub fn due(&self, irq_mask: bool) -> u64 {
        // `v` reaches the line only once its start has been handled.
        let vblank_line = self.vblank_line();
        let frame = if self.v < vblank_line {
            self.frame_time
        } else {
            self.frame_time + self.lines as u64 * LINE
        };
        let mut due = frame + vblank_line as u64 * LINE;
        if self.hdmaen != 0 {
            // HDMA reads memory the game may be writing: it runs on time.
            due = due.min(self.seq_time);
        }
        if !irq_mask && let Some(t) = self.irq_time {
            due = due.min(t);
        }
        due
    }

    /// The CPU is waiting for an interrupt (`WAI`). Returns false once one
    /// is asserted (masked or not); otherwise skips to when one could be,
    /// or the frame could end.
    pub fn wait(&mut self) -> bool {
        self.sync();
        if self.nmi_pending || self.irq_flag {
            return false;
        }
        self.clock = self.due(false).max(self.clock + 1);
        true
    }

    /// Take an interrupt: push the return address (`pc`, with its bank in
    /// native mode) and P, set I, clear D, and read the vector. Returns the
    /// new PC.
    // Out of line, as it is rare and the poll before every instruction isn't.
    #[inline(never)]
    pub fn interrupt(&mut self, regs: &mut impl RegFile, pc: u32, kind: Interrupt) -> u32 {
        let p = isa::pack_p(&|r| regs.get(r));
        let emulation = regs.get(isa::FE) != 0;
        let mut s = regs.get(isa::S);
        self.clock += self.speed(pc) + cpu::INTERNAL;
        let mut push = |m: &mut Machine, v: u8| {
            m.write8(s, v);
            s = if emulation {
                0x100 | (s.wrapping_sub(1) & 0xFF)
            } else {
                s.wrapping_sub(1) & 0xFFFF
            };
        };
        if !emulation {
            push(self, (pc >> 16) as u8);
        }
        push(self, (pc >> 8) as u8);
        push(self, pc as u8);
        push(self, p);
        regs.set(isa::S, s);
        regs.set(isa::FI, 1);
        regs.set(isa::FD, 0);
        let vector = match (kind, emulation) {
            (Interrupt::Nmi, false) => isa::NATIVE_NMI_VECTOR,
            (Interrupt::Nmi, true) => isa::EMULATION_NMI_VECTOR,
            (Interrupt::Irq, false) => isa::NATIVE_IRQ_VECTOR,
            (Interrupt::Irq, true) => isa::EMULATION_IRQ_VECTOR,
        } as u32;
        let lo = self.read8(vector) as u32;
        let hi = self.read8(vector + 1) as u32;
        lo | hi << 8
    }
}

/// What the cartridge and console put at the 4 KiB page starting at `addr`.
fn page(cart: &Cartridge, addr: u32) -> Page {
    let (bank, a) = (addr >> 16, addr & 0xFFFF);
    let system = bank & 0x40 == 0;
    // The upper half of the system banks and all of the others run at the
    // ROM's speed, which the game can raise in banks $80 and up.
    let rom_speed = if (!system || a >= 0x8000) && bank >= 0x80 {
        SPEED_ROM
    } else {
        8
    };
    let (kind, speed, base) = if bank == 0x7E || bank == 0x7F {
        (Kind::Wram, 8, addr & 0x1_FFFF)
    } else if system && a < 0x2000 {
        (Kind::Wram, 8, a)
    } else if system && a < 0x6000 {
        let speed = if a == 0x4000 { SPEED_JOYPAD } else { 6 };
        (Kind::Io, speed, 0)
    } else if let Some(at) = cart.sram_offset(addr) {
        (Kind::Sram, rom_speed, at as u32)
    } else {
        match cart.rom_offset(addr) {
            Some(at) => (Kind::Rom, rom_speed, at as u32),
            None => (Kind::Open, rom_speed, 0),
        }
    };
    Page { kind, speed, base }
}

impl Bus for Machine {
    #[inline]
    fn read8(&mut self, addr: u32) -> u8 {
        let addr = addr & 0xFF_FFFF;
        let page = self.pages[(addr >> 12) as usize];
        self.clock += self.cost(page, addr);
        self.read_raw(page, addr)
    }

    #[inline]
    fn write8(&mut self, addr: u32, v: u8) {
        let addr = addr & 0xFF_FFFF;
        let page = self.pages[(addr >> 12) as usize];
        self.clock += self.cost(page, addr);
        self.write_raw(page, addr, v);
    }
}

/// Why [`Snes::step`] could not continue.
#[derive(Debug, PartialEq, Eq)]
pub enum CpuError {
    /// The game ran `STP`, which stops the CPU until reset.
    Stopped { pc: u32 },
}

impl std::fmt::Display for CpuError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CpuError::Stopped { pc } => write!(f, "the CPU was stopped (stp) at {pc:06x}"),
        }
    }
}

pub struct Snes {
    pub machine: Machine,
    pub regs: Registers,
    /// `K:PC`.
    pub pc: u32,
    /// Waiting for an interrupt (`WAI`).
    pub waiting: bool,
    scratch: Scratch,
    /// Lifted ROM instructions, by mode and address.
    cache: HashMap<(u16, u32), Inst, LocHash>,
    /// Lifted RAM instructions.
    ram_cache: Decoded<Inst>,
    /// What ran, with the pages of RAM it ran from, when compiled code runs
    /// the rest.
    pub misses: Option<Misses<PageLog>>,
}

/// How a page of RAM code ([`Snes::misses`]) notes an instruction that ran
/// at `pc` in `mode`: the mode's bits above the 24 bits of `K:PC`, as RAM
/// code decodes by the mode it runs in.
pub fn ram_loc(mode: Mode, pc: u32) -> u32 {
    (mode.bits() as u32) << 24 | pc
}

impl Snes {
    /// Power on with `rom`: the CPU starts in emulation mode at the reset
    /// vector.
    pub fn new(rom: &[u8]) -> Result<Self, CartError> {
        let mut machine = Machine::new(Cartridge::new(rom)?);
        let lo = machine.read8(isa::RESET_VECTOR as u32) as u32;
        let hi = machine.read8(isa::RESET_VECTOR as u32 + 1) as u32;
        machine.clock += 5 * cpu::INTERNAL;
        let mut regs = Registers::new(isa::REGISTERS);
        for (reg, v) in [
            (isa::S, 0x1FF),
            (isa::FI, 1),
            (isa::FM, 1),
            (isa::FX, 1),
            (isa::FE, 1),
        ] {
            regs.set(reg, v);
        }
        Ok(Snes {
            machine,
            regs,
            pc: lo | hi << 8,
            waiting: false,
            scratch: Scratch::default(),
            cache: HashMap::default(),
            ram_cache: Decoded::default(),
            misses: None,
        })
    }

    /// Take an interrupt if one is due at this instruction boundary.
    pub fn poll(&mut self) -> bool {
        let Some(kind) = self.machine.poll(self.regs.get(isa::FI) != 0) else {
            return false;
        };
        self.pc = self.machine.interrupt(&mut self.regs, self.pc, kind);
        true
    }

    /// Run one instruction (or take one interrupt, or wait for one).
    pub fn step(&mut self) -> Result<(), CpuError> {
        if self.waiting {
            if self.machine.wait() {
                return Ok(());
            }
            self.waiting = false;
        }
        if self.poll() {
            return Ok(());
        }
        let mode = Mode::of(&|r| self.regs.get(r));
        let pc = self.pc;
        let rom = self.machine.is_rom(pc);
        if let Some(misses) = &mut self.misses {
            misses.ran.insert(if rom {
                cpu::loc(mode, pc)
            } else {
                Loc {
                    space: RAM_SPACE,
                    addr: pc,
                }
            });
        }
        let inst = if rom {
            let m = &self.machine;
            self.cache
                .entry((mode.bits(), pc))
                .or_insert_with(|| cpu::lift(mode, pc, &mut |a| m.peek(a)))
        } else {
            let m = &self.machine;
            let at = ram_loc(mode, pc);
            let inst =
                self.ram_cache
                    .get(at, pc, |a| m.peek(a), |fetch| cpu::lift(mode, pc, fetch));
            if let Some(misses) = &mut self.misses {
                misses.log.note(pc, at, inst.len, |a| m.peek(a & 0xFF_FFFF));
            }
            inst
        };
        self.machine.clock += inst.cycles as u64 + inst.len as u64 * self.machine.speed(pc);
        let out = execute(inst, &mut self.regs, &mut self.machine, &mut self.scratch);
        let extra = self.regs.get(isa::EXTRA);
        self.regs.set(isa::EXTRA, 0);
        self.machine.clock += (out.cycles - inst.cycles) as u64 + extra as u64 * cpu::INTERNAL;
        match out.event {
            Event::Stop => return Err(CpuError::Stopped { pc }),
            Event::Halt => self.waiting = true,
            Event::None | Event::Illegal => {}
        }
        self.pc = match inst.exit {
            Exit::Branch { .. } | Exit::Halt if out.next_pc == inst.next_addr() => {
                cpu::next_addr(inst)
            }
            _ => out.next_pc & 0xFF_FFFF,
        };
        Ok(())
    }

    /// Run until the frame's vertical blank starts.
    pub fn run_frame(&mut self) -> Result<(), CpuError> {
        self.machine.frame_done = false;
        loop {
            // The frame ends at the first instruction boundary after
            // vertical blank starts.
            self.machine.sync();
            if self.machine.frame_done {
                break;
            }
            self.step()?;
        }
        self.machine.sync_apu();
        Ok(())
    }

    pub fn framebuffer(&self) -> &[u8] {
        &self.machine.ppu.frame
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn machine() -> Machine {
        Machine::new(Cartridge::new(&test_rom()).unwrap())
    }

    fn test_rom() -> Vec<u8> {
        let mut rom = vec![0; 0x8000];
        rom[0x7FC0..0x7FD5].fill(b' ');
        rom[0x7FD5..0x7FDA].copy_from_slice(&[0x20, 0, 0x08, 0, 0x01]);
        rom[0x7FDC..0x7FE0].copy_from_slice(&[0xFF, 0xFF, 0, 0]);
        rom[0x7FFC..0x7FFE].copy_from_slice(&[0x00, 0x80]);
        rom[0] = 0x78;
        rom
    }

    /// Run to `clock` into line `v` of the frame `frame`.
    fn run_to(m: &mut Machine, frame: u64, v: u64, clock: u64) {
        m.clock = (frame * m.lines as u64 + v) * LINE + clock;
        m.sync();
    }

    /// Whether the timer has raised its interrupt since this last looked.
    fn raised(m: &mut Machine) -> bool {
        m.sync();
        m.read_cpu(0x4211) & 0x80 != 0
    }

    fn write(m: &mut Machine, a: u16, v: u8) {
        m.write_io(a, v);
    }

    #[test]
    fn multiplying_and_dividing_share_registers() {
        let mut m = machine();
        let read = |m: &mut Machine, a| m.read_cpu(a) as u32 | (m.read_cpu(a + 1) as u32) << 8;
        write(&mut m, 0x4202, 0x12);
        write(&mut m, 0x4203, 0x34);
        assert_eq!(read(&mut m, 0x4216), 0x12 * 0x34);
        // The multiplier is left where a quotient goes.
        assert_eq!(read(&mut m, 0x4214), 0x34);
        for (a, v) in [(0x4204, 0x10), (0x4205, 0x27), (0x4206, 7)] {
            write(&mut m, a, v);
        }
        assert_eq!(read(&mut m, 0x4214), 10_000 / 7);
        assert_eq!(read(&mut m, 0x4216), 10_000 % 7);
    }

    #[test]
    fn a_frame_sees_the_buttons_set_before_it() {
        // Turns on NMIs and the automatic controller read, and loops. The
        // NMI waits for the read and keeps its first buttons.
        let mut rom = test_rom();
        rom[..8].copy_from_slice(&[0x78, 0xA9, 0x81, 0x8D, 0x00, 0x42, 0x80, 0xFE]);
        let nmi = [
            0xAD, 0x12, 0x42, 0x29, 0x01, 0xD0, 0xF9, 0xAD, 0x19, 0x42, 0x85, 0x00, 0x40,
        ];
        rom[0x10..0x10 + nmi.len()].copy_from_slice(&nmi);
        rom[0x7FFA..0x7FFC].copy_from_slice(&[0x10, 0x80]);
        let mut snes = Snes::new(&rom).unwrap();
        snes.run_frame().unwrap();
        for (mask, seen) in [(1, 0x80), (0, 0), (2, 0x40)] {
            snes.machine.set_buttons(0, mask);
            snes.run_frame().unwrap();
            assert_eq!(snes.machine.wram()[0], seen);
        }
    }

    #[test]
    fn the_automatic_read_takes_the_buttons_as_it_starts() {
        let mut m = machine();
        let read = |m: &mut Machine| (m.read_cpu(0x4212) & 1, m.read_cpu(0x4219));
        write(&mut m, 0x4200, 1);
        run_to(&mut m, 0, 225, 0);
        m.set_buttons(0, 1);
        run_to(&mut m, 0, 225, JOYPAD_START - 1);
        assert_eq!(read(&mut m), (0, 0));
        // Turned off once it has started, it still ends.
        run_to(&mut m, 0, 225, JOYPAD_START);
        write(&mut m, 0x4200, 0);
        m.set_buttons(0, 2);
        assert_eq!(read(&mut m), (1, 0x80));
        run_to(&mut m, 0, 225, JOYPAD_START + JOYPAD_READ);
        assert_eq!(read(&mut m), (0, 0x80));
        // Off when it would start, it doesn't.
        run_to(&mut m, 1, 225, JOYPAD_START);
        write(&mut m, 0x4200, 1);
        assert_eq!(read(&mut m), (0, 0x80));
        // Nothing need look at it for it to happen.
        run_to(&mut m, 2, 225, HBLANK);
        m.set_buttons(0, 1);
        assert_eq!(read(&mut m), (1, 0x40));
    }

    #[test]
    fn a_multitap_has_two_pairs() {
        let mut m = machine();
        for (pad, held) in [0x001, 0x012, 0x123, 0x234, 0x345].into_iter().enumerate() {
            m.set_buttons(pad, held);
        }
        // The two data lines of the second port, over `count` reads.
        let read = |m: &mut Machine, count: u32| {
            (0..count).fold([0u32; 2], |v, n| {
                let bits = m.read8(0x4017) as u32;
                [v[0] | (bits & 1) << n, v[1] | (bits >> 1 & 1) << n]
            })
        };
        let strobe = |m: &mut Machine| {
            m.write8(0x4016, 1);
            m.write8(0x4016, 0);
        };
        strobe(&mut m);
        assert_eq!(read(&mut m, 18), [0x3_0012, 0], "a pad");
        m.plug(1, Some(MULTITAP));
        // With the strobe up it says what it is.
        m.write8(0x4016, 1);
        assert_eq!(read(&mut m, 8), [0, 0xFF]);
        m.write8(0x4016, 0);
        assert_eq!(read(&mut m, 8), [0x12, 0x23]);
        // The other pair waits its turn, and this one keeps its place.
        m.write8(0x4201, 0x7F);
        assert_eq!(read(&mut m, 18), [0x3_0234, 0x3_0345]);
        m.write8(0x4201, 0xFF);
        assert_eq!(read(&mut m, 10), [0x300, 0x301]);
        // One missing.
        m.connect(3, false);
        m.write8(0x4201, 0x7F);
        strobe(&mut m);
        assert_eq!(read(&mut m, 18), [0, 0x3_0345]);
        // Changed part way, it sends nothing more until it is asked again.
        strobe(&mut m);
        m.plug(1, Some(PAD));
        assert_eq!(read(&mut m, 18), [0, 0]);
        strobe(&mut m);
        assert_eq!(read(&mut m, 18), [0x3_0012, 0]);
    }

    #[test]
    fn the_automatic_read_leaves_a_multitaps_other_pair() {
        let mut m = machine();
        m.plug(1, Some(MULTITAP));
        for pad in 0..PADS {
            m.set_buttons(pad, 1 << pad);
        }
        write(&mut m, 0x4200, 1);
        run_to(&mut m, 0, 225, JOYPAD_START + JOYPAD_READ);
        // The game goes straight to the others.
        write(&mut m, 0x4201, 0x7F);
        let bits: Vec<u8> = (0..6).map(|_| m.read8(0x4017) & 3).collect();
        assert_eq!(bits, [0, 0, 0, 1, 2, 0]);
        let joy = [0x4219, 0x421B, 0x421D, 0x421F].map(|a| m.read_cpu(a));
        assert_eq!(joy, [0x80, 0x40, 0, 0x20]);
        write(&mut m, 0x4201, 0xFF);
        assert_eq!(m.read8(0x4017) & 3, 3, "the pair it read has no more");
    }

    #[test]
    fn a_line_interrupt_lasts_its_line() {
        let mut m = machine();
        write(&mut m, 0x4209, 100);
        write(&mut m, 0x420A, 0);
        write(&mut m, 0x4200, 0x20);
        run_to(&mut m, 0, 100, 9);
        assert!(!raised(&mut m));
        run_to(&mut m, 0, 100, 10);
        assert!(raised(&mut m), "as its line starts");
        // Neither the same settings again nor the rest of the line do.
        run_to(&mut m, 0, 100, 500);
        write(&mut m, 0x4209, 100);
        write(&mut m, 0x4200, 0xA1);
        run_to(&mut m, 1, 100, 9);
        assert!(!raised(&mut m), "once a frame");
        run_to(&mut m, 1, 100, 10);
        assert!(raised(&mut m), "the next frame");
    }

    #[test]
    fn a_line_interrupt_asked_for_on_its_line_comes_at_once() {
        // Turned on while the beam is on the line.
        let mut m = machine();
        write(&mut m, 0x4209, 100);
        write(&mut m, 0x420A, 0);
        run_to(&mut m, 0, 100, 400);
        write(&mut m, 0x4200, 0x20);
        assert!(raised(&mut m));
        assert!(!raised(&mut m), "read once");
        // Off and on again.
        write(&mut m, 0x4200, 0);
        write(&mut m, 0x4200, 0x20);
        assert!(raised(&mut m));
        // Moved to the line the beam is on, from the line before.
        run_to(&mut m, 0, 101, 400);
        write(&mut m, 0x4209, 101);
        assert!(raised(&mut m));
        // A line's match starts and ends 10 clocks into it.
        run_to(&mut m, 0, 103, 9);
        write(&mut m, 0x4209, 102);
        assert!(raised(&mut m));
        write(&mut m, 0x4209, 103);
        assert!(!raised(&mut m));
        run_to(&mut m, 0, 103, 10);
        assert!(raised(&mut m));
        // The last line's ends as far into the first.
        run_to(&mut m, 1, 0, 9);
        write(&mut m, 0x4209, 5);
        write(&mut m, 0x420A, 1);
        assert!(raised(&mut m));
    }

    #[test]
    fn overscan_turned_off_in_its_lines_starts_the_blank() {
        let mut m = machine();
        write(&mut m, 0x2133, 0x04);
        write(&mut m, 0x4200, 0x80);
        run_to(&mut m, 0, 230, 0);
        assert!(!m.frame_done && m.poll(true).is_none());
        write(&mut m, 0x2133, 0x00);
        assert!(m.frame_done && m.poll(true) == Some(Interrupt::Nmi));
        // Once: not on the lines after, but in the next frame.
        m.frame_done = false;
        run_to(&mut m, 1, 224, 0);
        assert!(!m.frame_done && m.poll(true).is_none());
        run_to(&mut m, 1, 225, 0);
        assert!(m.frame_done && m.poll(true) == Some(Interrupt::Nmi));
    }

    #[test]
    fn the_high_save_ram_banks_run_at_the_roms_speed() {
        let mut rom = test_rom();
        // 2 KiB of save RAM.
        rom[0x7FD6] = 0x02;
        rom[0x7FD8] = 0x01;
        let mut m = Machine::new(Cartridge::new(&rom).unwrap());
        let speeds = |m: &Machine| [0x70_0000, 0x7D_0000, 0xF0_0000, 0xFF_7000].map(|a| m.speed(a));
        assert!(
            [0x70_0000, 0xF0_0000]
                .iter()
                .all(|&a| m.cart.sram_offset(a).is_some())
        );
        assert_eq!(speeds(&m), [8, 8, 8, 8]);
        write(&mut m, 0x420D, 1);
        assert_eq!(speeds(&m), [8, 8, 6, 6]);
    }

    #[test]
    fn code_wraps_at_the_end_of_its_bank() {
        // `bne`, not taken and taken, and `wai`, as bank 1 ends.
        let mut rom = vec![0; 0x1_0000];
        rom[..0x8000].copy_from_slice(&test_rom());
        rom[0xFFFC..].copy_from_slice(&[0xEA, 0xCB, 0xD0, 0x10]);
        let mut snes = Snes::new(&rom).unwrap();
        for (zero, next) in [(1, 0x01_0000), (0, 0x01_0010)] {
            snes.pc = 0x01_FFFE;
            snes.regs.set(isa::FZ, zero);
            snes.step().unwrap();
            assert_eq!(snes.pc, next);
        }
        rom[0xFFFF] = 0xCB;
        let mut snes = Snes::new(&rom).unwrap();
        snes.pc = 0x01_FFFF;
        snes.step().unwrap();
        assert_eq!((snes.pc, snes.waiting), (0x01_0000, true));
    }

    #[test]
    fn a_point_missed_waits_for_the_next_frame() {
        let mut m = machine();
        write(&mut m, 0x4207, 50);
        write(&mut m, 0x4208, 0);
        write(&mut m, 0x4209, 100);
        write(&mut m, 0x420A, 0);
        run_to(&mut m, 0, 100, 400);
        write(&mut m, 0x4200, 0x30);
        run_to(&mut m, 1, 100, 213);
        assert!(!raised(&mut m));
        run_to(&mut m, 1, 100, 214);
        assert!(raised(&mut m));
    }
}
