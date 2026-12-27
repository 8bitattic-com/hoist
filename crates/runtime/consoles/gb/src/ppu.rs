//! Picture processing unit for DMG and CGB modes.
//!
//! Each scanline is 456 dots: OAM scan for 80, then drawing, then H-blank.
//! Drawing takes 172 dots plus the fine scroll and the stalls the window and
//! sprites on the line cause, as on hardware, so H-blank starts later on busy
//! lines. Pixels are drawn in runs rather than one at a time: when the game
//! changes a register that affects the picture while a line is being drawn,
//! the line is first drawn up to the pixel the hardware has reached, so the
//! change takes effect part way along it.

pub const WIDTH: usize = 160;
pub const HEIGHT: usize = 144;
pub const FRAME_CYCLES: u32 = 70224;

/// The Game Boy's four shades, lightest first: the green of its screen.
pub const DMG_SHADES: [[u8; 3]; 4] = [
    [0xE0, 0xF8, 0xD0],
    [0x88, 0xC0, 0x70],
    [0x34, 0x68, 0x56],
    [0x08, 0x18, 0x20],
];

/// How a Game Boy Color screen shows a colour with 5-bit channels. Its
/// screen mixes the channels and is darker than the raw values, so colours
/// shown as stored look too bright and saturated. This is the correction
/// Gambatte and higan use.
pub fn cgb_rgb(r: u16, g: u16, b: u16) -> [u8; 3] {
    [
        ((r * 13 + g * 2 + b) >> 1) as u8,
        ((g * 3 + b) << 1) as u8,
        ((r * 3 + g * 2 + b * 11) >> 1) as u8,
    ]
}

pub const INT_VBLANK: u8 = 0x01;
pub const INT_STAT: u8 = 0x02;

/// Dots of drawing before the first pixel comes out (plus the fine scroll).
const DRAW_LEAD: u32 = 12;
/// The longest drawing can take.
const MAX_DRAW: u32 = 289;
/// Dots from the CPU's write to the pixel its change reaches. Fitted to the
/// Mealybug screenshots, as is the next.
const WRITE_DELAY: i32 = -2;
/// How far ahead of the pixels coming out the tile fetcher works.
const FETCH_LEAD: usize = 4;

pub struct Ppu {
    pub cgb: bool,
    pub vram: Box<[u8; 0x4000]>,
    pub vram_bank: u8,
    pub oam: [u8; 0xA0],
    lcdc: u8,
    stat: u8,
    scy: u8,
    scx: u8,
    ly: u8,
    lyc: u8,
    bgp: u8,
    obp0: u8,
    obp1: u8,
    wy: u8,
    wx: u8,
    bcps: u8,
    ocps: u8,
    bg_pal: [u8; 64],
    obj_pal: [u8; 64],
    dot: u32,
    mode: u8,
    /// Dots the current line spends drawing.
    draw_len: u32,
    window_line: u8,
    window_seen_wy: bool,
    stat_line: bool,
    /// The first line after the screen is switched on, which has no OAM
    /// scan: STAT reports mode 0 until drawing starts.
    first_line: bool,
    /// The first frame after the screen is switched on isn't shown.
    blank_frame: bool,
    /// The line being drawn. Only taken out while drawing a run.
    line: Option<Box<Line>>,
    /// Background and sprite palettes as RGBA, rebuilt after a palette write.
    colors: Option<([u32; 32], [u32; 32])>,
    /// RGBA8888, `WIDTH * HEIGHT * 4` bytes.
    pub framebuffer: Vec<u8>,
    /// Set when the PPU enters V-blank; cleared by the machine.
    pub frame_done: bool,
    /// Set when the PPU enters H-blank on a visible line; cleared by the machine (for HDMA).
    pub hblank_entered: bool,
}

/// One line being drawn.
struct Line {
    /// Background colour index (bits 0-1) and CGB priority attribute (bit 2),
    /// for sprites.
    bg: [u8; WIDTH],
    rgba: [u32; WIDTH],
    /// Pixels a higher-priority sprite has already claimed.
    owned: [bool; WIDTH],
    /// The next pixel to draw.
    x: usize,
    /// The fine scroll (SCX's low bits), taken when drawing starts.
    fine: u8,
    /// The sprites on the line, in priority order.
    sprites: [Sprite; 10],
    sprite_count: usize,
    /// While the window shows, WX when it started: it starts when drawing
    /// reaches WX - 7, and stops if LCDC switches it off.
    window_wx: Option<u8>,
    window_drawn: bool,
    /// Where drawing stalls: before pixel `.0`, for `.1` dots, by pixel.
    stalls: [(u32, u32); 11],
    stall_count: usize,
}

