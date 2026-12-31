//! Konami's VRC2 and VRC4 (mappers 21, 22, 23 and 25), and VRC6 (24 and 26)
//! with its sound. From NESdev's wiki,
//! <https://www.nesdev.org/wiki/VRC2_and_VRC4>,
//! <https://www.nesdev.org/wiki/VRC_IRQ>, <https://www.nesdev.org/wiki/VRC6>
//! and <https://www.nesdev.org/wiki/VRC6_audio>.

use crate::apu::{Expansion, Mixer, count_down};
use crate::cart::{Board, Low, Mirroring, Page, Pictures};

/// CPU cycles in a scanline, times three.
const LINE: u64 = 341;

/// The interrupt of the VRC4 and later: a counter of CPU cycles, or of about
/// as many of them as a scanline has, that starts again from a value.
#[derive(Default)]
struct VrcIrq {
    latch: u8,
    counter: u8,
    /// Three times the CPU cycles until a line has passed.
    line: u64,
    /// The CPU cycle at which it was so.
    since: u64,
    by_cycle: bool,
    on: bool,
    /// Whether acknowledging it leaves it on.
    stays_on: bool,
    /// When it interrupted (CPU cycle), until acknowledged.
    raised: Option<u64>,
}

impl VrcIrq {
    /// Bring the counter up to CPU cycle `cycle`.
    fn count(&mut self, cycle: u64) {
        self.raised = self.irq_at().filter(|&at| at <= cycle);
        let n = cycle - self.since;
        self.since = cycle;
        if !self.on {
            return;
        }
        let clocks = if self.by_cycle {
            n
        } else {
            let past = LINE - self.line + n * 3;
            self.line = LINE - past % LINE;
            past / LINE
        };
        let left = 0x100 - self.counter as u64;
        self.counter = if clocks < left {
            self.counter + clocks as u8
        } else {
            let again = 0x100 - self.latch as u64;
            self.latch + ((clocks - left) % again) as u8
        };
    }

    fn control(&mut self, v: u8, cycle: u64) {
        self.count(cycle);
        self.raised = None;
        self.by_cycle = v & 4 != 0;
        self.on = v & 2 != 0;
        self.stays_on = v & 1 != 0;
        self.line = LINE;
        if self.on {
            self.counter = self.latch;
        }
    }

    fn acknowledge(&mut self, cycle: u64) {
        self.count(cycle);
        self.raised = None;
        self.on = self.stays_on;
    }

    /// As [`Board::irq_at`].
    fn irq_at(&self) -> Option<u64> {
        let left = 0x100 - self.counter as u64;
        let cycles = if self.by_cycle {
            left
        } else {
            (self.line + (left - 1) * LINE).div_ceil(3)
        };
        self.raised.or(self.on.then_some(self.since + cycles))
    }
}

/// The VRC2, and the VRC4, which also has an interrupt, one nametable for the
/// whole screen, and can swap what is at $8000 and at $C000.
pub struct Vrc4 {
    /// It is a VRC2.
    vrc2: bool,
    /// The lowest bit of the pattern banks isn't connected.
    halved: bool,
    /// The address lines that pick one of a register's four, low and high.
    lines: [u16; 2],
    prg: [u8; 2],
    swapped: bool,
    chr: [u16; 8],
    mirroring: u8,
    irq: VrcIrq,
}

impl Vrc4 {
    /// Boards differ in the address lines they use. An iNES header doesn't
    /// say which of its mapper's boards it is: then all of their lines work,
    /// as games write to addresses with the others low, on a VRC4, which does
    /// what a VRC2 does.
    pub fn new(mapper: u16, submapper: u8) -> Self {
        let lines = match (mapper, submapper) {
            (21, 1) => [1 << 1, 1 << 2],
            (21, 2) => [1 << 6, 1 << 7],
            (21, _) => [1 << 1 | 1 << 6, 1 << 2 | 1 << 7],
            (22, _) => [1 << 1, 1 << 0],
            (23, 1 | 3) => [1 << 0, 1 << 1],
            (23, 2) => [1 << 2, 1 << 3],
            (23, _) => [1 << 0 | 1 << 2, 1 << 1 | 1 << 3],
            (_, 1 | 3) => [1 << 1, 1 << 0],
            (_, 2) => [1 << 3, 1 << 2],
            _ => [1 << 1 | 1 << 3, 1 << 0 | 1 << 2],
        };
        Vrc4 {
            vrc2: mapper == 22 || submapper == 3,
            halved: mapper == 22,
            lines,
            prg: [0; 2],
            swapped: false,
            chr: [0; 8],
            mirroring: 0,
            irq: VrcIrq::default(),
        }
    }
}

