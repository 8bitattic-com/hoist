//! Runtime for compiled Mega Drive code.
//!
//! The code generator turns every instruction discovery found into Rust
//! region functions of the shape `fn(&mut Ctx, &mut [u32; 24], pc) -> pc`. A
//! region runs until control leaves it, the status register's upper byte
//! changes, or the budget runs out, then returns the next `pc` to the
//! dispatcher ([`Compiled::run_frame`]).
//!
//! Timing is identical to the interpreter's ([`crate::Genesis`]): both count
//! master clocks into [`Machine::clock`], and both stop for the hardware at
//! the same instruction boundaries ([`Machine::boundary`]).

use crate::cpu::RAM;
use crate::machine::{CpuError, Genesis, Machine, Next, is_hardware};
use hoist_isa_68000::{self as isa, sys};

pub use hoist_core::routine::Routine;

/// Output flags, above the 24 bits of `pc`.
/// The instruction was `STOP`: the CPU waits for an interrupt.
pub const WAIT: u32 = 1 << 24;
/// The interpreter is to run the instruction at `pc`, which compiled code
/// can't finish. Nothing of it has happened yet that counts.
pub const INTERPRET: u32 = 1 << 25;

pub type Regs = [u32; isa::COUNT];

/// The compiled program: runs from `pc` and returns where to continue.
pub type RunFn = fn(&mut Ctx, &mut Regs, u32) -> u32;

/// Run a function of the CPU's IR, for compiled code.
pub fn cpu_function(func: u16, args: &[u32]) -> u32 {
    isa::call(func, args)
}

/// State shared between compiled code and the dispatcher.
pub struct Ctx<'a> {
    /// The machine. Compiled code adds clocks to [`Machine::clock`].
    pub m: &'a mut Machine,
    /// Compiled code returns to the dispatcher once `m.clock >= budget`.
    pub budget: u64,
}

impl Ctx<'_> {
    /// Read a byte for compiled code. Compiled code calls this rather than
    /// inlining it, which keeps every memory access small.
    #[inline(never)]
    pub fn read8(&mut self, addr: u32) -> u32 {
        let v = self.m.read8(addr) as u32;
        if is_hardware(addr) {
            self.replan();
        }
        v
    }

    #[inline(never)]
    pub fn read16(&mut self, addr: u32) -> u32 {
        let v = self.m.read16(addr) as u32;
        if is_hardware(addr) {
            self.replan();
        }
        v
    }

    #[inline(never)]
    pub fn read32(&mut self, addr: u32) -> u32 {
        let v = self.m.read32(addr);
        if is_hardware(addr) {
            self.replan();
        }
        v
    }

    /// After an access: one to the hardware may bring an interrupt closer, or
    /// catch up the Z80, which can change the VDP's registers and code in RAM.
    /// That ends the budget, so the region returns to the dispatcher after
    /// this instruction.
    #[inline]
    fn replan(&mut self) {
        if self.m.replan {
            self.budget = 0;
        }
    }

    /// Write the low byte of `v` for compiled code.
    #[inline(never)]
    pub fn write8(&mut self, addr: u32, v: u32) {
        self.m.write8(addr, v as u8);
        self.replan();
    }

    #[inline(never)]
    pub fn write16(&mut self, addr: u32, v: u32) {
        self.m.write16(addr, v as u16);
        self.replan();
    }

    #[inline(never)]
    pub fn write32(&mut self, addr: u32, v: u32) {
        self.m.write32(addr, v);
        self.replan();
    }

    /// Whether RAM holds the routine `code`, so that it can run.
    #[inline]
    pub fn holds(&self, code: &Routine) -> bool {
        let ram = &self.m.ram[code.addr as usize & 0xFFFF..];
        match ram.get(..code.bytes.len()) {
            Some(ram) => code.is_in(ram),
            None => code.is_at(|a| self.m.ram[a as usize & 0xFFFF]),
        }
    }

    /// The bank of ROM that code at `pc` is in, or `None` for anything else.
    #[inline]
    pub fn bank(&self, pc: u32) -> Option<u32> {
        if pc < 0x40_0000 {
            self.m.cart.bank(pc)
        } else {
            None
        }
    }

    /// Whether `pc` is in RAM, at the addresses compiled code there has.
    #[inline]
    pub fn in_ram(&self, pc: u32) -> bool {
        pc >= RAM
    }
}

/// CPU state for compiled code, and the dispatcher that drives it.
pub struct Compiled {
    pub regs: Regs,
    pub pc: u32,
    /// Waiting for an interrupt (`STOP`).
    pub stopped: bool,
    run: RunFn,
}

impl Compiled {
    /// Start from the interpreter's state (after [`Genesis::new`]).
    pub fn new(run: RunFn, g: &Genesis) -> Self {
        let mut regs = [0; isa::COUNT];
        regs.copy_from_slice(g.regs.values());
        Compiled {
            regs,
            pc: g.pc,
            stopped: g.stopped,
            run,
        }
    }

    /// The same program, started again from the CPU's state after a reset.
    pub fn restart(self, g: &Genesis) -> Self {
        Self::new(self.run, g)
    }

    /// Run the next frame, falling back to the interpreter for code that was
    /// not compiled, so the game keeps playing. `g` holds the machine; its
    /// `trace` and `pages`, when set, collect that code. They leave out
    /// what the interpreter runs even if it is compiled.
    pub fn run_frame(&mut self, g: &mut Genesis) -> Result<(), CpuError> {
        const SYS: usize = isa::SYS.0 as usize;
        let mut budget = 0;
        let mut system = 0;
        loop {
            let m = &mut g.machine;
            if m.clock >= budget || m.replan || self.stopped || self.regs[SYS] != system {
                match m.boundary(&mut self.regs, &mut self.pc, &mut self.stopped)? {
                    Next::FrameDone => return Ok(()),
                    Next::Run(until) => budget = until,
                }
                system = self.regs[SYS];
            }
            let (entry, before) = (self.pc, m.clock);
            // Tracing stops after every instruction.
            if system & sys::T != 0 {
                self.interpret_unnoted(g)?;
                continue;
            }
            let cx = &mut Ctx { m, budget };
            let out = (self.run)(cx, &mut self.regs, entry);
            self.pc = out & isa::ADDRESS;
            if out & INTERPRET != 0 {
                self.interpret_unnoted(g)?;
            } else if out == entry && g.machine.clock == before {
                self.interpret_one(g)?;
            }
            self.stopped |= out & WAIT != 0;
        }
    }

    /// Run the instruction at `pc` through the interpreter, which isn't a
    /// miss: compiling it would change nothing.
    fn interpret_unnoted(&mut self, g: &mut Genesis) -> Result<(), CpuError> {
        let (trace, pages) = (g.trace.take(), g.pages.take());
        let r = self.interpret_one(g);
        (g.trace, g.pages) = (trace, pages);
        r
    }

    /// Run the instruction at `pc` through the interpreter.
    fn interpret_one(&mut self, g: &mut Genesis) -> Result<(), CpuError> {
        g.regs.values_mut().copy_from_slice(&self.regs);
        g.pc = self.pc;
        g.stopped = self.stopped;
        let r = g.step();
        self.regs.copy_from_slice(g.regs.values());
        self.pc = g.pc;
        self.stopped = g.stopped;
        r
    }
}
