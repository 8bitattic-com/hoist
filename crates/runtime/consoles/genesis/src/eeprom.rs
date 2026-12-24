//! Serial EEPROMs on a two-wire bus, which some cartridges save to.
//!
//! The game drives a clock and a data line. Data changes while the clock is
//! low; a change while it is high starts (falling) or stops (rising) a
//! transfer. Each byte is 8 bits, highest first, and a ninth in which the
//! side that received it holds the line low.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// 128 bytes. Its first byte is the address: there is no device address.
    X24C01,
    /// 256 bytes.
    C24C02,
    /// 512 bytes, the address's upper bit in the device address.
    C24C04,
    /// 1 KiB.
    C24C08,
    /// 2 KiB.
    C24C16,
    /// 8 KiB, with a two-byte address.
    C24C64,
}

impl Kind {
    pub fn size(self) -> usize {
        match self {
            Kind::X24C01 => 128,
            Kind::C24C02 => 256,
            Kind::C24C04 => 512,
            Kind::C24C08 => 1024,
            Kind::C24C16 => 2048,
            Kind::C24C64 => 8192,
        }
    }

    /// Writes in one transfer wrap within a page of this many bytes.
    fn page(self) -> usize {
        match self {
            Kind::X24C01 => 4,
            Kind::C24C02 => 8,
            Kind::C24C04 | Kind::C24C08 | Kind::C24C16 => 16,
            Kind::C24C64 => 32,
        }
    }
}

/// What the next byte is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Idle,
    Device,
    AddressHigh,
    AddressLow,
    Write,
    Read,
}

pub struct Eeprom {
    kind: Kind,
    pub data: Vec<u8>,
    clock: bool,
    /// The line as the game drives it.
    line: bool,
    /// Whether the EEPROM holds the line low.
    low: bool,
    state: State,
    /// Bits of the current byte that have moved: the ninth is the answer.
    bits: u8,
    shift: u8,
    addr: usize,
    /// The contents changed. Whoever saves them clears it.
    pub dirty: bool,
}

impl Eeprom {
    pub fn new(kind: Kind) -> Eeprom {
        Eeprom {
            kind,
            data: vec![0xFF; kind.size()],
            clock: true,
            line: true,
            low: false,
            state: State::Idle,
            bits: 0,
            shift: 0,
            addr: 0,
            dirty: false,
        }
    }

    /// Start over, keeping the contents.
    pub fn reset(&mut self) {
        let data = std::mem::take(&mut self.data);
        *self = Eeprom {
            data,
            dirty: self.dirty,
            ..Eeprom::new(self.kind)
        };
    }

    /// The clock and data lines, as the game last drove them.
    pub fn lines(&self) -> (bool, bool) {
        (self.clock, self.line)
    }

    /// The data line's level.
    pub fn data_line(&self) -> bool {
        self.line && !self.low
    }

    /// Drive the lines.
    pub fn set(&mut self, clock: bool, line: bool) {
        let (was_clock, was_line) = (self.clock, self.line);
        self.clock = clock;
        self.line = line;
        if was_clock && clock && was_line != line {
            // Falling starts a transfer, rising stops it.
            self.state = match (line, self.kind) {
                (true, _) => State::Idle,
                (false, Kind::X24C01) => State::AddressLow,
                (false, _) => State::Device,
            };
            self.bits = 0;
            self.low = false;
        } else if self.state != State::Idle && was_clock != clock {
            if clock {
                self.rise(line);
            } else {
                self.fall();
            }
        }
    }

    /// The clock rises: the line's level is a bit.
    fn rise(&mut self, line: bool) {
        if self.bits < 8 {
            if self.state != State::Read {
                self.shift = self.shift << 1 | line as u8;
            }
            self.bits += 1;
            return;
        }
        // The ninth bit, which after a byte it sent is the game's.
        self.bits = 9;
        if self.state == State::Read && !self.low && line {
            // The game has had enough.
            self.state = State::Idle;
        }
    }

    /// The clock falls: the line may change.
    fn fall(&mut self) {
        match self.bits {
            8 => {
                if self.state == State::Read {
                    self.low = false;
                    self.advance();
                } else {
                    self.low = self.take();
                }
            }
            9 => {
                self.bits = 0;
                self.low = false;
                if self.state == State::Read {
                    self.shift = self.data[self.addr];
                    self.low = self.shift & 0x80 == 0;
                }
            }
            n if self.state == State::Read => self.low = self.shift << n & 0x80 == 0,
            _ => {}
        }
    }

