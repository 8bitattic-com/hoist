//! Texture memory (TMEM): the tiles that describe it, loading it from
//! RDRAM, and reading texels from it.
//!
//! TMEM is 4 KiB of 64-bit words. Odd lines of a texture are stored with
//! their 32-bit halves swapped, as the RDP reads them. A 32-bit texture
//! keeps its red and green in the low 2 KiB and blue and alpha at the same
//! place in the high 2 KiB; palettes (TLUTs) live in the high 2 KiB, each
//! entry four times.

use super::State;

/// A tile: how one texture sits in TMEM, and how coordinates wrap on it.
#[derive(Debug, Clone, Copy, Default)]
pub struct Tile {
    pub format: u32,
    pub size: u32,
    /// Bytes a line, in 64-bit words.
    pub line: u32,
    /// Where it starts, in 64-bit words.
    pub tmem: u32,
    pub palette: u32,
    pub ct: bool,
    pub mt: bool,
    pub mask_t: u32,
    pub shift_t: u32,
    pub cs: bool,
    pub ms: bool,
    pub mask_s: u32,
    pub shift_s: u32,
    /// The tile's bounds, in quarter texels.
    pub sl: u32,
    pub tl: u32,
    pub sh: u32,
    pub th: u32,
}

pub mod format {
    pub const CI: u32 = 2;
    pub const IA: u32 = 3;
    pub const I: u32 = 4;
}

fn rgba16(v: u16) -> [u8; 4] {
    let c = |s: u32| {
        let x = ((v >> s) & 31) as u8;
        x << 3 | x >> 2
    };
    [c(11), c(6), c(1), if v & 1 != 0 { 255 } else { 0 }]
}

fn ia16(v: u16) -> [u8; 4] {
    let i = (v >> 8) as u8;
    [i, i, i, v as u8]
}

/// Bytes a texel of size `size` takes, doubled (4-bit texels take one half).
fn half_bytes(size: u32) -> u32 {
    1 << size
}

impl State {
    fn rd8(rdram: &[u8], a: u32) -> u8 {
        rdram[(a & 0x7F_FFFF) as usize]
    }

    /// `LOAD_TLUT`: palette entries `sl` to `sh` (quarter texels) of the
    /// texture image, into TMEM at the tile, each four times.
    pub fn load_tlut(&mut self, tile: usize, sl: u32, sh: u32, rdram: &[u8]) {
        let t = self.tiles[tile];
        let (s0, s1) = (sl >> 2, sh >> 2);
        if s1 < s0 {
            return;
        }
        let src = self.texture.addr + s0 * 2;
        for i in 0..=(s1 - s0) {
            let hi = Self::rd8(rdram, src + i * 2);
            let lo = Self::rd8(rdram, src + i * 2 + 1);
            let at = (t.tmem * 8 + i * 8) as usize;
            for k in 0..4 {
                let a = (at + k * 2) & 0xFFF;
                self.tmem[a] = hi;
                self.tmem[(a + 1) & 0xFFF] = lo;
            }
        }
    }

    /// `LOAD_BLOCK`: texels `sl` to `sh` of line `tl`, as one run into
    /// TMEM, with `dxt` (1.11) telling which 64-bit words are odd lines.
    pub fn load_block(&mut self, tile: usize, sl: u32, tl: u32, sh: u32, dxt: u32, rdram: &[u8]) {
        let t = self.tiles[tile];
        let img = self.texture;
        if sh < sl {
            return;
        }
        let half = half_bytes(img.size);
        let texels = sh - sl + 1;
        let bytes = (texels * half).div_ceil(2);
        let words = bytes.div_ceil(8);
        let src = img.addr + ((tl * img.width + sl) * half) / 2;
        let base = t.tmem * 8;
        let mut acc = 0u32;
        for w in 0..words {
            let odd = (acc >> 11) & 1 != 0;
            let data: [u8; 8] = std::array::from_fn(|i| Self::rd8(rdram, src + w * 8 + i as u32));
            if img.size == 3 {
                // Two 32-bit texels: red and green low, blue and alpha high.
                let at = (base / 2 + w * 4) as usize ^ if odd { 2 } else { 0 };
                for k in 0..2 {
                    let a = (at + k * 2) & 0x7FF;
                    self.tmem[a] = data[k * 4];
                    self.tmem[a + 1] = data[k * 4 + 1];
                    self.tmem[a | 0x800] = data[k * 4 + 2];
                    self.tmem[(a + 1) | 0x800] = data[k * 4 + 3];
                }
            } else {
                let at = (base + w * 8) as usize;
                for (i, b) in data.iter().enumerate() {
                    let a = (at + (i ^ if odd { 4 } else { 0 })) & 0xFFF;
                    self.tmem[a] = *b;
                }
            }
            acc = acc.wrapping_add(dxt);
        }
    }

