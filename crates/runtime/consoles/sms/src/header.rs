//! What a ROM says about itself: which machine it is for, where it was sold
//! and how its cartridge switches banks.
//!
//! Sega's header is 16 bytes, `TMR SEGA` first, at `7FF0` (or, in small ROMs,
//! `3FF0` or `1FF0`). Only machines sold outside Japan checked it, so some
//! Japanese games have none. Codemasters put a header of their own at `7FE0`.
//! Neither names the game, but homebrew's SDSC header does. What no header says
//! comes from lists of the games it matters to, by the ROM's CRC-32.

use hoist_ir::{Exit, Isa, JumpKind};
use hoist_isa_z80::{IM, SP, Z80};

/// Which machine a game is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Model {
    MasterSystem,
    GameGear,
}

/// Where the machine was sold, as games can tell from its ports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Region {
    Japan,
    /// Everywhere else.
    Export,
}

/// The television standard: how many lines a frame has, and the clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Standard {
    /// 262 lines, about 60 frames a second.
    Ntsc,
    /// 313 lines, about 50 frames a second.
    Pal,
}

/// How a cartridge switches banks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mapper {
    /// No bank to switch: up to 48 KiB, mapped straight.
    None,
    /// Sega's: registers at `FFFC` to `FFFF`.
    Sega,
    /// Codemasters': registers at `0000`, `4000` and `8000`.
    Codemasters,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    pub model: Model,
    pub region: Region,
    pub standard: Standard,
    pub mapper: Mapper,
    /// Sega's header, if the ROM has one.
    pub sega: Option<SegaHeader>,
    /// The name in an SDSC header.
    pub title: Option<String>,
}

/// Sega's header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegaHeader {
    /// Where it is in the ROM.
    pub at: usize,
    pub product_code: u32,
    pub version: u8,
    pub region: u8,
    /// The size the checksum covers, if the header gives one that was used.
    pub size: Option<usize>,
    /// Whether the checksum matches. No Game Gear checks it, and many of its
    /// games have it wrong.
    pub checksum_ok: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeaderError {
    /// Bytes in a ROM no cartridge has: none, or over 4 MiB.
    Size(usize),
    /// 512 bytes a copier added before the ROM.
    CopierHeader,
}

impl std::fmt::Display for HeaderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HeaderError::Size(n) => write!(f, "no cartridge has a ROM of {n} bytes"),
            HeaderError::CopierHeader => {
                write!(f, "the ROM starts with a copier's 512 bytes: remove them")
            }
        }
    }
}

/// Size of a ROM bank.
pub const BANK: usize = 0x4000;

const MARK: &[u8] = b"TMR SEGA";

/// Games that need a PAL console's longer frame, and whose header doesn't say
/// so: the ones other emulators and lists agree on.
const PAL: &[u32] = &[
    0x7242_0F38, // The Addams Family
    0x2D48_C1D3, // Back to the Future Part III
    0x1CBB_7BF1, // Battlemaniacs (Brazil)
    0x1B10_A951, // Bram Stoker's Dracula
    0xC0E2_5D62, // California Games II
    0x45C5_0294, // California Games II (Brazil, Korea)
    0xC9DB_F936, // Home Alone
    0x332A_847D, // NBA Jam (prototype)
    0xA109_A6FE, // Power Strike II
    0x0047_B615, // Predator 2
    0xF42E_145C, // Quest for the Shaven Yak (Brazil)
    0x9F95_1756, // RoboCop 3
    0xF817_6918, // Sensible Soccer
    0x1575_581D, // Shadow of the Beast
    0x96B3_F29E, // Sonic Blast (Brazil)
    0x5B3B_922C, // Sonic the Hedgehog 2
    0xD6F2_BFCA, // Sonic the Hedgehog 2, version 1
    0xCA1D_3752, // Space Harrier (Europe)
    0x85CF_C9C9, // Taito Chase H.Q.
];

/// Codemasters' Game Gear cartridges that put it in the Master System's mode.
/// Its screen is still 60 Hz.
const GAME_GEAR_AS_MASTER_SYSTEM: &[u32] = &[
    0xAA14_0C9C, // The Excellent Dizzy Collection
    0xC888_222B, // Fantastic Dizzy
];

