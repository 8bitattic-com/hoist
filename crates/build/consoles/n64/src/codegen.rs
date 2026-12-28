//! Nintendo 64 code generation: the code found in each page copy as Rust,
//! grouped into variants (a page's code as one or more copies had it),
//! each guarded by the words it was compiled from. Code that moves (see
//! [`crate::moved`]) is compiled into blocks instead, in a module of its
//! own (`moved`), with an index to find them by. The RSP's microcode is
//! compiled the same way as pages, from copies of IMEM, into a module of
//! its own (`rsp`) whose code reaches DMEM and the vector unit.

use crate::discovery::{PagePlatform, is_imem};
use crate::moved::{self, Block};
use hoist_codegen::regions::{self, Generated, Space};
use hoist_codegen::{Target, Val};
use hoist_discovery::play::{self, RamImage};
use hoist_discovery::{CodeMap, Loc, Platform};
use hoist_ir::{Exit, Inst, Op, RegInfo, Size};
use hoist_isa_rsp as rsp;
use hoist_isa_vr4300::{self as isa, Moved};
use hoist_n64::code::mapped;
use hoist_n64::cpu::is_idle_loop;
use hoist_n64::rec::{ILLEGAL, SLOTS};
use hoist_n64::rsp_rec::HALTED;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

struct Bus;

impl Target for Bus {
    fn load(&self, addr: &Val, size: Size) -> String {
        match size {
            Size::Byte => format!("cx.load8({addr})"),
            Size::Half => format!("cx.load16({addr})"),
            Size::Word => format!("cx.load32({addr})"),
            Size::Dword => format!("cx.load64({addr})"),
        }
    }
    fn store(&self, addr: &Val, value: &Val, size: Size) -> String {
        match size {
            Size::Byte => format!("cx.store8({addr}, {value})"),
            Size::Half => format!("cx.store16({addr}, {value})"),
            Size::Word => format!("cx.store32({addr}, {value})"),
            Size::Dword => format!("cx.store64({addr}, {value})"),
        }
    }
    fn call(&self, func: u16, args: &[Val]) -> String {
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        format!("cx.call({func}, &[{}])", args.join(", "))
    }
}

/// Whether the ops call a function that can make an interrupt due or
/// change where the CPU goes: writes to coprocessor 0, TLB commands,
/// exceptions and `ERET`.
fn changes_mode(ops: &[Op]) -> bool {
    ops.iter().any(|op| match op {
        Op::Call { func, .. } => matches!(
            *func,
            isa::COP0_WRITE | isa::TLB | isa::EXCEPTION | isa::ERET
        ),
        Op::If { ops, .. } => changes_mode(ops),
        _ => false,
    })
}

/// Whether the ops use the FPU.
fn uses_fpu(ops: &[Op]) -> bool {
    ops.iter().any(|op| match op {
        Op::Call { func, .. } => isa::is_fpu_call(*func),
        Op::If { ops, .. } => uses_fpu(ops),
        _ => false,
    })
}

struct Code;

impl Space for Code {
    type Target = Bus;

    fn target(&self, _inst: &Inst) -> Bus {
        Bus
    }
    fn registers(&self) -> &'static [RegInfo] {
        isa::REGISTERS
    }
    fn reg_slots(&self) -> usize {
        SLOTS
    }
    fn cycles(&self) -> &'static str {
        "cx.m.clock"
    }
    fn cycles_first(&self) -> bool {
        true
    }
    fn pc_mask(&self) -> u32 {
        u32::MAX
    }
    fn stop(&self, inst: &Inst, _next: u32) -> String {
        format!("{:#x}", inst.addr | ILLEGAL)
    }
    fn before(&self, inst: &Inst, out: &mut String) {
        if uses_fpu(&inst.ops) {
            // While the FPU is unusable the interpreter raises the
            // exception: give the instruction back to the dispatcher, as
            // if it hadn't started.
            let _ = writeln!(
                out,
                "                if !cx.m.cop0.fpu_usable() {{ cx.m.clock -= {}; break 'run {:#x}; }}",
                inst.cycles, inst.addr
            );
        }
    }
    fn leave(&self, inst: &Inst) -> Option<String> {
        changes_mode(&inst.ops)
            .then(|| "                cx.budget = 0;\n                break 'run pc;\n".to_string())
    }
    fn may_fall(&self, inst: &Inst) -> bool {
        !changes_mode(&inst.ops)
    }
}

