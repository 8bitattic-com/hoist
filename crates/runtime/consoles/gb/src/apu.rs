//! Audio processing unit: two square channels (one with sweep), a wave
//! channel and a noise channel, mixed to interleaved stereo `f32`.

pub const SAMPLE_RATE: u32 = 48_000;
const CPU_HZ: u32 = 4_194_304;
const FRAME_SEQ_PERIOD: u32 = 8192;

const DUTY: [[u8; 8]; 4] = [
    [0, 0, 0, 0, 0, 0, 0, 1],
    [1, 0, 0, 0, 0, 0, 0, 1],
    [1, 0, 0, 0, 0, 1, 1, 1],
    [0, 1, 1, 1, 1, 1, 1, 0],
];

/// Run a channel timer that counts down `timer` cycles, then reloads with
/// `period`, for `cycles` cycles. Returns how many times it expired and the new
/// timer, in constant time. Same result as stepping cycle by cycle.
fn advance(timer: u32, period: u32, cycles: u32) -> (u32, u32) {
    if timer > cycles {
        return (0, timer - cycles);
    }
    let rest = cycles - timer;
    let period = period.max(1);
    (1 + rest / period, period - rest % period)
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
        self.up = v & 0x08 != 0;
        self.period = v & 7;
    }
    fn reg(&self) -> u8 {
        (self.initial << 4) | ((self.up as u8) << 3) | self.period
    }
    fn trigger(&mut self) {
        self.volume = self.initial;
        self.timer = self.period;
    }
    fn clock(&mut self) {
        if self.period == 0 {
            return;
        }
        if self.timer > 0 {
            self.timer -= 1;
        }
        if self.timer == 0 {
            self.timer = self.period;
            if self.up && self.volume < 15 {
                self.volume += 1;
            } else if !self.up && self.volume > 0 {
                self.volume -= 1;
            }
        }
    }
    fn dac_on(&self) -> bool {
        self.initial != 0 || self.up
    }
}

#[derive(Default)]
struct Square {
    enabled: bool,
    duty: u8,
    length: u16,
    length_enable: bool,
    freq: u16,
    timer: u32,
    step: u8,
    env: Envelope,
    // Sweep (channel 1 only).
    sweep_period: u8,
    sweep_down: bool,
    sweep_shift: u8,
    sweep_timer: u8,
    sweep_enabled: bool,
    shadow_freq: u16,
}

impl Square {
    fn period(&self) -> u32 {
        (2048 - self.freq as u32) * 4
    }
    fn tick(&mut self, cycles: u32) {
        let (steps, timer) = advance(self.timer, self.period(), cycles);
        self.timer = timer;
        self.step = ((self.step as u32 + steps) & 7) as u8;
    }
    fn output(&self) -> Option<u8> {
        if !self.env.dac_on() {
            return None;
        }
        Some(if self.enabled {
            DUTY[self.duty as usize][self.step as usize] * self.env.volume
        } else {
            0
        })
    }
    fn clock_length(&mut self) {
        if self.length_enable && self.length > 0 {
            self.length -= 1;
            if self.length == 0 {
                self.enabled = false;
            }
        }
    }
    fn sweep_calc(&mut self) -> u16 {
        let delta = self.shadow_freq >> self.sweep_shift;
        let f = if self.sweep_down {
            self.shadow_freq.wrapping_sub(delta)
        } else {
            self.shadow_freq + delta
        };
        if f > 2047 {
            self.enabled = false;
        }
        f
    }
    fn clock_sweep(&mut self) {
        if self.sweep_timer > 0 {
            self.sweep_timer -= 1;
        }
        if self.sweep_timer == 0 {
            self.sweep_timer = if self.sweep_period == 0 {
                8
            } else {
                self.sweep_period
            };
            if self.sweep_enabled && self.sweep_period != 0 {
                let f = self.sweep_calc();
                if f <= 2047 && self.sweep_shift != 0 {
                    self.shadow_freq = f;
                    self.freq = f;
                    self.sweep_calc();
                }
            }
        }
    }
    fn trigger(&mut self, sweep: bool) {
        self.enabled = self.env.dac_on();
        if self.length == 0 {
            self.length = 64;
        }
        self.timer = self.period();
        self.env.trigger();
        if sweep {
            self.shadow_freq = self.freq;
            self.sweep_timer = if self.sweep_period == 0 {
                8
            } else {
                self.sweep_period
            };
            self.sweep_enabled = self.sweep_period != 0 || self.sweep_shift != 0;
            if self.sweep_shift != 0 {
                self.sweep_calc();
            }
        }
    }
}

