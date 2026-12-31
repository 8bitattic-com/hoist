//! Cartridge memory bank controllers.

use crate::header::{CartridgeType, Header, Mapper};

/// Whether a write to `addr` selects the switchable ROM bank (its low bits,
/// on MBC5). Code discovery uses this too, so it follows bank switches as
/// the runtime does.
pub fn is_rom_bank_register(mapper: Mapper, addr: u16) -> bool {
    match mapper {
        Mapper::RomOnly => false,
        Mapper::Mbc2 => addr < 0x4000 && addr & 0x100 != 0,
        Mapper::Mbc5 | Mapper::Mmm01 | Mapper::Mbc6 | Mapper::PocketCamera | Mapper::Tama5 => {
            (0x2000..=0x2FFF).contains(&addr)
        }
        _ => (0x2000..=0x3FFF).contains(&addr),
    }
}

/// The bank a write of `v` to the ROM bank register selects (the low 8 bits
/// on MBC5, whose 9th bit is a separate register).
pub fn rom_bank_selected(mapper: Mapper, v: u8) -> u16 {
    match mapper {
        Mapper::Mbc1 => ((v & 0x1F) as u16).max(1),
        // The zero check sees all five bits; the bank only the low four.
        Mapper::Mbc1M => ((v & 0x1F) as u16).max(1) & 0x0F,
        Mapper::Mbc2 => ((v & 0x0F) as u16).max(1),
        Mapper::Mbc3 => ((v & 0x7F) as u16).max(1),
        Mapper::Mbc30 => (v as u16).max(1),
        _ => v as u16,
    }
}

/// A cartridge: ROM, optional save RAM, and the mapper state that selects banks.
pub struct Cartridge {
    rom: Box<[u8]>,
    /// Save memory: battery-backed RAM, or MBC7's EEPROM.
    pub ram: Vec<u8>,
    kind: CartridgeType,
    rom_bank: u16,
    ram_bank: u8,
    ram_enabled: bool,
    /// MBC1 banking mode (0 = ROM, 1 = RAM / advanced).
    mbc1_mode: u8,
    /// Upper two bank bits on MBC1.
    mbc1_upper: u8,
    /// What HuC1 and HuC3 show at 0xA000..=0xBFFF (the last value written
    /// to 0x0000..=0x1FFF).
    huc_mode: u8,
    rom_banks: usize,
    /// Save RAM has been written since the host last looked.
    pub ram_dirty: bool,
    /// The real-time clock, on cartridges that have one.
    pub clock: Option<Clock>,
    /// MBC7's accelerometer and EEPROM pins.
    mbc7: Option<Box<Mbc7>>,
    /// Rumble motor (MBC5 rumble cartridges): on now, and cycles it has been on.
    rumble_on: bool,
    pub rumble_cycles: u32,
}

/// The CPU clock in T-cycles per second at normal speed. The clocks on
/// cartridges count at this rate whatever the CPU speed.
pub const CYCLES_PER_SECOND: u32 = 4_194_304;

/// The MBC3 real-time clock: seconds, minutes, hours, and a 9-bit day counter
/// with halt and carry flags. It counts emulated time, so runs are exactly
/// repeatable; the time the game was switched off is added when the host
/// gives the wall-clock time ([`Rtc::catch_up`]).
#[derive(Default, Debug, PartialEq, Eq)]
pub struct Rtc {
    /// S, M, H, DL, DH as the game sees them after a latch.
    pub latched: [u8; 5],
    /// The running counter.
    pub live: [u8; 5],
    /// Cycles into the current second.
    pub sub: u32,
    /// Wall-clock time (Unix seconds) this state corresponds to, 0 if not
    /// known, and cycles into that second: it moves on while the clock is halted.
    pub unix: u64,
    unix_sub: u32,
    latch_armed: bool,
    /// Set when the game sets the clock, or with every cart RAM save.
    pub dirty: bool,
}

/// A second passes at the wall-clock time `unix`, if it is known: a host may
/// set it late, or not at all.
fn pass(unix: &mut u64) {
    if *unix != 0 {
        *unix += 1;
    }
}

/// Size of [`Rtc::to_bytes`].
pub const RTC_STATE_SIZE: usize = 24;
/// The version of its layout, and [`HuC3Clock`]'s, as a save slot.
pub const RTC_STATE_VERSION: u32 = 1;

impl Rtc {
    const MASK: [u8; 5] = [0x3F, 0x3F, 0x1F, 0xFF, 0xC1];

    fn halted(&self) -> bool {
        self.live[4] & 0x40 != 0
    }

    pub fn tick(&mut self, cycles: u32) {
        self.unix_sub += cycles;
        while self.unix_sub >= CYCLES_PER_SECOND {
            self.unix_sub -= CYCLES_PER_SECOND;
            pass(&mut self.unix);
        }
        if self.halted() {
            return;
        }
        self.sub += cycles;
        while self.sub >= CYCLES_PER_SECOND {
            self.sub -= CYCLES_PER_SECOND;
            self.second();
        }
    }

    /// One second. Each field counts within its bit width; only reaching the
    /// real limit (60, 60, 24, 512) carries into the next.
    fn second(&mut self) {
        let l = &mut self.live;
        l[0] = (l[0] + 1) & 0x3F;
        if l[0] != 60 {
            return;
        }
        l[0] = 0;
        l[1] = (l[1] + 1) & 0x3F;
        if l[1] != 60 {
            return;
        }
        l[1] = 0;
        l[2] = (l[2] + 1) & 0x1F;
        if l[2] != 24 {
            return;
        }
        l[2] = 0;
        let day = (((l[4] & 1) as u16) << 8 | l[3] as u16) + 1;
        l[3] = day as u8;
        l[4] = (l[4] & !1) | ((day >> 8) & 1) as u8;
        if day >= 512 {
            l[4] |= 0x80; // day counter overflow
        }
    }

