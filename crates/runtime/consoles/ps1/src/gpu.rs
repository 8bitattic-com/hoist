//! The GPU: draws into 1 MiB of VRAM (1024 x 512 16-bit pixels) and shows
//! part of it. Drawing is done in software, at the console's own
//! resolution, as each command arrives.

/// Video timing. The GPU's clock is the CPU's times 11/7; to count both in
/// whole numbers, time here is in units of a seventh of a GPU clock (an
/// eleventh of a CPU cycle).
pub mod video {
    use hoist_core::Tv;

    pub const UNITS_PER_CYCLE: u64 = 11;
    pub const UNITS_PER_GPU_CLOCK: u64 = 7;

    /// A console's video timing, NTSC or PAL. It is the console's: the
    /// video mode a game sets (`GP1(08h)` bit 3) shows in the status
    /// register but doesn't change it.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub struct Timing {
        /// GPU clocks in a line.
        pub line_clocks: u64,
        /// Lines in a frame.
        pub lines: u64,
        /// Most lines shown.
        pub visible: u32,
        /// The GPU clocks of a line that can show picture, from and to.
        pub active: (u32, u32),
        pub tv: Tv,
        /// GPU clocks a second, for how wide a television shows a dot.
        pub hz: u32,
    }

    pub const NTSC: Timing = Timing {
        line_clocks: 3413,
        lines: 263,
        visible: 240,
        active: (488, 3288),
        tv: Tv::Ntsc,
        hz: 53_693_175,
    };

    /// For the time things take, the CPU's clock times 11/7 (53.22 MHz)
    /// serves as both standards' GPU clock.
    pub const PAL: Timing = Timing {
        line_clocks: 3406,
        lines: 314,
        visible: 288,
        active: (488, 3300),
        tv: Tv::Pal,
        hz: 53_203_425,
    };

    impl Timing {
        pub const fn line_units(self) -> u64 {
            self.line_clocks * UNITS_PER_GPU_CLOCK
        }

        /// Lines started since power-on, by `clock`.
        pub const fn line_count(self, clock: u64) -> u64 {
            clock * UNITS_PER_CYCLE / self.line_units()
        }

        /// The first clock at which `line` lines have started.
        pub const fn clock_of_line(self, line: u64) -> u64 {
            (line * self.line_units()).div_ceil(UNITS_PER_CYCLE)
        }

        /// The shape on a television of a picture `dots` wide, of `div` GPU
        /// clocks each, and `lines` tall.
        pub fn aspect(self, dots: u32, div: u64, lines: u32) -> f32 {
            let dot_hz = self.hz as f64 / div as f64;
            self.tv.aspect(dots.into(), dot_hz, lines.into())
        }

        /// Frames per second.
        pub fn fps(self) -> f64 {
            crate::machine::CLOCK_HZ as f64 * UNITS_PER_CYCLE as f64
                / (self.line_units() * self.lines) as f64
        }
    }
}

/// The lines pictures covered of late, which the frame shows: a frame as tall
/// as each picture would change size with every one that differs. The European
/// Spyro: Year of the Dragon has two buffers that begin on the same line, one
/// of 256 lines and one of 240, and a television shows both at one scale.
#[derive(Default)]
struct Covered {
    /// First line and the one after the last, of this second's pictures and
    /// of the second's before.
    now: Option<(u32, u32)>,
    before: Option<(u32, u32)>,
    /// Pictures so far this second.
    count: u32,
    /// What the last frame showed: its lines, and its size.
    shown: ((u32, u32), u32, u32),
    /// The frame's top and bottom.
    edges: [Edge; 2],
}

/// The top or the bottom of the frame, which not every picture reaches.
#[derive(Default)]
struct Edge {
    /// Pictures since the last that reached it.
    short: u32,
    /// One reached it again after others that didn't: they take turns.
    turns: bool,
}

impl Edge {
    /// Whether the lines from here to a picture keep what they showed, which
    /// they do for a quarter of a second if pictures take turns to reach here,
    /// so that they don't flicker. They may be about to, at first: a few
    /// pictures of an old scene's lines are too short to notice.
    fn keeps(&mut self, reached: bool, second: u32) -> bool {
        if reached {
            self.turns |= self.short > 0;
            self.short = 0;
            return true;
        }
        self.short += 1;
        self.turns &= self.short <= second / 4;
        self.turns || self.short <= 3
    }
}

impl Covered {
    /// The lines to show with a picture of `lines`, at most `most` of them.
    fn with(&mut self, lines: (u32, u32), second: u32, most: u32) -> (u32, u32) {
        let both = |a: (u32, u32), b: (u32, u32)| (a.0.min(b.0), a.1.max(b.1));
        if self.count >= second {
            self.before = self.now.take();
            self.count = 0;
        }
        self.count += 1;
        let now = self.now.map_or(lines, |n| both(n, lines));
        let all = self.before.map_or(now, |b| both(b, now));
        let over = (all.1 - all.0).saturating_sub(most);
        if over > 8 {
            // The picture has moved too far to show both places.
            *self = Covered::default();
            self.now = Some(lines);
            return lines;
        }
        self.now = Some(now);
        // Or a little too far: without the first and last few lines.
        let top = all.0 + over / 2;
        (top, all.1.min(top + most))
    }

