//! Mega Drive cartridges: the header, the ROM and its banks, battery RAM,
//! serial EEPROMs, and the J-Cart's two controller ports.

use crate::eeprom::{Eeprom, Kind};
use hoist_util::crc32::crc32;

/// The CPU's 4 MiB of cartridge space is mapped in banks of this size.
pub const BANK: u32 = 0x8_0000;
/// The cartridge's space: a larger ROM moves its banks about in it.
pub const SPACE: u32 = 0x40_0000;
/// What compiled code runs on within, without asking which bank it is in.
pub const BLOCK: u32 = 0x2000;
/// The most bytes an instruction has.
const INSTRUCTION: u32 = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Region {
    /// 60 Hz, sold in Japan.
    Japan,
    /// 60 Hz, sold elsewhere.
    Americas,
    /// 50 Hz.
    Europe,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Header {
    pub title: String,
    /// The product code, such as `T-120096-50`.
    pub serial: String,
    pub region: Region,
    /// The sum of the ROM's words from 200, as the header gives it.
    pub checksum: u16,
    /// Battery RAM: its first and last address, and which bytes of each word
    /// it has.
    pub ram: Option<(u32, u32, Lanes)>,
}

/// Which bytes of a word an 8-bit or 16-bit memory answers for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lanes {
    Both,
    Even,
    Odd,
}

#[derive(Debug, PartialEq, Eq)]
pub enum CartError {
    NotMegaDrive,
}

impl std::fmt::Display for CartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("not a Mega Drive ROM")
    }
}

impl std::error::Error for CartError {}

fn word(rom: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([rom[at], rom[at + 1]])
}

fn long(rom: &[u8], at: usize) -> u32 {
    (word(rom, at) as u32) << 16 | word(rom, at + 2) as u32
}

/// The text at `at`, with a space for whatever isn't plain ASCII and its runs
/// of spaces made one.
fn text(rom: &[u8], at: usize, len: usize) -> String {
    let bytes = &rom[at..at + len];
    let plain: String = bytes
        .iter()
        .map(|&b| match b {
            0x20..=0x7E => b as char,
            _ => ' ',
        })
        .collect();
    plain.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Whether `rom` has a Mega Drive header.
pub fn is_mega_drive(rom: &[u8]) -> bool {
    rom.len() >= 0x200 && (&rom[0x100..0x104] == b"SEGA" || &rom[0x101..0x105] == b"SEGA")
}

impl Header {
    pub fn read(rom: &[u8]) -> Result<Header, CartError> {
        if !is_mega_drive(rom) {
            return Err(CartError::NotMegaDrive);
        }
        let mut title = text(rom, 0x150, 48);
        if title.is_empty() {
            title = text(rom, 0x120, 48);
        }
        // "GM T-120096-50": the product's kind, its number and its version.
        let serial = text(rom, 0x182, 12).replace(' ', "");
        let listed = RAM.iter().find(|(code, _)| serial.starts_with(code));
        let in_header = (&rom[0x1B0..0x1B2] == b"RA")
            .then(|| {
                let (start, end) = (long(rom, 0x1B4) & 0xFF_FFFF, long(rom, 0x1B8) & 0xFF_FFFF);
                let lanes = match rom[0x1B2] >> 3 & 3 {
                    2 => Lanes::Even,
                    3 => Lanes::Odd,
                    _ => Lanes::Both,
                };
                (start & !1, end | 1, lanes)
            })
            .filter(|&(start, end, _)| (0x20_0000..0x40_0000).contains(&start) && end > start);
        let ram = listed
            .map(|&(_, end)| (0x20_0000, end, Lanes::Odd))
            .or(in_header);
        Ok(Header {
            title,
            region: region(&rom[0x1F0..0x200], &serial),
            serial,
            checksum: word(rom, 0x18E),
            ram,
        })
    }
}

/// The console to run a game on, from the countries its header lists: the
/// Americas' if it was sold there, as most games were made for 60 Hz.
fn region(field: &[u8], serial: &str) -> Region {
    // Europe's releases of a game that has others have product codes ending
    // in 50, whatever countries the header still lists.
    if serial.ends_with("-50") {
        return Region::Europe;
    }
    let listed: Vec<u8> = field
        .iter()
        .take(3)
        .copied()
        .filter(|b| *b > b' ')
        .collect();
    // Later games have one hexadecimal digit, with a bit for each console.
    let bits = match listed[..] {
        [b @ b'0'..=b'9'] => b - b'0',
        [b @ (b'A' | b'B' | b'C' | b'D' | b'F')] => b - b'A' + 10,
        _ => {
            let has = |c: u8| listed.contains(&c) as u8;
            has(b'J') | has(b'U') << 2 | has(b'E') << 3
        }
    };
    if bits & 4 != 0 || bits & 0xF == 0 {
        Region::Americas
    } else if bits & 1 != 0 {
        Region::Japan
    } else {
        Region::Europe
    }
}

/// How a cartridge's serial EEPROM is wired: the address and data bit of
/// each of its lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Wiring {
    kind: Kind,
    /// The addresses the lines are at, first and last.
    range: (u32, u32),
    clock: (u32, u8),
    data_in: (u32, u8),
    data_out: (u32, u8),
    /// A byte written to an even address reaches the lines too.
    even: bool,
}

