//! Drawing a span eight pixels at a time: what [`State::pixel`] does to
//! each, a step at a time for all eight.
//!
//! What a primitive asks for (its texture's format, its combiner's inputs,
//! its blender) is then looked at once for eight pixels, not for each. Each
//! step has a loop for each kind it draws, so all their combinations take
//! little code.
//!
//! The pixels must not touch each other's bytes, as those of one line do
//! not, unless the depth buffer is on it too: [`State::row`] says whether
//! they do. The few that do are left to [`State::pixel`].

use super::State;
use super::draw::{
    Blend, DECAL, Setup, TRANSLUCENT, WHOLE, Z_FAR, decal_reach, plane, slope_bits,
    z_compress_eight, z_decompress_eight,
};
use super::eight::{Eight, N, four};
use super::raster::{self, Prim, S, T, W, Z, sign};
use super::shared::Ram;

/// Which of a line's pixels are drawn at once, and where they go.
#[derive(Clone, Copy)]
pub(super) struct Row {
    x: i32,
    y: i32,
    /// How many there are, up to [`N`].
    n: usize,
    /// Where the first one's colour and depth are.
    color: usize,
    z: usize,
}

impl Row {
    /// The `n` pixels from `x`, on the same line.
    fn at(self, x: i32, n: usize, color_bytes: usize) -> Row {
        let by = (x - self.x) as usize;
        Row {
            x,
            n,
            color: self.color + by * color_bytes,
            z: self.z + by * 2,
            ..self
        }
    }
}

/// What eight pixels bring to the pipeline (`Fragment` in `draw.rs` is one's).
struct Pixels {
    shade: [Eight; 4],
    /// Texture coordinates in s10.5, when a texel is read.
    st: Option<(Eight, Eight)>,
    lod_frac: Eight,
    tiles: [Tiles; 2],
    /// How many of its samples cover each, 0 to 8.
    cvg: Eight,
}

/// The tile each pixel takes a texel from.
#[derive(Clone, Copy)]
enum Tiles {
    Same(usize),
    Each(Eight),
}

impl Tiles {
    /// The tiles `t`, as they are for the pixels of `mask`.
    #[inline(always)]
    fn new(t: Eight, mask: Eight) -> Tiles {
        let any = mask.first(t);
        if (t.eq(Eight::splat(any)) | !mask).all() {
            Tiles::Same(any as usize & 7)
        } else {
            Tiles::Each(t)
        }
    }
}

/// A triangle, as its spans are drawn.
pub(super) struct Triangle<'a> {
    pub prim: &'a Prim,
    pub rcp: &'static raster::Reciprocals,
    pub shaded: bool,
    pub textured: bool,
    pub persp: bool,
    pub sharpen: bool,
    pub detail: bool,
    pub antialias: bool,
    /// Each attribute's step from a pixel to the one on its right, and how far
    /// each of eight is from the first.
    pub step: [i32; 8],
    along: [Eight; 8],
    /// Steps of s, t and w to the next line.
    pub down: [i32; 3],
    /// Shade and depth steps to a sample, in quarters of a pixel and quarter
    /// lines.
    pub sample_dx: [i32; 4],
    pub sample_dy: [i32; 4],
    pub z_dx: i32,
    pub z_dy: i32,
}

