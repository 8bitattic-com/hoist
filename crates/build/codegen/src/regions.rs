//! Region functions: how every console's compiled code is laid out.
//!
//! The generator writes a directory of Rust files that `hoist-module`
//! compiles in. Each file holds the code of one space (a ROM bank, or code
//! copied to RAM) as region functions: a run of consecutive instructions
//! compiled as `loop { match pc { ... } }`, of the shape
//! `fn(&mut Ctx, &mut [u32; N], pc) -> pc` ([`Space::reg_slots`]), or
//! `[u64; N]` for a CPU with registers wider than 32 bits. Jumps inside a
//! region stay inside; anything else returns to the console's dispatcher.
//!
//! - Guest registers live in locals while a region runs and are written back
//!   on the way out, so values nothing reads (most flags) are never stored.
//! - Straight-line code falls through from one instruction to the next
//!   instead of going back to the `match`. Each instruction keeps its own
//!   entry point, because the cycle budget can run out anywhere.
//! - Code in RAM is compiled from the bytes a module saw there, and runs
//!   only where RAM holds them, checked on entry and once a store hits them.
//!   Different code at the same place is compiled as a routine each.
//!
//! What differs between CPUs (how cycles are counted, which instructions
//! must return to the dispatcher for interrupts) comes from a [`Space`].

use crate::{Target, emit_ops};
use hoist_discovery::play::RamRoutine;
use hoist_ir::{Exit, Inst, Op, RegInfo};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

/// Instructions per region function. Larger regions keep more loops inside
/// one function; smaller ones compile faster.
const REGION_SIZE: usize = 256;

/// Entry key bit for an instruction's second entry, its [`Space::shadows`] case.
pub const SHADOW_KEY: u32 = 1 << 16;

/// What a generated program holds.
#[derive(Debug, Default)]
pub struct Generated {
    pub instructions: usize,
    pub regions: usize,
    pub banks: usize,
    pub lines: usize,
    /// The files `root.rs` declares ([`Program::declare`]).
    pub files: Vec<Files>,
}

/// Files of a program that are modules in one place of its `root.rs`. The
/// build compiles them as crates of their own, a few files each.
#[derive(Debug)]
pub struct Files {
    /// What comes before them there: the names their code uses.
    pub prelude: String,
    /// Each file's path, and its module's name.
    pub modules: Vec<(PathBuf, String)>,
}

impl Files {
    /// The modules' declarations, with `vis` (such as `pub `) before each.
    pub fn declarations(&self, vis: &str) -> String {
        let mut s = String::new();
        for (path, name) in &self.modules {
            let _ = writeln!(s, "#[path = {path:?}]\n{vis}mod {name};");
        }
        s
    }
}

/// One space's code as the CPU sees it: the console-specific parts of
/// region code.
pub trait Space {
    type Target: Target;

