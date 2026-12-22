//! The RDP: its command registers, its command lists in RDRAM or DMEM,
//! and what it draws.
//!
//! A command list is taken as soon as its end is written. Drawing is a
//! software rasteriser ([`draw`]) with the RDP's texture memory and loads
//! ([`tex`]), its colour combiner, blender and depth buffer. Triangles go
//! through the RDP's own edge walker, coverage and fixed point
//! ([`raster`]). It is not bit-exact: rectangles are drawn from their
//! corner rather than walked, coverage isn't stored or blended into
//! edges, the combiner rounds differently, and there is no dither.

mod draw;
mod raster;
mod tex;

pub use tex::Tile;

/// TMEM's 4 KiB.
pub type Tmem = [u8; 0x1000];

/// DP status bits.
pub mod status {
    /// Commands come from DMEM (the XBUS), not RDRAM.
    pub const XBUS: u32 = 1 << 0;
    pub const FREEZE: u32 = 1 << 1;
    pub const FLUSH: u32 = 1 << 2;
    pub const CBUF_READY: u32 = 1 << 7;
}

/// An image in RDRAM: the framebuffer, the depth buffer, or a texture to load.
#[derive(Debug, Clone, Copy, Default)]
pub struct Image {
    pub format: u32,
    /// 0 to 3: 4, 8, 16 or 32 bits a pixel.
    pub size: u32,
    pub width: u32,
    pub addr: u32,
}

/// What the commands have set up for drawing.
pub struct State {
    pub tmem: Box<Tmem>,
    /// The palette in TMEM decoded, and whether as IA16 (else RGBA16);
    /// `None` when TMEM has been loaded since.
    pub palette: Box<tex::Palette>,
    pub palette_ia: Option<bool>,
    pub tiles: [Tile; 8],
    pub color: Image,
    pub texture: Image,
    pub z_addr: u32,
    /// The scissor box, in quarter pixels: left, top, right, bottom.
    pub scissor: [u32; 4],
    pub modes: u64,
    pub combine: u64,
    pub fill: u32,
    pub fog: [u8; 4],
    pub blend: [u8; 4],
    pub prim: [u8; 4],
    pub env: [u8; 4],
    pub prim_lod_frac: u8,
    pub prim_min_level: u8,
    pub prim_z: u16,
    pub prim_dz: u16,
    pub convert: [i32; 6],
    /// The edge walker's spans and a span's coverage, kept between primitives.
    spans: Vec<raster::Span>,
    cvg: Vec<u8>,
    /// The lines this state draws: those whose number modulo `band.1` is
    /// `band.0` ([`Dp::flush`]).
    band: (u32, u32),
}

impl Default for State {
    fn default() -> Self {
        State {
            tmem: Box::new([0; 0x1000]),
            palette: Box::new([[0; 4]; 256]),
            palette_ia: None,
            tiles: [Tile::default(); 8],
            color: Image::default(),
            texture: Image::default(),
            z_addr: 0,
            scissor: [0; 4],
            modes: 0,
            combine: 0,
            fill: 0,
            fog: [0; 4],
            blend: [0; 4],
            prim: [0; 4],
            env: [0; 4],
            prim_lod_frac: 0,
            prim_min_level: 0,
            prim_z: 0,
            prim_dz: 0,
            convert: [0; 6],
            spans: Vec::new(),
            cvg: Vec::new(),
            band: (0, 1),
        }
    }
}

fn rgba(w: u64) -> [u8; 4] {
    (w as u32).to_be_bytes()
}

#[derive(Default)]
pub struct Dp {
    pub start: u32,
    pub end: u32,
    pub current: u32,
    pub status: u32,
    /// Commands taken so far, for tests.
    pub commands: u64,
    pub state: State,
    /// Commands taken but not yet drawn, their words end to end, and what
    /// they draw to ([`Dp::flush`]).
    pending: Vec<u64>,
    track: Track,
    /// The states of jobs past the first, which `state` is.
    lanes: Vec<State>,
}

/// What the pending commands write, so a texture load from it waits for
/// them: the images as they set them, and the bytes they may draw to.
#[derive(Default)]
struct Track {
    color: Image,
    z: u32,
    texture: Image,
    /// Lines down to the scissor's bottom.
    lines: u32,
    drawn: Vec<(u32, u32)>,
}

