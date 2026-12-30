//! Runtime for compiled (recompiled ahead-of-time) game code.
//!
//! The code generator turns every instruction discovery found into Rust,
//! grouped into region functions of the shape
//! `fn(&mut Ctx, &mut [u32; REGS], pc) -> pc`. A region runs until control
//! leaves it, or until its cycle budget runs out, then returns the next
//! `pc` to the dispatcher ([`Compiled::run_frame`]).
//!
//! Timing is identical to the interpreter's ([`crate::Cpu`]):
//!
//! - Compiled code adds each instruction's cycles to [`Ctx::cyc`] but does
//!   not tick the hardware. The hardware is caught up ("synced") before any
//!   port access, to the T-state the access happens at, and whenever the
//!   budget runs out.
//! - The budget is [`Vdp::next_event`](crate::vdp::Vdp::next_event): the
//!   earliest the chip could interrupt or finish the picture. Ticking the
//!   hardware `a` then `b` T-states is the same as ticking `a + b`, so
//!   catching up late gives the same result as ticking after every
//!   instruction, as long as nothing in between looks.
//! - Interrupts are checked at the same instruction boundaries the
//!   interpreter would take them at: whenever the budget runs out, and after
//!   anything that can change whether one is due or accepted (port writes,
//!   `EI` and the instruction after it, `RETN`).

use crate::cpu::{CpuError, PORT_MOVES};
use crate::machine::{Console, Machine};
use hoist_ir::Reg;
use hoist_isa_z80 as z80;

pub use hoist_core::routine::Routine;

/// Registers compiled code is passed.
pub const REGS: usize = z80::REGISTERS.len();

/// Output flag: the CPU halted.
pub const HALT: u32 = 1 << 16;

/// The compiled program: runs from `pc` and returns where to continue.
pub type RunFn = fn(&mut Ctx, &mut [u32; REGS], u32) -> u32;

/// State shared between compiled code and the dispatcher.
pub struct Ctx<'a> {
    m: &'a mut Machine,
    /// Cycles run since the hardware was last caught up, up to the start of
    /// the current instruction. After a sync part way through an
    /// instruction it is below zero (wrapping) until the instruction adds
    /// its cycles.
    pub cyc: u32,
    /// Compiled code returns to the dispatcher once `cyc >= budget`.
    pub budget: u32,
    /// Total cycles the hardware has been ticked.
    total: u64,
}

