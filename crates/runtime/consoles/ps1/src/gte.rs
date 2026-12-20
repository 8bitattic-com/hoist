//! The GTE: coprocessor 2, the fixed-point maths unit games use for 3D
//! (rotation, perspective, lighting, depth cueing). Its results, flags and
//! saturation follow the hardware exactly, as documented in psx-spx.

/// Leading-zero table for the hardware's divider (`UNR`).
fn unr(i: usize) -> u32 {
    ((0x40000 / (i as i64 + 0x100) + 1) / 2 - 0x101).max(0) as u32
}

#[derive(Clone)]
pub struct Gte {
    // Data registers.
    v: [[i16; 3]; 3],
    rgbc: [u8; 4],
    otz: u16,
    ir: [i16; 4],
    sxy: [(i16, i16); 3],
    sz: [u16; 4],
    rgb: [[u8; 4]; 3],
    res1: u32,
    mac: [i32; 4],
    lzcs: u32,
    // Control registers.
    rt: [[i16; 3]; 3],
    tr: [i32; 3],
    llm: [[i16; 3]; 3],
    bk: [i32; 3],
    lcm: [[i16; 3]; 3],
    fc: [i32; 3],
    ofx: i32,
    ofy: i32,
    h: u16,
    dqa: i16,
    dqb: i32,
    zsf3: i16,
    zsf4: i16,
    flag: u32,
    unr: [u32; 0x101],
}

impl Default for Gte {
    fn default() -> Self {
        Gte {
            v: [[0; 3]; 3],
            rgbc: [0; 4],
            otz: 0,
            ir: [0; 4],
            sxy: [(0, 0); 3],
            sz: [0; 4],
            rgb: [[0; 4]; 3],
            res1: 0,
            mac: [0; 4],
            lzcs: 0,
            rt: [[0; 3]; 3],
            tr: [0; 3],
            llm: [[0; 3]; 3],
            bk: [0; 3],
            lcm: [[0; 3]; 3],
            fc: [0; 3],
            ofx: 0,
            ofy: 0,
            h: 0,
            dqa: 0,
            dqb: 0,
            zsf3: 0,
            zsf4: 0,
            flag: 0,
            unr: std::array::from_fn(unr),
        }
    }
}

const fn lo(v: u32) -> i16 {
    v as i16
}
const fn hi(v: u32) -> i16 {
    (v >> 16) as i16
}
const fn pair(a: i16, b: i16) -> u32 {
    a as u16 as u32 | (b as u16 as u32) << 16
}

/// Which matrix and vector `MVMVA` uses.
#[derive(Clone, Copy)]
enum Matrix {
    Rotation,
    Light,
    Colour,
    Garbage,
}

impl Gte {
    fn matrix(&self, m: Matrix) -> [[i16; 3]; 3] {
        match m {
            Matrix::Rotation => self.rt,
            Matrix::Light => self.llm,
            Matrix::Colour => self.lcm,
            Matrix::Garbage => {
                let r = (self.rgbc[0] as i16) << 4;
                [[-r, r, self.ir[0]], [self.rt[0][2]; 3], [self.rt[1][1]; 3]]
            }
        }
    }

    // ---- Register access ----

    pub fn read(&self, n: u32) -> u32 {
        match n & 31 {
            0 => pair(self.v[0][0], self.v[0][1]),
            1 => self.v[0][2] as i32 as u32,
            2 => pair(self.v[1][0], self.v[1][1]),
            3 => self.v[1][2] as i32 as u32,
            4 => pair(self.v[2][0], self.v[2][1]),
            5 => self.v[2][2] as i32 as u32,
            6 => u32::from_le_bytes(self.rgbc),
            7 => self.otz as u32,
            8..=11 => self.ir[(n - 8) as usize] as i32 as u32,
            12..=14 => {
                let (x, y) = self.sxy[(n - 12) as usize];
                pair(x, y)
            }
            15 => pair(self.sxy[2].0, self.sxy[2].1),
            16..=19 => self.sz[(n - 16) as usize] as u32,
            20..=22 => u32::from_le_bytes(self.rgb[(n - 20) as usize]),
            23 => self.res1,
            24..=27 => self.mac[(n - 24) as usize] as u32,
            28 | 29 => {
                let c = |i: usize| ((self.ir[i] >> 7).clamp(0, 0x1F)) as u32;
                c(1) | c(2) << 5 | c(3) << 10
            }
            30 => self.lzcs,
            _ => {
                let v = self.lzcs as i32;
                if v < 0 {
                    v.leading_ones()
                } else {
                    v.leading_zeros()
                }
            }
        }
    }

