//! The PlayStation's memory map and the hardware on it: RAM, the BIOS,
//! the interrupt controller, DMA, and the devices.
//!
//! Hardware is caught up lazily: [`Machine::sync`] runs every device up to
//! the clock, which happens when the CPU touches I/O and when
//! [`Machine::due`], the next time any device needs a look, is reached.
//! Both the interpreter and compiled code reach memory through here, and
//! charge the same cycles for it.

use crate::cdrom::{Cdrom, Lid};
use crate::disc::{Disc, Discs};
use crate::gpu::{Gpu, video};
use crate::gte::Gte;
use crate::mdec::Mdec;
use crate::sio::Sio;
use crate::spu::Spu;
use crate::timers::Timers;
use hoist_interp::Bus;
use hoist_ir::Size;
use hoist_isa_r3000 as isa;

/// The CPU's clock.
pub const CLOCK_HZ: u64 = 33_868_800;
pub const RAM_SIZE: usize = 2 * 1024 * 1024;
const SCRATCH_SIZE: usize = 1024;
pub const BIOS_SIZE: usize = 512 * 1024;
/// Which RAM words hold compiled code.
pub type CodeWatch = hoist_core::ram_code::CodeWatch<RAM_SIZE>;

/// Extra cycles a load costs, by where it reads.
const RAM_LOAD: u64 = 4;
const BIOS_LOAD: u64 = 12;
const IO_LOAD: u64 = 2;

/// Interrupt controller bits.
pub mod irq {
    pub const VBLANK: u32 = 1 << 0;
    pub const GPU: u32 = 1 << 1;
    pub const CDROM: u32 = 1 << 2;
    pub const DMA: u32 = 1 << 3;
    pub const SIO: u32 = 1 << 7;
    pub const SPU: u32 = 1 << 9;
}

#[derive(Default, Clone)]
struct Dma {
    madr: [u32; 7],
    bcr: [u32; 7],
    chcr: [u32; 7],
    dpcr: u32,
    dicr: u32,
}

/// The most words one DMA moves: half a second of the bus.
const MAX_DMA_WORDS: u64 = 0x100_0000;

/// A DMA size, where 0 means 10000h.
fn whole(n: u32) -> u32 {
    match n & 0xFFFF {
        0 => 0x1_0000,
        n => n,
    }
}

/// Whether the CPU's address `addr` is RAM, which shows four times over at
/// the bottom of each segment.
#[inline(always)]
fn is_ram(addr: u32) -> bool {
    addr & 0x1F80_0000 == 0
}

/// Whether it is the scratchpad.
#[inline(always)]
fn is_scratch(addr: u32) -> bool {
    addr & 0x1FFF_FC00 == 0x1F80_0000
}

/// Read `mem`, a power of two bytes that repeat. An address is rounded down
/// to a whole halfword or word.
#[inline(always)]
fn load<const LEN: usize>(mem: &[u8; LEN], addr: u32, size: Size) -> u32 {
    const { assert!(LEN.is_power_of_two()) };
    let a = addr as usize & (LEN - size.bytes() as usize);
    match size {
        Size::Byte => mem[a] as u32,
        Size::Half => u16::from_le_bytes([mem[a], mem[a + 1]]) as u32,
        Size::Word => u32::from_le_bytes([mem[a], mem[a + 1], mem[a + 2], mem[a + 3]]),
        Size::Dword => unreachable!("the R3000 has no 64-bit accesses"),
    }
}

/// Write `mem`, as [`load`] reads it.
#[inline(always)]
fn store<const LEN: usize>(mem: &mut [u8; LEN], addr: u32, size: Size, v: u32) {
    const { assert!(LEN.is_power_of_two()) };
    let n = size.bytes() as usize;
    let a = addr as usize & (LEN - n);
    mem[a..a + n].copy_from_slice(&v.to_le_bytes()[..n]);
}

/// How a DMA channel's address moves after each word: back with CHCR bit 1.
fn dma_step(chcr: u32) -> u32 {
    if chcr & 2 != 0 {
        4u32.wrapping_neg()
    } else {
        4
    }
}

