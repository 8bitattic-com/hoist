//! Finding a Mega Drive game's code ahead of time.
//!
//! A code location is the 512 KiB bank of the ROM it is in and the address
//! the CPU runs it at, as a cartridge with a mapper can put a bank anywhere.
//!
//! Static discovery follows code from the vectors and from every location
//! play reached. Games dispatch through tables of offsets or addresses,
//! picked from by a register. To find those, what registers hold is tracked
//! not only when it is a known number, but also when it is a table's entry
//! ([`Value`]): a jump to one is a jump to any of the table's.

use hoist_discovery::{CodeMap, Discovery, Loc, Origin, Platform, RAM_SPACE, State, agree};
use hoist_genesis::cart::{BANK, Cartridge, SPACE};
use hoist_genesis::cpu;
use hoist_ir::{BinOp, Exit, Inst, JumpKind, Op, Size};
use hoist_isa_68000 as isa;
use std::cell::RefCell;
use std::collections::BTreeMap;

/// Most entries read from one table.
const TABLE_MAX: u32 = 512;

/// What is known of a value, beside nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Value {
    Known(u32),
    /// Something past this address: a table's, with an index added.
    Past(u32),
    /// A word from the table at this address, with zeros above it.
    Word(u32),
    /// The same, with anything above it.
    LowWord(u32),
    /// The same, in the upper half, with zeros below.
    HighWord(u32),
    /// The same, with its sign extended.
    Offset(u32),
    /// Anything, but for zeros in the lower half.
    High,
    /// A long from the table at this address.
    Long(u32),
    /// The first address plus a word from the table at the second.
    Relative(u32, u32),
}
use Value::*;

#[derive(Debug, Clone, PartialEq)]
pub struct Regs([Option<Value>; isa::COUNT]);

impl State for Regs {
    fn merge(&mut self, other: &Self) -> bool {
        agree(&mut self.0, &other.0)
    }
}

pub struct GenesisPlatform<'a> {
    cart: &'a Cartridge,
    /// What each jump through a table was found to go to.
    tables: RefCell<BTreeMap<Loc, Value>>,
}

impl<'a> GenesisPlatform<'a> {
    pub fn new(cart: &'a Cartridge) -> Self {
        GenesisPlatform {
            cart,
            tables: RefCell::default(),
        }
    }

    /// The code location at CPU address `addr`, for code that runs in `from`.
    ///
    /// Without a mapper that moves banks, they are all in their own place.
    /// With one, the first always is, and what is in a slot is only known
    /// from code that runs in it.
    fn code(&self, from: Loc, addr: u32) -> Option<Loc> {
        let addr = addr & isa::ADDRESS;
        if addr & 1 != 0 || addr >= SPACE {
            return None;
        }
        let slot = addr / BANK;
        let bank = if slot == from.addr / BANK {
            from.space as u32
        } else if slot == 0 || self.cart.rom_len <= SPACE as usize {
            slot
        } else {
            return None;
        };
        let loc = cpu::rom_loc(bank, addr);
        ((cpu::rom_offset(loc) as usize) < self.cart.rom_len).then_some(loc)
    }

    fn word(&self, from: Loc, addr: u32) -> Option<u32> {
        let at = cpu::rom_offset(self.code(from, addr)?) as usize;
        let rom = self.cart.rom();
        Some(u16::from_be_bytes([rom[at], rom[at + 1]]) as u32)
    }

    fn long(&self, from: Loc, addr: u32) -> Option<u32> {
        Some(self.word(from, addr)? << 16 | self.word(from, addr.wrapping_add(2))?)
    }

