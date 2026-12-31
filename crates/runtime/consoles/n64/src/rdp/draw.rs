//! Drawing: rectangles and triangles, and every pixel's way through the
//! texture units, the colour combiner, alpha compare, the depth buffer and
//! the blender into the framebuffer.

use super::eight::{Eight, four};
use super::raster::{self, Prim, S, T, W, Z, sign};
use super::shared::Ram;
use super::span::{Along, RectTexture, Triangle};
use super::tex::{Sampler, rgba16};
use super::{State, bounds, field};

/// The cycle types of the other modes.
const TWO_CYCLE: u32 = 1;
pub(super) const COPY: u32 = 2;
pub(super) const FILL: u32 = 3;

/// What a pixel brings to the pipeline.
#[derive(Clone, Copy, Default)]
struct Fragment {
    shade: [i32; 4],
    /// Texture coordinates in s10.5, when the primitive is textured.
    st: Option<(i32, i32)>,
    /// The level of detail fraction, 0 to 255, and the tiles of the two
    /// texels.
    lod_frac: i32,
    tile0: usize,
    tile1: usize,
    /// Depth, 18 bits.
    z: u32,
    /// How many of the pixel's eight samples the primitive covers.
    cvg: i32,
}

/// A colour combiner input: a constant for the primitive, or what the pixel brings.
#[derive(Clone, Copy)]
enum In {
    K([i32; 3]),
    Combined,
    Tex0,
    Tex1,
    Shade,
    CombinedA,
    Tex0A,
    Tex1A,
    ShadeA,
    Lod,
}

/// An alpha combiner input.
#[derive(Clone, Copy)]
enum AIn {
    K(i32),
    Combined,
    Tex0,
    Tex1,
    Shade,
    Lod,
}

/// Pixels copy mode draws on line `y`: `length` of them from `x`, each `way`
/// further. The first is `off` pixels into the primitive, which the scissor
/// may cut.
struct Run {
    x: i32,
    y: i32,
    way: i32,
    off: i32,
    length: i32,
}

/// One cycle of the colour combiner: (A - B) * C + D, for colour and alpha.
#[derive(Clone, Copy)]
struct Combiner {
    rgb: [In; 4],
    alpha: [AIn; 4],
}

impl Combiner {
    /// Whether the cycle reads its first texel input.
    fn reads_tex0(&self) -> bool {
        self.rgb.iter().any(|i| matches!(i, In::Tex0 | In::Tex0A))
            || self.alpha.iter().any(|i| matches!(i, AIn::Tex0))
    }

    /// Whether the cycle reads the shade colour or its alpha.
    fn reads_shade(&self) -> bool {
        self.rgb.iter().any(|i| matches!(i, In::Shade | In::ShadeA))
            || self.alpha.iter().any(|i| matches!(i, AIn::Shade))
    }

    /// Whether the cycle reads the level of detail fraction.
    fn reads_lod(&self) -> bool {
        self.rgb.iter().any(|i| matches!(i, In::Lod))
            || self.alpha.iter().any(|i| matches!(i, AIn::Lod))
    }

    /// Whether the cycle reads its second texel input.
    fn reads_tex1(&self) -> bool {
        self.rgb.iter().any(|i| matches!(i, In::Tex1 | In::Tex1A))
            || self.alpha.iter().any(|i| matches!(i, AIn::Tex1))
    }

    /// Where each input is read from in a pixel's [`Rows`]: the row of its
    /// colour and the row whose last lane is its alpha. Constants go in
    /// rows from `konst` on. `swap` swaps the two texels, as the second of
    /// two cycles sees them.
    fn select(&self, rows: &mut Rows, konst: usize, swap: bool) -> [(u8, u8); 4] {
        let (t0, t1) = if swap {
            (row::TEX1, row::TEX0)
        } else {
            (row::TEX0, row::TEX1)
        };
        std::array::from_fn(|n| {
            let k = konst + n;
            let rgb = match self.rgb[n] {
                In::K(c) => {
                    rows[k][..3].copy_from_slice(&c);
                    k
                }
                In::Combined if n == 2 => row::COMBINED_MUL,
                In::Combined => row::COMBINED,
                In::Tex0 => t0,
                In::Tex1 => t1,
                In::Shade => row::SHADE,
                In::CombinedA => row::COMBINED_A,
                In::Tex0A => t0 + row::ALPHA,
                In::Tex1A => t1 + row::ALPHA,
                In::ShadeA => row::SHADE_A,
                In::Lod => row::LOD,
            };
            let alpha = match self.alpha[n] {
                AIn::K(c) => {
                    rows[k][3] = c;
                    k
                }
                AIn::Combined => row::COMBINED,
                AIn::Tex0 => t0,
                AIn::Tex1 => t1,
                AIn::Shade => row::SHADE,
                AIn::Lod => row::LOD,
            };
            (rgb as u8, alpha as u8)
        })
    }

    /// Where each channel's four inputs are in the [`Planes`], constants going
    /// from `konst` on. The `second` of two cycles sees the two texels swapped,
    /// and the first's result; otherwise that reads as nothing. In `one` cycle
    /// both texels are the first.
    fn planes(&self, planes: &mut Planes, konst: usize, second: bool, one: bool) -> [[u8; 4]; 4] {
        let (t0, t1) = match (second, one) {
            (_, true) => (plane::TEX0, plane::TEX0),
            (true, _) => (plane::TEX1, plane::TEX0),
            (false, _) => (plane::TEX0, plane::TEX1),
        };
        let before = |p: usize| if second { p } else { plane::NOTHING };
        std::array::from_fn(|c| {
            std::array::from_fn(|n| {
                let mut constant = |v: i32| {
                    let k = konst + c * 4 + n;
                    planes[k] = Eight::splat(v);
                    k
                };
                let p = if c < 3 {
                    match self.rgb[n] {
                        In::K(k) => constant(k[c]),
                        In::Combined if n == 2 => before(plane::COMBINED_MUL + c),
                        In::Combined => before(plane::COMBINED + c),
                        In::Tex0 => t0 + c,
                        In::Tex1 => t1 + c,
                        In::Shade => plane::SHADE + c,
                        In::CombinedA => before(plane::COMBINED_MUL + 3),
                        In::Tex0A => t0 + 3,
                        In::Tex1A => t1 + 3,
                        In::ShadeA => plane::SHADE + 3,
                        In::Lod => plane::LOD,
                    }
                } else {
                    match self.alpha[n] {
                        AIn::K(k) => constant(k),
                        AIn::Combined => before(plane::COMBINED + 3),
                        AIn::Tex0 => t0 + 3,
                        AIn::Tex1 => t1 + 3,
                        AIn::Shade => plane::SHADE + 3,
                        AIn::Lod => plane::LOD,
                    }
                };
                p as u8
            })
        })
    }
}

/// Eight pixels' combiner inputs, a channel each: what the pixels bring, then
/// the primitive's constants.
type Planes = [Eight; 64];

/// The channels of [`Planes`]: red's place, for a colour.
pub(super) mod plane {
    pub const TEX0: usize = 0;
    pub const TEX1: usize = 4;
    pub const SHADE: usize = 8;
    pub const COMBINED: usize = 12;
    /// The combined input as the multiplier reads it ([`super::signed9`]).
    pub const COMBINED_MUL: usize = 16;
    pub const LOD: usize = 20;
    pub const NOTHING: usize = 21;
    /// The first cycle's first constant, and the second's.
    pub const KONST: [usize; 2] = [32, 48];
}

/// A pixel's combiner inputs, a row each: what the pixel brings (written
/// for each pixel), then the primitive's constants.
type Rows = [[i32; 4]; 32];

/// The rows of [`Rows`].
mod row {
    pub const COMBINED: usize = 0;
    pub const TEX0: usize = 1;
    pub const TEX1: usize = 2;
    pub const SHADE: usize = 3;
    /// A row's alpha in all four lanes is this many rows on.
    pub const ALPHA: usize = 4;
    pub const COMBINED_A: usize = COMBINED + ALPHA;
    pub const SHADE_A: usize = SHADE + ALPHA;
    pub const LOD: usize = 8;
    /// The combined input as the multiplier reads it ([`super::signed9`]).
    pub const COMBINED_MUL: usize = 9;
    /// The first constant's row.
    pub const KONST: usize = 10;
}

/// A cycle of the blender: one of its inputs as it is (P when blending
/// isn't forced, or M when P is weighed by nothing and M by all), or
/// (P * A + M * B). Inputs are numbered as the modes number them.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Blend {
    Take(u8),
    Mix([u8; 4]),
}

