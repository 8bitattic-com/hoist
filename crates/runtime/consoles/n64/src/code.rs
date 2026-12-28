//! Keeping track of code in RDRAM: which words compiled code was compiled
//! from ([`CodeWatch`]), and the pages of RDRAM code ran from, and of IMEM,
//! as they were then ([`PageLog`]), which builds compile from.

use crate::machine::RDRAM_SIZE;
use hoist_core::files::CodePage;
use hoist_core::pages::Copies;

/// Code is watched, and kept, in pages of this many bytes.
pub const PAGE_BITS: u32 = 12;
pub const PAGE: u32 = 1 << PAGE_BITS;
pub const PAGES: usize = RDRAM_SIZE >> PAGE_BITS;

/// Whether the TLB maps the CPU's `addr`, rather than it always being the
/// same RDRAM (KSEG0 and KSEG1). A page of such code can be anywhere in
/// RDRAM, and the next one anywhere else, but it always runs at `addr`.
pub fn mapped(addr: u32) -> bool {
    addr >> 30 != 2
}

/// Which RDRAM words hold compiled code, and how often each page of them
/// has been written: compiled code for a page is good while the page's
/// count is the one it was checked at.
#[derive(Clone)]
pub struct CodeWatch {
    bits: Vec<u64>,
    pub generation: Vec<u32>,
    /// A store hit compiled code since the dispatcher last looked.
    pub hit: bool,
}

impl Default for CodeWatch {
    fn default() -> Self {
        CodeWatch {
            bits: vec![0; RDRAM_SIZE / 4 / 64],
            generation: vec![1; PAGES],
            hit: false,
        }
    }
}

impl CodeWatch {
    /// Mark the RDRAM word at `phys` as compiled code.
    pub fn watch(&mut self, phys: u32) {
        let w = (phys as usize % RDRAM_SIZE) >> 2;
        self.bits[w >> 6] |= 1 << (w & 63);
    }

    /// The byte at `phys` was written.
    #[inline]
    pub fn written(&mut self, phys: u32) {
        let w = (phys as usize % RDRAM_SIZE) >> 2;
        if self.bits[w >> 6] >> (w & 63) & 1 != 0 {
            let page = w >> (PAGE_BITS - 2);
            self.generation[page] += 1;
            // A page's first word can be the delay slot of a branch that
            // ends the page before, whose code checked it too.
            if w & ((1 << (PAGE_BITS - 2)) - 1) == 0 {
                self.generation[page.wrapping_sub(1) % PAGES] += 1;
            }
            self.hit = true;
        }
    }

    /// `len` bytes from `phys` were written (by DMA).
    pub fn written_range(&mut self, phys: u32, len: u32) {
        let start = phys & !3;
        let mut a = start;
        while a < phys.saturating_add(len) {
            self.written(a);
            a += 4;
        }
    }
}

/// Where IMEM's code is kept in a [`PageLog`]: the CPU's address of IMEM,
/// which no RDRAM page has. Its page holds IMEM's 4 KiB, and the RSP's
/// code at offset `pc` is noted at `IMEM_BASE + pc`.
pub const IMEM_BASE: u32 = 0x0400_1000;

/// Pages of RDRAM that code ran from, as they were then, with the word
/// after each (a delay slot on the next page) unless the TLB maps it, and
/// IMEM as the RSP ran it.
pub struct PageLog {
    copies: Copies,
    /// Which words of each kept page ran, a bit each.
    seen: Vec<[u64; 16]>,
    /// Pages kept and instructions noted so far: a cheap sign of change.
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
    /// Most pages kept: 16 MiB, twice RDRAM.
    const LIMIT: usize = 4096;
    /// Most copies kept of one page.
    const COPIES: usize = 32;

    pub fn pages(&self) -> &[CodePage] {
        &self.copies.pages
    }

