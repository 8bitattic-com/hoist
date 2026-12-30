//! The YM2612, the FM synthesizer: six channels of four sine-wave operators,
//! the last of which can play samples instead, two timers and a slow
//! oscillator.
//!
//! It makes one sample every 144 cycles of the 68000's clock
//! ([`SAMPLE`]), and what is written to it counts from the next sample on.
//! The model works a sample at a time with the chip's own tables and widths,
//! rather than cycle by cycle. The operators' order within a sample shows in
//! which hear another's previous output.
//!
//! The digital-to-analog converter is the later chips' (the YM3438's), which
//! has 9 bits too but not the YM2612's jump around zero.

/// Master clocks per sample.
pub const SAMPLE: u64 = 144 * 7;
/// Master clocks a write keeps the chip busy.
const BUSY: u64 = 32 * 6 * 7;

/// The quietest an envelope gets.
const SILENT: u16 = 0x3FF;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Phase {
    Attack,
    Decay,
    Sustain,
    #[default]
    Release,
}

#[derive(Clone, Copy, Default)]
struct Operator {
    // Registers.
    detune: u8,
    multiple: u8,
    total: u16,
    key_scale: u8,
    attack: u8,
    decay: u8,
    sustain: u8,
    release: u8,
    /// Where the decay ends.
    level: u16,
    tremolo: bool,
    ssg: u8,

    /// Where in the wave it is, in 20 bits.
    phase: u32,
    envelope: Phase,
    /// How quiet it is, in 10 bits.
    volume: u16,
    /// The key as it was last sample.
    key: bool,
    /// The key as registers have it, and timer A's.
    pressed: bool,
    pulse: bool,
    /// The SSG envelope is upside down now.
    inverted: bool,
}

#[derive(Clone, Copy, Default)]
struct Channel {
    ops: [Operator; 4],
    frequency: u16,
    block: u8,
    algorithm: u8,
    feedback: u8,
    left: bool,
    right: bool,
    tremolo: u8,
    vibrato: u8,
    /// Operator 1's last two outputs.
    history: [i32; 2],
    /// Operator 2's last output, where another hears it late.
    late: i32,
}

pub struct Ym2612 {
    channels: [Channel; 6],
    address: [u8; 2],
    /// The upper part of a frequency waits for the lower: one for channels,
    /// one for channel 3's operators.
    upper: [u8; 2],
    /// Channel 3's operators' own frequencies.
    special: [(u16, u8); 3],
    /// Channel 3's mode: 0 plain, 1 and 3 its operators' own frequencies, 2
    /// also keyed by timer A.
    mode: u8,
    dac_on: bool,
    dac: u8,
    lfo_on: bool,
    lfo_rate: u8,
    lfo_wait: u8,
    lfo: u8,
    /// Counts up every 3 samples: the envelopes' clock.
    clock: u32,
    third: u8,
    timer_a: u16,
    timer_b: u8,
    count_a: u16,
    count_b: u16,
    /// The timers' run and flag-enable bits, as register 27 has them.
    timers: u8,
    status: u8,
    busy_until: u64,
    tables: Tables,
}

struct Tables {
    /// The logarithm of a quarter of a sine wave.
    sine: [u16; 256],
    /// Two to the power of a fraction.
    power: [u16; 256],
}

impl Tables {
    fn new() -> Tables {
        let sine = |i: usize| {
            let angle = (2 * i + 1) as f64 * std::f64::consts::PI / 1024.0;
            (-angle.sin().log2() * 256.0).round() as u16
        };
        let power = |i: usize| {
            let v = ((255 - i) as f64 / 256.0).exp2();
            ((v - 1.0) * 1024.0).round() as u16 | 0x400
        };
        Tables {
            sine: std::array::from_fn(sine),
            power: std::array::from_fn(power),
        }
    }

    /// An operator's output, in 14 bits: the sine at `phase` (10 bits), made
    /// quieter by `volume` (10 bits).
    fn wave(&self, phase: u32, volume: u16) -> i32 {
        let quarter = phase as usize & 0xFF;
        let i = if phase & 0x100 != 0 {
            0xFF - quarter
        } else {
            quarter
        };
        let quiet = self.sine[i] + (volume << 2);
        let v = ((self.power[quiet as usize & 0xFF] as i32) << 2) >> (quiet >> 8);
        if phase & 0x200 != 0 { -v } else { v }
    }
}