/// The RSP's view: DMEM, and the vector unit, whose computations call
/// the function for theirs directly.
struct RspBus;

impl Target for RspBus {
    fn load(&self, addr: &Val, size: Size) -> String {
        match size {
            Size::Byte => format!("cx.load8({addr})"),
            Size::Half => format!("cx.load16({addr})"),
            Size::Word | Size::Dword => format!("cx.load32({addr})"),
        }
    }
    fn store(&self, addr: &Val, value: &Val, size: Size) -> String {
        match size {
            Size::Byte => format!("cx.store8({addr}, {value})"),
            Size::Half => format!("cx.store16({addr}, {value})"),
            Size::Word | Size::Dword => format!("cx.store32({addr}, {value})"),
        }
    }
    fn call(&self, func: u16, args: &[Val]) -> String {
        match (func, args) {
            (rsp::VU_OP, [w]) if let Some(w) = w.konst() => {
                return format!("{{ cx.vu.op_f::<{}>({w:#x}); 0 }}", w & 63);
            }
            (rsp::VU_LOAD, [w, base]) => return format!("{{ cx.vu_load({w}, {base}); 0 }}"),
            (rsp::VU_STORE, [w, base]) => return format!("{{ cx.vu_store({w}, {base}); 0 }}"),
            (rsp::VU_READ, [w]) => return format!("cx.vu.read({w})"),
            (rsp::VU_WRITE, [w, x]) => return format!("{{ cx.vu.write({w}, {x}); 0 }}"),
            _ => {}
        }
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        format!("cx.call({func}, &[{}])", args.join(", "))
    }
}

/// Whether the ops can halt the RSP or load IMEM: writes to the SP's or
/// DP's registers, and a `BREAK` in a delay slot.
fn can_halt(ops: &[Op]) -> bool {
    ops.iter().any(|op| match op {
        Op::Call { func, .. } => matches!(*func, rsp::COP0_WRITE | rsp::BREAK),
        Op::If { ops, .. } => can_halt(ops),
        _ => false,
    })
}

struct Microcode;

impl Space for Microcode {
    type Target = RspBus;

    fn target(&self, _inst: &Inst) -> RspBus {
        RspBus
    }
    fn registers(&self) -> &'static [RegInfo] {
        rsp::REGISTERS
    }
    fn reg_slots(&self) -> usize {
        rsp::COUNT
    }
    fn cycles(&self) -> &'static str {
        "cx.cycles"
    }
    fn cycles_first(&self) -> bool {
        false
    }
    fn pc_mask(&self) -> u32 {
        0xFFC
    }
    fn stop(&self, _inst: &Inst, next: u32) -> String {
        // Only `BREAK`: illegal instructions are left to the interpreter.
        format!("{:#x}", next | HALTED)
    }
    fn leave(&self, inst: &Inst) -> Option<String> {
        can_halt(&inst.ops).then(|| "                break 'run pc;\n".to_string())
    }
    fn may_fall(&self, inst: &Inst) -> bool {
        !can_halt(&inst.ops)
    }
}

/// One page's code as one or more copies had it.
struct Variant {
    page: u32,
    /// The copy first seen with it.
    image: usize,
    words: BTreeMap<u16, u32>,
    insts: BTreeMap<u32, Inst>,
    /// Whether it is IMEM's, the RSP's.
    rsp: bool,
}

/// The word at `index` in a page copy (1024 is the next page's first word).
fn image_word(image: &RamImage, index: u16) -> Option<u32> {
    let a = index as usize * 4;
    let b = image.bytes.get(a..a + 4)?;
    Some(u32::from_be_bytes(b.try_into().ok()?))
}

/// A copy's code on a page: which copy, its words by index in the page,
/// and its instructions.
type Seen = (usize, BTreeMap<u16, u32>, Vec<Inst>);

/// The code found, less what keeps changing in it.
fn settled(images: &[RamImage], map: &CodeMap) -> CodeMap {
    let image = |space: u16| &images[space as usize - 1];
    let page = |l: Loc| (l.space != 0).then(|| image(l.space).base);
    let word = |l: Loc| PagePlatform::new(image(l.space), l.space).word(l);
    play::settled(map, page, |l| word(l).unwrap_or(0))
}

