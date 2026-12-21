//! Drawing: rectangles and triangles, and every pixel's way through the
//! texture units, the colour combiner, alpha compare, the depth buffer and
//! the blender into the framebuffer.

use super::State;

/// The cycle types of the other modes.
const TWO_CYCLE: u32 = 1;
const COPY: u32 = 2;
const FILL: u32 = 3;

/// What a pixel brings to the pipeline.
#[derive(Clone, Copy, Default)]
struct Fragment {
    shade: [i32; 4],
    /// Texture coordinates in s10.5, when the primitive is textured.
    st: Option<(i32, i32)>,
    /// The texture's level of detail fraction, 0 to 255, and its level.
    lod_frac: i32,
    level: usize,
    /// Depth, 18 bits, and its slope.
    z: u32,
    dz: u32,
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

/// The RDP's clamp of a combiner result, from 9 bits signed.
fn clamp9(v: i32) -> i32 {
    let v = v & 0x1FF;
    if v & 0x100 != 0 {
        if v & 0x80 != 0 { 0 } else { 255 }
    } else {
        v
    }
}

impl State {
    fn cycle_type(&self) -> u32 {
        (self.modes >> 52 & 3) as u32
    }

    fn pixel_bytes(&self) -> u32 {
        match self.color.size {
            3 => 4,
            2 => 2,
            _ => 1,
        }
    }

    /// The scissor as whole pixels: left, top, right and bottom (exclusive).
    fn clip(&self) -> [i32; 4] {
        let [xh, yh, xl, yl] = self.scissor.map(|v| v as i32);
        [xh >> 2, yh >> 2, (xl + 3) >> 2, (yl + 3) >> 2]
    }

    fn put_raw(&self, rdram: &mut [u8], x: i32, y: i32, bytes: &[u8]) {
        let n = bytes.len() as u32;
        let a = self.color.addr + (y as u32 * self.color.width + x as u32) * n;
        for (i, b) in bytes.iter().enumerate() {
            if let Some(p) = rdram.get_mut(((a + i as u32) & 0x7F_FFFF) as usize) {
                *p = *b;
            }
        }
    }

    fn get_color(&self, rdram: &[u8], x: i32, y: i32) -> [i32; 4] {
        let n = self.pixel_bytes();
        let a = (self.color.addr + (y as u32 * self.color.width + x as u32) * n) as usize;
        let b = |i: usize| rdram.get((a + i) & 0x7F_FFFF).copied().unwrap_or(0) as i32;
        match n {
            4 => [b(0), b(1), b(2), b(3)],
            2 => {
                let v = b(0) << 8 | b(1);
                let c = |s: i32| {
                    let x = (v >> s) & 31;
                    x << 3 | x >> 2
                };
                [c(11), c(6), c(1), if v & 1 != 0 { 255 } else { 0 }]
            }
            _ => [b(0), b(0), b(0), 255],
        }
    }

    fn put_color(&self, rdram: &mut [u8], x: i32, y: i32, c: [i32; 4]) {
        let c = c.map(|v| v.clamp(0, 255) as u32);
        match self.pixel_bytes() {
            4 => self.put_raw(rdram, x, y, &[c[0] as u8, c[1] as u8, c[2] as u8, 0xFF]),
            2 => {
                let v = (c[0] >> 3) << 11 | (c[1] >> 3) << 6 | (c[2] >> 3) << 1 | 1;
                self.put_raw(rdram, x, y, &(v as u16).to_be_bytes());
            }
            _ => self.put_raw(rdram, x, y, &[c[0] as u8]),
        }
    }

    fn z_at(&self, x: i32, y: i32) -> usize {
        ((self.z_addr + (y as u32 * self.color.width + x as u32) * 2) & 0x7F_FFFE) as usize
    }

    /// `FILL_RECTANGLE` over `[xh, yh, xl, yl]` (quarter pixels).
    pub fn fill_rectangle(&mut self, r: [u32; 4], rdram: &mut [u8]) {
        let [xh, yh, xl, yl] = r.map(|v| v as i32);
        let [cx0, cy0, cx1, cy1] = self.clip();
        let cycle = self.cycle_type();
        // In fill and copy modes the far edges are inclusive.
        let inclusive = cycle >= COPY;
        let x1 = if inclusive {
            (xl >> 2) + 1
        } else {
            (xl + 3) >> 2
        };
        let y1 = if inclusive {
            (yl >> 2) + 1
        } else {
            (yl + 3) >> 2
        };
        let (x0, y0) = ((xh >> 2).max(cx0), (yh >> 2).max(cy0));
        let (x1, y1) = (x1.min(cx1), y1.min(cy1));
        for y in y0..y1 {
            for x in x0..x1 {
                if cycle == FILL {
                    self.fill_pixel(rdram, x, y);
                } else {
                    let frag = Fragment {
                        z: (self.prim_z as u32) << 3,
                        ..Fragment::default()
                    };
                    self.pixel(rdram, x, y, &frag);
                }
            }
        }
    }

