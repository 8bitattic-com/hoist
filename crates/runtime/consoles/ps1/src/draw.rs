//! Drawing triangles and rows of pixels into VRAM. How a primitive's pixels
//! are coloured is the same for all of them, so it is settled once
//! ([`Paint`]), and picks a loop made for that kind of pixel.
//!
//! Colours and texture coordinates run across a primitive in 1/4096ths, in
//! 32 bits that may overflow on the way: only what a pixel's own come to
//! matters, and that always fits.

pub const VRAM_W: usize = 1024;
pub const VRAM_H: usize = 512;

pub type Vram = [u16; VRAM_W * VRAM_H];

/// The ordered dither, added to 8-bit colours before they drop to 5 bits.
const DITHER: [[i32; 4]; 4] = [
    [-4, 0, -3, 1],
    [2, -2, 3, -1],
    [-3, 1, -4, 0],
    [3, -1, 2, -2],
];

/// The bit of a pixel that says not to draw over it, or in a texture that
/// it can be semi-transparent.
const MASK: u16 = 0x8000;

#[derive(Clone, Copy, Default, Debug)]
pub struct Vertex {
    pub x: i32,
    pub y: i32,
    pub r: i32,
    pub g: i32,
    pub b: i32,
    pub u: i32,
    pub v: i32,
}

/// What varies across a primitive, or how much it does a pixel.
#[derive(Clone, Copy, Default, PartialEq)]
pub struct Varying {
    r: i32,
    g: i32,
    b: i32,
    u: i32,
    v: i32,
}

impl Varying {
    /// From whole numbers.
    pub fn new(r: i32, g: i32, b: i32, u: i32, v: i32) -> Varying {
        Varying { r, g, b, u, v }.map(|n| n << 12)
    }

    fn map(self, f: impl Fn(i32) -> i32) -> Varying {
        Varying {
            r: f(self.r),
            g: f(self.g),
            b: f(self.b),
            u: f(self.u),
            v: f(self.v),
        }
    }

    /// This, `n` steps of `by` on.
    #[inline(always)]
    fn plus(self, by: Varying, n: i32) -> Varying {
        let on = |a: i32, by: i32| a.wrapping_add(by.wrapping_mul(n));
        Varying {
            r: on(self.r, by.r),
            g: on(self.g, by.g),
            b: on(self.b, by.b),
            u: on(self.u, by.u),
            v: on(self.v, by.v),
        }
    }
}

/// How a primitive is coloured, as its command and the drawing mode have it.
#[derive(Clone, Copy, Default)]
pub struct Mode {
    pub textured: bool,
    /// Texture colours as they are, not modulated by the vertex colour.
    pub raw: bool,
    pub semi: bool,
    pub dither: bool,
    /// Texture page (as in `GP0(E1h)`), window (`E2h`) and CLUT position.
    pub page: u32,
    pub window: u32,
    pub clut: u32,
    /// The mask bit (`E6h`): set it, and leave pixels that have it.
    pub mask_set: bool,
    pub mask_check: bool,
}

/// How a primitive's pixels are coloured, worked out once for all of them.
pub struct Paint {
    row: Row,
    /// The texture's place in VRAM, and the bits of its coordinates that
    /// the texture window keeps and sets.
    page: (usize, usize),
    keep: (usize, usize),
    set: (usize, usize),
    clut: (usize, usize),
    /// Which of the ways to mix a semi-transparent pixel.
    blend: u32,
    mask: u16,
    mask_check: bool,
    /// All pixels are the same if the colours are.
    plain: bool,
}

/// Draws a run of pixels on one line: its first one's place in VRAM, how
/// many, what the first one has, and how that changes with each.
type Row = fn(&mut Vram, &Paint, usize, usize, Varying, Varying);

// What a row's texture is.
const NONE: u8 = 0;
const FOUR_BIT: u8 = 1;
const EIGHT_BIT: u8 = 2;
const DIRECT: u8 = 3;