    /// How the instruction's ops reach registers and memory.
    fn target(&self, inst: &Inst) -> Self::Target;
    /// [`Space::target`], for an instruction of a routine in RAM: `routine` is
    /// the name of its `hoist_core::routine::Routine` in the generated code.
    /// The region must return to the dispatcher after a store that hits the
    /// routine, or anything else that may change it. By default it does after
    /// every store.
    fn ram_target(&self, _inst: &Inst, _routine: &str) -> Option<Self::Target> {
        None
    }
    /// The CPU's register file. Regions keep register `n` in the local `rn`.
    fn registers(&self) -> &'static [RegInfo];
    /// Length of the register array regions are passed: 16, unless the
    /// CPU has more registers.
    fn reg_slots(&self) -> usize {
        16
    }
    /// The cycle counter compiled code adds to, such as `cx.cyc`.
    fn cycles(&self) -> &'static str;
    /// What the cycle counter is at when a region must return to the
    /// dispatcher.
    fn budget(&self) -> &'static str {
        "cx.budget"
    }
    /// Whether every instruction is on a multiple of 4 bytes. A region's
    /// `match` then takes `pc` in words, whose jump table is a quarter as
    /// long.
    fn in_words(&self) -> bool {
        false
    }
    /// Whether an instruction's cycles are counted before its ops (true) or after.
    fn cycles_first(&self) -> bool;
    /// The bits of `pc` that are the address: 16, unless the CPU's
    /// addresses are wider.
    fn pc_mask(&self) -> u32 {
        0xFFFF
    }
    /// The address after the instruction, where it carries on if it doesn't
    /// jump: for a CPU whose addresses are wider than its program counter,
    /// not always the next one up.
    fn next(&self, inst: &Inst) -> u32 {
        inst.next_addr() & self.pc_mask()
    }
    /// Code before a run of instructions that follow each other, entered at
    /// any of them: `pc` is the one. It may leave with `break 'run pc`.
    fn enter(&self, _items: &[Inst]) -> Option<String> {
        None
    }
    /// Code before the instruction's ops.
    fn before(&self, _inst: &Inst, _out: &mut String) {}
    /// Code after the instruction's ops.
    fn after(&self, _inst: &Inst, _out: &mut String) {}
    /// Whether code at these two addresses may share a region. Code that
    /// may be another bank at run time must go through the dispatcher.
    fn same_region(&self, _a: u32, _b: u32) -> bool {
        true
    }
    /// What a region returns when the instruction stops the CPU (halt, stop,
    /// an illegal opcode). `next` is the address after it.
    fn stop(&self, inst: &Inst, next: u32) -> String;
    /// Code that ends the instruction's arm and returns to the dispatcher
    /// once `pc` is set, when the dispatcher must look at once (for example
    /// because interrupts were enabled).
    fn leave(&self, _inst: &Inst) -> Option<String> {
        None
    }
    /// Whether the next instruction's code may follow directly (it never
    /// may when [`Space::leave`] or [`Space::after_budget`] add code).
    fn may_fall(&self, _inst: &Inst) -> bool {
        true
    }
    /// Code after the budget check of an instruction ending its arm.
    fn after_budget(&self, _inst: &Inst, _next: u32, _shadows: &BTreeSet<u32>) -> Option<String> {
        None
    }
    /// Addresses that need a second entry ([`SHADOW_KEY`]): the instruction
    /// run in a CPU state the dispatcher passes in, such as right after `EI`.
    fn shadows(&self, _items: &[Inst]) -> BTreeSet<u32> {
        BTreeSet::new()
    }
    /// Code a shadow entry runs before it returns to the dispatcher.
    fn shadow_commit(&self) -> String {
        String::new()
    }
    /// What else must hold for a RAM routine to run, beside RAM holding its
    /// bytes: Rust over the registers `r`, such as that the CPU is in the
    /// mode the routine was decoded for. By default nothing.
    fn ram_entry(&self, _routine: &RamRoutine) -> Option<String> {
        None
    }
    /// Offsets of a RAM routine's bytes checked on entry. By default all of them.
    fn guarded(&self, routine: &RamRoutine, _items: &[Inst]) -> Vec<usize> {
        (0..routine.bytes.len()).collect()
    }
}

/// The element type of the register array: `u64` when any register is
/// wider than 32 bits.
fn reg_array(registers: &[RegInfo]) -> &'static str {
    if registers.iter().any(RegInfo::wide) {
        "u64"
    } else {
        "u32"
    }
}

/// How an instruction's code ends.
#[derive(Clone, Copy, PartialEq)]
enum Tail {
    /// Set `pc` and go back to the region's `match`.
    Dispatch,
    /// Fall through into the next instruction's code, which follows directly.
    Fall,
}

struct Emitter<'a, S: Space> {
    space: &'a S,
    /// The routine's name ([`Space::ram_target`]) when compiling code copied
    /// to RAM.
    ram: Option<&'a str>,
    out: &'a mut String,
}

