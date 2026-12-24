//! Master System and Game Gear code discovery: ROM bank tracking and jump
//! tables on top of the generic driver in `hoist-discovery`.
//!
//! Locations are a ROM bank of 16 KiB as the space and the CPU address the
//! code runs at, as any bank can be in any of the three slots. Code running
//! from RAM is not in the ROM image, so it comes from play.
//!
//! Bank model:
//! - Code runs with its own bank in its own slot, so its targets there are in
//!   the same bank. The first 1 KiB is always bank 0's with Sega's mapper.
//! - What the other slots hold is tracked through writes to the mapper, and
//!   through calls to small routines that write the bank they are given. Other
//!   calls are assumed to leave the banks alone. A routine starts with the
//!   banks all its callers agree on.
//! - Where nothing tells, the first two slots are taken to hold the banks they
//!   start with, as hardly any game changes them, and the last is unknown.
//! - An instruction across two slots has bytes that change with the bank, so
//!   it is left to the interpreter, unless there is no mapper or it goes from
//!   bank 0 to bank 1 where they start ([`RomView::is_seam`]).

use hoist_discovery::RAM_SPACE;
use hoist_discovery::eval::{self, Consts};
use hoist_discovery::play::CodeLikeness;
use hoist_discovery::{CodeMap, Discovery, Loc, Origin, Platform, State};
use hoist_ir::{Exit, Inst, JumpKind};
use hoist_isa_z80::{A, B, C, D, E, IM1_VECTOR, NMI_VECTOR, REGISTERS, Timed, Z80};
use hoist_sms::cart::{Cartridge, FIXED};
use hoist_sms::header::{BANK, Header, Mapper, Model};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};

/// The ROM bank in each slot, where known.
type Slots = [Option<u16>; 3];

/// Where the cartridge ends in the CPU's addresses.
const ROM_END: u32 = 0xC000;

/// Most instructions in a routine that only switches banks.
const ROUTINE_LENGTH: usize = 16;

/// Where a game starts.
const RESET: Loc = Loc { space: 0, addr: 0 };

/// The ROM as the CPU sees it.
pub struct RomView {
    rom: Vec<u8>,
    pub banks: u16,
    pub mapper: Mapper,
    model: Model,
}

impl RomView {
    pub fn new(rom: &[u8], header: &Header) -> Self {
        let cart = Cartridge::new(rom, header);
        RomView {
            rom: cart.rom().to_vec(),
            banks: cart.banks() as u16,
            mapper: header.mapper,
            model: header.model,
        }
    }

    /// The bank each slot starts with.
    pub fn first_banks(&self) -> [usize; 3] {
        Cartridge::first_banks(self.mapper, self.banks as usize)
    }

    /// Whether `addr` is always bank 0's, whatever the first slot holds.
    fn is_low(&self, addr: u32) -> bool {
        self.mapper == Mapper::Sega && addr < FIXED as u32
    }

    /// Whether code at both addresses has its banks mapped together.
    pub fn together(&self, a: u32, b: u32) -> bool {
        let part = |addr: u32| match self.mapper {
            Mapper::None => 0,
            // RAM can be in the second half of the last slot.
            Mapper::Codemasters if addr >= 0xA000 => 3,
            _ => addr >> 14,
        };
        part(a) == part(b)
    }

    /// Whether an instruction at `loc` that ends at `last` goes from bank 0 in
    /// the first slot into the second, where bank 1 nearly always is.
    pub fn is_seam(&self, loc: Loc, last: u32) -> bool {
        let across = loc.addr < BANK as u32 && last >= BANK as u32;
        self.mapper != Mapper::None && loc.space == 0 && across
    }

    /// Whether `bank` can be where `addr` is.
    pub fn can_map(&self, bank: u16, addr: u32) -> bool {
        addr < ROM_END
            && bank < self.banks
            && match self.mapper {
                Mapper::None => self.first_banks()[addr as usize >> 14] == bank as usize,
                _ => bank == 0 || !self.is_low(addr),
            }
    }

