//! The MMC5 (mapper 5): its registers, its 1 KiB of expansion RAM, its line
//! counter, and what it puts in place of the background's fetches. Its sound
//! is in [`crate::apu`]. From NESdev's wiki, <https://www.nesdev.org/wiki/MMC5>.

/// The background tile the picture chip fetches.
pub struct TileFetch {
    /// Which of the line's fetches it is, from 0.
    pub column: u16,
    pub line: u16,
    /// The scroll position it is fetched with, as the chip holds it.
    pub v: u16,
    /// The background's pattern table: 0 or $1000.
    pub table: u16,
    /// Sprites are 8x16, which gives the background banks of its own.
    pub tall: bool,
}

pub struct Mmc5 {
    prg_mode: u8,
    /// $5113-$5117. Bit 7 picks ROM over RAM.
    prg: [u8; 5],
    /// $5102 and $5103: RAM can be written while they hold 2 and 1.
    protect: [u8; 2],
    chr_mode: u8,
    /// $5120-$512B, in 1 KiB units: eight for the sprites (and all else, while
    /// they are 8x8), then four for the background.
    chr: [u16; 12],
    /// $5130: the top bits of banks written after it.
    chr_high: u8,
    /// The background's banks were written last, so $2007 goes by those.
    background_last: bool,
    ram_mode: u8,
    nametables: u8,
    fill: (u8, u8),
    /// $5200-$5202: where the screen splits, its scroll and its bank.
    split: [u8; 3],
    /// $5203: the line to interrupt at, or 0 for none.
    irq_line: u8,
    irq_enabled: bool,
    /// When that line came (in PPU dots), until it is acknowledged.
    irq_pending: Option<u64>,
    in_frame: bool,
    /// Lines since the frame's first.
    line: u8,
    factors: [u8; 2],
    pub ram: [u8; 0x400],
}

/// What an 8 KiB PRG window holds.
#[derive(Debug, PartialEq, Eq)]
pub enum Prg {
    Rom(usize),
    Ram(usize),
}

impl Default for Mmc5 {
    fn default() -> Self {
        Mmc5 {
            // Koei's games rely on this mode, and all on the last bank at $E000.
            prg_mode: 3,
            prg: [0, 0xFF, 0xFF, 0xFF, 0xFF],
            protect: [0; 2],
            chr_mode: 0,
            chr: [0; 12],
            chr_high: 0,
            background_last: false,
            ram_mode: 3,
            nametables: 0,
            fill: (0, 0),
            split: [0; 3],
            irq_line: 0,
            irq_enabled: false,
            irq_pending: None,
            in_frame: false,
            line: 0,
            factors: [0; 2],
            ram: [0; 0x400],
        }
    }
}

impl Mmc5 {
    /// The RAM bank at $6000 (8 KiB).
    pub fn ram_bank(&self) -> usize {
        self.prg[0] as usize & 7
    }

    /// What is in PRG window `w`, of $8000, $A000, $C000 and $E000.
    pub fn window(&self, w: usize) -> Prg {
        // The register that covers it, and how many windows that one covers.
        let (reg, size) = match (self.prg_mode, w) {
            (0, _) => (4, 4),
            (1, 2..) => (4, 2),
            (1 | 2, 0 | 1) => (2, 2),
            _ => (w + 1, 1),
        };
        let v = self.prg[reg] as usize;
        let bank = v & 0x7F & !(size - 1) | w & (size - 1);
        // The last register can only pick ROM.
        if v & 0x80 != 0 || reg == 4 {
            Prg::Rom(bank)
        } else {
            Prg::Ram(bank & 7)
        }
    }

    pub fn ram_writable(&self) -> bool {
        self.protect == [2, 1]
    }

    /// The banks of the eight 1 KiB pattern windows, for the sprites or for
    /// the background beside 8x16 ones.
    pub fn chr_banks(&self, background: bool) -> [usize; 8] {
        // How many windows a register covers: the last of theirs.
        let size = 8 >> self.chr_mode;
        std::array::from_fn(|w| {
            let last = w | (size - 1);
            let reg = if background { 8 + (last & 3) } else { last };
            self.chr[reg] as usize & !(size - 1) | w & (size - 1)
        })
    }

