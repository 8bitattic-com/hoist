//! The SNES picture chip (its two PPU chips, seen as one): the registers at
//! `$2100-$213F`, video RAM, sprite memory, the palette, and a line renderer.
//!
//! The machine decodes the bus and owns all timing. It calls
//! [`Ppu::render_line`] once per visible line, at the start of that line's
//! horizontal blank, so register writes take effect on whole lines.
//!
//! A line is drawn layer by layer: each enabled background, then the
//! sprites, goes into a line buffer, whose pixels are painted on the main
//! screen where they are in front of what is there (and on the sub screen,
//! when colour math reads it). Colour math then combines the two. Pixels are
//! bytes, palette entries, until then, so eight of them move as one `u64`.
//!
//! When the host has threads to help ([`hoist_core::jobs`]), lines wait and
//! are drawn many at once ([`Ppu::flush`]), each from the registers, palette
//! and sprites as they were on it.
//!
//! Not drawn: interlace, pseudo-hires, and the 512-pixel output of modes 5
//! and 6. Those two modes are drawn 256 pixels wide from every other column
//! of their 512, main screen only.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

pub const WIDTH: u32 = 256;
pub const HEIGHT: u32 = 224;

const W: usize = WIDTH as usize;
/// Video RAM is 32 KiB words.
const VRAM_MASK: usize = 0x7FFF;

/// Layer numbers, as the bits of TM/TS and CGADSUB: backgrounds 1-4 are 0-3.
const OBJ: usize = 4;
/// The colour window's index among the window settings.
const COLOR: usize = 5;
/// A screen pixel no layer covers (CGADSUB bit 5).
const BACKDROP: usize = 5;
/// The first palette entry of sprite palettes 4 to 7: colour math never
/// applies to palettes 0 to 3.
const OBJ_MATH: u8 = 192;

/// A sprite's width and height in pixels for each OBSEL size setting, small then large.
const OBJ_SIZES: [[(u32, u32); 2]; 8] = [
    [(8, 8), (16, 16)],
    [(8, 8), (32, 32)],
    [(8, 8), (64, 64)],
    [(16, 16), (32, 32)],
    [(16, 16), (64, 64)],
    [(32, 32), (64, 64)],
    [(16, 32), (32, 64)],
    [(16, 32), (32, 32)],
];

/// A layer and a priority within it: backgrounds have 1 (low) and 2 (high),
/// sprites 1 to 4.
type Slot = (u8, u8);
const B1L: Slot = (0, 1);
const B1H: Slot = (0, 2);
const B2L: Slot = (1, 1);
const B2H: Slot = (1, 2);
const B3L: Slot = (2, 1);
const B3H: Slot = (2, 2);
const B4L: Slot = (3, 1);
const B4H: Slot = (3, 2);
const S0: Slot = (4, 1);
const S1: Slot = (4, 2);
const S2: Slot = (4, 3);
const S3: Slot = (4, 4);

/// Each mode's layers, back to front.
const ORDER_0: &[Slot] = &[B4L, B3L, S0, B4H, B3H, S1, B2L, B1L, S2, B2H, B1H, S3];
const ORDER_1: &[Slot] = &[B3L, S0, B3H, S1, B2L, B1L, S2, B2H, B1H, S3];
/// Mode 1 with BGMODE's BG3 priority bit.
const ORDER_1_BG3: &[Slot] = &[B3L, S0, S1, B2L, B1L, S2, B2H, B1H, S3, B3H];
const ORDER_2_TO_5: &[Slot] = &[B2L, S0, B1L, S1, B2H, S2, B1H, S3];
const ORDER_6: &[Slot] = &[S0, B1L, S1, S2, B1H, S3];
/// Mode 7; BG2 is there only with EXTBG.
const ORDER_7: &[Slot] = &[B2L, S0, B1L, S1, B2H, S2, S3];

/// One background's registers.
#[derive(Clone, Copy, Default)]
struct Bg {
    /// Word address of the tilemap.
    map_base: u16,
    /// The tilemap is 64 tiles wide (or tall), not 32.
    map_wide: bool,
    map_tall: bool,
    /// Word address of the tile graphics.
    char_base: u16,
    /// 16x16 tiles.
    big: bool,
    mosaic: bool,
    hofs: u16,
    vofs: u16,
}

impl Bg {
    /// The address of the tilemap's row at `py` of the plane.
    fn map_row(&self, py: u32) -> u32 {
        let ty = py >> if self.big { 4 } else { 3 };
        let below = match self.map_tall && ty & 32 != 0 {
            true if self.map_wide => 0x800,
            true => 0x400,
            false => 0,
        };
        self.map_base as u32 + ((ty & 31) << 5) + below
    }

    /// The address of the entry at `px` of the plane, in the row at `row`.
    /// `wide` tiles are 16 pixels wide.
    fn map_at(&self, wide: bool, px: u32, row: u32) -> usize {
        let tx = px >> if wide { 4 } else { 3 };
        let beside = if self.map_wide { (tx & 32) << 5 } else { 0 };
        (row + (tx & 31) + beside) as usize & VRAM_MASK
    }
}

/// Room for a line's pixels and what hangs over its ends: layers are drawn
/// eight pixels at a time.
const SPAN: usize = W + 16;

/// One layer's pixels on a line.
struct Layer {
    /// Palette entries, or for direct colour the colours themselves.
    color: [u8; SPAN],
    /// How far forward each pixel is in the current mode, from 1 at the back;
    /// 0 where transparent.
    depth: [u8; SPAN],
    /// The tile palettes, of 8-bit backgrounds only (for direct colour).
    palette: [u8; SPAN],
    /// Where the screen's first pixel is.
    left: usize,
}

impl Layer {
    fn new() -> Self {
        Layer {
            color: [0; SPAN],
            depth: [0; SPAN],
            palette: [0; SPAN],
            left: 0,
        }
    }

    /// Repeat the first pixel of every `size` pixels across the rest.
    fn mosaic(&mut self, size: usize) {
        for line in [&mut self.color, &mut self.depth, &mut self.palette] {
            for block in line[self.left..][..W].chunks_mut(size) {
                block.fill(block[0]);
            }
        }
    }
}

/// How far forward each of a layer's priorities is in the current mode,
/// from 1 at the back; 0 for transparent pixels.
type Depths = [u8; 5];

/// A byte for each pixel of a line: 0xFF where something holds, else 0.
type Mask = [u8; W];
const NOWHERE: Mask = [0; W];

/// What a screen's pixel is: one colour math applies to.
const MATH: u8 = 1;
/// One of BG1's, while its pixels are colours, not palette entries.
const DIRECT: u8 = 2;

/// The main or sub screen on a line.
struct Screen {
    /// Palette entries, or direct colours. No layer has 0 in one: that is
    /// the backdrop.
    color: [u8; W],
    /// How far forward each pixel is.
    depth: [u8; W],
    /// [`MATH`] and [`DIRECT`].
    kind: [u8; W],
}

impl Screen {
    /// Nothing but the backdrop, of kind `kind`.
    fn new(kind: u8) -> Self {
        Screen {
            color: [0; W],
            depth: [0; W],
            kind: [kind; W],
        }
    }

    /// Paint the pixels of `src` that are in front of what is there, except
    /// where `hidden`. They are of the first of `kinds`, or of the second
    /// where they have sprite palettes 4 to 7.
    #[inline(never)]
    fn paint(&mut self, src: &Layer, [low, high]: [u8; 2], hidden: &Mask) {
        // Masks and no branches, and a function of its own: that is what
        // becomes vector code.
        let color: &[u8; W] = src.color[src.left..].first_chunk().unwrap();
        let depth: &[u8; W] = src.depth[src.left..].first_chunk().unwrap();
        for x in 0..W {
            let d = depth[x] & !hidden[x];
            let front = if d > self.depth[x] { 0xFF } else { 0 };
            let kind = if color[x] < OBJ_MATH { low } else { high };
            self.color[x] = (color[x] & front) | (self.color[x] & !front);
            self.kind[x] = (kind & front) | (self.kind[x] & !front);
            self.depth[x] = self.depth[x].max(d);
        }
    }

    /// The pixels' colours. `direct` has the tile palettes of BG1's pixels
    /// when they are colours themselves.
    fn colors(&self, cgram: &[u16; 256], direct: Option<&[u8; W]>) -> [u16; W] {
        let mut out = [cgram[0]; W];
        let blocks = self.color.as_chunks::<8>().0;
        for (out, color) in out.as_chunks_mut::<8>().0.iter_mut().zip(blocks) {
            // Much of the sub screen is often empty.
            if u64::from_le_bytes(*color) != 0 {
                *out = color.map(|c| cgram[c as usize]);
            }
        }
        if let Some(palette) = direct {
            for x in 0..W {
                if self.kind[x] & DIRECT != 0 {
                    out[x] = direct_color(self.color[x] as u32, palette[x] as u32);
                }
            }
        }
        out
    }
}

/// The registers lines are drawn from.
#[derive(Clone, Copy)]
struct Regs {
    brightness: u8,

    obj_size: u8,
    /// Word address of the sprite graphics.
    obj_base: u16,
    /// Words from there to the second name table.
    obj_gap: u16,
    /// The OAM address in bytes.
    oam_addr: u16,
    /// Sprite priority rotation: the sprite at the OAM address is drawn first.
    oam_rotate: bool,

    mode: u8,
    /// Mode 1: BG3's high-priority tiles are in front of everything.
    bg3_priority: bool,
    bg: [Bg; 4],
    /// Mosaic block size, 1 to 16.
    mosaic_size: u8,

    /// M7A, M7B, M7C, M7D, M7X, M7Y.
    m7: [i16; 6],
    m7_hofs: u16,
    m7_vofs: u16,
    m7_hflip: bool,
    m7_vflip: bool,
    /// What is outside the mode 7 map: 0 and 1 wrap, 2 transparent, 3 tile 0.
    m7_over: u8,