impl Wiring {
    /// The same with another EEPROM.
    const fn with(self, kind: Kind) -> Wiring {
        Wiring { kind, ..self }
    }
}

/// Sega's own boards.
const SEGA: Wiring = Wiring {
    kind: Kind::X24C01,
    range: (0x20_0000, 0x3F_FFFF),
    clock: (0x20_0001, 1),
    data_in: (0x20_0001, 0),
    data_out: (0x20_0001, 0),
    even: false,
};
/// Electronic Arts'.
const EA: Wiring = Wiring {
    kind: Kind::X24C01,
    range: (0x20_0000, 0x3F_FFFF),
    clock: (0x20_0001, 6),
    data_in: (0x20_0001, 7),
    data_out: (0x20_0001, 7),
    even: false,
};
/// Acclaim's 16 Mbit board.
const ACCLAIM: Wiring = Wiring {
    kind: Kind::C24C02,
    range: (0x20_0000, 0x3F_FFFF),
    clock: (0x20_0001, 1),
    data_in: (0x20_0001, 0),
    data_out: (0x20_0001, 1),
    even: false,
};
/// Acclaim's 32 Mbit board.
const ACCLAIM_LARGE: Wiring = Wiring {
    kind: Kind::C24C02,
    range: (0x20_0000, 0x3F_FFFF),
    clock: (0x20_0000, 0),
    data_in: (0x20_0001, 0),
    data_out: (0x20_0001, 0),
    even: false,
};
/// Codemasters'.
const CODEMASTERS: Wiring = Wiring {
    kind: Kind::C24C08,
    range: (0x30_0000, 0x3F_FFFF),
    clock: (0x30_0001, 1),
    data_in: (0x30_0001, 0),
    data_out: (0x38_0001, 7),
    even: true,
};

