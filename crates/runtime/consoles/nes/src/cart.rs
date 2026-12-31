//! iNES cartridges: the header, PRG and CHR memory, and the mapper.

use crate::apu::{Expansion, Mmc5Sound};
use crate::mmc5::{Mmc5, Prg, TileFetch};
use crate::namco::{Namco163, Namco163Sound};
use crate::region::Region;
use crate::sunsoft::{Fme7, Sunsoft5b};
use crate::vrc::{Vrc4, Vrc6, Vrc6Sound};
use hoist_util::crc32::crc32;
use std::ops::Range;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mirroring {
    Horizontal,
    Vertical,
    SingleLow,
    SingleHigh,
    FourScreen,
}

impl Mirroring {
    fn horizontal_if(yes: bool) -> Self {
        if yes {
            Mirroring::Horizontal
        } else {
            Mirroring::Vertical
        }
    }

    /// As most boards number them.
    pub(crate) fn numbered(n: u8) -> Self {
        match n & 3 {
            0 => Mirroring::Vertical,
            1 => Mirroring::Horizontal,
            2 => Mirroring::SingleLow,
            _ => Mirroring::SingleHigh,
        }
    }

    fn single(high: bool) -> Self {
        if high {
            Mirroring::SingleHigh
        } else {
            Mirroring::SingleLow
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Header {
    pub mapper: u16,
    /// Which of a mapper's boards it is, if a NES 2.0 header says: 0 if not.
    pub submapper: u8,
    pub prg_size: usize,
    pub chr_size: usize,
    pub mirroring: Mirroring,
    pub battery: bool,
    pub trainer: bool,
    pub nes2: bool,
    /// Bytes of RAM on the board, where the header says: NES 2.0's do.
    pub ram_size: Option<usize>,
    pub region: Region,
}

#[derive(Debug, PartialEq, Eq)]
pub enum CartError {
    NotINes,
    Truncated,
    UnsupportedMapper(u16),
}

impl std::fmt::Display for CartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CartError::NotINes => f.write_str("not an iNES ROM"),
            CartError::Truncated => f.write_str("ROM is shorter than its header says"),
            CartError::UnsupportedMapper(m) => write!(f, "mapper {m} is not supported yet"),
        }
    }
}

impl std::error::Error for CartError {}

impl Header {
    /// Where PRG ROM starts in the file: after the header and any trainer.
    pub fn prg_offset(&self) -> usize {
        16 + if self.trainer { 512 } else { 0 }
    }
    pub fn parse(rom: &[u8]) -> Result<Header, CartError> {
        if rom.len() < 16 || &rom[0..4] != b"NES\x1A" {
            return Err(CartError::NotINes);
        }
        let nes2 = rom[7] & 0x0C == 0x08;
        let mut mapper = (rom[6] >> 4) as u16 | (rom[7] & 0xF0) as u16;
        let (mut prg, mut chr) = (rom[4] as usize, rom[5] as usize);
        if nes2 {
            mapper |= ((rom[8] & 0x0F) as u16) << 8;
            prg |= ((rom[9] & 0x0F) as usize) << 8;
            chr |= ((rom[9] >> 4) as usize) << 8;
        } else if rom[12..16].iter().any(|&b| b != 0) {
            // Old dumps with junk ("DiskDude!") in bytes 7-15: the upper nibble is garbage.
            mapper &= 0x0F;
        }
        // An iNES header's byte 9 can say it too. Few dumps' do, so the build
        // writes there what the file's name says.
        let pal = match nes2 {
            true => rom[12] & 3 == 1,
            false => rom[9] & 1 != 0 && rom[12..16] == [0; 4],
        };
        let mirroring = if rom[6] & 8 != 0 {
            Mirroring::FourScreen
        } else {
            Mirroring::horizontal_if(rom[6] & 1 == 0)
        };
        Ok(Header {
            mapper,
            submapper: if nes2 { rom[8] >> 4 } else { 0 },
            prg_size: prg * 0x4000,
            chr_size: chr * 0x2000,
            mirroring,
            battery: rom[6] & 2 != 0,
            trainer: rom[6] & 4 != 0,
            nes2,
            // The RAM a battery keeps, and the rest.
            ram_size: nes2.then(|| {
                let size = |shift: u8| if shift == 0 { 0 } else { 64 << shift };
                size(rom[10] >> 4) + size(rom[10] & 0xF)
            }),
            region: if pal { Region::Pal } else { Region::Ntsc },
        })
    }
}

/// The RAM of the MMC1 boards with more than 8 KiB, by the CRC-32 of the ROM
/// without its header: an iNES header doesn't say, and all of them saved in
/// it. From NesCartDB, by way of MAME's and Mesen's lists.
const MMC1_RAM: &[(u32, usize)] = &[
    (0x2225_C20F, 0x4000), // Genghis Khan
    (0x2B11_E0B0, 0x4000), // Nobunaga no Yabou: Zenkokuban (revision A)
    (0x3F7A_D415, 0x4000), // Nobunaga no Yabou: Zenkokuban
    (0x4642_DDA6, 0x4000), // Nobunaga's Ambition
    (0x6377_CB75, 0x4000), // A Ressha de Ikou
    (0xABBF_7217, 0x4000), // Sangokushi
    (0xCCF3_5C02, 0x4000), // Sangokushi (revision A)
    (0xC618_2024, 0x4000), // Romance of the Three Kingdoms
    (0xFB69_743A, 0x4000), // Aoki Ookami to Shiroki Mejika: Genghis Khan
    (0xB874_7ABF, 0x8000), // Best Play Pro Yakyuu Special
    (0xC3DE_7C69, 0x8000), // Best Play Pro Yakyuu Special (revision A)
    (0xC955_6B36, 0x8000), // Final Fantasy I, II
    (0xD1E5_0064, 0x8000), // Dezaemon
];

/// The RAM of the MMC1 board of the ROM with the CRC-32 `crc`.
fn mmc1_ram(crc: u32) -> usize {
    let listed = MMC1_RAM.iter().find(|(c, _)| *c == crc);
    listed.map_or(0x2000, |(_, size)| *size)
}

/// The size an MMC1 board's RAM comes in that has `size` bytes.
fn mmc1_ram_for(size: usize) -> usize {
    size.next_power_of_two().clamp(0x2000, 0x8000)
}

/// The boards whose one register is written anywhere from $8000 on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Latch {
    /// Mapper 2: a 16 KiB bank at $8000, the last one fixed.
    Uxrom,
    /// Mapper 3: an 8 KiB pattern bank.
    Cnrom,
    /// Mapper 7: a 32 KiB bank, and which nametable is everywhere.
    Axrom,
    /// Mapper 11: a 32 KiB bank and an 8 KiB pattern bank.
    ColorDreams,
    /// Mapper 66: the same, the other way round.
    Gxrom,
    /// Mapper 71 (Camerica): as UxROM, written from $C000 on. Fire Hawk's
    /// board also has a register for which nametable is everywhere.
    Camerica,
}

