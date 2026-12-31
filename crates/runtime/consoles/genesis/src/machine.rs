//! The Mega Drive around the 68000: the memory map, the I/O chip, transfers
//! to the VDP, and the run loop that drives the CPU through the IR
//! interpreter.
//!
//! Time is counted in master clocks, 7 for each of the 68000's cycles and 15
//! for the Z80's. An instruction's whole time is counted before it runs, and
//! each address it gives the bus says how long before its end the access is,
//! so the hardware is brought up to that very moment. Anything that makes
//! the CPU wait is added on. Compiled code counts the same way, so the two
//! agree clock for clock.
//!
//! In between, the rest of the console is caught up at each line's start and
//! when the vertical interrupt comes ([`Machine::boundary`]): that is also
//! where interrupts are taken, unless a register write or a change of the
//! CPU's interrupt mask means that one may be due sooner
//! ([`Machine::replan`]).

use crate::cart::{CartError, Cartridge, Region};
use crate::cpu::{self, CYCLE, LONGEST, RAM};
use crate::pads::{self, EMPTY, J_CART, PADS, PLACES, PORT_PADS, Pad, Port, TeamPlayer};
use crate::sound::Sound;
use crate::vdp::{Transfer, Vdp};
use crate::z80::Z80;
use hoist_core::pages::PageLog;
use hoist_core::{Misses, Plugs};
use hoist_interp::{Bus, Event, Registers, Scratch, execute};
use hoist_ir::{Inst, Size};
use hoist_isa_68000::{self as isa, access_time, exception, sys};
use std::rc::Rc;

/// What an open bus reads.
const OPEN: u16 = 0xFFFF;

#[derive(Debug, PartialEq, Eq)]
pub enum CpuError {
    /// A fault while taking a fault: the CPU stops for good.
    DoubleFault { pc: u32 },
}

impl std::fmt::Display for CpuError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CpuError::DoubleFault { pc } => {
                write!(f, "the 68000 stopped at {pc:06x}: its stack is unusable")
            }
        }
    }
}

impl std::error::Error for CpuError {}

/// What the CPU does from an instruction boundary on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Next {
    FrameDone,
    /// Run instructions until the clock is at this.
    Run(u64),
}

pub struct Machine {
    pub cart: Cartridge,
    pub vdp: Vdp,
    pub sound: Sound,
    pub z80: Z80,
    pub ram: Box<[u8; 0x1_0000]>,
    /// The controllers, by number.
    pub pads: [Pad; PADS],
    /// What is plugged into the console's two ports, and the J-Cart's.
    plugs: Plugs<4, PADS>,
    /// Each port's Team Player, for when it has one.
    team_players: [TeamPlayer; 2],
    ports: [Port; 3],
    pub region: Region,
    /// Master clocks since power-on, including the instruction being run.
    pub clock: u64,
    /// An interrupt may be due sooner than the last [`Next::Run`] said, or
    /// what the 68000 runs may have changed: the Z80 wrote to RAM, or the
    /// cartridge's banks were set.
    pub replan: bool,
    /// The instruction just run ended by turning on an interrupt that was
    /// waiting, which the CPU sees too late to take it before the next one.
    late: bool,
    /// From when to when a transfer to the VDP last had the 68000's bus.
    pub(crate) transfer_time: (u64, u64),
}

impl Machine {
    pub fn new(cart: Cartridge) -> Machine {
        let region = cart.header.region;
        Machine {
            cart,
            vdp: Vdp::new(region == Region::Europe),
            sound: Sound::new(),
            z80: Z80::new(),
            ram: vec![0; 0x1_0000].try_into().expect("64 KiB"),
            pads: [Pad::new(); PADS],
            plugs: Plugs::default(),
            team_players: [TeamPlayer::new(); 2],
            ports: [Port::new(); 3],
            region,
            clock: 0,
            replan: false,
            late: false,
            transfer_time: (0, 0),
        }
    }

    /// The master clock, per second.
    pub fn hz(&self) -> u32 {
        match self.region {
            Region::Europe => 53_203_424,
            _ => 53_693_175,
        }
    }

    pub fn fps(&self) -> f64 {
        self.hz() as f64 / (crate::vdp::LINE * self.vdp.lines as u64) as f64
    }

    // ---- between instructions ----

