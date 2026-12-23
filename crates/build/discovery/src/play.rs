//! What play shows about a game's code.
//!
//! Modules note every instruction they run through their interpreter (their
//! misses, `hoist_core::files`), and some keep the pages of RAM it ran from.
//! That finds code analysis alone cannot (code reached only through computed
//! jumps, code loaded into RAM) and checks that discovery found everything.
//! This module holds the parts every console shares: what play showed, how
//! it compares with a [`CodeMap`], and the routines code ran in RAM.

use crate::{CodeMap, Loc, Platform, RAM_SPACE};
use hoist_ir::{Exit, Inst};
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashSet};

/// RAM as it was while code ran from it: its bytes from `base`, and the
/// addresses (as the CPU ran them) of the instructions run while it held them,
/// sorted.
#[derive(Debug, Clone)]
pub struct RamImage {
    pub base: u32,
    pub bytes: Vec<u8>,
    pub ran: Vec<u32>,
}

/// Code that runs from RAM, with the bytes it is compiled from, for
/// consoles that compile it a routine at a time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RamRoutine {
    /// What else decides how the bytes decode, as the console numbers it:
    /// the CPU's mode on the Super NES, else 0.
    pub space: u16,
    pub addr: u32,
    pub bytes: Vec<u8>,
}

impl RamRoutine {
    /// Most routines compiled to start at one place.
    pub const VERSIONS: usize = 8;

    /// Decode the routine front to back. Bytes past its end read as `fill`.
    pub fn lift(
        &self,
        fill: u8,
        lift: impl Fn(u32, &mut dyn FnMut(u32) -> u8) -> Inst,
    ) -> Vec<Inst> {
        let end = self.addr + self.bytes.len() as u32;
        let mut items = Vec::new();
        let mut a = self.addr;
        while a < end {
            let mut fetch = |x: u32| -> u8 {
                self.bytes
                    .get((x as usize).wrapping_sub(self.addr as usize))
                    .copied()
                    .unwrap_or(fill)
            };
            let inst = lift(a, &mut fetch);
            a = inst.next_addr();
            items.push(inst);
        }
        items
    }

    /// The routines code ran in RAM as `images` held it: each run of
    /// instructions that ran in the same space at most `max_inst` bytes apart
    /// (the longest an instruction can be), cut after the last of them, as
    /// what follows may be data. An image's `ran` holds the space above each
    /// 24-bit address. `lift` decodes a routine.
    ///
    /// A copy of a page shows only the code that ran while it was kept, so
    /// copies of the same code differ in how much of it they show: a routine
    /// is left out when a longer one has all of it, and its own copy holds
    /// that one too. Where more than [`RamRoutine::VERSIONS`] routines still
    /// start at one place (in one space), the code there rewrites itself:
    /// only the instructions they agree on are listed, so the ones that
    /// change run on the interpreter rather than through a long list of checks.
    pub fn found(
        images: &[RamImage],
        max_inst: u32,
        lift: impl Fn(&RamRoutine) -> Vec<Inst>,
    ) -> Vec<RamRoutine> {
        let mut found: Vec<Seen> = Vec::new();
        for image in images {
            // By space, then address.
            let mut ran = image.ran.clone();
            ran.sort_unstable();
            ran.dedup();
            let apart = |a: &u32, b: &u32| a >> 24 == b >> 24 && b - a <= max_inst;
            for run in ran.chunk_by(apart) {
                let (start, last) = (run[0], run[run.len() - 1]);
                let from = start as usize & 0xFF_FFFF;
                let to = (last & 0xFF_FFFF).wrapping_add(max_inst);
                let end = to.min(image.base + image.bytes.len() as u32);
                let Some(routine) = image.routine((start >> 24) as u16, from as u32, end) else {
                    continue;
                };
                let mut insts = lift(&routine);
                let last = last & 0xFF_FFFF;
                let end = insts
                    .iter()
                    .find(|inst| inst.addr == last)
                    .map_or(last + 1, |inst| inst.next_addr());
                insts.retain(|inst| inst.addr <= last);
                found.push(Seen {
                    routine: routine.part(from as u32, end),
                    insts,
                    image,
                });
            }
        }
        let mut found = longest(found, &lift);
        for rewritten in crowded(&found) {
            let (group, mut rest): (Vec<Seen>, Vec<Seen>) =
                found.into_iter().partition(|s| s.place() == rewritten);
            rest.extend(agreed(&group));
            found = rest;
        }
        let mut found = longest(found, &lift);
        for rewritten in crowded(&found) {
            found.retain(|s| s.place() != rewritten);
        }
        found.sort_by_key(|s| (s.place(), Reverse(s.routine.bytes.len())));
        found.into_iter().map(|s| s.routine).collect()
    }

    /// The part of it from `start` to `end`.
    fn part(&self, start: u32, end: u32) -> RamRoutine {
        let at = |a: u32| ((a - self.addr) as usize).min(self.bytes.len());
        RamRoutine {
            space: self.space,
            addr: start,
            bytes: self.bytes[at(start)..at(end)].to_vec(),
        }
    }