    /// Whether $2007 reads patterns from the background's banks.
    pub fn reads_background(&self, tall: bool) -> bool {
        tall && self.background_last
    }

    /// CPU write at $5100-$5FFF, at PPU time `dots`.
    pub fn write(&mut self, addr: u16, v: u8, dots: u64) {
        match addr {
            0x5100 => self.prg_mode = v & 3,
            0x5101 => self.chr_mode = v & 3,
            0x5102 | 0x5103 => self.protect[addr as usize & 1] = v & 3,
            0x5104 => self.ram_mode = v & 3,
            0x5105 => self.nametables = v,
            0x5106 => self.fill.0 = v,
            0x5107 => self.fill.1 = v & 3,
            0x5113..=0x5117 => self.prg[addr as usize - 0x5113] = v,
            0x5120..=0x512B => {
                // A bank counts in its own size, from the 1 KiB bits up.
                let bank = (self.chr_high as u16) << 8 | v as u16;
                self.chr[addr as usize - 0x5120] = bank << (3 - self.chr_mode) & 0x3FF;
                self.background_last = addr >= 0x5128;
            }
            0x5130 => self.chr_high = v & 3,
            0x5200..=0x5202 => self.split[addr as usize - 0x5200] = v,
            0x5203 => self.irq_line = v,
            0x5204 => {
                self.irq_enabled = v & 0x80 != 0;
                // One that waited interrupts from now, not from when it came.
                self.irq_pending = self.irq_pending.map(|at| at.max(dots));
            }
            0x5205 | 0x5206 => self.factors[addr as usize - 0x5205] = v,
            0x5C00..=0x5FFF => {
                let at = addr as usize & 0x3FF;
                match self.ram_mode {
                    // The picture chip has it: a write only gets through while
                    // that draws, and otherwise leaves a 0.
                    0 | 1 => self.ram[at] = if self.in_frame { v } else { 0 },
                    2 => self.ram[at] = v,
                    _ => {}
                }
            }
            _ => {}
        }
    }

    /// CPU read at $5100-$5FFF, but for $5204. `None` is open bus.
    pub fn read(&self, addr: u16) -> Option<u8> {
        let product = self.factors[0] as u16 * self.factors[1] as u16;
        match addr {
            0x5205 => Some(product as u8),
            0x5206 => Some((product >> 8) as u8),
            0x5C00..=0x5FFF if self.ram_mode >= 2 => Some(self.ram[addr as usize & 0x3FF]),
            _ => None,
        }
    }

    // ---- the line counter ----

    /// Read $5204, which acknowledges the interrupt.
    pub fn read_status(&mut self) -> u8 {
        let pending = self.irq_pending.take().is_some();
        (pending as u8) << 7 | (self.in_frame as u8) << 6
    }

    /// When it raised the IRQ line, if that is up.
    pub fn irq_at(&self) -> Option<u64> {
        self.irq_pending.filter(|_| self.irq_enabled)
    }

    /// The picture chip starts a line's fetches, at PPU time `dots`.
    pub fn line_starts(&mut self, dots: u64) {
        if !self.in_frame {
            self.in_frame = true;
            self.line = 0;
            self.irq_pending = None;
            return;
        }
        self.line = self.line.wrapping_add(1);
        if self.line == self.irq_line && self.irq_line != 0 {
            self.irq_pending.get_or_insert(dots);
        }
    }

    /// The picture chip has stopped fetching.
    pub fn frame_ends(&mut self) {
        self.in_frame = false;
    }

    /// The CPU takes the NMI or copies sprites, either of which starts the
    /// counter over.
    pub fn restarts(&mut self) {
        self.in_frame = false;
        self.irq_pending = None;
    }

    /// How many more lines must start until it interrupts, at least.
    pub fn lines_to_irq(&self) -> Option<u32> {
        let line = self.irq_line;
        (self.irq_enabled && line != 0).then(|| {
            if self.in_frame && self.line < line {
                (line - self.line) as u32
            } else {
                line as u32 + 1
            }
        })
    }

    // ---- what the picture chip fetches ----