pub struct Machine {
    /// CPU cycles since power-on.
    pub clock: u64,
    pub ram: Box<[u8; RAM_SIZE]>,
    scratch: Box<[u8; SCRATCH_SIZE]>,
    pub bios: Box<[u8; BIOS_SIZE]>,
    /// The status register's cache isolation: stores go to the cache only.
    pub isolated: bool,
    pub i_stat: u32,
    pub i_mask: u32,
    dma: Dma,
    pub timers: Timers,
    pub gpu: Gpu,
    pub cdrom: Cdrom,
    pub spu: Spu,
    pub mdec: Mdec,
    pub sio: Sio,
    pub gte: Gte,
    /// The disc in the drive: none with the lid open.
    pub disc: Option<Disc>,
    /// Every disc of the game.
    pub discs: Discs,
    memctrl: [u32; 9],
    ram_size: u32,
    cache_control: u32,
    /// A vertical blank started: the frame is done.
    pub frame_done: bool,
    /// Something changed when the hardware next needs a look, or an
    /// interrupt may now be due: compiled code returns to the dispatcher.
    pub replan: bool,
    pub code: CodeWatch,
    /// Text the game printed (the BIOS's console output), for tests.
    pub tty: Vec<u8>,
}

impl Machine {
    pub fn scratchpad(&self) -> &[u8] {
        &self.scratch[..]
    }

    /// A console of the game's region (PAL for a European disc, NTSC
    /// otherwise), with disc `first` in the drive.
    pub fn new(bios: Vec<u8>, discs: Discs, first: usize) -> Machine {
        let mut b = bios;
        b.resize(BIOS_SIZE, 0);
        let timing = match discs.infos.first() {
            Some(d) if d.is_pal() => video::PAL,
            _ => video::NTSC,
        };
        Machine {
            clock: 0,
            ram: vec![0; RAM_SIZE].try_into().expect("RAM's size"),
            scratch: vec![0; SCRATCH_SIZE].try_into().expect("its size"),
            bios: b.try_into().expect("the BIOS's size"),
            isolated: false,
            i_stat: 0,
            i_mask: 0,
            dma: Dma::default(),
            timers: Timers::new(timing),
            gpu: Gpu::new(timing),
            cdrom: Cdrom::new(),
            spu: Spu::new(),
            mdec: Mdec::new(),
            sio: Sio::new(),
            gte: Gte::default(),
            disc: discs.disc(first),
            discs,
            memctrl: [0; 9],
            ram_size: 0,
            cache_control: 0,
            frame_done: false,
            replan: false,
            code: CodeWatch::for_checked(),
            tty: Vec::new(),
        }
    }

    /// Whether the interrupt line to the CPU is up.
    pub fn irq_line(&self) -> bool {
        self.i_stat & self.i_mask & 0x7FF != 0
    }

    fn raise(&mut self, bits: u32) {
        if bits != 0 {
            self.i_stat |= bits;
            self.replan = true;
        }
    }

    /// Run every device up to the clock.
    pub fn sync(&mut self) {
        let c = self.clock;
        if self.gpu.run(c) {
            self.raise(irq::VBLANK);
            self.frame_done = true;
        }
        self.timers.dot_div = self.gpu.dot_div();
        self.timers.vblank = self.gpu.vblank_lines();
        let t = self.timers.run(c);
        self.raise(t);
        if self.cdrom.run(c, &mut self.disc, &self.discs) {
            self.raise(irq::CDROM);
        }
        if self.spu.run(c, &mut self.cdrom.audio) {
            self.raise(irq::SPU);
        }
        if self.sio.run(c) {
            self.raise(irq::SIO);
        }
        if self.mdec_waiting().is_some_and(|at| c >= at) {
            self.mdec_dma();
        }
    }

    /// When the macroblock DMA channel 1 waits for is decoded, if it waits.
    fn mdec_waiting(&self) -> Option<u64> {
        let on = self.dma.chcr[1] & (1 << 24) != 0 && self.dma.dpcr & (8 << 4) != 0;
        on.then(|| self.mdec.out_pending()).flatten()
    }

    /// The next clock at which a device needs a look.
    pub fn due(&self) -> u64 {
        self.gpu
            .next_event()
            .min(self.timers.next_event())
            .min(self.cdrom.next_event())
            .min(self.spu.next_event())
            .min(self.sio.next_event())
            .min(
                self.mdec_waiting()
                    .filter(|&at| at > self.clock)
                    .unwrap_or(u64::MAX),
            )
    }

    /// The drive waits for a sector the host has not supplied.
    pub fn media_wait(&self) -> bool {
        self.cdrom.waiting
    }

    /// Change discs now: put disc `n` in (opening the lid first if it is
    /// closed), or open the lid and leave it open (`None`).
    pub fn insert(&mut self, n: Option<usize>) {
        self.sync();
        if self
            .cdrom
            .insert(self.clock, n, &mut self.disc, &self.discs)
        {
            self.raise(irq::CDROM);
        }
        self.replan = true;
    }

