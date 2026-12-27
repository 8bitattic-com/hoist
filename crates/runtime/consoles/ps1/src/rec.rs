//! Runtime for compiled PlayStation code.
//!
//! The code generator turns every instruction a build found into Rust
//! region functions of the shape `fn(&mut Ctx, &mut [u32; SLOTS], pc) -> pc`.
//! The BIOS's code is compiled as it is in ROM. Everything else runs from
//! RAM, where a game loads it from the disc, so it is compiled from the
//! bytes a build saw there, page by page: a page's code is a [`Variant`],
//! and a page can have several (overlays loaded to the same place). Before
//! a variant runs, the dispatcher checks that RAM holds its bytes, and it
//! trusts the check until a store hits one of them ([`CodeWatch`]).
//!
//! Timing is the interpreter's exactly: both count cycles into
//! [`Machine::clock`] the same way and catch the hardware up lazily. Compiled
//! code returns to the dispatcher ([`Compiled::run_frame`]) when the budget
//! ([`Machine::due`]) runs out, or when something may make an interrupt due
//! sooner: an I/O access ([`Machine::replan`]), a change to the status or
//! cause register, or a store to compiled code.
//!
//! [`CodeWatch`]: crate::machine::CodeWatch

use crate::cpu::{self, CpuError, Progress, Ps1, RegFile};
use crate::machine::{Machine, PAGE_BITS};
use hoist_ir::{Reg, Size};
use hoist_isa_r3000 as isa;

/// Length of the register array compiled code is passed.
pub const SLOTS: usize = 40;

/// Low bit of a returned `pc`: the instruction there is illegal.
pub const ILLEGAL: u32 = 1;

pub type RunFn = fn(&mut Ctx, &mut [u32; SLOTS], u32) -> u32;

/// One page's code as a build compiled it: the page's address (as the CPU
/// runs it), and every word of its instructions, by index in the page.
pub struct Variant {
    pub page: u32,
    pub words: &'static [(u16, u32)],
}

/// A compiled program: its entry, and the RAM code it was compiled from.
#[derive(Clone, Copy)]
pub struct Program {
    pub run: RunFn,
    pub variants: &'static [Variant],
}

/// State shared between compiled code and the dispatcher.
pub struct Ctx<'a> {
    pub m: &'a mut Machine,
    /// Compiled code returns to the dispatcher once `m.clock >= budget`.
    pub budget: u64,
    variants: &'static [Variant],
    /// The page generation each variant was last found good at (0: never).
    checked: &'a mut [u32],
}

impl Ctx<'_> {
    #[inline(never)]
    pub fn load(&mut self, addr: u32, size: Size) -> u32 {
        let v = self.m.read(addr, size);
        if self.m.replan {
            self.budget = 0;
        }
        v
    }

    #[inline(never)]
    pub fn store(&mut self, addr: u32, size: Size, v: u32) {
        self.m.write(addr, size, v);
        if self.m.replan || self.m.code.hit {
            self.budget = 0;
        }
    }

    pub fn load8(&mut self, addr: u32) -> u32 {
        self.load(addr, Size::Byte)
    }
    pub fn load16(&mut self, addr: u32) -> u32 {
        self.load(addr, Size::Half)
    }
    pub fn load32(&mut self, addr: u32) -> u32 {
        self.load(addr, Size::Word)
    }
    pub fn store8(&mut self, addr: u32, v: u32) {
        self.store(addr, Size::Byte, v)
    }
    pub fn store16(&mut self, addr: u32, v: u32) {
        self.store(addr, Size::Half, v)
    }
    pub fn store32(&mut self, addr: u32, v: u32) {
        self.store(addr, Size::Word, v)
    }

    #[inline(never)]
    pub fn gte(&mut self, func: u16, a: u32, b: u32) -> u32 {
        self.m.gte_call(func, &[a, b])
    }

    /// Which of the variants `ids`, compiled for the page `pc` is in, has
    /// code at `pc` and is what RAM holds now.
    #[inline(never)]
    pub fn variant(&mut self, pc: u32, ids: &[u16]) -> Option<u16> {
        let page = ((pc & 0x1F_FFFF) >> PAGE_BITS) as usize;
        let generation = self.m.code.generation[page];
        let index = ((pc >> 2) & ((1 << (PAGE_BITS - 2)) - 1)) as u16;
        let variants = self.variants;
        let has = |id: u16| {
            variants[id as usize]
                .words
                .binary_search_by_key(&index, |&(i, _)| i)
                .is_ok()
        };
        if let Some(&id) = ids
            .iter()
            .find(|&&id| self.checked[id as usize] == generation && has(id))
        {
            return Some(id);
        }
        let base = pc & 0x1F_F000;
        let found = ids.iter().copied().filter(|&id| has(id)).find(|&id| {
            variants[id as usize]
                .words
                .iter()
                .all(|&(i, w)| self.m.ram_word(base + i as u32 * 4) == w)
        })?;
        self.checked[found as usize] = generation;
        Some(found)
    }
}

