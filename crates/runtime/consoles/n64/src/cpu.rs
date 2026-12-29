//! The VR4300 (lifted by `hoist-isa-vr4300`) on the Nintendo 64: the
//! interpreter, and interrupts.

use crate::code::note;
use crate::machine::Machine;
use hoist_core::loc::{LocHash, Trace};
use hoist_core::{Loc, RAM_SPACE};
use hoist_interp::{Event, Registers, Scratch, execute};
use hoist_ir::{Inst, Isa};
use hoist_isa_vr4300::{self as isa, Vr4300};
use std::collections::HashMap;
use std::rc::Rc;

/// Where code at `pc` is, in traces, misses and labels: code runs from
/// RDRAM ([`RAM_SPACE`]), or from the cart (space 0); the address is the CPU's.
pub fn loc(m: &Machine, pc: u32) -> Loc {
    let rom = m.phys(pc).is_some_and(|p| p >= 0x1000_0000);
    Loc {
        space: if rom { 0 } else { RAM_SPACE },
        addr: pc,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CpuError {
    Illegal { pc: u32, word: u32 },
}

impl std::fmt::Display for CpuError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CpuError::Illegal { pc, word } => {
                write!(f, "illegal instruction {word:#010x} at {pc:#010x}")
            }
        }
    }
}

/// The console with an interpreting CPU.
pub struct N64 {
    pub machine: Machine,
    pub regs: Registers,
    pub pc: u32,
    cache: HashMap<u32, (u64, Rc<Inst>), LocHash>,
    scratch: Scratch,
    /// Every instruction the interpreter ran, when set.
    pub trace: Option<Trace>,
    /// The clock the hardware next needs a look at, which an idle loop skips to.
    budget: u64,
}

/// Whether the two words at `pc` are an idle loop: a branch or jump to
/// itself with nothing in its delay slot, which only an interrupt leaves.
pub fn is_idle_loop(pc: u32, words: u64) -> bool {
    let (w, slot) = ((words >> 32) as u32, words as u32);
    let jump_self = 0x0800_0000 | ((pc >> 2) & 0x03FF_FFFF);
    slot == 0 && (w == 0x1000_FFFF || w == jump_self)
}

impl N64 {
    pub fn new(machine: Machine) -> N64 {
        let mut regs = Registers::new(isa::REGISTERS);
        for (r, v) in machine.boot_registers() {
            regs.set64(isa::gpr(r), v);
        }
        let pc = machine.entry;
        N64 {
            machine,
            regs,
            pc,
            cache: HashMap::default(),
            scratch: Scratch::default(),
            trace: None,
            budget: 0,
        }
    }

    /// The instruction at `pc`, and the two words it was lifted from.
    fn lifted(&mut self, pc: u32) -> (Rc<Inst>, u64) {
        let key = self.machine.words(pc);
        if let Some((k, inst)) = self.cache.get(&pc)
            && *k == key
        {
            return (inst.clone(), key);
        }
        let m = &self.machine;
        let inst = Rc::new(Vr4300.lift(pc, &mut |a| m.peek(a)));
        self.cache.insert(pc, (key, inst.clone()));
        (inst, key)
    }

    /// The code at `vaddr` (`pc`, or its delay slot) isn't mapped: go to the
    /// game's handler.
    fn fetch_miss(&mut self, vaddr: u32) -> Result<(), CpuError> {
        self.machine.clock += 1;
        self.pc = self.machine.cop0.fetch_miss(vaddr, self.pc);
        Ok(())
    }

    /// Run one instruction (a branch with its delay slot).
    pub fn step(&mut self) -> Result<(), CpuError> {
        let pc = self.pc;
        if self.machine.phys(pc).is_none() {
            return self.fetch_miss(pc);
        }
        let (inst, words) = self.lifted(pc);
        let slot = pc.wrapping_add(4);
        if inst.len == 8 && slot & 0xFFF == 0 && self.machine.phys(slot).is_none() {
            return self.fetch_miss(slot);
        }
        if !self.machine.cop0.fpu_usable() {
            // The FPU is unusable: an instruction using it (or its delay
            // slot) raises the exception before it runs, so it isn't noted
            // as run (compiled code hands it over for this).
            let (main, slot) = ((words >> 32) as u32, words as u32);
            let in_slot = inst.len == 8 && isa::uses_fpu(slot);
            if isa::uses_fpu(main) || in_slot {
                self.machine.clock += 1;
                self.pc = self.machine.cop0.unusable(1, pc, !isa::uses_fpu(main));
                return Ok(());
            }
        }
        if let Some(t) = &mut self.trace {
            t.insert(loc(&self.machine, pc));
        }
        if self.machine.page_log.is_some() {
            let phys = self.machine.phys(pc);
            let m = &mut self.machine;
            if let Some(log) = &mut m.page_log {
                note(log, &m.rdram[..], phys, pc, inst.len);
            }
        }
        if is_idle_loop(pc, words) {
            // Nothing changes until the hardware's next event: go straight
            // there (compiled code's dispatcher does the same).
            self.machine.clock = self.machine.clock.max(self.budget);
            return Ok(());
        }
        self.machine.clock += inst.cycles as u64;
        let out = execute(&inst, &mut self.regs, &mut self.machine, &mut self.scratch);
        if out.event == Event::Illegal {
            let word = (self.machine.words(pc) >> 32) as u32;
            return Err(CpuError::Illegal { pc, word });
        }
        self.pc = out.next_pc;
        Ok(())
    }

    /// Take an interrupt, if one is due and enabled, before the instruction at `pc`.
    pub fn interrupt(m: &mut Machine, pc: u32) -> Option<u32> {
        let line = m.rcp_line();
        m.cop0.pending(line).then(|| m.cop0.interrupt(pc))
    }

    /// Catch the hardware up, before the instruction at `pc`, and take an
    /// interrupt if one is due. Returns the clock it next needs a look at,
    /// and where the CPU goes on, or `None` when the frame is done.
    pub fn hardware(m: &mut Machine, pc: u32) -> Option<(u64, u32)> {
        m.sync();
        // What that raised is looked at here: it asks for no other look.
        m.replan = false;
        if m.frame_done {
            return None;
        }
        let pc = N64::interrupt(m, pc).unwrap_or(pc);
        Some((m.due(), pc))
    }

    /// Set the clock the hardware next needs a look at, which an idle loop skips to.
    pub fn set_budget(&mut self, budget: u64) {
        self.budget = budget;
    }

    /// Run until the frame is done (a field of video ends).
    pub fn run_frame(&mut self) -> Result<(), CpuError> {
        self.machine.frame_done = false;
        self.budget = 0;
        loop {
            if self.machine.clock >= self.budget || self.machine.replan {
                let Some(next) = N64::hardware(&mut self.machine, self.pc) else {
                    return Ok(());
                };
                (self.budget, self.pc) = next;
            }
            self.step()?;
        }
    }
}
