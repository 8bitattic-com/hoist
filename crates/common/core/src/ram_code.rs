//! Code in RAM on the consoles with too much of it to compile a routine at
//! a time (the PlayStation and Nintendo 64), whose instructions are 32-bit
//! words. A build compiles it by pages of [`PAGE`] bytes, from the pages a
//! module kept ([`PageLog`]). A page's code is a [`Variant`], and a page can
//! have several (overlays loaded to the same place). Before a variant runs,
//! the console's dispatcher checks that RAM holds its words ([`Variants`]),
//! and it trusts the check until a store hits one of them ([`CodeWatch`]).
//!
//! The console says where in RAM an address is, and how its words are read.

use crate::files::CodePage;
use crate::pages::Copies;

/// Code is watched, kept and compiled in pages of this many bytes.
pub const PAGE_BITS: u32 = 12;
pub const PAGE: u32 = 1 << PAGE_BITS;
/// Words in a page.
const PAGE_WORDS: usize = PAGE as usize / 4;

/// Which words of `RAM` bytes of RAM (a power of two) hold compiled code,
/// and how often each page of them has been written: compiled code for a page
/// is good while the page's count is the one it was checked at.
#[derive(Clone)]
pub struct CodeWatch<const RAM: usize> {
    bits: Vec<u64>,
    pub generation: Vec<u32>,
    /// A store hit compiled code since the dispatcher last looked.
    pub hit: bool,
}

impl<const RAM: usize> Default for CodeWatch<RAM> {
    fn default() -> Self {
        const { assert!(RAM.is_power_of_two()) };
        CodeWatch {
            bits: vec![0; RAM / 4 / 64],
            generation: vec![1; Self::PAGES],
            hit: false,
        }
    }
}

impl<const RAM: usize> CodeWatch<RAM> {
    const PAGES: usize = RAM >> PAGE_BITS;

    /// Mark the word at `phys` as compiled code.
    pub fn watch(&mut self, phys: u32) {
        let w = (phys as usize % RAM) >> 2;
        self.bits[w >> 6] |= 1 << (w & 63);
    }