impl<'a> Triangle<'a> {
    pub fn new(prim: &'a Prim, modes: u64, shaded: bool, textured: bool) -> Triangle<'a> {
        let ddx = &prim.ddx;
        let step = std::array::from_fn(|i| if i == Z { ddx[Z] } else { ddx[i] & !0x1F });
        let nth = Eight::from_fn(|i| i as i32);
        let mut along = [nth; 8];
        for (along, d) in along.iter_mut().zip(step) {
            *along = nth * d;
        }
        Triangle {
            prim,
            rcp: raster::reciprocals(),
            shaded,
            textured,
            persp: modes >> 51 & 1 != 0,
            sharpen: modes >> 49 & 1 != 0,
            detail: modes >> 50 & 1 != 0,
            antialias: modes >> 3 & 1 != 0,
            step,
            along,
            down: [S, T, W].map(|i| prim.ddy[i] & !0x7FFF),
            sample_dx: std::array::from_fn(|i| sign((ddx[i] & !0x1F) >> 14, 13)),
            sample_dy: std::array::from_fn(|i| sign(prim.ddy[i] >> 14, 13)),
            z_dx: sign(ddx[Z] >> 10, 22),
            z_dy: sign(prim.ddy[Z] >> 10, 22),
        }
    }

    /// The shade's channel `i` from its attribute: at the pixel's corner, or
    /// where `partly` says, at its first sample.
    #[inline(always)]
    fn shade(&self, i: usize, a: Eight, partly: Option<(Eight, Eight, Eight)>) -> Eight {
        let mut v = a >> 16;
        if let Some((full, ox, oy)) = partly {
            let part = ((a >> 14 << 2) + ox * self.sample_dx[i] + oy * self.sample_dy[i]) >> 4;
            v = full.pick(v, part);
        }
        // Bits 8 and 7 clamp: over 255, or under 0.
        let clamped = !v.has(0x80) & 0xFF;
        v.has(0x100).pick(clamped, v & 0xFF)
    }

    /// The depth, 18 bits, in the same way.
    #[inline(always)]
    fn depth(&self, a: Eight, partly: Option<(Eight, Eight, Eight)>) -> Eight {
        let whole = (a >> 10) & 0x3F_FFFF;
        let mut z = whole >> 3;
        if let Some((full, ox, oy)) = partly {
            z = full.pick(z, ((whole << 2) + ox * self.z_dx + oy * self.z_dy) >> 5);
        }
        let clamped = !z.has(1 << 17) & 0x3_FFFF;
        z.has(1 << 18).pick(clamped, z & 0x3_FFFF)
    }

    /// Texture coordinates, from s, t and w.
    #[inline(always)]
    fn divide(&self, s: Eight, t: Eight, w: Eight) -> (Eight, Eight) {
        raster::divide_eight(self.rcp, self.persp, s >> 16, t >> 16, w >> 16)
    }

    /// The level of detail's fraction for eight pixels, and their tiles.
    /// `a` is their s, t and w, and `st` those divided. The pixels not in
    /// `mask` may have any.
    #[inline(always)]
    fn detail(
        &self,
        su: &Setup,
        min_level: i32,
        a: [Eight; 3],
        (s, t): (Eight, Eight),
        mask: Eight,
    ) -> (Eight, [Tiles; 2]) {
        let p = self.prim;
        // How far the coordinates move to the next pixel (from the major edge
        // on), which is one of the eight but at their end, and to the next line.
        let past = |i: usize, by: i32| a[i].array()[0].wrapping_add(self.step[S + i] * by) >> 16;
        let end = if p.flip { N as i32 } else { -1 };
        let (ns, nt) = raster::divide(
            self.rcp,
            self.persp,
            past(0, end),
            past(1, end),
            past(2, end),
        );
        let (ns, nt) = if p.flip {
            (s.next_each(ns), t.next_each(nt))
        } else {
            (s.previous_each(ns), t.previous_each(nt))
        };
        let [ds, dt, dw] = self.down;
        let (ys, yt) = self.divide(a[0] + ds, a[1] + dt, a[2] + dw);
        let clamped = (s | t | ns | nt | ys | yt).has(0x6_0000);
        let lod = raster::lod_between_eight(s, t, ns, nt, Eight::splat(0));
        let lod = raster::lod_between_eight(s, t, ys, yt, lod);
        let (frac, tiles) = raster::level_eight(
            lod,
            clamped,
            p.tile,
            p.levels,
            min_level,
            self.sharpen,
            self.detail,
        );
        if !su.lod {
            return (
                frac,
                [Tiles::Same(p.tile & 7), Tiles::Same((p.tile + 1) & 7)],
            );
        }
        (
            frac,
            [
                Tiles::new(tiles[0] & 7, mask),
                Tiles::new(tiles[1] & 7, mask),
            ],
        )
    }
}

impl State {
    /// The pixels `x0` to `x1` of line `y`, if they can be drawn eight at a time:
    /// not where they aren't all in RDRAM, or colours and depths overlap, or the
    /// framebuffer has 8 bits a pixel.
    pub(super) fn row(&self, su: &Setup, ram: Ram<'_>, y: i32, x0: i32, x1: i32) -> Option<Row> {
        #[cfg(test)]
        {
            assert!(x1 < self.clip()[2], "past the scissor");
            if self.singly {
                return None;
            }
        }
        let bytes = self.color.pixel_bytes();
        if bytes == 1 || x1 < x0 {
            return None;
        }
        let color = (self.color_at(x0, y) & 0x7F_FFFF) as usize;
        let z = self.z_at(x0, y);
        let n = (x1 - x0 + 1) as usize;
        let (color_end, z_end) = (color + n * bytes as usize, z + n * 2);
        let depth = su.z_compare || su.z_update;
        let apart = color_end <= z || z_end <= color;
        let fits = color_end <= ram.len() && (!depth || z_end <= ram.len() && apart);
        #[cfg(test)]
        self.together.set(self.together.get() + fits as u32);
        fits.then_some(Row {
            x: x0,
            y,
            n,
            color,
            z,
        })
    }

