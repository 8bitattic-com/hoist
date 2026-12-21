//! Finding a Super NES game's code ahead of time.
//!
//! A code location is the CPU mode the code runs in and its address
//! (`K:PC`): the same bytes decode differently by the width of the
//! accumulator and the index registers, so code reached in two modes is two
//! pieces of code.
//!
//! Static discovery follows code from the vectors and from every location
//! play reached, tracking the mode: `REP`, `SEP` and `XCE` with a known
//! carry change it, `PLP` restores what the matching `PHP` saved, and the
//! code after a call runs in the mode the routine called returns in. Where
//! the mode is not known, discovery stops, and the code beyond comes from
//! play.

use hoist_discovery::eval::{self, Consts};
use hoist_discovery::{CodeMap, Discovery, Loc, Origin, Platform, RAM_SPACE, State};
use hoist_interp::{Bus, Event, Registers, Scratch, execute};
use hoist_ir::{Exit, Inst, JumpKind};
use hoist_isa_65816::{self as isa, Mode};
use hoist_snes::cart::Cartridge;
use hoist_snes::cpu;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap};

/// Most `PHP`s whose saved mode is tracked at once.
const PUSHED_MAX: usize = 8;
/// Most entries read from one jump table.
const TABLE_MAX: u32 = 256;
/// Most instructions a routine is run for to see whether it dispatches
/// through a table ([`SnesPlatform::probe`]).
const HELPER_MAX: usize = 64;
/// Most instructions of a routine followed to see how it returns
/// ([`SnesPlatform::returns`]), and how deep into the routines it calls.
const RETURNS_MAX: usize = 2000;
const RETURNS_DEPTH: usize = 24;

#[derive(Debug, Clone, PartialEq)]
pub struct SnesState {
    consts: Consts,
    /// The M and X flags saved by each `PHP` not yet pulled.
    pushed: Vec<(u32, u32)>,
}

impl SnesState {
    /// Nothing known but the mode.
    fn in_mode(mode: Mode) -> SnesState {
        let mut consts = Consts::unknown(isa::REGISTERS);
        for (reg, v) in [(isa::FM, mode.m), (isa::FX, mode.x), (isa::FE, mode.e)] {
            consts.regs[reg.0 as usize] = Some(v as u64);
        }
        SnesState {
            consts,
            pushed: Vec::new(),
        }
    }

    /// The mode, when all of it is known.
    fn mode(&self) -> Option<Mode> {
        let flag = |reg: hoist_ir::Reg| self.consts.regs[reg.0 as usize];
        Some(Mode::from_bits(
            (flag(isa::FM)? | flag(isa::FX)? << 1 | flag(isa::FE)? << 2) as u16,
        ))
    }
}

impl State for SnesState {
    fn merge(&mut self, other: &Self) -> bool {
        let mut changed = self.consts.merge(&other.consts);
        if self.pushed != other.pushed && !self.pushed.is_empty() {
            self.pushed.clear();
            changed = true;
        }
        changed
    }
}

pub struct SnesPlatform<'a> {
    cart: &'a Cartridge,
    /// Whether each routine called (by mode and address) dispatches through
    /// a table that follows the call.
    helpers: RefCell<HashMap<Loc, bool>>,
    /// The calls found to be followed by a table, not by code.
    table_calls: RefCell<BTreeSet<Loc>>,
    /// The routines already probed for a table of their own.
    probed: RefCell<BTreeSet<Loc>>,
    /// How each routine followed so far returns.
    returns: RefCell<HashMap<Loc, Returns>>,
    /// How many routines deep [`SnesPlatform::returns`] is.
    depth: Cell<usize>,
}

/// How a routine returns to its caller.
#[derive(Debug, Clone, Default)]
struct Returns {
    /// The modes it was seen to return in.
    modes: BTreeSet<Mode>,
    /// Some of it could not be followed to its end.
    open: bool,
}

