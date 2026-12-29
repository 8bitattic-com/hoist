//! Runtime for compiled NES code.
//!
//! The code generator turns every instruction discovery found into Rust
//! region functions of the shape `fn(&mut Ctx, &mut [u32; 16], pc) -> pc`.
//! A region runs until control leaves it or the budget runs out, then returns
//! the next `pc` to the dispatcher ([`Compiled::run_frame`]).
//!
//! Timing is identical to the interpreter's ([`crate::Nes`]): compiled code
//! counts cycles into [`Machine::cycles`] exactly as the interpreter does
//! (base cycles before the instruction's accesses, page crossings and taken
//! branches after), and the hardware is caught up lazily on I/O access in
//! both. What differs is how often interrupts are polled: the interpreter
//! polls at every instruction boundary, compiled code only once the budget
//! ([`Machine::due`]) is reached, the earliest boundary at which a poll could
//! find anything. Anything that could make that sooner (I/O writes, mapper
//! writes, `$2007` reads, `CLI`/`SEI`/`PLP`/`RTI`) returns to the dispatcher.

use crate::machine::{Machine, Nes, flags_p};
use hoist_interp::Bus;
use hoist_ir::Reg;
use hoist_isa_6502 as cpu;

pub use hoist_core::RAM_SPACE;
pub use hoist_core::routine::Routine;

/// Output flags.
/// The instruction changed the I flag after the interrupt poll (`CLI`,
/// `SEI`, `PLP`): the next poll still sees the old flag, kept in [`Ctx::irq_mask`].
pub const DELAY: u32 = 1 << 17;
pub const ILLEGAL: u32 = 1 << 19;

/// The compiled program: runs from `pc` and returns where to continue.
pub type RunFn = fn(&mut Ctx, &mut [u32; 16], u32) -> u32;

/// State shared between compiled code and the dispatcher.
pub struct Ctx<'a> {
    /// The machine. Compiled code adds cycles to [`Machine::cycles`].
    pub m: &'a mut Machine,
    /// Compiled code returns to the dispatcher once `m.cycles >= budget`.
    pub budget: u64,
    /// The I flag as the next poll sees it, after a [`DELAY`] return.
    pub irq_mask: bool,
}

impl Ctx<'_> {
    /// Read a byte for compiled code. Compiled code calls this rather than
    /// inlining it, which keeps every memory access small (and in WASM is no
    /// slower).
    #[inline(never)]
    pub fn read(&mut self, addr: u32) -> u8 {
        let a = addr as u16;
        if a < 0x2000 {
            return self.m.ram[a as usize & 0x7FF];
        }
        if (0x2000..0x4000).contains(&a) && a & 7 == 7 {
            // $2007 reads can clock an MMC3's scanline counter.
            self.budget = 0;
        }
        self.m.read8(a as u32)
    }

    /// Write a byte for compiled code. I/O and mapper writes can change
    /// interrupts, the bank code runs from, or when the hardware next needs a
    /// look: those return to the dispatcher after this instruction.
    #[inline(never)]
    pub fn write(&mut self, addr: u32, v: u32) {
        let a = addr as u16;
        if a < 0x2000 {
            self.m.ram[a as usize & 0x7FF] = v as u8;
            return;
        }
        self.m.write8(a as u32, v as u8);
        if !(0x6000..0x8000).contains(&a) {
            self.budget = 0;
        }
    }

    /// [`Ctx::write`] for the RAM routine `code`: if the store hits it, the
    /// dispatcher checks it again after this instruction. A mapper write,
    /// which can swap the cartridge's RAM, returns there too.
    #[inline(never)]
    pub fn write_in(&mut self, code: &Routine, addr: u32, v: u32) {
        self.write(addr, v);
        let a = addr & 0xFFFF;
        let hit = if a < 0x2000 {
            // The console's RAM is there four times.
            (a & 0x7FF..0x2000)
                .step_by(0x800)
                .any(|a| code.has(a.wrapping_sub(code.addr)))
        } else if a < 0x6000 {
            code.has(a.wrapping_sub(code.addr))
        } else {
            // An MMC5 can have a page of the cartridge's RAM in several windows.
            (0x6000 | a & 0x1FFF..0xE000)
                .step_by(0x2000)
                .any(|a| code.has(a.wrapping_sub(code.addr)))
        };
        if hit {
            self.budget = 0;
        }
    }

    /// Whether memory holds the RAM routine `code`, so that it can run.
    #[inline]
    pub fn holds(&self, code: &Routine) -> bool {
        match self.m.ram_at(code.addr as u16, code.bytes.len()) {
            Some(ram) => code.is_in(ram),
            None => code.is_at(|a| self.m.peek(a as u16)),
        }
    }

    /// The PRG bank mapped at `addr`, which picks the compiled code to run,
    /// or [`RAM_SPACE`] for RAM there.
    #[inline]
    pub fn bank(&self, addr: u16) -> u16 {
        self.m.cart.code_bank(addr).unwrap_or(RAM_SPACE)
    }
}

