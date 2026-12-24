//! The VDP, the Mega Drive's video chip: its ports, FIFO and DMA, its
//! interrupts and counters, and the picture.
//!
//! Time is in master clocks since power-on. Every method that takes a time
//! first brings the chip up to it ([`Vdp::advance`]), so what a program
//! writes in the middle of a line shows from there on. A line is 3420
//! clocks; it is counted here from where the V counter steps, just past the
//! right edge of the previous line's picture, which is also where the
//! horizontal interrupt comes. The line's planes and sprites are put
//! together at once when its picture starts ([`Vdp::build`]), and its
//! pixels then get their colours as the beam reaches them ([`Vdp::beam`]).
//!
//! Memory is reached in slots, of which a line with a picture has few to
//! spare for the CPU. [`Vdp::slot`] finds the next one, which is what the
//! FIFO's and DMA's times come from.

/// Master clocks in a line.
pub const LINE: u64 = 3420;
/// The most pixels a picture has.
pub const WIDTH: usize = 320;
pub const HEIGHT: usize = 480;

/// Where in line 224 (or 240) the vertical interrupt comes.
const VINT: u64 = 788;
/// The end of the horizontal blank, as the status register shows it.
const HBLANK_END: u64 = 588;
/// Where a line's first pixel is, and the clocks each takes, by width.
const PIXELS: [(u64, u64); 2] = [(870, 10), (884, 8)];

/// When the CPU's slots in a line with a picture are, by width.
const ACTIVE_SLOTS: [&[u16]; 2] = [
    &[
        230, 510, 810, 970, 1130, 1450, 1610, 1770, 2090, 2250, 2410, 2730, 2890, 3050, 3350, 3370,
    ],
    &[
        352, 820, 948, 1076, 1332, 1460, 1588, 1844, 1972, 2100, 2356, 2484, 2612, 2868, 2996,
        3124, 3364, 3380,
    ],
];
/// How many slots a line without one has.
const BLANK_SLOTS: [u64; 2] = [167, 205];

/// Brightness of the 15 levels of a colour's component: the even ones are
/// the usual eight, shadow halves the level and highlight adds 7.
const LEVELS: [u8; 15] = [
    0, 29, 52, 70, 87, 101, 116, 130, 144, 158, 172, 187, 206, 228, 255,
];

/// How a finished pixel is lit, above its 6 bits of colour.
const SHADOW: u8 = 0x40;
const HIGHLIGHT: u8 = 0x80;
/// A plane's or sprite's pixel is in front, above its 6 bits of colour.
const FRONT: u8 = 0x40;

/// Room for a 2-cell column hanging over each side.
const MARGIN: usize = 16;
type Row = [u8; WIDTH + 2 * MARGIN];

/// What the picture shows of the sprite table without reading it each line:
/// a sprite's first four bytes, as they were last written.
type Cached = [u8; 4];

/// A transfer from the CPU's memory that a command has asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Transfer {
    pub source: u32,
    pub words: u32,
}

pub struct Vdp {
    pub vram: Box<[u8; 0x1_0000]>,
    pub cram: [u16; 64],
    pub vsram: [u16; 40],
    pub regs: [u8; 24],
    pub pal: bool,
    /// The colours of CRAM as pixels: plain, in shadow and highlighted.
    colors: [[u32; 64]; 3],
    sprites: [Cached; 80],

    // The ports.
    code: u8,
    addr: u16,
    /// The first half of a command has come.
    pending: bool,
    /// A fill waits for its value.
    fill: bool,
    /// The last four words written, and when each is through the FIFO.
    fifo: [(u16, u64); 4],
    fifo_at: usize,
    /// When a fill or a copy ends.
    busy_until: u64,
    latched_hv: Option<u16>,

    // Where the beam is.
    pub line_start: u64,
    /// The line, 0 the picture's first.
    pub line: u32,
    pub lines: u32,
    /// Whether this is an interlaced picture's second field.
    pub odd: bool,
    vint_done: bool,
    built: bool,
    /// Pixels of the line that have their colour.
    drawn: usize,
    pixels: [u8; WIDTH],
    /// The line before had more sprite pixels than fit.
    sprites_cut: bool,

    // Interrupts and flags.
    hint_counter: u8,
    pub vint_pending: bool,
    pub hint_pending: bool,
    /// The vertical interrupt's time, for whoever else has to know.
    pub vint_at: Option<u64>,
    overflow: bool,
    collision: bool,

    /// The picture, `0xAABBGGRR`, in rows of [`WIDTH`].
    pub frame: Vec<u32>,
    pub width: usize,
    pub height: usize,
    /// The last line of a picture is past.
    pub frame_done: bool,
}

impl Vdp {
    pub fn new(pal: bool) -> Vdp {
        Vdp {
            vram: vec![0; 0x1_0000].try_into().expect("64 KiB"),
            cram: [0; 64],
            vsram: [0; 40],
            regs: [0; 24],
            pal,
            colors: [[0xFF00_0000; 64]; 3],
            sprites: [[0; 4]; 80],
            code: 0,
            addr: 0,
            pending: false,
            fill: false,
            fifo: [(0, 0); 4],
            fifo_at: 0,
            busy_until: 0,
            latched_hv: None,
            line_start: 0,
            line: 0,
            lines: if pal { 313 } else { 262 },
            odd: false,
            vint_done: false,
            built: false,
            drawn: 0,
            pixels: [0; WIDTH],
            sprites_cut: false,
            hint_counter: 0,
            vint_pending: false,
            hint_pending: false,
            vint_at: None,
            overflow: false,
            collision: false,
            frame: vec![0xFF00_0000; WIDTH * HEIGHT],
            width: WIDTH,
            height: 224,
            frame_done: false,
        }
    }