/// Memory for running a routine on its own ([`SnesPlatform::probe`]): the
/// ROM, and RAM that starts as zeros. Registers read as zero.
struct Sandbox<'a> {
    platform: &'a SnesPlatform<'a>,
    ram: HashMap<u32, u8>,
    /// ROM addresses read as data, in order.
    rom_reads: Vec<u32>,
    /// RAM addresses read before anything was written there.
    ram_inputs: Vec<u32>,
}

impl Bus for Sandbox<'_> {
    fn read8(&mut self, addr: u32) -> u8 {
        let addr = addr & 0xFF_FFFF;
        if let Some(v) = self.platform.byte(addr) {
            self.rom_reads.push(addr);
            return v;
        }
        let addr = ram_address(addr);
        match self.ram.get(&addr) {
            Some(&v) => v,
            None => {
                if !self.ram_inputs.contains(&addr) {
                    self.ram_inputs.push(addr);
                }
                0
            }
        }
    }

    fn write8(&mut self, addr: u32, v: u8) {
        self.ram.insert(ram_address(addr & 0xFF_FFFF), v);
    }
}

/// One address for each byte of RAM: the bottom of the system banks is the
/// bottom of bank `$7E`.
fn ram_address(addr: u32) -> u32 {
    if addr & 0x40_0000 == 0 && addr & 0xFFFF < 0x2000 {
        0x7E_0000 | (addr & 0xFFFF)
    } else {
        addr
    }
}

/// What a probe varies between runs: what a dispatch may be indexed by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Input {
    /// A, X and Y together.
    Registers,
    /// A byte of RAM.
    Ram(u32),
}

/// A routine run on its own up to the indirect jump it leaves through.
struct Probe {
    /// The ROM data it read, in order.
    rom_reads: Vec<u32>,
    /// The RAM it read without writing first.
    ram_inputs: Vec<u32>,
    /// Where it went.
    to: Loc,
}

impl<'a> SnesPlatform<'a> {
    pub fn new(cart: &'a Cartridge) -> Self {
        SnesPlatform {
            cart,
            helpers: RefCell::default(),
            table_calls: RefCell::default(),
            probed: RefCell::default(),
            returns: RefCell::default(),
            depth: Cell::new(0),
        }
    }

    /// The ROM byte at a bus address. A small ROM repeats through the
    /// address space, but games run where the ROM itself is, so the repeats
    /// do not count: a jump there is taken for data read as code.
    fn byte(&self, addr: u32) -> Option<u8> {
        self.cart
            .rom_offset_unrepeated(addr)
            .map(|at| self.cart.rom()[at])
    }

    /// The target of the call at `loc`: `None` when the instruction is not
    /// a call, `Some(None)` for `jsr (abs,x)`.
    fn call_target(&self, loc: Loc) -> Option<Option<u32>> {
        let bank = loc.addr & 0xFF_0000;
        let operand = bank | (loc.addr.wrapping_add(1) & 0xFFFF);
        match self.byte(loc.addr)? {
            0x20 => Some(self.word(operand).map(|w| bank | w)),
            0x22 => Some(self.word(operand).and_then(|w| {
                let k = self.byte(bank | (loc.addr.wrapping_add(3) & 0xFFFF))?;
                Some((k as u32) << 16 | w)
            })),
            0xFC => Some(None),
            _ => None,
        }
    }