/// How the pipeline treats a primitive's pixels ([`State::setup`]).
pub(super) struct Setup {
    pub two: bool,
    /// Whether the combiner reads the primitive's texel, and (in two
    /// cycles) the next level's: what it doesn't read isn't sampled.
    pub tex0: bool,
    pub tex1: bool,
    /// Whether the combiner or blender reads the shade: what nothing reads
    /// isn't worked out.
    pub shade: bool,
    pub samplers: [Sampler; 8],
    /// Mipmapping: the level of detail picks the tiles.
    pub lod: bool,
    /// Whether the level of detail is worked out: for mipmapping, or for
    /// the combiner.
    pub dolod: bool,
    /// Each cycle's inputs, as rows of `rows` ([`Combiner::select`]).
    select: [[(u8, u8); 4]; 2],
    rows: Rows,
    /// The same for eight pixels ([`Combiner::planes`]).
    select_eight: [[[u8; 4]; 4]; 2],
    pub planes: Planes,
    /// The rows of `rows` either cycle reads, a bit each.
    reads: u32,
    /// Whether the second of two cycles passes the first's result on as
    /// it is.
    pub pass: bool,
    pub alpha_compare: bool,
    /// Alpha compare is against noise ([`Setup::threshold`]), made from
    /// this, not the blend colour's alpha.
    pub noise: Option<u32>,
    /// With anti-aliasing, a pixel left with no coverage is dropped.
    pub antialias: bool,
    /// The pixel's alpha scales its coverage: how cutout textures are drawn.
    pub cvg_x_alpha: bool,
    /// The pixel's coverage is its alpha.
    pub alpha_cvg: bool,
    /// Whether anything needs the pixel's own coverage.
    pub counts_cvg: bool,
    /// Whether anything needs the coverage the framebuffer holds.
    pub reads_cvg: bool,
    /// A pixel's colour is blended only when its coverage and that already
    /// there make more than a whole pixel, so two see-through triangles that
    /// share an edge don't both tint the pixels along it. `over` has what is
    /// written otherwise: the blender's M input.
    pub color_on_cvg: bool,
    pub over: [Blend; 2],
    /// What a pixel's coverage becomes ([`Setup::cvg_left`]).
    pub cvg_dest: u32,
    pub z_prim: bool,
    pub z_compare: bool,
    pub z_update: bool,
    /// How depths compare: opaque, interpenetrating, translucent or decal.
    pub z_mode: u32,
    /// How far the primitive's depth moves from one pixel to the next.
    pub dz: u32,
    pub image_read: bool,
    /// What the blender does in each cycle it runs, and whether that
    /// leaves the pixel as the combiner gave it.
    pub blends: [Blend; 2],
    pub blend_cycles: usize,
    pub blend_none: bool,
    pub fog: [i32; 4],
    pub blend: [i32; 4],
}

impl Setup {
    /// One cycle of the combiner, from the pixel's rows: 9 bits a channel,
    /// as [`wide9`] gives them.
    #[inline(always)]
    fn combine(&self, cycle: usize) -> [i32; 4] {
        let r = &self.rows;
        let input = |n: usize| {
            let (c, a) = self.select[cycle][n];
            let c = r[c as usize & 31];
            [c[0], c[1], c[2], r[a as usize & 31][3]]
        };
        mix(input(0), input(1), input(2), input(3))
    }

    /// [`Setup::combine`] for eight pixels, from their planes.
    #[inline(always)]
    pub(super) fn combine_eight(&self, cycle: usize) -> [Eight; 4] {
        four(|i| {
            let input = |n: usize| self.planes[self.select_eight[cycle][i][n] as usize & 63];
            let (a, b, c, d) = (input(0), input(1), input(2), input(3));
            // [`wide9`]
            (((((a - b) * c + (d << 8) + 0x80) >> 8) + 0x80) & 0x1FF) - 0x80
        })
    }

    /// The coverage a pixel is left with, less one: `sum` is its own and
    /// `stored`, what was there. An opaque surface leaves a whole pixel, as
    /// its edges aren't blended with what is behind them.
    #[inline(always)]
    pub(super) fn cvg_left<T>(&self, sum: T, stored: T, wrap: impl Fn(T) -> T, whole: T) -> T {
        match self.cvg_dest {
            CVG_WRAP => wrap(sum),
            CVG_SAVE => stored,
            _ => whole,
        }
    }

    /// The least alpha that alpha compare draws at (`x`, `y`).
    #[inline(always)]
    pub(super) fn threshold(&self, x: i32, y: i32) -> i32 {
        let Some(seed) = self.noise else {
            return self.blend[3];
        };
        // The same whichever thread draws the pixel.
        let v = (seed ^ (x as u32) << 10 ^ y as u32).wrapping_mul(0x9E37_79B1);
        ((v ^ v >> 15).wrapping_mul(0x85EB_CA77) >> 24) as i32
    }

    /// A texel of `tile` ([`Sampler::sample`]).
    #[inline(always)]
    fn sample(&self, st: &State, tile: usize, s: i32, t: i32) -> [u8; 4] {
        self.samplers[tile].sample(&st.tmem, &st.palette, s, t)
    }
}

/// What becomes of the framebuffer's coverage: the sum of the pixel's and what
/// was there, past a whole pixel or not, or what was there. The other two
/// leave a whole pixel.
const CVG_WRAP: u32 = 1;
const CVG_SAVE: u32 = 3;

/// A whole pixel's coverage, as the framebuffer holds it: less one.
pub(super) const WHOLE: i32 = 7;

/// A pixel's alpha and coverage once its coverage (0 to 8 samples) and alpha
/// have been put together as the modes ask, or `None` if that leaves it no
/// coverage.
#[inline(always)]
fn cover(su: &Setup, alpha: i32, cvg: i32) -> Option<(i32, i32)> {
    // Full alpha counts as 256, so that it leaves the coverage as it is.
    let full = if alpha == 255 { 256 } else { alpha };
    let scaled = if su.cvg_x_alpha {
        (full * cvg + 4) >> 3
    } else {
        cvg << 5
    };
    // Without anti-aliasing one sample has already decided the pixel.
    if su.antialias && scaled >> 5 == 0 {
        return None;
    }
    let alpha = if su.alpha_cvg { scaled.min(255) } else { alpha };
    Some((alpha, scaled >> 5))
}

/// The decompressed value of each depth exponent, and its mantissa's shift.
const Z_BASE: [u32; 8] = [
    0, 0x2_0000, 0x3_0000, 0x3_8000, 0x3_C000, 0x3_E000, 0x3_F000, 0x3_F800,
];
const Z_SHIFT: [u32; 8] = [6, 5, 4, 3, 2, 1, 0, 0];

/// An 18-bit depth as the depth buffer's 14 bits (exponent and mantissa).
fn z_compress(z: u32) -> u16 {
    let z = z.min(0x3_FFFF);
    // The exponent counts the leading ones of bits 17 to 11.
    let e = (((z >> 11) & 0x7F) << 25).leading_ones().min(7) as usize;
    let m = (z - Z_BASE[e]) >> Z_SHIFT[e];
    ((e as u16) << 11 | (m as u16 & 0x7FF)) << 2
}

fn z_decompress(v: u16) -> u32 {
    let e = (v >> 13) as usize;
    let m = ((v >> 2) & 0x7FF) as u32;
    Z_BASE[e] + (m << Z_SHIFT[e])
}

/// [`z_compress`] for eight depths of 19 bits at most.
#[inline(always)]
pub(super) fn z_compress_eight(z: Eight) -> Eight {
    let z = z.min(Eight::splat(Z_FAR as i32));
    // Bits 17 to 11 count: the first that is clear, or else 10.
    let e = Eight::splat(17) - ((z ^ Z_FAR as i32) | 0x400).log2();
    // Shifted right by 6, or by the exponent less.
    let m = (z * e.min(Eight::splat(6)).power()) >> 6;
    (e << 11 | m & 0x7FF) << 2
}

/// [`z_decompress`] for eight.
#[inline(always)]
pub(super) fn z_decompress_eight(v: Eight) -> Eight {
    let e = v >> 13;
    let m = (v >> 2) & 0x7FF;
    let base = Eight::splat(1 << 18) - (Eight::splat(18) - e).power();
    base + m * (Eight::splat(6) - e.min(Eight::splat(6))).power()
}

/// The farthest depth, which a cleared depth buffer holds: anything is in
/// front of it.
pub(super) const Z_FAR: u32 = 0x3_FFFF;
/// The depth mode of decals.
pub(super) const DECAL: u32 = 3;
/// The depth mode of translucent surfaces.
pub(super) const TRANSLUCENT: u32 = 2;

/// A triangle's depth slope as the RDP compares it: a power of two over it.
fn whole_slope(dz: u32) -> u32 {
    match dz & 0xFFFF {
        0 => 1,
        1 => 3,
        dz if dz & 0xC000 != 0 => 0x8000,
        dz => 2 << dz.ilog2(),
    }
}

/// What the depth buffer keeps of a slope beside the depth: the top two bits
/// of its exponent. The other two are in RDRAM's ninth bits, which aren't
/// kept here.
pub(super) fn slope_bits(dz: u32) -> u16 {
    ((dz & 0xFF00 != 0) as u16) << 1 | (dz & 0xF0F0 != 0) as u16
}

/// How far a decal of slope `dz` may be from the depth `stored` in the
/// buffer. The surface there counts as steep as the decal, unless what is
/// kept of its slope says more, and as steeper where depths are coarse.
pub(super) fn decal_reach(dz: u32, stored: u16) -> u32 {
    let mut there = dz.max(1 << ((stored & 3) * 4));
    let exponent = stored >> 13;
    if exponent < 3 {
        there = (there * 2).max(16 >> exponent);
    }
    8 << (dz | there).ilog2()
}

/// The combiner's constant 1.
const ONE: i32 = 0x100;

/// The rows holding the combined input, a bit each.
const COMBINED: u32 = 1 << row::COMBINED | 1 << row::COMBINED_A | 1 << row::COMBINED_MUL;

/// The combiner's (A - B) * C + D on all four channels ([`wide9`]).
#[inline(always)]
fn mix(a: [i32; 4], b: [i32; 4], c: [i32; 4], d: [i32; 4]) -> [i32; 4] {
    std::array::from_fn(|i| wide9(((a[i] - b[i]) * c[i] + (d[i] << 8) + 0x80) >> 8))
}

/// The combiner's 9 bits as A, B, D and the final clamp read them: 180h to
/// 1FFh are negative, the rest not.
#[inline(always)]
fn wide9(v: i32) -> i32 {
    ((v + 0x80) & 0x1FF) - 0x80
}