    pub fn write(&mut self, n: u32, v: u32) {
        match n & 31 {
            0 => self.v[0] = [lo(v), hi(v), self.v[0][2]],
            1 => self.v[0][2] = lo(v),
            2 => self.v[1] = [lo(v), hi(v), self.v[1][2]],
            3 => self.v[1][2] = lo(v),
            4 => self.v[2] = [lo(v), hi(v), self.v[2][2]],
            5 => self.v[2][2] = lo(v),
            6 => self.rgbc = v.to_le_bytes(),
            7 => self.otz = v as u16,
            8..=11 => self.ir[(n - 8) as usize] = lo(v),
            12..=14 => self.sxy[(n - 12) as usize] = (lo(v), hi(v)),
            15 => {
                self.sxy[0] = self.sxy[1];
                self.sxy[1] = self.sxy[2];
                self.sxy[2] = (lo(v), hi(v));
            }
            16..=19 => self.sz[(n - 16) as usize] = v as u16,
            20..=22 => self.rgb[(n - 20) as usize] = v.to_le_bytes(),
            23 => self.res1 = v,
            24..=27 => self.mac[(n - 24) as usize] = v as i32,
            28 => {
                self.ir[1] = ((v & 0x1F) << 7) as i16;
                self.ir[2] = (((v >> 5) & 0x1F) << 7) as i16;
                self.ir[3] = (((v >> 10) & 0x1F) << 7) as i16;
            }
            29 => {}
            30 => self.lzcs = v,
            _ => {}
        }
    }

    fn write_matrix(m: &mut [[i16; 3]; 3], n: u32, v: u32) {
        match n {
            0 => (m[0][0], m[0][1]) = (lo(v), hi(v)),
            1 => (m[0][2], m[1][0]) = (lo(v), hi(v)),
            2 => (m[1][1], m[1][2]) = (lo(v), hi(v)),
            3 => (m[2][0], m[2][1]) = (lo(v), hi(v)),
            _ => m[2][2] = lo(v),
        }
    }

    fn read_matrix(m: &[[i16; 3]; 3], n: u32) -> u32 {
        match n {
            0 => pair(m[0][0], m[0][1]),
            1 => pair(m[0][2], m[1][0]),
            2 => pair(m[1][1], m[1][2]),
            3 => pair(m[2][0], m[2][1]),
            _ => m[2][2] as i32 as u32,
        }
    }

    pub fn read_control(&self, n: u32) -> u32 {
        match n & 31 {
            n @ 0..=4 => Self::read_matrix(&self.rt, n),
            n @ 5..=7 => self.tr[(n - 5) as usize] as u32,
            n @ 8..=12 => Self::read_matrix(&self.llm, n - 8),
            n @ 13..=15 => self.bk[(n - 13) as usize] as u32,
            n @ 16..=20 => Self::read_matrix(&self.lcm, n - 16),
            n @ 21..=23 => self.fc[(n - 21) as usize] as u32,
            24 => self.ofx as u32,
            25 => self.ofy as u32,
            // H reads back sign-extended, though it is unsigned.
            26 => self.h as i16 as i32 as u32,
            27 => self.dqa as i32 as u32,
            28 => self.dqb as u32,
            29 => self.zsf3 as i32 as u32,
            30 => self.zsf4 as i32 as u32,
            _ => self.flag,
        }
    }

