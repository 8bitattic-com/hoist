//! Texture memory (TMEM): the tiles that describe it, loading it from
//! RDRAM, and reading texels from it.
//!
//! TMEM is 4 KiB of 64-bit words. Odd lines of a texture are stored with
//! their 32-bit halves swapped, as the RDP reads them. A 32-bit texture
//! keeps its red and green in the low 2 KiB, two bytes a texel with the
//! tile's addresses and line, and blue and alpha at the same place in the
//! high 2 KiB; palettes (TLUTs) live in the high 2 KiB, each
//! entry four times.

use super::eight::Eight;
use super::shared::Ram;
use super::{Image, State, Tmem};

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
    pub const RGBA: u32 = 0;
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

/// The palette entries a `LOAD_TLUT` reads from a texture image.
pub(super) struct TlutRun {
    /// The first one's address.
    pub start: u32,
    pub entries: u32,
    /// Bytes from one to the next in RDRAM: past 16-bit texels, the RDP
    /// takes one entry of every 64 bits.
    pub step: u32,
    /// Bytes from one to the next in TMEM, in a tile of 16-bit texels.
    gap: u32,
}

impl TlutRun {
    /// `None` when nothing is loaded. More than one line, or 4-bit texels,
    /// hang the RDP: here the first line is loaded, or nothing.
    pub fn new(image: &Image, bounds: [u32; 4]) -> Option<TlutRun> {
        let [sl, tl, sh, th] = bounds.map(|v| v >> 2);
        let (texels, step, gap) = match image.size {
            1 => (8, 8, 64),
            2 => (1, 2, 32),
            3 => (2, 8, 16),
            _ => return None,
        };
        (sl <= sh && tl <= th).then(|| TlutRun {
            start: image.addr + (((tl * image.width + sl) << image.size) >> 1),
            entries: (sh - sl + 1).div_ceil(texels),
            step,
            gap,
        })
    }
}

impl State {
    fn rd8(rdram: Ram<'_>, a: u32) -> u8 {
        rdram.get((a & 0x7F_FFFF) as usize).map_or(0, |[b]| b)
    }

    /// Eight bytes at `a`.
    #[inline(always)]
    fn rd64(rdram: Ram<'_>, a: u32) -> [u8; 8] {
        rdram
            .get((a & 0x7F_FFFF) as usize)
            .unwrap_or_else(|| std::array::from_fn(|i| Self::rd8(rdram, a + i as u32)))
    }

    /// Write a 64-bit word of TMEM at `at`, its halves swapped on an odd line.
    #[inline(always)]
    fn put_word(&mut self, at: usize, word: [u8; 8], odd: bool) {
        let [a, b, c, d, e, f, g, h] = word;
        let word = if odd { [e, f, g, h, a, b, c, d] } else { word };
        self.tmem[at & 0xFF8..][..8].copy_from_slice(&word);
    }

