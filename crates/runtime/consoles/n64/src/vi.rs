//! The video interface: its timing, its interrupt, and the picture it
//! shows from a framebuffer in RDRAM.
//!
//! The picture is the framebuffer's own pixels, as many as the horizontal
//! and vertical video ranges show at the scale registers' scale, without
//! the VI's filters (anti-aliasing, divot, dither filter) and without
//! moving an interlaced picture's fields apart.
//!
//! On a host that draws on its GPU ([`hoist_core::gpu`]), the VI also
//! hands each picture to it ([`Vi::draw`]): the pixels the picture shows,
//! which `vi.wgsl` turns into the same picture.

use crate::cart::Region;
use crate::machine::CPU_HZ;
use crate::rdp::rgba16;
use hoist_core::Tv;
use hoist_core::gpu::{self, Batch, Ring};

/// The VI's clock, which counts out lines.
const NTSC_HZ: u64 = 48_681_812;
const PAL_HZ: u64 = 49_656_530;

pub const CONTROL: usize = 0;
pub const ORIGIN: usize = 1;
pub const WIDTH: usize = 2;
pub const V_INTR: usize = 3;
pub const V_CURRENT: usize = 4;
pub const BURST: usize = 5;
pub const V_SYNC: usize = 6;
pub const H_SYNC: usize = 7;
pub const LEAP: usize = 8;
pub const H_VIDEO: usize = 9;
pub const V_VIDEO: usize = 10;
pub const V_BURST: usize = 11;
pub const X_SCALE: usize = 12;
pub const Y_SCALE: usize = 13;

/// Bits of each register that hold anything.
const MASKS: [u32; 14] = [
    0x0001_FBFF,
    0x00FF_FFFF,
    0x0000_0FFF,
    0x0000_03FF,
    0x0000_03FF,
    0x3FFF_FFFF,
    0x0000_03FF,
    0x001F_0FFF,
    0x0FFF_0FFF,
    0x03FF_03FF,
    0x03FF_03FF,
    0x03FF_03FF,
    0x0FFF_0FFF,
    0x0FFF_0FFF,
];

pub struct Vi {
    pub regs: [u32; 14],
    region: Region,
    /// The CPU clock the current field started at.
    field_start: u64,
    /// The field: odd fields of an interlaced picture start half a line later.
    field: u32,
    /// The picture, RGBA8888, and its size. No pixels while only the host's
    /// GPU draws it: read them through [`Vi::video`].
    pub pixels: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// Its width over its height on a television, whatever draws it.
    pub aspect: f32,
    /// Where the VI hands its pictures to the host's GPU, when it draws on it.
    pub gpu: Option<Gpu>,
}

/// The VI's work for the host's GPU.
pub struct Gpu {
    pub ring: Ring,
    batch: Batch,
    /// Whether the VI still renders each picture itself too.
    pub pixels_too: bool,
}

impl Gpu {
    pub fn new(pixels_too: bool) -> Self {
        Gpu {
            // Several of the largest pictures games show (640 by 576,
            // 32-bit), and two of the largest [`Vi::picture`] gives.
            ring: Ring::new(9 << 20),
            batch: Batch::default(),
            pixels_too,
        }
    }
}

/// The GPU's textures and uniforms: the framebuffer's pixels the picture
/// shows, the picture, and `vi.wgsl`'s parameters.
const PIXELS: u32 = 1;
const PICTURE: u32 = 2;
const PARAMS: u32 = 3;
/// `vi.wgsl`, the first of the runtime's shaders.
const SHADER: u32 = 0;

/// What the registers show: the framebuffer's pixels at `origin`, `stride`
/// pixels a line, of `bytes` each, `width` by `height` of them.
struct Picture {
    origin: usize,
    stride: usize,
    bytes: usize,
    width: u32,
    height: u32,
    aspect: f32,
}

impl Picture {
    /// Where pixel `x`, `y` is in RDRAM.
    fn at(&self, x: usize, y: usize) -> usize {
        (self.origin + (y * self.stride + x) * self.bytes) & 0x7F_FFFF & !(self.bytes - 1)
    }
}

