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
//! A game's module has the code of a few hundred thousand instructions, so
//! what each is made of decides its size. Compiled code therefore counts in
//! [`Machine::over`], which is below 0 while there is budget left, and has
//! only RAM's accesses in it: everything else is a call.
//!
//! [`CodeWatch`]: hoist_core::ram_code::CodeWatch

use crate::cpu::{self, CpuError, Progress, Ps1};
use crate::machine::{Machine, RAM_LOAD, RAM_SIZE, is_ram, is_scratch, load, store};
pub use hoist_core::ram_code::Variant;
use hoist_core::ram_code::{PAGE, PAGE_BITS, Variants};
use hoist_interp::RegFile;
use hoist_ir::Size;
use hoist_isa_r3000 as isa;

/// Length of the register array compiled code is passed.
pub const SLOTS: usize = 44;

/// Low bit of a returned `pc`: the instruction there is illegal.
pub const ILLEGAL: u32 = 1;

pub type RunFn = fn(&mut Ctx, &mut [u32; SLOTS], u32) -> u32;

/// A compiled program: its entry, and the RAM code it was compiled from.
#[derive(Clone, Copy)]
pub struct Program {
    pub run: RunFn,
    pub variants: &'static [Variant],
}

/// What compiled code runs on: the machine itself, whose fields it reaches
/// most are then one step away.
pub type Ctx = Machine;

/// Compiled code's own side of the machine. While it runs, `clock` is where
/// its budget ends, and the time is `over` from there.
impl Machine {
    /// Compiled code is about to run: count from the end of its budget.
    fn enter(&mut self) {
        // A budget this long would only have the dispatcher look sooner.
        let left = self.budget.saturating_sub(self.clock).min(1 << 30);
        self.clock += left;
        self.over = -(left as i32);
    }

    /// Bring `clock` to the time it is.
    fn leave(&mut self) {
        self.clock = self.clock.wrapping_add_signed(self.over.into());
        self.over = 0;
    }

    /// Have compiled code return to the dispatcher.
    #[cold]
    #[inline(never)]
    pub fn stop(&mut self) {
        self.leave();
        self.budget = 0;
    }

    /// Reach hardware, at the time it is.
    fn reach<T>(&mut self, access: impl FnOnce(&mut Machine) -> T) -> T {
        self.leave();
        let v = access(self);
        // Catching the hardware up, for a load too, can have the MDEC's DMA
        // write to RAM.
        if self.replan || self.code.hit {
            self.budget = 0;
        }
        self.enter();
        v
    }

    #[inline(never)]
    fn slow_load(&mut self, addr: u32, size: Size) -> u32 {
        self.reach(|m| m.read(addr, size))
    }

    #[inline(never)]
    fn slow_store(&mut self, addr: u32, size: Size, v: u32) {
        self.reach(|m| m.write(addr, size, v))
    }

    // One for each size: some games keep what they use most in the scratchpad.
    #[inline(never)]
    fn far_load<const BYTES: u32>(&mut self, addr: u32) -> u32 {
        if is_scratch(addr) {
            load(&self.scratch, addr, size_of(BYTES))
        } else {
            self.slow_load(addr, size_of(BYTES))
        }
    }

    #[inline(never)]
    fn far_store<const BYTES: u32>(&mut self, addr: u32, v: u32) {
        if is_scratch(addr) {
            store(&mut self.scratch, addr, size_of(BYTES), v)
        } else {
            self.slow_store(addr, size_of(BYTES), v)
        }
    }

    #[cold]
    #[inline(never)]
    fn stored_to_code(&mut self, addr: u32) {
        self.code.written(addr);
        self.stop();
    }

    #[inline(always)]
    fn load<const BYTES: u32>(&mut self, addr: u32) -> u32 {
        if is_ram(addr) {
            self.over += RAM_LOAD as i32;
            load(&self.ram, addr, size_of(BYTES))
        } else {
            self.far_load::<BYTES>(addr)
        }
    }

    /// Compiled code never runs while the cache takes stores
    /// ([`Compiled::run_frame`]).
    #[inline(always)]
    fn store<const BYTES: u32>(&mut self, addr: u32, v: u32) {
        if is_ram(addr) {
            store(&mut self.ram, addr, size_of(BYTES), v);
            if self.code.watches(addr) {
                self.stored_to_code(addr);
            }
        } else {
            self.far_store::<BYTES>(addr, v)
        }
    }