impl<S: Space> Emitter<'_, S> {
    fn can_fall(&self, inst: &Inst) -> bool {
        matches!(inst.exit, Exit::Next) && self.space.may_fall(inst) && !self.checks_again(inst)
    }

    /// The target of an instruction of a routine in RAM, where its stores
    /// look whether they hit the routine.
    fn ram_target(&self, inst: &Inst) -> Option<S::Target> {
        self.ram
            .and_then(|routine| self.space.ram_target(inst, routine))
    }

    /// Whether the routine must be checked against RAM again after the
    /// instruction, as it may have changed it.
    fn checks_again(&self, inst: &Inst) -> bool {
        self.ram.is_some()
            && hoist_ir::any(&inst.ops, |op| matches!(op, Op::Store { .. }))
            && self.ram_target(inst).is_none()
    }

    /// What a region's `match` looks at.
    fn at(&self) -> &'static str {
        if self.space.in_words() {
            // Not a shift, which would run code for an address between two.
            "pc.rotate_right(2)"
        } else {
            "pc"
        }
    }

    /// What [`Emitter::at`] is for the entry `key`.
    fn key(&self, key: u32) -> u32 {
        if self.space.in_words() {
            key.rotate_right(2)
        } else {
            key
        }
    }

    /// The `match` arm for one instruction.
    fn case(&mut self, inst: &Inst, shadow: bool, shadows: &BTreeSet<u32>) {
        let key = self.key(inst.addr | if shadow { SHADOW_KEY } else { 0 });
        let _ = writeln!(self.out, "            {key:#x} => {{");
        if let (false, Some(code)) = (shadow, self.space.enter(std::slice::from_ref(inst))) {
            self.out.push_str(&code);
        }
        self.body(inst, shadow, shadows, Tail::Dispatch);
        self.out.push_str("            }\n");
    }

    /// One instruction's code (without the arm around it).
    fn body(&mut self, inst: &Inst, shadow: bool, shadows: &BTreeSet<u32>, tail: Tail) {
        let space = self.space;
        let (cyc, budget) = (space.cycles(), space.budget());
        let checks_again = self.checks_again(inst);
        let target = self.ram_target(inst).unwrap_or_else(|| space.target(inst));
        let out = &mut *self.out;
        let _ = writeln!(out, "                // {:04x}: {}", inst.addr, inst.asm);
        if space.cycles_first() {
            let _ = writeln!(out, "                {cyc} += {};", inst.cycles);
        }
        space.before(inst, out);
        let e = emit_ops(inst, &target, space.registers(), "                ");
        out.push_str(&e.code);
        space.after(inst, out);
        if !space.cycles_first() {
            let _ = writeln!(out, "                {cyc} += {};", inst.cycles);
        }
        let mask = space.pc_mask();
        let next = space.next(inst);
        if tail == Tail::Fall {
            let _ = writeln!(
                out,
                "                if {cyc} >= {budget} {{ break 'run {next:#x}; }}"
            );
            return;
        }
        match &inst.exit {
            Exit::Next => {
                let _ = writeln!(out, "                pc = {next:#x};");
            }
            Exit::Jump { target: t, .. } => {
                let _ = writeln!(out, "                pc = {} & {mask:#x};", e.val(*t));
            }
            Exit::Branch {
                cond,
                target: t,
                taken_cycles,
                ..
            } => {
                let _ = writeln!(
                    out,
                    "                if {} != 0 {{ {cyc} += {taken_cycles}; pc = {} & {mask:#x}; }} else {{ pc = {next:#x}; }}",
                    e.val(*cond),
                    e.val(*t)
                );
            }
            Exit::Halt | Exit::Stop | Exit::Illegal => {
                if shadow {
                    out.push_str(&space.shadow_commit());
                }
                let _ = writeln!(
                    out,
                    "                break 'run {};",
                    space.stop(inst, next)
                );
                return;
            }
        }
        if shadow {
            // The state the dispatcher passed in ends here: let it look again.
            out.push_str(&space.shadow_commit());
            out.push_str("                break 'run pc;\n");
            return;
        }
        if let Some(code) = space.leave(inst) {
            out.push_str(&code);
            return;
        }
        if checks_again {
            // The dispatcher checks the routine against its bytes again.
            out.push_str("                break 'run pc;\n");
            return;
        }
        let _ = writeln!(
            out,
            "                if {cyc} >= {budget} {{ break 'run pc; }}"
        );
        if let Some(code) = space.after_budget(inst, next, shadows) {
            out.push_str(&code);
        }
    }

    /// A straight-line run of instructions as one arm. It can be entered at
    /// any of them (the budget can run out anywhere, and the dispatcher comes
    /// back to that exact instruction), then falls through the rest without
    /// going back to the `match`. Each instruction's code follows the end of
    /// a labelled block, so entering at instruction `k` is `break 'bk`.
    fn run(&mut self, run: &[Inst], shadows: &BTreeSet<u32>) {
        let keys: Vec<String> = run
            .iter()
            .map(|i| format!("{:#x}", self.key(i.addr)))
            .collect();
        let _ = writeln!(self.out, "            {} => {{", keys.join(" | "));
        if let Some(code) = self.space.enter(run) {
            self.out.push_str(&code);
        }
        let n = run.len();
        for k in (0..n).rev() {
            let _ = writeln!(self.out, "                'b{k}: {{");
        }
        let _ = writeln!(self.out, "                match {} {{", self.at());
        for (k, inst) in run.iter().enumerate().take(n - 1) {
            let _ = writeln!(
                self.out,
                "                    {:#x} => break 'b{k},",
                self.key(inst.addr)
            );
        }
        let _ = writeln!(
            self.out,
            "                    _ => break 'b{},\n                }}",
            n - 1
        );
        for (k, inst) in run.iter().enumerate() {
            self.out.push_str("                }\n");
            let tail = if k + 1 < n {
                Tail::Fall
            } else {
                Tail::Dispatch
            };
            self.body(inst, false, shadows, tail);
        }
        self.out.push_str("            }\n");
    }

    /// One region function.
    fn region(&mut self, name: &str, items: &[Inst], shadows: &BTreeSet<u32>) {
        let _ = writeln!(
            self.out,
            "#[inline(never)]\nfn {name}(cx: &mut Ctx, r: &mut [{}; {}], mut pc: u32) -> u32 {{",
            reg_array(self.space.registers()),
            self.space.reg_slots()
        );
        let here: BTreeSet<u32> = items
            .iter()
            .map(|i| i.addr)
            .filter(|a| shadows.contains(a))
            .collect();
        let registers = self.space.registers();
        let n = registers.len();
        // In a `u64` array, registers of 32 bits or fewer are `u32` locals.
        let narrow = |i: usize| reg_array(registers) == "u64" && !registers[i].wide();
        for i in 0..n {
            let cast = if narrow(i) { " as u32" } else { "" };
            let _ = writeln!(self.out, "    let mut r{i} = r[{i}]{cast};");
        }
        let _ = writeln!(
            self.out,
            "    let pc = 'run: loop {{\n        match {} {{",
            self.at()
        );
        // Group straight-line code into runs that fall through.
        let mut i = 0;
        while i < items.len() {
            let mut j = i + 1;
            while j < items.len()
                && self.can_fall(&items[j - 1])
                && items[j].addr == items[j - 1].next_addr() & self.space.pc_mask()
                && (self.ram.is_some() || self.space.same_region(items[j - 1].addr, items[j].addr))
            {
                j += 1;
            }
            if j - i == 1 {
                self.case(&items[i], false, &here);
            } else {
                self.run(&items[i..j], &here);
            }
            for item in &items[i..j] {
                if here.contains(&item.addr) {
                    self.case(item, true, &here);
                }
            }
            i = j;
        }
        self.out
            .push_str("            _ => break 'run pc,\n        }\n    };\n");
        for i in 0..n {
            let cast = if narrow(i) { " as u64" } else { "" };
            let _ = writeln!(self.out, "    r[{i}] = r{i}{cast};");
        }
        self.out.push_str("    pc\n}\n\n");
    }
}