fn hz(region: Region) -> u64 {
    match region {
        Region::Ntsc => NTSC_HZ,
        Region::Pal => PAL_HZ,
    }
}

/// The width over the height of a picture that covers `dots` of a line, as
/// `H_VIDEO` counts them (four clocks each), and `lines` of a field.
fn shape(region: Region, dots: f64, lines: f64) -> f32 {
    let tv = match region {
        Region::Ntsc => Tv::Ntsc,
        Region::Pal => Tv::Pal,
    };
    tv.aspect(dots, hz(region) as f64 / 4.0, lines)
}

impl Vi {
    pub fn new(region: Region) -> Vi {
        Vi {
            regs: [0; 14],
            region,
            field_start: 0,
            field: 0,
            pixels: vec![0; 320 * 240 * 4],
            width: 320,
            height: 240,
            aspect: shape(region, 640.0, 240.0),
            gpu: None,
        }
    }

    /// The VI clock's rate.
    pub fn hz(&self) -> u64 {
        hz(self.region)
    }

    /// Half-lines in a frame: `V_SYNC` once set, else the standard's.
    fn half_lines(&self) -> u32 {
        match self.regs[V_SYNC] {
            v if v >= 16 => v + 1,
            _ => match self.region {
                Region::Ntsc => 525,
                Region::Pal => 625,
            },
        }
    }

    /// Lines in a field.
    pub fn lines(&self) -> u32 {
        self.half_lines() / 2
    }

    /// CPU cycles a line takes.
    pub fn line_cycles(&self) -> u64 {
        let h = match self.regs[H_SYNC] & 0xFFF {
            v if v >= 64 => v as u64 + 1,
            _ => match self.region {
                Region::Ntsc => 3094,
                Region::Pal => 3178,
            },
        };
        h * CPU_HZ / self.hz()
    }

    /// CPU cycles a field takes.
    pub fn field_cycles(&self) -> u64 {
        self.line_cycles() * self.lines() as u64
    }

    /// The line the beam is on at `clock`.
    fn line(&self, clock: u64) -> u32 {
        (((clock - self.field_start) / self.line_cycles()) as u32).min(self.lines() - 1)
    }

    /// `V_CURRENT` at `clock`: the half-line, with the field in bit 0 when interlaced.
    pub fn v_current(&self, clock: u64) -> u32 {
        (self.line(clock) << 1) | (self.field & self.interlaced() as u32)
    }

    fn interlaced(&self) -> bool {
        self.regs[CONTROL] & (1 << 6) != 0
    }

    /// The clock of the next VI interrupt after `clock`, at the line `V_INTR` names.
    pub fn intr_due(&self, clock: u64) -> u64 {
        let target = (self.regs[V_INTR] >> 1).min(self.lines() - 1) as u64;
        let at = self.field_start + target * self.line_cycles();
        if at > clock {
            at
        } else {
            self.field_due() + target * self.line_cycles()
        }
    }

    /// The clock the current field ends at.
    pub fn field_due(&self) -> u64 {
        self.field_start + self.field_cycles()
    }

    /// Start the next field at `clock`.
    pub fn next_field(&mut self, clock: u64) {
        self.field_start = clock;
        self.field ^= 1;
    }

    pub fn write(&mut self, i: usize, v: u32) {
        self.regs[i] = v & MASKS[i];
    }

