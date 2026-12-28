//! The FPU (coprocessor 1): its registers in either mode, and its
//! arithmetic, conversions and compares.
//!
//! Arithmetic rounds to nearest, whatever the rounding mode; conversions
//! follow it. Results that are NaN are the VR4300's quiet NaN.
//! The cause and flag bits are set for invalid operations, division by
//! zero and inexact conversions, but no exception is raised, and
//! denormals are computed rather than trapped.

use std::cmp::Ordering;

/// The control and status register's bits.
pub mod fcr31 {
    pub const RM: u32 = 3;
    pub const FLAG_INEXACT: u32 = 1 << 2;
    pub const FLAG_DIV_ZERO: u32 = 1 << 5;
    pub const FLAG_INVALID: u32 = 1 << 6;
    pub const CAUSE_INEXACT: u32 = 1 << 12;
    pub const CAUSE_DIV_ZERO: u32 = 1 << 15;
    pub const CAUSE_INVALID: u32 = 1 << 16;
    pub const CAUSE: u32 = 0x3F << 12;
    pub const CONDITION: u32 = 1 << 23;
    /// Bits `CTC1` may write.
    pub const WRITABLE: u32 = 0x0183_FFFF;
}

const NAN_S: u32 = 0x7FBF_FFFF;
const NAN_D: u64 = 0x7FF7_FFFF_FFFF_FFFF;

#[derive(Debug, Clone, Default)]
pub struct Fpu {
    pub r: [u64; 32],
    pub fcr31: u32,
    /// `Status.FR`: 32 64-bit registers, rather than 16 pairs.
    pub fr: bool,
}

impl Fpu {
    /// Register `n` as a word: in 16-pair mode an odd register is the high
    /// half of the even one.
    #[inline(always)]
    pub fn read32(&self, n: u32) -> u32 {
        let n = n as usize & 31;
        if !self.fr && n & 1 != 0 {
            (self.r[n & !1] >> 32) as u32
        } else {
            self.r[n] as u32
        }
    }

    #[inline(always)]
    pub fn write32(&mut self, n: u32, v: u32) {
        let n = n as usize & 31;
        if !self.fr && n & 1 != 0 {
            let r = &mut self.r[n & !1];
            *r = (*r & 0xFFFF_FFFF) | (v as u64) << 32;
        } else {
            let r = &mut self.r[n];
            *r = (*r & !0xFFFF_FFFF) | v as u64;
        }
    }

    /// Register `n` as a doubleword: in 16-pair mode, the even register of its pair.
    #[inline(always)]
    pub fn read64(&self, n: u32) -> u64 {
        self.r[self.index64(n)]
    }

    #[inline(always)]
    pub fn write64(&mut self, n: u32, v: u64) {
        let i = self.index64(n);
        self.r[i] = v;
    }

    #[inline(always)]
    fn index64(&self, n: u32) -> usize {
        let n = n as usize & 31;
        if self.fr { n } else { n & !1 }
    }

    pub fn read_control(&self, n: u32) -> u32 {
        match n {
            0 => 0x0A00,
            31 => self.fcr31,
            _ => 0,
        }
    }

    pub fn write_control(&mut self, n: u32, v: u32) {
        if n == 31 {
            self.fcr31 = v & fcr31::WRITABLE;
        }
    }

    #[inline(always)]
    pub fn condition(&self) -> bool {
        self.fcr31 & fcr31::CONDITION != 0
    }

    fn raise(&mut self, cause: u32) {
        self.fcr31 |= cause;
        // Each cause has its flag 10 bits lower (the unimplemented cause has none).
        self.fcr31 |= (cause >> 10) & 0x7C;
    }

    fn f32(&self, n: u32) -> f32 {
        f32::from_bits(self.read32(n))
    }

    fn f64(&self, n: u32) -> f64 {
        f64::from_bits(self.read64(n))
    }

    fn put_f32(&mut self, n: u32, v: f32) {
        let bits = if v.is_nan() { NAN_S } else { v.to_bits() };
        self.write32(n, bits);
    }

    fn put_f64(&mut self, n: u32, v: f64) {
        let bits = if v.is_nan() { NAN_D } else { v.to_bits() };
        self.write64(n, bits);
    }

    /// Round `v` to an integer in `mode` (0 nearest even, 1 toward zero,
    /// 2 up, 3 down), noting inexact results.
    fn round(&mut self, v: f64, mode: u32) -> f64 {
        let r = match mode {
            0 => v.round_ties_even(),
            1 => v.trunc(),
            2 => v.ceil(),
            _ => v.floor(),
        };
        if r != v {
            self.raise(fcr31::CAUSE_INEXACT);
        }
        r
    }

