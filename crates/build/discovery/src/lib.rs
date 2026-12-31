//! Console-agnostic code discovery.
//!
//! Finds every instruction a game can execute, ahead of time, so the code generator
//! can compile all of it. The driver walks the IR: it follows fall-through
//! and direct jumps and calls, tracks constant register values within a
//! function to resolve targets, and asks the platform (through [`Platform`])
//! how CPU addresses map to code locations, for example which ROM bank.
//!
//! Discovery over-approximates on purpose: compiling something that is never
//! run costs only space, while code it misses runs through the module's
//! interpreter, which costs speed.

pub mod eval;
pub mod play;

use hoist_ir::{Exit, Inst, JumpKind};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;

pub use hoist_core::{Loc, RAM_SPACE};

/// Why a location was considered code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Origin {
    /// A hardware entry point (reset, interrupt vectors).
    Entry,
    /// Named as code, by a label for one, but not certain to be.
    Symbol,
    /// Play ran it.
    Played,
    /// An entry of a jump table found by a platform heuristic.
    Table,
}

/// Abstract machine state carried along control flow.
pub trait State: Clone + PartialEq + fmt::Debug {
    /// Combine two states reaching the same location. Returns true if `self` changed.
    fn merge(&mut self, other: &Self) -> bool;
}

/// Keep only what is known on both sides, and the same. Returns true if `mine`
/// changed.
pub fn agree<T: PartialEq>(mine: &mut [Option<T>], other: &[Option<T>]) -> bool {
    let mut changed = false;
    for (a, b) in mine.iter_mut().zip(other) {
        if a.is_some() && a != b {
            *a = None;
            changed = true;
        }
    }
    changed
}

/// What a platform tells the driver.
pub trait Platform {
    type State: State;

    /// Lift the instruction at `loc`, or `None` if there is no code there (out of range).
    fn lift(&self, loc: Loc) -> Option<Inst>;

    /// Whether games have instructions such as the one at `loc`. One they
    /// hardly ever have is a sign of data ([`Discovery::plausible`]).
    fn likely(&self, _loc: Loc) -> bool {
        true
    }

    /// The state at an entry point or seed.
    fn seed_state(&self, loc: Loc) -> Self::State;

    /// Run the instruction's effects on `state` (register constants, bank
    /// switches). Returns its jump or call target, when that is a known
    /// constant.
    fn transfer(&self, loc: Loc, inst: &Inst, state: &mut Self::State) -> Option<u32>;

    /// Map a CPU address reached from `from` to a code location, given the state.
    fn locate(&self, from: Loc, addr: u32, state: &Self::State) -> Option<Loc>;

    /// State at the instruction after a call returns.
    fn after_call(&self, call_site: Loc, callee: Option<Loc>, before: &Self::State) -> Self::State;

    /// Where execution continues after the instruction at `loc` falls
    /// through to CPU address `addr`, in the state it leaves. By default,
    /// the same space; platforms whose banks are smaller than the code that
    /// crosses them, or whose instructions decode by the state, override it.
    fn fall(&self, loc: Loc, addr: u32, _state: &Self::State) -> Option<Loc> {
        Some(Loc {
            space: loc.space,
            addr,
        })
    }

    /// Where straight-line code carries on after `inst` at `loc`, when a
    /// seed is checked for being code ([`Discovery::plausible`]); `None`
    /// when that cannot be told. By default the next address in the same
    /// space; platforms whose instructions change how the next ones decode
    /// override it.
    fn straight_on(&self, loc: Loc, inst: &Inst) -> Option<Loc> {
        Some(Loc {
            space: loc.space,
            addr: inst.next_addr(),
        })
    }
}

/// A transfer whose target could not be computed statically.
#[derive(Debug, PartialEq, Eq)]
pub struct IndirectSite {
    pub loc: Loc,
    pub kind: JumpKind,
}