    // ---- modes ----

    /// Whether lines are 40 cells wide, not 32.
    fn h40(&self) -> bool {
        self.regs[12] & 1 != 0
    }

    /// Lines of the picture.
    fn picture_lines(&self) -> u32 {
        if self.regs[1] & 8 != 0 { 240 } else { 224 }
    }

    fn display_on(&self) -> bool {
        self.regs[1] & 0x40 != 0
    }

    fn interlaced(&self) -> bool {
        self.regs[12] & 2 != 0
    }

    /// Interlace with twice the lines, rather than the same ones twice.
    fn double(&self) -> bool {
        self.regs[12] & 6 == 6
    }

    fn line_has_picture(&self, line: u32) -> bool {
        self.display_on() && line < self.picture_lines()
    }

    // ---- time ----

    /// When something next happens that a program could notice without
    /// touching the chip.
    pub fn next_event(&self) -> u64 {
        if !self.vint_done && self.line == self.picture_lines() {
            self.line_start + VINT
        } else {
            self.line_start + LINE
        }
    }

    /// Bring the chip up to time `t`.
    pub fn advance(&mut self, t: u64) {
        loop {
            let at = t.saturating_sub(self.line_start);
            if !self.built && at >= PIXELS[1].0 && self.line < self.picture_lines() {
                self.build();
            }
            if !self.vint_done && at >= VINT && self.line == self.picture_lines() {
                self.vint_done = true;
                self.vint_pending = true;
                self.vint_at = Some(self.line_start + VINT);
            }
            if at < LINE {
                return;
            }
            if self.built {
                self.beam(WIDTH);
            }
            self.next_line();
        }
    }

    fn next_line(&mut self) {
        self.line_start += LINE;
        self.line += 1;
        self.built = false;
        self.drawn = 0;
        if self.line >= self.lines {
            self.line = 0;
            self.odd = self.interlaced() && !self.odd;
            self.vint_done = false;
        }
        let height = self.picture_lines();
        if self.line == height {
            self.frame_done = true;
            self.sprites_cut = false;
        }
        if self.line > height {
            self.hint_counter = self.regs[10];
        } else if self.hint_counter == 0 {
            self.hint_counter = self.regs[10];
            self.hint_pending = true;
        } else {
            self.hint_counter -= 1;
        }
    }

    /// The interrupt level the chip asks for.
    pub fn interrupt(&self) -> u32 {
        if self.vint_pending && self.regs[1] & 0x20 != 0 {
            6
        } else if self.hint_pending && self.regs[0] & 0x10 != 0 {
            4
        } else {
            0
        }
    }

    /// The CPU took the interrupt.
    pub fn acknowledge(&mut self) {
        if self.vint_pending && self.regs[1] & 0x20 != 0 {
            self.vint_pending = false;
        } else {
            self.hint_pending = false;
        }
    }

    /// The first slot after `t` in which the CPU's words can reach memory.
    fn slot(&self, t: u64) -> u64 {
        let (mut start, mut line) = (self.line_start, self.line);
        let h40 = self.h40() as usize;
        loop {
            let at = t.saturating_sub(start);
            if at < LINE {
                if self.line_has_picture(line) {
                    let slots = ACTIVE_SLOTS[h40];
                    if let Some(s) = slots.iter().find(|&&s| s as u64 > at) {
                        return start + *s as u64;
                    }
                } else {
                    let n = at * BLANK_SLOTS[h40] / LINE + 1;
                    let next = (n * LINE).div_ceil(BLANK_SLOTS[h40]);
                    if next < LINE {
                        return start + next;
                    }
                }
                // The first of the next line, at its very start or later.
                start += LINE;
                line = (line + 1) % self.lines;
                if !self.line_has_picture(line) {
                    return start;
                }
                return start + ACTIVE_SLOTS[h40][0] as u64;
            }
            start += LINE;
            line = (line + 1) % self.lines;
        }
    }

    /// When `n` slots after `t` are past.
    fn slots(&self, t: u64, n: u32) -> u64 {
        (0..n).fold(t, |t, _| self.slot(t))
    }

    // ---- the FIFO ----

    /// Put a word in the FIFO at `t`, or once there is room. Returns when
    /// that is.
    fn push(&mut self, t: u64, v: u16) -> u64 {
        let enters = t.max(self.fifo[self.fifo_at].1);
        let last = self.fifo[(self.fifo_at + 3) & 3].1;
        // Video memory takes a byte at a time.
        let n = if self.code & 0xF == 1 { 2 } else { 1 };
        let done = self.slots(enters.max(last).max(self.busy_until), n);
        self.fifo[self.fifo_at] = (v, done);
        self.fifo_at = (self.fifo_at + 1) & 3;
        enters
    }