/// The boards with an EEPROM, by product code: nothing in the header says
/// how one is wired.
const EEPROMS: &[(&str, Wiring)] = &[
    ("00001211-00", SEGA),                          // Sports Talk Baseball
    ("00004076-00", SEGA),                          // Honoo no Toukyuuji Dodge Danpei
    ("G-4060", SEGA),                               // Wonder Boy in Monster World
    ("G-4524", SEGA),                               // Ninja Burai Densetsu
    ("G-5538", SEGA),                               // Greatest Heavyweights (Japan)
    ("MK-1215", SEGA),                              // Evander Holyfield's Boxing
    ("MK-1228", SEGA),                              // Greatest Heavyweights (Americas)
    ("PR-1993", SEGA),                              // Greatest Heavyweights (Europe)
    ("T-12046", SEGA),                              // Mega Man: The Wily Wars
    ("T-12053", SEGA),                              // Rockman Mega World
    ("T-50176", EA),                                // Rings of Power
    ("T-50396", EA),                                // NHLPA Hockey 93
    ("T-50446", EA),                                // John Madden Football 93
    ("T-50516", EA),                                // John Madden Football 93, Championship Edition
    ("T-50606", EA),                                // Bill Walsh College Football
    ("T-081326", ACCLAIM),                          // NBA Jam
    ("T-81033", ACCLAIM),                           // NBA Jam (Japan)
    ("T-081276", ACCLAIM_LARGE),                    // NFL Quarterback Club
    ("T-81406", ACCLAIM_LARGE.with(Kind::C24C04)),  // NBA Jam Tournament Edition
    ("T-081586", ACCLAIM_LARGE.with(Kind::C24C16)), // NFL Quarterback Club 96
    ("T-81476", ACCLAIM_LARGE.with(Kind::C24C64)),  // Frank Thomas Big Hurt Baseball
    ("T-81576", ACCLAIM_LARGE.with(Kind::C24C64)),  // College Slam
    ("T-120106", CODEMASTERS),                      // Brian Lara Cricket
    ("T-120096", CODEMASTERS),                      // Micro Machines 2
    ("T-120146", CODEMASTERS.with(Kind::C24C64)),   // Brian Lara Cricket 96, Shane Warne Cricket
];

/// Product codes of the cartridges with two controller ports on them.
const J_CARTS: &[&str] = &[
    "T-120066", // Pete Sampras Tennis
    "T-120096", // Micro Machines 2
    "T-123456", // Pete Sampras Tennis 96
];

/// J-Carts without a product code, by the ROM's CRC-32, and their EEPROMs.
const UNCODED_J_CARTS: &[(u32, Option<Kind>)] = &[
    (0xB3AB_B15E, Some(Kind::C24C08)), // Micro Machines Military
    (0x7492_B1DE, Some(Kind::C24C16)), // Micro Machines Turbo Tournament 96
    (0x2331_9D0D, Some(Kind::C24C16)), // The same, version 1.1
    (0x4A9C_62F9, None),               // Super Skidmarks
    (0xA61A_0F0C, None),               // Super Skidmarks (prototype)
];

/// Battery RAM the header leaves out or has wrong, by product code: its last
/// address. It starts at 200001, on the odd bytes. Where the size isn't sure,
/// it is the 32 KiB of the largest chip used: a game only sees more than it
/// asks for.
const RAM: &[(&str, u32)] = &[
    ("ACLD007", 0x20_0FFF),  // Winter Challenge
    ("ACLD012", 0x20_FFFF),  // HardBall III
    ("T-26013", 0x20_3FFF),  // Psy-O-Blade
    ("T-50086", 0x20_3FFF),  // PGA Tour Golf
    ("T-50166", 0x20_FFFF),  // Might and Magic: Gates to Another World
    ("T-50286", 0x20_3FFF),  // Buck Rogers: Countdown to Doomsday
    ("T-172026", 0x20_FFFF), // Triple Play 96
    ("T-172116", 0x20_FFFF), // Triple Play: Gold Edition
    ("T-172196", 0x20_FFFF), // Madden NFL 98
];

/// Product codes of the cartridges whose battery RAM is always over the ROM,
/// with no switch. Dumps of them have a save where it is.
const NO_SWITCH: &[&str] = &["T-172026", "T-172116"];

/// What a 512 KiB bank of the cartridge's space reaches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Slot {
    /// ROM, from this offset.
    Rom(u32),
    /// ROM with something else over part of it.
    Mixed(u32),
}

