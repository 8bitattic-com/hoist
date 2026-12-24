//! Game Boy Advance code generation: every instruction discovery found, as
//! Rust.
//!
//! Output is a directory of Rust files (see [`hoist_codegen::regions`]):
//!
//! - `root.rs`: `run`, the [`Program`](hoist_gba::rec::Program) the
//!   dispatcher ([`hoist_gba::rec`]) calls, and the table of RAM code
//!   variants it checks RAM against.
//! - `bXX.rs`: the BIOS's code, and `cXXXX.rs`: the cartridge's, 1 KiB each,
//!   numbered from its start. The Rust compiler's time per line grows with
//!   the size of a file, so there are many small ones.
//! - `vN.rs`, one per variant: a page of RAM code, as one or more snapshots
//!   had it. Snapshots whose code agrees share a variant.
//!
//! The clock counts in the bus functions the IR calls, so instructions add
//! nothing themselves. What is compiled are blocks of them ([`blocks`]). One
//! that can let an interrupt in returns to the dispatcher.

use crate::blocks;
use crate::discovery::{self, GbaPlatform, ram_offset};
use hoist_codegen::regions::{self, Generated, Space};
use hoist_codegen::{Target, Val};
use hoist_core::pages::PAGE;
use hoist_discovery::play::{RamImage, RamRoutine};
use hoist_discovery::{CodeMap, Loc, Platform};
use hoist_gba::machine::BIOS_SIZE;
use hoist_gba::rec::{BLOCK, KNOWN_WORDS, SLOTS, known_at};
use hoist_ir::{Exit, Inst, RegInfo, Size};
use hoist_isa_arm7tdmi as isa;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

struct Bus {
    /// Instructions here take a cycle to fetch: the BIOS and the smaller RAM.
    near: bool,
}

impl Target for Bus {
    fn load(&self, addr: &Val, size: Size) -> String {
        match size {
            Size::Byte => format!("cx.cx_load8({addr})"),
            Size::Half => format!("cx.cx_load16({addr})"),
            Size::Word => format!("cx.cx_load32({addr})"),
            Size::Dword => unreachable!("the ARM7TDMI has no 64-bit accesses"),
        }
    }
    fn store(&self, addr: &Val, value: &Val, size: Size) -> String {
        match size {
            Size::Byte => format!("cx.cx_store8({addr}, {value})"),
            Size::Half => format!("cx.cx_store16({addr}, {value})"),
            Size::Word => format!("cx.cx_store32({addr}, {value})"),
            Size::Dword => unreachable!("the ARM7TDMI has no 64-bit accesses"),
        }
    }
    fn call(&self, func: u16, args: &[Val]) -> String {
        match (func, args) {
            (isa::LOAD_NEXT, [addr]) => format!("cx.cx_load_next({addr})"),
            (blocks::LOAD_BYTE, [addr]) => format!("cx.cx_ldrb({addr})"),
            (blocks::LOAD_HALF, [addr]) => format!("cx.cx_ldrh({addr})"),
            (blocks::LOAD_WORD, [addr]) => format!("cx.cx_ldr({addr})"),
            (blocks::ROTATE, [v, n]) => format!("{v}.rotate_right({n})"),
            _ => unreachable!("no bus function {func} of {} values", args.len()),
        }
    }
    fn effect(&self, func: u16, args: &[Val]) -> Option<String> {
        Some(match (func, args) {
            (isa::FETCH, [pc]) if self.near => format!("cx.cx_fetch_near({pc})"),
            (isa::FETCH, [pc]) => format!("cx.cx_fetch({pc})"),
            (isa::REFILL, [pc]) => format!("cx.refill({pc})"),
            (isa::IDLE, [n]) => format!("cx.cx_idle({n})"),
            (isa::STORE_NEXT, [addr, v]) => format!("cx.cx_store_next({addr}, {v})"),
            (blocks::RUN | blocks::RUN_ON, [Val::Const(at), Val::Const(n)]) => {
                let run = match (func, self.near) {
                    (blocks::RUN, true) => "cx_run_near",
                    (blocks::RUN, false) => "cx_run",
                    (_, true) => "cx_run_on_near",
                    (_, false) => "cx_run_on",
                };
                // Fetches are two instructions ahead.
                let pc = at - if at & isa::THUMB != 0 { 4 } else { 8 };
                format!("if !cx.{run}({at:#x}, {n}) {{ break 'run {pc:#x}; }}")
            }
            _ => return None,
        })
    }
}

