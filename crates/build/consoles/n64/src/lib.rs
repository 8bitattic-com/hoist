//! The Nintendo 64's part of the build: [`hoist_toolchain::Console`]. The
//! runtime modules embed is `hoist-n64`.
//!
//! Images come in three byte orders (`.z64`, `.v64`, `.n64`); the build
//! reads any of them and works on, and embeds, the console's own (`.z64`).
//!
//! Games run their code from RDRAM, where they copy it from the cart, and
//! the RSP's microcode from IMEM. The build boots the game on the
//! interpreter, and replays recordings, keeping the pages of RDRAM code ran
//! from and the copies of IMEM ([`trace`]); modules keep the pages their
//! interpreter ran too. It finds the code in each page ([`discovery`]) and
//! compiles it, guarded by the words it came from ([`codegen`]); code that
//! may be loaded elsewhere is compiled to run wherever it is ([`moved`]).

pub mod codegen;
pub mod discovery;
pub mod moved;
pub mod trace;

use hoist_core::files::{CodePage, Recording};
use hoist_discovery::play::{Play, RamImage, RamRoutine, Trace};
use hoist_discovery::{CodeMap, Loc, Platform, RAM_SPACE};
use hoist_ir::{Inst, Isa};
use hoist_isa_vr4300::Vr4300;
use hoist_n64::cart::{Cic, Header, Order, Region, normalize};
use hoist_toolchain::{Console, Generated, HeaderField, Inspection, Loaded, Plan};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::{Arc, Mutex};

/// Frames the build runs the game for from power-on, with no buttons pressed.
const BOOT_FRAMES: u32 = 600;

/// What booting shows, once per image (it is the same every time).
struct Boot {
    key: (usize, u64),
    images: Vec<RamImage>,
    /// The copies of each page, by its address.
    pages: HashMap<u32, Vec<usize>>,
}

impl Boot {
    /// The copies booting kept that hold the code `image` ran at `addr`
    /// (it and its delay slot), so a build finds it without replaying.
    fn holding<'a>(&'a self, image: &'a RamImage, addr: u32) -> impl Iterator<Item = usize> + 'a {
        let code = code_at(image, addr);
        self.pages
            .get(&image.base)
            .into_iter()
            .flatten()
            .copied()
            .filter(move |&k| code.is_some() && code_at(&self.images[k], addr) == code)
    }
}

/// The 8 bytes at `addr` in `image`.
fn code_at(image: &RamImage, addr: u32) -> Option<&[u8]> {
    let off = addr.wrapping_sub(image.base) as usize;
    image.bytes.get(off..off + 8)
}

/// Whether `addr` in `image` holds code only a replay brings back: not
/// what booting leaves there, nor in a page modules kept.
fn replay_only(b: &Boot, image: &RamImage, addr: u32, pages: &[RamImage]) -> bool {
    let code = code_at(image, addr);
    b.holding(image, addr).next().is_none()
        && !pages
            .iter()
            .any(|p| p.base == image.base && code_at(p, addr) == code)
}

/// Rounds of finding what play ran beyond the labels.
const LEARN_ROUNDS: usize = 4;