    /// Catch the console up at an instruction boundary, and take the
    /// interrupt that is due, if any.
    pub fn boundary(
        &mut self,
        regs: &mut [u32],
        pc: &mut u32,
        stopped: &mut bool,
    ) -> Result<Next, CpuError> {
        loop {
            self.vdp.advance(self.clock);
            self.sync_z80(self.clock);
            // Whatever the Z80 did until now, the rest of this looks at.
            self.replan = false;
            self.clock += std::mem::take(&mut self.z80.stolen);
            if std::mem::take(&mut self.vdp.frame_done) {
                self.sound.run(self.clock);
                return Ok(Next::FrameDone);
            }
            if std::mem::take(&mut self.late) {
                // For one instruction.
                return Ok(Next::Run(self.clock + 1));
            }
            let level = self.vdp.interrupt();
            if exception::takes(regs, level) {
                *stopped = false;
                self.vdp.acknowledge();
                self.clock += cpu::INTERRUPT;
                let at = exception::interrupt(regs, &mut Direct(self), *pc, level);
                *pc = at.ok_or(CpuError::DoubleFault { pc: *pc })?;
                continue;
            }
            let next = self.vdp.next_event();
            if !*stopped {
                return Ok(Next::Run(next));
            }
            // Nothing else ends a STOP.
            let wait = next.saturating_sub(self.clock).max(1);
            self.clock += wait.next_multiple_of(CYCLE as u64);
        }
    }

    /// Run the Z80 up to `t`, and tell it of the VDP's interrupt first.
    fn sync_z80(&mut self, t: u64) {
        if let Some(at) = self.vdp.vint_at.take() {
            self.run_z80(at.min(t));
            self.z80.vint(at);
        }
        self.run_z80(t);
    }

    // ---- memory ----

    /// Read cartridge or RAM without side effects: instruction fetches, and
    /// what transfers to the VDP read.
    #[inline]
    pub fn read_plain(&self, addr: u32) -> u16 {
        let addr = addr & 0xFF_FFFE;
        match addr >> 21 {
            0 | 1 => self.cart.read(addr, |th| {
                [0, 1].map(|n| self.lines(2 + n, J_CART[n], |pad| pad.read_plain(th)))
            }),
            7 => {
                let at = addr as usize & 0xFFFF;
                u16::from_be_bytes([self.ram[at], self.ram[at + 1]])
            }
            _ => OPEN,
        }
    }

    pub fn peek(&self, addr: u32) -> u8 {
        self.read_plain(addr).to_be_bytes()[addr as usize & 1]
    }

    /// When the access at `addr`, as the bus is given it, is.
    #[inline]
    fn time(&self, addr: u32) -> u64 {
        self.clock - (access_time(addr) * CYCLE) as u64
    }

    /// Make the CPU wait from `t` until `until`.
    fn wait(&mut self, t: u64, until: u64) {
        self.clock += until.saturating_sub(t).next_multiple_of(CYCLE as u64);
    }

    /// Read a word, at an even address with its time in the top byte.
    #[inline]
    pub fn read16(&mut self, addr: u32) -> u16 {
        if is_hardware(addr) {
            self.read_io(addr, None)
        } else {
            self.read_plain(addr)
        }
    }

    /// Read a long: two words, the second 4 cycles after the first.
    #[inline]
    pub fn read32(&mut self, addr: u32) -> u32 {
        (self.read16(addr) as u32) << 16 | self.read16(second(addr)) as u32
    }

    #[inline]
    pub fn write32(&mut self, addr: u32, v: u32) {
        self.write16(addr, (v >> 16) as u16);
        self.write16(second(addr), v as u16);
    }

    #[inline]
    pub fn read8(&mut self, addr: u32) -> u8 {
        let v = if is_hardware(addr) {
            self.read_io(addr & !1, Some(addr & 1))
        } else {
            self.read_plain(addr)
        };
        v.to_be_bytes()[addr as usize & 1]
    }

    #[inline]
    pub fn write16(&mut self, addr: u32, v: u16) {
        if addr >> 21 & 7 == 7 {
            let at = addr as usize & 0xFFFE;
            self.ram[at..at + 2].copy_from_slice(&v.to_be_bytes());
        } else {
            self.write_io(addr, v, None);
        }
    }

    #[inline]
    pub fn write8(&mut self, addr: u32, v: u8) {
        if addr >> 21 & 7 == 7 {
            self.ram[addr as usize & 0xFFFF] = v;
        } else {
            // The CPU puts a byte on both halves of the bus.
            self.write_io(addr & !1, v as u16 * 0x101, Some(addr & 1));
        }
    }

    /// Read outside the cartridge and RAM: a word, or the byte of it that
    /// `byte` names (0 the upper), in its place.
    #[inline(never)]
    fn read_io(&mut self, addr: u32, byte: Option<u32>) -> u16 {
        let t = self.time(addr);
        let addr = addr & 0xFF_FFFF;
        match addr >> 16 {
            0xA0 => {
                self.sync_z80(t);
                self.clock += CYCLE as u64;
                if !self.z80.granted(t) {
                    return OPEN;
                }
                // A word is its upper byte, twice.
                let v = match addr & 0x7FFF {
                    a @ 0..0x4000 => self.z80.ram[(a | byte.unwrap_or(0)) as usize & 0x1FFF],
                    0x4000..0x6000 => {
                        self.sound.run(t);
                        self.sound.ym.read(t)
                    }
                    _ => 0xFF,
                };
                v as u16 * 0x101
            }
            0xA1 => match addr >> 8 & 0xFF {
                0x00 if addr & 0xFF < 0x20 => self.read_port(addr >> 1 & 0xF, t) as u16 * 0x101,
                0x11 => {
                    self.sync_z80(t);
                    // The other bits aren't driven.
                    0xFEFF | (!self.z80.granted(t) as u16) << 8
                }
                _ => OPEN,
            },
            0xC0..0xE0 => {
                let (v, until) = self.read_vdp(addr & 0x1E, t);
                self.wait(t, until);
                v
            }
            _ => OPEN,
        }
    }