    /// Where nametable address `addr` is.
    fn nametable(&self, addr: u16) -> Nametable {
        let at = addr as usize & 0x3FF;
        match self.nametables >> (addr >> 9 & 6) & 3 {
            page @ (0 | 1) => Nametable::Console(page as usize * 0x400 + at),
            2 if self.ram_mode < 2 => Nametable::Ram(at),
            2 => Nametable::Value(0),
            _ if at < 0x3C0 => Nametable::Value(self.fill.0),
            // The colour, for each quarter of an attribute byte.
            _ => Nametable::Value(self.fill.1 * 0x55),
        }
    }

    pub fn nametable_read(&self, vram: &[u8], addr: u16) -> u8 {
        match self.nametable(addr) {
            Nametable::Console(at) => vram[at],
            Nametable::Ram(at) => self.ram[at],
            Nametable::Value(v) => v,
        }
    }

    pub fn nametable_write(&mut self, vram: &mut [u8], addr: u16, v: u8) {
        match self.nametable(addr) {
            Nametable::Console(at) => vram[at] = v,
            Nametable::Ram(at) => self.ram[at] = v,
            Nametable::Value(_) => {}
        }
    }

    /// The row of the split's nametable that `line` shows. As with the
    /// console's own scroll, one from past row 239 shows the attributes first.
    fn split_row(&self, line: u16) -> u16 {
        let row = self.split[1] as u16 + line;
        match self.split[1] {
            0..240 => row % 240,
            _ if row < 256 => row,
            _ => (row - 256) % 240,
        }
    }

    /// A background tile's palette, and its row of pixels as an offset into
    /// CHR ROM. `banks` are where the pattern windows start there, for a tile
    /// the MMC5 leaves to them.
    pub fn tile(&self, vram: &[u8], f: &TileFetch, banks: &[usize; 8]) -> (u8, usize) {
        // The top bits pick a tile's quarter of its attribute byte.
        let quarter = |at: u16| (at >> 4 & 4) | (at & 2);
        let attributes = |at: u16| 0x3C0 | (at >> 4 & 0x38) | (at >> 2 & 7);
        let fine_y = f.v as usize >> 12 & 7;
        if self.ram_mode < 2 && self.split[0] & 0x80 != 0 && f.column < 33 {
            let right = self.split[0] & 0x40 != 0;
            if (f.column >= self.split[0] as u16 & 0x1F) == right {
                let row = self.split_row(f.line);
                let at = (row >> 3) << 5 | f.column & 31;
                let palette = self.ram[attributes(at) as usize] >> quarter(at) & 3;
                let tile = self.ram[at as usize] as usize;
                let bank = self.split[2] as usize * 0x1000;
                return (palette, bank + tile * 16 + (row as usize & 7));
            }
        }
        let tile = self.nametable_read(vram, f.v & 0xFFF) as usize;
        if self.ram_mode == 1 {
            // Each tile has its own bank and palette.
            let more = self.ram[f.v as usize & 0x3FF];
            let bank = (self.chr_high as usize) << 6 | more as usize & 0x3F;
            return (more >> 6, bank * 0x1000 + tile * 16 + fine_y);
        }
        let byte = self.nametable_read(vram, f.v & 0xC00 | attributes(f.v));
        let at = f.table as usize + tile * 16 + fine_y;
        (byte >> quarter(f.v) & 3, banks[at >> 10] + (at & 0x3FF))
    }
}

/// Where a nametable's bytes are.
enum Nametable {
    /// In the console's own memory.
    Console(usize),
    /// In the expansion RAM.
    Ram(usize),
    /// Nowhere: every byte reads as this.
    Value(u8),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine::Machine;
    use crate::{cart::Cartridge, ppu::DOTS_PER_LINE};
    use hoist_interp::Bus;

    /// A machine with an MMC5: 128 KiB of PRG ROM, each 8 KiB bank full of its
    /// number, and 256 KiB of CHR ROM, where the pixels of 1 KiB bank `n` have
    /// colour `n % 4`.
    fn machine() -> Machine {
        let mut rom = b"NES\x1A\x08\x20\x50".to_vec();
        rom.resize(16, 0);
        for bank in 0..16 {
            rom.extend([bank; 0x2000]);
        }
        for bank in 0..256 {
            for _ in 0..64 {
                rom.extend([if bank & 1 != 0 { 0xFF } else { 0 }; 8]);
                rom.extend([if bank & 2 != 0 { 0xFF } else { 0 }; 8]);
            }
        }
        Machine::new(Cartridge::new(&rom).unwrap())
    }