    /// Draw a triangle's span, whose pixels are `row`.
    pub(super) fn triangle_span(
        &self,
        su: &mut Setup,
        ram: Ram<'_>,
        tri: &Triangle,
        sp: &raster::Span,
        cvg: &[u8],
        row: Row,
    ) {
        let bytes = self.color.pixel_bytes() as usize;
        // The attributes hold at `unscrx`, and step from there to the major
        // edge, 12 bits of pixels at most, and on.
        let from = if tri.prim.flip {
            ((sp.rx - sp.unscrx) & 0xFFF) + row.x - sp.rx
        } else {
            row.x - sp.rx - ((sp.unscrx - sp.rx) & 0xFFF)
        };
        let mut a: [i32; 8] =
            std::array::from_fn(|i| sp.attr[i].wrapping_add(tri.step[i].wrapping_mul(from)));
        let end = row.x + row.n as i32;
        let mut x = row.x;
        while x < end {
            let row = row.at(x, ((end - x) as usize).min(N), bytes);
            let mut c = [0u8; N];
            c[..row.n].copy_from_slice(&cvg[x as usize..x as usize + row.n]);
            self.triangle_pixels(su, ram, tri, &a, c, row);
            for (v, d) in a.iter_mut().zip(tri.step) {
                *v = v.wrapping_add(d.wrapping_mul(N as i32));
            }
            x += N as i32;
        }
    }

    /// Eight pixels of a triangle, the first's attributes being `a`, and their
    /// coverage `c`.
    #[inline(always)]
    fn triangle_pixels(
        &self,
        su: &mut Setup,
        ram: Ram<'_>,
        tri: &Triangle,
        a: &[i32; 8],
        c: [u8; N],
        row: Row,
    ) {
        let whole = c == [0xFF; N];
        let samples = Eight::bytes(c);
        let mask = samples.has(if tri.antialias { 0xFF } else { 0x80 });
        if !mask.any() {
            return;
        }
        let at = |i: usize| tri.along[i] + a[i];
        // Partly covered pixels are taken at their first sample.
        let partly = (!whole).then(|| {
            let (mut x, mut y) = ([0; N], [0; N]);
            for i in 0..N {
                (x[i], y[i]) = raster::SAMPLE[c[i] as usize];
            }
            let full = samples.eq(Eight::splat(0xFF));
            (full, Eight::bytes(x), Eight::bytes(y))
        });
        let mut z = Eight::splat(0);
        if su.z_compare || su.z_update {
            z = if su.z_prim {
                Eight::splat((self.prim_z as i32) << 3)
            } else {
                tri.depth(at(Z), partly)
            };
        }
        let full = partly.map_or(Eight::splat(-1), |(full, ..)| full);
        let mask = self.depth_eight(su, ram, row, z, full, mask);
        if !mask.any() {
            return;
        }
        let mut px = Pixels {
            shade: [Eight::splat(0); 4],
            st: None,
            lod_frac: Eight::splat(0),
            tiles: [
                Tiles::Same(tri.prim.tile & 7),
                Tiles::Same((tri.prim.tile + 1) & 7),
            ],
            cvg: Eight::splat(8),
        };
        if partly.is_some() && su.counts_cvg {
            // The bits of all eight bytes, counted at once.
            let v = u64::from_le_bytes(c);
            let v = v - (v >> 1 & 0x5555_5555_5555_5555);
            let v = (v & 0x3333_3333_3333_3333) + (v >> 2 & 0x3333_3333_3333_3333);
            let v = (v + (v >> 4)) & 0x0F0F_0F0F_0F0F_0F0F;
            px.cvg = Eight::bytes(v.to_le_bytes());
        }
        if tri.shaded && su.shade {
            px.shade = four(|i| tri.shade(i, at(i), partly));
        }
        if tri.textured && (su.tex0 || su.tex1 || su.dolod) {
            let stw = [at(S), at(T), at(W)];
            let (s, t) = tri.divide(stw[0], stw[1], stw[2]);
            px.st = Some((raster::clamp_coord_eight(s), raster::clamp_coord_eight(t)));
            if su.dolod {
                let min_level = self.prim_min_level as i32;
                (px.lod_frac, px.tiles) = tri.detail(su, min_level, stw, (s, t), mask);
            }
        }
        self.color_eight(su, ram, row, &px, z, mask);
    }

