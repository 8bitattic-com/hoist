//! The MDEC: decodes compressed macroblocks (run-length coded, quantised
//! DCT coefficients) into pixels, for full-motion video.
//!
//! The output FIFO holds one macroblock, as on hardware: the next is decoded
//! once the last is drained, and is ready [`BLOCK_CYCLES`] per block later.
//! A game's feed and drain loops, and DMA channel 1, which waits for data,
//! pace against it. The input FIFO never fills.

const ZIGZAG: [usize; 64] = [
    0, 1, 5, 6, 14, 15, 27, 28, 2, 4, 7, 13, 16, 26, 29, 42, 3, 8, 12, 17, 25, 30, 41, 43, 9, 11,
    18, 24, 31, 40, 44, 53, 10, 19, 23, 32, 39, 45, 52, 54, 20, 22, 33, 38, 46, 51, 55, 60, 21, 34,
    37, 47, 50, 56, 59, 61, 35, 36, 48, 49, 57, 58, 62, 63,
];

/// End of a block's codes, and padding between blocks.
const END: u16 = 0xFE00;

/// Cycles the MDEC takes to decode an 8x8 block: a colour macroblock has
/// six. Some games read a frame's picture while the MDEC is still writing
/// the next over it, and count on the old one being there (Porsche
/// Challenge's menu video).
pub const BLOCK_CYCLES: u64 = 448;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Command {
    Idle,
    Decode,
    /// Quant tables: luma only, or luma and chroma.
    Quant {
        colour: bool,
    },
    Scale,
}

pub struct Mdec {
    command: Command,
    /// Parameter words the current command still takes.
    remaining: usize,
    /// The last command word: a decode's format, and what status shows.
    last: u32,
    enable_in: bool,
    enable_out: bool,
    /// Compressed halfwords of the current decode, and how far it has got.
    input: Vec<u16>,
    in_pos: usize,
    /// A table upload's bytes.
    table: Vec<u8>,
    /// The decoded macroblock, and how much of it has been read.
    output: Vec<u32>,
    out_pos: usize,
    /// The clock at which the output's macroblock is decoded.
    pub ready_at: u64,
    luma_q: [u8; 64],
    chroma_q: [u8; 64],
    /// The IDCT scale table, each entry divided by 8.
    scale: [i32; 64],
    /// Index of each coefficient in zigzag order (the inverse of [`ZIGZAG`]).
    zagzig: [usize; 64],
}

/// A macroblock's blocks, dequantised: Cr, Cb and four Y in colour, one Y
/// in mono.
type Blocks = [[i32; 64]; 6];

impl Default for Mdec {
    fn default() -> Self {
        Self::new()
    }
}

impl Mdec {
    pub fn new() -> Mdec {
        let mut zagzig = [0; 64];
        for (i, &z) in ZIGZAG.iter().enumerate() {
            zagzig[z] = i;
        }
        Mdec {
            command: Command::Idle,
            remaining: 0,
            last: 0,
            enable_in: false,
            enable_out: false,
            input: Vec::new(),
            in_pos: 0,
            table: Vec::new(),
            output: Vec::new(),
            out_pos: 0,
            ready_at: 0,
            luma_q: [0; 64],
            chroma_q: [0; 64],
            scale: [0; 64],
            zagzig,
        }
    }

    /// The decode's output: 0 4-bit, 1 8-bit, 2 24-bit, 3 15-bit.
    fn depth(&self) -> u32 {
        (self.last >> 27) & 3
    }

    fn colour(&self) -> bool {
        self.depth() >= 2
    }

    fn output_empty(&self) -> bool {
        self.out_pos >= self.output.len()
    }

    /// Whether a decoded macroblock is waiting to be read at `clock`.
    fn output_ready(&self, clock: u64) -> bool {
        !self.output_empty() && clock >= self.ready_at
    }

    /// When the macroblock waiting for DMA channel 1 is ready, if one is.
    pub fn out_pending(&self) -> Option<u64> {
        (self.enable_out && !self.output_empty()).then_some(self.ready_at)
    }

