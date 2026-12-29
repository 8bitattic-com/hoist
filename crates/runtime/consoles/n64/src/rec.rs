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
    // The segment's top two bits, and those of a physical address past RDRAM.
    const OUTSIDE: u32 = 3 << 30 | 0x1FFF_FFFF & !(RDRAM_SIZE as u32 - 1);
    (addr & OUTSIDE == 2 << 30).then_some(addr as usize % RDRAM_SIZE)
}

/// RDRAM's `N` bytes that have offset `p` among them.
#[inline(always)]
fn chunk<const N: usize>(rdram: &mut [u8; RDRAM_SIZE], p: usize) -> &mut [u8; N] {
    &mut rdram.as_chunks_mut().0[p / N % (RDRAM_SIZE / N)]
}

impl Ctx<'_> {
    /// Go back to the dispatcher at the end of the block if the hardware may
    /// need a look, or compiled code was written.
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
            Some(p) => u16::from_be_bytes(*chunk(&mut self.m.rdram, p)) as u32,
            None => self.slow_load(addr, Size::Half),
        }
    }

    #[inline]
    pub fn load32(&mut self, addr: u32) -> u32 {
        match direct(addr) {
            Some(p) => u32::from_be_bytes(*chunk(&mut self.m.rdram, p)),
            None => self.slow_load(addr, Size::Word),
        }
    }

    #[inline]
    pub fn load64(&mut self, addr: u32) -> u64 {
        if let Some(p) = direct(addr) {
            return u64::from_be_bytes(*chunk(&mut self.m.rdram, p));
        }
        let a = addr & !7;
        (self.load32(a) as u64) << 32 | self.load32(a.wrapping_add(4)) as u64
    }

    /// Store `v`, whose low bytes are `bytes`.
    #[inline]
    fn store<const N: usize>(&mut self, addr: u32, size: Size, v: u32, bytes: [u8; N]) {
        match direct(addr) {
            Some(p) => {
                *chunk(&mut self.m.rdram, p) = bytes;
                self.m.code.written(p as u32);
                if self.m.code.hit {
                    self.budget = 0;
                }
            }
            None => self.slow_store(addr, size, v),
        }
    }

    pub fn store8(&mut self, addr: u32, v: u32) {
        self.store(addr, Size::Byte, v, [v as u8])
    }
    pub fn store16(&mut self, addr: u32, v: u32) {
        self.store(addr, Size::Half, v, (v as u16).to_be_bytes())
    }
    pub fn store32(&mut self, addr: u32, v: u32) {
        self.store(addr, Size::Word, v, v.to_be_bytes())
    }
    pub fn store64(&mut self, addr: u32, v: u64) {
        let a = addr & !7;
        self.store32(a, (v >> 32) as u32);
        self.store32(a.wrapping_add(4), v as u32);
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
    fn interpret_one(&mut self, n64: &mut N64, due: u64) -> Result<(), CpuError> {
        for (i, &v) in self.regs[..isa::COUNT].iter().enumerate() {
            n64.regs.set64(Reg(i as u16), v);
        }
        n64.pc = self.pc;
        n64.set_budget(due);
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
        let mut due = 0;
        loop {
            let m = &mut n64.machine;
            // Compiled code can come back sooner than that, as after a store
            // to code. The hardware isn't looked at then: how far the RSP runs
            // at a time shows in what it reads, so it must be when the
            // interpreter does.
            if m.clock >= due || m.replan {
                let Some(next) = N64::hardware(m, self.pc) else {
                    return Ok(());
                };
                (due, self.pc) = next;
            }
            m.code.hit = false;
            let entry = self.pc;
            // An idle loop: nothing changes until the hardware's next event.
            let words = match direct(entry).filter(|&p| p + 8 <= RDRAM_SIZE) {
                Some(p) => u64::from_be_bytes(m.rdram[p..p + 8].try_into().expect("8 bytes")),
                None => m.words(entry),
            };
            if is_idle_loop(entry, words) {
                m.clock = m.clock.max(due);
                continue;
            }
            let before = m.clock;
            let mut cx = Ctx {
                m,
                budget: due,
                variants: &mut self.variants,
            };
            let mut out = (self.program.run)(&mut cx, &mut self.regs, entry);
            if out == entry && n64.machine.clock == before {
                // No page compiled here: perhaps moved code.
                let m = &mut n64.machine;
                let moved = &self.program.moved;
                let Some((block, delta)) = self.found.at(moved, &m.rdram[..], &mut m.code, entry)
                else {
                    self.interpret_one(n64, due)?;
                    continue;
                };
                let mut cx = Ctx {
                    m,
                    budget: due,
                    variants: &mut self.variants,
                };
                self.regs[isa::DELTA.0 as usize] = delta as u64;
                let here = entry.wrapping_sub(delta);
                let o = (moved.run)(&mut cx, &mut self.regs, block, here);
                // Not the CPU's: it holds nothing between blocks.
                self.regs[isa::DELTA.0 as usize] = 0;
                if o == here && n64.machine.clock == before {
                    self.interpret_one(n64, due)?;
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

    fn machine() -> Machine {
        let mut rom = vec![0; 0x1000];
        rom[..4].copy_from_slice(&[0x80, 0x37, 0x12, 0x40]);
        rom[8..12].copy_from_slice(&0x8000_0400u32.to_be_bytes());
        Machine::new(rom.leak()).unwrap()
    }

    /// Compiled code's loads and stores reach the bytes the interpreter's do,
    /// at RDRAM's ends and past them, aligned or not.
    #[test]
    fn loads_and_stores_are_the_interpreters() {
        let (mut m, mut other) = (machine(), machine());
        for (i, b) in m.rdram.iter_mut().enumerate() {
            *b = (i * 7 + i / 256) as u8;
        }
        other.rdram.copy_from_slice(&m.rdram[..]);
        let last = RDRAM_SIZE as u32 - 8;
        for base in [0, last, last + 8, 2 * last + 16, 0x0400_0000] {
            for addr in (0..8).flat_map(|i| [0x8000_0000, 0xA000_0000].map(|k| k + base + i)) {
                let mut cx = Ctx {
                    m: &mut m,
                    budget: 0,
                    variants: &mut Variants::new(&[]),
                };
                let (a, v) = (addr & !7, addr.wrapping_mul(0x9E37_79B1));
                let long = (v as u64) << 32 | !v as u64;
                cx.store8(addr, v);
                cx.store16(addr ^ 2, v);
                cx.store32(addr ^ 4, v);
                other.write(addr, Size::Byte, v);
                other.write(addr ^ 2, Size::Half, v);
                other.write(addr ^ 4, Size::Word, v);
                let word = |m: &mut Machine, a| m.read(a, Size::Word) as u64;
                assert_eq!(cx.load8(addr), other.read(addr, Size::Byte), "{addr:x}");
                assert_eq!(cx.load16(addr), other.read(addr, Size::Half), "{addr:x}");
                assert_eq!(cx.load32(addr) as u64, word(&mut other, addr), "{addr:x}");
                let both = word(&mut other, a) << 32 | word(&mut other, a + 4);
                assert_eq!(cx.load64(addr), both, "{addr:x}");
                cx.store64(addr, long);
                other.write(a, Size::Word, v);
                other.write(a + 4, Size::Word, !v);
                assert_eq!(
                    cx.load64(addr),
                    word(&mut other, a) << 32 | word(&mut other, a + 4)
                );
            }
        }
        assert!(m.rdram == other.rdram && m.sp.dmem == other.sp.dmem);
        // The other segments go through the TLB.
        for segment in 0..8 {
            let at = direct(segment << 29 | 0x1234);
            assert_eq!(at, matches!(segment, 4 | 5).then_some(0x1234));
        }
    }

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
        let mut m = machine();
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
