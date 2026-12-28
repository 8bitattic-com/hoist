//! Game Boy code generation: every instruction discovery found, as Rust.
//!
//! Output is a directory of Rust files (see [`hoist_codegen::regions`]):
//!
//! - `root.rs`: memory helpers, and `run`, the entry the dispatcher
//!   ([`hoist_gb::rec`]) calls. `run` picks the bank file from the address and
//!   the bank currently mapped.
//! - `bNN.rs`, one per ROM bank, and `ram.rs` for code in RAM, from the
//!   pages modules kept of it.
//!
//! Code in a switchable bank is compiled for that bank, so its reads from
//! 0x4000..=0x7FFF with a constant address become constants. That is valid
//! because a write to the mapper always returns to the dispatcher.

use crate::discovery;
use hoist_codegen::regions::{self, Generated, Space};
use hoist_codegen::{Target, Val, reg_name};
use hoist_discovery::play::RamRoutine;
use hoist_discovery::{CodeMap, RAM_SPACE};
use hoist_gb::header::{Header, Mapper};
use hoist_ir::{Exit, Inst, Isa, JumpKind, Op, RegInfo, Size};
use hoist_isa_sm83::{self as sm83, Sm83};
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::io;
use std::path::Path;

// Generated code marks an instruction's shadow entry (run right after `EI`)
// with the bit the runtime's dispatcher passes in.
const _: () = assert!(regions::SHADOW_KEY == hoist_gb::rec::SHADOW);

/// Code compiled for one ROM bank (or RAM).
struct Bank {
    /// Bank whose 0x4000..=0x7FFF reads can be folded, or 0 for "ask the runtime".
    bank: usize,
    /// When the next load or store of the instruction being generated
    /// happens, in cycles from its start ([`sm83::first_access`]).
    at: Cell<u32>,
}

impl Bank {
    fn new(bank: usize) -> Self {
        Bank {
            bank,
            at: Cell::new(0),
        }
    }

    fn next_access(&self) -> u32 {
        let at = self.at.get();
        self.at.set(at + sm83::ACCESS_CYCLES);
        at
    }
}

struct GbTarget<'a> {
    bank: &'a Bank,
    /// The routine the instruction is in ([`Space::ram_target`]), in RAM.
    routine: Option<String>,
}

impl Target for GbTarget<'_> {
    fn load(&self, addr: &Val, _size: Size) -> String {
        let (bank, at) = (self.bank.bank, self.bank.next_access());
        format!("rd::<{bank}>(cx, {addr}, {at})")
    }
    fn store(&self, addr: &Val, value: &Val, _size: Size) -> String {
        let at = self.bank.next_access();
        match &self.routine {
            Some(r) => format!("cx.write_in(&{r}, {addr}, {value}, {at})"),
            None => format!("cx.write({addr}, {value}, {at})"),
        }
    }
}

fn is_ei(inst: &Inst) -> bool {
    inst.ops
        .iter()
        .any(|op| matches!(op, Op::Set { reg, .. } if *reg == sm83::IME_PENDING))
        && inst.asm == "ei"
}

/// Whether the instruction enables interrupts at once (`RETI`): the
/// dispatcher must check for pending interrupts right after it.
fn enables_interrupts(inst: &Inst) -> bool {
    matches!(
        inst.exit,
        Exit::Jump {
            kind: JumpKind::ReturnFromInterrupt,
            ..
        }
    )
}

impl<'a> Space for &'a Bank {
    type Target = GbTarget<'a>;

    fn target(&self, _inst: &Inst) -> GbTarget<'a> {
        GbTarget {
            bank: self,
            routine: None,
        }
    }
    fn ram_target(&self, _inst: &Inst, routine: &str) -> Option<GbTarget<'a>> {
        Some(GbTarget {
            bank: self,
            routine: Some(routine.to_string()),
        })
    }
    fn registers(&self) -> &'static [RegInfo] {
        sm83::REGISTERS
    }
    fn before(&self, inst: &Inst, _out: &mut String) {
        self.at.set(sm83::first_access(inst));
    }
    fn cycles(&self) -> &'static str {
        "cx.cyc"
    }
    fn cycles_first(&self) -> bool {
        false
    }
    fn stop(&self, inst: &Inst, next: u32) -> String {
        match inst.exit {
            Exit::Halt => format!("{next:#x} | HALT"),
            Exit::Stop => format!("{next:#x} | STOP"),
            _ => format!("{:#x} | ILLEGAL", inst.addr),
        }
    }
    fn leave(&self, inst: &Inst) -> Option<String> {
        // Interrupts are now enabled, so let the dispatcher check.
        enables_interrupts(inst).then(|| "                break 'run pc;\n".to_string())
    }
    fn may_fall(&self, inst: &Inst) -> bool {
        !enables_interrupts(inst) && !is_ei(inst)
    }
    fn after_budget(&self, inst: &Inst, next: u32, shadows: &BTreeSet<u32>) -> Option<String> {
        // The instruction after `EI` runs with the enable still pending: its
        // shadow entry commits it, then returns to the dispatcher.
        is_ei(inst).then(|| {
            if shadows.contains(&next) {
                "                pc |= SHADOW;\n".to_string()
            } else {
                "                break 'run pc;\n".to_string()
            }
        })
    }
    fn shadows(&self, items: &[Inst]) -> BTreeSet<u32> {
        // An interrupt taken while `EI` is still pending makes the handler's first
        // instruction the one that commits it, so the vectors need shadow cases too.
        items
            .iter()
            .filter(|i| is_ei(i))
            .map(|i| i.next_addr() & 0xFFFF)
            .chain((0..5).map(|n| sm83::interrupt_vector(n) as u32))
            .collect()
    }
    fn shadow_commit(&self) -> String {
        let (pending, ime) = (reg_name(sm83::IME_PENDING), reg_name(sm83::IME));
        format!("                if {pending} != 0 {{ {ime} = 1; {pending} = 0; }}\n")
    }
}