    /// How the routine at `entry` returns: every path from its entry is
    /// followed to a return, through the routines it calls.
    ///
    /// The code after a call runs in the mode the routine returns in, which
    /// is not always the mode it was called in, and decoding it in the
    /// wrong one turns real code into nonsense that jumps anywhere.
    fn returns(&self, entry: Loc) -> Returns {
        if let Some(known) = self.returns.borrow().get(&entry) {
            return known.clone();
        }
        // Until it is known (a routine that calls itself, or too deep to
        // follow): it may return in the mode it was called in.
        let unknown = Returns {
            modes: BTreeSet::from([Mode::from_bits(entry.space)]),
            open: true,
        };
        if self.depth.get() >= RETURNS_DEPTH {
            return unknown;
        }
        self.depth.set(self.depth.get() + 1);
        self.returns.borrow_mut().insert(entry, unknown);
        let mut found = Returns::default();
        let mut seen = BTreeSet::new();
        let mut work = vec![(entry, self.seed_state(entry))];
        while let Some((loc, mut state)) = work.pop() {
            if !seen.insert(loc) {
                continue;
            }
            let inst = match self.lift(loc) {
                Some(inst) if seen.len() <= RETURNS_MAX => inst,
                _ => {
                    found.open = true;
                    continue;
                }
            };
            let target = self.transfer(loc, &inst, &mut state);
            let fall = self.fall(loc, inst.next_addr(), &state);
            let (jump, falls) = match inst.exit {
                Exit::Illegal | Exit::Stop => continue,
                Exit::Next | Exit::Halt => (false, true),
                Exit::Branch { .. } => (true, true),
                Exit::Jump { kind, .. } => match kind {
                    JumpKind::Jump => (true, false),
                    JumpKind::Call { .. } => {
                        // `fall` already answers for the routine called.
                        if let Some(next) = fall {
                            work.push((next, self.after_call(loc, None, &state)));
                        }
                        continue;
                    }
                    JumpKind::Return => {
                        match state.mode() {
                            Some(mode) => found.modes.extend([mode]),
                            None => found.open = true,
                        }
                        continue;
                    }
                    JumpKind::ReturnFromInterrupt => continue,
                },
            };
            if jump {
                match target.and_then(|t| self.locate(loc, t, &state)) {
                    Some(to) => work.push((to, state.clone())),
                    None => found.open = true,
                }
            }
            if falls {
                match fall {
                    Some(next) => work.push((next, state)),
                    None => found.open = true,
                }
            }
        }
        self.depth.set(self.depth.get() - 1);
        self.returns.borrow_mut().insert(entry, found.clone());
        found
    }

    /// The mode the code after the call at `loc` runs in, made in `state`;
    /// `None` when the call does not return there.
    fn mode_after_call(&self, loc: Loc, target: Option<u32>, state: &SnesState) -> Option<Mode> {
        let caller = state.mode()?;
        // A table follows a call to a dispatch helper, not code.
        if self.is_table_call(loc) {
            self.table_calls.borrow_mut().insert(loc);
            return None;
        }
        // A routine reached through a table, or in RAM, is taken to return
        // in the mode it was called in. Where one does not, play shows the
        // code that follows.
        let Some(callee) = target.and_then(|t| self.code(caller, t)) else {
            return Some(caller);
        };
        let returns = self.returns(callee);
        if returns.modes.contains(&caller) || (returns.modes.is_empty() && returns.open) {
            Some(caller)
        } else {
            returns.modes.first().copied()
        }
    }

    /// The little-endian word at a bus address, within its bank.
    fn word(&self, addr: u32) -> Option<u32> {
        let next = (addr & 0xFF_0000) | (addr.wrapping_add(1) & 0xFFFF);
        Some(self.byte(addr)? as u32 | (self.byte(next)? as u32) << 8)
    }

    /// The location of ROM code at `addr` in `mode`.
    fn code(&self, mode: Mode, addr: u32) -> Option<Loc> {
        let addr = addr & 0xFF_FFFF;
        self.byte(addr).map(|_| cpu::loc(mode, addr))
    }