    /// The picture the registers show, or `None` for black.
    fn picture(&self) -> Option<Picture> {
        let depth = self.regs[CONTROL] & 3;
        let (h0, h1) = (self.regs[H_VIDEO] >> 16 & 0x3FF, self.regs[H_VIDEO] & 0x3FF);
        let (v0, v1) = (self.regs[V_VIDEO] >> 16 & 0x3FF, self.regs[V_VIDEO] & 0x3FF);
        let x_scale = self.regs[X_SCALE] & 0xFFF;
        let y_scale = self.regs[Y_SCALE] & 0xFFF;
        let stride = self.regs[WIDTH] as usize;
        if depth < 2 || h1 <= h0 || v1 <= v0 || x_scale == 0 || y_scale == 0 || stride == 0 {
            return None;
        }
        // The vertical range counts half-lines.
        let width = ((h1 - h0) * x_scale / 1024).clamp(1, 1024);
        let height = ((v1 - v0) / 2 * y_scale / 1024).clamp(1, 1024);
        // What part of the screen those pixels fill.
        let dots = f64::from(width) * 1024.0 / f64::from(x_scale);
        let lines = f64::from(height) * 1024.0 / f64::from(y_scale);
        Some(Picture {
            origin: self.regs[ORIGIN] as usize,
            stride,
            bytes: if depth == 3 { 4 } else { 2 },
            width,
            height,
            aspect: shape(self.region, dots, lines),
        })
    }

    /// Take the size and shape of the picture about to be made. A blank one
    /// keeps the last one's.
    fn resize(&mut self, picture: &Option<Picture>) {
        if let Some(p) = picture {
            (self.width, self.height, self.aspect) = (p.width, p.height, p.aspect);
        }
    }

    /// Show a field: render it, or hand it to the host's GPU, or both.
    pub fn show(&mut self, rdram: &[u8]) {
        if self.gpu.as_ref().is_none_or(|g| g.pixels_too) {
            self.render(rdram);
        } else {
            self.pixels = Vec::new();
        }
        self.draw(rdram);
    }

    /// The picture's pixels, with its width and height: none, 0 by 0, while
    /// only the host's GPU draws it.
    pub fn video(&self) -> (&[u8], u32, u32) {
        match self.pixels.is_empty() {
            true => (&[], 0, 0),
            false => (&self.pixels, self.width, self.height),
        }
    }

    /// Draw the picture from `rdram`: as many of the framebuffer's pixels
    /// and lines as the video ranges cover at the scale registers' scale.
    pub fn render(&mut self, rdram: &[u8]) {
        let picture = self.picture();
        self.resize(&picture);
        let (w, h) = (self.width, self.height);
        self.pixels.resize((w * h * 4) as usize, 0);
        let Some(p) = picture else {
            // Blank: show black.
            for px in self.pixels.as_chunks_mut::<4>().0 {
                px.copy_from_slice(&[0, 0, 0, 0xFF]);
            }
            return;
        };
        for y in 0..h as usize {
            for x in 0..w as usize {
                let a = p.at(x, y);
                let px = &mut self.pixels[(y * w as usize + x) * 4..][..4];
                let read = |o: usize| rdram.get(a + o).copied().unwrap_or(0);
                if p.bytes == 4 {
                    px.copy_from_slice(&[read(0), read(1), read(2), 0xFF]);
                } else {
                    let [r, g, b, _] = rgba16(u16::from_be_bytes([read(0), read(1)]));
                    px.copy_from_slice(&[r, g, b, 0xFF]);
                }
            }
        }
    }