    /// Whether the lines above and below a picture of `lines` keep what they
    /// showed, in a frame of the lines `shown`, `w` by `h`.
    fn keeps(
        &mut self,
        lines: (u32, u32),
        shown: ((u32, u32), u32, u32),
        second: u32,
    ) -> [bool; 2] {
        let last = std::mem::replace(&mut self.shown, shown);
        let ((top, bottom), ..) = shown;
        for (edge, moved) in [last.0.0 != top, last.0.1 != bottom]
            .into_iter()
            .enumerate()
        {
            if moved {
                self.edges[edge] = Edge::default();
            }
        }
        let [above, below] = &mut self.edges;
        let above = above.keeps(lines.0 <= top, second);
        let below = below.keeps(lines.1 >= bottom, second);
        [above, below].map(|keeps| keeps && last == shown)
    }
}

use crate::draw::{self, Mode, Paint, VRAM_H, VRAM_W, Varying, Vertex, Vram};
use video::Timing;

/// A rectangle of VRAM, which goes round its sides.
#[derive(Clone, Copy)]
struct Area {
    x: u32,
    y: u32,
    w: u32,
    h: u32,
}

impl Area {
    /// From a command's words for its place and its size, where 0 is all of
    /// VRAM's.
    fn new(at: u32, size: u32) -> Area {
        Area {
            x: at & 0x3FF,
            y: at >> 16 & 0x1FF,
            w: (size.wrapping_sub(1) & 0x3FF) + 1,
            h: ((size >> 16).wrapping_sub(1) & 0x1FF) + 1,
        }
    }

    /// Where pixel `i` of line `j` is in VRAM.
    fn at(self, i: u32, j: u32) -> usize {
        (self.y + j) as usize % VRAM_H * VRAM_W + (self.x + i) as usize % VRAM_W
    }
}

pub struct Gpu {
    pub timing: Timing,
    pub vram: Box<Vram>,
    // Drawing state.
    texpage: u32,
    window: u32,
    area: (i32, i32, i32, i32),
    offset: (i32, i32),
    mask_set: bool,
    mask_check: bool,
    texture_disable_allowed: bool,
    // Display state.
    display_x: u32,
    display_y: u32,
    h_range: (u32, u32),
    v_range: (u32, u32),
    mode: u32,
    covered: Covered,
    display_off: bool,
    dma_dir: u32,
    pub irq: bool,
    // Command input.
    fifo: Vec<u32>,
    /// CPU to VRAM: where to, and how many pixels are written.
    upload: Option<(Area, u32)>,
    /// VRAM to CPU: halfwords still to read.
    download: std::collections::VecDeque<u16>,
    read_latch: u32,
    // Timing.
    /// The frame whose vertical blank has started (counted from power-on).
    vblank_frame: u64,
    /// Interlaced field.
    field: bool,
    // Output.
    frame: Vec<u8>,
    frame_w: u32,
    frame_h: u32,
    /// The frame's width over its height, on a television.
    pub aspect: f32,
}

impl Gpu {
    pub fn new(timing: Timing) -> Gpu {
        Gpu {
            timing,
            // Made on the heap: it is too large for a stack.
            vram: vec![0; VRAM_W * VRAM_H].try_into().expect("VRAM's size"),
            texpage: 0,
            window: 0,
            area: (0, 0, 0, 0),
            offset: (0, 0),
            mask_set: false,
            mask_check: false,
            texture_disable_allowed: false,
            display_x: 0,
            display_y: 0,
            h_range: (0x200, 0xC00),
            v_range: (0x10, 0x100),
            mode: 0,
            covered: Covered::default(),
            display_off: true,
            dma_dir: 0,
            irq: false,
            fifo: Vec::new(),
            upload: None,
            download: Default::default(),
            read_latch: 0,
            vblank_frame: 0,
            field: false,
            frame: vec![0; 320 * 240 * 4],
            frame_w: 320,
            frame_h: 240,
            aspect: timing.aspect(320, 8, 240),
        }
    }

    /// `GP1(00h)`: the registers as [`Gpu::new`] has them, but for whether
    /// textures may be disabled.
    fn reset(&mut self) {
        self.texpage = 0;
        self.window = 0;
        self.area = (0, 0, 0, 0);
        self.offset = (0, 0);
        self.mask_set = false;
        self.mask_check = false;
        self.display_x = 0;
        self.display_y = 0;
        self.h_range = (0x200, 0xC00);
        self.v_range = (0x10, 0x100);
        self.mode = 0;
        self.display_off = true;
        self.dma_dir = 0;
        self.irq = false;
        self.end_commands();
    }

    /// Drop the command being given, and any transfer to or from VRAM.
    fn end_commands(&mut self) {
        self.fifo.clear();
        self.upload = None;
        self.download.clear();
    }

    // ---- Timing ----

    /// The line within the frame at `clock`, and whether it is in vertical blank.
    fn scanline(&self, clock: u64) -> (u64, bool) {
        let line = self.timing.line_count(clock) % self.timing.lines;
        let (top, bottom) = self.vblank_lines();
        (line, line < top || line >= bottom)
    }

    /// The visible lines: from the vertical display range.
    pub fn vblank_lines(&self) -> (u64, u64) {
        let (y1, y2) = self.v_range;
        let lines = self.timing.lines;
        let top = (y1 as u64).min(lines - 2);
        let bottom = (y2 as u64).clamp(top + 1, lines - 1);
        (top, bottom)
    }

    /// The clock at which frame `n`'s vertical blank starts.
    fn vblank_clock(&self, n: u64) -> u64 {
        self.timing
            .clock_of_line(n * self.timing.lines + self.vblank_lines().1)
    }

    /// The next clock at which the GPU needs a look (a vertical blank).
    pub fn next_event(&self) -> u64 {
        self.vblank_clock(self.vblank_frame + 1)
    }

