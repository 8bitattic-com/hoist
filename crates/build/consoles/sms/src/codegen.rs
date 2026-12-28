//! Master System and Game Gear code generation: every instruction discovery
//! found, as Rust.
//!
//! Output is a directory of Rust files (see [`hoist_codegen::regions`]):
//!
//! - `root.rs`: memory helpers, and `run`, the entry the dispatcher
//!   ([`hoist_sms::rec`]) calls. `run` picks the bank file from the bank
//!   mapped at the address.
//! - `bNN.rs`, one per 16 KiB ROM bank, for whichever slots its code was found
//!   in, and `ram.rs` for code in RAM, from the pages modules kept of it.
//! - `low.rs`: bank 0's first 1 KiB again, for when Sega's mapper has another
//!   bank in the first slot. That part stays, but not what follows it.
//! - `seam.rs`: the instruction that starts in bank 0 and ends in bank 1, run
//!   while those are where they start.
//!
//! Code is compiled for the bank it was found in, so its reads from its own
//! slot with a constant address become constants. That is valid because a
//! write to the mapper always returns to the dispatcher.

use crate::discovery::RomView;
use hoist_codegen::regions::{self, Generated, Space};
use hoist_codegen::{Target, Val};
use hoist_discovery::play::RamRoutine;
use hoist_discovery::{CodeMap, RAM_SPACE};
use hoist_ir::{Exit, Inst, JumpKind, Op, RegInfo, Size};
use hoist_isa_z80::{self as z80, IN, OUT, Timed, Z80};
use hoist_sms::cart::FIXED;
use hoist_sms::header::Mapper;
use hoist_sms::rec::REGS;
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::io;
use std::path::Path;

/// The space of `low.rs`: no cartridge has so many banks.
const LOW: u16 = 0x8000;
/// The space of `seam.rs`.
const SEAM: u16 = 0x8001;
/// The part of memory whose reads the code in those two folds: none.
const NO_PART: usize = 8;

/// When each port instruction reaches its port, in T-states from its start,
/// by its text. The operands don't change it.
#[derive(Default)]
struct PortTimes(RefCell<HashMap<String, u32>>);

impl PortTimes {
    /// Take note of an instruction, and hand it on.
    fn note(&self, timed: Timed) -> Inst {
        // Accesses are in the order of the ops, those under a condition last.
        let access = |op: &&Op| matches!(op, Op::Load { .. } | Op::Store { .. } | Op::Call { .. });
        let call = timed.inst.ops.iter().filter(access);
        let call = call
            .zip(&timed.accesses)
            .find(|(op, _)| matches!(op, Op::Call { .. }));
        if let Some((_, &at)) = call {
            self.0.borrow_mut().insert(timed.inst.asm.clone(), at);
        }
        timed.inst
    }

    fn of(&self, inst: &Inst) -> u32 {
        self.0.borrow().get(&inst.asm).copied().unwrap_or(0)
    }
}

/// Code compiled for one ROM bank, or another space.
struct Bank<'a> {
    space: u16,
    ports: &'a PortTimes,
    view: &'a RomView,
}

struct SmsTarget {
    /// RAM's code runs on while the cartridge is switched off, so nothing it
    /// reads there is certain.
    in_ram: bool,
    bank: usize,
    /// Which 8 KiB of the CPU's addresses the code is in, or [`NO_PART`].
    part: usize,
    port_at: u32,
    /// The routine the instruction is in ([`Space::ram_target`]), in RAM.
    routine: Option<String>,
}

impl Target for SmsTarget {
    fn load(&self, addr: &Val, _size: Size) -> String {
        if self.in_ram {
            return format!("u32::from(cx.read({addr}))");
        }
        format!("rd::<{}, {}>(cx, {addr})", self.bank, self.part)
    }
    fn store(&self, addr: &Val, value: &Val, _size: Size) -> String {
        match &self.routine {
            Some(r) => format!("cx.write_in(&{r}, {addr}, {value})"),
            None => format!("cx.write({addr}, {value})"),
        }
    }
    fn call(&self, func: u16, args: &[Val]) -> String {
        let at = self.port_at;
        match (func, args) {
            (IN, [port]) => format!("cx.port_in({port}, {at})"),
            (OUT, [port, value]) => format!("cx.port_out({port}, {value}, {at})"),
            _ => unreachable!("the Z80 has no function {func}"),
        }
    }
}

