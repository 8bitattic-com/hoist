//! The PlayStation's part of the build: [`hoist_toolchain::Console`].
//!
//! Its image is a [`BootPack`] with every disc's sectors after it: the BIOS
//! (which `hoist` takes with `--bios`) and the discs read from their cue
//! sheets. A module embeds the pack without the sectors, which the host
//! supplies.

use crate::{codegen, disc, discovery};
use hoist_core::files::CodePage;
use hoist_disc::Disc;
use hoist_discovery::play::{Play, RamImage};
use hoist_discovery::{CodeMap, Loc, RAM_SPACE};
use hoist_ir::Inst;
use hoist_ps1::disc::{BootPack, DiscInfo, SECTOR, image_start};
use hoist_ps1::machine::RAM_SIZE;
use hoist_toolchain::{Console, Generated, HeaderField, Inspection, Loaded, Plan};
use hoist_util::json::Value;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// PlayStation.
pub struct Ps1Console;

/// Sectors to a chunk of a packed disc: at the drive's double speed, under
/// half a second.
const CHUNK: u16 = 64;

const NO_BIOS: &str = "a PlayStation game needs the console's BIOS: add --bios <file>";

fn parts(rom: &[u8]) -> Result<(BootPack, &[u8]), String> {
    let (pack, data) = BootPack::read(rom)?;
    if pack.bios.is_empty() {
        return Err(NO_BIOS.into());
    }
    Ok((pack, data))
}

/// Disc `n`'s image, from every disc's end to end.
fn disc_image<'a>(discs: &[DiscInfo], data: &'a [u8], n: usize) -> &'a [u8] {
    let start = image_start(discs, n).min(data.len());
    let end = image_start(discs, n + 1).min(data.len());
    &data[start..end]
}

/// RAM with each disc's boot program where it is loaded, as read from the
/// disc: a game on several discs can start from any of them (from a save).
fn programs(pack: &BootPack, data: &[u8]) -> Vec<RamImage> {
    (0..pack.discs.len())
        .filter_map(|n| disc::boot_exe(disc_image(&pack.discs, data, n)))
        .map(|(_, exe)| {
            let mut bytes = vec![0; RAM_SIZE];
            let at = (exe.addr & 0x1F_FFFF) as usize;
            let n = exe.data.len().min(RAM_SIZE - at);
            bytes[at..at + n].copy_from_slice(&exe.data[..n]);
            RamImage {
                base: 0,
                bytes,
                ran: vec![exe.pc],
            }
        })
        .collect()
}

