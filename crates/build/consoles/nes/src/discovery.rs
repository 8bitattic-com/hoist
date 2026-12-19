//! Finding a NES game's code ahead of time.
//!
//! Code locations are `(bank, address)`: the 8 KiB PRG bank and the CPU
//! address it runs at. RAM code is space [`RAM_SPACE`].
//!
//! Static discovery follows code from the vectors and from every location
//! play reached, within a bank and into windows the board keeps fixed. Which
//! bank a switchable window holds is a run-time fact, so code reached only
//! through a switched window comes from play.

use hoist_discovery::RAM_SPACE;
use hoist_discovery::eval::{self, Consts};
use hoist_discovery::play::{CODE_LIKENESS_MIN, CodeLikeness, Play};
use hoist_discovery::{CodeMap, Discovery, Loc, Origin, Platform, State};
use hoist_ir::{Inst, Isa};
use hoist_isa_6502::{Mos6502, REGISTERS};
use hoist_nes::cart::Cartridge;
use std::collections::HashSet;

#[derive(Debug, Clone, PartialEq)]
pub struct NesState {
    consts: Consts,
}

impl State for NesState {
    fn merge(&mut self, other: &Self) -> bool {
        self.consts.merge(&other.consts)
    }
}

pub struct NesPlatform<'a> {
    cart: &'a Cartridge,
}

impl<'a> NesPlatform<'a> {
    pub fn new(cart: &'a Cartridge) -> Self {
        NesPlatform { cart }
    }

    /// A PRG byte of `bank` as seen at CPU address `addr`.
    fn byte(&self, bank: u16, addr: u32) -> Option<u8> {
        if !(0x8000..=0xFFFF).contains(&addr) {
            return None;
        }
        self.cart
            .prg()
            .get(bank as usize * 0x2000 + (addr as usize & 0x1FFF))
            .copied()
    }

    /// The bank whose bytes code at `from` sees at `addr`.
    fn bank_at(&self, from: Loc, addr: u32) -> Option<u16> {
        if !(0x8000..=0xFFFF).contains(&addr) {
            return None;
        }
        let window = (addr as usize - 0x8000) >> 13;
        if from.space != RAM_SPACE && (from.addr as usize).wrapping_sub(0x8000) >> 13 == window {
            Some(from.space)
        } else {
            self.cart.fixed_bank(window)
        }
    }
}

impl Platform for NesPlatform<'_> {
    type State = NesState;

    const OPCODES: usize = 256;

    fn opcode(&self, loc: Loc) -> Option<usize> {
        self.byte(loc.space, loc.addr).map(usize::from)
    }

    fn lift(&self, loc: Loc) -> Option<Inst> {
        if loc.space == RAM_SPACE {
            return None;
        }
        self.byte(loc.space, loc.addr)?;
        let window = (loc.addr as usize - 0x8000) >> 13;
        if !self.cart.can_map(loc.space, window) {
            return None;
        }
        Some(lift_prg(self.cart, loc))
    }

    fn fall(&self, loc: Loc, addr: u32, _state: &NesState) -> Option<Loc> {
        self.bank_at(loc, addr).map(|space| Loc { space, addr })
    }

    fn seed_state(&self, _loc: Loc) -> NesState {
        NesState {
            consts: Consts::unknown(REGISTERS),
        }
    }

    fn transfer(&self, loc: Loc, inst: &Inst, state: &mut NesState) -> Option<u32> {
        let load = |a: u32| -> Option<u32> { Some(self.byte(self.bank_at(loc, a)?, a)? as u32) };
        let ev = eval::eval(inst, &mut state.consts, &load);
        ev.target
    }

    fn locate(&self, from: Loc, addr: u32, _state: &NesState) -> Option<Loc> {
        self.bank_at(from, addr).map(|space| Loc { space, addr })
    }

    fn after_call(&self, _call_site: Loc, _callee: Option<Loc>, _before: &NesState) -> NesState {
        NesState {
            consts: Consts::unknown(REGISTERS),
        }
    }
}

/// Lift the instruction at `loc` from its PRG bank. Bytes past the end of
/// the bank's window come from the next window only where the board never
/// switches it; otherwise they are unknown, and the instruction is illegal.
pub fn lift_prg(cart: &Cartridge, loc: Loc) -> Inst {
    let window = (loc.addr as usize - 0x8000) >> 13;
    let prg = cart.prg();
    let mut fetch = |a: u32| {
        let a = a as usize & 0xFFFF;
        if a < 0x8000 {
            return 0x02;
        }
        let w = (a - 0x8000) >> 13;
        let bank = if w == window {
            Some(loc.space)
        } else {
            cart.never_switched(w)
        };
        bank.and_then(|b| prg.get(b as usize * 0x2000 + (a & 0x1FFF)).copied())
            .unwrap_or(0x02) // an illegal opcode
    };
    Mos6502.lift(loc.addr, &mut fetch)
}