/// Decode a routine copied to RAM.
pub fn lift_ram(r: &RamRoutine) -> Vec<Inst> {
    r.lift(0, |a, fetch| Sm83.lift(a, fetch))
}

fn root_rs(
    rom_len: usize,
    low_fixed: bool,
    banks: &[u16],
    dir: &Path,
    g: &mut Generated,
) -> String {
    let mut s = String::new();
    let _ = writeln!(
        s,
        "// Generated by `hoist build`. Do not edit.\n\
         use hoist_gb::rec::{{Ctx, HALT, ILLEGAL, Routine, SHADOW, STOP}};\n\n\
         // The game, embedded once by the module; compiled for a {rom_len}-byte ROM.\n\
         use crate::ROM;\n\
         /// Whether 0x0000..=0x3FFF always maps bank 0 (every mapper but MBC1's).\n\
         const LOW_FIXED: bool = {low_fixed};\n"
    );
    s.push_str(
        r#"/// Read a byte, `at` cycles into the instruction. `B` is the bank the calling
/// code was compiled for (0 = ask the runtime).
#[inline(always)]
fn rd<const B: usize>(cx: &mut Ctx, a: u32, at: u32) -> u32 {
    let a = a & 0xFFFF;
    if LOW_FIXED && a < 0x4000 {
        ROM[a as usize] as u32
    } else if B != 0 && a >= 0x4000 && a < 0x8000 {
        ROM[B * 0x4000 + (a as usize - 0x4000)] as u32
    } else {
        cx.read(a, at) as u32
    }
}

"#,
    );
    let banked = banks.iter().map(|b| format!("b{b:02x}"));
    let mut s = g.declare(dir, &s, banked.chain(["ram".into()]));
    s.push_str(
        "pub fn run(cx: &mut Ctx, r: &mut [u32; 16], pc: u32) -> u32 {\n    let a = pc & 0xFFFF;\n",
    );
    // Code there is compiled for bank 0: if MBC1's mode 1 maps another,
    // returning `pc` untouched runs it on the interpreter.
    s.push_str("    if a < 0x4000 {\n");
    if banks.contains(&0) {
        s.push_str("        if LOW_FIXED || cx.bank0() == 0 {\n            return b00::run(cx, r, pc);\n        }\n");
    }
    s.push_str("        return pc;\n    }\n");
    s.push_str("    if a < 0x8000 {\n        return match cx.high_bank() {\n");
    for b in banks.iter().filter(|&&b| b != 0) {
        let _ = writeln!(s, "            {b} => b{b:02x}::run(cx, r, pc),");
    }
    s.push_str("            _ => pc,\n        };\n    }\n    ram::run(cx, r, pc)\n}\n");
    s
}

/// Write the program for `map`, and the routines in RAM, into `dir`.
pub fn generate(
    rom: &[u8],
    header: &Header,
    map: &CodeMap,
    ram: &[RamRoutine],
    dir: &Path,
) -> io::Result<Generated> {
    std::fs::create_dir_all(dir)?;
    let dir = std::fs::canonicalize(dir)?;
    let mut by_bank: BTreeMap<u16, Vec<Inst>> = BTreeMap::new();
    for loc in map.insts.keys() {
        if loc.space == RAM_SPACE {
            continue;
        }
        by_bank
            .entry(loc.space)
            .or_default()
            .push(discovery::lift_rom(rom, *loc));
    }
    let ram: Vec<(RamRoutine, Vec<Inst>)> = ram.iter().map(|r| (r.clone(), lift_ram(r))).collect();
    let banks: Vec<Bank> = (0..=by_bank.keys().max().copied().unwrap_or(0))
        .map(|b| Bank::new(b as usize))
        .collect();
    let in_ram = Bank::new(0);
    let mut g = Generated::default();
    let written = regions::write_program(
        &dir,
        by_bank,
        |b| format!("b{b:02x}.rs"),
        |b| &banks[b as usize],
        &mut g,
    )?;
    regions::write_ram(&dir, &&in_ram, &ram, &mut g)?;
    let low_fixed = !matches!(header.cartridge.mapper, Mapper::Mbc1 | Mapper::Mbc1M);
    std::fs::write(
        dir.join("root.rs"),
        root_rs(rom.len(), low_fixed, &written, &dir, &mut g),
    )?;
    Ok(g)
}
