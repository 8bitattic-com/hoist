//! The SN76489 in the VDP: three square waves and a noise.

/// Master clocks in one of its steps: the Z80's clock over 16.
const STEP: u64 = 240;

/// Two decibels a step, the loudest first.
const VOLUMES: [f32; 16] = [
    1.0, 0.794_33, 0.630_96, 0.501_19, 0.398_11, 0.316_23, 0.251_19, 0.199_53, 0.158_49, 0.125_89,
    0.1, 0.079_43, 0.063_1, 0.050_12, 0.039_81, 0.0,
];

pub struct Psg {
    periods: [u16; 4],
    volumes: [u8; 4],
    counters: [u16; 4],
    /// Whether each wave is in its upper half.
    high: [bool; 4],
    noise: u16,
    /// The register the next data byte goes to: a channel, and its volume.
    latch: (usize, bool),
    /// The output's level now.
    level: f32,
    /// Up to where [`Psg::area`] has it.
    time: u64,
    /// When the next step is.
    next: u64,
    /// The level times master clocks, since it was last taken.
    area: f32,
}

impl Psg {
    pub fn new() -> Psg {
        Psg {
            periods: [0; 4],
            volumes: [15; 4],
            counters: [0; 4],
            high: [false; 4],
            noise: 0x8000,
            latch: (0, false),
            level: 0.0,
            time: 0,
            next: STEP,
            area: 0.0,
        }
    }

    pub fn write(&mut self, v: u8) {
        if v & 0x80 != 0 {
            self.latch = (v as usize >> 5 & 3, v & 0x10 != 0);
        }
        let (n, volume) = self.latch;
        let low = v as u16 & 0xF;
        if volume {
            self.volumes[n] = low as u8;
        } else if n == 3 {
            self.periods[3] = low & 7;
            self.noise = 0x8000;
        } else if v & 0x80 != 0 {
            self.periods[n] = self.periods[n] & 0x3F0 | low;
        } else {
            self.periods[n] = (v as u16 & 0x3F) << 4 | self.periods[n] & 0xF;
        }
        self.update();
    }

    fn update(&mut self) {
        self.level = (0..4)
            .filter(|&n| self.high[n])
            .map(|n| VOLUMES[self.volumes[n] as usize])
            .sum();
    }

    fn step(&mut self) {
        for n in 0..3 {
            if self.counters[n] > 1 {
                self.counters[n] -= 1;
            } else {
                self.counters[n] = self.periods[n].max(1);
                self.high[n] = !self.high[n];
                if n == 2 && self.periods[3] & 3 == 3 && self.high[2] {
                    self.shift();
                }
            }
        }
        if self.periods[3] & 3 != 3 {
            if self.counters[3] > 1 {
                self.counters[3] -= 1;
            } else {
                self.counters[3] = 0x20 << (self.periods[3] & 3);
                self.shift();
            }
        }
        self.update();
    }

    /// The noise's next bit.
    fn shift(&mut self) {
        let bit = if self.periods[3] & 4 != 0 {
            (self.noise ^ self.noise >> 3) & 1
        } else {
            self.noise & 1
        };
        self.high[3] = self.noise & 1 != 0;
        self.noise = self.noise >> 1 | bit << 15;
    }

    /// Run up to time `t`.
    pub fn run(&mut self, t: u64) {
        while self.next <= t {
            self.area += self.level * (self.next - self.time) as f32;
            self.time = self.next;
            self.next += STEP;
            self.step();
        }
        if t > self.time {
            self.area += self.level * (t - self.time) as f32;
            self.time = t;
        }
    }

    /// The level over time since this was last called, times master clocks.
    pub fn take(&mut self) -> f32 {
        std::mem::take(&mut self.area)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tone_has_its_period() {
        let mut p = Psg::new();
        p.write(0x80 | 0xE);
        p.write(0x0F);
        p.write(0x90);
        let mut edges = 0;
        let mut was = false;
        // One second is 53,693,175 clocks: 440 Hz is a period of 254.
        for t in (0..53_693_175u64).step_by(STEP as usize) {
            p.run(t);
            edges += (p.high[0] && !was) as u32;
            was = p.high[0];
        }
        assert!((439..=441).contains(&edges), "{edges}");
    }

    #[test]
    fn noise_repeats_as_the_chip_does() {
        let mut p = Psg::new();
        for (kind, period) in [(4, 57337), (0, 16)] {
            p.write(0xE0 | kind);
            let first = p.noise;
            let n = (1..).find(|_| {
                p.shift();
                p.noise == first
            });
            assert_eq!(n, Some(period));
        }
    }
}
