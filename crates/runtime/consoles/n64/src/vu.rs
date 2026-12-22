//! The RSP's vector unit (coprocessor 2): 32 registers of eight 16-bit
//! lanes, the 48-bit accumulator, the flags, the divide unit, and its
//! loads, stores and computations, each decoded from its instruction word.
//!
//! The semantics follow the RSP as ares and n64brew describe it; element
//! 0 is a register's most significant lane (its first bytes in memory).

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

/// Which lane each lane reads under each element selector.
const SELECT: [[usize; 8]; 16] = {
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

/// `vt` with element selector `e` applied.
#[inline(always)]
fn select(v: &Vreg, e: u32) -> [u16; 8] {
    let sel = &SELECT[e as usize & 15];
    std::array::from_fn(|i| v[sel[i]])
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
    /// The accumulator: 48 bits a lane, sign-extended.
    pub acc: [i64; 8],
    /// `VCO`: carry (low byte) and not-equal (high byte), a bit a lane.
    pub vco_c: u8,
    pub vco_ne: u8,
    /// `VCC`: compare (low byte) and clip (high byte).
    pub vcc_lo: u8,
    pub vcc_hi: u8,
    pub vce: u8,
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

impl Vu {
    #[inline(always)]
    fn acc(&self, i: usize) -> i64 {
        self.acc[i]
    }

    #[inline(always)]
    fn set_acc(&mut self, i: usize, v: i64) {
        self.acc[i] = (v << 16) >> 16;
    }

    /// Set the accumulator's low 16 bits.
    #[inline(always)]
    fn set_acc_l(&mut self, i: usize, v: u16) {
        self.acc[i] = (self.acc[i] & !0xFFFF) | v as i64;
    }

    /// The accumulator's middle, clamped to 16 signed bits.
    fn clamp_mid(&self, i: usize) -> u16 {
        clamp_s16((self.acc(i) >> 16) as i32)
    }

    /// The accumulator's low bits, saturated when the high and middle don't fit 16 signed bits.
    fn clamp_low(&self, i: usize) -> u16 {
        let hm = (self.acc(i) >> 16) as i32;
        if hm < -32768 {
            0
        } else if hm > 32767 {
            0xFFFF
        } else {
            self.acc[i] as u16
        }
    }

    /// The accumulator's middle, clamped as unsigned (VMULU, VMACU).
    fn clamp_unsigned(&self, i: usize) -> u16 {
        let hm = (self.acc(i) >> 16) as i32;
        if hm < 0 {
            0
        } else if hm > 32767 {
            0xFFFF
        } else {
            hm as u16
        }
    }

    /// `MFC2` (rs 0) and `CFC2` (rs 2).
    pub fn read(&self, w: u32) -> u32 {
        let rd = ((w >> 11) & 31) as usize;
        if (w >> 21) & 31 == 2 {
            return match rd & 3 {
                0 => ((self.vco_ne as u16) << 8 | self.vco_c as u16) as i16 as i32 as u32,
                1 => ((self.vcc_hi as u16) << 8 | self.vcc_lo as u16) as i16 as i32 as u32,
                _ => self.vce as u32,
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
            match rd & 3 {
                0 => {
                    self.vco_c = x as u8;
                    self.vco_ne = (x >> 8) as u8;
                }
                1 => {
                    self.vcc_lo = x as u8;
                    self.vcc_hi = (x >> 8) as u8;
                }
                _ => self.vce = x as u8,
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
    pub fn load(&mut self, w: u32, base: u32, dmem: &[u8]) {
        let Mem { vt, e, addr, op } = mem_fields(w, base);
        let rd = |a: u32| dmem[(a & 0xFFF) as usize];
        // Whole lanes from an even element: two bytes a lane.
        if (1..=4).contains(&op) && e & 1 == 0 {
            let n = if op == 4 {
                16 - (addr & 15) as usize
            } else {
                1 << op
            };
            if n & 1 == 0 {
                let v = &mut self.v[vt];
                for k in 0..n / 2 {
                    let lane = e / 2 + k;
                    if lane < 8 {
                        let a = addr.wrapping_add(2 * k as u32);
                        v[lane] = (rd(a) as u16) << 8 | rd(a.wrapping_add(1)) as u16;
                    }
                }
                return;
            }
        }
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

    /// A vector store (`SWC2`) to `dmem`.
    pub fn store(&self, w: u32, base: u32, dmem: &mut [u8]) {
        let Mem { vt, e, addr, op } = mem_fields(w, base);
        let v = &self.v[vt];
        let mut wr = |a: u32, b: u8| dmem[(a & 0xFFF) as usize] = b;
        // Whole lanes from an even element, wrapping in the register.
        if (1..=4).contains(&op) && e & 1 == 0 {
            let n = if op == 4 {
                16 - (addr & 15) as usize
            } else {
                1 << op
            };
            if n & 1 == 0 {
                for k in 0..n / 2 {
                    let l = v[(e / 2 + k) & 7];
                    let a = addr.wrapping_add(2 * k as u32);
                    wr(a, (l >> 8) as u8);
                    wr(a.wrapping_add(1), l as u8);
                }
                return;
            }
        }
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
    #[inline(never)]
    pub fn op_f<const F: u32>(&mut self, w: u32) {
        self.compute(w, F)
    }

    #[inline(always)]
    fn compute(&mut self, w: u32, funct: u32) {
        let e = (w >> 21) & 15;
        let vt = ((w >> 16) & 31) as usize;
        let vs = ((w >> 11) & 31) as usize;
        let vd = ((w >> 6) & 31) as usize;
        let s = self.v[vs];
        let t = select(&self.v[vt], e);
        let mut out = [0u16; 8];
        match funct {
            // Multiplies, and multiply-accumulates.
            0x00..=0x0F => {
                for i in 0..8 {
                    let (si, ti) = (s[i] as i16 as i64, t[i] as i16 as i64);
                    let (su, tu) = (s[i] as i64, t[i] as i64);
                    let acc = self.acc(i);
                    let v = match funct {
                        0x00 | 0x01 => si * ti * 2 + 0x8000,
                        0x04 => (su * tu) >> 16,
                        0x05 => si * tu,
                        0x06 => su * ti,
                        0x07 => (si * ti) << 16,
                        0x08 | 0x09 => acc + si * ti * 2,
                        0x0C => acc + ((su * tu) >> 16),
                        0x0D => acc + si * tu,
                        0x0E => acc + su * ti,
                        0x0F => acc + ((si * ti) << 16),
                        // VMULQ, VMACQ, VRNDP, VRNDN: the MPEG ucode's.
                        0x03 => {
                            let p = (si * ti) << 16;
                            if p < 0 { p + 31 } else { p }
                        }
                        0x0B => {
                            let a = acc;
                            if a & (1 << 32) != 0 && a & (1 << 21) == 0 {
                                if a < 0 {
                                    a + (32 << 16)
                                } else {
                                    a - (32 << 16)
                                }
                            } else {
                                a
                            }
                        }
                        0x02 | 0x0A => {
                            let x = if vs & 1 != 0 { ti << 16 } else { ti };
                            if (funct == 0x02) == (acc >= 0) {
                                acc + x
                            } else {
                                acc
                            }
                        }
                        _ => acc,
                    };
                    self.set_acc(i, v);
                    out[i] = match funct {
                        0x01 | 0x09 => self.clamp_unsigned(i),
                        0x04 | 0x06 | 0x0C | 0x0E => self.clamp_low(i),
                        0x03 | 0x0B => clamp_s16((self.acc(i) >> 17) as i32) & !15,
                        _ => self.clamp_mid(i),
                    };
                }
            }
            // VADD, VSUB: with the carry, clamped.
            0x10 | 0x11 => {
                for i in 0..8 {
                    let c = (self.vco_c >> i & 1) as i32;
                    let r = if funct == 0x10 {
                        s[i] as i16 as i32 + t[i] as i16 as i32 + c
                    } else {
                        s[i] as i16 as i32 - t[i] as i16 as i32 - c
                    };
                    self.set_acc_l(i, r as u16);
                    out[i] = clamp_s16(r);
                }
                self.vco_c = 0;
                self.vco_ne = 0;
            }
            // VABS
            0x13 => {
                for i in 0..8 {
                    let (si, ti) = (s[i] as i16, t[i] as i16);
                    let (acc, r) = match si {
                        0 => (0, 0),
                        _ if si < 0 => {
                            if ti == i16::MIN {
                                (0x8000, 0x7FFF)
                            } else {
                                (ti.wrapping_neg() as u16, ti.wrapping_neg() as u16)
                            }
                        }
                        _ => (t[i], t[i]),
                    };
                    self.set_acc_l(i, acc);
                    out[i] = r;
                }
            }
            // VADDC, VSUBC: unsigned, setting the carry (and not-equal).
            0x14 | 0x15 => {
                let (mut c, mut ne) = (0u8, 0u8);
                for i in 0..8 {
                    let r = if funct == 0x14 {
                        s[i] as i32 + t[i] as i32
                    } else {
                        s[i] as i32 - t[i] as i32
                    };
                    out[i] = r as u16;
                    self.set_acc_l(i, r as u16);
                    if funct == 0x14 {
                        c |= ((r >> 16 != 0) as u8) << i;
                    } else {
                        c |= ((r < 0) as u8) << i;
                        ne |= ((r != 0) as u8) << i;
                    }
                }
                self.vco_c = c;
                self.vco_ne = ne;
            }
            // VSAR: read a slice of the accumulator.
            0x1D => {
                out = match e {
                    8 => self.acc.map(|a| (a >> 32) as u16),
                    9 => self.acc.map(|a| (a >> 16) as u16),
                    10 => self.acc.map(|a| a as u16),
                    _ => [0; 8],
                };
            }
            // VLT, VEQ, VNE, VGE
            0x20..=0x23 => {
                let mut cc = 0u8;
                for i in 0..8 {
                    let (si, ti) = (s[i] as i16, t[i] as i16);
                    let c = self.vco_c >> i & 1 != 0;
                    let ne = self.vco_ne >> i & 1 != 0;
                    let r = match funct {
                        0x20 => si < ti || (si == ti && ne && c),
                        0x21 => si == ti && !ne,
                        0x22 => si != ti || ne,
                        _ => si > ti || (si == ti && !(ne && c)),
                    };
                    cc |= (r as u8) << i;
                    let v = if r { s[i] } else { t[i] };
                    self.set_acc_l(i, v);
                    out[i] = v;
                }
                self.vcc_lo = cc;
                self.vcc_hi = 0;
                self.vco_c = 0;
                self.vco_ne = 0;
            }
            // VCL: the low half of a double-precision clip.
            0x24 => {
                for i in 0..8 {
                    let bit = 1u8 << i;
                    let (su, tu) = (s[i] as u32, t[i] as u32);
                    let sign = self.vco_c & bit != 0;
                    let ne = self.vco_ne & bit != 0;
                    let v = if sign {
                        if !ne {
                            let sum = su + tu;
                            let carry = sum > 0xFFFF;
                            let zero = sum & 0xFFFF == 0;
                            let le = if self.vce & bit != 0 {
                                zero || !carry
                            } else {
                                zero && !carry
                            };
                            set_bit(&mut self.vcc_lo, i, le);
                        }
                        if self.vcc_lo & bit != 0 {
                            (t[i] as i16).wrapping_neg() as u16
                        } else {
                            s[i]
                        }
                    } else {
                        if !ne {
                            set_bit(&mut self.vcc_hi, i, su >= tu);
                        }
                        if self.vcc_hi & bit != 0 { t[i] } else { s[i] }
                    };
                    self.set_acc_l(i, v);
                    out[i] = v;
                }
                self.vco_c = 0;
                self.vco_ne = 0;
                self.vce = 0;
            }
            // VCH, VCR: clip against a range, two's or one's complement.
            0x25 | 0x26 => {
                let (mut lo, mut hi, mut c, mut ne, mut ce) = (0u8, 0u8, 0u8, 0u8, 0u8);
                for i in 0..8 {
                    let (si, ti) = (s[i] as i16 as i32, t[i] as i16 as i32);
                    let sign = (si ^ ti) < 0;
                    let (le, ge, v) = if funct == 0x25 {
                        if sign {
                            let sum = si + ti;
                            let le = sum <= 0;
                            ce |= ((sum == -1) as u8) << i;
                            ne |= ((sum != 0 && sum != -1) as u8) << i;
                            (le, ti < 0, if le { (-ti) as u16 } else { s[i] })
                        } else {
                            let diff = si - ti;
                            let ge = diff >= 0;
                            ne |= ((diff != 0) as u8) << i;
                            (ti < 0, ge, if ge { t[i] } else { s[i] })
                        }
                    } else if sign {
                        let le = si + ti < 0;
                        (le, ti < 0, if le { !t[i] } else { s[i] })
                    } else {
                        let ge = si - ti >= 0;
                        (ti < 0, ge, if ge { t[i] } else { s[i] })
                    };
                    lo |= (le as u8) << i;
                    hi |= (ge as u8) << i;
                    if funct == 0x25 {
                        c |= (sign as u8) << i;
                    }
                    self.set_acc_l(i, v);
                    out[i] = v;
                }
                self.vcc_lo = lo;
                self.vcc_hi = hi;
                self.vco_c = c;
                self.vco_ne = ne;
                self.vce = ce;
            }
            // VMRG
            0x27 => {
                for i in 0..8 {
                    let v = if self.vcc_lo >> i & 1 != 0 {
                        s[i]
                    } else {
                        t[i]
                    };
                    self.set_acc_l(i, v);
                    out[i] = v;
                }
                self.vco_c = 0;
                self.vco_ne = 0;
            }
            // VAND, VNAND, VOR, VNOR, VXOR, VNXOR
            0x28..=0x2D => {
                for i in 0..8 {
                    let v = match funct {
                        0x28 => s[i] & t[i],
                        0x29 => !(s[i] & t[i]),
                        0x2A => s[i] | t[i],
                        0x2B => !(s[i] | t[i]),
                        0x2C => s[i] ^ t[i],
                        _ => !(s[i] ^ t[i]),
                    };
                    self.set_acc_l(i, v);
                    out[i] = v;
                }
            }
            // The divide unit: VRCP, VRCPL, VRCPH, VMOV, VRSQ, VRSQL, VRSQH.
            0x30..=0x36 => {
                let de = vs & 7;
                let mut d = self.v[vd];
                match funct {
                    0x32 | 0x36 => {
                        self.div_in = self.v[vt][e as usize & 7];
                        self.div_dp = true;
                        d[de] = self.div_out;
                    }
                    0x33 => d[de] = t[de],
                    0x30 | 0x31 | 0x34 | 0x35 => {
                        let x = self.v[vt][e as usize & 7];
                        let long = matches!(funct, 0x31 | 0x35) && self.div_dp;
                        let input = if long {
                            ((self.div_in as u32) << 16 | x as u32) as i32
                        } else {
                            x as i16 as i32
                        };
                        let r = divide(input, funct >= 0x34);
                        self.div_dp = false;
                        self.div_out = (r >> 16) as u16;
                        d[de] = r as u16;
                    }
                    _ => {}
                }
                for (i, &x) in t.iter().enumerate() {
                    self.set_acc_l(i, x);
                }
                self.v[vd] = d;
                return;
            }
            // VNOP, VNULL
            0x37 | 0x3F => return,
            // The reserved numbers: the accumulator gets the sum, the result is 0.
            _ => {
                for i in 0..8 {
                    self.set_acc_l(i, s[i].wrapping_add(t[i]));
                }
            }
        }
        self.v[vd] = out;
    }
}

fn set_bit(b: &mut u8, i: usize, on: bool) {
    if on {
        *b |= 1 << i;
    } else {
        *b &= !(1 << i);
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
        assert_eq!(u.vco_c, 1);
        u.op(vop(0x10, 4, 1, 2, 0)); // vadd, with the carry
        assert_eq!(u.v[4][..3], [1, 0x7FFF, 3]);
        assert_eq!(u.vco_c, 0);
    }

    #[test]
    fn element_selection() {
        let v = [0, 1, 2, 3, 4, 5, 6, 7];
        assert_eq!(select(&v, 2), [0, 0, 2, 2, 4, 4, 6, 6]);
        assert_eq!(select(&v, 5), [1, 1, 1, 1, 5, 5, 5, 5]);
        assert_eq!(select(&v, 11), [3; 8]);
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
