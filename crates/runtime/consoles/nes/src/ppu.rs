//! The NES picture chip (2C02, NTSC).
//!
//! Timing is kept in dots: 341 per scanline, 262 scanlines, with the
//! pre-render line one dot shorter on odd frames when rendering is on.
//! The PPU is advanced lazily ([`Ppu::run_to`]) and jumps from event to
//! event instead of stepping every dot.
//!
//! Each visible line is drawn in one go at dot 1, from the scroll position
//! (`v`) the hardware holds at that point. That is exact for scroll and
//! pattern changes made between lines (the usual split-screen tricks) but not
//! for changes in the middle of a line. Sprite 0 hit is reported at the dot
//! it happens on, so games that wait for it see it on time.

use crate::cart::Cartridge;

pub const WIDTH: u32 = 256;
pub const HEIGHT: u32 = 240;
pub const DOTS_PER_LINE: u64 = 341;
pub const LINES: u64 = 262;
const PRERENDER: u16 = 261;
const VBLANK_LINE: u16 = 241;
/// Where the odd-frame dot skip looks at the rendering switch. With accesses
/// landing at the end of the CPU instruction, this is the dot that matches
/// blargg's even_odd_timing test.
const SKIP_CHECK_DOT: u16 = 338;

pub struct Ppu {
    pub ctrl: u8,
    pub mask: u8,
    vblank: bool,
    sprite0: bool,
    overflow: bool,
    oam_addr: u8,
    pub oam: [u8; 256],
    v: u16,
    t: u16,
    fine_x: u8,
    w: bool,
    read_buffer: u8,
    /// Value left on the PPU's data bus by the last register access.
    latch: u8,
    vram: Box<[u8; 0x1000]>,
    palette: [u8; 32],

    line: u16,
    dot: u16,
    odd: bool,
    /// Dots run since power-on.
    pub dots: u64,
    /// Dot on the current line where sprite 0 hit will be set, if it will.
    sprite0_dot: Option<u16>,
    /// Palette index of every pixel of the frame being drawn.
    indices: Box<[u8; 256 * 240]>,
    /// RGBA pixels of the last finished frame.
    pub frame: Vec<u8>,
    /// Set when a frame has finished (start of vblank); cleared by the machine.
    pub frame_done: bool,
    /// When the NMI output last rose (in dots), until the CPU takes the NMI.
    pub nmi_edge: Option<u64>,
    /// Reading $2002 just before vblank starts keeps the flag from being set.
    suppress_vblank: bool,
    skip_dot: bool,
    /// Whether the cartridge counts scanlines (MMC3).
    pub clock_scanlines: bool,
    rgb: [[u8; 3]; 64],
}

impl Ppu {
    /// Video memory and the palette.
    pub fn memory(&self) -> (&[u8], &[u8]) {
        (&self.vram[..], &self.palette)
    }

    pub fn new() -> Self {
        Ppu {
            ctrl: 0,
            mask: 0,
            vblank: false,
            sprite0: false,
            overflow: false,
            oam_addr: 0,
            oam: [0; 256],
            v: 0,
            t: 0,
            fine_x: 0,
            w: false,
            read_buffer: 0,
            latch: 0,
            vram: Box::new([0; 0x1000]),
            palette: [0; 32],
            line: 0,
            dot: 0,
            odd: false,
            dots: 0,
            sprite0_dot: None,
            indices: Box::new([0; 256 * 240]),
            frame: vec![0; (WIDTH * HEIGHT * 4) as usize],
            frame_done: false,
            nmi_edge: None,
            suppress_vblank: false,
            skip_dot: false,
            clock_scanlines: false,
            rgb: crate::palette::ntsc(),
        }
    }

    fn rendering(&self) -> bool {
        self.mask & 0x18 != 0
    }

    /// The NMI output: high while in vblank with NMIs enabled.
    pub fn nmi_line(&self) -> bool {
        self.vblank && self.ctrl & 0x80 != 0
    }

