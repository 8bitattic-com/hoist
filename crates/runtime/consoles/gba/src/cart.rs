//! The cartridge: the ROM, the memory that saves (battery-backed RAM, flash
//! or an EEPROM), and a clock on the ROM's own pins ([`crate::rtc`]).

use crate::rtc::Rtc;

/// The kind of memory a game saves in. The header doesn't say, but games
/// contain the name of the library that drives it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveKind {
    None,
    Sram,
    Flash64,
    Flash128,
    Eeprom,
}

impl SaveKind {
    pub fn of(rom: &[u8]) -> SaveKind {
        const NAMES: [(&[u8], SaveKind); 5] = [
            (b"EEPROM_V", SaveKind::Eeprom),
            (b"FLASH1M_V", SaveKind::Flash128),
            (b"FLASH512_V", SaveKind::Flash64),
            (b"FLASH_V", SaveKind::Flash64),
            (b"SRAM_", SaveKind::Sram),
        ];
        // The libraries are word-aligned.
        rom.as_chunks::<4>()
            .0
            .iter()
            .enumerate()
            .filter(|(_, w)| matches!(w[0], b'E' | b'F' | b'S'))
            .find_map(|(i, _)| {
                let at = &rom[i * 4..];
                let (name, kind) = NAMES.iter().find(|(n, _)| at.starts_with(n))?;
                // "SRAM_V113" or "SRAM_F_V102".
                let rest = &at[name.len()..];
                let sram = rest.starts_with(b"V") || rest.starts_with(b"F_V");
                (*kind != SaveKind::Sram || sram).then_some(*kind)
            })
            .unwrap_or(SaveKind::None)
    }

    /// Bytes to keep. An EEPROM shows its size only when the game uses it,
    /// so there is room for the larger.
    pub fn size(self) -> usize {
        match self {
            SaveKind::None => 0,
            SaveKind::Sram => 0x8000,
            SaveKind::Flash64 => 0x1_0000,
            SaveKind::Flash128 => 0x2_0000,
            SaveKind::Eeprom => 0x2000,
        }
    }

    /// What save slots of this kind are called.
    pub fn name(self) -> &'static str {
        match self {
            SaveKind::None => "",
            SaveKind::Sram => "cart_ram",
            SaveKind::Flash64 | SaveKind::Flash128 => "flash",
            SaveKind::Eeprom => "eeprom",
        }
    }
}

/// Where a flash chip is in a command sequence.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Command {
    #[default]
    Idle,
    /// 0xAA written to 0x5555.
    First,
    /// Then 0x55 to 0x2AAA: a command follows.
    Second,
    /// The next write is a byte's new value.
    Program,
    /// The next write picks the bank.
    Bank,
}

#[derive(Debug, Default)]
struct Flash {
    command: Command,
    /// An erase command was given; the next command says of what.
    erase: bool,
    /// Reads give the chip's maker and model.
    id: bool,
    bank: usize,
}

/// The serial EEPROM's side of a transfer, a bit per access.
#[derive(Debug, Default)]
struct Eeprom {
    /// Bits of an address: 6 (512 bytes) or 14 (8 KiB), 0 until a transfer's
    /// length shows it.
    address_bits: u32,
    /// Bits received of the request being sent.
    bits: u32,
    head: u32,
    data: u64,
    /// The block being read, and how many bits are left of it with the four
    /// before it that say nothing.
    out: u64,
    out_left: u32,
}

pub struct Cartridge {
    pub rom: &'static [u8],
    pub kind: SaveKind,
    pub save: Vec<u8>,
    /// The save memory changed since the host last looked.
    pub dirty: bool,
    pub rtc: Option<Rtc>,
    flash: Flash,
    eeprom: Eeprom,
    /// The pins a game drives through the ROM's address space: their
    /// levels, which it drives, and whether it can read them.
    pins: u8,
    outputs: u8,
    readable: bool,
}

/// Where the cartridge's pins appear in the ROM.
const GPIO: std::ops::Range<u32> = 0xC4..0xCA;

impl Cartridge {
    pub fn new(rom: &'static [u8]) -> Cartridge {
        let kind = SaveKind::of(rom);
        let clock = rom
            .as_chunks::<4>()
            .0
            .iter()
            .enumerate()
            .any(|(i, w)| w == b"SIIR" && rom[i * 4..].starts_with(b"SIIRTC_V"));
        Cartridge {
            rom,
            kind,
            save: vec![0xFF; kind.size()],
            dirty: false,
            rtc: clock.then(Rtc::default),
            flash: Flash::default(),
            eeprom: Eeprom::default(),
            pins: 0,
            outputs: 0,
            readable: false,
        }
    }

    /// The halfword of ROM at `addr`. Past the end, the address itself is
    /// still on the lines it shares with the data.
    #[inline]
    pub fn rom16(&self, addr: u32) -> u16 {
        let at = (addr & 0x01FF_FFFE) as usize;
        match self.rom.get(at..at + 2) {
            Some(b) => u16::from_le_bytes([b[0], b[1]]),
            None => (addr >> 1) as u16,
        }
    }

