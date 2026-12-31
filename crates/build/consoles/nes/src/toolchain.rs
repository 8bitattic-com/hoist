//! The NES's part of the build: [`hoist_toolchain::Console`].

use crate::{codegen, discovery};
use hoist_discovery::play::{Play, RamRoutine};
use hoist_discovery::{CodeMap, Loc, RAM_SPACE};
use hoist_ir::Inst;
use hoist_nes::cart::{Cartridge, Header};
use hoist_nes::region::Region;
use hoist_toolchain::{Console, Generated, HeaderField, Inspection, Loaded, Plan};
use std::path::{Path, PathBuf};

/// NES / Famicom.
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
            Err(e) => Inspection::unreadable(e),
        }
    }

    fn runtime(&self) -> &'static str {
        "hoist_nes::NesRuntime"
    }

    /// The ROM, its header saying which region it is from, as its file's name
    /// may be all that does. Later builds and the module then go by that.
    fn load(&self, files: &[PathBuf], _firmware: Option<&[u8]>) -> Option<Result<Loaded, String>> {
        let [path] = files else { return None };
        if !path.extension()?.eq_ignore_ascii_case("nes") {
            return None;
        }
        let mut rom = match std::fs::read(path) {
            Ok(rom) => rom,
            Err(e) => return Some(Err(format!("{}: {e}", path.display()))),
        };
        let header = Header::parse(&rom).ok()?;
        if !header.nes2 {
            write_region(&mut rom, region_in(&path.file_stem()?.to_string_lossy()));
        }
        let game = 16..rom.len();
        Some(Ok((rom, game)))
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
            (bank, 0..=0xFFFF) => cart.can_map(bank, discovery::window(loc.addr)),
            _ => false,
        }))
    }

    fn lifter<'a>(&self, rom: &'a [u8]) -> Result<Box<dyn Fn(Loc) -> Inst + 'a>, String> {
        let cart = Cartridge::new(rom).map_err(|e| e.to_string())?;
        Ok(Box::new(move |loc| discovery::lift_prg(&cart, loc)))
    }

    fn generate(&self, rom: &[u8], plan: &Plan, dir: &Path) -> Result<Generated, String> {
        let ram = RamRoutine::found(&plan.images, 3, codegen::lift_ram);
        codegen::generate(rom, &plan.map, &ram, dir)
    }
}

/// The region a dump's name says it is from: PAL if the first brackets with
/// places in them have only ones with PAL consoles, as in
/// `Game (Europe) (Rev 1)`. One sold elsewhere too was made for NTSC.
fn region_in(name: &str) -> Region {
    const PAL: &[&str] = &[
        "Europe",
        "Australia",
        "Austria",
        "Belgium",
        "Denmark",
        "Finland",
        "France",
        "Germany",
        "Greece",
        "Ireland",
        "Italy",
        "Netherlands",
        "Norway",
        "Poland",
        "Portugal",
        "Scandinavia",
        "Spain",
        "Sweden",
        "Switzerland",
        "UK",
        "United Kingdom",
        // Not a place, but some names say so.
        "PAL",
    ];
    const NTSC: &[&str] = &[
        "USA", "Japan", "World", "Asia", "Brazil", "Canada", "Korea", "Mexico", "Taiwan", "NTSC",
    ];
    let brackets = name.split('(').skip(1).filter_map(|s| s.split(')').next());
    for places in brackets {
        let mut places = places.split(',').map(str::trim);
        let is_in = |list: &[&str], p: &str| list.iter().any(|x| x.eq_ignore_ascii_case(p));
        if places.clone().any(|p| is_in(NTSC, p)) {
            return Region::Ntsc;
        }
        if places.any(|p| is_in(PAL, p)) {
            return Region::Pal;
        }
    }
    Region::Ntsc
}

/// Have the iNES header of `rom` say `region`, as [`Header::parse`] reads it.
fn write_region(rom: &mut [u8], region: Region) {
    let junk = rom[12..16] != [0; 4];
    match region {
        Region::Pal if junk => {
            // Text some old tool left from byte 7 on, which says nothing.
            rom[7..16].fill(0);
            rom[9] = 1;
        }
        Region::Pal => rom[9] |= 1,
        Region::Ntsc if junk => {}
        Region::Ntsc => rom[9] &= !1,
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
        HeaderField::new(
            "Region",
            match h.region {
                Region::Ntsc => "NTSC",
                Region::Pal => "PAL",
            },
        ),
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
        11 => "Color Dreams",
        19 => "Namco 163",
        21 => "VRC4",
        22 => "VRC2",
        24 | 26 => "VRC6",
        23 | 25 => "VRC2 or VRC4",
        66 => "GxROM",
        69 => "FME-7",
        71 => "Camerica",
        _ => "other",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_says_the_region() {
        for (name, region) in [
            ("Asterix (Europe) (En,Fr,De,Es,It)", Region::Pal),
            ("Game (France, Germany)", Region::Pal),
            ("Game (Unl) (Australia) (Rev 1)", Region::Pal),
            ("Game (PAL)", Region::Pal),
            ("Game (USA, Europe)", Region::Ntsc),
            ("Game (World)", Region::Ntsc),
            ("Europe Racing (USA)", Region::Ntsc),
            ("Europe Racing", Region::Ntsc),
            ("Game (Japan) (PAL)", Region::Ntsc),
        ] {
            assert_eq!(region_in(name), region, "{name}");
        }
    }

    #[test]
    fn a_module_keeps_the_region_of_the_files_name() {
        let dir = std::env::temp_dir().join(format!("hoist-nes-region-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let game = [7u8; 0x4000 + 0x2000];
        let plain = *b"NES\x1a\x01\x01\x01\x00\0\0\0\0\0\0\0\0";
        // Taken for the header, this would be mapper 64, and PAL.
        let junk = *b"NES\x1a\x01\x01\x01DiskDude!";
        // NES 2.0, whose header says it whatever the name.
        let ntsc = *b"NES\x1a\x01\x01\x01\x08\0\0\0\x07\0\0\0\0";
        let pal = *b"NES\x1a\x01\x01\x01\x08\0\0\0\x07\x01\0\0\0";
        let any = *b"NES\x1a\x01\x01\x01\x08\0\0\0\x07\x02\0\0\0";
        for (header, name, region) in [
            (plain, "Game (Europe).nes", Region::Pal),
            (plain, "Game (USA).nes", Region::Ntsc),
            (junk, "Game (Europe).nes", Region::Pal),
            (junk, "Game (USA).nes", Region::Ntsc),
            (ntsc, "Game (Europe).nes", Region::Ntsc),
            (pal, "Game (USA).nes", Region::Pal),
            (any, "Game (Europe).nes", Region::Ntsc),
        ] {
            let path = dir.join(name);
            std::fs::write(&path, [&header[..], &game].concat()).unwrap();
            let (image, own) = NesConsole.load(&[path], None).unwrap().unwrap();
            let read = Header::parse(&image).unwrap();
            assert_eq!((read.region, read.mapper), (region, 0), "{name}");
            // The game's hash is of the same bytes as before.
            assert_eq!(image[own], game);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