    /// Window settings per layer (backgrounds, sprites, colour): bit 0
    /// inverts window 1, bit 1 enables it, bits 2 and 3 the same for window 2.
    win_sel: [u8; 6],
    /// How two enabled windows combine: 0 or, 1 and, 2 xor, 3 xnor.
    win_logic: [u8; 6],
    win_left: [u8; 2],
    win_right: [u8; 2],
    /// Layers on the main and sub screens, and where windows apply to them.
    tm: u8,
    ts: u8,
    tmw: u8,
    tsw: u8,
    cgwsel: u8,
    cgadsub: u8,
    /// COLDATA's fixed colour.
    fixed: u16,
    setini: u8,
}

/// The sprite memory.
#[derive(Clone)]
struct Sprites {
    oam: [u8; 544],
    /// The sprites on each row, a bit for each.
    rows: [u128; HEIGHT as usize],
}

/// A line to draw, from the registers as they were on it.
struct Line {
    row: usize,
    regs: Regs,
    /// Which of [`Ppu::palettes`] and [`Ppu::sprite_lists`] it is drawn
    /// from: past their ends, what is there now.
    palette: usize,
    sprites: usize,
}

/// What a line is drawn from.
struct Scene<'a> {
    /// A copy: the compiler knows that drawing doesn't change it.
    regs: Regs,
    vram: &'a [u16; VRAM_MASK + 1],
    cgram: &'a [u16; 256],
    sprites: &'a Sprites,
}

/// How many lines a job draws: few enough that threads which start late
/// leave little to wait for.
const JOB_LINES: usize = 8;

/// What drawing the sprites on a line came to.
struct Drawn {
    /// Whether there were any.
    any: bool,
    /// There were more than the chip can show: 32 sprites, or 34 of their
    /// 8-pixel tiles.
    range_over: bool,
    time_over: bool,
}

pub struct Ppu {
    /// RGBA8888, WIDTH x HEIGHT, rows top to bottom, without lines that
    /// still wait ([`Ppu::flush`]).
    pub frame: Vec<u8>,
    /// Set by the machine for PAL consoles (STAT78 bit 4).
    pub pal: bool,
    vram: Box<[u16; VRAM_MASK + 1]>,
    cgram: [u16; 256],
    sprites: Box<Sprites>,
    /// The sprite memory or sizes changed since [`Sprites::rows`] was
    /// worked out.
    sprites_moved: bool,

    /// Whether lines wait, in `lines`, to be drawn many at once. With one
    /// thread that gains nothing, so each is drawn when it comes.
    batch: bool,
    lines: Vec<Line>,
    /// The palettes and sprites that waiting lines are drawn from, where
    /// those changed after them.
    palettes: Vec<[u16; 256]>,
    sprite_lists: Vec<Sprites>,

    regs: Regs,
    forced_blank: bool,

    /// The OAM address as written (in words), reloaded at vertical blank.
    oam_reload: u16,
    oam_latch: u8,

    /// The scroll registers' shared write latches.
    bgofs_latch: u8,
    bgofs_latch_h: u8,

    /// VMAIN: the address steps after the high byte is accessed, not the low.
    vram_step_high: bool,
    vram_step: u16,
    vram_remap: u8,
    vram_addr: u16,
    /// The word VMDATAREAD returns: read ahead of the address.
    vram_buf: u16,

    /// The mode 7 registers' shared write latch.
    m7_latch: u8,

    cg_addr: u8,
    cg_latch: u8,
    cg_high: bool,

    ophct: u16,
    opvct: u16,
    ophct_high: bool,
    opvct_high: bool,
    /// STAT78: the counters were latched since it was last read.
    latched: bool,
    field: bool,
    range_over: bool,
    time_over: bool,
    /// What each chip last drove on its data bus: bits a register does not
    /// drive read back from it.
    ppu1_bus: u8,
    ppu2_bus: u8,
}

impl Default for Ppu {
    fn default() -> Self {
        Self::new()
    }
}

impl Ppu {
    /// Video memory, the palette and the sprites.
    pub fn memory(&self) -> (&[u16], &[u16], &[u8]) {
        (&self.vram[..], &self.cgram, &self.sprites.oam)
    }

    pub fn new() -> Self {
        let mut frame = vec![0; W * HEIGHT as usize * 4];
        for px in frame.as_chunks_mut::<4>().0 {
            px[3] = 0xFF;
        }
        Ppu {
            frame,
            pal: false,
            vram: vec![0; VRAM_MASK + 1].try_into().unwrap(),
            cgram: [0; 256],
            sprites: Box::new(Sprites {
                oam: [0; 544],
                rows: [0; HEIGHT as usize],
            }),
            sprites_moved: true,
            batch: false,
            lines: Vec::new(),
            palettes: Vec::new(),
            sprite_lists: Vec::new(),
            regs: Regs {
                brightness: 0,
                obj_size: 0,
                obj_base: 0,
                obj_gap: 0x1000,
                oam_addr: 0,
                oam_rotate: false,
                mode: 0,
                bg3_priority: false,
                bg: [Bg::default(); 4],
                mosaic_size: 1,
                m7: [0; 6],
                m7_hofs: 0,
                m7_vofs: 0,
                m7_hflip: false,
                m7_vflip: false,
                m7_over: 0,
                win_sel: [0; 6],
                win_logic: [0; 6],
                win_left: [0; 2],
                win_right: [0; 2],
                tm: 0,
                ts: 0,
                tmw: 0,
                tsw: 0,
                cgwsel: 0,
                cgadsub: 0,
                fixed: 0,
                setini: 0,
            },
            forced_blank: true,
            oam_reload: 0,
            oam_latch: 0,
            bgofs_latch: 0,
            bgofs_latch_h: 0,
            vram_step_high: false,
            vram_step: 1,
            vram_remap: 0,
            vram_addr: 0,
            vram_buf: 0,
            m7_latch: 0,
            cg_addr: 0,
            cg_latch: 0,
            cg_high: false,
            ophct: 0,
            opvct: 0,
            ophct_high: false,
            opvct_high: false,
            latched: false,
            field: false,
            range_over: false,
            time_over: false,
            ppu1_bus: 0,
            ppu2_bus: 0,
        }
    }

    /// $2133 bit 2: 239-line mode (vertical blank starts at line 240, not
    /// 225). The frame stays 224 rows; rows beyond are not drawn.
    pub fn overscan(&self) -> bool {
        self.regs.setini & 0x04 != 0
    }

    /// Video RAM, as its 32 KiB words (for tools and tests that look at
    /// what a game drew).
    pub fn vram(&self) -> &[u16] {
        &self.vram[..]
    }

    /// Latch the H/V counters (a $2137 read, or the $4201 latch line): dot
    /// 0..339 and scanline.
    pub fn latch(&mut self, h: u16, v: u16) {
        self.ophct = h;
        self.opvct = v;
        self.latched = true;
    }

    /// Start of a frame (scanline 0): clears the sprite range and time over
    /// flags and toggles the interlace field.
    pub fn frame_start(&mut self) {
        self.flush();
        self.batch = hoist_core::jobs::threads() > 1;
        self.range_over = false;
        self.time_over = false;
        self.field = !self.field;
    }

    /// Start of vertical blank: reloads the OAM address unless the screen is
    /// forced blank.
    pub fn vblank_start(&mut self) {
        if !self.forced_blank {
            self.regs.oam_addr = self.oam_reload << 1;
        }
    }

    /// The VRAM word the address register points at, after VMAIN's remapping.
    fn vram_index(&self) -> usize {
        let a = self.vram_addr;
        let a = match self.vram_remap {
            0 => a,
            1 => (a & 0xFF00) | ((a & 0x001F) << 3) | ((a >> 5) & 7),
            2 => (a & 0xFE00) | ((a & 0x003F) << 3) | ((a >> 6) & 7),
            _ => (a & 0xFC00) | ((a & 0x007F) << 3) | ((a >> 7) & 7),
        };
        a as usize & VRAM_MASK
    }

    fn step_vram(&mut self) {
        self.vram_addr = self.vram_addr.wrapping_add(self.vram_step);
    }

    /// Where OAMDATA reads and writes: the high table repeats above its 32 bytes.
    fn oam_index(&self) -> usize {
        let a = self.regs.oam_addr as usize;
        if a >= 0x200 { 0x200 | (a & 0x1F) } else { a }
    }

    fn step_oam(&mut self) {
        self.regs.oam_addr = (self.regs.oam_addr + 1) & 0x3FF;
    }

