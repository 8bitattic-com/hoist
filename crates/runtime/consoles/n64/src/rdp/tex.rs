//! Texture memory (TMEM): the tiles that describe it, loading it from
//! RDRAM, and reading texels from it.
//!
//! TMEM is 4 KiB of 64-bit words. Odd lines of a texture are stored with
//! their 32-bit halves swapped, as the RDP reads them. A 32-bit texture
//! keeps its red and green in the low 2 KiB, two bytes a texel with the
//! tile's addresses and line, and blue and alpha at the same place in the
//! high 2 KiB; palettes (TLUTs) live in the high 2 KiB, each
//! entry four times.

use super::shared::Ram;
use super::{State, Tmem};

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
    fn rd8(rdram: Ram<'_>, a: u32) -> u8 {
        rdram.get((a & 0x7F_FFFF) as usize).map_or(0, |[b]| b)
    }

    /// `LOAD_TLUT`: palette entries `sl` to `sh` (quarter texels) of the
    /// texture image, into TMEM at the tile, each four times.
    pub fn load_tlut(&mut self, tile: usize, sl: u32, sh: u32, rdram: Ram<'_>) {
        self.palette_ia = None;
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
    pub fn load_block(&mut self, tile: usize, sl: u32, tl: u32, sh: u32, dxt: u32, rdram: Ram<'_>) {
        let t = self.tiles[tile];
        let img = self.texture;
        if sh < sl {
            return;
        }
        // What it writes may be a palette.
        self.palette_ia = None;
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
                let at = (base + w * 4) as usize ^ if odd { 4 } else { 0 };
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
    pub fn load_tile(&mut self, tile: usize, bounds: [u32; 4], rdram: Ram<'_>) {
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
        self.palette_ia = None;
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
                    let at = ((t.tmem * 8 + row as u32 * line + x * 2) as usize)
                        ^ if odd { 4 } else { 0 };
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

    /// How sampling reads `tile` under the current modes, decided once
    /// for a primitive.
    pub(super) fn sampler(&self, tile: usize) -> Sampler {
        let tl = &self.tiles[tile & 7];
        let tlut = self.modes >> 47 & 1 != 0;
        let kind = match (tl.size, tl.format) {
            (3, _) => Kind::Rgba32,
            (2, format::IA | format::I) => Kind::Ia16,
            (2, _) if tlut => Kind::Tlut16,
            (2, _) => Kind::Rgba16,
            (1, f) if tlut || f == format::CI => Kind::Tlut8,
            (1, format::IA) => Kind::Ia8,
            (1, _) => Kind::I8,
            (_, f) if tlut || f == format::CI => Kind::Tlut4,
            (_, format::IA) => Kind::Ia4,
            _ => Kind::I4,
        };
        let axis = |span: i32, mask: u32, mirror: bool, clamp: bool| Axis {
            clamp: clamp || mask == 0,
            max: (span >> 2).max(0),
            mask: mask.min(10),
            mirror,
        };
        let s = axis(tl.sh as i32 - tl.sl as i32, tl.mask_s, tl.ms, tl.cs);
        let t = axis(tl.th as i32 - tl.tl as i32, tl.mask_t, tl.mt, tl.ct);
        Sampler {
            kind,
            base: (tl.tmem * 8) as usize,
            line: (tl.line * 8) as usize,
            palette: tl.palette,
            shift_s: tl.shift_s,
            shift_t: tl.shift_t,
            sl: (tl.sl as i32) << 3,
            tl: (tl.tl as i32) << 3,
            s,
            t,
            bilinear: self.modes >> 45 & 1 != 0,
        }
    }

    /// Decode the palette in TMEM's high half as the modes read it
    /// (IA16 or RGBA16), unless it already is.
    pub(super) fn decode_palette(&mut self) {
        let ia = self.modes >> 46 & 1 != 0;
        if self.palette_ia == Some(ia) {
            return;
        }
        for (i, p) in self.palette.iter_mut().enumerate() {
            let a = 0x800 | (i * 8);
            let v = u16::from_be_bytes([self.tmem[a], self.tmem[a + 1]]);
            *p = if ia { ia16(v) } else { rgba16(v) };
        }
        self.palette_ia = Some(ia);
    }

    /// A texel of `tile` at texture coordinates (`s`, `t`) in s10.5, after
    /// the tile's shift, bounds, clamp, mirror and mask; filtered when the
    /// mode asks.
    pub fn sample(&mut self, tile: usize, s: i32, t: i32) -> [u8; 4] {
        self.decode_palette();
        self.sampler(tile).sample(&self.tmem, &self.palette, s, t)
    }
}

/// The palette decoded to RGBA, by index ([`State::decode_palette`]).
pub type Palette = [[u8; 4]; 256];

/// How a tile's texels are stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Rgba32,
    Rgba16,
    Ia16,
    /// 16-bit texels whose top byte indexes the palette.
    Tlut16,
    Tlut8,
    Ia8,
    I8,
    Tlut4,
    Ia4,
    I4,
}

/// The [`Kind`] numbered `k` ([`Sampler::sample`]).
#[inline(always)]
const fn kind(k: u8) -> Kind {
    match k {
        0 => Kind::Rgba32,
        1 => Kind::Rgba16,
        2 => Kind::Ia16,
        3 => Kind::Tlut16,
        4 => Kind::Tlut8,
        5 => Kind::Ia8,
        6 => Kind::I8,
        7 => Kind::Tlut4,
        8 => Kind::Ia4,
        _ => Kind::I4,
    }
}

/// One axis of a tile: clamped to `0..=max`, then mirrored and masked to
/// `mask` bits (none when 0).
#[derive(Debug, Clone, Copy)]
struct Axis {
    clamp: bool,
    max: i32,
    mask: u32,
    mirror: bool,
}

impl Axis {
    /// A whole texel coordinate on the tile.
    #[inline(always)]
    fn wrap(&self, v: i32) -> u32 {
        let v = if self.clamp { v.clamp(0, self.max) } else { v };
        if self.mask == 0 {
            return v as u32;
        }
        let mut u = v as u32;
        if self.mirror && (u >> self.mask) & 1 != 0 {
            u = !u;
        }
        u & ((1 << self.mask) - 1)
    }
}

/// A tile as sampling reads it ([`State::sampler`]).
#[derive(Debug, Clone, Copy)]
pub(super) struct Sampler {
    kind: Kind,
    base: usize,
    line: usize,
    palette: u32,
    shift_s: u32,
    shift_t: u32,
    /// The tile's top-left corner, in s10.5.
    sl: i32,
    tl: i32,
    s: Axis,
    t: Axis,
    bilinear: bool,
}

impl Sampler {
    /// Whether the tile's texels index the palette.
    pub(super) fn uses_palette(&self) -> bool {
        matches!(self.kind, Kind::Tlut16 | Kind::Tlut8 | Kind::Tlut4)
    }

    /// The texel at whole texel coordinates (`s`, `t`), as RGBA, for a
    /// tile of kind `K` (a [`Kind`] as a number, so each kind's sampling
    /// is compiled for it alone).
    #[inline(always)]
    fn texel<const K: u8>(&self, tmem: &Tmem, pal: &Palette, s: u32, t: u32) -> [u8; 4] {
        let row = self.base + t as usize * self.line;
        let swap = if t & 1 != 0 { 4 } else { 0 };
        let byte = |off: usize| tmem[((row + off) ^ swap) & 0xFFF];
        let half = |off: usize| u16::from_be_bytes([byte(off), byte(off + 1)]);
        match kind(K) {
            Kind::Rgba32 => {
                // Split across the two halves.
                let a = ((row + s as usize * 2) ^ swap) & 0x7FF;
                [tmem[a], tmem[a + 1], tmem[a | 0x800], tmem[(a + 1) | 0x800]]
            }
            Kind::Rgba16 => rgba16(half(s as usize * 2)),
            Kind::Ia16 => ia16(half(s as usize * 2)),
            Kind::Tlut16 => pal[(half(s as usize * 2) >> 8) as usize],
            Kind::Tlut8 => pal[byte(s as usize) as usize],
            Kind::Ia8 => {
                let v = byte(s as usize);
                let (i, a) = (v >> 4, v & 15);
                [i * 17, i * 17, i * 17, a * 17]
            }
            Kind::I8 => [byte(s as usize); 4],
            Kind::Tlut4 | Kind::Ia4 | Kind::I4 => {
                let b = byte(s as usize / 2);
                let n = if s & 1 == 0 { b >> 4 } else { b & 15 };
                match kind(K) {
                    Kind::Tlut4 => pal[((self.palette << 4) as usize | n as usize) & 0xFF],
                    Kind::Ia4 => {
                        let i = n >> 1;
                        let i = i << 5 | i << 2 | i >> 1;
                        [i, i, i, if n & 1 != 0 { 255 } else { 0 }]
                    }
                    _ => [n * 17; 4],
                }
            }
        }
    }

    /// The texel at (`s`, `t`) in s10.5: see [`State::sample`].
    #[inline]
    pub(super) fn sample(&self, tmem: &Tmem, pal: &Palette, s: i32, t: i32) -> [u8; 4] {
        match self.kind {
            Kind::Rgba32 => self.sample_k::<0>(tmem, pal, s, t),
            Kind::Rgba16 => self.sample_k::<1>(tmem, pal, s, t),
            Kind::Ia16 => self.sample_k::<2>(tmem, pal, s, t),
            Kind::Tlut16 => self.sample_k::<3>(tmem, pal, s, t),
            Kind::Tlut8 => self.sample_k::<4>(tmem, pal, s, t),
            Kind::Ia8 => self.sample_k::<5>(tmem, pal, s, t),
            Kind::I8 => self.sample_k::<6>(tmem, pal, s, t),
            Kind::Tlut4 => self.sample_k::<7>(tmem, pal, s, t),
            Kind::Ia4 => self.sample_k::<8>(tmem, pal, s, t),
            Kind::I4 => self.sample_k::<9>(tmem, pal, s, t),
        }
    }

    #[inline(never)]
    fn sample_k<const K: u8>(&self, tmem: &Tmem, pal: &Palette, s: i32, t: i32) -> [u8; 4] {
        let s = shift(s, self.shift_s) - self.sl;
        let t = shift(t, self.shift_t) - self.tl;
        if !self.bilinear {
            return self.texel::<K>(tmem, pal, self.s.wrap(s >> 5), self.t.wrap(t >> 5));
        }
        // The RDP's three-point filter: the texel under the point and its
        // two neighbours on the side the fraction leans to.
        let (s0, t0) = (s >> 5, t >> 5);
        let (fs, ft) = (s & 31, t & 31);
        let (x0, x1) = (self.s.wrap(s0), self.s.wrap(s0 + 1));
        let (y0, y1) = (self.t.wrap(t0), self.t.wrap(t0 + 1));
        let b = self.texel::<K>(tmem, pal, x1, y0);
        let c = self.texel::<K>(tmem, pal, x0, y1);
        if fs + ft < 32 {
            let a = self.texel::<K>(tmem, pal, x0, y0);
            filter(a, b, c, fs, ft)
        } else {
            let d = self.texel::<K>(tmem, pal, x1, y1);
            filter(d, c, b, 32 - fs, 32 - ft)
        }
    }
}

/// `base` moved towards `p` and `q` by `wp` and `wq` 32nds, a channel at a
/// time, clamped to a byte.
#[inline(always)]
fn filter(base: [u8; 4], p: [u8; 4], q: [u8; 4], wp: i32, wq: i32) -> [u8; 4] {
    std::array::from_fn(|i| {
        let (b, p, q) = (base[i] as i32, p[i] as i32, q[i] as i32);
        (b + (((p - b) * wp + (q - b) * wq + 16) >> 5)).clamp(0, 255) as u8
    })
}

/// A coordinate after a tile's shift: right by 1 to 10, or left by 1 to 5 (11 to 15).
#[inline(always)]
fn shift(v: i32, by: u32) -> i32 {
    match by {
        0 => v,
        1..=10 => v >> by,
        _ => v << (16 - by),
    }
}
