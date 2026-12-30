//! A number for each of eight pixels, worked on at once: WebAssembly's SIMD
//! in a module, plain loops elsewhere.
//!
//! A comparison gives a mask: -1 in the pixels where it holds, 0 elsewhere.

use std::ops::{Add, BitAnd, BitOr, BitXor, Mul, Not, Shl, Shr, Sub};

/// Four of the numbers.
#[cfg(target_arch = "wasm32")]
mod raw {
    use std::arch::wasm32::*;

    pub type Raw = v128;

    #[inline(always)]
    pub fn new(v: [i32; 4]) -> Raw {
        i32x4(v[0], v[1], v[2], v[3])
    }
    #[inline(always)]
    pub fn array(a: Raw) -> [i32; 4] {
        [
            i32x4_extract_lane::<0>(a),
            i32x4_extract_lane::<1>(a),
            i32x4_extract_lane::<2>(a),
            i32x4_extract_lane::<3>(a),
        ]
    }
    #[inline(always)]
    pub fn splat(x: i32) -> Raw {
        i32x4_splat(x)
    }
    #[inline(always)]
    pub fn add(a: Raw, b: Raw) -> Raw {
        i32x4_add(a, b)
    }
    #[inline(always)]
    pub fn sub(a: Raw, b: Raw) -> Raw {
        i32x4_sub(a, b)
    }
    #[inline(always)]
    pub fn mul(a: Raw, b: Raw) -> Raw {
        i32x4_mul(a, b)
    }
    #[inline(always)]
    pub fn bitand(a: Raw, b: Raw) -> Raw {
        v128_and(a, b)
    }
    #[inline(always)]
    pub fn bitor(a: Raw, b: Raw) -> Raw {
        v128_or(a, b)
    }
    #[inline(always)]
    pub fn bitxor(a: Raw, b: Raw) -> Raw {
        v128_xor(a, b)
    }
    #[inline(always)]
    pub fn shl(a: Raw, by: u32) -> Raw {
        i32x4_shl(a, by)
    }
    #[inline(always)]
    pub fn shr(a: Raw, by: u32) -> Raw {
        i32x4_shr(a, by)
    }
    #[inline(always)]
    pub fn min(a: Raw, b: Raw) -> Raw {
        i32x4_min(a, b)
    }
    #[inline(always)]
    pub fn max(a: Raw, b: Raw) -> Raw {
        i32x4_max(a, b)
    }
    #[inline(always)]
    pub fn eq(a: Raw, b: Raw) -> Raw {
        i32x4_eq(a, b)
    }
    #[inline(always)]
    pub fn less(a: Raw, b: Raw) -> Raw {
        i32x4_lt(a, b)
    }
    #[inline(always)]
    pub fn pick(mask: Raw, a: Raw, b: Raw) -> Raw {
        v128_bitselect(a, b, mask)
    }
    #[inline(always)]
    pub fn log2(a: Raw) -> Raw {
        // A float's exponent.
        i32x4_sub(u32x4_shr(f32x4_convert_i32x4(a), 23), i32x4_splat(127))
    }
    #[inline(always)]
    pub fn power(a: Raw) -> Raw {
        i32x4_trunc_sat_f32x4(i32x4_shl(i32x4_add(a, i32x4_splat(127)), 23))
    }
    /// The four after `a`'s first, of `a` and then `b`.
    #[inline(always)]
    pub fn from_second(a: Raw, b: Raw) -> Raw {
        i32x4_shuffle::<1, 2, 3, 4>(a, b)
    }
    /// The four from `a`'s last, of `a` and then `b`.
    #[inline(always)]
    pub fn from_last(a: Raw, b: Raw) -> Raw {
        i32x4_shuffle::<3, 4, 5, 6>(a, b)
    }
    #[inline(always)]
    pub fn bytes(b: [u8; 8]) -> [Raw; 2] {
        let v = u16x8_extend_low_u8x16(u64x2_splat(u64::from_le_bytes(b)));
        [u32x4_extend_low_u16x8(v), u32x4_extend_high_u16x8(v)]
    }
    #[inline(always)]
    pub fn any(a: Raw, b: Raw) -> bool {
        v128_any_true(v128_or(a, b))
    }
    #[inline(always)]
    pub fn halves(b: [u8; 16]) -> [Raw; 2] {
        // SAFETY: `b` is 16 bytes, and the load needs no alignment.
        let v = unsafe { v128_load(b.as_ptr().cast()) };
        let v = u8x16_shuffle::<1, 0, 3, 2, 5, 4, 7, 6, 9, 8, 11, 10, 13, 12, 15, 14>(v, v);
        [u32x4_extend_low_u16x8(v), u32x4_extend_high_u16x8(v)]
    }
    #[inline(always)]
    pub fn to_halves(a: [Raw; 2]) -> [u8; 16] {
        let v = u16x8_narrow_i32x4(a[0], a[1]);
        let v = u8x16_shuffle::<1, 0, 3, 2, 5, 4, 7, 6, 9, 8, 11, 10, 13, 12, 15, 14>(v, v);
        let mut b = [0; 16];
        // SAFETY: `b` is 16 bytes, and the store needs no alignment.
        unsafe { v128_store(b.as_mut_ptr().cast(), v) };
        b
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod raw {
    use std::array::from_fn;

    pub type Raw = [i32; 4];

    pub fn new(v: [i32; 4]) -> Raw {
        v
    }
    pub fn array(a: Raw) -> [i32; 4] {
        a
    }
    pub fn splat(x: i32) -> Raw {
        [x; 4]
    }
    pub fn add(a: Raw, b: Raw) -> Raw {
        from_fn(|i| a[i].wrapping_add(b[i]))
    }
    pub fn sub(a: Raw, b: Raw) -> Raw {
        from_fn(|i| a[i].wrapping_sub(b[i]))
    }
    pub fn mul(a: Raw, b: Raw) -> Raw {
        from_fn(|i| a[i].wrapping_mul(b[i]))
    }
    pub fn bitand(a: Raw, b: Raw) -> Raw {
        from_fn(|i| a[i] & b[i])
    }
    pub fn bitor(a: Raw, b: Raw) -> Raw {
        from_fn(|i| a[i] | b[i])
    }
    pub fn bitxor(a: Raw, b: Raw) -> Raw {
        from_fn(|i| a[i] ^ b[i])
    }
    pub fn shl(a: Raw, by: u32) -> Raw {
        a.map(|x| x << by)
    }
    pub fn shr(a: Raw, by: u32) -> Raw {
        a.map(|x| x >> by)
    }
    pub fn min(a: Raw, b: Raw) -> Raw {
        from_fn(|i| a[i].min(b[i]))
    }
    pub fn max(a: Raw, b: Raw) -> Raw {
        from_fn(|i| a[i].max(b[i]))
    }
    pub fn eq(a: Raw, b: Raw) -> Raw {
        from_fn(|i| -((a[i] == b[i]) as i32))
    }
    pub fn less(a: Raw, b: Raw) -> Raw {
        from_fn(|i| -((a[i] < b[i]) as i32))
    }
    pub fn pick(mask: Raw, a: Raw, b: Raw) -> Raw {
        from_fn(|i| a[i] & mask[i] | b[i] & !mask[i])
    }
    pub fn log2(a: Raw) -> Raw {
        a.map(|x| x.ilog2() as i32)
    }
    pub fn power(a: Raw) -> Raw {
        a.map(|x| 1 << x)
    }
    pub fn from_second(a: Raw, b: Raw) -> Raw {
        [a[1], a[2], a[3], b[0]]
    }
    pub fn from_last(a: Raw, b: Raw) -> Raw {
        [a[3], b[0], b[1], b[2]]
    }
    pub fn bytes(b: [u8; 8]) -> [Raw; 2] {
        [from_fn(|i| b[i] as i32), from_fn(|i| b[i + 4] as i32)]
    }
    pub fn any(a: Raw, b: Raw) -> bool {
        a != [0; 4] || b != [0; 4]
    }
    pub fn halves(b: [u8; 16]) -> [Raw; 2] {
        let at = |i: usize| u16::from_be_bytes([b[i * 2], b[i * 2 + 1]]) as i32;
        [from_fn(at), from_fn(|i| at(i + 4))]
    }
    pub fn to_halves(a: [Raw; 2]) -> [u8; 16] {
        from_fn(|i| (a[i / 8][i / 2 % 4] as u16).to_be_bytes()[i % 2])
    }
}

/// How many there are.
pub const N: usize = 8;

/// Eight numbers, the leftmost pixel's first. Arithmetic wraps, and shifting
/// right keeps the sign.
#[derive(Clone, Copy)]
pub struct Eight([raw::Raw; 2]);

impl Eight {
    #[inline(always)]
    pub fn splat(x: i32) -> Eight {
        Eight([raw::splat(x); 2])
    }

    #[inline(always)]
    pub fn new(v: [i32; N]) -> Eight {
        let [a, b, c, d, e, f, g, h] = v;
        Eight([raw::new([a, b, c, d]), raw::new([e, f, g, h])])
    }

    #[inline(always)]
    pub fn array(self) -> [i32; N] {
        let ([a, b, c, d], [e, f, g, h]) = (raw::array(self.0[0]), raw::array(self.0[1]));
        [a, b, c, d, e, f, g, h]
    }

    /// `f` of each pixel's number in the eight.
    #[inline(always)]
    pub fn from_fn(mut f: impl FnMut(usize) -> i32) -> Eight {
        Eight::new([f(0), f(1), f(2), f(3), f(4), f(5), f(6), f(7)])
    }

    #[inline(always)]
    pub fn bytes(b: [u8; N]) -> Eight {
        Eight(raw::bytes(b))
    }

    /// Eight 16-bit numbers as RDRAM holds them.
    #[inline(always)]
    pub fn halves(b: [u8; 2 * N]) -> Eight {
        Eight(raw::halves(b))
    }

    /// [`Eight::halves`] undone, for numbers of 16 bits.
    #[inline(always)]
    pub fn to_halves(self) -> [u8; 2 * N] {
        raw::to_halves(self.0)
    }

    /// [`Eight::bytes`] undone, for numbers of 8 bits.
    #[inline(always)]
    pub fn to_bytes(self) -> [u8; N] {
        let halves = self.to_halves();
        std::array::from_fn(|i| halves[i * 2 + 1])
    }

    #[inline(always)]
    fn each(self, f: impl Fn(raw::Raw) -> raw::Raw) -> Eight {
        Eight([f(self.0[0]), f(self.0[1])])
    }

    #[inline(always)]
    fn with(self, o: Eight, f: impl Fn(raw::Raw, raw::Raw) -> raw::Raw) -> Eight {
        Eight([f(self.0[0], o.0[0]), f(self.0[1], o.0[1])])
    }

    #[inline(always)]
    pub fn min(self, o: Eight) -> Eight {
        self.with(o, raw::min)
    }

    #[inline(always)]
    pub fn max(self, o: Eight) -> Eight {
        self.with(o, raw::max)
    }

    #[inline(always)]
    pub fn clamp(self, low: i32, high: i32) -> Eight {
        self.max(Eight::splat(low)).min(Eight::splat(high))
    }

    #[inline(always)]
    pub fn eq(self, o: Eight) -> Eight {
        self.with(o, raw::eq)
    }

    /// Whether each is less than `o`'s.
    #[inline(always)]
    pub fn less(self, o: Eight) -> Eight {
        self.with(o, raw::less)
    }

    /// Whether each has any of `bits`.
    #[inline(always)]
    pub fn has(self, bits: i32) -> Eight {
        !(self & bits).eq(Eight::splat(0))
    }

    /// Each one's logarithm to base 2, rounded down: of 1 to 2^24.
    #[inline(always)]
    pub fn log2(self) -> Eight {
        self.each(raw::log2)
    }

    /// 2 to the power of each, which is 0 to 30.
    #[inline(always)]
    pub fn power(self) -> Eight {
        self.each(raw::power)
    }

    /// Each pixel's number as the one on its right has it, and `last`.
    #[inline(always)]
    pub fn next_each(self, last: i32) -> Eight {
        let [a, b] = self.0;
        Eight([
            raw::from_second(a, b),
            raw::from_second(b, raw::splat(last)),
        ])
    }

    /// Each pixel's number as the one on its left has it, after `first`.
    #[inline(always)]
    pub fn previous_each(self, first: i32) -> Eight {
        let [a, b] = self.0;
        Eight([raw::from_last(raw::splat(first), a), raw::from_last(a, b)])
    }

    /// `a` where this mask is set, `b` where it isn't.
    #[inline(always)]
    pub fn pick(self, a: Eight, b: Eight) -> Eight {
        Eight([
            raw::pick(self.0[0], a.0[0], b.0[0]),
            raw::pick(self.0[1], a.0[1], b.0[1]),
        ])
    }

    /// `v` for the first pixel where this mask is set, or else the last.
    #[inline(always)]
    pub fn first(self, v: Eight) -> i32 {
        let (mask, v) = (self.array(), v.array());
        let i = mask.iter().position(|&m| m != 0);
        v[i.unwrap_or(N - 1)]
    }

    /// Whether this mask is set anywhere.
    #[inline(always)]
    pub fn any(self) -> bool {
        raw::any(self.0[0], self.0[1])
    }

    /// Whether this mask is set everywhere.
    #[inline(always)]
    pub fn all(self) -> bool {
        !(!self).any()
    }

    /// The low `bits` bits, sign-extended.
    #[inline(always)]
    pub fn sign(self, bits: u32) -> Eight {
        self << (32 - bits) >> (32 - bits)
    }
}

/// `f` of each of a colour's four channels. The standard library's way isn't
/// always inlined.
#[inline(always)]
pub fn four(f: impl Fn(usize) -> Eight) -> [Eight; 4] {
    [f(0), f(1), f(2), f(3)]
}

macro_rules! operators {
    ($($trait:ident $name:ident;)*) => {
        $(impl $trait for Eight {
            type Output = Eight;
            #[inline(always)]
            fn $name(self, o: Eight) -> Eight {
                self.with(o, raw::$name)
            }
        }

        impl $trait<i32> for Eight {
            type Output = Eight;
            #[inline(always)]
            fn $name(self, o: i32) -> Eight {
                self.with(Eight::splat(o), raw::$name)
            }
        })*
    };
}

operators! {
    Add add;
    Sub sub;
    Mul mul;
    BitAnd bitand;
    BitOr bitor;
    BitXor bitxor;
}

impl Shl<u32> for Eight {
    type Output = Eight;
    #[inline(always)]
    fn shl(self, by: u32) -> Eight {
        self.each(|a| raw::shl(a, by))
    }
}

impl Shr<u32> for Eight {
    type Output = Eight;
    #[inline(always)]
    fn shr(self, by: u32) -> Eight {
        self.each(|a| raw::shr(a, by))
    }
}

impl Not for Eight {
    type Output = Eight;
    #[inline(always)]
    fn not(self) -> Eight {
        self ^ -1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks() {
        let v = Eight::from_fn(|i| i as i32 - 4);
        assert_eq!(v.less(Eight::splat(-2)).array(), [-1, -1, 0, 0, 0, 0, 0, 0]);
        assert_eq!(v.has(1).array(), [0, -1, 0, -1, 0, -1, 0, -1]);
        let (none, all) = (Eight::splat(0), Eight::splat(-1));
        assert!(!none.any() && !none.all() && all.any() && all.all());
        assert!(v.has(1).any() && !v.has(1).all());
        let odd = v.has(1).pick(v, none);
        assert_eq!(odd.array(), [0, -3, 0, -1, 0, 1, 0, 3]);
    }

    #[test]
    fn halves_round_trip() {
        let bytes = std::array::from_fn(|i| (i * 17) as u8);
        let v = Eight::halves(bytes);
        assert_eq!(v.array()[1], 0x2233);
        assert_eq!(v.array()[7], 0xEEFF);
        assert_eq!(v.to_halves(), bytes);
        let bytes = [0, 1, 2, 3, 4, 5, 6, 255];
        assert_eq!(Eight::bytes(bytes).to_bytes(), bytes);
    }

    #[test]
    fn neighbours() {
        let v = Eight::bytes([1, 2, 3, 4, 5, 6, 7, 255]);
        assert_eq!(v.next_each(9).array(), [2, 3, 4, 5, 6, 7, 255, 9]);
        assert_eq!(v.previous_each(9).array(), [9, 1, 2, 3, 4, 5, 6, 7]);
    }

    #[test]
    fn powers() {
        let v = Eight::new([1, 2, 3, 4, 7, 8, 127, 128]);
        assert_eq!(v.log2().array(), [0, 1, 1, 2, 2, 3, 6, 7]);
        assert_eq!(v.log2().power().array(), [1, 2, 2, 4, 4, 8, 64, 128]);
        assert_eq!(Eight::splat(30).power().array(), [1 << 30; N]);
    }

    #[test]
    fn signs() {
        let v = Eight::splat(0x1_8000).sign(16);
        assert_eq!(v.array(), [-0x8000; N]);
        assert_eq!((v >> 3).array(), [-0x1000; N]);
    }
}
