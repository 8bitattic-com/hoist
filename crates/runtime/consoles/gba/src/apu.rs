//! Sound: the Game Boy's four channels (two squares, one with sweep, a wave
//! and a noise), two channels fed samples through FIFOs by DMA, and the
//! mixer. The output is interleaved stereo `f32`.
//!
//! Simplification: the mixer's result is given as it changes. The console
//! puts it out as pulses at a rate of its own (32 to 262 kHz) with 6 to 9
//! bits each.

use crate::machine::CPU_HZ;
use std::sync::LazyLock;

pub const SAMPLE_RATE: u32 = 48_000;
/// Cycles between steps of the sequencer that clocks lengths, envelopes and
/// the sweep: 512 a second.
const SEQUENCER: u32 = CPU_HZ / 512;

const DUTY: [u8; 4] = [0b1000_0000, 0b1000_0001, 0b1110_0001, 0b0111_1110];

/// Run a channel's timer, which counts down `timer` cycles and then starts
/// again from `period`, for `cycles`. Returns how often it ran out and the
/// new timer.
fn advance(timer: u32, period: u32, cycles: u32) -> (u32, u32) {
    if timer > cycles {
        return (0, timer - cycles);
    }
    let rest = cycles - timer;
    (1 + rest / period, period - rest % period)
}

/// A channel's length counter, which switches the channel off when it runs out.
#[derive(Default, Clone, Copy)]
struct Length {
    counter: u16,
    enabled: bool,
}

impl Length {
    /// Clock it; returns false when it switches the channel off.
    fn clock(&mut self) -> bool {
        if self.enabled && self.counter > 0 {
            self.counter -= 1;
            return self.counter != 0;
        }
        true
    }

    /// The channel's trigger register is written: `enable` the counter, and
    /// `trigger` the channel. When the sequencer's next step won't clock
    /// lengths, enabling the counter clocks it at once, and a trigger that
    /// reloads it loads one less. Returns false if that switches the channel off.
    fn write(&mut self, enable: bool, trigger: bool, max: u16, clocks_next: bool) -> bool {
        let extra = enable && !clocks_next;
        let mut on = true;
        if extra && !self.enabled && self.counter > 0 {
            self.counter -= 1;
            on = self.counter != 0;
        }
        self.enabled = enable;
        if trigger && self.counter == 0 {
            self.counter = if extra { max - 1 } else { max };
            on = true;
        }
        on
    }
}

#[derive(Default)]
struct Envelope {
    initial: u8,
    up: bool,
    period: u8,
    volume: u8,
    timer: u8,
}

impl Envelope {
    fn write(&mut self, v: u8) {
        self.initial = v >> 4;
        self.up = v & 8 != 0;
        self.period = v & 7;
    }

    fn reg(&self) -> u8 {
        self.initial << 4 | (self.up as u8) << 3 | self.period
    }

    fn trigger(&mut self) {
        self.volume = self.initial;
        self.timer = self.period;
    }

    fn clock(&mut self) {
        if self.period == 0 {
            return;
        }
        self.timer = self.timer.saturating_sub(1);
        if self.timer == 0 {
            self.timer = self.period;
            if self.up && self.volume < 15 {
                self.volume += 1;
            } else if !self.up && self.volume > 0 {
                self.volume -= 1;
            }
        }
    }

    /// With a volume of 0 that never rises, the channel is off.
    fn on(&self) -> bool {
        self.initial != 0 || self.up
    }
}

#[derive(Default)]
struct Square {
    on: bool,
    duty: u8,
    length: Length,
    freq: u16,
    timer: u32,
    step: u8,
    env: Envelope,
    sweep: Sweep,
}

/// Channel 1's frequency sweep.
#[derive(Default)]
struct Sweep {
    reg: u8,
    timer: u8,
    on: bool,
    freq: u16,
    /// It has gone down since the trigger: turning it up now switches the
    /// channel off.
    went_down: bool,
}