    #[inline]
    pub fn load8(&mut self, addr: u32) -> u32 {
        self.load::<1>(addr)
    }
    #[inline]
    pub fn load16(&mut self, addr: u32) -> u32 {
        self.load::<2>(addr)
    }
    #[inline]
    pub fn load32(&mut self, addr: u32) -> u32 {
        self.load::<4>(addr)
    }
    #[inline]
    pub fn store8(&mut self, addr: u32, v: u32) {
        self.store::<1>(addr, v)
    }
    #[inline]
    pub fn store16(&mut self, addr: u32, v: u32) {
        self.store::<2>(addr, v)
    }
    #[inline]
    pub fn store32(&mut self, addr: u32, v: u32) {
        self.store::<4>(addr, v)
    }

    #[inline(never)]
    pub fn gte(&mut self, func: u16, a: u32, b: u32) -> u32 {
        self.gte_call(func, &[a, b])
    }

    /// Which of the variants `ids`, compiled for the page `pc` is in, has
    /// code at `pc` and is what RAM holds now.
    #[inline(never)]
    pub fn variant(&mut self, pc: u32, ids: &[u16]) -> Option<u16> {
        let base = pc & (RAM_SIZE as u32 - 1) & !(PAGE - 1);
        let page = base >> PAGE_BITS;
        let now = (page, self.code.generation[page as usize]);
        let word = |i: u16| load(&self.ram, base + i as u32 * 4, Size::Word);
        let (found, checked) = self.variants.find(pc, ids, now, word)?;
        if checked {
            self.code
                .watch_checked(page as usize, self.variants.words(found));
        }
        Some(found)
    }
}

#[inline(always)]
const fn size_of(bytes: u32) -> Size {
    match bytes {
        1 => Size::Byte,
        2 => Size::Half,
        _ => Size::Word,
    }
}

/// CPU state for compiled code, and the dispatcher that drives it.
pub struct Compiled {
    pub regs: [u32; SLOTS],
    pub pc: u32,
    program: Program,
}

impl Compiled {
    /// Start from the interpreter's state.
    pub fn new(program: Program, ps1: &mut Ps1) -> Self {
        let mut regs = [0u32; SLOTS];
        regs[..isa::COUNT].copy_from_slice(ps1.regs.values());
        ps1.machine.variants = Variants::new(program.variants);
        Compiled {
            regs,
            pc: ps1.pc,
            program,
        }
    }

    /// The same program, started again from the CPU's state after a reset.
    pub fn restart(self, ps1: &mut Ps1) -> Self {
        Self::new(self.program, ps1)
    }

    /// Run the instruction at `pc` through the interpreter.
    fn interpret_one(&mut self, ps1: &mut Ps1) -> Result<(), CpuError> {
        ps1.regs
            .values_mut()
            .copy_from_slice(&self.regs[..isa::COUNT]);
        ps1.pc = self.pc;
        let r = ps1.step();
        self.regs[..isa::COUNT].copy_from_slice(ps1.regs.values());
        self.pc = ps1.pc;
        r
    }

    /// The same while the cache takes stores (the BIOS empties it with some),
    /// which compiled code doesn't look for: not a miss a build could learn
    /// from.
    fn interpret_isolated(&mut self, ps1: &mut Ps1) -> Result<(), CpuError> {
        let misses = ps1.misses.take();
        let r = self.interpret_one(ps1);
        ps1.misses = misses;
        ps1.machine.isolated = false;
        r
    }