#[derive(Default)]
struct Wave {
    dac: bool,
    enabled: bool,
    length: u16,
    length_enable: bool,
    volume_code: u8,
    freq: u16,
    timer: u32,
    pos: u8,
    ram: [u8; 16],
}

impl Wave {
    fn period(&self) -> u32 {
        (2048 - self.freq as u32) * 2
    }
    fn tick(&mut self, cycles: u32) {
        let (steps, timer) = advance(self.timer, self.period(), cycles);
        self.timer = timer;
        self.pos = ((self.pos as u32 + steps) & 31) as u8;
    }
    fn output(&self) -> Option<u8> {
        if !self.dac {
            return None;
        }
        if !self.enabled {
            return Some(0);
        }
        let byte = self.ram[(self.pos / 2) as usize];
        let sample = if self.pos & 1 == 0 {
            byte >> 4
        } else {
            byte & 0xF
        };
        Some(match self.volume_code {
            0 => 0,
            1 => sample,
            2 => sample >> 1,
            _ => sample >> 2,
        })
    }
    fn clock_length(&mut self) {
        if self.length_enable && self.length > 0 {
            self.length -= 1;
            if self.length == 0 {
                self.enabled = false;
            }
        }
    }
    fn trigger(&mut self) {
        self.enabled = self.dac;
        if self.length == 0 {
            self.length = 256;
        }
        self.timer = self.period() + 6;
        self.pos = 0;
    }
}

#[derive(Default)]
struct Noise {
    enabled: bool,
    length: u16,
    length_enable: bool,
    env: Envelope,
    shift: u8,
    width7: bool,
    divisor: u8,
    timer: u32,
    lfsr: u16,
}

impl Noise {
    fn period(&self) -> u32 {
        let d = if self.divisor == 0 {
            8
        } else {
            self.divisor as u32 * 16
        };
        d << self.shift
    }
    fn tick(&mut self, cycles: u32) {
        let mut c = cycles;
        while c > 0 {
            if self.timer > c {
                self.timer -= c;
                break;
            }
            c -= self.timer;
            self.timer = self.period();
            let bit = (self.lfsr ^ (self.lfsr >> 1)) & 1;
            self.lfsr = (self.lfsr >> 1) | (bit << 14);
            if self.width7 {
                self.lfsr = (self.lfsr & !0x40) | (bit << 6);
            }
        }
    }
    fn output(&self) -> Option<u8> {
        if !self.env.dac_on() {
            return None;
        }
        Some(if self.enabled && self.lfsr & 1 == 0 {
            self.env.volume
        } else {
            0
        })
    }
    fn clock_length(&mut self) {
        if self.length_enable && self.length > 0 {
            self.length -= 1;
            if self.length == 0 {
                self.enabled = false;
            }
        }
    }
    fn trigger(&mut self) {
        self.enabled = self.env.dac_on();
        if self.length == 0 {
            self.length = 64;
        }
        self.timer = self.period();
        self.env.trigger();
        self.lfsr = 0x7FFF;
    }
}

pub struct Apu {
    on: bool,
    ch1: Square,
    ch2: Square,
    ch3: Wave,
    ch4: Noise,
    nr50: u8,
    nr51: u8,
    seq_timer: u32,
    seq_step: u8,
    /// Fractional sample clock, in CPU cycles scaled by SAMPLE_RATE.
    sample_clock: u32,
    /// Accumulated mix since the last sample, per side (see [`Apu::mix`]).
    acc: [(u64, u64); 2],
    acc_n: u32,
    /// Cycles not yet processed (the APU works in steps of 4).
    carry: u32,
    /// The mix as of the last step, valid until a channel or register changes.
    mix_cache: Option<[(u64, u64); 2]>,
    hp: [f32; 2],
    /// Interleaved stereo samples produced since the frame started.
    pub samples: Vec<f32>,
}

