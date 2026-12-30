//! The build pipeline every console shares.
//!
//! A console crate implements [`Console`]: how to recognise its ROMs, find
//! their code and write it as Rust. This crate drives the rest: [`plan`]
//! finds the game's code, from what play showed too, and checks that
//! discovery found everything that ran; [`write_runtime`] ties the
//! generated program to the console's runtime for `hoist-module`. Nothing
//! here knows about a specific console.

pub use hoist_codegen::regions::{Files, Generated, Program};
use hoist_core::files::CodePage;
use hoist_disc::Disc;
use hoist_discovery::play::{Play, RamImage};
use hoist_discovery::{CodeMap, Loc, RAM_SPACE};
use hoist_ir::{Exit, Inst};
use std::collections::{BTreeSet, HashSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

/// One labelled value from a ROM's header, for `hoist info` and the library.
#[derive(Debug, PartialEq, Eq)]
pub struct HeaderField {
    pub label: &'static str,
    pub value: String,
}

impl HeaderField {
    pub fn new(label: &'static str, value: impl Into<String>) -> Self {
        Self {
            label,
            value: value.into(),
        }
    }
}

/// An image a console read itself ([`Console::load`]), and where in it
/// are the game's own bytes.
pub type Loaded = (Vec<u8>, std::ops::Range<usize>);

type Version = Box<dyn Fn(&[u8]) -> Option<String>>;

/// Which of the files at hand is the firmware (BIOS) a game needs.
pub struct Firmware {
    /// What to call it, such as `European PlayStation BIOS`.
    pub name: String,
    /// The version of a file that is this firmware. Later versions sort after
    /// earlier ones.
    pub version: Version,
}

/// What a console can say about a ROM before building it.
#[derive(Debug)]
pub struct Inspection {
    pub header: Vec<HeaderField>,
    pub problems: Vec<String>,
}

impl Inspection {
    /// Of an image that can't be read.
    pub fn unreadable(problem: impl ToString) -> Self {
        Inspection {
            header: Vec::new(),
            problems: vec![problem.to_string()],
        }
    }
}

/// One console's part of the toolchain.
pub trait Console: Sync {
    /// Short id: the labels' `# platform`, and the `hoist-module` feature
    /// that links the console's runtime.
    fn id(&self) -> &'static str;
    /// Human-readable name.
    fn name(&self) -> &'static str;
    /// Whether the image looks like a ROM for this console.
    fn detect(&self, rom: &[u8]) -> bool;
    /// Header details, and anything wrong with the image.
    fn inspect(&self, rom: &[u8]) -> Inspection;
    /// Rust path of the console's [`hoist_core::Runtime`].
    fn runtime(&self) -> &'static str;
    /// Read a game kept in a form of the console's own, such as discs' cue
    /// sheets and the files they name, with `firmware` (such as a BIOS) when
    /// the console needs one. `files` is one ROM, or cue sheet, or playlist of
    /// cue sheets, or each disc's cue sheet in order. Returns the image the
    /// rest of the build works on, and where in it are the game's own bytes,
    /// which identify it. `None` when `files` are not such a form.
    fn load(&self, _files: &[PathBuf], _firmware: Option<&[u8]>) -> Option<Result<Loaded, String>> {
        None
    }
    /// What picks the firmware the game in `files` needs, to give to
    /// [`Console::load`]. `None` when it needs none.
    fn firmware(&self, _files: &[PathBuf]) -> Option<Result<Firmware, String>> {
        None
    }
    /// What the game in `files`, read as the image `rom`, still needs for its
    /// module to work, as an error: `hoist build` makes none without it.
    fn ready(&self, _files: &[PathBuf], _rom: &[u8]) -> Result<(), String> {
        Ok(())
    }
    /// The discs of the game in the image `rom`, to pack in hoist's disc
    /// format: none when it is not on discs.
    fn discs<'a>(&self, _rom: &'a [u8]) -> Result<Vec<Disc<'a>>, String> {
        Ok(Vec::new())
    }
    /// What a module embeds in place of the image, when not all of it
    /// (a disc's sectors come from the host).
    fn embedded(&self, _rom: &[u8]) -> Option<Vec<u8>> {
        None
    }

    /// Everything reachable from the entry points, the imported `symbols`,
    /// the `learned` locations and what `play` showed.
    fn discover(
        &self,
        rom: &[u8],
        symbols: &[Loc],
        learned: &[Loc],
        play: &Play,
    ) -> Result<CodeMap, String>;
    /// RAM snapshots made from the pages of code modules ran through their
    /// interpreter. By default one of each page.
    fn page_images(&self, pages: &[CodePage]) -> Vec<RamImage> {
        pages.iter().map(page_image).collect()
    }
    /// Whether a module of `rom` can run code at a location, as its misses
    /// name it.
    fn runs_at<'a>(&self, rom: &'a [u8]) -> Result<Box<dyn Fn(Loc) -> bool + 'a>, String>;
    /// A decoder for the instructions in `rom`.
    fn lifter<'a>(&self, rom: &'a [u8]) -> Result<Box<dyn Fn(Loc) -> Inst + 'a>, String>;
    /// Write the program into `dir`: a `root.rs` defining `run`, the entry
    /// the console's dispatcher calls, plus whatever files it includes.
    fn generate(&self, rom: &[u8], plan: &Plan, dir: &Path) -> Result<Generated, String>;
}

