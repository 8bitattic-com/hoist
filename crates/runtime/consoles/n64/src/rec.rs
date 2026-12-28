//! Runtime for compiled Nintendo 64 code.
//!
//! The code generator turns every instruction a build found into Rust
//! region functions of the shape `fn(&mut Ctx, &mut [u64; SLOTS], pc) -> pc`.
//! Games run their code from RDRAM, where they copy it from the cart, so
//! it is compiled from the bytes a build saw there, page by page: a page's
//! code is a [`Variant`], and a page can have several (overlays loaded to
//! the same place). Before a variant runs, the dispatcher checks that
//! RDRAM holds its words, and trusts the check until something writes one
//! of them ([`CodeWatch`]).
//!
//! Timing is the interpreter's: both count cycles into [`Machine::clock`]
//! and catch the hardware up lazily. Compiled code returns to the
//! dispatcher ([`Compiled::run_frame`]) when the budget ([`Machine::due`])
//! runs out, or when an interrupt may be due sooner: an I/O access
//! ([`Machine::replan`]), a write to coprocessor 0, `ERET`, an exception,
//! or a store to compiled code.
//!
//! [`CodeWatch`]: hoist_core::ram_code::CodeWatch

use crate::code::mapped;
use crate::cpu::{CpuError, N64, is_idle_loop};
use crate::machine::{Machine, RDRAM_SIZE};
use crate::moved::{Found, MovedCode};
use crate::rsp_rec::RspProgram;
pub use hoist_core::ram_code::Variant;
use hoist_core::ram_code::{PAGE, PAGE_BITS, Variants};
use hoist_interp::Bus;
use hoist_ir::{Reg, Size};
use hoist_isa_vr4300 as isa;

/// Length of the register array compiled code is passed.
pub const SLOTS: usize = 36;

/// Low bit of a returned `pc`: the instruction there is illegal.
pub const ILLEGAL: u32 = 1;

pub type RunFn = fn(&mut Ctx, &mut [u64; SLOTS], u32) -> u32;

/// A compiled program: its entry, and the RDRAM code it was compiled
/// from, and the RSP's microcode.
#[derive(Clone, Copy)]
pub struct Program {
    pub run: RunFn,
    pub variants: &'static [Variant],
    pub rsp: RspProgram,
    /// Code compiled to run wherever it moves to.
    pub moved: MovedCode,
}

/// State shared between compiled code and the dispatcher.
pub struct Ctx<'a> {
    pub m: &'a mut Machine,
    /// Compiled code returns to the dispatcher once `m.clock >= budget`.
    pub budget: u64,
    variants: &'a mut Variants,
}

/// The RDRAM offset of `addr` when it is unmapped RDRAM (KSEG0 or KSEG1).
#[inline(always)]
fn direct(addr: u32) -> Option<usize> {
    let p = (addr & 0x1FFF_FFFF) as usize;
    (addr >> 30 == 2 && p < RDRAM_SIZE).then_some(p)
}

