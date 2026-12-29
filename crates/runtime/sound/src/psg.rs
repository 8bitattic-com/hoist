//! Sega's version of the SN76489, inside the Master System's, Game Gear's and
//! Mega Drive's VDPs: three square waves and a noise, each with 16 volumes.
//!
//! It counts as Nuked-PSG does, which is a model traced from the Mega Drive's
//! chip: counters go up to their period, so a shorter one counts at once, a
//! period of 0 is one of 1, and noise that follows the third tone steps with
//! it.

/// How loud each volume is: 2 dB between them, and 15 is off.
const VOLUMES: [f32; 16] = [
    1.0,
    0.794_328_2,
    0.630_957_3,
    0.501_187_2,
    0.398_107_2,
    0.316_227_8,
    0.251_188_6,
    0.199_526_2,
    0.158_489_3,
    0.125_892_5,
    0.1,
    0.079_432_8,
    0.063_095_7,
    0.050_118_7,
    0.039_810_7,
    0.0,
];

/// The noise register after it is reset.
const NOISE_START: u16 = 0x8000;

/// The noise's control: it follows the third tone.
const FOLLOWS: u16 = 3;

/// The chip, in steps of its counters: the Z80's clock over 16.
pub struct Psg {
    /// Tone periods (10 bits) and, last, the noise's control (3 bits).
    periods: [u16; 4],
    /// Attenuations.
    volumes: [u8; 4],
    /// Steps since each last changed its output.
    counters: [u16; 4],
    /// Each tone's output; for the noise, what its register shifts on.
    high: [bool; 4],
    noise: u16,
    /// The register the last command chose: a channel, and whether its volume.
    latch: (usize, bool),
}

impl Default for Psg {
    fn default() -> Psg {
        Psg {
            periods: [0; 4],
            volumes: [15; 4],
            counters: [1; 4],
            high: [false; 4],
            noise: NOISE_START,
            latch: (0, false),
        }
    }
}

impl Psg {
    pub fn write(&mut self, v: u8) {
        let first = v & 0x80 != 0;
        if first {
            self.latch = ((v >> 5 & 3) as usize, v & 0x10 != 0);
        }
        let (n, volume) = self.latch;
        let low = v as u16 & 0xF;
        if volume {
            self.volumes[n] = low as u8;
        } else if n == 3 {
            self.periods[3] = low & 7;
            self.noise = NOISE_START;
        } else if first {
            self.periods[n] = self.periods[n] & 0x3F0 | low;
        } else {
            self.periods[n] = (v as u16 & 0x3F) << 4 | self.periods[n] & 0xF;
        }
    }

    /// The level of the `channels` given, a bit each: up to 1 for each.
    pub fn level(&self, channels: u8) -> f32 {
        let mut level = 0.0;
        for n in 0..4 {
            if channels >> n & 1 != 0 {
                let on = match n {
                    3 => (self.noise & 1) as f32,
                    // It changes at every step, 112,000 times a second: what
                    // is heard is the level between. Games play samples so.
                    _ if self.periods[n] <= 1 => 0.5,
                    _ => self.high[n] as u8 as f32,
                };
                level += on * VOLUMES[self.volumes[n] as usize];
            }
        }
        level
    }

    /// Steps between changes of a channel's output.
    fn period(&self, n: usize) -> u16 {
        match n {
            3 => match self.periods[3] & 3 {
                // It isn't used.
                FOLLOWS => 1,
                rate => 0x10 << rate,
            },
            _ => self.periods[n].max(1),
        }
    }

    /// Steps until the level may change, at least 1.
    pub fn steps_to_change(&self) -> u32 {
        let follows = self.periods[3] & 3 == FOLLOWS;
        let mut steps = u32::MAX;
        for n in 0..4 {
            let period = self.period(n);
            if period > 1 || n == 2 && follows {
                steps = steps.min(period.saturating_sub(self.counters[n]) as u32 + 1);
            }
        }
        steps
    }

