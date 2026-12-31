//! The serial port, with nothing plugged in: transfers the console clocks
//! itself finish, and receive ones; the rest wait for ever.

/// Registers from 0x120 to 0x15A.
#[derive(Debug)]
pub struct Sio {
    data: [u16; 4],
    control: u16,
    send: u16,
    mode: u16,
    joy: u16,
    /// When the transfer under way ends ([`u64::MAX`] without one).
    pub done: u64,
}

impl Default for Sio {
    fn default() -> Self {
        Sio {
            data: [0; 4],
            control: 0,
            send: 0,
            mode: 0x8000,
            joy: 0,
            done: u64::MAX,
        }
    }
}

const START: u16 = 0x80;

impl Sio {
    /// How the port is used, by the registers' mode bits: 8 bits a time, 32,
    /// several players, or a UART; `None` for the other uses.
    fn protocol(&self) -> Option<u16> {
        (self.mode & 0x8000 == 0).then_some(self.control >> 12 & 3)
    }

    pub fn read(&self, addr: u32) -> Option<u16> {
        Some(match addr {
            0x120..=0x126 => self.data[(addr - 0x120) as usize / 2],
            0x128 => match self.protocol() {
                // The lines are high with nothing there: its data-in line,
                // or with several players, "not the first" and "ready".
                Some(2) => self.control & !0x7C | 0x0C,
                Some(0 | 1) => self.control | 4,
                _ => self.control,
            },
            0x12A => self.send,
            0x134 => self.mode & 0xC1F0 | 0xF,
            0x140 => self.joy,
            0x136 | 0x142 | 0x15A => 0,
            0x150..=0x156 => 0,
            0x158 => 0,
            _ => return None,
        })
    }

    pub fn write(&mut self, addr: u32, v: u16, now: u64) {
        match addr {
            0x120..=0x126 => self.data[(addr - 0x120) as usize / 2] = v,
            0x128 => {
                let started = v & START != 0 && self.control & START == 0;
                self.control = v & 0x7FFF;
                match self.protocol() {
                    Some(p @ (0 | 1)) if v & START != 0 => {
                        // Its own clock, 256 kHz or 2 MHz.
                        if started && v & 1 != 0 {
                            let bits = if p == 0 { 8 } else { 32 };
                            self.done = now + bits * if v & 2 != 0 { 8 } else { 64 };
                        }
                    }
                    // Not being the first, it can't start one.
                    Some(2) => {
                        self.control &= !START;
                        self.done = u64::MAX;
                    }
                    _ => self.done = u64::MAX,
                }
            }
            0x12A => self.send = v,
            0x134 => self.mode = v & 0xC1FF,
            0x140 => self.joy = v & 0x40,
            _ => {}
        }
    }

    /// The transfer is done. Returns whether it interrupts.
    pub fn finish(&mut self) -> bool {
        self.done = u64::MAX;
        self.control &= !START;
        if self.protocol() == Some(0) {
            self.send = self.send & 0xFF00 | 0xFF;
        } else {
            self.data[..2].fill(0xFFFF);
        }
        self.control & 0x4000 != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn several_players_end_a_transfer_under_way() {
        let mut s = Sio::default();
        s.write(0x134, 0, 0);
        // 32 bits, by its own clock.
        s.write(0x128, 0x5081, 100);
        assert_eq!(s.done, 100 + 32 * 64);
        s.write(0x128, 0x6003, 200);
        assert_eq!(s.done, u64::MAX);
        assert_eq!(s.read(0x128), Some(0x600F));
    }
}
