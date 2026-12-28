//! PlayStation code generation: every instruction discovery found, as Rust.
//!
//! Output is a directory of Rust files (see [`hoist_codegen::regions`]):
//!
//! - `root.rs`: `run`, the [`Program`](hoist_ps1::rec::Program) the
//!   dispatcher ([`hoist_ps1::rec`]) calls, and the table of RAM code
//!   variants it checks RAM against.
//! - `bios.rs`: the BIOS's code, as it is in ROM.
//! - `vN.rs`, one per variant: a 4 KiB page of RAM code, as one or more
//!   snapshots had it. Snapshots whose code agrees share a variant; a page
//!   that held different code at different times (overlays) has several.
//!
//! An instruction that changes the status or cause register (which decide
//! whether an interrupt is taken) returns to the dispatcher.

use crate::discovery::{self, Ps1Platform};
use hoist_codegen::regions::{self, Generated, Space};
use hoist_codegen::{Target, Val};
use hoist_discovery::play::{self, RamImage};
use hoist_discovery::{CodeMap, Loc, Platform};
use hoist_ir::{Inst, Op, Reg, RegInfo, Size};
use hoist_isa_r3000 as isa;
use hoist_ps1::machine::PAGE;
use hoist_ps1::rec::SLOTS;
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
            Size::Dword => unreachable!("the R3000 has no 64-bit accesses"),
        }
    }
    fn store(&self, addr: &Val, value: &Val, size: Size) -> String {
        match size {
            Size::Byte => format!("cx.store8({addr}, {value})"),
            Size::Half => format!("cx.store16({addr}, {value})"),
            Size::Word => format!("cx.store32({addr}, {value})"),
            Size::Dword => unreachable!("the R3000 has no 64-bit accesses"),
        }
    }
    fn call(&self, func: u16, args: &[Val]) -> String {
        let arg = |i: usize| args.get(i).map_or("0u32".to_string(), |v| v.to_string());
        format!("cx.gte({func}, {}, {})", arg(0), arg(1))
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

fn changes_mode(inst: &Inst) -> bool {
    sets(&inst.ops, &[isa::SR, isa::CAUSE])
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
        format!("{:#x}", inst.addr | hoist_ps1::rec::ILLEGAL)
    }
    fn leave(&self, inst: &Inst) -> Option<String> {
        changes_mode(inst)
            .then(|| "                cx.budget = 0;\n                break 'run pc;\n".to_string())
    }
    fn may_fall(&self, inst: &Inst) -> bool {
        !changes_mode(inst)
    }
}

/// One page's code as one or more snapshots had it.
struct Variant {
    /// The page's address, as the CPU runs it.
    page: u32,
    /// The snapshot first seen with it.
    image: usize,
    words: BTreeMap<u16, u32>,
    insts: BTreeMap<u32, Inst>,
}

/// The word at `index` in `page` (1024 is the next page's first word).
fn image_word(image: &RamImage, page: u32, index: u16) -> u32 {
    let a = (((page & 0x1F_FFFF) + index as u32 * 4) & 0x1F_FFFC) as usize;
    u32::from_le_bytes(image.bytes[a..a + 4].try_into().unwrap_or_default())
}

/// A snapshot's code on a page: which snapshot, its words by index in the
/// page, and its instructions.
type Seen = (usize, BTreeMap<u16, u32>, Vec<Inst>);

/// Group the RAM code into variants.
fn variants(bios: &[u8], images: &[RamImage], map: &CodeMap) -> Vec<Variant> {
    let map = &play::settled(
        map,
        |l| (l.space != 0).then_some(l.addr & !(PAGE - 1)),
        |l| image_word(&images[l.space as usize - 1], l.addr, 0),
    );
    // Per page: each snapshot's instructions there, with their words.
    let mut pages: BTreeMap<u32, Vec<Seen>> = BTreeMap::new();
    for (k, addrs) in discovery::by_image(map) {
        let image = &images[k as usize];
        let p = Ps1Platform {
            bios,
            ram: &image.bytes,
            space: k + 1,
            ran: &image.ran,
        };
        let mut per: BTreeMap<u32, (BTreeMap<u16, u32>, Vec<Inst>)> = BTreeMap::new();
        for addr in addrs {
            let Some(inst) = p.lift(Loc { space: k + 1, addr }) else {
                continue;
            };
            let page = addr & !(PAGE - 1);
            let e = per.entry(page).or_default();
            // A branch in the page's last word has its delay slot on the
            // next page: that word is the page's word 1024, checked with
            // the rest.
            for o in (0..inst.len).step_by(4) {
                let index = ((addr + o - page) / 4) as u16;
                e.0.insert(index, image_word(image, page, index));
            }
            e.1.push(inst);
        }
        for (page, (words, insts)) in per {
            pages
                .entry(page)
                .or_default()
                .push((k as usize, words, insts));
        }
    }
    let mut out: Vec<Variant> = Vec::new();
    for (page, cands) in pages {
        let first = out.len();
        for (k, words, insts) in cands {
            let fits = |v: &Variant| {
                v.words
                    .iter()
                    .all(|(&i, &w)| image_word(&images[k], page, i) == w)
                    && words
                        .iter()
                        .all(|(&i, &w)| image_word(&images[v.image], page, i) == w)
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
                }),
            }
        }
    }
    out
}