/// Everything discovery found.
#[derive(Debug, Default)]
pub struct CodeMap {
    /// Every instruction found, with its length.
    pub insts: BTreeMap<Loc, u32>,
    /// Locations that start a function (call targets, entries, seeds).
    pub functions: BTreeSet<Loc>,
    /// Indirect jumps and calls (returns excluded).
    pub indirect: Vec<IndirectSite>,
    /// Direct targets whose location could not be determined (for example an
    /// unknown ROM bank), with the site that jumps there.
    pub unresolved: Vec<(Loc, u32)>,
    /// Seeds rejected because they decode to an illegal instruction.
    pub rejected_seeds: Vec<Loc>,
}

impl CodeMap {
    pub fn contains(&self, loc: Loc) -> bool {
        self.insts.contains_key(&loc)
    }

    /// Add what another discovery found.
    pub fn extend(&mut self, other: CodeMap) {
        self.insts.extend(other.insts);
        self.functions.extend(other.functions);
        self.indirect.extend(other.indirect);
        self.unresolved.extend(other.unresolved);
        self.rejected_seeds.extend(other.rejected_seeds);
    }

    /// The code found in RAM, by snapshot ([`play::RamImage::space`]): the
    /// addresses of its instructions.
    pub fn by_image(&self) -> BTreeMap<usize, Vec<u32>> {
        let mut out: BTreeMap<usize, Vec<u32>> = BTreeMap::new();
        for l in self.insts.keys().filter(|l| l.space != 0) {
            let image = l.space as usize - 1;
            out.entry(image).or_default().push(l.addr);
        }
        out
    }

    /// The map, unless it has too much code for a ROM of `rom_len` bytes. Data
    /// read as code jumps anywhere, and what it reaches does too. Real code
    /// is a fraction of the ROM.
    pub fn checked(self, rom_len: usize) -> Result<CodeMap, String> {
        let n = self.insts.len();
        if n > rom_len / 4 {
            return Err(format!(
                "discovery ran away: {n} instructions in a ROM of {rom_len} bytes"
            ));
        }
        Ok(self)
    }
}

pub struct Discovery<'p, P: Platform> {
    platform: &'p P,
    states: BTreeMap<Loc, P::State>,
    origin: BTreeMap<Loc, Origin>,
    work: VecDeque<(Loc, Origin)>,
    map: CodeMap,
}

impl<'p, P: Platform> Discovery<'p, P> {
    pub fn new(platform: &'p P) -> Self {
        Discovery {
            platform,
            states: BTreeMap::new(),
            origin: BTreeMap::new(),
            work: VecDeque::new(),
            map: CodeMap::default(),
        }
    }

    /// Add a seed. One that may not be code ([`Origin::Symbol`] and
    /// [`Origin::Table`]) is checked first: a seed whose straight-line code
    /// hits an illegal opcode is treated as data.
    /// Returns whether the seed was accepted.
    pub fn seed(&mut self, loc: Loc, origin: Origin) -> bool {
        if matches!(origin, Origin::Symbol | Origin::Table) && !self.plausible(loc) {
            self.map.rejected_seeds.push(loc);
            return false;
        }
        let state = self.platform.seed_state(loc);
        self.map.functions.insert(loc);
        self.enqueue(loc, state, origin);
        true
    }

    /// Seed and follow code in the ROM that is known of: the `learned`
    /// locations (from play) and the disassembly's `symbols`.
    pub fn follow_known(&mut self, learned: &[Loc], symbols: &[Loc]) {
        for &loc in learned.iter().filter(|l| l.space != RAM_SPACE) {
            self.seed(loc, Origin::Played);
        }
        for &loc in symbols {
            self.seed(loc, Origin::Symbol);
        }
        self.process();
    }

    /// Seed and follow the entries of jump tables that `entries` reads next to
    /// the code found so far, until there are no new ones.
    pub fn follow_tables(&mut self, mut entries: impl FnMut(&Self) -> Vec<Loc>) {
        loop {
            let mut added = false;
            for loc in entries(self) {
                added |= !self.map.contains(loc) && self.seed(loc, Origin::Table);
            }
            if !added {
                break;
            }
            self.process();
        }
    }