impl Board for Vrc4 {
    fn write(&mut self, addr: u16, v: u8, cycle: u64) {
        let [low, high] = self.lines.map(|lines| (addr & lines != 0) as usize);
        let r = high * 2 + low;
        match (addr >> 12, r) {
            (0x8, _) => self.prg[0] = v & 0x1F,
            (0xA, _) => self.prg[1] = v & 0x1F,
            (0x9, 2) if !self.vrc2 => self.swapped = v & 2 != 0,
            (0x9, 3) if !self.vrc2 => {}
            // A VRC2 has only bit 0, and one of its games writes $FF. What
            // has more than two bits comes from no VRC4 game.
            (0x9, _) => self.mirroring = if self.vrc2 || v > 3 { v & 1 } else { v },
            (0xF, _) if self.vrc2 => {}
            (0xF, 0) => {
                self.irq.count(cycle);
                self.irq.latch = self.irq.latch & 0xF0 | v & 0xF;
            }
            (0xF, 1) => {
                self.irq.count(cycle);
                self.irq.latch = self.irq.latch & 0xF | v << 4;
            }
            (0xF, 2) => self.irq.control(v, cycle),
            (0xF, _) => self.irq.acknowledge(cycle),
            (page, _) => {
                let bank = &mut self.chr[(page as usize - 0xB) * 2 + high];
                *bank = match low {
                    0 => *bank & 0x1F0 | v as u16 & 0xF,
                    _ => *bank & 0xF | (v as u16 & 0x1F) << 4,
                };
            }
        }
    }

    fn prg(&self, last: usize) -> [usize; 3] {
        let [a, b] = self.prg.map(usize::from);
        // On a ROM of one 16 KiB bank there is no other.
        let fixed = last.saturating_sub(1);
        if self.swapped {
            [fixed, b, a]
        } else {
            [a, b, fixed]
        }
    }

    fn fixed_from(&self) -> usize {
        if self.vrc2 { 6 } else { 7 }
    }

    fn usually_fixed_from(&self) -> usize {
        6
    }

    fn pictures(&self) -> Pictures {
        let chr = self.chr.map(|bank| bank as usize >> self.halved as u8);
        Pictures::Banks(chr, Mirroring::numbered(self.mirroring))
    }

    fn irq_at(&self) -> Option<u64> {
        self.irq.irq_at()
    }
}

/// The address of a VRC6's register, by the number of its board's mapper, as
/// mapper 24 has them.
fn vrc6_register(mapper: u16, addr: u16) -> u16 {
    let swapped = (addr & 1) << 1 | addr >> 1 & 1;
    addr & 0xF000 | if mapper == 26 { swapped } else { addr & 3 }
}

/// The VRC6, which can also have nametables in ROM.
pub struct Vrc6 {
    mapper: u16,
    /// A 16 KiB bank at $8000, and an 8 KiB one at $C000.
    prg: [u8; 2],
    chr: [u8; 8],
    /// $B003: how the pattern banks' registers are used, and RAM.
    style: u8,
    irq: VrcIrq,
}

impl Vrc6 {
    pub fn new(mapper: u16) -> Self {
        Vrc6 {
            mapper,
            prg: [0; 2],
            chr: [0; 8],
            style: 0,
            irq: VrcIrq::default(),
        }
    }
}

impl Board for Vrc6 {
    fn write(&mut self, addr: u16, v: u8, cycle: u64) {
        let addr = vrc6_register(self.mapper, addr);
        let r = addr as usize & 3;
        match addr {
            0x8000..=0x8003 => self.prg[0] = v & 0xF,
            0xC000..=0xC003 => self.prg[1] = v & 0x1F,
            0xB003 => self.style = v,
            0xD000..=0xD003 => self.chr[r] = v,
            0xE000..=0xE003 => self.chr[4 + r] = v,
            0xF000 => {
                self.irq.count(cycle);
                self.irq.latch = v;
            }
            0xF001 => self.irq.control(v, cycle),
            0xF002 => self.irq.acknowledge(cycle),
            _ => {}
        }
    }

