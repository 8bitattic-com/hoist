//! The cartridge: its byte order, header, and boot chip (CIC).

use crate::machine::RDRAM_SIZE;

/// The three byte orders N64 images come in, by the first word of the
/// header (`80 37 12 40` in the console's own order).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Order {
    /// `.z64`: the console's order.
    Big,
    /// `.v64`: bytes swapped in pairs.
    Swapped,
    /// `.n64`: words byte-reversed.
    Little,
}

impl Order {
    pub fn of(rom: &[u8]) -> Option<Order> {
        match rom.get(..4)? {
            [0x80, 0x37, 0x12, 0x40] => Some(Order::Big),
            [0x37, 0x80, 0x40, 0x12] => Some(Order::Swapped),
            [0x40, 0x12, 0x37, 0x80] => Some(Order::Little),
            _ => None,
        }
    }
}

/// `rom` in the console's byte order (`.z64`), or `None` if it is no N64 image.
pub fn normalize(rom: &[u8]) -> Option<Vec<u8>> {
    let order = Order::of(rom)?;
    let mut out = rom.to_vec();
    match order {
        Order::Big => {}
        Order::Swapped => out
            .as_chunks_mut::<2>()
            .0
            .iter_mut()
            .for_each(|c| c.swap(0, 1)),
        Order::Little => out
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .for_each(|c| c.reverse()),
    }
    Some(out)
}

/// The boot chip, which decides the seed of the boot code's check and
/// where it loads the game. NTSC and PAL chips of a kind are the same here;
/// the console's region comes from the header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cic {
    /// 6101, 6102, 7101 and 7102.
    X102,
    /// 6103, 7103: the game loads 1 MiB lower than its header says.
    X103,
    /// 6105, 7105, which answers the PIF's challenge.
    X105,
    /// 6106, 7106: the game loads 2 MiB lower than its header says.
    X106,
}

impl Cic {
    pub const ALL: [Cic; 4] = [Cic::X102, Cic::X103, Cic::X105, Cic::X106];

    /// The seed the PIF gives the boot code.
    pub const fn seed(self) -> u32 {
        match self {
            Cic::X102 => 0x3F,
            Cic::X103 => 0x78,
            Cic::X105 => 0x91,
            Cic::X106 => 0x85,
        }
    }

    /// The word the cart's boot code fills DMEM and IMEM with before it
    /// starts the game, and IMEM's first word. Banjo-Kazooie checks them.
    pub const fn sp_memory(self) -> (u32, u32) {
        match self {
            Cic::X102 | Cic::X106 => (0, 0),
            Cic::X103 => (0xFFFF_FFFF, 6103),
            Cic::X105 => (0xA400_2000, 0xA400_2000),
        }
    }

    /// The part of the cart's boot code (as offsets in the ROM) that copies
    /// itself to the bottom of RDRAM to run from there, and where to. It is
    /// still there when the game starts: Banjo-Kazooie reads a word of it,
    /// and draws with the wrong depth planes without. 6106's is encrypted,
    /// and isn't left here.
    pub const fn boot_code_in_ram(self) -> Option<(std::ops::Range<usize>, usize)> {
        match self {
            Cic::X102 => Some((0x4C0..0x774, 0)),
            Cic::X103 => Some((0x4C0..0x768, 0)),
            Cic::X105 => Some((0x554..0x888, 4)),
            Cic::X106 => None,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Cic::X102 => "6102",
            Cic::X103 => "6103",
            Cic::X105 => "6105",
            Cic::X106 => "6106",
        }
    }