    /// Run up to `clock`. Returns whether a vertical blank started.
    pub fn run(&mut self, clock: u64) -> bool {
        let mut vblank = false;
        while clock >= self.next_event() {
            self.vblank_frame += 1;
            self.field = !self.field;
            self.present();
            vblank = true;
        }
        vblank
    }

    pub fn status(&self, clock: u64) -> u32 {
        let (line, blank) = self.scanline(clock);
        let interlaced = self.mode & (1 << 5) != 0;
        let mut s = self.texpage & 0x7FF;
        s |= (self.mask_set as u32) << 11;
        s |= (self.mask_check as u32) << 12;
        s |= ((!interlaced || self.field) as u32) << 13;
        s |= ((self.texpage >> 11) & 1) << 15;
        s |= ((self.mode >> 6) & 1) << 16;
        s |= (self.mode & 3) << 17;
        s |= ((self.mode >> 2) & 1) << 19;
        s |= ((self.mode >> 3) & 1) << 20;
        s |= ((self.mode >> 4) & 1) << 21;
        s |= ((self.mode >> 5) & 1) << 22;
        s |= (self.display_off as u32) << 23;
        s |= (self.irq as u32) << 24;
        let ready_send = !self.download.is_empty();
        let dma_req = match self.dma_dir {
            0 => false,
            1 | 2 => true,
            _ => ready_send,
        };
        s |= (dma_req as u32) << 25;
        s |= 1 << 26;
        s |= (ready_send as u32) << 27;
        s |= 1 << 28;
        s |= self.dma_dir << 29;
        let odd = if interlaced && self.mode & (1 << 2) != 0 {
            self.field
        } else {
            line & 1 != 0
        };
        s |= ((odd && !blank) as u32) << 31;
        s
    }

    /// GPU clocks a dot takes, for timer 0.
    pub fn dot_div(&self) -> u64 {
        if self.mode & (1 << 6) != 0 {
            7
        } else {
            [10, 8, 5, 4][(self.mode & 3) as usize]
        }
    }

    // ---- Output ----

    /// The dots across and lines down shown: as many as the display
    /// ranges (`GP1(06h)`, `GP1(07h)`) cover. A line shows the dots
    /// between X1 and X2, rounded as the GPU rounds them (to a multiple of
    /// 4, nearest), however wide the dot mode: Metal Gear Solid's codec
    /// screen sets the 368-dot mode with a range of 318 dots.
    fn display_size(&self) -> (u32, u32) {
        let div = self.dot_div() as u32;
        let (start, end) = self.timing.active;
        let x1 = self.h_range.0.clamp(start, end) / div * div;
        let x2 = self.h_range.1.clamp(x1, end) / div * div;
        let w = (((x2 - x1) / div + 2) & !3).max(4);
        let lines = self.display_lines();
        let h = if self.mode & (1 << 5) != 0 && self.mode & (1 << 2) != 0 {
            lines * 2
        } else {
            lines
        };
        (w, h)
    }

    /// How many scanlines the display range covers.
    fn display_lines(&self) -> u32 {
        let (y1, y2) = self.v_range;
        y2.saturating_sub(y1).clamp(1, self.timing.visible)
    }

    /// Copy the shown part of VRAM to the frame, which covers what pictures
    /// have of late, black where they no longer reach.
    fn present(&mut self) {
        let (w, picture) = self.display_size();
        let lines = self.display_lines();
        let scale = picture / lines;
        let top = self.v_range.0;
        if self.display_off {
            // A game can change the size behind this without it showing.
            self.covered = Covered::default();
        }
        let second = self.timing.fps() as u32;
        let reached = (top, top + lines);
        let shown = self.covered.with(reached, second, self.timing.visible);
        let h = (shown.1 - shown.0) * scale;
        let [keeps_above, keeps_below] = self.covered.keeps(reached, (shown, w, h), second);
        self.frame_w = w;
        self.frame_h = h;
        self.aspect = self.timing.aspect(w, self.dot_div(), shown.1 - shown.0);
        self.frame.resize((w * h * 4) as usize, 0);
        let stride = w as usize * 4;
        // The picture's lines that the frame has.
        let [start, end] = [reached.0, reached.1].map(|line| line.clamp(shown.0, shown.1));
        let above = ((start - shown.0) * scale) as usize * stride;
        let (above, rest) = self.frame.split_at_mut(above);
        let (frame, below) = rest.split_at_mut(((end - start) * scale) as usize * stride);
        let first = (start.saturating_sub(top) * scale) as usize;
        let black = |rows: &mut [u8]| rows.as_chunks_mut().0.fill([0, 0, 0, 0xFF]);
        if !keeps_above {
            black(above);
        }
        if !keeps_below {
            black(below);
        }
        if self.display_off {
            black(frame);
            return;
        }
        let depth24 = self.mode & (1 << 4) != 0;
        // A line's halfwords: three to every two pixels, or one each.
        let len = if depth24 { w / 2 * 3 } else { w } as usize;
        let from = self.display_x as usize;
        let mut round = Vec::new();
        for (y, out) in frame.chunks_exact_mut(stride).enumerate() {
            let vy = (self.display_y as usize + first + y) % VRAM_H;
            let row = &self.vram[vy * VRAM_W..(vy + 1) * VRAM_W];
            let shown = match row.get(from..from + len) {
                Some(shown) => shown,
                // Past the right of VRAM, a line goes on from its left.
                None => {
                    round.clear();
                    round.extend(row.iter().cycle().skip(from).take(len));
                    &round[..]
                }
            };
            if depth24 {
                rgba_from_24(shown, out);
            } else {
                rgba_from_15(shown, out);
            }
        }
    }