/// Mapper state. Only the cartridge types in use are listed.
enum Mapper {
    /// Mapper 0: no banking.
    Nrom,
    Latch {
        board: Latch,
        value: u8,
        /// The ROM answers a write too: what is written is ANDed with the
        /// byte that is there.
        conflicts: bool,
    },
    /// Mapper 1 (Nintendo MMC1): a serial shift register feeds four registers.
    Mmc1 {
        shift: u8,
        count: u8,
        control: u8,
        chr0: u8,
        chr1: u8,
        prg: u8,
        /// CPU cycle of the last write: the MMC1 ignores a write on the cycle
        /// right after another (the second write of a read-modify-write).
        last_write: u64,
    },
    /// Mappers 9 and 10 (Nintendo MMC2 and MMC4): two 4 KiB pattern banks for
    /// each table. Which one is there depends on which of tiles $FD and $FE
    /// the picture chip last fetched from that table.
    Mmc2 {
        mmc4: bool,
        prg: u8,
        /// For each table, its bank after tile $FD, and after $FE.
        chr: [[u8; 2]; 2],
        /// For each table, whether tile $FE came last.
        latch: [bool; 2],
    },
    /// Mapper 4 (Nintendo MMC3): eight bank registers and a scanline counter.
    Mmc3 {
        select: u8,
        regs: [u8; 8],
        ram_enabled: bool,
        ram_writable: bool,
        irq_latch: u8,
        irq_counter: u8,
        irq_reload: bool,
        irq_enabled: bool,
    },
    /// Mapper 5 (Nintendo MMC5).
    Mmc5(Box<Mmc5>),
    Other(Box<dyn Board>),
}

/// A board with 8 KiB banks of PRG ROM at $8000, $A000 and $C000, the last
/// one at $E000, and an interrupt that counts CPU cycles or nothing.
pub trait Board {
    /// CPU write from $8000 on, on CPU cycle `cycle`.
    fn write(&mut self, addr: u16, v: u8, cycle: u64);

    /// CPU write at $4020-$5FFF.
    fn write_low(&mut self, _addr: u16, _v: u8, _cycle: u64) {}

    /// CPU read at $4020-$5FFF. `None` is open bus.
    fn read_low(&self, _addr: u16, _cycle: u64) -> Option<u8> {
        None
    }

    /// Whether the RAM at `addr` can be written, if it is there.
    fn ram_writable(&self, _addr: u16) -> bool {
        true
    }

    /// The banks it switches, `last` being the last there is.
    fn prg(&self, last: usize) -> [usize; 3];

    /// The first window it never switches, as [`Cartridge::fixed_bank`]
    /// numbers them.
    fn fixed_from(&self) -> usize {
        7
    }

    /// The same, but as games use the board.
    fn usually_fixed_from(&self) -> usize {
        self.fixed_from()
    }

    /// Whether $8000 and $A000 switch as one 16 KiB bank.
    fn first_is_pair(&self) -> bool {
        false
    }

    /// What is at $6000.
    fn low(&self) -> Low {
        Low::Ram(0)
    }

    /// Whether that can be ROM.
    fn low_can_be_rom(&self) -> bool {
        false
    }

    fn pictures(&self) -> Pictures;

    /// When it raised its IRQ (CPU cycle), until acknowledged, or will if
    /// nothing is written until then.
    fn irq_at(&self) -> Option<u64>;
}

/// What a board has the picture chip see.
pub enum Pictures {
    /// 1 KiB banks of patterns, and the console's nametables.
    Banks([usize; 8], Mirroring),
    /// 1 KiB banks for the patterns, then for the four nametables, of either
    /// kind of memory.
    Pages([Page; 12]),
}

/// A 1 KiB bank of memory the picture chip can see.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    /// The cartridge's.
    Chr(usize),
    /// One of the console's two.
    Console(usize),
}

/// What a board has at $6000, by 8 KiB bank.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Low {
    Ram(usize),
    Rom(usize),
    Nothing,
}

impl Mapper {
    fn latch(mapper: u16, submapper: u8) -> Mapper {
        // A header may say whether the ROM answers. Without that, a CNROM's
        // does, as some games need, and a GxROM's always does. The rest have
        // games on boards of either kind, which write the byte that is there.
        let (board, conflicts) = match mapper {
            2 => (Latch::Uxrom, submapper == 2),
            3 => (Latch::Cnrom, submapper != 1),
            7 => (Latch::Axrom, submapper == 2),
            11 => (Latch::ColorDreams, submapper == 2),
            66 => (Latch::Gxrom, true),
            _ => (Latch::Camerica, false),
        };
        Mapper::Latch {
            board,
            value: 0,
            conflicts,
        }
    }
}

pub struct Cartridge {
    pub header: Header,
    prg: Box<[u8]>,
    /// CHR ROM, or 8 KiB of CHR RAM when the cartridge has none. On a board
    /// that has [`Pictures::Pages`], the console's 2 KiB follow.
    chr: Vec<u8>,
    /// How much is the cartridge's.
    chr_size: usize,
    /// Where what can be written starts.
    chr_ram: usize,
    /// PRG RAM (battery-backed when the header says so): 8 KiB, 16 or 32 on
    /// some MMC1 boards, or an MMC5's 64.
    pub prg_ram: Vec<u8>,
    pub prg_ram_dirty: bool,
    mapper: Mapper,
    mirroring: Mirroring,
    /// Offsets into PRG of the four 8 KiB windows from $8000 on. One from past
    /// its end is into the RAM, which an MMC5 can have there.
    prg_map: [usize; 4],
    /// The ROM bank in each, or `None` for RAM.
    prg_banks: [Option<u16>; 4],
    /// Offset into the RAM of the window at $6000.
    ram_map: usize,
    /// Whether RAM is there, on a board that may have something else, and the
    /// ROM bank that is.
    low_ram: bool,
    low_bank: Option<u16>,
    /// Offsets into CHR of the eight 1 KiB windows at $0000-$1FFF.
    chr_map: [usize; 8],
    /// The same for the nametables, on a board that has [`Pictures::Pages`].
    nametables: Option<[usize; 4]>,
    /// The same as `chr_map` for the background beside 8x16 sprites, on an MMC5.
    background_map: [usize; 8],
    /// When the cartridge raised its IRQ line (in PPU dots), until acknowledged.
    pub irq_at: Option<u64>,
    /// PPU address line A12 as last driven, and since when it has been low.
    a12: bool,
    a12_low_since: u64,
}

impl Cartridge {
    /// The pictures' ROM or RAM.
    pub fn chr(&self) -> &[u8] {
        &self.chr
    }

    pub fn new(rom: &[u8]) -> Result<Cartridge, CartError> {
        Cartridge::of(rom, crc32)
    }

