//! The serial interface and the PIF: the 64 bytes of PIF RAM the CPU
//! reaches by DMA, the joybus commands in them (controllers with their
//! paks, and the cart's EEPROM), and the boot chip's challenge.

use crate::pak::{self, Pak};
use crate::save::Save;
use hoist_core::Plugs;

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

/// A standard controller, with a Controller Pak in it.
#[derive(Debug, Clone)]
pub struct Pad {
    pub connected: bool,
    pub buttons: u32,
    pub axes: [i32; 2],
    pub pak: Pak,
    /// The console hasn't asked about the pak since it was put in, or the
    /// power came on. Until it does, the controller won't use it.
    new_pak: bool,
}

impl Pad {
    fn new(port: usize) -> Pad {
        Pad {
            connected: true,
            buttons: 0,
            axes: [0; 2],
            pak: Pak::new(port as u8 + 1),
            new_pak: true,
        }
    }

    /// Plug it in, or unplug it.
    fn connect(&mut self, connected: bool) {
        self.new_pak |= connected && !self.connected;
        self.connected = connected;
    }

    /// The console was switched off and on.
    pub fn power_cycle(&mut self) {
        self.new_pak = true;
    }

    /// What it answers to a command.
    fn joybus(&mut self, command: &[u8]) -> Option<Vec<u8>> {
        let address = || {
            let bytes = [*command.get(1)?, *command.get(2)?];
            Some(pak::address(bytes).filter(|_| !self.new_pak))
        };
        match command[0] {
            // Info and reset: a standard controller, with a pak in it (1),
            // or a new one (3).
            0x00 | 0xFF => {
                let pak = if std::mem::take(&mut self.new_pak) {
                    3
                } else {
                    1
                };
                Some(vec![0x05, 0x00, pak])
            }
            0x01 => {
                let [h, l] = self.button_bytes();
                let [x, y] = self.stick();
                Some(vec![h, l, x, y])
            }
            0x02 => Some(address()?.map_or_else(pak::no_read, |a| self.pak.read(a))),
            0x03 => {
                let bytes = command.get(3..)?.first_chunk()?;
                Some(match address()? {
                    Some(a) => self.pak.write(a, bytes),
                    None => pak::no_write(bytes),
                })
            }
            _ => None,
        }
    }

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

pub struct Si {
    pub ram: [u8; 64],
    /// Where in `ram` each channel's exchange starts, as the last joybus
    /// frame written has them.
    exchanges: [Option<u8>; CHANNELS],
    pub pads: [Pad; PORTS],
    /// What is plugged in: a port's one controller has its number.
    pub plugs: Plugs<PORTS, PORTS>,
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
        Si {
            ram: [0; 64],
            exchanges: [None; CHANNELS],
            pads: std::array::from_fn(Pad::new),
            plugs: Plugs::default(),
            dram_addr: 0,
            busy_until: None,
            x105,
        }
    }

    /// Put device `device` into `port`, or leave it empty.
    pub fn plug(&mut self, port: u32, device: Option<u32>) {
        self.plugs.plug(port, device);
        self.replug();
    }

    pub fn connect(&mut self, controller: u32, connected: bool) {
        self.plugs.connect(controller, connected);
        self.replug();
    }

