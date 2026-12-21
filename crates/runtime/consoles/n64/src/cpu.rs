//! The VR4300 (lifted by `hoist-isa-vr4300`) on the Nintendo 64: the
//! interpreter, and interrupts.

use crate::machine::Machine;
use hoist_core::{Loc, RAM_SPACE};
use hoist_interp::{Event, Registers, Scratch, execute};
use hoist_ir::{Inst, Isa};
use hoist_isa_vr4300::{self as isa, Vr4300};
use std::collections::{HashMap, HashSet};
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
    cache: HashMap<u32, (u64, Rc<Inst>)>,
    scratch: Scratch,
    /// Every instruction the interpreter ran, when set.
    pub trace: Option<HashSet<Loc>>,
}

impl N64 {
    pub fn new(machine: Machine) -> N64 {
        let mut regs = Registers::new(isa::REGISTERS);
        for (r, v) in machine.boot_registers() {
            regs.set64(isa::gpr(r), v);
        }
        let pc = machine.entry();
        N64 {
            machine,
            regs,
            pc,
            cache: HashMap::new(),
            scratch: Scratch::default(),
            trace: None,
        }
    }

    fn words(&self, pc: u32) -> u64 {
        let w =
            |a: u32| u32::from_be_bytes([0, 1, 2, 3].map(|i| self.machine.peek(a.wrapping_add(i))));
        (w(pc) as u64) << 32 | w(pc.wrapping_add(4)) as u64
    }

    fn lifted(&mut self, pc: u32) -> Rc<Inst> {
        let key = self.words(pc);
        if let Some((k, inst)) = self.cache.get(&pc)
            && *k == key
        {
            return inst.clone();
        }
        let m = &self.machine;
        let inst = Rc::new(Vr4300.lift(pc, &mut |a| m.peek(a)));
        self.cache.insert(pc, (key, inst.clone()));
        inst
    }

    /// Run one instruction (a branch with its delay slot).
    pub fn step(&mut self) -> Result<(), CpuError> {
        let pc = self.pc;
        let inst = self.lifted(pc);
        if let Some(t) = &mut self.trace {
            t.insert(loc(&self.machine, pc));
        }
        self.machine.clock += inst.cycles as u64;
        self.machine.cop0.retired += 1;
        let out = execute(&inst, &mut self.regs, &mut self.machine, &mut self.scratch);
        if out.event == Event::Illegal {
            let word = (self.words(pc) >> 32) as u32;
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

    /// Run until the frame is done (a field of video ends).
    pub fn run_frame(&mut self) -> Result<(), CpuError> {
        self.machine.frame_done = false;
        let mut budget = 0;
        loop {
            if self.machine.clock >= budget || self.machine.replan {
                self.machine.replan = false;
                self.machine.sync();
                if self.machine.frame_done {
                    return Ok(());
                }
                if let Some(pc) = N64::interrupt(&mut self.machine, self.pc) {
                    self.pc = pc;
                }
                budget = self.machine.due();
            }
            self.step()?;
        }
    }
}
