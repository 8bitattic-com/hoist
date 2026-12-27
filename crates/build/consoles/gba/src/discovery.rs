//! Game Boy Advance code discovery.
//!
//! The BIOS's and the cartridge's code is in space 0, where the address
//! tells them apart. Code games copy to RAM is found in snapshots of it
//! ([`RamImage`]s), made of the pages play ran code from: code in snapshot
//! `k` is in space `k + 1`. Addresses have [`THUMB`] set for Thumb code.
//!
//! Compilers for this CPU keep addresses in the code, in a pool of words
//! after the functions that use them, and lay functions end to end. So
//! beside following jumps, discovery looks:
//! - after each function and its pool, for the next one;
//! - at every word of the ROM that could be the address of a Thumb function;
//! - in the tables of addresses that `switch` statements jump through.

use hoist_discovery::eval::{self, Consts};
use hoist_discovery::play::RamImage;
use hoist_discovery::{CodeMap, Discovery, Loc, Origin, Platform, RAM_SPACE, State};
use hoist_gba::cpu::{is_known, is_ram};
use hoist_gba::machine::{BIOS_SIZE, EWRAM_SIZE, IWRAM_SIZE};
use hoist_ir::{Exit, Inst, Isa, JumpKind};
use hoist_isa_arm7tdmi::{self as isa, Arm7, THUMB};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

/// Where the cartridge starts.
pub const ROM: u32 = 0x0800_0000;

/// Registers followed: the general ones.
const REGS: usize = 15;

/// What is known of the registers.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Regs {
    known: u16,
    values: [u32; REGS],
}

impl Regs {
    fn set(&mut self, r: usize, v: Option<u32>) {
        self.values[r] = v.unwrap_or(0);
        self.known = self.known & !(1 << r) | (v.is_some() as u16) << r;
    }

    fn get(&self, r: usize) -> Option<u32> {
        (self.known >> r & 1 != 0).then(|| self.values[r])
    }
}

impl State for Regs {
    fn merge(&mut self, other: &Self) -> bool {
        let before = self.known;
        for r in 0..REGS {
            if self.get(r) != other.get(r) {
                self.set(r, None);
            }
        }
        self.known != before
    }
}

/// Where RAM address `addr` is in a snapshot, which holds the smaller RAM,
/// then the larger.
pub fn ram_offset(addr: u32) -> usize {
    if addr >> 24 == 3 {
        addr as usize & (IWRAM_SIZE - 1)
    } else {
        IWRAM_SIZE + (addr as usize & (EWRAM_SIZE - 1))
    }
}

/// Bytes in a snapshot.
pub const IMAGE_SIZE: usize = IWRAM_SIZE + EWRAM_SIZE;

pub struct GbaPlatform<'a> {
    pub bios: &'a [u8],
    pub rom: &'a [u8],
    /// The snapshot looked at, and the space of its code; without one, the
    /// code in ROM is looked at.
    pub image: Option<(&'a RamImage, u16)>,
    /// Places reached in the other kind of memory.
    pub elsewhere: RefCell<BTreeSet<u32>>,
}

impl<'a> GbaPlatform<'a> {
    pub fn new(bios: &'a [u8], rom: &'a [u8], image: Option<(&'a RamImage, u16)>) -> Self {
        GbaPlatform {
            bios,
            rom,
            image,
            elsewhere: RefCell::default(),
        }
    }

    fn byte(&self, addr: u32) -> Option<u8> {
        match addr >> 24 {
            0 => self.bios.get(addr as usize).copied(),
            2 | 3 => self.image.map(|(i, _)| i.bytes[ram_offset(addr)]),
            8..=13 => self.rom.get((addr & 0x01FF_FFFF) as usize).copied(),
            _ => None,
        }
    }

    fn half(&self, addr: u32) -> Option<u32> {
        Some(self.byte(addr)? as u32 | (self.byte(addr | 1)? as u32) << 8)
    }

    pub fn word(&self, addr: u32) -> Option<u32> {
        Some(self.half(addr)? | self.half(addr | 2)? << 16)
    }

    /// Memory that never changes.
    fn constant(&self, addr: u32) -> Option<u32> {
        if is_ram(addr) {
            return None;
        }
        self.byte(addr).map(u32::from)
    }

    fn at(&self, addr: u32) -> Loc {
        let space = match self.image {
            Some((_, space)) if is_ram(addr) => space,
            _ => 0,
        };
        Loc { space, addr }
    }
}

/// Whether an address can be an instruction's: ARM's are words.
pub fn aligned(addr: u32) -> bool {
    addr & THUMB != 0 || addr & 3 == 0
}

impl Platform for GbaPlatform<'_> {
    type State = Regs;

