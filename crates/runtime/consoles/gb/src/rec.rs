//! Runtime for compiled (recompiled ahead-of-time) game code.
//!
//! The code generator turns every instruction discovery found into Rust,
//! grouped into region functions of the shape
//! `fn(&mut Ctx, &mut [u32; 16], pc) -> pc`. A region runs until control
//! leaves it, or until its cycle budget runs out, then returns the next
//! `pc` to the dispatcher ([`Compiled::run_frame`]).
//!
//! Timing is identical to the interpreter's ([`crate::Cpu`]):
//!
//! - Compiled code adds each instruction's cycles to [`Ctx::cyc`] but does
//!   not tick the hardware. The hardware is caught up ("synced") before any
//!   I/O register access, to the cycle within the instruction the access
//!   happens at, and whenever the budget runs out.
//! - The budget is [`Machine::next_event`]: the earliest point the hardware
//!   could raise an interrupt or otherwise change what the CPU sees. Because
//!   the hardware steps are split-invariant (ticking `a` then `b` cycles is
//!   the same as ticking `a + b`), catching up late gives the same result as
//!   ticking after every instruction, as long as nothing in between looks.
//! - Interrupts are checked at the same instruction boundaries the
//!   interpreter would take them at: whenever the budget runs out, and after
//!   anything that can change `IE`, `IF` or `IME` (I/O writes, `RETI`, the
//!   instruction after `EI`).

use crate::cpu::{GbBus, is_io};
use crate::machine::{GameBoy, Machine};
use hoist_interp::Bus;
use hoist_ir::Reg;
use hoist_isa_sm83 as sm83;

pub use hoist_core::routine::Routine;

/// Input flag: run the instruction at `pc` as the one right after `EI`.
pub const SHADOW: u32 = 1 << 16;
/// Output flags.
pub const HALT: u32 = 1 << 17;
pub const STOP: u32 = 1 << 18;
pub const ILLEGAL: u32 = 1 << 19;

/// The compiled program: runs from `pc` (plus [`SHADOW`]) and returns where to continue.
pub type RunFn = fn(&mut Ctx, &mut [u32; 16], u32) -> u32;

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

impl<'a> Ctx<'a> {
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

    /// Catch the hardware up to the start of the current instruction, unless
    /// an I/O access in it has already taken it further (as the interpreter
    /// only ticks for I/O).
    #[inline]
    fn sync(&mut self) {
        if (self.cyc as i32) >= 0 {
            self.sync_at(0);
        }
    }

    /// Read a byte for compiled code, `at` cycles into the instruction
    /// ([`sm83::first_access`]): RAM directly, I/O once the hardware has
    /// caught up. Compiled code calls this rather than inlining it, which
    /// keeps every memory access small (and in WASM is no slower).
    #[inline(never)]
    pub fn read(&mut self, addr: u32, at: u32) -> u8 {
        let a = addr as u16;
        if let Some(b) = self.m.plain_ram(a) {
            return *b;
        }
        if is_io(a) {
            self.sync_at(at);
        }
        self.m.read8(a as u32)
    }

    /// Write a byte for compiled code; see [`Ctx::read`].
    #[inline(never)]
    pub fn write(&mut self, addr: u32, v: u32, at: u32) {
        let a = addr as u16;
        if let Some(b) = self.m.plain_ram(a) {
            *b = v as u8;
            return;
        }
        if a < 0x8000 {
            self.write_rom(a, v as u8)
        } else if is_io(a) {
            self.write_io(a, v as u8, at)
        } else if (0xA000..0xC000).contains(&a) && self.m.cart.ram_write_needs_sync() {
            // Setting the clock: it must have counted up to now first. The
            // interpreter ticks only for I/O, so this is as of the
            // instruction's start there too.
            self.sync();
            self.m.write8(a as u32, v as u8)
        } else {
            self.m.write8(a as u32, v as u8)
        }
    }

    /// A mapper write. The ROM bank may change, and code compiled for a bank
    /// is only valid while that bank is mapped, so return to the dispatcher
    /// after this instruction.
    fn write_rom(&mut self, a: u16, v: u8) {
        if self.m.cart.control_write_needs_sync(a) {
            // A clock latch copies the clock as of now; the rumble motor
            // switches now.
            self.sync();
        }
        self.m.write8(a as u32, v);
        self.budget = 0;
    }

    /// An I/O write may change interrupts or the hardware's next event:
    /// return to the dispatcher after this instruction.
    fn write_io(&mut self, a: u16, v: u8, at: u32) {
        self.sync_at(at);
        self.m.write8(a as u32, v);
        self.budget = 0;
    }