pub struct Cartridge {
    pub header: Header,
    /// Padded so that every address of the cartridge's space has a byte: a
    /// power of two long.
    rom: Vec<u8>,
    /// How much of it is the image's.
    pub rom_len: usize,
    slots: [Slot; 8],
    /// The bank in each slot, in units of [`BANK`].
    banks: [u8; 8],
    pub ram: Vec<u8>,
    /// What the game saves to is over the ROM.
    ram_on: bool,
    ram_locked: bool,
    /// The addresses `ram` answers at, first and last.
    ram_range: (u32, u32),
    /// Nothing turns `ram` off.
    ram_fixed: bool,
    eeprom: Option<(Wiring, Eeprom)>,
    pub j_cart: bool,
    /// The level of the J-Cart ports' TH lines.
    j_th: bool,
    ram_dirty: bool,
}

impl Cartridge {
    pub fn new(image: &[u8]) -> Result<Cartridge, CartError> {
        Cartridge::of(image, crc32(image))
    }

    /// The cartridge whose ROM has the CRC-32 `crc`.
    fn of(image: &[u8], crc: u32) -> Result<Cartridge, CartError> {
        let header = Header::read(image)?;
        let mut rom = image.to_vec();
        rom.resize(image.len().next_power_of_two().max(BANK as usize), 0xFF);
        // An image short of a bank repeats, as its unused address lines do
        // nothing.
        let len = image.len().next_power_of_two();
        for at in (len..rom.len()).step_by(len) {
            rom.copy_within(0..len, at);
        }
        let coded = |code: &str| header.serial.starts_with(code);
        let uncoded = UNCODED_J_CARTS.iter().find(|(c, _)| *c == crc);
        let wiring = match uncoded {
            Some((_, kind)) => kind.map(|kind| CODEMASTERS.with(kind)),
            None => EEPROMS.iter().find(|(c, _)| coded(c)).map(|(_, w)| *w),
        };
        let eeprom = wiring.map(|w| (w, Eeprom::new(w.kind)));
        let ram = match header.ram {
            Some((start, end, lanes)) if eeprom.is_none() => {
                let bytes = (end - start + 1).min(0x1_0000) as usize;
                vec![
                    0xFF;
                    if lanes == Lanes::Both {
                        bytes
                    } else {
                        bytes / 2
                    }
                ]
            }
            _ => Vec::new(),
        };
        let j_cart = uncoded.is_some() || J_CARTS.iter().any(|code| coded(code));
        // Past the end of a ROM too small to need the space, nothing else
        // answers, so nothing tells the RAM's addresses from the ones above:
        // Barkley: Shut Up and Jam 2 saves at 230001, its header says 200001.
        let ram_range = match header.ram {
            Some((start, ..)) if !j_cart && image.len() as u32 <= start => (start, 0x3F_FFFF),
            Some((start, end, _)) => (start, end),
            None => (0, 0),
        };
        let ram_fixed = NO_SWITCH.iter().any(|code| coded(code));
        let mut cart = Cartridge {
            rom,
            rom_len: image.len(),
            slots: [Slot::Rom(0); 8],
            banks: std::array::from_fn(|n| n as u8),
            ram,
            ram_on: false,
            ram_locked: false,
            ram_range,
            ram_fixed,
            eeprom,
            j_cart,
            j_th: true,
            ram_dirty: false,
            header,
        };
        cart.reset();
        Ok(cart)
    }

    /// The kind and size of what the cartridge saves to.
    pub fn save(&self) -> Option<(&'static str, usize)> {
        match &self.eeprom {
            Some((_, e)) => Some(("eeprom", e.data.len())),
            None if !self.ram.is_empty() => Some(("cart_ram", self.ram.len())),
            None => None,
        }
    }

    pub fn save_mut(&mut self) -> &mut [u8] {
        match &mut self.eeprom {
            Some((_, e)) => &mut e.data,
            None => &mut self.ram,
        }
    }

    /// Whether the save changed since this was last asked.
    pub fn take_dirty(&mut self) -> bool {
        match &mut self.eeprom {
            Some((_, e)) => std::mem::take(&mut e.dirty),
            None => std::mem::take(&mut self.ram_dirty),
        }
    }

