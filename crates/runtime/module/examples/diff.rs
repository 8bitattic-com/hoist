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
//! most its length); without one no buttons are pressed.
//! `HOIST_MISSES=<file.json>` writes the compiled run's misses, as the test
//! host downloads them. A second argument
//! skips the comparison and times only that engine. For a game on a disc,
//! `HOIST_MEDIA=<dir>` is the folder with the disc's files (every disc's,
//! for a game on several).

use hoist_core::GameCore;
use hoist_core::files::Recording;
use std::io::{Read, Seek, SeekFrom};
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
    // Sets each frame's input: the buttons held, the axes that changed,
    // and the disc changes.
    let play = || -> Box<dyn FnMut(u32, &mut dyn GameCore) + '_> {
        match &recording {
            Some(r) => {
                let (mut buttons, mut axes) = (r.replay(), r.replay_axes());
                let mut media = r.replay_media();
                let mut plugs = r.replay_plugs();
                Box::new(move |f, core| {
                    for &(_, port, on) in plugs(f) {
                        core.connect(port, on);
                    }
                    for (port, mask) in buttons(f).into_iter().enumerate() {
                        core.set_buttons(port as u32, mask);
                    }
                    for &(_, axis, value, port) in axes(f) {
                        core.set_axis(port, axis, value);
                    }
                    for &(_, disc) in media(f) {
                        core.media_insert(disc);
                    }
                })
            }
            None => Box::new(|_, _| {}),
        }
    };

    let mut interp = start(false);
    let mut comp = start(true);
    if let Some(r) = &recording {
        frames = frames.min(r.frames);
        for (slot, save) in r.saves.iter().enumerate() {
            let Some(save) = save else { continue };
            for core in [&mut interp, &mut comp] {
                if let Some(ram) = core.save_mut(slot as u32) {
                    let n = ram.len().min(save.len());
                    ram[..n].copy_from_slice(&save[..n]);
                }
            }
        }
    }
    let (mut input, mut input2) = (play(), play());
    // A checksum of every frame's picture and sound, to compare runtime changes across builds.
    let mut sum: u64 = 0xcbf2_9ce4_8422_2325;
    let mut mix = |bytes: &[u8]| {
        for &b in bytes {
            sum = (sum ^ b as u64).wrapping_mul(0x100_0000_01b3);
        }
    };
    for f in (0..frames).take_while(|_| only.is_none()) {
        input(f, interp.as_mut());
        input2(f, comp.as_mut());
        if let Err(e) = frame(interp.as_mut()) {
            eprintln!("frame {f}: interpreter: {e}");
            return ExitCode::from(1);
        }
        if let Err(e) = frame(comp.as_mut()) {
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
        if let Some(path) = std::env::var_os("HOIST_MISSES") {
            let info = comp.info();
            let doc = hoist_core::files::write_misses(
                info.console,
                &info.title,
                &misses,
                comp.miss_pages(),
            );
            std::fs::write(&path, doc).expect("writing the misses");
        }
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
            input(f, core.as_mut());
            frame(core.as_mut()).expect("ran above");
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

/// Run a frame, supplying disc sectors from `HOIST_MEDIA` as the game asks.
fn frame(core: &mut dyn GameCore) -> Result<(), String> {
    loop {
        core.run_frame()?;
        let Some((first, count)) = core.media_wanted() else {
            return Ok(());
        };
        let info = core.info();
        let media = info.media.ok_or("the game wants a disc but has none")?;
        let files = core
            .media_disc()
            .and_then(|n| media.discs.get(n as usize))
            .ok_or("the game wants a disc that is not in the drive")?;
        let dir =
            std::env::var("HOIST_MEDIA").map_err(|_| "set HOIST_MEDIA to the disc's folder")?;
        let size = media.sector_size as u64;
        let mut data = vec![0u8; (count as u64 * size) as usize];
        let mut at = first as u64 * size;
        let mut done = 0usize;
        let mut base = 0u64;
        for (name, len) in files {
            while done < data.len() && at >= base && at < base + len {
                let mut f = std::fs::File::open(std::path::Path::new(&dir).join(name))
                    .map_err(|e| format!("{name}: {e}"))?;
                f.seek(SeekFrom::Start(at - base))
                    .map_err(|e| e.to_string())?;
                let n = ((base + len - at) as usize).min(data.len() - done);
                f.read_exact(&mut data[done..done + n])
                    .map_err(|e| e.to_string())?;
                done += n;
                at += n as u64;
            }
            base += len;
        }
        core.media_supply(first, &data[..done]);
    }
}
