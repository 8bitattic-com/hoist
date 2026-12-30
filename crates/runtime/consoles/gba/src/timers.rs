//! The four 16-bit timers. Each counts the console's clock, divided, or the
//! overflows of the one before it. They are not stepped: a timer keeps what
//! it held at some moment, and works out the rest when somebody looks. The
//! machine is told of an overflow when it matters ([`Timers::next`]).

/// Cycles from the write that starts a timer to its first count.
const START_DELAY: u64 = 2;
/// Cycles a running timer still counts after the write that stops it.
const STOP_DELAY: u64 = 1;
/// Cycles a reload value takes to reach the timer.
const RELOAD_DELAY: u64 = 2;

/// Bits of the control register that exist.
const CONTROL: u16 = 0xC7;

#[derive(Debug, Default, Clone, Copy)]
pub struct Timer {
    control: u16,
    reload: u16,
    /// The reload value before the last write, still in use until `reload_at`.
    old_reload: u16,
    reload_at: u64,
    /// The count at `at`.
    count: u32,
    at: u64,
}

impl Timer {
    fn on(&self) -> bool {
        self.control & 0x80 != 0
    }

    /// Whether it counts the overflows of the timer before it.
    fn cascades(&self) -> bool {
        self.control & 4 != 0
    }

    pub fn irq(&self) -> bool {
        self.control & 0x40 != 0
    }

    /// The clock's divider, as a shift. All timers share one divider, so a
    /// slow timer's first count comes early.
    fn shift(&self) -> u32 {
        [0, 6, 8, 10][(self.control & 3) as usize]
    }

    fn counts_clock(&self) -> bool {
        self.on() && !self.cascades()
    }

    fn reload_value(&self, now: u64) -> u32 {
        if now >= self.reload_at {
            self.reload as u32
        } else {
            self.old_reload as u32
        }
    }

    /// Count up to `now`; returns how often it overflowed.
    fn catch_up(&mut self, now: u64) -> u64 {
        if !self.counts_clock() || now <= self.at {
            return 0;
        }
        // Overflows that still take the old reload value, one by one.
        let mut over = 0;
        while self.overflow() < self.reload_at.min(now + 1) {
            self.at = self.overflow();
            self.count = self.old_reload as u32;
            over += 1;
        }
        let ticks = (now >> self.shift()) - (self.at >> self.shift());
        self.at = now;
        let total = self.count as u64 + ticks;
        if total <= 0xFFFF {
            self.count = total as u32;
            return over;
        }
        let (more, span) = (total - 0x1_0000, 0x1_0000 - self.reload as u64);
        self.count = self.reload as u32 + (more % span) as u32;
        over + 1 + more / span
    }

    /// When it next overflows, if it counts the clock.
    fn overflow(&self) -> u64 {
        let ticks = 0x1_0000 - self.count as u64;
        ((self.at >> self.shift()) + ticks) << self.shift()
    }
}

#[derive(Debug, Default)]
pub struct Timers {
    pub t: [Timer; 4],
    /// Which timers feed the sound FIFOs, a bit each ([`Timers::feed`]).
    pub sound: u8,
}

impl Timers {
    /// Whether timer `i`'s overflows must be handled as they happen.
    fn watched(&self, i: usize) -> bool {
        self.t[i].irq()
            || self.sound >> i & 1 != 0
            || self.t.get(i + 1).is_some_and(|n| n.on() && n.cascades())
    }

    /// When a timer next overflows and it matters.
    pub fn next(&self) -> u64 {
        (0..4)
            .filter(|&i| self.t[i].counts_clock() && self.watched(i))
            .map(|i| self.t[i].overflow())
            .min()
            .unwrap_or(u64::MAX)
    }

    /// Run up to `now`, no later than [`Timers::next`]. Returns the timers
    /// that overflowed, a bit each.
    pub fn run(&mut self, now: u64) -> u8 {
        let mut hit = 0;
        for (i, t) in self.t.iter_mut().enumerate() {
            let over = if t.on() && t.cascades() && i > 0 {
                t.count += (hit >> (i - 1) & 1) as u32;
                let over = t.count > 0xFFFF;
                if over {
                    t.count = t.reload_value(now);
                }
                over
            } else {
                t.catch_up(now) > 0
            };
            hit |= (over as u8) << i;
        }
        hit
    }