/// Code play ran in pages booting leaves as they were, that discovery from
/// the labels does not find: where each run of it starts.
fn learnable(
    rom: &[u8],
    symbols: &[Loc],
    learned: &[Loc],
    play: &[RamImage],
) -> Result<Vec<Loc>, String> {
    let b = boot(rom)?;
    // Each address play ran there, with the copies holding it.
    let mut ran: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
    for image in play {
        for &a in &image.ran {
            let held: Vec<usize> = b.holding(image, a).collect();
            if !held.is_empty() {
                let at = ran.entry(a).or_default();
                at.extend(held);
                at.sort_unstable();
                at.dedup();
            }
        }
    }
    let platform = |k: usize| discovery::PagePlatform::new(&b.images[k], k as u16 + 1);
    // Whether the instruction `len` bytes before `addr` runs on into it, in
    // every copy holding `addr`.
    let runs_into = |addr: u32, len: u32, copies: &[usize]| {
        copies.iter().all(|&k| {
            let p = platform(k);
            p.local(addr.wrapping_sub(len))
                .and_then(|addr| {
                    p.lift(Loc {
                        space: k as u16 + 1,
                        addr,
                    })
                })
                .is_some_and(|i| i.len == len && i.exit.falls_through())
        })
    };
    let mut seeds: Vec<Loc> = symbols.iter().chain(learned).copied().collect();
    let mut new = Vec::new();
    for _ in 0..LEARN_ROUNDS {
        let map = discovery::discover(&b.images, &seeds);
        let missing: BTreeMap<u32, &Vec<usize>> = ran
            .iter()
            .filter(|(a, copies)| {
                !copies.iter().any(|&k| {
                    platform(k).local(**a).is_some_and(|addr| {
                        map.contains(Loc {
                            space: k as u16 + 1,
                            addr,
                        })
                    })
                })
            })
            .map(|(&a, c)| (a, c))
            .collect();
        let starts: Vec<Loc> = missing
            .iter()
            .filter(|&(&a, copies)| {
                !(missing.contains_key(&a.wrapping_sub(4)) && runs_into(a, 4, copies)
                    || missing.contains_key(&a.wrapping_sub(8)) && runs_into(a, 8, copies))
            })
            .map(|(&addr, _)| Loc {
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

fn boot(rom: &[u8]) -> Result<Arc<Boot>, String> {
    let k = key(rom);
    let mut cache = BOOT.lock().map_err(|_| "boot cache poisoned")?;
    if let Some(b) = cache.as_ref().filter(|b| b.key == k) {
        return Ok(b.clone());
    }
    let (images, _) = trace::boot(rom, BOOT_FRAMES)?;
    let mut pages: HashMap<u32, Vec<usize>> = HashMap::new();
    for (k, image) in images.iter().enumerate() {
        pages.entry(image.base).or_default().push(k);
    }
    let b = Arc::new(Boot {
        key: k,
        images,
        pages,
    });
    *cache = Some(b.clone());
    Ok(b)
}

/// Every page copy the build compiles from: booting's, then play's.
fn all_images(rom: &[u8], play: &[RamImage]) -> Result<Vec<RamImage>, String> {
    let mut images = boot(rom)?.images.clone();
    images.extend(play.iter().cloned());
    Ok(images)
}

/// Nintendo 64.
pub struct N64Console;

impl Console for N64Console {
    fn id(&self) -> &'static str {
        "n64"
    }

    fn name(&self) -> &'static str {
        "Nintendo 64"
    }

    fn detect(&self, rom: &[u8]) -> bool {
        Order::of(rom).is_some()
    }

    fn inspect(&self, rom: &[u8]) -> Inspection {
        let mut header = Vec::new();
        let mut problems = Vec::new();
        let Some(rom) = normalize(rom) else {
            problems.push("not a Nintendo 64 image".into());
            return Inspection { header, problems };
        };
        if let Some(h) = Header::parse(&rom) {
            header.push(HeaderField::new("Title", h.title.clone()));
            header.push(HeaderField::new("Game code", h.code.clone()));
            header.push(HeaderField::new("Version", h.version.to_string()));
            header.push(HeaderField::new(
                "Region",
                match h.region() {
                    Region::Ntsc => "NTSC",
                    Region::Pal => "PAL",
                },
            ));
            header.push(HeaderField::new("Entry", format!("{:#010x}", h.entry)));
        }
        match Cic::detect(&rom) {
            Some(c) => header.push(HeaderField::new("Boot chip", c.name())),
            None => {
                problems.push("the header's check matches no boot chip: booting as a 6102".into())
            }
        }
        header.push(HeaderField::new("Size", format!("{} MiB", rom.len() >> 20)));
        Inspection { header, problems }
    }

    fn runtime(&self) -> &'static str {
        "hoist_n64::N64Runtime"
    }

    /// Any of the three byte orders, as the console's own.
    fn load(&self, paths: &[&Path], _firmware: Option<&[u8]>) -> Option<Result<Loaded, String>> {
        let [path] = paths else { return None };
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        if !matches!(ext.as_str(), "z64" | "v64" | "n64") {
            return None;
        }
        let bytes = match std::fs::read(path) {
            Ok(b) => b,
            Err(e) => return Some(Err(format!("{}: {e}", path.display()))),
        };
        let rom = normalize(&bytes)?;
        let n = rom.len();
        Some(Ok((rom, 0..n)))
    }

    /// The image in the console's byte order, which `load` made.
    fn embedded(&self, rom: &[u8]) -> Option<Vec<u8>> {
        Some(rom.to_vec())
    }

    fn record(&self, rom: &[u8], recording: &Recording) -> Result<Trace, String> {
        trace::record(rom, recording)
    }

    fn discover(
        &self,
        rom: &[u8],
        symbols: &[Loc],
        learned: &[Loc],
        play: &Play,
    ) -> Result<CodeMap, String> {
        let images = all_images(rom, &play.images)?;
        let seeds: Vec<Loc> = symbols.iter().chain(learned).copied().collect();
        Ok(discovery::discover(&images, &seeds))
    }

    fn learn_ram(
        &self,
        rom: &[u8],
        symbols: &[Loc],
        learned: &[Loc],
        play: &Play,
    ) -> Result<Vec<Loc>, String> {
        learnable(rom, symbols, learned, &play.images)
    }

    fn page_images(&self, pages: &[CodePage]) -> Vec<RamImage> {
        pages.iter().map(trace::page_image).collect()
    }

    fn replay_only(&self, rom: &[u8], trace: &Trace, pages: &[RamImage]) -> usize {
        let Ok(b) = boot(rom) else {
            return trace.executed.len();
        };
        let only: std::collections::HashSet<u32> = trace
            .images
            .iter()
            .flat_map(|image| {
                image
                    .ran
                    .iter()
                    .copied()
                    .filter(|&a| replay_only(&b, image, a, pages))
            })
            .collect();
        only.len()
    }

    /// Code in the cart (space 0), read at its address there.
    fn lifter<'a>(&self, rom: &'a [u8]) -> Result<Box<dyn Fn(Loc) -> Inst + 'a>, String> {
        Ok(Box::new(move |loc: Loc| {
            let base = (loc.addr & 0x1FFF_FFFF).wrapping_sub(0x1000_0000);
            Vr4300.lift(loc.addr, &mut |a| {
                let off = base.wrapping_add(a.wrapping_sub(loc.addr));
                rom.get(off as usize).copied().unwrap_or(0)
            })
        }))
    }

    fn lift_ram(&self, routine: &RamRoutine) -> Vec<Inst> {
        let base = routine.addr as u32;
        let fetch = |a: u32| {
            routine
                .bytes
                .get(a.wrapping_sub(base) as usize)
                .copied()
                .unwrap_or(0)
        };
        (0..routine.bytes.len() as u32)
            .step_by(4)
            .map(|o| Vr4300.lift(base + o, &mut |a| fetch(a)))
            .collect()
    }

    fn generate(&self, rom: &[u8], plan: &Plan, dir: &Path) -> Result<Generated, String> {
        let images = all_images(rom, &plan.images)?;
        let boot = boot(rom)?.images.len();
        codegen::generate(&images, boot, &plan.map, dir)
    }
}
