//! The RSP's vector unit (coprocessor 2): 32 registers of eight 16-bit
//! lanes, the 48-bit accumulator, the flags, the divide unit, and its
//! loads, stores and computations, each decoded from its instruction word.
//!
//! The semantics follow the RSP as ares and n64brew describe it; element
//! 0 is a register's most significant lane (its first bytes in memory).

use crate::lanes::{Lanes, SELECT};

/// A vector register: eight 16-bit lanes, element 0 first. Loads and
/// stores see it as 16 bytes, each lane's high byte first ([`byte`]).
pub type Vreg = [u16; 8];

/// Byte `i` (0 to 15) of a register as memory sees it.
#[inline(always)]
fn byte(v: &Vreg, i: usize) -> u8 {
    let l = v[(i >> 1) & 7];
    if i & 1 == 0 { (l >> 8) as u8 } else { l as u8 }
}

#[inline(always)]
fn set_byte(v: &mut Vreg, i: usize, b: u8) {
    let l = &mut v[(i >> 1) & 7];
    *l = if i & 1 == 0 {
        (*l & 0x00FF) | (b as u16) << 8
    } else {
        (*l & 0xFF00) | b as u16
    };
}

fn clamp_s16(v: i32) -> u16 {
    v.clamp(-32768, 32767) as i16 as u16
}

/// The divide unit's lookup tables.
struct Tables {
    rcp: [u16; 512],
    rsq: [u16; 512],
}

fn tables() -> &'static Tables {
    static T: std::sync::OnceLock<Tables> = std::sync::OnceLock::new();
    T.get_or_init(|| {
        let mut rcp = [0u16; 512];
        let mut rsq = [0u16; 512];
        for i in 0..512u64 {
            let b = (1u64 << 34) / (i + 512);
            rcp[i as usize] = ((b + 1) >> 8) as u16;
            let a = (i + 512) >> (i % 2);
            let mut b = 1u64 << 17;
            while a * (b + 1) * (b + 1) < (1u64 << 44) {
                b += 1;
            }
            rsq[i as usize] = (b >> 1) as u16;
        }
        // The formula gives 0x1_0000 for 1/1.0, which the table holds as all ones.
        rcp[0] = 0xFFFF;
        Tables { rcp, rsq }
    })
}

#[derive(Debug, Clone, Default)]
pub struct Vu {
    pub v: [Vreg; 32],
    /// The accumulator's 48 bits a lane: bits 47 to 32, 31 to 16, and 15 to 0.
    acc_h: Vreg,
    acc_m: Vreg,
    acc_l: Vreg,
    /// `VCO`: carry (low byte) and not-equal (high byte). The flags are
    /// kept as a mask a lane, as [`Lanes`] uses them.
    vco_c: Vreg,
    vco_ne: Vreg,
    /// `VCC`: compare (low byte) and clip (high byte).
    vcc_lo: Vreg,
    vcc_hi: Vreg,
    vce: Vreg,
    div_in: u16,
    div_out: u16,
    div_dp: bool,
}

/// A load or store's fields: register, element and base-relative address.
struct Mem {
    vt: usize,
    e: usize,
    addr: u32,
    op: u32,
}

#[inline(always)]
fn mem_fields(w: u32, base: u32) -> Mem {
    let op = (w >> 11) & 31;
    let shift = match op {
        0 => 0,
        1 => 1,
        2 => 2,
        3 | 6 | 7 => 3,
        _ => 4,
    };
    let offset = (((w & 0x7F) as i32) << 25 >> 25) << shift;
    Mem {
        vt: ((w >> 16) & 31) as usize,
        e: ((w >> 7) & 15) as usize,
        addr: base.wrapping_add(offset as u32),
        op,
    }
}

/// Load `N` bytes at `a` into the `L` lanes from `lane`, if they all fit
/// in the register and in `dmem`.
#[inline(always)]
fn load_lanes<const N: usize, const L: usize>(
    v: &mut Vreg,
    lane: usize,
    dmem: &[u8],
    a: usize,
) -> bool {
    let (Some(v), Some(b)) = (v.get_mut(lane..lane + L), dmem.get(a..a + N)) else {
        return false;
    };
    for (v, b) in v.iter_mut().zip(b.as_chunks().0) {
        *v = u16::from_be_bytes(*b);
    }
    true
}

