//! Runtime for compiled Game Boy Advance code.
//!
//! The code generator turns every instruction a build found into Rust
//! region functions of the shape `fn(&mut Ctx, &mut [u32; SLOTS], pc) -> pc`.
//! The BIOS's and the cartridge's code is compiled as it is there. Code in
//! RAM, which games copy there or load, is compiled from the bytes a build
//! saw there, a page at a time: a page's code is a [`Variant`], and a page
//! can have several. Before a variant runs, the dispatcher checks that RAM
//! holds its code, and it trusts the check until something writes there
//! ([`CodeWatch`]).
//!
//! Timing is the interpreter's exactly: both use the bus through the same
//! functions of [`Machine`], which keep the clock. Compiled code returns to
//! the dispatcher ([`Compiled::run_frame`]) when the clock reaches
//! [`Machine::budget`].

use crate::cpu::{self, Gba};
use crate::machine::{EWRAM_SIZE, IWRAM_SIZE, Machine};
use hoist_core::pages::PAGE;
use hoist_ir::{Reg, Size};
use hoist_isa_arm7tdmi as isa;

/// Length of the register array compiled code is passed.
pub const SLOTS: usize = 64;

pub type RunFn = fn(&mut Ctx, &mut [u32; SLOTS], u32) -> u32;

/// One page's code as a build compiled it: the page's address, every
/// halfword of its code (one past the end is the next page's), and the
/// instructions compiled from it, as offsets with [`isa::THUMB`], sorted.
pub struct Variant {
    pub page: u32,
    pub halves: &'static [(u8, u16)],
    pub next: Option<u16>,
    pub starts: &'static [u8],
}

/// A compiled program: its entry, and the RAM code it was compiled from.
#[derive(Clone, Copy)]
pub struct Program {
    pub run: RunFn,
    pub variants: &'static [Variant],
}

const PAGE_BITS: u32 = PAGE.trailing_zeros();
const IWRAM_PAGES: usize = IWRAM_SIZE >> PAGE_BITS;
const PAGES: usize = IWRAM_PAGES + (EWRAM_SIZE >> PAGE_BITS);

/// Which halfwords of RAM are compiled code, and how often each page's code
/// has been written: a variant is good while its page's count is the one it
/// was checked at. The smaller RAM comes first.
pub struct CodeWatch {
    bits: Box<[u64; PAGES * PAGE as usize / 128]>,
    generation: Box<[u32; PAGES]>,
    variants: &'static [Variant],
    /// The count of its page each variant was last found good at (0: never).
    checked: Vec<u32>,
}

impl Default for CodeWatch {
    fn default() -> Self {
        CodeWatch {
            bits: Box::new([0; PAGES * PAGE as usize / 128]),
            generation: Box::new([1; PAGES]),
            variants: &[],
            checked: Vec::new(),
        }
    }
}

/// Where the RAM at the CPU's address `addr` is in a [`CodeWatch`].
fn offset(addr: u32) -> usize {
    if addr >> 24 == 3 {
        addr as usize & (IWRAM_SIZE - 1)
    } else {
        IWRAM_SIZE + (addr as usize & (EWRAM_SIZE - 1))
    }
}

impl CodeWatch {
    /// Watch the code `variants` were compiled from.
    fn set_variants(&mut self, variants: &'static [Variant]) {
        self.variants = variants;
        self.checked = vec![0; variants.len()];
        for v in variants {
            for &(i, _) in v.halves {
                self.watch(v.page + i as u32 * 2);
            }
            if v.next.is_some() {
                self.watch(v.page + PAGE);
            }
        }
    }

    /// The halfword at `addr` is compiled code.
    fn watch(&mut self, addr: u32) {
        let h = offset(addr) >> 1;
        self.bits[h >> 6] |= 1 << (h & 63);
    }

    /// `size` bytes at `at` of the smaller RAM are written. Returns whether
    /// that changes code.
    #[inline]
    pub fn wrote_iwram(&mut self, at: usize, size: Size) -> bool {
        self.wrote(at, size)
    }

    #[inline]
    pub fn wrote_ewram(&mut self, at: usize, size: Size) -> bool {
        self.wrote(IWRAM_SIZE + at, size)
    }

    #[inline]
    fn wrote(&mut self, at: usize, size: Size) -> bool {
        let h = at >> 1;
        // A word's two halves are in the same group of bits.
        let (h, mask) = if size == Size::Word {
            (h & !1, 3)
        } else {
            (h, 1)
        };
        if self.bits[h >> 6] >> (h & 63) & mask == 0 {
            return false;
        }
        self.changed(h);
        true
    }

    #[cold]
    fn changed(&mut self, half: usize) {
        let page = half >> (PAGE_BITS - 1);
        self.generation[page] += 1;
        // A page's first halfword can be the end of an instruction on the
        // page before.
        if half as u32 & (PAGE / 2 - 1) == 0 && page > 0 {
            self.generation[page - 1] += 1;
        }
    }
}

