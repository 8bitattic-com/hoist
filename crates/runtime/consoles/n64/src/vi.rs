//! The video interface: its timing, its interrupt, and the picture it
//! shows from a framebuffer in RDRAM.
//!
//! The picture is the framebuffer's own pixels, as many as the horizontal
//! and vertical video ranges show at the scale registers' scale, without
//! the VI's filters (anti-aliasing, divot, dither filter) and without
//! moving an interlaced picture's fields apart.

use crate::cart::Region;

/// The VI's clock, which counts out lines.
pub const NTSC_HZ: u64 = 48_681_812;
pub const PAL_HZ: u64 = 49_656_530;

pub const CONTROL: usize = 0;
pub const ORIGIN: usize = 1;
pub const WIDTH: usize = 2;
pub const V_INTR: usize = 3;
pub const V_CURRENT: usize = 4;
pub const BURST: usize = 5;
pub const V_SYNC: usize = 6;
pub const H_SYNC: usize = 7;
pub const LEAP: usize = 8;
pub const H_VIDEO: usize = 9;
pub const V_VIDEO: usize = 10;
pub const V_BURST: usize = 11;
pub const X_SCALE: usize = 12;
pub const Y_SCALE: usize = 13;

/// Bits of each register that hold anything.
const MASKS: [u32; 14] = [
    0x0001_FBFF,
    0x00FF_FFFF,
    0x0000_0FFF,
    0x0000_03FF,
    0x0000_03FF,
    0x3FFF_FFFF,
    0x0000_03FF,
    0x001F_0FFF,
    0x0FFF_0FFF,
    0x03FF_03FF,
    0x03FF_03FF,
    0x03FF_03FF,
    0x0FFF_0FFF,
    0x0FFF_0FFF,
];

pub struct Vi {
    pub regs: [u32; 14],
    pub region: Region,
    /// The CPU clock the current field started at.
    field_start: u64,
    /// The field: odd fields of an interlaced picture start half a line later.
    field: u32,
    /// The picture, RGBA8888, and its size.
    pub pixels: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

impl Vi {
    pub fn new(region: Region) -> Vi {
        Vi {
            regs: [0; 14],
            region,
            field_start: 0,
            field: 0,
            pixels: vec![0; 320 * 240 * 4],
            width: 320,
            height: 240,
        }
    }

    fn hz(&self) -> u64 {
        match self.region {
            Region::Ntsc => NTSC_HZ,
            Region::Pal => PAL_HZ,
        }
    }

    /// Half-lines in a frame: `V_SYNC` once set, else the standard's.
    fn half_lines(&self) -> u32 {
        match self.regs[V_SYNC] {
            v if v >= 16 => v + 1,
            _ => match self.region {
                Region::Ntsc => 525,
                Region::Pal => 625,
            },
        }
    }

    /// Lines in a field.
    pub fn lines(&self) -> u32 {
        self.half_lines() / 2
    }

    /// CPU cycles a line takes.
    pub fn line_cycles(&self, cpu_hz: u64) -> u64 {
        let h = match self.regs[H_SYNC] & 0xFFF {
            v if v >= 64 => v as u64 + 1,
            _ => match self.region {
                Region::Ntsc => 3094,
                Region::Pal => 3178,
            },
        };
        h * cpu_hz / self.hz()
    }

    /// CPU cycles a field takes.
    pub fn field_cycles(&self, cpu_hz: u64) -> u64 {
        self.line_cycles(cpu_hz) * self.lines() as u64
    }

    /// The line the beam is on at `clock`.
    fn line(&self, clock: u64, cpu_hz: u64) -> u32 {
        (((clock - self.field_start) / self.line_cycles(cpu_hz)) as u32).min(self.lines() - 1)
    }

    /// `V_CURRENT` at `clock`: the half-line, with the field in bit 0 when interlaced.
    pub fn v_current(&self, clock: u64, cpu_hz: u64) -> u32 {
        (self.line(clock, cpu_hz) << 1) | (self.field & self.interlaced() as u32)
    }

    fn interlaced(&self) -> bool {
        self.regs[CONTROL] & (1 << 6) != 0
    }

    /// The clock of the next VI interrupt after `clock`, at the line `V_INTR` names.
    pub fn intr_due(&self, clock: u64, cpu_hz: u64) -> u64 {
        let target = (self.regs[V_INTR] >> 1).min(self.lines() - 1) as u64;
        let at = self.field_start + target * self.line_cycles(cpu_hz);
        if at > clock {
            at
        } else {
            self.field_due(cpu_hz) + target * self.line_cycles(cpu_hz)
        }
    }

    /// The clock the current field ends at.
    pub fn field_due(&self, cpu_hz: u64) -> u64 {
        self.field_start + self.field_cycles(cpu_hz)
    }

    /// Start the next field at `clock`.
    pub fn next_field(&mut self, clock: u64) {
        self.field_start = clock;
        self.field ^= 1;
    }

    pub fn write(&mut self, i: usize, v: u32) {
        self.regs[i] = v & MASKS[i];
    }

    /// Draw the picture from `rdram`: as many of the framebuffer's pixels
    /// and lines as the video ranges cover at the scale registers' scale.
    pub fn render(&mut self, rdram: &[u8]) {
        let depth = self.regs[CONTROL] & 3;
        let (h0, h1) = (self.regs[H_VIDEO] >> 16 & 0x3FF, self.regs[H_VIDEO] & 0x3FF);
        let (v0, v1) = (self.regs[V_VIDEO] >> 16 & 0x3FF, self.regs[V_VIDEO] & 0x3FF);
        let x_scale = self.regs[X_SCALE] & 0xFFF;
        let y_scale = self.regs[Y_SCALE] & 0xFFF;
        let stride = self.regs[WIDTH] as usize;
        if depth < 2 || h1 <= h0 || v1 <= v0 || x_scale == 0 || y_scale == 0 || stride == 0 {
            // Blank: keep the size, show black.
            for p in self.pixels.as_chunks_mut::<4>().0 {
                p.copy_from_slice(&[0, 0, 0, 0xFF]);
            }
            return;
        }
        // The vertical range counts half-lines.
        let w = ((h1 - h0) * x_scale / 1024).clamp(1, 1024);
        let h = ((v1 - v0) / 2 * y_scale / 1024).clamp(1, 1024);
        if (w, h) != (self.width, self.height) {
            self.width = w;
            self.height = h;
            self.pixels = vec![0; (w * h * 4) as usize];
        }
        let origin = self.regs[ORIGIN] as usize;
        let bytes = if depth == 3 { 4 } else { 2 };
        for y in 0..h as usize {
            for x in 0..w as usize {
                let a = (origin + (y * stride + x) * bytes) & 0x7F_FFFF & !(bytes - 1);
                let px = &mut self.pixels[(y * w as usize + x) * 4..][..4];
                let read = |o: usize| rdram.get(a + o).copied().unwrap_or(0);
                if bytes == 4 {
                    px.copy_from_slice(&[read(0), read(1), read(2), 0xFF]);
                } else {
                    let v = u16::from_be_bytes([read(0), read(1)]);
                    let c5 = |s: u32| {
                        let c = ((v >> s) & 31) as u8;
                        c << 3 | c >> 2
                    };
                    px.copy_from_slice(&[c5(11), c5(6), c5(1), 0xFF]);
                }
            }
        }
    }
}