    /// When the FIFO is empty.
    fn drained(&self) -> u64 {
        self.fifo[(self.fifo_at + 3) & 3].1
    }

    // ---- memory ----

    fn step(&mut self) {
        self.addr = self.addr.wrapping_add(self.regs[15] as u16);
    }

    fn sprite_table(&self) -> usize {
        (self.regs[5] as usize & if self.h40() { 0x7E } else { 0x7F }) << 9
    }

    fn write_vram(&mut self, at: u16, v: u8) {
        self.vram[at as usize] = v;
        let n = (at as usize).wrapping_sub(self.sprite_table()) & 0xFFFF;
        let count = if self.h40() { 80 } else { 64 };
        if n < count * 8 && n & 4 == 0 {
            self.sprites[n >> 3][n & 3] = v;
        }
    }

    /// Write a word to the memory the ports are set to, at time `t`.
    fn write_word(&mut self, t: u64, v: u16) {
        let addr = self.addr;
        match self.code & 0xF {
            1 => {
                let [high, low] = v.to_be_bytes();
                self.write_vram(addr, high);
                self.write_vram(addr ^ 1, low);
            }
            3 => {
                self.beam_to(t);
                self.write_color(addr as usize >> 1 & 63, v);
            }
            5 => {
                if let Some(e) = self.vsram.get_mut(addr as usize >> 1 & 63) {
                    *e = v & 0x7FF;
                }
            }
            _ => {}
        }
    }

    fn write_color(&mut self, n: usize, v: u16) {
        let v = v & 0xEEE;
        self.cram[n] = v;
        let part = |shift: u16| (v >> shift & 7) as usize;
        let color = |level: &dyn Fn(usize) -> usize| {
            let c = |shift| LEVELS[level(part(shift))] as u32;
            0xFF00_0000 | c(9) << 16 | c(5) << 8 | c(1)
        };
        self.colors[0][n] = color(&|v| v * 2);
        self.colors[1][n] = color(&|v| v);
        self.colors[2][n] = color(&|v| v + 7);
    }

    // ---- ports ----

    /// Write the data port at `t`. Returns when the CPU can go on.
    pub fn write_data(&mut self, t: u64, v: u16) -> u64 {
        self.advance(t);
        self.pending = false;
        let t = self.push(t, v);
        self.advance(t);
        self.write_word(t, v);
        self.step();
        if std::mem::take(&mut self.fill) {
            self.run_fill(t, v);
        }
        t
    }

    /// Read the data port at `t`. Returns when the CPU can go on, too.
    pub fn read_data(&mut self, t: u64) -> (u16, u64) {
        self.advance(t);
        self.pending = false;
        let t = self.slot(t.max(self.drained()));
        let at = self.addr as usize;
        // What a small memory doesn't have comes from the FIFO.
        let rest = self.fifo[self.fifo_at].0;
        let v = match self.code & 0xF {
            0 => u16::from_be_bytes([self.vram[at & !1], self.vram[at | 1]]),
            4 => {
                let v = self.vsram.get(at >> 1 & 63).unwrap_or(&self.vsram[0]);
                v | rest & !0x7FF
            }
            8 => self.cram[at >> 1 & 63] | rest & !0xEEE,
            0xC => rest & 0xFF00 | self.vram[at ^ 1] as u16,
            _ => rest,
        };
        self.step();
        (v, t)
    }

    /// Write the control port at `t`. Returns the transfer it starts, if any,
    /// which the CPU waits for: see [`Vdp::transfer_word`].
    pub fn write_control(&mut self, t: u64, v: u16) -> Option<Transfer> {
        self.advance(t);
        if !self.pending {
            // Setting a register also sets the lower part of the command.
            self.code = self.code & 0x3C | (v >> 14) as u8;
            self.addr = self.addr & 0xC000 | v & 0x3FFF;
            if v >> 14 == 2 {
                self.write_register(t, v >> 8 & 0x1F, v as u8);
            } else {
                self.pending = true;
            }
            return None;
        }
        self.pending = false;
        self.addr = self.addr & 0x3FFF | v << 14;
        self.code = self.code & 3 | (v >> 2) as u8 & 0x3C;
        if self.regs[1] & 0x10 == 0 {
            // Without DMA switched on, a command can't ask for it.
            self.code &= 0x1F;
        }
        if self.code & 0x20 == 0 {
            return None;
        }
        self.code &= 0x1F;
        match self.regs[23] >> 6 {
            2 => self.fill = true,
            3 => self.run_copy(t),
            _ => {
                return Some(Transfer {
                    source: (self.regs[23] as u32 & 0x7F) << 17 | self.dma_source() << 1,
                    words: self.dma_length(),
                });
            }
        }
        None
    }

    fn write_register(&mut self, t: u64, n: u16, v: u8) {
        // The old mode has only the first registers.
        if n >= 24 || self.regs[1] & 4 == 0 && n > 10 {
            return;
        }
        if matches!(n, 1 | 7) {
            self.beam_to(t);
        }
        if n == 0 && v & 2 != 0 && self.regs[0] & 2 == 0 {
            self.latched_hv = Some(self.counters(t));
        } else if n == 0 && v & 2 == 0 {
            self.latched_hv = None;
        }
        self.regs[n as usize] = v;
    }

