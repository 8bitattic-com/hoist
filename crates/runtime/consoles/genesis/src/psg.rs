//! The PSG's level over time, which [`crate::sound`] takes a sample at a time
//! with the YM2612's.

/// Master clocks in one of its steps: the Z80's clock over 16.
const STEP: u64 = 240;

pub struct Psg {
    chip: hoist_sound::Psg,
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
            chip: Default::default(),
            level: 0.0,
            time: 0,
            next: STEP,
            area: 0.0,
        }
    }

    pub fn write(&mut self, v: u8) {
        self.chip.write(v);
        self.level = self.chip.level(0xF);
    }

    /// Run up to time `t`.
    pub fn run(&mut self, t: u64) {
        while self.next <= t {
            let due = (t - self.next) / STEP + 1;
            let steps = due.min(self.chip.steps_to_change() as u64);
            self.hold(self.next + (steps - 1) * STEP);
            self.next += steps * STEP;
            self.chip.advance(steps as u32);
            self.level = self.chip.level(0xF);
        }
        if t > self.time {
            self.hold(t);
        }
    }

    /// The level stays as it is up to time `t`.
    fn hold(&mut self, t: u64) {
        self.area += self.level * (t - self.time) as f32;
        self.time = t;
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
    fn its_area_is_its_level_over_time() {
        let mut p = Psg::new();
        // Steady: a tone too fast to hear, at full volume.
        p.write(0x90);
        p.run(10_000);
        assert_eq!(p.take(), 5000.0);
        // A square wave of period 32 is high half of the time, however
        // time is split.
        for v in [0x80, 0x02] {
            p.write(v);
        }
        let mut area = 0.0;
        let end = 10_000 + 100 * 64 * STEP;
        for t in (10_000..=end).step_by(500) {
            p.run(t);
            area += p.take();
        }
        assert_eq!(area, (50 * 64 * STEP) as f32);
    }
}
