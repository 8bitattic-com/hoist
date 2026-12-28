//! Super NES code generation: every instruction discovery found, as Rust.
//!
//! Output is a directory of Rust files (see [`hoist_codegen::regions`]):
//!
//! - `root.rs`: `run`, the entry the dispatcher ([`hoist_snes::rec`])
//!   calls. `run` picks the file by the CPU's mode flags and the program
//!   bank.
//! - `bMBB.rs`, one per mode `M` and bank `BB` with code.
//! - `ram.rs`: code that runs from RAM, from the pages modules kept of it,
//!   a routine per mode it ran in.
//!
//! Code is compiled for the mode it was found in, so an instruction that
//! changes the mode (or the I flag, which decides when interrupts are due)
//! returns to the dispatcher. Code in RAM runs only in the mode it was
//! decoded for, and only where RAM holds its bytes.

use crate::discovery;
use hoist_codegen::regions::{self, Generated, Space};
use hoist_codegen::{Target, Val, reg_name};
use hoist_discovery::play::RamRoutine;
use hoist_discovery::{CodeMap, RAM_SPACE};
use hoist_ir::{Exit, Inst, Op, Reg, RegInfo, Size};
use hoist_isa_65816::{self as isa, Mode};
use hoist_snes::cart::Cartridge;
use hoist_snes::cpu;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

/// Code compiled for one mode and bank, or for RAM.
struct Code {
    /// Whether the game can switch the bank's ROM to fast access: then a
    /// fetch costs what the machine says, not a fixed 8 clocks.
    fast: bool,
    /// Code in RAM, whose fetches cost what its address does.
    ram: bool,
}

struct Bus {
    /// The routine the instruction is in ([`Space::ram_target`]), in RAM.
    routine: Option<String>,
}

impl Target for Bus {
    fn load(&self, addr: &Val, _size: Size) -> String {
        format!("cx.read({addr})")
    }
    fn store(&self, addr: &Val, value: &Val, _size: Size) -> String {
        match &self.routine {
            Some(r) => format!("cx.write_in(&{r}, {addr}, {value})"),
            None => format!("cx.write({addr}, {value})"),
        }
    }
}

/// Whether the ops write any of `regs`.
fn sets(ops: &[Op], regs: &[Reg]) -> bool {
    ops.iter().any(|op| match op {
        Op::Set { reg, .. } => regs.contains(reg),
        Op::If { ops, .. } => sets(ops, regs),
        _ => false,
    })
}

/// Whether the instruction may change the mode, which picks the code that
/// runs next, or the I flag, which the budget was computed for.
fn changes_mode(inst: &Inst) -> bool {
    sets(&inst.ops, &[isa::FM, isa::FX, isa::FE, isa::FI])
}

impl Space for Code {
    type Target = Bus;

    fn target(&self, _inst: &Inst) -> Bus {
        Bus { routine: None }
    }
    fn ram_target(&self, _inst: &Inst, routine: &str) -> Option<Bus> {
        Some(Bus {
            routine: Some(routine.to_string()),
        })
    }
    fn registers(&self) -> &'static [RegInfo] {
        isa::REGISTERS
    }
    fn cycles(&self) -> &'static str {
        "cx.m.clock"
    }
    fn cycles_first(&self) -> bool {
        true
    }
    fn pc_mask(&self) -> u32 {
        0xFF_FFFF
    }
    fn next(&self, inst: &Inst) -> u32 {
        cpu::next_addr(inst)
    }
    fn before(&self, inst: &Inst, out: &mut String) {
        // The fetches, where their cost is not fixed (and so not already in
        // the instruction's own).
        if self.ram {
            let _ = writeln!(
                out,
                "                cx.m.clock += {} * cx.m.speed({:#x});",
                inst.len, inst.addr
            );
        } else if self.fast {
            let _ = writeln!(
                out,
                "                cx.m.clock += {} * cx.m.rom_speed;",
                inst.len
            );
        }
    }
    fn after(&self, inst: &Inst, out: &mut String) {
        // Internal cycles that depend on data, counted by the ops.
        if sets(&inst.ops, &[isa::EXTRA]) {
            let x = reg_name(isa::EXTRA);
            let _ = writeln!(
                out,
                "                cx.m.clock += {x} as u64 * {}; {x} = 0;",
                cpu::INTERNAL
            );
        }
    }
    fn stop(&self, inst: &Inst, next: u32) -> String {
        match inst.exit {
            Exit::Halt => format!("{next:#x} | WAIT"),
            _ => format!("{:#x} | STOP", inst.addr),
        }
    }
    fn leave(&self, inst: &Inst) -> Option<String> {
        changes_mode(inst).then(|| "                break 'run pc;\n".to_string())
    }
    fn may_fall(&self, inst: &Inst) -> bool {
        !changes_mode(inst)
    }
    fn ram_entry(&self, routine: &RamRoutine) -> Option<String> {
        Some(format!("{} == {}", mode_of_regs(), routine.space))
    }
}

