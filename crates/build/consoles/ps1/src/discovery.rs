//! PlayStation code discovery.
//!
//! The BIOS's code is found in ROM, from its reset vector. Everything else
//! runs from RAM, so it is found in snapshots of RAM ([`RamImage`]s): the
//! one the console boots to (the BIOS's kernel and the game's boot
//! program), and the ones play saw. Code in snapshot `k` is in space
//! `k + 1`; the BIOS's is in space 0. Seeds in each snapshot are the
//! kernel's entry points, the boot program's entry, labelled and learned
//! locations, and what play ran while that snapshot was current.

use hoist_discovery::eval::{self, Consts};
use hoist_discovery::play::RamImage;
use hoist_discovery::{CodeMap, Discovery, Loc, Origin, Platform, RAM_SPACE, State};
use hoist_ir::{Exit, Inst, JumpKind};
use hoist_isa_r3000 as isa;
use hoist_ps1::cpu::{self, is_bios, is_ram};
use std::collections::BTreeMap;

/// Kernel entry points: the exception vector and the A, B and C function tables.
const KERNEL: [u32; 4] = [0x8000_0080, 0xA0, 0xB0, 0xC0];

#[derive(Clone, Debug, PartialEq)]
pub struct Regs(Consts);

impl State for Regs {
    fn merge(&mut self, other: &Self) -> bool {
        self.0.merge(&other.0)
    }
}

pub struct Ps1Platform<'a> {
    pub bios: &'a [u8],
    pub ram: &'a [u8],
    /// The space RAM code is in.
    pub space: u16,
    /// Instructions run while RAM held `ram`, sorted ([`RamImage::ran`]).
    pub ran: &'a [u32],
}

impl Ps1Platform<'_> {
    fn byte(&self, space: u16, addr: u32) -> Option<u8> {
        let p = addr & 0x1FFF_FFFF;
        if is_bios(addr) {
            self.bios.get((p - 0x1FC0_0000) as usize).copied()
        } else if is_ram(addr) && space == self.space && !self.ram.is_empty() {
            self.ram.get(p as usize & (self.ram.len() - 1)).copied()
        } else {
            None
        }
    }

    pub fn word(&self, loc: Loc) -> Option<u32> {
        let b = |i| self.byte(loc.space, loc.addr.wrapping_add(i));
        Some(u32::from_le_bytes([b(0)?, b(1)?, b(2)?, b(3)?]))
    }

    fn space_of(&self, addr: u32) -> Option<u16> {
        if is_bios(addr) {
            Some(0)
        } else if is_ram(addr) {
            Some(self.space)
        } else {
            None
        }
    }
}

impl Platform for Ps1Platform<'_> {
    type State = Regs;

    const OPCODES: usize = 64;

    fn opcode(&self, loc: Loc) -> Option<usize> {
        self.word(loc).map(|w| (w >> 26) as usize)
    }

    fn lift(&self, loc: Loc) -> Option<Inst> {
        if loc.addr & 3 != 0 {
            return None;
        }
        // A run of zero words in RAM is cleared memory, not code (which
        // would decode as `nop`s to the end of RAM), unless it ran: a kernel
        // hook is `nop`s until a game fills it in. In ROM it is code.
        let zeros = !is_bios(loc.addr)
            && self.ran.binary_search(&loc.addr).is_err()
            && (0..16).all(|i| {
                self.word(Loc {
                    space: loc.space,
                    addr: loc.addr.wrapping_add(i * 4),
                }) == Some(0)
            });
        if zeros {
            return None;
        }
        let mut missing = false;
        let inst = cpu::lift(loc.addr, &mut |a| {
            self.byte(loc.space, a).unwrap_or_else(|| {
                missing = true;
                0
            })
        });
        (!missing).then_some(inst)
    }

    fn seed_state(&self, _loc: Loc) -> Regs {
        Regs(Consts::unknown(isa::REGISTERS))
    }

    fn transfer(&self, _loc: Loc, inst: &Inst, state: &mut Regs) -> Option<u32> {
        // Only the BIOS's bytes are constant.
        let load = |a: u32| is_bios(a).then(|| self.byte(0, a).map(u32::from)).flatten();
        eval::eval(inst, &mut state.0, &load).target
    }

    fn locate(&self, _from: Loc, addr: u32, _state: &Regs) -> Option<Loc> {
        Some(Loc {
            space: self.space_of(addr)?,
            addr,
        })
    }

    fn after_call(&self, _site: Loc, _callee: Option<Loc>, before: &Regs) -> Regs {
        // Calls keep the stack and global pointers.
        let mut after = Consts::unknown(isa::REGISTERS);
        for r in [isa::SP, isa::gpr(28)] {
            after.regs[r.0 as usize] = before.0.regs[r.0 as usize];
        }
        Regs(after)
    }
}

/// Most rounds of looking after returns for more functions.
const SWEEPS: usize = 64;

