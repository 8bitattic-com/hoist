//! Cartridge memory bank controllers.

use crate::header::{CartridgeType, Header, Mapper};

/// Whether a write to `addr` selects the switchable ROM bank (its low bits,
/// on MBC5). Cartridges not modelled separately behave like MBC5. Code
/// discovery uses this too, so it follows bank switches as the runtime does.
pub fn is_rom_bank_register(mapper: Mapper, addr: u16) -> bool {
    match mapper {
        Mapper::RomOnly => false,
        Mapper::Mbc1 | Mapper::Mbc3 => (0x2000..=0x3FFF).contains(&addr),
        Mapper::Mbc2 => addr < 0x4000 && addr & 0x100 != 0,
        _ => (0x2000..=0x2FFF).contains(&addr),
    }
}

/// The bank a write of `v` to the ROM bank register selects (the low 8 bits
/// on MBC5, whose 9th bit is a separate register).
pub fn rom_bank_selected(mapper: Mapper, v: u8) -> u16 {
    match mapper {
        Mapper::Mbc1 => ((v & 0x1F) as u16).max(1),
        Mapper::Mbc2 => ((v & 0x0F) as u16).max(1),
        Mapper::Mbc3 => ((v & 0x7F) as u16).max(1),
        _ => v as u16,
    }
}

/// A cartridge: ROM, optional save RAM, and the mapper state that selects banks.
pub struct Cartridge {
    rom: Box<[u8]>,
    pub ram: Vec<u8>,
    kind: CartridgeType,
    rom_bank: u16,
    ram_bank: u8,
    ram_enabled: bool,
    /// MBC1 banking mode (0 = ROM, 1 = RAM / advanced).
    mbc1_mode: u8,
    /// Upper two bank bits on MBC1.
    mbc1_upper: u8,
    rom_banks: usize,
    ram_dirty: bool,
    /// MBC3's real-time clock, on cartridges that have one.
    pub rtc: Option<Rtc>,
    /// Rumble motor (MBC5 rumble cartridges): on now, and cycles it has been on.
    rumble_on: bool,
    pub rumble_cycles: u32,
}

/// T-cycles per second at normal speed (the clock's own crystal runs at the
/// same rate whatever the CPU speed).
/// The CPU clock in T-cycles per second.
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
    /// Wall-clock time (Unix seconds) this state corresponds to, if known.
    pub unix: u64,
    latch_armed: bool,
    /// Set when the game sets the clock, or with every cart RAM save.
    pub dirty: bool,
}

/// Size of [`Rtc::to_bytes`].
pub const RTC_STATE_SIZE: usize = 24;

impl Rtc {
    const MASK: [u8; 5] = [0x3F, 0x3F, 0x1F, 0xFF, 0xC1];

    fn halted(&self) -> bool {
        self.live[4] & 0x40 != 0
    }

