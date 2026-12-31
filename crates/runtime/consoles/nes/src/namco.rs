//! Namco's 163 and 129 (mapper 19), with the 163's sound. From NESdev's wiki,
//! <https://www.nesdev.org/wiki/INES_Mapper_019> and
//! <https://www.nesdev.org/wiki/Namco_163_audio>.

use crate::apu::{Expansion, Mixer};
use crate::cart::{Board, Page, Pictures};

/// The counter's last value, where it interrupts and stops.
const LAST: u64 = 0x7FFF;

/// Banks for the patterns and the nametables alike, from ROM or the console's
/// memory, and a counter of CPU cycles.
#[derive(Default)]
pub struct Namco163 {
    pages: [u8; 12],
    prg: [u8; 3],
    /// For each pattern table, whether its last banks are ROM's rather than
    /// the console's memory.
    all_rom: [bool; 2],
    /// $F800, which lets RAM be written.
    protect: u8,
    counter: u16,
    /// The CPU cycle at which it had that value.
    since: u64,
    counts: bool,
    /// When it interrupted (CPU cycle), until acknowledged.
    raised: Option<u64>,
}

impl Namco163 {
    fn counter_at(&self, cycle: u64) -> u16 {
        let passed = if self.counts { cycle - self.since } else { 0 };
        (self.counter as u64 + passed).min(LAST) as u16
    }
}

impl Board for Namco163 {
    fn write(&mut self, addr: u16, v: u8, _cycle: u64) {
        match addr >> 11 & 0xF {
            r @ 0..=11 => self.pages[r as usize] = v,
            r @ 12..=14 => {
                self.prg[r as usize - 12] = v & 0x3F;
                if r == 13 {
                    self.all_rom = [v & 0x40 != 0, v & 0x80 != 0];
                }
            }
            _ => self.protect = v,
        }
    }

    fn write_low(&mut self, addr: u16, v: u8, cycle: u64) {
        if addr < 0x5000 {
            return;
        }
        let [low, high] = self.counter_at(cycle).to_le_bytes();
        self.since = cycle;
        self.raised = None;
        if addr < 0x5800 {
            self.counter = u16::from_le_bytes([v, high]);
        } else {
            self.counter = u16::from_le_bytes([low, v & 0x7F]);
            self.counts = v & 0x80 != 0;
        }
    }

    fn read_low(&self, addr: u16, cycle: u64) -> Option<u8> {
        let [low, high] = self.counter_at(cycle).to_le_bytes();
        match addr {
            0x5000..=0x57FF => Some(low),
            0x5800..=0x5FFF => Some(high),
            _ => None,
        }
    }

    fn ram_writable(&self, addr: u16) -> bool {
        self.protect & 0xF0 == 0x40 && self.protect >> (addr >> 11 & 3) & 1 == 0
    }

    fn prg(&self, _last: usize) -> [usize; 3] {
        self.prg.map(usize::from)
    }

    fn pictures(&self) -> Pictures {
        Pictures::Pages(std::array::from_fn(|w| {
            let bank = self.pages[w] as usize;
            if bank < 0xE0 || w < 8 && self.all_rom[w / 4] {
                Page::Chr(bank)
            } else {
                Page::Console(bank % 2)
            }
        }))
    }

    fn irq_at(&self) -> Option<u64> {
        let left = LAST - self.counter as u64;
        let will = self.counts && left > 0;
        self.raised.or(will.then_some(self.since + left))
    }
}

/// The 163's sound: up to eight channels, which play waves from its RAM. They
/// take turns, one every 15 CPU cycles, and the chip puts out one at a time.
/// Here they are mixed, as that is too fast to hear with few of them, and a
/// whine on the console with all.
pub struct Namco163Sound {
    /// The waves and the channels' registers. With a battery it keeps what is
    /// there, and some games save in it.
    pub ram: [u8; 0x80],
    /// The CPU wrote it.
    pub dirty: bool,
    address: u8,
    /// Whether the address goes on by itself.
    advances: bool,
    off: bool,
    /// CPU cycles until the next channel's turn, and which had the last.
    timer: u64,
    turn: usize,
    /// What each channel puts out.
    levels: [i32; 8],
    /// How loud a square wave is next to the console's pulse, both at their
    /// loudest and alone. Boards differ.
    loudest: f32,
}

/// CPU cycles a channel's turn takes.
const TURN: u64 = 15;

impl Namco163Sound {
    pub fn new(submapper: u8) -> Self {
        Namco163Sound {
            ram: [0; 0x80],
            dirty: false,
            address: 0,
            advances: false,
            off: false,
            timer: TURN,
            turn: 0,
            levels: [0; 8],
            // The middle of what was measured, for each kind of board: 12,
            // 16.5 and 18.75 dB. Without a header that says, between them.
            loudest: match submapper {
                2 => 0.0,
                3 => 3.98,
                4 => 6.68,
                5 => 8.66,
                _ => 6.0,
            },
        }
    }

    /// How many channels are on: the last ones.
    fn channels(&self) -> usize {
        (self.ram[0x7F] as usize >> 4 & 7) + 1
    }