    /// The disc in the drive, or that it is closing on; `None` with the
    /// lid left open.
    pub fn inserted(&self) -> Option<usize> {
        match self.cdrom.lid {
            Lid::Closed => self.disc.as_ref().map(|d| d.number),
            Lid::Open => None,
            Lid::Swapping { disc, .. } => Some(disc),
        }
    }

    // ---- Memory ----

    pub fn ram_word(&self, phys: u32) -> u32 {
        load(&self.ram, phys, Size::Word)
    }

    /// A load from RAM or the scratchpad, at its cost; `None` anywhere else.
    #[inline(always)]
    pub fn near_load(&mut self, addr: u32, size: Size) -> Option<u32> {
        if is_ram(addr) {
            self.clock += RAM_LOAD;
            Some(load(&self.ram, addr, size))
        } else if is_scratch(addr) {
            Some(load(&self.scratch, addr, size))
        } else {
            None
        }
    }

    /// A store to RAM or the scratchpad. Returns whether it hit compiled
    /// code; `None`, with nothing stored, anywhere else, and where the cache
    /// takes it.
    #[inline(always)]
    pub fn near_store(&mut self, addr: u32, size: Size, v: u32) -> Option<bool> {
        if self.isolated {
            None
        } else if is_ram(addr) {
            store(&mut self.ram, addr, size, v);
            Some(self.code.written(addr))
        } else if is_scratch(addr) {
            store(&mut self.scratch, addr, size, v);
            Some(false)
        } else {
            None
        }
    }

    /// Read without side effects or cost (for lifting code).
    pub fn peek(&self, addr: u32) -> u8 {
        let p = addr & 0x1FFF_FFFF;
        if is_ram(addr) {
            self.ram[p as usize & (RAM_SIZE - 1)]
        } else if (0x1FC0_0000..0x1FC8_0000).contains(&p) {
            self.bios[(p - 0x1FC0_0000) as usize]
        } else {
            0
        }
    }

    pub fn read(&mut self, addr: u32, size: Size) -> u32 {
        if let Some(v) = self.near_load(addr, size) {
            return v;
        }
        if addr >= 0xFFFE_0000 {
            return self.cache_control;
        }
        let p = addr & 0x1FFF_FFFF;
        if (0x1FC0_0000..0x1FC8_0000).contains(&p) {
            self.clock += BIOS_LOAD;
            return load(&self.bios, p, size);
        }
        if (0x1F80_1000..0x1F80_3000).contains(&p) {
            self.clock += IO_LOAD;
            self.sync();
            return match size {
                Size::Word => self.io_read(p & !3),
                _ => {
                    // Byte and halfword registers answer narrow reads themselves.
                    if p == 0x1F80_1802 && size == Size::Half {
                        // The data port gives two bytes to a halfword read.
                        let lo = self.cdrom.read(p) as u32;
                        lo | (self.cdrom.read(p) as u32) << 8
                    } else if (0x1F80_1800..0x1F80_1804).contains(&p) {
                        self.cdrom.read(p) as u32
                    } else if (0x1F80_1C00..0x1F80_2000).contains(&p) {
                        let h = self.spu.read(p & !1) as u32;
                        if size == Size::Byte {
                            (h >> ((p & 1) * 8)) & 0xFF
                        } else {
                            h
                        }
                    } else if p & !0xF == 0x1F80_1040 {
                        self.sio.read(p)
                    } else {
                        let w = self.io_read(p & !3) >> ((p & 3) * 8);
                        if size == Size::Byte {
                            w & 0xFF
                        } else {
                            w & 0xFFFF
                        }
                    }
                }
            };
        }
        // Expansion areas read as all ones.
        u32::MAX >> (32 - 8 * size.bytes())
    }

    pub fn write(&mut self, addr: u32, size: Size, v: u32) {
        if self.isolated || self.near_store(addr, size, v).is_some() {
            return;
        }
        if addr >= 0xFFFE_0000 {
            self.cache_control = v;
            return;
        }
        let p = addr & 0x1FFF_FFFF;
        if (0x1F80_1000..0x1F80_3000).contains(&p) {
            self.sync();
            self.replan = true;
            if (0x1F80_1800..0x1F80_1804).contains(&p) {
                if self.cdrom.write(self.clock, p, v as u8) {
                    self.raise(irq::CDROM);
                }
            } else if (0x1F80_1C00..0x1F80_2000).contains(&p) {
                let mut irq = self.spu.write(p & !1, v as u16);
                if size == Size::Word {
                    irq |= self.spu.write((p & !1) + 2, (v >> 16) as u16);
                }
                if irq {
                    self.raise(irq::SPU);
                }
            } else if p & !0xF == 0x1F80_1040 {
                self.sio.write(self.clock, p, v);
            } else if (0x1F80_2000..0x1F80_3000).contains(&p) {
                if p == 0x1F80_2023 || p == 0x1F80_2080 {
                    self.tty.push(v as u8);
                }
            } else {
                let shift = (p & 3) * 8;
                self.io_write(p & !3, v << shift);
            }
        }
    }

