//! Cartridge header parsing (0x0100..=0x014F).
//!
//! Reference: Pan Docs, "The Cartridge Header".

use std::fmt;

const HEADER_END: usize = 0x150;
const ROM_BANK_SIZE: usize = 0x4000;
const RAM_BANK_SIZE: usize = 0x2000;

const NINTENDO_LOGO: [u8; 48] = [
    0xCE, 0xED, 0x66, 0x66, 0xCC, 0x0D, 0x00, 0x0B, 0x03, 0x73, 0x00, 0x83, 0x00, 0x0C, 0x00, 0x0D,
    0x00, 0x08, 0x11, 0x1F, 0x88, 0x89, 0x00, 0x0E, 0xDC, 0xCC, 0x6E, 0xE6, 0xDD, 0xDD, 0xD9, 0x99,
    0xBB, 0xBB, 0x67, 0x63, 0x6E, 0x0E, 0xEC, 0xCC, 0xDD, 0xDC, 0x99, 0x9F, 0xBB, 0xB9, 0x33, 0x3E,
];

/// How the cartridge maps ROM and RAM banks into the address space.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mapper {
    RomOnly,
    Mbc1,
    /// MBC1 wired for 1 MiB multi-game carts: the upper bank bits select one
    /// of four 256 KiB games.
    Mbc1M,
    Mbc2,
    Mmm01,
    Mbc3,
    /// MBC3 with an 8-bit ROM bank and eight RAM banks.
    Mbc30,
    Mbc5,
    Mbc6,
    Mbc7,
    PocketCamera,
    Tama5,
    HuC3,
    HuC1,
}

impl fmt::Display for Mapper {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Mapper::RomOnly => "ROM only",
            Mapper::Mbc1 => "MBC1",
            Mapper::Mbc1M => "MBC1M",
            Mapper::Mbc2 => "MBC2",
            Mapper::Mmm01 => "MMM01",
            Mapper::Mbc3 => "MBC3",
            Mapper::Mbc30 => "MBC30",
            Mapper::Mbc5 => "MBC5",
            Mapper::Mbc6 => "MBC6",
            Mapper::Mbc7 => "MBC7",
            Mapper::PocketCamera => "Pocket Camera",
            Mapper::Tama5 => "TAMA5",
            Mapper::HuC3 => "HuC3",
            Mapper::HuC1 => "HuC1",
        })
    }
}

/// Decoded cartridge type byte (0x0147).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CartridgeType {
    pub code: u8,
    pub mapper: Mapper,
    pub ram: bool,
    pub battery: bool,
    pub timer: bool,
    pub rumble: bool,
    /// The code is not one we know: the cartridge runs as MBC5.
    pub guessed: bool,
}

impl CartridgeType {
    pub fn decode(code: u8) -> Option<Self> {
        use Mapper::*;
        let (mapper, ram, battery, timer, rumble) = match code {
            0x00 => (RomOnly, false, false, false, false),
            0x01 => (Mbc1, false, false, false, false),
            0x02 => (Mbc1, true, false, false, false),
            0x03 => (Mbc1, true, true, false, false),
            0x05 => (Mbc2, false, false, false, false),
            0x06 => (Mbc2, false, true, false, false),
            0x08 => (RomOnly, true, false, false, false),
            0x09 => (RomOnly, true, true, false, false),
            0x0B => (Mmm01, false, false, false, false),
            0x0C => (Mmm01, true, false, false, false),
            0x0D => (Mmm01, true, true, false, false),
            0x0F => (Mbc3, false, true, true, false),
            0x10 => (Mbc3, true, true, true, false),
            0x11 => (Mbc3, false, false, false, false),
            0x12 => (Mbc3, true, false, false, false),
            0x13 => (Mbc3, true, true, false, false),
            0x19 => (Mbc5, false, false, false, false),
            0x1A => (Mbc5, true, false, false, false),
            0x1B => (Mbc5, true, true, false, false),
            0x1C => (Mbc5, false, false, false, true),
            0x1D => (Mbc5, true, false, false, true),
            0x1E => (Mbc5, true, true, false, true),
            0x20 => (Mbc6, false, false, false, false),
            0x22 => (Mbc7, true, true, false, true),
            0xFC => (PocketCamera, false, false, false, false),
            0xFD => (Tama5, false, false, false, false),
            0xFE => (HuC3, true, true, true, false),
            0xFF => (HuC1, true, true, false, false),
            _ => return None,
        };
        Some(CartridgeType {
            code,
            mapper,
            ram,
            battery,
            timer,
            rumble,
            guessed: false,
        })
    }

    /// An unknown code: run as MBC5, the most capable common mapper, with
    /// battery-backed RAM if the header gives a RAM size.
    fn guess(code: u8, ram: bool) -> Self {
        CartridgeType {
            code,
            mapper: Mapper::Mbc5,
            ram,
            battery: ram,
            timer: false,
            rumble: false,
            guessed: true,
        }
    }
}