    /// Run the code at `start` on its own, in a [`Sandbox`], until it leaves
    /// through an indirect jump (or a return to an address it pushed
    /// itself), with `input` set to a value and everything else zero.
    ///
    /// Games dispatch through tables of addresses: a routine picks an entry
    /// by a register or a byte of RAM and jumps to it. Running the routine
    /// with the index at 0, 1, 2 and so on shows where each entry leads and
    /// which ROM bytes it is read from, whatever the table's layout.
    ///
    /// A common form has the table right after a call to a helper, which
    /// pulls its return address off the stack to find it. For that, `start`
    /// is the call (`after_call`): the routine must read ROM from where the
    /// call would return to, and go somewhere else. Otherwise `start` is a
    /// routine's entry, and the calls it makes are stepped over.
    fn probe(&self, start: Loc, after_call: bool, input: Option<(Input, u32)>) -> Option<Probe> {
        let mut regs = Registers::new(isa::REGISTERS);
        let mode = Mode::from_bits(start.space);
        let index = match input {
            Some((Input::Registers, v)) if mode.x => v & 0xFF,
            Some((Input::Registers, v)) => v,
            _ => 0,
        };
        for (reg, v) in [
            (isa::A, index),
            (isa::X, index),
            (isa::Y, index),
            (isa::S, 0x1F0),
            (isa::DBR, start.addr >> 16),
            (isa::FM, mode.m as u32),
            (isa::FX, mode.x as u32),
            (isa::FE, mode.e as u32),
        ] {
            regs.set(reg, v);
        }
        let mut bus = Sandbox {
            platform: self,
            ram: HashMap::new(),
            rom_reads: Vec::new(),
            ram_inputs: Vec::new(),
        };
        if let Some((Input::Ram(addr), v)) = input {
            bus.ram.insert(addr, v as u8);
        }
        let mut scratch = Scratch::default();
        // Where the call at `start` would return to, once it has run.
        let mut table = None;
        let mut pc = start.addr;
        for step in 0..HELPER_MAX {
            let opcode = self.byte(pc)?;
            let mode = Mode::of(&|r| regs.get(r));
            let inst = cpu::lift(mode, pc, &mut |a| self.byte(a).unwrap_or(0xDB));
            let s = regs.get(isa::S);
            let out = execute(&inst, &mut regs, &mut bus, &mut scratch);
            if out.event != Event::None {
                return None;
            }
            pc = out.next_pc & 0xFF_FFFF;
            match inst.exit {
                Exit::Jump {
                    kind: JumpKind::Call { ret },
                    ..
                } => {
                    if after_call && step == 0 {
                        table = Some(ret);
                        bus.rom_reads.clear();
                    } else if after_call {
                        return None;
                    } else {
                        // Step over the call, as if it did nothing.
                        regs.set(isa::S, s);
                        pc = ret;
                    }
                }
                _ if after_call && step == 0 => return None,
                // A return, or `jmp (abs)`, `jmp (abs,x)` or `jml [abs]`.
                Exit::Jump { kind, .. }
                    if kind == JumpKind::Return || matches!(opcode, 0x6C | 0x7C | 0xDC) =>
                {
                    if let Some(table) = table {
                        let first = bus.rom_reads.iter().min().copied()?;
                        if first < table
                            || first - table > 4 * index
                            || bus.rom_reads.iter().any(|&a| a >= first + 4)
                            || pc == table
                        {
                            return None;
                        }
                    }
                    let mode = Mode::of(&|r| regs.get(r));
                    return Some(Probe {
                        rom_reads: bus.rom_reads,
                        ram_inputs: bus.ram_inputs,
                        to: self.code(mode, pc)?,
                    });
                }
                _ => {}
            }
        }
        None
    }

    /// Whether the instruction at `loc` is a call to a routine that
    /// dispatches through a table following the call (so the call never
    /// returns there).
    fn is_table_call(&self, loc: Loc) -> bool {
        let Some(Some(callee)) = self.call_target(loc) else {
            return false;
        };
        let key = Loc {
            space: loc.space,
            addr: callee,
        };
        if let Some(&known) = self.helpers.borrow().get(&key) {
            return known;
        }
        let is = self.probe(loc, true, None).is_some();
        self.helpers.borrow_mut().insert(key, is);
        is
    }