impl Header {
    pub fn parse(rom: &[u8]) -> Result<Header, HeaderError> {
        if rom.is_empty() || rom.len() > 4 << 20 {
            return Err(HeaderError::Size(rom.len()));
        }
        if rom.len() % 0x2000 == 0x200 {
            return Err(HeaderError::CopierHeader);
        }
        Ok(Header::of(rom, crc32(rom)))
    }

    /// The header of the ROM whose CRC-32 is `crc`.
    fn of(rom: &[u8], crc: u32) -> Header {
        let sega = SegaHeader::find(rom);
        let codemasters = is_codemasters(rom);
        let (model, region) = match sega.as_ref().map(|h| h.region) {
            Some(3) => (Model::MasterSystem, Region::Japan),
            Some(5) => (Model::GameGear, Region::Japan),
            Some(6 | 7) => (Model::GameGear, Region::Export),
            Some(_) => (Model::MasterSystem, Region::Export),
            // Export machines refuse a game without a header. A Game Gear
            // plays it, but its Japanese games are what has none.
            None if reads_start(rom) => (Model::GameGear, Region::Japan),
            None => (Model::MasterSystem, Region::Japan),
        };
        let as_master_system = GAME_GEAR_AS_MASTER_SYSTEM.contains(&crc);
        let model = if as_master_system {
            Model::MasterSystem
        } else {
            model
        };
        // Codemasters sold its Master System games in Europe only and wrote
        // them for PAL. Every Game Gear has the same 60 Hz screen.
        let codemasters_pal = codemasters && model == Model::MasterSystem && !as_master_system;
        Header {
            model,
            region,
            standard: if codemasters_pal || PAL.contains(&crc) {
                Standard::Pal
            } else {
                Standard::Ntsc
            },
            mapper: if codemasters {
                Mapper::Codemasters
            } else if rom.len() > 3 * BANK {
                Mapper::Sega
            } else {
                Mapper::None
            },
            sega,
            title: sdsc_title(rom),
        }
    }
}

impl SegaHeader {
    fn find(rom: &[u8]) -> Option<SegaHeader> {
        let at = [0x7FF0, 0x3FF0, 0x1FF0]
            .into_iter()
            .find(|&at| rom.get(at..at + 8) == Some(MARK))?;
        let h = rom.get(at..at + 16)?;
        let bcd = |b: u8| (b >> 4) as u32 * 10 + (b & 0xF) as u32;
        let size = match h[15] & 0xF {
            0xA => Some(0x2000),
            0xB => Some(0x4000),
            0xC => Some(0x8000),
            0xD => Some(0xC000),
            0xE => Some(0x1_0000),
            0xF => Some(0x2_0000),
            0x0 => Some(0x4_0000),
            0x1 => Some(0x8_0000),
            0x2 => Some(0x10_0000),
            _ => None,
        };
        let checksum = u16::from_le_bytes([h[10], h[11]]);
        // Of the bytes up to the header, and those after its 32 KiB.
        let sum = size.filter(|&n| n <= rom.len()).map(|n| {
            let before = &rom[..at.min(n)];
            let after = rom.get(0x8000..n).unwrap_or(&[]);
            let add = |s: u16, b: &u8| s.wrapping_add(*b as u16);
            after.iter().fold(before.iter().fold(0, add), add)
        });
        Some(SegaHeader {
            at,
            product_code: (h[14] >> 4) as u32 * 10_000 + bcd(h[13]) * 100 + bcd(h[12]),
            version: h[14] & 0xF,
            region: h[15] >> 4,
            size,
            checksum_ok: sum == Some(checksum),
        })
    }
}

/// The CRC-32 that lists of games know a ROM by.
fn crc32(rom: &[u8]) -> u32 {
    const TABLE: [u32; 256] = {
        let mut table = [0; 256];
        let mut i = 0;
        while i < 256 {
            let mut c = i as u32;
            let mut bit = 0;
            while bit < 8 {
                c = c >> 1 ^ if c & 1 != 0 { 0xEDB8_8320 } else { 0 };
                bit += 1;
            }
            table[i] = c;
            i += 1;
        }
        table
    };
    !rom.iter()
        .fold(!0, |c, &b| TABLE[(c as u8 ^ b) as usize] ^ c >> 8)
}