    /// The same, given how to get the CRC-32 of a ROM without its header.
    fn of(rom: &[u8], crc: impl Fn(&[u8]) -> u32) -> Result<Cartridge, CartError> {
        let header = Header::parse(rom)?;
        let start = header.prg_offset();
        let prg_end = start + header.prg_size;
        let chr_end = prg_end + header.chr_size;
        if rom.len() < chr_end || header.prg_size == 0 {
            return Err(CartError::Truncated);
        }
        let mapper = match header.mapper {
            0 => Mapper::Nrom,
            1 => Mapper::Mmc1 {
                shift: 0,
                count: 0,
                control: 0x0C,
                chr0: 0,
                chr1: 0,
                prg: 0,
                last_write: u64::MAX,
            },
            m @ (2 | 3 | 7 | 11 | 66 | 71) => Mapper::latch(m, header.submapper),
            4 => Mapper::Mmc3 {
                select: 0,
                regs: [0, 2, 4, 5, 6, 7, 0, 1],
                ram_enabled: true,
                ram_writable: true,
                irq_latch: 0,
                irq_counter: 0,
                irq_reload: false,
                irq_enabled: false,
            },
            5 => Mapper::Mmc5(Box::default()),
            m @ (9 | 10) => Mapper::Mmc2 {
                mmc4: m == 10,
                prg: 0,
                chr: [[0; 2]; 2],
                latch: [true; 2],
            },
            m @ (21 | 22 | 23 | 25) => Mapper::Other(Box::new(Vrc4::new(m, header.submapper))),
            m @ (24 | 26) => Mapper::Other(Box::new(Vrc6::new(m))),
            19 => Mapper::Other(Box::<Namco163>::default()),
            69 => Mapper::Other(Box::<Fme7>::default()),
            m => return Err(CartError::UnsupportedMapper(m)),
        };
        let mut chr = rom[prg_end..chr_end].to_vec();
        let chr_ram = chr.len();
        if chr.is_empty() {
            chr = vec![0; 0x2000];
        }
        let chr_size = chr.len();
        if let Mapper::Other(board) = &mapper
            && let Pictures::Pages(_) = board.pictures()
        {
            chr.resize(chr_size + 0x800, 0);
        }
        let mut cart = Cartridge {
            prg: rom[start..prg_end].into(),
            chr,
            chr_size,
            chr_ram,
            prg_ram: match &mapper {
                // No game minds more than it has: nothing says how much that is.
                Mapper::Mmc5(_) => vec![0; 0x10000],
                Mapper::Mmc1 { .. } => {
                    let listed = || mmc1_ram(crc(&rom[start..chr_end]));
                    vec![0; header.ram_size.map_or_else(listed, mmc1_ram_for)]
                }
                _ => vec![0; 0x2000],
            },
            prg_ram_dirty: false,
            mirroring: header.mirroring,
            header,
            mapper,
            prg_map: [0; 4],
            prg_banks: [None; 4],
            ram_map: 0,
            low_ram: true,
            low_bank: None,
            chr_map: [0; 8],
            nametables: None,
            background_map: [0; 8],
            irq_at: None,
            a12: false,
            a12_low_since: 0,
        };
        cart.update_banks();
        Ok(cart)
    }

    /// Recompute the bank windows from the mapper's registers.
    fn update_banks(&mut self) {
        let prg_len = self.prg.len();
        let chr_len = self.chr_size;
        // A bank number, in units of `size`, as an offset (wrapping at the memory's size).
        let p8 = |n: usize| (n * 0x2000) % prg_len;
        let c1 = |n: usize| (n * 0x400) % chr_len;
        let last8 = prg_len / 0x2000 - 1;
        match &self.mapper {
            Mapper::Nrom => {
                self.prg_map = [p8(0), p8(1), p8(2), p8(3)];
                self.chr_map = std::array::from_fn(c1);
            }
            Mapper::Latch { board, value, .. } => {
                let v = *value as usize;
                let (prg, chr) = match board {
                    Latch::Uxrom => (v, 0),
                    Latch::Camerica => (v & 0xF, 0),
                    Latch::Cnrom => (0, v),
                    Latch::Axrom => (v & 7, 0),
                    Latch::ColorDreams => (v & 3, v >> 4),
                    Latch::Gxrom => (v >> 4 & 3, v & 3),
                };
                self.prg_map = match board {
                    Latch::Uxrom | Latch::Camerica => {
                        [p8(prg * 2), p8(prg * 2 + 1), p8(last8 - 1), p8(last8)]
                    }
                    _ => std::array::from_fn(|w| p8(prg * 4 + w)),
                };
                self.chr_map = std::array::from_fn(|w| c1(chr * 8 + w));
                if *board == Latch::Axrom {
                    self.mirroring = Mirroring::single(v & 0x10 != 0);
                }
            }
            Mapper::Mmc1 {
                control,
                chr0,
                chr1,
                prg,
                ..
            } => {
                // 512 KiB boards (SUROM) use CHR bit 4 to pick the PRG half:
                // 16 banks of 16 KiB.
                let outer = if prg_len > 0x40000 {
                    *chr0 as usize & 0x10
                } else {
                    0
                };
                let last = prg_len.min(0x40000) / 0x4000 - 1;
                let p = *prg as usize & 0x0F;
                let halves = match (control >> 2) & 3 {
                    0 | 1 => [p & !1, p | 1],
                    2 => [0, p],
                    _ => [p, last],
                };
                self.prg_map = std::array::from_fn(|w| p8((outer + halves[w / 2]) * 2 + w % 2));
                let (chr0, chr1) = (*chr0 as usize, *chr1 as usize);
                // Boards with more RAM than 8 KiB pick its bank with CHR
                // bits their CHR is too small for: SXROM, SZROM and SOROM.
                self.ram_map = 0x2000
                    * match self.prg_ram.len() {
                        0x8000 => chr0 >> 2 & 3,
                        0x4000 if chr_len > 0x2000 => chr0 >> 4 & 1,
                        0x4000 => chr0 >> 3 & 1,
                        _ => 0,
                    };
                let tables = if control & 0x10 == 0 {
                    [chr0 & !1, chr0 | 1]
                } else {
                    [chr0, chr1]
                };
                self.chr_map = std::array::from_fn(|w| c1(tables[w / 4] * 4 + w % 4));
                self.mirroring = match control & 3 {
                    0 => Mirroring::SingleLow,
                    1 => Mirroring::SingleHigh,
                    2 => Mirroring::Vertical,
                    _ => Mirroring::Horizontal,
                };
            }
            Mapper::Mmc5(m) => {
                self.prg_map = std::array::from_fn(|w| match m.window(w) {
                    Prg::Rom(bank) => p8(bank),
                    Prg::Ram(bank) => prg_len + bank * 0x2000,
                });
                self.ram_map = m.ram_bank() * 0x2000;
                self.chr_map = m.chr_banks(false).map(c1);
                self.background_map = m.chr_banks(true).map(c1);
            }
            Mapper::Mmc2 {
                mmc4,
                prg,
                chr,
                latch,
            } => {
                let b = *prg as usize;
                self.prg_map = if *mmc4 {
                    [p8(b * 2), p8(b * 2 + 1), p8(last8 - 1), p8(last8)]
                } else {
                    // The chip puts out four bits of bank: 128 KiB.
                    [p8(b), p8(0xD), p8(0xE), p8(0xF)]
                };
                self.chr_map = std::array::from_fn(|i| {
                    let table = i / 4;
                    c1(chr[table][latch[table] as usize] as usize * 4 + i % 4)
                });
            }
            Mapper::Mmc3 { select, regs, .. } => {
                let r = |i: usize| regs[i] as usize;
                let mut prg = [r(6), r(7), last8 - 1, last8];
                if select & 0x40 != 0 {
                    prg.swap(0, 2);
                }
                self.prg_map = prg.map(p8);
                let (a, b) = (r(0), r(1));
                let mut chr = [a & !1, a | 1, b & !1, b | 1, r(2), r(3), r(4), r(5)];
                if select & 0x80 != 0 {
                    chr.rotate_left(4);
                }
                self.chr_map = chr.map(c1);
            }
            Mapper::Other(board) => {
                let [a, b, c] = board.prg(last8);
                self.prg_map = [a, b, c, last8].map(p8);
                match board.pictures() {
                    Pictures::Banks(banks, mirroring) => {
                        self.chr_map = banks.map(c1);
                        self.mirroring = mirroring;
                    }
                    Pictures::Pages(pages) => {
                        let at = pages.map(|page| match page {
                            Page::Chr(bank) => c1(bank),
                            Page::Console(n) => chr_len + n * 0x400,
                        });
                        self.chr_map = std::array::from_fn(|i| at[i]);
                        self.nametables = Some(std::array::from_fn(|i| at[8 + i]));
                    }
                }
                let low = board.low();
                self.low_ram = matches!(low, Low::Ram(_));
                self.low_bank = match low {
                    Low::Rom(bank) => Some((p8(bank) / 0x2000) as u16),
                    _ => None,
                };
                if let Low::Ram(bank) = low {
                    self.ram_map = bank * 0x2000 % self.prg_ram.len();
                }
            }
        }
        self.prg_banks = self
            .prg_map
            .map(|at| (at < prg_len).then_some((at / 0x2000) as u16));
    }

