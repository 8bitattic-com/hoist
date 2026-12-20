//! The PlayStation's part of the build: [`hoist_toolchain::Console`].
//!
//! Its image is a [`BootPack`] with the disc's sectors after it: the BIOS
//! (which `hoist` takes with `--bios`) and the disc read from its cue sheet.
//! A module embeds the pack without the sectors, which the host supplies.

use crate::{codegen, disc, discovery, trace};
use hoist_core::files::Recording;
use hoist_discovery::play::{Play, RamImage, RamRoutine, Trace};
use hoist_discovery::{CodeMap, Loc, Platform, RAM_SPACE};
use hoist_ir::Inst;
use hoist_ps1::disc::BootPack;
use hoist_toolchain::{Console, Generated, HeaderField, Inspection, Loaded, Plan};
use std::collections::{BTreeSet, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex};

/// Frames the console runs from power-on, at most, to boot the game.
const BOOT_FRAMES: u32 = 3000;

/// PlayStation (NTSC).
pub struct Ps1Console;

/// What booting shows, once per image (it is the same every time).
struct Boot {
    key: (usize, u64),
    images: Vec<RamImage>,
    ran: HashSet<Loc>,
}

static BOOT: Mutex<Option<Arc<Boot>>> = Mutex::new(None);

/// A cheap fingerprint of the image, to tell builds' images apart.
fn key(rom: &[u8]) -> (usize, u64) {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for chunk in rom.chunks(4096).step_by(64) {
        for &b in &chunk[..chunk.len().min(64)] {
            h = (h ^ b as u64).wrapping_mul(0x100_0000_01b3);
        }
    }
    (rom.len(), h)
}

fn parts(rom: &[u8]) -> Result<(BootPack, &[u8]), String> {
    let (pack, data) = BootPack::read(rom)?;
    if pack.bios.is_empty() {
        return Err("no BIOS: build with --bios <file>".into());
    }
    Ok((pack, data))
}

fn entry(data: &[u8]) -> Option<u32> {
    disc::boot_exe(data).map(|(_, e)| e.pc)
}

fn boot(rom: &[u8]) -> Result<Arc<Boot>, String> {
    let k = key(rom);
    let mut cache = BOOT.lock().map_err(|_| "boot cache poisoned")?;
    if let Some(b) = cache.as_ref().filter(|b| b.key == k) {
        return Ok(b.clone());
    }
    let (_, data) = parts(rom)?;
    let (images, ran) = trace::boot(rom, entry(data), BOOT_FRAMES)?;
    let b = Arc::new(Boot {
        key: k,
        images,
        ran,
    });
    *cache = Some(b.clone());
    Ok(b)
}

/// The instruction at `addr` (with its delay slot) as `image` held it.
fn code_at(image: &RamImage, addr: u32) -> Option<&[u8]> {
    let a = (addr & 0x1F_FFFC) as usize;
    image.bytes.get(a..a + 8)
}

/// Whether booting puts the code `image` ran at `addr` in RAM, so a build
/// finds it without replaying.
fn booted(b: &Boot, image: &RamImage, addr: u32) -> bool {
    let code = code_at(image, addr);
    b.images.iter().any(|i| code_at(i, addr) == code)
}

/// RAM code play ran that booting puts in RAM but discovery from the
/// labels does not find: where each run of it starts.
fn learnable(
    rom: &[u8],
    symbols: &[Loc],
    learned: &[Loc],
    play: &Play,
) -> Result<Vec<Loc>, String> {
    let (pack, data) = parts(rom)?;
    let b = boot(rom)?;
    let Some(last) = b.images.last() else {
        return Ok(Vec::new());
    };
    let mut ran: BTreeSet<u32> = BTreeSet::new();
    let mut imaged: HashSet<u32> = HashSet::new();
    for image in &play.images {
        for &a in &image.ran {
            imaged.insert(a);
            if booted(&b, image, a) {
                ran.insert(a);
            }
        }
    }
    // Misses from modules come without their bytes: kept where booting
    // leaves something there (discovery checks it looks like code).
    for l in &play.executed {
        if l.space == RAM_SPACE
            && !imaged.contains(&l.addr)
            && code_at(last, l.addr).is_some_and(|c| c != [0; 8])
        {
            ran.insert(l.addr);
        }
    }
    let platform = discovery::Ps1Platform {
        bios: &pack.bios,
        ram: &last.bytes,
        space: 1,
    };
    // Whether the instruction `len` bytes before `addr` runs on into it.
    let runs_into = |addr: u32, len: u32| {
        platform
            .lift(Loc {
                space: 1,
                addr: addr.wrapping_sub(len),
            })
            .is_some_and(|i| i.len == len && i.exit.falls_through())
    };
    let mut seeds: Vec<Loc> = symbols
        .iter()
        .chain(learned)
        .chain(&b.ran)
        .copied()
        .collect();
    let mut new = Vec::new();
    for _ in 0..LEARN_ROUNDS {
        let map = discovery::discover(&pack.bios, &b.images, &seeds, entry(data));
        let found: HashSet<u32> = map
            .insts
            .keys()
            .filter(|l| l.space != 0)
            .map(|l| l.addr)
            .collect();
        let missing: BTreeSet<u32> = ran.iter().copied().filter(|a| !found.contains(a)).collect();
        let starts: Vec<Loc> = missing
            .iter()
            .filter(|&&a| {
                !(missing.contains(&a.wrapping_sub(4)) && runs_into(a, 4)
                    || missing.contains(&a.wrapping_sub(8)) && runs_into(a, 8))
            })
            .map(|&addr| Loc {
                space: RAM_SPACE,
                addr,
            })
            .filter(|l| !seeds.contains(l))
            .collect();
        if starts.is_empty() {
            break;
        }
        seeds.extend(&starts);
        new.extend(starts);
    }
    Ok(new)
}

