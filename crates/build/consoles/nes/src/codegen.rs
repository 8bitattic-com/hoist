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
use hoist_codegen::regions::{self, Generated, Space};
use hoist_codegen::{Target, Val, reg_name};
use hoist_discovery::CodeMap;
use hoist_discovery::RAM_SPACE;
use hoist_discovery::play::RamRoutine;
use hoist_ir::{Exit, Inst, JumpKind, Op, RegInfo, Size};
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
    /// The bank and window (0-3 for $8000-$E000) the code was compiled for;
    /// window 4 for RAM code, which folds nothing of its own.
    bank: usize,
    window: usize,
    /// The routine the instruction is in ([`Space::ram_target`]), in RAM.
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

fn sets_extra(ops: &[Op]) -> bool {
    ops.iter().any(|op| match op {
        Op::Set { reg, .. } => *reg == cpu::EXTRA,
        Op::If { ops, .. } => sets_extra(ops),
        _ => false,
    })
}

/// `CLI`, `SEI` and `PLP` change the I flag after the interrupt poll.
fn delays_irq_mask(inst: &Inst) -> bool {
    matches!(inst.asm.as_str(), "cli" | "sei" | "plp")
}

/// `RTI` restores the I flag at once.
fn restores_flags(inst: &Inst) -> bool {
    matches!(
        inst.exit,
        Exit::Jump {
            kind: JumpKind::ReturnFromInterrupt,
            ..
        }
    )
}

impl Space for Bank {
    type Target = NesTarget;

    fn target(&self, inst: &Inst) -> NesTarget {
        NesTarget {
            bank: self.bank as usize,
            window: if self.ram {
                4
            } else {
                (inst.addr as usize - 0x8000) >> 13
            },
            routine: None,
        }
    }
    fn ram_target(&self, inst: &Inst, routine: &str) -> Option<NesTarget> {
        Some(NesTarget {
            routine: Some(routine.to_string()),
            ..self.target(inst)
        })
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
        if sets_extra(&inst.ops) {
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

fn root_rs(
    prg_offset: usize,
    fixed: [Option<u16>; 4],
    banks: &[u16],
    dir: &Path,
    g: &mut Generated,
) -> String {
    let fixed: Vec<String> = fixed
        .iter()
        .map(|f| f.map_or("usize::MAX".to_string(), |b| b.to_string()))
        .collect();
    let mut s = String::new();
    let _ = writeln!(
        s,
        "// Generated by `hoist build`. Do not edit.\n\
         use hoist_nes::rec::{{Ctx, DELAY, ILLEGAL, Routine}};\n\n\
         use crate::ROM;\n\
         /// Where PRG ROM starts in the iNES file.\n\
         const PRG: usize = {prg_offset};\n\
         /// The bank each PRG window always holds, where the board never switches it.\n\
         const FIXED: [usize; 4] = [{}];\n",
        fixed.join(", ")
    );
    s.push_str(
        r#"/// Read a byte. Code compiled for bank `B` in window `W` reads its own
/// window, and windows the board never switches, straight from the ROM.
#[inline(always)]
fn rd<const B: usize, const W: usize>(cx: &mut Ctx, a: u32) -> u32 {
    let a = a & 0xFFFF;
    if a >= 0x8000 {
        let w = (a as usize - 0x8000) >> 13;
        if w == W {
            return ROM[PRG + B * 0x2000 + (a as usize & 0x1FFF)] as u32;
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
    let mut s = g.declare(dir, &s, banked.chain(["ram".into()]));
    s.push_str(
        "pub fn run(cx: &mut Ctx, r: &mut [u32; 16], pc: u32) -> u32 {\n    let a = pc & 0xFFFF;\n    if a >= 0x8000 {\n        return match cx.bank(a as u16) {\n",
    );
    for b in banks {
        let _ = writeln!(s, "            {b} => b{b:03x}::run(cx, r, pc),");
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
    let io = |e: std::io::Error| format!("{}: {e}", dir.display());
    std::fs::create_dir_all(dir).map_err(io)?;
    let dir = std::fs::canonicalize(dir).map_err(io)?;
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
    let ram: Vec<(RamRoutine, Vec<Inst>)> = ram.iter().map(|r| (r.clone(), lift_ram(r))).collect();
    let mut g = Generated::default();
    let banks = regions::write_program(
        &dir,
        by_bank,
        |b| format!("b{b:03x}.rs"),
        |bank| Bank { bank, ram: false },
        &mut g,
    )
    .map_err(io)?;
    regions::write_ram(&dir, &Bank { bank: 0, ram: true }, &ram, &mut g).map_err(io)?;
    let prg_offset = cart.header.prg_offset();
    let fixed = std::array::from_fn(|w| cart.never_switched(w));
    std::fs::write(
        dir.join("root.rs"),
        root_rs(prg_offset, fixed, &banks, &dir, &mut g),
    )
    .map_err(io)?;
    Ok(g)
}
