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
use hoist_interp::Bus;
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

/// The BIOS and the cartridge are compiled in segments of 1 << `SEGMENT` bytes.
pub const SEGMENT: u32 = 10;
/// Words of bits with one per halfword of a segment.
pub const KNOWN_WORDS: usize = 1 << (SEGMENT - 1) >> 6;
/// Which instructions of a segment are compiled: its key and bits ([`known_at`]).
pub type Known = (u32, [u64; KNOWN_WORDS]);

/// The key of the [`Known`] for the instruction at `pc`, and its bit.
pub fn known_at(pc: u32) -> (u32, usize) {
    let bit = (pc & ((1 << SEGMENT) - 1)) >> 1;
    (pc >> SEGMENT << 1 | pc & isa::THUMB, bit as usize)
}

/// A compiled program: its entry, its instructions outside RAM, by key, and
/// the RAM code it was compiled from.
#[derive(Clone, Copy)]
pub struct Program {
    pub run: RunFn,
    pub known: &'static [Known],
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
    /// The pages that have any.
    compiled: Box<[bool; PAGES]>,
    /// The count of its page each variant was last found good at (0: never).
    checked: Vec<u32>,
}

impl Default for CodeWatch {
    fn default() -> Self {
        CodeWatch {
            bits: Box::new([0; PAGES * PAGE as usize / 128]),
            generation: Box::new([1; PAGES]),
            variants: &[],
            compiled: Box::new([false; PAGES]),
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
            self.compiled[offset(v.page) >> PAGE_BITS] = true;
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
    /// Fetch `n` instructions, the first at `at`, at the start of a block: all
    /// but the last only use registers. Returns whether the clock let all of
    /// them have their turn; if not, the dispatcher runs those that had.
    #[inline(never)]
    pub fn cx_run(&mut self, at: u32, n: u32) -> bool {
        self.fetch(at);
        for i in 1..n {
            if self.clock >= self.budget {
                self.replay = i;
                return false;
            }
            self.fetch(at + i * width(at));
        }
        true
    }
    #[inline(never)]
    pub fn cx_run_near(&mut self, at: u32, n: u32) -> bool {
        self.fetch_near(at);
        for i in 1..n {
            if self.clock >= self.budget {
                self.replay = i;
                return false;
            }
            self.fetch_near(at + i * width(at));
        }
        true
    }
    /// The same after instructions that may have used up the budget.
    #[inline(never)]
    pub fn cx_run_on(&mut self, at: u32, n: u32) -> bool {
        self.clock < self.budget && self.cx_run(at, n)
    }
    #[inline(never)]
    pub fn cx_run_on_near(&mut self, at: u32, n: u32) -> bool {
        self.clock < self.budget && self.cx_run_near(at, n)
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
    /// All of what `ldrb`, `ldrh` and `ldr` do with the bus: the load, what the
    /// CPU makes of an address that isn't aligned, and the cycle after.
    #[inline(never)]
    pub fn cx_ldrb(&mut self, addr: u32) -> u32 {
        let v = self.load(addr, Size::Byte, false);
        self.idle(1);
        v
    }
    #[inline(never)]
    pub fn cx_ldrh(&mut self, addr: u32) -> u32 {
        let v = self.load(addr, Size::Half, false);
        self.idle(1);
        v.rotate_right((addr & 1) * 8)
    }
    #[inline(never)]
    pub fn cx_ldr(&mut self, addr: u32) -> u32 {
        let v = self.load(addr, Size::Word, false);
        self.idle(1);
        v.rotate_right((addr & 3) * 8)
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
            self.variant = Some(id);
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
        self.variant = Some(found);
        Some(found)
    }

    /// The two halfwords at `pc` in the variant that was running there, if
    /// RAM may not hold them any more.
    fn overwritten(&self, pc: u32) -> Option<u32> {
        let id = self.variant.filter(|_| cpu::is_ram(pc))? as usize;
        if self.code.checked[id] == self.code.generation[offset(pc) >> PAGE_BITS] {
            return None;
        }
        let v = &self.code.variants[id];
        let half = |at: u32| match at {
            0..128 => {
                let same = |&&(i, _): &&(u8, u16)| i as u32 == at;
                v.halves.iter().find(same).map_or(0, |h| h.1)
            }
            _ => v.next.unwrap_or(0),
        } as u32;
        let at = (pc & (PAGE - 1)) >> 1;
        Some(half(at) | half(at + 1) << 16)
    }
}

/// The size of the instruction at `pc`.
fn width(pc: u32) -> u32 {
    if pc & isa::THUMB != 0 { 2 } else { 4 }
}

/// What instructions that only use registers run on: their fetches were made
/// before.
struct NoBus;

impl Bus for NoBus {
    fn read8(&mut self, _addr: u32) -> u8 {
        unreachable!("they only use registers")
    }
    fn write8(&mut self, _addr: u32, _value: u8) {
        unreachable!("they only use registers")
    }
    fn call(&mut self, _func: u16, _args: &[u32]) -> u32 {
        0
    }
}

/// How many of the latest interrupts' return addresses are remembered.
const INTERRUPTED: usize = 8;

/// CPU state for compiled code, and the dispatcher that drives it.
pub struct Compiled {
    pub regs: [u32; SLOTS],
    pub pc: u32,
    program: Program,
    /// Where the latest interrupts came, the last at `interrupts` - 1.
    interrupted: [u32; INTERRUPTED],
    interrupts: usize,
    /// Where the CPU gets without a jump: after the last instruction the
    /// interpreter ran, or where the budget ran out.
    expected: u32,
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
            interrupted: [u32::MAX; INTERRUPTED],
            interrupts: 0,
            expected: u32::MAX,
        }
    }

    /// The same program, started again from the CPU's state after a reset.
    pub fn restart(self, gba: &mut Gba) -> Self {
        Self::new(self.program, gba)
    }

    /// Whether the instruction at `pc` is compiled, outside RAM.
    fn known(&self, pc: u32) -> bool {
        let (key, bit) = known_at(pc);
        let known = self.program.known;
        known
            .binary_search_by_key(&key, |k| k.0)
            .is_ok_and(|i| known[i].1[bit / 64] >> (bit % 64) & 1 != 0)
    }

    /// Whether the instruction at `pc` may be compiled: in RAM, only what it
    /// holds can tell.
    fn may_be_compiled(&self, m: &Machine, pc: u32) -> bool {
        if cpu::is_ram(pc) {
            m.code.compiled[offset(pc) >> PAGE_BITS]
        } else {
            self.known(pc)
        }
    }

    /// Run the instruction at `pc`, where no block starts, through the
    /// interpreter, and those after it until one may be compiled. `inside` is
    /// whether a block has the first all the same: then it is only missed if
    /// something jumped there, for the next build to start a block at. (In RAM
    /// a build can't tell those from the ones that just ran.)
    fn interpret(&mut self, gba: &mut Gba, inside: bool) {
        let mut missed = !inside
            || !cpu::is_ram(self.pc)
                && self.pc != self.expected
                && !self.interrupted.contains(&self.pc);
        self.to_interpreter(gba);
        gba.pc = self.pc;
        loop {
            self.expected = gba.pc + width(gba.pc);
            gba.step(missed);
            let m = &gba.machine;
            if m.clock >= m.budget || self.may_be_compiled(m, gba.pc) {
                break;
            }
            missed = true;
        }
        self.regs[..isa::COUNT].copy_from_slice(gba.regs.values());
        self.pc = gba.pc;
    }

    fn to_interpreter(&self, gba: &mut Gba) {
        for (i, &v) in self.regs[..isa::COUNT].iter().enumerate() {
            gba.regs.set(Reg(i as u16), v);
        }
    }

    /// Do what `n` instructions from `pc` do, whose fetches a block made. A
    /// DMA among those may have written over them since.
    fn replay(&mut self, gba: &mut Gba, n: u32) {
        self.to_interpreter(gba);
        for _ in 0..n {
            let was = gba.machine.overwritten(self.pc);
            self.pc = gba.apply(self.pc, was, &mut NoBus);
        }
        self.regs[..isa::COUNT].copy_from_slice(gba.regs.values());
    }

    /// Run until the picture is done; code that was not compiled runs
    /// through the interpreter (which notes it in `gba.misses`).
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
                    self.interrupted[self.interrupts % INTERRUPTED] = self.pc;
                    self.interrupts = self.interrupts.wrapping_add(1);
                    self.pc = pc;
                }
                m.set_budget();
            }
            m.variant = None;
            let before = m.clock;
            let entry = self.pc;
            self.pc = (self.program.run)(m, &mut self.regs, entry);
            let n = std::mem::take(&mut m.replay);
            if n > 0 {
                self.replay(gba, n);
            } else if self.pc == entry && m.clock == before {
                let inside = m.variant.is_some() || self.known(entry);
                self.interpret(gba, inside);
            }
            if gba.machine.clock >= gba.machine.budget {
                // It stopped here, which may be anywhere in a block.
                self.expected = self.pc;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cart::Cartridge;
    use crate::machine::BIOS_SIZE;

    /// Two versions of a page: `movs r0, #1; bx lr` and `movs r0, #2; bx lr`,
    /// and one whose last instruction ends on the next page.
    static VARIANTS: [Variant; 3] = [
        Variant {
            page: 0x0300_0100,
            halves: &[(0, 0x2001), (1, 0x4770)],
            next: None,
            starts: &[1, 3],
        },
        Variant {
            page: 0x0300_0100,
            halves: &[(0, 0x2002), (1, 0x4770)],
            next: None,
            starts: &[1, 3],
        },
        Variant {
            page: 0x0300_0200,
            halves: &[(127, 0xF000)],
            next: Some(0xF800),
            starts: &[255],
        },
    ];

    #[test]
    fn ram_code_runs_only_as_it_was_compiled() {
        let bios = vec![0; BIOS_SIZE];
        let mut m = Machine::new(&bios, Cartridge::new(&[0; 0x200]));
        m.code.set_variants(&VARIANTS);
        let write = |m: &mut Machine, addr, v| m.store(addr, Size::Half, v, false);
        let find = |m: &mut Machine| m.cx_variant(0x0300_0101, &[0, 1]);

        assert_eq!(find(&mut m), None);
        write(&mut m, 0x0300_0100, 0x2002);
        write(&mut m, 0x0300_0102, 0x4770);
        assert_eq!(find(&mut m), Some(1));
        // Beside the code, a write changes nothing. Over it, the budget ends.
        m.budget = u64::MAX;
        write(&mut m, 0x0300_0104, 0x1234);
        assert_eq!((find(&mut m), m.budget), (Some(1), u64::MAX));
        // The smaller RAM repeats.
        write(&mut m, 0x03FF_8100, 0x2001);
        assert!(m.budget <= m.clock);
        assert_eq!(find(&mut m), Some(0));
        // Only where an instruction starts.
        assert_eq!(m.cx_variant(0x0300_0105, &[0, 1]), None);

        write(&mut m, 0x0300_02FE, 0xF000);
        write(&mut m, 0x0300_0300, 0xF800);
        assert_eq!(m.cx_variant(0x0300_02FF, &[2]), Some(2));
        write(&mut m, 0x0300_0300, 0xF801);
        assert_eq!(m.cx_variant(0x0300_02FF, &[2]), None);
    }

    /// A DMA can write over a block while its instructions are fetched. Those
    /// that had their turn were read before it.
    #[test]
    fn a_block_overwritten_in_its_fetches_runs_as_it_was() {
        static BLOCK: [Variant; 1] = [Variant {
            page: 0x0300_0100,
            halves: &[(0, 0x2001), (1, 0x2102), (2, 0x2203), (3, 0x2304)],
            next: None,
            starts: &[1],
        }];
        let bios = vec![0; BIOS_SIZE];
        let mut gba = Gba::new(Machine::new(&bios, Cartridge::new(&[0; 0x200])));
        let none = Program {
            run: |_, _, pc| pc,
            known: &[],
            variants: &BLOCK,
        };
        let mut c = Compiled::new(none, &mut gba);
        c.pc = 0x0300_0101;
        let m = &mut gba.machine;
        for &(i, h) in BLOCK[0].halves {
            m.store(0x0300_0100 + i as u32 * 2, Size::Half, h as u32, false);
        }
        // Loads, which a block's instructions never are, go over it.
        for i in 0..4 {
            m.store(0x0200_0000 + i * 2, Size::Half, 0x6800, false);
        }
        m.store(0x0400_00B0, Size::Word, 0x0200_0000, false);
        m.store(0x0400_00B4, Size::Word, 0x0300_0100, false);
        assert_eq!(m.cx_variant(c.pc, &[0]), Some(0));
        m.store(0x0400_00B8, Size::Word, 0x8400_0002, false);
        m.budget = u64::MAX;
        assert!(!m.cx_run_near(c.pc, 4));
        assert_eq!(m.peek16(0x0300_0100), 0x6800);
        let n = std::mem::take(&mut m.replay);
        c.replay(&mut gba, n);
        assert_eq!(
            c.regs[..4],
            [1, 2, 3, 4].map(|v| if v <= n { v } else { 0 })
        );
        assert_eq!(c.pc, 0x0300_0101 + 2 * n);
    }

    #[test]
    fn known_instructions_have_a_bit_each() {
        assert_eq!(known_at(0x0800_0000), (0x0800_0000 >> 9, 0));
        assert_eq!(known_at(0x0800_0405), (0x0800_0400 >> 9 | 1, 2));
        assert!(known_at(0xFFFF_FFFF).1 < KNOWN_WORDS * 64);
    }
}