/// A file of regions for one space, plus its `run` (address to region).
/// Returns the file and how many regions it holds.
fn emit_space<S: Space>(space: &S, items: &[Inst]) -> (String, usize) {
    let shadows = space.shadows(items);
    let mut out = String::from("use super::*;\n\n");
    let mut ranges = Vec::new();
    let mut chunks: Vec<&[Inst]> = Vec::new();
    for group in items.chunk_by(|a, b| space.same_region(a.addr, b.addr)) {
        chunks.extend(group.chunks(REGION_SIZE));
    }
    let mut e = Emitter {
        space,
        ram: None,
        out: &mut out,
    };
    for (i, chunk) in chunks.iter().enumerate() {
        let name = format!("r{i}");
        e.region(&name, chunk, &shadows);
        ranges.push((chunk[0].addr, chunk.last().expect("chunk").addr, name));
    }
    let _ = writeln!(
        out,
        "pub fn run(cx: &mut Ctx, r: &mut [{}; {}], pc: u32) -> u32 {{\n    match pc & {:#x} {{",
        reg_array(space.registers()),
        space.reg_slots(),
        space.pc_mask()
    );
    for (lo, hi, name) in &ranges {
        let _ = writeln!(out, "        {lo:#x}..={hi:#x} => {name}(cx, r, pc),");
    }
    out.push_str("        _ => pc,\n    }\n}\n");
    (out, ranges.len())
}

