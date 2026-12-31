//! The S-3511 real-time clock some cartridges have, on the ROM's pins: a
//! clock line, a data line and a chip select. It keeps the date and time in
//! decimal digits; games read and set them a bit at a time.

use crate::machine::CPU_HZ;

/// Bytes of a saved clock.
pub const STATE_SIZE: usize = 24;
/// The version of its layout, as a save slot.
pub const STATE_VERSION: u32 = 1;

const SCK: u8 = 1;
const SIO: u8 = 2;
const CS: u8 = 4;

/// Registers, as in a command.
const RESET: u8 = 0;
const STATUS: u8 = 1;
const DATE_TIME: u8 = 2;
const TIME: u8 = 3;

/// The status register: show 24 hours, and the bits a game can set.
const HOURS_24: u8 = 0x40;
const STATUS_BITS: u8 = 0x6A;

#[derive(Debug, Clone)]
pub struct Rtc {
    /// The time it shows, in seconds since 1970 at midnight, and the cycles
    /// into the next second.
    pub seconds: i64,
    cycles: u32,
    /// The wall clock when the host last gave it, in Unix seconds.
    wall: Option<i64>,
    status: u8,
    /// Changed other than by time passing, since the host last looked.
    pub dirty: bool,
    pins: u8,
    /// The byte being sent or received, its bits done, and the bytes done
    /// since the command.
    shift: u8,
    bits: u8,
    bytes: usize,
    command: Option<u8>,
    data: [u8; 7],
    /// The level it drives the data line with.
    out: bool,
}

impl Default for Rtc {
    fn default() -> Self {
        Rtc {
            // Without a host's clock: the start of 2000, as after its battery.
            seconds: 946_684_800,
            cycles: 0,
            wall: None,
            status: HOURS_24,
            dirty: false,
            pins: 0,
            shift: 0,
            bits: 0,
            bytes: 0,
            command: None,
            data: [0; 7],
            out: true,
        }
    }
}

fn bcd(v: i64) -> u8 {
    (v / 10 % 10 * 16 + v % 10) as u8
}

fn from_bcd(v: u8) -> i64 {
    (v >> 4) as i64 * 10 + (v & 15) as i64
}

/// The date of day `days` since 1970: year, month, day.
fn date(days: i64) -> (i64, i64, i64) {
    // Years start in March, in eras of 400.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + (month <= 2) as i64;
    (year, month, doy - (153 * mp + 2) / 5 + 1)
}