    const OPCODES: usize = 1;

    fn opcode(&self, _loc: Loc) -> Option<usize> {
        None
    }

    fn lift(&self, loc: Loc) -> Option<Inst> {
        let addr = loc.addr;
        if !aligned(addr) || is_ram(addr) != self.image.is_some() {
            return None;
        }
        if let Some((image, _)) = self.image {
            // Cleared memory isn't code, unless it ran.
            let zeros = image.ran.binary_search(&addr).is_err()
                && (0..8).all(|i| self.half((addr & !1).wrapping_add(i * 2)) == Some(0));
            if zeros {
                return None;
            }
        }
        // The instruction before can matter, but there may be none.
        let mut missing = false;
        let mut fetch = |a| {
            self.byte(a).unwrap_or_else(|| {
                missing |= a.wrapping_sub(addr & !THUMB) < 4;
                0
            })
        };
        let mut inst = Arm7.lift(addr, &mut fetch);
        if isa::is_undefined(addr, &mut fetch) {
            inst.exit = Exit::Illegal;
        }
        (!missing).then_some(inst)
    }

    fn seed_state(&self, _loc: Loc) -> Regs {
        Regs::default()
    }

    fn transfer(&self, _loc: Loc, inst: &Inst, state: &mut Regs) -> Option<u32> {
        let mut consts = Consts::unknown(isa::REGISTERS);
        for (r, known) in consts.regs.iter_mut().enumerate().take(REGS) {
            *known = state.get(r).map(u64::from);
        }
        let out = eval::eval(inst, &mut consts, &|a| self.constant(a));
        for (r, known) in consts.regs.iter().enumerate().take(REGS) {
            state.set(r, known.map(|v| v as u32));
        }
        out.target
    }

    fn locate(&self, _from: Loc, addr: u32, _state: &Regs) -> Option<Loc> {
        if !is_known(addr, self.rom.len()) || !aligned(addr) {
            return None;
        }
        if is_ram(addr) != self.image.is_some() {
            self.elsewhere.borrow_mut().insert(addr);
        }
        Some(self.at(addr))
    }

    fn after_call(&self, _site: Loc, _callee: Option<Loc>, before: &Regs) -> Regs {
        // Calls keep r4 to r11 and the stack pointer.
        let mut after = Regs::default();
        for r in (4..12).chain([13]) {
            after.set(r, before.get(r));
        }
        after
    }
}

/// Most rounds of looking for more functions.
const SWEEPS: usize = 64;

/// The word a PC-relative load at `addr` reads, if `inst` there is one.
fn pool_word(p: &GbaPlatform, addr: u32) -> Option<u32> {
    if addr & THUMB != 0 {
        // ldr rd, [pc, #n]
        let h = p.half(addr & !1)?;
        (h >> 11 == 0b01001).then(|| ((addr & !3) + 4) + (h & 0xFF) * 4)
    } else {
        // ldr rd, [pc, #±n]
        let w = p.word(addr)?;
        let n = w & 0xFFF;
        match w & 0x0F7F_0000 {
            0x051F_0000 if w & 0x0080_0000 != 0 => Some(addr + 8 + n),
            0x051F_0000 => Some((addr + 8).wrapping_sub(n)),
            _ => None,
        }
    }
}

