//! The PlayStation's memory map and the hardware on it: RAM, the BIOS,
//! the interrupt controller, DMA, and the devices.
//!
//! Hardware is caught up lazily: [`Machine::sync`] runs every device up to
//! the clock, which happens when the CPU writes to I/O and when
//! [`Machine::due`], the next time any device needs a look, is reached. A
//! read before then runs only the device it shows.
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
use hoist_core::ram_code::Variants;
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
pub(crate) const RAM_LOAD: u64 = 4;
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
pub(crate) fn is_ram(addr: u32) -> bool {
    addr & 0x1F80_0000 == 0
}

/// Whether it is the scratchpad.
#[inline(always)]
pub(crate) fn is_scratch(addr: u32) -> bool {
    addr & 0x1FFF_FC00 == 0x1F80_0000
}

/// Read `mem`, a power of two bytes that repeat. An address is rounded down
/// to a whole halfword or word.
#[inline(always)]
pub(crate) fn load<const LEN: usize>(mem: &[u8; LEN], addr: u32, size: Size) -> u32 {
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
pub(crate) fn store<const LEN: usize>(mem: &mut [u8; LEN], addr: u32, size: Size, v: u32) {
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

/// What compiled code reaches itself comes first: a game's module has these
/// fields' places in it for every instruction, and near ones are shorter.
#[repr(C)]
pub struct Machine {
    /// The cycles compiled code has gone over its budget ([`crate::rec`]).
    pub over: i32,
    pub ram: Box<[u8; RAM_SIZE]>,
    pub code: CodeWatch,
    /// CPU cycles since power-on.
    pub clock: u64,
    /// Compiled code returns to the dispatcher once the clock is here.
    pub(crate) budget: u64,
    /// The program's versions of the code in RAM.
    pub(crate) variants: Variants,
    pub(crate) scratch: Box<[u8; SCRATCH_SIZE]>,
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
    /// No device does anything by itself before this clock.
    quiet_until: u64,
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
            over: 0,
            ram: vec![0; RAM_SIZE].try_into().expect("RAM's size"),
            code: CodeWatch::for_checked(),
            clock: 0,
            budget: 0,
            variants: Variants::new(&[]),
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
            quiet_until: 0,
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
        self.sync_sound(c);
        if self.sio.run(c) {
            self.raise(irq::SIO);
        }
        if self.mdec_waiting().is_some_and(|at| c >= at) {
            self.mdec_dma();
        }
        self.spu_dma();
    }

    /// Run the drive and the SPU up to `c` in turns, so each sample is made
    /// from the sound that has come by its time, and none that comes later.
    fn sync_sound(&mut self, c: u64) {
        loop {
            let at = self.cdrom.next_event().min(c);
            if self.spu.run(at, &mut self.cdrom.audio) {
                self.raise(irq::SPU);
            }
            if self.cdrom.run(at, &mut self.disc, &self.discs) {
                self.raise(irq::CDROM);
            }
            // While the drive waits for the host, so do the samples after.
            if at == c || self.cdrom.waiting {
                break;
            }
        }
    }

    /// Catch up what a read of the I/O register at `p` can show.
    fn sync_for(&mut self, p: u32) {
        let c = self.clock;
        if c >= self.quiet_until {
            self.sync();
            return;
        }
        match p {
            0x1F80_1040..=0x1F80_104F => {
                self.sio.run(c);
            }
            0x1F80_1C00..=0x1F80_1FFF => {
                self.spu.run(c, &mut self.cdrom.audio);
            }
            // A timer counts as it is read, and the GPU's and MDEC's status
            // are worked out from the clock. The rest changes only when a
            // device does something.
            _ => {}
        }
    }

    /// Whether DMA channel `ch` is started, and enabled in DPCR.
    fn dma_on(&self, ch: usize) -> bool {
        self.dma.chcr[ch] & (1 << 24) != 0 && self.dma.dpcr & (8 << (ch * 4)) != 0
    }

    /// When the macroblock DMA channel 1 waits for is decoded, if it waits.
    fn mdec_waiting(&self) -> Option<u64> {
        self.dma_on(1).then(|| self.mdec.out_pending()).flatten()
    }

    /// When the SPU will ask for the next block of its DMA, if that waits.
    fn spu_waiting(&self) -> Option<u64> {
        self.dma_on(4).then(|| self.spu.next_request()).flatten()
    }

    /// The next clock at which a device needs a look.
    pub fn due(&mut self) -> u64 {
        let at = self
            .gpu
            .next_event()
            .min(self.timers.next_event())
            .min(self.cdrom.next_event())
            .min(self.spu.next_event())
            .min(self.spu_waiting().unwrap_or(u64::MAX))
            .min(self.sio.next_event());
        let mdec = self.mdec_waiting().unwrap_or(u64::MAX);
        self.quiet_until = at.min(mdec);
        if mdec > self.clock { at.min(mdec) } else { at }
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
        self.quiet_until = 0;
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
        if is_ram(addr) {
            self.clock += RAM_LOAD;
            return load(&self.ram, addr, size);
        }
        if is_scratch(addr) {
            return load(&self.scratch, addr, size);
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
            self.sync_for(p);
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
                        let h = self.spu_read(p & !1) as u32;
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
        if self.isolated {
            return;
        }
        if is_ram(addr) {
            store(&mut self.ram, addr, size, v);
            self.code.written(addr);
            return;
        }
        if is_scratch(addr) {
            store(&mut self.scratch, addr, size, v);
            return;
        }
        if addr >= 0xFFFE_0000 {
            self.cache_control = v;
            return;
        }
        let p = addr & 0x1FFF_FFFF;
        if (0x1F80_1000..0x1F80_3000).contains(&p) {
            self.sync();
            self.quiet_until = 0;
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
                // Switched on, it asks for the DMA that waited for it.
                self.spu_dma();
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

    /// A register of the SPU, as it is by now.
    fn spu_read(&self, p: u32) -> u16 {
        if !self.cdrom.waiting {
            return self.spu.read(p);
        }
        // The samples since then wait for the drive's sound, which no
        // register shows: a copy goes on without it. The CPU stops soon.
        let mut ahead = self.spu.clone();
        ahead.run(self.clock, &mut Default::default());
        ahead.read(p)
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
                self.spu_read(p) as u32 | (self.spu_read(p + 2) as u32) << 16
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
        // The other bits of CHCR are never set (nugget's tests/spu/transfer).
        let v = match (ch, p & 0xF) {
            (0..6, 8) => v & 0x7177_0703,
            _ => v,
        };
        match (ch, p & 0xF) {
            (7, 0) => {
                self.dma.dpcr = v;
                self.mdec_dma();
                self.spu_dma();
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
            (4, 8) => {
                self.dma.chcr[4] = v;
                self.spu_dma();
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
                    self.spu.dma_write(w as u16);
                    self.spu.dma_write((w >> 16) as u16);
                }
                _ => {}
            }
        } else {
            let w = match ch {
                1 => self.mdec.read(self.clock),
                2 => self.gpu.read(),
                3 => self.cdrom.read_data_word(),
                4 => {
                    let lo = self.spu.dma_read() as u32;
                    lo | (self.spu.dma_read() as u32) << 16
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

    /// Run the SPU's DMA channel as far as the SPU asks for it.
    fn spu_dma(&mut self) {
        if self.dma_on(4) {
            self.paced_channel(4);
        }
    }

    /// Whether its device asks for DMA channel `ch`: the MDEC's in (0) and out
    /// (1), or the SPU's (4).
    fn device_asks(&self, ch: usize) -> bool {
        match ch {
            0 => self.mdec.dma_in_request(),
            1 => self.mdec.dma_out_request(self.clock),
            _ => self.spu.dma_request(),
        }
    }

    /// Run the MDEC's DMA channels as far as the MDEC asks for them. Sending
    /// it data makes output to receive, and receiving that makes room for
    /// the next macroblock.
    fn mdec_dma(&mut self) {
        while self.paced_channel(0) | self.paced_channel(1) {}
    }

    /// Run channel `ch` while its device asks for it, a block at a time:
    /// a sliced transfer (sync mode 1) waits part way when the device stops
    /// asking, with its progress in MADR and BCR; any other moves its words
    /// as one block. Returns whether it moved anything.
    fn paced_channel(&mut self, ch: usize) -> bool {
        if !self.dma_on(ch) {
            return false;
        }
        let chcr = self.dma.chcr[ch];
        // The trigger bit starts a transfer without the device asking.
        let mut forced = chcr & (1 << 28) != 0;
        if !forced && !self.device_asks(ch) {
            return false;
        }
        self.dma_log(ch);
        self.dma.chcr[ch] &= !(1 << 28);
        let sliced = (chcr >> 9) & 3 == 1;
        let chopped = chcr & (1 << 8) != 0;
        let from_ram = if ch == 4 { chcr & 1 != 0 } else { ch == 0 };
        let bcr = self.dma.bcr[ch];
        let size = whole(bcr & 0xFFFF);
        let mut left = if sliced { whole(bcr >> 16) } else { 1 };
        let step = dma_step(chcr);
        let mut addr = self.dma.madr[ch] & 0x1F_FFFC;
        let mut words = 0;
        while left > 0 && (forced || self.device_asks(ch)) {
            forced = false;
            if ch == 4 {
                self.spu_block(from_ram, addr, step, size);
            } else {
                for i in 0..size {
                    let at = addr.wrapping_add(step.wrapping_mul(i)) & 0x1F_FFFC;
                    self.dma_word(ch, from_ram, at);
                }
                words += size as u64;
            }
            addr = addr.wrapping_add(step.wrapping_mul(size)) & 0x1F_FFFC;
            left -= 1;
        }
        if sliced {
            self.dma.madr[ch] = addr;
            self.dma.bcr[ch] = (bcr & 0xFFFF) | (left & 0xFFFF) << 16;
        } else if chopped {
            (self.dma.madr[ch], self.dma.bcr[ch]) = (addr, 0);
        }
        // The CPU waits while DMA has the bus.
        self.clock += words;
        if left == 0 {
            self.dma_done(ch);
        }
        true
    }

    /// A block of the SPU's DMA, of `size` words. It takes four cycles a word
    /// and a little more, while the CPU waits, and the SPU's FIFO moves on
    /// after them.
    fn spu_block(&mut self, from_ram: bool, addr: u32, step: u32, size: u32) {
        self.clock += size as u64 * 33 / 8;
        self.sync_sound(self.clock);
        // A read strobe of one cycle is too short: each halfword comes when
        // the next one should, and the first is all ones.
        let short = !from_ram && self.memctrl[5] & 0x2F00_0000 == 0x2000_0000;
        let mut held = 0xFFFF;
        for i in 0..size {
            let at = addr.wrapping_add(step.wrapping_mul(i)) & 0x1F_FFFC;
            self.dma_word(4, from_ram, at);
            if short {
                let w = self.ram_word(at);
                self.dma_ram_write(at, w << 16 | held);
                held = w >> 16;
            }
        }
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
        samples(m, 4);
    }

    /// Let `count` samples pass, with a look at every event.
    fn samples(m: &mut Machine, count: u64) {
        let end = m.clock + count * crate::spu::CYCLES_PER_SAMPLE;
        while m.clock < end {
            m.clock = m.due().clamp(m.clock + 1, end);
            m.sync();
        }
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
            samples(&mut m, 4);
            enable(&mut m);
            assert!(!spu_irq(&mut m), "not there yet");
            dma(&mut m, write);
            assert!(spu_irq(&mut m), "write: {write}");
            // Acknowledged, the next one comes too.
            enable(&mut m);
            m.write(TSA, Size::Half, 0x2000);
            samples(&mut m, 4);
            assert!(!spu_irq(&mut m));
            dma(&mut m, write);
            assert!(spu_irq(&mut m), "write: {write}, again");
            // One that stays clear of the address doesn't.
            enable(&mut m);
            m.write(TSA, Size::Half, 0x3000 + ahead);
            dma(&mut m, write);
            assert!(!spu_irq(&mut m));
        }
    }

    #[test]
    fn a_dma_waits_for_the_spu_to_be_on() {
        let busy = |m: &mut Machine| {
            let on = m.read(0x1F80_10C8, Size::Word) & (1 << 24) != 0;
            (on, m.read(0x1F80_10C4, Size::Word) >> 16)
        };
        let start = |spu_on: bool, dma_on: bool| {
            let mut m = Machine::new(Vec::new(), Discs::new(Vec::new(), &[]), 0);
            m.ram[0x1_0000..0x1_0010].fill(0x5A);
            m.write(TSA, Size::Half, 0x2000);
            m.write(ATTR, Size::Half, (spu_on as u32) << 15 | 0x20);
            dma(&mut m, true);
            if !dma_on {
                // Started while its channel is off.
                m.write(0x1F80_10F0, Size::Word, 0);
                m.write(0x1F80_10C4, Size::Word, 1 << 16 | 4);
                m.write(0x1F80_10C8, Size::Word, 0x0100_0201);
            }
            m
        };
        let there = |m: &Machine| m.spu.ram[0x1_0000..0x1_0010] == [0x5A; 16];
        let mut m = start(false, true);
        m.clock += 100_000;
        m.sync();
        assert_eq!(busy(&mut m), (true, 1));
        assert!(!there(&m));
        m.write(ATTR, Size::Half, 0x8020);
        assert_eq!(busy(&mut m), (false, 0));
        samples(&mut m, 1);
        assert!(there(&m));
        // And one it is on for, for its channel.
        let mut m = start(true, false);
        assert_eq!(busy(&mut m), (true, 1));
        m.write(0x1F80_10F0, Size::Word, 8 << 16);
        assert_eq!(busy(&mut m), (false, 0));
        // One that is called off never comes.
        let mut m = start(false, true);
        m.write(0x1F80_10C8, Size::Word, 0);
        m.write(ATTR, Size::Half, 0x8020);
        samples(&mut m, 4);
        assert!(!there(&m));
    }

    #[test]
    fn a_transfer_takes_its_time() {
        // Four blocks of 40h bytes, to sound RAM and back.
        let mut m = Machine::new(Vec::new(), Discs::new(Vec::new(), &[]), 0);
        for (i, b) in m.ram[0x1_0000..0x1_0100].iter_mut().enumerate() {
            *b = i as u8;
        }
        m.write(TSA, Size::Half, 0x2000);
        for (mode, chcr, madr) in [(0x20, 0x201, 0x1_0000), (0x30, 0x200, 0x2_0000)] {
            m.write(ATTR, Size::Half, 0x8000);
            m.write(TSA, Size::Half, 0x2000);
            m.write(ATTR, Size::Half, 0x8000 | mode);
            samples(&mut m, 4);
            m.write(0x1F80_10F0, Size::Word, 8 << 16);
            m.write(0x1F80_10C0, Size::Word, madr);
            m.write(0x1F80_10C4, Size::Word, 4 << 16 | 16);
            let from = m.clock;
            m.write(0x1F80_10C8, Size::Word, 0x0100_0000 | chcr);
            // The first is taken at once, the rest wait for the FIFO.
            assert_eq!(m.dma.bcr[4], 3 << 16 | 16);
            while m.dma.chcr[4] & (1 << 24) != 0 {
                samples(&mut m, 1);
            }
            let took = m.clock - from;
            assert!((3 * 1024..5 * 1024).contains(&took), "{mode:x}: {took}");
            samples(&mut m, 4);
        }
        assert!(m.spu.ram[0x1_0000..0x1_0100] == m.ram[0x1_0000..0x1_0100]);
        assert!(m.ram[0x2_0000..0x2_0100] == m.ram[0x1_0000..0x1_0100]);
    }

    /// While the drive waits for the host, a sound register still shows what
    /// it does by now, and the sound is the same.
    #[test]
    fn a_sound_register_is_current_while_the_drive_waits() {
        const SECTORS: u32 = 40;
        let track = vec![0x11; SECTORS as usize * crate::disc::SECTOR];
        let play = |hosted: bool| {
            let on_disc: &[u8] = if hosted { &[] } else { &track };
            let discs = Discs::new(vec![audio_disc(SECTORS)], on_disc);
            let mut m = Machine::new(Vec::new(), discs, 0);
            // Voice 0's volume sweeps up, a step in every sample.
            m.write(0x1F80_1C00, Size::Half, 0x8000 | 11 << 2);
            m.write(0x1F80_1801, Size::Byte, 3);
            let (mut seen, mut waits) = (Vec::new(), 0);
            while m.clock < CLOCK_HZ / 5 {
                m.clock += 500;
                // An instruction that finds the drive waiting carries on.
                seen.push(m.read(0x1F80_1E00, Size::Half));
                m.clock += 1000;
                seen.push(m.read(0x1F80_1E00, Size::Half));
                while m.media_wait() {
                    waits += 1;
                    let d = m.disc.as_mut().unwrap();
                    let (at, count) = d.wanted().unwrap();
                    let bytes = |sector: u32| sector as usize * crate::disc::SECTOR;
                    d.supply(at, &track[bytes(at)..bytes(at + count)]);
                    m.sync();
                }
            }
            (seen, m.spu.take_samples(), waits)
        };
        let (want, sound, _) = play(false);
        let (seen, late, waits) = play(true);
        assert!(waits > 0);
        assert_eq!(seen, want);
        assert!(late == sound);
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
            samples(&mut m, 4);
            assert!(!spu_irq(&mut m));
            m.write(TSA, Size::Half, 0x2000);
            samples(&mut m, 4);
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
        m.write(ATTR, Size::Half, 0x8020);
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

    /// A disc that is one audio track of `sectors` sectors.
    fn audio_disc(sectors: u32) -> crate::disc::DiscInfo {
        crate::disc::DiscInfo {
            tracks: vec![crate::disc::Track {
                number: 1,
                audio: true,
                pregap: 0,
                start: 0,
            }],
            sectors,
            gaps: vec![],
            bad_q: vec![],
            files: vec![],
            licence: String::new(),
        }
    }

    /// The drive's sound starts with the first sample after its sector comes,
    /// whether the hardware is caught up often or after many sectors, and
    /// when the host supplies the sector late.
    #[test]
    fn a_sample_has_the_sound_that_came_before_it() {
        const SECTORS: u32 = 40;
        const END: u64 = CLOCK_HZ / 4;
        // Every sample of the disc its own, and none silent.
        let track: Vec<u8> = (0..SECTORS * 588)
            .flat_map(|i| ((i % 0x7000 + 0x400) * 0x1_0001).to_le_bytes())
            .collect();
        let play = |step: u64, hosted: bool| {
            let on_disc: &[u8] = if hosted { &[] } else { &track };
            let discs = Discs::new(vec![audio_disc(SECTORS)], on_disc);
            let mut m = Machine::new(Vec::new(), discs, 0);
            for (reg, v) in [
                (0xD80, 0x3FFF),
                (0xD82, 0x3FFF),
                (0xDB0, 0x7FFF),
                (0xDB2, 0x7FFF),
                (0xDAA, 0xC001),
            ] {
                m.write(0x1F80_1000 + reg, Size::Half, v);
            }
            m.write(0x1F80_1801, Size::Byte, 3);
            // When the first sector comes.
            let (mut first, mut came) = (0, false);
            while m.clock < END {
                came |= !m.cdrom.audio.is_empty();
                if !came {
                    first = m.cdrom.next_event();
                }
                m.clock = (m.clock + step).min(END);
                m.sync();
                while m.media_wait() {
                    let d = m.disc.as_mut().unwrap();
                    let (at, count) = d.wanted().unwrap();
                    let bytes = |sector: u32| sector as usize * crate::disc::SECTOR;
                    d.supply(at, &track[bytes(at)..bytes(at + count)]);
                    m.sync();
                }
            }
            (m.spu.take_samples(), first)
        };
        // Often enough to see each sector come.
        let (often, first) = play(100, false);
        let silent = often.iter().take_while(|&&v| v == 0.0).count() as u64 / 2;
        assert_eq!(silent, first / crate::spu::CYCLES_PER_SAMPLE);
        for (step, hosted) in [(5_000, false), (END, false), (100, true), (END, true)] {
            assert!(play(step, hosted).0 == often, "{step} {hosted}");
        }
    }

    /// Two consoles driven alike, as the dispatchers drive one. The second
    /// catches up every device for every read.
    struct Pair {
        m: [Machine; 2],
        budget: [u64; 2],
        /// Reads that caught up only what they show.
        quiet: u32,
        /// Sectors of sound that came.
        sectors: u32,
    }

    impl Pair {
        /// Let `cycles` pass, then read or write a register: a little after
        /// something is due, or on its own, as in one instruction, at times.
        fn access(&mut self, cycles: u64, addr: u32, size: Size, write: Option<u32>) -> u32 {
            let look = |m: &mut Machine, budget: &mut u64| {
                let mut came = 0;
                if m.clock >= *budget || m.replan {
                    m.replan = false;
                    let had = m.cdrom.audio.len();
                    m.sync();
                    came = (m.cdrom.audio.len() > had) as u32;
                    *budget = m.due();
                }
                came
            };
            let seen = [0, 1].map(|i| {
                let (m, budget) = (&mut self.m[i], &mut self.budget[i]);
                let until = m.clock + cycles;
                while m.clock < until {
                    // The last instruction of a run ends a little late.
                    m.clock = until.min(budget.saturating_add(m.clock % 7).max(m.clock + 1));
                    self.sectors += look(m, budget);
                }
                m.clock += if m.replan { 40 } else { cycles % 5 };
                if i == 0 {
                    let quiet = write.is_none() && m.clock + IO_LOAD < m.quiet_until;
                    self.quiet += quiet as u32;
                } else if write.is_none() {
                    m.clock += IO_LOAD;
                    m.sync();
                    m.clock -= IO_LOAD;
                    // So the read itself has nothing left to do.
                    m.quiet_until = u64::MAX;
                }
                let v = match write {
                    Some(v) => {
                        m.write(addr, size, v);
                        0
                    }
                    None => m.read(addr, size),
                };
                if i == 1 {
                    m.quiet_until = 0;
                }
                let seen = (v, m.clock, m.i_stat, m.replan);
                if !cycles.is_multiple_of(3) {
                    self.sectors += look(m, budget);
                }
                (seen, m.i_stat, *budget)
            });
            assert_eq!(seen[0], seen[1], "{addr:x} {write:x?}");
            seen[0].0.0
        }
    }

    /// A read shows the same whether every device is caught up for it or only
    /// what it shows, and leaves them the same.
    #[test]
    fn a_read_catches_up_what_it_shows() {
        let mut seed = 1u32;
        let mut random = move |n: u32| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) % n
        };
        let noise: Vec<u8> = (0..100 * 2352).map(|_| random(256) as u8).collect();
        let discs = || Discs::new(vec![audio_disc(100)], &noise);
        let mut p = Pair {
            m: [0; 2].map(|_| Machine::new(Vec::new(), discs(), 0)),
            budget: [0; 2],
            quiet: 0,
            sectors: 0,
        };
        let io = 0x1F80_1000;
        let (byte, half, word) = (Size::Byte, Size::Half, Size::Word);
        for (reg, v) in [
            (0xD80, 0x3FFF),
            (0xD82, 0x3FFF),
            (0xDB0, 0x7FFF),
            (0xDB2, 0x7FFF),
        ] {
            p.access(1, io + reg, half, Some(v));
        }
        for _ in 0..120_000 {
            let wait = [20, 200, 200, 3000][random(4) as usize];
            let wait = random(wait) as u64 * (random(4) != 0) as u64;
            if random(4) != 0 {
                let (reg, size) = match random(10) {
                    0 => (0x070, word),
                    1 | 2 => (0x100 + random(3) * 0x10 + random(3) * 4, word),
                    3 => (0x810 + random(2) * 4, word),
                    4 => (0x040 + random(2) * 4, byte),
                    5 => (0x800 + random(4), byte),
                    6 => (0x820 + random(2) * 4, word),
                    7 => (0x080 + random(32) * 4, word),
                    // Levels, and what has ended, is captured or interrupts.
                    8 => (0xC0C + random(24) * 0x10, half),
                    _ => ([0xD9C, 0xD9E, 0xDAE, 0xE00][random(4) as usize], half),
                };
                p.access(wait, io + reg, size, None);
                continue;
            }
            let mut write = |reg, size, v| p.access(v as u64 % 4, io + reg, size, Some(v));
            match random(15) {
                0 => write(0x104 + random(3) * 0x10, word, random(0x400)),
                1 => write(0x108 + random(3) * 0x10, word, random(20)),
                2 => write(0x100 + random(2) * 8, word, random(0x1_0000)),
                3 | 4 => write(0xC00 + random(0xC0) * 2, half, random(0x1_0000)),
                5 => write(0xD88 + random(4) * 2, half, random(0x1_0000)),
                6 => {
                    write(0xDA4, half, random(0x1_0000));
                    let irq = (random(8) == 0) as u32;
                    write(0xDAA, half, 0xC081 | irq << 6)
                }
                7 => write(0x04A, half, [0x1003, 0x1013, 0x1003, 0][random(4) as usize]),
                8 => write(0x040, byte, [1, 0x42, 0, 0][random(4) as usize]),
                // Seldom, for a sector to come before the next.
                9 if random(40) == 0 => {
                    write(0x800, byte, 0);
                    let command = [3, 3, 9, 2, 0xE, 1][random(6) as usize];
                    let params: &[u32] = match command {
                        2 => &[0, 2, 0],
                        // One speed: a change would take half of the test.
                        0xE => &[random(2) << 2],
                        _ => &[],
                    };
                    for &v in params {
                        write(0x802, byte, v);
                    }
                    write(0x801, byte, command)
                }
                9 | 10 => {
                    write(0x800, byte, 1);
                    write(0x802, byte, 0x1F);
                    write(0x803, byte, 0x1F)
                }
                11 => write(0x814, word, 0x0800_0000 | random(0x80)),
                12 => write(0x070, word, random(0x800)),
                13 => {
                    // Sound RAM, by hand and by DMA either way.
                    let mode = 1 + random(3);
                    write(0xDA6, half, random(0x1_0000));
                    for _ in 0..random(40) {
                        write(0xDA8, half, random(0x1_0000));
                    }
                    write(0xDAA, half, 0xC081 | mode << 4 | random(2) << 6);
                    write(0x0F0, word, 8 << 4 | 8 << 16);
                    write(0x0C0, word, random(0x1_0000) * 4);
                    write(0x0C4, word, (1 + random(16)) << 16 | 1 << random(5));
                    write(0x0C8, word, 0x0100_0200 | (mode == 2) as u32)
                }
                _ => {
                    // One-colour macroblocks, a word each, that DMA fetches.
                    write(0x0F0, word, 8 << 4 | 8 << 16);
                    write(0x824, word, 3 << 29);
                    write(0x820, word, 1 << 29 | 8);
                    for _ in 0..8 {
                        write(0x820, word, 0xFE00_0400 | random(0x200));
                    }
                    write(0x090, word, random(0x1_0000) * 4);
                    write(0x094, word, random(16) << 16 | 8);
                    write(0x098, word, 0x0100_0200);
                    // Now and then the CPU fetches some itself.
                    for _ in 0..random(3) * 20 {
                        p.access(random(100) as u64, io + 0x820, word, None);
                    }
                    0
                }
            };
        }
        for m in &mut p.m {
            m.sync();
        }
        let [m, all] = &p.m;
        let sound = |m: &Machine| {
            m.spu
                .samples
                .iter()
                .map(|s| s.to_bits())
                .collect::<Vec<_>>()
        };
        assert!(sound(m) == sound(all), "the sound differs");
        assert!(
            m.ram == all.ram && m.spu.ram == all.spu.ram,
            "memory differs"
        );
        assert!(
            p.quiet > 10_000 && p.sectors > 20,
            "{} {}",
            p.quiet,
            p.sectors
        );
        assert!(m.ram.iter().any(|&b| b != 0));
    }
}
