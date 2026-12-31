//! The NES picture chip (2C02, NTSC, and 2C07, PAL).
//!
//! Timing is kept in dots: 341 per scanline, 262 scanlines (PAL 312), the last
//! of them the pre-render line. That is one dot shorter on NTSC's odd frames
//! when rendering is on.
//! The PPU is advanced lazily ([`Ppu::run_to`]) and jumps from event to
//! event instead of stepping every dot.
//!
//! Each visible line is drawn in one go at dot 1, from the scroll position
//! (`v`) the hardware holds at that point. That is exact for scroll and
//! pattern changes made between lines (the usual split-screen tricks) but not
//! for changes in the middle of a line. Sprite 0 hit is reported at the dot
//! it happens on, so games that wait for it see it on time.

use crate::cart::Cartridge;
use crate::mmc5::TileFetch;
use crate::region::Region;

pub const WIDTH: u32 = 256;
pub const HEIGHT: u32 = 240;
pub const DOTS_PER_LINE: u64 = 341;
const VBLANK_LINE: u16 = 241;
/// Where the odd-frame dot skip looks at the rendering switch. With accesses
/// landing at the end of the CPU instruction, this is the dot that matches
/// blargg's even_odd_timing test.
const SKIP_CHECK_DOT: u16 = 338;
/// Where an MMC5 sees that a line has started: at its first attribute fetch,
/// which follows the same nametable byte fetched three times in a row.
const LINE_STARTS: u16 = 4;
/// Where on line 240 it sees that there are no more, after three CPU cycles
/// without a fetch.
const FRAME_ENDS: u16 = 9;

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
    /// Whether the cartridge has a hand in the fetches
    /// ([`Cartridge::watches_fetches`]).
    pub watched: bool,
    /// Whether it is told where the lines start and end (MMC5).
    pub tells_lines: bool,
    region: Region,
    /// The last line of a frame, before the first that shows.
    prerender: u16,
    rgb: [[u8; 3]; 64],
}

/// A line as it is drawn, with room for what sticks out of the picture of a
/// tile at either end. A transparent pixel is 0.
struct Row([u8; Row::LEN]);

impl Row {
    const START: usize = 8;
    const LEN: usize = Self::START + 256 + 8;

    /// What shows.
    fn pixels(&mut self) -> &mut [u8; 256] {
        self.0[Self::START..].first_chunk_mut().unwrap()
    }
}

impl Ppu {
    /// Video memory and the palette.
    pub fn memory(&self) -> (&[u8], &[u8]) {
        (&self.vram[..], &self.palette)
    }

    pub fn new() -> Self {
        Ppu::of(Region::Ntsc)
    }