/// Store the `L` lanes from `lane` as `N` bytes at `a`, as [`load_lanes`] does.
#[inline(always)]
fn store_lanes<const N: usize, const L: usize>(
    v: &Vreg,
    lane: usize,
    dmem: &mut [u8],
    a: usize,
) -> bool {
    let (Some(v), Some(b)) = (v.get(lane..lane + L), dmem.get_mut(a..a + N)) else {
        return false;
    };
    for (v, b) in v.iter().zip(b.as_chunks_mut().0) {
        *b = v.to_be_bytes();
    }
    true
}

impl Vu {
    /// Everything it holds.
    pub fn state(&self) -> impl Iterator<Item = u16> {
        let rest = [
            self.acc_h,
            self.acc_m,
            self.acc_l,
            self.vco_c,
            self.vco_ne,
            self.vcc_lo,
            self.vcc_hi,
            self.vce,
        ];
        let divider = [self.div_in, self.div_out, self.div_dp.into()];
        let vectors = self.v.into_iter().chain(rest).flatten();
        vectors.chain(divider)
    }

    /// Lane `i` of the accumulator, sign-extended.
    fn acc(&self, i: usize) -> i64 {
        (self.acc_h[i] as i16 as i64) << 32 | (self.acc_m[i] as i64) << 16 | self.acc_l[i] as i64
    }

    fn set_acc(&mut self, i: usize, v: i64) {
        self.acc_h[i] = (v >> 32) as u16;
        self.acc_m[i] = (v >> 16) as u16;
        self.acc_l[i] = v as u16;
    }

    /// `MFC2` (rs 0) and `CFC2` (rs 2).
    pub fn read(&self, w: u32) -> u32 {
        let rd = ((w >> 11) & 31) as usize;
        if (w >> 21) & 31 == 2 {
            let bits = |v: &Vreg| Lanes::load(v).bits();
            let both = |hi, lo| i16::from_be_bytes([bits(hi), bits(lo)]) as i32 as u32;
            return match rd & 3 {
                0 => both(&self.vco_ne, &self.vco_c),
                1 => both(&self.vcc_hi, &self.vcc_lo),
                _ => bits(&self.vce) as u32,
            };
        }
        let e = ((w >> 7) & 15) as usize;
        let v = &self.v[rd];
        u16::from_be_bytes([byte(v, e), byte(v, (e + 1) & 15)]) as i16 as i32 as u32
    }

    /// `MTC2` (rs 4) and `CTC2` (rs 6).
    pub fn write(&mut self, w: u32, x: u32) {
        let rd = ((w >> 11) & 31) as usize;
        if (w >> 21) & 31 == 6 {
            let set = |v: &mut Vreg, b: u32| Lanes::from_bits(b as u8).store(v);
            match rd & 3 {
                0 => {
                    set(&mut self.vco_c, x);
                    set(&mut self.vco_ne, x >> 8);
                }
                1 => {
                    set(&mut self.vcc_lo, x);
                    set(&mut self.vcc_hi, x >> 8);
                }
                _ => set(&mut self.vce, x),
            }
            return;
        }
        let e = ((w >> 7) & 15) as usize;
        let v = &mut self.v[rd];
        set_byte(v, e, (x >> 8) as u8);
        if e < 15 {
            set_byte(v, e + 1, x as u8);
        }
    }