    /// The status register at `t`.
    pub fn read_status(&mut self, t: u64) -> u16 {
        self.advance(t);
        self.pending = false;
        let height = self.picture_lines();
        // The last line before the picture is past the blank already.
        let vblank = !self.display_on() || self.line >= height && self.line + 1 < self.lines;
        let hblank = t.saturating_sub(self.line_start) < HBLANK_END;
        let flags = [
            self.pal,
            t < self.busy_until,
            hblank,
            vblank,
            self.odd,
            std::mem::take(&mut self.collision),
            std::mem::take(&mut self.overflow),
            self.vint_pending,
            // Full: the oldest word is still there. Empty: the newest isn't.
            t < self.fifo[self.fifo_at].1,
            t >= self.drained(),
        ];
        let v = flags
            .iter()
            .enumerate()
            .fold(0, |v, (i, &f)| v | (f as u16) << i);
        // The upper bits aren't driven, and keep the CPU's next opcode's:
        // usually those of a NOP or a move.
        0x3400 | v
    }

    /// The H and V counters at `t`.
    pub fn read_counters(&mut self, t: u64) -> u16 {
        self.advance(t);
        self.latched_hv.unwrap_or_else(|| self.counters(t))
    }

    fn counters(&self, t: u64) -> u16 {
        let at = t.saturating_sub(self.line_start).min(LINE - 1) as u32;
        // In pixels, with a jump in the blank. A few of a wide line's
        // pixels, around the sync pulse, last longer.
        let h = if self.h40() {
            match at {
                0..280 => 0x14A + at / 8,
                280..580 => 0x1C9 + (at - 280) / 10,
                580..780 => 0x1E7 + (at - 580) / 8,
                _ => (at - 780) / 8,
            }
        } else {
            match at {
                0..300 => 0x10A + at / 10,
                300..760 => 0x1D2 + (at - 300) / 10,
                _ => (at - 760) / 10,
            }
        };
        // The V counter jumps too, to end at 1FF.
        let last = match (self.pal, self.picture_lines()) {
            (false, _) => 0xEA,
            (true, 224) => 0x102,
            (true, _) => 0x10A,
        };
        let v = if self.line <= last {
            self.line
        } else {
            0x200 + self.line - self.lines
        };
        let v = match self.regs[12] >> 1 & 3 {
            1 => v & 0xFE | v >> 8 & 1,
            3 => v << 1 & 0xFE | v >> 7 & 1,
            _ => v & 0xFF,
        };
        (v << 8 | h >> 1) as u16
    }

    // ---- DMA ----

    fn dma_length(&self) -> u32 {
        match (self.regs[20] as u32) << 8 | self.regs[19] as u32 {
            0 => 0x1_0000,
            n => n,
        }
    }

    fn dma_source(&self) -> u32 {
        (self.regs[22] as u32) << 8 | self.regs[21] as u32
    }

    /// A DMA is done: its registers have counted along.
    fn dma_end(&mut self, moved: u32) {
        let source = self.dma_source().wrapping_add(moved);
        self.regs[21] = source as u8;
        self.regs[22] = (source >> 8) as u8;
        self.regs[19] = 0;
        self.regs[20] = 0;
    }

    /// Take a word of a [`Transfer`], ready at `t`. Returns when the next can
    /// be read.
    pub fn transfer_word(&mut self, t: u64, v: u16) -> u64 {
        let t = self.push(self.slot(t), v);
        self.advance(t);
        self.write_word(t, v);
        self.step();
        t
    }

    pub fn transfer_end(&mut self, transfer: Transfer) {
        self.dma_end(transfer.words);
    }

    /// Fill memory with the word just written at `t`.
    fn run_fill(&mut self, t: u64, v: u16) {
        let n = self.dma_length();
        let start = self.drained().max(t);
        self.busy_until = self.slots(start, n);
        if self.code & 0xF == 1 {
            for _ in 0..n {
                self.write_vram(self.addr ^ 1, (v >> 8) as u8);
                self.step();
            }
        } else {
            // The small memories get what is next in the FIFO instead.
            let v = self.fifo[self.fifo_at].0;
            for _ in 0..n {
                self.write_word(t, v);
                self.step();
            }
        }
        self.dma_end(n);
    }

    /// Copy within video memory.
    fn run_copy(&mut self, t: u64) {
        let n = self.dma_length();
        self.busy_until = self.slots(self.drained().max(t), 2 * n);
        let mut source = self.dma_source() as u16;
        for _ in 0..n {
            let v = self.vram[(source ^ 1) as usize];
            self.write_vram(self.addr ^ 1, v);
            source = source.wrapping_add(1);
            self.step();
        }
        self.dma_end(n);
    }

    // ---- the picture ----

    /// Give the line's pixels their colours up to where the beam is at `t`.
    fn beam_to(&mut self, t: u64) {
        if self.built {
            let (start, each) = PIXELS[self.h40() as usize];
            let at = t.saturating_sub(self.line_start + start) / each;
            self.beam((at as usize).min(WIDTH));
        }
    }