fn root_rs(dir: &Path, has_bios: bool, variants: &[Variant], g: &mut Generated) -> String {
    let bios = has_bios.then(|| "bios".to_string());
    let mut s = g.declare(
        dir,
        "// Generated by `hoist build`. Do not edit.\n\
         use hoist_ps1::rec::{Ctx, Program, Variant, SLOTS};\n\n",
        bios.into_iter()
            .chain((0..variants.len()).map(|i| format!("v{i}"))),
    );
    s.push_str("/// RAM code: each variant's page, and the words it was compiled from.\n");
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
    s.push_str("];\n\nfn dispatch(cx: &mut Ctx, r: &mut [u32; SLOTS], pc: u32) -> u32 {\n    match pc >> 12 {\n");
    if has_bios {
        s.push_str("        0x1FC00..=0x1FC7F | 0x9FC00..=0x9FC7F | 0xBFC00..=0xBFC7F => bios::run(cx, r, pc),\n");
    }
    let mut by_page: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
    for (i, v) in variants.iter().enumerate() {
        by_page.entry(v.page).or_default().push(i);
    }
    for (page, ids) in by_page {
        let list: Vec<String> = ids.iter().map(|i| i.to_string()).collect();
        let _ = writeln!(
            s,
            "        {:#x} => match cx.variant(pc, &[{}]) {{",
            page >> 12,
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
         pub const run: Program = Program { run: dispatch, variants: &VARIANTS };\n",
    );
    s
}

/// Write the program for `map` into `dir`.
pub fn generate(
    bios: &[u8],
    images: &[RamImage],
    map: &CodeMap,
    dir: &Path,
) -> Result<Generated, String> {
    let io = |e: std::io::Error| format!("{}: {e}", dir.display());
    std::fs::create_dir_all(dir).map_err(io)?;
    let dir = std::fs::canonicalize(dir).map_err(io)?;
    let empty = Vec::new();
    let rom = Ps1Platform {
        bios,
        ram: &empty,
        space: u16::MAX,
        ran: &[],
    };
    let bios_code: Vec<Inst> = map
        .insts
        .keys()
        .filter(|l| l.space == 0)
        .filter_map(|&l| rom.lift(l))
        .collect();
    let variants = variants(bios, images, map);
    if variants.len() >= u16::MAX as usize - 1 {
        return Err(format!(
            "{} pages of RAM code: too many to compile",
            variants.len()
        ));
    }
    // Space 0 is the BIOS; variant i is space i + 1.
    let mut spaces: BTreeMap<u16, Vec<Inst>> = BTreeMap::new();
    let has_bios = !bios_code.is_empty();
    if has_bios {
        spaces.insert(0, bios_code);
    }
    let mut seen = BTreeSet::new();
    for (i, v) in variants.iter().enumerate() {
        seen.insert(v.page);
        spaces.insert(i as u16 + 1, v.insts.values().cloned().collect());
    }
    let mut g = Generated::default();
    regions::write_program(
        &dir,
        spaces,
        |k| {
            if k == 0 {
                "bios.rs".into()
            } else {
                format!("v{}.rs", k - 1)
            }
        },
        |_| Code,
        &mut g,
    )
    .map_err(io)?;
    g.banks = seen.len();
    std::fs::write(
        dir.join("root.rs"),
        root_rs(&dir, has_bios, &variants, &mut g),
    )
    .map_err(io)?;
    Ok(g)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_that_rewrites_itself_is_one_page() {
        let base = 0x8001_0000u32;
        let images: Vec<RamImage> = (0..40u32)
            .map(|k| {
                let mut bytes = vec![0; 0x20_0000];
                // A counter in the second of 16 `addiu`s, then `jr ra`.
                let words = (0..16).map(|i| 0x2442_0001 + if i == 1 { k } else { 0 });
                for (i, w) in words.chain([0x03E0_0008, 0]).enumerate() {
                    bytes[0x1_0000 + i * 4..][..4].copy_from_slice(&w.to_le_bytes());
                }
                RamImage {
                    base: 0,
                    bytes,
                    ran: vec![base, base + 4, base + 8],
                }
            })
            .collect();
        let map = discovery::discover(&[], &images, &[]);
        let found = variants(&[], &images, &map);
        assert_eq!(found.len(), 1);
        let insts: Vec<u32> = found[0].insts.keys().map(|a| (a - base) / 4).collect();
        assert!(insts.starts_with(&[0, 2, 3]), "{insts:?}");
        assert!(insts.contains(&16), "{insts:?}");
    }
}