    /// Start over, as with the console's reset, keeping the save and its
    /// place in memory.
    pub fn reset(&mut self) {
        self.banks = std::array::from_fn(|n| n as u8);
        // A game too small to need the space has its save always there.
        let start = match (&self.eeprom, self.header.ram) {
            (Some((w, _)), _) => w.range.0,
            (None, Some((start, ..))) => start,
            (None, None) => 0,
        };
        self.ram_on = self.ram_fixed || self.rom_len as u32 <= start;
        self.ram_locked = false;
        self.j_th = true;
        if let Some((_, e)) = &mut self.eeprom {
            e.reset();
        }
        self.map();
    }

    /// Work out [`Cartridge::slots`].
    fn map(&mut self) {
        for n in 0..8 {
            let rom = (self.banks[n] as u32 * BANK) & (self.rom.len() as u32 - 1);
            let (first, last) = (n as u32 * BANK, (n as u32 + 1) * BANK - 1);
            let over = |start: u32, end: u32| start <= last && end >= first;
            let (start, end) = self.ram_range;
            let ram = self.ram_on && !self.ram.is_empty() && over(start, end);
            let eeprom =
                matches!(&self.eeprom, Some((w, _)) if self.ram_on && over(w.range.0, w.range.1));
            self.slots[n] = if ram || eeprom || self.j_cart && first >= 0x30_0000 {
                Slot::Mixed(rom)
            } else {
                Slot::Rom(rom)
            };
        }
    }

    /// The bank of ROM that `addr`, in the cartridge's space, reaches, or
    /// `None` where something else may answer: anywhere in the same
    /// [`BLOCK`], as compiled code runs on within one.
    #[inline]
    pub fn bank(&self, addr: u32) -> Option<u32> {
        match self.slots[(addr >> 19) as usize & 7] {
            Slot::Rom(base) => Some(base / BANK),
            Slot::Mixed(base) => self.only_rom(addr).then_some(base / BANK),
        }
    }

    /// Whether only the ROM answers in the block at `addr`, and to the last
    /// instruction there, which can end past it.
    fn only_rom(&self, addr: u32) -> bool {
        let first = addr & !(BLOCK - 1);
        let last = first + BLOCK - 1 + INSTRUCTION;
        let clear = |(start, end): (u32, u32)| last < start || first > end;
        let ram = self.ram_on && !self.ram.is_empty();
        let eeprom = self.eeprom.as_ref().filter(|_| self.ram_on);
        (!ram || clear(self.ram_range))
            && eeprom.is_none_or(|(w, _)| clear((w.range.0.min(w.data_out.0) & !1, w.range.1)))
            && (!self.j_cart || last < 0x38_0000)
    }

    /// Whether the instruction of `len` bytes at `addr` goes on in the next
    /// slot of a cartridge that moves banks: what it is then depends on
    /// both.
    pub fn splits(&self, addr: u32, len: u32) -> bool {
        self.rom_len > SPACE as usize && addr % BANK + len > BANK
    }

    /// The whole ROM, padded.
    pub fn rom(&self) -> &[u8] {
        &self.rom
    }

    /// Read the word at `addr`, which is even and in the cartridge's space.
    /// `j_pads` has the lines of the J-Cart's two controllers for a level of
    /// TH.
    #[inline]
    pub fn read(&self, addr: u32, j_pads: impl Fn(bool) -> [u8; 2]) -> u16 {
        match self.slots[(addr >> 19) as usize & 7] {
            Slot::Rom(base) => self.rom_word(base + (addr & (BANK - 1))),
            Slot::Mixed(base) => self.read_mixed(base, addr, j_pads),
        }
    }

    #[inline]
    fn rom_word(&self, at: u32) -> u16 {
        let at = at as usize & (self.rom.len() - 1) & !1;
        u16::from_be_bytes([self.rom[at], self.rom[at + 1]])
    }