/// CPU state for compiled code, and the dispatcher that drives it.
pub struct Compiled {
    pub regs: [u32; SLOTS],
    pub pc: u32,
    program: Program,
    checked: Vec<u32>,
}

impl Compiled {
    /// Start from the interpreter's state, watching the program's RAM code.
    pub fn new(program: Program, ps1: &mut Ps1) -> Self {
        let mut regs = [0u32; SLOTS];
        regs[..isa::COUNT].copy_from_slice(ps1.regs.values());
        for v in program.variants {
            for &(i, _) in v.words {
                ps1.machine.code.watch((v.page & 0x1F_FFFF) + i as u32 * 4);
            }
        }
        Compiled {
            regs,
            pc: ps1.pc,
            program,
            checked: vec![0; program.variants.len()],
        }
    }

    /// The same program, started again from the CPU's state after a reset.
    pub fn restart(self, ps1: &mut Ps1) -> Self {
        Self::new(self.program, ps1)
    }

    /// Run the instruction at `pc` through the interpreter.
    fn interpret_one(&mut self, ps1: &mut Ps1) -> Result<(), CpuError> {
        for (i, &v) in self.regs[..isa::COUNT].iter().enumerate() {
            ps1.regs.set(Reg(i as u16), v);
        }
        ps1.pc = self.pc;
        let r = ps1.step();
        self.regs[..isa::COUNT].copy_from_slice(ps1.regs.values());
        self.pc = ps1.pc;
        r
    }

    /// Run until the frame is done, or the drive waits for the host;
    /// code that was not compiled runs through the interpreter (which
    /// notes it in `ps1.trace`).
    pub fn run_frame(&mut self, ps1: &mut Ps1) -> Result<Progress, CpuError> {
        // A frame that ended as the drive began to wait is still to be given.
        ps1.machine.frame_done &= ps1.machine.media_wait();
        let mut budget = 0;
        loop {
            let m = &mut ps1.machine;
            if m.clock >= budget || m.replan || m.code.hit {
                m.replan = false;
                m.code.hit = false;
                m.sync();
                if m.media_wait() {
                    return Ok(Progress::Media);
                }
                if m.frame_done {
                    return Ok(Progress::Frame);
                }
                if let Some(pc) = cpu::interrupt(&mut self.regs, m, self.pc) {
                    self.pc = pc;
                }
                budget = m.due();
            }
            m.isolated = self.regs.get(isa::SR) & isa::sr::ISC != 0;
            let entry = self.pc;
            let before = m.clock;
            let mut cx = Ctx {
                m,
                budget,
                variants: self.program.variants,
                checked: &mut self.checked,
            };
            let out = (self.program.run)(&mut cx, &mut self.regs, entry);
            budget = cx.budget;
            if out == entry && ps1.machine.clock == before {
                self.interpret_one(ps1)?;
                continue;
            }
            if out & ILLEGAL != 0 {
                let pc = out & !3;
                let word = u32::from_le_bytes([0, 1, 2, 3].map(|i| ps1.machine.peek(pc + i)));
                return Err(CpuError::Illegal { pc, word });
            }
            self.pc = out;
        }
    }
}
