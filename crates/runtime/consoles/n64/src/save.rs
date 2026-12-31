//! The memory a cart saves in: a serial EEPROM on the joybus, or
//! battery-backed SRAM or a flash chip in the PI's domain 2.

use crate::machine::CPU_HZ;

/// The kind of memory a game saves in, and its size in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveKind {
    Eeprom(usize),
    /// Three chips are banks 256 KiB apart.
    Sram(usize),
    Flash(Chip),
}

/// The flash chips games were sold with. They answer with their own model,
/// and the older counts the address a read starts at in halfwords: the
/// game's library asks which it is, and halves its addresses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Chip {
    Mx29l1100,
    Mx29l1101,
}

const EEPROM_4K: SaveKind = SaveKind::Eeprom(512);
const EEPROM_16K: SaveKind = SaveKind::Eeprom(2048);
const SRAM: SaveKind = SaveKind::Sram(BANK);
const FLASH: SaveKind = SaveKind::Flash(Chip::Mx29l1101);
/// An SRAM chip.
const BANK: usize = 0x8000;
/// The size whose chips are banks.
const BANKED: usize = 3 * BANK;
/// A flash chip.
const FLASH_SIZE: usize = 0x2_0000;

/// What each game saves in, by its code without the region: nothing in the
/// image says. As ares and N64FlashcartMenu have it. Games that
/// aren't here save on a Controller Pak ([`crate::pak`]), or not at all.
const GAMES: [(SaveKind, &str); 6] = [
    (
        EEPROM_4K,
        "CLB NAB NAD NAG NB6 NBC NBD NBH NBK NBM NBN NBV NCG NCH NCR NCT NCU NCX NDQ NDR NDU \
         NDY NEA NER NF2 NFG NFH NFW NFX NFY NGE NGL NGU NGV NHA NHF NHP NIC NIJ NIR NJK NJM \
         NK2 NKA NKI NKT NLB NLL NLR NMG NMI NML NMO NMR NMS NMU NMW NMZ NN6 NNA NO2 NOS NP2 \
         NPG NPT NPW NPY NRA NRC NRS NS3 NS6 NSA NSC NSM NSN NSS NSU NSV NSW NT6 NTB NTC NTJ \
         NTM NTN NTP NTR NTW NTX NVL NVY NWC NWQ NWR NWU NXO NYK",
    ),
    (
        EEPROM_16K,
        "N3D NB7 NCW NCZ ND2 ND6 NDO NEP NEV NFU NGC NGT NIM NK4 NM8 NMV NMX NNB NPD NPP NR7 \
         NRZ NUB NYS",
    ),
    (
        SRAM,
        "CFZ CPS CZL NA2 NAL NB5 NFZ NG6 NGP NHY NIB NJ5 NJG NKG NMF NOB NP4 NP6 NPA NPE NPM \
         NPS NRE NRI NS4 NSI NTE NUM NUT NVB NVP NW2 NWL NWX NYW NZL",
    ),
    (SaveKind::Sram(BANKED), "CDZ"),
    (
        SaveKind::Flash(Chip::Mx29l1100),
        "NAF NCC NCK NJF NM6 NPF NPN NZS",
    ),
    (FLASH, "CP2 NCV NDA NDP NKJ NMQ NP3 NPO NRH NSQ NT9 NW4"),
];

impl SaveKind {
    /// What the game in `rom` (in the console's byte order) saves in, if
    /// the cart holds anything.
    pub fn of(rom: &[u8]) -> Option<SaveKind> {
        let &[a, b, c, region, version] = rom.get(0x3B..0x40)?.first_chunk()?;
        let id = [a, b, c];
        // Homebrew says, in the version's place.
        if &id[1..] == b"ED" {
            return match version >> 4 {
                1 => Some(EEPROM_4K),
                2 => Some(EEPROM_16K),
                3 => Some(SRAM),
                4 => Some(SaveKind::Sram(BANKED)),
                5 => Some(FLASH),
                6 => Some(SaveKind::Sram(4 * BANK)),
                _ => None,
            };
        }
        // Games whose Japanese release saves in something else.
        if region == b'J' {
            match &id {
                b"N3H" | b"NT3" => return Some(SRAM),
                b"ND3" | b"ND4" => return Some(EEPROM_16K),
                b"NDK" | b"NWT" => return Some(EEPROM_4K),
                b"NK4" if version < 2 => return Some(SRAM),
                _ => {}
            }
        }
        GAMES
            .iter()
            .find(|(_, ids)| ids.split(' ').any(|i| i.as_bytes() == id))
            .map(|&(kind, _)| kind)
    }

