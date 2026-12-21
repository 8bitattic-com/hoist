//! The serial interface and the PIF: the 64 bytes of PIF RAM the CPU
//! reaches by DMA, the joybus commands in them (controllers, and the
//! cart's EEPROM), and the boot chip's challenge.

/// Controller ports.
pub const PORTS: usize = 4;

/// Button names in bit order, for the host.
pub const BUTTONS: [&str; 14] = [
    "a", "b", "z", "start", "up", "down", "left", "right", "l", "r", "c_up", "c_down", "c_left",
    "c_right",
];
/// The stick, from -32767 (left or up) to 32767.
pub const AXES: [&str; 2] = ["lx", "ly"];

/// The stick's reach at full deflection, as a controller reports it.
const STICK: i32 = 85;

#[derive(Debug, Clone, Default)]
pub struct Pad {
    pub connected: bool,
    pub buttons: u32,
    pub axes: [i32; 2],
}

impl Pad {
    /// The two button bytes of a read: A, B, Z, Start, D-pad; reset, 0,
    /// L, R, C buttons.
    fn button_bytes(&self) -> [u8; 2] {
        let b = self.buttons;
        let bit = |i: u32| (b >> i & 1) as u8;
        let hi = (0..8).fold(0u8, |v, i| v | bit(i) << (7 - i));
        let lo = (8..14).fold(0u8, |v, i| v | bit(i) << (13 - i));
        [hi, lo]
    }

    /// The stick as a read reports it: right and up are positive.
    fn stick(&self) -> [u8; 2] {
        let s = |v: i32| (v.clamp(-32767, 32767) * STICK / 32767) as i8 as u8;
        [s(self.axes[0]), s(-self.axes[1])]
    }
}

/// The cart's EEPROM, if it has one.
#[derive(Debug, Clone)]
pub struct Eeprom {
    pub data: Vec<u8>,
    pub dirty: bool,
}

pub struct Si {
    pub ram: [u8; 64],
    pub pads: [Pad; PORTS],
    pub eeprom: Option<Eeprom>,
    pub dram_addr: u32,
    /// The clock the DMA in progress ends at.
    pub busy_until: Option<u64>,
    /// The CIC-6105's challenge is answered.
    pub x105: bool,
}

/// CPU cycles a PIF DMA takes: the PIF is slow, and libultra waits for it.
pub const DMA_CYCLES: u64 = 6000;

impl Si {
    pub fn new(x105: bool) -> Si {
        let mut pads: [Pad; PORTS] = Default::default();
        for p in &mut pads {
            p.connected = true;
        }
        Si {
            ram: [0; 64],
            pads,
            eeprom: None,
            dram_addr: 0,
            busy_until: None,
            x105,
        }
    }

    pub fn status(&self, clock: u64, irq: bool) -> u32 {
        let busy = self.busy_until.is_some_and(|t| t > clock) as u32;
        busy | (irq as u32) << 12
    }

    /// The PIF acts on its RAM's command byte, as it does once the CPU has
    /// written the RAM.
    pub fn run(&mut self) {
        let cmd = self.ram[63];
        if cmd & 0x01 != 0 {
            self.joybus();
        }
        if cmd & 0x02 != 0 {
            self.challenge();
        }
        // Clear RAM (0x40), and the boot's bits: done at once.
        if cmd & 0x40 != 0 {
            self.ram = [0; 64];
        }
        // The PIF clears each bit it acted on; an acquired checksum sets 0x80.
        self.ram[63] = if cmd & 0x20 != 0 { 0x80 } else { cmd & 0x80 };
    }

    /// Answer the CIC-6105's challenge: 15 bytes from 0x30, answered in place.
    fn challenge(&mut self) {
        if !self.x105 {
            return;
        }
        let mut nibbles = [0u8; 30];
        for i in 0..15 {
            nibbles[i * 2] = self.ram[0x30 + i] >> 4;
            nibbles[i * 2 + 1] = self.ram[0x30 + i] & 15;
        }
        let answer = cic_6105(&nibbles);
        self.ram[0x2E] = 0;
        self.ram[0x2F] = 0;
        for i in 0..15 {
            self.ram[0x30 + i] = answer[i * 2] << 4 | answer[i * 2 + 1];
        }
    }

    /// Run the joybus frame at the start of PIF RAM: per channel, a
    /// transmit length, a receive length, the command and room for the reply.
    fn joybus(&mut self) {
        let mut i = 0;
        let mut channel = 0;
        while i < 63 && channel < 5 {
            let tx = self.ram[i];
            match tx {
                // Skip this channel.
                0x00 => {
                    channel += 1;
                    i += 1;
                    continue;
                }
                // End of the frame.
                0xFE => break,
                // Padding.
                0xFF | 0xFD => {
                    i += 1;
                    continue;
                }
                _ => {}
            }
            let tx = (tx & 0x3F) as usize;
            if i + 1 >= 63 {
                break;
            }
            let rx_at = i + 1;
            let rx = (self.ram[rx_at] & 0x3F) as usize;
            let cmd_at = i + 2;
            let reply_at = cmd_at + tx;
            if reply_at + rx > 63 {
                break;
            }
            let command = self.ram[cmd_at..reply_at].to_vec();
            let reply = self.device(channel, &command);
            match reply {
                Some(r) => {
                    let n = rx.min(r.len());
                    self.ram[reply_at..reply_at + n].copy_from_slice(&r[..n]);
                }
                // Nothing there: the receive length says no reply.
                None => self.ram[rx_at] |= 0x80,
            }
            i = reply_at + rx;
            channel += 1;
        }
    }

