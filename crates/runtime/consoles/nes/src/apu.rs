//! The NES sound chip (the APU of the 2A03, NTSC, and the 2A07, PAL): two
//! pulse channels, a triangle, a noise channel, the delta modulation (DMC)
//! sample channel, and the frame counter that clocks their envelopes and
//! lengths and can raise an IRQ.
//!
//! The APU is caught up lazily ([`Apu::run_to`]) and jumps from one change of
//! what the channels put out to the next: silent ones don't hold it up. Output
//! is the hardware's non-linear mix, averaged over each output sample, then
//! high-passed like the console's output stage.

use crate::cart::Cartridge;
use crate::region::Region;

pub const SAMPLE_RATE: u32 = 48_000;

const LENGTHS: [u8; 32] = [
    10, 254, 20, 2, 40, 4, 80, 6, 160, 8, 60, 10, 14, 12, 26, 14, 12, 16, 24, 18, 48, 20, 96, 22,
    192, 24, 72, 26, 16, 28, 32, 30,
];

/// What the frame counter does at a time, in CPU cycles since it was reset:
/// (time, quarter frame, half frame, IRQ, end of sequence).
type FrameEvent = (u64, bool, bool, bool, bool);

/// The numbers that differ between regions.
struct Rates {
    cpu_hz: u64,
    /// CPU cycles, by the value written to $400E and $4010.
    noise: [u16; 16],
    dmc: [u16; 16],
    four_steps: [FrameEvent; 6],
    five_steps: [FrameEvent; 5],
}

const NTSC: Rates = Rates {
    cpu_hz: Region::Ntsc.cpu_hz(),
    noise: [
        4, 8, 16, 32, 64, 96, 128, 160, 202, 254, 380, 508, 762, 1016, 2034, 4068,
    ],
    dmc: [
        428, 380, 340, 320, 286, 254, 226, 214, 190, 160, 142, 128, 106, 84, 72, 54,
    ],
    // The IRQ flag is set on three cycles in a row.
    four_steps: [
        (7457, true, false, false, false),
        (14913, true, true, false, false),
        (22371, true, false, false, false),
        (29828, false, false, true, false),
        (29829, true, true, true, false),
        (29830, false, false, true, true),
    ],
    five_steps: [
        (7457, true, false, false, false),
        (14913, true, true, false, false),
        (22371, true, false, false, false),
        (37281, true, true, false, false),
        (37282, false, false, false, true),
    ],
};

const PAL: Rates = Rates {
    cpu_hz: Region::Pal.cpu_hz(),
    noise: [
        4, 8, 14, 30, 60, 88, 118, 148, 188, 236, 354, 472, 708, 944, 1890, 3778,
    ],
    dmc: [
        398, 354, 316, 298, 276, 236, 210, 198, 176, 148, 132, 118, 98, 78, 66, 50,
    ],
    four_steps: [
        (8313, true, false, false, false),
        (16627, true, true, false, false),
        (24939, true, false, false, false),
        (33252, false, false, true, false),
        (33253, true, true, true, false),
        (33254, false, false, true, true),
    ],
    five_steps: [
        (8313, true, false, false, false),
        (16627, true, true, false, false),
        (24939, true, false, false, false),
        (41565, true, true, false, false),
        (41566, false, false, false, true),
    ],
};
const DUTIES: [u8; 4] = [0b0100_0000, 0b0110_0000, 0b0111_1000, 0b1001_1111];

#[derive(Default)]
struct Envelope {
    start: bool,
    loop_: bool,
    constant: bool,
    period: u8,
    divider: u8,
    decay: u8,
}

impl Envelope {
    fn write(&mut self, v: u8) {
        self.loop_ = v & 0x20 != 0;
        self.constant = v & 0x10 != 0;
        self.period = v & 0x0F;
    }

    fn clock(&mut self) {
        if self.start {
            self.start = false;
            self.decay = 15;
            self.divider = self.period;
        } else if self.divider == 0 {
            self.divider = self.period;
            if self.decay > 0 {
                self.decay -= 1;
            } else if self.loop_ {
                self.decay = 15;
            }
        } else {
            self.divider -= 1;
        }
    }

    fn volume(&self) -> u8 {
        if self.constant {
            self.period
        } else {
            self.decay
        }
    }
}

/// Run a timer that starts again from `period` when it runs out for `n`
/// cycles. Returns how many times it ran out.
pub(crate) fn count_down(timer: &mut u64, n: u64, period: u64) -> u64 {
    // It has yet to be set when the console starts.
    let first = (*timer).max(1);
    if n < first {
        *timer -= n;
        return 0;
    }
    let past = n - first;
    *timer = period - past % period;
    1 + past / period
}

#[derive(Default)]
struct Pulse {
    second: bool,
    /// An MMC5's, which has no sweep to silence it.
    mmc5: bool,
    enabled: bool,
    duty: u8,
    step: u8,
    env: Envelope,
    length: u8,
    period: u16,
    /// CPU cycles until the sequencer steps.
    timer: u64,
    sweep_on: bool,
    sweep_period: u8,
    sweep_negate: bool,
    sweep_shift: u8,
    sweep_reload: bool,
    sweep_divider: u8,
}