    /// A vector load (`LWC2`) from `dmem`, at `base` (the value of `rs`) plus the offset.
    /// Inlined where the word is known, so that what it says is worked out then.
    #[inline(always)]
    pub fn load(&mut self, w: u32, base: u32, dmem: &[u8]) {
        let Mem { vt, e, addr, op } = mem_fields(w, base);
        let a = (addr & 0xFFF) as usize;
        // Whole lanes, from an even element.
        if e & 1 == 0 {
            let v = &mut self.v[vt];
            let done = match op {
                1 => load_lanes::<2, 1>(v, e / 2, dmem, a),
                2 => load_lanes::<4, 2>(v, e / 2, dmem, a),
                3 => load_lanes::<8, 4>(v, e / 2, dmem, a),
                4 if a & 15 == 0 => load_lanes::<16, 8>(v, e / 2, dmem, a),
                _ => false,
            };
            if done {
                return;
            }
        }
        self.load_bytes(w, base, dmem);
    }

    /// [`Vu::load`], a byte at a time.
    #[inline(never)]
    fn load_bytes(&mut self, w: u32, base: u32, dmem: &[u8]) {
        let Mem { vt, e, addr, op } = mem_fields(w, base);
        let rd = |a: u32| dmem[(a & 0xFFF) as usize];
        match op {
            // LBV, LSV, LLV, LDV: bytes from the element on, wrapping in the register.
            0..=3 => {
                let n = 1usize << op;
                for i in 0..n {
                    if e + i < 16 {
                        set_byte(&mut self.v[vt], e + i, rd(addr.wrapping_add(i as u32)));
                    }
                }
            }
            // LQV: up to the end of the aligned 16 bytes.
            4 => {
                let n = 16 - (addr & 15) as usize;
                for i in 0..n {
                    if e + i < 16 {
                        set_byte(&mut self.v[vt], e + i, rd(addr.wrapping_add(i as u32)));
                    }
                }
            }
            // LRV: the aligned 16 bytes' part before the address, into the register's end.
            5 => {
                let start = e + 16 - (addr & 15) as usize;
                let a = addr & !15;
                for (k, i) in (start..16).enumerate() {
                    set_byte(&mut self.v[vt], i, rd(a + k as u32));
                }
            }
            // LPV, LUV: bytes into the lanes' tops, shifted 8 or 7.
            6 | 7 => {
                let index = (addr & 7).wrapping_sub(e as u32);
                let a = addr & !7;
                let shift = if op == 6 { 8 } else { 7 };
                for i in 0..8 {
                    let b = rd(a + (index.wrapping_add(i) & 15)) as u16;
                    self.v[vt][i as usize] = b << shift;
                }
            }
            // LHV: every other byte, shifted 7.
            8 => {
                let index = (addr & 7).wrapping_sub(e as u32);
                let a = addr & !7;
                for i in 0..8 {
                    let b = rd(a + (index.wrapping_add(i * 2) & 15)) as u16;
                    self.v[vt][i as usize] = b << 7;
                }
            }
            // LFV: every fourth byte, into four lanes.
            9 => {
                let index = (addr & 7).wrapping_sub(e as u32);
                let a = addr & !7;
                let start = e >> 1;
                for i in start..start + 4 {
                    let b = rd(a + (index.wrapping_add(i as u32 * 4) & 15)) as u16;
                    self.v[vt][i & 7] = b << 7;
                }
            }
            // LWV: bytes into the register from 16 less the element, wrapping.
            10 => {
                let mut a = addr;
                for i in (16 - e)..(e + 16) {
                    set_byte(&mut self.v[vt], i & 15, rd(a));
                    a = a.wrapping_add(1);
                }
            }
            // LTV: a transposed load, a lane into each of eight registers.
            11 => {
                let begin = addr & !7;
                let mut a = begin + ((e as u32 + (addr & 8)) & 15);
                let base = vt & !7;
                let mut off = e >> 1;
                for i in 0..8 {
                    for k in 0..2 {
                        set_byte(&mut self.v[base + off], i * 2 + k, rd(a));
                        a += 1;
                        if a == begin + 16 {
                            a = begin;
                        }
                    }
                    off = (off + 1) & 7;
                }
            }
            _ => {}
        }
    }