    /// Run for `steps`, no more than [`Psg::steps_to_change`].
    pub fn advance(&mut self, steps: u32) {
        let was = self.high;
        for n in 0..4 {
            let period = self.period(n);
            if period == 1 {
                self.high[n] ^= steps & 1 != 0;
                self.counters[n] = 1;
                continue;
            }
            // Checked before it counts: one at its period starts again.
            let last = self.counters[n] as u32 + steps - 1;
            if last >= period as u32 {
                self.high[n] = !self.high[n];
                self.counters[n] = 1;
            } else {
                self.counters[n] = last as u16 + 1;
            }
        }
        let clock = if self.periods[3] & 3 == FOLLOWS { 2 } else { 3 };
        if self.high[clock] && !was[clock] {
            self.shift();
        }
    }

    /// The noise's next bit.
    fn shift(&mut self) {
        let n = self.noise;
        let feedback = if self.periods[3] & 4 != 0 {
            (n ^ n >> 3) & 1
        } else {
            n & 1
        };
        self.noise = n >> 1 | feedback << 15;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn playing(writes: &[u8]) -> Psg {
        let mut psg = Psg::default();
        writes.iter().for_each(|&v| psg.write(v));
        psg
    }

    /// How often the level rises in `steps`.
    fn rises(psg: &mut Psg, mut steps: u32) -> u32 {
        let mut rises = 0;
        let mut was = psg.level(0xF);
        while steps > 0 {
            let n = psg.steps_to_change().min(steps);
            psg.advance(n);
            steps -= n;
            let level = psg.level(0xF);
            rises += (level > was) as u32;
            was = level;
        }
        rises
    }

    #[test]
    fn a_tone_has_its_pitch() {
        // Period $0FE is 440 Hz, a second of it.
        let n = rises(&mut playing(&[0x8E, 0x0F, 0x90]), 3_579_545 / 16);
        assert!((439..=441).contains(&n), "{n}");
    }

    #[test]
    fn a_shorter_period_counts_at_once() {
        let mut psg = playing(&[0x8F, 0x3F, 0x90]);
        psg.advance(psg.steps_to_change());
        psg.advance(500);
        psg.write(0x8A);
        psg.write(0x00);
        assert_eq!(psg.steps_to_change(), 1);
        psg.advance(1);
        assert_eq!(psg.steps_to_change(), 10);
    }

    /// Samples are played through the volume of tones too fast to hear.
    #[test]
    fn the_fastest_tones_are_half_their_volume() {
        for low in [0x80, 0x81] {
            let mut psg = playing(&[low, 0x00, 0x90]);
            for _ in 0..5 {
                assert_eq!(psg.level(1), 0.5);
                psg.advance(1);
            }
            psg.write(0x9F);
            assert_eq!(psg.level(1), 0.0);
        }
    }

    #[test]
    fn noise_repeats_as_the_chip_does() {
        for (kind, period) in [(4, 57337), (0, 16)] {
            let mut psg = playing(&[0xE0 | kind]);
            let first = psg.noise;
            let n = (1..).find(|_| {
                psg.shift();
                psg.noise == first
            });
            assert_eq!(n, Some(period));
        }
    }

    #[test]
    fn noise_steps_with_the_third_tone() {
        // One pulse in 16 of the tone's waves, of 2 * 32 steps each.
        let mut psg = playing(&[0xC0, 0x02, 0xE3, 0xF0]);
        assert_eq!(rises(&mut psg, 100 * 16 * 64), 100);
        // At its fastest rate too.
        let mut psg = playing(&[0xC0, 0x00, 0xE3, 0xF0]);
        assert_eq!(rises(&mut psg, 100 * 16 * 2), 100);
    }

    #[test]
    fn steps_can_be_split() {
        let mut seed = 1u32;
        let mut next = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            seed >> 16
        };
        let (mut a, mut b) = (Psg::default(), Psg::default());
        for _ in 0..20_000 {
            let v = next() as u8;
            a.write(v);
            b.write(v);
            let mut left = next() % 300 + 1;
            while left > 0 {
                let n = a.steps_to_change().min(left);
                a.advance(n);
                for i in 0..n {
                    // Nothing changes before it was said to.
                    let was = b.level(0xF);
                    b.advance(1);
                    assert!(i == n - 1 || b.level(0xF) == was);
                }
                left -= n;
                assert_eq!(a.level(0xF), b.level(0xF));
                assert_eq!((a.counters, a.noise), (b.counters, b.noise));
            }
        }
    }
}