impl Sweep {
    fn period(&self) -> u8 {
        match self.reg >> 4 & 7 {
            0 => 8,
            p => p,
        }
    }
}

impl Square {
    fn period(&self) -> u32 {
        (2048 - self.freq as u32) * 16
    }

    fn tick(&mut self, cycles: u32) {
        let (steps, timer) = advance(self.timer, self.period(), cycles);
        self.timer = timer;
        self.step = (self.step as u32 + steps) as u8 & 7;
    }

    /// Its level, -8 to 8 times the volume.
    fn output(&self) -> i32 {
        if !self.on {
            return 0;
        }
        let high = DUTY[self.duty as usize] >> self.step & 1 != 0;
        self.env.volume as i32 * if high { 8 } else { -8 }
    }

    /// The sweep's next frequency; too high a one switches the channel off.
    fn next_freq(&mut self) -> u16 {
        let s = &mut self.sweep;
        let delta = s.freq >> (s.reg & 7);
        let f = if s.reg & 8 != 0 {
            s.went_down = true;
            s.freq - delta
        } else {
            s.freq + delta
        };
        if f > 2047 {
            self.on = false;
        }
        f
    }

    fn clock_sweep(&mut self) {
        self.sweep.timer = self.sweep.timer.saturating_sub(1);
        if self.sweep.timer > 0 {
            return;
        }
        self.sweep.timer = self.sweep.period();
        if self.sweep.on && self.sweep.reg & 0x70 != 0 {
            let f = self.next_freq();
            if f <= 2047 && self.sweep.reg & 7 != 0 {
                self.sweep.freq = f;
                self.freq = f;
                self.next_freq();
            }
        }
    }

    fn write_sweep(&mut self, v: u8) {
        self.sweep.reg = v & 0x7F;
        if v & 8 == 0 && self.sweep.went_down {
            self.on = false;
        }
    }

    fn write_duty(&mut self, v: u8) {
        self.duty = v >> 6;
        self.length.counter = 64 - (v & 0x3F) as u16;
    }

    fn write_envelope(&mut self, v: u8) {
        self.env.write(v);
        self.on &= self.env.on();
    }

    fn write_trigger(&mut self, v: u8, clocks_next: bool) {
        self.freq = self.freq & 0xFF | ((v & 7) as u16) << 8;
        let trigger = v & 0x80 != 0;
        self.on &= self.length.write(v & 0x40 != 0, trigger, 64, clocks_next);
        if !trigger {
            return;
        }
        self.on = self.env.on();
        self.timer = self.period();
        self.env.trigger();
        self.sweep.freq = self.freq;
        self.sweep.went_down = false;
        self.sweep.timer = self.sweep.period();
        self.sweep.on = self.sweep.reg & 0x77 != 0;
        if self.sweep.reg & 7 != 0 {
            self.next_freq();
        }
    }
}

#[derive(Default)]
struct Wave {
    /// Bit 5: play both banks as one; bit 6: the bank it plays; bit 7: on.
    select: u8,
    on: bool,
    length: Length,
    /// Bits 5 and 6: the volume; bit 7: three quarters, whatever they say.
    volume: u8,
    freq: u16,
    timer: u32,
    /// The digit it plays, 0 to 63 with both banks, and the digit there.
    pos: u8,
    digit: u8,
    ram: [[u8; 16]; 2],
}

impl Wave {
    fn period(&self) -> u32 {
        (2048 - self.freq as u32) * 8
    }

    fn bank(&self) -> usize {
        (self.select >> 6 & 1) as usize
    }

    fn tick(&mut self, cycles: u32) {
        let (steps, timer) = advance(self.timer, self.period(), cycles);
        self.timer = timer;
        if steps == 0 {
            return;
        }
        let digits = if self.select & 0x20 != 0 { 64 } else { 32 };
        self.pos = ((self.pos as u32 + steps) % digits) as u8;
        let bank = self.bank() ^ (self.pos >> 5) as usize;
        let byte = self.ram[bank][(self.pos >> 1 & 15) as usize];
        self.digit = if self.pos & 1 == 0 {
            byte >> 4
        } else {
            byte & 15
        };
    }