/// A sprite on the line. Where it is was read by the OAM scan, so moving it
/// in OAM while the line draws has no effect on the line. Its tile and
/// attributes are read as it is drawn.
#[derive(Clone, Copy, Default)]
struct Sprite {
    /// Its index in OAM.
    index: u8,
    x: u8,
    y: u8,
}

impl Ppu {
    pub fn new(cgb: bool) -> Self {
        Ppu {
            cgb,
            vram: Box::new([0; 0x4000]),
            vram_bank: 0,
            oam: [0; 0xA0],
            lcdc: 0x91,
            stat: 0x00,
            scy: 0,
            scx: 0,
            ly: 0,
            lyc: 0,
            bgp: 0xFC,
            obp0: 0xFF,
            obp1: 0xFF,
            wy: 0,
            wx: 0,
            bcps: 0,
            ocps: 0,
            bg_pal: [0xFF; 64],
            obj_pal: [0xFF; 64],
            dot: 0,
            mode: 2,
            draw_len: 172,
            window_line: 0,
            window_seen_wy: false,
            stat_line: false,
            first_line: false,
            blank_frame: false,
            line: Some(Box::new(Line {
                bg: [0; WIDTH],
                rgba: [0; WIDTH],
                owned: [false; WIDTH],
                x: WIDTH,
                fine: 0,
                sprites: [Sprite::default(); 10],
                sprite_count: 0,
                window_wx: None,
                window_drawn: false,
                stalls: [(0, 0); 11],
                stall_count: 0,
            })),
            colors: None,
            framebuffer: blank_screen(cgb),
            frame_done: false,
            hblank_entered: false,
        }
    }

    pub fn lcd_on(&self) -> bool {
        self.lcdc & 0x80 != 0
    }

    /// The mode STAT reports.
    pub fn mode(&self) -> u8 {
        if self.first_line && self.mode == 2 {
            0
        } else {
            self.mode
        }
    }

    /// LY as the game reads it: on the last line it reads 0 after a few dots.
    fn ly_reg(&self) -> u8 {
        if self.ly == 153 && self.dot >= 4 {
            0
        } else {
            self.ly
        }
    }

    /// Dots until the next point the PPU raises interrupts, draws or starts
    /// V-blank: a mode change, or LY's change part way into line 153 and the
    /// end of the mode 2 interrupt at the start of line 144. `u32::MAX`
    /// while the LCD is off.
    pub fn dots_to_event(&self) -> u32 {
        if !self.lcd_on() {
            return u32::MAX;
        }
        let at: u32 = match self.mode {
            2 => 80,
            3 => 80 + self.draw_len,
            1 if (self.ly == 144 || self.ly == 153) && self.dot < 4 => 4,
            _ => 456,
        };
        at.saturating_sub(self.dot).max(1)
    }

    pub fn read_vram(&self, addr: u16) -> u8 {
        self.vram[self.vram_bank as usize * 0x2000 + (addr as usize & 0x1FFF)]
    }

    pub fn write_vram(&mut self, addr: u16, v: u8) {
        self.vram[self.vram_bank as usize * 0x2000 + (addr as usize & 0x1FFF)] = v;
    }

    pub fn read_reg(&self, addr: u16) -> u8 {
        match addr {
            0xFF40 => self.lcdc,
            0xFF41 => {
                let coincidence = ((self.ly_reg() == self.lyc) as u8) << 2;
                let mode = if self.lcd_on() { self.mode() } else { 0 };
                0x80 | (self.stat & 0x78) | coincidence | mode
            }
            0xFF42 => self.scy,
            0xFF43 => self.scx,
            0xFF44 => self.ly_reg(),
            0xFF45 => self.lyc,
            0xFF47 => self.bgp,
            0xFF48 => self.obp0,
            0xFF49 => self.obp1,
            0xFF4A => self.wy,
            0xFF4B => self.wx,
            0xFF4F if self.cgb => 0xFE | self.vram_bank,
            0xFF68 if self.cgb => self.bcps | 0x40,
            0xFF69 if self.cgb => self.bg_pal[(self.bcps & 0x3F) as usize],
            0xFF6A if self.cgb => self.ocps | 0x40,
            0xFF6B if self.cgb => self.obj_pal[(self.ocps & 0x3F) as usize],
            _ => 0xFF,
        }
    }

