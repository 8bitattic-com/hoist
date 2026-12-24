//! The picture: backgrounds (text, affine and bitmap), sprites, windows,
//! blending and mosaic, drawn a line at a time.
//!
//! A line is drawn from the registers as they are when it ends, at the
//! start of the horizontal blank, where games change them. Sprites are
//! drawn a line ahead, as on the console, which prepares them while it
//! shows the line before.
//!
//! Simplifications:
//! - A change in the middle of a line counts for all of it.
//! - The CPU never waits for the picture's own reads of video memory.
//! - Colours are shown as they are in the palette, not as the first model's
//!   dark screen showed them.

pub const WIDTH: usize = 240;
pub const HEIGHT: usize = 160;
/// Lines per frame, and cycles per line.
pub const LINES: u32 = 228;
pub const LINE_CYCLES: u64 = 1232;

const VRAM_SIZE: usize = 0x1_8000;
/// Where sprites' tiles start.
const OBJ_TILES: usize = 0x1_0000;

/// A pixel nothing was drawn in. Colours have 15 bits.
const CLEAR: u16 = 0x8000;

/// Layers by number, as the window and blending registers have them.
const OBJ: usize = 4;
const BACKDROP: usize = 5;

#[derive(Clone, Copy)]
struct ObjPixel {
    colour: u16,
    priority: u8,
    /// Blends with what is behind it, whatever the registers say.
    blends: bool,
    mosaic: bool,
}

const NO_OBJ: ObjPixel = ObjPixel {
    colour: CLEAR,
    priority: 4,
    blends: false,
    mosaic: false,
};

/// An affine background's reference point.
#[derive(Debug, Default, Clone, Copy)]
struct Point {
    x: i32,
    y: i32,
}

pub struct Ppu {
    pub vram: Box<[u8; VRAM_SIZE]>,
    pub palette: Box<[u8; 0x400]>,
    pub oam: Box<[u8; 0x400]>,
    /// The registers at 0x00 to 0x57, by halfword.
    regs: [u16; 0x2C],
    /// Affine backgrounds' reference points as written, and where the
    /// current line starts.
    reference: [Point; 2],
    current: [Point; 2],
    /// A reference point was written since the last line started, and the
    /// current line starts from it.
    moved: [bool; 2],
    reloaded: [bool; 2],
    /// `DISPCNT` at the starts of the last lines, latest first: it takes
    /// three lines for a layer to appear, or for all of them after a blank.
    latch: [u16; 3],
    /// The sprites of the line about to be shown, and where they make the
    /// sprite window.
    obj: [ObjPixel; WIDTH],
    obj_window: [bool; WIDTH],
    bg: [[u16; WIDTH]; 4],
    /// Whether the current line is in each window, by its top and bottom.
    window_y: [bool; 2],
    pub frame: Vec<u8>,
}

impl Default for Ppu {
    fn default() -> Self {
        let mut p = Ppu {
            vram: Box::new([0; VRAM_SIZE]),
            palette: Box::new([0; 0x400]),
            oam: Box::new([0; 0x400]),
            regs: [0; 0x2C],
            reference: [Point::default(); 2],
            current: [Point::default(); 2],
            moved: [false; 2],
            reloaded: [false; 2],
            latch: [0x80; 3],
            obj: [NO_OBJ; WIDTH],
            obj_window: [false; WIDTH],
            bg: [[CLEAR; WIDTH]; 4],
            window_y: [false; 2],
            frame: vec![0xFF; WIDTH * HEIGHT * 4],
        };
        p.regs[0] = 0x80;
        p
    }
}

/// Register numbers: their addresses.
const DISPCNT: usize = 0x00;
const GREEN_SWAP: usize = 0x02;
const BG0CNT: usize = 0x08;
const BG0HOFS: usize = 0x10;
const BG2PA: usize = 0x20;
const WIN0H: usize = 0x40;
const WIN0V: usize = 0x44;
const WININ: usize = 0x48;
const WINOUT: usize = 0x4A;
const MOSAIC: usize = 0x4C;
const BLDCNT: usize = 0x50;
const BLDALPHA: usize = 0x52;
const BLDY: usize = 0x54;