    /// [`Ctx::write`] for the RAM routine `code`: if the store hits it, the
    /// dispatcher checks it again after this instruction. Bank switches and
    /// DMA start with I/O or mapper writes, which return there too, and the
    /// budget ends where a later block of an H-blank DMA is due.
    #[inline(never)]
    pub fn write_in(&mut self, code: &Routine, addr: u32, v: u32, at: u32) {
        self.write(addr, v, at);
        let hits = |a: u16| code.has((a as u32).wrapping_sub(code.addr));
        let a = addr as u16;
        let hit = hits(a)
            || match a {
                // Work RAM and its echo.
                0xC000..=0xDDFF => hits(a + 0x2000),
                0xE000..=0xFDFF => hits(a - 0x2000),
                // Small cartridge RAMs repeat.
                0xA000..=0xBFFF => code.touches(0xA000, 0xC000),
                _ => false,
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

    /// The ROM bank mapped at 0x4000..=0x7FFF.
    #[inline]
    pub fn high_bank(&self) -> u16 {
        self.m.cart.high_bank()
    }

    /// The ROM bank mapped at 0x0000..=0x3FFF.
    #[inline]
    pub fn bank0(&self) -> usize {
        self.m.cart.bank0()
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
    pub halted: bool,
    /// Total T-cycles run.
    pub cycles: u64,
    /// Where the current frame stops if the screen is off.
    limit: u64,
    run: RunFn,
}

impl Compiled {
    /// Start from the interpreter CPU's state (after `GameBoy::new`).
    pub fn new(run: RunFn, cpu: &crate::Cpu) -> Self {
        let mut regs = [0u32; 16];
        for (i, v) in cpu.regs.values().iter().enumerate() {
            regs[i] = *v;
        }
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
    /// not compiled, so the game keeps playing. `gb` holds the machine; its
    /// CPU's `trace`, when set, collects every instruction the interpreter ran.
    pub fn run_frame(&mut self, gb: &mut GameBoy) -> Result<(), RecError> {
        self.start_frame(&mut gb.machine);
        let r = loop {
            match self.resume(&mut gb.machine) {
                Ok(Stop::Uncompiled) => {
                    if let Err(e) = self.interpret_one(gb) {
                        break Err(e);
                    }
                }
                Ok(Stop::FrameDone) => break Ok(()),
                Err(e) => break Err(e),
            }
        };
        gb.machine.apu.catch_up();
        r
    }

    fn start_frame(&mut self, m: &mut Machine) {
        self.limit = self.cycles + m.start_frame();
    }

    /// Carry on with the current frame: run until it is complete or control
    /// reaches code that was not compiled.
    fn resume(&mut self, m: &mut Machine) -> Result<Stop, RecError> {
        let mut cx = Ctx {
            m,
            cyc: 0,
            budget: 0,
            total: self.cycles,
        };
        let r = self.run_until(&mut cx, self.limit);
        cx.sync();
        self.cycles = cx.total;
        r
    }

    /// Run the instruction at `pc` through the interpreter, as
    /// `GameBoy::run_frame` would. The dispatcher has just caught the
    /// hardware up and checked interrupts at this boundary, and the
    /// interpreter's check at the same moment finds the same, so timing is
    /// the interpreter's exactly.
    fn interpret_one(&mut self, gb: &mut GameBoy) -> Result<(), RecError> {
        let cpu = &mut gb.cpu;
        for (i, v) in self.regs[..cpu.regs.values().len()].iter().enumerate() {
            cpu.regs.set(Reg(i as u16), *v);
        }
        cpu.pc = self.pc;
        cpu.halted = self.halted;
        cpu.cycles = self.cycles;
        let r = cpu.step(&mut gb.machine);
        for (i, v) in cpu.regs.values().iter().enumerate() {
            self.regs[i] = *v;
        }
        self.pc = cpu.pc;
        self.halted = cpu.halted;
        self.cycles = cpu.cycles;
        r.map(|_| ()).map_err(|_| RecError { pc: self.pc })
    }

    fn run_until(&mut self, cx: &mut Ctx, limit: u64) -> Result<Stop, RecError> {
        const IME: usize = sm83::IME.0 as usize;
        const IME_PENDING: usize = sm83::IME_PENDING.0 as usize;
        loop {
            if cx.cyc >= cx.budget {
                cx.sync();
                if cx.m.ppu.frame_done || cx.total >= limit {
                    return Ok(Stop::FrameDone);
                }
                let left = (limit - cx.total).min(u32::MAX as u64) as u32;
                cx.budget = cx.m.next_event().min(left);
            }

            let pending = cx.m.pending_interrupts();
            if self.halted {
                if pending == 0 {
                    // Nothing can wake the CPU before the budget runs out.
                    let left = cx.budget - cx.cyc;
                    cx.cyc += (left + 3) & !3;
                    continue;
                }
                self.halted = false;
            }

            if self.regs[IME] != 0 && pending != 0 {
                let n = pending.trailing_zeros() as u8;
                cx.m.acknowledge_interrupt(n);
                self.regs[IME] = 0;
                let sp = (self.regs[sm83::SP.0 as usize] as u16).wrapping_sub(2);
                self.regs[sm83::SP.0 as usize] = sp as u32;
                cx.write(sp as u32, self.pc as u32 & 0xFF, 0);
                cx.write(sp.wrapping_add(1) as u32, self.pc as u32 >> 8, 0);
                self.pc = sm83::interrupt_vector(n as u16);
                cx.cyc += sm83::INTERRUPT_CYCLES;
                continue;
            }

            let entry = self.pc as u32
                | if self.regs[IME_PENDING] != 0 {
                    SHADOW
                } else {
                    0
                };
            // Compiled code always spends cycles, so a region that returns its
            // entry unchanged without any found no code there. Count total time:
            // an I/O access syncs mid-region, which resets `cyc`.
            let before = cx.total + cx.cyc as u64;
            // Code in RAM is checked against its bytes.
            cx.m.settle(self.pc);
            let out = (self.run)(cx, &mut self.regs, entry);
            if out == entry && cx.total + cx.cyc as u64 == before {
                return Ok(Stop::Uncompiled);
            }
            self.pc = out as u16;
            if out & (HALT | STOP | ILLEGAL) != 0 {
                if out & ILLEGAL != 0 {
                    return Err(RecError { pc: self.pc });
                }
                if out & HALT != 0 {
                    if entry & SHADOW != 0 && pending != 0 {
                        // `EI; HALT` with an interrupt waiting (a shadow
                        // entry runs just the one instruction): the interrupt
                        // returns to the HALT, as in `Cpu::step`.
                        self.pc = self.pc.wrapping_sub(1);
                    } else {
                        self.halted = true;
                    }
                }
                if out & STOP != 0 {
                    cx.sync();
                    cx.m.stop();
                    cx.budget = 0;
                }
            }
        }
    }
}