    /// The CPU writes $2100-$2133 (`reg` is the low byte, 0x00..=0x33).
    pub fn write(&mut self, reg: u8, v: u8) {
        let w = v as u16;
        match reg {
            0x00 => {
                self.forced_blank = v & 0x80 != 0;
                self.regs.brightness = v & 0x0F;
            }
            0x01 => {
                self.move_sprites();
                self.regs.obj_size = v >> 5;
                self.regs.obj_base = (w & 7) << 13;
                self.regs.obj_gap = (((w >> 3) & 3) + 1) << 12;
            }
            0x02 => {
                self.oam_reload = (self.oam_reload & 0x100) | w;
                self.regs.oam_addr = self.oam_reload << 1;
            }
            0x03 => {
                self.oam_reload = (self.oam_reload & 0xFF) | ((w & 1) << 8);
                self.regs.oam_rotate = v & 0x80 != 0;
                self.regs.oam_addr = self.oam_reload << 1;
            }
            0x04 => {
                // The low table is written a word at a time, on the second byte.
                let a = self.oam_index();
                if a & 1 == 0 {
                    self.oam_latch = v;
                }
                self.move_sprites();
                if a >= 0x200 {
                    self.sprites.oam[a] = v;
                } else if a & 1 == 1 {
                    self.sprites.oam[a - 1] = self.oam_latch;
                    self.sprites.oam[a] = v;
                }
                self.step_oam();
            }
            0x05 => {
                self.regs.mode = v & 7;
                self.regs.bg3_priority = v & 0x08 != 0;
                for (i, bg) in self.regs.bg.iter_mut().enumerate() {
                    bg.big = v & (0x10 << i) != 0;
                }
            }
            0x06 => {
                self.regs.mosaic_size = (v >> 4) + 1;
                for (i, bg) in self.regs.bg.iter_mut().enumerate() {
                    bg.mosaic = v & (1 << i) != 0;
                }
            }
            0x07..=0x0A => {
                let bg = &mut self.regs.bg[(reg - 0x07) as usize];
                bg.map_base = (w & 0xFC) << 8;
                bg.map_wide = v & 1 != 0;
                bg.map_tall = v & 2 != 0;
            }
            0x0B | 0x0C => {
                let i = (reg - 0x0B) as usize * 2;
                self.regs.bg[i].char_base = (w & 0x0F) << 12;
                self.regs.bg[i + 1].char_base = (w >> 4) << 12;
            }
            0x0D..=0x14 => {
                let i = (reg - 0x0D) as usize;
                // BG1's scroll registers are also mode 7's, with their own latch.
                if i < 2 {
                    let m7 = (w << 8) | self.m7_latch as u16;
                    self.m7_latch = v;
                    if i == 0 {
                        self.regs.m7_hofs = m7;
                    } else {
                        self.regs.m7_vofs = m7;
                    }
                }
                let bg = &mut self.regs.bg[i >> 1];
                if i & 1 == 0 {
                    let low = (self.bgofs_latch & !7) | (self.bgofs_latch_h & 7);
                    bg.hofs = ((w << 8) | low as u16) & 0x3FF;
                    self.bgofs_latch_h = v;
                } else {
                    bg.vofs = ((w << 8) | self.bgofs_latch as u16) & 0x3FF;
                }
                self.bgofs_latch = v;
            }
            0x15 => {
                self.vram_step_high = v & 0x80 != 0;
                self.vram_remap = (v >> 2) & 3;
                self.vram_step = [1, 32, 128, 128][v as usize & 3];
            }
            0x16 | 0x17 => {
                self.vram_addr = if reg == 0x16 {
                    (self.vram_addr & 0xFF00) | w
                } else {
                    (self.vram_addr & 0x00FF) | (w << 8)
                };
                self.vram_buf = self.vram[self.vram_index()];
            }
            0x18 => {
                self.flush();
                let a = self.vram_index();
                self.vram[a] = (self.vram[a] & 0xFF00) | w;
                if !self.vram_step_high {
                    self.step_vram();
                }
            }
            0x19 => {
                self.flush();
                let a = self.vram_index();
                self.vram[a] = (self.vram[a] & 0x00FF) | (w << 8);
                if self.vram_step_high {
                    self.step_vram();
                }
            }
            0x1A => {
                self.regs.m7_hflip = v & 1 != 0;
                self.regs.m7_vflip = v & 2 != 0;
                self.regs.m7_over = v >> 6;
            }
            0x1B..=0x20 => {
                self.regs.m7[(reg - 0x1B) as usize] = ((w << 8) | self.m7_latch as u16) as i16;
                self.m7_latch = v;
            }
            0x21 => {
                self.cg_addr = v;
                self.cg_high = false;
            }
            0x22 => {
                if self.cg_high {
                    self.keep_palette();
                    self.cgram[self.cg_addr as usize] = ((w & 0x7F) << 8) | self.cg_latch as u16;
                    self.cg_addr = self.cg_addr.wrapping_add(1);
                } else {
                    self.cg_latch = v;
                }
                self.cg_high = !self.cg_high;
            }
            0x23..=0x25 => {
                let i = (reg - 0x23) as usize * 2;
                self.regs.win_sel[i] = v & 0x0F;
                self.regs.win_sel[i + 1] = v >> 4;
            }
            0x26 => self.regs.win_left[0] = v,
            0x27 => self.regs.win_right[0] = v,
            0x28 => self.regs.win_left[1] = v,
            0x29 => self.regs.win_right[1] = v,
            0x2A => {
                for (i, logic) in self.regs.win_logic[..4].iter_mut().enumerate() {
                    *logic = (v >> (i * 2)) & 3;
                }
            }
            0x2B => {
                self.regs.win_logic[OBJ] = v & 3;
                self.regs.win_logic[COLOR] = (v >> 2) & 3;
            }
            0x2C => self.regs.tm = v & 0x1F,
            0x2D => self.regs.ts = v & 0x1F,
            0x2E => self.regs.tmw = v & 0x1F,
            0x2F => self.regs.tsw = v & 0x1F,
            0x30 => self.regs.cgwsel = v,
            0x31 => self.regs.cgadsub = v,
            0x32 => {
                // Each of bits 5-7 picks a channel the intensity is written to.
                for (bit, shift) in [(0x20, 0), (0x40, 5), (0x80, 10)] {
                    if v & bit != 0 {
                        self.regs.fixed = (self.regs.fixed & !(31 << shift)) | ((w & 31) << shift);
                    }
                }
            }
            0x33 => self.regs.setini = v,
            _ => {}
        }
    }

    /// The CPU reads $2134-$213F (`reg` 0x34..=0x3F). `None` is open bus:
    /// the register is write-only, or is $2137, where the machine calls
    /// [`Ppu::latch`] instead.
    pub fn read(&mut self, reg: u8) -> Option<u8> {
        let v = match reg {
            0x34..=0x36 => {
                // M7A times the byte last written to M7B, both signed.
                let product = self.regs.m7[0] as i32 * ((self.regs.m7[1] >> 8) as i8) as i32;
                (product >> (8 * (reg - 0x34))) as u8
            }
            0x38 => {
                let v = self.sprites.oam[self.oam_index()];
                self.step_oam();
                v
            }
            0x39 | 0x3A => {
                let high = reg == 0x3A;
                let v = if high {
                    (self.vram_buf >> 8) as u8
                } else {
                    self.vram_buf as u8
                };
                if high == self.vram_step_high {
                    self.vram_buf = self.vram[self.vram_index()];
                    self.step_vram();
                }
                v
            }
            0x3B => {
                let c = self.cgram[self.cg_addr as usize];
                let v = if self.cg_high {
                    self.cg_addr = self.cg_addr.wrapping_add(1);
                    ((c >> 8) as u8 & 0x7F) | (self.ppu2_bus & 0x80)
                } else {
                    c as u8
                };
                self.cg_high = !self.cg_high;
                v
            }
            0x3C => {
                let v = counter_byte(self.ophct, self.ophct_high, self.ppu2_bus);
                self.ophct_high = !self.ophct_high;
                v
            }
            0x3D => {
                let v = counter_byte(self.opvct, self.opvct_high, self.ppu2_bus);
                self.opvct_high = !self.opvct_high;
                v
            }
            0x3E => {
                self.flush();
                (self.time_over as u8) << 7
                    | (self.range_over as u8) << 6
                    | (self.ppu1_bus & 0x10)
                    | 1
            }
            0x3F => {
                let v = (self.field as u8) << 7
                    | (self.latched as u8) << 6
                    | (self.ppu2_bus & 0x20)
                    | (self.pal as u8) << 4
                    | 3;
                self.latched = false;
                self.ophct_high = false;
                self.opvct_high = false;
                v
            }
            _ => return None,
        };
        if matches!(reg, 0x3B..=0x3D | 0x3F) {
            self.ppu2_bus = v;
        } else {
            self.ppu1_bus = v;
        }
        Some(v)
    }

    /// The palette is about to change: keep it for the lines that wait.
    fn keep_palette(&mut self) {
        let palettes = self.palettes.len();
        if self.lines.last().is_some_and(|l| l.palette == palettes) {
            self.palettes.push(self.cgram);
        }
    }

    /// The sprite memory or sizes are about to change: keep them likewise.
    fn move_sprites(&mut self) {
        let lists = self.sprite_lists.len();
        if !self.sprites_moved && self.lines.last().is_some_and(|l| l.sprites == lists) {
            self.sprite_lists.push(Sprites::clone(&self.sprites));
        }
        self.sprites_moved = true;
    }

    /// Draw screen row `row` (0..224; hardware scanline `row + 1`) from the
    /// registers, VRAM, OAM and CGRAM as they are now: at once, or with
    /// others by the next [`Ppu::flush`].
    pub fn render_line(&mut self, row: usize) {
        if row >= HEIGHT as usize {
            return;
        }
        if self.lines.last().is_some_and(|l| l.row >= row) {
            self.flush();
        }
        let out = &mut self.frame.as_chunks_mut::<{ W * 4 }>().0[row];
        if self.forced_blank {
            for px in out.as_chunks_mut::<4>().0 {
                *px = [0, 0, 0, 0xFF];
            }
            return;
        }
        if std::mem::take(&mut self.sprites_moved) {
            self.sprites.place(self.regs.obj_size);
        }
        if self.batch {
            self.lines.push(Line {
                row,
                regs: self.regs,
                palette: self.palettes.len(),
                sprites: self.sprite_lists.len(),
            });
            return;
        }
        let scene = Scene {
            regs: self.regs,
            vram: &self.vram,
            cgram: &self.cgram,
            sprites: &self.sprites,
        };
        let (range_over, time_over) = scene.draw(row, out);
        self.range_over |= range_over;
        self.time_over |= time_over;
    }

    /// Draw the lines that wait. Needed before VRAM changes, of which they
    /// have no copy, and before anything drawing sets is read: the frame and
    /// the sprite overflow flags.
    #[inline]
    pub fn flush(&mut self) {
        // Asked at every write to VRAM.
        if !self.lines.is_empty() {
            self.draw_lines();
        }
    }