    pub fn frame(&self) -> (&[u8], u32, u32) {
        (&self.frame, self.frame_w, self.frame_h)
    }

    // ---- GP1: display control ----

    pub fn gp1(&mut self, v: u32) {
        match v >> 24 & 0x3F {
            0x00 => self.reset(),
            0x01 => self.end_commands(),
            0x02 => self.irq = false,
            0x03 => self.display_off = v & 1 != 0,
            0x04 => self.dma_dir = v & 3,
            0x05 => {
                self.display_x = v & 0x3FE;
                self.display_y = (v >> 10) & 0x1FF;
            }
            0x06 => self.h_range = (v & 0xFFF, (v >> 12) & 0xFFF),
            0x07 => self.v_range = (v & 0x3FF, (v >> 10) & 0x3FF),
            0x08 => self.mode = v & 0xFF,
            0x09 => self.texture_disable_allowed = v & 1 != 0,
            0x10..=0x1F => {
                self.read_latch = match v & 7 {
                    2 => self.window,
                    3 => (self.area.0 as u32) | (self.area.1 as u32) << 10,
                    4 => (self.area.2 as u32) | (self.area.3 as u32) << 10,
                    5 => (self.offset.0 as u32 & 0x7FF) | (self.offset.1 as u32 & 0x7FF) << 11,
                    7 => 2,
                    _ => self.read_latch,
                }
            }
            _ => {}
        }
    }

    /// `GPUREAD`.
    pub fn read(&mut self) -> u32 {
        if !self.download.is_empty() {
            let lo = self.download.pop_front().unwrap_or(0) as u32;
            let hi = self.download.pop_front().unwrap_or(0) as u32;
            self.read_latch = lo | hi << 16;
        }
        self.read_latch
    }

    // ---- GP0: drawing ----

    /// Words a command takes, with the command word, once `fifo` holds its first word.
    fn command_len(&self, w: u32) -> usize {
        let op = w >> 24;
        match op {
            0x02 => 3,
            0x20..=0x3F => {
                let n = if op & 8 != 0 { 4 } else { 3 };
                let tex = (op >> 2) & 1;
                let gouraud = (op >> 4) & 1;
                1 + n * (1 + tex as usize) + gouraud as usize * (n - 1)
            }
            0x40..=0x5F => {
                if op & 8 != 0 {
                    usize::MAX
                } else if op & 0x10 != 0 {
                    4
                } else {
                    3
                }
            }
            0x60..=0x7F => {
                let tex = (op >> 2) & 1;
                let var = ((op >> 3) & 3 == 0) as usize;
                2 + tex as usize + var
            }
            0x80..=0x9F => 4,
            0xA0..=0xDF => 3,
            _ => 1,
        }
    }

    pub fn gp0(&mut self, w: u32) {
        if let Some((area, n)) = self.upload {
            let pixels = area.w * area.h;
            for (n, half) in (n..pixels).zip([w as u16, (w >> 16) as u16]) {
                self.put(area.at(n % area.w, n / area.w), half);
            }
            self.upload = (n + 2 < pixels).then_some((area, n + 2));
            return;
        }
        self.fifo.push(w);
        let len = self.command_len(self.fifo[0]);
        if len == usize::MAX {
            // A polyline ends with a terminator word, after two vertices.
            let gouraud = self.fifo[0] & (1 << 28) != 0;
            let min = if gouraud { 4 } else { 3 };
            if self.fifo.len() > min && w & 0xF000_F000 == 0x5000_5000 {
                let words = std::mem::take(&mut self.fifo);
                self.polyline(&words[..words.len() - 1]);
            }
            return;
        }
        if self.fifo.len() >= len {
            let words = std::mem::take(&mut self.fifo);
            self.execute(&words);
        }
    }

    fn execute(&mut self, c: &[u32]) {
        let op = c[0] >> 24;
        match op {
            0x02 => self.fill(c),
            0x1F => self.irq = true,
            0x20..=0x3F => self.polygon(c),
            0x40..=0x5F => self.polyline(c),
            0x60..=0x7F => self.rectangle(c),
            0x80..=0x9F => self.copy(c),
            0xA0..=0xBF => self.upload = Some((Area::new(c[1], c[2]), 0)),
            0xC0..=0xDF => {
                let area = Area::new(c[1], c[2]);
                self.download.clear();
                for j in 0..area.h {
                    let line = (0..area.w).map(|i| self.vram[area.at(i, j)]);
                    self.download.extend(line);
                }
                if self.download.len() % 2 == 1 {
                    self.download.push_back(0);
                }
            }
            0xE1 => {
                // Texture disable is written only where it is allowed, and
                // cleared where it isn't.
                let disable = if self.texture_disable_allowed {
                    c[0] & (1 << 11)
                } else {
                    0
                };
                // Bits 12 and 13 flip textured rectangles (on later GPUs).
                self.texpage = (self.texpage & !0x3FFF) | (c[0] & 0x37FF) | disable;
            }
            0xE2 => self.window = c[0] & 0xF_FFFF,
            0xE3 => {
                (self.area.0, self.area.1) = corner(c[0]);
            }
            0xE4 => {
                (self.area.2, self.area.3) = corner(c[0]);
            }
            0xE5 => {
                let sx = ((c[0] & 0x7FF) << 21) as i32 >> 21;
                let sy = (((c[0] >> 11) & 0x7FF) << 21) as i32 >> 21;
                self.offset = (sx, sy);
            }
            0xE6 => {
                self.mask_set = c[0] & 1 != 0;
                self.mask_check = c[0] & 2 != 0;
            }
            _ => {}
        }
    }

