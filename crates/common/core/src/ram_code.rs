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
use crate::misses::Pages;
use crate::pages::Copies;

/// Code is watched, kept and compiled in pages of this many bytes.
pub const PAGE_BITS: u32 = 12;
pub const PAGE: u32 = 1 << PAGE_BITS;
/// Words in a page.
const PAGE_WORDS: usize = PAGE as usize / 4;
/// Numbers in a set of a page's words, a bit each.
const WORDS_LEN: usize = PAGE_WORDS / 64;

/// Which words of `RAM` bytes of RAM (a power of two) hold compiled code,
/// and how often each page of them has been written: compiled code for a page
/// is good while the page's count is the one it was checked at.
///
/// Words are watched for good ([`CodeWatch::watch`]), or in a watch made by
/// [`CodeWatch::for_checked`] only while a check of their page is good
/// ([`CodeWatch::watch_checked`]). A store then costs nothing where another
/// variant of the page has code but the one in RAM has data.
#[derive(Clone)]
pub struct CodeWatch<const RAM: usize> {
    bits: Vec<u64>,
    /// A page's marks go when its count moves on.
    only_checked: bool,
    pub generation: Vec<u32>,
    /// A store hit compiled code since the dispatcher last looked.
    pub hit: bool,
}

impl<const RAM: usize> Default for CodeWatch<RAM> {
    fn default() -> Self {
        const { assert!(RAM.is_power_of_two() && RAM >= PAGE as usize) };
        CodeWatch {
            bits: vec![0; RAM / 4 / 64],
            only_checked: false,
            generation: vec![1; Self::PAGES],
            hit: false,
        }
    }
}

impl<const RAM: usize> CodeWatch<RAM> {
    const PAGES: usize = RAM >> PAGE_BITS;

    /// A watch that marks only the words of variants found good.
    pub fn for_checked() -> Self {
        CodeWatch {
            only_checked: true,
            ..Self::default()
        }
    }

    /// Variant `words` of `page` is what RAM holds at the page's count now:
    /// mark them until that moves on.
    pub fn watch_checked(&mut self, page: usize, words: &Words) {
        let first = page * WORDS_LEN;
        for (i, &set) in words.iter().enumerate() {
            // The last is the next page's first word; RAM repeats.
            let at = (first + i) % self.bits.len();
            self.bits[at] |= set;
        }
    }

    /// Mark the word at `phys` as compiled code.
    pub fn watch(&mut self, phys: u32) {
        let w = (phys as usize % RAM) >> 2;
        self.bits[w >> 6] |= 1 << (w & 63);
    }

    /// Whether the word at `phys` is watched.
    #[inline(always)]
    pub fn watches(&self, phys: u32) -> bool {
        let w = (phys as usize % RAM) >> 2;
        // SAFETY: `w` is under `RAM / 4`, and `bits` has 64 of those to each
        // of its `RAM / 4 / 64` numbers from the start and for good. A game's
        // code has a copy of this for every store: checked, its module is 4%
        // larger.
        let bits = unsafe { *self.bits.get_unchecked(w >> 6) };
        bits >> (w & 63) & 1 != 0
    }

    /// The byte at `phys` was written. Returns whether that hit compiled
    /// code.
    #[inline]
    pub fn written(&mut self, phys: u32) -> bool {
        let hit = self.watches(phys);
        if hit {
            self.changed((phys as usize % RAM) >> 2);
        }
        hit
    }

    /// Watched word `w` was written: checks of its page are no longer good.
    #[cold]
    #[inline(never)]
    fn changed(&mut self, w: usize) {
        let page = w / PAGE_WORDS;
        self.next_count(page);
        // A page's first word can be the delay slot of a branch that ends the
        // page before, whose code checked it too.
        if w.is_multiple_of(PAGE_WORDS) {
            self.next_count(page.wrapping_sub(1) % Self::PAGES);
            if self.only_checked {
                self.bits[w >> 6] &= !1;
            }
        }
        self.hit = true;
    }