    fn advance(&mut self) {
        self.addr = (self.addr + 1) % self.data.len();
    }

    /// A byte has come in. Returns whether to acknowledge it.
    fn take(&mut self) -> bool {
        let v = self.shift;
        let size = self.data.len();
        match self.state {
            State::Device => {
                if v >> 4 != 0b1010 {
                    self.state = State::Idle;
                    return false;
                }
                if self.kind != Kind::C24C64 {
                    let block = (v as usize >> 1 & 7) << 8;
                    self.addr = (block | self.addr & 0xFF) % size;
                }
                self.state = match (v & 1, self.kind) {
                    (1, _) => State::Read,
                    (_, Kind::C24C64) => State::AddressHigh,
                    _ => State::AddressLow,
                };
            }
            State::AddressHigh => {
                self.addr = ((v as usize) << 8 | self.addr & 0xFF) % size;
                self.state = State::AddressLow;
            }
            State::AddressLow if self.kind == Kind::X24C01 => {
                self.addr = v as usize >> 1;
                self.state = if v & 1 != 0 {
                    State::Read
                } else {
                    State::Write
                };
            }
            State::AddressLow => {
                self.addr = self.addr & !0xFF | v as usize;
                self.state = State::Write;
            }
            State::Write => {
                self.dirty |= self.data[self.addr] != v;
                self.data[self.addr] = v;
                let page = self.kind.page() - 1;
                self.addr = self.addr & !page | (self.addr + 1) & page;
            }
            State::Idle | State::Read => return false,
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn send(e: &mut Eeprom, v: u8) -> bool {
        for i in (0..8).rev() {
            let bit = v >> i & 1 != 0;
            e.set(false, bit);
            e.set(true, bit);
        }
        e.set(false, true);
        e.set(true, true);
        let ack = !e.data_line();
        e.set(false, true);
        ack
    }

    fn receive(e: &mut Eeprom, more: bool) -> u8 {
        let mut v = 0;
        for _ in 0..8 {
            e.set(false, true);
            e.set(true, true);
            v = v << 1 | e.data_line() as u8;
        }
        e.set(false, !more);
        e.set(true, !more);
        e.set(false, true);
        v
    }

    fn start(e: &mut Eeprom) {
        e.set(false, true);
        e.set(true, true);
        e.set(true, false);
        e.set(false, false);
    }

    fn stop(e: &mut Eeprom) {
        e.set(false, false);
        e.set(true, false);
        e.set(true, true);
    }

    #[test]
    fn writes_and_reads_back() {
        for (kind, at) in [
            (Kind::C24C08, vec![0xA4, 0x3E]),
            (Kind::C24C64, vec![0xA0, 2, 0x3E]),
        ] {
            let mut e = Eeprom::new(kind);
            start(&mut e);
            assert!(at.iter().all(|&b| send(&mut e, b)));
            assert!(send(&mut e, 0x5A) && send(&mut e, 0xA5));
            stop(&mut e);
            assert!(e.dirty);
            assert_eq!(e.data[0x23E..0x240], [0x5A, 0xA5]);
            start(&mut e);
            assert!(at.iter().all(|&b| send(&mut e, b)));
            start(&mut e);
            assert!(send(&mut e, at[0] | 1));
            assert_eq!(receive(&mut e, true), 0x5A);
            assert_eq!(receive(&mut e, false), 0xA5);
            stop(&mut e);
        }
    }

    #[test]
    fn x24c01_has_no_device_address() {
        let mut e = Eeprom::new(Kind::X24C01);
        start(&mut e);
        assert!(send(&mut e, 0x10 << 1) && send(&mut e, 0x77));
        stop(&mut e);
        assert_eq!(e.data[0x10], 0x77);
        start(&mut e);
        assert!(send(&mut e, 0x10 << 1 | 1));
        assert_eq!(receive(&mut e, false), 0x77);
    }

    #[test]
    fn other_devices_are_not_answered() {
        let mut e = Eeprom::new(Kind::C24C02);
        start(&mut e);
        assert!(!send(&mut e, 0x40));
    }
}