impl fmt::Display for CartridgeType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.guessed {
            f.write_str("unknown, run as ")?;
        }
        write!(f, "{}", self.mapper)?;
        for (on, name) in [
            (self.ram, "RAM"),
            (self.battery, "battery"),
            (self.timer, "timer"),
            (self.rumble, "rumble"),
        ] {
            if on {
                write!(f, " + {name}")?;
            }
        }
        Ok(())
    }
}

/// What the cartridge says about Game Boy Color support (0x0143).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CgbSupport {
    /// Original Game Boy only.
    None,
    /// Runs on both; uses colour features on a GBC (0x80).
    Compatible,
    /// Game Boy Color only (0xC0).
    Required,
}

#[derive(Debug, PartialEq, Eq)]
pub enum HeaderError {
    TooSmall(usize),
}

impl fmt::Display for HeaderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HeaderError::TooSmall(n) => {
                write!(f, "file is {n} bytes, too small for a Game Boy ROM")
            }
        }
    }
}

impl std::error::Error for HeaderError {}

#[derive(Debug, PartialEq, Eq)]
pub struct Header {
    pub title: String,
    /// The 4-character game code of later Game Boy Color carts (`AZ8E`).
    pub game_code: Option<String>,
    pub cgb: CgbSupport,
    pub sgb: bool,
    pub cartridge: CartridgeType,
    pub rom_size: usize,
    pub ram_size: usize,
    /// 0x00 = Japan, 0x01 = elsewhere.
    pub destination: u8,
    pub version: u8,
    pub logo_ok: bool,
    pub header_checksum_ok: bool,
    pub global_checksum_ok: bool,
}

impl Header {
    pub fn parse(rom: &[u8]) -> Result<Self, HeaderError> {
        if rom.len() < HEADER_END {
            return Err(HeaderError::TooSmall(rom.len()));
        }
        let cgb = match rom[0x143] {
            0xC0 => CgbSupport::Required,
            b if b & 0x80 != 0 => CgbSupport::Compatible,
            _ => CgbSupport::None,
        };
        // Title is 16 bytes on old carts; CGB carts reuse the last byte for
        // the colour flag, and later ones the 4 before it for a game code
        // (`ZELDA NAYRU` + `AZ8E`).
        let game_code = (cgb != CgbSupport::None)
            .then(|| &rom[0x13F..0x143])
            .filter(|c| is_game_code(c))
            .map(|c| String::from_utf8_lossy(c).into_owned());
        let title_end = match (&game_code, cgb) {
            (Some(_), _) => 0x13F,
            (None, CgbSupport::None) => 0x144,
            (None, _) => 0x143,
        };
        let title: String = rom[0x134..title_end]
            .iter()
            .take_while(|&&b| b != 0)
            .map(|&b| {
                if b.is_ascii_graphic() || b == b' ' {
                    b as char
                } else {
                    '?'
                }
            })
            .collect();

        // Unknown size codes (including 0x52-0x54, which no known cartridge
        // uses) fall back to the file's size and no RAM.
        let rom_size = match rom[0x148] {
            c @ 0x00..=0x08 => (32 * 1024) << c,
            _ => rom.len().next_power_of_two().max(32 * 1024),
        };
        let ram_size = match rom[0x149] {
            0x00 => 0,
            0x01 => 2 * 1024,
            0x02 => 8 * 1024,
            0x03 => 32 * 1024,
            0x04 => 128 * 1024,
            0x05 => 64 * 1024,
            _ => 0,
        };
        let mut cartridge = CartridgeType::decode(rom[0x147])
            .unwrap_or_else(|| CartridgeType::guess(rom[0x147], ram_size > 0));
        cartridge.mapper = match cartridge.mapper {
            // The Japanese Pokémon Crystal: 64 KiB of RAM needs MBC30's
            // eight banks (and more than 2 MiB of ROM its 8-bit bank).
            Mapper::Mbc3 if ram_size > 32 * 1024 || rom_size > 2 * 1024 * 1024 => Mapper::Mbc30,
            // A 1 MiB multi-game cart repeats the Nintendo logo at the start
            // of each game, the second one in bank 0x10.
            Mapper::Mbc1 if rom.len() == 1 << 20 && rom[0x40104..0x40134] == NINTENDO_LOGO => {
                Mapper::Mbc1M
            }
            m => m,
        };

        let computed_hc = rom[0x134..=0x14C]
            .iter()
            .fold(0u8, |acc, &b| acc.wrapping_sub(b).wrapping_sub(1));
        let global_checksum = u16::from_be_bytes([rom[0x14E], rom[0x14F]]);
        let computed_gc = rom
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != 0x14E && *i != 0x14F)
            .fold(0u16, |acc, (_, &b)| acc.wrapping_add(b as u16));

        Ok(Header {
            title,
            game_code,
            cgb,
            sgb: rom[0x146] == 0x03,
            cartridge,
            rom_size,
            ram_size,
            destination: rom[0x14A],
            version: rom[0x14C],
            logo_ok: rom[0x104..0x134] == NINTENDO_LOGO,
            header_checksum_ok: computed_hc == rom[0x14D],
            global_checksum_ok: computed_gc == global_checksum,
        })
    }

    pub fn rom_banks(&self) -> usize {
        self.rom_size / ROM_BANK_SIZE
    }

    pub fn ram_banks(&self) -> usize {
        self.ram_size / RAM_BANK_SIZE
    }
}