    /// `LOAD_TILE`: a rectangle of the texture image (bounds in quarter
    /// texels), a line at a time, into TMEM at the tile.
    pub fn load_tile(&mut self, tile: usize, bounds: [u32; 4], rdram: &[u8]) {
        let [sl, tl, sh, th] = bounds.map(|v| v >> 2);
        let t = &mut self.tiles[tile];
        t.sl = bounds[0];
        t.tl = bounds[1];
        t.sh = bounds[2];
        t.th = bounds[3];
        let t = *t;
        let img = self.texture;
        if sh < sl || th < tl {
            return;
        }
        let half = half_bytes(img.size);
        let line = t.line * 8;
        let row_bytes = ((sh - sl + 1) * half).div_ceil(2);
        for (row, y) in (tl..=th).enumerate() {
            let src = img.addr + ((y * img.width + sl) * half) / 2;
            let odd = row & 1 != 0;
            if img.size == 3 {
                for x in 0..=(sh - sl) {
                    let p: [u8; 4] =
                        std::array::from_fn(|i| Self::rd8(rdram, src + x * 4 + i as u32));
                    let at = ((t.tmem * 8 / 2 + row as u32 * line / 2 + x * 2) as usize)
                        ^ if odd { 2 } else { 0 };
                    let a = at & 0x7FF;
                    self.tmem[a] = p[0];
                    self.tmem[a + 1] = p[1];
                    self.tmem[a | 0x800] = p[2];
                    self.tmem[(a + 1) | 0x800] = p[3];
                }
            } else {
                let at = (t.tmem * 8 + row as u32 * line) as usize;
                for i in 0..row_bytes as usize {
                    let a = (at + (i ^ if odd { 4 } else { 0 })) & 0xFFF;
                    self.tmem[a] = Self::rd8(rdram, src + i as u32);
                }
            }
        }
    }

    fn tlut(&self, index: u32) -> [u8; 4] {
        let a = 0x800 | ((index as usize * 8) & 0x7FF);
        let v = u16::from_be_bytes([self.tmem[a], self.tmem[a + 1]]);
        // TLUT type: IA16 with bit 46, else RGBA16.
        if self.modes >> 46 & 1 != 0 {
            ia16(v)
        } else {
            rgba16(v)
        }
    }