    pub fn write_control(&mut self, n: u32, v: u32) {
        match n & 31 {
            n @ 0..=4 => Self::write_matrix(&mut self.rt, n, v),
            n @ 5..=7 => self.tr[(n - 5) as usize] = v as i32,
            n @ 8..=12 => Self::write_matrix(&mut self.llm, n - 8, v),
            n @ 13..=15 => self.bk[(n - 13) as usize] = v as i32,
            n @ 16..=20 => Self::write_matrix(&mut self.lcm, n - 16, v),
            n @ 21..=23 => self.fc[(n - 21) as usize] = v as i32,
            24 => self.ofx = v as i32,
            25 => self.ofy = v as i32,
            26 => self.h = v as u16,
            27 => self.dqa = v as i16,
            28 => self.dqb = v as i32,
            29 => self.zsf3 = v as i16,
            30 => self.zsf4 = v as i16,
            _ => {
                self.flag = v & 0x7FFF_F000;
                self.update_flag();
            }
        }
    }

    fn update_flag(&mut self) {
        if self.flag & 0x7F87_E000 != 0 {
            self.flag |= 1 << 31;
        } else {
            self.flag &= !(1 << 31);
        }
    }

    // ---- Arithmetic with the hardware's flags ----

    /// Check a 44-bit MAC1-3 value for overflow, and wrap it to 44 bits.
    fn mac44(&mut self, i: usize, v: i64) -> i64 {
        if v > (1 << 43) - 1 {
            self.flag |= 1 << (31 - i);
        } else if v < -(1 << 43) {
            self.flag |= 1 << (28 - i);
        }
        (v << 20) >> 20
    }

    fn set_mac(&mut self, i: usize, v: i64, shift: u32) -> i64 {
        let v = self.mac44(i, v);
        self.mac[i] = (v >> shift) as i32;
        v
    }

    fn set_ir(&mut self, i: usize, v: i32, lm: bool) {
        let min = if lm { 0 } else { -0x8000 };
        let c = v.clamp(min, 0x7FFF);
        if c != v {
            self.flag |= 1 << (25 - i);
        }
        self.ir[i] = c as i16;
    }

    fn set_mac_ir(&mut self, i: usize, v: i64, shift: u32, lm: bool) {
        self.set_mac(i, v, shift);
        self.set_ir(i, self.mac[i], lm);
    }

    /// Check a MAC0 value for 32-bit overflow.
    fn mac0(&mut self, v: i64) -> i64 {
        if v > i32::MAX as i64 {
            self.flag |= 1 << 16;
        } else if v < i32::MIN as i64 {
            self.flag |= 1 << 15;
        }
        self.mac[0] = v as i32;
        v
    }

    fn set_ir0(&mut self, v: i64) {
        let c = v.clamp(0, 0x1000);
        if c != v {
            self.flag |= 1 << 12;
        }
        self.ir[0] = c as i16;
    }

    fn push_sz(&mut self, v: i64) {
        let c = v.clamp(0, 0xFFFF);
        if c != v {
            self.flag |= 1 << 18;
        }
        self.sz = [self.sz[1], self.sz[2], self.sz[3], c as u16];
    }

    fn push_sxy(&mut self, x: i64, y: i64) {
        let cx = x.clamp(-0x400, 0x3FF);
        let cy = y.clamp(-0x400, 0x3FF);
        if cx != x {
            self.flag |= 1 << 14;
        }
        if cy != y {
            self.flag |= 1 << 13;
        }
        self.sxy = [self.sxy[1], self.sxy[2], (cx as i16, cy as i16)];
    }

    fn push_rgb_from_mac(&mut self) {
        let mut c = [0u8; 4];
        for i in 0..3 {
            let v = self.mac[i + 1] >> 4;
            let k = v.clamp(0, 255);
            if k != v {
                self.flag |= 1 << (21 - i);
            }
            c[i] = k as u8;
        }
        c[3] = self.rgbc[3];
        self.rgb = [self.rgb[1], self.rgb[2], c];
    }

    /// The divider: `H / SZ3`, as the hardware approximates it.
    fn divide(&mut self) -> i64 {
        let (h, z) = (self.h as u32, self.sz[3] as u32);
        if h < z * 2 {
            let shift = (z as u16).leading_zeros();
            let n = (h as u64) << shift;
            let d = z << shift;
            let u = self.unr[((d - 0x7FC0) >> 7) as usize] + 0x101;
            let d = (0x200_0080 - (d as u64 * u as u64)) >> 8;
            let d = (0x80 + d * u as u64) >> 8;
            (((n * d) + 0x8000) >> 16).min(0x1FFFF) as i64
        } else {
            self.flag |= 1 << 17;
            0x1FFFF
        }
    }