    /// Dots until the next point where the PPU changes something the CPU can
    /// see without reading a register (vblank start, which raises NMI).
    /// The PPU time (dots since power-on) at which vblank next starts.
    pub fn next_vblank_dot(&self) -> u64 {
        let here = self.line as u64 * DOTS_PER_LINE + self.dot as u64;
        let target = VBLANK_LINE as u64 * DOTS_PER_LINE + 1;
        self.dots
            + if here < target {
                target - here
            } else {
                // Past it: the next frame's (ignoring the odd-frame skip, which
                // only makes this an underestimate by one).
                LINES * DOTS_PER_LINE - here + target - 1
            }
    }

    /// No MMC3 scanline clock can bring the counter to its IRQ before this
    /// PPU time, when `n` more clocks are needed (a lower bound).
    pub fn scanline_clock_bound(&self, n: u32) -> u64 {
        if !self.clock_scanlines {
            return u64::MAX;
        }
        // The next clock is at dot 4 of a line at the earliest; the pre-render
        // line can clock twice, so count one line per clock after the second.
        let next = if self.dot < 4 {
            self.dots + (4 - self.dot as u64)
        } else {
            self.dots + (DOTS_PER_LINE - self.dot as u64) + 4
        };
        let next = if self.dot < 324 && self.dot >= 4 {
            self.dots + 1
        } else {
            next
        };
        next + n.saturating_sub(2) as u64 * DOTS_PER_LINE
    }

    /// Run until `dots` dots have passed since power-on.
    pub fn run_to(&mut self, dots: u64, cart: &mut Cartridge) {
        while self.dots < dots {
            let next = self.next_event();
            let step = (next - self.dot) as u64;
            let left = dots - self.dots;
            if step > left {
                self.dot += left as u16;
                self.dots = dots;
                return;
            }
            self.dot = next;
            self.dots += step;
            self.event(cart);
        }
    }

    /// The next dot on this line where something happens (341 ends the line).
    fn next_event(&self) -> u16 {
        let d = self.dot;
        let mut events: [u16; 7] = [341; 7];
        let visible = self.line < 240;
        if self.line == VBLANK_LINE || self.line == PRERENDER || visible {
            events[0] = 1;
        }
        if visible || self.line == PRERENDER {
            events[1] = 256;
            events[2] = 257;
        }
        if self.line == PRERENDER {
            events[3] = 280;
            events[4] = if self.skip_dot { 340 } else { SKIP_CHECK_DOT };
        }
        if let Some(s) = self.sprite0_dot {
            events[5] = s;
        }
        if self.clock_scanlines && (visible || self.line == PRERENDER) {
            events[6] = self
                .a12_dots()
                .into_iter()
                .filter(|&e| e > d)
                .min()
                .unwrap_or(341);
        }
        events.into_iter().filter(|&e| e > d).min().unwrap_or(341)
    }

    /// Dots on this line where PPU address line A12 rises in a way MMC3
    /// cartridges count (after a long enough low stretch). With sprite
    /// patterns at $1000 (the usual setup) that is the sprite fetches at dot
    /// 260. With only the background at $1000, it is the prefetch for the next
    /// line at dot 324, plus the first background fetch of the pre-render
    /// line at dot 4, which follows the quiet of vblank.
    fn a12_dots(&self) -> [u16; 2] {
        let bg_high = self.ctrl & 0x10 != 0;
        let sprites_high = self.ctrl & 0x08 != 0 || self.ctrl & 0x20 != 0;
        if bg_high && !sprites_high {
            if self.line == PRERENDER {
                [4, 324]
            } else {
                [324, 324]
            }
        } else {
            [260, 260]
        }
    }