    /// A vector store (`SWC2`) to `dmem`, inlined as [`Vu::load`] is.
    #[inline(always)]
    pub fn store(&self, w: u32, base: u32, dmem: &mut [u8]) {
        let Mem { vt, e, addr, op } = mem_fields(w, base);
        let a = (addr & 0xFFF) as usize;
        // Whole lanes, from an even element.
        if e & 1 == 0 {
            let v = &self.v[vt];
            let done = match op {
                1 => store_lanes::<2, 1>(v, e / 2, dmem, a),
                2 => store_lanes::<4, 2>(v, e / 2, dmem, a),
                3 => store_lanes::<8, 4>(v, e / 2, dmem, a),
                4 if a & 15 == 0 => store_lanes::<16, 8>(v, e / 2, dmem, a),
                _ => false,
            };
            if done {
                return;
            }
        }
        self.store_bytes(w, base, dmem);
    }

    /// [`Vu::store`], a byte at a time.
    #[inline(never)]
    fn store_bytes(&self, w: u32, base: u32, dmem: &mut [u8]) {
        let Mem { vt, e, addr, op } = mem_fields(w, base);
        let v = &self.v[vt];
        let mut wr = |a: u32, b: u8| dmem[(a & 0xFFF) as usize] = b;
        match op {
            0..=3 => {
                for i in 0..1u32 << op {
                    wr(addr.wrapping_add(i), byte(v, (e + i as usize) & 15));
                }
            }
            4 => {
                let n = 16 - (addr & 15);
                for i in 0..n {
                    wr(addr.wrapping_add(i), byte(v, (e + i as usize) & 15));
                }
            }
            5 => {
                let n = addr & 15;
                let base = 16 - n as usize;
                let a = addr & !15;
                for i in 0..n {
                    wr(a + i, byte(v, (e + base + i as usize) & 15));
                }
            }
            6 | 7 => {
                for (k, offset) in (e..e + 8).enumerate() {
                    let packed = (offset & 15) < 8;
                    let b = if packed == (op == 6) {
                        byte(v, (offset & 7) << 1)
                    } else {
                        (v[offset & 7] >> 7) as u8
                    };
                    wr(addr.wrapping_add(k as u32), b);
                }
            }
            8 => {
                let index = addr & 7;
                let a = addr & !7;
                for k in 0..8 {
                    let at = e + k * 2;
                    let b = byte(v, at & 15) << 1 | byte(v, (at + 1) & 15) >> 7;
                    wr(a + ((index + k as u32 * 2) & 15), b);
                }
            }
            9 => {
                let order: Option<[usize; 4]> = match e {
                    0 | 15 => Some([0, 1, 2, 3]),
                    1 => Some([6, 7, 4, 5]),
                    4 => Some([1, 2, 3, 0]),
                    5 => Some([7, 4, 5, 6]),
                    8 => Some([4, 5, 6, 7]),
                    11 => Some([3, 0, 1, 2]),
                    12 => Some([5, 6, 7, 4]),
                    _ => None,
                };
                let index = addr & 7;
                let a = addr & !7;
                for k in 0..4 {
                    let b = order.map_or(0, |o| (v[o[k]] >> 7) as u8);
                    wr(a + ((index + k as u32 * 4) & 15), b);
                }
            }
            10 => {
                let index = addr & 7;
                let a = addr & !7;
                for (k, offset) in (e..e + 16).enumerate() {
                    wr(a + ((index + k as u32) & 15), byte(v, offset & 15));
                }
            }
            11 => {
                let start = vt & !7;
                let mut element = 16 - (e & !1);
                let mut index = (addr & 7).wrapping_sub((e & !1) as u32);
                let a = addr & !7;
                for reg in &self.v[start..start + 8] {
                    for _ in 0..2 {
                        wr(a + (index & 15), byte(reg, element & 15));
                        index = index.wrapping_add(1);
                        element += 1;
                    }
                }
            }
            _ => {}
        }
    }

    /// A computation (`COP2` with bit 25).
    pub fn op(&mut self, w: u32) {
        macro_rules! by_funct {
            ($($f:literal)*) => {
                match w & 63 {
                    $($f => self.op_f::<$f>(w),)*
                    _ => unreachable!(),
                }
            };
        }
        by_funct!(0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30 31 32 33 34 35 36 37 38 39 40 41 42 43 44 45 46 47 48 49 50 51 52 53 54 55 56 57 58 59 60 61 62 63)
    }