    /// The CPU's code of `len` bytes ran at `pc`, at `phys` in `rdram`.
    pub fn note(&mut self, rdram: &[u8], phys: Option<u32>, pc: u32, len: u32) {
        let Some(phys) = phys.filter(|&p| (p as usize) < RDRAM_SIZE) else {
            return;
        };
        let base = (phys & !(PAGE - 1)) as usize;
        let off = phys as usize - base;
        // By the CPU's address: a page the TLB maps can be anywhere in RDRAM.
        // What follows it there isn't the next page of code, and would make
        // each place it is loaded another copy.
        let (after, len) = if mapped(pc) {
            (0, len.min(PAGE - off as u32))
        } else {
            (4, len)
        };
        let bytes = &rdram[base..(base + PAGE as usize + after).min(RDRAM_SIZE)];
        self.note_in(bytes, off, pc, len);
    }

    /// The RSP's code of `len` bytes ran at `pc` in `imem`. What it runs
    /// none of, such as data loaded after the microcode, can change with
    /// every task.
    pub fn note_imem(&mut self, imem: &[u8], pc: u32, len: u32) {
        let pc = pc & 0xFFC;
        self.note_in(imem, pc as usize, IMEM_BASE | pc, len);
    }

    /// Code of `len` bytes ran at offset `off` of the page `bytes`, noted
    /// to have run at `at`.
    fn note_in(&mut self, bytes: &[u8], off: usize, at: u32, len: u32) {
        let addr = at & !(PAGE - 1);
        let (word, bit) = (off >> 8, 1 << (off >> 2 & 63));
        if let Some(code) = bytes.get(off..off + len as usize)
            && let Some(i) = self.copies.last(addr, off, code)
            && self.seen[i][word] & bit != 0
        {
            return;
        }
        let page = || CodePage {
            addr,
            bytes: bytes.to_vec(),
            ran: Vec::new(),
        };
        let now = |b: usize| bytes.get(b).copied();
        let Some(i) = self.copies.copy(addr, off, len as usize, now, page) else {
            return;
        };
        if i == self.seen.len() {
            self.seen.push([0; 16]);
            self.changes += 1;
        }
        if self.seen[i][word] & bit == 0 {
            self.seen[i][word] |= bit;
            self.copies.pages[i].ran.push(at);
            self.changes += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_that_change_back_are_kept_once() {
        let mut rdram = vec![0u8; RDRAM_SIZE];
        let mut log = PageLog::default();
        let mut note = |rdram: &[u8], phys: u32, pc| log.note(rdram, Some(phys), pc, 4);
        // Two overlays that take turns.
        for turn in 0..5000 {
            rdram[0x1000] = turn as u8 & 1;
            note(&rdram, 0x1000, 0x8000_1000);
        }
        // A page the TLB maps, loaded in different places.
        for phys in [0x2000, 0x5000, 0x2000, 0x7000] {
            rdram[0x2000..0x8000].fill(0);
            rdram[phys as usize] = 3;
            note(&rdram, phys, 0x7F00_1000);
        }
        // Code that rewrites itself leaves room for the rest.
        for v in 0..100_000u32 {
            rdram[0x9000..0x9004].copy_from_slice(&v.to_be_bytes());
            note(&rdram, 0x9000, 0x8000_9000);
        }
        note(&rdram, 0xA000, 0x8000_A000);
        // A branch at the end of a page the TLB maps, with others after it: its delay
        // slot isn't there.
        for phys in [0x2000, 0x5000, 0x7000] {
            rdram[phys as usize + 0x1000] = phys as u8 | (phys >> 12) as u8;
            log.note(&rdram, Some(phys + 0xFFC), 0x7F00_1FFC, 8);
        }
        // Two tasks' microcode, with other data after it each time.
        let mut imem = vec![0u8; PAGE as usize];
        for task in 0..5000u32 {
            imem[0] = task as u8 & 1;
            imem[0xF00..0xF04].copy_from_slice(&task.to_be_bytes());
            log.note_imem(&imem, 0, 8);
        }
        let copies = |addr| log.pages().iter().filter(|p| p.addr == addr).count();
        assert_eq!(copies(0x8000_1000), 2);
        assert_eq!(copies(0x7F00_1000), 1);
        assert_eq!(copies(0x8000_9000), PageLog::COPIES);
        assert_eq!(copies(0x8000_A000), 1);
        assert_eq!(copies(IMEM_BASE), 2);
    }
}