    fn event(&mut self, cart: &mut Cartridge) {
        let rendering = self.rendering();
        if self.clock_scanlines
            && rendering
            && (self.line < 240 || self.line == PRERENDER)
            && self.a12_dots().contains(&self.dot)
        {
            // A12 rises for this fetch and falls again a few dots later.
            cart.ppu_bus(0, self.dots.saturating_sub(9));
            cart.ppu_bus(0x1000, self.dots);
            cart.ppu_bus(0, self.dots + 8);
        }
        match (self.line, self.dot) {
            (_, 341) => {
                self.dot = 0;
                self.line += 1;
                if self.line == LINES as u16 {
                    self.line = 0;
                    self.odd = !self.odd;
                }
            }
            (l, 1) if l < 240 => self.draw_line(cart),
            (VBLANK_LINE, 1) => {
                if !std::mem::take(&mut self.suppress_vblank) {
                    let before = self.nmi_line();
                    self.vblank = true;
                    self.nmi_changed(before);
                }
                self.finish_frame();
            }
            (PRERENDER, 1) => {
                let before = self.nmi_line();
                self.vblank = false;
                self.nmi_changed(before);
                self.sprite0 = false;
                self.overflow = false;
            }
            (_, 256) if rendering => self.increment_y(),
            (_, 257) if rendering => {
                // Copy horizontal scroll from t.
                self.v = (self.v & !0x041F) | (self.t & 0x041F);
                // Fetching the next line's sprites clears OAMADDR.
                self.oam_addr = 0;
            }
            (PRERENDER, 280) if rendering => {
                // Copy vertical scroll from t (the hardware does it over dots 280-304).
                self.v = (self.v & !0x7BE0) | (self.t & 0x7BE0);
            }
            (PRERENDER, SKIP_CHECK_DOT) if !self.skip_dot => {
                // Odd frames skip the last dot of the pre-render line when
                // rendering is on.
                self.skip_dot = self.odd && rendering;
            }
            (PRERENDER, 340) if self.skip_dot => {
                self.skip_dot = false;
                self.dot = 341;
                self.event(cart);
            }
            _ => {}
        }
        if self.sprite0_dot == Some(self.dot) {
            self.sprite0 = true;
            self.sprite0_dot = None;
        }
    }

    /// Note a change of the NMI output. A rise is an edge for the CPU; a fall
    /// within the same CPU cycle as the rise cancels it before the CPU sees it.
    fn nmi_changed(&mut self, before: bool) {
        let now = self.nmi_line();
        if now && !before {
            self.nmi_edge = Some(self.dots);
        } else if before
            && !now
            && let Some(t) = self.nmi_edge
            && self.dots - t < 2
        {
            self.nmi_edge = None;
        }
    }

    fn increment_y(&mut self) {
        let mut v = self.v;
        if v & 0x7000 != 0x7000 {
            v += 0x1000;
        } else {
            v &= !0x7000;
            let mut y = (v & 0x03E0) >> 5;
            if y == 29 {
                y = 0;
                v ^= 0x0800;
            } else if y == 31 {
                y = 0;
            } else {
                y += 1;
            }
            v = (v & !0x03E0) | (y << 5);
        }
        self.v = v;
    }

    // ---- memory ----

    fn read_mem(&self, addr: u16, cart: &Cartridge) -> u8 {
        let a = addr & 0x3FFF;
        match a {
            0..=0x1FFF => cart.chr_read(a),
            0x2000..=0x3EFF => self.vram[cart.nametable_index(a)],
            _ => self.palette[palette_index(a)],
        }
    }

    fn write_mem(&mut self, addr: u16, v: u8, cart: &mut Cartridge) {
        let a = addr & 0x3FFF;
        match a {
            0..=0x1FFF => cart.chr_write(a, v),
            0x2000..=0x3EFF => self.vram[cart.nametable_index(a)] = v,
            _ => self.palette[palette_index(a)] = v & 0x3F,
        }
    }

    // ---- CPU registers ($2000-$2007) ----

    pub fn read_register(&mut self, reg: u16, cart: &mut Cartridge) -> u8 {
        let v = match reg & 7 {
            2 => {
                let s = (self.vblank as u8) << 7
                    | (self.sprite0 as u8) << 6
                    | (self.overflow as u8) << 5
                    | (self.latch & 0x1F);
                if self.line == VBLANK_LINE && self.dot == 0 {
                    // One dot before vblank: the flag reads clear and will not be set.
                    self.suppress_vblank = true;
                }
                let before = self.nmi_line();
                self.vblank = false;
                self.nmi_changed(before);
                self.w = false;
                s
            }
            4 => self.oam[self.oam_addr as usize],
            7 => {
                let addr = self.v & 0x3FFF;
                let v = if addr >= 0x3F00 {
                    // Palette reads are immediate; the buffer gets the nametable byte underneath.
                    self.read_buffer = self.read_mem(addr - 0x1000, cart);
                    (self.palette[palette_index(addr)] & 0x3F) | (self.latch & 0xC0)
                } else {
                    let b = self.read_buffer;
                    self.read_buffer = self.read_mem(addr, cart);
                    b
                };
                self.increment_v();
                if self.clock_scanlines {
                    cart.ppu_bus(self.v, self.dots);
                }
                v
            }
            _ => self.latch,
        };
        self.latch = v;
        v
    }

