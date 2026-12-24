//! The cartridge: ROM, its bank switching and its RAM.
//!
//! The CPU sees the cartridge in three 16 KiB slots, from `0000`, `4000` and
//! `8000`, each of which a mapper points at a bank.
//!
//! - Sega's mapper has its registers at `FFFC` to `FFFF`, over the end of the
//!   console's RAM, which takes the writes too: control, then a bank for each
//!   slot. The first 1 KiB is always bank 0's, so the interrupt vectors stay.
//! - Codemasters' has a register at the start of each slot.

use crate::header::{BANK, Header, Mapper};

/// Two banks: the most Sega's mapper reaches.
const RAM_SIZE: usize = 2 * BANK;
/// The RAM of a Codemasters cartridge that has any.
const CODEMASTERS_RAM: usize = 0x2000;
/// Sega's control register: RAM in the last slot, and which bank of it.
const RAM_ON: u8 = 0x08;
const RAM_BANK: u8 = 0x04;

pub struct Cartridge {
    rom: Vec<u8>,
    banks: usize,
    mapper: Mapper,
    /// The ROM bank in each slot.
    slots: [usize; 3],
    /// Sega's control register, or whether Codemasters' RAM is on.
    control: u8,
    /// Empty when the game doesn't use any.
    pub ram: Vec<u8>,
    pub ram_dirty: bool,
    /// The console has the cartridge switched on.
    pub on: bool,
}

impl Cartridge {
    pub fn new(rom: &[u8], header: &Header) -> Self {
        let mut rom = rom.to_vec();
        // Whole banks, as the address lines a smaller ROM lacks would have it.
        let banks = rom.len().div_ceil(BANK).max(1);
        if rom.len() < BANK {
            let part = rom.clone();
            rom = part.into_iter().cycle().take(BANK).collect();
        }
        rom.resize(banks * BANK, 0xFF);
        let mapper = header.mapper;
        Cartridge {
            ram: match mapper {
                Mapper::Sega if names_control(&rom) => vec![0; RAM_SIZE],
                Mapper::Codemasters => vec![0; CODEMASTERS_RAM],
                _ => Vec::new(),
            },
            rom,
            banks,
            mapper,
            slots: Self::first_banks(mapper, banks),
            control: 0,
            ram_dirty: false,
            on: true,
        }
    }

    /// The ROM, in whole banks.
    pub fn rom(&self) -> &[u8] {
        &self.rom
    }

    pub fn banks(&self) -> usize {
        self.banks
    }

    /// The bank each slot holds when a game starts.
    pub fn first_banks(mapper: Mapper, banks: usize) -> [usize; 3] {
        match mapper {
            Mapper::Codemasters => [0, 1 % banks, 0],
            _ => [0, 1 % banks, 2 % banks],
        }
    }

    /// Where in the cartridge RAM `addr` is, if RAM is mapped there.
    #[inline]
    fn ram_at(&self, addr: u16) -> Option<usize> {
        if self.control == 0 || addr < 0x8000 || self.ram.is_empty() {
            return None;
        }
        let at = (addr - 0x8000) as usize;
        match self.mapper {
            Mapper::Codemasters => (addr >= 0xA000).then_some(at & (CODEMASTERS_RAM - 1)),
            _ if self.control & RAM_ON != 0 => Some(
                at + if self.control & RAM_BANK != 0 {
                    BANK
                } else {
                    0
                },
            ),
            _ => None,
        }
    }

    /// The ROM bank at `addr` (below `C000`), or `None` if RAM or nothing is there.
    #[inline]
    pub fn bank(&self, addr: u16) -> Option<u16> {
        if !self.on || self.ram_at(addr).is_some() {
            return None;
        }
        if self.mapper == Mapper::Sega && addr < FIXED {
            return Some(0);
        }
        Some(self.slots[(addr >> 14) as usize] as u16)
    }

    /// Read below `C000`.
    #[inline]
    pub fn read(&self, addr: u16) -> u8 {
        if !self.on {
            return 0xFF;
        }
        if let Some(i) = self.ram_at(addr) {
            return self.ram[i];
        }
        let bank = if addr < FIXED && self.mapper == Mapper::Sega {
            0
        } else {
            self.slots[(addr >> 14) as usize]
        };
        self.rom[bank * BANK + (addr as usize & (BANK - 1))]
    }

