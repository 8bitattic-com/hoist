//! The line renderer as it was before it drew eight pixels at a time, one
//! pixel after another: slower, but simple. Tests compare the two.

use super::*;

/// A screen pixel no layer covers (CGADSUB bit 5).
const BACKDROP: u8 = 5;
/// A sprite pixel of palettes 0-3, which colour math never applies to.
const OBJ_NO_MATH: u8 = 6;
/// Flag in a sprite pixel's priority: palettes 4-7, which colour math applies to.
const MATH: u8 = 0x80;

/// One layer's pixels on a line.
struct Layer {
    /// 15-bit colours.
    color: [u16; W],
    /// 0 where transparent, else the pixel's priority (see [`Slot`]); sprite
    /// pixels also carry [`MATH`].
    prio: [u8; W],
}

impl Layer {
    const fn new() -> Self {
        Layer {
            color: [0; W],
            prio: [0; W],
        }
    }

    /// Repeat the first pixel of every `size` pixels across the rest.
    fn mosaic(&mut self, size: usize) {
        for x in 0..W {
            let from = x - x % size;
            self.color[x] = self.color[from];
            self.prio[x] = self.prio[from];
        }
    }
}

/// How far forward each of a layer's priorities is in the current mode,
/// from 1 at the back; 0 for transparent pixels.
type Depths = [u8; 5];

/// The main or sub screen on a line: each pixel's colour, the layer it came
/// from and how far forward that is.
struct Screen {
    color: [u16; W],
    layer: [u8; W],
    depth: [u8; W],
}

impl Screen {
    fn new(backdrop: u16) -> Self {
        Screen {
            color: [backdrop; W],
            layer: [BACKDROP; W],
            depth: [0; W],
        }
    }

    /// Paint the pixels of `src` that are in front of what is there, except
    /// where `mask` is set.
    fn paint(&mut self, src: &Layer, layer: u8, depths: &Depths, mask: Option<&[bool; W]>) {
        for x in 0..W {
            let p = src.prio[x];
            let depth = depths[(p & !MATH) as usize];
            if depth > self.depth[x] && !mask.is_some_and(|m| m[x]) {
                self.color[x] = src.color[x];
                self.depth[x] = depth;
                self.layer[x] = if layer == OBJ as u8 && p & MATH == 0 {
                    OBJ_NO_MATH
                } else {
                    layer
                };
            }
        }
    }
}

/// Where each layer's window covers a line.
struct Windows {
    /// Whether the layer has a window at all.
    on: [bool; 6],
    inside: [[bool; W]; 6],
}

