//! The hardware around the CPU: memory, ports, controllers, and the clock
//! that drives the [`Vdp`] and [`Psg`].
//!
//! The CPU's addresses are the cartridge up to `BFFF`, then 8 KiB of RAM,
//! twice. Everything else is on ports, which decode few address lines, so
//! each has many mirrors.

use crate::cart::Cartridge;
use crate::cpu::{Cpu, CpuError};
use crate::header::{Header, HeaderError, Model, Region};
use crate::psg::Psg;
use crate::vdp::Vdp;
use hoist_interp::Bus;
use hoist_isa_z80::{IN, OUT};

/// A controller's buttons, and the console's own, in the bit order of
/// [`Console::set_buttons`]. `b` is button 1 and `a` button 2; `start` is the
/// Game Gear's Start, and the Pause button on the Master System itself.
pub const BUTTONS: [&str; 7] = ["up", "down", "left", "right", "b", "a", "start"];
const START: u8 = 0x40;
/// The buttons on a controller.
const PAD: u8 = 0x3F;

/// Port `3F` after a reset: every pin an input.
const PINS_IN: u8 = 0xFF;

/// The Master System's port `3E`, as the BIOS leaves it with a cartridge: what
/// is switched off.
const CARTRIDGE_ON: u8 = 0xAB;
const CARTRIDGE_OFF: u8 = 0x40;
const RAM_OFF: u8 = 0x10;
/// The controllers.
const IO_OFF: u8 = 0x04;

pub struct Machine {
    pub cart: Cartridge,
    pub vdp: Vdp,
    pub psg: Psg,
    model: Model,
    region: Region,
    ram: Box<[u8; 0x2000]>,
    /// Buttons held on each controller.
    buttons: [u8; 2],
    /// Port `3F`: which of the controller ports' TR and TH pins are outputs,
    /// and what they output.
    pins: u8,
    /// Port `3E`: what is switched off.
    off: u8,
    /// The Pause button was pressed: an NMI the CPU hasn't taken yet.
    pub nmi: bool,
    /// The Game Gear's link port registers, `01` to `05`.
    link: [u8; 5],
}

impl Machine {
    pub fn ram(&self) -> &[u8] {
        &self.ram[..]
    }

    pub fn new(cart: Cartridge, header: &Header) -> Self {
        let mut ram = Box::new([0; 0x2000]);
        // The BIOS leaves what it last wrote to port 3E here for games.
        ram[0] = CARTRIDGE_ON;
        Machine {
            cart,
            vdp: Vdp::new(header.model, header.standard),
            psg: Psg::new(header.standard),
            model: header.model,
            region: header.region,
            ram,
            buttons: [0; 2],
            pins: PINS_IN,
            off: CARTRIDGE_ON,
            nmi: false,
            link: [0x7F, 0xFF, 0x00, 0xFF, 0x00],
        }
    }

    /// The buttons held on each controller.
    pub fn buttons(&self) -> [u8; 2] {
        self.buttons
    }

    /// Hold the buttons of a console before this one: nothing is pressed anew.
    pub fn hold(&mut self, buttons: [u8; 2]) {
        self.buttons = buttons;
    }

    pub fn set_buttons(&mut self, port: usize, mask: u8) {
        let Some(held) = self.buttons.get_mut(port) else {
            return;
        };
        let pressed = mask & !*held;
        *held = mask;
        if self.model == Model::MasterSystem && port == 0 && pressed & START != 0 {
            self.nmi = true;
        }
    }

    // ---- memory ----

    /// Read a byte. Memory has no side effects.
    #[inline]
    pub fn peek(&self, addr: u16) -> u8 {
        if addr >= 0xC000 {
            if self.off & RAM_OFF != 0 {
                return 0xFF;
            }
            self.ram[addr as usize & 0x1FFF]
        } else {
            self.cart.read(addr)
        }
    }

    /// The `len` bytes of the console's RAM from `addr`, if they are in one
    /// piece.
    pub(crate) fn ram_at(&self, addr: u16, len: usize) -> Option<&[u8]> {
        let on = addr >= 0xC000 && self.off & RAM_OFF == 0;
        on.then(|| self.ram[addr as usize & 0x1FFF..].get(..len))?
    }

    /// Write a byte. Returns whether that was to the mapper, so what is
    /// mapped may have changed.
    #[inline]
    pub fn poke(&mut self, addr: u16, v: u8) -> bool {
        if addr >= 0xC000 {
            if self.off & RAM_OFF == 0 {
                self.ram[addr as usize & 0x1FFF] = v;
            }
            addr >= 0xFFFC && self.cart.write_high(addr, v)
        } else {
            self.cart.write(addr, v)
        }
    }