/// Whether the dispatcher must look for an interrupt right after `inst`: it
/// holds one off for just one instruction, or may let one in.
fn returns(inst: &Inst) -> bool {
    let ends_interrupt = matches!(
        inst.exit,
        Exit::Jump {
            kind: JumpKind::ReturnFromInterrupt,
            ..
        }
    );
    ends_interrupt || z80::holds_interrupts(inst)
}

impl Space for Bank<'_> {
    type Target = SmsTarget;

    fn target(&self, inst: &Inst) -> SmsTarget {
        let folds = self.space < LOW;
        SmsTarget {
            in_ram: self.space == RAM_SPACE,
            bank: if folds { self.space as usize } else { 0 },
            part: if !folds {
                NO_PART
            } else {
                inst.addr as usize >> 13
            },
            port_at: self.ports.of(inst),
            routine: None,
        }
    }
    fn ram_target(&self, inst: &Inst, routine: &str) -> Option<SmsTarget> {
        Some(SmsTarget {
            routine: Some(routine.to_string()),
            ..self.target(inst)
        })
    }
    fn registers(&self) -> &'static [RegInfo] {
        z80::REGISTERS
    }
    fn reg_slots(&self) -> usize {
        REGS
    }
    fn cycles(&self) -> &'static str {
        "cx.cyc"
    }
    fn cycles_first(&self) -> bool {
        false
    }
    fn same_region(&self, a: u32, b: u32) -> bool {
        // Code in another slot may be another bank at run time.
        self.view.together(a, b)
    }
    fn stop(&self, _inst: &Inst, next: u32) -> String {
        // Only `halt` stops a Z80.
        format!("{next:#x} | HALT")
    }
    fn leave(&self, inst: &Inst) -> Option<String> {
        returns(inst).then(|| "                break 'run pc;\n".to_string())
    }
    fn may_fall(&self, inst: &Inst) -> bool {
        !returns(inst)
    }
}

/// Decode a routine copied to RAM.
pub fn lift_ram(r: &RamRoutine) -> Vec<Inst> {
    r.lift(0, |a, fetch| Z80.lift_timed(a, fetch).inst)
}

/// The Rust module a space's code is in.
fn module(space: u16) -> String {
    match space {
        LOW => "low".to_string(),
        SEAM => "seam".to_string(),
        bank => format!("b{bank:02x}"),
    }
}