    fn byte(&self, bank: u16, addr: u32) -> Option<u8> {
        let at = bank as usize * BANK + (addr as usize & (BANK - 1));
        self.can_map(bank, addr).then(|| self.rom[at])
    }

    /// What code at `loc` can tell of the slots by itself.
    fn around(&self, loc: Loc) -> Slots {
        let first = self.first_banks().map(|b| Some(b as u16));
        let mut slots = match self.mapper {
            Mapper::None => return first,
            _ => [first[0], first[1], None],
        };
        // The first 1 KiB says nothing of what follows it.
        if loc.space != RAM_SPACE && loc.addr < ROM_END && !self.is_low(loc.addr) {
            slots[loc.addr as usize >> 14] = Some(loc.space);
        }
        slots
    }

    /// The location of the CPU address `addr`, with `slots` mapped.
    fn loc(&self, slots: &Slots, addr: u32) -> Option<Loc> {
        if addr >= ROM_END {
            return None;
        }
        let space = if self.is_low(addr) {
            0
        } else {
            slots[addr as usize >> 14]?
        };
        self.can_map(space, addr).then_some(Loc { space, addr })
    }

    /// The byte at the CPU address `addr`, with `slots` mapped.
    fn seen(&self, slots: &Slots, addr: u32) -> Option<u8> {
        self.loc(slots, addr)
            .and_then(|l| self.byte(l.space, l.addr))
    }

    fn word(&self, slots: &Slots, addr: u32) -> Option<u32> {
        let bytes = [self.seen(slots, addr)?, self.seen(slots, addr + 1)?];
        Some(u16::from_le_bytes(bytes) as u32)
    }

    /// Decode the instruction at `loc`. Bytes in a bank that can't be told
    /// read as 0: discovery leaves such instructions out.
    pub fn lift_timed(&self, loc: Loc) -> Timed {
        let around = self.around(loc);
        Z80.lift_timed(loc.addr, &mut |a| {
            self.seen(&around, a & 0xFFFF).unwrap_or(0)
        })
    }

    /// The instruction at `loc`, if there can be code.
    pub fn lift(&self, loc: Loc) -> Option<Inst> {
        if loc.space == RAM_SPACE || !self.can_map(loc.space, loc.addr) {
            return None;
        }
        let inst = self.lift_timed(loc).inst;
        // All of it must be there, not run on into a bank that may change.
        let last = inst.next_addr() - 1;
        let whole = self.together(loc.addr, last) || self.is_seam(loc, last);
        (last < ROM_END && whole).then_some(inst)
    }

    /// The slot and bank a write to the mapper selects, or `None` if `addr`
    /// isn't the mapper's.
    fn selects(&self, addr: u32, value: Option<u32>) -> Option<(usize, Option<u16>)> {
        let slot = match (self.mapper, addr) {
            (Mapper::Sega, 0xFFFD..=0xFFFF) => addr as usize - 0xFFFD,
            (Mapper::Codemasters, 0x0000 | 0x4000 | 0x8000) => addr as usize >> 14,
            _ => return None,
        };
        Some((slot, value.map(|v| (v & 0xFF) as u16 % self.banks)))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SmsState {
    consts: Consts,
    slots: Slots,
}

impl State for SmsState {
    fn merge(&mut self, other: &Self) -> bool {
        let mut changed = self.consts.merge(&other.consts);
        for (a, b) in self.slots.iter_mut().zip(other.slots) {
            if a.is_some() && *a != b {
                *a = None;
                changed = true;
            }
        }
        changed
    }
}

/// What a routine that switches banks leaves in a slot.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Switch {
    /// It doesn't touch it.
    Keeps,
    /// The bank it is given in A.
    Given,
    Bank(u16),
    Unknown,
}

pub struct SmsPlatform<'a> {
    view: &'a RomView,
    /// Routines looked at for switching banks.
    switchers: RefCell<HashMap<Loc, [Switch; 3]>>,
    /// The place last located, and the slots there: what a routine being
    /// called starts with.
    arriving: Cell<Option<(Loc, Slots)>>,
}

