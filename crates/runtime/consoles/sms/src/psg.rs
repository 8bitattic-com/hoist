//! The sound chip (PSG): Sega's version of the SN76489, inside the VDP. Three
//! square waves and a noise channel, each with 16 volumes, and on the Game
//! Gear a switch for each channel on each side.

use crate::header::Standard;
use std::sync::LazyLock;

pub const SAMPLE_RATE: u32 = 48_000;

/// CPU T-states between steps of the chip's counters.
const STEP: u32 = 16;

/// How loud each volume is: 2 dB between them, and 15 is off.
static VOLUMES: LazyLock<[f32; 16]> = LazyLock::new(|| {
    let mut v = [0.0; 16];
    for (i, v) in v.iter_mut().enumerate().take(15) {
        *v = 10f32.powf(-0.1 * i as f32) / 4.0;
    }
    v
});

/// Output samples per kernel: how far a step's band-limited edge spreads.
const TAPS: usize = 32;
/// Positions within a sample that steps are placed at.
const PHASES: usize = 64;

/// `KERNEL[p][j]`: how much of a unit step at position `p / PHASES` through
/// the current sample lands in the `j`th sample after it: the difference of a
/// band-limited step (a Blackman-windowed sinc cut off at 19.2 kHz), so each
/// row sums to 1. Output is delayed by `TAPS / 2` samples.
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
        let mut v = [0f64; TAPS];
        for (j, v) in v.iter_mut().enumerate() {
            // Integrate the impulse over the sample's interval.
            let start = j as f64 - half - at;
            *v = (0..SUB)
                .map(|s| impulse(start + (s as f64 + 0.5) / SUB as f64))
                .sum();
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
    /// CPU T-states a second.
    clock_rate: u32,
    /// Position within the current sample, in T-states scaled by
    /// SAMPLE_RATE (below the clock rate).
    clock: u32,
    /// The level being output, per side.
    level: [f32; 2],
    /// Changes still to be added to the coming samples, from `head` on.
    deltas: [[f32; 2]; TAPS],
    head: usize,
    sum: [f32; 2],
    /// What the high-pass filter takes off.
    offset: [f32; 2],
}

impl Output {
    /// The level changes to `level` now.
    fn set_level(&mut self, level: [f32; 2]) {
        if level == self.level {
            return;
        }
        let phase = (self.clock as u64 * PHASES as u64 / self.clock_rate as u64) as usize;
        let delta = [level[0] - self.level[0], level[1] - self.level[1]];
        self.level = level;
        for (j, k) in KERNEL[phase].iter().enumerate() {
            let d = &mut self.deltas[(self.head + j) % TAPS];
            d[0] += delta[0] * k;
            d[1] += delta[1] * k;
        }
    }

    /// Advance by `cycles` T-states, which must not pass more than one
    /// sample, adding the sample if one is complete to `samples`.
    fn advance(&mut self, cycles: u32, samples: &mut Vec<f32>) {
        self.clock += cycles * SAMPLE_RATE;
        if self.clock < self.clock_rate {
            return;
        }
        self.clock -= self.clock_rate;
        let d = std::mem::take(&mut self.deltas[self.head]);
        self.head = (self.head + 1) % TAPS;
        for (i, d) in d.into_iter().enumerate() {
            self.sum[i] += d;
            // The console's output has no direct current either.
            let out = self.sum[i] - self.offset[i];
            self.offset[i] += out * 0.002;
            samples.push(out);
        }
    }

    /// Steps until the next sample, not counting the one that completes it.
    fn steps_to_sample(&self) -> u32 {
        (self.clock_rate - 1 - self.clock) / (STEP * SAMPLE_RATE)
    }
}

pub struct Psg {
    /// Tone periods (10 bits) and, last, the noise control (3 bits).
    periods: [u16; 4],
    /// Attenuations.
    volumes: [u8; 4],
    counters: [u16; 4],
    /// Each tone's output; for noise, the clock its register shifts on.
    high: [bool; 4],
    noise: u16,
    /// The register the last command chose: channel, and whether its volume.
    latch: (usize, bool),
    /// The Game Gear's switches: the left side's channels in the upper half.
    stereo: u8,
    /// T-states not yet run.
    carry: u32,
    out: Output,
    /// Interleaved stereo samples made since the frame started.
    pub samples: Vec<f32>,
}

/// The noise register after it is reset.
const NOISE_START: u16 = 0x8000;

impl Psg {
    pub fn new(standard: Standard) -> Self {
        Psg {
            periods: [0; 4],
            volumes: [0xF; 4],
            counters: [0; 4],
            high: [true; 4],
            noise: NOISE_START,
            latch: (0, false),
            stereo: 0xFF,
            carry: 0,
            out: Output {
                clock_rate: clock_rate(standard),
                clock: 0,
                level: [0.0; 2],
                deltas: [[0.0; 2]; TAPS],
                head: 0,
                sum: [0.0; 2],
                offset: [0.0; 2],
            },
            samples: Vec::with_capacity(2048),
        }
    }

