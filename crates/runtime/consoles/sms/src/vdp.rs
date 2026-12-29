//! The video chip (VDP) of the Master System 2 and the Game Gear, a
//! descendant of the TMS9918: its ports, mode 4 and the older chip's modes,
//! interrupts and counters.
//!
//! Time is counted in half pixels: 684 to a line, 3 to a CPU T-state. A line
//! starts where the frame interrupt comes, and the rest of what happens between
//! lines follows within 6 of that. The times are those FluBBa's VDP test
//! measured on consoles, where a line starts 49 pixels after the last one's
//! picture ends: a border of 15, 8 of blank and 26 of sync.
//!
//! A line is drawn at its first pixel, with video memory as it is then. When
//! the game changes a register or a colour while the line is being shown, what
//! the beam has passed is kept and the rest is drawn again.

use crate::header::{Model, Standard};

/// The picture the chip makes: 192 lines high, or 224 or 240 in the taller modes.
pub const WIDTH: usize = 256;
const MAX_HEIGHT: usize = 240;
/// The part of it a Game Gear's screen shows, in the middle.
pub const GG_WIDTH: usize = 160;
pub const GG_HEIGHT: usize = 144;

/// Half pixels in a CPU T-state.
const PER_CYCLE: u32 = 3;
/// Half pixels in a line.
pub const LINE: u32 = 684;
/// CPU T-states in a line.
pub const LINE_CYCLES: u32 = LINE / PER_CYCLE;

// Where in a line things happen, in half pixels from its start.
/// The frame interrupt. The line interrupt's counter steps 2 later.
const FRAME_INTERRUPT: u32 = 0;
const LINE_INTERRUPT: u32 = 2;
/// The horizontal scroll is read for the line.
const SCROLL_LATCH: u32 = 3;
/// The line counter games read steps.
const COUNT: u32 = 4;
/// The status flags for the frame interrupt and sprite overflow are set.
const FLAGS: u32 = 6;
/// The CPU looks at its interrupt line a little before an instruction ends, so
/// it takes either interrupt at the end of one only if it came this much
/// earlier.
const NOTICED: u32 = 9;
const FRAME_NOTICED: u32 = FRAME_INTERRUPT + NOTICED;
const LINE_NOTICED: u32 = LINE_INTERRUPT + NOTICED;
/// The line's first pixel, 37 from its start.
const ACTIVE: u32 = 74;
/// After its last pixel.
const BLANK: u32 = ACTIVE + 2 * WIDTH as u32;

/// What happens in a line, in order.
const EVENTS: [u32; 9] = [
    FRAME_INTERRUPT,
    LINE_INTERRUPT,
    SCROLL_LATCH,
    COUNT,
    FLAGS,
    FRAME_NOTICED,
    LINE_NOTICED,
    ACTIVE,
    BLANK,
];
/// Where some are in [`EVENTS`].
const LINE_INTERRUPT_AT: usize = 1;
const FRAME_NOTICED_AT: usize = 5;
const LINE_NOTICED_AT: usize = 6;

const STATUS_FRAME: u8 = 0x80;
const STATUS_OVERFLOW: u8 = 0x40;
const STATUS_COLLISION: u8 = 0x20;

/// The TMS9918's colours as the Master System 2 shows them, in its own form.
const TMS_COLORS: [u8; 16] = [
    0x00, 0x00, 0x08, 0x0C, 0x10, 0x30, 0x01, 0x3C, 0x02, 0x03, 0x05, 0x0F, 0x04, 0x33, 0x15, 0x3F,
];

/// Colours 16 to 31: the sprites', and the backdrop's.
const SPRITE_COLORS: u8 = 16;

/// The registers after the BIOS has started a game.
const REGS_AT_START: [u8; 11] = [
    0x36, 0x80, 0xFF, 0xFF, 0xFF, 0xFF, 0xFB, 0x00, 0x00, 0x00, 0xFF,
];

/// One of the chip's two interrupts.
#[derive(Clone, Copy, Default)]
struct Interrupt {
    /// It has come, and the status wasn't read since.
    raised: bool,
    /// And long enough ago for the CPU.
    noticed: bool,
}

pub struct Vdp {
    model: Model,
    /// Lines in a frame.
    lines: u32,
    pub vram: Box<[u8; 0x4000]>,
    /// Colours: a byte each on the Master System, two on the Game Gear.
    cram: [u8; 64],
    /// What a Game Gear holds of a colour until its second byte.
    cram_latch: u8,
    /// Every colour as RGBA.
    colors: [u32; 32],
    pub regs: [u8; 16],
    // The ports.
    addr: u16,
    code: u8,
    /// The first byte of a command came.
    second: bool,
    buffer: u8,
    status: u8,
    /// The interrupts asked for, whether enabled or not.
    frame_irq: Interrupt,
    line_irq: Interrupt,
    // Timing.
    line: u32,
    /// Half pixels into the line, and the next of [`EVENTS`].
    clock: u32,
    event: usize,
    line_counter: u8,
    /// The horizontal counter as last latched.
    h_latch: u8,
    /// The scroll registers as the line and the frame use them.
    scroll_x: u8,
    scroll_y: u8,
    // Drawing.
    /// The line's pixels as colour numbers.
    pixels: [u8; WIDTH],
    /// Pixels already shown.
    shown: usize,
    /// Where on the line sprites first overlap.
    collision: Option<usize>,
    /// RGBA8888, with room for the tallest picture.
    picture: Vec<u8>,
    /// Lines the last whole picture has.
    height: usize,
    /// The picture is complete; cleared by the machine.
    pub frame_done: bool,
}

