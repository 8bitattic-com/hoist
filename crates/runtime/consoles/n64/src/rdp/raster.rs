//! The RDP's rasteriser in its own fixed point: the edge walker, which
//! steps a primitive's edges a quarter line at a time into spans, each
//! pixel's coverage of the span, and the texture coordinate divide and
//! level of detail.
//!
//! Attributes are kept as the RDP keeps them, s15.16, and stepped by
//! addition: shade (red, green, blue, alpha), texture (s, t, w) and depth.

use super::eight::Eight;

/// Attribute lanes.
pub(super) const S: usize = 4;
pub(super) const T: usize = 5;
pub(super) const W: usize = 6;
pub(super) const Z: usize = 7;

/// `v`'s low `bits` bits, sign-extended.
#[inline(always)]
pub(super) fn sign(v: i32, bits: u32) -> i32 {
    (v << (32 - bits)) >> (32 - bits)
}

/// A primitive as the edge walker takes it: a triangle's edges and
/// coefficients, or a rectangle made into one.
#[derive(Clone, Copy, Default)]
pub(super) struct Prim {
    /// Whether the major edge is on the left.
    pub flip: bool,
    pub tile: usize,
    /// The highest mipmap level.
    pub levels: u32,
    /// Lines, s11.2: middle (where the minor edges meet) and top.
    pub ym: i32,
    pub yh: i32,
    /// Edges, s15.16 at their top, and their slopes: the lower minor,
    /// the major and the upper minor.
    pub xl: i32,
    pub dxldy: i32,
    pub xh: i32,
    pub dxhdy: i32,
    /// The major slope's sign as given (which quarter line the
    /// attributes are taken on).
    pub dxhdy_neg: bool,
    pub xm: i32,
    pub dxmdy: i32,
    /// Attributes at the major edge's top, and their steps in x, along
    /// the major edge and in y.
    pub attr: [i32; 8],
    pub ddx: [i32; 8],
    pub dde: [i32; 8],
    pub ddy: [i32; 8],
}

/// A line of a primitive as the edge walker leaves it.
#[derive(Clone, Copy)]
#[cfg_attr(test, derive(Debug, Default, PartialEq))]
pub(super) struct Span {
    /// The pixels it touches, from the minor side to the major.
    pub lx: i32,
    pub rx: i32,
    /// The major edge's pixel before the scissor.
    pub unscrx: i32,
    /// Each quarter line's edges in eighths of a pixel, after the scissor,
    /// and whether it is outside the primitive.
    pub major: [i32; 4],
    pub minor: [i32; 4],
    pub invalid: [bool; 4],
    /// The attributes at `unscrx`.
    pub attr: [i32; 8],
}

/// The scissor's edges, quarter pixels: left, top, right, bottom.
pub(super) type Clip = [i32; 4];

/// The quarter lines a primitive from `yh` to `yl` is drawn on: the first,
/// and the one past the last. The edge walker compares them with the scissor
/// by their bits: 13 is a line's sign and 12 its overflow.
pub(super) fn quarters(yh: i32, yl: i32, clip: Clip) -> [i32; 2] {
    let [_, top, _, bottom] = clip;
    let past = if yl & 0x2000 != 0 {
        yl
    } else if yl & 0x1000 != 0 {
        bottom
    } else if (yl & 0xFFF) < bottom {
        yl
    } else {
        bottom
    };
    let first = if yh & 0x2000 != 0 {
        top
    } else if yh & 0x1000 != 0 || yh >= top {
        yh
    } else {
        top
    };
    [first, past]
}

/// A primitive's edges, to have any line's [`Span`] from. The RDP steps them
/// down a quarter line at a time; a product is where that many steps lead.
pub(super) struct Edges<'a> {
    p: &'a Prim,
    /// The quarter lines drawn ([`quarters`]).
    drawn: [i32; 2],
    /// The scissor's left and right, in eighths of a pixel.
    left: i32,
    right: i32,
    /// The quarter line of its line that the attributes are taken on.
    on: usize,
    /// The attributes on the first line, what is added to them on `on`, and
    /// their steps to the next line, and in x for each 256th of a pixel.
    attr: Eight,
    diff: Eight,
    down: Eight,
    across: Eight,
}