    /// `x op y`, for what [`Value`] tells apart.
    fn combine(op: BinOp, x: Option<Value>, y: Option<Value>) -> Option<Value> {
        /// Whether a number added to an unknown one is an address in the
        /// ROM, rather than a displacement from it.
        fn table(v: u32) -> bool {
            (0x8000..SPACE).contains(&v)
        }
        match (op, x, y) {
            (_, Some(Known(x)), Some(Known(y))) => Some(Known(op.eval(x, y))),
            (BinOp::Add, Some(Known(k)), Some(Offset(t)))
            | (BinOp::Add, Some(Offset(t)), Some(Known(k))) => Some(Relative(k, t)),
            (BinOp::Add, Some(Relative(b, t)), Some(Known(k))) => {
                Some(Relative(b.wrapping_add(k), t))
            }
            (BinOp::Add, Some(Past(t)), Some(Known(k))) => Some(Past(t.wrapping_add(k))),
            (BinOp::Add, Some(Past(t)), _) => Some(Past(t)),
            // A word with zeros above it, when the whole register is added.
            (BinOp::Add, Some(Known(k)), Some(Word(t))) => Some(Relative(k, t)),
            // The base comes first in an indexed address.
            (BinOp::Add, Some(Known(k)), _) if (0x200..SPACE).contains(&k) => Some(Past(k)),
            (BinOp::Add, _, Some(Known(k))) if table(k) => Some(Past(k)),
            (BinOp::Add, _, Some(Past(t))) => Some(Past(t)),
            (BinOp::And, Some(Word(t) | LowWord(t) | Offset(t)), Some(Known(0xFFFF))) => {
                Some(Word(t))
            }
            (BinOp::And, _, Some(Known(0xFFFF_0000))) => Some(High),
            // Only an address's 24 bits count, everywhere it is used.
            (
                BinOp::And,
                Some(v @ (Past(_) | Long(_) | Relative(..))),
                Some(Known(isa::ADDRESS)),
            ) => Some(v),
            (BinOp::Or, Some(High), Some(Word(t))) => Some(LowWord(t)),
            (BinOp::Or, Some(Known(0)), Some(Word(t))) => Some(Word(t)),
            (BinOp::Or, Some(Known(k)), Some(Word(t))) if k & 0xFFFF == 0 => Some(LowWord(t)),
            // The time of an access, above its address.
            (BinOp::Or, Some(v @ (Past(_) | Relative(..))), Some(Known(k)))
                if k & isa::ADDRESS == 0 =>
            {
                Some(v)
            }
            (BinOp::Shl, Some(Word(t) | LowWord(t) | Offset(t)), Some(Known(16))) => {
                Some(HighWord(t))
            }
            (BinOp::Sar, Some(HighWord(t)), Some(Known(16))) => Some(Offset(t)),
            _ => None,
        }
    }

    fn run(
        &self,
        loc: Loc,
        ops: &[Op],
        regs: &mut Regs,
        temps: &mut [Option<Value>],
        certain: bool,
    ) {
        for op in ops {
            match *op {
                Op::Const { dst, value } => temps[dst.0 as usize] = Some(Known(value)),
                Op::Get { dst, reg } => temps[dst.0 as usize] = regs.0[reg.0 as usize],
                Op::Set { reg, src } => {
                    let v = temps[src.0 as usize];
                    let r = &mut regs.0[reg.0 as usize];
                    *r = if certain || *r == v { v } else { None };
                }
                Op::Load { dst, addr, size } => {
                    let v = match (temps[addr.0 as usize], size) {
                        (Some(Known(a)), Size::Half) => self.word(loc, a & isa::ADDRESS).map(Known),
                        (Some(Known(a)), Size::Word) => self.long(loc, a & isa::ADDRESS).map(Known),
                        // By an index or an offset from another table.
                        (Some(Past(a) | Relative(a, _)), Size::Half) => {
                            Some(Word(a & isa::ADDRESS))
                        }
                        (Some(Past(a) | Relative(a, _)), Size::Word) => {
                            Some(Long(a & isa::ADDRESS))
                        }
                        _ => None,
                    };
                    temps[dst.0 as usize] = v;
                }
                Op::Bin { dst, op, a, b } => {
                    let (a, b) = (temps[a.0 as usize], temps[b.0 as usize]);
                    temps[dst.0 as usize] = Self::combine(op, a, b);
                }
                Op::Select { dst, cond, a, b } => {
                    let (x, y) = (temps[a.0 as usize], temps[b.0 as usize]);
                    temps[dst.0 as usize] = match temps[cond.0 as usize] {
                        Some(Known(0)) => y,
                        Some(Known(_)) => x,
                        _ if x == y => x,
                        _ => None,
                    };
                }
                Op::If { cond, ref ops } => match temps[cond.0 as usize] {
                    Some(Known(0)) => {}
                    Some(Known(_)) => self.run(loc, ops, regs, temps, certain),
                    _ => self.run(loc, ops, regs, temps, false),
                },
                Op::Call { dst, .. }
                | Op::Const64 { dst, .. }
                | Op::Bin64 { dst, .. }
                | Op::Ext { dst, .. }
                | Op::Trunc { dst, .. } => temps[dst.0 as usize] = None,
                Op::Store { .. } => {}
            }
        }
    }