    fn output(&self) -> i32 {
        if !self.on {
            return 0;
        }
        let quarters = match self.volume {
            v if v & 0x80 != 0 => 3,
            v => [0, 4, 2, 1][(v >> 5 & 3) as usize],
        };
        (self.digit as i32 * 2 - 15) * 8 * quarters / 4
    }

    fn write_trigger(&mut self, v: u8, clocks_next: bool) {
        self.freq = self.freq & 0xFF | ((v & 7) as u16) << 8;
        let trigger = v & 0x80 != 0;
        self.on &= self.length.write(v & 0x40 != 0, trigger, 256, clocks_next);
        if trigger {
            self.on = self.select & 0x80 != 0;
            self.timer = self.period();
            self.pos = 0;
        }
    }
}

#[derive(Default)]
struct Noise {
    on: bool,
    length: Length,
    env: Envelope,
    /// The divider (bits 0-2), a short sequence (3), and a shift (4-7).
    reg: u8,
    timer: u32,
    lfsr: u16,
}

impl Noise {
    fn period(&self) -> u32 {
        let d = match self.reg as u32 & 7 {
            0 => 32,
            d => d * 64,
        };
        d << (self.reg >> 4)
    }

    fn tick(&mut self, cycles: u32) {
        // The highest shifts never clock it.
        if self.reg >> 4 >= 14 {
            return;
        }
        let (steps, timer) = advance(self.timer, self.period(), cycles);
        self.timer = timer;
        for _ in 0..steps {
            let bit = (self.lfsr ^ self.lfsr >> 1) & 1;
            self.lfsr = self.lfsr >> 1 | bit << 14;
            if self.reg & 8 != 0 {
                self.lfsr = self.lfsr & !0x40 | bit << 6;
            }
        }
    }

    fn output(&self) -> i32 {
        if !self.on {
            return 0;
        }
        self.env.volume as i32 * if self.lfsr & 1 == 0 { 8 } else { -8 }
    }

    fn write_trigger(&mut self, v: u8, clocks_next: bool) {
        let trigger = v & 0x80 != 0;
        self.on &= self.length.write(v & 0x40 != 0, trigger, 64, clocks_next);
        if trigger {
            self.on = self.env.on();
            self.timer = self.period();
            self.env.trigger();
            self.lfsr = 0x7FFF;
        }
    }
}

/// Samples waiting to be played: 32 bytes.
#[derive(Default)]
struct Fifo {
    data: [i8; 32],
    head: usize,
    len: usize,
    sample: i8,
}

impl Fifo {
    fn push(&mut self, bytes: &[u8]) {
        for &b in bytes {
            if self.len < self.data.len() {
                self.data[(self.head + self.len) % 32] = b as i8;
                self.len += 1;
            }
        }
    }

    /// Its timer overflowed: the next sample plays. Returns whether there
    /// is now room for a DMA's four words.
    fn pop(&mut self) -> bool {
        if self.len > 0 {
            self.sample = self.data[self.head];
            self.head = (self.head + 1) % 32;
            self.len -= 1;
        }
        self.len <= 16
    }

    fn clear(&mut self) {
        self.len = 0;
    }
}

/// Output samples a step in the level spreads over.
const TAPS: usize = 32;
/// Positions within a sample that steps are placed at.
const PHASES: usize = 64;