/// Addresses inside `routine`, with instructions `items`, where only other
/// `routines` of its space have an instruction, such as code that starts in
/// the middle of one of its own.
fn entered_elsewhere(
    routine: &RamRoutine,
    items: &[Inst],
    routines: &[(&RamRoutine, Vec<Inst>)],
) -> BTreeSet<u32> {
    let inside = routine.addr..routine.addr + routine.bytes.len() as u32;
    let mut others: BTreeSet<u32> = routines
        .iter()
        .filter(|(o, _)| o.space == routine.space)
        .flat_map(|(_, insts)| insts)
        .map(|i| i.addr)
        .filter(|a| inside.contains(a))
        .collect();
    for i in items {
        others.remove(&i.addr);
    }
    others
}

/// The file of RAM routines: one region each, run only where RAM holds the
/// routine's bytes. Routines at the same place (code loaded there at
/// different times) are tried in turn, but for those with no instruction at
/// the address, which would only hand it back. The console's `root.rs` brings
/// in `Routine`, and its `Ctx` has `holds`, which checks one.
fn emit_ram<S: Space>(space: &S, routines: &[(&RamRoutine, Vec<Inst>)]) -> (String, usize) {
    let mut text = String::from(
        "use super::*;

",
    );
    let mut arms = String::new();
    let none = BTreeSet::new();
    for (i, (r, items)) in routines.iter().enumerate() {
        let (name, routine) = (format!("ram{i}"), format!("RAM{i}"));
        let mut checked = vec![0; r.bytes.len()];
        for k in space.guarded(r, items) {
            checked[k] = 0xFF;
        }
        let _ = writeln!(
            text,
            "static {routine}: Routine = Routine {{\n    addr: {:#x},\n    bytes: &{:?},\n    checked: &{checked:?},\n}};\n",
            r.addr, r.bytes
        );
        Emitter {
            space,
            ram: Some(&routine),
            out: &mut text,
        }
        .region(&name, items, &none);
        let mut entry = space
            .ram_entry(r)
            .map_or(String::new(), |c| format!("{c} && "));
        let others = entered_elsewhere(r, items, routines);
        if !others.is_empty() {
            let others: Vec<String> = others.iter().map(|a| format!("{a:#x}")).collect();
            let _ = write!(
                entry,
                "!matches!(pc & {:#x}, {}) && ",
                space.pc_mask(),
                others.join(" | ")
            );
        }
        let _ = writeln!(
            arms,
            "        {:#x}..={:#x} if {entry}cx.holds(&{routine}) => {name}(cx, r, pc),",
            r.addr,
            r.addr as usize + r.bytes.len() - 1
        );
    }
    let _ = write!(
        text,
        "pub fn run(cx: &mut Ctx, r: &mut [{}; {}], pc: u32) -> u32 {{
    match pc & {:#x} {{
{arms}        _ => pc,
    }}
}}
",
        reg_array(space.registers()),
        space.reg_slots(),
        space.pc_mask()
    );
    (text, routines.len())
}