    /// Draw a rectangle's line, whose pixels are `row`. When it is textured,
    /// `texture` has its tile, and s and t at the first pixel and how far they
    /// move to the next, in 32nds.
    pub(super) fn rectangle_span(
        &self,
        su: &mut Setup,
        ram: Ram<'_>,
        row: Row,
        texture: Option<RectTexture>,
    ) {
        let bytes = self.color.pixel_bytes() as usize;
        let end = row.x + row.n as i32;
        let z = Eight::splat((self.prim_z as i32) << 3);
        let nth = Eight::from_fn(|i| i as i32);
        for x in (row.x..end).step_by(N) {
            let row = row.at(x, ((end - x) as usize).min(N), bytes);
            let here = nth.less(Eight::splat(row.n as i32));
            let mask = self.depth_eight(su, ram, row, z, Eight::splat(-1), here);
            if !mask.any() {
                continue;
            }
            let along = |s: Along| (((nth + (x - s.from)) * s.step) >> 5) + s.start;
            let tile = texture.map_or(0, |t| t.tile);
            let px = Pixels {
                shade: [Eight::splat(0); 4],
                st: texture.map(|t| (along(t.s), along(t.t))),
                lod_frac: Eight::splat(if su.lod { 0 } else { 255 }),
                tiles: [Tiles::Same(tile & 7), Tiles::Same((tile + 1) & 7)],
                cvg: Eight::splat(8),
            };
            self.color_eight(su, ram, row, &px, z, mask);
        }
    }

    /// Which of the pixels `mask` pass the depth test ([`State::depth`]).
    #[inline(always)]
    fn depth_eight(
        &self,
        su: &Setup,
        ram: Ram<'_>,
        row: Row,
        z: Eight,
        full: Eight,
        mask: Eight,
    ) -> Eight {
        if !su.z_compare {
            return mask;
        }
        let stored = read_halves(ram, row.z, row.n);
        let old = z_decompress_eight(stored);
        let cleared = old.eq(Eight::splat(Z_FAR as i32));
        let pass = if su.z_mode == DECAL {
            let stored = stored.array();
            let reach = Eight::from_fn(|i| decal_reach(su.dz, stored[i] as u16) as i32);
            let off = z - old;
            let off = off.max(Eight::splat(0) - off);
            !cleared & !reach.less(off)
        } else {
            let mut pass = z.less(old) | cleared;
            if su.z_mode != TRANSLUCENT {
                pass = pass | z.eq(old) & !full;
            }
            pass
        };
        mask & pass
    }

    /// Texels at (`s`, `t`), each of its own tile, for the pixels of `mask`.
    #[inline(always)]
    fn texels(&self, su: &Setup, tiles: Tiles, s: Eight, t: Eight, mask: Eight) -> [Eight; 4] {
        let of = |tile: usize| su.samplers[tile].sample_eight(&self.tmem, &self.palette, s, t);
        match tiles {
            Tiles::Same(tile) => of(tile),
            Tiles::Each(tiles) => {
                let mut texels = [Eight::splat(0); 4];
                let mut left = mask;
                while left.any() {
                    let tile = left.first(tiles);
                    let here = tiles.eq(Eight::splat(tile));
                    let these = of(tile as usize & 7);
                    texels = four(|c| here.pick(these[c], texels[c]));
                    left = left & !here;
                }
                texels
            }
        }
    }