    fn prg(&self, _last: usize) -> [usize; 3] {
        let [a, b] = self.prg.map(usize::from);
        [a * 2, a * 2 + 1, b]
    }

    fn first_is_pair(&self) -> bool {
        true
    }

    fn low(&self) -> Low {
        if self.style & 0x80 != 0 {
            Low::Ram(0)
        } else {
            Low::Nothing
        }
    }

    fn pictures(&self) -> Pictures {
        let r = |i: usize| self.chr[i] as usize;
        let (style, mode) = (self.style, self.style & 3);
        // Whether something else can give a bank's lowest bit.
        let odd_even = style & 0x20 != 0;
        let bank = |i: usize, odd: usize| if odd_even { r(i) & !1 | odd } else { r(i) };
        Pictures::Pages(std::array::from_fn(|w| {
            if w < 8 {
                // Some are 2 KiB.
                return Page::Chr(match mode {
                    1 => bank(w / 2, w % 2),
                    2 | 3 if w >= 4 => bank(4 + (w - 4) / 2, w % 2),
                    _ => r(w),
                });
            }
            let (across, down) = (w % 2, (w - 8) / 2);
            let i = match style & 7 {
                0 | 6 | 7 => 6 + down,
                1 | 5 => 4 + w - 8,
                _ => 6 + across,
            };
            let bank = match (mode, style >> 2 & 3) {
                (0, 0) | (3, 1) => bank(i, across),
                (0, 1) | (3, 0) => bank(i, down),
                (0, 2) | (3, 3) => bank(i, 0),
                (0, 3) | (3, 2) => bank(i, 1),
                _ => r(i),
            };
            if style & 0x10 != 0 {
                Page::Chr(bank)
            } else {
                Page::Console(bank % 2)
            }
        }))
    }

    fn irq_at(&self) -> Option<u64> {
        self.irq.irq_at()
    }
}

/// The VRC6's sound: two pulses and a sawtooth.
pub struct Vrc6Sound {
    mapper: u16,
    pulses: [Vrc6Pulse; 2],
    saw: Saw,
    /// $9003 stops them all, or has them run 16 or 256 times as fast.
    stopped: bool,
    shift: u8,
}

#[derive(Default)]
struct Vrc6Pulse {
    volume: u8,
    /// It is high for one more of its 16 steps than this, the last ones.
    duty: u8,
    always_high: bool,
    wave: Wave,
}

#[derive(Default)]
struct Saw {
    rate: u8,
    level: u8,
    wave: Wave,
}

/// What the three have in common: steps, one every so many CPU cycles.
#[derive(Default)]
struct Wave {
    on: bool,
    period: u16,
    timer: u64,
    /// How many it is into the wave, from 0 when it is turned on.
    step: u8,
}

impl Wave {
    fn write(&mut self, high: bool, v: u8) {
        let [low, top] = self.period.to_le_bytes();
        if high {
            self.period = u16::from_le_bytes([low, v & 0xF]);
            self.on = v & 0x80 != 0;
            if !self.on {
                self.step = 0;
            }
        } else {
            self.period = u16::from_le_bytes([v, top]);
        }
    }

    fn every(&self, shift: u8) -> u64 {
        (self.period >> shift) as u64 + 1
    }

    /// CPU cycles until the `n`th step from now.
    fn until(&self, n: u8, shift: u8) -> u64 {
        self.timer.max(1) + (n as u64 - 1) * self.every(shift)
    }

    /// Go on for `n` cycles. Returns the steps to take.
    fn advance(&mut self, n: u64, shift: u8) -> u64 {
        let every = self.every(shift);
        let steps = count_down(&mut self.timer, n, every);
        if self.on { steps } else { 0 }
    }
}

impl Vrc6Pulse {
    /// The first step that is high.
    fn rises(&self) -> u8 {
        15 - self.duty
    }

    fn output(&self) -> u8 {
        let high = self.always_high || self.wave.step >= self.rises();
        if self.wave.on && high { self.volume } else { 0 }
    }
}

impl Vrc6Sound {
    pub fn new(mapper: u16) -> Self {
        Vrc6Sound {
            mapper,
            pulses: Default::default(),
            saw: Saw::default(),
            stopped: false,
            shift: 0,
        }
    }
}

