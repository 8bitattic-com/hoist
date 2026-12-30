//! The Game Boy's part of the build: [`hoist_toolchain::Console`].

use crate::{codegen, discovery};
use hoist_discovery::play::{Play, RamRoutine};
use hoist_discovery::{CodeMap, Loc, RAM_SPACE};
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
                            "header says {} bytes of ROM, file is {} bytes{}",
                            h.rom_size,
                            rom.len(),
                            if rom.len() < h.rom_size {
                                ": it may be cut off"
                            } else {
                                ""
                            }
                        )
                    })
                    .into_iter()
                    .collect(),
                header: fields(&h),
            },
            Err(e) => Inspection::unreadable(e),
        }
    }

    fn runtime(&self) -> &'static str {
        "hoist_gb::GbRuntime"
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

    fn runs_at<'a>(&self, rom: &'a [u8]) -> Result<Box<dyn Fn(Loc) -> bool + 'a>, String> {
        let banks = (rom.len() / 0x4000).max(2);
        Ok(Box::new(move |loc| match loc.space {
            RAM_SPACE => (0x8000..=0xFFFF).contains(&loc.addr),
            bank => (bank as usize) < banks && loc.addr < 0x8000,
        }))
    }

    fn lifter<'a>(&self, rom: &'a [u8]) -> Result<Box<dyn Fn(Loc) -> Inst + 'a>, String> {
        Ok(Box::new(move |loc| discovery::lift_rom(rom, loc)))
    }

    fn generate(&self, rom: &[u8], plan: &Plan, dir: &Path) -> Result<Generated, String> {
        let ram = RamRoutine::found(&plan.images, 4, codegen::lift_ram);
        codegen::generate(rom, &header(rom)?, &plan.map, &ram, dir)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rom_cut_short_is_said_to_be() {
        // Of 64 KiB.
        let mut rom = vec![0; 0x1_0000];
        rom[0x148] = 1;
        let problems = |rom: &[u8]| GbConsole.inspect(rom).problems;
        assert!(problems(&rom).is_empty());
        let cut = problems(&rom[..0xC000]);
        assert!(
            cut[0].ends_with("file is 49152 bytes: it may be cut off"),
            "{cut:?}"
        );
        rom.resize(0x2_0000, 0);
        assert!(problems(&rom)[0].ends_with("file is 131072 bytes"));
    }
}