    /// What device `channel` answers to `command`.
    fn device(&mut self, channel: usize, command: &[u8]) -> Option<Vec<u8>> {
        let op = *command.first()?;
        if channel < PORTS {
            let pad = &self.pads[channel];
            if !pad.connected {
                return None;
            }
            return match op {
                // Info and reset: a standard controller, no pak.
                0x00 | 0xFF => Some(vec![0x05, 0x00, 0x02]),
                0x01 => {
                    let [h, l] = pad.button_bytes();
                    let [x, y] = pad.stick();
                    Some(vec![h, l, x, y])
                }
                _ => None,
            };
        }
        let eeprom = self.eeprom.as_mut()?;
        let big = eeprom.data.len() > 512;
        match op {
            0x00 | 0xFF => Some(vec![0x00, if big { 0xC0 } else { 0x80 }, 0x00]),
            0x04 => {
                let block = *command.get(1)? as usize * 8 % eeprom.data.len();
                Some(eeprom.data[block..block + 8].to_vec())
            }
            0x05 => {
                let block = *command.get(1)? as usize * 8 % eeprom.data.len();
                let data = command.get(2..10)?;
                eeprom.data[block..block + 8].copy_from_slice(data);
                eeprom.dirty = true;
                Some(vec![0x00])
            }
            _ => None,
        }
    }
}

/// The CIC-6105's answer to a challenge of 30 nibbles (the last two of
/// the 32 sent are not answered).
fn cic_6105(challenge: &[u8; 30]) -> [u8; 30] {
    const LUT0: [u8; 16] = [
        0x4, 0x7, 0xA, 0x7, 0xE, 0x5, 0xE, 0x1, 0xC, 0xF, 0x8, 0xF, 0x6, 0x3, 0x6, 0x9,
    ];
    const LUT1: [u8; 16] = [
        0x4, 0x1, 0xA, 0x7, 0xE, 0x5, 0xE, 0x1, 0xC, 0x9, 0x8, 0x5, 0x6, 0x3, 0xC, 0x9,
    ];
    let mut out = [0u8; 30];
    let mut key = 0xBu8;
    let mut lut = &LUT0;
    for i in 0..30 {
        out[i] = key.wrapping_add(5u8.wrapping_mul(challenge[i])) & 0xF;
        key = lut[out[i] as usize];
        let sgn = (out[i] >> 3) & 1;
        let mag = (if sgn == 1 { !out[i] } else { out[i] }) & 7;
        let mut modulo = if mag % 3 == 1 { sgn } else { 1 - sgn };
        if std::ptr::eq(lut, &LUT1) && (out[i] == 0x1 || out[i] == 0x9) {
            modulo = 1;
        }
        if std::ptr::eq(lut, &LUT1) && (out[i] == 0xB || out[i] == 0xE) {
            modulo = 0;
        }
        lut = if modulo == 1 { &LUT1 } else { &LUT0 };
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_controller() {
        let mut si = Si::new(false);
        // Channel 0: send 1, receive 4, command 01; then end.
        si.ram[..7].copy_from_slice(&[0x01, 0x04, 0x01, 0, 0, 0, 0]);
        si.ram[7] = 0xFE;
        si.ram[63] = 1;
        si.pads[0].buttons = 1 | 1 << 3 | 1 << 8; // A, Start, L
        si.pads[0].axes = [32767, -32767];
        si.run();
        // Right, and up (the host's -32767).
        assert_eq!(si.ram[3..7], [0x90, 0x20, 85, 85]);
        assert_eq!(si.ram[63], 0);
    }

    #[test]
    fn missing_devices_say_so() {
        let mut si = Si::new(false);
        si.pads[1].connected = false;
        // Channel 0 skipped, channel 1 info.
        si.ram[..6].copy_from_slice(&[0x00, 0x01, 0x03, 0x00, 0, 0]);
        si.ram[6] = 0xFE;
        si.ram[63] = 1;
        si.run();
        assert_eq!(si.ram[2], 0x83);
    }

    #[test]
    fn eeprom() {
        let mut si = Si::new(false);
        si.eeprom = Some(Eeprom {
            data: vec![0; 512],
            dirty: false,
        });
        // Channels 0-3 skipped; write block 2, then read it in a second frame.
        let mut frame = vec![0, 0, 0, 0, 10, 1, 0x05, 2];
        frame.extend(1..=8u8);
        frame.extend([0, 0xFE]);
        si.ram[..frame.len()].copy_from_slice(&frame);
        si.ram[63] = 1;
        si.run();
        assert!(si.eeprom.as_ref().unwrap().dirty);
        let frame = [0, 0, 0, 0, 2, 8, 0x04, 2];
        si.ram = [0; 64];
        si.ram[..8].copy_from_slice(&frame);
        si.ram[16] = 0xFE;
        si.ram[63] = 1;
        si.run();
        assert_eq!(si.ram[8..16], [1, 2, 3, 4, 5, 6, 7, 8]);
    }
}