struct Code;

impl Space for Code {
    type Target = Bus;

    fn target(&self, inst: &Inst) -> Bus {
        Bus {
            near: matches!(inst.addr >> 24, 0 | 3),
        }
    }
    fn registers(&self) -> &'static [RegInfo] {
        isa::REGISTERS
    }
    fn reg_slots(&self) -> usize {
        SLOTS
    }
    fn cycles(&self) -> &'static str {
        "cx.clock"
    }
    fn cycles_first(&self) -> bool {
        true
    }
    fn pc_mask(&self) -> u32 {
        u32::MAX
    }
    fn stop(&self, inst: &Inst, _next: u32) -> String {
        unreachable!("nothing stops the CPU: {}", inst.asm)
    }
    fn leave(&self, inst: &Inst) -> Option<String> {
        blocks::sets(&inst.ops, isa::I)
            .then(|| "                cx.budget = 0;\n                break 'run pc;\n".to_string())
    }
    fn may_fall(&self, inst: &Inst) -> bool {
        !blocks::sets(&inst.ops, isa::I)
    }
}

/// One page's code as one or more snapshots had it.
struct Variant {
    /// The page's address, as the CPU runs it.
    page: u32,
    /// The snapshot first seen with it.
    image: usize,
    /// Its code's halfwords, by index in the page.
    halves: BTreeMap<u32, u16>,
    insts: BTreeMap<u32, Inst>,
}

/// The halfword at `index` in `page` (one past the end is the next page's).
fn image_half(image: &RamImage, page: u32, index: u32) -> u16 {
    let at = ram_offset(page + index * 2);
    u16::from_le_bytes([image.bytes[at], image.bytes[at + 1]])
}

/// A snapshot's code on a page: which snapshot, its halfwords by index in
/// the page, and its instructions.
type Seen = (usize, BTreeMap<u32, u16>, Vec<Inst>);

/// Group the RAM code into variants.
fn variants(bios: &[u8], rom: &[u8], images: &[RamImage], map: &CodeMap) -> Vec<Variant> {
    // Per page: each snapshot's instructions there, with their halfwords.
    let mut pages: BTreeMap<u32, Vec<Seen>> = BTreeMap::new();
    for (k, addrs) in discovery::by_image(map) {
        let image = &images[k as usize];
        let p = GbaPlatform::new(bios, rom, Some((image, k + 1)));
        let mut per: BTreeMap<u32, (BTreeMap<u32, u16>, Vec<Inst>)> = BTreeMap::new();
        for addr in addrs {
            let Some(inst) = p.lift(Loc { space: k + 1, addr }) else {
                continue;
            };
            if inst.exit == Exit::Illegal {
                continue;
            }
            let page = addr & !(PAGE - 1);
            let e = per.entry(page).or_default();
            let first = ((addr & !isa::THUMB) - page) / 2;
            for i in first..first + inst.len / 2 {
                e.0.insert(i, image_half(image, page, i));
            }
            e.1.push(inst);
        }
        for (page, (halves, insts)) in per {
            pages
                .entry(page)
                .or_default()
                .push((k as usize, halves, insts));
        }
    }
    let mut out: Vec<Variant> = Vec::new();
    for (page, seen) in pages {
        let first = out.len();
        for (k, halves, insts) in seen {
            let fits = |v: &Variant| {
                v.halves
                    .iter()
                    .all(|(&i, &h)| image_half(&images[k], page, i) == h)
                    && halves
                        .iter()
                        .all(|(&i, &h)| image_half(&images[v.image], page, i) == h)
            };
            match out[first..].iter_mut().find(|v| fits(v)) {
                Some(v) => {
                    v.halves.extend(halves);
                    for i in insts {
                        v.insts.entry(i.addr).or_insert(i);
                    }
                }
                None => out.push(Variant {
                    page,
                    image: k,
                    halves,
                    insts: insts.into_iter().map(|i| (i.addr, i)).collect(),
                }),
            }
        }
        // Code found in more versions than that rewrites itself: the rest
        // of them run on the interpreter.
        let mut versions: BTreeMap<u32, usize> = BTreeMap::new();
        for v in &mut out[first..] {
            v.insts.retain(|addr, _| {
                let n = versions.entry(*addr).or_default();
                *n += 1;
                *n <= RamRoutine::VERSIONS
            });
        }
        let kept = out.split_off(first);
        out.extend(kept.into_iter().filter(|v| !v.insts.is_empty()));
    }
    out
}