    /// `(t << 12) + m * v`, one row at a time with each step's overflow checked.
    fn mul_matrix(&mut self, m: [[i16; 3]; 3], v: [i16; 3], t: [i64; 3], shift: u32, lm: bool) {
        for i in 0..3 {
            let mut acc = self.mac44(i + 1, (t[i] << 12) + m[i][0] as i64 * v[0] as i64);
            acc = self.mac44(i + 1, acc + m[i][1] as i64 * v[1] as i64);
            acc += m[i][2] as i64 * v[2] as i64;
            self.set_mac_ir(i + 1, acc, shift, lm);
        }
    }

    fn irs(&self) -> [i16; 3] {
        [self.ir[1], self.ir[2], self.ir[3]]
    }

    fn rtp(&mut self, n: usize, shift: u32, lm: bool, last: bool) {
        let v = self.v[n];
        let mut z = 0;
        for i in 0..3 {
            let mut acc = self.mac44(
                i + 1,
                ((self.tr[i] as i64) << 12) + self.rt[i][0] as i64 * v[0] as i64,
            );
            acc = self.mac44(i + 1, acc + self.rt[i][1] as i64 * v[1] as i64);
            acc = self.set_mac(i + 1, acc + self.rt[i][2] as i64 * v[2] as i64, shift);
            if i < 2 {
                self.set_ir(i + 1, self.mac[i + 1], lm);
            } else {
                z = acc;
            }
        }
        // IR3 is saturated from MAC3, but its flag comes from MAC3 >> 12.
        let z12 = z >> 12;
        if !(-0x8000..=0x7FFF).contains(&z12) {
            self.flag |= 1 << 22;
        }
        let min = if lm { 0 } else { -0x8000 };
        self.ir[3] = self.mac[3].clamp(min, 0x7FFF) as i16;
        self.push_sz(z12);
        let f = self.divide();
        let sx = self.mac0(f * self.ir[1] as i64 + self.ofx as i64);
        let sy = self.mac0(f * self.ir[2] as i64 + self.ofy as i64);
        self.push_sxy(sx >> 16, sy >> 16);
        if last {
            let dz = self.mac0(f * self.dqa as i64 + self.dqb as i64);
            self.set_ir0(dz >> 12);
        }
    }

    /// `MAC + (FC - MAC) * IR0`, from MAC values before their shift.
    fn interpolate(&mut self, mac: [i64; 3], shift: u32, lm: bool) {
        for (i, &m) in mac.iter().enumerate() {
            self.set_mac_ir(i + 1, ((self.fc[i] as i64) << 12) - m, shift, false);
        }
        for (i, &m) in mac.iter().enumerate() {
            let v = self.ir[i + 1] as i64 * self.ir[0] as i64 + m;
            self.set_mac_ir(i + 1, v, shift, lm);
        }
    }

    /// Light a normal: `LLM * v`, then `BK + LCM * IR`.
    fn light(&mut self, v: [i16; 3], shift: u32, lm: bool) {
        self.mul_matrix(self.llm, v, [0; 3], shift, lm);
        self.colour_matrix(shift, lm);
    }

    fn colour_matrix(&mut self, shift: u32, lm: bool) {
        let bk = self.bk.map(|x| x as i64);
        self.mul_matrix(self.lcm, self.irs(), bk, shift, lm);
    }

    /// `[R*IR1, G*IR2, B*IR3] << 4`.
    fn tinted(&self) -> [i64; 3] {
        std::array::from_fn(|i| ((self.rgbc[i] as i64) * self.ir[i + 1] as i64) << 4)
    }

    fn colour(&mut self, shift: u32, lm: bool) {
        let t = self.tinted();
        for (i, v) in t.into_iter().enumerate() {
            self.set_mac_ir(i + 1, v, shift, lm);
        }
        self.push_rgb_from_mac();
    }