    /// The texel at whole texel coordinates (`s`, `t`) of `tile`, as RGBA.
    pub fn texel(&self, tile: &Tile, s: u32, t: u32) -> [u8; 4] {
        let tlut = self.modes >> 47 & 1 != 0;
        let base = (tile.tmem * 8) as usize;
        let line = (tile.line * 8) as usize;
        let row = base + t as usize * line;
        let swap = if t & 1 != 0 { 4 } else { 0 };
        let byte = |off: usize| self.tmem[((row + off) ^ swap) & 0xFFF];
        match (tile.size, tile.format) {
            (3, _) => {
                // Split across the two halves.
                let a = ((base / 2 + t as usize * line / 2 + s as usize * 2) ^ (swap >> 1)) & 0x7FF;
                [
                    self.tmem[a],
                    self.tmem[a + 1],
                    self.tmem[a | 0x800],
                    self.tmem[(a + 1) | 0x800],
                ]
            }
            (2, f) => {
                let v = u16::from_be_bytes([byte(s as usize * 2), byte(s as usize * 2 + 1)]);
                match f {
                    format::IA | format::I => ia16(v),
                    _ if tlut => self.tlut((v >> 8) as u32),
                    _ => rgba16(v),
                }
            }
            (1, f) => {
                let v = byte(s as usize);
                if tlut || f == format::CI {
                    return self.tlut(v as u32);
                }
                match f {
                    format::IA => {
                        let i = v >> 4;
                        let a = v & 15;
                        [i * 17, i * 17, i * 17, a * 17]
                    }
                    _ => [v; 4],
                }
            }
            (0, f) => {
                let b = byte(s as usize / 2);
                let n = if s & 1 == 0 { b >> 4 } else { b & 15 };
                if tlut || f == format::CI {
                    return self.tlut(tile.palette << 4 | n as u32);
                }
                match f {
                    format::IA => {
                        let i = n >> 1;
                        let i = i << 5 | i << 2 | i >> 1;
                        [i, i, i, if n & 1 != 0 { 255 } else { 0 }]
                    }
                    _ => [n * 17; 4],
                }
            }
            _ => [0; 4],
        }
    }

    /// A texel of `tile` at texture coordinates (`s`, `t`) in s10.5, after
    /// the tile's shift, bounds, clamp, mirror and mask; filtered when the
    /// mode asks.
    pub fn sample(&self, tile: usize, s: i32, t: i32) -> [u8; 4] {
        let tl = &self.tiles[tile & 7];
        let s = shift(s, tl.shift_s) - ((tl.sl as i32) << 3);
        let t = shift(t, tl.shift_t) - ((tl.tl as i32) << 3);
        let bilinear = self.modes >> 45 & 1 != 0;
        let fetch = |si: i32, ti: i32| {
            let x = wrap(si, tl.sh as i32 - tl.sl as i32, tl.mask_s, tl.ms, tl.cs);
            let y = wrap(ti, tl.th as i32 - tl.tl as i32, tl.mask_t, tl.mt, tl.ct);
            self.texel(tl, x, y)
        };
        if !bilinear {
            return fetch(s >> 5, t >> 5);
        }
        // The RDP's three-point filter: the texel under the point and its
        // two neighbours on the side the fraction leans to.
        let (s0, t0) = (s >> 5, t >> 5);
        let (fs, ft) = (s & 31, t & 31);
        let a = fetch(s0, t0);
        let b = fetch(s0 + 1, t0);
        let c = fetch(s0, t0 + 1);
        let d = fetch(s0 + 1, t0 + 1);
        std::array::from_fn(|i| {
            let (a, b, c, d) = (a[i] as i32, b[i] as i32, c[i] as i32, d[i] as i32);
            let v = if fs + ft < 32 {
                a + (((b - a) * fs + (c - a) * ft + 16) >> 5)
            } else {
                d + (((c - d) * (32 - fs) + (b - d) * (32 - ft) + 16) >> 5)
            };
            v.clamp(0, 255) as u8
        })
    }
}

/// A coordinate after a tile's shift: right by 1 to 10, or left by 1 to 5 (11 to 15).
fn shift(v: i32, by: u32) -> i32 {
    match by {
        0 => v,
        1..=10 => v >> by,
        _ => v << (16 - by),
    }
}

/// A whole texel coordinate on a tile `span` quarter texels across:
/// clamped to it, then mirrored and masked.
fn wrap(v: i32, span: i32, mask: u32, mirror: bool, clamp: bool) -> u32 {
    let mut v = v;
    if clamp || mask == 0 {
        v = v.clamp(0, (span >> 2).max(0));
    }
    if mask == 0 {
        return v as u32;
    }
    let mask = mask.min(10);
    let mut u = v as u32;
    if mirror && (u >> mask) & 1 != 0 {
        u = !u;
    }
    u & ((1 << mask) - 1)
}