impl Paint {
    pub fn new(m: Mode) -> Paint {
        fn modulated<const TEXTURE: u8>(raw: bool, semi: bool, dither: bool) -> Row {
            match (raw, semi, dither) {
                (true, false, _) => row::<TEXTURE, true, false, false>,
                (true, true, _) => row::<TEXTURE, true, true, false>,
                (false, false, false) => row::<TEXTURE, false, false, false>,
                (false, false, true) => row::<TEXTURE, false, false, true>,
                (false, true, false) => row::<TEXTURE, false, true, false>,
                (false, true, true) => row::<TEXTURE, false, true, true>,
            }
        }
        let row = match (m.textured, m.page >> 7 & 3) {
            (false, _) => modulated::<NONE>(false, m.semi, m.dither),
            (true, 0) => modulated::<FOUR_BIT>(m.raw, m.semi, m.dither),
            (true, 1) => modulated::<EIGHT_BIT>(m.raw, m.semi, m.dither),
            _ => modulated::<DIRECT>(m.raw, m.semi, m.dither),
        };
        // A field of the window, in units of 8 texels.
        let field = |at: u32| (m.window >> at & 0x1F) as usize * 8;
        let (mx, my) = (field(0), field(5));
        Paint {
            row,
            page: (
                (m.page & 0xF) as usize * 64,
                (m.page >> 4 & 1) as usize * 256,
            ),
            keep: (0xFF & !mx, 0xFF & !my),
            set: (field(10) & mx, field(15) & my),
            clut: (
                (m.clut & 0x3F) as usize * 16,
                (m.clut >> 6 & 0x1FF) as usize,
            ),
            blend: m.page >> 5 & 3,
            mask: if m.mask_set { MASK } else { 0 },
            mask_check: m.mask_check,
            plain: !(m.textured || m.semi || m.dither || m.mask_check),
        }
    }

    /// Draw `n` pixels of line `y` from `x`, all of them in VRAM.
    pub fn row(&self, vram: &mut Vram, x: i32, y: i32, n: usize, at: Varying, step: Varying) {
        let start = y as usize * VRAM_W + x as usize;
        if self.plain && step == Varying::default() {
            let c = rgb15([at.r, at.g, at.b].map(|c| five(c >> 12)));
            vram[start..start + n].fill(c | self.mask);
            return;
        }
        (self.row)(vram, self, start, n, at, step);
    }
}

/// 8-bit colours in 5 bits, from 4 below the first: a dithered one can be a
/// little outside, and a lit one goes up to nearly twice the brightest.
const FIVE: [u8; 512] = {
    let mut five = [31; 512];
    let mut i = 0;
    while i < 4 + 255 {
        five[i] = (i.saturating_sub(4) >> 3) as u8;
        i += 1;
    }
    five
};

#[inline(always)]
fn five(c: i32) -> u16 {
    FIVE[(c + 4) as usize % 512] as u16
}

#[inline(always)]
fn rgb15([r, g, b]: [u16; 3]) -> u16 {
    r | g << 5 | b << 10
}

/// Mix a semi-transparent pixel with what is behind it, its three colours of
/// 5 bits at once.
#[inline(always)]
fn blend(way: u32, back: u16, front: u16) -> u16 {
    // Each colour's lowest bit, and the one past its highest.
    const LOW: u32 = 0x0421;
    const PAST: u32 = LOW << 5;
    let (b, f) = (back as u32 & 0x7FFF, front as u32);
    // Without the lowest bits, those past the highest are only carries.
    let past = |v: u32, f: u32| v.wrapping_sub((b ^ f) & LOW) & PAST;
    // All of the colours whose carry is set.
    let all = |carries: u32| carries - (carries >> 5);
    let add = |f: u32| {
        let sum = b + f;
        let over = past(sum, f);
        (sum - over) | all(over)
    };
    let mixed = match way {
        0 => (b & f) + (((b ^ f) & !LOW) >> 1),
        1 => add(f),
        2 => {
            let left = b + PAST - f;
            let above_0 = past(left, f);
            (left - above_0) & all(above_0)
        }
        _ => add(f >> 2 & 0x1CE7),
    };
    mixed as u16
}