/// Samples between two steps of the slow oscillator.
const LFO_PERIODS: [u8; 8] = [108, 77, 71, 67, 62, 44, 8, 5];

/// How much a frequency's upper bits are shifted to give the vibrato, for its
/// depth and where in a quarter wave it is: two of them are added.
const VIBRATO: [[[u8; 8]; 8]; 2] = [
    [
        [7, 7, 7, 7, 7, 7, 7, 7],
        [7, 7, 7, 7, 7, 7, 7, 7],
        [7, 7, 7, 7, 7, 7, 1, 1],
        [7, 7, 7, 7, 1, 1, 1, 1],
        [7, 7, 7, 1, 1, 1, 1, 0],
        [7, 7, 1, 1, 0, 0, 0, 0],
        [7, 7, 1, 1, 0, 0, 0, 0],
        [7, 7, 1, 1, 0, 0, 0, 0],
    ],
    [
        [7, 7, 7, 7, 7, 7, 7, 7],
        [7, 7, 7, 7, 2, 2, 2, 2],
        [7, 7, 7, 2, 2, 2, 7, 7],
        [7, 7, 2, 2, 7, 7, 2, 2],
        [7, 7, 2, 7, 7, 7, 2, 7],
        [7, 7, 7, 2, 7, 7, 2, 1],
        [7, 7, 7, 2, 7, 7, 2, 1],
        [7, 7, 7, 2, 7, 7, 2, 1],
    ],
];

const DETUNE: [u32; 8] = [16, 17, 19, 20, 22, 24, 27, 29];

/// The envelope's steps over 8 of its clocks, by the rate's lowest bits:
/// first for slow rates, then for those that step at every clock.
const STEPS: [[u8; 8]; 8] = [
    [0, 1, 0, 1, 0, 1, 0, 1],
    [0, 1, 0, 1, 1, 1, 0, 1],
    [0, 1, 1, 1, 0, 1, 1, 1],
    [0, 1, 1, 1, 1, 1, 1, 1],
    [1, 1, 1, 1, 1, 1, 1, 1],
    [1, 1, 1, 2, 1, 1, 1, 2],
    [1, 2, 1, 2, 1, 2, 1, 2],
    [1, 2, 2, 2, 1, 2, 2, 2],
];

/// How far the envelope moves at clock `clock`, at a rate of 6 bits.
fn step(rate: u8, clock: u32) -> u16 {
    if rate < 2 {
        return 0;
    }
    let shift = 11u32.saturating_sub(rate as u32 >> 2);
    if clock & ((1 << shift) - 1) != 0 {
        return 0;
    }
    let at = (clock >> shift) as usize & 7;
    let low = rate as usize & 3;
    match rate {
        0..48 => STEPS[low][at] as u16,
        48..60 => (STEPS[4 + low][at] as u16) << ((rate >> 2) - 12),
        _ => 8,
    }
}

/// The pitch as envelopes and detuning see it, in 5 bits.
fn key_code(frequency: u16, block: u8) -> u8 {
    let low = match frequency >> 7 {
        0..=6 => 0,
        7 => 1,
        8 => 2,
        _ => 3,
    };
    block << 2 | low
}

impl Operator {
    fn rate(&self, code: u8, rate: u8) -> u8 {
        if rate == 0 {
            return 0;
        }
        (2 * rate + (code >> (3 - self.key_scale))).min(63)
    }

    fn ssg_on(&self) -> bool {
        self.ssg & 8 != 0
    }

    /// The SSG envelope turns it upside down.
    fn upside_down(&self) -> bool {
        self.ssg_on() && self.inverted != (self.ssg & 4 != 0)
    }

    /// Start its envelope from where it is.
    fn begin(&mut self, code: u8) {
        if self.rate(code, self.attack) >= 62 {
            self.volume = 0;
        }
        self.envelope = Phase::Attack;
        self.peak();
    }

    /// At its loudest, the attack is over.
    fn peak(&mut self) {
        if self.envelope == Phase::Attack && self.volume == 0 {
            self.envelope = if self.level == 0 {
                Phase::Sustain
            } else {
                Phase::Decay
            };
        }
    }

