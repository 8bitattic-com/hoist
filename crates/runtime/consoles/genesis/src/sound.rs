//! The two sound chips' output, mixed.

use crate::psg::Psg;
use crate::ym2612::{SAMPLE, Ym2612};

/// Full scale is what this many of the YM2612's channels make at their
/// loudest: music stays well below six.
const CHANNELS: f32 = 4.0;
/// One of the PSG's channels, next to one of the YM2612's.
const PSG_LEVEL: f32 = 0.5;

pub struct Sound {
    pub ym: Ym2612,
    pub psg: Psg,
    /// When the next sample is.
    next: u64,
    samples: Vec<f32>,
    /// The average level, which the console's output capacitors take out.
    offset: [f32; 2],
}

impl Sound {
    pub fn new() -> Sound {
        Sound {
            ym: Ym2612::new(),
            psg: Psg::new(),
            next: SAMPLE,
            samples: Vec::new(),
            offset: [0.0; 2],
        }
    }

    /// Run both chips up to time `t`.
    pub fn run(&mut self, t: u64) {
        while self.next <= t {
            self.psg.run(self.next);
            let psg = self.psg.take() / SAMPLE as f32 * PSG_LEVEL;
            let (left, right) = self.ym.sample();
            for (v, offset) in [left, right].into_iter().zip(&mut self.offset) {
                let v = (v as f32 / 8192.0 + psg) / CHANNELS;
                *offset += (v - *offset) / 4096.0;
                self.samples.push((v - *offset).clamp(-1.0, 1.0));
            }
            self.next += SAMPLE;
        }
        self.psg.run(t);
    }

    pub fn take_samples(&mut self) -> Vec<f32> {
        std::mem::take(&mut self.samples)
    }
}
