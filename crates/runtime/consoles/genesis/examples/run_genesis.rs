//! Run a Mega Drive ROM on the interpreter for some frames and save the last:
//! `cargo run --release -p hoist-genesis --example run_genesis -- game.md [frames] [out.png]`.
//!
//! - `HOIST_DUMP=dir:n` saves every nth frame as `dir/<frame>.png`.
//! - `HOIST_PRESS` holds buttons ([`presses`]).
//! - `HOIST_WAV=file.wav` saves the sound.

use hoist_core::GameCore;
use hoist_genesis::GenesisCore;
use hoist_test_roms::{presses, write_png, write_wav};

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let path = args.first().ok_or("usage: run <rom> [frames] [out.png]")?;
    let frames: u32 = args.get(1).and_then(|a| a.parse().ok()).unwrap_or(60);
    let out = args.get(2).cloned().unwrap_or_else(|| "frame.png".into());
    let rom = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    let mut core = GenesisCore::new(rom.leak(), None, None)?;
    let dump = std::env::var("HOIST_DUMP").ok().and_then(|v| {
        let (dir, n) = v.rsplit_once(':')?;
        Some((dir.to_string(), n.parse::<u32>().ok()?.max(1)))
    });
    let presses = presses();
    let start = std::time::Instant::now();
    let mut sound: Vec<f32> = Vec::new();
    for f in 0..frames {
        core.set_buttons(0, presses(f));
        if let Err(e) = core.run_frame() {
            eprintln!("frame {f}: {e}");
            break;
        }
        sound.extend_from_slice(core.audio());
        if let Some((dir, every)) = &dump
            && (f + 1) % every == 0
        {
            save_png(&format!("{dir}/{:05}.png", f + 1), &core)?;
        }
    }
    let state = core.cpu_state();
    let loudest = sound.iter().fold(0f32, |m, v| m.max(v.abs()));
    eprintln!(
        "{:.0} frames/s; pc {:06x}, {} clocks; loudest sample {loudest:.2}",
        frames as f64 / start.elapsed().as_secs_f64(),
        state.pc,
        state.cycles
    );
    if let Some(path) = std::env::var_os("HOIST_WAV") {
        write_wav(path, &sound, core.info().audio.sample_rate)?;
    }
    save_png(&out, &core)
}

fn save_png(path: &str, core: &GenesisCore) -> Result<(), String> {
    let (pixels, width, height) = core.video();
    write_png(path, pixels, width, height)
}