    #[inline]
    pub fn rom32(&self, addr: u32) -> u32 {
        let at = (addr & 0x01FF_FFFC) as usize;
        match self.rom.get(at..at + 4) {
            Some(b) => u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            None => self.rom16(addr) as u32 | (self.rom16(addr | 2) as u32) << 16,
        }
    }

    /// Whether reads around `addr` can differ from the ROM's bytes.
    #[inline]
    pub fn special(&self, addr: u32) -> bool {
        self.is_eeprom(addr) || (self.readable && GPIO.contains(&(addr & 0x01FF_FFFE)))
    }

    /// A read where [`Cartridge::special`] says.
    pub fn read_special(&mut self, addr: u32) -> u16 {
        if self.is_eeprom(addr) {
            return self.eeprom_read();
        }
        match addr & 0xE {
            4 => {
                let device = self.rtc.as_ref().map_or(0, |r| r.output());
                (self.pins & self.outputs | device & !self.outputs) as u16
            }
            6 => self.outputs as u16,
            _ => self.readable as u16,
        }
    }

    /// A write to the ROM's address space.
    pub fn write_rom(&mut self, addr: u32, v: u16) {
        if self.is_eeprom(addr) {
            self.eeprom_write(v & 1 != 0);
            return;
        }
        if !GPIO.contains(&(addr & 0x01FF_FFFE)) || self.rtc.is_none() {
            return;
        }
        match addr & 0xE {
            4 => self.pins = v as u8 & 0xF & self.outputs | self.pins & !self.outputs,
            6 => self.outputs = v as u8 & 0xF,
            _ => self.readable = v & 1 != 0,
        }
        if let Some(rtc) = &mut self.rtc {
            rtc.drive(self.pins, self.outputs);
        }
    }

    pub fn read_save(&self, addr: u32) -> u8 {
        let at = (addr & 0xFFFF) as usize;
        match self.kind {
            SaveKind::Sram => self.save[at & 0x7FFF],
            SaveKind::Flash64 | SaveKind::Flash128 => {
                if self.flash.id && at < 2 {
                    // A Panasonic and a Sanyo chip.
                    let id = if self.kind == SaveKind::Flash64 {
                        [0x32, 0x1B]
                    } else {
                        [0x62, 0x13]
                    };
                    return id[at];
                }
                self.save[self.flash.bank << 16 | at]
            }
            _ => 0xFF,
        }
    }

    pub fn write_save(&mut self, addr: u32, v: u8) {
        let at = (addr & 0xFFFF) as usize;
        match self.kind {
            SaveKind::Sram => self.put(at & 0x7FFF, v),
            SaveKind::Flash64 | SaveKind::Flash128 => self.flash_write(at, v),
            _ => {}
        }
    }

    fn put(&mut self, at: usize, v: u8) {
        if self.save[at] != v {
            self.save[at] = v;
            self.dirty = true;
        }
    }

    fn flash_write(&mut self, at: usize, v: u8) {
        let bank = self.flash.bank << 16;
        match (self.flash.command, at, v) {
            (Command::Program, ..) => {
                // Programming only clears bits.
                self.put(bank | at, self.save[bank | at] & v);
                self.flash.command = Command::Idle;
            }
            (Command::Bank, 0, _) => {
                self.flash.bank = (v & 1) as usize;
                self.flash.command = Command::Idle;
            }
            (Command::Idle, 0x5555, 0xAA) => self.flash.command = Command::First,
            (Command::First, 0x2AAA, 0x55) => self.flash.command = Command::Second,
            (Command::Second, _, 0x30) if self.flash.erase => {
                let sector = bank | at & 0xF000;
                self.save[sector..sector + 0x1000].fill(0xFF);
                self.dirty = true;
                self.flash.erase = false;
                self.flash.command = Command::Idle;
            }
            (Command::Second, 0x5555, _) => {
                let erase = std::mem::take(&mut self.flash.erase);
                self.flash.command = Command::Idle;
                match v {
                    0x10 if erase => {
                        self.save.fill(0xFF);
                        self.dirty = true;
                    }
                    0x80 => self.flash.erase = true,
                    0x90 => self.flash.id = true,
                    0xA0 => self.flash.command = Command::Program,
                    0xB0 if self.kind == SaveKind::Flash128 => self.flash.command = Command::Bank,
                    0xF0 => self.flash.id = false,
                    _ => {}
                }
            }
            (_, _, 0xF0) => {
                self.flash.id = false;
                self.flash.erase = false;
                self.flash.command = Command::Idle;
            }
            _ => self.flash.command = Command::Idle,
        }
    }

    /// The EEPROM answers in the last region of the address space, or only
    /// at its very end if the ROM is there too.
    #[inline]
    pub fn is_eeprom(&self, addr: u32) -> bool {
        self.kind == SaveKind::Eeprom
            && addr >> 24 == 0xD
            && (self.rom.len() <= 0x100_0000 || addr & 0xFF_FF00 == 0xFF_FF00)
    }

