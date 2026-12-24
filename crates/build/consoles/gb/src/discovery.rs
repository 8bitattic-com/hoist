//! Game Boy code discovery: ROM bank tracking, symbol seeds and traces on top
//! of the generic driver in `hoist-discovery`.
//!
//! Locations use the ROM bank as their space: bank 0 for 0x0000..=0x3FFF and
//! the switchable bank for 0x4000..=0x7FFF. Code running from RAM is not in
//! the ROM image, so it is reported separately.
//!
//! Bank model:
//! - Code in a switchable bank always runs with that bank mapped (it is
//!   executing from it), so its targets in 0x4000..=0x7FFF are in the same bank.
//! - Code in bank 0 tracks the mapped bank through writes to the MBC bank
//!   register and through calls to small "bank setter" routines (such as
//!   Pokémon's `BankswitchCommon`), and assumes other calls leave it unchanged.
//! - Without a mapper, bank 1 is always mapped.
//! - Code that runs on from bank 0 past 0x3FFF is in the mapped bank from
//!   there. An instruction across that boundary has bytes that change with
//!   the bank, so it is left to the interpreter, unless there is no mapper.

use hoist_discovery::RAM_SPACE;
use hoist_discovery::eval::{self, Consts};
use hoist_discovery::play::CodeLikeness;
use hoist_discovery::{CodeMap, Discovery, Loc, Origin, Platform, State};
use hoist_gb::header::{Header, Mapper};
use hoist_gb::mbc;
use hoist_ir::{Exit, Inst, Isa, JumpKind};
use hoist_isa_sm83::{A, H, L, REGISTERS, Sm83};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, PartialEq)]
pub struct GbState {
    pub consts: Consts,
    /// ROM bank mapped at 0x4000 while running bank-0 code, if known.
    pub bank: Option<u16>,
}

impl State for GbState {
    fn merge(&mut self, other: &Self) -> bool {
        let mut changed = self.consts.merge(&other.consts);
        if self.bank.is_some() && self.bank != other.bank {
            self.bank = None;
            changed = true;
        }
        changed
    }
}

/// The byte at CPU address `addr` (below 0x8000) of ROM bank `space`.
fn rom_byte(rom: &[u8], space: u16, addr: u32) -> Option<u8> {
    let off = if addr < 0x4000 {
        addr as usize
    } else if addr < 0x8000 {
        space as usize * 0x4000 + (addr as usize - 0x4000)
    } else {
        return None;
    };
    rom.get(off).copied()
}

/// Decode the instruction at `loc` in the ROM (bytes past it read as 0xFF).
/// One that starts in bank 0 and ends past it is read with bank 1 mapped:
/// discovery finds those only where it always is.
pub fn lift_rom(rom: &[u8], loc: Loc) -> Inst {
    Sm83.lift(loc.addr, &mut |a| {
        rom_byte(rom, loc.space.max(1), a & 0xFFFF).unwrap_or(0xFF)
    })
}

pub struct GbPlatform<'a> {
    rom: &'a [u8],
    banks: u16,
    mapper: Mapper,
    setters: RefCell<HashMap<Loc, bool>>,
}

impl<'a> GbPlatform<'a> {
    pub fn new(rom: &'a [u8], header: &Header) -> Self {
        GbPlatform {
            rom,
            banks: (rom.len() / 0x4000).max(2) as u16,
            mapper: header.cartridge.mapper,
            setters: RefCell::new(HashMap::new()),
        }
    }

    /// The bank at 0x4000..=0x7FFF, on a cartridge that can't change it.
    fn fixed_bank(&self) -> Option<u16> {
        (self.mapper == Mapper::RomOnly).then_some(1)
    }

    /// The bank at 0x4000..=0x7FFF for code in bank `space`, if that alone tells.
    fn high_bank(&self, space: u16) -> Option<u16> {
        if space != 0 {
            Some(space)
        } else {
            self.fixed_bank()
        }
    }