    /// `LOAD_TLUT`: palette entries from the texture image (bounds in quarter
    /// texels, of one line), into TMEM from the tile on, each four times.
    pub fn load_tlut(&mut self, tile: usize, bounds: [u32; 4], rdram: Ram<'_>) {
        let t = &mut self.tiles[tile];
        [t.sl, t.tl, t.sh, t.th] = bounds;
        let t = *t;
        let Some(run) = TlutRun::new(&self.texture, bounds) else {
            return;
        };
        self.palette_ia = None;
        // Entries follow each other only in a tile of 4-bit texels.
        let gap = run.gap >> 2u32.saturating_sub(t.size);
        for i in 0..run.entries {
            let src = run.start + i * run.step;
            let entry = [Self::rd8(rdram, src), Self::rd8(rdram, src + 1)];
            let at = (t.tmem * 8 + i * gap) as usize & 0xFF8;
            for k in (0..8).step_by(2) {
                // A 32-bit tile's words are split between TMEM's halves.
                let a = if t.size == 3 && t.format == format::RGBA {
                    (at & 0x7F8) | (k & 2) | (k & 4) << 9
                } else {
                    at | k
                };
                self.tmem[a..a + 2].copy_from_slice(&entry);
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
            let data = Self::rd64(rdram, src + w * 8);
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
                self.put_word((base + w * 8) as usize, data, odd);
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
                let words = row_bytes / 8;
                for w in 0..words {
                    let data = Self::rd64(rdram, src + w * 8);
                    self.put_word(at + w as usize * 8, data, odd);
                }
                for i in words as usize * 8..row_bytes as usize {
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
        let axis = |[lo, hi]: [u32; 2], shift: u32, mask: u32, mirror: bool, clamp: bool| Axis {
            shift,
            start: (lo << 3) as i32,
            clamp: clamp || mask == 0,
            end: hi as i32,
            max: ((hi >> 2) as i32 - (lo >> 2) as i32) & 0x3FF,
            mask: mask.min(10),
            mirror,
        };
        let s = axis([tl.sl, tl.sh], tl.shift_s, tl.mask_s, tl.ms, tl.cs);
        let t = axis([tl.tl, tl.th], tl.shift_t, tl.mask_t, tl.mt, tl.ct);
        Sampler {
            kind,
            base: (tl.tmem * 8) as usize,
            line: (tl.line * 8) as usize,
            palette: tl.palette,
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

/// One axis of a tile: a coordinate is shifted, taken from the tile's
/// start, clamped, then mirrored and masked to `mask` bits (none when 0).
#[derive(Debug, Clone, Copy)]
struct Axis {
    shift: u32,
    /// The tile's first texel, in s10.5.
    start: i32,
    clamp: bool,
    /// The tile's last texel, in quarter texels: a coordinate from there on
    /// clamps to `max`, whole texels from the start. The tile's end may be
    /// before its start, and `max` is then a long way on.
    end: i32,
    max: i32,
    mask: u32,
    mirror: bool,
}

impl Axis {
    /// Where the coordinate `v`, in s10.5, falls from the tile's start, once
    /// clamped: whole texels, and 32nds of one.
    #[inline(always)]
    fn place(&self, v: i32) -> (i32, i32) {
        let v = shift(v, self.shift);
        let from = v - self.start;
        if self.clamp {
            if v >> 3 >= self.end {
                return (self.max, 0);
            }
            if from < 0 {
                return (0, 0);
            }
        }
        (from >> 5, from & 31)
    }

    /// [`Axis::place`] for eight pixels.
    #[inline(always)]
    fn place_eight(&self, v: Eight) -> (Eight, Eight) {
        let v = match self.shift {
            0..=10 => v.sign(16) >> self.shift,
            by => (v << (16 - by)).sign(16),
        };
        let from = v - self.start;
        let (whole, part) = (from >> 5, from & 31);
        if !self.clamp {
            return (whole, part);
        }
        let past = !(v >> 3).less(Eight::splat(self.end));
        let before = from.less(Eight::splat(0));
        let held = past & self.max;
        let outside = past | before;
        (outside.pick(held, whole), part & !outside)
    }

    /// [`Axis::wrap`] for eight pixels.
    #[inline(always)]
    fn wrap_eight(&self, v: Eight) -> Eight {
        if self.mask == 0 {
            return v & 0x1FFF;
        }
        let v = if self.mirror {
            v ^ v.has(1 << self.mask)
        } else {
            v
        };
        v & ((1 << self.mask) - 1)
    }

    /// Whole texels from the tile's start, as a texel of the tile.
    #[inline(always)]
    fn wrap(&self, v: i32) -> u32 {
        if self.mask == 0 {
            // No more reaches an address in TMEM.
            return v as u32 & 0x1FFF;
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

    /// Which texel is at `s`, before wrapping, and which line at `t`, for
    /// copy mode, which neither clamps nor filters.
    fn copied_from(&self, s: i32, t: i32) -> (i32, u32) {
        let at = |a: &Axis, v: i32| (shift(v, a.shift) - a.start) >> 5;
        (at(&self.s, s), self.t.wrap(at(&self.t, t)))
    }

    /// The 16 bits of the texel at whole texel coordinates, as a texture of
    /// 16-bit texels or a palette holds them. `None` for other textures.
    fn raw16(&self, tmem: &Tmem, s: u32, t: u32) -> Option<u16> {
        let row = self.base + t as usize * self.line;
        let swap = if t & 1 != 0 { 4 } else { 0 };
        let byte = |off: usize| tmem[((row + off) ^ swap) & 0xFFF];
        let s = s as usize;
        let entry = |i: usize| u16::from_be_bytes([tmem[0x800 | (i * 8)], tmem[0x801 | (i * 8)]]);
        match self.kind {
            Kind::Rgba16 | Kind::Ia16 => Some(u16::from_be_bytes([byte(s * 2), byte(s * 2 + 1)])),
            Kind::Tlut16 => Some(entry(byte(s * 2) as usize)),
            Kind::Tlut8 => Some(entry(byte(s) as usize)),
            Kind::Tlut4 => {
                let n = (byte(s / 2) >> if s & 1 == 0 { 4 } else { 0 }) & 15;
                Some(entry(((self.palette << 4) as usize | n as usize) & 0xFF))
            }
            _ => None,
        }
    }

    /// The eight bytes copy mode takes from (`s`, `t`) in s10.5 on, as four
    /// 16-bit pixels: `bytes` if they go to an 8-bit image.
    pub(super) fn copied(&self, tmem: &Tmem, s: i32, t: i32, bytes: bool) -> [u16; 4] {
        let (s, t) = self.copied_from(s, t);
        let row = self.base + t as usize * self.line;
        let swap = if t & 1 != 0 { 4 } else { 0 };
        // Red and green are in the lower half of 32-bit texels' memory.
        let mask = if self.kind == Kind::Rgba32 {
            0x7FF
        } else {
            0xFFF
        };
        let byte = |off: usize| tmem[((row + off) ^ swap) & mask];
        let texels: [u32; 4] = std::array::from_fn(|i| self.s.wrap(s + i as i32));
        if self.raw16(tmem, 0, 0).is_some() {
            return texels.map(|s| {
                let v = self.raw16(tmem, s, t).unwrap_or(0);
                // To an 8-bit image a palette's entry gives its high byte
                // twice: PeterLemon's InternalPalette shows that on a console
                // (emulators copy both of its bytes).
                if bytes && self.uses_palette() {
                    v & 0xFF00 | v >> 8
                } else {
                    v
                }
            });
        }
        // Of other texels the first four bytes are one each, and the rest is
        // the words of memory that the third and fourth are in.
        let [a, b, c, d] = texels.map(|s| {
            let s = s as usize;
            let (texel, word) = match self.kind {
                Kind::Ia4 | Kind::I4 => {
                    let n = byte(s / 2) >> if s & 1 == 0 { 4 } else { 0 };
                    ((n & 15) * 0x11, s / 4 * 2)
                }
                Kind::Rgba32 => (byte(s * 2), s * 2),
                _ => (byte(s), s & !1),
            };
            (texel, u16::from_be_bytes([byte(word), byte(word + 1)]))
        });
        let pair = |a, b| u16::from_be_bytes([a, b]);
        [pair(a.0, b.0), pair(c.0, d.0), c.1, d.1]
    }

    /// The colour of the texel `i` after the one at (`s`, `t`), for copy mode.
    pub(super) fn copied_color(
        &self,
        tmem: &Tmem,
        pal: &Palette,
        s: i32,
        t: i32,
        i: i32,
    ) -> [u8; 4] {
        let (s, t) = self.copied_from(s, t);
        self.whole(tmem, pal, self.s.wrap(s + i), t)
    }

    /// The texel at whole texel coordinates, as RGBA.
    pub(super) fn whole(&self, tmem: &Tmem, pal: &Palette, s: u32, t: u32) -> [u8; 4] {
        match self.kind {
            Kind::Rgba32 => self.texel::<0>(tmem, pal, s, t),
            Kind::Rgba16 => self.texel::<1>(tmem, pal, s, t),
            Kind::Ia16 => self.texel::<2>(tmem, pal, s, t),
            Kind::Tlut16 => self.texel::<3>(tmem, pal, s, t),
            Kind::Tlut8 => self.texel::<4>(tmem, pal, s, t),
            Kind::Ia8 => self.texel::<5>(tmem, pal, s, t),
            Kind::I8 => self.texel::<6>(tmem, pal, s, t),
            Kind::Tlut4 => self.texel::<7>(tmem, pal, s, t),
            Kind::Ia4 => self.texel::<8>(tmem, pal, s, t),
            Kind::I4 => self.texel::<9>(tmem, pal, s, t),
        }
    }

    /// [`Sampler::texel`] for eight pixels, each a number with red in its low
    /// byte.
    #[inline(always)]
    fn texel_eight<const K: u8>(&self, tmem: &Tmem, pal: &Palette, s: Eight, t: Eight) -> Eight {
        let row = t * self.line as i32 + self.base as i32;
        let swap = (t & 1) << 2;
        let at = match kind(K) {
            Kind::Rgba32 => ((row + (s << 1)) ^ swap) & 0x7FE,
            Kind::Rgba16 | Kind::Ia16 | Kind::Tlut16 => ((row + (s << 1)) ^ swap) & 0xFFE,
            Kind::Tlut8 | Kind::Ia8 | Kind::I8 => ((row + s) ^ swap) & 0xFFF,
            Kind::Tlut4 | Kind::Ia4 | Kind::I4 => ((row + (s >> 1)) ^ swap) & 0xFFF,
        }
        .array();
        let byte = |i: usize| tmem[at[i] as usize & 0xFFF] as i32;
        let half = || {
            Eight::from_fn(|i| {
                let a = at[i] as usize & 0xFFE;
                u16::from_be_bytes([tmem[a], tmem[a + 1]]) as i32
            })
        };
        let entries = |n: &dyn Fn(usize) -> i32| {
            Eight::from_fn(|i| i32::from_le_bytes(pal[n(i) as usize & 0xFF]))
        };
        // The four bits of each, the first of two being a byte's high ones.
        let nibbles = || {
            let v = Eight::from_fn(byte);
            s.has(1).pick(v, v >> 4) & 15
        };
        let grey = |i: Eight| i | i << 8 | i << 16;
        match kind(K) {
            Kind::Rgba32 => Eight::from_fn(|i| {
                let a = at[i] as usize & 0x7FE;
                i32::from_le_bytes([tmem[a], tmem[a + 1], tmem[a | 0x800], tmem[a | 0x801]])
            }),
            Kind::Rgba16 => {
                let v = half();
                let c = |s: u32| {
                    let x = (v >> s) & 31;
                    x << 3 | x >> 2
                };
                c(11) | c(6) << 8 | c(1) << 16 | v.has(1) << 24
            }
            Kind::Ia16 => {
                let v = half();
                grey(v >> 8) | v << 24
            }
            Kind::Tlut16 | Kind::Tlut8 => entries(&byte),
            Kind::Ia8 => {
                let v = Eight::from_fn(byte);
                grey((v >> 4) * 17) | ((v & 15) * 17) << 24
            }
            Kind::I8 => Eight::from_fn(byte) * 0x0101_0101,
            Kind::Tlut4 => {
                let n = (nibbles() | (self.palette << 4) as i32).array();
                entries(&|i| n[i])
            }
            Kind::Ia4 => {
                let v = nibbles();
                let i = v >> 1;
                grey(i << 5 | i << 2 | i >> 1) | v.has(1) << 24
            }
            Kind::I4 => nibbles() * 0x1111_1111,
        }
    }

    /// [`Sampler::sample`] for eight pixels, a channel at a time.
    #[inline]
    pub(super) fn sample_eight(
        &self,
        tmem: &Tmem,
        pal: &Palette,
        s: Eight,
        t: Eight,
    ) -> [Eight; 4] {
        match self.kind {
            Kind::Rgba32 => self.sample_eight_k::<0>(tmem, pal, s, t),
            Kind::Rgba16 => self.sample_eight_k::<1>(tmem, pal, s, t),
            Kind::Ia16 => self.sample_eight_k::<2>(tmem, pal, s, t),
            Kind::Tlut16 => self.sample_eight_k::<3>(tmem, pal, s, t),
            Kind::Tlut8 => self.sample_eight_k::<4>(tmem, pal, s, t),
            Kind::Ia8 => self.sample_eight_k::<5>(tmem, pal, s, t),
            Kind::I8 => self.sample_eight_k::<6>(tmem, pal, s, t),
            Kind::Tlut4 => self.sample_eight_k::<7>(tmem, pal, s, t),
            Kind::Ia4 => self.sample_eight_k::<8>(tmem, pal, s, t),
            Kind::I4 => self.sample_eight_k::<9>(tmem, pal, s, t),
        }
    }

    #[inline(never)]
    fn sample_eight_k<const K: u8>(
        &self,
        tmem: &Tmem,
        pal: &Palette,
        s: Eight,
        t: Eight,
    ) -> [Eight; 4] {
        // `f` of each channel, or of the ones that differ in this kind.
        let channels = |f: &dyn Fn(u32) -> Eight| match kind(K) {
            Kind::I8 | Kind::I4 => [f(0); 4],
            Kind::Ia16 | Kind::Ia8 | Kind::Ia4 => {
                let i = f(0);
                [i, i, i, f(24)]
            }
            _ => [f(0), f(8), f(16), f(24)],
        };
        let ((s0, fs), (t0, ft)) = (self.s.place_eight(s), self.t.place_eight(t));
        let (x0, y0) = (self.s.wrap_eight(s0), self.t.wrap_eight(t0));
        if !self.bilinear {
            let v = self.texel_eight::<K>(tmem, pal, x0, y0);
            return channels(&|c| (v >> c) & 255);
        }
        let (x1, y1) = (self.s.wrap_eight(s0 + 1), self.t.wrap_eight(t0 + 1));
        let b = self.texel_eight::<K>(tmem, pal, x1, y0);
        let c = self.texel_eight::<K>(tmem, pal, x0, y1);
        // Which are filtered from the far corner.
        let far = !(fs + ft).less(Eight::splat(32));
        let base = self.texel_eight::<K>(tmem, pal, far.pick(x1, x0), far.pick(y1, y0));
        let (p, q) = (far.pick(c, b), far.pick(b, c));
        let (wp, wq) = (
            far.pick(Eight::splat(32) - fs, fs),
            far.pick(Eight::splat(32) - ft, ft),
        );
        channels(&|c| {
            let channel = |v: Eight| (v >> c) & 255;
            let (b, p, q) = (channel(base), channel(p), channel(q));
            (b + (((p - b) * wp + (q - b) * wq + 16) >> 5)).clamp(0, 255)
        })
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
        let ((s0, fs), (t0, ft)) = (self.s.place(s), self.t.place(t));
        if !self.bilinear {
            return self.texel::<K>(tmem, pal, self.s.wrap(s0), self.t.wrap(t0));
        }
        // The RDP's three-point filter: the texel under the point and its
        // two neighbours on the side the fraction leans to.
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

/// A coordinate, 16 bits, after a tile's shift: right by 1 to 10, or left
/// by 1 to 5 (11 to 15), which drops what leaves the 16 bits.
#[inline(always)]
fn shift(v: i32, by: u32) -> i32 {
    match by {
        0..=10 => v as i16 as i32 >> by,
        _ => (v << (16 - by)) as i16 as i32,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tile over an 8 by 8 texture of 16-bit texels, each its own
    /// coordinates: `t * 8 + s`.
    fn tile(t: Tile) -> State {
        let mut st = State::default();
        for y in 0..8 {
            for x in 0..8 {
                let a = (y * 16 + x * 2) ^ if y & 1 != 0 { 4 } else { 0 };
                st.tmem[a + 1] = (y * 8 + x) as u8;
            }
        }
        st.tiles[0] = Tile {
            size: 2,
            line: 2,
            mask_s: 3,
            mask_t: 3,
            ..t
        };
        st
    }

    /// The lines of the texture seen at whole texels `at` down it.
    fn lines(st: &State, at: std::ops::Range<i32>) -> Vec<u32> {
        let s = st.sampler(0);
        at.map(|t| {
            let (t, _) = s.t.place(t * 32);
            s.t.wrap(t)
        })
        .collect()
    }

    #[test]
    fn a_tile_whose_end_is_before_its_start() {
        // Lines 7 to 0, clamped: the end is reached at once, at line
        // 0 - 7, which is 1017 of 1024, and 1 of 8.
        let up = tile(Tile {
            tl: 7 << 2,
            ct: true,
            ..Tile::default()
        });
        assert_eq!(lines(&up, -2..3), [0, 0, 1, 1, 1]);
        // The right way round, lines 1 to 3.
        let down = tile(Tile {
            tl: 1 << 2,
            th: 3 << 2,
            ct: true,
            ..Tile::default()
        });
        assert_eq!(lines(&down, -1..6), [0, 0, 0, 1, 2, 2, 2]);
    }

    #[test]
    fn a_clamped_edge_is_not_filtered_with_what_is_past_it() {
        let st = tile(Tile {
            sh: 3 << 2,
            cs: true,
            ..Tile::default()
        });
        let s = st.sampler(0).s;
        assert_eq!(s.place(2 * 32 + 5), (2, 5));
        assert_eq!(s.place(3 * 32 + 5), (3, 0));
        assert_eq!(s.place(-5), (0, 0));
    }

    /// Where in TMEM's high half each entry of a palette went, by its number,
    /// loaded from an image of texels of `image` size through a tile of
    /// `size`.
    fn palette(image: u32, size: u32, bounds: [u32; 4]) -> Vec<(usize, u8)> {
        let mut st = State {
            texture: Image {
                size: image,
                width: 1,
                ..Image::default()
            },
            ..State::default()
        };
        st.tiles[7].tmem = 0x100;
        st.tiles[7].size = size;
        // 16-bit entries, each its number from 1024 on.
        let mut rdram = vec![0; 0x1000];
        for i in 0..64 {
            rdram[2048 + i * 2 + 1] = i as u8 + 1;
        }
        st.load_tlut(7, bounds, Ram::new(&mut rdram));
        let words = st.tmem[0x800..].chunks(8).enumerate();
        let loaded = words.filter(|(_, w)| w[1] != 0);
        loaded
            .map(|(i, w)| {
                assert!(w.chunks(2).all(|e| e == [0, w[1]]), "{w:?}");
                (i, w[1] - 1)
            })
            .collect()
    }

    #[test]
    fn a_palette_loads_from_its_line() {
        // As GoldenEye does: 857 lines of one texel down, and 167 on.
        let at = [167 << 2, 857 << 2, 170 << 2, 857 << 2];
        assert_eq!(palette(2, 0, at), [(0, 0), (1, 1), (2, 2), (3, 3)]);
    }

    #[test]
    fn a_palette_spreads_with_its_tile_and_image() {
        let at = |line: u32, last: u32| [0, line << 2, last << 2, line << 2];
        // Through tiles of 8 and 16 bits a texel.
        assert_eq!(palette(2, 1, at(1024, 2)), [(0, 0), (2, 1), (4, 2)]);
        assert_eq!(palette(2, 2, at(1024, 2)), [(0, 0), (4, 1), (8, 2)]);
        // From images of 8 and 32 bits a texel: one entry of each four.
        assert_eq!(palette(1, 0, at(2048, 23)), [(0, 0), (2, 4), (4, 8)]);
        assert_eq!(palette(3, 1, at(512, 5)), [(0, 0), (1, 4), (2, 8)]);
    }

    #[test]
    fn shifts_keep_16_bits() {
        assert_eq!(shift(0x7000, 15), 0x7000 * 2 - 0x1_0000);
        assert_eq!(shift(-64, 1), -32);
        assert_eq!(shift(0x1_0020, 0), 0x20);
    }

    #[test]
    fn copy_mode_masks_and_mirrors_but_does_not_clamp() {
        let mirrored = tile(Tile {
            ms: true,
            cs: true,
            sh: 3 << 2,
            ..Tile::default()
        });
        let s = mirrored.sampler(0);
        let seen: Vec<u32> = (-2..10)
            .map(|x| s.s.wrap(s.copied_from(x * 32, 0).0))
            .collect();
        assert_eq!(seen, [1, 0, 0, 1, 2, 3, 4, 5, 6, 7, 7, 6]);
        let plain = tile(Tile::default()).sampler(0);
        let (s, t) = plain.copied_from(-32, -64);
        assert_eq!((plain.s.wrap(s), t), (7, 6));
        // No mask, nor a crash.
        let mut bare = tile(Tile::default());
        (bare.tiles[0].mask_s, bare.tiles[0].mask_t) = (0, 0);
        bare.tiles[0].line = 511;
        let s = bare.sampler(0);
        s.copied(&bare.tmem, -32, -32, false);
    }
}
