//! Konami's VRC2 and VRC4 (mappers 21, 22, 23 and 25). From NESdev's wiki,
//! <https://www.nesdev.org/wiki/VRC2_and_VRC4> and
//! <https://www.nesdev.org/wiki/VRC_IRQ>.

use crate::cart::{Board, Mirroring};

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

    fn chr(&self) -> [usize; 8] {
        self.chr.map(|bank| bank as usize >> self.halved as u8)
    }

    fn mirroring(&self) -> Mirroring {
        Mirroring::numbered(self.mirroring)
    }

    fn irq_at(&self) -> Option<u64> {
        self.irq.irq_at()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
}