    fn end(&self) -> u32 {
        self.addr + self.bytes.len() as u32
    }
}

impl RamImage {
    /// The code from `start` to `end`, if the image has all of it.
    fn routine(&self, space: u16, start: u32, end: u32) -> Option<RamRoutine> {
        let at = |a: u32| a.checked_sub(self.base).map(|o| o as usize);
        let bytes = self.bytes.get(at(start)?..at(end)?)?;
        Some(RamRoutine {
            space,
            addr: start,
            bytes: bytes.to_vec(),
        })
    }
}

/// A routine as one copy of its page showed it, decoded.
struct Seen<'a> {
    routine: RamRoutine,
    insts: Vec<Inst>,
    image: &'a RamImage,
}

impl Seen<'_> {
    fn place(&self) -> (u16, u32) {
        (self.routine.space, self.routine.addr)
    }

    /// Its instruction at `addr`.
    fn at(&self, addr: u32) -> Option<&Inst> {
        let i = self.insts.binary_search_by_key(&addr, |i| i.addr).ok()?;
        Some(&self.insts[i])
    }

    /// Whether `other`'s code has all of its, and is in its copy of the page.
    fn within(&self, other: &Seen, lift: impl Fn(&RamRoutine) -> Vec<Inst>) -> bool {
        let (r, o) = (&self.routine, &other.routine);
        if r.space != o.space || o.addr > r.addr || o.end() < r.end() || other.at(r.addr).is_none()
        {
            return false;
        }
        self.image
            .routine(o.space, o.addr, o.end())
            .is_some_and(|here| {
                let here = lift(&here);
                here.len() == other.insts.len()
                    && here.iter().zip(&other.insts).all(|(a, b)| same(a, b))
            })
    }
}

/// Whether `a` and `b` compile to the same code. Bytes that are read as the
/// code runs, such as operands a routine patches, can differ.
fn same(a: &Inst, b: &Inst) -> bool {
    let key = |i: &Inst| (i.addr, i.len, i.cycles, i.exit.clone());
    key(a) == key(b) && a.ops == b.ops
}

/// The routines of `seen` that aren't within another.
fn longest<'a>(mut seen: Vec<Seen<'a>>, lift: impl Fn(&RamRoutine) -> Vec<Inst>) -> Vec<Seen<'a>> {
    seen.sort_by_key(|s| Reverse(s.routine.bytes.len()));
    let mut out: Vec<Seen> = Vec::new();
    for s in seen {
        if !out.iter().any(|o| s.within(o, &lift)) {
            out.push(s);
        }
    }
    out
}

/// Where more than [`RamRoutine::VERSIONS`] routines start.
fn crowded(seen: &[Seen]) -> Vec<(u16, u32)> {
    let mut count: BTreeMap<(u16, u32), usize> = BTreeMap::new();
    for s in seen {
        *count.entry(s.place()).or_default() += 1;
    }
    count.retain(|_, &mut n| n > RamRoutine::VERSIONS);
    count.into_keys().collect()
}

/// The parts of the longest of `versions` where all that reach them have the
/// same instructions.
fn agreed<'a>(versions: &[Seen<'a>]) -> Vec<Seen<'a>> {
    let Some(long) = versions.iter().max_by_key(|s| s.routine.bytes.len()) else {
        return Vec::new();
    };
    let agree = |i: &Inst| {
        versions
            .iter()
            .filter(|v| i.addr < v.routine.end())
            .all(|v| v.at(i.addr).is_some_and(|j| same(i, j)))
    };
    long.insts
        .chunk_by(|a, b| agree(a) == agree(b))
        .filter(|run| agree(&run[0]))
        .map(|run| Seen {
            routine: long
                .routine
                .part(run[0].addr, run[run.len() - 1].next_addr()),
            insts: run.to_vec(),
            image: long.image,
        })
        .collect()
}

/// What play showed: every instruction modules ran through their
/// interpreter, and RAM as code ran from it, from the pages modules kept.
#[derive(Default)]
pub struct Play {
    pub executed: HashSet<Loc>,
    pub images: Vec<RamImage>,
}

/// How much of what ran discovery found.
pub struct Coverage {
    pub executed: usize,
    pub missing: Vec<Loc>,
    pub ram: Vec<Loc>,
}

pub fn coverage(map: &CodeMap, executed: &HashSet<Loc>) -> Coverage {
    let mut missing = Vec::new();
    let mut ram = Vec::new();
    for &loc in executed {
        if loc.space == RAM_SPACE {
            ram.push(loc);
        } else if !map.contains(loc) {
            missing.push(loc);
        }
    }
    missing.sort();
    ram.sort();
    Coverage {
        executed: executed.len(),
        missing,
        ram,
    }
}

/// How much the bytes at a location look like the code a game is known to
/// run: the opcodes of the instructions there, scored against how often the
/// game's own executed code uses each opcode. Data decoded as code is made of
/// opcodes real code rarely uses.
pub struct CodeLikeness {
    /// log2 of each opcode's share of executed code relative to an even share.
    weight: Vec<f64>,
}