impl Vdp {
    pub fn cram(&self) -> &[u8] {
        &self.cram
    }

    /// The chip as the BIOS leaves it: the screen off, video memory clear.
    pub fn new(model: Model, standard: Standard) -> Self {
        let mut regs = [0; 16];
        regs[..11].copy_from_slice(&REGS_AT_START);
        let mut vdp = Vdp {
            model,
            lines: match standard {
                Standard::Ntsc => 262,
                Standard::Pal => 313,
            },
            vram: Box::new([0; 0x4000]),
            cram: [0; 64],
            cram_latch: 0,
            colors: [0; 32],
            regs,
            addr: 0,
            code: 0,
            second: false,
            buffer: 0,
            status: 0,
            frame_irq: Interrupt::default(),
            line_irq: Interrupt::default(),
            line: 0,
            clock: 0,
            event: 0,
            line_counter: 0xFF,
            h_latch: 0,
            scroll_x: 0,
            scroll_y: 0,
            pixels: [0; WIDTH],
            shown: WIDTH,
            collision: None,
            picture: [0, 0, 0, 0xFF].repeat(WIDTH * MAX_HEIGHT),
            height: 192,
            frame_done: false,
        };
        for i in 0..32 {
            vdp.set_color(i);
        }
        vdp
    }

    /// CPU T-states in a frame.
    pub fn frame_cycles(&self) -> u32 {
        self.lines * LINE_CYCLES
    }

    // ---- modes ----

    fn mode4(&self) -> bool {
        self.regs[0] & 0x04 != 0
    }

    /// Lines shown: more than 192 only in mode 4 with M2 and one of M1 and M3.
    fn active_lines(&self) -> u32 {
        match (self.regs[0] & 0x06 == 0x06, self.regs[1] & 0x18) {
            (true, 0x10) => 224,
            (true, 0x08) => 240,
            _ => 192,
        }
    }

    fn display_on(&self) -> bool {
        self.regs[1] & 0x40 != 0
    }

    // ---- ports ----

    /// Read the data port.
    pub fn read_data(&mut self) -> u8 {
        self.second = false;
        let v = self.buffer;
        self.fetch();
        v
    }

    /// Fill the read buffer from the address, and step it.
    fn fetch(&mut self) {
        self.buffer = self.vram[self.addr as usize];
        self.step_addr();
    }

    fn step_addr(&mut self) {
        self.addr = (self.addr + 1) & 0x3FFF;
    }

    /// Write the data port.
    pub fn write_data(&mut self, v: u8) {
        self.second = false;
        self.buffer = v;
        if self.code == 3 {
            self.write_color(v);
        } else {
            self.vram[self.addr as usize] = v;
        }
        self.step_addr();
    }

    fn write_color(&mut self, v: u8) {
        let a = self.addr as usize;
        let color = match self.model {
            Model::MasterSystem => {
                self.show_to_now();
                self.cram[a & 0x1F] = v & 0x3F;
                a & 0x1F
            }
            Model::GameGear => {
                if a & 1 == 0 {
                    self.cram_latch = v;
                    return;
                }
                self.show_to_now();
                self.cram[a & 0x3E] = self.cram_latch;
                self.cram[a & 0x3E | 1] = v & 0x0F;
                (a & 0x3F) >> 1
            }
        };
        self.set_color(color);
    }

    /// Work out how colour `i` looks.
    fn set_color(&mut self, i: usize) {
        let [r, g, b] = match self.model {
            Model::MasterSystem => {
                // Without mode 4, the older chip's colours.
                let c = if self.mode4() {
                    self.cram[i]
                } else {
                    TMS_COLORS[i & 0xF]
                };
                [c, c >> 2, c >> 4].map(|c| (c & 3) * 0x55)
            }
            Model::GameGear => {
                let (lo, hi) = (self.cram[2 * i], self.cram[2 * i + 1]);
                [lo & 0xF, lo >> 4, hi & 0xF].map(|c| c * 0x11)
            }
        };
        self.colors[i] = u32::from_le_bytes([r, g, b, 0xFF]);
    }

    /// Read the control port: the status, which clears it.
    pub fn read_status(&mut self) -> u8 {
        self.second = false;
        self.note_collision();
        // The low bits have no meaning in mode 4, and read as 1.
        let v = self.status | if self.mode4() { 0x1F } else { 0 };
        self.status = 0;
        self.frame_irq = Interrupt::default();
        self.line_irq = Interrupt::default();
        v
    }

