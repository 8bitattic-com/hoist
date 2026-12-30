//! Parts of the channels the Game Boy and Game Boy Advance have.

/// Run a channel's timer, which counts down `timer` cycles and then starts
/// again from `period`, for `cycles`. Returns how often it ran out and the
/// new timer.
#[inline]
pub fn advance(timer: u32, period: u32, cycles: u32) -> (u32, u32) {
    if timer > cycles {
        return (0, timer - cycles);
    }
    let rest = cycles - timer;
    (1 + rest / period, period - rest % period)
}

/// A channel's length counter, which switches the channel off when it runs out.
#[derive(Default)]
pub struct Length {
    pub counter: u16,
    pub enabled: bool,
}

impl Length {
    /// Clock it; returns false when it switches the channel off.
    #[inline]
    pub fn clock(&mut self) -> bool {
        if self.enabled && self.counter > 0 {
            self.counter -= 1;
            return self.counter != 0;
        }
        true
    }

    /// The channel's trigger register is written: `enable` the counter, and
    /// `trigger` the channel. When the sequencer's next step won't clock
    /// lengths, enabling the counter clocks it at once, and a trigger that
    /// reloads it loads one less. Returns false if that switches the channel off.
    pub fn write(&mut self, enable: bool, trigger: bool, max: u16, clocks_next: bool) -> bool {
        let extra = enable && !clocks_next;
        let mut on = true;
        if extra && !self.enabled && self.counter > 0 {
            self.counter -= 1;
            on = self.counter != 0;
        }
        self.enabled = enable;
        if trigger && self.counter == 0 {
            self.counter = if extra { max - 1 } else { max };
            on = true;
        }
        on
    }
}