    fn write(m: &mut Machine, writes: &[(u32, u8)]) {
        for &(addr, v) in writes {
            m.write8(addr, v);
        }
    }

    #[test]
    fn prg_windows_follow_the_mode() {
        let mut m = machine();
        let banks = |m: &mut Machine| [0x8000, 0xA000, 0xC000, 0xE000].map(|a| m.read8(a));
        assert_eq!(m.read8(0xFFFC), 15);
        write(&mut m, &[(0x5114, 0x81), (0x5115, 0x84), (0x5116, 0x87)]);
        write(&mut m, &[(0x5117, 0x0A)]); // always ROM
        for (mode, seen) in [
            (3, [1, 4, 7, 10]),
            (2, [4, 5, 7, 10]),
            (1, [4, 5, 10, 11]),
            (0, [8, 9, 10, 11]),
        ] {
            write(&mut m, &[(0x5100, mode)]);
            assert_eq!(banks(&mut m), seen, "mode {mode}");
        }
    }

    #[test]
    fn ram_is_seen_through_every_window() {
        let mut m = machine();
        // Bank 2 at $6000 and $8000, 3 at $A000 and 1 at $C000.
        write(
            &mut m,
            &[(0x5113, 2), (0x5114, 2), (0x5115, 3), (0x5116, 1)],
        );
        write(&mut m, &[(0x6010, 9)]);
        assert_eq!(m.read8(0x6010), 0, "it is protected");
        write(
            &mut m,
            &[(0x5102, 2), (0x5103, 1), (0x6010, 7), (0xA010, 8)],
        );
        assert_eq!(
            [0x6010, 0x8010, 0xA010, 0xC010].map(|a| m.read8(a)),
            [7, 7, 8, 0]
        );
        assert_eq!(m.ram_at(0x8010, 2), Some(&[7, 0][..]));
        assert_eq!(m.cart.code_bank(0x8010), None);
        write(&mut m, &[(0x8010, 6), (0x5113, 3)]);
        assert_eq!([0x6010, 0x8010].map(|a| m.read8(a)), [8, 6]);
        // With 16 KiB windows, the bank's lowest bit doesn't count.
        write(&mut m, &[(0x5100, 2)]);
        assert_eq!([0x8010, 0xA010].map(|a| m.read8(a)), [6, 8]);
        write(&mut m, &[(0x5103, 0), (0xA010, 1)]);
        assert_eq!(m.read8(0xA010), 8);
    }

    #[test]
    fn chr_banks_count_in_their_own_size() {
        let mut m = Mmc5::default();
        for (mode, sprites, background) in [
            (
                0,
                [56, 57, 58, 59, 60, 61, 62, 63],
                [88, 89, 90, 91, 92, 93, 94, 95],
            ),
            (
                1,
                [12, 13, 14, 15, 28, 29, 30, 31],
                [44, 45, 46, 47, 44, 45, 46, 47],
            ),
            (
                2,
                [2, 3, 6, 7, 10, 11, 14, 15],
                [18, 19, 22, 23, 18, 19, 22, 23],
            ),
            (3, [0, 1, 2, 3, 4, 5, 6, 7], [8, 9, 10, 11, 8, 9, 10, 11]),
        ] {
            m.write(0x5101, mode, 0);
            for i in 0..12 {
                m.write(0x5120 + i, i as u8, 0);
            }
            assert_eq!(m.chr_banks(false), sprites, "mode {mode}");
            assert_eq!(m.chr_banks(true), background, "mode {mode}");
        }
        // The top bits are those of when the bank is written.
        for (addr, v) in [(0x5130, 2), (0x5120, 5), (0x5130, 1)] {
            m.write(addr, v, 0);
        }
        assert_eq!(m.chr_banks(false)[0], 0x205);
    }

    #[test]
    fn it_multiplies() {
        let mut m = machine();
        write(&mut m, &[(0x5205, 200), (0x5206, 123)]);
        let product = m.read8(0x5205) as u16 | (m.read8(0x5206) as u16) << 8;
        assert_eq!(product, 200 * 123);
    }

