//! What play shows about a game's code.
//!
//! Modules note every instruction they run through their interpreter (their
//! misses, `hoist_core::files`), and some keep the pages of RAM it ran from.
//! That finds code analysis alone cannot (code reached only through computed
//! jumps, code loaded into RAM) and checks that discovery found everything.
//! This module holds the parts every console shares: what play showed, how
//! it compares with a [`CodeMap`], and the routines code ran in RAM.

use crate::{CodeMap, Loc, Platform, RAM_SPACE};
use hoist_core::pages::rewrites_itself;
use hoist_ir::{Exit, Inst};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashSet};

/// RAM as it was while code ran from it: its bytes from `base`, and the
/// addresses (as the CPU ran them) of the instructions run while it held them,
/// sorted.
#[derive(Debug, Clone)]
pub struct RamImage {
    pub base: u32,
    pub bytes: Vec<u8>,
    pub ran: Vec<u32>,
}

impl RamImage {
    /// The space of code in the `k`th image, for consoles that number them:
    /// 0 is what isn't in one, and the last few are free for other uses.
    pub fn space(k: usize) -> u16 {
        const LAST: usize = RAM_SPACE as usize - 16;
        assert!(k < LAST, "over {LAST} copies of RAM hold code");
        k as u16 + 1
    }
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
    /// what follows may be data. A run is cut wherever decoding on from one
    /// instruction that ran would miss the next, as past a byte of data. An
    /// image's `ran` holds the space above each 24-bit address. `lift`
    /// decodes a routine.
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
                let space = (run[0] >> 24) as u16;
                let run: BTreeSet<u32> = run.iter().map(|a| a & 0xFF_FFFF).collect();
                image.decode(space, &run, max_inst, &lift, &mut found);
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