    /// The rest of the pixels' way, for those of `mask`, which passed the depth
    /// test ([`State::color`]).
    #[inline(always)]
    fn color_eight(
        &self,
        su: &mut Setup,
        ram: Ram<'_>,
        row: Row,
        px: &Pixels,
        z: Eight,
        mut mask: Eight,
    ) {
        // What the combiner doesn't read is left as it was.
        for (read, tiles, at) in [
            (su.tex0, px.tiles[0], plane::TEX0),
            (su.tex1, px.tiles[1], plane::TEX1),
        ] {
            if read {
                let texels = match px.st {
                    Some((s, t)) => self.texels(su, tiles, s, t, mask),
                    None => [Eight::splat(0); 4],
                };
                su.planes[at..][..4].copy_from_slice(&texels);
            }
        }
        if su.shade {
            su.planes[plane::SHADE..][..4].copy_from_slice(&px.shade);
        }
        su.planes[plane::LOD] = px.lod_frac;
        let combined = if su.two {
            let first = su.combine_eight(0);
            if su.pass {
                first
            } else {
                su.planes[plane::COMBINED..][..4].copy_from_slice(&first);
                // As the multiplier reads them ([`super::draw::signed9`]).
                let signed = four(|i| first[i].sign(9));
                su.planes[plane::COMBINED_MUL..][..4].copy_from_slice(&signed);
                su.combine_eight(1)
            }
        } else {
            su.combine_eight(1)
        };
        let mut combined = four(|i| combined[i].clamp(0, 255));
        let mut cvg = px.cvg;
        if su.cvg_x_alpha || su.alpha_cvg {
            // [`super::draw::cover`]
            let alpha = combined[3];
            let scaled = if su.cvg_x_alpha {
                let full = alpha.eq(Eight::splat(255)).pick(Eight::splat(256), alpha);
                (full * px.cvg + 4) >> 3
            } else {
                px.cvg << 5
            };
            if su.antialias {
                mask = mask & scaled.has(!31);
            }
            if su.alpha_cvg {
                combined[3] = scaled.min(Eight::splat(255));
            }
            cvg = scaled >> 5;
        }
        if su.alpha_compare {
            let least = if su.noise.is_some() {
                Eight::from_fn(|i| su.threshold(row.x + i as i32, row.y))
            } else {
                Eight::splat(su.blend[3])
            };
            mask = mask & !combined[3].less(least);
        }
        if !mask.any() {
            return;
        }
        let whole = Eight::splat(WHOLE);
        let stored = if su.reads_cvg {
            self.cvgs(ram, row)
        } else {
            whole
        };
        let sum = cvg + stored;
        let mut out = if su.blend_none {
            combined
        } else {
            self.blend_eight(su, &su.blends, ram, row, combined, px.shade[3], stored)
        };
        if su.color_on_cvg {
            let over = !whole.less(sum);
            if (over & mask).any() {
                let ops = &su.over;
                let these = self.blend_eight(su, ops, ram, row, combined, px.shade[3], stored);
                out = four(|i| over.pick(these[i], out[i]));
            }
        }
        let left = (su.cvg_dest & 1 != 0).then(|| su.cvg_left(sum, stored, |v| v & WHOLE, whole));
        self.put_colors(ram, row, out, left, mask);
        if su.z_update {
            let z = z_compress_eight(z) | slope_bits(su.dz) as i32;
            write_halves(ram, row.z, z, mask);
        }
    }

    /// The blender ([`State::blend_pixel`]).
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn blend_eight(
        &self,
        su: &Setup,
        ops: &[Blend; 2],
        ram: Ram<'_>,
        row: Row,
        combined: [Eight; 4],
        shade_alpha: Eight,
        stored: Eight,
    ) -> [Eight; 4] {
        let none = Eight::splat(0);
        let mut memory = [none; 4];
        if su.image_read {
            memory = self.colors(ram, row);
        }
        memory[3] = stored << 5;
        let constant = |c: &[i32; 4]| four(|i| Eight::splat(c[i]));
        let mut pixel = combined;
        for op in &ops[..su.blend_cycles] {
            let color = |s: u8| match s {
                0 => pixel,
                1 => memory,
                2 => constant(&su.blend),
                _ => constant(&su.fog),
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
                1 => Eight::splat(su.fog[3]),
                2 => shade_alpha,
                _ => Eight::splat(0),
            };
            let b = match ba {
                0 => Eight::splat(255) - a,
                1 => memory[3],
                2 => Eight::splat(255),
                _ => Eight::splat(0),
            };
            let (a, b) = (a >> 3, (b >> 3) + 1);
            let mix = |i: usize| ((p[i] * a + mc[i] * b) >> 5) & 0xFF;
            pixel = [mix(0), mix(1), mix(2), pixel[3]];
        }
        pixel
    }