/// The combiner's 9 bits as C, the multiplier, reads them: signed.
/// The hidden bits a 16-bit number is written with when they aren't given:
/// both its last bit.
fn hidden_of(v: u16) -> u8 {
    (v as u8 & 1) * 3
}

#[inline(always)]
fn signed9(v: i32) -> i32 {
    ((v + 0x100) & 0x1FF) - 0x100
}

impl State {
    fn cycle_type(&self) -> u32 {
        (self.modes >> 52 & 3) as u32
    }

    /// The scissor as whole pixels: left, top, right and bottom (exclusive).
    pub(super) fn clip(&self) -> [i32; 4] {
        let [xh, yh, xl, yl] = self.scissor.map(|v| v as i32);
        [xh >> 2, yh >> 2, (xl + 3) >> 2, (yl + 3) >> 2]
    }

    /// The pixels in the scissor of a rectangle whose command gives `bounds`:
    /// left, top, right and bottom (exclusive).
    fn rectangle(&self, bounds: [u32; 4]) -> [i32; 4] {
        let [xl, yl, xh, yh] = bounds.map(|v| v as i32);
        let [x0, y0, x1, y1] = self.clip();
        // In fill and copy modes the far edges are inclusive.
        let inclusive = self.cycle_type() >= COPY;
        let past = |v: i32| (if inclusive { v + 4 } else { v + 3 }) >> 2;
        [
            x0.max(xh >> 2),
            y0.max(yh >> 2),
            x1.min(past(xl)),
            y1.min(past(yl)),
        ]
    }

    /// The address of a pixel of the colour image.
    #[inline(always)]
    pub(super) fn color_at(&self, x: i32, y: i32) -> u32 {
        self.color.addr + (y as u32 * self.color.width + x as u32) * self.color.pixel_bytes()
    }

    #[inline(always)]
    fn put_raw<const N: usize>(&self, rdram: Ram<'_>, x: i32, y: i32, bytes: [u8; N]) {
        let a = self.color_at(x, y);
        if rdram.put((a & 0x7F_FFFF) as usize, bytes) {
            return;
        }
        for (i, b) in bytes.into_iter().enumerate() {
            rdram.put(((a + i as u32) & 0x7F_FFFF) as usize, [b]);
        }
    }

    /// Write a 16-bit pixel and its hidden bits.
    #[inline(always)]
    fn put_half(&self, rdram: Ram<'_>, x: i32, y: i32, v: u16, hidden: u8) {
        self.put_raw(rdram, x, y, v.to_be_bytes());
        rdram.put_hidden((self.color_at(x, y) & 0x7F_FFFF) as usize, [hidden]);
    }

    /// A pixel's coverage in the framebuffer, 0 to [`WHOLE`]: a 16-bit one's
    /// last bit over its hidden bits, or the top of a 32-bit one's alpha.
    fn get_cvg(&self, rdram: Ram<'_>, x: i32, y: i32) -> i32 {
        let a = (self.color_at(x, y) & 0x7F_FFFF) as usize;
        let byte = |i: usize| rdram.get((a + i) & 0x7F_FFFF).map_or(0, |[b]| b);
        match self.color.pixel_bytes() {
            4 => (byte(3) >> 5) as i32,
            2 => ((byte(1) & 1) << 2 | rdram.hidden::<1>(a)[0]) as i32,
            _ => WHOLE,
        }
    }

    fn get_color(&self, rdram: Ram<'_>, x: i32, y: i32) -> [i32; 4] {
        let a = self.color_at(x, y) as usize;
        let b = |i: usize| rdram.get((a + i) & 0x7F_FFFF).map_or(0, |[b]| b);
        let c = match self.color.pixel_bytes() {
            4 => [b(0), b(1), b(2), b(3)],
            2 => {
                let both = rdram.get(a & 0x7F_FFFF);
                rgba16(u16::from_be_bytes(both.unwrap_or_else(|| [b(0), b(1)])))
            }
            // All three are the byte.
            _ => [b(0), b(0), b(0), 0],
        };
        c.map(|v| v as i32)
    }

    /// Write a pixel's colour, and its coverage ([`State::get_cvg`]).
    fn put_color(&self, rdram: Ram<'_>, x: i32, y: i32, c: [i32; 4], cvg: i32) {
        let c = c.map(|v| v.clamp(0, 255) as u32);
        match self.color.pixel_bytes() {
            4 => self.put_raw(
                rdram,
                x,
                y,
                [c[0] as u8, c[1] as u8, c[2] as u8, (cvg as u8) << 5],
            ),
            2 => {
                let v = (c[0] >> 3) << 11 | (c[1] >> 3) << 6 | (c[2] >> 3) << 1;
                self.put_half(rdram, x, y, v as u16 | cvg as u16 >> 2, cvg as u8 & 3);
            }
            // Memory takes 16 bits at a time, of red and green: a pixel at
            // an odd address is green.
            _ => self.put_raw(rdram, x, y, [c[self.color_at(x, y) as usize & 1] as u8]),
        }
    }

    pub(super) fn z_at(&self, x: i32, y: i32) -> usize {
        ((self.z_addr + (y as u32 * self.color.width + x as u32) * 2) & 0x7F_FFFE) as usize
    }

    /// `FILL_RECTANGLE`, whose command gives `bounds`.
    pub fn fill_rectangle(&mut self, bounds: [u32; 4], rdram: Ram<'_>) {
        let [x0, y0, x1, y1] = self.rectangle(bounds);
        self.noise = self.noise.wrapping_add(1);
        if self.cycle_type() == FILL {
            for y in self.lines(y0, y1) {
                self.fill_row(rdram, y, x0, x1);
            }
            return;
        }
        let mut su = self.setup();
        for y in self.lines(y0, y1) {
            if let Some(row) = self.row(&su, rdram, y, x0, x1 - 1) {
                self.rectangle_span(&mut su, rdram, row, None);
                continue;
            }
            for x in x0..x1 {
                let frag = Fragment {
                    z: (self.prim_z as u32) << 3,
                    cvg: 8,
                    lod_frac: if su.lod { 0 } else { 255 },
                    ..Fragment::default()
                };
                self.pixel(&mut su, rdram, x, y, &frag);
            }
        }
        self.ready = Some(su);
    }

    /// Fill the pixels from `x0` up to `x1` of line `y`.
    pub(super) fn fill_row(&self, rdram: Ram<'_>, y: i32, x0: i32, x1: i32) {
        if x1 <= x0 {
            return;
        }
        let at = (self.color_at(x0, y) & 0x7F_FFFF) as usize;
        // The fill colour goes over memory again and again, every four bytes.
        let fill = self.fill_at(at as u32);
        let len = (x1 - x0) as usize * self.color.pixel_bytes() as usize;
        if !rdram.fill(at, len, fill.to_be_bytes()) {
            for x in x0..x1 {
                self.fill_pixel(rdram, x, y);
            }
        } else if self.color.pixel_bytes() == 2 {
            let two = [hidden_of((fill >> 16) as u16), hidden_of(fill as u16)];
            let eight: [u8; 8] = std::array::from_fn(|i| two[i & 1]);
            let mut done = 0;
            while len - done >= 16 {
                rdram.put_hidden(at + done, eight);
                done += 16;
            }
            for i in done / 2..len / 2 {
                rdram.put_hidden(at + i * 2, [two[i & 1]]);
            }
        }
    }

    /// The fill colour's bytes from address `at` on, the first one highest.
    fn fill_at(&self, at: u32) -> u32 {
        // Whole pixels are written.
        let at = at & (4 - self.color.pixel_bytes());
        self.fill.rotate_left(at * 8)
    }

    pub(super) fn fill_pixel(&self, rdram: Ram<'_>, x: i32, y: i32) {
        let fill = self.fill_at(self.color_at(x, y)).to_be_bytes();
        match self.color.pixel_bytes() {
            4 => self.put_raw(rdram, x, y, fill),
            2 => {
                let v = u16::from_be_bytes([fill[0], fill[1]]);
                self.put_half(rdram, x, y, v, hidden_of(v));
            }
            _ => self.put_raw(rdram, x, y, [fill[0]]),
        }
    }

    /// `TEXTURE_RECTANGLE` (and its flipped form, which swaps s and t).
    pub fn texture_rectangle(&mut self, w: &[u64], flip: bool, rdram: Ram<'_>) {
        let bounds = bounds(w[0]);
        let tile = field(w[0], 24, 3) as usize;
        let [s0, t0, dsdx, dtdy] = [48, 32, 16, 0].map(|at| (w[1] >> at) as i16 as i32);
        let [x0, y0, x1, y1] = self.rectangle(bounds);
        // The rectangle's corner, which the scissor may cut.
        let [_, _, left, top] = bounds.map(|v| (v >> 2) as i32);
        self.noise = self.noise.wrapping_add(1);
        let mut su = self.setup();
        for y in self.lines(y0, y1) {
            // s5.10 steps on s10.5 coordinates, from the corner.
            let dy = y - top;
            // Where `along` steps on the line are in the texture.
            let place = |along: i32| {
                let (a, b) = if flip { (dy, along) } else { (along, dy) };
                (s0 + ((dsdx * a) >> 5), t0 + ((dtdy * b) >> 5))
            };
            if self.cycle_type() == COPY {
                let run = Run {
                    x: x0,
                    y,
                    way: 1,
                    off: x0 - left,
                    length: x1 - x0,
                };
                self.copy_run(&su, rdram, tile, run, place);
                continue;
            }
            if let Some(row) = self.row(&su, rdram, y, x0, x1 - 1) {
                // One steps along the line, and the other down.
                let along = |start: i32, step: i32| Along {
                    start,
                    step,
                    from: left,
                };
                let down = |start: i32, step: i32| along(start + ((step * dy) >> 5), 0);
                let (s, t) = if flip {
                    (down(s0, dsdx), along(t0, dtdy))
                } else {
                    (along(s0, dsdx), down(t0, dtdy))
                };
                self.rectangle_span(&mut su, rdram, row, Some(RectTexture { tile, s, t }));
                continue;
            }
            for x in x0..x1 {
                let (s, t) = place(x - left);
                let frag = Fragment {
                    st: Some((s, t)),
                    z: (self.prim_z as u32) << 3,
                    cvg: 8,
                    tile0: tile,
                    tile1: tile + 1,
                    // Without mipmapping the fraction reads as all ones.
                    lod_frac: if su.lod { 0 } else { 255 },
                    ..Fragment::default()
                };
                self.pixel(&mut su, rdram, x, y, &frag);
            }
        }
        self.ready = Some(su);
    }