    pub fn status(&self, clock: u64) -> u32 {
        let mut s = 0;
        if !self.output_ready(clock) {
            s |= 1 << 31;
        }
        if self.command != Command::Idle {
            s |= 1 << 29;
        }
        if self.dma_in_request() {
            s |= 1 << 28;
        }
        if self.dma_out_request(clock) {
            s |= 1 << 27;
        }
        // Bits 25-28 of the last command word.
        s |= ((self.last >> 25) & 0xF) << 23;
        // The current block: Cr, ready for the next macroblock. The others
        // are not shown while one decodes.
        s |= 4 << 16;
        // Parameter words remaining, less one: FFFFh once none are; commands
        // without parameters show their low bits.
        s | if self.command != Command::Idle {
            (self.remaining as u32).wrapping_sub(1) & 0xFFFF
        } else if (1..=3).contains(&(self.last >> 29)) {
            0xFFFF
        } else {
            self.last & 0xFFFF
        }
    }

    pub fn control(&mut self, v: u32) {
        if v & (1 << 31) != 0 {
            let (luma_q, chroma_q, scale) = (self.luma_q, self.chroma_q, self.scale);
            *self = Mdec {
                luma_q,
                chroma_q,
                scale,
                ..Mdec::new()
            };
        }
        self.enable_in = v & (1 << 30) != 0;
        self.enable_out = v & (1 << 29) != 0;
    }

    /// DMA channel 0 wants to send: always, as the input FIFO never fills.
    pub fn dma_in_request(&self) -> bool {
        self.enable_in
    }

    /// DMA channel 1 wants to receive: decoded data is waiting.
    pub fn dma_out_request(&self, clock: u64) -> bool {
        self.enable_out && self.output_ready(clock)
    }

    /// Read a word of output. A read before the macroblock is decoded gets
    /// it anyway: games wait for it by the status register or DMA.
    pub fn read(&mut self, clock: u64) -> u32 {
        let Some(&w) = self.output.get(self.out_pos) else {
            return 0;
        };
        self.out_pos += 1;
        // Start the next macroblock now, so a status poll sees it.
        if self.output_empty() {
            self.try_decode(clock.max(self.ready_at));
        }
        w
    }

    /// Write a command or parameter word.
    pub fn write(&mut self, clock: u64, v: u32) {
        if self.remaining > 0 {
            self.parameter(clock, v);
            return;
        }
        self.last = v;
        match v >> 29 {
            1 => {
                self.remaining = (v & 0xFFFF) as usize;
                self.command = if self.remaining > 0 {
                    Command::Decode
                } else {
                    Command::Idle
                };
                // The last decode's output stays to be drained.
                self.input.clear();
                self.in_pos = 0;
            }
            2 => {
                let colour = v & 1 != 0;
                self.command = Command::Quant { colour };
                self.remaining = if colour { 32 } else { 16 };
                self.table.clear();
            }
            3 => {
                self.command = Command::Scale;
                self.remaining = 32;
                self.table.clear();
            }
            _ => {}
        }
    }

    fn parameter(&mut self, clock: u64, v: u32) {
        self.remaining -= 1;
        match self.command {
            Command::Decode => {
                self.input.extend([v as u16, (v >> 16) as u16]);
                self.try_decode(clock);
                // A decode stays busy until its last macroblock is out.
                return;
            }
            Command::Quant { .. } | Command::Scale => self.table.extend(v.to_le_bytes()),
            Command::Idle => {}
        }
        if self.remaining > 0 {
            return;
        }
        match self.command {
            Command::Quant { colour } => {
                self.luma_q.copy_from_slice(&self.table[..64]);
                if colour {
                    self.chroma_q.copy_from_slice(&self.table[64..128]);
                }
            }
            Command::Scale => {
                for (i, s) in self.scale.iter_mut().enumerate() {
                    *s = i16::from_le_bytes([self.table[i * 2], self.table[i * 2 + 1]]) as i32 / 8;
                }
            }
            _ => {}
        }
        self.command = Command::Idle;
    }