/// The game ran an opcode the CPU does not have, at `pc`.
#[derive(Debug, PartialEq, Eq)]
pub struct RecError {
    pub pc: u16,
}

impl std::fmt::Display for RecError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "illegal instruction at {:04x}", self.pc)
    }
}

/// Where compiled code stopped.
enum Stop {
    /// The frame is complete.
    FrameDone,
    /// Control reached code that was not compiled (at [`Compiled::pc`]).
    Uncompiled,
}

/// CPU state for compiled code, and the dispatcher that drives it.
pub struct Compiled {
    pub regs: [u32; 16],
    pub pc: u16,
    /// The I flag as the next poll sees it.
    pub irq_mask: bool,
    run: RunFn,
}

impl Compiled {
    /// Start from the interpreter's state (after `Nes::new`).
    pub fn new(run: RunFn, nes: &crate::Nes) -> Self {
        let mut regs = [0u32; 16];
        for (i, v) in nes.regs.values().iter().enumerate() {
            regs[i] = *v;
        }
        Compiled {
            regs,
            pc: nes.pc,
            irq_mask: nes.irq_mask(),
            run,
        }
    }

    /// The same program, started again from the CPU's state after a reset.
    pub fn restart(self, nes: &Nes) -> Self {
        Self::new(self.run, nes)
    }

    fn reg(&self, r: Reg) -> u32 {
        self.regs[r.0 as usize]
    }

    /// Run the next frame, falling back to the interpreter for code that was
    /// not compiled, so the game keeps playing. `nes` holds the machine;
    /// its `trace`, when set, collects every instruction the interpreter ran.
    pub fn run_frame(&mut self, nes: &mut Nes) -> Result<(), RecError> {
        nes.machine.ppu.frame_done = false;
        let r = loop {
            match self.run(&mut nes.machine) {
                Ok(Stop::Uncompiled) => {
                    if let Err(e) = self.interpret_one(nes) {
                        break Err(e);
                    }
                }
                Ok(Stop::FrameDone) => break Ok(()),
                Err(e) => break Err(e),
            }
        };
        nes.machine.sync_apu();
        r
    }

    /// Run the instruction at `pc` through the interpreter. The dispatcher has
    /// polled at this boundary if a poll could find anything, so this must
    /// not: a sample the first poll fetched stalls the CPU, and a second
    /// would see an interrupt that came during the stall, an instruction early.
    fn interpret_one(&mut self, nes: &mut Nes) -> Result<(), RecError> {
        for (i, v) in self.regs[..nes.regs.values().len()].iter().enumerate() {
            nes.regs.set(Reg(i as u16), *v);
        }
        nes.pc = self.pc;
        nes.set_irq_mask(self.irq_mask);
        let r = nes.run_instruction();
        for (i, v) in nes.regs.values().iter().enumerate() {
            self.regs[i] = *v;
        }
        self.pc = nes.pc;
        self.irq_mask = nes.irq_mask();
        r.map_err(|_| RecError { pc: self.pc })
    }