/// Bytes in `pixels` pixels of `size` (0 to 3: 4 to 32 bits).
fn bytes(pixels: u32, size: u32) -> u32 {
    (pixels << size) >> 1
}

impl Track {
    /// The pending commands may draw to the colour and depth images, down
    /// to the scissor's bottom.
    fn draws(&mut self) {
        let c = self.color;
        let stride = bytes(c.width, c.size);
        for (at, stride) in [(c.addr, stride), (self.z, c.width * 2)] {
            let range = (at, at + stride * self.lines);
            if !self.drawn.contains(&range) {
                self.drawn.push(range);
            }
        }
    }

    /// Whether a load of rows up to `row` (and `bytes` into it) of the
    /// texture image reads what the pending commands may draw.
    fn reads_drawn(&self, row: u32, extra: u32) -> bool {
        let t = self.texture;
        let (start, end) = (t.addr, t.addr + bytes(t.width, t.size) * (row + 1) + extra);
        self.drawn.iter().any(|&(a, b)| start < b && a < end)
    }
}

/// A command's length in 64-bit words, by its number.
pub fn command_words(id: u32) -> u32 {
    match id {
        // Triangles: edges, then shade, texture and depth coefficients.
        0x08..=0x0F => {
            4 + if id & 4 != 0 { 8 } else { 0 }
                + if id & 2 != 0 { 8 } else { 0 }
                + if id & 1 != 0 { 2 } else { 0 }
        }
        // Texture rectangles.
        0x24 | 0x25 => 2,
        _ => 1,
    }
}

impl Dp {
    pub fn read(&self, reg: u32) -> u32 {
        match reg {
            0x00 => self.start,
            0x04 => self.end,
            0x08 => self.current,
            0x0C => self.status | status::CBUF_READY,
            _ => 0,
        }
    }

    /// Write a register. Writing the end runs the commands up to it from
    /// `rdram` or `dmem`; returns whether they held a full sync.
    pub fn write(&mut self, reg: u32, v: u32, rdram: &mut [u8], dmem: &[u8]) -> bool {
        match reg {
            0x00 => {
                self.start = v & 0xFF_FFF8;
                self.current = self.start;
            }
            0x04 => {
                self.end = v & 0xFF_FFF8;
                return self.run(rdram, dmem);
            }
            0x0C => {
                let mut s = self.status;
                for (bit, clear) in [(status::XBUS, 0), (status::FREEZE, 2), (status::FLUSH, 4)] {
                    if v & (1 << clear) != 0 {
                        s &= !bit;
                    }
                    if v & (1 << (clear + 1)) != 0 {
                        s |= bit;
                    }
                }
                self.status = s;
            }
            _ => {}
        }
        false
    }

    fn word(&self, at: u32, rdram: &[u8], dmem: &[u8]) -> u64 {
        let b = |i: u32| {
            if self.status & status::XBUS != 0 {
                dmem[((at + i) & 0xFFF) as usize]
            } else {
                rdram
                    .get(((at + i) & 0x7F_FFFF) as usize)
                    .copied()
                    .unwrap_or(0)
            }
        };
        (0..8).fold(0u64, |v, i| v << 8 | b(i) as u64)
    }

    /// Take the commands from the current address to the end. They are
    /// drawn at a full sync, when the frame is shown, or before a texture
    /// load from what they draw ([`Dp::flush`]).
    fn run(&mut self, rdram: &mut [u8], dmem: &[u8]) -> bool {
        let mut sync = false;
        let mut words = [0u64; 22];
        while self.current < self.end {
            let first = self.word(self.current, rdram, dmem);
            let id = (first >> 56) as u32 & 0x3F;
            let n = command_words(id);
            if self.current + n * 8 > self.end {
                // The rest of the command isn't there yet.
                break;
            }
            for (i, w) in words.iter_mut().enumerate().take(n as usize) {
                *w = self.word(self.current + i as u32 * 8, rdram, dmem);
            }
            self.current += n * 8;
            self.commands += 1;
            self.take(id, &words[..n as usize], rdram);
            if id == 0x29 {
                sync = true;
                self.flush(rdram);
            }
        }
        sync
    }

