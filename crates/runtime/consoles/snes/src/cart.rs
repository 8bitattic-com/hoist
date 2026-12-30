//! Super NES cartridges: finding the header in a ROM image, and the
//! cartridge's ROM and save RAM. Where they sit on the bus is the machine's
//! memory map ([`crate::machine`]).

/// The header's place in the ROM for each layout: at the end of the first
/// 32 KiB or 64 KiB, or above 4 MiB.
const HEADER_AT: [(Mapping, usize); 3] = [
    (Mapping::LoRom, 0x7FC0),
    (Mapping::HiRom, 0xFFC0),
    (Mapping::ExHiRom, 0x40_FFC0),
];

/// Least [`score`] for an image to count as a Super NES ROM.
const SCORE_MIN: u32 = 8;

/// How the cartridge wires its ROM to the bus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mapping {
    /// 32 KiB of ROM in the upper half of each bank.
    LoRom,
    /// 64 KiB of ROM per bank.
    HiRom,
    /// HiROM for more than 4 MiB.
    ExHiRom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Region {
    /// 60 Hz, 262 lines.
    Ntsc,
    /// 50 Hz, 312 lines.
    Pal,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Header {
    pub title: String,
    pub mapping: Mapping,
    /// The ROM is fast enough for 6-clock access (FastROM).
    pub fast: bool,
    /// What else is on the board: 0 ROM only, 1 with RAM, 2 with battery
    /// RAM; anything higher has a coprocessor.
    pub chipset: u8,
    /// The ROM's size, rounded up to a power of two, if the header has a
    /// possible one.
    pub rom_size: Option<usize>,
    pub ram_size: usize,
    pub region: Region,
    /// Whether the header's checksum and its complement agree.
    pub checksum_ok: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum CartError {
    NotSnes,
    /// The board has a coprocessor (its chipset byte).
    UnsupportedChip(u8),
}

impl std::fmt::Display for CartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CartError::NotSnes => f.write_str("not a Super NES ROM"),
            CartError::UnsupportedChip(c) => {
                write!(f, "the cartridge's {} is not supported yet", chip_name(*c))
            }
        }
    }
}

impl std::error::Error for CartError {}

/// The usual name of the coprocessor a chipset byte names.
fn chip_name(chipset: u8) -> &'static str {
    match chipset >> 4 {
        0x0 => "DSP coprocessor",
        0x1 => "Super FX coprocessor",
        0x2 => "OBC1 coprocessor",
        0x3 => "SA-1 coprocessor",
        0x4 => "S-DD1 coprocessor",
        0x5 => "S-RTC clock",
        _ => "coprocessor",
    }
}

/// The game's own bytes: the image without the 512-byte header some
/// copiers put in front (which leaves the size 512 over a multiple of 1 KiB).
pub fn game_data(image: &[u8]) -> &[u8] {
    if image.len() % 1024 == 512 {
        &image[512..]
    } else {
        image
    }
}

/// The size a header's `code` stands for: 128 KiB to 8 MiB.
fn rom_size(code: u8) -> Option<usize> {
    (0x07..=0x0D).contains(&code).then(|| 1024 << code)
}

/// How much the 64 bytes at `at` look like the header of a ROM laid out as
/// `mapping`.
fn score(rom: &[u8], mapping: Mapping, at: usize) -> u32 {
    let Some(h) = rom.get(at..at + 0x40) else {
        return 0;
    };
    let word = |i: usize| u16::from_le_bytes([h[i], h[i + 1]]);
    let reset = word(0x3C);
    if reset < 0x8000 {
        return 0;
    }
    let mut score = 1;
    // The reset routine starts by turning interrupts off or leaving
    // emulation mode, or by jumping to one that does.
    let entry = (at & !0x7FFF) + (reset as usize & 0x7FFF);
    if matches!(
        rom.get(entry),
        Some(0x78 | 0x18 | 0x38 | 0x9C | 0x4C | 0x5C | 0x20 | 0x22 | 0xA9 | 0xA2 | 0xC2 | 0xE2)
    ) {
        score += 4;
    }
    if word(0x1C) ^ word(0x1E) == 0xFFFF {
        score += 4;
    }
    let layout = match h[0x15] & 0x0F {
        0 | 2 | 3 => Some(Mapping::LoRom),
        1 => Some(Mapping::HiRom),
        5 => Some(Mapping::ExHiRom),
        _ => None,
    };
    if h[0x15] & 0xE0 == 0x20 && layout == Some(mapping) {
        score += 3;
    }
    if h[..21].iter().all(|b| (0x20..0x7F).contains(b)) {
        score += 2;
    }
    if rom_size(h[0x17]).is_some() {
        score += 1;
    }
    if h[0x18] <= 0x08 {
        score += 1;
    }
    score
}