impl Ppu {
    /// Draw screen row `row` (0..224; hardware scanline `row + 1`) from the
    /// registers, VRAM, OAM and CGRAM as they are now.
    pub(super) fn reference_line(&mut self, row: usize) {
        if row >= HEIGHT as usize {
            return;
        }
        let at = row * W * 4;
        if self.forced_blank {
            for px in self.frame[at..at + W * 4].as_chunks_mut::<4>().0 {
                *px = [0, 0, 0, 0xFF];
            }
            return;
        }

        // The sub screen only shows through colour math that adds it.
        let add_sub = self.regs.cgwsel & 0x02 != 0;
        let need_sub = add_sub && self.regs.cgadsub & 0x3F != 0;
        let mut shown = self.regs.tm | if need_sub { self.regs.ts } else { 0 };
        if self.regs.mode == 7 && self.regs.setini & 0x40 == 0 {
            shown &= !0x02;
        }
        shown &= match self.regs.mode {
            0 => 0x1F,
            1 => 0x17,
            6 => 0x11,
            _ => 0x13,
        };

        let mut layers = [const { Layer::new() }; 5];
        let y = row as u32 + 1;
        if self.regs.mode == 7 {
            let [bg1, bg2, ..] = &mut layers;
            self.reference_mode7(y, bg1, (shown & 0x02 != 0).then_some(bg2));
        } else {
            let bits: &[u32] = match self.regs.mode {
                0 => &[2, 2, 2, 2],
                1 => &[4, 4, 2],
                2 => &[4, 4],
                3 => &[8, 4],
                4 => &[8, 2],
                5 => &[4, 2],
                _ => &[4],
            };
            for (l, &bpp) in bits.iter().enumerate() {
                if shown & (1 << l) == 0 {
                    continue;
                }
                // One copy of the code per bit depth, so each decodes only its planes.
                let out = &mut layers[l];
                match bpp {
                    2 => self.reference_bg::<2>(l, y, out),
                    4 => self.reference_bg::<4>(l, y, out),
                    _ => self.reference_bg::<8>(l, y, out),
                }
            }
        }
        if shown & (1 << OBJ) != 0 {
            self.reference_sprites(row, &mut layers[OBJ]);
        }

        let windows = self.reference_windows(shown);
        let order = match self.regs.mode {
            0 => ORDER_0,
            1 if self.regs.bg3_priority => ORDER_1_BG3,
            1 => ORDER_1,
            2..=5 => ORDER_2_TO_5,
            6 => ORDER_6,
            _ => ORDER_7,
        };
        let mut depths = [Depths::default(); 5];
        for (i, &(layer, prio)) in order.iter().enumerate() {
            depths[layer as usize][prio as usize] = i as u8 + 1;
        }
        let compose = |backdrop: u16, on: u8, windowed: u8| {
            let mut screen = Screen::new(backdrop);
            for (l, layer) in layers.iter().enumerate() {
                if on & shown & (1 << l) == 0 {
                    continue;
                }
                let mask = (windowed & (1 << l) != 0 && windows.on[l]).then(|| &windows.inside[l]);
                screen.paint(layer, l as u8, &depths[l], mask);
            }
            screen
        };
        let main = compose(self.cgram[0], self.regs.tm, self.regs.tmw);
        // Where the sub screen is empty it shows the fixed colour.
        let sub = if need_sub {
            compose(self.regs.fixed, self.regs.ts, self.regs.tsw)
        } else {
            Screen::new(self.regs.fixed)
        };

        let level: [u8; 32] = std::array::from_fn(|c| {
            let c8 = (c << 3 | c >> 2) as u32;
            (c8 * self.regs.brightness as u32 / 15) as u8
        });
        let clip_mode = self.regs.cgwsel >> 6;
        let prevent_mode = (self.regs.cgwsel >> 4) & 3;
        let subtract = self.regs.cgadsub & 0x80 != 0;
        let out = &mut self.frame[at..at + W * 4];
        for (x, px) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let inside = windows.on[COLOR] && windows.inside[COLOR][x];
            let clip = in_region(clip_mode, inside);
            let mut c = if clip { 0 } else { main.color[x] };
            let layer = main.layer[x];
            if layer != OBJ_NO_MATH
                && self.regs.cgadsub & (1 << layer) != 0
                && !in_region(prevent_mode, inside)
            {
                // The result is not halved where the main screen was clipped
                // or the sub screen is empty.
                let halve = self.regs.cgadsub & 0x40 != 0
                    && !clip
                    && !(add_sub && sub.layer[x] == BACKDROP);
                c = blend(c, sub.color[x], subtract, halve);
            }
            px[0] = level[c as usize & 31];
            px[1] = level[(c >> 5) as usize & 31];
            px[2] = level[(c >> 10) as usize & 31];
            px[3] = 0xFF;
        }
    }

    /// Where the windows of the layers in `shown`, and the colour window,
    /// cover the line.
    fn reference_windows(&self, shown: u8) -> Windows {
        let mut w = Windows {
            on: [false; 6],
            inside: [[false; W]; 6],
        };
        // The colour window matters when it picks where to clip or prevent math.
        let color_used = [self.regs.cgwsel >> 6, (self.regs.cgwsel >> 4) & 3]
            .iter()
            .any(|m| matches!(m, 1 | 2));
        let used = ((self.regs.tmw | self.regs.tsw) & shown) | (color_used as u8) << COLOR;
        for l in 0..6 {
            let sel = self.regs.win_sel[l];
            if used & (1 << l) == 0 || sel & 0b1010 == 0 {
                continue;
            }
            w.on[l] = true;
            let logic = self.regs.win_logic[l];
            for (x, inside) in w.inside[l].iter_mut().enumerate() {
                let one = |n: usize| {
                    let within =
                        x >= self.regs.win_left[n] as usize && x <= self.regs.win_right[n] as usize;
                    within ^ (sel & (1 << (n * 2)) != 0)
                };
                *inside = match (sel & 0b0010 != 0, sel & 0b1000 != 0) {
                    (true, false) => one(0),
                    (false, true) => one(1),
                    _ => match logic {
                        0 => one(0) | one(1),
                        1 => one(0) & one(1),
                        2 => one(0) ^ one(1),
                        _ => !(one(0) ^ one(1)),
                    },
                };
            }
        }
        w
    }

    /// The tilemap entry of background `l` at pixel (`px`, `py`) of its plane.
    fn reference_map_entry(&self, l: usize, px: u32, py: u32) -> u16 {
        let bg = &self.regs.bg[l];
        // Modes 5 and 6 always use 16-pixel-wide tiles.
        let tx = px >> if bg.big || self.regs.mode >= 5 { 4 } else { 3 };
        let ty = py >> if bg.big { 4 } else { 3 };
        let mut a = bg.map_base as u32 + ((ty & 31) << 5) + (tx & 31);
        if bg.map_wide && tx & 32 != 0 {
            a += 0x400;
        }
        if bg.map_tall && ty & 32 != 0 {
            a += if bg.map_wide { 0x800 } else { 0x400 };
        }
        self.vram[a as usize & VRAM_MASK]
    }

    /// Draw background `l` of modes 0 to 6 on scanline `y`, `BPP` bits deep.
    fn reference_bg<const BPP: u32>(&self, l: usize, y: u32, out: &mut Layer) {
        let bg = &self.regs.bg[l];
        let mosaic = self.regs.mosaic_size as u32;
        let y = if bg.mosaic { y - (y - 1) % mosaic } else { y };
        // Modes 5 and 6 are 512 pixels wide: every other one is drawn.
        let hires = self.regs.mode >= 5;
        let step = if hires { 2 } else { 1 };
        let hscroll = (bg.hofs as u32) << (hires as u32);
        let vscroll = bg.vofs as u32;
        let offset_per_tile = matches!(self.regs.mode, 2 | 4 | 6) && l < 2;
        let direct = BPP == 8 && l == 0 && self.regs.cgwsel & 1 != 0;
        let palette_base = if self.regs.mode == 0 {
            l as u32 * 32
        } else {
            0
        };
        let (wide, tall) = (bg.big || hires, bg.big);

        let mut x = 0;
        while x < W {
            // Each pass draws the pixels of one 8-pixel tile column.
            let offset_x = x as u32 * step + (hscroll & 7);
            let mut px = x as u32 * step + hscroll;
            let mut py = y + vscroll;
            if offset_per_tile && offset_x >= 8 {
                // BG3's tilemap holds scroll values for every column but the first.
                let bg3 = &self.regs.bg[2];
                let lx = (offset_x - 8) + (bg3.hofs as u32 & !7);
                let h = self.reference_map_entry(2, lx, bg3.vofs as u32) as u32;
                let valid = 0x2000 << l;
                if self.regs.mode == 4 {
                    // One entry, which says whether it is horizontal or vertical.
                    if h & valid != 0 {
                        if h & 0x8000 == 0 {
                            px = offset_x + (h & !7);
                        } else {
                            py = y + h;
                        }
                    }
                } else {
                    if h & valid != 0 {
                        px = offset_x + (h & !7);
                    }
                    let v = self.reference_map_entry(2, lx, bg3.vofs as u32 + 8) as u32;
                    if v & valid != 0 {
                        py = y + v;
                    }
                }
            }

            let entry = self.reference_map_entry(l, px, py) as u32;
            let (hflip, vflip) = (entry & 0x4000 != 0, entry & 0x8000 != 0);
            let mut xi = px & if wide { 15 } else { 7 };
            if hflip && wide {
                xi ^= 8;
            }
            let mut yi = py & if tall { 15 } else { 7 };
            if vflip {
                yi = if tall { 15 } else { 7 } - yi;
            }
            let tile = (entry + (xi >> 3) + ((yi >> 3) << 4)) & 0x3FF;
            let a = (bg.char_base as u32 + tile * BPP * 4 + (yi & 7)) as usize;
            let planes = |n: usize| plane_pair(self.vram[(a + n * 8) & VRAM_MASK]);
            let mut pixels = planes(0);
            if BPP >= 4 {
                pixels |= planes(1) << 2;
            }
            if BPP == 8 {
                pixels |= planes(2) << 4 | planes(3) << 6;
            }
            let palette = (entry >> 10) & 7;
            let colors = if BPP == 8 {
                0
            } else {
                (palette_base + (palette << BPP)) as usize
            };
            let prio = 1 + ((entry >> 13) & 1) as u8;

            let column = px & !7;
            while x < W && px & !7 == column {
                let from_right = if hflip { px & 7 } else { 7 - (px & 7) };
                let c = (pixels >> (from_right * 8)) as usize & 0xFF;
                if c == 0 {
                    out.prio[x] = 0;
                } else {
                    out.color[x] = if direct {
                        direct_color(c as u32, palette)
                    } else {
                        self.cgram[(colors + c) & 0xFF]
                    };
                    out.prio[x] = prio;
                }
                x += 1;
                px += step;
            }
        }
        if bg.mosaic && mosaic > 1 {
            out.mosaic(mosaic as usize);
        }
    }

    /// Draw mode 7's background on scanline `y`: BG1, and with EXTBG the
    /// same picture as BG2, where bit 7 of each pixel is its priority.
    fn reference_mode7(&self, y: u32, bg1: &mut Layer, mut bg2: Option<&mut Layer>) {
        let sext13 = |v: u16| ((v as i32) << 19) >> 19;
        let clip = |n: i32| if n & 0x2000 != 0 { n | !1023 } else { n & 1023 };
        let [a, b, c, d] = [0, 1, 2, 3].map(|i| self.regs.m7[i] as i32);
        let (cx, cy) = (
            sext13(self.regs.m7[4] as u16),
            sext13(self.regs.m7[5] as u16),
        );
        let (h, v) = (sext13(self.regs.m7_hofs), sext13(self.regs.m7_vofs));
        let mosaic = self.regs.mosaic_size as u32;
        let y = if self.regs.bg[0].mosaic {
            y - (y - 1) % mosaic
        } else {
            y
        };
        let y = if self.regs.m7_vflip {
            255 - y as i32
        } else {
            y as i32
        };
        let origin_x =
            ((a * clip(h - cx)) & !63) + ((b * clip(v - cy)) & !63) + ((b * y) & !63) + (cx << 8);
        let origin_y =
            ((c * clip(h - cx)) & !63) + ((d * clip(v - cy)) & !63) + ((d * y) & !63) + (cy << 8);
        let direct = self.regs.cgwsel & 1 != 0;
        for x in 0..W {
            let sx = if self.regs.m7_hflip {
                255 - x as i32
            } else {
                x as i32
            };
            let px = (origin_x + a * sx) >> 8;
            let py = (origin_y + c * sx) >> 8;
            let outside = (px | py) & !1023 != 0;
            let tile = if outside && self.regs.m7_over == 3 {
                0
            } else {
                let at = ((py >> 3) & 127) << 7 | ((px >> 3) & 127);
                self.vram[at as usize] as usize & 0xFF
            };
            let pixel = if outside && self.regs.m7_over == 2 {
                0
            } else {
                let at = tile << 6 | (py as usize & 7) << 3 | (px as usize & 7);
                (self.vram[at] >> 8) as u32
            };
            if pixel == 0 {
                bg1.prio[x] = 0;
            } else {
                bg1.color[x] = if direct {
                    direct_color(pixel, 0)
                } else {
                    self.cgram[pixel as usize]
                };
                bg1.prio[x] = 1;
            }
            if let Some(bg2) = bg2.as_deref_mut() {
                if pixel & 0x7F == 0 {
                    bg2.prio[x] = 0;
                } else {
                    bg2.color[x] = self.cgram[pixel as usize & 0x7F];
                    bg2.prio[x] = 1 + (pixel >> 7) as u8;
                }
            }
        }
        if mosaic > 1 {
            if self.regs.bg[0].mosaic {
                bg1.mosaic(mosaic as usize);
            }
            if let Some(bg2) = bg2
                && self.regs.bg[1].mosaic
            {
                bg2.mosaic(mosaic as usize);
            }
        }
    }

    /// Draw the sprites on screen row `row`, and note when there are more
    /// than the chip can show: 32 sprites, or 34 of their 8-pixel tiles.
    fn reference_sprites(&mut self, row: usize, out: &mut Layer) {
        let first = if self.regs.oam_rotate {
            (self.regs.oam_addr as usize >> 2) & 127
        } else {
            0
        };
        // A sprite's X (9 bits), Y and size in pixels.
        let place = |oam: &[u8; 544], s: usize| {
            let high = oam[0x200 + (s >> 2)] >> ((s & 3) * 2);
            let (w, h) = OBJ_SIZES[self.regs.obj_size as usize][(high >> 1) as usize & 1];
            let x = oam[s * 4] as u32 | (high as u32 & 1) << 8;
            (x, oam[s * 4 + 1] as u32, w, h)
        };
        let mut found = [0usize; 32];
        let mut count = 0;
        for i in 0..128 {
            let s = (first + i) & 127;
            let (x, y, w, h) = place(&self.sprites.oam, s);
            if (row as u32).wrapping_sub(y) & 0xFF >= h || (x > 256 && x + w - 1 < 512) {
                continue;
            }
            if count == found.len() {
                self.range_over = true;
                break;
            }
            found[count] = s;
            count += 1;
        }
        // Tiles are fetched from the last sprite found to the first, so the
        // first sprite's are drawn last, on top, and are the ones dropped
        // when there are too many.
        let mut tiles = 0;
        'sprites: for &s in found[..count].iter().rev() {
            let (x, y, w, _) = place(&self.sprites.oam, s);
            let attr = self.sprites.oam[s * 4 + 3];
            let (hflip, vflip) = (attr & 0x40 != 0, attr & 0x80 != 0);
            let line = (row as u32).wrapping_sub(y) & 0xFF;
            // A sprite taller than it is wide flips as two squares.
            let line = if vflip { line ^ (w - 1) } else { line };
            let chr = self.sprites.oam[s * 4 + 2] as u32;
            let base = self.regs.obj_base as u32
                + if attr & 1 != 0 {
                    self.regs.obj_gap as u32
                } else {
                    0
                };
            let palette = 128 + ((attr as usize >> 1) & 7) * 16;
            let prio = (1 + ((attr >> 4) & 3)) | if attr & 0x08 != 0 { MATH } else { 0 };
            for t in 0..w / 8 {
                let sx = (x + t * 8) & 511;
                if sx >= 256 && sx + 7 < 512 {
                    continue;
                }
                if tiles == 34 {
                    self.time_over = true;
                    break 'sprites;
                }
                tiles += 1;
                // The sprite's tiles are a block of the 16x16 name table.
                let column = if hflip { w / 8 - 1 - t } else { t };
                let tile = (((chr >> 4) + (line >> 3)) & 15) << 4 | ((chr + column) & 15);
                let a = (base + (tile << 4) + (line & 7)) as usize;
                let pixels = plane_pair(self.vram[a & VRAM_MASK])
                    | plane_pair(self.vram[(a + 8) & VRAM_MASK]) << 2;
                for b in 0..8 {
                    let px = ((sx + b) & 511) as usize;
                    if px >= W {
                        continue;
                    }
                    let from_right = if hflip { b } else { 7 - b };
                    let c = (pixels >> (from_right * 8)) as usize & 0x0F;
                    if c != 0 {
                        out.color[px] = self.cgram[palette + c];
                        out.prio[px] = prio;
                    }
                }
            }
        }
    }
}