/// Snapshots of RAM holding the pages modules ran code from: as few as
/// hold them all, each page in the first snapshot where its place is free
/// or already holds it. Pages that were in RAM at different times can share
/// a snapshot: what is compiled from them only runs where RAM holds it.
fn page_images(pages: &[CodePage]) -> Vec<RamImage> {
    let mut images: Vec<(RamImage, HashSet<usize>)> = Vec::new();
    for page in pages {
        let at = (page.addr & 0x1F_FFFF) as usize;
        let Some(end) = at.checked_add(page.bytes.len()).filter(|&e| e <= RAM_SIZE) else {
            continue;
        };
        let fits = |(image, used): &(RamImage, HashSet<usize>)| {
            !used.contains(&at) || image.bytes[at..end] == page.bytes[..]
        };
        let i = match images.iter().position(fits) {
            Some(i) => i,
            None => {
                let image = RamImage {
                    base: 0,
                    bytes: vec![0; RAM_SIZE],
                    ran: Vec::new(),
                };
                images.push((image, HashSet::new()));
                images.len() - 1
            }
        };
        let (image, used) = &mut images[i];
        image.bytes[at..end].copy_from_slice(&page.bytes);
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

impl Console for Ps1Console {
    fn id(&self) -> &'static str {
        "ps1"
    }

    fn name(&self) -> &'static str {
        "PlayStation"
    }

    fn detect(&self, rom: &[u8]) -> bool {
        BootPack::is(rom)
    }

    fn inspect(&self, rom: &[u8]) -> Inspection {
        let (pack, data) = match BootPack::read(rom) {
            Ok(p) => p,
            Err(e) => {
                return Inspection {
                    header: Vec::new(),
                    problems: vec![e],
                };
            }
        };
        let mut header = Vec::new();
        let mut problems = Vec::new();
        let several = pack.discs.len() > 1;
        for (n, info) in pack.discs.iter().enumerate() {
            if several {
                header.push(HeaderField::new("Disc", format!("{}", n + 1)));
            }
            match disc::boot_exe(disc_image(&pack.discs, data, n)) {
                Some((path, exe)) => {
                    // The boot program is named by the game's serial number.
                    header.push(HeaderField::new("Title", path));
                    header.push(HeaderField::new("Entry", format!("{:#x}", exe.pc)));
                }
                None => problems.push(format!("no boot program found on disc {}", n + 1)),
            }
            header.push(HeaderField::new("Licence", info.licence.clone()));
            let audio = info.tracks.iter().filter(|t| t.audio).count();
            header.push(HeaderField::new(
                "Tracks",
                format!("{} ({audio} audio)", info.tracks.len()),
            ));
        }
        if pack.bios.is_empty() {
            problems.push(NO_BIOS.into());
        }
        Inspection { header, problems }
    }

    fn runtime(&self) -> &'static str {
        "hoist_ps1::Ps1Runtime"
    }

    fn load(&self, path: &Path, firmware: Option<&[u8]>) -> Option<Result<Loaded, String>> {
        let cues = disc::cue_sheets(path)?;
        Some((|| {
            // Before the discs, which take a while to read.
            let bios = firmware.filter(|b| !b.is_empty()).ok_or(NO_BIOS)?;
            let mut discs = Vec::new();
            let mut images = Vec::new();
            for cue in cues? {
                let (info, data) = disc::read_cue(&cue)?;
                discs.push(info);
                images.push(data);
            }
            let bios = bios.to_vec();
            let parts: Vec<&[u8]> = images.iter().map(Vec::as_slice).collect();
            let pack = BootPack { bios, discs }.write(&parts);
            let size: usize = parts.iter().map(|p| p.len()).sum();
            let start = pack.len() - size;
            Ok((pack, start..start + size))
        })())
    }

    fn discs(&self, path: &Path) -> Option<Result<Vec<Disc>, String>> {
        let packed = |cue: &PathBuf| {
            let (info, image) = disc::read_cue(cue)?;
            let json = info.to_json();
            let about = ["tracks", "gaps", "licence"]
                .into_iter()
                .filter_map(|k| Some((k, json.get(k)?.clone())));
            Ok(Disc {
                sector_size: SECTOR,
                about: Value::object(about),
                files: info.files.into_iter().map(|f| (f.name, f.size)).collect(),
                image,
                chunk: CHUNK,
            })
        };
        let cues = disc::cue_sheets(path)?;
        Some(cues.and_then(|cues| cues.iter().map(packed).collect()))
    }

    fn embedded(&self, rom: &[u8]) -> Option<Vec<u8>> {
        BootPack::read(rom).ok().map(|(pack, _)| pack.write(&[]))
    }

    fn discover(
        &self,
        rom: &[u8],
        symbols: &[Loc],
        learned: &[Loc],
        play: &Play,
    ) -> Result<CodeMap, String> {
        let (pack, data) = parts(rom)?;
        let mut images = programs(&pack, data);
        images.extend(play.images.iter().cloned());
        let seeds: Vec<Loc> = symbols
            .iter()
            .chain(learned)
            // Not the BIOS code: it needs learning, for builds without the
            // misses, and only code missing from the map is.
            .chain(play.executed.iter().filter(|l| l.space == RAM_SPACE))
            .copied()
            .collect();
        Ok(discovery::discover(&pack.bios, &images, &seeds))
    }

    fn page_images(&self, pages: &[CodePage]) -> Vec<RamImage> {
        page_images(pages)
    }

    fn runs_at<'a>(&self, _rom: &'a [u8]) -> Result<Box<dyn Fn(Loc) -> bool + 'a>, String> {
        Ok(Box::new(|loc| {
            loc.addr & 3 == 0 && hoist_ps1::cpu::loc(loc.addr) == loc
        }))
    }

    fn lifter<'a>(&self, rom: &'a [u8]) -> Result<Box<dyn Fn(Loc) -> Inst + 'a>, String> {
        let (pack, _) = parts(rom)?;
        let bios = pack.bios;
        Ok(Box::new(move |loc| {
            let at = |a: u32| bios.get((a & 0x7_FFFF) as usize).copied().unwrap_or(0);
            hoist_ps1::cpu::lift(loc.addr, &mut |a| at(a))
        }))
    }

    fn generate(&self, rom: &[u8], plan: &Plan, dir: &Path) -> Result<Generated, String> {
        let (pack, data) = parts(rom)?;
        let mut images = programs(&pack, data);
        images.extend(plan.images.iter().cloned());
        codegen::generate(&pack.bios, &images, &plan.map, dir)
    }
}