    /// Where the dispatch at `start` ([`SnesPlatform::probe`]) leads for
    /// each index.
    ///
    /// The index is the first input that moves the ROM reads when it goes
    /// from 0 to 1; each read that moves is a table, stepping by that much
    /// per entry (a table of addresses, or separate tables of their low,
    /// high and bank bytes). Entries are followed while every table read is
    /// where its step puts it, and no table has reached the next one, code
    /// already found, or the lowest routine it points to further on.
    fn table_entries(&self, start: Loc, after_call: bool, map: &CodeMap) -> Vec<Loc> {
        let Some(base) = self.probe(start, after_call, None) else {
            return Vec::new();
        };
        let inputs =
            std::iter::once(Input::Registers).chain(base.ram_inputs.iter().map(|&a| Input::Ram(a)));
        for input in inputs {
            let Some(one) = self.probe(start, after_call, Some((input, 1))) else {
                continue;
            };
            if one.rom_reads.len() != base.rom_reads.len() {
                continue;
            }
            let steps: Vec<u32> = std::iter::zip(&base.rom_reads, &one.rom_reads)
                .map(|(&a, &b)| b.wrapping_sub(a))
                .collect();
            if steps.iter().all(|&s| s == 0) || steps.iter().any(|&s| s > 4) {
                continue;
            }
            let firsts = base.rom_reads.clone();
            let moving = |a: u32| std::iter::zip(&firsts, &steps).any(|(&f, &s)| f == a && s > 0);
            // An entry read as two or three bytes in a row steps by at
            // least as many, or the index is not this table's.
            if (0..steps.len()).any(|j| steps[j] == 1 && moving(firsts[j] + 1)) {
                continue;
            }
            // Where each table read must stop: at the start of the next
            // table, at the end of the bank, or at a routine it points to.
            let mut ends: Vec<u32> = std::iter::zip(&firsts, &steps)
                .map(|(&a, &s)| {
                    let next = firsts.iter().copied().filter(|&t| t >= a + s && moving(t));
                    next.min().unwrap_or((a & 0xFF_0000) + 0x1_0000)
                })
                .collect();
            let mut found = Vec::new();
            let mut entry = Some(base);
            for index in 0..TABLE_MAX {
                let Some(run) = entry.take() else { break };
                let in_table = run.rom_reads.len() == steps.len()
                    && (0..steps.len()).all(|j| {
                        let at = run.rom_reads[j];
                        at == firsts[j] + steps[j] * index
                            && (steps[j] == 0 || (at < ends[j] && !is_code(map, at)))
                    });
                if !in_table {
                    break;
                }
                for (j, end) in ends.iter_mut().enumerate() {
                    let (at, to) = (run.rom_reads[j], run.to.addr);
                    if steps[j] > 0 && to > at && to & 0xFF_0000 == at & 0xFF_0000 {
                        *end = (*end).min(to);
                    }
                }
                found.push(run.to);
                entry = self.probe(start, after_call, Some((input, index + 1)));
            }
            return found;
        }
        Vec::new()
    }

    /// Entries of the tables of every dispatch found so far: those that
    /// follow a call to a helper, and those of routines that dispatch
    /// through a table of their own.
    fn probed_table_entries(&self, map: &CodeMap) -> Vec<Loc> {
        let mut found = Vec::new();
        for &site in self.table_calls.borrow().iter() {
            found.extend(self.table_entries(site, true, map));
        }
        for &routine in &map.functions {
            if self.probed.borrow_mut().insert(routine) {
                found.extend(self.table_entries(routine, false, map));
            }
        }
        found
    }
}

/// Whether an instruction was found at `addr`, in any mode.
fn is_code(map: &CodeMap, addr: u32) -> bool {
    Mode::ALL
        .iter()
        .any(|&mode| map.contains(cpu::loc(mode, addr)))
}