    fn fill_pixel(&self, rdram: &mut [u8], x: i32, y: i32) {
        let f = self.fill;
        match self.pixel_bytes() {
            4 => self.put_raw(rdram, x, y, &f.to_be_bytes()),
            2 => {
                let v = if x & 1 == 0 { f >> 16 } else { f } as u16;
                self.put_raw(rdram, x, y, &v.to_be_bytes());
            }
            _ => self.put_raw(rdram, x, y, &[(f >> (8 * (3 - (x & 3)))) as u8]),
        }
    }

    /// `TEXTURE_RECTANGLE` (and its flipped form, which swaps s and t).
    pub fn texture_rectangle(&mut self, w: &[u64], flip: bool, rdram: &mut [u8]) {
        let c = w[0];
        let f = |v: u64, shift: u32, bits: u32| ((v >> shift) & ((1 << bits) - 1)) as i32;
        let (xl, yl, tile, xh, yh) = (
            f(c, 44, 12),
            f(c, 32, 12),
            f(c, 24, 3),
            f(c, 12, 12),
            f(c, 0, 12),
        );
        let d = w[1];
        let s0 = f(d, 48, 16) as i16 as i32;
        let t0 = f(d, 32, 16) as i16 as i32;
        let dsdx = f(d, 16, 16) as i16 as i32;
        let dtdy = f(d, 0, 16) as i16 as i32;
        let cycle = self.cycle_type();
        let [cx0, cy0, cx1, cy1] = self.clip();
        let inclusive = cycle >= COPY;
        let x1 = if inclusive {
            (xl >> 2) + 1
        } else {
            (xl + 3) >> 2
        };
        let y1 = if inclusive {
            (yl >> 2) + 1
        } else {
            (yl + 3) >> 2
        };
        // Copy mode moves four texels a pixel's time: its step is four times too big.
        let dsdx = if cycle == COPY { dsdx >> 2 } else { dsdx };
        for y in (yh >> 2).max(cy0)..y1.min(cy1) {
            for x in (xh >> 2).max(cx0)..x1.min(cx1) {
                // s5.10 steps on s10.5 coordinates, from the rectangle's corner.
                let dx = x - (xh >> 2);
                let dy = y - (yh >> 2);
                let (a, b) = if flip { (dy, dx) } else { (dx, dy) };
                let s = s0 + ((dsdx * a) >> 5);
                let t = t0 + ((dtdy * b) >> 5);
                if cycle == COPY {
                    self.copy_pixel(rdram, x, y, tile as usize, s, t);
                } else {
                    let frag = Fragment {
                        st: Some((s, t)),
                        z: (self.prim_z as u32) << 3,
                        level: tile as usize,
                        ..Fragment::default()
                    };
                    self.pixel(rdram, x, y, &frag);
                }
            }
        }
    }

    /// Copy mode: the texel straight to the framebuffer.
    fn copy_pixel(&self, rdram: &mut [u8], x: i32, y: i32, tile: usize, s: i32, t: i32) {
        let tl = self.tiles[tile];
        let texel = self.sample(tile, s, t);
        // Alpha compare in copy mode skips texels with no alpha.
        if self.modes & 1 != 0 && texel[3] == 0 {
            return;
        }
        if self.pixel_bytes() == 2 && tl.size == 2 && self.modes >> 47 & 1 == 0 {
            // A 16-bit texel is written as it is.
            let st = |v: i32, shift: u32, lo: u32| {
                let v = match shift {
                    0 => v,
                    1..=10 => v >> shift,
                    _ => v << (16 - shift),
                };
                ((v - ((lo as i32) << 3)) >> 5).max(0) as u32
            };
            let (si, ti) = (st(s, tl.shift_s, tl.sl), st(t, tl.shift_t, tl.tl));
            let row = (tl.tmem * 8 + ti * tl.line * 8) as usize;
            let swap = if ti & 1 != 0 { 4 } else { 0 };
            let mask = |m: u32, v: u32| if m == 0 { v } else { v & ((1 << m) - 1) };
            let si = mask(tl.mask_s, si);
            let a = (row + si as usize * 2) ^ swap;
            let raw = [self.tmem[a & 0xFFF], self.tmem[(a + 1) & 0xFFF]];
            self.put_raw(rdram, x, y, &raw);
            return;
        }
        self.put_color(rdram, x, y, texel.map(|v| v as i32));
    }