impl Pulse {
    fn target(&self) -> u16 {
        let delta = self.period >> self.sweep_shift;
        if self.sweep_negate {
            // Pulse 1 negates with ones' complement, pulse 2 with two's.
            self.period
                .saturating_sub(delta)
                .saturating_sub(if self.second { 0 } else { 1 })
        } else {
            self.period + delta
        }
    }

    fn muted(&self) -> bool {
        self.period < 8 || self.target() > 0x7FF
    }

    fn silent(&self) -> bool {
        self.length == 0 || self.env.volume() == 0 || !self.mmc5 && self.muted()
    }

    /// The duty cycle from the current step on, from the top bit down.
    fn wave(&self) -> u8 {
        DUTIES[self.duty as usize].rotate_left(self.step as u32)
    }

    fn output(&self) -> u8 {
        if self.silent() || self.wave() & 0x80 == 0 {
            0
        } else {
            self.env.volume()
        }
    }

    fn cycle_period(&self) -> u64 {
        (self.period as u64 + 1) * 2
    }

    /// CPU cycles its output stays as it is, if nothing but the sequencer
    /// changes it.
    fn holds(&self) -> u64 {
        if self.silent() {
            return u64::MAX;
        }
        let wave = self.wave();
        let same = wave.leading_ones().max(wave.leading_zeros()) as u64;
        self.timer.max(1) + (same - 1) * self.cycle_period()
    }

    fn advance(&mut self, n: u64) {
        let period = self.cycle_period();
        let steps = count_down(&mut self.timer, n, period);
        self.step = (self.step as u64 + steps) as u8 & 7;
    }

    fn clock_sweep(&mut self) {
        if self.sweep_divider == 0 && self.sweep_on && self.sweep_shift > 0 && !self.muted() {
            self.period = self.target();
        }
        if self.sweep_divider == 0 || self.sweep_reload {
            self.sweep_divider = self.sweep_period;
            self.sweep_reload = false;
        } else {
            self.sweep_divider -= 1;
        }
    }

    fn write(&mut self, reg: u16, v: u8) {
        match reg & 3 {
            0 => {
                self.duty = v >> 6;
                self.env.write(v);
            }
            1 => {
                self.sweep_on = v & 0x80 != 0;
                self.sweep_period = (v >> 4) & 7;
                self.sweep_negate = v & 0x08 != 0;
                self.sweep_shift = v & 7;
                self.sweep_reload = true;
            }
            2 => self.period = (self.period & 0x700) | v as u16,
            _ => {
                self.period = (self.period & 0xFF) | ((v as u16 & 7) << 8);
                if self.enabled {
                    self.length = LENGTHS[(v >> 3) as usize];
                }
                self.step = 0;
                self.env.start = true;
            }
        }
    }
}

#[derive(Default)]
struct Triangle {
    enabled: bool,
    control: bool,
    linear_reload_value: u8,
    linear: u8,
    linear_reload: bool,
    length: u8,
    period: u16,
    timer: u64,
    step: u8,
}

impl Triangle {
    fn output(&self) -> u8 {
        if self.step < 16 {
            15 - self.step
        } else {
            self.step - 16
        }
    }

    fn running(&self) -> bool {
        self.length > 0 && self.linear > 0
    }

    fn clock_linear(&mut self) {
        if self.linear_reload {
            self.linear = self.linear_reload_value;
        } else if self.linear > 0 {
            self.linear -= 1;
        }
        if !self.control {
            self.linear_reload = false;
        }
    }
}

struct Noise {
    enabled: bool,
    env: Envelope,
    length: u8,
    mode: bool,
    period: u16,
    timer: u64,
    lfsr: u16,
}

impl Noise {
    fn silent(&self) -> bool {
        self.length == 0 || self.env.volume() == 0
    }

    fn output(&self) -> u8 {
        if self.silent() || self.lfsr & 1 != 0 {
            0
        } else {
            self.env.volume()
        }
    }

    /// As [`Pulse::holds`].
    fn holds(&self) -> u64 {
        if self.silent() {
            return u64::MAX;
        }
        // Its low bit is what is put out, and the others follow.
        let same = self.lfsr.trailing_ones().max(self.lfsr.trailing_zeros());
        self.timer.max(1) + (same as u64 - 1) * self.period as u64
    }

    fn advance(&mut self, n: u64) {
        let mut steps = count_down(&mut self.timer, n, self.period as u64);
        let other = if self.mode { 6 } else { 1 };
        while steps > 0 {
            // As many at once as the bits they need are there for.
            let k = steps.min(15 - other);
            let fb = (self.lfsr ^ (self.lfsr >> other)) & ((1 << k) - 1);
            self.lfsr = (self.lfsr >> k) | (fb << (15 - k));
            steps -= k;
        }
    }
}