impl Expansion for Vrc6Sound {
    fn takes(&self, addr: u16) -> bool {
        (0x9000..0xC000).contains(&addr) && vrc6_register(self.mapper, addr) != 0xB003
    }

    fn write(&mut self, addr: u16, v: u8, _cycle: u64) {
        let addr = vrc6_register(self.mapper, addr);
        let high = addr & 3 == 2;
        match addr {
            0x9003 => {
                self.stopped = v & 1 != 0;
                self.shift = match v & 6 {
                    0 => 0,
                    2 => 4,
                    _ => 8,
                };
            }
            0x9000 | 0xA000 => {
                let p = &mut self.pulses[addr as usize >> 13 & 1];
                p.volume = v & 0xF;
                p.duty = v >> 4 & 7;
                p.always_high = v & 0x80 != 0;
            }
            0x9001 | 0x9002 | 0xA001 | 0xA002 => {
                self.pulses[addr as usize >> 13 & 1].wave.write(high, v);
            }
            0xB000 => self.saw.rate = v & 0x3F,
            0xB001 | 0xB002 => {
                self.saw.wave.write(high, v);
                if !self.saw.wave.on {
                    self.saw.level = 0;
                }
            }
            _ => {}
        }
    }

    fn holds(&self) -> u64 {
        if self.stopped {
            return u64::MAX;
        }
        let mut holds = u64::MAX;
        for p in &self.pulses {
            if p.wave.on && p.volume != 0 && !p.always_high {
                let step = p.wave.step;
                let next = if step < p.rises() { p.rises() } else { 16 };
                holds = holds.min(p.wave.until(next - step, self.shift));
            }
        }
        let Saw { rate, level, wave } = &self.saw;
        if wave.on && (*rate != 0 || *level != 0) {
            holds = holds.min(wave.until(2 - wave.step % 2, self.shift));
        }
        holds
    }

    fn advance(&mut self, n: u64) {
        if self.stopped {
            return;
        }
        for p in &mut self.pulses {
            let steps = p.wave.advance(n, self.shift);
            p.wave.step = (p.wave.step as u64 + steps) as u8 % 16;
        }
        let saw = &mut self.saw;
        for _ in 0..saw.wave.advance(n, self.shift) {
            saw.wave.step += 1;
            if saw.wave.step == 14 {
                (saw.wave.step, saw.level) = (0, 0);
            } else if saw.wave.step.is_multiple_of(2) {
                saw.level = saw.level.wrapping_add(saw.rate);
            }
        }
    }

