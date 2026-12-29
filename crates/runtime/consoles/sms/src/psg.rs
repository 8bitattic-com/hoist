//! The sound chip's place in the console: Sega's PSG ([`hoist_sound::Psg`]),
//! and on the Game Gear a switch for each channel on each side.

use crate::header::Standard;
use hoist_sound::Output;
pub use hoist_sound::SAMPLE_RATE;

/// CPU T-states between steps of the chip's counters.
const STEP: u32 = 16;

pub struct Psg {
    chip: hoist_sound::Psg,
    /// The Game Gear's switches: the left side's channels in the upper half.
    stereo: u8,
    /// T-states not yet run.
    carry: u32,
    out: Output,
    /// Interleaved stereo samples made since the frame started.
    pub samples: Vec<f32>,
}

impl Psg {
    pub fn new(standard: Standard) -> Self {
        Psg {
            chip: Default::default(),
            stereo: 0xFF,
            carry: 0,
            out: Output::new(clock_rate(standard), 0.002),
            samples: Vec::with_capacity(2048),
        }
    }

    pub fn write(&mut self, v: u8) {
        self.chip.write(v);
        self.out.set_level(self.mix());
    }

    pub fn write_stereo(&mut self, v: u8) {
        self.stereo = v;
        self.out.set_level(self.mix());
    }

    /// The current level, per side.
    fn mix(&self) -> [f32; 2] {
        [self.stereo >> 4, self.stereo].map(|channels| self.chip.level(channels) / 4.0)
    }

    /// Advance by `cycles` CPU T-states. The remainder of a step carries over,
    /// so `step(a); step(b)` is the same as `step(a + b)`: compiled code relies
    /// on that to catch the hardware up late.
    pub fn step(&mut self, cycles: u32) {
        self.carry += cycles;
        let mut steps = self.carry / STEP;
        self.carry %= STEP;
        while steps > 0 {
            let to_change = self.chip.steps_to_change();
            let n = to_change.min(steps);
            steps -= n;
            self.out.advance(n * STEP, &mut self.samples);
            self.chip.advance(n);
            if n == to_change {
                self.out.set_level(self.mix());
            }
        }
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