/// A [`Row`] for one kind of pixel.
fn row<const TEXTURE: u8, const RAW: bool, const SEMI: bool, const DITHERED: bool>(
    vram: &mut Vram,
    p: &Paint,
    start: usize,
    n: usize,
    mut at: Varying,
    step: Varying,
) {
    // Every place is in VRAM: this only says so.
    const IN: usize = VRAM_W * VRAM_H - 1;
    let dither = DITHER[(start / VRAM_W) & 3];
    for i in start..start + n {
        let here = at;
        at = at.plus(step, 1);
        let back = vram[i & IN];
        if p.mask_check && back & MASK != 0 {
            continue;
        }
        let d = if DITHERED { dither[i & 3] } else { 0 };
        let rgb = [here.r >> 12, here.g >> 12, here.b >> 12];
        let (c, t) = if TEXTURE == NONE {
            (rgb15(rgb.map(|k| five(k + d))), 0)
        } else {
            let u = (here.u >> 12) as usize & p.keep.0 | p.set.0;
            let v = (here.v >> 12) as usize & p.keep.1 | p.set.1;
            // Across, a texture or its colours can go round to column 0.
            let line = (p.page.1 + v) * VRAM_W;
            let texture = |x: usize| vram[(line + (p.page.0 + x) % VRAM_W) & IN] as usize;
            let colour = |n: usize| vram[(p.clut.1 * VRAM_W + (p.clut.0 + n) % VRAM_W) & IN];
            let t = match TEXTURE {
                FOUR_BIT => colour(texture(u / 4) >> (u % 4 * 4) & 0xF),
                EIGHT_BIT => colour(texture(u / 2) >> (u % 2 * 8) & 0xFF),
                _ => texture(u) as u16,
            };
            if t == 0 {
                continue;
            }
            let c = if RAW {
                t & 0x7FFF
            } else {
                let [r, g, b] = rgb;
                let lit = |shift: u32, k: i32| {
                    let tc = (t >> shift & 31) as i32;
                    five(((tc * k) >> 4) + d)
                };
                rgb15([lit(0, r), lit(5, g), lit(10, b)])
            };
            (c, t)
        };
        let mixed = SEMI && (TEXTURE == NONE || t & MASK != 0);
        let c = if mixed { blend(p.blend, back, c) } else { c };
        vram[i & IN] = c | t & MASK | p.mask;
    }
}

/// Where one of a triangle's edges is on a line: the first or last pixel
/// inside it, counted from the left of the box drawn. A division finds the
/// first line's; the others add up its whole part and remainder.
struct Edge {
    left: bool,
    at: i32,
    rest: i32,
    step: i32,
    step_rest: i32,
    /// How far down it goes for each pixel across.
    height: i32,
}

/// `a / b` rounded down, and the remainder: one division, where
/// `div_euclid` and `rem_euclid` are two.
#[inline(always)]
fn divide(a: i32, b: i32) -> (i32, i32) {
    let (whole, rest) = (a / b, a - a / b * b);
    if rest < 0 {
        (whole - 1, rest + b)
    } else {
        (whole, rest)
    }
}