/// A page of RAM a module kept, as a snapshot of RAM from the page's address.
pub fn page_image(page: &CodePage) -> RamImage {
    let mut ran = page.ran.clone();
    ran.sort_unstable();
    ran.dedup();
    RamImage {
        base: page.addr,
        bytes: page.bytes.clone(),
        ran,
    }
}

/// Snapshots of RAM of `size` bytes holding `pages`, for consoles that compile
/// code in RAM from the whole of it: as few as hold them all, each page in the
/// first snapshot where its place is free, or already holds the same if
/// `share`. A page is where it is in a snapshot, its bytes, and what ran.
/// Pages that were in RAM at different times can share a snapshot: what is
/// compiled from them only runs where RAM holds it.
pub fn pack_pages<'a>(
    size: usize,
    share: bool,
    pages: impl Iterator<Item = (usize, &'a [u8], &'a [u32])>,
) -> Vec<RamImage> {
    let mut images: Vec<(RamImage, HashSet<usize>)> = Vec::new();
    for (at, bytes, ran) in pages {
        let place = at..at + bytes.len();
        let fits = |(image, used): &(RamImage, HashSet<usize>)| {
            !used.contains(&at) || share && image.bytes[place.clone()] == *bytes
        };
        let i = images.iter().position(fits).unwrap_or_else(|| {
            let image = RamImage {
                base: 0,
                bytes: vec![0; size],
                ran: Vec::new(),
            };
            images.push((image, HashSet::new()));
            images.len() - 1
        });
        let (image, used) = &mut images[i];
        image.bytes[place].copy_from_slice(bytes);
        image.ran.extend(ran);
        used.insert(at);
    }
    let mut images: Vec<RamImage> = images.into_iter().map(|(image, _)| image).collect();
    for image in &mut images {
        image.ran.sort_unstable();
        image.ran.dedup();
    }
    images
}

/// What the build compiles: discovered code, and RAM as code ran from it.
pub struct Plan {
    pub map: CodeMap,
    /// Instructions play ran that discovery did not find.
    pub missing: Vec<Loc>,
    /// How many instructions play ran.
    pub played: usize,
    /// Learned entry points: the ones passed in, plus where play reached code
    /// that analysis alone did not find. Saving these lets later builds find
    /// the same code without the misses.
    pub learned: Vec<Loc>,
    /// RAM as code ran from it in play ([`Console::page_images`]).
    pub images: Vec<RamImage>,
}

/// Most rounds of learning from play in one build; see [`plan`].
const LEARN_ROUNDS: usize = 8;

/// Most pages of RAM code a build takes: consoles number their code's
/// snapshots in 16 bits, with some to spare for ones of their own.
const MAX_PAGES: usize = 60_000;