/// Codemasters' header: how many banks the ROM has, then the date and time it
/// was made, a checksum, and the checksum taken from 0.
fn is_codemasters(rom: &[u8]) -> bool {
    let Some(h) = rom.get(0x7FE0..0x7FF0) else {
        return false;
    };
    let sum = u16::from_le_bytes([h[6], h[7]]);
    let complement = u16::from_le_bytes([h[8], h[9]]);
    sum != 0 && sum.wrapping_add(complement) == 0 && h[0] as usize * BANK == rom.len()
}

/// The name in the SDSC header homebrew has.
fn sdsc_title(rom: &[u8]) -> Option<String> {
    let h = rom.get(0x7FE0..0x7FF0)?;
    if &h[..4] != b"SDSC" {
        return None;
    }
    let at = u16::from_le_bytes([h[10], h[11]]) as usize;
    let text = rom.get(at..)?;
    let end = text.iter().position(|&b| b == 0)?;
    let title = String::from_utf8_lossy(&text[..end.min(64)]);
    Some(title.trim().to_string()).filter(|t| !t.is_empty())
}

/// Whether the ROM's code reads the Game Gear's Start button: `in a,($00)`,
/// then a test of bit 7.
fn reads_start(rom: &[u8]) -> bool {
    rom.windows(4).any(|w| {
        w[..2] == [0xDB, 0x00]
            && matches!(
                w[2..],
                [0xE6, 0x80] // and $80
                    | [0xCB, 0x7F] // bit 7,a
                    | [0x07 | 0x17 | 0x87, 0x30 | 0x38 | 0xD0 | 0xD2 | 0xD8 | 0xDA] // carry
                    | [0xB7 | 0xA7, 0xF0 | 0xF2 | 0xF8 | 0xFA] // sign
            )
    })
}

/// Whether the image is a ROM for either machine: it has Sega's header, or
/// starts as their games do.
pub fn detect(rom: &[u8]) -> bool {
    // Other consoles' marks: the Mega Drive's name, and Nintendo's logos.
    let others = rom.get(0x100..0x104) == Some(b"SEGA")
        || rom.get(0x101..0x105) == Some(b"SEGA")
        || rom.get(0x104..0x108) == Some(&[0xCE, 0xED, 0x66, 0x66])
        || rom.get(0x04..0x08) == Some(&[0x24, 0xFF, 0xAE, 0x51]);
    !others && (SegaHeader::find(rom).is_some() || is_codemasters(rom) || boots(rom))
}