/// The reset, NMI and IRQ entry points, in the banks mapped at power-on.
pub fn entry_points(cart: &Cartridge) -> Vec<Loc> {
    use hoist_isa_6502::{IRQ_VECTOR, NMI_VECTOR, RESET_VECTOR};
    [NMI_VECTOR, RESET_VECTOR, IRQ_VECTOR]
        .iter()
        .filter_map(|&v| {
            let lo = cart.cpu_read(v)? as u32;
            let hi = cart.cpu_read(v + 1)? as u32;
            let addr = lo | hi << 8;
            let space = cart.code_bank(addr as u16)?;
            Some(Loc { space, addr })
        })
        .collect()
}

/// Everything reachable from the vectors, the disassembly's `symbols` and
/// the `learned` locations (from play, including the jump tables it used).
pub fn discover(
    rom: &[u8],
    symbols: &[Loc],
    learned: &[Loc],
    play: &Play,
) -> Result<CodeMap, String> {
    let cart = Cartridge::new(rom).map_err(|e| e.to_string())?;
    let platform = NesPlatform::new(&cart);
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
    // Inline jump tables, when no disassembly names every routine. A table
    // right after a call to a recognised helper is strong evidence, so
    // entries need only be plausible code: real entries can score low on
    // likeness (SMB's `bit` skip trick), and data taken for code costs only
    // size.
    if symbols.is_empty() && !play.executed.is_empty() {
        let mut scanned = HashSet::new();
        loop {
            let mut added = false;
            for loc in inline_table_entries(&cart, &d, &mut scanned) {
                if !d.map().contains(loc) && d.seed(loc, Origin::Table) {
                    added = true;
                }
            }
            if !added {
                break;
            }
            d.process();
        }
    }
    Ok(d.finish())
}

/// Entries of jump tables that follow a call inline.
///
/// A common 6502 idiom (Super Mario Bros.' "JumpEngine", for one) calls a
/// helper with a table of addresses right after the `jsr`: the helper pulls
/// its return address off the stack to find the table, picks an entry by A
/// and jumps through it. A helper is recognised by its code: it pulls from
/// the stack (`pla`) before an indirect jump, following `jmp`s but not
/// calls. Entries are read after every call to it while each is a
/// plausible code address. Data taken for code costs size, never correctness.
fn inline_table_entries(
    cart: &Cartridge,
    d: &Discovery<NesPlatform>,
    scanned: &mut HashSet<Loc>,
) -> Vec<Loc> {
    let platform = NesPlatform::new(cart);
    let map = d.map();
    let indirect: HashSet<Loc> = map
        .indirect
        .iter()
        .filter(|s| s.kind == hoist_ir::JumpKind::Jump)
        .map(|s| s.loc)
        .collect();
    let mut helpers: std::collections::HashMap<Loc, bool> = std::collections::HashMap::new();
    let mut is_helper = |start: Loc| -> bool {
        *helpers.entry(start).or_insert_with(|| {
            let mut loc = start;
            let mut pulls = false;
            for _ in 0..40 {
                if indirect.contains(&loc) {
                    return pulls;
                }
                let Some(inst) = platform.lift(loc) else {
                    return false;
                };
                pulls |= platform.byte(loc.space, loc.addr) == Some(0x68);
                loc = match inst.exit {
                    hoist_ir::Exit::Next | hoist_ir::Exit::Branch { .. } => Loc {
                        space: loc.space,
                        addr: inst.next_addr(),
                    },
                    // jmp abs: follow it.
                    hoist_ir::Exit::Jump {
                        kind: hoist_ir::JumpKind::Jump,
                        ..
                    } if platform.byte(loc.space, loc.addr) == Some(0x4C) => {
                        let lo = platform.byte(loc.space, loc.addr + 1);
                        let hi = platform.byte(loc.space, loc.addr + 2);
                        let (Some(lo), Some(hi)) = (lo, hi) else {
                            return false;
                        };
                        let t = u16::from_le_bytes([lo, hi]) as u32;
                        match platform.bank_at(loc, t) {
                            Some(space) => Loc { space, addr: t },
                            None => return false,
                        }
                    }
                    _ => return false,
                };
            }
            false
        })
    };
    let mut found = Vec::new();
    for &site in map.insts.keys() {
        if site.space == RAM_SPACE
            || platform.byte(site.space, site.addr) != Some(0x20)
            || scanned.contains(&site)
        {
            continue;
        }
        let (Some(lo), Some(hi)) = (
            platform.byte(site.space, site.addr + 1),
            platform.byte(site.space, site.addr + 2),
        ) else {
            continue;
        };
        let t = u16::from_le_bytes([lo, hi]) as u32;
        let Some(space) = platform.bank_at(site, t) else {
            continue;
        };
        if !is_helper(Loc { space, addr: t }) {
            continue;
        }
        scanned.insert(site);
        let window_end = (site.addr & !0x1FFF) + 0x2000;
        let mut a = site.addr + 3;
        for _ in 0..TABLE_MAX {
            if a + 1 >= window_end {
                break;
            }
            let (Some(lo), Some(hi)) = (
                platform.byte(site.space, a),
                platform.byte(site.space, a + 1),
            ) else {
                break;
            };
            let v = u16::from_le_bytes([lo, hi]) as u32;
            let Some(space) = platform.bank_at(site, v) else {
                break;
            };
            let loc = Loc { space, addr: v };
            if !d.plausible(loc) {
                break;
            }
            found.push(loc);
            a += 2;
        }
    }
    found
}

