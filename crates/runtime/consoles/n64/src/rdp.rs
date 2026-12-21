//! The RDP: its command registers, and its command lists in RDRAM or DMEM.
//!
//! Commands aren't drawn yet: the RDP takes each list at once, and a full
//! sync raises its interrupt.

/// DP status bits.
pub mod status {
    /// Commands come from DMEM (the XBUS), not RDRAM.
    pub const XBUS: u32 = 1 << 0;
    pub const FREEZE: u32 = 1 << 1;
    pub const FLUSH: u32 = 1 << 2;
    pub const CBUF_READY: u32 = 1 << 7;
}

#[derive(Debug, Default)]
pub struct Dp {
    pub start: u32,
    pub end: u32,
    pub current: u32,
    pub status: u32,
    /// Commands taken so far, for tests.
    pub commands: u64,
}

/// A command's length in 64-bit words, by its number.
pub fn command_words(id: u32) -> u32 {
    match id {
        // Triangles: edges, then shade, texture and depth coefficients.
        0x08..=0x0F => {
            4 + if id & 4 != 0 { 8 } else { 0 }
                + if id & 2 != 0 { 8 } else { 0 }
                + if id & 1 != 0 { 2 } else { 0 }
        }
        // Texture rectangles.
        0x24 | 0x25 => 2,
        _ => 1,
    }
}

impl Dp {
    pub fn read(&self, reg: u32) -> u32 {
        match reg {
            0x00 => self.start,
            0x04 => self.end,
            0x08 => self.current,
            0x0C => self.status | status::CBUF_READY,
            _ => 0,
        }
    }

    /// Write a register. Writing the end takes the commands up to it from
    /// `rdram` or `dmem`; returns whether they held a full sync.
    pub fn write(&mut self, reg: u32, v: u32, rdram: &[u8], dmem: &[u8]) -> bool {
        match reg {
            0x00 => {
                self.start = v & 0xFF_FFF8;
                self.current = self.start;
            }
            0x04 => {
                self.end = v & 0xFF_FFF8;
                return self.run(rdram, dmem);
            }
            0x0C => {
                let mut s = self.status;
                for (bit, clear) in [(status::XBUS, 0), (status::FREEZE, 2), (status::FLUSH, 4)] {
                    if v & (1 << clear) != 0 {
                        s &= !bit;
                    }
                    if v & (1 << (clear + 1)) != 0 {
                        s |= bit;
                    }
                }
                self.status = s;
            }
            _ => {}
        }
        false
    }

    fn word(&self, at: u32, rdram: &[u8], dmem: &[u8]) -> u64 {
        let b = |i: u32| {
            if self.status & status::XBUS != 0 {
                dmem[((at + i) & 0xFFF) as usize]
            } else {
                rdram
                    .get(((at + i) & 0x7F_FFFF) as usize)
                    .copied()
                    .unwrap_or(0)
            }
        };
        (0..8).fold(0u64, |v, i| v << 8 | b(i) as u64)
    }

    /// Take the commands from the current address to the end.
    fn run(&mut self, rdram: &[u8], dmem: &[u8]) -> bool {
        let mut sync = false;
        while self.current < self.end {
            let w = self.word(self.current, rdram, dmem);
            let id = (w >> 56) as u32 & 0x3F;
            let len = command_words(id) * 8;
            if self.current + len > self.end {
                // The rest of the command isn't there yet.
                break;
            }
            if id == 0x29 {
                sync = true;
            }
            self.commands += 1;
            self.current += len;
        }
        sync
    }
}