    /// One pixel through the pipeline, in one or two cycles.
    fn pixel(&self, rdram: &mut [u8], x: i32, y: i32, frag: &Fragment) {
        let two = self.cycle_type() == TWO_CYCLE;
        let (tex0, tex1) = match frag.st {
            Some((s, t)) => {
                let t0 = self.sample(frag.level, s, t);
                let t1 = if two {
                    self.sample(frag.level + 1, s, t)
                } else {
                    t0
                };
                (t0.map(|v| v as i32), t1.map(|v| v as i32))
            }
            None => ([0; 4], [0; 4]),
        };
        // Without mipmapping the level of detail fraction reads as all ones.
        let mut frag = *frag;
        if self.modes >> 48 & 1 == 0 {
            frag.lod_frac = 255;
        }
        let frag = &frag;
        // One cycle uses the combiner's second cycle; two run both.
        let combined = if two {
            let first = self.combine(0, [0; 4], tex0, tex1, frag);
            // The second cycle's texel inputs are the next ones along.
            self.combine(1, first, tex1, tex0, frag)
        } else {
            self.combine(1, [0; 4], tex0, tex1, frag)
        };
        // Alpha compare: against the blend colour's alpha.
        if self.modes & 1 != 0 && combined[3] < self.blend[3] as i32 {
            return;
        }
        if self.modes & 1 != 0 && combined[3] == 0 && self.modes >> 1 & 1 == 0 {
            return;
        }
        // Depth.
        let z_compare = self.modes >> 4 & 1 != 0;
        let z_update = self.modes >> 5 & 1 != 0;
        let z = if self.modes >> 2 & 1 != 0 {
            (self.prim_z as u32) << 3
        } else {
            frag.z
        };
        let za = self.z_at(x, y);
        if z_compare {
            let old = z_decompress(u16::from_be_bytes([
                rdram.get(za).copied().unwrap_or(0),
                rdram.get(za + 1).copied().unwrap_or(0),
            ]));
            let pass = match self.modes >> 10 & 3 {
                // Decal: on the surface already there.
                3 => z.abs_diff(old) <= frag.dz.max(8) * 2,
                _ => z <= old,
            };
            if !pass {
                return;
            }
        }
        let out = self.blend_pixel(rdram, x, y, combined, frag, two);
        self.put_color(rdram, x, y, out);
        if z_update {
            let v = z_compress(z).to_be_bytes();
            if za + 1 < rdram.len() {
                rdram[za] = v[0];
                rdram[za + 1] = v[1];
            }
        }
    }

    /// The colour combiner's cycle `n`: (A - B) * C + D, for colour and alpha.
    fn combine(
        &self,
        n: u32,
        combined: [i32; 4],
        tex0: [i32; 4],
        tex1: [i32; 4],
        f: &Fragment,
    ) -> [i32; 4] {
        let m = self.combine;
        let g = |shift: u32, bits: u32| ((m >> shift) & ((1 << bits) - 1)) as u32;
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
        let prim = self.prim.map(|v| v as i32);
        let env = self.env.map(|v| v as i32);
        let shade = f.shade.map(|v| v.clamp(0, 255));
        let k = &self.convert;
        let rgb = |src: u32, which: u32| -> [i32; 3] {
            let c: [i32; 4] = match (which, src) {
                // 0: sub A, 1: sub B, 2: multiply, 3: add.
                (_, 0) => combined,
                (_, 1) => tex0,
                (_, 2) => tex1,
                (_, 3) => prim,
                (_, 4) => shade,
                (_, 5) => env,
                (0, 6) | (3, 6) => [255; 4],
                (0, 7) => [0; 4], // noise
                (1, 6) => [0; 4], // key centre
                (1, 7) => [k[4]; 4],
                (2, 6) => [0; 4], // key scale
                (2, 7) => [combined[3]; 4],
                (2, 8) => [tex0[3]; 4],
                (2, 9) => [tex1[3]; 4],
                (2, 10) => [prim[3]; 4],
                (2, 11) => [shade[3]; 4],
                (2, 12) => [env[3]; 4],
                (2, 13) => [f.lod_frac; 4],
                (2, 14) => [self.prim_lod_frac as i32; 4],
                (2, 15) => [k[5]; 4],
                _ => [0; 4],
            };
            [c[0], c[1], c[2]]
        };
        let alpha = |src: u32, mul: bool| -> i32 {
            match (mul, src) {
                (false, 0) => combined[3],
                (true, 0) => f.lod_frac,
                (_, 1) => tex0[3],
                (_, 2) => tex1[3],
                (_, 3) => prim[3],
                (_, 4) => shade[3],
                (_, 5) => env[3],
                (false, 6) => 255,
                (true, 6) => self.prim_lod_frac as i32,
                _ => 0,
            }
        };
        let (a, b, c, d) = (rgb(sa, 0), rgb(sb, 1), rgb(mul, 2), rgb(add, 3));
        let mix = |a: i32, b: i32, c: i32, d: i32| clamp9(((a - b) * c + (d << 8) + 0x80) >> 8);
        let ca = mix(
            alpha(asa, false),
            alpha(asb, false),
            alpha(amul, true),
            alpha(aadd, false),
        );
        [
            mix(a[0], b[0], c[0], d[0]),
            mix(a[1], b[1], c[1], d[1]),
            mix(a[2], b[2], c[2], d[2]),
            ca,
        ]
    }

