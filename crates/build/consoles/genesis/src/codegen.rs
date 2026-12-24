//! Mega Drive code generation: every instruction discovery found, as Rust.
//!
//! Output is a directory of Rust files (see [`hoist_codegen::regions`]):
//!
//! - `root.rs`: `run`, the entry the dispatcher ([`hoist_genesis::rec`])
//!   calls. `run` picks the file by the bank of the ROM at the program
//!   counter, and its upper bits.
//! - `bKKKK.rs`, one per 8 KiB of the CPU's addresses and bank there.
//! - `ram.rs`: code that runs from RAM, from the pages modules kept of it.
//!
//! An instruction that sets the status register's upper byte returns to the
//! dispatcher, as it decides which interrupts are taken. A word access to an
//! odd address, which fails, is left to the interpreter.

use crate::discovery;
use hoist_codegen::regions::{self, Generated, Space};
use hoist_codegen::{Target, Val, reg_name};
use hoist_discovery::play::RamRoutine;
use hoist_discovery::{CodeMap, RAM_SPACE};
use hoist_genesis::cart::Cartridge;
use hoist_genesis::cpu::{self, CYCLE};
use hoist_ir::{Exit, Inst, Op, Reg, RegInfo, Size};
use hoist_isa_68000 as isa;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

struct Code;

/// Bits of an address within one file. Files are small because rustc looks at
/// all of a file again for some of its lines.
const FILE_BITS: u32 = 13;

/// How an instruction reaches memory: it is left, undone, where that fails.
struct Bus {
    addr: u32,
    cycles: u32,
}

impl Bus {
    /// `access` of the address `a`, which has to be even.
    fn even(&self, addr: &Val, access: impl Fn(&str) -> String) -> String {
        match addr.konst() {
            Some(a) if a & 1 == 0 => access(&addr.to_string()),
            _ => format!(
                "{{ let a: u32 = {addr}; if a & 1 != 0 {{ {} }} {} }}",
                self.undo(),
                access("a")
            ),
        }
    }

    /// Hand the instruction to the interpreter, as if it had not run.
    fn undo(&self) -> String {
        format!(
            "cx.m.clock -= {}; break 'run {:#x} | INTERPRET;",
            self.cycles, self.addr
        )
    }
}

impl Target for Bus {
    fn load(&self, addr: &Val, size: Size) -> String {
        match size {
            Size::Byte => format!("cx.read8({addr})"),
            Size::Half => self.even(addr, |a| format!("cx.read16({a})")),
            _ => self.even(addr, |a| format!("cx.read32({a})")),
        }
    }
    fn store(&self, addr: &Val, value: &Val, size: Size) -> String {
        match size {
            Size::Byte => format!("cx.write8({addr}, {value})"),
            Size::Half => self.even(addr, |a| format!("cx.write16({a}, {value})")),
            _ => self.even(addr, |a| format!("cx.write32({a}, {value})")),
        }
    }
    fn call(&self, func: u16, args: &[Val]) -> String {
        let args: Vec<String> = args.iter().map(Val::to_string).collect();
        format!("cpu_function({func}, &[{}])", args.join(", "))
    }
}

/// Whether the ops write `reg`.
fn sets(ops: &[Op], reg: Reg) -> bool {
    ops.iter().any(|op| match op {
        Op::Set { reg: r, .. } => *r == reg,
        Op::If { ops, .. } => sets(ops, reg),
        _ => false,
    })
}

impl Space for Code {
    type Target = Bus;

    fn target(&self, inst: &Inst) -> Bus {
        Bus {
            addr: inst.addr,
            cycles: inst.cycles,
        }
    }
    fn registers(&self) -> &'static [RegInfo] {
        isa::REGISTERS
    }
    fn reg_slots(&self) -> usize {
        isa::COUNT
    }
    fn cycles(&self) -> &'static str {
        "cx.m.clock"
    }
    fn cycles_first(&self) -> bool {
        true
    }
    fn pc_mask(&self) -> u32 {
        isa::ADDRESS
    }
    fn before(&self, inst: &Inst, out: &mut String) {
        // STOP fails outside supervisor mode.
        if inst.exit == Exit::Halt {
            let _ = writeln!(
                out,
                "                if {} & {:#x} == 0 {{ {} }}",
                reg_name(isa::SYS),
                isa::sys::S,
                self.target(inst).undo()
            );
        }
    }
    fn after(&self, inst: &Inst, out: &mut String) {
        // Cycles that depend on data, counted by the ops.
        if sets(&inst.ops, isa::EXTRA) {
            let x = reg_name(isa::EXTRA);
            let _ = writeln!(
                out,
                "                cx.m.clock += {x} as u64 * {CYCLE}; {x} = 0;"
            );
        }
    }
    fn stop(&self, inst: &Inst, next: u32) -> String {
        match inst.exit {
            Exit::Halt => format!("{next:#x} | WAIT"),
            _ => format!("{:#x} | INTERPRET", inst.addr),
        }
    }
    fn leave(&self, inst: &Inst) -> Option<String> {
        sets(&inst.ops, isa::SYS).then(|| "                break 'run pc;\n".to_string())
    }
    fn may_fall(&self, inst: &Inst) -> bool {
        !sets(&inst.ops, isa::SYS)
    }
}

