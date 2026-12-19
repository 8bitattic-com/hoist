//! The NES's part of the build: [`hoist_toolchain::Console`].

use crate::{codegen, discovery, trace};
use hoist_core::files::Recording;
use hoist_discovery::play::RamRoutine;
use hoist_discovery::play::{Play, Trace};
use hoist_discovery::{CodeMap, Loc};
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

    fn record(&self, rom: &[u8], recording: &Recording) -> Result<Trace, String> {
        trace::record(rom, recording)
    }

    fn discover(
        &self,
        rom: &[u8],
        symbols: &[Loc],
        learned: &[Loc],
        play: &Play,
    ) -> Result<CodeMap, String> {
        discovery::discover(rom, symbols, learned, play)
    }

    fn tables_seen(&self, rom: &[u8], symbols: &[Loc], play: &Play) -> Result<Vec<Loc>, String> {
        // A disassembly's labels already name every routine.
        if !symbols.is_empty() {
            return Ok(Vec::new());
        }
        let cart = Cartridge::new(rom).map_err(|e| e.to_string())?;
        Ok(discovery::observed_table_entries(&cart, play))
    }

    fn lifter<'a>(&self, rom: &'a [u8]) -> Result<Box<dyn Fn(Loc) -> Inst + 'a>, String> {
        let cart = Cartridge::new(rom).map_err(|e| e.to_string())?;
        Ok(Box::new(move |loc| discovery::lift_prg(&cart, loc)))
    }

    fn lift_ram(&self, routine: &RamRoutine) -> Vec<Inst> {
        codegen::lift_ram(routine)
    }

    fn generate(&self, rom: &[u8], plan: &Plan, dir: &Path) -> Result<Generated, String> {
        codegen::generate(rom, &plan.map, &plan.ram, dir)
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