impl Platform for SnesPlatform<'_> {
    type State = SnesState;

    const OPCODES: usize = 256;

    fn opcode(&self, loc: Loc) -> Option<usize> {
        self.byte(loc.addr).map(usize::from)
    }

    fn lift(&self, loc: Loc) -> Option<Inst> {
        if loc.space == RAM_SPACE {
            return None;
        }
        let opcode = self.byte(loc.addr)?;
        let mut inst = lift_rom(self.cart, loc);
        // `brk`, `cop`, `wdm` and `stp` are what data read as code runs
        // into, not what games run: discovery stops there. (Where a game
        // does use one, play shows the code beyond it.) So is a run of
        // `$FF`, the filler of unused ROM, which reads as `sbc $ffffff,x`.
        let filler =
            opcode == 0xFF && (1..4).all(|i| self.byte(loc.addr.wrapping_add(i)) == Some(0xFF));
        if matches!(opcode, 0x00 | 0x02 | 0x42 | 0xDB) || filler {
            inst.exit = Exit::Illegal;
        }
        Some(inst)
    }

    fn fall(&self, loc: Loc, addr: u32, state: &SnesState) -> Option<Loc> {
        let mode = match self.call_target(loc) {
            Some(target) => self.mode_after_call(loc, target, state)?,
            None => state.mode()?,
        };
        // The program counter wraps within the bank.
        self.code(mode, (loc.addr & 0xFF_0000) | (addr & 0xFFFF))
    }

    fn straight_on(&self, loc: Loc, inst: &Inst) -> Option<Loc> {
        // In the mode the instruction leaves, when that is known.
        let mut state = self.seed_state(loc);
        self.transfer(loc, inst, &mut state);
        let next = (loc.addr & 0xFF_0000) | (inst.next_addr() & 0xFFFF);
        self.code(state.mode()?, next)
    }

    fn seed_state(&self, loc: Loc) -> SnesState {
        SnesState::in_mode(Mode::from_bits(loc.space))
    }

    fn transfer(&self, loc: Loc, inst: &Inst, state: &mut SnesState) -> Option<u32> {
        let load = |a: u32| self.byte(a).map(u32::from);
        let ev = eval::eval(inst, &mut state.consts, &load);
        let mode = Mode::from_bits(loc.space);
        match self.byte(loc.addr) {
            // php
            Some(0x08) if state.pushed.len() < PUSHED_MAX => {
                state.pushed.push((mode.m as u32, mode.x as u32));
            }
            // plp: the flags the matching php saved. (Emulation mode keeps
            // its widths whatever is pulled.)
            Some(0x28) if !mode.e => {
                if let Some((m, x)) = state.pushed.pop() {
                    state.consts.regs[isa::FM.0 as usize] = Some(m as u64);
                    state.consts.regs[isa::FX.0 as usize] = Some(x as u64);
                }
            }
            _ => {}
        }
        ev.target
    }

    fn locate(&self, _from: Loc, addr: u32, state: &SnesState) -> Option<Loc> {
        self.code(state.mode()?, addr)
    }

    fn after_call(&self, call_site: Loc, _callee: Option<Loc>, before: &SnesState) -> SnesState {
        // In the mode `fall` found for the code after the call.
        let target = self.call_target(call_site).flatten();
        let mut after = match self.mode_after_call(call_site, target, before) {
            Some(mode) => SnesState::in_mode(mode),
            None => SnesState {
                consts: Consts::unknown(isa::REGISTERS),
                pushed: Vec::new(),
            },
        };
        after.pushed = before.pushed.clone();
        after
    }
}

/// Lift the instruction at `loc` from the ROM. Bytes outside the ROM read
/// as `STP`.
pub fn lift_rom(cart: &Cartridge, loc: Loc) -> Inst {
    cpu::lift(Mode::from_bits(loc.space), loc.addr, &mut |a| {
        cart.rom_offset(a).map_or(0xDB, |at| cart.rom()[at])
    })
}

/// The reset entry point, and the native-mode NMI and IRQ handlers in each
/// mode they can be entered in (an interrupt keeps the widths of the code
/// it interrupts).
pub fn entry_points(cart: &Cartridge) -> Vec<Loc> {
    let platform = SnesPlatform::new(cart);
    let mut entries = Vec::new();
    if let Some(reset) = platform.word(isa::RESET_VECTOR as u32) {
        entries.extend(platform.code(Mode::EMULATION, reset));
    }
    for vector in [isa::NATIVE_NMI_VECTOR, isa::NATIVE_IRQ_VECTOR] {
        if let Some(handler) = platform.word(vector as u32) {
            entries.extend((0..4).filter_map(|bits| platform.code(Mode::from_bits(bits), handler)));
        }
    }
    entries
}