    /// Write the control port. Returns whether it changed a register.
    pub fn write_control(&mut self, v: u8) -> bool {
        if !self.second {
            self.second = true;
            self.addr = self.addr & 0x3F00 | v as u16;
            return false;
        }
        self.second = false;
        let low = self.addr as u8;
        self.addr = (v as u16 & 0x3F) << 8 | low as u16;
        self.code = v >> 6;
        match self.code {
            0 => self.fetch(),
            2 => {
                self.write_reg(v & 0xF, low);
                return true;
            }
            _ => {}
        }
        false
    }

    fn write_reg(&mut self, r: u8, v: u8) {
        // The scroll registers are read once a line or a frame, and the line
        // counter doesn't show.
        let drawn = r < 8;
        if self.regs[r as usize] == v {
            return;
        }
        if drawn {
            self.show_to_now();
        }
        let was = self.mode4();
        self.regs[r as usize] = v;
        if self.mode4() != was {
            (0..32).for_each(|i| self.set_color(i));
        }
        if drawn && self.shown < WIDTH {
            // The rest of the line is drawn with the new value. Whether its
            // sprites overlap was found when it was first drawn.
            self.draw_line();
        }
    }

    /// The vertical counter: the line, with a jump back near the frame's end,
    /// as its 256 values are too few.
    pub fn v_counter(&self) -> u8 {
        let line = if self.clock >= COUNT {
            self.line
        } else {
            (self.line + self.lines - 1) % self.lines
        };
        // The last line before the jump.
        let last = match (self.lines, self.active_lines()) {
            (262, 192) => 0xDA,
            (262, 224) => 0xEA,
            (262, _) => 0x105,
            (_, 192) => 0xF2,
            (_, 224) => 0x102,
            _ => 0x10A,
        };
        if line <= last {
            line as u8
        } else {
            // So that the frame's last line is FF.
            (line + 256 - self.lines) as u8
        }
    }

    /// Hold the horizontal counter as it is now, for the CPU to read.
    pub fn latch_h(&mut self) {
        // Its value is a whole pixel over 2; the line starts 26 before 0.
        let pixel = (self.clock / 2) as i32 - 26;
        // 342 pixels, from -46 to 295.
        let pixel = if pixel > 295 { pixel - 342 } else { pixel };
        self.h_latch = (pixel >> 1) as u8;
    }

    pub fn h_counter(&self) -> u8 {
        self.h_latch
    }

    // ---- interrupts ----

    /// Whether the chip holds the CPU's interrupt line.
    pub fn interrupt(&self) -> bool {
        self.frame_irq.noticed && self.regs[1] & 0x20 != 0
            || self.line_irq.noticed && self.regs[0] & 0x10 != 0
    }

    /// The CPU T-states until the interrupt line could next go down, or the
    /// picture is complete, if the game doesn't touch the chip before then.
    pub fn next_event(&self) -> u32 {
        // Until event `n` next happens on `line`.
        let until = |line: u32, n: usize| {
            let past = line < self.line || line == self.line && self.event > n;
            let lines = line + if past { self.lines } else { 0 } - self.line;
            (lines * LINE + EVENTS[n] - self.clock).div_ceil(PER_CYCLE)
        };
        // The picture is complete when the frame interrupt comes.
        let height = self.active_lines();
        let frame = until(height + 1, FRAME_NOTICED_AT);
        if self.regs[0] & 0x10 == 0 || self.line_irq.noticed {
            return frame;
        }
        if self.line_irq.raised {
            return frame.min(until(self.line, LINE_NOTICED_AT));
        }
        // The line where the counter next steps, and where it then runs out,
        // unless it is loaded again first.
        let next = self.line + (self.event > LINE_INTERRUPT_AT) as u32;
        let out = if next <= height {
            next + self.line_counter as u32
        } else {
            self.regs[10] as u32
        };
        if out <= height {
            frame.min(until(out, LINE_NOTICED_AT))
        } else {
            frame
        }
    }

    // ---- time ----

    /// Advance by `cycles` CPU T-states.
    pub fn step(&mut self, cycles: u32) {
        let mut to = self.clock + cycles * PER_CYCLE;
        loop {
            while self.event < EVENTS.len() && EVENTS[self.event] <= to {
                self.clock = EVENTS[self.event];
                self.event += 1;
                self.happens(self.clock);
            }
            if to < LINE {
                break;
            }
            to -= LINE;
            self.clock = 0;
            self.event = 0;
            self.line = (self.line + 1) % self.lines;
        }
        self.clock = to;
    }

