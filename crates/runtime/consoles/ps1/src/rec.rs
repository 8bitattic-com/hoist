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
//! [`CodeWatch`]: hoist_core::ram_code::CodeWatch

use crate::cpu::{self, CpuError, Progress, Ps1, RegFile};
use crate::machine::{Machine, RAM_SIZE};
pub use hoist_core::ram_code::Variant;
use hoist_core::ram_code::{PAGE, PAGE_BITS, Variants};
use hoist_ir::{Reg, Size};
use hoist_isa_r3000 as isa;

/// Length of the register array compiled code is passed.
pub const SLOTS: usize = 40;

/// Low bit of a returned `pc`: the instruction there is illegal.
pub const ILLEGAL: u32 = 1;

pub type RunFn = fn(&mut Ctx, &mut [u32; SLOTS], u32) -> u32;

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
    variants: &'a mut Variants,
}

impl Ctx<'_> {
    #[inline(never)]
    fn slow_load(&mut self, addr: u32, size: Size) -> u32 {
        let v = self.m.read(addr, size);
        // Catching the hardware up can have the MDEC's DMA write to RAM.
        if self.m.replan || self.m.code.hit {
            self.budget = 0;
        }
        v
    }

    #[inline(never)]
    fn slow_store(&mut self, addr: u32, size: Size, v: u32) {
        self.m.write(addr, size, v);
        if self.m.replan || self.m.code.hit {
            self.budget = 0;
        }
    }

    // RAM and the scratchpad, which most loads and stores are for, are
    // reached from the game's code itself.
    #[inline(always)]
    fn load(&mut self, addr: u32, size: Size) -> u32 {
        match self.m.near_load(addr, size) {
            Some(v) => v,
            None => self.slow_load(addr, size),
        }
    }

    #[inline(always)]
    fn store(&mut self, addr: u32, size: Size, v: u32) {
        match self.m.near_store(addr, size, v) {
            Some(false) => {}
            Some(true) => self.budget = 0,
            None => self.slow_store(addr, size, v),
        }
    }

    #[inline]
    pub fn load8(&mut self, addr: u32) -> u32 {
        self.load(addr, Size::Byte)
    }
    #[inline]
    pub fn load16(&mut self, addr: u32) -> u32 {
        self.load(addr, Size::Half)
    }
    #[inline]
    pub fn load32(&mut self, addr: u32) -> u32 {
        self.load(addr, Size::Word)
    }
    #[inline]
    pub fn store8(&mut self, addr: u32, v: u32) {
        self.store(addr, Size::Byte, v)
    }
    #[inline]
    pub fn store16(&mut self, addr: u32, v: u32) {
        self.store(addr, Size::Half, v)
    }
    #[inline]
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
        let base = pc & (RAM_SIZE as u32 - 1) & !(PAGE - 1);
        let page = base >> PAGE_BITS;
        let m = &mut *self.m;
        let now = (page, m.code.generation[page as usize]);
        let word = |i: u16| m.ram_word(base + i as u32 * 4);
        let (found, checked) = self.variants.find(pc, ids, now, word)?;
        if checked {
            m.code
                .watch_checked(page as usize, self.variants.words(found));
        }
        Some(found)
    }
}

/// CPU state for compiled code, and the dispatcher that drives it.
pub struct Compiled {
    pub regs: [u32; SLOTS],
    pub pc: u32,
    program: Program,
    variants: Variants,
}

