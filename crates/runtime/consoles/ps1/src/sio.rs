//! The controller and memory card ports (SIO0): a memory card in each, and a
//! DualShock, or a [`Multitap`] with four.
//!
//! A byte the CPU sends is answered after the time the serial transfer
//! takes, and a device that wants the next byte pulses /ACK low a little
//! later, which interrupts.
//!
//! The DualShock is an SCPH-1200 (psx-spx, "Configuration Commands"): it
//! starts in digital mode, answering as a digital pad; the Analog button,
//! unless the game has locked it, or the game itself switches it to analog
//! mode, which adds the sticks. Its config mode tells the game what it is
//! and maps its two motors to the bytes the game sends with each read;
//! until then the small motor works the older way, on its own.

use crate::multitap::Multitap;
use hoist_core::Plugs;
use std::collections::VecDeque;

/// Button names in the bit order of [`Pad::set_buttons`] masks, under the
/// names the test host maps: the face buttons by where they are (`b` is
/// cross at the bottom, `a` circle on the right, `y` square on the left,
/// `x` triangle on top), `l`/`r` the L1 and R1 shoulder buttons, and the
/// DualShock's Analog button.
pub const BUTTONS: [&str; 17] = [
    "select", "l3", "r3", "start", "up", "right", "down", "left", "l2", "r2", "l", "r", "x", "a",
    "b", "y", "analog",
];

/// The sticks, in the order of [`Pad::set_axis`]: left, then right, with y
/// down.
pub const AXES: [&str; 4] = ["lx", "ly", "rx", "ry"];

/// The motors: the large one, whose speed the game sets, and the small one,
/// which is on or off.
pub const MOTORS: [&str; 2] = ["large", "small"];

/// Controller ports, each with a memory card slot.
pub const PORTS: usize = 2;
/// The numbers each port has for controllers: a Multitap's places. A pad in
/// the port itself has the first.
pub const PLACES: usize = 4;
/// A Multitap's number for the host among what goes into a port: a pad is 0.
const MULTITAP: u32 = 1;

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
    /// The pad with this number.
    Pad(usize),
    /// All of a Multitap's pads.
    All,
    Card,
    /// No device, or one that has given its last byte: the rest of the
    /// transfer is ignored.
    Gone,
}

/// A DualShock.
#[derive(Clone)]
pub struct Pad {
    /// Buttons held, bit set when pressed, in [`BUTTONS`] order.
    buttons: u16,
    /// The sticks as the pad reads them, in [`AXES`] order: 00h left or up,
    /// 80h centred, FFh right or down.
    sticks: [u8; 4],
    analog: bool,
    /// The game has locked the mode: the Analog button does nothing.
    locked: bool,
    config: bool,
    analog_held: bool,
    /// Which actuator each of the six bytes after a read's command drives:
    /// 0 the small motor, 1 the large one, FFh none. All FFh until a game
    /// sets them, when the small motor works the old way.
    actuators: [u8; 6],
    /// The small motor's on, and the large one's speed.
    pub small: bool,
    pub large: u8,
    // The transfer: its command, its length, whether it began in config
    // mode, and the parameter byte it sent first.
    cmd: u8,
    len: usize,
    in_config: bool,
    arg: u8,
}

impl Default for Pad {
    fn default() -> Self {
        Pad {
            buttons: 0,
            sticks: [0x80; 4],
            analog: false,
            locked: false,
            config: false,
            analog_held: false,
            actuators: [0xFF; 6],
            small: false,
            large: 0,
            cmd: 0,
            len: 0,
            in_config: false,
            arg: 0,
        }
    }
}

impl Pad {
    /// The buttons held, as a [`BUTTONS`] mask. Pressing Analog switches
    /// between digital and analog mode, unless the game locked it, and
    /// stops the motors.
    pub fn set_buttons(&mut self, mask: u32) {
        self.buttons = mask as u16;
        let analog = mask & 1 << 16 != 0;
        if analog && !self.analog_held && !self.locked {
            self.analog = !self.analog;
            self.small = false;
            self.large = 0;
        }
        self.analog_held = analog;
    }

