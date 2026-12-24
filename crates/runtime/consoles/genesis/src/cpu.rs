//! The 68000 as the Mega Drive clocks it, and where its code is.

use crate::cart::BANK;
use hoist_core::files::CodePage;
use hoist_core::pages::{Copies, PAGE};
use hoist_core::{Loc, RAM_SPACE};
use hoist_ir::{Exit, Inst, Isa};
use hoist_isa_68000::{M68000, exception};
use std::collections::HashSet;

/// Master clocks in one of its cycles.
pub const CYCLE: u32 = 7;

/// The console's 68000: its memory has no part in the cycle `TAS` writes in.
pub const M68K: M68000 = M68000 { tas_writes: false };

/// The longest instruction, in bytes.
pub const LONGEST: u32 = 10;

/// Lift the instruction at `addr`, with [`Inst::cycles`] and a taken branch's
/// in master clocks.
pub fn lift(addr: u32, fetch: &mut dyn FnMut(u32) -> u8) -> Inst {
    let mut inst = M68K.lift(addr, fetch);
    inst.cycles *= CYCLE;
    if let Exit::Branch { taken_cycles, .. } = &mut inst.exit {
        *taken_cycles *= CYCLE;
    }
    inst
}

/// The master clocks of an exception that isn't an instruction's.
pub const INTERRUPT: u64 = (exception::INTERRUPT_CYCLES * CYCLE) as u64;

/// Where RAM's first byte is, by the address code there is known by: it is
/// repeated from `E00000` on.
pub const RAM: u32 = 0xFF_0000;

/// Where ROM code is: the space is the 512 KiB bank of the ROM it is in, and
/// the address the CPU's, whose upper bits say where that is mapped.
pub fn rom_loc(bank: u32, addr: u32) -> Loc {
    Loc {
        space: bank as u16,
        addr,
    }
}

/// Where RAM code is.
pub fn ram_loc(addr: u32) -> Loc {
    Loc {
        space: RAM_SPACE,
        addr: addr | RAM,
    }
}

/// Where in the ROM the code at `loc` is.
pub fn rom_offset(loc: Loc) -> u32 {
    loc.space as u32 * BANK + (loc.addr & (BANK - 1))
}

/// Bytes kept past a page's end, for an instruction that starts on it.
pub const TAIL: u32 = LONGEST - 2;

/// The pages of RAM the interpreter ran code from, as they were then.
pub struct PageLog {
    copies: Copies,
    seen: Vec<HashSet<u32>>,
    /// Pages kept and instructions noted so far.
    pub changes: u64,
}

impl Default for PageLog {
    fn default() -> Self {
        PageLog {
            copies: Copies::new(Self::LIMIT, Self::COPIES),
            seen: Vec::new(),
            changes: 0,
        }
    }
}

impl PageLog {
    const LIMIT: usize = 4096;
    const COPIES: usize = 16;

    pub fn pages(&self) -> &[CodePage] {
        &self.copies.pages
    }

    /// The `len` bytes at `pc` (an address from [`ram_loc`]) ran, in RAM that
    /// `peek` reads.
    pub fn note(&mut self, pc: u32, len: u32, peek: impl Fn(u32) -> u8) {
        let base = pc & !(PAGE - 1);
        let off = (pc - base) as usize;
        let take = || CodePage {
            addr: base,
            bytes: (0..PAGE + TAIL).map(|k| peek(base + k)).collect(),
            ran: Vec::new(),
        };
        let now = |b: usize| Some(peek(base + b as u32));
        let Some(i) = self.copies.copy(base, off, len as usize, now, take) else {
            return;
        };
        if i == self.seen.len() {
            self.seen.push(HashSet::new());
            self.changes += 1;
        }
        if self.seen[i].insert(pc) {
            self.copies.pages[i].ran.push(pc);
            self.changes += 1;
        }
    }
}