impl Default for Apu {
    fn default() -> Self {
        Self::new()
    }
}

impl Apu {
    pub fn new() -> Self {
        let mut apu = Apu {
            on: true,
            ch1: Square::default(),
            ch2: Square::default(),
            ch3: Wave::default(),
            ch4: Noise::default(),
            nr50: 0x77,
            nr51: 0xF3,
            seq_timer: FRAME_SEQ_PERIOD,
            seq_step: 0,
            sample_clock: 0,
            acc: [(0, 0); 2],
            acc_n: 0,
            carry: 0,
            mix_cache: None,
            hp: [0.0; 2],
            samples: Vec::with_capacity(2048),
        };
        apu.ch1.env.write(0xF3);
        apu.ch1.duty = 2;
        apu.ch4.lfsr = 0x7FFF;
        apu
    }

    pub fn read(&self, addr: u16) -> u8 {
        let c1 = &self.ch1;
        let c2 = &self.ch2;
        match addr {
            0xFF10 => 0x80 | (c1.sweep_period << 4) | ((c1.sweep_down as u8) << 3) | c1.sweep_shift,
            0xFF11 => 0x3F | (c1.duty << 6),
            0xFF12 => c1.env.reg(),
            0xFF14 => 0xBF | ((c1.length_enable as u8) << 6),
            0xFF16 => 0x3F | (c2.duty << 6),
            0xFF17 => c2.env.reg(),
            0xFF19 => 0xBF | ((c2.length_enable as u8) << 6),
            0xFF1A => 0x7F | ((self.ch3.dac as u8) << 7),
            0xFF1C => 0x9F | (self.ch3.volume_code << 5),
            0xFF1E => 0xBF | ((self.ch3.length_enable as u8) << 6),
            0xFF21 => self.ch4.env.reg(),
            0xFF22 => (self.ch4.shift << 4) | ((self.ch4.width7 as u8) << 3) | self.ch4.divisor,
            0xFF23 => 0xBF | ((self.ch4.length_enable as u8) << 6),
            0xFF24 => self.nr50,
            0xFF25 => self.nr51,
            0xFF26 => {
                0x70 | ((self.on as u8) << 7)
                    | (self.ch1.enabled as u8)
                    | ((self.ch2.enabled as u8) << 1)
                    | ((self.ch3.enabled as u8) << 2)
                    | ((self.ch4.enabled as u8) << 3)
            }
            0xFF30..=0xFF3F => self.ch3.ram[(addr - 0xFF30) as usize],
            _ => 0xFF,
        }
    }

