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
        let bank = (from.space != RAM_SPACE).then_some(from.space);
        if bank.is_some() && (from.addr as usize).wrapping_sub(0x8000) >> 13 == window {
            bank
        } else {
            self.cart.fixed_bank(window, bank)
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
        let inst = lift_prg(self.cart, loc);
        // All of it must be there, not run on into a bank that may change.
        bank_seen(self.cart, loc, inst.next_addr() - 1)?;
        Some(inst)
    }

    fn straight_on(&self, loc: Loc, inst: &Inst) -> Option<Loc> {
        let addr = inst.next_addr();
        if addr > 0xFFFF {
            return Some(Loc { addr, ..loc }); // where there is no code
        }
        let space = bank_seen(self.cart, loc, addr)?;
        let next = Loc { space, addr };
        // Code can run up to an instruction that ends in a bank that can't
        // be told.
        self.lift(next).is_some().then_some(next)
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

/// The bank that holds `addr`, in or just past the window of the code at
/// `loc`, if that alone tells.
fn bank_seen(cart: &Cartridge, loc: Loc, addr: u32) -> Option<u16> {
    let window = (loc.addr as usize - 0x8000) >> 13;
    if (addr as usize).checked_sub(0x8000)? >> 13 == window {
        Some(loc.space)
    } else {
        cart.next_bank(window, loc.space)
    }
}

/// Lift the instruction at `loc` from its PRG bank. Operand bytes in a bank
/// that can't be told read as 0x02: discovery leaves such instructions out,
/// for the interpreter to run.
pub fn lift_prg(cart: &Cartridge, loc: Loc) -> Inst {
    Mos6502.lift(loc.addr, &mut |a| {
        bank_seen(cart, loc, a)
            .and_then(|b| cart.prg().get(b as usize * 0x2000 + (a as usize & 0x1FFF)))
            .copied()
            .unwrap_or(0x02)
    })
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
pub fn discover(rom: &[u8], symbols: &[Loc], learned: &[Loc]) -> Result<CodeMap, String> {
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
    if symbols.is_empty() {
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

#[cfg(test)]
mod tests {
    use super::*;

    /// 64 KiB of PRG ROM on `mapper`, with `code` at the end of the bank
    /// `loc` is in, and each bank starting with its number, then `rts`.
    fn across_the_end(mapper: u8, loc: Loc, code: &[u8]) -> Vec<u8> {
        let mut rom = vec![b'N', b'E', b'S', 0x1A, 4, 0, mapper << 4];
        rom.resize(16 + 0x10000, 0x60);
        for bank in 0..8 {
            rom[16 + bank * 0x2000] = bank as u8;
        }
        rom[16 + loc.space as usize * 0x2000 + (loc.addr as usize & 0x1FFF)..][..code.len()]
            .copy_from_slice(code);
        rom
    }

    #[test]
    fn an_instruction_across_banks_is_compiled_only_if_they_stay() {
        const MMC1: u8 = 1;
        const UXROM: u8 = 2;
        const MMC3: u8 = 4;
        const MMC5: u8 = 5;
        const MMC2: u8 = 9;
        const MMC4: u8 = 10;
        for (mapper, space, addr, next) in [
            // 16 KiB banks: both halves switch together.
            (UXROM, 2, 0x9FFE, Some(3)),
            (UXROM, 3, 0xBFFE, Some(6)),
            (MMC1, 2, 0x9FFE, Some(3)),
            (MMC1, 3, 0xBFFE, None),
            (MMC1, 6, 0xDFFE, Some(7)),
            (MMC3, 2, 0x9FFE, None),
            (MMC3, 2, 0xBFFE, None),
            (MMC3, 6, 0xDFFE, Some(7)),
            (MMC5, 2, 0x9FFE, None),
            (MMC5, 6, 0xDFFE, None),
            (MMC2, 2, 0x9FFE, Some(5)),
            (MMC2, 6, 0xDFFE, Some(7)),
            (MMC4, 2, 0x9FFE, Some(3)),
            (MMC4, 3, 0xBFFE, Some(6)),
        ] {
            // `clc; lda #n`, with n in the other bank.
            let start = Loc { space, addr };
            let rom = across_the_end(mapper, start, &[0x18, 0xA9]);
            let map = discover(&rom, &[start], &[]).unwrap();
            let case = format!("mapper {mapper} at {addr:x}");
            // Code up to it isn't taken for data.
            assert!(map.contains(start), "{case}");
            let cut = Loc {
                space,
                addr: addr + 1,
            };
            assert_eq!(map.contains(cut), next.is_some(), "{case}");
            if let Some(next) = next {
                let cart = Cartridge::new(&rom).unwrap();
                assert_eq!(
                    lift_prg(&cart, cut).asm,
                    format!("lda #${next:02x}"),
                    "{case}"
                );
            }
        }
    }

    #[test]
    fn mmc1_code_calls_the_last_bank_of_its_own_half() {
        let mut rom = b"NES\x1a\x20\x00\x10".to_vec(); // MMC1, 512 KiB
        rom.resize(16 + 0x80000, 0);
        // `jsr $C010 ; rts` in a bank of each half, and `rts` in every bank there.
        for bank in 0..64 {
            let at = 16 + bank * 0x2000;
            rom[at..at + 4].copy_from_slice(&[0x20, 0x10, 0xC0, 0x60]);
            rom[at + 0x10] = 0x60;
        }
        for (from, last) in [(4, 30), (36, 62)] {
            let start = Loc {
                space: from,
                addr: 0x8000,
            };
            let map = discover(&rom, &[], &[start]).unwrap();
            let addr = 0xC010;
            let found: Vec<u16> = (0..64)
                .filter(|&space| map.contains(Loc { space, addr }))
                .collect();
            assert_eq!(found, [last]);
        }
    }
}