    pub fn write_reg(&mut self, addr: u16, v: u8) -> u8 {
        let mut irq = 0;
        // A change to the picture mid-line takes effect from the pixel the
        // hardware has reached; one the tile fetcher reads, from the next
        // tile it fetches.
        if self.mode == 3 && self.lcd_on() {
            let fetched = match addr {
                0xFF42 | 0xFF43 => true,
                // The tile map and tile data bits.
                0xFF40 => (self.lcdc ^ v) & !0x58 == 0,
                _ => false,
            };
            if fetched || matches!(addr, 0xFF40 | 0xFF47..=0xFF4B | 0xFF69 | 0xFF6B) {
                let x = self.pixel_at(self.dot.saturating_add_signed(WRITE_DELAY));
                self.draw_to(if fetched { self.next_fetch(x) } else { x });
            }
        }
        if matches!(addr, 0xFF47..=0xFF49 | 0xFF69 | 0xFF6B) {
            self.colors = None;
        }
        match addr {
            0xFF40 => {
                let was_on = self.lcd_on();
                self.lcdc = v;
                if was_on && !self.lcd_on() {
                    self.ly = 0;
                    self.dot = 0;
                    self.mode = 0;
                    self.framebuffer = blank_screen(self.cgb);
                } else if !was_on && self.lcd_on() {
                    self.ly = 0;
                    self.dot = 0;
                    self.mode = 2;
                    self.first_line = true;
                    self.blank_frame = true;
                    self.window_line = 0;
                    self.window_seen_wy = false;
                    irq |= self.update_stat();
                }
            }
            0xFF41 => {
                // On the Game Boy, a STAT write acts for a moment as if
                // every source were enabled: during H-blank or V-blank, or
                // with LY=LYC, that raises the interrupt.
                if !self.cgb && self.lcd_on() {
                    self.stat = 0x58;
                    irq |= self.update_stat();
                }
                self.stat = v & 0x78;
                irq |= self.update_stat();
            }
            0xFF42 => self.scy = v,
            0xFF43 => self.scx = v,
            0xFF44 => {}
            0xFF45 => {
                self.lyc = v;
                irq |= self.update_stat();
            }
            0xFF47 => self.bgp = v,
            0xFF48 => self.obp0 = v,
            0xFF49 => self.obp1 = v,
            0xFF4A => self.wy = v,
            0xFF4B => self.wx = v,
            0xFF4F if self.cgb => self.vram_bank = v & 1,
            0xFF68 if self.cgb => self.bcps = v & 0xBF,
            0xFF69 if self.cgb => {
                self.bg_pal[(self.bcps & 0x3F) as usize] = v;
                if self.bcps & 0x80 != 0 {
                    self.bcps = 0x80 | ((self.bcps + 1) & 0x3F);
                }
            }
            0xFF6A if self.cgb => self.ocps = v & 0xBF,
            0xFF6B if self.cgb => {
                self.obj_pal[(self.ocps & 0x3F) as usize] = v;
                if self.ocps & 0x80 != 0 {
                    self.ocps = 0x80 | ((self.ocps + 1) & 0x3F);
                }
            }
            _ => {}
        }
        irq
    }

    /// Recompute the STAT interrupt line; returns `INT_STAT` on a rising edge.
    fn update_stat(&mut self) -> u8 {
        if !self.lcd_on() {
            self.stat_line = false;
            return 0;
        }
        let s = self.stat;
        let mode = self.mode();
        // The mode 2 source also fires as V-blank starts.
        let oam = mode == 2 || (self.ly == 144 && self.dot < 4);
        let line = (s & 0x40 != 0 && self.ly_reg() == self.lyc)
            || (s & 0x08 != 0 && mode == 0)
            || (s & 0x10 != 0 && mode == 1)
            || (s & 0x20 != 0 && oam);
        let rising = line && !self.stat_line;
        self.stat_line = line;
        if rising { INT_STAT } else { 0 }
    }