impl Ctx<'_> {
    #[inline(always)]
    pub fn after_io(&mut self) {
        if self.m.replan || self.m.code.hit {
            self.budget = 0;
        }
    }

    #[inline(never)]
    fn slow_load(&mut self, addr: u32, size: Size) -> u32 {
        let v = self.m.read(addr, size);
        self.after_io();
        v
    }

    #[inline(never)]
    fn slow_store(&mut self, addr: u32, size: Size, v: u32) {
        self.m.write(addr, size, v);
        self.after_io();
    }

    #[inline]
    pub fn load8(&mut self, addr: u32) -> u32 {
        match direct(addr) {
            Some(p) => self.m.rdram[p] as u32,
            None => self.slow_load(addr, Size::Byte),
        }
    }

    #[inline]
    pub fn load16(&mut self, addr: u32) -> u32 {
        match direct(addr) {
            Some(p) if p + 1 < RDRAM_SIZE => {
                let p = p & !1;
                u16::from_be_bytes([self.m.rdram[p], self.m.rdram[p + 1]]) as u32
            }
            _ => self.slow_load(addr, Size::Half),
        }
    }

    #[inline]
    pub fn load32(&mut self, addr: u32) -> u32 {
        match direct(addr) {
            Some(p) => {
                let p = p & !3;
                let r = &self.m.rdram;
                u32::from_be_bytes([r[p], r[p + 1], r[p + 2], r[p + 3]])
            }
            None => self.slow_load(addr, Size::Word),
        }
    }

    #[inline]
    pub fn load64(&mut self, addr: u32) -> u64 {
        let a = addr & !7;
        (self.load32(a) as u64) << 32 | self.load32(a.wrapping_add(4)) as u64
    }

    #[inline]
    fn store(&mut self, addr: u32, size: Size, v: u32) {
        match direct(addr) {
            Some(p) => {
                let n = size.bytes() as usize;
                let p = p & !(n - 1);
                for i in 0..n {
                    self.m.rdram[p + i] = (v >> (8 * (n - 1 - i))) as u8;
                }
                self.m.code.written(p as u32);
                if self.m.code.hit {
                    self.budget = 0;
                }
            }
            None => self.slow_store(addr, size, v),
        }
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
    pub fn store64(&mut self, addr: u32, v: u64) {
        let a = addr & !7;
        self.store(a, Size::Word, (v >> 32) as u32);
        self.store(a.wrapping_add(4), Size::Word, v as u32);
    }

    /// A coprocessor's function ([`hoist_ir::Op::Call`]).
    #[inline(never)]
    pub fn call(&mut self, func: u16, args: &[u32]) -> u32 {
        let v = self.m.call(func, args);
        self.after_io();
        v
    }

    /// Which of the variants `ids`, compiled for the page `pc` is in, has
    /// code at `pc` and is what RDRAM holds now.
    #[inline(never)]
    pub fn variant(&mut self, pc: u32, ids: &[u16]) -> Option<u16> {
        let phys = match direct(pc) {
            Some(p) => p as u32,
            None => self.m.phys(pc)?,
        };
        let page = phys >> PAGE_BITS;
        let base = phys & !(PAGE - 1);
        let m = &mut *self.m;
        let now = (page, *m.code.generation.get(page as usize)?);
        let rdram = &m.rdram;
        let word = |i: u16| {
            let a = (base as usize + i as usize * 4) % RDRAM_SIZE;
            u32::from_be_bytes([rdram[a], rdram[a + 1], rdram[a + 2], rdram[a + 3]])
        };
        let (found, checked) = self.variants.find(pc, ids, now, word)?;
        if checked && mapped(pc) {
            // Where it is wasn't known when the program started.
            for &(i, _) in self.variants.list()[found as usize].words {
                m.code.watch(base + i as u32 * 4);
            }
        }
        Some(found)
    }
}

/// CPU state for compiled code, and the dispatcher that drives it.
pub struct Compiled {
    pub regs: [u64; SLOTS],
    pub pc: u32,
    program: Program,
    variants: Variants,
    /// Moved code found in RDRAM.
    found: Found,
}

impl Compiled {
    /// Start from the interpreter's state, watching the program's RDRAM code.
    pub fn new(program: Program, n64: &mut N64) -> Self {
        let mut regs = [0u64; SLOTS];
        for (i, r) in regs.iter_mut().enumerate().take(isa::COUNT) {
            *r = n64.regs.get64(Reg(i as u16));
        }
        for v in program.variants {
            let Some(base) = direct(v.page) else { continue };
            for &(i, _) in v.words {
                n64.machine.code.watch(base as u32 + i as u32 * 4);
            }
        }
        n64.machine.rsp.set_program(program.rsp);
        Compiled {
            regs,
            pc: n64.pc,
            program,
            variants: Variants::new(program.variants),
            found: Found::new(&program.moved),
        }
    }

    /// The same program, started again from the CPU's state after a reset.
    pub fn restart(self, n64: &mut N64) -> Self {
        Self::new(self.program, n64)
    }

    /// Run the instruction at `pc` through the interpreter.
    fn interpret_one(&mut self, n64: &mut N64, budget: u64) -> Result<(), CpuError> {
        for (i, &v) in self.regs[..isa::COUNT].iter().enumerate() {
            n64.regs.set64(Reg(i as u16), v);
        }
        n64.pc = self.pc;
        n64.set_budget(budget);
        let r = n64.step();
        for (i, r) in self.regs.iter_mut().enumerate().take(isa::COUNT) {
            *r = n64.regs.get64(Reg(i as u16));
        }
        self.pc = n64.pc;
        r
    }

