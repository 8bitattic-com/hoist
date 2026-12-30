//! Code that moves: compiled once, run wherever the game loads it.
//!
//! Games that load code into RAM wherever there is room relocate it there,
//! as a linker would: jumps within it, and the addresses it builds of its
//! own code and data, move with it. A page of compiled code (a
//! [`crate::rec::Variant`]) only matches the bytes it was compiled from at
//! the address they were at, so code moved elsewhere would run on the
//! interpreter. Code the TLB doesn't map is compiled as
//! [`Block`]s, lifted with [`hoist_isa_vr4300::lift_moved`]: each word that
//! may move says how ([`Moved`]), and the code runs with `DELTA` holding
//! how far it moved.
//!
//! When the dispatcher finds no compiled page for an address, it looks up
//! the words there, without the fields that move ([`key`]), in the blocks'
//! index, then checks every word of a candidate block as it would be moved
//! that far. Nothing is assumed: a block runs only where memory holds
//! exactly its words, moved. A block found is an [`Instance`], kept while
//! its words are unwritten ([`crate::code::CodeWatch`]).

use crate::code::CodeWatch;
use crate::machine::RDRAM_SIZE;
use crate::rec::{Ctx, SLOTS};
use hoist_core::ram_code::PAGE_BITS;
use hoist_isa_vr4300::{Moved, unmoved};
use std::collections::HashMap;

/// Words of code a key covers at most.
pub const KEY_WORDS: usize = 4;

/// An address no block was found at isn't looked up again this many times,
/// while the words there are the same: code that isn't compiled must cost
/// no more than interpreting it. The rest of a block can have been loaded
/// since, so it is looked up again after that.
const RETRY: u16 = 1024;
/// How many such addresses are kept.
const UNFOUND: usize = 1 << 14;
/// How many addresses blocks were found at lately are kept.
const RECENT: usize = 1 << 14;

/// A moved block's code: `fn(cx, regs, block, pc) -> pc`, with `pc` and
/// the result where the block was compiled.
pub type MovedFn = fn(&mut Ctx, &mut [u64; SLOTS], u16, u32) -> u32;

/// One block of code, as one copy had it.
pub struct Block {
    /// Where it was compiled.
    pub base: u32,
    /// Its words: (index from `base`, word, how it moves: 0 fixed, 1 a
    /// jump, 2 and 3 the high and low halves of `addr`), by index.
    pub words: &'static [(u16, u32, u8, u32)],
}

impl Block {
    /// How word `kind` and `addr` moves.
    fn moved(kind: u8, addr: u32) -> Moved {
        match kind {
            1 => Moved::Jump,
            2 => Moved::Hi(addr),
            3 => Moved::Lo(addr),
            _ => Moved::Fixed,
        }
    }

    /// The bytes it spans.
    fn len(&self) -> u32 {
        self.words.last().map_or(0, |w| w.0 as u32 * 4 + 4)
    }
}

/// The compiled blocks, and an index of them: (key, block, word index)
/// for each instruction a block can be entered at, sorted by key.
#[derive(Clone, Copy)]
pub struct MovedCode {
    pub run: MovedFn,
    pub blocks: &'static [Block],
    pub index: &'static [(u64, u16, u16)],
}

impl MovedCode {
    pub const NONE: MovedCode = MovedCode {
        run: |_, _, _, pc| pc,
        blocks: &[],
        index: &[],
    };
}

/// The key of the words at an entry: up to [`KEY_WORDS`] of them, without
/// the fields that move ([`unmoved`]), and how many.
pub fn key(words: &[u32]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &w in words {
        h = (h ^ unmoved(w) as u64).wrapping_mul(0x0000_0100_0000_01b3);
    }
    (h ^ words.len() as u64).wrapping_mul(0x0000_0100_0000_01b3)
}

/// A block found in RDRAM, moved by `delta`.
struct Instance {
    block: u16,
    delta: u32,
    /// Where it is (the CPU's addresses).
    start: u32,
    end: u32,
    /// Each RDRAM page it spans, with the write count it was checked at.
    pages: Vec<(usize, u32)>,
}

