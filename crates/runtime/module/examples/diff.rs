//! Differential test: run the compiled game and the interpreter side by side
//! and compare them after every frame (picture, sound, save memory, CPU
//! registers and cycle count). Then time both. Works for every console.
//!
//! Build natively with the game, its generated code and its console's feature:
//!
//! ```text
//! HOIST_ROM=game.gbc HOIST_GEN=target/hoist-gen/<id> \
//!     cargo run --release -p hoist-module --features gb --example diff -- [frames] [compiled|interpreter]
//! ```
//!
//! `HOIST_RECORDING=<recording.json>` replays a test-host recording (for at
//! most its length); without one no buttons are pressed. A second argument
//! skips the comparison and times only that engine.

use hoist_core::GameCore;
use hoist_core::files::Recording;
use std::process::ExitCode;
use std::time::Instant;

fn main() -> ExitCode {
    let mut frames: u32 = std::env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(5000);
    let only = std::env::args().nth(2);
    if !hoist_module::is_compiled() {
        eprintln!("built without HOIST_GEN: no compiled code to test");
        return ExitCode::from(2);
    }
    let start = |compiled: bool| hoist_module::start(compiled).expect("the game starts");
    let recording = std::env::var("HOIST_RECORDING").ok().map(|p| {
        let text = std::fs::read_to_string(&p).expect("recording");
        Recording::parse(&text).expect("recording")
    });
    // The buttons held on each frame.
    let play = || -> Box<dyn FnMut(u32) -> u32 + '_> {
        match &recording {
            Some(r) => {
                let mut replay = r.replay();
                Box::new(move |f| replay(f) as u32)
            }
            None => Box::new(|_| 0),
        }
    };

    let mut interp = start(false);
    let mut comp = start(true);
    if let Some(r) = &recording {
        frames = frames.min(r.frames);
        if let Some(save) = &r.save {
            for core in [&mut interp, &mut comp] {
                if let Some(ram) = core.save_mut(0) {
                    let n = ram.len().min(save.len());
                    ram[..n].copy_from_slice(&save[..n]);
                }
            }
        }
    }
    let mut input = play();
    // A checksum of every frame's picture and sound, to compare runtime changes across builds.
    let mut sum: u64 = 0xcbf2_9ce4_8422_2325;
    let mut mix = |bytes: &[u8]| {
        for &b in bytes {
            sum = (sum ^ b as u64).wrapping_mul(0x100_0000_01b3);
        }
    };
    for f in (0..frames).take_while(|_| only.is_none()) {
        let b = input(f);
        interp.set_buttons(0, b);
        comp.set_buttons(0, b);
        if let Err(e) = interp.run_frame() {
            eprintln!("frame {f}: interpreter: {e}");
            return ExitCode::from(1);
        }
        if let Err(e) = comp.run_frame() {
            eprintln!("frame {f}: compiled: {e}");
            return ExitCode::from(1);
        }
        let diffs = differences(interp.as_mut(), comp.as_mut());
        if !diffs.is_empty() {
            eprintln!("frame {f}: compiled code differs: {}", diffs.join("; "));
            return ExitCode::from(1);
        }
        mix(interp.video().0);
        for x in interp.audio() {
            mix(&x.to_le_bytes());
        }
    }
    if only.is_none() {
        println!(
            "{frames} frames identical (picture, sound, save memory, registers, cycles); checksum {sum:016x}"
        );
        let misses = comp.misses();
        if !misses.is_empty() {
            // Timings below include these running through the interpreter.
            println!(
                "{} instructions were not compiled and ran through the interpreter",
                misses.len()
            );
        }
    }

    // Speed: the same play, each engine on its own.
    let fps = interp.info().video.fps;
    for (name, compiled) in [("interpreter", false), ("compiled", true)] {
        if only.as_deref().is_some_and(|o| o != name) {
            continue;
        }
        let mut core = start(compiled);
        let mut input = play();
        let t = Instant::now();
        for f in 0..frames {
            core.set_buttons(0, input(f));
            core.run_frame().expect("ran above");
        }
        let s = t.elapsed().as_secs_f64();
        println!(
            "{name:<12} {:>7.0} frames/s ({:.1}x real time)",
            frames as f64 / s,
            frames as f64 / s / fps
        );
    }
    ExitCode::SUCCESS
}

fn differences(a: &mut dyn GameCore, b: &mut dyn GameCore) -> Vec<String> {
    let mut diffs = Vec::new();
    let (x, y) = (a.cpu_state(), b.cpu_state());
    if x.cycles != y.cycles {
        diffs.push(format!("cycles {} vs {}", x.cycles, y.cycles));
    }
    if x.pc != y.pc || x.halted != y.halted {
        let halted = |h| if h { " (halted)" } else { "" };
        diffs.push(format!(
            "pc {:04x}{} vs {:04x}{}",
            x.pc,
            halted(x.halted),
            y.pc,
            halted(y.halted)
        ));
    }
    if x.regs != y.regs {
        diffs.push(format!("registers {:?} vs {:?}", x.regs, y.regs));
    }
    if a.video().0 != b.video().0 {
        diffs.push("picture".into());
    }
    if a.audio() != b.audio() {
        diffs.push(format!(
            "sound ({} vs {} samples)",
            a.audio().len(),
            b.audio().len()
        ));
    }
    if a.save_mut(0).map(|s| s.to_vec()) != b.save_mut(0).map(|s| s.to_vec()) {
        diffs.push("save memory".into());
    }
    diffs
}