    /// Add the time the game was off: from [`Rtc::unix`] to `now`.
    pub fn catch_up(&mut self, now: u64) {
        if self.unix != 0 && now > self.unix && !self.halted() {
            // Whole days at once, then the rest second by second.
            let mut left = now - self.unix;
            let days = left / 86_400;
            left %= 86_400;
            let l = &mut self.live;
            let day = (((l[4] & 1) as u64) << 8 | l[3] as u64) + days;
            if day >= 512 {
                l[4] |= 0x80;
            }
            l[3] = day as u8;
            l[4] = (l[4] & !1) | ((day >> 8) & 1) as u8;
            for _ in 0..left {
                self.second();
            }
        }
        self.unix = now;
        self.dirty = true;
    }

    pub fn to_bytes(&self) -> [u8; RTC_STATE_SIZE] {
        let mut b = [0u8; RTC_STATE_SIZE];
        b[0..5].copy_from_slice(&self.live);
        b[5..10].copy_from_slice(&self.latched);
        b[12..16].copy_from_slice(&self.sub.to_le_bytes());
        b[16..24].copy_from_slice(&self.unix.to_le_bytes());
        b
    }

    pub fn from_bytes(b: &[u8]) -> Option<Rtc> {
        if b.len() < RTC_STATE_SIZE {
            return None;
        }
        let mut r = Rtc::default();
        r.live.copy_from_slice(&b[0..5]);
        r.latched.copy_from_slice(&b[5..10]);
        for i in 0..5 {
            r.live[i] &= Self::MASK[i];
            r.latched[i] &= Self::MASK[i];
        }
        r.sub = u32::from_le_bytes(b[12..16].try_into().ok()?) % CYCLES_PER_SECOND;
        r.unix = u64::from_le_bytes(b[16..24].try_into().ok()?);
        Some(r)
    }
}

/// HuC3's clock: a minute-of-day and a day counter kept by a small
/// microcontroller on the cartridge, which the game talks to through
/// nybble-sized commands. Like [`Rtc`], it counts emulated time and catches
/// up from the host's clock.
#[derive(Default, Debug, PartialEq, Eq)]
pub struct HuC3Clock {
    /// Minute of the day, 0..1440.
    pub minutes: u16,
    pub days: u16,
    alarm_minutes: u16,
    alarm_days: u16,
    alarm_enabled: bool,
    /// Seconds into the current minute, and cycles into the current second.
    seconds: u8,
    sub: u32,
    /// Wall-clock time (Unix seconds) this state corresponds to, 0 if not
    /// known.
    unix: u64,
    /// The microcontroller's access address and the last command's
    /// argument and result.
    index: u8,
    flags: u8,
    read: u8,
    /// Set when the game sets the clock, or with every cart RAM save.
    pub dirty: bool,
}

impl HuC3Clock {
    fn tick(&mut self, cycles: u32) {
        self.sub += cycles;
        while self.sub >= CYCLES_PER_SECOND {
            self.sub -= CYCLES_PER_SECOND;
            pass(&mut self.unix);
            self.add_seconds(1);
        }
    }

    fn add_seconds(&mut self, n: u64) {
        let total = self.seconds as u64 + n;
        self.seconds = (total % 60) as u8;
        let minutes = self.minutes as u64 + total / 60;
        self.minutes = (minutes % 1440) as u16;
        self.days = self.days.wrapping_add((minutes / 1440) as u16);
    }

    fn catch_up(&mut self, now: u64) {
        if self.unix != 0 && now > self.unix {
            self.add_seconds(now - self.unix);
        }
        self.unix = now;
        self.dirty = true;
    }

    /// The nybble at `index` in the microcontroller's memory: the minutes
    /// at 0-2, the days at 3-6.
    fn nybble(&mut self, index: u8) -> Option<&mut u16> {
        match index {
            0..=2 => Some(&mut self.minutes),
            3..=6 => Some(&mut self.days),
            0x58..=0x5A => Some(&mut self.alarm_minutes),
            0x5B..=0x5E => Some(&mut self.alarm_days),
            _ => None,
        }
    }

    fn shift(index: u8) -> u32 {
        let base = match index {
            0..=2 => 0,
            3..=6 => 3,
            0x58..=0x5A => 0x58,
            _ => 0x5B,
        };
        (index - base) as u32 * 4
    }

    /// A write in command mode: the command in bits 4-6, its argument in 0-3.
    fn command(&mut self, v: u8) {
        let arg = v & 0x0F;
        match (v >> 4) & 7 {
            1 => {
                let i = self.index;
                if let Some(field) = self.nybble(i) {
                    self.read = ((*field >> Self::shift(i)) & 0xF) as u8;
                }
                self.index = self.index.wrapping_add(1);
            }
            c @ (2 | 3) => {
                let i = self.index;
                if let Some(field) = self.nybble(i) {
                    let s = Self::shift(i);
                    *field = (*field & !(0xF << s)) | ((arg as u16) << s);
                    self.dirty = true;
                } else if i == 0x5F {
                    self.alarm_enabled = arg & 1 != 0;
                    self.dirty = true;
                }
                if c == 3 {
                    self.index = self.index.wrapping_add(1);
                }
            }
            4 => self.index = (self.index & 0xF0) | arg,
            5 => self.index = (self.index & 0x0F) | arg << 4,
            6 => self.flags = arg,
            _ => {}
        }
    }