#[derive(Default)]
struct Dmc {
    irq_enabled: bool,
    loop_: bool,
    rate: u16,
    timer: u64,
    level: u8,
    sample_addr: u16,
    sample_len: u16,
    addr: u16,
    remaining: u16,
    buffer: Option<u8>,
    shift: u8,
    bits: u8,
    silent: bool,
}

impl Dmc {
    fn restart(&mut self) {
        self.addr = self.sample_addr;
        self.remaining = self.sample_len;
    }
}

/// The MMC5's own channels ($5000-$5015): two more pulses, and a level the
/// CPU sets. From NESdev's wiki, <https://www.nesdev.org/wiki/MMC5_audio>.
pub struct Mmc5Sound {
    pulses: [Pulse; 2],
    /// CPU cycles until the envelopes and lengths are clocked.
    timer: u64,
    level: u8,
    /// The level is set by what the CPU reads instead, which isn't done.
    read_mode: bool,
    irq_enabled: bool,
    /// When a level of 0 was written (CPU cycle), until $5010 is read.
    irq: Option<u64>,
}

impl Default for Mmc5Sound {
    fn default() -> Self {
        let pulse = || Pulse {
            mmc5: true,
            ..Pulse::default()
        };
        Mmc5Sound {
            pulses: [pulse(), pulse()],
            timer: Self::FRAME,
            level: 0,
            read_mode: false,
            irq_enabled: false,
            irq: None,
        }
    }
}

impl Mmc5Sound {
    /// CPU cycles between clocks of the envelopes and lengths, about 241 a
    /// second, whatever $4017 has the console's own do.
    const FRAME: u64 = 7424;
}

impl Expansion for Mmc5Sound {
    /// What is written at $5000-$5015.
    fn takes(&self, addr: u16) -> bool {
        (0x5000..0x5100).contains(&addr)
    }

    fn read(&mut self, addr: u16) -> Option<u8> {
        match addr {
            0x5010 => {
                let irq = self.irq.take().is_some();
                Some(((irq && self.irq_enabled) as u8) << 7)
            }
            0x5015 => {
                let on = |p: &Pulse| (p.length > 0) as u8;
                Some(on(&self.pulses[0]) | on(&self.pulses[1]) << 1)
            }
            _ => None,
        }
    }

    fn write(&mut self, addr: u16, v: u8, cycle: u64) {
        match addr {
            0x5001 | 0x5005 => {}
            0x5000..=0x5007 => self.pulses[addr as usize >> 2 & 1].write(addr, v),
            0x5010 => {
                self.read_mode = v & 1 != 0;
                self.irq_enabled = v & 0x80 != 0;
                self.irq = self.irq.map(|_| cycle);
            }
            0x5011 if self.read_mode => {}
            // The level stays as it is.
            0x5011 if v == 0 => self.irq = self.irq.or(Some(cycle)),
            0x5011 => {
                self.level = v;
                self.irq = None;
            }
            0x5015 => {
                for (i, p) in self.pulses.iter_mut().enumerate() {
                    p.enabled = v >> i & 1 != 0;
                    if !p.enabled {
                        p.length = 0;
                    }
                }
            }
            _ => {}
        }
    }
    fn irq_at(&self) -> Option<u64> {
        self.irq.filter(|_| self.irq_enabled)
    }

    fn holds(&self) -> u64 {
        let [a, b] = &self.pulses;
        self.timer.min(a.holds()).min(b.holds())
    }

    fn advance(&mut self, n: u64) {
        for p in &mut self.pulses {
            p.advance(n);
        }
        self.timer -= n;
        if self.timer == 0 {
            self.timer = Self::FRAME;
            for p in &mut self.pulses {
                p.env.clock();
                if p.length > 0 && !p.env.loop_ {
                    p.length -= 1;
                }
            }
        }
    }

    /// Its channels are as loud as the console's, the wrong way up. The level
    /// is as loud as the DMC's at the DMC's loudest, and goes on to twice that.
    fn output(&self, mixer: &Mixer) -> f32 {
        let [a, b] = &self.pulses;
        let level = self.level as f32 * (mixer.tnd[127] / 127.0);
        -(mixer.pulse[(a.output() + b.output()) as usize] + level)
    }
}

/// A cartridge's own channels, mixed with the console's.
pub trait Expansion {
    /// Whether it has a register at `addr`.
    fn takes(&self, addr: u16) -> bool;

    /// CPU write to one, on CPU cycle `cycle`.
    fn write(&mut self, addr: u16, v: u8, cycle: u64);

    /// CPU read of one. `None` is open bus.
    fn read(&mut self, _addr: u16) -> Option<u8> {
        None
    }

    /// CPU cycles its output stays as it is, if nothing is written.
    fn holds(&self) -> u64;

    fn advance(&mut self, n: u64);

    fn output(&self, mixer: &Mixer) -> f32;