    /// Write outside RAM: a word, or the byte of it that `byte` names.
    #[inline(never)]
    fn write_io(&mut self, addr: u32, v: u16, byte: Option<u32>) {
        let t = self.time(addr);
        let addr = addr & 0xFF_FFFF;
        let [high, low] = v.to_be_bytes();
        match addr >> 16 {
            0..0x40 => self.cart.write(addr, v, byte),
            0xA0 => {
                self.sync_z80(t);
                self.clock += CYCLE as u64;
                if !self.z80.granted(t) {
                    return;
                }
                let at = addr | byte.unwrap_or(0);
                match at & 0x7FFF {
                    a @ 0..0x4000 => self.z80.ram[a as usize & 0x1FFF] = high,
                    a @ 0x4000..0x6000 => {
                        self.sound.run(t);
                        self.sound.ym.write(t, a & 3, high);
                    }
                    0x6000..0x6100 => self.z80.set_bank(high),
                    _ => {}
                }
            }
            0xA1 => match addr >> 8 & 0xFF {
                0x00 if addr & 0xFF < 0x20 && byte != Some(0) => {
                    self.write_port(addr >> 1 & 0xF, low, t)
                }
                0x11 if byte != Some(1) => {
                    self.sync_z80(t);
                    self.z80.bus_request = high & 1 != 0;
                }
                0x12 if byte != Some(1) => {
                    self.sync_z80(t);
                    let reset = high & 1 == 0;
                    if reset && !self.z80.reset {
                        self.z80.restart();
                        self.sound.run(t);
                        self.sound.ym.reset();
                    }
                    self.z80.reset = reset;
                }
                0x30 if byte != Some(0) => {
                    self.cart.write_register(addr | 1, low);
                    self.replan = true;
                }
                _ => {}
            },
            0xC0..0xE0 => {
                let port = addr & 0x1E | byte.unwrap_or(0);
                self.vdp.advance(t);
                let before = self.vdp.interrupt();
                let until = self.write_vdp(port, v, byte.is_some(), t);
                self.late = self.vdp.interrupt() > before;
                self.wait(t, until);
            }
            _ => {}
        }
    }

    // ---- the I/O chip ----

    fn read_port(&mut self, n: u32, t: u64) -> u8 {
        match n {
            // Where the console was sold, no disk drive, the first version.
            0 => match self.region {
                Region::Japan => 0x20,
                Region::Americas => 0xA0,
                Region::Europe => 0xE0,
            },
            1..=3 => {
                let n = n as usize - 1;
                let lines = if n < 2 { self.port_lines(n, t) } else { EMPTY };
                self.ports[n].read(lines)
            }
            4..=6 => self.ports[n as usize - 4].control,
            7 | 10 | 13 => self.ports[(n as usize - 7) / 3].serial,
            _ => 0,
        }
    }

    /// The lines of the J-Cart's pad with this number, which `read` gives, if
    /// it is in `port`.
    fn lines(&self, port: usize, pad: usize, read: impl FnOnce(&Pad) -> u8) -> u8 {
        self.pad(port, pads::PAD, pad).map_or(EMPTY, read)
    }

    /// The pad with this number, if it is in `device`, and that in `port`.
    fn pad(&self, port: usize, device: u32, pad: usize) -> Option<&Pad> {
        let there = self.plugs.has(port, device, pad);
        there.then(|| &self.pads[pad])
    }

    /// The lines of what is in one of the console's own ports.
    fn port_lines(&self, port: usize, t: u64) -> u8 {
        let Some(device) = self.plugs.device(port) else {
            return EMPTY;
        };
        let first = self.pad(port, device, PORT_PADS[port]);
        match device {
            pads::PAD => first.map_or(EMPTY, |pad| pad.read(t)),
            pads::THREE_BUTTON_PAD => {
                let th = self.ports[port].th();
                first.map_or(EMPTY, |pad| pad.read_plain(th))
            }
            pads::TEAM_PLAYER => self.team_players[port].read(),
            pads::FOUR_WAY_PLAY if port == 0 => {
                // Without its second plug, nothing drives what picks.
                let both = self.plugs.device(1) == Some(device);
                let picked = if both { self.ports[1].out() } else { 0xFF };
                pads::four_way_play(picked, |n| {
                    let pad = self.pad(port, device, n);
                    pad.map_or(EMPTY, |pad| pad.read(t))
                })
            }
            _ => EMPTY,
        }
    }