impl<'a> SmsPlatform<'a> {
    pub fn new(view: &'a RomView) -> Self {
        SmsPlatform {
            view,
            switchers: RefCell::new(HashMap::new()),
            arriving: Cell::new(None),
        }
    }

    /// Run the instruction at `loc` on `state`; returns its target.
    fn run(&self, loc: Loc, inst: &Inst, state: &mut SmsState) -> Option<u32> {
        let slots = state.slots;
        let load = |a: u32| self.view.seen(&slots, a).map(u32::from);
        let ev = eval::eval(inst, &mut state.consts, &load);
        for s in &ev.stores {
            // A store to an unknown address could hit the mapper, but code that
            // does so is vanishingly rare; assume it does not.
            if let Some((slot, bank)) = s.addr.and_then(|a| self.view.selects(a, s.value)) {
                state.slots[slot] = bank;
            }
        }
        // Code goes on in its own bank, whatever it selected.
        if !self.view.is_low(loc.addr) {
            state.slots[loc.addr as usize >> 14] = Some(loc.space);
        }
        ev.target
    }

    /// The slots after a short routine is called with `a` in A, or `None` if it
    /// isn't one that goes straight to its return.
    fn after_routine(&self, start: Loc, a: u16) -> Option<Slots> {
        let mut state = SmsState {
            consts: Consts::unknown(REGISTERS),
            slots: [None; 3],
        };
        state.consts.regs[A.0 as usize] = Some(a as u64);
        let mut loc = start;
        for _ in 0..ROUTINE_LENGTH {
            let inst = self.view.lift(loc)?;
            // Its own slot comes back as it was, so don't count it as known.
            let own = state.slots;
            let target = self.run(loc, &inst, &mut state);
            let slot = loc.addr as usize >> 14;
            state.slots[slot] = own[slot];
            let next = match inst.exit {
                Exit::Next => inst.next_addr(),
                Exit::Jump { kind, .. } => match kind {
                    JumpKind::Return => return Some(state.slots),
                    JumpKind::Jump => target?,
                    _ => return None,
                },
                _ => return None,
            };
            loc = self.view.loc(&self.view.around(loc), next)?;
        }
        None
    }

    /// What the routine at `loc` does to the slots.
    fn switches(&self, loc: Loc) -> [Switch; 3] {
        if let Some(&s) = self.switchers.borrow().get(&loc) {
            return s;
        }
        let writes = self.writes_mapper(loc);
        let (one, other) = (1 % self.view.banks, 2 % self.view.banks);
        let after = (self.after_routine(loc, one), self.after_routine(loc, other));
        let found = std::array::from_fn(|i| match (after, writes[i]) {
            ((Some(x), Some(y)), written) => match (x[i], y[i]) {
                (Some(a), Some(b)) if a == one && b == other => Switch::Given,
                (Some(a), Some(b)) if a == b => Switch::Bank(a),
                _ if written != Switch::Keeps => Switch::Unknown,
                _ => Switch::Keeps,
            },
            // A longer routine that writes a bank it doesn't name puts back the
            // one that was there.
            (_, Switch::Bank(_)) => Switch::Unknown,
            _ => Switch::Keeps,
        });
        self.switchers.borrow_mut().insert(loc, found);
        found
    }