    /// The blender: (P * A + M * B) in each cycle, or the pixel as it is
    /// when blending isn't forced.
    fn blend_pixel(
        &self,
        rdram: &[u8],
        x: i32,
        y: i32,
        combined: [i32; 4],
        f: &Fragment,
        two: bool,
    ) -> [i32; 4] {
        let m = self.modes;
        let force = m >> 14 & 1 != 0;
        let memory = if m >> 6 & 1 != 0 {
            self.get_color(rdram, x, y)
        } else {
            [0, 0, 0, 255]
        };
        let fog = self.fog.map(|v| v as i32);
        let blend = self.blend.map(|v| v as i32);
        let cycles = if two { 2 } else { 1 };
        let mut pixel = combined;
        for n in 0..cycles {
            let sel = |shift: u32| (m >> shift & 3) as u32;
            let (pa, aa, ma, ba) = if n == 0 {
                (sel(30), sel(26), sel(22), sel(18))
            } else {
                (sel(28), sel(24), sel(20), sel(16))
            };
            let color = |s: u32| match s {
                0 => pixel,
                1 => memory,
                2 => blend,
                _ => fog,
            };
            let p = color(pa);
            let mc = color(ma);
            let a = match aa {
                0 => combined[3],
                1 => fog[3],
                2 => f.shade[3].clamp(0, 255),
                _ => 0,
            };
            let b = match ba {
                0 => 255 - a,
                1 => memory[3],
                2 => 255,
                _ => 0,
            };
            // Without forced blending, the first cycle of a two-cycle
            // blend still runs (fog), and the last passes the pixel on.
            if force || (two && n == 0) {
                let mixed: [i32; 4] = std::array::from_fn(|i| {
                    if i == 3 {
                        pixel[3]
                    } else {
                        (p[i] * a + mc[i] * b) / 255
                    }
                });
                pixel = mixed;
            } else {
                pixel = [p[0], p[1], p[2], pixel[3]];
            }
        }
        pixel
    }

