//! The Master System / Game Gear's part of the build: [`hoist_toolchain::Console`].

use crate::codegen;
use crate::discovery::{self, RomView};
use hoist_core::files::CodePage;
use hoist_discovery::play::{Play, RamImage, RamRoutine};
use hoist_discovery::{CodeMap, Loc, RAM_SPACE};
use hoist_ir::Inst;
use hoist_sms::header::{self, Header, Mapper, Model, Region, Standard};
use hoist_toolchain::{Console, Generated, HeaderField, Inspection, Plan};
use std::path::Path;

/// Master System / Game Gear.
pub struct SmsConsole;

fn view(rom: &[u8]) -> Result<RomView, String> {
    let header = Header::parse(rom).map_err(|e| e.to_string())?;
    Ok(RomView::new(rom, &header))
}

impl Console for SmsConsole {
    fn id(&self) -> &'static str {
        "sms"
    }

    fn name(&self) -> &'static str {
        "Master System / Game Gear"
    }

    fn detect(&self, rom: &[u8]) -> bool {
        header::detect(rom)
    }

    fn inspect(&self, rom: &[u8]) -> Inspection {
        match Header::parse(rom) {
            Ok(h) => Inspection {
                header: fields(&h, rom.len()),
                problems: Vec::new(),
            },
            Err(e) => Inspection {
                header: Vec::new(),
                problems: vec![e.to_string()],
            },
        }
    }

    fn runtime(&self) -> &'static str {
        "hoist_sms::SmsRuntime"
    }

    fn discover(
        &self,
        rom: &[u8],
        symbols: &[Loc],
        learned: &[Loc],
        _play: &Play,
    ) -> Result<CodeMap, String> {
        Ok(discovery::discover(&view(rom)?, symbols, learned))
    }

    fn runs_at<'a>(&self, rom: &'a [u8]) -> Result<Box<dyn Fn(Loc) -> bool + 'a>, String> {
        let view = view(rom)?;
        Ok(Box::new(move |loc| match loc.space {
            // The console's RAM, and a cartridge's in the last slot.
            RAM_SPACE => (0x8000..=0xFFFF).contains(&loc.addr),
            bank => view.can_map(bank, loc.addr),
        }))
    }

    fn lifter<'a>(&self, rom: &'a [u8]) -> Result<Box<dyn Fn(Loc) -> Inst + 'a>, String> {
        let view = view(rom)?;
        Ok(Box::new(move |loc| view.lift_timed(loc).inst))
    }

    fn page_images(&self, pages: &[CodePage]) -> Vec<RamImage> {
        pages.iter().map(hoist_toolchain::page_image).collect()
    }

    fn generate(&self, rom: &[u8], plan: &Plan, dir: &Path) -> Result<Generated, String> {
        let ram = RamRoutine::found(&plan.images, 4, codegen::lift_ram);
        codegen::generate(&view(rom)?, rom.len(), &plan.map, &ram, dir)
            .map_err(|e| format!("{}: {e}", dir.display()))
    }
}

/// The header as labelled fields.
fn fields(h: &Header, len: usize) -> Vec<HeaderField> {
    let mut fields = Vec::new();
    if let Some(title) = &h.title {
        fields.push(HeaderField::new("Title", title));
    }
    fields.extend([
        HeaderField::new(
            "Console",
            match h.model {
                Model::MasterSystem => "Master System",
                Model::GameGear => "Game Gear",
            },
        ),
        HeaderField::new(
            "Region",
            match h.region {
                Region::Japan => "Japan",
                Region::Export => "Overseas",
            },
        ),
        HeaderField::new(
            "Television",
            match h.standard {
                Standard::Ntsc => "NTSC",
                Standard::Pal => "PAL",
            },
        ),
        HeaderField::new(
            "Mapper",
            match h.mapper {
                Mapper::None => "none",
                Mapper::Sega => "Sega",
                Mapper::Codemasters => "Codemasters",
            },
        ),
        HeaderField::new(
            "ROM",
            format!("{} KiB, {} banks", len / 1024, len.div_ceil(header::BANK)),
        ),
    ]);
    match &h.sega {
        Some(sega) => fields.extend([
            HeaderField::new("Product code", sega.product_code.to_string()),
            HeaderField::new("Version", sega.version.to_string()),
            HeaderField::new("Checksum", if sega.checksum_ok { "ok" } else { "MISMATCH" }),
        ]),
        None => fields.push(HeaderField::new("Header", "none")),
    }
    fields
}