    /// [`Vu::op`] for one function (the word's low 6 bits), compiled for
    /// it alone: compiled code calls it directly.
    #[inline(always)]
    pub fn op_f<const F: u32>(&mut self, w: u32) {
        let e = (w >> 21) as usize & 15;
        let vt = (w >> 16) as usize & 31;
        let vs = (w >> 11) as usize & 31;
        let vd = (w >> 6) as usize & 31;
        let s = Lanes::load(&self.v[vs]);
        let t = Lanes::load(&self.v[vt]).select(e);
        let zero = Lanes::splat(0);
        let out = match F {
            0x02 | 0x03 | 0x0A | 0x0B => return self.mpeg(w),
            0x00..=0x0F => self.multiply::<F>(s, t),
            // VADD, VSUB: with the carry, clamped.
            0x10 | 0x11 => {
                // The carry's mask is -1 where it is set.
                let c = Lanes::load(&self.vco_c);
                let (acc, out) = if F == 0x10 {
                    let out = s.min(t).sub_clamped(c).add_clamped(s.max(t));
                    (s.plus(t).minus(c), out)
                } else {
                    // The most `t` and the carry can take, then what is left of them.
                    let most = t.sub_clamped(c);
                    let rest = c.and(t.eq(Lanes::splat(0x7FFF)));
                    let out = s.sub_clamped(most).add_clamped(rest);
                    (s.minus(t).plus(c), out)
                };
                acc.store(&mut self.acc_l);
                self.set_vco(zero, zero);
                out
            }
            // VABS
            0x13 => {
                let neg = s.sign();
                let some = s.eq(zero).flip();
                let t = t.xor(neg);
                t.minus(neg).and(some).store(&mut self.acc_l);
                t.sub_clamped(neg).and(some)
            }
            // VADDC, VSUBC: unsigned, setting the carry (and not-equal).
            0x14 | 0x15 => {
                let out = if F == 0x14 {
                    let sum = s.plus(t);
                    self.set_vco(sum.below(s), zero);
                    sum
                } else {
                    self.set_vco(s.below(t), s.eq(t).flip());
                    s.minus(t)
                };
                out.store(&mut self.acc_l);
                out
            }
            // VSAR: read a slice of the accumulator.
            0x1D => match e {
                8 => Lanes::load(&self.acc_h),
                9 => Lanes::load(&self.acc_m),
                10 => Lanes::load(&self.acc_l),
                _ => zero,
            },
            // VLT, VEQ, VNE, VGE
            0x20..=0x23 => {
                let (c, ne) = (Lanes::load(&self.vco_c), Lanes::load(&self.vco_ne));
                let eq = s.eq(t);
                let r = match F {
                    0x20 => s.less(t).or(eq.and(ne).and(c)),
                    0x21 => eq.and(ne.flip()),
                    0x22 => eq.flip().or(ne),
                    _ => t.less(s).or(eq.and(ne.and(c).flip())),
                };
                self.set_vcc(r, zero);
                self.set_vco(zero, zero);
                self.picked(r, s, t)
            }
            // VCL: the low half of a double-precision clip.
            0x24 => {
                let (sign, ne) = (Lanes::load(&self.vco_c), Lanes::load(&self.vco_ne));
                let sum = s.plus(t);
                let (none, fits) = (sum.eq(zero), sum.below(s).flip());
                let vce = Lanes::load(&self.vce);
                let le = vce.pick(none.or(fits), none.and(fits));
                let ge = s.below(t).flip();
                // Only the lanes found equal so far are decided here.
                let lo = sign.and(ne.flip()).pick(le, Lanes::load(&self.vcc_lo));
                let hi = sign.or(ne).pick(Lanes::load(&self.vcc_hi), ge);
                self.set_vcc(lo, hi);
                self.set_vco(zero, zero);
                zero.store(&mut self.vce);
                self.picked(sign.pick(lo, hi), sign.pick(zero.minus(t), t), s)
            }
            // VCH, VCR: clip against a range, two's or one's complement.
            0x25 | 0x26 => {
                let sign = s.xor(t).sign();
                let ones = Lanes::splat(0xFFFF);
                // Neither can overflow where it is used.
                let (sum, diff) = (s.plus(t), s.minus(t));
                let below = if F == 0x25 {
                    sum.sign().or(sum.eq(zero))
                } else {
                    sum.sign()
                };
                let le = sign.pick(below, t.sign());
                let ge = sign.pick(t.sign(), diff.sign().flip());
                let other = if F == 0x25 { zero.minus(t) } else { t.flip() };
                let mut vce = zero;
                if F == 0x25 {
                    vce = sign.and(sum.eq(ones));
                    let ne = sign.pick(sum, diff).eq(zero).or(vce).flip();
                    self.set_vco(sign, ne);
                } else {
                    self.set_vco(zero, zero);
                }
                self.set_vcc(le, ge);
                vce.store(&mut self.vce);
                self.picked(sign.pick(le, ge), sign.pick(other, t), s)
            }
            // VMRG
            0x27 => {
                self.set_vco(zero, zero);
                self.picked(Lanes::load(&self.vcc_lo), s, t)
            }
            // VAND, VNAND, VOR, VNOR, VXOR, VNXOR
            0x28..=0x2D => {
                let v = match F & !1 {
                    0x28 => s.and(t),
                    0x2A => s.or(t),
                    _ => s.xor(t),
                };
                let v = if F & 1 != 0 { v.flip() } else { v };
                v.store(&mut self.acc_l);
                v
            }
            0x30..=0x36 => {
                let de = vs & 7;
                let x = self.v[vt][e & 7];
                let d = if F == 0x33 {
                    self.v[vt][SELECT[e][de]]
                } else {
                    self.reciprocal(F, x)
                };
                t.store(&mut self.acc_l);
                self.v[vd][de] = d;
                return;
            }
            // VNOP, VNULL
            0x37 | 0x3F => return,
            // The reserved numbers: the accumulator gets the sum, the result is 0.
            _ => {
                s.plus(t).store(&mut self.acc_l);
                zero
            }
        };
        out.store(&mut self.v[vd]);
    }

