//! Drawing on the host's GPU.
//!
//! A host offers a level ([`crate::GameCore::gpu`]): [`NONE`], the module
//! draws everything itself and hands over pixels (`hoist_video`); [`DRAW`],
//! the module may draw through the host's GPU with full-target passes of its
//! own shaders (vertex and fragment, as WebGL2 and WebGPU both have); or
//! [`COMPUTE`], compute shaders as well (WebGPU). The module takes the
//! highest it can use, up to that.
//!
//! The module writes its GPU work into a [`Ring`] in its own memory, which
//! the host reads as it is shared: each frame one [`Batch`] of commands,
//! whole, so a frame is drawn completely or, when the host has fallen
//! behind and the ring has no room, not at all. A batch stands alone: it
//! declares the textures it uses (re-declaring one is free while its size
//! and format stay the same), so a dropped one leaves nothing undone, and
//! a host can run only the newest of those waiting.
//!
//! The ring is `u32` words: a header of [`HEADER`] words (where the module
//! has written up to, where the host has read up to, the data's size in
//! words, and how many batches were dropped), then the data. Positions are
//! word offsets into the data; the module never fills the last free word,
//! so equal positions mean the ring is empty. Records are
//! `[op, words, ...]`, `words` counting the whole record; a record never
//! wraps: [`WRAP`] in its place means the rest of the data is unused and
//! the next record is at the start.

use std::sync::atomic::{AtomicU32, Ordering};

/// Levels a host can offer.
pub const NONE: u32 = 0;
pub const DRAW: u32 = 1;
pub const COMPUTE: u32 = 2;
/// Added to the level offered: hand over each picture's pixels too
/// (`hoist_video`), even when the GPU draws it, to check the two against
/// each other. Without it, a module drawing on the GPU may leave them out,
/// and then gives its picture's size as 0 by 0.
pub const PIXELS_TOO: u32 = 1 << 8;

/// Header words.
pub const HEADER: usize = 4;
const WRITE: usize = 0;
const READ: usize = 1;
const SIZE: usize = 2;
const DROPPED: usize = 3;

/// Commands. Ids name textures and uniform buffers alike, one set of ids
/// per module.
/// The rest of the data is unused: the next record is at the start.
pub const WRAP: u32 = 0;
/// `[id, width, height, format]`: a texture, made or remade at this size.
pub const TEXTURE: u32 = 1;
/// `[id, x, y, width, height, texels...]`: texels, row by row, packed
/// (each as many bytes as its format has), padded to a word.
pub const WRITE_TEXTURE: u32 = 2;
/// `[id, words...]`: a uniform buffer's contents (made or remade).
pub const UNIFORMS: u32 = 3;
/// `[shader, target, count, ids...]`: draw shader `shader` (its index in
/// `hoist_gpu_shaders`) over the whole of texture `target`, with its
/// bindings 0, 1, ... the `count` textures and uniforms `ids`.
pub const DRAW_PASS: u32 = 4;
/// `[id]`: show texture `id` as the frame's picture.
pub const PRESENT: u32 = 5;
/// `[number]`: the batch's end, and the frame's number, counting every
/// frame from 1, dropped ones included.
pub const FRAME: u32 = 6;

/// Texture formats.
/// RGBA, 8 bits each, read as 0 to 1: the only one a pass can draw into.
pub const RGBA8: u32 = 1;
/// One unsigned integer of 16 bits.
pub const R16UI: u32 = 2;
/// One unsigned integer of 32 bits.
pub const R32UI: u32 = 3;

/// Bytes in a texel of `format`.
pub fn texel_bytes(format: u32) -> usize {
    match format {
        R16UI => 2,
        _ => 4,
    }
}

/// One frame's commands, built up before going into the [`Ring`].
#[derive(Default)]
pub struct Batch {
    words: Vec<u32>,
}

impl Batch {
    pub fn clear(&mut self) {
        self.words.clear();
    }

    fn record(&mut self, op: u32, args: &[u32]) {
        self.words.push(op);
        self.words.push(2 + args.len() as u32);
        self.words.extend_from_slice(args);
    }

    pub fn texture(&mut self, id: u32, width: u32, height: u32, format: u32) {
        self.record(TEXTURE, &[id, width, height, format]);
    }

    /// Texels for a `width` by `height` area at `x`, `y`: `fill` writes
    /// them, as `format` packs them (little-endian), row by row.
    pub fn write_texture(
        &mut self,
        id: u32,
        format: u32,
        [x, y, width, height]: [u32; 4],
        fill: impl FnOnce(&mut [u8]),
    ) {
        let bytes = width as usize * height as usize * texel_bytes(format);
        let words = bytes.div_ceil(4);
        self.record(WRITE_TEXTURE, &[id, x, y, width, height]);
        // The record's length counts its texels too: it is the word after
        // its op, before the five arguments.
        let at = self.words.len();
        self.words.resize(at + words, 0);
        self.words[at - 6] += words as u32;
        let data = &mut self.words[at..];
        // SAFETY: the words are plain data, and u8 has no alignment.
        let data = unsafe { std::slice::from_raw_parts_mut(data.as_mut_ptr().cast::<u8>(), bytes) };
        fill(data);
    }

    pub fn uniforms(&mut self, id: u32, words: &[u32]) {
        self.record(UNIFORMS, &[&[id][..], words].concat());
    }

    pub fn draw(&mut self, shader: u32, target: u32, bindings: &[u32]) {
        let args = [&[shader, target, bindings.len() as u32][..], bindings].concat();
        self.record(DRAW_PASS, &args);
    }

    pub fn present(&mut self, id: u32) {
        self.record(PRESENT, &[id]);
    }
}

