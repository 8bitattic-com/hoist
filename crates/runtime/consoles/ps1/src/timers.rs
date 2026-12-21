//! The three root counters (timers), counted lazily: a counter's value is
//! worked out from the clock when it is read, and the next time one can
//! interrupt is known in advance, so nothing runs between.

use crate::gpu::video::{self, Timing};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Source {
    System,
    System8,
    Dot,
    Hblank,
}

#[derive(Clone, Default)]
struct Timer {
    counter: u32,
    mode: u32,
    target: u32,
    /// The source's tick count up to which `counter` is counted.
    ticks: u64,
    /// One-shot interrupt already given.
    fired: bool,
}

#[derive(Clone)]
pub struct Timers {
    t: [Timer; 3],
    /// GPU clocks a dot takes, for timer 0's dot clock.
    pub dot_div: u64,
    /// The video timing, for timer 1's lines.
    timing: Timing,
}

impl Timers {
    pub fn new(timing: Timing) -> Timers {
        let mut t = Timers {
            t: Default::default(),
            dot_div: 8,
            timing,
        };
        for tm in &mut t.t {
            tm.mode = 1 << 10;
        }
        t
    }

    fn source(&self, i: usize) -> Source {
        let s = (self.t[i].mode >> 8) & 3;
        match (i, s) {
            (0, 1 | 3) => Source::Dot,
            (1, 1 | 3) => Source::Hblank,
            (2, 2 | 3) => Source::System8,
            _ => Source::System,
        }
    }

    /// Ticks of timer `i`'s source by `clock`.
    fn ticks_at(&self, i: usize, clock: u64) -> u64 {
        match self.source(i) {
            Source::System => clock,
            Source::System8 => clock / 8,
            Source::Dot => {
                clock * video::UNITS_PER_CYCLE / (video::UNITS_PER_GPU_CLOCK * self.dot_div)
            }
            Source::Hblank => self.timing.line_count(clock),
        }
    }

    /// The first clock at which timer `i`'s source has made `ticks` ticks.
    fn clock_of(&self, i: usize, ticks: u64) -> u64 {
        let per = |units: u64| (ticks * units).div_ceil(video::UNITS_PER_CYCLE);
        match self.source(i) {
            Source::System => ticks,
            Source::System8 => ticks * 8,
            Source::Dot => per(video::UNITS_PER_GPU_CLOCK * self.dot_div),
            Source::Hblank => per(self.timing.line_units()),
        }
    }

    fn stopped(&self, i: usize) -> bool {
        // Timer 2 in sync modes 0 and 3 is stopped.
        i == 2 && self.t[2].mode & 1 != 0 && matches!((self.t[2].mode >> 1) & 3, 0 | 3)
    }

    /// Where timer `i` wraps: after its target, or after 0xFFFF.
    fn period(&self, i: usize) -> u32 {
        let t = &self.t[i];
        if t.mode & (1 << 3) != 0 {
            t.target + 1
        } else {
            0x1_0000
        }
    }

    /// Count timer `i` up to `clock`. Returns whether it interrupts.
    fn advance(&mut self, i: usize, clock: u64) -> bool {
        let now = self.ticks_at(i, clock);
        let elapsed = now.saturating_sub(self.t[i].ticks);
        self.t[i].ticks = now;
        if elapsed == 0 || self.stopped(i) {
            return false;
        }
        let period = self.period(i) as u64;
        let t = &mut self.t[i];
        let start = t.counter as u64 % period;
        // Ticks until the counter next holds `v`.
        let until = |v: u64| (v + period - start - 1) % period + 1;
        let mut irq = false;
        if until(t.target as u64) <= elapsed {
            t.mode |= 1 << 11;
            irq |= t.mode & (1 << 4) != 0;
        }
        if period > 0xFFFF && until(0xFFFF) <= elapsed {
            t.mode |= 1 << 12;
            irq |= t.mode & (1 << 5) != 0;
        }
        let end = start + elapsed;
        t.counter = (end % period.max(1)) as u32 & 0xFFFF;
        if irq {
            let repeat = t.mode & (1 << 6) != 0;
            if !repeat && t.fired {
                return false;
            }
            t.fired = true;
            if t.mode & (1 << 7) != 0 {
                // Toggle mode flips the request bit; it interrupts going to 0.
                t.mode ^= 1 << 10;
                return t.mode & (1 << 10) == 0;
            }
            // Pulse mode: the bit drops briefly; it reads as set again.
            return true;
        }
        false
    }