    fn io_read(&mut self, p: u32) -> u32 {
        match p {
            0x1F80_1000..=0x1F80_1020 => self.memctrl[((p - 0x1F80_1000) / 4) as usize],
            0x1F80_1060 => self.ram_size,
            0x1F80_1040..=0x1F80_104F => self.sio.read(p),
            0x1F80_1070 => self.i_stat,
            0x1F80_1074 => self.i_mask,
            0x1F80_1080..=0x1F80_10FF => self.dma_read(p),
            0x1F80_1100..=0x1F80_112F => {
                let (v, irq) = self.timers.read(self.clock, p);
                self.raise(irq);
                v
            }
            0x1F80_1800 => u32::from_le_bytes([0, 1, 2, 3].map(|i| self.cdrom.read(p + i))),
            0x1F80_1810 => self.gpu.read(),
            0x1F80_1814 => self.gpu.status(self.clock),
            0x1F80_1820 => {
                let v = self.mdec.read(self.clock);
                self.mdec_dma();
                v
            }
            0x1F80_1824 => self.mdec.status(self.clock),
            0x1F80_1C00..=0x1F80_1FFF => {
                self.spu.read(p) as u32 | (self.spu.read(p + 2) as u32) << 16
            }
            _ => 0,
        }
    }

    fn io_write(&mut self, p: u32, v: u32) {
        match p {
            0x1F80_1000..=0x1F80_1020 => self.memctrl[((p - 0x1F80_1000) / 4) as usize] = v,
            0x1F80_1060 => self.ram_size = v,
            0x1F80_1070 => self.i_stat &= v,
            0x1F80_1074 => self.i_mask = v & 0x7FF,
            0x1F80_1080..=0x1F80_10FF => self.dma_write(p, v),
            0x1F80_1100..=0x1F80_112F => {
                let irq = self.timers.write(self.clock, p, v);
                self.raise(irq);
            }
            0x1F80_1810 => {
                let before = self.gpu.irq;
                self.gpu.gp0(v);
                if self.gpu.irq && !before {
                    self.raise(irq::GPU);
                }
            }
            0x1F80_1814 => self.gpu.gp1(v),
            0x1F80_1820 => {
                self.mdec.write(self.clock, v);
                self.mdec_dma();
            }
            0x1F80_1824 => {
                self.mdec.control(v);
                self.mdec_dma();
            }
            _ => {}
        }
    }

    // ---- DMA ----

    fn dma_read(&self, p: u32) -> u32 {
        let ch = ((p >> 4) & 7) as usize;
        match (ch, p & 0xF) {
            (7, 0) => self.dma.dpcr,
            (7, 4) => self.dma.dicr,
            (7, _) => 0,
            (c, 0) => self.dma.madr[c],
            (c, 4) => self.dma.bcr[c],
            (c, 8) => self.dma.chcr[c],
            _ => 0,
        }
    }

    fn dma_write(&mut self, p: u32, v: u32) {
        let ch = ((p >> 4) & 7) as usize;
        match (ch, p & 0xF) {
            (7, 0) => {
                self.dma.dpcr = v;
                self.mdec_dma();
            }
            (7, 4) => {
                let keep = self.dma.dicr & (0x7F00_0000 & !(v & 0x7F00_0000) | 1 << 31);
                self.dma.dicr = (v & 0x00FF_803F) | keep;
                self.dma_irq();
            }
            (7, _) => {}
            (c, 0) => self.dma.madr[c] = v & 0xFF_FFFF,
            (c, 4) => self.dma.bcr[c] = v,
            (c @ (0 | 1), 8) => {
                self.dma.chcr[c] = v;
                self.mdec_dma();
            }
            (6, 8) => {
                // The ordering table clear: only its start, trigger and bit
                // 30 are kept, and it always runs backwards, as one block,
                // whatever the other bits say.
                self.dma.chcr[6] = v & (1 << 30 | 1 << 28 | 1 << 24) | 2;
                let start = v & (1 << 24) != 0 && v & (1 << 28) != 0;
                if start && self.dma.dpcr & (8 << 24) != 0 {
                    self.run_dma(6);
                }
            }
            (c, 8) => {
                self.dma.chcr[c] = v;
                let mode = (v >> 9) & 3;
                let start = v & (1 << 24) != 0 && (mode != 0 || v & (1 << 28) != 0);
                if start && self.dma.dpcr & (8 << (c * 4)) != 0 {
                    self.run_dma(c);
                }
            }
            _ => {}
        }
    }

