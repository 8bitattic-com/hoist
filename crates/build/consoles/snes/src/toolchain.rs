//! The Super NES's part of the build: [`hoist_toolchain::Console`].

use crate::{codegen, discovery, trace};
use hoist_core::files::Recording;
use hoist_discovery::play::{Play, RamRoutine, Trace};
use hoist_discovery::{CodeMap, Loc};
use hoist_ir::Inst;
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

    fn record(&self, rom: &[u8], recording: &Recording) -> Result<Trace, String> {
        trace::record(rom, recording)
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

    fn lifter<'a>(&self, rom: &'a [u8]) -> Result<Box<dyn Fn(Loc) -> Inst + 'a>, String> {
        let cart = Cartridge::new(rom).map_err(|e| e.to_string())?;
        Ok(Box::new(move |loc| discovery::lift_rom(&cart, loc)))
    }

    fn lift_ram(&self, _routine: &RamRoutine) -> Vec<Inst> {
        // Code that runs from RAM is not compiled ([`trace`] keeps none).
        Vec::new()
    }

    fn generate(&self, rom: &[u8], plan: &Plan, dir: &Path) -> Result<Generated, String> {
        codegen::generate(rom, &plan.map, dir)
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
