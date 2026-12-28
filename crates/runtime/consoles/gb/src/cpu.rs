use hoist_core::loc::{LocHash, Trace};
use hoist_core::pages::PageLog;
use hoist_core::{Loc, RAM_SPACE};
use hoist_interp::{Bus, Decoded, Event, Registers, Scratch, execute};
use hoist_ir::{Inst, Isa};
use hoist_isa_sm83::{self as sm83, Sm83};
use std::collections::HashMap;

/// What the CPU loop needs from a Game Boy memory bus beyond plain reads and writes.
pub trait GbBus: Bus {
    /// Read a byte without side effects, for instruction decoding.
    fn peek(&self, addr: u16) -> u8;
    /// Make the memory from `addr` on ready for [`GbBus::peek`].
    fn settle(&mut self, _addr: u16) {}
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

/// Whether an access to `addr` reaches an I/O register, so it must see the
/// hardware as of the access's own cycle.
#[inline(always)]
pub(crate) fn is_io(addr: u16) -> bool {
    addr >= 0xFF00 && (addr < 0xFF80 || addr == 0xFFFF)
}

/// The bus for one instruction: before each I/O access, the hardware is
/// ticked up to the cycle the access happens at ([`sm83::first_access`]).
struct Timed<'a, B: GbBus> {
    bus: &'a mut B,
    /// When the next data access happens, and how far the hardware has been
    /// ticked, in T-cycles from the instruction's start.
    at: u32,
    ticked: u32,
}

impl<B: GbBus> Timed<'_, B> {
    #[inline(always)]
    fn reach(&mut self, addr: u32) {
        if is_io(addr as u16) && self.at > self.ticked {
            self.bus.tick(self.at - self.ticked);
            self.ticked = self.at;
        }
        self.at += sm83::ACCESS_CYCLES;
    }
}

impl<B: GbBus> Bus for Timed<'_, B> {
    fn read8(&mut self, addr: u32) -> u8 {
        self.reach(addr);
        self.bus.read8(addr)
    }

    fn write8(&mut self, addr: u32, v: u8) {
        self.reach(addr);
        self.bus.write8(addr, v)
    }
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
    /// Lifted instructions, of ROM and of RAM.
    cache: HashMap<(u16, u16), Inst, LocHash>,
    ram_cache: Decoded<Inst>,
    /// Total T-cycles executed.
    pub cycles: u64,
    /// When set, every executed instruction's (bank, address) is recorded.
    /// RAM addresses are recorded with bank [`RAM_SPACE`].
    pub trace: Option<Trace>,
    /// When set, the pages of RAM code ran from, as they were then.
    pub pages: Option<PageLog>,
}

impl Cpu {
    fn new() -> Self {
        Cpu {
            regs: Registers::new(Sm83.registers()),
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
        // The bytes of an instruction that may run past its bank can change
        // with the bank after it.
        let in_bank = (self.pc ^ self.pc.wrapping_add(2)) & 0xC000 == 0;
        let inst = match key {
            Some(key) if in_bank => {
                if !self.cache.contains_key(&key) {
                    let inst = self.lift_at(bus);
                    self.cache.insert(key, inst);
                }
                &self.cache[&key]
            }
            _ => {
                bus.settle(self.pc);
                let pc = self.pc as u32;
                let inst = self.ram_cache.get(
                    pc,
                    pc,
                    |a| bus.peek(a as u16),
                    |fetch| Sm83.lift(pc, fetch),
                );
                if key.is_none()
                    && let Some(log) = &mut self.pages
                {
                    log.note(pc, pc, inst.len, |a| bus.peek(a as u16));
                }
                inst
            }
        };
        let mut timed = Timed {
            at: sm83::first_access(inst),
            ticked: 0,
            bus,
        };
        let outcome = execute(inst, &mut self.regs, &mut timed, &mut self.scratch);
        let ticked = timed.ticked;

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
        bus.tick(outcome.cycles - ticked);
        self.cycles += outcome.cycles as u64;
        if outcome.event == Event::Stop {
            bus.stop();
        }
        Ok(outcome.cycles)
    }
}

#[cfg(test)]
mod tests {
    use crate::GameBoy;
    use hoist_isa_sm83 as sm83;

    #[test]
    fn an_instruction_across_banks_is_read_from_the_mapped_one() {
        let mut rom = vec![0u8; 0x10000];
        rom[0x147] = 0x19; // MBC5
        rom[0x148] = 0x01; // 64 KiB
        rom[0x3FFF] = 0x06; // ld b,n, with n in the other bank
        for bank in 1..4 {
            rom[bank * 0x4000] = bank as u8;
            rom[bank * 0x4000 + 1] = 0xC9; // ret
        }
        let mut code = Vec::new();
        for bank in [1, 2] {
            code.extend([0x3E, bank, 0xEA, 0x00, 0x20]); // ld a,bank ; ld [$2000],a
            code.extend([0xCD, 0xFF, 0x3F]); // call $3FFF
        }
        code.extend([0x18, 0xFE]); // jr -2
        rom[0x100..0x100 + code.len()].copy_from_slice(&code);
        let mut gb = GameBoy::new(&rom).unwrap();
        gb.run_frame().unwrap();
        assert_eq!(gb.cpu.regs.get(sm83::B), 2);
    }
}