    /// Copy mode, over the pixels of `run`. It moves eight bytes at a time,
    /// which are side by side in the texture, and steps once for them:
    /// `place` gives where they start after so many steps.
    fn copy_run(
        &self,
        su: &Setup,
        rdram: Ram<'_>,
        tile: usize,
        run: Run,
        place: impl Fn(i32) -> (i32, i32),
    ) {
        let tile = &su.samplers[tile & 7];
        let bytes = self.color.pixel_bytes();
        // A 32-bit image hangs the RDP. It gets four texels' colours here.
        let each = if bytes == 1 { 8 } else { 4 };
        let mut moved = None;
        let mut texels = [0u16; 4];
        for n in 0..run.length {
            let (x, y) = (run.x + n * run.way, run.y);
            let along = run.off + n;
            let (step, i) = (along.div_euclid(each), along.rem_euclid(each) as usize);
            if bytes == 4 {
                let (s, t) = place(step);
                let texel = tile.copied_color(&self.tmem, &self.palette, s, t, i as i32);
                if !su.alpha_compare || texel[3] != 0 {
                    self.put_color(rdram, x, y, texel.map(|v| v as i32), WHOLE);
                }
                continue;
            }
            if moved != Some(step) {
                moved = Some(step);
                let (s, t) = place(step);
                texels = tile.copied(&self.tmem, s, t, bytes == 1);
            }
            if bytes == 2 {
                // Alpha compare looks at the last bit, a colour's alpha.
                let v = texels[i];
                if !su.alpha_compare || v & 1 != 0 {
                    self.put_half(rdram, x, y, v, hidden_of(v));
                }
            } else {
                // Alpha compare looks at the byte itself.
                let v = texels[i / 2].to_be_bytes()[i % 2];
                if !su.alpha_compare || v as i32 >= su.threshold(x, y) {
                    self.put_raw(rdram, x, y, [v]);
                }
            }
        }
    }

    /// How the pipeline treats the next primitive's pixels: as it did the
    /// last's, unless a command has changed that since. It goes back in
    /// `ready` afterwards.
    fn setup(&mut self) -> Box<Setup> {
        let mut su = match self.ready.take() {
            Some(su) if !self.changed => su,
            Some(mut su) => {
                *su = self.decide();
                su
            }
            None => Box::new(self.decide()),
        };
        self.changed = false;
        su.noise = (self.modes >> 1 & 1 != 0).then_some(self.noise << 20);
        // A rectangle's own depth doesn't change.
        su.dz = if su.z_prim { self.prim_dz as u32 } else { 1 };
        su
    }

    /// [`State::setup`] under the current modes, but for what each primitive
    /// has of its own.
    pub(super) fn decide(&mut self) -> Setup {
        let samplers: [Sampler; 8] = std::array::from_fn(|t| self.sampler(t));
        if samplers.iter().any(|s| s.uses_palette()) {
            self.decode_palette();
        }
        let m = self.modes;
        let two = self.cycle_type() == TWO_CYCLE;
        let c = self.combine;
        let g = |shift: u32, bits: u32| ((c >> shift) & ((1 << bits) - 1)) as u32;
        let prim = self.prim.map(|v| v as i32);
        let env = self.env.map(|v| v as i32);
        let k = self.convert;
        let rgb = |src: u32, which: u32| -> In {
            let k3 = |v: i32| In::K([v; 3]);
            match (which, src) {
                // 0: sub A, 1: sub B, 2: multiply, 3: add.
                (_, 0) => In::Combined,
                (_, 1) => In::Tex0,
                (_, 2) => In::Tex1,
                (_, 3) => In::K([prim[0], prim[1], prim[2]]),
                (_, 4) => In::Shade,
                (_, 5) => In::K([env[0], env[1], env[2]]),
                (0, 6) | (3, 6) => k3(ONE),
                (1, 7) => k3(wide9(k[4])),
                (2, 7) => In::CombinedA,
                (2, 8) => In::Tex0A,
                (2, 9) => In::Tex1A,
                (2, 10) => k3(prim[3]),
                (2, 11) => In::ShadeA,
                (2, 12) => k3(env[3]),
                (2, 13) => In::Lod,
                (2, 14) => k3(self.prim_lod_frac as i32),
                (2, 15) => k3(k[5]),
                // Noise, the key's centre and scale, and the rest.
                _ => k3(0),
            }
        };
        let alpha = |src: u32, mul: bool| -> AIn {
            match (mul, src) {
                (false, 0) => AIn::Combined,
                (true, 0) => AIn::Lod,
                (_, 1) => AIn::Tex0,
                (_, 2) => AIn::Tex1,
                (_, 3) => AIn::K(prim[3]),
                (_, 4) => AIn::Shade,
                (_, 5) => AIn::K(env[3]),
                (false, 6) => AIn::K(ONE),
                (true, 6) => AIn::K(self.prim_lod_frac as i32),
                _ => AIn::K(0),
            }
        };
        let cycle = |n: u32| {
            let (sa, sb, mul, add, asa, asb, amul, aadd) = if n == 0 {
                (
                    g(52, 4),
                    g(28, 4),
                    g(47, 5),
                    g(15, 3),
                    g(44, 3),
                    g(12, 3),
                    g(41, 3),
                    g(9, 3),
                )
            } else {
                (
                    g(37, 4),
                    g(24, 4),
                    g(32, 5),
                    g(6, 3),
                    g(21, 3),
                    g(3, 3),
                    g(18, 3),
                    g(0, 3),
                )
            };
            Combiner {
                rgb: [rgb(sa, 0), rgb(sb, 1), rgb(mul, 2), rgb(add, 3)],
                alpha: [
                    alpha(asa, false),
                    alpha(asb, false),
                    alpha(amul, true),
                    alpha(aadd, false),
                ],
            }
        };
        let sel = |shift: u32| (m >> shift & 3) as u8;
        let combiner = [cycle(0), cycle(1)];
        // In two cycles the second cycle's texel inputs are swapped.
        let (tex0, tex1) = if two {
            (
                combiner[0].reads_tex0() || combiner[1].reads_tex1(),
                combiner[0].reads_tex1() || combiner[1].reads_tex0(),
            )
        } else {
            (combiner[1].reads_tex0() || combiner[1].reads_tex1(), false)
        };
        let blender = [
            [sel(30), sel(26), sel(22), sel(18)],
            [sel(28), sel(24), sel(20), sel(16)],
        ];
        // One cycle runs the combiner's second cycle and the blender's first.
        let (combiners, blenders) = if two { (0..2, 0..2) } else { (1..2, 0..1) };
        let shade = combiners.clone().any(|n| combiner[n].reads_shade())
            || blenders.into_iter().any(|n| blender[n][1] == 2);
        let lod = m >> 48 & 1 != 0;
        let dolod = lod || combiners.into_iter().any(|n| combiner[n].reads_lod());
        let force_blend = m >> 14 & 1 != 0;
        // Without forced blending, the first cycle of a two-cycle blend
        // still runs (fog), and the last passes the pixel on.
        let blends: [Blend; 2] = std::array::from_fn(|n| {
            let [p, a, m, b] = blender[n];
            if !(force_blend || (two && n == 0)) {
                Blend::Take(p)
            } else if a == 3 && b == 2 {
                Blend::Take(m)
            } else {
                Blend::Mix(blender[n])
            }
        });
        let blend_cycles = if two { 2 } else { 1 };
        let blend_none = blends[..blend_cycles].iter().all(|&b| b == Blend::Take(0));
        let image_read = m >> 6 & 1 != 0;
        let color_on_cvg = m >> 7 & 1 != 0;
        let cvg_dest = (m >> 8 & 3) as u32;
        let reads_cvg = image_read
            && (color_on_cvg
                || matches!(cvg_dest, CVG_WRAP | CVG_SAVE)
                || blends[..blend_cycles]
                    .iter()
                    .any(|b| matches!(b, Blend::Mix([.., 1]))));
        let mut over = blends;
        over[blend_cycles - 1] = Blend::Take(blender[blend_cycles - 1][2]);
        let mut rows = [[0; 4]; 32];
        // In two cycles the second cycle's texel inputs are swapped.
        let select = [
            combiner[0].select(&mut rows, row::KONST, false),
            combiner[1].select(&mut rows, row::KONST + 4, two),
        ];
        let mut planes = [Eight::splat(0); 64];
        let select_eight = [
            combiner[0].planes(&mut planes, plane::KONST[0], false, !two),
            combiner[1].planes(&mut planes, plane::KONST[1], two, !two),
        ];
        let used = if two { &select[..] } else { &select[1..] };
        let reads = used
            .iter()
            .flatten()
            .fold(0, |m, &(c, a)| m | 1 << c | 1 << a);
        // (A - B) * C + D is D when C is nothing, or A and B are the same
        // constant; D being the combined input, it passes it on.
        let pass = {
            let c = &combiner[1];
            let rgb = match c.rgb {
                [_, _, In::K([0, 0, 0]), In::Combined] => true,
                [In::K(a), In::K(b), _, In::Combined] => a == b,
                _ => false,
            };
            let alpha = match c.alpha {
                [_, _, AIn::K(0), AIn::Combined] => true,
                [AIn::K(a), AIn::K(b), _, AIn::Combined] => a == b,
                _ => false,
            };
            two && rgb && alpha
        };
        Setup {
            two,
            tex0,
            tex1,
            shade,
            samplers,
            lod,
            dolod,
            select,
            rows,
            select_eight,
            planes,
            reads,
            pass,
            alpha_compare: m & 1 != 0,
            noise: None,
            antialias: m >> 3 & 1 != 0,
            cvg_x_alpha: m >> 12 & 1 != 0,
            alpha_cvg: m >> 13 & 1 != 0,
            z_prim: m >> 2 & 1 != 0,
            z_compare: m >> 4 & 1 != 0,
            z_update: m >> 5 & 1 != 0,
            z_mode: (m >> 10 & 3) as u32,
            dz: 1,
            image_read,
            counts_cvg: m >> 12 & 3 != 0 || color_on_cvg || cvg_dest == CVG_WRAP,
            reads_cvg,
            color_on_cvg,
            over,
            cvg_dest,
            blends,
            blend_cycles,
            blend_none,
            fog: self.fog.map(|v| v as i32),
            blend: self.blend.map(|v| v as i32),
        }
    }