const TABLE_MAX: i64 = 256;

/// Jump-table entries found from tables seen in use during play.
///
/// When the game reads a 16-bit value from PRG and code later runs at that
/// address (or the next one, for tables used with the `rts` trick), the
/// value most likely came from a table of code addresses. The table is real,
/// so its neighbours are read too, in both directions, while each is a
/// plausible code address. Addresses the code that ran reaches directly
/// (falling through, returning, constant jumps) don't count as evidence.
pub fn observed_table_entries(cart: &Cartridge, play: &Play) -> Vec<Loc> {
    if play.rom_words.is_empty() {
        return Vec::new();
    }
    let platform = NesPlatform::new(cart);
    let d = Discovery::new(&platform);
    let mut direct: HashSet<u32> = HashSet::new();
    for &loc in &play.executed {
        let Some(inst) = platform.lift(loc) else {
            continue;
        };
        if inst.exit.falls_through() {
            direct.insert(inst.next_addr());
        }
        if let hoist_ir::Exit::Jump { target, kind } | hoist_ir::Exit::Branch { target, kind, .. } =
            &inst.exit
        {
            if let hoist_ir::JumpKind::Call { ret } = kind {
                direct.insert(*ret);
            }
            for op in &inst.ops {
                if let hoist_ir::Op::Const { dst, value } = op
                    && dst == target
                {
                    direct.insert(*value);
                }
            }
        }
    }
    let looks = CodeLikeness::learn(&platform, &play.executed);
    let mut found: HashSet<Loc> = HashSet::new();
    let mut tables: HashSet<(Loc, u32)> = HashSet::new();
    for &(at, _) in &play.rom_words {
        // `plus` is 0 for plain addresses, 1 for `rts`-trick tables.
        for plus in [0u32, 1] {
            let read = |addr: u32| -> Option<Loc> {
                let lo = platform.byte(at.space, addr)?;
                let hi = platform.byte(at.space, addr + 1)?;
                let t = (u16::from_le_bytes([lo, hi]) as u32 + plus) & 0xFFFF;
                platform.locate(at, t, &platform.seed_state(at))
            };
            let Some(anchor) = read(at.addr) else {
                continue;
            };
            if !play.executed.contains(&anchor)
                || direct.contains(&anchor.addr)
                || !tables.insert((at, plus))
            {
                continue;
            }
            let window = at.addr as i64 & !0x1FFF;
            for step in [2i64, -2] {
                for k in 1..TABLE_MAX {
                    let addr = at.addr as i64 + step * k;
                    if addr < window || addr + 1 >= window + 0x2000 {
                        break;
                    }
                    let addr = addr as u32;
                    // A table does not run into code that ran.
                    if (0..2).any(|i| {
                        play.executed.contains(&Loc {
                            space: at.space,
                            addr: addr + i,
                        })
                    }) {
                        break;
                    }
                    let Some(loc) = read(addr) else {
                        break;
                    };
                    if !d.plausible(loc) || looks.score(&platform, loc) < CODE_LIKENESS_MIN {
                        break;
                    }
                    found.insert(loc);
                }
            }
        }
    }
    let mut v: Vec<Loc> = found.into_iter().collect();
    v.sort();
    v
}
