//! The four DMA channels' registers. The machine does the transfers, a unit
//! at a time, so that a channel with a lower number can cut in.

/// When a channel starts, as in its control register.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Start {
    Now,
    VBlank,
    HBlank,
    /// The sound FIFOs asking for more (channels 1 and 2), or a line of
    /// video capture (channel 3).
    Special,
}

/// Cycles from a channel's trigger until it takes the bus.
pub const DELAY: u64 = 2;

#[derive(Debug, Clone, Copy)]
pub struct Channel {
    pub sad: u32,
    pub dad: u32,
    pub count: u16,
    pub control: u16,
    /// Where it is: copies the registers were loaded into.
    pub src: u32,
    pub dst: u32,
    pub left: u32,
    /// The last value read. Reads from where a channel can't read give it again.
    pub latch: u32,
    /// When it takes the bus ([`u64::MAX`] while it waits for a trigger).
    pub at: u64,
    /// It has moved something since its trigger.
    pub moving: bool,
}

impl Default for Channel {
    fn default() -> Self {
        Channel {
            sad: 0,
            dad: 0,
            count: 0,
            control: 0,
            src: 0,
            dst: 0,
            left: 0,
            latch: 0,
            at: u64::MAX,
            moving: false,
        }
    }
}

impl Channel {
    pub fn on(&self) -> bool {
        self.control & 0x8000 != 0
    }

    pub fn irq(&self) -> bool {
        self.control & 0x4000 != 0
    }

    pub fn start(&self) -> Start {
        match self.control >> 12 & 3 {
            0 => Start::Now,
            1 => Start::VBlank,
            2 => Start::HBlank,
            _ => Start::Special,
        }
    }

    pub fn repeats(&self) -> bool {
        self.control & 0x200 != 0
    }

    pub fn words(&self) -> bool {
        self.control & 0x400 != 0
    }

    /// How far the source moves per unit.
    pub fn src_step(&self) -> i32 {
        step(self.control >> 7 & 3, self.words())
    }

    pub fn dst_step(&self) -> i32 {
        step(self.control >> 5 & 3, self.words())
    }
}

fn step(mode: u16, words: bool) -> i32 {
    let size = if words { 4 } else { 2 };
    match mode {
        1 => -size,
        2 => 0,
        _ => size,
    }
}

#[derive(Debug, Default)]
pub struct Dma {
    pub ch: [Channel; 4],
}

impl Dma {
    /// Whether channel `i` serves a sound FIFO.
    pub fn is_sound(&self, i: usize) -> bool {
        (i == 1 || i == 2) && self.ch[i].start() == Start::Special
    }

    /// When a channel next takes the bus.
    pub fn next(&self) -> u64 {
        self.ch.iter().map(|c| c.at).min().unwrap_or(u64::MAX)
    }

    /// The channel that has the bus at `now`.
    pub fn ready(&self, now: u64) -> Option<usize> {
        self.ch.iter().position(|c| c.at <= now)
    }

    /// Something happened at `now` that starts channels waiting for `start`.
    pub fn trigger(&mut self, start: Start, now: u64) {
        for i in 0..4 {
            if start != Start::Special {
                self.trigger_one(i, start, now);
            }
        }
    }

    pub fn trigger_one(&mut self, i: usize, start: Start, now: u64) {
        let c = &mut self.ch[i];
        if c.on() && c.start() == start && c.at == u64::MAX {
            c.at = now + DELAY;
            c.moving = false;
        }
    }

    fn load_count(&mut self, i: usize) {
        let max = if i == 3 { 0x1_0000 } else { 0x4000 };
        let sound = self.is_sound(i);
        let c = &mut self.ch[i];
        c.left = match c.count as u32 & (max - 1) {
            _ if sound => 4,
            0 => max,
            n => n,
        };
    }

    /// Write the half of a register at `reg`, an offset from the first
    /// channel's first. `v` keeps the bits a byte write leaves alone.
    pub fn write(&mut self, reg: u32, v: u16, now: u64) {
        let (i, reg) = ((reg / 12) as usize, reg % 12);
        let c = &mut self.ch[i];
        let low = |r: u32| r & 0xFFFF_0000 | v as u32;
        let high = |r: u32| r & 0xFFFF | (v as u32) << 16;
        match reg {
            0 => c.sad = low(c.sad),
            2 => c.sad = high(c.sad),
            4 => c.dad = low(c.dad),
            6 => c.dad = high(c.dad),
            8 => c.count = v,
            _ => {
                let was_on = c.on();
                c.control = v & if i == 3 { 0xFFE0 } else { 0xF7E0 };
                if !c.on() {
                    c.at = u64::MAX;
                    return;
                }
                if was_on {
                    return;
                }
                let align = if c.words() { !3 } else { !1 };
                c.src = c.sad & if i == 0 { 0x07FF_FFFF } else { 0x0FFF_FFFF } & align;
                c.dst = c.dad & if i == 3 { 0x0FFF_FFFF } else { 0x07FF_FFFF } & align;
                c.at = u64::MAX;
                self.load_count(i);
                self.trigger_one(i, Start::Now, now);
            }
        }
    }

    /// Channel `i` has moved its last unit.
    pub fn finish(&mut self, i: usize) {
        let c = &mut self.ch[i];
        c.at = u64::MAX;
        c.moving = false;
        if !c.repeats() || c.start() == Start::Now {
            c.control &= 0x7FFF;
            return;
        }
        if c.control >> 5 & 3 == 3 {
            c.dst = c.dad & if i == 3 { 0x0FFF_FFFF } else { 0x07FF_FFFF };
            c.dst &= if c.words() { !3 } else { !1 };
        }
        self.load_count(i);
    }
}