    /// Write below `C000`. Returns whether it was to the mapper.
    pub fn write(&mut self, addr: u16, v: u8) -> bool {
        if self.mapper == Mapper::Codemasters && addr & 0x3FFF == 0 {
            let slot = (addr >> 14) as usize;
            if slot == 1 {
                // Its top bit maps the cartridge's RAM, where there is any.
                self.control = v & 0x80;
            }
            self.slots[slot] = v as usize % self.banks;
            return true;
        }
        if let Some(i) = self.ram_at(addr) {
            self.ram_dirty |= self.ram[i] != v;
            self.ram[i] = v;
        }
        false
    }

    /// The CPU wrote `v` to `addr`, from `FFFC` up. Returns whether that was
    /// to the mapper.
    pub fn write_high(&mut self, addr: u16, v: u8) -> bool {
        if self.mapper != Mapper::Sega {
            return false;
        }
        match addr {
            0xFFFC => self.control = v & (RAM_ON | RAM_BANK),
            _ => self.slots[(addr - 0xFFFD) as usize] = v as usize % self.banks,
        }
        true
    }
}

/// The first bytes of a Sega cartridge, which don't switch.
pub const FIXED: u16 = 0x400;

/// Whether the ROM has the address of Sega's control register anywhere. No
/// header says whether a cartridge has RAM, but a game that uses some must
/// switch it on there. Many only clear it, and a few have the bytes as data:
/// their RAM is never written, so there is nothing to save.
fn names_control(rom: &[u8]) -> bool {
    rom.windows(2).any(|w| w == [0xFC, 0xFF])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::header::{Model, Region, Standard};

    /// A cartridge of 8 banks, each filled with its number.
    fn cart(mapper: Mapper) -> Cartridge {
        let mut rom: Vec<u8> = (0..8 * BANK).map(|i| (i / BANK) as u8).collect();
        // Names the control register.
        rom[0x1000..0x1002].copy_from_slice(&[0xFC, 0xFF]);
        Cartridge::new(
            &rom,
            &Header {
                model: Model::MasterSystem,
                region: Region::Export,
                standard: Standard::Ntsc,
                mapper,
                sega: None,
                title: None,
            },
        )
    }

    fn banks(c: &Cartridge) -> [u8; 4] {
        [0x0000, 0x0400, 0x4000, 0x8000].map(|a| c.read(a))
    }

    #[test]
    fn segas_mapper_keeps_the_first_kilobyte() {
        let mut c = cart(Mapper::Sega);
        assert_eq!(banks(&c), [0, 0, 1, 2]);
        for (addr, bank) in [(0xFFFD, 5), (0xFFFE, 6), (0xFFFF, 15)] {
            assert!(c.write_high(addr, bank));
        }
        assert_eq!(banks(&c), [0, 5, 6, 7]);
        assert_eq!((c.bank(0x3FF), c.bank(0x400)), (Some(0), Some(5)));
        assert!(!c.write(0x4000, 1));
        assert_eq!(banks(&c), [0, 5, 6, 7]);
    }

    #[test]
    fn segas_mapper_maps_two_banks_of_ram() {
        let mut c = cart(Mapper::Sega);
        c.write(0x8000, 0xAA);
        assert!(!c.ram_dirty);
        c.write_high(0xFFFC, 0x08);
        c.write(0x8000, 0xAA);
        c.write_high(0xFFFC, 0x0C);
        c.write(0xBFFF, 0xBB);
        assert_eq!((c.read(0x8000), c.read(0xBFFF)), (0, 0xBB));
        assert_eq!((c.ram[0], c.ram[0x7FFF], c.ram_dirty), (0xAA, 0xBB, true));
        assert_eq!((c.bank(0x8000), c.bank(0x4000)), (None, Some(1)));
        c.write_high(0xFFFC, 0);
        assert_eq!(c.read(0x8000), 2);
    }

    #[test]
    fn codemasters_mapper() {
        let mut c = cart(Mapper::Codemasters);
        assert_eq!(banks(&c), [0, 0, 1, 0]);
        for (addr, bank) in [(0x0000, 3), (0x4000, 4), (0x8000, 5)] {
            assert!(c.write(addr, bank));
        }
        assert_eq!(banks(&c), [3, 3, 4, 5]);
        assert!(!c.write(0x8001, 1) && !c.write_high(0xFFFF, 1));
        assert_eq!(banks(&c), [3, 3, 4, 5]);
        // RAM covers the upper half of the last slot.
        c.write(0x4000, 0x84);
        c.write(0xA001, 9);
        assert_eq!([0x4000, 0x8000, 0xA001].map(|a| c.read(a)), [4, 5, 9]);
        assert_eq!(c.bank(0xA001), None);
    }
}
