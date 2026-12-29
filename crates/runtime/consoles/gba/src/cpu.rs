//! The ARM7TDMI (lifted by `hoist-isa-arm7tdmi`) in the console:
//! interrupts, and [`Gba`], the interpreter.

use crate::machine::{BIOS_SIZE, Machine};
use hoist_core::loc::{LocHash, Trace};
use hoist_core::pages::PageLog;
use hoist_core::{Loc, RAM_SPACE};
use hoist_interp::{Bus, Registers, Scratch, execute};
use hoist_ir::{Inst, Isa, Reg};
use hoist_isa_arm7tdmi::{self as isa, Arm7, THUMB, bank_of, mode, vector};
use std::collections::HashMap;
use std::rc::Rc;

/// Where code at `pc` (with [`THUMB`]) is, in traces, misses and labels:
/// space 0 for the BIOS and the cartridge, whose addresses tell them apart,
/// [`RAM_SPACE`] for both RAMs. The address is the CPU's, with [`THUMB`].
pub fn loc(pc: u32) -> Loc {
    Loc {
        space: if is_ram(pc) { RAM_SPACE } else { 0 },
        addr: pc,
    }
}

/// Whether `pc` runs from the console's RAM.
pub fn is_ram(pc: u32) -> bool {
    matches!(pc >> 24, 2 | 3)
}

/// Whether code at `pc` runs from memory a build can know, with a cartridge
/// of `rom` bytes: anywhere else (video memory, the cartridge's RAM, nothing
/// at all) the interpreter runs it, and nobody is told.
pub fn is_known(pc: u32, rom: usize) -> bool {
    match pc >> 24 {
        0 => pc < BIOS_SIZE as u32,
        2 | 3 => true,
        8..=13 => ((pc & 0x01FF_FFFF) as usize) < rom,
        _ => false,
    }
}

/// The CPU's address for a place in RAM that repeats: the first.
pub fn canonical(pc: u32) -> u32 {
    match pc >> 24 {
        2 => pc & 0x0203_FFFF,
        3 => pc & 0x0300_7FFF,
        _ => pc,
    }
}

/// Register access shared by the interpreter's registers and compiled code's array.
pub trait RegFile {
    fn get(&self, r: Reg) -> u32;
    fn set(&mut self, r: Reg, v: u32);
}

impl RegFile for Registers {
    fn get(&self, r: Reg) -> u32 {
        Registers::get(self, r)
    }
    fn set(&mut self, r: Reg, v: u32) {
        Registers::set(self, r, v)
    }
}

impl<const N: usize> RegFile for [u32; N] {
    fn get(&self, r: Reg) -> u32 {
        self[r.0 as usize]
    }
    fn set(&mut self, r: Reg, v: u32) {
        self[r.0 as usize] = v;
    }
}

/// The flags and mode registers, with their places in the status register.
const STATUS: [(Reg, u32); 7] = [
    (isa::N, 31),
    (isa::Z, 30),
    (isa::C, 29),
    (isa::V, 28),
    (isa::I, 7),
    (isa::F, 6),
    (isa::MODE, 0),
];

/// Take an interrupt, if there is one and the CPU lets it, before the
/// instruction at `pc`. Returns where the CPU goes.
pub fn interrupt(regs: &mut impl RegFile, m: &mut Machine, pc: u32) -> Option<u32> {
    if regs.get(isa::I) != 0 || !m.irq_line() {
        return None;
    }
    let status = STATUS
        .iter()
        .fold((pc & THUMB) << 5, |v, &(r, shift)| v | regs.get(r) << shift);
    // Change to the interrupt mode's registers.
    let old = regs.get(isa::MODE);
    if old == mode::FIQ {
        for i in 0..5 {
            let (a, b) = (isa::gpr(8 + i), Reg(isa::OTHER_R8.0 + i as u16));
            let (x, y) = (regs.get(a), regs.get(b));
            regs.set(a, y);
            regs.set(b, x);
        }
    }
    let (from, to) = (bank_of(old), bank_of(mode::IRQ));
    regs.set(from.sp, regs.get(isa::SP));
    regs.set(from.lr, regs.get(isa::LR));
    regs.set(from.spsr, regs.get(isa::SPSR));
    regs.set(isa::SP, regs.get(to.sp));
    regs.set(isa::LR, (pc & !THUMB).wrapping_add(4));
    regs.set(isa::SPSR, status);
    regs.set(isa::MODE, mode::IRQ);
    regs.set(isa::I, 1);
    // The instruction that didn't run has the next but one fetched.
    let width = if pc & THUMB != 0 { 2 } else { 4 };
    m.fetch(pc.wrapping_add(2 * width));
    m.refill(vector::IRQ);
    Some(vector::IRQ)
}