    fn happens(&mut self, event: u32) {
        let height = self.active_lines();
        match event {
            // The line after the picture is still to pass.
            FRAME_INTERRUPT if self.line == height + 1 => {
                self.frame_irq.raised = true;
            }
            FRAME_NOTICED => {
                self.frame_irq.noticed = self.frame_irq.raised;
                if self.line == height + 1 {
                    self.frame_done = true;
                    self.height = height as usize;
                }
            }
            LINE_NOTICED => self.line_irq.noticed = self.line_irq.raised,
            LINE_INTERRUPT => {
                if self.line > height {
                    self.line_counter = self.regs[10];
                } else if self.line_counter == 0 {
                    self.line_counter = self.regs[10];
                    self.line_irq.raised = true;
                } else {
                    self.line_counter -= 1;
                }
            }
            SCROLL_LATCH => {
                self.scroll_x = self.regs[8];
                if self.line == 0 {
                    self.scroll_y = self.regs[9];
                }
            }
            FLAGS => {
                if self.line == height + 1 {
                    self.status |= STATUS_FRAME;
                }
                if self.line < height && self.mode4() && self.sprites().1 {
                    self.status |= STATUS_OVERFLOW;
                }
            }
            ACTIVE if self.line < height => {
                self.shown = 0;
                self.collision = None;
                self.draw_line();
            }
            // Sprites overlap above and below the picture too.
            ACTIVE if self.display_on() && self.mode4() => {
                self.shown = 0;
                self.collision = None;
                self.draw_sprites(&mut [0; WIDTH], &[false; WIDTH]);
                self.shown = WIDTH;
            }
            BLANK => {
                if self.shown < WIDTH {
                    self.show(WIDTH);
                }
                self.note_collision();
            }
            _ => {}
        }
    }

    // ---- drawing ----

    /// Pixels of the line the beam has passed.
    fn passed(&self) -> usize {
        (self.clock.saturating_sub(ACTIVE) as usize)
            .div_ceil(2)
            .min(WIDTH)
    }

    /// Show the line as drawn, up to where the beam is.
    fn show_to_now(&mut self) {
        if self.shown < WIDTH {
            self.show(self.passed());
        }
    }

    fn show(&mut self, to: usize) {
        let from = self.shown;
        self.shown = from.max(to);
        let mut line = self.line as usize;
        let mut left = 0;
        let mut width = WIDTH;
        if self.model == Model::GameGear {
            let above = (self.active_lines() as usize - GG_HEIGHT) / 2;
            line = line.wrapping_sub(above);
            if line >= GG_HEIGHT {
                return;
            }
            (left, width) = ((WIDTH - GG_WIDTH) / 2, GG_WIDTH);
        }
        for x in from.max(left)..to.min(left + width) {
            let rgba = self.colors[self.pixels[x] as usize].to_le_bytes();
            let at = (line * width + x - left) * 4;
            self.picture[at..at + 4].copy_from_slice(&rgba);
        }
    }

    /// Set the collision flag once the beam reaches where sprites overlap.
    fn note_collision(&mut self) {
        if self.collision.is_some_and(|x| x < self.passed()) {
            self.status |= STATUS_COLLISION;
            self.collision = None;
        }
    }

    fn backdrop(&self) -> u8 {
        SPRITE_COLORS | self.regs[7] & 0x0F
    }

    /// Work out the line's pixels.
    fn draw_line(&mut self) {
        let mut line = [self.backdrop(); WIDTH];
        if self.display_on() {
            // Which pixels cover the sprites.
            let mut over = [false; WIDTH];
            if self.mode4() && self.regs[0] & 0x02 == 0 && self.regs[1] & 0x10 != 0 {
                // M1 without M2: the older chip's text, in mode 4's colours.
                self.draw_text(&mut line);
            } else if self.mode4() {
                self.draw_background(&mut line, &mut over);
                self.draw_sprites(&mut line, &over);
            } else {
                self.draw_tms(&mut line);
            }
            if self.mode4() && self.regs[0] & 0x20 != 0 {
                line[..8].fill(self.backdrop());
            }
        }
        self.pixels = line;
    }

    /// Mode 4's tiles.
    fn draw_background(&self, line: &mut [u8; WIDTH], over: &mut [bool; WIDTH]) {
        let y = self.line;
        let tall = self.active_lines() != 192;
        let table = if tall {
            (self.regs[2] as usize & 0x0C) << 10 | 0x700
        } else {
            (self.regs[2] as usize & 0x0E) << 10
        };
        let scroll_x = if self.regs[0] & 0x40 != 0 && y < 16 {
            0
        } else {
            self.scroll_x as usize
        };
        let first = 32 - (scroll_x >> 3);
        for column in 0..32 {
            let scroll_y = if self.regs[0] & 0x80 != 0 && column >= 24 {
                0
            } else {
                self.scroll_y as u32
            };
            let y = (y + scroll_y) % if tall { 256 } else { 224 };
            let at = table + (y as usize >> 3) * 64 + ((first + column) & 31) * 2;
            let tile = u16::from_le_bytes([self.vram[at & 0x3FFF], self.vram[(at + 1) & 0x3FFF]]);
            let row = if tile & 0x400 != 0 {
                7 - (y & 7)
            } else {
                y & 7
            };
            let bits = self.pattern((tile & 0x1FF) as usize * 32 + row as usize * 4);
            let palette = if tile & 0x800 != 0 { SPRITE_COLORS } else { 0 };
            let x0 = column * 8 + (scroll_x & 7);
            for i in 0..8.min(WIDTH - x0) {
                let c = planes(bits, if tile & 0x200 != 0 { 7 - i } else { i });
                line[x0 + i] = palette | c;
                over[x0 + i] = tile & 0x1000 != 0 && c != 0;
            }
        }
    }

    /// A row of a pattern: its four planes.
    fn pattern(&self, at: usize) -> [u8; 4] {
        let at = at & 0x3FFC;
        [
            self.vram[at],
            self.vram[at + 1],
            self.vram[at + 2],
            self.vram[at + 3],
        ]
    }