fn root_rs(view: &RomView, rom_len: usize, banks: &[u16], dir: &Path, g: &mut Generated) -> String {
    let fixed = match view.mapper {
        // The first 1 KiB is dealt with on its own.
        Mapper::Sega | Mapper::Codemasters => ["usize::MAX"; 3].join(", "),
        Mapper::None => view.first_banks().map(|b| b.to_string()).join(", "),
    };
    let mut s = String::new();
    let _ = writeln!(
        s,
        "// Generated by `hoist build`. Do not edit.\n\
         use hoist_sms::rec::{{Ctx, HALT, REGS, Routine}};\n\n\
         // The game, embedded once by the module; compiled for a {rom_len}-byte ROM.\n\
         use crate::ROM;\n\
         /// Whether the ROM is whole banks, so that reads can go straight to it.\n\
         const WHOLE: bool = {};\n\
         /// Whether the first 1 KiB is always bank 0's.\n\
         const LOW_FIXED: bool = {};\n\
         /// Whether the last slot's second half can be RAM while its first is ROM.\n\
         const HALF_RAM: bool = {};\n\
         /// The bank each slot always holds, on a cartridge that can't change it.\n\
         const FIXED: [usize; 3] = [{fixed}];\n",
        rom_len.is_multiple_of(0x4000),
        view.mapper == Mapper::Sega,
        view.mapper == Mapper::Codemasters,
    );
    let _ = writeln!(
        s,
        r#"/// Read a byte. Code compiled for bank `B`, in the CPU's 8 KiB part `P`, reads
/// its own slot straight from the ROM, and whatever else never changes.
#[inline(always)]
fn rd<const B: usize, const P: usize>(cx: &mut Ctx, a: u32) -> u32 {{
    let a = a as usize & 0xFFFF;
    if WHOLE && a < 0xC000 {{
        let own = if HALF_RAM && P >= 4 {{ a >> 13 == P }} else {{ a >> 14 == P >> 1 }};
        if LOW_FIXED && a < {FIXED:#x} {{
            return ROM[a] as u32;
        }}
        if own {{
            return ROM[B * 0x4000 + (a & 0x3FFF)] as u32;
        }}
        if FIXED[a >> 14] != usize::MAX {{
            return ROM[FIXED[a >> 14] * 0x4000 + (a & 0x3FFF)] as u32;
        }}
    }}
    cx.read(a as u32) as u32
}}
"#
    );
    let banked = banks.iter().map(|&b| module(b).to_string());
    let mut s = g.declare(dir, &s, banked.chain(["ram".into()]));
    s.push_str(
        "pub fn run(cx: &mut Ctx, r: &mut [u32; REGS], pc: u32) -> u32 {\n    let a = pc & 0xFFFF;\n",
    );
    if banks.contains(&LOW) {
        let _ = writeln!(
            s,
            "    if a < {FIXED:#x} && cx.bank({FIXED:#x}) != Some(0) {{\n        return low::run(cx, r, pc);\n    }}"
        );
    }
    if banks.contains(&SEAM) {
        s.push_str(
            "    if (0x3FFD..0x4000).contains(&a) && (cx.bank(0x3FFF), cx.bank(0x4000)) == (Some(0), Some(1)) {
        let next = seam::run(cx, r, pc);
        if next != pc {
            return next;
        }
    }
",
        );
    }
    s.push_str("    match cx.bank(a) {\n        None => ram::run(cx, r, pc),\n");
    for &b in banks.iter().filter(|&&b| b < LOW) {
        let _ = writeln!(s, "        Some({b}) => {}::run(cx, r, pc),", module(b));
    }
    s.push_str("        _ => pc,\n    }\n}\n");
    s
}

/// Write the program for `map`, and the routines in RAM, into `dir`.
pub fn generate(
    view: &RomView,
    rom_len: usize,
    map: &CodeMap,
    ram: &[RamRoutine],
    dir: &Path,
) -> io::Result<Generated> {
    std::fs::create_dir_all(dir)?;
    let dir = std::fs::canonicalize(dir)?;
    let ports = PortTimes::default();
    let mut by_bank: BTreeMap<u16, Vec<Inst>> = BTreeMap::new();
    for loc in map.insts.keys().filter(|loc| loc.space != RAM_SPACE) {
        let inst = ports.note(view.lift_timed(*loc));
        if view.mapper == Mapper::Sega && inst.next_addr() <= FIXED as u32 {
            by_bank.entry(LOW).or_default().push(inst.clone());
        }
        let seam = view.is_seam(*loc, inst.next_addr() - 1);
        let space = if seam { SEAM } else { loc.space };
        by_bank.entry(space).or_default().push(inst);
    }
    let in_ram = |r: &RamRoutine| {
        let lift = |a, fetch: &mut dyn FnMut(u32) -> u8| ports.note(Z80.lift_timed(a, fetch));
        (r.clone(), r.lift(0, lift))
    };
    let ram: Vec<(RamRoutine, Vec<Inst>)> = ram.iter().map(in_ram).collect();
    let space = |space| Bank {
        space,
        ports: &ports,
        view,
    };
    let mut g = Generated::default();
    let written = regions::write_program(
        &dir,
        by_bank,
        |b| format!("{}.rs", module(b)),
        space,
        &mut g,
    )?;
    regions::write_ram(&dir, &space(RAM_SPACE), &ram, &mut g)?;
    std::fs::write(
        dir.join("root.rs"),
        root_rs(view, rom_len, &written, &dir, &mut g),
    )?;
    Ok(g)
}