/// Whether code at `addr` looks like the start of a function: it saves its
/// return address, or runs to a return without doing anything a function
/// wouldn't.
fn function_start(p: &GbaPlatform, addr: u32) -> bool {
    let saves = if addr & THUMB != 0 {
        // push {.., lr}
        p.half(addr & !1).is_some_and(|h| h & 0xFF00 == 0xB500)
    } else {
        // stmdb sp!, {.., lr}
        p.word(addr).is_some_and(|w| w & 0xFFFF_4000 == 0xE92D_4000)
    };
    if saves {
        return true;
    }
    let mut at = addr;
    for n in 0..24 {
        let Some(inst) = p.lift(p.at(at)) else {
            return false;
        };
        // Zeros and other data decode as shifts and additions.
        if n == 0 && p.half(at & !1).is_none_or(|h| h == 0 || h == 0xFFFF) {
            return false;
        }
        match inst.exit {
            Exit::Next | Exit::Branch { .. } => at = inst.next_addr(),
            Exit::Jump {
                kind: JumpKind::Return,
                ..
            } => return true,
            _ => return false,
        }
    }
    false
}

/// The entries of the table of addresses that the indirect jump at `site`
/// goes through, for the ways compilers write a `switch`.
fn switch_targets(p: &GbaPlatform, d: &Discovery<GbaPlatform>, site: Loc) -> Vec<u32> {
    let addr = site.addr;
    let near = |a: u32| a.abs_diff(addr) < 0x1_0000;
    // Addresses from `table` on, up to the first code they lead to.
    let read = |table: u32, thumb: u32| -> Vec<u32> {
        let mut out = Vec::new();
        let mut end = u32::MAX;
        let mut at = table;
        while at < end && out.len() < 1024 {
            let Some(to) = p.word(at).map(|w| w & !1) else {
                break;
            };
            if !near(to) || !aligned(to | thumb) || !d.plausible(p.at(to | thumb)) {
                break;
            }
            if to > table {
                end = end.min(to);
            }
            out.push(to | thumb);
            at += 4;
        }
        out
    };
    if addr & THUMB != 0 {
        // ldr rt, =table; add; ldr rx, [rx]; mov pc, rx
        let mov_pc = p.half(addr & !1).is_some_and(|h| h & 0xFF87 == 0x4687);
        if !mov_pc {
            return Vec::new();
        }
        return (1..12)
            .filter_map(|k| pool_word(p, addr.checked_sub(k * 2)?))
            .filter_map(|word| p.word(word))
            .filter(|t| t & 3 == 0 && near(*t) && !is_ram(*t) == !is_ram(addr))
            .map(|t| read(t, THUMB))
            .find(|t| !t.is_empty())
            .unwrap_or_default();
    }
    let Some(w) = p.word(addr) else {
        return Vec::new();
    };
    // ldr pc, [pc, rn, lsl #2]
    if w & 0x0FFF_FFF0 == 0x079F_F100 {
        return read(addr + 8, 0);
    }
    // add pc, pc, rn, lsl #2: into a list of branches
    if w & 0x0FFF_FFF0 == 0x008F_F100 {
        return (0..1024)
            .map(|k| addr + 8 + k * 4)
            .take_while(|&a| p.word(a).is_some_and(|w| w >> 24 == 0xEA))
            .collect();
    }
    Vec::new()
}