/// `KERNEL[p][j]`: how much of a step at position `p / PHASES` through the
/// current sample lands in the `j`th sample after it. Each row is a
/// band-limited step (a Blackman-windowed sinc cut off at 0.4 of the sample
/// rate), sample by sample, so it sums to 1. Output is delayed by `TAPS / 2`.
static KERNEL: LazyLock<[[f32; TAPS]; PHASES]> = LazyLock::new(|| {
    use std::f64::consts::PI;
    const CUTOFF: f64 = 0.4;
    const SUB: usize = 16;
    let half = TAPS as f64 / 2.0;
    let impulse = |t: f64| {
        if t.abs() >= half {
            return 0.0;
        }
        let x = 2.0 * CUTOFF * t;
        let sinc = if x == 0.0 {
            1.0
        } else {
            (PI * x).sin() / (PI * x)
        };
        let w = (t + half) / TAPS as f64;
        let window = 0.42 - 0.5 * (2.0 * PI * w).cos() + 0.08 * (4.0 * PI * w).cos();
        sinc * window
    };
    let mut k = [[0f32; TAPS]; PHASES];
    for (p, row) in k.iter_mut().enumerate() {
        let at = p as f64 / PHASES as f64;
        let v: [f64; TAPS] = std::array::from_fn(|j| {
            let start = j as f64 - half - at;
            (0..SUB)
                .map(|s| impulse(start + (s as f64 + 0.5) / SUB as f64))
                .sum()
        });
        let sum: f64 = v.iter().sum();
        for (r, v) in row.iter_mut().zip(v) {
            *r = (v / sum) as f32;
        }
    }
    k
});

/// Turns the mixer's level, which changes in steps, into samples without
/// aliasing: each step is added as a band-limited edge.
#[derive(Default)]
struct Output {
    /// Position within the current sample, in cycles times [`SAMPLE_RATE`].
    clock: u64,
    level: [i32; 2],
    /// Changes still to be added to the coming samples, from `head` on.
    deltas: [[f32; 2]; TAPS],
    head: usize,
    sum: [f32; 2],
    /// What the capacitors before the speaker hold back.
    held: [f32; 2],
}

impl Output {
    fn set_level(&mut self, level: [i32; 2]) {
        if level == self.level {
            return;
        }
        let phase = (self.clock * PHASES as u64 / CPU_HZ as u64) as usize;
        let delta = [0, 1].map(|i| (level[i] - self.level[i]) as f32 / 512.0);
        self.level = level;
        for (j, k) in KERNEL[phase].iter().enumerate() {
            let d = &mut self.deltas[(self.head + j) % TAPS];
            d[0] += delta[0] * k;
            d[1] += delta[1] * k;
        }
    }

    fn advance(&mut self, cycles: u32, samples: &mut Vec<f32>) {
        self.clock += cycles as u64 * SAMPLE_RATE as u64;
        while self.clock >= CPU_HZ as u64 {
            self.clock -= CPU_HZ as u64;
            let d = std::mem::take(&mut self.deltas[self.head]);
            self.head = (self.head + 1) % TAPS;
            for (i, d) in d.into_iter().enumerate() {
                self.sum[i] += d;
                let out = self.sum[i] - self.held[i];
                self.held[i] = self.sum[i] - out * 0.996;
                samples.push(out.clamp(-1.0, 1.0));
            }
        }
    }
}

pub struct Apu {
    now: u64,
    on: bool,
    ch1: Square,
    ch2: Square,
    ch3: Wave,
    ch4: Noise,
    fifo: [Fifo; 2],
    /// The mixer's registers, `SOUNDCNT_L` and `SOUNDCNT_H`.
    mix_l: u16,
    mix_h: u16,
    bias: u16,
    /// Cycles until the sequencer's next step, and which it is.
    seq_timer: u32,
    seq_step: u8,
    out: Output,
    /// Samples since they were last taken.
    pub samples: Vec<f32>,
}

impl Default for Apu {
    fn default() -> Self {
        Apu {
            now: 0,
            on: false,
            ch1: Square::default(),
            ch2: Square::default(),
            ch3: Wave::default(),
            ch4: Noise::default(),
            fifo: Default::default(),
            mix_l: 0,
            mix_h: 0,
            bias: 0x200,
            seq_timer: SEQUENCER,
            seq_step: 0,
            out: Output::default(),
            samples: Vec::with_capacity(2048),
        }
    }
}

