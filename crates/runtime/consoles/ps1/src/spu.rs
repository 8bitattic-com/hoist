//! The sound unit: 24 voices playing ADPCM samples from 512 KiB of sound
//! RAM, with envelopes, pitch modulation, noise and reverb, mixed with the
//! drive's audio at 44.1 kHz.
//!
//! Samples are made lazily, when the SPU is touched or a frame ends. Only
//! while its interrupt is enabled does it need a look at every sample.
//! Simplifications: linear interpolation between samples (the hardware's
//! is Gaussian), and volume sweeps hold their level.

use std::collections::VecDeque;

/// CPU cycles per sample.
pub const CYCLES_PER_SAMPLE: u64 = 768;
pub const SAMPLE_RATE: u32 = 44_100;
const RAM: usize = 512 * 1024;

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
enum Phase {
    Attack,
    Decay,
    Sustain,
    Release,
    #[default]
    Off,
}

#[derive(Clone, Copy, Default)]
struct Voice {
    vol: [i16; 2],
    pitch: u16,
    start: u32,
    repeat: u32,
    /// The repeat address was written by the CPU since key-on: loop-start flags leave it.
    repeat_written: bool,
    adsr: u32,
    level: i32,
    phase: Phase,
    env_counter: u32,
    addr: u32,
    counter: u32,
    buf: [i16; 28],
    idx: usize,
    prev: i16,
    old: i32,
    older: i32,
    flags: u8,
    /// Output before volume, for pitch modulation of the next voice.
    out: i32,
}

pub struct Spu {
    pub ram: Vec<u8>,
    regs: [u16; 0x200],
    voices: [Voice; 24],
    main_vol: [i16; 2],
    cnt: u16,
    stat_irq: bool,
    transfer_addr: u32,
    endx: u32,
    noise_level: u16,
    noise_timer: i32,
    reverb_addr: u32,
    reverb_out: [i32; 2],
    reverb_odd: bool,
    capture: u32,
    /// The clock of the next sample.
    next_sample: u64,
    pub samples: Vec<f32>,
}

impl Default for Spu {
    fn default() -> Self {
        Self::new()
    }
}

impl Spu {
    pub fn new() -> Spu {
        Spu {
            ram: vec![0; RAM],
            regs: [0; 0x200],
            voices: [Voice::default(); 24],
            main_vol: [0; 2],
            cnt: 0,
            stat_irq: false,
            transfer_addr: 0,
            endx: 0,
            noise_level: 1,
            noise_timer: 0,
            reverb_addr: 0,
            reverb_out: [0; 2],
            reverb_odd: false,
            capture: 0,
            next_sample: CYCLES_PER_SAMPLE,
            samples: Vec::new(),
        }
    }

    fn irq_enabled(&self) -> bool {
        self.cnt & (1 << 15) != 0 && self.cnt & (1 << 6) != 0
    }

    fn irq_addr(&self) -> u32 {
        (self.regs[0xD2] as u32) * 8
    }

    /// Touching `addr` in sound RAM. Returns whether that interrupts.
    fn touch(&mut self, addr: u32, len: u32) -> bool {
        if !self.irq_enabled() || self.stat_irq {
            return false;
        }
        let irq = self.irq_addr();
        if irq >= addr && irq < addr + len {
            self.stat_irq = true;
            return true;
        }
        false
    }

    pub fn next_event(&self) -> u64 {
        if self.irq_enabled() && !self.stat_irq {
            self.next_sample
        } else {
            u64::MAX
        }
    }

    /// Make samples up to `clock`, taking drive audio from `cd`. Returns
    /// whether the SPU interrupts.
    pub fn run(&mut self, clock: u64, cd: &mut VecDeque<(i16, i16)>) -> bool {
        let mut irq = false;
        while self.next_sample <= clock {
            self.next_sample += CYCLES_PER_SAMPLE;
            irq |= self.sample(cd);
        }
        irq
    }

