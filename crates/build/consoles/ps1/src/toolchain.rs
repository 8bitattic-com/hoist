//! The PlayStation's part of the build: [`hoist_toolchain::Console`].
//!
//! Its image is a [`BootPack`] with every disc's sectors after it: the BIOS
//! (which `hoist` takes with `--bios`) and the discs read from their cue
//! sheets. A module embeds the pack without the sectors, which the host
//! supplies.

use crate::{codegen, disc, discovery, libcrypt};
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
            if !info.bad_q.is_empty() {
                let marked = format!("{} sectors marked by its .sbi", info.bad_q.len());
                header.push(HeaderField::new("LibCrypt", marked));
            }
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

    /// A disc protected by LibCrypt needs its `.sbi`: without it the game
    /// runs, then crashes or stops where it checks.
    fn ready(&self, path: &Path, rom: &[u8]) -> Result<(), String> {
        let Some(cues) = disc::cue_sheets(path) else {
            return Ok(());
        };
        let (pack, data) = BootPack::read(rom)?;
        for (n, (cue, info)) in cues?.iter().zip(&pack.discs).enumerate() {
            if !info.bad_q.is_empty() {
                continue;
            }
            let boot = disc::boot_path(disc_image(&pack.discs, data, n));
            if let Some(serial) = boot.and_then(|b| libcrypt::protected(&b)) {
                return Err(format!(
                    "{serial} is copy protected (LibCrypt), and doesn't work without its .sbi file: add {}",
                    libcrypt::sbi_path(cue).display()
                ));
            }
        }
        Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A disc's image with a `SYSTEM.CNF` that names its boot program.
    fn image(boot: &str) -> Vec<u8> {
        let mut data = vec![0; 20_000 * SECTOR];
        let mut put = |sector: usize, at: usize, bytes: &[u8]| {
            let at = sector * SECTOR + 24 + at;
            data[at..at + bytes.len()].copy_from_slice(bytes);
        };
        let cnf = format!("BOOT = cdrom:\\{boot};1\r\n");
        let place = |record: usize, sector: u32, size: u32| {
            [
                (record + 2, sector.to_le_bytes()),
                (record + 10, size.to_le_bytes()),
            ]
        };
        put(4, 0, b"Licensed by Sony Computer Entertainment Europe");
        put(16, 1, b"CD001");
        for (at, bytes) in place(156, 18, 2048) {
            put(16, at, &bytes);
        }
        put(18, 0, &[33 + 12]);
        put(18, 32, b"\x0CSYSTEM.CNF;1");
        for (at, bytes) in place(0, 19, cnf.len() as u32) {
            put(18, at, &bytes);
        }
        put(19, 0, cnf.as_bytes());
        data
    }

    #[test]
    fn a_protected_disc_needs_its_sbi() {
        let dir = std::env::temp_dir().join(format!("hoist-sbi-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let disc = |name: &str, boot: &str| {
            std::fs::write(dir.join(format!("{name}.bin")), image(boot)).unwrap();
            let cue = dir.join(format!("{name}.cue"));
            let sheet =
                format!("FILE \"{name}.bin\" BINARY\n TRACK 01 MODE2/2352\n INDEX 01 00:00:00\n");
            std::fs::write(&cue, sheet).unwrap();
            cue
        };
        let read = |path: &Path| Ps1Console.load(path, Some(&[1])).unwrap().unwrap();
        let ready = |path: &Path| Ps1Console.ready(path, &read(path).0);

        let plain = disc("plain", "SLES_013.70");
        assert_eq!(ready(&plain), Ok(()));

        // Each disc of a game has its own.
        let discs = [disc("a", "SLES_020.80"), disc("b", "SLES_120.80")];
        let game = dir.join("game.m3u");
        std::fs::write(&game, "a.cue\nb.cue\n").unwrap();
        let before = read(&game);
        let sbi = |name: &str| dir.join(name).display().to_string();
        let needs = |serial: &str, file: &str| {
            let e = ready(&game).unwrap_err();
            assert!(e.contains(serial) && e.ends_with(&sbi(file)), "{e}");
        };
        needs("SLES-02080", "a.sbi");
        let key = b"SBI\0\x03\x08\x05\x02\x03\x06\x05";
        std::fs::write(sbi("a.sbi"), key).unwrap();
        needs("SLES-12080", "b.sbi");
        std::fs::write(sbi("b.SBI"), key).unwrap();
        assert_eq!(ready(&game), Ok(()));

        // The module has them, and the game's own bytes are the same.
        let after = read(&game);
        assert_eq!(before.0[before.1], after.0[after.1.clone()]);
        let embedded = Ps1Console.embedded(&after.0).unwrap();
        for d in BootPack::read(&embedded).unwrap().0.discs {
            assert_eq!(d.bad_q, vec![13_955]);
        }

        // A file that isn't one, or is another disc's, is refused.
        let refused = || Ps1Console.load(&discs[0], Some(&[1])).unwrap().is_err();
        std::fs::write(sbi("a.sbi"), b"SBI").unwrap();
        assert!(refused());
        std::fs::write(sbi("a.sbi"), b"SBI\0\x70\x00\x00\x02\x03\x06\x05").unwrap();
        assert!(refused());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