    #[inline(never)]
    fn draw_lines(&mut self) {
        // Each job's lines, and the rows of the frame from its first to its last.
        let mut jobs = Vec::with_capacity(self.lines.len().div_ceil(JOB_LINES));
        let (mut rows, mut top) = (&mut self.frame.as_chunks_mut::<{ W * 4 }>().0[..], 0);
        for lines in self.lines.chunks(JOB_LINES) {
            let end = lines[lines.len() - 1].row + 1;
            let (mine, rest) = rows.split_at_mut(end - top);
            jobs.push(Mutex::new((lines, &mut mine[lines[0].row - top..])));
            (rows, top) = (rest, end);
        }
        let range_over = AtomicBool::new(false);
        let time_over = AtomicBool::new(false);
        hoist_core::jobs::run(jobs.len(), &|j| {
            let (lines, rows) = &mut *jobs[j].lock().unwrap_or_else(|e| e.into_inner());
            for line in *lines {
                let scene = Scene {
                    regs: line.regs,
                    vram: &self.vram,
                    cgram: self.palettes.get(line.palette).unwrap_or(&self.cgram),
                    sprites: self.sprite_lists.get(line.sprites).unwrap_or(&self.sprites),
                };
                let over = scene.draw(line.row, &mut rows[line.row - lines[0].row]);
                range_over.fetch_or(over.0, Ordering::Relaxed);
                time_over.fetch_or(over.1, Ordering::Relaxed);
            }
        });
        drop(jobs);
        self.range_over |= range_over.into_inner();
        self.time_over |= time_over.into_inner();
        self.lines.clear();
        self.palettes.clear();
        self.sprite_lists.clear();
    }
}

impl Sprites {
    /// Sprite `s`'s X (9 bits), Y, width and height in pixels, with the
    /// sizes at OBSEL setting `sizes`.
    fn sprite(&self, s: usize, sizes: u8) -> (u32, u32, u32, u32) {
        let high = self.oam[0x200 + (s >> 2)] >> ((s & 3) * 2);
        let (w, h) = OBJ_SIZES[sizes as usize][(high >> 1) as usize & 1];
        let x = self.oam[s * 4] as u32 | (high as u32 & 1) << 8;
        (x, self.oam[s * 4 + 1] as u32, w, h)
    }

    /// Work out which sprites are on each row.
    fn place(&mut self, sizes: u8) {
        self.rows.fill(0);
        for s in 0..128 {
            let (x, y, w, h) = self.sprite(s, sizes);
            if x > 256 && x + w - 1 < 512 {
                continue;
            }
            for line in y..y + h {
                if let Some(row) = self.rows.get_mut(line as usize & 0xFF) {
                    *row |= 1 << s;
                }
            }
        }
    }
}