    /// Follow the key.
    fn follow(&mut self, code: u8) {
        let key = self.pressed || self.pulse;
        if key && !self.key {
            self.phase = 0;
            self.inverted = false;
            self.begin(code);
        } else if !key && self.key {
            self.volume = self.level();
            self.envelope = Phase::Release;
        }
        self.key = key;
    }

    /// The SSG envelope's turns, looked at each sample.
    fn turn(&mut self, code: u8) {
        if !self.ssg_on() || self.volume < 0x200 {
            return;
        }
        if self.envelope == Phase::Release {
            self.volume = SILENT;
            return;
        }
        let (hold, alternate) = (self.ssg & 1 != 0, self.ssg & 2 != 0);
        if hold {
            self.inverted = alternate;
            if self.envelope != Phase::Attack && !self.upside_down() {
                self.volume = SILENT;
            }
        } else {
            if alternate {
                self.inverted = !self.inverted;
            } else {
                self.phase = 0;
            }
            if self.envelope != Phase::Attack {
                self.begin(code);
            }
        }
    }

    /// One of the envelope's clocks.
    fn envelope(&mut self, code: u8, clock: u32) {
        let rate = match self.envelope {
            Phase::Attack => self.attack,
            Phase::Decay => self.decay,
            Phase::Sustain => self.sustain,
            Phase::Release => 2 * self.release + 1,
        };
        let rate = self.rate(code, rate);
        let by = step(rate, clock);
        if self.envelope == Phase::Attack {
            if by != 0 && rate < 62 {
                let v = self.volume as i32;
                self.volume = (v + ((!v * by as i32) >> 4)).max(0) as u16;
                self.peak();
            }
            return;
        }
        if !self.ssg_on() {
            self.volume = (self.volume + by).min(SILENT);
        } else if self.volume < 0x200 {
            self.volume = (self.volume + 4 * by).min(SILENT);
        }
        if self.envelope == Phase::Decay && self.volume >= self.level {
            self.envelope = Phase::Sustain;
        }
    }

    /// Its envelope as heard: upside down, if the SSG envelope has it so.
    fn level(&self) -> u16 {
        if self.upside_down() && self.envelope != Phase::Release {
            0x200u16.wrapping_sub(self.volume) & SILENT
        } else {
            self.volume
        }
    }

    /// How quiet it is now, all told.
    fn attenuation(&self, tremolo: u16) -> u16 {
        let tremolo = if self.tremolo { tremolo } else { 0 };
        (self.level() + self.total + tremolo).min(SILENT)
    }

    /// Move along the wave by a sample.
    fn advance(&mut self, frequency: u16, block: u8, vibrato: u8, lfo: u8) {
        let quarter = lfo & 0xF;
        let quarter = if quarter & 8 != 0 {
            quarter ^ 0xF
        } else {
            quarter
        } as usize;
        let upper = frequency as u32 >> 4;
        let [one, two] = VIBRATO
            .each_ref()
            .map(|t| upper >> t[vibrato as usize][quarter]);
        let bend = ((one + two) << vibrato.saturating_sub(5)) >> 2;
        let doubled = 2 * frequency as u32;
        let doubled = if lfo & 0x10 != 0 {
            doubled.wrapping_sub(bend)
        } else {
            doubled + bend
        } & 0xFFF;
        let base = (doubled << block) >> 2;
        let code = key_code(frequency, block).min(0x1C);
        let off = match self.detune & 3 {
            0 => 0,
            d => {
                let sum = (code >> 2) + 9 + if d == 1 { 0 } else { d };
                DETUNE[(sum as usize & 1) << 2 | code as usize & 3] >> (9 - (sum >> 1))
            }
        };
        let base = if self.detune & 4 != 0 {
            base.wrapping_sub(off)
        } else {
            base + off
        } & 0x1_FFFF;
        let by = match self.multiple {
            0 => base >> 1,
            m => base * m as u32,
        };
        self.phase = (self.phase + by) & 0xF_FFFF;
    }
}

/// The operator each register's bits 2-3 name, in the order they are heard.
const ORDER: [usize; 4] = [0, 2, 1, 3];

impl Ym2612 {
    pub fn new() -> Ym2612 {
        let mut ym = Ym2612 {
            channels: [Channel::default(); 6],
            address: [0; 2],
            upper: [0; 2],
            special: [(0, 0); 3],
            mode: 0,
            dac_on: false,
            dac: 0x80,
            lfo_on: false,
            lfo_rate: 0,
            lfo_wait: 0,
            lfo: 0,
            clock: 0,
            third: 0,
            timer_a: 0,
            timer_b: 0,
            count_a: 0,
            count_b: 0,
            timers: 0,
            status: 0,
            busy_until: 0,
            tables: Tables::new(),
        };
        ym.reset();
        ym
    }