    #[test]
    fn its_ram_is_for_the_cpu_or_the_picture() {
        let mut m = machine();
        write(&mut m, &[(0x5C10, 1)]);
        assert_eq!(m.read8(0x5C10), 0, "at power-on it can only be read");
        write(
            &mut m,
            &[(0x5104, 2), (0x5C10, 5), (0x5104, 3), (0x5C10, 6)],
        );
        assert_eq!(m.read8(0x5C10), 5);
        write(&mut m, &[(0x5104, 0)]);
        assert_eq!(m.read8(0x5C10), 0x5C, "open bus");
        // It takes a write while the picture is drawn, and otherwise a 0.
        write(&mut m, &[(0x5C11, 7), (0x2001, 0x08)]);
        m.cycles += 1000;
        write(&mut m, &[(0x5C10, 8), (0x5104, 2)]);
        assert_eq!([0x5C10, 0x5C11].map(|a| m.read8(a)), [8, 0]);
    }

    #[test]
    fn nametables_come_from_four_places() {
        let mut m = machine();
        let read = |m: &mut Machine, addr: u16| {
            write(m, &[(0x2006, (addr >> 8) as u8), (0x2006, addr as u8)]);
            m.read8(0x2007); // it is a read behind
            m.read8(0x2007)
        };
        write(
            &mut m,
            &[
                (0x5104, 0),
                (0x5105, 0b11_10_01_00),
                (0x5106, 0x42),
                (0x5107, 2),
            ],
        );
        for table in 0..4 {
            write(
                &mut m,
                &[(0x2006, 0x20 + table * 4), (0x2006, 5), (0x2007, table + 1)],
            );
        }
        let seen = [0x2005, 0x2405, 0x2805, 0x2C05, 0x2FC5].map(|a| read(&mut m, a));
        assert_eq!(seen, [1, 2, 3, 0x42, 0xAA]);
        assert_eq!((m.ppu.vram()[0x005], m.ppu.vram()[0x405]), (1, 2));
        write(&mut m, &[(0x5104, 2)]);
        assert_eq!((m.read8(0x5C05), read(&mut m, 0x2805)), (3, 0));
    }

    /// Run until an interrupt, polling each cycle or only when one is due.
    fn next_irq(m: &mut Machine, lazily: bool) -> u64 {
        for _ in 0..200_000 {
            m.cycles = if lazily {
                m.due(false).max(m.cycles + 1)
            } else {
                m.cycles + 1
            };
            if m.poll(false).is_some() {
                return m.cycles;
            }
        }
        panic!("no interrupt");
    }

    #[test]
    fn it_interrupts_as_a_line_starts() {
        for lazily in [false, true] {
            let mut m = machine();
            write(
                &mut m,
                &[
                    (0x4017, 0x40),
                    (0x2001, 0x08),
                    (0x5203, 100),
                    (0x5204, 0x80),
                ],
            );
            let line = |n: u64| (n * DOTS_PER_LINE + 4 + 2).div_ceil(3);
            assert_eq!(next_irq(&mut m, lazily), line(100));
            assert_eq!(m.read8(0x5204), 0xC0);
            assert_eq!(m.read8(0x5204), 0x40, "reading it acknowledges");
            // Another line of the same frame, then the first on the next one.
            write(&mut m, &[(0x5203, 130)]);
            assert_eq!(next_irq(&mut m, lazily), line(130));
            write(&mut m, &[(0x5203, 3)]);
            m.read8(0x5204);
            m.cycles = line(250);
            assert_eq!(m.read8(0x5204), 0, "no lines are drawn");
            assert_eq!(next_irq(&mut m, lazily), line(262 + 3));
            // It waits while it is off, and line 0 is not one to interrupt at.
            write(&mut m, &[(0x5204, 0), (0x5203, 5)]);
            m.cycles = line(262 + 10);
            assert_eq!(m.poll(false), None);
            write(&mut m, &[(0x5204, 0x80)]);
            assert_eq!(next_irq(&mut m, lazily), line(262 + 10) + 1);
            m.read8(0x5204);
            write(&mut m, &[(0x5203, 0)]);
            m.cycles = line(3 * 262);
            assert_eq!(m.poll(false), None);
        }
    }