    pub fn write_register(&mut self, reg: u16, v: u8, cart: &mut Cartridge) {
        self.latch = v;
        match reg & 7 {
            0 => {
                let before = self.nmi_line();
                self.ctrl = v;
                self.nmi_changed(before);
                self.t = (self.t & !0x0C00) | ((v as u16 & 3) << 10);
            }
            1 => self.mask = v,
            3 => self.oam_addr = v,
            4 => self.write_oam(v),
            5 => {
                if !self.w {
                    self.t = (self.t & !0x001F) | (v as u16 >> 3);
                    self.fine_x = v & 7;
                } else {
                    self.t = (self.t & !0x73E0) | ((v as u16 & 7) << 12) | ((v as u16 >> 3) << 5);
                }
                self.w = !self.w;
            }
            6 => {
                if !self.w {
                    self.t = (self.t & 0x00FF) | ((v as u16 & 0x3F) << 8);
                } else {
                    self.t = (self.t & 0xFF00) | v as u16;
                    self.v = self.t;
                    if self.clock_scanlines {
                        cart.ppu_bus(self.v, self.dots);
                    }
                }
                self.w = !self.w;
            }
            7 => {
                self.write_mem(self.v, v, cart);
                self.increment_v();
                if self.clock_scanlines {
                    cart.ppu_bus(self.v, self.dots);
                }
            }
            _ => {}
        }
    }

    fn increment_v(&mut self) {
        let step = if self.ctrl & 4 != 0 { 32 } else { 1 };
        self.v = (self.v + step) & 0x7FFF;
    }

    /// The console's nametable memory, for tests and tools.
    pub fn vram(&self) -> &[u8] {
        &self.vram[..]
    }

    /// OAM DMA writes go through $2004.
    pub fn write_oam(&mut self, v: u8) {
        self.oam[self.oam_addr as usize] = v;
        self.oam_addr = self.oam_addr.wrapping_add(1);
    }

    // ---- drawing ----

    fn draw_line(&mut self, cart: &Cartridge) {
        let y = self.line as usize;
        let row = &mut [0u8; 256];
        let mut opaque_bg = [false; 256];
        let show_bg = self.mask & 0x08 != 0;
        let show_sp = self.mask & 0x10 != 0;

        if show_bg {
            let mut v = self.v;
            let fine_y = (v >> 12) & 7;
            let table = if self.ctrl & 0x10 != 0 { 0x1000 } else { 0 };
            let mut x = 0i32 - self.fine_x as i32;
            while x < 256 {
                let nt = 0x2000 | (v & 0x0FFF);
                let tile = self.read_mem(nt, cart) as u16;
                let at_addr = 0x23C0 | (v & 0x0C00) | ((v >> 4) & 0x38) | ((v >> 2) & 0x07);
                let at = self.read_mem(at_addr, cart);
                let shift = ((v >> 4) & 4) | (v & 2);
                let pal = (at >> shift) & 3;
                let lo = self.read_mem(table + tile * 16 + fine_y, cart);
                let hi = self.read_mem(table + tile * 16 + fine_y + 8, cart);
                for i in 0..8 {
                    let px = x + i;
                    if (0..256).contains(&px) {
                        let bit = 7 - i;
                        let c = ((lo >> bit) & 1) | (((hi >> bit) & 1) << 1);
                        let px = px as usize;
                        if c != 0 {
                            row[px] = pal << 2 | c;
                            opaque_bg[px] = true;
                        }
                    }
                }
                x += 8;
                // Coarse X increment, wrapping into the next nametable.
                if v & 0x1F == 31 {
                    v = (v & !0x1F) ^ 0x0400;
                } else {
                    v += 1;
                }
            }
            if self.mask & 0x02 == 0 {
                for px in 0..8 {
                    row[px] = 0;
                    opaque_bg[px] = false;
                }
            }
        }

        if show_sp && y > 0 {
            self.draw_sprites(y, row, &opaque_bg, show_bg, cart);
        }

        let base = y * 256;
        self.indices[base..base + 256].copy_from_slice(row);
    }

