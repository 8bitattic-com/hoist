//! Runtime for compiled Super NES code.
//!
//! The code generator turns every instruction discovery found into Rust
//! region functions of the shape `fn(&mut Ctx, &mut [u32; 16], pc) -> pc`,
//! where `pc` is `K:PC`. Code is compiled for the CPU mode it was found in,
//! and the program picks the code to run by the mode flags and the bank. A
//! region runs until control leaves it, the mode or the I flag changes, or
//! the budget runs out, then returns the next `pc` to the dispatcher
//! ([`Compiled::run_frame`]).
//!
//! Timing is identical to the interpreter's ([`crate::Snes`]): compiled code
//! counts master clocks into [`Machine::clock`] exactly as the interpreter
//! does, and the hardware is caught up lazily on register access in both.
//! What differs is how often interrupts are polled: the interpreter polls at
//! every instruction boundary, compiled code only once the budget
//! ([`Machine::due`]) is reached, the earliest boundary at which a poll could
//! find anything. A register write that could make that sooner sets
//! [`Machine::replan`], which ends the budget.

use crate::machine::{CpuError, Machine, Snes};
use hoist_interp::Bus;
use hoist_ir::Reg;
use hoist_isa_65816 as isa;

pub use hoist_core::routine::Routine;

/// Output flags, above the 24 bits of `pc`.
/// The instruction was `WAI`: the CPU waits for an interrupt.
pub const WAIT: u32 = 1 << 24;
/// The instruction was `STP`.
pub const STOP: u32 = 1 << 25;

/// The compiled program: runs from `pc` and returns where to continue.
pub type RunFn = fn(&mut Ctx, &mut [u32; 16], u32) -> u32;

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
    pub fn read(&mut self, addr: u32) -> u32 {
        self.m.read8(addr) as u32
    }

    /// [`Ctx::write`] for the RAM routine `code`: if the store may change it,
    /// the dispatcher checks it again after this instruction. The budget ends
    /// where an HDMA is due.
    #[inline(never)]
    pub fn write_in(&mut self, code: &Routine, addr: u32, v: u32) {
        self.write(addr, v);
        if self.m.may_change(code, addr) {
            self.budget = 0;
        }
    }

    /// Whether memory holds the RAM routine `code`, so that it can run.
    #[inline]
    pub fn holds(&self, code: &Routine) -> bool {
        match self.m.ram_at(code.addr, code.bytes.len()) {
            Some(ram) => code.is_in(ram),
            None => code.is_at(|a| self.m.peek(a)),
        }
    }

    /// Write the low byte of `v` for compiled code. A register write that
    /// changes when the hardware next needs a look ends the budget, so the
    /// region returns to the dispatcher after this instruction.
    #[inline(never)]
    pub fn write(&mut self, addr: u32, v: u32) {
        self.m.write8(addr, v as u8);
        if std::mem::take(&mut self.m.replan) {
            self.budget = 0;
        }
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
    /// `K:PC`.
    pub pc: u32,
    /// Waiting for an interrupt (`WAI`).
    pub waiting: bool,
    run: RunFn,
}

impl Compiled {
    /// Start from the interpreter's state (after `Snes::new`).
    pub fn new(run: RunFn, snes: &Snes) -> Self {
        let mut regs = [0u32; 16];
        regs.copy_from_slice(snes.regs.values());
        Compiled {
            regs,
            pc: snes.pc,
            waiting: snes.waiting,
            run,
        }
    }

    /// The same program, started again from the CPU's state after a reset.
    pub fn restart(self, snes: &Snes) -> Self {
        Self::new(self.run, snes)
    }

    fn reg(&self, r: Reg) -> u32 {
        self.regs[r.0 as usize]
    }

    /// Run the next frame, falling back to the interpreter for code that was
    /// not compiled, so the game keeps playing. `snes` holds the machine;
    /// its `trace`, when set, collects every instruction the interpreter ran.
    pub fn run_frame(&mut self, snes: &mut Snes) -> Result<(), CpuError> {
        snes.machine.frame_done = false;
        let r = loop {
            match self.run(&mut snes.machine) {
                Ok(Stop::Uncompiled) => {
                    if let Err(e) = self.interpret_one(snes) {
                        break Err(e);
                    }
                }
                Ok(Stop::FrameDone) => break Ok(()),
                Err(e) => break Err(e),
            }
        };
        snes.machine.sync_apu();
        r
    }

    /// Run the instruction at `pc` through the interpreter. Its poll at this
    /// boundary finds what the dispatcher's found (nothing, or it would not
    /// be here), so timing is the interpreter's exactly.
    fn interpret_one(&mut self, snes: &mut Snes) -> Result<(), CpuError> {
        for (i, v) in self.regs.iter().enumerate() {
            snes.regs.set(Reg(i as u16), *v);
        }
        snes.pc = self.pc;
        snes.waiting = self.waiting;
        let r = snes.step();
        self.regs.copy_from_slice(snes.regs.values());
        self.pc = snes.pc;
        self.waiting = snes.waiting;
        r
    }

    /// Carry on with the current frame: run until it is complete or control
    /// reaches code that was not compiled.
    fn run(&mut self, m: &mut Machine) -> Result<Stop, CpuError> {
        let cx = &mut Ctx { m, budget: 0 };
        // The I flag the current budget was computed with.
        let mut budget_mask = false;
        loop {
            if cx.m.clock >= cx.budget {
                // An instruction boundary where the interpreter's poll could
                // find something: do exactly what it does.
                cx.m.sync();
                if cx.m.frame_done {
                    return Ok(Stop::FrameDone);
                }
                if self.waiting {
                    if cx.m.wait() {
                        continue;
                    }
                    self.waiting = false;
                }
                let mask = self.reg(isa::FI) != 0;
                if let Some(kind) = cx.m.poll(mask) {
                    let p = isa::pack_p(&|r| self.reg(r));
                    let mut s = self.reg(isa::S);
                    let emulation = self.reg(isa::FE) != 0;
                    self.pc = cx.m.interrupt(&mut s, emulation, self.pc, p, kind);
                    self.regs[isa::S.0 as usize] = s;
                    self.regs[isa::FI.0 as usize] = 1;
                    self.regs[isa::FD.0 as usize] = 0;
                    continue;
                }
                cx.m.replan = false;
                cx.budget = cx.m.due(mask);
                budget_mask = mask;
            }
            let entry = self.pc;
            let before = cx.m.clock;
            let out = (self.run)(cx, &mut self.regs, entry);
            if out == entry && cx.m.clock == before {
                return Ok(Stop::Uncompiled);
            }
            self.pc = out & 0xFF_FFFF;
            if out & STOP != 0 {
                return Err(CpuError::Stopped { pc: self.pc });
            }
            if out & WAIT != 0 {
                self.waiting = true;
                cx.budget = 0;
            }
            if (self.reg(isa::FI) != 0) != budget_mask {
                // The budget was computed for the other I flag: poll again.
                cx.budget = 0;
            }
        }
    }
}