/// An instruction as it was last decoded: from which bytes, and when it was
/// last noted, as [`Gba::notes`] had it then.
struct Cached {
    word: u32,
    noted: u64,
    inst: Rc<Inst>,
}

/// The console with an interpreting CPU.
pub struct Gba {
    pub machine: Machine,
    pub regs: Registers,
    /// The next instruction, with [`THUMB`] in Thumb state.
    pub pc: u32,
    cache: HashMap<u32, Cached, LocHash>,
    scratch: Scratch,
    /// Every instruction the interpreter ran, when set.
    pub trace: Option<Trace>,
    /// Pages of the RAM code the interpreter ran, when set.
    pub page_log: Option<PageLog>,
}

impl Gba {
    /// The console as it is switched on: the BIOS runs first.
    pub fn new(mut machine: Machine) -> Gba {
        let mut regs = Registers::new(isa::REGISTERS);
        regs.set(isa::MODE, mode::SUPERVISOR);
        regs.set(isa::I, 1);
        regs.set(isa::F, 1);
        machine.refill(vector::RESET);
        Gba {
            machine,
            regs,
            pc: vector::RESET,
            cache: HashMap::default(),
            scratch: Scratch::default(),
            trace: None,
            page_log: None,
        }
    }

    /// The two halfwords at `pc`, which hold its instruction.
    fn word(&self, pc: u32) -> u32 {
        let at = pc & !1;
        self.machine.peek16(at) | self.machine.peek16(at.wrapping_add(2)) << 16
    }

    /// The instruction `word` holds at `pc`, and when it was last noted.
    fn lifted(&mut self, pc: u32, word: u32) -> (Rc<Inst>, u64) {
        if let Some(c) = self.cache.get(&pc)
            && c.word == word
        {
            return (c.inst.clone(), c.noted);
        }
        let byte = |a: u32| word.to_le_bytes()[(a.wrapping_sub(pc & !1) & 3) as usize];
        let inst = Rc::new(Arm7.lift(pc, &mut |a| byte(a)));
        let cached = Cached {
            word,
            noted: 0,
            inst: inst.clone(),
        };
        self.cache.insert(pc, cached);
        (inst, 0)
    }

    /// Changes when an instruction that was noted may have to be again: never
    /// 0.
    fn notes(&self) -> u64 {
        self.page_log.as_ref().map_or(1, |l| 1 + l.turns())
    }

    /// Note that the interpreter ran the instruction at `pc`.
    fn note(&mut self, pc: u32, inst: &Inst) {
        if !is_known(pc, self.machine.cart.rom.len()) {
            return;
        }
        if let Some(t) = &mut self.trace {
            t.insert(loc(canonical(pc)));
        }
        if let Some(log) = &mut self.page_log
            && is_ram(pc)
        {
            let m = &self.machine;
            let at = canonical(pc);
            if !log.note(at & !THUMB, at, inst.len, |a| m.peek(a)) {
                return;
            }
        }
        let now = self.notes();
        if let Some(c) = self.cache.get_mut(&pc) {
            c.noted = now;
        }
    }

    /// Do what the instruction at `pc` does, using `bus`: the one there now, or
    /// in the bytes `was`. Returns the address of the next.
    pub fn apply(&mut self, pc: u32, was: Option<u32>, bus: &mut impl Bus) -> u32 {
        let word = was.unwrap_or_else(|| self.word(pc));
        let (inst, _) = self.lifted(pc, word);
        execute(&inst, &mut self.regs, bus, &mut self.scratch).next_pc
    }

    /// Run one instruction, and note it when `missed`.
    pub fn step(&mut self, missed: bool) {
        let pc = self.pc;
        let (inst, noted) = self.lifted(pc, self.word(pc));
        if missed && noted != self.notes() {
            self.note(pc, &inst);
        }
        let masked = self.regs.get(isa::I);
        let out = execute(&inst, &mut self.regs, &mut self.machine, &mut self.scratch);
        if self.regs.get(isa::I) != masked {
            // An interrupt may be let in now.
            self.machine.budget = 0;
        }
        self.pc = out.next_pc;
    }

    /// Run until the picture is done.
    pub fn run_frame(&mut self) {
        self.machine.frame_done = false;
        self.machine.budget = 0;
        loop {
            if self.machine.clock >= self.machine.budget {
                self.machine.wait();
                if self.machine.frame_done {
                    return;
                }
                if let Some(pc) = interrupt(&mut self.regs, &mut self.machine, self.pc) {
                    self.pc = pc;
                }
                self.machine.set_budget();
            }
            self.step(true);
        }
    }
}
