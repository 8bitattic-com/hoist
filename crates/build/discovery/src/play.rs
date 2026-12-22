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
use std::collections::HashSet;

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
    /// 24-bit address. `lift` decodes a routine. A routine several copies of
    /// a page hold alike is listed once. Where more than
    /// [`RamRoutine::VERSIONS`] routines start at one place (in one space),
    /// the code there rewrites itself: none of them is listed, so it runs on
    /// the interpreter rather than through a long list of checks.
    pub fn found(
        images: &[RamImage],
        max_inst: u32,
        lift: impl Fn(&RamRoutine) -> Vec<Inst>,
    ) -> Vec<RamRoutine> {
        let mut found: Vec<RamRoutine> = Vec::new();
        for image in images {
            // By space, then address.
            let mut ran = image.ran.clone();
            ran.sort_unstable();
            ran.dedup();
            let space = |r: u32| (r >> 24) as u16;
            let mut i = 0;
            while i < ran.len() {
                let here = space(ran[i]);
                let start = ran[i] & 0xFF_FFFF;
                let mut last = start;
                while i < ran.len()
                    && space(ran[i]) == here
                    && ran[i] & 0xFF_FFFF <= last + max_inst
                {
                    last = ran[i] & 0xFF_FFFF;
                    i += 1;
                }
                let from = start.wrapping_sub(image.base) as usize;
                let to = (last.wrapping_sub(image.base) + max_inst) as usize;
                let Some(bytes) = image.bytes.get(from..to.min(image.bytes.len())) else {
                    continue;
                };
                let mut routine = RamRoutine {
                    space: here,
                    addr: start,
                    bytes: bytes.to_vec(),
                };
                let end = lift(&routine)
                    .iter()
                    .find(|inst| inst.addr == last)
                    .map_or(last + 1, |inst| inst.next_addr());
                routine.bytes.truncate((end - start) as usize);
                if !found.contains(&routine) {
                    found.push(routine);
                }
            }
        }
        let versions = |r: &RamRoutine| {
            found
                .iter()
                .filter(|o| o.space == r.space && o.addr == r.addr)
                .count()
        };
        let keep: Vec<bool> = found
            .iter()
            .map(|r| versions(r) <= Self::VERSIONS)
            .collect();
        let mut keep = keep.into_iter();
        found.retain(|_| keep.next().unwrap_or(false));
        found
    }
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