    /// Stick `axis` ([`AXES`]), from -32767 (left or up) to 32767.
    pub fn set_axis(&mut self, axis: usize, value: i32) {
        if let Some(s) = self.sticks.get_mut(axis) {
            *s = (128 + value.clamp(-32767, 32767) * 128 / 32768).clamp(0, 255) as u8;
        }
    }

    /// How hard each of its [`MOTORS`] shakes it, from 0 to 1.
    pub fn motors(&self) -> [f32; 2] {
        [self.large as f32 / 255.0, self.small as u8 as f32]
    }

    /// The pad without power, starting afresh in digital mode: what is held
    /// on it stays held.
    fn power_cycle(&mut self) {
        *self = Pad {
            buttons: self.buttons,
            sticks: self.sticks,
            analog_held: self.analog_held,
            ..Pad::default()
        };
    }

    /// What it says it is.
    pub fn id(&self) -> u8 {
        if self.config {
            0xF3
        } else if self.analog {
            0x73
        } else {
            0x41
        }
    }

    /// The reply to the transfer's first byte after the address: its
    /// command. Returns the reply and whether the pad goes on.
    fn command(&mut self, cmd: u8) -> (u8, bool) {
        let known = match cmd {
            0x42 | 0x43 => true,
            0x40..=0x4F => self.config,
            _ => false,
        };
        if !known {
            return (0xFF, false);
        }
        self.cmd = cmd;
        self.in_config = self.config;
        self.len = if self.config || self.analog { 9 } else { 5 };
        (self.id(), true)
    }

    /// The reply to the transfer's byte `i` after the 5Ah one, which the
    /// game sent as `byte`.
    fn data(&mut self, i: usize, byte: u8) -> u8 {
        let held = !self.buttons;
        // Digital mode has no L3 and R3.
        let held = if self.analog || self.in_config {
            held
        } else {
            held | 6
        };
        let read = [
            held as u8,
            (held >> 8) as u8,
            self.sticks[2],
            self.sticks[3],
            self.sticks[0],
            self.sticks[1],
        ];
        if i == 0 {
            self.arg = byte;
        }
        let arg = self.arg;
        let table = |rows: &[(u8, [u8; 4])]| {
            let row = rows.iter().find(|r| r.0 == arg).map_or([0; 4], |r| r.1);
            if i >= 2 { row[i - 2] } else { 0 }
        };
        match (self.cmd, self.in_config) {
            (0x42, _) => {
                self.actuate(i, byte);
                read[i]
            }
            (0x43, false) => {
                if i == 0 && byte == 1 {
                    self.config = true;
                }
                read[i]
            }
            (0x43, true) => {
                if i == 0 && byte == 0 {
                    self.config = false;
                }
                0
            }
            (0x44, _) => {
                match i {
                    0 if byte < 2 => {
                        self.analog = byte == 1;
                        self.small = false;
                        self.large = 0;
                    }
                    1 => self.locked = byte & 3 == 3,
                    _ => {}
                }
                0
            }
            // QueryModel: a PlayStation analog pad, two modes, two motors.
            (0x45, _) => [0x01, 0x02, self.analog as u8, 0x02, 0x01, 0x00][i],
            // QueryAct: the small motor (on/off) and the large (a byte).
            (0x46, _) => table(&[(0, [1, 2, 0, 0x0A]), (1, [1, 1, 1, 0x14])]),
            // QueryComb: one list, of both motors.
            (0x47, _) => table(&[(0, [2, 0, 1, 0])]),
            (0x48, _) => table(&[(0, [0, 0, 1, 0]), (1, [0, 0, 1, 0])]),
            // QueryMode: digital (4) and analog (7).
            (0x4C, _) => table(&[(0, [0, 4, 0, 0]), (1, [0, 7, 0, 0])]),
            // SetActAlign: the new mapping in, the old one out.
            (0x4D, _) => std::mem::replace(&mut self.actuators[i], byte),
            _ => 0,
        }
    }

