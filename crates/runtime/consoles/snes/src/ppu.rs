//! The SNES picture chip (its two PPU chips, seen as one): the registers at
//! `$2100-$213F`, video RAM, sprite memory, the palette, and a line renderer.
//!
//! The machine decodes the bus and owns all timing. It calls
//! [`Ppu::render_line`] once per visible line, at the start of that line's
//! horizontal blank, so register writes take effect on whole lines.
//!
//! A line is drawn layer by layer: the sprites and each enabled background
//! go into their own line buffers, which are painted back to front onto the
//! main screen (and onto the sub screen, when colour math reads it). Colour
//! math then combines the two.
//!
//! Not drawn: interlace, pseudo-hires, and the 512-pixel output of modes 5
//! and 6. Those two modes are drawn 256 pixels wide from every other column
//! of their 512, main screen only.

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
const BACKDROP: u8 = 5;
/// A sprite pixel of palettes 0-3, which colour math never applies to.
const OBJ_NO_MATH: u8 = 6;
/// Flag in a sprite pixel's priority: palettes 4-7, which colour math applies to.
const MATH: u8 = 0x80;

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

pub struct Ppu {
    /// RGBA8888, WIDTH x HEIGHT, rows top to bottom.
    pub frame: Vec<u8>,
    /// Set by the machine for PAL consoles (STAT78 bit 4).
    pub pal: bool,
    vram: Vec<u16>,
    cgram: [u16; 256],
    oam: [u8; 544],

    forced_blank: bool,
    brightness: u8,

    obj_size: u8,
    /// Word address of the sprite graphics.
    obj_base: u16,
    /// Words from there to the second name table.
    obj_gap: u16,
    /// The OAM address as written (in words), reloaded at vertical blank.
    oam_reload: u16,
    /// The OAM address in bytes.
    oam_addr: u16,
    oam_latch: u8,
    /// Sprite priority rotation: the sprite at the OAM address is drawn first.
    oam_rotate: bool,

    mode: u8,
    /// Mode 1: BG3's high-priority tiles are in front of everything.
    bg3_priority: bool,
    bg: [Bg; 4],
    /// Mosaic block size, 1 to 16.
    mosaic_size: u8,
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
    /// M7A, M7B, M7C, M7D, M7X, M7Y.
    m7: [i16; 6],
    m7_hofs: u16,
    m7_vofs: u16,
    m7_hflip: bool,
    m7_vflip: bool,
    /// What is outside the mode 7 map: 0 and 1 wrap, 2 transparent, 3 tile 0.
    m7_over: u8,

