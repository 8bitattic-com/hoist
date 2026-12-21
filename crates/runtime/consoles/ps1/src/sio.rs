//! The controller and memory card port (SIO0): a digital pad and a memory
//! card in slot 1, nothing in slot 2.
//!
//! A byte the CPU sends is answered after the time the serial transfer
//! takes, and a device that wants the next byte pulses /ACK low a little
//! later, which interrupts.

use std::collections::VecDeque;

/// Button names in the bit order of [`Sio::buttons`], under the names the
/// test host maps: the face buttons by where they are (`b` is cross at the
/// bottom, `a` circle on the right, `y` square on the left, `x` triangle on
/// top), and `l`/`r` the L1 and R1 shoulder buttons.
pub const BUTTONS: [&str; 16] = [
    "select", "l3", "r3", "start", "up", "right", "down", "left", "l2", "r2", "l", "r", "x", "a",
    "b", "y",
];

pub const CARD_SIZE: usize = 128 * 1024;

/// Cycles between a byte's transfer and its /ACK.
const ACK_DELAY: u64 = 338;
/// Cycles /ACK stays low: the kernel's pad code waits for it to go high
/// again (Crash Team Racing hangs if it never does).
const ACK_PULSE: u64 = 100;

/// Which device a transfer talks to.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Device {
    None,
    Pad,
    Card,
    /// A device that answered nothing: the rest of the transfer is ignored.
    Gone,
}

pub struct Sio {
    pub buttons: u16,
    pub card: Vec<u8>,
    pub card_dirty: bool,
    /// The card's flag: set until its first write ("new card").
    card_flag: u8,
    ctrl: u16,
    mode: u16,
    baud: u16,
    rx: VecDeque<u8>,
    /// Bytes into the current transfer.
    step: usize,
    device: Device,
    card_cmd: u8,
    card_addr: u16,
    card_sum: u8,
    /// When the byte being sent arrives: its answer, and whether /ACK follows.
    pending: Option<(u64, u8, bool)>,
    /// When /ACK interrupts.
    ack_at: Option<u64>,
    /// /ACK is low until this clock.
    ack_until: Option<u64>,
    irq_flag: bool,
}

impl Default for Sio {
    fn default() -> Self {
        Self::new()
    }
}

impl Sio {
    pub fn new() -> Sio {
        Sio {
            buttons: 0,
            card: formatted_card(),
            card_dirty: false,
            card_flag: 0x08,
            ctrl: 0,
            mode: 0,
            baud: 0x88,
            rx: VecDeque::new(),
            step: 0,
            device: Device::None,
            card_cmd: 0,
            card_addr: 0,
            card_sum: 0,
            pending: None,
            ack_at: None,
            ack_until: None,
            irq_flag: false,
        }
    }

    pub fn next_event(&self) -> u64 {
        let a = self.pending.map_or(u64::MAX, |p| p.0);
        let b = self.ack_at.unwrap_or(u64::MAX);
        a.min(b)
    }

    /// Run up to `clock`. Returns whether the port interrupts.
    pub fn run(&mut self, clock: u64) -> bool {
        let mut irq = false;
        if let Some((at, byte, ack)) = self.pending
            && clock >= at
        {
            self.pending = None;
            self.rx.push_back(byte);
            if ack {
                self.ack_at = Some(at + ACK_DELAY);
            }
        }
        if let Some(at) = self.ack_at
            && clock >= at
        {
            self.ack_at = None;
            self.ack_until = Some(at + ACK_PULSE);
            if self.ctrl & (1 << 12) != 0 && !self.irq_flag {
                self.irq_flag = true;
                irq = true;
            }
        }
        if self.ack_until.is_some_and(|until| clock >= until) {
            self.ack_until = None;
        }
        irq
    }

    pub fn read(&mut self, addr: u32) -> u32 {
        match addr & 0xF {
            0 => self.rx.pop_front().unwrap_or(0xFF) as u32,
            4 => {
                let mut s = 1 | 4; // TX ready
                if !self.rx.is_empty() {
                    s |= 2;
                }
                if self.ack_until.is_some() {
                    s |= 1 << 7;
                }
                if self.irq_flag {
                    s |= 1 << 9;
                }
                s
            }
            8 => self.mode as u32,
            0xA => self.ctrl as u32,
            0xE => self.baud as u32,
            _ => 0,
        }
    }