/// Whether one of CGWSEL's two-bit region settings covers a pixel: never,
/// outside the colour window, inside it, or always.
fn in_region(mode: u8, inside: bool) -> bool {
    match mode {
        0 => false,
        1 => !inside,
        2 => inside,
        _ => true,
    }
}

/// Colour math: add `b` to `a` or subtract it, channel by channel, and
/// optionally halve the result.
fn blend(a: u16, b: u16, subtract: bool, halve: bool) -> u16 {
    let mut out = 0;
    for shift in [0, 5, 10] {
        let (x, y) = ((a >> shift) & 31, (b >> shift) & 31);
        let v = if subtract {
            x.saturating_sub(y) >> halve as u16
        } else if halve {
            (x + y) >> 1
        } else {
            (x + y).min(31)
        };
        out |= v << shift;
    }
    out
}

/// The eight pixels of one row of a tile, from a pair of its bitplanes (the
/// low and high bytes of a VRAM word): byte `n` of the result is the pixel
/// `n` from the right, two bits deep.
fn plane_pair(word: u16) -> u64 {
    /// Bit `n` of a byte, moved to bit 0 of byte `n`.
    fn spread(byte: u16) -> u64 {
        const ONES: u64 = 0x0101_0101_0101_0101;
        let bits = (byte as u64 & 0xFF).wrapping_mul(ONES) & 0x8040_2010_0804_0201;
        ((bits + 0x7F * ONES) >> 7) & ONES
    }
    spread(word) | spread(word >> 8) << 1
}