impl Instance {
    /// Whether nothing was written to its pages since it was checked.
    #[inline]
    fn unwritten(&self, watch: &CodeWatch) -> bool {
        self.pages.iter().all(|&(p, g)| watch.generation[p] == g)
    }
}

/// An address no block was found at.
#[derive(Clone, Copy, Default)]
struct Unfound {
    pc: u32,
    words: [u32; KEY_WORDS],
    /// How many more times it isn't looked up.
    skip: u16,
}

/// An address a block was found at.
#[derive(Clone, Copy, Default)]
struct Recent {
    pc: u32,
    /// Which of `Found::instances`, while `Found::removed` is this.
    id: u32,
    removed: u32,
}

/// The blocks found in RDRAM so far.
pub struct Found {
    /// The words each block can be entered at, a bit each, from the index.
    /// Blocks have gaps, which another block may have the code of.
    entries: Vec<Vec<u64>>,
    instances: Vec<Instance>,
    /// Instances by the CPU's page each spans.
    by_page: HashMap<u32, Vec<usize>>,
    /// Slots of `instances` no longer used.
    free: Vec<usize>,
    /// How many instances were removed, from 1: what `recent` holds is of no
    /// use after another one.
    removed: u32,
    /// Where blocks were found, by the low bits of the address.
    recent: Vec<Recent>,
    /// Where no block was found, by the low bits of the address.
    unfound: Vec<Unfound>,
}

/// The RDRAM offset of `addr`, unmapped RDRAM (KSEG0 or KSEG1).
fn phys(addr: u32) -> Option<usize> {
    let p = (addr & 0x1FFF_FFFF) as usize;
    (addr >> 30 == 2 && p + 4 <= RDRAM_SIZE).then_some(p)
}

fn read(rdram: &[u8], addr: u32) -> Option<u32> {
    let p = phys(addr)?;
    Some(u32::from_be_bytes(rdram[p..p + 4].try_into().ok()?))
}

/// Whether code compiled at `base` can run moved by `delta`: a jump keeps the
/// top four bits of the address it is at, so not in another such part.
pub fn may_move(base: u32, delta: u32) -> bool {
    (base ^ base.wrapping_add(delta)) >> 28 == 0
}

/// Whether RDRAM holds `b` moved by `delta`, where it can run.
fn holds(b: &Block, delta: u32, rdram: &[u8]) -> bool {
    may_move(b.base, delta)
        && b.words.iter().all(|&(i, w, kind, addr)| {
            let at = b.base.wrapping_add(i as u32 * 4).wrapping_add(delta);
            read(rdram, at) == Some(Block::moved(kind, addr).word(w, delta))
        })
}

impl Found {
    pub fn new(code: &MovedCode) -> Self {
        let mut entries: Vec<Vec<u64>> = code
            .blocks
            .iter()
            .map(|b| vec![0; (b.len() as usize / 4).div_ceil(64)])
            .collect();
        for &(_, block, at) in code.index {
            entries[block as usize][at as usize >> 6] |= 1 << (at & 63);
        }
        Found {
            entries,
            instances: Vec::new(),
            by_page: HashMap::new(),
            free: Vec::new(),
            removed: 1,
            recent: vec![Recent::default(); RECENT],
            unfound: vec![Unfound::default(); UNFOUND],
        }
    }