    /// Queue a command, drawing what is queued first if it loads a
    /// texture from what that draws.
    fn take(&mut self, id: u32, w: &[u64], rdram: &mut [u8]) {
        let c = w[0];
        let f = |shift: u32, bits: u32| ((c >> shift) & ((1 << bits) - 1)) as u32;
        let t = &mut self.track;
        let hazard = match id {
            0x08..=0x0F | 0x24 | 0x25 | 0x36 => {
                t.draws();
                false
            }
            0x2D => {
                t.lines = (f(0, 12) >> 2) + 1;
                false
            }
            0x3D | 0x3F => {
                let image = Image {
                    format: f(53, 3),
                    size: f(51, 2),
                    width: f(32, 10) + 1,
                    addr: f(0, 26),
                };
                if id == 0x3D {
                    t.texture = image;
                } else {
                    t.color = image;
                }
                false
            }
            0x3E => {
                t.z = f(0, 26);
                false
            }
            // Loads: rows to the bottom of the tile, and texels along it.
            0x30 => t.reads_drawn(f(0, 12) >> 2, bytes(f(12, 12) >> 2, 3) + 8),
            0x33 => t.reads_drawn(f(32, 12), bytes(f(12, 12) + 1, 3) + 8),
            0x34 => t.reads_drawn(f(0, 12) >> 2, bytes(f(12, 12) >> 2, 3) + 8),
            _ => false,
        };
        if hazard {
            self.flush(rdram);
        }
        self.pending.extend_from_slice(w);
    }

    /// Draw the queued commands. Each job runs all of them on its own copy
    /// of the state, drawing only its lines, so what is drawn doesn't
    /// depend on how many jobs there are.
    pub fn flush(&mut self, rdram: &mut [u8]) {
        if self.pending.is_empty() {
            return;
        }
        let jobs = hoist_core::jobs::threads().min(MAX_JOBS);
        let pending = std::mem::take(&mut self.pending);
        if jobs == 1 {
            self.state.band = (0, 1);
            self.state.execute_all(&pending, rdram);
        } else {
            self.lanes.resize_with(jobs - 1, State::default);
            for lane in &mut self.lanes {
                lane.copy_from(&self.state);
            }
            let states: Vec<std::sync::Mutex<&mut State>> = std::iter::once(&mut self.state)
                .chain(self.lanes.iter_mut())
                .map(std::sync::Mutex::new)
                .collect();
            let ram = Shared(rdram.as_mut_ptr(), rdram.len());
            hoist_core::jobs::run(jobs, &|j| {
                let mut state = states[j].lock().unwrap_or_else(|e| e.into_inner());
                state.band = (j as u32, jobs as u32);
                state.execute_all(&pending, ram.slice());
            });
        }
        self.track.drawn.clear();
        let mut pending = pending;
        pending.clear();
        self.pending = pending;
    }
}

/// The most jobs a flush is split into.
const MAX_JOBS: usize = 16;

/// RDRAM as the jobs of a flush share it.
#[derive(Clone, Copy)]
struct Shared(*mut u8, usize);

// SAFETY: see `Shared::slice`.
unsafe impl Send for Shared {}
unsafe impl Sync for Shared {}

impl Shared {
    /// RDRAM, for one job. Jobs draw disjoint lines of the colour and
    /// depth images, and load textures only from memory no queued command
    /// draws to (`Dp::take` draws first otherwise); other reads are of
    /// memory the job itself writes.
    #[allow(clippy::mut_from_ref)]
    fn slice(&self) -> &mut [u8] {
        // SAFETY: as above, no byte is written by one job and touched by another.
        unsafe { std::slice::from_raw_parts_mut(self.0, self.1) }
    }
}

impl State {
    /// A copy of `other`'s state (not its scratch space).
    fn copy_from(&mut self, other: &State) {
        self.tmem.copy_from_slice(&other.tmem[..]);
        self.palette.copy_from_slice(&other.palette[..]);
        self.palette_ia = other.palette_ia;
        self.tiles = other.tiles;
        self.color = other.color;
        self.texture = other.texture;
        self.z_addr = other.z_addr;
        self.scissor = other.scissor;
        self.modes = other.modes;
        self.combine = other.combine;
        self.fill = other.fill;
        self.fog = other.fog;
        self.blend = other.blend;
        self.prim = other.prim;
        self.env = other.env;
        self.prim_lod_frac = other.prim_lod_frac;
        self.prim_min_level = other.prim_min_level;
        self.prim_z = other.prim_z;
        self.prim_dz = other.prim_dz;
        self.convert = other.convert;
    }