    /// A read in response mode. Extended command 2 is a status request,
    /// which games need answered with 1 before they start.
    fn response(&self) -> u8 {
        if self.flags == 2 { 1 } else { self.read }
    }

    fn to_bytes(&self) -> [u8; RTC_STATE_SIZE] {
        let mut b = [0u8; RTC_STATE_SIZE];
        for (i, v) in [self.minutes, self.days, self.alarm_minutes, self.alarm_days]
            .iter()
            .enumerate()
        {
            b[i * 2..i * 2 + 2].copy_from_slice(&v.to_le_bytes());
        }
        b[8] = self.alarm_enabled as u8;
        b[9] = self.seconds;
        b[12..16].copy_from_slice(&self.sub.to_le_bytes());
        b[16..24].copy_from_slice(&self.unix.to_le_bytes());
        b
    }

    fn from_bytes(b: &[u8]) -> Option<HuC3Clock> {
        if b.len() < RTC_STATE_SIZE {
            return None;
        }
        let word = |i: usize| u16::from_le_bytes([b[i], b[i + 1]]);
        Some(HuC3Clock {
            minutes: word(0) % 1440,
            days: word(2),
            alarm_minutes: word(4),
            alarm_days: word(6),
            alarm_enabled: b[8] & 1 != 0,
            seconds: b[9] % 60,
            sub: u32::from_le_bytes(b[12..16].try_into().ok()?) % CYCLES_PER_SECOND,
            unix: u64::from_le_bytes(b[16..24].try_into().ok()?),
            ..Default::default()
        })
    }
}

/// A cartridge's real-time clock. Its state is a save slot of
/// [`RTC_STATE_SIZE`] bytes, in a layout of hoist's own.
pub enum Clock {
    Mbc3(Rtc),
    HuC3(HuC3Clock),
}

impl Clock {
    pub fn tick(&mut self, cycles: u32) {
        match self {
            Clock::Mbc3(r) => r.tick(cycles),
            Clock::HuC3(h) => h.tick(cycles),
        }
    }

    /// Add the time the game was off, up to `now` (Unix seconds).
    pub fn catch_up(&mut self, now: u64) {
        match self {
            Clock::Mbc3(r) => r.catch_up(now),
            Clock::HuC3(h) => h.catch_up(now),
        }
    }

    pub fn to_bytes(&self) -> [u8; RTC_STATE_SIZE] {
        match self {
            Clock::Mbc3(r) => r.to_bytes(),
            Clock::HuC3(h) => h.to_bytes(),
        }
    }

    /// Restore a saved state of the same kind of clock.
    pub fn load(&mut self, b: &[u8]) {
        match self {
            Clock::Mbc3(r) => {
                if let Some(n) = Rtc::from_bytes(b) {
                    *r = n;
                }
            }
            Clock::HuC3(h) => {
                if let Some(n) = HuC3Clock::from_bytes(b) {
                    *h = n;
                }
            }
        }
    }

    /// Whether the state changed since the flag was last cleared.
    pub fn dirty(&mut self) -> &mut bool {
        match self {
            Clock::Mbc3(r) => &mut r.dirty,
            Clock::HuC3(h) => &mut h.dirty,
        }
    }
}

/// MBC7's accelerometer and its EEPROM's serial pins.
#[derive(Default)]
struct Mbc7 {
    /// The second RAM enable (0x40 written to 0x4000..=0x5FFF).
    enable2: bool,
    /// The latched X and Y readings, and whether a new one may be latched.
    x: u16,
    y: u16,
    latch_ready: bool,
    /// The host's tilt input, as [`Cartridge::set_tilt`] takes it.
    tilt: [i32; 2],
    // The EEPROM (93LC56, 128 16-bit words): chip select, clock, data in
    // and out, the bits it shifts out, the command shifting in, and the data
    // bits a write still expects.
    cs: bool,
    clk: bool,
    di: bool,
    dout: bool,
    out: u16,
    command: u16,
    args_left: u8,
    write_enabled: bool,
}

/// Accelerometer reading at rest, and its change for 1 g.
const MBC7_CENTRE: i32 = 0x81D0;
const MBC7_ONE_G: i64 = 0x70;

impl Mbc7 {
    fn new() -> Self {
        Mbc7 {
            x: 0x8000,
            y: 0x8000,
            latch_ready: true,
            out: 0xFFFF,
            dout: true,
            ..Default::default()
        }
    }

    /// A reading for a tilt input: lower values when the right side (X) or
    /// the bottom (Y) is lower.
    fn reading(tilt: i32) -> u16 {
        let g = tilt.clamp(-4 * 32767, 4 * 32767) as i64;
        (MBC7_CENTRE - (g * MBC7_ONE_G / 32767) as i32) as u16
    }

    fn read(&self, addr: u16) -> u8 {
        if addr >= 0xB000 {
            return 0xFF;
        }
        match (addr >> 4) & 0xF {
            2 => self.x as u8,
            3 => (self.x >> 8) as u8,
            4 => self.y as u8,
            5 => (self.y >> 8) as u8,
            6 => 0,
            8 => {
                self.dout as u8
                    | (self.di as u8) << 1
                    | (self.clk as u8) << 6
                    | (self.cs as u8) << 7
            }
            _ => 0xFF,
        }
    }