/// Group the code found that stays where it is (what the TLB maps, and
/// microcode) into variants.
fn variants(images: &[RamImage], map: &CodeMap) -> Vec<Variant> {
    let mut by_space: BTreeMap<u16, Vec<u32>> = BTreeMap::new();
    for l in map
        .insts
        .keys()
        .filter(|l| l.space != 0 && (is_imem(&images[l.space as usize - 1]) || mapped(l.addr)))
    {
        by_space.entry(l.space).or_default().push(l.addr);
    }
    // Per page: each copy's instructions there, with their words.
    let mut pages: BTreeMap<u32, Vec<Seen>> = BTreeMap::new();
    for (space, addrs) in by_space {
        let k = space as usize - 1;
        let image = &images[k];
        let p = PagePlatform::new(image, space);
        let mut words = BTreeMap::new();
        let mut insts = Vec::new();
        for addr in addrs {
            let Some(inst) = p.lift(Loc { space, addr }) else {
                continue;
            };
            for o in (0..inst.len).step_by(4) {
                // IMEM's code is at its offsets, and wraps.
                let index = if p.rsp {
                    ((addr + o) & 0xFFF) / 4
                } else {
                    (addr + o - image.base) / 4
                } as u16;
                if let Some(w) = image_word(image, index) {
                    words.insert(index, w);
                }
            }
            insts.push(inst);
        }
        pages.entry(image.base).or_default().push((k, words, insts));
    }
    let mut out: Vec<Variant> = Vec::new();
    for (page, cands) in pages {
        let first = out.len();
        for (k, words, insts) in cands {
            let fits = |v: &Variant| {
                v.words
                    .iter()
                    .all(|(&i, &w)| image_word(&images[k], i) == Some(w))
                    && words
                        .iter()
                        .all(|(&i, &w)| image_word(&images[v.image], i) == Some(w))
            };
            match out[first..].iter_mut().find(|v| fits(v)) {
                Some(v) => {
                    v.words.extend(words);
                    for i in insts {
                        v.insts.entry(i.addr).or_insert(i);
                    }
                }
                None => out.push(Variant {
                    page,
                    image: k,
                    words,
                    insts: insts.into_iter().map(|i| (i.addr, i)).collect(),
                    rsp: is_imem(&images[k]),
                }),
            }
        }
    }
    out
}

/// The idle loops in a variant.
fn idle_loops(v: &Variant) -> BTreeSet<u32> {
    v.insts
        .keys()
        .filter(|&&a| {
            let i = ((a - v.page) / 4) as u16;
            match (v.words.get(&i), v.words.get(&(i + 1))) {
                (Some(&w), Some(&slot)) => is_idle_loop(a, (w as u64) << 32 | slot as u64),
                _ => false,
            }
        })
        .copied()
        .collect()
}

/// The `static` listing `variants`: each one's page and the words it was
/// compiled from.
fn variant_list(s: &mut String, variants: &[&Variant]) {
    let _ = writeln!(s, "pub static VARIANTS: [Variant; {}] = [", variants.len());
    for v in variants {
        let words: Vec<String> = v
            .words
            .iter()
            .map(|(i, w)| format!("({i}, {w:#x})"))
            .collect();
        let _ = writeln!(
            s,
            "    Variant {{ page: {:#x}, words: &[{}] }},",
            v.page,
            words.join(", ")
        );
    }
    s.push_str("];\n");
}

/// The `match` arms running whichever of the variants `ids` is in memory,
/// each `{prefix}{id}`.
fn variant_arms(s: &mut String, prefix: &str, ids: &[usize], indent: &str) {
    let list: Vec<String> = ids.iter().map(|i| i.to_string()).collect();
    let _ = writeln!(s, "match cx.variant(pc, &[{}]) {{", list.join(", "));
    for i in ids {
        let _ = writeln!(s, "{indent}    Some({i}) => {prefix}{i}::run(cx, r, pc),");
    }
    let _ = writeln!(s, "{indent}    _ => pc,\n{indent}}}");
}

