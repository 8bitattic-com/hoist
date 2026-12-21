//! What play shows about a game's code.
//!
//! A build replays the test host's recordings through the interpreter and
//! records every instruction that ran. That finds code analysis alone cannot
//! (code reached only through computed jumps, code copied to RAM) and checks
//! that discovery found everything. This module holds the parts every
//! console shares: the trace a replay leaves, and how a trace compares
//! with a [`CodeMap`]. Recordings themselves are `hoist_core::files`.

use crate::{CodeMap, Loc, Platform, RAM_SPACE};
use hoist_ir::{Exit, Inst};
use std::collections::HashSet;

/// What a game ran during play.
pub struct Trace {
    pub executed: HashSet<Loc>,
    /// Code run from RAM, with the bytes there at the end of the run.
    pub ram_code: Vec<RamRoutine>,
    /// Why the game stopped before the recording ended, if it did (the trace
    /// covers play up to there).
    pub stopped: Option<String>,
    /// 16-bit values read from ROM as data: `(where, value)`.
    pub rom_words: HashSet<(Loc, u16)>,
    /// RAM as code ran from it, for consoles that compile code in RAM from
    /// snapshots rather than from [`RamRoutine`]s.
    pub images: Vec<RamImage>,
}

/// RAM as it was while code ran from it: its bytes from `base`, and the
/// addresses (as the CPU ran them) of the instructions run while it held them,
/// sorted.
#[derive(Debug, Clone)]
pub struct RamImage {
    pub base: u32,
    pub bytes: Vec<u8>,
    pub ran: Vec<u32>,
}

impl Trace {
    /// Build a trace from what the interpreter recorded: `ran` holds every
    /// instruction run, `rom_words` the 16-bit values read from ROM. Code
    /// run in RAM is grouped into routines: a gap of up to `max_inst` bytes
    /// stays in one routine, which takes `max_inst` bytes past its last
    /// instruction (the longest an instruction can be), read with `peek`.
    pub fn collect(
        ran: HashSet<Loc>,
        rom_words: HashSet<(Loc, u16)>,
        max_inst: u16,
        mut peek: impl FnMut(u16) -> u8,
    ) -> Trace {
        let mut ram: Vec<u16> = ran
            .iter()
            .filter(|l| l.space == RAM_SPACE)
            .map(|l| l.addr as u16)
            .collect();
        ram.sort_unstable();
        let mut ram_code = Vec::new();
        let mut i = 0;
        while i < ram.len() {
            let start = ram[i];
            let mut end = start;
            while i < ram.len() && ram[i] <= end.saturating_add(max_inst) {
                end = ram[i];
                i += 1;
            }
            let len = (end - start) as usize + max_inst as usize;
            let bytes = (0..len)
                .map(|k| peek(start.wrapping_add(k as u16)))
                .collect();
            ram_code.push(RamRoutine { addr: start, bytes });
        }
        Trace {
            executed: ran,
            ram_code,
            stopped: None,
            rom_words,
            images: Vec::new(),
        }
    }
}

/// Code that runs from RAM, with the bytes it is compiled from.
#[derive(Debug, Clone)]
pub struct RamRoutine {
    pub addr: u16,
    pub bytes: Vec<u8>,
}

impl RamRoutine {
    /// Decode the routine front to back. Bytes past its end read as `fill`.
    pub fn lift(
        &self,
        fill: u8,
        lift: impl Fn(u32, &mut dyn FnMut(u32) -> u8) -> Inst,
    ) -> Vec<Inst> {
        let end = self.addr as u32 + self.bytes.len() as u32;
        let mut items = Vec::new();
        let mut a = self.addr as u32;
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
}

/// What play saw, for finding jump tables: every instruction run, and the
/// 16-bit values read from ROM as data, as `(where, value)`; and RAM as code
/// ran from it ([`Trace::images`]).
#[derive(Default)]
pub struct Play {
    pub executed: HashSet<Loc>,
    pub rom_words: HashSet<(Loc, u16)>,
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

/// Least [`CodeLikeness::score`] for an entry of a jump table seen in use to
/// count as code. On Pokemon Yellow, measured against its disassembly, every
/// real entry scored above 1, and most data read as entries below.
pub const CODE_LIKENESS_MIN: f64 = 1.0;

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