    fn ram_at(&self, addr: u32) -> Option<(usize, Lanes)> {
        let (.., lanes) = self.header.ram?;
        let (start, end) = self.ram_range;
        if !self.ram_on || self.ram.is_empty() || !(start..=end).contains(&addr) {
            return None;
        }
        let at = (addr - start) as usize;
        let at = if lanes == Lanes::Both { at } else { at / 2 };
        Some((at % self.ram.len(), lanes))
    }

    fn read_mixed(&self, base: u32, addr: u32, j_pads: impl Fn(bool) -> [u8; 2]) -> u16 {
        if let Some((at, lanes)) = self.ram_at(addr) {
            return match lanes {
                Lanes::Both => {
                    let low = self.ram[(at + 1) % self.ram.len()];
                    u16::from_be_bytes([self.ram[at], low])
                }
                Lanes::Even => (self.ram[at] as u16) << 8 | 0xFF,
                Lanes::Odd => 0xFF00 | self.ram[at] as u16,
            };
        }
        let mut v = None;
        if self.j_cart && addr >= 0x38_0000 {
            let [low, high] = j_pads(self.j_th);
            let th = (self.j_th as u16) << 6;
            v = Some((high as u16) << 8 | low as u16 | th);
        }
        if let Some((w, e)) = &self.eeprom
            && self.ram_on
            && (w.data_out.0 & !1..=w.range.1).contains(&addr)
        {
            v = Some(v.unwrap_or(0) | (e.data_line() as u16) << w.data_out.1);
        }
        v.unwrap_or_else(|| self.rom_word(base + (addr & (BANK - 1))))
    }

    /// Write to the cartridge's space: the word at `addr`, or the one byte
    /// of it that `byte` names (0 the upper), which the CPU puts on both
    /// halves of the bus.
    pub fn write(&mut self, addr: u32, value: u16, byte: Option<u32>) {
        if let Slot::Rom(_) = self.slots[(addr >> 19) as usize & 7] {
            return;
        }
        let addr = addr & !1;
        let (upper, lower) = (byte != Some(1), byte != Some(0));
        if let Some((at, lanes)) = self.ram_at(addr) {
            if self.ram_locked {
                return;
            }
            let [high, low] = value.to_be_bytes();
            if upper && lanes != Lanes::Odd {
                self.ram[at] = high;
            }
            if lower && lanes != Lanes::Even {
                let at = if lanes == Lanes::Both { at + 1 } else { at };
                let len = self.ram.len();
                self.ram[at % len] = low;
            }
            self.ram_dirty = true;
            return;
        }
        if self.j_cart && addr >= 0x38_0000 && lower {
            self.j_th = value & 1 != 0;
        }
        if let Some((w, e)) = &mut self.eeprom
            && self.ram_on
            && (w.range.0..=w.range.1).contains(&addr)
            && !(self.j_cart && addr >= 0x38_0000)
        {
            let (mut clock, mut data) = e.lines();
            let line = |(at, bit): (u32, u8)| {
                let odd = at & 1 != 0;
                let seen = if odd { lower || w.even } else { upper };
                let shift = if odd { bit } else { bit + 8 };
                seen.then_some(value >> shift & 1 != 0)
            };
            clock = line(w.clock).unwrap_or(clock);
            data = line(w.data_in).unwrap_or(data);
            e.set(clock, data);
        }
    }