impl Ctx<'_> {
    /// Catch the hardware up with the CPU, to `at` cycles into the current
    /// instruction.
    #[inline]
    fn sync_at(&mut self, at: u32) {
        let n = self.cyc.wrapping_add(at);
        if n as i32 > 0 {
            self.m.tick(n);
            self.total += n as u64;
            self.budget = self.budget.saturating_sub(n);
            self.cyc = 0u32.wrapping_sub(at);
        }
    }

    /// Read a byte for compiled code. Compiled code calls this rather than
    /// inlining it, which keeps every memory access small.
    #[inline(never)]
    pub fn read(&mut self, addr: u32) -> u8 {
        self.m.peek(addr as u16)
    }

    /// Write a byte for compiled code. A write to the mapper may change the
    /// ROM bank, and code compiled for a bank is only valid while that is
    /// mapped, so return to the dispatcher after this instruction.
    #[inline(never)]
    pub fn write(&mut self, addr: u32, v: u32) {
        if self.m.poke(addr as u16, v as u8) {
            self.budget = 0;
        }
    }

    /// Read a port, in a machine cycle that starts `at` cycles into the
    /// instruction. If that lets go of the interrupt line, the next interrupt
    /// can come before what the budget was for: return to the dispatcher
    /// after this instruction.
    #[inline(never)]
    pub fn port_in(&mut self, port: u32, at: u32) -> u32 {
        self.sync_at(at + PORT_MOVES);
        let held = self.m.vdp.interrupt();
        let v = self.m.port_in(port) as u32;
        if held && !self.m.vdp.interrupt() {
            self.budget = 0;
        }
        v
    }

    /// Write a port; see [`Ctx::port_in`]. That may change when the hardware
    /// next interrupts: return to the dispatcher after this instruction.
    #[inline(never)]
    pub fn port_out(&mut self, port: u32, v: u32, at: u32) -> u32 {
        self.sync_at(at + PORT_MOVES);
        self.m.port_out(port, v as u8);
        self.budget = 0;
        0
    }

    /// [`Ctx::write`] for the RAM routine `code`: if the store may change it,
    /// the dispatcher checks it again after this instruction.
    #[inline(never)]
    pub fn write_in(&mut self, code: &Routine, addr: u32, v: u32) {
        self.write(addr, v);
        let hits = |a: u32| code.has((a & 0xFFFF).wrapping_sub(code.addr));
        let hit = if addr & 0xFFFF >= 0xC000 {
            // The console's RAM is there twice.
            hits(addr) || hits(addr ^ 0x2000)
        } else {
            // The cartridge's.
            code.touches(0, 0xC000)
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

    /// The ROM bank mapped at `addr`, or `None` in RAM.
    #[inline]
    pub fn bank(&self, addr: u32) -> Option<u16> {
        self.m.code_bank(addr as u16)
    }
}

/// Where compiled code stopped.
enum Stop {
    /// The frame is complete.
    FrameDone,
    /// The interpreter has a step to do: accepting an interrupt, or an
    /// instruction that was not compiled.
    Interpret,
}

/// CPU state for compiled code, and the dispatcher that drives it.
pub struct Compiled {
    pub regs: [u32; REGS],
    pub pc: u16,
    pub halted: bool,
    /// Total T-states run.
    pub cycles: u64,
    /// Where the current frame stops if its picture doesn't end.
    limit: u64,
    run: RunFn,
}

impl Compiled {
    /// Start from the interpreter CPU's state (after `Console::new`).
    pub fn new(run: RunFn, cpu: &crate::Cpu) -> Self {
        let mut regs = [0u32; REGS];
        regs.copy_from_slice(cpu.regs.values());
        Compiled {
            regs,
            pc: cpu.pc,
            halted: cpu.halted,
            cycles: cpu.cycles,
            limit: 0,
            run,
        }
    }

    /// The same program, started again from the CPU's state after a reset.
    pub fn restart(self, cpu: &crate::Cpu) -> Self {
        Self::new(self.run, cpu)
    }

    /// Run the next frame, falling back to the interpreter for code that was
    /// not compiled, so the game keeps playing. `console` holds the machine;
    /// its CPU's `misses`, when set, collect every instruction the
    /// interpreter ran.
    pub fn run_frame(&mut self, console: &mut Console) -> Result<(), CpuError> {
        self.limit = self.cycles + console.machine.start_frame();
        while let Stop::Interpret = self.resume(&mut console.machine) {
            self.interpret_one(console)?;
        }
        Ok(())
    }

    /// Carry on with the current frame: run until it is complete or the
    /// interpreter is needed.
    fn resume(&mut self, m: &mut Machine) -> Stop {
        let mut cx = Ctx {
            m,
            cyc: 0,
            budget: 0,
            total: self.cycles,
        };
        let stop = self.run_until(&mut cx, self.limit);
        cx.sync_at(0);
        self.cycles = cx.total;
        stop
    }

    /// Run one step of the interpreter, as `Console::run_frame` would. The
    /// dispatcher has just caught the hardware up at this boundary, so timing
    /// is the interpreter's exactly.
    fn interpret_one(&mut self, console: &mut Console) -> Result<(), CpuError> {
        let cpu = &mut console.cpu;
        for (i, v) in self.regs.iter().enumerate() {
            cpu.regs.set(Reg(i as u16), *v);
        }
        cpu.pc = self.pc;
        cpu.halted = self.halted;
        cpu.cycles = self.cycles;
        let r = cpu.step(&mut console.machine);
        self.regs.copy_from_slice(cpu.regs.values());
        self.pc = cpu.pc;
        self.halted = cpu.halted;
        self.cycles = cpu.cycles;
        r.map(|_| ())
    }

    fn run_until(&mut self, cx: &mut Ctx, limit: u64) -> Stop {
        const EI_PENDING: usize = z80::EI_PENDING.0 as usize;
        const IFF1: usize = z80::IFF1.0 as usize;
        const R: usize = z80::R.0 as usize;
        loop {
            if cx.cyc >= cx.budget {
                cx.sync_at(0);
                if cx.m.vdp.frame_done || cx.total >= limit {
                    return Stop::FrameDone;
                }
                let left = (limit - cx.total).min(u32::MAX as u64) as u32;
                cx.budget = cx.m.vdp.next_event().min(left);
            }

            let held = self.regs[EI_PENDING] != 0;
            if cx.m.nmi || !held && self.regs[IFF1] != 0 && cx.m.vdp.interrupt() {
                return Stop::Interpret;
            }
            if self.halted {
                // Nothing can wake the CPU before the budget runs out.
                let fetches = (cx.budget - cx.cyc).div_ceil(z80::HALT_CYCLES);
                cx.cyc += fetches * z80::HALT_CYCLES;
                self.regs[EI_PENDING] = 0;
                self.regs[R] = (self.regs[R] + fetches) & 0x7F;
                continue;
            }
            if held {
                // One instruction, then look for an interrupt again.
                cx.budget = cx.budget.min(cx.cyc + 1);
                self.regs[EI_PENDING] = 0;
            }

            // Compiled code always spends cycles, so a region that returns
            // without any found no code there. Count total time: a port
            // access syncs mid-region, which resets `cyc`.
            let before = cx.total + cx.cyc as u64;
            let out = (self.run)(cx, &mut self.regs, self.pc as u32);
            if cx.total + cx.cyc as u64 == before {
                self.regs[EI_PENDING] = held as u32;
                return Stop::Interpret;
            }
            self.pc = out as u16;
            self.halted = out & HALT != 0;
        }
    }
}