    /// The boot code's check of the game's first MiB (from 0x1000), as the
    /// header holds it at 0x10.
    pub fn check(self, rom: &[u8]) -> u64 {
        let word = |o: usize| {
            let b = |i: usize| rom.get(o + i).copied().unwrap_or(0);
            u32::from_be_bytes([b(0), b(1), b(2), b(3)])
        };
        let magic: u32 = match self {
            Cic::X103 | Cic::X106 => 0x6C07_8965,
            _ => 0x5D58_8B65,
        };
        let seed = self.seed().wrapping_mul(magic).wrapping_add(1);
        let (mut t1, mut t2, mut t3, mut t4, mut t5, mut t6) = (seed, seed, seed, seed, seed, seed);
        for i in (0x1000..0x10_1000).step_by(4) {
            let d = word(i);
            if t6.wrapping_add(d) < t6 {
                t4 = t4.wrapping_add(1);
            }
            t6 = t6.wrapping_add(d);
            t3 ^= d;
            let r = d.rotate_left(d & 31);
            t5 = t5.wrapping_add(r);
            if t2 > d {
                t2 ^= r;
            } else {
                t2 ^= t6 ^ d;
            }
            t1 = t1.wrapping_add(match self {
                Cic::X105 => word(0x750 + (i & 0xFF)) ^ d,
                _ => t5 ^ d,
            });
        }
        let (hi, lo) = match self {
            Cic::X103 => ((t6 ^ t4).wrapping_add(t3), (t5 ^ t2).wrapping_add(t1)),
            Cic::X106 => (
                t6.wrapping_mul(t4).wrapping_add(t3),
                t5.wrapping_mul(t2).wrapping_add(t1),
            ),
            _ => (t6 ^ t4 ^ t3, t5 ^ t2 ^ t1),
        };
        (hi as u64) << 32 | lo as u64
    }

    /// The chip whose check matches the header's, or none (homebrew with
    /// no valid check, say).
    pub fn detect(rom: &[u8]) -> Option<Cic> {
        let want = u64::from_be_bytes(rom.get(0x10..0x18)?.try_into().ok()?);
        Cic::ALL.into_iter().find(|c| c.check(rom) == want)
    }

    /// How much lower than the header's address the game is loaded.
    pub const fn load_offset(self) -> u32 {
        match self {
            Cic::X103 => 0x10_0000,
            Cic::X106 => 0x20_0000,
            _ => 0,
        }
    }
}

/// The console's video standard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Region {
    Ntsc,
    Pal,
}

/// What the header says, from an image in the console's byte order.
#[derive(Debug, Clone)]
pub struct Header {
    /// The first word: the PI's timing for the cart.
    pub pi_config: u32,
    pub entry: u32,
    pub title: String,
    /// The four-character game code, such as `NSME`.
    pub code: String,
    pub version: u8,
}

impl Header {
    pub fn parse(rom: &[u8]) -> Option<Header> {
        let h = rom.get(..0x40)?;
        let w = |o: usize| u32::from_be_bytes(h[o..o + 4].try_into().unwrap_or_default());
        let text = |r: std::ops::Range<usize>| -> String {
            h[r].iter()
                .map(|&b| {
                    if (0x20..0x7F).contains(&b) {
                        b as char
                    } else {
                        ' '
                    }
                })
                .collect::<String>()
                .trim()
                .to_string()
        };
        Some(Header {
            pi_config: w(0),
            entry: w(8),
            title: text(0x20..0x34),
            code: text(0x3B..0x3F),
            version: h[0x3F],
        })
    }

    /// Where `cic` has the game loaded and started: the entry address, less
    /// what the chip takes off. An error if that is outside RDRAM.
    pub fn start(&self, cic: Cic) -> Result<u32, String> {
        let start = self.entry.wrapping_sub(cic.load_offset());
        if (start & 0x1FFF_FFFF) as usize >= RDRAM_SIZE {
            return Err(format!(
                "the header starts the game at {start:#010x}, outside the console's memory"
            ));
        }
        Ok(start)
    }

