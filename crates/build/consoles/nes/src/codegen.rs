//! NES code generation: every instruction discovery found, as Rust.
//!
//! Output is a directory of Rust files (see [`hoist_codegen::regions`]):
//!
//! - `root.rs`: memory helpers and `run`, the entry the dispatcher
//!   ([`hoist_nes::rec`]) calls. `run` picks the bank file from the PRG bank
//!   mapped at the address.
//! - `bNNN.rs`, one per 8 KiB PRG bank, and `ram.rs` for code that runs
//!   from RAM, from the pages modules kept of it.
//!
//! Code is compiled for the bank it was found in, so its reads from its own
//! window (and from windows the board never switches) with a constant
//! address become constants. That holds because a mapper write always
//! returns to the dispatcher.

use crate::discovery;
use hoist_codegen::regions::{Generated, Program, Space};
use hoist_codegen::{Target, Val, reg_name};
use hoist_discovery::CodeMap;
use hoist_discovery::RAM_SPACE;
use hoist_discovery::play::RamRoutine;
use hoist_ir::{Inst, JumpKind, RegInfo, Size};
use hoist_isa_6502 as cpu;
use hoist_nes::cart::Cartridge;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

/// Code compiled for one PRG bank (or RAM).
struct Bank {
    bank: u16,
    /// RAM code, which folds no ROM reads of its own.
    ram: bool,
}

struct NesTarget {
    /// The bank and window (4-7 for $8000-$E000) the code was compiled for;
    /// window 8 for RAM code, which folds nothing of its own.
    bank: usize,
    window: usize,
    /// The routine the instruction is in ([`Space::target`]), in RAM.
    routine: Option<String>,
}

impl Target for NesTarget {
    fn load(&self, addr: &Val, _size: Size) -> String {
        format!("rd::<{}, {}>(cx, {addr})", self.bank, self.window)
    }
    fn store(&self, addr: &Val, value: &Val, _size: Size) -> String {
        match &self.routine {
            Some(r) => format!("cx.write_in(&{r}, {addr}, {value})"),
            None => format!("cx.write({addr}, {value})"),
        }
    }
}

/// `CLI`, `SEI` and `PLP` change the I flag after the interrupt poll.
fn delays_irq_mask(inst: &Inst) -> bool {
    matches!(inst.asm.as_str(), "cli" | "sei" | "plp")
}

/// `RTI` restores the I flag at once.
fn restores_flags(inst: &Inst) -> bool {
    inst.exit.is_jump(JumpKind::ReturnFromInterrupt)
}

impl Space for Bank {
    type Target = NesTarget;

    fn target(&self, inst: &Inst, routine: Option<&str>) -> NesTarget {
        NesTarget {
            bank: self.bank as usize,
            window: if self.ram {
                8
            } else {
                discovery::window(inst.addr)
            },
            routine: routine.map(str::to_string),
        }
    }
    fn stores_look(&self) -> bool {
        true
    }
    fn registers(&self) -> &'static [RegInfo] {
        cpu::REGISTERS
    }
    fn cycles(&self) -> &'static str {
        "cx.m.cycles"
    }
    fn cycles_first(&self) -> bool {
        true
    }
    fn before(&self, inst: &Inst, out: &mut String) {
        if delays_irq_mask(inst) {
            let _ = writeln!(out, "                let old_i = {};", reg_name(cpu::FI));
        }
    }
    fn after(&self, inst: &Inst, out: &mut String) {
        // Page crossings, counted by the ops.
        if hoist_ir::sets(&inst.ops, &[cpu::EXTRA]) {
            let x = reg_name(cpu::EXTRA);
            let _ = writeln!(out, "                cx.m.cycles += {x} as u64; {x} = 0;");
        }
    }
    fn same_region(&self, a: u32, b: u32) -> bool {
        // Code in another window may be another bank at run time.
        a >> 13 == b >> 13
    }
    fn stop(&self, inst: &Inst, _next: u32) -> String {
        format!("{:#x} | ILLEGAL", inst.addr)
    }
    fn leave(&self, inst: &Inst) -> Option<String> {
        if delays_irq_mask(inst) {
            // The next poll still sees the old I flag.
            Some(
                "                cx.irq_mask = old_i != 0;\n                break 'run pc | DELAY;\n"
                    .to_string(),
            )
        } else if restores_flags(inst) {
            // The I flag changed: the dispatcher polls.
            Some("                break 'run pc;\n".to_string())
        } else {
            None
        }
    }
    fn may_fall(&self, inst: &Inst) -> bool {
        !delays_irq_mask(inst) && !restores_flags(inst)
    }
    fn guarded(&self, g: &RamRoutine, items: &[Inst]) -> Vec<usize> {
        // Data operands are read as the code runs, so only opcodes and jump
        // targets are checked.
        let mut at = Vec::new();
        for inst in items {
            let start = (inst.addr - g.addr) as usize;
            let fixed = cpu::fixed_len(g.bytes[start]) as usize;
            at.extend(start..(start + fixed).min(g.bytes.len()));
        }
        at
    }
}