    /// A DMA of `units` to or from the EEPROM starts: its length tells how
    /// many bits an address has.
    pub fn eeprom_transfer(&mut self, units: u32) {
        match units {
            9 | 73 => self.eeprom.address_bits = 6,
            17 | 81 => self.eeprom.address_bits = 14,
            _ => {}
        }
    }

    fn eeprom_write(&mut self, bit: bool) {
        let e = &mut self.eeprom;
        let bits = if e.address_bits == 0 {
            6
        } else {
            e.address_bits
        };
        // A request is 1, then 1 to read or 0 to write, the block's address,
        // the block to write, and a 0.
        if e.bits == 0 && !bit {
            return;
        }
        if e.bits < 2 + bits {
            e.head = e.head << 1 | bit as u32;
        } else if e.bits < 2 + bits + 64 {
            e.data = e.data << 1 | bit as u64;
        }
        e.bits += 1;
        let reads = e.bits >= 2 && e.head >> (e.bits.min(2 + bits) - 2) & 1 != 0;
        let length = 2 + bits + if reads { 1 } else { 65 };
        if e.bits < length {
            return;
        }
        let blocks = if bits == 6 { 64 } else { 1024 };
        let at = (e.head & (blocks - 1)) as usize * 8;
        let data = e.data;
        e.bits = 0;
        e.head = 0;
        e.data = 0;
        if reads {
            let block = self.save[at..at + 8].try_into().unwrap_or_default();
            self.eeprom.out = u64::from_be_bytes(block);
            self.eeprom.out_left = 68;
        } else {
            self.eeprom.out_left = 0;
            for (i, b) in data.to_be_bytes().into_iter().enumerate() {
                self.put(at + i, b);
            }
        }
    }

    fn eeprom_read(&mut self) -> u16 {
        let e = &mut self.eeprom;
        if e.out_left == 0 {
            // Ready: writes are done at once.
            return 1;
        }
        e.out_left -= 1;
        if e.out_left >= 64 {
            0
        } else {
            (e.out >> e.out_left & 1) as u16
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cart(name: &[u8]) -> Cartridge {
        let mut rom = vec![0; 0x200];
        rom[0x100..0x100 + name.len()].copy_from_slice(name);
        Cartridge::new(rom.leak())
    }

    #[test]
    fn finds_the_kind_of_save() {
        for (name, kind) in [
            (&b"EEPROM_V124"[..], SaveKind::Eeprom),
            (b"SRAM_V113", SaveKind::Sram),
            (b"SRAM_F_V102", SaveKind::Sram),
            (b"FLASH_V126", SaveKind::Flash64),
            (b"FLASH512_V131", SaveKind::Flash64),
            (b"FLASH1M_V103", SaveKind::Flash128),
            (b"SRAM_WAIT", SaveKind::None),
        ] {
            assert_eq!(cart(name).kind, kind);
        }
    }

    #[test]
    fn flash_programs_erases_and_switches_banks() {
        let mut c = cart(b"FLASH1M_V103");
        let command = |c: &mut Cartridge, v| {
            c.write_save(0x5555, 0xAA);
            c.write_save(0x2AAA, 0x55);
            c.write_save(0x5555, v);
        };
        command(&mut c, 0x90);
        assert_eq!([c.read_save(0), c.read_save(1)], [0x62, 0x13]);
        command(&mut c, 0xF0);
        assert_eq!(c.read_save(0), 0xFF);
        command(&mut c, 0xB0);
        c.write_save(0, 1);
        command(&mut c, 0xA0);
        c.write_save(0x1234, 0x5A);
        assert_eq!(c.read_save(0x1234), 0x5A);
        assert_eq!(c.save[0x1_1234], 0x5A);
        assert!(c.dirty);
        command(&mut c, 0x80);
        c.write_save(0x5555, 0xAA);
        c.write_save(0x2AAA, 0x55);
        c.write_save(0x1000, 0x30);
        assert_eq!(c.read_save(0x1234), 0xFF);
    }

    #[test]
    fn eeprom_keeps_blocks() {
        for bits in [6, 14] {
            let mut c = cart(b"EEPROM_V124");
            c.eeprom_transfer(2 + bits + 65);
            let send = |c: &mut Cartridge, v: u64, n: u32| {
                for i in (0..n).rev() {
                    c.write_rom(0x0D00_0000, (v >> i & 1) as u16);
                }
            };
            send(&mut c, 0b10, 2);
            send(&mut c, 5, bits);
            send(&mut c, 0x0123_4567_89AB_CDEF, 64);
            send(&mut c, 0, 1);
            assert_eq!(c.read_special(0x0D00_0000), 1);
            assert_eq!(c.save[40..44], [0x01, 0x23, 0x45, 0x67]);
            c.eeprom_transfer(2 + bits + 1);
            send(&mut c, 0b11, 2);
            send(&mut c, 5, bits);
            send(&mut c, 0, 1);
            let got = (0..68).fold(0u128, |v, _| v << 1 | c.read_special(0x0D00_0000) as u128);
            assert_eq!(got, 0x0123_4567_89AB_CDEF);
        }
    }
}