    /// Advance by `cycles` dots. Returns interrupt bits to raise.
    pub fn step(&mut self, cycles: u32) -> u8 {
        if !self.lcd_on() {
            return 0;
        }
        let mut irq = 0;
        self.dot += cycles;
        loop {
            match self.mode {
                2 if self.dot >= 80 => {
                    if self.ly == self.wy {
                        self.window_seen_wy = true;
                    }
                    self.start_line();
                    self.first_line = false;
                    self.mode = 3;
                }
                3 if self.dot >= 80 + self.draw_len => {
                    self.finish_line();
                    self.mode = 0;
                    self.hblank_entered = true;
                }
                0 if self.dot >= 456 => {
                    self.dot -= 456;
                    self.ly += 1;
                    if self.ly == 144 {
                        self.mode = 1;
                        irq |= INT_VBLANK;
                        self.frame_done = true;
                        self.blank_frame = false;
                    } else {
                        self.mode = 2;
                    }
                }
                1 if self.dot >= 456 => {
                    self.dot -= 456;
                    self.ly += 1;
                    if self.ly > 153 {
                        self.ly = 0;
                        self.mode = 2;
                        self.window_line = 0;
                        self.window_seen_wy = false;
                    }
                }
                _ => break,
            }
            // What only holds for the line's first dots raises its interrupt
            // even if the CPU's instruction ran past them.
            let dot = std::mem::replace(&mut self.dot, 0);
            irq |= self.update_stat();
            self.dot = dot;
        }
        irq | self.update_stat()
    }

    /// Whether the window shows on the current line from WX on. Once it
    /// does, WX no longer matters.
    fn window_on(&self) -> bool {
        let bg_enabled = self.cgb || self.lcdc & 0x01 != 0;
        self.lcdc & 0x20 != 0 && self.window_seen_wy && bg_enabled
    }

    /// OAM scan and the start of drawing: pick the line's sprites and work
    /// out how long drawing takes.
    fn start_line(&mut self) {
        let mut line = self.line.take().unwrap();
        let blank = if self.cgb {
            rgba([0xFF; 3])
        } else {
            rgba(DMG_SHADES[0])
        };
        line.bg = [0; WIDTH];
        line.rgba = [blank; WIDTH];
        line.owned = [false; WIDTH];
        line.x = 0;
        line.fine = self.scx & 7;
        // A WX below 6 starts the window before the left edge.
        line.window_wx = (self.window_on() && self.wx < 6).then_some(self.wx);
        line.window_drawn = false;

        // The first 10 sprites (in OAM order) that cover the line.
        let height: i32 = if self.lcdc & 0x04 != 0 { 16 } else { 8 };
        let ly = self.ly as i32;
        line.sprite_count = 0;
        for i in 0..40 {
            let (y, x) = (self.oam[i * 4], self.oam[i * 4 + 1]);
            let top = y as i32 - 16;
            if ly >= top && ly < top + height {
                line.sprites[line.sprite_count] = Sprite {
                    index: i as u8,
                    x,
                    y,
                };
                line.sprite_count += 1;
                if line.sprite_count == 10 {
                    break;
                }
            }
        }
        if !self.cgb {
            // DMG: lower X wins, then lower OAM index (stable sort keeps index order).
            line.sprites[..line.sprite_count].sort_by_key(|s| s.x);
        }

        // Stalls: each sprite fetch, more when the background tile it lands
        // on is mid-fetch, and the window starting. The Game Boy Color
        // fetches sprites even while they are switched off.
        let mut xs = [0u8; 10];
        for (x, s) in xs.iter_mut().zip(&line.sprites[..line.sprite_count]) {
            *x = s.x;
        }
        let xs = &mut xs[..line.sprite_count];
        xs.sort_unstable();
        line.stall_count = 0;
        let mut last_tile = None;
        let fetched = self.cgb || self.lcdc & 0x02 != 0;
        for &x in xs.iter() {
            if x >= 168 || !fetched {
                continue;
            }
            let dots = if x == 0 {
                11
            } else {
                let at = x as u32 + self.scx as u32;
                let first = last_tile != Some(at / 8);
                last_tile = Some(at / 8);
                6 + if first { 5 - (at % 8).min(5) } else { 0 }
            };
            line.stalls[line.stall_count] = ((x as u32).saturating_sub(8), dots);
            line.stall_count += 1;
        }
        if self.window_on() && self.wx < 167 {
            line.stalls[line.stall_count] = ((self.wx as u32).saturating_sub(7), 6);
            line.stall_count += 1;
        }
        line.stalls[..line.stall_count].sort_by_key(|s| s.0);
        let stalled: u32 = line.stalls[..line.stall_count].iter().map(|s| s.1).sum();
        self.draw_len = (DRAW_LEAD + line.fine as u32 + WIDTH as u32 + stalled).min(MAX_DRAW);
        self.line = Some(line);
    }