    /// The ROM bank mapped at `addr`, or `None` in RAM or where nothing is.
    #[inline]
    pub fn code_bank(&self, addr: u16) -> Option<u16> {
        if addr >= 0xC000 {
            None
        } else {
            self.cart.bank(addr)
        }
    }

    // ---- ports ----

    pub fn port_in(&mut self, port: u32) -> u8 {
        let port = port as u8;
        if self.model == Model::GameGear {
            match port {
                0x00 => return self.start_port(),
                0x01..=0x05 => return self.link[port as usize - 1],
                // Its other ports have fewer mirrors.
                0x06..=0x3F | 0xC2..=0xDB | 0xDE..=0xFF => return 0xFF,
                _ => {}
            }
        }
        match (port & 0xC0, port & 1) {
            (0x40, 0) => self.vdp.v_counter(),
            (0x40, _) => self.vdp.h_counter(),
            (0x80, 0) => self.vdp.read_data(),
            (0x80, _) => self.vdp.read_status(),
            (0xC0, _) if self.off & IO_OFF != 0 => 0xFF,
            (0xC0, 0) => self.pads()[0],
            (0xC0, _) => self.pads()[1],
            _ => 0xFF,
        }
    }

    pub fn port_out(&mut self, port: u32, v: u8) {
        let port = port as u8;
        if self.model == Model::GameGear && port < 7 {
            match port {
                0x06 => self.psg.write_stereo(v),
                0x01..=0x05 => self.link[port as usize - 1] = v,
                _ => {}
            }
            return;
        }
        match (port & 0xC0, port & 1) {
            // The Game Gear has no such switches.
            (0x00, 0) if self.model == Model::MasterSystem => {
                self.off = v;
                self.cart.on = v & CARTRIDGE_OFF == 0;
            }
            (0x00, 0) => {}
            (0x00, _) => self.write_pins(v),
            (0x40, _) => self.psg.write(v),
            (0x80, 0) => self.vdp.write_data(v),
            (0x80, _) => {
                self.vdp.write_control(v);
            }
            _ => {}
        }
    }

    /// The Game Gear's port `00`: Start, and where it was sold. All of them
    /// say NTSC.
    fn start_port(&self) -> u8 {
        let start = if self.buttons[0] & START != 0 {
            0
        } else {
            0x80
        };
        let export = if self.region == Region::Export {
            0x40
        } else {
            0
        };
        start | export
    }

    /// The level of a controller port's pin, TR (0) or TH (1), with a button
    /// on it or not: what port `3F` puts out, or what the button makes it.
    fn pin(&self, port: usize, pin: usize, pressed: bool) -> bool {
        let shift = port * 2 + pin;
        // Japanese machines have no outputs there.
        if self.pins >> shift & 1 != 0 || self.region == Region::Japan {
            !pressed
        } else {
            self.pins >> (shift + 4) & 1 != 0
        }
    }

    fn write_pins(&mut self, v: u8) {
        let before = [0, 1].map(|port| self.pin(port, 1, false));
        self.pins = v;
        // TH rising is how a light gun reports the beam: it holds the
        // horizontal counter.
        if (0..2).any(|port| !before[port] && self.pin(port, 1, false)) {
            self.vdp.latch_h();
        }
    }

    /// Ports `DC` and `DD`: both controllers, 0 for a button held.
    fn pads(&self) -> [u8; 2] {
        let [a, b] = self.buttons.map(|b| b & PAD);
        let bit = |high: bool, n: u8| (high as u8) << n;
        let first = !a & 0x1F | bit(self.pin(0, 0, a & 0x20 != 0), 5) | (!b & 3) << 6;
        let second = !b >> 2 & 0x07
            | bit(self.pin(1, 0, b & 0x20 != 0), 3)
            // The Reset button, and a pin of the cartridge slot.
            | 0x30
            | bit(self.pin(0, 1, false), 6)
            | bit(self.pin(1, 1, false), 7);
        [first, second]
    }

    // ---- time ----

    /// Advance the rest of the machine by `cycles` CPU T-states.
    pub fn tick(&mut self, cycles: u32) {
        self.vdp.step(cycles);
        self.psg.step(cycles);
    }

    /// Start a frame. Returns the most T-states it can take: one frame's
    /// worth and some, should the game change the picture's height past its
    /// end.
    pub fn start_frame(&mut self) -> u64 {
        self.psg.samples.clear();
        self.vdp.frame_done = false;
        self.vdp.frame_cycles() as u64 + 1000
    }
}

