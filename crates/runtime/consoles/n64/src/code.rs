//! Keeping track of code in RDRAM: which words compiled code was compiled
//! from ([`CodeWatch`]), and the pages of RDRAM code ran from, and of IMEM,
//! as they were then ([`PageLog`]), which builds compile from.

use crate::machine::RDRAM_SIZE;
use hoist_core::files::CodePage;
use std::collections::HashMap;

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
/// after each (a delay slot on the next page), and IMEM as the RSP ran it.
/// A page is kept again when code runs from it whose bytes differ from the
/// last copy (an overlay).
#[derive(Default)]
pub struct PageLog {
    pub pages: Vec<CodePage>,
    /// Which words of each kept page ran, a bit each.
    seen: Vec<[u64; 16]>,
    /// The latest copy of each physical page.
    latest: HashMap<u32, usize>,
    /// The page last noted, and its latest copy: most code runs on in it.
    last: Option<(u32, usize)>,
    /// The copies of IMEM, by a hash of all of it: microcode comes and goes
    /// (a graphics task's, then an audio task's), so each content is kept once.
    imem: HashMap<u64, Vec<usize>>,
    /// The IMEM generation last noted, and its copy.
    imem_at: Option<(u32, usize)>,
    /// Pages kept and instructions noted so far: a cheap sign of change.
    pub changes: u64,
}

impl PageLog {
    /// Most pages kept: 16 MiB, twice RDRAM.
    const LIMIT: usize = 4096;

    /// The CPU's code of `len` bytes ran at `pc`, at `phys` in `rdram`.
    pub fn note(&mut self, rdram: &[u8], phys: Option<u32>, pc: u32, len: u32) {
        let Some(phys) = phys.filter(|&p| (p as usize) < RDRAM_SIZE) else {
            return;
        };
        let page = phys >> PAGE_BITS;
        let base = (page << PAGE_BITS) as usize;
        let end = (base + PAGE as usize + 4).min(RDRAM_SIZE);
        let off = phys as usize - base;
        self.note_in(page, pc & !(PAGE - 1), &rdram[base..end], off, pc, len);
    }

    /// The RSP's code ran at `pc` in `imem`, as it is at `generation`
    /// ([`crate::rsp::Sp::imem_generation`]).
    pub fn note_imem(&mut self, imem: &[u8], generation: u32, pc: u32) {
        let i = match self.imem_at {
            Some((g, i)) if g == generation => i,
            _ => {
                let h = imem.chunks(8).fold(0xcbf2_9ce4_8422_2325u64, |h, c| {
                    let w = u64::from_be_bytes(c.try_into().unwrap_or([0; 8]));
                    (h ^ w).wrapping_mul(0x100_0000_01b3).rotate_left(29)
                });
                let copies = self.imem.entry(h).or_default();
                let i = match copies.iter().find(|&&i| self.pages[i].bytes == imem) {
                    Some(&i) => i,
                    None => {
                        if self.pages.len() >= Self::LIMIT {
                            return;
                        }
                        self.pages.push(CodePage {
                            addr: IMEM_BASE,
                            bytes: imem.to_vec(),
                            ran: Vec::new(),
                        });
                        self.seen.push([0; 16]);
                        self.changes += 1;
                        copies.push(self.pages.len() - 1);
                        self.pages.len() - 1
                    }
                };
                self.imem_at = Some((generation, i));
                i
            }
        };
        let pc = pc & 0xFFC;
        self.mark(i, pc as usize >> 2, IMEM_BASE | pc);
    }

    /// Word `w` of copy `i` ran, noted to have run at `at`.
    fn mark(&mut self, i: usize, w: usize, at: u32) {
        let bits = &mut self.seen[i][w >> 6];
        if *bits >> (w & 63) & 1 == 0 {
            *bits |= 1 << (w & 63);
            self.pages[i].ran.push(at);
            self.changes += 1;
        }
    }

    /// Code of `len` bytes ran at offset `off` of the page `bytes`, numbered
    /// `page` and at `addr`; `at` is where it is noted to have run.
    fn note_in(&mut self, page: u32, addr: u32, bytes: &[u8], off: usize, at: u32, len: u32) {
        let same =
            |p: &CodePage| (0..len as usize).all(|i| p.bytes.get(off + i) == bytes.get(off + i));
        let latest = match self.last {
            Some((p, i)) if p == page => Some(i),
            _ => self.latest.get(&page).copied(),
        };
        let i = match latest {
            Some(i) if same(&self.pages[i]) => i,
            _ => {
                if self.pages.len() >= Self::LIMIT {
                    return;
                }
                self.pages.push(CodePage {
                    addr,
                    bytes: bytes.to_vec(),
                    ran: Vec::new(),
                });
                self.seen.push([0; 16]);
                self.latest.insert(page, self.pages.len() - 1);
                self.changes += 1;
                self.pages.len() - 1
            }
        };
        self.last = Some((page, i));
        self.mark(i, off >> 2, at);
    }
}