    /// The byte at CPU address `addr` as code in bank `space` sees it, if
    /// that alone tells.
    fn rom_byte(&self, space: u16, addr: u32) -> Option<u8> {
        let bank = if addr < 0x4000 {
            0
        } else {
            self.high_bank(space)?
        };
        rom_byte(self.rom, bank, addr)
    }

    /// Location of a CPU address in 0x0000..=0x7FFF for code in bank `space`.
    /// Where that doesn't tell which bank is mapped, the location is in bank
    /// 0 past its end, where [`Platform::lift`] finds no code.
    pub fn loc(&self, addr: u16, space: u16) -> Loc {
        Loc {
            space: if addr < 0x4000 {
                0
            } else {
                self.high_bank(space).unwrap_or(0)
            },
            addr: addr as u32,
        }
    }

    /// The bank selected by a write of `value` to `addr`, if `addr` is the bank register.
    fn bank_write(&self, addr: u32, value: Option<u32>) -> Option<Option<u16>> {
        if addr > 0xFFFF || !mbc::is_rom_bank_register(self.mapper, addr as u16) {
            return None;
        }
        Some(value.map(|v| self.selected(v as u8)))
    }

    /// The bank a write of `v` to the bank register maps.
    fn selected(&self, v: u8) -> u16 {
        mbc::rom_bank_selected(self.mapper, v) % self.banks
    }

    /// The bank a bank setter maps when given `a`: bank 0 may give bank 1.
    /// Any other bank the register alone can't select (MBC1's higher ones)
    /// takes a second register too, which isn't tracked, so it can't be told.
    fn set_by_setter(&self, a: u8) -> Option<u16> {
        let bank = self.selected(a);
        (a == 0 || bank == a as u16 % self.banks).then_some(bank)
    }

    /// Whether `loc` is a short routine that maps the bank given in A and returns.
    fn is_bank_setter(&self, loc: Loc) -> bool {
        if let Some(&v) = self.setters.borrow().get(&loc) {
            return v;
        }
        let probe = |a: u32| -> bool {
            let mut consts = Consts::unknown(REGISTERS);
            consts.regs[A.0 as usize] = Some(a as u64);
            let mut at = loc;
            let mut set = false;
            for _ in 0..8 {
                let Some(inst) = Platform::lift(self, at) else {
                    return false;
                };
                let ev = eval::eval(&inst, &mut consts, &|_| None);
                for s in &ev.stores {
                    if let Some(addr) = s.addr
                        && let Some(bank) = self.bank_write(addr, s.value)
                    {
                        set = bank == Some(self.selected(a as u8));
                    }
                }
                match inst.exit {
                    Exit::Next => {
                        at = self.loc(inst.next_addr() as u16, at.space);
                    }
                    Exit::Jump {
                        kind: JumpKind::Return,
                        ..
                    } => return set,
                    _ => return false,
                }
            }
            false
        };
        let v = probe(0x11) && probe(0x22);
        self.setters.borrow_mut().insert(loc, v);
        v
    }
}