    pub fn write(&mut self, v: u8) {
        let first = v & 0x80 != 0;
        if first {
            self.latch = ((v >> 5 & 3) as usize, v & 0x10 != 0);
        }
        let (channel, volume) = self.latch;
        if volume {
            self.volumes[channel] = v & 0xF;
        } else if channel == 3 {
            self.periods[3] = v as u16 & 7;
            self.noise = NOISE_START;
        } else {
            let p = &mut self.periods[channel];
            *p = if first {
                *p & 0x3F0 | v as u16 & 0xF
            } else {
                *p & 0xF | (v as u16 & 0x3F) << 4
            };
        }
        self.out.set_level(self.mix());
    }

    pub fn write_stereo(&mut self, v: u8) {
        self.stereo = v;
        self.out.set_level(self.mix());
    }

    /// Steps between changes of a channel's output.
    fn reload(&self, channel: usize) -> u16 {
        match channel {
            // The noise's own rates, or the third tone's.
            3 => match self.periods[3] & 3 {
                3 => self.periods[2].max(1),
                rate => 0x10 << rate,
            },
            _ => self.periods[channel].max(1),
        }
    }

    /// The current level, per side.
    fn mix(&self) -> [f32; 2] {
        let mut level = [0.0; 2];
        for i in 0..4 {
            let on = match i {
                3 => self.noise & 1 != 0,
                // Too fast to hear: the output stays high, and games play
                // samples through the volume.
                _ => self.high[i] || self.periods[i] <= 1,
            };
            if on {
                let v = VOLUMES[self.volumes[i] as usize];
                for (side, bit) in [(0, 0x10), (1, 0x01)] {
                    if self.stereo & bit << i != 0 {
                        level[side] += v;
                    }
                }
            }
        }
        level
    }

    /// Advance by `cycles` CPU T-states. The remainder of a step carries over,
    /// so `step(a); step(b)` is the same as `step(a + b)`: compiled code relies
    /// on that to catch the hardware up late.
    pub fn step(&mut self, cycles: u32) {
        self.carry += cycles;
        let mut steps = self.carry / STEP;
        self.carry %= STEP;
        while steps > 0 {
            // Run up to the step where a channel changes, or a sample ends.
            let next = self.counters.iter().min().map_or(0, |&c| c as u32);
            let n = next
                .saturating_sub(1)
                .min(self.out.steps_to_sample())
                .min(steps - 1)
                + 1;
            steps -= n;
            self.out.advance(n * STEP, &mut self.samples);
            let mut changed = false;
            for i in 0..4 {
                self.counters[i] = self.counters[i].saturating_sub(n as u16);
                if self.counters[i] == 0 {
                    self.counters[i] = self.reload(i);
                    self.high[i] = !self.high[i];
                    if i == 3 && self.high[3] {
                        self.shift_noise();
                    }
                    changed = true;
                }
            }
            if changed {
                self.out.set_level(self.mix());
            }
        }
    }

    fn shift_noise(&mut self) {
        let n = self.noise;
        let feedback = if self.periods[3] & 4 != 0 {
            (n ^ n >> 3) & 1
        } else {
            n & 1
        };
        self.noise = n >> 1 | feedback << 15;
    }
}

/// CPU T-states a second.
pub fn clock_rate(standard: Standard) -> u32 {
    match standard {
        Standard::Ntsc => 3_579_545,
        Standard::Pal => 3_546_893,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn playing(writes: &[u8]) -> Psg {
        let mut psg = Psg::new(Standard::Ntsc);
        writes.iter().for_each(|&v| psg.write(v));
        psg
    }

    /// A second of the left side, as a count of its rises.
    fn rises(psg: &mut Psg) -> usize {
        for _ in 0..60 {
            psg.step(clock_rate(Standard::Ntsc) / 60);
        }
        let left: Vec<f32> = psg.samples.iter().step_by(2).copied().collect();
        assert!(left.len().abs_diff(48_000) < 60, "{}", left.len());
        left[4800..]
            .windows(2)
            .filter(|w| w[0] <= 0.0 && w[1] > 0.0)
            .count()
    }

    #[test]
    fn a_tone_has_its_pitch() {
        // Period $0FE is 440 Hz, at full volume.
        let mut psg = playing(&[0x8E, 0x0F, 0x90]);
        let n = rises(&mut psg);
        assert!(n.abs_diff(440 * 9 / 10) <= 1, "{n}");
    }

    #[test]
    fn periodic_noise_is_a_low_tone() {
        // Noise at its middle rate, one pulse every 16 shifts.
        let mut psg = playing(&[0xE1, 0xF0]);
        let n = rises(&mut psg);
        let want = 3_579_545 / 16 / 64 / 16 * 9 / 10;
        assert!(n.abs_diff(want) <= 2, "{n}, not {want}");
    }

    #[test]
    fn steps_can_be_split() {
        let writes = [0x85, 0x03, 0x90, 0xA1, 0x02, 0xB2, 0xE4, 0xF1];
        let (mut a, mut b) = (playing(&writes), playing(&writes));
        a.step(100_000);
        for i in 0.. {
            let n = i % 23;
            if b.samples.len() == a.samples.len() {
                break;
            }
            b.step(n);
        }
        assert_eq!(a.samples, b.samples);
    }

    #[test]
    fn each_side_has_its_switches() {
        let mut psg = playing(&[0x8E, 0x0F, 0x90]);
        psg.write_stereo(0x01);
        psg.step(1_000_000);
        assert!(psg.samples.iter().step_by(2).all(|&s| s == 0.0));
        assert!(psg.samples.iter().skip(1).step_by(2).any(|&s| s > 0.05));
    }
}