    /// Decode the next macroblock, starting at `clock`, if the output has
    /// been drained and a whole one has arrived; end the decode once its
    /// input is used up.
    fn try_decode(&mut self, clock: u64) {
        if self.command != Command::Decode || !self.output_empty() {
            return;
        }
        if let Some(blocks) = self.macroblock() {
            self.emit(&blocks);
            let blocks = if self.colour() { 6 } else { 1 };
            self.ready_at = clock + blocks * BLOCK_CYCLES;
        }
        if self.remaining == 0 {
            let at = self.in_pos;
            if self.macroblock().is_none() {
                self.command = Command::Idle;
                self.input.clear();
                self.in_pos = 0;
            } else {
                self.in_pos = at;
            }
        }
    }

    /// The next macroblock's blocks, if all its input has arrived; else
    /// `None`, with nothing taken.
    fn macroblock(&mut self) -> Option<Blocks> {
        let at = self.in_pos;
        let colour = self.colour();
        let mut blocks = [[0; 64]; 6];
        for (i, b) in blocks
            .iter_mut()
            .take(if colour { 6 } else { 1 })
            .enumerate()
        {
            match self.coefficients(colour && i < 2) {
                Some(c) => *b = c,
                None => {
                    self.in_pos = at;
                    return None;
                }
            }
        }
        Some(blocks)
    }

    /// Run-length decode and dequantise one block, in natural order; `None`
    /// if its input runs out first.
    fn coefficients(&mut self, chroma: bool) -> Option<[i32; 64]> {
        let q = if chroma { &self.chroma_q } else { &self.luma_q };
        let sext = |v: u16| ((v as i32) << 22) >> 22;
        let mut blk = [0i32; 64];
        let mut next = || {
            let n = self.input.get(self.in_pos).copied();
            self.in_pos += 1;
            n
        };
        let mut n = loop {
            match next()? {
                END => {}
                n => break n,
            }
        };
        let q_scale = (n >> 10) as i32;
        let mut k = 0usize;
        let mut val = sext(n) * q[0] as i32;
        loop {
            if q_scale == 0 {
                val = sext(n) * 2;
            }
            let v = val.clamp(-0x400, 0x3FF);
            if q_scale > 0 {
                blk[self.zagzig[k]] = v;
            } else {
                blk[k] = v;
            }
            // A full block ends at its last coefficient, without reading on.
            if k >= 63 {
                break;
            }
            n = match next()? {
                END => break,
                n => n,
            };
            k += (n >> 10) as usize + 1;
            if k > 63 {
                break;
            }
            val = (sext(n) * q[k] as i32 * q_scale + 4) / 8;
        }
        Some(blk)
    }

    fn idct(&self, blk: &[i32; 64]) -> [i32; 64] {
        let mut src = *blk;
        let mut dst = [0i32; 64];
        for _ in 0..2 {
            for x in 0..8 {
                for y in 0..8 {
                    let mut sum = 0i64;
                    for z in 0..8 {
                        sum += src[y + z * 8] as i64 * self.scale[x + z * 8] as i64;
                    }
                    dst[x + y * 8] = ((sum + 0xFFF) >> 13) as i32;
                }
            }
            std::mem::swap(&mut src, &mut dst);
        }
        src
    }