impl<'a> Edges<'a> {
    pub fn new(p: &'a Prim, clip: Clip, drawn: [i32; 2], copy: bool) -> Edges<'a> {
        // The coefficients hold at the major edge on its first quarter line;
        // on its last, they move on three quarters of a line.
        let first = p.dxhdy_neg ^ p.flip;
        let diff = |i: usize| {
            let (de, dy) = (p.dde[i] & !0x1FF, p.ddy[i] & !0x1FF);
            de - (de >> 2) - dy + (dy >> 2)
        };
        let none = Eight::splat(0);
        Edges {
            p,
            drawn,
            left: clip[0] << 1,
            right: clip[2] << 1,
            on: if first { 0 } else { 3 },
            attr: Eight::new(p.attr),
            diff: if first { none } else { Eight::from_fn(diff) },
            down: Eight::new(p.dde),
            across: if copy {
                none
            } else {
                (Eight::new(p.ddx) >> 8) & !1
            },
        }
    }

    /// Edges, in s15.16, in eighths of a pixel and held to the scissor, and
    /// whether each was under its left or over its right.
    #[inline(always)]
    fn scissor(&self, x: Eight) -> (Eight, Eight, Eight) {
        let (left, right) = (Eight::splat(self.left), Eight::splat(self.right));
        let sticky = x.has(0x3FFE) & 1;
        let at = x >> 13;
        let under = x.has(0x800_0000) | ((at & 0x1FFE) | sticky).less(left) & !x.has(0x400_0000);
        let v = under.pick(left, (at & 0x3FFE) | sticky);
        let over = v.has(0x2000) | !(v & 0x1FFF).less(right);
        (over.pick(right, v) & 0x1FFF, under, over)
    }

    /// Line `y`, which is one of those drawn, or `None` if nothing is there.
    #[inline(always)]
    pub fn span(&self, y: i32) -> Option<Span> {
        let p = self.p;
        // The edges start on the line of the top, and the minor one changes
        // at the middle.
        let top = p.yh & !3;
        let from = |x: i32, dx: i32, quarters: i32| {
            (x & !1).wrapping_add(((dx >> 2) & !1).wrapping_mul(quarters))
        };
        let k = y * 4;
        // The major edge on the four quarter lines, and the minor.
        let x = Eight::from_fn(|i| {
            let k = k + (i & 3) as i32;
            if i < 4 {
                from(p.xh, p.dxhdy, k - top)
            } else if p.ym >= top && k >= p.ym {
                from(p.xl, p.dxldy, k - p.ym)
            } else {
                from(p.xm, p.dxmdy, k - top)
            }
        });
        let (edges, under, over) = self.scissor(x);
        if under.all() || over.all() {
            return None;
        }
        let x = x.array();
        let edges = edges.array();
        let field = |x: i32| (x ^ (1 << 27)) & (0x3FFF << 14);
        let (mut major, mut minor, mut invalid) = ([0; 4], [0; 4], [false; 4]);
        // The span reaches from the minor edge's farthest pixel to the major's.
        let (mut lo, mut hi) = (0xFFF, 0);
        for i in 0..4 {
            (major[i], minor[i]) = (edges[i], edges[i + 4]);
            let (l, r, cross) = if p.flip {
                (major[i], minor[i], field(x[i + 4]) < field(x[i]))
            } else {
                (minor[i], major[i], field(x[i]) < field(x[i + 4]))
            };
            let k = k + i as i32;
            invalid[i] = k < self.drawn[0] || k >= self.drawn[1] || cross;
            if !invalid[i] {
                (lo, hi) = (lo.min(l >> 3), hi.max(r >> 3));
            }
        }
        if hi < lo {
            return None;
        }
        let x = x[self.on];
        let attr = self.attr + self.down * (y - (top >> 2));
        let attr = (attr & !0x1FF) + self.diff - self.across * ((x >> 8) & 0xFF);
        Some(Span {
            lx: if p.flip { hi } else { lo },
            rx: if p.flip { lo } else { hi },
            unscrx: sign(x >> 16, 12),
            major,
            minor,
            invalid,
            attr: (attr & !0x3FF).array(),
        })
    }
}

/// The covered samples of a span's pixels, from `lx` to `rx`, into `cvg`:
/// a pixel has eight, two on each quarter line, at eighths 0 and 4 on the
/// even quarter lines and 2 and 6 on the odd. Bit 7 is the first quarter
/// line's left sample, the one that decides a pixel without anti-aliasing.
pub(super) fn coverage(s: &Span, flip: bool, cvg: &mut [u8]) {
    let (start, end) = if flip { (s.rx, s.lx) } else { (s.lx, s.rx) };
    if end < start {
        return;
    }
    let (start, end) = (start as usize, end as usize);
    cvg[start..=end].fill(0xFF);
    // The samples at and right of an edge at `x`, or left of it.
    let right_of = |x: i32, mask: u32| (0xF >> ((((x & 7) + 1) >> 1) as u32)) & mask;
    let left_of = |x: i32, mask: u32| (0xF0 >> ((((x & 7) + 1) >> 1) as u32)) & mask;
    for i in 0..4 {
        let mask = 0xA >> (i & 1);
        let shift = (i as u32).wrapping_sub(2) & 4;
        let clear = !((mask << shift) as u8);
        if s.invalid[i] {
            for c in &mut cvg[start..=end] {
                *c &= clear;
            }
            continue;
        }
        // The left edge and the right, by which side the major is on.
        let (l, r) = if flip {
            (s.major[i], s.minor[i])
        } else {
            (s.minor[i], s.major[i])
        };
        let (li, ri) = ((l >> 3) as usize, (r >> 3) as usize);
        for c in &mut cvg[start..(li + 1).max(start)] {
            *c &= clear;
        }
        for c in &mut cvg[ri.min(end + 1)..=end] {
            *c &= clear;
        }
        if ri > li {
            cvg[li] |= (right_of(l, mask) << shift) as u8;
            cvg[ri] |= (left_of(r, mask) << shift) as u8;
        } else if ri == li {
            cvg[li] |= ((right_of(l, mask) & left_of(r, mask)) << shift) as u8;
        }
    }
}

/// For a pixel's coverage, its first covered sample: how many eighths
/// right of the corner (in quarters of a pixel, 0 to 3) and how many
/// quarter lines down. A partly covered pixel's shade and depth are
/// taken there, inside the primitive.
pub(super) const SAMPLE: [(u8, u8); 256] = {
    let mut t = [(0, 0); 256];
    let mut i = 0;
    while i < 256 {
        let m = i as u32;
        // The samples by quarter line, top first, four columns a line.
        let mask = (m & 0x5) | ((m & 0x5A) << 4) | ((m & 0xA0) << 8);
        let mut y = 0;
        while y < 3 && mask & (0xF000 >> (y * 4)) == 0 {
            y += 1;
        }
        let row = (mask >> ((3 - y) * 4)) & 0xF;
        let x = if row & 8 != 0 {
            0
        } else if row & 4 != 0 {
            1
        } else if row & 2 != 0 {
            2
        } else if row & 1 != 0 {
            3
        } else {
            0
        };
        t[i] = (x as u8, y as u8);
        i += 1;
    }
    t
};

/// The reciprocal unit's points and slopes, by the top six bits of a
/// normalised w.
const NORM_POINT: [i32; 64] = [
    0x4000, 0x3f04, 0x3e10, 0x3d22, 0x3c3c, 0x3b5d, 0x3a83, 0x39b1, 0x38e4, 0x381c, 0x375a, 0x369d,
    0x35e5, 0x3532, 0x3483, 0x33d9, 0x3333, 0x3291, 0x31f4, 0x3159, 0x30c3, 0x3030, 0x2fa1, 0x2f15,
    0x2e8c, 0x2e06, 0x2d83, 0x2d03, 0x2c86, 0x2c0b, 0x2b93, 0x2b1e, 0x2aab, 0x2a3a, 0x29cc, 0x2960,
    0x28f6, 0x288e, 0x2828, 0x27c4, 0x2762, 0x2702, 0x26a4, 0x2648, 0x25ed, 0x2594, 0x253d, 0x24e7,
    0x2492, 0x243f, 0x23ee, 0x239e, 0x234f, 0x2302, 0x22b6, 0x226c, 0x2222, 0x21da, 0x2193, 0x214d,
    0x2108, 0x20c5, 0x2082, 0x2041,
];
const NORM_SLOPE: [i32; 64] = [
    0xf03, 0xf0b, 0xf11, 0xf19, 0xf20, 0xf25, 0xf2d, 0xf32, 0xf37, 0xf3d, 0xf42, 0xf47, 0xf4c,
    0xf50, 0xf55, 0xf59, 0xf5d, 0xf62, 0xf64, 0xf69, 0xf6c, 0xf70, 0xf73, 0xf76, 0xf79, 0xf7c,
    0xf7f, 0xf82, 0xf84, 0xf87, 0xf8a, 0xf8c, 0xf8e, 0xf91, 0xf93, 0xf95, 0xf97, 0xf99, 0xf9b,
    0xf9d, 0xf9f, 0xfa1, 0xfa3, 0xfa4, 0xfa6, 0xfa8, 0xfa9, 0xfaa, 0xfac, 0xfae, 0xfaf, 0xfb0,
    0xfb2, 0xfb3, 0xfb5, 0xfb5, 0xfb7, 0xfb8, 0xfb9, 0xfba, 0xfbc, 0xfbc, 0xfbe, 0xfbe,
];

/// For each 15-bit w, its reciprocal (high bits) and the shift that
/// normalised it (low four).
pub(super) type Reciprocals = [u32; 0x8000];

pub(super) fn reciprocals() -> &'static Reciprocals {
    static TABLE: std::sync::OnceLock<Box<Reciprocals>> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        let mut t = Box::new([0; 0x8000]);
        for (i, e) in t.iter_mut().enumerate() {
            let i = i as i32;
            let shift = (1..=14).find(|k| (i << k) & 0x8000 != 0).unwrap_or(15) - 1;
            let norm = (i << shift) & 0x3FFF;
            let frac = (norm & 0xFF) << 2;
            let top = (norm >> 8) as usize;
            let slope = (NORM_SLOPE[top] | !0x3FF) + 1;
            let rcp = (((slope * frac) >> 10) + NORM_POINT[top]) & 0x7FFF;
            *e = (shift | rcp << 4) as u32;
        }
        t
    })
}