    /// Add the routines of `run`, instructions that ran close together, to
    /// `found`. Each has at least one that no other has, and between them
    /// they have them all: code that jumps into the middle of an instruction
    /// that also ran is a routine of its own.
    fn decode<'a>(
        &'a self,
        space: u16,
        run: &BTreeSet<u32>,
        max_inst: u32,
        lift: impl Fn(&RamRoutine) -> Vec<Inst>,
        found: &mut Vec<Seen<'a>>,
    ) {
        let last = run.last().map_or(0, |a| a + max_inst);
        let end = last.min(self.base + self.bytes.len() as u32);
        let mut decoded: BTreeSet<u32> = BTreeSet::new();
        for &start in run {
            if decoded.contains(&start) {
                continue;
            }
            let Some(routine) = self.routine(space, start, end) else {
                continue;
            };
            let mut insts = lift(&routine);
            // How many there are up to the last that ran.
            let mut len = 0;
            for (i, inst) in insts.iter().enumerate() {
                if decoded.contains(&inst.addr) {
                    break;
                }
                if run.contains(&inst.addr) {
                    len = i + 1;
                } else if run.range(inst.addr..inst.next_addr()).next().is_some() {
                    // Not code: an instruction that ran starts inside it.
                    break;
                }
            }
            insts.truncate(len);
            let Some(last) = insts.last() else {
                continue;
            };
            decoded.extend(insts.iter().map(|i| i.addr));
            found.push(Seen {
                routine: routine.part(start, last.next_addr()),
                insts,
                image: self,
            });
        }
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

/// One copy's instructions on a page, by address: the bytes of each.
type Code = BTreeMap<u32, u64>;

/// `map`'s instructions, less the ones that keep changing in code that
/// rewrites itself, for consoles that compile RAM code a page at a time: one
/// changed word is a page of its own to compile, and to check for as the game
/// runs. Where a page has more than [`RamRoutine::VERSIONS`] versions of such
/// code, only the instructions they agree on are left, and make one page.
/// Other code loaded there, however much, isn't touched.
///
/// `page` is the page a location is on (`None` for ROM), and `word` the word
/// there: an instruction is one, or two with a delay slot.
pub fn settled(
    map: &CodeMap,
    page: impl Fn(Loc) -> Option<u32>,
    word: impl Fn(Loc) -> u32,
) -> CodeMap {
    let mut pages: BTreeMap<u32, BTreeMap<u16, Code>> = BTreeMap::new();
    for (&l, &len) in &map.insts {
        if let Some(p) = page(l) {
            let slot = Loc {
                addr: l.addr.wrapping_add(4),
                ..l
            };
            let slot = if len > 4 { word(slot) } else { 0 };
            let copy = pages.entry(p).or_default().entry(l.space).or_default();
            copy.insert(l.addr, (word(l) as u64) << 32 | slot as u64);
        }
    }
    let mut insts = map.insts.clone();
    for copies in pages.values().filter(|c| c.len() > RamRoutine::VERSIONS) {
        let mut groups: Vec<Versions> = Vec::new();
        for (&space, code) in copies {
            if !groups.iter_mut().any(|g| g.add(space, code)) {
                groups.push(Versions {
                    all: vec![(space, code)],
                    different: vec![code],
                });
            }
        }
        groups.retain(|g| g.different.len() > RamRoutine::VERSIONS);
        for g in groups {
            let mut first = Code::new();
            let mut changing = BTreeSet::new();
            for (&addr, &code) in g.all.iter().flat_map(|(_, c)| *c) {
                if *first.entry(addr).or_insert(code) != code {
                    changing.insert(addr);
                }
            }
            for (space, _) in g.all {
                for &addr in &changing {
                    insts.remove(&Loc { space, addr });
                }
            }
        }
    }
    CodeMap {
        insts,
        ..CodeMap::default()
    }
}

/// The copies of a page that have one piece of code, as it rewrote itself.
struct Versions<'a> {
    /// Each copy's space and code.
    all: Vec<(u16, &'a Code)>,
    /// The ones that aren't the same.
    different: Vec<&'a Code>,
}

impl<'a> Versions<'a> {
    /// Add a copy, if it has this code.
    fn add(&mut self, space: u16, code: &'a Code) -> bool {
        let mut new = true;
        let mut fits = false;
        for v in &self.different {
            let both = code.iter().filter_map(|(a, c)| Some((c, v.get(a)?)));
            let (differ, both) = both.fold((0, 0), |(d, n), (x, y)| (d + (x != y) as usize, n + 1));
            new &= differ > 0;
            fits |= both > 0 && differ == 0 || rewrites_itself(differ, both);
        }
        if fits {
            self.all.push((space, code));
            if new {
                self.different.push(code);
            }
        }
        fits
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
    fn code_after_data_is_a_routine_of_its_own() {
        // A byte of data at 1, which would take the code at 2 as its operand.
        let code = [1, 0x80, 2, 3, 4];
        assert_eq!(
            found(&[copy(&code, [0, 2, 3, 4])]),
            [(0, vec![1]), (2, vec![2, 3, 4])]
        );
        // An instruction that hasn't run yet is no reason to cut.
        let code = [1, 5, 2, 3, 4];
        assert_eq!(
            found(&[copy(&code, [0, 2, 3, 4])]),
            [(0, vec![1, 5, 2, 3, 4])]
        );
    }

    #[test]
    fn code_inside_an_instruction_is_a_routine_of_its_own() {
        // Run from 0, the 2 is an operand; a jump to it runs it as code.
        let code = [1, 0x80, 2, 3, 4];
        let whole = (0, code.to_vec());
        assert_eq!(found(&[copy(&code, 0..5)]), [whole.clone(), (2, vec![2])]);
        // The same seen in two sessions.
        assert_eq!(
            found(&[copy(&code, [0, 1, 3, 4]), copy(&code, [2, 3, 4])]),
            [whole, (2, vec![2, 3, 4])]
        );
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
    #[test]
    fn only_what_changes_in_code_that_rewrites_itself_is_left_out() {
        // Pages of 64 instructions, the last with a delay slot.
        let base = 0x8001_0000;
        let at = |space, i: u32| Loc {
            space,
            addr: base + i * 4,
        };
        // Copy `k` of code `code(k)`, whose word 5 is `counter(k)`.
        let left = |copies: u16, code: fn(u16) -> u32, counter: fn(u16) -> u32| {
            let mut map = CodeMap::default();
            for k in 0..=copies {
                map.insts.extend((0..64).map(|i| (at(k, i), 4)));
                map.insts.insert(at(k, 64), 8);
            }
            let word = |l: Loc| match (l.addr - base) / 4 {
                5 => counter(l.space),
                i => code(l.space) << 16 | i,
            };
            let page = |l: Loc| (l.space != 0).then_some(base);
            let left = settled(&map, page, word).insts;
            // ROM, which is space 0, is never touched.
            assert!((0..65).all(|i| left.contains_key(&at(0, i))));
            map.insts
                .into_keys()
                .filter(|l| !left.contains_key(l))
                .collect::<Vec<Loc>>()
        };
        let n = RamRoutine::VERSIONS as u16;
        // One more version than is compiled, then as many as are.
        let changing: Vec<Loc> = (1..=n + 1).map(|k| at(k, 5)).collect();
        assert_eq!(left(n + 1, |_| 1, |k| k as u32), changing);
        assert_eq!(left(n, |_| 1, |k| k as u32), []);
        // Copies that differ elsewhere aren't more versions.
        assert_eq!(left(40, |_| 1, |k| k as u32 % 4), []);
        // Overlays, some with a counter of their own, are other code.
        assert_eq!(left(40, |k| k as u32, |k| k as u32), []);
        // Two pieces of code that both rewrite themselves.
        let all: Vec<Loc> = (1..=40).map(|k| at(k, 5)).collect();
        assert_eq!(left(40, |k| k as u32 % 2, |k| k as u32), all);
    }
}