    /// Turn a macroblock into pixels, in the output.
    fn emit(&mut self, blocks: &Blocks) {
        let bias = if self.last & (1 << 26) != 0 { 0 } else { 128 };
        let bit15 = if self.last & (1 << 25) != 0 {
            0x8000
        } else {
            0
        };
        let depth = self.depth();
        // At most 16x16 pixels of 3 bytes.
        let mut bytes = [0u8; 768];
        let mut len = 0;
        let mut put = |b: &[u8]| {
            bytes[len..len + b.len()].copy_from_slice(b);
            len += b.len();
        };
        if self.colour() {
            let cr = self.idct(&blocks[0]);
            let cb = self.idct(&blocks[1]);
            // A 16x16 macroblock, row by row.
            let mut pixels = [[0i32; 3]; 256];
            for bi in 0..4 {
                let yb = self.idct(&blocks[2 + bi]);
                let (xx, yy) = ((bi & 1) * 8, (bi >> 1) * 8);
                for y in 0..8 {
                    for x in 0..8 {
                        let ci = (x + xx) / 2 + ((y + yy) / 2) * 8;
                        let (r, b) = (cr[ci], cb[ci]);
                        let l = yb[x + y * 8];
                        // As hardware: 8-bit coefficients rounded, and green
                        // drops the low bits of each product.
                        let c = |v: i32| (l + v).clamp(-128, 127) + bias;
                        pixels[(y + yy) * 16 + x + xx] = [
                            c((359 * r + 0x80) >> 8),
                            c((((-88 * b) & !0x1F) + ((-183 * r) & !0x07) + 0x80) >> 8),
                            c((454 * b + 0x80) >> 8),
                        ];
                    }
                }
            }
            for p in pixels {
                if depth == 2 {
                    put(&p.map(|c| c as u8));
                } else {
                    let c5 = |c: i32| ((c as u8 as u32 + 4) >> 3).min(0x1F);
                    let px = c5(p[0]) | c5(p[1]) << 5 | c5(p[2]) << 10 | bit15;
                    put(&(px as u16).to_le_bytes());
                }
            }
        } else {
            let lum = self.idct(&blocks[0]).map(|l| {
                // The IDCT's output is 9 bits.
                let l = ((l & 0x1FF) << 23) >> 23;
                (l.clamp(-128, 127) + bias) as u8
            });
            if depth == 1 {
                put(&lum);
            } else {
                for p in lum.chunks(2) {
                    put(&[(p[0] >> 4) | (p[1] >> 4) << 4]);
                }
            }
        }
        self.output.clear();
        self.out_pos = 0;
        self.output.extend(bytes[..len].chunks(4).map(|w| {
            let mut b = [0u8; 4];
            b[..w.len()].copy_from_slice(w);
            u32::from_le_bytes(b)
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A clock by which any decode is done.
    const LATER: u64 = 1 << 40;

    /// The standard IDCT scale table, natural order.
    const SCALE: [u16; 64] = [
        0x5a82, 0x5a82, 0x5a82, 0x5a82, 0x5a82, 0x5a82, 0x5a82, 0x5a82, 0x7d8a, 0x6a6d, 0x471c,
        0x18f8, 0xe707, 0xb8e3, 0x9592, 0x8275, 0x7641, 0x30fb, 0xcf04, 0x89be, 0x89be, 0xcf04,
        0x30fb, 0x7641, 0x6a6d, 0xe707, 0x8275, 0xb8e3, 0x471c, 0x7d8a, 0x18f8, 0x9592, 0x5a82,
        0xa57d, 0xa57d, 0x5a82, 0x5a82, 0xa57d, 0xa57d, 0x5a82, 0x471c, 0x8275, 0x18f8, 0x6a6d,
        0x9592, 0xe707, 0x7d8a, 0xb8e3, 0x30fb, 0x89be, 0x7641, 0xcf04, 0xcf04, 0x7641, 0x89be,
        0x30fb, 0x18f8, 0xb8e3, 0x6a6d, 0x8275, 0x7d8a, 0x9592, 0x471c, 0xe707,
    ];

    /// An MDEC with the scale table and flat quant tables.
    fn mdec(q: u8) -> Mdec {
        let mut m = Mdec::new();
        m.write(0, 3 << 29);
        for p in SCALE.chunks(2) {
            m.write(0, p[0] as u32 | (p[1] as u32) << 16);
        }
        m.write(0, 2 << 29 | 1);
        for _ in 0..32 {
            m.write(0, u32::from_le_bytes([q; 4]));
        }
        m
    }

    /// Send a decode command for these halfwords.
    fn decode(m: &mut Mdec, depth: u32, halves: &[u16]) {
        let mut h = halves.to_vec();
        if h.len() % 2 == 1 {
            h.push(END);
        }
        m.write(0, 1 << 29 | depth << 27 | (h.len() / 2) as u32);
        for p in h.chunks(2) {
            m.write(0, p[0] as u32 | (p[1] as u32) << 16);
        }
    }

    fn drain(m: &mut Mdec, n: usize) -> Vec<u32> {
        (0..n).map(|_| m.read(0)).collect()
    }

    /// A block of just a DC value, quant scale 1.
    fn dc(v: u16) -> [u16; 2] {
        [1 << 10 | v, END]
    }

    #[test]
    fn mono_dc_block_is_flat() {
        let mut m = mdec(16);
        // DC 40 * 16 = 640, which the IDCT makes a flat 80: 208 unsigned.
        decode(&mut m, 1, &dc(40));
        assert!(drain(&mut m, 16).iter().all(|&w| w == 0xD0D0_D0D0));
        assert_ne!(m.status(LATER) & 1 << 31, 0);
    }

    #[test]
    fn colour_dc_macroblock_is_flat_grey() {
        let mut m = mdec(8);
        let mut h = Vec::new();
        for v in [0, 0, 32, 32, 32, 32] {
            h.extend(dc(v));
        }
        decode(&mut m, 3, &h);
        // Luma 32, no chroma: 160 in each channel, 20 in 5 bits.
        let px = 20 << 10 | 20 << 5 | 20;
        assert!(drain(&mut m, 128).iter().all(|&w| w == px | px << 16));
    }

    #[test]
    fn full_block_ends_at_coefficient_63() {
        let mut m = mdec(16);
        // A block whose one AC lands on coefficient 63, with no end code
        // before the next block.
        decode(&mut m, 1, &[1 << 10 | 40, 62 << 10, 1 << 10 | 10, END]);
        let out = drain(&mut m, 32);
        assert!(out[..16].iter().all(|&w| w == 0xD0D0_D0D0));
        assert!(out[16..].iter().all(|&w| w == 0x9494_9494));
    }

    #[test]
    fn output_holds_one_macroblock() {
        let mut m = mdec(16);
        let mut h = dc(40).to_vec();
        h.extend(dc(10));
        decode(&mut m, 1, &h);
        assert_eq!(m.output.len(), 16);
        drain(&mut m, 16);
        // The next is decoded as the last is drained, and the command ends
        // with its last macroblock.
        assert_eq!(m.status(LATER) & (1 << 31 | 1 << 29), 0);
        assert!(drain(&mut m, 16).iter().all(|&w| w == 0x9494_9494));
        assert_eq!(m.status(LATER) & (1 << 31 | 1 << 29), 1 << 31);
    }

    #[test]
    fn dma_requests() {
        let mut m = mdec(16);
        m.control(0x6000_0000);
        assert!(m.dma_in_request());
        assert!(!m.dma_out_request(LATER));
        decode(&mut m, 1, &dc(40));
        assert!(m.dma_out_request(LATER));
        drain(&mut m, 16);
        assert!(!m.dma_out_request(LATER));
    }

    #[test]
    fn decoding_takes_time() {
        let mut m = mdec(16);
        m.control(0x6000_0000);
        let mut h = dc(40).to_vec();
        h.extend(dc(10));
        decode(&mut m, 1, &h);
        // Sent at clock 0: one block, so ready a block's time later.
        assert_eq!(m.out_pending(), Some(BLOCK_CYCLES));
        assert!(!m.dma_out_request(BLOCK_CYCLES - 1));
        assert_ne!(m.status(BLOCK_CYCLES - 1) & 1 << 31, 0);
        assert!(m.dma_out_request(BLOCK_CYCLES));
        // Drained later, the next takes its time from then.
        let at = 5000;
        (0..16).for_each(|_| _ = m.read(at));
        assert_eq!(m.out_pending(), Some(at + BLOCK_CYCLES));
    }

    #[test]
    fn status_after_commands_and_reset() {
        let mut m = mdec(16);
        // A finished command leaves FFFFh: no parameters remaining.
        assert_eq!(m.status(LATER) & 0xFFFF, 0xFFFF);
        m.write(0, 0x1E00_0000 | 0x1234);
        assert_eq!(m.status(LATER) & 0x0780_FFFF, 0x0780_1234);
        decode(&mut m, 3, &[1 << 10 | 40, END, 1 << 10]);
        m.control(1 << 31);
        assert_eq!(m.status(LATER), 0x8004_0000);
    }
}