impl Apu {
    /// Which timers feed a FIFO, a bit each.
    pub fn timers(&self) -> u8 {
        if self.on {
            [10, 14]
                .iter()
                .fold(0, |t, s| t | 1 << (self.mix_h >> s & 1))
        } else {
            0
        }
    }

    /// Timer `t` overflowed at `now`. Returns which FIFOs want more, a bit each.
    pub fn timer(&mut self, t: usize, now: u64) -> u8 {
        if !self.on {
            return 0;
        }
        self.run(now);
        let mut want = 0;
        for (i, f) in self.fifo.iter_mut().enumerate() {
            if (self.mix_h >> (10 + 4 * i) & 1) as usize == t {
                want |= (f.pop() as u8) << i;
            }
        }
        self.out.set_level(self.mix());
        want
    }

    /// Play up to `now`.
    pub fn run(&mut self, now: u64) {
        while self.now < now {
            let mut n = (now - self.now).min(self.seq_timer as u64) as u32;
            // Stop wherever a channel that can be heard changes.
            if self.ch1.on && self.ch1.env.volume > 0 {
                n = n.min(self.ch1.timer);
            }
            if self.ch2.on && self.ch2.env.volume > 0 {
                n = n.min(self.ch2.timer);
            }
            if self.ch3.on && self.ch3.volume != 0 {
                n = n.min(self.ch3.timer);
            }
            if self.ch4.on && self.ch4.env.volume > 0 && self.ch4.reg >> 4 < 14 {
                n = n.min(self.ch4.timer);
            }
            // A timer just started from a frequency not yet reached is never 0.
            let n = n.max(1);
            self.now += n as u64;
            self.out.advance(n, &mut self.samples);
            if self.ch1.on {
                self.ch1.tick(n);
            }
            if self.ch2.on {
                self.ch2.tick(n);
            }
            if self.ch3.on {
                self.ch3.tick(n);
            }
            if self.ch4.on {
                self.ch4.tick(n);
            }
            self.seq_timer -= n;
            if self.seq_timer == 0 {
                self.seq_timer = SEQUENCER;
                self.sequence();
            }
            if self.on {
                self.out.set_level(self.mix());
            }
        }
    }

    fn sequence(&mut self) {
        if !self.on {
            return;
        }
        let s = self.seq_step;
        self.seq_step = (s + 1) & 7;
        if s & 1 == 0 {
            self.ch1.on &= self.ch1.length.clock();
            self.ch2.on &= self.ch2.length.clock();
            self.ch3.on &= self.ch3.length.clock();
            self.ch4.on &= self.ch4.length.clock();
        }
        if s & 3 == 2 {
            self.ch1.clock_sweep();
        }
        if s == 7 {
            self.ch1.env.clock();
            self.ch2.env.clock();
            self.ch4.env.clock();
        }
    }

    /// The mixer's level per side, left first, -512 to 511.
    fn mix(&self) -> [i32; 2] {
        if !self.on {
            return [0; 2];
        }
        let old = [
            self.ch1.output(),
            self.ch2.output(),
            self.ch3.output(),
            self.ch4.output(),
        ];
        let bias = (self.bias & 0x3FE) as i32;
        [1, 0].map(|side| {
            let enable = self.mix_l >> (8 + 4 * side);
            let volume = (self.mix_l >> (4 * side) & 7) as i32 + 1;
            let mut v: i32 = (0..4)
                .filter(|i| enable >> i & 1 != 0)
                .map(|i| old[i])
                .sum();
            // A quarter, half or all of it; nothing with the last value.
            v = match self.mix_h & 3 {
                3 => 0,
                n => (v * volume) >> (5 - n),
            };
            for (i, f) in self.fifo.iter().enumerate() {
                if self.mix_h >> (8 + 4 * i + side) & 1 != 0 {
                    let full = self.mix_h >> (2 + i) & 1;
                    v += (f.sample as i32 * 4) >> (1 - full);
                }
            }
            (v + bias).clamp(0, 0x3FF) - bias
        })
    }