impl Bus for Machine {
    fn read8(&mut self, addr: u32) -> u8 {
        self.peek(addr as u16)
    }

    fn write8(&mut self, addr: u32, v: u8) {
        self.poke(addr as u16, v);
    }

    fn call(&mut self, func: u16, args: &[u32]) -> u32 {
        match func {
            IN => self.port_in(args[0]) as u32,
            OUT => {
                self.port_out(args[0], args[1] as u8);
                0
            }
            _ => unreachable!("the Z80 has no function {func}"),
        }
    }
}

/// A whole console: the CPU, through the interpreter, and the hardware.
pub struct Console {
    pub cpu: Cpu,
    pub machine: Machine,
    pub header: Header,
}

impl Console {
    /// Power on with `rom`, as its BIOS starts a game.
    pub fn new(rom: &[u8]) -> Result<Self, HeaderError> {
        let header = Header::parse(rom)?;
        let cart = Cartridge::new(rom, &header);
        Ok(Console {
            cpu: Cpu::after_bios(),
            machine: Machine::new(cart, &header),
            header,
        })
    }

    /// Run until the picture is complete.
    pub fn run_frame(&mut self) -> Result<(), CpuError> {
        let limit = self.cpu.cycles + self.machine.start_frame();
        while !self.machine.vdp.frame_done && self.cpu.cycles < limit {
            self.cpu.step(&mut self.machine)?;
        }
        Ok(())
    }

    pub fn set_buttons(&mut self, port: usize, mask: u8) {
        self.machine.set_buttons(port, mask);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::header::{BANK, Mapper, Standard};

    fn machine(model: Model, region: Region) -> Machine {
        let header = Header {
            model,
            region,
            standard: Standard::Ntsc,
            mapper: Mapper::None,
            sega: None,
            title: None,
        };
        Machine::new(Cartridge::new(&[0x12; 2 * BANK], &header), &header)
    }

    #[test]
    fn pause_is_an_nmi_once_a_press() {
        let mut m = machine(Model::MasterSystem, Region::Export);
        m.set_buttons(1, START);
        assert!(!m.nmi);
        m.set_buttons(0, START);
        assert!(std::mem::take(&mut m.nmi));
        m.set_buttons(0, START | 1);
        assert!(!m.nmi);
        // The controllers don't have it.
        assert_eq!(m.port_in(0xDC), 0xFE);
    }

    #[test]
    fn start_is_on_a_port_of_the_game_gears() {
        let mut m = machine(Model::GameGear, Region::Export);
        assert_eq!(m.port_in(0), 0xC0);
        m.set_buttons(0, START);
        assert_eq!((m.port_in(0), m.nmi), (0x40, false));
        assert_eq!(machine(Model::GameGear, Region::Japan).port_in(0), 0x80);
    }

    #[test]
    fn both_controllers() {
        let mut m = machine(Model::MasterSystem, Region::Export);
        // Up and button 2, then down, left and button 1.
        m.set_buttons(0, 0x21);
        m.set_buttons(1, 0x16);
        assert_eq!((m.port_in(0xDC), m.port_in(0xDD)), (0x5E, 0xFA));
        // The ports have mirrors.
        assert_eq!((m.port_in(0xC0), m.port_in(0xFF)), (0x5E, 0xFA));
    }

    #[test]
    fn only_export_consoles_drive_the_controller_pins() {
        for (region, driven) in [(Region::Export, 0x00), (Region::Japan, 0xC0)] {
            let mut m = machine(Model::MasterSystem, region);
            m.port_out(0x3F, 0xF5);
            assert_eq!(m.port_in(0xDD) & 0xC0, 0xC0);
            m.port_out(0x3F, 0x55);
            assert_eq!(m.port_in(0xDD) & 0xC0, driven);
        }
    }

    #[test]
    fn port_3e_switches_memory_off() {
        let mut m = machine(Model::MasterSystem, Region::Export);
        assert_eq!((m.peek(0xC000), m.peek(0)), (0xAB, 0x12));
        m.port_out(0x3E, 0xAB | CARTRIDGE_OFF | RAM_OFF | IO_OFF);
        m.poke(0xC001, 5);
        assert_eq!((m.peek(0xC000), m.peek(0)), (0xFF, 0xFF));
        assert_eq!((m.code_bank(0), m.port_in(0xDC)), (None, 0xFF));
        m.port_out(0x3E, 0xAB);
        assert_eq!((m.peek(0xE000), m.peek(0xC001)), (0xAB, 0));
    }
}