    /// When it raised its IRQ (CPU cycle), while it stays raised.
    fn irq_at(&self) -> Option<u64> {
        None
    }

    /// RAM of its own that a cartridge's battery keeps, and whether the CPU
    /// has written it.
    fn save(&mut self) -> Option<(&mut [u8], &mut bool)> {
        None
    }
}

/// What the console's channels put out, by the sum of their levels.
pub struct Mixer {
    /// The two pulses.
    pub pulse: [f32; 31],
    /// The triangle's three times, the noise's twice, and the DMC's.
    pub tnd: Vec<f32>,
}

impl Mixer {
    /// The console's pulse at its loudest, to measure other channels by.
    pub fn loudest_pulse(&self) -> f32 {
        self.pulse[15]
    }
}

pub struct Apu {
    rates: &'static Rates,
    /// The cartridge's own channels, on a board that has some.
    pub expansion: Option<Box<dyn Expansion>>,
    p1: Pulse,
    p2: Pulse,
    tri: Triangle,
    noise: Noise,
    dmc: Dmc,
    five_step: bool,
    irq_inhibit: bool,
    /// Frame counter position, in CPU cycles since it was reset.
    frame_pos: u64,
    /// A $4017 write takes effect a few cycles later: (when, value).
    pending_4017: Option<(u64, u8)>,
    /// When the frame IRQ flag was set (CPU cycle), while it stays set.
    frame_irq: Option<u64>,
    /// When the DMC IRQ flag was set (CPU cycle), while it stays set.
    dmc_irq: Option<u64>,
    /// CPU cycles the APU has run to.
    pub cycles: u64,
    /// Cycles the CPU lost to DMC sample fetches, for the machine to add.
    pub stall: u64,
    sample_clock: u64,
    acc: f64,
    acc_n: u64,
    hp90: (f32, f32),
    hp440: (f32, f32),
    /// Mono samples produced since the last [`Apu::take_samples`].
    pub samples: Vec<f32>,
    mixer: Mixer,
}

impl Default for Apu {
    fn default() -> Self {
        Self::new()
    }
}

impl Apu {
    pub fn new() -> Self {
        Apu::of(Region::Ntsc)
    }

    /// The chip of a console from `region`.
    pub fn of(region: Region) -> Self {
        let rates = match region {
            Region::Ntsc => &NTSC,
            Region::Pal => &PAL,
        };
        let pulse = std::array::from_fn(|n| {
            if n == 0 {
                0.0
            } else {
                95.52 / (8128.0 / n as f32 + 100.0)
            }
        });
        let tnd = (0..203)
            .map(|n| {
                if n == 0 {
                    0.0
                } else {
                    163.67 / (24329.0 / n as f32 + 100.0)
                }
            })
            .collect();
        Apu {
            rates,
            expansion: None,
            p1: Pulse::default(),
            p2: Pulse {
                second: true,
                ..Pulse::default()
            },
            tri: Triangle::default(),
            noise: Noise {
                enabled: false,
                env: Envelope::default(),
                length: 0,
                mode: false,
                period: rates.noise[0],
                timer: 0,
                lfsr: 1,
            },
            dmc: Dmc {
                rate: rates.dmc[0],
                silent: true,
                bits: 8,
                ..Dmc::default()
            },
            five_step: false,
            irq_inhibit: false,
            frame_pos: 0,
            pending_4017: None,
            frame_irq: None,
            dmc_irq: None,
            cycles: 0,
            stall: 0,
            sample_clock: 0,
            acc: 0.0,
            acc_n: 0,
            hp90: (0.0, 0.0),
            hp440: (0.0, 0.0),
            samples: Vec::with_capacity(1024),
            mixer: Mixer { pulse, tnd },
        }
    }

    /// Whether an IRQ could be raised without a register access, so the CPU
    /// must keep the APU caught up to see it on time.
    pub fn may_irq(&self) -> bool {
        (!self.irq_inhibit && !self.five_step) || (self.dmc.irq_enabled && self.dmc.remaining > 0)
    }

    /// The CPU cycle of the next DMC sample fetch (which stalls the CPU), or
    /// `u64::MAX` if none is coming.
    pub fn next_fetch(&self) -> u64 {
        let d = &self.dmc;
        if d.remaining == 0 {
            return u64::MAX;
        }
        // The fetch follows the output unit taking the buffer, when its bit count runs out.
        self.cycles + d.timer.max(1) + (d.bits as u64 - 1) * d.rate as u64
    }

    /// No APU IRQ can be raised before this CPU cycle (a lower bound).
    pub fn next_irq_bound(&self) -> u64 {
        let mut t = u64::MAX;
        if !self.irq_inhibit && !self.five_step {
            // Set three cycles in a row; read-clears among them can see it set again.
            let first = self.rates.four_steps[3].0;
            t = self.cycles + first.saturating_sub(self.frame_pos);
            if let Some((at, _)) = self.pending_4017 {
                t = t.min(at);
            }
        }
        let d = &self.dmc;
        if d.irq_enabled && d.remaining > 0 && !d.loop_ {
            // The last byte cannot be fetched sooner than one output unit per byte.
            let bytes = d.remaining as u64 - 1;
            t = t.min(self.next_fetch().saturating_add(bytes * 8 * d.rate as u64));
        }
        t
    }

