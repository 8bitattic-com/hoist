//! The Game Boy's part of the build: [`hoist_toolchain::Console`].

use crate::{codegen, discovery, trace};
use hoist_core::files::Recording;
use hoist_discovery::play::RamRoutine;
use hoist_discovery::play::{Play, Trace};
use hoist_discovery::{CodeMap, Loc};
use hoist_gb::header::{CgbSupport, Header};
use hoist_ir::Inst;
use hoist_toolchain::{Console, Generated, HeaderField, Inspection, Plan};
use std::path::Path;

/// Game Boy and Game Boy Color.
pub struct GbConsole;

fn header(rom: &[u8]) -> Result<Header, String> {
    Header::parse(rom).map_err(|e| e.to_string())
}

impl Console for GbConsole {
    fn id(&self) -> &'static str {
        "gb"
    }

    fn name(&self) -> &'static str {
        "Game Boy / Game Boy Color"
    }

    fn detect(&self, rom: &[u8]) -> bool {
        // The boot ROM refuses carts without this logo, so it is a reliable tell.
        rom.len() >= 0x150 && rom[0x104..0x108] == [0xCE, 0xED, 0x66, 0x66]
    }

    fn inspect(&self, rom: &[u8]) -> Inspection {
        match Header::parse(rom) {
            Ok(h) => Inspection {
                problems: (h.rom_size != rom.len())
                    .then(|| {
                        format!(
                            "header says {} bytes of ROM, file is {} bytes",
                            h.rom_size,
                            rom.len()
                        )
                    })
                    .into_iter()
                    .collect(),
                header: fields(&h),
            },
            Err(e) => Inspection {
                header: Vec::new(),
                problems: vec![e.to_string()],
            },
        }
    }

    fn runtime(&self) -> &'static str {
        "hoist_gb::GbRuntime"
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
        Ok(discovery::discover(rom, &header(rom)?, symbols, learned))
    }

    fn tables_seen(&self, rom: &[u8], symbols: &[Loc], play: &Play) -> Result<Vec<Loc>, String> {
        // A disassembly's labels already name every routine.
        if !symbols.is_empty() {
            return Ok(Vec::new());
        }
        Ok(discovery::observed_table_entries(
            rom,
            &header(rom)?,
            &play.executed,
            &play.rom_words,
        ))
    }

    fn lifter<'a>(&self, rom: &'a [u8]) -> Result<Box<dyn Fn(Loc) -> Inst + 'a>, String> {
        Ok(Box::new(move |loc| discovery::lift_rom(rom, loc)))
    }

    fn lift_ram(&self, routine: &RamRoutine) -> Vec<Inst> {
        codegen::lift_ram(routine)
    }

    fn generate(&self, rom: &[u8], plan: &Plan, dir: &Path) -> Result<Generated, String> {
        codegen::generate(rom, &header(rom)?, &plan.map, &plan.ram, dir)
            .map_err(|e| format!("{}: {e}", dir.display()))
    }
}

/// The header as labelled fields.
fn fields(h: &Header) -> Vec<HeaderField> {
    let yes_no = |b: bool| if b { "ok" } else { "MISMATCH" };
    let mut fields = vec![HeaderField::new("Title", &h.title)];
    if let Some(code) = &h.game_code {
        fields.push(HeaderField::new("Game code", code));
    }
    fields.extend([
        HeaderField::new(
            "Colour",
            match h.cgb {
                CgbSupport::None => "Game Boy only",
                CgbSupport::Compatible => "Game Boy, with Game Boy Color support",
                CgbSupport::Required => "Game Boy Color only",
            },
        ),
        HeaderField::new("Super Game Boy", if h.sgb { "yes" } else { "no" }),
        HeaderField::new(
            "Cartridge",
            format!("{} (0x{:02X})", h.cartridge, h.cartridge.code),
        ),
        HeaderField::new(
            "ROM",
            format!("{} KiB, {} banks", h.rom_size / 1024, h.rom_banks()),
        ),
        HeaderField::new(
            "Save RAM",
            format!("{} KiB, {} banks", h.ram_size / 1024, h.ram_banks()),
        ),
        HeaderField::new(
            "Region",
            if h.destination == 0 {
                "Japan"
            } else {
                "Overseas"
            },
        ),
        HeaderField::new("Version", h.version.to_string()),
        HeaderField::new("Logo", yes_no(h.logo_ok)),
        HeaderField::new("Header checksum", yes_no(h.header_checksum_ok)),
        HeaderField::new("Global checksum", yes_no(h.global_checksum_ok)),
    ]);
    fields
}
