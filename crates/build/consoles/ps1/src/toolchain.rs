//! The PlayStation's part of the build: [`hoist_toolchain::Console`].
//!
//! Its image is a [`BootPack`] with every disc's sectors after it: the BIOS
//! (which `hoist` takes with `--bios`) and the discs read from their cue
//! sheets. A module embeds the pack without the sectors, which the host
//! supplies.

use crate::{codegen, disc, discovery, trace};
use hoist_core::files::{CodePage, Recording};
use hoist_discovery::play::{Play, RamImage, RamRoutine, Trace};
use hoist_discovery::{CodeMap, Loc, Platform, RAM_SPACE};
use hoist_ir::Inst;
use hoist_ps1::disc::{BootPack, DiscInfo, image_start};
use hoist_ps1::machine::RAM_SIZE;
use hoist_toolchain::{Console, Generated, HeaderField, Inspection, Loaded, Plan};
use std::collections::{BTreeSet, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex};

/// Frames the console runs from power-on, at most, to boot the game.
const BOOT_FRAMES: u32 = 3000;

/// PlayStation.
pub struct Ps1Console;

/// What booting shows, once per image (it is the same every time).
struct Boot {
    key: (usize, u64),
    images: Vec<RamImage>,
    /// Where each disc's boot ends: the index of its last snapshot.
    ends: Vec<usize>,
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

/// Disc `n`'s image, from every disc's end to end.
fn disc_image<'a>(discs: &[DiscInfo], data: &'a [u8], n: usize) -> &'a [u8] {
    let start = image_start(discs, n).min(data.len());
    let end = image_start(discs, n + 1).min(data.len());
    &data[start..end]
}

/// The entry point of each disc's boot program.
fn entries(discs: &[DiscInfo], data: &[u8]) -> Vec<Option<u32>> {
    (0..discs.len())
        .map(|n| disc::boot_exe(disc_image(discs, data, n)).map(|(_, e)| e.pc))
        .collect()
}

/// The first disc's boot program's entry point, which discovery starts
/// from; the other discs' are seeds ([`entry_seeds`]).
fn entry(discs: &[DiscInfo], data: &[u8]) -> Option<u32> {
    entries(discs, data).into_iter().next().flatten()
}

/// The other discs' boot programs' entry points, in RAM.
fn entry_seeds(discs: &[DiscInfo], data: &[u8]) -> Vec<Loc> {
    entries(discs, data)
        .into_iter()
        .skip(1)
        .flatten()
        .map(|addr| Loc {
            space: RAM_SPACE,
            addr,
        })
        .collect()
}

/// Boot each disc: a game on several discs can start from any of them
/// (from a save), and each has its own boot program.
fn boot(rom: &[u8]) -> Result<Arc<Boot>, String> {
    let k = key(rom);
    let mut cache = BOOT.lock().map_err(|_| "boot cache poisoned")?;
    if let Some(b) = cache.as_ref().filter(|b| b.key == k) {
        return Ok(b.clone());
    }
    let (pack, data) = parts(rom)?;
    let mut images = Vec::new();
    let mut ends = Vec::new();
    let mut ran = HashSet::new();
    for (n, entry) in entries(&pack.discs, data).into_iter().enumerate() {
        let (disc_images, disc_ran) = trace::boot(rom, n, entry, BOOT_FRAMES)?;
        ran.extend(disc_ran);
        if let Some(last) = disc_images.last() {
            ran.extend(kernel_functions(last));
            ends.push(images.len() + disc_images.len() - 1);
        }
        images.extend(disc_images);
    }
    let b = Arc::new(Boot {
        key: k,
        images,
        ends,
        ran,
    });
    *cache = Some(b.clone());
    Ok(b)
}

/// The kernel's function tables, as the BIOS sets them up in RAM: A, B and
/// C, where they are and how many functions each has.
const KERNEL_TABLES: [(u32, u32); 3] = [(0x200, 0xB5), (0x874, 0x5E), (0x674, 0x1E)];