fn le16(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn rgba(c: u16) -> u32 {
    let ch = |s: u32| {
        let v = (c >> s & 31) as u32;
        v << 3 | v >> 2
    };
    ch(0) | ch(5) << 8 | ch(10) << 16 | 0xFF00_0000
}

/// Sum of `a` and `b` in sixteenths, rounded, channel by channel.
fn mix(a: u16, wa: u32, b: u16, wb: u32) -> u16 {
    [0, 5, 10].iter().fold(0, |c, &s| {
        let v = ((a >> s & 31) as u32 * wa + (b >> s & 31) as u32 * wb + 8) >> 4;
        c | (v.min(31) as u16) << s
    })
}

impl Ppu {
    fn reg(&self, addr: usize) -> u16 {
        self.regs[addr / 2]
    }

    fn mode(&self) -> u16 {
        self.reg(DISPCNT) & 7
    }

    /// Modes with a bitmap, which takes some of the sprites' memory.
    pub fn is_bitmap(&self) -> bool {
        self.mode() >= 3
    }

    /// Where in video memory `addr` is. `None` in the part of the sprites'
    /// memory that a bitmap took.
    #[inline]
    pub fn vram_at(&self, addr: u32) -> Option<usize> {
        let a = (addr & 0x1_FFFF) as usize;
        if a < VRAM_SIZE {
            return Some(a);
        }
        let a = a - 0x8000;
        (a >= 0x1_4000 || !self.is_bitmap()).then_some(a)
    }

    /// Whether byte writes reach video memory at `at`: only backgrounds'.
    pub fn takes_bytes(&self, at: usize) -> bool {
        at < if self.is_bitmap() { 0x1_4000 } else { 0x1_0000 }
    }

    /// Read the register at `addr`; `None` if it can't be read.
    pub fn read(&self, addr: usize) -> Option<u16> {
        Some(match addr {
            DISPCNT | GREEN_SWAP | WININ | WINOUT | BLDCNT | BLDALPHA => self.reg(addr),
            0x08..=0x0E => self.reg(addr),
            _ => return None,
        })
    }

    /// The register at `addr` as last written, for writes of one byte.
    pub fn written(&self, addr: usize) -> u16 {
        let half = |p: i32| (p >> (8 * (addr as u32 & 2))) as u16;
        match addr {
            0x28 | 0x2A => half(self.reference[0].x),
            0x2C | 0x2E => half(self.reference[0].y),
            0x38 | 0x3A => half(self.reference[1].x),
            0x3C | 0x3E => half(self.reference[1].y),
            _ => self.regs.get(addr / 2).copied().unwrap_or(0),
        }
    }

    pub fn write(&mut self, addr: usize, v: u16) {
        let mask = match addr {
            DISPCNT => 0xFFF7,
            GREEN_SWAP => 1,
            0x08 | 0x0A => 0xDFFF,
            WININ | WINOUT => 0x3F3F,
            BLDCNT => 0x3FFF,
            BLDALPHA => 0x1F1F,
            0x28..=0x2F | 0x38..=0x3F => {
                let (i, half) = ((addr - 0x28) / 16, addr & 2);
                let point = &mut self.reference[i];
                let p = if addr & 4 == 0 {
                    &mut point.x
                } else {
                    &mut point.y
                };
                *p = if half == 0 {
                    *p & !0xFFFF | v as i32
                } else {
                    *p & 0xFFFF | ((v as i32) << 20) >> 4
                };
                self.moved[i] = true;
                return;
            }
            _ => 0xFFFF,
        };
        if let Some(r) = self.regs.get_mut(addr / 2) {
            *r = v & mask;
        }
    }

    /// A line starts.
    pub fn start_line(&mut self, line: u32) {
        self.latch = [self.reg(DISPCNT), self.latch[0], self.latch[1]];
        for i in 0..2 {
            let moved = std::mem::take(&mut self.moved[i]);
            self.reloaded[i] = moved || line == HEIGHT as u32;
            if self.reloaded[i] {
                self.current[i] = self.reference[i];
            }
        }
        for w in 0..2 {
            let v = self.reg(WIN0V + 2 * w);
            if line == (v >> 8) as u32 {
                self.window_y[w] = true;
            }
            if line == (v & 0xFF) as u32 {
                self.window_y[w] = false;
            }
        }
    }

    /// Affine backgrounds move on from the line before: a little into the
    /// line, unless it starts from a new reference point.
    pub fn step_affine(&mut self, line: u32) {
        if !(1..HEIGHT as u32).contains(&line) {
            return;
        }
        for i in (0..2).filter(|&i| !self.reloaded[i]) {
            let a = BG2PA + 16 * i;
            let p = &mut self.current[i];
            p.x += self.regs[a / 2 + 1] as i16 as i32;
            p.y += self.regs[a / 2 + 3] as i16 as i32;
        }
    }

    /// Line `line` has been shown: draw it, and the next one's sprites.
    pub fn end_line(&mut self, line: u32) {
        if (line as usize) < HEIGHT {
            self.draw(line as usize);
        }
        let next = (line + 1) % LINES;
        if (next as usize) < HEIGHT {
            self.draw_sprites(next as i32);
        }
    }

    fn draw(&mut self, line: usize) {
        let cnt = self.reg(DISPCNT);
        let mut row = [0x7FFFu16; WIDTH];
        if (cnt | self.latch[1] | self.latch[2]) & 0x80 == 0 {
            self.spread_sprites();
            let on = cnt & self.latch[1] & self.latch[2];
            let shown = |bg: usize| on >> (8 + bg) & 1 != 0;
            let mut layers = [false; 4];
            for (bg, layer) in layers.iter_mut().enumerate() {
                let affine = match (self.mode(), bg) {
                    (0, _) | (1, 0..=1) => false,
                    (1, 2) | (2, 2..=3) => true,
                    (3..=5, 2) if shown(bg) => {
                        *layer = true;
                        self.draw_bitmap(line);
                        continue;
                    }
                    _ => continue,
                };
                if shown(bg) {
                    *layer = true;
                    if affine {
                        self.draw_affine(bg, line);
                    } else {
                        self.draw_text(bg, line);
                    }
                }
            }
            self.compose(layers, on & 0x1000 != 0, &mut row);
        }
        if self.reg(GREEN_SWAP) & 1 != 0 {
            for p in row.as_chunks_mut::<2>().0 {
                let green = p.map(|c| c & 0x3E0);
                *p = [p[0] & !0x3E0 | green[1], p[1] & !0x3E0 | green[0]];
            }
        }
        let out = &mut self.frame[line * WIDTH * 4..][..WIDTH * 4];
        for (px, c) in out.as_chunks_mut::<4>().0.iter_mut().zip(row) {
            *px = rgba(c).to_le_bytes();
        }
    }

    /// The size of a background's mosaic blocks, less one.
    fn mosaic(&self, bg: usize) -> (usize, usize) {
        if self.reg(BG0CNT + 2 * bg) & 0x40 == 0 {
            return (0, 0);
        }
        let m = self.reg(MOSAIC) as usize;
        (m & 15, m >> 4 & 15)
    }

    /// Repeat each block's first pixel through it.
    fn spread(row: &mut [u16; WIDTH], size: usize) {
        if size > 0 {
            for block in row.chunks_mut(size + 1) {
                block.fill(block[0]);
            }
        }
    }

    fn bg_colour(&self, i: usize) -> u16 {
        le16(&self.palette[..], i * 2) & 0x7FFF
    }

    fn draw_text(&mut self, bg: usize, line: usize) {
        let cnt = self.reg(BG0CNT + 2 * bg) as usize;
        let (mx, my) = self.mosaic(bg);
        let hofs = self.reg(BG0HOFS + 4 * bg) as usize & 0x1FF;
        let vofs = self.reg(BG0HOFS + 4 * bg + 2) as usize & 0x1FF;
        let tiles = (cnt >> 2 & 3) * 0x4000;
        let map = (cnt >> 8 & 31) * 0x800;
        let bytes = cnt & 0x80 != 0;
        let y = line - line % (my + 1) + vofs;
        let mut screen = map;
        // Screens beside each other come before those below.
        if cnt & 0x8000 != 0 && y & 0x100 != 0 {
            screen += if cnt & 0x4000 != 0 { 0x1000 } else { 0x800 };
        }
        let mut row = [CLEAR; WIDTH];
        let mut x = 0;
        while x < WIDTH {
            let sx = x + hofs;
            let mut at = screen + (y >> 3 & 31) * 64 + (sx >> 3 & 31) * 2;
            if cnt & 0x4000 != 0 && sx & 0x100 != 0 {
                at += 0x800;
            }
            let entry = le16(&self.vram[..], at & 0xFFFE) as usize;
            let fy = if entry & 0x800 != 0 {
                7 - (y & 7)
            } else {
                y & 7
            };
            let flip = if entry & 0x400 != 0 { 7 } else { 0 };
            let first = sx & 7;
            let n = (8 - first).min(WIDTH - x);
            let tile = entry & 0x3FF;
            if bytes {
                let at = tiles + tile * 64 + fy * 8;
                if at < OBJ_TILES {
                    for i in 0..n {
                        let c = self.vram[at + ((first + i) ^ flip)] as usize;
                        if c != 0 {
                            row[x + i] = self.bg_colour(c);
                        }
                    }
                }
            } else {
                let at = tiles + tile * 32 + fy * 4;
                if at < OBJ_TILES {
                    let b = &self.vram[at..at + 4];
                    let bits = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
                    for i in 0..n {
                        let c = (bits >> (((first + i) ^ flip) * 4)) as usize & 15;
                        if c != 0 {
                            row[x + i] = self.bg_colour((entry >> 12) * 16 + c);
                        }
                    }
                }
            }
            x += n;
        }
        Self::spread(&mut row, mx);
        self.bg[bg] = row;
    }

    /// Where an affine background's line starts, and its step per pixel. A
    /// mosaic block's lines all start where its first does.
    fn affine(&self, bg: usize, line: usize) -> (Point, i32, i32) {
        let a = (BG2PA + 16 * (bg - 2)) / 2;
        let p = |i: usize| self.regs[a + i] as i16 as i32;
        let back = (line % (self.mosaic(bg).1 + 1)) as i32;
        let at = self.current[bg - 2];
        let start = Point {
            x: at.x - p(1) * back,
            y: at.y - p(3) * back,
        };
        (start, p(0), p(2))
    }

    fn draw_affine(&mut self, bg: usize, line: usize) {
        let cnt = self.reg(BG0CNT + 2 * bg) as usize;
        let tiles = (cnt >> 2 & 3) * 0x4000;
        let map = (cnt >> 8 & 31) * 0x800;
        let shift = 7 + (cnt >> 14 & 3);
        let size = 1i32 << shift;
        let wraps = cnt & 0x2000 != 0;
        let (mut p, dx, dy) = self.affine(bg, line);
        let mut row = [CLEAR; WIDTH];
        for out in &mut row {
            let (mut x, mut y) = (p.x >> 8, p.y >> 8);
            p.x += dx;
            p.y += dy;
            if wraps {
                x &= size - 1;
                y &= size - 1;
            } else if x < 0 || y < 0 || x >= size || y >= size {
                continue;
            }
            let (x, y) = (x as usize, y as usize);
            let at = map + (y >> 3 << (shift - 3)) + (x >> 3);
            let tile = self.vram[at & 0xFFFF] as usize;
            let at = tiles + tile * 64 + (y & 7) * 8 + (x & 7);
            let c = self.vram[at & 0xFFFF] as usize;
            if c != 0 {
                *out = self.bg_colour(c);
            }
        }
        Self::spread(&mut row, self.mosaic(bg).0);
        self.bg[bg] = row;
    }

    fn draw_bitmap(&mut self, line: usize) {
        let (width, height) = if self.mode() == 5 {
            (160, 128)
        } else {
            (WIDTH as i32, HEIGHT as i32)
        };
        let page = if self.reg(DISPCNT) & 0x10 != 0 && self.mode() != 3 {
            0xA000
        } else {
            0
        };
        let (mut p, dx, dy) = self.affine(2, line);
        let mut row = [CLEAR; WIDTH];
        for out in &mut row {
            let (x, y) = (p.x >> 8, p.y >> 8);
            p.x += dx;
            p.y += dy;
            if x < 0 || y < 0 || x >= width || y >= height {
                continue;
            }
            let at = (y * width + x) as usize;
            if self.mode() == 4 {
                let c = self.vram[page + at] as usize;
                if c != 0 {
                    *out = self.bg_colour(c);
                }
            } else {
                *out = le16(&self.vram[..], page + at * 2) & 0x7FFF;
            }
        }
        Self::spread(&mut row, self.mosaic(2).0);
        self.bg[2] = row;
    }

    fn draw_sprites(&mut self, line: i32) {
        self.obj = [NO_OBJ; WIDTH];
        self.obj_window = [false; WIDTH];
        let cnt = self.reg(DISPCNT);
        if cnt & 0x1000 == 0 {
            return;
        }
        // The time there is to draw them, less when they leave the
        // horizontal blank free.
        let mut time: i32 = if cnt & 0x20 != 0 { 954 } else { 1210 };
        let my = (self.reg(MOSAIC) >> 12) as i32;
        for i in 0..128 {
            let a = [0, 2, 4].map(|o| le16(&self.oam[..], i * 8 + o) as usize);
            let affine = a[0] & 0x100 != 0;
            let mode = a[0] >> 10 & 3;
            if (!affine && a[0] & 0x200 != 0) || mode == 3 {
                continue;
            }
            const SIZES: [[(i32, i32); 4]; 4] = [
                [(8, 8), (16, 16), (32, 32), (64, 64)],
                [(16, 8), (32, 8), (32, 16), (64, 32)],
                [(8, 16), (8, 32), (16, 32), (32, 64)],
                [(8, 8); 4],
            ];
            let (w, h) = SIZES[a[0] >> 14][a[1] >> 14];
            // An affine sprite can have twice the room.
            let (bw, bh) = if affine && a[0] & 0x200 != 0 {
                (w * 2, h * 2)
            } else {
                (w, h)
            };
            let mut top = (a[0] & 0xFF) as i32;
            if top + bh > 256 {
                top -= 256;
            }
            if line < top || line >= top + bh {
                continue;
            }
            time -= if affine { 10 + 2 * bw } else { bw };
            if time < 0 {
                break;
            }
            let left = ((a[1] & 0x1FF) as i32) << 23 >> 23;
            if left + bw <= 0 {
                continue;
            }
            let has_mosaic = a[0] & 0x1000 != 0;
            let row = if has_mosaic {
                (line - line % (my + 1) - top).max(0)
            } else {
                line - top
            };
            let bytes = a[0] & 0x2000 != 0;
            let tile = a[2] & 0x3FF;
            if self.is_bitmap() && tile < 512 {
                continue;
            }
            let per_row = match (cnt & 0x40 != 0, bytes) {
                (false, _) => 32,
                (true, false) => w as usize / 8,
                (true, true) => w as usize / 4,
            };
            let tile = if bytes && cnt & 0x40 == 0 {
                tile & !1
            } else {
                tile
            };
            let priority = (a[2] >> 10 & 3) as u8;
            let palette = 256 + if bytes { 0 } else { (a[2] >> 12) * 16 };
            // Steps through the sprite, in 1/256 pixels.
            let (mut x, mut y, dx, dy);
            if affine {
                let m =
                    |n: usize| le16(&self.oam[..], (a[1] >> 9 & 31) * 32 + 6 + 8 * n) as i16 as i32;
                let (px, py) = (-bw / 2, row - bh / 2);
                (dx, dy) = (m(0), m(2));
                x = dx * px + m(1) * py + w * 128;
                y = dy * px + m(3) * py + h * 128;
            } else {
                let flip_x = a[1] & 0x1000 != 0;
                let flip_y = a[1] & 0x2000 != 0;
                (dx, dy) = (if flip_x { -256 } else { 256 }, 0);
                x = if flip_x { (w - 1) * 256 } else { 0 };
                y = (if flip_y { h - 1 - row } else { row }) * 256;
            }
            for sx in left..(left + bw).min(WIDTH as i32) {
                let (px, py) = (x >> 8, y >> 8);
                x += dx;
                y += dy;
                if sx < 0 || px < 0 || py < 0 || px >= w || py >= h {
                    continue;
                }
                let (px, py) = (px as usize, py as usize);
                let unit = if bytes { 2 } else { 1 };
                let t = tile + (py >> 3) * per_row + (px >> 3) * unit;
                let base = OBJ_TILES + (t & 0x3FF) * 32;
                let c = if bytes {
                    let at = base + (py & 7) * 8 + (px & 7);
                    self.vram[OBJ_TILES + (at & 0x7FFF)] as usize
                } else {
                    let b = self.vram[base + (py & 7) * 4 + (px & 7) / 2] as usize;
                    b >> ((px & 1) * 4) & 15
                };
                if mode == 2 {
                    self.obj_window[sx as usize] |= c != 0;
                    continue;
                }
                let o = self.obj[sx as usize];
                if priority < o.priority || o.colour == CLEAR {
                    let o = &mut self.obj[sx as usize];
                    if c != 0 {
                        o.colour = le16(&self.palette[..], (palette + c) * 2) & 0x7FFF;
                        o.blends = mode == 1;
                    }
                    // Even a clear pixel sets these.
                    o.priority = priority;
                    o.mosaic = has_mosaic;
                }
            }
        }
    }

    /// Repeat the first pixel of each of the sprites' mosaic blocks. A
    /// block starts anew at a sprite without mosaic or further to the front.
    fn spread_sprites(&mut self) {
        let size = (self.reg(MOSAIC) >> 8 & 15) as usize + 1;
        if size == 1 {
            return;
        }
        let mut held = NO_OBJ;
        for (x, o) in self.obj.iter_mut().enumerate() {
            let joins = o.mosaic && held.mosaic && o.priority >= held.priority;
            if x % size == 0 || !joins {
                held = *o;
            } else {
                *o = held;
            }
        }
    }

    /// Whether pixel `x` is between a window's left and right.
    fn in_window_x(v: u16, x: usize) -> bool {
        let (l, r) = ((v >> 8) as usize, (v & 0xFF) as usize);
        if l <= r {
            (l..r).contains(&x)
        } else {
            x >= l || x < r
        }
    }

    /// Put the layers together: `shown` says which backgrounds were drawn,
    /// and `sprites` whether they show.
    fn compose(&self, shown: [bool; 4], sprites: bool, row: &mut [u16; WIDTH]) {
        let cnt = self.reg(DISPCNT);
        let backdrop = self.bg_colour(0);
        // Backgrounds front to back.
        let priority = |bg: usize| (self.reg(BG0CNT + 2 * bg) & 3) as u8;
        let mut order = [0usize; 4];
        let mut n = 0;
        for p in 0..4 {
            for bg in (0..4).filter(|&bg| shown[bg] && priority(bg) == p) {
                order[n] = bg;
                n += 1;
            }
        }
        let order = &order[..n];
        let windows = cnt & 0xE000 != 0;
        let (win_in, win_out) = (self.reg(WININ), self.reg(WINOUT));
        let bld = self.reg(BLDCNT);
        let effect = bld >> 6 & 3;
        let first = |l: usize| bld >> l & 1 != 0;
        let second = |l: usize| bld >> (8 + l) & 1 != 0;
        let alpha = self.reg(BLDALPHA) as u32;
        let (eva, evb) = ((alpha & 31).min(16), (alpha >> 8 & 31).min(16));
        let evy = (self.reg(BLDY) as u32 & 31).min(16);
        for (x, out) in row.iter_mut().enumerate() {
            // Which layers show here, and whether effects apply (bit 5).
            let mask = if !windows {
                0x3F
            } else if cnt & 0x2000 != 0 && self.window_y[0] && Self::in_window_x(self.reg(WIN0H), x)
            {
                win_in & 0x3F
            } else if cnt & 0x4000 != 0
                && self.window_y[1]
                && Self::in_window_x(self.reg(WIN0H + 2), x)
            {
                win_in >> 8
            } else if cnt & 0x8000 != 0 && self.obj_window[x] {
                win_out >> 8
            } else {
                win_out & 0x3F
            };
            let obj = &self.obj[x];
            let mut obj_left = sprites && obj.colour != CLEAR && mask & 0x10 != 0;
            // The two layers in front.
            let mut top = [(backdrop, BACKDROP); 2];
            let mut found = 0;
            for &bg in order {
                if obj_left && obj.priority <= priority(bg) {
                    obj_left = false;
                    top[found] = (obj.colour, OBJ);
                    found += 1;
                    if found == 2 {
                        break;
                    }
                }
                let c = self.bg[bg][x];
                if c != CLEAR && mask >> bg & 1 != 0 {
                    top[found] = (c, bg);
                    found += 1;
                    if found == 2 {
                        break;
                    }
                }
            }
            if found < 2 && obj_left {
                top[found] = (obj.colour, OBJ);
                found += 1;
            }
            let (c, layer) = top[0];
            let (below, behind) = top[1];
            // Nothing is behind the backdrop.
            let can_mix = found > 0 && second(behind);
            *out = if layer == OBJ && obj.blends && can_mix {
                mix(c, eva, below, evb)
            } else if mask & 0x20 != 0 && first(layer) {
                match effect {
                    1 if can_mix => mix(c, eva, below, evb),
                    2 => mix(c, 16 - evy, 0x7FFF, evy),
                    3 => mix(c, 16 - evy, 0, 0),
                    _ => c,
                }
            } else {
                c
            };
        }
    }
}
