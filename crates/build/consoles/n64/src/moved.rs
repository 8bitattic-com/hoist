//! Moved code ([`hoist_n64::moved`]): which code the build compiles to run
//! wherever the game loads it, in which blocks, and how each word of a
//! block moves.
//!
//! Code stays fixed when booting left it at its address and every copy of
//! its page has it there: the game's own code, loaded once. Anything else
//! (code play loaded into memory used for other things too) is compiled as
//! blocks: runs of one copy's code, split where it has gaps.
//!
//! How a block's words move is worked out from the code alone, as a
//! linker's relocations would move them: a jump to an address near the
//! block moves with it, and so does an address built with `LUI` and an
//! immediate (`ADDIU`, a load or a store) that lands near it. "Near" is
//! within [`NEAR`] of the block, which covers the rest of its code and
//! its data. Nothing depends on getting this right: where the block was
//! compiled, its code is the same either way, and elsewhere it only runs
//! where memory holds its words moved exactly as worked out.

use crate::discovery::{PagePlatform, is_imem};
use hoist_discovery::play::RamImage;
use hoist_discovery::{CodeMap, Loc, Platform};
use hoist_ir::Inst;
use hoist_isa_vr4300::{self as isa, Moved};
use hoist_n64::code::mapped;
use hoist_n64::cpu::is_idle_loop;
use hoist_n64::moved::{KEY_WORDS, key};
use std::collections::{BTreeMap, HashMap};

/// How far from a block an address may be and still move with it.
const NEAR: u32 = 0x1_0000;

/// A gap in a copy's code, in bytes, that splits it into two blocks.
const GAP: u32 = 32;

/// Instructions looked back over for the `LUI` an immediate adds to.
const PAIR_REACH: usize = 64;

/// A block of one copy's code.
pub struct Block {
    pub base: u32,
    /// Each word, by address, and how it moves.
    pub words: BTreeMap<u32, (u32, Moved)>,
    pub insts: Vec<Inst>,
}

impl Block {
    /// Whether `other` is this block moved by some distance.
    fn moves_to(&self, other: &Block) -> bool {
        let delta = other.base.wrapping_sub(self.base);
        self.words.len() == other.words.len()
            && self
                .words
                .iter()
                .zip(&other.words)
                .all(|((&a, &(w, m)), (&b, &(v, _)))| {
                    b.wrapping_sub(a) == delta && m.word(w, delta) == v
                })
    }

    /// The index entries of the block numbered `id`: (key, block, word
    /// index) for each instruction.
    pub fn index(&self, id: u16) -> Vec<(u64, u16, u16)> {
        self.insts
            .iter()
            .map(|inst| {
                let words: Vec<u32> = (0..KEY_WORDS as u32)
                    .map_while(|i| self.words.get(&(inst.addr + i * 4)).map(|&(w, _)| w))
                    .collect();
                (key(&words), id, ((inst.addr - self.base) / 4) as u16)
            })
            .collect()
    }
}

/// The 8 bytes of code at `addr` in `image`.
fn code_at(image: &RamImage, addr: u32) -> Option<&[u8]> {
    let off = addr.wrapping_sub(image.base) as usize;
    image.bytes.get(off..off + 8)
}

/// Which code stays where it is: for copy `k` and an address in it,
/// whether booting (the first `boot` copies) left the same code there,
/// and every copy of the page has it. Code the TLB maps always does: it
/// moves in RDRAM, not from its address.
pub fn fixed(images: &[RamImage], boot: usize) -> impl Fn(usize, u32) -> bool + '_ {
    let mut by_page: HashMap<u32, Vec<usize>> = HashMap::new();
    for (k, image) in images.iter().enumerate() {
        by_page.entry(image.base).or_default().push(k);
    }
    move |k: usize, addr: u32| {
        let image = &images[k];
        let code = code_at(image, addr);
        let copies = &by_page[&image.base];
        mapped(addr)
            || copies.iter().any(|&j| j < boot)
                && copies.iter().all(|&j| {
                    let other = code_at(&images[j], addr);
                    other.is_none() || other == code
                })
    }
}