    fn next_count(&mut self, page: usize) {
        self.generation[page] += 1;
        if self.only_checked {
            // Its first word stays marked, as the page before may have it.
            let first = page * WORDS_LEN;
            self.bits[first] &= 1;
            self.bits[first + 1..first + WORDS_LEN].fill(0);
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
pub type Words = [u64; WORDS_LEN + 1];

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
            let mut set = [0; WORDS_LEN + 1];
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

    /// Which words variant `id` has.
    pub fn words(&self, id: u16) -> &Words {
        &self.words[id as usize]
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
    seen: Vec<[u64; WORDS_LEN]>,
    /// [`Pages::changes`].
    changes: u64,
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
            self.seen.push([0; WORDS_LEN]);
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

impl Pages for PageLog {
    fn pages(&self) -> &[CodePage] {
        &self.copies.pages
    }

    fn changes(&self) -> u64 {
        self.changes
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
    fn only_words_checked_are_watched() {
        let set = |list: &[usize]| {
            let mut set: Words = [0; WORDS_LEN + 1];
            for i in list {
                set[i >> 6] |= 1 << (i & 63);
            }
            set
        };
        let mut watch = CodeWatch::<RAM>::for_checked();
        watch.watch_checked(1, &set(&[0, 2, 700, 1024]));
        watch.written(0x1004);
        assert!(!watch.hit);
        watch.written(0x1008);
        assert!(watch.hit);
        assert_eq!(watch.generation, [1, 2, 1, 1]);
        // The rest of the page has to be checked again before it counts.
        watch.hit = false;
        watch.written_range(0x1004, 0xFFC);
        assert!(!watch.hit);
        // The page's first word, and the next page's, may be another's.
        watch.written(0x1000);
        assert_eq!(watch.generation, [2, 3, 1, 1]);
        watch.written(0x2000);
        assert_eq!(watch.generation, [2, 4, 2, 1]);
        watch.hit = false;
        watch.written_range(0, RAM as u32);
        assert!(!watch.hit);
        // The word after RAM's last page is RAM's first.
        watch.watch_checked(3, &set(&[1024]));
        watch.written(0);
        assert!(watch.hit);
        assert_eq!(watch.generation, [3, 4, 2, 2]);
    }

    /// Whatever is stored where, a variant that needs no check is what RAM
    /// holds, and a store to a word of one that ran last hits.
    #[test]
    fn a_known_variant_is_what_ram_holds() {
        const WORDS: usize = RAM / 4;
        static LIST: [Variant; 6] = [
            Variant {
                page: 0,
                words: &[(0, 1), (1, 1), (5, 1), (1023, 1), (1024, 1)],
            },
            Variant {
                page: 0,
                words: &[(0, 1), (1, 0), (6, 1)],
            },
            Variant {
                page: 0x1000,
                words: &[(0, 1), (1, 1), (1023, 0)],
            },
            Variant {
                page: 0x1000,
                words: &[(0, 0), (1, 1), (64, 1), (1024, 0)],
            },
            Variant {
                page: 0x3000,
                words: &[(1, 1), (1023, 1), (1024, 1)],
            },
            Variant {
                page: 0x3000,
                words: &[(1, 1), (1023, 0), (1024, 0)],
            },
        ];
        let places = [0, 1, 5, 6, 1023, 1024, 1025, 1088, 2047, 2048, 3073, 4095];
        let mut watch = CodeWatch::<RAM>::for_checked();
        let mut variants = Variants::new(&LIST);
        let mut ram = vec![0u32; WORDS];
        let holds = |ram: &[u32], v: &Variant| {
            let at = |i: u16| ram[(v.page as usize / 4 + i as usize) % WORDS];
            v.words.iter().all(|&(i, w)| at(i) == w)
        };
        let mut seed = 1u32;
        let mut random = |n: usize| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as usize % n
        };
        let mut running: Option<&Variant> = None;
        let (mut known, mut checked, mut missed) = (0, 0, 0);
        for _ in 0..200_000 {
            if random(3) == 0 {
                let (w, v) = (places[random(places.len())], random(4) as u32 / 3);
                let v = v ^ 1;
                watch.hit = false;
                ram[w] = v;
                watch.written(w as u32 * 4 + random(4) as u32);
                let in_it = |v: &Variant| {
                    let words = v.words.iter();
                    let mut at = words.map(|x| (v.page as usize / 4 + x.0 as usize) % WORDS);
                    at.any(|x| x == w)
                };
                assert!(watch.hit || !running.is_some_and(in_it));
                if watch.hit {
                    running = None;
                }
                continue;
            }
            let (page, ids): (u32, &[u16]) =
                [(0, &[0, 1][..]), (1, &[2, 3]), (3, &[4, 5])][random(3)];
            let index = [0, 1, 6, 64, 1023][random(5)];
            let pc = page * PAGE + index * 4;
            let now = (page, watch.generation[page as usize]);
            let word = |i: u16| ram[(page as usize * PAGE_WORDS + i as usize) % WORDS];
            let has = |v: &Variant| v.words.iter().any(|x| x.0 as u32 == index);
            match variants.find(pc, ids, now, word) {
                Some((id, new)) => {
                    let v = &LIST[id as usize];
                    assert!(has(v) && holds(&ram, v), "variant {id}");
                    if new {
                        watch.watch_checked(page as usize, variants.words(id));
                        checked += 1;
                    } else {
                        known += 1;
                    }
                    running = Some(v);
                }
                None => {
                    let good =
                        |&&id: &&u16| has(&LIST[id as usize]) && holds(&ram, &LIST[id as usize]);
                    assert_eq!(ids.iter().find(good), None);
                    missed += 1;
                }
            }
        }
        assert!(known > 1000 && checked > 1000 && missed > 1000);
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