    /// The block holding the code at `pc` (the CPU's), and how far it
    /// moved: one found before, or found now.
    pub fn at(
        &mut self,
        code: &MovedCode,
        rdram: &[u8],
        watch: &mut CodeWatch,
        pc: u32,
    ) -> Option<(u16, u32)> {
        if code.blocks.is_empty() {
            return None;
        }
        // Most code is where it was found the last time.
        let last = self.recent[(pc >> 2) as usize % RECENT];
        if last.pc == pc && last.removed == self.removed {
            let inst = &self.instances[last.id as usize];
            if inst.unwritten(watch) {
                return Some((inst.block, inst.delta));
            }
        }
        let mut words = [0u32; KEY_WORDS];
        let mut n = 0;
        while n < KEY_WORDS {
            match read(rdram, pc.wrapping_add(n as u32 * 4)) {
                Some(w) => words[n] = w,
                None => break,
            }
            n += 1;
        }
        let slot = (pc >> 2) as usize % UNFOUND;
        let last = &mut self.unfound[slot];
        if last.skip > 0 && last.pc == pc && last.words == words {
            last.skip -= 1;
            return None;
        }
        if let Some(found) = self.known(code, rdram, watch, pc) {
            return Some(found);
        }
        // Look the words at `pc` up, longest key first.
        for len in (1..=n).rev() {
            let k = key(&words[..len]);
            let first = code.index.partition_point(|e| e.0 < k);
            for &(_, block, at) in code.index[first..].iter().take_while(|e| e.0 == k) {
                let b = &code.blocks[block as usize];
                let delta = pc.wrapping_sub(b.base.wrapping_add(at as u32 * 4));
                if holds(b, delta, rdram) {
                    return Some(self.add(code, block, delta, watch));
                }
            }
        }
        self.unfound[slot] = Unfound {
            pc,
            words,
            skip: RETRY,
        };
        None
    }

    /// An instance with an instruction at `pc`, still unwritten (or written
    /// but checked again and unchanged).
    fn known(
        &mut self,
        code: &MovedCode,
        rdram: &[u8],
        watch: &mut CodeWatch,
        pc: u32,
    ) -> Option<(u16, u32)> {
        loop {
            let ids = self.by_page.get(&(pc >> PAGE_BITS))?;
            let id = ids.iter().copied().find(|&i| self.enters(i, pc))?;
            let inst = &self.instances[id];
            let (block, delta) = (inst.block, inst.delta);
            if inst.unwritten(watch) {
                self.recent[(pc >> 2) as usize % RECENT] = Recent {
                    pc,
                    id: id as u32,
                    removed: self.removed,
                };
                return Some((block, delta));
            }
            if holds(&code.blocks[block as usize], delta, rdram) {
                let inst = &mut self.instances[id];
                for (p, g) in &mut inst.pages {
                    *g = watch.generation[*p];
                }
                return Some((block, delta));
            }
            self.remove(id);
        }
    }

    /// Whether instance `id` has an instruction at `pc`.
    fn enters(&self, id: usize, pc: u32) -> bool {
        let inst = &self.instances[id];
        let at = pc.wrapping_sub(inst.start) / 4;
        (inst.start..inst.end).contains(&pc)
            && self.entries[inst.block as usize][at as usize >> 6] >> (at & 63) & 1 != 0
    }

    fn add(
        &mut self,
        code: &MovedCode,
        block: u16,
        delta: u32,
        watch: &mut CodeWatch,
    ) -> (u16, u32) {
        let b = &code.blocks[block as usize];
        let start = b.base.wrapping_add(delta);
        let end = start.wrapping_add(b.len());
        for &(i, ..) in b.words {
            if let Some(p) = phys(start.wrapping_add(i as u32 * 4)) {
                watch.watch(p as u32);
            }
        }
        let cpu_pages = (start >> PAGE_BITS)..=((end - 1) >> PAGE_BITS);
        let pages = cpu_pages
            .clone()
            .filter_map(|page| phys(page << PAGE_BITS))
            .map(|p| (p >> PAGE_BITS, watch.generation[p >> PAGE_BITS]))
            .collect();
        let inst = Instance {
            block,
            delta,
            start,
            end,
            pages,
        };
        let id = match self.free.pop() {
            Some(id) => {
                self.instances[id] = inst;
                id
            }
            None => {
                self.instances.push(inst);
                self.instances.len() - 1
            }
        };
        for page in cpu_pages {
            self.by_page.entry(page).or_default().push(id);
        }
        (block, delta)
    }