    fn prg_ram_enabled(&self) -> bool {
        match &self.mapper {
            Mapper::Mmc1 { prg, .. } => prg & 0x10 == 0,
            Mapper::Mmc3 { ram_enabled, .. } => *ram_enabled,
            _ => self.low_ram,
        }
    }

    /// CPU read at $4020-$FFFF, without what reading some of the MMC5's
    /// registers does ([`Cartridge::mmc5_status`]). `None` is open bus.
    #[inline(always)]
    pub fn cpu_read(&self, addr: u16) -> Option<u8> {
        match addr {
            0x6000..=0x7FFF if self.prg_ram_enabled() => {
                Some(self.prg_ram[self.ram_map + (addr as usize & 0x1FFF)])
            }
            0x8000.. => {
                let w = (addr as usize - 0x8000) >> 13;
                let at = self.prg_map[w] + (addr as usize & 0x1FFF);
                Some(match self.prg.get(at) {
                    Some(&b) => b,
                    None => self.banked_ram(at),
                })
            }
            _ => self.expansion_read(addr),
        }
    }

    /// The byte at `at` in [`Cartridge::prg_map`]'s terms, past the ROM. Both
    /// this and the next are apart to keep other boards' reads small.
    #[cold]
    #[inline(never)]
    fn banked_ram(&self, at: usize) -> u8 {
        self.prg_ram[at - self.prg.len()]
    }

    /// CPU read at $4020-$5FFF, on CPU cycle `cycle`.
    pub fn low_read(&self, addr: u16, cycle: u64) -> Option<u8> {
        match &self.mapper {
            Mapper::Other(board) => board.read_low(addr, cycle),
            _ => self.cpu_read(addr),
        }
    }

    /// CPU read at $4020-$7FFF, where RAM isn't.
    #[cold]
    #[inline(never)]
    fn expansion_read(&self, addr: u16) -> Option<u8> {
        match self.code_bank(addr) {
            Some(bank) => Some(self.prg[bank as usize * 0x2000 + (addr as usize & 0x1FFF)]),
            None => self.mmc5()?.read(addr),
        }
    }

    /// The cartridge's RAM from `addr` to its window's end, if it is there.
    pub(crate) fn ram_at(&self, addr: u16) -> Option<&[u8]> {
        match addr {
            0x6000..=0x7FFF if self.prg_ram_enabled() => {
                let window = self.prg_ram.get(self.ram_map..self.ram_map + 0x2000)?;
                window.get(addr as usize & 0x1FFF..)
            }
            0x8000.. => {
                let at = self.prg_map[(addr as usize - 0x8000) >> 13];
                let at = at.checked_sub(self.prg.len())?;
                self.prg_ram.get(at + (addr as usize & 0x1FFF)..at + 0x2000)
            }
            _ => None,
        }
    }

    /// CPU write at $4020-$FFFF, on CPU cycle `cycle`.
    pub fn cpu_write(&mut self, addr: u16, v: u8, cycle: u64) {
        match addr {
            0x6000..=0x7FFF => {
                let writable = match &self.mapper {
                    Mapper::Mmc3 { ram_writable, .. } => *ram_writable,
                    Mapper::Mmc5(m) => m.ram_writable(),
                    Mapper::Other(board) => board.ram_writable(addr),
                    _ => true,
                };
                if self.prg_ram_enabled() && writable {
                    self.ram_write(self.ram_map + (addr as usize & 0x1FFF), v);
                }
            }
            _ if let Mapper::Mmc5(m) = &mut self.mapper => {
                if addr < 0x6000 {
                    m.write(addr, v, self.header.region.dots(cycle));
                    self.irq_at = m.irq_at();
                    // Its RAM and its line counter move no banks.
                    if addr < 0x5200 {
                        self.update_banks();
                    }
                } else if m.ram_writable() {
                    let at = self.prg_map[(addr as usize - 0x8000) >> 13];
                    if let Some(at) = at.checked_sub(self.prg.len()) {
                        self.ram_write(at + (addr as usize & 0x1FFF), v);
                    }
                }
            }
            0x8000.. => {
                self.mapper_write(addr, v, cycle);
                self.update_banks();
            }
            _ if let Mapper::Other(_) = self.mapper => self.mapper_write(addr, v, cycle),
            _ => {}
        }
    }

    fn ram_write(&mut self, at: usize, v: u8) {
        if self.prg_ram[at] != v {
            self.prg_ram[at] = v;
            self.prg_ram_dirty = true;
        }
    }