    fn depth_cue(&mut self, shift: u32, lm: bool) {
        let t = self.tinted();
        self.interpolate(t, shift, lm);
        self.push_rgb_from_mac();
    }

    /// Run the command in `cmd` (the instruction's low 25 bits).
    pub fn command(&mut self, cmd: u32) {
        let shift = if cmd & (1 << 19) != 0 { 12 } else { 0 };
        let lm = cmd & (1 << 10) != 0;
        self.flag = 0;
        match cmd & 63 {
            0x01 => self.rtp(0, shift, lm, true),
            0x06 => {
                let [(x0, y0), (x1, y1), (x2, y2)] = self.sxy.map(|(x, y)| (x as i64, y as i64));
                self.mac0(x0 * y1 + x1 * y2 + x2 * y0 - x0 * y2 - x1 * y0 - x2 * y1);
            }
            0x0C => {
                let d = [
                    self.rt[0][0] as i64,
                    self.rt[1][1] as i64,
                    self.rt[2][2] as i64,
                ];
                let ir = [self.ir[1] as i64, self.ir[2] as i64, self.ir[3] as i64];
                self.set_mac_ir(1, ir[2] * d[1] - ir[1] * d[2], shift, lm);
                self.set_mac_ir(2, ir[0] * d[2] - ir[2] * d[0], shift, lm);
                self.set_mac_ir(3, ir[1] * d[0] - ir[0] * d[1], shift, lm);
            }
            0x10 => {
                let c = self.rgbc;
                self.interpolate(std::array::from_fn(|i| (c[i] as i64) << 16), shift, lm);
                self.push_rgb_from_mac();
            }
            0x11 => {
                let ir = self.irs();
                self.interpolate(ir.map(|x| (x as i64) << 12), shift, lm);
                self.push_rgb_from_mac();
            }
            0x12 => self.mvmva(cmd, shift, lm),
            0x13 => {
                self.light(self.v[0], shift, lm);
                self.depth_cue(shift, lm);
            }
            0x14 => {
                self.colour_matrix(shift, lm);
                self.depth_cue(shift, lm);
            }
            0x16 => {
                for n in 0..3 {
                    self.light(self.v[n], shift, lm);
                    self.depth_cue(shift, lm);
                }
            }
            0x1B => {
                self.light(self.v[0], shift, lm);
                self.colour(shift, lm);
            }
            0x1C => {
                self.colour_matrix(shift, lm);
                self.colour(shift, lm);
            }
            0x1E => {
                self.light(self.v[0], shift, lm);
                self.push_rgb_from_mac();
            }
            0x20 => {
                for n in 0..3 {
                    self.light(self.v[n], shift, lm);
                    self.push_rgb_from_mac();
                }
            }
            0x28 => {
                for i in 1..4 {
                    let x = self.ir[i] as i64;
                    self.set_mac_ir(i, x * x, shift, lm);
                }
            }
            0x29 => self.depth_cue(shift, lm),
            0x2A => {
                for _ in 0..3 {
                    let c = self.rgb[0];
                    self.interpolate(std::array::from_fn(|i| (c[i] as i64) << 16), shift, lm);
                    self.push_rgb_from_mac();
                }
            }
            0x2D => {
                let s = self.sz[1] as i64 + self.sz[2] as i64 + self.sz[3] as i64;
                let v = self.mac0(self.zsf3 as i64 * s);
                self.set_otz(v >> 12);
            }
            0x2E => {
                let s: i64 = self.sz.iter().map(|&z| z as i64).sum();
                let v = self.mac0(self.zsf4 as i64 * s);
                self.set_otz(v >> 12);
            }
            0x30 => {
                self.rtp(0, shift, lm, false);
                self.rtp(1, shift, lm, false);
                self.rtp(2, shift, lm, true);
            }
            0x3D => {
                for i in 1..4 {
                    let v = self.ir[i] as i64 * self.ir[0] as i64;
                    self.set_mac_ir(i, v, shift, lm);
                }
                self.push_rgb_from_mac();
            }
            0x3E => {
                for i in 1..4 {
                    let v = ((self.mac[i] as i64) << shift) + self.ir[i] as i64 * self.ir[0] as i64;
                    self.set_mac_ir(i, v, shift, lm);
                }
                self.push_rgb_from_mac();
            }
            0x3F => {
                for n in 0..3 {
                    self.light(self.v[n], shift, lm);
                    self.colour(shift, lm);
                }
            }
            _ => {}
        }
        self.update_flag();
    }