/// Rounds of finding what play ran beyond the labels.
const LEARN_ROUNDS: usize = 4;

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
        match disc::boot_exe(data) {
            Some((path, exe)) => {
                // The boot program is named by the game's serial number.
                header.push(HeaderField::new("Title", path));
                header.push(HeaderField::new("Entry", format!("{:#x}", exe.pc)));
            }
            None => problems.push("no boot program found on the disc".into()),
        }
        header.push(HeaderField::new("Licence", pack.disc.licence.clone()));
        let audio = pack.disc.tracks.iter().filter(|t| t.audio).count();
        header.push(HeaderField::new(
            "Tracks",
            format!("{} ({audio} audio)", pack.disc.tracks.len()),
        ));
        if pack.bios.is_empty() {
            problems.push("no BIOS: give one with --bios <file>".into());
        }
        Inspection { header, problems }
    }

    fn runtime(&self) -> &'static str {
        "hoist_ps1::Ps1Runtime"
    }

    fn load(&self, path: &Path, firmware: Option<&[u8]>) -> Option<Result<Loaded, String>> {
        if !path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("cue"))
        {
            return None;
        }
        Some((|| {
            let (info, data) = disc::read_cue(path)?;
            let bios = firmware.map(<[u8]>::to_vec).unwrap_or_default();
            let pack = BootPack { bios, disc: info }.write(&data);
            let start = pack.len() - data.len();
            Ok((pack, start..start + data.len()))
        })())
    }

    fn embedded(&self, rom: &[u8]) -> Option<Vec<u8>> {
        BootPack::read(rom).ok().map(|(pack, _)| pack.write(&[]))
    }

    fn record(&self, rom: &[u8], recording: &Recording) -> Result<Trace, String> {
        parts(rom)?;
        trace::record(rom, recording)
    }

    fn discover(
        &self,
        rom: &[u8],
        symbols: &[Loc],
        learned: &[Loc],
        play: &Play,
    ) -> Result<CodeMap, String> {
        let (pack, data) = parts(rom)?;
        let b = boot(rom)?;
        let images: Vec<RamImage> = b.images.iter().chain(&play.images).cloned().collect();
        let seeds: Vec<Loc> = symbols
            .iter()
            .chain(learned)
            .chain(&play.executed)
            .chain(&b.ran)
            .copied()
            .collect();
        Ok(discovery::discover(
            &pack.bios,
            &images,
            &seeds,
            entry(data),
        ))
    }

    fn learn_ram(
        &self,
        rom: &[u8],
        symbols: &[Loc],
        learned: &[Loc],
        play: &Play,
    ) -> Result<Vec<Loc>, String> {
        learnable(rom, symbols, learned, play)
    }

    fn replay_only(&self, rom: &[u8], trace: &Trace) -> usize {
        let Ok(b) = boot(rom) else {
            return trace.executed.len();
        };
        let only: HashSet<u32> = trace
            .images
            .iter()
            .flat_map(|image| image.ran.iter().copied().filter(|&a| !booted(&b, image, a)))
            .collect();
        only.len()
    }

    fn lifter<'a>(&self, rom: &'a [u8]) -> Result<Box<dyn Fn(Loc) -> Inst + 'a>, String> {
        let (pack, _) = parts(rom)?;
        let bios = pack.bios;
        Ok(Box::new(move |loc| {
            let at = |a: u32| bios.get((a & 0x7_FFFF) as usize).copied().unwrap_or(0);
            hoist_ps1::cpu::lift(loc.addr, &mut |a| at(a))
        }))
    }

    fn lift_ram(&self, _routine: &RamRoutine) -> Vec<Inst> {
        // RAM code comes from snapshots ([`Plan::images`]), not routines.
        Vec::new()
    }

    fn generate(&self, rom: &[u8], plan: &Plan, dir: &Path) -> Result<Generated, String> {
        let (pack, _) = parts(rom)?;
        let b = boot(rom)?;
        let images: Vec<RamImage> = b.images.iter().chain(&plan.images).cloned().collect();
        codegen::generate(&pack.bios, &images, &plan.map, dir)
    }
}