    #[inline(always)]
    fn set_vco(&mut self, c: Lanes, ne: Lanes) {
        c.store(&mut self.vco_c);
        ne.store(&mut self.vco_ne);
    }

    #[inline(always)]
    fn set_vcc(&mut self, lo: Lanes, hi: Lanes) {
        lo.store(&mut self.vcc_lo);
        hi.store(&mut self.vcc_hi);
    }

    /// `a` where `mask` is set and `b` elsewhere, which the
    /// accumulator's low bits get too.
    #[inline(always)]
    fn picked(&mut self, mask: Lanes, a: Lanes, b: Lanes) -> Lanes {
        let v = mask.pick(a, b);
        v.store(&mut self.acc_l);
        v
    }

    /// The multiplies (`F` below 8) and multiply-accumulates, but for the
    /// MPEG microcode's ([`Vu::mpeg`]).
    #[inline(always)]
    fn multiply<const F: u32>(&mut self, s: Lanes, t: Lanes) -> Lanes {
        let zero = Lanes::splat(0);
        // The product, where its bits go in the accumulator.
        let (mut h, mut m, mut l) = match F & 7 {
            // Signed fractions, doubled.
            0 | 1 => {
                let (l, m) = (s.mul_low(t), s.mul_high_signed(t));
                (m.sign(), m.double().or(l.top_bit()), l.double())
            }
            4 => (zero, zero, s.mul_high_unsigned(t)),
            5 => {
                let m = s.mul_high_mixed(t);
                (m.sign(), m, s.mul_low(t))
            }
            6 => {
                let m = t.mul_high_mixed(s);
                (m.sign(), m, s.mul_low(t))
            }
            _ => (s.mul_high_signed(t), s.mul_low(t), zero),
        };
        if F <= 1 {
            // Rounded: half of the middle's lowest bit.
            let half = Lanes::splat(0x8000);
            let carry = l.sign();
            l = l.xor(half);
            m = m.minus(carry);
            h = h.minus(carry.and(m.eq(zero)));
        } else if F >= 8 {
            // Each mask of carries is -1 where there is one.
            l = l.plus(Lanes::load(&self.acc_l));
            let low = l.below(Lanes::load(&self.acc_l));
            let sum = m.plus(Lanes::load(&self.acc_m));
            let middle = sum.below(m);
            m = sum.minus(low);
            let middle = middle.or(low.and(m.eq(zero)));
            h = h.plus(Lanes::load(&self.acc_h)).minus(middle);
        }
        h.store(&mut self.acc_h);
        m.store(&mut self.acc_m);
        l.store(&mut self.acc_l);
        match F {
            // Clamped as unsigned.
            0x01 | 0x09 => {
                let over = h.eq(zero).flip().or(m.sign());
                m.or(over).and(h.sign().flip())
            }
            // The low bits, unless the rest doesn't fit 16 signed bits.
            0x04 | 0x06 | 0x0C | 0x0E => h.eq(m.sign()).pick(l, h.sign().flip()),
            _ => h.clamp(m),
        }
    }