    /// The routines a jump at `from` to `value` can go to.
    ///
    /// A table is read from its start while each entry is an address in the
    /// ROM with what looks like code (`plausible`), and until it reaches code
    /// already found or the lowest routine it points to further on: a table
    /// is often followed directly by its routines. Data taken for code costs
    /// size, never correctness.
    fn entries(
        &self,
        from: Loc,
        value: Value,
        map: &CodeMap,
        plausible: impl Fn(Loc) -> bool,
    ) -> Vec<Loc> {
        let real = |loc: Loc| self.word(from, loc.addr) != Some(0) && plausible(loc);
        let (table, size) = match value {
            Relative(_, t) => (t, 2),
            Long(t) => (t, 4),
            Past(at) => return self.branches(from, at),
            _ => return Vec::new(),
        };
        let mut found = Vec::new();
        let mut end = SPACE;
        for i in 0..TABLE_MAX {
            let at = table + size * i;
            // One indexed from 1 seems to start an entry early.
            let early = i == 0;
            let Some(here) = self.code(from, at) else {
                break;
            };
            if at + size > end || map.contains(here) && !early {
                break;
            }
            let target = match value {
                Relative(base, _) => self
                    .word(from, at)
                    .map(|w| base.wrapping_add(w as u16 as i16 as u32)),
                _ => self.long(from, at),
            };
            let Some(loc) = target.and_then(|t| self.code(from, t)) else {
                // An entry that is never used can be 0.
                if early || size == 4 && target == Some(0) {
                    continue;
                }
                break;
            };
            if early && (map.contains(here) || !real(loc)) {
                continue;
            }
            if !real(loc) {
                break;
            }
            if loc.addr > table {
                end = end.min(loc.addr);
            }
            found.push(loc);
        }
        found
    }

    /// A table that is code itself: a run of branches of one size, some of
    /// which can be returns. The entries before the first real one may be
    /// anything, as the jump's own last word is when the index is never 0.
    fn branches(&self, from: Loc, start: u32) -> Vec<Loc> {
        let size = |at: u32| match self.word(from, at)? {
            0x6000 | 0x4EFA => Some(4),
            0x4EF9 => Some(6),
            w if w >> 8 == 0x60 && w != 0x60FF => Some(2),
            _ => None,
        };
        let run = |first: u32| -> Vec<Loc> {
            let Some(step) = size(first) else {
                return Vec::new();
            };
            let same = |at: u32| size(at) == Some(step) || self.word(from, at) == Some(0x4E75);
            (0..TABLE_MAX)
                .map(|i| first + i * step)
                .take_while(|&at| same(at))
                .filter_map(|at| self.code(from, at))
                .collect()
        };
        (0..3)
            .map(|i| run(start + 2 * i))
            .max_by_key(Vec::len)
            .unwrap_or_default()
    }
}

