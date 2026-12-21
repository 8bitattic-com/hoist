//! The build pipeline every console shares.
//!
//! A console crate implements [`Console`]: how to recognise its ROMs, play
//! them through the interpreter, find their code and write it as Rust. This
//! crate drives the rest: [`plan`] plays the game, finds its code and checks
//! that discovery found everything that ran; [`write_runtime`] ties the
//! generated program to the console's runtime for `hoist-module`. Nothing
//! here knows about a specific console.

mod cache;

pub use cache::ReplayCache;
pub use hoist_codegen::regions::Generated;
use hoist_core::files::{CodePage, Recording};
use hoist_discovery::play::{self, Play, RamImage, RamRoutine, Trace};
use hoist_discovery::{CodeMap, Loc, RAM_SPACE};
use hoist_ir::{Exit, Inst};
use std::collections::{BTreeSet, HashSet};
use std::fmt::Write as _;
use std::path::Path;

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

/// What a console can say about a ROM before building it.
#[derive(Debug)]
pub struct Inspection {
    pub header: Vec<HeaderField>,
    pub problems: Vec<String>,
}

/// One console's part of the toolchain.
pub trait Console: Sync {
    /// Short id: the library folder, the labels' `# platform`, and the
    /// `hoist-module` feature that links the console's runtime.
    fn id(&self) -> &'static str;
    /// Human-readable name.
    fn name(&self) -> &'static str;
    /// Whether the image looks like a ROM for this console.
    fn detect(&self, rom: &[u8]) -> bool;
    /// Header details, and anything wrong with the image.
    fn inspect(&self, rom: &[u8]) -> Inspection;
    /// Rust path of the console's [`hoist_core::Runtime`].
    fn runtime(&self) -> &'static str;
    /// Read a game kept in a form of the console's own, such as a disc's
    /// cue sheet and its files, with `firmware` (such as a BIOS) when the
    /// console needs one. Returns the image the rest of the build works
    /// on, and where in it are the game's own bytes, which identify it.
    /// `None` when `path` is not such a form.
    fn load(&self, _path: &Path, _firmware: Option<&[u8]>) -> Option<Result<Loaded, String>> {
        None
    }
    /// What a module embeds in place of the image, when not all of it
    /// (a disc's sectors come from the host).
    fn embedded(&self, _rom: &[u8]) -> Option<Vec<u8>> {
        None
    }

    /// Replay a recording through the interpreter.
    fn record(&self, rom: &[u8], recording: &Recording) -> Result<Trace, String>;
    /// Everything reachable from the entry points, the imported `symbols`,
    /// the `learned` locations and what `play` showed.
    fn discover(
        &self,
        rom: &[u8],
        symbols: &[Loc],
        learned: &[Loc],
        play: &Play,
    ) -> Result<CodeMap, String>;
    /// Code play ran from RAM that later builds can find from labels
    /// alone, without the recordings: locations to keep as learned. By
    /// default none, as code in RAM is compiled from replays.
    fn learn_ram(
        &self,
        _rom: &[u8],
        _symbols: &[Loc],
        _learned: &[Loc],
        _play: &Play,
    ) -> Result<Vec<Loc>, String> {
        Ok(Vec::new())
    }
    /// RAM snapshots made from the pages of code modules ran through their
    /// interpreter, for consoles that compile code in RAM from snapshots.
    fn page_images(&self, _pages: &[CodePage]) -> Vec<RamImage> {
        Vec::new()
    }
    /// How many instructions a recording ran that only replaying it can
    /// bring back (code in RAM that labels and `pages`, the
    /// [`Console::page_images`], cannot). Once its labels are saved, a
    /// recording with none adds nothing to a build.
    fn replay_only(&self, _rom: &[u8], trace: &Trace, _pages: &[RamImage]) -> usize {
        trace
            .executed
            .iter()
            .filter(|l| l.space == RAM_SPACE)
            .count()
    }
    /// Entries of jump tables play used, to keep as learned locations.
    fn tables_seen(&self, _rom: &[u8], _symbols: &[Loc], _play: &Play) -> Result<Vec<Loc>, String> {
        Ok(Vec::new())
    }
    /// A decoder for the instructions in `rom`.
    fn lifter<'a>(&self, rom: &'a [u8]) -> Result<Box<dyn Fn(Loc) -> Inst + 'a>, String>;
    /// Decode a routine copied to RAM.
    fn lift_ram(&self, routine: &RamRoutine) -> Vec<Inst>;
    /// Write the program into `dir`: a `root.rs` defining `run`, the entry
    /// the console's dispatcher calls, plus whatever files it includes.
    fn generate(&self, rom: &[u8], plan: &Plan, dir: &Path) -> Result<Generated, String>;
}

