//! Sunsoft's FME-7 (mapper 69), with the sound of its 5B version. From
//! NESdev's wiki, <https://www.nesdev.org/wiki/Sunsoft_FME-7> and
//! <https://www.nesdev.org/wiki/Sunsoft_5B_audio>.

use crate::apu::{Expansion, Mixer};
use crate::cart::{Board, Low, Mirroring};

/// Sixteen registers, written by number, and a counter of CPU cycles.
#[derive(Default)]
pub struct Fme7 {
    select: u8,
    chr: [u8; 8],
    /// What is at $6000, $8000, $A000 and $C000.
    prg: [u8; 4],
    mirroring: u8,
    /// It counts down, and interrupts as it goes past 0.
    counter: u16,
    /// The CPU cycle at which it had that value.
    since: u64,
    counts: bool,
    interrupts: bool,
    /// When it interrupted (CPU cycle), until acknowledged.
    raised: Option<u64>,
}

impl Fme7 {
    /// Bring the counter up to CPU cycle `cycle`.
    fn count(&mut self, cycle: u64) {
        self.raised = self.irq_at().filter(|&at| at <= cycle);
        if self.counts {
            self.counter = self.counter.wrapping_sub((cycle - self.since) as u16);
        }
        self.since = cycle;
    }
}

impl Board for Fme7 {
    fn write(&mut self, addr: u16, v: u8, cycle: u64) {
        match (addr >> 13, self.select) {
            (4, _) => self.select = v & 0xF,
            (5, r @ 0..=7) => self.chr[r as usize] = v,
            (5, r @ 8..=11) => self.prg[r as usize - 8] = v,
            (5, 12) => self.mirroring = v & 3,
            (5, r) => {
                self.count(cycle);
                let [low, high] = self.counter.to_le_bytes();
                match r {
                    13 => {
                        self.raised = None;
                        self.interrupts = v & 1 != 0;
                        self.counts = v & 0x80 != 0;
                    }
                    14 => self.counter = u16::from_le_bytes([v, high]),
                    _ => self.counter = u16::from_le_bytes([low, v]),
                }
            }
            _ => {}
        }
    }

    fn prg(&self, _last: usize) -> [usize; 3] {
        let [_, a, b, c] = self.prg;
        [a, b, c].map(|bank| bank as usize & 0x3F)
    }

    fn low(&self) -> Low {
        let bank = self.prg[0] as usize & 0x3F;
        match self.prg[0] >> 6 {
            0 | 2 => Low::Rom(bank),
            1 => Low::Nothing,
            _ => Low::Ram(bank),
        }
    }

    fn low_can_be_rom(&self) -> bool {
        true
    }

    fn chr(&self) -> [usize; 8] {
        self.chr.map(usize::from)
    }

    fn mirroring(&self) -> Mirroring {
        Mirroring::numbered(self.mirroring)
    }

    fn irq_at(&self) -> Option<u64> {
        let next = self.since + self.counter as u64 + 1;
        let will = self.counts && self.interrupts;
        self.raised.or(will.then_some(next))
    }
}

/// A counter that starts again once it gets to its period.
#[derive(Default)]
struct Counter(u32);

impl Counter {
    /// How many more ticks until it does.
    fn left(&self, period: u32) -> u32 {
        period.saturating_sub(self.0).max(1)
    }

    /// Count `ticks`. Returns how many times it did.
    fn count(&mut self, ticks: u32, period: u32) -> u32 {
        let left = self.left(period);
        if ticks < left {
            self.0 += ticks;
            return 0;
        }
        self.0 = (ticks - left) % period;
        1 + (ticks - left) / period
    }
}

/// The 5B's sound, a Yamaha YM2149: three square waves, a noise and an
/// envelope, which any of them can use.
pub struct Sunsoft5b {
    select: u8,
    regs: [u8; 16],
    tones: [Counter; 3],
    /// Whether each square wave is high.
    high: [bool; 3],
    noise: Counter,
    lfsr: u32,
    envelope: Counter,
    /// How many steps into its shape the envelope is, 32 to a ramp.
    step: u32,
    /// CPU cycles, up to 32.
    clock: u64,
    /// How loud each of the envelope's 32 levels is, the loudest being 1.
    levels: [f32; 32],
}