    /// One pixel through the pipeline, in one or two cycles.
    fn pixel(&self, su: &mut Setup, rdram: Ram<'_>, x: i32, y: i32, frag: &Fragment) {
        if let Some(depth) = self.depth(su, rdram, x, y, frag.z, true) {
            self.color(su, rdram, x, y, frag, depth);
        }
    }

    /// The depth test, which comes first: a pixel that fails it is dropped
    /// whatever its colour, so its texels and combining needn't be worked
    /// out. Gives the pixel's depth and where it goes in the depth buffer,
    /// or `None` when it fails. `full` is whether the primitive covers the
    /// whole pixel: only then is one at the depth already there hidden, as
    /// two triangles meet at pixels they each cover part of.
    #[inline(always)]
    fn depth(
        &self,
        su: &Setup,
        rdram: Ram<'_>,
        x: i32,
        y: i32,
        z: u32,
        full: bool,
    ) -> Option<(u32, usize)> {
        let z = if su.z_prim {
            (self.prim_z as u32) << 3
        } else {
            z
        };
        let za = self.z_at(x, y);
        if su.z_compare {
            let stored = rdram.get(za).map_or(0, u16::from_be_bytes);
            let old = z_decompress(stored);
            let pass = match su.z_mode {
                // On the surface already there, if there is one.
                DECAL => old != Z_FAR && z.abs_diff(old) <= decal_reach(su.dz, stored),
                mode => z < old || old == Z_FAR || z == old && !full && mode != TRANSLUCENT,
            };
            if !pass {
                return None;
            }
        }
        Some((z, za))
    }

    /// The rest of a pixel's way, once it has passed the depth test.
    #[inline(always)]
    fn color(
        &self,
        su: &mut Setup,
        rdram: Ram<'_>,
        x: i32,
        y: i32,
        frag: &Fragment,
        (z, za): (u32, usize),
    ) {
        let two = su.two;
        let (tex0, tex1) = match frag.st {
            Some((s, t)) => {
                let (l0, l1) = (frag.tile0 & 7, frag.tile1 & 7);
                let t0 = if su.tex0 {
                    su.sample(self, l0, s, t)
                } else {
                    [0; 4]
                };
                let t1 = if !two {
                    t0
                } else if su.tex1 {
                    su.sample(self, l1, s, t)
                } else {
                    [0; 4]
                };
                (t0.map(|v| v as i32), t1.map(|v| v as i32))
            }
            None => ([0; 4], [0; 4]),
        };
        let lod = frag.lod_frac;
        let shade = frag.shade.map(|v| v.clamp(0, 255));
        // The rows the combiner reads: what it doesn't is left as it was.
        let reads = su.reads;
        let read = |n: usize| reads & 1 << n != 0;
        let r = &mut su.rows;
        r[row::TEX0] = tex0;
        r[row::TEX1] = tex1;
        r[row::SHADE] = shade;
        if read(row::TEX0 + row::ALPHA) {
            r[row::TEX0 + row::ALPHA] = [tex0[3]; 4];
        }
        if read(row::TEX1 + row::ALPHA) {
            r[row::TEX1 + row::ALPHA] = [tex1[3]; 4];
        }
        if read(row::SHADE_A) {
            r[row::SHADE_A] = [shade[3]; 4];
        }
        if read(row::LOD) {
            r[row::LOD] = [lod; 4];
        }
        // One cycle uses the combiner's second cycle; two run both, the
        // first's result being the second's combined input. The combined
        // input reads as nothing before then.
        let mut combined = if two {
            if su.reads & COMBINED != 0 {
                r[row::COMBINED] = [0; 4];
                r[row::COMBINED_A] = [0; 4];
                r[row::COMBINED_MUL] = [0; 4];
            }
            let first = su.combine(0);
            if su.pass {
                first
            } else {
                su.rows[row::COMBINED] = first;
                su.rows[row::COMBINED_A] = [signed9(first[3]); 4];
                su.rows[row::COMBINED_MUL] = first.map(signed9);
                su.combine(1)
            }
        } else {
            su.combine(1)
        }
        // Only the end result is clamped: the second cycle sees all 9 bits.
        .map(|v| v.clamp(0, 255));
        let mut cvg = frag.cvg;
        if su.cvg_x_alpha || su.alpha_cvg {
            let Some(covered) = cover(su, combined[3], cvg) else {
                return;
            };
            (combined[3], cvg) = covered;
        }
        if su.alpha_compare && combined[3] < su.threshold(x, y) {
            return;
        }
        let stored = if su.reads_cvg {
            self.get_cvg(rdram, x, y)
        } else {
            WHOLE
        };
        let sum = cvg + stored;
        let blends = if su.color_on_cvg && sum <= WHOLE {
            Some(&su.over)
        } else {
            (!su.blend_none).then_some(&su.blends)
        };
        let out = match blends {
            Some(ops) => self.blend_pixel(su, ops, rdram, x, y, combined, frag.shade[3], stored),
            None => combined,
        };
        let left = su.cvg_left(sum, stored, |v| v & WHOLE, WHOLE);
        self.put_color(rdram, x, y, out, left);
        if su.z_update {
            rdram.put(za, (z_compress(z) | slope_bits(su.dz)).to_be_bytes());
        }
    }