/// The general registers word `w` writes, a bit each; all of them when
/// it isn't plain.
fn writes(w: u32) -> u32 {
    let (op, rs, rt, rd) = (w >> 26, (w >> 21) & 31, (w >> 16) & 31, (w >> 11) & 31);
    let reg = |r: u32| 1u32 << r & !1;
    match op {
        0x00 => match w & 63 {
            0x08 | 0x0C | 0x0D | 0x0F | 0x11 | 0x13 | 0x18..=0x1F | 0x30..=0x36 => 0,
            _ => reg(rd),
        },
        0x01 if rt & 0x10 != 0 => reg(31),
        0x01 | 0x02 | 0x04..=0x07 | 0x14..=0x17 => 0,
        0x03 => reg(31),
        0x08..=0x0F | 0x18..=0x1B | 0x20..=0x27 | 0x30 | 0x34 | 0x37 | 0x38 | 0x3C => reg(rt),
        0x10 | 0x11 if rs <= 2 => reg(rt),
        0x10..=0x12 => 0,
        0x28..=0x2F | 0x31 | 0x35 | 0x39 | 0x3D | 0x3F => 0,
        _ => !0,
    }
}

/// How each of a block's words (by address) moves.
fn moves(words: &BTreeMap<u32, u32>) -> BTreeMap<u32, Moved> {
    let (Some((&start, _)), Some((&last, _))) = (words.first_key_value(), words.last_key_value())
    else {
        return BTreeMap::new();
    };
    let near = |a: u32| a >= start.saturating_sub(NEAR) && a < last.saturating_add(4 + NEAR);
    let mut out = BTreeMap::new();
    for (&a, &w) in words {
        let op = w >> 26;
        if op == 0x02 || op == 0x03 {
            let target = (a.wrapping_add(4) & 0xF000_0000) | (w & 0x03FF_FFFF) << 2;
            if near(target) {
                out.insert(a, Moved::Jump);
            }
            continue;
        }
        // An immediate added to a register an `LUI` set.
        if op != 0x09 && !(0x20..=0x3F).contains(&op) {
            continue;
        }
        let base = (w >> 21) & 31;
        if base == 0 {
            continue;
        }
        let mut at = a;
        for _ in 0..PAIR_REACH {
            at = at.wrapping_sub(4);
            let Some(&prev) = words.get(&at) else { break };
            if prev >> 26 == 0x0F && (prev >> 16) & 31 == base {
                let addr = (prev << 16).wrapping_add(w as u16 as i16 as i32 as u32);
                if near(addr) {
                    out.insert(a, Moved::Lo(addr));
                    out.entry(at).or_insert(Moved::Hi(addr));
                }
                break;
            }
            if writes(prev) & (1 << base) != 0 {
                break;
            }
        }
    }
    out
}

