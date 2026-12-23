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
//! [`CodeWatch`]: crate::code::CodeWatch

use crate::code::{PAGE_BITS, mapped};
use crate::cpu::{CpuError, N64, is_idle_loop};
use crate::machine::{Machine, RDRAM_SIZE};
use crate::moved::{Found, MovedCode};
use crate::rsp_rec::RspProgram;
use hoist_interp::Bus;
use hoist_ir::{Reg, Size};
use hoist_isa_vr4300 as isa;

/// Length of the register array compiled code is passed.
pub const SLOTS: usize = 36;

/// Low bit of a returned `pc`: the instruction there is illegal.
pub const ILLEGAL: u32 = 1;

pub type RunFn = fn(&mut Ctx, &mut [u64; SLOTS], u32) -> u32;

/// One page's code as a build compiled it: the page's address (as the CPU
/// runs it, or [`crate::code::IMEM_BASE`]), and every word of its
/// instructions, by index in the page (1024 is the next RDRAM page's first
/// word, a delay slot; IMEM's wraps to 0, and a page the TLB maps has none).
pub struct Variant {
    pub page: u32,
    pub words: &'static [(u16, u32)],
}

/// Which words of a page a variant has, a bit each (1025: the next
/// page's first word too).
pub type Words = [u64; 17];

/// Each variant's [`Words`].
pub fn word_sets(variants: &[Variant]) -> Vec<Words> {
    variants
        .iter()
        .map(|v| {
            let mut set = [0u64; 17];
            for &(i, _) in v.words {
                set[i as usize >> 6 & 15 | (i as usize >> 10) << 4] |= 1 << (i & 63);
            }
            set
        })
        .collect()
}

/// Whether `set` has word `index`.
#[inline(always)]
pub fn has_word(set: &Words, index: u16) -> bool {
    let i = index as usize;
    set[(i >> 6) & 15 | (i >> 10) << 4] >> (i & 63) & 1 != 0
}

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
    variants: &'static [Variant],
    /// Each variant's words.
    words: &'a [Words],
    /// The physical page each variant was last found good in, and the
    /// page's generation then (0: never).
    checked: &'a mut [(u32, u32)],
}

/// The RDRAM offset of `addr` when it is unmapped RDRAM (KSEG0 or KSEG1).
#[inline(always)]
fn direct(addr: u32) -> Option<usize> {
    let p = (addr & 0x1FFF_FFFF) as usize;
    (addr >> 30 == 2 && p < RDRAM_SIZE).then_some(p)
}

impl Ctx<'_> {
    #[inline(always)]
    fn after_io(&mut self) {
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
        let good = (page, *self.m.code.generation.get(page as usize)?);
        let index = ((pc >> 2) & ((1 << (PAGE_BITS - 2)) - 1)) as u16;
        let variants = self.variants;
        let words = self.words;
        let has = |id: u16| has_word(&words[id as usize], index);
        if let Some(&id) = ids
            .iter()
            .find(|&&id| self.checked[id as usize] == good && has(id))
        {
            return Some(id);
        }
        let base = phys & !((1 << PAGE_BITS) - 1);
        let rdram = &self.m.rdram;
        let word = |a: u32| {
            let a = (a as usize) % RDRAM_SIZE;
            u32::from_be_bytes([rdram[a], rdram[a + 1], rdram[a + 2], rdram[a + 3]])
        };
        let found = ids.iter().copied().filter(|&id| has(id)).find(|&id| {
            variants[id as usize]
                .words
                .iter()
                .all(|&(i, w)| word(base + i as u32 * 4) == w)
        })?;
        if mapped(pc) {
            // Where it is wasn't known when the program started.
            for &(i, _) in variants[found as usize].words {
                self.m.code.watch(base + i as u32 * 4);
            }
        }
        self.checked[found as usize] = good;
        Some(found)
    }
}

/// CPU state for compiled code, and the dispatcher that drives it.
pub struct Compiled {
    pub regs: [u64; SLOTS],
    pub pc: u32,
    program: Program,
    words: Vec<Words>,
    checked: Vec<(u32, u32)>,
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
            words: word_sets(program.variants),
            checked: vec![(0, 0); program.variants.len()],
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
                variants: self.program.variants,
                words: &self.words,
                checked: &mut self.checked,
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
                    variants: self.program.variants,
                    words: &self.words,
                    checked: &mut self.checked,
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
        let words = word_sets(&VARIANTS);
        let mut cx = Ctx {
            m: &mut m,
            budget: 0,
            variants: &VARIANTS,
            words: &words,
            checked: &mut [(0, 0)],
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