    /// How many pixels drawing has output by `dot`.
    fn pixel_at(&self, dot: u32) -> usize {
        let line = self.line.as_ref().unwrap();
        let lead = 80 + DRAW_LEAD + line.fine as u32;
        let Some(mut t) = dot.checked_sub(lead) else {
            return 0;
        };
        for &(x, dots) in &line.stalls[..line.stall_count] {
            if t <= x {
                break;
            }
            if t < x + dots {
                return x as usize;
            }
            t -= dots;
        }
        (t as usize).min(WIDTH)
    }

    /// The first pixel whose tile is fetched after pixel `x` comes out.
    fn next_fetch(&self, x: usize) -> usize {
        let fine = self.line.as_ref().unwrap().fine as usize;
        ((x + FETCH_LEAD + fine).next_multiple_of(8) - fine).min(WIDTH)
    }

    /// The end of drawing: draw the rest of the line and show it.
    fn finish_line(&mut self) {
        self.draw_to(WIDTH);
        let line = self.line.as_ref().unwrap();
        if line.window_drawn {
            self.window_line += 1;
        }
        if !self.blank_frame {
            let ly = self.ly as usize;
            let row = &mut self.framebuffer[ly * WIDTH * 4..(ly + 1) * WIDTH * 4];
            for (px, c) in row.as_chunks_mut::<4>().0.iter_mut().zip(&line.rgba) {
                *px = c.to_le_bytes();
            }
        }
    }

    /// Draw the line up to (not including) pixel `end` with the registers
    /// as they are now.
    fn draw_to(&mut self, end: usize) {
        let mut line = self.line.take().unwrap();
        if end > line.x {
            let (x0, x1) = (line.x, end);
            let (colors, obj_colors) = match self.colors {
                Some(c) => c,
                None => {
                    let c = self.palettes();
                    self.colors = Some(c);
                    c
                }
            };
            self.draw_run(&mut line, x0, x1, &colors);
            if self.lcdc & 0x02 != 0 {
                self.draw_sprites(&mut line, x0, x1, &obj_colors);
            }
            line.x = end;
        }
        self.line = Some(line);
    }

    /// Background and window for pixels `x0..x1`.
    fn draw_run(&self, line: &mut Line, x0: usize, x1: usize, colors: &[u32; 32]) {
        let bg_enabled = self.cgb || self.lcdc & 0x01 != 0;
        if !bg_enabled {
            return;
        }
        if !self.window_on() {
            line.window_wx = None;
        }
        let signed_area = self.lcdc & 0x10 == 0;
        let map = |bit: u8| if self.lcdc & bit != 0 { 0x1C00 } else { 0x1800 };
        let mut x = x0;
        while x < x1 {
            if let Some(wx) = line.window_wx {
                let px = (x as i32 + 7 - wx as i32) as u8;
                self.draw_span(
                    line,
                    colors,
                    x,
                    x1,
                    map(0x40),
                    px,
                    self.window_line,
                    signed_area,
                );
                line.window_drawn = true;
                break;
            }
            // The window starts when drawing reaches WX - 7: at the left
            // edge for a WX of 6, if it is still 6 as the first pixel comes
            // out.
            let at = (self.wx as usize).saturating_sub(7);
            let start = if self.window_on() && self.wx >= 6 && at >= x {
                at
            } else {
                WIDTH
            };
            let end = start.min(x1);
            if x < end {
                // The tile column follows SCX as it is now, the fine scroll as
                // it was when the line started.
                let px = (self.scx & 0xF8).wrapping_add((x as u8).wrapping_add(line.fine));
                let py = self.scy.wrapping_add(self.ly);
                self.draw_span(line, colors, x, end, map(0x08), px, py, signed_area);
            }
            if start < x1 {
                line.window_wx = Some(self.wx);
            }
            x = end;
        }
    }