    /// The reset line, which the Z80's is tied to.
    pub fn reset(&mut self) {
        self.channels = [Channel::default(); 6];
        for c in &mut self.channels {
            c.left = true;
            c.right = true;
            for op in &mut c.ops {
                op.volume = SILENT;
            }
        }
        self.address = [0; 2];
        self.upper = [0; 2];
        self.special = [(0, 0); 3];
        self.mode = 0;
        self.dac_on = false;
        self.lfo_on = false;
        self.lfo = 0;
        self.timers = 0;
        self.status = 0;
    }

    pub fn read(&self, t: u64) -> u8 {
        self.status | ((t < self.busy_until) as u8) << 7
    }

    /// Write one of the four ports: an address or a value, for channels 1 to
    /// 3 or 4 to 6.
    pub fn write(&mut self, t: u64, port: u32, v: u8) {
        let half = (port >> 1 & 1) as usize;
        if port & 1 == 0 {
            self.address[half] = v;
            return;
        }
        self.busy_until = t + BUSY;
        let at = self.address[half];
        match at {
            0x20..0x30 if half == 0 => self.write_common(at, v),
            0x30.. => self.write_channel(half, at, v),
            _ => {}
        }
    }

    fn write_common(&mut self, at: u8, v: u8) {
        match at {
            0x22 => {
                self.lfo_on = v & 8 != 0;
                self.lfo_rate = v & 7;
                if !self.lfo_on {
                    self.lfo = 0;
                    self.lfo_wait = 0;
                }
            }
            0x24 => self.timer_a = self.timer_a & 3 | (v as u16) << 2,
            0x25 => self.timer_a = self.timer_a & !3 | v as u16 & 3,
            0x26 => self.timer_b = v,
            0x27 => {
                // A timer starts from its value when it is switched on.
                if v & !self.timers & 1 != 0 {
                    self.count_a = self.timer_a;
                }
                if v & !self.timers & 2 != 0 {
                    self.count_b = (self.timer_b as u16) << 4;
                }
                self.timers = v & 0xF;
                self.status &= !(v >> 4 & 3);
                self.mode = v >> 6;
            }
            0x28 => {
                let n = v as usize & 7;
                if n & 3 != 3 {
                    let ops = &mut self.channels[(n >> 2) * 3 + (n & 3)].ops;
                    for (i, op) in ops.iter_mut().enumerate() {
                        op.pressed = v >> (4 + i) & 1 != 0;
                    }
                }
            }
            0x2A => self.dac = v,
            0x2B => self.dac_on = v & 0x80 != 0,
            _ => {}
        }
    }

    fn write_channel(&mut self, half: usize, at: u8, v: u8) {
        let n = at as usize & 3;
        if n == 3 {
            return;
        }
        let which = ORDER[at as usize >> 2 & 3];
        let c = &mut self.channels[half * 3 + n];
        let op = &mut c.ops[which];
        match at >> 4 {
            3 => {
                op.detune = v >> 4 & 7;
                op.multiple = v & 0xF;
            }
            4 => op.total = (v as u16 & 0x7F) << 3,
            5 => {
                op.key_scale = v >> 6;
                op.attack = v & 0x1F;
            }
            6 => {
                op.tremolo = v & 0x80 != 0;
                op.decay = v & 0x1F;
            }
            7 => op.sustain = v & 0x1F,
            8 => {
                op.level = match v >> 4 {
                    15 => 0x3E0,
                    l => (l as u16) << 5,
                };
                op.release = v & 0xF;
            }
            9 => op.ssg = v & 0xF,
            0xA => {
                let full = |upper: u8| ((upper as u16 & 7) << 8 | v as u16, upper >> 3 & 7);
                match at >> 2 & 3 {
                    0 => (c.frequency, c.block) = full(self.upper[0]),
                    1 => self.upper[0] = v,
                    // Operators 3, 1 and 2, in that order.
                    2 if half == 0 => self.special[[2, 0, 1][n]] = full(self.upper[1]),
                    3 if half == 0 => self.upper[1] = v,
                    _ => {}
                }
            }
            0xB if at & 0xC == 0 => {
                c.feedback = v >> 3 & 7;
                c.algorithm = v & 7;
            }
            0xB if at & 0xC == 4 => {
                c.left = v & 0x80 != 0;
                c.right = v & 0x40 != 0;
                c.tremolo = v >> 4 & 3;
                c.vibrato = v & 7;
            }
            _ => {}
        }
    }