    /// Write pixel `i` of VRAM, as the mask bit's settings have it.
    fn put(&mut self, i: usize, v: u16) {
        if self.mask_check && self.vram[i] & 0x8000 != 0 {
            return;
        }
        self.vram[i] = v | if self.mask_set { 0x8000 } else { 0 };
    }

    fn fill(&mut self, c: &[u32]) {
        let x = (c[1] & 0x3F0) as usize;
        let y = (c[1] >> 16) & 0x1FF;
        let w = (((c[2] & 0x3FF) + 0xF) & !0xF) as usize;
        let h = (c[2] >> 16) & 0x1FF;
        let colour = to15(c[0]);
        for j in 0..h {
            let row = ((y + j) as usize % VRAM_H) * VRAM_W;
            let row = &mut self.vram[row..row + VRAM_W];
            // What is past the right of VRAM goes round to its left.
            let round = (x + w).saturating_sub(VRAM_W);
            row[x..x + w - round].fill(colour);
            row[..round].fill(colour);
        }
    }

    fn copy(&mut self, c: &[u32]) {
        let (from, to) = (Area::new(c[1], c[3]), Area::new(c[2], c[3]));
        // A line is read before it is written.
        let mut line = Vec::with_capacity(from.w as usize);
        for j in 0..from.h {
            line.clear();
            line.extend((0..from.w).map(|i| self.vram[from.at(i, j)]));
            for (i, &v) in (0..).zip(&line) {
                self.put(to.at(i, j), v);
            }
        }
    }

    // ---- Primitives ----

    fn vertex(&self, xy: u32) -> Vertex {
        let x = ((xy & 0x7FF) << 21) as i32 >> 21;
        let y = (((xy >> 16) & 0x7FF) << 21) as i32 >> 21;
        Vertex {
            x: x + self.offset.0,
            y: y + self.offset.1,
            ..Default::default()
        }
    }

    fn set_colour(v: &mut Vertex, c: u32) {
        v.r = (c & 0xFF) as i32;
        v.g = ((c >> 8) & 0xFF) as i32;
        v.b = ((c >> 16) & 0xFF) as i32;
    }

    fn polygon(&mut self, c: &[u32]) {
        let op = c[0] >> 24;
        let gouraud = op & 0x10 != 0;
        let quad = op & 8 != 0;
        let textured = op & 4 != 0;
        let n = if quad { 4 } else { 3 };
        let mut vs = [Vertex::default(); 4];
        let mut i = 1;
        let mut page = self.texpage;
        let mut clut = 0;
        for (k, slot) in vs.iter_mut().enumerate().take(n) {
            let colour = if k == 0 {
                c[0]
            } else if gouraud {
                let w = c[i];
                i += 1;
                w
            } else {
                c[0]
            };
            *slot = self.vertex(c[i]);
            i += 1;
            Self::set_colour(slot, colour);
            if textured {
                let uv = c[i];
                i += 1;
                slot.u = (uv & 0xFF) as i32;
                slot.v = ((uv >> 8) & 0xFF) as i32;
                match k {
                    0 => clut = uv >> 16,
                    1 => page = uv >> 16,
                    _ => {}
                }
            }
        }
        if textured {
            // A textured polygon sets the drawing mode's texture page, and
            // its texture disable where that is allowed; not dithering or
            // drawing to the display.
            let bits = if self.texture_disable_allowed {
                0x9FF
            } else {
                0x1FF
            };
            self.texpage = (self.texpage & !bits) | (page & bits);
        }
        let paint = self.paint(Mode {
            textured,
            raw: op & 1 != 0,
            semi: op & 2 != 0,
            dither: self.texpage & (1 << 9) != 0 && (gouraud || (textured && op & 1 == 0)),
            clut,
            ..Default::default()
        });
        draw::triangle(&mut self.vram, self.area, [vs[0], vs[1], vs[2]], &paint);
        if quad {
            draw::triangle(&mut self.vram, self.area, [vs[1], vs[2], vs[3]], &paint);
        }
    }

    fn rectangle(&mut self, c: &[u32]) {
        let op = c[0] >> 24;
        let textured = op & 4 != 0;
        let mut v = self.vertex(c[1]);
        Self::set_colour(&mut v, c[0]);
        let mut i = 2;
        let mut clut = 0;
        if textured {
            v.u = (c[2] & 0xFF) as i32;
            v.v = ((c[2] >> 8) & 0xFF) as i32;
            clut = c[2] >> 16;
            i = 3;
        }
        let (w, h) = match (op >> 3) & 3 {
            0 => ((c[i] & 0x3FF) as i32, ((c[i] >> 16) & 0x1FF) as i32),
            1 => (1, 1),
            2 => (8, 8),
            _ => (16, 16),
        };
        let paint = self.paint(Mode {
            textured,
            raw: op & 1 != 0,
            semi: op & 2 != 0,
            clut,
            ..Default::default()
        });
        let (x0, y0) = (v.x.max(self.area.0), v.y.max(self.area.1));
        let (x1, y1) = (
            (v.x + w - 1).min(self.area.2),
            (v.y + h - 1).min(self.area.3),
        );
        // E1 bits 12 and 13 run the texture backwards across and down.
        // Flipped across, it starts one texel to the right (ps1-tests'
        // texture-flip, against a console).
        let (du, u0) = if self.texpage & (1 << 12) != 0 {
            (-1, v.u + 1)
        } else {
            (1, v.u)
        };
        let dv = if self.texpage & (1 << 13) != 0 { -1 } else { 1 };
        let step = Varying::new(0, 0, 0, du, 0);
        for y in y0..=y1 {
            let (tu, tv) = (u0 + (x0 - v.x) * du, v.v + (y - v.y) * dv);
            let at = Varying::new(v.r, v.g, v.b, tu, tv);
            if x0 <= x1 {
                let n = (x1 - x0 + 1) as usize;
                paint.row(&mut self.vram, x0, y, n, at, step);
            }
        }
    }