    /// Put `device` into `port`, or leave it empty.
    pub fn plug(&mut self, port: u32, device: Option<u32>) {
        let n = port as usize;
        if n >= 4 || self.plugs.device(n) == device {
            return;
        }
        self.plugs.plug(port, device);
        if n < 2 {
            self.pads[n * PLACES..][..PLACES]
                .iter_mut()
                .for_each(Pad::restart);
            self.team_players[n] = TeamPlayer::new();
            self.select(n, self.clock);
        }
    }

    pub fn connect(&mut self, controller: u32, connected: bool) {
        self.plugs.connect(controller, connected);
    }

    /// What outlives the console being switched off: what is plugged in, and
    /// held.
    pub fn keep_controllers(&mut self, old: &Machine) {
        for (new, old) in self.pads.iter_mut().zip(&old.pads) {
            new.buttons = old.buttons;
        }
        self.plugs = old.plugs;
    }

    /// Give what is in `port` the levels of the lines the console drives.
    fn select(&mut self, port: usize, t: u64) {
        let th = self.ports[port].th();
        let first = port * PLACES;
        for pad in &mut self.pads[first..first + PLACES] {
            pad.select(th, t);
        }
        if self.plugs.device(port) == Some(pads::TEAM_PLAYER) {
            let held = std::array::from_fn(|n| {
                let pad = self.pad(port, pads::TEAM_PLAYER, first + n);
                pad.map(|pad| pad.buttons)
            });
            let tr = self.ports[port].out() & 0x20 != 0;
            self.team_players[port].select(th, tr, held);
        }
    }

    fn write_port(&mut self, n: u32, v: u8, t: u64) {
        let port = match n {
            1..=3 => {
                self.ports[n as usize - 1].data = v;
                n as usize - 1
            }
            4..=6 => {
                self.ports[n as usize - 4].control = v;
                n as usize - 4
            }
            7 | 10 | 13 => {
                self.ports[(n as usize - 7) / 3].serial = v;
                return;
            }
            _ => return,
        };
        if port < 2 {
            self.select(port, t);
        }
    }

    // ---- the VDP ----

    /// Read the VDP's port at `port`, an even offset. Returns until when the
    /// CPU waits, too.
    pub(crate) fn read_vdp(&mut self, port: u32, t: u64) -> (u16, u64) {
        match port {
            0..4 => self.vdp.read_data(t),
            4..8 => (self.vdp.read_status(t), t),
            8..0x10 => (self.vdp.read_counters(t), t),
            _ => (OPEN, t),
        }
    }

    /// Write the VDP's port at `port`. Returns until when the CPU waits.
    pub(crate) fn write_vdp(&mut self, port: u32, v: u16, byte: bool, t: u64) -> u64 {
        match port {
            0..4 => return self.vdp.write_data(t, v),
            4..8 => {
                self.replan = true;
                if let Some(transfer) = self.vdp.write_control(t, v) {
                    return self.transfer(transfer, t);
                }
            }
            0x10..0x18 if !byte || port & 1 != 0 => {
                self.sync_z80(t);
                self.sound.run(t);
                self.sound.psg.write(v as u8);
            }
            _ => {}
        }
        t
    }

    /// Move words to the VDP from `t` on, for which the 68000 stops. Returns
    /// when it is done.
    fn transfer(&mut self, transfer: Transfer, t: u64) -> u64 {
        // The Z80 has to be there, to wait for the bus from now on.
        self.sync_z80(t);
        let mut at = t;
        let source = transfer.source;
        for i in 0..transfer.words {
            // It counts within 128 KiB.
            let addr = source & 0xFE_0000 | (source + 2 * i) & 0x1_FFFF;
            at = self.vdp.transfer_word(at, self.read_plain(addr));
        }
        self.vdp.transfer_end(transfer);
        self.transfer_time = (t, at);
        at
    }
}

/// Whether a read of the bus address `addr` is of neither the cartridge nor RAM.
#[inline]
pub(crate) fn is_hardware(addr: u32) -> bool {
    !matches!(addr >> 21 & 7, 0 | 1 | 7)
}

/// The bus address of a long's second word, from its first's.
#[inline]
fn second(addr: u32) -> u32 {
    (addr & !isa::ADDRESS).wrapping_sub(2 << 24) | (addr + 2) & isa::ADDRESS
}

/// The CPU's memory outside its instructions: the frames of exceptions.
struct Direct<'a>(&'a mut Machine);