    /// The byte at `phys` was written.
    #[inline]
    pub fn written(&mut self, phys: u32) {
        let w = (phys as usize % RAM) >> 2;
        if self.bits[w >> 6] >> (w & 63) & 1 != 0 {
            let page = w / PAGE_WORDS;
            self.generation[page] += 1;
            // A page's first word can be the delay slot of a branch that
            // ends the page before, whose code checked it too.
            if w.is_multiple_of(PAGE_WORDS) {
                self.generation[page.wrapping_sub(1) % Self::PAGES] += 1;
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

/// One page's code as a build compiled it: the page's address (as the CPU
/// runs it), and every word of its instructions, by index in the page (1024
/// is the next page's first word, a delay slot).
pub struct Variant {
    pub page: u32,
    pub words: &'static [(u16, u32)],
}

/// Which words of a page a variant has, a bit each (1025: the next
/// page's first word too).
type Words = [u64; PAGE_WORDS / 64 + 1];

/// What a variant was checked against: a page of RAM, and its count of
/// writes then ([`CodeWatch::generation`], which starts at 1).
pub type Checked = (u32, u32);

/// A program's variants, with what RAM each was last found good against.
pub struct Variants {
    list: &'static [Variant],
    words: Vec<Words>,
    checked: Vec<Checked>,
}

impl Variants {
    pub fn new(list: &'static [Variant]) -> Variants {
        let words = |v: &Variant| {
            let mut set = [0; PAGE_WORDS / 64 + 1];
            for &(i, _) in v.words {
                set[i as usize >> 6] |= 1 << (i & 63);
            }
            set
        };
        Variants {
            list,
            words: list.iter().map(words).collect(),
            checked: vec![(0, 0); list.len()],
        }
    }

    pub fn list(&self) -> &'static [Variant] {
        self.list
    }

    /// Which of the variants `ids`, compiled for the page `pc` is in, has
    /// code at `pc` and is what RAM holds now, as `word` reads it by index
    /// in the page. `now` is that page's count. Also whether it had to be
    /// checked, rather than being known.
    #[inline(always)]
    pub fn find(
        &mut self,
        pc: u32,
        ids: &[u16],
        now: Checked,
        word: impl Fn(u16) -> u32,
    ) -> Option<(u16, bool)> {
        let index = (pc % PAGE) as usize >> 2;
        let (list, words) = (self.list, &self.words);
        let has = |id: u16| words[id as usize][index >> 6] >> (index & 63) & 1 != 0;
        if let Some(&id) = ids
            .iter()
            .find(|&&id| self.checked[id as usize] == now && has(id))
        {
            return Some((id, false));
        }
        let holds = |v: &Variant| v.words.iter().all(|&(i, w)| word(i) == w);
        let found = ids
            .iter()
            .copied()
            .find(|&id| has(id) && holds(&list[id as usize]))?;
        self.checked[found as usize] = now;
        Some((found, true))
    }
}

/// Pages of RAM that code ran from, as they were then: a module keeps them
/// for the code its interpreter runs, so a build can compile that code.
pub struct PageLog {
    copies: Copies,
    /// Which words of each kept page ran, a bit each, so `ran` lists each once.
    seen: Vec<[u64; PAGE_WORDS / 64]>,
    /// Pages kept and instructions noted so far: a cheap sign of change.
    pub changes: u64,
}

impl PageLog {
    /// Most copies kept of one page.
    pub const COPIES: usize = 32;

    /// Keeps up to twice as many pages as `ram` bytes of RAM has.
    pub fn new(ram: usize) -> PageLog {
        PageLog {
            copies: Copies::new(2 * (ram >> PAGE_BITS), Self::COPIES),
            seen: Vec::new(),
            changes: 0,
        }
    }

    pub fn pages(&self) -> &[CodePage] {
        &self.copies.pages
    }

    /// The copy of `page` (any number for it) holding the `len` bytes of
    /// code at offset `off`, where `bytes` is the page now. A new one is
    /// noted as the page of the CPU's address `at`. `None` once there are too
    /// many.
    #[inline]
    pub fn keep(
        &mut self,
        page: u32,
        bytes: &[u8],
        off: usize,
        at: u32,
        len: u32,
    ) -> Option<usize> {
        if let Some(code) = bytes.get(off..off + len as usize)
            && let Some(i) = self.copies.last(page, off, code)
        {
            return Some(i);
        }
        let take = || CodePage {
            addr: at & !(PAGE - 1),
            bytes: bytes.to_vec(),
            ran: Vec::new(),
        };
        let now = |b: usize| bytes.get(b).copied();
        let i = self.copies.copy(page, off, len as usize, now, take)?;
        if i == self.seen.len() {
            self.seen.push([0; PAGE_WORDS / 64]);
            self.changes += 1;
        }
        Some(i)
    }

    /// The instruction at `at` in copy `i` ran.
    #[inline]
    pub fn ran(&mut self, i: usize, at: u32) {
        let w = (at % PAGE) as usize >> 2;
        let bits = &mut self.seen[i][w >> 6];
        if *bits >> (w & 63) & 1 == 0 {
            *bits |= 1 << (w & 63);
            self.copies.pages[i].ran.push(at);
            self.changes += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RAM: usize = 0x4000;

    #[test]
    fn a_store_to_code_changes_its_page() {
        let mut watch = CodeWatch::<RAM>::default();
        watch.watch(0x1008);
        watch.watch(0x2000);
        watch.watch(0);
        // Beside the code.
        watch.written(0x1004);
        watch.written(0x100C);
        assert!(!watch.hit);
        assert_eq!(watch.generation, [1, 1, 1, 1]);
        watch.written(0x100B);
        assert!(watch.hit);
        assert_eq!(watch.generation, [1, 2, 1, 1]);
        // A page's first word is the page before's too, and RAM repeats.
        watch.written(0x2000);
        assert_eq!(watch.generation, [1, 3, 2, 1]);
        watch.written(RAM as u32);
        assert_eq!(watch.generation, [2, 3, 2, 2]);
        watch.written_range(0x1006, 0xFFB);
        assert_eq!(watch.generation, [2, 5, 3, 2]);
    }

    #[test]
    fn finds_the_variant_ram_holds() {
        static LIST: [Variant; 3] = [
            Variant {
                page: 0x8000_1000,
                words: &[(0, 1), (1, 2)],
            },
            Variant {
                page: 0x8000_1000,
                words: &[(0, 1), (1, 3)],
            },
            Variant {
                page: 0x8000_1000,
                words: &[(1023, 7), (1024, 8)],
            },
        ];
        let mut variants = Variants::new(&LIST);
        let ids = [0, 1, 2];
        let mut page = vec![0u32; 1025];
        page[0..2].copy_from_slice(&[1, 3]);
        page[1023..].copy_from_slice(&[7, 9]);
        let word = |page: &[u32]| {
            let page = page.to_vec();
            move |i: u16| page[i as usize]
        };
        let mut find = |pc, now, page: &[u32]| variants.find(pc, &ids, now, word(page));
        assert_eq!(find(0x8000_1004, (1, 1), &page), Some((1, true)));
        // Known until the page is written or is another.
        assert_eq!(find(0x8000_1000, (1, 1), &page), Some((1, false)));
        page[1] = 2;
        assert_eq!(find(0x8000_1000, (1, 2), &page), Some((0, true)));
        assert_eq!(find(0x8000_1000, (3, 2), &page), Some((0, true)));
        // No code there, and a delay slot on the next page that differs.
        assert_eq!(find(0x8000_1008, (1, 2), &page), None);
        assert_eq!(find(0x8000_1FFC, (1, 2), &page), None);
        page[1024] = 8;
        assert_eq!(find(0x8000_1FFC, (1, 2), &page), Some((2, true)));
    }

    #[test]
    fn keeps_a_page_of_each_code() {
        let mut log = PageLog::new(RAM);
        let mut bytes = vec![0u8; PAGE as usize];
        for turn in 0..100 {
            bytes[8] = turn & 1;
            let i = log.keep(1, &bytes, 8, 0x8000_1008, 4).expect("kept");
            assert_eq!(i, turn as usize & 1);
            log.ran(i, 0x8000_1008);
        }
        assert_eq!(log.changes, 4);
        // The same page at another of the CPU's addresses.
        assert_eq!(log.keep(1, &bytes, 8, 0xA000_1008, 4), Some(1));
        let pages: Vec<_> = log.pages().iter().map(|p| (p.addr, &p.ran[..])).collect();
        let once = (0x8000_1000, &[0x8000_1008][..]);
        assert_eq!(pages, [once, once]);
        // Twice as many pages as RAM has, whatever they are.
        let kept = (2..100).filter(|&p| log.keep(p, &bytes, 0, 0, 4).is_some());
        assert_eq!(kept.count(), 2 * (RAM >> PAGE_BITS) - 2);
    }
}
