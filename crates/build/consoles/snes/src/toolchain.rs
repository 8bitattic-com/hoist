//! The Super NES's part of the build: [`hoist_toolchain::Console`].

use crate::{codegen, discovery};
use hoist_core::files::CodePage;
use hoist_discovery::play::{Play, RamImage, RamRoutine};
use hoist_discovery::{CodeMap, Loc, RAM_SPACE};
use hoist_ir::Inst;
use hoist_isa_65816::Mode;
use hoist_snes::cart::{self, Cartridge, Header, Mapping, Region};
use hoist_toolchain::{Console, Generated, HeaderField, Inspection, Plan};
use std::path::Path;

/// Super NES / Super Famicom.
pub struct SnesConsole;

impl Console for SnesConsole {
    fn id(&self) -> &'static str {
        "snes"
    }

    fn name(&self) -> &'static str {
        "Super NES / Super Famicom"
    }

    fn detect(&self, rom: &[u8]) -> bool {
        Header::parse(cart::game_data(rom)).is_ok()
    }

    fn inspect(&self, rom: &[u8]) -> Inspection {
        let data = cart::game_data(rom);
        match Header::parse(data) {
            Ok(h) => Inspection {
                header: fields(&h, data.len()),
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
        "hoist_snes::SnesRuntime"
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
        Ok(Box::new(move |loc| {
            let rom = loc.addr <= 0xFF_FFFF && cart.rom_offset(loc.addr).is_some();
            match loc.space {
                RAM_SPACE => loc.addr <= 0xFF_FFFF && !rom,
                mode => rom && Mode::from_bits(mode).bits() == mode,
            }
        }))
    }

    fn lifter<'a>(&self, rom: &'a [u8]) -> Result<Box<dyn Fn(Loc) -> Inst + 'a>, String> {
        let cart = Cartridge::new(rom).map_err(|e| e.to_string())?;
        Ok(Box::new(move |loc| discovery::lift_rom(&cart, loc)))
    }

    fn page_images(&self, pages: &[CodePage]) -> Vec<RamImage> {
        pages.iter().map(hoist_toolchain::page_image).collect()
    }

    fn generate(&self, rom: &[u8], plan: &Plan, dir: &Path) -> Result<Generated, String> {
        let ram = RamRoutine::found(&plan.images, 4, codegen::lift_ram);
        codegen::generate(rom, &plan.map, &ram, dir)
    }
}

/// The header as labelled fields.
fn fields(h: &Header, size: usize) -> Vec<HeaderField> {
    vec![
        HeaderField::new("Title", h.title.clone()),
        HeaderField::new(
            "Mapping",
            format!(
                "{}, {}",
                match h.mapping {
                    Mapping::LoRom => "LoROM",
                    Mapping::HiRom => "HiROM",
                    Mapping::ExHiRom => "ExHiROM",
                },
                if h.fast { "fast" } else { "slow" }
            ),
        ),
        HeaderField::new("ROM", format!("{} KiB", size / 1024)),
        HeaderField::new(
            "Save RAM",
            match (h.ram_size, h.battery()) {
                (0, _) => "none".to_string(),
                (n, true) => format!("{} KiB, battery", n / 1024),
                (n, false) => format!("{} KiB", n / 1024),
            },
        ),
        HeaderField::new(
            "Region",
            match h.region {
                Region::Ntsc => "NTSC",
                Region::Pal => "PAL",
            },
        ),
        HeaderField::new(
            "Checksum",
            if h.checksum_ok {
                "valid"
            } else {
                "does not match its complement"
            },
        ),
    ]
}