    /// Give the line's pixels their colours up to `end`.
    fn beam(&mut self, end: usize) {
        let row = if self.double() {
            2 * self.line as usize + self.odd as usize
        } else {
            self.line as usize
        };
        let end = end.min(self.width);
        if end <= self.drawn {
            return;
        }
        let back = self.regs[7] & 0x3F;
        let on = self.display_on();
        let out = &mut self.frame[row * WIDTH..][self.drawn..end];
        for (out, &p) in out.iter_mut().zip(&self.pixels[self.drawn..end]) {
            let color = if on && p & 0xF != 0 { p & 0x3F } else { back };
            let light = if on { p >> 6 } else { 0 };
            *out = self.colors[light as usize][color as usize];
        }
        self.drawn = end;
    }

    /// Put together the line that is about to be shown.
    fn build(&mut self) {
        self.built = true;
        let cells = if self.h40() { 40 } else { 32 };
        if self.line == 0 {
            self.width = cells * 8;
            self.height = self.picture_lines() as usize * if self.double() { 2 } else { 1 };
        }
        self.pixels = [0; WIDTH];
        if !self.display_on() {
            return;
        }
        let (mut a, mut b, mut s) = ([0; _], [0; _], [0; _]);
        self.plane(&mut b, 1, 0, cells / 2);
        self.plane_a(&mut a, cells / 2);
        self.sprite_line(&mut s, cells);

        let shading = self.regs[12] & 8 != 0;
        let width = cells * 8;
        for x in 0..width {
            let (a, b, s) = (a[x + MARGIN], b[x + MARGIN], s[x + MARGIN]);
            // Colour 0 of any palette is nothing.
            let solid = |p: u8| p & 0xF != 0;
            let front = |p: u8| solid(p) && p & FRONT != 0;
            let plane = if front(a) {
                a
            } else if front(b) {
                b
            } else if solid(a) {
                a
            } else if solid(b) {
                b
            } else {
                0
            };
            let over = solid(s) && (s & FRONT != 0 || !(front(a) || front(b)));
            self.pixels[x] = if !shading {
                (if over { s } else { plane }) & 0x3F
            } else {
                // A plane in front lights its place even where it is clear.
                let lit = (a | b) & FRONT != 0;
                let shade = if lit { 0 } else { SHADOW };
                match s & 0x3F {
                    // These two colours only change the light.
                    0x3E if over => plane & 0x3F | if lit { HIGHLIGHT } else { 0 },
                    0x3F if over => plane & 0x3F | SHADOW,
                    p if over && (s & FRONT != 0 || p & 0xF == 0xE) => p,
                    p if over => p | shade,
                    _ => plane & 0x3F | shade,
                }
            };
        }
        if self.regs[0] & 0x20 != 0 {
            self.pixels[..8].fill(0);
        }
    }

    /// Plane A, with the window over part of it. `columns` are of 2 cells.
    fn plane_a(&self, out: &mut Row, columns: usize) {
        let row = self.line >> 3;
        let down = self.regs[18] & 0x80 != 0;
        let from = self.regs[18] as u32 & 0x1F;
        if (row >= from) == down {
            return self.window(out, 0, columns);
        }
        let at = (self.regs[17] as usize & 0x1F).min(columns);
        if self.regs[17] & 0x80 != 0 {
            self.plane(out, 0, 0, at);
            self.window(out, at, columns);
        } else {
            self.plane(out, 0, at, columns);
            self.window(out, 0, at);
        }
    }

    fn window(&self, out: &mut Row, from: usize, to: usize) {
        let (mask, wide) = if self.h40() { (0x3C, 64) } else { (0x3E, 32) };
        let table = (self.regs[3] as usize & mask) << 10;
        let y = self.scanline();
        let (row, fine) = self.split(y);
        for cell in from * 2..to * 2 {
            let entry = self.word(table + (row * wide + cell) * 2);
            self.cell(out, MARGIN + cell * 8, entry, fine);
        }
    }

    /// The line within the picture: with twice the lines, this field's.
    fn scanline(&self) -> usize {
        if self.double() {
            2 * self.line as usize + self.odd as usize
        } else {
            self.line as usize
        }
    }

    /// The row of cells and the line in it that line `y` of a plane is in.
    fn split(&self, y: usize) -> (usize, usize) {
        if self.double() {
            (y >> 4, y & 15)
        } else {
            (y >> 3, y & 7)
        }
    }

    fn word(&self, at: usize) -> u16 {
        u16::from_be_bytes([self.vram[at & 0xFFFE], self.vram[at & 0xFFFE | 1]])
    }