    /// Whether this state draws line `y`.
    #[inline(always)]
    fn owns(&self, y: i32) -> bool {
        let (job, jobs) = self.band;
        jobs == 1 || (y as u32) % jobs == job
    }

    /// Carry out commands, their words end to end.
    fn execute_all(&mut self, words: &[u64], rdram: &mut [u8]) {
        let mut at = 0;
        while at < words.len() {
            let id = (words[at] >> 56) as u32 & 0x3F;
            let n = command_words(id) as usize;
            self.execute(id, &words[at..at + n], rdram);
            at += n;
        }
    }

    fn execute(&mut self, id: u32, w: &[u64], rdram: &mut [u8]) {
        let s = self;
        let c = w[0];
        let f = |shift: u32, bits: u32| ((c >> shift) & ((1 << bits) - 1)) as u32;
        match id {
            0x08..=0x0F => s.triangle(w, rdram),
            0x24 | 0x25 => s.texture_rectangle(w, id == 0x25, rdram),
            0x2C => {
                for (i, k) in s.convert.iter_mut().enumerate() {
                    let v = f(45 - i as u32 * 9, 9);
                    *k = ((v << 23) as i32) >> 23;
                }
            }
            0x2D => s.scissor = [f(44, 12), f(32, 12), f(12, 12), f(0, 12)],
            0x2E => {
                s.prim_z = f(16, 16) as u16;
                s.prim_dz = f(0, 16) as u16;
            }
            0x2F => s.modes = c,
            0x30 => s.load_tlut(f(24, 3) as usize, f(44, 12), f(12, 12), rdram),
            0x32 | 0x35 => {
                let t = &mut s.tiles[f(24, 3) as usize];
                if id == 0x32 {
                    t.sl = f(44, 12);
                    t.tl = f(32, 12);
                    t.sh = f(12, 12);
                    t.th = f(0, 12);
                } else {
                    t.format = f(53, 3);
                    t.size = f(51, 2);
                    t.line = f(41, 9);
                    t.tmem = f(32, 9);
                    t.palette = f(20, 4);
                    t.ct = c >> 19 & 1 != 0;
                    t.mt = c >> 18 & 1 != 0;
                    t.mask_t = f(14, 4);
                    t.shift_t = f(10, 4);
                    t.cs = c >> 9 & 1 != 0;
                    t.ms = c >> 8 & 1 != 0;
                    t.mask_s = f(4, 4);
                    t.shift_s = f(0, 4);
                }
            }
            0x33 => s.load_block(
                f(24, 3) as usize,
                f(44, 12),
                f(32, 12),
                f(12, 12),
                f(0, 12),
                rdram,
            ),
            0x34 => s.load_tile(
                f(24, 3) as usize,
                [f(44, 12), f(32, 12), f(12, 12), f(0, 12)],
                rdram,
            ),
            0x36 => s.fill_rectangle([f(12, 12), f(0, 12), f(44, 12), f(32, 12)], rdram),
            0x37 => s.fill = c as u32,
            0x38 => s.fog = rgba(c),
            0x39 => s.blend = rgba(c),
            0x3A => {
                s.prim = rgba(c);
                s.prim_lod_frac = f(32, 8) as u8;
                s.prim_min_level = f(40, 5) as u8;
            }
            0x3B => s.env = rgba(c),
            0x3C => s.combine = c,
            0x3D | 0x3F => {
                let image = Image {
                    format: f(53, 3),
                    size: f(51, 2),
                    width: f(32, 10) + 1,
                    addr: f(0, 26),
                };
                if id == 0x3D {
                    s.texture = image;
                } else {
                    s.color = image;
                }
            }
            0x3E => s.z_addr = f(0, 26),
            // Syncs, keys, and no-ops.
            _ => {}
        }
    }
}