    fn remove(&mut self, id: usize) {
        let inst = &self.instances[id];
        for page in (inst.start >> PAGE_BITS)..=((inst.end - 1) >> PAGE_BITS) {
            if let Some(ids) = self.by_page.get_mut(&page) {
                ids.retain(|&i| i != id);
            }
        }
        self.free.push(id);
        self.removed += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Words = &'static [(u16, u32, u8, u32)];

    /// Blocks at 0x8010_0000 of `words`, each entered at `entries`.
    fn code(blocks: &[(Words, &[u16])]) -> MovedCode {
        let mut index = Vec::new();
        for (id, &(words, entries)) in blocks.iter().enumerate() {
            for &at in entries {
                let ws: Vec<u32> = (at..)
                    .map_while(|i| words.iter().find(|w| w.0 == i).map(|w| w.1))
                    .take(KEY_WORDS)
                    .collect();
                index.push((key(&ws), id as u16, at));
            }
        }
        index.sort_unstable();
        let blocks: Vec<Block> = blocks
            .iter()
            .map(|&(words, _)| Block {
                base: 0x8010_0000,
                words,
            })
            .collect();
        MovedCode {
            run: |_, _, _, pc| pc,
            blocks: blocks.leak(),
            index: index.leak(),
        }
    }

    fn put(rdram: &mut [u8], addr: u32, words: &[u32]) {
        for (k, w) in words.iter().enumerate() {
            let p = phys(addr + k as u32 * 4).unwrap();
            rdram[p..p + 4].copy_from_slice(&w.to_be_bytes());
        }
    }

    #[test]
    fn finds_a_block_where_it_moved_to() {
        // lui t0 and addiu t0 of an address in it, then two plain words.
        let code = code(&[(
            &[
                (0, 0x3C08_8010, 2, 0x8010_0100),
                (1, 0x2508_0100, 3, 0x8010_0100),
                (2, 0x0085_4821, 0, 0),
                (3, 0x03E0_0008, 0, 0),
            ],
            &[0, 1, 2, 3],
        )]);
        let mut rdram = vec![0u8; RDRAM_SIZE];
        let mut watch = CodeWatch::default();
        let mut found = Found::new(&code);
        // Loaded 0x1_2340 further on, and relocated.
        let at = 0x8011_2340;
        put(
            &mut rdram,
            at,
            &[0x3C08_8011, 0x2508_2440, 0x0085_4821, 0x03E0_0008],
        );
        assert_eq!(
            found.at(&code, &rdram, &mut watch, at + 4),
            Some((0, 0x1_2340))
        );
        // Found again without looking it up; written, it is looked at again.
        assert_eq!(
            found.at(&code, &rdram, &mut watch, at + 8),
            Some((0, 0x1_2340))
        );
        put(&mut rdram, at + 4, &[0x2508_2444]);
        watch.written(phys(at + 4).unwrap() as u32);
        assert_eq!(found.at(&code, &rdram, &mut watch, at + 8), None);
        // Not relocated as the block says: not the block.
        put(&mut rdram, at + 4, &[0x2508_0100]);
        assert_eq!(found.at(&code, &rdram, &mut watch, at), None);
    }

    #[test]
    fn a_block_isnt_found_where_its_jumps_go_elsewhere() {
        // j 8000_0400; nop: from KSEG1, it goes to A000_0400.
        const CODE: Words = &[(0, 0x0800_0100, 0, 0), (1, 0, 0, 0)];
        let code = code(&[(CODE, &[0])]);
        let mut rdram = vec![0u8; RDRAM_SIZE];
        let mut watch = CodeWatch::default();
        let mut found = Found::new(&code);
        put(&mut rdram, 0x8010_0000, &[0x0800_0100, 0]);
        let mut at = |pc| found.at(&code, &rdram, &mut watch, pc);
        assert_eq!(at(0xA010_0000), None);
        assert_eq!(at(0x8010_0000), Some((0, 0)));
    }

    #[test]
    fn a_block_gone_is_not_taken_for_the_one_kept_in_its_place() {
        const A: [u32; 2] = [0x2408_0001, 0x2408_0002];
        const B: [u32; 2] = [0x2408_0003, 0x2408_0004];
        let code = code(&[
            (&[(0, A[0], 0, 0), (1, A[1], 0, 0)], &[0, 1]),
            (&[(0, B[0], 0, 0), (1, B[1], 0, 0)], &[0, 1]),
        ]);
        let mut rdram = vec![0u8; RDRAM_SIZE];
        let mut watch = CodeWatch::default();
        let mut found = Found::new(&code);
        let (a, b) = (0x8011_0000, 0x8012_0000);
        put(&mut rdram, a, &A);
        for _ in 0..3 {
            let at = found.at(&code, &rdram, &mut watch, a);
            assert_eq!(at, Some((0, 0x1_0000)));
        }
        // Only its first word is left, which was looked up.
        put(&mut rdram, a + 4, &[0]);
        watch.written(phys(a + 4).unwrap() as u32);
        assert_eq!(found.at(&code, &rdram, &mut watch, a + 4), None);
        put(&mut rdram, b, &B);
        let at = found.at(&code, &rdram, &mut watch, b);
        assert_eq!(at, Some((1, 0x2_0000)));
        assert_eq!(found.at(&code, &rdram, &mut watch, a), None);
    }

    #[test]
    fn a_block_loaded_after_its_start_is_found_later() {
        const CODE: Words = &[
            (0, 0x2408_0001, 0, 0),
            (1, 0x2408_0002, 0, 0),
            (2, 0x2408_0003, 0, 0),
            (3, 0x2408_0004, 0, 0),
            (4, 0x2408_0005, 0, 0),
        ];
        let code = code(&[(CODE, &[0, 1, 2, 3, 4])]);
        let mut rdram = vec![0u8; RDRAM_SIZE];
        let mut watch = CodeWatch::default();
        let mut found = Found::new(&code);
        let at = 0x8011_0000;
        let words: Vec<u32> = CODE.iter().map(|w| w.1).collect();
        // Other code: looked up again as soon as a word there changes.
        assert_eq!(found.at(&code, &rdram, &mut watch, at), None);
        put(&mut rdram, at, &words[..4]);
        assert_eq!(found.at(&code, &rdram, &mut watch, at), None);
        // The last word isn't among those looked at.
        put(&mut rdram, at, &words);
        let tries = (1..=RETRY as u32 + 1)
            .find(|_| found.at(&code, &rdram, &mut watch, at).is_some())
            .unwrap();
        assert_eq!(tries, RETRY as u32 + 1);
        assert_eq!(found.at(&code, &rdram, &mut watch, at), Some((0, 0x1_0000)));
    }

    #[test]
    fn code_in_a_blocks_gap_is_found_in_another() {
        const A: u32 = 0x2408_0001;
        const B: u32 = 0x2408_0002;
        const C: u32 = 0x1000_0003;
        const D: u32 = 0x2408_0004;
        const E: u32 = 0x2408_0005;
        // The first block has a gap at 1, and 3 only as the delay slot of 2.
        // The second has both.
        let code = code(&[
            (&[(0, A, 0, 0), (2, C, 0, 0), (3, D, 0, 0)], &[0, 2]),
            (&[(1, B, 0, 0), (2, C, 0, 0), (3, D, 0, 0)], &[1, 2, 3]),
        ]);
        let mut rdram = vec![0u8; RDRAM_SIZE];
        let mut watch = CodeWatch::default();
        let mut found = Found::new(&code);
        let at = 0x8011_0000;
        put(&mut rdram, at, &[A, B, C, D]);
        let mut block = |rdram: &[u8], watch: &mut CodeWatch, word: u32| {
            found
                .at(&code, rdram, watch, at + word * 4)
                .map(|(block, _)| block)
        };
        assert_eq!(block(&rdram, &mut watch, 0), Some(0));
        assert_eq!(block(&rdram, &mut watch, 1), Some(1));
        assert_eq!(block(&rdram, &mut watch, 3), Some(1));
        assert_eq!(block(&rdram, &mut watch, 0), Some(0));
        // Other code in the gap: the first block is still there.
        put(&mut rdram, at + 4, &[E]);
        watch.written(phys(at + 4).unwrap() as u32);
        assert_eq!(block(&rdram, &mut watch, 1), None);
        assert_eq!(block(&rdram, &mut watch, 0), Some(0));
        assert_eq!(block(&rdram, &mut watch, 2), Some(0));
    }
}
