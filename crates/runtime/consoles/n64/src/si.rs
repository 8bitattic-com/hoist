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

/// Joybus channels: the controller ports, then the cart's EEPROM.
const CHANNELS: usize = PORTS + 1;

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
    /// Where in `ram` each channel's exchange starts, as the last joybus
    /// frame written has them.
    exchanges: [Option<u8>; CHANNELS],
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
            exchanges: [None; CHANNELS],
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
    /// written the RAM. A joybus frame is only parsed here: its exchanges
    /// run on each read DMA ([`Si::exchange`]).
    pub fn written(&mut self) {
        let cmd = self.ram[63];
        if cmd & 0x01 != 0 {
            self.parse();
        }
        // The challenge's bytes, and cleared RAM, are not a frame to run.
        if cmd & 0x02 != 0 {
            self.exchanges = [None; CHANNELS];
            self.challenge();
        }
        // Clear RAM (0x40), and the boot's bits: done at once.
        if cmd & 0x40 != 0 {
            self.exchanges = [None; CHANNELS];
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

    /// Find each channel's exchange in the joybus frame at the start of PIF
    /// RAM: a transmit length, a receive length, the command and room for
    /// the reply. One that doesn't fit ends the frame.
    fn parse(&mut self) {
        self.exchanges = [None; CHANNELS];
        let mut i = 0;
        let mut channel = 0;
        while i < 63 && channel < CHANNELS {
            match self.ram[i] {
                // Skip this channel, or reset its device.
                0x00 | 0xFD => {
                    channel += 1;
                    i += 1;
                }
                // End of the frame.
                0xFE => break,
                // Padding.
                0xFF => i += 1,
                tx => {
                    let rx = self.ram[i + 1];
                    let end = i + 2 + (tx & 0x3F) as usize + (rx & 0x3F) as usize;
                    if end > 63 {
                        break;
                    }
                    self.exchanges[channel] = Some(i as u8);
                    channel += 1;
                    i = end;
                }
            }
        }
    }

    /// Run the exchanges of the last joybus frame written, leaving the
    /// replies in PIF RAM. The PIF does so before each read DMA, so a game
    /// can write a frame once and poll the controllers by reading alone.
    pub fn exchange(&mut self) {
        for channel in (0..CHANNELS).rev() {
            let Some(at) = self.exchanges[channel] else {
                continue;
            };
            let at = at as usize;
            let tx = self.ram[at];
            // Skip this channel, or reset its device.
            if tx & 0xC0 != 0 {
                continue;
            }
            // The errors of the last run are cleared.
            self.ram[at + 1] &= 0x3F;
            let rx = self.ram[at + 1] as usize;
            let reply_at = at + 2 + tx as usize;
            // The RAM may have been written since the frame was parsed.
            if reply_at + rx > 63 {
                continue;
            }
            let command = self.ram[at + 2..reply_at].to_vec();
            match self.device(channel, &command) {
                Some(r) => {
                    let n = rx.min(r.len());
                    self.ram[reply_at..reply_at + n].copy_from_slice(&r[..n]);
                }
                // Nothing there: the receive length says no reply.
                None => self.ram[at + 1] |= 0x80,
            }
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
        si.written();
        si.exchange();
        // Right, and up (the host's -32767).
        assert_eq!(si.ram[3..7], [0x90, 0x20, 85, 85]);
        assert_eq!(si.ram[63], 0);
    }

    #[test]
    fn a_frame_written_once_runs_on_every_read() {
        let mut si = Si::new(false);
        // Port 1 reset, port 2 read, port 3 left alone (its skip bit is set).
        let frame = [
            0xFD, 0x01, 0x04, 0x01, 0, 0, 0, 0, 0x81, 0x04, 0x01, 9, 9, 9, 9, 0xFE,
        ];
        si.ram[..frame.len()].copy_from_slice(&frame);
        si.ram[63] = 1;
        si.written();
        assert_eq!(si.ram[..frame.len()], frame, "writing runs nothing");
        si.exchange();
        assert_eq!(si.ram[4..8], [0, 0, 0, 0]);
        si.pads[1].buttons = 1 << 3; // Start
        si.exchange();
        assert_eq!(si.ram[4..8], [0x10, 0, 0, 0]);
        // Unplugged, then plugged back in.
        si.pads[1].connected = false;
        si.exchange();
        assert_eq!(si.ram[2], 0x84);
        si.pads[1].connected = true;
        si.pads[1].buttons = 1;
        si.exchange();
        assert_eq!(si.ram[2..8], [0x04, 0x01, 0x80, 0, 0, 0]);
        assert_eq!(si.ram[11..15], [9, 9, 9, 9]);
    }

    #[test]
    fn missing_devices_say_so() {
        let mut si = Si::new(false);
        si.pads[1].connected = false;
        // Channel 0 skipped, channel 1 info.
        si.ram[..6].copy_from_slice(&[0x00, 0x01, 0x03, 0x00, 0, 0]);
        si.ram[6] = 0xFE;
        si.ram[63] = 1;
        si.written();
        si.exchange();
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
        si.written();
        si.exchange();
        assert!(si.eeprom.as_ref().unwrap().dirty);
        let frame = [0, 0, 0, 0, 2, 8, 0x04, 2];
        si.ram = [0; 64];
        si.ram[..8].copy_from_slice(&frame);
        si.ram[16] = 0xFE;
        si.ram[63] = 1;
        si.written();
        si.exchange();
        assert_eq!(si.ram[8..16], [1, 2, 3, 4, 5, 6, 7, 8]);
    }
}