impl exception::Memory for Direct<'_> {
    fn write_word(&mut self, addr: u32, value: u16) {
        self.0.write16(addr & isa::ADDRESS & !1, value);
    }

    fn read_word(&mut self, addr: u32) -> u16 {
        self.0.read16(addr & isa::ADDRESS & !1)
    }
}

/// The CPU's memory while an instruction runs: at an odd address, the first
/// word access is noted and nothing after it happens.
struct CpuBus<'a> {
    m: &'a mut Machine,
    fault: Option<exception::Fault>,
}

impl Bus for CpuBus<'_> {
    fn read8(&mut self, addr: u32) -> u8 {
        if self.fault.is_some() {
            return 0;
        }
        self.m.read8(addr)
    }

    fn write8(&mut self, addr: u32, v: u8) {
        if self.fault.is_none() {
            self.m.write8(addr, v);
        }
    }

    fn read(&mut self, addr: u32, size: Size) -> u32 {
        if self.fault.is_some() {
            return 0;
        }
        if addr & 1 != 0 {
            self.fault = Some(exception::Fault {
                addr,
                write: false,
                value: 0,
            });
            return 0;
        }
        match size {
            Size::Word => self.m.read32(addr),
            _ => self.m.read16(addr) as u32,
        }
    }

    fn write(&mut self, addr: u32, size: Size, v: u32) {
        if self.fault.is_some() {
            return;
        }
        if addr & 1 != 0 {
            self.fault = Some(exception::Fault {
                addr,
                write: true,
                value: v,
            });
            return;
        }
        match size {
            Size::Word => self.m.write32(addr, v),
            _ => self.m.write16(addr, v as u16),
        }
    }

    fn call(&mut self, func: u16, args: &[u32]) -> u32 {
        isa::call(func, args)
    }
}

/// An instruction decoded before, with the bytes it was decoded from.
type Decoded = Option<([u8; LONGEST as usize], Rc<Inst>)>;

/// The console, run by the interpreter.
pub struct Genesis {
    pub machine: Machine,
    pub regs: Registers,
    pub pc: u32,
    /// Waiting for an interrupt (`STOP`).
    pub stopped: bool,
    /// What ran, with the pages of RAM it ran from, when compiled code runs
    /// the rest.
    pub misses: Option<Misses<PageLog>>,
    scratch: Scratch,
    /// Decoded instructions of the ROM, by offset, and of RAM.
    rom_code: Vec<Option<Rc<Inst>>>,
    ram_code: Vec<Decoded>,
}

impl Genesis {
    pub fn new(rom: &[u8]) -> Result<Genesis, CartError> {
        let mut g = Genesis {
            machine: Machine::new(Cartridge::new(rom)?),
            regs: Registers::new(isa::REGISTERS),
            pc: 0,
            stopped: false,
            misses: None,
            scratch: Scratch::default(),
            rom_code: Vec::new(),
            ram_code: Vec::new(),
        };
        g.start();
        Ok(g)
    }

    /// Take the reset vector.
    fn start(&mut self) {
        let m = &self.machine;
        let long = |a| (m.read_plain(a) as u32) << 16 | m.read_plain(a + 2) as u32;
        let (sp, pc) = (long(0), long(4));
        self.regs.set(isa::A7, sp);
        self.regs.set(isa::SYS, sys::S | sys::IPL);
        self.pc = pc & isa::ADDRESS;
    }

    /// The instruction at `pc`, noted if misses are kept.
    fn decode(&mut self) -> Rc<Inst> {
        let pc = self.pc;
        let m = &self.machine;
        let lift = || Rc::new(cpu::lift(pc, &mut |a| m.peek(a)));
        if pc >= 0xE0_0000 {
            if self.ram_code.is_empty() {
                self.ram_code.resize(0x8000, None);
            }
            let at = pc & 0xFFFF;
            let bytes = std::array::from_fn(|i| m.ram[(at as usize + i) & 0xFFFF]);
            let slot = &mut self.ram_code[at as usize >> 1];
            let inst = match slot {
                Some((b, inst)) if *b == bytes && inst.addr == pc => inst.clone(),
                _ => {
                    let inst = lift();
                    *slot = Some((bytes, inst.clone()));
                    inst
                }
            };
            if let Some(misses) = &mut self.misses {
                misses.ran.insert(cpu::ram_loc(pc));
                misses
                    .log
                    .note(at | RAM, at | RAM, inst.len, |a| m.ram[a as usize & 0xFFFF]);
            }
            return inst;
        }
        let bank = if pc < 0x40_0000 {
            m.cart.bank(pc)
        } else {
            None
        };
        let Some(bank) = bank else {
            return lift();
        };
        let loc = cpu::rom_loc(bank, pc);
        if self.rom_code.is_empty() {
            self.rom_code.resize(m.cart.rom().len() / 2, None);
        }
        let slot = &mut self.rom_code[cpu::rom_offset(loc) as usize / 2];
        let inst = match slot {
            Some(inst) if inst.addr == pc => inst.clone(),
            _ => {
                let inst = lift();
                if m.cart.splits(pc, inst.len) {
                    return inst;
                }
                *slot = Some(inst.clone());
                inst
            }
        };
        if let Some(misses) = &mut self.misses {
            misses.ran.insert(loc);
        }
        inst
    }