    /// VMULQ, VMACQ, VRNDP and VRNDN: the MPEG microcode's.
    #[inline(never)]
    fn mpeg(&mut self, w: u32) {
        let (funct, e) = (w & 63, (w >> 21) as usize & 15);
        let (vt, vs) = ((w >> 16) as usize & 31, (w >> 11) as usize & 31);
        let mut out = [0; 8];
        for (i, out) in out.iter_mut().enumerate() {
            let s = self.v[vs][i] as i16 as i64;
            let t = self.v[vt][SELECT[e][i]] as i16 as i64;
            let acc = self.acc(i);
            let v = match funct {
                0x03 => {
                    let p = (s * t) << 16;
                    if p < 0 { p + 31 } else { p }
                }
                0x0B if acc & (1 << 32) != 0 && acc & (1 << 21) == 0 => {
                    if acc < 0 {
                        acc + (32 << 16)
                    } else {
                        acc - (32 << 16)
                    }
                }
                0x02 | 0x0A if (funct == 0x02) == (acc >= 0) => {
                    acc + if vs & 1 != 0 { t << 16 } else { t }
                }
                _ => acc,
            };
            self.set_acc(i, v);
            *out = match funct {
                0x03 | 0x0B => clamp_s16((self.acc(i) >> 17) as i32) & !15,
                _ => clamp_s16((self.acc(i) >> 16) as i32),
            };
        }
        self.v[(w >> 6) as usize & 31] = out;
    }

    /// The divide unit: VRCP, VRCPL, VRCPH, VRSQ, VRSQL and VRSQH of `x`.
    #[inline(never)]
    fn reciprocal(&mut self, funct: u32, x: u16) -> u16 {
        match funct {
            0x32 | 0x36 => {
                self.div_in = x;
                self.div_dp = true;
                self.div_out
            }
            _ => {
                let long = matches!(funct, 0x31 | 0x35) && self.div_dp;
                let input = if long {
                    ((self.div_in as u32) << 16 | x as u32) as i32
                } else {
                    x as i16 as i32
                };
                let r = divide(input, funct >= 0x34);
                self.div_dp = false;
                self.div_out = (r >> 16) as u16;
                r as u16
            }
        }
    }
}