    fn set_otz(&mut self, v: i64) {
        let c = v.clamp(0, 0xFFFF);
        if c != v {
            self.flag |= 1 << 18;
        }
        self.otz = c as u16;
    }

    fn mvmva(&mut self, cmd: u32, shift: u32, lm: bool) {
        let m = self.matrix(match (cmd >> 17) & 3 {
            0 => Matrix::Rotation,
            1 => Matrix::Light,
            2 => Matrix::Colour,
            _ => Matrix::Garbage,
        });
        let v = match (cmd >> 15) & 3 {
            3 => self.irs(),
            n => self.v[n as usize],
        };
        let t: [i64; 3] = match (cmd >> 13) & 3 {
            0 => self.tr.map(|x| x as i64),
            1 => self.bk.map(|x| x as i64),
            2 => self.fc.map(|x| x as i64),
            _ => [0; 3],
        };
        if (cmd >> 13) & 3 == 2 {
            // With the far colour the hardware is bugged: the first column
            // and the translation only set flags.
            for i in 0..3 {
                let first = self.mac44(i + 1, (t[i] << 12) + m[i][0] as i64 * v[0] as i64);
                self.set_ir(i + 1, (first >> shift) as i32, false);
                let acc = self.mac44(i + 1, m[i][1] as i64 * v[1] as i64);
                self.set_mac_ir(i + 1, acc + m[i][2] as i64 * v[2] as i64, shift, lm);
            }
        } else {
            self.mul_matrix(m, v, t, shift, lm);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registers_read_back() {
        let mut g = Gte::default();
        g.write(1, 0xFFFF_8000);
        assert_eq!(g.read(1), 0xFFFF_8000);
        g.write(15, 0x0002_0001);
        assert_eq!(g.read(14), 0x0002_0001);
        g.write(28, 0x7FFF);
        assert_eq!(g.read(9) as i32, 0x1F << 7);
        assert_eq!(g.read(29), 0x7FFF);
        g.write(30, 0xFFFF_0000);
        assert_eq!(g.read(31), 16);
        g.write(30, 1);
        assert_eq!(g.read(31), 31);
        g.write_control(26, 0xFFFF);
        assert_eq!(g.read_control(26), 0xFFFF_FFFF);
        g.write_control(31, 0xFFFF_FFFF);
        assert_eq!(g.read_control(31), 0xFFFF_F000);
    }

    #[test]
    fn perspective_transform() {
        let mut g = Gte::default();
        // Identity rotation (1.0 = 0x1000), translation (0, 0, 0x1000).
        g.write_control(0, 0x1000);
        g.write_control(2, 0x1000);
        g.write_control(4, 0x1000);
        g.write_control(7, 0x1000);
        g.write_control(24, 160 << 16);
        g.write_control(25, 120 << 16);
        g.write_control(26, 0x1000);
        g.write(0, pair(100, 50));
        g.write(1, 0);
        g.command(0x0018_0001); // rtps, sf
        assert_eq!(g.read(19), 0x1000);
        let sxy = g.read(14);
        assert_eq!((lo(sxy), hi(sxy)), (260, 170));
        assert_eq!(g.read_control(31), 0);
    }

    #[test]
    fn nclip_and_average_z() {
        let mut g = Gte::default();
        g.write(12, pair(0, 0));
        g.write(13, pair(10, 0));
        g.write(14, pair(0, 10));
        g.command(0x0140_0006);
        assert_eq!(g.read(24), 100);
        g.write_control(29, 0x555);
        for (i, z) in [10, 20, 30, 40].into_iter().enumerate() {
            g.write(16 + i as u32, z);
        }
        g.command(0x0158_002D);
        assert_eq!(g.read(7), (0x555 * 90) >> 12);
    }
}
