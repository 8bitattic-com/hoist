//! The RSP's memories, registers and DMA, and the RDP's command registers.
//!
//! The RSP doesn't run its code yet: a game that starts it waits for it.

/// What a status write asks of the MI's SP interrupt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Irq {
    None,
    Set,
    Clear,
}

pub struct Sp {
    pub dmem: Vec<u8>,
    pub imem: Vec<u8>,
    mem_addr: u32,
    dram_addr: u32,
    /// The last DMA's length register, as it reads after the transfer.
    len: u32,
    /// Halt, broke, single step, interrupt on break, and the 8 signals (bits 7 to 14).
    pub status: u32,
    semaphore: bool,
    pub pc: u32,
}

pub mod status {
    pub const HALT: u32 = 1 << 0;
    pub const BROKE: u32 = 1 << 1;
    pub const SSTEP: u32 = 1 << 5;
    pub const INTR_BREAK: u32 = 1 << 6;
}

impl Sp {
    pub fn new() -> Sp {
        Sp {
            dmem: vec![0; 0x1000],
            imem: vec![0; 0x1000],
            mem_addr: 0,
            dram_addr: 0,
            len: 0,
            status: status::HALT,
            semaphore: false,
            pc: 0,
        }
    }

    /// The memory at `addr` (in 0x04000000-0x04001FFF): DMEM, then IMEM.
    pub fn mem(&mut self, addr: u32) -> (&mut [u8], usize) {
        let a = (addr & 0xFFF) as usize;
        if addr & 0x1000 == 0 {
            (&mut self.dmem, a)
        } else {
            (&mut self.imem, a)
        }
    }

    pub fn read(&mut self, reg: u32) -> u32 {
        match reg {
            0x00 => self.mem_addr,
            0x04 => self.dram_addr,
            0x08 | 0x0C => self.len,
            0x10 => self.status,
            0x14 | 0x18 => 0,
            0x1C => {
                let s = self.semaphore as u32;
                self.semaphore = true;
                s
            }
            _ => 0,
        }
    }

    /// Write a register; DMA lengths move the bytes between RDRAM and the
    /// RSP's memory at once. Returns what to do with the SP interrupt.
    pub fn write(&mut self, reg: u32, v: u32, rdram: &mut [u8]) -> Irq {
        match reg {
            0x00 => self.mem_addr = v & 0x1FF8,
            0x04 => self.dram_addr = v & 0xFF_FFF8,
            0x08 => self.dma(v, rdram, true),
            0x0C => self.dma(v, rdram, false),
            0x10 => return self.write_status(v),
            0x1C => self.semaphore = false,
            _ => {}
        }
        Irq::None
    }

    fn write_status(&mut self, v: u32) -> Irq {
        let mut s = self.status;
        let pair = |s: &mut u32, clear: u32, set: u32, bit: u32| {
            if v & clear != 0 && v & set == 0 {
                *s &= !bit;
            }
            if v & set != 0 && v & clear == 0 {
                *s |= bit;
            }
        };
        pair(&mut s, 1 << 0, 1 << 1, status::HALT);
        if v & (1 << 2) != 0 {
            s &= !status::BROKE;
        }
        pair(&mut s, 1 << 5, 1 << 6, status::SSTEP);
        pair(&mut s, 1 << 7, 1 << 8, status::INTR_BREAK);
        for sig in 0..8 {
            pair(
                &mut s,
                1 << (9 + sig * 2),
                1 << (10 + sig * 2),
                1 << (7 + sig),
            );
        }
        self.status = s;
        match (v & (1 << 3) != 0, v & (1 << 4) != 0) {
            (true, false) => Irq::Clear,
            (false, true) => Irq::Set,
            _ => Irq::None,
        }
    }

    /// A DMA of `count` rows of `len` bytes, `skip` bytes apart in RDRAM.
    fn dma(&mut self, v: u32, rdram: &mut [u8], to_rsp: bool) {
        let len = ((v & 0xFFF) | 7) + 1;
        let count = (v >> 12 & 0xFF) + 1;
        let skip = v >> 20 & 0xFF8;
        let mut mem = self.mem_addr;
        let mut dram = self.dram_addr;
        for _ in 0..count {
            for i in (0..len).step_by(8) {
                let m = (mem & 0x1000 | (mem + i) & 0xFFF) as usize & 0x1FFF;
                let d = (dram + i) as usize & 0x7F_FFF8;
                let (sp, a) = if m & 0x1000 == 0 {
                    (&mut self.dmem, m & 0xFFF)
                } else {
                    (&mut self.imem, m & 0xFFF)
                };
                if to_rsp {
                    sp[a..a + 8].copy_from_slice(&rdram[d..d + 8]);
                } else {
                    rdram[d..d + 8].copy_from_slice(&sp[a..a + 8]);
                }
            }
            mem = mem & 0x1000 | (mem + len) & 0xFFF;
            dram = (dram + len + skip) & 0xFF_FFF8;
        }
        self.mem_addr = mem;
        self.dram_addr = dram;
        // Reads back as the last row's length, with a count of 0, done.
        self.len = 0xFF8 | (skip << 20);
    }
}

impl Default for Sp {
    fn default() -> Self {
        Sp::new()
    }
}

/// The RDP's command registers. Commands aren't drawn yet.
#[derive(Debug, Default)]
pub struct Dp {
    pub start: u32,
    pub end: u32,
    pub current: u32,
    pub status: u32,
}

impl Dp {
    pub fn read(&self, reg: u32) -> u32 {
        match reg {
            0x00 => self.start,
            0x04 => self.end,
            0x08 => self.current,
            // Ready for commands, with nothing pending.
            0x0C => self.status | 0x80,
            _ => 0,
        }
    }

    pub fn write(&mut self, reg: u32, v: u32) {
        match reg {
            0x00 => {
                self.start = v & 0xFF_FFF8;
                self.current = self.start;
            }
            0x04 => {
                // Everything up to the end is done at once.
                self.end = v & 0xFF_FFF8;
                self.current = self.end;
            }
            0x0C => {
                // Clear and set pairs: XBUS, freeze, flush.
                let mut s = self.status;
                for (bit, clear) in [(0, 0), (1, 2), (2, 4)] {
                    if v & (1 << clear) != 0 {
                        s &= !(1 << bit);
                    }
                    if v & (1 << (clear + 1)) != 0 {
                        s |= 1 << bit;
                    }
                }
                self.status = s;
            }
            _ => {}
        }
    }
}