    /// A read's byte `i`, for the motor mapped to it.
    fn actuate(&mut self, i: usize, byte: u8) {
        if self.actuators == [0xFF; 6] {
            // The old way: 40h-7Fh then an odd byte runs the small motor.
            if i == 1 {
                self.small = self.arg & 0xC0 == 0x40 && byte & 1 != 0;
            }
            return;
        }
        match self.actuators[i] {
            0 => self.small = byte & 1 != 0,
            1 => self.large = byte,
            _ => {}
        }
    }

    /// One byte of a transfer, from the command on (`step` 1).
    pub fn byte(&mut self, step: usize, byte: u8) -> (u8, bool) {
        if step == 1 {
            return self.command(byte);
        }
        let reply = if step == 2 {
            0x5A
        } else {
            self.data(step - 3, byte)
        };
        (reply, step + 1 < self.len)
    }
}

/// A memory card.
#[derive(Clone)]
pub struct Card {
    pub data: Vec<u8>,
    pub dirty: bool,
    /// The card's flag: set until its first write ("new card").
    flag: u8,
    cmd: u8,
    addr: u16,
    sum: u8,
}

impl Default for Card {
    fn default() -> Self {
        Card {
            data: formatted_card(),
            dirty: false,
            flag: 0x08,
            cmd: 0,
            addr: 0,
            sum: 0,
        }
    }
}

pub struct Sio {
    /// The controllers, by number: [`PLACES`] for each port.
    pub pads: [Pad; PORTS * PLACES],
    /// What is plugged in. An empty port answers nothing.
    plugs: Plugs<PORTS, { PORTS * PLACES }>,
    /// Each port's Multitap, for when it has one.
    multitaps: [Multitap; PORTS],
    pub cards: [Card; PORTS],
    ctrl: u16,
    mode: u16,
    baud: u16,
    rx: VecDeque<u8>,
    /// Bytes into the current transfer.
    step: usize,
    device: Device,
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
            pads: Default::default(),
            plugs: Plugs::default(),
            multitaps: Default::default(),
            cards: Default::default(),
            ctrl: 0,
            mode: 0,
            baud: 0x88,
            rx: VecDeque::new(),
            step: 0,
            device: Device::None,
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
                    self.pending = None;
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

    /// The device is let go of, so won't pulse /ACK. A byte on its way still
    /// arrives.
    fn end_transfer(&mut self) {
        self.step = 0;
        self.device = Device::None;
        self.ack_at = None;
        self.ack_until = None;
        if let Some((.., ack)) = &mut self.pending {
            *ack = false;
        }
    }

    fn send(&mut self, clock: u64, byte: u8) {
        self.ack_until = None;
        let selected = self.ctrl & 2 != 0;
        let (reply, ack) = if selected {
            self.exchange(byte)
        } else {
            (0xFF, false)
        };
        let time = (self.baud.max(1) as u64) * 8;
        self.pending = Some((clock + time, reply, ack));
    }

    /// Put `device` into `port`, or leave it empty. The memory card stays: with
    /// a Multitap it is in the first of its slots.
    pub fn plug(&mut self, port: u32, device: Option<u32>) {
        self.replug(|plugs| plugs.plug(port, device));
    }

    /// Plug `controller` in, or unplug it.
    pub fn connect(&mut self, controller: u32, connected: bool) {
        self.replug(|plugs| plugs.connect(controller, connected));
    }

    /// Change what is plugged in. What comes, goes or moves loses its power,
    /// and its part in a transfer.
    fn replug(&mut self, change: impl FnOnce(&mut Plugs<PORTS, { PORTS * PLACES }>)) {
        let before = self.plugs;
        change(&mut self.plugs);
        for n in 0..self.pads.len() {
            if place(&self.plugs, n) != place(&before, n) {
                self.pads[n].power_cycle();
                if self.device == Device::Pad(n) {
                    self.device = Device::Gone;
                }
            }
        }
        for port in 0..PORTS {
            if self.plugs.device(port) != before.device(port) {
                self.multitaps[port] = Multitap::default();
                if self.device == Device::All && self.port() == port {
                    self.device = Device::Gone;
                }
            }
        }
    }