    /// Hand the picture to the host's GPU, if the VI draws on it: the
    /// pixels it shows, as RDRAM holds them, for `vi.wgsl`.
    pub fn draw(&mut self, rdram: &[u8]) {
        if self.gpu.is_none() {
            return;
        }
        let picture = self.picture();
        self.resize(&picture);
        let (w, h) = (self.width, self.height);
        let Some(g) = &mut self.gpu else { return };
        let b = &mut g.batch;
        b.clear();
        b.texture(PICTURE, w, h, gpu::RGBA8);
        match picture {
            None => {
                b.texture(PIXELS, 1, 1, gpu::R16UI);
                b.uniforms(PARAMS, &[2, 1, w, h]);
            }
            Some(p) => {
                let format = if p.bytes == 4 { gpu::R32UI } else { gpu::R16UI };
                b.texture(PIXELS, w, h, format);
                b.write_texture(PIXELS, format, [0, 0, w, h], |out| {
                    let row = w as usize * p.bytes;
                    for (y, line) in out.chunks_exact_mut(row).enumerate() {
                        let a = p.at(0, y);
                        // A line runs on in RDRAM, unless it wraps at its end.
                        match rdram.get(a..a + row) {
                            Some(from) if p.at(w as usize - 1, y) == a + row - p.bytes => {
                                line.copy_from_slice(from)
                            }
                            _ => {
                                for (x, t) in line.chunks_exact_mut(p.bytes).enumerate() {
                                    let a = p.at(x, y);
                                    for (k, byte) in t.iter_mut().enumerate() {
                                        *byte = rdram.get(a + k).copied().unwrap_or(0);
                                    }
                                }
                            }
                        }
                    }
                });
                b.uniforms(PARAMS, &[if p.bytes == 4 { 3 } else { 2 }, 0, w, h]);
            }
        }
        b.draw(SHADER, PICTURE, &[PARAMS, PIXELS]);
        b.present(PICTURE);
        g.ring.push(b);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The records of the last batch in `ring`, read as a host reads them.
    fn last_batch(ring: &Ring) -> Vec<Vec<u32>> {
        let words = ring.bytes() / 4;
        // SAFETY: the ring is `words` initialised u32s, and nothing writes it here.
        let w = unsafe { std::slice::from_raw_parts(ring.as_ptr().cast::<u32>(), words) };
        let size = w[2] as usize;
        let mut at = 0;
        let mut batch = Vec::new();
        while at < w[0] as usize {
            let i = gpu::HEADER + at % size;
            let len = w[i + 1] as usize;
            let record = w[i..i + len].to_vec();
            at += len;
            if record[0] == gpu::FRAME && at < w[0] as usize {
                batch.clear();
            } else if record[0] != gpu::FRAME {
                batch.push(record);
            }
        }
        batch
    }

    /// What `vi.wgsl` draws from the batch, worked out as it does.
    fn shade(batch: &[Vec<u32>]) -> (Vec<u8>, u32, u32) {
        let uniforms = batch.iter().find(|r| r[0] == gpu::UNIFORMS).unwrap();
        let [depth, blank, w, h] = [uniforms[3], uniforms[4], uniforms[5], uniforms[6]];
        let mut out = Vec::new();
        if blank != 0 {
            for _ in 0..w * h {
                out.extend([0, 0, 0, 255]);
            }
            return (out, w, h);
        }
        let texels = batch.iter().find(|r| r[0] == gpu::WRITE_TEXTURE).unwrap();
        let data: Vec<u8> = texels[7..].iter().flat_map(|t| t.to_le_bytes()).collect();
        let c5 = |v: u32, s: u32| {
            let c = (v >> s) & 31;
            (c << 3 | c >> 2) as u8
        };
        for i in 0..(w * h) as usize {
            // Texels read little-endian, as a GPU does.
            if depth == 3 {
                let t = u32::from_le_bytes(data[i * 4..i * 4 + 4].try_into().unwrap());
                out.extend([t as u8, (t >> 8) as u8, (t >> 16) as u8, 255]);
            } else {
                let t = u16::from_le_bytes([data[i * 2], data[i * 2 + 1]]) as u32;
                let p = (t & 255) << 8 | t >> 8;
                out.extend([c5(p, 11), c5(p, 6), c5(p, 1), 255]);
            }
        }
        (out, w, h)
    }

    /// Whatever draws the picture, and when that changes, a host never reads
    /// past the pixels.
    #[test]
    fn the_size_is_that_of_the_pixels() {
        let rdram = vec![0x55u8; 8 << 20];
        let mut vi = Vi::new(Region::Ntsc);
        let mut show = |gpu: Option<Gpu>, depth: u32, (w, h): (u32, u32)| {
            vi.gpu = gpu;
            vi.regs[CONTROL] = depth;
            vi.regs[WIDTH] = w;
            vi.regs[H_VIDEO] = 100 << 16 | (100 + w);
            vi.regs[V_VIDEO] = 30 << 16 | (30 + h);
            vi.regs[X_SCALE] = 1024;
            vi.regs[Y_SCALE] = 2048;
            vi.show(&rdram);
            let (pixels, w, h) = vi.video();
            assert_eq!(pixels.len(), (w * h * 4) as usize);
            (w, h)
        };
        let only = || Some(Gpu::new(false));
        let both = || Some(Gpu::new(true));
        assert_eq!(show(None, 2, (320, 240)), (320, 240));
        assert_eq!(show(only(), 2, (640, 480)), (0, 0));
        assert_eq!(show(only(), 0, (640, 480)), (0, 0));
        // Blank: black, at the last picture's size.
        assert_eq!(show(both(), 0, (320, 240)), (640, 480));
        assert_eq!(show(both(), 3, (320, 240)), (320, 240));
        assert_eq!(show(only(), 3, (640, 480)), (0, 0));
        assert_eq!(show(None, 3, (640, 480)), (640, 480));
    }

    /// The shape is that of the part of the screen the ranges cover, however
    /// many pixels fill it, and whoever draws them.
    #[test]
    fn the_shape_is_that_of_the_ranges() {
        let rdram = vec![0u8; 8 << 20];
        let shape = |region, gpu, (x_scale, y_scale), dots: u32, half_lines: u32| {
            let mut vi = Vi::new(region);
            vi.gpu = gpu;
            vi.regs[CONTROL] = 2;
            vi.regs[WIDTH] = 640;
            vi.regs[H_VIDEO] = 108 << 16 | (108 + dots);
            vi.regs[V_VIDEO] = 37 << 16 | (37 + half_lines);
            (vi.regs[X_SCALE], vi.regs[Y_SCALE]) = (x_scale, y_scale);
            vi.show(&rdram);
            // Black in between.
            vi.regs[CONTROL] = 0;
            vi.show(&rdram);
            vi.aspect
        };
        // 640 of a line's dots are nearly the whole of a television's width.
        let whole = shape(Region::Ntsc, None, (512, 1024), 640, 480);
        assert!((whole - 4.0 / 3.0 * 1.0084).abs() < 1e-4);
        assert_eq!(whole, Vi::new(Region::Ntsc).aspect);
        assert_eq!(shape(Region::Ntsc, None, (1024, 2048), 640, 480), whole);
        let gpu = Some(Gpu::new(false));
        assert_eq!(shape(Region::Ntsc, gpu, (1024, 2048), 640, 480), whole);
        // Fewer lines, for a wide picture.
        let wide = shape(Region::Ntsc, None, (512, 1024), 640, 360);
        assert!((wide - whole * 4.0 / 3.0).abs() < 1e-4);
        let pal = shape(Region::Pal, None, (512, 1024), 640, 576);
        assert!((pal - 640.0 / 576.0 * 1.1882).abs() < 1e-4);
    }

    #[test]
    fn the_gpu_gets_the_picture_render_makes() {
        let mut rdram = vec![0u8; 8 << 20];
        let mut x = 0x1234_5678u32;
        for b in &mut rdram {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            *b = x as u8;
        }
        for depth in [2, 3, 0] {
            let mut vi = Vi::new(Region::Ntsc);
            vi.gpu = Some(Gpu::new(true));
            vi.regs[CONTROL] = depth;
            // 300 by 230 from near the end of RDRAM, so addresses wrap.
            vi.regs[ORIGIN] = 0x7F_F000;
            vi.regs[WIDTH] = 320;
            vi.regs[H_VIDEO] = 108 << 16 | 408;
            vi.regs[V_VIDEO] = 35 << 16 | 495;
            vi.regs[X_SCALE] = 1024;
            vi.regs[Y_SCALE] = 1024;
            vi.render(&rdram);
            vi.draw(&rdram);
            let batch = last_batch(&vi.gpu.as_ref().unwrap().ring);
            let (pixels, w, h) = shade(&batch);
            assert_eq!((w, h), (vi.width, vi.height), "depth {depth}");
            assert!(
                pixels == vi.pixels,
                "depth {depth}: the GPU's picture differs"
            );
            assert_eq!(batch.last().unwrap(), &[gpu::PRESENT, 3, PICTURE]);
        }
    }
}