/// The CPU's mode as [`Mode::bits`] numbers it (M, X and E), from the
/// registers `r`, as Rust.
fn mode_of_regs() -> String {
    let (m, x, e) = (isa::FM.0, isa::FX.0, isa::FE.0);
    format!("(r[{m}] | r[{x}] << 1 | r[{e}] << 2)")
}

/// Decode a routine in RAM, in the mode it ran in.
pub fn lift_ram(r: &RamRoutine) -> Vec<Inst> {
    r.lift(0, |a, fetch| cpu::lift(Mode::from_bits(r.space), a, fetch))
}

/// The file's key for code in `mode` (its bits) and `bank`.
fn key(mode: u16, bank: u32) -> u16 {
    mode << 8 | bank as u16
}

fn root_rs(keys: &[u16], dir: &Path, g: &mut Generated) -> String {
    let mut s = g.declare(
        dir,
        "// Generated by `hoist build`. Do not edit.\n\
         use hoist_snes::rec::{Ctx, Routine, STOP, WAIT};\n\n",
        keys.iter()
            .map(|k| format!("b{k:03x}"))
            .chain(["ram".into()]),
    );
    let _ = writeln!(
        s,
        "pub fn run(cx: &mut Ctx, r: &mut [u32; 16], pc: u32) -> u32 {{\n    \
         // Code in RAM shares banks with ROM.\n    \
         if !cx.m.is_rom(pc) {{\n        return ram::run(cx, r, pc);\n    }}\n    \
         // The code for the CPU's mode (M, X and E) and program bank.\n    \
         match {} << 8 | (pc >> 16 & 0xFF) {{",
        mode_of_regs()
    );
    for k in keys {
        let _ = writeln!(s, "        {k:#x} => b{k:03x}::run(cx, r, pc),");
    }
    s.push_str("        _ => pc,\n    }\n}\n");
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
    // ROM in banks $80 and up runs at the speed the game sets.
    let fast = |k: u16| k & 0x80 != 0;
    let mut by_bank: BTreeMap<u16, Vec<Inst>> = BTreeMap::new();
    for loc in map.insts.keys() {
        if loc.space == RAM_SPACE {
            continue;
        }
        let k = key(loc.space, loc.addr >> 16);
        let mut inst = discovery::lift_rom(&cart, *loc);
        if !fast(k) {
            inst.cycles += inst.len * 8;
        }
        by_bank.entry(k).or_default().push(inst);
    }
    let mut g = Generated::default();
    let keys = regions::write_program(
        &dir,
        by_bank,
        |k| format!("b{k:03x}.rs"),
        |k| Code {
            fast: fast(k),
            ram: false,
        },
        &mut g,
    )
    .map_err(io)?;
    let ram: Vec<(RamRoutine, Vec<Inst>)> = ram.iter().map(|r| (r.clone(), lift_ram(r))).collect();
    let in_ram = Code {
        fast: false,
        ram: true,
    };
    regions::write_ram(&dir, &in_ram, &ram, &mut g).map_err(io)?;
    std::fs::write(dir.join("root.rs"), root_rs(&keys, &dir, &mut g)).map_err(io)?;
    Ok(g)
}