    fn mapper_write(&mut self, addr: u16, v: u8, cycle: u64) {
        let there = self.cpu_read(addr).unwrap_or(0xFF);
        match &mut self.mapper {
            // The MMC5's are lower down.
            Mapper::Nrom | Mapper::Mmc5(_) => {}
            Mapper::Other(board) => {
                match addr {
                    0x8000.. => board.write(addr, v, cycle),
                    _ => board.write_low(addr, v, cycle),
                }
                let region = self.header.region;
                self.irq_at = board.irq_at().map(|cycle| region.dots(cycle));
            }
            Mapper::Latch {
                board: Latch::Camerica,
                ..
            } if addr < 0xC000 => {
                // Only Fire Hawk writes $9000. The rest may write lower down.
                if addr & 0xF000 == 0x9000 || addr < 0xA000 && self.header.submapper == 1 {
                    self.mirroring = Mirroring::single(v & 0x10 != 0);
                }
            }
            Mapper::Latch {
                value, conflicts, ..
            } => *value = if *conflicts { v & there } else { v },
            Mapper::Mmc1 {
                shift,
                count,
                control,
                chr0,
                chr1,
                prg,
                last_write,
            } => {
                let consecutive = cycle == last_write.wrapping_add(1) || cycle == *last_write;
                *last_write = cycle;
                if consecutive {
                    return;
                }
                if v & 0x80 != 0 {
                    *shift = 0;
                    *count = 0;
                    *control |= 0x0C;
                    return;
                }
                *shift |= (v & 1) << *count;
                *count += 1;
                if *count == 5 {
                    let value = *shift;
                    match (addr >> 13) & 3 {
                        0 => *control = value,
                        1 => *chr0 = value,
                        2 => *chr1 = value,
                        _ => *prg = value,
                    }
                    *shift = 0;
                    *count = 0;
                }
            }
            Mapper::Mmc2 { prg, chr, .. } => match addr >> 12 {
                0xA => *prg = v & 0x0F,
                r @ 0xB..=0xE => {
                    let r = r as usize - 0xB;
                    chr[r / 2][r % 2] = v & 0x1F;
                }
                0xF => self.mirroring = Mirroring::horizontal_if(v & 1 != 0),
                _ => {}
            },
            Mapper::Mmc3 {
                select,
                regs,
                ram_enabled,
                ram_writable,
                irq_latch,
                irq_reload,
                irq_enabled,
                ..
            } => match addr & 0xE001 {
                0x8000 => *select = v,
                0x8001 => {
                    let i = (*select & 7) as usize;
                    regs[i] = if i >= 6 { v & 0x3F } else { v };
                }
                0xA000 => {
                    if self.mirroring != Mirroring::FourScreen {
                        self.mirroring = Mirroring::horizontal_if(v & 1 != 0);
                    }
                }
                0xA001 => {
                    *ram_enabled = v & 0x80 != 0;
                    *ram_writable = v & 0x40 == 0;
                }
                0xC000 => *irq_latch = v,
                0xC001 => *irq_reload = true,
                0xE000 => {
                    *irq_enabled = false;
                    self.irq_at = None;
                }
                _ => *irq_enabled = true,
            },
        }
    }

    /// Which PRG bank is mapped at `addr` (in 8 KiB units), so compiled code
    /// and the decode cache can tell banks apart. `None` for RAM.
    pub fn code_bank(&self, addr: u16) -> Option<u16> {
        match addr {
            0x8000.. => self.prg_banks[(addr as usize - 0x8000) >> 13],
            0x6000.. => self.low_bank,
            _ => None,
        }
    }

    pub fn chr_read(&self, addr: u16) -> u8 {
        let a = addr as usize & 0x1FFF;
        self.chr[self.chr_map[a >> 10] + (a & 0x3FF)]
    }

    /// Where $2007 reads and writes pattern address `addr`, beside sprites
    /// that are 8x16 if `tall`.
    fn chr_at(&self, addr: u16, tall: bool) -> usize {
        let a = addr as usize & 0x1FFF;
        let map = match self.mmc5() {
            Some(m) if m.reads_background(tall) => &self.background_map,
            _ => &self.chr_map,
        };
        map[a >> 10] + (a & 0x3FF)
    }

    /// $2007 reads the pictures or the nametables, of which `vram` are the
    /// console's own.
    pub fn ppu_read(&self, vram: &[u8], addr: u16, tall: bool) -> u8 {
        match (addr, self.mmc5()) {
            (0..=0x1FFF, _) => self.chr[self.chr_at(addr, tall)],
            (_, Some(m)) => m.nametable_read(vram, addr),
            _ => self.nametable_read(vram, addr),
        }
    }

    /// Where nametable address `addr` is in `chr`, on a board that has
    /// [`Pictures::Pages`].
    fn nametable_at(&self, addr: u16) -> Option<usize> {
        let page = self.nametables?[addr as usize >> 10 & 3];
        Some(page + (addr as usize & 0x3FF))
    }

    /// The byte at nametable address `addr`, on any board but an MMC5. `vram`
    /// is the console's own memory.
    pub fn nametable_read(&self, vram: &[u8], addr: u16) -> u8 {
        match self.nametable_at(addr) {
            Some(at) => self.chr[at],
            None => vram[self.nametable_index(addr)],
        }
    }

    /// $2007 writes them.
    pub fn ppu_write(&mut self, vram: &mut [u8], addr: u16, v: u8, tall: bool) {
        let at = match addr {
            0..=0x1FFF => Some(self.chr_at(addr, tall)),
            _ => self.nametable_at(addr),
        };
        match &mut self.mapper {
            _ if let Some(at) = at => {
                if at >= self.chr_ram {
                    self.chr[at] = v;
                }
            }
            Mapper::Mmc5(m) => m.nametable_write(vram, addr, v),
            _ => vram[self.nametable_index(addr)] = v,
        }
    }

    /// Whether what the cartridge gives the picture chip depends on more than
    /// the address: on what it fetched before (MMC2 and MMC4), when every
    /// fetch counts, seen or not, or on what it fetches it for (MMC5).
    pub fn watches_fetches(&self) -> bool {
        matches!(self.mapper, Mapper::Mmc2 { .. } | Mapper::Mmc5(_))
    }

    /// The MMC5, if that is the board.
    pub(crate) fn mmc5(&self) -> Option<&Mmc5> {
        match &self.mapper {
            Mapper::Mmc5(m) => Some(m),
            _ => None,
        }
    }

    /// The sound chip on the board, if it has one.
    pub(crate) fn sound(&self) -> Option<Box<dyn Expansion>> {
        match self.header.mapper {
            5 => Some(Box::<Mmc5Sound>::default()),
            m @ (24 | 26) => Some(Box::new(Vrc6Sound::new(m))),
            19 => Some(Box::new(Namco163Sound::new(self.header.submapper))),
            69 => Some(Box::<Sunsoft5b>::default()),
            _ => None,
        }
    }