/// Decode a routine copied to RAM.
pub fn lift_ram(r: &RamRoutine) -> Vec<Inst> {
    r.lift(0x02, |a, fetch| cpu::lift_live(a, fetch))
}

fn root_rs(cart: &Cartridge, banks: &[u16], out: &mut Program) -> String {
    let prg_offset = cart.header.prg_offset();
    let fixed: Vec<String> = (0..8)
        .map(|w| cart.never_switched(w))
        .map(|f| f.map_or("usize::MAX".to_string(), |b| b.to_string()))
        .collect();
    let together: Vec<String> = (0..9)
        .map(|w| cart.switched_with(w))
        .map(|r| format!("({}, {})", r.start, r.end))
        .collect();
    let first = cart.first_window() * 0x2000;
    let mut s = String::new();
    let _ = writeln!(
        s,
        "// Generated by `hoist build`. Do not edit.\n\
         use hoist_nes::rec::{{Ctx, DELAY, ILLEGAL, Routine}};\n\n\
         use crate::ROM;\n\
         /// Where PRG ROM starts in the iNES file.\n\
         const PRG: usize = {prg_offset};\n\
         /// The bank each window always holds, where the board never switches it.\n\
         const FIXED: [usize; 8] = [{}];\n\
         /// For each, the first of the windows that switch together with it, with\n\
         /// banks that follow each other, and the one after the last.\n\
         const TOGETHER: [(usize, usize); 9] = [{}];\n\
         /// Where ROM can be from.\n\
         const FIRST: u32 = {first:#x};\n",
        fixed.join(", "),
        together.join(", ")
    );
    s.push_str(
        r#"/// Read a byte. Code compiled for bank `B` in window `W` reads the windows
/// that switch with its own, and those the board never switches, straight from
/// the ROM.
#[inline(always)]
fn rd<const B: usize, const W: usize>(cx: &mut Ctx, a: u32) -> u32 {
    let a = a & 0xFFFF;
    if a >= FIRST {
        let w = a as usize >> 13;
        if w >= TOGETHER[W].0 && w < TOGETHER[W].1 {
            return ROM[PRG + (B + w - W) * 0x2000 + (a as usize & 0x1FFF)] as u32;
        }
        if FIXED[w] != usize::MAX {
            return ROM[PRG + FIXED[w] * 0x2000 + (a as usize & 0x1FFF)] as u32;
        }
    }
    cx.read(a) as u32
}

"#,
    );
    let banked = banks.iter().map(|b| format!("b{b:03x}"));
    let mut s = out.declare(&s, banked.chain(["ram".into()]));
    s.push_str(
        "pub fn run(cx: &mut Ctx, r: &mut [u32; 16], pc: u32) -> u32 {\n    let a = pc & 0xFFFF;\n    if a >= FIRST {\n        return match cx.bank(a as u16) {\n",
    );
    for b in banks {
        let _ = writeln!(s, "            {b} => b{b:03x}::run(cx, r, pc),");
    }
    if cart.can_map_ram(first as u16) {
        s.push_str("            hoist_nes::rec::RAM_SPACE => ram::run(cx, r, pc),\n");
    }
    s.push_str("            _ => pc,\n        };\n    }\n    ram::run(cx, r, pc)\n}\n");
    s
}

/// Write the program for `map`, and the routines in RAM, into `dir`.
pub fn generate(
    rom: &[u8],
    map: &CodeMap,
    ram: &[RamRoutine],
    dir: &Path,
) -> Result<Generated, String> {
    let cart = Cartridge::new(rom).map_err(|e| e.to_string())?;
    let mut out = Program::create(dir)?;
    let mut by_bank: BTreeMap<u16, Vec<Inst>> = BTreeMap::new();
    for loc in map.insts.keys() {
        if loc.space == RAM_SPACE {
            continue;
        }
        by_bank
            .entry(loc.space)
            .or_default()
            .push(discovery::lift_prg(&cart, *loc));
    }
    let module = |b| format!("b{b:03x}");
    let banks = out.spaces(by_bank, module, |bank| Bank { bank, ram: false })?;
    out.ram(&Bank { bank: 0, ram: true }, ram, lift_ram)?;
    let root = root_rs(&cart, &banks, &mut out);
    out.finish(&root)
}
