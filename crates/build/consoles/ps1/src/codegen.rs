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
use hoist_codegen::ram_code::{self, Seen, Variant};
use hoist_codegen::regions::{self, Generated, Space};
use hoist_codegen::{Target, Val};
use hoist_core::ram_code::PAGE;
use hoist_discovery::play::{self, RamImage};
use hoist_discovery::{CodeMap, Loc, Platform};
use hoist_ir::{Inst, Op, Reg, RegInfo, Size};
use hoist_isa_r3000 as isa;
use hoist_ps1::rec::SLOTS;
use std::collections::{BTreeMap, BTreeSet};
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
        "cx.over"
    }
    fn budget(&self) -> &'static str {
        "0"
    }
    fn in_words(&self) -> bool {
        true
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
            .then(|| "                cx.stop();\n                break 'run pc;\n".to_string())
    }
    fn may_fall(&self, inst: &Inst) -> bool {
        !changes_mode(inst)
    }
}

/// The word at `index` in `page` (1024 is the next page's first word).
fn image_word(image: &RamImage, page: u32, index: u16) -> u32 {
    let a = (((page & 0x1F_FFFF) + index as u32 * 4) & 0x1F_FFFC) as usize;
    u32::from_le_bytes(image.bytes[a..a + 4].try_into().unwrap_or_default())
}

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
        // A branch in a page's last word has its delay slot on the next
        // page: that word is the page's word 1024. Such a branch is a
        // variant of its own, as the snapshot may not have what followed the
        // page, and the rest of it must run whatever does.
        let mut per: BTreeMap<(u32, bool), Seen> = BTreeMap::new();
        for addr in addrs {
            let Some(inst) = p.lift(Loc { space: k + 1, addr }) else {
                continue;
            };
            let page = addr & !(PAGE - 1);
            let crosses = addr - page + inst.len > PAGE;
            let seen = per.entry((page, crosses)).or_insert_with(|| Seen {
                image: k as usize,
                words: BTreeMap::new(),
                insts: Vec::new(),
            });
            for o in (0..inst.len).step_by(4) {
                let index = ((addr + o - page) / 4) as u16;
                seen.words.insert(index, image_word(image, page, index));
            }
            seen.insts.push(inst);
        }
        for ((page, _), seen) in per {
            pages.entry(page).or_default().push(seen);
        }
    }
    ram_code::variants(pages, |k, page, i| Some(image_word(&images[k], page, i)))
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
    let variants: Vec<&Variant> = variants.iter().collect();
    ram_code::list(&mut s, &variants);
    s.push_str("\nfn dispatch(cx: &mut Ctx, r: &mut [u32; SLOTS], pc: u32) -> u32 {\n    match pc >> 12 {\n");
    if has_bios {
        s.push_str("        0x1FC00..=0x1FC7F | 0x9FC00..=0x9FC7F | 0xBFC00..=0xBFC7F => bios::run(cx, r, pc),\n");
    }
    ram_code::pages(&mut s, &variants);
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

    /// A page that ends in a branch, whose delay slot is on a page the build
    /// never saw: only the branch depends on it.
    #[test]
    fn a_page_runs_whatever_follows_it() {
        let base = 0x8001_0000u32;
        let mut bytes = vec![0; 0x20_0000];
        // `addiu`s, then `jr ra` in the page's last word.
        let words = [0x2442_0001u32; 1023].into_iter().chain([0x03E0_0008]);
        for (i, w) in words.enumerate() {
            bytes[0x1_0000 + i * 4..][..4].copy_from_slice(&w.to_le_bytes());
        }
        let images = [RamImage {
            base: 0,
            bytes,
            ran: vec![base],
        }];
        let map = discovery::discover(&[], &images, &[]);
        let found = variants(&[], &images, &map);
        let words: Vec<(u16, u16)> = found
            .iter()
            .map(|v| {
                (
                    *v.words.keys().min().unwrap(),
                    *v.words.keys().max().unwrap(),
                )
            })
            .collect();
        assert_eq!(words, [(0, 1022), (1023, 1024)]);
    }
}