/// Follow what is found until nothing more is: tables, and what comes after
/// each function.
fn sweep(p: &GbaPlatform, d: &mut Discovery<GbaPlatform>) {
    d.process();
    let mut sites = 0;
    let mut looked = BTreeSet::new();
    for _ in 0..SWEEPS {
        let mut found = false;
        // The list only grows while discovery runs.
        let indirect: Vec<Loc> = d.map().indirect[sites..].iter().map(|s| s.loc).collect();
        sites += indirect.len();
        for site in indirect {
            for t in switch_targets(p, d, site) {
                if !d.map().contains(p.at(t)) {
                    found |= d.seed(p.at(t), Origin::Table);
                }
            }
        }
        // Words the code reads next to it are not code.
        let mut pool = BTreeSet::new();
        let mut ends = Vec::new();
        let insts = &d.map().insts;
        for (loc, len) in insts {
            if is_ram(loc.addr) != p.image.is_some() {
                continue;
            }
            pool.extend(pool_word(p, loc.addr));
            let next = loc.addr + len;
            let follows = insts.contains_key(&Loc {
                space: loc.space,
                addr: next,
            });
            if !follows && looked.insert(next) {
                ends.push(next);
            }
        }
        for end in ends {
            // Skip the pool, and padding.
            let mut at = end & !1;
            for _ in 0..256 {
                if pool.contains(&(at & !3)) {
                    at = (at & !3) + 4;
                } else if matches!(p.half(at), Some(0 | 0x46C0)) {
                    at += 2;
                } else {
                    break;
                }
            }
            for t in [at | (end & THUMB), at | (!end & THUMB)] {
                if aligned(t) && !d.map().contains(p.at(t)) && function_start(p, t) {
                    found |= d.seed(p.at(t), Origin::Table);
                    break;
                }
            }
        }
        if !found {
            break;
        }
        d.process();
    }
}

/// Thumb functions whose addresses are in the ROM, wherever: compiled code
/// reaches them through tables of structures.
fn pointed_at(p: &GbaPlatform) -> BTreeSet<u32> {
    p.rom
        .as_chunks::<4>()
        .0
        .iter()
        .map(|w| u32::from_le_bytes(*w))
        .filter(|w| w >> 25 == ROM >> 25 && w & THUMB != 0 && is_known(*w, p.rom.len()))
        .collect::<BTreeSet<u32>>()
        .into_iter()
        .filter(|&a| function_start(p, a))
        .collect()
}

/// Find the code in the BIOS, the ROM and every snapshot. `seeds` are
/// locations from labels, learned ones and play (RAM code in [`RAM_SPACE`]).
pub fn discover(bios: &[u8], rom: &[u8], images: &[RamImage], seeds: &[Loc]) -> CodeMap {
    let mut map = CodeMap::default();
    // Snapshots first: they know places in ROM that nothing else shows.
    let ram_seeds: Vec<u32> = seeds
        .iter()
        .filter(|s| s.space == RAM_SPACE)
        .map(|s| s.addr)
        .collect();
    let mut from_ram = BTreeSet::new();
    for (k, image) in images.iter().enumerate() {
        let space = RamImage::space(k);
        let p = GbaPlatform::new(bios, rom, Some((image, space)));
        let mut d = Discovery::new(&p);
        for &a in &image.ran {
            d.seed(p.at(a), Origin::Trace);
        }
        for &a in &ram_seeds {
            d.seed(p.at(a), Origin::Symbol);
        }
        sweep(&p, &mut d);
        let mut m = d.finish();
        m.insts.retain(|l, _| l.space == space);
        map.insts.extend(m.insts);
        map.indirect.extend(m.indirect);
        from_ram.extend(p.elsewhere.into_inner());
    }
    let p = GbaPlatform::new(bios, rom, None);
    let mut d = Discovery::new(&p);
    let vectors = [
        isa::vector::RESET,
        isa::vector::UNDEFINED,
        isa::vector::SWI,
        isa::vector::IRQ,
    ];
    for a in vectors.into_iter().chain([ROM]) {
        d.seed(p.at(a), Origin::Entry);
    }
    for s in seeds.iter().filter(|s| s.space == 0) {
        d.seed(*s, Origin::Trace);
    }
    for a in from_ram {
        d.seed(p.at(a), Origin::Symbol);
    }
    for a in bios_calls(&p) {
        d.seed(p.at(a), Origin::Table);
    }
    d.process();
    for a in pointed_at(&p) {
        if !d.map().contains(p.at(a)) {
            d.seed(p.at(a), Origin::Table);
        }
    }
    sweep(&p, &mut d);
    let mut m = d.finish();
    m.insts.retain(|l, _| !is_ram(l.addr));
    map.insts.extend(m.insts);
    map.indirect.extend(m.indirect);
    map.functions = m.functions;
    map.unresolved = m.unresolved;
    map.rejected_seeds = m.rejected_seeds;
    map.indirect.sort_by_key(|s| s.loc);
    map
}