    /// The blender: (P * A + M * B) in each cycle, or one input as it is, as
    /// `ops` has it. `stored` is the framebuffer's coverage, its alpha.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn blend_pixel(
        &self,
        su: &Setup,
        ops: &[Blend; 2],
        rdram: Ram<'_>,
        x: i32,
        y: i32,
        combined: [i32; 4],
        shade_alpha: i32,
        stored: i32,
    ) -> [i32; 4] {
        let mut memory = [0; 4];
        if su.image_read {
            memory = self.get_color(rdram, x, y);
        }
        memory[3] = stored << 5;
        let (fog, blend) = (su.fog, su.blend);
        let mut pixel = combined;
        for op in &ops[..su.blend_cycles] {
            let color = |s: u8| match s {
                0 => pixel,
                1 => memory,
                2 => blend,
                _ => fog,
            };
            let [pa, aa, ma, ba] = match *op {
                Blend::Take(s) => {
                    let c = color(s);
                    pixel = [c[0], c[1], c[2], pixel[3]];
                    continue;
                }
                Blend::Mix(sel) => sel,
            };
            let (p, mc) = (color(pa), color(ma));
            let a = match aa {
                0 => combined[3],
                1 => fog[3],
                2 => shade_alpha.clamp(0, 255),
                _ => 0,
            };
            let b = match ba {
                0 => 255 - a,
                1 => memory[3],
                2 => 255,
                _ => 0,
            };
            // The blender weighs by its alphas' top five bits, B's plus one.
            let (a, b) = (a >> 3, (b >> 3) + 1);
            pixel = [
                ((p[0] * a + mc[0] * b) >> 5) & 0xFF,
                ((p[1] * a + mc[1] * b) >> 5) & 0xFF,
                ((p[2] * a + mc[2] * b) >> 5) & 0xFF,
                pixel[3],
            ];
        }
        pixel
    }

    /// A triangle command (`0x08` to `0x0F`): edges, then the shade,
    /// texture and depth coefficients its number asks for.
    pub fn triangle(&mut self, w: &[u64], rdram: Ram<'_>) {
        let c = w[0];
        let id = (c >> 56) as u32 & 0x3F;
        let (shaded, textured, zbuf) = (id & 4 != 0, id & 2 != 0, id & 1 != 0);
        let hi = |v: u64| (v >> 32) as u32 as i32;
        let lo = |v: u64| v as u32 as i32;
        self.noise = self.noise.wrapping_add(1);
        let (yl, yh) = (sign(hi(c), 14), sign(lo(c), 14));
        let clip = self.scissor.map(|v| v as i32);
        let drawn = raster::quarters(yh, yl, clip);
        let lines = self.lines((drawn[0] >> 2).max(0), (drawn[1] >> 2).min(1023) + 1);
        if lines.clone().next().is_none() {
            return;
        }
        let mut p = Prim {
            flip: c >> 55 & 1 != 0,
            levels: (c >> 51 & 7) as u32,
            tile: (c >> 48 & 7) as usize,
            ym: sign(lo(c) >> 16, 14),
            yh,
            xl: sign(hi(w[1]), 28),
            dxldy: sign(lo(w[1]), 30),
            xh: sign(hi(w[2]), 28),
            dxhdy: sign(lo(w[2]), 30),
            dxhdy_neg: lo(w[2]) < 0,
            xm: sign(hi(w[3]), 28),
            dxmdy: sign(lo(w[3]), 30),
            ..Prim::default()
        };
        // Coefficients: lane `i` of an integer word and a fraction word.
        let coef = |int: u64, frac: u64, i: usize| {
            let s = 48 - 16 * i as u32;
            ((((int >> s) & 0xFFFF) << 16) | ((frac >> s) & 0xFFFF)) as u32 as i32
        };
        let mut at = 4;
        if shaded {
            let s = &w[at..at + 8];
            for i in 0..4 {
                p.attr[i] = coef(s[0], s[2], i);
                p.ddx[i] = coef(s[1], s[3], i);
                p.dde[i] = coef(s[4], s[6], i);
                p.ddy[i] = coef(s[5], s[7], i);
            }
            at += 8;
        }
        if textured {
            let s = &w[at..at + 8];
            for i in 0..3 {
                p.attr[S + i] = coef(s[0], s[2], i);
                p.ddx[S + i] = coef(s[1], s[3], i);
                p.dde[S + i] = coef(s[4], s[6], i);
                p.ddy[S + i] = coef(s[5], s[7], i);
            }
            at += 8;
        }
        if zbuf {
            let s = &w[at..at + 2];
            p.attr[Z] = hi(s[0]);
            p.ddx[Z] = lo(s[0]);
            p.dde[Z] = hi(s[1]);
            p.ddy[Z] = lo(s[1]);
        }
        let cycle = self.cycle_type();
        let edges = raster::Edges::new(&p, clip, drawn, cycle == COPY);
        let mut su = self.setup();
        if !su.z_prim {
            // The whole parts of the depth's steps in x and y.
            let slope = |v: i32| {
                let v = (v >> 16) & 0xFFFF;
                if v & 0x8000 != 0 { !v & 0x7FFF } else { v }
            };
            su.dz = whole_slope((slope(p.ddx[Z]) + slope(p.ddy[Z])) as u32);
        }
        let mut cvg = std::mem::take(&mut self.cvg);
        let tri = Triangle::new(&p, self.modes, shaded, textured);
        for y in lines {
            let Some(sp) = edges.span(y) else {
                continue;
            };
            let (x0, x1) = (sp.lx.min(sp.rx), sp.lx.max(sp.rx));
            if cycle == FILL {
                self.fill_row(rdram, y, x0, x1 + 1);
                continue;
            }
            if cycle != COPY {
                raster::coverage(&sp, p.flip, &mut cvg);
                // An edge held to the scissor is at the pixel past it, which
                // isn't covered, and may be another job's.
                let last = x1.min(self.clip()[2] - 1);
                if let Some(row) = self.row(&su, rdram, y, x0, last) {
                    self.triangle_span(&mut su, rdram, &tri, &sp, &cvg, row);
                    continue;
                }
            }
            self.span_singly(&mut su, rdram, &tri, &sp, y, &cvg);
        }
        self.cvg = cvg;
        self.ready = Some(su);
    }

    /// Draw line `y` of a triangle, whose pixels are `sp`, one by one from the
    /// major edge to the minor, stepping the attributes.
    #[inline(never)]
    fn span_singly(
        &self,
        su: &mut Setup,
        rdram: Ram<'_>,
        tri: &Triangle,
        sp: &raster::Span,
        y: i32,
        cvg: &[u8],
    ) {
        let (p, rcp, persp) = (tri.prim, tri.rcp, tri.persp);
        let (sharpen, detail) = (tri.sharpen, tri.detail);
        let flip = p.flip;
        let xinc = if flip { 1 } else { -1 };
        // The steps along the span, by which way it goes.
        let step = tri.step.map(|d| if flip { d } else { d.wrapping_neg() });
        let down = tri.down;
        let min_level = self.prim_min_level as i32;
        let tile = p.tile;
        let (length, off) = if flip {
            (sp.lx - sp.rx, sp.rx - sp.unscrx)
        } else {
            (sp.rx - sp.lx, sp.unscrx - sp.rx)
        };
        let mut a = sp.attr;
        if self.cycle_type() == COPY {
            let run = Run {
                x: sp.rx,
                y,
                way: xinc,
                off,
                length: length + 1,
            };
            self.copy_run(su, rdram, tile, run, |along| {
                let [s, t, w] =
                    [S, T, W].map(|i| a[i].wrapping_add(step[i].wrapping_mul(along)) >> 16);
                let (s, t) = raster::divide(rcp, persp, s, t, w);
                (raster::clamp_coord(s), raster::clamp_coord(t))
            });
            return;
        }
        if off != 0 {
            let n = off & 0xFFF;
            for (v, d) in a.iter_mut().zip(step) {
                *v = v.wrapping_add(d.wrapping_mul(n));
            }
        }
        let mut x = sp.rx;
        for _ in 0..=length {
            'pixel: {
                let c = cvg[x as usize & 1023];
                if if tri.antialias { c == 0 } else { c & 0x80 == 0 } {
                    break 'pixel;
                }
                let full = c == 0xFF;
                let (ox, oy) = raster::SAMPLE[c as usize];
                let (ox, oy) = (ox as i32, oy as i32);
                let z = (a[Z] >> 10) & 0x3F_FFFF;
                let z = if full {
                    z >> 3
                } else {
                    ((z << 2) + ox * tri.z_dx + oy * tri.z_dy) >> 5
                };
                let z = match (z >> 17) & 3 {
                    2 => 0x3_FFFF,
                    3 => 0,
                    _ => z & 0x3_FFFF,
                } as u32;
                let Some(depth) = self.depth(su, rdram, x, y, z, full) else {
                    break 'pixel;
                };
                let mut frag = Fragment {
                    z,
                    cvg: c.count_ones() as i32,
                    tile0: tile,
                    tile1: tile + 1,
                    ..Fragment::default()
                };
                if tri.shaded && su.shade {
                    for i in 0..4 {
                        // Bits 8 and 7 clamp: over 255, or under 0.
                        let v = if full {
                            a[i] >> 16
                        } else {
                            ((a[i] >> 14 << 2) + ox * tri.sample_dx[i] + oy * tri.sample_dy[i]) >> 4
                        };
                        let v = v & 0x1FF;
                        frag.shade[i] = match v >> 7 {
                            2 => 0xFF,
                            3 => 0,
                            _ => v & 0xFF,
                        };
                    }
                }
                if tri.textured {
                    let div = |s: i32, t: i32, w: i32| {
                        raster::divide(rcp, persp, s >> 16, t >> 16, w >> 16)
                    };
                    let (s, t) = div(a[S], a[T], a[W]);
                    frag.st = Some((raster::clamp_coord(s), raster::clamp_coord(t)));
                    if su.dolod {
                        // The level of detail: how far the
                        // coordinates move to the next pixel
                        // and the next line.
                        let (ns, nt) = div(
                            a[S].wrapping_add(step[S]),
                            a[T].wrapping_add(step[T]),
                            a[W].wrapping_add(step[W]),
                        );
                        let (ys, yt) = div(
                            a[S].wrapping_add(down[0]),
                            a[T].wrapping_add(down[1]),
                            a[W].wrapping_add(down[2]),
                        );
                        let clamped = [s, t, ns, nt, ys, yt].iter().any(|v| v & 0x6_0000 != 0);
                        let lod = if clamped {
                            0
                        } else {
                            let lod = raster::lod_between(s, t, ns, nt, 0);
                            raster::lod_between(s, t, ys, yt, lod)
                        };
                        let l = raster::level(lod, clamped, p.levels, min_level, sharpen, detail);
                        frag.lod_frac = l.frac;
                        if su.lod {
                            [frag.tile0, frag.tile1] = l.tiles(tile, p.levels, sharpen, detail);
                        }
                    }
                }
                self.color(su, rdram, x, y, &frag, depth);
            }
            for (v, d) in a.iter_mut().zip(step) {
                *v = v.wrapping_add(d);
            }
            x += xinc;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn depth_round_trips() {
        for z in [0u32, 1000, 0x2_0000, 0x3_8123, 0x3_FFFF] {
            let back = z_decompress(z_compress(z));
            assert!(back <= z && z - back < 64, "{z:#x} -> {back:#x}");
        }
        assert!(z_compress(0x3_FFFF) > z_compress(0x2_0000));
    }

    #[test]
    fn eight_depths_are_as_one() {
        for z in (0..1 << 19).step_by(8) {
            let eight = z_compress_eight(Eight::from_fn(|i| z + i as i32)).array();
            let one = std::array::from_fn(|i| z_compress(z as u32 + i as u32) as i32);
            assert_eq!(eight, one, "{z:x}");
        }
        for v in (0..1 << 16).step_by(8) {
            let eight = z_decompress_eight(Eight::from_fn(|i| v + i as i32)).array();
            let one = std::array::from_fn(|i| z_decompress((v + i as i32) as u16) as i32);
            assert_eq!(eight, one, "{v:x}");
        }
    }

    /// Whether a one-cycle rectangle of the primitive colour, with `alpha`,
    /// draws its pixel in `modes`.
    fn draws(modes: u64, alpha: u8) -> bool {
        draws_over(modes, alpha, &mut [0; 8], |_| {})
    }

    /// [`draws`], over the pixel in the first half of `rdram`, whose depth is
    /// in the second, with the state changed by `with`.
    fn draws_over(modes: u64, alpha: u8, rdram: &mut [u8; 8], with: impl Fn(&mut State)) -> bool {
        let mut st = State {
            modes,
            z_addr: 4,
            // The combiner's second cycle: nothing times nothing, plus the
            // primitive colour.
            combine: 31 << 32 | 7 << 18 | 3 << 6 | 3,
            prim: [255, 255, 255, alpha],
            blend: [0, 0, 0, 128],
            scissor: [0, 0, 4, 4],
            color: crate::rdp::Image {
                size: 2,
                width: 1,
                ..Default::default()
            },
            ..State::default()
        };
        with(&mut st);
        rdram[..4].fill(0);
        st.fill_rectangle([4, 4, 0, 0], Ram::new(rdram, &mut []));
        rdram[0] != 0
    }

    #[test]
    fn alpha_compare_draws_from_its_threshold_up() {
        const COMPARE: u64 = 1;
        const NOISE: u64 = 1 << 1;
        let at = |alpha, threshold| {
            draws_over(COMPARE, alpha, &mut [0; 8], |st| st.blend[3] = threshold)
        };
        assert!(at(100, 100) && !at(99, 100));
        assert!(at(0, 0), "even with no alpha");
        // Against noise, more of it is drawn the more alpha there is.
        let drawn = |alpha| {
            (0..1000)
                .filter(|&n| {
                    draws_over(COMPARE | NOISE, alpha, &mut [0; 8], |st| {
                        st.noise = n;
                        st.blend[3] = 255;
                    })
                })
                .count()
        };
        assert_eq!(drawn(255), 1000);
        assert!((400..600).contains(&drawn(128)), "{}", drawn(128));
        assert!(drawn(0) < 20, "{}", drawn(0));
    }

    /// The depth modes: comparing with the primitive's own depth.
    const Z_PRIM: u64 = 1 << 2;
    const Z_COMPARE: u64 = 1 << 4;
    const Z_UPDATE: u64 = 1 << 5;
    const Z_MODE: u32 = 10;

    /// Whether a rectangle at depth `z` (18 bits, the last 3 clear) and of
    /// slope `dz` is drawn over depth `old` in depth mode `mode`.
    fn passes(mode: u32, z: u32, dz: u16, old: u32) -> bool {
        let mut rdram = [0; 8];
        rdram[4..6].copy_from_slice(&z_compress(old).to_be_bytes());
        let modes = Z_PRIM | Z_COMPARE | (mode as u64) << Z_MODE;
        draws_over(modes, 255, &mut rdram, |st| {
            st.prim_z = (z >> 3) as u16;
            st.prim_dz = dz;
        })
    }

    #[test]
    fn equal_depths_hide_whole_pixels() {
        for mode in [0, 1, TRANSLUCENT] {
            assert!(passes(mode, 0x3_9000, 0, 0x3_9010));
            assert!(!passes(mode, 0x3_9000, 0, 0x3_9000), "mode {mode}");
            // Nothing is behind a cleared buffer.
            assert!(passes(mode, 0x3_FFF8, 0, Z_FAR));
        }
        // Part of a pixel, at the seam of two triangles.
        let mut st = State {
            modes: Z_PRIM | Z_COMPARE,
            prim_z: 0x3_9000u32.div_euclid(8) as u16,
            ..State::default()
        };
        let mut rdram = [0; 8];
        rdram[..2].copy_from_slice(&z_compress(0x3_9000).to_be_bytes());
        for (mode, seam) in [(0, true), (TRANSLUCENT, false)] {
            st.modes = Z_PRIM | Z_COMPARE | (mode as u64) << Z_MODE;
            let su = st.setup();
            let mut meets = |full| {
                st.depth(&su, Ram::new(&mut rdram, &mut []), 0, 0, 0, full)
                    .is_some()
            };
            assert!(!meets(true));
            assert_eq!(meets(false), seam);
        }
    }

    #[test]
    fn decals_reach_as_far_as_their_slope() {
        const AT: u32 = 0x3_9000;
        // The slope given is a power of two, 8 depths to each step.
        for (dz, reach) in [(1, 8), (16, 128), (0x40, 0x200)] {
            for (z, drawn) in [
                (AT, true),
                (AT + reach, true),
                (AT - reach, true),
                (AT + reach + 8, false),
                (AT - reach - 8, false),
            ] {
                assert_eq!(passes(DECAL, z, dz, AT), drawn, "{dz:x} at {z:x}");
            }
        }
        // Only on a surface.
        assert!(!passes(DECAL, 0x3_FFF8, 0x40, Z_FAR));
        // Near depths are stored coarsely, and reach farther.
        assert!(passes(DECAL, 0x1000 + 0x80, 1, 0x1000));
    }

    #[test]
    fn the_depth_buffer_keeps_the_slope() {
        for (dz, bits) in [(1, 0), (8, 0), (0x10, 1), (0x100, 2), (0x8000, 3)] {
            let mut rdram = [0xFF, 0xFF, 0, 0, 0xFF, 0xFC, 0, 0];
            assert!(draws_over(
                Z_PRIM | Z_COMPARE | Z_UPDATE,
                255,
                &mut rdram,
                |st| {
                    st.prim_z = 0x7200;
                    st.prim_dz = dz;
                }
            ));
            let stored = u16::from_be_bytes([rdram[4], rdram[5]]);
            assert_eq!(z_decompress(stored), 0x3_9000);
            assert_eq!(stored & 3, bits, "{dz:x}");
        }
        assert_eq!(
            [0, 1, 2, 3, 5, 0x4000].map(whole_slope),
            [1, 3, 4, 4, 8, 0x8000]
        );
    }

    /// Copying one 16-bit texel, `raw`, to a framebuffer of `size`.
    fn copies(raw: u16, size: u32, low: u64) -> Option<u16> {
        let mut st = State {
            modes: (COPY as u64) << 52 | low,
            blend: [0, 0, 0, 0x80],
            scissor: [0, 0, 4, 4],
            color: crate::rdp::Image {
                size,
                width: 1,
                ..Default::default()
            },
            ..State::default()
        };
        st.tiles[0].size = 2;
        st.tiles[0].line = 1;
        st.tmem[..2].copy_from_slice(&raw.to_be_bytes());
        let mut rdram = [0x55; 8];
        st.texture_rectangle(
            &[0x24 << 56, 4 << 26 | 1 << 10],
            false,
            Ram::new(&mut rdram, &mut []),
        );
        let got = u16::from_be_bytes([rdram[0], rdram[1]]);
        (got != 0x5555).then_some(got)
    }

    /// What copying a rectangle from `(s, t)` = (1, 0) of an 8 by 1 texture
    /// to 16 pixels of an 8-bit image leaves there, 0x55 where nothing is.
    fn copies_bytes(size: u32, modes: u64, texture: [u8; 16]) -> [u8; 16] {
        let mut st = State {
            modes: (COPY as u64) << 52 | modes,
            blend: [0, 0, 0, 0x80],
            scissor: [0, 0, 64, 4],
            color: crate::rdp::Image {
                size: 1,
                width: 16,
                ..Default::default()
            },
            ..State::default()
        };
        st.tiles[0].size = size;
        st.tiles[0].line = 2;
        st.tmem[..16].copy_from_slice(&texture);
        // Entry n of the palette is n in its high byte, and !n in its low.
        for (i, entry) in st.tmem[0x800..]
            .as_chunks_mut::<2>()
            .0
            .iter_mut()
            .enumerate()
        {
            *entry = [(i / 4) as u8, !(i / 4) as u8];
        }
        let mut rdram = [0x55; 16];
        // Four texels each eight bytes.
        let rectangle = [
            0x24 << 56 | (15 * 4) << 44,
            32 << 48 | (4 << 10) << 16 | 1 << 10,
        ];
        st.texture_rectangle(&rectangle, false, Ram::new(&mut rdram, &mut []));
        rdram
    }

    #[test]
    fn copy_mode_moves_eight_bytes_to_an_8_bit_image() {
        let texture = std::array::from_fn(|i| i as u8 * 0x11);
        // A palette's entries: the high byte, twice.
        const TLUT: u64 = 1 << 47;
        let entries = |n: [u8; 8]| std::array::from_fn(|i| n[i / 2]);
        let all = [0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88];
        assert_eq!(copies_bytes(1, TLUT, texture), entries(all));
        // 16-bit texels.
        let texels: [u8; 16] = std::array::from_fn(|i| texture.get(i + 2).copied().unwrap_or(0));
        assert_eq!(copies_bytes(2, 0, texture)[..14], texels[..14]);
        // 8-bit ones: four, then the words that the third and fourth are in.
        let bytes = [0x11, 0x22, 0x33, 0x44, 0x22, 0x33, 0x44, 0x55];
        assert_eq!(copies_bytes(1, 0, texture)[..8], bytes);
        // Alpha compare draws bytes of 80h and up.
        let drawn = copies_bytes(
            2,
            1,
            [0, 0, 1, 2, 3, 4, 0x80, 0x7F, 0x7F, 0xFF, 0, 0, 0, 0, 0, 0],
        );
        assert_eq!(drawn[..8], [0x55, 0x55, 0x55, 0x55, 0x80, 0x55, 0x55, 0xFF]);
    }

    /// Copies to a 16-bit image, 16 pixels wide, from a texture whose texels
    /// are ten times their line and their place on it.
    fn copies_texels(draw: impl FnOnce(&mut State, Ram<'_>)) -> Vec<u16> {
        let mut st = State {
            modes: (COPY as u64) << 52,
            scissor: [0, 0, 64, 16],
            color: crate::rdp::Image {
                size: 2,
                width: 16,
                ..Default::default()
            },
            ..State::default()
        };
        st.tiles[0].size = 2;
        st.tiles[0].line = 4;
        for t in 0..8usize {
            for s in 0..16usize {
                // Odd lines have their words swapped.
                let at = (t * 32 + s * 2) ^ ((t & 1) * 4);
                let texel = (t * 100 + s) as u16;
                st.tmem[at..][..2].copy_from_slice(&texel.to_be_bytes());
            }
        }
        let mut rdram = [0xFF; 128];
        draw(&mut st, Ram::new(&mut rdram, &mut []));
        let (pixels, _) = rdram.as_chunks();
        pixels.iter().map(|&p| u16::from_be_bytes(p)).collect()
    }

    /// Four pixels at a time, side by side in the texture, whatever a step is.
    #[test]
    fn copy_mode_moves_four_pixels_to_a_16_bit_image() {
        // 8 pixels by 2 lines from (1, 0).
        let copy = |flip: bool, dsdx: u64, dtdy: u64| {
            let words = [(7 * 4) << 44 | (7 << 32), 32 << 48 | dsdx << 16 | dtdy];
            let got = copies_texels(|st, ram| st.texture_rectangle(&words, flip, ram));
            [got[..8].to_vec(), got[16..24].to_vec()]
        };
        let one = 1 << 10;
        assert_eq!(
            copy(false, 4 * one, one),
            [
                [1, 2, 3, 4, 5, 6, 7, 8],
                [101, 102, 103, 104, 105, 106, 107, 108]
            ]
        );
        // Half as wide.
        assert_eq!(copy(false, 2 * one, one)[0], [1, 2, 3, 4, 3, 4, 5, 6]);
        // Flipped, s goes down the lines and t along them.
        assert_eq!(
            copy(true, 2 * one, one),
            [
                [1, 2, 3, 4, 101, 102, 103, 104],
                [3, 4, 5, 6, 103, 104, 105, 106]
            ]
        );
    }

    #[test]
    fn copy_mode_triangles_step_every_four_pixels() {
        // From x = 0 to 12 on lines 0 and 1; s steps by 4, t by 1.
        let quarter = |v: u64| v << 48;
        let words = [
            0x0A << 56 | 1 << 55 | 8 << 32 | 8 << 16,
            quarter(11),
            0,
            quarter(11),
            32 << 48,
            (4 * 32) << 48 | 32 << 32,
            0,
            0,
            0,
            0,
            0,
            0,
        ];
        let got = copies_texels(|st, ram| st.triangle(&words, ram));
        assert_eq!(
            got[..12],
            [1, 2, 3, 4, 105, 106, 107, 108, 209, 210, 211, 212]
        );
    }

    /// Which half of the fill colour a 16-bit pixel takes goes by its address.
    #[test]
    fn a_16_bit_image_is_filled_by_address() {
        for addr in [0, 2] {
            let mut rdram = [0; 16];
            let st = State {
                color: crate::rdp::Image {
                    size: 2,
                    width: 3,
                    addr,
                    ..Default::default()
                },
                fill: 0x1111_2222,
                ..State::default()
            };
            st.fill_row(Ram::new(&mut rdram, &mut []), 0, 0, 3);
            st.fill_row(Ram::new(&mut rdram, &mut []), 1, 0, 3);
            let mut want = [0; 16];
            for at in addr as usize..addr as usize + 12 {
                want[at] = [0x11, 0x22][at >> 1 & 1];
            }
            assert_eq!(rdram, want);
        }
    }

    /// The blender's result goes to an 8-bit image as red or green, by the
    /// address, and memory reads back as grey.
    #[test]
    fn an_8_bit_image_takes_red_and_green() {
        for addr in 0..4 {
            let mut rdram = [0; 16];
            let st = State {
                color: crate::rdp::Image {
                    size: 1,
                    width: 3,
                    addr,
                    ..Default::default()
                },
                fill: 0x1122_3344,
                ..State::default()
            };
            let ram = Ram::new(&mut rdram, &mut []);
            for (x, y) in [(0, 0), (1, 0), (2, 0), (0, 1), (1, 1), (2, 1)] {
                st.put_color(ram, x, y, [1, 2, 3, 4], 0);
                let v = 1 + (addr as i32 + y * 3 + x) % 2;
                assert_eq!(st.get_color(ram, x, y)[..3], [v; 3]);
                // It always reads as a whole pixel.
                assert_eq!(st.get_cvg(ram, x, y), WHOLE);
            }
            // Filled by the address too.
            st.fill_row(ram, 1, 0, 3);
            let at = addr as usize + 3;
            let want: Vec<u8> = (at..at + 3).map(|a| (a % 4 + 1) as u8 * 0x11).collect();
            assert_eq!(rdram[at..at + 3], want);
        }
    }

    #[test]
    fn copy_mode_compares_the_texel_it_copies() {
        assert_eq!(copies(0x1234, 2, 0), Some(0x1234));
        assert_eq!(copies(0x1235, 2, 1), Some(0x1235));
        assert_eq!(copies(0x1234, 2, 1), None);
    }

    #[test]
    fn cutouts_drop_pixels_left_without_coverage() {
        const COMPARE: u64 = 1;
        const AA: u64 = 1 << 3;
        const CVG_X_ALPHA: u64 = 1 << 12;
        const ALPHA_CVG: u64 = 1 << 13;
        assert!(draws(AA, 0));
        assert!(!draws(AA | CVG_X_ALPHA, 0));
        // An eighth of the coverage is the least that is drawn.
        assert!(!draws(AA | CVG_X_ALPHA, 31));
        assert!(draws(AA | CVG_X_ALPHA, 32));
        assert!(draws(AA | CVG_X_ALPHA, 255));
        // Without anti-aliasing the coverage left doesn't matter.
        assert!(draws(CVG_X_ALPHA, 0));
        // Alpha compare takes the coverage for the alpha.
        assert!(!draws(AA | COMPARE, 64));
        assert!(draws(AA | COMPARE | ALPHA_CVG, 64));
        assert!(!draws(AA | COMPARE | ALPHA_CVG | CVG_X_ALPHA, 64));
    }

    #[test]
    fn partial_coverage_scales_with_alpha() {
        let mut st = State {
            modes: 1 << 3 | 1 << 12 | 1 << 13,
            ..State::default()
        };
        let su = st.setup();
        assert_eq!(cover(&su, 255, 8), Some((255, 8)));
        assert_eq!(cover(&su, 255, 4), Some((128, 4)));
        assert_eq!(cover(&su, 128, 2), Some((32, 1)));
        assert_eq!(cover(&su, 128, 1), None);
    }

    /// The red of a two-cycle rectangle, given each cycle's A, B, C and D
    /// as the command numbers them. The primitive's colour is 200 and its
    /// alpha 255; the environment's colour is 100.
    fn two_cycles(first: [u64; 4], second: [u64; 4]) -> i32 {
        let [a0, b0, c0, d0] = first;
        let [a1, b1, c1, d1] = second;
        let st = &mut State {
            modes: 1 << 52,
            combine: a0 << 52
                | b0 << 28
                | c0 << 47
                | d0 << 15
                | a1 << 37
                | b1 << 24
                | c1 << 32
                | d1 << 6,
            prim: [200, 200, 200, 255],
            env: [100, 100, 100, 128],
            scissor: [0, 0, 4, 4],
            color: crate::rdp::Image {
                size: 3,
                width: 1,
                ..Default::default()
            },
            ..State::default()
        };
        let mut rdram = [0; 8];
        st.fill_rectangle([4, 4, 0, 0], Ram::new(&mut rdram, &mut []));
        rdram[0] as i32
    }

    #[test]
    fn the_first_cycle_is_not_clamped() {
        const COMBINED: u64 = 0;
        const PRIM: u64 = 3;
        const ENV: u64 = 5;
        const PRIM_A: u64 = 10;
        const ONE: u64 = 6;
        // As A, B, C or D, 15, 15, 31 and 7 are nothing.
        let sum = [PRIM, 15, PRIM_A, ENV]; // 200 + 100 = 300
        assert_eq!(two_cycles(sum, [15, 15, 31, COMBINED]), 255);
        assert_eq!(two_cycles(sum, [COMBINED, PRIM, PRIM_A, 7]), 99);
        // 100 - 200 = -100: an overflow below is kept too.
        let under = [ENV, PRIM, PRIM_A, 7];
        assert_eq!(two_cycles(under, [15, 15, 31, COMBINED]), 0);
        assert_eq!(two_cycles(under, [COMBINED, 15, PRIM_A, PRIM]), 100);
        // The multiplier reads the 9 bits as signed: 300 is -212 there.
        assert_eq!(two_cycles(sum, [ENV, PRIM, COMBINED, 7]), 83);
        // One is 256: it leaves what it multiplies as it was.
        assert_eq!(
            two_cycles([ONE, 15, PRIM_A, 7], [15, 15, 31, COMBINED]),
            255
        );
    }

    #[test]
    fn combiner_nine_bits() {
        let clamp = |v: i32| wide9(v).clamp(0, 255);
        assert_eq!([300, -5, 128].map(clamp), [255, 0, 128]);
        assert_eq!([0x17F, 0x180, 0x1FF].map(wide9), [0x17F, -0x80, -1]);
        assert_eq!([0xFF, 0x100, 0x1FF].map(signed9), [0xFF, -0x100, -1]);
    }
}