impl Scene<'_> {
    /// Draw screen row `row`. Returns whether there are more sprites on it
    /// than the chip can show, and more of their tiles.
    fn draw(&self, row: usize, out: &mut [u8; W * 4]) -> (bool, bool) {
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

        let math = |l: usize| {
            if self.regs.cgadsub & (1 << l) != 0 {
                MATH
            } else {
                0
            }
        };
        let direct = self.regs.cgwsel & 1 != 0 && matches!(self.regs.mode, 3 | 4 | 7);
        let mut main = Screen::new(math(BACKDROP));
        let mut sub = Screen::new(0);
        // Each layer is drawn, then painted on the screens it is on.
        let mut layer = Layer::new();
        let mut window = NOWHERE;
        let mut sub_empty = true;
        let mut paint = |l: usize, layer: &Layer| {
            let bit = 1 << l;
            let windowed =
                (self.regs.tmw | self.regs.tsw) & bit != 0 && self.window(l, &mut window);
            let hidden = |on: u8| match windowed && on & bit != 0 {
                true => &window,
                false => &NOWHERE,
            };
            let kind = match l {
                // Colour math never applies to sprite palettes 0 to 3.
                OBJ => [0, math(OBJ)],
                0 if direct => [DIRECT | math(0); 2],
                _ => [math(l); 2],
            };
            if self.regs.tm & bit != 0 {
                main.paint(layer, kind, hidden(self.regs.tmw));
            }
            if need_sub && self.regs.ts & bit != 0 {
                sub.paint(layer, kind, hidden(self.regs.tsw));
                sub_empty = false;
            }
        };
        let y = row as u32 + 1;
        // The tile palettes of BG1's pixels, for direct colour.
        let mut palettes = [0; W];
        if self.regs.mode == 7 {
            let pixels = if shown & 0x03 != 0 {
                self.mode7_pixels(y)
            } else {
                [0; W]
            };
            for (l, depths) in depths[..2].iter().enumerate() {
                if shown & (1 << l) != 0 {
                    self.draw_mode7(l, &pixels, depths, &mut layer);
                    paint(l, &layer);
                }
            }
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
                // One copy of the code per bit depth, so each decodes only
                // its planes, and per kind of mode, as most are plain.
                let depths = &depths[l];
                let drawn = match (bpp, matches!(self.regs.mode, 0 | 1 | 3)) {
                    (2, true) => self.draw_bg::<2, true>(l, y, depths, &mut layer),
                    (2, false) => self.draw_bg::<2, false>(l, y, depths, &mut layer),
                    (4, true) => self.draw_bg::<4, true>(l, y, depths, &mut layer),
                    (4, false) => self.draw_bg::<4, false>(l, y, depths, &mut layer),
                    (_, true) => self.draw_bg::<8, true>(l, y, depths, &mut layer),
                    (_, false) => self.draw_bg::<8, false>(l, y, depths, &mut layer),
                };
                if l == 0 && direct {
                    palettes = *layer.palette[layer.left..].first_chunk().unwrap();
                }
                if drawn {
                    paint(l, &layer);
                }
            }
        }
        let mut over = (false, false);
        if shown & (1 << OBJ) != 0 {
            let drawn = self.draw_sprites(row, &depths[OBJ], &mut layer);
            if drawn.any {
                paint(OBJ, &layer);
            }
            over = (drawn.range_over, drawn.time_over);
        }

        let direct = direct.then_some(&palettes);
        let mut colors = main.colors(self.cgram, direct);
        let sub = (!sub_empty).then_some(&sub);
        self.color_math(&main, &mut colors, sub, direct);
        shade(&colors, self.regs.brightness, out);
        over
    }

    /// Clip the main screen's `colors` to black and add or subtract the sub
    /// screen or the fixed colour, where the registers say to.
    #[inline(never)]
    fn color_math(
        &self,
        main: &Screen,
        colors: &mut [u16; W],
        sub: Option<&Screen>,
        direct: Option<&[u8; W]>,
    ) {
        let (clip_mode, prevent_mode) = (self.regs.cgwsel >> 6, (self.regs.cgwsel >> 4) & 3);
        let add_sub = self.regs.cgwsel & 0x02 != 0;
        let (subtract, halve) = (self.regs.cgadsub & 0x80 != 0, self.regs.cgadsub & 0x40 != 0);
        // Where the sub screen is empty it shows the fixed colour, and the
        // result is not halved.
        let halve = halve && (!add_sub || sub.is_some());
        // Many games leave on math that changes nothing.
        let no_math = self.regs.cgadsub & 0x3F == 0
            || prevent_mode == 3
            || (sub.is_none() && self.regs.fixed == 0 && !halve);
        if no_math && clip_mode == 0 {
            return;
        }
        // The colour window matters when it picks where to clip or prevent math.
        let mut window = NOWHERE;
        if matches!(clip_mode, 1 | 2) || matches!(prevent_mode, 1 | 2) {
            self.window(COLOR, &mut window);
        }
        let clip = region(clip_mode, &window);
        for x in 0..W {
            colors[x] = if clip[x] != 0 { 0 } else { colors[x] };
        }
        if no_math {
            return;
        }
        let prevent = region(prevent_mode, &window);
        // What is added, and where the result is not halved: also where the
        // main screen was clipped.
        let (mut other, mut whole) = ([self.regs.fixed; W], clip);
        if let Some(sub) = sub {
            let mut cgram = *self.cgram;
            cgram[0] = self.regs.fixed;
            other = sub.colors(&cgram, direct);
            for x in 0..W {
                whole[x] |= if sub.color[x] == 0 { 0xFF } else { 0 };
            }
        }
        for x in 0..W {
            let halve = halve & (whole[x] == 0);
            let mixed = if subtract {
                blend::<true>(colors[x], other[x], halve)
            } else {
                blend::<false>(colors[x], other[x], halve)
            };
            let on = (main.kind[x] & MATH != 0) & (prevent[x] == 0);
            colors[x] = if on { mixed } else { colors[x] };
        }
    }

    /// Work out where layer `l`'s windows cover the line. Returns whether
    /// it has any; `out` is left alone if not.
    fn window(&self, l: usize, out: &mut Mask) -> bool {
        let sel = self.regs.win_sel[l];
        let one = |n: usize, out: &mut Mask| {
            let invert = if sel & (1 << (n * 2)) != 0 { 0xFF } else { 0 };
            out.fill(invert);
            let (left, right) = (
                self.regs.win_left[n] as usize,
                self.regs.win_right[n] as usize,
            );
            if left <= right {
                out[left..=right].fill(!invert);
            }
        };
        match (sel & 0b0010 != 0, sel & 0b1000 != 0) {
            (false, false) => return false,
            (true, false) => one(0, out),
            (false, true) => one(1, out),
            (true, true) => {
                let mut other = NOWHERE;
                one(0, out);
                one(1, &mut other);
                let logic = self.regs.win_logic[l];
                for (a, b) in out.iter_mut().zip(other) {
                    *a = match logic {
                        0 => *a | b,
                        1 => *a & b,
                        2 => *a ^ b,
                        _ => !(*a ^ b),
                    };
                }
            }
        }
        true
    }

    /// The tilemap entry of background `l` at pixel (`px`, `py`) of its plane.
    fn map_entry(&self, l: usize, px: u32, py: u32) -> u16 {
        // Modes 5 and 6 always use 16-pixel-wide tiles.
        let wide = self.regs.bg[l].big || self.regs.mode >= 5;
        self.vram[self.regs.bg[l].map_at(wide, px, self.regs.bg[l].map_row(py))]
    }

    /// Where offset-per-tile moves column `x` (in pixels, past the first)
    /// of background `l`: its position in the plane, each way it does.
    fn tile_offset(&self, l: usize, x: u32, y: u32) -> (Option<u32>, Option<u32>) {
        // BG3's tilemap holds the scroll values.
        let bg3 = &self.regs.bg[2];
        let lx = (x - 8) + (bg3.hofs as u32 & !7);
        let entry = |row: u32| {
            let v = self.map_entry(2, lx, bg3.vofs as u32 + row) as u32;
            (v & (0x2000 << l) != 0).then_some(v)
        };
        let across = |h: u32| x + (h & !7);
        let down = |v: u32| y + v;
        let h = entry(0);
        if self.regs.mode != 4 {
            return (h.map(across), entry(8).map(down));
        }
        // One entry, which says whether it is horizontal or vertical.
        match h {
            Some(v) if v & 0x8000 != 0 => (None, Some(down(v))),
            h => (h.map(across), None),
        }
    }

    /// Draw background `l` of modes 0 to 6 on scanline `y`, `BPP` bits deep.
    /// `PLAIN` is for the modes without hi-res and offset-per-tile. Returns
    /// whether there is anything of it.
    fn draw_bg<const BPP: u32, const PLAIN: bool>(
        &self,
        l: usize,
        y: u32,
        depths: &Depths,
        out: &mut Layer,
    ) -> bool {
        let bg = &self.regs.bg[l];
        let mosaic = self.regs.mosaic_size as u32;
        let y = if bg.mosaic { y - (y - 1) % mosaic } else { y };
        // Modes 5 and 6 are 512 pixels wide: every other one is drawn.
        let hires = !PLAIN && self.regs.mode >= 5;
        let width = if hires { 4 } else { 8 };
        let hscroll = (bg.hofs as u32) << (hires as u32);
        let offset_per_tile = !PLAIN && matches!(self.regs.mode, 2 | 4 | 6) && l < 2;
        let palette_base = if self.regs.mode == 0 {
            l as u32 * 32
        } else {
            0
        };
        let wide = bg.big || hires;
        // The tilemap's row at `py`, and the line within its tiles.
        let last = if bg.big { 15 } else { 7 };
        let row_at = |py: u32| (bg.map_row(py), py & last);
        let row = row_at(y + bg.vofs as u32);

        let mut any = 0;
        // The last tile drawn: its tilemap entry, pixels and depths.
        let mut drawn = (!0, 0, 0);
        out.left = (hscroll & 7) as usize * width / 8;
        for column in 0..(out.left + W).div_ceil(width) {
            // The 8 pixels of one tile column.
            let x = column as u32 * 8;
            let (mut px, mut row) = (x + (hscroll & !7), row);
            if offset_per_tile && column > 0 {
                let (h, v) = self.tile_offset(l, x, y);
                px = h.unwrap_or(px);
                row = v.map_or(row, row_at);
            }
            let (map_row, line) = row;
            let entry = self.vram[bg.map_at(wide, px, map_row)] as u32;
            // In hi-res, the next column goes over the second half.
            let at = column * width;
            // Backgrounds repeat tiles side by side. The entry is all that
            // changes along the line here: no offsets, no wide tiles.
            if PLAIN && BPP < 8 && !bg.big && entry == drawn.0 {
                out.color[at..at + 8].copy_from_slice(&u64::to_le_bytes(drawn.1));
                out.depth[at..at + 8].copy_from_slice(&u64::to_le_bytes(drawn.2));
                continue;
            }
            let (hflip, vflip) = (entry & 0x4000 != 0, entry & 0x8000 != 0);
            let line = if vflip { line ^ last } else { line };
            // The right half of a wide tile, or the left of a flipped one.
            let right = wide && (px & 8 != 0) != hflip;
            let tile = (entry + right as u32 + ((line >> 3) << 4)) & 0x3FF;
            let a = (bg.char_base as u32 + tile * BPP * 4 + (line & 7)) as usize;
            let (mut pixels, solid) = match BPP {
                2 => self.tile_row::<1>(a, hflip),
                4 => self.tile_row::<2>(a, hflip),
                _ => self.tile_row::<4>(a, hflip),
            };
            any |= solid;
            let palette = (entry >> 10) & 7;
            let mut depth = solid * depths[1 + (entry >> 13 & 1) as usize] as u64;
            if BPP < 8 {
                pixels |= ONES * (palette_base + (palette << BPP)) as u64;
            }
            if hires {
                pixels = even_bytes(pixels);
                depth = even_bytes(depth);
            }
            drawn = (entry, pixels, depth);
            out.color[at..at + 8].copy_from_slice(&pixels.to_le_bytes());
            out.depth[at..at + 8].copy_from_slice(&depth.to_le_bytes());
            if BPP == 8 {
                out.palette[at..at + 8].fill(palette as u8);
            }
        }
        if bg.mosaic && mosaic > 1 {
            out.mosaic(mosaic as usize);
        }
        any != 0
    }

    /// The eight pixels of one row of a tile, from its `PAIRS` pairs of
    /// bitplanes, the first at `a`: a byte for each, the leftmost first (the
    /// rightmost if `flip`). And 1 in the byte of each that isn't 0.
    #[inline(always)]
    fn tile_row<const PAIRS: usize>(&self, a: usize, flip: bool) -> (u64, u64) {
        let words: [u16; PAIRS] = std::array::from_fn(|n| self.vram[(a + n * 8) & VRAM_MASK]);
        let any = words.iter().fold(0, |any, w| any | w);
        if any == 0 {
            return (0, 0);
        }
        let spread = &SPREAD[flip as usize];
        let mut pixels = 0;
        for (n, w) in words.iter().enumerate() {
            let [low, high] = w.to_le_bytes().map(|b| spread[b as usize]);
            pixels |= (low | high << 1) << (n * 2);
        }
        (pixels, spread[(any | any >> 8) as usize & 0xFF])
    }

    /// Mode 7's picture on scanline `y`.
    fn mode7_pixels(&self, y: u32) -> [u8; W] {
        let sext13 = |v: u16| ((v as i32) << 19) >> 19;
        let clip = |n: i32| if n & 0x2000 != 0 { n | !1023 } else { n & 1023 };
        let [a, b, c, d] = [0, 1, 2, 3].map(|i| self.regs.m7[i] as i32);
        let (cx, cy) = (
            sext13(self.regs.m7[4] as u16),
            sext13(self.regs.m7[5] as u16),
        );
        let (h, v) = (sext13(self.regs.m7_hofs), sext13(self.regs.m7_vofs));
        let y = if self.regs.bg[0].mosaic {
            y - (y - 1) % self.regs.mosaic_size as u32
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
        std::array::from_fn(|x| {
            let sx = if self.regs.m7_hflip {
                255 - x as i32
            } else {
                x as i32
            };
            let px = (origin_x + a * sx) >> 8;
            let py = (origin_y + c * sx) >> 8;
            let outside = (px | py) & !1023 != 0;
            if outside && self.regs.m7_over == 2 {
                return 0;
            }
            let tile = if outside && self.regs.m7_over == 3 {
                0
            } else {
                let at = ((py >> 3) & 127) << 7 | ((px >> 3) & 127);
                self.vram[at as usize] as usize & 0xFF
            };
            let at = tile << 6 | (py as usize & 7) << 3 | (px as usize & 7);
            (self.vram[at] >> 8) as u8
        })
    }

    /// Draw mode 7's `pixels` as BG1, or with EXTBG as BG2, where bit 7 of
    /// each is its priority.
    fn draw_mode7(&self, l: usize, pixels: &[u8; W], depths: &Depths, out: &mut Layer) {
        out.left = 0;
        let (colors, high) = if l == 0 { (0xFF, 0) } else { (0x7F, 0x80) };
        for x in 0..W {
            let color = pixels[x] & colors;
            let depth = depths[if pixels[x] & high != 0 { 2 } else { 1 }];
            out.color[x] = color;
            out.depth[x] = if color != 0 { depth } else { 0 };
        }
        if self.regs.bg[l].mosaic && self.regs.mosaic_size > 1 {
            out.mosaic(self.regs.mosaic_size as usize);
        }
    }

    /// Draw the sprites on screen row `row`.
    fn draw_sprites(&self, row: usize, depths: &Depths, out: &mut Layer) -> Drawn {
        let first = if self.regs.oam_rotate {
            (self.regs.oam_addr as usize >> 2) & 127
        } else {
            0
        };
        // From the first on, a bit for each on this row.
        let mut on_row = self.sprites.rows[row].rotate_right(first as u32);
        let mut drawn = Drawn {
            any: on_row != 0,
            range_over: on_row.count_ones() > 32,
            time_over: false,
        };
        if !drawn.any {
            return drawn;
        }
        // Sprites hang over the left edge by up to 7 pixels.
        out.left = 8;
        out.depth.fill(0);
        let mut found = [0usize; 32];
        let mut count = 0;
        while on_row != 0 && count < found.len() {
            found[count] = (first + on_row.trailing_zeros() as usize) & 127;
            on_row &= on_row - 1;
            count += 1;
        }
        // Tiles are fetched from the last sprite found to the first, so the
        // first sprite's are drawn last, on top, and are the ones dropped
        // when there are too many.
        let mut tiles = 0;
        'sprites: for &s in found[..count].iter().rev() {
            let (x, y, w, _) = self.sprites.sprite(s, self.regs.obj_size);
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
            let palette = 128 + ((attr as u64 >> 1) & 7) * 16;
            let depth = depths[1 + (attr as usize >> 4 & 3)];
            for t in 0..w / 8 {
                let sx = (x + t * 8) & 511;
                if sx >= 256 && sx + 7 < 512 {
                    continue;
                }
                if tiles == 34 {
                    drawn.time_over = true;
                    break 'sprites;
                }
                tiles += 1;
                // The sprite's tiles are a block of the 16x16 name table.
                let column = if hflip { w / 8 - 1 - t } else { t };
                let tile = (((chr >> 4) + (line >> 3)) & 15) << 4 | ((chr + column) & 15);
                let a = (base + (tile << 4) + (line & 7)) as usize;
                let (pixels, opaque) = self.tile_row::<2>(a, hflip);
                let at = ((sx + 8) & 511) as usize;
                let put = |line: &mut [u8; SPAN], v: u64| {
                    let line: &mut [u8; 8] = line[at..].first_chunk_mut().unwrap();
                    let kept = u64::from_le_bytes(*line) & !(opaque * 0xFF);
                    *line = (kept | v).to_le_bytes();
                };
                put(&mut out.color, pixels | (opaque * palette));
                put(&mut out.depth, opaque * depth as u64);
            }
        }
        drawn
    }
}