    pub fn read(&mut self, reg: u32, now: u64) -> u16 {
        let t = &mut self.t[(reg >> 2 & 3) as usize];
        if reg & 2 != 0 {
            return t.control;
        }
        t.catch_up(now);
        t.count as u16
    }

    /// The reload value last written, for writes of one byte.
    pub fn reload(&self, reg: u32) -> u16 {
        self.t[(reg >> 2 & 3) as usize].reload
    }

    /// The timers `sound` feed the sound FIFOs from `now` on, a bit each.
    pub fn feed(&mut self, sound: u8, now: u64) {
        for i in 0..2 {
            self.forget(i, now);
        }
        self.sound = sound;
    }

    /// Leave out what timer `i` did until `now` if nobody watched it, as
    /// somebody is about to.
    fn forget(&mut self, i: usize, now: u64) {
        if !self.watched(i) {
            self.t[i].catch_up(now);
        }
    }

    pub fn write(&mut self, reg: u32, v: u16, now: u64) {
        let i = (reg >> 2 & 3) as usize;
        if i > 0 {
            self.forget(i - 1, now);
        }
        let t = &mut self.t[i];
        t.catch_up(now);
        if reg & 2 == 0 {
            t.old_reload = t.reload_value(now) as u16;
            t.reload = v;
            t.reload_at = now + RELOAD_DELAY;
            return;
        }
        let was_on = t.on();
        if was_on && v & 0x80 == 0 {
            t.catch_up(now + STOP_DELAY);
        }
        t.control = v & if i == 0 { CONTROL & !4 } else { CONTROL };
        if !was_on && t.on() {
            t.count = t.reload as u32;
            t.at = now + START_DELAY;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_and_reloads() {
        let mut t = Timers::default();
        t.write(0, 0xFFF0, 0);
        t.write(2, 0xC0, 0);
        assert_eq!(t.next(), START_DELAY + 16);
        assert_eq!(t.run(START_DELAY + 15), 0);
        assert_eq!(t.read(0, START_DELAY + 15), 0xFFFF);
        assert_eq!(t.run(START_DELAY + 16), 1);
        assert_eq!(t.read(0, START_DELAY + 16), 0xFFF0);
        // Nobody watches: many overflows at once.
        t.write(2, 0x80, START_DELAY + 16);
        assert_eq!(t.next(), u64::MAX);
        assert_eq!(t.read(0, START_DELAY + 16 + 16 * 100 + 3), 0xFFF3);
    }

    #[test]
    fn cascades() {
        let mut t = Timers::default();
        t.write(0, 0xFFFF, 0);
        t.write(4, 0xFFFE, 0);
        t.write(6, 0xC4, 0);
        t.write(2, 0x80, 0);
        assert_eq!(t.run(t.next()), 0b01);
        assert_eq!(t.run(t.next()), 0b11);
        assert_eq!(t.read(4, 10), 0xFFFE);
    }

    /// What the timer below did before anybody counted it doesn't count.
    #[test]
    fn a_cascade_starts_from_now() {
        let mut t = Timers::default();
        t.write(0, 0xFFF0, 0);
        t.write(2, 0x80, 0);
        // It has overflowed 6 times.
        t.write(6, 0x84, 100);
        assert_eq!((t.next(), t.run(101)), (114, 0));
        assert_eq!(t.read(4, 101), 0);
        assert_eq!(t.run(114), 0b01);
        assert_eq!(t.read(4, 114), 1);
        // Nor has the sound's timer overflowed for a FIFO.
        let mut t = Timers::default();
        t.write(0, 0xFFF0, 0);
        t.write(2, 0x80, 0);
        t.feed(1, 100);
        assert_eq!(t.next(), 114);
        assert_eq!(t.run(101), 0);
    }
}