    /// Write to the registers at `A130F1`-`A130FF`: battery RAM's switch, and
    /// the bank of each slot but the first.
    pub fn write_register(&mut self, addr: u32, value: u8) {
        match addr & 0xFF {
            0xF1 if self.ram_fixed => return,
            0xF1 => {
                self.ram_on = value & 1 != 0;
                self.ram_locked = value & 2 != 0;
            }
            n @ 0xF3..=0xFF if n & 1 != 0 => self.banks[(n as usize & 0xF) / 2] = value & 0x3F,
            _ => return,
        }
        self.map();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An image of `len` bytes with a header, in which each word past it
    /// tells its bank.
    pub fn image(len: usize, serial: &str, countries: &str) -> Vec<u8> {
        let mut rom: Vec<u8> = (0..len).map(|i| (i / BANK as usize) as u8).collect();
        rom[0x100..0x200].fill(b' ');
        rom[0x100..0x110].copy_from_slice(b"SEGA MEGA DRIVE ");
        rom[0x150..0x155].copy_from_slice(b"A   B");
        rom[0x180..0x183].copy_from_slice(b"GM ");
        rom[0x183..0x183 + serial.len()].copy_from_slice(serial.as_bytes());
        rom[0x1F0..0x1F0 + countries.len()].copy_from_slice(countries.as_bytes());
        rom
    }

    fn none(_: bool) -> [u8; 2] {
        [0; 2]
    }

    #[test]
    fn reads_the_header() {
        let h = Header::read(&image(0x1000, "T-120096-50", "JUE")).unwrap();
        assert_eq!(
            (h.title.as_str(), h.serial.as_str()),
            ("A B", "T-120096-50")
        );
        assert_eq!(h.region, Region::Europe);
        let region = |s| Header::read(&image(0x1000, "1", s)).unwrap().region;
        assert_eq!(region("JUE"), Region::Americas);
        assert_eq!(region("E"), Region::Europe);
        assert_eq!(region("J"), Region::Japan);
        assert_eq!(region("F"), Region::Americas);
        assert_eq!(region("8"), Region::Europe);
        assert_eq!(Header::read(&[0; 0x200]), Err(CartError::NotMegaDrive));
    }

    #[test]
    fn banks_a_large_rom() {
        let mut c = Cartridge::new(&image(10 * BANK as usize, "1", "J")).unwrap();
        assert_eq!(c.read(0x38_0000, none), 0x0707);
        c.write_register(0xA1_30FF, 9);
        assert_eq!(c.read(0x38_0000, none), 0x0909);
        assert_eq!(c.bank(0x38_0000), Some(9));
        c.reset();
        assert_eq!(c.read(0x38_0000, none), 0x0707);
    }

    #[test]
    fn small_roms_repeat() {
        let mut rom = image(0x1000, "1", "J");
        rom[0xFFE] = 0x5A;
        let c = Cartridge::new(&rom).unwrap();
        assert_eq!(c.read(0x1FFE, none), 0x5A00);
        assert_eq!(c.read(0x3F_FFFE, none), 0x5A00);
    }

    #[test]
    fn battery_ram_switches_over_the_rom() {
        let mut rom = image(5 * BANK as usize, "1", "J");
        rom[0x1B0..0x1B4].copy_from_slice(&[b'R', b'A', 0xF8, 0x20]);
        rom[0x1B4..0x1BC].copy_from_slice(&[0, 0x20, 0, 1, 0, 0x20, 0x3F, 0xFF]);
        let mut c = Cartridge::new(&rom).unwrap();
        assert_eq!(c.save(), Some(("cart_ram", 0x2000)));
        c.write(0x20_0002, 0x1234, None);
        assert_eq!(c.read(0x20_0002, none), 0x0404);
        c.write_register(0xA1_30F1, 1);
        c.write(0x20_0002, 0x1234, None);
        assert_eq!(c.read(0x20_0002, none), 0xFF34);
        assert_eq!(c.save_mut()[1], 0x34);
        // Code elsewhere in the slot is still the ROM's.
        assert_eq!(c.bank(0x20_0000), None);
        assert_eq!(c.bank(0x20_3FFE), None);
        assert_eq!(c.bank(0x20_4000), Some(4));
        assert_eq!(c.bank(0x27_FFFE), Some(4));
        c.write_register(0xA1_30F1, 3);
        c.write(0x20_0002, 0x7878, Some(1));
        assert_eq!(c.save_mut()[1], 0x34);
    }

    /// An image whose header has battery RAM on the odd bytes up to `last`.
    fn with_ram(len: usize, serial: &str, last: u32) -> Vec<u8> {
        let mut rom = image(len, serial, "U");
        rom[0x1B0..0x1B4].copy_from_slice(&[b'R', b'A', 0xF8, 0x20]);
        rom[0x1B4..0x1B8].copy_from_slice(&0x20_0001u32.to_be_bytes());
        rom[0x1B8..0x1BC].copy_from_slice(&last.to_be_bytes());
        rom
    }

    #[test]
    fn battery_ram_repeats_past_a_small_rom() {
        let mut c = Cartridge::new(&with_ram(0x20_0000, "T-119186-00", 0x20_0FFF)).unwrap();
        assert_eq!(c.save(), Some(("cart_ram", 0x800)));
        for at in [0x23_0000, 0x3F_F000] {
            c.write(at, at as u16 >> 8, Some(1));
            assert_eq!(c.read(0x20_0000, none), 0xFF00 | (at as u16 >> 8));
            assert_eq!(c.read(at, none), c.read(0x20_0000, none));
        }
        assert_eq!(c.read(0x1F_FFFE, none), 0x0303);
        // Over a larger ROM, only where the header says.
        let mut c = Cartridge::new(&with_ram(0x28_0000, "1", 0x20_0FFF)).unwrap();
        c.write_register(0xA1_30F1, 1);
        c.write(0x20_1000, 0x1234, None);
        assert_eq!(c.read(0x20_1000, none), 0x0404);
        assert_eq!(c.read(0x20_0000, none), 0xFFFF);
    }

    #[test]
    fn battery_ram_without_a_switch_is_always_there() {
        for code in ["T-172026-00", "T-172116-00"] {
            let mut c = Cartridge::new(&image(0x40_0000, code, "U")).unwrap();
            assert_eq!(c.save(), Some(("cart_ram", 0x8000)));
            for off in [false, true] {
                if off {
                    c.write_register(0xA1_30F1, 2);
                }
                c.write(0x20_FFFE, 0x1234 + off as u16, None);
                assert_eq!(c.read(0x20_FFFE, none), 0xFF34 + off as u16);
                assert_eq!(c.read(0x21_0000, none), 0x0404);
            }
            c.reset();
            assert_eq!(c.read(0x20_FFFE, none), 0xFF35);
        }
    }

    #[test]
    fn j_cart_has_two_ports() {
        let mut c = Cartridge::new(&image(0x10_0000, "T-120096-50", "JUE")).unwrap();
        let pads = |th: bool| if th { [0x3F, 0x3E] } else { [0x33, 0x32] };
        assert_eq!(c.read(0x38_FFFE, pads) & 0x3F7F, 0x3E7F);
        c.write(0x38_FFFE, 0, None);
        assert_eq!(c.read(0x38_FFFE, pads) & 0x3F7F, 0x3233);
        assert_eq!(c.save(), Some(("eeprom", 1024)));
    }

    #[test]
    fn listed_cartridges_have_what_their_header_leaves_out() {
        for (code, len, bytes) in [
            ("ACLD007-00", 0x10_0000, 0x800),
            ("T-50086-00", 0x10_0000, 0x2000),
            ("ACLD012-00", 0x20_0000, 0x8000),
            ("T-50166-01", 0xC_0000, 0x8000),
            ("T-172196-00", 0x20_0000, 0x8000),
        ] {
            let mut c = Cartridge::new(&image(len, code, "UE")).unwrap();
            assert_eq!(c.save(), Some(("cart_ram", bytes)));
            c.write(0x20_0002, 0x1234, None);
            assert_eq!(c.read(0x20_0002, none), 0xFF34);
        }
        let pads = |_: bool| [0x3F, 0x3E];
        let uncoded = image(0x20_0000, "00000000-00", "E");
        assert_eq!(Cartridge::new(&uncoded).unwrap().save(), None);
        for &(crc, kind) in UNCODED_J_CARTS {
            let c = Cartridge::of(&uncoded, crc).unwrap();
            assert_eq!(c.save(), kind.map(|k| ("eeprom", k.size())));
            assert_eq!(c.read(0x38_FFFE, pads) & 0x3F7F, 0x3E7F);
        }
    }
}
