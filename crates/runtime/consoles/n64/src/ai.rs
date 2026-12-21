//! The audio interface: two buffers of 16-bit stereo samples in RDRAM,
//! played at the rate `DACRATE` gives, and resampled to the module's rate.

/// The rate the module's audio comes out at.
pub const SAMPLE_RATE: u32 = 48_000;

#[derive(Debug, Clone, Copy, Default)]
struct Buffer {
    addr: u32,
    len: u32,
}

pub struct Ai {
    dram_addr: u32,
    /// The buffer playing, and the one queued after it.
    fifo: [Option<Buffer>; 2],
    pub dacrate: u32,
    pub bitrate: u32,
    pub enabled: bool,
    /// Where the playing buffer is, in its samples, as a fraction of the
    /// DAC's clock: one sample is `dacrate + 1` VI clocks.
    pos: u64,
    /// The DAC's last sample, held while nothing plays.
    last: [f32; 2],
    /// The output resampler: VI clocks into the current output sample.
    phase: u64,
    /// Output samples, interleaved.
    pub out: Vec<f32>,
    /// An interrupt is due: a buffer started.
    pub irq: bool,
}

impl Ai {
    pub fn new() -> Ai {
        Ai {
            dram_addr: 0,
            fifo: [None; 2],
            dacrate: 0,
            bitrate: 0,
            enabled: false,
            pos: 0,
            last: [0.0; 2],
            phase: 0,
            out: Vec::new(),
            irq: false,
        }
    }

    pub fn write(&mut self, reg: u32, v: u32) {
        match reg {
            0x00 => self.dram_addr = v & 0xFF_FFF8,
            0x04 => {
                let b = Buffer {
                    addr: self.dram_addr,
                    len: v & 0x3_FFF8,
                };
                if b.len == 0 {
                    return;
                }
                if self.fifo[0].is_none() {
                    self.fifo[0] = Some(b);
                    self.pos = 0;
                    self.irq = true;
                } else if self.fifo[1].is_none() {
                    self.fifo[1] = Some(b);
                }
            }
            0x08 => self.enabled = v & 1 != 0,
            // Writing the status clears the interrupt (the caller clears MI's bit).
            0x0C => {}
            0x10 => self.dacrate = v & 0x3FFF,
            0x14 => self.bitrate = v & 0xF,
            _ => {}
        }
    }

    pub fn read(&self, reg: u32) -> u32 {
        match reg {
            // The length left of the playing buffer.
            0x04 => self.fifo[0].map_or(0, |b| {
                let done = (self.pos / (self.dacrate as u64 + 1)) as u32 * 4;
                b.len.saturating_sub(done)
            }),
            0x0C => {
                let full = self.fifo[1].is_some() as u32;
                let busy = self.fifo[0].is_some() as u32;
                full << 31 | busy << 30 | (self.enabled as u32) << 25 | 0x0110_0000 | full
            }
            _ => 0,
        }
    }

    /// Play `vi_clocks` of the DAC's clock from `rdram`.
    pub fn run(&mut self, vi_clocks: u64, vi_hz: u64, rdram: &[u8]) {
        let period = self.dacrate as u64 + 1;
        let mut left = vi_clocks;
        while left > 0 {
            // The sample the DAC holds now.
            if let Some(b) = self.fifo[0].filter(|_| self.enabled && self.dacrate > 0) {
                let i = (self.pos / period) as u32 * 4;
                let a = (b.addr + i) as usize & 0x7F_FFFF;
                let s = |o: usize| {
                    i16::from_be_bytes([rdram[(a + o) & 0x7F_FFFF], rdram[(a + o + 1) & 0x7F_FFFF]])
                        as f32
                        / 32768.0
                };
                self.last = [s(0), s(2)];
            }
            // Up to the next output sample, or the next DAC sample.
            let to_out = (vi_hz - self.phase).div_ceil(SAMPLE_RATE as u64);
            let to_dac = match self.fifo[0] {
                Some(_) if self.enabled && self.dacrate > 0 => period - self.pos % period,
                _ => u64::MAX,
            };
            let step = to_out.min(to_dac).min(left);
            left -= step;
            self.phase += step * SAMPLE_RATE as u64;
            if self.phase >= vi_hz {
                self.phase -= vi_hz;
                self.out.extend_from_slice(&self.last);
            }
            if let Some(b) = self.fifo[0].filter(|_| to_dac != u64::MAX) {
                self.pos += step;
                if self.pos / period * 4 >= b.len as u64 {
                    // The next buffer starts, and says so.
                    self.fifo = [self.fifo[1], None];
                    self.pos = 0;
                    if self.fifo[0].is_some() {
                        self.irq = true;
                    }
                }
            }
        }
    }

    /// VI clocks until the playing buffer ends, if one plays.
    pub fn until_end(&self) -> Option<u64> {
        let b = self.fifo[0].filter(|_| self.enabled && self.dacrate > 0)?;
        let period = self.dacrate as u64 + 1;
        Some((b.len as u64 / 4 * period).saturating_sub(self.pos).max(1))
    }
}

impl Default for Ai {
    fn default() -> Self {
        Ai::new()
    }
}
