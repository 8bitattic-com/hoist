//! The GPU: draws into 1 MiB of VRAM (1024 x 512 16-bit pixels) and shows
//! part of it. Drawing is done in software, at the console's own
//! resolution, as each command arrives.

/// Video timing. The GPU's clock is the CPU's times 11/7; to count both in
/// whole numbers, time here is in units of a seventh of a GPU clock (an
/// eleventh of a CPU cycle).
pub mod video {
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
    }

    pub const NTSC: Timing = Timing {
        line_clocks: 3413,
        lines: 263,
        visible: 240,
        active: (488, 3288),
    };

    /// PAL's GPU clock is a little slower than NTSC's (53.20 against
    /// 53.22 MHz); the CPU's times 11/7 serves for both.
    pub const PAL: Timing = Timing {
        line_clocks: 3406,
        lines: 314,
        visible: 288,
        active: (488, 3300),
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

        /// Frames per second.
        pub fn fps(self) -> f64 {
            crate::machine::CLOCK_HZ as f64 * UNITS_PER_CYCLE as f64
                / (self.line_units() * self.lines) as f64
        }
    }
}

use video::Timing;

pub const VRAM_W: usize = 1024;
pub const VRAM_H: usize = 512;

/// The ordered dither, added to 8-bit colours before they drop to 5 bits.
const DITHER: [[i32; 4]; 4] = [
    [-4, 0, -3, 1],
    [2, -2, 3, -1],
    [-3, 1, -4, 0],
    [3, -1, 2, -2],
];

#[derive(Clone, Copy, Default, Debug)]
struct Vertex {
    x: i32,
    y: i32,
    r: i32,
    g: i32,
    b: i32,
    u: i32,
    v: i32,
}

/// How a primitive's pixels are coloured.
#[derive(Clone, Copy, Default)]
struct Shade {
    textured: bool,
    /// Texture colours as they are, not modulated by the vertex colour.
    raw: bool,
    semi: bool,
    dither: bool,
    /// Texture page (as in `GP0(E1h)`) and CLUT position.
    page: u32,
    clut: u32,
}

enum Transfer {
    None,
    /// CPU to VRAM: the rectangle, and how many pixels are written.
    Upload {
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        n: u32,
    },
}

pub struct Gpu {
    pub timing: Timing,
    pub vram: Vec<u16>,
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
    display_off: bool,
    dma_dir: u32,
    pub irq: bool,
    // Command input.
    fifo: Vec<u32>,
    transfer: Transfer,
    polyline: bool,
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
}