/// Every function in the kernel's tables in `image` (in ROM or RAM). Games
/// call them through the tables, so discovery cannot follow the calls.
fn kernel_functions(image: &RamImage) -> Vec<Loc> {
    KERNEL_TABLES
        .iter()
        .flat_map(|&(base, n)| (0..n).map(move |i| base + i * 4))
        .filter_map(|a| {
            let b = image.bytes.get(a as usize..a as usize + 4)?;
            let f = u32::from_le_bytes(b.try_into().ok()?);
            let space = if hoist_ps1::cpu::is_bios(f) {
                0
            } else if hoist_ps1::cpu::is_ram(f) && f & 0x1F_FFFF != 0 {
                RAM_SPACE
            } else {
                return None;
            };
            (f & 3 == 0).then_some(Loc { space, addr: f })
        })
        .collect()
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
    // RAM as each disc's boot leaves it.
    let lasts: Vec<&RamImage> = b.ends.iter().map(|&i| &b.images[i]).collect();
    if lasts.is_empty() {
        return Ok(Vec::new());
    }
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
    // Misses from modules come without their bytes: kept where a disc's
    // boot leaves something there (discovery checks it looks like code). They
    // are learned even where discovery finds them, as it may find them in
    // another snapshot than the one RAM matched when they ran: a miss shows
    // the module did not have them.
    let mut missed: BTreeSet<u32> = BTreeSet::new();
    for l in &play.executed {
        if l.space == RAM_SPACE
            && !imaged.contains(&l.addr)
            && lasts
                .iter()
                .any(|last| code_at(last, l.addr).is_some_and(|c| c != [0; 8]))
        {
            ran.insert(l.addr);
            missed.insert(l.addr);
        }
    }
    let platforms: Vec<discovery::Ps1Platform> = lasts
        .iter()
        .map(|last| discovery::Ps1Platform {
            bios: &pack.bios,
            ram: &last.bytes,
            space: 1,
            ran: &last.ran,
        })
        .collect();
    // Whether the instruction `len` bytes before `addr` runs on into it,
    // as every disc's boot leaves RAM: where the discs differ, it is kept a
    // start of its own.
    let runs_into = |addr: u32, len: u32| {
        platforms.iter().all(|p| {
            p.lift(Loc {
                space: 1,
                addr: addr.wrapping_sub(len),
            })
            .is_some_and(|i| i.len == len && i.exit.falls_through())
        })
    };
    let mut seeds: Vec<Loc> = symbols
        .iter()
        .chain(learned)
        .chain(&b.ran)
        .copied()
        .chain(entry_seeds(&pack.discs, data))
        .collect();
    let first = entry(&pack.discs, data);
    let mut new = Vec::new();
    for _ in 0..LEARN_ROUNDS {
        let map = discovery::discover(&pack.bios, &b.images, &seeds, first);
        let found: HashSet<u32> = map
            .insts
            .keys()
            .filter(|l| l.space != 0)
            .map(|l| l.addr)
            .collect();
        let missing: BTreeSet<u32> = ran
            .iter()
            .copied()
            .filter(|a| !found.contains(a) || missed.contains(a))
            .collect();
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
            problems.push("no BIOS: give one with --bios <file>".into());
        }
        Inspection { header, problems }
    }

    fn runtime(&self) -> &'static str {
        "hoist_ps1::Ps1Runtime"
    }

    fn load(&self, paths: &[&Path], firmware: Option<&[u8]>) -> Option<Result<Loaded, String>> {
        let cues = disc::cue_sheets(paths)?;
        Some((|| {
            let mut discs = Vec::new();
            let mut images = Vec::new();
            for cue in cues? {
                let (info, data) = disc::read_cue(&cue)?;
                discs.push(info);
                images.push(data);
            }
            let bios = firmware.map(<[u8]>::to_vec).unwrap_or_default();
            let parts: Vec<&[u8]> = images.iter().map(Vec::as_slice).collect();
            let pack = BootPack { bios, discs }.write(&parts);
            let size: usize = parts.iter().map(|p| p.len()).sum();
            let start = pack.len() - size;
            Ok((pack, start..start + size))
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
            .chain(entry_seeds(&pack.discs, data))
            .collect();
        Ok(discovery::discover(
            &pack.bios,
            &images,
            &seeds,
            entry(&pack.discs, data),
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

    fn page_images(&self, pages: &[CodePage]) -> Vec<RamImage> {
        page_images(pages)
    }

    fn replay_only(&self, rom: &[u8], trace: &Trace, pages: &[RamImage]) -> usize {
        let Ok(b) = boot(rom) else {
            return trace.executed.len();
        };
        // Pages are RAM only where they were kept: zeros elsewhere.
        let paged = |image: &RamImage, a: u32| {
            let code = code_at(image, a);
            code.is_some_and(|c| c != [0; 8]) && pages.iter().any(|p| code_at(p, a) == code)
        };
        let only: HashSet<u32> = trace
            .images
            .iter()
            .flat_map(|image| {
                image
                    .ran
                    .iter()
                    .copied()
                    .filter(|&a| !booted(&b, image, a) && !paged(image, a))
            })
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
