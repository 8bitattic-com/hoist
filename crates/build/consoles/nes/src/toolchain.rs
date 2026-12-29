//! The NES's part of the build: [`hoist_toolchain::Console`].

use crate::{codegen, discovery};
use hoist_core::files::CodePage;
use hoist_discovery::play::{Play, RamImage, RamRoutine};
use hoist_discovery::{CodeMap, Loc, RAM_SPACE};
use hoist_ir::Inst;
use hoist_nes::cart::{Cartridge, Header};
use hoist_toolchain::{Console, Generated, HeaderField, Inspection, Plan};
use std::path::Path;

/// NES / Famicom (NTSC).
pub struct NesConsole;

impl Console for NesConsole {
    fn id(&self) -> &'static str {
        "nes"
    }

    fn name(&self) -> &'static str {
        "NES / Famicom"
    }

    fn detect(&self, rom: &[u8]) -> bool {
        rom.starts_with(b"NES\x1A")
    }

    fn inspect(&self, rom: &[u8]) -> Inspection {
        match Header::parse(rom) {
            Ok(h) => Inspection {
                header: fields(&h),
                problems: Cartridge::new(rom)
                    .err()
                    .map(|e| e.to_string())
                    .into_iter()
                    .collect(),
            },
            Err(e) => Inspection {
                header: Vec::new(),
                problems: vec![e.to_string()],
            },
        }
    }

    fn runtime(&self) -> &'static str {
        "hoist_nes::NesRuntime"
    }

    fn discover(
        &self,
        rom: &[u8],
        symbols: &[Loc],
        learned: &[Loc],
        _play: &Play,
    ) -> Result<CodeMap, String> {
        discovery::discover(rom, symbols, learned)
    }

    fn runs_at<'a>(&self, rom: &'a [u8]) -> Result<Box<dyn Fn(Loc) -> bool + 'a>, String> {
        let cart = Cartridge::new(rom).map_err(|e| e.to_string())?;
        Ok(Box::new(move |loc| match (loc.space, loc.addr) {
            (RAM_SPACE, addr) => addr < 0x10000 && cart.can_map_ram(addr as u16),
            (bank, 0x8000..=0xFFFF) => cart.can_map(bank, (loc.addr as usize - 0x8000) >> 13),
            _ => false,
        }))
    }

    fn lifter<'a>(&self, rom: &'a [u8]) -> Result<Box<dyn Fn(Loc) -> Inst + 'a>, String> {
        let cart = Cartridge::new(rom).map_err(|e| e.to_string())?;
        Ok(Box::new(move |loc| discovery::lift_prg(&cart, loc)))
    }

    fn page_images(&self, pages: &[CodePage]) -> Vec<RamImage> {
        pages.iter().map(hoist_toolchain::page_image).collect()
    }

    fn generate(&self, rom: &[u8], plan: &Plan, dir: &Path) -> Result<Generated, String> {
        let ram = RamRoutine::found(&plan.images, 3, codegen::lift_ram);
        codegen::generate(rom, &plan.map, &ram, dir)
    }
}

/// The header as labelled fields.
fn fields(h: &Header) -> Vec<HeaderField> {
    vec![
        HeaderField::new("Format", if h.nes2 { "NES 2.0" } else { "iNES" }),
        HeaderField::new(
            "Mapper",
            format!("{} ({})", h.mapper, mapper_name(h.mapper)),
        ),
        HeaderField::new("PRG ROM", format!("{} KiB", h.prg_size / 1024)),
        HeaderField::new(
            "CHR",
            if h.chr_size == 0 {
                "8 KiB RAM".to_string()
            } else {
                format!("{} KiB ROM", h.chr_size / 1024)
            },
        ),
        HeaderField::new("Mirroring", format!("{:?}", h.mirroring)),
        HeaderField::new("Battery", if h.battery { "yes" } else { "no" }),
    ]
}

/// The usual name of an iNES mapper number.
fn mapper_name(m: u16) -> &'static str {
    match m {
        0 => "NROM",
        1 => "MMC1",
        2 => "UxROM",
        3 => "CNROM",
        4 => "MMC3",
        5 => "MMC5",
        7 => "AxROM",
        9 => "MMC2",
        10 => "MMC4",
        _ => "other",
    }
}