/// The functions behind the BIOS's calls: the longest run of words in it
/// that are all addresses of its own.
fn bios_calls(p: &GbaPlatform) -> Vec<u32> {
    let words: Vec<u32> = p
        .bios
        .as_chunks::<4>()
        .0
        .iter()
        .map(|w| u32::from_le_bytes(*w))
        .collect();
    words
        .chunk_by(|a, b| is_code(*a) && is_code(*b))
        .max_by_key(|r| r.len())
        .filter(|r| r.len() > 8)
        .unwrap_or_default()
        .to_vec()
}

fn is_code(word: u32) -> bool {
    (0x20..BIOS_SIZE as u32).contains(&word) && aligned(word)
}

/// The RAM code found, by snapshot: `space - 1` to its instructions.
pub fn by_image(map: &CodeMap) -> BTreeMap<u16, Vec<u32>> {
    let mut out: BTreeMap<u16, Vec<u32>> = BTreeMap::new();
    for l in map.insts.keys().filter(|l| l.space != 0) {
        out.entry(l.space - 1).or_default().push(l.addr);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A ROM with `code` at its start.
    fn rom(code: &[(u32, &[u16])]) -> Vec<u8> {
        let mut rom = vec![0; 0x400];
        for (at, halves) in code {
            for (i, h) in halves.iter().enumerate() {
                rom[*at as usize + i * 2..][..2].copy_from_slice(&h.to_le_bytes());
            }
        }
        rom
    }

    fn found(rom: &[u8]) -> BTreeSet<u32> {
        let map = discover(&[0; BIOS_SIZE], rom, &[], &[]);
        map.insts.keys().map(|l| l.addr).collect()
    }

    /// The first instruction, in ARM: jump to Thumb code at 0x100.
    const START: &[u16] = &[0x0004, 0xE59F, 0xFF10, 0xE12F, 0, 0, 0x0101, 0x0800];

    #[test]
    fn follows_switches() {
        let map = found(&rom(&[
            (0, START),
            // ldr r1, =table; add r0, r1; ldr r0, [r0]; mov pc, r0
            (0x100, &[0x4901, 0x1840, 0x6800, 0x4687, 0, 0]),
            // The pool, then the table: two cases, which return.
            (0x108, &[0x010C, 0x0800, 0x0114, 0x0800, 0x0118, 0x0800]),
            (0x114, &[0x2001, 0x4770, 0x2002, 0x4770]),
        ]));
        for a in [0x0800_0000, 0x0800_0101, 0x0800_0115, 0x0800_0119] {
            assert!(map.contains(&a), "{a:#x}");
        }
        assert!(!map.contains(&0x0800_0109), "the table is not code");
    }

    #[test]
    fn finds_functions_nothing_jumps_to() {
        let map = found(&rom(&[
            (0, START),
            // ldr r0, =1234; bx lr; the pool; push {lr}; pop {pc}
            (0x100, &[0x4800, 0x4770, 0x1234, 0, 0xB500, 0xBD00]),
            // An address in a table, of a function further on.
            (0x200, &[0x0301, 0x0800]),
            (0x300, &[0xB510, 0x2000, 0xBD10]),
        ]));
        assert!(map.contains(&0x0800_0109), "the next function");
        assert!(map.contains(&0x0800_0303), "through its address");
        assert!(!map.contains(&0x0800_0105), "the pool is not code");
    }
}