/// What the build compiles: discovered code plus RAM routines seen in play.
pub struct Plan {
    pub map: CodeMap,
    pub ram: Vec<RamRoutine>,
    /// Instructions play ran that discovery did not find.
    pub missing: Vec<Loc>,
    pub traced: usize,
    /// Learned entry points: the ones passed in, plus where play reached code
    /// that analysis alone did not find. Saving these lets later builds find
    /// the same code without replaying the play.
    pub learned: Vec<Loc>,
    /// How many of `learned` are new in this build.
    pub learned_new: usize,
    /// Recordings in which the game stopped: their index, and why.
    pub stopped: Vec<(usize, String)>,
    /// For each recording, how many instructions it ran that only replaying
    /// it brings back ([`Console::replay_only`]).
    pub replay_only: Vec<usize>,
    /// For each recording, whether its trace came from the [`ReplayCache`]
    /// rather than a replay.
    pub cached: Vec<bool>,
    /// RAM as code ran from it in play ([`Trace::images`]).
    pub images: Vec<RamImage>,
}

/// Most rounds of learning from play in one build; see [`plan`].
const LEARN_ROUNDS: usize = 8;

/// What the test host saved about play, for [`plan`].
pub struct SavedPlay<'a> {
    /// Recordings, replayed through the interpreter (a build tool only)
    /// unless `cache` kept their traces.
    pub recordings: &'a [Recording],
    pub cache: Option<&'a ReplayCache>,
    /// Instructions modules ran through their interpreter fallback.
    pub ran: &'a [Loc],
    /// The pages of RAM those ran from.
    pub pages: &'a [CodePage],
}

/// Discover the game's code from the library's labels, plus what play
/// showed ([`SavedPlay`]). Play finds code reached only through computed
/// jumps or switched banks, and code copied to RAM, which only a replay or
/// a page can capture.
pub fn plan(
    console: &dyn Console,
    rom: &[u8],
    symbols: Vec<Loc>,
    learned: Vec<Loc>,
    saved: &SavedPlay,
) -> Result<Plan, String> {
    let SavedPlay {
        recordings,
        cache,
        ran,
        pages,
    } = *saved;
    let mut seen = Play::default();
    seen.executed.extend(ran.iter().copied());
    let page_images = console.page_images(pages);
    let mut ram_code: Vec<RamRoutine> = Vec::new();
    let mut stopped = Vec::new();
    let mut replay_only = Vec::new();
    let mut cached = Vec::new();
    for (i, recording) in recordings.iter().enumerate() {
        let kept = cache.and_then(|c| c.load(i));
        cached.push(kept.is_some());
        let t = match kept {
            Some(t) => t,
            None => {
                let t = console.record(rom, recording)?;
                if let Some(c) = cache
                    && let Err(e) = c.store(i, &t)
                {
                    eprintln!("warning: keeping the replay: {e}");
                }
                t
            }
        };
        replay_only.push(console.replay_only(rom, &t, &page_images));
        if let Some(why) = t.stopped {
            stopped.push((i, why));
        }
        seen.executed.extend(t.executed);
        seen.rom_words.extend(t.rom_words);
        seen.images.extend(t.images);
        for rc in t.ram_code {
            if !ram_code.iter().any(|x| x.addr == rc.addr) {
                ram_code.push(rc);
            }
        }
    }
    if let Some(c) = cache {
        c.prune();
    }
    seen.images.extend(page_images);
    // What analysis finds from what is already known; then where play went
    // beyond it. Discovery is not monotonic: new seeds can change what its
    // heuristics (table reads, rejecting data) decide, and lose code an
    // earlier pass found. So learn again from what is still missed, until
    // nothing more is.
    let known: BTreeSet<Loc> = learned.iter().copied().collect();
    let tables = console.tables_seen(rom, &symbols, &seen)?;
    let mut all = known.clone();
    all.extend(console.learn_ram(rom, &symbols, &learned, &seen)?);
    let seeds: Vec<Loc> = all.iter().copied().collect();
    let mut map = console.discover(rom, &symbols, &seeds, &seen)?;
    for _ in 0..LEARN_ROUNDS {
        let new: Vec<Loc> = missed_starts(console, rom, &map, &seen.executed)?
            .into_iter()
            .chain(tables.iter().filter(|l| !map.contains(**l)).copied())
            .filter(|l| !all.contains(l))
            .collect();
        if new.is_empty() {
            break;
        }
        all.extend(new);
        let seeds: Vec<Loc> = all.iter().copied().collect();
        map = console.discover(rom, &symbols, &seeds, &seen)?;
    }
    let learned_new = all.len() - known.len();
    let learned: Vec<Loc> = all.into_iter().collect();
    let cov = play::coverage(&map, &seen.executed);
    let mut ram = Vec::new();
    for mut routine in ram_code {
        // Keep only the bytes of instructions that ran; what follows may be data.
        let start = routine.addr as u32;
        let last = cov
            .ram
            .iter()
            .filter(|l| l.addr >= start && l.addr < start + routine.bytes.len() as u32)
            .map(|l| l.addr)
            .max();
        let Some(last) = last else { continue };
        let end = console
            .lift_ram(&routine)
            .iter()
            .find(|i| i.addr == last)
            .map_or(last + 1, |i| i.next_addr());
        routine.bytes.truncate((end - start) as usize);
        ram.push(routine);
    }
    Ok(Plan {
        map,
        ram,
        missing: cov.missing,
        traced: cov.executed,
        learned,
        learned_new,
        stopped,
        replay_only,
        cached,
        images: seen.images,
    })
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
    let missed: BTreeSet<Loc> = executed
        .iter()
        .filter(|l| l.space != RAM_SPACE && !map.contains(**l))
        .copied()
        .collect();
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