    /// For each slot, what the code from `loc` last writes to the mapper,
    /// whichever way it branches but not in what it calls: a bank it names, or
    /// one it doesn't ([`Switch::Unknown`]).
    fn writes_mapper(&self, loc: Loc) -> [Switch; 3] {
        let mut writes = [Switch::Keeps; 3];
        let mut todo = vec![(loc, Consts::unknown(REGISTERS))];
        let mut seen = HashSet::new();
        while let Some((loc, mut consts)) = todo.pop() {
            if seen.len() == 4 * ROUTINE_LENGTH || !seen.insert(loc) {
                continue;
            }
            let Some(inst) = self.view.lift(loc) else {
                continue;
            };
            let ev = eval::eval(&inst, &mut consts, &|_| None);
            for s in &ev.stores {
                if let Some((slot, bank)) = s.addr.and_then(|a| self.view.selects(a, s.value)) {
                    writes[slot] = bank.map_or(Switch::Unknown, Switch::Bank);
                }
            }
            let (mut target, mut next) = (ev.target, Some(inst.next_addr()));
            match inst.exit {
                Exit::Jump { kind, .. } | Exit::Branch { kind, .. } => {
                    if kind != JumpKind::Jump {
                        target = None;
                    }
                    let call = matches!(kind, JumpKind::Call { .. });
                    if call {
                        consts = Consts::unknown(REGISTERS);
                    }
                    if !call && matches!(inst.exit, Exit::Jump { .. }) {
                        next = None;
                    }
                }
                _ => target = None,
            }
            for addr in [target, next].into_iter().flatten() {
                if let Some(to) = self.view.loc(&self.view.around(loc), addr) {
                    todo.push((to, consts.clone()));
                }
            }
        }
        writes
    }
}

impl Platform for SmsPlatform<'_> {
    type State = SmsState;

    /// Every opcode, and those after the CB, ED, and DD and FD prefixes.
    const OPCODES: usize = 0x400;

    fn opcode(&self, loc: Loc) -> Option<usize> {
        let op = self.view.byte(loc.space, loc.addr)?;
        let set = match op {
            0xCB => 0x100,
            0xED => 0x200,
            0xDD | 0xFD => 0x300,
            _ => return Some(op as usize),
        };
        Some(set + self.view.byte(loc.space, loc.addr + 1)? as usize)
    }

    fn lift(&self, loc: Loc) -> Option<Inst> {
        self.view.lift(loc)
    }

    fn fall(&self, _loc: Loc, addr: u32, state: &SmsState) -> Option<Loc> {
        self.view.loc(&state.slots, addr)
    }

    fn straight_on(&self, loc: Loc, inst: &Inst) -> Option<Loc> {
        let next = self.view.loc(&self.view.around(loc), inst.next_addr())?;
        // Code can run up to an instruction that ends in a bank that can't be told.
        self.view.lift(next).is_some().then_some(next)
    }

    fn seed_state(&self, loc: Loc) -> SmsState {
        let start = self.view.first_banks().map(|b| Some(b as u16));
        let called = self.arriving.take().filter(|(at, _)| *at == loc);
        SmsState {
            consts: Consts::unknown(REGISTERS),
            slots: match called {
                Some((_, slots)) => slots,
                None if loc == RESET => start,
                None => self.view.around(loc),
            },
        }
    }

    fn transfer(&self, loc: Loc, inst: &Inst, state: &mut SmsState) -> Option<u32> {
        self.run(loc, inst, state)
    }

    fn locate(&self, _from: Loc, addr: u32, state: &SmsState) -> Option<Loc> {
        let loc = self.view.loc(&state.slots, addr)?;
        self.arriving.set(Some((loc, state.slots)));
        Some(loc)
    }

    fn after_call(&self, _call_site: Loc, callee: Option<Loc>, before: &SmsState) -> SmsState {
        let mut slots = before.slots;
        let given = before.consts.regs[A.0 as usize].map(|a| a as u16 % self.view.banks);
        let switches = callee.map_or([Switch::Keeps; 3], |c| self.switches(c));
        for (slot, switch) in slots.iter_mut().zip(switches) {
            match switch {
                Switch::Keeps => {}
                Switch::Given => *slot = given,
                Switch::Bank(b) => *slot = Some(b),
                Switch::Unknown => *slot = None,
            }
        }
        SmsState {
            consts: Consts::unknown(REGISTERS),
            slots,
        }
    }
}

/// Where the hardware starts code: reset, the interrupt, and the Master
/// System's Pause button.
pub fn entry_points(view: &RomView) -> Vec<Loc> {
    let mut entries = vec![0, IM1_VECTOR];
    if view.model == Model::MasterSystem {
        entries.push(NMI_VECTOR);
    }
    let at = |addr| Loc { space: 0, addr };
    entries.into_iter().map(at).collect()
}