    pub const fn size(self) -> usize {
        match self {
            SaveKind::Eeprom(n) | SaveKind::Sram(n) => n,
            SaveKind::Flash(_) => FLASH_SIZE,
        }
    }

    /// What save slots of this kind are called.
    pub const fn name(self) -> &'static str {
        match self {
            SaveKind::Eeprom(_) => "eeprom",
            SaveKind::Sram(_) => "cart_ram",
            SaveKind::Flash(_) => "flash",
        }
    }
}

impl Chip {
    /// What the chip answers when asked for its model: the type all have,
    /// its maker (Macronix) and its number.
    const fn id(self) -> [u8; 8] {
        let n = match self {
            Chip::Mx29l1100 => 0x1E,
            Chip::Mx29l1101 => 0x1D,
        };
        [0x11, 0x11, 0x80, 0x01, 0x00, 0xC2, 0x00, n]
    }
}

/// CPU cycles an EEPROM takes to write a block: 6 ms.
const EEPROM_WRITE: u64 = CPU_HZ * 6 / 1000;
/// CPU cycles a flash chip takes to erase, a sector or the lot: 85 ms.
const ERASE: u64 = CPU_HZ * 85 / 1000;
/// CPU cycles a flash chip takes to program a page: 3.5 ms.
const PROGRAM: u64 = CPU_HZ * 7 / 2000;

/// What a flash chip can write at once, and what it can erase.
const PAGE: usize = 0x80;
const SECTOR: usize = 0x4000;
/// Where a flash chip takes its commands.
const COMMAND: u32 = 0x1_0000;

/// A flash chip's status.
mod status {
    pub const PROGRAMMING: u8 = 1 << 0;
    pub const ERASING: u8 = 1 << 1;
    /// The last program and erase went well: always so here.
    pub const OK: u8 = 3 << 2;
    pub const READY: u8 = 1 << 7;
}

/// What reading a flash chip gives.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Mode {
    #[default]
    Array,
    /// The page to program, which can also be written.
    Page,
    Status,
    Id,
}

#[derive(Debug)]
struct Flash {
    mode: Mode,
    page: [u8; PAGE],
    /// What the next erase command clears.
    erase: Option<std::ops::Range<usize>>,
    /// The status bit of what the chip is busy with, or was last.
    working: u8,
}

impl Default for Flash {
    fn default() -> Flash {
        Flash {
            mode: Mode::Array,
            page: [0xFF; PAGE],
            erase: None,
            working: 0,
        }
    }
}

/// The cart's save memory.
#[derive(Debug)]
pub struct Save {
    pub kind: SaveKind,
    pub data: Vec<u8>,
    /// The memory changed since the host last looked.
    pub dirty: bool,
    /// The clock an EEPROM's or a flash chip's write ends at.
    busy_until: u64,
    flash: Flash,
}

impl Save {
    pub fn new(kind: SaveKind) -> Save {
        Save {
            kind,
            data: vec![0xFF; kind.size()],
            dirty: false,
            busy_until: 0,
            flash: Flash::default(),
        }
    }

    /// The console was switched off and on: the memory keeps what it holds,
    /// and the clock starts over.
    pub fn power_cycle(&mut self) {
        self.busy_until = 0;
        self.flash = Flash::default();
    }