impl Platform for GbPlatform<'_> {
    type State = GbState;

    /// Every opcode, plus 0x100 more for the CB-prefixed ones.
    const OPCODES: usize = 0x200;

    fn opcode(&self, loc: Loc) -> Option<usize> {
        let b = self.rom_byte(loc.space, loc.addr)?;
        if b == 0xCB {
            Some(0x100 + self.rom_byte(loc.space, loc.addr + 1)? as usize)
        } else {
            Some(b as usize)
        }
    }

    fn lift(&self, loc: Loc) -> Option<Inst> {
        // Bank 0 runs at 0x0000..=0x3FFF and the others at 0x4000..=0x7FFF.
        if loc.space == RAM_SPACE || (loc.space == 0) != (loc.addr < 0x4000) {
            return None;
        }
        self.rom_byte(loc.space, loc.addr)?;
        let inst = lift_rom(self.rom, loc);
        // All of it must be there, not run on into a bank that may change or
        // into video RAM.
        self.rom_byte(loc.space, inst.next_addr() - 1)?;
        Some(inst)
    }

    fn fall(&self, loc: Loc, addr: u32, state: &GbState) -> Option<Loc> {
        self.locate(loc, addr, state)
    }

    fn straight_on(&self, loc: Loc, inst: &Inst) -> Option<Loc> {
        let next = self.loc(inst.next_addr() as u16, loc.space);
        // Bank 0 has code all the way up to a bank that can't be told.
        (next.space != 0 || self.lift(next).is_some()).then_some(next)
    }

    fn seed_state(&self, loc: Loc) -> GbState {
        GbState {
            consts: Consts::unknown(REGISTERS),
            bank: self.high_bank(loc.space),
        }
    }

    fn transfer(&self, loc: Loc, inst: &Inst, state: &mut GbState) -> Option<u32> {
        let bank = if loc.space != 0 {
            Some(loc.space)
        } else {
            state.bank
        };
        let load = |a: u32| -> Option<u32> {
            if a < 0x4000 {
                self.rom_byte(0, a).map(u32::from)
            } else if a < 0x8000 {
                bank.and_then(|b| self.rom_byte(b, a)).map(u32::from)
            } else {
                None
            }
        };
        let ev = eval::eval(inst, &mut state.consts, &load);
        for s in &ev.stores {
            // A store to an unknown address could hit the bank register, but code
            // that does so is vanishingly rare; assume it does not.
            if let Some(addr) = s.addr
                && let Some(b) = self.bank_write(addr, s.value)
            {
                state.bank = b;
            }
        }
        ev.target
    }

    fn locate(&self, from: Loc, addr: u32, state: &GbState) -> Option<Loc> {
        match addr {
            0x0000..=0x3FFF => Some(Loc { space: 0, addr }),
            0x4000..=0x7FFF if from.space != 0 => Some(Loc {
                space: from.space,
                addr,
            }),
            0x4000..=0x7FFF => state.bank.map(|b| Loc { space: b, addr }),
            _ => None,
        }
    }

    fn after_call(&self, call_site: Loc, callee: Option<Loc>, before: &GbState) -> GbState {
        let mut s = GbState {
            consts: Consts::unknown(REGISTERS),
            bank: before.bank,
        };
        if call_site.space == 0
            && let Some(c) = callee
            && self.is_bank_setter(c)
        {
            s.bank = before.consts.regs[A.0 as usize].and_then(|a| self.set_by_setter(a as u8));
        }
        s
    }
}

/// Hardware entry points: reset vector, RST vectors and interrupt vectors.
pub fn entry_points() -> Vec<Loc> {
    let mut v = vec![Loc {
        space: 0,
        addr: 0x0100,
    }];
    v.extend((0..8).map(|i| Loc {
        space: 0,
        addr: i * 8,
    }));
    v.extend((0..5).map(|i| Loc {
        space: 0,
        addr: hoist_isa_sm83::interrupt_vector(i) as u32,
    }));
    v
}