    pub fn write(&mut self, clock: u64, addr: u32, v: u32) {
        match addr & 0xF {
            0 => self.send(clock, v as u8),
            8 => self.mode = v as u16,
            0xA => {
                if v & 0x40 != 0 {
                    // Reset.
                    self.ctrl = 0;
                    self.rx.clear();
                    self.irq_flag = false;
                    self.end_transfer();
                    return;
                }
                if v & 0x10 != 0 {
                    self.irq_flag = false;
                }
                let selected = v & 2 != 0;
                if !selected || (v ^ self.ctrl as u32) & (1 << 13) != 0 {
                    self.end_transfer();
                }
                self.ctrl = (v & !0x50) as u16;
            }
            0xE => self.baud = v as u16,
            _ => {}
        }
    }

    fn end_transfer(&mut self) {
        self.step = 0;
        self.device = Device::None;
        self.ack_until = None;
    }

    fn send(&mut self, clock: u64, byte: u8) {
        self.ack_until = None;
        let port2 = self.ctrl & (1 << 13) != 0;
        let selected = self.ctrl & 2 != 0;
        let (reply, ack) = if !selected || port2 {
            (0xFF, false)
        } else {
            self.exchange(byte)
        };
        let time = (self.baud.max(1) as u64) * 8;
        self.pending = Some((clock + time, reply, ack));
    }

    /// One byte of the conversation with the device in slot 1.
    fn exchange(&mut self, byte: u8) -> (u8, bool) {
        let step = self.step;
        self.step += 1;
        if step == 0 {
            self.device = match byte {
                0x01 => Device::Pad,
                0x81 => Device::Card,
                _ => Device::Gone,
            };
            return (0xFF, self.device != Device::Gone);
        }
        match self.device {
            Device::Pad => self.pad(step, byte),
            Device::Card => self.card_byte(step, byte),
            _ => (0xFF, false),
        }
    }

    fn pad(&mut self, step: usize, byte: u8) -> (u8, bool) {
        let held = !self.buttons;
        match step {
            1 if byte == 0x42 => (0x41, true),
            1 => {
                self.device = Device::Gone;
                (0xFF, false)
            }
            2 => (0x5A, true),
            3 => (held as u8, true),
            4 => ((held >> 8) as u8, false),
            _ => (0xFF, false),
        }
    }

    fn card_byte(&mut self, step: usize, byte: u8) -> (u8, bool) {
        if step == 1 {
            self.card_cmd = byte;
            return match byte {
                b'R' | b'W' | b'S' => (self.card_flag, true),
                _ => {
                    self.device = Device::Gone;
                    (0xFF, false)
                }
            };
        }
        match (self.card_cmd, step) {
            (_, 2) => (0x5A, true),
            (_, 3) => (0x5D, true),
            (b'S', 4) => (0x5C, true),
            (b'S', 5) => (0x5D, true),
            (b'S', 6) => (0x04, true),
            (b'S', 7) => (0x00, true),
            (b'S', 8) => (0x00, true),
            (b'S', 9) => (0x80, false),
            (b'R' | b'W', 4) => {
                self.card_addr = (byte as u16) << 8;
                self.card_sum = byte;
                (0x00, true)
            }
            (b'R' | b'W', 5) => {
                let prev = (self.card_addr >> 8) as u8;
                self.card_addr = (self.card_addr | byte as u16) & 0x3FF;
                self.card_sum ^= byte;
                (prev, true)
            }
            (b'R', 6) => (0x5C, true),
            (b'R', 7) => (0x5D, true),
            (b'R', 8) => ((self.card_addr >> 8) as u8, true),
            (b'R', 9) => (self.card_addr as u8, true),
            (b'R', 10..=137) => {
                let d = self.card[self.card_addr as usize * 128 + step - 10];
                self.card_sum ^= d;
                (d, true)
            }
            (b'R', 138) => (self.card_sum, true),
            (b'R', 139) => (b'G', false),
            (b'W', 6..=133) => {
                let at = self.card_addr as usize * 128 + step - 6;
                let prev = if step == 6 {
                    self.card_addr as u8
                } else {
                    self.card[at - 1]
                };
                self.card[at] = byte;
                self.card_sum ^= byte;
                (prev, true)
            }
            (b'W', 134) => {
                let ok = byte == self.card_sum;
                self.card_sum = if ok { b'G' } else { 0x4E };
                (self.card[self.card_addr as usize * 128 + 127], true)
            }
            (b'W', 135) => {
                self.card_flag &= !0x08;
                self.card_dirty = true;
                (0x5C, true)
            }
            (b'W', 136) => (0x5D, true),
            (b'W', 137) => (self.card_sum, false),
            _ => (0xFF, false),
        }
    }
}