    /// The size of the sound chip's RAM, where the battery keeps that too.
    pub fn sound_ram(&self) -> Option<usize> {
        (self.header.mapper == 19).then_some(0x80)
    }

    /// Have the MMC5, if that is the board, do something that may raise or
    /// acknowledge its IRQ.
    fn with_mmc5<T>(&mut self, act: impl FnOnce(&mut Mmc5) -> T) -> Option<T> {
        let Mapper::Mmc5(m) = &mut self.mapper else {
            return None;
        };
        let done = act(m);
        self.irq_at = m.irq_at();
        Some(done)
    }

    /// CPU read of the MMC5's $5204.
    pub fn mmc5_status(&mut self) -> u8 {
        self.with_mmc5(Mmc5::read_status).unwrap_or(0)
    }

    /// The picture chip starts the fetches of a line that shows.
    pub fn line_starts(&mut self, dots: u64) {
        self.with_mmc5(|m| m.line_starts(dots));
    }

    /// The picture chip stops fetching: the lines are over, or rendering is off.
    pub fn frame_ends(&mut self) {
        self.with_mmc5(Mmc5::frame_ends);
    }

    /// The CPU takes the NMI or copies sprites, which the MMC5 sees.
    pub fn restarts_lines(&mut self) {
        self.with_mmc5(Mmc5::restarts);
    }

    /// The palette and the row of pixels an MMC5 gives for a background tile,
    /// if that is the board.
    pub fn mmc5_tile(&self, vram: &[u8], f: &TileFetch) -> Option<(u8, u8, u8)> {
        let banks = if f.tall {
            &self.background_map
        } else {
            &self.chr_map
        };
        let (palette, at) = self.mmc5()?.tile(vram, f, banks);
        let chr = |at: usize| self.chr[at % self.chr.len()];
        Some((palette, chr(at), chr(at + 8)))
    }

    /// The picture chip fetched the second byte of a tile's row, at `addr`.
    /// The MMC2 and MMC4 switch banks after it, so tiles $FD and $FE
    /// themselves still come from the bank before.
    pub fn fetched(&mut self, addr: u16) {
        let Mapper::Mmc2 { mmc4, latch, .. } = &mut self.mapper else {
            return;
        };
        let table = addr as usize >> 12 & 1;
        let fe = match addr & 0xFF8 {
            0xFD8 => false,
            0xFE8 => true,
            _ => return,
        };
        // In the first table the MMC2 heeds only a tile's top row.
        let heeded = *mmc4 || table == 1 || addr & 7 == 0;
        if heeded && latch[table] != fe {
            latch[table] = fe;
            self.update_banks();
        }
    }

    /// Whether the cartridge counts scanlines (MMC3), so the PPU must report them.
    pub fn counts_scanlines(&self) -> bool {
        matches!(self.mapper, Mapper::Mmc3 { .. })
    }

    /// The PPU put `addr` on its address bus at PPU time `dots` (outside
    /// rendering: $2006 and $2007 accesses). The MMC3 counts rises of A12
    /// that follow at least about three CPU cycles of A12 low.
    pub fn ppu_bus(&mut self, addr: u16, dots: u64) {
        let high = addr & 0x1000 != 0;
        if high && !self.a12 && dots.saturating_sub(self.a12_low_since) >= 9 {
            self.scanline(dots);
        }
        if !high && self.a12 {
            self.a12_low_since = dots;
        }
        self.a12 = high;
    }

    /// How many more scanline clocks, or lines, until the MMC3 or the MMC5
    /// raises its IRQ, if it is enabled.
    pub fn clocks_to_irq(&self) -> Option<u32> {
        match &self.mapper {
            Mapper::Mmc3 {
                irq_latch,
                irq_counter,
                irq_reload,
                irq_enabled: true,
                ..
            } => Some(if *irq_counter == 0 || *irq_reload {
                *irq_latch as u32 + 1
            } else {
                *irq_counter as u32
            }),
            Mapper::Mmc5(m) => m.lines_to_irq(),
            _ => None,
        }
    }

    /// The bank a PRG window (an address' top three bits: 4 for $8000) holds
    /// whatever the game does, where the board fixes it: discovery can follow
    /// code across windows only into these. `from` is the bank (8 KiB) the
    /// code is in, if it is in ROM, and the window it runs in.
    pub fn fixed_bank(&self, window: usize, from: Option<(u16, usize)>) -> Option<u16> {
        let last = (self.prg.len() / 0x2000 - 1) as u16;
        if let Some(bank) = from.and_then(|(bank, own)| self.beside(bank, own, window)) {
            return Some(bank);
        }
        // An MMC1's 256 KiB halves (SUROM) switch whole, so code sees the
        // last bank of its own.
        let half_last = last.min(from.map_or(0, |f| f.0) | 0x1F);
        match (&self.mapper, window) {
            // MMC1 boards power on with the last 16 KiB at $C000, and most games keep it there.
            (Mapper::Mmc1 { .. }, 6) => Some(half_last - 1),
            (Mapper::Mmc1 { .. }, 7) => Some(half_last),
            // Every MMC5 game's vectors and reset code are in the last bank.
            (Mapper::Mmc5(_), 7) => Some(last),
            // MMC3: $C000 is the second-last in the usual mode.
            (Mapper::Mmc3 { .. }, 6) => Some(last - 1),
            (Mapper::Other(board), 6) if board.usually_fixed_from() == 6 => Some(last - 1),
            _ => self.never_switched(window),
        }
    }

    /// The bank a PRG window holds for certain, because the board cannot
    /// switch it. Compiled code reads such windows straight from the ROM.
    pub fn never_switched(&self, window: usize) -> Option<u16> {
        let first = match &self.mapper {
            Mapper::Nrom => 4,
            Mapper::Latch { board, .. } => match board {
                Latch::Uxrom | Latch::Camerica => 6,
                Latch::Cnrom => 4,
                _ if self.prg.len() <= 0x8000 => 4,
                Latch::Axrom | Latch::ColorDreams | Latch::Gxrom => return None,
            },
            Mapper::Mmc2 { mmc4: false, .. } => 5,
            Mapper::Mmc2 { mmc4: true, .. } => 6,
            Mapper::Mmc3 { .. } => 7,
            Mapper::Other(board) => board.fixed_from(),
            Mapper::Mmc1 { .. } | Mapper::Mmc5(_) => return None,
        };
        (window >= first).then(|| (self.prg_map[window - 4] / 0x2000) as u16)
    }