/// Everything reachable from the entry points, the disassembly's `symbols`
/// and the `learned` locations (from play).
pub fn discover(rom: &[u8], header: &Header, symbols: &[Loc], learned: &[Loc]) -> CodeMap {
    let platform = GbPlatform::new(rom, header);
    let mut d = Discovery::new(&platform);
    for loc in entry_points() {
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
    // Guessed table entries must also look like the code found so far.
    let looks = CodeLikeness::learn(&platform, d.map().insts.keys());
    // Jump tables: keep reading address tables next to indirect jumps until
    // no new code turns up. A disassembly's labels already name every
    // routine, and guessing on top of them only adds data compiled as code.
    let mut scanned = HashSet::new();
    while symbols.is_empty() {
        let found = jump_table_entries(&platform, &d, &mut scanned);
        let mut added = false;
        for loc in found {
            if looks.score(&platform, loc) < GUESS_LIKENESS_MIN {
                continue;
            }
            if !d.map().contains(loc) && d.seed(loc, Origin::Table) {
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

/// Least [`CodeLikeness::score`] for an entry of a table guessed from the
/// code around an indirect jump to count as code. On Pokemon Yellow,
/// measured against its disassembly, real code scored above 1 and most data
/// below; guessed tables are wrong often enough to need more.
const GUESS_LIKENESS_MIN: f64 = 3.0;

/// Instructions looked at before a dispatch site for the table's address.
const TABLE_WINDOW: usize = 8;
/// Most instructions from a far-call routine's start to its `jp hl`.
const FAR_CALL_DISTANCE: usize = 24;
/// Most entries read from one table.
const TABLE_MAX: u32 = 256;

/// Find jump-table entries the code map does not reach yet.
///
/// Games choose a routine by index from a table of addresses, then jump
/// through a register (`jp hl`), often inside a shared "jump table" helper.
/// Discovery cannot follow that, so this heuristic does:
///
/// - A *dispatcher* is a function containing an indirect jump or call.
/// - A *dispatch site* is that indirect jump, or a call or jump to a dispatcher.
/// - The table's address is a 16-bit constant loaded shortly before the site
///   (`ld hl, Table`). For calls, the table may also follow the call inline.
/// - Entries are read while each is a plausible code address; the first that
///   is not ends the table.
///
/// Treating data as code costs module size, never correctness, so the
/// heuristic leans towards finding too much.
fn jump_table_entries(
    p: &GbPlatform,
    d: &Discovery<GbPlatform>,
    scanned: &mut HashSet<Loc>,
) -> Vec<Loc> {
    let map = d.map();
    let byte = |loc: Loc, a: u32| p.rom_byte(loc.space, a);
    let word = |loc: Loc, a: u32| Some(byte(loc, a)? as u16 | (byte(loc, a + 1)? as u16) << 8);
    // Follow `jp nn` stubs (such as a restart vector that jumps to the real routine).
    let resolve = |mut loc: Loc| {
        for _ in 0..4 {
            if byte(loc, loc.addr) != Some(0xC3) {
                break;
            }
            let Some(t) = word(loc, loc.addr + 1) else {
                break;
            };
            loc = p.loc(t, loc.space);
        }
        loc
    };
    // Dispatchers: functions whose straight-line code (following `jp nn`, not
    // calls) reaches an indirect jump or call.
    let indirect: HashSet<Loc> = map
        .indirect
        .iter()
        .filter(|s| !matches!(s.kind, JumpKind::Return | JumpKind::ReturnFromInterrupt))
        .map(|s| s.loc)
        .collect();
    // Walks into calls too, so a far-call routine that calls a `jp hl` helper counts.
    // Returns `None` if no indirect jump is reached, else whether the code on
    // the way indexes a table (`add hl, rr`), which a far call does not.
    let reaches_indirect = |start: Loc| {
        let mut todo = vec![start];
        let mut seen = HashSet::new();
        let mut indexes = false;
        while let Some(mut loc) = todo.pop() {
            for _ in 0..32 {
                if indirect.contains(&loc) {
                    return Some((indexes, seen.len()));
                }
                if !seen.insert(loc) || seen.len() > 48 {
                    break;
                }
                indexes |= matches!(byte(loc, loc.addr), Some(0x09 | 0x19 | 0x29));
                let Some(inst) = p.lift(loc) else { break };
                let next = p.loc(inst.next_addr() as u16, loc.space);
                let target = match byte(loc, loc.addr) {
                    Some(0xC3 | 0xCD) => word(loc, loc.addr + 1).map(|t| p.loc(t, loc.space)),
                    Some(op) if op & 0xC7 == 0xC7 => Some(Loc {
                        space: 0,
                        addr: (op & 0x38) as u32,
                    }),
                    _ => None,
                };
                loc = match inst.exit {
                    Exit::Next | Exit::Branch { .. } => next,
                    Exit::Jump {
                        kind: JumpKind::Call { .. },
                        ..
                    } => {
                        todo.extend(target);
                        next
                    }
                    Exit::Jump { .. } => match target {
                        Some(t) => t,
                        None => break,
                    },
                    _ => break,
                };
            }
        }
        None
    };
    // An inline-table dispatcher takes the table's address from the return
    // address: it pops it (`pop hl`/`pop de`/`pop bc`) before calling anything.
    let pops_return = |mut loc: Loc| {
        for _ in 0..16 {
            match byte(loc, loc.addr) {
                Some(0xC1 | 0xD1 | 0xE1) => return true,
                Some(0xC3) => match word(loc, loc.addr + 1) {
                    Some(t) => {
                        loc = p.loc(t, loc.space);
                        continue;
                    }
                    None => return false,
                },
                _ => {}
            }
            let Some(inst) = p.lift(loc) else {
                return false;
            };
            if !matches!(inst.exit, Exit::Next | Exit::Branch { .. }) {
                return false;
            }
            loc = p.loc(inst.next_addr() as u16, loc.space);
        }
        false
    };
    let dispatchers: HashMap<Loc, (bool, usize)> = map
        .functions
        .iter()
        .copied()
        .chain(entry_points())
        .filter_map(|f| Some((f, reaches_indirect(f)?)))
        .collect();
    // Dispatch sites: (where, an inline table's address, whether the code
    // indexes a table, whether it is a far call).
    let mut sites: Vec<(Loc, Option<Loc>, bool, bool)> = map
        .indirect
        .iter()
        .filter(|s| !matches!(s.kind, JumpKind::Return | JumpKind::ReturnFromInterrupt))
        .map(|s| (s.loc, None, true, false))
        .collect();
    for (&loc, &len) in &map.insts {
        let Some(op) = byte(loc, loc.addr) else {
            continue;
        };
        let target = match op {
            0xCD | 0xC4 | 0xCC | 0xD4 | 0xDC | 0xC3 => {
                let lo = byte(loc, loc.addr + 1).unwrap_or(0) as u16;
                let hi = byte(loc, loc.addr + 2).unwrap_or(0) as u16;
                lo | hi << 8
            }
            op if op & 0xC7 == 0xC7 => (op & 0x38) as u16,
            _ => continue,
        };
        let callee = resolve(p.loc(target, loc.space));
        if let Some(&(indexes, distance)) = dispatchers.get(&callee) {
            let inline = (indexes && op != 0xC3 && pops_return(callee)).then_some(Loc {
                space: loc.space,
                addr: loc.addr + len,
            });
            // A far-call routine jumps to HL within a few instructions; a
            // long routine that merely uses HL (to print text, say) is not one.
            sites.push((loc, inline, indexes, distance <= FAR_CALL_DISTANCE));
        }
    }
    let mut out = Vec::new();
    // Only trust dispatch sites in code reached some other way than through
    // a guessed table: guessed code that happens to look like a dispatch
    // would otherwise pull in more guesses, and so on.
    sites.retain(|(site, ..)| d.origin(*site) != Some(Origin::Table));
    for (site, inline, indexes, far) in sites {
        // A far call: the routine's address in HL, and its bank in a register.
        if let Some(st) = d.state(site).filter(|_| far && !indexes) {
            let r = &st.consts.regs;
            if let (Some(h), Some(l)) = (r[H.0 as usize], r[L.0 as usize]) {
                let hl = (h << 8 | l) as u16;
                match hl {
                    0x0000..=0x3FFF => out.push(Loc {
                        space: 0,
                        addr: hl as u32,
                    }),
                    0x4000..=0x7FFF => {
                        // The bank is almost always passed in A.
                        let banks = r[A.0 as usize]
                            .into_iter()
                            .map(|b| b as u16)
                            .filter(|&b| b > 0 && b < p.banks)
                            .chain((site.space != 0).then_some(site.space))
                            .chain(st.bank);
                        for b in banks {
                            let loc = Loc {
                                space: b,
                                addr: hl as u32,
                            };
                            if plausible(p, loc) {
                                out.push(loc);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        let mut tables: Vec<(Loc, bool)> = inline.into_iter().map(|t| (t, true)).collect();
        let window = if indexes { TABLE_WINDOW } else { 0 };
        for (&loc, _) in map.insts.range(..site).rev().take(window) {
            if loc.space != site.space || site.addr - loc.addr > 64 {
                break;
            }
            if matches!(byte(loc, loc.addr), Some(0x01 | 0x11 | 0x21)) {
                let lo = byte(loc, loc.addr + 1).unwrap_or(0) as u16;
                let hi = byte(loc, loc.addr + 2).unwrap_or(0) as u16;
                let t = lo | hi << 8;
                match t {
                    0x0000..=0x3FFF => tables.push((
                        Loc {
                            space: 0,
                            addr: t as u32,
                        },
                        false,
                    )),
                    0x4000..=0x7FFF if site.space != 0 => tables.push((
                        Loc {
                            space: site.space,
                            addr: t as u32,
                        },
                        false,
                    )),
                    _ => {}
                }
            }
        }
        for (table, inline) in tables {
            if scanned.insert(table) {
                read_table(p, map, table, inline, &mut out);
            }
        }
    }
    out
}

/// Read code addresses from a table at `table` until one is not plausible.
/// An inline table directly follows its call, where discovery has also
/// decoded the table's bytes as the code after the call, so known code does
/// not end it.
fn read_table(p: &GbPlatform, map: &CodeMap, table: Loc, inline: bool, out: &mut Vec<Loc>) {
    for i in 0..TABLE_MAX {
        let at = table.addr + 2 * i;
        // A table ends where known code begins.
        if i > 0
            && !inline
            && map.contains(Loc {
                space: table.space,
                addr: at,
            })
        {
            break;
        }
        let (Some(lo), Some(hi)) = (p.rom_byte(table.space, at), p.rom_byte(table.space, at + 1))
        else {
            break;
        };
        if (table.addr < 0x4000) != (at < 0x4000) {
            break;
        }
        let w = lo as u16 | (hi as u16) << 8;
        let entry = match w {
            0x0000 => break,
            0x0001..=0x3FFF => Loc {
                space: 0,
                addr: w as u32,
            },
            0x4000..=0x7FFF if table.space != 0 => Loc {
                space: table.space,
                addr: w as u32,
            },
            _ => break,
        };
        if !plausible(p, entry) {
            break;
        }
        out.push(entry);
    }
}

/// Whether straight-line code from `loc` looks like real code for a while.
///
/// Stricter than "no illegal opcode", because a wrong table entry pulls in
/// everything it appears to call. Rejected: `rst $38` (0xFF, the usual
/// padding byte), `stop`, loads of a register into itself, and jumps or calls
/// to addresses where code never runs (video RAM, cartridge RAM, I/O).
fn plausible(p: &GbPlatform, mut loc: Loc) -> bool {
    for _ in 0..64 {
        let Some(inst) = p.lift(loc) else {
            return false;
        };
        let Some(op) = p.rom_byte(loc.space, loc.addr) else {
            return false;
        };
        if matches!(
            op,
            0xFF | 0x10 | 0x40 | 0x49 | 0x52 | 0x5B | 0x64 | 0x6D | 0x7F
        ) {
            return false;
        }
        let byte = |i: u32| p.rom_byte(loc.space, loc.addr + i).unwrap_or(0);
        let target = match op {
            0xC3 | 0xC2 | 0xCA | 0xD2 | 0xDA | 0xCD | 0xC4 | 0xCC | 0xD4 | 0xDC => {
                Some(byte(1) as u16 | (byte(2) as u16) << 8)
            }
            _ => None,
        };
        if let Some(t) = target {
            let code = t < 0x8000 || (0xC000..0xE000).contains(&t) || (0xFF80..0xFFFF).contains(&t);
            if !code {
                return false;
            }
        }
        match inst.exit {
            Exit::Illegal => return false,
            Exit::Jump {
                kind: JumpKind::Call { .. },
                ..
            }
            | Exit::Next
            | Exit::Branch { .. }
            | Exit::Halt
            | Exit::Stop => {}
            Exit::Jump { .. } => return true,
        }
        loc = p.loc(inst.next_addr() as u16, loc.space);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 64 KiB MBC5 ROM: bank 0 maps bank 3 through a bank-setter routine,
    /// then calls into it; bank 3 calls a bank-0 helper and loops.
    fn rom() -> (Vec<u8>, Header) {
        let mut rom = vec![0u8; 0x10000];
        rom[0x147] = 0x19; // MBC5
        rom[0x148] = 0x01; // 64 KiB
        let code0: &[u8] = &[
            0x3E, 0x03, // ld a,3
            0xCD, 0x00, 0x02, // call $0200 (setter)
            0xCD, 0x00, 0x40, // call $4000 (bank 3)
            0x18, 0xFE, // jr -2
        ];
        rom[0x100..0x100 + code0.len()].copy_from_slice(code0);
        let setter: &[u8] = &[0xEA, 0x00, 0x20, 0xC9]; // ld [$2000],a ; ret
        rom[0x200..0x204].copy_from_slice(setter);
        let bank3 = 3 * 0x4000;
        let code3: &[u8] = &[0xCD, 0x10, 0x02, 0xC3, 0x00, 0x40]; // call $0210 ; jp $4000
        rom[bank3..bank3 + code3.len()].copy_from_slice(code3);
        rom[0x210] = 0xC9; // ret
        // Bank 2 has the same address filled with illegal opcodes: must not be used.
        rom[2 * 0x4000] = 0xD3;
        let header = Header::parse(&rom).unwrap();
        (rom, header)
    }

    #[test]
    fn follows_bank_setter_into_banked_code() {
        let (rom, header) = rom();
        let map = discover(&rom, &header, &[], &[]);
        assert!(map.contains(Loc {
            space: 3,
            addr: 0x4000
        }));
        assert!(map.contains(Loc {
            space: 3,
            addr: 0x4003
        }));
        assert!(map.contains(Loc {
            space: 0,
            addr: 0x210
        }));
        assert!(!map.contains(Loc {
            space: 2,
            addr: 0x4000
        }));
        assert!(map.unresolved.is_empty(), "{:?}", map.unresolved);
    }

    /// On every mapper, a routine that writes A to the bank register is seen
    /// to map the bank the cartridge does, or one that can't be told.
    #[test]
    fn a_bank_setter_maps_what_the_cartridge_does() {
        let logo = [
            0xCE, 0xED, 0x66, 0x66, 0xCC, 0x0D, 0x00, 0x0B, 0x03, 0x73, 0x00, 0x83, 0x00, 0x0C,
            0x00, 0x0D, 0x00, 0x08, 0x11, 0x1F, 0x88, 0x89, 0x00, 0x0E, 0xDC, 0xCC, 0x6E, 0xE6,
            0xDD, 0xDD, 0xD9, 0x99, 0xBB, 0xBB, 0x67, 0x63, 0x6E, 0x0E, 0xEC, 0xCC, 0xDD, 0xDC,
            0x99, 0x9F, 0xBB, 0xB9, 0x33, 0x3E,
        ];
        // Cartridge type, ROM size code, whether several games share it, and
        // how many banks can be told.
        for (cart, size, multi, told) in [
            (0x01, 1, false, 4),   // MBC1, 64 KiB
            (0x01, 4, false, 32),  // MBC1, 512 KiB
            (0x01, 5, false, 32),  // MBC1, 1 MiB
            (0x01, 6, false, 32),  // MBC1, 2 MiB
            (0x01, 5, true, 16),   // MBC1M
            (0x05, 3, false, 16),  // MBC2
            (0x11, 6, false, 128), // MBC3
            (0x19, 6, false, 128), // MBC5
        ] {
            let mut rom = vec![0u8; 0x8000 << size];
            rom[0x147] = cart;
            rom[0x148] = size;
            if multi {
                rom[0x40104..0x40134].copy_from_slice(&logo);
            }
            rom[0x200..0x204].copy_from_slice(&[0xEA, 0x00, 0x21, 0xC9]); // ld [$2100],a ; ret
            let header = Header::parse(&rom).unwrap();
            let mapper = header.cartridge.mapper;
            assert_eq!(mapper == Mapper::Mbc1M, multi);
            let p = GbPlatform::new(&rom, &header);
            let at = |addr| Loc { space: 0, addr };
            for a in 0..p.banks.min(256) as u8 {
                let mut before = p.seed_state(at(0x100));
                before.consts.regs[A.0 as usize] = Some(a as u64);
                let bank = p.after_call(at(0x100), Some(at(0x200)), &before).bank;
                let mut c = mbc::Cartridge::new(&rom, &header);
                c.write_control(0x2100, a);
                let real = ((a as u16) < told).then(|| c.high_bank());
                assert_eq!(bank, real, "{mapper}, {} banks, A = {a}", p.banks);
            }
        }
    }

    /// A 64 KiB ROM that maps bank 3 and jumps to `code`, which ends bank 0;
    /// each other bank starts with its number, then `ret`.
    fn across_the_end(cart: u8, code: &[u8]) -> (Vec<u8>, Header) {
        let mut rom = vec![0u8; 0x10000];
        rom[0x147] = cart;
        rom[0x148] = 0x01; // 64 KiB
        let at = 0x4000 - code.len();
        rom[at..0x4000].copy_from_slice(code);
        let start = [
            0x3E, 0x03, // ld a,3
            0xEA, 0x00, 0x20, // ld [$2000],a
            0xC3, at as u8, 0x3F, // jp code
        ];
        rom[0x100..0x108].copy_from_slice(&start);
        for bank in 1..4 {
            rom[bank * 0x4000] = bank as u8;
            rom[bank * 0x4000 + 1..bank * 0x4000 + 4].fill(0xC9); // ret
        }
        let header = Header::parse(&rom).unwrap();
        (rom, header)
    }

    /// The banks code was found in at `addr`.
    fn banks_at(map: &CodeMap, addr: u32) -> Vec<u16> {
        let at = |&space: &u16| map.contains(Loc { space, addr });
        (0..4).filter(at).collect()
    }

    #[test]
    fn code_runs_on_into_the_mapped_bank() {
        for (cart, bank) in [(0x19, 3), (0x00, 1)] {
            let (rom, header) = across_the_end(cart, &[0x00, 0x00]);
            let map = discover(&rom, &header, &[], &[]);
            assert_eq!(banks_at(&map, 0x3FFF), [0]);
            assert_eq!(banks_at(&map, 0x4000), [bank]);
        }
    }

    #[test]
    fn an_instruction_across_banks_is_compiled_only_if_they_stay() {
        // `ld a,n`, with n in the other bank.
        let (rom, header) = across_the_end(0x19, &[0x00, 0x3E]);
        let label = Loc {
            space: 0,
            addr: 0x3FFE,
        };
        let map = discover(&rom, &header, &[label], &[]);
        assert_eq!(banks_at(&map, 0x3FFE), [0]);
        assert_eq!(banks_at(&map, 0x3FFF), []);
        assert_eq!(banks_at(&map, 0x4001), []);
        // Code up to it isn't taken for data.
        assert!(map.rejected_seeds.is_empty());

        let (rom, header) = across_the_end(0x00, &[0x00, 0x3E]);
        let map = discover(&rom, &header, &[], &[]);
        assert_eq!(banks_at(&map, 0x3FFF), [0]);
        assert_eq!(banks_at(&map, 0x4001), [1]);
        let inst = lift_rom(
            &rom,
            Loc {
                space: 0,
                addr: 0x3FFF,
            },
        );
        assert_eq!(inst.asm, "ld a,$01");
    }

    #[test]
    fn data_seeds_are_rejected() {
        let (rom, header) = rom();
        let symbols = [Loc {
            space: 2,
            addr: 0x4000,
        }];
        let map = discover(&rom, &header, &symbols, &[]);
        assert_eq!(
            map.rejected_seeds,
            vec![Loc {
                space: 2,
                addr: 0x4000
            }]
        );
    }
}
