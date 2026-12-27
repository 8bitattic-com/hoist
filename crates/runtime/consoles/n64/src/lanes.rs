//! Eight 16-bit lanes worked on at once, for the RSP's vector unit
//! ([`crate::vu`]): WebAssembly's SIMD in a module, plain loops elsewhere.
//!
//! A comparison gives a mask: all ones in the lanes where it holds.

#[cfg(target_arch = "wasm32")]
mod raw {
    use std::arch::wasm32::*;

    pub type Raw = v128;

    #[inline(always)]
    pub fn new(v: [u16; 8]) -> Raw {
        u16x8(v[0], v[1], v[2], v[3], v[4], v[5], v[6], v[7])
    }
    #[inline(always)]
    pub fn load(v: &[u16; 8]) -> Raw {
        // SAFETY: `v` is 16 bytes, and the load needs no alignment.
        unsafe { v128_load(v.as_ptr().cast()) }
    }
    #[inline(always)]
    pub fn store(a: Raw, v: &mut [u16; 8]) {
        // SAFETY: `v` is 16 bytes, and the store needs no alignment.
        unsafe { v128_store(v.as_mut_ptr().cast(), a) }
    }
    #[inline(always)]
    pub fn splat(x: u16) -> Raw {
        u16x8_splat(x)
    }
    #[inline(always)]
    pub fn and(a: Raw, b: Raw) -> Raw {
        v128_and(a, b)
    }
    #[inline(always)]
    pub fn or(a: Raw, b: Raw) -> Raw {
        v128_or(a, b)
    }
    #[inline(always)]
    pub fn xor(a: Raw, b: Raw) -> Raw {
        v128_xor(a, b)
    }
    #[inline(always)]
    pub fn flip(a: Raw) -> Raw {
        v128_not(a)
    }
    #[inline(always)]
    pub fn pick(mask: Raw, a: Raw, b: Raw) -> Raw {
        v128_bitselect(a, b, mask)
    }
    #[inline(always)]
    pub fn plus(a: Raw, b: Raw) -> Raw {
        u16x8_add(a, b)
    }
    #[inline(always)]
    pub fn minus(a: Raw, b: Raw) -> Raw {
        u16x8_sub(a, b)
    }
    #[inline(always)]
    pub fn add_clamped(a: Raw, b: Raw) -> Raw {
        i16x8_add_sat(a, b)
    }
    #[inline(always)]
    pub fn sub_clamped(a: Raw, b: Raw) -> Raw {
        i16x8_sub_sat(a, b)
    }
    #[inline(always)]
    pub fn min(a: Raw, b: Raw) -> Raw {
        i16x8_min(a, b)
    }
    #[inline(always)]
    pub fn max(a: Raw, b: Raw) -> Raw {
        i16x8_max(a, b)
    }
    #[inline(always)]
    pub fn eq(a: Raw, b: Raw) -> Raw {
        u16x8_eq(a, b)
    }
    #[inline(always)]
    pub fn less(a: Raw, b: Raw) -> Raw {
        i16x8_lt(a, b)
    }
    #[inline(always)]
    pub fn below(a: Raw, b: Raw) -> Raw {
        u16x8_lt(a, b)
    }
    #[inline(always)]
    pub fn sign(a: Raw) -> Raw {
        i16x8_shr(a, 15)
    }
    #[inline(always)]
    pub fn double(a: Raw) -> Raw {
        u16x8_shl(a, 1)
    }
    #[inline(always)]
    pub fn top_bit(a: Raw) -> Raw {
        u16x8_shr(a, 15)
    }
    #[inline(always)]
    pub fn mul_low(a: Raw, b: Raw) -> Raw {
        u16x8_mul(a, b)
    }
    #[inline(always)]
    pub fn mul_high_signed(a: Raw, b: Raw) -> Raw {
        let (l, h) = (i32x4_extmul_low_i16x8(a, b), i32x4_extmul_high_i16x8(a, b));
        u16x8_shuffle::<1, 3, 5, 7, 9, 11, 13, 15>(l, h)
    }
    #[inline(always)]
    pub fn mul_high_unsigned(a: Raw, b: Raw) -> Raw {
        let (l, h) = (u32x4_extmul_low_u16x8(a, b), u32x4_extmul_high_u16x8(a, b));
        u16x8_shuffle::<1, 3, 5, 7, 9, 11, 13, 15>(l, h)
    }
    #[inline(always)]
    pub fn clamp(high: Raw, low: Raw) -> Raw {
        let l = u16x8_shuffle::<0, 8, 1, 9, 2, 10, 3, 11>(low, high);
        let h = u16x8_shuffle::<4, 12, 5, 13, 6, 14, 7, 15>(low, high);
        i16x8_narrow_i32x4(l, h)
    }
    #[inline(always)]
    pub fn bits(a: Raw) -> u8 {
        u16x8_bitmask(a)
    }
    /// Each selector's bytes.
    static BYTES: [[u8; 16]; 16] = {
        let mut t = [[0; 16]; 16];
        let mut e = 0;
        while e < 16 {
            let mut i = 0;
            while i < 16 {
                t[e][i] = (super::SELECT[e][i / 2] * 2 + i % 2) as u8;
                i += 1;
            }
            e += 1;
        }
        t
    };
    #[inline(always)]
    pub fn select(a: Raw, e: usize) -> Raw {
        // SAFETY: each row is 16 bytes, and the load needs no alignment.
        u8x16_swizzle(a, unsafe { v128_load(BYTES[e & 15].as_ptr().cast()) })
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod raw {
    use std::array::from_fn;

    pub type Raw = [u16; 8];

    fn mask(f: impl Fn(usize) -> bool) -> Raw {
        from_fn(|i| if f(i) { 0xFFFF } else { 0 })
    }
    fn signed(a: Raw, i: usize) -> i32 {
        a[i] as i16 as i32
    }

    pub fn new(v: [u16; 8]) -> Raw {
        v
    }
    pub fn load(v: &[u16; 8]) -> Raw {
        *v
    }
    pub fn store(a: Raw, v: &mut [u16; 8]) {
        *v = a;
    }
    pub fn splat(x: u16) -> Raw {
        [x; 8]
    }
    pub fn and(a: Raw, b: Raw) -> Raw {
        from_fn(|i| a[i] & b[i])
    }
    pub fn or(a: Raw, b: Raw) -> Raw {
        from_fn(|i| a[i] | b[i])
    }
    pub fn xor(a: Raw, b: Raw) -> Raw {
        from_fn(|i| a[i] ^ b[i])
    }
    pub fn flip(a: Raw) -> Raw {
        a.map(|x| !x)
    }
    pub fn pick(mask: Raw, a: Raw, b: Raw) -> Raw {
        from_fn(|i| a[i] & mask[i] | b[i] & !mask[i])
    }
    pub fn plus(a: Raw, b: Raw) -> Raw {
        from_fn(|i| a[i].wrapping_add(b[i]))
    }
    pub fn minus(a: Raw, b: Raw) -> Raw {
        from_fn(|i| a[i].wrapping_sub(b[i]))
    }
    pub fn add_clamped(a: Raw, b: Raw) -> Raw {
        from_fn(|i| (a[i] as i16).saturating_add(b[i] as i16) as u16)
    }
    pub fn sub_clamped(a: Raw, b: Raw) -> Raw {
        from_fn(|i| (a[i] as i16).saturating_sub(b[i] as i16) as u16)
    }
    pub fn min(a: Raw, b: Raw) -> Raw {
        from_fn(|i| (a[i] as i16).min(b[i] as i16) as u16)
    }
    pub fn max(a: Raw, b: Raw) -> Raw {
        from_fn(|i| (a[i] as i16).max(b[i] as i16) as u16)
    }
    pub fn eq(a: Raw, b: Raw) -> Raw {
        mask(|i| a[i] == b[i])
    }
    pub fn less(a: Raw, b: Raw) -> Raw {
        mask(|i| (a[i] as i16) < b[i] as i16)
    }
    pub fn below(a: Raw, b: Raw) -> Raw {
        mask(|i| a[i] < b[i])
    }
    pub fn sign(a: Raw) -> Raw {
        mask(|i| a[i] >> 15 != 0)
    }
    pub fn double(a: Raw) -> Raw {
        a.map(|x| x << 1)
    }
    pub fn top_bit(a: Raw) -> Raw {
        a.map(|x| x >> 15)
    }
    pub fn mul_low(a: Raw, b: Raw) -> Raw {
        from_fn(|i| a[i].wrapping_mul(b[i]))
    }
    pub fn mul_high_signed(a: Raw, b: Raw) -> Raw {
        from_fn(|i| ((signed(a, i) * signed(b, i)) >> 16) as u16)
    }
    pub fn mul_high_unsigned(a: Raw, b: Raw) -> Raw {
        from_fn(|i| ((a[i] as u32 * b[i] as u32) >> 16) as u16)
    }
    pub fn clamp(high: Raw, low: Raw) -> Raw {
        from_fn(|i| (signed(high, i) << 16 | low[i] as i32).clamp(-0x8000, 0x7FFF) as u16)
    }
    pub fn bits(a: Raw) -> u8 {
        (0..8).fold(0, |b, i| b | ((a[i] >> 15) as u8) << i)
    }
    pub fn select(a: Raw, e: usize) -> Raw {
        super::SELECT[e & 15].map(|i| a[i])
    }
}

/// Which lane each lane reads under each element selector.
pub const SELECT: [[usize; 8]; 16] = {
    let mut t = [[0; 8]; 16];
    let mut e = 0;
    while e < 16 {
        let mut i = 0;
        while i < 8 {
            t[e][i] = match e {
                0 | 1 => i,
                2 | 3 => (i & !1) | (e & 1),
                4..=7 => (i & !3) | (e & 3),
                _ => e & 7,
            };
            i += 1;
        }
        e += 1;
    }
    t
};

/// Eight 16-bit lanes, element 0 first.
#[derive(Clone, Copy)]
pub struct Lanes(raw::Raw);

macro_rules! ops {
    ($($(#[$doc:meta])* $name:ident($($arg:ident),*);)*) => {
        $($(#[$doc])*
        #[inline(always)]
        pub fn $name(self, $($arg: Lanes),*) -> Lanes {
            Lanes(raw::$name(self.0, $($arg.0),*))
        })*
    };
}

impl Lanes {
    #[inline(always)]
    pub fn load(v: &[u16; 8]) -> Lanes {
        Lanes(raw::load(v))
    }

    #[inline(always)]
    pub fn store(self, v: &mut [u16; 8]) {
        raw::store(self.0, v)
    }

    #[inline(always)]
    pub fn splat(x: u16) -> Lanes {
        Lanes(raw::splat(x))
    }

    /// The lanes element selector `e` picks for each.
    #[inline(always)]
    pub fn select(self, e: usize) -> Lanes {
        Lanes(raw::select(self.0, e))
    }

    /// The mask with lane `i` set where bit `i` of `b` is.
    #[inline(always)]
    pub fn from_bits(b: u8) -> Lanes {
        let bit = Lanes(raw::new([1, 2, 4, 8, 16, 32, 64, 128]));
        Lanes::splat(b as u16).and(bit).eq(bit)
    }

    /// Each lane's top bit: [`Lanes::from_bits`] undone.
    #[inline(always)]
    pub fn bits(self) -> u8 {
        raw::bits(self.0)
    }

    ops! {
        and(b);
        or(b);
        xor(b);
        /// Every bit the other way.
        flip();
        /// `a` where this mask is set, `b` where it isn't.
        pick(a, b);
        /// Adding, wrapping.
        plus(b);
        /// Subtracting, wrapping.
        minus(b);
        /// Adding, clamped to 16 signed bits.
        add_clamped(b);
        /// Subtracting, clamped to 16 signed bits.
        sub_clamped(b);
        /// The smaller, signed.
        min(b);
        /// The larger, signed.
        max(b);
        eq(b);
        /// Less than, signed.
        less(b);
        /// Less than, unsigned.
        below(b);
        /// The mask of lanes below 0.
        sign();
        /// Shifted left by 1.
        double();
        /// The top bit, as 0 or 1.
        top_bit();
        /// The product's low half.
        mul_low(b);
        /// The product's high half, both signed.
        mul_high_signed(b);
        /// The product's high half, both unsigned.
        mul_high_unsigned(b);
        /// The 32-bit numbers with these high halves and `low`'s low ones,
        /// clamped to 16 signed bits.
        clamp(low);
    }

    /// The product's high half, this signed and `b` unsigned.
    #[inline(always)]
    pub fn mul_high_mixed(self, b: Lanes) -> Lanes {
        self.mul_high_unsigned(b).minus(self.sign().and(b))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lanes(v: [u16; 8]) -> Lanes {
        Lanes::load(&v)
    }

    fn array(l: Lanes) -> [u16; 8] {
        let mut v = [0; 8];
        l.store(&mut v);
        v
    }

    #[test]
    fn selects_elements() {
        let v = lanes([0, 1, 2, 3, 4, 5, 6, 7]);
        assert_eq!(array(v.select(2)), [0, 0, 2, 2, 4, 4, 6, 6]);
        assert_eq!(array(v.select(5)), [1, 1, 1, 1, 5, 5, 5, 5]);
        assert_eq!(array(v.select(11)), [3; 8]);
    }

    #[test]
    fn masks_and_bits() {
        for b in 0..=255 {
            assert_eq!(Lanes::from_bits(b).bits(), b);
        }
    }

    #[test]
    fn products() {
        let a = lanes([0x8000, 0xFFFF, 0x7FFF, 2, 0, 0, 0, 0]);
        let b = lanes([0x8000, 0xFFFF, 0xFFFF, 3, 0, 0, 0, 0]);
        assert_eq!(array(a.mul_low(b))[..4], [0, 1, 0x8001, 6]);
        assert_eq!(array(a.mul_high_signed(b))[..4], [0x4000, 0, 0xFFFF, 0]);
        assert_eq!(
            array(a.mul_high_unsigned(b))[..4],
            [0x4000, 0xFFFE, 0x7FFE, 0]
        );
        assert_eq!(array(a.mul_high_mixed(b))[..4], [0xC000, 0xFFFF, 0x7FFE, 0]);
    }

    #[test]
    fn clamps() {
        let high = lanes([0, 0, 0xFFFF, 0xFFFF, 1, 0x8000, 0, 0]);
        let low = lanes([0x7FFF, 0x8000, 0x8000, 0x7FFF, 0, 0, 0, 5]);
        assert_eq!(
            array(high.clamp(low)),
            [0x7FFF, 0x7FFF, 0x8000, 0x8000, 0x7FFF, 0x8000, 0, 5]
        );
    }
}