    /// The windows that switch together with `window`, which keeps the banks
    /// in them side by side.
    pub fn switched_with(&self, window: usize) -> Range<usize> {
        let pair = window & !1..(window & !1) + 2;
        let one = window..window + 1;
        match &self.mapper {
            _ if !(4..8).contains(&window) => one,
            Mapper::Mmc1 { .. } | Mapper::Mmc2 { mmc4: true, .. } => pair,
            Mapper::Other(board) if board.first_is_pair() && window < 6 => pair,
            Mapper::Latch { board, .. } => match board {
                Latch::Uxrom | Latch::Camerica => pair,
                Latch::Axrom | Latch::ColorDreams | Latch::Gxrom if self.prg.len() > 0x8000 => 4..8,
                _ => one,
            },
            _ => one,
        }
    }

    /// The bank in `window` while the window `own` holds `bank`, if they
    /// switch together.
    fn beside(&self, bank: u16, own: usize, window: usize) -> Option<u16> {
        let together = self.switched_with(own).contains(&window);
        together.then(|| bank + window as u16 - own as u16)
    }

    /// The bank the window after `window` holds for certain while `window`
    /// holds `bank`, if that alone tells.
    pub fn next_bank(&self, window: usize, bank: u16) -> Option<u16> {
        let next = Some(window + 1).filter(|w| *w < 8)?;
        self.beside(bank, window, next)
            .or_else(|| self.never_switched(next))
    }

    /// Whether the board can put PRG `bank` (8 KiB) in `window`.
    pub fn can_map(&self, bank: u16, window: usize) -> bool {
        let together = self.switched_with(window);
        match self.never_switched(window) {
            Some(fixed) => bank == fixed,
            None => {
                window >= self.first_window()
                    && (bank as usize) < self.prg.len() / 0x2000
                    && bank as usize % together.len() == window - together.start
            }
        }
    }

    /// The first window that can hold PRG ROM.
    pub fn first_window(&self) -> usize {
        match &self.mapper {
            Mapper::Other(board) if board.low_can_be_rom() => 3,
            _ => 4,
        }
    }

    /// Whether the board can put RAM at `addr`, for code to run from.
    pub fn can_map_ram(&self, addr: u16) -> bool {
        match self.mmc5() {
            Some(_) => addr < 0xE000,
            None => addr < 0x8000,
        }
    }

    /// PRG ROM, for tools.
    pub fn prg(&self) -> &[u8] {
        &self.prg
    }

    /// One scanline as seen by the MMC3 (a rise of PPU address line A12), at
    /// PPU time `dots`.
    fn scanline(&mut self, dots: u64) {
        if let Mapper::Mmc3 {
            irq_latch,
            irq_counter,
            irq_reload,
            irq_enabled,
            ..
        } = &mut self.mapper
        {
            if *irq_counter == 0 || *irq_reload {
                *irq_counter = *irq_latch;
                *irq_reload = false;
            } else {
                *irq_counter -= 1;
            }
            if *irq_counter == 0 && *irq_enabled && self.irq_at.is_none() {
                self.irq_at = Some(dots + 1);
            }
        }
    }

    /// Where nametable address `addr` ($2000-$2FFF) lands in the console's
    /// 2 KiB of VRAM (or the cartridge's extra 2 KiB for four-screen).
    pub fn nametable_index(&self, addr: u16) -> usize {
        let a = addr as usize & 0x0FFF;
        let table = a >> 10;
        let offset = a & 0x3FF;
        let page = match self.mirroring {
            Mirroring::Horizontal => table >> 1,
            Mirroring::Vertical => table & 1,
            Mirroring::SingleLow => 0,
            Mirroring::SingleHigh => 1,
            Mirroring::FourScreen => table,
        };
        page * 0x400 + offset
    }