    fn tile_row(&self, bank: usize, tile: u8, row: u8, signed_area: bool) -> (u8, u8) {
        let base = if signed_area {
            (0x1000i32 + (tile as i8 as i32) * 16) as usize
        } else {
            tile as usize * 16
        };
        let a = bank * 0x2000 + base + row as usize * 2;
        (self.vram[a], self.vram[a + 1])
    }

    fn cgb_color(pal: &[u8; 64], palette: u8, ci: u8) -> [u8; 3] {
        let i = (palette as usize * 4 + ci as usize) * 2;
        let c = pal[i] as u16 | ((pal[i + 1] as u16) << 8);
        cgb_rgb(c & 31, (c >> 5) & 31, (c >> 10) & 31)
    }

    /// RGBA (as little-endian `u32`) for all 8 palettes x 4 colours of a CGB palette memory.
    fn cgb_palettes(pal: &[u8; 64]) -> [u32; 32] {
        let mut out = [0u32; 32];
        for (i, c) in out.iter_mut().enumerate() {
            *c = rgba(Self::cgb_color(pal, (i / 4) as u8, (i % 4) as u8));
        }
        out
    }

    /// RGBA for a DMG palette register, in slots `at..at + 4`.
    fn dmg_palette(out: &mut [u32; 32], at: usize, reg: u8) {
        for ci in 0..4 {
            out[at + ci] = rgba(DMG_SHADES[((reg >> (ci * 2)) & 3) as usize]);
        }
    }

    /// Background and sprite colours for the current palette registers.
    fn palettes(&self) -> ([u32; 32], [u32; 32]) {
        if self.cgb {
            (
                Self::cgb_palettes(&self.bg_pal),
                Self::cgb_palettes(&self.obj_pal),
            )
        } else {
            let mut bg = [0u32; 32];
            Self::dmg_palette(&mut bg, 0, self.bgp);
            let mut obj = [0u32; 32];
            Self::dmg_palette(&mut obj, 0, self.obp0);
            Self::dmg_palette(&mut obj, 4, self.obp1);
            (bg, obj)
        }
    }

    /// Draw background or window pixels `x0..x1` of the line, starting at tile-map
    /// pixel (`px`, `py`) of the map at `map`. Tiles are fetched once per 8 pixels.
    #[allow(clippy::too_many_arguments)]
    fn draw_span(
        &self,
        line: &mut Line,
        colors: &[u32; 32],
        x0: usize,
        x1: usize,
        map: usize,
        mut px: u8,
        py: u8,
        signed_area: bool,
    ) {
        let mut x = x0;
        while x < x1 {
            let map_index = map + (py as usize / 8) * 32 + px as usize / 8;
            let tile = self.vram[map_index];
            let attr = if self.cgb {
                self.vram[0x2000 + map_index]
            } else {
                0
            };
            let bank = ((attr >> 3) & 1) as usize;
            let row = if attr & 0x40 != 0 {
                7 - (py & 7)
            } else {
                py & 7
            };
            let (mut lo, mut hi) = self.tile_row(bank, tile, row, signed_area);
            if attr & 0x20 == 0 {
                lo = lo.reverse_bits();
                hi = hi.reverse_bits();
            }
            // Bit n of lo/hi is now pixel n of the tile; interleave them into
            // 2-bit colour indices, pixel n at bits 2n..2n+1.
            let pixels = SPREAD[lo as usize] as u32 | (SPREAD[hi as usize] as u32) << 1;
            let pal = &colors[(attr & 7) as usize * 4..][..4];
            let prio = (attr & 0x80) >> 5; // bit 2 of `bg`
            let col = (px & 7) as usize;
            let count = (8 - col).min(x1 - x);
            for k in 0..count {
                let ci = ((pixels >> (2 * (col + k))) & 3) as usize;
                line.bg[x + k] = ci as u8 | prio;
                line.rgba[x + k] = pal[ci];
            }
            x += count;
            px = px.wrapping_add(count as u8);
        }
    }