/// What compiled code works on. It returns to the dispatcher once
/// `cx.clock` reaches `cx.budget`.
pub type Ctx = Machine;

/// The bus as compiled code uses it. Each is a call, to keep the code small.
impl Machine {
    /// Fetch the instruction at `pc`, in the BIOS or the smaller RAM, where
    /// every access takes a cycle.
    #[inline(never)]
    pub fn cx_fetch_near(&mut self, pc: u32) {
        self.fetch_near(pc);
    }
    #[inline(never)]
    pub fn cx_fetch(&mut self, pc: u32) {
        self.fetch(pc);
    }
    #[inline(never)]
    pub fn cx_idle(&mut self, n: u32) {
        self.idle(n);
    }
    #[inline(never)]
    pub fn cx_load8(&mut self, addr: u32) -> u32 {
        self.load(addr, Size::Byte, false)
    }
    #[inline(never)]
    pub fn cx_load16(&mut self, addr: u32) -> u32 {
        self.load(addr, Size::Half, false)
    }
    #[inline(never)]
    pub fn cx_load32(&mut self, addr: u32) -> u32 {
        self.load(addr, Size::Word, false)
    }
    #[inline(never)]
    pub fn cx_load_next(&mut self, addr: u32) -> u32 {
        self.load(addr, Size::Word, true)
    }
    #[inline(never)]
    pub fn cx_store8(&mut self, addr: u32, v: u32) {
        self.store(addr, Size::Byte, v, false);
    }
    #[inline(never)]
    pub fn cx_store16(&mut self, addr: u32, v: u32) {
        self.store(addr, Size::Half, v, false);
    }
    #[inline(never)]
    pub fn cx_store32(&mut self, addr: u32, v: u32) {
        self.store(addr, Size::Word, v, false);
    }
    #[inline(never)]
    pub fn cx_store_next(&mut self, addr: u32, v: u32) {
        self.store(addr, Size::Word, v, true);
    }

    /// Which of the variants `ids`, compiled for the page `pc` is in, has
    /// code at `pc` and is what RAM holds now.
    #[inline(never)]
    pub fn cx_variant(&mut self, pc: u32, ids: &[u16]) -> Option<u16> {
        let generation = self.code.generation[offset(pc) >> PAGE_BITS];
        let start = (pc & (PAGE - 1)) as u8;
        let variants = self.code.variants;
        let has = |id: u16| variants[id as usize].starts.binary_search(&start).is_ok();
        if let Some(&id) = ids
            .iter()
            .find(|&&id| self.code.checked[id as usize] == generation && has(id))
        {
            return Some(id);
        }
        let base = pc & !(PAGE - 1);
        let found = ids.iter().copied().filter(|&id| has(id)).find(|&id| {
            let v = &variants[id as usize];
            v.halves
                .iter()
                .all(|&(i, h)| self.peek16(base + i as u32 * 2) == h as u32)
                && v.next.is_none_or(|h| self.peek16(base + PAGE) == h as u32)
        })?;
        self.code.checked[found as usize] = generation;
        Some(found)
    }
}

/// CPU state for compiled code, and the dispatcher that drives it.
pub struct Compiled {
    pub regs: [u32; SLOTS],
    pub pc: u32,
    program: Program,
}

impl Compiled {
    /// Start from the interpreter's state, watching the program's RAM code.
    pub fn new(program: Program, gba: &mut Gba) -> Self {
        let mut regs = [0u32; SLOTS];
        regs[..isa::COUNT].copy_from_slice(gba.regs.values());
        gba.machine.code.set_variants(program.variants);
        Compiled {
            regs,
            pc: gba.pc,
            program,
        }
    }

    /// The same program, started again from the CPU's state after a reset.
    pub fn restart(self, gba: &mut Gba) -> Self {
        Self::new(self.program, gba)
    }

    /// Run the instruction at `pc` through the interpreter.
    fn interpret_one(&mut self, gba: &mut Gba) {
        for (i, &v) in self.regs[..isa::COUNT].iter().enumerate() {
            gba.regs.set(Reg(i as u16), v);
        }
        gba.pc = self.pc;
        gba.step();
        self.regs[..isa::COUNT].copy_from_slice(gba.regs.values());
        self.pc = gba.pc;
    }

    /// Run until the picture is done; code that was not compiled runs
    /// through the interpreter (which notes it in `gba.trace`).
    pub fn run_frame(&mut self, gba: &mut Gba) {
        gba.machine.frame_done = false;
        gba.machine.budget = 0;
        loop {
            let m = &mut gba.machine;
            if m.clock >= m.budget {
                m.wait();
                if m.frame_done {
                    return;
                }
                if let Some(pc) = cpu::interrupt(&mut self.regs, m, self.pc) {
                    self.pc = pc;
                }
                m.set_budget();
            }
            let before = m.clock;
            let entry = self.pc;
            let out = (self.program.run)(m, &mut self.regs, entry);
            if out == entry && gba.machine.clock == before {
                self.interpret_one(gba);
            } else {
                self.pc = out;
            }
        }
    }
}