    /// When the APU's IRQ output went high (CPU cycle), if it is high, or
    /// that of the cartridge's channels.
    pub fn irq_at(&self) -> Option<u64> {
        let first = |a: Option<u64>, b: Option<u64>| match (a, b) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        let own = first(self.frame_irq, self.dmc_irq);
        match &self.expansion {
            Some(s) => first(own, s.irq_at()),
            None => own,
        }
    }

    pub fn read_status(&mut self) -> u8 {
        let v = (self.p1.length > 0) as u8
            | ((self.p2.length > 0) as u8) << 1
            | ((self.tri.length > 0) as u8) << 2
            | ((self.noise.length > 0) as u8) << 3
            | ((self.dmc.remaining > 0) as u8) << 4
            | (self.frame_irq.is_some() as u8) << 6
            | (self.dmc_irq.is_some() as u8) << 7;
        self.frame_irq = None;
        v
    }

    pub fn write(&mut self, addr: u16, v: u8, cart: &Cartridge) {
        match addr {
            0x4000..=0x4003 => self.p1.write(addr, v),
            0x4004..=0x4007 => self.p2.write(addr, v),
            0x4008 => {
                self.tri.control = v & 0x80 != 0;
                self.tri.linear_reload_value = v & 0x7F;
            }
            0x400A => self.tri.period = (self.tri.period & 0x700) | v as u16,
            0x400B => {
                self.tri.period = (self.tri.period & 0xFF) | ((v as u16 & 7) << 8);
                if self.tri.enabled {
                    self.tri.length = LENGTHS[(v >> 3) as usize];
                }
                self.tri.linear_reload = true;
            }
            0x400C => self.noise.env.write(v),
            0x400E => {
                self.noise.mode = v & 0x80 != 0;
                self.noise.period = self.rates.noise[(v & 0x0F) as usize];
            }
            0x400F => {
                if self.noise.enabled {
                    self.noise.length = LENGTHS[(v >> 3) as usize];
                }
                self.noise.env.start = true;
            }
            0x4010 => {
                self.dmc.irq_enabled = v & 0x80 != 0;
                self.dmc.loop_ = v & 0x40 != 0;
                self.dmc.rate = self.rates.dmc[(v & 0x0F) as usize];
                if !self.dmc.irq_enabled {
                    self.dmc_irq = None;
                }
            }
            0x4011 => self.dmc.level = v & 0x7F,
            0x4012 => self.dmc.sample_addr = 0xC000 | (v as u16) << 6,
            0x4013 => self.dmc.sample_len = (v as u16) << 4 | 1,
            0x4015 => {
                self.p1.enabled = v & 1 != 0;
                self.p2.enabled = v & 2 != 0;
                self.tri.enabled = v & 4 != 0;
                self.noise.enabled = v & 8 != 0;
                if !self.p1.enabled {
                    self.p1.length = 0;
                }
                if !self.p2.enabled {
                    self.p2.length = 0;
                }
                if !self.tri.enabled {
                    self.tri.length = 0;
                }
                if !self.noise.enabled {
                    self.noise.length = 0;
                }
                self.dmc_irq = None;
                if v & 0x10 == 0 {
                    self.dmc.remaining = 0;
                } else if self.dmc.remaining == 0 {
                    self.dmc.restart();
                    // An empty buffer is filled at once.
                    self.dmc_fetch(cart);
                }
            }
            0x4017 => {
                // Takes effect 3 or 4 cycles later, depending on the cycle's parity.
                let delay = if self.cycles & 1 == 0 { 3 } else { 4 };
                self.pending_4017 = Some((self.cycles + delay, v));
                self.irq_inhibit = v & 0x40 != 0;
                if self.irq_inhibit {
                    self.frame_irq = None;
                }
            }
            _ => {}
        }
    }

    fn quarter_frame(&mut self) {
        self.p1.env.clock();
        self.p2.env.clock();
        self.noise.env.clock();
        self.tri.clock_linear();
    }

    fn half_frame(&mut self) {
        for (len, halt) in [
            (&mut self.p1.length, self.p1.env.loop_),
            (&mut self.p2.length, self.p2.env.loop_),
            (&mut self.tri.length, self.tri.control),
            (&mut self.noise.length, self.noise.env.loop_),
        ] {
            if *len > 0 && !halt {
                *len -= 1;
            }
        }
        self.p1.clock_sweep();
        self.p2.clock_sweep();
    }