/// Texture coordinates from s, t and w (their top 16 bits): divided by w
/// when `persp`, as 17 bits with bits 17 and 18 flagging under- and
/// overflow.
#[inline(always)]
pub(super) fn divide(rcp: &Reciprocals, persp: bool, s: i32, t: i32, w: i32) -> (i32, i32) {
    let (s, t) = (sign(s, 16), sign(t, 16));
    if !persp {
        return (s & 0x1FFFF, t & 0x1FFFF);
    }
    let carry = sign(w, 16) <= 0;
    let e = rcp[(w & 0x7FFF) as usize] as i32;
    let (shift, r) = (e & 0xF, e >> 4);
    let mask = ((1 << 30) - 1) & -((1 << 29) >> shift);
    let one = |v: i32| {
        let prod = v.wrapping_mul(r);
        let out = prod & mask;
        let (v, prod) = if shift != 0xE {
            let p = prod >> (13 - shift);
            (p, p)
        } else {
            (prod << 1, prod)
        };
        let mut flags = if out != mask && out != 0 {
            if prod & (1 << 29) == 0 {
                2 << 17
            } else {
                1 << 17
            }
        } else {
            0
        };
        if carry {
            flags |= 2 << 17;
        }
        (v & 0x1FFFF) | flags
    };
    (one(s), one(t))
}

