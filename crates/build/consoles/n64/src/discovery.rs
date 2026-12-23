//! Nintendo 64 code discovery.
//!
//! Games run from RDRAM, so code is found in copies of the pages it ran
//! from ([`RamImage`]s, each a page and the word after it): the ones
//! booting saw, the ones play saw, and the ones modules kept. Code in copy
//! `k` is in space `k + 1`, and discovery stays in its page: a jump out of
//! it goes back to the dispatcher. Seeds in each copy are what ran while
//! the page held it, and labelled and learned locations in the page.
//!
//! Copies of IMEM (at [`IMEM_BASE`]) hold the RSP's microcode, found the
//! same way with the RSP's instructions, at its addresses (IMEM offsets).

use hoist_discovery::eval::{self, Consts};
use hoist_discovery::play::RamImage;
use hoist_discovery::{CodeMap, Discovery, Loc, Origin, Platform, RAM_SPACE, State};
use hoist_ir::Inst;
use hoist_isa_vr4300::{self as isa, Vr4300};
use hoist_n64::code::{IMEM_BASE, PAGE, mapped};

#[derive(Clone, Debug, PartialEq)]
pub struct Regs(Consts);

impl State for Regs {
    fn merge(&mut self, other: &Self) -> bool {
        self.0.merge(&other.0)
    }
}

pub struct PagePlatform<'a> {
    pub image: &'a RamImage,
    /// The space the copy's code is in.
    pub space: u16,
    /// Whether the copy is IMEM, the RSP's.
    pub rsp: bool,
}

/// Whether `image` is a copy of IMEM.
pub fn is_imem(image: &RamImage) -> bool {
    image.base == IMEM_BASE
}

impl<'a> PagePlatform<'a> {
    pub fn new(image: &'a RamImage, space: u16) -> Self {
        PagePlatform {
            image,
            space,
            rsp: is_imem(image),
        }
    }

    /// The address in this copy's code of code noted to run at `at` (as
    /// pages and labels hold it), when the copy holds it.
    pub fn local(&self, at: u32) -> Option<u32> {
        if self.rsp {
            (at & !0xFFF == IMEM_BASE).then_some(at & 0xFFF)
        } else {
            self.in_page(at).then_some(at)
        }
    }

    /// Where code at `addr` in this copy is noted to run.
    pub fn noted(&self, addr: u32) -> u32 {
        if self.rsp { IMEM_BASE | addr } else { addr }
    }

    fn byte(&self, space: u16, addr: u32) -> Option<u8> {
        if space != self.space {
            return None;
        }
        let off = if self.rsp {
            addr as usize & 0xFFF
        } else {
            // The next page's first word isn't known to follow a page the
            // TLB maps.
            let off = addr.wrapping_sub(self.image.base);
            if off >= PAGE && mapped(self.image.base) {
                return None;
            }
            off as usize
        };
        self.image.bytes.get(off).copied()
    }

    pub fn word(&self, loc: Loc) -> Option<u32> {
        let b = |i| self.byte(loc.space, loc.addr.wrapping_add(i));
        Some(u32::from_be_bytes([b(0)?, b(1)?, b(2)?, b(3)?]))
    }

    fn in_page(&self, addr: u32) -> bool {
        if self.rsp {
            addr < PAGE
        } else {
            addr.wrapping_sub(self.image.base) < PAGE
        }
    }

    fn registers(&self) -> &'static [hoist_ir::RegInfo] {
        if self.rsp {
            hoist_isa_rsp::REGISTERS
        } else {
            isa::REGISTERS
        }
    }
}

impl Platform for PagePlatform<'_> {
    type State = Regs;

    const OPCODES: usize = 64;

    fn opcode(&self, loc: Loc) -> Option<usize> {
        self.word(loc).map(|w| (w >> 26) as usize)
    }

    fn lift(&self, loc: Loc) -> Option<Inst> {
        if loc.addr & 3 != 0 || !self.in_page(loc.addr) {
            return None;
        }
        // A run of zero words is cleared memory, not code, unless it ran.
        let zeros = self.image.ran.binary_search(&self.noted(loc.addr)).is_err()
            && (0..8).all(|i| {
                self.word(Loc {
                    space: loc.space,
                    addr: loc.addr.wrapping_add(i * 4),
                })
                .is_none_or(|w| w == 0)
            });
        if zeros {
            return None;
        }
        let mut missing = false;
        let mut fetch = |a| {
            self.byte(loc.space, a).unwrap_or_else(|| {
                missing = true;
                0
            })
        };
        let inst = if self.rsp {
            hoist_isa_rsp::lift(loc.addr, &mut fetch)
        } else {
            hoist_ir::Isa::lift(&Vr4300, loc.addr, &mut fetch)
        };
        (!missing).then_some(inst)
    }

    fn seed_state(&self, _loc: Loc) -> Regs {
        Regs(Consts::unknown(self.registers()))
    }

    fn transfer(&self, _loc: Loc, inst: &Inst, state: &mut Regs) -> Option<u32> {
        // RDRAM's bytes aren't constant.
        eval::eval(inst, &mut state.0, &|_| None).target
    }

    fn locate(&self, _from: Loc, addr: u32, _state: &Regs) -> Option<Loc> {
        self.in_page(addr).then_some(Loc {
            space: self.space,
            addr,
        })
    }

    fn fall(&self, loc: Loc, addr: u32, _state: &Regs) -> Option<Loc> {
        self.in_page(addr).then_some(Loc {
            space: loc.space,
            addr,
        })
    }

    fn after_call(&self, _site: Loc, _callee: Option<Loc>, before: &Regs) -> Regs {
        let mut after = Consts::unknown(self.registers());
        if self.rsp {
            return Regs(after);
        }
        // Calls keep the stack and global pointers.
        for r in [isa::SP, isa::gpr(28)] {
            after.regs[r.0 as usize] = before.0.regs[r.0 as usize];
        }
        Regs(after)
    }
}

/// Find the code in every page copy. `seeds` are locations from labels,
/// learned ones and play, in [`RAM_SPACE`].
pub fn discover(images: &[RamImage], seeds: &[Loc]) -> CodeMap {
    let mut map = CodeMap::default();
    for (k, image) in images.iter().enumerate() {
        let space = k as u16 + 1;
        let p = PagePlatform::new(image, space);
        let mut d = Discovery::new(&p);
        let at = |addr| Loc { space, addr };
        for a in image.ran.iter().filter_map(|&a| p.local(a)) {
            d.seed(at(a), Origin::Trace);
        }
        for a in seeds
            .iter()
            .filter(|s| s.space == RAM_SPACE)
            .filter_map(|s| p.local(s.addr))
        {
            d.seed(at(a), Origin::Symbol);
        }
        d.process();
        let m = d.finish();
        map.insts.extend(m.insts);
        map.functions.extend(m.functions);
        map.indirect.extend(m.indirect);
        map.unresolved.extend(m.unresolved);
        map.rejected_seeds.extend(m.rejected_seeds);
    }
    map.indirect.sort_by_key(|s| s.loc);
    map
}