    pub fn write(&mut self, addr: u16, v: u8) {
        self.mix_cache = None;
        if (0xFF30..=0xFF3F).contains(&addr) {
            self.ch3.ram[(addr - 0xFF30) as usize] = v;
            return;
        }
        if addr == 0xFF26 {
            let on = v & 0x80 != 0;
            if !on && self.on {
                let ram = self.ch3.ram;
                *self = Apu {
                    on: false,
                    samples: std::mem::take(&mut self.samples),
                    ..Apu::new()
                };
                self.ch1 = Square::default();
                self.ch3.ram = ram;
                self.nr50 = 0;
                self.nr51 = 0;
            } else if on && !self.on {
                self.on = true;
                self.seq_step = 0;
            }
            return;
        }
        if !self.on {
            return;
        }
        match addr {
            0xFF10 => {
                self.ch1.sweep_period = (v >> 4) & 7;
                self.ch1.sweep_down = v & 0x08 != 0;
                self.ch1.sweep_shift = v & 7;
            }
            0xFF11 => {
                self.ch1.duty = v >> 6;
                self.ch1.length = 64 - (v & 0x3F) as u16;
            }
            0xFF12 => {
                self.ch1.env.write(v);
                if !self.ch1.env.dac_on() {
                    self.ch1.enabled = false;
                }
            }
            0xFF13 => self.ch1.freq = (self.ch1.freq & 0x700) | v as u16,
            0xFF14 => {
                self.ch1.freq = (self.ch1.freq & 0xFF) | (((v & 7) as u16) << 8);
                self.ch1.length_enable = v & 0x40 != 0;
                if v & 0x80 != 0 {
                    self.ch1.trigger(true);
                }
            }
            0xFF16 => {
                self.ch2.duty = v >> 6;
                self.ch2.length = 64 - (v & 0x3F) as u16;
            }
            0xFF17 => {
                self.ch2.env.write(v);
                if !self.ch2.env.dac_on() {
                    self.ch2.enabled = false;
                }
            }
            0xFF18 => self.ch2.freq = (self.ch2.freq & 0x700) | v as u16,
            0xFF19 => {
                self.ch2.freq = (self.ch2.freq & 0xFF) | (((v & 7) as u16) << 8);
                self.ch2.length_enable = v & 0x40 != 0;
                if v & 0x80 != 0 {
                    self.ch2.trigger(false);
                }
            }
            0xFF1A => {
                self.ch3.dac = v & 0x80 != 0;
                if !self.ch3.dac {
                    self.ch3.enabled = false;
                }
            }
            0xFF1B => self.ch3.length = 256 - v as u16,
            0xFF1C => self.ch3.volume_code = (v >> 5) & 3,
            0xFF1D => self.ch3.freq = (self.ch3.freq & 0x700) | v as u16,
            0xFF1E => {
                self.ch3.freq = (self.ch3.freq & 0xFF) | (((v & 7) as u16) << 8);
                self.ch3.length_enable = v & 0x40 != 0;
                if v & 0x80 != 0 {
                    self.ch3.trigger();
                }
            }
            0xFF20 => self.ch4.length = 64 - (v & 0x3F) as u16,
            0xFF21 => {
                self.ch4.env.write(v);
                if !self.ch4.env.dac_on() {
                    self.ch4.enabled = false;
                }
            }
            0xFF22 => {
                self.ch4.shift = v >> 4;
                self.ch4.width7 = v & 0x08 != 0;
                self.ch4.divisor = v & 7;
            }
            0xFF23 => {
                self.ch4.length_enable = v & 0x40 != 0;
                if v & 0x80 != 0 {
                    self.ch4.trigger();
                }
            }
            0xFF24 => self.nr50 = v,
            0xFF25 => self.nr51 = v,
            _ => {}
        }
    }

    fn clock_sequencer(&mut self) {
        let s = self.seq_step;
        if s.is_multiple_of(2) {
            self.ch1.clock_length();
            self.ch2.clock_length();
            self.ch3.clock_length();
            self.ch4.clock_length();
        }
        if s == 2 || s == 6 {
            self.ch1.clock_sweep();
        }
        if s == 7 {
            self.ch1.env.clock();
            self.ch2.env.clock();
            self.ch4.env.clock();
        }
        self.seq_step = (s + 1) & 7;
    }

    /// The current mix, per side, as `(sum of digital outputs, number of DACs on)`
    /// already multiplied by the master volume (1..=8). Integer, so
    /// accumulating it is exact in any grouping.
    fn mix(&self) -> [(u64, u64); 2] {
        if !self.on {
            return [(0, 0); 2];
        }
        let outs = [
            self.ch1.output(),
            self.ch2.output(),
            self.ch3.output(),
            self.ch4.output(),
        ];
        let mut lr = [(0u64, 0u64); 2];
        for (i, o) in outs.iter().enumerate() {
            let Some(d) = o else { continue };
            if self.nr51 & (1 << (i + 4)) != 0 {
                lr[0].0 += *d as u64;
                lr[0].1 += 1;
            }
            if self.nr51 & (1 << i) != 0 {
                lr[1].0 += *d as u64;
                lr[1].1 += 1;
            }
        }
        let vol = [
            ((self.nr50 >> 4) & 7) as u64 + 1,
            (self.nr50 & 7) as u64 + 1,
        ];
        [
            (lr[0].0 * vol[0], lr[0].1 * vol[0]),
            (lr[1].0 * vol[1], lr[1].1 * vol[1]),
        ]
    }