    fn sample(&mut self, cd: &mut VecDeque<(i16, i16)>) -> bool {
        let mut irq = false;
        let mut mix = [0i32; 2];
        let mut rev = [0i32; 2];
        let pmon = self.regs[0xC8] as u32 | (self.regs[0xC9] as u32) << 16;
        let non = self.regs[0xCA] as u32 | (self.regs[0xCB] as u32) << 16;
        let eon = self.regs[0xCC] as u32 | (self.regs[0xCD] as u32) << 16;
        self.step_noise();
        for v in 0..24 {
            let prev_out = if v > 0 { self.voices[v - 1].out } else { 0 };
            let (s, touched) = self.voice(
                v,
                pmon & (1 << v) != 0 && v > 0,
                prev_out,
                non & (1 << v) != 0,
            );
            if let Some(a) = touched {
                irq |= self.touch(a, 16);
            }
            let vo = &self.voices[v];
            let l = (s * vo.vol[0] as i32) >> 15;
            let r = (s * vo.vol[1] as i32) >> 15;
            mix[0] += l;
            mix[1] += r;
            if eon & (1 << v) != 0 {
                rev[0] += l;
                rev[1] += r;
            }
            if v == 1 || v == 3 {
                let base = if v == 1 { 0x800 } else { 0xC00 };
                irq |= self.write_capture(base, s);
            }
        }
        let (cl, cr) = cd.pop_front().unwrap_or((0, 0));
        irq |= self.write_capture(0, cl as i32);
        irq |= self.write_capture(0x400, cr as i32);
        self.capture = (self.capture + 1) & 0x1FF;
        if self.cnt & 1 != 0 {
            let cdl = (cl as i32 * self.regs[0xD8] as i16 as i32) >> 15;
            let cdr = (cr as i32 * self.regs[0xD9] as i16 as i32) >> 15;
            mix[0] += cdl;
            mix[1] += cdr;
            if self.cnt & 4 != 0 {
                rev[0] += cdl;
                rev[1] += cdr;
            }
        }
        self.reverb_odd = !self.reverb_odd;
        if self.reverb_odd {
            irq |= self.reverb(rev);
        }
        let mut out = [0f32; 2];
        for c in 0..2 {
            let v = ((mix[c] + self.reverb_out[c]).clamp(-32768, 32767) * self.main_vol[c] as i32)
                >> 15;
            out[c] = if self.cnt & (1 << 14) != 0 {
                v.clamp(-32768, 32767) as f32 / 32768.0
            } else {
                0.0
            };
        }
        self.samples.extend_from_slice(&out);
        irq
    }

    fn write_capture(&mut self, base: u32, v: i32) -> bool {
        let a = base + self.capture * 2;
        let b = (v.clamp(-32768, 32767) as i16).to_le_bytes();
        self.ram[a as usize..a as usize + 2].copy_from_slice(&b);
        self.touch(a, 2)
    }

    fn step_noise(&mut self) {
        let shift = (self.cnt >> 10) & 0xF;
        let step = ((self.cnt >> 8) & 3) as i32 + 4;
        self.noise_timer -= step;
        let l = self.noise_level;
        let parity = ((l >> 15) ^ (l >> 12) ^ (l >> 11) ^ (l >> 10) ^ 1) & 1;
        if self.noise_timer < 0 {
            self.noise_level = l.wrapping_mul(2) | parity;
            self.noise_timer += 0x20000 >> shift;
            if self.noise_timer < 0 {
                self.noise_timer += 0x20000 >> shift;
            }
        }
    }

    /// One sample of voice `v`, before volume, and a sound RAM address it
    /// read (for the interrupt).
    fn voice(
        &mut self,
        v: usize,
        modulate: bool,
        prev_out: i32,
        noise: bool,
    ) -> (i32, Option<u32>) {
        let mut touched = None;
        if self.voices[v].phase == Phase::Off {
            self.voices[v].out = 0;
            return (0, None);
        }
        let noise_level = self.noise_level as i16 as i32;
        let vo = &mut self.voices[v];
        let frac = (vo.counter & 0xFFF) as i32;
        let cur = vo.buf[vo.idx] as i32;
        let raw = if noise {
            noise_level
        } else {
            vo.prev as i32 + (((cur - vo.prev as i32) * frac) >> 12)
        };
        let s = (raw * vo.level) >> 15;
        vo.out = s;
        let mut step = vo.pitch.min(0x4000) as i32;
        if modulate {
            step = ((step * (prev_out.clamp(-0x8000, 0x7FFF) + 0x8000)) >> 15).min(0x3FFF);
        }
        vo.counter += step as u32;
        while vo.counter >= 0x1000 {
            vo.counter -= 0x1000;
            vo.prev = vo.buf[vo.idx];
            vo.idx += 1;
            if vo.idx == 28 {
                vo.idx = 0;
                // The block just played: follow its loop flags.
                if vo.flags & 1 != 0 {
                    self.endx |= 1 << v;
                    if vo.flags & 2 != 0 {
                        vo.addr = vo.repeat;
                    } else {
                        vo.phase = Phase::Release;
                        vo.level = 0;
                    }
                } else {
                    vo.addr = (vo.addr + 16) & (RAM as u32 - 1);
                }
                touched = Some(vo.addr);
                Self::decode(&self.ram, vo);
            }
        }
        Self::envelope(vo);
        (s, touched)
    }