/// A one in each of eight bytes: a number times this is that number eight times.
const ONES: u64 = 0x0101_0101_0101_0101;

/// The bits of a byte as eight bytes of 0 or 1: the highest first, and the
/// lowest first, for flipped tiles.
static SPREAD: [[u64; 256]; 2] = {
    let mut table = [[0; 256]; 2];
    let mut n = 0;
    while n < 256 * 8 {
        let (byte, bit) = (n / 8, n % 8);
        let set = (byte >> bit & 1) as u64;
        table[0][byte] |= set << ((7 - bit) * 8);
        table[1][byte] |= set << (bit * 8);
        n += 1;
    }
    table
};

/// Every other byte, from the first, in the low half.
fn even_bytes(v: u64) -> u64 {
    let v = v & 0x00FF_00FF_00FF_00FF;
    let v = (v | v >> 8) & 0x0000_FFFF_0000_FFFF;
    (v | v >> 16) & 0xFFFF_FFFF
}

/// One byte of a latched counter: the low eight bits, then bit 8 (the rest
/// of that byte is not driven).
fn counter_byte(counter: u16, high: bool, bus: u8) -> u8 {
    if high {
        ((counter >> 8) as u8 & 1) | (bus & 0xFE)
    } else {
        counter as u8
    }
}

/// Where one of CGWSEL's two-bit region settings holds: nowhere, outside the
/// colour window, inside it, or everywhere.
fn region(mode: u8, window: &Mask) -> Mask {
    match mode {
        0 => NOWHERE,
        1 => window.map(|w| !w),
        2 => *window,
        _ => [0xFF; W],
    }
}

/// An 8-bit pixel as a colour itself (`BBGGGRRR`), with the tile's palette
/// number giving each channel one more bit.
fn direct_color(pixel: u32, palette: u32) -> u16 {
    let r = ((pixel & 0x07) << 2) | ((palette & 1) << 1);
    let g = ((pixel & 0x38) >> 1) | (palette & 2);
    let b = ((pixel & 0xC0) >> 3) | (palette & 4);
    (r | g << 5 | b << 10) as u16
}

/// Colour math: add `b` to `a` or subtract it, channel by channel, and
/// optionally halve the result. The channels are worked out together: where
/// one carries or borrows, the bit above it isn't what `a ^ b` says.
#[inline(always)]
fn blend<const SUBTRACT: bool>(a: u16, b: u16, halve: bool) -> u16 {
    /// The lowest bit of each channel, and the bit above each.
    const LOWEST: u16 = 0x0421;
    const ABOVE: u16 = 0x8420;
    // A channel's five bits where the bit above it is set.
    let full = |above: u16| above - (above >> 5);
    if SUBTRACT {
        // Each channel borrows from a bit above it, set where it didn't have to.
        let v = a.wrapping_sub(b).wrapping_add(ABOVE);
        let enough = v.wrapping_sub((a ^ b) & ABOVE) & ABOVE;
        let v = v.wrapping_sub(enough) & full(enough);
        if halve { (v & !LOWEST) >> 1 } else { v }
    } else {
        let v = a + b;
        let even = v - ((a ^ b) & LOWEST);
        let over = even & ABOVE;
        if halve {
            even >> 1
        } else {
            (v - over) | full(over)
        }
    }
}

/// Write a line's colours as RGBA, at a brightness of 0 to 15.
#[inline(never)]
fn shade(colors: &[u16; W], brightness: u8, out: &mut [u8; W * 4]) {
    if brightness == 15 {
        write_rgba(colors, out, |v| v);
    } else {
        // A channel's 8 bits times this, over 65536, is it times the
        // brightness over 15, rounded down (a test tries them all).
        let scale = brightness as u32 * 4370;
        write_rgba(colors, out, |v| (v * scale) >> 16);
    }
}

#[inline(always)]
fn write_rgba(colors: &[u16; W], out: &mut [u8; W * 4], level: impl Fn(u32) -> u32) {
    for (px, &c) in out.as_chunks_mut::<4>().0.iter_mut().zip(colors) {
        let channel = |shift: u32| {
            let c = (c as u32 >> shift) & 31;
            level(c << 3 | c >> 2)
        };
        *px = (channel(0) | channel(5) << 8 | channel(10) << 16 | 0xFF00_0000).to_le_bytes();
    }
}

#[cfg(test)]
mod reference;

#[cfg(test)]
mod tests {
    use super::*;

    const RED: u16 = 0x001F;
    const GREEN: u16 = 0x03E0;
    const BLUE: u16 = 0x7C00;

    fn vram(p: &mut Ppu, addr: u16, words: &[u16]) {
        p.write(0x15, 0x80);
        p.write(0x16, addr as u8);
        p.write(0x17, (addr >> 8) as u8);
        for &w in words {
            p.write(0x18, w as u8);
            p.write(0x19, (w >> 8) as u8);
        }
    }

    fn color(p: &mut Ppu, index: u8, c: u16) {
        p.write(0x21, index);
        p.write(0x22, c as u8);
        p.write(0x22, (c >> 8) as u8);
    }

    fn sprite(p: &mut Ppu, n: u16, x: u8, y: u8, tile: u8, attr: u8) {
        p.write(0x02, (n * 2) as u8);
        p.write(0x03, 0);
        for v in [x, y, tile, attr] {
            p.write(0x04, v);
        }
    }

    /// The pixel at (`x`, `row`) as a 15-bit colour (at full brightness).
    fn pixel(p: &Ppu, x: usize, row: usize) -> u16 {
        let px = &p.frame[(row * W + x) * 4..][..4];
        assert_eq!(px[3], 0xFF);
        (px[0] as u16 >> 3) | (px[1] as u16 >> 3) << 5 | (px[2] as u16 >> 3) << 10
    }

    /// A 4 bpp tile whose every pixel is colour `c`.
    fn solid4(c: u16) -> [u16; 16] {
        let plane = |n: u16| if c & (1 << n) != 0 { 0xFF } else { 0 };
        let (lo, hi) = (plane(0) | plane(1) << 8, plane(2) | plane(3) << 8);
        std::array::from_fn(|i| if i < 8 { lo } else { hi })
    }

    /// Mode 1 at full brightness: BG1's tilemap at word $0400 and graphics
    /// at $1000, with tile 1 solid colour 3 of palette 2 (red) on the top
    /// left; sprite graphics at $2000.
    fn mode1() -> Ppu {
        let mut p = Ppu::new();
        p.write(0x00, 0x0F);
        p.write(0x05, 0x01);
        p.write(0x07, 0x04);
        p.write(0x0B, 0x01);
        p.write(0x01, 0x01);
        p.write(0x2C, 0x01);
        vram(&mut p, 0x1000 + 16, &solid4(3));
        vram(&mut p, 0x0400, &[0x0801]);
        color(&mut p, 2 * 16 + 3, RED);
        p
    }

    #[test]
    fn scroll_registers_share_a_latch() {
        let mut p = Ppu::new();
        p.write(0x0D, 0x34);
        p.write(0x0D, 0x01);
        assert_eq!(p.regs.bg[0].hofs, 0x134);
        // The vertical register's low byte is whatever was written last.
        p.write(0x0E, 0x56);
        assert_eq!(p.regs.bg[0].vofs, (0x56 << 8 | 0x01) & 0x3FF);
        p.write(0x0E, 0x02);
        assert_eq!(p.regs.bg[0].vofs, 0x256);
        // Mode 7's scroll is written through the same registers.
        assert_eq!(p.regs.m7_vofs, 0x0256);
    }

    #[test]
    fn cgram_writes_on_the_second_byte() {
        let mut p = Ppu::new();
        p.write(0x21, 5);
        p.write(0x22, 0xFF);
        assert_eq!(p.cgram[5], 0);
        p.write(0x22, 0xFF);
        assert_eq!(p.cgram[5], 0x7FFF);
        p.write(0x21, 5);
        assert_eq!(p.read(0x3B), Some(0xFF));
        assert_eq!(p.read(0x3B).map(|v| v & 0x7F), Some(0x7F));
        assert_eq!(p.cg_addr, 6);
    }

    #[test]
    fn vram_steps_and_reads_ahead() {
        let mut p = Ppu::new();
        vram(&mut p, 0x0100, &[0x1111, 0x2222, 0x3333]);
        assert_eq!(p.vram[0x100..0x103], [0x1111, 0x2222, 0x3333]);
        // Setting the address reads a word ahead; each read returns the
        // buffer and then refills it.
        p.write(0x16, 0x00);
        p.write(0x17, 0x01);
        assert_eq!((p.read(0x39), p.read(0x3A)), (Some(0x11), Some(0x11)));
        assert_eq!((p.read(0x39), p.read(0x3A)), (Some(0x11), Some(0x11)));
        assert_eq!((p.read(0x39), p.read(0x3A)), (Some(0x22), Some(0x22)));
        // Stepping by 32 after the low byte.
        p.write(0x15, 0x01);
        p.write(0x16, 0x00);
        p.write(0x17, 0x02);
        p.write(0x18, 0xAA);
        p.write(0x18, 0xBB);
        assert_eq!((p.vram[0x200], p.vram[0x220]), (0x00AA, 0x00BB));
        // Remapping rotates the low eight bits of the address.
        p.write(0x15, 0x84);
        p.write(0x16, 0x21);
        p.write(0x17, 0x00);
        assert_eq!(p.vram_index(), 0x09);
    }

