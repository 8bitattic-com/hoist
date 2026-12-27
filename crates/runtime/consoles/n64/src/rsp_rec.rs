//! Runtime for compiled RSP microcode.
//!
//! Games load microcode into IMEM by DMA, a graphics or audio task's at a
//! time, and parts of it again as overlays. A build compiles IMEM as code
//! ran from it, as variants ([`Variant`], with IMEM as their one page) of
//! the shape `fn(&mut RspCtx, &mut [u32; 32], pc) -> pc`. Before a variant
//! runs, the dispatcher ([`crate::rsp::RspCore::run`]) checks that IMEM
//! holds its words, and trusts the check until something writes IMEM.
//!
//! Compiled code counts the RSP's cycles as the interpreter does, and
//! returns to the dispatcher once they reach the budget, at `BREAK`
//! ([`HALTED`]), and after each write to the SP's or DP's registers,
//! which can halt the RSP or load IMEM.

use crate::rdp::Dp;
use crate::rec::{Variant, Words, has_word};
use crate::rsp::{Events, RspBus, Sp};
use crate::vu::Vu;
use hoist_interp::Bus;
use hoist_isa_rsp as isa;

/// Bit of a returned `pc`: `BREAK` ran, so the RSP halts there.
pub const HALTED: u32 = 0x1000;

pub type RspRunFn = fn(&mut RspCtx, &mut [u32; isa::COUNT], u32) -> u32;

/// Compiled microcode: its entry, and the IMEM contents it was compiled from.
#[derive(Clone, Copy)]
pub struct RspProgram {
    pub run: RspRunFn,
    pub variants: &'static [Variant],
}

/// What compiled microcode reaches while it runs.
pub struct RspCtx<'a> {
    pub sp: &'a mut Sp,
    pub dp: &'a mut Dp,
    pub vu: &'a mut Vu,
    pub rdram: &'a mut [u8],
    pub events: &'a mut Events,
    /// RSP cycles run, which compiled code adds to.
    pub cycles: u64,
    /// Compiled code returns to the dispatcher once `cycles >= budget`.
    pub budget: u64,
    pub(crate) variants: &'static [Variant],
    pub(crate) words: &'a [Words],
    pub(crate) checked: &'a mut [u32],
    pub(crate) unfound: &'a mut [u32],
}

impl RspCtx<'_> {
    #[inline(always)]
    fn byte(&self, addr: u32) -> u32 {
        self.sp.dmem[(addr & 0xFFF) as usize] as u32
    }

    #[inline(always)]
    fn set_byte(&mut self, addr: u32, v: u32) {
        self.sp.dmem[(addr & 0xFFF) as usize] = v as u8;
    }

    // DMEM: loads and stores may be unaligned, and wrap at its end.

    #[inline]
    pub fn load8(&mut self, addr: u32) -> u32 {
        self.byte(addr)
    }

    #[inline]
    pub fn load16(&mut self, addr: u32) -> u32 {
        self.byte(addr) << 8 | self.byte(addr.wrapping_add(1))
    }

    #[inline]
    pub fn load32(&mut self, addr: u32) -> u32 {
        let a = (addr & 0xFFF) as usize;
        match self.sp.dmem.get(a..a + 4) {
            Some(b) => u32::from_be_bytes([b[0], b[1], b[2], b[3]]),
            None => (0..4).fold(0, |v, i| v << 8 | self.byte(addr.wrapping_add(i))),
        }
    }

    #[inline]
    pub fn store8(&mut self, addr: u32, v: u32) {
        self.set_byte(addr, v);
    }

    #[inline]
    pub fn store16(&mut self, addr: u32, v: u32) {
        self.set_byte(addr, v >> 8);
        self.set_byte(addr.wrapping_add(1), v);
    }

    #[inline]
    pub fn store32(&mut self, addr: u32, v: u32) {
        let a = (addr & 0xFFF) as usize;
        match self.sp.dmem.get_mut(a..a + 4) {
            Some(b) => b.copy_from_slice(&v.to_be_bytes()),
            None => {
                for i in 0..4 {
                    self.set_byte(addr.wrapping_add(i), v >> (24 - 8 * i));
                }
            }
        }
    }

    /// A vector load ([`isa::VU_LOAD`]).
    #[inline(always)]
    pub fn vu_load(&mut self, w: u32, base: u32) {
        self.vu.load(w, base, &self.sp.dmem);
    }

    /// A vector store ([`isa::VU_STORE`]).
    #[inline(always)]
    pub fn vu_store(&mut self, w: u32, base: u32) {
        self.vu.store(w, base, &mut self.sp.dmem);
    }

    /// The SP's and DP's registers, and the rest of the vector unit's
    /// moves ([`hoist_ir::Op::Call`]).
    #[inline(never)]
    pub fn call(&mut self, func: u16, args: &[u32]) -> u32 {
        RspBus {
            sp: &mut *self.sp,
            dp: &mut *self.dp,
            vu: &mut *self.vu,
            rdram: &mut *self.rdram,
            events: &mut *self.events,
        }
        .call(func, args)
    }

    /// Which of the variants `ids` has code at `pc` and is what IMEM holds now.
    #[inline(never)]
    pub fn variant(&mut self, pc: u32, ids: &[u16]) -> Option<u16> {
        let generation = self.sp.imem_generation;
        let index = ((pc & 0xFFC) >> 2) as u16;
        if self.unfound[index as usize] == generation {
            return None;
        }
        let variants = self.variants;
        let words = self.words;
        let has = |id: u16| has_word(&words[id as usize], index);
        if let Some(&id) = ids
            .iter()
            .find(|&&id| self.checked[id as usize] == generation && has(id))
        {
            return Some(id);
        }
        let imem = &self.sp.imem;
        let word = |i: u16| {
            let a = (i as usize * 4) & 0xFFC;
            u32::from_be_bytes([imem[a], imem[a + 1], imem[a + 2], imem[a + 3]])
        };
        let found = ids.iter().copied().filter(|&id| has(id)).find(|&id| {
            variants[id as usize]
                .words
                .iter()
                .all(|&(i, w)| word(i) == w)
        });
        match found {
            Some(id) => self.checked[id as usize] = generation,
            None => self.unfound[index as usize] = generation,
        }
        found
    }
}