/// The `moved` module: the blocks' code, their words and their index.
fn moved_rs(s: &mut String, dir: &Path, blocks: &[Block], g: &mut Generated) {
    s.push_str(
        "/// Code compiled to run wherever it moves to: each block's words, and \
         an index of them.\n\
         mod moved {\n",
    );
    s.push_str(&g.declare(
        dir,
        "use hoist_n64::moved::Block;\n\
         use hoist_n64::rec::{Ctx, SLOTS};\n\n",
        (0..blocks.len()).map(|i| format!("b{i}")),
    ));
    let _ = writeln!(s, "pub static BLOCKS: [Block; {}] = [", blocks.len());
    for b in blocks {
        let words: Vec<String> = b
            .words
            .iter()
            .map(|(&a, &(w, m))| {
                let (kind, addr) = match m {
                    Moved::Fixed => (0, 0),
                    Moved::Jump => (1, 0),
                    Moved::Hi(x) => (2, x),
                    Moved::Lo(x) => (3, x),
                };
                format!("({}, {w:#x}, {kind}, {addr:#x})", (a - b.base) / 4)
            })
            .collect();
        let _ = writeln!(
            s,
            "    Block {{ base: {:#x}, words: &[{}] }},",
            b.base,
            words.join(", ")
        );
    }
    s.push_str("];\n");
    let mut index: Vec<(u64, u16, u16)> = blocks
        .iter()
        .enumerate()
        .flat_map(|(i, b)| b.index(i as u16))
        .collect();
    index.sort_unstable();
    let _ = writeln!(
        s,
        "pub static INDEX: [(u64, u16, u16); {}] = [",
        index.len()
    );
    for (k, b, at) in index {
        let _ = writeln!(s, "    ({k:#x}, {b}, {at}),");
    }
    s.push_str("];\n\npub fn run(cx: &mut Ctx, r: &mut [u64; SLOTS], block: u16, pc: u32) -> u32 {\n    match block {\n");
    for i in 0..blocks.len() {
        let _ = writeln!(s, "        {i} => b{i}::run(cx, r, pc),");
    }
    s.push_str("        _ => pc,\n    }\n}\n}\n\n");
}

fn root_rs(
    dir: &Path,
    cpu: &[&Variant],
    microcode: &[&Variant],
    blocks: &[Block],
    g: &mut Generated,
) -> String {
    let mut s = g.declare(
        dir,
        "// Generated by `hoist build`. Do not edit.\n\
         use hoist_n64::rec::{Ctx, Program, Variant, SLOTS};\n\
         use hoist_n64::rsp_rec::RspProgram;\n\n",
        (0..cpu.len()).map(|i| format!("v{i}")),
    );
    s.push_str("/// RDRAM code: each variant's page, and the words it was compiled from.\n");
    variant_list(&mut s, cpu);
    s.push_str("\nfn dispatch(cx: &mut Ctx, r: &mut [u64; SLOTS], pc: u32) -> u32 {\n    match pc >> 12 {\n");
    let mut by_page: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
    for (i, v) in cpu.iter().enumerate() {
        by_page.entry(v.page).or_default().push(i);
    }
    for (page, ids) in by_page {
        let _ = write!(s, "        {:#x} => ", page >> 12);
        variant_arms(&mut s, "v", &ids, "        ");
    }
    s.push_str("        _ => pc,\n    }\n}\n\n");
    s.push_str(
        "/// The RSP's microcode: each variant of IMEM, and the words it was compiled from.\n\
         mod rsp {\n",
    );
    s.push_str(&g.declare(
        dir,
        "use hoist_n64::rec::Variant;\n\
         use hoist_n64::rsp_rec::RspCtx as Ctx;\n\n",
        (0..microcode.len()).map(|i| format!("m{i}")),
    ));
    variant_list(&mut s, microcode);
    let _ = write!(
        s,
        "\npub fn dispatch(cx: &mut Ctx, r: &mut [u32; {}], pc: u32) -> u32 {{\n    ",
        rsp::COUNT
    );
    let ids: Vec<usize> = (0..microcode.len()).collect();
    variant_arms(&mut s, "m", &ids, "    ");
    s.push_str("}\n}\n\n");
    moved_rs(&mut s, dir, blocks, g);
    s.push_str(
        "/// The compiled program.\n\
         #[allow(non_upper_case_globals)]\n\
         pub const run: Program = Program {\n    run: dispatch,\n    variants: &VARIANTS,\n    \
         rsp: RspProgram { run: rsp::dispatch, variants: &rsp::VARIANTS },\n    \
         moved: hoist_n64::moved::MovedCode { run: moved::run, blocks: &moved::BLOCKS, index: &moved::INDEX },\n};\n",
    );
    s
}