    /// The colour, palette and all, of each tile across the top line.
    fn top_line(m: &mut Machine) -> [u8; 32] {
        m.cycles = 262 * DOTS_PER_LINE + 341;
        m.sync();
        std::array::from_fn(|x| m.ppu.indices()[x * 8])
    }

    #[test]
    fn tiles_have_banks_and_palettes_of_their_own() {
        let mut m = machine();
        // 4 KiB bank 9's tiles from $40 on are from 1 KiB bank 37, and $C0's from 39.
        write(
            &mut m,
            &[(0x5101, 3), (0x5104, 2), (0x5106, 0x40), (0x5105, 0xFF)],
        );
        for x in 0..32 {
            write(&mut m, &[(0x5C00 + x, if x < 9 { 0xC9 } else { 0x49 })]);
        }
        write(&mut m, &[(0x5104, 1), (0x5121, 2), (0x2001, 0x0A)]);
        let two = |a, b, at| std::array::from_fn(|x| if x < at { a } else { b });
        assert_eq!(top_line(&mut m), two(0xD, 0x5, 9));
        // Without them, the registers' banks and the attributes count.
        write(&mut m, &[(0x5104, 2), (0x5107, 2)]);
        m.cycles = 0;
        let mut plain = machine();
        write(
            &mut plain,
            &[(0x5101, 3), (0x5106, 0x40), (0x5107, 2), (0x5105, 0xFF)],
        );
        write(&mut plain, &[(0x5121, 2), (0x2001, 0x0A)]);
        assert_eq!(top_line(&mut plain), [0xA; 32]);
    }

    #[test]
    fn the_screen_splits_at_a_tile() {
        // On the left up to tile 5, and on the right from it.
        for (side, split) in [(0x80, 0..5), (0xC0, 5..32)] {
            let mut m = machine();
            write(
                &mut m,
                &[(0x5101, 3), (0x5104, 2), (0x5120, 1), (0x5105, 0)],
            );
            // Row 2 of the split's: tile $40 in palette 3, from bank 6 (2 of its 4).
            for x in 0..32 {
                write(&mut m, &[(0x5C40 + x, 0x80)]);
            }
            for x in 0..8 {
                write(&mut m, &[(0x5FC0 + x, 0xF0)]);
            }
            write(
                &mut m,
                &[(0x5104, 0), (0x5200, side | 5), (0x5201, 16), (0x5202, 6)],
            );
            write(&mut m, &[(0x2001, 0x0A)]);
            let seen = std::array::from_fn(|x| if split.contains(&x) { 0xE } else { 1 });
            assert_eq!(top_line(&mut m), seen);
        }
        let m = Mmc5 {
            split: [0, 250, 0],
            ..Mmc5::default()
        };
        assert_eq!(
            [0, 5, 6, 239].map(|line| m.split_row(line)),
            [250, 255, 0, 233]
        );
    }

    #[test]
    fn tall_sprites_have_banks_beside_the_backgrounds() {
        for (ctrl, background) in [(0x00, 1), (0x20, 2)] {
            let mut m = machine();
            write(
                &mut m,
                &[(0x5101, 3), (0x5105, 0), (0x5120, 1), (0x5128, 2)],
            );
            // Sprite 0 at the second tile of line 1, and the rest nowhere.
            for i in 0..0x100 {
                write(
                    &mut m,
                    &[(0x2004, if i < 4 { [0, 0, 0, 8][i] } else { 0xFF })],
                );
            }
            write(&mut m, &[(0x2000, ctrl), (0x2001, 0x1E)]);
            m.cycles = 2 * DOTS_PER_LINE;
            m.sync();
            let line: [u8; 3] = std::array::from_fn(|x| m.ppu.indices()[256 + x * 8]);
            assert_eq!(line, [background, 0x11, background]);
            // $2007 goes by the set written last, but only beside such sprites.
            write(&mut m, &[(0x2001, 0), (0x2006, 0), (0x2006, 0)]);
            m.read8(0x2007);
            assert_eq!(m.read8(0x2007) != 0, background == 1);
        }
    }
}