    cg_addr: u8,
    cg_latch: u8,
    cg_high: bool,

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
        (&self.vram, &self.cgram, &self.oam)
    }

    pub fn new() -> Self {
        let mut frame = vec![0; W * HEIGHT as usize * 4];
        for px in frame.as_chunks_mut::<4>().0 {
            px[3] = 0xFF;
        }
        Ppu {
            frame,
            pal: false,
            vram: vec![0; VRAM_MASK + 1],
            cgram: [0; 256],
            oam: [0; 544],
            forced_blank: true,
            brightness: 0,
            obj_size: 0,
            obj_base: 0,
            obj_gap: 0x1000,
            oam_reload: 0,
            oam_addr: 0,
            oam_latch: 0,
            oam_rotate: false,
            mode: 0,
            bg3_priority: false,
            bg: [Bg::default(); 4],
            mosaic_size: 1,
            bgofs_latch: 0,
            bgofs_latch_h: 0,
            vram_step_high: false,
            vram_step: 1,
            vram_remap: 0,
            vram_addr: 0,
            vram_buf: 0,
            m7_latch: 0,
            m7: [0; 6],
            m7_hofs: 0,
            m7_vofs: 0,
            m7_hflip: false,
            m7_vflip: false,
            m7_over: 0,
            cg_addr: 0,
            cg_latch: 0,
            cg_high: false,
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
        self.setini & 0x04 != 0
    }

    /// Video RAM, as its 32 KiB words (for tools and tests that look at
    /// what a game drew).
    pub fn vram(&self) -> &[u16] {
        &self.vram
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
        self.range_over = false;
        self.time_over = false;
        self.field = !self.field;
    }

    /// Start of vertical blank: reloads the OAM address unless the screen is
    /// forced blank.
    pub fn vblank_start(&mut self) {
        if !self.forced_blank {
            self.oam_addr = self.oam_reload << 1;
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
        let a = self.oam_addr as usize;
        if a >= 0x200 { 0x200 | (a & 0x1F) } else { a }
    }

    fn step_oam(&mut self) {
        self.oam_addr = (self.oam_addr + 1) & 0x3FF;
    }

    /// The CPU writes $2100-$2133 (`reg` is the low byte, 0x00..=0x33).
    pub fn write(&mut self, reg: u8, v: u8) {
        let w = v as u16;
        match reg {
            0x00 => {
                self.forced_blank = v & 0x80 != 0;
                self.brightness = v & 0x0F;
            }
            0x01 => {
                self.obj_size = v >> 5;
                self.obj_base = (w & 7) << 13;
                self.obj_gap = (((w >> 3) & 3) + 1) << 12;
            }
            0x02 => {
                self.oam_reload = (self.oam_reload & 0x100) | w;
                self.oam_addr = self.oam_reload << 1;
            }
            0x03 => {
                self.oam_reload = (self.oam_reload & 0xFF) | ((w & 1) << 8);
                self.oam_rotate = v & 0x80 != 0;
                self.oam_addr = self.oam_reload << 1;
            }
            0x04 => {
                // The low table is written a word at a time, on the second byte.
                let a = self.oam_index();
                if a & 1 == 0 {
                    self.oam_latch = v;
                }
                if a >= 0x200 {
                    self.oam[a] = v;
                } else if a & 1 == 1 {
                    self.oam[a - 1] = self.oam_latch;
                    self.oam[a] = v;
                }
                self.step_oam();
            }
            0x05 => {
                self.mode = v & 7;
                self.bg3_priority = v & 0x08 != 0;
                for (i, bg) in self.bg.iter_mut().enumerate() {
                    bg.big = v & (0x10 << i) != 0;
                }
            }
            0x06 => {
                self.mosaic_size = (v >> 4) + 1;
                for (i, bg) in self.bg.iter_mut().enumerate() {
                    bg.mosaic = v & (1 << i) != 0;
                }
            }
            0x07..=0x0A => {
                let bg = &mut self.bg[(reg - 0x07) as usize];
                bg.map_base = (w & 0xFC) << 8;
                bg.map_wide = v & 1 != 0;
                bg.map_tall = v & 2 != 0;
            }
            0x0B | 0x0C => {
                let i = (reg - 0x0B) as usize * 2;
                self.bg[i].char_base = (w & 0x0F) << 12;
                self.bg[i + 1].char_base = (w >> 4) << 12;
            }
            0x0D..=0x14 => {
                let i = (reg - 0x0D) as usize;
                // BG1's scroll registers are also mode 7's, with their own latch.
                if i < 2 {
                    let m7 = (w << 8) | self.m7_latch as u16;
                    self.m7_latch = v;
                    if i == 0 {
                        self.m7_hofs = m7;
                    } else {
                        self.m7_vofs = m7;
                    }
                }
                let bg = &mut self.bg[i >> 1];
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
                let a = self.vram_index();
                self.vram[a] = (self.vram[a] & 0xFF00) | w;
                if !self.vram_step_high {
                    self.step_vram();
                }
            }
            0x19 => {
                let a = self.vram_index();
                self.vram[a] = (self.vram[a] & 0x00FF) | (w << 8);
                if self.vram_step_high {
                    self.step_vram();
                }
            }
            0x1A => {
                self.m7_hflip = v & 1 != 0;
                self.m7_vflip = v & 2 != 0;
                self.m7_over = v >> 6;
            }
            0x1B..=0x20 => {
                self.m7[(reg - 0x1B) as usize] = ((w << 8) | self.m7_latch as u16) as i16;
                self.m7_latch = v;
            }
            0x21 => {
                self.cg_addr = v;
                self.cg_high = false;
            }
            0x22 => {
                if self.cg_high {
                    self.cgram[self.cg_addr as usize] = ((w & 0x7F) << 8) | self.cg_latch as u16;
                    self.cg_addr = self.cg_addr.wrapping_add(1);
                } else {
                    self.cg_latch = v;
                }
                self.cg_high = !self.cg_high;
            }
            0x23..=0x25 => {
                let i = (reg - 0x23) as usize * 2;
                self.win_sel[i] = v & 0x0F;
                self.win_sel[i + 1] = v >> 4;
            }
            0x26 => self.win_left[0] = v,
            0x27 => self.win_right[0] = v,
            0x28 => self.win_left[1] = v,
            0x29 => self.win_right[1] = v,
            0x2A => {
                for (i, logic) in self.win_logic[..4].iter_mut().enumerate() {
                    *logic = (v >> (i * 2)) & 3;
                }
            }
            0x2B => {
                self.win_logic[OBJ] = v & 3;
                self.win_logic[COLOR] = (v >> 2) & 3;
            }
            0x2C => self.tm = v & 0x1F,
            0x2D => self.ts = v & 0x1F,
            0x2E => self.tmw = v & 0x1F,
            0x2F => self.tsw = v & 0x1F,
            0x30 => self.cgwsel = v,
            0x31 => self.cgadsub = v,
            0x32 => {
                // Each of bits 5-7 picks a channel the intensity is written to.
                for (bit, shift) in [(0x20, 0), (0x40, 5), (0x80, 10)] {
                    if v & bit != 0 {
                        self.fixed = (self.fixed & !(31 << shift)) | ((w & 31) << shift);
                    }
                }
            }
            0x33 => self.setini = v,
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
                let product = self.m7[0] as i32 * ((self.m7[1] >> 8) as i8) as i32;
                (product >> (8 * (reg - 0x34))) as u8
            }
            0x38 => {
                let v = self.oam[self.oam_index()];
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

    /// Draw screen row `row` (0..224; hardware scanline `row + 1`) from the
    /// registers, VRAM, OAM and CGRAM as they are now.
    pub fn render_line(&mut self, row: usize) {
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
        let add_sub = self.cgwsel & 0x02 != 0;
        let need_sub = add_sub && self.cgadsub & 0x3F != 0;
        let mut shown = self.tm | if need_sub { self.ts } else { 0 };
        if self.mode == 7 && self.setini & 0x40 == 0 {
            shown &= !0x02;
        }
        shown &= match self.mode {
            0 => 0x1F,
            1 => 0x17,
            6 => 0x11,
            _ => 0x13,
        };

        let mut layers = [const { Layer::new() }; 5];
        let y = row as u32 + 1;
        if self.mode == 7 {
            let [bg1, bg2, ..] = &mut layers;
            self.draw_mode7(y, bg1, (shown & 0x02 != 0).then_some(bg2));
        } else {
            let bits: &[u32] = match self.mode {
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
                    2 => self.draw_bg::<2>(l, y, out),
                    4 => self.draw_bg::<4>(l, y, out),
                    _ => self.draw_bg::<8>(l, y, out),
                }
            }
        }
        if shown & (1 << OBJ) != 0 {
            self.draw_sprites(row, &mut layers[OBJ]);
        }

        let windows = self.windows(shown);
        let order = match self.mode {
            0 => ORDER_0,
            1 if self.bg3_priority => ORDER_1_BG3,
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
        let main = compose(self.cgram[0], self.tm, self.tmw);
        // Where the sub screen is empty it shows the fixed colour.
        let sub = if need_sub {
            compose(self.fixed, self.ts, self.tsw)
        } else {
            Screen::new(self.fixed)
        };

        let level: [u8; 32] = std::array::from_fn(|c| {
            let c8 = (c << 3 | c >> 2) as u32;
            (c8 * self.brightness as u32 / 15) as u8
        });
        let clip_mode = self.cgwsel >> 6;
        let prevent_mode = (self.cgwsel >> 4) & 3;
        let subtract = self.cgadsub & 0x80 != 0;
        let out = &mut self.frame[at..at + W * 4];
        for (x, px) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let inside = windows.on[COLOR] && windows.inside[COLOR][x];
            let clip = in_region(clip_mode, inside);
            let mut c = if clip { 0 } else { main.color[x] };
            let layer = main.layer[x];
            if layer != OBJ_NO_MATH
                && self.cgadsub & (1 << layer) != 0
                && !in_region(prevent_mode, inside)
            {
                // The result is not halved where the main screen was clipped
                // or the sub screen is empty.
                let halve =
                    self.cgadsub & 0x40 != 0 && !clip && !(add_sub && sub.layer[x] == BACKDROP);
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
    fn windows(&self, shown: u8) -> Windows {
        let mut w = Windows {
            on: [false; 6],
            inside: [[false; W]; 6],
        };
        // The colour window matters when it picks where to clip or prevent math.
        let color_used = [self.cgwsel >> 6, (self.cgwsel >> 4) & 3]
            .iter()
            .any(|m| matches!(m, 1 | 2));
        let used = ((self.tmw | self.tsw) & shown) | (color_used as u8) << COLOR;
        for l in 0..6 {
            let sel = self.win_sel[l];
            if used & (1 << l) == 0 || sel & 0b1010 == 0 {
                continue;
            }
            w.on[l] = true;
            let logic = self.win_logic[l];
            for (x, inside) in w.inside[l].iter_mut().enumerate() {
                let one = |n: usize| {
                    let within = x >= self.win_left[n] as usize && x <= self.win_right[n] as usize;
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
    fn map_entry(&self, l: usize, px: u32, py: u32) -> u16 {
        let bg = &self.bg[l];
        // Modes 5 and 6 always use 16-pixel-wide tiles.
        let tx = px >> if bg.big || self.mode >= 5 { 4 } else { 3 };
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
    fn draw_bg<const BPP: u32>(&self, l: usize, y: u32, out: &mut Layer) {
        let bg = &self.bg[l];
        let mosaic = self.mosaic_size as u32;
        let y = if bg.mosaic { y - (y - 1) % mosaic } else { y };
        // Modes 5 and 6 are 512 pixels wide: every other one is drawn.
        let hires = self.mode >= 5;
        let step = if hires { 2 } else { 1 };
        let hscroll = (bg.hofs as u32) << (hires as u32);
        let vscroll = bg.vofs as u32;
        let offset_per_tile = matches!(self.mode, 2 | 4 | 6) && l < 2;
        let direct = BPP == 8 && l == 0 && self.cgwsel & 1 != 0;
        let palette_base = if self.mode == 0 { l as u32 * 32 } else { 0 };
        let (wide, tall) = (bg.big || hires, bg.big);

        let mut x = 0;
        while x < W {
            // Each pass draws the pixels of one 8-pixel tile column.
            let offset_x = x as u32 * step + (hscroll & 7);
            let mut px = x as u32 * step + hscroll;
            let mut py = y + vscroll;
            if offset_per_tile && offset_x >= 8 {
                // BG3's tilemap holds scroll values for every column but the first.
                let bg3 = &self.bg[2];
                let lx = (offset_x - 8) + (bg3.hofs as u32 & !7);
                let h = self.map_entry(2, lx, bg3.vofs as u32) as u32;
                let valid = 0x2000 << l;
                if self.mode == 4 {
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
                    let v = self.map_entry(2, lx, bg3.vofs as u32 + 8) as u32;
                    if v & valid != 0 {
                        py = y + v;
                    }
                }
            }

            let entry = self.map_entry(l, px, py) as u32;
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
    fn draw_mode7(&self, y: u32, bg1: &mut Layer, mut bg2: Option<&mut Layer>) {
        let sext13 = |v: u16| ((v as i32) << 19) >> 19;
        let clip = |n: i32| if n & 0x2000 != 0 { n | !1023 } else { n & 1023 };
        let [a, b, c, d] = [0, 1, 2, 3].map(|i| self.m7[i] as i32);
        let (cx, cy) = (sext13(self.m7[4] as u16), sext13(self.m7[5] as u16));
        let (h, v) = (sext13(self.m7_hofs), sext13(self.m7_vofs));
        let mosaic = self.mosaic_size as u32;
        let y = if self.bg[0].mosaic {
            y - (y - 1) % mosaic
        } else {
            y
        };
        let y = if self.m7_vflip {
            255 - y as i32
        } else {
            y as i32
        };
        let origin_x =
            ((a * clip(h - cx)) & !63) + ((b * clip(v - cy)) & !63) + ((b * y) & !63) + (cx << 8);
        let origin_y =
            ((c * clip(h - cx)) & !63) + ((d * clip(v - cy)) & !63) + ((d * y) & !63) + (cy << 8);
        let direct = self.cgwsel & 1 != 0;
        for x in 0..W {
            let sx = if self.m7_hflip {
                255 - x as i32
            } else {
                x as i32
            };
            let px = (origin_x + a * sx) >> 8;
            let py = (origin_y + c * sx) >> 8;
            let outside = (px | py) & !1023 != 0;
            let tile = if outside && self.m7_over == 3 {
                0
            } else {
                let at = ((py >> 3) & 127) << 7 | ((px >> 3) & 127);
                self.vram[at as usize] as usize & 0xFF
            };
            let pixel = if outside && self.m7_over == 2 {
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
            if self.bg[0].mosaic {
                bg1.mosaic(mosaic as usize);
            }
            if let Some(bg2) = bg2
                && self.bg[1].mosaic
            {
                bg2.mosaic(mosaic as usize);
            }
        }
    }

    /// Draw the sprites on screen row `row`, and note when there are more
    /// than the chip can show: 32 sprites, or 34 of their 8-pixel tiles.
    fn draw_sprites(&mut self, row: usize, out: &mut Layer) {
        let first = if self.oam_rotate {
            (self.oam_addr as usize >> 2) & 127
        } else {
            0
        };
        // A sprite's X (9 bits), Y and size in pixels.
        let place = |oam: &[u8; 544], s: usize| {
            let high = oam[0x200 + (s >> 2)] >> ((s & 3) * 2);
            let (w, h) = OBJ_SIZES[self.obj_size as usize][(high >> 1) as usize & 1];
            let x = oam[s * 4] as u32 | (high as u32 & 1) << 8;
            (x, oam[s * 4 + 1] as u32, w, h)
        };
        let mut found = [0usize; 32];
        let mut count = 0;
        for i in 0..128 {
            let s = (first + i) & 127;
            let (x, y, w, h) = place(&self.oam, s);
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
            let (x, y, w, _) = place(&self.oam, s);
            let attr = self.oam[s * 4 + 3];
            let (hflip, vflip) = (attr & 0x40 != 0, attr & 0x80 != 0);
            let line = (row as u32).wrapping_sub(y) & 0xFF;
            // A sprite taller than it is wide flips as two squares.
            let line = if vflip { line ^ (w - 1) } else { line };
            let chr = self.oam[s * 4 + 2] as u32;
            let base = self.obj_base as u32
                + if attr & 1 != 0 {
                    self.obj_gap as u32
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

/// One byte of a latched counter: the low eight bits, then bit 8 (the rest
/// of that byte is not driven).
fn counter_byte(counter: u16, high: bool, bus: u8) -> u8 {
    if high {
        ((counter >> 8) as u8 & 1) | (bus & 0xFE)
    } else {
        counter as u8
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

/// An 8-bit pixel as a colour itself (`BBGGGRRR`), with the tile's palette
/// number giving each channel one more bit.
fn direct_color(pixel: u32, palette: u32) -> u16 {
    let r = ((pixel & 0x07) << 2) | ((palette & 1) << 1);
    let g = ((pixel & 0x38) >> 1) | (palette & 2);
    let b = ((pixel & 0xC0) >> 3) | (palette & 4);
    (r | g << 5 | b << 10) as u16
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
        assert_eq!(p.bg[0].hofs, 0x134);
        // The vertical register's low byte is whatever was written last.
        p.write(0x0E, 0x56);
        assert_eq!(p.bg[0].vofs, (0x56 << 8 | 0x01) & 0x3FF);
        p.write(0x0E, 0x02);
        assert_eq!(p.bg[0].vofs, 0x256);
        // Mode 7's scroll is written through the same registers.
        assert_eq!(p.m7_vofs, 0x0256);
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
        assert_eq!(p.oam[2], 0);
        p.write(0x04, 0x34);
        assert_eq!(p.oam[2..4], [0x12, 0x34]);
        // The high table is written a byte at a time.
        p.write(0x02, 0x00);
        p.write(0x03, 0x01);
        p.write(0x04, 0x55);
        assert_eq!(p.oam[0x200], 0x55);
        p.write(0x02, 0x01);
        p.write(0x03, 0x00);
        assert_eq!((p.read(0x38), p.read(0x38)), (Some(0x12), Some(0x34)));
        // Vertical blank reloads the address, unless the screen is blanked.
        p.vblank_start();
        assert_eq!(p.oam_addr, 4);
        p.write(0x00, 0x0F);
        p.vblank_start();
        assert_eq!(p.oam_addr, 2);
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
}