    pub fn tick(&mut self, cycles: u32) {
        if self.halted() {
            return;
        }
        self.sub += cycles;
        while self.sub >= CYCLES_PER_SECOND {
            self.sub -= CYCLES_PER_SECOND;
            self.unix += 1;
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

impl Cartridge {
    pub fn new(rom: &[u8], header: &Header) -> Self {
        let ram_size = if header.cartridge.mapper == Mapper::Mbc2 {
            512
        } else {
            header.ram_size
        };
        let rom_banks = (rom.len() / 0x4000).max(2);
        Cartridge {
            rom: rom.into(),
            ram: vec![0; ram_size],
            kind: header.cartridge,
            rom_bank: 1,
            ram_bank: 0,
            ram_enabled: false,
            mbc1_mode: 0,
            mbc1_upper: 0,
            rom_banks,
            ram_dirty: false,
            rtc: header.cartridge.timer.then(Rtc::default),
            rumble_on: false,
            rumble_cycles: 0,
        }
    }

    pub fn has_battery(&self) -> bool {
        self.kind.battery
    }

    /// True once save RAM has been written since the last [`Cartridge::clear_dirty`].
    pub fn ram_dirty(&self) -> bool {
        self.ram_dirty
    }

    pub fn clear_dirty(&mut self) {
        self.ram_dirty = false;
    }

    /// The ROM bank mapped at 0x0000..=0x3FFF (0, except in MBC1's mode 1).
    pub fn bank0(&self) -> usize {
        if self.kind.mapper == Mapper::Mbc1 && self.mbc1_mode == 1 {
            ((self.mbc1_upper as usize) << 5) % self.rom_banks
        } else {
            0
        }
    }

    /// The ROM bank currently mapped at 0x4000..=0x7FFF.
    pub fn high_bank(&self) -> u16 {
        let bank = match self.kind.mapper {
            Mapper::Mbc1 => ((self.mbc1_upper as u16) << 5) | self.rom_bank,
            _ => self.rom_bank,
        };
        (bank as usize % self.rom_banks) as u16
    }

    /// The ROM bank mapped at 0x0000..=0x3FFF.
    pub fn read_rom(&self, addr: u16) -> u8 {
        let offset = if addr < 0x4000 {
            self.bank0() * 0x4000 + addr as usize
        } else {
            self.high_bank() as usize * 0x4000 + (addr as usize - 0x4000)
        };
        self.rom.get(offset).copied().unwrap_or(0xFF)
    }

    pub fn write_control(&mut self, addr: u16, v: u8) {
        match self.kind.mapper {
            Mapper::RomOnly => {}
            Mapper::Mbc1 => match addr {
                0x0000..=0x1FFF => self.ram_enabled = v & 0x0F == 0x0A,
                0x2000..=0x3FFF => self.rom_bank = rom_bank_selected(Mapper::Mbc1, v),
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
            Mapper::Mbc3 => match addr {
                0x0000..=0x1FFF => self.ram_enabled = v & 0x0F == 0x0A,
                0x2000..=0x3FFF => self.rom_bank = rom_bank_selected(Mapper::Mbc3, v),
                0x4000..=0x5FFF => self.ram_bank = v,
                _ => {
                    // Writing 0 then 1 copies the running clock to the registers the game reads.
                    if let Some(rtc) = &mut self.rtc {
                        if v == 1 && rtc.latch_armed {
                            rtc.latched = rtc.live;
                        }
                        rtc.latch_armed = v == 0;
                    }
                }
            },
            // MBC5 and anything else we treat like MBC5.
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
        if !self.ram_enabled || self.ram.is_empty() {
            return None;
        }
        let local = (addr - 0xA000) as usize;
        let bank = match self.kind.mapper {
            Mapper::Mbc1 if self.mbc1_mode == 1 => self.mbc1_upper as usize,
            Mapper::Mbc1 => 0,
            Mapper::Mbc2 => return Some(local & 0x1FF),
            Mapper::Mbc3 if self.ram_bank > 3 => return None, // RTC register selected
            _ => self.ram_bank as usize,
        };
        Some((bank * 0x2000 + local) % self.ram.len())
    }

    /// The clock register selected in place of RAM, if any.
    fn rtc_register(&self) -> Option<usize> {
        match (&self.rtc, self.ram_bank) {
            (Some(_), 0x08..=0x0C) if self.ram_enabled => Some(self.ram_bank as usize - 8),
            _ => None,
        }
    }

    /// Whether a write to cart RAM now goes to the clock (which must then be
    /// up to date: compiled code syncs the hardware first).
    pub fn rtc_selected(&self) -> bool {
        self.rtc_register().is_some()
    }

    /// Advance the clock, if the cartridge has one.
    #[inline]
    pub fn tick(&mut self, cycles: u32) {
        if let Some(rtc) = &mut self.rtc {
            rtc.tick(cycles);
        }
        if self.rumble_on {
            self.rumble_cycles += cycles;
        }
    }

    pub fn has_rumble(&self) -> bool {
        self.kind.rumble
    }

    pub fn read_ram(&self, addr: u16) -> u8 {
        if let (Some(i), Some(rtc)) = (self.rtc_register(), &self.rtc) {
            return rtc.latched[i];
        }
        match self.ram_offset(addr) {
            Some(o) if self.kind.mapper == Mapper::Mbc2 => self.ram[o] | 0xF0,
            Some(o) => self.ram[o],
            None => 0xFF,
        }
    }

    pub fn write_ram(&mut self, addr: u16, v: u8) {
        if let Some(i) = self.rtc_register() {
            let rtc = self.rtc.as_mut().unwrap();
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
}