/// The ring the host reads batches from (see the module's docs).
pub struct Ring {
    words: Box<[AtomicU32]>,
    /// Frames pushed so far, dropped ones included.
    frames: u32,
}

impl Ring {
    /// A ring of `bytes` (its header included). It should hold twice the
    /// largest batch: a larger one may not fit even when the host has read
    /// everything, depending on where the last one ended.
    pub fn new(bytes: usize) -> Self {
        let words: Box<[AtomicU32]> = (0..bytes / 4).map(|_| AtomicU32::new(0)).collect();
        words[SIZE].store((words.len() - HEADER) as u32, Ordering::Relaxed);
        Ring { words, frames: 0 }
    }

    /// Where the ring is, for the host.
    pub fn as_ptr(&self) -> *const u8 {
        self.words.as_ptr().cast()
    }

    pub fn bytes(&self) -> usize {
        self.words.len() * 4
    }

    pub fn dropped(&self) -> u32 {
        self.words[DROPPED].load(Ordering::Relaxed)
    }

    /// Hands `batch` to the host as the next frame, ending it with
    /// [`FRAME`]; or drops it if the host has not read far enough to make
    /// room. Returns whether it went in.
    pub fn push(&mut self, batch: &mut Batch) -> bool {
        self.frames += 1;
        batch.record(FRAME, &[self.frames]);
        let size = self.words.len() - HEADER;
        let at = self.words[WRITE].load(Ordering::Relaxed) as usize;
        let read = self.words[READ].load(Ordering::Acquire) as usize;
        let len = batch.words.len();
        // A batch that would run past the end starts at the start.
        let skip = if at + len > size { size - at } else { 0 };
        let free = size - 1 - (at + size - read) % size;
        if skip + len > free {
            if at == read && skip > 0 {
                // Nothing to read, and it doesn't fit on either side of
                // here: it will from the start.
                self.words[HEADER + at].store(WRAP, Ordering::Relaxed);
                self.words[WRITE].store(0, Ordering::Release);
            }
            batch.words.truncate(batch.words.len() - 3);
            self.words[DROPPED].fetch_add(1, Ordering::Relaxed);
            return false;
        }
        if skip > 0 {
            self.words[HEADER + at].store(WRAP, Ordering::Relaxed);
        }
        let start = (at + skip) % size;
        // The host reads none of this until the write position moves past
        // it, below, so it is copied as plain memory.
        let to = self.words[HEADER + start..][..len]
            .as_ptr()
            .cast::<u32>()
            .cast_mut();
        // SAFETY: `len` words from `start` are in the ring (checked above),
        // atomics hold plain u32s, and nothing else in the module touches
        // them meanwhile.
        unsafe { std::ptr::copy_nonoverlapping(batch.words.as_ptr(), to, len) };
        self.words[WRITE].store(((start + len) % size) as u32, Ordering::Release);
        batch.words.truncate(batch.words.len() - 3);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads every record the ring holds, as the host does.
    fn drain(ring: &Ring) -> Vec<Vec<u32>> {
        let w = |i: usize| ring.words[i].load(Ordering::Relaxed);
        let size = w(SIZE) as usize;
        let mut read = w(READ) as usize;
        let mut out = Vec::new();
        while read != w(WRITE) as usize {
            if w(HEADER + read) == WRAP {
                read = 0;
                continue;
            }
            let len = w(HEADER + read + 1) as usize;
            out.push((0..len).map(|k| w(HEADER + read + k)).collect());
            read = (read + len) % size;
        }
        ring.words[READ].store(read as u32, Ordering::Release);
        out
    }

    #[test]
    fn batches_go_in_whole_and_wrap() {
        let mut ring = Ring::new((HEADER + 40) * 4);
        let mut batch = Batch::default();
        batch.texture(1, 2, 2, R16UI);
        batch.write_texture(1, R16UI, [0, 0, 2, 2], |b| {
            b.copy_from_slice(&[1, 0, 2, 0, 3, 0, 4, 0])
        });
        assert!(ring.push(&mut batch));
        let records = drain(&ring);
        assert_eq!(records[0], [TEXTURE, 6, 1, 2, 2, R16UI]);
        assert_eq!(
            records[1],
            [WRITE_TEXTURE, 9, 1, 0, 0, 2, 2, 0x0002_0001, 0x0004_0003]
        );
        assert_eq!(records[2], [FRAME, 3, 1]);
        // 18 words a batch: the second wraps to the start, and so on, for
        // longer than positions could count without wrapping.
        for frame in 2..200 {
            assert!(ring.push(&mut batch));
            assert_eq!(drain(&ring)[2], [FRAME, 3, frame]);
        }
    }

    #[test]
    fn a_full_ring_drops_the_frame() {
        // Room for one 18-word batch unread, not two.
        let mut ring = Ring::new((HEADER + 36) * 4);
        let mut batch = Batch::default();
        batch.uniforms(2, &[0; 12]);
        assert!(ring.push(&mut batch));
        assert!(!ring.push(&mut batch), "only one batch fits unread");
        assert_eq!(ring.dropped(), 1);
        drain(&ring);
        assert!(ring.push(&mut batch));
        assert_eq!(drain(&ring)[1], [FRAME, 3, 3], "frames count dropped ones");
    }

    #[test]
    fn a_batch_over_half_the_ring_still_goes_in() {
        // Batches of 18 words: two don't fit, nor one from where one ends.
        let mut ring = Ring::new((HEADER + 30) * 4);
        let mut batch = Batch::default();
        batch.uniforms(2, &[0; 12]);
        let mut frames = Vec::new();
        for _ in 0..10 {
            ring.push(&mut batch);
            frames.extend(drain(&ring).iter().filter(|r| r[0] == FRAME).map(|r| r[2]));
        }
        assert_eq!(frames, [1, 3, 5, 7, 9], "every other one");
    }
}