/// A freshly formatted memory card.
fn formatted_card() -> Vec<u8> {
    let mut card = vec![0u8; CARD_SIZE];
    let frame = |card: &mut Vec<u8>, n: usize, f: &dyn Fn(&mut [u8])| {
        let fr = &mut card[n * 128..n * 128 + 128];
        f(fr);
        fr[127] = fr[..127].iter().fold(0, |a, b| a ^ b);
    };
    frame(&mut card, 0, &|f| f[..2].copy_from_slice(b"MC"));
    for n in 1..16 {
        frame(&mut card, n, &|f| {
            f[0] = 0xA0;
            f[8] = 0xFF;
            f[9] = 0xFF;
        });
    }
    for n in 16..36 {
        frame(&mut card, n, &|f| {
            f[..4].fill(0xFF);
            f[8] = 0xFF;
            f[9] = 0xFF;
        });
    }
    for b in &mut card[36 * 128..64 * 128] {
        *b = 0xFF;
    }
    let first: Vec<u8> = card[..128].to_vec();
    card[63 * 128..64 * 128].copy_from_slice(&first);
    card
}

#[cfg(test)]
mod tests {
    use super::*;

    fn talk(s: &mut Sio, bytes: &[u8]) -> Vec<u8> {
        let mut clock = 0;
        let mut out = Vec::new();
        for &b in bytes {
            s.write(clock, 0x1F80_1040, b as u32);
            clock += 5000;
            s.run(clock);
            out.push(s.read(0x1F80_1040) as u8);
        }
        out
    }

    #[test]
    fn reads_the_pad() {
        let mut s = Sio::new();
        s.write(0, 0x1F80_104A, 0x1003);
        s.buttons = 1 << 14; // cross
        let r = talk(&mut s, &[0x01, 0x42, 0, 0, 0]);
        assert_eq!(r, vec![0xFF, 0x41, 0x5A, 0xFF, 0xBF]);
    }

    #[test]
    fn ack_is_a_pulse() {
        let mut s = Sio::new();
        s.write(0, 0x1F80_104A, 0x1003);
        s.write(0, 0x1F80_1040, 0x01);
        let ack = s.pending.unwrap().0 + ACK_DELAY;
        let low = |s: &mut Sio, clock| {
            s.run(clock);
            s.read(0x1F80_1044) & 1 << 7 != 0
        };
        assert!(!low(&mut s, ack - 1));
        assert!(low(&mut s, ack));
        assert!(!low(&mut s, ack + ACK_PULSE));
    }

    #[test]
    fn writes_and_reads_the_card() {
        let mut s = Sio::new();
        s.write(0, 0x1F80_104A, 0x1003);
        let mut w = vec![0x81, b'W', 0, 0, 0, 5];
        let data: Vec<u8> = (0..128).map(|i| i as u8).collect();
        let sum = data.iter().fold(5u8, |a, b| a ^ b);
        w.extend(&data);
        w.extend([sum, 0, 0, 0]);
        let r = talk(&mut s, &w);
        assert_eq!(r[r.len() - 1], b'G');
        assert_eq!(s.card[5 * 128 + 3], 3);
        s.write(0, 0x1F80_104A, 0);
        s.write(0, 0x1F80_104A, 0x1003);
        let mut rd = vec![0x81, b'R', 0, 0, 0, 5, 0, 0, 0, 0];
        rd.extend([0; 130]);
        let r = talk(&mut s, &rd);
        assert_eq!(&r[10..138], &data[..]);
        assert_eq!(r[139], b'G');
    }
}
