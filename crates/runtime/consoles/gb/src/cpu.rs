use hoist_core::{Loc, RAM_SPACE};
use hoist_interp::{Bus, Event, Registers, Scratch, execute};
use hoist_ir::{Inst, Isa};
use hoist_isa_sm83::{self as sm83, Sm83};
use std::collections::{HashMap, HashSet};

/// What the CPU loop needs from a Game Boy memory bus beyond plain reads and writes.
pub trait GbBus: Bus {
    /// Read a byte without side effects, for instruction decoding.
    fn peek(&self, addr: u16) -> u8;
    /// Which ROM bank is mapped at `addr`, if the code there can be cached.
    /// Return `None` for RAM, where code can change.
    fn code_bank(&self, addr: u16) -> Option<u16>;
    /// `IE & IF & 0x1F`.
    fn pending_interrupts(&self) -> u8;
    /// Clear bit `n` of IF.
    fn acknowledge_interrupt(&mut self, n: u8);
    /// Advance the rest of the machine by `cycles` T-cycles.
    fn tick(&mut self, cycles: u32);
    /// `STOP` ran (after its cycles were ticked).
    fn stop(&mut self) {}
}

/// Why [`Cpu::step`] could not continue.
#[derive(Debug, PartialEq, Eq)]
pub enum CpuError {
    Illegal { pc: u16, opcode: u8 },
}

impl std::fmt::Display for CpuError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CpuError::Illegal { pc, opcode } => {
                write!(f, "illegal opcode {opcode:02x} at {pc:04x}")
            }
        }
    }
}

/// The SM83 driven through the IR interpreter.
pub struct Cpu {
    pub regs: Registers,
    pub pc: u16,
    pub halted: bool,
    scratch: Scratch,
    cache: HashMap<(u16, u16), Inst>,
    /// Total T-cycles executed.
    pub cycles: u64,
    /// When set, every executed instruction's (bank, address) is recorded.
    /// RAM addresses are recorded with bank [`RAM_SPACE`].
    pub trace: Option<HashSet<Loc>>,
}

impl Cpu {
    fn new() -> Self {
        Cpu {
            regs: Registers::new(Sm83.registers()),
            pc: 0,
            halted: false,
            scratch: Scratch::default(),
            cache: HashMap::new(),
            cycles: 0,
            trace: None,
        }
    }

    /// Register state the DMG boot ROM leaves behind.
    pub fn post_boot_dmg() -> Self {
        let mut cpu = Self::new();
        for (r, v) in [
            (sm83::A, 0x01),
            (sm83::B, 0x00),
            (sm83::C, 0x13),
            (sm83::D, 0x00),
            (sm83::E, 0xD8),
            (sm83::H, 0x01),
            (sm83::L, 0x4D),
            (sm83::SP, 0xFFFE),
            (sm83::FZ, 1),
            (sm83::FN, 0),
            (sm83::FH, 1),
            (sm83::FC, 1),
        ] {
            cpu.regs.set(r, v);
        }
        cpu.pc = 0x0100;
        cpu
    }

    fn lift_at(&mut self, bus: &dyn GbBus) -> Inst {
        let mut fetch = |a: u32| bus.peek(a as u16);
        Sm83.lift(self.pc as u32, &mut fetch)
    }

    /// Run one instruction, or one interrupt dispatch, or one HALT tick.
    /// Returns the T-cycles spent.
    pub fn step(&mut self, bus: &mut impl GbBus) -> Result<u32, CpuError> {
        let pending = bus.pending_interrupts();
        if self.halted {
            if pending == 0 {
                bus.tick(4);
                self.cycles += 4;
                return Ok(4);
            }
            self.halted = false;
        }

        if self.regs.get(sm83::IME) != 0 && pending != 0 {
            let n = pending.trailing_zeros() as u8;
            bus.acknowledge_interrupt(n);
            self.regs.set(sm83::IME, 0);
            let sp = (self.regs.get(sm83::SP) as u16).wrapping_sub(2);
            self.regs.set(sm83::SP, sp as u32);
            bus.write8(sp as u32, self.pc as u8);
            bus.write8(sp.wrapping_add(1) as u32, (self.pc >> 8) as u8);
            self.pc = sm83::interrupt_vector(n as u16);
            bus.tick(sm83::INTERRUPT_CYCLES);
            self.cycles += sm83::INTERRUPT_CYCLES as u64;
            return Ok(sm83::INTERRUPT_CYCLES);
        }

        let ei_was_pending = self.regs.get(sm83::IME_PENDING) != 0;
        let key = bus.code_bank(self.pc).map(|bank| (bank, self.pc));
        if let Some(trace) = &mut self.trace {
            trace.insert(Loc {
                space: key.map_or(RAM_SPACE, |k| k.0),
                addr: self.pc as u32,
            });
        }
        let outcome = match key {
            Some(key) => {
                if !self.cache.contains_key(&key) {
                    let inst = self.lift_at(bus);
                    self.cache.insert(key, inst);
                }
                let inst = &self.cache[&key];
                execute(inst, &mut self.regs, bus, &mut self.scratch)
            }
            None => {
                let inst = self.lift_at(bus);
                execute(&inst, &mut self.regs, bus, &mut self.scratch)
            }
        };

        if ei_was_pending && self.regs.get(sm83::IME_PENDING) != 0 {
            self.regs.set(sm83::IME, 1);
            self.regs.set(sm83::IME_PENDING, 0);
        }

        let mut next = outcome.next_pc as u16;
        match outcome.event {
            Event::Illegal => {
                return Err(CpuError::Illegal {
                    pc: self.pc,
                    opcode: bus.peek(self.pc),
                });
            }
            // `EI; HALT` with an interrupt waiting: the interrupt is taken
            // before the CPU halts, and returns to the HALT.
            Event::Halt if ei_was_pending && pending != 0 => next = self.pc,
            Event::Halt => self.halted = true,
            _ => {}
        }
        self.pc = next;
        bus.tick(outcome.cycles);
        self.cycles += outcome.cycles as u64;
        if outcome.event == Event::Stop {
            bus.stop();
        }
        Ok(outcome.cycles)
    }
}