/// The spaces [`regions::write_program`] is given: the blocks of the
/// cartridge's 32 MiB from 0, then the BIOS's, then the variants.
const BIOS: u16 = 0x8000;
const VARIANT: u16 = BIOS + (BIOS_SIZE as u16 >> BLOCK);

/// The space of an address in the BIOS or on the cartridge.
fn block(addr: u32) -> u16 {
    match addr >> 24 {
        0 => BIOS + (addr >> BLOCK) as u16,
        _ => ((addr & 0x01FF_FFFF) >> BLOCK) as u16,
    }
}

/// The name of a space's module.
fn module(space: u16) -> String {
    match space {
        s if s >= VARIANT => format!("v{}", s - VARIANT),
        s if s >= BIOS => format!("b{:02x}", s - BIOS),
        s => format!("c{s:04x}"),
    }
}

/// Where jumps worked out from the program counter may lead, in RAM: into the
/// code after them, as when a loop is written out many times and entered in
/// the middle. (On the cartridge, play finds such places.)
fn computed(insts: &BTreeMap<u32, Inst>) -> Vec<u32> {
    let mut out = Vec::new();
    for (&at, inst) in insts {
        let jumps = inst.exit != Exit::Next && blocks::target(inst).is_none();
        if jumps && inst.asm.starts_with("add") {
            out.extend(insts.range(at + 1..at + 0x400).map(|(&a, _)| a));
        }
    }
    out
}

/// Every instruction in the BIOS and on the cartridge that is compiled: per
/// block and state, a bit per halfword.
type Known = BTreeMap<u32, [u64; KNOWN_WORDS]>;

fn known(spaces: &BTreeMap<u16, Vec<Inst>>) -> Known {
    let mut out = Known::new();
    for inst in spaces.range(..VARIANT).flat_map(|(_, insts)| insts) {
        let (key, bit) = known_at(inst.addr);
        out.entry(key).or_default()[bit / 64] |= 1 << (bit % 64);
    }
    out
}