    /// The selected port.
    fn port(&self) -> usize {
        (self.ctrl >> 13 & 1) as usize
    }

    /// Take the memory cards and controllers of `old`, a console that has
    /// been switched off: what is held on them stays held, but a pad loses
    /// its mode with its power.
    pub fn keep_devices(&mut self, old: &mut Sio) {
        self.cards = std::mem::take(&mut old.cards);
        self.plugs = old.plugs;
        self.pads = std::mem::take(&mut old.pads);
        self.pads.iter_mut().for_each(Pad::power_cycle);
    }

    /// One byte of the conversation with the device in the selected port.
    fn exchange(&mut self, byte: u8) -> (u8, bool) {
        let port = self.port();
        let multitap = self.plugs.device(port) == Some(MULTITAP);
        let step = self.step;
        self.step += 1;
        if step == 0 {
            // Only a Multitap has places past the first. The cards in those
            // aren't there.
            let pad = matches!(byte, 0x01..=0x04).then(|| port * PLACES + byte as usize - 1);
            let all = multitap && self.multitaps[port].begin(pad.is_some());
            self.device = match pad {
                Some(_) if all => Device::All,
                Some(n) if place(&self.plugs, n).is_some() => Device::Pad(n),
                None if byte == 0x81 => Device::Card,
                _ => Device::Gone,
            };
            return (0xFF, self.device != Device::Gone);
        }
        let (reply, more) = match self.device {
            Device::Pad(n) => {
                if multitap && step == 2 {
                    self.multitaps[port].ask(byte);
                }
                self.pads[n].byte(step, byte)
            }
            Device::All => {
                let plugs = &self.plugs;
                let mut pads = (0..)
                    .zip(&mut self.pads)
                    .skip(port * PLACES)
                    .map(|(n, pad)| place(plugs, n).map(|_| pad));
                let pads = std::array::from_fn(|_| pads.next().flatten());
                self.multitaps[port].byte(step, byte, pads)
            }
            Device::Card => self.cards[port].byte(step, byte),
            _ => (0xFF, false),
        };
        if !more {
            self.device = Device::Gone;
        }
        (reply, more)
    }
}

/// Which device the pad with number `n` is plugged into, if it is there.
fn place(plugs: &Plugs<PORTS, { PORTS * PLACES }>, n: usize) -> Option<u32> {
    let port = n / PLACES;
    let first = n.is_multiple_of(PLACES);
    let device = plugs.device(port)?;
    let there = plugs.has(port, device, n) && (device == MULTITAP || first);
    there.then_some(device)
}

