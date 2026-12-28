//! The RDP: its command registers, its command lists in RDRAM or DMEM,
//! and what it draws.
//!
//! A command list is taken as soon as its end is written, unless the RDP
//! is frozen: then it waits, and one more after it. Drawing is a
//! software rasteriser ([`draw`]) with the RDP's texture memory and loads
//! ([`tex`]), its colour combiner, blender and depth buffer. Triangles go
//! through the RDP's own edge walker, coverage and fixed point
//! ([`raster`]). It is not bit-exact: rectangles are drawn from their
//! corner rather than walked, coverage isn't stored or blended into
//! edges, and there is no dither.

mod draw;
mod eight;
mod raster;
mod shared;
mod span;
mod tex;

use shared::{Ram, Shared};
pub use tex::Tile;

/// TMEM's 4 KiB.
pub type Tmem = [u8; 0x1000];

/// DP status bits.
pub mod status {
    /// Commands come from DMEM (the XBUS), not RDRAM.
    pub const XBUS: u32 = 1 << 0;
    /// Commands wait until it is cleared.
    pub const FREEZE: u32 = 1 << 1;
    pub const FLUSH: u32 = 1 << 2;
    pub const CBUF_READY: u32 = 1 << 7;
    /// The list after the one being taken has its end.
    pub const END_VALID: u32 = 1 << 9;
    /// The list after the one being taken has its start.
    pub const START_VALID: u32 = 1 << 10;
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

impl Image {
    /// Bytes a pixel takes when drawn to.
    fn pixel_bytes(&self) -> u32 {
        match self.size {
            3 => 4,
            2 => 2,
            _ => 1,
        }
    }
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
    /// Primitives drawn so far: what the noise of each comes from.
    noise: u32,
    /// A span's coverage, and how the last primitive's pixels were treated
    /// ([`State::setup`]), kept between primitives. Made with the state, as a
    /// job must not allocate them ([`jobs`]).
    ///
    /// [`jobs`]: hoist_core::jobs
    cvg: Vec<u8>,
    ready: Option<Box<draw::Setup>>,
    /// Whether a command has changed how pixels are treated since.
    changed: bool,
    /// The lines this state draws: those whose number modulo `band.1` is
    /// `band.0` ([`Dp::flush`]).
    band: (u32, u32),
    /// Draw every pixel on its own ([`State::pixel`]), to compare with.
    #[cfg(test)]
    singly: bool,
    /// How many spans were drawn eight pixels at a time.
    #[cfg(test)]
    together: std::cell::Cell<u32>,
}

impl Default for State {
    fn default() -> Self {
        let mut state = State {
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
            noise: 0,
            cvg: vec![0; 1024],
            ready: None,
            changed: true,
            band: (0, 1),
            #[cfg(test)]
            singly: false,
            #[cfg(test)]
            together: Default::default(),
        };
        state.ready = Some(Box::new(state.decide()));
        state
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
    /// The start and end of the list waiting for a frozen one.
    next: (u32, u32),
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

/// What the pending commands read and write, so that a command whose order
/// against them matters waits for them. Jobs run the commands side by
/// side, each on its own lines ([`State::owns`]), so between two commands
/// only bytes that are on the same line of the same image keep their order.
#[derive(Default)]
struct Track {
    /// The state that says where commands draw, as they set it.
    color: Image,
    z: u32,
    texture: Image,
    modes: u64,
    /// The scissor's right and bottom, in quarter pixels.
    right: u32,
    bottom: u32,
    /// What may be drawn to, an entry for each way its lines are laid out,
    /// and what is loaded from.
    drawn: Vec<Lines>,
    loaded: Vec<Bytes>,
    /// The pending draws can't be split into lines: one job runs them.
    alone: bool,
}

/// A run of bytes in RDRAM: its start and end.
type Bytes = (u32, u32);

fn overlap(a: Bytes, b: Bytes) -> bool {
    a.0 < b.1 && b.0 < a.1
}

/// `len` bytes of RDRAM at `addr`, which wraps at its 8 MiB.
fn ram(addr: u32, len: u32) -> Bytes {
    let at = addr & 0x7F_FFFF;
    if at + len > 0x80_0000 {
        return (0, 0x80_0000);
    }
    (at, at + len)
}

/// Lines of an image that commands may draw to.
#[derive(Clone, Copy, PartialEq)]
struct Lines {
    /// Where line 0 is, and how far apart lines are.
    addr: u32,
    stride: u32,
    bytes: Bytes,
}

impl Lines {
    /// Whether the same memory is on other lines of `o`, so that different
    /// jobs may draw it.
    fn clashes(&self, o: &Lines) -> bool {
        (self.addr, self.stride) != (o.addr, o.stride) && overlap(self.bytes, o.bytes)
    }
}

/// What one command may draw to: the colour image, and the depth image if
/// its modes use it.
struct Target {
    color: Lines,
    z: Option<Lines>,
    /// Its own lines share memory.
    alone: bool,
}

impl Track {
    /// What draw command `id` may draw to, within the scissor.
    fn target(&self, id: u32) -> Target {
        let cycle = (self.modes >> 52 & 3) as u32;
        // Triangles in copy and fill modes draw the pixel at the scissor.
        let right = if id < 0x10 && cycle >= draw::COPY {
            (self.right >> 2) + 1
        } else {
            self.right.div_ceil(4)
        };
        let lines = |addr: u32, pixel: u32| {
            let stride = self.color.width * pixel;
            Lines {
                addr,
                stride,
                bytes: ram(addr, (self.bottom >> 2) * stride + right * pixel),
            }
        };
        let color = lines(self.color.addr, self.color.pixel_bytes());
        // The depth test and update, which filling doesn't do.
        let fills = cycle == draw::FILL && !matches!(id, 0x24 | 0x25);
        let z = (!fills && self.modes & 0x30 != 0).then(|| lines(self.z & !1, 2));
        // Past the image's width a line runs into the next.
        let alone = right > self.color.width || z.is_some_and(|z| z.clashes(&color));
        Target { color, z, alone }
    }

    /// Whether the pending commands must be drawn before one drawing to `t`.
    fn clashes(&self, t: &Target) -> bool {
        if !self.drawn.is_empty() && self.alone != t.alone {
            return true;
        }
        [Some(t.color), t.z].iter().flatten().any(|l| {
            // What is drawn to already was checked when it was first.
            let known =
                |d: &Lines| (d.addr, d.stride) == (l.addr, l.stride) && l.bytes.1 <= d.bytes.1;
            !self.drawn.iter().any(known)
                && (self.drawn.iter().any(|d| d.clashes(l))
                    || self.loaded.iter().any(|&b| overlap(b, l.bytes)))
        })
    }

    /// A command drawing to `t` is queued.
    fn draws(&mut self, t: &Target) {
        self.alone = t.alone;
        for l in [Some(t.color), t.z].into_iter().flatten() {
            match self
                .drawn
                .iter_mut()
                .find(|d| (d.addr, d.stride) == (l.addr, l.stride))
            {
                Some(d) => d.bytes.1 = d.bytes.1.max(l.bytes.1),
                None => self.drawn.push(l),
            }
        }
    }

    /// The bytes of the texture image a load command reads, if any.
    fn load(&self, id: u32, c: u64) -> Option<Bytes> {
        let f = |shift: u32| (c >> shift) as u32 & 0xFFF;
        let (sl, tl, sh, th) = (f(44), f(32), f(12), f(0));
        let t = self.texture;
        if id == 0x30 {
            let run = tex::TlutRun::new(&t, [sl, tl, sh, th])?;
            return Some(ram(run.start, run.entries * run.step));
        }
        // Bytes to `n` texels, or to the end of the last of them.
        let to = |n: u32| (n << t.size) >> 1;
        let past = |n: u32| (n << t.size).div_ceil(2);
        let (start, end) = match id {
            // One run, in whole 64-bit words.
            0x33 => {
                let start = to(tl * t.width + sl);
                let len = past((sh + 1).saturating_sub(sl)).next_multiple_of(8);
                (start, start + len)
            }
            // Rows of a tile.
            _ => {
                let [sl, tl, sh, th] = [sl, tl, sh, th].map(|v| v >> 2);
                if th < tl {
                    return None;
                }
                let len = past((sh + 1).saturating_sub(sl));
                (to(tl * t.width + sl), to(th * t.width + sl) + len)
            }
        };
        (start < end).then(|| ram(t.addr + start, end - start))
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
    /// `rdram` or `dmem`, and so does ending a freeze; returns whether they
    /// held a full sync.
    pub fn write(&mut self, reg: u32, v: u32, rdram: &mut [u8], dmem: &[u8]) -> bool {
        match reg {
            0x00 => {
                self.start = v & 0xFF_FFF8;
                self.status |= status::START_VALID;
            }
            0x04 => {
                let end = v & 0xFF_FFF8;
                if self.status & status::START_VALID == 0 {
                    self.end = end;
                } else if self.status & status::FREEZE != 0 && self.current < self.end {
                    self.next = (self.start, end);
                    self.status |= status::END_VALID;
                } else {
                    (self.current, self.end) = (self.start, end);
                    self.status &= !status::START_VALID;
                }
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
                return self.run(rdram, dmem);
            }
            _ => {}
        }
        false
    }

    /// The command word at `at`, a multiple of 8.
    fn word(&self, at: u32, rdram: &[u8], dmem: &[u8]) -> u64 {
        let (memory, at) = if self.status & status::XBUS != 0 {
            (dmem, at & 0xFFF)
        } else {
            (rdram, at & 0x7F_FFFF)
        };
        let word = memory.get(at as usize..).and_then(|m| m.first_chunk());
        word.map_or(0, |&w| u64::from_be_bytes(w))
    }

    /// Take the lists written, unless frozen. Returns whether they held a
    /// full sync.
    fn run(&mut self, rdram: &mut [u8], dmem: &[u8]) -> bool {
        if self.status & status::FREEZE != 0 {
            return false;
        }
        let mut sync = self.take_list(rdram, dmem);
        if self.status & status::END_VALID != 0 {
            self.status &= !(status::START_VALID | status::END_VALID);
            (self.current, self.end) = self.next;
            sync |= self.take_list(rdram, dmem);
        }
        sync
    }

    /// Take the commands from the current address to the end. They are
    /// drawn at a full sync, when the frame is shown, or before a command
    /// whose order against them matters ([`Dp::flush`]).
    fn take_list(&mut self, rdram: &mut [u8], dmem: &[u8]) -> bool {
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

    /// Queue a command, drawing what is queued first if side by side they
    /// could touch the same memory out of order ([`Track`]).
    fn take(&mut self, id: u32, w: &[u64], rdram: &mut [u8]) {
        let c = w[0];
        let f = |shift: u32, bits: u32| ((c >> shift) & ((1 << bits) - 1)) as u32;
        match id {
            0x08..=0x0F | 0x24 | 0x25 | 0x36 => {
                let target = self.track.target(id);
                if self.track.clashes(&target) {
                    self.flush(rdram);
                }
                self.track.draws(&target);
            }
            0x30 | 0x33 | 0x34 => {
                if let Some(read) = self.track.load(id, c) {
                    if self.track.drawn.iter().any(|d| overlap(d.bytes, read)) {
                        self.flush(rdram);
                    }
                    self.track.loaded.push(read);
                }
            }
            0x2D => (self.track.right, self.track.bottom) = (f(12, 12), f(0, 12)),
            0x2F => self.track.modes = c,
            0x3D | 0x3F => {
                let image = Image {
                    format: f(53, 3),
                    size: f(51, 2),
                    width: f(32, 10) + 1,
                    addr: f(0, 26),
                };
                if id == 0x3D {
                    self.track.texture = image;
                } else {
                    self.track.color = image;
                }
            }
            0x3E => self.track.z = f(0, 26),
            _ => {}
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
        let jobs = if self.track.alone {
            1
        } else {
            hoist_core::jobs::threads().min(MAX_JOBS)
        };
        let pending = std::mem::take(&mut self.pending);
        if jobs == 1 {
            self.state.band = (0, 1);
            self.state.execute_all(&pending, Ram::new(rdram));
        } else {
            self.lanes.resize_with(jobs - 1, State::default);
            for lane in &mut self.lanes {
                lane.copy_from(&self.state);
            }
            let states: Vec<std::sync::Mutex<&mut State>> = std::iter::once(&mut self.state)
                .chain(self.lanes.iter_mut())
                .map(std::sync::Mutex::new)
                .collect();
            // SAFETY: jobs draw different lines, of images that don't overlap on
            // other lines, and load textures only from memory that no queued
            // command draws to: `take` drew first otherwise. Whatever else
            // they read is a pixel they draw themselves.
            let shared = unsafe { Shared::new(rdram) };
            hoist_core::jobs::run(jobs, &|j| {
                let mut state = states[j].lock().unwrap_or_else(|e| e.into_inner());
                state.band = (j as u32, jobs as u32);
                state.execute_all(&pending, shared.ram());
            });
        }
        self.track.drawn.clear();
        self.track.loaded.clear();
        let mut pending = pending;
        pending.clear();
        self.pending = pending;
    }
}

/// The lines of a primitive that one job draws ([`State::lines`]).
type OwnLines = std::iter::StepBy<std::ops::Range<i32>>;

/// The most jobs a flush is split into.
const MAX_JOBS: usize = 16;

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
        self.noise = other.noise;
        self.changed = true;
    }

    /// The lines this state draws of those from `y0`, which isn't negative, up
    /// to `y1`: the others aren't looked at.
    #[inline(always)]
    fn lines(&self, y0: i32, y1: i32) -> OwnLines {
        let (job, jobs) = self.band;
        let past = (job + jobs - y0 as u32 % jobs) % jobs;
        (y0 + past as i32..y1).step_by(jobs as usize)
    }

    /// Carry out commands, their words end to end.
    fn execute_all(&mut self, words: &[u64], rdram: Ram<'_>) {
        let mut at = 0;
        while at < words.len() {
            let id = (words[at] >> 56) as u32 & 0x3F;
            let n = command_words(id) as usize;
            self.execute(id, &words[at..at + n], rdram);
            at += n;
        }
    }

    fn execute(&mut self, id: u32, w: &[u64], rdram: Ram<'_>) {
        let s = self;
        let c = w[0];
        let f = |shift: u32, bits: u32| ((c >> shift) & ((1 << bits) - 1)) as u32;
        // Drawing, syncs, the scissor, the fill colour and the images leave
        // how pixels are treated as it was. Any other command may change it.
        if !matches!(id, 0x08..=0x0F | 0x24..=0x29 | 0x2D | 0x36 | 0x37 | 0x3D..=0x3F) {
            s.changed = true;
        }
        #[cfg(test)]
        if s.singly {
            s.changed = true;
        }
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
            0x30 => s.load_tlut(
                f(24, 3) as usize,
                [f(44, 12), f(32, 12), f(12, 12), f(0, 12)],
                rdram,
            ),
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

#[cfg(test)]
mod tests {
    use super::*;

    const RAM: usize = 0x80_0000;
    const SYNC: u64 = 0x29 << 56;

    fn image(id: u64, size: u64, width: u64, addr: u64) -> u64 {
        id << 56 | size << 51 | (width - 1) << 32 | addr
    }

    /// Bounds in whole pixels, as rectangles and tiles have them.
    fn bounds(x0: u64, y0: u64, x1: u64, y1: u64) -> u64 {
        (x1 * 4) << 44 | (y1 * 4) << 32 | (x0 * 4) << 12 | (y0 * 4)
    }

    fn scissor(w: u64, h: u64) -> u64 {
        0x2D << 56 | (w * 4) << 12 | (h * 4)
    }

    fn modes(cycle: u32, low: u64) -> u64 {
        0x2F << 56 | (cycle as u64) << 52 | low
    }

    /// Run `commands` over `rdram`: on the pool's threads, or drawn one by
    /// one on this one.
    fn draw(commands: &[Vec<u64>], serial: bool, rdram: &mut [u8]) {
        let mut dp = Dp::default();
        for w in commands {
            let id = (w[0] >> 56) as u32 & 0x3F;
            if serial {
                dp.state.execute(id, w, Ram::new(rdram));
            } else {
                dp.take(id, w, rdram);
            }
        }
        dp.flush(rdram);
    }

    #[test]
    fn drawing_allocates_no_buffers() {
        let mut rdram = vec![0; RAM];
        let mut state = State::default();
        let buffers = |s: &State| (s.cvg.as_ptr(), s.ready.as_deref().map(std::ptr::from_ref));
        let before = buffers(&state);
        state.execute(0x08, &[0x08 << 56, 0, 0, 0], Ram::new(&mut rdram));
        assert_eq!(buffers(&state), before);
    }

    /// Small images, textures and depth buffers in a few KiB, so that they
    /// often overlap: whatever they are, threads must not change the picture.
    #[test]
    fn threads_draw_what_one_does() {
        hoist_core::jobs::set_threads(8);
        const AT: u64 = 0x1_0000;
        const WINDOW: std::ops::Range<usize> = 0xF000..0x1_8000;
        let mut seed = 1u64;
        let mut rng = move |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 20) % n
        };
        let mut one = vec![0u8; RAM];
        let mut many = vec![0u8; RAM];
        for round in 0..2000 {
            let mut list = vec![
                vec![scissor(16, 16)],
                vec![image(0x3F, 2, 16, AT)],
                vec![image(0x3D, 2, 16, AT)],
            ];
            for _ in 0..60 {
                let addr = AT + rng(48) * 32;
                let width = [16, 16, 16, 24, 32][rng(5) as usize];
                let size = [2, 2, 2, 1, 3][rng(5) as usize];
                let (x, y) = (rng(12), rng(12));
                let area = bounds(x, y, x + rng(20), y + rng(20));
                let command = match rng(12) {
                    0 => vec![image(0x3F, size, width, addr)],
                    1 => vec![image(0x3D, size, width, addr)],
                    2 => vec![0x3E << 56 | addr],
                    3 => vec![scissor(8 + rng(12), 8 + rng(12))],
                    // Depth, coverage and blending with memory, or none.
                    4 => vec![
                        modes(rng(4) as u32, rng(4) << 4 | rng(2) << 6 | rng(2) << 14) | 0x50 << 16,
                    ],
                    5 => vec![0x37 << 56 | rng(1 << 32)],
                    6 => vec![0x2E << 56 | rng(1 << 15) << 16],
                    7 => {
                        list.push(vec![0x35 << 56 | size << 51 | 4 << 41]);
                        vec![0x34 << 56 | rng(8) << 46 | rng(8) << 34 | 15 << 14 | rng(16) << 2]
                    }
                    8 => vec![0x33 << 56 | rng(4) << 32 | rng(256) << 12],
                    9 => vec![0x24 << 56 | area, 4 << 26 | 1 << 10],
                    10 => {
                        // Straight down on the left, sloping in on the right.
                        let (top, end) = (y * 4, (y + 4 + rng(12)) * 4);
                        vec![
                            0x08 << 56 | 1 << 55 | end << 32 | end << 16 | top,
                            (x + 16) << 48,
                            x << 48,
                            (x + 16) << 48 | (rng(1 << 16) | 0xFFFF_0000),
                        ]
                    }
                    _ => vec![0x36 << 56 | area],
                };
                list.push(command);
            }
            list.push(vec![SYNC]);
            for (i, b) in one[WINDOW].iter_mut().enumerate() {
                *b = (i as u64 * 7 + round) as u8;
            }
            many[WINDOW].copy_from_slice(&one[WINDOW]);
            draw(&list, true, &mut one);
            draw(&list, false, &mut many);
            let wrong = WINDOW.filter(|&i| one[i] != many[i]).count();
            assert_eq!(wrong, 0, "round {round}: {list:x?}");
        }
        assert!(one == many, "drawn outside the window");
    }

    /// Random numbers, the same ones each run.
    fn random(mut seed: u64) -> impl FnMut(u64) -> u64 {
        move |n| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 8) % n
        }
    }

    /// Triangle command `id` in some 64 by 64 pixels: edges at random, mostly
    /// whole ones, and coefficients of every size.
    fn triangle(id: u64, rng: &mut impl FnMut(u64) -> u64) -> Vec<u64> {
        let flip = rng(2);
        let mut lines = [0; 3].map(|_| rng(64 * 4));
        lines.sort();
        let [yh, ym, yl] = lines;
        let mut edge = |x: u64| {
            let slope = (rng(1 << 19) as i64 - (1 << 18)) >> rng(12);
            (x << 16 | rng(1 << 16)) << 32 | (slope as u64 & 0xFFFF_FFFF)
        };
        // The major edge is on the left when flipped.
        let (l, r) = (edge(8 + yh % 24), edge(32 + ym % 32));
        let low = edge(16 + yl % 40);
        let (major, minor) = if flip != 0 { (l, r) } else { (r, l) };
        let head = rng(8) << 51 | rng(8) << 48 | flip << 55;
        let mut w = vec![
            id << 56 | head | yl << 32 | ym << 16 | yh,
            low,
            major,
            minor,
        ];
        // Each number in two words, its whole part and its fraction: a value,
        // its step in x, along the edge, and in y.
        let mut group = |sizes: [u32; 4]| {
            let mut words = [0u64; 8];
            for (lane, size) in sizes.into_iter().enumerate() {
                for step in 0..4 {
                    let small = if step == 0 { 0 } else { 5 + rng(10) as u32 };
                    let v = (rng(1 << 32) as u32 as i32) >> (size + small).min(31);
                    let (int, frac) = [(0, 2), (1, 3), (4, 6), (5, 7)][step];
                    // Shade and w start positive, mostly.
                    let v = if step == 0 && size > 0 {
                        v & i32::MAX
                    } else {
                        v
                    };
                    let at = 48 - lane * 16;
                    words[int] |= (v as u32 as u64 >> 16) << at;
                    words[frac] |= (v as u32 as u64 & 0xFFFF) << at;
                }
            }
            words
        };
        if id & 4 != 0 {
            w.extend(group([7; 4]));
        }
        if id & 2 != 0 {
            w.extend(group([0, 0, 1, 0]));
        }
        if id & 1 != 0 {
            let z = rng(1 << 31) >> rng(4);
            let step = |v: u64| (v as i64 - (1 << 23)) as u64 & 0xFFFF_FFFF;
            w.push(z << 32 | step(rng(1 << 24)));
            w.push(step(rng(1 << 24)) << 32 | step(rng(1 << 24)));
        }
        w
    }

    /// Every pixel drawn at once with others is as it is drawn on its own,
    /// whatever the modes, the combiner, the tiles and the primitive.
    #[test]
    fn eight_pixels_are_drawn_as_one_is() {
        const AT: u64 = 0x1_0000;
        let windows = [0xF000..0x1_E000, RAM - 0x9000..RAM, 0..0x9000];
        let mut rng = random(3);
        let mut singly = vec![0u8; RAM];
        let mut eight = vec![0u8; RAM];
        let (mut drawn, mut spans) = (0, 0);
        for round in 0..6000 {
            // The images: anywhere, or one after the other.
            let size = [2, 2, 2, 3, 1][rng(5) as usize];
            let width = 64 + rng(3) * 8;
            let (color, z) = match rng(12) {
                0 => (AT + rng(1 << 13), AT + rng(1 << 13)),
                1 => (RAM as u64 - 0x2000, AT),
                2 => (AT, RAM as u64 - 0x1000),
                _ => (AT + rng(16) * 2, AT + 0x8000 + rng(16) * 2),
            };
            let mut state = [State::default(), State::default()];
            state[0].singly = true;
            for (i, b) in state[0].tmem.iter_mut().enumerate() {
                *b = (rng(256) >> (i as u64 / 64 % 4)) as u8;
            }
            state[1].tmem = state[0].tmem.clone();
            let memory = [0, 0, 0xFF, 1][rng(4) as usize];
            for w in windows.clone() {
                for b in &mut singly[w.clone()] {
                    *b = if memory == 1 { rng(256) as u8 } else { memory };
                }
                eight[w.clone()].copy_from_slice(&singly[w]);
            }
            let mut list = vec![
                vec![image(0x3F, size, width, color)],
                vec![0x3E << 56 | z],
                vec![scissor(48 + rng(17), 48 + rng(17)) | rng(40) << 44 | rng(40) << 32],
            ];
            for tile in 0..8 {
                let format = rng(5) << 53 | rng(4) << 51;
                let place = rng(17) << 41 | rng(512) << 32;
                list.push(vec![
                    0x35 << 56 | format | place | tile << 24 | rng(1 << 24) & 0xF_FFFF,
                ]);
                let bounds = rng(256) << 44 | rng(256) << 32 | rng(1024) << 12 | rng(1024);
                list.push(vec![0x32 << 56 | bounds | tile << 24]);
            }
            for n in 0..6 {
                // One or two cycles, and any other modes. Most have perspective,
                // and no alpha compare.
                let most = (rng(4) != 0) as u64;
                let compare = if rng(4) == 3 { rng(4) } else { 0 };
                let other = rng(1 << 52) & !(1 << 51 | 3);
                let set = [
                    0x38 << 56 | rng(1 << 32),
                    0x39 << 56 | rng(1 << 32),
                    0x3B << 56 | rng(1 << 32),
                    0x3A << 56 | rng(1 << 45),
                    0x2E << 56 | rng(1 << 32),
                    0x2C << 56 | rng(1 << 54),
                    0x3C << 56 | rng(1 << 56),
                    0x2F << 56 | rng(2) << 52 | most << 51 | other | compare,
                ];
                // The first primitive has them all set, and others a few.
                let few = if n == 0 { !0 } else { rng(256) & rng(256) };
                list.extend((0..8).filter(|i| few >> i & 1 != 0).map(|i| vec![set[i]]));
                let (x, y) = (rng(40), rng(40));
                let area = bounds(x, y, x + rng(40), y + rng(40)) + rng(16);
                list.push(match rng(10) {
                    0 => vec![0x36 << 56 | area],
                    1 | 2 => {
                        let steps = rng(1 << 32) & 0x8FFF_8FFF;
                        vec![
                            (0x24 + rng(2)) << 56 | area | rng(8) << 24,
                            rng(1 << 32) << 32 | steps,
                        ]
                    }
                    _ => triangle(0x08 + rng(8), &mut rng),
                });
            }
            let before = singly[windows[0].clone()].to_vec();
            for (state, rdram) in state.iter_mut().zip([&mut singly, &mut eight]) {
                for w in &list {
                    state.execute((w[0] >> 56) as u32, w, Ram::new(rdram));
                }
            }
            for w in windows.clone() {
                let wrong = w.clone().find(|&i| singly[i] != eight[i]);
                assert_eq!(wrong, None, "round {round}: {list:x?}");
            }
            let changed = |w: &std::ops::Range<usize>| singly[w.clone()] != before[..];
            drawn += changed(&windows[0]) as u32;
            spans += state[1].together.get();
            assert_eq!(state[0].together.get(), 0);
        }
        assert!(drawn > 4000, "{drawn} rounds drew");
        assert!(
            spans > 100_000,
            "{spans} spans drawn eight pixels at a time"
        );
        assert!(singly == eight, "drawn outside the windows");
    }

    /// A row is filled as its pixels are one by one, wherever it starts and
    /// ends in memory.
    #[test]
    fn a_row_fills_as_its_pixels_do() {
        let mut rng = random(7);
        let mut state = State {
            fill: 0x1234_5678,
            ..State::default()
        };
        let mut row = vec![0u8; RAM];
        let mut pixels = vec![0u8; RAM];
        for size in 1..4 {
            for _ in 0..300 {
                // Anywhere, or over RDRAM's end.
                let near = [0x100, RAM as u32 - 0x100][rng(2) as usize];
                state.color = Image {
                    size,
                    width: 32,
                    addr: near + rng(256) as u32,
                    ..Image::default()
                };
                let x0 = rng(40) as i32;
                let x1 = x0 + rng(80) as i32 - 4;
                state.fill_row(Ram::new(&mut row), 1, x0, x1);
                for x in x0..x1 {
                    state.fill_pixel(Ram::new(&mut pixels), x, 1);
                }
                for w in [0..0x1000, RAM - 0x1000..RAM] {
                    assert!(row[w.clone()] == pixels[w.clone()], "{size}: {x0} to {x1}");
                    row[w.clone()].fill(0);
                    pixels[w].fill(0);
                }
            }
        }
    }

    /// Loads put each byte where the RDP does: line by line from the tile on,
    /// the 32-bit halves of odd lines' words swapped.
    #[test]
    fn loads_swap_the_words_of_odd_lines() {
        let mut rng = random(9);
        let mut rdram = vec![0u8; RAM];
        for b in &mut rdram[..0x4000] {
            *b = rng(256) as u8;
        }
        for round in 0..500 {
            let mut state = State {
                texture: Image {
                    size: 1,
                    width: 1 + rng(64) as u32,
                    addr: rng(0x1000) as u32,
                    ..Image::default()
                },
                ..State::default()
            };
            let mut tmem = [0; 0x1000];
            let (tile, line) = (rng(512) as usize, rng(9) as usize);
            state.tiles[0].tmem = tile as u32;
            state.tiles[0].line = line as u32;
            let (x, y) = (rng(16) as u32, rng(16) as u32);
            let (w, h) = (1 + rng(64) as u32, 1 + rng(20) as u32);
            let src = (state.texture.addr + y * state.texture.width + x) as usize;
            if round & 1 == 0 {
                let far = [x + w - 1, y + h - 1].map(|v| v * 4);
                state.load_tile(0, [x * 4, y * 4, far[0], far[1]], Ram::new(&mut rdram));
                for n in 0..(w * h) as usize {
                    let (row, i) = (n / w as usize, n % w as usize);
                    let at = (tile + row * line) * 8 + (i ^ if row % 2 == 1 { 4 } else { 0 });
                    tmem[at & 0xFFF] = rdram[src + row * state.texture.width as usize + i];
                }
            } else {
                // Whole words, every other of them on an odd line.
                state.load_block(0, x, y, x + w - 1, 0x800, Ram::new(&mut rdram));
                for i in 0..w.next_multiple_of(8) as usize {
                    let at = tile * 8 + (i ^ if i / 8 % 2 == 1 { 4 } else { 0 });
                    tmem[at & 0xFFF] = rdram[src + i];
                }
            }
            assert!(state.tmem[..] == tmem, "round {round}");
        }
    }

    /// Banjo-Kazooie freezes the RDP until the picture it drew last is
    /// shown, and its scheduler stops if a frame is done before that.
    #[test]
    fn a_freeze_holds_commands() {
        let mut dp = Dp::default();
        let mut rdram = vec![0; RAM];
        for at in (0x1000..0x4000).step_by(8) {
            rdram[at..at + 8].copy_from_slice(&SYNC.to_be_bytes());
        }
        let mut write = |dp: &mut Dp, reg, v| dp.write(reg, v, &mut rdram, &[]);
        let valid = |dp: &Dp| dp.read(0x0C) & (status::START_VALID | status::END_VALID);
        write(&mut dp, 0x00, 0x1000);
        assert!(write(&mut dp, 0x04, 0x1010));
        assert_eq!((dp.commands, dp.current, valid(&dp)), (2, 0x1010, 0));
        // Frozen: a list, more of it, and the one after it.
        write(&mut dp, 0x0C, 1 << 3);
        write(&mut dp, 0x00, 0x2000);
        assert!(!write(&mut dp, 0x04, 0x2008));
        assert!(!write(&mut dp, 0x04, 0x2010));
        assert_eq!((dp.commands, dp.current, valid(&dp)), (2, 0x2000, 0));
        write(&mut dp, 0x00, 0x3000);
        assert_eq!(valid(&dp), status::START_VALID);
        assert!(!write(&mut dp, 0x04, 0x3018));
        assert_eq!((dp.commands, dp.current), (2, 0x2000));
        assert_eq!(valid(&dp), status::START_VALID | status::END_VALID);
        // All of them once it ends, and nothing twice.
        assert!(write(&mut dp, 0x0C, 1 << 2));
        assert_eq!((dp.commands, dp.current, valid(&dp)), (7, 0x3018, 0));
        assert!(!write(&mut dp, 0x0C, 1 << 2));
        // A start without its end isn't a list yet.
        write(&mut dp, 0x00, 0x1000);
        assert!(!write(&mut dp, 0x0C, 1 << 2));
        assert_eq!(dp.commands, 7);
    }

    /// Whether queuing `commands` draws some before the rest.
    fn waits(commands: &[u64]) -> bool {
        let mut dp = Dp::default();
        let mut rdram = vec![0; RAM];
        let mut before = 0;
        for &c in commands {
            dp.take((c >> 56) as u32 & 0x3F, &[c], &mut rdram);
            if dp.pending.len() < before {
                return true;
            }
            before = dp.pending.len();
        }
        false
    }

    #[test]
    fn draws_wait_only_for_what_they_touch() {
        let fill = 0x36 << 56 | bounds(0, 0, 319, 199);
        let start = [scissor(320, 200), modes(draw::FILL, 0)];
        let list = |rest: &[u64]| waits(&[&start[..], rest].concat());
        let screen = |addr: u64| image(0x3F, 2, 320, addr);
        // Another buffer, then the first again.
        let (a, b) = (0x10_0000, 0x20_0000);
        assert!(!list(&[screen(a), fill, screen(b), fill, screen(a), fill]));
        // The same memory, three lines down.
        assert!(list(&[screen(a), fill, screen(a + 640 * 3), fill]));
        // A texture next to what is drawn, and one in it, loaded before.
        let load = 0x33 << 56 | 1023 << 12;
        let texture = |addr: u64| image(0x3D, 2, 1, addr);
        assert!(!list(&[texture(a - 2048), load, screen(a), fill]));
        assert!(list(&[texture(a - 2040), load, screen(a), fill]));
        // And after.
        assert!(!list(&[screen(a), fill, texture(a - 2048), load]));
        assert!(list(&[screen(a), fill, texture(a), load]));
        // A palette is read from its own line: just past what may be drawn,
        // which counts the line at the scissor's bottom, and in it.
        let palette = |line: u64| 0x30 << 56 | (line * 4) << 32 | 15 << 14 | (line * 4);
        let end = a + 640 * 201;
        assert!(!list(&[screen(a), fill, texture(end - 1024), palette(512)]));
        assert!(list(&[screen(a), fill, texture(end - 1024), palette(511)]));
    }
}