impl Platform for GenesisPlatform<'_> {
    type State = Regs;

    fn lift(&self, loc: Loc) -> Option<Inst> {
        if loc.space == RAM_SPACE || cpu::rom_offset(loc) as usize >= self.cart.rom_len {
            return None;
        }
        let mut inst = lift_rom(self.cart, loc);
        if self.cart.splits(loc.addr, inst.len) {
            return None;
        }
        if inst.asm.starts_with("dc.w") {
            // It only raises an exception. A game may mean to, but data read
            // as code is far likelier.
            inst.exit = Exit::Illegal;
        }
        Some(inst)
    }

    fn seed_state(&self, _loc: Loc) -> Regs {
        Regs([None; isa::COUNT])
    }

    fn transfer(&self, loc: Loc, inst: &Inst, regs: &mut Regs) -> Option<u32> {
        let mut temps = vec![None; inst.temps as usize];
        self.run(loc, &inst.ops, regs, &mut temps, true);
        let (Exit::Jump { target, kind } | Exit::Branch { target, kind, .. }) = &inst.exit else {
            return None;
        };
        match temps[target.0 as usize]? {
            Known(t) => Some(t & isa::ADDRESS),
            value => {
                if matches!(kind, JumpKind::Jump | JumpKind::Call { .. }) {
                    self.tables.borrow_mut().insert(loc, value);
                }
                None
            }
        }
    }

    fn locate(&self, from: Loc, addr: u32, _state: &Regs) -> Option<Loc> {
        self.code(from, addr)
    }

    fn after_call(&self, call_site: Loc, _callee: Option<Loc>, _before: &Regs) -> Regs {
        self.seed_state(call_site)
    }

    fn fall(&self, loc: Loc, addr: u32, _state: &Regs) -> Option<Loc> {
        self.code(loc, addr)
    }

    fn straight_on(&self, loc: Loc, inst: &Inst) -> Option<Loc> {
        self.code(loc, inst.next_addr())
    }
}

/// Decode the instruction at `loc`, in the ROM.
pub fn lift_rom(cart: &Cartridge, loc: Loc) -> Inst {
    let rom = cart.rom();
    let at = cpu::rom_offset(loc);
    cpu::lift(loc.addr, &mut |a| {
        let at = at.wrapping_add(a.wrapping_sub(loc.addr)) as usize;
        rom.get(at).copied().unwrap_or(0xFF)
    })
}