    /// Which way to move a result from the nearest one, which compares with
    /// the exact value as `nearest`, for the rounding mode: down (-1), up (1)
    /// or not at all. Notes inexact results.
    fn direct(&mut self, nearest: Option<Ordering>, positive: bool) -> i32 {
        let Some(nearest @ (Ordering::Less | Ordering::Greater)) = nearest else {
            return 0;
        };
        self.raise(fcr31::CAUSE_INEXACT);
        let up = match self.fcr31 & fcr31::RM {
            0 => return 0,
            1 => !positive,
            mode => mode == 2,
        };
        match (nearest, up) {
            (Ordering::Less, true) => 1,
            (Ordering::Greater, false) => -1,
            _ => 0,
        }
    }

    /// `v` as a single, rounded in the rounding mode.
    fn single(&mut self, v: f64) -> f32 {
        let r = v as f32;
        step32(r, self.direct((r as f64).partial_cmp(&v), v > 0.0))
    }

    /// `v` rounded in `mode` as a 32-bit integer; NaN and out of range are invalid.
    fn int_w(&mut self, v: f64, mode: u32) -> u32 {
        if v.is_nan() || v >= 2147483648.0 || v < -2147483648.0 {
            self.raise(fcr31::CAUSE_INVALID);
            return 0x7FFF_FFFF;
        }
        let r = self.round(v, mode);
        if !(-2147483648.0..2147483648.0).contains(&r) {
            self.raise(fcr31::CAUSE_INVALID);
            return 0x7FFF_FFFF;
        }
        r as i32 as u32
    }

    fn int_l(&mut self, v: f64, mode: u32) -> u64 {
        if v.is_nan() || v >= 2f64.powi(63) || v < -(2f64.powi(63)) {
            self.raise(fcr31::CAUSE_INVALID);
            return 0x7FFF_FFFF_FFFF_FFFF;
        }
        self.round(v, mode) as i64 as u64
    }

    /// Run the arithmetic, conversion or compare instruction `w`.
    pub fn op(&mut self, w: u32) {
        self.run(w >> 21 & 31, w & 63, w);
    }

    /// [`Fpu::op`] for one format and function (the word's bits 21 to 25, and
    /// its low 6), compiled for them alone: compiled code calls it directly.
    pub fn op_f<const FMT: u32, const FUNCT: u32>(&mut self, w: u32) {
        self.run(FMT, FUNCT, w);
    }

