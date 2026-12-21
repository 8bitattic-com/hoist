//! The RDP: its command registers, its command lists in RDRAM or DMEM,
//! and what it draws.
//!
//! A command list is taken as soon as its end is written. Drawing is a
//! software rasteriser ([`draw`]) with the RDP's texture memory and loads
//! ([`tex`]), its colour combiner, blender and depth buffer. It is not
//! bit-exact: edges are sampled at pixel centres rather than with the
//! RDP's coverage, the colour combiner and blender round differently,
//! and there is no anti-aliasing or dither.

mod draw;
mod tex;

pub use tex::Tile;

/// DP status bits.
pub mod status {
    /// Commands come from DMEM (the XBUS), not RDRAM.
    pub const XBUS: u32 = 1 << 0;
    pub const FREEZE: u32 = 1 << 1;
    pub const FLUSH: u32 = 1 << 2;
    pub const CBUF_READY: u32 = 1 << 7;
}

/// An image in RDRAM: the framebuffer, the depth buffer, or a texture to load.
#[derive(Debug, Clone, Copy, Default)]
pub struct Image {
    pub format: u32,
    /// 0 to 3: 4, 8, 16 or 32 bits a pixel.
    pub size: u32,
    pub width: u32,
    pub addr: u32,
}

/// What the commands have set up for drawing.
pub struct State {
    pub tmem: Vec<u8>,
    pub tiles: [Tile; 8],
    pub color: Image,
    pub texture: Image,
    pub z_addr: u32,
    /// The scissor box, in quarter pixels: left, top, right, bottom.
    pub scissor: [u32; 4],
    pub modes: u64,
    pub combine: u64,
    pub fill: u32,
    pub fog: [u8; 4],
    pub blend: [u8; 4],
    pub prim: [u8; 4],
    pub env: [u8; 4],
    pub prim_lod_frac: u8,
    pub prim_z: u16,
    pub prim_dz: u16,
    pub convert: [i32; 6],
}

impl Default for State {
    fn default() -> Self {
        State {
            tmem: vec![0; 0x1000],
            tiles: [Tile::default(); 8],
            color: Image::default(),
            texture: Image::default(),
            z_addr: 0,
            scissor: [0; 4],
            modes: 0,
            combine: 0,
            fill: 0,
            fog: [0; 4],
            blend: [0; 4],
            prim: [0; 4],
            env: [0; 4],
            prim_lod_frac: 0,
            prim_z: 0,
            prim_dz: 0,
            convert: [0; 6],
        }
    }
}

fn rgba(w: u64) -> [u8; 4] {
    (w as u32).to_be_bytes()
}

#[derive(Default)]
pub struct Dp {
    pub start: u32,
    pub end: u32,
    pub current: u32,
    pub status: u32,
    /// Commands taken so far, for tests.
    pub commands: u64,
    pub state: State,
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

    /// Write a register. Writing the end runs the commands up to it from
    /// `rdram` or `dmem`; returns whether they held a full sync.
    pub fn write(&mut self, reg: u32, v: u32, rdram: &mut [u8], dmem: &[u8]) -> bool {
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

    /// Run the commands from the current address to the end.
    fn run(&mut self, rdram: &mut [u8], dmem: &[u8]) -> bool {
        let mut sync = false;
        let mut words = [0u64; 22];
        while self.current < self.end {
            let first = self.word(self.current, rdram, dmem);
            let id = (first >> 56) as u32 & 0x3F;
            let n = command_words(id);
            if self.current + n * 8 > self.end {
                // The rest of the command isn't there yet.
                break;
            }
            for (i, w) in words.iter_mut().enumerate().take(n as usize) {
                *w = self.word(self.current + i as u32 * 8, rdram, dmem);
            }
            self.current += n * 8;
            self.commands += 1;
            if id == 0x29 {
                sync = true;
            }
            self.command(id, &words[..n as usize], rdram);
        }
        sync
    }

    fn command(&mut self, id: u32, w: &[u64], rdram: &mut [u8]) {
        let s = &mut self.state;
        let c = w[0];
        let f = |shift: u32, bits: u32| ((c >> shift) & ((1 << bits) - 1)) as u32;
        match id {
            0x08..=0x0F => s.triangle(w, rdram),
            0x24 | 0x25 => s.texture_rectangle(w, id == 0x25, rdram),
            0x2C => {
                for (i, k) in s.convert.iter_mut().enumerate() {
                    let v = f(45 - i as u32 * 9, 9);
                    *k = ((v << 23) as i32) >> 23;
                }
            }
            0x2D => s.scissor = [f(44, 12), f(32, 12), f(12, 12), f(0, 12)],
            0x2E => {
                s.prim_z = f(16, 16) as u16;
                s.prim_dz = f(0, 16) as u16;
            }
            0x2F => s.modes = c,
            0x30 => s.load_tlut(f(24, 3) as usize, f(44, 12), f(12, 12), rdram),
            0x32 | 0x35 => {
                let t = &mut s.tiles[f(24, 3) as usize];
                if id == 0x32 {
                    t.sl = f(44, 12);
                    t.tl = f(32, 12);
                    t.sh = f(12, 12);
                    t.th = f(0, 12);
                } else {
                    t.format = f(53, 3);
                    t.size = f(51, 2);
                    t.line = f(41, 9);
                    t.tmem = f(32, 9);
                    t.palette = f(20, 4);
                    t.ct = c >> 19 & 1 != 0;
                    t.mt = c >> 18 & 1 != 0;
                    t.mask_t = f(14, 4);
                    t.shift_t = f(10, 4);
                    t.cs = c >> 9 & 1 != 0;
                    t.ms = c >> 8 & 1 != 0;
                    t.mask_s = f(4, 4);
                    t.shift_s = f(0, 4);
                }
            }
            0x33 => s.load_block(
                f(24, 3) as usize,
                f(44, 12),
                f(32, 12),
                f(12, 12),
                f(0, 12),
                rdram,
            ),
            0x34 => s.load_tile(
                f(24, 3) as usize,
                [f(44, 12), f(32, 12), f(12, 12), f(0, 12)],
                rdram,
            ),
            0x36 => s.fill_rectangle([f(12, 12), f(0, 12), f(44, 12), f(32, 12)], rdram),
            0x37 => s.fill = c as u32,
            0x38 => s.fog = rgba(c),
            0x39 => s.blend = rgba(c),
            0x3A => {
                s.prim = rgba(c);
                s.prim_lod_frac = f(32, 8) as u8;
            }
            0x3B => s.env = rgba(c),
            0x3C => s.combine = c,
            0x3D | 0x3F => {
                let image = Image {
                    format: f(53, 3),
                    size: f(51, 2),
                    width: f(32, 10) + 1,
                    addr: f(0, 26),
                };
                if id == 0x3D {
                    s.texture = image;
                } else {
                    s.color = image;
                }
            }
            0x3E => s.z_addr = f(0, 26),
            // Syncs, keys, and no-ops.
            _ => {}
        }
    }
}