/// The blocks of the code found that moves (`fixed` says what doesn't),
/// leaving out blocks that are another moved, and idle loops (which the
/// dispatcher runs).
pub fn blocks(
    images: &[RamImage],
    map: &CodeMap,
    fixed: &dyn Fn(usize, u32) -> bool,
) -> Vec<Block> {
    let mut by_space: BTreeMap<u16, Vec<u32>> = BTreeMap::new();
    for l in map.insts.keys().filter(|l| l.space != 0) {
        let k = l.space as usize - 1;
        if !is_imem(&images[k]) && !fixed(k, l.addr) {
            by_space.entry(l.space).or_default().push(l.addr);
        }
    }
    let mut out: Vec<Block> = Vec::new();
    // Blocks by their length and first words without what moves: where
    // one that is another moved would be.
    let mut alike: HashMap<(usize, u64), Vec<usize>> = HashMap::new();
    for (space, addrs) in by_space {
        let k = space as usize - 1;
        let image = &images[k];
        let p = PagePlatform::new(image, space);
        // Runs of code, with the words each covers.
        let mut runs: Vec<BTreeMap<u32, u32>> = Vec::new();
        let mut runs_insts: Vec<Vec<u32>> = Vec::new();
        let mut end = 0u32;
        for addr in addrs {
            let Some(inst) = p.lift(Loc { space, addr }) else {
                continue;
            };
            if runs.is_empty() || addr > end.saturating_add(GAP) {
                runs.push(BTreeMap::new());
                runs_insts.push(Vec::new());
            }
            let run = runs.last_mut().expect("a run");
            for o in (0..inst.len).step_by(4) {
                if let Some(w) = p.word(Loc {
                    space,
                    addr: addr + o,
                }) {
                    run.insert(addr + o, w);
                }
            }
            runs_insts.last_mut().expect("a run").push(addr);
            end = end.max(addr + inst.len);
        }
        for (words, insts) in runs.into_iter().zip(runs_insts) {
            let moved = moves(&words);
            let field = |a: u32| moved.get(&a).copied().unwrap_or(Moved::Fixed);
            let fetch = |a: u32| {
                let w = words.get(&(a & !3)).copied().unwrap_or(0);
                (w >> (24 - 8 * (a & 3))) as u8
            };
            let insts: Vec<Inst> = insts
                .into_iter()
                .filter(|&a| {
                    let w = |a| words.get(&a).copied().unwrap_or(0) as u64;
                    !is_idle_loop(a, w(a) << 32 | w(a + 4))
                })
                .map(|a| isa::lift_moved(a, &mut |x| fetch(x), &field))
                .collect();
            if insts.is_empty() {
                continue;
            }
            let block = Block {
                base: *words.keys().next().expect("a word"),
                words: words.iter().map(|(&a, &w)| (a, (w, field(a)))).collect(),
                insts,
            };
            let first: Vec<u32> = block
                .words
                .values()
                .take(KEY_WORDS)
                .map(|&(w, _)| w)
                .collect();
            let same = alike.entry((block.words.len(), key(&first))).or_default();
            if !same.iter().any(|&i| out[i].moves_to(&block)) {
                same.push(out.len());
                out.push(block);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn i(op: u32, rs: u32, rt: u32, imm: u16) -> u32 {
        op << 26 | rs << 21 | rt << 16 | imm as u32
    }

    #[test]
    fn addresses_and_jumps_near_the_block_move() {
        let base = 0x8020_0000u32;
        let words: BTreeMap<u32, u32> = [
            // lui t0, %hi(data); addu t1, a0, a1; lw t2, %lo(data)(t0)
            i(0x0F, 0, 8, 0x8020),
            0x0085_4821,
            i(0x23, 8, 10, 0x1000),
            // lui t3, %hi(far); addiu t3, t3, %lo(far): far from the block.
            i(0x0F, 0, 11, 0x8001),
            i(0x09, 11, 11, 0x0010),
            // jal to the block, then to far away code.
            0x0C00_0000 | (base + 0x100) >> 2 & 0x03FF_FFFF,
            0,
            0x0C00_0000 | 0x8002_0000u32 >> 2 & 0x03FF_FFFF,
            0,
            // lui a0; addiu a0, a0 with a0 written in between: no pair.
            i(0x0F, 0, 4, 0x8020),
            0x0085_2021,
            i(0x09, 4, 4, 0x0040),
        ]
        .iter()
        .enumerate()
        .map(|(k, &w)| (base + k as u32 * 4, w))
        .collect();
        let m = moves(&words);
        assert_eq!(m.get(&base), Some(&Moved::Hi(0x8020_1000)));
        assert_eq!(m.get(&(base + 8)), Some(&Moved::Lo(0x8020_1000)));
        assert_eq!(m.get(&(base + 12)), None);
        assert_eq!(m.get(&(base + 16)), None);
        assert_eq!(m.get(&(base + 20)), Some(&Moved::Jump));
        assert_eq!(m.get(&(base + 28)), None);
        assert_eq!(m.get(&(base + 36)), None);
        assert_eq!(m.get(&(base + 44)), None);
        // Where it was compiled, each word stays as it is.
        for (a, f) in &m {
            assert_eq!(f.word(words[a], 0), words[a]);
        }
    }

    #[test]
    fn code_the_tlb_maps_stays_at_its_address() {
        let image = |base: u32, first: u8| RamImage {
            base,
            bytes: (0..0x1004)
                .map(|i| if i < 4 { first } else { 0x24 })
                .collect(),
            ran: vec![base],
        };
        // Copies play kept, none from booting, with other code in each.
        for (base, stays) in [(0x7F00_2000, true), (0x8020_0000, false)] {
            let images = [image(base, 1), image(base, 2)];
            assert_eq!(fixed(&images, 0)(0, base), stays);
            // A delay slot on the next page, which could be any page.
            let p = PagePlatform::new(&images[0], 1);
            let next = Loc {
                space: 1,
                addr: base + 0x1000,
            };
            assert_eq!(p.word(next).is_none(), stays);
        }
    }
}