    /// Run one instruction, which no interrupt comes before.
    pub fn step(&mut self) -> Result<(), CpuError> {
        let pc = self.pc;
        if pc & 1 != 0 {
            return self.odd_jump();
        }
        let traced = self.regs.get(isa::SYS) & sys::T != 0;
        let user = self.regs.get(isa::SYS) & sys::S == 0;
        let inst = self.decode();
        let mut before = [0; isa::COUNT];
        before.copy_from_slice(self.regs.values());
        self.machine.clock += inst.cycles as u64;
        let mut bus = CpuBus {
            m: &mut self.machine,
            fault: None,
        };
        let out = execute(&inst, &mut self.regs, &mut bus, &mut self.scratch);
        if let Some(fault) = bus.fault {
            self.machine.clock -= inst.cycles as u64;
            return self.address_error(&inst, &before, fault, out.next_pc);
        }
        let extra = self.regs.get(isa::EXTRA);
        self.regs.set(isa::EXTRA, 0);
        self.machine.clock += (out.cycles - inst.cycles + extra * CYCLE) as u64;
        self.pc = out.next_pc & isa::ADDRESS;
        if out.event == Event::Halt {
            self.stopped = !user;
            if user {
                self.machine.clock -= inst.cycles as u64;
                self.machine.clock += (exception::PRIVILEGE_CYCLES * CYCLE) as u64;
                let mut mem = Direct(&mut self.machine);
                let at = exception::stop(self.regs.values_mut(), &mut mem, pc);
                self.pc = at.ok_or(CpuError::DoubleFault { pc })?;
            }
        }
        if traced {
            self.stopped = false;
            self.machine.clock += (exception::TRACE_CYCLES * CYCLE) as u64;
            let mut mem = Direct(&mut self.machine);
            let at = exception::trace(self.regs.values_mut(), &mut mem, self.pc);
            self.pc = at.ok_or(CpuError::DoubleFault { pc })?;
        }
        Ok(())
    }

    /// Take the address error of `inst`, which could not make the access
    /// `fault`: it ran from the registers `before`.
    fn address_error(
        &mut self,
        inst: &Inst,
        before: &[u32],
        fault: exception::Fault,
        next: u32,
    ) -> Result<(), CpuError> {
        let pc = self.pc;
        // Its own count is in master clocks.
        let mut inst = inst.clone();
        inst.cycles /= CYCLE;
        let m = &self.machine;
        let words: [u16; 8] = std::array::from_fn(|i| m.read_plain(pc + 2 * i as u32));
        let word = |a: u32| words[(a.wrapping_sub(pc) >> 1) as usize & 7];
        let regs = self.regs.values_mut();
        let mut mem = Direct(&mut self.machine);
        let (at, cycles) =
            exception::address_error(regs, &mut mem, &word, &inst, before, Some(fault), next);
        self.machine.clock += (cycles * CYCLE) as u64;
        self.pc = at.ok_or(CpuError::DoubleFault { pc })?;
        Ok(())
    }

    /// Take the address error of a jump to an odd address.
    fn odd_jump(&mut self) -> Result<(), CpuError> {
        let pc = self.pc;
        let opcode = self.machine.read_plain(pc);
        let regs = self.regs.values_mut();
        let mut mem = Direct(&mut self.machine);
        let (at, cycles) = exception::odd_jump(regs, &mut mem, opcode, pc);
        self.machine.clock += (cycles * CYCLE) as u64;
        self.pc = at.ok_or(CpuError::DoubleFault { pc })?;
        Ok(())
    }