    /// Run until the frame is done, or the drive waits for the host;
    /// code that was not compiled runs through the interpreter (which
    /// notes it in `ps1.misses`).
    pub fn run_frame(&mut self, ps1: &mut Ps1) -> Result<Progress, CpuError> {
        // A frame that ended as the drive began to wait is still to be given.
        ps1.machine.frame_done &= ps1.machine.media_wait();
        ps1.machine.budget = 0;
        loop {
            let m = &mut ps1.machine;
            if m.clock >= m.budget || m.replan || m.code.hit {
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
                m.budget = m.due();
            }
            if self.regs.get(isa::SR) & isa::sr::ISC != 0 {
                self.interpret_isolated(ps1)?;
                continue;
            }
            let entry = self.pc;
            let before = m.clock;
            m.enter();
            let out = (self.program.run)(m, &mut self.regs, entry);
            m.leave();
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
    use crate::machine::BIOS_SIZE;
    use hoist_core::Misses;
    use hoist_core::ram_code::PageLog;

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

    /// Compiled code's loads and stores do what the interpreter's do, and take
    /// as long.
    #[test]
    fn compiled_code_reaches_what_the_interpreter_does() {
        let machine = || {
            let bios = (0..BIOS_SIZE).map(|i| (i * 7 / 8) as u8).collect();
            let mut m = Machine::new(bios, Discs::new(Vec::new(), &[]), 0);
            m.budget = 100_000;
            m
        };
        let (mut a, mut b) = (machine(), machine());
        let places = [
            0,
            0x1235,
            0x1F_FFFE,
            0x20_0003,
            0x7F_FFFF,
            0x80_0000,
            0x1F00_0000,
            0x1F80_0001,
            0x1F80_03FF,
            0x1F80_0400,
            0x1F80_1070,
            0x1F80_1074,
            0x1F80_1DAA,
            0x1FC0_1236,
        ];
        for addr in places
            .iter()
            .flat_map(|p| [0, 0x8000_0000, 0xA000_0000].map(|segment| segment + p))
            .chain([0xFFFE_0130])
        {
            for (size, bytes) in [(Size::Byte, 1), (Size::Half, 2), (Size::Word, 4)] {
                let v = addr ^ 0x5A69_78C3 ^ bytes;
                a.enter();
                let was = match size {
                    Size::Byte => a.load8(addr),
                    Size::Half => a.load16(addr),
                    _ => a.load32(addr),
                };
                match size {
                    Size::Byte => a.store8(addr, v),
                    Size::Half => a.store16(addr, v),
                    _ => a.store32(addr, v),
                }
                a.leave();
                assert_eq!(was, b.read(addr, size), "{addr:x} {bytes}");
                b.write(addr, size, v);
                assert_eq!(a.clock, b.clock, "{addr:x} {bytes}");
                assert_eq!(a.replan, b.replan, "{addr:x} {bytes}");
                assert_eq!(a.budget == 0, a.replan, "{addr:x} {bytes}");
                (a.replan, b.replan, a.budget) = (false, false, 100_000);
            }
        }
        assert!(a.ram == b.ram && a.scratch == b.scratch);
    }

    /// While the cache takes stores, the interpreter runs what is compiled
    /// too, and doesn't call it a miss.
    #[test]
    fn the_interpreter_runs_what_fills_the_cache() {
        const AT: u32 = 0x8001_0000;
        fn run(cx: &mut Ctx, r: &mut [u32; SLOTS], pc: u32) -> u32 {
            assert_eq!(r.get(isa::SR) & isa::sr::ISC, 0);
            assert!(!cx.isolated);
            // The instruction that isolates the cache, which is compiled.
            if pc == AT {
                r.set(isa::SR, isa::sr::ISC);
                cx.over += 1;
                cx.stop();
                return pc + 4;
            }
            pc
        }
        let m = Machine::new(Vec::new(), Discs::new(Vec::new(), &[]), 0);
        let mut ps1 = Ps1::new(m);
        // sw r8, 0x100(r9); mtc0 r0, sr; sw r8, 0x104(r9); a jump to itself.
        let words = [0, 0xAD28_0100, 0x4080_6000, 0xAD28_0104, 0x0800_4004, 0];
        for (i, w) in words.into_iter().enumerate() {
            ps1.machine.write(AT + i as u32 * 4, Size::Word, w);
        }
        ps1.regs.set(isa::SR, 0);
        ps1.regs.set(isa::gpr(8), 7);
        ps1.regs.set(isa::gpr(9), 0x8002_0000);
        ps1.pc = AT;
        ps1.misses = Some(Misses::new(PageLog::new(RAM_SIZE)));
        let program = Program { run, variants: &[] };
        Compiled::new(program, &mut ps1)
            .run_frame(&mut ps1)
            .unwrap();
        assert_eq!(ps1.machine.ram_word(0x2_0100), 0);
        assert_eq!(ps1.machine.ram_word(0x2_0104), 7);
        let mut ran: Vec<u32> = ps1.misses.unwrap().ran.iter().map(|l| l.addr).collect();
        ran.sort();
        assert_eq!(ran, [AT + 12, AT + 16]);
    }

    /// A store that changes the code that runs sends it back to the
    /// dispatcher, which then finds what RAM holds; one beside it doesn't.
    #[test]
    fn a_store_to_the_code_that_runs_has_it_checked_again() {
        let mut cx = Machine::new(Vec::new(), Discs::new(Vec::new(), &[]), 0);
        cx.variants = Variants::new(&VARIANTS);
        cx.budget = u64::MAX;
        let which = |cx: &mut Ctx| {
            cx.code.hit = false;
            cx.replan = false;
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
        assert!(cx.code.hit);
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
        cx.clock += 10_000;
        cx.load32(0x1F80_1070);
        assert!(!cx.replan);
        assert_eq!(cx.budget, 0);
        assert_eq!(which(&mut cx), None);
    }
}