/// CPU cycles between the tones' ticks and the envelope's. The noise's are
/// twice as far apart.
const TICK: u64 = 16;
/// How loud a wave is next to the console's pulse, both at their loudest. At
/// volume 12 it was measured to be 2.4 dB below that.
const LOUDEST: f32 = 2.135;

impl Default for Sunsoft5b {
    fn default() -> Self {
        let mut levels = [0.0; 32];
        let mut level = 1.0;
        // Each is 1.5 dB below the next, and the last two are silent.
        for l in levels[2..].iter_mut().rev() {
            *l = level;
            level *= 0.841_395_14;
        }
        Sunsoft5b {
            select: 0,
            regs: [0; 16],
            tones: Default::default(),
            high: [false; 3],
            noise: Counter::default(),
            lfsr: 1,
            envelope: Counter::default(),
            step: 0,
            clock: 0,
            levels,
        }
    }
}

impl Sunsoft5b {
    fn period(&self, low: usize, mask: u16) -> u32 {
        let period = u16::from_le_bytes([self.regs[low], self.regs[low + 1]]) & mask;
        period.max(1) as u32
    }

    fn tone_period(&self, i: usize) -> u32 {
        self.period(i * 2, 0xFFF)
    }

    fn noise_period(&self) -> u32 {
        (self.regs[6] & 0x1F).max(1) as u32
    }

    fn envelope_period(&self) -> u32 {
        self.period(11, 0xFFFF)
    }

    /// Whether channel `i` has the tone and the noise.
    fn has(&self, i: usize) -> [bool; 2] {
        [self.regs[7] >> i & 1 == 0, self.regs[7] >> (i + 3) & 1 == 0]
    }

    /// Whether the envelope stays as it is after its first ramp.
    fn envelope_ends(&self) -> bool {
        self.regs[13] & 9 != 8
    }

    /// The envelope's level.
    fn envelope(&self) -> usize {
        let [goes_on, up, turns, holds] = [8, 4, 2, 1].map(|bit| self.regs[13] & bit != 0);
        let at = self.step as usize % 32;
        let (ramp, up) = match self.step / 32 {
            0 => (true, up),
            _ if !goes_on => return 0,
            n => (!holds, up ^ (turns && (holds || n % 2 == 1))),
        };
        match (ramp, up) {
            (true, true) => at,
            (true, false) => 31 - at,
            (false, up) => up as usize * 31,
        }
    }

    /// Channel `i`'s level when it is high.
    fn level(&self, i: usize) -> usize {
        match self.regs[8 + i] {
            v if v & 0x10 != 0 => self.envelope(),
            v => (v as usize & 0xF) * 2 + 1,
        }
    }
}

impl Expansion for Sunsoft5b {
    fn takes(&self, addr: u16) -> bool {
        addr >= 0xC000
    }

    fn write(&mut self, addr: u16, v: u8, _cycle: u64) {
        if addr < 0xE000 {
            self.select = v;
        } else if let Some(reg) = self.regs.get_mut(self.select as usize) {
            *reg = v;
            if self.select == 13 {
                self.step = 0;
                self.envelope = Counter::default();
            }
        }
    }

    fn holds(&self) -> u64 {
        let tick = |left: u32, every: u64| left as u64 * every - self.clock % every;
        let mut holds = u64::MAX;
        for i in 0..3 {
            let by_envelope = self.regs[8 + i] & 0x10 != 0;
            if by_envelope && !(self.envelope_ends() && self.step >= 32) {
                holds = holds.min(tick(self.envelope.left(self.envelope_period()), TICK));
            }
            if !by_envelope && self.regs[8 + i] & 0xF == 0 {
                continue;
            }
            let [tone, noise] = self.has(i);
            if tone {
                holds = holds.min(tick(self.tones[i].left(self.tone_period(i)), TICK));
            }
            if noise {
                holds = holds.min(tick(self.noise.left(self.noise_period()), 2 * TICK));
            }
        }
        holds
    }