/// Whether code at `loc` looks like the start of a function: it makes a
/// stack frame, or runs straight to a return or a direct jump or call
/// within RAM.
fn function_start(p: &Ps1Platform, loc: Loc) -> bool {
    let mut at = loc;
    for _ in 0..48 {
        let Some(w) = p.word(at) else { return false };
        // addiu sp, sp, -n
        if w >> 16 == 0x27BD && w & 0x8000 != 0 {
            return true;
        }
        let Some(inst) = p.lift(at) else { return false };
        match inst.exit {
            Exit::Next | Exit::Branch { .. } => at.addr = inst.next_addr(),
            Exit::Jump {
                kind: JumpKind::Return,
                ..
            } => return true,
            Exit::Jump { .. } if matches!(w >> 26, 2 | 3) => {
                let target = (at.addr & 0xF000_0000) | ((w & 0x03FF_FFFF) << 2);
                return is_ram(target);
            }
            _ => return false,
        }
    }
    false
}

/// Find the code in the BIOS and every snapshot. `seeds` are locations
/// from labels, learned ones and play (BIOS code in space 0, RAM code in
/// [`RAM_SPACE`]); `entry` is the boot program's entry point.
pub fn discover(bios: &[u8], images: &[RamImage], seeds: &[Loc], entry: Option<u32>) -> CodeMap {
    let mut map = CodeMap::default();
    let mut merge = |m: CodeMap| {
        map.insts.extend(m.insts);
        map.functions.extend(m.functions);
        map.indirect.extend(m.indirect);
        map.unresolved.extend(m.unresolved);
        map.rejected_seeds.extend(m.rejected_seeds);
    };
    let empty = Vec::new();
    // The BIOS on its own (its ROM code, without any RAM).
    {
        let p = Ps1Platform {
            bios,
            ram: &empty,
            space: u16::MAX - 1,
            ran: &[],
        };
        let mut d = Discovery::new(&p);
        d.seed(
            Loc {
                space: 0,
                addr: isa::RESET,
            },
            Origin::Entry,
        );
        for s in seeds.iter().filter(|s| s.space == 0) {
            d.seed(*s, Origin::Trace);
        }
        d.process();
        merge(d.finish());
    }
    for (k, image) in images.iter().enumerate() {
        let space = k as u16 + 1;
        let p = Ps1Platform {
            bios,
            ram: &image.bytes,
            space,
            ran: &image.ran,
        };
        let mut d = Discovery::new(&p);
        let at = |addr| Loc { space, addr };
        for a in KERNEL.into_iter().chain(entry) {
            if p.word(at(a)).is_some_and(|w| w != 0) {
                d.seed(at(a), Origin::Symbol);
            }
        }
        for &a in &image.ran {
            d.seed(at(a), Origin::Trace);
        }
        // What ran in other snapshots, where this one holds the same code.
        for (j, other) in images.iter().enumerate() {
            if j == k {
                continue;
            }
            for &a in &other.ran {
                let w = |img: &RamImage| {
                    let i = (a & 0x1F_FFFC) as usize;
                    img.bytes.get(i..i + 8).map(|b| b.to_vec())
                };
                if w(image) == w(other) {
                    d.seed(at(a), Origin::Trace);
                }
            }
        }
        for s in seeds.iter().filter(|s| s.space == RAM_SPACE) {
            d.seed(at(s.addr), Origin::Symbol);
        }
        d.process();
        // Functions only reached through pointers: compiled code puts one
        // after another, so try what follows each return.
        for _ in 0..SWEEPS {
            let mut found = false;
            let after: Vec<Loc> = d
                .map()
                .insts
                .iter()
                .filter(|(l, _)| l.space == space)
                .filter(|(l, _)| {
                    p.lift(**l).is_some_and(|i| {
                        matches!(
                            i.exit,
                            Exit::Jump {
                                kind: JumpKind::Return,
                                ..
                            }
                        )
                    })
                })
                .map(|(l, len)| at(l.addr + len))
                .collect();
            for mut next in after {
                // Skip padding between functions.
                for _ in 0..4 {
                    if p.word(next) == Some(0) {
                        next.addr += 4;
                    }
                }
                if d.map().contains(next) || !function_start(&p, next) {
                    continue;
                }
                found |= d.seed(next, Origin::Table);
            }
            if !found {
                break;
            }
            d.process();
        }
        let mut m = d.finish();
        // BIOS code reached from RAM was found on its own above.
        m.insts.retain(|l, _| l.space == space);
        merge(m);
    }
    map.indirect.sort_by_key(|s| s.loc);
    map
}

/// The RAM code found, by snapshot: `space - 1` to its instructions.
pub fn by_image(map: &CodeMap) -> BTreeMap<u16, Vec<u32>> {
    let mut out: BTreeMap<u16, Vec<u32>> = BTreeMap::new();
    for l in map.insts.keys().filter(|l| l.space != 0) {
        out.entry(l.space - 1).or_default().push(l.addr);
    }
    out
}