    fn power_off(&mut self) {
        self.on = false;
        self.ch1 = Square::default();
        self.ch2 = Square::default();
        self.ch3 = Wave {
            ram: self.ch3.ram,
            ..Wave::default()
        };
        self.ch4 = Noise::default();
        self.mix_l = 0;
        self.out.set_level([0; 2]);
    }

    /// Write `v` to FIFO `i`.
    pub fn write_fifo(&mut self, i: usize, bytes: &[u8]) {
        self.fifo[i].push(bytes);
    }

    /// Write the byte `v` to the register at `addr` (0x60 to 0x9F).
    pub fn write(&mut self, addr: u32, v: u8, now: u64) {
        self.run(now);
        match addr {
            0x82 => self.mix_h = self.mix_h & 0xFF00 | (v & 0x0F) as u16,
            0x83 => {
                self.mix_h = self.mix_h & 0xFF | ((v & 0x77) as u16) << 8;
                for (i, f) in self.fifo.iter_mut().enumerate() {
                    if v >> (3 + 4 * i) & 1 != 0 {
                        f.clear();
                    }
                }
            }
            0x84 => {
                let on = v & 0x80 != 0;
                if self.on && !on {
                    self.power_off();
                } else if on && !self.on {
                    self.on = true;
                    self.seq_step = 0;
                }
            }
            0x88 => self.bias = self.bias & 0xFF00 | (v & 0xFE) as u16,
            0x89 => self.bias = self.bias & 0xFF | ((v & 0xC3) as u16) << 8,
            // The bank the channel doesn't play.
            0x90..=0x9F => self.ch3.ram[self.ch3.bank() ^ 1][(addr & 15) as usize] = v,
            _ if self.on => self.write_channel(addr, v),
            _ => {}
        }
        if self.on {
            self.out.set_level(self.mix());
        }
    }

    fn write_channel(&mut self, addr: u32, v: u8) {
        let clocks_next = self.seq_step & 1 == 0;
        match addr {
            0x60 => self.ch1.write_sweep(v),
            0x62 => self.ch1.write_duty(v),
            0x63 => self.ch1.write_envelope(v),
            0x64 => self.ch1.freq = self.ch1.freq & 0x700 | v as u16,
            0x65 => self.ch1.write_trigger(v, clocks_next),
            0x68 => self.ch2.write_duty(v),
            0x69 => self.ch2.write_envelope(v),
            0x6C => self.ch2.freq = self.ch2.freq & 0x700 | v as u16,
            0x6D => self.ch2.write_trigger(v, clocks_next),
            0x70 => {
                self.ch3.select = v & 0xE0;
                self.ch3.on &= v & 0x80 != 0;
            }
            0x72 => self.ch3.length.counter = 256 - v as u16,
            0x73 => self.ch3.volume = v & 0xE0,
            0x74 => self.ch3.freq = self.ch3.freq & 0x700 | v as u16,
            0x75 => self.ch3.write_trigger(v, clocks_next),
            0x78 => self.ch4.length.counter = 64 - (v & 0x3F) as u16,
            0x79 => {
                self.ch4.env.write(v);
                self.ch4.on &= self.ch4.env.on();
            }
            0x7C => self.ch4.reg = v,
            0x7D => self.ch4.write_trigger(v, clocks_next),
            0x80 => self.mix_l = self.mix_l & 0xFF00 | (v & 0x77) as u16,
            0x81 => self.mix_l = self.mix_l & 0xFF | (v as u16) << 8,
            _ => {}
        }
    }

