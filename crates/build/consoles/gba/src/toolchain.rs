//! The Game Boy Advance's part of the build: [`hoist_toolchain::Console`].
//!
//! Its image is a pack ([`hoist_gba::pack`]) of the console's BIOS, which
//! `hoist` takes with `--bios`, and the game's ROM.

use crate::discovery::{IMAGE_SIZE, aligned, ram_offset};
use crate::{codegen, discovery};
use hoist_core::files::CodePage;
use hoist_discovery::play::{Play, RamImage};
use hoist_discovery::{CodeMap, Loc, RAM_SPACE};
use hoist_gba::cart::SaveKind;
use hoist_gba::cpu::{canonical, is_known, loc};
use hoist_gba::machine::BIOS_SIZE;
use hoist_gba::pack;
use hoist_ir::{Inst, Isa};
use hoist_isa_arm7tdmi::Arm7;
use hoist_toolchain::{Console, Generated, HeaderField, Inspection, Loaded, Plan};
use std::collections::HashSet;
use std::io::Read;
use std::path::Path;

/// Game Boy Advance.
pub struct GbaConsole;

const NO_BIOS: &str = "a Game Boy Advance game needs the console's BIOS: add --bios <file>";

/// The BIOS and the ROM of an image, both needed.
fn parts(image: &[u8]) -> Result<(&[u8], &[u8]), String> {
    match pack::read(image) {
        Some((bios, rom)) if pack::has_bios(bios) => Ok((bios, rom)),
        _ => Err(NO_BIOS.into()),
    }
}

/// Snapshots of RAM holding the pages modules ran code from: as few as hold
/// them all, each page in the first snapshot where its place is free. Pages
/// that were in RAM at different times can share a snapshot: what is
/// compiled from them only runs where RAM holds it.
fn page_images(pages: &[CodePage]) -> Vec<RamImage> {
    let mut images: Vec<(RamImage, HashSet<usize>)> = Vec::new();
    for page in pages.iter().filter(|p| loc(p.addr).space == RAM_SPACE) {
        let at = ram_offset(page.addr);
        // Not the bytes past its end, which the next page has.
        let n = page.bytes.len().min(hoist_core::pages::PAGE as usize);
        let i = match images.iter().position(|(_, used)| !used.contains(&at)) {
            Some(i) => i,
            None => {
                let image = RamImage {
                    base: 0,
                    bytes: vec![0; IMAGE_SIZE],
                    ran: Vec::new(),
                };
                images.push((image, HashSet::new()));
                images.len() - 1
            }
        };
        let (image, used) = &mut images[i];
        image.bytes[at..at + n].copy_from_slice(&page.bytes[..n]);
        image.ran.extend(&page.ran);
        used.insert(at);
    }
    images
        .into_iter()
        .map(|(mut image, _)| {
            image.ran.sort_unstable();
            image.ran.dedup();
            image
        })
        .collect()
}