/// Whether 4 header bytes are a game code: a product type (`A` or `B`
/// plain, `H` infrared, `K` tilt sensor, `V` rumble), two characters naming
/// the game, and a region letter.
fn is_game_code(c: &[u8]) -> bool {
    matches!(c[0], b'A' | b'B' | b'H' | b'K' | b'V')
        && c[1..]
            .iter()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        && c[3].is_ascii_uppercase()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) const LOGO: [u8; 48] = NINTENDO_LOGO;

    /// Build a minimal synthetic ROM with valid checksums.
    fn synthetic(cart: u8, rom_code: u8, ram_code: u8, cgb: u8) -> Vec<u8> {
        let mut rom = vec![0u8; (32 * 1024) << rom_code];
        rom[0x104..0x134].copy_from_slice(&NINTENDO_LOGO);
        rom[0x134..0x134 + 4].copy_from_slice(b"TEST");
        rom[0x143] = cgb;
        rom[0x146] = 0x03;
        rom[0x147] = cart;
        rom[0x148] = rom_code;
        rom[0x149] = ram_code;
        rom[0x14A] = 0x01;
        rom[0x14D] = rom[0x134..=0x14C]
            .iter()
            .fold(0u8, |a, &b| a.wrapping_sub(b).wrapping_sub(1));
        let gc = rom
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != 0x14E && *i != 0x14F)
            .fold(0u16, |a, (_, &b)| a.wrapping_add(b as u16));
        rom[0x14E..0x150].copy_from_slice(&gc.to_be_bytes());
        rom
    }

    #[test]
    fn game_code_ends_the_title() {
        let mut rom = synthetic(0x1B, 0x05, 0x03, 0xC0);
        rom[0x134..0x143].copy_from_slice(b"ZELDA NAYRUAZ8E");
        let h = Header::parse(&rom).unwrap();
        assert_eq!(h.title, "ZELDA NAYRU");
        assert_eq!(h.game_code.as_deref(), Some("AZ8E"));

        // A long title with no code: the bytes after it are not one.
        let mut rom = synthetic(0x1B, 0x05, 0x03, 0x80);
        rom[0x134..0x143].copy_from_slice(b"POKEMON YELLOW\0");
        let h = Header::parse(&rom).unwrap();
        assert_eq!(h.title, "POKEMON YELLOW");
        assert_eq!(h.game_code, None);
    }

    #[test]
    fn parses_mbc5_cgb_compatible() {
        let h = Header::parse(&synthetic(0x1B, 0x05, 0x03, 0x80)).unwrap();
        assert_eq!(h.title, "TEST");
        assert_eq!(h.cgb, CgbSupport::Compatible);
        assert!(h.sgb);
        assert_eq!(h.cartridge.mapper, Mapper::Mbc5);
        assert!(h.cartridge.ram && h.cartridge.battery);
        assert_eq!(h.rom_size, 1024 * 1024);
        assert_eq!(h.rom_banks(), 64);
        assert_eq!(h.ram_banks(), 4);
        assert!(h.logo_ok && h.header_checksum_ok && h.global_checksum_ok);
    }

    #[test]
    fn detects_bad_checksum() {
        let mut rom = synthetic(0x00, 0x00, 0x00, 0x00);
        rom[0x14D] ^= 0xFF;
        assert!(!Header::parse(&rom).unwrap().header_checksum_ok);
    }

    #[test]
    fn rejects_short_and_guesses_unknown() {
        assert_eq!(Header::parse(&[0; 16]), Err(HeaderError::TooSmall(16)));
        let mut rom = synthetic(0x00, 0x00, 0x03, 0x00);
        rom[0x147] = 0x42;
        rom[0x148] = 0x53;
        let h = Header::parse(&rom).unwrap();
        assert_eq!(h.cartridge.mapper, Mapper::Mbc5);
        assert!(h.cartridge.guessed && h.cartridge.battery);
        assert_eq!(h.rom_size, 32 * 1024);
    }

    #[test]
    fn detects_mbc30_and_multicarts() {
        let h = Header::parse(&synthetic(0x10, 0x06, 0x05, 0x80)).unwrap();
        assert_eq!(h.cartridge.mapper, Mapper::Mbc30);
        let h = Header::parse(&synthetic(0x10, 0x06, 0x03, 0x80)).unwrap();
        assert_eq!(h.cartridge.mapper, Mapper::Mbc3);

        let mut rom = synthetic(0x01, 0x05, 0x00, 0x00);
        assert_eq!(Header::parse(&rom).unwrap().cartridge.mapper, Mapper::Mbc1);
        rom[0x40104..0x40134].copy_from_slice(&NINTENDO_LOGO);
        assert_eq!(Header::parse(&rom).unwrap().cartridge.mapper, Mapper::Mbc1M);
    }
}