    #[inline(always)]
    fn run(&mut self, fmt: u32, funct: u32, w: u32) {
        let ft = (w >> 16) & 31;
        let fs = (w >> 11) & 31;
        let fd = (w >> 6) & 31;
        self.fcr31 &= !fcr31::CAUSE;
        let rm = self.fcr31 & fcr31::RM;
        // The source as a double, whatever its format (exact for all but
        // the widest integers).
        let src = |f: &Fpu, n: u32| -> f64 {
            match fmt {
                0x10 => f.f32(n) as f64,
                0x11 => f.f64(n),
                0x14 => f.read32(n) as i32 as f64,
                _ => f.read64(n) as i64 as f64,
            }
        };
        match funct {
            0x00..=0x07 if fmt == 0x10 => {
                let (a, b) = (self.f32(fs), self.f32(ft));
                let v = match funct {
                    0 => a + b,
                    1 => a - b,
                    2 => a * b,
                    3 => self.divide(a as f64, b as f64) as f32,
                    4 => self.sqrt(a as f64) as f32,
                    5 => a.abs(),
                    6 => {
                        // MOV copies the bits, NaN or not.
                        let bits = self.read32(fs);
                        self.write32(fd, bits);
                        return;
                    }
                    _ => -a,
                };
                self.note_nan(v.is_nan() && !a.is_nan() && !(funct < 2 && b.is_nan()));
                self.put_f32(fd, v);
            }
            0x00..=0x07 if fmt == 0x11 => {
                let (a, b) = (self.f64(fs), self.f64(ft));
                let v = match funct {
                    0 => a + b,
                    1 => a - b,
                    2 => a * b,
                    3 => self.divide(a, b),
                    4 => self.sqrt(a),
                    5 => a.abs(),
                    6 => {
                        let bits = self.read64(fs);
                        self.write64(fd, bits);
                        return;
                    }
                    _ => -a,
                };
                self.note_nan(v.is_nan() && !a.is_nan() && !(funct < 2 && b.is_nan()));
                self.put_f64(fd, v);
            }
            // ROUND, TRUNC, CEIL, FLOOR to L (8-B) and W (C-F).
            0x08..=0x0F => {
                let v = src(self, fs);
                let mode = funct & 3;
                if funct < 0x0C {
                    let r = self.int_l(v, mode);
                    self.write64(fd, r);
                } else {
                    let r = self.int_w(v, mode);
                    self.write32(fd, r);
                }
            }
            // From a long, rounded once: a double doesn't hold it all.
            0x20 if fmt == 0x15 => {
                let v = self.read64(fs) as i64;
                let r = v as f32;
                let by = self.direct(Some((r as i128).cmp(&(v as i128))), v > 0);
                self.put_f32(fd, step32(r, by));
            }
            0x21 if fmt == 0x15 => {
                let v = self.read64(fs) as i64;
                let r = v as f64;
                let r = match self.direct(Some((r as i128).cmp(&(v as i128))), v > 0) {
                    1 => r.next_up(),
                    -1 => r.next_down(),
                    _ => r,
                };
                self.put_f64(fd, r);
            }
            0x20 => {
                let v = src(self, fs);
                let r = self.single(v);
                self.put_f32(fd, r);
            }
            0x21 => {
                let v = src(self, fs);
                self.put_f64(fd, v);
            }
            0x24 => {
                let v = src(self, fs);
                let r = self.int_w(v, rm);
                self.write32(fd, r);
            }
            0x25 => {
                let v = src(self, fs);
                let r = self.int_l(v, rm);
                self.write64(fd, r);
            }
            0x30..=0x3F if fmt == 0x10 || fmt == 0x11 => {
                let (a, b) = if fmt == 0x10 {
                    (self.f32(fs) as f64, self.f32(ft) as f64)
                } else {
                    (self.f64(fs), self.f64(ft))
                };
                let unordered = a.is_nan() || b.is_nan();
                if unordered && funct & 8 != 0 {
                    self.raise(fcr31::CAUSE_INVALID);
                }
                let c = (unordered && funct & 1 != 0)
                    || (!unordered && a == b && funct & 2 != 0)
                    || (!unordered && a < b && funct & 4 != 0);
                if c {
                    self.fcr31 |= fcr31::CONDITION;
                } else {
                    self.fcr31 &= !fcr31::CONDITION;
                }
            }
            // The rest are unimplemented operations, which do nothing here.
            _ => {}
        }
    }

    fn note_nan(&mut self, invalid: bool) {
        if invalid {
            self.raise(fcr31::CAUSE_INVALID);
        }
    }

    fn divide(&mut self, a: f64, b: f64) -> f64 {
        if b == 0.0 && a != 0.0 && !a.is_nan() {
            self.raise(fcr31::CAUSE_DIV_ZERO);
        }
        a / b
    }

    fn sqrt(&mut self, a: f64) -> f64 {
        a.sqrt()
    }
}