    /// Mode 4's sprites on the line: up to eight, as their number in the table
    /// and the row of their pattern, and whether there are more.
    fn sprites(&self) -> (Sprites, bool) {
        let table = self.sprite_table();
        let tall = self.active_lines() != 192;
        let zoom = (self.regs[1] & 1) as u32;
        let height = if self.regs[1] & 2 != 0 { 16 } else { 8 };
        let mut found = Sprites::default();
        for i in 0..64 {
            let y = self.vram[table + i];
            if y == 0xD0 && !tall {
                break;
            }
            // Its first line is the one after Y. Those over 240 or so start
            // above the picture.
            let row = self.v_counter().wrapping_sub(y).wrapping_sub(1) as u32 >> zoom;
            if row < height {
                if found.count == 8 {
                    return (found, true);
                }
                found.list[found.count] = (i as u8, row as u8);
                found.count += 1;
            }
        }
        (found, false)
    }

    fn sprite_table(&self) -> usize {
        (self.regs[5] as usize & 0x7E) << 7
    }

    fn draw_sprites(&mut self, line: &mut [u8; WIDTH], over: &[bool; WIDTH]) {
        let (sprites, _) = self.sprites();
        let table = self.sprite_table();
        let zoom = (self.regs[1] & 1) as usize;
        let left = if self.regs[0] & 0x08 != 0 { 8 } else { 0 };
        let bank = (self.regs[6] as usize & 4) << 6;
        let mut taken = [false; WIDTH];
        for &(i, row) in &sprites.list[..sprites.count] {
            let at = table + 0x80 + 2 * i as usize;
            let x0 = self.vram[at] as i32 - left;
            let mut tile = self.vram[at + 1] as usize | bank;
            if self.regs[1] & 2 != 0 {
                tile &= !1;
            }
            let bits = self.pattern(tile * 32 + row as usize * 4);
            for k in 0..8 << zoom {
                let c = planes(bits, k >> zoom);
                let x = x0 + k as i32;
                if c == 0 || !(0..WIDTH as i32).contains(&x) {
                    continue;
                }
                let x = x as usize;
                if taken[x] {
                    self.collide(x);
                    continue;
                }
                taken[x] = true;
                if !over[x] {
                    line[x] = SPRITE_COLORS | c;
                }
            }
        }
    }

    /// Sprites overlap at `x`.
    fn collide(&mut self, x: usize) {
        if x >= self.shown && self.collision.is_none_or(|c| x < c) {
            self.collision = Some(x);
        }
    }

    // ---- the TMS9918's modes ----

    /// The older chip's modes. Colour 0 is see-through: the backdrop shows.
    fn draw_tms(&mut self, line: &mut [u8; WIDTH]) {
        let m1 = self.regs[1] & 0x10 != 0;
        let m2 = self.regs[0] & 0x02 != 0;
        let m3 = self.regs[1] & 0x08 != 0;
        if m1 {
            // Text has no sprites.
            if m2 || !m3 {
                self.draw_text(line);
            } else {
                // Text and multicolour at once: bars.
                self.draw_bars(line);
            }
            return;
        }
        let y = self.line as usize;
        let names = (self.regs[2] as usize & 0x0F) << 10;
        let colors = self.regs[3] as usize;
        let patterns = self.regs[4] as usize;
        let backdrop = self.backdrop();
        for column in 0..32 {
            let name = self.vram[names + (y >> 3) * 32 + column] as usize;
            // The picture's third, in the modes that have a set of tiles for each.
            let third = if m2 { (y >> 6) << 11 } else { 0 };
            let tiles = if m2 {
                (patterns & 4) << 11 | third
            } else {
                (patterns & 7) << 11
            };
            let (bits, pair) = if m3 {
                // Two blocks of colour, each 4 by 4.
                (0xF0, self.vram[tiles + name * 8 + (y >> 2 & 7)])
            } else {
                let pair = if m2 {
                    (colors & 0x80) << 6 | third | name << 3 | y & 7
                } else {
                    colors << 6 | name >> 3
                };
                (
                    self.vram[tiles + name * 8 + (y & 7)],
                    self.vram[pair & 0x3FFF],
                )
            };
            for i in 0..8 {
                let c = if bits << i & 0x80 != 0 {
                    pair >> 4
                } else {
                    pair & 0xF
                };
                line[column * 8 + i] = if c == 0 { backdrop } else { SPRITE_COLORS | c };
            }
        }
        self.draw_tms_sprites(line);
    }

    /// Text: 40 columns of 6 pixels, in register 7's two colours.
    fn draw_text(&self, line: &mut [u8; WIDTH]) {
        let y = self.line as usize;
        let names = (self.regs[2] as usize & 0x0F) << 10;
        let m2 = self.regs[0] & 0x02 != 0 && !self.mode4();
        let tiles = if m2 {
            (self.regs[4] as usize & 4) << 11 | (y >> 6) << 11
        } else {
            (self.regs[4] as usize & 7) << 11
        };
        let ink = match self.regs[7] >> 4 {
            0 => self.backdrop(),
            c => SPRITE_COLORS | c,
        };
        for column in 0..40 {
            let name = self.vram[(names + (y >> 3) * 40 + column) & 0x3FFF] as usize;
            let bits = self.vram[(tiles + name * 8 + (y & 7)) & 0x3FFF];
            for i in 0..6 {
                if bits << i & 0x80 != 0 {
                    line[8 + column * 6 + i] = ink;
                }
            }
        }
    }