    /// A register write; returns true if the EEPROM changed.
    fn write(&mut self, addr: u16, v: u8, eeprom: &mut [u8]) -> bool {
        if addr >= 0xB000 {
            return false;
        }
        match (addr >> 4) & 0xF {
            0 if v == 0x55 => {
                self.latch_ready = true;
                self.x = 0x8000;
                self.y = 0x8000;
            }
            1 if v == 0xAA && self.latch_ready => {
                self.latch_ready = false;
                self.x = Self::reading(self.tilt[0]);
                self.y = Self::reading(self.tilt[1]);
            }
            8 => {
                self.cs = v & 0x80 != 0;
                self.di = v & 0x02 != 0;
                let rising = !self.clk && v & 0x40 != 0;
                self.clk = v & 0x40 != 0;
                if self.cs && rising {
                    return self.clock_in(eeprom);
                }
            }
            _ => {}
        }
        false
    }

    /// One rising clock edge with the chip selected (after SameBoy).
    fn clock_in(&mut self, eeprom: &mut [u8]) -> bool {
        // Words are stored little-endian.
        fn word(e: &[u8], i: usize) -> u16 {
            u16::from_le_bytes([e[i * 2], e[i * 2 + 1]])
        }
        fn set(e: &mut [u8], i: usize, w: u16) {
            e[i * 2..i * 2 + 2].copy_from_slice(&w.to_le_bytes());
        }
        self.dout = self.out >> 15 != 0;
        self.out = self.out << 1 | 1;
        if self.args_left > 0 {
            // A data bit of WRITE or WRAL.
            self.args_left -= 1;
            self.dout = true;
            let mut changed = false;
            if self.di && self.write_enabled {
                let bit = 1 << self.args_left;
                let range = if self.command & 0x100 != 0 {
                    let a = (self.command & 0x7F) as usize;
                    a..a + 1
                } else {
                    0..eeprom.len() / 2
                };
                for i in range {
                    let w = word(eeprom, i);
                    set(eeprom, i, w | bit);
                }
                changed = true;
            }
            if self.args_left == 0 {
                // Busy for a few clocks, then ready.
                self.out = if self.command & 0x100 != 0 {
                    0xFF
                } else {
                    0x3FFF
                };
                self.command = 0;
            }
            return changed;
        }
        self.command = self.command << 1 | self.di as u16;
        if self.command & 0x400 == 0 {
            return false;
        }
        let addr = (self.command & 0x7F) as usize;
        let mut changed = false;
        match (self.command >> 6) & 0xF {
            0x8..=0xB => self.out = word(eeprom, addr),
            0x3 => self.write_enabled = true,
            0x0 => self.write_enabled = false,
            0x4..=0x7 => {
                // WRITE: clear the word, then set the 16 bits that follow.
                if self.write_enabled {
                    set(eeprom, addr, 0);
                    changed = true;
                }
                self.args_left = 16;
                return changed;
            }
            0xC..=0xF => {
                if self.write_enabled {
                    set(eeprom, addr, 0xFFFF);
                    self.out = 0x3FFF;
                    changed = true;
                }
            }
            0x2 => {
                // ERAL
                if self.write_enabled {
                    eeprom.fill(0xFF);
                    self.out = 0xFF;
                    changed = true;
                }
            }
            _ => {
                // WRAL: clear everything, then set the 16 bits that follow.
                if self.write_enabled {
                    eeprom.fill(0);
                    changed = true;
                }
                self.args_left = 16;
                return changed;
            }
        }
        self.command = 0;
        changed
    }
}

impl Cartridge {
    pub fn new(rom: &[u8], header: &Header) -> Self {
        let mapper = header.cartridge.mapper;
        let ram = match mapper {
            Mapper::Mbc2 => vec![0; 512],
            // The EEPROM, erased.
            Mapper::Mbc7 => vec![0xFF; 256],
            _ => vec![0; header.ram_size],
        };
        let rom_banks = (rom.len() / 0x4000).max(2);
        let clock = match mapper {
            Mapper::HuC3 => Some(Clock::HuC3(HuC3Clock::default())),
            _ if header.cartridge.timer => Some(Clock::Mbc3(Rtc::default())),
            _ => None,
        };
        Cartridge {
            rom: rom.into(),
            ram,
            kind: header.cartridge,
            rom_bank: 1,
            ram_bank: 0,
            // With no mapper, RAM is always there.
            ram_enabled: mapper == Mapper::RomOnly,
            mbc1_mode: 0,
            mbc1_upper: 0,
            huc_mode: 0,
            rom_banks,
            ram_dirty: false,
            clock,
            mbc7: (mapper == Mapper::Mbc7).then(|| Box::new(Mbc7::new())),
            rumble_on: false,
            rumble_cycles: 0,
        }
    }

    pub fn has_battery(&self) -> bool {
        self.kind.battery
    }

    /// Whether save memory is an EEPROM rather than RAM.
    pub fn has_eeprom(&self) -> bool {
        self.mbc7.is_some()
    }

    /// Whether the cartridge has an accelerometer, read through
    /// [`Cartridge::set_tilt`].
    pub fn has_tilt(&self) -> bool {
        self.mbc7.is_some()
    }

    /// The host's tilt input on both axes.
    pub fn tilt(&self) -> [i32; 2] {
        self.mbc7.as_ref().map_or([0; 2], |m| m.tilt)
    }

    /// Tilt on `axis` (0 = X, 1 = Y): ±32767 is the console tilted on its
    /// side (1 g), positive with the right side (X) or the bottom (Y)
    /// lower. Larger values, up to 4 g, are shakes.
    pub fn set_tilt(&mut self, axis: usize, value: i32) {
        if let Some(m) = &mut self.mbc7
            && axis < 2
        {
            m.tilt[axis] = value;
        }
    }