/// The divide unit's reciprocal (or, with `sqrt`, reciprocal square root)
/// of `input`, as 32 bits of fixed point.
fn divide(input: i32, sqrt: bool) -> i32 {
    let mask = input >> 31;
    let mut data = input ^ mask;
    if input > -32768 {
        data = data.wrapping_sub(mask);
    }
    if data == 0 {
        0x7FFF_FFFF
    } else if input == -32768 {
        0xFFFF_0000u32 as i32
    } else {
        let shift = (data as u32).leading_zeros();
        let index = (((data as u64) << shift) & 0x7FC0_0000) >> 22;
        let t = tables();
        let r = if sqrt {
            t.rsq[(index as usize & 0x1FE) | (shift as usize & 1)]
        } else {
            t.rcp[index as usize]
        };
        let r = ((0x10000 | r as u32) << 14) as i32;
        // A square root halves the exponent.
        let r = if sqrt {
            ((r as u32) >> ((31 - shift) >> 1)) as i32
        } else {
            ((r as u32) >> (31 - shift)) as i32
        };
        r ^ mask
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vop(funct: u32, vd: u32, vs: u32, vt: u32, e: u32) -> u32 {
        0x4A00_0000 | e << 21 | vt << 16 | vs << 11 | vd << 6 | funct
    }

    #[test]
    fn multiply_fractions() {
        let mut u = Vu::default();
        u.v[1] = [0x4000; 8]; // 0.5
        u.v[2] = [0x4000, 0x8000, 0, 0x7FFF, 0, 0, 0, 0];
        u.op(vop(0x00, 3, 1, 2, 0)); // vmulf
        assert_eq!(u.v[3][..4], [0x2000, 0xC000, 0, 0x4000]);
        // VMULF of -1 by -1 overflows to 0x7fff.
        u.v[4] = [0x8000; 8];
        u.op(vop(0x00, 5, 4, 4, 0));
        assert_eq!(u.v[5][0], 0x7FFF);
    }

    #[test]
    fn add_with_carry_and_clamp() {
        let mut u = Vu::default();
        u.v[1] = [0xFFFF, 0x7FFF, 1, 0, 0, 0, 0, 0];
        u.v[2] = [1, 1, 2, 0, 0, 0, 0, 0];
        u.op(vop(0x14, 3, 1, 2, 0)); // vaddc
        assert_eq!(u.v[3][..3], [0, 0x8000, 3]);
        assert_eq!(Lanes::load(&u.vco_c).bits(), 1);
        u.op(vop(0x10, 4, 1, 2, 0)); // vadd, with the carry
        assert_eq!(u.v[4][..3], [1, 0x7FFF, 3]);
        assert_eq!(Lanes::load(&u.vco_c).bits(), 0);
    }

    #[test]
    fn reciprocal() {
        let mut u = Vu::default();
        u.v[1] = [2, 0, 0, 0, 0, 0, 0, 0];
        // vrcp v2[0], v1[0], then vrcph for the high half: 1/x is 2^30 / x.
        u.op(vop(0x30, 2, 0, 1, 8));
        u.op(vop(0x32, 3, 0, 1, 8));
        assert_eq!(u.v[3][0], 0x3FFF);
        assert_eq!(divide(1, false), 0x7FFF_C000);
        assert_eq!(divide(0, false), 0x7FFF_FFFF);
        assert_eq!(divide(-1, false), 0x8000_3FFF_u32 as i32);
    }

    #[test]
    fn loads_and_stores() {
        let mut u = Vu::default();
        let mut dmem = vec![0u8; 0x1000];
        for (i, b) in dmem[0x100..0x110].iter_mut().enumerate() {
            *b = i as u8 + 1;
        }
        // lqv v1[0], 0x100(r0); sqv v1[0], 0x200(r0)
        let lqv = 0xC800_2000 | 1 << 16 | 0x10;
        u.load(lqv, 0, &dmem);
        assert_eq!(
            (0..4).map(|i| byte(&u.v[1], i)).collect::<Vec<_>>(),
            [1, 2, 3, 4]
        );
        let sqv = 0xE800_2000 | 1 << 16 | 0x20;
        u.store(sqv, 0, &mut dmem);
        assert_eq!(dmem[0x200..0x210], dmem[0x100..0x110].to_vec()[..]);
        // ssv v1[2], 2(r): bytes 2 and 3 at base + 4.
        let ssv = 0xE800_0800 | 1 << 16 | 2 << 7 | 2;
        u.store(ssv, 0x300, &mut dmem);
        assert_eq!(dmem[0x304..0x306], [3, 4]);
    }
}