    /// What an EEPROM answers to a joybus `command` at `clock`.
    pub fn joybus(&mut self, command: &[u8], clock: u64) -> Option<Vec<u8>> {
        let SaveKind::Eeprom(size) = self.kind else {
            return None;
        };
        let busy = clock < self.busy_until;
        let state = if busy { 0x80 } else { 0 };
        // The smaller one repeats.
        let block = |n: u8| {
            let at = n as usize * 8 % size;
            at..at + 8
        };
        match *command {
            [0x00 | 0xFF, ..] => {
                let model = if size > 512 { 0xC0 } else { 0x80 };
                Some(vec![0x00, model, state])
            }
            [0x04, _, ..] if busy => Some(vec![0xFF; 8]),
            [0x04, n, ..] => Some(self.data[block(n)].to_vec()),
            [0x05, n, ref data @ ..] => {
                let data = data.first_chunk::<8>()?;
                if !busy {
                    self.data[block(n)].copy_from_slice(data);
                    self.dirty = true;
                    self.busy_until = clock + EEPROM_WRITE;
                }
                Some(vec![state])
            }
            _ => None,
        }
    }

    /// Where SRAM has byte `p` of domain 2.
    fn sram(&self, p: u32) -> Option<usize> {
        let (p, size) = (p as usize, self.data.len());
        if size != BANKED {
            return Some(p % size);
        }
        let (bank, at) = (p >> 18, p & 0x3_FFFF);
        (at < BANK && bank < size / BANK).then_some(bank * BANK + at)
    }

    /// Byte `i` of a read that starts at `p` in domain 2, or `None` if
    /// nothing answers there.
    pub fn read(&self, p: u32, i: u32, clock: u64) -> Option<u8> {
        match self.kind {
            SaveKind::Eeprom(_) => None,
            SaveKind::Sram(_) => self.sram(p + i).map(|a| self.data[a]),
            SaveKind::Flash(chip) => match self.flash.mode {
                Mode::Array => {
                    let start = match chip {
                        Chip::Mx29l1100 => p << 1,
                        Chip::Mx29l1101 => p,
                    };
                    self.data.get((start + i) as usize).copied()
                }
                Mode::Page => Some(self.flash.page[(p + i) as usize % PAGE]),
                Mode::Status if p & 0x2_0000 != 0 => None,
                Mode::Status if i & 1 == 0 => Some(0),
                Mode::Status if clock < self.busy_until => Some(status::OK | self.flash.working),
                Mode::Status => Some(status::OK | status::READY),
                Mode::Id => Some(chip.id()[i as usize % 8]),
            },
        }
    }

    /// Write `bytes` from `p` in domain 2 on.
    pub fn write(&mut self, p: u32, bytes: &[u8], clock: u64) {
        match self.kind {
            SaveKind::Eeprom(_) => {}
            SaveKind::Sram(_) => {
                for (i, &b) in (p..).zip(bytes) {
                    if let Some(a) = self.sram(i) {
                        self.data[a] = b;
                        self.dirty = true;
                    }
                }
            }
            SaveKind::Flash(_) if p == COMMAND => {
                if let Some(&c) = bytes.first_chunk() {
                    self.command(u32::from_be_bytes(c), clock);
                }
            }
            SaveKind::Flash(_) if self.flash.mode == Mode::Page => {
                for (i, &b) in (p as usize..).zip(bytes) {
                    self.flash.page[i % PAGE] = b;
                }
            }
            SaveKind::Flash(_) => {}
        }
    }