/// The single next to `v`: above it for 1, below it for -1, or `v`.
fn step32(v: f32, by: i32) -> f32 {
    match by {
        1 => v.next_up(),
        -1 => v.next_down(),
        _ => v,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: u32 = 0x10 << 21;
    const D: u32 = 0x11 << 21;
    const W: u32 = 0x14 << 21;

    fn op(fmt: u32, funct: u32, fd: u32, fs: u32, ft: u32) -> u32 {
        0x4400_0000 | fmt | ft << 16 | fs << 11 | fd << 6 | funct
    }

    #[test]
    fn register_modes() {
        let mut f = Fpu::default();
        f.write64(2, 0x1111_2222_3333_4444);
        assert_eq!(f.read32(3), 0x1111_2222);
        assert_eq!(f.read32(2), 0x3333_4444);
        f.write32(3, 0xAAAA_BBBB);
        assert_eq!(f.read64(3), 0xAAAA_BBBB_3333_4444);
        f.fr = true;
        f.write64(3, 5);
        assert_eq!(f.read64(3), 5);
        assert_eq!(f.read64(2), 0xAAAA_BBBB_3333_4444);
    }

    #[test]
    fn arithmetic_and_conversions() {
        let mut f = Fpu {
            fr: true,
            ..Fpu::default()
        };
        f.write32(1, 1.5f32.to_bits());
        f.write32(2, 2.25f32.to_bits());
        f.op(op(S, 0, 3, 1, 2));
        assert_eq!(f32::from_bits(f.read32(3)), 3.75);
        // cvt.d.s, then round.w.d and trunc.w.d of 3.75 and -2.5.
        f.op(op(S, 0x21, 4, 3, 0));
        assert_eq!(f64::from_bits(f.read64(4)), 3.75);
        f.op(op(D, 0x0C, 5, 4, 0));
        assert_eq!(f.read32(5), 4);
        assert_ne!(f.fcr31 & fcr31::CAUSE_INEXACT, 0);
        f.write64(6, (-2.5f64).to_bits());
        f.op(op(D, 0x0C, 7, 6, 0));
        assert_eq!(f.read32(7) as i32, -2);
        f.op(op(D, 0x0F, 7, 6, 0));
        assert_eq!(f.read32(7) as i32, -3);
        // cvt.s.w
        f.write32(8, (-7i32) as u32);
        f.op(op(W, 0x20, 9, 8, 0));
        assert_eq!(f32::from_bits(f.read32(9)), -7.0);
        // 0/0 gives the VR4300's NaN.
        f.write32(10, 0);
        f.op(op(S, 3, 11, 10, 10));
        assert_eq!(f.read32(11), NAN_S);
        assert_ne!(f.fcr31 & fcr31::FLAG_INVALID, 0);
    }

    #[test]
    fn conversions_to_singles_follow_the_rounding_mode() {
        const L: u32 = 0x15 << 21;
        let mut f = Fpu {
            fr: true,
            ..Fpu::default()
        };
        // For each source, the results to nearest, toward zero, up and down.
        let long = |v: i64| (L, v as u64);
        let double = |v: f64| (D, v.to_bits());
        let word = |v: i32| (W, v as u32 as u64);
        let one = 1.0f32;
        for ((fmt, bits), want) in [
            (double(1.0 + 1e-9), [one, one, one.next_up(), one]),
            (double(-1.0 - 1e-9), [-one, -one, -one, (-one).next_down()]),
            (
                double(1e300),
                [f32::INFINITY, f32::MAX, f32::INFINITY, f32::MAX],
            ),
            (double(0.5), [0.5; 4]),
            (
                word(0x0100_0001),
                [16777216.0, 16777216.0, 16777218.0, 16777216.0],
            ),
            // Just over half way between two singles: by way of a double it
            // would be half way, and round to the even one below.
            (
                long((1 << 60) + (1 << 36) + 1),
                [
                    (2f32.powi(60)).next_up(),
                    2f32.powi(60),
                    (2f32.powi(60)).next_up(),
                    2f32.powi(60),
                ],
            ),
        ] {
            f.write64(1, bits);
            for (mode, want) in want.iter().enumerate() {
                f.fcr31 = mode as u32;
                f.op(op(fmt, 0x20, 2, 1, 0));
                let got = f32::from_bits(f.read32(2));
                assert_eq!(got, *want, "{bits:x} in mode {mode}");
                let inexact = f.fcr31 & fcr31::CAUSE_INEXACT != 0;
                assert_eq!(inexact, bits != 0.5f64.to_bits());
            }
        }
        // To a double, only a long is inexact.
        f.write64(1, (1 << 60) + 1);
        for (mode, up) in [(0, 0), (1, 0), (2, 1), (3, 0)] {
            f.fcr31 = mode;
            f.op(op(L, 0x21, 2, 1, 0));
            assert_eq!(f.read64(2), 2f64.powi(60).to_bits() + up);
        }
        // A NaN stays one, and isn't inexact.
        f.fcr31 = 2;
        f.write64(1, NAN_D);
        f.op(op(D, 0x20, 2, 1, 0));
        assert_eq!(f.read32(2), NAN_S);
        assert_eq!(f.fcr31 & fcr31::CAUSE_INEXACT, 0);
    }

    #[test]
    fn compares() {
        let mut f = Fpu {
            fr: true,
            ..Fpu::default()
        };
        f.write32(1, 1.0f32.to_bits());
        f.write32(2, 2.0f32.to_bits());
        f.op(op(S, 0x3C, 0, 1, 2)); // c.lt.s 1 < 2
        assert!(f.condition());
        f.op(op(S, 0x32, 0, 1, 2)); // c.eq.s
        assert!(!f.condition());
        f.write32(3, NAN_S);
        f.op(op(S, 0x31, 0, 3, 1)); // c.un.s
        assert!(f.condition());
    }
}
