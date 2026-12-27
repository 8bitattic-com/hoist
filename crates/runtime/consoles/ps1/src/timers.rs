//! The three root counters (timers), counted lazily: a counter's value is
//! worked out from the clock when it is read, and the next time one can
//! interrupt is known in advance, so nothing runs between.
//!
//! Timers 0 and 1 can synchronise with the hblank and the vblank: pausing
//! in them, resetting at their end, counting only in them, or waiting for
//! the end of the first. A timer in a sync mode also looks at each blank's
//! start and end.
//!
//! On the system clock, a counter written to, or reset by its target, holds
//! its value for a cycle longer than any other, so a target of T repeats
//! every T + 2 cycles. On the slower clocks that is over before the next
//! tick, and it repeats every T ticks.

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
    /// Ticks to go before `counter` moves on from its value: 1 after a write
    /// or a reset by the target, on the system clock.
    hold: u64,
    /// Counts the system clock, undivided.
    system: bool,
    mode: u32,
    target: u32,
    /// The source's tick count up to which `counter` is counted.
    ticks: u64,
    /// One-shot interrupt already given.
    fired: bool,
    /// Held by its sync mode.
    paused: bool,
    /// Sync mode 3 has seen its blank, and runs free.
    free: bool,
    /// Blank edges are looked at after this clock.
    edge_at: u64,
}

impl Timer {
    /// Whether the counter resets at its target, and not at FFFFh. A target
    /// of 0 is never counted up to.
    fn resets(&self) -> bool {
        self.mode & (1 << 3) != 0 && self.target != 0xFFFF && (self.system || self.target > 0)
    }

    /// Whether the target ends this lap. A counter already past it runs to
    /// FFFFh first.
    fn to_target(&self) -> bool {
        self.resets() && self.counter <= self.target
    }

    /// Ticks until the counter is next set to 0.
    fn to_wrap(&self) -> u64 {
        let (c, t) = (self.counter as u64, self.target as u64);
        let left = match self.to_target() {
            true if self.system => t + 1 - c,
            // The target itself reads as 0.
            true => (t - c).max(1),
            false => 0x1_0000 - c,
        };
        self.hold + left
    }

    /// Ticks from one reset by the target to the next.
    fn lap(&self) -> u64 {
        self.target as u64 + if self.system { 2 } else { 0 }
    }

    /// Ticks until the counter next reaches its target.
    fn until_target(&self) -> u64 {
        let (c, t) = (self.counter as u64, self.target as u64);
        if self.to_target() && !self.system {
            self.to_wrap()
        } else if c < t || c == t && self.hold > 0 && (t > 0 || self.resets()) {
            self.hold + t - c
        } else {
            // The next lap, which holds its 0 after a reset by the target.
            self.to_wrap() + (self.to_target() as u64) + t
        }
    }

    /// Ticks until the counter next reaches FFFFh, if it ever does.
    fn until_overflow(&self) -> Option<u64> {
        let c = self.counter as u64;
        if self.to_target() {
            None
        } else if c < 0xFFFF || self.hold > 0 {
            Some(self.hold + 0xFFFF - c)
        } else {
            (!self.resets()).then_some(0x1_0000)
        }
    }

    /// Count `ticks`.
    fn count(&mut self, ticks: u64) {
        let Some(past) = ticks.checked_sub(self.to_wrap()) else {
            let held = ticks.min(self.hold);
            self.hold -= held;
            self.counter += (ticks - held) as u32;
            return;
        };
        if !self.resets() {
            self.hold = 0;
            self.counter = (past % 0x1_0000) as u32;
            return;
        }
        let held = self.system as u64;
        // Only a reset by the target holds the 0.
        let skipped = if self.to_target() { 0 } else { held };
        let at = (past + skipped) % self.lap();
        self.hold = held.saturating_sub(at);
        self.counter = at.saturating_sub(held) as u32;
    }