    /// A flash chip's command. Erasing sets bits and programming clears
    /// them; both show the status until another command.
    fn command(&mut self, c: u32, clock: u64) {
        if clock < self.busy_until {
            return;
        }
        let flash = &mut self.flash;
        let page = (c & 0x3FF) as usize * PAGE;
        match c >> 24 {
            0x3C => flash.erase = Some(0..FLASH_SIZE),
            0x4B => {
                let sector = page / SECTOR * SECTOR;
                flash.erase = Some(sector..sector + SECTOR);
            }
            0x78 => {
                if let Some(range) = flash.erase.take() {
                    self.data[range].fill(0xFF);
                    self.dirty = true;
                    self.busy_until = clock + ERASE;
                    flash.working = status::ERASING;
                    flash.mode = Mode::Status;
                }
            }
            0xA5 => {
                for (d, p) in self.data[page..page + PAGE].iter_mut().zip(&flash.page) {
                    *d &= p;
                }
                self.dirty = true;
                self.busy_until = clock + PROGRAM;
                flash.page = [0xFF; PAGE];
                flash.working = status::PROGRAMMING;
                flash.mode = Mode::Status;
            }
            0xB4 => flash.mode = Mode::Page,
            0xD2 => flash.mode = Mode::Status,
            0xE1 => flash.mode = Mode::Id,
            0xF0 => flash.mode = Mode::Array,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind(code: &[u8; 4], version: u8) -> Option<SaveKind> {
        let mut rom = [0; 0x40];
        rom[0x3B..0x3F].copy_from_slice(code);
        rom[0x3F] = version;
        SaveKind::of(&rom)
    }

    #[test]
    fn a_games_code_says_what_it_saves_in() {
        assert_eq!(kind(b"NSME", 0), Some(EEPROM_4K));
        assert_eq!(kind(b"NO2J", 0), Some(EEPROM_4K));
        assert_eq!(kind(b"NYSP", 0), Some(EEPROM_16K));
        assert_eq!(kind(b"CZLE", 2), Some(SRAM));
        assert_eq!(kind(b"CDZJ", 0), Some(SaveKind::Sram(0x1_8000)));
        assert_eq!(kind(b"NZSE", 0), Some(SaveKind::Flash(Chip::Mx29l1100)));
        assert_eq!(kind(b"NHOE", 0), None);
        // By the region, and the version.
        assert_eq!((kind(b"NT3J", 0), kind(b"NT3E", 0)), (Some(SRAM), None));
        assert_eq!(kind(b"NK4J", 1), Some(SRAM));
        assert_eq!(kind(b"NK4J", 2), Some(EEPROM_16K));
        assert_eq!(kind(b"NK4E", 0), Some(EEPROM_16K));
        // Homebrew's own.
        assert_eq!(kind(b"NED\0", 0x51), Some(FLASH));
        assert_eq!(kind(b"\0ED\0", 0x40), Some(SaveKind::Sram(0x1_8000)));
        assert_eq!(kind(b"NED\0", 0x02), None);
        assert_eq!(SaveKind::of(&[0; 0x3F]), None);
        // No game is listed twice.
        let mut ids: Vec<&str> = GAMES.iter().flat_map(|(_, g)| g.split(' ')).collect();
        assert!(ids.iter().all(|i| i.len() == 3));
        let n = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), n);
    }

    #[test]
    fn an_eeprom_is_busy_while_it_writes() {
        let mut s = Save::new(EEPROM_4K);
        let write = [0x05, 2, 1, 2, 3, 4, 5, 6, 7, 8];
        assert_eq!(s.joybus(&[0x00], 0), Some(vec![0x00, 0x80, 0x00]));
        assert_eq!(s.joybus(&write, 100), Some(vec![0x00]));
        assert!(std::mem::take(&mut s.dirty));
        assert_eq!(s.joybus(&[0x00], 101), Some(vec![0x00, 0x80, 0x80]));
        assert_eq!(s.joybus(&[0x04, 2], 101), Some(vec![0xFF; 8]));
        assert_eq!(
            s.joybus(&[5, 3, 0, 0, 0, 0, 0, 0, 0, 0], 101),
            Some(vec![0x80])
        );
        assert!(!s.dirty);
        let done = 100 + EEPROM_WRITE;
        // Block 66 is block 2 again.
        assert_eq!(s.joybus(&[0x04, 66], done), Some(write[2..].to_vec()));
        assert_eq!(s.joybus(&[0x04, 3], done), Some(vec![0xFF; 8]));
        assert_eq!(s.joybus(&[0x05, 3, 1], done), None, "too short");
        assert_eq!(s.joybus(&[0x04], done), None);
        let mut big = Save::new(EEPROM_16K);
        assert_eq!(big.joybus(&[0xFF], 0), Some(vec![0x00, 0xC0, 0x00]));
        assert_eq!(Save::new(SRAM).joybus(&[0x00], 0), None);
    }