    fn dma_irq(&mut self) {
        let d = self.dma.dicr;
        // Any latched flag holds the master flag up, even once its channel's
        // enable is turned off, so the handler acknowledges it. Otherwise a
        // stale flag fires the moment a game re-enables the channel (Tomb
        // Raider's FMV streaming takes it for a finished frame).
        let master = d & (1 << 15) != 0 || (d & (1 << 23) != 0 && (d >> 24) & 0x7F != 0);
        // The interrupt is raised as the master flag goes up.
        if master && d & (1 << 31) == 0 {
            self.raise(irq::DMA);
        }
        self.dma.dicr = if master { d | 1 << 31 } else { d & !(1 << 31) };
    }

    fn dma_ram_write(&mut self, addr: u32, v: u32) {
        // Whatever the CPU has its stores do.
        store(&mut self.ram, addr, Size::Word, v);
        self.code.written(addr);
    }

    fn dma_log(&self, ch: usize) {
        if self.cdrom.debug && ch != 2 && ch != 6 {
            eprintln!(
                "dma{ch}: madr {:#x} bcr {:#x} chcr {:#x}",
                self.dma.madr[ch], self.dma.bcr[ch], self.dma.chcr[ch]
            );
        }
    }

    /// Move one word of channel `ch` between RAM at `addr` and its device.
    fn dma_word(&mut self, ch: usize, from_ram: bool, addr: u32) {
        if from_ram {
            let w = self.ram_word(addr);
            match ch {
                0 => self.mdec.write(self.clock, w),
                2 => self.gp0(w),
                4 => {
                    let lo = self.spu.write_ram(w as u16);
                    if self.spu.write_ram((w >> 16) as u16) | lo {
                        self.raise(irq::SPU);
                    }
                }
                _ => {}
            }
        } else {
            let w = match ch {
                1 => self.mdec.read(self.clock),
                2 => self.gpu.read(),
                3 => self.cdrom.read_data_word(),
                4 => {
                    let (lo, a) = self.spu.read_ram();
                    let (hi, b) = self.spu.read_ram();
                    if a | b {
                        self.raise(irq::SPU);
                    }
                    lo as u32 | (hi as u32) << 16
                }
                _ => 0,
            };
            self.dma_ram_write(addr, w);
        }
    }

    fn run_dma(&mut self, ch: usize) {
        self.dma_log(ch);
        let chcr = self.dma.chcr[ch];
        let from_ram = chcr & 1 != 0;
        let step = dma_step(chcr);
        let mode = (chcr >> 9) & 3;
        let mut addr = self.dma.madr[ch] & 0x1F_FFFC;
        let bcr = self.dma.bcr[ch];
        let mut words: u64 = 0;
        if mode == 2 {
            // Linked list (GPU): packets of words, each with a header.
            let mut guard = 0;
            loop {
                let header = self.ram_word(addr);
                let n = header >> 24;
                for i in 1..=n {
                    let w = self.ram_word((addr + 4 * i) & 0x1F_FFFC);
                    self.gp0(w);
                }
                words += n as u64 + 1;
                guard += 1;
                if header & 0x80_0000 != 0 || guard > 0x10_0000 {
                    break;
                }
                addr = header & 0x1F_FFFC;
            }
            self.dma.madr[ch] = 0xFF_FFFF;
        } else {
            let blocks = if mode == 0 { 1 } else { whole(bcr >> 16) };
            // The most anything could mean to move is far less: both sizes 0
            // would be two minutes of the bus.
            let count = (whole(bcr & 0xFFFF) as u64 * blocks as u64).min(MAX_DMA_WORDS);
            for i in 0..count {
                if ch == 6 {
                    let v = if i == count - 1 {
                        0xFF_FFFF
                    } else {
                        addr.wrapping_sub(4) & 0x1F_FFFF
                    };
                    self.dma_ram_write(addr, v);
                } else {
                    self.dma_word(ch, from_ram, addr);
                }
                addr = addr.wrapping_add(step) & 0x1F_FFFC;
            }
            words = count;
            if mode == 1 {
                self.dma.madr[ch] = addr;
                self.dma.bcr[ch] &= 0xFFFF;
            }
        }
        // The CPU waits while DMA has the bus.
        self.clock += words;
        self.dma_done(ch);
    }