    /// Text and multicolour at once shows upright bars, 4 pixels of ink and 2
    /// of backdrop.
    fn draw_bars(&self, line: &mut [u8; WIDTH]) {
        let ink = match self.regs[7] >> 4 {
            0 => return,
            c => SPRITE_COLORS | c,
        };
        for x in (0..240).filter(|x| x % 6 < 4) {
            line[8 + x] = ink;
        }
    }

    /// The older chip's sprites: four on a line, one colour each. The status
    /// has the number of the fifth, or of the last looked at.
    fn draw_tms_sprites(&mut self, line: &mut [u8; WIDTH]) {
        let table = (self.regs[5] as usize & 0x7F) << 7;
        let tiles = (self.regs[6] as usize & 7) << 11;
        let zoom = (self.regs[1] & 1) as usize;
        let size = if self.regs[1] & 2 != 0 { 16 } else { 8 };
        let mut taken = [false; WIDTH];
        let mut count = 0;
        let mut last = 0;
        for i in 0..32 {
            last = i as u8;
            let at = table + 4 * i;
            let y = self.vram[at];
            if y == 0xD0 {
                break;
            }
            let row = self.v_counter().wrapping_sub(y).wrapping_sub(1) as usize >> zoom;
            if row >= size {
                continue;
            }
            count += 1;
            if count == 5 {
                self.status |= STATUS_OVERFLOW;
                break;
            }
            let attributes = self.vram[at + 3];
            let early = if attributes & 0x80 != 0 { 32 } else { 0 };
            let x0 = self.vram[at + 1] as i32 - early;
            let name = self.vram[at + 2] as usize & if size == 16 { 0xFC } else { 0xFF };
            let from = tiles + name * 8 + row;
            // The right half of a large one is the two patterns after.
            let bits = (self.vram[from] as u16) << 8 | self.vram[(from + 16) & 0x3FFF] as u16;
            let color = attributes & 0x0F;
            for k in 0..size << zoom {
                let x = x0 + k as i32;
                if bits << (k >> zoom) & 0x8000 == 0 || !(0..WIDTH as i32).contains(&x) {
                    continue;
                }
                let x = x as usize;
                if taken[x] {
                    self.collide(x);
                    continue;
                }
                taken[x] = true;
                if color != 0 {
                    line[x] = SPRITE_COLORS | color;
                }
            }
        }
        if self.status & STATUS_OVERFLOW == 0 || count == 5 {
            self.status = self.status & 0xE0 | last;
        }
    }

    // ---- the picture ----

    /// The last picture, with its width and height.
    pub fn picture(&self) -> (&[u8], usize, usize) {
        let (width, height) = match self.model {
            Model::MasterSystem => (WIDTH, self.height),
            Model::GameGear => (GG_WIDTH, GG_HEIGHT),
        };
        (&self.picture[..width * height * 4], width, height)
    }
}

#[derive(Default)]
struct Sprites {
    list: [(u8, u8); 8],
    count: usize,
}