    fn run_timers(&mut self) {
        let mut pulse = false;
        if self.timers & 1 != 0 {
            self.count_a += 1;
            if self.count_a >= 0x400 {
                self.count_a = self.timer_a;
                self.status |= self.timers >> 2 & 1;
                pulse = self.mode == 2;
            }
        }
        if self.timers & 2 != 0 {
            self.count_b += 1;
            if self.count_b >= 0x1000 {
                self.count_b = (self.timer_b as u16) << 4;
                self.status |= self.timers >> 2 & 2;
            }
        }
        for op in &mut self.channels[2].ops {
            op.pulse = pulse;
        }
    }

    /// Make the next sample, left and right.
    pub fn sample(&mut self) -> (i32, i32) {
        if self.lfo_on {
            self.lfo_wait += 1;
            if self.lfo_wait >= LFO_PERIODS[self.lfo_rate as usize] {
                self.lfo_wait = 0;
                self.lfo = (self.lfo + 1) & 0x7F;
            }
        }
        // Down and up again over a period, from its quietest, where it stays
        // while the LFO is off.
        let swing = if self.lfo < 64 {
            self.lfo ^ 63
        } else {
            self.lfo & 63
        };
        let swing = 2 * swing as u16;
        self.third += 1;
        let envelopes = self.third == 3;
        if envelopes {
            self.third = 0;
            self.clock = if self.clock == 0xFFF {
                1
            } else {
                self.clock + 1
            };
        }
        let (mut left, mut right) = (0, 0);
        for n in 0..6 {
            let own = n == 2 && self.mode != 0;
            let c = &mut self.channels[n];
            let pitch = |i: usize| match self.special.get(i) {
                Some(&s) if own => s,
                _ => (c.frequency, c.block),
            };
            let tremolo = match c.tremolo {
                0 => 0,
                1 => swing >> 3,
                2 => swing >> 1,
                _ => swing,
            };
            let mut quiet = [0; 4];
            let mut phases = [0; 4];
            for (i, op) in c.ops.iter_mut().enumerate() {
                let (frequency, block) = pitch(i);
                let code = key_code(frequency, block);
                op.follow(code);
                op.turn(code);
                if envelopes {
                    op.envelope(code, self.clock);
                }
                quiet[i] = op.attenuation(tremolo);
                phases[i] = op.phase >> 10;
                op.advance(frequency, block, c.vibrato, self.lfo >> 2);
            }
            let voice = c.voice(&self.tables, quiet, phases);
            let out = if n == 5 && self.dac_on {
                (self.dac as i32 - 0x80) << 6
            } else {
                voice
            };
            // The converter has 9 bits.
            let out = out & !31;
            left += if c.left { out } else { 0 };
            right += if c.right { out } else { 0 };
        }
        self.run_timers();
        (left, right)
    }
}