/// Everything reachable from the vectors, the disassembly's `symbols` and
/// the `learned` locations (from play), and through the tables found.
pub fn discover(rom: &[u8], symbols: &[Loc], learned: &[Loc]) -> Result<CodeMap, String> {
    let cart = Cartridge::new(rom).map_err(|e| e.to_string())?;
    let platform = GenesisPlatform::new(&cart);
    let mut d = Discovery::new(&platform);
    let start = cpu::rom_loc(0, 0);
    let vector = |n: u32| platform.code(start, platform.long(start, 4 * n)?);
    let reset = vector(1).ok_or("the reset vector is not in the ROM")?;
    d.seed(reset, Origin::Entry);
    for loc in (2..48).filter_map(vector) {
        d.seed(loc, Origin::Symbol);
    }
    d.follow_known(learned, symbols);
    d.follow_tables(|d| {
        let tables = platform.tables.borrow();
        let entries = |(&from, &value)| platform.entries(from, value, d.map(), |l| d.plausible(l));
        tables.iter().flat_map(entries).collect()
    });
    d.finish().checked(cart.rom_len)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An image with `code`, as words, at 200, which the vectors all are.
    fn rom(code: &[u16]) -> Vec<u8> {
        let mut rom = vec![0xFF; 0x1_0000];
        for vector in rom[..0x100].chunks_mut(4) {
            vector.copy_from_slice(&0x200u32.to_be_bytes());
        }
        rom[0x100..0x200].fill(b' ');
        rom[0x100..0x104].copy_from_slice(b"SEGA");
        for (i, w) in code.iter().enumerate() {
            rom[0x200 + 2 * i..0x202 + 2 * i].copy_from_slice(&w.to_be_bytes());
        }
        rom
    }

    fn found(code: &[u16], addr: u32) -> bool {
        let map = discover(&rom(code), &[], &[]).unwrap();
        map.contains(Loc { space: 0, addr })
    }

    #[test]
    fn follows_calls_and_branches() {
        // bsr.s $206 ; bra.s $20a ; (data) ; rts ; (data) ; rts
        let code = [0x6104, 0x6006, 0xFFFF, 0x4E75, 0xFFFF, 0x4E75];
        assert!(found(&code, 0x206) && found(&code, 0x20A));
        assert!(!found(&code, 0x204) && !found(&code, 0x208));
    }

    #[test]
    fn reads_a_table_of_offsets() {
        // move.w $208(pc,d0.w),d1 ; jmp $208(pc,d1.w) ;
        // dc.w $20c-$208, $210-$208 ; nop ; rts ; nop ; rts
        let code = [
            0x323B, 0x0006, 0x4EFB, 0x1002, 0x0004, 0x0008, 0x4E71, 0x4E75, 0x4E71, 0x4E75,
        ];
        assert!(found(&code, 0x20C) && found(&code, 0x210));
        assert!(!found(&code, 0x208));
    }

    /// As [`reads_a_table_of_offsets`], after `moveq #0,d1` or `#-1`.
    #[test]
    fn reads_offsets_into_a_register_that_was_known() {
        for (known, jump) in [(0x7200, 0x1002), (0x7200, 0x1802), (0x72FF, 0x1002)] {
            let code = [
                known, 0x323B, 0x0006, 0x4EFB, jump, 0x0004, 0x0008, 0x4E71, 0x4E75, 0x4E71, 0x4E75,
            ];
            assert!(found(&code, 0x20E) && found(&code, 0x212), "{jump:x}");
            assert!(!found(&code, 0x20A));
        }
    }

    /// A word from a table, that picks from the next one.
    #[test]
    fn reads_a_table_picked_from_by_another() {
        // moveq #0,d1 ; move.w $214(pc,d0.w),d1 ; lea $218(pc),a0 ;
        // movea.l (a0,d1.l),a1 ; jmp (a1) ; nop ; dc.w 0, 4 ; dc.l $220, $222 ;
        // rts ; rts
        let code = [
            0x7200, 0x323B, 0x0010, 0x41FA, 0x0010, 0x2270, 0x1800, 0x4ED1, 0x4E71, 0x4E71, 0, 4,
            0, 0x0220, 0, 0x0222, 0x4E75, 0x4E75,
        ];
        assert!(found(&code, 0x220) && found(&code, 0x222));
    }

    #[test]
    fn reads_a_table_of_addresses() {
        // lea $20a(pc),a0 ; movea.l (a0,d0.w),a1 ; jmp (a1) ;
        // dc.l $212, $214 ; rts ; rts
        let code = [
            0x41FA, 0x0008, 0x2270, 0x0000, 0x4ED1, 0, 0x0212, 0, 0x0214, 0x4E75, 0x4E75,
        ];
        assert!(found(&code, 0x212) && found(&code, 0x214));
        assert!(!found(&code, 0x20A));
    }

    #[test]
    fn follows_a_jump_into_branches() {
        // jmp $204(pc,d0.w) ; bra.s $20a ; bra.s $20c ; (data) ; rts ; rts
        let code = [0x4EFB, 0x0002, 0x6004, 0x6004, 0xFFFF, 0x4E75, 0x4E75];
        assert!(found(&code, 0x20A) && found(&code, 0x20C));
        assert!(!found(&code, 0x208));
    }
}