    /// Whether the MDEC asks for its DMA channel `ch` (0 in, 1 out).
    fn mdec_wants(&self, ch: usize) -> bool {
        if ch == 0 {
            self.mdec.dma_in_request()
        } else {
            self.mdec.dma_out_request(self.clock)
        }
    }

    /// Run the MDEC's DMA channels as far as the MDEC asks for them. Sending
    /// it data makes output to receive, and receiving that makes room for
    /// the next macroblock.
    fn mdec_dma(&mut self) {
        while self.mdec_channel(0) | self.mdec_channel(1) {}
    }

    /// Run MDEC channel `ch` while the MDEC asks for it, a block at a time:
    /// a sliced transfer (sync mode 1) waits part way when the MDEC stops
    /// asking, with its progress in MADR and BCR; any other moves its words
    /// as one block. Returns whether it moved anything.
    fn mdec_channel(&mut self, ch: usize) -> bool {
        let chcr = self.dma.chcr[ch];
        if chcr & (1 << 24) == 0 || self.dma.dpcr & (8 << (ch * 4)) == 0 {
            return false;
        }
        // The trigger bit starts a transfer without the device asking.
        let mut forced = chcr & (1 << 28) != 0;
        if !forced && !self.mdec_wants(ch) {
            return false;
        }
        self.dma_log(ch);
        self.dma.chcr[ch] &= !(1 << 28);
        let sliced = (chcr >> 9) & 3 == 1;
        let bcr = self.dma.bcr[ch];
        let size = whole(bcr & 0xFFFF);
        let mut left = if sliced { whole(bcr >> 16) } else { 1 };
        let step = dma_step(chcr);
        let mut addr = self.dma.madr[ch] & 0x1F_FFFC;
        let mut words = 0u64;
        while left > 0 && (forced || self.mdec_wants(ch)) {
            forced = false;
            for _ in 0..size {
                self.dma_word(ch, ch == 0, addr);
                addr = addr.wrapping_add(step) & 0x1F_FFFC;
            }
            words += size as u64;
            left -= 1;
        }
        if sliced {
            self.dma.madr[ch] = addr;
            self.dma.bcr[ch] = (bcr & 0xFFFF) | (left & 0xFFFF) << 16;
        }
        self.clock += words;
        if left == 0 {
            self.dma_done(ch);
        }
        true
    }

    /// A transfer is over: the channel stops, and interrupts if enabled.
    fn dma_done(&mut self, ch: usize) {
        self.dma.chcr[ch] &= !(1 << 24 | 1 << 28);
        if self.dma.dicr & (1 << 23) != 0 && self.dma.dicr & (1 << (16 + ch)) != 0 {
            self.dma.dicr |= 1 << (24 + ch);
        }
        self.dma_irq();
    }

    fn gp0(&mut self, w: u32) {
        let before = self.gpu.irq;
        self.gpu.gp0(w);
        if self.gpu.irq && !before {
            self.raise(irq::GPU);
        }
    }

    // ---- Coprocessor 2 ----

    pub fn gte_call(&mut self, func: u16, args: &[u32]) -> u32 {
        match func {
            isa::GTE_READ => self.gte.read(args[0]),
            isa::GTE_WRITE => {
                self.gte.write(args[0], args[1]);
                0
            }
            isa::GTE_READ_CONTROL => self.gte.read_control(args[0]),
            isa::GTE_WRITE_CONTROL => {
                self.gte.write_control(args[0], args[1]);
                0
            }
            _ => {
                self.gte.command(args[0]);
                0
            }
        }
    }
}

