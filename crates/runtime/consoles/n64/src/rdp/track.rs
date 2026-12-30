//! Which queued commands have to be drawn before another is queued.

use super::{Image, bounds, draw, tex};

/// What the pending commands read and write, so that a command whose order
/// against them matters waits for them. Jobs run the commands side by
/// side, each on its own lines ([`super::State::lines`]), so between two commands
/// only bytes that are on the same line of the same image keep their order.
#[derive(Default)]
pub(super) struct Track {
    /// The state that says where commands draw, as they set it.
    pub color: Image,
    pub z: u32,
    pub texture: Image,
    pub modes: u64,
    /// The scissor's right and bottom, in quarter pixels.
    pub right: u32,
    pub bottom: u32,
    /// What may be drawn to, an entry for each way its lines are laid out,
    /// and what is loaded from.
    pub drawn: Vec<Lines>,
    pub loaded: Vec<Bytes>,
    /// The pending draws can't be split into lines: one job runs them.
    pub alone: bool,
}

/// A run of bytes in RDRAM: its start and end.
pub(super) type Bytes = (u32, u32);

pub(super) fn overlap(a: Bytes, b: Bytes) -> bool {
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
pub(super) struct Lines {
    /// Where line 0 is, and how far apart lines are.
    addr: u32,
    stride: u32,
    pub bytes: Bytes,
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
pub(super) struct Target {
    color: Lines,
    z: Option<Lines>,
    /// Its own lines share memory.
    alone: bool,
}

impl Track {
    /// What draw command `id` may draw to, within the scissor.
    pub fn target(&self, id: u32) -> Target {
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
    pub fn clashes(&self, t: &Target) -> bool {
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
    pub fn draws(&mut self, t: &Target) {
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
    pub fn load(&self, id: u32, c: u64) -> Option<Bytes> {
        let [sl, tl, sh, _] = bounds(c);
        let t = self.texture;
        if id == 0x30 {
            let run = tex::TlutRun::new(&t, bounds(c))?;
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
                let [sl, tl, sh, th] = bounds(c).map(|v| v >> 2);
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