/// Draw a triangle, in the part of VRAM `area` (left, top, right, bottom).
pub fn triangle(vram: &mut Vram, area: (i32, i32, i32, i32), mut v: [Vertex; 3], paint: &Paint) {
    // Twice a triangle's area, positive if its corners go round clockwise.
    let cross =
        |a: &Vertex, b: &Vertex, x: i32, y: i32| (b.x - a.x) * (y - a.y) - (b.y - a.y) * (x - a.x);
    let mut size = cross(&v[0], &v[1], v[2].x, v[2].y);
    if size == 0 {
        return;
    }
    if size < 0 {
        v.swap(1, 2);
        size = -size;
    }
    let [a, b, c] = v;
    let (min_x, max_x) = (a.x.min(b.x).min(c.x), a.x.max(b.x).max(c.x));
    let (min_y, max_y) = (a.y.min(b.y).min(c.y), a.y.max(b.y).max(c.y));
    if max_x - min_x >= 1024 || max_y - min_y >= 512 {
        return;
    }
    let (x0, x1) = (min_x.max(area.0), max_x.min(area.2));
    let (mut y0, mut y1) = (min_y.max(area.1), max_y.min(area.3));
    if x0 > x1 || y0 > y1 {
        return;
    }
    // How much each thing changes a pixel across and a line down. With
    // sides under 1024 by 512 all of it fits.
    let gradients = |f: fn(&Vertex) -> i32| {
        let (d1, d2) = (f(&b) - f(&a), f(&c) - f(&a));
        if d1 == 0 && d2 == 0 {
            return (0, 0);
        }
        (
            ((d1 * (c.y - a.y) - d2 * (b.y - a.y)) << 12) / size,
            ((d2 * (b.x - a.x) - d1 * (c.x - a.x)) << 12) / size,
        )
    };
    let (r, g, b_) = (gradients(|p| p.r), gradients(|p| p.g), gradients(|p| p.b));
    let (tu, tv) = (gradients(|p| p.u), gradients(|p| p.v));
    let across = Varying {
        r: r.0,
        g: g.0,
        b: b_.0,
        u: tu.0,
        v: tv.0,
    };
    let down = Varying {
        r: r.1,
        g: g.1,
        b: b_.1,
        u: tu.1,
        v: tv.1,
    };

    // A pixel on an edge is drawn only if it is a top or left edge.
    let corners = [(&b, &c), (&c, &a), (&a, &b)];
    let value = |(a, b): (&Vertex, &Vertex), y: i32| {
        let (dx, dy) = (b.x - a.x, b.y - a.y);
        let top_left = (dy == 0 && dx > 0) || dy < 0;
        cross(a, b, x0, y) - if top_left { 0 } else { 1 }
    };
    // A level edge only leaves out its own line, at the top or bottom.
    for e in corners.into_iter().filter(|(a, b)| a.y == b.y) {
        y0 += (value(e, y0) < 0) as i32;
        y1 -= (value(e, y1) < 0) as i32;
    }
    let mut edges = corners.map(|(a, b)| {
        let (dx, dy) = (b.x - a.x, b.y - a.y);
        if dy == 0 {
            // Never in the way.
            return Edge {
                left: true,
                at: 0,
                rest: 0,
                step: 0,
                step_rest: 0,
                height: 1,
            };
        }
        let height = dy.abs();
        let (at, rest) = divide(value((a, b), y0), height);
        let (step, step_rest) = divide(dx, height);
        Edge {
            left: dy < 0,
            at,
            rest,
            step,
            step_rest,
            height,
        }
    });
    let start = Varying::new(a.r, a.g, a.b, a.u, a.v).map(|n| n + 0x800);
    let mut line = start.plus(across, x0 - a.x).plus(down, y0 - a.y);
    for y in y0..=y1 {
        let (mut first, mut last) = (0, x1 - x0);
        for e in &mut edges {
            if e.left {
                first = first.max(-e.at);
            } else {
                last = last.min(e.at);
            }
            e.at += e.step;
            e.rest += e.step_rest;
            if e.rest >= e.height {
                e.rest -= e.height;
                e.at += 1;
            }
        }
        if first <= last {
            let n = (last - first + 1) as usize;
            paint.row(vram, x0 + first, y, n, line.plus(across, first), across);
        }
        line = line.plus(down, 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A primitive's pixels worked out each on its own, as the hardware's
    /// rules are written: what the drawing above has to come to.
    struct Plain<'a> {
        vram: &'a mut Vram,
        m: Mode,
    }

    impl Plain<'_> {
        fn texel(&self, u: i32, v: i32) -> u16 {
            let field = |at: u32| self.m.window >> at & 0x1F;
            let (mx, my, ox, oy) = (field(0), field(5), field(10), field(15));
            let u = ((u as u32 & 0xFF) & !(mx * 8)) | ((ox & mx) * 8);
            let v = ((v as u32 & 0xFF) & !(my * 8)) | ((oy & my) * 8);
            let (page, clut) = (self.m.page, self.m.clut);
            let bx = (page & 0xF) as usize * 64;
            let row = ((page >> 4 & 1) as usize * 256 + v as usize) * VRAM_W;
            let at = |x: usize| self.vram[row + (bx + x) % VRAM_W];
            let (cx, cy) = (
                (clut & 0x3F) as usize * 16,
                (clut >> 6 & 0x1FF) as usize * VRAM_W,
            );
            let lookup = |i: u16| self.vram[cy + (cx + i as usize) % VRAM_W];
            match page >> 7 & 3 {
                0 => lookup(at(u as usize / 4) >> ((u & 3) * 4) & 0xF),
                1 => lookup(at(u as usize / 2) >> ((u & 1) * 8) & 0xFF),
                _ => at(u as usize),
            }
        }

        fn pixel(&mut self, x: i32, y: i32, rgb: [i32; 3], uv: (i32, i32)) {
            let i = y as usize * VRAM_W + x as usize;
            let back = self.vram[i];
            if self.m.mask_check && back & 0x8000 != 0 {
                return;
            }
            let t = self.m.textured.then(|| self.texel(uv.0, uv.1));
            if t == Some(0) {
                return;
            }
            let mut out = t.unwrap_or(0) & 0x8000 | (self.m.mask_set as u16) << 15;
            for (n, k) in rgb.into_iter().enumerate() {
                let sh = n * 5;
                let d = if self.m.dither {
                    DITHER[y as usize & 3][x as usize & 3]
                } else {
                    0
                };
                let front = match t {
                    Some(t) if self.m.raw => (t >> sh & 31) as i32,
                    Some(t) => ((((((t >> sh & 31) as i32) << 3) * k) >> 7) + d).clamp(0, 255) >> 3,
                    None => (k + d).clamp(0, 255) >> 3,
                };
                let behind = (back >> sh & 31) as i32;
                let semi = self.m.semi && t.is_none_or(|t| t & 0x8000 != 0);
                let c = match self.m.page >> 5 & 3 {
                    _ if !semi => front,
                    0 => (behind + front) >> 1,
                    1 => behind + front,
                    2 => behind - front,
                    _ => behind + (front >> 2),
                };
                out |= (c.clamp(0, 31) as u16) << sh;
            }
            self.vram[i] = out;
        }

        fn triangle(&mut self, area: (i32, i32, i32, i32), mut v: [Vertex; 3]) {
            let cross = |a: &Vertex, b: &Vertex, x: i32, y: i32| {
                (b.x - a.x) as i64 * (y - a.y) as i64 - (b.y - a.y) as i64 * (x - a.x) as i64
            };
            let mut size = cross(&v[0], &v[1], v[2].x, v[2].y);
            if size < 0 {
                v.swap(1, 2);
                size = -size;
            }
            let side = |f: fn(&Vertex) -> i32| {
                let (a, b, c) = (f(&v[0]), f(&v[1]), f(&v[2]));
                (a.min(b).min(c), a.max(b).max(c))
            };
            let ((min_x, max_x), (min_y, max_y)) = (side(|p| p.x), side(|p| p.y));
            if size == 0 || max_x - min_x >= 1024 || max_y - min_y >= 512 {
                return;
            }
            let from_a = |n: usize| ((v[n].x - v[0].x) as i64, (v[n].y - v[0].y) as i64);
            let ((dx1, dy1), (dx2, dy2)) = (from_a(1), from_a(2));
            let at = |f: fn(&Vertex) -> i32, x: i32, y: i32| {
                let [a, b, c] = [0, 1, 2].map(|n| f(&v[n]) as i64);
                let ddx = (((b - a) * dy2 - (c - a) * dy1) << 12) / size;
                let ddy = (((c - a) * dx1 - (b - a) * dx2) << 12) / size;
                let (x, y) = ((x - v[0].x) as i64, (y - v[0].y) as i64);
                (((a << 12) + ddx * x + ddy * y + 0x800) >> 12) as i32
            };
            for y in min_y.max(area.1)..=max_y.min(area.3) {
                for x in min_x.max(area.0)..=max_x.min(area.2) {
                    let inside = [(1, 2), (2, 0), (0, 1)].into_iter().all(|(a, b)| {
                        let (a, b) = (&v[a], &v[b]);
                        let top_left = (b.y == a.y && b.x > a.x) || b.y < a.y;
                        cross(a, b, x, y) >= !top_left as i64
                    });
                    if inside {
                        let rgb = [at(|p| p.r, x, y), at(|p| p.g, x, y), at(|p| p.b, x, y)];
                        self.pixel(x, y, rgb, (at(|p| p.u, x, y), at(|p| p.v, x, y)));
                    }
                }
            }
        }
    }

    struct Random(u32);

    impl Random {
        /// A number under `n`.
        fn below(&mut self, n: i32) -> i32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 17;
            self.0 ^= self.0 << 5;
            (self.0 >> 4) as i32 % n
        }
        fn one_in(&mut self, n: i32) -> bool {
            self.below(n) == 0
        }
        fn mode(&mut self) -> Mode {
            Mode {
                textured: !self.one_in(3),
                raw: self.one_in(3),
                semi: self.one_in(2),
                dither: self.one_in(2),
                page: self.below(0x200) as u32,
                window: self.one_in(3) as u32 * self.below(0x10_0000) as u32,
                clut: self.below(0x8000) as u32,
                mask_set: self.one_in(4),
                mask_check: self.one_in(4),
            }
        }
    }

    fn vram(random: &mut Random) -> Box<Vram> {
        // Some texels are 0, which isn't drawn.
        let pixels = (0..VRAM_W * VRAM_H).map(|_| match random.below(8) {
            0 => 0,
            _ => random.below(0x1_0000) as u16,
        });
        pixels.collect::<Vec<u16>>().try_into().unwrap()
    }

    fn differ(a: &Vram, b: &Vram) -> Option<(usize, usize)> {
        let at = a.iter().zip(b).position(|(a, b)| a != b);
        at.map(|i| (i % VRAM_W, i / VRAM_W))
    }

    #[test]
    fn triangles_are_what_each_pixel_comes_to() {
        let mut random = Random(0x1234_5678);
        let mut fast = vram(&mut random);
        let mut plain = fast.clone();
        for n in 0..6000 {
            let m = random.mode();
            // Mostly small, as games' are; some of any size, past every side.
            let reach = [8, 40, 200, 1023][(n % 16 / 13) as usize + (n % 3 / 2) as usize];
            let (x, y) = (random.below(1200) - 100, random.below(700) - 100);
            let same = random.one_in(4).then(|| random.below(256));
            let v = [0; 3].map(|_| Vertex {
                x: x + random.below(reach),
                y: y + random.below(reach.min(511)),
                r: same.unwrap_or_else(|| random.below(256)),
                g: same.unwrap_or_else(|| random.below(256)),
                b: same.unwrap_or_else(|| random.below(256)),
                u: random.below(256),
                v: random.below(256),
            });
            let mut corner = |n: i32| if random.one_in(3) { random.below(n) } else { 0 };
            let area = (
                corner(1024),
                corner(512),
                1023 - corner(1024),
                511 - corner(512),
            );
            triangle(&mut fast, area, v, &Paint::new(m));
            Plain {
                vram: &mut plain,
                m,
            }
            .triangle(area, v);
            let at = differ(&fast, &plain);
            assert_eq!(at, None, "triangle {n}: {v:?} in {area:?}, {:x?}", m.page);
        }
    }

    #[test]
    fn rows_are_what_each_pixel_comes_to() {
        let mut random = Random(0x8765_4321);
        let mut fast = vram(&mut random);
        let mut plain = fast.clone();
        for n in 0..6000 {
            let m = random.mode();
            let (x, y) = (random.below(1024), random.below(512));
            let len = random.below(1024 - x + 1).min(300);
            let rgb = [0; 3].map(|_| random.below(256));
            let (u, v) = (random.below(256), random.below(1024) - 256);
            let step = random.below(3) - 1;
            let at = Varying::new(rgb[0], rgb[1], rgb[2], u, v);
            let by = Varying::new(0, 0, 0, step, 0);
            Paint::new(m).row(&mut fast, x, y, len as usize, at, by);
            let mut p = Plain {
                vram: &mut plain,
                m,
            };
            for i in 0..len {
                p.pixel(x + i, y, rgb, (u + i * step, v));
            }
            assert_eq!(differ(&fast, &plain), None, "row {n}");
        }
    }

    #[test]
    fn mixes_every_pair_of_colours() {
        for way in 0..4 {
            for (b, f) in (0..32 * 32).map(|n| (n >> 5, n & 31)) {
                let one = match way {
                    0 => (b + f) >> 1,
                    1 => b + f,
                    2 => b - f,
                    _ => b + (f >> 2),
                };
                let one = one.clamp(0, 31) as u16;
                // In each place, beside colours that carry, borrow or don't.
                for (b2, f2) in [(0, 0), (31, 31), (0, 31), (31, 0), (16, 16), (15, 16)] {
                    for at in [0, 5, 10] {
                        let fill = |v: i32, by: i32| {
                            let all = rgb15([by as u16; 3]);
                            all & !(31 << at) | (v as u16) << at
                        };
                        let mixed = blend(way, fill(b, b2) | 0x8000, fill(f, f2));
                        assert_eq!(mixed >> at & 31, one, "{way}: {b} {f} beside {b2} {f2}");
                        assert_eq!(mixed & 0x8000, 0);
                    }
                }
            }
        }
    }
}