impl Header {
    /// Find and read the header of `rom` (the game's own bytes).
    pub fn parse(rom: &[u8]) -> Result<Header, CartError> {
        let (mapping, at, best) = HEADER_AT
            .iter()
            .map(|&(m, at)| (m, at, score(rom, m, at)))
            .max_by_key(|&(_, _, s)| s)
            .expect("three layouts");
        if best < SCORE_MIN {
            return Err(CartError::NotSnes);
        }
        let h = &rom[at..at + 0x40];
        let title = h[..21]
            .iter()
            .map(|&b| {
                if (0x20..0x7F).contains(&b) {
                    b as char
                } else {
                    ' '
                }
            })
            .collect::<String>()
            .trim()
            .to_string();
        let chipset = h[0x16];
        Ok(Header {
            title,
            mapping,
            fast: h[0x15] & 0x10 != 0,
            chipset,
            rom_size: rom_size(h[0x17]),
            ram_size: match h[0x18] {
                0 => 0,
                n => 1024 << n.min(8),
            },
            // Japan, North America, South Korea, Canada and Brazil are 60 Hz.
            region: match h[0x19] {
                0x00 | 0x01 | 0x0D | 0x0F | 0x10 => Region::Ntsc,
                _ => Region::Pal,
            },
            checksum_ok: u16::from_le_bytes([h[0x1C], h[0x1D]])
                ^ u16::from_le_bytes([h[0x1E], h[0x1F]])
                == 0xFFFF,
        })
    }

    /// Whether the save RAM keeps its contents (a battery on the board).
    pub fn battery(&self) -> bool {
        self.ram_size > 0 && self.chipset & 0x0F == 2
    }
}

pub struct Cartridge {
    pub header: Header,
    rom: Vec<u8>,
    /// Save RAM; its size is a power of two, or zero.
    pub sram: Vec<u8>,
    pub sram_dirty: bool,
}

impl Cartridge {
    /// A cartridge from a ROM image (with or without a copier header).
    pub fn new(image: &[u8]) -> Result<Cartridge, CartError> {
        let rom = game_data(image);
        let header = Header::parse(rom)?;
        if header.chipset > 2 {
            return Err(CartError::UnsupportedChip(header.chipset));
        }
        let sram = vec![0xFF; header.ram_size];
        Ok(Cartridge {
            header,
            rom: rom.to_vec(),
            sram,
            sram_dirty: false,
        })
    }

    pub fn rom(&self) -> &[u8] {
        &self.rom
    }

    /// Where the bus address `addr` (bank and offset) is in the ROM, if the
    /// cartridge puts ROM there. A ROM smaller than the space its layout
    /// gives it repeats.
    pub fn rom_offset(&self, addr: u32) -> Option<usize> {
        self.rom_position(addr).map(|at| at % self.rom.len())
    }

    /// As [`Cartridge::rom_offset`], but only where the ROM itself is, not
    /// its repeats. Games run their code there.
    pub fn rom_offset_unrepeated(&self, addr: u32) -> Option<usize> {
        self.rom_position(addr).filter(|&at| at < self.rom.len())
    }

    /// Where the cartridge's layout puts `addr` in a ROM of any size.
    fn rom_position(&self, addr: u32) -> Option<usize> {
        let (bank, a) = ((addr >> 16) as usize & 0xFF, addr as usize & 0xFFFF);
        // Banks $7E and $7F are the console's RAM, and so is the bottom of
        // banks $00-$3F and $80-$BF, with the I/O registers.
        if bank == 0x7E || bank == 0x7F || (bank & 0x40 == 0 && a < 0x8000) {
            return None;
        }
        Some(match self.header.mapping {
            Mapping::LoRom => {
                if a < 0x8000 && bank & 0x7F >= 0x70 && !self.sram.is_empty() {
                    return None;
                }
                (bank & 0x7F) << 15 | (a & 0x7FFF)
            }
            Mapping::HiRom => (bank & 0x3F) << 16 | a,
            Mapping::ExHiRom => (bank & 0x3F) << 16 | a | if bank < 0x80 { 0x40_0000 } else { 0 },
        })
    }