    /// The line's sprites over pixels `x0..x1`.
    fn draw_sprites(&self, line: &mut Line, x0: usize, x1: usize, colors: &[u32; 32]) {
        let height: i32 = if self.lcdc & 0x04 != 0 { 16 } else { 8 };
        let master_bg_priority = !self.cgb || self.lcdc & 0x01 != 0;
        let ly = self.ly as i32;

        // In priority order, the first opaque sprite pixel owns the screen
        // pixel, even if the background then hides it.
        for &Sprite { index, x, y } in &line.sprites[..line.sprite_count] {
            let i = index as usize;
            let sx = x as i32 - 8;
            let sy = y as i32 - 16;
            let attr = self.oam[i * 4 + 3];
            let mut tile = self.oam[i * 4 + 2];
            if height == 16 {
                tile &= 0xFE;
            }
            // The low bits only, as on hardware: the sprite size may have
            // shrunk since the line started.
            let mut row = (ly - sy) & (height - 1);
            if attr & 0x40 != 0 {
                row = height - 1 - row;
            }
            let bank = if self.cgb {
                ((attr >> 3) & 1) as usize
            } else {
                0
            };
            let addr = bank * 0x2000 + tile as usize * 16 + row as usize * 2;
            let (lo, hi) = (self.vram[addr], self.vram[addr + 1]);
            let palette = if self.cgb { attr & 7 } else { (attr >> 4) & 1 };
            for col in 0..8i32 {
                let x = sx + col;
                if x < x0 as i32 || x >= x1 as i32 {
                    continue;
                }
                let x = x as usize;
                if line.owned[x] {
                    continue;
                }
                let bit = if attr & 0x20 != 0 { col } else { 7 - col };
                let ci = ((lo >> bit) & 1) | (((hi >> bit) & 1) << 1);
                if ci == 0 {
                    continue;
                }
                line.owned[x] = true;
                let behind = master_bg_priority
                    && line.bg[x] & 3 != 0
                    && (attr & 0x80 != 0 || (self.cgb && line.bg[x] & 4 != 0));
                if !behind {
                    line.rgba[x] = colors[(palette * 4 + ci) as usize];
                }
            }
        }
    }
}

/// `SPREAD[b]` moves bit n of `b` to bit 2n.
const SPREAD: [u16; 256] = {
    let mut t = [0u16; 256];
    let mut b = 0;
    while b < 256 {
        let mut n = 0;
        while n < 8 {
            t[b] |= (((b >> n) & 1) as u16) << (2 * n);
            n += 1;
        }
        b += 1;
    }
    t
};

/// What a switched-off screen shows: white on the Game Boy Color, the
/// lightest shade on the Game Boy.
fn blank_screen(cgb: bool) -> Vec<u8> {
    let c = if cgb { [0xFF; 3] } else { DMG_SHADES[0] };
    rgba(c).to_le_bytes().repeat(WIDTH * HEIGHT)
}