/// A divided coordinate held to 16 bits for the texture unit: overflow
/// becomes the largest, underflow the smallest.
#[inline(always)]
pub(super) fn clamp_coord(v: i32) -> i32 {
    let v = if v & 0x40000 != 0 {
        0x7FFF
    } else if v & 0x20000 != 0 {
        0x8000
    } else {
        match v & 0x18000 {
            0x8000 => 0x7FFF,
            0x10000 => 0x8000,
            _ => v & 0xFFFF,
        }
    };
    sign(v, 16)
}

/// [`divide`] for eight pixels. All it does with a pixel's shift, but for the
/// flags, is done by multiplying: the quotient's 17 bits are the product's
/// from `13 - shift` up.
#[inline(always)]
pub(super) fn divide_eight(
    rcp: &Reciprocals,
    persp: bool,
    s: Eight,
    t: Eight,
    w: Eight,
) -> (Eight, Eight) {
    if !persp {
        return (s & 0x1FFFF, t & 0x1FFFF);
    }
    let carry = !Eight::splat(0).less(w) & (2 << 17);
    let w = w.array();
    let e = Eight::from_fn(|i| rcp[(w[i] & 0x7FFF) as usize] as i32);
    let (r, shift) = (e >> 4, e & 0xF);
    let up = shift.power();
    // The product's bits above the quotient's must all be its sign's, up to
    // bit 29, which no product is past.
    let limit = (Eight::splat(29) - shift).power();
    let one = |v: Eight| {
        let product = v * r;
        let negative = product.less(Eight::splat(0));
        let out = !(product ^ negative).less(limit);
        let flags = out & negative.pick(Eight::splat(1 << 17), Eight::splat(2 << 17));
        ((product * up) >> 13) & 0x1FFFF | flags | carry
    };
    (one(s), one(t))
}