    /// Where the bus address `addr` is in the save RAM, if anywhere.
    pub fn sram_offset(&self, addr: u32) -> Option<usize> {
        if self.sram.is_empty() {
            return None;
        }
        let (bank, a) = ((addr >> 16) as usize & 0xFF, addr as usize & 0xFFFF);
        if bank == 0x7E || bank == 0x7F {
            return None;
        }
        let offset = match self.header.mapping {
            // Banks $70-$7D and $F0-$FF, lower half.
            Mapping::LoRom if a < 0x8000 && bank & 0x7F >= 0x70 => ((bank & 0x7F) - 0x70) << 15 | a,
            // $6000-$7FFF of banks $20-$3F and $A0-$BF, and on boards with two
            // ROMs, of $10-$1F and $90-$9F. Nothing says which board it is, and
            // others have nothing there. ExHiROM's one board with save RAM, Tales
            // of Phantasia's, has it in banks $80-$BF.
            Mapping::HiRom | Mapping::ExHiRom
                if (0x6000..0x8000).contains(&a)
                    && match self.header.mapping {
                        Mapping::ExHiRom => (0x80..0xC0).contains(&bank),
                        _ => (0x10..0x40).contains(&(bank & 0x7F)),
                    } =>
            {
                (bank & 0x1F) << 13 | (a & 0x1FFF)
            }
            _ => return None,
        };
        Some(offset & (self.sram.len() - 1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A ROM of `size` bytes with a header for `mapping` at `at`.
    fn image(size: usize, at: usize, mode: u8, ram: u8) -> Vec<u8> {
        let mut rom = vec![0u8; size];
        rom[at..at + 21].copy_from_slice(b"TEST GAME            ");
        rom[at + 0x15] = mode;
        rom[at + 0x16] = if ram > 0 { 2 } else { 0 };
        rom[at + 0x17] = 0x08;
        rom[at + 0x18] = ram;
        rom[at + 0x19] = 0x01;
        rom[at + 0x1C..at + 0x20].copy_from_slice(&[0xCD, 0xAB, 0x32, 0x54]);
        rom[at + 0x3C..at + 0x3E].copy_from_slice(&[0x00, 0x80]);
        rom[at & !0x7FFF] = 0x78;
        rom
    }

    #[test]
    fn finds_the_header() {
        let lo = image(0x4_0000, 0x7FC0, 0x20, 3);
        let h = Header::parse(&lo).unwrap();
        assert_eq!(
            (h.mapping, h.fast, h.ram_size),
            (Mapping::LoRom, false, 8192)
        );
        assert_eq!((h.title.as_str(), h.region), ("TEST GAME", Region::Ntsc));
        assert!(h.checksum_ok && h.battery());
        let hi = image(0x4_0000, 0xFFC0, 0x31, 0);
        let h = Header::parse(&hi).unwrap();
        assert_eq!((h.mapping, h.fast, h.ram_size), (Mapping::HiRom, true, 0));
        assert_eq!(Header::parse(&[0; 0x1_0000]), Err(CartError::NotSnes));
    }

    #[test]
    fn copier_header_is_not_the_game() {
        let rom = image(0x4_0000, 0x7FC0, 0x20, 0);
        let copied = [vec![0u8; 512], rom.clone()].concat();
        assert_eq!(game_data(&copied), rom.as_slice());
        assert!(Cartridge::new(&copied).is_ok());
    }

    #[test]
    fn maps_rom_and_save_ram() {
        let lo = Cartridge::new(&image(0x4_0000, 0x7FC0, 0x20, 3)).unwrap();
        assert_eq!(lo.rom_offset(0x00_8000), Some(0));
        assert_eq!(lo.rom_offset(0x81_8123), Some(0x8123));
        assert_eq!(lo.rom_offset(0x00_1234), None);
        assert_eq!(lo.rom_offset(0x7E_8000), None);
        // The 256 KiB ROM repeats from bank $08.
        assert_eq!(lo.rom_offset(0x08_8000), Some(0));
        assert_eq!(lo.rom_offset_unrepeated(0x08_8000), None);
        assert_eq!(lo.rom_offset_unrepeated(0x87_8000), Some(0x3_8000));
        assert_eq!(lo.sram_offset(0x70_0010), Some(0x10));
        assert_eq!(lo.sram_offset(0x70_2010), Some(0x10));
        assert_eq!(lo.rom_offset(0x70_0010), None);
        let hi = Cartridge::new(&image(0x4_0000, 0xFFC0, 0x21, 3)).unwrap();
        assert_eq!(hi.rom_offset(0xC1_2345), Some(0x1_2345));
        assert_eq!(hi.rom_offset(0x01_8345), Some(0x1_8345));
        assert_eq!(hi.sram_offset(0x30_6001), Some(1));
        assert_eq!(hi.sram_offset(0x30_8001), None);
        assert_eq!(hi.sram_offset(0x91_6001), Some(1));
        assert_eq!(hi.sram_offset(0x00_6001), None);
        // Tales of Phantasia's board.
        let ex = Cartridge::new(&image(0x60_0000, 0x40_FFC0, 0x35, 3)).unwrap();
        assert_eq!(ex.header.mapping, Mapping::ExHiRom);
        assert_eq!(ex.sram_offset(0x80_6001), Some(1));
        assert_eq!(ex.sram_offset(0xBF_7FFF), Some(0x1FFF));
        assert_eq!(ex.sram_offset(0x30_6001), None);
    }

    #[test]
    fn coprocessors_are_refused() {
        let mut rom = image(0x4_0000, 0x7FC0, 0x20, 0);
        rom[0x7FC0 + 0x16] = 0x13;
        assert_eq!(
            Cartridge::new(&rom).err(),
            Some(CartError::UnsupportedChip(0x13))
        );
    }
}