    fn polyline(&mut self, c: &[u32]) {
        let op = c[0] >> 24;
        let gouraud = op & 0x10 != 0;
        let mut points = Vec::new();
        let mut i = 1;
        let mut colour = c[0];
        while i < c.len() {
            if gouraud && !points.is_empty() {
                colour = c[i];
                i += 1;
                if i >= c.len() {
                    break;
                }
            }
            let mut v = self.vertex(c[i]);
            Self::set_colour(&mut v, colour);
            points.push(v);
            i += 1;
        }
        let paint = self.paint(Mode {
            semi: op & 2 != 0,
            dither: gouraud && self.texpage & (1 << 9) != 0,
            ..Default::default()
        });
        for pair in points.windows(2) {
            self.line(pair[0], pair[1], &paint);
        }
    }

    fn line(&mut self, a: Vertex, b: Vertex, paint: &Paint) {
        let dx = b.x - a.x;
        let dy = b.y - a.y;
        if dx.abs() >= 1024 || dy.abs() >= 512 {
            return;
        }
        let steps = dx.abs().max(dy.abs());
        for k in 0..=steps {
            let t = |p: i32, q: i32| {
                if steps == 0 {
                    p
                } else {
                    p + ((q - p) * k + steps / 2 * (q - p).signum()) / steps
                }
            };
            let (x, y) = (t(a.x, b.x), t(a.y, b.y));
            if x < self.area.0 || x > self.area.2 || y < self.area.1 || y > self.area.3 {
                continue;
            }
            let colour = |p: i32, q: i32| p + (q - p) * k / steps.max(1);
            let rgb = (colour(a.r, b.r), colour(a.g, b.g), colour(a.b, b.b));
            let at = Varying::new(rgb.0, rgb.1, rgb.2, 0, 0);
            paint.row(&mut self.vram, x, y, 1, at, Varying::default());
        }
    }

    /// How a primitive is coloured: `mode`, with the drawing state's part.
    fn paint(&self, mode: Mode) -> Paint {
        Paint::new(Mode {
            textured: mode.textured && self.texpage & (1 << 11) == 0,
            page: self.texpage,
            window: self.window,
            mask_set: self.mask_set,
            mask_check: self.mask_check,
            ..mode
        })
    }
}

/// Pixels of 5 bits a colour, for the host: each colour's top bits fill in
/// its bottom ones.
fn rgba_from_15(row: &[u16], out: &mut [u8]) {
    for (out, &c) in out.as_chunks_mut::<4>().0.iter_mut().zip(row) {
        let c = c as u32;
        let top = (c & 31) << 3 | (c & 31 << 5) << 6 | (c & 31 << 10) << 9;
        *out = (top | top >> 5 & 0x07_0707 | 0xFF << 24).to_le_bytes();
    }
}

/// Pixels of 3 bytes, two to every three halfwords, for the host.
fn rgba_from_24(row: &[u16], out: &mut [u8]) {
    for (out, &[a, b, c]) in out.as_chunks_mut::<8>().0.iter_mut().zip(row.as_chunks().0) {
        let ([r0, g0], [b0, r1], [g1, b1]) = (a.to_le_bytes(), b.to_le_bytes(), c.to_le_bytes());
        *out = [r0, g0, b0, 0xFF, r1, g1, b1, 0xFF];
    }
}

/// A corner of the drawing area, from its command.
fn corner(c: u32) -> (i32, i32) {
    ((c & 0x3FF) as i32, (c >> 10 & 0x1FF) as i32)
}