/// Pixel `i` of a pattern's row, counted from the left.
#[inline]
fn planes(bits: [u8; 4], i: usize) -> u8 {
    let bit = |p: u8| (p >> (7 - i)) & 1;
    bit(bits[0]) | bit(bits[1]) << 1 | bit(bits[2]) << 2 | bit(bits[3]) << 3
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reg(vdp: &mut Vdp, r: u8, v: u8) {
        vdp.write_control(v);
        vdp.write_control(0x80 | r);
    }

    fn vram(vdp: &mut Vdp, at: u16, bytes: &[u8]) {
        vdp.write_control(at as u8);
        vdp.write_control(0x40 | (at >> 8) as u8);
        bytes.iter().for_each(|&b| vdp.write_data(b));
    }

    fn cram(vdp: &mut Vdp, at: u8, bytes: &[u8]) {
        vdp.write_control(at);
        vdp.write_control(0xC0);
        bytes.iter().for_each(|&b| vdp.write_data(b));
    }

    fn frame(vdp: &mut Vdp) {
        vdp.frame_done = false;
        while !vdp.frame_done {
            vdp.step(vdp.next_event());
        }
    }

    /// The red, green and blue of a pixel.
    fn pixel(vdp: &Vdp, x: usize, y: usize) -> [u8; 3] {
        let (pixels, width, _) = vdp.picture();
        let at = (y * width + x) * 4;
        pixels[at..at + 3].try_into().unwrap()
    }

    const RED: [u8; 3] = [0xFF, 0, 0];
    const GREEN: [u8; 3] = [0, 0xFF, 0];
    const BLUE: [u8; 3] = [0, 0, 0xFF];
    const BLACK: [u8; 3] = [0, 0, 0];

    /// Mode 4 with the screen on. Tile 1 has colour 1 in its first column and
    /// colour 0 elsewhere, and tile 2 is all colour 1. Colour 1 is red in the
    /// first palette and green in the second.
    fn mode4() -> Vdp {
        let mut vdp = Vdp::new(Model::MasterSystem, Standard::Ntsc);
        reg(&mut vdp, 0, 0x04);
        reg(&mut vdp, 1, 0x40);
        cram(&mut vdp, 1, &[0x03]);
        cram(&mut vdp, 17, &[0x0C]);
        vram(&mut vdp, 0x20, &[0x80, 0, 0, 0].repeat(8));
        vram(&mut vdp, 0x40, &[0xFF, 0, 0, 0].repeat(8));
        vram(&mut vdp, 0x3F00, &[0xD0]);
        vdp
    }

    #[test]
    fn tiles_flip_and_scroll() {
        let mut vdp = mode4();
        // As it is, mirrored, and in the second palette, in row 1.
        vram(&mut vdp, 0x3840, &[1, 0x00, 1, 0x02, 1, 0x08]);
        frame(&mut vdp);
        frame(&mut vdp);
        let row: Vec<_> = [0, 1, 14, 15, 16].map(|x| pixel(&vdp, x, 8)).into();
        assert_eq!(row, [RED, BLACK, BLACK, RED, GREEN]);
        assert_eq!(pixel(&vdp, 0, 7), BLACK);
        // Right by 19, and up by 3.
        reg(&mut vdp, 8, 19);
        reg(&mut vdp, 9, 3);
        frame(&mut vdp);
        frame(&mut vdp);
        assert_eq!(pixel(&vdp, 19, 5), RED);
        assert_eq!(pixel(&vdp, 19, 4), BLACK);
        assert_eq!(pixel(&vdp, 19, 13), BLACK);
        // Scroll locks: the first two rows across, the last eight columns down.
        reg(&mut vdp, 0, 0xC4);
        reg(&mut vdp, 9, 0);
        vram(&mut vdp, 0x3800 + 64 + 48, &[1, 0]);
        frame(&mut vdp);
        reg(&mut vdp, 9, 8);
        frame(&mut vdp);
        frame(&mut vdp);
        assert_eq!(pixel(&vdp, 0, 0), RED);
        assert_eq!(pixel(&vdp, 24 * 8, 0), BLACK);
        assert_eq!(pixel(&vdp, 24 * 8, 8), RED);
    }

    #[test]
    fn sprites_go_over_and_under_tiles() {
        let mut vdp = mode4();
        // A tile in front, over colour 0 and over colour 1.
        vram(&mut vdp, 0x3800, &[1, 0x10]);
        // Two sprites from line 0, the first at 0 and the second at 4.
        vram(&mut vdp, 0x3F00, &[0xFF, 0xFF, 0xD0]);
        vram(&mut vdp, 0x3F80, &[0, 2, 4, 2]);
        // Tiles 256 on without this.
        reg(&mut vdp, 6, 0xFB);
        frame(&mut vdp);
        frame(&mut vdp);
        assert_eq!(pixel(&vdp, 0, 0), RED);
        assert_eq!(pixel(&vdp, 1, 0), GREEN);
        assert_eq!(pixel(&vdp, 11, 7), GREEN);
        assert_eq!(pixel(&vdp, 12, 0), BLACK);
        assert_eq!(pixel(&vdp, 1, 8), BLACK);
        assert_eq!(vdp.read_status() & 0xE0, STATUS_FRAME | STATUS_COLLISION);
        // Twice the size.
        reg(&mut vdp, 1, 0x41);
        frame(&mut vdp);
        frame(&mut vdp);
        assert_eq!(pixel(&vdp, 19, 15), GREEN);
        assert_eq!(pixel(&vdp, 20, 15), BLACK);
        assert_eq!(pixel(&vdp, 19, 16), BLACK);
    }

    #[test]
    fn colours_change_where_the_beam_is() {
        let mut vdp = mode4();
        vram(&mut vdp, 0x3800, &[2, 0].repeat(32 * 24));
        frame(&mut vdp);
        // To line 10, 100 pixels in.
        while vdp.line != 10 {
            vdp.step(1);
        }
        vdp.step((ACTIVE + 200 - vdp.clock).div_ceil(PER_CYCLE));
        cram(&mut vdp, 1, &[0x30]);
        frame(&mut vdp);
        let y = 10;
        let change = (0..256).find(|&x| pixel(&vdp, x, y) == BLUE).unwrap();
        assert!((100..103).contains(&change), "at {change}");
        assert_eq!(pixel(&vdp, change - 1, y), RED);
        assert_eq!(pixel(&vdp, 255, y), BLUE);
        assert_eq!(pixel(&vdp, 255, y - 1), RED);
    }

    #[test]
    fn a_game_gear_shows_the_middle_in_more_colours() {
        let mut vdp = Vdp::new(Model::GameGear, Standard::Ntsc);
        reg(&mut vdp, 0, 0x04);
        reg(&mut vdp, 1, 0x40);
        // Colours are two bytes, written together with the second.
        cram(&mut vdp, 2, &[0x21, 0x03]);
        vram(&mut vdp, 0x40, &[0xFF, 0, 0, 0].repeat(8));
        // At 48, 24: the screen's corner.
        vram(&mut vdp, 0x3800 + 3 * 64 + 6 * 2, &[2, 0]);
        frame(&mut vdp);
        frame(&mut vdp);
        let (_, width, height) = vdp.picture();
        assert_eq!((width, height), (160, 144));
        assert_eq!(pixel(&vdp, 0, 0), [0x11, 0x22, 0x33]);
        assert_eq!(pixel(&vdp, 7, 7), [0x11, 0x22, 0x33]);
        assert_eq!(pixel(&vdp, 8, 0), BLACK);
        assert_eq!(pixel(&vdp, 0, 8), BLACK);
    }

    #[test]
    fn taller_pictures() {
        for (mode, height) in [(0x10, 224), (0x08, 240), (0x18, 192)] {
            let mut vdp = mode4();
            reg(&mut vdp, 0, 0x06);
            reg(&mut vdp, 1, 0x40 | mode);
            frame(&mut vdp);
            assert_eq!(vdp.picture().2, height);
        }
    }

    /// Registers can change part way along a line that only the taller pictures
    /// have, into any mode, with every table at the end of video memory.
    #[test]
    fn any_mode_can_follow_a_taller_picture() {
        for (tall, line) in [(0x50, 216), (0x48, 232)] {
            for modes in (0..0x80).filter(|m| m & 4 == 0) {
                let mut vdp = mode4();
                for r in 2..7 {
                    reg(&mut vdp, r, 0xFF);
                }
                reg(&mut vdp, 0, 0x06);
                reg(&mut vdp, 1, tall);
                frame(&mut vdp);
                while vdp.line != line || !(1..WIDTH).contains(&vdp.passed()) {
                    vdp.step(1);
                }
                reg(&mut vdp, 0, modes >> 4 & 0x06);
                reg(&mut vdp, 1, 0x40 | modes & 0x1B);
                frame(&mut vdp);
            }
        }
    }

    #[test]
    fn the_older_chips_tiles_and_sprites() {
        let mut vdp = Vdp::new(Model::MasterSystem, Standard::Ntsc);
        for (r, v) in [0x00, 0x40, 0x0E, 0x80, 0x00, 0x76, 0x03, 0x01]
            .iter()
            .enumerate()
        {
            reg(&mut vdp, r as u8, *v);
        }
        // Tile 8's left half in white (15) on see-through.
        vram(&mut vdp, 8 * 8, &[0xF0; 8]);
        vram(&mut vdp, 0x2001, &[0xF0]);
        vram(&mut vdp, 0x3800, &[0; 768]);
        vram(&mut vdp, 0x3800, &[8]);
        // Five sprites on line 0, in medium red (8), then a stop.
        vram(&mut vdp, 0x1800, &[0x80; 8]);
        let sprites = (0..5).flat_map(|i| [0xFF, 100 + i * 10, 0, 8]);
        vram(&mut vdp, 0x3B00, &sprites.chain([0xD0]).collect::<Vec<_>>());
        frame(&mut vdp);
        frame(&mut vdp);
        let white = [0xFF; 3];
        assert_eq!(pixel(&vdp, 3, 0), white);
        assert_eq!(pixel(&vdp, 4, 0), BLACK);
        assert_eq!(pixel(&vdp, 3, 8), BLACK);
        let shown = [100, 110, 120, 130, 140].map(|x| pixel(&vdp, x, 0) != BLACK);
        assert_eq!(shown, [true, true, true, true, false]);
        assert_eq!(vdp.read_status() & 0x5F, STATUS_OVERFLOW | 4);
        // Text: 6 pixels to a letter, from 8.
        reg(&mut vdp, 1, 0x50);
        reg(&mut vdp, 7, 0xF1);
        frame(&mut vdp);
        frame(&mut vdp);
        assert_eq!(pixel(&vdp, 8, 0), white);
        assert_eq!(pixel(&vdp, 11, 0), white);
        assert_eq!(pixel(&vdp, 12, 0), BLACK);
    }

    #[test]
    fn events_are_no_later_than_said() {
        let mut state = 1u32;
        let mut random = |below: u32| {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (state >> 16) % below
        };
        for standard in [Standard::Ntsc, Standard::Pal] {
            let mut vdp = Vdp::new(Model::MasterSystem, standard);
            for _ in 0..3000 {
                match random(5) {
                    0 => reg(&mut vdp, 0, [0x04, 0x14, 0x16][random(3) as usize]),
                    1 => reg(&mut vdp, 1, [0x40, 0x60, 0x70, 0x68][random(4) as usize]),
                    2 => reg(&mut vdp, 10, random(256) as u8),
                    3 => {
                        vdp.read_status();
                    }
                    _ => {}
                }
                vdp.step(random(700));
                vdp.frame_done = false;
                let before = vdp.interrupt();
                let said = vdp.next_event();
                assert!(said > 0);
                for t in 1..said {
                    vdp.step(1);
                    let same = vdp.interrupt() == before && !vdp.frame_done;
                    assert!(same, "something happened after {t} of {said}");
                }
                vdp.step(1);
            }
        }
    }
}