impl Channel {
    /// The operators' waves, put together as the algorithm says.
    fn voice(&mut self, tables: &Tables, quiet: [u16; 4], phases: [u32; 4]) -> i32 {
        let wave =
            |n: usize, by: i32| tables.wave(phases[n].wrapping_add(by as u32) & 0x3FF, quiet[n]);
        let back = match self.feedback {
            0 => 0,
            f => (self.history[0] + self.history[1]) >> (10 - f),
        };
        let first = self.history[1];
        self.history = [first, wave(0, back)];
        // Operator 3 comes before 2, so hears what that made last.
        let late = self.late;
        let (to_three, to_two) = match self.algorithm {
            0 => (late, first),
            1 => (late, 0),
            2 => (late, 0),
            3 => (0, first),
            4 | 6 => (0, first),
            5 => (late, first),
            _ => (0, 0),
        };
        let three = wave(2, to_three >> 1);
        let two = wave(1, to_two >> 1);
        self.late = match self.algorithm {
            1 => first + two,
            5 => first,
            _ => two,
        };
        let to_four = match self.algorithm {
            0 | 1 | 4 => three,
            2 => first + three,
            3 => late + three,
            5 => first,
            _ => 0,
        };
        let four = wave(3, to_four >> 1);
        let out = match self.algorithm {
            0..=3 => four,
            4 => two + four,
            5 | 6 => two + three + four,
            _ => first + two + three + four,
        };
        out.clamp(-0x2000, 0x1FFF)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(ym: &mut Ym2612, at: u8, v: u8) {
        ym.write(0, 0, at);
        ym.write(0, 1, v);
    }

    /// Channel 1 with only its last operator, which is a plain sine.
    fn sine(ym: &mut Ym2612) {
        write(ym, 0xB0, 7);
        for op in 0..4 {
            write(ym, 0x40 + 4 * op, 0x7F);
        }
        write(ym, 0x4C, 0);
        write(ym, 0x3C, 1);
        write(ym, 0x5C, 0x1F);
        write(ym, 0x8C, 0x0F);
        // 440 Hz: 1083 in block 4.
        write(ym, 0xA4, 4 << 3 | 4);
        write(ym, 0xA0, 0x3B);
        write(ym, 0x28, 0x80);
    }

    #[test]
    fn plays_a_note() {
        let mut ym = Ym2612::new();
        sine(&mut ym);
        let samples: Vec<i32> = (0..53267).map(|_| ym.sample().0).collect();
        let rises = samples.windows(2).filter(|w| w[0] < 0 && w[1] >= 0).count();
        assert!((439..=441).contains(&rises), "{rises}");
        assert_eq!(samples.iter().max(), Some(&(8168 & !31)));
        write(&mut ym, 0x28, 0);
        for _ in 0..53267 {
            ym.sample();
        }
        assert_eq!(ym.sample(), (0, 0));
    }

    /// The LFO off holds tremolo at its quietest: Venom and Spider-Man:
    /// Separation Anxiety counts on it.
    #[test]
    fn tremolo_is_at_its_deepest_with_the_lfo_off() {
        let peak = |depth: u8, on: bool, lfo: &[u8]| {
            let mut ym = Ym2612::new();
            sine(&mut ym);
            write(&mut ym, 0x6C, (on as u8) << 7);
            write(&mut ym, 0xB4, 0xC0 | depth << 4);
            for &v in lfo {
                write(&mut ym, 0x22, v);
                (0..5000).for_each(|_| _ = ym.sample());
            }
            (0..1000).map(|_| ym.sample().0).max().unwrap()
        };
        let full = peak(0, true, &[]);
        assert_eq!(peak(3, false, &[]), full, "an operator without tremolo");
        // In steps of 6 dB over 64.
        for (depth, steps) in [(1, 15), (2, 63), (3, 126)] {
            let want = full as f64 * f64::powf(2.0, -steps as f64 / 64.0);
            // Never on, and off again.
            for lfo in [&[][..], &[0x0F, 0x07]] {
                let got = peak(depth, true, lfo);
                assert!(
                    (got as f64 - want).abs() <= 32.0,
                    "{depth}: {got}, not {want}"
                );
            }
        }
    }

    #[test]
    fn timers_count_samples() {
        let mut ym = Ym2612::new();
        write(&mut ym, 0x24, 0xFF);
        write(&mut ym, 0x25, 0);
        write(&mut ym, 0x26, 0xFF);
        write(&mut ym, 0x27, 0x0F);
        let mut seen = Vec::new();
        for n in 1..=16 {
            ym.sample();
            seen.push((n, ym.read(BUSY)));
        }
        assert_eq!(seen[2], (3, 0));
        assert_eq!(seen[3], (4, 1));
        assert_eq!(seen[14], (15, 1));
        assert_eq!(seen[15], (16, 3));
        write(&mut ym, 0x27, 0x3F);
        assert_eq!(ym.read(BUSY), 0);
        assert_eq!(ym.read(0), 0x80);
    }

    #[test]
    fn dac_replaces_channel_6() {
        let mut ym = Ym2612::new();
        write(&mut ym, 0x2B, 0x80);
        write(&mut ym, 0x2A, 0xFF);
        assert_eq!(ym.sample(), (127 << 6, 127 << 6));
        ym.write(0, 2, 0xB6);
        ym.write(0, 3, 0x80);
        assert_eq!(ym.sample(), (127 << 6, 0));
    }
}