    fn decode(ram: &[u8], vo: &mut Voice) {
        const POS: [i32; 5] = [0, 60, 115, 98, 122];
        const NEG: [i32; 5] = [0, 0, -52, -55, -60];
        let a = vo.addr as usize;
        let block = &ram[a..a + 16];
        let mut shift = (block[0] & 0xF) as i32;
        if shift > 12 {
            shift = 9;
        }
        let filter = ((block[0] >> 4) & 7).min(4) as usize;
        vo.flags = block[1];
        if vo.flags & 4 != 0 && !vo.repeat_written {
            vo.repeat = vo.addr;
        }
        for i in 0..28 {
            let nib = (block[2 + i / 2] >> ((i & 1) * 4)) & 0xF;
            let raw = (((nib as i16) << 12) >> shift) as i32;
            let s = (raw + ((vo.old * POS[filter] + vo.older * NEG[filter] + 32) >> 6))
                .clamp(-32768, 32767);
            vo.older = vo.old;
            vo.old = s;
            vo.buf[i] = s as i16;
        }
    }

    fn envelope(vo: &mut Voice) {
        let lo = vo.adsr & 0xFFFF;
        let hi = vo.adsr >> 16;
        let (exp, decrease, shift, step): (bool, bool, u32, i32) = match vo.phase {
            Phase::Attack => (
                lo & 0x8000 != 0,
                false,
                (lo >> 10) & 0x1F,
                7 - ((lo >> 8) & 3) as i32,
            ),
            Phase::Decay => (true, true, (lo >> 4) & 0xF, -8),
            Phase::Sustain => {
                let dec = hi & (1 << 14) != 0;
                let st = ((hi >> 6) & 3) as i32;
                (
                    hi & 0x8000 != 0,
                    dec,
                    (hi >> 8) & 0x1F,
                    if dec { -8 + st } else { 7 - st },
                )
            }
            Phase::Release => (hi & (1 << 5) != 0, true, hi & 0x1F, -8),
            Phase::Off => return,
        };
        let mut cycles = 1u32 << shift.saturating_sub(11);
        let mut add = step << 11u32.saturating_sub(shift);
        if exp && !decrease && vo.level > 0x6000 {
            cycles *= 4;
        }
        if exp && decrease {
            add = (add * vo.level) >> 15;
        }
        vo.env_counter += 1;
        if vo.env_counter < cycles {
            return;
        }
        vo.env_counter = 0;
        vo.level = (vo.level + add).clamp(0, 0x7FFF);
        let sustain = (((lo & 0xF) + 1) * 0x800) as i32;
        match vo.phase {
            Phase::Attack if vo.level >= 0x7FFF => vo.phase = Phase::Decay,
            Phase::Decay if vo.level <= sustain => vo.phase = Phase::Sustain,
            Phase::Release if vo.level == 0 => vo.phase = Phase::Off,
            _ => {}
        }
    }