    /// The colours in the framebuffer ([`State::get_color`]).
    #[inline(always)]
    fn colors(&self, ram: Ram<'_>, row: Row) -> [Eight; 4] {
        if self.color.size == 3 {
            let mut c = [[0; N]; 4];
            for i in 0..row.n {
                let p: [u8; 4] = ram.get(row.color + i * 4).unwrap_or_default();
                for (c, p) in c.iter_mut().zip(p) {
                    c[i] = p as i32;
                }
            }
            return four(|i| Eight::new(c[i]));
        }
        let v = read_halves(ram, row.color, row.n);
        let c = |s: u32| {
            let x = (v >> s) & 31;
            x << 3 | x >> 2
        };
        [c(11), c(6), c(1), v.has(1) & 255]
    }

    /// The framebuffer's coverage ([`State::get_cvg`]).
    #[inline(always)]
    fn cvgs(&self, ram: Ram<'_>, row: Row) -> Eight {
        if self.color.size != 3 && row.n == N {
            let last = read_halves(ram, row.color, N) & 1;
            return last << 2 | Eight::bytes(ram.hidden(row.color));
        }
        let mut c = [0; N];
        for (i, c) in c.iter_mut().enumerate().take(row.n) {
            *c = if self.color.size == 3 {
                ram.get(row.color + i * 4 + 3).map_or(0, |[b]| b >> 5) as i32
            } else {
                let at = row.color + i * 2;
                let last = ram.get(at + 1).map_or(0, |[b]| b & 1);
                (last << 2 | ram.hidden::<1>(at)[0]) as i32
            };
        }
        Eight::new(c)
    }

    /// Write the colours of `mask` to the framebuffer, and their coverage, or
    /// a whole pixel's ([`State::put_color`]).
    #[inline(always)]
    fn put_colors(&self, ram: Ram<'_>, row: Row, c: [Eight; 4], cvg: Option<Eight>, mask: Eight) {
        if self.color.size == 3 {
            let (c, mask) = (c.map(Eight::array), mask.array());
            let cvg = cvg.unwrap_or(Eight::splat(WHOLE)).array();
            for i in (0..N).filter(|&i| mask[i] != 0) {
                let p = [
                    c[0][i] as u8,
                    c[1][i] as u8,
                    c[2][i] as u8,
                    (cvg[i] as u8) << 5,
                ];
                ram.put(row.color + i * 4, p);
            }
            return;
        }
        let v = (c[0] >> 3) << 11 | (c[1] >> 3) << 6 | (c[2] >> 3) << 1;
        let last = cvg.map_or(Eight::splat(1), |c| c >> 2);
        let hidden = cvg.map_or([3; N], |c| (c & 3).to_bytes());
        let halves = (v | last).to_halves();
        if mask.all() {
            ram.put(row.color, halves);
            ram.put_hidden(row.color, hidden);
            return;
        }
        for (i, (&half, m)) in halves.as_chunks().0.iter().zip(mask.array()).enumerate() {
            if m != 0 {
                ram.put::<2>(row.color + i * 2, half);
                ram.put_hidden(row.color + i * 2, [hidden[i]]);
            }
        }
    }
}

/// A rectangle's texture, as [`State::rectangle_span`] takes it.
#[derive(Clone, Copy)]
pub(super) struct RectTexture {
    pub tile: usize,
    pub s: Along,
    pub t: Along,
}

/// A texture coordinate along a line: `start`, and `step` 32nds more for each
/// pixel past `from`.
#[derive(Clone, Copy)]
pub(super) struct Along {
    pub start: i32,
    pub step: i32,
    pub from: i32,
}

/// The first `n` of eight 16-bit numbers at `at`, and 0 for the rest: those
/// may be another job's.
#[inline(always)]
fn read_halves(ram: Ram<'_>, at: usize, n: usize) -> Eight {
    if n == N {
        return Eight::halves(ram.get(at).unwrap_or_default());
    }
    let mut v = [0; N];
    for (i, v) in v.iter_mut().enumerate().take(n) {
        *v = ram.get(at + i * 2).map_or(0, u16::from_be_bytes) as i32;
    }
    Eight::new(v)
}

/// Write those of `mask` of eight 16-bit numbers at `at`.
#[inline(always)]
fn write_halves(ram: Ram<'_>, at: usize, v: Eight, mask: Eight) {
    let bytes = v.to_halves();
    if mask.all() {
        ram.put(at, bytes);
        return;
    }
    for (i, (&half, m)) in bytes.as_chunks().0.iter().zip(mask.array()).enumerate() {
        if m != 0 {
            ram.put::<2>(at + i * 2, half);
        }
    }
}