    /// The region the destination code (the code's last letter) is sold in.
    pub fn region(&self) -> Region {
        match self.code.as_bytes().get(3) {
            // Germany, France, the Netherlands, Italy, Gateway 64 (PAL),
            // Europe, Spain, Australia, Scandinavia.
            Some(
                b'D' | b'F' | b'H' | b'I' | b'L' | b'P' | b'S' | b'U' | b'W' | b'X' | b'Y' | b'Z',
            ) => Region::Pal,
            _ => Region::Ntsc,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image() -> Vec<u8> {
        let mut rom = vec![0u8; 0x10_1000];
        rom[..4].copy_from_slice(&[0x80, 0x37, 0x12, 0x40]);
        rom[8..12].copy_from_slice(&0x8000_0400u32.to_be_bytes());
        rom[0x20..0x25].copy_from_slice(b"HOIST");
        rom[0x3B..0x3F].copy_from_slice(b"NHOP");
        for (i, b) in rom[0x1000..].iter_mut().enumerate() {
            *b = (i * 7 + i / 251) as u8;
        }
        rom
    }

    #[test]
    fn byte_orders() {
        let z = image();
        let v: Vec<u8> = z.chunks(2).flat_map(|c| [c[1], c[0]]).collect();
        let n: Vec<u8> = z.chunks(4).flat_map(|c| [c[3], c[2], c[1], c[0]]).collect();
        assert_eq!(normalize(&v).unwrap(), z);
        assert_eq!(normalize(&n).unwrap(), z);
        assert_eq!(normalize(&z).unwrap(), z);
        assert!(normalize(&[1, 2, 3, 4]).is_none());
    }

    #[test]
    fn header_and_chip() {
        let mut rom = image();
        let h = Header::parse(&rom).unwrap();
        assert_eq!((h.title.as_str(), h.code.as_str()), ("HOIST", "NHOP"));
        assert_eq!(h.region(), Region::Pal);
        assert_eq!(Cic::detect(&rom), None);
        for cic in Cic::ALL {
            let c = cic.check(&rom);
            rom[0x10..0x18].copy_from_slice(&c.to_be_bytes());
            assert_eq!(Cic::detect(&rom), Some(cic));
        }
    }

    #[test]
    fn a_start_outside_memory_is_refused() {
        let boot = |cic: Cic, entry: u32| {
            let mut rom = image();
            rom[8..12].copy_from_slice(&entry.to_be_bytes());
            let check = cic.check(&rom);
            rom[0x10..0x18].copy_from_slice(&check.to_be_bytes());
            crate::machine::Machine::new(rom.leak()).map(|m| m.entry)
        };
        assert_eq!(boot(Cic::X102, 0x8000_0400), Ok(0x8000_0400));
        assert_eq!(boot(Cic::X102, 0x807F_FFFC), Ok(0x807F_FFFC));
        assert_eq!(boot(Cic::X103, 0x8010_0400), Ok(0x8000_0400));
        assert_eq!(boot(Cic::X106, 0x80A0_0000 - 4), Ok(0x807F_FFFC));
        for (cic, entry) in [
            (Cic::X102, 0x8080_0000),
            (Cic::X102, 0xB000_1000),
            (Cic::X102, u32::MAX),
            // The chip takes off more than there is.
            (Cic::X103, 0x8000_0400),
            (Cic::X106, 0x80A0_0000),
        ] {
            assert!(boot(cic, entry).is_err(), "{entry:X}h");
        }
    }

    #[test]
    fn boot_fills_the_rsps_memory() {
        for (cic, dmem, imem) in [
            (Cic::X102, 0, 0),
            (Cic::X103, 0xFFFF_FFFF, 0x17D7),
            (Cic::X105, 0xA400_2000, 0xA400_2000),
        ] {
            let mut rom = image();
            rom[8..12].copy_from_slice(&0x8030_0000u32.to_be_bytes());
            let check = cic.check(&rom);
            rom[0x10..0x18].copy_from_slice(&check.to_be_bytes());
            let mut m = crate::machine::Machine::new(rom.leak()).unwrap();
            let mut word = |a| hoist_interp::Bus::read(&mut m, a, hoist_ir::Size::Word);
            assert_eq!([word(0xA400_0000), word(0xA400_1000)], [dmem, imem]);
            assert_eq!([word(0xA400_0FFC), word(0xA400_1FFC)], [dmem, dmem]);
        }
    }
}