impl Console for GbaConsole {
    fn id(&self) -> &'static str {
        "gba"
    }

    fn name(&self) -> &'static str {
        "Game Boy Advance"
    }

    fn detect(&self, rom: &[u8]) -> bool {
        pack::read(rom).is_some() || pack::is_rom(rom)
    }

    fn inspect(&self, image: &[u8]) -> Inspection {
        let (bios, rom) = pack::read(image).unwrap_or((&[], image));
        let kind = SaveKind::of(rom);
        let header = vec![
            HeaderField::new("Title", pack::title(rom)),
            HeaderField::new("Game code", pack::text(rom, 0xAC, 4)),
            HeaderField::new("Maker", pack::text(rom, 0xB0, 2)),
            HeaderField::new(
                "Version",
                rom.get(0xBC).copied().unwrap_or_default().to_string(),
            ),
            HeaderField::new("ROM", format!("{} KiB", rom.len() / 1024)),
            HeaderField::new(
                "Saves",
                match kind {
                    SaveKind::None => "none found".into(),
                    SaveKind::Eeprom => "EEPROM".into(),
                    SaveKind::Sram => "32 KiB RAM".into(),
                    _ => format!("{} KiB flash", kind.size() / 1024),
                },
            ),
        ];
        let mut problems = Vec::new();
        if let Some((has, should)) = pack::checksum(rom)
            && has != should
        {
            problems.push(format!(
                "header checksum is {has:#04x}, should be {should:#04x}: the BIOS won't start it"
            ));
        }
        if !pack::has_bios(bios) {
            problems.push(NO_BIOS.into());
        }
        Inspection { header, problems }
    }

    fn runtime(&self) -> &'static str {
        "hoist_gba::GbaRuntime"
    }

    fn load(&self, path: &Path, firmware: Option<&[u8]>) -> Option<Result<Loaded, String>> {
        let mut start = [0; 0xC0];
        let mut file = std::fs::File::open(path).ok()?;
        file.read_exact(&mut start).ok()?;
        if !pack::is_rom(&start) {
            return None;
        }
        Some((|| {
            let bios = firmware.ok_or(NO_BIOS)?;
            if bios.len() != BIOS_SIZE {
                return Err(format!(
                    "the BIOS is {} bytes, not the Game Boy Advance's {BIOS_SIZE}",
                    bios.len()
                ));
            }
            let rom = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
            let image = pack::write(bios, &rom);
            let data = pack::ROM_AT..image.len();
            Ok((image, data))
        })())
    }

    fn discover(
        &self,
        image: &[u8],
        symbols: &[Loc],
        learned: &[Loc],
        play: &Play,
    ) -> Result<CodeMap, String> {
        let (bios, rom) = parts(image)?;
        let seeds: Vec<Loc> = symbols.iter().chain(learned).copied().collect();
        Ok(discovery::discover(bios, rom, &play.images, &seeds))
    }

    fn page_images(&self, pages: &[CodePage]) -> Vec<RamImage> {
        page_images(pages)
    }

    fn runs_at<'a>(&self, image: &'a [u8]) -> Result<Box<dyn Fn(Loc) -> bool + 'a>, String> {
        let (_, rom) = parts(image)?;
        Ok(Box::new(|l| {
            aligned(l.addr)
                && is_known(l.addr, rom.len())
                && canonical(l.addr) == l.addr
                && loc(l.addr) == l
        }))
    }

    fn lifter<'a>(&self, image: &'a [u8]) -> Result<Box<dyn Fn(Loc) -> Inst + 'a>, String> {
        let (bios, rom) = parts(image)?;
        Ok(Box::new(move |loc| {
            let at = |a: u32| match a >> 24 {
                0 => bios.get(a as usize),
                _ => rom.get((a & 0x01FF_FFFF) as usize),
            };
            Arm7.lift(loc.addr, &mut |a| at(a).copied().unwrap_or(0))
        }))
    }

    fn generate(&self, image: &[u8], plan: &Plan, dir: &Path) -> Result<Generated, String> {
        let (bios, rom) = parts(image)?;
        codegen::generate(bios, rom, &plan.images, &plan.map, dir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_game_needs_the_bios() {
        let path = std::env::temp_dir().join(format!("hoist-gba-{}.gba", std::process::id()));
        let mut rom = vec![0; 0xC0];
        rom[4..8].copy_from_slice(&[0x24, 0xFF, 0xAE, 0x51]);
        rom[0xB2] = 0x96;
        std::fs::write(&path, rom).unwrap();
        let without = GbaConsole.load(&path, None);
        let with = GbaConsole.load(&path, Some(&[0; BIOS_SIZE]));
        std::fs::remove_file(&path).unwrap();
        assert_eq!(without.map(|r| r.err()), Some(Some(NO_BIOS.to_string())));
        assert!(with.is_some_and(|r| r.is_ok()));
    }
}