    /// Channel `n`, counted from the last, plays on.
    fn play(&mut self, n: usize) {
        let r = &mut self.ram[0x78 - n * 8..][..8];
        let rate = u32::from_le_bytes([r[0], r[2], r[4] & 3, 0]);
        let length = 0x100 - (r[4] as u32 & 0xFC);
        let phase = u32::from_le_bytes([r[1], r[3], r[5], 0]);
        let phase = (phase + rate) % (length << 16);
        let [a, b, c, _] = phase.to_le_bytes();
        (r[1], r[3], r[5]) = (a, b, c);
        let (at, volume) = (c.wrapping_add(r[6]) as usize, r[7] as i32 & 0xF);
        let sample = self.ram[at / 2] >> (at % 2 * 4) & 0xF;
        self.levels[n] = (sample as i32 - 8) * volume;
    }

    fn go_on(&mut self) {
        if self.advances {
            self.address = (self.address + 1).min(0x7F);
        }
    }
}

impl Expansion for Namco163Sound {
    fn takes(&self, addr: u16) -> bool {
        matches!(addr, 0x4800..=0x4FFF | 0xE000..=0xE7FF | 0xF800..)
    }

    fn write(&mut self, addr: u16, v: u8, _cycle: u64) {
        match addr {
            0x4800..=0x4FFF => {
                let at = &mut self.ram[self.address as usize];
                self.dirty |= *at != v;
                *at = v;
                self.go_on();
            }
            0xF800.. => {
                self.address = v & 0x7F;
                self.advances = v & 0x80 != 0;
            }
            _ => self.off = v & 0x40 != 0,
        }
    }

    fn read(&mut self, _addr: u16) -> Option<u8> {
        let v = self.ram[self.address as usize];
        self.go_on();
        Some(v)
    }

    fn holds(&self) -> u64 {
        if self.off { u64::MAX } else { self.timer }
    }

    fn advance(&mut self, mut n: u64) {
        if self.off {
            return;
        }
        while n >= self.timer {
            n -= self.timer;
            self.timer = TURN;
            self.turn = (self.turn + 1) % self.channels();
            self.play(self.turn);
        }
        self.timer -= n;
    }

    /// The wrong way up, next to the console's.
    fn output(&self, mixer: &Mixer) -> f32 {
        if self.off {
            return 0.0;
        }
        let on = self.channels();
        let sum: i32 = self.levels[..on].iter().sum();
        // From the lowest sample to the highest, at the highest volume.
        let whole = (15 * 15 * on) as f32;
        -(sum as f32) / whole * self.loudest * mixer.loudest_pulse()
    }

    fn save(&mut self) -> Option<(&mut [u8], &mut bool)> {
        Some((&mut self.ram, &mut self.dirty))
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
        let mut rom = b"NES\x1A\x08\x20\x30\x10".to_vec();
        rom.resize(16, 0);
        rom.extend((0..16).flat_map(|bank| [bank; 0x2000]));
        rom.extend((0..=255).flat_map(|bank| [bank; 0x400]));
        Machine::new(Cartridge::new(&rom).unwrap())
    }

    #[test]
    fn patterns_and_nametables_are_from_rom_or_the_console() {
        let mut m = machine();
        for (at, v) in [(0xE000, 0x43), (0xE800, 5), (0xF000, 0xC7)] {
            m.write8(at, v);
        }
        let banks = [0x8000, 0xA000, 0xC000, 0xE000].map(|a| m.read8(a));
        assert_eq!(banks, [3, 5, 7, 15]);
        let see = |m: &Machine, at| m.cart.ppu_read(&[], at, false);
        for w in 0..12 {
            m.write8(0x8000 + w as u32 * 0x800 + 0x7FF, 0xD0 + w);
        }
        for w in 0..12 {
            assert_eq!(see(&m, w * 0x400), 0xD0 + w as u8);
        }
        // The console's second page, as a pattern bank and a nametable.
        m.write8(0x8800, 0xE1);
        m.write8(0xD800, 0xFF);
        m.cart.ppu_write(&mut [], 0x410, 0x55, false);
        assert_eq!((see(&m, 0x410), see(&m, 0x2C10)), (0x55, 0x55));
        // ROM isn't written, and has all of its banks if a table is told to.
        m.cart.ppu_write(&mut [], 0x10, 0x55, false);
        assert_eq!(see(&m, 0x10), 0xD0);
        m.write8(0xB800, 0xE1);
        for (v, first, second) in [(0x40, 0xE1, 0), (0x80, 0, 0xE1)] {
            m.write8(0xE800, v);
            assert_eq!((see(&m, 0x400), see(&m, 0x1C00)), (first, second));
            assert_eq!(see(&m, 0x2C10), 0x55);
        }
    }