    /// Draw 2-cell columns `from` to `to` of plane A (0) or B (1).
    fn plane(&self, out: &mut Row, which: usize, from: usize, to: usize) {
        if from >= to {
            return;
        }
        let table = if which == 0 {
            (self.regs[2] as usize & 0x38) << 10
        } else {
            (self.regs[4] as usize & 7) << 13
        };
        let (wide, row_mask) = match self.regs[16] & 3 {
            0 => (32, 0xFF),
            1 => (64, 0xFF),
            // Only the first row, over and over.
            2 => (32, 0),
            _ => (128, 0xFF),
        };
        let row_mask = row_mask
            & match self.regs[16] >> 4 & 3 {
                0 | 2 => 31,
                1 => 63,
                _ => 127,
            };
        let line = self.line as usize;
        let scroll_row = match self.regs[11] & 3 {
            0 => 0,
            1 => line & 7,
            2 => line & !7,
            _ => line,
        };
        let scroll_at = ((self.regs[13] as usize & 0x3F) << 10) + scroll_row * 4 + which * 2;
        let across = self.word(scroll_at) as usize & 0x3FF;
        let fine = across & 15;
        let columns = if self.h40() { 20 } else { 16 };
        let y = self.scanline();
        // One column more, that hangs over the left edge.
        for n in from..=to {
            let hanging = n == from;
            if hanging && fine == 0 {
                continue;
            }
            let down = if self.regs[11] & 4 == 0 {
                self.vsram[which]
            } else if n >= 1 {
                self.vsram[(n - 1) * 2 + which]
            } else if columns == 20 {
                // There is no scroll for it: these two collide.
                self.vsram[38] & self.vsram[39]
            } else {
                0
            };
            let (row, fine_y) = self.split(y + down as usize);
            // Right of the window, the chip has fetched the next column's
            // cells for the one that hangs under it.
            let column = if hanging && from > 0 { n + 1 } else { n };
            let cell = (column * 2 + 2 * wide - 2 - (across >> 4) * 2) & (wide - 1);
            let start = table + (((row & row_mask) * wide) & 0xFFF) * 2;
            for i in 0..2 {
                let entry = self.word(start + ((cell + i) & (wide - 1)) * 2);
                let x = n * 16 + fine + i * 8;
                // Nothing right of its columns, or under the window.
                if x + 8 > from * 16 + MARGIN && x < to * 16 + MARGIN {
                    self.cell(out, x, entry, fine_y);
                }
            }
        }
        // The first and last columns run over their edges.
        if from > 0 {
            out[from * 16..MARGIN + from * 16].fill(0);
        }
        if to < columns {
            out[MARGIN + to * 16..].fill(0);
        }
    }

    /// Draw line `y` of the cell that `entry` of a name table names.
    fn cell(&self, out: &mut Row, x: usize, entry: u16, y: usize) {
        let row = self.pattern(entry, y);
        let high = (entry >> 9) as u8 & 0x70;
        let out = &mut out[x..x + 8];
        if row == 0 {
            // Where it is clear still counts for shadow.
            out.fill(high);
            return;
        }
        for (i, out) in out.iter_mut().enumerate() {
            let i = if entry & 0x800 != 0 { 7 - i } else { i };
            *out = high | (row >> (28 - 4 * i)) as u8 & 0xF;
        }
    }

    /// The 8 pixels of line `y` of a cell, flipped vertically if so set.
    fn pattern(&self, entry: u16, y: usize) -> u32 {
        let (cell, height) = if self.double() {
            ((entry as usize & 0x3FF) << 6, 16)
        } else {
            ((entry as usize & 0x7FF) << 5, 8)
        };
        let y = if entry & 0x1000 != 0 {
            height - 1 - y
        } else {
            y
        };
        let at = cell + y * 4;
        u32::from_be_bytes([
            self.vram[at],
            self.vram[at + 1],
            self.vram[at + 2],
            self.vram[at + 3],
        ])
    }

    fn sprite_line(&mut self, out: &mut Row, cells: usize) {
        let (in_table, on_line) = if cells == 40 { (80, 20) } else { (64, 16) };
        let width = cells * 8;
        let double = self.double();
        let (origin, cell_height) = if double { (256, 16) } else { (128, 8) };
        let y = self.scanline() + origin;
        let table = self.sprite_table();
        let (mut count, mut across) = (0, 0);
        // A sprite at 0 hides those after it, if one elsewhere came before,
        // or the line above was too full.
        let mut placed = std::mem::take(&mut self.sprites_cut);
        let mut hidden = false;
        let mut n = 0;
        for _ in 0..in_table {
            let [y1, y0, size, link] = self.sprites[n];
            let top = ((y1 as usize) << 8 | y0 as usize) & if double { 0x3FF } else { 0x1FF };
            let (w, h) = ((size as usize >> 2 & 3) + 1, (size as usize & 3) + 1);
            if (top..top + h * cell_height).contains(&y) {
                if count == on_line {
                    self.overflow = true;
                    break;
                }
                count += 1;
                let entry = self.word(table + n * 8 + 4);
                let x = self.word(table + n * 8 + 6) as usize & 0x1FF;
                if x != 0 {
                    placed = true;
                } else if placed {
                    hidden = true;
                }
                let fit = w.min((width - across) / 8);
                if !hidden {
                    self.sprite(out, x, y - top, entry, (w, h), fit, width);
                }
                across += w * 8;
                if across >= width {
                    self.sprites_cut = true;
                    break;
                }
            }
            n = link as usize & 0x7F;
            if n == 0 || n >= in_table {
                break;
            }
        }
    }