/// Everything reachable from the vectors, the disassembly's `symbols` and
/// the `learned` locations (from play), and through the jump tables of
/// indexed indirect jumps and of dispatch helpers.
pub fn discover(rom: &[u8], symbols: &[Loc], learned: &[Loc]) -> Result<CodeMap, String> {
    let cart = Cartridge::new(rom).map_err(|e| e.to_string())?;
    let platform = SnesPlatform::new(&cart);
    let mut d = Discovery::new(&platform);
    for loc in entry_points(&cart) {
        d.seed(loc, Origin::Entry);
    }
    for &loc in learned {
        if loc.space != RAM_SPACE {
            d.seed(loc, Origin::Trace);
        }
    }
    for &loc in symbols {
        d.seed(loc, Origin::Symbol);
    }
    d.process();
    loop {
        let mut added = false;
        let mut entries = indexed_table_entries(&platform, d.map());
        entries.extend(platform.probed_table_entries(d.map()));
        for loc in entries {
            if !d.map().contains(loc) && d.seed(loc, Origin::Table) {
                added = true;
            }
        }
        if !added {
            break;
        }
        d.process();
    }
    let map = d.finish();
    // Data read as code jumps anywhere, and what it reaches does too. Real
    // code is a fraction of the ROM; more than this is not code.
    if map.insts.len() > cart.rom().len() / 4 {
        return Err(format!(
            "discovery ran away: {} instructions in a ROM of {} bytes",
            map.insts.len(),
            cart.rom().len()
        ));
    }
    Ok(map)
}