    pub fn has_battery(&self) -> bool {
        self.header.battery
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rom(flags6: u8, prg: u8, chr: u8) -> Vec<u8> {
        let mut r = vec![
            b'N', b'E', b'S', 0x1A, prg, chr, flags6, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        ];
        r.resize(16 + prg as usize * 0x4000 + chr as usize * 0x2000, 0);
        r
    }

    #[test]
    fn nrom_mirrors_16k() {
        let mut r = rom(1, 1, 1);
        r[16] = 0xAA;
        let c = Cartridge::new(&r).unwrap();
        assert_eq!(c.cpu_read(0x8000), Some(0xAA));
        assert_eq!(c.cpu_read(0xC000), Some(0xAA));
        assert_eq!(c.header.mirroring, Mirroring::Vertical);
        assert_eq!(c.nametable_index(0x2400), 0x400);
        assert_eq!(c.nametable_index(0x2800), 0);
    }

    #[test]
    fn mmc1_reaches_both_halves_of_512k() {
        let mut r = rom(0x10, 32, 0);
        for bank in 0..32 {
            r[16 + bank * 0x4000] = bank as u8;
        }
        let mut c = Cartridge::new(&r).unwrap();
        let mut cycle = 0;
        // A register takes its five bits one write at a time.
        let mut set = |c: &mut Cartridge, addr: u16, v: u8| {
            for bit in 0..5 {
                cycle += 4;
                c.cpu_write(addr, v >> bit & 1, cycle);
            }
        };
        let banks = |c: &Cartridge| [0x8000, 0xC000].map(|a| c.cpu_read(a).unwrap());
        assert_eq!(banks(&c), [0, 15]);
        for (half, first) in [(0x10, 16), (0x00, 0)] {
            set(&mut c, 0xA000, half);
            for bank in 0..16 {
                set(&mut c, 0xE000, bank);
                assert_eq!(banks(&c), [first + bank, first + 15]);
            }
        }
    }

    /// Banks of RAM, by which bits of the CHR register: 8 KiB apart in the
    /// save, whether the header has the size or the list does.
    #[test]
    fn mmc1_switches_the_ram_of_boards_with_more() {
        let banks = |mut r: Vec<u8>, nes2: Option<u8>, crc: u32| {
            if let Some(sizes) = nes2 {
                r[7] |= 8;
                r[10] = sizes;
            }
            let mut c = Cartridge::of(&r, |_| crc).unwrap();
            let mut cycle = 0;
            for v in 0..32 {
                for bit in 0..5 {
                    cycle += 4;
                    c.cpu_write(0xA000, v >> bit & 1, cycle);
                }
                // Each writes over the last one in its bank.
                c.cpu_write(0x6005, v + 1, cycle);
                assert_eq!(c.cpu_read(0x6005), Some(v + 1));
            }
            let banks = c.prg_ram.chunks(0x2000).map(|b| b[5] - 1);
            banks.collect::<Vec<_>>()
        };
        let (sorom, szrom, sxrom) = (vec![0x17, 0x1F], vec![15, 31], vec![0x13, 0x17, 0x1B, 0x1F]);
        for (chr, sizes, crc, expected) in [
            (0, None, 0, vec![31]),
            (0, None, 0x4642_DDA6, sorom.clone()),
            (2, None, 0x6377_CB75, szrom.clone()),
            (0, None, 0xC955_6B36, sxrom.clone()),
            (0, Some(0x70), 0x4642_DDA6, vec![31]),
            (0, Some(0x77), 0, sorom),
            (2, Some(0x77), 0, szrom),
            (0, Some(0x90), 0, sxrom),
            (0, Some(0), 0, vec![31]),
        ] {
            let found = banks(rom(0x12, 16, chr), sizes, crc);
            assert_eq!(found, expected, "{sizes:x?}, {crc:x}");
        }
    }

    #[test]
    fn mmc2_and_mmc4_switch_and_fix_their_banks() {
        // Which 8 KiB bank each window has once $A000 is given a 5.
        for (mapper, windows) in [(0x90, [5, 13, 14, 15]), (0xA0, [10, 11, 14, 15])] {
            let mut r = rom(mapper, 8, 16);
            for bank in 0..16 {
                r[16 + bank * 0x2000] = bank as u8;
            }
            let mut c = Cartridge::new(&r).unwrap();
            c.cpu_write(0xAFFF, 0xF5, 0);
            for (w, bank) in windows.into_iter().enumerate() {
                assert_eq!(c.cpu_read(0x8000 + w as u16 * 0x2000), Some(bank as u8));
                let first = w == 0 && mapper == 0x90;
                let w = w + 4;
                assert!(c.can_map(bank, w) && !c.can_map(bank ^ 1, w) || first);
                assert!(c.never_switched(w).is_none_or(|b| b == bank));
            }
            for (v, second) in [(1, 0), (0, 0x400)] {
                c.cpu_write(0xF000, v, 0);
                assert_eq!(c.nametable_index(0x2400), second);
            }
        }
    }

    #[test]
    fn mmc2_and_mmc4_switch_patterns_after_tiles_fd_and_fe() {
        for (mapper, mmc4) in [(0x90, false), (0xA0, true)] {
            let mut r = rom(mapper, 8, 16);
            let chr = 16 + 8 * 0x4000;
            for bank in 0..32 {
                r[chr + bank * 0x1000] = bank as u8;
            }
            let mut c = Cartridge::new(&r).unwrap();
            for (at, bank) in [(0xB000, 1), (0xC000, 2), (0xD000, 3), (0xE000, 4)] {
                c.cpu_write(at, 0xE0 | bank, 0);
            }
            let mut banks = |fetched: u16| {
                c.fetched(fetched);
                [0, 0x1000].map(|a| c.chr_read(a))
            };
            assert_eq!(banks(0x1FED), [2, 4]);
            assert_eq!(banks(0x1FDF), [2, 3]);
            assert_eq!(banks(0x1FE8), [2, 4]);
            assert_eq!(banks(0x1FD7), [2, 4]);
            // Only the MMC4 heeds every row of the first table's.
            assert_eq!(banks(0x0FD9), [if mmc4 { 1 } else { 2 }, 4]);
            assert_eq!(banks(0x0FD8), [1, 4]);
            assert_eq!(banks(0x0FEF), [if mmc4 { 2 } else { 1 }, 4]);
            assert_eq!(banks(0x0FE8), [2, 4]);
        }
    }

    /// Boards with one register: what `v` written to `at` puts in the four
    /// windows (16 KiB banks of PRG hold their numbers), in the first pattern
    /// window (as do 8 KiB ones of CHR), and which page $2400 is.
    #[test]
    fn a_latch_switches_what_its_board_has() {
        const CHR: usize = 16 + 16 * 0x4000;
        let game = |mapper: u8, submapper: u8| {
            let mut r = rom(mapper << 4 | 1, 16, 16);
            r[7] = mapper & 0xF0 | 8;
            r[8] = submapper << 4;
            for (i, bank) in r[16..CHR].chunks_mut(0x4000).enumerate() {
                bank.fill(i as u8);
            }
            for (i, bank) in r[CHR..].chunks_mut(0x2000).enumerate() {
                bank.fill(i as u8);
            }
            // What a write to $FFFF or $BFFF meets, in a bank 0 or 15.
            for bank in [0, 1, 15] {
                r[16 + bank * 0x4000 + 0x3FFF] = 0x3F;
            }
            Cartridge::new(&r).unwrap()
        };
        let (uxrom, cnrom, axrom, dreams, gxrom, camerica) = (2, 3, 7, 11, 66, 71);
        for (board, sub, at, v, prg, chr, page) in [
            (uxrom, 0, 0xFFFF, 0x45, [5, 15], 0, 1),
            (uxrom, 2, 0xFFFF, 0x45, [5, 15], 0, 1),
            (cnrom, 1, 0xFFFF, 0x45, [0, 1], 5, 1),
            (cnrom, 0, 0xFFFF, 0xC2, [0, 1], 2, 1),
            (axrom, 0, 0xFFFF, 0x13, [6, 7], 0, 1),
            (axrom, 0, 0xFFFF, 0x02, [4, 5], 0, 0),
            (axrom, 0, 0xFFFF, 0x4A, [4, 5], 0, 0),
            (dreams, 0, 0xFFFF, 0x51, [2, 3], 5, 1),
            (dreams, 2, 0xFFFF, 0x51, [2, 3], 1, 1),
            (gxrom, 0, 0xFFFF, 0xE3, [4, 5], 3, 1),
            (camerica, 0, 0xFFFF, 0x45, [5, 15], 0, 1),
            // Not its bank register, nor its page's.
            (camerica, 0, 0xBFFF, 0x15, [0, 15], 0, 1),
            (camerica, 0, 0x8000, 0x10, [0, 15], 0, 1),
            // Fire Hawk's, known by its address or the header.
            (camerica, 0, 0x9000, 0x00, [0, 15], 0, 0),
            (camerica, 1, 0x8000, 0x10, [0, 15], 0, 1),
            (camerica, 1, 0x8000, 0x00, [0, 15], 0, 0),
        ] {
            let mut c = game(board, sub);
            c.cpu_write(at, v, 0);
            let case = format!("mapper {board}.{sub}, {v:x} at {at:x}");
            let banks = [0x8000, 0xC000].map(|a| c.cpu_read(a).unwrap());
            assert_eq!(banks, prg, "{case}");
            assert_eq!(c.chr_read(0x1C00), chr, "{case}");
            assert_eq!(c.nametable_index(0x2400) / 0x400, page, "{case}");
            for (w, bank) in (4..8).zip([0, 1, 0, 1]) {
                let bank = prg[(w - 4) / 2] as u16 * 2 + bank;
                assert!(c.can_map(bank, w) && !c.can_map(bank ^ 1, w), "{case}");
                assert_eq!(c.code_bank((w as u16) << 13), Some(bank), "{case}");
            }
        }
    }

    #[test]
    fn rejects_unknown_mapper() {
        let r = rom(0x60, 1, 1); // mapper 6
        assert_eq!(
            Cartridge::new(&r).err(),
            Some(CartError::UnsupportedMapper(6))
        );
    }
}