    /// How many 4-cycle steps can pass before any channel's output, the frame
    /// sequencer or the sample clock changes something.
    fn quiet_steps(&self) -> u32 {
        // Steps j = 1, 2, ... keep `timer > 4j` while j <= (timer - 1) / 4.
        let until = |timer: u32| timer.saturating_sub(1) / 4;
        let mut n = (CPU_HZ - 1 - self.sample_clock) / (4 * SAMPLE_RATE);
        if !self.on {
            return n;
        }
        n = n.min(until(self.seq_timer));
        let c1 = &self.ch1;
        if c1.enabled && c1.env.dac_on() && c1.env.volume > 0 {
            n = n.min(until(c1.timer));
        }
        let c2 = &self.ch2;
        if c2.enabled && c2.env.dac_on() && c2.env.volume > 0 {
            n = n.min(until(c2.timer));
        }
        let c3 = &self.ch3;
        if c3.enabled && c3.dac && c3.volume_code != 0 {
            n = n.min(until(c3.timer));
        }
        let c4 = &self.ch4;
        if c4.enabled && c4.env.dac_on() && c4.env.volume > 0 {
            n = n.min(until(c4.timer));
        }
        n
    }

    /// Advance by `cycles` T-cycles (at normal speed).
    ///
    /// The APU works in steps of 4 cycles and any remainder carries over, so
    /// `step(a); step(b)` is identical to `step(a + b)`. Compiled code relies
    /// on that to catch the hardware up lazily. Runs of steps where nothing
    /// audible changes are processed in one go.
    pub fn step(&mut self, cycles: u32) {
        self.carry += cycles;
        let mut steps = self.carry / 4;
        self.carry %= 4;
        while steps > 0 {
            let quiet = self.quiet_steps().min(steps);
            let n = if quiet > 0 { quiet } else { 1 };
            steps -= n;
            let c = 4 * n;
            if self.on {
                self.ch1.tick(c);
                self.ch2.tick(c);
                self.ch3.tick(c);
                // A disabled noise channel's LFSR and timer are reset by the
                // next trigger, so they need not run until then.
                if self.ch4.enabled {
                    self.ch4.tick(c);
                }
                if quiet > 0 {
                    self.seq_timer -= c;
                } else if self.seq_timer <= c {
                    self.seq_timer += FRAME_SEQ_PERIOD - c;
                    self.clock_sequencer();
                } else {
                    self.seq_timer -= c;
                }
            }
            // Quiet steps change nothing audible, so the last mix still holds.
            let m = match self.mix_cache {
                Some(m) if quiet > 0 => m,
                _ => {
                    let m = self.mix();
                    self.mix_cache = Some(m);
                    m
                }
            };
            for (acc, (sum, dacs)) in self.acc.iter_mut().zip(m) {
                acc.0 += sum * n as u64;
                acc.1 += dacs * n as u64;
            }
            self.acc_n += n;
            self.sample_clock += c * SAMPLE_RATE;
            if self.sample_clock >= CPU_HZ {
                self.sample_clock -= CPU_HZ;
                for (i, acc) in self.acc.iter_mut().enumerate() {
                    // Digital 0..=15 maps to analog -1..=1 per DAC; master volume is n/8; four channels.
                    let s = (acc.0 as f32 / 7.5 - acc.1 as f32) / 32.0 / self.acc_n as f32;
                    *acc = (0, 0);
                    // DC-blocking high-pass, like the capacitor on real hardware.
                    let out = s - self.hp[i];
                    self.hp[i] = s - out * 0.996;
                    self.samples.push(out);
                }
                self.acc_n = 0;
            }
        }
    }
}