    /// The ROM bank mapped at 0x0000..=0x3FFF (0, except in MBC1's mode 1).
    pub fn bank0(&self) -> usize {
        match self.kind.mapper {
            Mapper::Mbc1 if self.mbc1_mode == 1 => {
                ((self.mbc1_upper as usize) << 5) % self.rom_banks
            }
            Mapper::Mbc1M if self.mbc1_mode == 1 => {
                ((self.mbc1_upper as usize) << 4) % self.rom_banks
            }
            _ => 0,
        }
    }

    /// The ROM bank currently mapped at 0x4000..=0x7FFF.
    pub fn high_bank(&self) -> u16 {
        let bank = match self.kind.mapper {
            Mapper::Mbc1 => ((self.mbc1_upper as u16) << 5) | self.rom_bank,
            Mapper::Mbc1M => ((self.mbc1_upper as u16) << 4) | (self.rom_bank & 0x0F),
            _ => self.rom_bank,
        };
        (bank as usize % self.rom_banks) as u16
    }

    pub fn read_rom(&self, addr: u16) -> u8 {
        let offset = if addr < 0x4000 {
            self.bank0() * 0x4000 + addr as usize
        } else {
            self.high_bank() as usize * 0x4000 + (addr as usize - 0x4000)
        };
        self.rom.get(offset).copied().unwrap_or(0xFF)
    }

    pub fn write_control(&mut self, addr: u16, v: u8) {
        let mapper = self.kind.mapper;
        match mapper {
            Mapper::RomOnly => {}
            Mapper::Mbc1 | Mapper::Mbc1M => match addr {
                0x0000..=0x1FFF => self.ram_enabled = v & 0x0F == 0x0A,
                // Five bits, kept whole for the zero check.
                0x2000..=0x3FFF => self.rom_bank = ((v & 0x1F) as u16).max(1),
                0x4000..=0x5FFF => self.mbc1_upper = v & 3,
                _ => self.mbc1_mode = v & 1,
            },
            Mapper::Mbc2 => {
                if addr < 0x4000 {
                    if addr & 0x100 == 0 {
                        self.ram_enabled = v & 0x0F == 0x0A;
                    } else {
                        self.rom_bank = rom_bank_selected(Mapper::Mbc2, v);
                    }
                }
            }
            Mapper::Mbc3 | Mapper::Mbc30 => match addr {
                0x0000..=0x1FFF => self.ram_enabled = v & 0x0F == 0x0A,
                0x2000..=0x3FFF => self.rom_bank = rom_bank_selected(mapper, v),
                0x4000..=0x5FFF => self.ram_bank = v,
                _ => {
                    // Writing 0 then 1 copies the running clock to the registers the game reads.
                    if let Some(Clock::Mbc3(rtc)) = &mut self.clock {
                        if v == 1 && rtc.latch_armed {
                            rtc.latched = rtc.live;
                        }
                        rtc.latch_armed = v == 0;
                    }
                }
            },
            Mapper::Mbc7 => match addr {
                0x0000..=0x1FFF => self.ram_enabled = v == 0x0A,
                0x2000..=0x3FFF => self.rom_bank = v as u16,
                0x4000..=0x5FFF => {
                    if let Some(m) = &mut self.mbc7 {
                        m.enable2 = v == 0x40;
                    }
                }
                _ => {}
            },
            // Hudson's mappers: the first register picks what 0xA000 shows
            // (RAM, infrared, or on HuC3 the clock), and there is no RAM
            // enable.
            Mapper::HuC1 | Mapper::HuC3 => match addr {
                0x0000..=0x1FFF => self.huc_mode = v & 0x0F,
                0x2000..=0x3FFF => self.rom_bank = v as u16,
                0x4000..=0x5FFF => self.ram_bank = v,
                _ => {}
            },
            // MBC5, and anything else we run as MBC5.
            _ => match addr {
                0x0000..=0x1FFF => self.ram_enabled = v & 0x0F == 0x0A,
                0x2000..=0x2FFF => self.rom_bank = (self.rom_bank & 0x100) | v as u16,
                0x3000..=0x3FFF => self.rom_bank = (self.rom_bank & 0xFF) | (((v & 1) as u16) << 8),
                // On rumble cartridges bit 3 drives the motor instead of selecting RAM.
                0x4000..=0x5FFF if self.kind.rumble => {
                    self.ram_bank = v & 0x07;
                    self.rumble_on = v & 0x08 != 0;
                }
                0x4000..=0x5FFF => self.ram_bank = v & 0x0F,
                _ => {}
            },
        }
    }

    fn ram_offset(&self, addr: u16) -> Option<usize> {
        let mapper = self.kind.mapper;
        let enabled = matches!(mapper, Mapper::HuC1 | Mapper::HuC3) || self.ram_enabled;
        if !enabled || self.ram.is_empty() {
            return None;
        }
        let local = (addr - 0xA000) as usize;
        let bank = match mapper {
            Mapper::Mbc1 if self.mbc1_mode == 1 => self.mbc1_upper as usize,
            Mapper::Mbc1 | Mapper::Mbc1M | Mapper::RomOnly => 0,
            Mapper::Mbc2 => return Some(local & 0x1FF),
            Mapper::Mbc3 if self.ram_bank > 3 => return None, // clock register selected
            Mapper::Mbc30 if self.ram_bank > 7 => return None,
            _ => self.ram_bank as usize,
        };
        Some((bank * 0x2000 + local) % self.ram.len())
    }

