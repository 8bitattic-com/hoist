//! The MDEC: decodes compressed macroblocks (run-length coded, quantised
//! DCT coefficients) into pixels, for full-motion video. Decoding happens as
//! soon as a command's data has arrived.

use std::collections::VecDeque;

const ZIGZAG: [usize; 64] = [
    0, 1, 5, 6, 14, 15, 27, 28, 2, 4, 7, 13, 16, 26, 29, 42, 3, 8, 12, 17, 25, 30, 41, 43, 9, 11,
    18, 24, 31, 40, 44, 53, 10, 19, 23, 32, 39, 45, 52, 54, 20, 22, 33, 38, 46, 51, 55, 60, 21, 34,
    37, 47, 50, 56, 59, 61, 35, 36, 48, 49, 57, 58, 62, 63,
];

pub struct Mdec {
    input: Vec<u32>,
    /// Words the current command still needs.
    needed: usize,
    command: u32,
    pub output: VecDeque<u32>,
    luma_q: [u8; 64],
    chroma_q: [u8; 64],
    scale: [i16; 64],
    /// Index of each coefficient in zigzag order (the inverse of [`ZIGZAG`]).
    zagzig: [usize; 64],
    enable_in: bool,
    enable_out: bool,
}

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
            input: Vec::new(),
            needed: 0,
            command: 0,
            output: VecDeque::new(),
            luma_q: [0; 64],
            chroma_q: [0; 64],
            scale: [0; 64],
            zagzig,
            enable_in: false,
            enable_out: false,
        }
    }

    pub fn status(&self) -> u32 {
        let mut s = 0;
        if self.output.is_empty() {
            s |= 1 << 31;
        }
        if self.needed > 0 {
            s |= 1 << 29;
        }
        if self.enable_in && self.needed > 0 {
            s |= 1 << 28;
        }
        if self.enable_out && !self.output.is_empty() {
            s |= 1 << 27;
        }
        s |= ((self.command >> 25) & 0xF) << 23;
        s | (self.needed.saturating_sub(1) as u32 & 0xFFFF)
    }

    pub fn control(&mut self, v: u32) {
        if v & (1 << 31) != 0 {
            self.input.clear();
            self.output.clear();
            self.needed = 0;
            self.command = 0;
        }
        self.enable_in = v & (1 << 30) != 0;
        self.enable_out = v & (1 << 29) != 0;
    }

    pub fn read(&mut self) -> u32 {
        self.output.pop_front().unwrap_or(0)
    }

    pub fn write(&mut self, v: u32) {
        if self.needed == 0 {
            self.command = v;
            self.input.clear();
            self.needed = match v >> 29 {
                1 => (v & 0xFFFF) as usize,
                2 => {
                    if v & 1 != 0 {
                        32
                    } else {
                        16
                    }
                }
                3 => 32,
                _ => 0,
            };
            return;
        }
        self.input.push(v);
        self.needed -= 1;
        if self.needed == 0 {
            self.finish();
        }
    }

    fn finish(&mut self) {
        let data = std::mem::take(&mut self.input);
        let bytes: Vec<u8> = data.iter().flat_map(|w| w.to_le_bytes()).collect();
        match self.command >> 29 {
            1 => self.decode(&data),
            2 => {
                self.luma_q.copy_from_slice(&bytes[..64]);
                if self.command & 1 != 0 {
                    self.chroma_q.copy_from_slice(&bytes[64..128]);
                }
            }
            3 => {
                for i in 0..64 {
                    self.scale[i] = i16::from_le_bytes([bytes[i * 2], bytes[i * 2 + 1]]);
                }
            }
            _ => {}
        }
    }

    /// Run-length decode and dequantise one block. Returns `None` at the end of the data.
    fn block(&self, src: &mut impl Iterator<Item = u16>, q: &[u8; 64]) -> Option<[i32; 64]> {
        let mut blk = [0i32; 64];
        let mut n = src.next()?;
        while n == 0xFE00 {
            n = src.next()?;
        }
        let q_scale = (n >> 10) as i32;
        let sext = |v: u16| ((v as i32) << 22) >> 22;
        let mut k = 0usize;
        let mut val = sext(n & 0x3FF) * q[0] as i32;
        loop {
            if q_scale == 0 {
                val = sext(n & 0x3FF) * 2;
            }
            let val_c = val.clamp(-0x400, 0x3FF);
            if q_scale > 0 {
                blk[self.zagzig[k]] = val_c;
            } else {
                blk[k] = val_c;
            }
            n = src.next()?;
            if n == 0xFE00 {
                break;
            }
            k += ((n >> 10) + 1) as usize;
            if k > 63 {
                break;
            }
            val = (sext(n & 0x3FF) * q[k] as i32 * q_scale + 4) / 8;
        }
        Some(self.idct(blk))
    }

    fn idct(&self, blk: [i32; 64]) -> [i32; 64] {
        let mut src = blk;
        let mut dst = [0i32; 64];
        for _ in 0..2 {
            for x in 0..8 {
                for y in 0..8 {
                    let mut sum = 0i64;
                    for z in 0..8 {
                        sum += src[y + z * 8] as i64 * (self.scale[x + z * 8] as i64 / 8);
                    }
                    dst[x + y * 8] = ((sum + 0xFFF) / 0x2000) as i32;
                }
            }
            std::mem::swap(&mut src, &mut dst);
        }
        src
    }

    fn decode(&mut self, data: &[u32]) {
        let depth = (self.command >> 27) & 3;
        let signed = self.command & (1 << 26) != 0;
        let bit15 = if self.command & (1 << 25) != 0 {
            0x8000u32
        } else {
            0
        };
        let mut halves = data.iter().flat_map(|w| [*w as u16, (*w >> 16) as u16]);
        let mut out_bytes: Vec<u8> = Vec::new();
        loop {
            if depth >= 2 {
                let Some(cr) = self.block(&mut halves, &self.chroma_q.clone()) else {
                    break;
                };
                let Some(cb) = self.block(&mut halves, &self.chroma_q.clone()) else {
                    break;
                };
                let mut ys = [[0i32; 64]; 4];
                let mut ok = true;
                for y in &mut ys {
                    match self.block(&mut halves, &self.luma_q.clone()) {
                        Some(b) => *y = b,
                        None => ok = false,
                    }
                }
                if !ok {
                    break;
                }
                // A 16x16 macroblock, row by row.
                let mut pixels = [[0u8; 3]; 256];
                for (bi, yb) in ys.iter().enumerate() {
                    let (xx, yy) = ((bi & 1) * 8, (bi >> 1) * 8);
                    for y in 0..8 {
                        for x in 0..8 {
                            let ci = (x + xx) / 2 + ((y + yy) / 2) * 8;
                            let (r, b) = (cr[ci], cb[ci]);
                            let g = (-88 * b - 183 * r) >> 8;
                            let r = (359 * r) >> 8;
                            let b = (454 * b) >> 8;
                            let l = yb[x + y * 8];
                            let c = |v: i32| {
                                let v = (l + v).clamp(-128, 127);
                                (if signed { v } else { v + 128 }) as u8
                            };
                            pixels[(y + yy) * 16 + x + xx] = [c(r), c(g), c(b)];
                        }
                    }
                }
                if depth == 2 {
                    for p in pixels {
                        out_bytes.extend_from_slice(&p);
                    }
                } else {
                    for p in pixels {
                        let c = (p[0] as u32 >> 3)
                            | (p[1] as u32 >> 3) << 5
                            | (p[2] as u32 >> 3) << 10
                            | bit15;
                        out_bytes.extend_from_slice(&(c as u16).to_le_bytes());
                    }
                }
            } else {
                let Some(yb) = self.block(&mut halves, &self.luma_q.clone()) else {
                    break;
                };
                let lum: Vec<u8> = yb
                    .iter()
                    .map(|&l| {
                        let v = l.clamp(-128, 127);
                        (if signed { v } else { v + 128 }) as u8
                    })
                    .collect();
                if depth == 1 {
                    out_bytes.extend_from_slice(&lum);
                } else {
                    for pair in lum.chunks(2) {
                        out_bytes.push((pair[0] >> 4) | (pair[1] >> 4) << 4);
                    }
                }
            }
        }
        for w in out_bytes.chunks(4) {
            let mut b = [0u8; 4];
            b[..w.len()].copy_from_slice(w);
            self.output.push_back(u32::from_le_bytes(b));
        }
    }
}