/// Whether the code at the ROM's start sets the CPU up as only these
/// machines' games do: interrupt mode 1, and a stack in their RAM, before the
/// first call.
fn boots(rom: &[u8]) -> bool {
    if rom.len() < 0x2000 || rom.len() > 1 << 20 || !rom.len().is_multiple_of(0x400) {
        return false;
    }
    let (mut mode, mut stack) = (false, false);
    let mut pc = 0;
    for _ in 0..64 {
        let byte = |a: u32| rom.get(a as usize).copied().unwrap_or(0xFF);
        let inst = Z80.lift(pc, &mut |a| byte(a));
        let sets = |reg| {
            let set =
                |op: &hoist_ir::Op| matches!(op, hoist_ir::Op::Set { reg: r, .. } if *r == reg);
            inst.ops.iter().any(set)
        };
        mode |= sets(IM) && inst.asm == "im 1";
        stack |= sets(SP) && byte(pc) == 0x31 && (0xC0..=0xDF).contains(&byte(pc + 2));
        if mode && stack {
            return true;
        }
        pc = match inst.exit {
            Exit::Jump {
                kind: JumpKind::Jump,
                ..
            } => match byte(pc) {
                0xC3 => u16::from_le_bytes([byte(pc + 1), byte(pc + 2)]) as u32,
                0x18 => (pc + 2).wrapping_add(byte(pc + 1) as i8 as i32 as u32) & 0xFFFF,
                _ => return false,
            },
            Exit::Jump { .. } | Exit::Halt | Exit::Stop | Exit::Illegal => return false,
            Exit::Next | Exit::Branch { .. } => inst.next_addr(),
        };
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A ROM of `banks` banks with Sega's header for `region`.
    fn rom(banks: usize, region: u8) -> Vec<u8> {
        let mut rom = vec![0; banks * BANK];
        rom[0x7FF0..0x7FF8].copy_from_slice(MARK);
        rom[0x7FFC..0x8000].copy_from_slice(&[0x67, 0x50, 0x21, region << 4 | 0xC]);
        rom
    }

    fn codemasters(rom: &mut [u8]) {
        rom[0x7FE0] = (rom.len() / BANK) as u8;
        rom[0x7FE6..0x7FEA].copy_from_slice(&[0xC5, 0x1B, 0x3B, 0xE4]);
    }

    #[test]
    fn the_region_tells_the_machine() {
        for (region, model, sold) in [
            (3, Model::MasterSystem, Region::Japan),
            (4, Model::MasterSystem, Region::Export),
            (5, Model::GameGear, Region::Japan),
            (6, Model::GameGear, Region::Export),
            (7, Model::GameGear, Region::Export),
        ] {
            let h = Header::parse(&rom(2, region)).unwrap();
            assert_eq!((h.model, h.region), (model, sold));
            let sega = h.sega.unwrap();
            assert_eq!((sega.product_code, sega.version), (25067, 1));
        }
    }

    #[test]
    fn codemasters_master_system_games_are_pal() {
        let mut sms = rom(16, 4);
        assert_eq!(Header::parse(&sms).unwrap().mapper, Mapper::Sega);
        codemasters(&mut sms);
        let h = Header::parse(&sms).unwrap();
        assert_eq!((h.mapper, h.standard), (Mapper::Codemasters, Standard::Pal));
        let mut gg = rom(16, 6);
        codemasters(&mut gg);
        let h = Header::parse(&gg).unwrap();
        assert_eq!(
            (h.mapper, h.standard),
            (Mapper::Codemasters, Standard::Ntsc)
        );
    }

    #[test]
    fn listed_games_run_at_their_speed() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        let sega = rom(16, 4);
        assert_eq!(Header::parse(&sega).unwrap().standard, Standard::Ntsc);
        assert_eq!(Header::of(&sega, PAL[0]).standard, Standard::Pal);
        // A Game Gear in the Master System's mode, whichever its header names.
        for region in [4, 6] {
            let mut gg = rom(16, region);
            codemasters(&mut gg);
            let h = Header::of(&gg, GAME_GEAR_AS_MASTER_SYSTEM[0]);
            assert_eq!(
                (h.model, h.mapper, h.standard),
                (Model::MasterSystem, Mapper::Codemasters, Standard::Ntsc)
            );
        }
    }

    #[test]
    fn the_checksum_leaves_the_header_out() {
        let mut rom = rom(2, 4);
        rom[5] = 7;
        rom[0x7FEF] = 8;
        rom[0x7FFA] = 15;
        assert!(Header::parse(&rom).unwrap().sega.unwrap().checksum_ok);
    }

    #[test]
    fn games_without_a_header_are_known_by_how_they_start() {
        let mut rom = vec![0xFF; 0x8000];
        assert!(!detect(&rom));
        // di ; im 1 ; jp $0100, then ld sp,$dff0
        rom[..6].copy_from_slice(&[0xF3, 0xED, 0x56, 0xC3, 0x00, 0x01]);
        rom[0x100..0x103].copy_from_slice(&[0x31, 0xF0, 0xDF]);
        assert!(detect(&rom));
        let h = Header::parse(&rom).unwrap();
        assert_eq!((h.model, h.region), (Model::MasterSystem, Region::Japan));
        // One that reads the Start button is for the Game Gear.
        rom[0x200..0x204].copy_from_slice(&[0xDB, 0x00, 0xCB, 0x7F]);
        assert_eq!(Header::parse(&rom).unwrap().model, Model::GameGear);
        // A stack outside these machines' RAM is another's.
        rom[0x102] = 0x74;
        assert!(!detect(&rom));
    }

    #[test]
    fn other_consoles_roms_are_left_alone() {
        let mut md = rom(2, 4);
        assert!(detect(&md));
        md[0x100..0x104].copy_from_slice(b"SEGA");
        assert!(!detect(&md));
        assert!(!detect(&[0; 0x8000]));
        assert!(!detect(&[0; 64]));
    }

    #[test]
    fn a_copiers_header_is_refused() {
        assert_eq!(Header::parse(&[0; 0x8200]), Err(HeaderError::CopierHeader));
        assert_eq!(Header::parse(&[]), Err(HeaderError::Size(0)));
    }
}