    /// The MBC3 clock register selected in place of RAM, if any.
    fn rtc_register(&self) -> Option<usize> {
        match (&self.clock, self.ram_bank) {
            (Some(Clock::Mbc3(_)), 0x08..=0x0C) if self.ram_enabled => {
                Some(self.ram_bank as usize - 8)
            }
            _ => None,
        }
    }

    /// Whether a write to cart RAM now reaches the clock, which must then be
    /// up to date: compiled code syncs the hardware first.
    pub fn ram_write_needs_sync(&self) -> bool {
        self.rtc_register().is_some() || (self.huc3().is_some() && self.huc_mode == 0x0B)
    }

    /// Whether a write to the mapper at `addr` acts on hardware that runs
    /// with time (the clock latch, the rumble motor), so compiled code must
    /// sync first.
    pub fn control_write_needs_sync(&self, addr: u16) -> bool {
        (addr >= 0x6000 && matches!(self.clock, Some(Clock::Mbc3(_))))
            || ((0x4000..0x6000).contains(&addr) && self.has_rumble())
    }

    fn huc3(&self) -> Option<&HuC3Clock> {
        match &self.clock {
            Some(Clock::HuC3(h)) => Some(h),
            _ => None,
        }
    }

    /// Advance the clock, if the cartridge has one.
    #[inline]
    pub fn tick(&mut self, cycles: u32) {
        if let Some(clock) = &mut self.clock {
            clock.tick(cycles);
        }
        if self.rumble_on {
            self.rumble_cycles += cycles;
        }
    }

    pub fn has_rumble(&self) -> bool {
        self.kind.rumble && self.mbc7.is_none()
    }

    pub fn read_ram(&self, addr: u16) -> u8 {
        match self.kind.mapper {
            Mapper::Mbc7 => {
                return match &self.mbc7 {
                    Some(m) if self.ram_enabled && m.enable2 => m.read(addr),
                    _ => 0xFF,
                };
            }
            // Infrared: no light seen.
            Mapper::HuC1 if self.huc_mode == 0x0E => return 0xC0,
            Mapper::HuC3 => match self.huc_mode {
                0x0 | 0xA => {}
                0xC => return self.huc3().map_or(0xFF, HuC3Clock::response),
                // The clock is always ready for a command.
                0xD => return 1,
                0xE => return 0xC0,
                _ => return 0xFF,
            },
            _ => {}
        }
        if let (Some(i), Some(Clock::Mbc3(rtc))) = (self.rtc_register(), &self.clock) {
            return rtc.latched[i];
        }
        match self.ram_offset(addr) {
            Some(o) if self.kind.mapper == Mapper::Mbc2 => self.ram[o] | 0xF0,
            Some(o) => self.ram[o],
            None => 0xFF,
        }
    }