    /// Draw the first `fit` of the cells across line `y` of a sprite.
    #[allow(clippy::too_many_arguments)]
    fn sprite(
        &mut self,
        out: &mut Row,
        x: usize,
        y: usize,
        entry: u16,
        (w, h): (usize, usize),
        fit: usize,
        width: usize,
    ) {
        let (row, fine) = self.split(y);
        let row = if entry & 0x1000 != 0 {
            h - 1 - row
        } else {
            row
        };
        let high = (entry >> 9) as u8 & 0x70;
        for i in 0..fit {
            let left = x + i * 8;
            // 128 is the picture's left edge.
            if left + 8 <= 128 || left >= 128 + width {
                continue;
            }
            let column = if entry & 0x800 != 0 { w - 1 - i } else { i };
            let cell = entry & 0xF800 | entry.wrapping_add((column * h + row) as u16) & 0x7FF;
            let pattern = self.pattern(cell, fine);
            if pattern == 0 {
                continue;
            }
            for i in 0..8 {
                let shift = if entry & 0x800 != 0 {
                    4 * i
                } else {
                    28 - 4 * i
                };
                let p = (pattern >> shift) as u8 & 0xF;
                let at = left + i + MARGIN - 128;
                if p == 0 || !(MARGIN..MARGIN + width).contains(&at) {
                    continue;
                }
                if out[at] != 0 {
                    self.collision = true;
                } else {
                    out[at] = high | p;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A VDP with the picture on, 40 cells wide, that steps by words.
    fn vdp() -> Vdp {
        let mut v = Vdp::new(false);
        for (n, value) in [(1, 0x74), (12, 0x81), (15, 2), (5, 0x70), (13, 0x3C)] {
            set(&mut v, n, value);
        }
        v
    }

    fn set(v: &mut Vdp, n: u16, value: u16) {
        let t = v.line_start;
        assert_eq!(v.write_control(t, 0x8000 | n << 8 | value), None);
    }

    /// Point the ports at `addr` of the memory `code` names.
    fn point(v: &mut Vdp, t: u64, code: u16, addr: u16) -> Option<Transfer> {
        v.write_control(t, code << 14 | addr & 0x3FFF);
        v.write_control(t, (code & 0x3C) << 2 | addr >> 14)
    }

    /// Sprite `n`, one cell of color 1 in palette `n & 3`.
    fn sprite(v: &mut Vdp, n: usize, x: u16, y: u16, size: u8, link: u8) {
        let at = v.sprite_table() as u16 + 8 * n as u16;
        let attribute = 1 | (n as u16 & 3) << 13;
        let words = [y, (size as u16) << 8 | link as u16, attribute, x];
        for (i, w) in words.iter().enumerate() {
            let [high, low] = w.to_be_bytes();
            v.write_vram(at + 2 * i as u16, high);
            v.write_vram(at + 2 * i as u16 + 1, low);
        }
    }

    /// The pixels of line `line`.
    fn line(v: &mut Vdp, line: u32) -> [u8; WIDTH] {
        v.vram[0x20..0x20 + 32 * 16].fill(0x11);
        v.line = line;
        v.line_start = line as u64 * LINE;
        v.build();
        v.pixels
    }

    #[test]
    fn transfers_move_what_the_manual_says_per_line() {
        // Bytes to video memory in a line, blank and not, by width.
        for (wide, on, bytes) in [
            (0, true, 16),
            (0, false, 167),
            (1, true, 18),
            (1, false, 205),
        ] {
            let mut v = vdp();
            set(&mut v, 12, 0x80 | wide);
            set(&mut v, 1, if on { 0x74 } else { 0x34 });
            let from = 10 * LINE;
            let slots = (0..)
                .scan(from - 1, |t, _| {
                    *t = v.slot(*t);
                    Some(*t)
                })
                .take_while(|t| *t < from + 10 * LINE)
                .count();
            assert_eq!(slots, 10 * bytes, "{wide} {on}");
        }
    }

    #[test]
    fn the_fifo_holds_four_words() {
        let mut v = vdp();
        point(&mut v, 0, 1, 0);
        let t = 5 * LINE + 900;
        assert_ne!(v.read_status(t) & 0x200, 0);
        for n in 0..4 {
            assert_eq!(v.write_data(t, n), t);
        }
        let status = v.read_status(t);
        assert_eq!((status & 0x200, status & 0x100), (0, 0x100));
        // The first word takes two slots.
        assert_eq!(v.write_data(t, 4), 5 * LINE + 1076);
        assert_eq!(v.vram[..10], [0, 0, 0, 1, 0, 2, 0, 3, 0, 4]);
    }

    #[test]
    fn counters_jump_as_documented() {
        let mut v = vdp();
        let mut seen = Vec::new();
        for n in 0..262 {
            seen.push((v.read_counters(n * LINE + 1000) >> 8) as u8);
        }
        let expected: Vec<u8> = (0..=0xEA).chain(0xE5..=0xFF).collect();
        assert_eq!(seen, expected);
        let mut across: Vec<u8> = (0..LINE)
            .map(|at| v.counters(v.line_start + at) as u8)
            .collect();
        across.dedup();
        let expected: Vec<u8> = (0xA5..=0xB6).chain(0xE4..=0xFF).chain(0..=0xA4).collect();
        assert_eq!(across, expected);
    }

    #[test]
    fn interrupts_come_on_their_lines() {
        let mut v = vdp();
        set(&mut v, 0, 0x14);
        set(&mut v, 10, 99);
        // The first frame starts without a line to load the counter in.
        v.advance(262 * LINE - 1);
        v.acknowledge();
        v.acknowledge();
        let mut lines = Vec::new();
        for n in 262..2 * 262 {
            v.advance(n * LINE + 700);
            while v.interrupt() != 0 {
                lines.push((n - 262, v.interrupt()));
                v.acknowledge();
            }
            v.advance(n * LINE + 800);
            while v.interrupt() != 0 {
                lines.push((n - 262, v.interrupt()));
                v.acknowledge();
            }
        }
        assert_eq!(lines, [(99, 4), (199, 4), (224, 6)]);
    }

    #[test]
    fn fills_and_copies() {
        let mut v = vdp();
        for (n, value) in [(15, 1), (19, 5), (20, 0), (23, 0x80)] {
            set(&mut v, n, value);
        }
        assert_eq!(point(&mut v, 0, 0x21, 0x100), None);
        v.write_data(0, 0xAB12);
        assert_eq!(
            v.vram[0x100..0x108],
            [0xAB, 0x12, 0xAB, 0xAB, 0xAB, 0xAB, 0, 0]
        );
        assert_ne!(v.read_status(10) & 2, 0);
        assert_eq!(v.read_status(LINE) & 2, 0);
        for (n, value) in [(19, 2), (21, 4), (22, 1), (23, 0xC0)] {
            set(&mut v, n, value);
        }
        point(&mut v, LINE, 0x30, 0x200);
        assert_eq!(v.vram[0x200..0x203], [0xAB, 0xAB, 0]);
        // A transfer from the CPU's memory is for the machine to make.
        for (n, value) in [(19, 0), (20, 1), (21, 0), (22, 0x80), (23, 0x7F)] {
            set(&mut v, n, value);
        }
        let transfer = Transfer {
            source: 0xFF_0000,
            words: 0x100,
        };
        assert_eq!(point(&mut v, LINE, 0x21, 0), Some(transfer));
    }

    #[test]
    fn a_line_has_twenty_sprites() {
        let mut v = vdp();
        for n in 0..30 {
            sprite(&mut v, n, 128 + 10 * n as u16, 128, 0, n as u8 + 1);
        }
        let p = line(&mut v, 3);
        let seen = (0..32).filter(|n| p[n * 10] != 0).count();
        assert_eq!(seen, 20);
        assert_ne!(v.read_status(3 * LINE) & 0x40, 0);
        assert_eq!(v.read_status(3 * LINE) & 0x40, 0);
        assert_eq!(line(&mut v, 8), [0; WIDTH]);
    }

    #[test]
    fn a_line_has_320_pixels_of_sprites() {
        let mut v = vdp();
        for n in 0..12 {
            sprite(&mut v, n, 128 + 24 * n as u16, 128, 0xC, n as u8 + 1);
        }
        let p = line(&mut v, 0);
        // Ten of 32 pixels.
        assert_eq!(p.iter().filter(|&&p| p != 0).count(), 9 * 24 + 32);
        assert!(v.sprites_cut);
        assert_ne!(v.read_status(0) & 0x20, 0);
    }

    #[test]
    fn a_sprite_at_0_hides_those_after_it() {
        let mut v = vdp();
        sprite(&mut v, 0, 128, 128, 0, 1);
        sprite(&mut v, 1, 0, 128, 0, 2);
        sprite(&mut v, 2, 200, 128, 0, 0);
        let p = line(&mut v, 0);
        assert_eq!((p[0], p[72]), (1, 0));
        // Not if it is the first on the line.
        sprite(&mut v, 0, 128, 300, 0, 1);
        assert_eq!(line(&mut v, 0)[72], 0x21);
    }

    #[test]
    fn shadow_and_highlight() {
        let mut v = vdp();
        set(&mut v, 12, 0x89);
        // Plane B at A000, plane A at C000; cell 1 is color 1, 2 is 14, 3 is 15.
        set(&mut v, 2, 0x30);
        set(&mut v, 4, 5);
        v.vram[0x40..0x60].fill(0xEE);
        v.vram[0x60..0x80].fill(0xFF);
        let put = |v: &mut Vdp, at: usize, w: u16| {
            v.vram[at..at + 2].copy_from_slice(&w.to_be_bytes());
        };
        put(&mut v, 0xA000, 1);
        put(&mut v, 0xA002, 0x8001);
        put(&mut v, 0xA004, 1);
        put(&mut v, 0xA006, 0x8001);
        put(&mut v, 0xA008, 1);
        for (n, cell, x) in [(0, 2, 16), (1, 2, 24), (2, 3, 32)] {
            sprite(&mut v, n, 128 + x, 128, 0, n as u8 + 1);
            let at = v.sprite_table() + 8 * n + 4;
            put(&mut v, at, 0xE000 | cell);
        }
        v.vram[0x20..0x40].fill(0x11);
        v.build();
        let seen: Vec<u8> = (0..5).map(|n| v.pixels[8 * n]).collect();
        assert_eq!(seen, [SHADOW | 1, 1, 1, HIGHLIGHT | 1, SHADOW | 1]);
    }

    #[test]
    fn colors_change_where_the_beam_is() {
        let mut v = vdp();
        point(&mut v, 0, 3, 0);
        let t = 20 * LINE + PIXELS[1].0 + 100 * 8;
        v.advance(t);
        v.write_word(t, 0x00E);
        v.advance(21 * LINE);
        let row = &v.frame[20 * WIDTH..21 * WIDTH];
        assert!(row[..100].iter().all(|&p| p == 0xFF00_0000));
        assert!(row[100..].iter().all(|&p| p == 0xFF00_00FF));
    }
}
