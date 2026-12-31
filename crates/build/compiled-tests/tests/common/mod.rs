//! Runs the free test ROMs' compiled code and the interpreter side by side,
//! and compares them after every frame. The interpreter's own tests say
//! whether it is right; these say that compiling changes nothing. Fetch the
//! ROMs with `scripts/fetch-test-roms.sh` (they are not committed). The build
//! script makes up a few more, for what those don't do.

pub mod module;

use hoist_core::{GameCore, Runtime, differences};

/// A test ROM and its compiled code.
pub struct Rom {
    /// Its path in the test ROMs' folder.
    pub name: &'static str,
    /// How many frames it was run for to find its code.
    pub frames: u32,
    /// Start it, running its compiled code or the interpreter.
    pub start: fn(compiled: bool) -> Result<Box<dyn GameCore>, String>,
}

// Nothing uses it when all of a console's test ROMs are missing.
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
/// more than a few versions, and a Nintendo 64's branches at the end of a page
/// the TLB maps, as what follows can be anywhere. That's slower, but not wrong.
const INTERPRETED: &[(&str, usize)] = &[
    ("gb/blargg/cpu_instrs/cpu_instrs.gb", 27),
    ("gb/blargg/instr_timing/instr_timing.gb", 4),
    ("gb/blargg/interrupt_time/interrupt_time.gb", 1),
    ("gb/blargg/mem_timing-2/mem_timing.gb", 235),
    (
        "gb/mooneye-test-suite/acceptance/ppu/lcdon_write_timing-GS.gb",
        43,
    ),
    ("gba/fuzzarm/THUMB_Any.gba", 1),
    ("n64/code the TLB maps", 12),
    ("nes/cpu/cpu_timing_test.nes", 10),
    ("nes/cpu/official_only.nes", 4),
    ("snes/cputest-full.sfc", 2),
];

/// The ROMs that stop the console, which they test. `lemon.rs` checks the
/// frame and the error.
const STOPS: &[&str] = &[
    "n64/CPUTest/Exceptions/Syscall/ExceptionSyscallDelay.n64",
    "n64/CPUTest/Exceptions/Syscall/ExceptionSyscallDelay2.n64",
    "n64/CPUTest/Exceptions/Trap/ExceptionTEQDelay.n64",
];

/// The ROM that has Pause pressed, every other frame.
const PAUSED: &str = "sms/ports and Pause";
const PAUSE: u32 = 0x40;

/// The ROMs that read the controllers, with each device in turn in each port.
const CONTROLLERS: &str = "/controllers";
/// How many frames each stays in: longer than a pass through the ROM's reads.
const PLUGGED: u32 = 8;

/// Hold some buttons in frame `f`, and after [`PLUGGED`] frames put the next
/// devices in: each of the first port's with each of the second's, or none.
/// The ROMs read all the time, so this can be in the middle of it.
fn use_controllers(core: &mut dyn GameCore, f: u32) {
    let ports = core.info().ports;
    if f.is_multiple_of(PLUGGED) {
        let mut n = f / PLUGGED;
        for (port, p) in (0..).zip(&ports) {
            // Past the last there is none.
            let choices = p.devices.len() as u32 + 1;
            core.plug(port, Some(n % choices).filter(|&d| d + 1 < choices));
            n /= choices;
        }
    }
    for c in ports.iter().flat_map(|p| p.controllers()) {
        let held = (f + 1).wrapping_mul(0x9E37_79B1 ^ c.number) >> 8;
        core.set_buttons(c.number, held);
        core.connect(c.number, held & 0x70_0000 != 0);
    }
}

/// Compare `rom`'s two runs.
fn compare(rom: &Rom) -> Result<(), String> {
    let mut interpreted = (rom.start)(false)?;
    let mut compiled = (rom.start)(true)?;
    let mut stopped = None;
    for f in 0..rom.frames {
        if rom.name == PAUSED {
            interpreted.set_buttons(0, PAUSE * (f & 1));
            compiled.set_buttons(0, PAUSE * (f & 1));
        }
        if rom.name.ends_with(CONTROLLERS) {
            use_controllers(interpreted.as_mut(), f);
            use_controllers(compiled.as_mut(), f);
        }
        let (a, b) = (interpreted.run_frame(), compiled.run_frame());
        if a != b {
            return Err(format!("frame {f}: {a:?}, compiled {b:?}"));
        }
        // It stops for good, part way through a frame, with each at a
        // different point in its work.
        if let Err(e) = a {
            stopped = Some(format!("both stopped in frame {f}: {e}"));
            break;
        }
        let differ = differences(interpreted.as_mut(), compiled.as_mut());
        if !differ.is_empty() {
            return Err(format!("frame {f}: {}", differ.join("; ")));
        }
    }
    match (stopped, STOPS.contains(&rom.name)) {
        (Some(why), false) => return Err(why),
        (None, true) => return Err("should have stopped the console".into()),
        _ => {}
    }
    // The same play found the code, so all of it should have been compiled:
    // what wasn't, the interpreter ran in both.
    let missed = compiled.misses().map_or(Vec::new(), |m| m.locations());
    let known = INTERPRETED.iter().find(|(name, _)| *name == rom.name);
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
    assert!(!roms.is_empty());
    let wrong: Vec<String> = hoist_test_roms::on_each_cpu(roms, |rom| {
        compare(rom).err().map(|e| format!("{}: {e}", rom.name))
    })
    .into_iter()
    .flatten()
    .collect();
    assert!(
        wrong.is_empty(),
        "{} of {} wrong:\n{}",
        wrong.len(),
        roms.len(),
        wrong.join("\n")
    );
}