    fn reverb(&mut self, input: [i32; 2]) -> bool {
        if self.cnt & (1 << 7) == 0 {
            self.reverb_out = [0; 2];
            return false;
        }
        let r = |i: usize| self.regs[0xE0 + i];
        let base = (self.regs[0xD1] as u32) * 8;
        let addr = |s: &Self, off: u32| -> usize {
            let size = (RAM as u32).saturating_sub(base).max(2);
            let a = s.reverb_addr.wrapping_sub(base).wrapping_add(off) % size;
            ((base + a) & 0x7FFFE) as usize
        };
        let rd = |s: &Self, off: u32| -> i32 {
            let a = addr(s, off);
            i16::from_le_bytes([s.ram[a], s.ram[a + 1]]) as i32
        };
        let mul = |a: i32, b: u16| (a * b as i16 as i32) >> 15;
        let sat = |v: i32| v.clamp(-32768, 32767);
        let m = |i: usize| (r(i) as u32) * 8;
        let (d_apf1, d_apf2) = (m(0), m(1));
        let (v_iir, v_wall, v_apf1, v_apf2) = (r(2), r(7), r(8), r(9));
        let v_comb = [r(3), r(4), r(5), r(6)];
        let (m_lsame, m_rsame) = (m(10), m(11));
        let m_comb = [
            [m(12), m(13)],
            [m(14), m(15)],
            [m(20), m(21)],
            [m(22), m(23)],
        ];
        let (d_lsame, d_rsame) = (m(16), m(17));
        let (m_ldiff, m_rdiff) = (m(18), m(19));
        let (d_ldiff, d_rdiff) = (m(24), m(25));
        let (m_apf1, m_apf2) = ([m(26), m(27)], [m(28), m(29)]);
        let (v_lin, v_rin) = (r(30), r(31));
        let lin = mul(sat(input[0]), v_lin);
        let rin = mul(sat(input[1]), v_rin);
        let mut writes: Vec<(u32, i32)> = Vec::with_capacity(8);
        let reflect = |s: &Self, inp: i32, m_at: u32, d_at: u32| {
            sat(mul(
                inp + mul(rd(s, d_at), v_wall) - rd(s, m_at.wrapping_sub(2)),
                v_iir,
            ) + rd(s, m_at.wrapping_sub(2)))
        };
        writes.push((m_lsame, reflect(self, lin, m_lsame, d_lsame)));
        writes.push((m_rsame, reflect(self, rin, m_rsame, d_rsame)));
        writes.push((m_ldiff, reflect(self, lin, m_ldiff, d_rdiff)));
        writes.push((m_rdiff, reflect(self, rin, m_rdiff, d_ldiff)));
        let mut out = [0i32; 2];
        for (c, o) in out.iter_mut().enumerate() {
            let mut v = 0;
            for k in 0..4 {
                v += mul(rd(self, m_comb[k][c]), v_comb[k]);
            }
            let a1 = rd(self, m_apf1[c].wrapping_sub(d_apf1));
            v = sat(v - mul(a1, v_apf1));
            writes.push((m_apf1[c], v));
            v = sat(mul(v, v_apf1) + a1);
            let a2 = rd(self, m_apf2[c].wrapping_sub(d_apf2));
            v = sat(v - mul(a2, v_apf2));
            writes.push((m_apf2[c], v));
            v = sat(mul(v, v_apf2) + a2);
            *o = v;
        }
        let mut irq = false;
        for (off, v) in writes {
            let a = addr(self, off);
            self.ram[a..a + 2].copy_from_slice(&(v as i16).to_le_bytes());
            irq |= self.touch(a as u32, 2);
        }
        self.reverb_out = [mul(out[0], self.regs[0xC2]), mul(out[1], self.regs[0xC3])];
        let next = (self.reverb_addr + 2) & 0x7FFFE;
        self.reverb_addr = next.max(base);
        irq
    }

    fn key_on(&mut self, bits: u32) {
        for v in 0..24 {
            if bits & (1 << v) != 0 {
                let vo = &mut self.voices[v];
                vo.addr = vo.start;
                vo.repeat_written = false;
                vo.phase = Phase::Attack;
                vo.level = 0;
                vo.env_counter = 0;
                vo.counter = 0;
                vo.idx = 0;
                vo.prev = 0;
                vo.old = 0;
                vo.older = 0;
                Self::decode(&self.ram, vo);
                self.endx &= !(1 << v);
            }
        }
    }

    fn key_off(&mut self, bits: u32) {
        for (v, vo) in self.voices.iter_mut().enumerate() {
            if bits & (1 << v) != 0 && vo.phase != Phase::Off {
                vo.phase = Phase::Release;
                vo.env_counter = 0;
            }
        }
    }

    fn volume(v: u16) -> i16 {
        if v & 0x8000 == 0 {
            (v << 1) as i16
        } else {
            0x7FFF
        }
    }