    fn frame_events(&self) -> &'static [FrameEvent] {
        if self.five_step {
            &self.rates.five_steps
        } else {
            &self.rates.four_steps
        }
    }

    fn frame_step(&mut self) {
        let Some(&(_, q, h, irq, end)) = self.frame_events().iter().find(|e| e.0 == self.frame_pos)
        else {
            return;
        };
        if q {
            self.quarter_frame();
        }
        if h {
            self.half_frame();
        }
        if irq && !self.irq_inhibit {
            self.frame_irq.get_or_insert(self.cycles);
        }
        if end {
            self.frame_pos = 0;
        }
    }

    /// CPU cycles until the frame counter next does something.
    fn to_frame_step(&self) -> u64 {
        self.frame_events()
            .iter()
            .map(|e| e.0)
            .filter(|&p| p > self.frame_pos)
            .map(|p| p - self.frame_pos)
            .min()
            .unwrap_or(1)
    }

    fn dmc_clock(&mut self, cart: &Cartridge) {
        let d = &mut self.dmc;
        if !d.silent {
            if d.shift & 1 != 0 {
                if d.level <= 125 {
                    d.level += 2;
                }
            } else if d.level >= 2 {
                d.level -= 2;
            }
            d.shift >>= 1;
        }
        d.bits -= 1;
        if d.bits == 0 {
            d.bits = 8;
            match d.buffer.take() {
                Some(b) => {
                    d.silent = false;
                    d.shift = b;
                }
                None => d.silent = true,
            }
        }
        self.dmc_fetch(cart);
    }

    /// Refill the DMC's sample buffer from memory when it is empty.
    fn dmc_fetch(&mut self, cart: &Cartridge) {
        let d = &mut self.dmc;
        if d.buffer.is_some() || d.remaining == 0 {
            return;
        }
        d.buffer = Some(cart.cpu_read(d.addr).unwrap_or(0));
        self.stall += 4;
        d.addr = if d.addr == 0xFFFF { 0x8000 } else { d.addr + 1 };
        d.remaining -= 1;
        if d.remaining == 0 {
            if d.loop_ {
                d.restart();
            } else if d.irq_enabled && self.dmc_irq.is_none() {
                self.dmc_irq = Some(self.cycles);
            }
        }
    }

    fn mix(&self) -> f32 {
        let p = (self.p1.output() + self.p2.output()) as usize;
        let tnd = 3 * self.tri.output() as usize
            + 2 * self.noise.output() as usize
            + self.dmc.level as usize;
        let own = self.mixer.pulse[p] + self.mixer.tnd[tnd];
        match &self.expansion {
            Some(s) => own + s.output(&self.mixer),
            None => own,
        }
    }

    /// Catch up to CPU cycle `to`.
    pub fn run_to(&mut self, to: u64, cart: &Cartridge) {
        while self.cycles < to {
            if let Some((at, v)) = self.pending_4017
                && at <= self.cycles
            {
                self.pending_4017 = None;
                self.five_step = v & 0x80 != 0;
                self.frame_pos = 0;
                if self.five_step {
                    self.quarter_frame();
                    self.half_frame();
                }
            }
            // Cycles until something changes.
            let to_frame_step = self.to_frame_step();
            let mut n = (to - self.cycles).min(to_frame_step);
            if let Some((at, _)) = self.pending_4017 {
                n = n.min(at - self.cycles);
            }
            n = n.min(self.p1.holds()).min(self.p2.holds());
            if self.tri.running() && self.tri.period >= 2 {
                n = n.min(self.tri.timer.max(1));
            }
            n = n.min(self.noise.holds()).min(self.dmc.timer.max(1));
            if let Some(s) = &self.expansion {
                n = n.min(s.holds());
            }

            self.put_out(n);
            self.cycles += n;
            self.frame_pos += n;

            self.p1.advance(n);
            self.p2.advance(n);
            if self.tri.timer <= n {
                // The timer counts on while the sequencer is stopped, when `n`
                // can run past several reloads: keep its phase, so the
                // waveform picks up where it would however time is split.
                let reload = self.tri.period as u64 + 1;
                self.tri.timer = reload - (n - self.tri.timer) % reload;
                if self.tri.running() && self.tri.period >= 2 {
                    self.tri.step = (self.tri.step + 1) & 31;
                }
            } else {
                self.tri.timer -= n;
            }
            self.noise.advance(n);
            if let Some(s) = &mut self.expansion {
                s.advance(n);
            }
            if self.dmc.timer <= n {
                self.dmc.timer = self.dmc.rate as u64;
                self.dmc_clock(cart);
            } else {
                self.dmc.timer -= n;
            }
            if n == to_frame_step {
                self.frame_step();
            }
        }
    }

    /// Put out what the channels now do for `n` cycles.
    fn put_out(&mut self, mut n: u64) {
        let mix = self.mix() as f64;
        let hz = self.rates.cpu_hz;
        while n > 0 {
            let to_sample = (hz - self.sample_clock).div_ceil(SAMPLE_RATE as u64);
            let k = n.min(to_sample);
            n -= k;
            // This is exact, so it doesn't matter how time is split.
            self.acc += mix * k as f64;
            self.acc_n += k;
            self.sample_clock += k * SAMPLE_RATE as u64;
            if self.sample_clock >= hz {
                self.sample_clock -= hz;
                let s = (self.acc / self.acc_n as f64) as f32;
                self.acc = 0.0;
                self.acc_n = 0;
                // The console's output stage: high-pass filters at 90 Hz and 440 Hz.
                let hp = |state: &mut (f32, f32), x: f32, k: f32| {
                    let y = k * (state.1 + x - state.0);
                    *state = (x, y);
                    y
                };
                let a = hp(&mut self.hp90, s, 0.988_35);
                let b = hp(&mut self.hp440, a, 0.945_03);
                self.samples.push(b);
            }
        }
    }

    pub fn take_samples(&mut self) -> Vec<f32> {
        std::mem::take(&mut self.samples)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn mixer() -> Mixer {
        Apu::new().mixer
    }

    /// What `sound` puts out on each of the next `n` cycles.
    pub(crate) fn play(sound: &mut dyn Expansion, mixer: &Mixer, n: u64) -> Vec<f32> {
        let each = |_| {
            let v = sound.output(mixer);
            sound.advance(1);
            v
        };
        (0..n).map(each).collect()
    }

    /// Check that a cartridge's channels put out the same when only the
    /// changes they say are coming are looked at as when every cycle is,
    /// whatever a game may write. `write` makes a write of a random number.
    pub(crate) fn no_change_is_missed_by(
        new: impl Fn() -> Box<dyn Expansion>,
        write: impl Fn(u32) -> (u16, u8),
    ) {
        let mixer = mixer();
        let (mut each, mut jumps) = (new(), new());
        let mut seed = 0x2545_F491u32;
        let mut loudest = 0f32;
        for i in 0..3000 {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            let (addr, v) = write(seed >> 4);
            for sound in [&mut each, &mut jumps] {
                sound.write(addr, v, 0);
            }
            let n = [3, 40, 700, 9000][seed as usize & 3] + (seed >> 2 & 3) as u64;
            let wanted = play(each.as_mut(), &mixer, n);
            let mut seen = Vec::new();
            while seen.len() < wanted.len() {
                let left = (wanted.len() - seen.len()) as u64;
                let k = jumps.holds().min(left);
                assert_ne!(k, 0);
                seen.resize(seen.len() + k as usize, jumps.output(&mixer));
                jumps.advance(k);
            }
            assert!(seen == wanted, "after write {i}, of {v:x} at {addr:x}");
            loudest = wanted.iter().fold(loudest, |a, v| a.max(v.abs()));
        }
        assert!(loudest > 0.1);
    }

    /// Run `apu` to `to`, catching up `step` cycles at a time, as a CPU
    /// that syncs it at every instruction does.
    fn run_in_steps(apu: &mut Apu, cart: &Cartridge, to: u64, step: u64) {
        while apu.cycles < to {
            apu.run_to((apu.cycles + step).min(to), cart);
        }
    }

    #[test]
    fn output_does_not_depend_on_how_time_is_split() {
        let mut rom = b"NES\x1a\x01\x01".to_vec();
        rom.resize(16 + 0x4000 + 0x2000, 0);
        let cart = Cartridge::new(&rom).unwrap();
        // The triangle stopped (no length) with a period shorter than a
        // sample, so catching up in one go runs past its reloads, then
        // playing again; a pulse and slow noise playing throughout.
        let script: [(u64, u16, u8); 9] = [
            (0, 0x4015, 0x0F),
            (10, 0x4000, 0xBF),
            (20, 0x4002, 0x55),
            (30, 0x4003, 0x01),
            (40, 0x400C, 0x3F),
            (50, 0x400E, 0x0F),
            (60, 0x400A, 0x08),
            (20_000, 0x4008, 0xFF),
            (20_010, 0x400B, 0x08),
        ];
        let run = |step: u64| {
            let mut apu = Apu::new();
            for &(at, addr, v) in &script {
                run_in_steps(&mut apu, &cart, at, step);
                apu.write(addr, v, &cart);
            }
            run_in_steps(&mut apu, &cart, 60_000, step);
            apu.take_samples()
        };
        let whole = run(u64::MAX / 2);
        assert!(!whole.is_empty());
        for step in [1, 3, 7, 113] {
            assert_eq!(run(step), whole, "catching up {step} cycles at a time");
        }
    }

    /// The quietest note is still one, until the frame counter ends it.
    #[test]
    fn a_quiet_note_is_heard_until_its_length_runs_out() {
        let mut rom = b"NES\x1a\x01\x01".to_vec();
        rom.resize(16 + 0x4000 + 0x2000, 0);
        let cart = Cartridge::new(&rom).unwrap();
        // A pulse and the noise, at volume 1 for two half frames.
        for (addr, first, bit) in [
            (0x4000, [0x91, 0, 0x55, 0x18], 1),
            (0x400C, [0x11, 0, 0x03, 0x18], 8),
        ] {
            let mut apu = Apu::new();
            // The output stage settles, then the frame counter starts again.
            apu.run_to(200_000, &cart);
            apu.take_samples();
            apu.write(0x4017, 0, &cart);
            apu.write(0x4015, 0x0F, &cart);
            for (i, v) in first.into_iter().enumerate() {
                apu.write(addr + i as u16, v, &cart);
            }
            apu.run_to(214_000, &cart);
            assert!(
                apu.take_samples().iter().any(|s| s.abs() > 0.001),
                "{addr:x}"
            );
            assert_eq!(apu.read_status() & bit, bit);
            apu.run_to(230_000, &cart);
            assert_eq!(apu.read_status() & bit, 0, "{addr:x}");
        }
    }

    /// Its pulses are the console's, the wrong way up: together, silence.
    #[test]
    fn the_mmc5s_pulses_cancel_the_consoles() {
        let mut rom = b"NES\x1a\x01\x01".to_vec();
        rom.resize(16 + 0x4000 + 0x2000, 0);
        let cart = Cartridge::new(&rom).unwrap();
        let play = |console: bool, mmc5: bool, period: u16| {
            let mut apu = Apu::new();
            apu.expansion = Some(Box::<Mmc5Sound>::default());
            // The triangle's steady level dies away first.
            apu.run_to(200_000, &cart);
            apu.take_samples();
            let writes = [
                (0x15, 1),
                (0, 0xBF),
                (2, period as u8),
                (3, 0x08 | (period >> 8) as u8),
            ];
            for (reg, v) in writes {
                if console {
                    apu.write(0x4000 + reg, v, &cart);
                }
                if mmc5 {
                    apu.expansion.as_mut().unwrap().write(0x5000 + reg, v, 0);
                }
            }
            apu.run_to(400_000, &cart);
            let loudest = apu.take_samples().iter().fold(0f32, |a, s| a.max(s.abs()));
            (loudest * 1000.0) as u32
        };
        assert!(play(true, false, 0x155) > 50);
        assert_eq!(play(false, true, 0x155), play(true, false, 0x155));
        assert_eq!(play(true, true, 0x155), play(false, false, 0));
        // With no sweep, a low note isn't silenced.
        assert!(play(false, true, 0x7FF) > 50);
    }

    #[test]
    fn the_mmc5s_level_interrupts_at_a_zero() {
        let mut s = Mmc5Sound::default();
        s.write(0x5011, 0x80, 5);
        s.write(0x5011, 0, 10);
        assert_eq!((s.level, s.irq_at()), (0x80, None));
        s.write(0x5010, 0x80, 20);
        assert_eq!(s.irq_at(), Some(20));
        assert_eq!(
            (s.read(0x5010), s.irq_at(), s.read(0x5010)),
            (Some(0x80), None, Some(0))
        );
    }

    /// The same, for whatever a game may write.
    #[test]
    fn no_change_is_missed() {
        let mut rom = b"NES\x1a\x01\x01".to_vec();
        rom.resize(16, 0);
        rom.resize(16 + 0x4000 + 0x2000, 0x5A);
        let cart = Cartridge::new(&rom).unwrap();
        let run = |step: u64| {
            let mut apu = Apu::new();
            apu.expansion = Some(Box::<Mmc5Sound>::default());
            let mut seed = 0x2545_F491u32;
            let mut at = 0;
            let mut seen = Vec::new();
            for _ in 0..3000 {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                let (r, v) = (seed >> 8, (seed >> 24) as u8);
                at += [3, 40, 700, 9000][r as usize & 3] + (r >> 2 & 0x1F) as u64;
                run_in_steps(&mut apu, &cart, at, step);
                let (addr, v) = match r >> 7 & 0x1F {
                    a @ 0..=0x13 => (0x4000 + a as u16, v),
                    // Short periods, which have the most to miss.
                    0x14 | 0x15 => (0x4002, v & 0x1F),
                    0x16 => (0x4003, v & 0xF8),
                    0x17 => (0x400E, v & 0x83),
                    0x18 => (0x4017, v),
                    _ => (0x4015, v | 0x0F),
                };
                apu.write(addr, v, &cart);
                // The MMC5's the same way, a little less often.
                let sound = apu.expansion.as_mut().unwrap();
                match r >> 12 & 0x1F {
                    a @ 0..=7 => sound.write(0x5000 + a as u16, v, 0),
                    8 => sound.write(0x5011, v, 0),
                    _ => sound.write(0x5015, v | 3, 0),
                }
                seen.push((apu.p1.step, apu.p1.timer, apu.noise.lfsr, apu.noise.timer));
            }
            (apu.take_samples(), seen)
        };
        let whole = run(u64::MAX / 2);
        assert!(whole.0.iter().any(|s| s.abs() > 0.1));
        for step in [1, 5, 37] {
            assert!(run(step) == whole, "catching up {step} cycles at a time");
        }
    }
}