impl Compiled {
    /// Start from the interpreter's state.
    pub fn new(program: Program, ps1: &mut Ps1) -> Self {
        let mut regs = [0u32; SLOTS];
        regs[..isa::COUNT].copy_from_slice(ps1.regs.values());
        Compiled {
            regs,
            pc: ps1.pc,
            program,
            variants: Variants::new(program.variants),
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
                variants: &mut self.variants,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::disc::Discs;

    /// Two versions of a page, whose code differs at word 4 and in the first
    /// word of the next page; only the second has code at word 8. And the
    /// next page's own code.
    static VARIANTS: [Variant; 3] = [
        Variant {
            page: 0x8001_0000,
            words: &[(0, 7), (4, 1), (1023, 7), (1024, 1)],
        },
        Variant {
            page: 0x8001_0000,
            words: &[(0, 7), (4, 2), (8, 2), (1023, 7), (1024, 1)],
        },
        Variant {
            page: 0x8001_1000,
            words: &[(0, 1), (1, 1)],
        },
    ];

    /// A store that changes the code that runs sends it back to the
    /// dispatcher, which then finds what RAM holds; one beside it doesn't.
    #[test]
    fn a_store_to_the_code_that_runs_has_it_checked_again() {
        let mut m = Machine::new(Vec::new(), Discs::new(Vec::new(), &[]), 0);
        let mut variants = Variants::new(&VARIANTS);
        let mut cx = Ctx {
            m: &mut m,
            budget: u64::MAX,
            variants: &mut variants,
        };
        let which = |cx: &mut Ctx| {
            cx.m.code.hit = false;
            cx.m.replan = false;
            cx.budget = u64::MAX;
            let known = cx.variant(0x8001_0000, &[0, 1]);
            assert_eq!(cx.variant(0xA001_0000, &[0, 1]), known);
            known
        };
        for (at, v) in [(0, 7), (0x10, 1), (0xFFC, 7), (0x1000, 1), (0x1004, 1)] {
            cx.store32(0x8001_0000 + at, v);
        }
        assert_eq!(which(&mut cx), Some(0));
        // Beside the code, though the other version has code there.
        cx.store32(0x8001_0020, 2);
        cx.store8(0x8001_0017, 1);
        assert_eq!(cx.budget, u64::MAX);
        // By a byte, and through the other addresses of RAM.
        cx.store8(0x8001_0010, 2);
        assert_eq!(cx.budget, 0);
        assert_eq!(which(&mut cx), Some(1));
        cx.store16(0xA061_0010, 1);
        assert_eq!(cx.budget, 0);
        assert_eq!(which(&mut cx), Some(0));
        // A store the cache takes.
        cx.m.isolated = true;
        cx.store32(0x8001_0010, 2);
        cx.m.isolated = false;
        assert_eq!(cx.budget, u64::MAX);
        assert_eq!(which(&mut cx), Some(0));
        // The other version's code no longer matters.
        cx.store32(0x8001_0020, 3);
        assert_eq!(cx.budget, u64::MAX);
        // A delay slot on the next page, which has code of its own.
        assert_eq!(cx.variant(0x8001_1000, &[2]), Some(2));
        cx.store32(0x8001_1004, 5);
        assert_eq!(cx.budget, 0);
        assert_eq!(which(&mut cx), Some(0));
        assert_eq!(cx.variant(0x8001_1000, &[2]), None);
        cx.store32(0x0001_1000, 3);
        assert_eq!(cx.budget, 0);
        assert_eq!(which(&mut cx), None);
        cx.store32(0x0001_1000, 1);
        assert_eq!(which(&mut cx), Some(0));
        // By DMA: an ordering table's clear, down from word 5.
        cx.store32(0x1F80_10F0, 8 << 24);
        cx.store32(0x1F80_10E0, 0x1_0014);
        cx.store32(0x1F80_10E4, 2);
        assert_eq!(which(&mut cx), Some(0));
        cx.store32(0x1F80_10E8, 0x1100_0002);
        assert!(cx.m.code.hit);
        assert_eq!(cx.budget, 0);
        assert_eq!(which(&mut cx), None);
        // And by one that a read lets go on: a macroblock from the MDEC, once
        // it is decoded.
        cx.store32(0x8001_0010, 1);
        cx.store32(0x8001_0000, 7);
        cx.store32(0x1F80_1824, 1 << 29);
        cx.store32(0x1F80_1820, 1 << 29 | 1);
        cx.store32(0x1F80_1820, 0xFE00_0400);
        cx.store32(0x1F80_10F0, 8 << 4);
        cx.store32(0x1F80_1090, 0x1_0000);
        cx.store32(0x1F80_1094, 1 << 16 | 8);
        cx.store32(0x1F80_1098, 0x0100_0200);
        assert_eq!(which(&mut cx), Some(0));
        cx.m.clock += 10_000;
        cx.load32(0x1F80_1070);
        assert!(!cx.m.replan);
        assert_eq!(cx.budget, 0);
        assert_eq!(which(&mut cx), None);
    }
}
