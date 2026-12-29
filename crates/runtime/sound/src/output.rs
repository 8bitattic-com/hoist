//! Band-limited output: a level that changes in steps, as samples.

use std::sync::LazyLock;

/// Samples a second.
pub const SAMPLE_RATE: u32 = 48_000;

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
        sinc * window
    };
    let mut k = [[0f32; TAPS]; PHASES];
    for (p, row) in k.iter_mut().enumerate() {
        let at = p as f64 / PHASES as f64;
        let v: [f64; TAPS] = std::array::from_fn(|j| {
            // Integrate the impulse over the sample's interval.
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

/// Turns a stereo level, which changes in steps, into samples between -1 and
/// 1 without aliasing: each step is added as a band-limited edge.
pub struct Output {
    /// Cycles a second.
    clock_rate: u32,
    /// How much of the level the high-pass filter takes off a sample: the
    /// capacitors before a console's speaker let no direct current through.
    high_pass: f32,
    /// Position within the current sample, in cycles times [`SAMPLE_RATE`]
    /// (below the clock rate).
    clock: u32,
    /// The level being output, per side.
    level: [f32; 2],
    /// Changes still to be added to the coming samples, per side: the next
    /// sample's is at `head`, which is below `TAPS`.
    deltas: [[f32; 2 * TAPS]; 2],
    head: usize,
    sum: [f32; 2],
    /// What the high-pass filter holds back.
    held: [f32; 2],
}

impl Output {
    /// For a chip of `clock_rate` cycles a second (under 2^26), with a
    /// high-pass filter that takes off `high_pass` of the level each sample.
    pub fn new(clock_rate: u32, high_pass: f32) -> Output {
        assert!(clock_rate < 1 << 26);
        Output {
            clock_rate,
            high_pass,
            clock: 0,
            level: [0.0; 2],
            deltas: [[0.0; 2 * TAPS]; 2],
            head: 0,
            sum: [0.0; 2],
            held: [0.0; 2],
        }
    }

    /// The level changes to `level` now.
    #[inline]
    pub fn set_level(&mut self, level: [f32; 2]) {
        if level != self.level {
            self.step_to(level);
        }
    }

    fn step_to(&mut self, level: [f32; 2]) {
        let kernel = &KERNEL[(self.clock * PHASES as u32 / self.clock_rate) as usize];
        for (side, deltas) in self.deltas.iter_mut().enumerate() {
            let delta = level[side] - self.level[side];
            for (d, k) in deltas[self.head..][..TAPS].iter_mut().zip(kernel) {
                *d += delta * k;
            }
        }
        self.level = level;
    }

    /// Advance by `cycles`, adding the samples that complete to `samples`,
    /// left then right.
    #[inline]
    pub fn advance(&mut self, cycles: u32, samples: &mut Vec<f32>) {
        let mut clock = self.clock as u64 + cycles as u64 * SAMPLE_RATE as u64;
        while clock >= self.clock_rate as u64 {
            clock -= self.clock_rate as u64;
            self.sample(samples);
        }
        self.clock = clock as u32;
    }

    fn sample(&mut self, samples: &mut Vec<f32>) {
        for i in 0..2 {
            self.sum[i] += std::mem::take(&mut self.deltas[i][self.head]);
            let out = self.sum[i] - self.held[i];
            self.held[i] = self.sum[i] - out * (1.0 - self.high_pass);
            samples.push(out.clamp(-1.0, 1.0));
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

#[cfg(test)]
mod tests {
    use super::*;

    const HZ: u32 = 3_579_545;

    #[test]
    fn gives_its_rate_however_time_is_split() {
        let play = |cuts: &[u32]| {
            let mut out = Output::new(HZ, 0.004);
            let mut samples = Vec::new();
            for turn in 0..500 {
                out.set_level([(turn % 2) as f32 * 0.5, (turn % 3) as f32 * 0.25]);
                let mut left = HZ / 500;
                for &n in cuts.iter().cycle() {
                    let n = n.min(left);
                    out.advance(n, &mut samples);
                    left -= n;
                    if left == 0 {
                        break;
                    }
                }
            }
            samples
        };
        let whole = play(&[HZ]);
        assert!((whole.len() / 2).abs_diff(SAMPLE_RATE as usize) <= 1);
        assert_eq!(whole, play(&[1, 7, 74, 75, 300]));
    }

    #[test]
    fn a_step_settles_and_fades_and_stays_in_range() {
        let mut out = Output::new(HZ, 0.004);
        let mut samples = Vec::new();
        out.advance(HZ / 100, &mut samples);
        out.set_level([1.0, -0.5]);
        out.advance(HZ, &mut samples);
        let left: Vec<f32> = samples.iter().step_by(2).copied().collect();
        assert!(left[..479].iter().all(|v| v.abs() < 1e-3));
        assert!((left[479 + 40] - 1.0).abs() < 0.15, "{}", left[519]);
        assert!(left.last().unwrap().abs() < 1e-3);
        // An edge overshoots, which is cut off.
        assert_eq!(left.iter().fold(0f32, |p, v| p.max(v.abs())), 1.0);
        let right = samples.iter().skip(1).step_by(2);
        assert!((right.fold(0f32, |p, v| p.min(*v)) + 0.5).abs() < 0.05);
    }

    #[test]
    fn what_is_too_high_to_hear_is_silent() {
        // 111 kHz, at each of its edges' places within a sample.
        let mut out = Output::new(HZ, 0.004);
        let mut samples = Vec::new();
        for turn in 0..HZ / 16 {
            out.set_level([(turn % 2) as f32; 2]);
            out.advance(16, &mut samples);
        }
        let end = &samples[samples.len() / 2..];
        let peak = end.iter().fold(0f32, |p, v| p.max(v.abs()));
        assert!(peak < 0.03, "{peak}");
    }
}