/// [`clamp_coord`] for eight pixels. Without a flag, the coordinate has 17 bits,
/// and only the clamp to 16 is left.
#[inline(always)]
pub(super) fn clamp_coord_eight(v: Eight) -> Eight {
    let held = v.sign(17).clamp(-0x8000, 0x7FFF);
    let held = v.has(0x20000).pick(Eight::splat(-0x8000), held);
    v.has(0x40000).pick(Eight::splat(0x7FFF), held)
}

/// [`lod_between`] for eight pixels.
#[inline(always)]
pub(super) fn lod_between_eight(
    s0: Eight,
    t0: Eight,
    s1: Eight,
    t1: Eight,
    previous: Eight,
) -> Eight {
    let delta = |a: Eight, b: Eight| {
        let d = b.sign(17) - a.sign(17);
        d.has(0x20000).pick(!d & 0x1FFFF, d)
    };
    let d = delta(s0, s1).max(delta(t0, t1)).max(previous);
    d & 0x7FFF | d.has(0x1C000) & 0x4000
}

/// The level of detail from the change in s and t to the next pixel or
/// line (divided coordinates), as 15 bits; bit 14 flags it too large.
#[inline(always)]
pub(super) fn lod_between(s0: i32, t0: i32, s1: i32, t1: i32, previous: i32) -> i32 {
    let delta = |a: i32, b: i32| {
        let d = sign(b, 17) - sign(a, 17);
        if d & 0x20000 != 0 { !d & 0x1FFFF } else { d }
    };
    let d = delta(s0, s1).max(delta(t0, t1)).max(previous);
    let mut lod = d & 0x7FFF;
    if d & 0x1C000 != 0 {
        lod |= 0x4000;
    }
    lod
}

/// What a level of detail selects: the level, its fraction (0 to 255,
/// with sharpen's bit 8), whether it magnifies, and whether it is past
/// the highest level.
pub(super) struct Level {
    pub level: u32,
    pub frac: i32,
    pub magnify: bool,
    pub distant: bool,
}

impl Level {
    /// The tiles of a pixel's two texels, on a primitive whose first level is
    /// `tile` and highest `max_level`.
    #[inline(always)]
    pub fn tiles(&self, tile: usize, max_level: u32, sharpen: bool, detail: bool) -> [usize; 2] {
        let level = if self.distant { max_level } else { self.level };
        let base = tile + level as usize;
        if !detail {
            let same = self.distant || (!sharpen && self.magnify);
            return [base, if same { base } else { base + 1 }];
        }
        [
            if self.magnify { base } else { base + 1 },
            if !self.distant && !self.magnify {
                base + 2
            } else {
                base + 1
            },
        ]
    }
}