    /// Carry on with the current frame: run until it is complete or control
    /// reaches code that was not compiled.
    fn run(&mut self, m: &mut Machine) -> Result<Stop, RecError> {
        let cx = &mut Ctx {
            m,
            budget: 0,
            irq_mask: false,
        };
        // The I mask the current budget was computed with.
        let mut budget_mask = self.irq_mask;
        loop {
            if cx.m.cycles >= cx.budget {
                // An instruction boundary where the interpreter's poll could
                // find something: do exactly what it does.
                cx.m.sync();
                if cx.m.ppu.frame_done {
                    return Ok(Stop::FrameDone);
                }
                if let Some(vector) = cx.m.poll(self.irq_mask) {
                    let p = flags_p(&|r| self.reg(r));
                    let mut s = self.reg(cpu::S);
                    self.pc = cx.m.interrupt(&mut s, self.pc, p, vector);
                    self.regs[cpu::S.0 as usize] = s;
                    self.regs[cpu::FI.0 as usize] = 1;
                    self.irq_mask = true;
                    cx.budget = 0;
                    continue;
                }
                cx.budget = cx.m.due(self.irq_mask);
                budget_mask = self.irq_mask;
                if self.irq_mask != (self.reg(cpu::FI) != 0) {
                    // The I flag changes for the poll after the next instruction.
                    cx.budget = 0;
                }
            }
            let entry = self.pc as u32;
            let before = cx.m.cycles;
            let out = (self.run)(cx, &mut self.regs, entry);
            if out == entry && cx.m.cycles == before {
                return Ok(Stop::Uncompiled);
            }
            self.pc = out as u16;
            if out & ILLEGAL != 0 {
                return Err(RecError { pc: self.pc });
            }
            self.irq_mask = if out & DELAY != 0 {
                cx.irq_mask
            } else {
                self.reg(cpu::FI) != 0
            };
            if budget_mask && (!self.irq_mask || self.reg(cpu::FI) == 0) {
                // The budget ignored IRQs because I was set; CLI, PLP or RTI
                // cleared it, so poll again to bring them into the budget.
                cx.budget = 0;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Samples play in a loop with NMIs on, so that some NMIs come while a
    /// fetch stalls the CPU.
    #[test]
    fn code_not_compiled_keeps_the_interpreters_timing() {
        #[rustfmt::skip]
        let start = [
            0x78, // sei
            0xA9, 0x4F, 0x8D, 0x10, 0x40, // $4010: loop, the fastest rate
            0xA9, 0x00, 0x8D, 0x12, 0x40, // $4012: from $C000
            0xA9, 0xFF, 0x8D, 0x13, 0x40, // $4013: the longest sample
            0xA9, 0x10, 0x8D, 0x15, 0x40, // $4015: play it
            0xA9, 0x40, 0x8D, 0x17, 0x40, // $4017: no frame IRQ
            0xA9, 0x80, 0x8D, 0x00, 0x20, // $2000: NMI on
            0xEA, 0xEA, 0xEA, 0x4C, 0x1F, 0xC0, // nop * 3; jmp to them
        ];
        let mut rom = b"NES\x1a\x01\x01".to_vec();
        rom.resize(16 + 0x4000 + 0x2000, 0);
        rom[16..][..start.len()].copy_from_slice(&start);
        rom[16 + 0x100..][..3].copy_from_slice(&[0xE6, 0x20, 0x40]); // inc $20; rti
        rom[16 + 0x3FFA..][..6].copy_from_slice(&[0x00, 0xC1, 0x00, 0xC0, 0x02, 0xC1]);

        let mut interpreter = Nes::new(&rom).unwrap();
        let mut nes = Nes::new(&rom).unwrap();
        let mut nothing = Compiled::new(|_, _, pc| pc, &nes);
        for frame in 0..600 {
            interpreter.run_frame().unwrap();
            nothing.run_frame(&mut nes).unwrap();
            assert_eq!(
                (nothing.pc, nes.machine.cycles),
                (interpreter.pc, interpreter.machine.cycles),
                "frame {frame}"
            );
        }
        assert_ne!(nes.machine.ram[0x20], 0, "no NMI came");
    }
}