    /// Set the counter, which holds its value.
    fn set(&mut self, v: u32) {
        self.counter = v;
        self.hold = self.system as u64;
        self.fired = false;
    }
}

#[derive(Clone)]
pub struct Timers {
    t: [Timer; 3],
    /// GPU clocks a dot takes, for timer 0's dot clock.
    pub dot_div: u64,
    /// The video timing, for timer 1's lines.
    timing: Timing,
    /// The lines out of vertical blank, from and to (the GPU's).
    pub vblank: (u64, u64),
}

impl Timers {
    pub fn new(timing: Timing) -> Timers {
        let mut t = Timers {
            t: Default::default(),
            dot_div: 8,
            timing,
            vblank: (0x10, 0x100),
        };
        for tm in &mut t.t {
            tm.mode = 1 << 10;
            tm.system = true;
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
        self.t[i].paused
            || i == 2 && self.t[2].mode & 1 != 0 && matches!((self.t[2].mode >> 1) & 3, 0 | 3)
    }

    /// Whether timer `i` follows its blank: timer 0 the hblank, timer 1
    /// the vblank.
    fn gated(&self, i: usize) -> bool {
        i < 2 && self.t[i].mode & 1 != 0 && !self.t[i].free
    }

    /// Whether timer `i`'s blank is on at `clock`.
    fn in_blank(&self, i: usize, clock: u64) -> bool {
        if i == 0 {
            let at = clock * video::UNITS_PER_CYCLE % self.timing.line_units();
            let dot = at / video::UNITS_PER_GPU_CLOCK;
            let (start, end) = self.timing.active;
            dot < start as u64 || dot >= end as u64
        } else {
            let line = self.timing.line_count(clock) % self.timing.lines;
            line < self.vblank.0 || line >= self.vblank.1
        }
    }

    /// The first clock after `after` at which timer `i`'s blank starts or
    /// ends.
    fn next_edge(&self, i: usize, after: u64) -> u64 {
        let edges: [u64; 4] = if i == 0 {
            let units = self.timing.line_units();
            let line = after * video::UNITS_PER_CYCLE / units;
            let (start, end) = self.timing.active;
            let at = |l: u64, dot: u32| {
                (l * units + dot as u64 * video::UNITS_PER_GPU_CLOCK)
                    .div_ceil(video::UNITS_PER_CYCLE)
            };
            [
                at(line, start),
                at(line, end),
                at(line + 1, start),
                at(line + 1, end),
            ]
        } else {
            let lines = self.timing.lines;
            let frame = self.timing.line_count(after) / lines;
            let (top, bottom) = self.vblank;
            let at = |f: u64, l: u64| self.timing.clock_of_line(f * lines + l);
            [
                at(frame, top),
                at(frame, bottom),
                at(frame + 1, top),
                at(frame + 1, bottom),
            ]
        };
        edges
            .into_iter()
            .filter(|&c| c > after)
            .min()
            .unwrap_or(u64::MAX)
    }

    /// Timer `i`'s blank starts (`starts`) or ends: its sync mode acts.
    fn blank_edge(&mut self, i: usize, starts: bool) {
        let t = &mut self.t[i];
        match (t.mode >> 1) & 3 {
            0 => t.paused = starts,
            1 => {
                if !starts {
                    t.counter = 0;
                }
            }
            2 => {
                t.paused = !starts;
                t.counter = 0;
            }
            _ => {
                if !starts {
                    t.paused = false;
                    t.free = true;
                }
            }
        }
    }

    /// Count timer `i` up to `clock`, through its blank's edges on the way.
    /// Returns whether it interrupts.
    fn catch_up(&mut self, i: usize, clock: u64) -> bool {
        let mut irq = false;
        while self.gated(i) {
            let edge = self.next_edge(i, self.t[i].edge_at);
            if edge > clock {
                break;
            }
            irq |= self.advance(i, edge);
            self.t[i].edge_at = edge;
            let starts = self.in_blank(i, edge);
            self.blank_edge(i, starts);
        }
        self.t[i].edge_at = clock;
        irq | self.advance(i, clock)
    }

    /// Count timer `i` up to `clock`. Returns whether it interrupts.
    fn advance(&mut self, i: usize, clock: u64) -> bool {
        let now = self.ticks_at(i, clock);
        let elapsed = now.saturating_sub(self.t[i].ticks);
        self.t[i].ticks = now;
        if elapsed == 0 || self.stopped(i) {
            return false;
        }
        let t = &mut self.t[i];
        let target = t.until_target() <= elapsed;
        let overflow = t.until_overflow().is_some_and(|n| n <= elapsed);
        t.count(elapsed);
        let mut irq = false;
        if target {
            t.mode |= 1 << 11;
            irq |= t.mode & (1 << 4) != 0;
        }
        if overflow {
            t.mode |= 1 << 12;
            irq |= t.mode & (1 << 5) != 0;
        }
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
            if self.catch_up(i, clock) {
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
            if self.gated(i) {
                next = next.min(self.next_edge(i, t.edge_at));
            }
            if t.mode & (3 << 4) == 0 || self.stopped(i) {
                continue;
            }
            if t.fired && t.mode & (1 << 6) == 0 {
                continue;
            }
            for (bit, ticks) in [(4, Some(t.until_target())), (5, t.until_overflow())] {
                if t.mode & (1 << bit) != 0
                    && let Some(n) = ticks
                {
                    next = next.min(self.clock_of(i, t.ticks + n));
                }
            }
        }
        next
    }

    pub fn read(&mut self, clock: u64, addr: u32) -> (u32, u32) {
        let i = ((addr >> 4) & 3) as usize;
        if i > 2 {
            return (0, 0);
        }
        let irq = self.catch_up(i, clock);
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
        let irq = self.catch_up(i, clock);
        let t = &mut self.t[i];
        match addr & 0xF {
            0 => t.set(v & 0xFFFF),
            4 => {
                t.mode = (v & 0x3FF) | (1 << 10);
                self.t[i].system = self.source(i) == Source::System;
                let t = &mut self.t[i];
                t.set(0);
                t.free = false;
                t.paused = false;
                if self.gated(i) {
                    let blank = self.in_blank(i, clock);
                    self.t[i].paused = match (v >> 1) & 3 {
                        0 => blank,
                        1 => false,
                        2 => !blank,
                        _ => true,
                    };
                }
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
        // The 0 lasts two cycles, after the write and after each reset.
        assert_eq!(t.read(1, 0x1F80_1120).0, 0);
        assert_eq!(t.read(50, 0x1F80_1120).0, 49);
        assert_eq!(t.next_event(), 101);
        assert_eq!(t.run(101), 1 << 6);
        assert_eq!(t.read(101, 0x1F80_1120).0, 100);
        assert_eq!(t.read(103, 0x1F80_1120).0, 0);
        assert_eq!(t.read(110, 0x1F80_1120).0, 7);
        assert_eq!(t.next_event(), 101 + 102);
    }

    #[test]
    fn a_target_repeats_as_on_a_console() {
        const COUNT: u32 = 0x1F80_1120;
        // psx-spx's example: a target of 1 on the system clock.
        let mut t = Timers::new(video::NTSC);
        t.write(0, COUNT + 8, 1);
        t.write(0, COUNT + 4, 1 << 3);
        let read = |t: &mut Timers, c| t.read(c, COUNT).0;
        let seen: Vec<u32> = (0..9).map(|c| read(&mut t, c)).collect();
        assert_eq!(seen, [0, 0, 1, 0, 0, 1, 0, 0, 1]);
        // Its own 5 ms at an eighth of the clock: 21168 * 8 cycles exactly.
        let mut t = Timers::new(video::NTSC);
        t.write(0, COUNT + 8, 21168);
        t.write(0, COUNT + 4, 1 << 3 | 1 << 4 | 1 << 6 | 1 << 9);
        for lap in 1..5 {
            assert_eq!(t.next_event(), lap * 169_344);
            assert_eq!(t.run(lap * 169_344), 1 << 6);
        }
        // Without a target, a lap is 10000h, from the write's second cycle.
        let mut t = Timers::new(video::NTSC);
        t.write(0, COUNT + 4, 1 << 5 | 1 << 6);
        assert_eq!(t.next_event(), 0x1_0000);
        assert_eq!(t.run(0x1_0000), 1 << 6);
        assert_eq!(read(&mut t, 0x1_0001), 0);
        assert_eq!(read(&mut t, 0x1_0002), 1);
        assert_eq!(t.next_event(), 0x2_0000);
    }

    #[test]
    fn counting_in_steps_or_at_once_is_the_same() {
        const COUNT: u32 = 0x1F80_1120;
        for (mode, target, from) in [
            (1 << 3, 5, 0),
            (1 << 3, 0, 0),
            (1 << 3, 5, 0xFFF8),
            (1 << 3, 5, 5),
            (0, 5, 0xFFF8),
            (1 << 3 | 1 << 9, 5, 0),
            (1 << 3 | 1 << 9, 1, 0xFFFE),
            (1 << 3 | 1 << 9, 0, 0xFFFE),
        ] {
            let start = || {
                let mut t = Timers::new(video::NTSC);
                t.write(0, COUNT + 8, target);
                t.write(0, COUNT + 4, mode | 3 << 4 | 1 << 6);
                t.write(0, COUNT, from);
                t
            };
            let mut steps = start();
            let mut irqs = Vec::new();
            for c in 1..200 {
                let due = steps.next_event() == c;
                assert_eq!(steps.run(c) != 0, due, "{mode:x} {target} {from:x} at {c}");
                if due {
                    irqs.push(c);
                }
                let mut once = start();
                once.run(c);
                assert_eq!(
                    once.read(c, COUNT),
                    steps.read(c, COUNT),
                    "{mode:x} {target} {from:x} at {c}"
                );
            }
        }
    }

    #[test]
    fn writing_the_counter_arms_a_one_shot_interrupt_again() {
        const COUNT: u32 = 0x1F80_1120;
        let mut t = Timers::new(video::NTSC);
        t.write(0, COUNT + 8, 100);
        t.write(0, COUNT + 4, 1 << 3 | 1 << 4);
        assert_eq!(t.run(150), 1 << 6);
        assert_eq!(t.next_event(), u64::MAX);
        t.write(200, COUNT, 50);
        assert_eq!(t.next_event(), 251);
        assert_eq!(t.run(251), 1 << 6);
        assert_eq!(t.next_event(), u64::MAX);
    }

    #[test]
    fn a_counter_past_its_target_runs_to_ffff_once() {
        const COUNT: u32 = 0x1F80_1120;
        let mut t = Timers::new(video::NTSC);
        t.write(0, COUNT + 8, 100);
        // Reset at target, interrupt at FFFFh, repeat: from 0 it never gets
        // there.
        t.write(0, COUNT + 4, 1 << 3 | 1 << 5 | 1 << 6);
        assert_eq!(t.next_event(), u64::MAX);
        assert_eq!(t.run(1000), 0);
        assert_eq!(t.read(1000, COUNT).0, 1000 % 102 - 1);
        assert_eq!(t.next_event(), u64::MAX);
        assert_eq!(t.read(1000, COUNT + 4).0 >> 11 & 3, 1, "only the target");
        // Set past the target, it does, once.
        t.write(1000, COUNT, 0xFFF0);
        assert_eq!(t.read(1006, COUNT).0, 0xFFF5);
        assert_eq!(t.next_event(), 1016);
        assert_eq!(t.run(1015), 0);
        assert_eq!(t.run(1016), 1 << 6);
        assert_eq!(t.read(1016, COUNT).0, 0xFFFF);
        assert_eq!(t.read(1016, COUNT + 4).0 >> 11 & 3, 2, "not the target");
        assert_eq!(t.read(1017, COUNT).0, 0);
        assert_eq!(t.read(1017 + 100, COUNT).0, 100);
        assert_eq!(t.read(1017 + 101, COUNT).0, 0, "back to the target");
        assert_eq!(t.next_event(), u64::MAX);
        // So does a target lowered below the counter; its own interrupt
        // comes after the wrap.
        t.write(2000, COUNT + 8, 0xFFFF);
        t.write(2000, COUNT + 4, 1 << 3 | 1 << 4 | 1 << 6);
        t.write(2500, COUNT + 8, 100);
        let wrap = 2001 + 0x1_0000;
        assert_eq!(t.next_event(), wrap + 100);
        assert_eq!(t.run(wrap + 99), 0);
        assert_eq!(t.run(wrap + 100), 1 << 6);
        // Many laps at once.
        t.write(wrap + 100, COUNT, 0xFFFE);
        let laps = wrap + 100 + 3 + 101 + 102 * 50;
        assert_eq!(t.run(laps + 8), 1 << 6);
        assert_eq!(t.read(laps + 8, COUNT).0, 7);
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

    #[test]
    fn timer_1_syncs_with_vblank() {
        let timing = video::NTSC;
        let line = |l: u64| timing.clock_of_line(l);
        let mode = |t: &mut Timers, sync: u32| t.write(0, 0x1F80_1114, 1 | sync << 1 | 1 << 8);
        let count = |t: &mut Timers, clock: u64| t.read(clock, 0x1F80_1110).0;
        // Mode 0, counting lines: paused in vblank (lines 256 to 16).
        let mut t = Timers::new(timing);
        mode(&mut t, 0);
        assert_eq!(count(&mut t, line(10)), 0, "starts in vblank");
        assert_eq!(count(&mut t, line(20)), 4);
        assert_eq!(count(&mut t, line(timing.lines + 5)), 240);
        // Mode 1: reset at vblank's end.
        let mut t = Timers::new(timing);
        mode(&mut t, 1);
        assert_eq!(count(&mut t, line(15)), 15);
        assert_eq!(count(&mut t, line(260)), 244);
        assert_eq!(count(&mut t, line(timing.lines + 20)), 4);
        // Mode 2: only in vblank, and 0 outside it.
        let mut t = Timers::new(timing);
        mode(&mut t, 2);
        assert_eq!(
            count(&mut t, line(10)),
            10,
            "counts the vblank it started in"
        );
        assert_eq!(count(&mut t, line(200)), 0);
        assert_eq!(count(&mut t, line(258)), 2);
        assert_eq!(count(&mut t, line(timing.lines + 100)), 0);
        // Mode 3: waits for the vblank's end, then runs free.
        let mut t = Timers::new(timing);
        mode(&mut t, 3);
        assert_eq!(count(&mut t, line(15)), 0);
        assert_eq!(count(&mut t, line(250)), 234);
        assert_eq!(
            count(&mut t, line(timing.lines + 20)),
            timing.lines as u32 + 4
        );
    }

    #[test]
    fn timer_0_resets_at_hblank() {
        let timing = video::NTSC;
        let mut t = Timers::new(timing);
        t.write(0, 0x1F80_1104, 1 | 1 << 1);
        // The hblank ends where the active line starts: the counter restarts
        // there each line.
        let end = |l: u64| {
            (l * timing.line_units() + timing.active.0 as u64 * video::UNITS_PER_GPU_CLOCK)
                .div_ceil(video::UNITS_PER_CYCLE)
        };
        assert_eq!(t.read(end(5) + 100, 0x1F80_1100).0, 100);
        assert_eq!(t.read(end(6) + 7, 0x1F80_1100).0, 7);
    }
}