/// Everything reachable from the entry points, the disassembly's `symbols`
/// and the `learned` locations (from play).
pub fn discover(view: &RomView, symbols: &[Loc], learned: &[Loc]) -> CodeMap {
    let platform = SmsPlatform::new(view);
    let mut d = Discovery::new(&platform);
    for loc in entry_points(view) {
        d.seed(loc, Origin::Entry);
    }
    for &loc in learned.iter().filter(|loc| loc.space != RAM_SPACE) {
        d.seed(loc, Origin::Trace);
    }
    for &loc in symbols {
        d.seed(loc, Origin::Symbol);
    }
    d.process();
    // Jump tables: keep reading address tables next to indirect jumps until
    // no new code turns up. A disassembly's labels already name every
    // routine, and guessing on top of them only adds data compiled as code.
    let looks = CodeLikeness::learn(&platform, d.map().insts.keys());
    let mut scanned = HashSet::new();
    while symbols.is_empty() {
        let mut added = false;
        for loc in table_entries(view, &d, &mut scanned) {
            if !d.map().contains(loc)
                && looks.score(&platform, loc) >= GUESS_LIKENESS_MIN
                && d.seed(loc, Origin::Table)
            {
                added = true;
            }
        }
        if !added {
            break;
        }
        d.process();
    }
    d.finish()
}

/// Least [`CodeLikeness::score`] for an entry of a table guessed from the code
/// around an indirect jump to count as code.
const GUESS_LIKENESS_MIN: f64 = 1.0;
/// Instructions looked at before a dispatch site for the table's address.
const TABLE_WINDOW: usize = 10;
/// Most entries read from one table.
const TABLE_MAX: u32 = 256;
/// Most instructions from a routine's start to the indirect jump that makes
/// it one that jumps through a table for its callers.
const HELPER_LENGTH: usize = 24;

