//! The Mega Drive / Genesis's part of the build: [`hoist_toolchain::Console`].

use crate::{codegen, discovery};
use hoist_core::files::CodePage;
use hoist_discovery::play::{Play, RamImage, RamRoutine};
use hoist_discovery::{CodeMap, Loc, RAM_SPACE};
use hoist_genesis::cart::{self, BANK, Cartridge, Header, Lanes, Region};
use hoist_genesis::cpu::{self, LONGEST, RAM};
use hoist_ir::Inst;
use hoist_toolchain::{Console, Generated, HeaderField, Inspection, Plan};
use std::path::Path;

/// Mega Drive / Genesis.
pub struct GenesisConsole;

impl Console for GenesisConsole {
    fn id(&self) -> &'static str {
        "genesis"
    }

    fn name(&self) -> &'static str {
        "Mega Drive / Genesis"
    }

    fn detect(&self, rom: &[u8]) -> bool {
        cart::is_mega_drive(rom)
    }

    fn inspect(&self, rom: &[u8]) -> Inspection {
        match Cartridge::new(rom) {
            Ok(c) => Inspection {
                header: fields(&c, rom),
                problems: Vec::new(),
            },
            Err(e) => Inspection {
                header: Vec::new(),
                problems: vec![e.to_string()],
            },
        }
    }

    fn runtime(&self) -> &'static str {
        "hoist_genesis::GenesisRuntime"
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
        Header::read(rom).map_err(|e| e.to_string())?;
        let banks = rom.len().div_ceil(BANK as usize) as u16;
        Ok(Box::new(move |loc| match loc.space {
            _ if loc.addr & 1 != 0 => false,
            RAM_SPACE => (RAM..=RAM | 0xFFFF).contains(&loc.addr),
            bank => {
                let inside = loc.addr < 0x40_0000 && bank < banks;
                inside && (cpu::rom_offset(loc) as usize) < rom.len()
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
        let ram = RamRoutine::found(&plan.images, LONGEST, codegen::lift_ram);
        codegen::generate(rom, &plan.map, &ram, dir)
    }
}

/// The header as labelled fields.
fn fields(cart: &Cartridge, rom: &[u8]) -> Vec<HeaderField> {
    let h = &cart.header;
    let sum = rom[0x200..]
        .chunks(2)
        .map(|w| u16::from_be_bytes([w[0], *w.get(1).unwrap_or(&0)]))
        .fold(0u16, u16::wrapping_add);
    vec![
        HeaderField::new("Title", h.title.clone()),
        HeaderField::new("Product code", h.serial.clone()),
        HeaderField::new("ROM", format!("{} KiB", rom.len() / 1024)),
        HeaderField::new(
            "Save",
            match (cart.save(), h.ram) {
                (None, _) => "none".to_string(),
                (Some(("eeprom", n)), _) => format!("{n} bytes, serial EEPROM"),
                (Some((_, n)), Some((.., Lanes::Both))) => {
                    format!("{} KiB, battery", n.div_ceil(1024))
                }
                (Some((_, n)), _) => format!("{} KiB of 8 bits, battery", n.div_ceil(1024)),
            },
        ),
        HeaderField::new(
            "Region",
            match h.region {
                Region::Japan => "Japan, NTSC",
                Region::Americas => "Americas, NTSC",
                Region::Europe => "Europe, PAL",
            },
        ),
        HeaderField::new(
            "Checksum",
            if sum == h.checksum {
                "valid"
            } else {
                "does not match the ROM"
            },
        ),
    ]
}