    fn replug(&mut self) {
        for (n, pad) in self.pads.iter_mut().enumerate() {
            pad.connect(self.plugs.has(n, 0, n));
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
    pub fn exchange(&mut self, mut save: Option<&mut Save>, clock: u64) {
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
            match self.device(channel, &command, save.as_deref_mut(), clock) {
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
    fn device(
        &mut self,
        channel: usize,
        command: &[u8],
        save: Option<&mut Save>,
        clock: u64,
    ) -> Option<Vec<u8>> {
        command.first()?;
        match self.pads.get_mut(channel) {
            Some(pad) => pad.connected.then(|| pad.joybus(command))?,
            None => save?.joybus(command, clock),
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
    use crate::machine::CPU_HZ;
    use crate::save::SaveKind;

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
        si.exchange(None, 0);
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
        si.exchange(None, 0);
        assert_eq!(si.ram[4..8], [0, 0, 0, 0]);
        si.pads[1].buttons = 1 << 3; // Start
        si.exchange(None, 0);
        assert_eq!(si.ram[4..8], [0x10, 0, 0, 0]);
        // Unplugged, then plugged back in.
        si.pads[1].connected = false;
        si.exchange(None, 0);
        assert_eq!(si.ram[2], 0x84);
        si.pads[1].connected = true;
        si.pads[1].buttons = 1;
        si.exchange(None, 0);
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
        si.exchange(None, 0);
        assert_eq!(si.ram[2], 0x83);
    }

    /// Send one command to port 2 and get its reply of `N` bytes.
    fn ask<const N: usize>(si: &mut Si, command: &[u8]) -> [u8; N] {
        si.ram = [0; 64];
        si.ram[1] = command.len() as u8;
        si.ram[2] = N as u8;
        si.ram[3..3 + command.len()].copy_from_slice(command);
        si.ram[3 + command.len() + N] = 0xFE;
        si.ram[63] = 1;
        si.written();
        si.exchange(None, 0);
        assert_eq!(si.ram[2], N as u8, "answered");
        *si.ram[3 + command.len()..].first_chunk().unwrap()
    }

    #[test]
    fn a_controller_pak() {
        let mut si = Si::new(false);
        // Not until the console has seen that it is there.
        let absent = ask::<33>(&mut si, &[0x02, 0x00, 0x35]);
        assert_eq!((absent[..32] == [0; 32], absent[32]), (true, 0xFF));
        assert_eq!(ask(&mut si, &[0x00]), [5, 0, 3]);
        assert_eq!(ask(&mut si, &[0x00]), [5, 0, 1]);
        let id = ask::<33>(&mut si, &[0x02, 0x00, 0x35]);
        assert_eq!(id[..32], si.pads[1].pak.data[0x20..0x40]);
        assert_eq!(id[0x19..0x1B], [1, 1]);

        // Write the last block, and read it back.
        let mut write = vec![0x03, 0x7F, 0xE0];
        write[2] |= (0..32)
            .find(|c| pak::address([0x7F, 0xE0 | c]).is_some())
            .unwrap();
        let read = [0x02, write[1], write[2]];
        write.extend(1..=32u8);
        let [check] = ask(&mut si, &write);
        assert!(si.pads[1].pak.dirty && !si.pads[0].pak.dirty);
        assert_eq!(si.pads[1].pak.data[0x7FE0..], write[3..]);
        let back = ask::<33>(&mut si, &read);
        assert_eq!((&back[..32], back[32]), (&write[3..], check));
        // The same again changes nothing.
        si.pads[1].pak.dirty = false;
        assert_eq!(ask(&mut si, &write), [check]);
        // A damaged address is refused.
        write[2] ^= 1;
        write[3] = 0;
        let [refused] = ask(&mut si, &write);
        assert_ne!(refused, check);
        // Nor is there anything in the upper half: no bank to choose, and
        // no motor.
        let mut motor = vec![0x03, 0x80, 0x01];
        motor.extend([0x80; 32]);
        let _: [u8; 1] = ask(&mut si, &motor);
        assert_eq!(ask::<33>(&mut si, &[0x02, 0x80, 0x01]), [0; 33]);
        assert!(!si.pads[1].pak.dirty);

        // Unplugged and plugged in, it is new again, with what it had.
        si.plug(1, None);
        si.plug(1, Some(0));
        assert_eq!(ask(&mut si, &[0x00]), [5, 0, 3]);
        assert_eq!(ask::<33>(&mut si, &read), back);
    }

    #[test]
    fn eeprom() {
        let mut si = Si::new(false);
        let mut save = Save::new(SaveKind::Eeprom(512));
        // Channels 0-3 skipped; write block 2, then read it in a second frame.
        let mut frame = vec![0, 0, 0, 0, 10, 1, 0x05, 2];
        frame.extend(1..=8u8);
        frame.extend([0, 0xFE]);
        si.ram[..frame.len()].copy_from_slice(&frame);
        si.ram[63] = 1;
        si.written();
        si.exchange(Some(&mut save), 0);
        assert!(save.dirty);
        let frame = [0, 0, 0, 0, 2, 8, 0x04, 2];
        si.ram = [0; 64];
        si.ram[..8].copy_from_slice(&frame);
        si.ram[16] = 0xFE;
        si.ram[63] = 1;
        si.written();
        si.exchange(Some(&mut save), CPU_HZ);
        assert_eq!(si.ram[8..16], [1, 2, 3, 4, 5, 6, 7, 8]);
    }
}