/// Write the program for `map`, found in `images`, into `dir`.
pub fn generate(images: &[RamImage], map: &CodeMap, dir: &Path) -> Result<Generated, String> {
    let io = |e: std::io::Error| format!("{}: {e}", dir.display());
    std::fs::create_dir_all(dir).map_err(io)?;
    let dir = std::fs::canonicalize(dir).map_err(io)?;
    let map = &settled(images, map);
    let variants = variants(images, map);
    let blocks = moved::blocks(images, map);
    if blocks.len() >= u16::MAX as usize {
        return Err(format!(
            "{} blocks of moved code: too many to compile",
            blocks.len()
        ));
    }
    let (microcode, cpu): (Vec<&Variant>, Vec<&Variant>) = variants.iter().partition(|v| v.rsp);
    if cpu.len() >= u16::MAX as usize - 1 {
        return Err(format!(
            "{} pages of RDRAM code: too many to compile",
            cpu.len()
        ));
    }
    let mut g = Generated::default();
    let mut spaces: BTreeMap<u16, Vec<Inst>> = BTreeMap::new();
    let mut pages = BTreeSet::new();
    for (i, v) in cpu.iter().enumerate() {
        pages.insert(v.page);
        // Idle loops are left to the dispatcher, which skips them to the
        // hardware's next event as the interpreter does.
        let idle = idle_loops(v);
        let insts = v.insts.values().filter(|i| !idle.contains(&i.addr));
        spaces.insert(i as u16, insts.cloned().collect());
    }
    regions::write_program(&dir, spaces, |k| format!("v{k}.rs"), |_| Code, &mut g).map_err(io)?;
    let mut spaces: BTreeMap<u16, Vec<Inst>> = BTreeMap::new();
    for (i, v) in microcode.iter().enumerate() {
        // Illegal instructions stop the RSP as the interpreter leaves it.
        let insts = v
            .insts
            .values()
            .filter(|i| !matches!(i.exit, Exit::Illegal));
        spaces.insert(i as u16, insts.cloned().collect());
    }
    regions::write_program(&dir, spaces, |k| format!("m{k}.rs"), |_| Microcode, &mut g)
        .map_err(io)?;
    let spaces: BTreeMap<u16, Vec<Inst>> = blocks
        .iter()
        .enumerate()
        .map(|(i, b)| (i as u16, b.insts.clone()))
        .collect();
    regions::write_program(&dir, spaces, |k| format!("b{k}.rs"), |_| Code, &mut g).map_err(io)?;
    g.banks = pages.len() + microcode.len() + blocks.len();
    std::fs::write(
        dir.join("root.rs"),
        root_rs(&dir, &cpu, &microcode, &blocks, &mut g),
    )
    .map_err(io)?;
    Ok(g)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_that_rewrites_itself_is_compiled_once() {
        // Code the TLB maps is a page, and other code is a block.
        for base in [0x7F00_1000u32, 0x8001_0000] {
            let images: Vec<RamImage> = (0..40u32)
                .map(|k| {
                    // A counter in the second of 16 `addiu`s, then `jr ra`.
                    let words = (0..16).map(|i| 0x2442_0001 + if i == 1 { k } else { 0 });
                    let words = words.chain([0x03E0_0008]).chain([0; 1007]);
                    RamImage {
                        base,
                        bytes: words.flat_map(u32::to_be_bytes).collect(),
                        ran: vec![base, base + 4, base + 8],
                    }
                })
                .collect();
            let map = crate::discovery::discover(&images, &[]);
            assert_eq!(map.insts.len(), 40 * 17);
            let map = settled(&images, &map);
            assert_eq!(map.insts.len(), 40 * 16);
            let compiled = variants(&images, &map).len() + moved::blocks(&images, &map).len();
            assert_eq!(compiled, 1);
        }
    }
}