    /// Run until the frame is complete.
    pub fn run_frame(&mut self) -> Result<(), CpuError> {
        let mut budget = 0;
        let mut system = 0;
        loop {
            let now = self.regs.get(isa::SYS);
            if self.machine.clock >= budget || self.machine.replan || self.stopped || now != system
            {
                let next = self.machine.boundary(
                    self.regs.values_mut(),
                    &mut self.pc,
                    &mut self.stopped,
                )?;
                match next {
                    Next::FrameDone => return Ok(()),
                    Next::Run(until) => budget = until,
                }
                system = self.regs.get(isa::SYS);
            }
            self.step()?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A game of `code`, at 200, and `interrupt`, at 300.
    fn game(code: &[u16], interrupt: &[u16]) -> Genesis {
        let mut words = vec![0u16; 0x200];
        words[1] = 0x8000;
        words[3] = 0x200;
        words[2 * 28 + 1] = 0x300;
        words[2 * 30 + 1] = 0x300;
        words[0x100..][..code.len()].copy_from_slice(code);
        words[0x180..][..interrupt.len()].copy_from_slice(interrupt);
        let mut rom: Vec<u8> = words.iter().flat_map(|w| w.to_be_bytes()).collect();
        rom[0x100..0x200].fill(b' ');
        rom[0x100..0x104].copy_from_slice(b"SEGA");
        Genesis::new(&rom).unwrap()
    }

    /// Sesame Street Counting Cafe needs it.
    #[test]
    fn an_interrupt_turned_on_comes_after_an_instruction() {
        // The instruction that turns it on, and what the handler finds in D0.
        let cases: [(&[u16], u8); 4] = [
            (&[0x3ABC, 0x8164], 1),         // move.w #8164,(a5)
            (&[0x2ABC, 0x8F02, 0x8164], 1), // move.l #8F028164,(a5)
            // Not in its last access.
            (&[0x2ABC, 0x8164, 0x8F02], 0),
            // Turned on by the CPU's mask: at once.
            (&[0x3ABC, 0x8164, 0x7000, 0x46FC, 0x2300], 0),
        ];
        for (on, seen) in cases {
            let masked = on.contains(&0x46FC);
            let mut code = vec![0x4BF9, 0x00C0, 0x0004]; // lea C00004,a5
            code.extend([0x3ABC, 0x8144]); // move.w #8144,(a5)
            code.extend([0x46FC, if masked { 0x2700 } else { 0x2300 }]); // move #n,sr
            // move.w (a5),d0; btst #7,d0; beq *-6: until it waits.
            code.extend([0x3015, 0x0800, 0x0007, 0x67F8]);
            code.push(0x7000); // moveq #0,d0
            code.extend(on);
            code.extend([0x7001, 0x7002, 0x60FE]); // moveq #1,d0; moveq #2,d0; bra *
            // move.b d0,FF0001; rte
            let mut g = game(&code, &[0x13C0, 0x00FF, 0x0001, 0x4E73]);
            g.machine.ram[1] = 0xFF;
            g.run_frame().unwrap();
            g.run_frame().unwrap();
            assert_eq!(g.machine.ram[1], seen, "{on:04x?}");
        }
    }

    /// An instruction that goes on in the next 512 KiB is read again after
    /// another bank is put there.
    #[test]
    fn an_instruction_across_two_banks_changes_with_them() {
        let mut rom = vec![0u8; 0x50_0000];
        rom[0x100..0x200].fill(b' ');
        rom[0x100..0x104].copy_from_slice(b"SEGA");
        // move.l #$1111xxxx,d0
        rom[0x7_FFFC..0x8_0000].copy_from_slice(&[0x20, 0x3C, 0x11, 0x11]);
        rom[0x8_0000..0x8_0002].fill(0x22);
        rom[0x48_0000..0x48_0002].fill(0x33);
        let mut g = Genesis::new(&rom).unwrap();
        for (bank, value) in [(1, 0x1111_2222), (9, 0x1111_3333), (1, 0x1111_2222)] {
            g.machine.write8(0xA1_30F3, bank);
            g.pc = 0x7_FFFC;
            g.step().unwrap();
            assert_eq!(g.regs.get(isa::d(0)), value);
        }
    }

    /// The console's ports have controllers 0 and 4, the J-Cart's 8 and 9.
    #[test]
    fn each_port_has_its_controller() {
        let mut rom = vec![0u8; 0x1_0000];
        rom[0x100..0x200].fill(b' ');
        rom[0x100..0x104].copy_from_slice(b"SEGA");
        rom[0x180..0x18B].copy_from_slice(b"GM T-120096");
        let mut m = Genesis::new(&rom).unwrap().machine;
        // Up, down, left and right.
        for (n, held) in [(0, 1), (4, 2), (8, 4), (9, 8)] {
            m.pads[n].buttons = held;
        }
        let read = |m: &mut Machine| {
            let j_cart = m.read_plain(0x38_FFFE);
            let ports = [1, 2].map(|n| m.read_port(n, 0));
            let lines = [ports[0], ports[1], j_cart as u8, (j_cart >> 8) as u8];
            lines.map(|v| !v & 0x3F)
        };
        assert_eq!(read(&mut m), [1, 2, 4, 8]);
        for port in 0..4 {
            m.plug(port, None);
            let mut held = [1, 2, 4, 8];
            held[port as usize] = 0;
            assert_eq!(read(&mut m), held);
            m.plug(port, Some(0));
        }
        m.connect(4, false);
        m.connect(9, false);
        assert_eq!(read(&mut m), [1, 0, 4, 0]);
    }

    fn machine() -> Machine {
        let mut rom = vec![0u8; 0x1_0000];
        rom[0x100..0x200].fill(b' ');
        rom[0x100..0x104].copy_from_slice(b"SEGA");
        Genesis::new(&rom).unwrap().machine
    }

    /// The four bits a port reads as after `v` is written to it.
    fn answer(m: &mut Machine, port: u32, v: u8, t: u64) -> u8 {
        m.write_port(1 + port, v, t);
        m.read_port(1 + port, t) & 0xF
    }

    #[test]
    fn a_three_button_pad_never_answers_as_a_six_button_one() {
        let mut m = machine();
        m.pads[4].buttons = 1 | 1 << 7 | 1 << 10; // up, start, x
        m.write_port(5, 0x40, 0);
        let read = |m: &mut Machine, from: u64| -> Vec<u8> {
            let read = |n| {
                m.write_port(2, if n % 2 == 0 { 0x40 } else { 0 }, from + n);
                !m.read_port(2, from + n) & 0x3F
            };
            (0..8).map(read).collect()
        };
        assert_eq!(read(&mut m, 0)[5..], [0x2F, 0x04, 0x20]);
        m.plug(1, Some(pads::THREE_BUTTON_PAD));
        assert_eq!(read(&mut m, 1_000_000), [1, 0x2D].repeat(4));
        m.connect(4, false);
        assert_eq!(read(&mut m, 2_000_000), [0; 8]);
    }

    #[test]
    fn a_team_player_works_in_either_port() {
        for port in [0, 1] {
            let mut m = machine();
            m.plug(port, Some(pads::TEAM_PLAYER));
            for n in 0..4 {
                m.pads[port as usize * 4 + n].buttons = 1 << n | 1 << (4 + n);
            }
            m.connect(port * 4 + 1, false);
            // A game that reads a pad sees nothing held for long.
            m.write_port(4 + port, 0x40, 0);
            assert_eq!(answer(&mut m, port, 0x40, 0), 3);
            assert_eq!(answer(&mut m, port, 0, 0), 0xF);
            m.write_port(4 + port, 0x60, 0);
            assert_eq!(answer(&mut m, port, 0x60, 0), 3);
            assert_eq!(answer(&mut m, port, 0x20, 0), 0xF);
            let mut seen = Vec::new();
            for n in 0..15 {
                let tr = if n % 2 == 0 { 0 } else { 0x20 };
                seen.push(answer(&mut m, port, tr, 0));
                assert_eq!(m.read_port(1 + port, 0) & 0x30, tr | tr >> 1);
            }
            let types = [0, 0, 1, 0xF, 1, 1];
            assert_eq!(seen[..6], types);
            assert_eq!(
                seen[6..],
                [0xE, 0xE, 0xF, 0xB, 0xB, 0xF, 7, 7, 0xF],
                "port {port}"
            );
            // Plugged in part way, one starts with the lines as they are.
            m.plug(port, None);
            m.plug(port, Some(pads::TEAM_PLAYER));
            assert_eq!(m.read_port(1 + port, 0) & 0xF, 0xF);
            assert_eq!(answer(&mut m, port, 0x20, 0), 0);
        }
    }

    #[test]
    fn a_4_way_play_takes_both_ports() {
        let mut m = machine();
        for (n, pad) in m.pads[..4].iter_mut().enumerate() {
            pad.buttons = 1 << n | 1 << 7 | 1 << 10; // and start and x
        }
        m.write_port(4, 0x40, 0);
        m.write_port(5, 0x7F, 0);
        m.write_port(1, 0x40, 0);
        let read = |m: &mut Machine, pick: u8, t| {
            m.write_port(2, pick, t);
            m.read_port(1, t) & 0x3F
        };
        m.plug(0, Some(pads::FOUR_WAY_PLAY));
        assert_eq!(read(&mut m, 0x0C, 0) & 3, 0, "one of its plugs");
        m.plug(1, Some(pads::FOUR_WAY_PLAY));
        assert_eq!(read(&mut m, 0x7C, 0) & 3, 0);
        m.connect(2, false);
        // All of them have the select line, and count it.
        let held = |n: u8| 0x3F ^ 1 << n;
        for n in 0..7u64 {
            m.write_port(1, if n % 2 == 0 { 0x40 } else { 0 }, n);
            let seen = [0x0C, 0x1C, 0x2C, 0x3C].map(|pick| read(&mut m, pick, n));
            match n {
                0 | 2 | 4 => assert_eq!(seen, [held(0), held(1), 0x3F, held(3)]),
                5 => assert_eq!(seen, [0x10, 0x10, 0x3F, 0x10]),
                6 => assert_eq!(seen, [0x3B, 0x3B, 0x3F, 0x3B]),
                _ => {}
            }
        }
        // Its second plug alone has nothing on its lines.
        m.write_port(5, 0x40, 0);
        assert_eq!(m.read_port(2, 0) & 0x3F, 0x3F);
    }
}