impl Gpu {
    pub fn new(timing: Timing) -> Gpu {
        let mut g = Gpu {
            timing,
            vram: vec![0; VRAM_W * VRAM_H],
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
            display_off: true,
            dma_dir: 0,
            irq: false,
            fifo: Vec::new(),
            transfer: Transfer::None,
            polyline: false,
            download: Default::default(),
            read_latch: 0,
            vblank_frame: 0,
            field: false,
            frame: vec![0; 320 * 240 * 4],
            frame_w: 320,
            frame_h: 240,
        };
        g.reset();
        g
    }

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
        self.transfer = Transfer::None;
        self.download.clear();
        self.polyline = false;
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
        let (y1, y2) = self.v_range;
        let lines = y2.saturating_sub(y1).clamp(1, self.timing.visible);
        let h = if self.mode & (1 << 5) != 0 && self.mode & (1 << 2) != 0 {
            lines * 2
        } else {
            lines
        };
        (w, h)
    }

    /// Copy the shown part of VRAM to the frame.
    fn present(&mut self) {
        let (w, h) = self.display_size();
        self.frame_w = w;
        self.frame_h = h;
        self.frame.resize((w * h * 4) as usize, 0);
        if self.display_off {
            self.frame.fill(0);
            for p in self.frame.as_chunks_mut::<4>().0 {
                p[3] = 0xFF;
            }
            return;
        }
        let depth24 = self.mode & (1 << 4) != 0;
        for y in 0..h {
            let vy = (self.display_y + y) as usize % VRAM_H;
            let row = &self.vram[vy * VRAM_W..(vy + 1) * VRAM_W];
            let out = &mut self.frame[(y * w * 4) as usize..((y + 1) * w * 4) as usize];
            for x in 0..w as usize {
                let (r, g, b) = if depth24 {
                    let byte = |i: usize| {
                        let hw = row[(self.display_x as usize + i / 2) % VRAM_W];
                        (hw >> ((i & 1) * 8)) as u8
                    };
                    let i = x * 3;
                    (byte(i), byte(i + 1), byte(i + 2))
                } else {
                    let c = row[(self.display_x as usize + x) % VRAM_W];
                    let e = |v: u16| ((v & 31) << 3 | (v & 31) >> 2) as u8;
                    (e(c), e(c >> 5), e(c >> 10))
                };
                out[x * 4..x * 4 + 4].copy_from_slice(&[r, g, b, 0xFF]);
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
        if let Transfer::Upload { x, y, w: tw, h, n } = self.transfer {
            for (k, half) in [w as u16, (w >> 16) as u16].into_iter().enumerate() {
                let i = n + k as u32;
                if i >= tw * h {
                    break;
                }
                let px = ((x + i % tw) as usize) % VRAM_W;
                let py = ((y + i / tw) as usize) % VRAM_H;
                self.put(px, py, half);
            }
            let n = n + 2;
            self.transfer = if n >= tw * h {
                Transfer::None
            } else {
                Transfer::Upload { x, y, w: tw, h, n }
            };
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
            0xA0..=0xBF => {
                let (x, y) = (c[1] & 0x3FF, (c[1] >> 16) & 0x1FF);
                let w = ((c[2] & 0xFFFF).wrapping_sub(1) & 0x3FF) + 1;
                let h = (((c[2] >> 16) & 0xFFFF).wrapping_sub(1) & 0x1FF) + 1;
                self.transfer = Transfer::Upload { x, y, w, h, n: 0 };
            }
            0xC0..=0xDF => {
                let (x, y) = (c[1] & 0x3FF, (c[1] >> 16) & 0x1FF);
                let w = ((c[2] & 0xFFFF).wrapping_sub(1) & 0x3FF) + 1;
                let h = (((c[2] >> 16) & 0xFFFF).wrapping_sub(1) & 0x1FF) + 1;
                self.download.clear();
                for j in 0..h {
                    for i in 0..w {
                        let px = (x + i) as usize % VRAM_W;
                        let py = (y + j) as usize % VRAM_H;
                        self.download.push_back(self.vram[py * VRAM_W + px]);
                    }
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
                self.area = (
                    (c[0] & 0x3FF) as i32,
                    ((c[0] >> 10) & 0x1FF) as i32,
                    self.area.2,
                    self.area.3,
                )
            }
            0xE4 => {
                self.area = (
                    self.area.0,
                    self.area.1,
                    (c[0] & 0x3FF) as i32,
                    ((c[0] >> 10) & 0x1FF) as i32,
                )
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

    fn put(&mut self, x: usize, y: usize, v: u16) {
        let i = y * VRAM_W + x;
        if self.mask_check && self.vram[i] & 0x8000 != 0 {
            return;
        }
        self.vram[i] = v | if self.mask_set { 0x8000 } else { 0 };
    }

    fn fill(&mut self, c: &[u32]) {
        let x = c[1] & 0x3F0;
        let y = (c[1] >> 16) & 0x1FF;
        let w = ((c[2] & 0x3FF) + 0xF) & !0xF;
        let h = (c[2] >> 16) & 0x1FF;
        let colour = to15(c[0]);
        for j in 0..h {
            let row = ((y + j) as usize % VRAM_H) * VRAM_W;
            for i in 0..w {
                self.vram[row + (x + i) as usize % VRAM_W] = colour;
            }
        }
    }

    fn copy(&mut self, c: &[u32]) {
        let (sx, sy) = (c[1] & 0x3FF, (c[1] >> 16) & 0x1FF);
        let (dx, dy) = (c[2] & 0x3FF, (c[2] >> 16) & 0x1FF);
        let w = ((c[3] & 0xFFFF).wrapping_sub(1) & 0x3FF) + 1;
        let h = (((c[3] >> 16) & 0xFFFF).wrapping_sub(1) & 0x1FF) + 1;
        for j in 0..h {
            let row: Vec<u16> = (0..w)
                .map(|i| {
                    self.vram[((sy + j) as usize % VRAM_H) * VRAM_W + (sx + i) as usize % VRAM_W]
                })
                .collect();
            for (i, v) in row.into_iter().enumerate() {
                self.put((dx as usize + i) % VRAM_W, (dy + j) as usize % VRAM_H, v);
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
        let shade = Shade {
            textured: textured && self.texpage & (1 << 11) == 0,
            raw: op & 1 != 0,
            semi: op & 2 != 0,
            dither: self.texpage & (1 << 9) != 0 && (gouraud || (textured && op & 1 == 0)),
            page: self.texpage,
            clut,
        };
        self.triangle([vs[0], vs[1], vs[2]], shade);
        if quad {
            self.triangle([vs[1], vs[2], vs[3]], shade);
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
        let shade = Shade {
            textured: textured && self.texpage & (1 << 11) == 0,
            raw: op & 1 != 0,
            semi: op & 2 != 0,
            dither: false,
            page: self.texpage,
            clut,
        };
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
        for y in y0..=y1 {
            for x in x0..=x1 {
                let tu = (u0 + (x - v.x) * du) & 0xFF;
                let tv = (v.v + (y - v.y) * dv) & 0xFF;
                self.pixel(x, y, (v.r, v.g, v.b), (tu, tv), shade);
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
        let shade = Shade {
            semi: op & 2 != 0,
            dither: gouraud && self.texpage & (1 << 9) != 0,
            ..Default::default()
        };
        for pair in points.windows(2) {
            self.line(pair[0], pair[1], shade);
        }
    }

    fn line(&mut self, a: Vertex, b: Vertex, shade: Shade) {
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
            let rgb = (
                a.r + (b.r - a.r) * k / steps.max(1),
                a.g + (b.g - a.g) * k / steps.max(1),
                a.b + (b.b - a.b) * k / steps.max(1),
            );
            self.pixel(x, y, rgb, (0, 0), shade);
        }
    }

    fn triangle(&mut self, mut v: [Vertex; 3], shade: Shade) {
        let cross = |a: &Vertex, b: &Vertex, c: &Vertex| {
            (b.x - a.x) as i64 * (c.y - a.y) as i64 - (b.y - a.y) as i64 * (c.x - a.x) as i64
        };
        let mut area = cross(&v[0], &v[1], &v[2]);
        if area == 0 {
            return;
        }
        if area < 0 {
            v.swap(1, 2);
            area = -area;
        }
        let min_x = v.iter().map(|p| p.x).min().unwrap_or(0);
        let max_x = v.iter().map(|p| p.x).max().unwrap_or(0);
        let min_y = v.iter().map(|p| p.y).min().unwrap_or(0);
        let max_y = v.iter().map(|p| p.y).max().unwrap_or(0);
        if max_x - min_x >= 1024 || max_y - min_y >= 512 {
            return;
        }
        let x0 = min_x.max(self.area.0);
        let x1 = max_x.min(self.area.2);
        let y0 = min_y.max(self.area.1);
        let y1 = max_y.min(self.area.3);
        if x0 > x1 || y0 > y1 {
            return;
        }
        // Gradients of each attribute, in 1/4096ths.
        let (dx1, dy1) = ((v[1].x - v[0].x) as i64, (v[1].y - v[0].y) as i64);
        let (dx2, dy2) = ((v[2].x - v[0].x) as i64, (v[2].y - v[0].y) as i64);
        let grad = |f: fn(&Vertex) -> i32| {
            let (a0, a1, a2) = (f(&v[0]) as i64, f(&v[1]) as i64, f(&v[2]) as i64);
            let ddx = (((a1 - a0) * dy2 - (a2 - a0) * dy1) << 12) / area;
            let ddy = (((a2 - a0) * dx1 - (a1 - a0) * dx2) << 12) / area;
            (a0, ddx, ddy)
        };
        let gr = grad(|p| p.r);
        let gg = grad(|p| p.g);
        let gb = grad(|p| p.b);
        let gu = grad(|p| p.u);
        let gv = grad(|p| p.v);
        let at = |g: (i64, i64, i64), x: i32, y: i32| {
            ((g.0 << 12) + g.1 * (x - v[0].x) as i64 + g.2 * (y - v[0].y) as i64 + 0x800) >> 12
        };
        // Edges: a pixel on an edge is drawn only if it is a top or left edge.
        let edge = |a: &Vertex, b: &Vertex| {
            let (dx, dy) = (b.x - a.x, b.y - a.y);
            let top_left = (dy == 0 && dx > 0) || dy < 0;
            (*a, *b, if top_left { 0 } else { 1 })
        };
        let edges = [edge(&v[1], &v[2]), edge(&v[2], &v[0]), edge(&v[0], &v[1])];
        for y in y0..=y1 {
            for x in x0..=x1 {
                let p = Vertex {
                    x,
                    y,
                    ..Default::default()
                };
                if edges.iter().any(|(a, b, bias)| cross(a, b, &p) < *bias) {
                    continue;
                }
                let rgb = (
                    at(gr, x, y) as i32,
                    at(gg, x, y) as i32,
                    at(gb, x, y) as i32,
                );
                let uv = (at(gu, x, y) as i32, at(gv, x, y) as i32);
                self.pixel(x, y, rgb, uv, shade);
            }
        }
    }

    fn texel(&self, u: i32, v: i32, page: u32, clut: u32) -> u16 {
        let w = self.window;
        let (mx, my, ox, oy) = (
            w & 0x1F,
            (w >> 5) & 0x1F,
            (w >> 10) & 0x1F,
            (w >> 15) & 0x1F,
        );
        let u = ((u as u32 & 0xFF) & !(mx * 8)) | ((ox & mx) * 8);
        let v = ((v as u32 & 0xFF) & !(my * 8)) | ((oy & my) * 8);
        let bx = (page & 0xF) as usize * 64;
        let by = ((page >> 4) & 1) as usize * 256;
        let row = ((by + v as usize) % VRAM_H) * VRAM_W;
        let cx = (clut & 0x3F) as usize * 16;
        let cy = ((clut >> 6) & 0x1FF) as usize;
        let lookup = |i: usize| self.vram[cy * VRAM_W + (cx + i) % VRAM_W];
        match (page >> 7) & 3 {
            0 => {
                let hw = self.vram[row + (bx + u as usize / 4) % VRAM_W];
                lookup(((hw >> ((u & 3) * 4)) & 0xF) as usize)
            }
            1 => {
                let hw = self.vram[row + (bx + u as usize / 2) % VRAM_W];
                lookup(((hw >> ((u & 1) * 8)) & 0xFF) as usize)
            }
            _ => self.vram[row + (bx + u as usize) % VRAM_W],
        }
    }

    fn pixel(&mut self, x: i32, y: i32, rgb: (i32, i32, i32), uv: (i32, i32), s: Shade) {
        let (xu, yu) = (x as usize % VRAM_W, y as usize % VRAM_H);
        let i = yu * VRAM_W + xu;
        let back = self.vram[i];
        if self.mask_check && back & 0x8000 != 0 {
            return;
        }
        let d = if s.dither { DITHER[yu & 3][xu & 3] } else { 0 };
        let five = |c: i32| ((c + d).clamp(0, 255) >> 3) as u16;
        let (mut c, semi, mask) = if s.textured {
            let t = self.texel(uv.0, uv.1, s.page, s.clut);
            if t == 0 {
                return;
            }
            let c = if s.raw {
                t & 0x7FFF
            } else {
                let m = |shift: u32, k: i32| {
                    let tc = ((t >> shift) & 31) as i32;
                    five(((tc << 3) * k) >> 7)
                };
                m(0, rgb.0) | m(5, rgb.1) << 5 | m(10, rgb.2) << 10
            };
            (c, s.semi && t & 0x8000 != 0, t & 0x8000)
        } else {
            (
                five(rgb.0) | five(rgb.1) << 5 | five(rgb.2) << 10,
                s.semi,
                0,
            )
        };
        if semi {
            let mode = if s.textured { s.page } else { self.texpage } >> 5 & 3;
            let ch = |v: u16, sh: u32| ((v >> sh) & 31) as i32;
            let mut out = 0;
            for sh in [0, 5, 10] {
                let (b, f) = (ch(back, sh), ch(c, sh));
                let v = match mode {
                    0 => (b + f) >> 1,
                    1 => b + f,
                    2 => b - f,
                    _ => b + (f >> 2),
                };
                out |= (v.clamp(0, 31) as u16) << sh;
            }
            c = out;
        }
        self.vram[i] = c | mask | if self.mask_set { 0x8000 } else { 0 };
    }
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
}