    pub fn write_ram(&mut self, addr: u16, v: u8) {
        match self.kind.mapper {
            Mapper::Mbc7 => {
                if let Some(m) = &mut self.mbc7
                    && self.ram_enabled
                    && m.enable2
                    && m.write(addr, v, &mut self.ram)
                {
                    self.ram_dirty = true;
                }
                return;
            }
            Mapper::HuC1 if self.huc_mode == 0x0E => return,
            Mapper::HuC3 if self.huc_mode != 0xA => {
                if let (0xB, Some(Clock::HuC3(h))) = (self.huc_mode, &mut self.clock) {
                    h.command(v);
                }
                return;
            }
            _ => {}
        }
        if let Some(i) = self.rtc_register() {
            let Some(Clock::Mbc3(rtc)) = &mut self.clock else {
                return;
            };
            rtc.live[i] = v & Rtc::MASK[i];
            rtc.latched[i] = rtc.live[i];
            if i == 0 {
                rtc.sub = 0; // writing the seconds restarts the second
            }
            rtc.dirty = true;
            return;
        }
        if let Some(o) = self.ram_offset(addr)
            && self.ram[o] != v
        {
            self.ram[o] = v;
            self.ram_dirty = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A cartridge of `banks` 16 KiB banks, each byte holding its bank number.
    fn cart(kind: u8, banks: usize, ram_code: u8) -> Cartridge {
        let mut rom: Vec<u8> = (0..banks).flat_map(|b| [b as u8; 0x4000]).collect();
        rom[0x147] = kind;
        rom[0x148] = banks.trailing_zeros() as u8 - 1;
        rom[0x149] = ram_code;
        Cartridge::new(&rom, &Header::parse(&rom).unwrap())
    }

    /// Saved clocks, as every module of version 1 has them.
    #[test]
    fn a_saved_clocks_layout() {
        let times = [
            0x04, 0x03, 0x02, 0, // cycles into the second
            0x08, 0x07, 0x06, 0x05, 0, 0, 0, 0, // the host's time then
        ];
        let saved = |first: [u8; 12]| -> [u8; RTC_STATE_SIZE] {
            [&first[..], &times].concat().try_into().unwrap()
        };
        let back = |mut clock: Clock, b: &[u8]| {
            clock.load(b);
            (RTC_STATE_VERSION, clock.to_bytes())
        };
        // Seconds, minutes, hours and days, now and as latched.
        let mbc3 = saved([1, 2, 3, 4, 0x41, 5, 6, 7, 8, 0x80, 0, 0]);
        let clock = Rtc::from_bytes(&mbc3).unwrap();
        assert_eq!(clock.live, [1, 2, 3, 4, 0x41]);
        assert_eq!(clock.latched, [5, 6, 7, 8, 0x80]);
        assert_eq!((clock.sub, clock.unix), (0x02_0304, 0x0506_0708));
        assert_eq!(back(Clock::Mbc3(Rtc::default()), &mbc3), (1, mbc3));
        // The minute of the day and the day, now and of the alarm, whether that
        // is on, and seconds.
        let huc3 = saved([0x02, 0x01, 0x04, 0x03, 0x06, 0x05, 0x08, 0x07, 1, 9, 0, 0]);
        let clock = HuC3Clock::from_bytes(&huc3).unwrap();
        assert_eq!((clock.minutes, clock.days), (0x0102, 0x0304));
        assert_eq!(
            (clock.alarm_minutes, clock.alarm_days, clock.alarm_enabled),
            (0x0506, 0x0708, true)
        );
        assert_eq!((clock.seconds, clock.sub), (9, 0x02_0304));
        assert_eq!(clock.unix, 0x0506_0708);
        assert_eq!(back(Clock::HuC3(HuC3Clock::default()), &huc3), (1, huc3));
    }

    #[test]
    fn mbc1_multicart_banks() {
        let mut rom: Vec<u8> = (0..64).flat_map(|b| [b as u8; 0x4000]).collect();
        rom[0x147] = 0x01;
        rom[0x148] = 0x05;
        let logo = crate::header::tests::LOGO;
        rom[0x104..0x134].copy_from_slice(&logo);
        rom[0x40104..0x40134].copy_from_slice(&logo);
        let h = Header::parse(&rom).unwrap();
        assert_eq!(h.cartridge.mapper, Mapper::Mbc1M);
        let mut c = Cartridge::new(&rom, &h);
        c.write_control(0x4000, 2); // game 3
        c.write_control(0x6000, 1);
        c.write_control(0x2000, 0x13); // bit 4 ignored
        assert_eq!((c.bank0(), c.high_bank()), (0x20, 0x23));
        c.write_control(0x2000, 0x10); // not zero to the check: bank 0 of the game
        assert_eq!(c.high_bank(), 0x20);
        c.write_control(0x2000, 0);
        assert_eq!(c.high_bank(), 0x21);
    }

    #[test]
    fn mbc30_reaches_all_banks() {
        let mut c = cart(0x10, 256, 0x05);
        c.write_control(0x2000, 0xC3);
        assert_eq!(c.high_bank(), 0xC3);
        c.write_control(0x0000, 0x0A);
        c.write_control(0x4000, 7);
        c.write_ram(0xA000, 0x77);
        assert_eq!(c.ram[7 * 0x2000], 0x77);
    }

    #[test]
    fn rom_with_ram_needs_no_enable() {
        let mut c = cart(0x09, 2, 0x02);
        c.write_ram(0xA123, 0x5A);
        assert_eq!(c.read_ram(0xA123), 0x5A);
    }

    #[test]
    fn huc1_switches_between_ram_and_infrared() {
        let mut c = cart(0xFF, 64, 0x03);
        c.write_control(0x2000, 0x3F);
        assert_eq!(c.high_bank(), 0x3F);
        c.write_control(0x4000, 2);
        c.write_ram(0xA000, 0x42); // no enable needed
        assert_eq!(c.ram[2 * 0x2000], 0x42);
        c.write_control(0x0000, 0x0E);
        assert_eq!(c.read_ram(0xA000), 0xC0);
        c.write_ram(0xA000, 0x01);
        c.write_control(0x0000, 0x00);
        assert_eq!(c.read_ram(0xA000), 0x42);
    }

    #[test]
    fn huc3_clock_commands() {
        let mut c = cart(0xFE, 64, 0x03);
        assert!(c.has_battery());
        let cmd = |c: &mut Cartridge, v: u8| {
            c.write_control(0x0000, 0x0B);
            assert!(c.ram_write_needs_sync());
            c.write_ram(0xA000, v);
            c.write_control(0x0000, 0x0C);
            c.read_ram(0xA000)
        };
        // The status request answers 1.
        assert_eq!(cmd(&mut c, 0x62), 1);
        cmd(&mut c, 0x60);
        // Set the time to day 2, 01:05 (65 minutes): address 0, then nybbles.
        cmd(&mut c, 0x40);
        cmd(&mut c, 0x50);
        for n in [0x1, 0x4, 0x0, 0x2, 0x0, 0x0, 0x0] {
            cmd(&mut c, 0x30 | n);
        }
        c.tick(60 * CYCLES_PER_SECOND);
        cmd(&mut c, 0x40);
        let read: Vec<u8> = (0..7).map(|_| cmd(&mut c, 0x10)).collect();
        assert_eq!(read, [0x2, 0x4, 0x0, 0x2, 0x0, 0x0, 0x0]);
        // A day passes while the game is off.
        let Some(Clock::HuC3(h)) = &mut c.clock else {
            panic!()
        };
        h.unix = 1000;
        h.catch_up(1000 + 86_400);
        assert_eq!((h.minutes, h.days), (66, 3));
        let mut b = Clock::HuC3(HuC3Clock::default());
        b.load(&c.clock.as_ref().unwrap().to_bytes());
        assert!(matches!(
            b,
            Clock::HuC3(HuC3Clock {
                minutes: 66,
                days: 3,
                ..
            })
        ));
        // RAM in mode 0xA.
        c.write_control(0x0000, 0x0A);
        c.write_ram(0xA000, 0x99);
        c.write_control(0x0000, 0x00);
        assert_eq!(c.read_ram(0xA000), 0x99);
    }

    /// Clocks a 10-bit command (opcode, then address or more opcode) and
    /// `data` bits into MBC7's EEPROM, then `read` more clocks, returning the
    /// DO pin after each.
    fn eeprom(c: &mut Cartridge, command: u16, data: Option<u16>, read: usize) -> Vec<bool> {
        let bit = |c: &mut Cartridge, b: bool| {
            let di = (b as u8) << 1;
            c.write_ram(0xA080, 0x80 | di);
            c.write_ram(0xA080, 0xC0 | di);
            c.read_ram(0xA080) & 1 != 0
        };
        c.write_ram(0xA080, 0x00);
        bit(c, false);
        bit(c, true); // start bit
        for i in (0..10).rev() {
            bit(c, command >> i & 1 != 0);
        }
        if let Some(d) = data {
            for i in (0..16).rev() {
                bit(c, d >> i & 1 != 0);
            }
        }
        let out = (0..read).map(|_| bit(c, false)).collect();
        c.write_ram(0xA080, 0x00);
        out
    }

    #[test]
    fn mbc7_eeprom_and_accelerometer() {
        let mut c = cart(0x22, 64, 0x00);
        assert!(c.has_tilt() && c.has_eeprom() && !c.has_rumble());
        assert_eq!(c.ram.len(), 256);
        // Registers need both enables.
        assert_eq!(c.read_ram(0xA020), 0xFF);
        c.write_control(0x0000, 0x0A);
        c.write_control(0x4000, 0x40);
        assert_eq!((c.read_ram(0xA020), c.read_ram(0xA030)), (0x00, 0x80));

        // Writes need EWEN first.
        eeprom(&mut c, 0x105, Some(0x1234), 0);
        assert_eq!(c.ram[10..12], [0xFF, 0xFF]);
        eeprom(&mut c, 0x0C0, None, 0);
        eeprom(&mut c, 0x105, Some(0x1234), 0);
        assert_eq!(c.ram[10..12], [0x34, 0x12]);
        assert!(c.ram_dirty);
        // READ: the word's 16 bits, most significant first.
        let bits = eeprom(&mut c, 0x205, None, 16);
        let word = bits.iter().fold(0u16, |w, &b| w << 1 | b as u16);
        assert_eq!(word, 0x1234);
        // ERASE.
        eeprom(&mut c, 0x305, None, 0);
        assert_eq!(c.ram[10..12], [0xFF, 0xFF]);

        // Tilt right and towards the bottom by half: both readings drop.
        c.set_tilt(0, 32767 / 2);
        c.set_tilt(1, -32767);
        c.write_ram(0xA000, 0x55);
        c.write_ram(0xA010, 0xAA);
        let read =
            |c: &Cartridge, a: u16| c.read_ram(a) as u16 | (c.read_ram(a + 0x10) as u16) << 8;
        assert_eq!(
            (read(&c, 0xA020), read(&c, 0xA040)),
            (0x81D0 - 0x37, 0x81D0 + 0x70)
        );
        // No new reading without erasing the latch first.
        c.set_tilt(0, 0);
        c.write_ram(0xA010, 0xAA);
        assert_eq!(read(&c, 0xA020), 0x81D0 - 0x37);
    }

    #[test]
    fn clock_counts_and_carries() {
        let mut r = Rtc {
            live: [59, 59, 23, 0xFF, 0x01], // day 511, 23:59:59
            ..Rtc::default()
        };
        r.tick(CYCLES_PER_SECOND - 1);
        assert_eq!(r.live, [59, 59, 23, 0xFF, 0x01]);
        r.tick(1);
        assert_eq!(r.live, [0, 0, 0, 0, 0x80]); // day 0, overflow flag
        // Out-of-range values count up within their bits without carrying.
        r.live[0] = 63;
        r.tick(CYCLES_PER_SECOND);
        assert_eq!(r.live[0..2], [0, 0]);
        // Halted: nothing moves.
        r.live[4] |= 0x40;
        r.tick(10 * CYCLES_PER_SECOND);
        assert_eq!(r.live[0], 0);
    }

    #[test]
    fn catch_up_and_round_trip() {
        let mut r = Rtc {
            unix: 1_000,
            ..Default::default()
        };
        r.catch_up(1_000 + 2 * 86_400 + 3_661);
        assert_eq!(r.live, [1, 1, 1, 2, 0]);
        assert_eq!(Rtc::from_bytes(&r.to_bytes()).unwrap().live, r.live);
    }

    #[test]
    fn halted_time_is_not_caught_up() {
        let mut r = Rtc::default();
        r.catch_up(1_000);
        r.live[4] |= 0x40;
        r.tick(600 * CYCLES_PER_SECOND);
        r.live[4] &= !0x40;
        // Saved, and loaded again five seconds later.
        let mut r = Rtc::from_bytes(&r.to_bytes()).unwrap();
        r.catch_up(1_605);
        assert_eq!(r.live, [5, 0, 0, 0, 0]);
    }

    /// A host that sets the time late, or first with a later save, doesn't
    /// move the clock on by the years since 1970.
    #[test]
    fn time_set_late_adds_nothing() {
        let now = 1_800_000_000;
        let mut rtc = Rtc::default();
        rtc.tick(2 * CYCLES_PER_SECOND);
        let mut saved = Rtc::from_bytes(&rtc.to_bytes()).unwrap();
        for rtc in [&mut rtc, &mut saved] {
            rtc.catch_up(now);
            assert_eq!((rtc.live, rtc.unix), ([2, 0, 0, 0, 0], now));
            rtc.catch_up(now + 3);
            assert_eq!(rtc.live, [5, 0, 0, 0, 0]);
        }
        let mut clock = HuC3Clock::default();
        clock.tick(2 * CYCLES_PER_SECOND);
        clock.catch_up(now);
        assert_eq!((clock.seconds, clock.minutes, clock.days), (2, 0, 0));
    }
}