    #[test]
    fn sram_repeats_or_has_banks() {
        let mut s = Save::new(SRAM);
        s.write(0x7FFE, &[1, 2, 3], 0);
        assert_eq!((s.data[0x7FFE], s.data[0x7FFF], s.data[0]), (1, 2, 3));
        assert_eq!(s.read(0x4_7FFE, 1, 0), Some(2));
        let mut s = Save::new(SaveKind::Sram(3 * BANK));
        s.write(0x8_0010, &[7], 0);
        assert_eq!(s.data[2 * BANK + 0x10], 7);
        assert_eq!(s.read(0x8_0000, 0x10, 0), Some(7));
        s.dirty = false;
        for nowhere in [0x8000, 0xC_0000] {
            s.write(nowhere, &[7], 0);
            assert_eq!(s.read(nowhere, 0, 0), None);
        }
        assert!(!s.dirty);
        // Homebrew's largest is one run.
        let mut s = Save::new(kind(b"NED\0", 0x60).unwrap());
        for (at, v) in [(0x8000, 1), (0x1_FFFF, 2)] {
            s.write(at, &[v], 0);
            assert_eq!(s.data[at as usize], v);
            assert_eq!(s.read(at, 0, 0), Some(v));
        }
    }

    #[test]
    fn flash_erases_and_programs() {
        for chip in [Chip::Mx29l1100, Chip::Mx29l1101] {
            let mut s = Save::new(SaveKind::Flash(chip));
            s.data.fill(0x0F);
            let word =
                |s: &Save, p, t| u32::from_be_bytes([0, 1, 2, 3].map(|i| s.read(p, i, t).unwrap()));
            let command = |s: &mut Save, c: u32, t| s.write(COMMAND, &c.to_be_bytes(), t);
            command(&mut s, 0xE100_0000, 0);
            assert_eq!(word(&s, 0, 0), 0x1111_8001);
            assert_eq!(s.read(0, 7, 0), Some(chip.id()[7]));
            // An erase needs to be told of what.
            command(&mut s, 0x7800_0000, 0);
            assert!(!s.dirty);
            command(&mut s, 0x4B00_0123, 0);
            command(&mut s, 0x7800_0000, 0);
            assert!(s.dirty);
            assert_eq!(word(&s, 0, 1), 0x000E_000E, "erasing");
            command(&mut s, 0xF000_0000, 1);
            assert_eq!(
                word(&s, 0, ERASE),
                0x008C_008C,
                "done, and still the status"
            );
            assert_eq!(s.read(0x2_0000, 0, ERASE), None);
            let sector = 2 * SECTOR..3 * SECTOR;
            for (i, &b) in s.data.iter().enumerate() {
                assert_eq!(b, if sector.contains(&i) { 0xFF } else { 0x0F }, "{i:X}h");
            }
            // Page 123h, then page 0, which wasn't erased.
            let page: Vec<u8> = (0..128).map(|i| i ^ 0xA5).collect();
            let mut t = ERASE;
            for n in [0x123, 0] {
                command(&mut s, 0xB400_0000, t);
                s.write(0, &page, t);
                assert_eq!(s.read(0, 5, t), Some(0xA0));
                command(&mut s, 0xA500_0000 | n, t);
                assert_eq!(word(&s, 0, t), 0x000D_000D, "programming");
                t += PROGRAM;
            }
            assert_eq!(s.data[0x123 * PAGE..0x124 * PAGE], page);
            assert_eq!(s.data[..2], [0xA5 & 0x0F, 0xA4 & 0x0F]);
            command(&mut s, 0xF000_0000, t);
            let at = match chip {
                Chip::Mx29l1100 => 0x123 * 64,
                Chip::Mx29l1101 => 0x123 * 128,
            };
            assert_eq!(s.read(at, 3, t), Some(page[3]));
            command(&mut s, 0x3C00_0000, t);
            command(&mut s, 0x7800_0000, t);
            assert!(s.data.iter().all(|&b| b == 0xFF));
            // Switched off while it was busy.
            s.power_cycle();
            assert_eq!(s.read(0, 0, 0), Some(0xFF));
        }
    }
}