    /// A triangle command (`0x08` to `0x0F`): edges, then the shade,
    /// texture and depth coefficients its number asks for.
    pub fn triangle(&mut self, w: &[u64], rdram: &mut [u8]) {
        let c = w[0];
        let id = (c >> 56) as u32 & 0x3F;
        let (shaded, textured, zbuf) = (id & 4 != 0, id & 2 != 0, id & 1 != 0);
        let lft = c >> 55 & 1 != 0;
        let levels = (c >> 51 & 7) as u32;
        let tile = (c >> 48 & 7) as usize;
        let s14 = |v: u64| ((((v & 0x3FFF) as u32) << 18) as i32 >> 18) as f64 / 4.0;
        let (yl, ym, yh) = (s14(c >> 32), s14(c >> 16), s14(c));
        let edge = |v: u64| {
            (
                (v >> 32) as u32 as i32 as f64 / 65536.0,
                v as u32 as i32 as f64 / 65536.0,
            )
        };
        let (xl, dxldy) = edge(w[1]);
        let (xh, dxhdy) = edge(w[2]);
        let (xm, dxmdy) = edge(w[3]);
        // Coefficients: lane `i` of an integer word and a fraction word.
        let coef = |int: u64, frac: u64, i: u32| {
            let s = 48 - 16 * i;
            let v = (((int >> s) & 0xFFFF) as u32) << 16 | ((frac >> s) & 0xFFFF) as u32;
            v as i32 as f64 / 65536.0
        };
        let mut at = 4;
        let mut shade = [[0.0f64; 4]; 3];
        if shaded {
            let s = &w[at..at + 8];
            for i in 0..4 {
                shade[0][i] = coef(s[0], s[2], i as u32);
                shade[1][i] = coef(s[1], s[3], i as u32);
                shade[2][i] = coef(s[4], s[6], i as u32);
            }
            at += 8;
        }
        let mut tex = [[0.0f64; 3]; 3];
        if textured {
            let s = &w[at..at + 8];
            for i in 0..3 {
                tex[0][i] = coef(s[0], s[2], i as u32);
                tex[1][i] = coef(s[1], s[3], i as u32);
                tex[2][i] = coef(s[4], s[6], i as u32);
            }
            at += 8;
        }
        let mut z = [0.0f64; 4];
        if zbuf {
            let s = &w[at..at + 2];
            z = [
                (s[0] >> 32) as u32 as i32 as f64 / 65536.0,
                s[0] as u32 as i32 as f64 / 65536.0,
                (s[1] >> 32) as u32 as i32 as f64 / 65536.0,
                s[1] as u32 as i32 as f64 / 65536.0,
            ];
        }
        let cycle = self.cycle_type();
        let persp = self.modes >> 51 & 1 != 0;
        let lod_en = self.modes >> 48 & 1 != 0;
        let [cx0, cy0, cx1, cy1] = self.clip();
        // The coefficients hold at the major edge on the scanline holding yh.
        let ybase = yh.floor();
        let y0 = (yh.floor() as i32).max(cy0);
        let y1 = (yl.ceil() as i32).min(cy1);
        let dz = (z[1].abs() + z[3].abs()) as u32;
        for y in y0..y1 {
            let yc = y as f64 + 0.5;
            if yc < yh || yc >= yl {
                continue;
            }
            let dy = yc - ybase;
            let xmaj = xh + dxhdy * dy;
            let xmin = if yc < ym {
                xm + dxmdy * dy
            } else {
                xl + dxldy * (yc - ym)
            };
            let (left, right) = if lft { (xmaj, xmin) } else { (xmin, xmaj) };
            let xa = ((left - 0.5).ceil() as i32).max(cx0);
            let xb = ((right - 0.5).ceil() as i32).min(cx1);
            for x in xa..xb {
                let dx = x as f64 + 0.5 - xmaj;
                let mut frag = Fragment {
                    level: tile,
                    ..Fragment::default()
                };
                if shaded {
                    for i in 0..4 {
                        frag.shade[i] = (shade[0][i] + shade[2][i] * dy + shade[1][i] * dx) as i32;
                    }
                }
                if textured {
                    let st = |dx: f64, dy: f64| {
                        let v = |i: usize| tex[0][i] + tex[2][i] * dy + tex[1][i] * dx;
                        let (s, t, w) = (v(0), v(1), v(2));
                        if persp && w > 0.0 {
                            (s / w * 32768.0, t / w * 32768.0)
                        } else {
                            (s, t)
                        }
                    };
                    let (s, t) = st(dx, dy);
                    frag.st = Some((s as i32, t as i32));
                    if lod_en {
                        // The level of detail: how many texels a pixel spans.
                        let (sx, tx) = st(dx + 1.0, dy);
                        let (sy, ty) = st(dx, dy + 1.0);
                        let span = ((sx - s).abs().max((tx - t).abs()))
                            .max((sy - s).abs().max((ty - t).abs()))
                            / 32.0;
                        let (level, frac) = if span <= 1.0 {
                            (0, 0)
                        } else {
                            let l = span.log2();
                            let level = (l.floor() as u32).min(levels);
                            let frac = if level >= levels {
                                255
                            } else {
                                ((l - l.floor()) * 256.0) as i32
                            };
                            (level, frac.min(255))
                        };
                        frag.level = tile + level as usize;
                        frag.lod_frac = frac;
                    }
                }
                if zbuf {
                    let zv = z[0] + z[2] * dy + z[1] * dx;
                    frag.z = ((zv * 8.0).max(0.0) as u32).min(0x3_FFFF);
                    frag.dz = dz;
                }
                match cycle {
                    FILL => self.fill_pixel(rdram, x, y),
                    COPY => {
                        if let Some((s, t)) = frag.st {
                            self.copy_pixel(rdram, x, y, tile, s, t);
                        }
                    }
                    _ => self.pixel(rdram, x, y, &frag),
                }
            }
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
    fn combiner_clamp() {
        assert_eq!(clamp9(300), 255);
        assert_eq!(clamp9(-5), 0);
        assert_eq!(clamp9(128), 128);
    }
}