fn root_rs(dir: &Path, blocks: &[u16], known: &Known, variants: &[Variant]) -> String {
    let mut s = String::from(
        "// Generated by `hoist build`. Do not edit.\n\
         use hoist_gba::rec::{Ctx, Known, Program, Variant, SLOTS};\n\n",
    );
    let all = (0..variants.len()).map(|i| VARIANT + i as u16);
    for m in blocks.iter().copied().chain(all).map(module) {
        let path = regions::source_path(dir, &format!("{m}.rs"));
        let _ = writeln!(s, "#[path = \"{path}\"]\nmod {m};");
    }
    s.push_str("\n/// The compiled instructions of the BIOS and the cartridge.\n");
    let _ = writeln!(s, "pub static KNOWN: [Known; {}] = [", known.len());
    for (key, bits) in known {
        let _ = writeln!(s, "    ({key:#x}, {bits:?}),");
    }
    s.push_str("];\n\n/// RAM code: each variant's page, and what it was compiled from.\n");
    let _ = writeln!(s, "pub static VARIANTS: [Variant; {}] = [", variants.len());
    for v in variants {
        let halves: Vec<String> = v
            .halves
            .iter()
            .filter(|(i, _)| **i < PAGE / 2)
            .map(|(i, h)| format!("({i}, {h:#x})"))
            .collect();
        let starts: Vec<String> = v
            .insts
            .keys()
            .map(|a| (a & (PAGE - 1)).to_string())
            .collect();
        let _ = writeln!(
            s,
            "    Variant {{ page: {:#x}, halves: &[{}], next: {:?}, starts: &[{}] }},",
            v.page,
            halves.join(", "),
            v.halves.get(&(PAGE / 2)),
            starts.join(", ")
        );
    }
    s.push_str("];\n\nfn dispatch(cx: &mut Ctx, r: &mut [u32; SLOTS], pc: u32) -> u32 {\n");
    let _ = writeln!(s, "    match pc >> {BLOCK} {{");
    for &b in blocks {
        let at = match b {
            b if b >= BIOS => (b - BIOS) as u32,
            b => (0x0800_0000 >> BLOCK) + b as u32,
        };
        let _ = writeln!(s, "        {at:#x} => {}::run(cx, r, pc),", module(b));
    }
    let _ = writeln!(
        s,
        "        {:#x}..={:#x} => ram(cx, r, pc),\n        _ => pc,\n    }}\n}}\n",
        0x0200_0000 >> BLOCK,
        0x03FF_FFFF >> BLOCK
    );
    // RAM repeats, but code is compiled for the address it ran at.
    s.push_str(
        "fn ram(cx: &mut Ctx, r: &mut [u32; SLOTS], pc: u32) -> u32 {\n    match pc >> 8 {\n",
    );
    let mut by_page: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
    for (i, v) in variants.iter().enumerate() {
        by_page.entry(v.page).or_default().push(i);
    }
    for (page, ids) in by_page {
        let list: Vec<String> = ids.iter().map(|i| i.to_string()).collect();
        let _ = writeln!(
            s,
            "        {:#x} => match cx.cx_variant(pc, &[{}]) {{",
            page / PAGE,
            list.join(", ")
        );
        for i in &ids {
            let _ = writeln!(s, "            Some({i}) => v{i}::run(cx, r, pc),");
        }
        s.push_str("            _ => pc,\n        },\n");
    }
    s.push_str(
        "        _ => pc,\n    }\n}\n\n\
         /// The compiled program.\n\
         #[allow(non_upper_case_globals)]\n\
         pub const run: Program = Program { run: dispatch, known: &KNOWN, variants: &VARIANTS };\n",
    );
    s
}

/// Write the program for `map` into `dir`.
pub fn generate(
    bios: &[u8],
    rom: &[u8],
    images: &[RamImage],
    map: &CodeMap,
    dir: &Path,
) -> Result<Generated, String> {
    let io = |e: std::io::Error| format!("{}: {e}", dir.display());
    std::fs::create_dir_all(dir).map_err(io)?;
    let dir = std::fs::canonicalize(dir).map_err(io)?;
    let p = GbaPlatform::new(bios, rom, None);
    let mut spaces: BTreeMap<u16, Vec<Inst>> = BTreeMap::new();
    for &loc in map.insts.keys().filter(|l| l.space == 0) {
        if let Some(inst) = p.lift(loc).filter(|i| i.exit != Exit::Illegal) {
            spaces.entry(block(loc.addr)).or_default().push(inst);
        }
    }
    let blocks: Vec<u16> = spaces.keys().copied().collect();
    let variants = variants(bios, rom, images, map);
    if variants.len() > (u16::MAX - VARIANT) as usize {
        return Err(format!(
            "{} pages of RAM code: too many to compile",
            variants.len()
        ));
    }
    for (i, v) in variants.iter().enumerate() {
        spaces.insert(VARIANT + i as u16, v.insts.values().cloned().collect());
    }
    let mut entries: BTreeSet<u32> = map
        .functions
        .iter()
        .filter(|l| l.space == 0)
        .map(|l| l.addr)
        .collect();
    entries.extend(spaces.values().flatten().filter_map(blocks::target));
    entries.extend(variants.iter().flat_map(|v| computed(&v.insts)));
    let known = known(&spaces);
    let instructions = spaces.values().map(Vec::len).sum();
    for insts in spaces.values_mut() {
        *insts = blocks::merge(insts, &entries);
    }
    let mut g = Generated::default();
    regions::write_program(
        &dir,
        spaces,
        |k| format!("{}.rs", module(k)),
        |_| Code,
        &mut g,
    )
    .map_err(io)?;
    g.instructions = instructions;
    let root = root_rs(&dir, &blocks, &known, &variants);
    std::fs::write(dir.join("root.rs"), root).map_err(io)?;
    Ok(g)
}
