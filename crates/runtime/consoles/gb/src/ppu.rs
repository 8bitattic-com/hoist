//! Picture processing unit: a scanline renderer for DMG and CGB modes.
//!
//! Timing is per scanline (456 dots): OAM scan 80 dots, drawing 172, H-blank
//! the rest. The line is rendered in one go when drawing ends. That is
//! accurate enough for games that change registers between lines (Pokémon
//! does), but not for mid-line raster effects.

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
    window_line: u8,
    window_seen_wy: bool,
    stat_line: bool,
    /// Background and sprite palettes as RGBA, rebuilt after a palette write.
    colors: Option<([u32; 32], [u32; 32])>,
    /// RGBA8888, `WIDTH * HEIGHT * 4` bytes.
    pub framebuffer: Vec<u8>,
    /// Set when the PPU enters V-blank; cleared by the machine.
    pub frame_done: bool,
    /// Set when the PPU enters H-blank on a visible line; cleared by the machine (for HDMA).
    pub hblank_entered: bool,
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
            window_line: 0,
            window_seen_wy: false,
            stat_line: false,
            colors: None,
            framebuffer: blank_screen(cgb),
            frame_done: false,
            hblank_entered: false,
        }
    }

    pub fn lcd_on(&self) -> bool {
        self.lcdc & 0x80 != 0
    }

    pub fn mode(&self) -> u8 {
        self.mode
    }

    /// Dots until the next mode change, the only points where the PPU raises
    /// interrupts, renders a line or starts V-blank. `u32::MAX` while the LCD is off.
    pub fn dots_to_event(&self) -> u32 {
        if !self.lcd_on() {
            return u32::MAX;
        }
        let at: u32 = match self.mode {
            2 => 80,
            3 => 252,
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
                let coincidence = ((self.ly == self.lyc) as u8) << 2;
                let mode = if self.lcd_on() { self.mode } else { 0 };
                0x80 | (self.stat & 0x78) | coincidence | mode
            }
            0xFF42 => self.scy,
            0xFF43 => self.scx,
            0xFF44 => self.ly,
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
                    self.window_line = 0;
                    self.window_seen_wy = false;
                    irq |= self.update_stat();
                }
            }
            0xFF41 => {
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
        let line = (s & 0x40 != 0 && self.ly == self.lyc)
            || (s & 0x08 != 0 && self.mode == 0)
            || (s & 0x10 != 0 && self.mode == 1)
            || (s & 0x20 != 0 && self.mode == 2);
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
                    self.mode = 3;
                }
                3 if self.dot >= 252 => {
                    self.render_line();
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
            irq |= self.update_stat();
        }
        irq | self.update_stat()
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

    fn render_line(&mut self) {
        let ly = self.ly;
        if ly as usize >= HEIGHT {
            return;
        }
        let mut line = Line {
            bg: [0; WIDTH],
            rgba: [rgba(DMG_SHADES[0]); WIDTH],
        };

        let bg_enabled = self.cgb || self.lcdc & 0x01 != 0;
        let window_on =
            self.lcdc & 0x20 != 0 && self.window_seen_wy && self.wx <= 166 && bg_enabled;
        let signed_area = self.lcdc & 0x10 == 0;
        let (colors, obj_colors) = match self.colors {
            Some(c) => c,
            None => {
                let c = self.palettes();
                self.colors = Some(c);
                c
            }
        };

        if bg_enabled {
            // The window covers x >= WX - 7 when it is on.
            let wx_start = if window_on {
                (self.wx as usize).saturating_sub(7)
            } else {
                WIDTH
            };
            let bg_map = if self.lcdc & 0x08 != 0 {
                0x1C00
            } else {
                0x1800
            };
            self.draw_span(
                &mut line,
                &colors,
                0,
                wx_start,
                bg_map,
                self.scx,
                self.scy.wrapping_add(ly),
                signed_area,
            );
            if wx_start < WIDTH {
                let win_map = if self.lcdc & 0x40 != 0 {
                    0x1C00
                } else {
                    0x1800
                };
                let px = (wx_start as i32 + 7 - self.wx as i32) as u8;
                self.draw_span(
                    &mut line,
                    &colors,
                    wx_start,
                    WIDTH,
                    win_map,
                    px,
                    self.window_line,
                    signed_area,
                );
                self.window_line += 1;
            }
        }

        if self.lcdc & 0x02 != 0 {
            self.render_sprites(ly, &mut line, &obj_colors);
        }

        let row = &mut self.framebuffer[ly as usize * WIDTH * 4..(ly as usize + 1) * WIDTH * 4];
        for (px, c) in row.as_chunks_mut::<4>().0.iter_mut().zip(&line.rgba) {
            *px = c.to_le_bytes();
        }
    }

    fn render_sprites(&self, ly: u8, line: &mut Line, colors: &[u32; 32]) {
        let height: i32 = if self.lcdc & 0x04 != 0 { 16 } else { 8 };
        let mut sprites = [0usize; 10];
        let mut count = 0;
        for i in 0..40 {
            let y = self.oam[i * 4] as i32 - 16;
            if (ly as i32) >= y && (ly as i32) < y + height {
                sprites[count] = i;
                count += 1;
                if count == 10 {
                    break;
                }
            }
        }
        let sprites = &mut sprites[..count];
        if !self.cgb {
            // DMG: lower X wins, then lower OAM index (stable sort keeps index order).
            sprites.sort_by_key(|&i| self.oam[i * 4 + 1]);
        }
        let master_bg_priority = !self.cgb || self.lcdc & 0x01 != 0;

        // In priority order, the first opaque sprite pixel owns the screen
        // pixel, even if the background then hides it.
        let mut owned = [false; WIDTH];
        for &i in sprites.iter() {
            let sx = self.oam[i * 4 + 1] as i32 - 8;
            let sy = self.oam[i * 4] as i32 - 16;
            let attr = self.oam[i * 4 + 3];
            let mut tile = self.oam[i * 4 + 2];
            if height == 16 {
                tile &= 0xFE;
            }
            let mut row = ly as i32 - sy;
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
                if !(0..WIDTH as i32).contains(&x) {
                    continue;
                }
                let x = x as usize;
                if owned[x] {
                    continue;
                }
                let bit = if attr & 0x20 != 0 { col } else { 7 - col };
                let ci = ((lo >> bit) & 1) | (((hi >> bit) & 1) << 1);
                if ci == 0 {
                    continue;
                }
                owned[x] = true;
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

/// One line being drawn: background colour indices and priority (for
/// sprites), and the final colours.
struct Line {
    /// Background colour index (bits 0-1) and CGB priority attribute (bit 2).
    bg: [u8; WIDTH],
    rgba: [u32; WIDTH],
}

/// What a switched-off screen shows: white on the Game Boy Color, the
/// lightest shade on the Game Boy.
fn blank_screen(cgb: bool) -> Vec<u8> {
    let c = if cgb { [0xFF; 3] } else { DMG_SHADES[0] };
    rgba(c).to_le_bytes().repeat(WIDTH * HEIGHT)
}

fn rgba(c: [u8; 3]) -> u32 {
    u32::from_le_bytes([c[0], c[1], c[2], 0xFF])
}