    #[test]
    fn oam_low_table_writes_in_words() {
        let mut p = Ppu::new();
        p.write(0x02, 0x01);
        p.write(0x03, 0x00);
        p.write(0x04, 0x12);
        assert_eq!(p.sprites.oam[2], 0);
        p.write(0x04, 0x34);
        assert_eq!(p.sprites.oam[2..4], [0x12, 0x34]);
        // The high table is written a byte at a time.
        p.write(0x02, 0x00);
        p.write(0x03, 0x01);
        p.write(0x04, 0x55);
        assert_eq!(p.sprites.oam[0x200], 0x55);
        p.write(0x02, 0x01);
        p.write(0x03, 0x00);
        assert_eq!((p.read(0x38), p.read(0x38)), (Some(0x12), Some(0x34)));
        // Vertical blank reloads the address, unless the screen is blanked.
        p.vblank_start();
        assert_eq!(p.regs.oam_addr, 4);
        p.write(0x00, 0x0F);
        p.vblank_start();
        assert_eq!(p.regs.oam_addr, 2);
    }

    #[test]
    fn multiplies_and_latches_counters() {
        let mut p = Ppu::new();
        // M7A = -2, M7B's last byte = 3.
        p.write(0x1B, 0xFE);
        p.write(0x1B, 0xFF);
        p.write(0x1C, 0x03);
        assert_eq!(
            [p.read(0x34), p.read(0x35), p.read(0x36)],
            [Some(0xFA), Some(0xFF), Some(0xFF)]
        );
        p.pal = true;
        p.latch(0x123, 0x0E0);
        assert_eq!(p.read(0x3C), Some(0x23));
        assert_eq!(p.read(0x3C).map(|v| v & 1), Some(1));
        assert_eq!(p.read(0x3D), Some(0xE0));
        assert_eq!(p.read(0x3F).map(|v| v & 0x5F), Some(0x53));
        assert_eq!(p.read(0x3F).map(|v| v & 0x40), Some(0));
        assert_eq!(p.read(0x37), None);
        assert_eq!(p.read(0x3E).map(|v| v & 0xCF), Some(1));
    }

    #[test]
    fn mode1_tile_and_backdrop() {
        let mut p = mode1();
        color(&mut p, 0, BLUE);
        // Row 0 is scanline 1: the tile's second line.
        p.render_line(0);
        assert_eq!(pixel(&p, 0, 0), RED);
        assert_eq!(pixel(&p, 7, 0), RED);
        assert_eq!(pixel(&p, 8, 0), BLUE);
        // Scrolled 4 pixels left, the tile ends at x = 3.
        p.write(0x0D, 4);
        p.write(0x0D, 0);
        p.render_line(1);
        assert_eq!(pixel(&p, 3, 1), RED);
        assert_eq!(pixel(&p, 4, 1), BLUE);
        // Flipped tiles still cover their eight pixels.
        vram(&mut p, 0x0400, &[0xC801]);
        p.render_line(2);
        assert_eq!((pixel(&p, 0, 2), pixel(&p, 4, 2)), (RED, BLUE));
    }

    #[test]
    fn tiles_decode_bitplanes_and_flip() {
        let mut p = mode1();
        // Tile 2: only its leftmost pixel is set, on every line.
        let mut tile = [0u16; 16];
        tile[..8].fill(0x0080);
        vram(&mut p, 0x1000 + 32, &tile);
        vram(&mut p, 0x0400, &[0x0802, 0x4802]);
        color(&mut p, 2 * 16 + 1, GREEN);
        p.render_line(0);
        assert_eq!((pixel(&p, 0, 0), pixel(&p, 1, 0)), (GREEN, 0));
        // The second tile is flipped: its set pixel is on the right.
        assert_eq!((pixel(&p, 8, 0), pixel(&p, 15, 0)), (0, GREEN));
    }

    #[test]
    fn sprite_priority_against_a_background() {
        let mut p = mode1();
        p.write(0x2C, 0x11);
        vram(&mut p, 0x2000, &solid4(1));
        color(&mut p, 128 + 1, GREEN);
        // Priority 2 is in front of BG1's low-priority tiles.
        sprite(&mut p, 0, 4, 0, 0, 0x20);
        p.render_line(0);
        assert_eq!((pixel(&p, 3, 0), pixel(&p, 4, 0)), (RED, GREEN));
        assert_eq!(pixel(&p, 11, 0), GREEN);
        assert_eq!(pixel(&p, 12, 0), 0);
        // Priority 0 is behind them.
        sprite(&mut p, 0, 4, 0, 0, 0x00);
        p.render_line(0);
        assert_eq!((pixel(&p, 4, 0), pixel(&p, 8, 0)), (RED, GREEN));
        // A high-priority tile covers priority 2 as well.
        sprite(&mut p, 0, 4, 0, 0, 0x20);
        vram(&mut p, 0x0400, &[0x2801]);
        p.render_line(0);
        assert_eq!(pixel(&p, 4, 0), RED);
    }

    #[test]
    fn sprites_wrap_and_overflow() {
        let mut p = mode1();
        p.write(0x2C, 0x10);
        vram(&mut p, 0x2000, &solid4(1));
        color(&mut p, 128 + 1, GREEN);
        // Every sprite starts at Y 0: move all but the tested ones off line 0.
        for n in 0..128 {
            sprite(&mut p, n, 0, 200, 0, 0);
        }
        // X = 508 (9 bits): the sprite's last four pixels are on screen.
        sprite(&mut p, 0, 0xFC, 0, 0, 0);
        p.write(0x02, 0x00);
        p.write(0x03, 0x01);
        p.write(0x04, 0x01);
        p.render_line(0);
        assert_eq!((pixel(&p, 3, 0), pixel(&p, 4, 0)), (GREEN, 0));
        assert_eq!(p.read(0x3E).map(|v| v & 0xC0), Some(0));
        // 33 sprites on one line: only 32 are shown.
        for n in 0..33 {
            sprite(&mut p, n, (n * 7) as u8, 0, 0, 0);
        }
        p.write(0x02, 0x00);
        p.write(0x03, 0x01);
        p.write(0x04, 0x00);
        p.render_line(0);
        assert_eq!(pixel(&p, 31 * 7 + 7, 0), GREEN);
        assert_eq!(pixel(&p, 32 * 7 + 7, 0), 0);
        assert_eq!(p.read(0x3E).map(|v| v & 0x40), Some(0x40));
        p.frame_start();
        assert_eq!(p.read(0x3E).map(|v| v & 0xC0), Some(0));
    }

    #[test]
    fn window_clips_a_layer() {
        let mut p = mode1();
        color(&mut p, 0, BLUE);
        // Window 1 covers x 2..=5 of BG1 on the main screen.
        p.write(0x23, 0x02);
        p.write(0x26, 2);
        p.write(0x27, 5);
        p.write(0x2E, 0x01);
        p.render_line(0);
        let line: Vec<u16> = (0..8).map(|x| pixel(&p, x, 0)).collect();
        assert_eq!(line, [RED, RED, BLUE, BLUE, BLUE, BLUE, RED, RED]);
        // Inverted, it clips everywhere else.
        p.write(0x23, 0x03);
        p.render_line(0);
        assert_eq!((pixel(&p, 1, 0), pixel(&p, 2, 0)), (BLUE, RED));
        // Two windows combined with XOR.
        p.write(0x23, 0x0A);
        p.write(0x28, 4);
        p.write(0x29, 7);
        p.write(0x2A, 0x02);
        p.render_line(0);
        let line: Vec<u16> = (0..8).map(|x| pixel(&p, x, 0)).collect();
        assert_eq!(line, [RED, RED, BLUE, BLUE, RED, RED, BLUE, BLUE]);
    }

    #[test]
    fn color_math_with_the_fixed_color() {
        let mut p = mode1();
        // Add the fixed colour (green 31) to BG1 and halve.
        p.write(0x32, 0x40 | 31);
        p.write(0x31, 0x41);
        p.render_line(0);
        assert_eq!(pixel(&p, 0, 0), 15 | 15 << 5);
        // The backdrop is not enabled for math.
        assert_eq!(pixel(&p, 8, 0), 0);
        // Without halving the sum is clamped per channel.
        p.write(0x31, 0x01);
        p.render_line(0);
        assert_eq!(pixel(&p, 0, 0), RED | GREEN);
        // Subtracting.
        p.write(0x32, 0x20 | 11);
        p.write(0x31, 0x81);
        p.render_line(0);
        assert_eq!(pixel(&p, 0, 0), 20);
        // Math prevented inside the colour window.
        p.write(0x25, 0x20);
        p.write(0x26, 0);
        p.write(0x27, 3);
        p.write(0x30, 0x20);
        p.render_line(0);
        assert_eq!((pixel(&p, 3, 0), pixel(&p, 4, 0)), (RED, 20));
    }

    #[test]
    fn color_math_with_the_sub_screen() {
        let mut p = mode1();
        // BG2 (tilemap at $0800, same graphics) on the sub screen, blue.
        p.write(0x08, 0x08);
        p.write(0x0B, 0x11);
        vram(&mut p, 0x0800, &[0x0C01, 0x0C01]);
        color(&mut p, 3 * 16 + 3, BLUE);
        color(&mut p, 0, GREEN);
        p.write(0x2D, 0x02);
        p.write(0x30, 0x02);
        p.write(0x31, 0x61);
        p.render_line(0);
        // BG1 over BG2: halved sum. The backdrop adds BG2 too.
        assert_eq!(pixel(&p, 0, 0), 15 | 15 << 10);
        assert_eq!(pixel(&p, 8, 0), 15 << 5 | 15 << 10);
        // Where the sub screen is empty the fixed colour is added, not halved.
        vram(&mut p, 0x0400 + 2, &[0x0801]);
        p.write(0x32, 0x40 | 8);
        p.render_line(0);
        assert_eq!(pixel(&p, 16, 0), RED | 8 << 5);
    }

