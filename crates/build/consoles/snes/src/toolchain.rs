//! The Super NES's part of the build: [`hoist_toolchain::Console`].

use crate::{codegen, discovery};
use hoist_discovery::play::{Play, RamRoutine};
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
                problems: [
                    Cartridge::new(rom).err().map(|e| e.to_string()),
                    cut_off(&h, data.len()),
                ]
                .into_iter()
                .flatten()
                .collect(),
            },
            Err(e) => Inspection::unreadable(e),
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

    fn generate(&self, rom: &[u8], plan: &Plan, dir: &Path) -> Result<Generated, String> {
        let ram = RamRoutine::found(&plan.images, 4, codegen::lift_ram);
        codegen::generate(rom, &plan.map, &ram, dir)
    }
}

/// What to say of a file of `size` bytes, if part of the ROM seems missing. The
/// header's size is rounded up, by less than twice.
fn cut_off(h: &Header, size: usize) -> Option<String> {
    let full = h.rom_size.filter(|&full| size <= full / 2)?;
    Some(format!(
        "header says {} KiB of ROM, file is {} KiB: it may be cut off",
        full / 1024,
        size / 1024
    ))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rom_cut_in_half_is_said_to_be() {
        // Of 3 MiB, which the header rounds to 4.
        let mut rom = vec![0; 0x30_0000];
        rom[0] = 0x78;
        rom[0x7FC0..0x7FD5].fill(b' ');
        rom[0x7FD5..0x7FDA].copy_from_slice(&[0x20, 0, 0x0C, 0, 0x01]);
        rom[0x7FDC..0x7FE0].copy_from_slice(&[0xFF, 0xFF, 0, 0]);
        rom[0x7FFC..0x7FFE].copy_from_slice(&[0x00, 0x80]);
        let problems = |rom: &[u8]| SnesConsole.inspect(rom).problems;
        assert!(problems(&rom).is_empty());
        let half = problems(&rom[..0x20_0000]);
        assert!(
            half[0].contains("4096 KiB of ROM, file is 2048 KiB"),
            "{half:?}"
        );
        // A size no header has says nothing.
        rom[0x7FD7] = 0xFF;
        assert!(problems(&rom[..0x20_0000]).is_empty());
    }
}