/// Entries of the tables `jmp (abs,x)` and `jsr (abs,x)` jump through.
///
/// The table is in the program bank, at the instruction's operand. Entries
/// are read from its start while each is an address in the ROM, the table
/// has not reached code already found, and it has not reached the lowest
/// routine it points to further on (a table is often followed directly by
/// its routines). The routines run in the mode of the jump. Data taken for
/// code costs size, never correctness.
fn indexed_table_entries(platform: &SnesPlatform, map: &CodeMap) -> Vec<Loc> {
    let mut found = Vec::new();
    for site in &map.indirect {
        let at = site.loc.addr;
        if !matches!(platform.byte(at), Some(0x7C | 0xFC)) {
            continue;
        }
        let bank = at & 0xFF_0000;
        let Some(table) = platform.word(bank | (at.wrapping_add(1) & 0xFFFF)) else {
            continue;
        };
        let mut end = 0x1_0000;
        for i in 0..TABLE_MAX {
            let entry_at = table + 2 * i;
            if entry_at + 1 >= end || is_code(map, bank | entry_at) {
                break;
            }
            let Some(target) = platform.word(bank | entry_at) else {
                break;
            };
            let Some(loc) = platform.code(Mode::from_bits(site.loc.space), bank | target) else {
                break;
            };
            if target > table {
                end = end.min(target);
            }
            found.push(loc);
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A LoROM image with `code` at `$00:8000` (the reset vector) and NMI
    /// and IRQ vectors pointing at an `rti` at `$00:FF00`.
    fn rom(code: &[u8]) -> Vec<u8> {
        let mut rom = vec![0xDBu8; 0x1_0000];
        rom[..code.len()].copy_from_slice(code);
        rom[0x7F00] = 0x40;
        let header = 0x7FC0;
        rom[header..header + 21].copy_from_slice(b"TEST                 ");
        rom[header + 0x15..header + 0x20]
            .copy_from_slice(&[0x20, 0, 8, 0, 1, 0, 0, 0xFF, 0xFF, 0, 0]);
        for vector in [0x7FEA, 0x7FEE] {
            rom[vector..vector + 2].copy_from_slice(&[0x00, 0xFF]);
        }
        rom[0x7FFC..0x7FFE].copy_from_slice(&[0x00, 0x80]);
        rom
    }

    fn at(mode: u16, addr: u32) -> Loc {
        Loc { space: mode, addr }
    }

    #[test]
    fn follows_the_mode() {
        // clc ; xce ; rep #$30 ; lda #$1234 ; sep #$20 ; lda #$12 ; stp
        let code = [
            0x18, 0xFB, 0xC2, 0x30, 0xA9, 0x34, 0x12, 0xE2, 0x20, 0xA9, 0x12, 0xDB,
        ];
        let map = discover(&rom(&code), &[], &[]).unwrap();
        // Emulation mode up to xce, native 8-bit until rep, then 16-bit.
        assert!(map.contains(at(7, 0x8000)) && map.contains(at(7, 0x8001)));
        assert!(map.contains(at(3, 0x8002)));
        assert_eq!(map.insts.get(&at(0, 0x8004)), Some(&3));
        assert!(map.contains(at(0, 0x8007)));
        assert_eq!(map.insts.get(&at(1, 0x8009)), Some(&2));
        assert!(map.contains(at(1, 0x800B)));
        // The interrupt handlers are entered in any native mode.
        assert!((0..4).all(|mode| map.contains(at(mode, 0xFF00))));
    }

    #[test]
    fn plp_restores_the_pushed_mode() {
        // clc ; xce ; php ; rep #$30 ; plp ; lda #$12 ; stp
        let code = [0x18, 0xFB, 0x08, 0xC2, 0x30, 0x28, 0xA9, 0x12, 0xDB];
        let map = discover(&rom(&code), &[], &[]).unwrap();
        assert!(map.contains(at(0, 0x8005)));
        assert_eq!(map.insts.get(&at(3, 0x8006)), Some(&2));
        // Without the php the mode after plp is not known.
        let code = [0x18, 0xFB, 0x28, 0xA9, 0x12, 0xDB];
        let map = discover(&rom(&code), &[], &[]).unwrap();
        assert!(map.contains(at(3, 0x8002)));
        assert!(
            Mode::ALL
                .iter()
                .all(|m| !map.contains(at(m.bits(), 0x8003)))
        );
    }

    #[test]
    fn reads_tables_after_calls_to_a_dispatch_helper() {
        // clc ; xce ; jsr $8010 ; .dw $800a, $800b ; rts ; rts
        let mut code = vec![
            0x18, 0xFB, 0x20, 0x10, 0x80, 0x0A, 0x80, 0x0B, 0x80, 0xEA, 0x60, 0x60,
        ];
        code.resize(0x10, 0xDB);
        // The helper: asl a ; tay ; pla ; sta $00 ; pla ; sta $01 ; iny ;
        // lda ($00),y ; pha ; iny ; lda ($00),y ; sta $01 ; pla ; sta $00 ;
        // jmp ($0000)
        code.extend([
            0x0A, 0xA8, 0x68, 0x85, 0x00, 0x68, 0x85, 0x01, 0xC8, 0xB1, 0x00, 0x48, 0xC8, 0xB1,
            0x00, 0x85, 0x01, 0x68, 0x85, 0x00, 0x6C, 0x00, 0x00,
        ]);
        let map = discover(&rom(&code), &[], &[]).unwrap();
        assert!(map.contains(at(3, 0x800A)) && map.contains(at(3, 0x800B)));
        // The table is not taken for code, and ends at its first routine.
        assert!(!map.contains(at(3, 0x8005)) && !map.contains(at(3, 0x8009)));
    }

    #[test]
    fn table_routines_may_change_mode() {
        // clc ; xce ; jmp ($8005,x) ; .dw $8007 ; rep #$20 ; lda #$0000 ; rts
        // Read in the table's 8-bit mode, the routine would run into a brk.
        let code = [
            0x18, 0xFB, 0x7C, 0x05, 0x80, 0x07, 0x80, 0xC2, 0x20, 0xA9, 0x00, 0x00, 0x60,
        ];
        let map = discover(&rom(&code), &[], &[]).unwrap();
        assert!(map.contains(at(3, 0x8007)));
        assert_eq!(map.insts.get(&at(2, 0x8009)), Some(&3));
        assert!(map.contains(at(2, 0x800C)));
    }

    #[test]
    fn reads_indexed_jump_tables() {
        // clc ; xce ; jmp ($8005,x) ; .dw $8009, $800a ; rts ; nop ; rts
        let code = [
            0x18, 0xFB, 0x7C, 0x05, 0x80, 0x09, 0x80, 0x0A, 0x80, 0x60, 0xEA, 0x60,
        ];
        let map = discover(&rom(&code), &[], &[]).unwrap();
        assert!(map.contains(at(3, 0x8009)) && map.contains(at(3, 0x800A)));
        // The table ends where its first routine starts.
        assert!(!map.contains(at(3, 0x8005)));
    }
}