    /// Run until the frame is done; code that was not compiled runs
    /// through the interpreter (which notes it in `n64.trace`).
    pub fn run_frame(&mut self, n64: &mut N64) -> Result<(), CpuError> {
        n64.machine.frame_done = false;
        let mut budget = 0;
        loop {
            let m = &mut n64.machine;
            if m.clock >= budget || m.replan || m.code.hit {
                m.replan = false;
                m.code.hit = false;
                m.sync();
                if m.frame_done {
                    return Ok(());
                }
                if let Some(pc) = N64::interrupt(m, self.pc) {
                    self.pc = pc;
                }
                budget = m.due();
            }
            let entry = self.pc;
            // An idle loop: nothing changes until the hardware's next event.
            let words = match direct(entry).filter(|&p| p + 8 <= RDRAM_SIZE) {
                Some(p) => u64::from_be_bytes(m.rdram[p..p + 8].try_into().expect("8 bytes")),
                None => m.words(entry),
            };
            if is_idle_loop(entry, words) {
                m.clock = m.clock.max(budget);
                continue;
            }
            let before = m.clock;
            let mut cx = Ctx {
                m,
                budget,
                variants: &mut self.variants,
            };
            let mut out = (self.program.run)(&mut cx, &mut self.regs, entry);
            budget = cx.budget;
            if out == entry && n64.machine.clock == before {
                // No page compiled here: perhaps moved code.
                let m = &mut n64.machine;
                let moved = &self.program.moved;
                let Some((block, delta)) = self.found.at(moved, &m.rdram, &mut m.code, entry)
                else {
                    self.interpret_one(n64, budget)?;
                    continue;
                };
                let mut cx = Ctx {
                    m,
                    budget,
                    variants: &mut self.variants,
                };
                self.regs[isa::DELTA.0 as usize] = delta as u64;
                let here = entry.wrapping_sub(delta);
                let o = (moved.run)(&mut cx, &mut self.regs, block, here);
                // Not the CPU's: it holds nothing between blocks.
                self.regs[isa::DELTA.0 as usize] = 0;
                budget = cx.budget;
                if o == here && n64.machine.clock == before {
                    self.interpret_one(n64, budget)?;
                    continue;
                }
                out = o.wrapping_add(delta);
            }
            if out & ILLEGAL != 0 {
                let pc = out & !3;
                let word = u32::from_be_bytes([0, 1, 2, 3].map(|i| n64.machine.peek(pc + i)));
                return Err(CpuError::Illegal { pc, word });
            }
            self.pc = out;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Point the page at `virt` (even) at the RDRAM page at `phys`.
    fn map(m: &mut Machine, virt: u32, phys: u32) {
        use isa::cop0 as reg;
        for (r, v) in [
            (reg::INDEX, 0),
            (reg::PAGE_MASK, 0),
            (reg::ENTRY_HI, virt),
            (reg::ENTRY_LO0, phys >> 6 | 3),
            (reg::ENTRY_LO1, 1),
        ] {
            m.cop0.write(r, v as u64, 0);
        }
        m.cop0.tlb_command(isa::tlb::WRITE_INDEXED, 0);
    }

    /// GoldenEye loads its code a page at a time to wherever there is room.
    #[test]
    fn compiled_code_runs_where_the_tlb_maps_it() {
        const CODE: u32 = 0x2408_0001;
        const PC: u32 = 0x7F00_2004;
        static VARIANTS: [Variant; 1] = [Variant {
            page: 0x7F00_2000,
            words: &[(1, CODE)],
        }];
        let mut rom = vec![0; 0x1000];
        rom[..4].copy_from_slice(&[0x80, 0x37, 0x12, 0x40]);
        rom[8..12].copy_from_slice(&0x8000_0400u32.to_be_bytes());
        let mut m = Machine::new(rom.leak()).unwrap();
        let mut cx = Ctx {
            m: &mut m,
            budget: 0,
            variants: &mut Variants::new(&VARIANTS),
        };
        cx.store32(0x8001_0004, CODE);
        assert_eq!(cx.variant(PC, &[0]), None, "not mapped");
        map(cx.m, 0x7F00_2000, 0x1_0000);
        assert_eq!(cx.variant(PC, &[0]), Some(0));
        // Other code at the same address, in a page written as often.
        map(cx.m, 0x7F00_2000, 0x2_0000);
        assert_eq!(cx.variant(PC, &[0]), None);
        cx.store32(0x8002_0004, CODE);
        assert_eq!(cx.variant(PC, &[0]), Some(0));
        // A store to it goes back to the dispatcher, and it is checked again.
        cx.budget = 1;
        cx.store32(0x8002_0004, 0);
        assert_eq!(cx.budget, 0);
        assert_eq!(cx.variant(PC, &[0]), None);
        // Mapped, but not to RDRAM.
        map(cx.m, 0x7F00_2000, 0x1000_0000);
        assert_eq!(cx.variant(PC, &[0]), None);
    }
}