    pub fn read(&mut self, addr: u32) -> u16 {
        let i = ((addr - 0x1F80_1C00) / 2) as usize;
        match i {
            0..=0xBF if i & 7 == 6 => self.voices[i / 8].level as u16,
            0xCE => self.endx as u16,
            0xCF => (self.endx >> 16) as u16,
            0xD5 => self.cnt,
            0xD7 => {
                let mut s = self.cnt & 0x3F;
                if self.stat_irq {
                    s |= 1 << 6;
                }
                s |= ((self.cnt >> 5) & 1) << 7;
                if self.capture >= 0x100 {
                    s |= 1 << 11;
                }
                s
            }
            0x100.. => 0,
            _ => self.regs[i],
        }
    }

    /// Returns whether the write interrupts.
    pub fn write(&mut self, addr: u32, v: u16) -> bool {
        let i = ((addr - 0x1F80_1C00) / 2) as usize;
        if i >= 0x100 {
            return false;
        }
        self.regs[i] = v;
        if i < 0xC0 {
            let vo = &mut self.voices[i / 8];
            match i & 7 {
                0 => vo.vol[0] = Self::volume(v),
                1 => vo.vol[1] = Self::volume(v),
                2 => vo.pitch = v,
                3 => vo.start = (v as u32) * 8,
                4 => vo.adsr = (vo.adsr & 0xFFFF_0000) | v as u32,
                5 => vo.adsr = (vo.adsr & 0xFFFF) | (v as u32) << 16,
                6 => vo.level = v as i16 as i32,
                _ => {
                    vo.repeat = (v as u32) * 8;
                    vo.repeat_written = true;
                }
            }
            return false;
        }
        match i {
            0xC0 => self.main_vol[0] = Self::volume(v),
            0xC1 => self.main_vol[1] = Self::volume(v),
            0xC4 => self.key_on(v as u32),
            0xC5 => self.key_on((v as u32) << 16),
            0xC6 => self.key_off(v as u32),
            0xC7 => self.key_off((v as u32) << 16),
            0xCE | 0xCF => {}
            0xD1 => self.reverb_addr = (v as u32) * 8,
            0xD3 => self.transfer_addr = (v as u32) * 8,
            0xD4 => return self.write_ram(v),
            0xD5 => {
                self.cnt = v;
                if v & (1 << 6) == 0 {
                    self.stat_irq = false;
                }
            }
            _ => {}
        }
        false
    }

    /// The data port, and DMA: write a halfword at the transfer address.
    pub fn write_ram(&mut self, v: u16) -> bool {
        let a = self.transfer_addr as usize & (RAM - 2);
        self.ram[a..a + 2].copy_from_slice(&v.to_le_bytes());
        self.transfer_addr = (self.transfer_addr + 2) & (RAM as u32 - 1);
        self.touch(a as u32, 2)
    }

    pub fn read_ram(&mut self) -> u16 {
        let a = self.transfer_addr as usize & (RAM - 2);
        self.transfer_addr = (self.transfer_addr + 2) & (RAM as u32 - 1);
        u16::from_le_bytes([self.ram[a], self.ram[a + 1]])
    }

    pub fn take_samples(&mut self) -> Vec<f32> {
        std::mem::take(&mut self.samples)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plays_a_looping_voice() {
        let mut s = Spu::new();
        // One block at 0x1000: loop start, loop end and repeat, all samples 0x7.
        let block: Vec<u8> = [0x00, 0x07].into_iter().chain([0x77; 14]).collect();
        s.ram[0x1000..0x1010].copy_from_slice(&block);
        s.write(0x1F80_1DAA, 0xC000);
        s.write(0x1F80_1D80, 0x3FFF);
        s.write(0x1F80_1D82, 0x3FFF);
        s.write(0x1F80_1C00, 0x3FFF);
        s.write(0x1F80_1C02, 0x3FFF);
        s.write(0x1F80_1C04, 0x1000);
        s.write(0x1F80_1C06, 0x1000 / 8);
        s.write(0x1F80_1C08, 0x0000); // fastest attack
        s.write(0x1F80_1C0A, 0x0000);
        s.write(0x1F80_1D88, 1);
        let mut cd = VecDeque::new();
        s.run(CYCLES_PER_SAMPLE * 100, &mut cd);
        let out = s.take_samples();
        assert_eq!(out.len(), 200);
        assert!(out[150] > 0.1, "{}", out[150]);
        assert_eq!(s.read(0x1F80_1D9C) & 1, 1);
    }
}