/// Decode a routine in RAM.
pub fn lift_ram(r: &RamRoutine) -> Vec<Inst> {
    r.lift(0, cpu::lift)
}

fn root_rs(keys: &[u16], dir: &Path) -> String {
    let mut s = String::from(
        "// Generated by `hoist build`. Do not edit.\n\
         use hoist_genesis::rec::{Ctx, INTERPRET, Regs, WAIT, cpu_function};\n\n",
    );
    for k in keys {
        let path = regions::source_path(dir, &format!("b{k:04x}.rs"));
        let _ = writeln!(s, "#[path = \"{path}\"]\nmod b{k:04x};");
    }
    let path = regions::source_path(dir, "ram.rs");
    let _ = writeln!(s, "#[path = \"{path}\"]\nmod ram;");
    s.push_str(
        "\npub fn run(cx: &mut Ctx, r: &mut Regs, pc: u32) -> u32 {\n    \
         if cx.in_ram(pc) {\n        return ram::run(cx, r, pc);\n    }\n    \
         let Some(bank) = cx.bank(pc) else { return pc };\n    \
         // The bank of the ROM, and the part of the addresses it runs in.\n",
    );
    let _ = writeln!(
        s,
        "    match bank << {} | pc >> {FILE_BITS} {{",
        22 - FILE_BITS
    );
    for k in keys {
        let _ = writeln!(s, "        {k:#x} => b{k:04x}::run(cx, r, pc),");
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
    let mut by_part: BTreeMap<u16, Vec<Inst>> = BTreeMap::new();
    for loc in map.insts.keys().filter(|l| l.space != RAM_SPACE) {
        let key = loc.space << (22 - FILE_BITS) | (loc.addr >> FILE_BITS) as u16;
        let inst = discovery::lift_rom(&cart, *loc);
        by_part.entry(key).or_default().push(inst);
    }
    let mut g = Generated::default();
    let file = |k| format!("b{k:04x}.rs");
    let keys = regions::write_program(&dir, by_part, file, |_| Code, &mut g).map_err(io)?;
    let ram: Vec<(RamRoutine, Vec<Inst>)> = ram.iter().map(|r| (r.clone(), lift_ram(r))).collect();
    regions::write_ram(&dir, &Code, &ram, &mut g).map_err(io)?;
    std::fs::write(dir.join("root.rs"), root_rs(&keys, &dir)).map_err(io)?;
    Ok(g)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hoist_core::files::CodePage;
    use hoist_genesis::cpu::{LONGEST, PageLog};

    fn page(code: &[u16]) -> CodePage {
        let bytes: Vec<u8> = code.iter().flat_map(|w| w.to_be_bytes()).collect();
        let mut log = PageLog::default();
        let mut at = 0xFF_1000;
        while at < 0xFF_1000 + bytes.len() as u32 {
            let mut peek = |a: u32| *bytes.get((a - 0xFF_1000) as usize).unwrap_or(&0);
            let inst = cpu::lift(at, &mut peek);
            log.note(at, inst.len, peek);
            at += inst.len;
        }
        log.pages()[0].clone()
    }

    /// Two programs loaded to one place in RAM are both compiled, each to
    /// run while its bytes are there.
    #[test]
    fn compiles_what_ran_in_ram() {
        let pages = [
            // moveq #3,d1; dbf d1,*; rts
            page(&[0x7203, 0x51C9, 0xFFFE, 0x4E75]),
            // addi.l #$12345678,d2; rts
            page(&[0x0682, 0x1234, 0x5678, 0x4E75]),
        ];
        let images: Vec<_> = pages.iter().map(hoist_toolchain::page_image).collect();
        let ram = RamRoutine::found(&images, LONGEST, lift_ram);
        let ran: Vec<_> = ram.iter().map(|r| (r.addr, lift_ram(r).len())).collect();
        assert_eq!(ran, [(0xFF_1000, 3), (0xFF_1000, 2)]);

        let mut rom = vec![0; 0x400];
        rom[0x100..0x110].copy_from_slice(b"SEGA MEGA DRIVE ");
        let dir = std::env::temp_dir().join(format!("hoist-genesis-ram-{}", std::process::id()));
        generate(&rom, &CodeMap::default(), &ram, &dir).unwrap();
        let source = std::fs::read_to_string(dir.join("ram.rs")).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(source.contains("0x12345678"), "{source}");
        assert!(source.contains("peek"), "{source}");
    }
}