fn days(year: i64, month: i64, day: i64) -> i64 {
    let y = year - (month <= 2) as i64;
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

impl Rtc {
    /// `cycles` of the console's clock pass.
    pub fn tick(&mut self, cycles: u32) {
        self.cycles += cycles;
        let s = self.cycles / CPU_HZ;
        self.cycles %= CPU_HZ;
        self.seconds += s as i64;
        if let Some(w) = &mut self.wall {
            *w += s as i64;
        }
    }

    /// The host's clock says `now`: catch up with the time since it was last
    /// given. A clock that never ran starts from it.
    pub fn catch_up(&mut self, now: i64) {
        match self.wall {
            Some(then) if now > then => self.seconds += now - then,
            Some(_) => return,
            None => self.seconds = now,
        }
        self.wall = Some(now);
        self.dirty = true;
    }

    pub fn to_bytes(&self) -> [u8; STATE_SIZE] {
        let mut b = [0; STATE_SIZE];
        b[0] = 1;
        b[1] = self.status;
        b[8..16].copy_from_slice(&self.seconds.to_le_bytes());
        b[16..24].copy_from_slice(&self.wall.unwrap_or(-1).to_le_bytes());
        b
    }

    /// Take in a saved clock; the next [`Rtc::catch_up`] adds the time since.
    pub fn load(&mut self, b: &[u8; STATE_SIZE]) {
        if b[0] != 1 {
            return;
        }
        let word = |at: usize| i64::from_le_bytes(b[at..at + 8].try_into().unwrap_or_default());
        self.status = b[1] & STATUS_BITS;
        self.seconds = word(8);
        self.wall = (word(16) >= 0).then(|| word(16));
    }

    /// The date and time, as its register holds them: year, month, day, day
    /// of the week, hour, minute, second.
    fn now(&self) -> [u8; 7] {
        let day = self.seconds.div_euclid(86_400);
        let s = self.seconds.rem_euclid(86_400);
        let (y, m, d) = date(day);
        let hour = s / 3600;
        let pm = if hour >= 12 { 0x80 } else { 0 };
        let hour = if self.status & HOURS_24 != 0 {
            bcd(hour)
        } else {
            bcd(hour % 12) | pm
        };
        [
            bcd(y.rem_euclid(100)),
            bcd(m),
            bcd(d),
            (day + 4).rem_euclid(7) as u8,
            hour,
            bcd(s / 60 % 60),
            bcd(s % 60),
        ]
    }

    fn set(&mut self, date_too: bool) {
        let d = &self.data;
        let mut day = self.seconds.div_euclid(86_400);
        if date_too {
            day = days(2000 + from_bcd(d[0]), from_bcd(d[1]), from_bcd(d[2]));
        }
        let t = if date_too { &d[4..7] } else { &d[..3] };
        let mut hour = from_bcd(t[0] & 0x3F);
        if self.status & HOURS_24 == 0 {
            hour = hour % 12 + if t[0] & 0x80 != 0 { 12 } else { 0 };
        }
        self.seconds = day * 86_400 + hour * 3600 + from_bcd(t[1]) * 60 + from_bcd(t[2]);
        self.cycles = 0;
        self.dirty = true;
    }

    /// Bytes that follow a command, by its register.
    fn length(register: u8) -> usize {
        match register {
            STATUS => 1,
            DATE_TIME => 7,
            TIME => 3,
            _ => 0,
        }
    }

    /// The levels it gives the pins it drives.
    pub fn output(&self) -> u8 {
        if self.out { SIO } else { 0 }
    }

    /// The console drives the pins `outputs` to `pins`.
    pub fn drive(&mut self, pins: u8, outputs: u8) {
        let before = std::mem::replace(&mut self.pins, pins);
        if pins & CS == 0 {
            self.command = None;
            self.bits = 0;
            self.bytes = 0;
            self.out = true;
            return;
        }
        if before & CS == 0 {
            return;
        }
        let rises = pins & SCK != 0 && before & SCK == 0;
        let falls = pins & SCK == 0 && before & SCK != 0;
        match self.command {
            // Sending: the bit changes as the clock falls.
            Some(c) if c & 1 != 0 => {
                if falls && self.bytes < Self::length(c >> 1 & 7) {
                    self.out = self.data[self.bytes] >> self.bits & 1 != 0;
                    self.bits += 1;
                    if self.bits == 8 {
                        self.bits = 0;
                        self.bytes += 1;
                    }
                }
            }
            // Receiving: the bit is taken as it rises.
            _ if rises => {
                let bit = pins & SIO & outputs != 0;
                self.shift = self.shift >> 1 | (bit as u8) << 7;
                self.bits += 1;
                if self.bits == 8 {
                    self.bits = 0;
                    self.received(self.shift);
                }
            }
            _ => {}
        }
    }

    fn received(&mut self, byte: u8) {
        let Some(command) = self.command else {
            // The command comes highest bit first; data comes lowest first.
            // It is 0110, the register, and 1 to read.
            let command = byte.reverse_bits();
            if command >> 4 != 6 {
                return;
            }
            self.command = Some(command);
            self.bytes = 0;
            let now = self.now();
            match command >> 1 & 7 {
                RESET => {
                    self.status = 0;
                    self.seconds = days(2000, 1, 1) * 86_400;
                    self.dirty = true;
                }
                DATE_TIME => self.data = now,
                STATUS => self.data[0] = self.status,
                TIME => self.data[..3].copy_from_slice(&now[4..]),
                _ => {}
            }
            return;
        };
        let register = command >> 1 & 7;
        let length = Self::length(register);
        if self.bytes >= length {
            return;
        }
        self.data[self.bytes] = byte;
        self.bytes += 1;
        if self.bytes == length {
            match register {
                DATE_TIME => self.set(true),
                STATUS => {
                    self.status = byte & STATUS_BITS;
                    self.dirty = true;
                }
                _ => self.set(false),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        assert_eq!(date(0), (1970, 1, 1));
        assert_eq!(days(2000, 1, 1), 10_957);
        for d in (0..40_000).step_by(13) {
            let (y, m, day) = date(d);
            assert_eq!(days(y, m, day), d);
        }
    }

    /// A saved clock, as every module of version 1 has it.
    #[test]
    fn a_saved_clocks_layout() {
        let saved = [
            1, 0x40, 0, 0, 0, 0, 0, 0, // the status register
            0x08, 0x07, 0x06, 0x05, 0, 0, 0, 0, // the clock, in seconds since 1970
            0x04, 0x03, 0x02, 0x01, 0, 0, 0, 0, // the host's then
        ];
        let mut rtc = Rtc::default();
        rtc.load(&saved);
        assert_eq!((rtc.status, rtc.seconds), (0x40, 0x0506_0708));
        assert_eq!(rtc.wall, Some(0x0102_0304));
        assert_eq!((STATE_VERSION, rtc.to_bytes()), (1, saved));
    }

    fn send(rtc: &mut Rtc, byte: u8) {
        for i in 0..8 {
            let bit = (byte >> i & 1) * SIO;
            rtc.drive(CS | bit, 7);
            rtc.drive(CS | bit | SCK, 7);
        }
    }

    fn receive(rtc: &mut Rtc) -> u8 {
        (0..8).fold(0, |v, i| {
            rtc.drive(CS, 5);
            rtc.drive(CS | SCK, 5);
            v | (rtc.output() / SIO) << i
        })
    }

    fn start(rtc: &mut Rtc, command: u8) {
        rtc.drive(SCK, 7);
        rtc.drive(SCK | CS, 7);
        send(rtc, command.reverse_bits());
    }

    #[test]
    fn reads_and_sets_the_time() {
        let mut rtc = Rtc::default();
        // Sunday 15 November 2026, 17:20:31.
        rtc.catch_up(days(2026, 11, 15) * 86_400 + 17 * 3600 + 20 * 60 + 31);
        start(&mut rtc, 0x65);
        let got: [u8; 7] = std::array::from_fn(|_| receive(&mut rtc));
        assert_eq!(got, [0x26, 0x11, 0x15, 0, 0x17, 0x20, 0x31]);
        start(&mut rtc, 0x64);
        for b in [0x05, 0x06, 0x07, 0x02, 0x08, 0x09, 0x10] {
            send(&mut rtc, b);
        }
        rtc.tick(CPU_HZ * 2);
        start(&mut rtc, 0x67);
        let got: [u8; 3] = std::array::from_fn(|_| receive(&mut rtc));
        assert_eq!(got, [0x08, 0x09, 0x12]);
        // Saved, and loaded an hour later.
        let mut other = Rtc::default();
        other.load(&rtc.to_bytes());
        other.catch_up(rtc.wall.unwrap() + 3600);
        assert_eq!(other.seconds, rtc.seconds + 3600);
    }
}
