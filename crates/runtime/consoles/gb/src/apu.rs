//! Audio processing unit: two square channels (one with sweep), a wave
//! channel and a noise channel, mixed to interleaved stereo `f32`.

use std::sync::LazyLock;

pub const SAMPLE_RATE: u32 = 48_000;
const CPU_HZ: u32 = 4_194_304;
/// Normal-speed cycles between frame sequencer steps: one fall of the DIV
/// bit that clocks it.
const FRAME_SEQ_PERIOD: u32 = 8192;

const DUTY: [[u8; 8]; 4] = [
    [0, 0, 0, 0, 0, 0, 0, 1],
    [1, 0, 0, 0, 0, 0, 0, 1],
    [1, 0, 0, 0, 0, 1, 1, 1],
    [0, 1, 1, 1, 1, 1, 1, 0],
];

/// `DUTY_HOLDS[d][i]`: how many steps on from step `i` of duty `d` the output
/// first differs.
const DUTY_HOLDS: [[u8; 8]; 4] = {
    let mut holds = [[0; 8]; 4];
    let mut at = 0;
    while at < 32 {
        let (d, i) = (at / 8, at % 8);
        let mut n = 1;
        while DUTY[d][(i + n) % 8] == DUTY[d][i] {
            n += 1;
        }
        holds[d][i] = n as u8;
        at += 1;
    }
    holds
};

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

    /// A write to NRx4: enable or disable the counter, and trigger the
    /// channel if bit 7 is set (`trigger` returns whether it is now on).
    /// When the frame sequencer's next step won't clock lengths, enabling the
    /// counter clocks it once at once, and a trigger that reloads it loads
    /// one less. Returns whether the channel is still on.
    fn write(
        &mut self,
        v: u8,
        max: u16,
        next_clocks_length: bool,
        on: bool,
        trigger: impl FnOnce() -> bool,
    ) -> bool {
        let was_enabled = self.enabled;
        self.enabled = v & 0x40 != 0;
        let extra = !next_clocks_length && self.enabled;
        let mut on = on;
        if extra && !was_enabled && self.counter > 0 {
            self.counter -= 1;
            if self.counter == 0 && v & 0x80 == 0 {
                on = false;
            }
        }
        if v & 0x80 != 0 {
            on = trigger();
            if self.counter == 0 {
                self.counter = if extra { max - 1 } else { max };
            }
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
    /// Still changing the volume: it stops at 0 or 15.
    running: bool,
}

impl Envelope {
    /// A write to NRx2. While the channel plays, the write also changes the
    /// current volume ("zombie mode"), which some sound drivers rely on.
    fn write(&mut self, v: u8, playing: bool) {
        let up = v & 0x08 != 0;
        if playing {
            if self.period == 0 && self.running {
                self.volume += 1;
            } else if !self.up {
                self.volume += 2;
            }
            if up != self.up {
                self.volume = 16u8.wrapping_sub(self.volume);
            }
            self.volume &= 0x0F;
        }
        self.initial = v >> 4;
        self.up = up;
        self.period = v & 7;
    }
    fn reg(&self) -> u8 {
        (self.initial << 4) | ((self.up as u8) << 3) | self.period
    }
    fn trigger(&mut self) {
        self.volume = self.initial;
        self.timer = self.period;
        self.running = true;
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
            } else {
                self.running = false;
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
    length: Length,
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
    /// A calculation in negate mode has run since the trigger: leaving
    /// negate mode now switches the channel off.
    sweep_negated: bool,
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
    /// Cycles until the output changes, unless a register or the frame
    /// sequencer changes it first; `None` if nothing else will.
    fn holds(&self) -> Option<u32> {
        let sounds = self.enabled && self.env.dac_on() && self.env.volume > 0;
        sounds.then(|| {
            let steps = DUTY_HOLDS[self.duty as usize][self.step as usize] as u32;
            self.timer + (steps - 1) * self.period()
        })
    }
    /// The digital output, 0..=15; `None` when the DAC is off.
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
        if !self.length.clock() {
            self.enabled = false;
        }
    }
    fn sweep_calc(&mut self) -> u16 {
        let delta = self.shadow_freq >> self.sweep_shift;
        let f = if self.sweep_down {
            self.sweep_negated = true;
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
    fn write_sweep(&mut self, v: u8) {
        self.sweep_period = (v >> 4) & 7;
        self.sweep_down = v & 0x08 != 0;
        self.sweep_shift = v & 7;
        if !self.sweep_down && self.sweep_negated {
            self.enabled = false;
        }
    }
    fn write_envelope(&mut self, v: u8) {
        self.env.write(v, self.enabled);
        if !self.env.dac_on() {
            self.enabled = false;
        }
    }
    fn write_nrx4(&mut self, v: u8, next_clocks_length: bool, sweep: bool) {
        self.freq = (self.freq & 0xFF) | (((v & 7) as u16) << 8);
        let mut length = self.length;
        self.enabled = length.write(v, 64, next_clocks_length, self.enabled, || {
            self.trigger(sweep)
        });
        self.length = length;
    }
    fn trigger(&mut self, sweep: bool) -> bool {
        self.timer = self.period();
        self.env.trigger();
        if sweep {
            self.enabled = true;
            self.shadow_freq = self.freq;
            self.sweep_negated = false;
            self.sweep_timer = if self.sweep_period == 0 {
                8
            } else {
                self.sweep_period
            };
            self.sweep_enabled = self.sweep_period != 0 || self.sweep_shift != 0;
            if self.sweep_shift != 0 {
                self.sweep_calc();
            }
            return self.enabled && self.env.dac_on();
        }
        self.env.dac_on()
    }
}

#[derive(Default)]
struct Wave {
    dac: bool,
    enabled: bool,
    length: Length,
    volume_code: u8,
    freq: u16,
    timer: u32,
    /// The last sample position read, and the sample it read: the channel
    /// plays the buffered sample, and a trigger doesn't refill it.
    pos: u8,
    buffer: u8,
    ram: [u8; 16],
}

impl Wave {
    fn period(&self) -> u32 {
        (2048 - self.freq as u32) * 2
    }
    fn tick(&mut self, cycles: u32) {
        let (steps, timer) = advance(self.timer, self.period(), cycles);
        self.timer = timer;
        if steps > 0 {
            self.pos = ((self.pos as u32 + steps) & 31) as u8;
            let byte = self.ram[(self.pos / 2) as usize];
            self.buffer = if self.pos & 1 == 0 {
                byte >> 4
            } else {
                byte & 0xF
            };
        }
    }
    /// As [`Square::holds`], but no more than until the next sample.
    fn holds(&self) -> Option<u32> {
        (self.enabled && self.dac && self.volume_code != 0).then_some(self.timer)
    }
    fn output(&self) -> Option<u8> {
        if !self.dac {
            return None;
        }
        if !self.enabled {
            return Some(0);
        }
        Some(match self.volume_code {
            0 => 0,
            1 => self.buffer,
            2 => self.buffer >> 1,
            _ => self.buffer >> 2,
        })
    }
    fn clock_length(&mut self) {
        if !self.length.clock() {
            self.enabled = false;
        }
    }
    fn write_nrx4(&mut self, v: u8, next_clocks_length: bool) {
        self.freq = (self.freq & 0xFF) | (((v & 7) as u16) << 8);
        let mut length = self.length;
        self.enabled = length.write(v, 256, next_clocks_length, self.enabled, || {
            self.timer = self.period() + 6;
            self.pos = 0;
            self.dac
        });
        self.length = length;
    }
}

#[derive(Default)]
struct Noise {
    enabled: bool,
    length: Length,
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
    /// Shifts 14 and 15 never clock the LFSR.
    fn frozen(&self) -> bool {
        self.shift >= 14
    }
    fn tick(&mut self, cycles: u32) {
        if self.frozen() {
            return;
        }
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
    /// As [`Square::holds`], but looks no further than the bits that shift
    /// down to bit 0, the output, before any fed back in does.
    fn holds(&self) -> Option<u32> {
        let sounds = self.enabled && self.env.dac_on() && self.env.volume > 0 && !self.frozen();
        sounds.then(|| {
            let known = if self.width7 { 7 } else { 15 };
            let differs = (self.lfsr ^ (self.lfsr & 1).wrapping_neg()) >> 1;
            let steps = (differs.trailing_zeros() + 1).min(known);
            self.timer + (steps - 1) * self.period()
        })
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
        if !self.length.clock() {
            self.enabled = false;
        }
    }
    fn write_envelope(&mut self, v: u8) {
        self.env.write(v, self.enabled);
        if !self.env.dac_on() {
            self.enabled = false;
        }
    }
    fn write_nrx4(&mut self, v: u8, next_clocks_length: bool) {
        let mut length = self.length;
        self.enabled = length.write(v, 64, next_clocks_length, self.enabled, || {
            self.timer = self.period();
            self.env.trigger();
            self.lfsr = 0x7FFF;
            self.env.dac_on()
        });
        self.length = length;
    }
}

/// Output samples per kernel: how far a step's band-limited edge spreads.
const TAPS: usize = 32;
/// Positions within a sample that steps are placed at.
const PHASES: usize = 64;

/// `KERNEL[p][j]`: how much of a unit step at position `p / PHASES` through
/// the current sample lands in the `j`th sample after it. Each row is the
/// difference of a band-limited step (a Blackman-windowed sinc cut off at
/// 0.4 of the sample rate, 19.2 kHz), so it sums to 1. Output is delayed
/// by `TAPS / 2` samples.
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
        2.0 * CUTOFF * sinc * window
    };
    let mut k = [[0f32; TAPS]; PHASES];
    for (p, row) in k.iter_mut().enumerate() {
        let at = p as f64 / PHASES as f64;
        let mut v = [0f64; TAPS];
        for (j, v) in v.iter_mut().enumerate() {
            // Integrate the impulse over the sample's interval.
            let start = j as f64 + 1.0 - half - at - 1.0;
            *v = (0..SUB)
                .map(|s| impulse(start + (s as f64 + 0.5) / SUB as f64))
                .sum::<f64>()
                / SUB as f64;
        }
        let sum: f64 = v.iter().sum();
        for (r, v) in row.iter_mut().zip(v) {
            *r = (v / sum) as f32;
        }
    }
    k
});

/// Turns the mixed level, which changes in steps, into 48 kHz samples
/// without aliasing: each step is added as a band-limited edge.
struct Output {
    /// Position within the current sample, in CPU cycles scaled by
    /// SAMPLE_RATE (below CPU_HZ).
    clock: u32,
    /// The level being output, per side.
    level: [f32; 2],
    /// Changes still to be added to the coming samples, per side: the next
    /// sample's is at `head`, which is below `TAPS`.
    deltas: [[f32; 2 * TAPS]; 2],
    head: usize,
    sum: [f32; 2],
    hp: [f32; 2],
}

impl Output {
    fn new() -> Self {
        Output {
            clock: 0,
            level: [0.0; 2],
            deltas: [[0.0; 2 * TAPS]; 2],
            head: 0,
            sum: [0.0; 2],
            hp: [0.0; 2],
        }
    }

    /// The level changes to `level` now.
    fn set_level(&mut self, level: [f32; 2]) {
        if level == self.level {
            return;
        }
        let phase = (self.clock as u64 * PHASES as u64 / CPU_HZ as u64) as usize;
        let kernel = &KERNEL[phase];
        for (side, deltas) in self.deltas.iter_mut().enumerate() {
            let delta = level[side] - self.level[side];
            for (d, k) in deltas[self.head..][..TAPS].iter_mut().zip(kernel) {
                *d += delta * k;
            }
        }
        self.level = level;
    }

    /// Advance by `cycles` normal-speed cycles, adding the samples that
    /// complete to `samples`.
    fn advance(&mut self, cycles: u32, samples: &mut Vec<f32>) {
        let clock = self.clock as u64 + cycles as u64 * SAMPLE_RATE as u64;
        self.clock = (clock % CPU_HZ as u64) as u32;
        for _ in 0..clock / CPU_HZ as u64 {
            for i in 0..2 {
                self.sum[i] += std::mem::take(&mut self.deltas[i][self.head]);
                // DC-blocking high-pass, like the capacitor on real hardware.
                let out = self.sum[i] - self.hp[i];
                self.hp[i] = self.sum[i] - out * 0.996;
                samples.push(out);
            }
            self.head += 1;
            if self.head == TAPS {
                self.head = 0;
                for deltas in &mut self.deltas {
                    deltas.copy_within(TAPS.., 0);
                    deltas[TAPS..].fill(0.0);
                }
            }
        }
    }
}

pub struct Apu {
    cgb: bool,
    on: bool,
    ch1: Square,
    ch2: Square,
    ch3: Wave,
    ch4: Noise,
    nr50: u8,
    nr51: u8,
    /// Normal-speed cycles until DIV next clocks the frame sequencer.
    seq_timer: u32,
    /// The step the frame sequencer runs next.
    seq_step: u8,
    /// Cycles not yet processed (the APU works in steps of 4).
    carry: u32,
    /// Cycles [`Apu::tick`] was given that [`Apu::catch_up`] has still to run.
    owed: u32,
    /// The mix as of the last step, valid until a channel or register changes.
    mix_cache: Option<[f32; 2]>,
    out: Output,
    /// Interleaved stereo samples produced since the frame started.
    pub samples: Vec<f32>,
}

impl Apu {
    /// The APU as the boot ROM leaves it, with DIV's counter at `div`.
    pub fn new(cgb: bool, div: u16) -> Self {
        let mut apu = Apu {
            cgb,
            on: true,
            ch1: Square::default(),
            ch2: Square::default(),
            ch3: Wave::default(),
            ch4: Noise::default(),
            nr50: 0x77,
            nr51: 0xF3,
            seq_timer: FRAME_SEQ_PERIOD - (div as u32 % FRAME_SEQ_PERIOD),
            seq_step: 0,
            carry: 0,
            owed: 0,
            mix_cache: None,
            out: Output::new(),
            samples: Vec::with_capacity(2048),
        };
        // The boot chime leaves channel 1 on, its envelope run down to 0.
        apu.ch1.env.write(0xF3, false);
        apu.ch1.enabled = true;
        apu.ch1.duty = 2;
        apu.ch4.lfsr = 0x7FFF;
        apu
    }

    /// The frame sequencer's next step won't clock the length counters.
    fn next_clocks_length(&self) -> bool {
        self.seq_step.is_multiple_of(2)
    }

    /// Read a register. The APU must be caught up.
    pub fn read(&self, addr: u16) -> u8 {
        debug_assert_eq!(self.owed, 0);
        let c1 = &self.ch1;
        let c2 = &self.ch2;
        match addr {
            0xFF10 => 0x80 | (c1.sweep_period << 4) | ((c1.sweep_down as u8) << 3) | c1.sweep_shift,
            0xFF11 => 0x3F | (c1.duty << 6),
            0xFF12 => c1.env.reg(),
            0xFF14 => 0xBF | ((c1.length.enabled as u8) << 6),
            0xFF16 => 0x3F | (c2.duty << 6),
            0xFF17 => c2.env.reg(),
            0xFF19 => 0xBF | ((c2.length.enabled as u8) << 6),
            0xFF1A => 0x7F | ((self.ch3.dac as u8) << 7),
            0xFF1C => 0x9F | (self.ch3.volume_code << 5),
            0xFF1E => 0xBF | ((self.ch3.length.enabled as u8) << 6),
            0xFF21 => self.ch4.env.reg(),
            0xFF22 => (self.ch4.shift << 4) | ((self.ch4.width7 as u8) << 3) | self.ch4.divisor,
            0xFF23 => 0xBF | ((self.ch4.length.enabled as u8) << 6),
            0xFF24 => self.nr50,
            0xFF25 => self.nr51,
            0xFF26 => {
                0x70 | ((self.on as u8) << 7)
                    | (self.ch1.enabled as u8)
                    | ((self.ch2.enabled as u8) << 1)
                    | ((self.ch3.enabled as u8) << 2)
                    | ((self.ch4.enabled as u8) << 3)
            }
            0xFF30..=0xFF3F => match self.wave_ram_index(addr) {
                Some(i) => self.ch3.ram[i],
                None => 0xFF,
            },
            _ => 0xFF,
        }
    }

    /// The wave RAM byte an access to `addr` reaches. While the wave channel
    /// plays, the Game Boy Color reaches the byte the channel last read
    /// whatever the address, and the Game Boy (outside a 2-cycle window that
    /// isn't modelled) none.
    fn wave_ram_index(&self, addr: u16) -> Option<usize> {
        if !self.ch3.enabled {
            Some((addr - 0xFF30) as usize)
        } else if self.cgb {
            Some((self.ch3.pos / 2) as usize)
        } else {
            None
        }
    }

    /// `PCM12` and `PCM34` (Game Boy Color): the channels' digital outputs.
    /// The APU must be caught up.
    pub fn read_pcm(&self, addr: u16) -> u8 {
        debug_assert_eq!(self.owed, 0);
        let d = |o: Option<u8>| o.unwrap_or(0);
        if addr == 0xFF76 {
            d(self.ch1.output()) | (d(self.ch2.output()) << 4)
        } else {
            d(self.ch3.output()) | (d(self.ch4.output()) << 4)
        }
    }

    /// DIV was reset. If the bit that clocks the frame sequencer was set,
    /// its fall clocks it now; either way the next clock is a full period
    /// away.
    pub fn div_reset(&mut self, bit_was_set: bool) {
        self.catch_up();
        if bit_was_set && self.on {
            self.mix_cache = None;
            self.clock_sequencer();
        }
        self.seq_timer = FRAME_SEQ_PERIOD;
    }

    /// NR52 bit 7 cleared: every register is cleared and ignores writes
    /// until power returns. Wave RAM is kept, and on the Game Boy so are
    /// the length counters.
    fn power_off(&mut self) {
        let lengths = [
            self.ch1.length.counter,
            self.ch2.length.counter,
            self.ch3.length.counter,
            self.ch4.length.counter,
        ];
        self.on = false;
        self.ch1 = Square::default();
        self.ch2 = Square::default();
        self.ch3 = Wave {
            ram: self.ch3.ram,
            ..Wave::default()
        };
        self.ch4 = Noise::default();
        self.nr50 = 0;
        self.nr51 = 0;
        if !self.cgb {
            self.ch1.length.counter = lengths[0];
            self.ch2.length.counter = lengths[1];
            self.ch3.length.counter = lengths[2];
            self.ch4.length.counter = lengths[3];
        }
    }

    pub fn write(&mut self, addr: u16, v: u8) {
        self.catch_up();
        self.mix_cache = None;
        if (0xFF30..=0xFF3F).contains(&addr) {
            if let Some(i) = self.wave_ram_index(addr) {
                self.ch3.ram[i] = v;
            }
            return;
        }
        if addr == 0xFF26 {
            let on = v & 0x80 != 0;
            if !on && self.on {
                self.power_off();
            } else if on && !self.on {
                self.on = true;
                self.seq_step = 0;
            }
            return;
        }
        if !self.on {
            // The Game Boy's length counters still take writes.
            if !self.cgb {
                match addr {
                    0xFF11 => self.ch1.length.counter = 64 - (v & 0x3F) as u16,
                    0xFF16 => self.ch2.length.counter = 64 - (v & 0x3F) as u16,
                    0xFF1B => self.ch3.length.counter = 256 - v as u16,
                    0xFF20 => self.ch4.length.counter = 64 - (v & 0x3F) as u16,
                    _ => {}
                }
            }
            return;
        }
        let next = self.next_clocks_length();
        match addr {
            0xFF10 => self.ch1.write_sweep(v),
            0xFF11 => {
                self.ch1.duty = v >> 6;
                self.ch1.length.counter = 64 - (v & 0x3F) as u16;
            }
            0xFF12 => self.ch1.write_envelope(v),
            0xFF13 => self.ch1.freq = (self.ch1.freq & 0x700) | v as u16,
            0xFF14 => self.ch1.write_nrx4(v, next, true),
            0xFF16 => {
                self.ch2.duty = v >> 6;
                self.ch2.length.counter = 64 - (v & 0x3F) as u16;
            }
            0xFF17 => self.ch2.write_envelope(v),
            0xFF18 => self.ch2.freq = (self.ch2.freq & 0x700) | v as u16,
            0xFF19 => self.ch2.write_nrx4(v, next, false),
            0xFF1A => {
                self.ch3.dac = v & 0x80 != 0;
                if !self.ch3.dac {
                    self.ch3.enabled = false;
                }
            }
            0xFF1B => self.ch3.length.counter = 256 - v as u16,
            0xFF1C => self.ch3.volume_code = (v >> 5) & 3,
            0xFF1D => self.ch3.freq = (self.ch3.freq & 0x700) | v as u16,
            0xFF1E => self.ch3.write_nrx4(v, next),
            0xFF20 => self.ch4.length.counter = 64 - (v & 0x3F) as u16,
            0xFF21 => self.ch4.write_envelope(v),
            0xFF22 => {
                self.ch4.shift = v >> 4;
                self.ch4.width7 = v & 0x08 != 0;
                self.ch4.divisor = v & 7;
            }
            0xFF23 => self.ch4.write_nrx4(v, next),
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

    /// The current level, per side, in -1..=1.
    fn mix(&self) -> [f32; 2] {
        if !self.on {
            return [0.0; 2];
        }
        let outs = [
            self.ch1.output(),
            self.ch2.output(),
            self.ch3.output(),
            self.ch4.output(),
        ];
        let mut lr = [(0u32, 0u32); 2];
        for (i, o) in outs.iter().enumerate() {
            let Some(d) = o else { continue };
            if self.nr51 & (1 << (i + 4)) != 0 {
                lr[0].0 += *d as u32;
                lr[0].1 += 1;
            }
            if self.nr51 & (1 << i) != 0 {
                lr[1].0 += *d as u32;
                lr[1].1 += 1;
            }
        }
        let vol = [((self.nr50 >> 4) & 7) + 1, (self.nr50 & 7) + 1];
        // Digital 0..=15 maps to analog -1..=1 per DAC; master volume is n/8;
        // four channels.
        let level =
            |(sum, dacs): (u32, u32), vol: u8| (sum as f32 / 7.5 - dacs as f32) * vol as f32 / 32.0;
        [level(lr[0], vol[0]), level(lr[1], vol[1])]
    }

    /// How many 4-cycle steps can pass before the mix changes or the frame
    /// sequencer runs.
    fn quiet_steps(&self) -> u32 {
        // Steps j = 1, 2, ... keep `timer > 4j` while j <= (timer - 1) / 4.
        let until = |timer: u32| timer.saturating_sub(1) / 4;
        let n = until(self.seq_timer);
        if !self.on {
            return n;
        }
        [
            self.ch1.holds(),
            self.ch2.holds(),
            self.ch3.holds(),
            self.ch4.holds(),
        ]
        .into_iter()
        .flatten()
        .fold(n, |n, timer| n.min(until(timer)))
    }

    /// `cycles` T-cycles (at normal speed) pass. Nothing sees what the APU
    /// does with them until something reads or writes it, so they are only
    /// counted, for [`Apu::catch_up`] to run in one go.
    #[inline]
    pub fn tick(&mut self, cycles: u32) {
        self.owed += cycles;
    }

    /// Run the cycles passed since the last time: before a register is read
    /// or written, before DIV is reset, and at the end of each frame.
    #[inline]
    pub fn catch_up(&mut self) {
        if self.owed != 0 {
            let cycles = std::mem::take(&mut self.owed);
            self.step(cycles);
        }
    }

    /// Advance by `cycles` T-cycles.
    ///
    /// The APU works in steps of 4 cycles and any remainder carries over, so
    /// `step(a); step(b)` is identical to `step(a + b)`. Catching up lazily
    /// relies on that. Runs of steps where nothing
    /// audible changes are processed in one go.
    fn step(&mut self, cycles: u32) {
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
            }
            // The frame sequencer follows DIV, which runs with power off too.
            if quiet > 0 || self.seq_timer > c {
                self.seq_timer -= c;
            } else {
                self.seq_timer += FRAME_SEQ_PERIOD - c;
                if self.on {
                    self.clock_sequencer();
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
            self.out.set_level(m);
            self.out.advance(c, &mut self.samples);
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The amplitude of frequency `f` in `x` (sampled at SAMPLE_RATE).
    fn amplitude(x: &[f32], f: f64) -> f64 {
        let w = 2.0 * std::f64::consts::PI * f / SAMPLE_RATE as f64;
        let (mut re, mut im) = (0.0, 0.0);
        for (n, &v) in x.iter().enumerate() {
            re += v as f64 * (w * n as f64).cos();
            im -= v as f64 * (w * n as f64).sin();
        }
        2.0 * (re * re + im * im).sqrt() / x.len() as f64
    }

    /// A square wave's harmonics above half the sample rate must not fold
    /// back into the audible range.
    #[test]
    fn high_tones_do_not_alias() {
        let mut apu = Apu::new(true, 0);
        apu.write(0xFF25, 0xFF);
        apu.write(0xFF16, 0x80); // 50% duty
        apu.write(0xFF17, 0xF0); // full volume
        apu.write(0xFF18, 0xF9);
        apu.write(0xFF19, 0x87); // frequency 2041 (18.7 kHz), trigger
        for _ in 0..64 {
            apu.tick(CPU_HZ / 64);
            apu.catch_up();
        }
        // Skip the start, where the high-pass filter settles.
        let left: Vec<f32> = apu.samples.iter().step_by(2).skip(4800).copied().collect();
        let tone = 131_072.0 / 7.0;
        let fundamental = amplitude(&left, tone);
        assert!(fundamental > 0.1, "the tone plays ({fundamental})");
        // The 3rd and 5th harmonics fold to 8.2 kHz and 2.4 kHz.
        for alias in [3.0 * tone - 48_000.0, 96_000.0 - 5.0 * tone] {
            let a = amplitude(&left, alias);
            assert!(
                a < fundamental / 1000.0,
                "alias at {alias:.0} Hz: {a} against {fundamental}"
            );
        }
    }

    #[test]
    fn an_envelope_write_wraps_the_volume() {
        // Falling at full volume, then turned to rise: 15 + 2, then 16 - 17.
        let mut e = Envelope::default();
        e.write(0xF1, false);
        e.trigger();
        e.write(0x09, true);
        assert_eq!(e.volume, 15);
    }
    /// Random numbers (xorshift).
    pub(crate) fn random(seed: &mut u32) -> u32 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 17;
        *seed ^= *seed << 5;
        *seed
    }

    /// Running long quiet spans in one go gives what mixing afresh at every
    /// 4-cycle step does, whatever the registers hold.
    #[test]
    fn quiet_spans_miss_no_change() {
        for (seed, cgb) in [(1, true), (2, true), (3, false), (4, false)] {
            let mut seed = seed;
            let (mut spans, mut steps) = (Apu::new(cgb, 0), Apu::new(cgb, 0));
            let mut sounds = 0;
            for turn in 0..6000 {
                let r = random(&mut seed);
                // Mostly the channels' own registers; power off now and then.
                let addr = match r % 32 {
                    0 if turn % 8 == 0 => 0xFF26,
                    0..=5 => 0xFF30 + (r >> 8 & 15) as u16,
                    6 => 0xFF25,
                    _ => 0xFF10 + (r >> 8) as u16 % 0x16,
                };
                let v = match addr {
                    0xFF14 | 0xFF19 | 0xFF1E | 0xFF23 if r & 32 != 0 => (r >> 16) as u8 | 0x87,
                    0xFF26 => (r >> 16) as u8 | ((turn & 8) as u8 * 16),
                    _ => (r >> 16) as u8,
                };
                spans.write(addr, v);
                steps.write(addr, v);
                if r >> 24 == 0 {
                    let set = r & 1 != 0;
                    spans.div_reset(set);
                    steps.div_reset(set);
                }
                let cycles = random(&mut seed) % [40, 400, 4000, 40000][r as usize >> 5 & 3];
                spans.tick(cycles);
                spans.catch_up();
                for _ in 0..cycles {
                    steps.step(1);
                    steps.mix_cache = None;
                }
                for addr in (0xFF10..=0xFF3F).chain([0xFF76, 0xFF77]) {
                    let read = |a: &Apu| match addr {
                        0xFF76.. => a.read_pcm(addr),
                        _ => a.read(addr),
                    };
                    assert_eq!(read(&spans), read(&steps), "turn {turn}: {addr:x}");
                }
                sounds += (spans.mix_cache != Some([0.0; 2])) as u32;
                let bits = |a: &Apu| a.samples.iter().map(|s| s.to_bits()).collect::<Vec<_>>();
                assert_eq!(bits(&spans), bits(&steps), "turn {turn}");
                spans.samples.clear();
                steps.samples.clear();
            }
            assert!(sounds > 3000, "mostly silent ({sounds})");
        }
    }
}