    fn advance(&mut self, n: u64) {
        let ticks = |every: u64| ((self.clock % every + n) / every) as u32;
        let (fast, slow) = (ticks(TICK), ticks(2 * TICK));
        self.clock = (self.clock + n) % (2 * TICK);
        for i in 0..3 {
            let period = self.tone_period(i);
            self.high[i] ^= self.tones[i].count(fast, period) % 2 == 1;
        }
        let period = self.noise_period();
        for _ in 0..self.noise.count(slow, period) {
            let bit = (self.lfsr ^ self.lfsr >> 3) & 1;
            self.lfsr = self.lfsr >> 1 | bit << 16;
        }
        let period = self.envelope_period();
        self.step += self.envelope.count(fast, period);
        if self.step >= 96 {
            // Two ramps on, it is as it was, but not back in the first.
            self.step = 32 + (self.step - 32) % 64;
        }
    }

    /// The wrong way up, next to the console's.
    fn output(&self, mixer: &Mixer) -> f32 {
        let noise_high = self.lfsr & 1 != 0;
        let on = |i: usize| {
            let [tone, noise] = self.has(i);
            (!tone || self.high[i]) && (!noise || noise_high)
        };
        let waves = (0..3).filter(|&i| on(i));
        let sum: f32 = waves.map(|i| self.levels[self.level(i)]).sum();
        -sum * LOUDEST * mixer.loudest_pulse()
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
    fn machine() -> Machine {
        let mut rom = b"NES\x1A\x08\x20\x50\x40".to_vec();
        rom.resize(16, 0);
        rom.extend((0..16).flat_map(|bank| [bank; 0x2000]));
        rom.extend((0..=255).flat_map(|bank| [bank; 0x400]));
        Machine::new(Cartridge::new(&rom).unwrap())
    }

    /// Write a register.
    fn set(m: &mut Machine, r: u8, v: u8) {
        m.write8(0x8000, r);
        m.write8(0xA000, v);
    }

    #[test]
    fn registers_switch_banks() {
        let mut m = machine();
        for (r, bank) in [(8, 2), (9, 3), (10, 5), (11, 0x57)] {
            set(&mut m, r, bank);
        }
        let banks = |m: &mut Machine| {
            [0x6000, 0x8000, 0xA000, 0xC000, 0xE000].map(|at| {
                assert_eq!(m.cart.code_bank(at), Some(m.read8(at as u32) as u16));
                m.read8(at as u32)
            })
        };
        assert_eq!(banks(&mut m), [2, 3, 5, 7, 15]);
        // RAM is there only if it is both picked and on.
        m.write8(0x6000, 9);
        assert_eq!(m.read8(0x6000), 2);
        set(&mut m, 8, 0xC0);
        m.write8(0x6000, 9);
        assert_eq!((m.read8(0x6000), m.cart.code_bank(0x6000)), (9, None));
        set(&mut m, 8, 0x40);
        assert_eq!(m.read8(0x6000), 0x60, "open bus");
        for r in 0..8 {
            set(&mut m, r, 0x80 + r * 3);
        }
        let seen: Vec<u8> = (0..8).map(|w| m.cart.chr_read(w * 0x400)).collect();
        assert_eq!(seen, [0x80, 0x83, 0x86, 0x89, 0x8C, 0x8F, 0x92, 0x95]);
        for (v, pages) in [(0, [0, 1, 0]), (1, [0, 0, 1]), (2, [0; 3]), (3, [1; 3])] {
            set(&mut m, 12, v);
            let seen = [0x2000, 0x2400, 0x2800].map(|at| m.cart.nametable_index(at) / 0x400);
            assert_eq!(seen, pages, "{v}");
        }
    }

    #[test]
    fn it_counts_cycles_down_to_an_interrupt() {
        let mut m = machine();
        m.write8(0x4017, 0x40);
        let start = |m: &mut Machine, count: u16, control: u8| {
            set(m, 13, 0);
            set(m, 14, count as u8);
            set(m, 15, (count >> 8) as u8);
            set(m, 13, control);
            m.cycles
        };
        // One more than it counts from.
        let from = start(&mut m, 1000, 0x81);
        let seen = |m: &mut Machine, at: u64| {
            m.cycles = at;
            m.poll(false).is_some()
        };
        assert!(!seen(&mut m, from + 1001) && seen(&mut m, from + 1002));
        assert!(m.due(false) <= from + 1002);
        // It stays, whatever else is written, until acknowledged.
        set(&mut m, 14, 0xFF);
        assert!(seen(&mut m, from + 1010));
        set(&mut m, 13, 0x81);
        assert!(!seen(&mut m, from + 1011));
        // It has gone on counting, from $FFFF as its low byte was set.
        m.cycles += 1000;
        set(&mut m, 13, 0);
        let from = m.cycles;
        set(&mut m, 13, 0x81);
        assert!(!seen(&mut m, from + 0xFC0F) && seen(&mut m, from + 0xFC10));
        // Counting without interrupting, it goes past without one.
        let from = start(&mut m, 100, 0x80);
        assert!(!seen(&mut m, from + 200));
        set(&mut m, 13, 0x81);
        assert!(!seen(&mut m, from + 300));
        // And it doesn't count at all while that is off.
        let from = start(&mut m, 100, 0x01);
        assert!(!seen(&mut m, from + 300));
    }

    fn sound(regs: &[(u8, u8)]) -> Sunsoft5b {
        let mut s = Sunsoft5b::default();
        for &(r, v) in regs {
            s.write(0xC000, r, 0);
            s.write(0xE000, v, 0);
        }
        s
    }

    #[test]
    fn a_tone_has_its_pitch_and_volume() {
        let (mixer, pulse) = (mixer(), mixer().loudest_pulse());
        // Channel B, alone.
        let mut s = sound(&[(2, 0x20), (3, 0x01), (7, 0x3D), (9, 12)]);
        let heard = play(&mut s, &mixer, 32 * 0x120 * 10);
        let ups = heard.windows(2).filter(|w| w[0] == 0.0 && w[1] != 0.0);
        assert_eq!(ups.count(), 10);
        let low = heard.iter().fold(0f32, |a, v| a.min(*v));
        // 2.4 dB below the console's loudest.
        assert!((low / pulse + 0.758).abs() < 0.01, "{}", low / pulse);
        // A register number past the last closes them.
        s.write(0xC000, 0x19, 0);
        s.write(0xE000, 0, 0);
        assert_eq!(s.regs[9], 12);
    }

    #[test]
    fn the_noise_is_as_long_as_it_can_be() {
        let mut s = sound(&[]);
        let first = s.lfsr;
        let step = |s: &mut Sunsoft5b| {
            s.advance(32);
            s.lfsr
        };
        let length = 1 + (0..).take_while(|_| step(&mut s) != first).count();
        assert_eq!(length, (1 << 17) - 1);
    }

    #[test]
    fn the_envelope_takes_every_shape() {
        for (shape, seen) in [
            (0x0, r"\___"),
            (0x7, r"/___"),
            (0x8, r"\\\\"),
            (0x9, r"\___"),
            (0xA, r"\/\/"),
            (0xB, r"\~~~"),
            (0xC, r"////"),
            (0xD, r"/~~~"),
            (0xE, r"/\/\"),
            (0xF, r"/___"),
        ] {
            let mut s = sound(&[(11, 3), (13, shape)]);
            let ramps = (0..4).map(|_| {
                let levels: Vec<usize> = (0..32)
                    .map(|_| {
                        let level = s.envelope();
                        s.advance(16 * 3);
                        level
                    })
                    .collect();
                if levels.iter().copied().eq(0..32) {
                    '/'
                } else if levels.iter().copied().eq((0..32).rev()) {
                    '\\'
                } else if levels == [31; 32] {
                    '~'
                } else if levels == [0; 32] {
                    '_'
                } else {
                    '?'
                }
            });
            assert_eq!(ramps.collect::<String>(), seen, "{shape:x}");
        }
    }

    #[test]
    fn no_change_is_missed() {
        no_change_is_missed_by(
            || Box::<Sunsoft5b>::default(),
            |r| match (r >> 8 & 0xF, r as u8) {
                _ if r >> 12 & 1 != 0 => (0xC000, r as u8 & 0xF),
                // Short periods, which have the most to miss.
                (0..8, v) => (0xE000, v & 0x1F),
                (_, v) => (0xE000, v),
            },
        );
    }
}