    /// Count every timer up to `clock`. Returns the interrupt bits (4 to 6) raised.
    pub fn run(&mut self, clock: u64) -> u32 {
        let mut irq = 0;
        for i in 0..3 {
            if self.advance(i, clock) {
                irq |= 1 << (4 + i);
            }
        }
        irq
    }

    /// The next clock at which a timer can interrupt.
    pub fn next_event(&self) -> u64 {
        let mut next = u64::MAX;
        for i in 0..3 {
            let t = &self.t[i];
            if t.mode & (3 << 4) == 0 || self.stopped(i) {
                continue;
            }
            if t.fired && t.mode & (1 << 6) == 0 {
                continue;
            }
            let period = self.period(i) as u64;
            let c = t.counter as u64 % period;
            let until = |v: u64| (v + period - c - 1) % period + 1;
            let mut dist = u64::MAX;
            if t.mode & (1 << 4) != 0 {
                dist = dist.min(until(t.target as u64));
            }
            if t.mode & (1 << 5) != 0 && period > 0xFFFF {
                dist = dist.min(until(0xFFFF));
            }
            next = next.min(self.clock_of(i, t.ticks + dist));
        }
        next
    }

    pub fn read(&mut self, clock: u64, addr: u32) -> (u32, u32) {
        let i = ((addr >> 4) & 3) as usize;
        if i > 2 {
            return (0, 0);
        }
        let irq = self.advance(i, clock);
        let t = &mut self.t[i];
        let v = match addr & 0xF {
            0 => t.counter,
            4 => {
                let m = t.mode;
                t.mode &= !(3 << 11);
                m
            }
            8 => t.target,
            _ => 0,
        };
        (v, if irq { 1 << (4 + i) } else { 0 })
    }

    pub fn write(&mut self, clock: u64, addr: u32, v: u32) -> u32 {
        let i = ((addr >> 4) & 3) as usize;
        if i > 2 {
            return 0;
        }
        let irq = self.advance(i, clock);
        let t = &mut self.t[i];
        match addr & 0xF {
            0 => t.counter = v & 0xFFFF,
            4 => {
                t.mode = (v & 0x3FF) | (1 << 10);
                t.counter = 0;
                t.fired = false;
            }
            8 => t.target = v & 0xFFFF,
            _ => {}
        }
        // The source may have changed: count from now.
        self.t[i].ticks = self.ticks_at(i, clock);
        if irq { 1 << (4 + i) } else { 0 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_system_clock_and_interrupts_at_target() {
        let mut t = Timers::new(video::NTSC);
        t.write(0, 0x1F80_1120 + 8, 100);
        // System clock, reset at target, interrupt at target, repeat.
        t.write(0, 0x1F80_1120 + 4, 1 << 3 | 1 << 4 | 1 << 6);
        assert_eq!(t.read(50, 0x1F80_1120).0, 50);
        assert_eq!(t.next_event(), 100);
        assert_eq!(t.run(100), 1 << 6);
        assert_eq!(t.read(110, 0x1F80_1120).0, 9);
        assert_eq!(t.next_event(), 201);
    }

    #[test]
    fn counts_lines() {
        for timing in [video::NTSC, video::PAL] {
            let mut t = Timers::new(timing);
            t.write(0, 0x1F80_1110 + 4, 1 << 8);
            let clock = timing.clock_of_line(10);
            assert_eq!(t.read(clock - 1, 0x1F80_1110).0, 9);
            assert_eq!(t.read(clock, 0x1F80_1110).0, 10);
        }
    }
}