    /// Read the halfword at `addr` (0x60 to 0x9F); `None` where there is no
    /// register.
    pub fn read(&mut self, addr: u32, now: u64) -> Option<u16> {
        self.run(now);
        let duty = |c: &Square| (c.duty as u16) << 6 | (c.env.reg() as u16) << 8;
        let length = |l: &Length| (l.enabled as u16) << 14;
        Some(match addr {
            0x60 => self.ch1.sweep.reg as u16,
            0x62 => duty(&self.ch1),
            0x64 => length(&self.ch1.length),
            0x68 => duty(&self.ch2),
            0x6C => length(&self.ch2.length),
            0x70 => self.ch3.select as u16,
            0x72 => (self.ch3.volume as u16) << 8,
            0x74 => length(&self.ch3.length),
            0x78 => (self.ch4.env.reg() as u16) << 8,
            0x7C => self.ch4.reg as u16 | length(&self.ch4.length),
            0x80 => self.mix_l,
            0x82 => self.mix_h,
            0x84 => {
                (self.on as u16) << 7
                    | self.ch1.on as u16
                    | (self.ch2.on as u16) << 1
                    | (self.ch3.on as u16) << 2
                    | (self.ch4.on as u16) << 3
            }
            0x88 => self.bias,
            0x66 | 0x6A | 0x6E | 0x76 | 0x7A | 0x7E | 0x86 | 0x8A => 0,
            0x90..=0x9F => {
                let bank = &self.ch3.ram[self.ch3.bank() ^ 1];
                let i = (addr & 14) as usize;
                u16::from_le_bytes([bank[i], bank[i + 1]])
            }
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How often the left side rises through 0 in `x`.
    fn rises(x: &[f32]) -> usize {
        let left: Vec<f32> = x.iter().step_by(2).copied().collect();
        left.windows(2)
            .filter(|w| w[0] <= 0.0 && w[1] > 0.0)
            .count()
    }

    fn apu() -> Apu {
        let mut a = Apu::default();
        a.write(0x84, 0x80, 0);
        a.write(0x80, 0x77, 0);
        a.write(0x81, 0xFF, 0);
        a.write(0x82, 0x0E, 0);
        a
    }

    #[test]
    fn squares_play_at_their_frequency() {
        let mut a = apu();
        a.write(0x68, 0x80, 0);
        a.write(0x69, 0xF0, 0);
        // 131072 / (2048 - 1748) = 437 Hz.
        a.write(0x6C, (1748 & 0xFF) as u8, 0);
        a.write(0x6D, 0x80 | (1748 >> 8) as u8, 0);
        a.run(CPU_HZ as u64);
        assert_eq!(a.samples.len(), 2 * SAMPLE_RATE as usize);
        // From a tenth of a second on, when the level has settled.
        let rises = rises(&a.samples[SAMPLE_RATE as usize / 5..]);
        assert!((392..=394).contains(&rises), "{rises} rises");
        assert_eq!(a.read(0x84, CPU_HZ as u64), Some(0x82));
    }

    #[test]
    fn fifos_play_and_ask_for_more() {
        let mut a = apu();
        a.write(0x83, 0x03, 0);
        a.write_fifo(0, &[0x40; 20]);
        // Timer 0 feeds both, and the second has nothing.
        assert_eq!(a.timers(), 1);
        for t in 1..=3u64 {
            assert_eq!(a.timer(0, t * 1000), 0b10);
        }
        assert_eq!(a.timer(0, 4000), 0b11);
        assert_eq!(a.mix(), [0x100, 0x100]);
        assert_eq!(a.timer(1, 5000), 0);
    }

    #[test]
    fn the_loudest_sound_stays_in_range() {
        let mut a = apu();
        a.write(0x82, 0x0C, 0);
        a.write(0x83, 0x33, 0);
        for t in 1..400u64 {
            // Both at full volume, from one end to the other.
            let v = if t / 40 % 2 == 0 { 0x7F } else { 0x80 };
            (0..2).for_each(|i| a.write_fifo(i, &[v; 4]));
            a.timer(0, t * 1000);
        }
        let peak = a.samples.iter().fold(0f32, |p, s| p.max(s.abs()));
        assert_eq!(peak, 1.0);
    }
}
