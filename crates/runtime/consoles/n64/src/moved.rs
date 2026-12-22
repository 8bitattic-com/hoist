//! Code that moves: compiled once, run wherever the game loads it.
//!
//! Games that load code into RAM wherever there is room relocate it there,
//! as a linker would: jumps within it, and the addresses it builds of its
//! own code and data, move with it. A page of compiled code (a
//! [`crate::rec::Variant`]) only matches the bytes it was compiled from at
//! the address they were at, so code moved elsewhere would run on the
//! interpreter. Code that isn't where booting left it is also compiled as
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

use crate::code::PAGE_BITS;
use crate::machine::RDRAM_SIZE;
use crate::rec::{Ctx, SLOTS};
use hoist_isa_vr4300::{Moved, unmoved};
use std::collections::HashMap;

/// Words of code a key covers at most.
pub const KEY_WORDS: usize = 4;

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

/// The blocks found in RDRAM so far.
#[derive(Default)]
pub struct Found {
    instances: Vec<Instance>,
    /// Instances by the CPU's page each spans.
    by_page: HashMap<u32, Vec<usize>>,
    /// Slots of `instances` no longer used.
    free: Vec<usize>,
    /// Blocks last found not to be there, by (block, delta): a word that
    /// differed (its CPU address), and what it held.
    absent: HashMap<(u16, u32), (u32, u32)>,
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

impl Found {
    /// The block holding the code at `pc` (the CPU's), and how far it
    /// moved: one found before, or found now.
    pub fn at(
        &mut self,
        code: &MovedCode,
        rdram: &[u8],
        watch: &mut crate::code::CodeWatch,
        pc: u32,
    ) -> Option<(u16, u32)> {
        if code.blocks.is_empty() {
            return None;
        }
        if let Some(found) = self.known(code, rdram, watch, pc) {
            return Some(found);
        }
        // Look the words at `pc` up, longest key first.
        let mut words = [0u32; KEY_WORDS];
        let mut n = 0;
        while n < KEY_WORDS {
            match read(rdram, pc.wrapping_add(n as u32 * 4)) {
                Some(w) => words[n] = w,
                None => break,
            }
            n += 1;
        }
        for len in (1..=n).rev() {
            let k = key(&words[..len]);
            let first = code.index.partition_point(|e| e.0 < k);
            for &(_, block, at) in code.index[first..].iter().take_while(|e| e.0 == k) {
                let b = &code.blocks[block as usize];
                let delta = pc.wrapping_sub(b.base.wrapping_add(at as u32 * 4));
                if self.check(b, block, delta, rdram) {
                    return Some(self.add(code, block, delta, watch));
                }
            }
        }
        None
    }

    /// An instance holding `pc`, still unwritten (or written but checked
    /// again and unchanged).
    fn known(
        &mut self,
        code: &MovedCode,
        rdram: &[u8],
        watch: &mut crate::code::CodeWatch,
        pc: u32,
    ) -> Option<(u16, u32)> {
        let ids = self.by_page.get(&(pc >> PAGE_BITS))?;
        let id = ids
            .iter()
            .copied()
            .find(|&i| (self.instances[i].start..self.instances[i].end).contains(&pc))?;
        let inst = &self.instances[id];
        let (block, delta) = (inst.block, inst.delta);
        if inst.pages.iter().all(|&(p, g)| watch.generation[p] == g) {
            return Some((block, delta));
        }
        if self.check(&code.blocks[block as usize], block, delta, rdram) {
            let inst = &mut self.instances[id];
            for (p, g) in &mut inst.pages {
                *g = watch.generation[*p];
            }
            return Some((block, delta));
        }
        self.remove(id);
        None
    }

    /// Whether RDRAM holds `b` moved by `delta`.
    fn check(&mut self, b: &Block, block: u16, delta: u32, rdram: &[u8]) -> bool {
        // Not there last time: look at the word that differed first.
        if let Some(&(addr, seen)) = self.absent.get(&(block, delta))
            && read(rdram, addr) == Some(seen)
        {
            return false;
        }
        for &(i, w, kind, addr) in b.words {
            let at = b.base.wrapping_add(i as u32 * 4).wrapping_add(delta);
            let want = Block::moved(kind, addr).word(w, delta);
            match read(rdram, at) {
                Some(have) if have == want => {}
                have => {
                    self.absent
                        .insert((block, delta), (at, have.unwrap_or(!want)));
                    return false;
                }
            }
        }
        self.absent.remove(&(block, delta));
        true
    }

    fn add(
        &mut self,
        code: &MovedCode,
        block: u16,
        delta: u32,
        watch: &mut crate::code::CodeWatch,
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::code::CodeWatch;

    /// A block at 0x8010_0000: lui t0 and addiu t0 of an address in it,
    /// then two plain words.
    fn code() -> MovedCode {
        let words: &'static [(u16, u32, u8, u32)] = &[
            (0, 0x3C08_8010, 2, 0x8010_0100),
            (1, 0x2508_0100, 3, 0x8010_0100),
            (2, 0x0085_4821, 0, 0),
            (3, 0x03E0_0008, 0, 0),
        ];
        let blocks: &'static [Block] = Box::leak(Box::new([Block {
            base: 0x8010_0000,
            words,
        }]));
        let mut index: Vec<(u64, u16, u16)> = (0..4u16)
            .map(|at| {
                let ws: Vec<u32> = words[at as usize..]
                    .iter()
                    .take(KEY_WORDS)
                    .map(|w| w.1)
                    .collect();
                (key(&ws), 0, at)
            })
            .collect();
        index.sort_unstable();
        MovedCode {
            run: |_, _, _, pc| pc,
            blocks,
            index: Box::leak(index.into_boxed_slice()),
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
        let code = code();
        let mut rdram = vec![0u8; RDRAM_SIZE];
        let mut watch = CodeWatch::default();
        let mut found = Found::default();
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
}