fn rgba(c: [u8; 3]) -> u32 {
    u32::from_le_bytes([c[0], c[1], c[2], 0xFF])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Line 0 on the Game Boy with one 8x8 sprite at its left edge: a tile
    /// whose rows are all black. `change` runs as drawing starts. Returns
    /// how many of the line's pixels are black.
    fn sprite_line(change: impl FnOnce(&mut Ppu)) -> usize {
        let mut p = Ppu::new(false);
        p.vram[0x10..0x20].fill(0xFF);
        p.oam[..4].copy_from_slice(&[16, 8, 1, 0]);
        p.write_reg(0xFF40, 0x93);
        // The frame after the screen turns on is blank.
        p.step(FRAME_CYCLES + 84);
        assert_eq!((p.ly, p.mode), (0, 3));
        change(&mut p);
        p.step(456);
        let black = rgba(DMG_SHADES[3]).to_le_bytes();
        let line = &p.framebuffer[..WIDTH * 4];
        line.as_chunks::<4>()
            .0
            .iter()
            .filter(|&&c| c == black)
            .count()
    }

    #[test]
    fn a_sprite_moved_while_its_line_draws_stays() {
        assert_eq!(sprite_line(|_| ()), 8);
        for y in 0..=255 {
            assert_eq!(sprite_line(|p| p.oam[0] = y), 8, "moved to y {y}");
        }
        assert_eq!(sprite_line(|p| p.oam[1] = 80), 8);
    }

    /// Line 0 of a window whose tiles are one black column, their first,
    /// over a white background: which of its pixels are black. WX is `wx`,
    /// then `then` just before the first pixel comes out.
    fn window_columns(cgb: bool, wx: u8, then: u8) -> Vec<usize> {
        let mut p = window_line(cgb, wx);
        p.write_reg(0xFF4B, then);
        black_columns(&mut p)
    }

    /// Just before the first pixel of that line comes out.
    fn window_line(cgb: bool, wx: u8) -> Ppu {
        let mut p = Ppu::new(cgb);
        p.vram[0x10..0x20].fill(0x80);
        p.vram[0x1C00..0x2000].fill(1);
        p.bg_pal[6..8].fill(0);
        p.write_reg(0xFF47, 0xFC);
        p.write_reg(0xFF4B, wx);
        p.write_reg(0xFF40, 0xF1);
        p.step(FRAME_CYCLES + 92);
        assert_eq!((p.ly, p.mode), (0, 3));
        p
    }

    /// Draw the line, and say which of its pixels are black.
    fn black_columns(p: &mut Ppu) -> Vec<usize> {
        p.step(456);
        let line = p.framebuffer[..WIDTH * 4].as_chunks::<4>().0;
        let black = if p.cgb {
            rgba([0; 3])
        } else {
            rgba(DMG_SHADES[3])
        }
        .to_le_bytes();
        (0..WIDTH).filter(|&x| line[x] == black).collect()
    }

    #[test]
    fn a_window_shows_at_every_wx() {
        for cgb in [false, true] {
            for wx in 0..=166 {
                // A tile starts at pixel WX - 7, and every 8 from there.
                let tiles = (wx as i32 - 7..WIDTH as i32).step_by(8);
                let want: Vec<usize> = tiles.filter_map(|x| x.try_into().ok()).collect();
                assert_eq!(window_columns(cgb, wx, wx), want, "WX {wx}");
            }
            // At 6 it hasn't started yet as drawing does; below, it has.
            assert_eq!(window_columns(cgb, 6, 160), [153]);
            assert_eq!(window_columns(cgb, 5, 160)[..2], [6, 14]);
        }
    }

    #[test]
    fn a_window_that_shows_ignores_wx() {
        // Black in the first column of each of its tiles, from pixel 0 on.
        let all: Vec<usize> = (0..WIDTH).step_by(8).collect();
        for cgb in [false, true] {
            for wx in [0, 60, 166, 167, 255] {
                let mut p = window_line(cgb, 7);
                p.step(60);
                p.write_reg(0xFF4B, wx);
                assert_eq!(black_columns(&mut p), all, "WX {wx}");
            }
        }
    }

    #[test]
    fn sprites_switched_off_stall_only_the_color() {
        let drawing = |cgb, lcdc| {
            let mut p = Ppu::new(cgb);
            for s in p.oam.as_chunks_mut::<4>().0 {
                s[..2].copy_from_slice(&[16, 40]);
            }
            p.write_reg(0xFF40, lcdc);
            p.step(FRAME_CYCLES + 84);
            p.draw_len
        };
        for cgb in [false, true] {
            assert!(drawing(cgb, 0x93) > drawing(cgb, 0x91) || cgb);
            assert_eq!(drawing(cgb, 0x91) > 172, cgb);
        }
    }

    /// STAT interrupts in 6 frames, stepping `cycles` dots at a time.
    fn stat_interrupts(cgb: bool, source: u8, lyc: u8, cycles: u32) -> usize {
        let mut p = Ppu::new(cgb);
        p.write_reg(0xFF45, lyc);
        p.write_reg(0xFF41, source);
        (0..6 * FRAME_CYCLES)
            .step_by(cycles as usize)
            .filter(|at| p.step(cycles.min(6 * FRAME_CYCLES - at)) & INT_STAT != 0)
            .count()
    }

    #[test]
    fn no_instruction_is_too_long_for_an_interrupt() {
        for cgb in [false, true] {
            // LY is 153 for 4 dots of its line, and a sprite scan starts
            // line 144 for as long.
            assert_eq!(stat_interrupts(cgb, 0x40, 153, 1), 6);
            let sources = [
                (0x40, 153),
                (0x40, 0),
                (0x40, 144),
                (0x20, 200),
                (0x60, 153),
            ];
            for (source, lyc) in sources {
                let all = stat_interrupts(cgb, source, lyc, 1);
                for cycles in 2..=40 {
                    let raised = stat_interrupts(cgb, source, lyc, cycles);
                    assert_eq!(raised, all, "{source:#x}, LYC {lyc}, {cycles} dots a step");
                }
            }
        }
    }
}