    /// The chip of a console from `region`.
    pub fn of(region: Region) -> Self {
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
            watched: false,
            tells_lines: false,
            region,
            prerender: region.lines() - 1,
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

    /// The PPU time (dots since power-on) at which vblank next starts, and
    /// can raise an NMI.
    pub fn next_vblank_dot(&self) -> u64 {
        let here = self.line as u64 * DOTS_PER_LINE + self.dot as u64;
        let target = VBLANK_LINE as u64 * DOTS_PER_LINE + 1;
        self.dots
            + if here < target {
                target - here
            } else {
                // Past it: the next frame's (ignoring the odd-frame skip, which
                // only makes this an underestimate by one).
                self.region.lines() as u64 * DOTS_PER_LINE - here + target - 1
            }
    }

    /// No MMC3 scanline clock can bring the counter to its IRQ before this
    /// PPU time, when `n` more clocks are needed (a lower bound), nor can an
    /// MMC5's lines, when `n` more must start.
    pub fn scanline_clock_bound(&self, n: u32) -> u64 {
        if self.tells_lines {
            let next = (LINE_STARTS + DOTS_PER_LINE as u16 - self.dot) as u64;
            let next = if self.dot < LINE_STARTS {
                next - DOTS_PER_LINE
            } else {
                next
            };
            // The line odd frames cut short may be on the way.
            return self.dots + next + n.saturating_sub(1) as u64 * DOTS_PER_LINE - 1;
        }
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
        let prerender = self.line == self.prerender;
        if self.line == VBLANK_LINE || prerender || visible {
            events[0] = 1;
        }
        if visible || prerender {
            events[1] = 256;
            events[2] = 257;
        }
        if prerender {
            events[3] = 280;
            events[4] = if self.skip_dot { 340 } else { SKIP_CHECK_DOT };
        }
        if let Some(s) = self.sprite0_dot {
            events[5] = s;
        }
        if self.clock_scanlines && (visible || prerender) {
            events[6] = self
                .a12_dots()
                .into_iter()
                .filter(|&e| e > d)
                .min()
                .unwrap_or(341);
        }
        if self.watched && self.line <= 240 {
            events[0] = 1;
            if self.tells_lines {
                events[6] = if visible { LINE_STARTS } else { FRAME_ENDS };
            }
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
            if self.line == self.prerender {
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
        let prerender = self.line == self.prerender;
        if self.clock_scanlines
            && rendering
            && (self.line < 240 || prerender)
            && self.a12_dots().contains(&self.dot)
        {
            // A12 rises for this fetch and falls again a few dots later.
            cart.ppu_bus(0, self.dots.saturating_sub(9));
            cart.ppu_bus(0x1000, self.dots);
            cart.ppu_bus(0, self.dots + 8);
        }
        if self.tells_lines {
            match (self.line, self.dot) {
                (0..240, LINE_STARTS) if rendering => cart.line_starts(self.dots),
                (240, FRAME_ENDS) => cart.frame_ends(),
                _ => {}
            }
        }
        match (self.line, self.dot) {
            (_, 341) => {
                self.dot = 0;
                self.line += 1;
                if self.line == self.region.lines() {
                    self.line = 0;
                    self.odd = !self.odd;
                }
            }
            (l, 1) if l < 240 && !self.watched => self.draw_line::<false>(cart),
            (l, 1) if l < 240 => self.draw_line::<true>(cart),
            (240, 1) if rendering => {
                // Line 239 ended with the fetches for a line nobody sees.
                self.fetch_sprites(240, cart);
            }
            (VBLANK_LINE, 1) => {
                if !std::mem::take(&mut self.suppress_vblank) {
                    let before = self.nmi_line();
                    self.vblank = true;
                    self.nmi_changed(before);
                }
                self.finish_frame();
            }
            (_, 1) if prerender => {
                let before = self.nmi_line();
                self.vblank = false;
                self.nmi_changed(before);
                self.sprite0 = false;
                self.overflow = false;
                if self.watched && rendering {
                    // This line fetches a background too, but shows nothing.
                    self.draw_background::<true>(cart, &mut Row([0; Row::LEN]));
                }
            }
            (_, 256) if rendering => self.increment_y(),
            (_, 257) if rendering => {
                // Copy horizontal scroll from t.
                self.v = (self.v & !0x041F) | (self.t & 0x041F);
                // Fetching the next line's sprites clears OAMADDR.
                self.oam_addr = 0;
            }
            (_, 280) if prerender && rendering => {
                // Copy vertical scroll from t (the hardware does it over dots 280-304).
                self.v = (self.v & !0x7BE0) | (self.t & 0x7BE0);
            }
            (_, SKIP_CHECK_DOT) if prerender && !self.skip_dot => {
                // NTSC's odd frames skip the last dot of the pre-render line when
                // rendering is on.
                self.skip_dot = self.odd && rendering && self.region == Region::Ntsc;
            }
            (_, 340) if prerender && self.skip_dot => {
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

    /// Whether sprites are 8x16.
    fn tall(&self) -> bool {
        self.ctrl & 0x20 != 0
    }

    fn read_mem(&self, addr: u16, cart: &Cartridge) -> u8 {
        let a = addr & 0x3FFF;
        match a {
            0..=0x3EFF => cart.ppu_read(&self.vram[..], a, self.tall()),
            _ => self.palette[palette_index(a)],
        }
    }

    fn write_mem(&mut self, addr: u16, v: u8, cart: &mut Cartridge) {
        let a = addr & 0x3FFF;
        let tall = self.tall();
        match a {
            0..=0x3EFF => cart.ppu_write(&mut self.vram[..], a, v, tall),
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
                    if self.watched && addr < 0x2000 {
                        cart.fetched(addr);
                    }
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
            1 => {
                self.mask = v;
                if self.tells_lines && !self.rendering() {
                    cart.frame_ends();
                }
            }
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

    /// The palette index of every pixel drawn so far.
    #[cfg(test)]
    pub(crate) fn indices(&self) -> &[u8] {
        &self.indices[..]
    }

    /// OAM DMA writes go through $2004.
    pub fn write_oam(&mut self, v: u8) {
        self.oam[self.oam_addr as usize] = v;
        self.oam_addr = self.oam_addr.wrapping_add(1);
    }

    // ---- drawing ----

    /// Both bytes of a tile's row.
    fn pattern<const WATCHED: bool>(&self, addr: u16, cart: &mut Cartridge) -> (u8, u8) {
        let row = (cart.chr_read(addr), cart.chr_read(addr + 8));
        if WATCHED {
            cart.fetched(addr + 8);
        }
        row
    }

    /// Draw the line. A `WATCHED` chip makes every fetch the hardware does
    /// for it, in the hardware's order: the sprites, at the end of the line
    /// before, then the background.
    fn draw_line<const WATCHED: bool>(&mut self, cart: &mut Cartridge) {
        let y = self.line as usize;
        let show_bg = self.mask & 0x08 != 0;
        let show_sp = self.mask & 0x10 != 0;
        let ahead = if WATCHED && self.rendering() && y > 0 {
            self.fetch_sprites(y, cart)
        } else {
            [(0, 0); 8]
        };

        let mut row = Row([0; Row::LEN]);
        // The chip fetches both if it shows either.
        if show_bg || WATCHED && self.rendering() {
            self.draw_background::<WATCHED>(cart, &mut row);
            let hidden = match (show_bg, self.mask & 0x02 != 0) {
                (false, _) => 256,
                (true, false) => 8,
                (true, true) => 0,
            };
            row.pixels()[..hidden].fill(0);
        }
        let row = row.pixels();
        if show_sp && y > 0 {
            self.draw_sprites::<WATCHED>(y, row, show_bg, cart, &ahead);
        }

        let base = y * 256;
        self.indices[base..base + 256].copy_from_slice(row);
    }

    /// The background's pixels, from the scroll position.
    fn draw_background<const WATCHED: bool>(&self, cart: &mut Cartridge, row: &mut Row) {
        let mut v = self.v;
        let fine_y = (v >> 12) & 7;
        let table = if self.ctrl & 0x10 != 0 { 0x1000 } else { 0 };
        // The hardware fetches 34 tiles, whatever is seen of the last two.
        let columns = match (WATCHED, self.fine_x) {
            (true, _) => 34,
            (false, 0) => 32,
            (false, _) => 33,
        };
        for column in 0..columns {
            let given = WATCHED.then(|| TileFetch {
                column,
                line: self.line,
                v,
                table,
                tall: self.tall(),
            });
            let given = given.and_then(|f| cart.mmc5_tile(&self.vram[..], &f));
            let (pal, lo, hi) = given.unwrap_or_else(|| {
                let tile = cart.nametable_read(&self.vram[..], v) as u16;
                let at_addr = 0x23C0 | (v & 0x0C00) | ((v >> 4) & 0x38) | ((v >> 2) & 0x07);
                let at = cart.nametable_read(&self.vram[..], at_addr);
                let shift = ((v >> 4) & 4) | (v & 2);
                let (lo, hi) = self.pattern::<WATCHED>(table + tile * 16 + fine_y, cart);
                ((at >> shift) & 3, lo, hi)
            });
            let at = Row::START - self.fine_x as usize + column as usize * 8;
            let shows = lo | hi != 0;
            if let Some(pixels) = row.0.get_mut(at..at + 8).filter(|_| shows) {
                for (i, p) in pixels.iter_mut().enumerate() {
                    let bit = 7 - i;
                    let c = ((lo >> bit) & 1) | (((hi >> bit) & 1) << 1);
                    *p = if c != 0 { pal << 2 | c } else { 0 };
                }
            }
            // Coarse X increment, wrapping into the next nametable.
            if v & 0x1F == 31 {
                v = (v & !0x1F) ^ 0x0400;
            } else {
                v += 1;
            }
        }
    }

    /// The places in OAM of the first eight sprites on line `y`, how many
    /// there are, and whether there are more.
    fn sprites_on(&self, y: usize) -> ([usize; 8], usize, bool) {
        let h = if self.tall() { 16 } else { 8 };
        // Sprites are evaluated on the line before, so OAM Y is one line early.
        let mut found = [0usize; 8];
        let mut count = 0;
        for i in 0..64 {
            let sy = self.oam[i * 4] as usize + 1;
            if y >= sy && y < sy + h {
                if count == 8 {
                    return (found, count, true);
                }
                found[count] = i;
                count += 1;
            }
        }
        (found, count, false)
    }

    /// Where the pattern of row `r` of a sprite is.
    fn sprite_pattern(&self, tile: u8, attr: u8, mut r: u16) -> u16 {
        let tile = tile as u16;
        let tall = self.tall();
        if attr & 0x80 != 0 {
            r = if tall { 15 } else { 7 } - r;
        }
        if tall {
            let table = (tile & 1) * 0x1000;
            let t = (tile & 0xFE) + (r >> 3);
            table + t * 16 + (r & 7)
        } else {
            let table = if self.ctrl & 0x08 != 0 { 0x1000 } else { 0 };
            table + tile * 16 + r
        }
    }

    /// Fetch line `y`'s sprites as the hardware does, all eight places.
    fn fetch_sprites(&self, y: usize, cart: &mut Cartridge) -> [(u8, u8); 8] {
        let (found, count, _) = self.sprites_on(y);
        std::array::from_fn(|k| {
            let addr = if k < count {
                let o = &self.oam[found[k] * 4..][..4];
                self.sprite_pattern(o[1], o[2], (y - (o[0] as usize + 1)) as u16)
            } else {
                // What an empty place holds: a sprite whose bytes are all $FF.
                let h = if self.tall() { 16 } else { 8 };
                self.sprite_pattern(0xFF, 0xFF, y as u16 % h)
            };
            self.pattern::<true>(addr, cart)
        })
    }

    /// Draw line `y`'s sprites over the background in `row`. A `WATCHED` chip
    /// has their patterns `ahead`.
    fn draw_sprites<const WATCHED: bool>(
        &mut self,
        y: usize,
        row: &mut [u8; 256],
        show_bg: bool,
        cart: &mut Cartridge,
        ahead: &[(u8, u8); 8],
    ) {
        let (found, count, more) = self.sprites_on(y);
        self.overflow |= more;
        let mut drawn = [false; 256];
        for (&i, &ahead) in found[..count].iter().zip(ahead) {
            let o = &self.oam[i * 4..i * 4 + 4];
            let (sy, tile, attr, sx) = (o[0] as usize + 1, o[1], o[2], o[3] as usize);
            let (lo, hi) = if WATCHED {
                ahead
            } else {
                self.pattern::<false>(self.sprite_pattern(tile, attr, (y - sy) as u16), cart)
            };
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
                // Sprite 0 comes first, so it's still the background there.
                let opaque_bg = row[px] & 3 != 0;
                if i == 0
                    && show_bg
                    && opaque_bg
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
                if attr & 0x20 == 0 || !opaque_bg {
                    row[px] = 0x10 | (attr & 3) << 2 | c;
                }
            }
        }
    }

    fn finish_frame(&mut self) {
        let grey = if self.mask & 1 != 0 { 0x30 } else { 0x3F };
        let colours: [[u8; 4]; 32] = std::array::from_fn(|p| {
            // Transparent pixels show the backdrop colour.
            let idx = if p & 3 == 0 { 0 } else { p };
            let [r, g, b] = self.rgb[(self.palette[idx] & grey) as usize];
            [r, g, b, 255]
        });
        let pixels = self.frame.as_chunks_mut::<4>().0;
        for (pixel, &p) in pixels.iter_mut().zip(&self.indices[..]) {
            *pixel = colours[p as usize & 0x1F];
        }
        if self.region == Region::Pal {
            self.border();
        }
        self.frame_done = true;
    }

    /// Draw a PAL console's: over the first line, and two pixels at each side.
    fn border(&mut self) {
        let pixels = self.frame.as_chunks_mut::<4>().0;
        for (i, pixel) in pixels.iter_mut().enumerate() {
            if i < 256 || !(2..254).contains(&(i % 256)) {
                *pixel = [0, 0, 0, 255];
            }
        }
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

    /// An MMC2 whose second table has bank 1 after tile $FD, in colour 1, and
    /// bank 2 after $FE, in colour 2, and a chip that shows it as background.
    /// The first table, for the sprites, has the same.
    fn mmc2() -> (Ppu, Cartridge) {
        let mut rom = b"NES\x1A\x08\x10\x91".to_vec();
        rom.resize(16 + 8 * 0x4000, 0);
        for bank in 0..32 {
            for _ in 0..256 {
                rom.extend([if bank == 1 { 0xFF } else { 0 }; 8]);
                rom.extend([if bank == 2 { 0xFF } else { 0 }; 8]);
            }
        }
        let mut cart = Cartridge::new(&rom).unwrap();
        for (at, bank) in [(0xB000, 1), (0xC000, 2), (0xD000, 1), (0xE000, 2)] {
            cart.cpu_write(at, bank, 0);
        }
        let mut ppu = Ppu::new();
        ppu.watched = cart.watches_fetches();
        ppu.write_register(0, 0x10, &mut cart);
        ppu.write_register(1, 0x1E, &mut cart);
        ppu.oam = [0xFF; 256];
        (ppu, cart)
    }

    /// The colour of each tile across line `y`.
    fn colours(ppu: &Ppu, y: usize) -> [u8; 32] {
        std::array::from_fn(|x| ppu.indices[y * 256 + x * 8])
    }

    #[test]
    fn a_tile_switches_the_banks_of_those_after_it() {
        let (mut ppu, mut cart) = mmc2();
        ppu.vram[5] = 0xFD;
        ppu.vram[9] = 0xFE;
        // Past the right edge, on the row below: seen only by the next line.
        ppu.vram[0x420] = 0xFD;
        ppu.run_to(20 * DOTS_PER_LINE, &mut cart);
        // Tile $FD is itself still from the bank before.
        let line =
            |from: usize| std::array::from_fn(|x| if (from..=9).contains(&x) { 1 } else { 2 });
        assert_eq!(colours(&ppu, 0), line(6));
        assert_eq!(colours(&ppu, 7), line(6));
        // Tile 32 of a line is fetched after all that shows of it.
        assert_eq!(colours(&ppu, 8), [2; 32]);
        assert_eq!(colours(&ppu, 9), [1; 32]);
        assert_eq!(colours(&ppu, 15), [1; 32]);
        assert_eq!(colours(&ppu, 16), [1; 32]);
    }

    #[test]
    fn a_sprite_switches_the_banks_of_those_after_it() {
        let (mut ppu, mut cart) = mmc2();
        // On line 11, by tile $FD at the top row and not by $FE lower down.
        ppu.oam[..12].copy_from_slice(&[8, 0xFE, 0, 0, 10, 0xFD, 0, 8, 6, 0, 0, 16]);
        ppu.run_to(14 * DOTS_PER_LINE, &mut cart);
        let line = |y: usize| -> [u8; 3] { std::array::from_fn(|x| colours(&ppu, y)[x]) };
        // Where no sprite is, the background's colour 2 shows.
        assert_eq!(line(9), [0x12, 2, 0x12]);
        assert_eq!(line(11), [0x12, 0x12, 0x11]);
        assert_eq!(line(12), [0x11, 0x11, 0x11]);
    }

    /// Empty places are fetched as tile $FF: with tall sprites, tile $FE's
    /// rows on half of all lines.
    #[test]
    fn places_without_a_sprite_switch_banks_too() {
        let (mut ppu, mut cart) = mmc2();
        ppu.write_register(0, 0x30, &mut cart);
        for y in 0..4 {
            ppu.vram[y * 32 + 31] = 0xFD;
        }
        ppu.run_to(32 * DOTS_PER_LINE, &mut cart);
        let first: Vec<u8> = (0..32).map(|y| colours(&ppu, y)[0]).collect();
        let seen = |y: usize| if y == 0 || y % 16 >= 8 { 2 } else { 1 };
        assert_eq!(first, (0..32).map(seen).collect::<Vec<_>>());
    }
}