    #[test]
    fn mode7_identity_matrix() {
        let mut p = Ppu::new();
        p.write(0x00, 0x0F);
        p.write(0x05, 0x07);
        p.write(0x2C, 0x01);
        for (reg, v) in [(0x1B, 0x0100u16), (0x1C, 0), (0x1D, 0), (0x1E, 0x0100)] {
            p.write(reg, v as u8);
            p.write(reg, (v >> 8) as u8);
        }
        // The map's first tile is tile 1, whose pixels are all colour 5.
        // The second is tile 2, colour 6 on its line 1 only.
        vram(&mut p, 0, &[1, 2]);
        p.write(0x15, 0x80);
        for (addr, n) in [(64u16, 64), (128 + 8, 8)] {
            p.write(0x16, addr as u8);
            p.write(0x17, (addr >> 8) as u8);
            for _ in 0..n {
                p.write(0x19, if addr == 64 { 5 } else { 6 });
            }
        }
        color(&mut p, 5, RED);
        color(&mut p, 6, GREEN);
        p.render_line(0);
        assert_eq!((pixel(&p, 0, 0), pixel(&p, 7, 0)), (RED, RED));
        assert_eq!((pixel(&p, 8, 0), pixel(&p, 15, 0)), (GREEN, GREEN));
        assert_eq!(pixel(&p, 16, 0), 0);
        p.render_line(1);
        assert_eq!((pixel(&p, 0, 1), pixel(&p, 8, 1)), (RED, 0));
        // Doubling M7A halves the picture's width.
        p.write(0x1B, 0x00);
        p.write(0x1B, 0x02);
        p.render_line(0);
        assert_eq!((pixel(&p, 3, 0), pixel(&p, 4, 0)), (RED, GREEN));
    }

    #[test]
    fn brightness_and_forced_blank() {
        let mut p = mode1();
        p.render_line(0);
        assert_eq!(p.frame[..4], [0xFF, 0, 0, 0xFF]);
        p.write(0x00, 0x07);
        p.render_line(0);
        assert_eq!(p.frame[..4], [119, 0, 0, 0xFF]);
        p.write(0x00, 0x8F);
        p.render_line(0);
        assert_eq!(p.frame[..4], [0, 0, 0, 0xFF]);
        // Rows past the frame are ignored.
        p.render_line(HEIGHT as usize);
        assert!(!p.overscan());
        p.write(0x33, 0x04);
        assert!(p.overscan());
    }

    #[test]
    fn offset_per_tile_moves_a_column() {
        let mut p = mode1();
        p.write(0x05, 0x02);
        color(&mut p, 0, BLUE);
        // BG3's tilemap at $0C00: its second entry (screen column 2) scrolls
        // BG1 vertically by 8, onto the empty second tile row.
        p.write(0x09, 0x0C);
        vram(&mut p, 0x0400, &[0x0801, 0x0801, 0x0801, 0x0801]);
        vram(&mut p, 0x0C00 + 32 + 1, &[0x2008]);
        p.render_line(0);
        assert_eq!((pixel(&p, 8, 0), pixel(&p, 16, 0)), (RED, BLUE));
        assert_eq!(pixel(&p, 24, 0), RED);
    }

    #[test]
    fn a_tall_sprite_flips_as_two_squares() {
        let mut p = Ppu::new();
        p.write(0x00, 0x0F);
        p.write(0x01, 6 << 5); // 16x32
        p.write(0x2C, 0x10);
        // Four rows of tiles, each its own colour.
        for row in 0..4 {
            color(&mut p, 129 + row as u8, row + 1);
            vram(&mut p, row * 0x100, &solid4(row + 1));
        }
        for (attr, want) in [(0x00, [1, 2, 3, 4]), (0x80, [2, 1, 4, 3])] {
            for n in 0..128 {
                sprite(&mut p, n, 0, 224, 0, 0);
            }
            sprite(&mut p, 0, 0, 8, 0, attr);
            let drawn = [0, 1, 2, 3].map(|row| {
                p.render_line(8 + row * 8);
                pixel(&p, 0, 8 + row * 8)
            });
            assert_eq!(drawn, want, "attributes {attr:#x}");
        }
    }

    /// A small random number generator (xorshift).
    struct Random(u32);

    impl Random {
        fn next(&mut self) -> u32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 17;
            self.0 ^= self.0 << 5;
            self.0
        }

        fn below(&mut self, n: u32) -> u32 {
            (self.next() >> 8) % n
        }

        fn one_in(&mut self, n: u32) -> bool {
            self.below(n) == 0
        }

        /// Video memory as games have it: empty tiles, solid ones and others,
        /// and tilemap entries that repeat, or differ in one bit.
        fn vram(&mut self) -> Vec<u16> {
            let mut vram = vec![0; VRAM_MASK + 1];
            for row in vram.chunks_mut(8) {
                match self.below(6) {
                    0 => {}
                    2 | 3 => {
                        let (entry, other) = (self.next() as u16, 1 << self.below(16));
                        row.fill_with(|| entry ^ if self.one_in(3) { other } else { 0 });
                    }
                    1 => row.fill([0x00FF, 0xFF00, 0xFFFF][self.below(3) as usize]),
                    _ => row.fill_with(|| self.next() as u16),
                }
            }
            vram
        }

        /// A register to write, and its value.
        fn register(&mut self, mode: u8) -> (u8, u8) {
            let v = self.next() as u8;
            match self.below(0x34) as u8 {
                0x00 => (0x00, if self.one_in(8) { v } else { v & 0x0F }),
                0x05 => (0x05, v & 0xF8 | mode),
                reg => (reg, v),
            }
        }
    }

    /// Two of the same picture chip, one drawn by [`Ppu::reference_line`].
    struct Pair {
        new: Ppu,
        old: Ppu,
    }

    impl Pair {
        fn both(&mut self, f: impl Fn(&mut Ppu)) {
            f(&mut self.new);
            f(&mut self.old);
        }

        fn line(&mut self, row: usize) {
            self.new.render_line(row);
            self.old.reference_line(row);
        }
    }

    /// Frames of random video memory, with registers and memory changing
    /// between lines, are what [`Ppu::reference_line`] draws, whether each
    /// line is drawn at once or many together on several threads.
    #[test]
    fn draws_what_the_reference_draws() {
        hoist_core::jobs::set_threads(4);
        let mut r = Random(0x1234_5678);
        for n in 0..1200 {
            let mode = n as u8 & 7;
            let mut p = Pair {
                new: Ppu::new(),
                old: Ppu::new(),
            };
            let vram = r.vram();
            let cgram = std::array::from_fn(|_| r.next() as u16 & 0x7FFF);
            // Some frames crowd their sprites onto a few lines.
            let spread = [256, 256, 40][r.below(3) as usize];
            let oam = std::array::from_fn(|i| match i & 3 {
                1 if i < 0x200 => r.below(spread) as u8,
                _ => r.next() as u8,
            });
            p.both(|p| {
                p.vram.copy_from_slice(&vram);
                p.cgram = cgram;
                p.sprites.oam = oam;
                p.write(0x00, 0x0F);
                p.write(0x05, mode);
            });
            for _ in 0..100 {
                let (reg, v) = r.register(mode);
                p.both(|p| p.write(reg, v));
            }
            // How often something changes: from never to on every line.
            let changes = [0, 50, 8, 1][r.below(4) as usize];
            p.both(Ppu::frame_start);
            p.new.batch = n / 8 % 3 != 0;
            for row in 0..HEIGHT as usize {
                p.line(row);
                if changes > 0 && r.one_in(changes) {
                    for _ in 0..1 + r.below(4) {
                        let (reg, v) = r.register(mode);
                        p.both(|p| p.write(reg, v));
                    }
                }
                if changes > 0 && r.one_in(changes * 4) {
                    let reg = 0x34 + r.below(12) as u8;
                    assert_eq!(p.new.read(reg), p.old.read(reg), "register {reg:#x}");
                }
            }
            p.new.flush();
            let at = p
                .new
                .frame
                .iter()
                .zip(&p.old.frame)
                .position(|(a, b)| a != b);
            let at = at.map(|i| (i / 4 % W, i / 4 / W));
            assert_eq!(at, None, "frame {n}, mode {mode}: a pixel differs");
            assert_eq!(
                p.new.read(0x3E),
                p.old.read(0x3E),
                "frame {n}: sprite flags"
            );
        }
    }

    #[test]
    fn blends_each_channel_alone() {
        for (a, b) in (0..32 * 32).map(|n: u16| (n >> 5, n & 31)) {
            // In each place, beside channels that carry, borrow or don't.
            for (a2, b2) in [(0, 0), (31, 31), (31, 0), (0, 31), (16, 15), (15, 16)] {
                for shift in [0, 5, 10] {
                    let place =
                        |v: u16, others: u16| ((others * 0x0421) & !(31 << shift)) | v << shift;
                    let (x, y) = (place(a, a2), place(b, b2));
                    for halve in [false, true] {
                        let mixed = [blend::<false>(x, y, halve), blend::<true>(x, y, halve)];
                        let half = halve as u16;
                        let sum = if halve { (a + b) >> 1 } else { (a + b).min(31) };
                        let want = [sum, a.saturating_sub(b) >> half];
                        assert_eq!(mixed.map(|c| c >> shift & 31), want, "{a} {b}, {halve}");
                        assert_eq!(mixed.map(|c| c >> 15), [0, 0]);
                    }
                }
            }
        }
    }

    #[test]
    fn shades_every_channel_exactly() {
        for brightness in 0..16u8 {
            let colors = std::array::from_fn(|x| (x as u16 & 31) * 0x0421);
            let mut out = [0; W * 4];
            shade(&colors, brightness, &mut out);
            for (c, px) in out.as_chunks::<4>().0.iter().enumerate().take(32) {
                let c8 = (c << 3 | c >> 2) as u32;
                let want = (c8 * brightness as u32 / 15) as u8;
                assert_eq!(*px, [want, want, want, 0xFF]);
            }
        }
    }
}
