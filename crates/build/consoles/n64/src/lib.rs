//! The Nintendo 64's part of the build: [`hoist_toolchain::Console`]. The
//! runtime modules embed is `hoist-n64`.
//!
//! Images come in three byte orders (`.z64`, `.v64`, `.n64`); the build
//! reads any of them and works on, and embeds, the console's own (`.z64`).
//!
//! Games run their code from RDRAM, where they copy it from the cart, and
//! the RSP's microcode from IMEM. Modules keep the pages of RDRAM, and the
//! copies of IMEM, their interpreter ran; the build finds the code in each
//! ([`discovery`]) and compiles it, guarded by the words it came from
//! ([`codegen`]), to run wherever the game loads it ([`moved`]). A new game
//! has none, so its first module runs on the interpreter.

pub mod codegen;
pub mod discovery;
pub mod moved;

use hoist_core::files::CodePage;
use hoist_discovery::play::{Play, RamImage};
use hoist_discovery::{CodeMap, Loc, RAM_SPACE};
use hoist_ir::{Inst, Isa};
use hoist_isa_vr4300::Vr4300;
use hoist_n64::cart::{Cic, Header, Order, Region, normalize};
use hoist_n64::save::SaveKind;
use hoist_toolchain::{Console, Generated, HeaderField, Inspection, Loaded, Plan};
use std::path::Path;

/// Where the game in `rom` starts, or why the console can't start it.
fn start(rom: &[u8]) -> Result<u32, String> {
    let header = Header::parse(rom).ok_or("not an N64 ROM image")?;
    header.start(Cic::detect(rom).unwrap_or(Cic::X102))
}

/// Nintendo 64.
pub struct N64Console;

impl Console for N64Console {
    fn id(&self) -> &'static str {
        "n64"
    }

    fn name(&self) -> &'static str {
        "Nintendo 64"
    }

    fn detect(&self, rom: &[u8]) -> bool {
        Order::of(rom).is_some()
    }

    fn inspect(&self, rom: &[u8]) -> Inspection {
        let mut header = Vec::new();
        let mut problems = Vec::new();
        let Some(rom) = normalize(rom) else {
            problems.push("not a Nintendo 64 image".into());
            return Inspection { header, problems };
        };
        if let Some(h) = Header::parse(&rom) {
            header.push(HeaderField::new("Title", h.title.clone()));
            header.push(HeaderField::new("Game code", h.code.clone()));
            header.push(HeaderField::new("Version", h.version.to_string()));
            header.push(HeaderField::new(
                "Region",
                match h.region() {
                    Region::Ntsc => "NTSC",
                    Region::Pal => "PAL",
                },
            ));
            header.push(HeaderField::new("Entry", format!("{:#010x}", h.entry)));
            header.push(HeaderField::new(
                "Save",
                match SaveKind::of(&rom) {
                    None => "none in the cart".into(),
                    Some(SaveKind::Eeprom(n)) => format!("{n} bytes, serial EEPROM"),
                    Some(SaveKind::Sram(n)) => format!("{} KiB, battery", n / 1024),
                    Some(k @ SaveKind::Flash(_)) => format!("{} KiB, flash", k.size() / 1024),
                },
            ));
        }
        match Cic::detect(&rom) {
            Some(c) => header.push(HeaderField::new("Boot chip", c.name())),
            None => {
                problems.push("the header's check matches no boot chip: booting as a 6102".into())
            }
        }
        problems.extend(start(&rom).err());
        header.push(HeaderField::new("Size", format!("{} MiB", rom.len() >> 20)));
        Inspection { header, problems }
    }

    fn runtime(&self) -> &'static str {
        "hoist_n64::N64Runtime"
    }

    /// Any of the three byte orders, as the console's own.
    fn load(&self, path: &Path, _firmware: Option<&[u8]>) -> Option<Result<Loaded, String>> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        if !matches!(ext.as_str(), "z64" | "v64" | "n64") {
            return None;
        }
        let bytes = match std::fs::read(path) {
            Ok(b) => b,
            Err(e) => return Some(Err(format!("{}: {e}", path.display()))),
        };
        let rom = normalize(&bytes)?;
        let n = rom.len();
        Some(Ok((rom, 0..n)))
    }

    /// The image in the console's byte order, which `load` made.
    fn embedded(&self, rom: &[u8]) -> Option<Vec<u8>> {
        Some(rom.to_vec())
    }

    fn discover(
        &self,
        rom: &[u8],
        symbols: &[Loc],
        learned: &[Loc],
        play: &Play,
    ) -> Result<CodeMap, String> {
        start(rom)?;
        let seeds: Vec<Loc> = symbols.iter().chain(learned).copied().collect();
        Ok(discovery::discover(&play.images, &seeds))
    }

    fn page_images(&self, pages: &[CodePage]) -> Vec<RamImage> {
        pages.iter().map(hoist_toolchain::page_image).collect()
    }

    fn runs_at<'a>(&self, _rom: &'a [u8]) -> Result<Box<dyn Fn(Loc) -> bool + 'a>, String> {
        // Any address: the TLB can map it.
        Ok(Box::new(|loc| {
            loc.addr & 3 == 0 && matches!(loc.space, 0 | RAM_SPACE)
        }))
    }

    /// Code in the cart (space 0), read at its address there.
    fn lifter<'a>(&self, rom: &'a [u8]) -> Result<Box<dyn Fn(Loc) -> Inst + 'a>, String> {
        Ok(Box::new(move |loc: Loc| {
            let base = (loc.addr & 0x1FFF_FFFF).wrapping_sub(0x1000_0000);
            Vr4300.lift(loc.addr, &mut |a| {
                let off = base.wrapping_add(a.wrapping_sub(loc.addr));
                rom.get(off as usize).copied().unwrap_or(0)
            })
        }))
    }

    fn generate(&self, _rom: &[u8], plan: &Plan, dir: &Path) -> Result<Generated, String> {
        codegen::generate(&plan.images, &plan.map, dir)
    }
}