/// [`Level`] for `lod`, with mipmaps up to `max_level`, the primitive's
/// smallest `min_level`, and whether sharpen or detail textures are on.
#[inline(always)]
pub(super) fn level(
    lod: i32,
    clamped: bool,
    max_level: u32,
    min_level: i32,
    sharpen: bool,
    detail: bool,
) -> Level {
    let plain = !sharpen && !detail;
    if lod & 0x4000 != 0 || clamped {
        return Level {
            level: 0,
            frac: 0xFF,
            magnify: false,
            distant: true,
        };
    }
    if lod < 32 {
        let distant = max_level == 0;
        let frac = if plain {
            if distant { 0xFF } else { 0 }
        } else {
            (lod.max(min_level) << 3) | if sharpen { 0x100 } else { 0 }
        };
        return Level {
            level: 0,
            frac,
            magnify: true,
            distant,
        };
    }
    let level = 31 - (((lod >> 5) & 0xFF) as u32 | 1).leading_zeros();
    let distant = max_level == 0 || lod & 0x6000 != 0 || level >= max_level;
    let frac = if plain && distant {
        0xFF
    } else {
        ((lod << 3) >> level) & 0xFF
    };
    Level {
        level,
        frac,
        magnify: false,
        distant,
    }
}

/// [`Level`] and its tiles for eight pixels: the fraction, and the two texels'
/// tiles. `clamped` is a mask.
#[inline(always)]
pub(super) fn level_eight(
    lod: Eight,
    clamped: Eight,
    tile: usize,
    max_level: u32,
    min_level: i32,
    sharpen: bool,
    detail: bool,
) -> (Eight, [Eight; 2]) {
    let plain = !sharpen && !detail;
    let (none, all, full) = (Eight::splat(0), Eight::splat(-1), Eight::splat(0xFF));
    let when = |c: bool| if c { all } else { none };
    let far = lod.has(0x4000) | clamped;
    let magnify = lod.less(Eight::splat(32)) & !far;
    let level = (((lod >> 5) & 0xFF) | 1).log2();
    let distant = far | lod.has(0x6000) | !level.less(Eight::splat(max_level as i32));
    // Shifted right by the level.
    let mut frac = (((lod << 3) * (Eight::splat(7) - level).power()) >> 7) & 0xFF;
    if plain {
        frac = distant.pick(full, frac & !magnify);
    } else {
        let near = lod.max(Eight::splat(min_level)) << 3 | when(sharpen) & 0x100;
        frac = far.pick(full, magnify.pick(near, frac));
    }
    let base = distant.pick(Eight::splat(max_level as i32), level) + tile as i32;
    let tiles = if !detail {
        let same = distant | when(!sharpen) & magnify;
        [base, base + 1 + same]
    } else {
        [base + 1 + magnify, base + 2 + (distant | magnify)]
    };
    (frac, tiles)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Line `y` of `p` as the RDP walks its edges there, a quarter line at a
    /// time from the top.
    fn walk(p: &Prim, clip: Clip, drawn: [i32; 2], copy: bool, y: i32) -> Option<Span> {
        let [left, right] = [clip[0] << 1, clip[2] << 1];
        let scissor = |x: i32| {
            let sticky = (x >> 1 & 0x1FFF > 0) as i32;
            let v = (x >> 13 & 0x1FFE) | sticky;
            let under = x & 0x800_0000 != 0 || (v < left && x & 0x400_0000 == 0);
            let v = if under {
                left
            } else {
                (x >> 13 & 0x3FFE) | sticky
            };
            let over = v & 0x2000 != 0 || (v & 0x1FFF) >= right;
            (if over { right } else { v } & 0x1FFF, under, over)
        };
        let late = !(p.dxhdy_neg ^ p.flip);
        let mut s = Span::default();
        let mut attr = p.attr;
        let (mut major, mut minor, mut slope) = (p.xh & !1, p.xm & !1, p.dxmdy);
        let (mut lo, mut hi) = (0xFFF, 0);
        let (mut under, mut over) = (true, true);
        for k in p.yh & !3..=y * 4 + 3 {
            if k == p.ym {
                (minor, slope) = (p.xl & !1, p.dxldy);
            }
            let i = (k & 3) as usize;
            if k >> 2 == y {
                let ((r, under_r, over_r), (l, under_l, over_l)) = (scissor(major), scissor(minor));
                (s.major[i], s.minor[i]) = (r, l);
                under &= under_r && under_l;
                over &= over_r && over_l;
                let field = |x: i32| (x ^ 1 << 27) & 0x3FFF << 14;
                let (a, b, l, r) = if p.flip {
                    (minor, major, r, l)
                } else {
                    (major, minor, l, r)
                };
                s.invalid[i] = k < drawn[0] || k >= drawn[1] || field(a) < field(b);
                if !s.invalid[i] {
                    (lo, hi) = (lo.min(l >> 3), hi.max(r >> 3));
                }
                if i == if late { 3 } else { 0 } {
                    s.unscrx = sign(major >> 16, 12);
                    s.attr = std::array::from_fn(|n| {
                        let (de, dy) = (p.dde[n] & !0x1FF, p.ddy[n] & !0x1FF);
                        let on = if late {
                            de - (de >> 2) - dy + (dy >> 2)
                        } else {
                            0
                        };
                        let dx = if copy { 0 } else { p.ddx[n] >> 8 & !1 };
                        let v = (attr[n] & !0x1FF).wrapping_add(on);
                        v.wrapping_sub((major >> 8 & 0xFF) * dx) & !0x3FF
                    });
                }
            }
            if i == 3 {
                for (v, d) in attr.iter_mut().zip(p.dde) {
                    *v = v.wrapping_add(d);
                }
            }
            major = major.wrapping_add(p.dxhdy >> 2 & !1);
            minor = minor.wrapping_add(slope >> 2 & !1);
        }
        (s.lx, s.rx) = if p.flip { (hi, lo) } else { (lo, hi) };
        (!under && !over && lo <= hi).then_some(s)
    }

    #[test]
    fn a_lines_span_is_where_the_edges_step_to() {
        let mut seed = 5u64;
        let mut rng = move |bits: u32| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed as i64 >> (64 - bits)) as i32
        };
        let (mut some, mut none) = (0, 0);
        for round in 0..20_000 {
            // Edges and slopes of every size, from on the screen to far off it.
            let mut size = |most: u32| {
                let v = rng(most);
                v >> (rng(5) & 15)
            };
            let mut yl = size(13);
            let mut p = Prim {
                flip: round & 1 != 0,
                yh: size(13),
                ym: size(13),
                xl: size(28),
                dxldy: size(30),
                xh: size(28),
                dxhdy: size(30),
                xm: size(28),
                dxmdy: size(30),
                attr: std::array::from_fn(|_| size(32)),
                ddx: std::array::from_fn(|_| size(32)),
                dde: std::array::from_fn(|_| size(32)),
                ddy: std::array::from_fn(|_| size(32)),
                ..Prim::default()
            };
            p.dxhdy_neg = p.dxhdy < 0;
            if round & 2 != 0 {
                (p.yh, yl) = (p.yh.min(yl), p.yh.max(yl));
                p.ym = p.yh + (p.ym & 0xFF);
            }
            let clip = [size(9) & 0x1FF, size(9) & 0x1FF, 1280, 960];
            let copy = round & 4 != 0;
            let drawn = quarters(p.yh, yl, clip);
            let edges = Edges::new(&p, clip, drawn, copy);
            let last = (drawn[1] >> 2).min(1023);
            for y in ((drawn[0] >> 2).max(0)..=last).step_by(1 + round / 4 % 13) {
                let span = edges.span(y);
                assert_eq!(span, walk(&p, clip, drawn, copy, y), "line {y}, {clip:?}");
                *if span.is_some() { &mut some } else { &mut none } += 1;
            }
        }
        assert!(some > 20_000 && none > 20_000, "{some} spans, {none} empty");
    }

    #[test]
    fn reciprocals_divide() {
        let rcp = reciprocals();
        // s = 1.0 (as s10.5: 32), w = 0.5 (0x4000 of 0x7FFF): s / w = 2.0.
        let (s, _) = divide(rcp, true, 32, 0, 0x4000);
        assert!((s - 64).abs() <= 1, "{s}");
        let (s, _) = divide(rcp, true, 320, 0, 0x7FFF);
        assert!((s - 320).abs() <= 1, "{s}");
        // A w of zero or less overflows.
        let (s, _) = divide(rcp, true, 32, 0, 0);
        assert_ne!(s & (2 << 17), 0);
    }

    #[test]
    fn levels() {
        let l = level(64, false, 5, 0, false, false);
        assert_eq!((l.level, l.magnify), (1, false));
        let l = level(16, false, 5, 0, false, false);
        assert!(l.magnify);
    }
}