/// Entries of the jump tables next to code found so far.
///
/// Games choose a routine by number from a table of addresses, then jump
/// through a register, often in a helper that is given the table's address.
/// Discovery can't follow that, so:
///
/// - A dispatch site is an indirect jump, or a call or jump to a helper: a
///   routine whose straight-line code reaches one.
/// - The table's address is a 16-bit constant loaded shortly before the site
///   (`ld hl,Table`), or the address after a call to a helper that pops its
///   return address.
/// - Entries are read while each is a plausible code address.
///
/// Data taken for code costs module size, never correctness.
fn table_entries(
    view: &RomView,
    d: &Discovery<SmsPlatform>,
    scanned: &mut HashSet<Loc>,
) -> Vec<Loc> {
    let map = d.map();
    let indirect: HashSet<Loc> = map.indirect.iter().map(|s| s.loc).collect();
    // The code from `start` to an indirect jump: whether it pops its return
    // address before anything else is on the stack.
    let helper = |start: Loc| -> Option<bool> {
        let around = view.around(start);
        let mut loc = start;
        let (mut pops, mut pushed) = (false, false);
        for _ in 0..HELPER_LENGTH {
            if indirect.contains(&loc) {
                return Some(pops);
            }
            match view.byte(loc.space, loc.addr)? {
                0xC1 | 0xD1 | 0xE1 => pops |= !pushed,
                0xC5 | 0xD5 | 0xE5 => pushed = true,
                _ => {}
            }
            let inst = view.lift(loc)?;
            let next = match inst.exit {
                Exit::Next | Exit::Branch { .. } => inst.next_addr(),
                Exit::Jump {
                    kind: JumpKind::Jump,
                    ..
                } if view.byte(loc.space, loc.addr) == Some(0xC3) => {
                    view.word(&around, loc.addr + 1)?
                }
                _ => return None,
            };
            loc = view.loc(&around, next)?;
        }
        None
    };
    let helpers: HashMap<Loc, bool> = map
        .functions
        .iter()
        .filter_map(|&f| Some((f, helper(f)?)))
        .collect();

    let mut out = Vec::new();
    for &site in map.insts.keys() {
        // Guessed code that happens to look like a dispatch would pull in
        // more guesses, and so on.
        let Some(state) = d.state(site) else { continue };
        if d.origin(site) == Some(Origin::Table) {
            continue;
        }
        let mut inline = None;
        if !indirect.contains(&site) {
            let op = view.byte(site.space, site.addr).unwrap_or(0);
            let (target, after) = match op {
                0xC3 | 0xCD => (view.word(&state.slots, site.addr + 1), site.addr + 3),
                _ if op & 0xC7 == 0xC7 => (Some(op as u32 & 0x38), site.addr + 1),
                _ => continue,
            };
            let callee = target.and_then(|t| view.loc(&state.slots, t));
            match callee.and_then(|c| helpers.get(&c)) {
                Some(true) if op != 0xC3 => inline = Some(after),
                Some(_) => {}
                None => continue,
            }
        }
        // Constants loaded into BC, DE or HL on the way.
        let before = map.insts.range(..site).rev().take(TABLE_WINDOW);
        let loaded = before
            .map(|(&loc, _)| loc)
            .take_while(|loc| loc.space == site.space && site.addr - loc.addr <= 64)
            .filter(|loc| matches!(view.byte(loc.space, loc.addr), Some(0x01 | 0x11 | 0x21)))
            .filter_map(|loc| view.word(&state.slots, loc.addr + 1));
        // And those a caller further up left there.
        let known = |hi: hoist_ir::Reg, lo: hoist_ir::Reg| {
            let reg = |r: hoist_ir::Reg| state.consts.regs[r.0 as usize];
            Some((reg(hi)? << 8 | reg(lo)?) as u32)
        };
        let tables: Vec<(u32, bool)> = loaded
            .chain(known(B, C))
            .chain(known(D, E))
            .map(|t| (t, false))
            .chain(inline.map(|t| (t, true)))
            .collect();
        for (addr, inline) in tables {
            let Some(table) = view.loc(&state.slots, addr) else {
                continue;
            };
            if scanned.insert(table) {
                read_table(view, map, &state.slots, table, inline, &mut out);
            }
        }
    }
    out
}

/// Read code addresses from a table at `table` until one is not plausible.
/// An inline table directly follows its call, where discovery has also
/// decoded the table's bytes as the code after the call, so known code does
/// not end it.
fn read_table(
    view: &RomView,
    map: &CodeMap,
    slots: &Slots,
    table: Loc,
    inline: bool,
    out: &mut Vec<Loc>,
) {
    // The table's bank is mapped along with the code its entries name.
    let mut slots = *slots;
    if !view.is_low(table.addr) {
        slots[table.addr as usize >> 14] = Some(table.space);
    }
    for i in 0..TABLE_MAX {
        let addr = table.addr + 2 * i;
        if i > 0 && !inline && map.contains(Loc { addr, ..table }) {
            break;
        }
        let Some(entry) = view.word(&slots, addr) else {
            break;
        };
        // Code in RAM is another matter, but doesn't end the table.
        if (0xC000..0xE000).contains(&entry) {
            continue;
        }
        let Some(loc) = view.loc(&slots, entry).filter(|_| entry != 0) else {
            break;
        };
        if !plausible(view, &slots, loc) {
            break;
        }
        out.push(loc);
    }
}