    fn draw_sprites(
        &mut self,
        y: usize,
        row: &mut [u8; 256],
        opaque_bg: &[bool; 256],
        show_bg: bool,
        cart: &Cartridge,
    ) {
        let tall = self.ctrl & 0x20 != 0;
        let h = if tall { 16 } else { 8 };
        // Sprites are evaluated on the line before, so OAM Y is one line early.
        let mut found = [0usize; 8];
        let mut count = 0;
        for i in 0..64 {
            let sy = self.oam[i * 4] as usize + 1;
            if y >= sy && y < sy + h {
                if count == 8 {
                    self.overflow = true;
                    break;
                }
                found[count] = i;
                count += 1;
            }
        }
        let mut drawn = [false; 256];
        for &i in &found[..count] {
            let o = &self.oam[i * 4..i * 4 + 4];
            let (sy, tile, attr, sx) = (o[0] as usize + 1, o[1] as u16, o[2], o[3] as usize);
            let mut r = (y - sy) as u16;
            if attr & 0x80 != 0 {
                r = h as u16 - 1 - r;
            }
            let addr = if tall {
                let table = (tile & 1) * 0x1000;
                let t = (tile & 0xFE) + (r >> 3);
                table + t * 16 + (r & 7)
            } else {
                let table = if self.ctrl & 0x08 != 0 { 0x1000 } else { 0 };
                table + tile * 16 + r
            };
            let lo = self.read_mem(addr, cart);
            let hi = self.read_mem(addr + 8, cart);
            for col in 0..8 {
                let px = sx + col;
                if px >= 256 {
                    break;
                }
                let bit = if attr & 0x40 != 0 { col } else { 7 - col };
                let c = ((lo >> bit) & 1) | (((hi >> bit) & 1) << 1);
                if c == 0 || (px < 8 && self.mask & 0x04 == 0) {
                    continue;
                }
                if i == 0
                    && show_bg
                    && opaque_bg[px]
                    && px != 255
                    && !self.sprite0
                    && self.sprite0_dot.is_none()
                {
                    // The pixel at x comes out at dot x + 1; the flag is visible then.
                    self.sprite0_dot = Some(px as u16 + 2);
                }
                if drawn[px] {
                    continue;
                }
                drawn[px] = true;
                if attr & 0x20 == 0 || !opaque_bg[px] {
                    row[px] = 0x10 | (attr & 3) << 2 | c;
                }
            }
        }
    }

    fn finish_frame(&mut self) {
        let grey = if self.mask & 1 != 0 { 0x30 } else { 0x3F };
        for (i, &p) in self.indices.iter().enumerate() {
            // Transparent pixels show the backdrop colour.
            let idx = if p & 3 == 0 { 0 } else { p as usize };
            let c = self.rgb[(self.palette[idx] & grey) as usize];
            self.frame[i * 4..i * 4 + 4].copy_from_slice(&[c[0], c[1], c[2], 255]);
        }
        self.frame_done = true;
    }
}

impl Default for Ppu {
    fn default() -> Self {
        Self::new()
    }
}

fn palette_index(addr: u16) -> usize {
    let i = addr as usize & 0x1F;
    // $3F10/$3F14/$3F18/$3F1C mirror the backdrop entries.
    if i & 0x13 == 0x10 { i & 0x0F } else { i }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rendering_clears_the_sprite_address() {
        let mut rom = b"NES\x1A\x01\x01".to_vec();
        rom.resize(16 + 0x4000 + 0x2000, 0);
        let mut cart = Cartridge::new(&rom).unwrap();
        for (mask, left) in [(0x00, 0x42), (0x08, 0), (0x10, 0)] {
            let mut ppu = Ppu::new();
            ppu.write_register(1, mask, &mut cart);
            ppu.write_register(3, 0x42, &mut cart);
            ppu.run_to(250, &mut cart);
            assert_eq!(ppu.oam_addr, 0x42);
            ppu.run_to(300, &mut cart);
            assert_eq!(ppu.oam_addr, left, "mask {mask:#x}");
        }
    }
}