impl Bus for Machine {
    fn read8(&mut self, addr: u32) -> u8 {
        self.read(addr, Size::Byte) as u8
    }
    fn write8(&mut self, addr: u32, value: u8) {
        self.write(addr, Size::Byte, value as u32);
    }
    fn read(&mut self, addr: u32, size: Size) -> u32 {
        Machine::read(self, addr, size)
    }
    fn write(&mut self, addr: u32, size: Size, value: u32) {
        Machine::write(self, addr, size, value);
    }
    fn call(&mut self, func: u16, args: &[u32]) -> u32 {
        self.gte_call(func, args)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TSA: u32 = 0x1F80_1DA6;
    const IRQA: u32 = 0x1F80_1DA4;
    const ATTR: u32 = 0x1F80_1DAA;

    /// Whether the SPU has interrupted since the last look.
    fn spu_irq(m: &mut Machine) -> bool {
        let up = m.i_stat & irq::SPU != 0;
        m.i_stat &= !irq::SPU;
        up
    }

    /// Acknowledge the SPU's interrupt and enable it again.
    fn enable(m: &mut Machine) {
        let mode = m.read(ATTR, Size::Half) & 0x30;
        m.write(ATTR, Size::Half, 0x8000 | mode);
        m.write(ATTR, Size::Half, 0x8040 | mode);
    }

    /// DMA four words to (`write`) or from sound RAM.
    fn dma(m: &mut Machine, write: bool) {
        m.write(0x1F80_10F0, Size::Word, 8 << 16);
        m.write(0x1F80_10C0, Size::Word, 0x1_0000);
        m.write(0x1F80_10C4, Size::Word, 1 << 16 | 4);
        m.write(0x1F80_10C8, Size::Word, 0x0100_0200 | write as u32);
    }

    /// RAM four times over in each segment, the scratchpad and the BIOS, at
    /// what each costs, by accesses of every size; and nothing around them.
    #[test]
    fn memory_is_where_the_cpu_sees_it() {
        let bios = (0..BIOS_SIZE).map(|i| (i * 7 / 8) as u8).collect();
        let mut m = Machine::new(bios, Discs::new(Vec::new(), &[]), 0);
        for (i, b) in m.ram.iter_mut().enumerate() {
            *b = (i * 5 / 4) as u8;
        }
        let little = |bytes: &[u8]| bytes.iter().rev().fold(0, |v, &b| v << 8 | b as u32);
        for size in [Size::Byte, Size::Half, Size::Word] {
            let n = size.bytes() as usize;
            let ones = u32::MAX >> (32 - 8 * n);
            for segment in [0, 0x8000_0000, 0xA000_0000] {
                for off in [0usize, 0x1235, 0x1F_FFFF, 0x20_0002, 0x5F_FFFE, 0x7F_FFFF] {
                    let at = off % RAM_SIZE / n * n;
                    let before = m.clock;
                    let v = m.read(segment + off as u32, size);
                    assert_eq!(v, little(&m.ram[at..at + n]), "{segment:x} {off:x}");
                    assert_eq!(m.clock - before, RAM_LOAD);
                    // Stores cost nothing more, and one the cache takes
                    // changes nothing.
                    let mut want = m.ram.clone();
                    m.isolated = true;
                    m.write(segment + off as u32, size, 0x5A69_78C3);
                    assert!(m.ram == want);
                    m.isolated = false;
                    m.write(segment + off as u32, size, 0x5A69_78C3);
                    want[at..at + n].copy_from_slice(&[0xC3, 0x78, 0x69, 0x5A][..n]);
                    assert!(m.ram == want, "{segment:x} {off:x}");
                    assert_eq!(m.clock - before, RAM_LOAD);
                }
                let before = m.clock;
                for off in [0x80_0000, 0x1000_0000, 0x1F00_0000] {
                    assert_eq!(m.read(segment + off, size), ones);
                }
                m.write(segment + 0x1F80_03FE, size, 0x1234_5678);
                let want = [0x78, 0x5678, 0x1234_5678][n / 2];
                assert_eq!(m.read(segment + 0x1F80_03FE, size), want);
                assert_eq!(m.read(segment + 0x1F80_0400, size), ones);
                assert_eq!(m.clock, before);
                let at = 0x1235 / n * n;
                let v = m.read(segment + 0x1FC0_1235, size);
                assert_eq!(v, little(&m.bios[at..at + n]));
                assert_eq!(m.clock - before, BIOS_LOAD);
            }
        }
        m.write(0xFFFE_0130, Size::Word, 0x1_E988);
        assert_eq!(m.read(0xFFFE_0130, Size::Word), 0x1_E988);
    }

    #[test]
    fn dma_writes_ram_while_the_cache_takes_the_cpus_stores() {
        let mut m = Machine::new(Vec::new(), Discs::new(Vec::new(), &[]), 0);
        m.write(0x1F80_1824, Size::Word, 1 << 29);
        m.write(0x1F80_1820, Size::Word, 1 << 29 | 1);
        m.write(0x1F80_1820, Size::Word, 0xFE00_0400);
        m.write(0x1F80_10F0, Size::Word, 8 << 4);
        m.write(0x1F80_1090, Size::Word, 0x1000);
        m.write(0x1F80_1094, Size::Word, 1 << 16 | 8);
        m.write(0x1F80_1098, Size::Word, 0x0100_0200);
        m.isolated = true;
        m.clock += 10_000;
        m.sync();
        assert!(m.ram[0x1000..0x1020].iter().all(|&b| b != 0));
    }

    #[test]
    fn a_dma_size_of_0_is_10000h() {
        for (bcr, words) in [
            (0x0001_0000, 0x1_0000),
            (0x0000_0001, 0x1_0000),
            (0x0000_0000, MAX_DMA_WORDS),
        ] {
            let mut m = Machine::new(Vec::new(), Discs::new(Vec::new(), &[]), 0);
            m.write(0x1F80_10F0, Size::Word, 8 << 8);
            m.write(0x1F80_10A0, Size::Word, 0);
            m.write(0x1F80_10A4, Size::Word, bcr);
            let before = m.clock;
            m.write(0x1F80_10A8, Size::Word, 0x0100_0201);
            let took = m.clock - before;
            assert!((words..words + 100).contains(&took), "{bcr:x}: {took}");
        }
    }

    #[test]
    fn a_dma_over_the_spu_interrupt_address_interrupts() {
        // Reads run 40h bytes ahead of the data.
        for (write, ahead) in [(true, 0), (false, 8)] {
            let mut m = Machine::new(Vec::new(), Discs::new(Vec::new(), &[]), 0);
            m.write(ATTR, Size::Half, if write { 0x20 } else { 0x30 });
            m.write(IRQA, Size::Half, 0x2001 + ahead);
            m.write(TSA, Size::Half, 0x2000);
            enable(&mut m);
            assert!(!spu_irq(&mut m), "not there yet");
            dma(&mut m, write);
            assert!(spu_irq(&mut m), "write: {write}");
            // Acknowledged, the next one comes too.
            enable(&mut m);
            m.write(TSA, Size::Half, 0x2000);
            assert!(!spu_irq(&mut m));
            dma(&mut m, write);
            assert!(spu_irq(&mut m), "write: {write}, again");
            // One that stays clear of the address doesn't.
            enable(&mut m);
            m.write(TSA, Size::Half, 0x2002 + ahead);
            dma(&mut m, write);
            assert!(!spu_irq(&mut m));
        }
    }

    #[test]
    fn the_spu_interrupts_ahead_of_a_dma_read() {
        // Setting the address reads 40h bytes on from it.
        for (irq, comes) in [
            (0x1FFF, false),
            (0x2000, true),
            (0x2008, true),
            (0x2009, false),
        ] {
            let mut m = Machine::new(Vec::new(), Discs::new(Vec::new(), &[]), 0);
            m.write(IRQA, Size::Half, irq);
            m.write(TSA, Size::Half, 0xF000);
            m.write(ATTR, Size::Half, 0x8070);
            assert!(!spu_irq(&mut m));
            m.write(TSA, Size::Half, 0x2000);
            assert_eq!(spu_irq(&mut m), comes, "{irq:x}");
            // It rests at the end, so only there does it come back.
            enable(&mut m);
            assert_eq!(spu_irq(&mut m), irq == 0x2008, "{irq:x}");
        }
    }

    #[test]
    fn the_spu_interrupts_while_its_transfer_address_is_the_interrupt_address() {
        let mut m = Machine::new(Vec::new(), Discs::new(Vec::new(), &[]), 0);
        m.write(IRQA, Size::Half, 0x2002);
        m.write(TSA, Size::Half, 0x2000);
        enable(&mut m);
        // Right after the data.
        dma(&mut m, true);
        assert!(spu_irq(&mut m));
        // It comes back until the address changes.
        enable(&mut m);
        assert!(spu_irq(&mut m));
        m.write(TSA, Size::Half, 0x3000);
        enable(&mut m);
        assert!(!spu_irq(&mut m));
        // Either address set to the other.
        m.write(IRQA, Size::Half, 0x3000);
        assert!(spu_irq(&mut m));
        m.write(IRQA, Size::Half, 0x4000);
        enable(&mut m);
        m.write(TSA, Size::Half, 0x4000);
        assert!(spu_irq(&mut m));
        // Turning the SPU off acknowledges.
        m.write(ATTR, Size::Half, 0x0040);
        assert_eq!(m.read(0x1F80_1DAE, Size::Half) & 0x40, 0);
    }
}
