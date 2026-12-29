//! iNES cartridges: the header, PRG and CHR memory, and the mapper.

use crate::mmc5::{Mmc5, Prg, TileFetch};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mirroring {
    Horizontal,
    Vertical,
    SingleLow,
    SingleHigh,
    FourScreen,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Header {
    pub mapper: u16,
    pub prg_size: usize,
    pub chr_size: usize,
    pub mirroring: Mirroring,
    pub battery: bool,
    pub trainer: bool,
    pub nes2: bool,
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
        let mirroring = if rom[6] & 8 != 0 {
            Mirroring::FourScreen
        } else if rom[6] & 1 != 0 {
            Mirroring::Vertical
        } else {
            Mirroring::Horizontal
        };
        Ok(Header {
            mapper,
            prg_size: prg * 0x4000,
            chr_size: chr * 0x2000,
            mirroring,
            battery: rom[6] & 2 != 0,
            trainer: rom[6] & 4 != 0,
            nes2,
        })
    }
}

/// Mapper state. Only the cartridge types in use are listed.
enum Mapper {
    /// Mapper 0: no banking.
    Nrom,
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
    /// Mapper 2: one switchable 16 KiB bank, the last one fixed.
    Uxrom { bank: u8 },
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
}

pub struct Cartridge {
    pub header: Header,
    prg: Box<[u8]>,
    /// CHR ROM, or 8 KiB of CHR RAM when the cartridge has none.
    chr: Vec<u8>,
    chr_ram: bool,
    /// PRG RAM (battery-backed when the header says so): 8 KiB, or an MMC5's 64.
    pub prg_ram: Vec<u8>,
    pub prg_ram_dirty: bool,
    mapper: Mapper,
    mirroring: Mirroring,
    /// Offsets into PRG of the four 8 KiB windows at $8000, $A000, $C000, $E000.
    /// One from past its end is into the RAM, which an MMC5 can have there.
    prg_map: [usize; 4],
    /// The ROM bank in each, or `None` for RAM.
    prg_banks: [Option<u16>; 4],
    /// Offset into the RAM of the window at $6000.
    ram_map: usize,
    /// Offsets into CHR of the eight 1 KiB windows at $0000-$1FFF.
    chr_map: [usize; 8],
    /// The same for the background beside 8x16 sprites, on an MMC5.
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
            2 => Mapper::Uxrom { bank: 0 },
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
            m => return Err(CartError::UnsupportedMapper(m)),
        };
        let chr_ram = header.chr_size == 0;
        let mut cart = Cartridge {
            prg: rom[start..prg_end].into(),
            chr: if chr_ram {
                vec![0; 0x2000]
            } else {
                rom[prg_end..chr_end].to_vec()
            },
            chr_ram,
            prg_ram: match &mapper {
                // No game minds more than it has: nothing says how much that is.
                Mapper::Mmc5(_) => vec![0; 0x10000],
                _ => vec![0; 0x2000],
            },
            prg_ram_dirty: false,
            mirroring: header.mirroring,
            header,
            mapper,
            prg_map: [0; 4],
            prg_banks: [None; 4],
            ram_map: 0,
            chr_map: [0; 8],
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
        let chr_len = self.chr.len();
        // A bank number, in units of `size`, as an offset (wrapping at the memory's size).
        let p8 = |n: usize| (n * 0x2000) % prg_len;
        let c1 = |n: usize| (n * 0x400) % chr_len;
        let last8 = prg_len / 0x2000 - 1;
        match &self.mapper {
            Mapper::Nrom => {
                self.prg_map = [p8(0), p8(1), p8(2), p8(3)];
                self.chr_map = std::array::from_fn(c1);
            }
            Mapper::Uxrom { bank } => {
                let b = *bank as usize * 2;
                self.prg_map = [p8(b), p8(b + 1), p8(last8 - 1), p8(last8)];
                self.chr_map = std::array::from_fn(c1);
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
                let inner_last = prg_len.min(0x40000) / 0x4000 - 1;
                let bank16 = |n: usize| [p8((outer + n) * 2), p8((outer + n) * 2 + 1)];
                let p = *prg as usize & 0x0F;
                let [a, b, c, d] = match (control >> 2) & 3 {
                    0 | 1 => {
                        let [a, b] = bank16(p & !1);
                        let [c, d] = bank16(p | 1);
                        [a, b, c, d]
                    }
                    2 => {
                        let [a, b] = bank16(0);
                        let [c, d] = bank16(p);
                        [a, b, c, d]
                    }
                    _ => {
                        let [a, b] = bank16(p);
                        let [c, d] = bank16(inner_last);
                        [a, b, c, d]
                    }
                };
                self.prg_map = [a, b, c, d];
                let chr4 = |n: usize| std::array::from_fn::<usize, 4, _>(|i| c1(n * 4 + i));
                let (lo, hi) = if control & 0x10 == 0 {
                    let b = *chr0 as usize & !1;
                    (chr4(b), chr4(b + 1))
                } else {
                    (chr4(*chr0 as usize), chr4(*chr1 as usize))
                };
                self.chr_map = [lo[0], lo[1], lo[2], lo[3], hi[0], hi[1], hi[2], hi[3]];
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
                let second_last = last8 - 1;
                self.prg_map = if select & 0x40 == 0 {
                    [p8(r(6)), p8(r(7)), p8(second_last), p8(last8)]
                } else {
                    [p8(second_last), p8(r(7)), p8(r(6)), p8(last8)]
                };
                let two = [c1(r(0) & !1), c1(r(0) | 1), c1(r(1) & !1), c1(r(1) | 1)];
                let ones = [c1(r(2)), c1(r(3)), c1(r(4)), c1(r(5))];
                self.chr_map = if select & 0x80 == 0 {
                    [
                        two[0], two[1], two[2], two[3], ones[0], ones[1], ones[2], ones[3],
                    ]
                } else {
                    [
                        ones[0], ones[1], ones[2], ones[3], two[0], two[1], two[2], two[3],
                    ]
                };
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
            _ => true,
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

    /// CPU read at $4020-$5FFF, or of RAM that is off.
    #[cold]
    #[inline(never)]
    fn expansion_read(&self, addr: u16) -> Option<u8> {
        self.mmc5()?.read(addr)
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
                    _ => true,
                };
                if self.prg_ram_enabled() && writable {
                    self.ram_write(self.ram_map + (addr as usize & 0x1FFF), v);
                }
            }
            _ if let Mapper::Mmc5(m) = &mut self.mapper => {
                if addr < 0x6000 {
                    m.write(addr, v, cycle * 3);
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
        match &mut self.mapper {
            // The MMC5's are lower down.
            Mapper::Nrom | Mapper::Mmc5(_) => {}
            Mapper::Uxrom { bank } => *bank = v,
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
                0xF => {
                    self.mirroring = if v & 1 == 0 {
                        Mirroring::Vertical
                    } else {
                        Mirroring::Horizontal
                    };
                }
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
            } => match (addr & 0xE001, addr & 1) {
                (0x8000, _) => *select = v,
                (0x8001, _) => {
                    let i = (*select & 7) as usize;
                    regs[i] = if i >= 6 { v & 0x3F } else { v };
                }
                (0xA000, _) => {
                    if self.mirroring != Mirroring::FourScreen {
                        self.mirroring = if v & 1 == 0 {
                            Mirroring::Vertical
                        } else {
                            Mirroring::Horizontal
                        };
                    }
                }
                (0xA001, _) => {
                    *ram_enabled = v & 0x80 != 0;
                    *ram_writable = v & 0x40 == 0;
                }
                (0xC000, _) => *irq_latch = v,
                (0xC001, _) => *irq_reload = true,
                (0xE000, _) => {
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
            _ => vram[self.nametable_index(addr)],
        }
    }

    /// $2007 writes them.
    pub fn ppu_write(&mut self, vram: &mut [u8], addr: u16, v: u8, tall: bool) {
        match &mut self.mapper {
            _ if addr < 0x2000 => {
                if self.chr_ram {
                    let at = self.chr_at(addr, tall);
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

    /// The bank a PRG window ($8000, $A000, $C000, $E000) holds whatever the
    /// game does, where the board fixes it: discovery can follow code across
    /// windows only into these. `from` is the bank (8 KiB) the code is in, if
    /// it is in ROM.
    pub fn fixed_bank(&self, window: usize, from: Option<u16>) -> Option<u16> {
        let last = (self.prg.len() / 0x2000 - 1) as u16;
        // An MMC1's 256 KiB halves (SUROM) switch whole, so code sees the
        // last bank of its own.
        let half_last = last.min(from.unwrap_or(0) | 0x1F);
        match (&self.mapper, window) {
            (Mapper::Nrom, w) => Some((self.prg_map[w] / 0x2000) as u16),
            (Mapper::Uxrom { .. }, 2) => Some(last - 1),
            (Mapper::Uxrom { .. }, 3) => Some(last),
            (Mapper::Mmc2 { .. }, _) => self.never_switched(window),
            // MMC1 boards power on with the last 16 KiB at $C000, and most games keep it there.
            (Mapper::Mmc1 { .. }, 2) => Some(half_last - 1),
            (Mapper::Mmc1 { .. }, 3) => Some(half_last),
            // Every MMC5 game's vectors and reset code are in the last bank.
            (Mapper::Mmc5(_), 3) => Some(last),
            // MMC3: $E000 is always the last bank; $C000 is the second-last in the usual mode.
            (Mapper::Mmc3 { .. }, 2) => Some(last - 1),
            (Mapper::Mmc3 { .. }, 3) => Some(last),
            _ => None,
        }
    }

    /// The bank a PRG window holds for certain, because the board cannot
    /// switch it. Compiled code reads such windows straight from the ROM.
    pub fn never_switched(&self, window: usize) -> Option<u16> {
        let last = (self.prg.len() / 0x2000 - 1) as u16;
        match (&self.mapper, window) {
            (Mapper::Nrom, w) => Some((self.prg_map[w] / 0x2000) as u16),
            (Mapper::Uxrom { .. }, 2) => Some(last - 1),
            (Mapper::Uxrom { .. }, 3) => Some(last),
            (Mapper::Mmc2 { mmc4, .. }, w) if w > *mmc4 as usize => {
                Some((self.prg_map[w] / 0x2000) as u16)
            }
            (Mapper::Mmc3 { .. }, 3) => Some(last),
            _ => None,
        }
    }

    /// The bank the window after `window` holds for certain while `window`
    /// holds `bank`, if that alone tells.
    pub fn next_bank(&self, window: usize, bank: u16) -> Option<u16> {
        match (&self.mapper, window) {
            (_, 3) => None,
            // 16 KiB (or 32 KiB) banking switches both 8 KiB halves together.
            (
                Mapper::Uxrom { .. } | Mapper::Mmc1 { .. } | Mapper::Mmc2 { mmc4: true, .. },
                0 | 2,
            ) => Some(bank | 1),
            _ => self.never_switched(window + 1),
        }
    }

    /// Whether the board can put PRG `bank` (8 KiB) in `window`.
    pub fn can_map(&self, bank: u16, window: usize) -> bool {
        let last = (self.prg.len() / 0x2000 - 1) as u16;
        if bank > last {
            return false;
        }
        match &self.mapper {
            Mapper::Nrom => (self.prg_map[window] / 0x2000) as u16 == bank,
            Mapper::Uxrom { .. } => match window {
                0 | 1 => bank as usize % 2 == window,
                2 => bank == last - 1,
                _ => bank == last,
            },
            // 16 KiB (or 32 KiB) banking keeps 8 KiB halves in place.
            Mapper::Mmc1 { .. } => bank as usize % 2 == window % 2,
            Mapper::Mmc2 { mmc4, .. } => match self.never_switched(window) {
                Some(fixed) => bank == fixed,
                None => !mmc4 || bank as usize % 2 == window,
            },
            Mapper::Mmc3 { .. } => window < 3 || bank == last,
            Mapper::Mmc5(_) => true,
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
    pub fn scanline(&mut self, dots: u64) {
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
                assert!(c.can_map(bank, w) && !c.can_map(bank ^ 1, w) || w == 0 && mapper == 0x90);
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

    #[test]
    fn rejects_unknown_mapper() {
        let r = rom(0x30, 1, 1); // mapper 3
        assert_eq!(
            Cartridge::new(&r).err(),
            Some(CartError::UnsupportedMapper(3))
        );
    }
}
