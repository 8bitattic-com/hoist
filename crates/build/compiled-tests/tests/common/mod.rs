//! Runs the free test ROMs' compiled code and the interpreter side by side,
//! and compares them after every frame. The interpreter's own tests say
//! whether it is right; these say that compiling changes nothing. Fetch the
//! ROMs with `scripts/fetch-test-roms.sh` (they are not committed). The Mega
//! Drive's and the PlayStation's games are made up, and need no fetching.

use hoist_core::{GameCore, Runtime, differences};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

/// A test ROM and its compiled code.
pub struct Rom {
    /// Its path in the test ROMs' folder.
    pub name: &'static str,
    /// How many frames it was run for to find its code.
    pub frames: u32,
    /// Start it, running its compiled code or the interpreter.
    pub start: fn(compiled: bool) -> Result<Box<dyn GameCore>, String>,
}

// Without test ROMs nothing uses it.
#[allow(dead_code)]
pub fn start<R: Runtime>(
    rom: &'static [u8],
    program: Option<R::Program>,
    compiled: bool,
) -> Result<Box<dyn GameCore>, String> {
    R::create(rom, None, program.filter(|_| compiled))
}

/// The most instructions of a ROM the interpreter may be left with, where it
/// has any: code in RAM that keeps rewriting itself, which isn't compiled in
/// more than a few versions. That's slower, but not wrong.
const REWRITTEN: &[(&str, usize)] = &[
    ("gb/blargg/cpu_instrs/cpu_instrs.gb", 27),
    ("gb/blargg/instr_timing/instr_timing.gb", 4),
    ("gb/blargg/interrupt_time/interrupt_time.gb", 1),
    ("gb/blargg/mem_timing-2/mem_timing.gb", 235),
    (
        "gb/mooneye-test-suite/acceptance/ppu/lcdon_write_timing-GS.gb",
        43,
    ),
    ("gba/fuzzarm/THUMB_Any.gba", 1),
    ("nes/cpu/cpu_timing_test.nes", 10),
    ("nes/cpu/official_only.nes", 4),
    ("snes/cputest-full.sfc", 2),
];

/// Compare `rom`'s two runs.
fn compare(rom: &Rom) -> Result<(), String> {
    let mut interpreted = (rom.start)(false)?;
    let mut compiled = (rom.start)(true)?;
    for f in 0..rom.frames {
        let (a, b) = (interpreted.run_frame(), compiled.run_frame());
        if a != b {
            return Err(format!("frame {f}: {a:?}, compiled {b:?}"));
        }
        // Some test what stops the console. It stops for good, part way
        // through a frame, with each at a different point in its work.
        if a.is_err() {
            break;
        }
        let differ = differences(interpreted.as_mut(), compiled.as_mut());
        if !differ.is_empty() {
            return Err(format!("frame {f}: {}", differ.join("; ")));
        }
    }
    // The same play found the code, so all of it should have been compiled:
    // what wasn't, the interpreter ran in both.
    let missed = compiled.misses();
    let known = REWRITTEN.iter().find(|(name, _)| *name == rom.name);
    if missed.len() > known.map_or(0, |k| k.1) {
        let some: Vec<String> = missed.iter().take(8).map(|l| l.to_string()).collect();
        return Err(format!(
            "{} instructions not compiled: {}",
            missed.len(),
            some.join(" ")
        ));
    }
    Ok(())
}

/// Compare all of a console's.
pub fn check(roms: &[Rom]) {
    if roms.is_empty() {
        eprintln!("skipping: no test ROMs were compiled (run scripts/fetch-test-roms.sh)");
        return;
    }
    // One on each CPU: they don't depend on each other.
    let next = AtomicUsize::new(0);
    let wrong = Mutex::new(Vec::new());
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    std::thread::scope(|s| {
        for _ in 0..threads.min(roms.len()) {
            s.spawn(|| {
                while let Some(rom) = roms.get(next.fetch_add(1, Ordering::Relaxed)) {
                    if let Err(e) = compare(rom) {
                        wrong.lock().unwrap().push(format!("{}: {e}", rom.name));
                    }
                }
            });
        }
    });
    let mut wrong = wrong.into_inner().unwrap();
    wrong.sort();
    assert!(
        wrong.is_empty(),
        "{} of {} wrong:\n{}",
        wrong.len(),
        roms.len(),
        wrong.join("\n")
    );
}