    #[test]
    fn ram_is_protected_in_quarters() {
        let mut m = machine();
        let mut written = |protect| {
            m.write8(0xF800, 0x40);
            for at in (0x6000..0x8000).step_by(0x800) {
                m.write8(at, 0);
            }
            m.write8(0xF800, protect);
            [0x6000, 0x6800, 0x7000, 0x7800].map(|at| {
                m.write8(at, 1);
                m.read8(at)
            })
        };
        assert_eq!(written(0x40), [1, 1, 1, 1]);
        assert_eq!(written(0x45), [0, 1, 0, 1]);
        assert_eq!(written(0x00), [0, 0, 0, 0]);
    }

    #[test]
    fn it_counts_cycles_up_to_an_interrupt() {
        let mut m = machine();
        m.write8(0x4017, 0x40);
        let seen = |m: &mut Machine, at: u64| {
            m.cycles = at;
            m.poll(false).is_some()
        };
        m.write8(0x5000, 0x00);
        m.write8(0x5800, 0xFF);
        assert_eq!(m.due(false), 0x100);
        assert!(!seen(&mut m, 0xFF) && seen(&mut m, 0x100));
        // It stops at the last, and reading it doesn't acknowledge it.
        m.cycles = 0x200;
        assert_eq!([0x5000, 0x5800].map(|a| m.read8(a)), [0xFF, 0x7F]);
        assert!(seen(&mut m, 0x201));
        m.write8(0x5000, 0xF0);
        assert!(!seen(&mut m, 0x202));
        assert_eq!(m.read8(0x5000), 0xF1);
        assert!(!seen(&mut m, 0x210) && seen(&mut m, 0x211));
        // Off, it stays as it is.
        m.write8(0x5800, 0x7F);
        m.write8(0x5000, 0xF0);
        assert!(!seen(&mut m, 0x400));
        assert_eq!(m.read8(0x5000), 0xF0);
    }

    /// `submapper`'s sound, with a square wave of 32 samples in RAM, and one
    /// of the last channels for each of `rates`.
    fn sound(submapper: u8, rates: &[u16]) -> Namco163Sound {
        let mut s = Namco163Sound::new(submapper);
        let mut set = |at: u8, bytes: &[u8]| {
            s.write(0xF800, 0x80 | at, 0);
            for &v in bytes {
                s.write(0x4800, v, 0);
            }
        };
        set(0, &[0; 8]);
        set(8, &[0xFF; 8]);
        for (n, rate) in rates.iter().enumerate() {
            let [low, middle] = rate.to_le_bytes();
            let last = (rates.len() as u8 - 1) << 4 | 0xF;
            set(0x78 - n as u8 * 8, &[low, 0, middle, 0, 0xE0, 0, 0, last]);
        }
        s
    }

    #[test]
    fn a_wave_has_its_pitch_and_volume() {
        let mixer = mixer();
        for (channels, submapper, loudest) in [(1, 0, 6.0), (4, 3, 3.98), (8, 2, 0.0)] {
            // All at one pitch, each in its turn.
            let mut s = sound(submapper, &vec![0x4000; channels]);
            let wave = (15 * channels * 32 * 4) as u64;
            play(&mut s, &mixer, wave);
            let heard = play(&mut s, &mixer, wave * 5);
            let low = heard.iter().fold(0f32, |a, v| a.min(*v));
            let high = heard.iter().fold(0f32, |a, v| a.max(*v));
            let size = (high - low) / mixer.loudest_pulse();
            assert!((size - loudest).abs() < 0.01, "{channels}: {size}");
            if loudest > 0.0 {
                let ups = heard.windows(2).filter(|w| w[0] == low && w[1] > low);
                assert!((4..=5).contains(&ups.count()), "{channels}");
            }
        }
        // Off, it stops, and its registers stay.
        let mut s = sound(0, &[0x4000]);
        s.write(0xE000, 0x40, 0);
        assert!(play(&mut s, &mixer, 1000).iter().all(|&v| v == 0.0));
        assert_eq!(s.ram[0x79..0x7E], [0, 0x40, 0, 0xE0, 0]);
        s.write(0xE000, 0, 0);
        play(&mut s, &mixer, 15 * 5);
        assert_eq!(s.ram[0x79..0x7E], [0, 0x40, 0x40, 0xE0, 1]);
    }

    #[test]
    fn its_ram_is_read_and_written_in_turn_up_to_the_end() {
        let mut s = Namco163Sound::new(0);
        s.write(0xE000, 0x40, 0);
        s.write(0xF800, 0x80 | 0x7E, 0);
        for v in 1..=3 {
            s.write(0x4800, v, 0);
        }
        assert_eq!(s.ram[0x7E..], [1, 3]);
        s.write(0xF800, 0x7E, 0);
        assert_eq!([s.read(0x4800), s.read(0x4800)], [Some(1); 2]);
        s.write(0xF800, 0xFE, 0);
        let read = [(); 3].map(|_| s.read(0x4800).unwrap());
        assert_eq!(read, [1, 3, 3]);
    }

    #[test]
    fn no_change_is_missed() {
        no_change_is_missed_by(
            || Box::new(Namco163Sound::new(0)),
            |r| {
                let v = (r >> 8) as u8;
                match r & 0x1F {
                    0..=9 => (0xF800, v),
                    10 => (0xE000, v),
                    _ => (0x4800, v),
                }
            },
        );
    }
}