/// A 24-bit colour as a 15-bit one.
fn to15(c: u32) -> u16 {
    ((c >> 3) & 31 | ((c >> 11) & 31) << 5 | ((c >> 19) & 31) << 10) as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fills_and_draws_a_flat_triangle() {
        let mut g = Gpu::new(video::NTSC);
        g.gp0(0xE300_0000);
        g.gp0(0xE400_0000 | 1023 | 511 << 10);
        g.gp0(0x0200_00FF);
        g.gp0(0);
        g.gp0(16 | 16 << 16);
        assert_eq!(g.vram[0], 31);
        g.gp0(0x2000_FF00);
        g.gp0(100 | 100 << 16);
        g.gp0(110 | 100 << 16);
        g.gp0(100 | 110 << 16);
        assert_eq!(g.vram[101 * VRAM_W + 101], 31 << 5);
        // Bottom-right edges are not drawn.
        assert_eq!(g.vram[100 * VRAM_W + 110], 0);
    }

    #[test]
    fn a_fill_goes_round_the_sides_of_vram() {
        for (x, y, w, h) in [(16, 500, 32, 20), (1008, 1, 48, 2), (512, 0, 0, 9)] {
            let mut g = Gpu::new(video::NTSC);
            g.gp0(0x02F8_F8F8);
            g.gp0(x | y << 16);
            g.gp0(w | h << 16);
            for (i, &v) in g.vram.iter().enumerate() {
                let (i, j) = (i as u32 % 1024, i as u32 / 1024);
                let inside = (i + 1024 - x) % 1024 < w && (j + 512 - y) % 512 < h;
                assert_eq!(v == 0x7FFF, inside, "{i},{j} of {w} by {h} from {x},{y}");
            }
        }
        let mut g = Gpu::new(video::NTSC);
        g.gp0(0x0200_00FF);
        g.gp0(0x20);
        // Rounded up to 1024 across, so past the right from anywhere but 0.
        g.gp0(0x3F1 | 1 << 16);
        assert!(g.vram[..VRAM_W].iter().all(|&v| v == 31));
        assert_eq!(g.vram[VRAM_W], 0);
    }

    #[test]
    fn uploads_and_downloads() {
        let mut g = Gpu::new(video::NTSC);
        g.gp0(0xA000_0000);
        g.gp0(5 | 6 << 16);
        g.gp0(2 | 1 << 16);
        g.gp0(0x2222_1111);
        assert_eq!(g.vram[6 * VRAM_W + 5], 0x1111);
        g.gp0(0xC000_0000);
        g.gp0(5 | 6 << 16);
        g.gp0(2 | 1 << 16);
        assert_eq!(g.read(), 0x2222_1111);
    }

    #[test]
    fn a_reset_ends_a_download() {
        for reset in [0x0000_0000, 0x0100_0000] {
            let mut g = Gpu::new(video::NTSC);
            g.vram[..4].copy_from_slice(&[1, 2, 3, 4]);
            g.gp0(0xC000_0000);
            g.gp0(0);
            g.gp0(4 | 1 << 16);
            assert_eq!(g.read(), 0x0002_0001);
            g.gp1(reset);
            assert!(g.download.is_empty());
            // The last word stays.
            assert_eq!(g.read(), 0x0002_0001);
        }
    }

    #[test]
    fn vblank_once_a_frame() {
        for timing in [video::NTSC, video::PAL] {
            let mut g = Gpu::new(timing);
            let first = g.next_event();
            assert_eq!(first, timing.clock_of_line(timing.lines + 0x100));
            assert!(!g.run(first - 1));
            assert!(g.run(first));
            let second = timing.clock_of_line(timing.lines * 2 + 0x100);
            assert_eq!(g.next_event(), second);
        }
        assert!((video::NTSC.fps() - 59.29).abs() < 0.01);
        assert!((video::PAL.fps() - 49.76).abs() < 0.01);
    }

    #[test]
    fn shows_the_display_range() {
        let mut g = Gpu::new(video::PAL);
        // The range after a reset, 320 dots wide, at 320 dots.
        g.gp1(0x0800_0009);
        assert_eq!(g.display_size(), (320, 0xF0));
        // Metal Gear Solid's codec: 368 dots, a range of 742 to 2968.
        g.gp1(0x0800_0048);
        g.gp1(0x06B9_82E6);
        g.gp1(0x0704_8C23);
        assert_eq!(g.display_size(), (320, 256));
        // 640 dots across the whole active line.
        g.gp1(0x0800_000B);
        g.gp1(0x06C7_E27E);
        assert_eq!(g.display_size(), (640, 256));
    }

    /// A line's dots fill the same part of a television's width in every mode,
    /// 480 lines the same height as 240, and a narrow picture is narrow.
    #[test]
    fn the_frame_has_a_televisions_shape() {
        let aspect = |timing, mode: u32, clocks: u32| {
            let mut g = Gpu::new(timing);
            g.gp1(0x0800_0000 | mode);
            g.gp1(0x0600_0000 | (600 + clocks) << 12 | 600);
            g.gp1(0x0700_0000 | (16 + 240) << 10 | 16);
            g.present();
            g.aspect
        };
        // Pixels are 8:7 at 256 dots.
        let ntsc = 256.0 / 240.0 * 8.0 / 7.0;
        for mode in [0, 1, 2, 3, 0x24, 0x27] {
            let got = aspect(video::NTSC, mode, 2560);
            assert!((got - ntsc).abs() < 1e-4, "mode {mode:x}: {got}");
        }
        let pal = aspect(video::PAL, 1, 2560);
        assert!((pal - 256.0 / 240.0 * 1.3862).abs() < 1e-4);
        assert_eq!(
            aspect(video::NTSC, 1, 1280),
            aspect(video::NTSC, 1, 2560) / 2.0
        );
        // 368 dots of 7 clocks.
        let got = aspect(video::NTSC, 0x40, 368 * 7);
        assert!((got - ntsc * 368.0 * 7.0 / 2560.0).abs() < 1e-4);
    }

    /// Pictures that differ in height don't change the frame's, nor flicker
    /// where only some of them reach.
    #[test]
    fn the_frame_keeps_its_size() {
        let mut g = Gpu::new(video::PAL);
        g.vram.fill(0x7FFF);
        g.gp1(0x0300_0000);
        let mut show = |top: u32, bottom: u32| {
            g.gp1(0x0700_0000 | bottom << 10 | top);
            g.present();
            let (frame, w, h) = g.frame();
            let lit = |y: u32| frame[(y * w * 4) as usize] != 0;
            let first = (0..h).position(lit).unwrap();
            (h, first, (0..h).filter(|&y| lit(y)).count())
        };
        assert_eq!(show(39, 279), (240, 0, 240));
        // Spyro: Year of the Dragon's two buffers.
        for _ in 0..200 {
            assert_eq!(show(39, 295), (256, 0, 256));
            assert_eq!(show(39, 279), (256, 0, 256));
        }
        // Lines no picture reaches any more go black, then from the frame.
        for _ in 0..20 {
            show(41, 281);
        }
        assert_eq!(show(41, 281), (256, 2, 240));
        for _ in 0..100 {
            show(41, 281);
        }
        assert_eq!(show(41, 281), (240, 0, 240));
        // Too far apart to show both.
        assert_eq!(show(100, 340), (240, 0, 240));
    }

    /// Show each of `ranges` with every line lit, and return the size of the
    /// frame and which of its lines are lit, from and to.
    fn lit(g: &mut Gpu, ranges: &[(u32, u32)]) -> Vec<(u32, u32, u32)> {
        g.vram.fill(0x7FFF);
        g.gp1(0x0300_0000);
        let mut show = |&(top, bottom): &(u32, u32)| {
            g.gp1(0x0700_0000 | bottom << 10 | top);
            g.present();
            let (frame, w, h) = g.frame();
            let lit = |y: &u32| frame[(y * w * 4) as usize] != 0;
            let (first, last) = ((0..h).find(lit), (0..h).rfind(lit));
            let (first, last) = (first.unwrap(), last.unwrap() + 1);
            assert!((first..last).all(|y| lit(&y)));
            (h, first, last)
        };
        ranges.iter().map(&mut show).collect()
    }

    #[test]
    fn a_picture_that_gets_shorter_leaves_no_strip() {
        let ranges = [vec![(39, 295); 100], vec![(39, 279); 101]].concat();
        let seen = lit(&mut Gpu::new(video::PAL), &ranges);
        // Kept while it may be one of two that take turns, then black.
        assert_eq!(seen[100..103], [(256, 0, 256); 3]);
        assert_eq!(seen[103], (256, 0, 240));
        assert_eq!(seen[200], (240, 0, 240));
        // Two that take turns every 6 pictures.
        let turn = [[(39, 295); 6], [(39, 279); 6]].concat();
        let seen = lit(&mut Gpu::new(video::PAL), &turn.repeat(20));
        assert!(seen[12..].iter().all(|&s| s == (256, 0, 256)));
    }

    #[test]
    fn pictures_that_reach_past_each_other_keep_the_frame_steady() {
        // One reaches further up and the other further down.
        let turns = [(16, 250), (20, 256)].repeat(100);
        let seen = lit(&mut Gpu::new(video::NTSC), &turns);
        assert!(seen[2..].iter().all(|&s| s == (240, 0, 240)), "{seen:?}");
        // Both together are two lines more than a television has.
        let turns = [(16, 256), (34, 258)].repeat(100);
        let seen = lit(&mut Gpu::new(video::NTSC), &turns);
        assert!(seen[2..].iter().all(|&s| s == (240, 0, 240)), "{seen:?}");
        // With two lines of the picture for each of the television's.
        let mut g = Gpu::new(video::NTSC);
        g.gp1(0x0800_0024);
        let seen = lit(&mut g, &turns);
        assert!(seen[2..].iter().all(|&s| s == (480, 0, 480)), "{seen:?}");
        // One of a line, which the frame leaves out.
        for line in [16, 263] {
            g.gp1(0x0700_0000 | (line + 1) << 10 | line);
            g.present();
            g.gp1(0x0700_0000 | (280 - line) << 10 | 20);
            g.present();
            g.gp1(0x0700_0000 | (line + 1) << 10 | line);
            g.present();
        }
    }

    /// Each pixel of the picture worked out on its own.
    fn shown(g: &Gpu, x: usize, y: usize) -> [u8; 4] {
        let row = (g.display_y as usize + y) % VRAM_H * VRAM_W;
        let at = |i: usize| g.vram[row + (g.display_x as usize + i) % VRAM_W];
        if g.mode & (1 << 4) != 0 {
            let byte = |i: usize| at(i / 2).to_le_bytes()[i % 2];
            [byte(x * 3), byte(x * 3 + 1), byte(x * 3 + 2), 0xFF]
        } else {
            let five = |v: u16| ((v & 31) << 3 | (v & 31) >> 2) as u8;
            [five(at(x)), five(at(x) >> 5), five(at(x) >> 10), 0xFF]
        }
    }

    #[test]
    fn the_picture_is_the_part_of_vram_shown() {
        let mut g = Gpu::new(video::NTSC);
        for (i, v) in g.vram.iter_mut().enumerate() {
            *v = ((i as u32).wrapping_mul(0x9E37_79B1) >> 16) as u16;
        }
        g.gp1(0x0300_0000);
        // 256, 320, 512, 640 and 368 dots, in 15 and 24 bits and 480 lines,
        // from places where a line and the picture go round VRAM's sides.
        for mode in [0, 1, 2, 3, 0x40, 0x10, 0x11, 0x13, 0x27, 0x37] {
            for (x, y) in [(0, 0), (320, 16), (640, 400), (1022, 511)] {
                g.gp1(0x0800_0000 | mode);
                g.gp1(0x0500_0000 | y << 10 | x);
                g.gp1(0x0600_0000 | 3288 << 12 | 488);
                g.present();
                let (w, h) = (g.frame_w as usize, g.frame_h as usize);
                assert_eq!(g.frame.len(), w * h * 4);
                for (i, got) in g.frame.as_chunks::<4>().0.iter().enumerate() {
                    let want = shown(&g, i % w, i / w);
                    assert_eq!(*got, want, "{mode:x} from {x},{y}: pixel {i}");
                }
            }
        }
    }
}