impl CodeLikeness {
    pub fn learn<'a, P: Platform>(platform: &P, code: impl IntoIterator<Item = &'a Loc>) -> Self {
        let n = P::OPCODES;
        let mut count = vec![0u32; n];
        let mut total = 0u32;
        for &loc in code {
            if loc.space == RAM_SPACE {
                continue;
            }
            if let Some(k) = platform.opcode(loc) {
                count[k] += 1;
                total += 1;
            }
        }
        let even = 1.0 / n as f64;
        let weight = count
            .iter()
            .map(|&c| ((c as f64 + 0.1) / (total as f64 + 0.1 * n as f64) / even).log2())
            .collect();
        CodeLikeness { weight }
    }

    /// Mean weight of the first instructions along straight-line code from `loc`
    /// (up to 8, stopping after a jump or return).
    pub fn score<P: Platform>(&self, platform: &P, mut loc: Loc) -> f64 {
        let (mut sum, mut n) = (0.0, 0);
        while n < 8 {
            let (Some(k), Some(inst)) = (platform.opcode(loc), platform.lift(loc)) else {
                break;
            };
            sum += self.weight[k];
            n += 1;
            if !matches!(inst.exit, Exit::Next | Exit::Branch { .. }) {
                break;
            }
            loc.addr = inst.next_addr();
        }
        if n == 0 {
            f64::NEG_INFINITY
        } else {
            sum / n as f64
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hoist_ir::{Op, Temp};

    const BASE: u32 = 0xC000;

    /// A made up CPU: opcodes from 0x80 take an operand, which 0x90 and up
    /// read as they run.
    fn lift(r: &RamRoutine) -> Vec<Inst> {
        r.lift(0, |addr, fetch| {
            let op = fetch(addr);
            let len = 1 + (op >= 0x80) as u32;
            let operand = if (0x80..0x90).contains(&op) {
                fetch(addr + 1)
            } else {
                0
            };
            let value = (op as u32) << 8 | operand as u32;
            Inst {
                addr,
                len,
                cycles: 1,
                asm: String::new(),
                ops: vec![Op::Const {
                    dst: Temp(0),
                    value,
                }],
                exit: Exit::Next,
                temps: 1,
            }
        })
    }

    /// A copy of the page holding `code`, of which what is at `ran` ran.
    fn copy(code: &[u8], ran: impl IntoIterator<Item = u32>) -> RamImage {
        let mut bytes = code.to_vec();
        bytes.resize(0x103, 0);
        RamImage {
            base: BASE,
            bytes,
            ran: ran.into_iter().map(|a| BASE + a).collect(),
        }
    }

    /// Each routine found: where it is in the page, and its bytes.
    fn found(images: &[RamImage]) -> Vec<(u32, Vec<u8>)> {
        RamRoutine::found(images, 3, lift)
            .into_iter()
            .map(|r| (r.addr - BASE, r.bytes))
            .collect()
    }

    #[test]
    fn copies_of_the_same_code_make_one_routine() {
        let code: Vec<u8> = (1..=20).collect();
        // Each session ran further into it, or started later.
        let mut images: Vec<_> = (1..=20).map(|n| copy(&code, 0..n)).collect();
        images.extend((1..20).map(|n| copy(&code, n..20)));
        assert_eq!(found(&images), [(0, code)]);
    }

    #[test]
    fn code_beside_code_that_rewrites_itself_is_kept() {
        // An operand that counts, in the middle of what ran.
        let image = |n: u8| copy(&[1, 2, 0x80, n, 3, 4], [0, 1, 2, 4, 5]);
        let images: Vec<_> = (0..16).map(image).collect();
        assert_eq!(found(&images[..8]).len(), 8);
        assert_eq!(found(&images), [(0, vec![1, 2]), (4, vec![3, 4])]);
        // Read as the code runs, it is all the same code.
        let image = |n: u8| copy(&[1, 2, 0x90, n, 3, 4], [0, 1, 2, 4, 5]);
        let images: Vec<_> = (0..16).map(image).collect();
        assert_eq!(found(&images), [(0, vec![1, 2, 0x90, 0, 3, 4])]);
    }

    #[test]
    fn overlays_that_start_alike_are_kept_apart() {
        let images = [
            copy(&[1, 2, 3, 4, 5], 0..5),
            // Only the shared start ran, with other code after it.
            copy(&[1, 2, 3, 9, 9], 0..3),
        ];
        assert_eq!(
            found(&images),
            [(0, vec![1, 2, 3, 4, 5]), (0, vec![1, 2, 3])]
        );
    }

    #[test]
    fn code_that_is_never_the_same_is_not_listed() {
        let images: Vec<_> = (1..=9).map(|n| copy(&[n; 4], 0..4)).collect();
        assert_eq!(found(&images[..8]).len(), 8);
        assert_eq!(found(&images), []);
    }
}