/// A program being written into its folder: its files, then the `root.rs`
/// that ties them together ([`Program::finish`]).
pub struct Program {
    /// As the caller names it, for errors.
    name: String,
    dir: PathBuf,
    pub stats: Generated,
}

impl Program {
    pub fn create(dir: &Path) -> Result<Program, String> {
        let name = dir.display().to_string();
        let dir = std::fs::create_dir_all(dir)
            .and_then(|()| std::fs::canonicalize(dir))
            .map_err(|e| format!("{name}: {e}"))?;
        Ok(Program {
            name,
            dir,
            stats: Generated::default(),
        })
    }

    fn write(&self, file: &str, text: &str) -> Result<(), String> {
        std::fs::write(self.dir.join(file), text).map_err(|e| format!("{}: {e}", self.name))
    }

    /// Write the file of one space, or of the RAM routines.
    fn regions(&mut self, file: &str, (text, regions): (String, usize)) -> Result<(), String> {
        self.stats.regions += regions;
        self.stats.lines += text.lines().count();
        self.write(file, &text)
    }

    /// Write a file per space, `module` its name, with the [`Space`] each is
    /// compiled for. Returns the spaces written.
    pub fn spaces<S: Space>(
        &mut self,
        spaces: BTreeMap<u16, Vec<Inst>>,
        module: impl Fn(u16) -> String,
        space: impl Fn(u16) -> S,
    ) -> Result<Vec<u16>, String> {
        let ids: Vec<u16> = spaces.keys().copied().collect();
        for (id, items) in spaces {
            self.stats.instructions += items.len();
            self.regions(
                &format!("{}.rs", module(id)),
                emit_space(&space(id), &items),
            )?;
        }
        self.stats.banks = ids.len();
        Ok(ids)
    }

    /// Write `ram.rs`: the RAM routines, as `lift` decodes them, compiled for
    /// `space`, and its `run` (address to routine).
    pub fn ram<S: Space>(
        &mut self,
        space: &S,
        routines: &[RamRoutine],
        lift: impl Fn(&RamRoutine) -> Vec<Inst>,
    ) -> Result<(), String> {
        let routines: Vec<_> = routines.iter().map(|r| (r, lift(r))).collect();
        self.stats.instructions += routines.iter().map(|(_, items)| items.len()).sum::<usize>();
        self.regions("ram.rs", emit_ram(space, &routines))
    }

    /// The start of `root.rs`, or of a module in it: `prelude`, then the
    /// modules `names`, each in the file of its name. Those `use` all of the
    /// prelude, which must do as the start of another crate too.
    pub fn declare(&mut self, prelude: &str, names: impl IntoIterator<Item = String>) -> String {
        let files = Files {
            prelude: prelude.to_string(),
            modules: names
                .into_iter()
                .map(|n| (self.dir.join(format!("{n}.rs")), n))
                .collect(),
        };
        let text = format!("{prelude}{}\n", files.declarations(""));
        self.stats.files.push(files);
        text
    }

    /// Write `root.rs`.
    pub fn finish(self, root: &str) -> Result<Generated, String> {
        self.write("root.rs", root)?;
        Ok(self.stats)
    }
}