/// Whether straight-line code from `loc` looks like real code for a while.
///
/// Stricter than what the CPU accepts, which is everything, because a wrong
/// table entry pulls in all it appears to call. Rejected: `rst $38`, which is
/// padding, several `nop`s, loads of a register into itself, opcodes that do
/// nothing after a prefix, and jumps to the mapper's registers.
fn plausible(view: &RomView, slots: &Slots, mut loc: Loc) -> bool {
    let mut nops = 0;
    for _ in 0..64 {
        let (Some(op), Some(inst)) = (view.byte(loc.space, loc.addr), view.lift(loc)) else {
            return false;
        };
        let second = view.byte(loc.space, loc.addr + 1).unwrap_or(0);
        nops = if op == 0 { nops + 1 } else { 0 };
        let idle = matches!(op, 0xFF | 0x40 | 0x49 | 0x52 | 0x5B | 0x64 | 0x6D | 0x7F)
            || nops == 3
            || matches!(op, 0xDD | 0xFD) && inst.len == 1
            || op == 0xED && !matches!(second, 0x40..=0x7E | 0xA0..=0xBB);
        if idle {
            return false;
        }
        let jumps = matches!(op, 0xC3 | 0xCD) || op & 0xC7 == 0xC2 || op & 0xC7 == 0xC4;
        if jumps && view.word(slots, loc.addr + 1).is_some_and(|t| t >= 0xFFFC) {
            return false;
        }
        match inst.exit {
            Exit::Jump {
                kind: JumpKind::Call { .. },
                ..
            }
            | Exit::Next
            | Exit::Branch { .. }
            | Exit::Halt
            | Exit::Stop => {}
            Exit::Jump { .. } => return true,
            Exit::Illegal => return false,
        }
        match view.loc(&view.around(loc), inst.next_addr()) {
            Some(next) => loc = next,
            None => return false,
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A ROM of `banks`, with bytes placed at offsets, and otherwise `ret`s.
    fn view(banks: usize, mapper: Mapper, code: &[(usize, &[u8])]) -> RomView {
        let mut rom = vec![0xC9; banks * BANK];
        for (at, bytes) in code {
            rom[*at..at + bytes.len()].copy_from_slice(bytes);
        }
        let mut header = Header::parse(&rom).unwrap();
        header.mapper = mapper;
        RomView::new(&rom, &header)
    }

    fn at(space: u16, addr: u32) -> Loc {
        Loc { space, addr }
    }

    /// The banks code was found in at `addr`.
    fn banks_at(map: &CodeMap, addr: u32) -> Vec<u16> {
        (0..16).filter(|&b| map.contains(at(b, addr))).collect()
    }

    #[test]
    fn code_is_in_the_bank_last_selected() {
        let start: &[u8] = &[
            0x3E, 0x05, // ld a,5
            0x32, 0xFF, 0xFF, // ld ($FFFF),a
            0xCD, 0x00, 0x80, // call $8000
            0x18, 0xFE, // jr -2
        ];
        // Bank 5 calls on in its own slot, and back to the first.
        let bank5: &[u8] = &[0xCD, 0x10, 0x80, 0xCD, 0x00, 0x05, 0xC9];
        let v = view(8, Mapper::Sega, &[(0, start), (5 * BANK, bank5)]);
        let map = discover(&v, &[], &[]);
        assert_eq!(banks_at(&map, 0x8000), [5]);
        assert_eq!(banks_at(&map, 0x8010), [5]);
        assert_eq!(banks_at(&map, 0x0500), [0]);
        assert!(map.unresolved.is_empty(), "{:?}", map.unresolved);
    }

    #[test]
    fn codemasters_banks_start_from_0() {
        let start: &[u8] = &[
            0xCD, 0x00, 0x81, // call $8100
            0x3E, 0x03, // ld a,3
            0x32, 0x00, 0x80, // ld ($8000),a
            0xC3, 0x20, 0x80, // jp $8020
        ];
        let map = discover(&view(8, Mapper::Codemasters, &[(0, start)]), &[], &[]);
        assert_eq!(banks_at(&map, 0x8100), [0]);
        assert_eq!(banks_at(&map, 0x8020), [3]);
    }

    #[test]
    fn routines_that_switch_banks() {
        let start: &[u8] = &[
            0x3E, 0x02, // ld a,2
            0xCD, 0x00, 0x05, // call given
            0xCD, 0x00, 0x80, // call $8000
            0xCD, 0x10, 0x05, // call named
            0xCD, 0x20, 0x80, // call $8020
            0xCD, 0x20, 0x05, // call longer
            0xCD, 0x40, 0x80, // call $8040
            0xC3, 0x00, 0x01, // jp $0100
        ];
        let given: &[u8] = &[0x32, 0xFF, 0xFF, 0xC9]; // ld ($FFFF),a; ret
        let named: &[u8] = &[0x3E, 0x03, 0x18, 0xEC]; // ld a,3; jr given
        // Calls something, then names a bank only if it gets there.
        let longer: &[u8] = &[
            0xCD, 0x00, 0x06, // call $0600
            0x3E, 0x04, // ld a,4
            0x32, 0xFF, 0xFF, // ld ($FFFF),a
            0xC9, // ret
        ];
        let code: &[(usize, &[u8])] =
            &[(0, start), (0x500, given), (0x510, named), (0x520, longer)];
        let map = discover(&view(8, Mapper::Sega, code), &[], &[]);
        assert_eq!(banks_at(&map, 0x8000), [2]);
        assert_eq!(banks_at(&map, 0x8020), [3]);
        // Not taken for the bank that was there before.
        assert_eq!(banks_at(&map, 0x8040), []);
        assert_eq!(map.unresolved, [(at(0, 0x11), 0x8040)]);
    }

    #[test]
    fn tables_of_routines() {
        // A helper that jumps through the table after its call.
        let start: &[u8] = &[0xCD, 0x00, 0x05];
        let helper: &[u8] = &[
            0xE1, // pop hl
            0x87, // add a,a
            0x5F, // ld e,a
            0x16, 0x00, // ld d,0
            0x19, // add hl,de
            0x7E, // ld a,(hl)
            0x23, // inc hl
            0x66, // ld h,(hl)
            0x6F, // ld l,a
            0xE9, // jp (hl)
        ];
        // Two routines, then no address. Both write a byte.
        let table: &[u8] = &[0x00, 0x06, 0x00, 0x07, 0xFF, 0xFF];
        let routine: &[u8] = &[0x7E, 0x23, 0x66, 0x6F, 0xE9]; // as the helper ends
        let code: &[(usize, &[u8])] = &[
            (0, start),
            (3, table),
            (0x500, helper),
            (0x600, routine),
            (0x700, routine),
        ];
        let map = discover(&view(8, Mapper::Sega, code), &[], &[]);
        assert_eq!(banks_at(&map, 0x0600), [0]);
        assert_eq!(banks_at(&map, 0x0700), [0]);
    }

    #[test]
    fn instructions_across_slots() {
        // `ld a,n` with n in the next slot.
        let code: &[(usize, &[u8])] = &[
            (0, &[0xC3, 0xFF, 0x3F]),
            (0x3FFF, &[0x3E, 0x12]),
            (0x7FFF, &[0x3E, 0x34]),
        ];
        let seeds = [at(1, 0x7FFF)];
        let v = view(8, Mapper::Sega, code);
        let map = discover(&v, &[], &seeds);
        assert_eq!(banks_at(&map, 0x3FFF), [0]);
        assert_eq!(banks_at(&map, 0x4001), [1]);
        assert_eq!(v.lift(at(0, 0x3FFF)).unwrap().asm, "ld a,$12");
        // What the last slot holds can't be told.
        assert_eq!(banks_at(&map, 0x7FFF), []);
        let map = discover(&view(3, Mapper::None, code), &[], &seeds);
        assert_eq!(banks_at(&map, 0x7FFF), [1]);
        assert_eq!(banks_at(&map, 0x8001), [2]);
    }

    #[test]
    fn the_first_kilobyte_is_bank_0s() {
        let v = view(8, Mapper::Sega, &[]);
        assert!(v.can_map(0, 0x100) && !v.can_map(3, 0x100) && v.can_map(3, 0x400));
        assert!(!v.can_map(8, 0x4000) && !v.can_map(0, 0xC000));
        let v = view(8, Mapper::Codemasters, &[]);
        assert!(v.can_map(3, 0x100));
        // RAM can take the last slot's second half.
        assert!(!v.together(0x9FFF, 0xA000) && v.together(0x5FFF, 0x6000));
    }
}