/// What modules reported about play, for [`plan`].
pub struct SavedPlay<'a> {
    /// Instructions modules ran through their interpreter fallback.
    pub ran: &'a [Loc],
    /// The pages of RAM those ran from.
    pub pages: &'a [CodePage],
}

/// Discover the game's code from the library's labels, plus what play
/// showed ([`SavedPlay`]). Play finds code reached only through computed
/// jumps or switched banks, and code loaded into RAM, which only a page can
/// capture.
pub fn plan(
    console: &dyn Console,
    rom: &[u8],
    symbols: Vec<Loc>,
    learned: Vec<Loc>,
    saved: &SavedPlay,
) -> Result<Plan, String> {
    let SavedPlay { ran, pages } = *saved;
    if pages.len() > MAX_PAGES {
        return Err(format!(
            "the game has {} pages of RAM code, over {MAX_PAGES}",
            pages.len()
        ));
    }
    let seen = Play {
        executed: ran.iter().copied().collect(),
        images: console.page_images(pages),
    };
    // What analysis finds from what is already known; then where play went
    // beyond it. Discovery is not monotonic: new seeds can change what its
    // heuristics (table reads, rejecting data) decide, and lose code an
    // earlier pass found. So learn again from what is still missed, until
    // nothing more is.
    let known: BTreeSet<Loc> = learned.iter().copied().collect();
    let mut all = known.clone();
    let seeds: Vec<Loc> = all.iter().copied().collect();
    let mut map = console.discover(rom, &symbols, &seeds, &seen)?;
    for _ in 0..LEARN_ROUNDS {
        let new: Vec<Loc> = missed_starts(console, rom, &map, &seen.executed)?
            .into_iter()
            .filter(|l| !all.contains(l))
            .collect();
        if new.is_empty() {
            break;
        }
        all.extend(new);
        let seeds: Vec<Loc> = all.iter().copied().collect();
        map = console.discover(rom, &symbols, &seeds, &seen)?;
    }
    let learned: Vec<Loc> = all.into_iter().collect();
    Ok(Plan {
        missing: missed(&map, &seen.executed).into_iter().collect(),
        map,
        played: seen.executed.len(),
        learned,
        images: seen.images,
    })
}

/// Instructions `executed` in ROM that are not in `map`.
fn missed(map: &CodeMap, executed: &HashSet<Loc>) -> BTreeSet<Loc> {
    executed
        .iter()
        .filter(|l| l.space != RAM_SPACE && !map.contains(**l))
        .copied()
        .collect()
}

/// Where `executed` ROM code went beyond `map`: the start of each run of
/// missed code. Only these need keeping, as analysis follows straight-line
/// code from there.
fn missed_starts(
    console: &dyn Console,
    rom: &[u8],
    map: &CodeMap,
    executed: &HashSet<Loc>,
) -> Result<BTreeSet<Loc>, String> {
    let lift = console.lifter(rom)?;
    let missed = missed(map, executed);
    let follows: BTreeSet<Loc> = missed
        .iter()
        .filter_map(|&m| {
            let inst = lift(m);
            matches!(inst.exit, Exit::Next | Exit::Branch { .. }).then_some(Loc {
                space: m.space,
                addr: inst.next_addr(),
            })
        })
        .collect();
    Ok(missed.difference(&follows).copied().collect())
}

/// Tie the program in `dir` to the console's runtime: `hoist-module`
/// includes `dir/root.rs` and finds `Runtime` and `PROGRAM` there.
pub fn write_runtime(console: &dyn Console, dir: &Path) -> Result<(), String> {
    let path = dir.join("root.rs");
    let io = |e: std::io::Error| format!("{}: {e}", path.display());
    let mut text = std::fs::read_to_string(&path).map_err(io)?;
    let _ = write!(
        text,
        "\n/// The console runtime the game runs on.\n\
         pub type Runtime = {};\n\
         /// The compiled program.\n\
         pub const PROGRAM: Option<<Runtime as hoist_core::Runtime>::Program> = Some(run);\n",
        console.runtime(),
    );
    std::fs::write(&path, text).map_err(io)
}