    /// The state on entry to `loc`, once it has been reached.
    pub fn state(&self, loc: Loc) -> Option<&P::State> {
        self.states.get(&loc)
    }

    /// How `loc` was first reached, once it has been.
    pub fn origin(&self, loc: Loc) -> Option<Origin> {
        self.origin.get(&loc).copied()
    }

    /// What has been found so far.
    pub fn map(&self) -> &CodeMap {
        &self.map
    }

    /// Follow fall-through from `loc` until the first jump or call; reject if it
    /// decodes to an illegal opcode, or an unlikely one, before then.
    pub fn plausible(&self, mut loc: Loc) -> bool {
        for _ in 0..64 {
            let Some(inst) = self.platform.lift(loc) else {
                return false;
            };
            match inst.exit {
                Exit::Illegal => return false,
                _ if !self.platform.likely(loc) => return false,
                Exit::Next | Exit::Branch { .. } | Exit::Halt | Exit::Stop => {}
                // A call may not return here: jump-table helpers take the
                // table that follows the call as their argument.
                Exit::Jump { .. } => return true,
            }
            match self.platform.straight_on(loc, &inst) {
                Some(next) => loc = next,
                None => return true,
            }
        }
        true
    }

    fn enqueue(&mut self, loc: Loc, state: P::State, origin: Origin) {
        match self.states.get_mut(&loc) {
            Some(existing) => {
                if existing.merge(&state) {
                    self.work.push_back((loc, origin));
                }
            }
            None => {
                self.states.insert(loc, state);
                self.origin.entry(loc).or_insert(origin);
                self.work.push_back((loc, origin));
            }
        }
    }

    /// Process the work queue until it is empty.
    pub fn process(&mut self) {
        while let Some((loc, origin)) = self.work.pop_front() {
            let Some(inst) = self.platform.lift(loc) else {
                continue;
            };
            self.map.insts.insert(loc, inst.len);
            let mut state = self.states[&loc].clone();
            let target = self.platform.transfer(loc, &inst, &mut state);
            let fall = self.platform.fall(loc, inst.next_addr(), &state);

            match &inst.exit {
                Exit::Illegal => {}
                Exit::Next | Exit::Halt | Exit::Stop => {
                    if let Some(fall) = fall {
                        self.enqueue(fall, state, origin)
                    }
                }
                Exit::Jump { kind, .. } | Exit::Branch { kind, .. } => {
                    let conditional = matches!(inst.exit, Exit::Branch { .. });
                    let callee = match (kind, target) {
                        (JumpKind::Return | JumpKind::ReturnFromInterrupt, _) => None,
                        (_, Some(t)) => match self.platform.locate(loc, t, &state) {
                            Some(target) => {
                                if matches!(kind, JumpKind::Call { .. }) {
                                    self.map.functions.insert(target);
                                    let s = self.platform.seed_state(target);
                                    self.enqueue(target, s, origin);
                                } else {
                                    self.enqueue(target, state.clone(), origin);
                                }
                                Some(target)
                            }
                            None => {
                                self.map.unresolved.push((loc, t));
                                None
                            }
                        },
                        (_, None) => {
                            self.map.indirect.push(IndirectSite { loc, kind: *kind });
                            None
                        }
                    };
                    let Some(fall) = fall else { continue };
                    match kind {
                        JumpKind::Call { .. } => {
                            let after = self.platform.after_call(loc, callee, &state);
                            if conditional {
                                let mut merged = after;
                                merged.merge(&state);
                                self.enqueue(fall, merged, origin);
                            } else {
                                self.enqueue(fall, after, origin);
                            }
                        }
                        _ if conditional => self.enqueue(fall, state, origin),
                        _ => {}
                    }
                }
            }
        }
    }

    pub fn finish(mut self) -> CodeMap {
        self.map.indirect.sort_by_key(|s| s.loc);
        self.map.indirect.dedup();
        self.map.unresolved.sort();
        self.map.unresolved.dedup();
        self.map
    }
}
