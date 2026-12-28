//! The Z80's run loop around the generic IR interpreter: interrupts, `HALT`,
//! the `EI` delay, and a decode cache.

use crate::machine::Machine;
use hoist_core::loc::{LocHash, Trace};
use hoist_core::pages::PageLog;
use hoist_core::{Loc, RAM_SPACE};
use hoist_interp::{Bus, Decoded, Event, Registers, Scratch, execute};
use hoist_ir::Isa;
use hoist_isa_z80::{self as z80, Timed, Z80};
use std::collections::HashMap;
use std::rc::Rc;

/// T-states into a port access's machine cycle when its byte moves.
pub const PORT_MOVES: u32 = 3;

/// The byte the CPU finds on the bus when it accepts an interrupt: nothing
/// drives it.
const IDLE_BUS: u8 = 0xFF;

/// The bus for one instruction: before each port access, the hardware is
/// ticked up to when the access happens.
struct PortTimed<'a> {
    bus: &'a mut Machine,
    /// When each access happens ([`Timed::accesses`]).
    accesses: &'a [u32],
    /// Which comes next, and how far the hardware has been ticked, in
    /// T-states from the instruction's start.
    next: usize,
    ticked: u32,
}

impl Bus for PortTimed<'_> {
    fn read8(&mut self, addr: u32) -> u8 {
        self.next += 1;
        self.bus.read8(addr)
    }

    fn write8(&mut self, addr: u32, v: u8) {
        self.next += 1;
        self.bus.write8(addr, v)
    }

    fn call(&mut self, func: u16, args: &[u32]) -> u32 {
        let at = self.accesses[self.next] + PORT_MOVES;
        self.next += 1;
        self.bus.tick(at - self.ticked);
        self.ticked = at;
        self.bus.call(func, args)
    }
}

/// Why [`Cpu::step`] could not continue. The Z80 has something to do for every
/// opcode, so nothing stops it.
#[derive(Debug, PartialEq, Eq)]
pub enum CpuError {}

impl std::fmt::Display for CpuError {
    fn fmt(&self, _: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match *self {}
    }
}

/// The Z80 driven through the IR interpreter.
pub struct Cpu {
    pub regs: Registers,
    pub pc: u16,
    pub halted: bool,
    scratch: Scratch,
    /// Lifted instructions, of ROM and of RAM.
    cache: HashMap<(u16, u16), Timed, LocHash>,
    ram_cache: Decoded<Rc<Timed>>,
    /// Total T-states run.
    pub cycles: u64,
    /// When set, where every instruction run was: its bank, or
    /// [`RAM_SPACE`], and address.
    pub trace: Option<Trace>,
    /// When set, the pages of RAM code ran from, as they were then.
    pub pages: Option<PageLog>,
}

impl Cpu {
    /// The CPU as the BIOS starts a game.
    pub fn after_bios() -> Self {
        let mut regs = Registers::new(Z80.registers());
        regs.set(z80::SP, 0xDFF0);
        regs.set(z80::IM, 1);
        Cpu {
            regs,
            pc: 0,
            halted: false,
            scratch: Scratch::default(),
            cache: HashMap::default(),
            ram_cache: Decoded::default(),
            cycles: 0,
            trace: None,
            pages: None,
        }
    }

    /// Run one instruction, one interrupt's acceptance or one fetch while
    /// halted. Returns the T-states spent.
    pub fn step(&mut self, bus: &mut Machine) -> Result<u32, CpuError> {
        let held = self.regs.get(z80::EI_PENDING) != 0;
        self.regs.set(z80::EI_PENDING, 0);
        if let Some(accept) = accept(bus, self.pc, held, &|r| self.regs.get(r)) {
            self.halted = false;
            return Ok(self.run(bus, &accept));
        }
        if self.halted {
            let r = self.regs.get(z80::R);
            self.regs.set(z80::R, r + 1);
            bus.tick(z80::HALT_CYCLES);
            self.cycles += z80::HALT_CYCLES as u64;
            return Ok(z80::HALT_CYCLES);
        }

        let pc = self.pc;
        let bank = bus.code_bank(pc);
        if let Some(trace) = &mut self.trace {
            trace.insert(Loc {
                space: bank.unwrap_or(RAM_SPACE),
                addr: pc as u32,
            });
        }
        let lift = |bus: &Machine| Z80.lift_timed(pc as u32, &mut |a| bus.peek(a as u16));
        // An instruction that may run past the memory mapped with its start
        // can have other bytes after the next bank switch.
        let key = bank.filter(|_| in_one_slot(pc)).map(|bank| (bank, pc));
        let Some(key) = key else {
            let timed = self
                .ram_cache
                .get(
                    pc as u32,
                    pc as u32,
                    |a| bus.peek(a as u16),
                    |fetch| Rc::new(Z80.lift_timed(pc as u32, fetch)),
                )
                .clone();
            if bank.is_none()
                && let Some(log) = &mut self.pages
            {
                log.note(pc as u32, pc as u32, timed.inst.len, |a| bus.peek(a as u16));
            }
            return Ok(self.run(bus, &timed));
        };
        // Taken out while it runs.
        let timed = self.cache.remove(&key).unwrap_or_else(|| lift(bus));
        let cycles = self.run(bus, &timed);
        self.cache.insert(key, timed);
        Ok(cycles)
    }

    /// Run a lifted instruction, and the hardware along with it.
    fn run(&mut self, bus: &mut Machine, timed: &Timed) -> u32 {
        let mut ports = PortTimed {
            bus,
            accesses: &timed.accesses,
            next: 0,
            ticked: 0,
        };
        let out = execute(&timed.inst, &mut self.regs, &mut ports, &mut self.scratch);
        let ticked = ports.ticked;
        self.pc = out.next_pc as u16;
        self.halted = out.event == Event::Halt;
        bus.tick(out.cycles - ticked);
        self.cycles += out.cycles as u64;
        out.cycles
    }
}

/// Whether the longest instruction at `pc` is all in memory that is mapped
/// together: a slot, or the first 1 KiB, which Sega's mapper keeps in place.
pub fn in_one_slot(pc: u16) -> bool {
    let part = |a: u16| if a < crate::cart::FIXED { 4 } else { a >> 14 };
    part(pc) == part(pc.wrapping_add(3))
}

/// The interrupt the CPU accepts at `pc`, if any, as an instruction to run.
/// `held` is whether the last instruction keeps INTs out, and `reg` reads the
/// CPU's registers.
pub fn accept(
    bus: &mut Machine,
    pc: u16,
    held: bool,
    reg: &dyn Fn(hoist_ir::Reg) -> u32,
) -> Option<Timed> {
    if std::mem::take(&mut bus.nmi) {
        return Some(Z80.nmi(pc as u32));
    }
    (!held && reg(z80::IFF1) != 0 && bus.vdp.interrupt())
        .then(|| Z80.interrupt(pc as u32, reg(z80::IM), IDLE_BUS))
}