    /// A pulse is as loud as the console's, and they are the wrong way up.
    fn output(&self, mixer: &Mixer) -> f32 {
        let [a, b] = &self.pulses;
        let sum = a.output() + b.output() + (self.saw.level >> 3);
        -(sum as f32) / 15.0 * mixer.loudest_pulse()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apu::tests::{mixer, no_change_is_missed_by, play};
    use crate::cart::Cartridge;
    use crate::machine::Machine;
    use hoist_interp::Bus;

    /// 128 KiB of PRG ROM, each 8 KiB bank full of its number, and 256 KiB of
    /// CHR ROM, as its 1 KiB banks.
    fn machine(mapper: u8, submapper: u8) -> Machine {
        let mut rom = b"NES\x1A\x08\x20".to_vec();
        rom.extend([mapper << 4, mapper & 0xF0 | 8, submapper << 4]);
        rom.resize(16, 0);
        rom.extend((0..16).flat_map(|bank| [bank; 0x2000]));
        rom.extend((0..=255).flat_map(|bank| [bank; 0x400]));
        Machine::new(Cartridge::new(&rom).unwrap())
    }

    /// Each board's four addresses for a register, and what else it is.
    #[test]
    fn boards_have_their_own_address_lines() {
        for (mapper, submapper, at, vrc2) in [
            (21, 1, [0, 2, 4, 6], false),
            (21, 2, [0, 0x40, 0x80, 0xC0], false),
            (21, 0, [0, 2, 4, 6], false),
            (21, 0, [0, 0x40, 0x80, 0xC0], false),
            (22, 0, [0, 2, 1, 3], true),
            (23, 1, [0, 1, 2, 3], false),
            (23, 2, [0, 4, 8, 12], false),
            (23, 3, [0, 1, 2, 3], true),
            (23, 0, [0, 1, 2, 3], false),
            (23, 0, [0, 4, 8, 12], false),
            (25, 1, [0, 2, 1, 3], false),
            (25, 2, [0, 8, 4, 12], false),
            (25, 3, [0, 2, 1, 3], true),
            (25, 0, [0, 2, 1, 3], false),
            (25, 0, [0, 8, 4, 12], false),
        ] {
            let case = format!("mapper {mapper}.{submapper} at {at:x?}");
            let mut m = machine(mapper, submapper);
            let mut set = |r: u32, v: u8| m.write8((r & 0xF000) + at[r as usize & 3], v);
            for bank in 0..8 {
                let (r, v) = (0xB000 + (bank >> 1) * 0x1000 + (bank & 1) * 2, bank as u8);
                set(r, 0xF0 | (v * 3 + 1) & 0xF);
                set(r + 1, 0xE0 | v);
            }
            set(0x8000, 0x23);
            set(0xA000, 5);
            set(0x9000, 0xFF);
            let seen: Vec<u8> = (0..8).map(|w| m.cart.chr_read(w * 0x400)).collect();
            let halved = (mapper == 22) as u8;
            let banks = (0..8).map(|v| (v << 4 | (v * 3 + 1) & 0xF) >> halved);
            assert!(banks.eq(seen), "{case}");
            let banks = |m: &mut Machine| [0x8000, 0xA000, 0xC000, 0xE000].map(|a| m.read8(a));
            assert_eq!(banks(&mut m), [3, 5, 14, 15], "{case}");
            assert_eq!(m.cart.never_switched(6), vrc2.then_some(14), "{case}");
            assert_eq!(m.cart.fixed_bank(6, None), Some(14), "{case}");
            let page = |m: &Machine, a| m.cart.nametable_index(a) / 0x400;
            assert_eq!((page(&m, 0x2400), page(&m, 0x2800)), (0, 1), "{case}");
            // Only the VRC4 has the rest.
            m.write8(0x9000 + at[2], 2);
            m.write8(0x9000, if vrc2 { 2 } else { 3 });
            let (swapped, pages) = if vrc2 {
                ([3, 5, 14, 15], (1, 0))
            } else {
                ([14, 5, 3, 15], (1, 1))
            };
            assert_eq!(banks(&mut m), swapped, "{case}");
            assert_eq!((page(&m, 0x2400), page(&m, 0x2800)), pages, "{case}");
            m.write8(0xF000 + at[2], 6);
            assert_eq!(m.cart.irq_at.is_some(), !vrc2, "{case}");
        }
    }

    /// As the wiki describes it, a cycle at a time.
    #[derive(Default)]
    struct Slow {
        latch: u8,
        control: u8,
        counter: u8,
        prescaler: i32,
        raised: Option<u64>,
    }

    impl Slow {
        fn cycle(&mut self, now: u64) {
            if self.control & 2 == 0 {
                return;
            }
            if self.control & 4 == 0 {
                self.prescaler -= 3;
                if self.prescaler > 0 {
                    return;
                }
                self.prescaler += 341;
            }
            if self.counter == 0xFF {
                self.counter = self.latch;
                self.raised.get_or_insert(now);
            } else {
                self.counter += 1;
            }
        }
    }

    #[test]
    fn it_interrupts_when_counting_says() {
        let (mut irq, mut slow) = (VrcIrq::default(), Slow::default());
        irq.line = LINE;
        slow.prescaler = 341;
        let mut seed = 0x2545_F491u32;
        let mut now = 0;
        let mut interrupts = 0;
        for _ in 0..20_000 {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            for _ in 0..seed >> 8 & [0xF, 0x7F, 0x3FF, 0x3FF][seed as usize & 3] {
                now += 1;
                slow.cycle(now);
                let seen = irq.irq_at().filter(|&at| at <= now);
                assert_eq!(seen, slow.raised);
            }
            let v = (seed >> 24) as u8;
            match seed >> 4 & 3 {
                0 => {
                    irq.count(now);
                    (irq.latch, slow.latch) = (v | 0xC0, v | 0xC0);
                }
                1 => {
                    irq.control(v, now);
                    (slow.control, slow.prescaler, slow.raised) = (v, 341, None);
                    if v & 2 != 0 {
                        slow.counter = slow.latch;
                    }
                }
                _ => {
                    interrupts += irq.irq_at().is_some_and(|at| at <= now) as u32;
                    irq.acknowledge(now);
                    slow.raised = None;
                    slow.control = slow.control & 5 | (slow.control & 1) << 1;
                }
            }
        }
        assert!(interrupts > 100, "{interrupts}");
    }

    #[test]
    fn the_vrc6_has_two_boards_with_their_address_lines_swapped() {
        for (mapper, at) in [(24, [0, 1, 2, 3]), (26, [0, 2, 1, 3])] {
            let mut m = machine(mapper, 0);
            let mut set = |r: u32, v: u8| m.write8((r & 0xF000) + at[r as usize & 3], v);
            set(0xB003, 0xA0);
            for r in 0..8 {
                set(0xD000 + (r & 4) * 0x400 + (r & 3), 0x90 + r as u8);
            }
            set(0x8000, 0xF3);
            set(0xC000, 0xE4);
            set(0xF000, 0xFE);
            set(0xF001, 6); // in two cycles
            let seen: Vec<u8> = (0..8).map(|w| m.cart.chr_read(w * 0x400)).collect();
            assert!((0x90..0x98).eq(seen), "mapper {mapper}");
            let banks = [0x8000, 0xA000, 0xC000, 0xE000].map(|a| m.read8(a));
            assert_eq!(banks, [6, 7, 4, 15], "mapper {mapper}");
            assert!(m.cart.can_map(6, 4) && !m.cart.can_map(6, 5) && m.cart.can_map(6, 6));
            assert_eq!(m.cart.irq_at, Some(2 * 3), "mapper {mapper}");
            m.cycles += 100;
            m.write8(0xF000 + at[2], 0);
            assert_eq!(m.cart.irq_at, None, "mapper {mapper}");
            // RAM is there only while it is on.
            m.write8(0x6000, 9);
            assert_eq!(m.read8(0x6000), 9);
            m.write8(0xB000 + at[3], 0x20);
            assert_eq!(m.read8(0x6000), 0x60);
        }
    }

    /// The wiki's tables of what each value of $B003 does: the registers
    /// used for the patterns, then for the nametables, with `e` and `o` for
    /// an even or odd bank whatever the register's lowest bit is.
    #[test]
    fn the_vrc6s_pictures_follow_its_style() {
        let patterns = [
            "0 1 2 3 4 5 6 7",
            "0e 0o 1e 1o 2e 2o 3e 3o",
            "0 1 2 3 4e 4o 5e 5o",
            "0 1 2 3 4e 4o 5e 5o",
        ];
        for (style, nametables) in [
            (0x0, "6e 6o 7e 7o"),
            (0x4, "6e 7e 6o 7o"),
            (0x8, "6e 6e 7e 7e"),
            (0xC, "6o 7o 6o 7o"),
            (0x1, "4 5 6 7"),
            (0x5, "4 5 6 7"),
            (0x9, "4 5 6 7"),
            (0xD, "4 5 6 7"),
            (0x2, "6 7 6 7"),
            (0x6, "6 6 7 7"),
            (0xA, "6 7 6 7"),
            (0xE, "6 6 7 7"),
            (0x3, "6e 7e 6o 7o"),
            (0x7, "6e 6o 7e 7o"),
            (0xB, "6o 7o 6o 7o"),
            (0xF, "6e 6e 7e 7e"),
        ] {
            let mut m = machine(24, 0);
            let registers = [0x11, 0x20, 0x33, 0x42, 0x55, 0x64, 0x77, 0x86];
            for (r, v) in (0..).zip(registers) {
                m.write8(0xD000 + (r & 4) * 0x400 + (r & 3), v);
            }
            let banks = |names: &str, plain: bool| -> Vec<u8> {
                let bank = |name: &str| {
                    let v = registers[name[..1].parse::<usize>().unwrap()];
                    match &name[1..] {
                        "e" if !plain => v & !1,
                        "o" if !plain => v | 1,
                        _ => v,
                    }
                };
                names.split(' ').map(bank).collect()
            };
            let patterns = patterns[style as usize & 3];
            // Without bit 5, the registers have all of their bits.
            for plain in [false, true] {
                let v = style | if plain { 0 } else { 0x20 };
                m.write8(0xB003, v | 0x10);
                let vram = [0; 0x800];
                let seen: Vec<u8> = (0..12)
                    .map(|w| m.cart.ppu_read(&vram, w * 0x400, false))
                    .collect();
                let expected = [banks(patterns, plain), banks(nametables, plain)].concat();
                assert_eq!(seen, expected, "{v:x}");
                // From the console's memory, only that bit counts.
                m.write8(0xB003, v);
                for w in [0, 1, 2, 3] {
                    let at = 0x2000 + w * 0x400;
                    let bit = expected[8 + w as usize] % 2;
                    m.cart.ppu_write(&mut [], at, bit + 7, false);
                    let same = (0..4).filter(|&o| expected[8 + o] % 2 == bit);
                    for o in same {
                        let at = 0x2000 + o as u16 * 0x400;
                        assert_eq!(m.cart.ppu_read(&vram, at, false), bit + 7, "{v:x}");
                    }
                }
            }
        }
    }

    fn sound(writes: &[(u16, u8)]) -> Vrc6Sound {
        let mut s = Vrc6Sound::new(24);
        for &(at, v) in writes {
            assert!(s.takes(at));
            s.write(at, v, 0);
        }
        s
    }

    #[test]
    fn the_vrc6s_pulses_have_their_pitch_duty_and_volume() {
        let mixer = mixer();
        let full = mixer.loudest_pulse();
        for (v, high) in [(0x0F, 1), (0x3F, 4), (0x7F, 8), (0x8F, 16)] {
            let mut s = sound(&[(0xA000, v), (0xA001, 0x20), (0xA002, 0x81)]);
            let heard = play(&mut s, &mixer, 16 * 0x121 * 5);
            let on = heard.iter().filter(|&&v| v == -full).count();
            assert!(on.abs_diff(high * 0x121 * 5) <= 0x121, "{v:x}: {on}");
            let ups = heard.windows(2).filter(|w| w[0] != 0.0 && w[1] == 0.0);
            assert_eq!(ups.count(), if high == 16 { 0 } else { 5 }, "{v:x}");
        }
        // Sixteen times as fast, then stopped where it is.
        let mut s = sound(&[(0xA000, 0x7F), (0xA001, 0x20), (0xA002, 0x81), (0x9003, 2)]);
        let heard = play(&mut s, &mixer, 16 * 0x13 * 5);
        let ups = heard.windows(2).filter(|w| w[0] != 0.0 && w[1] == 0.0);
        assert!((4..=5).contains(&ups.count()));
        s.write(0x9003, 1, 0);
        let still = play(&mut s, &mixer, 1000);
        assert!(still.iter().all(|&v| v == still[0]));
    }

    #[test]
    fn the_vrc6s_saw_climbs_six_times() {
        let mixer = mixer();
        let unit = mixer.loudest_pulse() / 15.0;
        // The wiki's example, a step every ten cycles.
        let mut s = sound(&[(0xB000, 8), (0xB001, 9), (0xB002, 0x80)]);
        let heard = play(&mut s, &mixer, 280);
        let levels: Vec<u32> = heard.iter().map(|v| (-v / unit).round() as u32).collect();
        let first = levels.iter().position(|&l| l == 1).unwrap();
        let steps: Vec<u32> = levels[first..].iter().step_by(20).copied().collect();
        assert_eq!(steps[..8], [1, 2, 3, 4, 5, 6, 0, 1]);
        // Off, it starts over.
        s.write(0xB002, 0, 0);
        assert_eq!((s.output(&mixer), s.saw.wave.step), (0.0, 0));
    }

    #[test]
    fn no_change_in_the_vrc6s_sound_is_missed() {
        no_change_is_missed_by(
            || Box::new(Vrc6Sound::new(24)),
            |r| {
                let v = (r >> 8) as u8;
                match r & 0xF {
                    r @ 0..=2 => (0x9000 + r as u16, v),
                    r @ 3..=5 => (0xA000 + r as u16 - 3, v),
                    r @ 6..=8 => (0xB000 + r as u16 - 6, v),
                    // Short periods, which have the most to miss.
                    9 | 10 => (0x9002, v & 0x80 | v & 1),
                    11 | 12 => (0xB002, 0x80),
                    13 => (0x9003, if v < 64 { v } else { 0 }),
                    _ => (0xB000, v),
                }
            },
        );
    }
}