impl Card {
    fn byte(&mut self, step: usize, byte: u8) -> (u8, bool) {
        if step == 1 {
            self.cmd = byte;
            return match byte {
                b'R' | b'W' | b'S' => (self.flag, true),
                _ => (0xFF, false),
            };
        }
        match (self.cmd, step) {
            (_, 2) => (0x5A, true),
            (_, 3) => (0x5D, true),
            (b'S', 4) => (0x5C, true),
            (b'S', 5) => (0x5D, true),
            (b'S', 6) => (0x04, true),
            (b'S', 7) => (0x00, true),
            (b'S', 8) => (0x00, true),
            (b'S', 9) => (0x80, false),
            (b'R' | b'W', 4) => {
                self.addr = (byte as u16) << 8;
                self.sum = byte;
                (0x00, true)
            }
            (b'R' | b'W', 5) => {
                let prev = (self.addr >> 8) as u8;
                self.addr = (self.addr | byte as u16) & 0x3FF;
                self.sum ^= byte;
                (prev, true)
            }
            (b'R', 6) => (0x5C, true),
            (b'R', 7) => (0x5D, true),
            (b'R', 8) => ((self.addr >> 8) as u8, true),
            (b'R', 9) => (self.addr as u8, true),
            (b'R', 10..=137) => {
                let d = self.data[self.addr as usize * 128 + step - 10];
                self.sum ^= d;
                (d, true)
            }
            (b'R', 138) => (self.sum, true),
            (b'R', 139) => (b'G', false),
            (b'W', 6..=133) => {
                let at = self.addr as usize * 128 + step - 6;
                let prev = if step == 6 {
                    self.addr as u8
                } else {
                    self.data[at - 1]
                };
                self.data[at] = byte;
                self.sum ^= byte;
                (prev, true)
            }
            (b'W', 134) => {
                let ok = byte == self.sum;
                self.sum = if ok { b'G' } else { 0x4E };
                (self.data[self.addr as usize * 128 + 127], true)
            }
            (b'W', 135) => {
                self.flag &= !0x08;
                self.dirty = true;
                (0x5C, true)
            }
            (b'W', 136) => (0x5D, true),
            (b'W', 137) => (self.sum, false),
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
        s.pads[0].set_buttons(1 << 14); // cross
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
        assert_eq!(s.cards[0].data[5 * 128 + 3], 3);
        s.write(0, 0x1F80_104A, 0);
        s.write(0, 0x1F80_104A, 0x1003);
        let mut rd = vec![0x81, b'R', 0, 0, 0, 5, 0, 0, 0, 0];
        rd.extend([0; 130]);
        let r = talk(&mut s, &rd);
        assert_eq!(&r[10..138], &data[..]);
        assert_eq!(r[139], b'G');
    }

    /// A whole transfer with the pad in port 1 (`port2` false) or 2.
    fn pad(s: &mut Sio, port2: bool, bytes: &[u8]) -> Vec<u8> {
        s.write(0, 0x1F80_104A, 0);
        s.write(0, 0x1F80_104A, 0x1003 | (port2 as u32) << 13);
        talk(s, bytes)
    }

    #[test]
    fn dualshock_switches_to_analog_and_rumbles() {
        let mut s = Sio::new();
        s.pads[0].set_axis(0, 32767);
        // Digital at power-on: five bytes, and the sticks aren't read.
        let r = pad(&mut s, false, &[0x01, 0x42, 0, 0, 0, 0, 0]);
        assert_eq!(r[..5], [0xFF, 0x41, 0x5A, 0xFF, 0xFF]);
        // Into config mode, and what the pad is.
        pad(&mut s, false, &[0x01, 0x43, 0, 1, 0]);
        let r = pad(&mut s, false, &[0x01, 0x45, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(r, [0xFF, 0xF3, 0x5A, 0x01, 0x02, 0x00, 0x02, 0x01, 0x00]);
        let r = pad(&mut s, false, &[0x01, 0x46, 0, 1, 0, 0, 0, 0, 0]);
        assert_eq!(r[5..], [0x01, 0x01, 0x01, 0x14]);
        // Analog mode, locked; the motors on the first two bytes.
        pad(&mut s, false, &[0x01, 0x44, 0, 1, 3, 0, 0, 0, 0]);
        let r = pad(
            &mut s,
            false,
            &[0x01, 0x4D, 0, 0, 1, 0xFF, 0xFF, 0xFF, 0xFF],
        );
        assert_eq!(r[3..], [0xFF; 6], "the old mapping");
        pad(&mut s, false, &[0x01, 0x43, 0, 0, 0, 0, 0, 0, 0]);
        // Reads are analog now, and run the motors.
        let r = pad(&mut s, false, &[0x01, 0x42, 0, 1, 0xC0, 0, 0, 0, 0]);
        assert_eq!(r[1..], [0x73, 0x5A, 0xFF, 0xFF, 0x80, 0x80, 0xFF, 0x80]);
        assert!(s.pads[0].small);
        assert_eq!(s.pads[0].large, 0xC0);
        assert_eq!(s.pads[0].motors(), [0xC0 as f32 / 255.0, 1.0]);
        // Locked: the Analog button does nothing.
        s.pads[0].set_buttons(1 << 16);
        let r = pad(&mut s, false, &[0x01, 0x42, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(r[1], 0x73);
    }

    #[test]
    fn a_pad_answers_nothing_past_its_last_byte() {
        // A game that sends on: a digital pad has five bytes to give.
        let mut s = Sio::new();
        let mut poll = vec![0x01, 0x42];
        poll.resize(300, 0);
        let r = pad(&mut s, false, &poll);
        assert_eq!(r[..5], [0xFF, 0x41, 0x5A, 0xFF, 0xFF]);
        assert_eq!(r[5..], [0xFF; 295]);
        // Nine in config mode, whatever the command, and in analog mode.
        for cmd in 0x40..=0x4F {
            let mut s = Sio::new();
            pad(&mut s, false, &[0x01, 0x43, 0, 1, 0]);
            let mut long = vec![0x01, cmd];
            long.resize(300, 0);
            let r = pad(&mut s, false, &long);
            assert_eq!(r[1], 0xF3);
            assert_eq!(r[9..], [0xFF; 291], "command {cmd:02X}h");
        }
        s.pads[0].set_buttons(1 << 16);
        let r = pad(&mut s, false, &poll);
        assert_eq!(r[1..9], [0x73, 0x5A, 0xFF, 0xFF, 0x80, 0x80, 0x80, 0x80]);
        assert_eq!(r[9..], [0xFF; 291]);
        // The next transfer is answered.
        let r = pad(&mut s, false, &[0x01, 0x42, 0]);
        assert_eq!(r[1..], [0x73, 0x5A]);
    }

    #[test]
    fn port_two_has_its_own_pad_and_card() {
        let mut s = Sio::new();
        s.pads[4].set_buttons(1 << 3); // start
        let r = pad(&mut s, true, &[0x01, 0x42, 0, 0, 0]);
        assert_eq!(r, [0xFF, 0x41, 0x5A, 0xF7, 0xFF]);
        let r = pad(&mut s, false, &[0x01, 0x42, 0, 0, 0]);
        assert_eq!(r[3], 0xFF);
        // The Analog button on an unlocked pad.
        s.pads[4].set_buttons(1 << 16);
        let r = pad(&mut s, true, &[0x01, 0x42, 0, 0, 0]);
        assert_eq!(r[1], 0x73);
        let r = pad(&mut s, true, &[0x81, b'S', 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(r[9], 0x80, "a card in slot 2");
    }

    #[test]
    fn an_empty_port_answers_nothing() {
        let mut s = Sio::new();
        s.connect(0, false);
        let r = pad(&mut s, false, &[0x01, 0x42, 0, 0, 0]);
        assert_eq!(r, [0xFF; 5]);
        assert_eq!(s.read(0x1F80_1044) & 1 << 9, 0, "no /ACK, no interrupt");
        // The card in the slot is still there.
        let r = pad(&mut s, false, &[0x81, b'S', 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(r[9], 0x80);
        s.connect(0, true);
        let r = pad(&mut s, false, &[0x01, 0x42, 0, 0, 0]);
        assert_eq!(r[1], 0x41);
    }

    /// A transfer the game drops leaves the next no /ACK, and after a reset
    /// no byte either.
    #[test]
    fn a_dropped_transfer_leaves_nothing() {
        const RESET: u32 = 0x40;
        const DESELECT: u32 = 0x1001;
        for (control, bytes) in [(RESET, 0), (DESELECT, 1)] {
            // Before the byte arrives, and between it and its /ACK.
            for arrived in [false, true] {
                let mut s = Sio::new();
                s.write(0, 0x1F80_104A, 0x1003);
                s.write(0, 0x1F80_1040, 0x01);
                let at = s.pending.unwrap().0;
                let now = if arrived { at + 10 } else { at - 10 };
                s.run(now);
                s.write(now, 0x1F80_104A, control);
                s.write(now, 0x1F80_104A, 0x1003);
                assert!(!s.run(at + 1));
                assert!(!s.run(at + ACK_DELAY));
                assert_eq!(s.read(0x1F80_1044) & 1 << 7, 0);
                assert_eq!(s.rx.len(), bytes, "{control:x} {arrived}");
            }
        }
    }

    /// A transfer with the Multitap in the first port, each byte of which is
    /// wanted but for the last. Returns what is past the address.
    fn tap(s: &mut Sio, bytes: &[u8]) -> Vec<u8> {
        s.write(0, 0x1F80_104A, 0);
        s.write(0, 0x1F80_104A, 0x1003);
        let mut out = Vec::new();
        for (i, &b) in bytes.iter().enumerate() {
            s.write(0, 0x1F80_1040, b as u32);
            let (at, byte, ack) = s.pending.take().unwrap();
            assert!(at > 0);
            out.push(byte);
            assert_eq!(ack, i + 1 < bytes.len(), "byte {i} of {bytes:02x?}");
        }
        out.split_off(1)
    }

    /// A long transfer that gives each pad these commands.
    fn all(ask: u8, pads: [[u8; 8]; 4]) -> Vec<u8> {
        [&[1, 0x42, ask][..], &pads.concat()].concat()
    }

    const NONE: [u8; 8] = [0xFF; 8];
    const READ: [u8; 8] = [0x42, 0, 0, 0, 0, 0, 0, 0];

    #[test]
    fn a_multitap_has_a_pad_in_each_place() {
        let mut s = Sio::new();
        for (n, pad) in s.pads[..4].iter_mut().enumerate() {
            pad.set_buttons(1 << (4 + n));
        }
        // A pad in the port itself knows only its own address.
        assert!(tap(&mut s, &[2]).is_empty());
        s.plug(0, Some(MULTITAP));
        for n in 0..4 {
            let r = tap(&mut s, &[1 + n, 0x42, 0, 0, 0]);
            assert_eq!(r, [0x41, 0x5A, 0xFF ^ 0x10 << n, 0xFF]);
        }
        s.connect(2, false);
        assert!(tap(&mut s, &[3]).is_empty());
        assert!(tap(&mut s, &[5]).is_empty());
        // Of the cards, only the first is there.
        let r = tap(&mut s, &[0x81, b'S', 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(r[8], 0x80);
        for card in 0x82..=0x84 {
            assert!(tap(&mut s, &[card]).is_empty());
        }
        // The other port has a pad of its own.
        s.pads[4].set_buttons(1 << 3);
        let r = pad(&mut s, true, &[0x01, 0x42, 1, 0, 0]);
        assert_eq!(r[1..], [0x41, 0x5A, 0xF7, 0xFF]);
        let r = pad(&mut s, true, &[0x01, 0x42, 0, 0, 0]);
        assert_eq!(r[1..3], [0x41, 0x5A]);
    }

    #[test]
    fn a_multitap_gives_all_its_pads_when_asked() {
        let mut s = Sio::new();
        s.plug(0, Some(MULTITAP));
        s.connect(2, false);
        s.pads[0].set_buttons(1 << 4);
        s.pads[3].set_buttons(1 << 7 | 1 << 16); // left, and to analog mode
        // Asked for in one transfer, they come in the next.
        assert_eq!(tap(&mut s, &[1, 0x42, 1, 0, 0])[0], 0x41);
        let r = tap(&mut s, &all(0, [READ; 4]));
        assert_eq!(r[..2], [0x80, 0x5A]);
        assert_eq!(r[2..10], [0x41, 0x5A, 0xEF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
        assert_eq!(r[10..18], [0x41, 0x5A, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
        assert_eq!(r[18..26], NONE);
        assert_eq!(r[26..], [0x73, 0x5A, 0x7F, 0xFF, 0x80, 0x80, 0x80, 0x80]);
        // Not asked for again, they don't.
        assert_eq!(tap(&mut s, &[1, 0x42, 0, 0, 0])[0], 0x41);
        assert_eq!(tap(&mut s, &[1, 0x42, 0, 0, 0])[0], 0x41);
        // A card's transfer between makes no difference.
        tap(&mut s, &[1, 0x42, 1, 0, 0]);
        tap(&mut s, &[0x81, b'S', 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(tap(&mut s, &all(0, [READ; 4]))[0], 0x80);
        // Anything but a read ends early, and the pads hear nothing of it.
        let r = tap(&mut s, &[1, 0x42, 1, 0, 0]);
        assert_eq!(r[..2], [0x41, 0x5A]);
        assert_eq!(tap(&mut s, &[1, 0x43, 0, 1]), [0x80, 0x5A, 0xFF]);
        assert_eq!(tap(&mut s, &[1, 0x42, 0, 0, 0])[0], 0x41);
        // Asked for by any of the pads, and with none left there is nothing
        // past what the Multitap is.
        tap(&mut s, &[4, 0x42, 1, 0, 0, 0, 0, 0, 0]);
        for n in 0..4 {
            s.connect(n, false);
        }
        assert_eq!(tap(&mut s, &[1, 0x42, 0]), [0x80, 0x5A]);
    }

    #[test]
    fn a_multitaps_pads_take_their_commands_a_transfer_late() {
        let mut s = Sio::new();
        s.plug(0, Some(MULTITAP));
        tap(&mut s, &[1, 0x42, 1, 0, 0]);
        let config = |on| [0x43, 0, on, 0, 0, 0, 0, 0];
        // The second pad alone goes to config mode, analog mode, and back.
        let second = |command| all(1, [READ, command, READ, READ]);
        tap(&mut s, &second(config(1)));
        assert_eq!(s.pads[1].id(), 0x41, "not sent yet");
        tap(&mut s, &second([0x44, 0, 1, 3, 0, 0, 0, 0]));
        assert_eq!(s.pads[1].id(), 0xF3);
        tap(&mut s, &second([0x4D, 0, 0, 1, 0xFF, 0xFF, 0xFF, 0xFF]));
        tap(&mut s, &second(config(0)));
        tap(&mut s, &second([0x42, 0, 1, 0x80, 0, 0, 0, 0]));
        let r = tap(&mut s, &all(1, [[0; 8]; 4]));
        assert_eq!(r[10], 0x73);
        assert_eq!(s.pads[1].motors(), [0x80 as f32 / 255.0, 1.0]);
        assert_eq!(s.pads[0].motors(), [0.0; 2]);
        // Zeros are no command: the pads refuse them, and the transfer ends.
        assert_eq!(tap(&mut s, &[1, 0x42, 1, 0]), [0x80, 0x5A, 0x41]);
        // It then starts over with reads.
        assert_eq!(tap(&mut s, &all(0, [READ; 4]))[10], 0x73);
    }

    #[test]
    fn a_device_changed_in_a_transfer_ends_it() {
        let begin = |s: &mut Sio, bytes: &[u8]| {
            s.write(0, 0x1F80_104A, 0);
            s.write(0, 0x1F80_104A, 0x1003);
            talk(s, bytes)
        };
        let mut s = Sio::new();
        s.pads[0].set_buttons(1 << 16 | 1 << 4);
        begin(&mut s, &[0x01, 0x42, 0]);
        s.plug(0, Some(MULTITAP));
        assert_eq!(talk(&mut s, &[0; 4]), [0xFF; 4]);
        assert_eq!(s.pads[0].id(), 0x41, "it lost its power");
        // The Multitap's long transfer, and what it was asked for.
        begin(&mut s, &[0x01, 0x42, 1, 0, 0]);
        begin(&mut s, &[0x01, 0x42, 1, 0, 0]);
        s.plug(0, Some(0));
        assert_eq!(talk(&mut s, &[0; 40]), [0xFF; 40]);
        s.plug(0, Some(MULTITAP));
        let r = begin(&mut s, &[0x01, 0x42, 0, 0, 0]);
        assert_eq!(r, [0xFF, 0x41, 0x5A, 0xEF, 0xFF], "still held");
        // The card's goes on: it is the same card.
        begin(&mut s, &[0x81, b'S', 0, 0]);
        s.plug(0, None);
        assert_eq!(talk(&mut s, &[0; 6])[5], 0x80);
    }
}
